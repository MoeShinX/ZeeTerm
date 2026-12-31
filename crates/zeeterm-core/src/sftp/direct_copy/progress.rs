//! P2 `rsync --info=progress2` 流式输出解析与退出码分类。

use crate::error::{reason_keys as rk, Reason};

/// 单行缓冲的最大字节数：容纳全八进制转义（`\#ooo`，每字节 5 字符）的最长 `PATH_MAX` 输出行，同时防止无换行异常占满内存。
const MAX_LINE_BUFFER_BYTES: usize = 21 * 1024;

/// 从 `rsync --info=progress2` 解析出的一帧进度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressFrame {
    /// 发送端已处理的字节数。
    pub transferred_bytes: u64,
    /// 百分比（0..=100）：**仅在文件总量已算完（无 `ir-chk`）时为 `Some`**；
    /// 注意：即使为 `Some(100)` 也绝不等于传输完成，完成只认退出码 0 + 收尾大小核对。
    pub percent: Option<u8>,
    /// 当前速度（字节/秒）。
    pub speed_bps: Option<u64>,
    /// 预估剩余秒数。
    pub eta_secs: Option<u64>,
    /// 已传输文件数（`xfr#N`）。
    pub xfr_done: Option<u64>,
    /// 剩余待检查项与总检查项（`to-chk=rem/total`）。
    pub to_chk: Option<(u64, u64)>,
    /// 总量是否已经确定（出现 `ir-chk=` 时为 `false`）。
    pub total_known: bool,
}

/// 流式 stdout 解析出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressStreamEvent {
    /// 启动脚本回报的执行机 `rsync` 进程号（`__ZT_PID=<pid>`）。
    RunnerPid(u32),
    /// `rsync --out-format='__ZT_OUT=%n'` 回报的本次任务实际处理过的相对路径（已解开 `\#ooo` 转义）。
    TouchedPath(String),
    /// 一帧进度刷新。
    Progress(ProgressFrame),
}

/// 按 `\r` 和 `\n` 切分字节流的有界流式解析器。
#[derive(Default)]
pub struct ProgressStreamParser {
    buf: Vec<u8>,
    overflowing: bool,
}

impl ProgressStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一块原始 stdout 字节，返回本块内完整闭合的所有进度/PID 事件。
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<ProgressStreamEvent> {
        let mut events = Vec::new();
        for &byte in chunk {
            if byte == b'\r' || byte == b'\n' {
                if !self.overflowing && !self.buf.is_empty() {
                    if let Some(ev) = parse_single_frame(&self.buf) {
                        events.push(ev);
                    }
                }
                self.buf.clear();
                self.overflowing = false;
            } else if !self.overflowing {
                if self.buf.len() < MAX_LINE_BUFFER_BYTES {
                    self.buf.push(byte);
                } else {
                    self.buf.clear();
                    self.overflowing = true;
                }
            }
        }
        events
    }

    /// 流结束时冲洗最后一段未带换行的内容。
    pub fn finish(&mut self) -> Option<ProgressStreamEvent> {
        let out = if !self.overflowing && !self.buf.is_empty() {
            parse_single_frame(&self.buf)
        } else {
            None
        };
        self.buf.clear();
        self.overflowing = false;
        out
    }
}

fn parse_single_frame(raw: &[u8]) -> Option<ProgressStreamEvent> {
    if let Some(rest) = raw.strip_prefix(b"__ZT_OUT=") {
        let escaped = std::str::from_utf8(rest).ok()?;
        let unescaped = unescape_rsync_out_format(escaped)?;
        return Some(ProgressStreamEvent::TouchedPath(unescaped));
    }
    let line = std::str::from_utf8(raw).ok()?.trim();
    if line.is_empty() {
        return None;
    }
    if let Some(pid_str) = line.strip_prefix("__ZT_PID=") {
        let pid: u32 = pid_str.trim().parse().ok()?;
        return Some(ProgressStreamEvent::RunnerPid(pid));
    }
    parse_progress2_line(line).map(ProgressStreamEvent::Progress)
}

