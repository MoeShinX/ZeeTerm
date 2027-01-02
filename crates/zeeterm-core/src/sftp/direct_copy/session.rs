//! P2 & P3 直传会话状态机：
//! - P2：目标符号链接目录拦截、流式执行、`ZT_TASK` 双端进程停止、粘性取消标记、断线「状态未知」与重连检查、完成记录续传、`TargetLocks` 互斥占用；
//! - P3：顶层同名冲突（文件 3 种 / 目录 4 种选择）、类型冲突拦截、防复制进自身、万级文件流式扫描与收尾数量/大小核对。
//!
//! 所有文件都先由 rsync 收进目标端本任务私有的暂存目录，再逐个放到最终位置：新文件绝不覆盖，
//! 覆盖前核对目标仍是用户同意覆盖的那一版。只有落位当场记下的那一版才算本任务写的；结果没传回来
//! 就看目标上的回执，没有回执就当成别人的。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use crate::error::{reason_keys as rk, Reason};
use crate::sftp::direct_copy::command::{
    build_files_from_write_script, build_rsync_command, encode_files_from_zero, files_from_entries,
    temp_dir_for_task, validate_absolute_remote_path, validate_task_tag, RsyncCommandParams,
    RsyncPreserveOptions,
};
use crate::sftp::direct_copy::conflict::{
    ensure_direct_not_into_self, nested_type_conflicts_reason, suggest_free_top_name,
    type_conflict_reason, validate_renamed_top_name, verified_count_and_size_summary,
    DirectDirConflictChoice, DirectFileConflictChoice, DirectScanProgress, DirectScanStage,
    DirectTopConflict, DirectTopConflictDecision,
};
use crate::sftp::direct_copy::journal::{DirectCopyJournal, JournalRecord};
use crate::sftp::direct_copy::ledger::{
    CompletionLedger, EntryKindTag, ExistingFilePolicy, FileStamp, PreTargetRecord,
};
use crate::sftp::direct_copy::ops::{
    chmod_top_dirs_batch, create_sub_dirs, exclusive_mkdir_top_dirs_batch, is_same_file,
    land_staged_files, read_land_receipts, reset_stage_dir, resolve_remote_realpath_and_boot_id,
    resolve_remote_realpaths_and_boot_id_batch, scan_remote_entries_streaming, scan_stage_idents,
    step_timeout_or_disconnected, ExclusiveMkdirRequest, LandOutcome, LandRequest, LandRule,
    StagedIdent, SubDirRequest, DEFAULT_SCAN_IDLE_TIMEOUT, LAND_BATCH,
};
use crate::sftp::direct_copy::probe::{
    resolve_direct_route, DirectDirection, DirectEndpointSpec, DirectProbeOutcome,
    DirectProbeReport, DirectRoute, DirectRouteCache, DIRECT_PROBE_BUDGET,
};
use crate::sftp::direct_copy::progress::{
    classify_rsync_exit, ProgressFrame, ProgressStreamEvent, ProgressStreamParser,
};
use crate::sftp::direct_copy::ssh_config::build_temp_ssh_config;
use crate::sftp::direct_copy::{DirectHost, DIRECT_STREAM_TAIL_BYTES};
use crate::sftp::error::SftpError;
use crate::sftp::path as remote_path;
use crate::sftp::server_copy::shell_quote;
use crate::sftp::transfer::lock::{TargetGuard, TargetLocks};
use crate::ssh::connection::ExecStreamKind;

/// 发送 `TERM` 后等待远端进程自行退出的默认宽限时间（5 秒，超时升级 `KILL`）。
pub const DEFAULT_TERM_GRACE: Duration = Duration::from_secs(5);

/// 直传任务的状态（严格对应 P2「取消」「断线和重连」与 P4「U78 分组表」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectJobState {
    /// 已有 2 个直传在跑，排队等着（归 U78「排队」）。
    Queued,
    /// 正在检测能否直传（归 U78「进行中」）。
    Probing,
    /// 正在扫描/准备文件与临时目录（归 U78「进行中」）。
    Preparing,
    /// 正在流式执行 `rsync`（归 U78「进行中」）。
    Transferring,
    /// `rsync` 退出码为 0，正在核对文件数量与总大小（归 U78「进行中」）。
    Verifying,
    /// 用户点了取消，正在关闭通道并确认两台服务器上的进程都已退出（归 U78「进行中」）。
    Cancelling,
    /// 连接断了，无法确认远端进程状态（归 U78「暂停 / 等重连」；期间禁止重试、改中转、移除与清除历史）。
    StatusUnknown,
    /// 需要用户介入处理：同名确认、重连后目标有变化、重连后仍确认不了进程状态、失败、核对不一致（归 U78「需要处理」）。
    NeedsAttention(Reason),
    /// 退出码 0 且收尾核对通过（归 U78「历史」）。
    Done,
    /// 两端进程均已确认退出且清理完成（归 U78「历史」）。
    Cancelled,
    /// 全部条目被用户选择跳过（归 U78「历史」）。
    Skipped,
}

impl DirectJobState {
    /// 是否允许点「重试直传」。`StatusUnknown` 与所有进行中状态严禁重试。
    pub fn can_retry(&self) -> bool {
        matches!(
            self,
            Self::NeedsAttention(_) | Self::Cancelled | Self::Skipped
        )
    }

    /// 是否允许点「改用本机中转」。`StatusUnknown` 与进程未确认停掉期间严禁改中转（服务器上可能还在写同一个目标）。
    pub fn can_switch_to_relay(&self) -> bool {
        match self {
            Self::NeedsAttention(r) => r.key() != rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
            _ => false,
        }
    }

    /// 是否允许从队列单条移除。`StatusUnknown` 与进程未确认停掉期间严禁直接移除（须走「不再跟踪」二次确认）。
    pub fn can_remove(&self) -> bool {
        match self {
            Self::Done | Self::Cancelled | Self::Skipped => true,
            Self::NeedsAttention(r) => r.key() != rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
            _ => false,
        }
    }

    /// 是否属于 U78「历史」组（「清除历史」只清这一组，绝不清 `StatusUnknown` 与 `NeedsAttention`）。
    pub fn is_history(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Skipped)
    }

    /// 是否提供「不再跟踪」（`StatusUnknown` 或进程未确认停掉时显示，点后弹「服务器上可能还在传」确认框）。
    pub fn can_abandon_tracking(&self) -> bool {
        match self {
            Self::StatusUnknown => true,
            Self::NeedsAttention(r) => r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
            _ => false,
        }
    }

    /// 是否计入应用退出前的未完成活跃任务。
    pub fn is_unfinished(&self) -> bool {
        !matches!(self, Self::Done | Self::Cancelled | Self::Skipped)
    }
}

/// 远端目录树扫描得到的一条节点信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTreeEntry {
    /// 相对 `root` 的路径（顶层单文件任务为其文件名）。
    pub rel_path: String,
    pub kind: EntryKindTag,
    pub stamp: Option<FileStamp>,
    /// H10：普通文件或目录的八进制权限位（如 `0o700`、`0o755`）。
    pub mode: Option<u32>,
}

/// 发起一次直传任务的输入规格。
#[derive(Debug, Clone)]
pub struct DirectTransferInput {
    /// 源端基目录绝对路径。
    pub source_root: String,
    /// 要传输的顶层相对名列表（相对 `source_root`，如 `["app.tar.gz", "logs"]`）。
    pub top_entries: Vec<String>,
    /// 目标端基目录绝对路径。
    pub target_root: String,
    pub preserve: RsyncPreserveOptions,
    pub existing_policy: ExistingFilePolicy,
    pub io_timeout_secs: u32,
}

/// 供界面与测试观察的会话快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectJobSnapshot {
    pub task_tag: String,
    pub state: DirectJobState,
    pub cancel_requested: bool,
    pub process_stop_unconfirmed: bool,
    pub temp_dir_prepared: bool,
    pub locks_held: bool,
    pub route: Option<DirectRoute>,
    pub runner_pid: Option<u32>,
    pub total_files: u64,
    pub done_files: u64,
    pub skipped_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub skipped_bytes: u64,
    pub percent: Option<u8>,
    pub speed_bps: Option<u64>,
    pub eta_secs: Option<u64>,
    pub temp_dir: String,
    /// 单项改名后的实际目标完整路径（供界面「目标：」和「复制路径」展示）。
    pub landed_target: Option<String>,
    /// 收尾核对通过时的数量与总大小摘要（严格只写核对过数量和大小，绝不写内容已校验）。
    pub verified_summary: Option<Reason>,
    pub notes: Vec<Reason>,
}

/// 单台服务器上按 `ZT_TASK` 查停进程的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStopStatus {
    /// 已确认该服务器上没有任何带 `ZT_TASK=<tag>` 的存活进程。
    ConfirmedStopped,
    /// 连接断开、超时或 `/proc` 不可读，无法确认进程是否已退出。
    Unconfirmed,
}

/// 在单台服务器上按 `ZT_TASK=<task_tag>`（及可选已知 `known_pid`）查找并终止进程（P2「取消」第 1、2 条）。
pub async fn stop_task_processes_on_host(
    host: &dyn DirectHost,
    task_tag: &str,
    known_pid: Option<u32>,
    term_grace: Duration,
) -> ProcessStopStatus {
    if host.is_closed() || validate_task_tag(task_tag).is_err() {
        return ProcessStopStatus::Unconfirmed;
    }

    let grace_ms = u64::try_from(term_grace.as_millis())
        .unwrap_or(5_000)
        .max(40);
    let (sleep_secs_str, frac_iters) = if grace_ms >= 800 {
        ("0.4", (grace_ms / 400).max(1))
    } else if grace_ms >= 300 {
        ("0.3", (grace_ms / 300).max(1))
    } else {
        ("0.02", (grace_ms / 20).max(1))
    };
    let int_iters = (grace_ms / 1000).max(1);
    let pid_hint = known_pid.map(|p| p.to_string()).unwrap_or_default();

    let script = format!(
        concat!(
            "# zt-op: stop-task\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "tag={quoted_tag}\n",
            "hint={quoted_pid}\n",
            "if [ ! -d /proc ]; then printf 'STOP_RESULT=UNCONFIRMED\\n'; exit 0; fi\n",
            "has_grep_z=0\n",
            "if printf 'a\\0b\\0' | grep -z -Fx -- 'a' >/dev/null 2>&1; then has_grep_z=1; fi\n",
            "has_tag() {{\n",
            "  p=\"$1\"\n",
            "  [ \"$p\" = \"$$\" ] && return 1\n",
            "  [ -r \"/proc/$p/environ\" ] || return 1\n",
            "  if [ \"$has_grep_z\" = '1' ]; then\n",
            "    grep -z -Fx -- \"ZT_TASK=$tag\" \"/proc/$p/environ\" >/dev/null 2>&1\n",
            "  else\n",
            "    tr '\\0' '\\n' <\"/proc/$p/environ\" 2>/dev/null | grep -Fx -- \"ZT_TASK=$tag\" >/dev/null 2>&1\n",
            "  fi\n",
            "}}\n",
            "find_matching() {{\n",
            "  found=''\n",
            "  if [ -n \"$hint\" ] && has_tag \"$hint\"; then found=\"$hint\"; fi\n",
            "  if [ \"$has_grep_z\" = '1' ]; then\n",
            "    for envf in $(grep -l -z -Fx -- \"ZT_TASK=$tag\" /proc/[0-9]*/environ 2>/dev/null); do\n",
            "      p=${{envf#/proc/}}\n",
            "      p=${{p%/environ}}\n",
            "      if [ \"$p\" != \"$$\" ] && [ \"$p\" != \"$hint\" ]; then\n",
            "        found=\"$found $p\"\n",
            "      fi\n",
            "    done\n",
            "  else\n",
            "    for envf in /proc/[0-9]*/environ; do\n",
            "      [ -r \"$envf\" ] || continue\n",
            "      p=${{envf#/proc/}}\n",
            "      p=${{p%/environ}}\n",
            "      if [ \"$p\" != \"$hint\" ] && has_tag \"$p\"; then\n",
            "        found=\"$found $p\"\n",
            "      fi\n",
            "    done\n",
            "  fi\n",
            "  printf '%s' \"$found\"\n",
            "}}\n",
            "any_dir_alive() {{\n",
            "  for p in $1; do\n",
            "    if [ -d \"/proc/$p\" ]; then return 0; fi\n",
            "  done\n",
            "  return 1\n",
            "}}\n",
            "pids=$(find_matching)\n",
            "if [ -z \"$pids\" ]; then printf 'STOP_RESULT=STOPPED\\n'; exit 0; fi\n",
            "for p in $pids; do\n",
            "  if has_tag \"$p\"; then kill -TERM \"$p\" 2>/dev/null || true; fi\n",
            "done\n",
            "if ! any_dir_alive \"$pids\"; then\n",
            "  pids=$(find_matching)\n",
            "  if [ -z \"$pids\" ]; then printf 'STOP_RESULT=STOPPED\\n'; exit 0; fi\n",
            "fi\n",
            "if sleep {sleep_secs} 2>/dev/null; then\n",
            "  use_frac=1\n",
            "  max_iters={frac_iters}\n",
            "  i=1\n",
            "else\n",
            "  use_frac=0\n",
            "  max_iters={int_iters}\n",
            "  sleep 1 2>/dev/null || true\n",
            "  i=1\n",
            "fi\n",
            "while [ \"$i\" -lt \"$max_iters\" ]; do\n",
            "  if ! any_dir_alive \"$pids\"; then\n",
            "    pids=$(find_matching)\n",
            "    if [ -z \"$pids\" ]; then printf 'STOP_RESULT=STOPPED\\n'; exit 0; fi\n",
            "  fi\n",
            "  if [ \"$use_frac\" = '1' ]; then\n",
            "    sleep {sleep_secs} 2>/dev/null || true\n",
            "  else\n",
            "    sleep 1 2>/dev/null || true\n",
            "  fi\n",
            "  i=$((i + 1))\n",
            "done\n",
            "for p in $pids; do\n",
            "  if [ -d \"/proc/$p\" ] && has_tag \"$p\"; then kill -KILL \"$p\" 2>/dev/null || true; fi\n",
            "done\n",
            "rem=$(find_matching)\n",
            "for p in $rem; do\n",
            "  if [ -d \"/proc/$p\" ] && has_tag \"$p\"; then kill -KILL \"$p\" 2>/dev/null || true; fi\n",
            "done\n",
            "all_killed=\"$pids $rem\"\n",
            "j=0\n",
            "while [ \"$j\" -lt 10 ]; do\n",
            "  if ! any_dir_alive \"$all_killed\"; then\n",
            "    printf 'STOP_RESULT=STOPPED\\n'\n",
            "    exit 0\n",
            "  fi\n",
            "  if [ \"$use_frac\" = '1' ]; then\n",
            "    sleep 0.05 2>/dev/null || true\n",
            "  else\n",
            "    sleep 1 2>/dev/null || true\n",
            "    break\n",
            "  fi\n",
            "  j=$((j + 1))\n",
            "done\n",
            "if ! any_dir_alive \"$all_killed\"; then\n",
            "  printf 'STOP_RESULT=STOPPED\\n'\n",
            "else\n",
            "  printf 'STOP_RESULT=UNCONFIRMED\\n'\n",
            "fi\n",
        ),
        quoted_tag = shell_quote(task_tag),
        quoted_pid = shell_quote(&pid_hint),
        frac_iters = frac_iters,
        int_iters = int_iters,
        sleep_secs = sleep_secs_str,
    );

    let never_cancel = AtomicBool::new(false);
    let wait = term_grace.saturating_add(Duration::from_secs(10));
    match host.exec_script(&script, wait, &never_cancel).await {
        Ok(cap)
            if !cap.timed_out
                && cap.exit_code == Some(0)
                && cap.stdout.contains("STOP_RESULT=STOPPED") =>
        {
            ProcessStopStatus::ConfirmedStopped
        }
        _ => ProcessStopStatus::Unconfirmed,
    }
}

/// 开始前检查目标路径祖先及要写入的目标子目录路径上是否存在任何符号链接目录（P0 实测红线 & P2「命令」）。
pub(crate) async fn ensure_no_symlink_dirs_on_target(
    target_host: &dyn DirectHost,
    target_label: &str,
    target_root: &str,
    candidate_rel_dirs: &[String],
    cancel: &AtomicBool,
) -> Result<(), SessionStepError> {
    validate_absolute_remote_path(target_root, "target root").map_err(SessionStepError::Failed)?;

    let mut paths_to_check: Vec<String> = ancestor_prefixes(target_root);
    let mut seen: HashSet<String> = paths_to_check.iter().cloned().collect();
    for rel in candidate_rel_dirs {
        let mut cur = String::new();
        for seg in rel.trim_matches('/').split('/') {
            if seg.is_empty() {
                continue;
            }
            cur = if cur.is_empty() {
                seg.to_owned()
            } else {
                format!("{cur}/{seg}")
            };
            let full = remote_path::join(target_root, &cur);
            if seen.insert(full.clone()) {
                paths_to_check.push(full);
            }
        }
    }

    for chunk in paths_to_check.chunks(200) {
        if cancel.load(Ordering::SeqCst) {
            return Err(SessionStepError::Cancelled);
        }
        if target_host.is_closed() {
            return Err(SessionStepError::Disconnected);
        }
        let mut body = String::from("# zt-op: check-symlink-dirs\nLC_ALL=C\nexport LC_ALL\n");
        for p in chunk {
            body.push_str(&format!(
                "if [ -L {q} ]; then printf 'SYMLINK=%s\\n' {q}; exit 0; fi\n",
                q = shell_quote(p)
            ));
        }
        body.push_str("printf 'OK=1\\n'\n");
        let cap = target_host
            .exec_script(&body, Duration::from_secs(15), cancel)
            .await
            .map_err(|_| {
                if target_host.is_closed() {
                    SessionStepError::Disconnected
                } else {
                    SessionStepError::Failed(
                        Reason::new(
                            rk::DIRECT_EXEC_FAILED,
                            format!("在 {target_label} 上检查目标目录失败"),
                        )
                        .with("host", target_label)
                        .with("detail", "symlink check failed"),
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
                "检查目标目录符号链接",
                "checking target directories for symbolic links",
            ));
        }
        for line in cap.stdout.lines() {
            if let Some(bad_path) = line.strip_prefix("SYMLINK=") {
                let p = bad_path.trim().to_owned();
                return Err(SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_TARGET_SYMLINK_DIR,
                        format!(
                            "目标路径上存在符号链接目录（{p}），继续直传会改动或删除原有链接，已拒绝传输"
                        ),
                    )
                    .with("path", p),
                ));
            }
        }
    }
    Ok(())
}

fn ancestor_prefixes(abs_path: &str) -> Vec<String> {
    let norm = remote_path::normalize(abs_path);
    let mut out = Vec::new();
    let mut acc = String::new();
    for seg in norm.split('/').filter(|s| !s.is_empty()) {
        acc.push('/');
        acc.push_str(seg);
        out.push(acc.clone());
    }
    out
}

#[derive(Debug)]
pub(crate) enum SessionStepError {
    Failed(Reason),
    Cancelled,
    Disconnected,
}

/// 顶层条目在冲突消解后的具体执行单元。
#[derive(Debug, Clone)]
enum TopWorkUnit {
    /// 整个顶层文件或整个顶层目录被跳过（0 个文件写入目标）。
    Skipped { files: u64, bytes: u64 },
    /// 在 `source_root -> target_root` 基目录下直接传输（顶层名不变：合并目录、覆盖已有文件或独占新建同名目录）。
    InPlace {
        top_name: String,
        is_dir: bool,
        policy: ExistingFilePolicy,
        needs_exclusive_mkdir: bool,
    },
    /// 顶层改名（`source_root/<src_name>` -> `target_root/<dst_name>`）。
    Renamed {
        src_name: String,
        dst_name: String,
        is_dir: bool,
    },
}

/// 要传的一个文件：先收进暂存目录，再按 `rule` 放到 `dst_rel`。
#[derive(Debug, Clone)]
struct StageItem {
    src_rel: String,
    dst_rel: String,
    source: FileStamp,
    rule: LandRule,
    /// 用户选了「合并，同名文件跳过」：放之前才冒出来的同名文件也跳过，不用问。
    skip_if_taken: bool,
}

/// 正在传的这一趟。落位有了结果的会从 `items` 里去掉，剩下的就是断线、取消时还没有结论的。
#[derive(Debug)]
struct PendingStage {
    stage_dir: String,
    /// 目标上记着「哪些已经放好、放好时是哪一版」的文件，见 [`read_land_receipts`]。
    receipts_path: String,
    /// 序号在这一趟里固定不变，和回执里的对应。
    items: BTreeMap<usize, StageItem>,
    /// rsync 正常结束后读到的暂存文件身份。还没读到就断了的为 `None`，此时没有任何文件落过位。
    idents: Option<HashMap<String, StagedIdent>>,
}

/// 一趟落位的结果。
#[derive(Debug, Default)]
struct LandSummary {
    skipped: Vec<StageItem>,
    blocked: Vec<StageItem>,
}

/// 每趟最多传多少再落位：文件会分批出现在目标上，覆盖已有文件时多占的空间也有上限。
#[derive(Debug, Clone, Copy)]
struct StageLimits {
    files: usize,
    bytes: u64,
}

const STAGE_LIMITS: StageLimits = StageLimits {
    files: 20_000,
    bytes: 2 * 1024 * 1024 * 1024,
};

/// 按数量和大小分趟。覆盖的和新文件分开（只有覆盖的需要拿旧文件做差量参照）。
fn split_stage_items(items: Vec<StageItem>, limits: StageLimits) -> Vec<Vec<StageItem>> {
    let mut out: Vec<Vec<StageItem>> = Vec::new();
    let mut bytes = 0u64;
    for item in items {
        let fits = out.last().is_some_and(|cur| {
            cur.len() < limits.files
                && bytes.saturating_add(item.source.size) <= limits.bytes
                && (cur[0].rule == LandRule::New) == (item.rule == LandRule::New)
        });
        if !fits {
            out.push(Vec::new());
            bytes = 0;
        }
        bytes = bytes.saturating_add(item.source.size);
        if let Some(cur) = out.last_mut() {
            cur.push(item);
        }
    }
    out
}

/// 一次运行里唯一确定的「源 → 目标」路径映射与授权目标集（H14）。
struct PlannedJobRoutes {
    top_skipped_files: u64,
    top_skipped_bytes: u64,
    candidate_dst_dirs: Vec<String>,
    dst_dir_to_src_rel: HashMap<String, String>,
    ordered_dst_files: Vec<String>,
    dst_to_src_rel: HashMap<String, String>,
    dst_to_src_top: HashMap<String, String>,
    dst_file_policy: HashMap<String, ExistingFilePolicy>,
    source_stamps_by_dst: HashMap<String, FileStamp>,
    authorized_top_targets: Vec<String>,
    authorized_target_paths: HashSet<String>,
}

fn top_segment_of(rel: &str) -> &str {
    let clean = rel.trim_matches('/');
    clean.split('/').next().unwrap_or(clean)
}

