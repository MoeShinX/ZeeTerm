//! 远端文本编辑：主窗口里的编辑器标签（SFTP 菜单 / 双击打开），独立窗口只剩 debug 入口。
//!
//! 一个标签就是一个 [`RemoteEditor`] 实体，标签条、关闭确认、同一个文件不重复开，都在主窗口那边
//! （`main_window/editor_tabs.rs`）；这里管编辑器本身：
//!
//! - **打开**：读远端文件（上限 5 MiB），按 [`contract`] 的契约检查——UTF-8 / BOM / LF / CRLF 原样记下，
//!   二进制、非 UTF-8、换行混用的不打开；语言按 [`language`] 的 0.2.14 映射表认，文件名认不出再看 shebang。
//! - **保存**：保存前重读一遍当前内容比版本，远端被改过（或删了）一次都不写；一致才交给核心的
//!   `EditBackend::overwrite`（同目录临时文件 + 核对大小 + 改名，保留权限 / 属主，符号链接写真实文件）。
//!   同一服务器同一文件的保存在进程内串行（[`remote`] 的 `write_gate`），两个编辑器拿着同一个旧版本
//!   同时保存，只有一个写成，另一个报冲突。
//! - **冲突**：覆盖远端 / 放弃我的修改（换成远端现在的内容）/ 另存为（同目录新名字，之后编辑器改跟踪
//!   新文件）/ 稍后处理（收起，编辑内容留着，再保存会再比一次）。
//! - **属主**：保不住时什么都不替换，问 仍然保存（属主改变）/ 直接写入原文件 / 取消。
//! - **保存期间继续输入**：保存拿到的是点保存那一刻的文本；成功后基线只挪到那份文本，之后打的字仍然
//!   算未保存，草稿也只删「修订号不晚于那次保存」的（见 [`drafts`]）。每次保存带一个编号，过期的
//!   回调（已经被别的操作取代）一律忽略。
//! - **草稿**：编辑过程中每 2 秒把未保存的文本交给草稿写线程（`<数据目录>/edit-drafts/`），崩溃后
//!   启动时由主窗口的恢复提示列出来。
//! - **断线**：保存时发现连接没了，内容留在编辑器里，出现「重新连接」，连上后重试保存。
//!
//! 编辑器组件是 gpui-kit 0.8.1 的 Editor；它没有的几个命令（跳行、注释、行操作、括号配对高亮……）
//! 在 [`commands`] / [`lines`] / [`brackets`] 里补，能力对照见 `docs/reports/V2-G09.md`。

mod brackets;
mod commands;
mod contract;
mod drafts;
mod identity;
mod language;
mod lines;
#[cfg(test)]
mod live_tests;
pub(crate) mod open_files;
pub(crate) mod recovery;
mod remote;
mod view;

pub use commands::init as init_commands;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use ::gpui::{
    App, ClipboardItem, EventEmitter, FocusHandle, Subscription, Task, Window, WindowBounds,
    WindowOptions,
};
use gpui_kit::component::input::{
    EditorState, InputEvent, InputState, Position, RangeDecoration, RangeDecorationCollection,
    RangeDecorationStyle, RopeExt as _,
};
use gpui_kit::*;
use zeeterm_core::sftp::SftpChannel;
use zeeterm_core::sftp::edit::OwnerMode;
use zeeterm_core::sftp::edit::text::TextFormat;
use zeeterm_core::sftp::path::{file_name, normalize};

use crate::install_state::{Registration, WorkKind};
use crate::ssh_backend::runtime;
use contract::{MAX_BYTES, Opened, RemoteVersion};
use drafts::{
    DraftJob, DraftNotice, DraftOutcome, DraftStamp, DraftWriter, EditDraft, draft_age_label,
    draft_file_in, draft_notice, export_recovered, legacy_draft_file_in, list_kept, now_unix,
    read_draft, read_kept, read_legacy_draft, set_aside_locked,
};
pub(crate) use drafts::{FlushReport, FlushResult, wait_flush};
use identity::{IdentityCheck, ServerIdentity};
// 恢复列表的「另存到本地」也要在界面上说明导出的是明文。
pub(crate) use drafts::export_plaintext_note;
use language::Lang;
use remote::{RemoteGlimpse, RemoteStamp, RemoteWatch};

/// 编辑器状态栏 / 关闭确认的文案。
#[derive(Clone, Copy, Debug)]
enum StatusMsg {
    ReadingInitial,
    Reconnecting,
    DisconnectedRead,
    Reconnected,
    ServerChanged,
    ServerChangeCancelled,
    RemoteDeletedRefused,
    RemoteChangedRefused,
    ConflictCloseSave,
    OwnerChangeCloseSave,
    DisconnectedKeepEditing,
    RemoteChangedConflict,
    ReloadConflictNote,
    ReadingWaitSave,
    ReadFailedNoSave,
    NoRemoteVersion,
    Saving,
    SaveWaitingPrefix,
    SaveWaitingSuffix,
    ConflictParked,
    DisconnectedCannotReadRemote,
    ReadingRemoteNow,
    DisconnectedNoSaveAs,
    SavingAs,
    ReadingWaitSaveAs,
    ReadFailedNoSaveAs,
    DraftSavingLocal,
    DraftCopied,
    OldDraftKept,
    DraftDiscarded,
    UnsavedKeptAsDraft,
    GotoInvalid,
    ConnectFailedPrefix,
    ReadFailedPrefix,
    SavedPrefix,
    /// `count()` 的中文量词后缀；英文界面下 `count()` 用 byte / bytes，这里只是占位。
    ByteSuffix,
    SavedClose,
    SavedOwnerMid,
    SavedOwnerTo,
    OwnerChangePrefix,
    OwnerChangeMid,
    OwnerChangeSuffix,
    DraftExportPrefix,
    DraftExportMid,
    DraftExportFailedPrefix,
    SavedAsPrefix,
    SavedAsEditingMid,
    LoadedPrefix,
    LoadedClose,
    DiscardReloadPrefix,
    DiscardReloadClose,
    ReloadFailedPrefix,
    KeptAsPrefix,
    DraftKeptEncrypted,
    DraftKeepFailedPrefix,
    DraftWriteFailedPrefix,
    MoveAsideFailedPrefix,
    MoveAsideFailedSuffix,
    TooLargePrefix,
    TooLargeMid,
    TooLargeSaveSuffix,
    TooLargeSaveAsSuffix,
    SavingAsTargetPrefix,
    DraftRestoredPrefix,
    DraftRestoredSuffix,
    GotoLinePrefix,
    GotoLineSuffix,
    SaveFailedPrefix,
    SaveAsFailedPrefix,
}

impl crate::i18n::Msg for StatusMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::ReadingInitial => "正在读取…",
            Self::Reconnecting => "正在重新连接…",
            Self::DisconnectedRead => "连接已经断开，读不了文件",
            Self::Reconnected => "已重新连接",
            Self::ServerChanged => "重新连上的不是原来的服务器，没有保存（内容和草稿都还在）",
            Self::ServerChangeCancelled => "已取消，没有写入（内容和草稿都还在）",
            Self::RemoteDeletedRefused => "远端文件已经被删掉了，保存被拒绝",
            Self::RemoteChangedRefused => "远端文件已被外部修改，保存被拒绝",
            Self::ConflictCloseSave => "远端文件已被改过，有冲突要处理",
            Self::OwnerChangeCloseSave => "保存会改变文件属主，要先决定",
            Self::DisconnectedKeepEditing => "连接已经断开，内容还留在编辑器里；重新连接后再保存",
            Self::RemoteChangedConflict => "远端文件已被外部修改；保存会冲突（内容不会被覆盖）",
            Self::ReloadConflictNote => {
                "重新载入期间内容有改动，没有覆盖；你输入的内容还在，冲突仍待处理"
            }
            Self::ReadingWaitSave => "文件还在读取，稍后再保存",
            Self::ReadFailedNoSave => "文件没有读取成功，不能保存",
            Self::NoRemoteVersion => "还没有读到远端版本，不能保存",
            Self::Saving => "正在保存…",
            Self::SaveWaitingPrefix => "服务器还没响应，已等 ",
            Self::SaveWaitingSuffix => " 秒…",
            Self::ConflictParked => "冲突先放着：编辑内容还在，再保存会重新核对远端",
            Self::DisconnectedCannotReadRemote => "连接已经断开，读不了远端内容",
            Self::ReadingRemoteNow => "正在读取远端现在的内容…",
            Self::DisconnectedNoSaveAs => "连接已经断开，不能另存为",
            Self::SavingAs => "正在另存为…",
            Self::ReadingWaitSaveAs => "文件还在读取，稍后再另存为",
            Self::ReadFailedNoSaveAs => "文件没有读取成功，不能另存为",
            Self::DraftSavingLocal => "正在把草稿另存为本地文件…",
            Self::DraftCopied => "草稿内容已复制到剪贴板",
            Self::OldDraftKept => "旧格式草稿已保留在草稿目录里，没有删除",
            Self::DraftDiscarded => "草稿已丢弃",
            Self::UnsavedKeptAsDraft => "有未保存的修改：已存为草稿，下次启动可以恢复",
            Self::GotoInvalid => "请输入行号（或 行:列）",
            Self::ConnectFailedPrefix => "连接失败：",
            Self::ReadFailedPrefix => "读取失败：",
            Self::SavedPrefix => "已保存（",
            Self::ByteSuffix => " 字节",
            Self::SavedClose => "）",
            Self::SavedOwnerMid => "），属主从 ",
            Self::SavedOwnerTo => " 变成了 ",
            Self::OwnerChangePrefix => "保存会让属主从 ",
            Self::OwnerChangeMid => " 变成 ",
            Self::OwnerChangeSuffix => "，没有替换远端文件",
            Self::DraftExportPrefix => "草稿已另存为本地文件（",
            Self::DraftExportMid => "）：",
            Self::DraftExportFailedPrefix => "草稿导出失败：",
            Self::SavedAsPrefix => "已另存为 ",
            Self::SavedAsEditingMid => "，现在编辑的是这个新文件",
            Self::LoadedPrefix => "已加载（",
            Self::LoadedClose => "）",
            Self::DiscardReloadPrefix => "已放弃本地修改，换成了远端现在的内容（",
            Self::DiscardReloadClose => "）",
            Self::ReloadFailedPrefix => "没能重新载入远端内容：",
            Self::KeptAsPrefix => "，已原样保留为 ",
            Self::DraftKeptEncrypted => "提示条里的旧草稿已加密另存，下次打开这个文件仍可恢复",
            Self::DraftKeepFailedPrefix => "旧草稿没能另存，暂不覆盖它，稍后再试：",
            Self::DraftWriteFailedPrefix => "草稿没能写入，稍后再试：",
            Self::MoveAsideFailedPrefix => "（挪到一边失败：",
            Self::MoveAsideFailedSuffix => "；继续编辑会覆盖它）",
            Self::TooLargePrefix => "内容太大（",
            Self::TooLargeMid => "，上限 ",
            Self::TooLargeSaveSuffix => "），拒绝保存",
            Self::TooLargeSaveAsSuffix => "），拒绝另存为",
            Self::SavingAsTargetPrefix => "正在另存为 ",
            Self::DraftRestoredPrefix => "已恢复草稿（",
            Self::DraftRestoredSuffix => "），尚未保存",
            Self::GotoLinePrefix => "已跳到第 ",
            Self::GotoLineSuffix => " 行",
            Self::SaveFailedPrefix => "保存失败：",
            Self::SaveAsFailedPrefix => "另存为失败：",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::ReadingInitial => "Reading…",
            Self::Reconnecting => "Reconnecting…",
            Self::DisconnectedRead => "Connection lost — cannot read the file",
            Self::Reconnected => "Reconnected",
            Self::ServerChanged => {
                "The reconnected server is not the original one; nothing was saved (your content and draft are kept)"
            }
            Self::ServerChangeCancelled => {
                "Cancelled; nothing was written (your content and draft are kept)"
            }
            Self::RemoteDeletedRefused => "The remote file was deleted; the save was refused",
            Self::RemoteChangedRefused => {
                "The remote file changed externally; the save was refused"
            }
            Self::ConflictCloseSave => "The remote file changed; resolve the conflict first",
            Self::OwnerChangeCloseSave => "Saving would change the file owner; decide first",
            Self::DisconnectedKeepEditing => {
                "Connection lost; your content is still here — reconnect before saving"
            }
            Self::RemoteChangedConflict => {
                "The remote file changed externally; saving would conflict (nothing was overwritten)"
            }
            Self::ReloadConflictNote => {
                "Content changed during the reload; nothing was overwritten — your input is kept and the conflict remains"
            }
            Self::ReadingWaitSave => "The file is still loading — save later",
            Self::ReadFailedNoSave => "The file could not be read; saving is not possible",
            Self::NoRemoteVersion => "No remote version has been read yet; saving is not possible",
            Self::Saving => "Saving…",
            Self::SaveWaitingPrefix => "Server has not responded yet (",
            Self::SaveWaitingSuffix => "s)…",
            Self::ConflictParked => {
                "The conflict is left open: your edits are kept and saving again re-checks the remote file"
            }
            Self::DisconnectedCannotReadRemote => {
                "Connection lost — cannot read the remote content"
            }
            Self::ReadingRemoteNow => "Reading the current remote content…",
            Self::DisconnectedNoSaveAs => "Connection lost — cannot save as",
            Self::SavingAs => "Saving as…",
            Self::ReadingWaitSaveAs => "The file is still loading — save as later",
            Self::ReadFailedNoSaveAs => "The file could not be read; save as is not possible",
            Self::DraftSavingLocal => "Saving the draft to a local file…",
            Self::DraftCopied => "Draft content copied to the clipboard",
            Self::OldDraftKept => {
                "The old-format draft was kept in the drafts folder and not deleted"
            }
            Self::DraftDiscarded => "Draft discarded",
            Self::UnsavedKeptAsDraft => {
                "Unsaved changes were kept as a draft and can be recovered on the next launch"
            }
            Self::GotoInvalid => "Enter a line number (or line:column)",
            Self::ConnectFailedPrefix => "Connection failed: ",
            Self::ReadFailedPrefix => "Read failed: ",
            Self::SavedPrefix => "Saved (",
            Self::ByteSuffix => " bytes",
            Self::SavedClose => ")",
            Self::SavedOwnerMid => "); owner changed from ",
            Self::SavedOwnerTo => " to ",
            Self::OwnerChangePrefix => "Saving would change the owner from ",
            Self::OwnerChangeMid => " to ",
            Self::OwnerChangeSuffix => "; the remote file was not replaced",
            Self::DraftExportPrefix => "Draft saved to a local file (",
            Self::DraftExportMid => "): ",
            Self::DraftExportFailedPrefix => "Could not export the draft: ",
            Self::SavedAsPrefix => "Saved as ",
            Self::SavedAsEditingMid => " — you are now editing this new file",
            Self::LoadedPrefix => "Loaded (",
            Self::LoadedClose => ")",
            Self::DiscardReloadPrefix => {
                "Local changes discarded; the editor now shows the current remote content ("
            }
            Self::DiscardReloadClose => ")",
            Self::ReloadFailedPrefix => "Could not reload the remote content: ",
            Self::KeptAsPrefix => ", kept as ",
            Self::DraftKeptEncrypted => {
                "The earlier draft was kept encrypted; you can still restore it the next time you open this file"
            }
            Self::DraftKeepFailedPrefix => {
                "Could not keep the earlier draft, so it was not overwritten; will retry: "
            }
            Self::DraftWriteFailedPrefix => "Could not write the draft; will retry: ",
            Self::MoveAsideFailedPrefix => " (could not move it aside: ",
            Self::MoveAsideFailedSuffix => "; continuing to edit will overwrite it)",
            Self::TooLargePrefix => "The content is too large (",
            Self::TooLargeMid => ", limit ",
            Self::TooLargeSaveSuffix => "); saving refused",
            Self::TooLargeSaveAsSuffix => "); save as refused",
            Self::SavingAsTargetPrefix => "Saving as ",
            Self::DraftRestoredPrefix => "Restored draft (",
            Self::DraftRestoredSuffix => "), not saved yet",
            Self::GotoLinePrefix => "Jumped to line ",
            Self::GotoLineSuffix => "",
            Self::SaveFailedPrefix => "Save failed: ",
            Self::SaveAsFailedPrefix => "Save as failed: ",
        }
    }
}

/// 字节数的说法：中文「数字 + 字节」，英文 `1 byte` / `2 bytes`。
fn byte_count(n: u64) -> String {
    crate::i18n::count(n, crate::i18n::t(StatusMsg::ByteSuffix), "byte", "bytes")
}

/// 界面事件轮询间隔；草稿自动保存也挂在这个节拍上。
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// 草稿自动保存间隔，按 100ms 节拍折算成 20 次。
const DRAFT_TICKS: u32 = 20;
/// 退出前等草稿写线程落盘的最长时间（所有未保存标签共用同一个截止时间）。
pub(crate) const QUIT_FLUSH_WAIT: Duration = Duration::from_secs(3);

/// 标签生命周期：读回来之前不能编辑、不能保存。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    /// 正在拨号 / 开 SFTP 通道（从恢复提示打开时没有现成的通道）。
    Connecting,
    Loading,
    Ready,
    Failed,
}

/// 通道从哪来：SFTP 视图已经连好的，或者编辑器自己连（连接池里有同配置的活连接就复用）。
pub(crate) enum ChannelSource {
    Ready(Arc<SftpChannel>),
    Dial,
}

/// 打开一个编辑器标签要的全部信息。
pub(crate) struct OpenSpec {
    pub host_id: i64,
    pub host_label: String,
    pub path: String,
    pub source: ChannelSource,
}

