//! P3 远端辅助操作：流式万级文件扫描（不受 64 KiB 输出上限限制）、独占顶层建目录（`mkdir`）、
//! 暂存文件的落位（新文件不覆盖，覆盖前核对目标）以及 `realpath` 自包含校验。

use std::collections::HashMap;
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
use crate::ssh::connection::{ExecCapture, ExecStreamKind};

/// 默认的目录树流式扫描「无新输出」空闲超时时长（120 秒，持续有输出时不超时，H12.1）。
pub(crate) const DEFAULT_SCAN_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// H12.1：连接仍在线时的步骤超时一律按失败处理并写明是哪一步超时；仅当连接确实已断开时才按断线转 `StatusUnknown`。
pub(crate) fn step_timeout_or_disconnected(
    host: &dyn DirectHost,
    host_label: &str,
    step_zh: &str,
    step_en: &'static str,
) -> SessionStepError {
    if host.is_closed() {
        SessionStepError::Disconnected
    } else {
        SessionStepError::Failed(
            Reason::new(
                rk::DIRECT_STEP_TIMEOUT,
                format!("在 {host_label} 上{step_zh}超时无响应"),
            )
            .with("host", host_label)
            .with("step_en", step_en),
        )
    }
}

/// 流式扫描 `root` 下的 `top_entries`，每扫满 250 条回调一次 `on_scan_progress`（P3 第 9 条 & H12.1）。
///
/// 采用 `exec_script_streaming`（按「多久没有新输出」判空闲超时）+ [`NulScanStreamParser`] 增量解析，
/// 1 万个以上文件也不会截断或重复占内存，持续输出超过 120 秒也不会误判超时，且随时可取消。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn scan_remote_entries_streaming(
    host: &dyn DirectHost,
    host_label: &str,
    root: &str,
    top_entries: &[String],
    stage: DirectScanStage,
    idle_timeout: Duration,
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
            "scan_err=0\n",
            "for item in {tops}; do\n",
            "  rel=\"./$item\"\n",
            "  if [ ! -e \"$rel\" ] && [ ! -L \"$rel\" ]; then continue; fi\n",
            "  if [ -d \"$rel\" ] && [ ! -L \"$rel\" ]; then\n",
            "    if ! find \"$rel\" \\( -type l -printf 'L\\000%p\\0000\\0000\\0000\\0000\\000' \\) -o \\( -type d -printf 'D\\000%p\\0000\\000%T@\\000%C@\\000%m\\000' \\) -o \\( -type f -printf 'F\\000%p\\000%s\\000%T@\\000%C@\\000%m\\000' \\) -o \\( -printf 'S\\000%p\\0000\\0000\\0000\\0000\\000' \\); then\n",
            "      printf 'scan failed under %s\\n' \"$item\" >&2\n",
            "      scan_err=1\n",
            "    fi\n",
            "  else\n",
            "    if ! find \"$rel\" -maxdepth 0 \\( -type l -printf 'L\\000%p\\0000\\0000\\0000\\0000\\000' \\) -o \\( -type f -printf 'F\\000%p\\000%s\\000%T@\\000%C@\\000%m\\000' \\) -o \\( -printf 'S\\000%p\\0000\\0000\\0000\\0000\\000' \\); then\n",
            "      printf 'scan failed on %s\\n' \"$item\" >&2\n",
            "      scan_err=1\n",
            "    fi\n",
            "  fi\n",
            "done\n",
            "exit \"$scan_err\"\n",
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
            Some(idle_timeout),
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
        return Err(step_timeout_or_disconnected(
            host,
            host_label,
            "扫描文件列表",
            "scanning the file list",
        ));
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

    parser
        .into_inner()
        .unwrap_or_else(|p| p.into_inner())
        .finish(host_label)
        .map_err(SessionStepError::Failed)?;

    let entries = collected.into_inner().unwrap_or_else(|p| p.into_inner());
    if let Some(cb) = on_scan_progress {
        cb(DirectScanProgress {
            stage,
            entries_scanned: entries.len() as u64,
        });
    }
    Ok(entries)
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

/// H11：批量解析多个远端路径的真实位置（`readlink -f` / `realpath`）及 `boot_id`（每批最多 200 个，批间可取消）。
pub(crate) async fn resolve_remote_realpaths_and_boot_id_batch(
    host: &dyn DirectHost,
    paths: &[String],
    cancel: &AtomicBool,
) -> Option<(Vec<String>, String)> {
    if paths.is_empty() {
        return Some((Vec::new(), String::new()));
    }
    if host.is_closed() || cancel.load(Ordering::SeqCst) {
        return None;
    }
    let mut resolved = vec![String::new(); paths.len()];
    let mut boot_id = String::new();

    for (chunk_idx, chunk) in paths.chunks(200).enumerate() {
        if host.is_closed() || cancel.load(Ordering::SeqCst) {
            return None;
        }
        let base = chunk_idx * 200;
        let mut body = String::from(concat!(
            "# zt-op: realpath-boot-batch\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "bid=''\n",
            "if [ -r /proc/sys/kernel/random/boot_id ]; then\n",
            "  bid=$(tr -d ' \\t\\r\\n' </proc/sys/kernel/random/boot_id 2>/dev/null)\n",
            "fi\n",
            "printf 'BOOT=%s\\n' \"$bid\"\n",
        ));
        for (offset, path) in chunk.iter().enumerate() {
            let idx = base + offset;
            body.push_str(&format!(
                "p={q}\nrp=$(readlink -f -- \"$p\" 2>/dev/null || realpath -- \"$p\" 2>/dev/null || printf '%s' \"$p\")\nprintf 'ITEM={idx}\\t%s\\n' \"$rp\"\n",
                q = shell_quote(path),
            ));
        }
        let cap = host
            .exec_script(&body, Duration::from_secs(15), cancel)
            .await
            .ok()?;
        if cap.exit_code != Some(0) || cap.timed_out || cap.cancelled {
            return None;
        }
        for line in cap.stdout.lines() {
            if let Some(v) = line.strip_prefix("BOOT=") {
                if boot_id.is_empty() {
                    boot_id = v.trim().to_owned();
                }
            } else if let Some(rest) = line.strip_prefix("ITEM=") {
                if let Some((idx_s, rp)) = rest.split_once('\t') {
                    if let Ok(idx) = idx_s.parse::<usize>() {
                        if idx < resolved.len() {
                            resolved[idx] = rp.trim().to_owned();
                        }
                    }
                }
            }
        }
    }
    if resolved.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some((resolved, boot_id))
}

/// 批量独占创建顶层目录的请求项：`((src_top, dir_abs), already_owned_by_task, initial_mode)`。
pub(crate) struct ExclusiveMkdirRequest {
    pub src_top: String,
    pub dir_path: String,
    pub already_owned_by_task: bool,
    pub initial_mode: Option<u32>,
}

