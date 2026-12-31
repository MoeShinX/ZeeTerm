//! U80 两台 Linux 服务器之间的 rsync 直传界面状态、队列联动、同名询问与生命周期管理（P4）。
//!
//! 核心约束：
//! 1. **绝不自动退回本机中转**：探测失败弹「无法直传」对话框（列出两个方向的具体原因），传输中途失败停在「需要处理」，
//!    均只有用户主动点击「改用本机中转」才发起中转；改用中转前必须先停掉两台服务器上的远端进程并清掉直传临时目录。
//! 2. **独立并发 = 2**：直传任务共用独立的 2 名额信号量，不占用本机中转引擎的并发名额；第 3 个直传任务排进 U78「排队」组。
//! 3. **三种取消/断线态严格区分**：「取消中」（归进行中）、「已取消」（归历史）、「状态未知，等待重连」（归暂停/等重连；
//!    期间禁止重试、改中转、移除、清除历史，只提供带二次确认的「不再跟踪」）。
//! 4. **不支持暂停**：直传行绝不显示暂停按钮；续传时显示「继续传输」而不写「从断点继续」；收尾只写核对过数量和大小。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use ::gpui::{App, Entity, EntityId, Global, WeakEntity, Window};
use gpui_kit::*;
use tokio::sync::{Notify, Semaphore};
use zeeterm_core::error::{Reason, reason_keys as rk};
use zeeterm_core::sftp::direct_copy::{
    DEFAULT_RSYNC_IO_TIMEOUT_SECS, DirectCopyJournal, DirectCopySession, DirectDirConflictChoice,
    DirectDirection, DirectEndpointSpec, DirectFileConflictChoice, DirectHost, DirectJobSnapshot,
    DirectJobState, DirectProbeOutcome, DirectProbeReport, DirectRouteCache, DirectScanProgress,
    DirectScanStage, DirectTopConflict, DirectTopConflictDecision, DirectTransferInput,
    DirectionAttempt, ExistingFilePolicy, ProcessStopStatus, ProgressFrame, RsyncPreserveOptions,
    probe_direct_route, stop_task_processes_on_host,
};
use zeeterm_core::sftp::path as remote_path;
use zeeterm_core::sftp::transfer::lock::TargetLocks;
use zeeterm_core::sftp::transfer::{Direction, TransferId, TransferState};

use super::clip::{self, ClipItem, ClipSource};
use super::dialogs::Dialog;
use super::menu::Side;
use super::model::Entry;
use super::{SftpDemo, SftpEvent, SftpMsg, TransferRow};
use crate::error_text::reason_text;
use crate::i18n::{Msg, t};
use crate::ssh_backend::runtime;

/// 直传独立并发上限（不占本机中转名额）。
pub(super) const DIRECT_MAX_CONCURRENCY: usize = 2;

/// 直传行在统一队列里的起始任务号（与 `TransferEngine` 从 1 递增的任务号完全错开）。
static NEXT_DIRECT_ROW_ID: AtomicU64 = AtomicU64::new(1_000_000_001);

pub(super) fn next_direct_row_id() -> TransferId {
    NEXT_DIRECT_ROW_ID.fetch_add(1, Ordering::Relaxed)
}

static DIRECT_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static DIRECT_ROUTE_CACHE: OnceLock<Arc<DirectRouteCache>> = OnceLock::new();

#[derive(Default)]
struct LiveSftpDemos(Vec<WeakEntity<SftpDemo>>);

impl Global for LiveSftpDemos {}

pub(super) fn direct_semaphore() -> &'static Arc<Semaphore> {
    DIRECT_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(DIRECT_MAX_CONCURRENCY)))
}

pub(super) fn direct_route_cache() -> &'static Arc<DirectRouteCache> {
    DIRECT_ROUTE_CACHE.get_or_init(|| Arc::new(DirectRouteCache::new()))
}

/// 在当前 GPUI `App` 上登记存活的 `SftpDemo` 弱引用（H12.3：独立标签作为直传粘贴源端断线/重连时，通知同 `App` 内所有以它为源的目标标签）。
pub(super) fn register_live_sftp_demo(weak: WeakEntity<SftpDemo>, cx: &mut App) {
    let mut list = cx
        .try_global::<LiveSftpDemos>()
        .map(|g| g.0.clone())
        .unwrap_or_default();
    list.retain(|w| w.upgrade().is_some());
    list.push(weak);
    cx.set_global(LiveSftpDemos(list));
}

fn snapshot_other_live_sftp_demos(my_id: EntityId, cx: &mut App) -> Vec<Entity<SftpDemo>> {
    let Some(existing) = cx.try_global::<LiveSftpDemos>().map(|g| g.0.clone()) else {
        return Vec::new();
    };
    let mut kept = Vec::with_capacity(existing.len());
    let mut peers = Vec::with_capacity(existing.len());
    for w in existing {
        if let Some(ent) = w.upgrade() {
            if ent.entity_id() != my_id {
                peers.push(ent);
            }
            kept.push(w);
        }
    }
    cx.set_global(LiveSftpDemos(kept));
    peers
}

fn direct_journal() -> Arc<DirectCopyJournal> {
    Arc::new(DirectCopyJournal::new(
        crate::settings::data_dir().join("direct-copy-journal"),
    ))
}

/// 生成符合白名单（字母/数字/`_`/`-`，长度 ≤ 40）的唯一 `ZT_TASK` 任务标识。
pub(super) fn make_direct_task_tag(row_id: TransferId) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_nanos() & 0xffff_ffff) as u32)
        .unwrap_or(0);
    let seq = row_id.saturating_sub(1_000_000_000);
    format!("zt_{:x}_{:x}_{:08x}", std::process::id(), seq, nanos)
}

/// 直传界面专用双语文案表。
#[derive(Clone, Copy, Debug)]
pub(super) enum DirectUiMsg {
    // ---- 菜单与快捷键 ----
    MenuDirectPaste,
    MenuDirectToRight,
    MenuDirectToLeft,
    MenuReasonLocalClipboard,
    MenuReasonSameServerPaste,
    MenuReasonSameServerPeer,
    MenuReasonSourceDisconnected,
    MenuReasonRemoteOnly,
    MenuRetryDirect,
    MenuRecheckProcess,
    MenuUseLocalRelay,
    MenuAbandonTracking,
    // ---- 队列徽标与状态 ----
    BadgeDirect,
    BadgeLocalRelay,
    StateQueued,
    StateProbing,
    StatePreparing,
    StateTransferring,
    StateContinuing,
    StateVerifying,
    StateCancelling,
    StateStatusUnknown,
    StateWaitingConflict,
    StateTargetChanged,
    StateProcessUnconfirmed,
    StateVerifyMismatch,
    StateFailed,
    StateDone,
    StateCancelled,
    StateSkipped,
    // ---- 探测提示条与进度 ----
    ProbingBarPrefix,
    ProbingBarArrow,
    ProbingBarSuffix,
    ScanPrepSourcePrefix,
    ScanPrepTargetPrefix,
    ScanVerifyPrefix,
    ScanItemsSuffix,
    // ---- 方向与地址详情 ----
    DetailPushPrefix,
    DetailPushMiddle,
    DetailPullPrefix,
    DetailPullMiddle,
    DetailAddrPrefix,
    // ---- 无法直传对话框 ----
    UnavailableTitle,
    UnavailableIntro,
    UnavailableDirPushPrefix,
    UnavailableDirPullPrefix,
    UnavailableNoTransferNote,
    UnavailableRetryNote,
    UseLocalRelayBtn,
    // ---- 不再跟踪确认框 ----
    AbandonTitle,
    AbandonBody,
    AbandonUnconfirmedBody,
    AbandonConfirmBtn,
    // ---- 顶层同名冲突面板（文件 3 选 / 目录 4 选） ----
    ConflictFileTitlePrefix,
    ConflictDirTitlePrefix,
    ConflictChangedFilesPrefix,
    ConflictChangedFilesTotalPrefix,
    ConflictChangedFilesTotalSuffix,
    ChoiceOverwriteFile,
    ChoiceSkipFile,
    ChoiceRename,
    ChoiceSkipWholeDir,
    ChoiceMergeSkipExisting,
    ChoiceMergeOverwrite,
    // ---- 状态栏反馈 ----
    StatusProbingStarted,
    StatusDirectQueued,
    StatusDirectPreparingPrefix,
    StatusDirectTransferringPrefix,
    StatusDirectVerifyingPrefix,
    StatusDirectCancelling,
    StatusDirectCancelled,
    StatusDirectDonePrefix,
    StatusDirectSkippedPrefix,
    StatusDirectFailedPrefix,
    StatusSwitchedToRelay,
    StatusStoppingBeforeRelay,
    StatusBlockedWhileUnknown,
    StatusAbandonedTracking,
    NotCheckedLine,
    ItemsMustShareRoot,
}