/// 编辑器告诉宿主（主窗口 / 独立窗口）的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditorEvent {
    /// 保存状态、未保存标记、路径之类变了（标签标题、关闭确认要跟着变）。
    Changed,
    /// 编辑器自己决定关掉（独立窗口的「保存并关闭」「不保存」）。
    CloseNow,
}

impl EventEmitter<EditorEvent> for RemoteEditor {}

/// 后台任务 → 界面的单向事件（`std::sync::mpsc`，由 100ms tick 取走）。
///
/// 带 `save_id` 的是保存相关：过期的（已经被新的保存取代的）一律忽略。
enum RemoteEditEvent {
    Connected(Arc<SftpChannel>, ServerIdentity),
    ConnectFailed(String),
    Loaded {
        opened: Opened,
        stamp: Option<RemoteStamp>,
    },
    LoadFailed(remote::LoadFailure),
    Saved {
        save_id: u64,
        version: RemoteVersion,
        size: usize,
        /// 写完之后重新 `stat` 一次得到的标记，避免监视器把这次写入当成外部修改。
        stamp: Option<RemoteStamp>,
        /// 用户同意改属主、而服务器又不让设回去：保存成功了，但要如实说。
        owner_changed: Option<(String, String)>,
    },
    /// 保存前重读的版本和打开时不一致：不写。
    Conflict {
        save_id: u64,
        remote: RemoteGlimpse,
    },
    /// 属主保持不了，**什么都没替换**：等用户决定要不要仍然保存。
    OwnerWouldChange {
        save_id: u64,
        from: String,
        to: String,
    },
    SaveFailed {
        save_id: u64,
        message: String,
        /// 是连接断了：给「重新连接」。
        disconnected: bool,
    },
    /// 草稿导出成本地文件的结果（成功是文件路径）。
    Exported(Result<PathBuf, String>),
    /// 只提醒，不改编辑器里的文字和版本；真正是否冲突仍由保存时的哈希比较决定。
    ExternalChange,
    /// 另存为（副本）成功：只报告副本路径，当前文件和版本都不变。
    SavedAs {
        path: String,
    },
    SaveAsFailed(String),
    /// 冲突里「放弃我的修改」读回来的远端内容；`revision` 是发起时的修订号。
    Reloaded {
        revision: u64,
        loaded: Box<remote::Loaded>,
    },
    ReloadFailed(String),
    /// 冲突里「另存为」成功：编辑器改跟踪新文件，`text` 是写进去的那份。
    Relocated {
        path: String,
        version: RemoteVersion,
        stamp: Option<RemoteStamp>,
        text: String,
    },
    RelocateFailed(String),
}

/// 一次正在进行的保存：只认这个编号的回调。
struct ActiveSave {
    id: u64,
    /// 点保存那一刻编辑器内容的修订号；成功后草稿只删到这个修订号。
    revision: u64,
    /// 点保存那一刻的文本；成功后它成为新基线。
    text: String,
    /// 本次保存发出的时刻：超过 10 秒还没回来时用于每秒刷新状态栏等待提示。
    started_at: std::time::Instant,
    /// 状态栏最近一次展示的等待秒数（未到 10 秒时为 `None`），避免每 100ms 重复重绘。
    shown_wait_secs: Option<u64>,
}

/// 保存超过这个时长还没回来时，状态栏切换为「已等 N 秒」提示。
const SAVE_WAIT_NOTICE_SECS: u64 = 10;

/// 按保存已等待的秒数算出状态栏提示：不足 10 秒保持「正在保存…」，
/// 满 10 秒起显示「服务器还没响应，已等 N 秒…」。
fn saving_status_text(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < SAVE_WAIT_NOTICE_SECS {
        crate::i18n::t(StatusMsg::Saving).to_owned()
    } else {
        format!(
            "{}{secs}{}",
            crate::i18n::t(StatusMsg::SaveWaitingPrefix),
            crate::i18n::t(StatusMsg::SaveWaitingSuffix),
        )
    }
}

/// 只接受当前保存的回调；先换基线再判断剩余修改，撤销回旧基线也不能漏掉。
fn apply_saved_snapshot(
    active_save: &mut Option<ActiveSave>,
    save_id: u64,
    baseline: &mut String,
    dirty_cache: &mut Option<(u64, bool)>,
) -> Option<u64> {
    let active = active_save.take_if(|active| active.id == save_id)?;
    *baseline = active.text;
    *dirty_cache = None;
    Some(active.revision)
}

/// 保存怎么写。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveKind {
    /// 先比版本，一致才写。
    Checked(OwnerMode),
    /// 用户在冲突提示里选了「覆盖远端」：不比版本。
    Overwrite(OwnerMode),
}

impl SaveKind {
    fn owner(self) -> OwnerMode {
        match self {
            Self::Checked(owner) | Self::Overwrite(owner) => owner,
        }
    }
}

/// 重连连上的服务器和打开文件时的不一致：新通道先放在这里，用户确认才用。
struct ServerPrompt {
    channel: Arc<SftpChannel>,
    current: ServerIdentity,
}

/// 冲突提示。
struct ConflictState {
    remote: RemoteGlimpse,
    /// 点了「稍后处理」：收成一行，编辑内容留着。
    later: bool,
}

/// 「保存并关闭」这件事现在到哪一步（宿主的关闭确认框据此继续或报错）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloseSave {
    Saving,
    Done,
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
enum CloseSaveStep {
    Idle,
    Wait,
    Save,
    Done,
}

impl CloseSave {
    /// 失败或取消后不能被迟到的成功回调重新变成自动关闭。
    fn advance(state: &mut Option<Self>, active: bool, unsaved: bool) -> CloseSaveStep {
        if *state != Some(Self::Saving) {
            return CloseSaveStep::Idle;
        }
        if active {
            CloseSaveStep::Wait
        } else if unsaved {
            CloseSaveStep::Save
        } else {
            *state = Some(Self::Done);
            CloseSaveStep::Done
        }
    }

    fn fail(state: &mut Option<Self>, reason: &str) {
        if *state == Some(Self::Saving) {
            *state = Some(Self::Failed(reason.to_owned()));
        }
    }
}

/// 在途快照可能马上改变远端；即使当前文本退回旧基线，也需要草稿兜底。
fn needs_draft(text: &str, baseline: &str, active: Option<&ActiveSave>) -> bool {
    text != baseline || active.is_some_and(|save| save.text != text)
}

/// 状态栏用的光标信息（节拍里算好缓存，渲染时不再扫文本）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CursorInfo {
    pub line: usize,
    pub column: usize,
    /// 选中了多少个字符（没选 = 0）。
    pub selected: usize,
}

/// 编辑器自己的文案（输入框占位、窗口标题）。
#[derive(Clone, Copy, Debug)]
enum EditorMsg {
    PathPlaceholder,
    GotoPlaceholder,
    ConflictNamePlaceholder,
    TitlePrefix,
}

impl crate::i18n::Msg for EditorMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::PathPlaceholder => "远端路径（可相对当前目录）",
            Self::GotoPlaceholder => "行号，或 行:列",
            Self::ConflictNamePlaceholder => "新文件名",
            Self::TitlePrefix => "编辑 ",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::PathPlaceholder => "Remote path (relative to the current directory)",
            Self::GotoPlaceholder => "Line, or line:column",
            Self::ConflictNamePlaceholder => "New file name",
            Self::TitlePrefix => "Editing ",
        }
    }
}

pub struct RemoteEditor {
    editor: Entity<EditorState>,
    path: String,
    /// 主机库 id：草稿按它分开，恢复时也要对上。
    host_id: i64,
    host_label: String,
    phase: Phase,
    lang: Lang,
    /// 打开时文件的样子（BOM、换行）；保存时原样还原。
    format: TextFormat,
    version: Option<RemoteVersion>,
    status: String,
    /// 编辑器内容的修订号：每次用户改动 +1，只增不减。
    revision: u64,
    /// （算「是否有未保存修改」时的修订号，结果）：同一个修订号不重复扫文本。
    dirty_cache: Option<(u64, bool)>,
    /// 最近一次加载或保存成功时的文本：和编辑器内容不同才需要草稿。
    baseline: String,
    next_save_id: u64,
    active_save: Option<ActiveSave>,
    /// 保存失败 / 断线之后「重新连接」成功要不要自动再保存一次。
    retry_save: Option<SaveKind>,
    /// 本次用户主动保存已经自动重连过一次：若补存再遇断线，不再自动重连，交给用户手动点按钮。
    auto_reconnect_used: bool,
    /// 测试用：拦截真实拨号，由用例直接喂入 `Connected` / `ConnectFailed`。
    #[cfg(test)]
    suppress_dial: bool,
    /// 另存为（副本）输入框：相对路径按当前文件的父目录解析。
    save_as_input: Entity<InputState>,
    save_as_open: bool,
    /// 另存为任务在跑：和保存分开计数，两个按钮互不影响。
    saving_as: bool,
    /// 跳行条的输入框。
    goto_input: Entity<InputState>,
    goto_open: bool,
    /// 窗口关掉时清空；后台任务手里的是另一份 `Arc`。
    channel: Option<Arc<SftpChannel>>,
    /// 连接没了（保存 / 读取时发现）：显示「重新连接」。
    disconnected: bool,
    reconnecting: bool,
    /// 这个编辑会话连着的服务器（打开文件时记下的）：重连后换到别的机器上保存、草稿恢复上传之前
    /// 都拿它比对。`None` = 还没连上过。
    server: Option<ServerIdentity>,
    /// 重连连上的不是 [`Self::server`]（或身份无法确认）：新通道先扣着不用，等用户决定。
    server_prompt: Option<ServerPrompt>,
    /// 外部修改监视：加载/保存成功时更新标记，关闭时置停。
    watch: Arc<RemoteWatch>,
    /// 数据目录：打开时取一次，草稿、旧草稿导出都用它，中途不跟着环境变量变。
    data_dir: PathBuf,
    /// 这台主机上这个远端路径对应的草稿文件。
    draft_path: PathBuf,
    /// 草稿写线程：自动保存、保存成功和丢弃都只往这里丢任务。
    drafts: DraftWriter,
    /// 加载完成时发现的草稿；用户没有动作之前一直显示提示条。
    draft: Option<DraftNotice>,
    /// 提示条里那份旧草稿已经加密另存了：之后自动保存覆盖草稿文件也不会丢它。
    draft_preserved: bool,
    /// 提示条里这份草稿来自哪里：`None` = 主草稿文件（或旧格式），`Some` = 加密保留的旧草稿。
    draft_source: Option<PathBuf>,
    /// 还没显示的加密保留的旧草稿（最近的在前）：当前提示条处理掉之后依次显示。
    kept_queue: Vec<PathBuf>,
    /// 发出过的旧草稿另存请求编号：递增，用于区分迟到的 `Preserved` 回报（U79 F2）。
    preserve_seq: u64,
    /// 当前正在等待的旧草稿另存编号；用户已丢弃 / 恢复 / 保存后会清空，迟到回报不再改界面。
    preserve_waiting: Option<u64>,
    /// 用户点过「丢弃 / 恢复」后被取消等待的另存编号：如果写线程仍写出了文件，收到成功回报后顺手删掉。
    delete_on_preserve: HashSet<u64>,
    /// 从加密保留文件恢复出来的草稿：要等主草稿（或远端保存）确认落盘后才删这些保留文件（U79 F2）。
    pending_delete_kept: Vec<(u64, PathBuf)>,
    /// 写线程确认写成的最新草稿标识（修订号 + 远端版本 + 服务器身份）：全一致才跳过重盘（U79 F1）。
    last_saved_draft: Option<DraftStamp>,
    /// 已经交给写线程、还没回报的草稿标识。
    inflight_draft: Option<DraftStamp>,
    /// 主草稿文件已经删过（没改动的文件只发一次删除）。
    draft_absent: bool,
    /// 用户刚丢弃的文本：内容没再变之前不再自动写回同一份草稿。
    discarded_text: Option<String>,
    /// 用户已经选了「不保存」时的修订号：内容没再变之前不算未保存，退出时不再提示（U79 D3）。
    discarded_revision: Option<u64>,
    /// 属主保不住、等用户决定要不要仍然保存：`(原属主, 新属主)`。
    owner_prompt: Option<(String, String)>,
    conflict: Option<ConflictState>,
    /// 冲突里「另存为」的新名字输入框。
    conflict_name: Entity<InputState>,
    /// 远端在我们不知道的时候变了（2 秒一次的 `stat` 发现的），只提醒。
    external_changed: bool,
    /// 读完文件后第一次画出来时把键盘焦点交给编辑器（标签先切过来、后读完，那时编辑区还没有）。
    want_focus: bool,
    wrap: bool,
    cursor: CursorInfo,
    /// 括号配对 / 选中内容其他出现处的高亮：上次算的时候的 (光标, 选区, 修订号)。
    marks_key: Option<(usize, std::ops::Range<usize>, u64)>,
    bracket_marks: Option<RangeDecorationCollection>,
    match_marks: Option<RangeDecorationCollection>,
    /// 「保存并关闭」的进度；`None` = 没在做。
    close_save: Option<CloseSave>,
    /// 独立窗口（debug 入口）：关窗口的确认条画在编辑器自己里面。
    standalone: bool,
    close_prompt: bool,
    close_confirmed: bool,
    /// 编辑器字号（打开时读的界面设置）。
    font_size: f32,
    /// 登记到进程级的「未保存修改」计数：退出 / 安装前检查用。
    unsaved_registration: Registration,
    /// 登记「这个远端文件正开在编辑器里」：文件视图的「移动到…」据此跳过它（V2-U23）。
    open_file: open_files::OpenFile,
    /// `ZEETERM_EDIT_SAVE=<text>`：文件读完后替换成这段文本并保存一次（自动化测试用）。
    automation_save: Option<String>,
    /// `ZEETERM_EDIT_SAVE_AS=<path>`：保存之后再另存一份（自动化测试用）。
    automation_save_as: Option<String>,
    /// `ZEETERM_EDIT_DRAFT=<text>`：读完后换成这段文本但不保存，等自动保存写出草稿。
    automation_draft: Option<String>,
    /// `ZEETERM_EDIT_DRAFT_ACTION=restore|discard`：草稿条出现后自动点一次（自动化测试用）。
    automation_draft_action: Option<String>,
    events: Receiver<RemoteEditEvent>,
    sender: Sender<RemoteEditEvent>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
    _tick: Task<()>,
}