/// H11 + H10：批量独占创建新顶层目录 / 改名顶层目录（每批最多 200 个，批间可取消）。
/// 返回已成功确认/创建的 `dir_path` 列表，以及（若中途某一项遇到 `TAKEN` / `SYMLINK` / `ERR`）对应的 `(src_top, SessionStepError)`。
pub(crate) async fn exclusive_mkdir_top_dirs_batch(
    target_host: &dyn DirectHost,
    target_label: &str,
    requests: &[ExclusiveMkdirRequest],
    cancel: &AtomicBool,
) -> (Vec<String>, Option<(String, SessionStepError)>) {
    let mut created_dirs = Vec::with_capacity(requests.len());
    if requests.is_empty() {
        return (created_dirs, None);
    }

    for (chunk_idx, chunk) in requests.chunks(200).enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return (
                created_dirs,
                Some((String::new(), SessionStepError::Cancelled)),
            );
        }
        if target_host.is_closed() {
            return (
                created_dirs,
                Some((String::new(), SessionStepError::Disconnected)),
            );
        }
        let base = chunk_idx * 200;
        let mut script = String::from(concat!(
            "# zt-op: exclusive-mkdir-batch\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "do_one() {\n",
            "  idx=\"$1\"; d=\"$2\"; owned=\"$3\"; mode=\"$4\"\n",
            "  if [ \"$owned\" = '1' ]; then\n",
            "    if [ -L \"$d\" ]; then printf 'ITEM=%s|SYMLINK\\n' \"$idx\"; return 1; fi\n",
            "    if [ -d \"$d\" ]; then printf 'ITEM=%s|OK\\n' \"$idx\"; return 0; fi\n",
            "  fi\n",
            "  if mkdir -- \"$d\" 2>/dev/null; then\n",
            "    if [ -n \"$mode\" ]; then chmod \"$mode\" -- \"$d\" 2>/dev/null || true; fi\n",
            "    printf 'ITEM=%s|CREATED\\n' \"$idx\"\n",
            "    return 0\n",
            "  else\n",
            "    if [ -e \"$d\" ] || [ -L \"$d\" ]; then\n",
            "      printf 'ITEM=%s|TAKEN\\n' \"$idx\"\n",
            "    else\n",
            "      printf 'ITEM=%s|ERR\\n' \"$idx\"\n",
            "    fi\n",
            "    return 1\n",
            "  fi\n",
            "}\n",
        ));
        for (offset, req) in chunk.iter().enumerate() {
            let idx = base + offset;
            let mode_octal = req
                .initial_mode
                .map(|m| format!("{:o}", m & 0o0777))
                .unwrap_or_default();
            script.push_str(&format!(
                "do_one {idx} {qd} {owned} {qm} || exit 0\n",
                qd = shell_quote(&req.dir_path),
                owned = if req.already_owned_by_task {
                    "'1'"
                } else {
                    "'0'"
                },
                qm = shell_quote(&mode_octal),
            ));
        }

        let cap = match target_host
            .exec_script(&script, Duration::from_secs(30), cancel)
            .await
        {
            Ok(c) => c,
            Err(_) => {
                let err = if target_host.is_closed() {
                    SessionStepError::Disconnected
                } else {
                    SessionStepError::Failed(
                        Reason::new(
                            rk::DIRECT_EXEC_FAILED,
                            format!("在 {target_label} 上创建目标目录失败"),
                        )
                        .with("host", target_label)
                        .with("detail", "exclusive mkdir batch failed"),
                    )
                };
                return (created_dirs, Some((String::new(), err)));
            }
        };
        if cap.cancelled || cancel.load(Ordering::SeqCst) {
            return (
                created_dirs,
                Some((String::new(), SessionStepError::Cancelled)),
            );
        }
        if cap.timed_out {
            return (
                created_dirs,
                Some((
                    String::new(),
                    step_timeout_or_disconnected(
                        target_host,
                        target_label,
                        "创建目标目录",
                        "creating target directories",
                    ),
                )),
            );
        }

        let mut handled_in_chunk = 0usize;
        for line in cap.stdout.lines() {
            let Some(rest) = line.strip_prefix("ITEM=") else {
                continue;
            };
            let Some((idx_s, status)) = rest.split_once('|') else {
                continue;
            };
            let Ok(idx) = idx_s.parse::<usize>() else {
                continue;
            };
            let Some(req) = requests.get(idx) else {
                continue;
            };
            match status.trim() {
                "CREATED" | "OK" => {
                    created_dirs.push(req.dir_path.clone());
                    handled_in_chunk += 1;
                }
                "SYMLINK" => {
                    return (
                        created_dirs,
                        Some((
                            req.src_top.clone(),
                            SessionStepError::Failed(
                                Reason::new(
                                    rk::DIRECT_TARGET_SYMLINK_DIR,
                                    format!(
                                        "目标路径上存在符号链接目录（{}），已拒绝传输",
                                        req.dir_path
                                    ),
                                )
                                .with("path", &req.dir_path),
                            ),
                        )),
                    );
                }
                "TAKEN" => {
                    return (
                        created_dirs,
                        Some((
                            req.src_top.clone(),
                            SessionStepError::Failed(
                                Reason::new(
                                    rk::DIRECT_EXCLUSIVE_TARGET_TAKEN,
                                    format!(
                                        "目标 {} 在开始传输前已被其他操作创建，已停止传输，请重新选择同名处理方式",
                                        req.dir_path
                                    ),
                                )
                                .with("target", &req.dir_path),
                            ),
                        )),
                    );
                }
                _ => {
                    return (
                        created_dirs,
                        Some((
                            req.src_top.clone(),
                            SessionStepError::Failed(
                                Reason::new(
                                    rk::DIRECT_EXEC_FAILED,
                                    format!("在 {target_label} 上创建目录 {} 失败", req.dir_path),
                                )
                                .with("host", target_label)
                                .with("detail", cap.stderr.trim().to_owned()),
                            ),
                        )),
                    );
                }
            }
        }
        if handled_in_chunk != chunk.len() {
            let failed_req = &chunk[handled_in_chunk.min(chunk.len() - 1)];
            return (
                created_dirs,
                Some((
                    failed_req.src_top.clone(),
                    SessionStepError::Failed(
                        Reason::new(
                            rk::DIRECT_EXEC_FAILED,
                            format!("在 {target_label} 上创建目录 {} 失败", failed_req.dir_path),
                        )
                        .with("host", target_label)
                        .with("detail", cap.stderr.trim().to_owned()),
                    ),
                )),
            );
        }
    }

    (created_dirs, None)
}

/// H10 + H11：传输完目录内文件后，批量将新建/改名顶层目录的权限设为源目录权限（去掉 `setuid`/`setgid`/`sticky` 特殊位）。
pub(crate) async fn chmod_top_dirs_batch(
    target_host: &dyn DirectHost,
    target_label: &str,
    dir_modes: &[(String, u32)],
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    if dir_modes.is_empty() {
        return Ok(());
    }
    for chunk in dir_modes.chunks(200) {
        if cancel.load(Ordering::SeqCst) {
            return Err(SessionStepError::Cancelled);
        }
        if target_host.is_closed() {
            return Err(SessionStepError::Disconnected);
        }
        let mut script = String::from(concat!(
            "# zt-op: chmod-top-dirs-batch\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
        ));
        for (dir_abs, raw_mode) in chunk {
            let safe_mode = format!("{:04o}", raw_mode & 0o0777);
            script.push_str(&format!(
                "if [ ! -L {qd} ] && [ -d {qd} ]; then chmod {qm} -- {qd} || exit 2; fi\n",
                qd = shell_quote(dir_abs),
                qm = shell_quote(&safe_mode),
            ));
        }
        script.push_str("printf 'CHMOD_OK=1\\n'\n");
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
                            format!("在 {target_label} 上设置新建顶层目录权限失败"),
                        )
                        .with("host", target_label)
                        .with("detail", "chmod top dirs failed"),
                    )
                }
            })?;
        if cap.cancelled || cancel.load(Ordering::SeqCst) {
            return Err(SessionStepError::Cancelled);
        }
        if cap.timed_out {
            return Err(step_timeout_or_disconnected(
                target_host,
                target_label,
                "设置新建顶层目录权限",
                "setting permissions on new top-level directories",
            ));
        }
        if cap.exit_code != Some(0) {
            return Err(SessionStepError::Failed(
                Reason::new(
                    rk::DIRECT_EXEC_FAILED,
                    format!(
                        "在 {target_label} 上设置新建顶层目录权限失败：{}",
                        cap.stderr.trim()
                    ),
                )
                .with("host", target_label)
                .with("detail", cap.stderr.trim().to_owned()),
            ));
        }
    }
    Ok(())
}

/// 执行一段目标端批处理脚本，把断线、取消、超时统一换成步骤错误。
#[allow(clippy::too_many_arguments)]
async fn run_target_step(
    host: &dyn DirectHost,
    host_label: &str,
    script: &str,
    wait: Duration,
    cancel: &AtomicBool,
    step_zh: &str,
    step_en: &'static str,
) -> Result<ExecCapture, SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if host.is_closed() {
        return Err(SessionStepError::Disconnected);
    }
    let cap = host
        .exec_script(script, wait, cancel)
        .await
        .map_err(|err| {
            if host.is_closed() {
                SessionStepError::Disconnected
            } else {
                step_failed(host_label, step_zh, &err.to_string())
            }
        })?;
    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(step_timeout_or_disconnected(
            host, host_label, step_zh, step_en,
        ));
    }
    Ok(cap)
}

fn step_failed(host_label: &str, step_zh: &str, detail: &str) -> SessionStepError {
    SessionStepError::Failed(
        Reason::new(
            rk::DIRECT_EXEC_FAILED,
            format!("在 {host_label} 上{step_zh}失败：{detail}"),
        )
        .with("host", host_label)
        .with("detail", detail.to_owned()),
    )
}

/// 建目标端子目录的请求（父目录在前）。`mode` 是源目录的权限。
pub(crate) struct SubDirRequest {
    pub dir_path: String,
    pub mode: u32,
}