impl Msg for DirectUiMsg {
    fn zh(&self) -> &'static str {
        match *self {
            Self::MenuDirectPaste => "直传粘贴",
            Self::MenuDirectToRight => "直传到右侧",
            Self::MenuDirectToLeft => "直传到左侧",
            Self::MenuReasonLocalClipboard => "剪贴板里是本地文件，请用上传",
            Self::MenuReasonSameServerPaste => "来自同一台服务器，请用普通粘贴",
            Self::MenuReasonSameServerPeer => "两栏是同一台服务器，无需直传",
            Self::MenuReasonSourceDisconnected => "源服务器未连接",
            Self::MenuReasonRemoteOnly => "只有两台远端服务器之间才能直传",
            Self::MenuRetryDirect => "重试直传",
            Self::MenuRecheckProcess => "重新检查",
            Self::MenuUseLocalRelay => "改用本机中转",
            Self::MenuAbandonTracking => "不再跟踪",
            Self::BadgeDirect => "直传",
            Self::BadgeLocalRelay => "本机中转",
            Self::StateQueued => "排队中",
            Self::StateProbing => "检测中",
            Self::StatePreparing => "准备文件",
            Self::StateTransferring => "传输中",
            Self::StateContinuing => "继续传输",
            Self::StateVerifying => "核对中",
            Self::StateCancelling => "取消中",
            Self::StateStatusUnknown => "状态未知，等待重连",
            Self::StateWaitingConflict => "等同名确认",
            Self::StateTargetChanged => "重连后目标有变化",
            Self::StateProcessUnconfirmed => "进程状态未确认",
            Self::StateVerifyMismatch => "核对不一致",
            Self::StateFailed => "失败",
            Self::StateDone => "已完成",
            Self::StateCancelled => "已取消",
            Self::StateSkipped => "已跳过",
            Self::ProbingBarPrefix => "正在检测能否直传（",
            Self::ProbingBarArrow => " → ",
            Self::ProbingBarSuffix => "）…",
            Self::ScanPrepSourcePrefix => "正在清点源文件：已扫 ",
            Self::ScanPrepTargetPrefix => "正在检查目标目录：已扫 ",
            Self::ScanVerifyPrefix => "正在核对文件数量和大小：已核对 ",
            Self::ScanItemsSuffix => " 项",
            Self::DetailPushPrefix => "方向：",
            Self::DetailPushMiddle => " 推到 ",
            Self::DetailPullPrefix => "方向：",
            Self::DetailPullMiddle => " 拉自 ",
            Self::DetailAddrPrefix => " · 地址：",
            Self::UnavailableTitle => "无法在两台服务器之间直传",
            Self::UnavailableIntro => "两台服务器未能通过直传检测，原因如下：",
            Self::UnavailableDirPushPrefix => "推方向（",
            Self::UnavailableDirPullPrefix => "拉方向（",
            Self::UnavailableNoTransferNote => {
                "尚未开始传输任何文件。你可以改用本机中转，或取消本次操作。"
            }
            Self::UnavailableRetryNote => {
                "本次重试未能建立直传通道。你可以改用本机中转（会先清理直传临时文件），或关闭窗口留在队列中稍后再试。"
            }
            Self::UseLocalRelayBtn => "改用本机中转",
            Self::AbandonTitle => "不再跟踪这条直传任务？",
            Self::AbandonBody => {
                "当前连接已断开，服务器上可能还在传。选择「不再跟踪」只会从队列移除这条记录并释放本机目标占用，不会停止远端进程。"
            }
            Self::AbandonUnconfirmedBody => {
                "仍无法确认远端服务器上的旧传输进程是否已退出，服务器上可能还在传。选择「不再跟踪」只会从队列移除这条记录并释放本机目标占用，不会停止远端进程。"
            }
            Self::AbandonConfirmBtn => "不再跟踪",
            Self::ConflictFileTitlePrefix => "[直传] 同名文件：",
            Self::ConflictDirTitlePrefix => "[直传] 同名文件夹：",
            Self::ConflictChangedFilesPrefix => "目标有变化的文件：",
            Self::ConflictChangedFilesTotalPrefix => "（共 ",
            Self::ConflictChangedFilesTotalSuffix => " 个文件）",
            Self::ChoiceOverwriteFile => "覆盖",
            Self::ChoiceSkipFile => "跳过",
            Self::ChoiceRename => "改名",
            Self::ChoiceSkipWholeDir => "跳过整个目录",
            Self::ChoiceMergeSkipExisting => "合并，同名文件跳过",
            Self::ChoiceMergeOverwrite => "合并，同名文件覆盖",
            Self::StatusProbingStarted => "正在检测能否直传…",
            Self::StatusDirectQueued => "已有 2 个直传在运行，已加入直传排队",
            Self::StatusDirectPreparingPrefix => "正在准备直传文件：",
            Self::StatusDirectTransferringPrefix => "正在直传：",
            Self::StatusDirectVerifyingPrefix => "正在核对直传文件数量与总大小：",
            Self::StatusDirectCancelling => "正在取消直传并停止两边服务器上的进程…",
            Self::StatusDirectCancelled => "直传已取消",
            Self::StatusDirectDonePrefix => "直传完成：",
            Self::StatusDirectSkippedPrefix => "直传已跳过：",
            Self::StatusDirectFailedPrefix => "直传未完成：",
            Self::StatusSwitchedToRelay => "已停掉直传并清理临时文件，改为经本机中转",
            Self::StatusStoppingBeforeRelay => "正在停止远端直传进程并清理临时文件…",
            Self::StatusBlockedWhileUnknown => "连接已断开、远端状态未知，请等待重连后再操作",
            Self::StatusAbandonedTracking => "已停止跟踪直传任务（远端服务器上可能仍在运行）",
            Self::NotCheckedLine => "未检测（前置条件未满足或已超过总时间）",
            Self::ItemsMustShareRoot => "同一批直传的条目必须位于同一个源目录下",
        }
    }

    fn en(&self) -> &'static str {
        match *self {
            Self::MenuDirectPaste => "Direct Paste",
            Self::MenuDirectToRight => "Direct Transfer to Right",
            Self::MenuDirectToLeft => "Direct Transfer to Left",
            Self::MenuReasonLocalClipboard => "Clipboard holds local files; use Upload",
            Self::MenuReasonSameServerPaste => "From the same server; use Paste",
            Self::MenuReasonSameServerPeer => "Both panes are on the same server",
            Self::MenuReasonSourceDisconnected => "Source server is not connected",
            Self::MenuReasonRemoteOnly => {
                "Direct transfer is only available between two remote servers"
            }
            Self::MenuRetryDirect => "Retry Direct Transfer",
            Self::MenuRecheckProcess => "Recheck",
            Self::MenuUseLocalRelay => "Use Local Relay",
            Self::MenuAbandonTracking => "Stop Tracking",
            Self::BadgeDirect => "Direct",
            Self::BadgeLocalRelay => "Local Relay",
            Self::StateQueued => "Queued",
            Self::StateProbing => "Checking…",
            Self::StatePreparing => "Preparing…",
            Self::StateTransferring => "Transferring",
            Self::StateContinuing => "Continuing",
            Self::StateVerifying => "Verifying…",
            Self::StateCancelling => "Cancelling…",
            Self::StateStatusUnknown => "Status unknown, waiting to reconnect",
            Self::StateWaitingConflict => "Waiting for answer",
            Self::StateTargetChanged => "Target changed after reconnect",
            Self::StateProcessUnconfirmed => "Process unconfirmed",
            Self::StateVerifyMismatch => "Count/size mismatch",
            Self::StateFailed => "Failed",
            Self::StateDone => "Done",
            Self::StateCancelled => "Cancelled",
            Self::StateSkipped => "Skipped",
            Self::ProbingBarPrefix => "Checking whether direct transfer is available (",
            Self::ProbingBarArrow => " → ",
            Self::ProbingBarSuffix => ")…",
            Self::ScanPrepSourcePrefix => "Scanning source files: ",
            Self::ScanPrepTargetPrefix => "Checking target directory: ",
            Self::ScanVerifyPrefix => "Verifying file count and size: ",
            Self::ScanItemsSuffix => " items",
            Self::DetailPushPrefix => "Direction: ",
            Self::DetailPushMiddle => " push to ",
            Self::DetailPullPrefix => "Direction: ",
            Self::DetailPullMiddle => " pull from ",
            Self::DetailAddrPrefix => " · Address: ",
            Self::UnavailableTitle => "Direct Transfer Unavailable",
            Self::UnavailableIntro => {
                "Direct server-to-server transfer could not be established for either direction:"
            }
            Self::UnavailableDirPushPrefix => "Push (",
            Self::UnavailableDirPullPrefix => "Pull (",
            Self::UnavailableNoTransferNote => {
                "No files were transferred. You can relay through this computer instead, or cancel."
            }
            Self::UnavailableRetryNote => {
                "Direct transfer could not be established on retry. You can switch to local relay (temporary files will be cleaned first), or close this dialog and retry later."
            }
            Self::UseLocalRelayBtn => "Use Local Relay",
            Self::AbandonTitle => "Stop tracking this direct transfer?",
            Self::AbandonBody => {
                "The connection was lost and the transfer may still be running on the server. Choosing \"Stop Tracking\" only removes this entry from the queue and releases the local target lock without stopping remote processes."
            }
            Self::AbandonUnconfirmedBody => {
                "Cannot confirm whether the old transfer process on the server has exited; it may still be running. Choosing \"Stop Tracking\" only removes this entry from the queue and releases the local target lock without stopping remote processes."
            }
            Self::AbandonConfirmBtn => "Stop Tracking",
            Self::ConflictFileTitlePrefix => "[Direct] File exists: ",
            Self::ConflictDirTitlePrefix => "[Direct] Folder exists: ",
            Self::ConflictChangedFilesPrefix => "Changed on target: ",
            Self::ConflictChangedFilesTotalPrefix => " (",
            Self::ConflictChangedFilesTotalSuffix => " files in total)",
            Self::ChoiceOverwriteFile => "Overwrite",
            Self::ChoiceSkipFile => "Skip",
            Self::ChoiceRename => "Rename",
            Self::ChoiceSkipWholeDir => "Skip Entire Folder",
            Self::ChoiceMergeSkipExisting => "Merge, Skip Existing Files",
            Self::ChoiceMergeOverwrite => "Merge, Overwrite Existing Files",
            Self::StatusProbingStarted => "Checking whether direct transfer is available…",
            Self::StatusDirectQueued => {
                "2 direct transfers are already running; queued for direct transfer"
            }
            Self::StatusDirectPreparingPrefix => "Preparing direct transfer: ",
            Self::StatusDirectTransferringPrefix => "Direct transfer in progress: ",
            Self::StatusDirectVerifyingPrefix => "Verifying file count and size: ",
            Self::StatusDirectCancelling => {
                "Cancelling direct transfer and stopping processes on both servers…"
            }
            Self::StatusDirectCancelled => "Direct transfer cancelled",
            Self::StatusDirectDonePrefix => "Direct transfer complete: ",
            Self::StatusDirectSkippedPrefix => "Direct transfer skipped: ",
            Self::StatusDirectFailedPrefix => "Direct transfer stopped: ",
            Self::StatusSwitchedToRelay => {
                "Stopped direct transfer, cleaned temporary files, and switched to local relay"
            }
            Self::StatusStoppingBeforeRelay => {
                "Stopping remote direct-transfer processes and cleaning temporary files…"
            }
            Self::StatusBlockedWhileUnknown => {
                "Connection lost and remote status is unknown; wait to reconnect first"
            }
            Self::StatusAbandonedTracking => {
                "Stopped tracking direct transfer (processes may still be running on the server)"
            }
            Self::NotCheckedLine => "Not checked (prerequisites not met or probe deadline reached)",
            Self::ItemsMustShareRoot => {
                "Items in one direct-transfer batch must share the same source folder"
            }
        }
    }
}

/// 一台已连上视图当前的直传执行端点（重连后换新 `DirectHost`，断开时置 `None`）。
#[derive(Clone)]
pub(super) struct DirectLiveEndpoint {
    pub(super) server_key: String,
    pub(super) host: Arc<dyn DirectHost>,
    pub(super) spec: DirectEndpointSpec,
}

pub(super) type DirectEndpointSlot = Arc<Mutex<Option<DirectLiveEndpoint>>>;

/// 菜单构建时需要的剪贴板直传元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectClipMenuInfo {
    pub(super) side: Side,
    pub(super) count: usize,
    pub(super) server_key: Option<String>,
    pub(super) view_id: u64,
    pub(super) source_connected: bool,
}

/// 挂在 `TransferRow::direct` 上的直传行展示与操作元数据。
#[derive(Debug, Clone)]
pub(super) struct DirectRowMeta {
    pub(super) state: DirectJobState,
    /// 当前是否正停在顶层同名确认面板上。
    pub(super) waiting_conflict: bool,
    /// 是否属于中断/重连/重试后的续传（显示「继续传输」而非「从断点继续」）。
    pub(super) is_resuming: bool,
    /// 正在停止远端并准备切换中转中（禁用按钮防连点）。
    pub(super) switching_to_relay: bool,
    /// 正在停止远端进程并清理临时目录后移除记录中。
    pub(super) removing: bool,
    /// H6：独立标记「远端进程尚未确认停掉」（不靠失败原因来猜）。
    pub(super) process_stop_unconfirmed: bool,
    pub(super) temp_dir_prepared: bool,
    pub(super) direction_used: Option<DirectDirection>,
    pub(super) address_used: Option<String>,
    /// 已知总量时才有百分比；`None` 时界面不画假百分比（P2「总量还没算完时不显示百分比」）。
    pub(super) percent: Option<u8>,
    pub(super) verified_summary: Option<String>,
    pub(super) scan_progress: Option<DirectScanProgress>,
    pub(super) temp_dir: String,
    pub(super) remote_started: bool,
}

impl DirectRowMeta {
    pub(super) fn is_process_unconfirmed(&self) -> bool {
        self.process_stop_unconfirmed
            || matches!(
                &self.state,
                DirectJobState::NeedsAttention(r) if r.key() == rk::DIRECT_PROCESS_STOP_UNCONFIRMED
            )
    }

    pub(super) fn can_retry_or_recheck_row(&self) -> bool {
        !self.switching_to_relay
            && !self.removing
            && (self.is_process_unconfirmed() || self.state.can_retry())
    }

    pub(super) fn can_remove_row(&self) -> bool {
        !self.switching_to_relay
            && !self.removing
            && !self.is_process_unconfirmed()
            && self.state.can_remove()
    }

    pub(super) fn can_switch_to_relay_row(&self) -> bool {
        !self.switching_to_relay
            && !self.removing
            && !self.is_process_unconfirmed()
            && self.state.can_switch_to_relay()
    }

    pub(super) fn can_abandon_row(&self) -> bool {
        !self.switching_to_relay
            && !self.removing
            && (self.is_process_unconfirmed() || self.state.can_abandon_tracking())
    }
    pub(super) fn direction_detail_line(
        &self,
        source_host: Option<&str>,
        target_host: Option<&str>,
    ) -> Option<String> {
        let dir = self.direction_used?;
        let src = source_host.unwrap_or("A");
        let dst = target_host.unwrap_or("B");
        let dir_part = match dir {
            DirectDirection::Push => format!(
                "{}{src}{}{dst}",
                t(DirectUiMsg::DetailPushPrefix),
                t(DirectUiMsg::DetailPushMiddle)
            ),
            DirectDirection::Pull => format!(
                "{}{dst}{}{src}",
                t(DirectUiMsg::DetailPullPrefix),
                t(DirectUiMsg::DetailPullMiddle)
            ),
        };
        match &self.address_used {
            Some(addr) if !addr.is_empty() => Some(format!(
                "{dir_part}{}{addr}",
                t(DirectUiMsg::DetailAddrPrefix)
            )),
            _ => Some(dir_part),
        }
    }

    pub(super) fn scan_text(&self) -> Option<String> {
        let prog = self.scan_progress?;
        let prefix = match prog.stage {
            DirectScanStage::PreparingSource => t(DirectUiMsg::ScanPrepSourcePrefix),
            DirectScanStage::PreparingTarget => t(DirectUiMsg::ScanPrepTargetPrefix),
            DirectScanStage::VerifyingTarget | DirectScanStage::VerifyingSource => {
                t(DirectUiMsg::ScanVerifyPrefix)
            }
        };
        Some(format!(
            "{prefix}{}{}",
            prog.entries_scanned,
            t(DirectUiMsg::ScanItemsSuffix)
        ))
    }

