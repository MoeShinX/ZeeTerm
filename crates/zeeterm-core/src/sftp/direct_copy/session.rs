//! P2 直传会话状态机：目标符号链接目录拦截、流式执行、`ZT_TASK` 双端进程停止、粘性取消标记、
//! 断线「状态未知」与重连检查、完成记录续传以及 `TargetLocks` 互斥占用。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::{Reason, reason_keys as rk};
use crate::sftp::direct_copy::DirectHost;
use crate::sftp::direct_copy::command::{
    PlannedSourceItem, RsyncCommandParams, RsyncPassMode, RsyncPreserveOptions,
    build_rsync_command, encode_files_from_zero, filter_files_from_entries, temp_dir_for_task,
    validate_absolute_remote_path, validate_task_tag,
};
use crate::sftp::direct_copy::journal::{DirectCopyJournal, JournalRecord};
use crate::sftp::direct_copy::ledger::{
    CompletionLedger, EntryKindTag, ExistingFilePolicy, FileStamp, PreTargetRecord,
};
use crate::sftp::direct_copy::probe::{
    DIRECT_PROBE_BUDGET, DirectDirection, DirectEndpointSpec, DirectProbeOutcome, DirectRoute,
    DirectRouteCache, resolve_direct_route,
};
use crate::sftp::direct_copy::progress::{
    ProgressFrame, ProgressStreamEvent, ProgressStreamParser, classify_rsync_exit,
};
use crate::sftp::direct_copy::ssh_config::build_temp_ssh_config;
use crate::sftp::direct_copy::DIRECT_STREAM_TAIL_BYTES;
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

    /// 是否允许点「改用本机中转」。`StatusUnknown` 严禁改中转（服务器上可能还在写同一个目标）。
    pub fn can_switch_to_relay(&self) -> bool {
        matches!(self, Self::NeedsAttention(_))
    }

    /// 是否允许从队列单条移除。`StatusUnknown` 期间严禁直接移除（须走「不再跟踪」二次确认）。
    pub fn can_remove(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::Cancelled | Self::Skipped | Self::NeedsAttention(_)
        )
    }

    /// 是否属于 U78「历史」组（「清除历史」只清这一组，绝不清 `StatusUnknown` 与 `NeedsAttention`）。
    pub fn is_history(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Skipped)
    }

    /// 是否提供「不再跟踪」（仅在 `StatusUnknown` 时显示，点后弹「服务器上可能还在传」确认框）。
    pub fn can_abandon_tracking(&self) -> bool {
        matches!(self, Self::StatusUnknown)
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

/// 在单台服务器上按 `ZT_TASK=<task_tag>`（及可选已知 `known_pid`）查找并终止进程（P2「取消」第 1、2 条）：
/// - 发信号前严格核对 `/proc/<pid>/environ` 中存在精确的 `ZT_TASK=<task_tag>`，防止 PID 被别的程序复用后误杀；
/// - 先发 `TERM`，轮询最多 `term_grace`（默认 5 秒）；仍未退出的再次核对 `PID + ZT_TASK` 后发 `KILL` 并确认退出。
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
        .max(50);
    // 分成最多 25 次轮询（生产 5000ms -> 每次 200ms；单测 60ms -> 每次 ~20ms）
    let polls = 25u64;
    let sleep_secs_str = if grace_ms >= 1000 {
        "0.2".to_owned()
    } else {
        "0.02".to_owned()
    };
    let max_iters = if grace_ms >= 1000 {
        polls
    } else {
        (grace_ms / 20).max(1)
    };
    let pid_hint = known_pid.map(|p| p.to_string()).unwrap_or_default();

    let script = format!(
        concat!(
            "# zt-op: stop-task\n",
            "LC_ALL=C\n",
            "export LC_ALL\n",
            "tag={quoted_tag}\n",
            "hint={quoted_pid}\n",
            "if [ ! -d /proc ]; then printf 'STOP_RESULT=UNCONFIRMED\\n'; exit 0; fi\n",
            "has_tag() {{\n",
            "  p=\"$1\"\n",
            "  [ \"$p\" = \"$$\" ] && return 1\n",
            "  [ -r \"/proc/$p/environ\" ] || return 1\n",
            "  tr '\\0' '\\n' <\"/proc/$p/environ\" 2>/dev/null | grep -Fx -- \"ZT_TASK=$tag\" >/dev/null 2>&1\n",
            "}}\n",
            "find_matching() {{\n",
            "  found=''\n",
            "  if [ -n \"$hint\" ] && has_tag \"$hint\"; then found=\"$hint\"; fi\n",
            "  for envf in /proc/[0-9]*/environ; do\n",
            "    [ -r \"$envf\" ] || continue\n",
            "    p=${{envf#/proc/}}\n",
            "    p=${{p%/environ}}\n",
            "    if [ \"$p\" != \"$hint\" ] && has_tag \"$p\"; then\n",
            "      found=\"$found $p\"\n",
            "    fi\n",
            "  done\n",
            "  printf '%s' \"$found\"\n",
            "}}\n",
            "pids=$(find_matching)\n",
            "if [ -z \"$pids\" ]; then printf 'STOP_RESULT=STOPPED\\n'; exit 0; fi\n",
            "for p in $pids; do\n",
            "  if has_tag \"$p\"; then kill -TERM \"$p\" 2>/dev/null || true; fi\n",
            "done\n",
            "i=0\n",
            "while [ \"$i\" -lt {max_iters} ]; do\n",
            "  pids=$(find_matching)\n",
            "  if [ -z \"$pids\" ]; then printf 'STOP_RESULT=STOPPED\\n'; exit 0; fi\n",
            "  sleep {sleep_secs} 2>/dev/null || sleep 1\n",
            "  i=$((i + 1))\n",
            "done\n",
            "pids=$(find_matching)\n",
            "for p in $pids; do\n",
            "  if has_tag \"$p\"; then kill -KILL \"$p\" 2>/dev/null || true; fi\n",
            "done\n",
            "j=0\n",
            "while [ \"$j\" -lt 5 ]; do\n",
            "  pids=$(find_matching)\n",
            "  if [ -z \"$pids\" ]; then printf 'STOP_RESULT=STOPPED\\n'; exit 0; fi\n",
            "  sleep {sleep_secs} 2>/dev/null || true\n",
            "  j=$((j + 1))\n",
            "done\n",
            "if [ -z \"$(find_matching)\" ]; then\n",
            "  printf 'STOP_RESULT=STOPPED\\n'\n",
            "else\n",
            "  printf 'STOP_RESULT=UNCONFIRMED\\n'\n",
            "fi\n",
        ),
        quoted_tag = shell_quote(task_tag),
        quoted_pid = shell_quote(&pid_hint),
        max_iters = max_iters,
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
///
/// 一旦任何一级路径是符号链接，立即拒绝，避免 `rsync` 删掉用户的符号链接换成真目录或顺着链接写到目录外。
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
        // 对每个要进入或写入的相对子目录，把它到 target_root 之间的每一级都加进检查列表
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

    // 分批检查（每批最多 200 条路径，兼容上万个文件的深目录树）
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
            return Err(SessionStepError::Disconnected);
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

pub(crate) enum SessionStepError {
    Failed(Reason),
    Cancelled,
    Disconnected,
}

/// 在远端扫描 `root` 下指定的 `top_entries`，返回所有节点（文件、目录、符号链接、特殊文件）的快照。
async fn scan_remote_entries(
    host: &dyn DirectHost,
    host_label: &str,
    root: &str,
    top_entries: &[String],
    cancel: &AtomicBool,
) -> Result<Vec<RemoteTreeEntry>, SessionStepError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SessionStepError::Cancelled);
    }
    if host.is_closed() {
        return Err(SessionStepError::Disconnected);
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

    // 用 find -printf 输出 NUL 分隔的记录：类型\0相对路径\0大小\0mtime_sec\0ctime_sec\0
    // 即使文件名里包含换行符 \n、空格、引号、$() 也能无损解析！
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

    let cap = host
        .exec_script(&script, Duration::from_secs(60), cancel)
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
                    .with("detail", "tree scan failed"),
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
                format!("在 {host_label} 上读取文件列表失败：{}", cap.stderr.trim()),
            )
            .with("host", host_label)
            .with("detail", cap.stderr.trim().to_owned()),
        ));
    }

    parse_nul_scan_output(&cap.stdout)
}

