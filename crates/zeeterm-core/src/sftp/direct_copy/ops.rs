//! P3 远端辅助操作：流式万级文件扫描（不受 64 KiB 输出上限限制）、独占顶层建目录（`mkdir`）、
//! 独占顶层文件无覆盖落盘（`ln` 硬链接落位）以及 `realpath` 自包含校验。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::error::{reason_keys as rk, Reason};
use crate::sftp::direct_copy::conflict::{
    DirectScanProgress, DirectScanStage, NulScanStreamParser,
};
use crate::sftp::direct_copy::ledger::FileStamp;
use crate::sftp::direct_copy::session::{RemoteTreeEntry, SessionStepError};
use crate::sftp::direct_copy::{DirectHost, DIRECT_STREAM_TAIL_BYTES};
use crate::sftp::server_copy::shell_quote;
use crate::ssh::connection::ExecStreamKind;

/// 流式扫描 `root` 下的 `top_entries`，每扫满 250 条回调一次 `on_scan_progress`（P3 第 9 条）。
///
/// 采用 `exec_script_streaming` + [`NulScanStreamParser`] 增量解析，1 万个以上文件也不会截断或重复占内存，且随时可取消。
pub(crate) async fn scan_remote_entries_streaming(
    host: &dyn DirectHost,
    host_label: &str,
    root: &str,
    top_entries: &[String],
    stage: DirectScanStage,
    cancel: &AtomicBool,
    on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
) -> Result<Vec<RemoteTreeEntry>, SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if host.is_closed() {
        return Err(SessionStepError::Disconnected);
    }
    if top_entries.is_empty() {
        return Ok(Vec::new());
    }

    let mut quoted_tops = Vec::with_capacity(top_entries.len());
    for top in top_entries {
        let clean = top.trim_matches('/');
        if clean.is_empty() || clean.contains('\0') || clean == "." || clean == ".." {
            return Err(SessionStepError::Failed(
                Reason::new(
                    rk::DIRECT_UNSAFE_FILENAME,
                    format!("文件名或路径包含无法安全处理的内容（{top}），已拒绝开始传输"),
                )
                .with("detail", "invalid top-level entry name"),
            ));
        }
        quoted_tops.push(shell_quote(clean));
    }

    let script = format!(
        concat!(
            "# zt-op: scan-tree\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "root={quoted_root}\n",
            "if [ ! -d \"$root\" ]; then exit 0; fi\n",
            "cd -- \"$root\" || exit 2\n",
            "for item in {tops}; do\n",
            "  if [ ! -e \"$item\" ] && [ ! -L \"$item\" ]; then continue; fi\n",
            "  if [ -L \"$item\" ]; then\n",
            "    printf 'L\\0%s\\00\\00\\00\\0' \"$item\"\n",
            "  elif [ -d \"$item\" ]; then\n",
            "    find -- \"$item\" \\( -type l -printf 'L\\0%p\\00\\00\\00\\0' \\) -o \\( -type d -printf 'D\\0%p\\00\\00\\00\\0' \\) -o \\( -type f -printf 'F\\0%p\\0%s\\0%Ts\\0%Cs\\0' \\) -o \\( -printf 'S\\0%p\\00\\00\\00\\0' \\)\n",
            "  elif [ -f \"$item\" ]; then\n",
            "    stat -c 'F|%n|%s|%Y|%Z' -- \"$item\" | tr '|' '\\0'\n",
            "    printf '\\0'\n",
            "  else\n",
            "    printf 'S\\0%s\\00\\00\\00\\0' \"$item\"\n",
            "  fi\n",
            "done\n",
        ),
        quoted_root = shell_quote(root),
        tops = quoted_tops.join(" "),
    );

    let parser = Mutex::new(NulScanStreamParser::new());
    let collected: Mutex<Vec<RemoteTreeEntry>> = Mutex::new(Vec::new());
    let last_reported = std::sync::atomic::AtomicU64::new(0);

    let cap = host
        .exec_script_streaming(
            &script,
            Duration::from_secs(120),
            DIRECT_STREAM_TAIL_BYTES,
            cancel,
            &|kind, bytes| {
                if kind == ExecStreamKind::Stdout {
                    let parsed = parser
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_chunk(bytes);
                    if !parsed.is_empty() {
                        let count = {
                            let mut guard = collected.lock().unwrap_or_else(|p| p.into_inner());
                            guard.extend(parsed);
                            guard.len() as u64
                        };
                        if let Some(cb) = on_scan_progress {
                            let prev = last_reported.load(Ordering::Relaxed);
                            if count.saturating_sub(prev) >= 250 {
                                last_reported.store(count, Ordering::Relaxed);
                                cb(DirectScanProgress {
                                    stage,
                                    entries_scanned: count,
                                });
                            }
                        }
                    }
                }
            },
        )
        .await
        .map_err(|_| {
            if host.is_closed() {
                SessionStepError::Disconnected
            } else {
                SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        format!("在 {host_label} 上读取文件列表失败"),
                    )
                    .with("host", host_label)
                    .with("detail", "streaming tree scan failed"),
                )
            }
        })?;

    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(SessionStepError::Disconnected);
    }
    if cap.exit_code != Some(0) {
        return Err(SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_EXEC_FAILED,
                format!(
                    "在 {host_label} 上读取文件列表失败：{}",
                    cap.stderr_tail.trim()
                ),
            )
            .with("host", host_label)
            .with("detail", cap.stderr_tail.trim().to_owned()),
        ));
    }

    let entries = collected.into_inner().unwrap_or_else(|p| p.into_inner());
    if let Some(cb) = on_scan_progress {
        cb(DirectScanProgress {
            stage,
            entries_scanned: entries.len() as u64,
        });
    }
    Ok(entries)
}