impl RemoteEditor {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        spec: OpenSpec,
        standalone: bool,
    ) -> Self {
        let OpenSpec {
            host_id,
            host_label,
            path,
            source,
        } = spec;
        let (sender, events) = std::sync::mpsc::channel();
        let lang = language::language_for(&path);
        let ui = crate::settings_store::snapshot(cx);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .language(lang.syntax_token())
                // 0.2.14 默认不换行（有「自动换行」开关），组件默认是换行。
                .soft_wrap(false)
                // 0.2.14 的 CodeMirror 没开 closeBrackets：打 `(` 只出一个括号。
                .auto_close(false)
        });
        let save_as_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::i18n::t(EditorMsg::PathPlaceholder))
        });
        let goto_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::i18n::t(EditorMsg::GotoPlaceholder))
        });
        let conflict_name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::i18n::t(EditorMsg::ConflictNamePlaceholder))
        });
        let var = |name: &str| {
            crate::dev_hooks::var_os(name).map(|value| value.to_string_lossy().into_owned())
        };
        let focus = cx.focus_handle();
        let watch = Arc::new(RemoteWatch::default());
        // 数据目录只取一次：草稿路径和写线程用的是同一份，运行中改环境变量不会拆开它们。
        let data_dir = crate::settings::data_dir();
        let draft_path = draft_file_in(&data_dir, host_id, &path);
        let open_file = open_files::OpenFile::register(host_id, &path);

        let mut subs = Vec::new();
        // 用户改了文字：修订号 +1。程序化替换（加载、放弃修改、恢复草稿）不发这个事件，那几处自己加。
        subs.push(cx.subscribe_in(
            &editor,
            window,
            |this, _editor, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.touch(cx);
                }
            },
        ));
        // 跳行条里按回车。
        subs.push(cx.subscribe_in(
            &goto_input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_goto(window, cx);
                }
            },
        ));
        // 查找面板在编辑器里开关（Esc、面板上的 ×、快捷键）：工具栏「查找」「替换」的按下态跟着变。
        // 编辑器每次光标闪烁都会通知，只在面板状态真变了时才重画工具栏。
        let mut search_shown = (false, false);
        subs.push(cx.observe(&editor, move |_this, editor, cx| {
            let session = editor.read(cx).search_session();
            let now = (session.open, session.replace_mode);
            if now != search_shown {
                search_shown = now;
                cx.notify();
            }
        }));
        // 输入框自己的状态变了（文字、光标）：本视图跟着重画。
        for input in [&save_as_input, &goto_input, &conflict_name] {
            subs.push(cx.observe(input, |_this, _input, cx| cx.notify()));
        }

        let mut this = Self {
            editor,
            path,
            host_id,
            host_label,
            phase: Phase::Connecting,
            lang,
            format: TextFormat::default(),
            version: None,
            status: crate::i18n::t(StatusMsg::ReadingInitial).to_owned(),
            revision: 0,
            dirty_cache: None,
            baseline: String::new(),
            next_save_id: 1,
            active_save: None,
            retry_save: None,
            auto_reconnect_used: false,
            #[cfg(test)]
            suppress_dial: false,
            save_as_input,
            save_as_open: false,
            saving_as: false,
            goto_input,
            goto_open: false,
            channel: None,
            disconnected: false,
            reconnecting: false,
            server: None,
            server_prompt: None,
            watch,
            data_dir,
            draft_path,
            drafts: DraftWriter::spawn(),
            draft: None,
            draft_preserved: false,
            draft_source: None,
            kept_queue: Vec::new(),
            preserve_seq: 0,
            preserve_waiting: None,
            delete_on_preserve: HashSet::new(),
            pending_delete_kept: Vec::new(),
            last_saved_draft: None,
            inflight_draft: None,
            draft_absent: false,
            discarded_text: None,
            discarded_revision: None,
            owner_prompt: None,
            conflict: None,
            conflict_name,
            external_changed: false,
            want_focus: false,
            wrap: false,
            cursor: CursorInfo {
                line: 1,
                column: 1,
                selected: 0,
            },
            marks_key: None,
            bracket_marks: None,
            match_marks: None,
            close_save: None,
            standalone,
            close_prompt: false,
            close_confirmed: false,
            font_size: ui.font_size,
            unsaved_registration: Registration::new(WorkKind::UnsavedEdits),
            open_file,
            automation_save: var("ZEETERM_EDIT_SAVE"),
            automation_save_as: var("ZEETERM_EDIT_SAVE_AS"),
            automation_draft: var("ZEETERM_EDIT_DRAFT"),
            automation_draft_action: var("ZEETERM_EDIT_DRAFT_ACTION"),
            events,
            sender,
            focus,
            _subs: subs,
            _tick: Task::ready(()),
        };
        match source {
            ChannelSource::Ready(channel) => {
                this.server = Some(ServerIdentity::from_channel(&channel));
                this.attach_channel(channel, cx)
            }
            ChannelSource::Dial => this.dial(cx),
        }
        // 100ms 轮询一次后台事件；每 20 次（约 2 秒）顺手写一次草稿。窗口没了
        // `update_in` 会报错，任务自己退出。
        this._tick = cx.spawn_in(window, async move |this, cx| {
            let mut ticks: u32 = 0;
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                ticks = ticks.wrapping_add(1);
                let draft_due = ticks.is_multiple_of(DRAFT_TICKS);
                let alive = this.update_in(cx, move |this, window, cx| {
                    this.poll_events(window, cx);
                    this.refresh_save_wait(cx);
                    this.refresh_cursor(cx);
                    this.refresh_marks(cx);
                    this.refresh_registration(cx);
                    if draft_due {
                        this.autosave_draft(false, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        this
    }

    // ---- 给宿主（主窗口标签 / 独立窗口）看的 ----

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// 编辑器里真正拿键盘的那个输入区（宿主切到这个标签时把焦点交给它）。
    pub(crate) fn editor_focus(&self, cx: &App) -> FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }

    pub(crate) fn host_label(&self) -> &str {
        &self.host_label
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// 标签标题：文件名。
    pub(crate) fn file_name(&self) -> String {
        file_name(&self.path)
    }

    /// 「同一个文件」的身份：主机 + 规范化后的远端路径。
    pub(crate) fn identity(&self) -> (i64, String) {
        (self.host_id, normalize(&self.path))
    }

    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_text(&self) -> &str {
        &self.status
    }

    #[cfg(debug_assertions)]
    pub(crate) fn lang(&self) -> Lang {
        self.lang
    }

    #[cfg(debug_assertions)]
    pub(crate) fn format(&self) -> &TextFormat {
        &self.format
    }

    #[cfg(debug_assertions)]
    pub(crate) fn draft_bar_kind(&self) -> Option<&'static str> {
        self.draft.as_ref().map(|notice| match notice {
            DraftNotice::Restorable(_) => "restorable",
            DraftNotice::Stale(_) => "stale",
            DraftNotice::Legacy(_) => "legacy",
        })
    }

    #[cfg(debug_assertions)]
    pub(crate) fn current_text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn cursor_info(&self) -> CursorInfo {
        self.cursor
    }

    pub(crate) fn close_save_state(&self) -> Option<&CloseSave> {
        self.close_save.as_ref()
    }
    /// 不动状态的读法（渲染标签标题用）：上一个节拍算好的结果，最多旧 100ms。
    pub(crate) fn unsaved_hint(&self) -> bool {
        self.active_save.is_some()
            || matches!(self.dirty_cache, Some((revision, true)) if revision == self.revision)
    }

    /// 编辑器里有没有没落到远端的内容（正在保存的也算：保存还没成功）。
    ///
    /// 同一个修订号只扫一次文本，闲着时是 O(1)。
    pub(crate) fn has_unsaved(&mut self, cx: &App) -> bool {
        if self.phase != Phase::Ready {
            return false;
        }
        if self.discarded_revision == Some(self.revision) {
            return false;
        }
        if self.active_save.is_some() {
            return true;
        }
        if let Some((revision, dirty)) = self.dirty_cache
            && revision == self.revision
        {
            return dirty;
        }
        let dirty = self.editor.read(cx).value().as_ref() != self.baseline.as_str();
        self.dirty_cache = Some((self.revision, dirty));
        dirty
    }

    // ---- 连接 / 读取 ----

    /// 重连拿到的新通道可以用了：第一次连上就读文件；断线后重连就换通道、换监视，
    /// 有待重试的保存再保存一次。
    fn adopt_channel(&mut self, channel: Arc<SftpChannel>, cx: &mut Context<Self>) {
        if self.phase == Phase::Connecting || self.phase == Phase::Failed {
            self.attach_channel(channel, cx);
        } else {
            self.restart_watcher(&channel);
            self.channel = Some(channel);
            self.status = crate::i18n::t(StatusMsg::Reconnected).to_owned();
            if let Some(kind) = self.retry_save.take() {
                self.start_save(kind, cx);
            }
        }
    }

    /// 提示条上的「仍写到当前服务器」：用户看过差异，同意换到现在这台。之后的草稿和重连都按它算；
    /// 待重试的保存照常先核对版本（那里的文件和打开时读到的不是同一份就报冲突）。
    pub(crate) fn accept_server_change(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.server_prompt.take() else {
            return;
        };
        self.server = Some(prompt.current);
        self.disconnected = false;
        self.adopt_channel(prompt.channel, cx);
        cx.notify();
    }

    /// 提示条上的「取消」：扔掉新通道，什么都不写；内容和草稿都留着，待重试的保存作废。
    pub(crate) fn cancel_server_change(&mut self, cx: &mut Context<Self>) {
        if self.server_prompt.take().is_none() {
            return;
        }
        self.retry_save = None;
        self.status = crate::i18n::t(StatusMsg::ServerChangeCancelled).to_owned();
        cx.notify();
    }

    /// 有了现成的通道：起监视器，开始读文件。
    fn attach_channel(&mut self, channel: Arc<SftpChannel>, cx: &mut Context<Self>) {
        self.restart_watcher(&channel);
        self.channel = Some(channel);
        self.phase = Phase::Loading;
        self.start_loading(cx);
    }

    /// 换一个新的外部修改监视（通道换了 / 路径换了）：旧的置停，新的从头开始。
    fn restart_watcher(&mut self, channel: &Arc<SftpChannel>) {
        self.watch.stop();
        self.watch = Arc::new(RemoteWatch::default());
        remote::start_watcher(
            Arc::downgrade(channel),
            self.path.clone(),
            self.sender.clone(),
            Arc::clone(&self.watch),
        );
    }

    /// 自己开通道：连接池里有同配置的活连接就复用，没有就重新握手。
    fn dial(&mut self, cx: &mut Context<Self>) {
        self.reconnecting = true;
        #[cfg(test)]
        if self.suppress_dial {
            cx.notify();
            return;
        }
        let host_id = self.host_id;
        let sender = self.sender.clone();
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let event = match remote::dial_channel(host_id).await {
                        Ok((channel, identity)) => RemoteEditEvent::Connected(channel, identity),
                        Err(message) => RemoteEditEvent::ConnectFailed(message),
                    };
                    let _ = sender.send(event);
                });
            }
            Err(err) => {
                self.reconnecting = false;
                self.phase = Phase::Failed;
                self.status = format!("{}{err}", crate::i18n::t(StatusMsg::ConnectFailedPrefix));
            }
        }
        cx.notify();
    }

    /// 「重新连接」按钮：开新通道，连上后（有待重试的保存就）再保存一次。
    pub(crate) fn reconnect(&mut self, cx: &mut Context<Self>) {
        if self.reconnecting {
            return;
        }
        self.status = crate::i18n::t(StatusMsg::Reconnecting).to_owned();
        self.dial(cx);
    }

    /// 第一次读取：整个等待过程都在 runtime 上，界面线程只改状态。
    fn start_loading(&mut self, cx: &mut Context<Self>) {
        let Some(channel) = self.channel.clone() else {
            self.phase = Phase::Failed;
            self.status = crate::i18n::t(StatusMsg::DisconnectedRead).to_owned();
            self.disconnected = true;
            cx.notify();
            return;
        };
        let path = self.path.clone();
        let sender = self.sender.clone();
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let event = match remote::load_remote(&channel, &path).await {
                        Ok(loaded) => RemoteEditEvent::Loaded {
                            opened: loaded.opened,
                            stamp: loaded.stamp,
                        },
                        Err(failure) => RemoteEditEvent::LoadFailed(failure),
                    };
                    let _ = sender.send(event);
                });
            }
            Err(err) => {
                self.phase = Phase::Failed;
                self.status = format!("{}{err}", crate::i18n::t(StatusMsg::ReadFailedPrefix));
            }
        }
        cx.notify();
    }

    /// 取后台事件；有变化就重绘。没有事件时只醒来一次。
    fn poll_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = self.apply_draft_outcomes(cx);
        while let Ok(event) = self.events.try_recv() {
            self.apply(event, window, cx);
            changed = true;
        }
        if changed {
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    /// 保存超过 10 秒仍未返回时，每秒刷新一次状态栏等待提示（借用现有 100ms tick，不另起定时器）。
    fn refresh_save_wait(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &mut self.active_save else {
            return;
        };
        let elapsed = active.started_at.elapsed();
        let secs = elapsed.as_secs();
        if secs < SAVE_WAIT_NOTICE_SECS || active.shown_wait_secs == Some(secs) {
            return;
        }
        active.shown_wait_secs = Some(secs);
        self.status = saving_status_text(elapsed);
        cx.notify();
    }

    /// 用户（或程序）改了文字。
    pub(crate) fn touch(&mut self, cx: &mut Context<Self>) {
        self.revision = self.revision.wrapping_add(1);
        cx.notify();
    }

    fn set_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.touch(cx);
    }

    fn apply(&mut self, event: RemoteEditEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            RemoteEditEvent::Connected(channel, dialed) => {
                self.reconnecting = false;
                // 第一次连上就记下是哪台；之后（重连）必须还是它才照常用。主机记录在这期间
                // 被改成指向别的机器时，新通道扣下来，不自动保存。
                let verdict = match &self.server {
                    None => IdentityCheck::Same,
                    Some(original) => identity::check(Some(original), &dialed),
                };
                if verdict == IdentityCheck::Same {
                    // 原来只有地址、端口、用户名（现成的通道取不到主机密钥）：补上这次校验过的指纹。
                    if self
                        .server
                        .as_ref()
                        .is_none_or(|original| original.host_key.is_none())
                    {
                        self.server = Some(dialed);
                    }
                    self.disconnected = false;
                    self.adopt_channel(channel, cx);
                } else {
                    let message = crate::i18n::t(StatusMsg::ServerChanged).to_owned();
                    self.status = message.clone();
                    self.server_prompt = Some(ServerPrompt {
                        channel,
                        current: dialed,
                    });
                    self.fail_close_save(&message);
                }
            }
            RemoteEditEvent::ConnectFailed(message) => {
                self.reconnecting = false;
                let status = format!(
                    "{}{message}",
                    crate::i18n::t(StatusMsg::ConnectFailedPrefix)
                );
                self.status = status.clone();
                self.disconnected = true;
                if self.phase == Phase::Connecting {
                    self.phase = Phase::Failed;
                }
                self.fail_close_save(&status);
            }
            RemoteEditEvent::Loaded { opened, stamp } => {
                self.apply_loaded(opened, stamp, window, cx);
            }
            RemoteEditEvent::LoadFailed(failure) => {
                self.phase = Phase::Failed;
                self.disconnected = failure.disconnected;
                self.status = format!(
                    "{}{}",
                    crate::i18n::t(StatusMsg::ReadFailedPrefix),
                    failure.message
                );
            }
            RemoteEditEvent::Saved {
                save_id,
                version,
                size,
                stamp,
                owner_changed,
            } => {
                let Some(saved_revision) = apply_saved_snapshot(
                    &mut self.active_save,
                    save_id,
                    &mut self.baseline,
                    &mut self.dirty_cache,
                ) else {
                    return;
                };
                self.watch.set_stamp(stamp);
                self.watch.set_saving(false);
                self.owner_prompt = None;
                self.conflict = None;
                self.disconnected = false;
                self.retry_save = None;
                self.auto_reconnect_used = false;
                self.external_changed = false;
                self.version = Some(version);
                let size_text = byte_count(size as u64);
                self.status = match owner_changed {
                    Some((from, to)) => format!(
                        "{}{size_text}{}{from}{}{to}",
                        crate::i18n::t(StatusMsg::SavedPrefix),
                        crate::i18n::t(StatusMsg::SavedOwnerMid),
                        crate::i18n::t(StatusMsg::SavedOwnerTo)
                    ),
                    None => format!(
                        "{}{size_text}{}",
                        crate::i18n::t(StatusMsg::SavedPrefix),
                        crate::i18n::t(StatusMsg::SavedClose)
                    ),
                };
                self.draft = None;
                self.draft_source = None;
                self.draft_preserved = false;
                self.preserve_waiting = None;
                // 恢复后的内容已经保存到远端：对应的加密保留文件可以删掉了（U79 F2）。
                let mut keep_pending = Vec::new();
                for (rev, kept_path) in self.pending_delete_kept.drain(..) {
                    if saved_revision >= rev {
                        self.drafts.send(DraftJob::Delete(kept_path));
                    } else {
                        keep_pending.push((rev, kept_path));
                    }
                }
                self.pending_delete_kept = keep_pending;
                // 远端版本已经更新：先前按旧版本写下的草稿（含保存期间打字生成的）不再视为最新版本已落盘。
                self.last_saved_draft = None;
                self.inflight_draft = None;
                if self.revision <= saved_revision {
                    self.draft_absent = true;
                }
                // 只删「不晚于这次保存」的草稿：保存期间打字产生的更新草稿留着。
                self.drafts.send(DraftJob::DeleteUpTo(
                    self.draft_path.clone(),
                    saved_revision,
                ));
                self.advance_close_save(cx);
            }
            RemoteEditEvent::Conflict { save_id, remote } => {
                if self.active_save.take_if(|a| a.id == save_id).is_none() {
                    return;
                }
                self.watch.set_saving(false);
                self.status = if remote.gone {
                    crate::i18n::t(StatusMsg::RemoteDeletedRefused).to_owned()
                } else {
                    crate::i18n::t(StatusMsg::RemoteChangedRefused).to_owned()
                };
                self.conflict = Some(ConflictState {
                    remote,
                    later: false,
                });
                let suggested = contract::default_save_as_name(&self.path);
                self.conflict_name
                    .update(cx, |state, cx| state.set_value(suggested, window, cx));
                self.fail_close_save(crate::i18n::t(StatusMsg::ConflictCloseSave));
            }
            RemoteEditEvent::OwnerWouldChange { save_id, from, to } => {
                if self.active_save.take_if(|a| a.id == save_id).is_none() {
                    return;
                }
                self.watch.set_saving(false);
                self.status = format!(
                    "{}{from}{}{to}{}",
                    crate::i18n::t(StatusMsg::OwnerChangePrefix),
                    crate::i18n::t(StatusMsg::OwnerChangeMid),
                    crate::i18n::t(StatusMsg::OwnerChangeSuffix)
                );
                self.fail_close_save(crate::i18n::t(StatusMsg::OwnerChangeCloseSave));
                self.owner_prompt = Some((from, to));
            }
            RemoteEditEvent::SaveFailed {
                save_id,
                message,
                disconnected,
            } => {
                if self.active_save.take_if(|a| a.id == save_id).is_none() {
                    return;
                }
                self.watch.set_saving(false);
                if disconnected {
                    self.disconnected = true;
                    if take_auto_reconnect(&mut self.auto_reconnect_used, self.reconnecting) {
                        self.reconnect(cx);
                        return;
                    }
                    self.status = crate::i18n::t(StatusMsg::DisconnectedKeepEditing).to_owned();
                } else {
                    self.status = message.clone();
                }
                self.fail_close_save(&message);
            }
            RemoteEditEvent::Exported(result) => {
                self.status = match result {
                    Ok(path) => format!(
                        "{}{}{}{}",
                        crate::i18n::t(StatusMsg::DraftExportPrefix),
                        crate::remote_editor::export_plaintext_note(),
                        crate::i18n::t(StatusMsg::DraftExportMid),
                        path.display()
                    ),
                    Err(message) => format!(
                        "{}{message}",
                        crate::i18n::t(StatusMsg::DraftExportFailedPrefix)
                    ),
                };
            }
            RemoteEditEvent::ExternalChange => {
                // 只提醒；编辑内容和版本都不动，保存时仍按哈希决定是否冲突。
                self.external_changed = true;
                self.status = crate::i18n::t(StatusMsg::RemoteChangedConflict).to_owned();
            }
            RemoteEditEvent::SavedAs { path } => {
                self.saving_as = false;
                // 另存为只是复制：`self.path` / `self.version` 保持指向原来那个文件。
                self.status = format!("{}{path}", crate::i18n::t(StatusMsg::SavedAsPrefix));
            }
            RemoteEditEvent::SaveAsFailed(message) => {
                self.saving_as = false;
                self.status = message;
            }
            RemoteEditEvent::Reloaded { revision, loaded } => {
                if self.revision != revision {
                    // 读的时候用户又打了字：不覆盖（0.2.14 的「kept」）。
                    self.status = crate::i18n::t(StatusMsg::ReloadConflictNote).to_owned();
                    return;
                }
                let remote::Loaded { opened, stamp } = *loaded;
                self.format = opened.format;
                self.version = Some(opened.version);
                self.watch.set_stamp(stamp);
                self.baseline.clone_from(&opened.text);
                self.dirty_cache = None;
                self.conflict = None;
                self.owner_prompt = None;
                self.draft = None;
                self.draft_source = None;
                self.draft_preserved = false;
                self.preserve_waiting = None;
                self.pending_delete_kept.clear();
                self.last_saved_draft = None;
                self.inflight_draft = None;
                self.draft_absent = true;
                self.external_changed = false;
                self.discarded_text = None;
                self.discarded_revision = None;
                self.drafts.send(DraftJob::Delete(self.draft_path.clone()));
                self.status = format!(
                    "{}{}{}",
                    crate::i18n::t(StatusMsg::DiscardReloadPrefix),
                    byte_count(opened.size as u64),
                    crate::i18n::t(StatusMsg::DiscardReloadClose)
                );
                self.set_text(opened.text, window, cx);
            }
            RemoteEditEvent::ReloadFailed(message) => {
                self.status = format!("{}{message}", crate::i18n::t(StatusMsg::ReloadFailedPrefix));
            }
            RemoteEditEvent::Relocated {
                path,
                version,
                stamp,
                text,
            } => {
                // 旧路径的草稿不再属于这个编辑器。
                self.drafts.send(DraftJob::Delete(self.draft_path.clone()));
                self.path = path;
                self.open_file.relocate(&self.path);
                self.draft_path = draft_file_in(&self.data_dir, self.host_id, &self.path);
                self.version = Some(version);
                self.baseline = text;
                self.dirty_cache = None;
                self.conflict = None;
                self.owner_prompt = None;
                self.draft = None;
                self.draft_source = None;
                self.kept_queue.clear();
                self.draft_preserved = false;
                self.preserve_waiting = None;
                self.pending_delete_kept.clear();
                self.last_saved_draft = None;
                self.inflight_draft = None;
                self.draft_absent = true;
                self.discarded_text = None;
                self.discarded_revision = None;
                self.external_changed = false;
                self.lang =
                    language::detect(&self.path, self.baseline.lines().next().unwrap_or(""));
                let token = self.lang.syntax_token();
                self.editor
                    .update(cx, |state, cx| state.set_highlighter(token, cx));
                if let Some(channel) = self.channel.clone() {
                    self.restart_watcher(&channel);
                    self.watch.set_stamp(stamp);
                }
                self.status = format!(
                    "{}{}{}",
                    crate::i18n::t(StatusMsg::SavedAsPrefix),
                    self.path,
                    crate::i18n::t(StatusMsg::SavedAsEditingMid)
                );
                self.advance_close_save(cx);
            }
            RemoteEditEvent::RelocateFailed(message) => {
                self.status = message;
            }
        }
    }

    fn apply_loaded(
        &mut self,
        opened: Opened,
        stamp: Option<RemoteStamp>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.want_focus = true;
        self.phase = Phase::Ready;
        self.disconnected = false;
        self.format = opened.format;
        self.version = Some(opened.version);
        self.watch.set_stamp(stamp);
        self.status = format!(
            "{}{}{}",
            crate::i18n::t(StatusMsg::LoadedPrefix),
            byte_count(opened.size as u64),
            crate::i18n::t(StatusMsg::LoadedClose)
        );
        self.baseline.clone_from(&opened.text);
        self.dirty_cache = None;
        // 文件名认不出语言时，第一行的 shebang 再补一刀。
        let first_line = opened.text.lines().next().unwrap_or("");
        self.lang = language::detect(&self.path, first_line);
        let token = self.lang.syntax_token();
        self.editor
            .update(cx, |state, cx| state.set_highlighter(token, cx));
        self.set_text(opened.text, window, cx);
        // 草稿要等加载完成才查：`base_version` 比的就是这次读到的版本。
        let own_draft = match read_draft(&self.draft_path, self.host_id, &self.path) {
            Ok(draft) => draft,
            Err(locked) => {
                // 解不开（别的 Windows 用户 / 别的电脑保存的）：文件挪到一边留着，不然下一次自动保存会把它盖掉。
                let kept = match set_aside_locked(&locked) {
                    Ok(path) => path
                        .file_name()
                        .map(|name| {
                            format!(
                                "{}{}",
                                crate::i18n::t(StatusMsg::KeptAsPrefix),
                                name.to_string_lossy()
                            )
                        })
                        .unwrap_or_default(),
                    Err(err) => format!(
                        "{}{err}{}",
                        crate::i18n::t(StatusMsg::MoveAsideFailedPrefix),
                        crate::i18n::t(StatusMsg::MoveAsideFailedSuffix)
                    ),
                };
                self.status = format!("{locked}{kept}");
                None
            }
        };
        let has_main_draft = own_draft.is_some();
        self.draft = draft_notice(own_draft, opened.version).or_else(|| {
            // 认不出主人的旧格式草稿：只提示、不恢复、不删。
            read_legacy_draft(
                &legacy_draft_file_in(&self.data_dir, &self.path),
                &self.path,
            )
            .map(DraftNotice::Legacy)
        });
        self.draft_source = None;
        self.draft_preserved = false;
        self.preserve_waiting = None;
        self.delete_on_preserve.clear();
        self.pending_delete_kept.clear();
        self.last_saved_draft = None;
        self.inflight_draft = None;
        self.draft_absent = !has_main_draft;
        // 加密保留的旧草稿：主草稿处理掉之后（或没有主草稿时）依次在提示条里给出（U79 D3）。
        self.kept_queue = list_kept(&self.draft_path);
        self.kept_queue.reverse();
        if self.draft.is_none() {
            self.advance_kept_notice();
        }
        // 自动化：草稿条出现后按环境变量自动点一次，没草稿时什么也不做。
        if let Some(action) = self.automation_draft_action.take() {
            self.apply_draft_action(&action, window, cx);
        }
        // 自动化：换成指定文本但不保存，等下一轮自动保存写出草稿。
        if let Some(text) = self.automation_draft.take() {
            self.set_text(text, window, cx);
        }
        // 自动化只在文件读成功之后触发一次：先换成指定文本，再走正常保存链路。
        if let Some(text) = self.automation_save.take() {
            self.set_text(text, window, cx);
            self.save(cx);
        }
        // 先保存再另存为：两个都设置了就按这个顺序各跑一次。
        if let Some(target) = self.automation_save_as.take() {
            self.save_as_input
                .update(cx, |state, cx| state.set_value(target, window, cx));
            self.save_as(cx);
        }
    }

    // ---- 保存 ----

    /// 用户主动触发一次保存：重置「本次保存只自动重连一次」的额度。
    fn user_save(&mut self, kind: SaveKind, cx: &mut Context<Self>) {
        self.auto_reconnect_used = false;
        self.start_save(kind, cx);
    }

    /// 保存按钮和 Ctrl+S 共用：属主保不住就不替换，由 [`Self::owner_prompt`] 问用户。
    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        self.user_save(SaveKind::Checked(OwnerMode::Require), cx);
    }

    /// 属主提示条上的「仍然保存」：用户同意属主变化，再走一遍同样的保存（含版本核对）。
    pub(crate) fn save_allowing_owner_change(&mut self, cx: &mut Context<Self>) {
        self.owner_prompt = None;
        self.user_save(SaveKind::Checked(OwnerMode::Allow), cx);
    }

    /// 属主提示条上的「直接写入原文件」：不换文件、截断后原地重写，属主和权限都不变，
    /// 代价是中途断线可能留下半截文件（提示条上写明了）。
    pub(crate) fn save_in_place(&mut self, cx: &mut Context<Self>) {
        self.owner_prompt = None;
        self.user_save(SaveKind::Checked(OwnerMode::InPlace), cx);
    }

    /// 冲突提示条上的「覆盖远端」。
    pub(crate) fn overwrite_remote(&mut self, cx: &mut Context<Self>) {
        self.conflict = None;
        self.user_save(SaveKind::Overwrite(OwnerMode::Require), cx);
    }

    /// 先把当前文本抓出来，剩下的等待交给 runtime。
    fn start_save(&mut self, kind: SaveKind, cx: &mut Context<Self>) {
        if self.active_save.is_some() {
            return;
        }
        if self.phase != Phase::Ready {
            self.status = match self.phase {
                Phase::Connecting | Phase::Loading => {
                    crate::i18n::t(StatusMsg::ReadingWaitSave).to_owned()
                }
                _ => crate::i18n::t(StatusMsg::ReadFailedNoSave).to_owned(),
            };
            cx.notify();
            return;
        }
        let Some(channel) = self.channel.clone() else {
            self.disconnected = true;
            self.retry_save = Some(kind);
            if take_auto_reconnect(&mut self.auto_reconnect_used, self.reconnecting) {
                self.reconnect(cx);
            } else {
                self.status = crate::i18n::t(StatusMsg::DisconnectedKeepEditing).to_owned();
                cx.notify();
            }
            return;
        };
        let Some(expected) = self.version else {
            self.status = crate::i18n::t(StatusMsg::NoRemoteVersion).to_owned();
            cx.notify();
            return;
        };
        let text = self.editor.read(cx).value().to_string();
        let bytes = contract::encode(&text, &self.format);
        if bytes.len() > MAX_BYTES {
            self.status = format!(
                "{}{}{}{}{}",
                crate::i18n::t(StatusMsg::TooLargePrefix),
                byte_count(bytes.len() as u64),
                crate::i18n::t(StatusMsg::TooLargeMid),
                byte_count(MAX_BYTES as u64),
                crate::i18n::t(StatusMsg::TooLargeSaveSuffix)
            );
            cx.notify();
            return;
        }
        let id = self.next_save_id;
        self.next_save_id += 1;
        self.active_save = Some(ActiveSave {
            id,
            revision: self.revision,
            text,
            started_at: std::time::Instant::now(),
            shown_wait_secs: None,
        });
        self.watch.set_saving(true);
        self.status = crate::i18n::t(StatusMsg::Saving).to_owned();
        self.owner_prompt = None;
        self.retry_save = Some(kind);
        let expected = match kind {
            SaveKind::Checked(_) => Some(expected),
            SaveKind::Overwrite(_) => None,
        };
        let path = self.path.clone();
        let sender = self.sender.clone();
        // 调试钩子：让保存慢一点，窗口级场景才好验「保存途中继续输入」（release 构建里读不到）。
        let delay = crate::dev_hooks::var("ZEETERM_EDIT_SAVE_DELAY_MS")
            .and_then(|raw| raw.parse::<u64>().ok())
            .map(Duration::from_millis);
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    if let Some(delay) = delay {
                        tokio::time::sleep(delay).await;
                    }
                    let event =
                        remote::save_event(&channel, &path, &bytes, expected, kind.owner(), id)
                            .await;
                    let _ = sender.send(event);
                });
            }
            Err(err) => {
                self.active_save = None;
                self.watch.set_saving(false);
                self.status = format!("{}{err}", crate::i18n::t(StatusMsg::SaveFailedPrefix));
            }
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// 「保存并关闭」途中保存没成功：把原因交给宿主的确认框。
    fn fail_close_save(&mut self, reason: &str) {
        CloseSave::fail(&mut self.close_save, reason);
    }

    // ---- 冲突 ----

    /// 冲突条上的「稍后处理」：收成一行，编辑内容留着；再按保存会重新比一次。
    pub(crate) fn defer_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some(conflict) = &mut self.conflict {
            conflict.later = true;
            self.status = crate::i18n::t(StatusMsg::ConflictParked).to_owned();
            cx.notify();
        }
    }

    pub(crate) fn reopen_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some(conflict) = &mut self.conflict {
            conflict.later = false;
            cx.notify();
        }
    }

    /// 冲突条上的「放弃我的修改」：读回远端现在的内容，换掉编辑器里的文字。
    pub(crate) fn discard_my_changes(&mut self, cx: &mut Context<Self>) {
        let Some(channel) = self.channel.clone() else {
            self.disconnected = true;
            self.status = crate::i18n::t(StatusMsg::DisconnectedCannotReadRemote).to_owned();
            cx.notify();
            return;
        };
        if self.active_save.is_some() {
            return;
        }
        let revision = self.revision;
        let path = self.path.clone();
        let sender = self.sender.clone();
        self.status = crate::i18n::t(StatusMsg::ReadingRemoteNow).to_owned();
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let event = match remote::load_remote(&channel, &path).await {
                        Ok(loaded) => RemoteEditEvent::Reloaded {
                            revision,
                            loaded: Box::new(loaded),
                        },
                        Err(failure) => RemoteEditEvent::ReloadFailed(failure.message),
                    };
                    let _ = sender.send(event);
                });
            }
            Err(err) => {
                self.status = format!("{}{err}", crate::i18n::t(StatusMsg::ReadFailedPrefix))
            }
        }
        cx.notify();
    }

    /// 冲突条上的「另存为」：同目录新名字，成功后编辑器改跟踪新文件。
    pub(crate) fn save_conflict_as(&mut self, cx: &mut Context<Self>) {
        let Some(channel) = self.channel.clone() else {
            self.disconnected = true;
            self.status = crate::i18n::t(StatusMsg::DisconnectedNoSaveAs).to_owned();
            cx.notify();
            return;
        };
        if self.active_save.is_some() || self.phase != Phase::Ready {
            return;
        }
        let name = self.conflict_name.read(cx).value().to_string();
        let text = self.editor.read(cx).value().to_string();
        let bytes = contract::encode(&text, &self.format);
        let original = self.path.clone();
        let sender = self.sender.clone();
        self.status = crate::i18n::t(StatusMsg::SavingAs).to_owned();
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let event = match remote::save_beside(&*channel, &original, &name, &bytes).await
                    {
                        Ok(path) => RemoteEditEvent::Relocated {
                            stamp: remote::read_stamp(&channel, &path).await.ok(),
                            path,
                            version: contract::version_of(&bytes),
                            text,
                        },
                        Err(message) => RemoteEditEvent::RelocateFailed(message),
                    };
                    let _ = sender.send(event);
                });
            }
            Err(err) => {
                self.status = format!("{}{err}", crate::i18n::t(StatusMsg::SaveAsFailedPrefix))
            }
        }
        cx.notify();
    }

    // ---- 另存为（副本）----

    /// 另存为按钮和 `ZEETERM_EDIT_SAVE_AS` 共用：目标路径先解析成绝对路径，再交给 runtime。
    pub(crate) fn save_as(&mut self, cx: &mut Context<Self>) {
        if self.saving_as {
            return;
        }
        if self.phase != Phase::Ready {
            self.status = match self.phase {
                Phase::Connecting | Phase::Loading => {
                    crate::i18n::t(StatusMsg::ReadingWaitSaveAs).to_owned()
                }
                _ => crate::i18n::t(StatusMsg::ReadFailedNoSaveAs).to_owned(),
            };
            cx.notify();
            return;
        }
        let Some(channel) = self.channel.clone() else {
            self.disconnected = true;
            self.status = crate::i18n::t(StatusMsg::DisconnectedNoSaveAs).to_owned();
            cx.notify();
            return;
        };
        let typed = self.save_as_input.read(cx).value().to_string();
        let target = match remote::resolve_save_as(&self.path, &typed) {
            Ok(target) => target,
            Err(message) => {
                self.status = message;
                cx.notify();
                return;
            }
        };
        let text = self.editor.read(cx).value().to_string();
        let bytes = contract::encode(&text, &self.format);
        if bytes.len() > MAX_BYTES {
            self.status = format!(
                "{}{}{}{}{}",
                crate::i18n::t(StatusMsg::TooLargePrefix),
                byte_count(bytes.len() as u64),
                crate::i18n::t(StatusMsg::TooLargeMid),
                byte_count(MAX_BYTES as u64),
                crate::i18n::t(StatusMsg::TooLargeSaveAsSuffix)
            );
            cx.notify();
            return;
        }

        self.saving_as = true;
        self.status = format!(
            "{}{target}…",
            crate::i18n::t(StatusMsg::SavingAsTargetPrefix)
        );
        let sender = self.sender.clone();
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let event = remote::save_as_remote(&channel, &target, &bytes).await;
                    let _ = sender.send(event);
                });
            }
            Err(err) => {
                self.saving_as = false;
                self.status = format!("{}{err}", crate::i18n::t(StatusMsg::SaveAsFailedPrefix));
            }
        }
        cx.notify();
    }

    // ---- 草稿 ----

    /// 提示条里这份旧草稿还占着主草稿文件、而且还没加密另存：新草稿不能先盖掉它。
    fn needs_preserve(&self) -> bool {
        !self.draft_preserved
            && self.draft_source.is_none()
            && matches!(
                self.draft,
                Some(DraftNotice::Restorable(_) | DraftNotice::Stale(_))
            )
    }

    fn current_draft_stamp(&self, version: RemoteVersion) -> DraftStamp {
        DraftStamp {
            revision: self.revision,
            base_version: version.0,
            server: self.server.clone(),
        }
    }

    /// 取走写线程回报的草稿写入 / 旧草稿加密另存结果（U79 D3 / F1 / F2）。
    fn apply_draft_outcomes(&mut self, cx: &mut Context<Self>) -> bool {
        let outcomes = self.drafts.take_outcomes();
        if outcomes.is_empty() {
            return false;
        }
        let mut preserved_now = false;
        for outcome in outcomes {
            match outcome {
                DraftOutcome::Preserved { id, result } => {
                    if self.preserve_waiting == Some(id) {
                        self.preserve_waiting = None;
                        match result {
                            Ok(kept_path) => {
                                self.draft_preserved = true;
                                self.draft_source = Some(kept_path);
                                self.status =
                                    crate::i18n::t(StatusMsg::DraftKeptEncrypted).to_owned();
                                preserved_now = true;
                            }
                            Err(err) => {
                                self.status = format!(
                                    "{}{err}",
                                    crate::i18n::t(StatusMsg::DraftKeepFailedPrefix)
                                );
                            }
                        }
                    } else if self.delete_on_preserve.remove(&id) {
                        // 另存请求发出后用户已经丢弃或恢复了那份旧草稿：不碰当前界面，顺手删掉刚另存的那份。
                        if let Ok(kept_path) = result {
                            self.drafts.send(DraftJob::Delete(kept_path));
                        }
                    }
                }
                DraftOutcome::Saved {
                    path,
                    stamp,
                    result,
                } => {
                    if path != self.draft_path {
                        continue;
                    }
                    if self.inflight_draft.as_ref() == Some(&stamp) {
                        self.inflight_draft = None;
                    }
                    match result {
                        Ok(()) => {
                            // 旧远端版本 / 旧服务器身份的晚到成功回报，不能当成当前版本已经写好（U79 F1）。
                            let matches_context = self
                                .version
                                .is_some_and(|version| version.0 == stamp.base_version)
                                && self.server == stamp.server;
                            if matches_context
                                && self.last_saved_draft.as_ref().is_none_or(|prev| {
                                    prev.base_version != stamp.base_version
                                        || prev.server != stamp.server
                                        || stamp.revision >= prev.revision
                                })
                            {
                                self.last_saved_draft = Some(stamp.clone());
                            }
                            self.draft_absent = false;
                            // 恢复出来的修订号确认写进主草稿后，才删掉原来的加密保留文件（U79 F2）。
                            let mut keep_pending = Vec::new();
                            for (rev, kept_path) in self.pending_delete_kept.drain(..) {
                                if stamp.revision >= rev {
                                    self.drafts.send(DraftJob::Delete(kept_path));
                                } else {
                                    keep_pending.push((rev, kept_path));
                                }
                            }
                            self.pending_delete_kept = keep_pending;
                        }
                        Err(err) => {
                            self.status = format!(
                                "{}{err}",
                                crate::i18n::t(StatusMsg::DraftWriteFailedPrefix)
                            );
                        }
                    }
                }
            }
        }
        if preserved_now {
            self.autosave_draft(false, cx);
        }
        true
    }

    /// 退出前等待落盘之后也把写线程回报收回来，重试点下去状态才是新的。
    pub(crate) fn drain_draft_outcomes(&mut self, cx: &mut Context<Self>) {
        if self.apply_draft_outcomes(cx) {
            cx.notify();
        }
    }

    /// 把下一份加密保留的旧草稿摆到提示条里（最近另存的在前）。
    fn advance_kept_notice(&mut self) {
        let Some(version) = self.version else {
            return;
        };
        while let Some(path) = self.kept_queue.pop() {
            if let Some(draft) = read_kept(&path, self.host_id, &self.path) {
                self.draft = draft_notice(Some(draft), version);
                self.draft_source = Some(path);
                self.draft_preserved = true;
                return;
            }
        }
    }

    /// 2 秒一次的草稿自动保存：只在就绪、并且修订号变了或上次失败时把任务交给写线程。
    /// 关闭前 `force` 为真：不管用户之前点没点过「丢弃」，现在的内容都要落一份。
    ///
    /// 修订号没变且上次已写成功、或者文件没有改动且草稿已经不在时，不复制全文也不发任务（U79 D3）。
    /// 空文本是合法的未保存改动（用户清空了文件），照写不误。
    pub(crate) fn autosave_draft(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.phase != Phase::Ready {
            return;
        }
        let Some(version) = self.version else {
            return;
        };
        if self.discarded_revision == Some(self.revision) {
            return;
        }
        // 没改动：只删一次草稿，之后闲着不再复制全文、不再反复发删除。
        if !self.has_unsaved(cx) {
            self.discarded_text = None;
            self.last_saved_draft = None;
            self.inflight_draft = None;
            let guards_same_file = self.draft_source.is_none()
                && matches!(
                    self.draft,
                    Some(DraftNotice::Restorable(_) | DraftNotice::Stale(_))
                );
            if !guards_same_file && !self.draft_absent {
                self.drafts.send(DraftJob::Delete(self.draft_path.clone()));
                self.draft_absent = true;
            }
            return;
        }
        // 修订号、远端版本与服务器身份全没变、且已经写成（或正在写）：不用复制全文，也不再写一次。
        let stamp = self.current_draft_stamp(version);
        if self.last_saved_draft.as_ref() == Some(&stamp) && !self.needs_preserve() {
            return;
        }
        if !force && self.inflight_draft.as_ref() == Some(&stamp) {
            return;
        }
        // 提示条里那份旧草稿还占着主草稿文件：必须先加密另存成功，才能允许新草稿覆盖原文件。
        if self.needs_preserve() && !force {
            if self.preserve_waiting.is_none()
                && let Some(DraftNotice::Restorable(old) | DraftNotice::Stale(old)) = &self.draft
            {
                self.preserve_seq = self.preserve_seq.wrapping_add(1);
                let id = self.preserve_seq;
                self.preserve_waiting = Some(id);
                self.drafts
                    .send(DraftJob::Preserve(id, self.draft_path.clone(), old.clone()));
            }
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        // 用户刚点过「丢弃」：这段文字不再自动写回草稿，等他再改一次。
        if !force && self.discarded_text.as_deref() == Some(text.as_str()) {
            return;
        }
        self.discarded_text = None;
        if !needs_draft(&text, &self.baseline, self.active_save.as_ref()) {
            let guards_same_file = self.draft_source.is_none()
                && matches!(
                    self.draft,
                    Some(DraftNotice::Restorable(_) | DraftNotice::Stale(_))
                );
            if !guards_same_file && !self.draft_absent {
                self.drafts.send(DraftJob::Delete(self.draft_path.clone()));
                self.draft_absent = true;
            }
            return;
        }
        // 和保存同一个上限：超了既写不进草稿，保存时也会报错。
        if text.len() > MAX_BYTES {
            return;
        }
        let draft = EditDraft {
            path: self.path.clone(),
            host_id: Some(self.host_id),
            base_version: version.0,
            text,
            saved_at_unix: now_unix(),
            revision: self.revision,
            server: self.server.clone(),
        };
        self.inflight_draft = Some(stamp);
        self.draft_absent = false;
        if self.needs_preserve() {
            if self.preserve_waiting.is_none()
                && let Some(DraftNotice::Restorable(old) | DraftNotice::Stale(old)) = &self.draft
            {
                self.preserve_seq = self.preserve_seq.wrapping_add(1);
                let id = self.preserve_seq;
                self.preserve_waiting = Some(id);
                self.drafts
                    .send(DraftJob::Preserve(id, self.draft_path.clone(), old.clone()));
            }
            // 退出前强刷：写线程先另存旧草稿，另存成了才覆盖原文件，失败就不覆盖并回报错误。
            self.drafts
                .send(DraftJob::SaveAfterPreserve(self.draft_path.clone(), draft));
        } else {
            // 这里只入队：序列化、临时文件和 `sync_all` 都在写线程上做。
            self.drafts
                .send(DraftJob::Save(self.draft_path.clone(), draft));
        }
    }

    /// 在 runtime 的阻塞线程上把一份草稿存成本地文件；界面线程不碰磁盘。
    fn spawn_export(&self, draft: EditDraft) {
        let sender = self.sender.clone();
        let base = self.data_dir.clone();
        match runtime() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let result =
                        tokio::task::spawn_blocking(move || export_recovered(&base, &draft))
                            .await
                            .map_err(|err| err.to_string())
                            .and_then(|inner| inner.map_err(|err| err.to_string()));
                    let _ = sender.send(RemoteEditEvent::Exported(result));
                });
            }
            Err(err) => {
                let _ = sender.send(RemoteEditEvent::Exported(Err(err)));
            }
        }
    }

    /// 提示条上的「另存为本地文件」。
    pub(crate) fn export_notice(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = &self.draft else {
            return;
        };
        self.spawn_export(notice.draft().clone());
        self.status = crate::i18n::t(StatusMsg::DraftSavingLocal).to_owned();
        cx.notify();
    }

    /// 提示条上的「复制到剪贴板」。
    pub(crate) fn copy_notice(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = &self.draft else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(notice.draft().text.clone()));
        self.status = crate::i18n::t(StatusMsg::DraftCopied).to_owned();
        cx.notify();
    }

    /// 旧格式草稿的「关闭提示」：只收起提示条，文件原样留着。
    pub(crate) fn dismiss_legacy_notice(&mut self, cx: &mut Context<Self>) {
        if matches!(self.draft, Some(DraftNotice::Legacy(_))) {
            self.draft = None;
            self.advance_kept_notice();
            self.status = crate::i18n::t(StatusMsg::OldDraftKept).to_owned();
            cx.notify();
        }
    }

    /// `ZEETERM_EDIT_DRAFT_ACTION`：草稿条出现后自动点一次，服务器测试用。
    fn apply_draft_action(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            "restore" => self.restore_draft(window, cx),
            "discard" => self.discard_draft(cx),
            _ => {}
        }
    }

    /// 恢复草稿：只替换编辑器文字，不写远端；主草稿留着，下一轮自动保存会刷新它；
    /// 从加密保留的旧草稿恢复时，先马上发一次主草稿保存，确认新草稿落盘（或保存到远端）后才删保留文件（U79 F2）。
    pub(crate) fn restore_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.draft, Some(DraftNotice::Restorable(_))) {
            return;
        }
        let Some(DraftNotice::Restorable(draft)) = self.draft.take() else {
            return;
        };
        let restored_kept = self.draft_source.take();
        if restored_kept.is_none() {
            // 用户自己决定恢复主草稿：这份草稿就是此刻的编辑内容，不用再单独另存；
            // 如果之前已经有一次在途另存，收到成功回报后顺手删掉那份多余的保留文件。
            if let Some(id) = self.preserve_waiting.take() {
                self.delete_on_preserve.insert(id);
            }
            self.draft_preserved = true;
        }
        let label = draft_age_label(draft.saved_at_unix, now_unix());
        self.set_text(draft.text, window, cx);
        if let Some(kept_path) = restored_kept {
            self.pending_delete_kept.push((self.revision, kept_path));
        }
        self.advance_kept_notice();
        // 立刻落一份主草稿，确认写成功后才清理保留文件（写失败则保留文件仍留在磁盘上）。
        self.autosave_draft(false, cx);
        self.status = format!(
            "{}{label}{}",
            crate::i18n::t(StatusMsg::DraftRestoredPrefix),
            crate::i18n::t(StatusMsg::DraftRestoredSuffix)
        );
        cx.notify();
    }

    /// 丢弃草稿：删对应的草稿文件，编辑器文字不动。
    /// 丢弃主草稿后如果还有加密保留的旧草稿，提示条接着展示下一份。
    pub(crate) fn discard_draft(&mut self, cx: &mut Context<Self>) {
        // 旧格式草稿不在这里删：认不出主人，只能收起提示（见 `dismiss_legacy_notice`）。
        if matches!(self.draft, Some(DraftNotice::Legacy(_))) {
            self.dismiss_legacy_notice(cx);
            return;
        }
        if self.draft.take().is_none() {
            return;
        }
        if let Some(kept_path) = self.draft_source.take() {
            self.drafts.send(DraftJob::Delete(kept_path));
        } else {
            if let Some(id) = self.preserve_waiting.take() {
                self.delete_on_preserve.insert(id);
            }
            self.drafts.send(DraftJob::Delete(self.draft_path.clone()));
            self.draft_absent = true;
            self.last_saved_draft = None;
            self.inflight_draft = None;
            self.draft_preserved = false;
            self.discarded_text = Some(self.editor.read(cx).value().to_string());
        }
        self.advance_kept_notice();
        self.status = crate::i18n::t(StatusMsg::DraftDiscarded).to_owned();
        cx.notify();
    }

    // ---- 关闭 ----

    /// 宿主要关这个标签了，而且用户选了「不保存」：草稿也一起删（同 0.2.14 的 `closeDoc(discard)`）。
    /// 从加密保留文件恢复但还没确认落盘的保留文件不删（U79 F2）。
    pub(crate) fn discard_unsaved_state(&mut self) {
        self.drafts.send(DraftJob::Delete(self.draft_path.clone()));
        self.pending_delete_kept.clear();
        self.draft_absent = true;
        self.last_saved_draft = None;
        self.inflight_draft = None;
        self.dirty_cache = Some((self.revision, false));
        self.discarded_revision = Some(self.revision);
    }

    /// 测试用：替换草稿路径和写线程，验证失败 / 超时 / 写盘次数。
    #[cfg(test)]
    pub(crate) fn set_test_draft_path(&mut self, path: PathBuf) {
        self.draft_path = path;
    }

    /// 测试用：换一个受控的草稿写线程（例如模拟慢磁盘）。
    #[cfg(test)]
    pub(crate) fn set_test_slow_draft_writer(&mut self, delay: Duration) {
        struct Slow(Duration);
        impl drafts::DraftCipher for Slow {
            fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
                std::thread::sleep(self.0);
                drafts::Dpapi.seal(plain)
            }
            fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
                drafts::Dpapi.open(sealed)
            }
        }
        self.drafts = DraftWriter::spawn_with(Arc::new(Slow(delay)));
    }

    /// 测试用：直接设置文本（等同用户修改），不走 `debug_assertions` 限制。
    #[cfg(test)]
    pub(crate) fn test_set_text(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_text(text, window, cx);
    }

    /// 测试用：拉一次后台事件，用于等加载完成。
    #[cfg(test)]
    pub(crate) fn test_poll_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_events(window, cx);
    }

    /// 退出前为这个标签发起一次强刷草稿，返回等待写线程回复的接收端（多个标签并行发、共用截止时间）。
    pub(crate) fn start_quit_draft_flush(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Receiver<FlushReport>> {
        self.autosave_draft(true, cx);
        self.drafts.begin_flush()
    }

    /// 退出 / 关窗口前先把当前未保存的内容落一份草稿，并等写线程处理完（最多几秒）。
    /// 返回真实落盘结果（写失败 / 超时不会报成功）。
    pub(crate) fn persist_draft_now(&mut self, cx: &mut Context<Self>) -> FlushResult {
        self.autosave_draft(true, cx);
        let result = self.drafts.flush_report(QUIT_FLUSH_WAIT);
        self.drain_draft_outcomes(cx);
        result
    }

    /// 「保存并关闭」：宿主的确认框选了保存。保存完成与否从 [`Self::close_save_state`] 看。
    pub(crate) fn begin_close_save(&mut self, cx: &mut Context<Self>) {
        self.close_save = Some(CloseSave::Saving);
        self.advance_close_save(cx);
    }

    /// 每轮成功后都以新基线核对当前内容，直到最新输入也已落到远端。
    fn advance_close_save(&mut self, cx: &mut Context<Self>) {
        if self.close_save != Some(CloseSave::Saving) {
            return;
        }
        if self.phase != Phase::Ready {
            self.save_for_close(cx);
            return;
        }
        let unsaved = self.has_unsaved(cx);
        match CloseSave::advance(&mut self.close_save, self.active_save.is_some(), unsaved) {
            CloseSaveStep::Save => self.save_for_close(cx),
            CloseSaveStep::Done if self.standalone => {
                self.close_confirmed = true;
                cx.emit(EditorEvent::CloseNow);
            }
            _ => {}
        }
    }

    fn save_for_close(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        if self.active_save.is_none() {
            // 续存也可能被大小上限、缺少通道或 runtime 错误拒绝，不能一直等。
            let reason = self.status.clone();
            self.fail_close_save(&reason);
        }
    }

    pub(crate) fn clear_close_save(&mut self) {
        self.close_save = None;
    }

    /// 标签 / 窗口关掉：后台任务的结果不再有人接，通道的最后一个引用在这里丢掉。
    ///
    /// 草稿故意不删（要不要删由调用方先发 [`Self::discard_unsaved_state`] 决定）：写线程丢掉发送端后，
    /// 会把已经排队的任务处理完再退出；这里不 join，界面不等磁盘。
    pub(crate) fn shutdown(&mut self) {
        self.watch.stop();
        self.watch.set_saving(false);
        self.drafts.close();
        self.channel = None;
        self.version = None;
        self.active_save = None;
        self.close_save = None;
        self.unsaved_registration.set(0);
        self.automation_save = None;
        self.automation_save_as = None;
        self.automation_draft = None;
        self.automation_draft_action = None;
    }

    // ---- 独立窗口（debug 入口）的关闭 ----

    /// 窗口关闭按钮：没有未保存修改直接关；有就先把当前内容落草稿，再显示确认条。
    /// 返回 `true` 表示这次可以关。
    fn should_close(&mut self, cx: &mut Context<Self>) -> bool {
        let unsaved = self.has_unsaved(cx);
        if close_decision(self.close_confirmed, unsaved) == CloseDecision::Close {
            self.shutdown();
            return true;
        }
        self.autosave_draft(true, cx);
        self.close_prompt = true;
        self.status = crate::i18n::t(StatusMsg::UnsavedKeptAsDraft).to_owned();
        cx.notify();
        false
    }

    /// 确认条上的「保存并关闭」：保存成功才关（`Saved` 事件里处理）。
    pub(crate) fn save_then_close(&mut self, cx: &mut Context<Self>) {
        self.close_prompt = false;
        self.begin_close_save(cx);
        cx.notify();
    }

    /// 确认条上的「不保存」：直接关；草稿一并删掉。
    pub(crate) fn close_without_saving(&mut self, cx: &mut Context<Self>) {
        self.close_prompt = false;
        self.close_confirmed = true;
        self.discard_unsaved_state();
        cx.emit(EditorEvent::CloseNow);
    }

    // ---- 节拍里的小活 ----

    /// 把「有没有未保存修改」同步到进程级登记（退出 / 安装前检查）。
    fn refresh_registration(&mut self, cx: &App) {
        let unsaved = usize::from(self.has_unsaved(cx));
        self.unsaved_registration.set(unsaved);
    }

    /// 光标位置和选中字数：状态栏用。选中很多时不数字符（数 5 MiB 的字符每个节拍太贵），按字节报。
    fn refresh_cursor(&mut self, cx: &mut Context<Self>) {
        let (position, selected) = {
            let state = self.editor.read(cx);
            let range = state.selected_range();
            let chars = if range.len() > 200_000 {
                range.len()
            } else {
                state.selected_value().chars().count()
            };
            (state.cursor_position(), chars)
        };
        let info = CursorInfo {
            line: position.line as usize + 1,
            column: position.character as usize + 1,
            selected,
        };
        if info != self.cursor {
            self.cursor = info;
            cx.notify();
        }
    }

    /// 括号配对 / 选中内容其他出现处的高亮：只在光标、选区或内容变了才重算。
    fn refresh_marks(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Ready {
            return;
        }
        let (cursor, selection) = {
            let state = self.editor.read(cx);
            (state.cursor(), state.selected_range())
        };
        let key = (cursor, selection.clone(), self.revision);
        if self.marks_key.as_ref() == Some(&key) {
            return;
        }
        self.marks_key = Some(key);
        let text = self.editor.read(cx).value().to_string();
        let tokens = crate::app_theme::Tokens::current(cx);
        let mut bracket_color = tokens.accent;
        bracket_color.a = 0.35;
        let mut match_color = tokens.accent;
        match_color.a = 0.18;
        let bracket_marks: Vec<RangeDecoration> = brackets::matching_pair(&text, cursor)
            .into_iter()
            .flat_map(|(a, b)| [a, b])
            .map(|range| {
                RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(bracket_color)
            })
            .collect();
        let match_marks: Vec<RangeDecoration> = brackets::selection_matches(&text, &selection)
            .into_iter()
            .map(|range| {
                RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(match_color)
            })
            .collect();
        let editor = self.editor.clone();
        if self.bracket_marks.is_none() {
            self.bracket_marks = Some(editor.update(cx, |state, cx| {
                state.create_range_decorations_collection(Vec::new(), cx)
            }));
        }
        if self.match_marks.is_none() {
            self.match_marks = Some(editor.update(cx, |state, cx| {
                state.create_range_decorations_collection(Vec::new(), cx)
            }));
        }
        if let Some(collection) = &self.bracket_marks {
            collection.set(bracket_marks, cx);
        }
        if let Some(collection) = &self.match_marks {
            collection.set(match_marks, cx);
        }
    }

    // ---- 编辑命令（快捷键 / 按钮共用）----

    /// 编辑器当前的文本和选区（字节偏移）。
    fn text_and_selection(&self, cx: &App) -> (String, std::ops::Range<usize>) {
        let state = self.editor.read(cx);
        (state.value().to_string(), state.selected_range())
    }

    /// 把一次整行编辑套到编辑器上：先选中要换掉的范围、替换（一步撤销）、再设新选区。
    fn apply_edit(&mut self, edit: lines::Edit, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Ready {
            return;
        }
        self.editor.update(cx, |state, cx| {
            state.set_selected_range(edit.range.clone(), cx);
            state.replace(edit.insert.clone(), window, cx);
            state.set_selected_range(edit.select.clone(), cx);
        });
        // 程序化替换不发 Change 事件：修订号自己加。
        self.touch(cx);
    }

    pub(crate) fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        if let Some(edit) = lines::toggle_comment(&text, &selection, self.lang.comment()) {
            self.apply_edit(edit, window, cx);
        }
    }

    pub(crate) fn move_lines(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        if let Some(edit) = lines::move_lines(&text, &selection, up) {
            self.apply_edit(edit, window, cx);
        }
    }

    pub(crate) fn copy_lines(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        let edit = lines::copy_lines(&text, &selection, up);
        self.apply_edit(edit, window, cx);
    }

    pub(crate) fn delete_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        if let Some(edit) = lines::delete_lines(&text, &selection) {
            self.apply_edit(edit, window, cx);
        }
    }

    pub(crate) fn select_line(&mut self, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        let range = lines::select_line(&text, &selection);
        self.editor
            .update(cx, |state, cx| state.set_selected_range(range, cx));
    }

    pub(crate) fn insert_line_below(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        let edit = lines::insert_blank_line_below(&text, &selection);
        self.apply_edit(edit, window, cx);
    }

    /// Ctrl+Shift+\：跳到配对的括号（光标挨着括号时）。
    pub(crate) fn jump_to_bracket(&mut self, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        let cursor = selection.end;
        if let Some((open, close)) = brackets::matching_pair(&text, cursor) {
            // 光标在哪个括号旁边就去另一个的里面一侧。
            let target = if cursor == open.start || cursor == open.end {
                close.end
            } else {
                open.end
            };
            self.editor
                .update(cx, |state, cx| state.set_selected_range(target..target, cx));
        }
    }

    /// Ctrl+D：选下一个相同内容。没有选区先选光标下的词；有选区就把下一处也加进选区。
    pub(crate) fn select_next_occurrence(&mut self, cx: &mut Context<Self>) {
        let (text, selection) = self.text_and_selection(cx);
        if selection.is_empty() {
            if let Some(word) = word_at(&text, selection.start) {
                self.editor
                    .update(cx, |state, cx| state.set_selected_range(word, cx));
            }
            return;
        }
        let needle = &text[selection.clone()];
        if needle.is_empty() || needle.contains('\n') {
            return;
        }
        // 从当前选区之后找下一处，找不到就绕回开头（但不能是自己）。
        let found = text[selection.end..]
            .find(needle)
            .map(|at| selection.end + at)
            .or_else(|| text[..selection.start].find(needle));
        if let Some(at) = found {
            let range = at..at + needle.len();
            self.editor
                .update(cx, |state, cx| state.add_selection(range, cx));
        }
    }

    /// F3 / Shift+F3：查找下一个 / 上一个。查找条没开就先打开它。
    pub(crate) fn find_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.editor.read(cx).search_session().is_active();
        if !active {
            self.open_search(false, window, cx);
            return;
        }
        let range = self.editor.update(cx, |state, cx| {
            if forward {
                state.next_search_match(cx)
            } else {
                state.previous_search_match(cx)
            }
        });
        if let Some(range) = range {
            self.editor
                .update(cx, |state, cx| state.set_selected_range(range, cx));
        }
    }

    /// 工具栏「查找」「替换」按钮：面板已经以同一模式开着就关掉，否则打开（或切到）这个模式。
    /// 快捷键仍走 [`Self::open_search`]，再按一次是重新选中查找框，和常见编辑器一致。
    pub(crate) fn toggle_search(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.editor.read(cx).search_session();
        if search_button_closes(session.open, session.replace_mode, replace) {
            self.editor.update(cx, |state, cx| state.close_search(cx));
            self.focus_editor(window, cx);
            cx.notify();
        } else {
            self.open_search(replace, window, cx);
        }
    }

    /// 工具栏按钮按下态：面板开着且正是这个模式。
    pub(crate) fn search_button_active(&self, replace: bool, cx: &App) -> bool {
        let session = self.editor.read(cx).search_session();
        session.open && session.replace_mode == replace
    }

    /// 打开编辑器内置的查找/替换面板，并让编辑器重新拿到焦点。
    pub(crate) fn open_search(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .update(cx, |state, cx| state.open_search(replace, cx));
        let focus = self.editor.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// 自动换行开关。
    pub(crate) fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        let wrap = self.wrap;
        self.editor
            .update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
        cx.notify();
    }

    /// Ctrl+G / 跳行按钮：打开（或关掉）跳行条。
    pub(crate) fn toggle_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_open = !self.goto_open;
        if self.goto_open {
            let focus = self.goto_input.read(cx).focus_handle(cx);
            self.goto_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            window.focus(&focus, cx);
        } else {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.goto_open {
            self.goto_open = false;
            self.focus_editor(window, cx);
            cx.notify();
        }
    }

    /// 跳行条里按了回车：`行` 或 `行:列`，超出范围夹到最后一行 / 行尾。
    fn submit_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.goto_input.read(cx).value().to_string();
        let total = self.editor.read(cx).text().lines_len();
        match parse_goto(&typed, total) {
            Some((line, column)) => {
                self.editor.update(cx, |state, cx| {
                    state.set_cursor_position(
                        Position {
                            line: line as u32,
                            character: column as u32,
                        },
                        window,
                        cx,
                    );
                });
                self.goto_open = false;
                self.status = format!(
                    "{}{}{}",
                    crate::i18n::t(StatusMsg::GotoLinePrefix),
                    line + 1,
                    crate::i18n::t(StatusMsg::GotoLineSuffix)
                );
                self.focus_editor(window, cx);
            }
            None => self.status = crate::i18n::t(StatusMsg::GotoInvalid).to_owned(),
        }
        cx.notify();
    }

    fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.editor.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    // ---- 驱动脚本 / 测试用的读写口 ----

    /// 把编辑器内容整个换掉并算一次用户改动（驱动脚本用；和用户打字一样算未保存）。
    #[cfg(debug_assertions)]
    pub(crate) fn script_set_text(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |state, cx| {
            let len = state.value().len();
            state.set_selected_range(0..len, cx);
            state.replace(text.to_owned(), window, cx);
        });
        self.touch(cx);
    }

    /// 驱动脚本用：在光标处插入文字。
    #[cfg(debug_assertions)]
    pub(crate) fn script_insert(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .update(cx, |state, cx| state.insert(text.to_owned(), window, cx));
        self.touch(cx);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn script_select(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |state, cx| state.set_selected_range(range, cx));
    }

    /// 驱动脚本用：先把状态栏数据和括号高亮刷新一次，再读。
    #[cfg(debug_assertions)]
    pub(crate) fn script_refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_cursor(cx);
        self.refresh_marks(cx);
    }

    /// 驱动脚本用：走跳行条的同一条路（打开条 → 填 → 回车）。
    #[cfg(debug_assertions)]
    pub(crate) fn script_goto(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_open = true;
        self.goto_input.update(cx, |state, cx| {
            state.set_value(typed.to_owned(), window, cx)
        });
        self.submit_goto(window, cx);
    }

    /// 驱动脚本用：往冲突条的「另存为」名字框里填字。
    #[cfg(debug_assertions)]
    pub(crate) fn script_conflict_name(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conflict_name
            .update(cx, |state, cx| state.set_value(name.to_owned(), window, cx));
    }

    /// 属主提示条上的「取消」：什么都不改，这次修改仍然留在编辑器里算没保存。
    #[cfg(debug_assertions)]
    pub(crate) fn cancel_owner_prompt(&mut self, cx: &mut Context<Self>) {
        self.owner_prompt = None;
        cx.notify();
    }

    /// 跳行条开着没有（驱动脚本检查 Ctrl+G / Esc 用）。
    #[cfg(debug_assertions)]
    pub(crate) fn goto_visible(&self) -> bool {
        self.goto_open
    }

    /// 现在编辑器处在什么状态（驱动脚本和测试用，一个名字说清楚）。
    #[cfg(debug_assertions)]
    pub(crate) fn state_name(&self) -> &'static str {
        if self.active_save.is_some() {
            "saving"
        } else if let Some(conflict) = &self.conflict {
            if conflict.later {
                "conflict_later"
            } else {
                "conflict"
            }
        } else if self.owner_prompt.is_some() {
            "owner"
        } else if self.server_prompt.is_some() {
            "server_changed"
        } else if self.disconnected {
            "disconnected"
        } else {
            match self.draft_bar_kind() {
                Some("restorable") => "draft_restorable",
                Some("stale") => "draft_stale",
                Some(_) => "draft_legacy",
                None => "none",
            }
        }
    }
}