fn parse_nul_scan_output(stdout: &str) -> Result<Vec<RemoteTreeEntry>, SessionStepError> {
    let fields: Vec<&str> = stdout.split('\0').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 5 <= fields.len() {
        let kind_code = fields[i].trim_matches('\n');
        if kind_code.is_empty() {
            i += 1;
            continue;
        }
        let rel = fields[i + 1].trim_start_matches("./").to_owned();
        let size: u64 = fields[i + 2].trim().parse().unwrap_or(0);
        let mtime_sec: i64 = fields[i + 3].trim().parse().unwrap_or(0);
        let ctime_sec: i64 = fields[i + 4].trim().parse().unwrap_or(0);
        i += 5;

        if rel.is_empty() {
            continue;
        }
        let kind = match kind_code {
            "F" => EntryKindTag::File,
            "D" => EntryKindTag::Dir,
            "L" => EntryKindTag::Symlink,
            _ => EntryKindTag::Special,
        };
        let stamp = (kind == EntryKindTag::File).then_some(FileStamp {
            size,
            mtime_sec,
            mtime_nsec: 0,
            ctime_sec,
            ctime_nsec: 0,
        });
        out.push(RemoteTreeEntry {
            rel_path: rel,
            kind,
            stamp,
        });
    }
    Ok(out)
}

/// 单个直传任务会话（管理锁、粘性取消标记、进程查停、完成记录、断线重连和临时目录生命周期）。
pub struct DirectCopySession {
    task_tag: String,
    input: DirectTransferInput,
    target_server_key: String,
    temp_dir: String,
    locks: Arc<TargetLocks>,
    held_guards: Vec<TargetGuard>,
    journal: Option<Arc<DirectCopyJournal>>,
    term_grace: Duration,

    state: DirectJobState,
    /// P2「取消」第 4 条：粘性取消标记——断线、重连、状态变化绝不清掉它；只有用户之后显式点「重试」才清除。
    cancel_requested: bool,
    channel_cancel: Arc<AtomicBool>,
    route: Option<DirectRoute>,
    runner_pid: Option<u32>,
    remote_started: bool,

    initial_top_kinds: HashMap<String, EntryKindTag>,
    initial_targets: HashMap<String, PreTargetRecord>,
    initial_snapshot_recorded: bool,
    ledger: CompletionLedger,