/// 独占创建新顶层目录（P3 第 4 条）：
/// - 若 `already_owned_by_task` 为假：执行原子 `mkdir -- "$dir"`（绝不用 `-p`）；如果发现目录已存在（被别人抢先创建），
///   立刻返回 `DIRECT_EXCLUSIVE_TARGET_TAKEN` 停下重问，绝不悄悄合并进去；
/// - 若 `already_owned_by_task` 为真（上一轮就是本次任务建的，这次是重试）：确认它仍是真目录（非符号链接）即可继续写入。
pub(crate) async fn exclusive_mkdir_top_dir(
    target_host: &dyn DirectHost,
    target_label: &str,
    dir_path: &str,
    already_owned_by_task: bool,
    preserve_mode: Option<u32>,
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if target_host.is_closed() {
        return Err(SessionStepError::Disconnected);
    }

    let mode_octal = preserve_mode
        .map(|m| format!("{:o}", m & 0o0777))
        .unwrap_or_default();
    let script = format!(
        concat!(
            "# zt-op: exclusive-mkdir\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "d={quoted_dir}\n",
            "owned={owned_flag}\n",
            "mode={quoted_mode}\n",
            "if [ \"$owned\" = '1' ]; then\n",
            "  if [ -L \"$d\" ]; then printf 'RESULT=SYMLINK\\n'; exit 0; fi\n",
            "  if [ -d \"$d\" ]; then printf 'RESULT=OK\\n'; exit 0; fi\n",
            "fi\n",
            "if mkdir -- \"$d\" 2>/dev/null; then\n",
            "  if [ -n \"$mode\" ]; then chmod \"$mode\" -- \"$d\" 2>/dev/null || true; fi\n",
            "  printf 'RESULT=CREATED\\n'\n",
            "else\n",
            "  if [ -e \"$d\" ] || [ -L \"$d\" ]; then\n",
            "    printf 'RESULT=TAKEN\\n'\n",
            "  else\n",
            "    printf 'RESULT=ERR\\n'\n",
            "  fi\n",
            "fi\n",
        ),
        quoted_dir = shell_quote(dir_path),
        owned_flag = if already_owned_by_task { "'1'" } else { "'0'" },
        quoted_mode = shell_quote(&mode_octal),
    );

    let cap = target_host
        .exec_script(&script, Duration::from_secs(15), cancel)
        .await
        .map_err(|_| {
            if target_host.is_closed() {
                SessionStepError::Disconnected
            } else {
                SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        format!("在 {target_label} 上创建目录 {dir_path} 失败"),
                    )
                    .with("host", target_label)
                    .with("detail", "exclusive mkdir failed"),
                )
            }
        })?;
    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(SessionStepError::Disconnected);
    }
    if cap.stdout.contains("RESULT=CREATED") || cap.stdout.contains("RESULT=OK") {
        return Ok(());
    }
    if cap.stdout.contains("RESULT=SYMLINK") {
        return Err(SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_TARGET_SYMLINK_DIR,
                format!("目标路径上存在符号链接目录（{dir_path}），已拒绝传输"),
            )
            .with("path", dir_path),
        ));
    }
    if cap.stdout.contains("RESULT=TAKEN") {
        return Err(SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_EXCLUSIVE_TARGET_TAKEN,
                format!(
                    "目标 {dir_path} 在开始传输前已被其他操作创建，已停止传输，请重新选择同名处理方式"
                ),
            )
            .with("target", dir_path),
        ));
    }
    Err(SessionStepError::Failed(
        Reason::new(
            rk::DIRECT_EXEC_FAILED,
            format!("在 {target_label} 上创建目录 {dir_path} 失败"),
        )
        .with("host", target_label)
        .with("detail", cap.stderr.trim().to_owned()),
    ))
}