/// 光标所在的词（字母、数字、下划线，CJK 字符也算词字符）。
fn word_at(text: &str, offset: usize) -> Option<std::ops::Range<usize>> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return None;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(offset, |(at, _)| at);
    let end = offset
        + text[offset..]
            .char_indices()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(0, |(at, c)| at + c.len_utf8());
    (end > start).then_some(start..end)
}

/// 跳行输入：`12`、`12:5`、`12,5`（行列都是 1 起）。返回 0 起的 (行, 列)，行夹到最后一行；
/// 不是数字返回 `None`。列不在这里夹（编辑器自己会夹到行尾）。
fn parse_goto(typed: &str, total_lines: usize) -> Option<(usize, usize)> {
    let typed = typed.trim();
    // i18n-allow: 用户输入的分隔符（中文冒号也认），不是界面文案
    let (line, column) = match typed.split_once([':', ',', '：']) {
        Some((line, column)) => (line.trim(), column.trim()),
        None => (typed, ""),
    };
    let line: usize = line.parse().ok()?;
    let column: usize = if column.is_empty() {
        1
    } else {
        column.parse().ok()?
    };
    let last = total_lines.saturating_sub(1);
    Some(((line.max(1) - 1).min(last), column.max(1) - 1))
}

/// 关窗口怎么处理：用户已经确认过，或者没有未保存修改，就关；否则先问。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseDecision {
    Close,
    Ask,
}

