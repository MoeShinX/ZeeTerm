//! 两台 Linux 服务器之间的 rsync 直传（U80）。
//!
//! - [`address`]：地址与登录用户名的白名单校验（拒绝 `-` 开头与危险字符，支持 IPv4 / 域名 / IPv6）；
//! - [`ssh_config`]：临时 `0600` SSH 配置文件生成与 `ssh -G` 多级跳板机 `ProxyCommand` 检查；
//! - [`probe`]：P1 方向与地址探测、随机 `0600` 文件 + `boot_id` 双重身份确认、30 秒预算与 10 分钟缓存；
//! - [`command`]：P2 `rsync` 命令拼装、特殊文件名 `--files-from` + `--from0` 转义与保留权限过滤；
//! - [`progress`]：P2 `--info=progress2` 流式进度解析与退出码分类；
//! - [`journal`]：P2 本机异常退出残留临时目录记录与 7 天超期安全清理；
//! - [`ledger`]：P2 `(size, mtime, ctime)` 完成记录与重连/重试四分支对账；
//! - [`conflict`]：P3 顶层同名冲突（文件 3 选 / 目录 4 选）、类型冲突、防复制进自己与流式万级文件扫描解析；
//! - [`ops`]：P3 流式目录扫描、独占顶层 `mkdir` 与 `ln` 无覆盖落位；
//! - [`session`]：P2/P3 会话执行、符号链接目录拦截、`ZT_TASK` 双端进程取消、粘性取消标记、断线重连与收尾核对。

pub mod address;
pub mod command;
pub mod conflict;
pub mod journal;
pub mod ledger;
pub(crate) mod ops;
pub mod probe;
pub mod progress;
#[cfg(test)]
pub(crate) mod real_sh;
pub mod session;
pub mod ssh_config;

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::error::ZeetermError;
use crate::ssh::connection::{ExecCapture, ExecStreamCapture, ExecStreamKind};
use crate::ssh::{BoxFuture, Connection};

pub use address::{
    candidate_endpoints, parse_ssh_connection_server, validate_address, validate_port,
    validate_username, CandidateEndpoint, ValidatedAddress,
};
pub use command::{
    build_files_from_write_script, build_rsync_command, decode_files_from_write_script,
    encode_files_from_zero, filter_files_from_entries, temp_dir_for_task, validate_relative_entry,
    validate_task_tag, PlannedSourceItem, RsyncCommandParams, RsyncPassMode, RsyncPreserveOptions,
    DEFAULT_RSYNC_IO_TIMEOUT_SECS,
};
pub use conflict::{
    ensure_direct_not_into_self, format_human_bytes, nested_type_conflicts_reason,
    suggest_free_top_name, type_conflict_reason, validate_renamed_top_name,
    verified_count_and_size_summary, DirectDirConflictChoice, DirectFileConflictChoice,
    DirectScanProgress, DirectScanStage, DirectTopConflict, DirectTopConflictDecision,
    NulScanStreamParser,
};
pub use journal::{DirectCopyJournal, JournalRecord, STALE_TEMP_MAX_AGE_SECS};
pub use ledger::{
    CompletionLedger, EntryKindTag, ExistingFilePolicy, FileStamp, LedgerRecord, PreTargetRecord,
    RetryReconcilePlan, TargetAnomaly, TargetAnomalyKind,
};
pub use probe::{
    classify_ssh_probe_error, confirm_route_identity, parse_rsync_version, probe_direct_route,
    probe_direct_route_with_budget, resolve_direct_route, DirectConfirmError, DirectDirection,
    DirectEndpointSpec, DirectProbeOutcome, DirectProbeReport, DirectRoute, DirectRouteCache,
    DirectionAttempt, HostPrerequisites, RsyncVersion, DIRECT_CACHE_TTL, DIRECT_PROBE_BUDGET,
};
pub use progress::{
    classify_rsync_exit, unescape_rsync_out_format, ProgressFrame, ProgressStreamEvent,
    ProgressStreamParser,
};
pub use session::{
    stop_task_processes_on_host, DirectCopySession, DirectJobSnapshot, DirectJobState,
    DirectTransferInput, ProcessStopStatus, RemoteTreeEntry, DEFAULT_TERM_GRACE,
};
pub use ssh_config::{
    build_temp_ssh_config, parse_proxy_jump_chain, parse_ssh_g_output, JumpHopSpec,
    SshEffectiveConfig,
};