pub(crate) fn parse_stamp_spec(spec: &str) -> Option<FileStamp> {
    let mut parts = spec.trim().split('|');
    let size: u64 = parts.next()?.trim().parse().ok()?;
    let (mtime_sec, mtime_nsec) = parse_sec_nsec(parts.next()?)?;
    let (ctime_sec, ctime_nsec) = parse_sec_nsec(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(FileStamp {
        size,
        mtime_sec,
        mtime_nsec,
        ctime_sec,
        ctime_nsec,
    })
}

pub(crate) fn parse_sec_nsec(raw: &str) -> Option<(i64, u32)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.split_once('.') {
        Some((sec_part, frac_part)) => {
            let sec: i64 = sec_part.parse().ok()?;
            if !frac_part.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let mut nine = String::with_capacity(9);
            for ch in frac_part.chars().take(9) {
                nine.push(ch);
            }
            while nine.len() < 9 {
                nine.push('0');
            }
            let nsec: u32 = nine.parse().ok()?;
            Some((sec, nsec))
        }
        None => {
            let sec: i64 = trimmed.parse().ok()?;
            Some((sec, 0))
        }
    }
}

/// 顶层新文件 / 改名文件的独占无覆盖落位（P3 第 4 条、H5、H17 与 H13.5）：
/// - 必须使用 `ln -T -- "$st" "$fn"`，将最后一个参数严格视为准确目标文件名：
///   即使别人抢先在同一路径建了**目录**或**指向目录的符号链接**，`ln -T` 也必定失败而绝不会把文件塞进该目录里；
/// - 落位成功后立即读回落地文件的 `(size, mtime, ctime)` 快照，供会话当场写入 `CompletionLedger`（H5：落位成功一个就记一个）；
/// - 若因目标已存在（文件、目录、链接）失败：删掉 `staged_path`、保留目标原样不动，返回 `DIRECT_EXCLUSIVE_TARGET_TAKEN`；
/// - 若目标并不存在但 `ln -T` 失败（如目标文件系统不支持硬链接，H13.5）：**保留 `staged_path` 暂存文件给重试用**，
///   并返回 `DIRECT_LINK_UNSUPPORTED` 明确说明原因。
pub(crate) async fn exclusive_link_staged_file(
    target_host: &dyn DirectHost,
    target_label: &str,
    staged_path: &str,
    final_path: &str,
    cancel: &AtomicBool,
) -> Result<Option<FileStamp>, SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if target_host.is_closed() {
        return Err(SessionStepError::Disconnected);
    }

    let script = format!(
        concat!(
            "# zt-op: exclusive-link-file\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "st={quoted_staged}\n",
            "fn={quoted_final}\n",
            "if [ ! -f \"$st\" ] || [ -L \"$st\" ]; then printf 'RESULT=MISSING_STAGE\\n'; exit 0; fi\n",
            "if err_msg=$(ln -T -- \"$st\" \"$fn\" 2>&1); then\n",
            "  rm -f -- \"$st\" 2>/dev/null || true\n",
            "  stamp=$(find \"$fn\" -maxdepth 0 -type f -printf '%s|%T@|%C@' 2>/dev/null || stat -c '%s|%Y|%Z' -- \"$fn\" 2>/dev/null || printf '')\n",
            "  if [ -n \"$stamp\" ]; then printf 'STAMP=%s\\n' \"$stamp\"; fi\n",
            "  printf 'RESULT=LINKED\\n'\n",
            "else\n",
            "  if [ -e \"$fn\" ] || [ -L \"$fn\" ]; then\n",
            "    rm -f -- \"$st\" 2>/dev/null || true\n",
            "    printf 'RESULT=TAKEN\\n'\n",
            "  else\n",
            "    clean_err=$(printf '%s' \"$err_msg\" | tr '\\r\\n' '  ')\n",
            "    printf 'RESULT=LINK_UNSUPPORTED\\nDETAIL=%s\\n' \"$clean_err\"\n",
            "  fi\n",
            "fi\n",
        ),
        quoted_staged = shell_quote(staged_path),
        quoted_final = shell_quote(final_path),
    );

    let cap = target_host
        .exec_script(&script, Duration::from_secs(15), cancel)
        .await
        .map_err(|_| {
            if target_host.is_closed() {
                SessionStepError::Disconnected
            } else {
                SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        format!("在 {target_label} 上落盘文件 {final_path} 失败"),
                    )
                    .with("host", target_label)
                    .with("detail", "exclusive link failed"),
                )
            }
        })?;
    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(SessionStepError::Disconnected);
    }
    if cap.stdout.contains("RESULT=LINKED") {
        let parsed_stamp = cap
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("STAMP="))
            .and_then(parse_stamp_spec);
        return Ok(parsed_stamp);
    }
    if cap.stdout.contains("RESULT=TAKEN") {
        return Err(SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_EXCLUSIVE_TARGET_TAKEN,
                format!(
                    "目标 {final_path} 在开始传输前已被其他操作创建，已停止传输，请重新选择同名处理方式"
                ),
            )
            .with("target", final_path),
        ));
    }
    if cap.stdout.contains("RESULT=LINK_UNSUPPORTED") {
        let raw_detail = cap
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("DETAIL="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("hard link failed");
        return Err(SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_LINK_UNSUPPORTED,
                format!(
                    "在 {target_label} 上为 {final_path} 创建硬链接落盘失败（目标文件系统可能不支持硬链接：{raw_detail}），暂存文件已保留供重试"
                ),
            )
            .with("host", target_label)
            .with("target", final_path)
            .with("detail", raw_detail.to_owned()),
        ));
    }
    Err(SessionStepError::Failed(
        Reason::new(
            rk::DIRECT_EXEC_FAILED,
            format!("在 {target_label} 上落盘文件 {final_path} 失败"),
        )
        .with("host", target_label)
        .with("detail", cap.stdout.trim().to_owned()),
    ))
}