    /// 这一行在队列右侧状态列显示的文字。
    pub(super) fn state_label(&self) -> String {
        match &self.state {
            DirectJobState::Queued => t(DirectUiMsg::StateQueued).to_owned(),
            DirectJobState::Probing => t(DirectUiMsg::StateProbing).to_owned(),
            DirectJobState::Preparing => t(DirectUiMsg::StatePreparing).to_owned(),
            DirectJobState::Transferring => {
                if self.is_resuming {
                    t(DirectUiMsg::StateContinuing).to_owned()
                } else {
                    t(DirectUiMsg::StateTransferring).to_owned()
                }
            }
            DirectJobState::Verifying => t(DirectUiMsg::StateVerifying).to_owned(),
            DirectJobState::Cancelling => t(DirectUiMsg::StateCancelling).to_owned(),
            DirectJobState::StatusUnknown => t(DirectUiMsg::StateStatusUnknown).to_owned(),
            DirectJobState::NeedsAttention(reason) => {
                if self.waiting_conflict {
                    t(DirectUiMsg::StateWaitingConflict).to_owned()
                } else if self.is_process_unconfirmed() {
                    t(DirectUiMsg::StateProcessUnconfirmed).to_owned()
                } else {
                    match reason.key() {
                        rk::DIRECT_VERIFY_MISMATCH => {
                            t(DirectUiMsg::StateVerifyMismatch).to_owned()
                        }
                        rk::DIRECT_RECONNECT_TARGET_CHANGED | rk::DIRECT_EXCLUSIVE_TARGET_TAKEN => {
                            t(DirectUiMsg::StateTargetChanged).to_owned()
                        }
                        rk::DIRECT_PROCESS_STOP_UNCONFIRMED => {
                            t(DirectUiMsg::StateProcessUnconfirmed).to_owned()
                        }
                        _ => t(DirectUiMsg::StateFailed).to_owned(),
                    }
                }
            }
            DirectJobState::Done => t(DirectUiMsg::StateDone).to_owned(),
            DirectJobState::Cancelled => t(DirectUiMsg::StateCancelled).to_owned(),
            DirectJobState::Skipped => t(DirectUiMsg::StateSkipped).to_owned(),
        }
    }

    /// `NeedsAttention` 细分是不是「待确认」（表头计数进 `needs_answer` 而非 `failed`）。
    pub(super) fn is_needs_answer(&self) -> bool {
        match &self.state {
            DirectJobState::NeedsAttention(reason) => {
                self.waiting_conflict
                    || matches!(
                        reason.key(),
                        rk::DIRECT_RECONNECT_TARGET_CHANGED | rk::DIRECT_EXCLUSIVE_TARGET_TAKEN
                    )
            }
            _ => false,
        }
    }

    pub(super) fn is_live_cancellable(&self) -> bool {
        matches!(
            self.state,
            DirectJobState::Queued
                | DirectJobState::Probing
                | DirectJobState::Preparing
                | DirectJobState::Transferring
                | DirectJobState::Verifying
        ) || (matches!(self.state, DirectJobState::NeedsAttention(_)) && self.waiting_conflict)
    }
}

/// 传给 `queue::RowFacts` 的轻量直传归组摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectRowFacts {
    pub(super) state: DirectJobState,
    pub(super) needs_answer: bool,
    pub(super) process_stop_unconfirmed: bool,
}

/// 「无法在两台服务器之间直传」对话框数据（P4 第 4 条）。
#[derive(Clone)]
pub(super) struct DirectUnavailableDialog {
    pub(super) job_id: TransferId,
    pub(super) source_host: String,
    pub(super) target_host: String,
    pub(super) push_lines: Vec<String>,
    pub(super) pull_lines: Vec<String>,
    pub(super) items: Vec<ClipItem>,
    pub(super) target_dir: String,
    pub(super) source_clip: ClipSource,
    pub(super) is_retry_after_attempt: bool,
}

/// `StatusUnknown` 期间「不再跟踪」的二次确认对话框数据（P2「断线和重连」第 2 条）。
#[derive(Debug, Clone)]
pub(super) struct DirectAbandonDialog {
    pub(super) job_id: TransferId,
    pub(super) name: String,
    pub(super) source_host: String,
    pub(super) target_host: String,
    pub(super) unconfirmed_while_connected: bool,
}

/// 后台直传任务发回界面线程的事件。
pub(super) enum DirectEvent {
    StateUpdated {
        id: TransferId,
        run_gen: u64,
        snapshot: DirectJobSnapshot,
        pending_conflicts: Vec<DirectTopConflict>,
        is_resuming: bool,
    },
    ProgressFrameUpdated {
        id: TransferId,
        run_gen: u64,
        frame: ProgressFrame,
        is_resuming: bool,
    },
    ScanProgress {
        id: TransferId,
        run_gen: u64,
        progress: DirectScanProgress,
    },
    InitialProbeUnavailable {
        id: TransferId,
        run_gen: u64,
        report: DirectProbeReport,
        temp_dir_prepared: bool,
    },
    ReadyToSwitchToRelay {
        id: TransferId,
        warning: Option<Reason>,
    },
    SwitchToRelayBlocked {
        id: TransferId,
        snapshot: DirectJobSnapshot,
    },
    RemoveCompleted {
        id: TransferId,
        warning: Option<Reason>,
    },
    RemoveBlocked {
        id: TransferId,
        snapshot: DirectJobSnapshot,
    },
}

/// `SftpDemo` 内部持有的单个直传会话控制柄。
pub(super) struct DirectJobControl {
    pub(super) task_tag: String,
    pub(super) session: Arc<tokio::sync::Mutex<DirectCopySession>>,
    /// 仅在用户主动点下「取消」时置 true（H1 / H9：与断线中断通道严格分离）。
    pub(super) user_cancelled: Arc<AtomicBool>,
    /// 当前这一轮执行的中断开关（用户取消或断线都会置 true 以立刻打断当前排队/探测/通道）。
    pub(super) attempt_abort: Arc<AtomicBool>,
    /// 指向 `DirectCopySession` 当前轮次的 `channel_cancel` 开关，取消/断线时无需等异步锁即可立即中断流式通道！
    pub(super) session_channel_cancel: Arc<Mutex<Arc<AtomicBool>>>,
    pub(super) cancel_notify: Arc<Notify>,
    pub(super) source_slot: Weak<Mutex<Option<DirectLiveEndpoint>>>,
    pub(super) source_server_key: String,
    pub(super) target_server_key: String,
    /// 工作任务已派出、还没开始跑会话（在排队或检测中）。这时断线要把会话挂到「状态未知」。
    pub(super) awaiting_start: Arc<AtomicBool>,
    /// 最近一次开跑时两端连接的代次：跑完停在「状态未知」时，只有换了新连接才自动恢复。
    run_epochs: Arc<Mutex<Option<(u64, u64)>>>,
    pub(super) source_host_label: String,
    pub(super) items: Vec<ClipItem>,
    pub(super) target_dir: String,
    pub(super) source_clip: ClipSource,
    pub(super) pending_conflicts: VecDeque<DirectTopConflict>,
    pub(super) run_gen: u64,
    pub(super) has_attempted_transfer: bool,
}

/// 槽位里现在可用、并且还是任务原来那台服务器的连接。没连上或换了服务器都当没连上。
fn slot_endpoint(
    slot: &Mutex<Option<DirectLiveEndpoint>>,
    server_key: &str,
) -> Option<DirectLiveEndpoint> {
    slot.lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .filter(|ep| !ep.host.is_closed() && ep.server_key == server_key)
}

fn weak_slot_endpoint(
    slot: &Weak<Mutex<Option<DirectLiveEndpoint>>>,
    server_key: &str,
) -> Option<DirectLiveEndpoint> {
    slot.upgrade()
        .and_then(|slot| slot_endpoint(&slot, server_key))
}

/// 从主机库或 `server_key`（`user@host:port` / `user@[ipv6]:port`）构造 [`DirectEndpointSpec`]。
pub(super) fn endpoint_spec_for_host(
    host_id: i64,
    host_label: &str,
    server_key: &str,
) -> DirectEndpointSpec {
    if let Ok(db) = crate::host_db::open_database()
        && let Ok(host) = db.host_get(host_id)
        && !host.host.trim().is_empty()
    {
        let username = if !host.username.trim().is_empty() {
            host.username
        } else {
            parse_server_key_parts(server_key).0
        };
        return DirectEndpointSpec {
            label: host_label.to_owned(),
            saved_host: host.host,
            saved_port: host.port,
            username,
        };
    }
    let (username, saved_host, saved_port) = parse_server_key_parts(server_key);
    DirectEndpointSpec {
        label: host_label.to_owned(),
        saved_host,
        saved_port,
        username,
    }
}

fn parse_server_key_parts(server_key: &str) -> (String, String, u16) {
    let (user, host_port) = match server_key.rsplit_once('@') {
        Some((u, hp)) => (u.to_owned(), hp),
        None => ("root".to_owned(), server_key),
    };
    if let Some(rest) = host_port.strip_prefix('[')
        && let Some((ipv6, port_part)) = rest.split_once(']')
    {
        let port = port_part
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(22);
        return (user, ipv6.to_owned(), port);
    }
    if let Some((h, p)) = host_port.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return (user, h.to_owned(), port);
    }
    (user, host_port.to_owned(), 22)
}

pub(super) fn format_attempts_lines(attempts: &[DirectionAttempt]) -> Vec<String> {
    if attempts.is_empty() {
        return vec![t(DirectUiMsg::NotCheckedLine).to_owned()];
    }
    attempts
        .iter()
        .map(|attempt| match &attempt.target {
            Some(target) => format!("{target}: {}", reason_text(&attempt.reason)),
            None => reason_text(&attempt.reason),
        })
        .collect()
}

fn display_name_for_items(items: &[ClipItem]) -> String {
    match items {
        [only] => clip::name_of(&only.path),
        [first, rest @ ..] => format!("{} (+{})", clip::name_of(&first.path), rest.len()),
        [] => String::new(),
    }
}

fn split_items_to_source_root_and_tops(
    items: &[ClipItem],
) -> Result<(String, Vec<String>), String> {
    let Some(first) = items.first() else {
        return Err(t(SftpMsg::ClipNothingToPaste).to_owned());
    };
    let parent_of = |p: &str| -> String {
        let norm = remote_path::normalize(p);
        match norm.rsplit_once('/') {
            Some(("", _)) | None => "/".to_owned(),
            Some((parent, _)) => parent.to_owned(),
        }
    };
    let root = parent_of(&first.path);
    let mut tops = Vec::with_capacity(items.len());
    for item in items {
        if parent_of(&item.path) != root {
            return Err(t(DirectUiMsg::ItemsMustShareRoot).to_owned());
        }
        let name = remote_path::file_name(&item.path);
        if !name.is_empty() && !tops.contains(&name) {
            tops.push(name);
        }
    }
    Ok((root, tops))
}

fn current_preserve_options() -> RsyncPreserveOptions {
    let opts = crate::app_prefs::AppPrefs::load_default_db().transfer_options();
    RsyncPreserveOptions {
        preserve_mtime: opts.preserve_mtime,
        preserve_permissions: opts.preserve_permissions,
    }
}

impl SftpDemo {
    /// 读取本视图当前的直传连接端点（生产连接或测试注入的假主机）。
    pub(super) fn current_direct_endpoint(&self) -> Option<DirectLiveEndpoint> {
        self.direct_endpoint
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .filter(|ep| !ep.host.is_closed())
    }

    /// 供单元测试注入进程内假 [`DirectHost`]（无需真实 SSH 服务器即可驱动完整 P4 界面与队列状态机）。
    #[cfg(test)]
    pub(super) fn set_test_direct_endpoint(
        &mut self,
        host: Arc<dyn DirectHost>,
        spec: DirectEndpointSpec,
    ) {
        let server_key = host.server_key().to_owned();
        *self
            .direct_endpoint
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(DirectLiveEndpoint {
            server_key,
            host,
            spec,
        });
    }

    /// 当前远端栏的 `server_key`（优先取已打开的 SFTP 浏览通道，其次取直传端点槽位）。
    pub(super) fn current_remote_server_key(&self) -> Option<String> {
        self.channel
            .as_ref()
            .map(|c| c.server_key().to_owned())
            .or_else(|| {
                self.direct_endpoint
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .map(|ep| ep.server_key.clone())
            })
    }

    /// 远端栏连接建立（或重连）时刷新本视图的直传端点槽位，并检查本视图及所有以本视图为源的独立标签/左右栏是否有停在 `StatusUnknown` 的直传任务可恢复（H12.3）。
    pub(super) fn refresh_direct_endpoint_on_ready(&mut self, cx: &mut Context<Self>) {
        if let Some(factory) = &self.factory {
            let conn = factory.connection();
            let server_key = self
                .channel
                .as_ref()
                .map(|c| c.server_key().to_owned())
                .or_else(|| conn.identity().map(str::to_owned))
                .unwrap_or_default();
            if !server_key.is_empty() {
                let spec = endpoint_spec_for_host(self.host_id, &self.host_label, &server_key);
                let host: Arc<dyn DirectHost> = conn;
                *self
                    .direct_endpoint
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(DirectLiveEndpoint {
                    server_key: server_key.clone(),
                    host,
                    spec,
                });
                direct_route_cache().invalidate_host(&server_key);
            }
        }
        self.notify_direct_endpoint_reconnected(cx);
    }

    /// H12.3：本视图直传端点就绪/重连后，通知自身、左右栏及所有独立标签视图检查并恢复以本机为源或目标的 `StatusUnknown` 任务。
    pub(super) fn notify_direct_endpoint_reconnected(&mut self, cx: &mut Context<Self>) {
        self.resume_unknown_direct_jobs_if_connected(cx);
        if let Some(parent) = self.parent_peer.as_ref().and_then(|w| w.upgrade()) {
            parent.update(cx, |p, cx| p.resume_unknown_direct_jobs_if_connected(cx));
        }
        if let Some(left) = self.left_remote_entity() {
            left.update(cx, |l, cx| l.resume_unknown_direct_jobs_if_connected(cx));
        }
        for peer in snapshot_other_live_sftp_demos(cx.entity_id(), cx) {
            peer.update(cx, |p, cx| p.resume_unknown_direct_jobs_if_connected(cx));
        }
    }