    total_files: u64,
    done_files: u64,
    skipped_files: u64,
    total_bytes: u64,
    done_bytes: u64,
    skipped_bytes: u64,
    percent: Option<u8>,
    speed_bps: Option<u64>,
    eta_secs: Option<u64>,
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
            journal,
            term_grace: DEFAULT_TERM_GRACE,
            state: DirectJobState::Queued,
            cancel_requested: false,
            channel_cancel: Arc::new(AtomicBool::new(false)),
            route: None,
            runner_pid: None,
            remote_started: false,
            initial_top_kinds: HashMap::new(),
            initial_targets: HashMap::new(),
            initial_snapshot_recorded: false,
            ledger: CompletionLedger::new(),
            total_files: 0,
            done_files: 0,
            skipped_files: 0,
            total_bytes: 0,
            done_bytes: 0,
            skipped_bytes: 0,
            percent: None,
            speed_bps: None,
            eta_secs: None,
            notes: Vec::new(),
        })
    }

    /// 调整 `TERM -> KILL` 宽限时间（生产默认 5 秒；单测可设几十毫秒加速）。
    pub fn set_term_grace(&mut self, grace: Duration) {
        self.term_grace = grace;
    }

    pub fn state(&self) -> &DirectJobState {
        &self.state
    }

    pub fn cancel_requested(&self) -> bool {
        self.cancel_requested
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
            notes: self.notes.clone(),
        }
    }

    /// 在 `TargetLocks` 里占住本次任务的所有顶层目标路径（P2「目标占用」第 1、2 条）。
    ///
    /// 任一顶层目标被中转、上传、编辑器保存或另一条直传占着时，立即放掉已拿的部分并返回 `SftpError::TargetBusy`，绝不硬等。
    pub fn acquire_target_locks(&mut self) -> Result<(), SftpError> {
        if !self.held_guards.is_empty() {
            return Ok(());
        }
        let mut guards = Vec::with_capacity(self.input.top_entries.len());
        for top in &self.input.top_entries {
            let full_target = remote_path::join(&self.input.target_root, top.trim_matches('/'));
            match self
                .locks
                .try_acquire_remote(&self.target_server_key, &full_target)
            {
                Ok(g) => guards.push(g),
                Err(busy) => {
                    drop(guards);
                    return Err(busy);
                }
            }
        }
        self.held_guards = guards;
        Ok(())
    }

    fn release_locks_after_confirmed_stop(&mut self) {
        self.held_guards.clear();
        self.remote_started = false;
    }

    /// 连接断开通知（P2「断线和重连」第 1 条）：
    /// - 正在运行或取消中的任务一律进入 `StatusUnknown`（「状态未知，等待重连」），绝不写成已取消或失败；
    /// - 粘性 `cancel_requested` 原样保留，`TargetLocks` 写锁继续占着。
    pub fn mark_disconnected(&mut self) {
        self.channel_cancel.store(true, Ordering::SeqCst);
        if matches!(
            self.state,
            DirectJobState::Probing
                | DirectJobState::Preparing
                | DirectJobState::Transferring
                | DirectJobState::Verifying
                | DirectJobState::Cancelling
        ) {
            self.state = DirectJobState::StatusUnknown;
        }
    }

    /// 状态未知期间一直连不上，用户在确认框点确认「不再跟踪（服务器上可能还在传）」（P2「断线和重连」第 2 条 & 「目标占用」第 3 条）。
    pub fn abandon_tracking_confirmed(&mut self) -> bool {
        if !self.state.can_abandon_tracking() {
            return false;
        }
        self.held_guards.clear();
        self.remote_started = false;
        self.state = DirectJobState::Cancelled;
        true
    }

    /// 用户点击「取消」（P2「取消」第 1–4 条）：
    /// 1. 立即置粘性 `cancel_requested = true`（断线、重连都不清除），状态进 `Cancelling`，关闭活跃通道；
    /// 2. 在执行机与对端两台服务器上都按 `PID + ZT_TASK` 查停进程（`TERM` -> 5s -> `KILL`）；
    /// 3. 只有**两边都确认停了**，才清理临时目录、释放 `TargetLocks` 并进入 `Cancelled`；
    /// 4. 任一边断线确认不了，保持锁不放开并进入 `StatusUnknown`。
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

        if !self.remote_started {
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Cancelled;
            return self.state.clone();
        }

        self.state = DirectJobState::Cancelling;
        if self.stop_both_hosts(source_host, target_host).await {
            let _ = self.clean_target_temp_dir(target_host).await;
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Cancelled;
        } else {
            // 连接断了或确认不了进程退出：绝不放锁，转入状态未知等重连
            self.state = DirectJobState::StatusUnknown;
        }
        self.state.clone()
    }

    /// 重连成功后的恢复流程（P2「断线和重连」第 3–6 条）：
    /// 1. 先按 `ZT_TASK` 在两台服务器上找旧进程并停掉；任一端仍确认不了进程状态 -> 进 `NeedsAttention`（锁继续占着）；
    /// 2. 若有粘性取消标记 `cancel_requested == true` -> 清理临时目录、释放锁、报 `Cancelled`，**绝不重新开始传**；
    /// 3. 若没有取消标记 -> 走完整 P1 重新检测 + 源类型检查 + 完成记录逐项核对，无异常才继续传输，有异常进 `NeedsAttention`。
    pub async fn handle_reconnected(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        if !matches!(self.state, DirectJobState::StatusUnknown) {
            return self.state.clone();
        }

        // 第 3 条：重连后先按标识找旧进程，还在就停掉，确认两边都停了才往下走
        if !self.stop_both_hosts(source_host, target_host).await {
            let bad_host = if source_host.is_closed() {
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

        // 第 4 条：有粘性取消标记的，到此结束，清理后报「已取消」，绝不续传！
        if self.cancel_requested {
            let _ = self.clean_target_temp_dir(target_host).await;
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::Cancelled;
            return self.state.clone();
        }

        // 第 5、6 条：没有取消标记，完整重新检查并按完成记录续传
        self.execute_run(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            true,
            on_progress,
        )
        .await
    }

    /// 用户在失败 / 已取消 / 需要处理状态显式点击「重试直传」（唯一允许清掉 `cancel_requested` 的入口）。
    pub async fn retry(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> Result<DirectJobState, Reason> {
        if !self.state.can_retry() {
            return Err(Reason::new(
                rk::DIRECT_STATUS_UNKNOWN,
                "当前状态不能重试直传",
            ));
        }
        self.cancel_requested = false;
        self.channel_cancel = Arc::new(AtomicBool::new(false));
        Ok(self
            .execute_run(
                cache,
                source_host,
                source_spec,
                target_host,
                target_spec,
                true,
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
        self.channel_cancel = Arc::new(AtomicBool::new(false));
        self.execute_run(
            cache,
            source_host,
            source_spec,
            target_host,
            target_spec,
            false,
            on_progress,
        )
        .await
    }

    /// 改用本机中转前或移除失败记录时的清理（P2「续传和临时文件」与 P4 第 5 条）：
    /// - `StatusUnknown` 期间拒绝移除/改中转；
    /// - 先确认两边没有残留进程，再清理目标端隐藏临时目录；若此时目标未连接，返回提示告知用户残留目录位置。
    pub async fn cleanup_before_remove_or_relay(
        &mut self,
        source_host: &dyn DirectHost,
        target_host: &dyn DirectHost,
        target_label: &str,
    ) -> Result<Option<Reason>, Reason> {
        if !self.state.can_remove() {
            return Err(Reason::new(
                rk::DIRECT_STATUS_UNKNOWN,
                "状态未知期间不能移除记录或改用本机中转",
            ));
        }
        if self.remote_started && !self.stop_both_hosts(source_host, target_host).await {
            return Err(
                Reason::new(
                    rk::DIRECT_PROCESS_STOP_UNCONFIRMED,
                    format!("无法确认 {target_label} 上的直传进程已退出"),
                )
                .with("host", target_label),
            );
        }
        let leftover = if target_host.is_closed() {
            Some(
                Reason::new(
                    rk::DIRECT_TEMP_DIR_LEFTOVER,
                    format!(
                        "当前未连接 {target_label}，临时目录仍留在 {target_label}:{}",
                        self.temp_dir
                    ),
                )
                .with("host", target_label)
                .with("path", &self.temp_dir),
            )
        } else {
            let ok = self.clean_target_temp_dir(target_host).await;
            (!ok).then(|| {
                Reason::new(
                    rk::DIRECT_TEMP_DIR_LEFTOVER,
                    format!(
                        "未能自动清理临时目录，请检查 {target_label}:{}",
                        self.temp_dir
                    ),
                )
                .with("host", target_label)
                .with("path", &self.temp_dir)
            })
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
        s1 == ProcessStopStatus::ConfirmedStopped && s2 == ProcessStopStatus::ConfirmedStopped
    }

    async fn clean_target_temp_dir(&self, target_host: &dyn DirectHost) -> bool {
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
            if let Some(j) = &self.journal {
                let _ = j.record_cleaned(&self.task_tag, &self.target_server_key);
            }
        }
        ok
    }

    #[allow(clippy::too_many_lines)]
    async fn execute_run(
        &mut self,
        cache: &DirectRouteCache,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        is_resume: bool,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> DirectJobState {
        if self.cancel_requested {
            return self.cancel(source_host, target_host).await;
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

        // 1. P1 路由检测 / 身份确认（重连或重试强制清除旧缓存做完整 P1 重新检测；首次走带身份复核的缓存解析）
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
                return self.cancel(source_host, target_host).await;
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
                    .unwrap_or_else(|| {
                        Reason::new(rk::DIRECT_PROBE_TIMEOUT, "直传检测未通过")
                    });
                self.release_locks_after_confirmed_stop();
                self.state = DirectJobState::NeedsAttention(reason);
                return self.state.clone();
            }
        };
        self.route = Some(route.clone());

        // 2. 扫描源端与目标端，检查符号链接目录、源类型变化和完成记录对账
        self.state = DirectJobState::Preparing;
        let src_entries = match scan_remote_entries(
            source_host,
            &source_spec.label,
            &self.input.source_root,
            &self.input.top_entries,
            cancel_flag.as_ref(),
        )
        .await
        {
            Ok(list) => list,
            Err(err) => return self.handle_step_error(err, source_host, target_host).await,
        };

        // 验证顶层源条目存在且在重连/重试时类型未变（P2「断线和重连」第 5 条）
        let mut seen_tops: HashMap<String, EntryKindTag> = HashMap::new();
        for entry in &src_entries {
            let clean_top = entry.rel_path.trim_matches('/');
            if self
                .input
                .top_entries
                .iter()
                .any(|t| t.trim_matches('/') == clean_top)
            {
                seen_tops.insert(clean_top.to_owned(), entry.kind);
            }
        }
        for top in &self.input.top_entries {
            let clean = top.trim_matches('/');
            let Some(&kind_now) = seen_tops.get(clean) else {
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

        // 提取源端目录、普通文件与跳过的符号链接/特殊文件
        let mut src_dirs: Vec<String> = Vec::new();
        let mut ordered_files: Vec<String> = Vec::new();
        let mut source_stamps: HashMap<String, FileStamp> = HashMap::new();
        self.notes.clear();

        for entry in &src_entries {
            match entry.kind {
                EntryKindTag::Dir => src_dirs.push(entry.rel_path.clone()),
                EntryKindTag::File => {
                    if let Some(st) = entry.stamp {
                        ordered_files.push(entry.rel_path.clone());
                        source_stamps.insert(entry.rel_path.clone(), st);
                    }
                }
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
            }
        }

        // 红线检查：目标路径祖先及要写入的所有子目录上严禁存在符号链接目录！
        if let Err(err) = ensure_no_symlink_dirs_on_target(
            target_host,
            &target_spec.label,
            &self.input.target_root,
            &src_dirs,
            cancel_flag.as_ref(),
        )
        .await
        {
            return self.handle_step_error(err, source_host, target_host).await;
        }

        let dst_entries = match scan_remote_entries(
            target_host,
            &target_spec.label,
            &self.input.target_root,
            &self.input.top_entries,
            cancel_flag.as_ref(),
        )
        .await
        {
            Ok(list) => list,
            Err(err) => return self.handle_step_error(err, source_host, target_host).await,
        };

        let mut existing_target_dirs: HashSet<String> = HashSet::new();
        let mut current_targets: HashMap<String, (EntryKindTag, Option<FileStamp>)> =
            HashMap::new();
        for entry in &dst_entries {
            if entry.kind == EntryKindTag::Symlink && src_dirs.contains(&entry.rel_path) {
                let full_p = remote_path::join(&self.input.target_root, &entry.rel_path);
                self.release_locks_after_confirmed_stop();
                self.state = DirectJobState::NeedsAttention(
                    Reason::new(
                        rk::DIRECT_TARGET_SYMLINK_DIR,
                        format!(
                            "目标路径上存在符号链接目录（{full_p}），继续直传会改动或删除原有链接，已拒绝传输"
                        ),
                    )
                    .with("path", full_p),
                );
                return self.state.clone();
            }
            if entry.kind == EntryKindTag::Dir {
                existing_target_dirs.insert(entry.rel_path.clone());
            }
            current_targets.insert(entry.rel_path.clone(), (entry.kind, entry.stamp));
        }

        if !self.initial_snapshot_recorded {
            for (rel, &(kind, file_stamp)) in &current_targets {
                self.initial_targets
                    .insert(rel.clone(), PreTargetRecord { kind, file_stamp });
            }
            self.initial_snapshot_recorded = true;
        }

        // 完成记录四分支对账
        let plan = self.ledger.reconcile_for_retry(
            &ordered_files,
            &source_stamps,
            &self.initial_targets,
            &current_targets,
            self.input.existing_policy,
        );

        if !plan.attention_conflicts.is_empty() {
            let summary: Vec<String> = plan
                .attention_conflicts
                .iter()
                .take(4)
                .map(|c| format!("{} ({:?})", c.rel_path, c.kind))
                .collect();
            let detail = summary.join(", ");
            self.release_locks_after_confirmed_stop();
            self.state = DirectJobState::NeedsAttention(
                Reason::new(
                    rk::DIRECT_RECONNECT_TARGET_CHANGED,
                    format!("重连或重试前发现目标端文件已发生变化（{detail}），需要重新确认处理方式"),
                )
                .with("detail", detail),
            );
            return self.state.clone();
        }

        self.total_files = ordered_files.len() as u64;
        self.total_bytes = ordered_files
            .iter()
            .filter_map(|f| source_stamps.get(f).map(|s| s.size))
            .sum();
        self.done_files = plan.completed_files.len() as u64;
        self.done_bytes = plan.completed_files.iter().map(|(_, sz)| *sz).sum();
        self.skipped_files = plan.skipped_existing_files.len() as u64;
        self.skipped_bytes = plan.skipped_existing_files.iter().map(|(_, sz)| *sz).sum();

        for (modified_rel, _) in &plan.modified_source_retransfers {
            self.notes.push(
                Reason::new(
                    rk::DIRECT_NOTE_SOURCE_UPDATED,
                    format!("源文件在传输/重试期间有更新，已按新内容传输：{modified_rel}"),
                )
                .with("path", modified_rel),
            );
        }

        // 如果所有文件都已传完或跳过、且没有需要新建的目录，直接收尾核对完成！
        let new_dirs_needed: Vec<PlannedSourceItem> = src_dirs
            .iter()
            .filter(|d| !existing_target_dirs.contains(*d))
            .map(|d| PlannedSourceItem {
                rel_path: d.clone(),
                is_dir: true,
            })
            .collect();

        if plan.modified_source_retransfers.is_empty()
            && plan.normal_transfer_files.is_empty()
            && new_dirs_needed.is_empty()
        {
            let _ = self.clean_target_temp_dir(target_host).await;
            self.release_locks_after_confirmed_stop();
            self.state = if self.done_files == 0 && self.skipped_files > 0 {
                DirectJobState::Skipped
            } else {
                self.percent = Some(100);
                DirectJobState::Done
            };
            return self.state.clone();
        }

        // 3. 在目标端顺手清理同一父目录下超期 7 天的本机残留目录，再登记并预建本次隐藏临时目录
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

        self.state = DirectJobState::Transferring;
        self.remote_started = true;
        let base_done_bytes = self.done_bytes;

        // 4a. 先单独跑「源已更新的旧文件」这一趟（P2「完成记录」第 3 条：不带 --ignore-existing，带 --ignore-times，
        //     覆盖前一刻再次确认目标快照还是上一轮我们写的那份！）
        if !plan.modified_source_retransfers.is_empty() {
            let verify_targets = match scan_remote_entries(
                target_host,
                &target_spec.label,
                &self.input.target_root,
                &self.input.top_entries,
                cancel_flag.as_ref(),
            )
            .await
            {
                Ok(list) => list,
                Err(err) => return self.handle_step_error(err, source_host, target_host).await,
            };
            let latest_map: HashMap<String, (EntryKindTag, Option<FileStamp>)> = verify_targets
                .into_iter()
                .map(|e| (e.rel_path, (e.kind, e.stamp)))
                .collect();
            for (rel, expected_dst) in &plan.modified_source_retransfers {
                if latest_map.get(rel).copied() != Some((EntryKindTag::File, Some(*expected_dst))) {
                    self.state = DirectJobState::NeedsAttention(
                        Reason::new(
                            rk::DIRECT_RECONNECT_TARGET_CHANGED,
                            format!("覆盖前发现目标文件 {rel} 已被外部修改，已停止覆盖"),
                        )
                        .with("detail", rel.clone()),
                    );
                    let _ = self.stop_both_hosts(source_host, target_host).await;
                    self.release_locks_after_confirmed_stop();
                    return self.state.clone();
                }
            }

            let retransfer_items: Vec<PlannedSourceItem> = plan
                .modified_source_retransfers
                .iter()
                .map(|(rel, _)| PlannedSourceItem {
                    rel_path: rel.clone(),
                    is_dir: false,
                })
                .collect();
            let list_entries = filter_files_from_entries(
                &retransfer_items,
                &existing_target_dirs,
                self.input.preserve.preserve_permissions,
            );
            if let Err(err) = self
                .run_single_rsync_pass(
                    source_host,
                    source_spec,
                    target_host,
                    target_spec,
                    &route,
                    &list_entries,
                    RsyncPassMode::IgnoreTimes,
                    base_done_bytes,
                    on_progress,
                )
                .await
            {
                let attempted: Vec<String> = plan
                    .modified_source_retransfers
                    .iter()
                    .map(|(r, _)| r.clone())
                    .collect();
                self.harvest_completed_into_ledger(target_host, &target_spec.label, &attempted, &source_stamps)
                    .await;
                return self.handle_step_error(err, source_host, target_host).await;
            }
        }

        // 4b. 跑主传输清单（含要新建的目录与正常待传文件，已有目录绝不进列表！）
        if !plan.normal_transfer_files.is_empty() || !new_dirs_needed.is_empty() {
            let mut main_items = new_dirs_needed;
            for f in &plan.normal_transfer_files {
                main_items.push(PlannedSourceItem {
                    rel_path: f.clone(),
                    is_dir: false,
                });
            }
            let list_entries = filter_files_from_entries(
                &main_items,
                &existing_target_dirs,
                self.input.preserve.preserve_permissions,
            );
            let pass_mode = match self.input.existing_policy {
                ExistingFilePolicy::Skip => RsyncPassMode::IgnoreExisting,
                ExistingFilePolicy::Overwrite => RsyncPassMode::IgnoreTimes,
                ExistingFilePolicy::NeedsPrompt => RsyncPassMode::Normal,
            };
            let done_after_modified = base_done_bytes
                + plan
                    .modified_source_retransfers
                    .iter()
                    .filter_map(|(r, _)| source_stamps.get(r).map(|s| s.size))
                    .sum::<u64>();
            if let Err(err) = self
                .run_single_rsync_pass(
                    source_host,
                    source_spec,
                    target_host,
                    target_spec,
                    &route,
                    &list_entries,
                    pass_mode,
                    done_after_modified,
                    on_progress,
                )
                .await
            {
                let mut attempted: Vec<String> = plan
                    .modified_source_retransfers
                    .iter()
                    .map(|(r, _)| r.clone())
                    .collect();
                attempted.extend(plan.normal_transfer_files.clone());
                self.harvest_completed_into_ledger(target_host, &target_spec.label, &attempted, &source_stamps)
                    .await;
                return self.handle_step_error(err, source_host, target_host).await;
            }
        }

        // 5. 退出码为 0 后必须核对目标端文件数量与总大小（P0 红线 & P2「进度」：源中途变大退出码也是 0！）
        self.state = DirectJobState::Verifying;
        let verify_result = self
            .verify_and_update_ledger(
                source_host,
                &source_spec.label,
                target_host,
                &target_spec.label,
                &ordered_files,
                &plan.skipped_existing_files,
                &source_stamps,
                cancel_flag.as_ref(),
            )
            .await;

        match verify_result {
            Ok(()) => {
                let _ = self.clean_target_temp_dir(target_host).await;
                self.release_locks_after_confirmed_stop();
                self.percent = Some(100);
                self.state = DirectJobState::Done;
                self.state.clone()
            }
            Err(err) => self.handle_step_error(err, source_host, target_host).await,
        }
    }

    async fn prepare_target_temp_dir(
        &self,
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
            return Err(SessionStepError::Disconnected);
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
                    format!("在 {target_label} 上创建临时目录失败：{}", cap.stderr.trim()),
                )
                .with("host", target_label)
                .with("detail", cap.stderr.trim().to_owned()),
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_single_rsync_pass(
        &mut self,
        source_host: &dyn DirectHost,
        source_spec: &DirectEndpointSpec,
        target_host: &dyn DirectHost,
        target_spec: &DirectEndpointSpec,
        route: &DirectRoute,
        list_entries: &[String],
        pass_mode: RsyncPassMode,
        base_done_bytes: u64,
        on_progress: &(dyn Fn(ProgressFrame) + Send + Sync),
    ) -> Result<(), SessionStepError> {
        if list_entries.is_empty() {
            return Ok(());
        }
        let (runner, runner_label) = match route.direction {
            DirectDirection::Push => (source_host, source_spec.label.as_str()),
            DirectDirection::Pull => (target_host, target_spec.label.as_str()),
        };

        let raw_list =
            encode_files_from_zero(list_entries).map_err(SessionStepError::Failed)?;
        let hex_list = bytes_to_hex(&raw_list);

        // 查询执行机真实 $HOME 绝对路径，以便给 build_rsync_command 传入经过校验的绝对路径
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
            target_root: self.input.target_root.clone(),
            target_temp_dir: self.temp_dir.clone(),
            runner_ssh_config_path: cfg_path.clone(),
            runner_files_from_path: list_path.clone(),
            preserve: self.input.preserve,
            pass_mode,
            io_timeout_secs: self.input.io_timeout_secs.max(1),
        })
        .map_err(SessionStepError::Failed)?;

        let cfg_body = build_temp_ssh_config();
        // 在执行机上写 0600 临时 ssh 配置和 0600 NUL 分隔文件列表（十六进制解码还原任意字节含 \n 与 \0），
        // 导出 ZT_TASK 环境变量、启动 rsync、立即回报 PID，并保持输出直接连在 exec 通道上！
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
                "(umask 077; set -C; printf '%s' '{hex_list}' | sed 's/../\\\\x&/g' | xargs -0 printf '%b' > \"$lst\" 2>/dev/null) || exit 93\n",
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
            hex_list = hex_list,
            rsync_cmd = rsync_cmd,
        );

        let parser = Mutex::new(ProgressStreamParser::new());
        let seen_pid: Mutex<Option<u32>> = Mutex::new(None);
        let latest_frame: Mutex<Option<ProgressFrame>> = Mutex::new(None);

        let stream_res = runner
            .exec_script_streaming(
                &run_script,
                Duration::from_secs(24 * 3600),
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
                                ProgressStreamEvent::Progress(mut frame) => {
                                    frame.transferred_bytes =
                                        base_done_bytes.saturating_add(frame.transferred_bytes);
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

        if let Some(pid) = *seen_pid.lock().unwrap_or_else(|p| p.into_inner()) {
            self.runner_pid = Some(pid);
        }
        if let Some(frame) = latest_frame.lock().unwrap_or_else(|p| p.into_inner()).clone() {
            self.done_bytes = frame.transferred_bytes.min(self.total_bytes.max(frame.transferred_bytes));
            self.percent = frame.percent;
            self.speed_bps = frame.speed_bps;
            self.eta_secs = frame.eta_secs;
        }

        // 兜底删除执行机上的两个临时文件（以防通道中断）
        cleanup_runner_files(runner, &cfg_path, &list_path).await;

        let capture = match stream_res {
            Ok(c) => c,
            Err(_) => {
                if self.cancel_requested || cancel_flag.load(Ordering::SeqCst) {
                    return Err(SessionStepError::Cancelled);
                }
                return Err(SessionStepError::Disconnected);
            }
        };

        if self.cancel_requested || capture.cancelled || cancel_flag.load(Ordering::SeqCst) {
            return Err(SessionStepError::Cancelled);
        }
        if source_host.is_closed() || target_host.is_closed() {
            return Err(SessionStepError::Disconnected);
        }

        classify_rsync_exit(capture.exit_code, &capture.stderr_tail, capture.timed_out)
            .map_err(SessionStepError::Failed)
    }

    /// 中途中断或失败后，把这一轮实际已经完整落盘的新文件收进完成记录，供下次续传跳过。
    async fn harvest_completed_into_ledger(
        &mut self,
        target_host: &dyn DirectHost,
        target_label: &str,
        attempted_files: &[String],
        source_stamps_before: &HashMap<String, FileStamp>,
    ) {
        if target_host.is_closed() || attempted_files.is_empty() {
            return;
        }
        let never_cancel = AtomicBool::new(false);
        let Ok(dst_entries) = scan_remote_entries(
            target_host,
            target_label,
            &self.input.target_root,
            &self.input.top_entries,
            &never_cancel,
        )
        .await
        else {
            return;
        };
        let dst_map: HashMap<String, FileStamp> = dst_entries
            .into_iter()
            .filter_map(|e| (e.kind == EntryKindTag::File).then_some((e.rel_path, e.stamp?)))
            .collect();

        for rel in attempted_files {
            let (Some(&src_before), Some(&dst_after)) =
                (source_stamps_before.get(rel), dst_map.get(rel))
            else {
                continue;
            };
            // 目标大小必须与开始前源大小一致，并且（若开始前目标已有同名文件）目标快照已不是旧文件
            if dst_after.size != src_before.size {
                continue;
            }
            if let Some(pre) = self.initial_targets.get(rel) {
                if pre.file_stamp == Some(dst_after) {
                    continue;
                }
            }
            self.ledger
                .record_completed(rel.clone(), src_before, dst_after);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn verify_and_update_ledger(
        &mut self,
        source_host: &dyn DirectHost,
        source_label: &str,
        target_host: &dyn DirectHost,
        target_label: &str,
        ordered_files: &[String],
        skipped_existing: &[(String, u64)],
        source_stamps_before: &HashMap<String, FileStamp>,
        cancel: &AtomicBool,
    ) -> Result<(), SessionStepError> {
        let dst_entries = scan_remote_entries(
            target_host,
            target_label,
            &self.input.target_root,
            &self.input.top_entries,
            cancel,
        )
        .await?;
        let src_after_entries = scan_remote_entries(
            source_host,
            source_label,
            &self.input.source_root,
            &self.input.top_entries,
            cancel,
        )
        .await?;

        let dst_files: HashMap<String, FileStamp> = dst_entries
            .into_iter()
            .filter_map(|e| (e.kind == EntryKindTag::File).then_some((e.rel_path, e.stamp?)))
            .collect();
        let src_after_files: HashMap<String, FileStamp> = src_after_entries
            .into_iter()
            .filter_map(|e| (e.kind == EntryKindTag::File).then_some((e.rel_path, e.stamp?)))
            .collect();

        let skipped_set: HashSet<&str> = skipped_existing.iter().map(|(r, _)| r.as_str()).collect();
        let mut verified_files = 0u64;
        let mut verified_bytes = 0u64;
        let mut mismatches: Vec<String> = Vec::new();

        for rel in ordered_files {
            if skipped_set.contains(rel.as_str()) {
                continue;
            }
            let Some(&src_before) = source_stamps_before.get(rel) else {
                continue;
            };
            let expected_size = src_after_files
                .get(rel)
                .map(|s| s.size)
                .unwrap_or(src_before.size);
            match dst_files.get(rel) {
                Some(&dst_stamp) if dst_stamp.size == expected_size && dst_stamp.size == src_before.size => {
                    verified_files += 1;
                    verified_bytes = verified_bytes.saturating_add(dst_stamp.size);
                    self.ledger
                        .record_completed(rel.clone(), src_before, dst_stamp);
                }
                Some(&dst_stamp) => {
                    mismatches.push(format!(
                        "{rel} (target {} B vs source {} B)",
                        dst_stamp.size, expected_size
                    ));
                }
                None => {
                    mismatches.push(format!("{rel} (missing on target)"));
                }
            }
        }

        if !mismatches.is_empty() {
            let detail = mismatches
                .into_iter()
                .take(4)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(SessionStepError::Failed(
                Reason::new(
                    rk::DIRECT_RSYNC_PARTIAL_FAILURE,
                    format!("收尾核对文件数量或大小不一致：{detail}"),
                )
                .with("detail", detail),
            ));
        }

        self.done_files = verified_files;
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
            SessionStepError::Cancelled => self.cancel(source_host, target_host).await,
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
                        // 失败时保留目标端隐藏临时目录给重试续传用，但确认进程都停了以后放开 TargetLocks
                        self.release_locks_after_confirmed_stop();
                        self.state = DirectJobState::NeedsAttention(reason);
                    } else {
                        self.state = DirectJobState::StatusUnknown;
                    }
                } else {
                    self.release_locks_after_confirmed_stop();
                    self.state = DirectJobState::NeedsAttention(reason);
                }
                self.state.clone()
            }
        }
    }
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

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::ssh::BoxFuture;
    use crate::ssh::connection::{ExecCapture, ExecStreamCapture};

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FakeNode {
        kind: EntryKindTag,
        bytes: Vec<u8>,
        mode: u32,
        owner: String,
        mtime: i64,
        ctime: i64,
        link_target: Option<String>,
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
            }
        }
    }

    /// 模拟单次 `rsync` 运行时的注入动作（中途断网、部分失败、中途改大源文件、留挂起进程等）。
    enum RsyncBehavior {
        /// 真实模拟 `rsync` 的文件与目录写入、权限/mtime 规则、进度流与收尾。
        Normal,
        /// 发出进度和双端 `ZT_TASK` 进程后一直挂着，直到被取消或断线。
        HangWithLiveProcesses,
        /// 传完第一个文件后以退出码 23 失败（模拟第二个文件读失败或中途断流）。
        FailAfterFirstFile { exit_code: u32, stderr: String },
        /// `rsync` 按旧长度写完并退出 0，但源上的文件在传输途中被改大了（测试收尾大小核对拦截！）。
        GrowSourceMidFlight {
            abs_source_file: String,
            extra_bytes: Vec<u8>,
        },
    }

    struct FakeExecHost {
        key: String,
        epoch: AtomicU64,
        closed: AtomicBool,
        boot_id: Mutex<String>,
        home_dir: String,
        fs: Mutex<BTreeMap<String, FakeNode>>,
        /// 当前在这台假机器 `/proc` 里存活的 `(pid, task_tag)` 进程。
        procs: Mutex<Vec<(u32, String)>>,
        next_pid: AtomicU32,
        peer: Mutex<Option<std::sync::Weak<FakeExecHost>>>,
        rsync_behavior: Mutex<RsyncBehavior>,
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
                peer: Mutex::new(None),
                rsync_behavior: Mutex::new(RsyncBehavior::Normal),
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

    fn decode_hex(hex: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(hex.len() / 2);
        let bytes = hex.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            let s = std::str::from_utf8(&bytes[i..i + 2]).unwrap();
            out.push(u8::from_str_radix(s, 16).unwrap());
            i += 2;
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

                if script.starts_with("# zt-op: host-prereq\n") {
                    let bid = self.boot_id.lock().unwrap().clone();
                    return Ok(ok_cap(format!(
                        "OS=Linux\nHAS_SSH=1\nHAS_RSYNC=1\nRSYNC_LINE=rsync  version 3.5.0  protocol version 32\nBOOT_ID={bid}\nSSH_CONN=\n"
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
                            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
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

                if script.starts_with("# zt-op: scan-tree\n") {
                    let root = remote_path::normalize(&extract_quoted_var(script, "root=").unwrap());
                    let tops_line = script
                        .lines()
                        .find(|l| l.starts_with("for item in "))
                        .unwrap();
                    let raw_tops = &tops_line["for item in ".len()..tops_line.len() - "; do".len()];
                    let mut wanted_tops = Vec::new();
                    let mut rest = raw_tops;
                    while let Some(idx) = rest.find('\'') {
                        let s = &rest[idx..];
                        let val = extract_quoted_var(s, "").unwrap_or_default();
                        if !val.is_empty() {
                            wanted_tops.push(val);
                        }
                        if let Some(end) = s[1..].find('\'') {
                            rest = &s[1 + end + 1..];
                        } else {
                            break;
                        }
                    }

                    let fs = self.fs.lock().unwrap();
                    let mut out = String::new();
                    let root_prefix = if root == "/" {
                        "/".to_owned()
                    } else {
                        format!("{root}/")
                    };
                    for (path, node) in fs.iter() {
                        let Some(rel) = path.strip_prefix(&root_prefix) else {
                            continue;
                        };
                        if rel.is_empty() {
                            continue;
                        }
                        let matches_top = wanted_tops.iter().any(|t| {
                            rel == t || rel.starts_with(&format!("{t}/"))
                        });
                        if !matches_top {
                            continue;
                        }
                        let code = match node.kind {
                            EntryKindTag::File => "F",
                            EntryKindTag::Dir => "D",
                            EntryKindTag::Symlink => "L",
                            EntryKindTag::Special => "S",
                        };
                        out.push_str(&format!(
                            "{code}\0{rel}\0{}\0{}\0{}\0",
                            node.bytes.len(),
                            node.mtime,
                            node.ctime
                        ));
                    }
                    return Ok(ok_cap(out));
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

                if script.starts_with("# zt-op: remove-temp-dir\n") {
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
                    // node.mtime == 1 代表 7 天前；node.mtime >= 100 代表最近刚动过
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
            _wait: Duration,
            _tail_bytes: usize,
            cancel: &'a AtomicBool,
            on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
        ) -> BoxFuture<'a, Result<ExecStreamCapture, crate::error::ZeetermError>> {
            Box::pin(async move {
                assert!(script.starts_with("# zt-op: run-rsync\n"));
                if self.is_closed() {
                    return Err(crate::error::ZeetermError::Shell(Reason::new(
                        rk::CONNECTION_CLOSED,
                        "连接已断开",
                    )));
                }
                let tag = extract_quoted_var(script, "ZT_TASK=").unwrap();
                let hex = script
                    .lines()
                    .find(|l| l.contains("xargs -0"))
                    .and_then(|l| extract_quoted_var(l, "printf '%s' "))
                    .unwrap();
                let raw_list = decode_hex(&hex);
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

                // 解析源目录与目标目录（Push 模式下倒数第 2 个是本地源目录，最后 1 个是 user@host:dst）
                let after_sep = rsync_line.split(" -- ").nth(1).unwrap();
                let src_root = extract_quoted_var(after_sep, "").unwrap();
                let second_start = after_sep.find("' ").unwrap() + 2;
                let dst_spec = extract_quoted_var(&after_sep[second_start..], "").unwrap();
                let dst_root = dst_spec.rsplit_once(':').unwrap().1.to_owned();
                let preserve_p = rsync_line.contains(" -p ");
                let preserve_t = rsync_line.contains(" -t ");
                let ignore_existing = rsync_line.contains("--ignore-existing");
                let ignore_times = rsync_line.contains("--ignore-times");

                let behavior = {
                    let guard = self.rsync_behavior.lock().unwrap();
                    match &*guard {
                        RsyncBehavior::Normal => 0,
                        RsyncBehavior::HangWithLiveProcesses => 1,
                        RsyncBehavior::FailAfterFirstFile { .. } => 2,
                        RsyncBehavior::GrowSourceMidFlight { .. } => 3,
                    }
                };

                if behavior == 1 {
                    // 模拟正在传输时挂住，等取消或断线（注意：不自己清进程，必须靠 stop_task_processes_on_host 清！）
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

                // 逐条按真实 rsync 语义把 entries 应用到 peer.fs
                let mut sent_bytes = 0u64;
                let mut files_written = 0usize;
                for rel in &entries {
                    let src_path = remote_path::join(&src_root, rel);
                    let dst_path = remote_path::join(&dst_root, rel);
                    let Some(src_node) = self.node(&src_path) else {
                        continue;
                    };
                    match src_node.kind {
                        EntryKindTag::Dir => {
                            let existing = peer.node(&dst_path);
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
                            peer.put_dir(&dst_path, mode, &owner, mtime);
                        }
                        EntryKindTag::File => {
                            if let Some(existing) = peer.node(&dst_path) {
                                if ignore_existing {
                                    continue;
                                }
                                if !ignore_times
                                    && existing.bytes.len() == src_node.bytes.len()
                                    && existing.mtime == src_node.mtime
                                {
                                    continue;
                                }
                            }
                            let mode = if preserve_p {
                                src_node.mode & 0o0777 // --chmod=ug-s,-t 剥离特殊位
                            } else {
                                peer.node(&dst_path).map_or(0o644, |e| e.mode)
                            };
                            let mtime = if preserve_t { src_node.mtime } else { 300 };
                            peer.put_file(&dst_path, &src_node.bytes, mode, mtime, 300);
                            sent_bytes += src_node.bytes.len() as u64;
                            files_written += 1;

                            let prog = format!(
                                "  {sent_bytes} 100%   10.00MB/s    0:00:00 (xfr#{files_written}, to-chk=0/{})\r",
                                entries.len()
                            );
                            on_chunk(ExecStreamKind::Stdout, prog.as_bytes());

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
                    if let Some(mut node) = self.node(&abs_src) {
                        node.bytes.extend_from_slice(&extra);
                        self.put_file(&abs_src, &node.bytes, node.mode, node.mtime, node.ctime + 1);
                    }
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
        // 目标路径中间有一个指向 /etc 的符号链接目录！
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
        assert!(
            a.rsync_invocations.lock().unwrap().is_empty(),
            "发现符号链接目录时绝不能启动 rsync"
        );
        let link_node = b.node("/data/target/sub").expect("原有的符号链接必须完好无损");
        assert_eq!(link_node.kind, EntryKindTag::Symlink);
        assert_eq!(link_node.link_target.as_deref(), Some("/etc"));
    }

    #[tokio::test]
    async fn merge_into_existing_dir_preserves_target_dir_mode_owner_and_mtime_across_all_four_preserve_combinations() {
        for preserve_mtime in [false, true] {
            for preserve_permissions in [false, true] {
                let a = FakeExecHost::new("ops@a:22", "boot-a");
                let b = FakeExecHost::new("ops@b:22", "boot-b");
                a.link_peer(&b);
                b.link_peer(&a);

                // 源目录是 0755，里面有一个新子目录 0750 和一个带 setuid 04755 的文件
                a.put_dir("/srv/src/project", 0o755, "srcuser:srcgrp", 999);
                a.put_dir("/srv/src/project/new_sub", 0o750, "srcuser:srcgrp", 999);
                a.put_file(
                    "/srv/src/project/new_sub/tool.sh",
                    b"#!/bin/sh\n",
                    0o4755,
                    888,
                    888,
                );

                // 目标已有目录是 0750、属主 dst:admin、修改时间 123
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

                // 关键断言：--files-from 里绝没有已有目录 "project"
                assert!(
                    !a.last_files_from
                        .lock()
                        .unwrap()
                        .contains(&"project".to_owned())
                );
                let existing_dir = b.node("/data/dst/project").unwrap();
                assert_eq!(existing_dir.mode, 0o750, "已有目标目录权限绝不能被改成 0755");
                assert_eq!(existing_dir.owner, "dst:admin", "已有目标目录属主不能变");
                assert_eq!(existing_dir.mtime, 123, "源目录修改时间不能搬到已有目录上");

                let landed = b.node("/data/dst/project/new_sub/tool.sh").unwrap();
                if preserve_permissions {
                    assert_eq!(landed.mode, 0o755, "保留权限时必须剥离 setuid 特殊位");
                    assert_eq!(b.node("/data/dst/project/new_sub").unwrap().mode, 0o750);
                }
                if preserve_mtime {
                    assert_eq!(landed.mtime, 888);
                }
            }
        }
    }

    #[tokio::test]
    async fn cancel_followed_by_disconnect_holds_locks_blocks_actions_and_reconnect_never_restarts() {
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

        // 模拟传输已启动并占锁，此时用户点取消，而目标连接正好断网！
        session.acquire_target_locks().unwrap();
        session.remote_started = true;
        session.state = DirectJobState::Transferring;
        let _p1 = a.spawn_fake_proc("zt_cancel_disc");
        let _p2 = b.spawn_fake_proc("zt_cancel_disc");

        // 写同一个文件或父目录的中转任务此时必须被 TargetLocks 拒绝！
        assert!(matches!(
            locks.try_acquire_remote("ops@b:22", "/data/dst/big.iso"),
            Err(SftpError::TargetBusy { .. })
        ));
        assert!(matches!(
            locks.try_acquire_remote("ops@b:22", "/data/dst"),
            Err(SftpError::TargetBusy { .. })
        ));

        // 断掉 B 的连接后点取消 -> 因为 B 确认不了进程停止，必须停在 StatusUnknown，且锁绝不放开！
        b.disconnect();
        let st = session.cancel(a.as_ref(), b.as_ref()).await;
        assert_eq!(st, DirectJobState::StatusUnknown);
        assert!(session.cancel_requested(), "粘性取消标记必须一直保留");
        assert!(session.locks_held(), "确认两边进程都停之前绝不能放锁");

        // 状态未知期间：不能重试、不能改中转、不能移除、不算历史！
        assert!(!session.state().can_retry());
        assert!(!session.state().can_switch_to_relay());
        assert!(!session.state().can_remove());
        assert!(!session.state().is_history());
        assert!(session.state().can_abandon_tracking());
        assert!(
            session
                .retry(
                    &cache,
                    a.as_ref(),
                    &ep("srv-a", "198.51.100.1"),
                    b.as_ref(),
                    &ep("srv-b", "198.51.100.2"),
                    &|_| {},
                )
                .await
                .is_err()
        );
        assert!(
            session
                .cleanup_before_remove_or_relay(a.as_ref(), b.as_ref(), "srv-b")
                .await
                .is_err()
        );

        // 重连 B：有粘性取消标记，重连后只做两件事（停掉残留进程 + 清临时目录）并报「已取消」，绝不跑 rsync！
        b.reconnect();
        b.put_dir("/data/dst/.zeeterm-direct-tmp-zt_cancel_disc", 0o700, "ops:ops", 100);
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
        assert!(
            b.node("/data/dst/.zeeterm-direct-tmp-zt_cancel_disc")
                .is_none(),
            "临时目录已清理"
        );
        assert!(
            a.rsync_invocations.lock().unwrap().is_empty(),
            "有取消标记时重连绝不能重新开始传"
        );
        assert!(!session.locks_held(), "两边都确认停止后才放开锁");
        assert!(locks.try_acquire_remote("ops@b:22", "/data/dst/big.iso").is_ok());
    }

    #[tokio::test]
    async fn retry_with_skip_existing_retransfers_modified_source_in_separate_pass_without_ignore_existing() {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);

        // 源上有 1_first.txt 和 2_second.txt，目标目录已有 pre.txt（选了「合并，同名文件跳过」）
        a.put_file("/srv/src/dir/1_first.txt", b"v1-old", 0o644, 10, 10);
        a.put_file("/srv/src/dir/2_second.txt", b"second-ok", 0o644, 10, 10);
        b.put_file("/data/dst/dir/pre.txt", b"keep-me", 0o644, 5, 5);
        a.put_file("/srv/src/dir/pre.txt", b"do-not-overwrite", 0o644, 10, 10);

        // 第一轮：传好 1_first.txt 后失败在第二个文件上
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
        assert_eq!(b.node("/data/dst/dir/1_first.txt").unwrap().bytes, b"v1-old");

        // 重试前：把源上的 1_first.txt 改成同长度新内容 "v2-NEW"，并且把 mtime 故意改回 10（但 ctime 变成 55）！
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

        // 核对：跑了两趟 rsync——第一趟单独传 1_first.txt（带 --ignore-times 且不带 --ignore-existing），第二趟带 --ignore-existing
        let cmds = a.rsync_invocations.lock().unwrap().clone();
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].contains("--ignore-times") && !cmds[0].contains("--ignore-existing"));
        assert!(cmds[1].contains("--ignore-existing"));

        assert_eq!(
            b.node("/data/dst/dir/1_first.txt").unwrap().bytes,
            b"v2-NEW",
            "源上更新过的旧文件即使在「合并，同名文件跳过」下也必须更新成新内容"
        );
        assert_eq!(
            b.node("/data/dst/dir/2_second.txt").unwrap().bytes,
            b"second-ok"
        );
        assert_eq!(
            b.node("/data/dst/dir/pre.txt").unwrap().bytes,
            b"keep-me",
            "目标原本就有的同名文件照旧保留不动"
        );
        let snap = session.snapshot();
        assert_eq!(snap.done_files, 2);
        assert_eq!(snap.skipped_files, 1);
    }

    #[tokio::test]
    async fn reconnect_stops_when_target_modified_or_file_became_dir_or_wrong_server_and_exit_0_size_growth_is_caught() {
        // 1. 源文件在 rsync 传输中途被改大，rsync 退出码仍是 0，收尾大小核对必须拦住报错！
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
        assert!(
            matches!(grow_state, DirectJobState::NeedsAttention(_)),
            "退出码是 0 但大小不一致时绝不能算完成：{grow_state:?}"
        );

        // 2. 重连后目标文件被改成目录 -> 必须停在 NeedsAttention
        *a.rsync_behavior.lock().unwrap() = RsyncBehavior::FailAfterFirstFile {
            exit_code: 12,
            stderr: "connection lost".to_owned(),
        };
        a.put_file("/srv/src/f1.txt", b"111", 0o644, 10, 10);
        a.put_file("/srv/src/f2.txt", b"222", 0o644, 10, 10);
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

        // 断线期间目标上的 f2.txt 被别人建成了一个目录！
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
                assert_eq!(r.key(), rk::DIRECT_RECONNECT_TARGET_CHANGED);
            }
            other => panic!("expected target changed stop, got {other:?}"),
        }

        // 3. 重连后连到了另一台机器（A 和 B 互相连到的都不是真实的对方 boot_id）：P1 复检拦住停下！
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

        // 1. 本机有记录、已超 7 天、无进程、非符号链接 -> 会被清掉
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

        // 2. 本机没有记录的隐藏目录（别的电脑留下的） -> 一律不碰！
        b.put_dir(
            "/data/dst/.zeeterm-direct-tmp-zt_other_pc",
            0o700,
            "ops:ops",
            1,
        );

        // 3. 本机有记录但被换成了符号链接 -> 绝不跟随删除！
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
        assert!(
            b.node("/data/dst/.zeeterm-direct-tmp-zt_other_pc").is_some(),
            "没有本机记录的目录绝不能碰"
        );
        assert!(
            b.node("/data/dst/.zeeterm-direct-tmp-zt_sym").is_some(),
            "符号链接绝不能删"
        );
    }

    #[tokio::test]
    async fn multi_level_subdirectories_share_one_absolute_temp_and_partial_dir_and_leave_no_nested_residue() {
        let a = FakeExecHost::new("ops@a:22", "boot-a");
        let b = FakeExecHost::new("ops@b:22", "boot-b");
        a.link_peer(&b);
        b.link_peer(&a);

        a.put_file("/srv/src/root_tree/l1/l2/l3/deep.bin", b"deep-payload", 0o644, 10, 10);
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
            b.node("/data/dst/root_tree/l1/l2/l3/deep.bin").unwrap().bytes,
            b"deep-payload"
        );

        let cmd = &a.rsync_invocations.lock().unwrap()[0];
        assert!(cmd.contains("--partial-dir='/data/dst/.zeeterm-direct-tmp-zt_multilevel'"));
        assert!(cmd.contains("--temp-dir='/data/dst/.zeeterm-direct-tmp-zt_multilevel'"));

        // 完成后顶层及任何子层级下都不能留下 .zeeterm-direct-tmp-* 目录
        let all_target_paths: Vec<String> = b.fs.lock().unwrap().keys().cloned().collect();
        assert!(
            !all_target_paths
                .iter()
                .any(|p| p.contains(".zeeterm-direct-tmp-")),
            "leftover temp paths: {all_target_paths:?}"
        );
    }
}