fn close_decision(confirmed: bool, unsaved: bool) -> CloseDecision {
    if confirmed || !unsaved {
        CloseDecision::Close
    } else {
        CloseDecision::Ask
    }
}

/// 每次用户保存遇到断线时要不要自动发起一次重连：同一次保存里只自动重连一次，
/// 避免后台循环重试；已经在重连中时不重复发起。
fn take_auto_reconnect(auto_reconnect_used: &mut bool, reconnecting: bool) -> bool {
    if *auto_reconnect_used || reconnecting {
        return false;
    }
    *auto_reconnect_used = true;
    true
}

/// 工具栏「查找」/「替换」按下去是关面板还是开面板：同一模式已经开着 → 关；
/// 没开，或开着的是另一个模式 → 打开（切到）按下的那个模式。
fn search_button_closes(open: bool, open_in_replace: bool, pressed_replace: bool) -> bool {
    open && open_in_replace == pressed_replace
}

/// debug 入口：把一个远端文件开在独立窗口里（`ZEETERM_SFTP_EDIT` 钩子和没有主窗口时的退路）。
/// 正式界面里编辑器是主窗口的标签（`main_window/editor_tabs.rs`）。
pub fn open_remote_editor_window(
    cx: &mut App,
    channel: Arc<SftpChannel>,
    host_id: i64,
    path: String,
    host_label: String,
) {
    let name = file_name(&path);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            size(::gpui::px(900.), ::gpui::px(620.)),
            cx,
        )),
        ..crate::window_frame::app_options()
    };
    let _ = cx.open_window(options, move |window, cx| {
        let spec = OpenSpec {
            host_id,
            host_label,
            path,
            source: ChannelSource::Ready(channel),
        };
        let view = cx.new(|cx| RemoteEditor::new(window, cx, spec, true));
        window.set_window_title(&format!("{}{name}", crate::i18n::t(EditorMsg::TitlePrefix)));
        let close_view = view.clone();
        // 有未保存修改时这里返回 false，窗口里出现确认条；确认之后由编辑器发 `CloseNow`，下面关窗口。
        window.on_window_should_close(cx, move |_window, cx| {
            close_view.update(cx, |this, cx| this.should_close(cx))
        });
        let closing = view.clone();
        let subscription =
            window.subscribe(&view, cx, move |_view, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::CloseNow) {
                    closing.update(cx, |editor, _| editor.shutdown());
                    window.remove_window();
                }
            });
        // 订阅随窗口活着。
        std::mem::forget(subscription);
        window.focus(&view.read(cx).focus_handle(), cx);
        view
    });
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveSave, ChannelSource, CloseDecision, CloseSave, CloseSaveStep, OpenSpec, Phase,
        RemoteEditEvent, RemoteEditor, StatusMsg, apply_saved_snapshot, close_decision,
        draft_file_in, needs_draft, parse_goto, saving_status_text, search_button_closes,
        take_auto_reconnect, word_at,
    };

    fn snapshot(id: u64, revision: u64, text: &str) -> Option<ActiveSave> {
        Some(ActiveSave {
            id,
            revision,
            text: text.to_owned(),
            started_at: std::time::Instant::now(),
            shown_wait_secs: None,
        })
    }

    #[test]
    fn close_waits_for_old_save_then_saves_latest_revision() {
        let mut close = Some(CloseSave::Saving);
        let mut active = snapshot(1, 10, "first");
        let mut baseline = "original".to_owned();
        let mut cache = Some((11, true));
        assert_eq!(
            CloseSave::advance(&mut close, true, true),
            CloseSaveStep::Wait
        );
        assert_eq!(
            apply_saved_snapshot(&mut active, 1, &mut baseline, &mut cache),
            Some(10)
        );
        assert_eq!(baseline, "first");
        assert_eq!(cache, None);
        assert_eq!(
            CloseSave::advance(&mut close, false, "latest" != baseline),
            CloseSaveStep::Save
        );
        assert_eq!(close, Some(CloseSave::Saving));
        active = snapshot(2, 11, "latest");
        assert_eq!(
            apply_saved_snapshot(&mut active, 2, &mut baseline, &mut cache),
            Some(11)
        );
        assert_eq!(
            CloseSave::advance(&mut close, false, "latest" != baseline),
            CloseSaveStep::Done
        );
        assert_eq!(close, Some(CloseSave::Done));
    }

    #[test]
    fn reverting_to_old_baseline_still_needs_save_and_draft() {
        let mut active = snapshot(1, 10, "changed");
        let mut baseline = "original".to_owned();
        let current = "original";
        let mut cache = Some((11, false));
        let mut close = Some(CloseSave::Saving);
        assert!(needs_draft(current, &baseline, active.as_ref()));
        assert_eq!(
            apply_saved_snapshot(&mut active, 1, &mut baseline, &mut cache),
            Some(10)
        );
        assert_eq!(cache, None);
        assert!(needs_draft(current, &baseline, None));
        assert_eq!(
            CloseSave::advance(&mut close, false, current != baseline),
            CloseSaveStep::Save
        );
        active = snapshot(2, 11, current);
        apply_saved_snapshot(&mut active, 2, &mut baseline, &mut cache);
        assert_eq!(
            CloseSave::advance(&mut close, false, current != baseline),
            CloseSaveStep::Done
        );
        assert!(!needs_draft(current, &baseline, None));
    }

    #[test]
    fn reverting_to_saved_snapshot_can_finish_without_another_write() {
        let mut close = Some(CloseSave::Saving);
        let mut active = snapshot(1, 10, "saved");
        let mut baseline = "original".to_owned();
        let mut cache = Some((12, true));
        // revision 12 已改过又撤销，内容恰好等于 revision 10 的在途快照。
        apply_saved_snapshot(&mut active, 1, &mut baseline, &mut cache);
        assert_eq!(
            CloseSave::advance(&mut close, false, "saved" != baseline),
            CloseSaveStep::Done
        );
    }

    #[test]
    fn stale_success_cannot_finish_or_replace_current_save() {
        let mut active = snapshot(2, 11, "latest");
        let mut baseline = "first".to_owned();
        let mut cache = Some((11, true));
        assert_eq!(
            apply_saved_snapshot(&mut active, 1, &mut baseline, &mut cache),
            None
        );
        assert_eq!(active.as_ref().unwrap().id, 2);
        assert_eq!(baseline, "first");
        assert_eq!(cache, Some((11, true)));
    }

    #[test]
    fn ordinary_save_keeps_new_input_without_chaining_or_closing() {
        let mut close = None;
        let mut active = snapshot(1, 10, "first");
        let mut baseline = "original".to_owned();
        let mut cache = Some((11, true));
        apply_saved_snapshot(&mut active, 1, &mut baseline, &mut cache);
        assert!(needs_draft("latest", &baseline, None));
        assert_eq!(
            CloseSave::advance(&mut close, false, "latest" != baseline),
            CloseSaveStep::Idle
        );
        assert_eq!(close, None);
    }

    #[test]
    fn failed_followup_and_cancelled_close_stay_open() {
        for reason in [
            "too large",
            "disconnected",
            "conflict",
            "owner change",
            "runtime",
        ] {
            let mut close = Some(CloseSave::Saving);
            assert_eq!(
                CloseSave::advance(&mut close, false, true),
                CloseSaveStep::Save
            );
            CloseSave::fail(&mut close, reason);
            assert_eq!(
                CloseSave::advance(&mut close, false, false),
                CloseSaveStep::Idle
            );
            assert_eq!(close, Some(CloseSave::Failed(reason.to_owned())));
        }
        let mut cancelled = None;
        CloseSave::fail(&mut cancelled, "late failure");
        assert_eq!(
            CloseSave::advance(&mut cancelled, false, false),
            CloseSaveStep::Idle
        );
        assert_eq!(cancelled, None);
    }

    #[test]
    fn empty_content_is_a_valid_draft_and_save_target() {
        let mut close = Some(CloseSave::Saving);
        assert!(needs_draft("", "nonempty", None));
        assert_eq!(
            CloseSave::advance(&mut close, false, true),
            CloseSaveStep::Save
        );
        assert!(!needs_draft("", "", None));
        assert_eq!(
            CloseSave::advance(&mut close, false, false),
            CloseSaveStep::Done
        );
    }

    #[test]
    fn search_buttons_toggle_their_own_mode_and_switch_the_other() {
        // 没开：两个按钮都是打开。
        assert!(!search_button_closes(false, false, false));
        assert!(!search_button_closes(false, false, true));
        // 查找开着：再点查找关掉，点替换切到替换。
        assert!(search_button_closes(true, false, false));
        assert!(!search_button_closes(true, false, true));
        // 替换开着：再点替换关掉，点查找切回查找。
        assert!(search_button_closes(true, true, true));
        assert!(!search_button_closes(true, true, false));
    }

    #[test]
    fn closing_asks_only_when_something_is_unsaved() {
        assert_eq!(close_decision(false, false), CloseDecision::Close);
        assert_eq!(close_decision(false, true), CloseDecision::Ask);
        assert_eq!(close_decision(true, true), CloseDecision::Close);
    }

    #[test]
    fn goto_accepts_line_and_line_colon_column() {
        assert_eq!(parse_goto("12", 100), Some((11, 0)));
        assert_eq!(parse_goto(" 12:5 ", 100), Some((11, 4)));
        assert_eq!(parse_goto("3,7", 100), Some((2, 6)));
        assert_eq!(parse_goto("3：2", 100), Some((2, 1)));
    }

    #[test]
    fn goto_clamps_to_the_document() {
        assert_eq!(parse_goto("999", 10), Some((9, 0)));
        assert_eq!(parse_goto("0", 10), Some((0, 0)));
        assert_eq!(parse_goto("5", 0), Some((0, 0)));
    }

    #[test]
    fn goto_rejects_garbage() {
        assert_eq!(parse_goto("", 10), None);
        assert_eq!(parse_goto("abc", 10), None);
        assert_eq!(parse_goto("1:x", 10), None);
        assert_eq!(parse_goto("-3", 10), None);
    }

    #[test]
    fn word_under_the_cursor() {
        assert_eq!(word_at("foo bar", 1), Some(0..3));
        assert_eq!(word_at("foo bar", 3), Some(0..3));
        assert_eq!(word_at("foo bar", 4), Some(4..7));
        assert_eq!(word_at("foo  bar", 4), None);
        assert_eq!(word_at("你好 world", 3), Some(0..6));
        assert_eq!(word_at("", 0), None);
    }

    #[test]
    fn saving_status_text_switches_at_ten_seconds() {
        use std::time::Duration;

        assert_eq!(
            saving_status_text(Duration::ZERO),
            crate::i18n::t(StatusMsg::Saving)
        );
        assert_eq!(
            saving_status_text(Duration::from_millis(9_999)),
            crate::i18n::t(StatusMsg::Saving)
        );
        assert_eq!(
            saving_status_text(Duration::from_secs(10)),
            format!(
                "{}10{}",
                crate::i18n::t(StatusMsg::SaveWaitingPrefix),
                crate::i18n::t(StatusMsg::SaveWaitingSuffix)
            )
        );
        assert_eq!(
            saving_status_text(Duration::from_millis(25_700)),
            format!(
                "{}25{}",
                crate::i18n::t(StatusMsg::SaveWaitingPrefix),
                crate::i18n::t(StatusMsg::SaveWaitingSuffix)
            )
        );
    }

    #[test]
    fn auto_reconnect_allows_once_per_user_save() {
        let mut used = false;
        // 第一次断线 → 允许自动重连，同时消耗本次保存的额度。
        assert!(take_auto_reconnect(&mut used, false));
        assert!(used);
        // 同一次保存里第二次断线 → 不再自动重连。
        assert!(!take_auto_reconnect(&mut used, false));
        // 已经在重连中时不重复发起，也不消耗未用过的额度。
        let mut fresh = false;
        assert!(!take_auto_reconnect(&mut fresh, true));
        assert!(!fresh);
        // 用户重新点保存（清零额度）→ 又可以自动重连一次。
        used = false;
        assert!(take_auto_reconnect(&mut used, false));
        assert!(used);
    }

    #[::gpui::test]
    fn save_auto_reconnects_once_and_respects_server_identity(cx: &mut ::gpui::TestAppContext) {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use super::identity::ServerIdentity;
        use crate::settings_store::AppSettings;
        use crate::ssh_backend::runtime;
        use crate::test_sftp_server::{Options, TempRoot, spawn};
        use crate::test_ssh_server::connect_trusting;
        use zeeterm_core::sftp::SftpChannel;

        let rt = runtime().expect("runtime");
        let root = TempRoot::new("u68-editor-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u68-editor-kh");
        let drafts_dir = TempRoot::new("u68-editor-drafts");

        let (addr, _conn1, initial_channel) = rt.block_on(async {
            let addr = spawn(root.path().into(), 0, Options { posix_rename: true })
                .await
                .expect("起假 SFTP 服务器");
            let conn = Arc::new(connect_trusting(addr, known_hosts.path()).await);
            let channel = Arc::new(SftpChannel::open(&conn).await.expect("开初始 SFTP 通道"));
            (addr, conn, channel)
        });
        let same_identity = ServerIdentity::from_channel(&initial_channel);
        let different_identity = ServerIdentity {
            target: "other@other.example:22".to_owned(),
            host_key: Some("SHA256:different-host-key".to_owned()),
        };

        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });

        let draft_root = drafts_dir.path().to_path_buf();
        let window = cx.add_window(|window, cx| {
            let mut editor = RemoteEditor::new(
                window,
                cx,
                OpenSpec {
                    host_id: 999_001,
                    host_label: "web-1".to_owned(),
                    path: "/note.txt".to_owned(),
                    source: ChannelSource::Ready(initial_channel),
                },
                false,
            );
            editor.suppress_dial = true;
            editor.data_dir = draft_root.clone();
            editor.draft_path = draft_file_in(&draft_root, 999_001, "/note.txt");
            editor
        });

        // 等初始文件加载完成。
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (phase, status) = window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    (editor.phase, editor.status.clone())
                })
                .expect("更新窗口");
            if phase == Phase::Ready {
                break;
            }
            assert_ne!(phase, Phase::Failed, "加载失败：{status}");
            assert!(Instant::now() < deadline, "等待文件加载超时：{status}");
            std::thread::sleep(Duration::from_millis(15));
        }

        // 场景 1：没有通道时点保存 → 自动发起重连 → 收到同身份 Connected → 自动补存成功。
        let (_conn2, fresh_channel) = rt.block_on(async {
            let conn = Arc::new(connect_trusting(addr, known_hosts.path()).await);
            let channel = Arc::new(SftpChannel::open(&conn).await.expect("开重连 SFTP 通道"));
            (conn, channel)
        });
        window
            .update(cx, |editor, window, cx| {
                editor.set_text("v2".to_owned(), window, cx);
                editor.channel = None;
                editor.save(cx);
                assert!(editor.disconnected);
                assert!(editor.reconnecting);
                assert!(editor.auto_reconnect_used);
                assert!(editor.retry_save.is_some());
                assert_eq!(editor.status, crate::i18n::t(StatusMsg::Reconnecting));
                editor.apply(
                    RemoteEditEvent::Connected(fresh_channel, same_identity.clone()),
                    window,
                    cx,
                );
                assert!(!editor.reconnecting);
                assert!(editor.active_save.is_some(), "连上同身份后应自动发起补存");
            })
            .expect("更新窗口");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let done = window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    editor.active_save.is_none()
                })
                .expect("更新窗口");
            if done {
                break;
            }
            assert!(Instant::now() < deadline, "等待自动补存超时");
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(root.read("note.txt").as_deref(), Some(&b"v2"[..]));
        window
            .update(cx, |editor, _, _| {
                assert!(!editor.disconnected);
                assert!(!editor.auto_reconnect_used);
                assert!(editor.retry_save.is_none());
            })
            .expect("更新窗口");

        // 场景 2：自动重连后补存再次遇到断线 → 不再循环重连，停在手动按钮提示；用户再次点保存才重新发起一次。
        let (_conn3, second_channel) = rt.block_on(async {
            let conn = Arc::new(connect_trusting(addr, known_hosts.path()).await);
            let channel = Arc::new(SftpChannel::open(&conn).await.expect("开第二次重连通道"));
            (conn, channel)
        });
        window
            .update(cx, |editor, window, cx| {
                editor.set_text("v3".to_owned(), window, cx);
                editor.channel = None;
                editor.save(cx);
                assert!(editor.reconnecting);
                assert!(editor.auto_reconnect_used);
                editor.apply(
                    RemoteEditEvent::Connected(second_channel, same_identity),
                    window,
                    cx,
                );
                let save_id = editor.active_save.as_ref().expect("补存应已启动").id;
                editor.apply(
                    RemoteEditEvent::SaveFailed {
                        save_id,
                        message: "lost again".to_owned(),
                        disconnected: true,
                    },
                    window,
                    cx,
                );
                assert!(editor.disconnected);
                assert!(!editor.reconnecting, "同一次保存里第二次断线不能再自动重连");
                assert_eq!(
                    editor.status,
                    crate::i18n::t(StatusMsg::DisconnectedKeepEditing)
                );

                // 用户重新点保存：清零额度，又可以自动重连一次。
                editor.channel = None;
                editor.save(cx);
                assert!(editor.reconnecting);
                assert!(editor.auto_reconnect_used);
            })
            .expect("更新窗口");

        // 场景 3：身份不同 → 弹 server_prompt、绝不写入远端文件。
        let (_conn4, third_channel) = rt.block_on(async {
            let conn = Arc::new(connect_trusting(addr, known_hosts.path()).await);
            let channel = Arc::new(SftpChannel::open(&conn).await.expect("开第三次重连通道"));
            (conn, channel)
        });
        window
            .update(cx, |editor, window, cx| {
                editor.reconnecting = false;
                editor.set_text("wrong-server".to_owned(), window, cx);
                editor.channel = None;
                editor.save(cx);
                assert!(editor.reconnecting);
                editor.apply(
                    RemoteEditEvent::Connected(third_channel, different_identity),
                    window,
                    cx,
                );
                assert!(editor.server_prompt.is_some());
                assert!(editor.active_save.is_none());
                editor.shutdown();
            })
            .expect("更新窗口");
        // 远端文件内容不能被「身份不同」那次写入覆盖。
        assert_ne!(root.read("note.txt").as_deref(), Some(&b"wrong-server"[..]));
    }

    /// 测试用：连上假 SFTP 服务器打开 `/note.txt`，草稿放在 `drafts_dir`，等到读完。
    fn open_note_editor(
        cx: &mut ::gpui::TestAppContext,
        root: &crate::test_sftp_server::TempRoot,
        known_hosts: &crate::test_sftp_server::TempRoot,
        drafts_dir: &std::path::Path,
        host_id: i64,
    ) -> (
        ::gpui::WindowHandle<RemoteEditor>,
        std::sync::Arc<zeeterm_core::ssh::Connection>,
    ) {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use crate::ssh_backend::runtime;
        use crate::test_sftp_server::{Options, spawn};
        use crate::test_ssh_server::connect_trusting;
        use zeeterm_core::sftp::SftpChannel;

        let rt = runtime().expect("runtime");
        let (conn, channel) = rt.block_on(async {
            let addr = spawn(root.path().into(), 0, Options { posix_rename: true })
                .await
                .expect("起假 SFTP 服务器");
            let conn = Arc::new(connect_trusting(addr, known_hosts.path()).await);
            let channel = Arc::new(SftpChannel::open(&conn).await.expect("开 SFTP 通道"));
            (conn, channel)
        });
        let draft_root = drafts_dir.to_path_buf();
        let window = cx.add_window(|window, cx| {
            let mut editor = RemoteEditor::new(
                window,
                cx,
                OpenSpec {
                    host_id,
                    host_label: "web-1".to_owned(),
                    path: "/note.txt".to_owned(),
                    source: ChannelSource::Ready(channel),
                },
                false,
            );
            editor.suppress_dial = true;
            editor.data_dir = draft_root.clone();
            editor.draft_path = draft_file_in(&draft_root, host_id, "/note.txt");
            editor
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (phase, status) = window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    (editor.phase, editor.status.clone())
                })
                .expect("更新窗口");
            if phase == Phase::Ready {
                break;
            }
            assert_ne!(phase, Phase::Failed, "加载失败：{status}");
            assert!(Instant::now() < deadline, "等待文件加载超时：{status}");
            std::thread::sleep(Duration::from_millis(15));
        }
        (window, conn)
    }

    /// 目录下（递归）有没有哪个文件里能直接看到 `needle` 的明文。
    fn plaintext_anywhere(dir: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
        let mut hits = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if std::fs::read(&path).is_ok_and(|bytes| {
                    bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes())
                }) {
                    hits.push(path);
                }
            }
        }
        hits
    }

    /// U79 D3：提示条里还有旧草稿时接着打字：旧草稿加密另存（不导出明文），下次打开同一个文件还能找回；
    /// 内容没变时自动保存不再反复写盘。
    #[::gpui::test]
    fn typing_over_a_pending_draft_keeps_it_encrypted_and_recoverable(
        cx: &mut ::gpui::TestAppContext,
    ) {
        use std::time::Duration;

        use super::drafts::{EditDraft, write_draft};
        use crate::settings_store::AppSettings;
        use crate::test_sftp_server::TempRoot;

        const OLD: &str = "old-draft-secret-0451";
        const TYPED: &str = "typed-text-secret-0452";
        const HOST: i64 = 999_002;

        let root = TempRoot::new("u79-d3-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u79-d3-kh");
        let drafts = TempRoot::new("u79-d3-drafts");
        let main_draft = draft_file_in(drafts.path(), HOST, "/note.txt");
        write_draft(
            &main_draft,
            &EditDraft {
                path: "/note.txt".to_owned(),
                host_id: Some(HOST),
                base_version: 0,
                text: OLD.to_owned(),
                saved_at_unix: 1_700_000_000,
                revision: 0,
                server: None,
            },
        )
        .expect("预置旧草稿");

        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let (window, _conn) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        window
            .update(cx, |editor, window, cx| {
                assert!(editor.draft.is_some(), "旧草稿要出现在提示条里");
                editor.set_text(TYPED.to_owned(), window, cx);
            })
            .expect("更新窗口");
        // 模拟 2 秒一次的自动保存节拍，中间让写线程和后台导出都有时间跑完。
        for _ in 0..6 {
            window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    editor.autosave_draft(false, cx);
                    let _ = editor.drafts.flush(Duration::from_secs(3));
                })
                .expect("更新窗口");
            std::thread::sleep(Duration::from_millis(150));
        }
        let recovered = drafts.path().join("edit-recovered");
        let exported: Vec<_> = std::fs::read_dir(&recovered)
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(exported.is_empty(), "不问用户就导出了明文：{exported:?}");
        assert!(
            plaintext_anywhere(drafts.path(), OLD).is_empty(),
            "旧草稿以明文落盘"
        );
        assert!(
            plaintext_anywhere(drafts.path(), TYPED).is_empty(),
            "新草稿以明文落盘"
        );

        // 内容没变：再跑几轮自动保存，草稿文件一个字节都不变（不重复写盘）。
        let before = std::fs::read(&main_draft).expect("新草稿已写出");
        for _ in 0..5 {
            window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    editor.autosave_draft(false, cx);
                    let _ = editor.drafts.flush(Duration::from_secs(3));
                })
                .expect("更新窗口");
        }
        assert_eq!(
            std::fs::read(&main_draft).expect("草稿"),
            before,
            "内容没变时不应再写盘"
        );
        window
            .update(cx, |editor, _, _| editor.shutdown())
            .expect("更新窗口");

        // 再打开同一个文件：先看到最新的草稿，丢弃之后还能看到被另存的旧草稿。
        let (again, _conn2) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        again
            .update(cx, |editor, _, cx| {
                let first = editor
                    .draft
                    .as_ref()
                    .expect("最新草稿")
                    .draft()
                    .text
                    .clone();
                assert_eq!(first, TYPED);
                editor.discard_draft(cx);
                let next = editor
                    .draft
                    .as_ref()
                    .expect("被另存的旧草稿还能找回")
                    .draft()
                    .text
                    .clone();
                assert_eq!(next, OLD);
                editor.shutdown();
            })
            .expect("更新窗口");
    }

    /// U79 D3：旧草稿另存失败时绝不覆盖原草稿，提示用户并在恢复后重试成功。
    #[::gpui::test]
    fn failed_preserve_never_overwrites_original_draft_and_retries(
        cx: &mut ::gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        use super::drafts::{
            Dpapi, DraftCipher, DraftWriter, EditDraft, list_kept, read_draft, write_draft,
        };
        use crate::settings_store::AppSettings;
        use crate::test_sftp_server::TempRoot;

        struct SwitchCipher(Arc<AtomicBool>);
        impl DraftCipher for SwitchCipher {
            fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
                if self.0.load(Ordering::SeqCst) {
                    Err("模拟加密失败".to_owned())
                } else {
                    Dpapi.seal(plain)
                }
            }
            fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
                Dpapi.open(sealed)
            }
        }

        const HOST: i64 = 999_003;
        let root = TempRoot::new("u79-d3-preserve-fail-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u79-d3-preserve-fail-kh");
        let drafts = TempRoot::new("u79-d3-preserve-fail-drafts");
        let main_draft = draft_file_in(drafts.path(), HOST, "/note.txt");
        write_draft(
            &main_draft,
            &EditDraft {
                path: "/note.txt".to_owned(),
                host_id: Some(HOST),
                base_version: 0,
                text: "precious-old-draft".to_owned(),
                saved_at_unix: 1_700_000_000,
                revision: 0,
                server: None,
            },
        )
        .expect("预置旧草稿");

        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let fail_seal = Arc::new(AtomicBool::new(true));
        let (window, _conn) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        window
            .update(cx, |editor, window, cx| {
                editor.drafts = DraftWriter::spawn_with(Arc::new(SwitchCipher(fail_seal.clone())));
                editor.set_text("new-typed-draft".to_owned(), window, cx);
                editor.autosave_draft(false, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                editor.poll_events(window, cx);
                assert!(
                    !editor.draft_preserved,
                    "另存失败后 draft_preserved 必须仍为 false"
                );
                assert!(
                    editor
                        .status
                        .contains(crate::i18n::t(StatusMsg::DraftKeepFailedPrefix)),
                    "应提示用户旧草稿没另存成：{}",
                    editor.status
                );
            })
            .expect("更新窗口");
        assert_eq!(
            read_draft(&main_draft, HOST, "/note.txt")
                .expect("读主草稿")
                .map(|d| d.text),
            Some("precious-old-draft".to_owned()),
            "另存失败时原草稿必须原封不动"
        );

        // 恢复加密后再走自动保存节拍：旧草稿加密另存成功，随后新草稿才写进主草稿。
        fail_seal.store(false, Ordering::SeqCst);
        for _ in 0..4 {
            window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    editor.autosave_draft(false, cx);
                    let _ = editor.drafts.flush(Duration::from_secs(3));
                })
                .expect("更新窗口");
        }
        assert_eq!(
            read_draft(&main_draft, HOST, "/note.txt")
                .expect("读主草稿")
                .map(|d| d.text),
            Some("new-typed-draft".to_owned()),
            "重试另存成功后新草稿应落盘"
        );
        assert_eq!(list_kept(&main_draft).len(), 1, "旧草稿应被加密保留了一份");
        window
            .update(cx, |editor, _, _| editor.shutdown())
            .expect("更新窗口");
    }

    /// U79 D3：静置一分钟（30 次 2 秒节拍）只写一次；写失败的会继续重试直到成功；没改动的文件只删一次。
    #[::gpui::test]
    fn idle_editor_writes_only_once_over_one_minute(cx: &mut ::gpui::TestAppContext) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;

        use super::drafts::{Dpapi, DraftCipher, DraftWriter};
        use crate::settings_store::AppSettings;
        use crate::test_sftp_server::TempRoot;

        struct CountingCipher {
            seals: Arc<AtomicUsize>,
            fail: Arc<AtomicBool>,
        }
        impl DraftCipher for CountingCipher {
            fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
                self.seals.fetch_add(1, Ordering::SeqCst);
                if self.fail.load(Ordering::SeqCst) {
                    Err("磁盘暂不可用".to_owned())
                } else {
                    Dpapi.seal(plain)
                }
            }
            fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
                Dpapi.open(sealed)
            }
        }

        const HOST: i64 = 999_004;
        let root = TempRoot::new("u79-d3-idle-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u79-d3-idle-kh");
        let drafts = TempRoot::new("u79-d3-idle-drafts");

        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let seals = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let (window, _conn) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        window
            .update(cx, |editor, window, cx| {
                editor.drafts = DraftWriter::spawn_with(Arc::new(CountingCipher {
                    seals: seals.clone(),
                    fail: fail.clone(),
                }));
                // 干净文件静置 30 拍（1 分钟）：一次都不写。
                for _ in 0..30 {
                    editor.autosave_draft(false, cx);
                    editor.poll_events(window, cx);
                }
                assert!(editor.draft_absent);
                assert_eq!(seals.load(Ordering::SeqCst), 0);

                // 改一次内容，静置 30 拍（1 分钟）：只写一次。
                editor.set_text("edited-once".to_owned(), window, cx);
                for _ in 0..30 {
                    editor.autosave_draft(false, cx);
                    let _ = editor.drafts.flush(Duration::from_secs(3));
                    editor.poll_events(window, cx);
                }
                assert_eq!(
                    seals.load(Ordering::SeqCst),
                    1,
                    "静置一分钟（30 次 2 秒节拍）只应写一次"
                );

                // 再改一次，第一次写失败，下一拍必须继续重试；成功后不再重复写。
                fail.store(true, Ordering::SeqCst);
                editor.set_text("edited-twice".to_owned(), window, cx);
                editor.autosave_draft(false, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                editor.poll_events(window, cx);
                assert_eq!(seals.load(Ordering::SeqCst), 2);
                assert!(
                    editor
                        .last_saved_draft
                        .as_ref()
                        .is_none_or(|stamp| stamp.revision != editor.revision)
                );

                fail.store(false, Ordering::SeqCst);
                for _ in 0..10 {
                    editor.autosave_draft(false, cx);
                    let _ = editor.drafts.flush(Duration::from_secs(3));
                    editor.poll_events(window, cx);
                }
                assert_eq!(seals.load(Ordering::SeqCst), 3, "失败重试成功后不再重复写");
                editor.shutdown();
            })
            .expect("更新窗口");
    }

    /// U79 F1：保存期间打字生成的草稿，保存成功后必须按新远端版本重写；
    /// 即使旧版本的写入回报晚于保存完成才到，也不能挡住重写；重写完成后静置仍只写一次。
    #[::gpui::test]
    fn draft_written_during_a_save_is_rebased_after_it(cx: &mut ::gpui::TestAppContext) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        use super::drafts::{Dpapi, DraftCipher, DraftWriter, read_draft};
        use crate::settings_store::AppSettings;
        use crate::test_sftp_server::TempRoot;

        struct CountCipher(Arc<AtomicUsize>);
        impl DraftCipher for CountCipher {
            fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Dpapi.seal(plain)
            }
            fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
                Dpapi.open(sealed)
            }
        }

        const HOST: i64 = 999_079;
        let root = TempRoot::new("u79-f1-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u79-f1-kh");
        let drafts = TempRoot::new("u79-f1-drafts");
        let main_draft = draft_file_in(drafts.path(), HOST, "/note.txt");
        let seals = Arc::new(AtomicUsize::new(0));
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let (window, _conn) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        let before = window
            .update(cx, |editor, window, cx| {
                editor.drafts = DraftWriter::spawn_with(Arc::new(CountCipher(seals.clone())));
                editor.set_text("saved-text-longer".to_owned(), window, cx);
                editor.save(cx);
                assert!(editor.active_save.is_some(), "{}", editor.status);
                editor.set_text("typed-while-saving".to_owned(), window, cx);
                // 故意不 poll_events，让旧版本的写入回报晚于保存完成才被消费。
                editor.autosave_draft(false, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                editor.version.unwrap().0
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let saving = window
                .update(cx, |editor, window, cx| {
                    editor.poll_events(window, cx);
                    editor.active_save.is_some()
                })
                .unwrap();
            if !saving {
                break;
            }
            assert!(Instant::now() < deadline, "save timeout");
            std::thread::sleep(Duration::from_millis(20));
        }
        // 保存完成后跑多拍自动保存：按新版本重写一次后静置不再重复写。
        for _ in 0..10 {
            window
                .update(cx, |editor, window, cx| {
                    editor.autosave_draft(false, cx);
                    let _ = editor.drafts.flush(Duration::from_secs(3));
                    editor.poll_events(window, cx);
                })
                .unwrap();
        }
        let after = window
            .update(cx, |e, _, _| {
                let v = (e.version.unwrap().0, e.status.clone());
                e.shutdown();
                v
            })
            .unwrap();
        assert_ne!(before, after.0, "save must change version: {}", after.1);
        let draft = read_draft(&main_draft, HOST, "/note.txt")
            .expect("draft")
            .expect("some draft");
        assert_eq!(draft.text, "typed-while-saving");
        assert_eq!(
            draft.base_version, after.0,
            "草稿版本应更新为保存后的新版本（旧版本 {before}）"
        );
        assert_eq!(
            seals.load(Ordering::SeqCst),
            2,
            "保存前写 1 次 + 保存后按新版本重写 1 次，之后静置不再写"
        );
    }

    /// U79 F2：恢复加密保留的旧草稿时，主草稿写失败必须保住保留文件；写成功后才删掉保留文件。
    #[::gpui::test]
    fn restoring_a_kept_draft_survives_a_failing_write_and_deletes_after_success(
        cx: &mut ::gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        use super::drafts::{
            Dpapi, DraftCipher, DraftWriter, EditDraft, list_kept, read_draft, write_kept_with,
        };
        use crate::settings_store::AppSettings;
        use crate::test_sftp_server::TempRoot;

        struct ToggleSeal(Arc<AtomicBool>);
        impl DraftCipher for ToggleSeal {
            fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
                if self.0.load(Ordering::SeqCst) {
                    Err("no".to_owned())
                } else {
                    Dpapi.seal(plain)
                }
            }
            fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
                Dpapi.open(sealed)
            }
        }

        const HOST: i64 = 999_080;
        let root = TempRoot::new("u79-f2-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u79-f2-kh");
        let drafts = TempRoot::new("u79-f2-drafts");
        let main_draft = draft_file_in(drafts.path(), HOST, "/note.txt");
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let (first, _c1) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        let version = first
            .update(cx, |e, _, _| {
                let v = e.version.unwrap().0;
                e.shutdown();
                v
            })
            .unwrap();
        write_kept_with(
            &Dpapi,
            &main_draft,
            &EditDraft {
                path: "/note.txt".to_owned(),
                host_id: Some(HOST),
                base_version: version,
                text: "KEPT".to_owned(),
                saved_at_unix: 1_700_000_000,
                revision: 0,
                server: None,
            },
        )
        .expect("kept");
        let fail = Arc::new(AtomicBool::new(true));
        let (window, _c2) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        window
            .update(cx, |editor, window, cx| {
                editor.drafts = DraftWriter::spawn_with(Arc::new(ToggleSeal(fail.clone())));
                editor.restore_draft(window, cx);
                assert_eq!(editor.editor.read(cx).value().to_string(), "KEPT");
                let _ = editor.drafts.flush(Duration::from_secs(3));
                editor.poll_events(window, cx);
            })
            .unwrap();
        assert!(
            !main_draft.exists() && list_kept(&main_draft).len() == 1,
            "主草稿写失败时，保留文件必须还在磁盘上"
        );

        // 写恢复正常后：下一拍写进主草稿并确认成功，保留文件才被删掉。
        fail.store(false, Ordering::SeqCst);
        window
            .update(cx, |editor, window, cx| {
                editor.autosave_draft(false, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                editor.poll_events(window, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                editor.shutdown();
            })
            .unwrap();
        assert_eq!(
            read_draft(&main_draft, HOST, "/note.txt")
                .expect("read")
                .map(|d| d.text),
            Some("KEPT".to_owned())
        );
        assert!(
            list_kept(&main_draft).is_empty(),
            "新主草稿确认写成功后，保留文件应已清理"
        );
    }

    /// U79 F2：旧草稿另存回报晚于用户点「丢弃」，提示条已切到另一份保留草稿时，
    /// 迟到的回报不能改写当前提示条来源，顺手清掉多余的另存文件，再次丢弃删的是正在显示的那份。
    #[::gpui::test]
    fn a_late_preserve_outcome_after_discard_keeps_the_next_kept_draft_target_intact(
        cx: &mut ::gpui::TestAppContext,
    ) {
        use std::time::Duration;

        use super::drafts::{Dpapi, EditDraft, list_kept, write_draft, write_kept_with};
        use crate::settings_store::AppSettings;
        use crate::test_sftp_server::TempRoot;

        const HOST: i64 = 999_081;
        let root = TempRoot::new("u79-f2-late-root");
        root.write("note.txt", b"v1");
        let known_hosts = TempRoot::new("u79-f2-late-kh");
        let drafts = TempRoot::new("u79-f2-late-drafts");
        let main_draft = draft_file_in(drafts.path(), HOST, "/note.txt");
        cx.update(|cx| {
            gpui_kit::init(cx);
            AppSettings::init_for_test(cx);
        });
        let (first, _c1) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        let version = first
            .update(cx, |e, _, _| {
                let v = e.version.unwrap().0;
                e.shutdown();
                v
            })
            .unwrap();
        let older_kept = write_kept_with(
            &Dpapi,
            &main_draft,
            &EditDraft {
                path: "/note.txt".to_owned(),
                host_id: Some(HOST),
                base_version: version,
                text: "OLDER-KEPT".to_owned(),
                saved_at_unix: 1_700_000_000,
                revision: 0,
                server: None,
            },
        )
        .expect("older kept");
        write_draft(
            &main_draft,
            &EditDraft {
                path: "/note.txt".to_owned(),
                host_id: Some(HOST),
                base_version: version,
                text: "MAIN-OLD".to_owned(),
                saved_at_unix: 1_700_000_010,
                revision: 0,
                server: None,
            },
        )
        .expect("main draft");

        let (window, _c2) = open_note_editor(cx, &root, &known_hosts, drafts.path(), HOST);
        window
            .update(cx, |editor, window, cx| {
                // 先打字触发主草稿另存，但不 poll_events，让 Preserved 成功回报先排在通道里。
                editor.set_text("TYPED".to_owned(), window, cx);
                editor.autosave_draft(false, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                // 在回报到达前用户点丢弃主草稿：提示条切到 OLDER-KEPT。
                editor.discard_draft(cx);
                assert_eq!(
                    editor.draft.as_ref().map(|n| n.draft().text.as_str()),
                    Some("OLDER-KEPT")
                );
                assert_eq!(editor.draft_source.as_ref(), Some(&older_kept));

                // 迟到的 Preserved 回报到达：不能把 draft_source 顶掉，多余另存出的文件应被删掉。
                editor.poll_events(window, cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                assert_eq!(
                    editor.draft_source.as_ref(),
                    Some(&older_kept),
                    "迟到回报绝不能改写正在显示的保留草稿路径"
                );
                assert_eq!(list_kept(&main_draft), vec![older_kept.clone()]);

                // 再次点丢弃：删掉的是正在显示的 OLDER-KEPT。
                editor.discard_draft(cx);
                let _ = editor.drafts.flush(Duration::from_secs(3));
                assert!(list_kept(&main_draft).is_empty());
                editor.shutdown();
            })
            .unwrap();
    }
}