    /// 远端栏断线时清空直传端点、使直传缓存失效，并把本视图及所有以本视图为源的独立标签里的活跃直传任务立即置为 `StatusUnknown`（H12.3）。
    pub(super) fn handle_direct_disconnect(&mut self, cx: &mut Context<Self>) {
        let my_slot_weak = Arc::downgrade(&self.direct_endpoint);
        let old_key = {
            let mut guard = self
                .direct_endpoint
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.take().map(|ep| ep.server_key)
        };
        if let Some(key) = &old_key {
            direct_route_cache().invalidate_host(key);
        }
        self.transition_live_direct_jobs_to_unknown();
        for peer in snapshot_other_live_sftp_demos(cx.entity_id(), cx) {
            peer.update(cx, |p, cx| {
                if p.transition_direct_jobs_from_source_to_unknown(
                    &my_slot_weak,
                    old_key.as_deref(),
                ) {
                    cx.notify();
                }
            });
        }
    }

    pub(super) fn transition_live_direct_jobs_to_unknown(&mut self) {
        let _ = self.transition_matching_direct_jobs_to_unknown(|_| true);
    }

    fn transition_direct_jobs_from_source_to_unknown(
        &mut self,
        source_slot: &Weak<Mutex<Option<DirectLiveEndpoint>>>,
        source_key: Option<&str>,
    ) -> bool {
        self.transition_matching_direct_jobs_to_unknown(|ctrl| {
            Weak::ptr_eq(&ctrl.source_slot, source_slot)
                || source_key.is_some_and(|k| ctrl.source_server_key == k)
        })
    }

    fn transition_matching_direct_jobs_to_unknown(
        &mut self,
        matches_job: impl Fn(&DirectJobControl) -> bool,
    ) -> bool {
        let mut changed = false;
        for row in &mut self.transfers {
            let Some(meta) = row.direct.as_mut() else {
                continue;
            };
            if matches!(
                meta.state,
                DirectJobState::Probing
                    | DirectJobState::Preparing
                    | DirectJobState::Transferring
                    | DirectJobState::Verifying
                    | DirectJobState::Cancelling
            ) {
                let matched = self.direct_jobs.get(&row.id).is_some_and(&matches_job);
                if !matched {
                    continue;
                }
                if let Some(ctrl) = self.direct_jobs.get_mut(&row.id) {
                    ctrl.run_gen += 1;
                    ctrl.attempt_abort.store(true, Ordering::SeqCst);
                    ctrl.session_channel_cancel
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .store(true, Ordering::SeqCst);
                    ctrl.cancel_notify.notify_waiters();
                    let not_started = ctrl.awaiting_start.load(Ordering::SeqCst);
                    let cancelled = ctrl.user_cancelled.load(Ordering::SeqCst);
                    let disconnect = move |s: &mut DirectCopySession| {
                        if not_started {
                            s.park_for_reconnect(cancelled);
                        } else {
                            s.mark_disconnected();
                        }
                    };
                    if let Ok(mut s) = ctrl.session.try_lock() {
                        disconnect(&mut s);
                    } else if let Ok(rt) = runtime() {
                        let s_arc = Arc::clone(&ctrl.session);
                        rt.spawn(async move {
                            disconnect(&mut *s_arc.lock().await);
                        });
                    }
                }
                meta.state = DirectJobState::StatusUnknown;
                meta.waiting_conflict = false;
                meta.scan_progress = None;
                row.state = TransferState::WaitingReconnect;
                row.speed_bps = 0;
                row.eta_secs = None;
                row.cancelling = false;
                changed = true;
            }
        }
        if changed {
            self.sync_install_state();
        }
        changed
    }

    // ---- 入口动作：直传粘贴 / Ctrl+Shift+V / 直传到左侧或右侧 ----

    /// `Ctrl+Shift+V`（macOS `Cmd+Shift+V`）或空白处右键「直传粘贴」：直传粘贴到当前远端目录。
    pub(super) fn direct_paste_here(&mut self, cx: &mut Context<Self>) {
        let dir = self.remote.path.clone();
        self.direct_paste_into(dir, cx);
    }

    /// 右键远端文件夹点「直传粘贴」：直传粘贴进指定远端目录。
    pub(super) fn direct_paste_into(&mut self, target_dir: String, cx: &mut Context<Self>) {
        let mut menu_ctx = self.menu_context(Side::Remote);
        menu_ctx.current_dir = target_dir.clone();
        if let Some(reason) = super::menu::direct_paste_reason(&menu_ctx) {
            self.warn(reason);
            cx.notify();
            return;
        }
        let Some(content) = clip::get() else {
            self.warn(t(SftpMsg::MenuClipboardEmpty));
            cx.notify();
            return;
        };
        self.start_direct_transfer(content.items, Some(target_dir), content.source, cx);
    }

    /// 双服务器右键「直传到左侧 / 直传到右侧」。
    pub(super) fn direct_transfer_to_peer(
        &mut self,
        to_right: bool,
        entries: &[Entry],
        cx: &mut Context<Self>,
    ) {
        let items = clip::items_from(entries);
        let source = self.remote_clip_source();
        let peer_entity = if to_right {
            self.parent_peer.as_ref().and_then(|w| w.upgrade())
        } else {
            self.left_remote_entity()
        };
        if let Some(peer) = peer_entity {
            peer.update(cx, |target, cx| {
                target.start_direct_transfer(items, None, source, cx);
            });
        }
    }

    /// 发起一次服务器间直传任务（统一队列入列 -> 2 并发名额控制 -> P1 检测 -> P2/P3 执行）。
    pub(super) fn start_direct_transfer(
        &mut self,
        items: Vec<ClipItem>,
        onto: Option<String>,
        source: ClipSource,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            self.warn(t(SftpMsg::DragNotUtf8));
            cx.notify();
            return;
        }
        if onto.is_none() && self.remote.is_switching_dir() {
            self.warn(t(SftpMsg::OpsRemoteDirSwitching));
            cx.notify();
            return;
        }
        let target_dir = onto.unwrap_or_else(|| self.remote.path.clone());
        if target_dir.trim().is_empty() {
            self.warn(t(SftpMsg::OpsRemoteDirHint));
            cx.notify();
            return;
        }