/// 还原 `LC_ALL=C rsync --out-format='%n'` 的 `\#ooo` 三位八进制转义（H2 / H3）。
///
/// - 保留文件名首尾空格（不在外层 `trim`）；
/// - rsync 只在 `\#` 后面跟三个数字时才转义反斜杠，所以其他 `\#` 都是文件名里本来就有的，原样保留；
/// - 遇到越界八进制（> `0o377`）或无法还原为合法 UTF-8 的字节序列时返回 `None`（按「未记录」处理）。
pub fn unescape_rsync_out_format(escaped: &str) -> Option<String> {
    let bytes = escaped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let digits = bytes
            .get(i + 2..i + 5)
            .filter(|d| bytes[i..].starts_with(b"\\#") && d.iter().all(u8::is_ascii_digit));
        if let Some(&[d0, d1, d2]) = digits {
            if [d0, d1, d2].iter().any(|d| *d > b'7') {
                return None;
            }
            let val: u16 =
                u16::from(d0 - b'0') * 64 + u16::from(d1 - b'0') * 8 + u16::from(d2 - b'0');
            let b = u8::try_from(val).ok()?;
            out.push(b);
            i += 5;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    let clean = decoded.trim_end_matches('/');
    (!clean.is_empty()).then(|| clean.to_owned())
}

/// 解析一行 `LC_ALL=C rsync --info=progress2` 输出，例如：
/// `  12,345,678  45%   11.23MB/s    0:00:12 (xfr#3, to-chk=10/25)`
pub fn parse_progress2_line(line: &str) -> Option<ProgressFrame> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut tokens = trimmed.split_whitespace();
    let bytes_tok = tokens.next()?;
    let transferred_bytes = parse_comma_u64(bytes_tok)?;

    let pct_tok = tokens.next()?;
    let raw_pct = pct_tok.strip_suffix('%')?.parse::<u8>().ok()?;
    let speed_tok = tokens.next()?;
    let speed_bps = parse_rsync_speed(speed_tok);
    let eta_tok = tokens.next();
    let eta_secs = eta_tok.and_then(parse_eta_hms);

    // 扫描括号部分：(xfr#3, to-chk=10/25) 或 (xfr#1, ir-chk=1000/1200)
    let total_known = !trimmed.contains("ir-chk=");
    let percent = if total_known {
        Some(raw_pct.min(100))
    } else {
        None
    };

    let mut xfr_done = None;
    let mut to_chk = None;
    if let Some(paren_start) = trimmed.find('(') {
        if let Some(paren_end) = trimmed[paren_start + 1..].find(')') {
            let inside = &trimmed[paren_start + 1..paren_start + 1 + paren_end];
            for part in inside.split(',') {
                let item = part.trim();
                if let Some(n) = item.strip_prefix("xfr#") {
                    xfr_done = n.parse::<u64>().ok();
                } else if let Some(pair) = item.strip_prefix("to-chk=") {
                    if let Some((rem, tot)) = pair.split_once('/') {
                        if let (Ok(r), Ok(t)) = (rem.parse::<u64>(), tot.parse::<u64>()) {
                            to_chk = Some((r, t));
                        }
                    }
                }
            }
        }
    }

    Some(ProgressFrame {
        transferred_bytes,
        percent,
        speed_bps,
        eta_secs,
        xfr_done,
        to_chk,
        total_known,
    })
}

fn parse_comma_u64(token: &str) -> Option<u64> {
    if !token.chars().all(|c| c.is_ascii_digit() || c == ',') {
        return None;
    }
    let clean: String = token.chars().filter(|&c| c != ',').collect();
    if clean.is_empty() {
        return None;
    }
    clean.parse().ok()
}

fn parse_rsync_speed(token: &str) -> Option<u64> {
    let suffix_stripped = token.strip_suffix("/s")?;
    let (num_part, mult) = if let Some(n) = suffix_stripped_unit(suffix_stripped, "TB") {
        (n, 1_000_000_000_000.0_f64)
    } else if let Some(n) = suffix_stripped_unit(suffix_stripped, "GB") {
        (n, 1_000_000_000.0_f64)
    } else if let Some(n) = suffix_stripped_unit(suffix_stripped, "MB") {
        (n, 1_000_000.0_f64)
    } else if let Some(n) = suffix_stripped_unit(suffix_stripped, "KB")
        .or_else(|| suffix_stripped_unit(suffix_stripped, "kB"))
    {
        (n, 1_000.0_f64)
    } else {
        let n = suffix_stripped_unit(suffix_stripped, "B")?;
        (n, 1.0_f64)
    };
    let val: f64 = num_part.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    Some((val * mult).round() as u64)
}