/// 解析远端路径的真实位置（`readlink -f` / `realpath`）及 `boot_id`，用于防同机/共享存储复制进自己里面（P3 第 7 条）。
pub(crate) async fn resolve_remote_realpath_and_boot_id(
    host: &dyn DirectHost,
    path: &str,
    cancel: &AtomicBool,
) -> Option<(String, String)> {
    if host.is_closed() || cancel.load(Ordering::SeqCst) {
        return None;
    }
    let script = format!(
        concat!(
            "# zt-op: realpath-boot\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "p={q}\n",
            "rp=$(readlink -f -- \"$p\" 2>/dev/null || realpath -- \"$p\" 2>/dev/null || printf '%s' \"$p\")\n",
            "bid=''\n",
            "if [ -r /proc/sys/kernel/random/boot_id ]; then\n",
            "  bid=$(tr -d ' \\t\\r\\n' </proc/sys/kernel/random/boot_id 2>/dev/null)\n",
            "fi\n",
            "printf 'REAL=%s\\nBOOT=%s\\n' \"$rp\" \"$bid\"\n",
        ),
        q = shell_quote(path),
    );
    let cap = host
        .exec_script(&script, Duration::from_secs(10), cancel)
        .await
        .ok()?;
    if cap.exit_code != Some(0) || cap.timed_out || cap.cancelled {
        return None;
    }
    let mut rp = String::new();
    let mut bid = String::new();
    for line in cap.stdout.lines() {
        if let Some(v) = line.strip_prefix("REAL=") {
            rp = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("BOOT=") {
            bid = v.trim().to_owned();
        }
    }
    (!rp.is_empty()).then_some((rp, bid))
}

/// H14：重传顶层改名单文件（或已落盘独占顶层单文件）时，先由 `rsync` 传进暂存目录 `staged_path`，
/// 再在目标机上核对最终副本 `final_path` 仍是上一轮本任务落盘的快照 `expected_target`（普通文件、非链接、
/// `(size, mtime, ctime)` 一致），核对通过后以 `mv -f -- "$st" "$fn"` 原子替换副本，绝不碰原文件！
pub(crate) async fn replace_verified_staged_file(
    target_host: &dyn DirectHost,
    target_label: &str,
    staged_path: &str,
    final_path: &str,
    dst_rel: &str,
    expected_target: FileStamp,
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if target_host.is_closed() {
        return Err(SessionStepError::Disconnected);
    }

    let expected_spec = format!(
        "{}|{}.{:09}|{}.{:09}",
        expected_target.size,
        expected_target.mtime_sec,
        expected_target.mtime_nsec,
        expected_target.ctime_sec,
        expected_target.ctime_nsec
    );

    let script = format!(
        concat!(
            "# zt-op: replace-verified-staged-file\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "st={quoted_staged}\n",
            "fn={quoted_final}\n",
            "exp={quoted_exp}\n",
            "if [ ! -f \"$st\" ] || [ -L \"$st\" ]; then printf 'RESULT=MISSING_STAGE\\n'; exit 0; fi\n",
            "if [ -L \"$fn\" ] || [ ! -f \"$fn\" ]; then\n",
            "  rm -f -- \"$st\" 2>/dev/null || true\n",
            "  printf 'RESULT=CHANGED\\n'\n",
            "  exit 0\n",
            "fi\n",
            "norm_ts() {{\n",
            "  case \"$1\" in\n",
            "    *.*)\n",
            "      sec=${{1%%.*}}\n",
            "      frac=\"${{1#*.}}000000000\"\n",
            "      frac=$(printf '%.9s' \"$frac\")\n",
            "      printf '%s.%s' \"$sec\" \"$frac\"\n",
            "      ;;\n",
            "    *)\n",
            "      printf '%s.000000000' \"$1\"\n",
            "      ;;\n",
            "  esac\n",
            "}}\n",
            "if [ \"{exp_nsecs_zero}\" = '1' ]; then\n",
            "  raw=$(find \"$fn\" -maxdepth 0 -type f -printf '%s|%Ts|%Cs' 2>/dev/null || stat -c '%s|%Y|%Z' -- \"$fn\" 2>/dev/null || printf '')\n",
            "else\n",
            "  raw=$(find \"$fn\" -maxdepth 0 -type f -printf '%s|%T@|%C@' 2>/dev/null || stat -c '%s|%Y|%Z' -- \"$fn\" 2>/dev/null || printf '')\n",
            "fi\n",
            "sz=${{raw%%|*}}\n",
            "rest=${{raw#*|}}\n",
            "mt=${{rest%%|*}}\n",
            "ct=${{rest#*|}}\n",
            "cur=\"$sz|$(norm_ts \"$mt\")|$(norm_ts \"$ct\")\"\n",
            "if [ \"$cur\" != \"$exp\" ]; then\n",
            "  rm -f -- \"$st\" 2>/dev/null || true\n",
            "  printf 'RESULT=CHANGED\\n'\n",
            "  exit 0\n",
            "fi\n",
            "if mv -f -- \"$st\" \"$fn\" 2>/dev/null; then\n",
            "  printf 'RESULT=REPLACED\\n'\n",
            "else\n",
            "  rm -f -- \"$st\" 2>/dev/null || true\n",
            "  printf 'RESULT=ERR\\n'\n",
            "fi\n",
        ),
        quoted_staged = shell_quote(staged_path),
        quoted_final = shell_quote(final_path),
        quoted_exp = shell_quote(&expected_spec),
        exp_nsecs_zero = if expected_target.mtime_nsec == 0 && expected_target.ctime_nsec == 0 {
            "1"
        } else {
            "0"
        },
    );

    let cap = target_host
        .exec_script(&script, Duration::from_secs(15), cancel)
        .await
        .map_err(|_| {
            if target_host.is_closed() {
                SessionStepError::Disconnected
            } else {
                SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        format!("在 {target_label} 上更新文件 {final_path} 失败"),
                    )
                    .with("host", target_label)
                    .with("detail", "replace verified staged file failed"),
                )
            }
        })?;
    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(SessionStepError::Disconnected);
    }
    if cap.stdout.contains("RESULT=REPLACED") {
        return Ok(());
    }
    if cap.stdout.contains("RESULT=CHANGED") {
        return Err(SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_RECONNECT_TARGET_CHANGED,
                format!("覆盖前发现目标文件 {dst_rel} 已被外部修改，已停止覆盖"),
            )
            .with("detail", dst_rel.to_owned()),
        ));
    }
    Err(SessionStepError::Failed(
        Reason::new(
            rk::DIRECT_EXEC_FAILED,
            format!("在 {target_label} 上更新文件 {final_path} 失败"),
        )
        .with("host", target_label)
        .with("detail", cap.stdout.trim().to_owned()),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::sftp::direct_copy::real_sh::{PosixTempDir, RealLocalShHost};

    #[tokio::test]
    async fn h17_real_sh_exclusive_link_rejects_file_dir_and_dir_symlink_without_touching_target() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host = tmp.host();
        let root = &tmp.posix_path;
        let cancel = AtomicBool::new(false);

        // 1. 目标不存在 -> 正常落位，暂存文件被清掉
        let staged_ok = format!("{root}/stage_ok");
        let final_ok = format!("{root}/landed.txt");
        let c = host.run_sync(&format!(
            "printf 'fresh-bytes' > {}",
            shell_quote(&staged_ok)
        ));
        assert_eq!(c.exit_code, Some(0));
        exclusive_link_staged_file(host, "srv-b", &staged_ok, &final_ok, &cancel)
            .await
            .expect("link onto fresh target must succeed");
        let check_ok = host.run_sync(&format!(
            "[ ! -e {st} ] && cat -- {fn_p}",
            st = shell_quote(&staged_ok),
            fn_p = shell_quote(&final_ok)
        ));
        assert_eq!(check_ok.exit_code, Some(0));
        assert_eq!(check_ok.stdout, "fresh-bytes");

        // 2. 目标已被抢先建为同名普通文件 -> 报已被占用，原文件内容分毫未动
        let staged_f = format!("{root}/stage_file");
        let final_f = format!("{root}/taken_file.txt");
        let c = host.run_sync(&format!(
            "printf 'new-content' > {} && printf 'user-original' > {}",
            shell_quote(&staged_f),
            shell_quote(&final_f)
        ));
        assert_eq!(c.exit_code, Some(0));
        match exclusive_link_staged_file(host, "srv-b", &staged_f, &final_f, &cancel).await {
            Err(SessionStepError::Failed(r)) => {
                assert_eq!(r.key(), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
            }
            other => panic!("expected TAKEN on existing file, got {:?}", other.is_ok()),
        }
        let check_f = host.run_sync(&format!("cat -- {}", shell_quote(&final_f)));
        assert_eq!(check_f.stdout, "user-original");

        // 3. 目标已被抢先建为同名目录 -> 必须报已被占用，绝不能把文件塞进目录里面！
        let staged_d = format!("{root}/stage_dir");
        let final_d = format!("{root}/taken_dir");
        let c = host.run_sync(&format!(
            "printf 'sneaky' > {} && mkdir -- {}",
            shell_quote(&staged_d),
            shell_quote(&final_d)
        ));
        assert_eq!(c.exit_code, Some(0));
        match exclusive_link_staged_file(host, "srv-b", &staged_d, &final_d, &cancel).await {
            Err(SessionStepError::Failed(r)) => {
                assert_eq!(r.key(), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
            }
            other => panic!(
                "expected TAKEN on existing directory, got {:?}",
                other.is_ok()
            ),
        }
        let check_d = host.run_sync(&format!(
            "[ -d {d} ] && ls -A -- {d}",
            d = shell_quote(&final_d)
        ));
        assert_eq!(check_d.exit_code, Some(0));
        assert!(
            check_d.stdout.trim().is_empty(),
            "目录里面绝不能被塞进任何文件，实际: {:?}",
            check_d.stdout
        );

        // 4. 目标是指向目录的符号链接 -> 同样必须报已被占用，原链接与所指目录内容完全不变！
        let staged_s = format!("{root}/stage_sym");
        let real_sub = format!("{root}/real_user_dir");
        let final_s = format!("{root}/sym_to_dir");
        let c = host.run_sync(&format!(
            "printf 'sneaky-sym' > {st} && mkdir -- {sub} && ln -s -- {sub} {sym} && [ -L {sym} ]",
            st = shell_quote(&staged_s),
            sub = shell_quote(&real_sub),
            sym = shell_quote(&final_s),
        ));
        assert_eq!(
            c.exit_code,
            Some(0),
            "symlink setup failed: {}",
            c.stderr.trim()
        );
        match exclusive_link_staged_file(host, "srv-b", &staged_s, &final_s, &cancel).await {
            Err(SessionStepError::Failed(r)) => {
                assert_eq!(r.key(), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
            }
            other => panic!(
                "expected TAKEN on symlink to directory, got {:?}",
                other.is_ok()
            ),
        }
        let check_s = host.run_sync(&format!(
            "[ -L {sym} ] && ls -A -- {sub}",
            sym = shell_quote(&final_s),
            sub = shell_quote(&real_sub),
        ));
        assert_eq!(check_s.exit_code, Some(0));
        assert!(
            check_s.stdout.trim().is_empty(),
            "符号链接指向的目录里绝不能出现新文件，实际: {:?}",
            check_s.stdout
        );
    }

    #[tokio::test]
    async fn h13_5_real_sh_hard_link_unsupported_keeps_staged_file_and_reports_reason() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host_dir = tempfile::tempdir().expect("tempdir");
        let fake_ln = host_dir.path().join("ln");
        std::fs::write(
            &fake_ln,
            "#!/bin/sh\nprintf 'ln: failed to create hard link: Operation not permitted\\n' >&2\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fake_ln).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_ln, perms).unwrap();
        }

        let Some(base_host) = RealLocalShHost::try_new() else {
            return;
        };
        let host = base_host.with_prepended_bin_dir(host_dir.path().to_path_buf());
        let root = &tmp.posix_path;
        let staged = format!("{root}/keep_me.stage");
        let final_p = format!("{root}/fat_target.bin");
        let c = tmp.host().run_sync(&format!(
            "printf 'precious-data' > {}",
            shell_quote(&staged)
        ));
        assert_eq!(c.exit_code, Some(0));

        let cancel = AtomicBool::new(false);
        match exclusive_link_staged_file(&host, "srv-b", &staged, &final_p, &cancel).await {
            Err(SessionStepError::Failed(r)) => {
                assert_eq!(r.key(), rk::DIRECT_LINK_UNSUPPORTED);
                assert!(
                    r.zh().contains("Operation not permitted"),
                    "reason: {}",
                    r.zh()
                );
            }
            other => panic!("expected DIRECT_LINK_UNSUPPORTED, got {:?}", other.is_ok()),
        }

        // 暂存文件必须保留在目标上供后续重试，不能被误删！
        let check_kept = tmp.host().run_sync(&format!(
            "[ -f {st} ] && cat -- {st}",
            st = shell_quote(&staged)
        ));
        assert_eq!(check_kept.exit_code, Some(0));
        assert_eq!(check_kept.stdout, "precious-data");
    }

    #[tokio::test]
    async fn h17_real_sh_probe_detects_whether_ln_supports_dash_t() {
        let Some(real_host) = RealLocalShHost::try_new() else {
            return;
        };
        let probe_ln_t_snippet = concat!(
            "has_ln_t=0\n",
            "lnt_dir=$(mktemp -d \"${TMPDIR:-/tmp}/.zeeterm-lnt-XXXXXX\" 2>/dev/null || printf '')\n",
            "if [ -n \"$lnt_dir\" ] && [ -d \"$lnt_dir\" ]; then\n",
            "  : > \"$lnt_dir/a\" 2>/dev/null || true\n",
            "  mkdir -- \"$lnt_dir/sub\" 2>/dev/null || true\n",
            "  if ln -T -- \"$lnt_dir/a\" \"$lnt_dir/b\" 2>/dev/null && ! ln -T -- \"$lnt_dir/a\" \"$lnt_dir/sub\" 2>/dev/null && [ ! -e \"$lnt_dir/sub/a\" ]; then\n",
            "    has_ln_t=1\n",
            "  fi\n",
            "  rm -rf -- \"$lnt_dir\" 2>/dev/null || true\n",
            "fi\n",
            "printf 'HAS_LN_T=%s\\n' \"$has_ln_t\"\n",
        );
        let ok_cap = real_host.run_sync(probe_ln_t_snippet);
        assert_eq!(ok_cap.exit_code, Some(0));
        assert_eq!(ok_cap.stdout.trim(), "HAS_LN_T=1");

        // 模拟不支持 -T 的旧版 ln
        let host_dir = tempfile::tempdir().expect("tempdir");
        let legacy_ln = host_dir.path().join("ln");
        std::fs::write(
            &legacy_ln,
            "#!/bin/sh\nfor arg in \"$@\"; do [ \"$arg\" = '-T' ] && { printf 'ln: invalid option -- T\\n' >&2; exit 1; }; done\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&legacy_ln).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&legacy_ln, perms).unwrap();
        }
        let legacy_host = real_host.with_prepended_bin_dir(host_dir.path().to_path_buf());
        let bad_cap = legacy_host.run_sync(probe_ln_t_snippet);
        assert_eq!(bad_cap.exit_code, Some(0));
        assert_eq!(bad_cap.stdout.trim(), "HAS_LN_T=0");
    }
}