        let Some(target_ep) = self.current_direct_endpoint() else {
            self.warn(t(SftpMsg::NotConnectedYet));
            cx.notify();
            return;
        };
        let Some(source_slot_weak) = source.direct_slot.clone() else {
            self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
            cx.notify();
            return;
        };
        let Some(source_ep) = source_slot_weak
            .upgrade()
            .and_then(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).clone())
            .filter(|ep| !ep.host.is_closed())
        else {
            self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
            cx.notify();
            return;
        };
        if source.server_key.as_deref() == Some(target_ep.server_key.as_str())
            || source_ep.server_key == target_ep.server_key
        {
            self.warn(t(DirectUiMsg::MenuReasonSameServerPaste));
            cx.notify();
            return;
        }

        let (source_root, top_entries) = match split_items_to_source_root_and_tops(&items) {
            Ok(pair) => pair,
            Err(msg) => {
                self.warn(msg);
                cx.notify();
                return;
            }
        };

        let row_id = next_direct_row_id();
        let task_tag = make_direct_task_tag(row_id);
        let input = DirectTransferInput {
            source_root: source_root.clone(),
            top_entries: top_entries.clone(),
            target_root: target_dir.clone(),
            preserve: current_preserve_options(),
            existing_policy: ExistingFilePolicy::NeedsPrompt,
            io_timeout_secs: DEFAULT_RSYNC_IO_TIMEOUT_SECS,
        };
        let session = match DirectCopySession::new(
            task_tag.clone(),
            target_ep.server_key.clone(),
            input,
            TargetLocks::remote(),
            Some(direct_journal()),
        ) {
            Ok(s) => {
                #[cfg(test)]
                let s = {
                    let mut s = s;
                    s.set_term_grace(Duration::from_millis(40));
                    s
                };
                s
            }
            Err(err) => {
                self.warn(reason_text(&err));
                cx.notify();
                return;
            }
        };

        let snap = session.snapshot();
        let initial_chan_cancel = session.channel_cancel_handle();
        let source_host_label = source
            .host_label
            .clone()
            .unwrap_or_else(|| source_ep.spec.label.clone());
        let name = display_name_for_items(&items);
        let (row_source, row_target) = match items.as_slice() {
            [only] => (
                only.path.clone(),
                remote_path::join(&target_dir, &clip::name_of(&only.path)),
            ),
            _ => (source_root, target_dir.clone()),
        };

        let immediate_permit = direct_semaphore().clone().try_acquire_owned().ok();
        let initial_state = if immediate_permit.is_some() {
            DirectJobState::Probing
        } else {
            DirectJobState::Queued
        };

        let mut row = TransferRow::new(
            row_id,
            name,
            Direction::RemoteCopy,
            None,
            row_source,
            row_target,
        );
        row.source_host = Some(source_host_label.clone());
        row.target_host = Some(self.host_label.clone());
        row.total_files = top_entries.len() as u64;
        row.direct = Some(DirectRowMeta {
            state: initial_state.clone(),
            waiting_conflict: false,
            is_resuming: false,
            switching_to_relay: false,
            removing: false,
            process_stop_unconfirmed: false,
            temp_dir_prepared: false,
            direction_used: None,
            address_used: None,
            percent: None,
            verified_summary: None,
            scan_progress: None,
            temp_dir: snap.temp_dir,
            remote_started: false,
        });

        let session_arc = Arc::new(tokio::sync::Mutex::new(session));
        let user_cancelled = Arc::new(AtomicBool::new(false));
        let attempt_abort = Arc::new(AtomicBool::new(false));
        let session_channel_cancel = Arc::new(Mutex::new(initial_chan_cancel));
        let cancel_notify = Arc::new(Notify::new());
        let run_gen = 1u64;

        self.transfers.push(row);
        self.direct_jobs.insert(
            row_id,
            DirectJobControl {
                task_tag,
                session: Arc::clone(&session_arc),
                user_cancelled,
                attempt_abort,
                session_channel_cancel,
                cancel_notify,
                source_slot: source_slot_weak,
                source_server_key: source_ep.server_key.clone(),
                target_server_key: target_ep.server_key.clone(),
                awaiting_start: Arc::new(AtomicBool::new(false)),
                run_epochs: Arc::new(Mutex::new(None)),
                source_host_label,
                items,
                target_dir,
                source_clip: source,
                pending_conflicts: VecDeque::new(),
                run_gen,
                has_attempted_transfer: false,
            },
        );
        self.queue_open = true;
        self.sync_install_state();
        self.say(if initial_state == DirectJobState::Queued {
            t(DirectUiMsg::StatusDirectQueued)
        } else {
            t(DirectUiMsg::StatusProbingStarted)
        });

        self.spawn_direct_worker(
            row_id,
            run_gen,
            DirectWorkerMode::InitialRun {
                preacquired: immediate_permit,
            },
            source_ep,
            target_ep,
        );
        cx.notify();
    }

    fn spawn_direct_worker(
        &mut self,
        row_id: TransferId,
        run_gen: u64,
        mode: DirectWorkerMode,
        source_ep: DirectLiveEndpoint,
        target_ep: DirectLiveEndpoint,
    ) {
        let Ok(rt) = runtime() else {
            self.warn(t(SftpMsg::OpsNoRuntime));
            return;
        };
        let Some(ctrl) = self.direct_jobs.get(&row_id) else {
            return;
        };
        let session_arc = Arc::clone(&ctrl.session);
        let user_cancelled = Arc::clone(&ctrl.user_cancelled);
        let attempt_abort = Arc::clone(&ctrl.attempt_abort);
        let session_chan_slot = Arc::clone(&ctrl.session_channel_cancel);
        let cancel_notify = Arc::clone(&ctrl.cancel_notify);
        let sender = self.sender.clone();
        let awaiting_start = Arc::clone(&ctrl.awaiting_start);
        awaiting_start.store(true, Ordering::SeqCst);
        let run_epochs = Arc::clone(&ctrl.run_epochs);
        let source_slot = ctrl.source_slot.clone();
        let source_key = ctrl.source_server_key.clone();
        let target_slot = Arc::clone(&self.direct_endpoint);
        let target_key = ctrl.target_server_key.clone();

        rt.spawn(async move {
            #[derive(Clone, Copy, PartialEq, Eq)]
            enum RunKind {
                Initial,
                ResumeAfterConflict,
                Retry,
                Reconnected,
            }
            let (run_kind, preacquired) = match mode {
                DirectWorkerMode::InitialRun { preacquired } => (RunKind::Initial, preacquired),
                DirectWorkerMode::ResumeAfterConflict => (RunKind::ResumeAfterConflict, None),
                DirectWorkerMode::Retry => (RunKind::Retry, None),
                DirectWorkerMode::Reconnected => (RunKind::Reconnected, None),
            };
            let is_resuming = run_kind != RunKind::Initial;

            // 1. 获取直传独立并发名额（最多 2 个同时跑；排队期间点取消或断线可立即唤醒退出！）
            let _permit = match preacquired {
                Some(p) => p,
                None => {
                    tokio::select! {
                        biased;
                        _ = cancel_notify.notified() => {
                            if attempt_abort.load(Ordering::SeqCst) {
                                if user_cancelled.load(Ordering::SeqCst) {
                                    let mut s = session_arc.lock().await;
                                    s.request_cancel();
                                    let _ = s.cancel(source_ep.host.as_ref(), target_ep.host.as_ref()).await;
                                    let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                                        id: row_id,
                                        run_gen,
                                        snapshot: s.snapshot(),
                                        pending_conflicts: Vec::new(),
                                        is_resuming: false,
                                    }));
                                }
                                return;
                            }
                            match direct_semaphore().clone().acquire_owned().await {
                                Ok(p) => p,
                                Err(_) => return,
                            }
                        }
                        res = direct_semaphore().clone().acquire_owned() => {
                            match res {
                                Ok(p) => p,
                                Err(_) => return,
                            }
                        }
                    }
                }
            };

            if attempt_abort.load(Ordering::SeqCst) {
                if user_cancelled.load(Ordering::SeqCst) {
                    let mut s = session_arc.lock().await;
                    s.request_cancel();
                    let _ = s
                        .cancel(source_ep.host.as_ref(), target_ep.host.as_ref())
                        .await;
                    let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                        id: row_id,
                        run_gen,
                        snapshot: s.snapshot(),
                        pending_conflicts: Vec::new(),
                        is_resuming: false,
                    }));
                }
                return;
            }

            // J5：排队期间连接可能已经换过。用现在槽位里的连接，身份必须和任务原来的一样。
            let (Some(source_ep), Some(target_ep)) = (
                weak_slot_endpoint(&source_slot, &source_key),
                slot_endpoint(&target_slot, &target_key),
            ) else {
                let mut s = session_arc.lock().await;
                s.park_for_reconnect(user_cancelled.load(Ordering::SeqCst));
                let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                    id: row_id,
                    run_gen,
                    snapshot: s.snapshot(),
                    pending_conflicts: Vec::new(),
                    is_resuming: false,
                }));
                return;
            };
            *run_epochs.lock().unwrap_or_else(|p| p.into_inner()) = Some((
                source_ep.host.connection_epoch(),
                target_ep.host.connection_epoch(),
            ));

            // 排队排到名额了：通知界面切成「正在检测能否直传」
            let need_full_initial_probe = {
                let s = session_arc.lock().await;
                let mut snap = s.snapshot();
                snap.state = DirectJobState::Probing;
                let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                    id: row_id,
                    run_gen,
                    snapshot: snap,
                    pending_conflicts: Vec::new(),
                    is_resuming,
                }));
                run_kind == RunKind::Initial
                    || (run_kind == RunKind::Reconnected
                        && !s.initial_snapshot_recorded()
                        && !s.cancel_requested())
            };

            // 2. 首次启动（或检测阶段断线后重连）且缓存未命中时，先跑 P1 双方向完整检测：不可用时把推/拉两个方向的具体原因完整弹窗展示！
            if need_full_initial_probe {
                let cached = direct_route_cache().get(
                    source_ep.host.as_ref(),
                    target_ep.host.as_ref(),
                    Instant::now(),
                );
                if cached.is_none() {
                    let probe = probe_direct_route(
                        source_ep.host.as_ref(),
                        &source_ep.spec,
                        target_ep.host.as_ref(),
                        &target_ep.spec,
                        &attempt_abort,
                    )
                    .await;
                    match probe {
                        DirectProbeOutcome::Available(route) => {
                            direct_route_cache().put(
                                source_ep.host.as_ref(),
                                target_ep.host.as_ref(),
                                route,
                                Instant::now(),
                            );
                        }
                        DirectProbeOutcome::Cancelled => {
                            if user_cancelled.load(Ordering::SeqCst) {
                                let mut s = session_arc.lock().await;
                                s.request_cancel();
                                let _ = s
                                    .cancel(source_ep.host.as_ref(), target_ep.host.as_ref())
                                    .await;
                                let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                                    id: row_id,
                                    run_gen,
                                    snapshot: s.snapshot(),
                                    pending_conflicts: Vec::new(),
                                    is_resuming: false,
                                }));
                            }
                            return;
                        }
                        DirectProbeOutcome::Unavailable(report) => {
                            if source_ep.host.is_closed() || target_ep.host.is_closed() {
                                let mut s = session_arc.lock().await;
                                s.mark_disconnected();
                                let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                                    id: row_id,
                                    run_gen,
                                    snapshot: s.snapshot(),
                                    pending_conflicts: Vec::new(),
                                    is_resuming: false,
                                }));
                            } else {
                                let temp_prepared = session_arc.lock().await.temp_dir_prepared();
                                let _ = sender.send(SftpEvent::Direct(
                                    DirectEvent::InitialProbeUnavailable {
                                        id: row_id,
                                        run_gen,
                                        report,
                                        temp_dir_prepared: temp_prepared,
                                    },
                                ));
                            }
                            return;
                        }
                    }
                }
            }

            // 3. 进入会话执行（每次正式传之前仍会重做随机 0600 文件 + boot_id 双重身份确认）
            let mut s = session_arc.lock().await;
            if attempt_abort.load(Ordering::SeqCst) {
                if user_cancelled.load(Ordering::SeqCst) {
                    s.request_cancel();
                } else {
                    s.park_for_reconnect(false);
                }
                return;
            }
            awaiting_start.store(false, Ordering::SeqCst);
            // H1：在进入执行前先把会话与界面手里的通道开关同步换成全新的一把！
            *session_chan_slot
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = s.prepare_fresh_channel_cancel();

            let progress_tx = sender.clone();
            let scan_tx = sender.clone();
            let state_tx = sender.clone();
            let abort_watch = Arc::clone(&attempt_abort);
            let slot_for_progress = Arc::clone(&session_chan_slot);

            let on_progress = move |frame: ProgressFrame| {
                if abort_watch.load(Ordering::SeqCst) {
                    slot_for_progress
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .store(true, Ordering::SeqCst);
                }
                let _ = progress_tx.send(SftpEvent::Direct(DirectEvent::ProgressFrameUpdated {
                    id: row_id,
                    run_gen,
                    frame,
                    is_resuming,
                }));
            };
            let on_scan = move |prog: DirectScanProgress| {
                let _ = scan_tx.send(SftpEvent::Direct(DirectEvent::ScanProgress {
                    id: row_id,
                    run_gen,
                    progress: prog,
                }));
            };
            let on_state_change = move |snapshot: DirectJobSnapshot| {
                let _ = state_tx.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                    id: row_id,
                    run_gen,
                    snapshot,
                    pending_conflicts: Vec::new(),
                    is_resuming,
                }));
            };

            let mut run_fut = Box::pin(async {
                match run_kind {
                    RunKind::Initial | RunKind::ResumeAfterConflict => {
                        let _ = s
                            .run_with_callbacks(
                                direct_route_cache(),
                                source_ep.host.as_ref(),
                                &source_ep.spec,
                                target_ep.host.as_ref(),
                                &target_ep.spec,
                                Some(&on_scan),
                                Some(&on_state_change),
                                &on_progress,
                            )
                            .await;
                    }
                    RunKind::Retry => {
                        let _ = s
                            .retry_with_callbacks(
                                direct_route_cache(),
                                source_ep.host.as_ref(),
                                &source_ep.spec,
                                target_ep.host.as_ref(),
                                &target_ep.spec,
                                Some(&on_scan),
                                Some(&on_state_change),
                                &on_progress,
                            )
                            .await;
                    }
                    RunKind::Reconnected => {
                        let _ = s
                            .handle_reconnected_with_callbacks(
                                direct_route_cache(),
                                source_ep.host.as_ref(),
                                &source_ep.spec,
                                target_ep.host.as_ref(),
                                &target_ep.spec,
                                Some(&on_scan),
                                Some(&on_state_change),
                                &on_progress,
                            )
                            .await;
                    }
                }
            });

            let aborted = tokio::select! {
                _ = &mut run_fut => false,
                _ = cancel_notify.notified() => true,
            };
            drop(run_fut);
            if aborted {
                // 外部发起了取消或断线：放开 `s` 锁，交给取消/断线流程接管停止两端远端进程！
                return;
            }

            *session_chan_slot
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = s.channel_cancel_handle();
            // H13.3：重试或缓存失效后检测不通过时，和首次启动一样弹出包含推/拉两个方向完整原因的对话框！
            if let Some(report) = s.take_last_unavailable_report() {
                let temp_prepared = s.temp_dir_prepared();
                let _ = sender.send(SftpEvent::Direct(DirectEvent::InitialProbeUnavailable {
                    id: row_id,
                    run_gen,
                    report,
                    temp_dir_prepared: temp_prepared,
                }));
                return;
            }
            let pending = s.pending_top_conflicts().to_vec();
            let final_snap = s.snapshot();
            let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                id: row_id,
                run_gen,
                snapshot: final_snap,
                pending_conflicts: pending,
                is_resuming,
            }));
        });
    }

    /// 处理后台发回的直传事件。
    pub(super) fn apply_direct_event(
        &mut self,
        event: DirectEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DirectEvent::ProgressFrameUpdated {
                id,
                run_gen,
                frame,
                is_resuming,
            } => {
                if let Some(ctrl) = self.direct_jobs.get_mut(&id) {
                    if ctrl.run_gen != run_gen {
                        return;
                    }
                    ctrl.has_attempted_transfer = true;
                } else {
                    return;
                }
                if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
                    && let Some(meta) = row.direct.as_mut()
                {
                    meta.state = DirectJobState::Transferring;
                    meta.is_resuming = is_resuming;
                    meta.remote_started = true;
                    meta.percent = frame.percent;
                    meta.scan_progress = None;
                    row.state = TransferState::Running;
                    row.done_bytes = frame
                        .transferred_bytes
                        .min(row.total_bytes.max(frame.transferred_bytes));
                    if let Some(files) = frame.xfr_done {
                        row.done_files = row.done_files.max(files);
                    }
                    row.speed_bps = frame.speed_bps.unwrap_or(0);
                    row.eta_secs = frame.eta_secs;
                }
            }
            DirectEvent::ScanProgress {
                id,
                run_gen,
                progress,
            } => {
                if self.direct_jobs.get(&id).map(|c| c.run_gen) != Some(run_gen) {
                    return;
                }
                if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
                    && let Some(meta) = row.direct.as_mut()
                {
                    meta.scan_progress = Some(progress);
                    if matches!(
                        progress.stage,
                        DirectScanStage::PreparingSource | DirectScanStage::PreparingTarget
                    ) && matches!(meta.state, DirectJobState::Probing)
                    {
                        meta.state = DirectJobState::Preparing;
                    }
                }
            }
            DirectEvent::InitialProbeUnavailable {
                id,
                run_gen,
                report,
                temp_dir_prepared,
            } => {
                let Some(ctrl) = self.direct_jobs.get(&id) else {
                    return;
                };
                if ctrl.run_gen != run_gen {
                    return;
                }
                let is_retry_after_attempt = ctrl.has_attempted_transfer
                    || temp_dir_prepared
                    || self
                        .transfers
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| r.direct.as_ref())
                        .is_some_and(|m| m.remote_started || m.temp_dir_prepared);
                let source_host = ctrl.source_host_label.clone();
                let target_host = self.host_label.clone();
                let push_lines = format_attempts_lines(&report.push_attempts);
                let pull_lines = format_attempts_lines(&report.pull_attempts);
                let first_reason = push_lines
                    .first()
                    .or_else(|| pull_lines.first())
                    .cloned()
                    .unwrap_or_else(|| t(DirectUiMsg::UnavailableTitle).to_owned());

                let dialog_data = DirectUnavailableDialog {
                    job_id: id,
                    source_host,
                    target_host,
                    push_lines,
                    pull_lines,
                    items: ctrl.items.clone(),
                    target_dir: ctrl.target_dir.clone(),
                    source_clip: ctrl.source_clip.clone(),
                    is_retry_after_attempt,
                };

                if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
                    && let Some(meta) = row.direct.as_mut()
                {
                    meta.state = DirectJobState::NeedsAttention(Reason::new(
                        rk::DIRECT_EXEC_FAILED,
                        first_reason.clone(),
                    ));
                    meta.temp_dir_prepared |= temp_dir_prepared;
                    meta.process_stop_unconfirmed = false;
                    meta.waiting_conflict = false;
                    meta.scan_progress = None;
                    row.state = TransferState::Failed(first_reason.clone());
                    row.finished = Some(Instant::now());
                }
                self.sync_install_state();
                self.warn(format!(
                    "{}{first_reason}",
                    t(DirectUiMsg::StatusDirectFailedPrefix)
                ));
                self.dialog = Some(Dialog::DirectUnavailable(dialog_data));
                window.focus(&self.dialog_focus, cx);
            }
            DirectEvent::StateUpdated {
                id,
                run_gen,
                snapshot,
                pending_conflicts,
                is_resuming,
            } => {
                if let Some(ctrl) = self.direct_jobs.get_mut(&id) {
                    if run_gen != ctrl.run_gen {
                        return;
                    }
                    if matches!(
                        snapshot.state,
                        DirectJobState::Transferring
                            | DirectJobState::Verifying
                            | DirectJobState::Done
                    ) {
                        ctrl.has_attempted_transfer = true;
                    }
                    ctrl.pending_conflicts = pending_conflicts.into_iter().collect();
                } else {
                    return;
                }

                let waiting_conflict = self
                    .direct_jobs
                    .get(&id)
                    .is_some_and(|c| !c.pending_conflicts.is_empty());
                let first_conflict_suggestion = self
                    .direct_jobs
                    .get(&id)
                    .and_then(|c| c.pending_conflicts.front())
                    .map(|c| c.suggested_new_name.clone());

                let mut finished_target_for_refresh: Option<String> = None;
                let mut status_msg: Option<(String, bool)> = None;

                if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
                    && let Some(meta) = row.direct.as_mut()
                {
                    meta.state = snapshot.state.clone();
                    meta.removing = false;
                    meta.process_stop_unconfirmed = snapshot.process_stop_unconfirmed;
                    meta.temp_dir_prepared = snapshot.temp_dir_prepared;
                    meta.waiting_conflict = waiting_conflict;
                    meta.is_resuming = is_resuming;
                    meta.percent = snapshot.percent;
                    meta.temp_dir = snapshot.temp_dir.clone();
                    if matches!(
                        snapshot.state,
                        DirectJobState::Transferring
                            | DirectJobState::Verifying
                            | DirectJobState::Done
                    ) || snapshot.runner_pid.is_some()
                    {
                        meta.remote_started = true;
                    }
                    if let Some(route) = &snapshot.route {
                        meta.direction_used = Some(route.direction);
                        meta.address_used = Some(format!(
                            "{}@{}:{}",
                            route.peer_username,
                            route.peer_address.rsync_host(),
                            route.peer_port
                        ));
                    }
                    meta.verified_summary = snapshot.verified_summary.as_ref().map(reason_text);
                    if !matches!(
                        snapshot.state,
                        DirectJobState::Preparing | DirectJobState::Verifying
                    ) {
                        meta.scan_progress = None;
                    }

                    if snapshot.total_files > 0
                        || matches!(
                            snapshot.state,
                            DirectJobState::Transferring
                                | DirectJobState::Verifying
                                | DirectJobState::Done
                                | DirectJobState::Skipped
                        )
                    {
                        row.total_files = snapshot.total_files;
                    } else {
                        row.total_files = snapshot.total_files.max(row.total_files);
                    }
                    row.done_files = snapshot.done_files;
                    row.skipped_files = snapshot.skipped_files;
                    row.total_bytes = snapshot.total_bytes;
                    row.done_bytes = snapshot.done_bytes;
                    row.skipped_bytes = snapshot.skipped_bytes;
                    row.speed_bps = snapshot.speed_bps.unwrap_or(0);
                    row.eta_secs = snapshot.eta_secs;
                    row.landed = snapshot.landed_target.clone();
                    row.notes = snapshot.notes.iter().map(reason_text).collect();
                    row.skipped_notes = snapshot
                        .notes
                        .iter()
                        .filter(|n| {
                            matches!(
                                n.key(),
                                rk::DIRECT_NOTE_SKIPPED_SYMLINK | rk::DIRECT_NOTE_SKIPPED_SPECIAL
                            )
                        })
                        .count();

                    match &snapshot.state {
                        DirectJobState::Queued => {
                            row.state = TransferState::Queued;
                            row.finished = None;
                            row.cancelling = false;
                        }
                        DirectJobState::Probing => {
                            row.state = TransferState::Planning;
                            row.finished = None;
                        }
                        DirectJobState::Preparing => {
                            row.state = TransferState::Planning;
                            row.finished = None;
                            status_msg = Some((
                                format!(
                                    "{}{}",
                                    t(DirectUiMsg::StatusDirectPreparingPrefix),
                                    row.name
                                ),
                                false,
                            ));
                        }
                        DirectJobState::Transferring => {
                            row.state = TransferState::Running;
                            row.finished = None;
                            status_msg = Some((
                                format!(
                                    "{}{}",
                                    t(DirectUiMsg::StatusDirectTransferringPrefix),
                                    row.name
                                ),
                                false,
                            ));
                        }
                        DirectJobState::Verifying => {
                            row.state = TransferState::Running;
                            row.finished = None;
                            status_msg = Some((
                                format!(
                                    "{}{}",
                                    t(DirectUiMsg::StatusDirectVerifyingPrefix),
                                    row.name
                                ),
                                false,
                            ));
                        }
                        DirectJobState::Cancelling => {
                            row.state = TransferState::Running;
                            row.cancelling = true;
                        }
                        DirectJobState::StatusUnknown => {
                            row.state = TransferState::WaitingReconnect;
                            row.cancelling = false;
                        }
                        DirectJobState::NeedsAttention(reason) => {
                            row.cancelling = false;
                            if waiting_conflict {
                                row.state = TransferState::WaitingConflict;
                                status_msg = Some((t(SftpMsg::WaitingConflict).to_owned(), true));
                            } else {
                                let msg = reason_text(reason);
                                row.state = TransferState::Failed(msg.clone());
                                row.finished.get_or_insert_with(Instant::now);
                                status_msg = Some((
                                    format!(
                                        "{}{}{}",
                                        t(DirectUiMsg::StatusDirectFailedPrefix),
                                        row.name,
                                        crate::i18n::parens(&msg)
                                    ),
                                    true,
                                ));
                            }
                        }
                        DirectJobState::Done => {
                            row.state = TransferState::Done;
                            row.cancelling = false;
                            row.finished.get_or_insert_with(Instant::now);
                            finished_target_for_refresh = Some(row.shown_target().to_owned());
                            status_msg = Some((
                                format!("{}{}", t(DirectUiMsg::StatusDirectDonePrefix), row.name),
                                false,
                            ));
                        }
                        DirectJobState::Cancelled => {
                            row.state = TransferState::Cancelled;
                            row.cancelling = false;
                            row.finished.get_or_insert_with(Instant::now);
                            status_msg =
                                Some((t(DirectUiMsg::StatusDirectCancelled).to_owned(), false));
                        }
                        DirectJobState::Skipped => {
                            row.state = TransferState::Skipped;
                            row.cancelling = false;
                            row.finished.get_or_insert_with(Instant::now);
                            status_msg = Some((
                                format!(
                                    "{}{}",
                                    t(DirectUiMsg::StatusDirectSkippedPrefix),
                                    row.name
                                ),
                                false,
                            ));
                        }
                    }
                }

                if let Some(suggested) = first_conflict_suggestion {
                    self.direct_conflict_name_input
                        .update(cx, |input, cx| input.set_value(suggested, window, cx));
                }
                self.sync_install_state();
                if let Some((msg, is_err)) = status_msg {
                    if is_err {
                        self.warn(msg);
                    } else {
                        self.say(msg);
                    }
                }
                if let Some(target_path) = finished_target_for_refresh {
                    self.mark_transfer_done(Direction::RemoteCopy, &target_path);
                    self.tick_auto_refresh(cx);
                }
                // J5：槽位可能先换好了新连接，这条「状态未知」后到，重连通知已经过去。
                if snapshot.state == DirectJobState::StatusUnknown {
                    self.resume_unknown_direct_job_if_reconnected(id, cx);
                }
            }
            DirectEvent::ReadyToSwitchToRelay { id, warning } => {
                if !self.start_relay_for_direct_job(id, cx) {
                    // 直传那边已经停干净了，中转没能开始：这一行留着，可以重试或再点一次。
                    if let Some(meta) = super::transfer::find_row(&mut self.transfers, id)
                        .and_then(|row| row.direct.as_mut())
                    {
                        meta.switching_to_relay = false;
                        meta.temp_dir_prepared = warning.is_some();
                    }
                    self.sync_install_state();
                    cx.notify();
                    return;
                }
                match warning {
                    Some(w) => self.warn(reason_text(&w)),
                    None => self.say(t(DirectUiMsg::StatusSwitchedToRelay)),
                }
            }
            DirectEvent::SwitchToRelayBlocked { id, snapshot } => {
                let mut warn_msg = t(DirectUiMsg::StatusBlockedWhileUnknown).to_owned();
                if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
                    && let Some(meta) = row.direct.as_mut()
                {
                    meta.switching_to_relay = false;
                    meta.process_stop_unconfirmed = snapshot.process_stop_unconfirmed;
                    meta.temp_dir_prepared = snapshot.temp_dir_prepared;
                    meta.state = snapshot.state.clone();
                    match &snapshot.state {
                        DirectJobState::StatusUnknown => {
                            row.state = TransferState::WaitingReconnect;
                        }
                        DirectJobState::NeedsAttention(reason) => {
                            let msg = reason_text(reason);
                            row.state = TransferState::Failed(msg.clone());
                            warn_msg = msg;
                        }
                        _ => {}
                    }
                }
                self.sync_install_state();
                self.warn(warn_msg);
            }
            DirectEvent::RemoveCompleted { id, warning } => {
                self.transfers.retain(|r| r.id != id);
                self.queue_expanded_history.remove(&id);
                self.direct_jobs.remove(&id);
                self.sync_install_state();
                match warning {
                    Some(w) => self.warn(reason_text(&w)),
                    None => self.say(t(SftpMsg::TransferRemoved)),
                }
            }
            DirectEvent::RemoveBlocked { id, snapshot } => {
                let mut warn_msg = t(DirectUiMsg::StatusBlockedWhileUnknown).to_owned();
                if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
                    && let Some(meta) = row.direct.as_mut()
                {
                    meta.removing = false;
                    meta.process_stop_unconfirmed = snapshot.process_stop_unconfirmed;
                    meta.temp_dir_prepared = snapshot.temp_dir_prepared;
                    meta.state = snapshot.state.clone();
                    if let DirectJobState::NeedsAttention(reason) = &snapshot.state {
                        let msg = reason_text(reason);
                        row.state = TransferState::Failed(msg.clone());
                        warn_msg = msg;
                    }
                }
                self.sync_install_state();
                self.warn(warn_msg);
            }
        }
        cx.notify();
    }

    // ---- 队列行上的用户操作 ----

    pub(super) fn owns_direct_job(&self, id: TransferId) -> bool {
        self.direct_jobs.contains_key(&id)
            || self
                .transfers
                .iter()
                .any(|r| r.id == id && r.direct.is_some())
    }

    /// 取消一条直传任务：立即打取消标记、唤醒排队或流式通道，并在后台确认两台服务器上的 `ZT_TASK` 进程全部退出后才转「已取消」（断线则转「状态未知」）。
    pub(super) fn cancel_direct_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if !self.owns_direct_job(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.cancel_direct_transfer(id, cx));
            cx.notify();
            return;
        }
        let Some(row_check) = self.transfers.iter().find(|r| r.id == id) else {
            return;
        };
        if !row_check
            .direct
            .as_ref()
            .is_some_and(|m| m.is_live_cancellable())
        {
            return;
        }
        let Some(ctrl) = self.direct_jobs.get_mut(&id) else {
            return;
        };
        ctrl.pending_conflicts.clear();
        ctrl.user_cancelled.store(true, Ordering::SeqCst);
        ctrl.attempt_abort.store(true, Ordering::SeqCst);
        ctrl.session_channel_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .store(true, Ordering::SeqCst);
        ctrl.cancel_notify.notify_waiters();
        if let Ok(mut guard) = ctrl.session.try_lock() {
            guard.request_cancel();
        }
        ctrl.run_gen += 1;
        let cancel_gen = ctrl.run_gen;
        let session_arc = Arc::clone(&ctrl.session);
        let src_ep_opt = weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key);
        let dst_ep_opt = slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key);
        let not_started = ctrl.awaiting_start.load(Ordering::SeqCst);

        if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
            && let Some(meta) = row.direct.as_mut()
        {
            meta.state = DirectJobState::Cancelling;
            meta.waiting_conflict = false;
            row.cancelling = true;
        }
        self.say(t(DirectUiMsg::StatusDirectCancelling));
        self.sync_install_state();

        if let Ok(rt) = runtime() {
            let sender = self.sender.clone();
            rt.spawn(async move {
                let mut s = session_arc.lock().await;
                // H9：点取消的那一刻必须先在会话里记下粘性取消标记，再看两边连接是否在线！
                s.request_cancel();
                match (src_ep_opt, dst_ep_opt) {
                    (Some(src), Some(dst)) => {
                        let _ = s.cancel(src.host.as_ref(), dst.host.as_ref()).await;
                    }
                    // 还没开跑就取消、又没连上：挂起等重连，恢复时报「已取消」。
                    _ if not_started => s.park_for_reconnect(true),
                    _ => s.mark_disconnected(),
                }
                let _ = sender.send(SftpEvent::Direct(DirectEvent::StateUpdated {
                    id,
                    run_gen: cancel_gen,
                    snapshot: s.snapshot(),
                    pending_conflicts: Vec::new(),
                    is_resuming: false,
                }));
            });
        }
        cx.notify();
    }

    /// 点「重试直传」（`StatusUnknown` 期间严禁重试；重连/失败后走 `session.retry` 完整重检身份、方向与完成记录）。
    pub(super) fn retry_direct_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if !self.owns_direct_job(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.retry_direct_transfer(id, cx));
            cx.notify();
            return;
        }
        let can_retry = self
            .transfers
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.direct.as_ref())
            .is_some_and(|m| m.can_retry_or_recheck_row());
        if !can_retry {
            self.warn(t(DirectUiMsg::StatusBlockedWhileUnknown));
            cx.notify();
            return;
        }
        let Some(ctrl) = self.direct_jobs.get_mut(&id) else {
            return;
        };
        let Some(target_ep) = slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key) else {
            self.warn(t(SftpMsg::NotConnectedYet));
            cx.notify();
            return;
        };
        let Some(source_ep) = ctrl
            .source_slot
            .upgrade()
            .and_then(|s| s.lock().unwrap_or_else(|p| p.into_inner()).clone())
            .filter(|ep| !ep.host.is_closed())
        else {
            self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
            cx.notify();
            return;
        };
        if source_ep.server_key != ctrl.source_server_key {
            self.warn(t(SftpMsg::PasteSourceChanged));
            cx.notify();
            return;
        }

        ctrl.user_cancelled = Arc::new(AtomicBool::new(false));
        ctrl.attempt_abort = Arc::new(AtomicBool::new(false));
        ctrl.cancel_notify = Arc::new(Notify::new());
        ctrl.pending_conflicts.clear();
        ctrl.run_gen += 1;
        let run_gen = ctrl.run_gen;
        let has_attempted = ctrl.has_attempted_transfer
            || self
                .transfers
                .iter()
                .find(|r| r.id == id)
                .and_then(|r| r.direct.as_ref())
                .is_some_and(|m| m.remote_started || m.is_process_unconfirmed());

        if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
            && let Some(meta) = row.direct.as_mut()
        {
            meta.state = DirectJobState::Probing;
            meta.waiting_conflict = false;
            meta.is_resuming = has_attempted;
            meta.percent = None;
            row.state = TransferState::Planning;
            row.finished = None;
            row.cancelling = false;
            row.started = Instant::now();
        }
        self.sync_install_state();
        self.say(t(SftpMsg::TransferRetrying));

        let worker_mode = if has_attempted {
            DirectWorkerMode::Retry
        } else {
            DirectWorkerMode::InitialRun { preacquired: None }
        };
        self.spawn_direct_worker(id, run_gen, worker_mode, source_ep, target_ep);
        cx.notify();
    }

    /// 传输中途失败后点「改用本机中转」（P4 第 5 条）：必须先停掉两台服务器上的远端进程并清掉直传临时目录，确认干净后才发起中转！
    pub(super) fn switch_direct_to_relay(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if !self.owns_direct_job(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| child.switch_direct_to_relay(id, cx));
            cx.notify();
            return;
        }
        let allowed = self
            .transfers
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.direct.as_ref())
            .is_some_and(|m| m.can_switch_to_relay_row());
        if !allowed {
            self.warn(t(DirectUiMsg::StatusBlockedWhileUnknown));
            cx.notify();
            return;
        }
        let Some(ctrl) = self.direct_jobs.get_mut(&id) else {
            return;
        };
        // 换了服务器的话，中转会粘贴到别的机器上。
        let Some(target_ep) = slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key) else {
            self.warn(t(SftpMsg::NotConnectedYet));
            cx.notify();
            return;
        };
        let Some(source_ep) = weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key) else {
            self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
            cx.notify();
            return;
        };

        let needs_remote_cleanup = self
            .transfers
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.direct.as_ref())
            .is_some_and(|m| m.remote_started || m.temp_dir_prepared);
        if !needs_remote_cleanup && !ctrl.has_attempted_transfer {
            self.start_relay_for_direct_job(id, cx);
            cx.notify();
            return;
        }

        if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
            && let Some(meta) = row.direct.as_mut()
        {
            meta.switching_to_relay = true;
        }
        ctrl.attempt_abort.store(true, Ordering::SeqCst);
        ctrl.session_channel_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .store(true, Ordering::SeqCst);
        ctrl.cancel_notify.notify_waiters();
        ctrl.run_gen += 1;
        let session_arc = Arc::clone(&ctrl.session);
        let source_label = ctrl.source_host_label.clone();
        let target_label = self.host_label.clone();
        let sender = self.sender.clone();
        self.say(t(DirectUiMsg::StatusStoppingBeforeRelay));

        if let Ok(rt) = runtime() {
            rt.spawn(async move {
                let mut s = session_arc.lock().await;
                match s
                    .cleanup_before_remove_or_relay(
                        Some(source_ep.host.as_ref()),
                        &source_label,
                        Some(target_ep.host.as_ref()),
                        &target_label,
                    )
                    .await
                {
                    Ok(warning) => {
                        let _ = sender.send(SftpEvent::Direct(DirectEvent::ReadyToSwitchToRelay {
                            id,
                            warning,
                        }));
                    }
                    Err(_) => {
                        let _ = sender.send(SftpEvent::Direct(DirectEvent::SwitchToRelayBlocked {
                            id,
                            snapshot: s.snapshot(),
                        }));
                    }
                }
            });
        }
        cx.notify();
    }

    /// 用本机中转重做一条直传任务。两边必须还是原来的服务器，中转受理了才去掉原来那一行；
    /// 没受理时已经给出提示，原任务保留。
    fn start_relay_for_direct_job(&mut self, id: TransferId, cx: &mut Context<Self>) -> bool {
        let Some(ctrl) = self.direct_jobs.get(&id) else {
            return false;
        };
        if slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key).is_none() {
            self.warn(t(SftpMsg::NotConnectedYet));
            return false;
        }
        if weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key).is_none() {
            self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
            return false;
        }
        let (items, target_dir, source) = (
            ctrl.items.clone(),
            ctrl.target_dir.clone(),
            ctrl.source_clip.clone(),
        );
        if !self.start_paste(items, Side::Remote, target_dir, source, true, cx) {
            return false;
        }
        self.direct_jobs.remove(&id);
        self.transfers.retain(|r| r.id != id);
        self.queue_expanded_history.remove(&id);
        self.sync_install_state();
        true
    }

    /// 「无法直传」弹窗里用户主动点了「改用本机中转」。
    pub(super) fn confirm_direct_unavailable_relay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::DirectUnavailable(d)) = self.dialog.take() else {
            return;
        };
        if d.is_retry_after_attempt && self.direct_jobs.contains_key(&d.job_id) {
            self.focus_pane(Side::Remote, window, cx);
            self.switch_direct_to_relay(d.job_id, cx);
            return;
        }
        let started = self.start_paste(
            d.items.clone(),
            Side::Remote,
            d.target_dir.clone(),
            d.source_clip.clone(),
            true,
            cx,
        );
        if !started {
            // 没能开始：弹窗留着，等能开始了再点。
            self.dialog = Some(Dialog::DirectUnavailable(d));
            cx.notify();
            return;
        }
        self.focus_pane(Side::Remote, window, cx);
        self.direct_jobs.remove(&d.job_id);
        self.transfers.retain(|r| r.id != d.job_id);
        self.queue_expanded_history.remove(&d.job_id);
        self.sync_install_state();
        cx.notify();
    }

    /// 「无法直传」弹窗里用户点了「取消」（或按 Esc / 点遮罩）：绝不发起中转；
    /// 首次探测未启动过远端操作时清掉探测行，若是失败后重试触发的弹窗则保留队列中的失败记录供用户后续处理。
    pub(super) fn cancel_direct_unavailable(&mut self, job_id: TransferId) {
        let keep_failed_row = self
            .direct_jobs
            .get(&job_id)
            .is_some_and(|c| c.has_attempted_transfer)
            || self
                .transfers
                .iter()
                .find(|r| r.id == job_id)
                .and_then(|r| r.direct.as_ref())
                .is_some_and(|m| m.remote_started || m.temp_dir_prepared);
        if keep_failed_row {
            return;
        }
        self.direct_jobs.remove(&job_id);
        self.transfers.retain(|r| r.id != job_id);
        self.queue_expanded_history.remove(&job_id);
        self.sync_install_state();
    }

    /// `StatusUnknown` 行点「不再跟踪」：先弹二次确认框，写明「服务器上可能还在传」。
    pub(super) fn ask_abandon_direct_tracking(
        &mut self,
        id: TransferId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.owns_direct_job(id)
            && let Some(left) = self.left_remote_entity()
        {
            left.update(cx, |child, cx| {
                child.ask_abandon_direct_tracking(id, window, cx)
            });
            cx.notify();
            return;
        }
        let Some(row) = self.transfers.iter().find(|r| r.id == id) else {
            return;
        };
        let Some(meta) = &row.direct else {
            return;
        };
        if !meta.can_abandon_row() {
            return;
        }
        self.dialog = Some(Dialog::DirectAbandon(DirectAbandonDialog {
            job_id: id,
            name: row.name.clone(),
            source_host: row.source_host.clone().unwrap_or_default(),
            target_host: row
                .target_host
                .clone()
                .unwrap_or_else(|| self.host_label.clone()),
            unconfirmed_while_connected: meta.is_process_unconfirmed(),
        }));
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    /// 二次确认框里确认「不再跟踪」：释放本机 `TargetLocks` 并从队列移除该条记录。
    pub(super) fn confirm_abandon_direct_tracking(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::DirectAbandon(d)) = self.dialog.take() else {
            return;
        };
        if let Some(ctrl) = self.direct_jobs.remove(&d.job_id) {
            ctrl.attempt_abort.store(true, Ordering::SeqCst);
            ctrl.session_channel_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .store(true, Ordering::SeqCst);
            ctrl.cancel_notify.notify_waiters();
            if let Ok(mut guard) = ctrl.session.try_lock() {
                let _ = guard.abandon_tracking_confirmed();
            } else if let Ok(rt) = runtime() {
                let session_arc = ctrl.session;
                let _ = rt.block_on(async move {
                    let mut s = session_arc.lock().await;
                    s.abandon_tracking_confirmed()
                });
            }
        }
        self.transfers.retain(|r| r.id != d.job_id);
        self.queue_expanded_history.remove(&d.job_id);
        self.sync_install_state();
        self.warn(t(DirectUiMsg::StatusAbandonedTracking));
        self.focus_pane(Side::Remote, window, cx);
        cx.notify();
    }

    /// 移除一条已处于终态或 `NeedsAttention` 的直传记录（`StatusUnknown` 与 `process_stop_unconfirmed` 严禁直接移除！）。
    /// H6.3：对失败任务必须**先**在后台停掉进程、清理临时目录，全部确认成功后才删行、释放本机 `TargetLocks`；
    /// 若停不掉远端进程，保留该行与本机目标锁，并将标记转为 `process_stop_unconfirmed`！
    pub(super) fn remove_direct_transfer(
        &mut self,
        id: TransferId,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.owns_direct_job(id)
            && let Some(left) = self.left_remote_entity()
        {
            return left.update(cx, |child, cx| child.remove_direct_transfer(id, cx));
        }
        let Some(pos) = self.transfers.iter().position(|r| r.id == id) else {
            return false;
        };
        let Some(meta) = self.transfers[pos].direct.clone() else {
            return false;
        };
        if !meta.can_remove_row() {
            self.warn(t(DirectUiMsg::StatusBlockedWhileUnknown));
            cx.notify();
            return false;
        }

        let target_host_label = self.transfers[pos]
            .target_host
            .clone()
            .unwrap_or_else(|| self.host_label.clone());
        let source_host_label = self.transfers[pos].source_host.clone().unwrap_or_default();

        let is_clean_terminal = matches!(
            meta.state,
            DirectJobState::Done | DirectJobState::Cancelled | DirectJobState::Skipped
        ) && !meta.remote_started
            && !meta.temp_dir_prepared;

        if is_clean_terminal || !self.direct_jobs.contains_key(&id) {
            self.transfers.remove(pos);
            self.queue_expanded_history.remove(&id);
            self.direct_jobs.remove(&id);
            self.sync_install_state();
            self.say(t(SftpMsg::TransferRemoved));
            cx.notify();
            return true;
        }

        let Some(ctrl) = self.direct_jobs.get_mut(&id) else {
            return false;
        };
        let Ok(rt) = runtime() else {
            self.warn(t(SftpMsg::OpsNoRuntime));
            cx.notify();
            return false;
        };

        if let Some(meta_mut) = self.transfers[pos].direct.as_mut() {
            meta_mut.removing = true;
        }
        ctrl.attempt_abort.store(true, Ordering::SeqCst);
        ctrl.session_channel_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .store(true, Ordering::SeqCst);
        ctrl.cancel_notify.notify_waiters();
        ctrl.run_gen += 1;

        let session_arc = Arc::clone(&ctrl.session);
        let src_ep_opt = weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key);
        let src_lbl = if source_host_label.is_empty() {
            ctrl.source_host_label.clone()
        } else {
            source_host_label
        };
        let dst_ep_opt = slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key);
        let sender = self.sender.clone();

        rt.spawn(async move {
            let mut s = session_arc.lock().await;
            match s
                .cleanup_before_remove_or_relay(
                    src_ep_opt.as_ref().map(|e| e.host.as_ref()),
                    &src_lbl,
                    dst_ep_opt.as_ref().map(|e| e.host.as_ref()),
                    &target_host_label,
                )
                .await
            {
                Ok(warning) => {
                    let _ = sender.send(SftpEvent::Direct(DirectEvent::RemoveCompleted {
                        id,
                        warning,
                    }));
                }
                Err(_) => {
                    let _ = sender.send(SftpEvent::Direct(DirectEvent::RemoveBlocked {
                        id,
                        snapshot: s.snapshot(),
                    }));
                }
            }
        });
        cx.notify();
        true
    }

    // ---- 顶层同名冲突面板（文件 3 选 / 目录 4 选） ----

    /// 当前排在最前面的直传顶层同名询问：`(job_id, conflict, 剩余等待数)`。
    pub(super) fn front_direct_conflict(&self) -> Option<(TransferId, DirectTopConflict, usize)> {
        let mut total_waiting = 0usize;
        let mut first: Option<(TransferId, DirectTopConflict)> = None;
        for row in &self.transfers {
            if let Some(ctrl) = self.direct_jobs.get(&row.id)
                && !ctrl.pending_conflicts.is_empty()
            {
                total_waiting += ctrl.pending_conflicts.len();
                if first.is_none()
                    && let Some(front) = ctrl.pending_conflicts.front()
                {
                    first = Some((row.id, front.clone()));
                }
            }
        }
        first.map(|(id, c)| (id, c, total_waiting.saturating_sub(1)))
    }

    pub(super) fn direct_conflict_waiting_count(&self) -> usize {
        self.direct_jobs
            .values()
            .map(|c| c.pending_conflicts.len())
            .sum()
    }

    /// 回答当前直传顶层同名询问（覆盖文件 3 选与目录 4 选；全部答完后自动继续该直传任务）。
    pub(super) fn answer_direct_conflict(
        &mut self,
        choice: DirectUiConflictAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((job_id, front, _)) = self.front_direct_conflict() else {
            return;
        };
        let typed = self
            .direct_conflict_name_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let rename_to = if typed.is_empty() {
            front.suggested_new_name.clone()
        } else {
            typed
        };
        if front.renamed_target
            && matches!(
                choice,
                DirectUiConflictAction::FileOverwrite
                    | DirectUiConflictAction::DirMergeOverwrite
                    | DirectUiConflictAction::DirMergeSkipExisting
            )
        {
            return;
        }

        let decision = match (front.is_dir, choice) {
            (false, DirectUiConflictAction::FileOverwrite) => {
                DirectTopConflictDecision::File(DirectFileConflictChoice::Overwrite)
            }
            (false, DirectUiConflictAction::FileSkip) => {
                DirectTopConflictDecision::File(DirectFileConflictChoice::Skip)
            }
            (false, DirectUiConflictAction::Rename) => {
                if let Err(bad) =
                    zeeterm_core::sftp::direct_copy::validate_renamed_top_name(&rename_to)
                {
                    self.warn(reason_text(&bad));
                    cx.notify();
                    return;
                }
                DirectTopConflictDecision::File(DirectFileConflictChoice::Rename(rename_to))
            }
            (true, DirectUiConflictAction::DirSkipWhole) => {
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::SkipDir)
            }
            (true, DirectUiConflictAction::DirMergeSkipExisting) => {
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeSkipExisting)
            }
            (true, DirectUiConflictAction::DirMergeOverwrite) => {
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::MergeOverwrite)
            }
            (true, DirectUiConflictAction::Rename) => {
                if let Err(bad) =
                    zeeterm_core::sftp::direct_copy::validate_renamed_top_name(&rename_to)
                {
                    self.warn(reason_text(&bad));
                    cx.notify();
                    return;
                }
                DirectTopConflictDecision::Dir(DirectDirConflictChoice::Rename(rename_to))
            }
            _ => return,
        };

        // 这个回答一给就要开跑时，先确认两边还连着原来的服务器；连不上就不收，面板留着再答。
        let Some(ctrl) = self.direct_jobs.get(&job_id) else {
            return;
        };
        if ctrl.pending_conflicts.len() <= 1 {
            if slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key).is_none() {
                self.warn(t(SftpMsg::NotConnectedYet));
                cx.notify();
                return;
            }
            if weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key).is_none() {
                self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
                cx.notify();
                return;
            }
        }

        let (all_answered_for_job, session_arc, next_suggestion) = {
            let Some(ctrl) = self.direct_jobs.get_mut(&job_id) else {
                return;
            };
            ctrl.pending_conflicts.pop_front();
            let done = ctrl.pending_conflicts.is_empty();
            let session_arc = Arc::clone(&ctrl.session);
            let next_sug = ctrl
                .pending_conflicts
                .front()
                .map(|c| c.suggested_new_name.clone());
            (done, session_arc, next_sug)
        };

        let top_name = front.top_name.clone();
        if let Ok(mut guard) = session_arc.try_lock() {
            guard.set_top_decision(top_name, decision);
        } else if let Ok(rt) = runtime() {
            let s_clone = Arc::clone(&session_arc);
            rt.block_on(async move {
                s_clone.lock().await.set_top_decision(top_name, decision);
            });
        }

        if let Some(sug) = next_suggestion.or_else(|| {
            self.front_direct_conflict()
                .map(|(_, c, _)| c.suggested_new_name)
        }) {
            self.direct_conflict_name_input
                .update(cx, |input, cx| input.set_value(sug, window, cx));
        }

        if all_answered_for_job {
            let Some(ctrl) = self.direct_jobs.get_mut(&job_id) else {
                return;
            };
            let Some(target_ep) = slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key)
            else {
                self.warn(t(SftpMsg::NotConnectedYet));
                cx.notify();
                return;
            };
            let Some(source_ep) = weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key)
            else {
                self.warn(t(DirectUiMsg::MenuReasonSourceDisconnected));
                cx.notify();
                return;
            };

            ctrl.attempt_abort = Arc::new(AtomicBool::new(false));
            ctrl.cancel_notify = Arc::new(Notify::new());
            ctrl.run_gen += 1;
            let run_gen = ctrl.run_gen;

            if let Some(row) = super::transfer::find_row(&mut self.transfers, job_id)
                && let Some(meta) = row.direct.as_mut()
            {
                meta.waiting_conflict = false;
                meta.state = DirectJobState::Preparing;
                row.state = TransferState::Planning;
                row.finished = None;
            }
            self.sync_install_state();
            self.spawn_direct_worker(
                job_id,
                run_gen,
                DirectWorkerMode::ResumeAfterConflict,
                source_ep,
                target_ep,
            );
        }
        cx.notify();
    }

    // ---- 重连恢复与退出收尾 ----

    /// 两端都已重新连上时，对停在 `StatusUnknown` 的直传任务自动发起重连检查（先停旧进程；有取消标记则报已取消，否则核对后续传或停在需要处理）。
    pub(super) fn resume_unknown_direct_jobs_if_connected(&mut self, cx: &mut Context<Self>) {
        let unknown_ids: Vec<TransferId> = self
            .transfers
            .iter()
            .filter_map(|r| {
                r.direct
                    .as_ref()
                    .filter(|m| m.state == DirectJobState::StatusUnknown)
                    .map(|_| r.id)
            })
            .collect();

        let mut any_resumed = false;
        for id in unknown_ids {
            any_resumed |= self.resume_unknown_direct_job(id);
        }
        if any_resumed {
            self.sync_install_state();
            cx.notify();
        }
    }

    /// 刚跑完这一轮就停在「状态未知」：两端已经换了新连接才直接恢复；还是那一对连接时
    /// 等重连通知，否则会原地反复重试。
    fn resume_unknown_direct_job_if_reconnected(&mut self, id: TransferId, cx: &mut Context<Self>) {
        let Some(ctrl) = self.direct_jobs.get(&id) else {
            return;
        };
        let (Some(source_ep), Some(target_ep)) = (
            weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key),
            slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key),
        ) else {
            return;
        };
        let now = (
            source_ep.host.connection_epoch(),
            target_ep.host.connection_epoch(),
        );
        if *ctrl.run_epochs.lock().unwrap_or_else(|p| p.into_inner()) == Some(now) {
            return;
        }
        if self.resume_unknown_direct_job(id) {
            self.sync_install_state();
            cx.notify();
        }
    }

    fn resume_unknown_direct_job(&mut self, id: TransferId) -> bool {
        let Some(ctrl) = self.direct_jobs.get_mut(&id) else {
            return false;
        };
        let (Some(source_ep), Some(target_ep)) = (
            weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key),
            slot_endpoint(&self.direct_endpoint, &ctrl.target_server_key),
        ) else {
            return false;
        };
        ctrl.attempt_abort = Arc::new(AtomicBool::new(false));
        ctrl.cancel_notify = Arc::new(Notify::new());
        ctrl.run_gen += 1;
        let run_gen = ctrl.run_gen;

        if let Some(row) = super::transfer::find_row(&mut self.transfers, id)
            && let Some(meta) = row.direct.as_mut()
        {
            meta.state = DirectJobState::Probing;
            meta.is_resuming = true;
            row.state = TransferState::Planning;
        }
        self.spawn_direct_worker(
            id,
            run_gen,
            DirectWorkerMode::Reconnected,
            source_ep,
            target_ep,
        );
        true
    }

    /// 窗口关闭或 ZeeTerm 确认退出时，停掉所有仍在运行的远端 `ZT_TASK` 进程（有界 3 秒超时，绝不挂死退出）。
    pub(super) fn stop_all_direct_jobs_on_close(&mut self) {
        let target_ep_opt = {
            let mut guard = self
                .direct_endpoint
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.take()
        };
        let mut to_stop: Vec<(
            String,
            Option<DirectLiveEndpoint>,
            Option<DirectLiveEndpoint>,
        )> = Vec::new();

        for (id, ctrl) in self.direct_jobs.drain() {
            ctrl.attempt_abort.store(true, Ordering::SeqCst);
            ctrl.session_channel_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .store(true, Ordering::SeqCst);
            ctrl.cancel_notify.notify_waiters();
            let is_active = self
                .transfers
                .iter()
                .find(|r| r.id == id)
                .and_then(|r| r.direct.as_ref())
                .is_some_and(|m| m.state.is_unfinished());
            if is_active {
                let src_ep = weak_slot_endpoint(&ctrl.source_slot, &ctrl.source_server_key);
                let dst_ep = target_ep_opt
                    .clone()
                    .filter(|e| e.server_key == ctrl.target_server_key);
                to_stop.push((ctrl.task_tag, src_ep, dst_ep));
            }
        }

        if !to_stop.is_empty()
            && let Ok(rt) = runtime()
        {
            rt.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_secs(3), async move {
                    let mut handles = Vec::new();
                    for (tag, src_opt, dst_opt) in to_stop {
                        if let Some(src) = src_opt.filter(|e| !e.host.is_closed()) {
                            let tag_c = tag.clone();
                            handles.push(tokio::spawn(async move {
                                let _: ProcessStopStatus = stop_task_processes_on_host(
                                    src.host.as_ref(),
                                    &tag_c,
                                    None,
                                    Duration::from_millis(1200),
                                )
                                .await;
                            }));
                        }
                        if let Some(dst) = dst_opt.filter(|e| !e.host.is_closed()) {
                            handles.push(tokio::spawn(async move {
                                let _: ProcessStopStatus = stop_task_processes_on_host(
                                    dst.host.as_ref(),
                                    &tag,
                                    None,
                                    Duration::from_millis(1200),
                                )
                                .await;
                            }));
                        }
                    }
                    for h in handles {
                        let _ = h.await;
                    }
                })
                .await;
            });
        }
    }

    /// 当前是否有正在探测直传（`Probing`）的任务，供文件视图底部画「正在检测能否直传… [取消]」提示条。
    pub(super) fn active_probing_direct_row(&self) -> Option<(TransferId, String, String)> {
        self.transfers.iter().find_map(|row| {
            let meta = row.direct.as_ref()?;
            (meta.state == DirectJobState::Probing).then(|| {
                (
                    row.id,
                    row.source_host.clone().unwrap_or_default(),
                    row.target_host
                        .clone()
                        .unwrap_or_else(|| self.host_label.clone()),
                )
            })
        })
    }

    /// 判断本视图是否与左栏服务器有未结束的直传任务（切换左栏来源前拦截提示）。
    pub(super) fn count_direct_unfinished_from_peer(&self, left_view_id: u64, cx: &App) -> usize {
        let left_server_key = self
            .left_remote
            .as_ref()
            .filter(|l| l.view_id == left_view_id)
            .and_then(|l| l.view.read(cx).current_remote_server_key());
        self.transfers
            .iter()
            .filter(|row| {
                let Some(meta) = &row.direct else {
                    return false;
                };
                if !meta.state.is_unfinished() {
                    return false;
                }
                self.direct_jobs.get(&row.id).is_some_and(|ctrl| {
                    ctrl.source_clip.view == left_view_id
                        || left_server_key
                            .as_deref()
                            .is_some_and(|k| ctrl.source_server_key == k)
                })
            })
            .count()
    }
}

enum DirectWorkerMode {
    InitialRun {
        preacquired: Option<tokio::sync::OwnedSemaphorePermit>,
    },
    ResumeAfterConflict,
    Retry,
    Reconnected,
}

/// 顶层同名冲突面板上的 7 种按钮动作（文件 3 种 / 目录 4 种，共用 `Rename`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectUiConflictAction {
    FileOverwrite,
    FileSkip,
    DirSkipWhole,
    DirMergeSkipExisting,
    DirMergeOverwrite,
    Rename,
}