fn suffix_stripped_unit<'a>(s: &'a str, unit: &str) -> Option<&'a str> {
    s.strip_suffix(unit)
}

fn parse_eta_hms(token: &str) -> Option<u64> {
    let parts: Vec<&str> = token.split(':').collect();
    match parts.as_slice() {
        [h, m, s] => {
            let hh: u64 = h.parse().ok()?;
            let mm: u64 = m.parse().ok()?;
            let ss: u64 = s.parse().ok()?;
            Some(
                hh.saturating_mul(3600)
                    .saturating_add(mm * 60)
                    .saturating_add(ss),
            )
        }
        [m, s] => {
            let mm: u64 = m.parse().ok()?;
            let ss: u64 = s.parse().ok()?;
            Some(mm.saturating_mul(60).saturating_add(ss))
        }
        _ => None,
    }
}

fn summarize_stderr_lines(stderr_tail: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = stderr_tail
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("rsync error:")
                && !line.starts_with("rsync warning: some files vanished")
        })
        .collect();
    if lines.is_empty() {
        let fallback = stderr_tail
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("unknown rsync error");
        return fallback.to_owned();
    }
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("; ")
}

/// 按 P0 第 6 项与 P2「进度」对 `rsync` 退出码和 stderr 尾部做精确分类。
///
/// 注意：返回 `Ok(())` 仅代表 `rsync` 进程退出码为 `0`；调用方**必须**继续完成收尾文件数量和总大小核对，
/// 两项都通过后才可标为已完成。
pub fn classify_rsync_exit(
    exit_code: Option<u32>,
    stderr_tail: &str,
    timed_out: bool,
) -> Result<(), Reason> {
    if timed_out {
        return Err(Reason::new(
            rk::DIRECT_RSYNC_TIMEOUT,
            "服务器之间的传输链路超时无响应（rsync 退出码 30）",
        )
        .with("code", 30u32));
    }

    match exit_code {
        Some(0) => Ok(()),
        Some(11) => {
            let lower = stderr_tail.to_ascii_lowercase();
            let detail = summarize_stderr_lines(stderr_tail, 3);
            if lower.contains("no space left on device") || lower.contains("disk quota exceeded") {
                Err(Reason::new(
                    rk::DIRECT_RSYNC_DISK_FULL,
                    format!("目标服务器磁盘空间不足：{detail}"),
                )
                .with("detail", detail))
            } else if lower.contains("permission denied") {
                Err(Reason::new(
                    rk::DIRECT_RSYNC_PERMISSION_DENIED,
                    format!("服务器文件权限不足：{detail}"),
                )
                .with("detail", detail))
            } else {
                Err(Reason::new(
                    rk::DIRECT_RSYNC_FAILED,
                    format!("rsync 文件读写失败（退出码 11）：{detail}"),
                )
                .with("code", 11u32)
                .with("detail", detail))
            }
        }
        // `ssh` 保活没有回应时自己退出，报 `Timeout, server <主机> not responding.`。
        Some(code @ (12 | 255)) if stderr_tail.contains("not responding") => Err(Reason::new(
            rk::DIRECT_RSYNC_TIMEOUT,
            format!("服务器之间的传输链路超时无响应（rsync 退出码 {code}）"),
        )
        .with("code", code)),
        Some(12) => {
            let detail = summarize_stderr_lines(stderr_tail, 3);
            Err(Reason::new(
                rk::DIRECT_RSYNC_SSH_FAILED,
                format!("服务器之间的 SSH / rsync 数据流中断（退出码 12）：{detail}"),
            )
            .with("detail", detail))
        }
        Some(23) => {
            let detail = summarize_stderr_lines(stderr_tail, 4);
            let lower = stderr_tail.to_ascii_lowercase();
            if lower.contains("no space left on device") || lower.contains("disk quota exceeded") {
                return Err(Reason::new(
                    rk::DIRECT_RSYNC_DISK_FULL,
                    format!("目标服务器磁盘空间不足：{detail}"),
                )
                .with("detail", detail));
            }
            Err(Reason::new(
                rk::DIRECT_RSYNC_PARTIAL_FAILURE,
                format!("部分文件传输失败（rsync 退出码 23）：{detail}"),
            )
            .with("detail", detail))
        }
        Some(24) => {
            let detail = summarize_stderr_lines(stderr_tail, 4);
            Err(Reason::new(
                rk::DIRECT_RSYNC_SOURCE_VANISHED,
                format!("源端有文件在传输中途消失（rsync 退出码 24）：{detail}"),
            )
            .with("detail", detail))
        }
        Some(code @ 30) | Some(code @ 35) => Err(Reason::new(
            rk::DIRECT_RSYNC_TIMEOUT,
            format!("服务器之间的传输链路超时无响应（rsync 退出码 {code}）"),
        )
        .with("code", code)),
        Some(code @ 91..=94) => {
            let (step_zh, step_en) = match code {
                91 => (
                    "写入临时 SSH 配置文件",
                    "write the temporary SSH configuration file",
                ),
                92 => (
                    "设置临时 SSH 配置文件权限（0600）",
                    "set 0600 permissions on the temporary SSH configuration file",
                ),
                93 => ("写入传输文件清单", "write the transfer file list"),
                _ => (
                    "设置传输文件清单权限（0600）",
                    "set 0600 permissions on the transfer file list",
                ),
            };
            Err(Reason::new(
                rk::DIRECT_RUNNER_PREP_FAILED,
                format!("在执行服务器上{step_zh}失败（登录目录可能空间不足或没有写入权限）"),
            )
            .with("code", code)
            .with("step_en", step_en))
        }
        Some(code) => {
            let detail = summarize_stderr_lines(stderr_tail, 3);
            Err(Reason::new(
                rk::DIRECT_RSYNC_FAILED,
                format!("rsync 传输失败（退出码 {code}）：{detail}"),
            )
            .with("code", code)
            .with("detail", detail))
        }
        None => Err(Reason::new(
            rk::DIRECT_RSYNC_NO_EXIT,
            "rsync 通道已关闭但未返回退出码，传输未完成",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_progress_hides_percentage_until_total_is_known_and_splits_cr_chunks() {
        let mut parser = ProgressStreamParser::new();

        // 分块到达：PID 行 + ir-chk 行（不显示百分比）+ to-chk 行（显示百分比）
        let part1 = b"__ZT_PID=4123\n   1,048,576  33%    4.50MB/s    0:00:05 (xfr#1, ir-c";
        let part2 =
            b"hk=1020/1500)\r  62,914,560 100%   12.00MB/s    0:00:00 (xfr#5, to-chk=0/5)\r";

        let ev1 = parser.push_bytes(part1);
        assert_eq!(ev1, vec![ProgressStreamEvent::RunnerPid(4123)]);

        let ev2 = parser.push_bytes(part2);
        assert_eq!(ev2.len(), 2);

        match &ev2[0] {
            ProgressStreamEvent::Progress(f) => {
                assert_eq!(f.transferred_bytes, 1_048_576);
                assert!(!f.total_known);
                assert_eq!(
                    f.percent, None,
                    "总量还在增量扫描（ir-chk）时绝不能显示百分比"
                );
                assert_eq!(f.speed_bps, Some(4_500_000));
                assert_eq!(f.eta_secs, Some(5));
            }
            other => panic!("expected progress frame, got {other:?}"),
        }

        match &ev2[1] {
            ProgressStreamEvent::Progress(f) => {
                assert_eq!(f.transferred_bytes, 62_914_560);
                assert!(f.total_known);
                assert_eq!(f.percent, Some(100));
                assert_eq!(f.xfr_done, Some(5));
                assert_eq!(f.to_chk, Some((0, 5)));
            }
            other => panic!("expected progress frame, got {other:?}"),
        }
    }

    #[test]
    fn exit_codes_classify_into_exact_failure_reasons_and_never_treat_23_or_24_as_success() {
        assert!(classify_rsync_exit(Some(0), "", false).is_ok());

        let disk_full = classify_rsync_exit(
            Some(11),
            "rsync: [receiver] write failed on \"/data/big.bin\": No space left on device (28)\nrsync error: error in file IO (code 11)",
            false,
        )
        .unwrap_err();
        assert_eq!(disk_full.key(), rk::DIRECT_RSYNC_DISK_FULL);
        assert!(disk_full.zh().contains("big.bin"));

        let perm = classify_rsync_exit(
            Some(11),
            "rsync: [receiver] mkstemp \"/data/.a.123\" failed: Permission denied (13)",
            false,
        )
        .unwrap_err();
        assert_eq!(perm.key(), rk::DIRECT_RSYNC_PERMISSION_DENIED);

        let stream_err = classify_rsync_exit(
            Some(12),
            "rsync: connection unexpectedly closed (0 bytes received so far) [sender]",
            false,
        )
        .unwrap_err();
        assert_eq!(stream_err.key(), rk::DIRECT_RSYNC_SSH_FAILED);

        let partial = classify_rsync_exit(
            Some(23),
            "rsync: [sender] send_files failed to open \"/srv/secret.key\": Permission denied (13)\nrsync error: some files/attrs were not transferred (see previous errors) (code 23)",
            false,
        )
        .unwrap_err();
        assert_eq!(partial.key(), rk::DIRECT_RSYNC_PARTIAL_FAILURE);
        assert!(partial.zh().contains("secret.key"));

        let vanished = classify_rsync_exit(
            Some(24),
            "file has vanished: \"/srv/ephemeral.tmp\"\nrsync warning: some files vanished before they could be transferred (code 24)",
            false,
        )
        .unwrap_err();
        assert_eq!(vanished.key(), rk::DIRECT_RSYNC_SOURCE_VANISHED);
        assert!(vanished.zh().contains("ephemeral.tmp"));

        let timeout_err = classify_rsync_exit(Some(30), "io timeout", false).unwrap_err();
        assert_eq!(timeout_err.key(), rk::DIRECT_RSYNC_TIMEOUT);
        for code in [12, 255] {
            let stderr =
                "Timeout, server 192.0.2.10 not responding.\r\nrsync error: unexplained error";
            let dead_link = classify_rsync_exit(Some(code), stderr, false).unwrap_err();
            assert_eq!(dead_link.key(), rk::DIRECT_RSYNC_TIMEOUT);
        }

        let prep_err = classify_rsync_exit(Some(93), "", false).unwrap_err();
        assert_eq!(prep_err.key(), rk::DIRECT_RUNNER_PREP_FAILED);
        assert!(prep_err.zh().contains("写入传输文件清单"));

        let no_exit = classify_rsync_exit(None, "", false).unwrap_err();
        assert_eq!(no_exit.key(), rk::DIRECT_RSYNC_NO_EXIT);
    }

    #[test]
    fn out_format_unescapes_octal_utf8_newlines_spaces_and_rejects_malformed() {
        assert_eq!(
            unescape_rsync_out_format("dir/plain.txt"),
            Some("dir/plain.txt".to_owned())
        );
        // 首尾空格、换行 \#012、字面反斜杠、\#134#123、UTF-8 中文
        assert_eq!(
            unescape_rsync_out_format("  line1\\#012line2\\back\\#134#123.txt "),
            Some("  line1\nline2\\back\\#123.txt ".to_owned())
        );
        assert_eq!(
            unescape_rsync_out_format("\\#344\\#270\\#255\\#346\\#226\\#207/a.bin"),
            Some("中文/a.bin".to_owned())
        );
        // `\#` 后面不是三个数字：rsync 不转义，就是文件名本身
        for literal in ["C\\#notes.txt", "a\\#99", "tail\\#"] {
            assert_eq!(unescape_rsync_out_format(literal), Some(literal.to_owned()));
        }
        // 还原不了（越界、非 UTF-8）必须返回 None（按没记录处理）
        assert_eq!(unescape_rsync_out_format("bad\\#777"), None);
        assert_eq!(unescape_rsync_out_format("bad\\#377"), None);

        let mut parser = ProgressStreamParser::new();
        let evs = parser.push_bytes(b"__ZT_OUT= dir/\\#012.txt \n");
        assert_eq!(
            evs,
            vec![ProgressStreamEvent::TouchedPath(" dir/\n.txt ".to_owned())]
        );

        // 接近 PATH_MAX 的中文路径，每字节转义成 5 个字符，也要整行收下
        let long = "中".repeat(1360);
        let mut line = b"__ZT_OUT=".to_vec();
        for b in long.bytes() {
            line.extend_from_slice(format!("\\#{b:03o}").as_bytes());
        }
        line.push(b'\n');
        assert_eq!(
            parser.push_bytes(&line),
            vec![ProgressStreamEvent::TouchedPath(long)]
        );
    }
}