impl PlannedJobRoutes {
    fn build<'a>(
        target_root: &str,
        work_units: &[TopWorkUnit],
        src_by_top: &HashMap<&'a str, Vec<&'a RemoteTreeEntry>>,
    ) -> Self {
        let mut top_skipped_files = 0u64;
        let mut top_skipped_bytes = 0u64;
        let mut candidate_dst_dirs = Vec::new();
        let mut dst_dir_to_src_rel = HashMap::new();
        let mut ordered_dst_files = Vec::new();
        let mut dst_to_src_rel = HashMap::new();
        let mut dst_to_src_top = HashMap::new();
        let mut dst_file_policy = HashMap::new();
        let mut source_stamps_by_dst = HashMap::new();
        let mut authorized_top_targets = Vec::new();
        let mut seen_auth_tops: HashSet<String> = HashSet::new();
        let mut authorized_target_paths = HashSet::new();

        for unit in work_units {
            match unit {
                TopWorkUnit::Skipped { files, bytes } => {
                    top_skipped_files += *files;
                    top_skipped_bytes += *bytes;
                }
                TopWorkUnit::InPlace {
                    top_name, policy, ..
                } => {
                    let top_abs = remote_path::normalize(&remote_path::join(target_root, top_name));
                    if seen_auth_tops.insert(top_abs.clone()) {
                        authorized_top_targets.push(top_abs.clone());
                    }
                    authorized_target_paths.insert(top_abs);

                    if let Some(group) = src_by_top.get(top_name.as_str()) {
                        for &entry in group {
                            let dst_abs = remote_path::normalize(&remote_path::join(
                                target_root,
                                &entry.rel_path,
                            ));
                            match entry.kind {
                                EntryKindTag::Dir => {
                                    candidate_dst_dirs.push(entry.rel_path.clone());
                                    dst_dir_to_src_rel
                                        .insert(entry.rel_path.clone(), entry.rel_path.clone());
                                    dst_to_src_top.insert(entry.rel_path.clone(), top_name.clone());
                                    authorized_target_paths.insert(dst_abs);
                                }
                                EntryKindTag::File => {
                                    if let Some(st) = entry.stamp {
                                        authorized_target_paths.insert(dst_abs);
                                        ordered_dst_files.push(entry.rel_path.clone());
                                        dst_to_src_rel
                                            .insert(entry.rel_path.clone(), entry.rel_path.clone());
                                        dst_to_src_top
                                            .insert(entry.rel_path.clone(), top_name.clone());
                                        dst_file_policy.insert(entry.rel_path.clone(), *policy);
                                        source_stamps_by_dst.insert(entry.rel_path.clone(), st);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                TopWorkUnit::Renamed {
                    src_name, dst_name, ..
                } => {
                    let top_abs = remote_path::normalize(&remote_path::join(target_root, dst_name));
                    if seen_auth_tops.insert(top_abs.clone()) {
                        authorized_top_targets.push(top_abs.clone());
                    }
                    authorized_target_paths.insert(top_abs);

                    if let Some(group) = src_by_top.get(src_name.as_str()) {
                        for &entry in group {
                            let dst_rel =
                                map_src_rel_to_dst_rel(&entry.rel_path, src_name, dst_name);
                            let dst_abs =
                                remote_path::normalize(&remote_path::join(target_root, &dst_rel));
                            match entry.kind {
                                EntryKindTag::Dir => {
                                    candidate_dst_dirs.push(dst_rel.clone());
                                    dst_dir_to_src_rel
                                        .insert(dst_rel.clone(), entry.rel_path.clone());
                                    dst_to_src_top.insert(dst_rel, src_name.clone());
                                    authorized_target_paths.insert(dst_abs);
                                }
                                EntryKindTag::File => {
                                    if let Some(st) = entry.stamp {
                                        authorized_target_paths.insert(dst_abs);
                                        ordered_dst_files.push(dst_rel.clone());
                                        dst_to_src_rel
                                            .insert(dst_rel.clone(), entry.rel_path.clone());
                                        dst_to_src_top.insert(dst_rel.clone(), src_name.clone());
                                        dst_file_policy.insert(
                                            dst_rel.clone(),
                                            ExistingFilePolicy::NeedsPrompt,
                                        );
                                        source_stamps_by_dst.insert(dst_rel.clone(), st);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }

        Self {
            top_skipped_files,
            top_skipped_bytes,
            candidate_dst_dirs,
            dst_dir_to_src_rel,
            ordered_dst_files,
            dst_to_src_rel,
            dst_to_src_top,
            dst_file_policy,
            source_stamps_by_dst,
            authorized_top_targets,
            authorized_target_paths,
        }
    }
}

/// H14 第 3 条保险：启动每一趟 `rsync` 之前，逐个核对这一趟会写到的所有目标路径，
/// 必须全部位于本任务私有暂存目录 `temp_dir/...` 或用户已确认的 `authorized_targets` 内；有一个越界即停下！
pub(crate) fn ensure_pass_targets_authorized(
    temp_dir: &str,
    authorized_targets: &HashSet<String>,
    pass_target_root: &str,
    list_entries: &[String],
) -> Result<(), Reason> {
    let norm_temp = remote_path::normalize(temp_dir);
    let temp_prefix = format!("{norm_temp}/");
    let norm_pass_root = remote_path::normalize(pass_target_root);
    let inside_temp = norm_pass_root == norm_temp || norm_pass_root.starts_with(&temp_prefix);

    for rel in list_entries {
        let clean = rel.trim_end_matches('/');
        if clean.is_empty() || clean == "." || clean == ".." || clean.split('/').any(|s| s == "..")
        {
            return Err(Reason::new(
                rk::DIRECT_UNAUTHORIZED_TARGET,
                format!("拒绝启动 rsync：即将写入的目标路径 {rel} 不在用户已确认的范围内"),
            )
            .with("path", rel.clone()));
        }
        let dst_abs = remote_path::normalize(&remote_path::join(pass_target_root, clean));
        if inside_temp && dst_abs.starts_with(&temp_prefix) {
            continue;
        }
        if !authorized_targets.contains(&dst_abs) {
            return Err(Reason::new(
                rk::DIRECT_UNAUTHORIZED_TARGET,
                format!("拒绝启动 rsync：即将写入的目标路径 {dst_abs} 不在用户已确认的范围内"),
            )
            .with("path", dst_abs));
        }
    }
    Ok(())
}

fn renamed_to(decision: &DirectTopConflictDecision) -> Option<&str> {
    match decision {
        DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(n))
        | DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(n)) => Some(n.trim()),
        _ => None,
    }
}

fn writes_into_existing(decision: &DirectTopConflictDecision) -> bool {
    matches!(
        decision,
        DirectTopConflictDecision::File(DirectFileConflictChoice::Overwrite)
            | DirectTopConflictDecision::Dir(
                DirectDirConflictChoice::MergeOverwrite
                    | DirectDirConflictChoice::MergeSkipExisting
            )
    )
}

/// 和别的条目撞名的改名条目：`(源条目名, 目标名)`。原名条目（或第一个）保留这个名字。
fn duplicated_rename_targets(units: &[TopWorkUnit]) -> Vec<(String, String)> {
    let mut claims: Vec<(&str, &str, bool)> = Vec::new(); // (目标名, 源名, 是否改名)
    for unit in units {
        match unit {
            TopWorkUnit::Skipped { .. } => {}
            TopWorkUnit::InPlace { top_name, .. } => claims.push((top_name, top_name, false)),
            TopWorkUnit::Renamed {
                src_name, dst_name, ..
            } => claims.push((dst_name, src_name, true)),
        }
    }
    // 原名条目排在前面，剩下的顺序不变：每个名字的第一个就是保留者。
    claims.sort_by_key(|&(_, _, renamed)| renamed);
    let mut held: HashSet<&str> = HashSet::new();
    claims
        .into_iter()
        .filter(|&(dst, _, renamed)| !held.insert(dst) && renamed)
        .map(|(dst, src, _)| (src.to_owned(), dst.to_owned()))
        .collect()
}

fn insert_prompt_snapshot_for_top(
    out: &mut HashMap<String, HashMap<String, PreTargetRecord>>,
    src_top: &str,
    dst_top: &str,
    targets: &HashMap<String, (EntryKindTag, Option<FileStamp>)>,
) {
    let mut snap = HashMap::new();
    for (rel, &(kind, file_stamp)) in targets {
        if rel_belongs_to_top(rel, src_top)
            || (dst_top != src_top && rel_belongs_to_top(rel, dst_top))
        {
            snap.insert(rel.clone(), PreTargetRecord { kind, file_stamp });
        }
    }
    out.insert(src_top.to_owned(), snap);
}

fn rel_belongs_to_top(rel: &str, top: &str) -> bool {
    rel == top
        || rel
            .strip_prefix(top)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// 把目标侧相对路径映射回源侧相对路径，或反向映射。
fn map_src_rel_to_dst_rel(src_rel: &str, src_top: &str, dst_top: &str) -> String {
    if src_top == dst_top {
        return src_rel.to_owned();
    }
    if src_rel == src_top {
        return dst_top.to_owned();
    }
    if let Some(rest) = src_rel.strip_prefix(&format!("{src_top}/")) {
        return format!("{dst_top}/{rest}");
    }
    src_rel.to_owned()
}

/// 单个直传任务会话（管理锁、粘性取消标记、进程查停、完成记录、顶层冲突消解、独占落盘和收尾核对）。
pub struct DirectCopySession {
    task_tag: String,
    input: DirectTransferInput,
    target_server_key: String,
    temp_dir: String,
    locks: Arc<TargetLocks>,
    held_guards: Vec<TargetGuard>,
    locked_paths: HashSet<String>,
    journal: Option<Arc<DirectCopyJournal>>,
    term_grace: Duration,
    scan_idle_timeout: Duration,

    state: DirectJobState,
    /// P2「取消」第 4 条：粘性取消标记——断线、重连、状态变化绝不清掉它；只有用户之后显式点「重试」才清除。
    cancel_requested: bool,
    channel_cancel: Arc<AtomicBool>,
    route: Option<DirectRoute>,
    last_unavailable_report: Option<DirectProbeReport>,
    runner_pid: Option<u32>,
    remote_started: bool,
    ever_remote_started: bool,
    temp_dir_prepared: bool,
    /// H6：独立追踪「远端进程是否尚未确认停掉」，不靠失败原因来猜。
    process_stop_unconfirmed: bool,
    last_unconfirmed_is_source: bool,

    /// P3 第 1 条：每个顶层条目的同名冲突选择（`top_name -> DirectTopConflictDecision`）。
    top_decisions: HashMap<String, DirectTopConflictDecision>,
    /// 开始前检测出、尚未回答的顶层同名冲突列表（供界面冲突面板展示）。
    pending_top_conflicts: Vec<DirectTopConflict>,
    /// P3 第 4 条：本次任务已经成功独占 `mkdir` 创建过的顶层目标目录绝对路径集合（重试时允许继续往里写）。
    created_top_dirs: HashSet<String>,
    /// H14：当前轮次唯一授权写入的目标绝对路径白名单（供每趟 `rsync` 启动前逐项硬校验）。
    authorized_target_paths: HashSet<String>,

    initial_top_kinds: HashMap<String, EntryKindTag>,
    initial_targets: HashMap<String, PreTargetRecord>,
    initial_snapshot_recorded: bool,
    /// H4：弹出同名/变化面板时为每个顶层条目拍下的目标快照，供用户重新选择后刷新该条目快照并在覆盖前核对。
    prompted_target_snapshots: HashMap<String, HashMap<String, PreTargetRecord>>,
    /// K2：首次回答「覆盖 / 合并覆盖」的条目，弹窗当时看到的目标；记录初始快照时以它为准。
    bound_prompt_snapshots: HashMap<String, HashMap<String, PreTargetRecord>>,
    verify_unchanged_before_overwrite: HashMap<String, FileStamp>,
    ledger: CompletionLedger,

    attempt_source_label: String,
    attempt_target_label: String,
    /// 正在传、还没有全部落位的这一趟。
    pending_stage: Option<PendingStage>,
    /// 本任务建的子目录里，传完后还要改权限的（绝对路径 → 权限）。
    sub_dir_modes: HashMap<String, u32>,
    stage_limits: StageLimits,

    total_files: u64,
    done_files: u64,
    skipped_files: u64,
    total_bytes: u64,
    done_bytes: u64,
    skipped_bytes: u64,
    percent: Option<u8>,
    max_reported_percent: AtomicU8,
    speed_bps: Option<u64>,
    eta_secs: Option<u64>,
    landed_target: Option<String>,
    verified_summary: Option<Reason>,
    notes: Vec<Reason>,
}

impl DirectCopySession {
    /// 创建一个新的直传会话（尚未占锁、尚未发远端命令）。
    pub fn new(
        task_tag: String,
        target_server_key: String,
        input: DirectTransferInput,
        locks: Arc<TargetLocks>,
        journal: Option<Arc<DirectCopyJournal>>,
    ) -> Result<Self, Reason> {
        let temp_dir = temp_dir_for_task(&input.target_root, &task_tag)?;
        Ok(Self {
            task_tag,
            input,
            target_server_key,
            temp_dir,
            locks,
            held_guards: Vec::new(),
            locked_paths: HashSet::new(),
            journal,
            term_grace: DEFAULT_TERM_GRACE,
            scan_idle_timeout: DEFAULT_SCAN_IDLE_TIMEOUT,
            state: DirectJobState::Queued,
            cancel_requested: false,
            channel_cancel: Arc::new(AtomicBool::new(false)),
            route: None,
            last_unavailable_report: None,
            runner_pid: None,
            remote_started: false,
            ever_remote_started: false,
            temp_dir_prepared: false,
            process_stop_unconfirmed: false,
            last_unconfirmed_is_source: false,
            top_decisions: HashMap::new(),
            pending_top_conflicts: Vec::new(),
            created_top_dirs: HashSet::new(),
            authorized_target_paths: HashSet::new(),
            initial_top_kinds: HashMap::new(),
            initial_targets: HashMap::new(),
            initial_snapshot_recorded: false,
            prompted_target_snapshots: HashMap::new(),
            bound_prompt_snapshots: HashMap::new(),
            verify_unchanged_before_overwrite: HashMap::new(),
            ledger: CompletionLedger::new(),
            attempt_source_label: String::new(),
            attempt_target_label: String::new(),
            pending_stage: None,
            sub_dir_modes: HashMap::new(),
            stage_limits: STAGE_LIMITS,
            total_files: 0,
            done_files: 0,
            skipped_files: 0,
            total_bytes: 0,
            done_bytes: 0,
            skipped_bytes: 0,
            percent: None,
            max_reported_percent: AtomicU8::new(0),
            speed_bps: None,
            eta_secs: None,
            landed_target: None,
            verified_summary: None,
            notes: Vec::new(),
        })
    }

    /// 调整 `TERM -> KILL` 宽限时间（生产默认 5 秒；单测可设几十毫秒加速）。
    pub fn set_term_grace(&mut self, grace: Duration) {
        self.term_grace = grace;
    }

    /// 调整目录树流式扫描的「无新输出」空闲超时时长（生产默认 120 秒；单测可缩短验证）。
    pub fn set_scan_idle_timeout(&mut self, idle_timeout: Duration) {
        self.scan_idle_timeout = idle_timeout;
    }

    /// 取出最近一次因检测未通过而停下的完整双向诊断报告（H13.3：供重试检测失败时和首次一样弹窗列出两个方向原因）。
    pub fn take_last_unavailable_report(&mut self) -> Option<DirectProbeReport> {
        self.last_unavailable_report.take()
    }

    /// 记录用户对某个顶层同名条目的决定（文件 3 种 / 目录 4 种选择）。
    pub fn set_top_decision(
        &mut self,
        top_name: impl Into<String>,
        decision: DirectTopConflictDecision,
    ) {
        let key = top_name.into().trim_matches('/').to_owned();
        let prev_renamed_dst = self
            .top_decisions
            .get(&key)
            .and_then(renamed_to)
            .map(str::to_owned);
        // 改名之后弹出的面板显示的是新名字，用户并没有看过原名位置，覆盖 / 合并不能套到原名上。
        // 界面不给这几个选项，这里兜底：保留原来的改名决定，下一次运行重新问。
        if prev_renamed_dst.as_deref().is_some_and(|od| od != key)
            && writes_into_existing(&decision)
        {
            return;
        }
        self.pending_top_conflicts.retain(|c| c.top_name != key);

        let old_dst = prev_renamed_dst.clone().unwrap_or_else(|| key.clone());
        let new_dst = renamed_to(&decision).map_or_else(|| key.clone(), str::to_owned);
        // 别的条目正在用的名字下面的记录不归这个决定管。
        let prev_own_dst = prev_renamed_dst.filter(|od| !self.name_claimed_by_other(od, &key));
        let overwrite = matches!(
            decision,
            DirectTopConflictDecision::File(DirectFileConflictChoice::Overwrite)
                | DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite)
        );
        let under_this = |r: &str| {
            rel_belongs_to_top(r, &key)
                || prev_own_dst
                    .as_deref()
                    .is_some_and(|od| rel_belongs_to_top(r, od))
        };
        let shown = self.prompted_target_snapshots.remove(&key);

        // H4.1 & H4.3：已启动过的任务在「需要处理」中对某个顶层条目重新选择后：
        // 1. 该条目下的目标快照更新为用户刚看到的那一份；
        // 2. 原来目标未被改动的完成记录保留，和用户看到的不一致的记录清掉以执行新选择；
        // 3. 若选了「覆盖 / 合并覆盖」，记住用户看到的那份目标快照，覆盖前再次核对未被二次改动。
        if self.initial_snapshot_recorded {
            if let Some(snap_for_top) = &shown {
                self.initial_targets.retain(|r, _| !under_this(r));
                for (r, pre) in snap_for_top {
                    self.initial_targets.insert(r.clone(), *pre);
                }

                let stale_ledger_keys: Vec<String> = self
                    .ledger
                    .keys()
                    .filter(|r| under_this(r))
                    .filter(|r| {
                        let rec_target = self.ledger.get(r).map(|rec| rec.target);
                        let cur_target = snap_for_top
                            .get(*r)
                            .and_then(|p| (p.kind == EntryKindTag::File).then_some(p.file_stamp))
                            .flatten();
                        rec_target.is_none() || cur_target != rec_target
                    })
                    .cloned()
                    .collect();
                for r in stale_ledger_keys {
                    self.ledger.remove(&r);
                }
                // 「自己写的版本」只保留和用户刚看到的那一份一致的。
                self.ledger.retain_own_versions(|r, stamp| {
                    !under_this(r) || snap_for_top.get(r).and_then(|p| p.file_stamp) == Some(stamp)
                });
                self.verify_unchanged_before_overwrite
                    .retain(|r, _| !under_this(r));
            }
        }
        if let Some(snap_for_top) = shown.as_ref().filter(|_| overwrite) {
            for (r, pre) in snap_for_top {
                if pre.kind == EntryKindTag::File && self.ledger.get(r).is_none() {
                    if let Some(st) = pre.file_stamp {
                        self.verify_unchanged_before_overwrite.insert(r.clone(), st);
                    }
                }
            }
        }
        // K2：第一次回答时还没有初始快照。选覆盖的绑定弹窗里看到的那一份；其他选择按当时现状走。
        match shown {
            Some(snap) if overwrite && !self.initial_snapshot_recorded => {
                self.bound_prompt_snapshots.insert(key.clone(), snap);
            }
            _ => {
                self.bound_prompt_snapshots.remove(&key);
            }
        }

        // 目标名换了：旧名字和新名字下面以前的记录都不是这个决定写出来的。
        if old_dst != new_dst {
            for name in [&old_dst, &new_dst] {
                if !self.name_claimed_by_other(name, &key) {
                    self.forget_records_under(name);
                }
            }
        }
        self.top_decisions.insert(key, decision);
    }

    /// 除 `key` 之外还有没有别的顶层条目要写到目标端的 `name`。
    fn name_claimed_by_other(&self, name: &str, key: &str) -> bool {
        self.input
            .top_entries
            .iter()
            .map(|t| t.trim_matches('/'))
            .filter(|t| *t != key)
            .any(|t| match self.top_decisions.get(t) {
                Some(DirectTopConflictDecision::File(DirectFileConflictChoice::Skip))
                | Some(DirectTopConflictDecision::Dir(DirectDirConflictChoice::SkipDir)) => false,
                decision => decision.and_then(renamed_to).unwrap_or(t) == name,
            })
    }

    fn forget_records_under(&mut self, top: &str) {
        let stale: Vec<String> = self
            .ledger
            .keys()
            .filter(|r| rel_belongs_to_top(r, top))
            .cloned()
            .collect();
        for r in stale {
            self.ledger.remove(&r);
        }
        self.ledger
            .retain_own_versions(|r, _| !rel_belongs_to_top(r, top));
        self.verify_unchanged_before_overwrite
            .retain(|r, _| !rel_belongs_to_top(r, top));
    }

    /// 尚未回答的顶层同名冲突列表。
    pub fn pending_top_conflicts(&self) -> &[DirectTopConflict] {
        &self.pending_top_conflicts
    }

    pub fn state(&self) -> &DirectJobState {
        &self.state
    }

    pub fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    /// H9：用户点击取消的那一刻立即记录粘性取消意图（哪怕此时连接已断、尚未来得及走远端停进程）。
    pub fn request_cancel(&mut self) {
        self.cancel_requested = true;
        self.channel_cancel.store(true, Ordering::SeqCst);
    }

    /// H1：在新一轮或重连恢复启动前分配新的通道中断开关，并与界面控制柄同步。
    pub fn prepare_fresh_channel_cancel(&mut self) -> Arc<AtomicBool> {
        self.channel_cancel = Arc::new(AtomicBool::new(false));
        Arc::clone(&self.channel_cancel)
    }

    pub fn initial_snapshot_recorded(&self) -> bool {
        self.initial_snapshot_recorded
    }

    pub fn process_stop_unconfirmed(&self) -> bool {
        self.process_stop_unconfirmed
    }

    pub fn temp_dir_prepared(&self) -> bool {
        self.temp_dir_prepared
    }

    pub fn locks_held(&self) -> bool {
        !self.held_guards.is_empty()
    }

    pub fn channel_cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.channel_cancel)
    }

    pub fn ledger(&self) -> &CompletionLedger {
        &self.ledger
    }

    pub fn snapshot(&self) -> DirectJobSnapshot {
        DirectJobSnapshot {
            task_tag: self.task_tag.clone(),
            state: self.state.clone(),
            cancel_requested: self.cancel_requested,
            process_stop_unconfirmed: self.process_stop_unconfirmed,
            temp_dir_prepared: self.temp_dir_prepared,
            locks_held: self.locks_held(),
            route: self.route.clone(),
            runner_pid: self.runner_pid,
            total_files: self.total_files,
            done_files: self.done_files,
            skipped_files: self.skipped_files,
            total_bytes: self.total_bytes,
            done_bytes: self.done_bytes,
            skipped_bytes: self.skipped_bytes,
            percent: self.percent,
            speed_bps: self.speed_bps,
            eta_secs: self.eta_secs,
            temp_dir: self.temp_dir.clone(),
            landed_target: self.landed_target.clone(),
            verified_summary: self.verified_summary.clone(),
            notes: self.notes.clone(),
        }
    }

    /// 在 `TargetLocks` 里占住本次任务的所有顶层目标路径（含改名后的新目标路径）。
    pub fn acquire_target_locks(&mut self) -> Result<(), SftpError> {
        let mut desired: Vec<String> = Vec::new();
        let mut seen_desired: HashSet<String> = HashSet::new();
        for top in &self.input.top_entries {
            let clean = top.trim_matches('/');
            let dest_name = match self.top_decisions.get(clean) {
                Some(DirectTopConflictDecision::File(DirectFileConflictChoice::Skip))
                | Some(DirectTopConflictDecision::Dir(DirectDirConflictChoice::SkipDir)) => {
                    continue;
                }
                Some(DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(n)))
                | Some(DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(n))) => {
                    n.trim().to_owned()
                }
                _ => clean.to_owned(),
            };
            let full_target =
                remote_path::normalize(&remote_path::join(&self.input.target_root, &dest_name));
            if !self.locked_paths.contains(&full_target) && seen_desired.insert(full_target.clone())
            {
                desired.push(full_target);
            }
        }

        let mut new_guards = Vec::with_capacity(desired.len());
        for full_target in &desired {
            match self
                .locks
                .try_acquire_remote(&self.target_server_key, full_target)
            {
                Ok(g) => new_guards.push(g),
                Err(busy) => {
                    drop(new_guards);
                    return Err(busy);
                }
            }
        }
        for p in desired {
            self.locked_paths.insert(p);
        }
        self.held_guards.extend(new_guards);
        Ok(())
    }

    fn acquire_exact_target_locks(&mut self, exact_tops: &[String]) -> Result<(), SftpError> {
        let mut desired: Vec<String> = Vec::new();
        let mut seen_desired: HashSet<String> = HashSet::new();
        for full_target in exact_tops {
            let norm = remote_path::normalize(full_target);
            if !self.locked_paths.contains(&norm) && seen_desired.insert(norm.clone()) {
                desired.push(norm);
            }
        }
        let mut new_guards = Vec::with_capacity(desired.len());
        for full_target in &desired {
            match self
                .locks
                .try_acquire_remote(&self.target_server_key, full_target)
            {
                Ok(g) => new_guards.push(g),
                Err(busy) => {
                    drop(new_guards);
                    return Err(busy);
                }
            }
        }
        for p in desired {
            self.locked_paths.insert(p);
        }
        self.held_guards.extend(new_guards);
        Ok(())
    }

    fn release_locks_after_confirmed_stop(&mut self) {
        self.held_guards.clear();
        self.locked_paths.clear();
        self.remote_started = false;
        self.process_stop_unconfirmed = false;
    }

    /// 还没开始跑（排到名额时没连上，或重试 / 答完询问后刚要跑）就断线：不管原来停在哪个
    /// 状态都挂到「状态未知」，重连后按原任务恢复。`cancelled` 是用户这一次有没有点取消。
    pub fn park_for_reconnect(&mut self, cancelled: bool) {
        if matches!(self.state, DirectJobState::Done | DirectJobState::Skipped) {
            return;
        }
        self.cancel_requested = cancelled;
        self.channel_cancel.store(true, Ordering::SeqCst);
        self.state = DirectJobState::StatusUnknown;
    }

    /// 连接断开通知（P2「断线和重连」第 1 条 & H1）。
    ///
    /// 注意：只中断当前通道（`channel_cancel`），绝不设置 `cancel_requested`！
    /// 检测阶段（会话尚在 `Queued` / `Probing`）断线时也统一转入 `StatusUnknown`，保证重连后自动重检并续传。
    pub fn mark_disconnected(&mut self) {
        self.channel_cancel.store(true, Ordering::SeqCst);
        self.drop_to_unknown_if_live();
    }

    fn drop_to_unknown_if_live(&mut self) {
        if matches!(
            self.state,
            DirectJobState::Queued
                | DirectJobState::Probing
                | DirectJobState::Preparing
                | DirectJobState::Transferring
                | DirectJobState::Verifying
                | DirectJobState::Cancelling
        ) {
            self.state = DirectJobState::StatusUnknown;
        }
    }

    /// 状态未知或进程未确认停掉期间，用户在二次确认框点确认「不再跟踪（服务器上可能还在传）」。
    pub fn abandon_tracking_confirmed(&mut self) -> bool {
        if !self.process_stop_unconfirmed && !self.state.can_abandon_tracking() {
            return false;
        }
        self.release_locks_after_confirmed_stop();
        self.state = DirectJobState::Cancelled;
        true
    }

    /// 用户点击「取消」。
    pub async fn cancel(
        &mut self,
        source_host: &dyn DirectHost,
        target_host: &dyn DirectHost,
    ) -> DirectJobState {
        self.cancel_requested = true;
        self.channel_cancel.store(true, Ordering::SeqCst);

        if matches!(
            self.state,
            DirectJobState::Done | DirectJobState::Cancelled | DirectJobState::Skipped
        ) {
            return self.state.clone();
        }

        if !self.remote_started && !self.process_stop_unconfirmed {
            if self.temp_dir_prepared {
                let _ = self.clean_target_temp_dir(target_host).await;
            }
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Cancelled;
            return self.state.clone();
        }

        self.state = DirectJobState::Cancelling;
        if self.stop_both_hosts(source_host, target_host).await {
            self.settle_pending_stage(target_host).await;
            // 只显示确认放好的数量（进度里报过的可能还没落位）。
            self.done_files = self.done_files.min(self.ledger.len() as u64);
            let _ = self.clean_target_temp_dir(target_host).await;
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Cancelled;
        } else if source_host.is_closed() || target_host.is_closed() {
            self.state = DirectJobState::StatusUnknown;
        } else {
            let bad_host = if self.last_unconfirmed_is_source {
                if self.attempt_source_label.is_empty() {
                    "source".to_owned()
                } else {
                    self.attempt_source_label.clone()
                }
            } else if self.attempt_target_label.is_empty() {
                "target".to_owned()
            } else {
                self.attempt_target_label.clone()
            };
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("无法确认 {bad_host} 上的旧传输进程是否已退出"),
                )
                .with("host", bad_host),
            );
        }
        self.state.clone()
    }

    /// 重连成功后的恢复流程。
    pub async fn handle_reconnected(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        self.handle_reconnected_with_callbacks(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            None,
            None,
            on_progress,
        )
        .await
    }

    /// 带状态变更与扫描进度回调的重连恢复流程（H16：进入传输前与核对前同步完整快照给界面）。
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_reconnected_with_callbacks(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
        on_state_change: Option<&(dyn Fn(DirectJobSnapshot) + Send + Sync)>,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        // 断线通知要等旧任务放开会话才记得上，可能比重连还晚到。既然已经重连，还停在「传输中」
        // 之类的都是断线前的状态；不能原样返回，否则界面会一直显示传输中。
        // 通道开关不动：界面刚换了新的一把，取消要靠它。
        self.drop_to_unknown_if_live();
        if !matches!(self.state, DirectJobState::StatusUnknown) {
            return self.state.clone();
        }

        if !self.stop_both_hosts(source_host, target_host).await {
            if source_host.is_closed() || target_host.is_closed() {
                self.state = DirectJobState::StatusUnknown;
                return self.state.clone();
            }
            let bad_host = if self.last_unconfirmed_is_source {
                source_spec.label.clone()
            } else {
                target_spec.label.clone()
            };
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("重连后仍无法确认 {bad_host} 上的旧传输进程是否已退出"),
                )
                .with("host", bad_host),
            );
            return self.state.clone();
        }

        // H2 / H3：先确认两边旧进程都已停下，再补扫目标把上一轮真实落盘且碰过的文件补记入 ledger！
        self.settle_pending_stage(target_host).await;

        if self.cancel_requested {
            let _ = self.clean_target_temp_dir(target_host).await;
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Cancelled;
            return self.state.clone();
        }

        // H1：重连继续前必须换一个新的通道开关（若界面已提前调用 prepare_fresh_channel_cancel 则沿用同一把 false 开关）。
        if self.channel_cancel.load(Ordering::SeqCst) {
            self.channel_cancel = Arc::new(AtomicBool::new(false));
        }
        let is_resume = self.initial_snapshot_recorded;
        self.execute_run(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            is_resume,
            on_scan_progress,
            on_state_change,
            on_progress,
        )
        .await
    }

    /// 用户在失败 / 已取消 / 需要处理（含答完同名冲突面板、或「重新检查」旧进程状态）状态点击继续或重试。
    pub async fn retry(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> Result<DirectJobState, Reason> {
        self.retry_with_callbacks(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            None,
            None,
            on_progress,
        )
        .await
    }

    /// 带状态变更与扫描进度回调的重试入口（H16 & H13.3）。
    #[allow(clippy::too_many_arguments)]
    pub async fn retry_with_callbacks(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
        on_state_change: Option<&(dyn Fn(DirectJobSnapshot) + Send + Sync)>,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> Result<DirectJobState, Reason> {
        if !self.state.can_retry() && !self.process_stop_unconfirmed {
            return Err(Reason::new(
                rk::DIRECT_STATUS_UNKNOWN,
                "当前状态不能重试直传",
            ));
        }
        // H6：重试或重新检查之前，必须先停掉两台服务器上的旧进程并确认它们已经退出！
        // 确认不了就留在原状态，绝不开新的 rsync！
        let had_unconfirmed_reason = matches!(
            &self.state,
            DirectJobState::NeedsAttention(r) if r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED
        );
        if self.remote_started || self.process_stop_unconfirmed || had_unconfirmed_reason {
            if !self.stop_both_hosts(source_host, target_host).await {
                if source_host.is_closed() || target_host.is_closed() {
                    self.mark_disconnected();
                } else {
                    let bad_host = if self.last_unconfirmed_is_source {
                        source_spec.label.clone()
                    } else {
                        target_spec.label.clone()
                    };
                    self.state = DirectJobState::NeedsAttention(
                        Reason::new(
                            rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                            format!("仍无法确认 {bad_host} 上的旧传输进程是否已退出"),
                        )
                        .with("host", bad_host),
                    );
                }
                return Ok(self.state.clone());
            }
            self.settle_pending_stage(target_host).await;
        }
        self.cancel_requested = false;
        if self.channel_cancel.load(Ordering::SeqCst) {
            self.channel_cancel = Arc::new(AtomicBool::new(false));
        }
        let is_resume = self.initial_snapshot_recorded;
        Ok(self
            .execute_run(
                cache,
                source_host,
                source_spec,
                target_host,
                target_spec,
                is_resume,
                on_scan_progress,
                on_state_change,
                on_progress,
            )
            .await)
    }

    /// 首次启动执行直传。
    pub async fn run(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        self.run_with_scan_progress(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            None,
            on_progress,
        )
        .await
    }

    /// 带万级文件扫描/核对进度回调的执行入口（P3 第 9 条）。
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_scan_progress(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        self.run_with_callbacks(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            on_scan_progress,
            None,
            on_progress,
        )
        .await
    }

    /// 带状态变更与扫描进度回调的完整执行入口（H16：扫描完开传前、以及进入核对时均同步快照给界面）。
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_callbacks(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
        on_state_change: Option<&(dyn Fn(DirectJobSnapshot) + Send + Sync)>,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        if self.channel_cancel.load(Ordering::SeqCst) {
            self.channel_cancel = Arc::new(AtomicBool::new(false));
        }
        self.execute_run(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            false,
            on_scan_progress,
            on_state_change,
            on_progress,
        )
        .await
    }

    /// 改用本机中转前或移除失败记录时的清理（H6.3、H13.1、H13.2）：
    /// - 先停进程（确认停了才继续；确认不了则置 `process_stop_unconfirmed = true`、保留锁与状态并返回 `Err`）；
    /// - 再清理建过的目标端临时目录（即便只建了临时目录尚未启动 rsync 也会清；区分未连接目标 vs 清理失败）；
    /// - 全部确认后才释放本机 `TargetLocks`。
    pub async fn cleanup_before_remove_or_relay(
        &mut self,
        source_host: Option<&dyn DirectHost>,
        source_label: &str,
        target_host: Option<&dyn DirectHost>,
        target_label: &str,
    ) -> Result<Option<Reason>, Reason> {
        if self.process_stop_unconfirmed || !self.state.can_remove() {
            if self.process_stop_unconfirmed
                || matches!(
                    &self.state,
                    DirectJobState::NeedsAttention(r)
                        if r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED
                )
            {
                let host = if self.last_unconfirmed_is_source {
                    source_label
                } else {
                    target_label
                };
                return Err(Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("无法确认 {host} 上的直传进程已退出"),
                )
                .with("host", host));
            }
            return Err(Reason::new(
                rk::DIRECT_STATUS_UNKNOWN,
                "状态未知期间不能移除记录或改用本机中转",
            ));
        }

        if self.remote_started {
            let Some(sh) = source_host.filter(|h| !h.is_closed()) else {
                self.process_stop_unconfirmed = true;
                self.last_unconfirmed_is_source = true;
                let err = Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("当前未连接 {source_label}，无法确认其上的直传进程已退出"),
                )
                .with("host", source_label);
                self.state = DirectJobState::NeedsAttention(err.clone());
                return Err(err);
            };
            let Some(th) = target_host.filter(|h| !h.is_closed()) else {
                self.process_stop_unconfirmed = true;
                self.last_unconfirmed_is_source = false;
                let err = Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("当前未连接 {target_label}，无法确认其上的直传进程已退出"),
                )
                .with("host", target_label);
                self.state = DirectJobState::NeedsAttention(err.clone());
                return Err(err);
            };
            if !self.stop_both_hosts(sh, th).await {
                let bad = if self.last_unconfirmed_is_source {
                    source_label
                } else {
                    target_label
                };
                let err = Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("无法确认 {bad} 上的直传进程已退出"),
                )
                .with("host", bad);
                self.state = DirectJobState::NeedsAttention(err.clone());
                return Err(err);
            }
        } else if self.ever_remote_started {
            // 纵深防御：之前已确认过一次退出，但在移除/改用中转前对仍在线的主机再按 ZT_TASK 查停一次！
            if let Some(sh) = source_host.filter(|h| !h.is_closed()) {
                if stop_task_processes_on_host(sh, &self.task_tag, None, self.term_grace).await
                    != ProcessStopStatus::ConfirmedStopped
                {
                    self.process_stop_unconfirmed = true;
                    self.last_unconfirmed_is_source = true;
                    let err = Reason::new(
                        rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                        format!("无法确认 {source_label} 上的直传进程已退出"),
                    )
                    .with("host", source_label);
                    self.state = DirectJobState::NeedsAttention(err.clone());
                    return Err(err);
                }
            }
            if let Some(th) = target_host.filter(|h| !h.is_closed()) {
                if stop_task_processes_on_host(th, &self.task_tag, None, self.term_grace).await
                    != ProcessStopStatus::ConfirmedStopped
                {
                    self.process_stop_unconfirmed = true;
                    self.last_unconfirmed_is_source = false;
                    let err = Reason::new(
                        rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                        format!("无法确认 {target_label} 上的直传进程已退出"),
                    )
                    .with("host", target_label);
                    self.state = DirectJobState::NeedsAttention(err.clone());
                    return Err(err);
                }
            }
        }

        let leftover = if self.temp_dir_prepared {
            match target_host.filter(|h| !h.is_closed()) {
                None => Some(
                    Reason::new(
                        rk::DIRECT_TEMP_DIR_LEFTOVER,
                        format!(
                            "当前未连接 {target_label}，临时目录仍留在 {target_label}:{}",
                            self.temp_dir
                        ),
                    )
                    .with("host", target_label)
                    .with("path", &self.temp_dir),
                ),
                Some(th) => {
                    let ok = self.clean_target_temp_dir(th).await;
                    (!ok).then(|| {
                        Reason::new(
                            rk::DIRECT_TEMP_CLEANUP_FAILED,
                            format!(
                                "自动清理 {target_label}:{} 上的临时目录失败，请手动检查该目录",
                                self.temp_dir
                            ),
                        )
                        .with("host", target_label)
                        .with("path", &self.temp_dir)
                    })
                }
            }
        } else {
            None
        };

        self.release_locks_after_confirmed_stop();
        Ok(leftover)
    }

    async fn stop_both_hosts(
        &mut self,
        source_host: &dyn DirectHost,
        target_host: &dyn DirectHost,
    ) -> bool {
        let (src_pid, dst_pid) = match self.route.as_ref().map(|r| r.direction) {
            Some(DirectDirection::Pull) => (None, self.runner_pid),
            _ => (self.runner_pid, None),
        };
        let s1 = stop_task_processes_on_host(source_host, &self.task_tag, src_pid, self.term_grace)
            .await;
        let s2 = stop_task_processes_on_host(target_host, &self.task_tag, dst_pid, self.term_grace)
            .await;
        let ok =
            s1 == ProcessStopStatus::ConfirmedStopped && s2 == ProcessStopStatus::ConfirmedStopped;
        self.process_stop_unconfirmed = !ok;
        self.last_unconfirmed_is_source = s1 != ProcessStopStatus::ConfirmedStopped;
        if ok {
            self.remote_started = false;
        }
        ok
    }

    async fn clean_target_temp_dir(&mut self, target_host: &dyn DirectHost) -> bool {
        if target_host.is_closed() {
            return false;
        }
        let base = remote_path::file_name(&self.temp_dir);
        if !base.starts_with(".zeeterm-direct-tmp-") || !base.contains(&self.task_tag) {
            return false;
        }
        let never_cancel = AtomicBool::new(false);
        let script = format!(
            concat!(
                "# zt-op: remove-temp-dir\n",
                "LC_ALL=C\n",
                "export LC_ALL\n",
                "d={q}\n",
                "if [ -L \"$d\" ]; then exit 2; fi\n",
                "if [ -e \"$d\" ]; then rm -rf -- \"$d\" || exit 3; fi\n",
                "printf 'CLEANED=1\\n'\n",
            ),
            q = shell_quote(&self.temp_dir),
        );
        let ok = target_host
            .exec_script(&script, Duration::from_secs(10), &never_cancel)
            .await
            .map(|c| !c.timed_out && c.exit_code == Some(0) && c.stdout.contains("CLEANED=1"))
            .unwrap_or(false);
        if ok {
            self.temp_dir_prepared = false;
            if let Some(j) = &self.journal {
                let _ = j.record_cleaned(&self.task_tag, &self.target_server_key);
            }
        }
        ok
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn execute_run(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        is_resume: bool,
        on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
        on_state_change: Option<&(dyn Fn(DirectJobSnapshot) + Send + Sync)>,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        self.last_unavailable_report = None;
        self.attempt_source_label = source_spec.label.clone();
        self.attempt_target_label = target_spec.label.clone();
        if self.cancel_requested {
            return self.cancel(source_host, target_host).await;
        }
        // J3：所有入口（首次、答完同名询问、重试、重连）都经过这里。旧进程没确认停掉之前，
        // 绝不开新的 rsync，也不放锁；停掉了先把上一轮的结果补记下来。
        if self.remote_started || self.process_stop_unconfirmed {
            if !self.stop_both_hosts(source_host, target_host).await {
                if source_host.is_closed() || target_host.is_closed() {
                    self.state = DirectJobState::StatusUnknown;
                } else {
                    let bad_host = if self.last_unconfirmed_is_source {
                        &source_spec.label
                    } else {
                        &target_spec.label
                    };
                    self.state = DirectJobState::NeedsAttention(
                        Reason::new(
                            rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                            format!("仍无法确认 {bad_host} 上的旧传输进程是否已退出"),
                        )
                        .with("host", bad_host),
                    );
                }
                return self.state.clone();
            }
            self.settle_pending_stage(target_host).await;
        }

        // 先校验所有 Rename 目标名字合法，再统一占锁
        for decision in self.top_decisions.values() {
            let rename_opt = match decision {
                DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(n))
                | DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(n)) => Some(n),
                _ => None,
            };
            if let Some(name) = rename_opt {
                if let Err(bad) = validate_renamed_top_name(name) {
                    self.release_locks_after_confirmed_stop();
                    self.state = DirectJobState::NeedsAttention(bad);
                    return self.state.clone();
                }
            }
        }

        if let Err(err) = self.acquire_target_locks() {
            let path = match err {
                SftpError::TargetBusy { path } => path,
                other => other.to_string(),
            };
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_EXEC_FAILED,
                    format!("另一个传输任务正在写 {path}，等它结束后再试"),
                )
                .with("host", &target_spec.label)
                .with("detail", format!("target busy: {path}")),
            );
            return self.state.clone();
        }

        // 1. P1 路由检测 / 身份确认
        self.state = DirectJobState::Probing;
        if is_resume {
            cache.invalidate_host(source_host.server_key());
            cache.invalidate_host(target_host.server_key());
        }
        let cancel_flag = Arc::clone(&self.channel_cancel);
        let route = match resolve_direct_route(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            DIRECT_PROBE_BUDGET,
            cancel_flag.as_ref(),
        )
        .await
        {
            DirectProbeOutcome::Available(r) => r,
            DirectProbeOutcome::Cancelled => {
                if self.cancel_requested {
                    return self.cancel(source_host, target_host).await;
                }
                self.mark_disconnected();
                return self.state.clone();
            }
            DirectProbeOutcome::Unavailable(rep) => {
                if source_host.is_closed() || target_host.is_closed() {
                    self.mark_disconnected();
                    return self.state.clone();
                }
                let reason = rep
                    .push_attempts
                    .first()
                    .or_else(|| rep.pull_attempts.first())
                    .map(|a| a.reason.clone())
                    .unwrap_or_else(|| Reason::new(rk::DIRECT_PROBE_TIMEOUT, "直传检测未通过"));
                self.last_unavailable_report = Some(rep);
                self.release_locks_after_confirmed_stop();
                self.state = DirectJobState::NeedsAttention(reason);
                return self.state.clone();
            }
        };
        self.route = Some(route.clone());

        // 2. 流式扫描源目录树（万级文件不截断、带进度回调、可随时取消）
        self.state = DirectJobState::Preparing;
        if let Some(cb) = on_state_change {
            cb(self.snapshot());
        }
        let scan_idle = self.scan_idle_timeout;
        let src_entries = match scan_remote_entries_streaming(
            source_host,
            &source_spec.label,
            &self.input.source_root,
            &self.input.top_entries,
            DirectScanStage::PreparingSource,
            scan_idle,
            cancel_flag.as_ref(),
            on_scan_progress,
        )
        .await
        {
            Ok(list) => list,
            Err(err) => return self.handle_step_error(err, source_host, target_host).await,
        };

        // H11：按顶层名先一次性分组（O(entries + tops)，彻底消除所有「顶层条目数 × 文件数」循环与反复拼串）
        let wanted_top_set: HashSet<&str> = self
            .input
            .top_entries
            .iter()
            .map(|t| t.trim_matches('/'))
            .collect();
        let mut src_by_top: HashMap<&str, Vec<&RemoteTreeEntry>> =
            HashMap::with_capacity(wanted_top_set.len());
        let mut seen_tops: HashMap<String, (EntryKindTag, Option<FileStamp>, Option<u32>)> =
            HashMap::with_capacity(wanted_top_set.len());
        for entry in &src_entries {
            let clean_rel = entry.rel_path.trim_matches('/');
            let top_seg = top_segment_of(clean_rel);
            if wanted_top_set.contains(top_seg) {
                src_by_top.entry(top_seg).or_default().push(entry);
                if clean_rel == top_seg {
                    seen_tops.insert(clean_rel.to_owned(), (entry.kind, entry.stamp, entry.mode));
                }
            }
        }
        for top in &self.input.top_entries {
            let clean = top.trim_matches('/');
            let Some(&(kind_now, _, _)) = seen_tops.get(clean) else {
                let full_src = remote_path::join(&self.input.source_root, clean);
                self.release_locks_after_confirmed_stop();
                self.state = DirectJobState::NeedsAttention(
                    Reason::new(
                        rk::DIRECT_RECONNECT_SOURCE_TYPE_CHANGED,
                        format!("源条目 {full_src} 已不存在或类型发生变化，已停止传输"),
                    )
                    .with("path", full_src),
                );
                return self.state.clone();
            };
            if let Some(&prev_kind) = self.initial_top_kinds.get(clean) {
                if prev_kind != kind_now {
                    let full_src = remote_path::join(&self.input.source_root, clean);
                    self.release_locks_after_confirmed_stop();
                    self.state = DirectJobState::NeedsAttention(
                        Reason::new(
                            rk::DIRECT_RECONNECT_SOURCE_TYPE_CHANGED,
                            format!("源条目 {full_src} 已不存在或类型发生变化，已停止续传"),
                        )
                        .with("path", full_src),
                    );
                    return self.state.clone();
                }
            } else {
                self.initial_top_kinds.insert(clean.to_owned(), kind_now);
            }
        }

        // P3 第 7 条 & H11：仅在存在顶层目录时批量查真实路径，防止把目录复制进它自己或它的子目录里
        let src_dir_full_paths: Vec<String> = self
            .input
            .top_entries
            .iter()
            .filter_map(|top| {
                let clean = top.trim_matches('/');
                (seen_tops.get(clean).map(|(k, _, _)| *k) == Some(EntryKindTag::Dir))
                    .then(|| remote_path::join(&self.input.source_root, clean))
            })
            .collect();
        if !src_dir_full_paths.is_empty() {
            if let Some((dst_real, dst_boot)) = resolve_remote_realpath_and_boot_id(
                target_host,
                &self.input.target_root,
                cancel_flag.as_ref(),
            )
            .await
            {
                if let Some((src_reals, src_boot)) = resolve_remote_realpaths_and_boot_id_batch(
                    source_host,
                    &src_dir_full_paths,
                    cancel_flag.as_ref(),
                )
                .await
                {
                    let same_machine = (!src_boot.is_empty() && src_boot == dst_boot)
                        || source_host.server_key() == target_host.server_key();
                    for src_real in &src_reals {
                        if let Err(into_self) =
                            ensure_direct_not_into_self(same_machine, src_real, &dst_real)
                        {
                            self.release_locks_after_confirmed_stop();
                            self.state = DirectJobState::NeedsAttention(into_self);
                            return self.state.clone();
                        }
                    }
                }
            }
        }

        // 扫描目标端顶层与需检查的子树
        let mut target_scan_tops: Vec<String> = Vec::new();
        let mut seen_target_scan: HashSet<String> = HashSet::new();
        for top in &self.input.top_entries {
            let clean = top.trim_matches('/').to_owned();
            if seen_target_scan.insert(clean.clone()) {
                target_scan_tops.push(clean.clone());
            }
            if let Some(
                DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(n))
                | DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(n)),
            ) = self.top_decisions.get(&clean)
            {
                let rn = n.trim().to_owned();
                if seen_target_scan.insert(rn.clone()) {
                    target_scan_tops.push(rn);
                }
            }
        }

        let dst_entries = match scan_remote_entries_streaming(
            target_host,
            &target_spec.label,
            &self.input.target_root,
            &target_scan_tops,
            DirectScanStage::PreparingTarget,
            scan_idle,
            cancel_flag.as_ref(),
            on_scan_progress,
        )
        .await
        {
            Ok(list) => list,
            Err(err) => return self.handle_step_error(err, source_host, target_host).await,
        };

        let mut dst_by_rel: HashMap<String, (EntryKindTag, Option<FileStamp>)> = HashMap::new();
        for e in &dst_entries {
            dst_by_rel.insert(e.rel_path.clone(), (e.kind, e.stamp));
        }
        let existing_top_names: HashSet<String> = dst_by_rel
            .keys()
            .filter_map(|r| r.split('/').next().map(str::to_owned))
            .collect();

        // 3. P3 第 1–6 条：逐个顶层条目做类型冲突检查与同名处理决策
        self.pending_top_conflicts.clear();
        let mut work_units: Vec<TopWorkUnit> = Vec::new();

        for top in &self.input.top_entries {
            let clean = top.trim_matches('/');
            let (src_kind, src_top_stamp, _) = seen_tops[clean];
            let full_src = remote_path::join(&self.input.source_root, clean);
            let full_dst = remote_path::join(&self.input.target_root, clean);

            // 计算该顶层条目下的源普通文件数与总字节数（直接查预先按顶层名分好的组，O(1) 定位）
            let (unit_files, unit_bytes): (u64, u64) = src_by_top
                .get(clean)
                .map(|group| {
                    group
                        .iter()
                        .filter(|e| e.kind == EntryKindTag::File)
                        .fold((0, 0), |(fc, bc), e| {
                            (fc + 1, bc + e.stamp.map_or(0, |s| s.size))
                        })
                })
                .unwrap_or((0, 0));

            let dst_top = dst_by_rel.get(clean).copied();
            // 若这个顶层目录是上一轮由本任务自己独占创建的，重试时不把它当成外部同名冲突！
            let created_by_us = self
                .created_top_dirs
                .contains(&remote_path::normalize(&full_dst));
            // 同理，若这个单文件在上一轮已由本任务自己写进完成记录，重试时直接走完成记录对账！
            let completed_by_us = self.ledger.get(clean).is_some();

            // J4：改名的决定不看原名位置现在是什么（没有、文件还是目录），先定下来。
            let renamed = match src_kind {
                EntryKindTag::File | EntryKindTag::Dir => {
                    self.top_decisions.get(clean).and_then(renamed_to)
                }
                EntryKindTag::Symlink | EntryKindTag::Special => None,
            };
            if let Some(new_name) = renamed {
                let valid_new = match validate_renamed_top_name(new_name) {
                    Ok(v) => v,
                    Err(bad) => {
                        self.release_locks_after_confirmed_stop();
                        self.state = DirectJobState::NeedsAttention(bad);
                        return self.state.clone();
                    }
                };
                work_units.push(TopWorkUnit::Renamed {
                    src_name: clean.to_owned(),
                    dst_name: valid_new,
                    is_dir: src_kind == EntryKindTag::Dir,
                });
                continue;
            }

            // L4：明确选了「跳过」的同样不看目标现在还在不在。
            if matches!(
                (src_kind, self.top_decisions.get(clean)),
                (
                    EntryKindTag::File,
                    Some(DirectTopConflictDecision::File(
                        DirectFileConflictChoice::Skip
                    ))
                ) | (
                    EntryKindTag::Dir,
                    Some(DirectTopConflictDecision::Dir(
                        DirectDirConflictChoice::SkipDir
                    ))
                )
            ) {
                work_units.push(TopWorkUnit::Skipped {
                    files: unit_files,
                    bytes: unit_bytes,
                });
                continue;
            }

            match (src_kind, dst_top) {
                (EntryKindTag::Symlink, _) | (EntryKindTag::Special, _) => {
                    work_units.push(TopWorkUnit::Skipped { files: 0, bytes: 0 });
                }
                // 目标顶层不存在（或是上一轮我们自己独占建的/传完的）：
                (EntryKindTag::Dir, None) => {
                    work_units.push(TopWorkUnit::InPlace {
                        top_name: clean.to_owned(),
                        is_dir: true,
                        policy: ExistingFilePolicy::Overwrite,
                        needs_exclusive_mkdir: true,
                    });
                }
                (EntryKindTag::Dir, Some((EntryKindTag::Dir, _)))
                    if created_by_us && !self.top_decisions.contains_key(clean) =>
                {
                    work_units.push(TopWorkUnit::InPlace {
                        top_name: clean.to_owned(),
                        is_dir: true,
                        policy: ExistingFilePolicy::Overwrite,
                        needs_exclusive_mkdir: true,
                    });
                }
                (EntryKindTag::File, None) => {
                    work_units.push(TopWorkUnit::InPlace {
                        top_name: clean.to_owned(),
                        is_dir: false,
                        policy: ExistingFilePolicy::Overwrite,
                        needs_exclusive_mkdir: false,
                    });
                }
                (EntryKindTag::File, Some((EntryKindTag::File, dst_stamp)))
                    if (completed_by_us
                        || dst_stamp.is_some() && self.ledger.own_version(clean) == dst_stamp)
                        && !self.top_decisions.contains_key(clean) =>
                {
                    work_units.push(TopWorkUnit::InPlace {
                        top_name: clean.to_owned(),
                        is_dir: false,
                        policy: self.input.existing_policy,
                        needs_exclusive_mkdir: false,
                    });
                }
                // P3 第 6 条：类型冲突（源是文件、目标是目录，或反过来，或目标是符号链接）-> 直接报错，绝不删用户的目录！
                (EntryKindTag::File, Some((dst_kind, _))) if dst_kind != EntryKindTag::File => {
                    let err = type_conflict_reason(&full_src, src_kind, &full_dst, dst_kind);
                    self.release_locks_after_confirmed_stop();
                    self.state = DirectJobState::NeedsAttention(err);
                    return self.state.clone();
                }
                (EntryKindTag::Dir, Some((dst_kind, _))) if dst_kind != EntryKindTag::Dir => {
                    if dst_kind == EntryKindTag::Symlink {
                        self.release_locks_after_confirmed_stop();
                        self.state = DirectJobState::NeedsAttention(
                            Reason::new(
                                rk::DIRECT_TARGET_SYMLINK_DIR,
                                format!(
                                    "目标路径上存在符号链接目录（{full_dst}），继续直传会改动或删除原有链接，已拒绝传输"
                                ),
                            )
                            .with("path", full_dst),
                        );
                        return self.state.clone();
                    }
                    let err = type_conflict_reason(&full_src, src_kind, &full_dst, dst_kind);
                    self.release_locks_after_confirmed_stop();
                    self.state = DirectJobState::NeedsAttention(err);
                    return self.state.clone();
                }
                // 同名文件 vs 文件：
                (EntryKindTag::File, Some((EntryKindTag::File, dst_stamp))) => {
                    match self.top_decisions.get(clean).cloned() {
                        Some(DirectTopConflictDecision::File(
                            DirectFileConflictChoice::Overwrite,
                        )) => {
                            work_units.push(TopWorkUnit::InPlace {
                                top_name: clean.to_owned(),
                                is_dir: false,
                                policy: ExistingFilePolicy::Overwrite,
                                needs_exclusive_mkdir: false,
                            });
                        }
                        _ => match self.input.existing_policy {
                            ExistingFilePolicy::Overwrite => {
                                work_units.push(TopWorkUnit::InPlace {
                                    top_name: clean.to_owned(),
                                    is_dir: false,
                                    policy: ExistingFilePolicy::Overwrite,
                                    needs_exclusive_mkdir: false,
                                });
                            }
                            ExistingFilePolicy::Skip => {
                                work_units.push(TopWorkUnit::Skipped {
                                    files: unit_files.max(1),
                                    bytes: unit_bytes,
                                });
                            }
                            ExistingFilePolicy::NeedsPrompt => {
                                insert_prompt_snapshot_for_top(
                                    &mut self.prompted_target_snapshots,
                                    clean,
                                    clean,
                                    &dst_by_rel,
                                );
                                self.pending_top_conflicts.push(DirectTopConflict {
                                    top_name: clean.to_owned(),
                                    is_dir: false,
                                    source_path: full_src,
                                    target_path: full_dst,
                                    renamed_target: false,
                                    source_size: src_top_stamp.map(|s| s.size),
                                    target_size: dst_stamp.map(|s| s.size),
                                    source_mtime: src_top_stamp
                                        .and_then(|s| u32::try_from(s.mtime_sec).ok()),
                                    target_mtime: dst_stamp
                                        .and_then(|s| u32::try_from(s.mtime_sec).ok()),
                                    suggested_new_name: suggest_free_top_name(
                                        clean,
                                        &existing_top_names,
                                    ),
                                    changed_files: Vec::new(),
                                    changed_total: 0,
                                });
                            }
                        },
                    }
                }
                // 同名目录 vs 目录：
                (EntryKindTag::Dir, Some((EntryKindTag::Dir, _))) => {
                    match self.top_decisions.get(clean).cloned() {
                        Some(DirectTopConflictDecision::Dir(
                            DirectDirConflictChoice::MergeSkipExisting,
                        )) => {
                            work_units.push(TopWorkUnit::InPlace {
                                top_name: clean.to_owned(),
                                is_dir: true,
                                policy: ExistingFilePolicy::Skip,
                                needs_exclusive_mkdir: false,
                            });
                        }
                        Some(DirectTopConflictDecision::Dir(
                            DirectDirConflictChoice::MergeOverwrite,
                        )) => {
                            work_units.push(TopWorkUnit::InPlace {
                                top_name: clean.to_owned(),
                                is_dir: true,
                                policy: ExistingFilePolicy::Overwrite,
                                needs_exclusive_mkdir: false,
                            });
                        }
                        _ => match self.input.existing_policy {
                            ExistingFilePolicy::Overwrite => {
                                work_units.push(TopWorkUnit::InPlace {
                                    top_name: clean.to_owned(),
                                    is_dir: true,
                                    policy: ExistingFilePolicy::Overwrite,
                                    needs_exclusive_mkdir: false,
                                });
                            }
                            ExistingFilePolicy::Skip => {
                                work_units.push(TopWorkUnit::InPlace {
                                    top_name: clean.to_owned(),
                                    is_dir: true,
                                    policy: ExistingFilePolicy::Skip,
                                    needs_exclusive_mkdir: false,
                                });
                            }
                            ExistingFilePolicy::NeedsPrompt => {
                                insert_prompt_snapshot_for_top(
                                    &mut self.prompted_target_snapshots,
                                    clean,
                                    clean,
                                    &dst_by_rel,
                                );
                                self.pending_top_conflicts.push(DirectTopConflict {
                                    top_name: clean.to_owned(),
                                    is_dir: true,
                                    source_path: full_src,
                                    target_path: full_dst,
                                    renamed_target: false,
                                    source_size: None,
                                    target_size: None,
                                    source_mtime: None,
                                    target_mtime: None,
                                    suggested_new_name: suggest_free_top_name(
                                        clean,
                                        &existing_top_names,
                                    ),
                                    changed_files: Vec::new(),
                                    changed_total: 0,
                                });
                            }
                        },
                    }
                }
                _ => {}
            }
        }

        // 有待用户确认的顶层同名项：停在「需要处理」（等同名确认），一次问清！
        if !self.pending_top_conflicts.is_empty() {
            let names: Vec<&str> = self
                .pending_top_conflicts
                .iter()
                .take(4)
                .map(|c| c.top_name.as_str())
                .collect();
            let detail = names.join(", ");
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_RECONNECT_TARGET_CHANGED,
                    format!("目标端已存在同名项（{detail}），请先选择处理方式"),
                )
                .with("detail", detail),
            );
            return self.state.clone();
        }

        // K4：写任何东西之前确认没有两个条目落到同一个名字上。建目录时才拦是不够的：
        // 第一个目录建好后就算「自己建的」，重试时会把第二个条目也放进去。
        let duplicates = duplicated_rename_targets(&work_units);
        if !duplicates.is_empty() {
            let mut taken = existing_top_names.clone();
            for unit in &work_units {
                match unit {
                    TopWorkUnit::InPlace { top_name, .. } => {
                        taken.insert(top_name.clone());
                    }
                    TopWorkUnit::Renamed {
                        src_name, dst_name, ..
                    } => {
                        taken.insert(src_name.clone());
                        taken.insert(dst_name.clone());
                    }
                    TopWorkUnit::Skipped { .. } => {}
                }
            }
            for (src_name, dst_name) in &duplicates {
                let (src_kind, src_top_stamp, _) = seen_tops[src_name.as_str()];
                let is_dir = src_kind == EntryKindTag::Dir;
                insert_prompt_snapshot_for_top(
                    &mut self.prompted_target_snapshots,
                    src_name,
                    dst_name,
                    &dst_by_rel,
                );
                let dst_stamp = dst_by_rel.get(dst_name).and_then(|(_, s)| *s);
                let suggestion = suggest_free_top_name(dst_name, &taken);
                taken.insert(suggestion.clone());
                self.pending_top_conflicts.push(DirectTopConflict {
                    top_name: src_name.clone(),
                    is_dir,
                    source_path: remote_path::join(&self.input.source_root, src_name),
                    target_path: remote_path::join(&self.input.target_root, dst_name),
                    renamed_target: dst_name != src_name,
                    source_size: (!is_dir).then_some(src_top_stamp.map(|s| s.size)).flatten(),
                    target_size: (!is_dir).then_some(dst_stamp.map(|s| s.size)).flatten(),
                    source_mtime: (!is_dir)
                        .then(|| src_top_stamp.and_then(|s| u32::try_from(s.mtime_sec).ok()))
                        .flatten(),
                    target_mtime: (!is_dir)
                        .then(|| dst_stamp.and_then(|s| u32::try_from(s.mtime_sec).ok()))
                        .flatten(),
                    suggested_new_name: suggestion,
                    changed_files: Vec::new(),
                    changed_total: 0,
                });
            }
            let mut names: Vec<&str> = duplicates.iter().map(|(_, d)| d.as_str()).collect();
            names.dedup();
            let detail = names.join(", ");
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_RENAME_DUPLICATE,
                    format!("有两个条目要用同一个名字（{detail}），请给改名的那个换一个名字"),
                )
                .with("detail", detail),
            );
            return self.state.clone();
        }

        // H14：在用户选定后，「源路径 → 目标路径」只在这里计算一次，加锁、对账、重传、传输、核对全部共用这份 `planned`！
        let planned = PlannedJobRoutes::build(&self.input.target_root, &work_units, &src_by_top);
        self.authorized_target_paths = planned.authorized_target_paths.clone();

        // 确保唯一确定的所有顶层目标路径（含改名后的新目标路径）均已加锁
        if let Err(err) = self.acquire_exact_target_locks(&planned.authorized_top_targets) {
            let path = match err {
                SftpError::TargetBusy { path } => path,
                other => other.to_string(),
            };
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_EXEC_FAILED,
                    format!("另一个传输任务正在写 {path}，等它结束后再试"),
                )
                .with("host", &target_spec.label)
                .with("detail", format!("target busy: {path}")),
            );
            return self.state.clone();
        }

        if self.input.top_entries.len() == 1 {
            if let Some(TopWorkUnit::Renamed { dst_name, .. }) = work_units.first() {
                self.landed_target = Some(remote_path::join(&self.input.target_root, dst_name));
            }
        }

        self.notes.clear();
        for entry in &src_entries {
            match entry.kind {
                EntryKindTag::Symlink => {
                    self.notes.push(
                        Reason::new(
                            rk::DIRECT_NOTE_SKIPPED_SYMLINK,
                            format!("跳过符号链接：{}", entry.rel_path),
                        )
                        .with("path", &entry.rel_path),
                    );
                }
                EntryKindTag::Special => {
                    self.notes.push(
                        Reason::new(
                            rk::DIRECT_NOTE_SKIPPED_SPECIAL,
                            format!("跳过特殊文件：{}", entry.rel_path),
                        )
                        .with("path", &entry.rel_path),
                    );
                }
                _ => {}
            }
        }

        let top_skipped_files = planned.top_skipped_files;
        let top_skipped_bytes = planned.top_skipped_bytes;
        let candidate_dst_dirs = planned.candidate_dst_dirs;
        let dst_dir_to_src_rel = planned.dst_dir_to_src_rel;
        let ordered_dst_files = planned.ordered_dst_files;
        let dst_to_src_rel = planned.dst_to_src_rel;
        let dst_to_src_top = planned.dst_to_src_top;
        let dst_file_policy = planned.dst_file_policy;
        let source_stamps_by_dst = planned.source_stamps_by_dst;

        // 如果所有顶层项都被用户选了「跳过 / 跳过整个目录」：0 次 rsync 调用，直接结束为 Skipped！
        if work_units
            .iter()
            .all(|u| matches!(u, TopWorkUnit::Skipped { .. }))
        {
            self.total_files = top_skipped_files;
            self.skipped_files = top_skipped_files;
            self.total_bytes = top_skipped_bytes;
            self.skipped_bytes = top_skipped_bytes;
            self.done_files = 0;
            self.done_bytes = 0;
            let _ = self.clean_target_temp_dir(target_host).await;
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Skipped;
            return self.state.clone();
        }

        let mut existing_target_dirs: HashSet<String> = HashSet::new();
        let mut current_targets: HashMap<String, (EntryKindTag, Option<FileStamp>)> =
            HashMap::new();
        for entry in &dst_entries {
            if entry.kind == EntryKindTag::Dir {
                existing_target_dirs.insert(entry.rel_path.clone());
            }
            current_targets.insert(entry.rel_path.clone(), (entry.kind, entry.stamp));
        }

        // H15：开始写之前把所有要合并的路径双向查清类型（含空目录、普通文件、符号链接、特殊文件）：
        // 1. 源是目录（含空目录）、目标同一位置不是目录（文件 / 符号链接 / 特殊文件）；
        // 2. 源是普通文件、目标同一位置不是普通文件（目录 / 符号链接 / 特殊文件）。
        // 有任何冲突立即停在「需要处理」，统一报类型冲突并列出冲突路径，绝不删改用户的任何内容！
        let mut type_conflicts: Vec<(String, EntryKindTag, String, EntryKindTag)> = Vec::new();
        let mut seen_conflict_dst: HashSet<String> = HashSet::new();
        for dst_rel in &candidate_dst_dirs {
            if let Some(&(dst_kind, _)) = current_targets.get(dst_rel) {
                if dst_kind != EntryKindTag::Dir && seen_conflict_dst.insert(dst_rel.clone()) {
                    let src_rel = dst_dir_to_src_rel
                        .get(dst_rel)
                        .map(String::as_str)
                        .unwrap_or(dst_rel.as_str());
                    type_conflicts.push((
                        remote_path::join(&self.input.source_root, src_rel),
                        EntryKindTag::Dir,
                        remote_path::join(&self.input.target_root, dst_rel),
                        dst_kind,
                    ));
                }
            }
        }
        for dst_rel in &ordered_dst_files {
            if let Some(&(dst_kind, _)) = current_targets.get(dst_rel) {
                if dst_kind != EntryKindTag::File && seen_conflict_dst.insert(dst_rel.clone()) {
                    let src_rel = dst_to_src_rel
                        .get(dst_rel)
                        .map(String::as_str)
                        .unwrap_or(dst_rel.as_str());
                    type_conflicts.push((
                        remote_path::join(&self.input.source_root, src_rel),
                        EntryKindTag::File,
                        remote_path::join(&self.input.target_root, dst_rel),
                        dst_kind,
                    ));
                }
            }
        }
        if !type_conflicts.is_empty() {
            let reason = nested_type_conflicts_reason(&type_conflicts);
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::NeedsAttention(reason);
            return self.state.clone();
        }

        // 红线检查：目标路径祖先及要写入的所有目标子目录上严禁存在符号链接目录！
        if let Err(err) = ensure_no_symlink_dirs_on_target(
            target_host,
            &target_spec.label,
            &self.input.target_root,
            &candidate_dst_dirs,
            cancel_flag.as_ref(),
        )
        .await
        {
            return self.handle_step_error(err, source_host, target_host).await;
        }

        if !self.initial_snapshot_recorded {
            for (rel, &(kind, file_stamp)) in &current_targets {
                // 绑定过弹窗快照的条目不能用当前状态冲掉，弹窗后的改动要能看出来。
                if self
                    .bound_prompt_snapshots
                    .contains_key(top_segment_of(rel))
                {
                    continue;
                }
                self.initial_targets
                    .insert(rel.clone(), PreTargetRecord { kind, file_stamp });
            }
            for snap in std::mem::take(&mut self.bound_prompt_snapshots).into_values() {
                self.initial_targets.extend(snap);
            }
            self.initial_snapshot_recorded = true;
        }

        // 按每个文件自己的策略做完成记录四分支对账（结合 H2 三行处理表）
        let mut completed_files: Vec<(String, u64)> = Vec::new();
        let mut modified_source_retransfers: Vec<(String, FileStamp)> = Vec::new();
        let mut skipped_existing_files: Vec<(String, u64)> = Vec::new();
        let mut normal_transfer_files: HashSet<String> = HashSet::new();
        let mut attention_conflicts = Vec::new();

        // 没有完成记录、也不是「自己写的版本」的目标文件一律当成别人的：目录是我们建的、
        // rsync 报过名，都不能单独授权覆盖。
        for dst_rel in &ordered_dst_files {
            let pol = dst_file_policy
                .get(dst_rel)
                .copied()
                .unwrap_or(ExistingFilePolicy::Overwrite);
            let single = [dst_rel.clone()];
            let sub_plan = self.ledger.reconcile_for_retry(
                &single,
                &source_stamps_by_dst,
                &self.initial_targets,
                &current_targets,
                pol,
            );
            completed_files.extend(sub_plan.completed_files);
            modified_source_retransfers.extend(sub_plan.modified_source_retransfers);
            skipped_existing_files.extend(sub_plan.skipped_existing_files);
            for f in sub_plan.normal_transfer_files {
                normal_transfer_files.insert(f);
            }
            attention_conflicts.extend(sub_plan.attention_conflicts);
        }

        if !attention_conflicts.is_empty() {
            // H4.2：无论是顶层单文件还是目录里的文件有变化/新冒出，都生成同名冲突面板让用户重新选，
            // 目录冲突列出变化文件（最多 4 条 + 总数）并拍下当前目标快照供覆盖前核对。
            let mut anomalies_by_src_top: HashMap<String, Vec<String>> = HashMap::new();
            for c in &attention_conflicts {
                let src_top = dst_to_src_top.get(&c.rel_path).cloned().unwrap_or_else(|| {
                    c.rel_path
                        .split('/')
                        .next()
                        .unwrap_or(&c.rel_path)
                        .to_owned()
                });
                let list = anomalies_by_src_top.entry(src_top).or_default();
                if !list.contains(&c.rel_path) {
                    list.push(c.rel_path.clone());
                }
            }

            self.pending_top_conflicts.clear();
            for top in &self.input.top_entries {
                let clean = top.trim_matches('/');
                let Some(changed_list) = anomalies_by_src_top.get(clean) else {
                    continue;
                };
                let (src_kind, src_top_stamp, _) = seen_tops[clean];
                let is_dir = src_kind == EntryKindTag::Dir;
                let dst_top_name = match self.top_decisions.get(clean) {
                    Some(DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(n)))
                    | Some(DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(n))) => {
                        n.trim().to_owned()
                    }
                    _ => clean.to_owned(),
                };
                insert_prompt_snapshot_for_top(
                    &mut self.prompted_target_snapshots,
                    clean,
                    &dst_top_name,
                    &current_targets,
                );
                let full_src = remote_path::join(&self.input.source_root, clean);
                let full_dst = remote_path::join(&self.input.target_root, &dst_top_name);
                let dst_stamp = current_targets.get(&dst_top_name).and_then(|(_, s)| *s);
                let (changed_files, changed_total) = if is_dir {
                    (
                        changed_list.iter().take(4).cloned().collect(),
                        changed_list.len(),
                    )
                } else {
                    (Vec::new(), 0)
                };
                self.pending_top_conflicts.push(DirectTopConflict {
                    top_name: clean.to_owned(),
                    is_dir,
                    source_path: full_src,
                    target_path: full_dst,
                    renamed_target: dst_top_name != clean,
                    source_size: (!is_dir).then_some(src_top_stamp.map(|s| s.size)).flatten(),
                    target_size: (!is_dir).then_some(dst_stamp.map(|s| s.size)).flatten(),
                    source_mtime: (!is_dir)
                        .then(|| src_top_stamp.and_then(|s| u32::try_from(s.mtime_sec).ok()))
                        .flatten(),
                    target_mtime: (!is_dir)
                        .then(|| dst_stamp.and_then(|s| u32::try_from(s.mtime_sec).ok()))
                        .flatten(),
                    suggested_new_name: suggest_free_top_name(&dst_top_name, &existing_top_names),
                    changed_files,
                    changed_total,
                });
            }

            let summary: Vec<String> = attention_conflicts
                .iter()
                .take(4)
                .map(|c| c.rel_path.clone())
                .collect();
            let detail = summary.join(", ");
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_RECONNECT_TARGET_CHANGED,
                    format!(
                        "重连或重试前发现目标端文件已发生变化（{detail}），需要重新确认处理方式"
                    ),
                )
                .with("detail", detail),
            );
            return self.state.clone();
        }

        let active_files_bytes: u64 = ordered_dst_files
            .iter()
            .filter_map(|f| source_stamps_by_dst.get(f).map(|s| s.size))
            .sum();
        self.total_files = top_skipped_files + ordered_dst_files.len() as u64;
        self.total_bytes = top_skipped_bytes + active_files_bytes;
        self.done_files = completed_files.len() as u64;
        self.done_bytes = completed_files.iter().map(|(_, sz)| *sz).sum();
        self.skipped_files = top_skipped_files + skipped_existing_files.len() as u64;
        self.skipped_bytes = top_skipped_bytes
            + skipped_existing_files
                .iter()
                .map(|(_, sz)| *sz)
                .sum::<u64>();

        for (modified_rel, _) in &modified_source_retransfers {
            self.notes.push(
                Reason::new(
                    rk::DIRECT_NOTE_SOURCE_UPDATED,
                    format!("源文件在传输/重试期间有更新，已按新内容传输：{modified_rel}"),
                )
                .with("path", modified_rel),
            );
        }

        // 4. 清理超期残留并预建本次隐藏临时目录
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(journal) = &self.journal {
            let _ = journal
                .cleanup_stale_for_dir(
                    target_host,
                    &self.input.target_root,
                    now_secs,
                    cancel_flag.as_ref(),
                )
                .await;
            let _ = journal.record_started(JournalRecord {
                task_tag: self.task_tag.clone(),
                target_server_key: self.target_server_key.clone(),
                parent_dir: self.input.target_root.clone(),
                temp_dir: self.temp_dir.clone(),
                created_unix_secs: now_secs,
            });
        }

        if let Err(err) = self
            .prepare_target_temp_dir(target_host, &target_spec.label, cancel_flag.as_ref())
            .await
        {
            return self.handle_step_error(err, source_host, target_host).await;
        }

        // 5. P3 第 4 条 + H10 + H11：先批量对所有新顶层目录 / 改名顶层目录执行独占原子 `mkdir`（开保留权限时先建为 0700，
        // 避免写文件期间暴露给其它用户或因源目录 0500 不可写而写不进去；传完文件后再批量改成源目录去特殊位后的权限）！
        let preserve_perms = self.input.preserve.preserve_permissions;
        let mut mkdir_requests: Vec<ExclusiveMkdirRequest> = Vec::new();
        let mut post_chmod_top_dirs: Vec<(String, u32)> = Vec::new();
        for unit in &work_units {
            let exclusive_dir = match unit {
                TopWorkUnit::InPlace {
                    top_name,
                    is_dir: true,
                    needs_exclusive_mkdir: true,
                    ..
                } => Some((
                    top_name.clone(),
                    remote_path::normalize(&remote_path::join(&self.input.target_root, top_name)),
                )),
                TopWorkUnit::Renamed {
                    src_name,
                    dst_name,
                    is_dir: true,
                } => Some((
                    src_name.clone(),
                    remote_path::normalize(&remote_path::join(&self.input.target_root, dst_name)),
                )),
                _ => None,
            };
            if let Some((src_top, dir_abs)) = exclusive_dir {
                let already_owned = self.created_top_dirs.contains(&dir_abs);
                if preserve_perms {
                    if let Some(&(_, _, Some(src_mode))) = seen_tops.get(src_top.as_str()) {
                        post_chmod_top_dirs.push((dir_abs.clone(), src_mode & 0o0777));
                    }
                }
                mkdir_requests.push(ExclusiveMkdirRequest {
                    src_top,
                    dir_path: dir_abs,
                    already_owned_by_task: already_owned,
                    initial_mode: preserve_perms.then_some(0o700),
                });
            }
        }
        if !mkdir_requests.is_empty() {
            let (created_now, mkdir_err_opt) = exclusive_mkdir_top_dirs_batch(
                target_host,
                &target_spec.label,
                &mkdir_requests,
                cancel_flag.as_ref(),
            )
            .await;
            for dir_abs in created_now {
                self.created_top_dirs.insert(dir_abs.clone());
                let rel_created = remote_path::file_name(&dir_abs);
                existing_target_dirs.insert(rel_created);
            }
            if let Some((failed_src_top, err)) = mkdir_err_opt {
                if matches!(
                    &err,
                    SessionStepError::Failed(r) if r.key() == rk::DIRECT_EXCLUSIVE_TARGET_TAKEN
                ) && !failed_src_top.is_empty()
                {
                    self.populate_conflict_after_taken(
                        target_host,
                        &target_spec.label,
                        &failed_src_top,
                        &[],
                        &seen_tops,
                        &target_scan_tops,
                    )
                    .await;
                }
                return self.handle_step_error(err, source_host, target_host).await;
            }
        }

        // 其余还没有的子目录（含空目录）在传文件之前建好，已有目录一律不动。
        let src_dir_modes: HashMap<&str, u32> = src_entries
            .iter()
            .filter(|e| e.kind == EntryKindTag::Dir)
            .filter_map(|e| Some((e.rel_path.as_str(), e.mode?)))
            .collect();
        let mut new_dirs: Vec<&String> = candidate_dst_dirs
            .iter()
            .filter(|d| !existing_target_dirs.contains(*d))
            .collect();
        new_dirs.sort_by_cached_key(|d| (d.matches('/').count(), (*d).clone()));
        let sub_dirs: Vec<SubDirRequest> = new_dirs
            .into_iter()
            .map(|d| SubDirRequest {
                dir_path: remote_path::join(&self.input.target_root, d),
                mode: dst_dir_to_src_rel
                    .get(d)
                    .and_then(|src| src_dir_modes.get(src.as_str()).copied())
                    .unwrap_or(0o755),
            })
            .collect();
        let mut created_sub_dirs = Vec::new();
        let made = create_sub_dirs(
            target_host,
            &target_spec.label,
            &sub_dirs,
            preserve_perms,
            &mut created_sub_dirs,
            cancel_flag.as_ref(),
        )
        .await;
        for (dir, final_mode) in created_sub_dirs {
            if let Some(mode) = final_mode {
                self.sub_dir_modes.insert(dir, mode);
            }
        }
        if let Err(err) = made {
            return self.handle_step_error(err, source_host, target_host).await;
        }

        self.state = DirectJobState::Transferring;
        self.remote_started = true;
        self.ever_remote_started = true;
        let payable_total = self.total_bytes.saturating_sub(self.skipped_bytes);
        let init_pct = if self.done_bytes == 0 || payable_total == 0 {
            0u8
        } else {
            ((self.done_bytes.min(payable_total) as u128 * 100) / (payable_total as u128)).min(100)
                as u8
        };
        self.max_reported_percent.store(init_pct, Ordering::SeqCst);
        self.percent = (self.done_bytes > 0 && payable_total > 0).then_some(init_pct);
        if let Some(cb) = on_state_change {
            cb(self.snapshot());
        }
        let mut cumulative = PassBase {
            bytes: self.done_bytes,
            files: self.done_files,
        };

        let mut final_scan_tops = target_scan_tops.clone();
        for unit in &work_units {
            if let TopWorkUnit::Renamed { dst_name, .. } = unit {
                if seen_target_scan.insert(dst_name.clone()) {
                    final_scan_tops.push(dst_name.clone());
                }
            }
        }

        // 6. 分趟传：先收进暂存目录，再放到最终位置。
        let updated: HashMap<&str, FileStamp> = modified_source_retransfers
            .iter()
            .map(|(rel, st)| (rel.as_str(), *st))
            .collect();
        let target_modes: HashMap<&str, u32> = dst_entries
            .iter()
            .filter(|e| e.kind == EntryKindTag::File)
            .filter_map(|e| Some((e.rel_path.as_str(), e.mode?)))
            .collect();
        let mut replacing: Vec<StageItem> = Vec::new();
        let mut adding: Vec<StageItem> = Vec::new();
        for dst_rel in &ordered_dst_files {
            let expected = match updated.get(dst_rel.as_str()) {
                Some(&own) => Some(own),
                None if !normal_transfer_files.contains(dst_rel) => continue,
                None => self
                    .verify_unchanged_before_overwrite
                    .get(dst_rel)
                    .copied()
                    .or_else(|| current_targets.get(dst_rel).and_then(|&(_, st)| st)),
            };
            let Some(&source) = source_stamps_by_dst.get(dst_rel) else {
                continue;
            };
            let item = StageItem {
                src_rel: dst_to_src_rel.get(dst_rel).unwrap_or(dst_rel).clone(),
                dst_rel: dst_rel.clone(),
                source,
                rule: expected.map_or(LandRule::New, |expected| LandRule::Replace {
                    expected,
                    // 没开「保留权限」时，被覆盖的文件保持原来的权限。
                    mode: (!preserve_perms)
                        .then(|| target_modes.get(dst_rel.as_str()).copied())
                        .flatten(),
                }),
                skip_if_taken: dst_file_policy.get(dst_rel) == Some(&ExistingFilePolicy::Skip),
            };
            if expected.is_some() {
                replacing.push(item);
            } else {
                adding.push(item);
            }
        }
        // 新文件先传，覆盖的放后面：中途取消时改动过的已有文件最少。
        adding.append(&mut replacing);

        let mut late_skipped: HashSet<String> = HashSet::new();
        for batch in split_stage_items(adding, self.stage_limits) {
            let sizes: Vec<(String, u64)> = batch
                .iter()
                .map(|i| (i.dst_rel.clone(), i.source.size))
                .collect();
            let summary = match self
                .transfer_batch(
                    source_host,
                    source_spec,
                    target_host,
                    target_spec,
                    &route,
                    batch,
                    cumulative,
                    on_progress,
                )
                .await
            {
                Ok(summary) => summary,
                Err(err) => return self.handle_step_error(err, source_host, target_host).await,
            };
            for item in summary.skipped {
                self.skipped_files += 1;
                self.skipped_bytes = self.skipped_bytes.saturating_add(item.source.size);
                late_skipped.insert(item.dst_rel);
            }
            if let Some(first) = summary.blocked.first() {
                let full = remote_path::join(&self.input.target_root, &first.dst_rel);
                let err = if first.rule == LandRule::New {
                    SessionStepError::Failed(
                        Reason::new(
                            rk::DIRECT_EXCLUSIVE_TARGET_TAKEN,
                            format!(
                                "目标 {full} 在开始传输前已被其他操作创建，已停止传输，请重新选择同名处理方式"
                            ),
                        )
                        .with("target", &full),
                    )
                } else {
                    overwrite_target_changed(&first.dst_rel)
                };
                let mut changed_by_top: Vec<(String, Vec<String>)> = Vec::new();
                for item in &summary.blocked {
                    let Some(top) = dst_to_src_top.get(&item.dst_rel) else {
                        continue;
                    };
                    match changed_by_top.iter_mut().find(|(t, _)| t == top) {
                        Some((_, list)) => list.push(item.dst_rel.clone()),
                        None => changed_by_top.push((top.clone(), vec![item.dst_rel.clone()])),
                    }
                }
                for (top, changed) in &changed_by_top {
                    self.populate_conflict_after_taken(
                        target_host,
                        &target_spec.label,
                        top,
                        changed,
                        &seen_tops,
                        &final_scan_tops,
                    )
                    .await;
                }
                return self.handle_step_error(err, source_host, target_host).await;
            }
            for (dst_rel, size) in sizes {
                if !late_skipped.contains(&dst_rel) {
                    cumulative.add(1, size);
                }
            }
        }

        // H10：目录内文件传输完毕后，把本任务建的目录改成最终权限（去掉特殊位）；子目录先改，
        // 免得上级目录先变成进不去的。
        let mut sub_modes: Vec<(String, u32)> = self
            .sub_dir_modes
            .iter()
            .map(|(dir, mode)| (dir.clone(), *mode))
            .collect();
        sub_modes.sort_by_cached_key(|(dir, _)| std::cmp::Reverse(dir.matches('/').count()));
        sub_modes.append(&mut post_chmod_top_dirs);
        if !sub_modes.is_empty() {
            if let Err(err) = chmod_top_dirs_batch(
                target_host,
                &target_spec.label,
                &sub_modes,
                cancel_flag.as_ref(),
            )
            .await
            {
                return self.handle_step_error(err, source_host, target_host).await;
            }
        }

        // 7. 收尾核对（P3 第 8、9 条 & H3 & H16：进入核对时先同步一次快照给界面，再流式核对文件数和总字节数）
        self.state = DirectJobState::Verifying;
        // 核对中先显示已传的数量，核对完换成核对通过的数量。
        self.done_files = cumulative.files;
        self.done_bytes = self.total_bytes.saturating_sub(self.skipped_bytes);
        self.speed_bps = None;
        self.eta_secs = None;
        if let Some(cb) = on_state_change {
            cb(self.snapshot());
        }

        let verify_result = self
            .verify_and_update_ledger(
                source_host,
                &source_spec.label,
                target_host,
                &target_spec.label,
                &final_scan_tops,
                &ordered_dst_files,
                &dst_to_src_rel,
                &skipped_existing_files,
                &late_skipped,
                &source_stamps_by_dst,
                cancel_flag.as_ref(),
                on_scan_progress,
            )
            .await;

        match verify_result {
            Ok(()) => {
                self.sub_dir_modes.clear();
                let _ = self.clean_target_temp_dir(target_host).await;
                self.release_locks_after_confirmed_stop();
                self.percent = Some(100);
                self.verified_summary = Some(verified_count_and_size_summary(
                    self.done_files,
                    self.done_bytes,
                ));
                self.state = DirectJobState::Done;
                self.state.clone()
            }
            Err(err) => self.handle_step_error(err, source_host, target_host).await,
        }
    }

    async fn prepare_target_temp_dir(
        &mut self,
        target_host: &dyn DirectHost,
        target_label: &str,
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
                "# zt-op: prepare-temp-dir\n",
                "LC_ALL=C\n",
                "export LC_ALL\n",
                "root={quoted_root}\n",
                "tmp={quoted_tmp}\n",
                "mkdir -p -- \"$root\" || exit 2\n",
                "if [ -L \"$tmp\" ]; then exit 3; fi\n",
                "mkdir -p -- \"$tmp\" || exit 4\n",
                "chmod 700 -- \"$tmp\" || exit 5\n",
                "printf 'READY=1\\n'\n",
            ),
            quoted_root = shell_quote(&self.input.target_root),
            quoted_tmp = shell_quote(&self.temp_dir),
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
                            format!("在 {target_label} 上创建临时目录失败"),
                        )
                        .with("host", target_label)
                        .with("detail", "prepare temp dir failed"),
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
                "创建目标端临时目录",
                "creating the temporary directory on the target",
            ));
        }
        if cap.exit_code == Some(3) {
            return Err(SessionStepError::Failed(
                Reason::new(
                    rk::DIRECT_TARGET_SYMLINK_DIR,
                    format!(
                        "目标路径上存在符号链接目录（{}），已拒绝传输",
                        self.temp_dir
                    ),
                )
                .with("path", &self.temp_dir),
            ));
        }
        if cap.exit_code != Some(0) {
            return Err(SessionStepError::Failed(
                Reason::new(
                    rk::DIRECT_EXEC_FAILED,
                    format!(
                        "在 {target_label} 上创建临时目录失败：{}",
                        cap.stderr.trim()
                    ),
                )
                .with("host", target_label)
                .with("detail", cap.stderr.trim().to_owned()),
            ));
        }
        self.temp_dir_prepared = true;
        Ok(())
    }

    async fn populate_conflict_after_taken(
        &mut self,
        target_host: &dyn DirectHost,
        target_label: &str,
        src_top: &str,
        changed: &[String],
        seen_tops: &HashMap<String, (EntryKindTag, Option<FileStamp>, Option<u32>)>,
        scan_tops: &[String],
    ) {
        // 覆盖之类的决定作废、重新问；改名的决定要留着，否则重试会落回原名。
        let renamed = self
            .top_decisions
            .get(src_top)
            .and_then(renamed_to)
            .map(str::to_owned);
        if renamed.is_none() {
            self.top_decisions.remove(src_top);
        }
        let dst_name = renamed.as_deref().unwrap_or(src_top);
        if target_host.is_closed() {
            return;
        }
        let Some(&(src_kind, src_top_stamp, _)) = seen_tops.get(src_top) else {
            return;
        };
        let never_cancel = AtomicBool::new(false);
        let Ok(latest_entries) = scan_remote_entries_streaming(
            target_host,
            target_label,
            &self.input.target_root,
            scan_tops,
            DirectScanStage::PreparingTarget,
            self.scan_idle_timeout,
            &never_cancel,
            None,
        )
        .await
        else {
            return;
        };
        let mut latest_by_rel: HashMap<String, (EntryKindTag, Option<FileStamp>)> = HashMap::new();
        for e in &latest_entries {
            latest_by_rel.insert(e.rel_path.clone(), (e.kind, e.stamp));
        }
        let Some(&(dst_kind, dst_stamp)) = latest_by_rel.get(dst_name) else {
            return;
        };
        if dst_kind != src_kind && dst_name == src_top {
            return;
        }
        let existing_top_names: HashSet<String> = latest_by_rel
            .keys()
            .filter_map(|r| r.split('/').next().map(str::to_owned))
            .collect();
        insert_prompt_snapshot_for_top(
            &mut self.prompted_target_snapshots,
            src_top,
            dst_name,
            &latest_by_rel,
        );
        let is_dir = src_kind == EntryKindTag::Dir;
        let full_src = remote_path::join(&self.input.source_root, src_top);
        let full_dst = remote_path::join(&self.input.target_root, dst_name);
        self.pending_top_conflicts.retain(|c| c.top_name != src_top);
        self.pending_top_conflicts.push(DirectTopConflict {
            top_name: src_top.to_owned(),
            is_dir,
            source_path: full_src,
            target_path: full_dst,
            renamed_target: dst_name != src_top,
            source_size: (!is_dir).then_some(src_top_stamp.map(|s| s.size)).flatten(),
            target_size: (!is_dir).then_some(dst_stamp.map(|s| s.size)).flatten(),
            source_mtime: (!is_dir)
                .then(|| src_top_stamp.and_then(|s| u32::try_from(s.mtime_sec).ok()))
                .flatten(),
            target_mtime: (!is_dir)
                .then(|| dst_stamp.and_then(|s| u32::try_from(s.mtime_sec).ok()))
                .flatten(),
            suggested_new_name: suggest_free_top_name(dst_name, &existing_top_names),
            changed_files: if is_dir {
                changed.iter().take(4).cloned().collect()
            } else {
                Vec::new()
            },
            changed_total: if is_dir { changed.len() } else { 0 },
        });
    }

    /// 传一趟：清空暂存目录 → rsync 收进去 → 记下每个文件的身份 → 落位。
    #[allow(clippy::too_many_arguments)]
    async fn transfer_batch(
        &mut self,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        route: &DirectRoute,
        items: Vec<StageItem>,
        base: PassBase,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> Result<LandSummary, SessionStepError> {
        // H14：写之前逐个确认最终位置都在用户同意的范围内。
        for item in &items {
            let full =
                remote_path::normalize(&remote_path::join(&self.input.target_root, &item.dst_rel));
            if !self.authorized_target_paths.contains(&full) {
                return Err(SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_UNAUTHORIZED_TARGET,
                        format!("拒绝写入：目标路径 {full} 不在用户已确认的范围内"),
                    )
                    .with("path", full),
                ));
            }
        }
        let cancel = Arc::clone(&self.channel_cancel);
        let stage_dir = remote_path::join(&self.temp_dir, "__stage__");
        let receipts_path = remote_path::join(&self.temp_dir, "__landed__");
        reset_stage_dir(
            target_host,
            &target_spec.label,
            &stage_dir,
            &receipts_path,
            cancel.as_ref(),
        )
        .await?;

        let files: Vec<String> = items.iter().map(|i| i.src_rel.clone()).collect();
        let list = files_from_entries(&files);
        let overwriting = items.iter().any(|i| i.rule != LandRule::New);
        self.pending_stage = Some(PendingStage {
            stage_dir: stage_dir.clone(),
            receipts_path,
            items: items.into_iter().enumerate().collect(),
            idents: None,
        });
        self.run_single_rsync_pass(
            source_host,
            source_spec,
            target_host,
            target_spec,
            route,
            &stage_dir,
            &list,
            overwriting,
            base,
            on_progress,
        )
        .await?;

        let idents = scan_stage_idents(
            target_host,
            &target_spec.label,
            &stage_dir,
            self.scan_idle_timeout,
            cancel.as_ref(),
        )
        .await?;
        if let Some(pending) = self.pending_stage.as_mut() {
            pending.idents = Some(idents);
        }
        self.land_pending(target_host, &target_spec.label, cancel.as_ref())
            .await
    }

    /// 把 `pending_stage` 里已经有身份的暂存文件放到最终位置，放好一个记一个。
    /// 出错时没有结论的仍留在 `pending_stage` 里，由 [`Self::settle_pending_stage`] 接着处理。
    ///
    /// 用户点取消时界面会直接丢掉正在跑的这个 future，所以等脚本返回的时候 `pending_stage`
    /// 必须原样留着：丢掉以后 `settle_pending_stage` 才能按回执把放好的都认出来。
    async fn land_pending(
        &mut self,
        target_host: &dyn DirectHost,
        target_label: &str,
        cancel: &AtomicBool,
    ) -> Result<LandSummary, SessionStepError> {
        let Some(pending) = self.pending_stage.as_mut() else {
            return Ok(LandSummary::default());
        };
        let idents = pending.idents.get_or_insert_default();
        // 不在暂存目录里的就是没传到，留给收尾核对报出来。
        pending.items.retain(|_, i| idents.contains_key(&i.src_rel));
        let requests: Vec<LandRequest> = pending
            .items
            .iter()
            .filter_map(|(&key, i)| {
                Some(LandRequest {
                    key,
                    staged_path: remote_path::join(&pending.stage_dir, &i.src_rel),
                    final_path: remote_path::join(&self.input.target_root, &i.dst_rel),
                    rule: i.rule,
                    ident: *idents.get(&i.src_rel)?,
                })
            })
            .collect();
        let receipts_path = pending.receipts_path.clone();
        let mut outcomes: Vec<(usize, LandOutcome)> = Vec::with_capacity(requests.len());
        let landed = land_staged_files(
            target_host,
            target_label,
            &self.task_tag,
            &receipts_path,
            &requests,
            &mut outcomes,
            cancel,
        )
        .await;

        let Some(mut pending) = self.pending_stage.take() else {
            return Ok(LandSummary::default());
        };
        let mut summary = LandSummary::default();
        let mut failed: Option<SessionStepError> = None;
        for (key, outcome) in outcomes {
            let Some(item) = pending.items.remove(&key) else {
                continue;
            };
            match outcome {
                LandOutcome::Landed(stamp) => self.record_landed(item, stamp),
                LandOutcome::Blocked if item.skip_if_taken && item.rule == LandRule::New => {
                    summary.skipped.push(item);
                }
                LandOutcome::Blocked => summary.blocked.push(item),
                LandOutcome::Failed(detail) => {
                    let full = remote_path::join(&self.input.target_root, &item.dst_rel);
                    failed.get_or_insert_with(|| {
                        SessionStepError::Failed(
                            Reason::new(
                                rk::DIRECT_EXEC_FAILED,
                                format!("在 {target_label} 上落盘文件 {full} 失败：{detail}"),
                            )
                            .with("host", target_label)
                            .with("detail", format!("{full}: {detail}")),
                        )
                    });
                }
            }
        }
        if let Err(err) = landed {
            self.pending_stage = Some(pending);
            return Err(err);
        }
        match failed {
            Some(err) => Err(err),
            None => Ok(summary),
        }
    }

    /// 记下刚放好的一个文件。`stamp` 是放好当时的快照，之后目标只要变过就对不上。
    fn record_landed(&mut self, item: StageItem, stamp: FileStamp) {
        self.verify_unchanged_before_overwrite.remove(&item.dst_rel);
        if stamp.size == item.source.size {
            self.ledger
                .record_completed(item.dst_rel, item.source, stamp);
        } else {
            // 传的时候源在变：放上去的是我们的，但内容不能算完成。
            self.ledger.record_own_version(item.dst_rel, stamp);
        }
    }

    /// 确认两端进程都停了以后，处理上一趟没有结论的文件：放好了但没收到结果的，按目标上的回执记上
    /// 放好当时的版本；完整收下还没放的放到最终位置。没有回执、暂存文件又不在了的不认，
    /// 碰到别人的文件也不动，都留给之后的对账去问。用户取消后最多再放一批。
    async fn settle_pending_stage(&mut self, target_host: &dyn DirectHost) {
        if target_host.is_closed() {
            return;
        }
        // 和落位一样，每次等远端返回时 `pending_stage` 都留在原处：中途被丢掉下次还能接着来。
        let Some((stage_dir, receipts_path, landing_started)) =
            self.pending_stage.as_ref().map(|p| {
                (
                    p.stage_dir.clone(),
                    p.receipts_path.clone(),
                    p.idents.is_some(),
                )
            })
        else {
            return;
        };
        let never_cancel = AtomicBool::new(false);
        let label = if self.attempt_target_label.is_empty() {
            "target".to_owned()
        } else {
            self.attempt_target_label.clone()
        };
        if landing_started {
            let receipts = read_land_receipts(
                target_host,
                &label,
                &receipts_path,
                self.scan_idle_timeout,
                &never_cancel,
            )
            .await;
            match receipts {
                Ok(receipts) => self.apply_land_receipts(receipts),
                Err(_) if target_host.is_closed() => return,
                // 连着却读不出来：当作没有回执，已经放好的会去问用户。
                Err(_) => {}
            }
        } else {
            let scanned = scan_stage_idents(
                target_host,
                &label,
                &stage_dir,
                self.scan_idle_timeout,
                &never_cancel,
            )
            .await;
            match (scanned, self.pending_stage.as_mut()) {
                (Ok(idents), Some(pending)) => {
                    // rsync 没有正常结束：大小和开始前的源对不上的，内容不能要。
                    pending.items.retain(|_, i| {
                        idents
                            .get(&i.src_rel)
                            .is_some_and(|id| id.size == i.source.size)
                    });
                    pending.idents = Some(idents);
                }
                _ => {
                    // 又断线了就留到下次重连；连着却读不出来就当没传过。
                    if !target_host.is_closed() {
                        self.pending_stage = None;
                    }
                    return;
                }
            }
        }
        // 用户点了取消：已经收下的只剩一批以内就放完（大文件不用重传），再多就不放了，
        // 不能让人取消以后还看着文件一直往目标上冒。
        let left = self.pending_stage.as_ref().map_or(0, |p| p.items.len());
        if self.cancel_requested && left > LAND_BATCH {
            self.pending_stage = None;
            return;
        }
        // 断线期间目标目录可能被换成了符号链接，放之前要重新查。
        let mut dirs: Vec<String> = self
            .pending_stage
            .iter()
            .flat_map(|p| p.items.values())
            .map(|i| remote_path::parent(&i.dst_rel))
            .filter(|d| d != ".")
            .collect();
        dirs.sort();
        dirs.dedup();
        let dirs_ok = ensure_no_symlink_dirs_on_target(
            target_host,
            &label,
            &self.input.target_root,
            &dirs,
            &never_cancel,
        )
        .await
        .is_ok();
        if dirs_ok {
            let _ = self.land_pending(target_host, &label, &never_cancel).await;
        }
        if !target_host.is_closed() {
            self.pending_stage = None;
        }
    }

    /// 有回执、而且放好当时确实是暂存的那一份：按回执里的版本记上。
    fn apply_land_receipts(&mut self, receipts: HashMap<usize, (StagedIdent, FileStamp)>) {
        let Some(mut pending) = self.pending_stage.take() else {
            return;
        };
        let idents = pending.idents.get_or_insert_default();
        for (key, (landed, stamp)) in receipts {
            let ours = pending.items.get(&key).is_some_and(|i| {
                idents
                    .get(&i.src_rel)
                    .is_some_and(|staged| is_same_file(staged, &landed))
            });
            if !ours {
                continue;
            }
            if let Some(item) = pending.items.remove(&key) {
                self.record_landed(item, stamp);
            }
        }
        self.pending_stage = Some(pending);
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_single_rsync_pass(
        &mut self,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        route: &DirectRoute,
        stage_dir: &str,
        list_entries: &[String],
        overwriting: bool,
        base: PassBase,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> Result<(), SessionStepError> {
        if list_entries.is_empty() {
            return Ok(());
        }
        // H14 第 3 条保险：启动 rsync 之前逐项检查本趟会写到的目标路径，越出授权范围立即拒绝！
        ensure_pass_targets_authorized(
            &self.temp_dir,
            &self.authorized_target_paths,
            stage_dir,
            list_entries,
        )
        .map_err(SessionStepError::Failed)?;

        let (runner, runner_label) = match route.direction {
            DirectDirection::Push => (source_host, source_spec.label.as_str()),
            DirectDirection::Pull => (target_host, target_spec.label.as_str()),
        };

        let raw_list = encode_files_from_zero(list_entries).map_err(SessionStepError::Failed)?;
        let write_list_block = build_files_from_write_script(&raw_list);

        let cancel_flag = Arc::clone(&self.channel_cancel);
        let runner_home = query_runner_home(runner, runner_label, cancel_flag.as_ref()).await?;
        let pass_nonce = uuid::Uuid::new_v4().simple().to_string();
        let cfg_path = remote_path::join(
            &runner_home,
            &format!(".zeeterm-direct-ssh-{}-{pass_nonce}", self.task_tag),
        );
        let list_path = remote_path::join(
            &runner_home,
            &format!(".zeeterm-direct-list-{}-{pass_nonce}", self.task_tag),
        );

        let rsync_cmd = build_rsync_command(&RsyncCommandParams {
            task_tag: self.task_tag.clone(),
            route: route.clone(),
            source_root: self.input.source_root.clone(),
            target_root: stage_dir.to_owned(),
            target_temp_dir: self.temp_dir.clone(),
            runner_ssh_config_path: cfg_path.clone(),
            runner_files_from_path: list_path.clone(),
            preserve: self.input.preserve,
            delta_basis_root: overwriting.then(|| self.input.target_root.clone()),
            io_timeout_secs: self.input.io_timeout_secs.max(1),
        })
        .map_err(SessionStepError::Failed)?;

        let cfg_body = build_temp_ssh_config();
        let run_script = format!(
            concat!(
                "# zt-op: run-rsync\n",
                "LC_ALL=C\n",
                "ZT_TASK={quoted_tag}\n",
                "export LC_ALL ZT_TASK\n",
                "cfg={quoted_cfg}\n",
                "lst={quoted_lst}\n",
                "cleanup_runner() {{ rm -f -- \"$cfg\" \"$lst\" 2>/dev/null || true; }}\n",
                "trap cleanup_runner EXIT INT TERM HUP\n",
                "rm -f -- \"$cfg\" \"$lst\" 2>/dev/null || true\n",
                "(umask 077; set -C; printf '%s' {quoted_cfg_body} > \"$cfg\") || exit 91\n",
                "chmod 600 -- \"$cfg\" || exit 92\n",
                "{write_list_block}",
                "chmod 600 -- \"$lst\" || exit 94\n",
                "{rsync_cmd} &\n",
                "zt_pid=$!\n",
                "printf '__ZT_PID=%s\\n' \"$zt_pid\"\n",
                "wait \"$zt_pid\"\n",
                "rc=$?\n",
                "cleanup_runner\n",
                "exit \"$rc\"\n",
            ),
            quoted_tag = shell_quote(&self.task_tag),
            quoted_cfg = shell_quote(&cfg_path),
            quoted_lst = shell_quote(&list_path),
            quoted_cfg_body = shell_quote(cfg_body),
            write_list_block = write_list_block,
            rsync_cmd = rsync_cmd,
        );

        let parser = Mutex::new(ProgressStreamParser::new());
        let seen_pid: Mutex<Option<u32>> = Mutex::new(None);
        let latest_frame: Mutex<Option<ProgressFrame>> = Mutex::new(None);
        let payable_total = self.total_bytes.saturating_sub(self.skipped_bytes);
        let max_pct_ref = &self.max_reported_percent;
        let active_files = self.total_files.saturating_sub(self.skipped_files);
        let normalize_job_frame = |mut frame: ProgressFrame| -> ProgressFrame {
            frame.transferred_bytes = base.bytes.saturating_add(frame.transferred_bytes);
            // rsync 的 xfr# 每趟从头数，加上之前各趟和早已完成的数量才是整个任务的进度。
            frame.xfr_done = frame
                .xfr_done
                .map(|n| base.files.saturating_add(n).min(active_files));
            if frame.total_known {
                let raw_pct = if payable_total == 0 {
                    100u8
                } else {
                    let capped = frame.transferred_bytes.min(payable_total);
                    ((capped as u128 * 100) / (payable_total as u128)).min(100) as u8
                };
                let prev = max_pct_ref.load(Ordering::SeqCst);
                let mono = raw_pct.max(prev);
                max_pct_ref.store(mono, Ordering::SeqCst);
                frame.percent = Some(mono);
            } else {
                frame.percent = None;
            }
            // rsync 只知道这一趟还剩多少，剩余时间要按整个任务算。
            if let Some(speed) = frame.speed_bps.filter(|s| *s > 0) {
                let left = payable_total.saturating_sub(frame.transferred_bytes);
                frame.eta_secs = Some(left.div_ceil(speed));
            }
            frame
        };

        // H13.4 & H16：不设 24 小时总时限（`idle_timeout = None`，卡死由 rsync 自身的 `--timeout` 负责），
        // 百分比按整个任务算且单调不倒退，总量未算完（`ir-chk`）时不显示百分比。
        let stream_res = runner
            .exec_script_streaming(
                &run_script,
                None,
                DIRECT_STREAM_TAIL_BYTES,
                cancel_flag.as_ref(),
                &|kind, bytes| {
                    if kind == ExecStreamKind::Stdout {
                        let events = parser
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push_bytes(bytes);
                        for ev in events {
                            match ev {
                                ProgressStreamEvent::RunnerPid(pid) => {
                                    *seen_pid.lock().unwrap_or_else(|p| p.into_inner()) = Some(pid);
                                }
                                ProgressStreamEvent::Progress(raw_frame) => {
                                    let frame = normalize_job_frame(raw_frame);
                                    *latest_frame.lock().unwrap_or_else(|p| p.into_inner()) =
                                        Some(frame.clone());
                                    on_progress(frame);
                                }
                            }
                        }
                    }
                },
            )
            .await;

        if let Some(ev) = parser.lock().unwrap_or_else(|p| p.into_inner()).finish() {
            match ev {
                ProgressStreamEvent::RunnerPid(pid) => {
                    *seen_pid.lock().unwrap_or_else(|p| p.into_inner()) = Some(pid);
                }
                ProgressStreamEvent::Progress(raw_frame) => {
                    let frame = normalize_job_frame(raw_frame);
                    *latest_frame.lock().unwrap_or_else(|p| p.into_inner()) = Some(frame);
                }
            }
        }

        if let Some(pid) = *seen_pid.lock().unwrap_or_else(|p| p.into_inner()) {
            self.runner_pid = Some(pid);
        }
        if let Some(frame) = latest_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            self.done_bytes = frame
                .transferred_bytes
                .min(self.total_bytes.max(frame.transferred_bytes));
            self.percent = frame.percent;
            if let Some(files) = frame.xfr_done {
                self.done_files = self.done_files.max(files);
            }
            self.speed_bps = frame.speed_bps;
            self.eta_secs = frame.eta_secs;
        }

        cleanup_runner_files(runner, &cfg_path, &list_path).await;

        let capture = match stream_res {
            Ok(c) => c,
            Err(err) => {
                if self.cancel_requested {
                    return Err(SessionStepError::Cancelled);
                }
                if cancel_flag.load(Ordering::SeqCst)
                    || source_host.is_closed()
                    || target_host.is_closed()
                {
                    return Err(SessionStepError::Disconnected);
                }
                // J5：连接还在。当断线处理会停在「状态未知」，并被自动恢复反复重试。
                return Err(SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_TRANSFER_CHANNEL_FAILED,
                        format!("无法在 {runner_label} 上运行传输命令：{err}"),
                    )
                    .with("host", runner_label)
                    .with("detail", err.to_string()),
                ));
            }
        };

        if self.cancel_requested {
            return Err(SessionStepError::Cancelled);
        }
        if capture.cancelled || cancel_flag.load(Ordering::SeqCst) {
            return Err(SessionStepError::Disconnected);
        }
        if source_host.is_closed() || target_host.is_closed() {
            return Err(SessionStepError::Disconnected);
        }

        classify_rsync_exit(capture.exit_code, &capture.stderr_tail, capture.timed_out)
            .map_err(SessionStepError::Failed)
    }

    #[allow(clippy::too_many_arguments)]
    async fn verify_and_update_ledger(
        &mut self,
        source_host: &dyn DirectHost,
        source_label: &str,
        target_host: &dyn DirectHost,
        target_label: &str,
        target_scan_tops: &[String],
        ordered_dst_files: &[String],
        dst_to_src_rel: &HashMap<String, String>,
        skipped_existing: &[(String, u64)],
        late_skipped: &HashSet<String>,
        source_stamps_before: &HashMap<String, FileStamp>,
        cancel: &AtomicBool,
        on_scan_progress: Option<&(dyn Fn(DirectScanProgress) + Send + Sync)>,
    ) -> Result<(), SessionStepError> {
        let scan_idle = self.scan_idle_timeout;
        let dst_entries = scan_remote_entries_streaming(
            target_host,
            target_label,
            &self.input.target_root,
            target_scan_tops,
            DirectScanStage::VerifyingTarget,
            scan_idle,
            cancel,
            on_scan_progress,
        )
        .await?;
        let src_after_entries = scan_remote_entries_streaming(
            source_host,
            source_label,
            &self.input.source_root,
            &self.input.top_entries,
            DirectScanStage::VerifyingSource,
            scan_idle,
            cancel,
            on_scan_progress,
        )
        .await?;

        let dst_files: HashMap<String, FileStamp> = dst_entries
            .into_iter()
            .filter_map(|e| (e.kind == EntryKindTag::File).then_some((e.rel_path, e.stamp?)))
            .collect();
        let mut src_after_files: HashMap<String, FileStamp> = HashMap::new();
        let mut src_after_others: HashSet<String> = HashSet::new();
        for e in src_after_entries {
            match (e.kind, e.stamp) {
                (EntryKindTag::File, Some(stamp)) => {
                    src_after_files.insert(e.rel_path, stamp);
                }
                _ => {
                    src_after_others.insert(e.rel_path);
                }
            }
        }

        let skipped_set: HashSet<&str> = skipped_existing
            .iter()
            .map(|(r, _)| r.as_str())
            .chain(late_skipped.iter().map(String::as_str))
            .collect();
        let mut verified_files = 0u64;
        let mut verified_bytes = 0u64;
        let mut mismatches: Vec<String> = Vec::new();

        for dst_rel in ordered_dst_files {
            if skipped_set.contains(dst_rel.as_str()) {
                continue;
            }
            let Some(&src_before) = source_stamps_before.get(dst_rel) else {
                continue;
            };
            let src_rel = dst_to_src_rel
                .get(dst_rel)
                .map(String::as_str)
                .unwrap_or(dst_rel.as_str());
            let src_after_opt = src_after_files.get(src_rel).copied();
            if let Some(src_after) = src_after_opt {
                if src_after != src_before {
                    self.notes.push(
                        Reason::new(
                            rk::DIRECT_NOTE_SOURCE_CHANGED_MID_TRANSFER,
                            format!("源文件在传输过程中发生了变化：{src_rel}"),
                        )
                        .with("path", src_rel),
                    );
                }
            }
            // 源已经没了时只能按传输前的大小核对。
            let source_size_now = src_after_opt.map_or(src_before.size, |s| s.size);
            let dst_now = dst_files.get(dst_rel).copied();
            // 只认落位时记下的那一份：目标上之后变过的，绝不用现在的快照盖掉记录。
            // 记录里的源必须就是这一轮开始时的源，旧源传的那一份不能当成这一轮的结果。
            let record = self.ledger.get(dst_rel).copied();
            let completed = record.filter(|rec| rec.source == src_before);
            let written = match record {
                Some(_) => completed.map(|rec| rec.target),
                None => self.ledger.own_version(dst_rel),
            };
            let outcome = match (dst_now, written) {
                (None, _) => Err(format!("{dst_rel} (missing on target)")),
                (Some(_), None) => Err(format!("{dst_rel} (not written by this transfer)")),
                (Some(dst), Some(ours)) if dst != ours => {
                    Err(format!("{dst_rel} (changed since it was copied)"))
                }
                (Some(dst), Some(_)) => {
                    if completed.is_some() && source_size_now == dst.size {
                        Ok(())
                    } else {
                        // 传的时候或刚传完源在变：不能算完成。重试时目标还是这一版就按新源重传，
                        // 被别人改过就问。
                        self.ledger.record_own_version(dst_rel.clone(), dst);
                        Err(format!(
                            "{dst_rel} (target {} B vs source {source_size_now} B)",
                            dst.size
                        ))
                    }
                }
            };
            match outcome {
                Ok(()) => {
                    verified_files += 1;
                    verified_bytes = verified_bytes.saturating_add(src_before.size);
                    if src_after_opt.is_none() {
                        let note = if src_after_others.contains(src_rel) {
                            Reason::new(
                                rk::DIRECT_NOTE_SOURCE_NOT_FILE_AT_VERIFY,
                                format!(
                                    "核对时源路径已不是普通文件，按传输前的大小核对：{src_rel}"
                                ),
                            )
                        } else {
                            Reason::new(
                                rk::DIRECT_NOTE_SOURCE_GONE_AT_VERIFY,
                                format!("核对时源文件已不存在，按传输前的大小核对：{src_rel}"),
                            )
                        };
                        self.notes.push(note.with("path", src_rel));
                    }
                }
                Err(detail) => mismatches.push(detail),
            }
        }

        // 对不上时也只显示核对通过的数量，不能停在「已传」的数字上。
        self.done_files = verified_files;

        if !mismatches.is_empty() {
            let detail = mismatches
                .into_iter()
                .take(4)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(SessionStepError::Failed(
                Reason::new(
                    rk::DIRECT_VERIFY_MISMATCH,
                    format!("收尾核对文件数量或总大小不一致：{detail}"),
                )
                .with("detail", detail),
            ));
        }

        self.done_bytes = verified_bytes;
        Ok(())
    }

    async fn handle_step_error(
        &mut self,
        err: SessionStepError,
        source_host: &dyn DirectHost,
        target_host: &dyn DirectHost,
    ) -> DirectJobState {
        match err {
            SessionStepError::Cancelled => {
                if self.cancel_requested {
                    self.cancel(source_host, target_host).await
                } else {
                    self.mark_disconnected();
                    self.state.clone()
                }
            }
            SessionStepError::Disconnected => {
                self.mark_disconnected();
                self.state.clone()
            }
            SessionStepError::Failed(reason) => {
                if source_host.is_closed() || target_host.is_closed() {
                    self.mark_disconnected();
                    return self.state.clone();
                }
                if self.remote_started {
                    if self.stop_both_hosts(source_host, target_host).await {
                        self.settle_pending_stage(target_host).await;
                        // 停下来之后只显示确认传好的数量（进度里报过的可能还没落位）。
                        self.done_files = self.done_files.min(self.ledger.len() as u64);
                        self.release_locks_after_confirmed_stop();
                        self.state = DirectJobState::NeedsAttention(reason);
                    } else if source_host.is_closed() || target_host.is_closed() {
                        self.state = DirectJobState::StatusUnknown;
                    } else {
                        let bad_host = if self.last_unconfirmed_is_source {
                            if self.attempt_source_label.is_empty() {
                                "source".to_owned()
                            } else {
                                self.attempt_source_label.clone()
                            }
                        } else if self.attempt_target_label.is_empty() {
                            "target".to_owned()
                        } else {
                            self.attempt_target_label.clone()
                        };
                        self.state = DirectJobState::NeedsAttention(
                            Reason::new(
                                rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                                format!("传输失败后仍无法确认 {bad_host} 上的旧传输进程是否已退出"),
                            )
                            .with("host", bad_host),
                        );
                    }
                } else {
                    if self.temp_dir_prepared {
                        let _ = self.clean_target_temp_dir(target_host).await;
                    }
                    self.release_locks_after_confirmed_stop();
                    self.state = DirectJobState::NeedsAttention(reason);
                }
                self.state.clone()
            }
        }
    }
}