/// 直传检测脚本单次输出上限（64 KiB 足够容纳 `ssh -G` 与探测输出）。
pub const DIRECT_PROBE_STREAM_LIMIT: usize = 64 * 1024;

/// 流式执行 `rsync` 时保留在内存里的输出尾部上限（16 KiB）。
pub const DIRECT_STREAM_TAIL_BYTES: usize = 16 * 1024;

/// 直传在一台远端主机上执行探测、流式传输与辅助脚本的抽象接口。
///
/// 生产环境直接由 [`Connection`] 实现（走 `sh -s` stdin 脚本，兼容 fish / csh 登录 shell）；
/// 单元测试使用纯内存假主机，无需连接真实服务器即可覆盖所有边界条件。
pub trait DirectHost: Send + Sync {
    /// ZeeTerm 连接该主机时的唯一服务器身份（`user@host:port`）。
    fn server_key(&self) -> &str;

    /// 当前连接实例的代号（重连换新连接后必须变化，用于使直传缓存失效）。
    fn connection_epoch(&self) -> u64;

    /// 连接是否已断开。
    fn is_closed(&self) -> bool;

    /// 在远端以 `sh -s`（不带 PTY）执行一段 POSIX sh 脚本，受 `wait` 与 `cancel` 约束。
    fn exec_script<'a>(
        &'a self,
        script: &'a str,
        wait: Duration,
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<ExecCapture, ZeetermError>>;

    /// 边跑边回调输出块的 `sh -s` 流式执行（内存中只留最后 `tail_bytes` 字节）。
    /// - `idle_timeout = Some(d)`：按「多久没有新输出」判超时；
    /// - `idle_timeout = None`：不设总时限。
    fn exec_script_streaming<'a>(
        &'a self,
        script: &'a str,
        idle_timeout: Option<Duration>,
        tail_bytes: usize,
        cancel: &'a AtomicBool,
        on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
    ) -> BoxFuture<'a, Result<ExecStreamCapture, ZeetermError>> {
        Box::pin(async move {
            let fallback_wait = idle_timeout.unwrap_or(Duration::from_secs(3600));
            let cap = self.exec_script(script, fallback_wait, cancel).await?;
            if !cap.stdout.is_empty() {
                on_chunk(ExecStreamKind::Stdout, cap.stdout.as_bytes());
            }
            if !cap.stderr.is_empty() {
                on_chunk(ExecStreamKind::Stderr, cap.stderr.as_bytes());
            }
            let trim_tail = |s: &str| -> String {
                if s.len() <= tail_bytes {
                    s.to_owned()
                } else {
                    String::from_utf8_lossy(&s.as_bytes()[s.len() - tail_bytes..]).into_owned()
                }
            };
            Ok(ExecStreamCapture {
                stdout_tail: trim_tail(&cap.stdout),
                stderr_tail: trim_tail(&cap.stderr),
                stdout_total_bytes: cap.stdout.len() as u64,
                stderr_total_bytes: cap.stderr.len() as u64,
                exit_code: cap.exit_code,
                timed_out: cap.timed_out,
                cancelled: cap.cancelled,
                duration_ms: cap.duration_ms,
            })
        })
    }
}

impl DirectHost for Connection {
    fn server_key(&self) -> &str {
        self.identity().unwrap_or_default()
    }

    fn connection_epoch(&self) -> u64 {
        Connection::connection_epoch(self)
    }

    fn is_closed(&self) -> bool {
        Connection::is_closed(self)
    }

    fn exec_script<'a>(
        &'a self,
        script: &'a str,
        wait: Duration,
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<ExecCapture, ZeetermError>> {
        Box::pin(async move {
            self.exec_script_capture_cancellable(script, wait, DIRECT_PROBE_STREAM_LIMIT, cancel)
                .await
        })
    }

    fn exec_script_streaming<'a>(
        &'a self,
        script: &'a str,
        idle_timeout: Option<Duration>,
        tail_bytes: usize,
        cancel: &'a AtomicBool,
        on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
    ) -> BoxFuture<'a, Result<ExecStreamCapture, ZeetermError>> {
        Box::pin(async move {
            Connection::exec_script_streaming(
                self,
                script,
                idle_timeout,
                tail_bytes,
                cancel,
                on_chunk,
            )
            .await
        })
    }
}
