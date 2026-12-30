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

/// 顶层新文件 / 改名文件的独占无覆盖落位（P3 第 4 条 & P0 报告：`ln` 硬链接遇到已存在同名项必定失败、绝不覆盖）：
/// 把已传到 `staged_path` 的文件以 `ln -- "$staged" "$final" && rm -f -- "$staged"` 原子落位；
/// 若检查之后别人抢先创建了 `final_path`，则删掉 `staged_path`、保留别人的文件不动，并返回 `DIRECT_EXCLUSIVE_TARGET_TAKEN`。
pub(crate) async fn exclusive_link_staged_file(
    target_host: &dyn DirectHost,
    target_label: &str,
    staged_path: &str,
    final_path: &str,
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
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
            "if ln -- \"$st\" \"$fn\" 2>/dev/null; then\n",
            "  rm -f -- \"$st\" 2>/dev/null || true\n",
            "  printf 'RESULT=LINKED\\n'\n",
            "else\n",
            "  rm -f -- \"$st\" 2>/dev/null || true\n",
            "  if [ -e \"$fn\" ] || [ -L \"$fn\" ]; then\n",
            "    printf 'RESULT=TAKEN\\n'\n",
            "  else\n",
            "    printf 'RESULT=ERR\\n'\n",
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
        return Ok(());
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