/// 本趟 rsync 之前已经完成的量：rsync 的进度每趟从零数起。
#[derive(Debug, Clone, Copy)]
struct PassBase {
    bytes: u64,
    files: u64,
}

impl PassBase {
    fn add(&mut self, files: u64, bytes: u64) {
        self.files = self.files.saturating_add(files);
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

/// 覆盖前一刻发现目标已不是用户看到的那一份。走统一的失败处理：停进程确认不了时，
/// 落到「进程状态未确认」，而不是直接放锁。
fn overwrite_target_changed(dst_rel: &str) -> SessionStepError {
    SessionStepError::Failed(
        Reason::new(
            rk::DIRECT_RECONNECT_TARGET_CHANGED,
            format!("覆盖前发现目标文件 {dst_rel} 已被外部修改，已停止覆盖"),
        )
        .with("detail", dst_rel),
    )
}

async fn query_runner_home(
    runner: &dyn DirectHost,
    runner_label: &str,
    cancel: &AtomicBool,
) -> Result<String, SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if runner.is_closed() {
        return Err(SessionStepError::Disconnected);
    }
    let cap = runner
        .exec_script(
            "# zt-op: query-home\nprintf 'HOME=%s\\n' \"${HOME:-/tmp}\"\n",
            Duration::from_secs(10),
            cancel,
        )
        .await
        .map_err(|_| {
            if runner.is_closed() {
                SessionStepError::Disconnected
            } else {
                SessionStepError::Failed(
                    Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        format!("无法读取 {runner_label} 的登录目录"),
                    )
                    .with("host", runner_label)
                    .with("detail", "query HOME failed"),
                )
            }
        })?;
    if cap.cancelled || cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if cap.timed_out {
        return Err(step_timeout_or_disconnected(
            runner,
            runner_label,
            "读取登录目录",
            "querying the login directory",
        ));
    }
    let home = cap
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("HOME="))
        .map(str::trim)
        .filter(|h| h.starts_with('/'))
        .unwrap_or("/tmp");
    Ok(home.to_owned())
}

