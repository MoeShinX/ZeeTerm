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

/// 单文件独占落位入口（单测辅助，直接走 [`exclusive_link_staged_files_batch`] 真实批处理脚本）。
#[cfg(test)]
pub(crate) async fn exclusive_link_staged_file(
    target_host: &dyn DirectHost,
    target_label: &str,
    staged_path: &str,
    final_path: &str,
    cancel: &AtomicBool,
) -> Result<Option<FileStamp>, SessionStepError> {
    let reqs = [ExclusiveLinkRequest {
        src_name: "single".to_owned(),
        staged_path: staged_path.to_owned(),
        final_path: final_path.to_owned(),
    }];
    let (linked, err_opt) =
        exclusive_link_staged_files_batch(target_host, target_label, &reqs, cancel).await;
    if let Some((_, err)) = err_opt {
        return Err(err);
    }
    Ok(linked.into_iter().next().and_then(|(_, st)| st))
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

/// 批量顶层文件独占 `ln -T` 落位请求项。
pub(crate) struct ExclusiveLinkRequest {
    pub src_name: String,
    pub staged_path: String,
    pub final_path: String,
}

/// H11 + H5 + H17 + H13.5：批量对暂存文件执行 `ln -T` 独占无覆盖落位（每批最多 200 个，批间可取消）。
///
/// 结果逐个回报 `(request_index, Option<FileStamp>)`：即使同一批后面某一项因 `TAKEN` 停下，
/// 前面已成功 `LINKED` 的每一项都会完整带回时间戳供会话立即写入 `CompletionLedger`（H5）。
pub(crate) async fn exclusive_link_staged_files_batch(
    target_host: &dyn DirectHost,
    target_label: &str,
    requests: &[ExclusiveLinkRequest],
    cancel: &AtomicBool,
) -> (
    Vec<(usize, Option<FileStamp>)>,
    Option<(String, SessionStepError)>,
) {
    let mut linked = Vec::with_capacity(requests.len());
    if requests.is_empty() {
        return (linked, None);
    }

    for (chunk_idx, chunk) in requests.chunks(200).enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return (linked, Some((String::new(), SessionStepError::Cancelled)));
        }
        if target_host.is_closed() {
            return (
                linked,
                Some((String::new(), SessionStepError::Disconnected)),
            );
        }
        let base = chunk_idx * 200;
        let mut script = String::from(concat!(
            "# zt-op: exclusive-link-batch\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "link_one() {\n",
            "  idx=\"$1\"; st=\"$2\"; fn=\"$3\"\n",
            "  if [ ! -f \"$st\" ] || [ -L \"$st\" ]; then\n",
            "    printf 'ITEM=%s|MISSING_STAGE|\\n' \"$idx\"\n",
            "    return 1\n",
            "  fi\n",
            "  if err_msg=$(ln -T -- \"$st\" \"$fn\" 2>&1); then\n",
            "    rm -f -- \"$st\" 2>/dev/null || true\n",
            "    stamp=$(find \"$fn\" -maxdepth 0 -type f -printf '%s|%T@|%C@' 2>/dev/null || stat -c '%s|%Y|%Z' -- \"$fn\" 2>/dev/null || printf '')\n",
            "    printf 'ITEM=%s|LINKED|%s\\n' \"$idx\" \"$stamp\"\n",
            "    return 0\n",
            "  else\n",
            "    if [ -e \"$fn\" ] || [ -L \"$fn\" ]; then\n",
            "      rm -f -- \"$st\" 2>/dev/null || true\n",
            "      printf 'ITEM=%s|TAKEN|\\n' \"$idx\"\n",
            "    else\n",
            "      clean_err=$(printf '%s' \"$err_msg\" | tr '\\r\\n' '  ')\n",
            "      printf 'ITEM=%s|LINK_UNSUPPORTED|%s\\n' \"$idx\" \"$clean_err\"\n",
            "    fi\n",
            "    return 1\n",
            "  fi\n",
            "}\n",
        ));
        for (offset, req) in chunk.iter().enumerate() {
            let idx = base + offset;
            script.push_str(&format!(
                "link_one {idx} {qst} {qfn} || exit 0\n",
                qst = shell_quote(&req.staged_path),
                qfn = shell_quote(&req.final_path),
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
                            format!("在 {target_label} 上落盘文件失败"),
                        )
                        .with("host", target_label)
                        .with("detail", "exclusive link batch failed"),
                    )
                };
                return (linked, Some((String::new(), err)));
            }
        };
        if cap.cancelled || cancel.load(Ordering::SeqCst) {
            return (linked, Some((String::new(), SessionStepError::Cancelled)));
        }
        if cap.timed_out {
            return (
                linked,
                Some((
                    String::new(),
                    step_timeout_or_disconnected(
                        target_host,
                        target_label,
                        "原子落盘文件",
                        "landing staged files",
                    ),
                )),
            );
        }

        let mut handled_in_chunk = 0usize;
        for line in cap.stdout.lines() {
            let Some(rest) = line.strip_prefix("ITEM=") else {
                continue;
            };
            let Some((idx_s, after_idx)) = rest.split_once('|') else {
                continue;
            };
            let Ok(idx) = idx_s.parse::<usize>() else {
                continue;
            };
            let Some((status, payload)) = after_idx.split_once('|') else {
                continue;
            };
            let Some(req) = requests.get(idx) else {
                continue;
            };
            match status {
                "LINKED" => {
                    linked.push((idx, parse_stamp_spec(payload)));
                    handled_in_chunk += 1;
                }
                "TAKEN" => {
                    return (
                        linked,
                        Some((
                            req.src_name.clone(),
                            SessionStepError::Failed(
                                Reason::new(
                                    rk::DIRECT_EXCLUSIVE_TARGET_TAKEN,
                                    format!(
                                        "目标 {} 在开始传输前已被其他操作创建，已停止传输，请重新选择同名处理方式",
                                        req.final_path
                                    ),
                                )
                                .with("target", &req.final_path),
                            ),
                        )),
                    );
                }
                "LINK_UNSUPPORTED" => {
                    let raw_detail = payload.trim();
                    let detail = if raw_detail.is_empty() {
                        "hard link failed"
                    } else {
                        raw_detail
                    };
                    return (
                        linked,
                        Some((
                            req.src_name.clone(),
                            SessionStepError::Failed(
                                Reason::new(
                                    rk::DIRECT_LINK_UNSUPPORTED,
                                    format!(
                                        "在 {target_label} 上为 {} 创建硬链接落盘失败（目标文件系统可能不支持硬链接：{detail}），暂存文件已保留供重试",
                                        req.final_path
                                    ),
                                )
                                .with("host", target_label)
                                .with("target", &req.final_path)
                                .with("detail", detail.to_owned()),
                            ),
                        )),
                    );
                }
                _ => {
                    return (
                        linked,
                        Some((
                            req.src_name.clone(),
                            SessionStepError::Failed(
                                Reason::new(
                                    rk::DIRECT_EXEC_FAILED,
                                    format!("在 {target_label} 上落盘文件 {} 失败", req.final_path),
                                )
                                .with("host", target_label)
                                .with("detail", status.to_owned()),
                            ),
                        )),
                    );
                }
            }
        }

        if handled_in_chunk != chunk.len() {
            let failed_req = &chunk[handled_in_chunk.min(chunk.len() - 1)];
            return (
                linked,
                Some((
                    failed_req.src_name.clone(),
                    SessionStepError::Failed(
                        Reason::new(
                            rk::DIRECT_EXEC_FAILED,
                            format!(
                                "在 {target_label} 上落盘文件 {} 失败",
                                failed_req.final_path
                            ),
                        )
                        .with("host", target_label)
                        .with("detail", cap.stdout.trim().to_owned()),
                    ),
                )),
            );
        }
    }

    (linked, None)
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
        return Err(step_timeout_or_disconnected(
            target_host,
            target_label,
            "原子替换目标副本",
            "replacing verified staged target file",
        ));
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
    use crate::sftp::direct_copy::ledger::EntryKindTag;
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