/// 建目标端还没有的子目录。返回这次确实建出来的目录，以及传完文件后还要改成的权限
/// （不用改的为 `None`）。
///
/// 权限和 rsync 一样：没开「保留权限」时是源权限去掉 umask，开了就等于源权限；都不带特殊位。
/// 传文件期间自己总能进出和写入。已经有的目录一律不改。
pub(crate) async fn create_sub_dirs(
    target_host: &dyn DirectHost,
    target_label: &str,
    requests: &[SubDirRequest],
    preserve_permissions: bool,
    created: &mut Vec<(String, Option<u32>)>,
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    const STEP_ZH: &str = "创建目标目录";
    for (chunk_idx, chunk) in requests.chunks(200).enumerate() {
        let base = chunk_idx * 200;
        let mut script = String::from(concat!(
            "# zt-op: sub-mkdir-batch\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "um=$(umask)\n",
            "printf 'UMASK=%s\\n' \"$um\"\n",
            "last=''\n",
            "sub_dir() {\n",
            "  if [ -L \"$3\" ]; then printf 'ITEM=%s|SYMLINK|\\n' \"$1\"; return 1; fi\n",
            "  if [ -d \"$3\" ]; then printf 'ITEM=%s|EXISTS|\\n' \"$1\"; return 0; fi\n",
            "  if [ \"$2\" != \"$last\" ]; then\n",
            "    umask \"$(printf '%04o' \"$(( (0$um & 077) | (0777 & ~0$2) ))\")\"\n",
            "    last=$2\n",
            "  fi\n",
            "  if err=$(mkdir -- \"$3\" 2>&1); then printf 'ITEM=%s|CREATED|\\n' \"$1\"; return 0; fi\n",
            "  if [ -d \"$3\" ] && [ ! -L \"$3\" ]; then printf 'ITEM=%s|EXISTS|\\n' \"$1\"; return 0; fi\n",
            "  printf 'ITEM=%s|ERR|%s\\n' \"$1\" \"$(printf '%s' \"$err\" | tr '\\r\\n' '  ')\"\n",
            "  return 1\n",
            "}\n",
        ));
        for (offset, req) in chunk.iter().enumerate() {
            script.push_str(&format!(
                "sub_dir '{}' '{:o}' {} || exit 0\n",
                base + offset,
                (req.mode & 0o777) | 0o700,
                shell_quote(&req.dir_path),
            ));
        }
        let cap = run_target_step(
            target_host,
            target_label,
            &script,
            Duration::from_secs(30),
            cancel,
            STEP_ZH,
            "creating target directories",
        )
        .await?;

        let mut umask = 0o022u32;
        let mut handled = 0usize;
        for line in cap.stdout.lines() {
            if let Some(raw) = line.strip_prefix("UMASK=") {
                umask = u32::from_str_radix(raw.trim(), 8).unwrap_or(umask);
                continue;
            }
            let Some((req, status, detail)) = parse_item_line(line)
                .and_then(|(idx, status, rest)| Some((requests.get(idx)?, status, rest)))
            else {
                continue;
            };
            match status {
                "CREATED" => {
                    let while_copying = (req.mode & 0o777 | 0o700) & !(umask & 0o077);
                    let wanted = if preserve_permissions {
                        req.mode & 0o777
                    } else {
                        req.mode & 0o777 & !umask
                    };
                    created.push((
                        req.dir_path.clone(),
                        (wanted != while_copying).then_some(wanted),
                    ));
                    handled += 1;
                }
                "EXISTS" => handled += 1,
                "SYMLINK" => {
                    return Err(SessionStepError::Failed(
                        Reason::new(
                            rk::DIRECT_TARGET_SYMLINK_DIR,
                            format!("目标路径上存在符号链接目录（{}），已拒绝传输", req.dir_path),
                        )
                        .with("path", &req.dir_path),
                    ));
                }
                _ => return Err(step_failed(target_label, STEP_ZH, detail)),
            }
        }
        if handled != chunk.len() {
            return Err(step_failed(target_label, STEP_ZH, cap.stderr.trim()));
        }
    }
    Ok(())
}

fn parse_item_line(line: &str) -> Option<(usize, &str, &str)> {
    let (idx, rest) = line.strip_prefix("ITEM=")?.split_once('|')?;
    let (status, payload) = rest.split_once('|')?;
    Some((idx.parse().ok()?, status, payload))
}

/// 清空并重建本任务的暂存目录：里面只会有这一趟 rsync 完整收下的文件。上一趟的落位回执一起删掉。
pub(crate) async fn reset_stage_dir(
    target_host: &dyn DirectHost,
    target_label: &str,
    stage_dir: &str,
    receipts_path: &str,
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    const STEP_ZH: &str = "准备暂存目录";
    let script = format!(
        concat!(
            "# zt-op: prepare-stage-dir\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "d={}\n",
            "rm -rf -- \"$d\" {} || exit 2\n",
            "mkdir -- \"$d\" || exit 3\n",
            "chmod 700 -- \"$d\" || exit 4\n",
        ),
        shell_quote(stage_dir),
        shell_quote(receipts_path),
    );
    let cap = run_target_step(
        target_host,
        target_label,
        &script,
        Duration::from_secs(60),
        cancel,
        STEP_ZH,
        "preparing the staging directory",
    )
    .await?;
    if cap.exit_code != Some(0) {
        return Err(step_failed(target_label, STEP_ZH, cap.stderr.trim()));
    }
    Ok(())
}

/// 一个暂存文件的身份。落位（硬链接或改名）不会改变它，所以刚放完时用它确认放上去的就是这一份。
///
/// 只能在落位的当场用：隔了一段时间，别人可能原地改写过又把修改时间改回去，跨文件系统时
/// 更是只有大小和修改时间可比。断线后要看落位当时写下的回执（[`read_land_receipts`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StagedIdent {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: (i64, u32),
}

/// 读出暂存目录里所有已经完整收下的文件（rsync 整个传完才会改名放进来）。
pub(crate) async fn scan_stage_idents(
    target_host: &dyn DirectHost,
    target_label: &str,
    stage_dir: &str,
    idle_timeout: Duration,
    cancel: &AtomicBool,
) -> Result<HashMap<String, StagedIdent>, SessionStepError> {
    const STEP_ZH: &str = "读取暂存文件";
    let script = format!(
        concat!(
            "# zt-op: stage-idents\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "d={}\n",
            "cd -- \"$d\" || exit 2\n",
            "find . -type f -printf '%D\\000%i\\000%s\\000%T@\\000%P\\000'\n",
        ),
        shell_quote(stage_dir),
    );
    let raw = read_target_output(
        target_host,
        target_label,
        &script,
        idle_timeout,
        cancel,
        STEP_ZH,
        "reading staged files",
    )
    .await?;
    parse_stage_idents(&raw)
        .ok_or_else(|| step_failed(target_label, STEP_ZH, "unreadable staged file list"))
}

/// 读出落位时写下的回执：`序号 -> 刚放好时目标文件的身份和快照`。没有回执文件就是空的。
///
/// 调用前必须已确认落位脚本不在跑了。写了一半的行直接丢掉，当作没有回执。
pub(crate) async fn read_land_receipts(
    target_host: &dyn DirectHost,
    target_label: &str,
    receipts_path: &str,
    idle_timeout: Duration,
    cancel: &AtomicBool,
) -> Result<HashMap<usize, (StagedIdent, FileStamp)>, SessionStepError> {
    let script = format!(
        concat!(
            "# zt-op: land-receipts\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "r={}\n",
            "[ -f \"$r\" ] || exit 0\n",
            "cat -- \"$r\"\n",
        ),
        shell_quote(receipts_path),
    );
    let raw = read_target_output(
        target_host,
        target_label,
        &script,
        idle_timeout,
        cancel,
        "读取落位记录",
        "reading landing receipts",
    )
    .await?;
    Ok(String::from_utf8_lossy(&raw)
        .split_inclusive('\n')
        .filter_map(|line| {
            let (idx, status, payload) = parse_item_line(line.strip_suffix('\n')?)?;
            (status == "HERE").then_some((idx, parse_landed_ident(payload)?))
        })
        .collect())
}

/// 在目标服务器上跑一段只读脚本，把 stdout 整个收回来（清单可能有几 MB，不受一次性命令的上限）。
async fn read_target_output(
    target_host: &dyn DirectHost,
    target_label: &str,
    script: &str,
    idle_timeout: Duration,
    cancel: &AtomicBool,
    step_zh: &str,
    step_en: &'static str,
) -> Result<Vec<u8>, SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if target_host.is_closed() {
        return Err(SessionStepError::Disconnected);
    }
    let raw: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    let cap = target_host
        .exec_script_streaming(
            script,
            Some(idle_timeout),
            DIRECT_STREAM_TAIL_BYTES,
            cancel,
            &|kind, bytes| {
                if kind == ExecStreamKind::Stdout {
                    raw.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .extend_from_slice(bytes);
                }
            },
        )
        .await
        .map_err(|err| {
            if target_host.is_closed() {
                SessionStepError::Disconnected
            } else {
                step_failed(target_label, step_zh, &err.to_string())
            }
        })?;
    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(step_timeout_or_disconnected(
            target_host,
            target_label,
            step_zh,
            step_en,
        ));
    }
    if cap.exit_code != Some(0) {
        return Err(step_failed(target_label, step_zh, cap.stderr_tail.trim()));
    }
    Ok(raw.into_inner().unwrap_or_else(|p| p.into_inner()))
}

fn parse_stage_idents(raw: &[u8]) -> Option<HashMap<String, StagedIdent>> {
    let mut out = HashMap::new();
    if raw.is_empty() {
        return Some(out);
    }
    let text = std::str::from_utf8(raw.strip_suffix(b"\0")?).ok()?;
    let fields: Vec<&str> = text.split('\0').collect();
    let (records, []) = fields.as_chunks::<5>() else {
        return None;
    };
    for [dev, ino, size, mtime, rel] in records {
        out.insert(
            (*rel).to_owned(),
            StagedIdent {
                dev: dev.parse().ok()?,
                ino: ino.parse().ok()?,
                size: size.parse().ok()?,
                mtime: parse_sec_nsec(mtime)?,
            },
        );
    }
    Some(out)
}