async fn cleanup_runner_files(runner: &dyn DirectHost, cfg_path: &str, list_path: &str) {
    if runner.is_closed() {
        return;
    }
    let never_cancel = AtomicBool::new(false);
    let script = format!(
        "# zt-op: cleanup-runner-files\nrm -f -- {} {} 2>/dev/null || true\n",
        shell_quote(cfg_path),
        shell_quote(list_path),
    );
    let _ = runner
        .exec_script(&script, Duration::from_secs(5), &never_cancel)
        .await;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::sftp::direct_copy::command::decode_files_from_write_script;
    use crate::sftp::direct_copy::ops::{decode_land_script, DecodedLandItem};
    use crate::ssh::connection::{ExecCapture, ExecStreamCapture};
    use crate::ssh::BoxFuture;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FakeNode {
        kind: EntryKindTag,
        bytes: Vec<u8>,
        mode: u32,
        owner: String,
        mtime: i64,
        ctime: i64,
        link_target: Option<String>,
        ino: u64,
    }

    fn next_ino() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::SeqCst)
    }

    impl FakeNode {
        fn dir(mode: u32, owner: &str, mtime: i64) -> Self {
            Self {
                kind: EntryKindTag::Dir,
                bytes: Vec::new(),
                mode,
                owner: owner.to_owned(),
                mtime,
                ctime: mtime,
                link_target: None,
                ino: next_ino(),
            }
        }

        fn file(bytes: &[u8], mode: u32, mtime: i64, ctime: i64) -> Self {
            Self {
                kind: EntryKindTag::File,
                bytes: bytes.to_vec(),
                mode,
                owner: "ops:ops".to_owned(),
                mtime,
                ctime,
                link_target: None,
                ino: next_ino(),
            }
        }

        fn symlink(target: &str) -> Self {
            Self {
                kind: EntryKindTag::Symlink,
                bytes: Vec::new(),
                mode: 0o777,
                owner: "ops:ops".to_owned(),
                mtime: 10,
                ctime: 10,
                link_target: Some(target.to_owned()),
                ino: next_ino(),
            }
        }
    }

    enum RsyncBehavior {
        Normal,
        HangWithLiveProcesses,
        FailAfterFirstFile {
            exit_code: u32,
            stderr: String,
        },
        GrowSourceMidFlight {
            abs_source_file: String,
            extra_bytes: Vec<u8>,
        },
        /// 模拟在传进暂存名之后、原子 `ln` 落位之前，第三方抢先在目标创建了同名文件。
        RaceCreateTargetBeforeLink {
            abs_target_file: String,
            raced_bytes: Vec<u8>,
        },
        /// 模拟异常退出码为 0 但实际没有更新目标文件（用于验证 H3 收尾核对拒绝未变过的重传目标）。
        NoOpExitZero,
        /// 源在传的过程中变大：写到目标的是变大后的内容。
        GrowSourceWhileSending {
            abs_source_file: String,
            extra_bytes: Vec<u8>,
        },
        /// 连接没断，但开不了跑 rsync 的通道。
        StreamChannelFails,
        /// 照常传完，但一行进度都不给。
        NoProgressLines,
    }

    struct FakeExecHost {
        key: String,
        epoch: AtomicU64,
        closed: AtomicBool,
        boot_id: Mutex<String>,
        home_dir: String,
        fs: Mutex<BTreeMap<String, FakeNode>>,
        procs: Mutex<Vec<(u32, String)>>,
        next_pid: AtomicU32,
        write_clock: std::sync::atomic::AtomicI64,
        deny_outgoing_ssh: AtomicBool,
        refuse_stop_task: AtomicBool,
        peer: Mutex<Option<std::sync::Weak<FakeExecHost>>>,
        rsync_behavior: Mutex<RsyncBehavior>,
        /// 挂起前已经整个收进暂存目录的文件（清单里的名字）。
        staged_before_hang: Mutex<Vec<String>>,
        /// 落位脚本在目标端跑完了，但结果没有传回来（连接正好断开）。
        lose_land_result: AtomicBool,
        /// 落位脚本在目标端跑完了，但一直等不到返回（用户这时点了取消，界面会丢掉整个任务）。
        hang_after_land: AtomicBool,
        /// 落位后连回执都没写下来（目标服务器正好重启、磁盘写满）。
        lose_land_receipts: AtomicBool,
        /// 最终目录所在的设备号；暂存目录固定是 1，不同就是跨文件系统。
        landing_device: AtomicU64,
        /// 在 `exclusive-mkdir` 执行前一刻注入抢先创建的第三方目录。
        race_mkdir_target: Mutex<Option<String>>,
        /// 模拟指定 `# zt-op: <name>` 命令在线超时（`timed_out = true` 而连接不断）。
        timeout_op_marker: Mutex<Option<String>>,
        /// 模拟 `remove-temp-dir` 删除失败（H13.2）。
        fail_remove_temp_dir: AtomicBool,
        /// 记录最近一次 `run-rsync` 传给 `exec_script_streaming` 的 `idle_timeout`（H13.4：必须是 `None`）。
        last_rsync_idle_timeout: Mutex<Option<Option<Duration>>>,
        pub exec_calls: std::sync::atomic::AtomicUsize,
        pub rsync_invocations: Mutex<Vec<String>>,
        pub last_files_from: Mutex<Vec<String>>,
    }

    impl FakeExecHost {
        fn new(key: &str, boot_id: &str) -> Arc<Self> {
            let mut fs = BTreeMap::new();
            fs.insert("/".to_owned(), FakeNode::dir(0o755, "root:root", 1));
            fs.insert("/home".to_owned(), FakeNode::dir(0o755, "root:root", 1));
            fs.insert("/home/ops".to_owned(), FakeNode::dir(0o700, "ops:ops", 1));
            Arc::new(Self {
                key: key.to_owned(),
                epoch: AtomicU64::new(1),
                closed: AtomicBool::new(false),
                boot_id: Mutex::new(boot_id.to_owned()),
                home_dir: "/home/ops".to_owned(),
                fs: Mutex::new(fs),
                procs: Mutex::new(Vec::new()),
                next_pid: AtomicU32::new(5000),
                write_clock: std::sync::atomic::AtomicI64::new(1000),
                deny_outgoing_ssh: AtomicBool::new(false),
                refuse_stop_task: AtomicBool::new(false),
                peer: Mutex::new(None),
                rsync_behavior: Mutex::new(RsyncBehavior::Normal),
                staged_before_hang: Mutex::new(Vec::new()),
                lose_land_result: AtomicBool::new(false),
                hang_after_land: AtomicBool::new(false),
                lose_land_receipts: AtomicBool::new(false),
                landing_device: AtomicU64::new(1),
                race_mkdir_target: Mutex::new(None),
                timeout_op_marker: Mutex::new(None),
                fail_remove_temp_dir: AtomicBool::new(false),
                last_rsync_idle_timeout: Mutex::new(None),
                exec_calls: std::sync::atomic::AtomicUsize::new(0),
                rsync_invocations: Mutex::new(Vec::new()),
                last_files_from: Mutex::new(Vec::new()),
            })
        }

        fn link_peer(&self, peer: &Arc<FakeExecHost>) {
            *self.peer.lock().unwrap() = Some(Arc::downgrade(peer));
        }

        fn ensure_ancestors(&self, path: &str) {
            let norm = remote_path::normalize(path);
            let mut fs = self.fs.lock().unwrap();
            for anc in ancestor_prefixes(&norm) {
                fs.entry(anc)
                    .or_insert_with(|| FakeNode::dir(0o755, "ops:ops", 10));
            }
        }

        fn put_dir(&self, path: &str, mode: u32, owner: &str, mtime: i64) {
            let norm = remote_path::normalize(path);
            let parent = remote_path::parent(&norm);
            self.ensure_ancestors(&parent);
            self.fs
                .lock()
                .unwrap()
                .insert(norm, FakeNode::dir(mode, owner, mtime));
        }

        fn put_file(&self, path: &str, bytes: &[u8], mode: u32, mtime: i64, ctime: i64) {
            let norm = remote_path::normalize(path);
            let parent = remote_path::parent(&norm);
            self.ensure_ancestors(&parent);
            self.fs
                .lock()
                .unwrap()
                .insert(norm, FakeNode::file(bytes, mode, mtime, ctime));
        }

        fn put_symlink(&self, path: &str, target: &str) {
            let norm = remote_path::normalize(path);
            let parent = remote_path::parent(&norm);
            self.ensure_ancestors(&parent);
            self.fs
                .lock()
                .unwrap()
                .insert(norm, FakeNode::symlink(target));
        }

        fn node(&self, path: &str) -> Option<FakeNode> {
            self.fs
                .lock()
                .unwrap()
                .get(&remote_path::normalize(path))
                .cloned()
        }

        /// 和真实脚本一样：新文件不覆盖，覆盖前核对那一版，放好后写回执、报出现在的身份；
        /// 暂存文件已经不在的不认。
        fn fake_land(&self, item: &DecodedLandItem) -> String {
            let st = remote_path::normalize(&item.staged_path);
            let dst = remote_path::normalize(&item.final_path);
            let mut fs = self.fs.lock().unwrap();
            let Some(mut staged) = fs.get(&st).cloned() else {
                return "GONE|".to_owned();
            };
            let current = fs.get(&dst);
            let allowed = match item.expected {
                None => current.is_none(),
                Some(exp) => {
                    current.is_some_and(|n| n.kind == EntryKindTag::File && fake_stamp(n) == exp)
                }
            };
            if !allowed {
                return "BLOCKED|".to_owned();
            }
            if let Some(mode) = item.mode {
                staged.mode = mode;
            }
            staged.ctime = self.write_clock.fetch_add(1, Ordering::SeqCst);
            let dev = self.landing_device.load(Ordering::SeqCst);
            if dev != 1 {
                staged.ino = next_ino();
            }
            let here = format!(
                "HERE|{dev}|{}|{}|{}|{}",
                staged.ino,
                staged.bytes.len(),
                staged.mtime,
                staged.ctime
            );
            fs.remove(&st);
            fs.insert(dst, staged);
            if !self.lose_land_receipts.load(Ordering::SeqCst) {
                let (temp, _) = st.split_once("/__stage__/").unwrap();
                fs.entry(format!("{temp}/__landed__"))
                    .or_insert_with(|| FakeNode::file(b"", 0o600, 100, 100))
                    .bytes
                    .extend_from_slice(format!("ITEM={}|{here}\n", item.index).as_bytes());
            }
            here
        }

        fn spawn_fake_proc(&self, tag: &str) -> u32 {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            self.procs.lock().unwrap().push((pid, tag.to_owned()));
            pid
        }

        fn has_live_task_proc(&self, tag: &str) -> bool {
            self.procs.lock().unwrap().iter().any(|(_, t)| t == tag)
        }

        fn disconnect(&self) {
            self.closed.store(true, Ordering::SeqCst);
        }

        fn reconnect(&self) {
            self.closed.store(false, Ordering::SeqCst);
            self.epoch.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn fake_stamp(n: &FakeNode) -> FileStamp {
        FileStamp {
            size: n.bytes.len() as u64,
            mtime_sec: n.mtime,
            mtime_nsec: 0,
            ctime_sec: n.ctime,
            ctime_nsec: 0,
        }
    }

    fn ok_cap(stdout: impl Into<String>) -> ExecCapture {
        ExecCapture {
            stdout: stdout.into(),
            stderr: String::new(),
            stdout_truncated_bytes: 0,
            stderr_truncated_bytes: 0,
            exit_code: Some(0),
            timed_out: false,
            cancelled: false,
            duration_ms: 1,
        }
    }

    fn extract_quoted_var(script: &str, prefix: &str) -> Option<String> {
        let idx = script.find(prefix)?;
        let rest = &script[idx + prefix.len()..];
        let start = rest.find('\'')?;
        let mut chars = rest[start + 1..].chars().peekable();
        let mut out = String::new();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                let tail: String = chars.clone().take(3).collect();
                if tail == "\\''" {
                    let _ = chars.next();
                    let _ = chars.next();
                    let _ = chars.next();
                    out.push('\'');
                    continue;
                }
                return Some(out);
            }
            out.push(ch);
        }
        None
    }

    fn extract_all_shell_quoted(mut s: &str) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(start) = s.find('\'') {
            let bytes = &s.as_bytes()[start + 1..];
            let mut val = Vec::new();
            let mut i = 0;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes[i..].starts_with(b"'\\''") {
                        val.push(b'\'');
                        i += 4;
                        continue;
                    }
                    s = &s[start + 1 + i + 1..];
                    closed = true;
                    break;
                }
                val.push(bytes[i]);
                i += 1;
            }
            out.push(String::from_utf8_lossy(&val).into_owned());
            if !closed {
                break;
            }
        }
        out
    }

    impl DirectHost for FakeExecHost {
        fn server_key(&self) -> &str {
            &self.key
        }

        fn connection_epoch(&self) -> u64 {
            self.epoch.load(Ordering::SeqCst)
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        fn exec_script<'a>(
            &'a self,
            script: &'a str,
            _wait: Duration,
            cancel: &'a AtomicBool,
        ) -> BoxFuture<'a, Result<ExecCapture, crate::error::ZeetermError>> {
            Box::pin(async move {
                self.exec_calls.fetch_add(1, Ordering::SeqCst);
                if self.is_closed() {
                    return Err(crate::error::ZeetermError::Shell(Reason::new(
                        rk::CONNECTION_CLOSED,
                        "连接已断开",
                    )));
                }
                if cancel.load(Ordering::SeqCst) {
                    return Ok(ExecCapture {
                        stdout: String::new(),
                        stderr: String::new(),
                        stdout_truncated_bytes: 0,
                        stderr_truncated_bytes: 0,
                        exit_code: None,
                        timed_out: false,
                        cancelled: true,
                        duration_ms: 0,
                    });
                }
                if let Some(marker) = self.timeout_op_marker.lock().unwrap().clone() {
                    if script.starts_with(&marker) {
                        return Ok(ExecCapture {
                            stdout: String::new(),
                            stderr: String::new(),
                            stdout_truncated_bytes: 0,
                            stderr_truncated_bytes: 0,
                            exit_code: None,
                            timed_out: true,
                            cancelled: false,
                            duration_ms: 10,
                        });
                    }
                }

                if script.starts_with("# zt-op: host-prereq\n") {
                    let bid = self.boot_id.lock().unwrap().clone();
                    return Ok(ok_cap(format!(
                        "OS=Linux\nHAS_SSH=1\nHAS_RSYNC=1\nRSYNC_LINE=rsync  version 3.5.0  protocol version 32\nBOOT_ID={bid}\nHAS_LN_T=1\nSSH_CONN=\n"
                    )));
                }

                if script.starts_with("# zt-op: write-token\n") {
                    let pos = script.find(".zeeterm-direct-id-").unwrap();
                    let name: String = script[pos..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        .collect();
                    let val = extract_quoted_var(script, "printf '%s\\n' ").unwrap();
                    let full = remote_path::join(&self.home_dir, &name);
                    self.put_file(&full, val.as_bytes(), 0o600, 1, 1);
                    let bid = self.boot_id.lock().unwrap().clone();
                    return Ok(ok_cap(format!("BOOT_ID={bid}\n")));
                }

                if script.starts_with("# zt-op: write-ssh-cfg\n") {
                    let pos = script.find(".zeeterm-direct-ssh-").unwrap();
                    let name: String = script[pos..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        .collect();
                    let body = extract_quoted_var(script, "printf '%s' ").unwrap();
                    let full = remote_path::join(&self.home_dir, &name);
                    self.put_file(&full, body.as_bytes(), 0o600, 1, 1);
                    return Ok(ok_cap(""));
                }

                if script.starts_with("# zt-op: remove-home-temp\n") {
                    if let Some(pos) = script.find(".zeeterm-direct-") {
                        let name: String = script[pos..]
                            .chars()
                            .take_while(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
                            })
                            .collect();
                        let full = remote_path::join(&self.home_dir, &name);
                        self.fs.lock().unwrap().remove(&full);
                    }
                    return Ok(ok_cap(""));
                }

                if script.starts_with("# zt-op: ssh-g\n") {
                    return Ok(ok_cap("proxycommand none\n"));
                }

                if script.starts_with("# zt-op: ssh-probe\n") {
                    if self.deny_outgoing_ssh.load(Ordering::SeqCst) {
                        return Ok(ExecCapture {
                            stdout: String::new(),
                            stderr: "Permission denied (publickey).\n".to_owned(),
                            exit_code: Some(255),
                            ..ok_cap("")
                        });
                    }
                    let pos = script.find(".zeeterm-direct-id-").unwrap();
                    let token_name: String = script[pos..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        .collect();
                    let peer = self
                        .peer
                        .lock()
                        .unwrap()
                        .as_ref()
                        .and_then(|w| w.upgrade())
                        .expect("linked peer");
                    let full = remote_path::join(&peer.home_dir, &token_name);
                    let tok = peer
                        .node(&full)
                        .map(|n| String::from_utf8_lossy(&n.bytes).into_owned())
                        .unwrap_or_default();
                    let bid = peer.boot_id.lock().unwrap().clone();
                    return Ok(ok_cap(format!(
                        "REMOTE_TOKEN={tok}\nREMOTE_BOOT_ID={bid}\nREMOTE_RSYNC=1\n"
                    )));
                }

                if script.starts_with("# zt-op: query-home\n") {
                    return Ok(ok_cap(format!("HOME={}\n", self.home_dir)));
                }

                if script.starts_with("# zt-op: realpath-boot-batch\n") {
                    let bid = self.boot_id.lock().unwrap().clone();
                    let mut out = format!("BOOT={bid}\n");
                    let lines: Vec<&str> = script.lines().collect();
                    let mut i = 0;
                    while i < lines.len() {
                        if let Some(p_raw) = extract_quoted_var(lines[i], "p=") {
                            let p = remote_path::normalize(&p_raw);
                            if let Some(item_line) = lines
                                .get(i + 2)
                                .and_then(|l| l.strip_prefix("printf 'ITEM="))
                            {
                                let idx_s = item_line.split("\\t").next().unwrap_or("0");
                                out.push_str(&format!("ITEM={idx_s}\t{p}\n"));
                            }
                        }
                        i += 1;
                    }
                    return Ok(ok_cap(out));
                }

                if script.starts_with("# zt-op: cleanup-runner-files\n") {
                    let mut fs = self.fs.lock().unwrap();
                    let keys: Vec<String> = fs
                        .keys()
                        .filter(|k| {
                            k.contains("/.zeeterm-direct-ssh-")
                                || k.contains("/.zeeterm-direct-list-")
                        })
                        .cloned()
                        .collect();
                    for k in keys {
                        fs.remove(&k);
                    }
                    return Ok(ok_cap(""));
                }

                if script.starts_with("# zt-op: check-symlink-dirs\n") {
                    let fs = self.fs.lock().unwrap();
                    for line in script.lines() {
                        if let Some(p) = extract_quoted_var(line, "if [ -L ") {
                            if let Some(node) = fs.get(&remote_path::normalize(&p)) {
                                if node.kind == EntryKindTag::Symlink {
                                    return Ok(ok_cap(format!("SYMLINK={p}\n")));
                                }
                            }
                        }
                    }
                    return Ok(ok_cap("OK=1\n"));
                }

                if script.starts_with("# zt-op: prepare-temp-dir\n") {
                    let root = extract_quoted_var(script, "root=").unwrap();
                    let tmp = extract_quoted_var(script, "tmp=").unwrap();
                    if self
                        .node(&tmp)
                        .is_some_and(|n| n.kind == EntryKindTag::Symlink)
                    {
                        return Ok(ExecCapture {
                            exit_code: Some(3),
                            ..ok_cap("")
                        });
                    }
                    if self.node(&root).is_none() {
                        self.put_dir(&root, 0o755, "ops:ops", 10);
                    }
                    self.put_dir(&tmp, 0o700, "ops:ops", 100);
                    return Ok(ok_cap("READY=1\n"));
                }

                if script.starts_with("# zt-op: prepare-stage-dir\n") {
                    let stage = remote_path::normalize(&extract_quoted_var(script, "d=").unwrap());
                    let receipts = stage.replace("__stage__", "__landed__");
                    self.fs
                        .lock()
                        .unwrap()
                        .retain(|k, _| *k != receipts && !rel_belongs_to_top(k, &stage));
                    self.put_dir(&stage, 0o700, "ops:ops", 100);
                    return Ok(ok_cap(""));
                }

                if script.starts_with("# zt-op: sub-mkdir-batch\n") {
                    let mut out = String::from("UMASK=0022\n");
                    for line in script.lines().filter(|l| l.starts_with("sub_dir '")) {
                        let q = extract_all_shell_quoted(line);
                        let status = match self.node(&q[2]).map(|n| n.kind) {
                            Some(EntryKindTag::Dir) => "EXISTS",
                            Some(EntryKindTag::Symlink) => "SYMLINK",
                            Some(_) => "ERR",
                            None => {
                                let mode = u32::from_str_radix(&q[1], 8).unwrap() & !0o022;
                                self.put_dir(&q[2], mode, "ops:ops", 200);
                                "CREATED"
                            }
                        };
                        out.push_str(&format!("ITEM={}|{status}|\n", q[0]));
                    }
                    return Ok(ok_cap(out));
                }

                if script.starts_with("# zt-op: land-staged-batch\n") {
                    let mut out = String::new();
                    for item in decode_land_script(script) {
                        let status = self.fake_land(&item);
                        out.push_str(&format!("ITEM={}|{status}\n", item.index));
                    }
                    if self.hang_after_land.swap(false, Ordering::SeqCst) {
                        std::future::pending::<()>().await;
                    }
                    if self.lose_land_result.swap(false, Ordering::SeqCst) {
                        self.disconnect();
                        return Err(crate::error::ZeetermError::Shell(Reason::new(
                            rk::CONNECTION_CLOSED,
                            "连接已断开",
                        )));
                    }
                    return Ok(ok_cap(out));
                }

                if script.starts_with("# zt-op: exclusive-mkdir-batch\n") {
                    let raced_opt = self.race_mkdir_target.lock().unwrap().take();
                    if let Some(raced) = raced_opt {
                        self.put_dir(&raced, 0o755, "other:other", 999);
                    }
                    let mut out = String::new();
                    for line in script.lines() {
                        let Some(rest) = line.strip_prefix("do_one ") else {
                            continue;
                        };
                        let idx_s = rest.split_whitespace().next().unwrap();
                        let quoted = extract_all_shell_quoted(rest);
                        let d = remote_path::normalize(&quoted[0]);
                        let owned = quoted[1] == "1";
                        let mode = if !quoted[2].is_empty() {
                            u32::from_str_radix(&quoted[2], 8).unwrap_or(0o755)
                        } else {
                            0o755
                        };
                        if owned {
                            if let Some(node) = self.node(&d) {
                                if node.kind == EntryKindTag::Symlink {
                                    out.push_str(&format!("ITEM={idx_s}|SYMLINK\n"));
                                    break;
                                }
                                if node.kind == EntryKindTag::Dir {
                                    out.push_str(&format!("ITEM={idx_s}|OK\n"));
                                    continue;
                                }
                            }
                        }
                        if self.node(&d).is_some() {
                            out.push_str(&format!("ITEM={idx_s}|TAKEN\n"));
                            break;
                        }
                        self.put_dir(&d, mode, "ops:ops", 200);
                        out.push_str(&format!("ITEM={idx_s}|CREATED\n"));
                    }
                    return Ok(ok_cap(out));
                }

                if script.starts_with("# zt-op: chmod-top-dirs-batch\n") {
                    for line in script.lines() {
                        if !line.starts_with("if [ ! -L ") {
                            continue;
                        }
                        let quoted = extract_all_shell_quoted(line);
                        if quoted.len() >= 4 {
                            let dir_p = remote_path::normalize(&quoted[0]);
                            let mode = u32::from_str_radix(&quoted[2], 8).unwrap_or(0o755) & 0o0777;
                            let mut fs = self.fs.lock().unwrap();
                            if let Some(node) = fs.get_mut(&dir_p) {
                                if node.kind == EntryKindTag::Dir {
                                    node.mode = mode;
                                }
                            }
                        }
                    }
                    return Ok(ok_cap("CHMOD_OK=1\n"));
                }

                if script.starts_with("# zt-op: remove-temp-dir\n") {
                    if self.fail_remove_temp_dir.load(Ordering::SeqCst) {
                        return Ok(ExecCapture {
                            exit_code: Some(3),
                            stderr: "Permission denied".to_owned(),
                            ..ok_cap("")
                        });
                    }
                    let d = remote_path::normalize(&extract_quoted_var(script, "d=").unwrap());
                    if self
                        .node(&d)
                        .is_some_and(|n| n.kind == EntryKindTag::Symlink)
                    {
                        return Ok(ExecCapture {
                            exit_code: Some(2),
                            ..ok_cap("")
                        });
                    }
                    let mut fs = self.fs.lock().unwrap();
                    let prefix = format!("{d}/");
                    let keys: Vec<String> = fs
                        .keys()
                        .filter(|k| *k == &d || k.starts_with(&prefix))
                        .cloned()
                        .collect();
                    for k in keys {
                        fs.remove(&k);
                    }
                    return Ok(ok_cap("CLEANED=1\n"));
                }

                if script.starts_with("# zt-op: stop-task\n") {
                    if self.refuse_stop_task.load(Ordering::SeqCst) {
                        return Ok(ok_cap("STOP_RESULT=UNCONFIRMED\n"));
                    }
                    let tag = extract_quoted_var(script, "tag=").unwrap();
                    self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                    return Ok(ok_cap("STOP_RESULT=STOPPED\n"));
                }

                if script.starts_with("# zt-op: clean-stale-temp\n") {
                    let d = remote_path::normalize(&extract_quoted_var(script, "d=").unwrap());
                    let tag = extract_quoted_var(script, "tag=").unwrap();
                    let Some(node) = self.node(&d) else {
                        return Ok(ok_cap("STATUS=GONE\n"));
                    };
                    if node.kind == EntryKindTag::Symlink {
                        return Ok(ok_cap("STATUS=SYMLINK\n"));
                    }
                    if self.has_live_task_proc(&tag) {
                        return Ok(ok_cap("STATUS=BUSY\n"));
                    }
                    if node.mtime >= 100 {
                        return Ok(ok_cap("STATUS=RECENT\n"));
                    }
                    self.fs.lock().unwrap().remove(&d);
                    return Ok(ok_cap("STATUS=CLEANED\n"));
                }

                panic!("unhandled script in FakeExecHost: {script}");
            })
        }

        fn exec_script_streaming<'a>(
            &'a self,
            script: &'a str,
            idle_timeout: Option<Duration>,
            _tail_bytes: usize,
            cancel: &'a AtomicBool,
            on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
        ) -> BoxFuture<'a, Result<ExecStreamCapture, crate::error::ZeetermError>> {
            Box::pin(async move {
                self.exec_calls.fetch_add(1, Ordering::SeqCst);
                if self.is_closed() {
                    return Err(crate::error::ZeetermError::Shell(Reason::new(
                        rk::CONNECTION_CLOSED,
                        "连接已断开",
                    )));
                }
                if cancel.load(Ordering::SeqCst) {
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: 0,
                        stderr_total_bytes: 0,
                        exit_code: None,
                        timed_out: false,
                        cancelled: true,
                        duration_ms: 0,
                    });
                }
                if let Some(marker) = self.timeout_op_marker.lock().unwrap().clone() {
                    if script.starts_with(&marker) {
                        return Ok(ExecStreamCapture {
                            stdout_tail: String::new(),
                            stderr_tail: String::new(),
                            stdout_total_bytes: 0,
                            stderr_total_bytes: 0,
                            exit_code: None,
                            timed_out: true,
                            cancelled: false,
                            duration_ms: 10,
                        });
                    }
                }

                if script.starts_with("# zt-op: scan-tree\n") {
                    let root =
                        remote_path::normalize(&extract_quoted_var(script, "root=").unwrap());
                    let tops_line = script
                        .lines()
                        .find(|l| l.starts_with("for item in "))
                        .unwrap();
                    let raw_tops = &tops_line["for item in ".len()..tops_line.len() - "; do".len()];
                    let wanted_top_set: HashSet<String> = extract_all_shell_quoted(raw_tops)
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect();

                    let root_prefix = if root == "/" {
                        "/".to_owned()
                    } else {
                        format!("{root}/")
                    };
                    let mut chunk_buf = Vec::with_capacity(4096);
                    let mut total_out = 0u64;
                    let snapshot: Vec<(String, FakeNode)> = self
                        .fs
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();

                    for (path, node) in snapshot {
                        if cancel.load(Ordering::SeqCst) {
                            return Ok(ExecStreamCapture {
                                stdout_tail: String::new(),
                                stderr_tail: String::new(),
                                stdout_total_bytes: total_out,
                                stderr_total_bytes: 0,
                                exit_code: None,
                                timed_out: false,
                                cancelled: true,
                                duration_ms: 1,
                            });
                        }
                        let Some(rel) = path.strip_prefix(&root_prefix) else {
                            continue;
                        };
                        if rel.is_empty() {
                            continue;
                        }
                        let top_seg = rel.split('/').next().unwrap_or(rel);
                        if !wanted_top_set.contains(top_seg) {
                            continue;
                        }
                        let (code, mode_oct) = match node.kind {
                            EntryKindTag::File => ("F", format!("{:o}", node.mode & 0o7777)),
                            EntryKindTag::Dir => ("D", format!("{:o}", node.mode & 0o7777)),
                            EntryKindTag::Symlink => ("L", "0".to_owned()),
                            EntryKindTag::Special => ("S", "0".to_owned()),
                        };
                        let rec = format!(
                            "{code}\0./{rel}\0{}\0{}\0{}\0{mode_oct}\0",
                            node.bytes.len(),
                            node.mtime,
                            node.ctime
                        );
                        chunk_buf.extend_from_slice(rec.as_bytes());
                        if chunk_buf.len() >= 4096 {
                            total_out += chunk_buf.len() as u64;
                            on_chunk(ExecStreamKind::Stdout, &chunk_buf);
                            chunk_buf.clear();
                        }
                    }
                    if !chunk_buf.is_empty() {
                        total_out += chunk_buf.len() as u64;
                        on_chunk(ExecStreamKind::Stdout, &chunk_buf);
                    }
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: total_out,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 2,
                    });
                }

                if script.starts_with("# zt-op: land-receipts\n") {
                    let path = extract_quoted_var(script, "r=").unwrap();
                    let bytes = self.node(&path).map(|n| n.bytes).unwrap_or_default();
                    on_chunk(ExecStreamKind::Stdout, &bytes);
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: bytes.len() as u64,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                }

                if script.starts_with("# zt-op: stage-idents\n") {
                    let stage = format!("{}/", extract_quoted_var(script, "d=").unwrap());
                    let mut buf = String::new();
                    for (path, n) in self.fs.lock().unwrap().iter() {
                        if let Some(rel) = path.strip_prefix(&stage) {
                            if n.kind == EntryKindTag::File {
                                buf.push_str(&format!(
                                    "1\0{}\0{}\0{}\0{rel}\0",
                                    n.ino,
                                    n.bytes.len(),
                                    n.mtime
                                ));
                            }
                        }
                    }
                    on_chunk(ExecStreamKind::Stdout, buf.as_bytes());
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: buf.len() as u64,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                }

                assert!(script.starts_with("# zt-op: run-rsync\n"));
                *self.last_rsync_idle_timeout.lock().unwrap() = Some(idle_timeout);
                let tag = extract_quoted_var(script, "ZT_TASK=").unwrap();
                let raw_list = decode_files_from_write_script(script)
                    .expect("decode printf '%b' files-from script");
                let entries: Vec<String> = raw_list
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8(s.to_vec()).unwrap())
                    .collect();

                let rsync_line = script
                    .lines()
                    .find(|l| l.starts_with("rsync "))
                    .unwrap()
                    .trim_end_matches(" &")
                    .to_owned();
                self.rsync_invocations
                    .lock()
                    .unwrap()
                    .push(rsync_line.clone());
                *self.last_files_from.lock().unwrap() = entries.clone();

                let peer = self
                    .peer
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|w| w.upgrade())
                    .expect("linked peer");
                let runner_pid = self.spawn_fake_proc(&tag);
                let _peer_pid = peer.spawn_fake_proc(&tag);

                let pid_msg = format!("__ZT_PID={runner_pid}\n");
                on_chunk(ExecStreamKind::Stdout, pid_msg.as_bytes());

                let after_sep = rsync_line.split(" -- ").nth(1).unwrap();
                let first_arg = extract_quoted_var(after_sep, "").unwrap();
                let second_start = after_sep.find("' ").unwrap() + 2;
                let second_arg = extract_quoted_var(&after_sep[second_start..], "").unwrap();
                // 同时支持 Push（self 是源、peer 是目标）和 Pull（B 拉 A：peer 是源、self 是目标）！
                let (src_host_ref, src_root, dst_host_ref, dst_root): (
                    &FakeExecHost,
                    String,
                    &FakeExecHost,
                    String,
                ) = if let Some((_, r_src)) = first_arg.rsplit_once(':') {
                    (peer.as_ref(), r_src.to_owned(), self, second_arg)
                } else {
                    let r_dst = second_arg.rsplit_once(':').unwrap().1.to_owned();
                    (self, first_arg, peer.as_ref(), r_dst)
                };
                let preserve_p = rsync_line.contains(" -p ");
                let preserve_t = rsync_line.contains(" -t ");

                let behavior = {
                    let guard = self.rsync_behavior.lock().unwrap();
                    match &*guard {
                        RsyncBehavior::Normal => 0,
                        RsyncBehavior::HangWithLiveProcesses => 1,
                        RsyncBehavior::FailAfterFirstFile { .. } => 2,
                        RsyncBehavior::GrowSourceMidFlight { .. } => 3,
                        RsyncBehavior::RaceCreateTargetBeforeLink { .. } => 4,
                        RsyncBehavior::NoOpExitZero => 5,
                        RsyncBehavior::GrowSourceWhileSending {
                            abs_source_file,
                            extra_bytes,
                        } => {
                            if let Some(node) =
                                src_host_ref.fs.lock().unwrap().get_mut(abs_source_file)
                            {
                                node.bytes.extend_from_slice(extra_bytes);
                                node.mtime += 1;
                                node.ctime += 1;
                            }
                            0
                        }
                        RsyncBehavior::StreamChannelFails => 6,
                        RsyncBehavior::NoProgressLines => 7,
                    }
                };

                if behavior == 6 {
                    self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                    peer.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                    return Err(crate::error::ZeetermError::Shell(Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        "开通道失败",
                    )));
                }

                if behavior == 5 {
                    self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                    peer.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: 16,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                }

                if behavior == 1 {
                    let staged = std::mem::take(&mut *self.staged_before_hang.lock().unwrap());
                    for name in staged {
                        let node = src_host_ref
                            .node(&remote_path::join(&src_root, &name))
                            .unwrap();
                        let tick = dst_host_ref.write_clock.fetch_add(1, Ordering::SeqCst);
                        let mtime = if preserve_t { node.mtime } else { tick };
                        dst_host_ref.put_file(
                            &remote_path::join(&dst_root, &name),
                            &node.bytes,
                            node.mode,
                            mtime,
                            tick,
                        );
                    }
                    on_chunk(
                        ExecStreamKind::Stdout,
                        b"      1,048,576  20%    5.00MB/s    0:00:08 (xfr#1, to-chk=4/5)\r",
                    );
                    while !cancel.load(Ordering::SeqCst) && !self.is_closed() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    if self.is_closed() {
                        return Err(crate::error::ZeetermError::Shell(Reason::new(
                            rk::CONNECTION_CLOSED,
                            "连接已断开",
                        )));
                    }
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: 64,
                        stderr_total_bytes: 0,
                        exit_code: None,
                        timed_out: false,
                        cancelled: true,
                        duration_ms: 10,
                    });
                }

                let mut sent_bytes = 0u64;
                let mut files_written = 0usize;
                let file_total = entries
                    .iter()
                    .filter(|rel| {
                        src_host_ref
                            .node(&remote_path::join(&src_root, rel))
                            .is_some_and(|n| n.kind == EntryKindTag::File)
                    })
                    .count();
                for rel in &entries {
                    let src_path = remote_path::join(&src_root, rel);
                    let dst_path = remote_path::join(&dst_root, rel);
                    let Some(src_node) = src_host_ref.node(&src_path) else {
                        continue;
                    };
                    match src_node.kind {
                        EntryKindTag::Dir => {
                            let existing = dst_host_ref.node(&dst_path);
                            let mode = if preserve_p {
                                src_node.mode & 0o0777
                            } else {
                                existing.as_ref().map_or(0o755, |e| e.mode)
                            };
                            let owner = existing
                                .as_ref()
                                .map_or("ops:ops", |e| e.owner.as_str())
                                .to_owned();
                            let mtime = existing.as_ref().map_or(200, |e| e.mtime);
                            dst_host_ref.put_dir(&dst_path, mode, &owner, mtime);
                        }
                        EntryKindTag::File => {
                            let mode = if preserve_p {
                                src_node.mode & 0o0777
                            } else {
                                dst_host_ref.node(&dst_path).map_or(0o644, |e| e.mode)
                            };
                            let tick = dst_host_ref.write_clock.fetch_add(1, Ordering::SeqCst);
                            let mtime = if preserve_t { src_node.mtime } else { tick };
                            dst_host_ref.put_file(&dst_path, &src_node.bytes, mode, mtime, tick);
                            sent_bytes += src_node.bytes.len() as u64;
                            files_written += 1;

                            if behavior != 7
                                && (files_written == file_total
                                    || files_written.is_multiple_of(500))
                            {
                                let prog = format!(
                                    "  {sent_bytes} 100%   10.00MB/s    0:00:00 (xfr#{files_written}, to-chk=0/{})\r",
                                    entries.len()
                                );
                                on_chunk(ExecStreamKind::Stdout, prog.as_bytes());
                            }

                            if behavior == 2 && files_written == 1 {
                                let (code, stderr) = match &*self.rsync_behavior.lock().unwrap() {
                                    RsyncBehavior::FailAfterFirstFile { exit_code, stderr } => {
                                        (*exit_code, stderr.clone())
                                    }
                                    _ => unreachable!(),
                                };
                                self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                                peer.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                                return Ok(ExecStreamCapture {
                                    stdout_tail: String::new(),
                                    stderr_tail: stderr,
                                    stdout_total_bytes: 64,
                                    stderr_total_bytes: 32,
                                    exit_code: Some(code),
                                    timed_out: false,
                                    cancelled: false,
                                    duration_ms: 5,
                                });
                            }
                        }
                        _ => {}
                    }
                }

                if behavior == 3 {
                    let (abs_src, extra) = match &*self.rsync_behavior.lock().unwrap() {
                        RsyncBehavior::GrowSourceMidFlight {
                            abs_source_file,
                            extra_bytes,
                        } => (abs_source_file.clone(), extra_bytes.clone()),
                        _ => unreachable!(),
                    };
                    if let Some(mut node) = src_host_ref.node(&abs_src) {
                        node.bytes.extend_from_slice(&extra);
                        src_host_ref.put_file(
                            &abs_src,
                            &node.bytes,
                            node.mode,
                            node.mtime,
                            node.ctime + 1,
                        );
                    }
                }

                if behavior == 4 {
                    let (abs_dst, raced_bytes) = match &*self.rsync_behavior.lock().unwrap() {
                        RsyncBehavior::RaceCreateTargetBeforeLink {
                            abs_target_file,
                            raced_bytes,
                        } => (abs_target_file.clone(), raced_bytes.clone()),
                        _ => unreachable!(),
                    };
                    dst_host_ref.put_file(&abs_dst, &raced_bytes, 0o644, 777, 777);
                }

                self.procs.lock().unwrap().retain(|(_, t)| t != &tag);
                peer.procs.lock().unwrap().retain(|(_, t)| t != &tag);

                Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    stdout_total_bytes: 64,
                    stderr_total_bytes: 0,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    duration_ms: 5,
                })
            })
        }
    }

    fn ep(label: &str, host: &str) -> DirectEndpointSpec {
        DirectEndpointSpec {
            label: label.to_owned(),
            saved_host: host.to_owned(),
            saved_port: 22,
            username: "ops".to_owned(),
        }
    }

    #[tokio::test]
    async fn target_symlink_directory_is_refused_and_left_intact() {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);

        a.put_file("/srv/src/sub/hello.txt", b"hello", 0o644, 10, 10);
        b.put_dir("/data/target", 0o755, "ops:ops", 10);
        b.put_symlink("/data/target/sub", "/etc");

        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();
        let mut session = DirectCopySession::new(
            "zt_sym_test".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["sub".to_owned()],
                target_root: "/data/target".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Overwrite,
                io_timeout_secs: 30,
            },
            locks,
            None,
        )
        .unwrap();

        let state = session
            .run(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;

        match state {
            DirectJobState::NeedsAttention(reason) => {
                assert_eq!(reason.key(), rk::DIRECT_TARGET_SYMLINK_DIR);
            }
            other => panic!("expected symlink dir refusal, got {other:?}"),
        }
        assert!(a.rsync_invocations.lock().unwrap().is_empty());
        let link_node = b
            .node("/data/target/sub")
            .expect("原有的符号链接必须完好无损");
        assert_eq!(link_node.kind, EntryKindTag::Symlink);
        assert_eq!(link_node.link_target.as_deref(), Some("/etc"));
    }

    #[tokio::test]
    async fn merge_into_existing_dir_preserves_target_dir_mode_owner_and_mtime_across_all_four_preserve_combinations(
    ) {
        for preserve_mtime in [false, true] {
            for preserve_permissions in [false, true] {
                let a = FakeExecHost::new("ops@a:22", "boot-a");
                let b = FakeExecHost::new("ops@b:22", "boot-b");
                a.link_peer(&b);
                b.link_peer(&a);

                a.put_dir("/srv/src/project", 0o755, "srcuser:srcgrp", 999);
                a.put_dir("/srv/src/project/new_sub", 0o750, "srcuser:srcgrp", 999);
                a.put_file(
                    "/srv/src/project/new_sub/tool.sh",
                    b"#!/bin/sh\n",
                    0o4755,
                    888,
                    888,
                );
                b.put_dir("/data/dst/project", 0o750, "dst:admin", 123);

                let locks = Arc::new(TargetLocks::default());
                let cache = DirectRouteCache::new();
                let mut session = DirectCopySession::new(
                    "zt_merge_perms".to_owned(),
                    "ops@b:22".to_owned(),
                    DirectTransferInput {
                        source_root: "/srv/src".to_owned(),
                        top_entries: vec!["project".to_owned()],
                        target_root: "/data/dst".to_owned(),
                        preserve: RsyncPreserveOptions {
                            preserve_mtime,
                            preserve_permissions,
                        },
                        existing_policy: ExistingFilePolicy::Overwrite,
                        io_timeout_secs: 30,
                    },
                    locks,
                    None,
                )
                .unwrap();

                let state = session
                    .run(
                        &cache,
                        a.as_ref(),
                        &ep("srv-a", "198.51.100.1"),
                        b.as_ref(),
                        &ep("srv-b", "198.51.100.2"),
                        &|_| {},
                    )
                    .await;
                assert_eq!(state, DirectJobState::Done);

                // 目录只会建在暂存目录里，rsync 碰不到目标上已有的目录
                assert!(a
                    .rsync_invocations
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|cmd| cmd.contains("/__stage__/'")));
                let existing_dir = b.node("/data/dst/project").unwrap();
                assert_eq!(existing_dir.mode, 0o750);
                assert_eq!(existing_dir.owner, "dst:admin");
                assert_eq!(existing_dir.mtime, 123);

                let landed = b.node("/data/dst/project/new_sub/tool.sh").unwrap();
                if preserve_permissions {
                    assert_eq!(landed.mode, 0o755);
                    assert_eq!(b.node("/data/dst/project/new_sub").unwrap().mode, 0o750);
                }
                if preserve_mtime {
                    assert_eq!(landed.mtime, 888);
                }
            }
        }
    }

    #[tokio::test]
    async fn cancel_followed_by_disconnect_holds_locks_blocks_actions_and_reconnect_never_restarts()
    {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);
        a.put_file("/srv/src/big.iso", &[1u8; 4096], 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::HangWithLiveProcesses;

        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();
        let mut session = DirectCopySession::new(
            "zt_cancel_disc".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["big.iso".to_owned()],
                target_root: "/data/dst".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Overwrite,
                io_timeout_secs: 30,
            },
            Arc::clone(&locks),
            None,
        )
        .unwrap();
        session.set_term_grace(Duration::from_millis(40));

        session.acquire_target_locks().unwrap();
        session.remote_started = true;
        session.state = DirectJobState::Transferring;
        let _p1 = a.spawn_fake_proc("zt_cancel_disc");
        let _p2 = b.spawn_fake_proc("zt_cancel_disc");

        assert!(matches!(
            locks.try_acquire_remote("ops@b:22", "/data/dst/big.iso"),
            Err(SftpError::TargetBusy { .. })
        ));
        assert!(matches!(
            locks.try_acquire_remote("ops@b:22", "/data/dst"),
            Err(SftpError::TargetBusy { .. })
        ));

        b.disconnect();
        let st = session.cancel(a.as_ref(), b.as_ref()).await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        assert!(session.cancel_requested());
        assert!(session.locks_held());

        assert!(!session.state().can_retry());
        assert!(!session.state().can_switch_to_relay());
        assert!(!session.state().can_remove());
        assert!(!session.state().is_history());
        assert!(session.state().can_abandon_tracking());

        b.reconnect();
        b.put_dir(
            "/data/dst/.zeeterm-direct-tmp-zt_cancel_disc",
            0o700,
            "ops:ops",
            100,
        );
        let after_reconnect = session
            .handle_reconnected(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        assert_eq!(after_reconnect, DirectJobState::Cancelled);
        assert!(!a.has_live_task_proc("zt_cancel_disc"));
        assert!(!b.has_live_task_proc("zt_cancel_disc"));
        assert!(b
            .node("/data/dst/.zeeterm-direct-tmp-zt_cancel_disc")
            .is_none());
        assert!(a.rsync_invocations.lock().unwrap().is_empty());
        assert!(!session.locks_held());
        assert!(locks
            .try_acquire_remote("ops@b:22", "/data/dst/big.iso")
            .is_ok());
    }

    #[tokio::test]
    async fn retry_with_skip_existing_retransfers_modified_source_in_separate_pass() {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);

        a.put_file("/srv/src/dir/1_first.txt", b"v1-old", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2_second.txt", b"second-ok", 0o644, 10, 10);
        b.put_file("/data/dst/dir/pre.txt", b"keep-me", 0o644, 5, 5);
        a.put_file("/srv/src/dir/pre.txt", b"do-not-overwrite", 0o644, 10, 10);

        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "2_second.txt: read error".to_owned(),
        };

        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();
        let mut session = DirectCopySession::new(
            "zt_retry_ledger".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["dir".to_owned()],
                target_root: "/data/dst".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Skip,
                io_timeout_secs: 30,
            },
            locks,
            None,
        )
        .unwrap();
        session.set_term_grace(Duration::from_millis(20));

        let first = session
            .run(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        assert!(matches!(first, DirectJobState::NeedsAttention(_)));
        assert_eq!(
            b.node("/data/dst/dir/1_first.txt").unwrap().bytes,
            b"v1-old"
        );

        // 重试前改掉源上的 1_first.txt（大小与 mtime 均相同，仅 ctime 改变！）
        a.put_file("/srv/src/dir/1_first.txt", b"v2-NEW", 0o644, 10, 55);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        a.rsync_invocations.lock().unwrap().clear();

        let second = session
            .retry(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!(second, DirectJobState::Done);

        let cmds = a.rsync_invocations.lock().unwrap().clone();
        assert_eq!(cmds.len(), 2);
        assert!(!cmds[0].contains("--compare-dest"));
        assert!(cmds[1].contains("--ignore-times --compare-dest='/data/dst'"));
        assert_eq!(
            *a.last_files_from.lock().unwrap(),
            vec!["dir".to_owned(), "dir/1_first.txt".to_owned()]
        );

        assert_eq!(
            b.node("/data/dst/dir/1_first.txt").unwrap().bytes,
            b"v2-NEW"
        );
        assert_eq!(
            b.node("/data/dst/dir/2_second.txt").unwrap().bytes,
            b"second-ok"
        );
        assert_eq!(b.node("/data/dst/dir/pre.txt").unwrap().bytes, b"keep-me");
        let snap = session.snapshot();
        assert_eq!(
            snap.done_files, 2,
            "上一轮自己传好的文件加本轮新传文件应计为已完成"
        );
        assert_eq!(snap.skipped_files, 1, "只有原本就存在的 pre.txt 计为跳过");
    }

    #[tokio::test]
    async fn reconnect_stops_when_target_modified_or_file_became_dir_or_wrong_server_and_exit_0_size_growth_is_caught(
    ) {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);
        a.put_file("/srv/src/grow.log", b"initial", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::GrowSourceMidFlight {
            abs_source_file: "/srv/src/grow.log".to_owned(),
            extra_bytes: b"-appended-while-sending".to_vec(),
        };

        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();
        let mut s_grow = DirectCopySession::new(
            "zt_grow_check".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["grow.log".to_owned()],
                target_root: "/data/dst".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Overwrite,
                io_timeout_secs: 30,
            },
            Arc::clone(&locks),
            None,
        )
        .unwrap();
        s_grow.set_term_grace(Duration::from_millis(20));

        let grow_state = s_grow
            .run(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        match grow_state {
            DirectJobState::NeedsAttention(r) => {
                assert_eq!(r.key(), rk::DIRECT_VERIFY_MISMATCH);
            }
            other => panic!("退出码是 0 但大小不一致时绝不能算完成：{other:?}"),
        }
        assert!(
            s_grow
                .snapshot()
                .notes
                .iter()
                .any(|n| n.key() == rk::DIRECT_NOTE_SOURCE_CHANGED_MID_TRANSFER),
            "源文件在传输中途变化必须如实写进说明"
        );

        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 12,
            stderr: "connection lost".to_owned(),
        };
        a.put_file("/srv/src/f1.txt", b"111", 0o644, 10, 10);
        a.put_file("/srv/src/f2.txt", b"222", 0o644, 10, 10);
        b.put_file("/data/dst2/f1.txt", b"old", 0o644, 1, 1);
        b.put_file("/data/dst2/f2.txt", b"old2", 0o644, 1, 1);
        let mut s_chg = DirectCopySession::new(
            "zt_chg_check".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["f1.txt".to_owned(), "f2.txt".to_owned()],
                target_root: "/data/dst2".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Overwrite,
                io_timeout_secs: 30,
            },
            Arc::clone(&locks),
            None,
        )
        .unwrap();
        s_chg.set_term_grace(Duration::from_millis(20));
        let _ = s_chg
            .run(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;

        b.put_dir("/data/dst2/f2.txt", 0o755, "other:other", 500);
        s_chg.state = DirectJobState::StatusUnknown;
        let chg_res = s_chg
            .handle_reconnected(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        match chg_res {
            DirectJobState::NeedsAttention(r) => {
                assert_eq!(r.key(), rk::DIRECT_TYPE_CONFLICT);
            }
            other => panic!("expected type conflict stop, got {other:?}"),
        }

        let wrong_b = FakeExecHost::new("ops@b:22", "boot-wrong-machine");
        let wrong_a = FakeExecHost::new("ops@a:22", "boot-wrong-source");
        a.link_peer(&wrong_b);
        b.link_peer(&wrong_a);
        s_chg.state = DirectJobState::StatusUnknown;
        let wrong_res = s_chg
            .handle_reconnected(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        match wrong_res {
            DirectJobState::NeedsAttention(r) => {
                assert_eq!(r.key(), rk::DIRECT_IDENTITY_MISMATCH);
            }
            other => panic!("expected identity mismatch stop, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn crash_journal_cleans_only_own_stale_non_symlink_entries_and_ignores_unrecorded_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Arc::new(DirectCopyJournal::new(tmp.path().join("journal.json")));
        let b = FakeExecHost::new("ops@b:22", "boot-b");

        b.put_dir("/data/dst/.zeeterm-direct-tmp-zt_old1", 0o700, "ops:ops", 1);
        journal
            .record_started(JournalRecord {
                task_tag: "zt_old1".to_owned(),
                target_server_key: "ops@b:22".to_owned(),
                parent_dir: "/data/dst".to_owned(),
                temp_dir: "/data/dst/.zeeterm-direct-tmp-zt_old1".to_owned(),
                created_unix_secs: 1_000,
            })
            .unwrap();

        b.put_dir(
            "/data/dst/.zeeterm-direct-tmp-zt_other_pc",
            0o700,
            "ops:ops",
            1,
        );
        b.put_symlink("/data/dst/.zeeterm-direct-tmp-zt_sym", "/etc");
        journal
            .record_started(JournalRecord {
                task_tag: "zt_sym".to_owned(),
                target_server_key: "ops@b:22".to_owned(),
                parent_dir: "/data/dst".to_owned(),
                temp_dir: "/data/dst/.zeeterm-direct-tmp-zt_sym".to_owned(),
                created_unix_secs: 1_000,
            })
            .unwrap();

        let now = 1_000 + 8 * 24 * 3600;
        let cleaned = journal
            .cleanup_stale_for_dir(b.as_ref(), "/data/dst", now, &AtomicBool::new(false))
            .await;
        assert_eq!(cleaned, vec!["zt_old1".to_owned()]);
        assert!(b.node("/data/dst/.zeeterm-direct-tmp-zt_old1").is_none());
        assert!(b
            .node("/data/dst/.zeeterm-direct-tmp-zt_other_pc")
            .is_some());
        assert!(b.node("/data/dst/.zeeterm-direct-tmp-zt_sym").is_some());
    }

    #[tokio::test]
    async fn multi_level_subdirectories_share_one_absolute_temp_and_partial_dir_and_leave_no_nested_residue(
    ) {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);

        a.put_file(
            "/srv/src/root_tree/l1/l2/l3/deep.bin",
            b"deep-payload",
            0o644,
            10,
            10,
        );
        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();
        let mut session = DirectCopySession::new(
            "zt_multilevel".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["root_tree".to_owned()],
                target_root: "/data/dst".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Overwrite,
                io_timeout_secs: 30,
            },
            locks,
            None,
        )
        .unwrap();

        let state = session
            .run(
                &cache,
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        assert_eq!(state, DirectJobState::Done);
        assert_eq!(
            b.node("/data/dst/root_tree/l1/l2/l3/deep.bin")
                .unwrap()
                .bytes,
            b"deep-payload"
        );

        let cmd = &a.rsync_invocations.lock().unwrap()[0];
        assert!(cmd.contains("--partial-dir='/data/dst/.zeeterm-direct-tmp-zt_multilevel'"));
        assert!(cmd.contains("--temp-dir='/data/dst/.zeeterm-direct-tmp-zt_multilevel'"));

        let all_target_paths: Vec<String> = b.fs.lock().unwrap().keys().cloned().collect();
        assert!(
            !all_target_paths
                .iter()
                .any(|p| p.contains(".zeeterm-direct-tmp-")),
            "leftover temp paths: {all_target_paths:?}"
        );
    }

    // ---- P3 专项测试 ----

    #[tokio::test]
    async fn all_four_directory_conflict_choices_behave_as_specified_and_skip_dir_adds_zero_files()
    {
        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();

        // 1. 「跳过整个目录」：目标目录里绝不能多出任何新文件或子目录，rsync 根本不跑！
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            a.put_file("/srv/src/logs/existing.log", b"src-ver", 0o644, 10, 10);
            a.put_file("/srv/src/logs/brand_new.log", b"brand-new", 0o644, 10, 10);
            b.put_file("/data/dst/logs/existing.log", b"dst-orig", 0o644, 5, 5);

            let mut s = DirectCopySession::new(
                "zt_dir_skip".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["logs".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::NeedsPrompt,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();

            // 第一次进入：发现顶层同名目录，暂停在 NeedsAttention 并填充 pending_top_conflicts
            let st1 = s
                .run(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await;
            assert!(matches!(st1, DirectJobState::NeedsAttention(_)));
            assert_eq!(s.pending_top_conflicts().len(), 1);
            assert!(s.pending_top_conflicts()[0].is_dir);

            // 用户选择「跳过整个目录」
            s.set_top_decision(
                "logs",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::SkipDir),
            );
            let st2 = s
                .retry(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await
                .unwrap();
            assert_eq!(st2, DirectJobState::Skipped);
            assert!(a.rsync_invocations.lock().unwrap().is_empty());
            assert!(
                b.node("/data/dst/logs/brand_new.log").is_none(),
                "跳过整个目录时目标里绝不能多出任何新文件"
            );
            assert_eq!(
                b.node("/data/dst/logs/existing.log").unwrap().bytes,
                b"dst-orig"
            );
        }

        // 2. 「合并，同名文件跳过」：只补传目标没有的，同名保留原样，目标多出来的文件也不删
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            a.put_file("/srv/src/logs/same.log", b"from-src", 0o644, 10, 10);
            a.put_file("/srv/src/logs/missing.log", b"added", 0o644, 10, 10);
            b.put_file("/data/dst/logs/same.log", b"keep-dst", 0o644, 10, 10);
            b.put_file("/data/dst/logs/extra_only_on_dst.log", b"stay", 0o644, 5, 5);

            let mut s = DirectCopySession::new(
                "zt_dir_merge_skip".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["logs".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::NeedsPrompt,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();
            s.set_top_decision(
                "logs",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
            );
            let st = s
                .run(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await;
            assert_eq!(st, DirectJobState::Done);
            assert_eq!(
                b.node("/data/dst/logs/same.log").unwrap().bytes,
                b"keep-dst"
            );
            assert_eq!(
                b.node("/data/dst/logs/missing.log").unwrap().bytes,
                b"added"
            );
            assert_eq!(
                b.node("/data/dst/logs/extra_only_on_dst.log")
                    .unwrap()
                    .bytes,
                b"stay"
            );
        }

        // 3. 「合并，同名文件覆盖」：即使大小和 mtime 完全相同也因 --ignore-times 被替换，目标多出的文件仍保留
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            a.put_file("/srv/src/logs/same.log", b"NEW-DATA", 0o644, 10, 10);
            b.put_file("/data/dst/logs/same.log", b"OLD-DATA", 0o644, 10, 10); // 同长度同 mtime！
            b.put_file("/data/dst/logs/extra.log", b"stay", 0o644, 5, 5);

            let mut s = DirectCopySession::new(
                "zt_dir_merge_ovw".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["logs".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::NeedsPrompt,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();
            s.set_top_decision(
                "logs",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
            );
            let st = s
                .run(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await;
            assert_eq!(st, DirectJobState::Done);
            assert_eq!(
                b.node("/data/dst/logs/same.log").unwrap().bytes,
                b"NEW-DATA"
            );
            assert_eq!(b.node("/data/dst/logs/extra.log").unwrap().bytes, b"stay");
        }

        // 4. 「改名」：若别人抢先建了改名后的目录必须停下；若是本任务自己建的，重试时允许继续往里写！
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            a.put_file("/srv/src/logs/f1.log", b"one", 0o644, 10, 10);
            a.put_file("/srv/src/logs/f2.log", b"two", 0o644, 10, 10);
            b.put_file("/data/dst/logs/orig.log", b"untouched", 0o644, 5, 5);

            // 模拟别人抢先建了 /data/dst/logs_2
            *b.race_mkdir_target.lock().unwrap() = Some("/data/dst/logs_2".to_owned());

            let mut s = DirectCopySession::new(
                "zt_dir_rename".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["logs".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::NeedsPrompt,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();
            s.set_top_decision(
                "logs",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(
                    "logs_2".to_owned(),
                )),
            );
            let raced = s
                .run(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await;
            match raced {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
                }
                other => panic!("expected exclusive mkdir stop, got {other:?}"),
            }
            assert!(
                b.node("/data/dst/logs_2/f1.log").is_none(),
                "别人抢先建的目录绝不能合并写进去"
            );

            // 用户重新改名为 logs_3；第一轮建好 logs_3 后中途失败在 f2.log，第二轮重试识别出 logs_3 是本任务建的，顺利完成！
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
                exit_code: 23,
                stderr: "f2.log interrupted".to_owned(),
            };
            s.set_top_decision(
                "logs",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(
                    "logs_3".to_owned(),
                )),
            );
            let mid_fail = s
                .retry(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await
                .unwrap();
            assert!(matches!(mid_fail, DirectJobState::NeedsAttention(_)));

            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
            let retry_ok = s
                .retry(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await
                .unwrap();
            assert_eq!(retry_ok, DirectJobState::Done);
            assert_eq!(b.node("/data/dst/logs_3/f1.log").unwrap().bytes, b"one");
            assert_eq!(b.node("/data/dst/logs_3/f2.log").unwrap().bytes, b"two");
            assert_eq!(
                b.node("/data/dst/logs/orig.log").unwrap().bytes,
                b"untouched"
            );
        }
    }

    #[tokio::test]
    async fn exclusive_file_landing_type_conflict_self_copy_and_10k_streaming_verification_work() {
        let locks = Arc::new(TargetLocks::default());
        let cache = DirectRouteCache::new();

        // 1. 顶层改名文件在落位前被别人抢先创建同名文件：独占 ln 失败停下，绝不覆盖别人的文件！
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            a.put_file("/srv/src/app.bin", b"our-new-app", 0o755, 10, 10);
            b.put_file("/data/dst/app.bin", b"orig-app", 0o755, 5, 5);
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
                abs_target_file: "/data/dst/app_copy.bin".to_owned(),
                raced_bytes: b"third-party-raced".to_vec(),
            };

            let mut s = DirectCopySession::new(
                "zt_file_race".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["app.bin".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::NeedsPrompt,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();
            s.set_top_decision(
                "app.bin",
                DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(
                    "app_copy.bin".to_owned(),
                )),
            );
            let st = s
                .run(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await;
            match st {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
                }
                other => panic!("expected exclusive file taken stop, got {other:?}"),
            }
            assert_eq!(
                b.node("/data/dst/app_copy.bin").unwrap().bytes,
                b"third-party-raced",
                "抢先出现的文件绝不能被覆盖"
            );
        }

        // 2. 类型冲突（源是文件、目标是目录）：直接报 DIRECT_TYPE_CONFLICT，不删用户的目录
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            a.put_file("/srv/src/config", b"file-body", 0o644, 10, 10);
            b.put_file("/data/dst/config/keep.yaml", b"inside-dir", 0o644, 5, 5);

            let mut s = DirectCopySession::new(
                "zt_type_clash".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["config".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::Overwrite,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();
            let st = s
                .run(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await;
            match st {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_TYPE_CONFLICT);
                }
                other => panic!("expected type conflict, got {other:?}"),
            }
            assert_eq!(
                b.node("/data/dst/config/keep.yaml").unwrap().bytes,
                b"inside-dir"
            );
        }

        // 3. 上万个小文件（10,500 个，NUL 流 > 450 KiB）流式扫描 + 进度回调 + 收尾数量与大小核对（文案绝不写内容已校验）
        {
            let a = FakeExecHost::new("ops@a:22", "boot-a");
            let b = FakeExecHost::new("ops@b:22", "boot-b");
            a.link_peer(&b);
            b.link_peer(&a);
            for i in 0..10_500usize {
                let path = format!("/srv/src/massive/b{:02}/file_{i:05}.dat", i % 50);
                a.put_file(&path, b"0123456789", 0o644, 10, 10);
            }

            let scan_callbacks = AtomicU32::new(0);
            let mut s = DirectCopySession::new(
                "zt_10k_stream".to_owned(),
                "ops@b:22".to_owned(),
                DirectTransferInput {
                    source_root: "/srv/src".to_owned(),
                    top_entries: vec!["massive".to_owned()],
                    target_root: "/data/dst".to_owned(),
                    preserve: RsyncPreserveOptions::default(),
                    existing_policy: ExistingFilePolicy::Overwrite,
                    io_timeout_secs: 30,
                },
                Arc::clone(&locks),
                None,
            )
            .unwrap();
            let st = s
                .run_with_scan_progress(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    Some(&|_prog| {
                        scan_callbacks.fetch_add(1, Ordering::Relaxed);
                    }),
                    &|_| {},
                )
                .await;
            assert_eq!(st, DirectJobState::Done);
            assert!(
                scan_callbacks.load(Ordering::Relaxed) >= 40,
                "10500 个文件必须分批多次触发扫描与核对进度回调"
            );
            let snap = s.snapshot();
            assert_eq!(snap.done_files, 10_500);
            assert_eq!(snap.done_bytes, 105_000);
            let summary = snap.verified_summary.expect("verified summary");
            assert!(summary.zh().contains("10500") && summary.zh().contains("103 KB"));
            assert!(!summary.zh().contains("内容已校验"));
        }
    }

    #[tokio::test]
    async fn review_extra_created_directory_does_not_own_future_files() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/folder/later", b"new", 0o644, 10, 10);
        let mut s = review_session("rev_created", &["folder"], RsyncPreserveOptions::default());
        assert_eq!(
            run_then_drop(&mut s, &a, &b, &[], true, false).await,
            DirectJobState::StatusUnknown
        );
        assert!(b.node("/data/dst/folder").is_some());
        assert!(b.node("/data/dst/folder/later").is_none());
        b.put_file("/data/dst/folder/later", b"external", 0o644, 50, 50);
        let status = review_reconnect(&mut s, &a, &b).await;
        let intact = b.node("/data/dst/folder/later").unwrap().bytes == b"external";
        eprintln!("K1 state={status:?}, external_intact={intact}");
        assert!(intact && matches!(status, DirectJobState::NeedsAttention(_)));
    }

    #[tokio::test]
    async fn review_extra_first_prompt_must_bind_to_displayed_target() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/item", b"new", 0o644, 10, 10);
        b.put_file("/data/dst/item", b"old", 0o644, 5, 5);
        let mut s = review_session("rev_first", &["item"], RsyncPreserveOptions::default());
        let cache = DirectRouteCache::new();
        let (ea, eb) = (
            ep("source", "source.invalid"),
            ep("target", "target.invalid"),
        );
        let _ = s.run(&cache, &*a, &ea, &*b, &eb, &|_| {}).await;
        assert_eq!(s.pending_top_conflicts()[0].target_size, Some(3));
        b.put_file("/data/dst/item", b"external", 0o644, 50, 50);
        s.set_top_decision(
            "item",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Overwrite),
        );
        let status = s.run(&cache, &*a, &ea, &*b, &eb, &|_| {}).await;
        let intact = b.node("/data/dst/item").unwrap().bytes == b"external";
        eprintln!("K2 state={status:?}, external_intact={intact}");
        assert!(intact && matches!(status, DirectJobState::NeedsAttention(_)));
    }

    #[tokio::test]
    async fn review_extra_source_deleted_during_verification_requires_notice() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/item", b"new", 0o644, 10, 10);
        let mut s = review_session("rev_ver", &["item"], RsyncPreserveOptions::default());
        let cache = DirectRouteCache::new();
        let (ea, eb) = (
            ep("source", "source.invalid"),
            ep("target", "target.invalid"),
        );
        let cb = |snap: DirectJobSnapshot| {
            if snap.state == DirectJobState::Verifying {
                a.fs.lock().unwrap().remove("/srv/src/item");
            }
        };
        let status = s
            .run_with_callbacks(&cache, &*a, &ea, &*b, &eb, None, Some(&cb), &|_| {})
            .await;
        assert!(a.node("/srv/src/item").is_none());
        let notes = s.snapshot().notes.len();
        eprintln!("K3 state={status:?}, notes={notes}");
        assert_eq!(status, DirectJobState::Done);
        assert!(s
            .snapshot()
            .notes
            .iter()
            .any(|n| n.key() == rk::DIRECT_NOTE_SOURCE_GONE_AT_VERIFY));
    }

    /// K3：核对时源路径变成了别的类型，单独一句提示。
    #[tokio::test]
    async fn k3_source_type_changed_during_verification_has_its_own_notice() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/item", b"new", 0o644, 10, 10);
        let mut s = review_session("zt_k3_type", &["item"], RsyncPreserveOptions::default());
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let cb = |snap: DirectJobSnapshot| {
            if snap.state == DirectJobState::Verifying {
                a.fs.lock().unwrap().remove("/srv/src/item");
                a.put_dir("/srv/src/item", 0o755, "ops:ops", 20);
            }
        };
        let status = s
            .run_with_callbacks(
                &DirectRouteCache::new(),
                &*a,
                &ea,
                &*b,
                &eb,
                None,
                Some(&cb),
                &|_| {},
            )
            .await;
        assert_eq!(status, DirectJobState::Done);
        let keys: Vec<_> = s.snapshot().notes.iter().map(Reason::key).collect();
        assert!(keys.contains(&rk::DIRECT_NOTE_SOURCE_NOT_FILE_AT_VERIFY));
        assert!(!keys.contains(&rk::DIRECT_NOTE_SOURCE_GONE_AT_VERIFY));
    }

    fn attention_key(state: &DirectJobState) -> &str {
        match state {
            DirectJobState::NeedsAttention(reason) => reason.key(),
            other => panic!("应当停在「需要处理」，实际: {other:?}"),
        }
    }

    async fn run_watching(
        s: &mut DirectCopySession,
        a: &Arc<FakeExecHost>,
        b: &Arc<FakeExecHost>,
        on_state: &(dyn Fn(DirectJobSnapshot) + Send + Sync),
    ) -> DirectJobState {
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        s.run_with_callbacks(
            &DirectRouteCache::new(),
            a.as_ref(),
            &ea,
            b.as_ref(),
            &eb,
            None,
            Some(on_state),
            &|_| {},
        )
        .await
    }

    /// 断线期间目标上冒出来的文件，大小、内容、修改时间都和源一样也不算我们传的，一律问。
    #[tokio::test]
    async fn j1_look_alike_file_after_a_drop_is_never_ours() {
        for (preserve_mtime, landed_mtime) in [(true, 10), (true, 11), (false, 10)] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
            let preserve = RsyncPreserveOptions {
                preserve_mtime,
                preserve_permissions: false,
            };
            let mut s = review_session("zt_j1_lost", &["dir"], preserve);
            assert_eq!(
                run_then_drop(&mut s, &a, &b, &[], true, false).await,
                DirectJobState::StatusUnknown
            );
            b.put_file("/data/dst/dir/1.txt", b"one", 0o644, landed_mtime, 300);
            let st = review_reconnect(&mut s, &a, &b).await;
            assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
            assert_eq!(
                s.pending_top_conflicts()[0].changed_files,
                vec!["dir/1.txt".to_owned()]
            );
        }
    }

    /// 源在传的时候变大（传完才变 / 传的过程中就变）：核对不一致；目标没动时重试自动按新源传完，
    /// 目标又被别人改过就问。
    #[tokio::test]
    async fn j1_source_growing_during_transfer_retries_unless_target_changed() {
        for top in ["f.bin", "dir"] {
            for while_sending in [false, true] {
                for target_edited in [false, true] {
                    let case = format!("{top} 传输中={while_sending} 目标被改={target_edited}");
                    let rel = if top == "dir" { "dir/f.bin" } else { top };
                    let (src, dst) = (format!("/srv/src/{rel}"), format!("/data/dst/{rel}"));
                    let (a, b) = review_pair();
                    a.put_file(&src, b"v1", 0o644, 10, 10);
                    *a.rsync_behavior.lock().unwrap() = if while_sending {
                        RsyncBehavior::GrowSourceWhileSending {
                            abs_source_file: src.clone(),
                            extra_bytes: b"++".to_vec(),
                        }
                    } else {
                        RsyncBehavior::GrowSourceMidFlight {
                            abs_source_file: src.clone(),
                            extra_bytes: b"++".to_vec(),
                        }
                    };
                    let mut s =
                        review_session("zt_j1_grow", &[top], RsyncPreserveOptions::default());
                    let st = run_watching(&mut s, &a, &b, &|_| {}).await;
                    assert_eq!(attention_key(&st), rk::DIRECT_VERIFY_MISMATCH, "{case}");
                    *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
                    if target_edited {
                        b.put_file(&dst, b"someone else", 0o644, 900, 900);
                    }
                    let st = review_retry(&mut s, &a, &b).await;
                    if target_edited {
                        assert_eq!(
                            attention_key(&st),
                            rk::DIRECT_RECONNECT_TARGET_CHANGED,
                            "{case}"
                        );
                        assert_eq!(b.node(&dst).unwrap().bytes, b"someone else", "{case}");
                    } else {
                        assert_eq!(st, DirectJobState::Done, "{case}");
                        assert_eq!(b.node(&dst).unwrap().bytes, a.node(&src).unwrap().bytes);
                    }
                }
            }
        }
    }

    /// 之前就完成的文件在本轮传输期间被改过：不能拿新快照盖掉旧记录、报完成。
    #[tokio::test]
    async fn verify_does_not_adopt_a_changed_previously_completed_file() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "boom".to_owned(),
        };
        let mut s = review_session("zt_done_edit", &["dir"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        assert!(s.ledger().get("dir/1.txt").is_some());
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Transferring {
                b.put_file("/data/dst/dir/1.txt", b"XXX", 0o644, 900, 900);
            }
        })
        .await;
        assert_eq!(attention_key(&st), rk::DIRECT_VERIFY_MISMATCH);
        let st = review_retry(&mut s, &a, &b).await;
        assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
        assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"XXX");
    }

    /// 传的时候源在变：落位成功也不能记完成（这时断线，不能被算进已完成）。
    #[tokio::test]
    async fn landed_file_from_a_growing_source_is_not_recorded_as_complete() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/f.bin", b"v1", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::GrowSourceWhileSending {
            abs_source_file: "/srv/src/f.bin".to_owned(),
            extra_bytes: b"++".to_vec(),
        };
        let mut s = review_session("zt_link_grow", &["f.bin"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Verifying {
                b.disconnect();
                a.disconnect();
            }
        })
        .await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        assert!(s.ledger().get("f.bin").is_none());
        assert!(s.ledger().own_version("f.bin").is_some());
    }

    /// 落位时已经记过完成的文件，断线后补记录不能用新快照盖掉旧记录。
    #[tokio::test]
    async fn harvest_keeps_the_record_written_when_the_file_landed() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/f.txt", b"mine", 0o644, 10, 10);
        let mut s = review_session("zt_link_rec", &["f.txt"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Verifying {
                b.put_file("/data/dst/f.txt", b"MINE", 0o644, 900, 900);
                b.disconnect();
                a.disconnect();
            }
        })
        .await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        let st = review_reconnect(&mut s, &a, &b).await;
        assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
        assert_eq!(b.node("/data/dst/f.txt").unwrap().bytes, b"MINE");
    }

    /// K2：选「合并覆盖」后，弹窗之后目标里的文件被改、或冒出新文件，都要停下重问；
    /// 再选一次能传完；什么都没变则直接传完。提示里不带内部分类名。
    #[tokio::test]
    async fn k2_merge_overwrite_is_bound_to_what_the_prompt_showed() {
        for changed in [None, Some("dir/old.txt"), Some("dir/add.txt")] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/old.txt", b"new-old", 0o644, 10, 10);
            a.put_file("/srv/src/dir/add.txt", b"new-add", 0o644, 10, 10);
            b.put_file("/data/dst/dir/old.txt", b"orig", 0o644, 5, 5);
            let mut s = review_session("zt_k2", &["dir"], RsyncPreserveOptions::default());
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert!(matches!(st, DirectJobState::NeedsAttention(_)));
            if let Some(rel) = changed {
                b.put_file(&format!("/data/dst/{rel}"), b"external", 0o644, 50, 50);
            }
            let overwrite = DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite);
            s.set_top_decision("dir", overwrite.clone());
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            if let Some(rel) = changed {
                assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
                assert_eq!(
                    b.node(&format!("/data/dst/{rel}")).unwrap().bytes,
                    b"external"
                );
                assert_eq!(
                    s.pending_top_conflicts()[0].changed_files,
                    vec![rel.to_owned()]
                );
                let DirectJobState::NeedsAttention(reason) = &st else {
                    unreachable!()
                };
                let shown = reason.zh();
                assert!(shown.contains(rel), "{shown}");
                assert!(
                    !shown.contains("Appeared") && !shown.contains("Modified"),
                    "{shown}"
                );
                s.set_top_decision("dir", overwrite);
                assert_eq!(
                    run_watching(&mut s, &a, &b, &|_| {}).await,
                    DirectJobState::Done
                );
            } else {
                assert_eq!(st, DirectJobState::Done);
            }
            assert_eq!(b.node("/data/dst/dir/old.txt").unwrap().bytes, b"new-old");
            assert_eq!(b.node("/data/dst/dir/add.txt").unwrap().bytes, b"new-add");
        }
    }

    /// K4：两个条目落到同一个名字上，写任何东西之前停下；重试后再填同一个名字仍然停下。
    #[tokio::test]
    async fn k4_same_target_name_stops_before_writing_even_when_answered_again() {
        // (顶层条目, 源文件, 改名的条目, 撞上的名字)
        type Case = (
            [&'static str; 2],
            [&'static str; 2],
            &'static [&'static str],
            &'static str,
        );
        let cases: [Case; 3] = [
            (
                ["one", "two"],
                ["one/shared", "two/shared"],
                &["one", "two"],
                "same",
            ),
            (
                ["one.txt", "two.txt"],
                ["one.txt", "two.txt"],
                &["one.txt", "two.txt"],
                "same.txt",
            ),
            (
                ["one", "two"],
                ["one/shared", "two/shared"],
                &["two"],
                "one",
            ),
        ];
        for (tops, files, renamed, name) in cases {
            let (a, b) = review_pair();
            b.put_dir("/data/dst", 0o755, "ops:ops", 5);
            for (file, body) in files.iter().zip([b"111", b"222"]) {
                a.put_file(&format!("/srv/src/{file}"), body, 0o644, 10, 10);
            }
            let mut s = review_session("zt_k4", &tops, RsyncPreserveOptions::default());
            let rename = |top: &str, to: &str| {
                if top.ends_with(".txt") {
                    DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(to.into()))
                } else {
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(to.into()))
                }
            };
            for top in renamed {
                s.set_top_decision(*top, rename(top, name));
            }
            let mut again = String::new();
            for round in 0..2 {
                let st = run_watching(&mut s, &a, &b, &|_| {}).await;
                assert_eq!(
                    attention_key(&st),
                    rk::DIRECT_RENAME_DUPLICATE,
                    "{name} 第 {round} 次"
                );
                assert!(a.rsync_invocations.lock().unwrap().is_empty());
                assert_eq!(s.pending_top_conflicts().len(), 1);
                let prompt = s.pending_top_conflicts()[0].clone();
                assert!(prompt.renamed_target);
                assert_ne!(prompt.suggested_new_name, name);
                again = prompt.suggested_new_name;
                // 第一轮照旧填同一个名字
                s.set_top_decision(prompt.top_name.clone(), rename(&prompt.top_name, name));
            }
            let asked = renamed[renamed.len() - 1];
            s.set_top_decision(asked, rename(asked, &again));
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert_eq!(st, DirectJobState::Done, "{name}");
            let copied =
                b.fs.lock()
                    .unwrap()
                    .iter()
                    .filter(|(path, node)| {
                        path.starts_with("/data/dst/") && node.kind == EntryKindTag::File
                    })
                    .count();
            assert_eq!(copied, 2, "两个条目的内容必须分开存放");
        }
    }

    /// 改名后重新弹出的面板显示的是新名字：那上面的覆盖 / 合并不能套到原名上，
    /// 再填一次同一个新名字也不等于授权覆盖里面被改过的文件。
    #[tokio::test]
    async fn renamed_destination_prompt_never_authorises_an_overwrite() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
        b.put_file("/data/dst/dir/1.txt", b"KEEP", 0o644, 5, 5);
        let rename =
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename("dir-copy".into()));
        let mut s = review_session("zt_renamed", &["dir"], RsyncPreserveOptions::default());
        s.set_top_decision("dir", rename.clone());
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "boom".to_owned(),
        };
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        b.put_file("/data/dst/dir-copy/1.txt", b"edited", 0o644, 900, 900);
        for answer in [
            None,
            Some(DirectTopConflictDecision::Dir(
                DirectDirConflictChoice::MergeOverwrite,
            )),
            Some(rename),
        ] {
            if let Some(answer) = answer {
                s.set_top_decision("dir", answer);
            }
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
            let prompt = &s.pending_top_conflicts()[0];
            assert!(prompt.renamed_target);
            assert_eq!(prompt.target_path, "/data/dst/dir-copy");
            assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"KEEP");
            assert_eq!(b.node("/data/dst/dir-copy/1.txt").unwrap().bytes, b"edited");
            assert!(b.node("/data/dst/dir/2.txt").is_none());
        }
    }

    /// 改名后的落位名被别人抢占：改名决定保留，重试仍然问新名字，绝不落回原名。
    #[tokio::test]
    async fn taken_rename_target_keeps_the_rename_choice() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/a.txt", b"mine", 0o644, 10, 10);
        b.put_dir("/data/dst", 0o755, "ops:ops", 5);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
            abs_target_file: "/data/dst/b.txt".to_owned(),
            raced_bytes: b"other".to_vec(),
        };
        let mut s = review_session("zt_taken", &["a.txt"], RsyncPreserveOptions::default());
        s.set_top_decision(
            "a.txt",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Rename("b.txt".into())),
        );
        for round in 0..2 {
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert!(matches!(st, DirectJobState::NeedsAttention(_)), "{round}");
            let prompt = &s.pending_top_conflicts()[0];
            assert!(prompt.renamed_target);
            assert_eq!(prompt.target_path, "/data/dst/b.txt");
            assert!(b.node("/data/dst/a.txt").is_none(), "落回了原名");
            assert_eq!(b.node("/data/dst/b.txt").unwrap().bytes, b"other");
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        }
    }

    /// J3：上一轮没确认停掉、这次确认了，要先把上一轮传好的记下来再往下走。
    #[tokio::test]
    async fn j3_late_stop_confirmation_records_the_previous_attempt_first() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "boom".to_owned(),
        };
        b.refuse_stop_task.store(true, Ordering::SeqCst);
        let mut s = review_session("zt_j3_late", &["dir"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert_eq!(attention_key(&st), rk::DIRECT_PROCESS_STOP_UNCONFIRMED);
        b.refuse_stop_task.store(false, Ordering::SeqCst);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        assert_eq!(
            run_watching(&mut s, &a, &b, &|_| {}).await,
            DirectJobState::Done
        );
    }

    /// J3：覆盖前一刻发现目标被改、同时确认不了旧进程停没停，不能放锁。
    #[tokio::test]
    async fn j3_overwrite_recheck_keeps_locks_while_stop_is_unconfirmed() {
        // true：源更新后的单独重传；false：用户选覆盖后的批次前核对
        for source_updated in [true, false] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
            let mut s = review_session("zt_j3_site", &["dir"], RsyncPreserveOptions::default());
            if source_updated {
                *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
                    exit_code: 23,
                    stderr: "boom".to_owned(),
                };
            } else {
                b.put_file("/data/dst/dir/1.txt", b"orig", 0o644, 5, 5);
            }
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert!(matches!(st, DirectJobState::NeedsAttention(_)));
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
            if source_updated {
                a.put_file("/srv/src/dir/1.txt", b"one-v2", 0o644, 20, 20);
            } else {
                s.set_top_decision(
                    "dir",
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
                );
            }
            let st = run_watching(&mut s, &a, &b, &|snap| {
                if snap.state == DirectJobState::Transferring {
                    b.put_file("/data/dst/dir/1.txt", b"external", 0o644, 900, 900);
                    b.refuse_stop_task.store(true, Ordering::SeqCst);
                }
            })
            .await;
            assert_eq!(
                attention_key(&st),
                rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                "源更新={source_updated}"
            );
            assert!(s.locks_held() && s.process_stop_unconfirmed());
            assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"external");
        }
    }

    /// 传输中的文件数按整个任务累加（早已完成的 + 每趟 rsync 的 `xfr#`），不倒退、不超过总数；
    /// 进入核对时显示已传的数量。
    #[tokio::test]
    async fn file_count_accumulates_across_passes_and_shows_while_verifying() {
        for progress_lines in [true, false] {
            let (a, b) = review_pair();
            if !progress_lines {
                *a.rsync_behavior.lock().unwrap() = RsyncBehavior::NoProgressLines;
            }
            a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
            a.put_file("/srv/src/top.txt", b"top", 0o644, 10, 10);
            b.put_dir("/data/dst", 0o755, "ops:ops", 5);
            let mut s = review_session(
                "zt_count",
                &["dir", "top.txt"],
                RsyncPreserveOptions::default(),
            );
            s.stage_limits.files = 2;
            let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
            let frames = Mutex::new(Vec::new());
            let verifying = Mutex::new(None);
            let st = s
                .run_with_callbacks(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    None,
                    Some(&|snap: DirectJobSnapshot| {
                        if snap.state == DirectJobState::Verifying {
                            *verifying.lock().unwrap() = Some((snap.done_files, snap.total_files));
                        }
                    }),
                    &|frame: ProgressFrame| frames.lock().unwrap().extend(frame.xfr_done),
                )
                .await;
            assert_eq!(st, DirectJobState::Done);
            let expected: &[u64] = if progress_lines { &[2, 3] } else { &[] };
            assert_eq!(*frames.lock().unwrap(), expected);
            assert_eq!(*verifying.lock().unwrap(), Some((3, 3)));
        }
    }

    /// 停在「需要处理」时不能把只在进度里报过、没落位的文件算成完成。
    #[tokio::test]
    async fn file_count_after_a_failed_landing_only_counts_landed_files() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/f.txt", b"mine", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
            abs_target_file: "/data/dst/f.txt".to_owned(),
            raced_bytes: b"other".to_vec(),
        };
        let mut s = review_session("zt_count_fail", &["f.txt"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        assert_eq!(s.snapshot().done_files, 0);
    }

    /// J5：连接没断但开不了传输通道，是失败而不是断线，不能停在「状态未知」。
    #[tokio::test]
    async fn j5_channel_failure_while_connected_is_a_failure_not_a_disconnect() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/f.txt", b"mine", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::StreamChannelFails;
        let mut s = review_session("zt_j5_chan", &["f.txt"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert_eq!(attention_key(&st), rk::DIRECT_TRANSFER_CHANNEL_FAILED);
        assert!(!s.locks_held());
    }

    #[tokio::test]
    async fn review_extra_two_top_dirs_same_rename_must_not_merge() {
        let (a, b) = review_pair();
        for (name, body) in [("one", b"111"), ("two", b"222")] {
            a.put_file(&format!("/srv/src/{name}/shared"), body, 0o644, 10, 10);
            b.put_dir(&format!("/data/dst/{name}"), 0o755, "existing", 5);
        }
        let mut s = review_session("rev_dup", &["one", "two"], RsyncPreserveOptions::default());
        for name in ["one", "two"] {
            s.set_top_decision(
                name,
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename("same".into())),
            );
        }
        let cache = DirectRouteCache::new();
        let (ea, eb) = (
            ep("source", "source.invalid"),
            ep("target", "target.invalid"),
        );
        let status = s.run(&cache, &*a, &ea, &*b, &eb, &|_| {}).await;
        let writes = a.rsync_invocations.lock().unwrap().len();
        eprintln!(
            "K4 state={status:?}, writes={writes}, verified_files={}",
            s.snapshot().done_files
        );
        assert!(status != DirectJobState::Done && writes == 0);
    }

    // ---- U80 审核复现与回归 ----

    // ---- U80 三审复现 ----

    #[tokio::test]
    async fn review3_l1_offline_equal_size_file_is_not_ours() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/item", b"MINE", 0o644, 10, 10);
        let mut s = review_session("zt_l1", &["dir"], RsyncPreserveOptions::default());
        assert_eq!(
            run_then_drop(&mut s, &a, &b, &[], true, false).await,
            DirectJobState::StatusUnknown
        );
        assert!(b.node("/data/dst/dir/item").is_none());
        b.put_file("/data/dst/dir/item", b"THEM", 0o644, 555, 556);
        a.put_file("/srv/src/dir/item", b"new source", 0o644, 777, 778);
        let st = review_reconnect(&mut s, &a, &b).await;
        let intact = b.node("/data/dst/dir/item").unwrap().bytes == b"THEM";
        assert!(intact && matches!(st, DirectJobState::NeedsAttention(_)));
    }

    #[tokio::test]
    async fn review3_l2_skip_existing_never_claims_an_unreported_same_mtime_file() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/item", b"MINE", 0o644, 10, 10);
        b.put_dir("/data/dst/dir", 0o755, "owner", 5);
        let mut s = review_session(
            "zt_l2",
            &["dir"],
            RsyncPreserveOptions {
                preserve_mtime: true,
                preserve_permissions: false,
            },
        );
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
        );
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Transferring {
                b.put_file("/data/dst/dir/item", b"THEM", 0o644, 10, 556);
            }
        })
        .await;
        assert_eq!(b.node("/data/dst/dir/item").unwrap().bytes, b"THEM");
        let claimed = s.ledger().get("dir/item").is_some();
        eprintln!(
            "L2 state={st:?}, claimed={claimed}, done_files={}",
            s.snapshot().done_files
        );
        assert!(!claimed && s.snapshot().done_files == 0);
        assert_eq!(st, DirectJobState::Done);
        assert_eq!(s.snapshot().skipped_files, 1);
    }

    #[tokio::test]
    async fn review3_l3_landed_target_changed_before_verification() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/item", b"MINE", 0o644, 10, 10);
        let mut s = review_session("zt_l3", &["item"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Verifying {
                assert_eq!(b.node("/data/dst/item").unwrap().bytes, b"MINE");
                b.put_file("/data/dst/item", b"THEM", 0o644, 555, 556);
            }
        })
        .await;
        let dst = s.ledger().get("item").map(|r| r.target.ctime_sec);
        assert!(matches!(st, DirectJobState::NeedsAttention(_)) && dst != Some(556));
    }

    #[tokio::test]
    async fn review3_l4_skip_file_survives_target_disappearing() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/item", b"MINE", 0o644, 10, 10);
        b.put_file("/data/dst/item", b"old", 0o644, 5, 5);
        let mut s = review_session("zt_l4", &["item"], RsyncPreserveOptions::default());
        assert!(matches!(
            run_watching(&mut s, &a, &b, &|_| {}).await,
            DirectJobState::NeedsAttention(_)
        ));
        b.fs.lock().unwrap().remove("/data/dst/item");
        s.set_top_decision(
            "item",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Skip),
        );
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert_eq!(st, DirectJobState::Skipped);
        assert_eq!(s.snapshot().skipped_files, 1);
        let written = b.node("/data/dst/item").is_some();
        assert!(!written);
    }

    #[tokio::test]
    async fn review3_l4_skip_directory_survives_target_disappearing() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/item", b"MINE", 0o644, 10, 10);
        b.put_dir("/data/dst/dir", 0o755, "owner", 5);
        let mut s = review_session("zt_l4d", &["dir"], RsyncPreserveOptions::default());
        assert!(matches!(
            run_watching(&mut s, &a, &b, &|_| {}).await,
            DirectJobState::NeedsAttention(_)
        ));
        b.fs.lock().unwrap().remove("/data/dst/dir");
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::SkipDir),
        );
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert_eq!(st, DirectJobState::Skipped);
        assert_eq!(s.snapshot().skipped_files, 1);
        let written = b.node("/data/dst/dir/item").is_some();
        assert!(!written);
    }

    #[tokio::test]
    async fn review3_l5_new_folder_does_not_authorize_overwriting_a_late_file() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/item", b"MINE", 0o644, 10, 10);
        let mut s = review_session("zt_l5", &["dir"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Transferring {
                assert!(b.node("/data/dst/dir").is_some());
                b.put_file("/data/dst/dir/item", b"external", 0o644, 555, 556);
            }
        })
        .await;
        let intact = b.node("/data/dst/dir/item").unwrap().bytes == b"external";
        assert!(intact && matches!(st, DirectJobState::NeedsAttention(_)));
        assert_eq!(
            s.pending_top_conflicts()[0].changed_files,
            vec!["dir/item".to_owned()]
        );
    }

    #[tokio::test]
    async fn review3_l3_changed_landing_is_never_owned_on_retry() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/item", b"MINE", 0o644, 10, 10);
        let mut s = review_session("zt_l3b", &["item"], RsyncPreserveOptions::default());
        let st = run_watching(&mut s, &a, &b, &|snap| {
            if snap.state == DirectJobState::Verifying {
                assert_eq!(b.node("/data/dst/item").unwrap().bytes, b"MINE");
                b.put_file("/data/dst/item", b"external", 0o644, 555, 556);
            }
        })
        .await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        assert!(s.ledger().own_version("item").is_none());
        let retry = review_retry(&mut s, &a, &b).await;
        let intact = b.node("/data/dst/item").unwrap().bytes == b"external";
        assert!(intact && matches!(retry, DirectJobState::NeedsAttention(_)));
    }

    /// 改名目录、改名文件：放之前才冒出来的同名文件都不覆盖；重新选以后能传完。
    #[tokio::test]
    async fn l5_renamed_targets_never_overwrite_a_late_file() {
        for (src, dst, is_dir) in [
            ("dir/item", "/data/dst/copy/item", true),
            ("item", "/data/dst/copy", false),
        ] {
            let top = if is_dir { "dir" } else { "item" };
            let (a, b) = review_pair();
            a.put_file(&format!("/srv/src/{src}"), b"MINE", 0o644, 10, 10);
            let mut s = review_session("zt_l5r", &[top], RsyncPreserveOptions::default());
            let rename = |name: &str| {
                if is_dir {
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(name.to_owned()))
                } else {
                    DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(
                        name.to_owned(),
                    ))
                }
            };
            s.set_top_decision(top, rename("copy"));
            let st = run_watching(&mut s, &a, &b, &|snap| {
                if snap.state == DirectJobState::Transferring {
                    b.put_file(dst, b"external", 0o644, 555, 556);
                }
            })
            .await;
            assert_eq!(attention_key(&st), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
            assert_eq!(b.node(dst).unwrap().bytes, b"external");
            s.set_top_decision(top, rename("copy2"));
            assert_eq!(review_retry(&mut s, &a, &b).await, DirectJobState::Done);
            assert_eq!(b.node(dst).unwrap().bytes, b"external");
        }
    }

    /// 用户同意覆盖的文件，放之前又被别人改过：不覆盖，重新问；再选覆盖能传完。
    #[tokio::test]
    async fn authorised_overwrite_only_replaces_the_version_that_was_agreed() {
        for renamed_in_place in [false, true] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/item", b"MINE", 0o644, 10, 10);
            b.put_file("/data/dst/dir/item", b"old!", 0o600, 5, 5);
            let mut s = review_session("zt_auth", &["dir"], RsyncPreserveOptions::default());
            let merge = DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite);
            s.set_top_decision("dir", merge.clone());
            let st = run_watching(&mut s, &a, &b, &|snap| {
                if snap.state == DirectJobState::Transferring {
                    // 第二种：同大小同修改时间，只有 ctime 不同
                    let mtime = if renamed_in_place { 5 } else { 700 };
                    b.put_file("/data/dst/dir/item", b"THEM", 0o600, mtime, 701);
                }
            })
            .await;
            assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
            assert_eq!(b.node("/data/dst/dir/item").unwrap().bytes, b"THEM");
            assert_eq!(
                s.pending_top_conflicts()[0].changed_files,
                vec!["dir/item".to_owned()]
            );
            s.set_top_decision("dir", merge);
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert_eq!(st, DirectJobState::Done);
            let node = b.node("/data/dst/dir/item").unwrap();
            assert_eq!(node.bytes, b"MINE");
            assert_eq!(node.mode, 0o600, "没开保留权限时，被覆盖的文件权限不变");
        }
    }

    /// 放好了但结果没收到就断线：重连后认得出是自己的；断线期间被别人换掉的不认。
    #[tokio::test]
    async fn lost_landing_result_is_recovered_by_file_identity() {
        for overwrite in [false, true] {
            for swapped in [false, true] {
                let case = format!("覆盖={overwrite} 被换掉={swapped}");
                let (a, b) = review_pair();
                a.put_file("/srv/src/dir/1.txt", b"MINE", 0o644, 10, 10);
                a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
                b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
                if overwrite {
                    b.put_file("/data/dst/dir/1.txt", b"old", 0o644, 5, 5);
                    b.put_file("/data/dst/dir/2.txt", b"old", 0o644, 5, 5);
                }
                let mut s = review_session(
                    "zt_lost",
                    &["dir"],
                    RsyncPreserveOptions {
                        preserve_mtime: true,
                        preserve_permissions: false,
                    },
                );
                s.set_top_decision(
                    "dir",
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
                );
                b.lose_land_result.store(true, Ordering::SeqCst);
                let st = run_watching(&mut s, &a, &b, &|_| {}).await;
                assert_eq!(st, DirectJobState::StatusUnknown, "{case}");
                assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"MINE");
                if swapped {
                    b.put_file("/data/dst/dir/1.txt", b"THEM", 0o644, 10, 900);
                }
                let runs = a.rsync_invocations.lock().unwrap().len();
                let st = review_reconnect(&mut s, &a, &b).await;
                if swapped {
                    assert_eq!(attention_key(&st), rk::DIRECT_RECONNECT_TARGET_CHANGED);
                    assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"THEM");
                } else {
                    assert_eq!(st, DirectJobState::Done, "{case}");
                    assert_eq!(a.rsync_invocations.lock().unwrap().len(), runs, "{case}");
                }
            }
        }
    }

    /// 第四轮 M1、M2：放好了但结果没收到，断线期间别人又改了目标（大小和修改时间都一样）。
    /// 不管有没有跨文件系统、是换了新文件还是原地改写、源有没有更新、回执在不在，
    /// 都要停下来问，别人的内容一个字节都不能动。
    #[tokio::test]
    async fn review4_target_edited_after_a_lost_landing_result_is_never_ours() {
        for bits in 0..32u32 {
            let on = |n: u32| bits & (1 << n) != 0;
            let (cross_device, in_place, source_updated) = (on(0), on(1), on(2));
            let (no_receipts, overwrite) = (on(3), on(4));
            let case = format!(
                "跨设备={cross_device} 原地改写={in_place} 源更新={source_updated} 没有回执={no_receipts} 覆盖={overwrite}"
            );
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/x", b"MINE", 0o644, 10, 10);
            b.put_dir("/data/dst/dir", 0o755, "owner", 5);
            if overwrite {
                b.put_file("/data/dst/dir/x", b"old", 0o644, 5, 5);
            }
            b.landing_device
                .store(if cross_device { 2 } else { 1 }, Ordering::SeqCst);
            b.lose_land_receipts.store(no_receipts, Ordering::SeqCst);
            let mut s = review_session(
                "zt_m",
                &["dir"],
                RsyncPreserveOptions {
                    preserve_mtime: true,
                    preserve_permissions: false,
                },
            );
            let merge = DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite);
            s.set_top_decision("dir", merge.clone());
            b.lose_land_result.store(true, Ordering::SeqCst);
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert_eq!(st, DirectJobState::StatusUnknown, "{case}");
            assert_eq!(b.node("/data/dst/dir/x").unwrap().bytes, b"MINE", "{case}");
            if in_place {
                let mut fs = b.fs.lock().unwrap();
                let node = fs.get_mut("/data/dst/dir/x").unwrap();
                node.bytes = b"THEM".to_vec();
                node.ctime = 9_000;
            } else {
                b.put_file("/data/dst/dir/x", b"THEM", 0o644, 10, 9_000);
            }
            if source_updated {
                a.put_file("/srv/src/dir/x", b"new-source", 0o644, 800, 800);
            }
            let st = review_reconnect(&mut s, &a, &b).await;
            assert_eq!(
                attention_key(&st),
                rk::DIRECT_RECONNECT_TARGET_CHANGED,
                "{case}"
            );
            assert_eq!(b.node("/data/dst/dir/x").unwrap().bytes, b"THEM", "{case}");

            // 用户看到提示后选覆盖，才能换上去
            s.set_top_decision("dir", merge);
            let st = run_watching(&mut s, &a, &b, &|_| {}).await;
            assert_eq!(st, DirectJobState::Done, "{case}");
            let want: &[u8] = if source_updated {
                b"new-source"
            } else {
                b"MINE"
            };
            assert_eq!(b.node("/data/dst/dir/x").unwrap().bytes, want, "{case}");
        }
    }

    /// 正在落位时点取消，界面直接丢掉任务：放好的都认得出来，重试不多问。
    /// 剩下的在一批以内就放完，再多就不放，重试时只传这些。
    #[tokio::test]
    async fn cancelling_while_files_are_landing_keeps_track_of_them() {
        for (total, landed) in [(5, 5), (250, 250), (450, 200)] {
            let (a, b) = review_pair();
            for i in 0..total {
                a.put_file(&format!("/srv/src/dir/{i}"), b"MINE", 0o644, 10, 10);
            }
            b.put_dir("/data/dst/dir", 0o755, "owner", 5);
            let mut s = review_session("zt_drop", &["dir"], RsyncPreserveOptions::default());
            s.set_top_decision(
                "dir",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
            );
            b.hang_after_land.store(true, Ordering::SeqCst);
            let dropped = tokio::time::timeout(
                Duration::from_millis(800),
                run_watching(&mut s, &a, &b, &|_| {}),
            )
            .await;
            assert!(dropped.is_err(), "应该停在落位那一步");
            assert!(!b.hang_after_land.load(Ordering::SeqCst), "还没放就超时了");
            assert_eq!(
                s.cancel(a.as_ref(), b.as_ref()).await,
                DirectJobState::Cancelled
            );
            assert_eq!(s.ledger().len(), landed, "共 {total} 个");
            assert_eq!(s.snapshot().done_files, landed as u64, "共 {total} 个");
            let on_target = (0..total)
                .filter(|i| b.node(&format!("/data/dst/dir/{i}")).is_some())
                .count();
            assert_eq!(on_target, landed, "共 {total} 个");
            a.rsync_invocations.lock().unwrap().clear();
            assert_eq!(review_retry(&mut s, &a, &b).await, DirectJobState::Done);
            let reruns = a.rsync_invocations.lock().unwrap().len();
            assert_eq!(reruns, usize::from(landed < total), "共 {total} 个");
            assert_eq!(s.ledger().len(), total);
        }
    }

    /// 没人动过目标：有回执就直接接着传完（跨文件系统也一样），连回执都没有就问，不猜。
    #[tokio::test]
    async fn lost_landing_result_resumes_silently_only_with_a_receipt() {
        for cross_device in [false, true] {
            for no_receipts in [false, true] {
                let case = format!("跨设备={cross_device} 没有回执={no_receipts}");
                let (a, b) = review_pair();
                a.put_file("/srv/src/dir/x", b"MINE", 0o644, 10, 10);
                b.put_dir("/data/dst/dir", 0o755, "owner", 5);
                b.landing_device
                    .store(if cross_device { 2 } else { 1 }, Ordering::SeqCst);
                b.lose_land_receipts.store(no_receipts, Ordering::SeqCst);
                let mut s = review_session("zt_r", &["dir"], RsyncPreserveOptions::default());
                s.set_top_decision(
                    "dir",
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
                );
                b.lose_land_result.store(true, Ordering::SeqCst);
                let st = run_watching(&mut s, &a, &b, &|_| {}).await;
                assert_eq!(st, DirectJobState::StatusUnknown, "{case}");
                let runs = a.rsync_invocations.lock().unwrap().len();
                let st = review_reconnect(&mut s, &a, &b).await;
                if no_receipts {
                    assert_eq!(
                        attention_key(&st),
                        rk::DIRECT_RECONNECT_TARGET_CHANGED,
                        "{case}"
                    );
                } else {
                    assert_eq!(st, DirectJobState::Done, "{case}");
                }
                assert_eq!(a.rsync_invocations.lock().unwrap().len(), runs, "{case}");
                assert_eq!(b.node("/data/dst/dir/x").unwrap().bytes, b"MINE", "{case}");
            }
        }
    }

    /// 断线期间目标目录被换成了符号链接：补放时不能跟着链接写到别处。
    #[tokio::test]
    async fn settling_after_a_drop_never_follows_a_swapped_in_symlink() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/sub/1.txt", b"MINE", 0o644, 10, 10);
        let mut s = review_session("zt_symdrop", &["dir"], RsyncPreserveOptions::default());
        *a.staged_before_hang.lock().unwrap() = vec!["dir/sub/1.txt".to_owned()];
        assert_eq!(
            run_then_drop(&mut s, &a, &b, &[], true, false).await,
            DirectJobState::StatusUnknown
        );
        b.put_symlink("/data/dst/dir/sub", "/etc");
        let st = review_reconnect(&mut s, &a, &b).await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)), "{st:?}");
        assert!(b.node("/data/dst/dir/sub/1.txt").is_none());
        assert!(s.ledger().is_empty());
    }

    /// 分趟：每趟传完就能在目标上看到；第二趟失败时，第一趟的不用重传。
    #[tokio::test]
    async fn files_land_after_each_batch_and_survive_a_later_failure() {
        let (a, b) = review_pair();
        for i in 1..=3 {
            a.put_file(&format!("/srv/src/dir/{i}.txt"), b"data", 0o644, 10, 10);
        }
        let mut s = review_session("zt_batch", &["dir"], RsyncPreserveOptions::default());
        s.stage_limits.files = 1;
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
            abs_target_file: "/data/dst/dir/2.txt".to_owned(),
            raced_bytes: b"them".to_vec(),
        };
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert_eq!(attention_key(&st), rk::DIRECT_EXCLUSIVE_TARGET_TAKEN);
        assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"data");
        assert!(b.node("/data/dst/dir/3.txt").is_none());
        assert_eq!((s.snapshot().done_files, s.ledger().len()), (1, 1));
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
        );
        a.rsync_invocations.lock().unwrap().clear();
        let st = run_watching(&mut s, &a, &b, &|_| {}).await;
        assert_eq!(st, DirectJobState::Done);
        assert_eq!(a.rsync_invocations.lock().unwrap().len(), 1);
        assert_eq!(b.node("/data/dst/dir/2.txt").unwrap().bytes, b"them");
        assert_eq!(
            (s.snapshot().done_files, s.snapshot().skipped_files),
            (2, 1)
        );
    }

    fn review_pair() -> (Arc<FakeExecHost>, Arc<FakeExecHost>) {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);
        (a, b)
    }

    fn review_session(
        tag: &str,
        tops: &[&str],
        preserve: RsyncPreserveOptions,
    ) -> DirectCopySession {
        let mut s = DirectCopySession::new(
            tag.to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: tops.iter().map(|t| (*t).to_owned()).collect(),
                target_root: "/data/dst".to_owned(),
                preserve,
                existing_policy: ExistingFilePolicy::NeedsPrompt,
                io_timeout_secs: 30,
            },
            Arc::new(TargetLocks::default()),
            None,
        )
        .unwrap();
        s.set_term_grace(Duration::from_millis(20));
        s
    }

    async fn review_retry(
        s: &mut DirectCopySession,
        a: &Arc<FakeExecHost>,
        b: &Arc<FakeExecHost>,
    ) -> DirectJobState {
        s.retry(
            &DirectRouteCache::new(),
            a.as_ref(),
            &ep("srv-a", "198.51.100.1"),
            b.as_ref(),
            &ep("srv-b", "198.51.100.2"),
            &|_| {},
        )
        .await
        .unwrap()
    }

    /// 传到一半断开源服务器：`landed` 是断线前已经落到目标上的文件。
    async fn run_then_drop(
        s: &mut DirectCopySession,
        a: &Arc<FakeExecHost>,
        b: &Arc<FakeExecHost>,
        landed: &[(&str, &[u8])],
        both: bool,
        retry: bool,
    ) -> DirectJobState {
        let cache = DirectRouteCache::new();
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::HangWithLiveProcesses;
        let before = a.rsync_invocations.lock().unwrap().len();
        let drop_later = async {
            while a.rsync_invocations.lock().unwrap().len() == before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            for (path, bytes) in landed {
                b.put_file(path, bytes, 0o644, 300, 300);
            }
            if both {
                b.disconnect();
            }
            a.disconnect();
        };
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let go = async {
            if retry {
                s.retry(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
                    .await
                    .unwrap()
            } else {
                s.run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
                    .await
            }
        };
        let (st, ()) = tokio::join!(go, drop_later);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        st
    }

    async fn review_reconnect(
        s: &mut DirectCopySession,
        a: &Arc<FakeExecHost>,
        b: &Arc<FakeExecHost>,
    ) -> DirectJobState {
        a.reconnect();
        b.reconnect();
        s.handle_reconnected(
            &DirectRouteCache::new(),
            a.as_ref(),
            &ep("srv-a", "198.51.100.1"),
            b.as_ref(),
            &ep("srv-b", "198.51.100.2"),
            &|_| {},
        )
        .await
    }

    /// H14：选了改名的单文件，重试时只能更新改名后的副本，原文件一个字节都不能动。
    #[tokio::test]
    async fn review_h14_retry_of_renamed_file_never_touches_the_original() {
        for fresh in [&b"NEW1"[..], &b"NEW-longer"[..]] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/a.txt", b"src1", 0o644, 10, 10);
            a.put_file("/srv/src/b.txt", b"bbb", 0o644, 10, 10);
            b.put_file("/data/dst/a.txt", b"KEEP", 0o644, 5, 5);
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::GrowSourceMidFlight {
                abs_source_file: "/srv/src/b.txt".to_owned(),
                extra_bytes: b"+".to_vec(),
            };
            let mut s = review_session(
                "zt_h14",
                &["a.txt", "b.txt"],
                RsyncPreserveOptions::default(),
            );
            s.set_top_decision(
                "a.txt",
                DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(
                    "a-copy.txt".to_owned(),
                )),
            );
            let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert!(matches!(st, DirectJobState::NeedsAttention(_)));
            assert_eq!(b.node("/data/dst/a-copy.txt").unwrap().bytes, b"src1");
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
            b.fs.lock().unwrap().remove("/data/dst/b.txt");
            a.put_file("/srv/src/a.txt", fresh, 0o644, 10, 55);
            let st = review_retry(&mut s, &a, &b).await;
            assert_eq!(
                b.node("/data/dst/a.txt").unwrap().bytes,
                b"KEEP",
                "用户要保留的原文件被覆盖，状态 {st:?}"
            );
            assert!(
                st != DirectJobState::Done
                    || b.node("/data/dst/a-copy.txt").unwrap().bytes == fresh
            );
            assert_eq!(st, DirectJobState::Done);
        }
    }

    /// H14 补充：B 拉 A（Pull）方向、断线重连恢复，以及启动 rsync 前的授权目标白名单守卫。
    #[tokio::test]
    async fn h14_pull_direction_reconnect_and_unauthorized_target_guard_protect_original() {
        // 1. B 拉 A（禁掉 A -> B 的免密，让探测走 B 拉 A）+ 断线重连更新改名副本
        let (a, b) = review_pair();
        a.deny_outgoing_ssh.store(true, Ordering::SeqCst);
        a.put_file("/srv/src/a.txt", b"pull-v1", 0o644, 10, 10);
        a.put_file("/srv/src/b.txt", b"bbb", 0o644, 10, 10);
        b.put_file("/data/dst/a.txt", b"KEEP-ORIG", 0o644, 5, 5);
        *b.rsync_behavior.lock().unwrap() = RsyncBehavior::GrowSourceMidFlight {
            abs_source_file: "/srv/src/b.txt".to_owned(),
            extra_bytes: b"+".to_vec(),
        };
        let mut s = review_session(
            "zt_h14_pull",
            &["a.txt", "b.txt"],
            RsyncPreserveOptions::default(),
        );
        s.set_top_decision(
            "a.txt",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(
                "a-copy.txt".to_owned(),
            )),
        );
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await;
        assert_eq!(s.snapshot().route.unwrap().direction, DirectDirection::Pull);
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        assert_eq!(b.node("/data/dst/a-copy.txt").unwrap().bytes, b"pull-v1");

        // 模拟重试中途断线，再重连恢复，期间源 a.txt 又更新成 pull-v2
        b.fs.lock().unwrap().remove("/data/dst/b.txt");
        a.put_file("/srv/src/a.txt", b"pull-v2-updated", 0o644, 10, 88);
        *b.rsync_behavior.lock().unwrap() = RsyncBehavior::HangWithLiveProcesses;
        let before = b.rsync_invocations.lock().unwrap().len();
        let drop_b = async {
            while b.rsync_invocations.lock().unwrap().len() == before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            b.disconnect();
        };
        let (st_drop, ()) = tokio::join!(
            async {
                s.retry(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await
                .unwrap()
            },
            drop_b
        );
        assert_eq!(st_drop, DirectJobState::StatusUnknown);
        *b.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        b.reconnect();
        s.channel_cancel = Arc::new(AtomicBool::new(false));
        let st_rec = s
            .handle_reconnected(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await;
        assert_eq!(st_rec, DirectJobState::Done);
        assert_eq!(b.node("/data/dst/a.txt").unwrap().bytes, b"KEEP-ORIG");
        assert_eq!(
            b.node("/data/dst/a-copy.txt").unwrap().bytes,
            b"pull-v2-updated"
        );

        // 2. 启动前白名单守卫：哪怕有人把原文件名 `a.txt` 塞进直写目标目录的列表，也会在启动 rsync 前直接拦截！
        let mut authorized = HashSet::new();
        authorized.insert("/data/dst/a-copy.txt".to_owned());
        let blocked = ensure_pass_targets_authorized(
            "/data/dst/.zeeterm-direct-tmp-zt_h14_pull",
            &authorized,
            "/data/dst",
            &["a.txt".to_owned()],
        )
        .expect_err("未授权的原文件路径必须被拦下");
        assert_eq!(blocked.key(), rk::DIRECT_UNAUTHORIZED_TARGET);
        // 写进私有暂存目录则放行
        assert!(ensure_pass_targets_authorized(
            "/data/dst/.zeeterm-direct-tmp-zt_h14_pull",
            &authorized,
            "/data/dst/.zeeterm-direct-tmp-zt_h14_pull/__retransfer__",
            &["a.txt".to_owned()],
        )
        .is_ok());
    }

    /// H15：源是目录、目标同一位置是文件（在子目录里），开始写之前就要停下。
    #[tokio::test]
    async fn review_h15_nested_type_conflict_stops_before_writing() {
        for choice in [
            DirectDirConflictChoice::MergeSkipExisting,
            DirectDirConflictChoice::MergeOverwrite,
        ] {
            for empty_subdir in [false, true] {
                let (a, b) = review_pair();
                a.put_dir("/srv/src/dir/sub", 0o755, "ops:ops", 10);
                if !empty_subdir {
                    a.put_file("/srv/src/dir/sub/x.txt", b"x", 0o644, 10, 10);
                }
                b.put_file("/data/dst/dir/sub", b"user file", 0o644, 5, 5);
                let mut s = review_session("zt_h15", &["dir"], RsyncPreserveOptions::default());
                s.set_top_decision("dir", DirectTopConflictDecision::Dir(choice.clone()));
                let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
                let st = s
                    .run(
                        &DirectRouteCache::new(),
                        a.as_ref(),
                        &ea,
                        b.as_ref(),
                        &eb,
                        &|_| {},
                    )
                    .await;
                assert!(matches!(st, DirectJobState::NeedsAttention(_)), "{st:?}");
                assert!(a.rsync_invocations.lock().unwrap().is_empty());
                assert_eq!(b.node("/data/dst/dir/sub").unwrap().bytes, b"user file");
            }
        }
    }

    /// H15 补充：反方向（源是文件、目标是目录，首次传必须报「类型冲突」而非「重连或重试前目标变化」）、
    /// 子路径符号链接冲突，以及多处类型冲突汇总列出。
    #[tokio::test]
    async fn h15_reverse_file_vs_dir_and_symlink_and_multi_conflicts_report_type_conflict() {
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));

        // 1. 反方向：源 dir/sub 是文件，目标 dir/sub 是目录（不能提示「重连或重试前发现目标有变化」）
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/sub", b"file-data", 0o644, 10, 10);
        b.put_dir("/data/dst/dir/sub", 0o755, "ops:ops", 5);
        b.put_file("/data/dst/dir/sub/keep.txt", b"keep", 0o644, 5, 5);
        let mut s = review_session("zt_h15_rev", &["dir"], RsyncPreserveOptions::default());
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
        );
        match s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await
        {
            DirectJobState::NeedsAttention(r) => {
                assert_eq!(r.key(), rk::DIRECT_TYPE_CONFLICT);
                assert!(r.zh().contains("类型冲突"), "{}", r.zh());
                assert!(!r.zh().contains("重连"), "{}", r.zh());
                assert!(r.zh().contains("/data/dst/dir/sub"));
            }
            other => panic!("expected DIRECT_TYPE_CONFLICT, got {other:?}"),
        }
        assert!(a.rsync_invocations.lock().unwrap().is_empty());
        assert_eq!(b.node("/data/dst/dir/sub/keep.txt").unwrap().bytes, b"keep");

        // 2. 符号链接冲突（源是文件 vs 目标是符号链接；源是目录 vs 目标是符号链接）
        for src_is_dir in [false, true] {
            let (a, b) = review_pair();
            if src_is_dir {
                a.put_dir("/srv/src/dir/link_spot", 0o755, "ops:ops", 10);
            } else {
                a.put_file("/srv/src/dir/link_spot", b"payload", 0o644, 10, 10);
            }
            b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
            b.put_symlink("/data/dst/dir/link_spot", "/etc/hosts");
            let mut s = review_session("zt_h15_sym", &["dir"], RsyncPreserveOptions::default());
            s.set_top_decision(
                "dir",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
            );
            match s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await
            {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_TYPE_CONFLICT);
                    assert!(r.zh().contains("符号链接"), "{}", r.zh());
                }
                other => panic!("expected symlink type conflict, got {other:?}"),
            }
            assert!(a.rsync_invocations.lock().unwrap().is_empty());
            assert_eq!(
                b.node("/data/dst/dir/link_spot").unwrap().kind,
                EntryKindTag::Symlink
            );
        }

        // 3. 多处子路径类型冲突同时存在：一次列出所有冲突路径
        let (a, b) = review_pair();
        a.put_dir("/srv/src/dir/c1", 0o755, "ops:ops", 10);
        a.put_file("/srv/src/dir/c2", b"f", 0o644, 10, 10);
        b.put_file("/data/dst/dir/c1", b"user1", 0o644, 5, 5);
        b.put_dir("/data/dst/dir/c2", 0o755, "ops:ops", 5);
        let mut s = review_session("zt_h15_multi", &["dir"], RsyncPreserveOptions::default());
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
        );
        match s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await
        {
            DirectJobState::NeedsAttention(r) => {
                assert_eq!(r.key(), rk::DIRECT_NESTED_TYPE_CONFLICTS);
                assert!(r.zh().contains("/data/dst/dir/c1"), "{}", r.zh());
                assert!(r.zh().contains("/data/dst/dir/c2"), "{}", r.zh());
            }
            other => panic!("expected multi nested type conflicts, got {other:?}"),
        }
        assert!(a.rsync_invocations.lock().unwrap().is_empty());
    }

    /// H3：源上改过（大小不变）的文件还没重传就中断，不能被记成「已完成」。
    #[tokio::test]
    async fn review_h3_interrupted_retransfer_never_reports_stale_content_as_done() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"v1-old", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2.txt", b"second", 0o644, 10, 10);
        let mut s = review_session("zt_h3", &["dir"], RsyncPreserveOptions::default());
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "2.txt: read error".to_owned(),
        };
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        a.put_file("/srv/src/dir/1.txt", b"v2-NEW", 0o644, 10, 55);
        // 重传刚开始、一个字节都没写，源服务器断线
        let st = run_then_drop(&mut s, &a, &b, &[], false, true).await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        s.channel_cancel = Arc::new(AtomicBool::new(false)); // 先绕开 H1
        let st = review_reconnect(&mut s, &a, &b).await;
        let got = b.node("/data/dst/dir/1.txt").unwrap().bytes;
        assert!(
            st != DirectJobState::Done || got == b"v2-NEW",
            "报了 {st:?}，目标内容却是 {}",
            String::from_utf8_lossy(&got)
        );
        assert_eq!(st, DirectJobState::Done);
    }

    /// H3 补充：合并进已有目录时，别人放进来的同大小文件不能算成自己传好的。
    #[tokio::test]
    async fn review_h3b_foreign_same_size_file_is_never_claimed() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"mine-1", 0o644, 10, 10);
        b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
        let mut s = review_session("zt_h3b", &["dir"], RsyncPreserveOptions::default());
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
        );
        let foreign: &[(&str, &[u8])] = &[("/data/dst/dir/1.txt", b"theirs")];
        let st = run_then_drop(&mut s, &a, &b, foreign, false, false).await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        s.channel_cancel = Arc::new(AtomicBool::new(false)); // 先绕开 H1
        let st = review_reconnect(&mut s, &a, &b).await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)), "{st:?}");
        assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"theirs");
    }

    /// H3 收尾核对：要求重传的文件如果目标的 `(size, mtime, ctime)` 在本轮没变过，哪怕退出码 0 也绝不能算通过。
    #[tokio::test]
    async fn h3_verify_rejects_unchanged_target_when_retransfer_was_required() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"v1-old", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2.txt", b"second", 0o644, 10, 10);
        let mut s = review_session("zt_h3_verify", &["dir"], RsyncPreserveOptions::default());
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "2.txt: read error".to_owned(),
        };
        let _ = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        // 先让 2.txt 也已在目标（不缺大小），但源 1.txt 更新了同大小新内容，且 rsync 异常退出 0 却没写目标
        b.put_file("/data/dst/dir/2.txt", b"second", 0o644, 10, 10);
        s.ledger.record_completed(
            "dir/2.txt".to_owned(),
            FileStamp {
                size: 6,
                mtime_sec: 10,
                mtime_nsec: 0,
                ctime_sec: 10,
                ctime_nsec: 0,
            },
            FileStamp {
                size: 6,
                mtime_sec: 10,
                mtime_nsec: 0,
                ctime_sec: 10,
                ctime_nsec: 0,
            },
        );
        a.put_file("/srv/src/dir/1.txt", b"v2-NEW", 0o644, 10, 55);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::NoOpExitZero;
        match review_retry(&mut s, &a, &b).await {
            DirectJobState::NeedsAttention(r) => {
                assert_eq!(r.key(), rk::DIRECT_VERIFY_MISMATCH);
                assert!(r.zh().contains("dir/1.txt"), "{}", r.zh());
            }
            other => panic!("要求重传但目标未更新时必须核对失败，实际: {other:?}"),
        }
    }

    /// H6：重连后确认不了旧进程，用户点重试时必须先停旧进程，再开新的。
    #[tokio::test]
    async fn review_h6_retry_stops_old_processes_before_starting_again() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        let mut s = review_session("zt_h6", &["dir"], RsyncPreserveOptions::default());
        s.acquire_target_locks().unwrap();
        s.remote_started = true;
        s.state = DirectJobState::NeedsAttention(Reason::new(
            rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
            "unconfirmed",
        ));
        let old = b.spawn_fake_proc("zt_h6");
        let overlap = AtomicBool::new(false);
        let _ = s
            .retry(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {
                    if b.procs.lock().unwrap().iter().any(|(p, _)| *p == old) {
                        overlap.store(true, Ordering::SeqCst);
                    }
                },
            )
            .await
            .unwrap();
        assert!(
            !overlap.load(Ordering::SeqCst),
            "旧进程还活着就开了新的 rsync"
        );
    }

    /// H6 补充：进程没确认停掉时，重试、移除、改用中转都不能点。
    #[test]
    fn review_h6b_unconfirmed_processes_block_every_other_action() {
        let st = DirectJobState::NeedsAttention(Reason::new(
            rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
            "unconfirmed",
        ));
        assert!(!st.can_remove());
        assert!(!st.can_switch_to_relay());
        assert!(st.can_abandon_tracking());
    }

    /// H6 补充：确认不了旧进程退出时，`retry()` 与 `cleanup_before_remove_or_relay()` 都必须拒绝往下走并保住锁与本机记录。
    #[tokio::test]
    async fn h6_retry_and_cleanup_stay_blocked_when_unconfirmed_and_keep_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Arc::new(DirectCopyJournal::new(tmp.path().join("journal.json")));
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        let locks = Arc::new(TargetLocks::default());
        let mut s = DirectCopySession::new(
            "zt_h6_block".to_owned(),
            "ops@b:22".to_owned(),
            DirectTransferInput {
                source_root: "/srv/src".to_owned(),
                top_entries: vec!["dir".to_owned()],
                target_root: "/data/dst".to_owned(),
                preserve: RsyncPreserveOptions::default(),
                existing_policy: ExistingFilePolicy::Overwrite,
                io_timeout_secs: 30,
            },
            Arc::clone(&locks),
            Some(Arc::clone(&journal)),
        )
        .unwrap();
        s.set_term_grace(Duration::from_millis(20));

        // 传输失败且目标端进程停不掉：连接仍在时必须进 NeedsAttention + process_stop_unconfirmed = true（H6 / H12.2）
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "io error".to_owned(),
        };
        b.refuse_stop_task.store(true, Ordering::SeqCst);
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await;
        assert!(s.process_stop_unconfirmed());
        assert!(s.locks_held());
        assert!(matches!(
            &st,
            DirectJobState::NeedsAttention(r) if r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED
        ));

        // 此时移除 / 改用中转清理必须失败并保留锁与本机 journal 记录
        assert!(s
            .cleanup_before_remove_or_relay(Some(a.as_ref()), "srv-a", Some(b.as_ref()), "srv-b")
            .await
            .is_err());
        assert!(s.locks_held());
        assert_eq!(journal.load_all().len(), 1);

        // 点重试/重新检查：旧进程仍确认不了时，绝不能启动新的 rsync！
        a.rsync_invocations.lock().unwrap().clear();
        let st2 = review_retry(&mut s, &a, &b).await;
        assert!(s.process_stop_unconfirmed());
        assert!(s.locks_held());
        assert!(a.rsync_invocations.lock().unwrap().is_empty());
        assert!(matches!(
            &st2,
            DirectJobState::NeedsAttention(r) if r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED
        ));
    }

    /// H6.4 真跑脚本：宽限 1.2 秒、子进程忽略 TERM 时，必须在 3 秒退出时限内发出 KILL 并确认退出。
    #[tokio::test]
    async fn h6_real_sh_grace_1200ms_delivers_sigkill_under_3_seconds() {
        let Some(host) = crate::sftp::direct_copy::real_sh::RealLocalShHost::try_new() else {
            return;
        };
        let tag = format!("zt_h6_kill_{}", uuid::Uuid::new_v4().simple());
        let waiter = host.spawn_tagged_ready_process(&tag, "while :; do sleep 1; done");

        let started = std::time::Instant::now();
        let res = tokio::time::timeout(
            Duration::from_secs(3),
            stop_task_processes_on_host(&host, &tag, None, Duration::from_millis(1200)),
        )
        .await;
        let elapsed = started.elapsed();

        assert_eq!(
            res,
            Ok(ProcessStopStatus::ConfirmedStopped),
            "1.2s 宽限必须在 3 秒内发出 KILL 并确认退出，实际耗时 {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(900),
            "不能跳过 1.2 秒 TERM 宽限期直接发 KILL，实际耗时 {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "总耗时必须小于 3 秒退出上限，实际耗时 {elapsed:?}"
        );
        let exit = waiter.join().expect("join reaper").expect("wait child");
        assert!(!exit.success(), "忽略 TERM 的进程应被 KILL 终止");
    }

    /// H1：没点过取消，断线重连后应当接着传完，不能变成「已取消」。
    #[tokio::test]
    async fn review_h1_reconnect_without_cancel_resumes() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        let mut s = review_session("zt_h1", &["dir"], RsyncPreserveOptions::default());
        let st = run_then_drop(&mut s, &a, &b, &[], true, false).await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        assert!(!s.cancel_requested());
        assert_eq!(review_reconnect(&mut s, &a, &b).await, DirectJobState::Done);
        assert!(!s.cancel_requested());
    }

    /// 重连比「断线」的记录先到：会话还停在传输中，也要照常恢复，不能原样返回。
    #[tokio::test]
    async fn reconnect_resumes_even_before_the_disconnect_was_recorded() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        let mut s = review_session("zt_late", &["dir"], RsyncPreserveOptions::default());
        run_then_drop(&mut s, &a, &b, &[], true, false).await;
        s.state = DirectJobState::Transferring;
        let _ = s.prepare_fresh_channel_cancel();
        let handle = s.channel_cancel_handle();
        assert_eq!(review_reconnect(&mut s, &a, &b).await, DirectJobState::Done);
        assert!(Arc::ptr_eq(&handle, &s.channel_cancel_handle()));
    }

    /// H2：断线前已经传好一个文件，重连后应当续传，不能停在「目标有变化」。
    #[tokio::test]
    async fn review_h2_reconnect_after_one_file_landed_continues() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
        let mut s = review_session("zt_h2", &["dir"], RsyncPreserveOptions::default());
        *a.staged_before_hang.lock().unwrap() = vec!["dir/1.txt".to_owned()];
        let st = run_then_drop(&mut s, &a, &b, &[], true, false).await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        s.channel_cancel = Arc::new(AtomicBool::new(false)); // 先绕开 H1
        assert_eq!(review_reconnect(&mut s, &a, &b).await, DirectJobState::Done);
        assert_eq!(
            *a.last_files_from.lock().unwrap(),
            vec!["dir".to_owned(), "dir/2.txt".to_owned()],
            "已经完整收下的文件不用再传一遍"
        );
    }

    /// H2 补充：1) 取消前已写过文件，取消后重试能传完；2) 合并进已有目录（含跳过同名）时断线：报过名且大小对的文件
    /// 自动续传完，大小不对的同名文件和别人放进来的同名文件都停下来问。
    #[tokio::test]
    async fn h2_cancel_then_retry_and_merge_disconnect_resume_while_foreign_prompts() {
        // 1. 传到一半用户点击取消（已有 1.txt 落盘），之后点重试能传完
        {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/1.txt", b"one", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"two", 0o644, 10, 10);
            let mut s = review_session("zt_h2_cancel", &["dir"], RsyncPreserveOptions::default());
            let cache = DirectRouteCache::new();
            let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::HangWithLiveProcesses;
            *a.staged_before_hang.lock().unwrap() = vec!["dir/1.txt".to_owned()];
            let cancel_handle = s.channel_cancel_handle();
            let a_ref = Arc::clone(&a);
            let interrupt_fut = async move {
                while a_ref.rsync_invocations.lock().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                cancel_handle.store(true, Ordering::SeqCst);
            };
            let (_, ()) = tokio::join!(
                s.run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {}),
                interrupt_fut,
            );
            let cancelled = s.cancel(a.as_ref(), b.as_ref()).await;
            assert_eq!(cancelled, DirectJobState::Cancelled);
            assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"one");
            assert!(b.node(&s.temp_dir).is_none());
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
            let retried = review_retry(&mut s, &a, &b).await;
            assert_eq!(retried, DirectJobState::Done);
            assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"one");
            assert_eq!(b.node("/data/dst/dir/2.txt").unwrap().bytes, b"two");
        }

        // 2. 合并进已有目录（MergeSkipExisting）：目标上冒出来的 1.txt 不管大小对不对都要问；
        //    完整收进暂存目录的自动续传完；既有 pre.txt 保持跳过。
        for landed in [Some(&b"half"[..]), Some(&b"full-one"[..]), None] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/pre.txt", b"src-pre", 0o644, 10, 10);
            a.put_file("/srv/src/dir/1.txt", b"full-one", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"full-two", 0o644, 10, 10);
            b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
            b.put_file("/data/dst/dir/pre.txt", b"keep-pre", 0o644, 5, 5);

            let mut s = review_session("zt_h2_merge", &["dir"], RsyncPreserveOptions::default());
            s.set_top_decision(
                "dir",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
            );
            let foreign: Vec<(&str, &[u8])> = landed
                .map(|bytes| ("/data/dst/dir/1.txt", bytes))
                .into_iter()
                .collect();
            if landed.is_none() {
                *a.staged_before_hang.lock().unwrap() = vec!["dir/1.txt".to_owned()];
            }
            let st = run_then_drop(&mut s, &a, &b, &foreign, true, false).await;
            assert_eq!(st, DirectJobState::StatusUnknown);
            let after = review_reconnect(&mut s, &a, &b).await;
            if landed.is_none() {
                assert_eq!(after, DirectJobState::Done);
                assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"full-one");
                assert_eq!(b.node("/data/dst/dir/2.txt").unwrap().bytes, b"full-two");
            } else {
                assert!(
                    matches!(after, DirectJobState::NeedsAttention(_)),
                    "目标上冒出来的同名文件不能当成自己的，实际: {after:?}"
                );
                assert_eq!(
                    s.pending_top_conflicts()[0].changed_files,
                    vec!["dir/1.txt".to_owned()]
                );
                assert_eq!(
                    Some(&b.node("/data/dst/dir/1.txt").unwrap().bytes[..]),
                    landed
                );
            }
            assert_eq!(b.node("/data/dst/dir/pre.txt").unwrap().bytes, b"keep-pre");
        }
        {
            // 若别人放进了本任务没碰过的 foreign.txt，断线重连后必须停在 NeedsAttention 询问用户
            let (a2, b2) = review_pair();
            a2.put_file("/srv/src/dir/1.txt", b"mine-1", 0o644, 10, 10);
            a2.put_file("/srv/src/dir/foreign.txt", b"mine-f", 0o644, 10, 10);
            b2.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
            let mut s2 = review_session("zt_h2_foreign", &["dir"], RsyncPreserveOptions::default());
            s2.set_top_decision(
                "dir",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
            );
            *a2.staged_before_hang.lock().unwrap() = vec!["dir/1.txt".to_owned()];
            let st2 = run_then_drop(
                &mut s2,
                &a2,
                &b2,
                &[("/data/dst/dir/foreign.txt", b"stranger")],
                true,
                false,
            )
            .await;
            assert_eq!(st2, DirectJobState::StatusUnknown);
            let after_rec = review_reconnect(&mut s2, &a2, &b2).await;
            assert!(
                matches!(after_rec, DirectJobState::NeedsAttention(_)),
                "别人放进来的同名文件必须停下询问，实际: {after_rec:?}"
            );
            assert_eq!(s2.pending_top_conflicts().len(), 1);
            assert_eq!(
                s2.pending_top_conflicts()[0].changed_files,
                vec!["dir/foreign.txt".to_owned()]
            );
            assert_eq!(
                b2.node("/data/dst/dir/foreign.txt").unwrap().bytes,
                b"stranger"
            );
        }
    }

    /// H4：落位时被别人抢先建了同名文件，用户重新选「覆盖」后应当能传完。
    #[tokio::test]
    async fn review_h4_answering_again_after_taken_target_completes() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/f.txt", b"mine", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
            abs_target_file: "/data/dst/f.txt".to_owned(),
            raced_bytes: b"other".to_vec(),
        };
        let mut s = review_session("zt_h4", &["f.txt"], RsyncPreserveOptions::default());
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let cache = DirectRouteCache::new();
        let st = s
            .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
            .await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        let _ = review_retry(&mut s, &a, &b).await;
        assert_eq!(s.pending_top_conflicts().len(), 1);
        s.set_top_decision(
            "f.txt",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Overwrite),
        );
        let st = s
            .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
            .await;
        assert_eq!(st, DirectJobState::Done);
        assert_eq!(b.node("/data/dst/f.txt").unwrap().bytes, b"mine");
    }

    /// H4 补充：目录里的文件被别人改过时，弹出目录冲突面板并列出文件；选合并覆盖、选合并跳过各测一条，保留其它已完成记录，且覆盖前若目标被二次改动则再次拦下。
    #[tokio::test]
    async fn h4_nested_dir_modified_file_choose_overwrite_and_skip_and_reverify_before_overwrite() {
        for choose_overwrite in [true, false] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/1.txt", b"src-one", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"src-two", 0o644, 10, 10);
            b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
            b.put_file("/data/dst/dir/2.txt", b"orig-two", 0o644, 5, 5);

            let mut s = review_session("zt_h4_dir", &["dir"], RsyncPreserveOptions::default());
            s.set_top_decision(
                "dir",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
            );
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
                exit_code: 23,
                stderr: "2.txt interrupted".to_owned(),
            };
            let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
            let cache = DirectRouteCache::new();
            let st1 = s
                .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
                .await;
            assert!(matches!(st1, DirectJobState::NeedsAttention(_)));
            assert!(
                s.ledger().get("dir/1.txt").is_some(),
                "1.txt 已在第一轮完成并记录"
            );

            // 重试前别人修改了目标上的 dir/2.txt
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
            b.put_file("/data/dst/dir/2.txt", b"user-edited-v1", 0o644, 88, 88);
            let st2 = review_retry(&mut s, &a, &b).await;
            assert!(matches!(st2, DirectJobState::NeedsAttention(_)));
            assert_eq!(s.pending_top_conflicts().len(), 1);
            assert!(s.pending_top_conflicts()[0].is_dir);
            assert_eq!(
                s.pending_top_conflicts()[0].changed_files,
                vec!["dir/2.txt".to_owned()]
            );
            assert_eq!(s.pending_top_conflicts()[0].changed_total, 1);

            if choose_overwrite {
                s.set_top_decision(
                    "dir",
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
                );
                // H4.3：若用户在看到 v1 选了覆盖后、真正开传前别人又改成了 v2，必须再次拦下而不覆盖 v2！
                b.put_file("/data/dst/dir/2.txt", b"user-edited-v2", 0o644, 99, 99);
                let st_blocked = s
                    .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
                    .await;
                assert!(matches!(st_blocked, DirectJobState::NeedsAttention(_)));
                assert_eq!(
                    b.node("/data/dst/dir/2.txt").unwrap().bytes,
                    b"user-edited-v2"
                );
                assert_eq!(s.pending_top_conflicts().len(), 1);

                // 用户针对 v2 再次确认合并覆盖 -> 顺利完成，且已完成未动的 dir/1.txt 保留原完成记录不重传！
                a.last_files_from.lock().unwrap().clear();
                s.set_top_decision(
                    "dir",
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
                );
                let st_done = s
                    .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
                    .await;
                assert_eq!(st_done, DirectJobState::Done);
                assert_eq!(b.node("/data/dst/dir/2.txt").unwrap().bytes, b"src-two");
                assert!(
                    !a.last_files_from
                        .lock()
                        .unwrap()
                        .contains(&"dir/1.txt".to_owned()),
                    "dir/1.txt 的原完成记录必须保留，不应重复传输"
                );
            } else {
                a.rsync_invocations.lock().unwrap().clear();
                s.set_top_decision(
                    "dir",
                    DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
                );
                let st_done = s
                    .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
                    .await;
                assert_eq!(st_done, DirectJobState::Done);
                assert_eq!(
                    b.node("/data/dst/dir/2.txt").unwrap().bytes,
                    b"user-edited-v1",
                    "选合并跳过后用户改过的 dir/2.txt 必须原样保留"
                );
                assert_eq!(b.node("/data/dst/dir/1.txt").unwrap().bytes, b"src-one");
                assert_eq!(s.snapshot().done_files, 1);
                assert_eq!(s.snapshot().skipped_files, 1);
            }
        }
    }

    /// H5：两个顶层新文件，第二个落位失败；重试时第一个是自己刚传的，不该再问。
    #[tokio::test]
    async fn review_h5_already_landed_top_file_is_not_asked_again() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/a.txt", b"aaa", 0o644, 10, 10);
        a.put_file("/srv/src/b.txt", b"bbb", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
            abs_target_file: "/data/dst/b.txt".to_owned(),
            raced_bytes: b"other".to_vec(),
        };
        let mut s = review_session(
            "zt_h5",
            &["a.txt", "b.txt"],
            RsyncPreserveOptions::default(),
        );
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        assert_eq!(b.node("/data/dst/a.txt").unwrap().bytes, b"aaa");
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        let _ = review_retry(&mut s, &a, &b).await;
        let asked: Vec<&str> = s
            .pending_top_conflicts()
            .iter()
            .map(|c| c.top_name.as_str())
            .collect();
        assert_eq!(asked, ["b.txt"]);
    }

    /// H10（补丁原名 review_h7）：开了「保留权限」，新建的顶层目录也要带上源目录的权限（0700 不能变成 0755）。
    #[tokio::test]
    async fn review_h7_new_top_dir_keeps_source_mode_when_preserving_permissions() {
        let (a, b) = review_pair();
        a.put_dir("/srv/src/secret", 0o700, "ops:ops", 10);
        a.put_file("/srv/src/secret/key.txt", b"k", 0o644, 10, 10);
        let mut s = review_session(
            "zt_h7",
            &["secret"],
            RsyncPreserveOptions {
                preserve_mtime: false,
                preserve_permissions: true,
            },
        );
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ep("srv-a", "198.51.100.1"),
                b.as_ref(),
                &ep("srv-b", "198.51.100.2"),
                &|_| {},
            )
            .await;
        assert_eq!(st, DirectJobState::Done);
        assert_eq!(b.node("/data/dst/secret").unwrap().mode, 0o700);
    }

    /// H10 补充：改名顶层目录、只读带特殊位的源目录（02550 -> 先 0700 写入再改 0550），以及未开保留权限时行为不变。
    #[tokio::test]
    async fn h10_renamed_and_readonly_top_dir_modes_and_preserve_off_default() {
        // 1. 源目录 0o2550（含 setgid 特殊位且自身无写权限）+ 顶层改名：先以 0700 建目录把子文件写完，再去掉特殊位改成 0o550
        let (a, b) = review_pair();
        a.put_dir("/srv/src/ro_pkg", 0o2550, "ops:ops", 10);
        a.put_file("/srv/src/ro_pkg/readme.md", b"doc", 0o440, 10, 10);
        b.put_dir("/data/dst/ro_pkg", 0o755, "ops:ops", 5);

        let mut s = review_session(
            "zt_h10_rename",
            &["ro_pkg"],
            RsyncPreserveOptions {
                preserve_mtime: true,
                preserve_permissions: true,
            },
        );
        s.set_top_decision(
            "ro_pkg",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(
                "ro_pkg_copy".to_owned(),
            )),
        );
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await;
        assert_eq!(st, DirectJobState::Done);
        assert_eq!(b.node("/data/dst/ro_pkg_copy").unwrap().mode, 0o550);
        assert_eq!(
            b.node("/data/dst/ro_pkg_copy/readme.md").unwrap().bytes,
            b"doc"
        );

        // 2. 未开启保留权限时：新建顶层目录保持目标端默认权限（0o755）
        let (a2, b2) = review_pair();
        a2.put_dir("/srv/src/secret", 0o700, "ops:ops", 10);
        a2.put_file("/srv/src/secret/key.txt", b"k", 0o600, 10, 10);
        let mut s2 = review_session(
            "zt_h10_off",
            &["secret"],
            RsyncPreserveOptions {
                preserve_mtime: false,
                preserve_permissions: false,
            },
        );
        assert_eq!(
            s2.run(
                &DirectRouteCache::new(),
                a2.as_ref(),
                &ea,
                b2.as_ref(),
                &eb,
                &|_| {}
            )
            .await,
            DirectJobState::Done
        );
        assert_eq!(b2.node("/data/dst/secret").unwrap().mode, 0o755);
    }

    /// H11：1,000 个顶层文件远端命令总次数必须有严格上限（批量落位而非逐文件往返），且 10,000 个顶层文件的准备与传输不卡顿。
    #[tokio::test]
    async fn h11_1000_top_files_command_budget_and_10000_top_files_fast_planning() {
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));

        // 1. 1,000 个顶层文件：全程双端总命令次数上限 <= 35（旧实现 > 1,015 次）
        {
            let (a, b) = review_pair();
            let mut tops = Vec::with_capacity(1_000);
            for i in 0..1_000usize {
                let name = format!("top_{i:04}.txt");
                a.put_file(&format!("/srv/src/{name}"), b"payload", 0o644, 10, 10);
                tops.push(name);
            }
            let top_refs: Vec<&str> = tops.iter().map(String::as_str).collect();
            let mut s = review_session("zt_h11_1k", &top_refs, RsyncPreserveOptions::default());
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert_eq!(st, DirectJobState::Done);
            assert_eq!(s.snapshot().done_files, 1_000);
            let total_cmds =
                a.exec_calls.load(Ordering::SeqCst) + b.exec_calls.load(Ordering::SeqCst);
            assert!(
                total_cmds <= 35,
                "1000 个顶层文件必须批量执行，双端总远端命令数预期 <= 35，实际 {total_cmds}"
            );
        }

        // 2. 10,000 个顶层文件：按顶层名预分组消除 O(N^2) 后，完整准备与内存假传输必须在 3 秒内跑完
        {
            let (a, b) = review_pair();
            let mut tops = Vec::with_capacity(10_000);
            for i in 0..10_000usize {
                let name = format!("item_{i:05}.bin");
                a.put_file(&format!("/srv/src/{name}"), b"x", 0o644, 10, 10);
                tops.push(name);
            }
            let top_refs: Vec<&str> = tops.iter().map(String::as_str).collect();
            let started = std::time::Instant::now();
            let mut s = review_session("zt_h11_10k", &top_refs, RsyncPreserveOptions::default());
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            let elapsed = started.elapsed();
            assert_eq!(st, DirectJobState::Done);
            assert_eq!(s.snapshot().done_files, 10_000);
            let total_cmds =
                a.exec_calls.load(Ordering::SeqCst) + b.exec_calls.load(Ordering::SeqCst);
            assert!(
                total_cmds <= 85,
                "10000 个顶层文件双端总远端命令数预期 <= 85，实际 {total_cmds}"
            );
            assert!(
                elapsed < Duration::from_secs(3),
                "10000 个顶层文件准备与执行不应卡顿，实际耗时 {elapsed:?}"
            );
        }
    }

    /// H16：分几趟传时，百分比要按整个任务算。
    #[tokio::test]
    async fn review_h16_percent_covers_the_whole_job() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/d1/1.txt", b"1111", 0o644, 10, 10);
        a.put_file("/srv/src/d2/2.txt", b"2222", 0o644, 10, 10);
        b.put_dir("/data/dst/d1", 0o755, "ops:ops", 5);
        b.put_dir("/data/dst/d2", 0o755, "ops:ops", 5);
        let mut s = review_session("zt_h16", &["d1", "d2"], RsyncPreserveOptions::default());
        s.stage_limits.bytes = 4;
        s.set_top_decision(
            "d1",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
        );
        s.set_top_decision(
            "d2",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
        );
        let frames: Mutex<Vec<(u64, Option<u8>)>> = Mutex::new(Vec::new());
        let state_events: Mutex<Vec<(DirectJobState, u64, bool)>> = Mutex::new(Vec::new());
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let st = s
            .run_with_callbacks(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                None,
                Some(&|snap| {
                    state_events.lock().unwrap().push((
                        snap.state,
                        snap.total_bytes,
                        snap.route.is_some(),
                    ));
                }),
                &|f| {
                    frames
                        .lock()
                        .unwrap()
                        .push((f.transferred_bytes, f.percent));
                },
            )
            .await;
        assert_eq!(st, DirectJobState::Done);
        assert_eq!(*frames.lock().unwrap(), [(4, Some(50)), (8, Some(100))]);

        let events = state_events.lock().unwrap();
        assert!(
            events.contains(&(DirectJobState::Transferring, 8, true)),
            "开传前必须先把总大小与方向发给界面: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|(st, total, has_route)| *st == DirectJobState::Verifying
                    && *total == 8
                    && *has_route),
            "进入核对时必须先把 Verifying 状态发给界面: {events:?}"
        );
    }

    /// H12.1 & H12.2：连接仍在线时，扫描超时与普通命令超时必须报失败并写明哪一步超时（绝不转「状态未知」）；
    /// 传输失败后在线停不掉进程也必须进「需要处理 · 进程状态未确认」而非「状态未知」。
    #[tokio::test]
    async fn h12_1_and_h12_2_connected_timeouts_and_unstopped_procs_never_enter_status_unknown() {
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));

        // 1. 扫描阶段超时（两边连接仍在线）-> NeedsAttention(DIRECT_STEP_TIMEOUT)，写明扫描步骤，绝不是 StatusUnknown
        {
            let (a, b) = review_pair();
            a.put_file("/srv/src/f.txt", b"hello", 0o644, 10, 10);
            *a.timeout_op_marker.lock().unwrap() = Some("# zt-op: scan-tree\n".to_owned());
            let mut s = review_session(
                "zt_h12_scan_to",
                &["f.txt"],
                RsyncPreserveOptions::default(),
            );
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert_ne!(st, DirectJobState::StatusUnknown);
            match st {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_STEP_TIMEOUT);
                    assert!(
                        r.zh().contains("srv-a") && r.zh().contains("扫描文件列表"),
                        "应写明哪台主机、哪一步超时: {}",
                        r.zh()
                    );
                }
                other => panic!("expected NeedsAttention(DIRECT_STEP_TIMEOUT), got {other:?}"),
            }
        }

        // 2. 普通命令超时（例如创建目标端临时目录超时，连接仍在线）-> NeedsAttention(DIRECT_STEP_TIMEOUT)，写明创建临时目录
        {
            let (a, b) = review_pair();
            a.put_file("/srv/src/f.txt", b"hello", 0o644, 10, 10);
            *b.timeout_op_marker.lock().unwrap() = Some("# zt-op: prepare-temp-dir\n".to_owned());
            let mut s =
                review_session("zt_h12_cmd_to", &["f.txt"], RsyncPreserveOptions::default());
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert_ne!(st, DirectJobState::StatusUnknown);
            match st {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_STEP_TIMEOUT);
                    assert!(
                        r.zh().contains("srv-b") && r.zh().contains("创建目标端临时目录"),
                        "应写明哪一步超时: {}",
                        r.zh()
                    );
                }
                other => panic!("expected NeedsAttention(DIRECT_STEP_TIMEOUT), got {other:?}"),
            }
        }

        // 3. H12.2：传输失败后停不掉进程，但两边连接仍在线 -> NeedsAttention(DIRECT_PROCESS_STOP_UNCONFIRMED)，写明真实主机名，绝不是 StatusUnknown
        {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/1.txt", b"111", 0o644, 10, 10);
            a.put_file("/srv/src/dir/2.txt", b"222", 0o644, 10, 10);
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
                exit_code: 23,
                stderr: "read error".to_owned(),
            };
            a.refuse_stop_task.store(true, Ordering::SeqCst);
            let mut s = review_session("zt_h12_unconf", &["dir"], RsyncPreserveOptions::default());
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert_ne!(st, DirectJobState::StatusUnknown);
            assert!(s.process_stop_unconfirmed());
            match st {
                DirectJobState::NeedsAttention(r) => {
                    assert_eq!(r.key(), rk::DIRECT_PROCESS_STOP_UNCONFIRMED);
                    assert!(
                        r.zh().contains("srv-a"),
                        "应指明未确认停进程的主机名: {}",
                        r.zh()
                    );
                }
                other => panic!("expected DIRECT_PROCESS_STOP_UNCONFIRMED, got {other:?}"),
            }
        }
    }

    /// H13.1、H13.2、H13.4、H13.6：
    /// - H13.1：建好临时目录、尚未开始 rsync 时失败或取消，临时目录立即清理；若当时未清掉，移除记录时也会清；
    /// - H13.2：移除记录时，仅源端断开但目标端在线能正常清掉目标临时目录且不误报「目标服务器未连接」；删除失败时明确返回 `DIRECT_TEMP_CLEANUP_FAILED` 提示；
    /// - H13.4：`run-rsync` 流式通道不设 24 小时总时限（`idle_timeout == None`）；
    /// - H13.6：`48_234_496` 字节的完成核对摘要格式化为 `"46.0 MB"`。
    #[tokio::test]
    async fn h13_1_h13_2_h13_4_h13_6_temp_cleanup_remove_messages_no_24h_cap_and_human_bytes() {
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));

        // H13.6：48_234_496 字节 -> 46.0 MB
        let sum = verified_count_and_size_summary(1, 48_234_496);
        assert!(
            sum.zh().contains("46.0 MB") && !sum.zh().contains("48234496"),
            "完成核对摘要应使用人类可读大小: {}",
            sum.zh()
        );

        // H13.4：正常完成一次传输后，`last_rsync_idle_timeout` 必须是 `Some(None)`（无 24 小时硬上限）
        {
            let (a, b) = review_pair();
            a.put_file("/srv/src/ok.bin", b"data", 0o644, 10, 10);
            let mut s = review_session("zt_h13_4", &["ok.bin"], RsyncPreserveOptions::default());
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert_eq!(st, DirectJobState::Done);
            assert_eq!(
                *a.last_rsync_idle_timeout.lock().unwrap(),
                Some(None),
                "rsync 流式执行不能再传 24 小时总时限"
            );
        }

        // H13.1a：建好临时目录后、尚未启动 rsync 前失败（例如 exclusive-mkdir 撞上抢先目录 TAKEN）-> 临时目录必须被清掉！
        {
            let (a, b) = review_pair();
            a.put_dir("/srv/src/newdir", 0o755, "ops:ops", 10);
            a.put_file("/srv/src/newdir/a.txt", b"a", 0o644, 10, 10);
            *b.race_mkdir_target.lock().unwrap() = Some("/data/dst/newdir".to_owned());
            let mut s = review_session("zt_h13_1a", &["newdir"], RsyncPreserveOptions::default());
            let tmp_path = s.snapshot().temp_dir;
            let st = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert!(matches!(st, DirectJobState::NeedsAttention(_)));
            assert!(
                b.node(&tmp_path).is_none(),
                "尚未开始 rsync 就失败时，已建好的临时目录必须立即清掉"
            );
            assert!(!s.temp_dir_prepared());
        }

        // H13.1b & H13.2：建好临时目录后尚未开始 rsync，当时目标清理暂未成功（`temp_dir_prepared == true`）：
        // 1) 移除记录时即使源服务器已断开、只要目标服务器在线，就能清掉目标临时目录，绝不误报「目标未连接」；
        // 2) 若目标端 `rm -rf` 失败，必须返回 `Some(Reason(DIRECT_TEMP_CLEANUP_FAILED))` 提示用户！
        {
            let (a, b) = review_pair();
            a.put_dir("/srv/src/newdir", 0o755, "ops:ops", 10);
            a.put_file("/srv/src/newdir/a.txt", b"a", 0o644, 10, 10);
            *b.race_mkdir_target.lock().unwrap() = Some("/data/dst/newdir".to_owned());
            b.fail_remove_temp_dir.store(true, Ordering::SeqCst);
            let mut s = review_session("zt_h13_1b", &["newdir"], RsyncPreserveOptions::default());
            let tmp_path = s.snapshot().temp_dir;
            let _ = s
                .run(
                    &DirectRouteCache::new(),
                    a.as_ref(),
                    &ea,
                    b.as_ref(),
                    &eb,
                    &|_| {},
                )
                .await;
            assert!(
                b.node(&tmp_path).is_some() && s.temp_dir_prepared(),
                "清理失败时 temp_dir_prepared 必须保持 true 以便移除时继续清"
            );

            // 源端已断开，目标端仍拒绝删除 -> 移除时返回 DIRECT_TEMP_CLEANUP_FAILED 提示，绝不误报目标未连接
            a.disconnect();
            let warn = s
                .cleanup_before_remove_or_relay(None, "srv-a", Some(b.as_ref()), "srv-b")
                .await
                .expect("进程未启动时应允许移除并提示清理失败")
                .expect("删除临时目录失败必须给出明确提示");
            assert_eq!(warn.key(), rk::DIRECT_TEMP_CLEANUP_FAILED);
            assert!(warn.zh().contains("srv-b"));

            // 目标端恢复可删、源端依然断开 -> 再次清理成功返回 Ok(None) 且目标临时目录彻底删除！
            s.temp_dir_prepared = true;
            b.fail_remove_temp_dir.store(false, Ordering::SeqCst);
            let clean_ok = s
                .cleanup_before_remove_or_relay(None, "srv-a", Some(b.as_ref()), "srv-b")
                .await
                .expect("源端未连、目标在线时清理应成功");
            assert!(clean_ok.is_none());
            assert!(b.node(&tmp_path).is_none());
        }
    }

    // ---- U80 二审复现 ----

    /// J1：合并进已有目录，传到一半点取消（文件已经开始传、还没落盘）。之后用户自己在目标放了同名文件，
    /// 再点重试必须先问，不能直接盖掉。
    #[tokio::test]
    async fn review2_j1_file_placed_after_cancel_is_never_overwritten_silently() {
        for pre_existing in [false, true] {
            let (a, b) = review_pair();
            a.put_file("/srv/src/dir/big.iso", b"from-source", 0o644, 10, 10);
            b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
            if pre_existing {
                b.put_file("/data/dst/dir/big.iso", b"old", 0o644, 5, 5);
            }
            let mut s = review_session("zt_j1", &["dir"], RsyncPreserveOptions::default());
            s.set_top_decision(
                "dir",
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite),
            );
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::HangWithLiveProcesses;
            let chan = s.channel_cancel_handle();
            let a2 = Arc::clone(&a);
            let interrupt = async move {
                while a2.rsync_invocations.lock().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                chan.store(true, Ordering::SeqCst);
            };
            let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
            let cache = DirectRouteCache::new();
            let (_, ()) = tokio::join!(
                s.run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {}),
                interrupt
            );
            assert_eq!(
                s.cancel(a.as_ref(), b.as_ref()).await,
                DirectJobState::Cancelled
            );
            *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;

            // 取消之后，用户自己放了一份
            b.put_file("/data/dst/dir/big.iso", b"users-own-file", 0o644, 900, 900);
            let st = review_retry(&mut s, &a, &b).await;
            assert_eq!(
                b.node("/data/dst/dir/big.iso").unwrap().bytes,
                b"users-own-file",
                "取消之后用户自己放的文件被直接覆盖（原来就有={pre_existing}），状态 {st:?}"
            );
            assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        }
    }

    /// J2：「合并，同名跳过」时，扫描之后、rsync 之前别人放进来同大小的文件，rsync 会跳过它，
    /// 收尾核对不能把它算成自己传好的。
    #[tokio::test]
    async fn review2_j2_verify_never_claims_a_file_rsync_did_not_send() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/dir/f.txt", b"MINE", 0o644, 10, 10);
        b.put_dir("/data/dst/dir", 0o755, "ops:ops", 5);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::NoOpExitZero;
        let mut s = review_session("zt_j2", &["dir"], RsyncPreserveOptions::default());
        s.set_top_decision(
            "dir",
            DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting),
        );
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let cache = DirectRouteCache::new();
        let b2 = Arc::clone(&b);
        let placed = AtomicBool::new(false);
        let on_state = move |snap: DirectJobSnapshot| {
            if snap.state == DirectJobState::Transferring && !placed.swap(true, Ordering::SeqCst) {
                b2.put_file("/data/dst/dir/f.txt", b"THEM", 0o644, 700, 700);
            }
        };
        let st = s
            .run_with_callbacks(
                &cache,
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                None,
                Some(&on_state),
                &|_| {},
            )
            .await;
        assert_eq!(b.node("/data/dst/dir/f.txt").unwrap().bytes, b"THEM");
        assert_ne!(st, DirectJobState::Done, "别人的文件被算成自己传好的");
    }

    /// J3：落位被抢占、同时又确认不了旧进程停没停时，答完同名询问也不能直接开新的 rsync。
    #[tokio::test]
    async fn review2_j3_answering_conflict_never_starts_rsync_while_unconfirmed() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/f.txt", b"mine", 0o644, 10, 10);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::RaceCreateTargetBeforeLink {
            abs_target_file: "/data/dst/f.txt".to_owned(),
            raced_bytes: b"other".to_vec(),
        };
        b.refuse_stop_task.store(true, Ordering::SeqCst);
        let mut s = review_session("zt_j3", &["f.txt"], RsyncPreserveOptions::default());
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let cache = DirectRouteCache::new();
        let st = s
            .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
            .await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        assert!(s.process_stop_unconfirmed());
        assert_eq!(s.pending_top_conflicts().len(), 1);
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        let before = a.rsync_invocations.lock().unwrap().len();
        // 界面答完同名询问后走的就是这条路
        s.set_top_decision(
            "f.txt",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Overwrite),
        );
        let st = s
            .run(&cache, a.as_ref(), &ea, b.as_ref(), &eb, &|_| {})
            .await;
        assert_eq!(
            a.rsync_invocations.lock().unwrap().len(),
            before,
            "旧进程还没确认停掉就开了新的 rsync，状态 {st:?}"
        );
    }

    /// J4：选了改名，重试时原来的同名文件已经不在了，仍然要传到改名后的位置。
    #[tokio::test]
    async fn review2_j4_rename_choice_survives_when_original_disappears() {
        let (a, b) = review_pair();
        a.put_file("/srv/src/a.txt", b"src1", 0o644, 10, 10);
        b.put_file("/data/dst/a.txt", b"KEEP", 0o644, 5, 5);
        let mut s = review_session("zt_j4", &["a.txt"], RsyncPreserveOptions::default());
        s.set_top_decision(
            "a.txt",
            DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(
                "a-copy.txt".to_owned(),
            )),
        );
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 23,
            stderr: "boom".to_owned(),
        };
        let (ea, eb) = (ep("srv-a", "198.51.100.1"), ep("srv-b", "198.51.100.2"));
        let st = s
            .run(
                &DirectRouteCache::new(),
                a.as_ref(),
                &ea,
                b.as_ref(),
                &eb,
                &|_| {},
            )
            .await;
        assert!(matches!(st, DirectJobState::NeedsAttention(_)));
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::Normal;
        b.fs.lock().unwrap().remove("/data/dst/a.txt");
        let st = review_retry(&mut s, &a, &b).await;
        assert_eq!(st, DirectJobState::Done);
        assert!(
            b.node("/data/dst/a.txt").is_none(),
            "选了改名，重试却用原名写了一份"
        );
        assert_eq!(b.node("/data/dst/a-copy.txt").unwrap().bytes, b"src1");
    }
}