/// 落位时允许对目标做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LandRule {
    /// 目标上不该有这个文件：绝不覆盖。
    New,
    /// 只在目标仍是 `expected` 这一版时替换。`mode` 为替换前先给新文件设好的权限。
    Replace {
        expected: FileStamp,
        mode: Option<u32>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct LandRequest {
    /// 这一趟里固定不变的序号，结果和回执都用它对应回文件。
    pub key: usize,
    pub staged_path: String,
    pub final_path: String,
    pub rule: LandRule,
    pub ident: StagedIdent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandOutcome {
    /// 目标上现在就是我们的这一份。
    Landed(FileStamp),
    /// 目标上有别人的东西（`New`），或已不是用户同意覆盖的那一版（`Replace`）。没有动它。
    Blocked,
    /// 没放上去，或者没法证明目标上的就是我们放的，附原因。
    Failed(String),
}

/// 一段落位脚本最多放多少个。
pub(crate) const LAND_BATCH: usize = 200;

/// 把暂存文件放到最终位置。每批最多 200 个，同一目录的一次放完；`outcomes` 里按 `key` 先到先记，
/// 中途断线或取消时，已经收到结果的仍然有效。
///
/// - 新文件用硬链接落位，目标上已有任何东西都会失败，不会覆盖。目标文件系统不支持硬链接，
///   或子目录在另一个文件系统上时，先独占建一个空文件占住名字，再换成暂存文件。
/// - 覆盖前在同一段脚本里核对目标的大小、修改时间、ctime。
/// - 放好一个就把它当时的身份和快照写进 `receipts_path`（任务私有目录里），再往回报。
///   脚本不理会断线和 TERM，会把手上这一批做完：结果没传回来时，重连后看回执就知道放了哪些。
/// - 只有这段脚本自己放上去的才报成功。暂存文件已经不在、或早就链接在目标上的，说明是之前放的，
///   现在这一份有没有被人动过已经证明不了，一律不认。
pub(crate) async fn land_staged_files(
    target_host: &dyn DirectHost,
    target_label: &str,
    task_tag: &str,
    receipts_path: &str,
    requests: &[LandRequest],
    outcomes: &mut Vec<(usize, LandOutcome)>,
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    for chunk in requests.chunks(LAND_BATCH) {
        let script = build_land_script(task_tag, receipts_path, chunk);
        // 正常是瞬间完成；跨文件系统时要整个拷过去，按 5 MB/s 留足时间。
        let bytes: u64 = chunk.iter().map(|r| r.ident.size).sum();
        let wait = Duration::from_secs(60 + bytes / (5 * 1024 * 1024));
        let cap = run_target_step(
            target_host,
            target_label,
            &script,
            wait,
            cancel,
            "落盘文件",
            "landing staged files",
        )
        .await?;
        let mut open: HashMap<usize, &LandRequest> = chunk.iter().map(|r| (r.key, r)).collect();
        for line in cap.stdout.lines() {
            let Some((key, status, payload)) = parse_item_line(line) else {
                continue;
            };
            let Some(req) = open.remove(&key) else {
                continue;
            };
            let outcome = match status {
                "HERE" => match parse_landed_ident(payload) {
                    Some((ident, stamp)) if is_same_file(&req.ident, &ident) => {
                        LandOutcome::Landed(stamp)
                    }
                    _ => LandOutcome::Blocked,
                },
                "BLOCKED" => LandOutcome::Blocked,
                "GONE" => LandOutcome::Failed("staged file is missing".to_owned()),
                _ => LandOutcome::Failed(payload.trim().to_owned()),
            };
            outcomes.push((key, outcome));
        }
        if let Some(missing) = chunk.iter().find(|r| open.contains_key(&r.key)) {
            return Err(step_failed(
                target_label,
                "落盘文件",
                &format!("{} {}", missing.final_path, cap.stderr.trim()),
            ));
        }
    }
    Ok(())
}

/// 刚放完时，目标上的文件是不是暂存的那一份。跨文件系统落位会换 inode，只能比大小和修改时间。
pub(crate) fn is_same_file(staged: &StagedIdent, landed: &StagedIdent) -> bool {
    if staged.dev == landed.dev {
        return staged == landed;
    }
    staged.size == landed.size
        && staged.mtime.0 == landed.mtime.0
        && (staged.mtime.1 == landed.mtime.1 || landed.mtime.1 == 0)
}

fn parse_landed_ident(payload: &str) -> Option<(StagedIdent, FileStamp)> {
    let (dev, rest) = payload.trim().split_once('|')?;
    let (ino, spec) = rest.split_once('|')?;
    let stamp = parse_stamp_spec(spec)?;
    Some((
        StagedIdent {
            dev: dev.parse().ok()?,
            ino: ino.parse().ok()?,
            size: stamp.size,
            mtime: (stamp.mtime_sec, stamp.mtime_nsec),
        },
        stamp,
    ))
}

/// 和 `find -printf '%s|%T@|%C@'` 的输出一字不差（小数部分固定 10 位）。
fn find_stamp_spec(st: FileStamp) -> String {
    format!(
        "{}|{}.{:09}0|{}.{:09}0",
        st.size, st.mtime_sec, st.mtime_nsec, st.ctime_sec, st.ctime_nsec
    )
}

/// `fresh` 非空：这几个文件开始时都还只在暂存目录里，所以之后看到它们已经在目标上，
/// 就是这段脚本刚放的。
const LAND_SCRIPT_HEAD: &str = r#"trap '' HUP INT PIPE TERM
fresh=
say() { printf 'ITEM=%s|%s|%s\n' "$1" "$2" "$3"; }
here() { { printf '%s\n' "$1" >> "$R"; } 2>/dev/null; printf '%s\n' "$1"; }
fail() { say "$1" ERR "$(printf '%s' "$2" | tr '\r\n' '  ')"; }
settled() {
  id=$(find "$2" -maxdepth 0 -type f -printf '%D|%i|%s|%T@|%C@' 2>/dev/null)
  if [ -n "$id" ]; then here "ITEM=$1|HERE|$id"
  elif [ -e "$2" ] || [ -L "$2" ]; then say "$1" BLOCKED ''
  else say "$1" GONE ''; fi
}
gone() { if [ -n "$fresh" ]; then settled "$1" "$2"; else say "$1" GONE ''; fi; }
report() {
  k=$1; d=$2; shift 2
  ids=$(cd -- "$d" && find "$@" -maxdepth 0 -type f -printf '%D|%i|%s|%T@|%C@\n' 2>/dev/null)
  [ -n "$ids" ] && [ "$(printf '%s\n' "$ids" | wc -l)" -eq "$#" ] || return 1
  here "$(printf '%s\n' "$ids" | while IFS= read -r l; do say "$k" HERE "$l"; k=$((k + 1)); done)"
}
all_staged() {
  d=$1; shift
  for n in "$@"; do if [ ! -f "$d/$n" ] || [ -L "$d/$n" ]; then return 1; fi; done
}
new_one() {
  if [ ! -f "$2" ] || [ -L "$2" ]; then gone "$1" "$3"; return; fi
  if [ ! -L "$3" ] && [ "$2" -ef "$3" ]; then rm -f -- "$2"; gone "$1" "$3"; return; fi
  if err=$(ln -T -- "$2" "$3" 2>&1); then rm -f -- "$2"; settled "$1" "$3"; return; fi
  if [ -e "$3" ] || [ -L "$3" ]; then say "$1" BLOCKED ''; return; fi
  if (set -C; : > "$3") 2>/dev/null; then
    if err=$(mv -fT -- "$2" "$3" 2>&1); then settled "$1" "$3"; return; fi
    [ -s "$3" ] || rm -f -- "$3"
  fi
  fail "$1" "$err"
}
rep_one() {
  if [ ! -f "$4" ] || [ -L "$4" ]; then gone "$1" "$5"; return; fi
  cur=$(find "$5" -maxdepth 0 -type f -printf '%s|%T@|%C@' 2>/dev/null)
  if [ "$cur" != "$3" ]; then say "$1" BLOCKED ''; return; fi
  if [ -n "$2" ]; then chmod "$2" -- "$4" 2>/dev/null; fi
  if err=$(mv -fT -- "$4" "$5" 2>&1); then settled "$1" "$5"; else fail "$1" "$err"; fi
}
land_new() {
  i=$1; S=$2; D=$3; shift 3
  fresh=
  if all_staged "$S" "$@" &&
    [ -z "$(cd -- "$S" && find "$@" -maxdepth 0 -links +1 2>/dev/null)" ]; then fresh=1; fi
  if [ -n "$fresh" ]; then
    (cd -- "$S" && ln -t "$D" -- "$@") >/dev/null 2>&1
    ok=1
    for n in "$@"; do
      if [ -L "$D/$n" ] || ! [ "$S/$n" -ef "$D/$n" ]; then ok=0; break; fi
    done
    if [ "$ok" = 1 ]; then
      (cd -- "$S" && rm -f -- "$@") 2>/dev/null
      if report "$i" "$D" "$@"; then return; fi
    fi
  fi
  for n in "$@"; do new_one "$i" "$S/$n" "$D/$n"; i=$((i + 1)); done
}
land_rep() {
  i=$1; m=$2; e=$3; S=$4; D=$5; shift 5
  fresh=
  if all_staged "$S" "$@"; then fresh=1; fi
  cur=$(cd -- "$D" && find "$@" -maxdepth 0 -type f -printf '%s|%T@|%C@ ' 2>/dev/null)
  if [ -n "$fresh" ] && [ "$cur" = "$e" ]; then
    (cd -- "$S" && { [ -z "$m" ] || chmod "$m" -- "$@"; } && mv -f -t "$D" -- "$@") >/dev/null 2>&1
    ok=1
    for n in "$@"; do if [ -e "$S/$n" ]; then ok=0; break; fi; done
    if [ "$ok" = 1 ] && report "$i" "$D" "$@"; then return; fi
  fi
  for n in "$@"; do
    rep_one "$i" "$m" "${e%% *}" "$S/$n" "$D/$n"
    e=${e#* }; i=$((i + 1))
  done
}
"#;

/// 真正干活的是里层的 `sh`：它的环境里从一开始就有 `ZT_TASK`，断线或取消后「停进程」那一步
/// 才找得到它，会等它把这一批做完，不会和接着的补放同时动目标。
fn build_land_script(task_tag: &str, receipts_path: &str, chunk: &[LandRequest]) -> String {
    use crate::sftp::path as remote_path;

    let mut script = format!("R={}\n{LAND_SCRIPT_HEAD}", shell_quote(receipts_path));
    let mode_text = |rule: &LandRule| match rule {
        LandRule::Replace { mode: Some(m), .. } => format!("{:o}", m & 0o777),
        _ => String::new(),
    };
    // 序号相连、同目录、不改名、同一种规则的放在一行里一起做。
    let group_key = |r: &LandRequest| {
        (
            remote_path::parent(&r.staged_path),
            remote_path::parent(&r.final_path),
            matches!(r.rule, LandRule::New),
            mode_text(&r.rule),
        )
    };
    let keeps_name = |r: &LandRequest| {
        remote_path::file_name(&r.staged_path) == remote_path::file_name(&r.final_path)
    };
    let mut start = 0;
    while start < chunk.len() {
        let first = &chunk[start];
        let key = group_key(first);
        let mut end = start + 1;
        if keeps_name(first) {
            while end < chunk.len()
                && keeps_name(&chunk[end])
                && chunk[end].key == chunk[end - 1].key + 1
                && group_key(&chunk[end]) == key
            {
                end += 1;
            }
        }
        let group = &chunk[start..end];
        let idx = first.key;
        let (stage_dir, final_dir, is_new, mode) = &key;
        let mut expected = String::new();
        for r in group {
            if let LandRule::Replace { expected: st, .. } = r.rule {
                expected.push_str(&find_stamp_spec(st));
                if keeps_name(first) {
                    expected.push(' ');
                }
            }
        }
        if !keeps_name(first) {
            let (st, dst) = (
                shell_quote(&first.staged_path),
                shell_quote(&first.final_path),
            );
            script.push_str("fresh=\n");
            if *is_new {
                script.push_str(&format!("new_one '{idx}' {st} {dst}\n"));
            } else {
                script.push_str(&format!(
                    "rep_one '{idx}' '{mode}' '{expected}' {st} {dst}\n"
                ));
            }
        } else {
            let (sd, dd) = (shell_quote(stage_dir), shell_quote(final_dir));
            if *is_new {
                script.push_str(&format!("land_new '{idx}' {sd} {dd}"));
            } else {
                script.push_str(&format!("land_rep '{idx}' '{mode}' '{expected}' {sd} {dd}"));
            }
            for r in group {
                script.push(' ');
                script.push_str(&shell_quote(&format!(
                    "./{}",
                    remote_path::file_name(&r.final_path)
                )));
            }
            script.push('\n');
        }
        start = end;
    }
    let body = String::from_utf8_lossy(&crate::ssh::connection::script_stdin(&script)).into_owned();
    format!(
        concat!(
            "# zt-op: land-staged-batch\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "zt_land={}\n",
            "printf '%s' \"$zt_land\" | ZT_TASK={} sh -s\n",
        ),
        shell_quote(&body),
        shell_quote(task_tag),
    )
}

/// 落位脚本里的一项（供纯内存假执行器还原 [`land_staged_files`] 要做的事）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedLandItem {
    pub index: usize,
    pub staged_path: String,
    pub final_path: String,
    /// `None` 是新文件；`Some` 是覆盖前目标必须仍是的那一版。
    pub expected: Option<FileStamp>,
    pub mode: Option<u32>,
}

/// 从落位脚本中还原每一项（供纯内存假执行器与单测核对使用，不支持带换行的文件名）。
pub fn decode_land_script(script: &str) -> Vec<DecodedLandItem> {
    fn quoted(mut s: &str) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(rest) = s.trim_start().strip_prefix('\'') {
            let mut val = String::new();
            let mut tail = rest;
            loop {
                let Some(end) = tail.find('\'') else {
                    return out;
                };
                val.push_str(&tail[..end]);
                tail = &tail[end + 1..];
                match tail.strip_prefix("\\''") {
                    Some(more) => {
                        val.push('\'');
                        tail = more;
                    }
                    None => break,
                }
            }
            out.push(val);
            s = tail;
        }
        out
    }
    let body = script
        .split_once("\nzt_land=")
        .and_then(|(_, rest)| quoted(rest).into_iter().next())
        .unwrap_or_default();
    let mut items = Vec::new();
    for line in body.lines() {
        let Some((op, args)) = line.split_once(' ') else {
            continue;
        };
        let a = quoted(args);
        let index = |a: &[String]| a.first().and_then(|s| s.parse::<usize>().ok());
        let Some(first) = index(&a) else { continue };
        let mode = |s: &str| u32::from_str_radix(s, 8).ok();
        match (op, a.len()) {
            ("new_one", 3) => items.push(DecodedLandItem {
                index: first,
                staged_path: a[1].clone(),
                final_path: a[2].clone(),
                expected: None,
                mode: None,
            }),
            ("rep_one", 5) => items.push(DecodedLandItem {
                index: first,
                staged_path: a[3].clone(),
                final_path: a[4].clone(),
                expected: parse_stamp_spec(&a[2]),
                mode: mode(&a[1]),
            }),
            ("land_new", n) if n > 3 => {
                for (i, name) in a[3..].iter().enumerate() {
                    let name = name.trim_start_matches("./");
                    items.push(DecodedLandItem {
                        index: first + i,
                        staged_path: format!("{}/{name}", a[1]),
                        final_path: format!("{}/{name}", a[2]),
                        expected: None,
                        mode: None,
                    });
                }
            }
            ("land_rep", n) if n > 5 => {
                for ((i, name), exp) in a[5..].iter().enumerate().zip(a[2].split(' ')) {
                    let name = name.trim_start_matches("./");
                    items.push(DecodedLandItem {
                        index: first + i,
                        staged_path: format!("{}/{name}", a[3]),
                        final_path: format!("{}/{name}", a[4]),
                        expected: parse_stamp_spec(exp),
                        mode: mode(&a[1]),
                    });
                }
            }
            _ => {}
        }
    }
    items
}

/// 解析单个远端路径的真实位置（`readlink -f` / `realpath`）及 `boot_id`。
pub(crate) async fn resolve_remote_realpath_and_boot_id(
    host: &dyn DirectHost,
    path: &str,
    cancel: &AtomicBool,
) -> Option<(String, String)> {
    let single = [path.to_owned()];
    let (mut list, bid) = resolve_remote_realpaths_and_boot_id_batch(host, &single, cancel).await?;
    let rp = list.pop()?;
    Some((rp, bid))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::sftp::direct_copy::ledger::EntryKindTag;
    use crate::sftp::direct_copy::real_sh::{PosixTempDir, RealLocalShHost};

    /// 和产品一样：先读暂存文件的身份，再走真实的落位脚本。
    async fn land_one(
        host: &dyn DirectHost,
        staged: &str,
        dst: &str,
        rule: LandRule,
    ) -> LandOutcome {
        use crate::sftp::path as remote_path;
        let cancel = AtomicBool::new(false);
        let dir = remote_path::parent(staged);
        let idents = scan_stage_idents(host, "srv-b", &dir, Duration::from_secs(20), &cancel)
            .await
            .expect("read staged files");
        let reqs = [LandRequest {
            key: 0,
            staged_path: staged.to_owned(),
            final_path: dst.to_owned(),
            rule,
            ident: idents[&remote_path::file_name(staged)],
        }];
        let mut out = Vec::new();
        let receipts = format!("{dir}/.receipts");
        land_staged_files(
            host, "srv-b", "zt_land", &receipts, &reqs, &mut out, &cancel,
        )
        .await
        .expect("land script");
        assert_eq!(out.len(), 1);
        out.remove(0).1
    }

    #[tokio::test]
    async fn h17_real_sh_exclusive_link_rejects_file_dir_and_dir_symlink_without_touching_target() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host = tmp.host();
        let root = &tmp.posix_path;

        // 1. 目标不存在 -> 正常落位，暂存文件被清掉
        let staged_ok = format!("{root}/stage_ok");
        let final_ok = format!("{root}/landed.txt");
        let c = host.run_sync(&format!(
            "printf 'fresh-bytes' > {}",
            shell_quote(&staged_ok)
        ));
        assert_eq!(c.exit_code, Some(0));
        assert!(matches!(
            land_one(host, &staged_ok, &final_ok, LandRule::New).await,
            LandOutcome::Landed(st) if st.size == 11
        ));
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
        assert_eq!(
            land_one(host, &staged_f, &final_f, LandRule::New).await,
            LandOutcome::Blocked
        );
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
        assert_eq!(
            land_one(host, &staged_d, &final_d, LandRule::New).await,
            LandOutcome::Blocked
        );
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
        assert_eq!(
            land_one(host, &staged_s, &final_s, LandRule::New).await,
            LandOutcome::Blocked
        );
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
    async fn h13_5_real_sh_without_hard_links_still_lands_without_overwriting() {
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

        // 不支持硬链接：先独占占位再换上去，结果一样完整
        assert!(matches!(
            land_one(&host, &staged, &final_p, LandRule::New).await,
            LandOutcome::Landed(st) if st.size == 13
        ));
        let check = tmp.host().run_sync(&format!(
            "[ ! -e {} ] && cat -- {}",
            shell_quote(&staged),
            shell_quote(&final_p)
        ));
        assert_eq!(check.stdout, "precious-data");

        // 位置已经被占（哪怕是空文件）：不动它
        let taken = format!("{root}/taken.bin");
        tmp.host().run_sync(&format!(
            "printf 'second' > {} && : > {}",
            shell_quote(&staged),
            shell_quote(&taken)
        ));
        assert_eq!(
            land_one(&host, &staged, &taken, LandRule::New).await,
            LandOutcome::Blocked
        );
        let check = tmp.host().run_sync(&format!(
            "[ -f {t} ] && [ ! -s {t} ] && printf empty",
            t = shell_quote(&taken)
        ));
        assert_eq!(check.stdout, "empty");
    }

    /// 真跑落位脚本：成批新文件、成批覆盖、混有被占和被改的，以及重复执行。
    #[tokio::test]
    async fn real_sh_batch_landing_never_touches_foreign_files_and_can_be_repeated() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host = tmp.host();
        let root = &tmp.posix_path;
        let q = |p: &str| shell_quote(&format!("{root}/{p}"));
        let mut names: Vec<String> = [
            "-rf",
            "it's $(nope) `x`",
            "中文 名字",
            "(a) -o b",
            "%s|1",
            "plain",
        ]
        .map(str::to_owned)
        .to_vec();
        if cfg!(unix) {
            names.push("line1\nline2".to_owned());
            names.push("back\\slash*?".to_owned());
        } else {
            // Windows 文件名里不能有 `|`
            names.retain(|n| !n.contains('|'));
        }
        let mut setup = format!("mkdir -p {} {}\n", q("st/new"), q("st/old"));
        setup.push_str(&format!("mkdir -p {} {}\n", q("dst/new"), q("dst/old")));
        for n in &names {
            for side in ["new", "old"] {
                setup.push_str(&format!(
                    "printf 'ours' > {}\n",
                    q(&format!("st/{side}/{n}"))
                ));
            }
            setup.push_str(&format!(
                "printf 'before' > {}\n",
                q(&format!("dst/old/{n}"))
            ));
        }
        assert_eq!(host.run_sync(&setup).exit_code, Some(0));

        let cancel = AtomicBool::new(false);
        let idle = Duration::from_secs(20);
        let stage = format!("{root}/st");
        let idents = scan_stage_idents(host, "srv-b", &stage, idle, &cancel)
            .await
            .unwrap();
        assert_eq!(idents.len(), names.len() * 2);
        let before = scan_remote_entries_streaming(
            host,
            "srv-b",
            root,
            &["dst".to_owned()],
            DirectScanStage::PreparingTarget,
            idle,
            &cancel,
            None,
        )
        .await
        .unwrap();
        let stamp = |rel: String| {
            before
                .iter()
                .find(|e| e.rel_path == rel)
                .and_then(|e| e.stamp)
                .unwrap()
        };
        let mut reqs: Vec<LandRequest> = Vec::new();
        for side in ["new", "old"] {
            for n in &names {
                reqs.push(LandRequest {
                    key: 7 + reqs.len(),
                    staged_path: format!("{stage}/{side}/{n}"),
                    final_path: format!("{root}/dst/{side}/{n}"),
                    rule: if side == "new" {
                        LandRule::New
                    } else {
                        LandRule::Replace {
                            expected: stamp(format!("dst/old/{n}")),
                            mode: Some(0o644),
                        }
                    },
                    ident: idents[&format!("{side}/{n}")],
                });
            }
        }
        assert_eq!(
            decode_land_script(&build_land_script("zt", "/r", &reqs[..1])),
            vec![DecodedLandItem {
                index: 7,
                staged_path: reqs[0].staged_path.clone(),
                final_path: reqs[0].final_path.clone(),
                expected: None,
                mode: None,
            }]
        );

        // 开始放之前：一个新位置被占，一个要覆盖的被改过
        let last = names.len() - 1;
        let foreign = host.run_sync(&format!(
            "printf 'them' > {} && printf 'edited' > {}",
            q(&format!("dst/new/{}", names[last])),
            q(&format!("dst/old/{}", names[last])),
        ));
        assert_eq!(foreign.exit_code, Some(0));
        let blocked = [7 + last, 7 + names.len() + last];

        let receipts = format!("{root}/receipts");
        let mut first = HashMap::new();
        let mut out = Vec::new();
        land_staged_files(host, "srv-b", "zt", &receipts, &reqs, &mut out, &cancel)
            .await
            .unwrap();
        assert_eq!(out.len(), reqs.len());
        for (key, outcome) in out {
            match outcome {
                LandOutcome::Landed(st) if !blocked.contains(&key) && st.size == 4 => {
                    first.insert(key, st);
                }
                LandOutcome::Blocked if blocked.contains(&key) => {}
                other => panic!("item {key}: {other:?}"),
            }
        }
        // 放好的每一个都留下了回执，快照和报回来的一样；没放的没有回执
        let read = || read_land_receipts(host, "srv-b", &receipts, idle, &cancel);
        let saved = read().await.unwrap();
        assert_eq!(saved.len(), first.len());
        for req in &reqs {
            if let Some((ident, stamp)) = saved.get(&req.key) {
                assert!(is_same_file(&req.ident, ident));
                assert_eq!(first.get(&req.key), Some(stamp));
            }
        }

        // 再跑一遍：暂存文件已经不在了，这次不是它放的，一个都不认，也不补写回执
        let mut out = Vec::new();
        land_staged_files(host, "srv-b", "zt", &receipts, &reqs, &mut out, &cancel)
            .await
            .unwrap();
        assert_eq!(out.len(), reqs.len());
        for (key, outcome) in out {
            if blocked.contains(&key) {
                assert_eq!(outcome, LandOutcome::Blocked, "item {key}");
            } else {
                assert!(
                    matches!(outcome, LandOutcome::Failed(_)),
                    "item {key}: {outcome:?}"
                );
            }
        }
        assert_eq!(read().await.unwrap(), saved);
        for (side, theirs) in [("new", "them"), ("old", "edited")] {
            for (i, n) in names.iter().enumerate() {
                let got = host.run_sync(&format!("cat -- {}", q(&format!("dst/{side}/{n}"))));
                assert_eq!(
                    got.stdout,
                    if i == last { theirs } else { "ours" },
                    "{side}/{n}"
                );
            }
        }

        // 写了一半的回执不算数
        let torn = host.run_sync(&format!(
            "printf 'ITEM=900|HERE|1|2|4|10.0|1' >> {}",
            shell_quote(&receipts)
        ));
        assert_eq!(torn.exit_code, Some(0));
        assert_eq!(read().await.unwrap(), saved);
    }

    /// 上次链接到一半就没了（暂存文件还在，和目标是同一个文件）：说不清之后有没有人改过，不认，
    /// 也不动目标；同一批里还没放的照常放。
    #[tokio::test]
    async fn real_sh_half_linked_file_is_not_claimed() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host = tmp.host();
        let root = &tmp.posix_path;
        let setup = host.run_sync(&format!(
            "cd -- {} && mkdir st dst && printf ours > st/a && printf ours > st/b && ln st/a dst/a",
            shell_quote(root)
        ));
        assert_eq!(setup.exit_code, Some(0), "{}", setup.stderr);
        let cancel = AtomicBool::new(false);
        let idle = Duration::from_secs(20);
        let stage = format!("{root}/st");
        let idents = scan_stage_idents(host, "srv-b", &stage, idle, &cancel)
            .await
            .unwrap();
        let reqs: Vec<LandRequest> = ["a", "b"]
            .iter()
            .enumerate()
            .map(|(key, n)| LandRequest {
                key,
                staged_path: format!("{stage}/{n}"),
                final_path: format!("{root}/dst/{n}"),
                rule: LandRule::New,
                ident: idents[*n],
            })
            .collect();
        let receipts = format!("{root}/receipts");
        let mut out = Vec::new();
        land_staged_files(host, "srv-b", "zt", &receipts, &reqs, &mut out, &cancel)
            .await
            .unwrap();
        assert!(matches!(out[0], (0, LandOutcome::Failed(_))), "{out:?}");
        assert!(matches!(out[1], (1, LandOutcome::Landed(_))), "{out:?}");
        let left = host.run_sync(&format!(
            "cd -- {} && cat dst/a dst/b && ls -A st",
            shell_quote(root)
        ));
        assert_eq!(left.stdout, "oursours");
    }

    /// 落位脚本收到 TERM 不会停在半路：手上这一批做完、回执写完才退出；
    /// 而且「停进程」按任务标识找得到它。
    #[test]
    fn real_sh_landing_finishes_its_batch_after_term() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        if !cfg!(target_os = "linux") {
            return; // 要 /proc/<pid>/environ
        }
        let host = tmp.host();
        let root = &tmp.posix_path;
        let count = 60;
        let setup = host.run_sync(&format!(
            "cd -- {} && mkdir st dst && i=0 && while [ $i -lt {count} ]; do printf x > st/$i.s; i=$((i+1)); done",
            shell_quote(root)
        ));
        assert_eq!(setup.exit_code, Some(0), "{}", setup.stderr);
        // 每个都改名，一个一个放，留出发信号的时间
        let reqs: Vec<LandRequest> = (0..count)
            .map(|key| LandRequest {
                key,
                staged_path: format!("{root}/st/{key}.s"),
                final_path: format!("{root}/dst/{key}"),
                rule: LandRule::New,
                ident: StagedIdent {
                    dev: 0,
                    ino: 0,
                    size: 1,
                    mtime: (0, 0),
                },
            })
            .collect();
        let script = build_land_script("zt_term_probe", &format!("{root}/receipts"), &reqs);
        std::thread::scope(|scope| {
            let run = scope.spawn(|| host.run_sync(&script));
            let hit = host.run_sync(&format!(
                concat!(
                    "cd -- {} && n=0
",
                    "while [ ! -e dst/1 ] && [ $n -lt 500 ]; do sleep 0.01; n=$((n+1)); done
",
                    "p=$(grep -l -z -Fx ZT_TASK=zt_term_probe /proc/[0-9]*/environ 2>/dev/null)
",
                    "[ -n \"$p\" ] || exit 1
",
                    "for e in $p; do q=${{e#/proc/}}; kill -TERM \"${{q%/environ}}\" 2>/dev/null; done
",
                    "printf HIT
",
                ),
                shell_quote(root)
            ));
            assert_eq!(hit.stdout, "HIT", "{}", hit.stderr);
            run.join().unwrap();
        });
        let left = host.run_sync(&format!(
            "cd -- {} && ls dst | wc -l && wc -l < receipts && ls st | wc -l",
            shell_quote(root)
        ));
        let counts: Vec<&str> = left.stdout.split_whitespace().collect();
        assert_eq!(counts, ["60", "60", "0"]);
    }

    #[tokio::test]
    async fn real_sh_sub_dirs_get_source_modes_and_existing_ones_are_left_alone() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host = tmp.host();
        let root = &tmp.posix_path;
        let cancel = AtomicBool::new(false);
        let req = |rel: &str, mode: u32| SubDirRequest {
            dir_path: format!("{root}/{rel}"),
            mode,
        };
        host.run_sync(&format!(
            "mkdir -- {}",
            shell_quote(&format!("{root}/have"))
        ));
        for preserve in [false, true] {
            let top = format!("p{}", u8::from(preserve));
            let reqs = [
                req("have", 0o700),
                req(&top, 0o2775),
                req(&format!("{top}/ro"), 0o555),
                req(&format!("{top}/ro/in side"), 0o700),
            ];
            let mut made = Vec::new();
            create_sub_dirs(host, "srv-b", &reqs, preserve, &mut made, &cancel)
                .await
                .unwrap();
            // 测试环境的 umask 是 022
            let expected_modes = if preserve {
                [Some(0o775), Some(0o555), None]
            } else {
                [None, Some(0o555), None]
            };
            assert_eq!(made.len(), 3, "已有的目录不能算成自己建的");
            for ((dir, mode), want) in made.iter().zip(expected_modes) {
                assert_eq!(*mode, want, "{dir}");
            }
            if cfg!(unix) {
                let modes = host.run_sync(&format!(
                    "cd -- {} && stat -c %a . ro 'ro/in side'",
                    shell_quote(&format!("{root}/{top}"))
                ));
                assert_eq!(modes.stdout, "755\n755\n700\n");
            }
        }

        // 中途冒出来的符号链接：不能当目录用
        let link = host.run_sync(&format!(
            "cd -- {} && ln -s have link && [ -L link ]",
            shell_quote(root)
        ));
        assert_eq!(link.exit_code, Some(0));
        let mut made = Vec::new();
        let err = create_sub_dirs(
            host,
            "srv-b",
            &[req("link", 0o755)],
            false,
            &mut made,
            &cancel,
        )
        .await;
        assert!(matches!(
            err,
            Err(SessionStepError::Failed(r)) if r.key() == rk::DIRECT_TARGET_SYMLINK_DIR
        ));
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

    /// H8 真跑脚本（全部 6 点逐条经真实 POSIX `sh` 与 `find` 执行验证）：
    /// 1. `-` 开头的目录和文件不会报 `unknown predicate`，并正确去掉 `./`；
    /// 2. 前面目录里有读不了的子目录、后面目录成功时，脚本记住错误并返回非 0，写明出错目录；
    /// 3. 顶层文件名带 `|` 不会切错或错位；
    /// 4. `%T@` / `%C@` 带回小数纳秒存进 `*_nsec`，同一秒内改过、大小不变的文件快照能区分；
    /// 5. 非 UTF-8 文件名在开始前拒绝（`DIRECT_UNSAFE_FILENAME`）并写明是哪个文件，绝不静默替换成 ``；
    /// 6. 大小、时间、权限解析失败或结尾残缺记录一律报扫描失败，绝不按 0 放过。
    #[tokio::test]
    async fn h8_real_sh_find_covers_all_six_scan_edge_cases() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let host = tmp.host();
        let root = &tmp.posix_path;
        let cancel = AtomicBool::new(false);

        // (1) `-` 开头的目录和文件 + (3) 顶层文件名带 `|` + (4) 同一秒内不同纳秒时间戳
        let setup = host.run_sync(&format!(
            concat!(
                "cd -- {qroot} || exit 2\n",
                "mkdir -p -- './-dash-dir' './ok-dir'\n",
                "chmod 700 -- './-dash-dir'\n",
                "printf 'dash-child' > './-dash-dir/-nested.txt'\n",
                "printf 'pipe-top!!' > './top|with|pipes.txt'\n",
                "printf 'after-pipe' > './after.txt'\n",
                "printf 'same-6' > './ok-dir/t1.txt'\n",
                "printf 'same-6' > './ok-dir/t2.txt'\n",
                "ln -s -- 't1.txt' './ok-dir/sym_in_tree' 2>/dev/null || true\n",
                "touch -d '2026-06-01 12:00:00.123456000' -- './ok-dir/t1.txt' 2>/dev/null || true\n",
                "touch -d '2026-06-01 12:00:00.789012000' -- './ok-dir/t2.txt' 2>/dev/null || true\n",
            ),
            qroot = shell_quote(root),
        ));
        assert_eq!(setup.exit_code, Some(0), "setup failed: {}", setup.stderr);

        let tops = vec![
            "-dash-dir".to_owned(),
            "top|with|pipes.txt".to_owned(),
            "after.txt".to_owned(),
            "ok-dir".to_owned(),
        ];
        let scanned = scan_remote_entries_streaming(
            host,
            "local-sh",
            root,
            &tops,
            DirectScanStage::PreparingSource,
            DEFAULT_SCAN_IDLE_TIMEOUT,
            &cancel,
            None,
        )
        .await
        .expect("scan dash + pipe + subsecond must succeed");

        let by_rel: std::collections::HashMap<&str, &RemoteTreeEntry> =
            scanned.iter().map(|e| (e.rel_path.as_str(), e)).collect();
        // H8.1：去掉 `./`，`-dash-dir` 和子文件完整返回
        assert_eq!(by_rel["-dash-dir"].kind, EntryKindTag::Dir);
        assert_eq!(
            by_rel["-dash-dir/-nested.txt"].stamp.unwrap().size,
            b"dash-child".len() as u64
        );
        // H8.3：带 `|` 的顶层文件及紧随其后的文件都不错位
        assert_eq!(
            by_rel["top|with|pipes.txt"].stamp.unwrap().size,
            b"pipe-top!!".len() as u64
        );
        assert_eq!(
            by_rel["after.txt"].stamp.unwrap().size,
            b"after-pipe".len() as u64
        );
        // H8.4：同一秒内的两个不同小数时间戳在 `mtime_nsec` 上可区分（若文件系统支持亚秒精度）
        let st1 = by_rel["ok-dir/t1.txt"].stamp.unwrap();
        let st2 = by_rel["ok-dir/t2.txt"].stamp.unwrap();
        assert_eq!(st1.size, st2.size);
        assert_eq!(st1.mtime_sec, st2.mtime_sec);
        assert_ne!(
            st1.mtime_nsec, st2.mtime_nsec,
            "同一秒内不同亚秒时间戳必须在 mtime_nsec 上区分: {st1:?} vs {st2:?}"
        );

        // (2) 前面的目录扫描出错、后面的目录成功时，脚本必须返回非 0 并写明出错目录（绝不返回 0 漏文件！）
        {
            #[cfg(unix)]
            {
                let uid_cap = host.run_sync("id -u");
                if uid_cap.stdout.trim() != "0" {
                    let _ = host.run_sync(&format!(
                        "mkdir -p -- {q}/bad_first/locked_sub {q}/good_second && printf 'x' > {q}/good_second/a.txt && chmod 000 -- {q}/bad_first/locked_sub",
                        q = shell_quote(root),
                    ));
                    let res = scan_remote_entries_streaming(
                        host,
                        "local-sh",
                        root,
                        &["bad_first".to_owned(), "good_second".to_owned()],
                        DirectScanStage::PreparingSource,
                        DEFAULT_SCAN_IDLE_TIMEOUT,
                        &cancel,
                        None,
                    )
                    .await;
                    let _ = host.run_sync(&format!(
                        "chmod 700 -- {q}/bad_first/locked_sub",
                        q = shell_quote(root)
                    ));
                    match res {
                        Err(SessionStepError::Failed(r)) => {
                            assert!(r.zh().contains("bad_first"), "必须写明出错目录: {}", r.zh());
                        }
                        other => panic!("不可读子目录绝不能返回成功: {:?}", other.is_ok()),
                    }
                }
            }
            // 在 Windows 和 Linux 上同时通过真实 sh + 注入在首个目录报错的 find 验证 `scan_err` 不会被后续成功条目盖掉
            let wrap_dir = tempfile::tempdir().expect("tempdir");
            let wrap_find = wrap_dir.path().join("find");
            std::fs::write(
                &wrap_find,
                concat!(
                    "#!/bin/sh\n",
                    "case \"$1\" in\n",
                    "  *first_unreadable*)\n",
                    "    printf 'find: ./first_unreadable/secret: Permission denied\\n' >&2\n",
                    "    exit 1\n",
                    "    ;;\n",
                    "esac\n",
                    "exec /usr/bin/find \"$@\"\n",
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&wrap_find).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&wrap_find, perms).unwrap();
            }
            let _ = host.run_sync(&format!(
                "mkdir -p -- {q}/first_unreadable {q}/second_ok && printf 'ok' > {q}/second_ok/f.txt",
                q = shell_quote(root),
            ));
            let base_sh = RealLocalShHost::try_new().unwrap();
            let wrapped_host = base_sh.with_prepended_bin_dir(wrap_dir.path().to_path_buf());
            match scan_remote_entries_streaming(
                &wrapped_host,
                "local-sh",
                root,
                &["first_unreadable".to_owned(), "second_ok".to_owned()],
                DirectScanStage::PreparingSource,
                DEFAULT_SCAN_IDLE_TIMEOUT,
                &cancel,
                None,
            )
            .await
            {
                Err(SessionStepError::Failed(r)) => {
                    assert!(
                        r.zh().contains("first_unreadable"),
                        "必须写明出错目录: {}",
                        r.zh()
                    );
                }
                other => panic!(
                    "首个目录失败、后续目录成功时绝不能返回 0: {:?}",
                    other.is_ok()
                ),
            }
        }

        // (5) 非 UTF-8 文件名：经真实 sh 输出含非法 UTF-8 字节的文件名，必须在开始前拒绝并说明是哪个文件
        {
            let wrap_dir = tempfile::tempdir().expect("tempdir");
            let wrap_find = wrap_dir.path().join("find");
            std::fs::write(
                &wrap_find,
                "#!/bin/sh\nprintf '%b' 'F\\0000./dir/bad_\\0377_file.dat\\000012\\0000100.0\\0000100.0\\0000644\\0000'\n",
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&wrap_find).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&wrap_find, perms).unwrap();
            }
            let base_sh = RealLocalShHost::try_new().unwrap();
            let wrapped_host = base_sh.with_prepended_bin_dir(wrap_dir.path().to_path_buf());
            match scan_remote_entries_streaming(
                &wrapped_host,
                "local-sh",
                root,
                &["ok-dir".to_owned()],
                DirectScanStage::PreparingSource,
                DEFAULT_SCAN_IDLE_TIMEOUT,
                &cancel,
                None,
            )
            .await
            {
                Err(SessionStepError::Failed(r)) => {
                    assert_eq!(r.key(), rk::DIRECT_UNSAFE_FILENAME);
                    assert!(
                        r.zh().contains("bad_") && r.zh().contains("_file.dat"),
                        "必须指明非 UTF-8 文件名: {}",
                        r.zh()
                    );
                }
                other => panic!("非 UTF-8 文件名必须拒绝: {:?}", other.is_ok()),
            }
        }

        // (6) 大小/时间/权限解析失败，或结尾不完整记录：经真实 sh 输出异常流时必须全部报扫描失败
        for bad_printf in [
            "printf 'F\\0./ok-dir/a.txt\\0NOT_NUM\\0100.0\\0100.0\\0644\\0'",
            "printf 'F\\0./ok-dir/a.txt\\012\\0BAD_TS\\0100.0\\0644\\0'",
            "printf 'F\\0./ok-dir/a.txt\\012\\0100.0\\0100.0\\0999\\0'",
            "printf 'F\\0./ok-dir/truncated.txt\\012\\0100.0'",
        ] {
            let wrap_dir = tempfile::tempdir().expect("tempdir");
            let wrap_find = wrap_dir.path().join("find");
            std::fs::write(&wrap_find, format!("#!/bin/sh\n{bad_printf}\n")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&wrap_find).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&wrap_find, perms).unwrap();
            }
            let base_sh = RealLocalShHost::try_new().unwrap();
            let wrapped_host = base_sh.with_prepended_bin_dir(wrap_dir.path().to_path_buf());
            let res = scan_remote_entries_streaming(
                &wrapped_host,
                "local-sh",
                root,
                &["ok-dir".to_owned()],
                DirectScanStage::PreparingSource,
                DEFAULT_SCAN_IDLE_TIMEOUT,
                &cancel,
                None,
            )
            .await;
            assert!(
                matches!(res, Err(SessionStepError::Failed(_))),
                "异常扫描输出 {bad_printf} 必须报扫描失败"
            );
        }
    }

    /// H12.1 真跑脚本：持续有输出且总耗时超过 `idle_timeout` 时不算超时；真正卡死无新输出时必须报 `DIRECT_STEP_TIMEOUT` 失败（写明扫描超时），绝不误报断线！
    #[tokio::test]
    async fn h12_1_real_sh_streaming_scan_resets_idle_timeout_on_chunks_and_reports_step_timeout() {
        let Some(tmp) = PosixTempDir::try_new() else {
            return;
        };
        let root = &tmp.posix_path;
        let _ = tmp
            .host()
            .run_sync(&format!("mkdir -p -- {}/d", shell_quote(root)));
        let cancel = AtomicBool::new(false);

        // 1. 持续输出（每 ~80ms 输出一条、共 5 条 > 220ms 空闲阈值）：每次新输出重置空闲计时，顺利扫完！
        {
            let wrap_dir = tempfile::tempdir().expect("tempdir");
            let wrap_find = wrap_dir.path().join("find");
            std::fs::write(
                &wrap_find,
                concat!(
                    "#!/bin/sh\n",
                    "for i in 1 2 3 4 5; do\n",
                    "  printf '%b' \"F\\0000./d/f$i.txt\\00003\\000010.0\\000010.0\\0000644\\0000\"\n",
                    "  sleep 0.08 2>/dev/null || true\n",
                    "done\n",
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&wrap_find).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&wrap_find, perms).unwrap();
            }
            let host = RealLocalShHost::try_new()
                .unwrap()
                .with_prepended_bin_dir(wrap_dir.path().to_path_buf());
            let entries = scan_remote_entries_streaming(
                &host,
                "srv-a",
                root,
                &["d".to_owned()],
                DirectScanStage::PreparingSource,
                Duration::from_millis(250),
                &cancel,
                None,
            )
            .await
            .expect("持续有新输出的扫描绝不应被判为超时");
            assert_eq!(entries.len(), 5);
        }

        // 2. 静默卡死无新输出超过 idle_timeout：连接未断时必须返回 Failed(DIRECT_STEP_TIMEOUT)，绝不返回 Disconnected！
        {
            let wrap_dir = tempfile::tempdir().expect("tempdir");
            let wrap_find = wrap_dir.path().join("find");
            std::fs::write(&wrap_find, "#!/bin/sh\nsleep 2\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&wrap_find).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&wrap_find, perms).unwrap();
            }
            let host = RealLocalShHost::try_new()
                .unwrap()
                .with_prepended_bin_dir(wrap_dir.path().to_path_buf());
            match scan_remote_entries_streaming(
                &host,
                "srv-a",
                root,
                &["d".to_owned()],
                DirectScanStage::PreparingSource,
                Duration::from_millis(150),
                &cancel,
                None,
            )
            .await
            {
                Err(SessionStepError::Failed(r)) => {
                    assert_eq!(r.key(), rk::DIRECT_STEP_TIMEOUT);
                    assert!(
                        r.zh().contains("srv-a") && r.zh().contains("扫描文件列表"),
                        "必须写明是哪一步超时: {}",
                        r.zh()
                    );
                }
                other => panic!(
                    "在线扫描卡死必须报 DIRECT_STEP_TIMEOUT 失败而非断线: {:?}",
                    other.is_ok()
                ),
            }
        }
    }
}
