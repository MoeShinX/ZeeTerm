//! 右键菜单的内容和禁用规则（0.2.14 `state/sftpMenu.ts`）。
//!
//! 菜单长什么样由 [`build_menu`] 按“哪一栏、点在文件 / 文件夹 / 空白处、选了几项、
//! 服务器上有什么工具”算出来；界面（`view` 里的 `PopupMenu`）只负责画，所以每种情形都
//! 可以直接单元测试。不支持的项不隐藏，置灰并写明原因（悬停不到的地方就把原因写在项的右边）。

use zeeterm_core::sftp::archive::{ArchiveCaps, ArchiveFormat, extract_folder_name};
use zeeterm_core::sftp::transfer::{Direction, TransferState};

use super::model::{Entry, EntryKind, TargetKind};
use crate::i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Local,
    Remote,
}

/// 内置编辑器能打开的文件大小上限（和后端 `MAX_EDIT_BYTES` 一致：5 MB）。
pub(super) const EDIT_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// 菜单项的动作名（`SftpDemo::run_menu_action` 按它分派）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuAction {
    Open,
    OpenInTerminal,
    EditBuiltin,
    Transfer,
    TransferToRight,
    TransferToLeft,
    DirectTransferToRight,
    DirectTransferToLeft,
    DownloadTo,
    Copy,
    Paste,
    DirectPaste,
    CopyPath,
    Rename,
    /// 同一侧内移动到别的文件夹（V2-U23）；跨侧是上传 / 下载。
    MoveTo,
    Delete,
    Mkdir,
    Create,
    UploadFiles,
    UploadFolders,
    Permissions,
    Refresh,
    Reconnect,
    Properties,
    CompressTarGz,
    CompressZip,
    ExtractFolder,
    ExtractHere,
    TransferRetry,
    TransferPause,
    TransferResume,
    TransferCancel,
    TransferOpenFolder,
    TransferRemove,
    TransferSwitchToRelay,
    TransferAbandonTracking,
}

impl MenuAction {
    /// 菜单项的图标（V2-U14：每一项都有）；上传 / 下载按在哪一栏区分。
    pub(super) fn icon(self, side: Side) -> gpui_kit::component::Icon {
        use crate::icons::Ico;
        use gpui_kit::component::IconName;
        match self {
            Self::Open => Ico::FolderOpen.into(),
            Self::OpenInTerminal => Ico::Terminal.into(),
            Self::EditBuiltin => Ico::SquarePen.into(),
            Self::Transfer => match side {
                Side::Remote => Ico::Download.into(),
                Side::Local => Ico::Upload.into(),
            },
            Self::TransferToRight => IconName::ArrowRight.into(),
            Self::TransferToLeft => IconName::ArrowLeft.into(),
            Self::DirectTransferToRight => Ico::ArrowRightToLine.into(),
            Self::DirectTransferToLeft => Ico::ArrowLeftToLine.into(),
            Self::DownloadTo => Ico::Download.into(),
            Self::Copy | Self::CopyPath => IconName::Copy.into(),
            Self::Paste => Ico::ClipboardPaste.into(),
            Self::DirectPaste => Ico::Zap.into(),
            Self::Rename => Ico::Pencil.into(),
            Self::MoveTo => Ico::FolderInput.into(),
            Self::Delete => Ico::Trash.into(),
            Self::Mkdir => Ico::FolderPlus.into(),
            Self::Create => Ico::FilePlus.into(),
            Self::UploadFiles => Ico::FileText.into(),
            Self::UploadFolders => Ico::FolderOpen.into(),
            Self::Permissions => Ico::ShieldCheck.into(),
            Self::Refresh => IconName::RefreshCw.into(),
            Self::Reconnect => Ico::RotateCcw.into(),
            Self::Properties => IconName::Info.into(),
            Self::CompressTarGz | Self::CompressZip => Ico::FileArchive.into(),
            Self::ExtractFolder | Self::ExtractHere => Ico::PackageOpen.into(),
            Self::TransferRetry => Ico::RotateCcw.into(),
            Self::TransferPause => IconName::Pause.into(),
            Self::TransferResume => IconName::Play.into(),
            Self::TransferCancel => IconName::CircleX.into(),
            Self::TransferOpenFolder => Ico::FolderOpen.into(),
            Self::TransferRemove => IconName::Close.into(),
            Self::TransferSwitchToRelay => Ico::ArrowLeftRight.into(),
            Self::TransferAbandonTracking => Ico::Unplug.into(),
        }
    }
}

/// 子菜单行的图标（按名字区分「新建」「上传」「压缩为」）。
pub(super) fn submenu_icon(label: &str) -> gpui_kit::component::Icon {
    use crate::icons::Ico;
    if label == t(super::SftpMsg::MenuCompressAs) {
        Ico::FileArchive.into()
    } else if label == t(super::SftpMsg::MenuUpload) {
        Ico::Upload.into()
    } else {
        gpui_kit::component::IconName::Plus.into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MenuNode {
    Item {
        action: MenuAction,
        label: String,
        shortcut: Option<&'static str>,
        /// 启用时显示在右侧的辅助说明（如「传到右侧」的目标主机与目录）。
        hint: Option<String>,
        /// `Some` = 置灰，值是原因。
        reason: Option<String>,
    },
    Submenu {
        label: &'static str,
        reason: Option<String>,
        children: Vec<MenuNode>,
    },
    Separator,
}

impl MenuNode {
    #[cfg(test)]
    pub(super) fn disabled(&self) -> bool {
        match self {
            Self::Item { reason, .. } | Self::Submenu { reason, .. } => reason.is_some(),
            Self::Separator => false,
        }
    }

    #[cfg(test)]
    fn label(&self) -> &str {
        match self {
            Self::Item { label, .. } => label,
            Self::Submenu { label, .. } => label,
            Self::Separator => "",
        }
    }
}

/// 哪些功能已经接上了（没接的先置灰写明原因）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MenuFeatures {
    pub(super) builtin_editor: bool,
    pub(super) clipboard: bool,
    pub(super) properties: bool,
}

/// 远端压缩 / 解压的能力：第一次右键时还在探测服务器上有没有 tar / zip / unzip。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArchiveMenuState {
    Pending,
    Ready(ArchiveCaps),
}

pub(super) fn archive_pending_reason() -> &'static str {
    t(super::SftpMsg::MenuArchivePending)
}
pub(super) fn not_utf8_reason() -> &'static str {
    t(super::SftpMsg::MenuNotUtf8)
}
fn feature_pending() -> &'static str {
    t(super::SftpMsg::MenuFeaturePending)
}

/// 远端栏当前的连接状态：决定空白处右键「重新连接」能否点击。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectionState {
    Connected,
    Connecting,
    Down,
}

/// 双服务器模式下，对面那一栏的目标信息（供右键「传到右侧 / 传到左侧」显示目标主机与目录）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PeerTransferMenu {
    pub(super) to_right: bool,
    pub(super) target_host: String,
    pub(super) target_dir: String,
    pub(super) target_ready: bool,
    pub(super) source_ready: bool,
    pub(super) same_server: bool,
}

#[derive(Debug, Clone)]
pub(super) struct MenuContext {
    pub(super) side: Side,
    /// `true`：点在空白处（`entries` 是空的）。
    pub(super) blank: bool,
    pub(super) entries: Vec<Entry>,
    /// 这一栏当前目录；Windows 本地的空字符串 = “此电脑”（盘符列表）。
    pub(super) current_dir: String,
    /// 剪贴板里有几项、来自哪一边；没有就是 `None`。
    pub(super) clipboard: Option<(Side, usize)>,
    pub(super) features: MenuFeatures,
    pub(super) archive: Option<ArchiveMenuState>,
    /// 远端栏的连接状态（本地栏恒为 `Connected`）。
    pub(super) connection: ConnectionState,
    /// 对应终端不可用时的原因（仅远端有效：`None` = 已连接，可点「在终端中打开」）。
    pub(super) terminal_unavailable_reason: Option<String>,
    /// 双服务器模式下的对侧服务器信息；单服务器或本地栏为 `None`。
    pub(super) peer_transfer: Option<PeerTransferMenu>,
    /// 左栏不是本地（而是另一台服务器）时，不提供「下载到本地」，只提供「下载到…」。
    pub(super) hide_local_download: bool,
    /// 应用内剪贴板的直传元信息（U80：判断剪贴板是否来自另一台已连接的服务器）。
    pub(super) direct_clipboard: Option<super::direct_ui::DirectClipMenuInfo>,
    /// 当前远端栏的 `server_key`（`user@host:port`）。
    pub(super) current_server_key: Option<String>,
    /// 当前文件视图的 `view_id`。
    pub(super) this_view_id: u64,
}

fn item(
    action: MenuAction,
    label: &str,
    reason: Option<String>,
    shortcut: Option<&'static str>,
) -> MenuNode {
    MenuNode::Item {
        action,
        label: label.to_owned(),
        shortcut,
        hint: None,
        reason,
    }
}

fn item_with_hint(
    action: MenuAction,
    label: &str,
    hint: Option<String>,
    reason: Option<String>,
) -> MenuNode {
    MenuNode::Item {
        action,
        label: label.to_owned(),
        shortcut: None,
        hint,
        reason,
    }
}

/// 去掉开头、结尾和连续的分隔线（某一组全被省略时不留空线）。
pub(super) fn tidy_separators(nodes: Vec<MenuNode>) -> Vec<MenuNode> {
    let mut out: Vec<MenuNode> = Vec::new();
    for node in nodes {
        if node == MenuNode::Separator && out.last().is_none_or(|last| *last == MenuNode::Separator)
        {
            continue;
        }
        out.push(node);
    }
    while out.last() == Some(&MenuNode::Separator) {
        out.pop();
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    One,
    Some,
}

/// 为什么不能对这些条目做某类操作；`None` = 可以。
fn selection_reason(entries: &[Entry], need: Need, forbid_drives: bool) -> Option<String> {
    if entries.is_empty() {
        return Some(t(super::SftpMsg::MenuSelectOne).to_owned());
    }
    if need == Need::One && entries.len() != 1 {
        return Some(t(super::SftpMsg::MenuSingleOnly).to_owned());
    }
    if entries.iter().any(|e| !e.name_is_utf8) {
        return Some(not_utf8_reason().to_owned());
    }
    if forbid_drives && entries.iter().any(Entry::is_drive) {
        return Some(t(super::SftpMsg::MenuDriveNotAllowed).to_owned());
    }
    None
}

/// 编辑类动作（内置编辑器）为什么不可用；`None` = 可以。
fn edit_reason(entries: &[Entry]) -> Option<String> {
    if entries.is_empty() {
        return Some(t(super::SftpMsg::MenuSelectFile).to_owned());
    }
    if entries.len() != 1 {
        return Some(t(super::SftpMsg::MenuEditSingle).to_owned());
    }
    let entry = &entries[0];
    if !entry.name_is_utf8 {
        return Some(not_utf8_reason().to_owned());
    }
    if entry.is_enterable() || entry.target_kind == Some(TargetKind::Dir) {
        return Some(if entry.is_drive() {
            t(super::SftpMsg::MenuDriveEdit).to_owned()
        } else {
            t(super::SftpMsg::MenuFolderEdit).to_owned()
        });
    }
    if entry.kind == EntryKind::Other {
        return Some(t(super::SftpMsg::MenuSpecialEdit).to_owned());
    }
    if entry.size.is_some_and(|size| size > EDIT_MAX_BYTES) {
        return Some(format!(
            "{}{}{}",
            t(super::SftpMsg::MenuFileTooBigPrefix),
            EDIT_MAX_BYTES / 1024 / 1024,
            t(super::SftpMsg::MenuFileTooBigSuffix)
        ));
    }
    None
}

/// 粘贴为什么不可用；`None` = 可以。
pub(super) fn paste_reason(context: &MenuContext) -> Option<String> {
    if !context.features.clipboard {
        return Some(feature_pending().to_owned());
    }
    match context.clipboard {
        None | Some((_, 0)) => Some(t(super::SftpMsg::MenuClipboardEmpty).to_owned()),
        Some((side, _)) if side != context.side => {
            Some(t(super::SftpMsg::MenuCrossSidePaste).to_owned())
        }
        _ if context.current_dir.is_empty() => Some(dir_missing(context.side)),
        _ => None,
    }
}

pub(super) const fn direct_paste_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd+Shift+V"
    } else {
        "Ctrl+Shift+V"
    }
}

/// 「直传粘贴」为什么不可用；`None` = 可以（P4 第 1 条：只有剪贴板里的内容来自另一台服务器时才可用，否则变灰并说明原因）。
pub(super) fn direct_paste_reason(context: &MenuContext) -> Option<String> {
    use super::direct_ui::DirectUiMsg;
    if context.side != Side::Remote {
        return Some(t(DirectUiMsg::MenuReasonRemoteOnly).to_owned());
    }
    if !context.features.clipboard {
        return Some(feature_pending().to_owned());
    }
    match context.connection {
        ConnectionState::Connecting => return Some(t(super::SftpMsg::MenuConnecting).to_owned()),
        ConnectionState::Down => return Some(t(super::SftpMsg::MenuNotConnected).to_owned()),
        ConnectionState::Connected => {}
    }
    if context.current_dir.is_empty() {
        return Some(dir_missing(Side::Remote));
    }
    let info = match (&context.direct_clipboard, context.clipboard) {
        (Some(info), _) if info.count > 0 => info,
        (_, None | Some((_, 0))) | (Some(_), _) => {
            return Some(t(super::SftpMsg::MenuClipboardEmpty).to_owned());
        }
        (None, Some((Side::Local, _))) => {
            return Some(t(DirectUiMsg::MenuReasonLocalClipboard).to_owned());
        }
        (None, Some((Side::Remote, _))) => {
            return Some(t(super::SftpMsg::MenuClipboardEmpty).to_owned());
        }
    };
    if info.side != Side::Remote {
        return Some(t(DirectUiMsg::MenuReasonLocalClipboard).to_owned());
    }
    let same_server = match (&info.server_key, &context.current_server_key) {
        (Some(src), Some(dst)) => src == dst,
        _ => context.this_view_id != 0 && info.view_id == context.this_view_id,
    };
    if same_server {
        return Some(t(DirectUiMsg::MenuReasonSameServerPaste).to_owned());
    }
    if !info.source_connected {
        return Some(t(DirectUiMsg::MenuReasonSourceDisconnected).to_owned());
    }
    None
}

fn dir_missing(side: Side) -> String {
    match side {
        Side::Local => t(super::SftpMsg::MenuEnterFolder),
        Side::Remote => t(super::SftpMsg::MenuEnterDir),
    }
    .to_owned()
}

/// 当前目录能不能新建东西（远端没进任何目录、Windows 本地在“此电脑”时不行）。
fn dir_reason(context: &MenuContext) -> Option<String> {
    context
        .current_dir
        .is_empty()
        .then(|| dir_missing(context.side))
}

/// 解压这种格式服务器上要有什么命令；缺了返回原因。
pub(super) fn extract_tool_reason(format: ArchiveFormat, caps: &ArchiveCaps) -> Option<String> {
    if format.is_zip() {
        (!caps.unzip).then(|| t(super::SftpMsg::MenuNoUnzip).to_owned())
    } else {
        (!caps.tar).then(|| t(super::SftpMsg::MenuNoTar).to_owned())
    }
}

/// 压缩成这种格式服务器上要有什么命令。
pub(super) fn compress_tool_reason(zip: bool, caps: &ArchiveCaps) -> Option<String> {
    if zip {
        (!caps.zip).then(|| t(super::SftpMsg::MenuNoZip).to_owned())
    } else {
        (!caps.tar).then(|| t(super::SftpMsg::MenuNoTar).to_owned())
    }
}

/// 是不是能解压的条目：文件（或指向文件的链接）、名字合法、后缀认得。
pub(super) fn is_extractable(entry: &Entry) -> bool {
    entry.name_is_utf8 && entry.is_file_like() && ArchiveFormat::detect(&entry.name).is_some()
}

/// 压缩 / 解压那一组（只有远端、点在条目上才有）：压缩包上先给「解压到「同名文件夹」」
/// 「解压到当前目录」，然后是「压缩为」子菜单。服务器上缺命令的项置灰并写明原因；
/// 登录 shell 不是 POSIX 整组不显示。
fn archive_nodes(context: &MenuContext) -> Vec<MenuNode> {
    let (Side::Remote, Some(state)) = (context.side, context.archive) else {
        return Vec::new();
    };
    let caps = match state {
        ArchiveMenuState::Pending => None,
        ArchiveMenuState::Ready(caps) if !caps.posix => return Vec::new(),
        ArchiveMenuState::Ready(caps) => Some(caps),
    };
    let pending = || Some(archive_pending_reason().to_owned());
    let mut nodes = Vec::new();

    if context.entries.len() == 1 && is_extractable(&context.entries[0]) {
        let name = &context.entries[0].name;
        if let Some(format) = ArchiveFormat::detect(name) {
            let reason = match &caps {
                Some(caps) => extract_tool_reason(format, caps),
                None => pending(),
            };
            if let Some(folder) = extract_folder_name(name) {
                nodes.push(item(
                    MenuAction::ExtractFolder,
                    &format!(
                        "{}{folder}{}",
                        t(super::SftpMsg::MenuExtractToPrefix),
                        t(super::SftpMsg::MenuExtractToSuffix)
                    ),
                    reason.clone(),
                    None,
                ));
            }
            nodes.push(item(
                MenuAction::ExtractHere,
                t(super::SftpMsg::MenuExtractHere),
                reason,
                None,
            ));
        }
    }

    let selection = selection_reason(&context.entries, Need::Some, true);
    let submenu_reason =
        selection.or_else(|| caps.is_none().then(|| archive_pending_reason().to_owned()));
    let child = |action, label: &str, zip: bool| {
        let reason = match &caps {
            Some(caps) => compress_tool_reason(zip, caps),
            None => submenu_reason.clone(),
        };
        item(action, label, reason, None)
    };
    nodes.push(MenuNode::Submenu {
        label: t(super::SftpMsg::MenuCompressAs),
        reason: submenu_reason.clone(),
        children: vec![
            child(MenuAction::CompressTarGz, ".tar.gz", false),
            child(MenuAction::CompressZip, ".zip", true),
        ],
    });
    nodes
}

/// 按上下文算出完整菜单。
pub(super) fn build_menu(context: &MenuContext) -> Vec<MenuNode> {
    let entries = &context.entries;
    let is_remote = context.side == Side::Remote;
    let new_dir_reason = dir_reason(context);

    let new_menu = MenuNode::Submenu {
        label: t(super::SftpMsg::MenuNew),
        reason: new_dir_reason.clone(),
        children: vec![
            item(
                MenuAction::Mkdir,
                t(super::SftpMsg::MenuFolder),
                new_dir_reason.clone(),
                None,
            ),
            item(
                MenuAction::Create,
                t(super::SftpMsg::MenuFile),
                new_dir_reason.clone(),
                None,
            ),
        ],
    };
    let paste = item(
        MenuAction::Paste,
        t(super::SftpMsg::MenuPaste),
        paste_reason(context),
        Some("Ctrl+V"),
    );
    let direct_paste = is_remote.then(|| {
        item(
            MenuAction::DirectPaste,
            t(super::direct_ui::DirectUiMsg::MenuDirectPaste),
            direct_paste_reason(context),
            Some(direct_paste_shortcut()),
        )
    });
    let refresh = item(
        MenuAction::Refresh,
        t(super::SftpMsg::MenuRefresh),
        None,
        Some("F5"),
    );
    let properties = item(
        MenuAction::Properties,
        t(super::SftpMsg::MenuProperties),
        if !context.features.properties {
            Some(feature_pending().to_owned())
        } else if context.blank {
            new_dir_reason.clone()
        } else {
            selection_reason(entries, Need::Some, true)
        },
        Some("Alt+Enter"),
    );

    if context.blank {
        let mut nodes = vec![paste];
        if let Some(dp) = direct_paste {
            nodes.push(dp);
        }
        nodes.push(MenuNode::Separator);
        nodes.push(new_menu);
        if is_remote {
            let upload_reason = match context.connection {
                ConnectionState::Connecting => Some(t(super::SftpMsg::MenuConnecting).to_owned()),
                ConnectionState::Down => Some(t(super::SftpMsg::MenuNotConnected).to_owned()),
                ConnectionState::Connected => new_dir_reason.clone(),
            };
            nodes.push(MenuNode::Submenu {
                label: t(super::SftpMsg::MenuUpload),
                reason: upload_reason.clone(),
                children: vec![
                    item(
                        MenuAction::UploadFiles,
                        t(super::SftpMsg::MenuUploadFiles),
                        upload_reason.clone(),
                        None,
                    ),
                    item(
                        MenuAction::UploadFolders,
                        t(super::SftpMsg::MenuUploadFolders),
                        upload_reason,
                        None,
                    ),
                ],
            });
        }
        nodes.push(MenuNode::Separator);
        nodes.push(refresh);
        if is_remote {
            let reason = match context.connection {
                ConnectionState::Down => None,
                ConnectionState::Connecting => Some(t(super::SftpMsg::MenuConnecting).to_owned()),
                ConnectionState::Connected => {
                    Some(t(super::SftpMsg::MenuAlreadyConnected).to_owned())
                }
            };
            nodes.push(MenuNode::Separator);
            nodes.push(item(
                MenuAction::Reconnect,
                crate::main_window::reconnect_label(),
                reason,
                None,
            ));
        }
        nodes.push(MenuNode::Separator);
        nodes.push(properties);
        return tidy_separators(nodes);
    }

    let builtin = if context.features.builtin_editor {
        edit_reason(entries)
    } else {
        Some(feature_pending().to_owned())
    };
    let transfer_reason = selection_reason(entries, Need::Some, true);
    let copy_reason = if context.features.clipboard {
        selection_reason(entries, Need::Some, true)
    } else {
        Some(feature_pending().to_owned())
    };
    let open_reason = selection_reason(entries, Need::One, false);

    // 「打开」和「用内置编辑器编辑」在文件上做的是同一件事，只留一个（V2-U23）：
    // 选中的全是可进入的目录（含指向目录的链接、本地盘符）→ 「打开」；其它情况 → 「编辑」。
    let all_enterable = !entries.is_empty() && entries.iter().all(Entry::is_enterable);
    let open_or_edit = if all_enterable {
        item(
            MenuAction::Open,
            t(super::SftpMsg::MenuOpen),
            open_reason,
            None,
        )
    } else {
        item(
            MenuAction::EditBuiltin,
            t(super::SftpMsg::MenuEditBuiltin),
            builtin,
            None,
        )
    };

    let mut nodes = vec![open_or_edit];
    if is_remote && entries.len() == 1 && entries[0].is_enterable() {
        let open_term_reason = if !entries[0].name_is_utf8 {
            Some(not_utf8_reason().to_owned())
        } else {
            context.terminal_unavailable_reason.clone()
        };
        nodes.push(item(
            MenuAction::OpenInTerminal,
            t(super::SftpMsg::MenuOpenInTerminal),
            open_term_reason,
            None,
        ));
    }
    nodes.push(MenuNode::Separator);
    if is_remote && let Some(peer) = &context.peer_transfer {
        let (action, label, direct_action, direct_label) = if peer.to_right {
            (
                MenuAction::TransferToRight,
                t(super::SftpMsg::MenuTransferToRight),
                MenuAction::DirectTransferToRight,
                t(super::direct_ui::DirectUiMsg::MenuDirectToRight),
            )
        } else {
            (
                MenuAction::TransferToLeft,
                t(super::SftpMsg::MenuTransferToLeft),
                MenuAction::DirectTransferToLeft,
                t(super::direct_ui::DirectUiMsg::MenuDirectToLeft),
            )
        };
        let peer_reason = if !peer.target_ready {
            Some(t(super::SftpMsg::MenuNotConnected).to_owned())
        } else if peer.target_dir.trim().is_empty() {
            Some(t(super::SftpMsg::MenuEnterDir).to_owned())
        } else {
            transfer_reason.clone()
        };
        let direct_peer_reason = if !peer.target_ready || !peer.source_ready {
            Some(t(super::SftpMsg::MenuNotConnected).to_owned())
        } else if peer.same_server {
            Some(t(super::direct_ui::DirectUiMsg::MenuReasonSameServerPeer).to_owned())
        } else if peer.target_dir.trim().is_empty() {
            Some(t(super::SftpMsg::MenuEnterDir).to_owned())
        } else {
            transfer_reason.clone()
        };
        let hint = (!peer.target_dir.trim().is_empty())
            .then(|| format!("{}:{}", peer.target_host, peer.target_dir));
        nodes.push(item_with_hint(action, label, hint.clone(), peer_reason));
        nodes.push(item_with_hint(
            direct_action,
            direct_label,
            hint,
            direct_peer_reason,
        ));
    }
    if !(is_remote && context.hide_local_download) {
        nodes.push(item(
            MenuAction::Transfer,
            if is_remote {
                t(super::SftpMsg::MenuDownloadToLocal)
            } else {
                t(super::SftpMsg::MenuUploadToRemote)
            },
            transfer_reason.clone(),
            None,
        ));
    }
    if is_remote {
        nodes.push(item(
            MenuAction::DownloadTo,
            t(super::SftpMsg::MenuDownloadTo),
            transfer_reason,
            None,
        ));
    }
    nodes.push(MenuNode::Separator);
    nodes.extend(archive_nodes(context));
    nodes.push(MenuNode::Separator);
    nodes.push(item(
        MenuAction::Copy,
        t(super::SftpMsg::MenuCopy),
        copy_reason,
        Some("Ctrl+C"),
    ));
    nodes.push(paste);
    if let Some(dp) = direct_paste {
        nodes.push(dp);
    }
    nodes.extend([
        item(
            MenuAction::CopyPath,
            t(super::SftpMsg::MenuCopyPath),
            entries
                .is_empty()
                .then(|| t(super::SftpMsg::MenuSelectOne).to_owned()),
            None,
        ),
        MenuNode::Separator,
        item(
            MenuAction::Rename,
            t(super::SftpMsg::MenuRename),
            selection_reason(entries, Need::One, true),
            Some("F2"),
        ),
        item(
            MenuAction::MoveTo,
            t(super::SftpMsg::MenuMoveTo),
            selection_reason(entries, Need::Some, true),
            None,
        ),
        item(
            MenuAction::Delete,
            t(super::SftpMsg::MenuDelete),
            selection_reason(entries, Need::Some, true),
            Some("Del"),
        ),
        MenuNode::Separator,
        new_menu,
    ]);
    if is_remote {
        nodes.push(item(
            MenuAction::Permissions,
            t(super::SftpMsg::MenuPermissions),
            selection_reason(entries, Need::One, false),
            None,
        ));
    }
    nodes.push(MenuNode::Separator);
    nodes.push(refresh);
    nodes.push(properties);
    tidy_separators(nodes)
}

// ---------------------------------------------------------------------------
// 传输队列里一行的菜单
// ---------------------------------------------------------------------------

/// 能重试：失败、已取消、已跳过（跳过的会重新问一次同名文件怎么处理）。
pub(super) fn transfer_can_retry(state: &TransferState) -> bool {
    matches!(
        state,
        TransferState::Failed(_) | TransferState::Cancelled | TransferState::Skipped
    )
}

/// 能暂停：排队、准备、传输中（等同名文件的回答、等重连时暂停没有意义）。
pub(super) fn transfer_can_pause(state: &TransferState) -> bool {
    matches!(
        state,
        TransferState::Running | TransferState::Queued | TransferState::Planning
    )
}

/// 没结束（能取消）。
pub(super) fn transfer_is_live(state: &TransferState) -> bool {
    !state.is_terminal()
}

/// 本地落地且已完成（下载 / 本地复制）：可以打开所在文件夹。
pub(super) fn transfer_can_open_folder(direction: Direction, state: &TransferState) -> bool {
    matches!(direction, Direction::Download | Direction::LocalCopy)
        && matches!(state, TransferState::Done)
}

/// 传输队列里一行的右键菜单：和这一行右边的按钮出现的条件一致。
/// `cancelling` 为真时不再给出暂停 / 继续 / 取消（已发起取消，等终态）。
/// 没有可做的操作返回空，界面就不弹菜单。
pub(super) fn build_transfer_menu(
    direction: Direction,
    state: &TransferState,
    cancelling: bool,
) -> Vec<MenuNode> {
    let mut nodes = Vec::new();
    let mut add = |action, label: &str| nodes.push(item(action, label, None, None));
    if transfer_can_open_folder(direction, state) {
        add(
            MenuAction::TransferOpenFolder,
            t(super::SftpMsg::MenuTransferOpenFolder),
        );
    }
    if transfer_can_retry(state) {
        add(
            MenuAction::TransferRetry,
            t(super::SftpMsg::MenuTransferRetry),
        );
    }
    if !cancelling {
        if transfer_can_pause(state) {
            add(
                MenuAction::TransferPause,
                t(super::SftpMsg::MenuTransferPause),
            );
        }
        if *state == TransferState::Paused {
            add(
                MenuAction::TransferResume,
                t(super::SftpMsg::MenuTransferResume),
            );
        }
        if transfer_is_live(state) {
            add(
                MenuAction::TransferCancel,
                t(super::SftpMsg::MenuTransferCancel),
            );
        }
    }
    if state.is_terminal() {
        add(
            MenuAction::TransferRemove,
            t(super::SftpMsg::MenuTransferRemove),
        );
    }
    nodes
}

/// 直传队列行的右键菜单（绝不出现暂停按钮；`StatusUnknown` 期间只允许「不再跟踪」，禁止重试、改中转和移除）。
pub(super) fn build_direct_transfer_menu(meta: &super::direct_ui::DirectRowMeta) -> Vec<MenuNode> {
    use super::direct_ui::DirectUiMsg;
    if meta.switching_to_relay || meta.removing {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut add = |action, label: &str| nodes.push(item(action, label, None, None));
    if meta.can_retry_or_recheck_row() && !meta.waiting_conflict {
        let label = if meta.is_process_unconfirmed() {
            t(DirectUiMsg::MenuRecheckProcess)
        } else {
            t(DirectUiMsg::MenuRetryDirect)
        };
        add(MenuAction::TransferRetry, label);
    }
    if meta.can_switch_to_relay_row() && !meta.waiting_conflict {
        add(
            MenuAction::TransferSwitchToRelay,
            t(DirectUiMsg::MenuUseLocalRelay),
        );
    }
    if meta.is_live_cancellable() {
        add(
            MenuAction::TransferCancel,
            t(super::SftpMsg::MenuTransferCancel),
        );
    }
    if meta.can_abandon_row() {
        add(
            MenuAction::TransferAbandonTracking,
            t(DirectUiMsg::MenuAbandonTracking),
        );
    }
    if meta.can_remove_row() && !meta.waiting_conflict {
        add(
            MenuAction::TransferRemove,
            t(super::SftpMsg::MenuTransferRemove),
        );
    }
    nodes
}

#[cfg(test)]
mod tests {
    use zeeterm_core::sftp::archive::ArchiveCaps;
    use zeeterm_core::sftp::transfer::{Direction, TransferState};

    use super::super::model::{Entry, EntryKind, TargetKind};
    use super::{
        ArchiveMenuState, ConnectionState, EDIT_MAX_BYTES, MenuAction, MenuContext, MenuFeatures,
        MenuNode, Side, archive_pending_reason, build_menu, build_transfer_menu, not_utf8_reason,
        paste_reason, tidy_separators,
    };

    const FEATURES: MenuFeatures = MenuFeatures {
        builtin_editor: true,
        clipboard: false,
        properties: true,
    };

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.to_owned(),
            path: format!("/srv/{name}"),
            kind,
            target_kind: None,
            link_target: None,
            size: Some(10),
            mtime: None,
            permissions: None,
            owner: None,
            hidden: false,
            name_is_utf8: true,
        }
    }

    fn context(side: Side, blank: bool, entries: Vec<Entry>) -> MenuContext {
        MenuContext {
            side,
            blank,
            entries,
            current_dir: "/srv".to_owned(),
            clipboard: None,
            features: FEATURES,
            archive: None,
            connection: ConnectionState::Connected,
            terminal_unavailable_reason: None,
            peer_transfer: None,
            hide_local_download: false,
            direct_clipboard: None,
            current_server_key: Some("ops@server-b:22".to_owned()),
            this_view_id: 2,
        }
    }

    fn find(nodes: &[MenuNode], action: MenuAction) -> Option<&MenuNode> {
        nodes.iter().find_map(|node| match node {
            MenuNode::Item { action: a, .. } if *a == action => Some(node),
            MenuNode::Submenu { children, .. } => find(children, action),
            _ => None,
        })
    }

    fn reason(nodes: &[MenuNode], action: MenuAction) -> Option<String> {
        match find(nodes, action).expect("菜单里应该有这一项") {
            MenuNode::Item { reason, .. } => reason.clone(),
            _ => unreachable!(),
        }
    }

    fn labels(nodes: &[MenuNode]) -> Vec<String> {
        nodes
            .iter()
            .filter(|n| **n != MenuNode::Separator)
            .map(|n| n.label().to_owned())
            .collect()
    }

    #[test]
    fn a_blank_menu_has_paste_new_refresh_and_properties() {
        let remote = build_menu(&context(Side::Remote, true, vec![]));
        assert_eq!(
            labels(&remote),
            [
                "粘贴",
                "直传粘贴",
                "新建",
                "上传",
                "刷新",
                "重新连接",
                "属性"
            ]
        );
        // 粘贴这一步还没接上：置灰并写明；属性可用（当前目录自己）；已连接时「重新连接」置灰。
        assert_eq!(
            reason(&remote, MenuAction::Paste).as_deref(),
            Some("这个功能还在做")
        );
        assert_eq!(
            reason(&remote, MenuAction::Reconnect).as_deref(),
            Some("已连接")
        );
        assert_eq!(reason(&remote, MenuAction::UploadFiles), None);
        assert_eq!(reason(&remote, MenuAction::UploadFolders), None);
        assert_eq!(reason(&remote, MenuAction::Properties), None);
        assert_eq!(reason(&remote, MenuAction::Mkdir), None);

        let local = build_menu(&context(Side::Local, true, vec![]));
        assert_eq!(labels(&local), ["粘贴", "新建", "刷新", "属性"]);
        assert!(find(&local, MenuAction::Reconnect).is_none());
        assert!(find(&local, MenuAction::UploadFiles).is_none());
        assert!(find(&local, MenuAction::UploadFolders).is_none());
    }

    #[test]
    fn upload_submenu_is_only_on_remote_blank_and_disabled_when_unready() {
        fn upload_submenu(nodes: &[MenuNode]) -> Option<(&Option<String>, &[MenuNode])> {
            nodes.iter().find_map(|node| match node {
                MenuNode::Submenu {
                    label,
                    reason,
                    children,
                } if *label == "上传" => Some((reason, children.as_slice())),
                _ => None,
            })
        }

        // 远端空白处、已连接且有当前目录：在「新建」和「刷新」之间，两项均可用。
        let connected = build_menu(&context(Side::Remote, true, vec![]));
        let names = labels(&connected);
        let new_pos = names.iter().position(|n| n == "新建").expect("有新建");
        let upload_pos = names.iter().position(|n| n == "上传").expect("有上传");
        let refresh_pos = names.iter().position(|n| n == "刷新").expect("有刷新");
        assert!(new_pos < upload_pos && upload_pos < refresh_pos);
        let (sub_reason, children) = upload_submenu(&connected).expect("有上传子菜单");
        assert_eq!(*sub_reason, None);
        assert_eq!(labels(children), ["文件…", "文件夹…"]);
        assert_eq!(reason(&connected, MenuAction::UploadFiles), None);
        assert_eq!(reason(&connected, MenuAction::UploadFolders), None);

        // 连接断开：子菜单与两项一起置灰并说明原因。
        let mut down_ctx = context(Side::Remote, true, vec![]);
        down_ctx.connection = ConnectionState::Down;
        let down = build_menu(&down_ctx);
        let (sub_reason, _) = upload_submenu(&down).expect("断开时保留上传子菜单");
        assert_eq!(sub_reason.as_deref(), Some("未连接，先重新连接"));
        assert_eq!(
            reason(&down, MenuAction::UploadFiles).as_deref(),
            Some("未连接，先重新连接")
        );
        assert_eq!(
            reason(&down, MenuAction::UploadFolders).as_deref(),
            Some("未连接，先重新连接")
        );

        // 正在连接：用现成的 MenuConnecting。
        let mut connecting_ctx = context(Side::Remote, true, vec![]);
        connecting_ctx.connection = ConnectionState::Connecting;
        let connecting = build_menu(&connecting_ctx);
        let (sub_reason, _) = upload_submenu(&connecting).expect("连接中保留上传子菜单");
        assert_eq!(sub_reason.as_deref(), Some("正在连接…"));
        assert_eq!(
            reason(&connecting, MenuAction::UploadFiles).as_deref(),
            Some("正在连接…")
        );
        assert_eq!(
            reason(&connecting, MenuAction::UploadFolders).as_deref(),
            Some("正在连接…")
        );

        // 远端没有当前目录：沿用 dir_reason。
        let mut no_dir_ctx = context(Side::Remote, true, vec![]);
        no_dir_ctx.current_dir = String::new();
        let no_dir = build_menu(&no_dir_ctx);
        let (sub_reason, _) = upload_submenu(&no_dir).expect("无目录时保留上传子菜单");
        assert_eq!(sub_reason.as_deref(), Some("先进入一个目录"));
        assert_eq!(
            reason(&no_dir, MenuAction::UploadFiles).as_deref(),
            Some("先进入一个目录")
        );
        assert_eq!(
            reason(&no_dir, MenuAction::UploadFolders).as_deref(),
            Some("先进入一个目录")
        );

        // 本地空白处、远端文件行、远端目录行都不加「上传」子菜单。
        let local_blank = build_menu(&context(Side::Local, true, vec![]));
        assert!(upload_submenu(&local_blank).is_none());
        let remote_file = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("a.txt", EntryKind::File)],
        ));
        assert!(upload_submenu(&remote_file).is_none());
        assert!(find(&remote_file, MenuAction::UploadFiles).is_none());
        let remote_dir = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("sub", EntryKind::Dir)],
        ));
        assert!(upload_submenu(&remote_dir).is_none());
        assert!(find(&remote_dir, MenuAction::UploadFolders).is_none());
    }

    #[test]
    fn reconnect_is_only_on_remote_blank_and_enabled_only_when_down() {
        // 远端空白处、连接正常 → 有这一项且置灰。
        let connected = build_menu(&context(Side::Remote, true, vec![]));
        assert_eq!(
            reason(&connected, MenuAction::Reconnect).as_deref(),
            Some("已连接")
        );

        // 远端空白处、正在连接 → 有这一项且置灰。
        let mut connecting_ctx = context(Side::Remote, true, vec![]);
        connecting_ctx.connection = ConnectionState::Connecting;
        let connecting = build_menu(&connecting_ctx);
        assert_eq!(
            reason(&connecting, MenuAction::Reconnect).as_deref(),
            Some("正在连接…")
        );

        // 远端空白处、断开 / 失败 → 可点。
        let mut down_ctx = context(Side::Remote, true, vec![]);
        down_ctx.connection = ConnectionState::Down;
        let down = build_menu(&down_ctx);
        assert_eq!(reason(&down, MenuAction::Reconnect), None);

        // 本地空白处 → 没有这一项（即使连接状态为 Down 也不出现）。
        let mut local_ctx = context(Side::Local, true, vec![]);
        local_ctx.connection = ConnectionState::Down;
        assert!(find(&build_menu(&local_ctx), MenuAction::Reconnect).is_none());

        // 远端栏选中文件时 → 没有这一项（即使断开也不出现）。
        let mut file_ctx = context(Side::Remote, false, vec![entry("a.txt", EntryKind::File)]);
        file_ctx.connection = ConnectionState::Down;
        assert!(find(&build_menu(&file_ctx), MenuAction::Reconnect).is_none());
    }

    #[test]
    fn without_a_directory_nothing_can_be_created() {
        let mut ctx = context(Side::Local, true, vec![]);
        ctx.current_dir = String::new();
        let nodes = build_menu(&ctx);
        assert_eq!(
            reason(&nodes, MenuAction::Mkdir).as_deref(),
            Some("先进入一个文件夹")
        );
        assert_eq!(
            reason(&nodes, MenuAction::Properties).as_deref(),
            Some("先进入一个文件夹")
        );
        let mut ctx = context(Side::Remote, true, vec![]);
        ctx.current_dir = String::new();
        assert_eq!(
            reason(&build_menu(&ctx), MenuAction::Create).as_deref(),
            Some("先进入一个目录")
        );
    }

    #[test]
    fn a_remote_file_menu_matches_the_card() {
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("a.txt", EntryKind::File)],
        ));
        assert_eq!(
            labels(&nodes),
            [
                "用内置编辑器编辑",
                "下载到本地",
                "下载到…",
                "复制",
                "粘贴",
                "直传粘贴",
                "复制路径",
                "重命名",
                "移动到…",
                "删除",
                "新建",
                "修改权限",
                "刷新",
                "属性"
            ]
        );
        assert_eq!(reason(&nodes, MenuAction::EditBuiltin), None);
        assert_eq!(reason(&nodes, MenuAction::Rename), None);
        assert_eq!(reason(&nodes, MenuAction::Permissions), None);
        // 复制 / 粘贴还没接上。
        assert!(reason(&nodes, MenuAction::Copy).is_some());
        assert!(reason(&nodes, MenuAction::Paste).is_some());
    }

    #[test]
    fn a_local_menu_uploads_and_has_no_download_to_or_permissions() {
        let nodes = build_menu(&context(
            Side::Local,
            false,
            vec![entry("a.txt", EntryKind::File)],
        ));
        let names = labels(&nodes);
        assert!(names.contains(&"上传到远端".to_owned()));
        assert!(!names.contains(&"下载到…".to_owned()));
        assert!(!names.contains(&"修改权限".to_owned()));
    }

    #[test]
    fn folders_get_open_instead_of_the_editor_and_can_be_renamed() {
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("dir", EntryKind::Dir)],
        ));
        assert!(find(&nodes, MenuAction::EditBuiltin).is_none());
        assert_eq!(reason(&nodes, MenuAction::Open), None);
        assert_eq!(reason(&nodes, MenuAction::Rename), None);
        assert_eq!(reason(&nodes, MenuAction::MoveTo), None);
        assert_eq!(reason(&nodes, MenuAction::Transfer), None);
    }

    fn link(name: &str, target: Option<TargetKind>) -> Entry {
        let mut link = entry(name, EntryKind::Symlink);
        link.target_kind = target;
        link
    }

    /// 「打开」和「用内置编辑器编辑」永远只出现一个（文件上两者本来做同一件事）。
    #[test]
    fn open_and_edit_are_never_both_in_the_menu() {
        let dir = || entry("d", EntryKind::Dir);
        let file = || entry("f", EntryKind::File);
        // (选中的条目, 是不是应该显示「打开」)
        let cases: Vec<(Vec<Entry>, bool, &str)> = vec![
            (vec![dir()], true, "目录"),
            (vec![file()], false, "文件"),
            (
                vec![link("l", Some(TargetKind::Dir))],
                true,
                "指向目录的链接",
            ),
            (
                vec![link("l", Some(TargetKind::File))],
                false,
                "指向文件的链接",
            ),
            (vec![link("l", None)], false, "断链"),
            (vec![entry("s", EntryKind::Other)], false, "特殊文件"),
            (vec![dir(), file()], false, "目录和文件混选"),
            (vec![dir(), dir()], true, "多个目录"),
            (vec![file(), file()], false, "多个文件"),
        ];
        for side in [Side::Remote, Side::Local] {
            for (entries, want_open, label) in &cases {
                let nodes = build_menu(&context(side, false, entries.clone()));
                let has_open = find(&nodes, MenuAction::Open).is_some();
                let has_edit = find(&nodes, MenuAction::EditBuiltin).is_some();
                assert_eq!(has_open, *want_open, "{label} / {side:?}：打开");
                assert_eq!(has_edit, !*want_open, "{label} / {side:?}：编辑");
            }
        }
    }

    #[test]
    fn the_surviving_item_keeps_its_own_disabled_rules() {
        // 多个目录：留下「打开」，只能对单个操作所以置灰。
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("a", EntryKind::Dir), entry("b", EntryKind::Dir)],
        ));
        assert_eq!(
            reason(&nodes, MenuAction::Open).as_deref(),
            Some("只能对单个条目操作")
        );
        // 目录和文件混选：留下「编辑」，只能对单个文件所以置灰。
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("a", EntryKind::Dir), entry("b", EntryKind::File)],
        ));
        assert_eq!(
            reason(&nodes, MenuAction::EditBuiltin).as_deref(),
            Some("编辑只能对单个文件")
        );
        // 本地文件：只剩一个置灰的「编辑」（不是两个都灰）。
        let mut ctx = context(Side::Local, false, vec![entry("a.txt", EntryKind::File)]);
        ctx.features.builtin_editor = false;
        let nodes = build_menu(&ctx);
        assert!(find(&nodes, MenuAction::Open).is_none());
        assert_eq!(
            reason(&nodes, MenuAction::EditBuiltin).as_deref(),
            Some("这个功能还在做")
        );
        // 本地盘符：「打开」可用。
        let nodes = build_menu(&context(
            Side::Local,
            false,
            vec![entry("C:", EntryKind::Drive)],
        ));
        assert_eq!(reason(&nodes, MenuAction::Open), None);
        assert!(find(&nodes, MenuAction::EditBuiltin).is_none());
    }

    #[test]
    fn move_to_sits_under_rename_on_both_sides() {
        for side in [Side::Remote, Side::Local] {
            let nodes = build_menu(&context(side, false, vec![entry("a.txt", EntryKind::File)]));
            let names = labels(&nodes);
            let at = names.iter().position(|n| n == "移动到…").expect("移动到…");
            assert_eq!(names[at - 1], "重命名", "{side:?}");
            assert_eq!(names[at + 1], "删除", "{side:?}");
            assert_eq!(reason(&nodes, MenuAction::MoveTo), None);
        }
    }

    #[test]
    fn move_to_works_on_a_multi_selection_but_not_on_drives_or_odd_names() {
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("a", EntryKind::File), entry("b", EntryKind::Dir)],
        ));
        assert_eq!(reason(&nodes, MenuAction::MoveTo), None);
        let nodes = build_menu(&context(
            Side::Local,
            false,
            vec![entry("C:", EntryKind::Drive)],
        ));
        assert_eq!(
            reason(&nodes, MenuAction::MoveTo).as_deref(),
            Some("盘符不能这样操作")
        );
        let mut bad = entry("\u{fffd}x", EntryKind::File);
        bad.name_is_utf8 = false;
        let nodes = build_menu(&context(Side::Remote, false, vec![bad]));
        assert_eq!(
            reason(&nodes, MenuAction::MoveTo).as_deref(),
            Some(not_utf8_reason())
        );
        // 空白处的菜单没有「移动到」。
        let nodes = build_menu(&context(Side::Remote, true, vec![]));
        assert!(find(&nodes, MenuAction::MoveTo).is_none());
    }

    #[test]
    fn big_files_and_special_files_refuse_the_builtin_editor() {
        let mut big = entry("big.log", EntryKind::File);
        big.size = Some(EDIT_MAX_BYTES + 1);
        let nodes = build_menu(&context(Side::Remote, false, vec![big]));
        assert_eq!(
            reason(&nodes, MenuAction::EditBuiltin).as_deref(),
            Some("文件超过 5 MB，请下载后再看")
        );
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("sock", EntryKind::Other)],
        ));
        assert_eq!(
            reason(&nodes, MenuAction::EditBuiltin).as_deref(),
            Some("这种特殊文件不能编辑")
        );
        // 指向目录的链接也算文件夹：菜单里是「打开」，没有编辑项。
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![link("l", Some(TargetKind::Dir))],
        ));
        assert!(find(&nodes, MenuAction::EditBuiltin).is_none());
        assert_eq!(reason(&nodes, MenuAction::Open), None);
    }

    #[test]
    fn local_files_have_no_builtin_editor_yet() {
        let mut ctx = context(Side::Local, false, vec![entry("a", EntryKind::File)]);
        ctx.features.builtin_editor = false;
        assert_eq!(
            reason(&build_menu(&ctx), MenuAction::EditBuiltin).as_deref(),
            Some("这个功能还在做")
        );
    }

    #[test]
    fn a_multi_selection_disables_the_single_item_actions() {
        let nodes = build_menu(&context(
            Side::Remote,
            false,
            vec![entry("a", EntryKind::File), entry("b", EntryKind::File)],
        ));
        for action in [
            MenuAction::EditBuiltin,
            MenuAction::Rename,
            MenuAction::Permissions,
        ] {
            assert!(reason(&nodes, action).is_some(), "{action:?}");
        }
        for action in [
            MenuAction::Transfer,
            MenuAction::DownloadTo,
            MenuAction::MoveTo,
            MenuAction::Delete,
            MenuAction::CopyPath,
            MenuAction::Properties,
        ] {
            assert_eq!(reason(&nodes, action), None, "{action:?}");
        }
    }

    #[test]
    fn non_utf8_names_cannot_be_operated_on() {
        let mut bad = entry("\u{fffd}x", EntryKind::File);
        bad.name_is_utf8 = false;
        let nodes = build_menu(&context(Side::Remote, false, vec![bad]));
        for action in [
            MenuAction::EditBuiltin,
            MenuAction::Transfer,
            MenuAction::Rename,
            MenuAction::MoveTo,
            MenuAction::Delete,
            MenuAction::Permissions,
            MenuAction::Properties,
        ] {
            assert_eq!(
                reason(&nodes, action).as_deref(),
                Some(not_utf8_reason()),
                "{action:?}"
            );
        }
        // 复制路径不改名字，仍可用。
        assert_eq!(reason(&nodes, MenuAction::CopyPath), None);
    }

    #[test]
    fn drives_cannot_be_deleted_or_renamed() {
        let nodes = build_menu(&context(
            Side::Local,
            false,
            vec![entry("C:", EntryKind::Drive)],
        ));
        assert_eq!(
            reason(&nodes, MenuAction::Delete).as_deref(),
            Some("盘符不能这样操作")
        );
        assert_eq!(
            reason(&nodes, MenuAction::Rename).as_deref(),
            Some("盘符不能这样操作")
        );
        assert_eq!(reason(&nodes, MenuAction::Open), None);
    }

    fn caps(tar: bool, zip: bool, unzip: bool) -> ArchiveMenuState {
        ArchiveMenuState::Ready(ArchiveCaps {
            posix: true,
            tar,
            zip,
            unzip,
        })
    }

    #[test]
    fn archives_get_the_extract_items_and_everything_the_compress_submenu() {
        let mut ctx = context(
            Side::Remote,
            false,
            vec![entry("site.tar.gz", EntryKind::File)],
        );
        ctx.archive = Some(caps(true, true, true));
        let nodes = build_menu(&ctx);
        match find(&nodes, MenuAction::ExtractFolder) {
            Some(MenuNode::Item { label, reason, .. }) => {
                assert_eq!(label, "解压到「site」");
                assert!(reason.is_none());
            }
            other => panic!("缺少解压项：{other:?}"),
        }
        assert_eq!(reason(&nodes, MenuAction::ExtractHere), None);
        assert_eq!(reason(&nodes, MenuAction::CompressTarGz), None);
        assert_eq!(reason(&nodes, MenuAction::CompressZip), None);
    }

    #[test]
    fn plain_files_have_no_extract_items() {
        let mut ctx = context(Side::Remote, false, vec![entry("a.txt", EntryKind::File)]);
        ctx.archive = Some(caps(true, true, true));
        let nodes = build_menu(&ctx);
        assert!(find(&nodes, MenuAction::ExtractHere).is_none());
        assert!(find(&nodes, MenuAction::CompressZip).is_some());
    }

    #[test]
    fn missing_server_tools_grey_out_only_what_needs_them() {
        let mut ctx = context(Side::Remote, false, vec![entry("a.zip", EntryKind::File)]);
        ctx.archive = Some(caps(true, false, false));
        let nodes = build_menu(&ctx);
        assert_eq!(
            reason(&nodes, MenuAction::ExtractHere).as_deref(),
            Some("服务器上没有 unzip 命令")
        );
        assert_eq!(
            reason(&nodes, MenuAction::CompressZip).as_deref(),
            Some("服务器上没有 zip 命令")
        );
        assert_eq!(reason(&nodes, MenuAction::CompressTarGz), None);
    }

    #[test]
    fn while_probing_the_server_the_archive_items_wait() {
        let mut ctx = context(Side::Remote, false, vec![entry("a.tar", EntryKind::File)]);
        ctx.archive = Some(ArchiveMenuState::Pending);
        let nodes = build_menu(&ctx);
        for action in [
            MenuAction::ExtractHere,
            MenuAction::CompressTarGz,
            MenuAction::CompressZip,
        ] {
            assert_eq!(
                reason(&nodes, action).as_deref(),
                Some(archive_pending_reason()),
                "{action:?}"
            );
        }
    }

    #[test]
    fn a_non_posix_shell_or_a_local_pane_has_no_archive_group() {
        let mut ctx = context(Side::Remote, false, vec![entry("a.zip", EntryKind::File)]);
        ctx.archive = Some(ArchiveMenuState::Ready(ArchiveCaps {
            posix: false,
            tar: true,
            zip: true,
            unzip: true,
        }));
        assert!(find(&build_menu(&ctx), MenuAction::CompressZip).is_none());
        let mut ctx = context(Side::Local, false, vec![entry("a.zip", EntryKind::File)]);
        ctx.archive = Some(caps(true, true, true));
        assert!(find(&build_menu(&ctx), MenuAction::CompressZip).is_none());
        // 没探测过（探测失败）：不显示。
        let ctx = context(Side::Remote, false, vec![entry("a.zip", EntryKind::File)]);
        assert!(find(&build_menu(&ctx), MenuAction::CompressZip).is_none());
    }

    #[test]
    fn compressing_drives_or_nothing_is_refused() {
        let mut ctx = context(Side::Remote, false, vec![]);
        ctx.archive = Some(caps(true, true, true));
        let nodes = build_menu(&ctx);
        let compress = nodes
            .iter()
            .find(|n| {
                matches!(
                    n,
                    MenuNode::Submenu {
                        label: "压缩为",
                        ..
                    }
                )
            })
            .expect("压缩为");
        assert!(compress.disabled());
    }

    #[test]
    fn paste_rules_when_the_clipboard_is_connected() {
        let mut ctx = context(Side::Remote, true, vec![]);
        ctx.features.clipboard = true;
        assert_eq!(paste_reason(&ctx).as_deref(), Some("剪贴板是空的"));
        ctx.clipboard = Some((Side::Local, 2));
        assert_eq!(
            paste_reason(&ctx).as_deref(),
            Some("远端和本地之间请用上传 / 下载")
        );
        ctx.clipboard = Some((Side::Remote, 2));
        assert_eq!(paste_reason(&ctx), None);
        ctx.current_dir.clear();
        assert_eq!(paste_reason(&ctx).as_deref(), Some("先进入一个目录"));
    }

    #[test]
    fn separators_are_tidied() {
        let sep = MenuNode::Separator;
        let a = MenuNode::Item {
            action: MenuAction::Refresh,
            label: "a".into(),
            shortcut: None,
            hint: None,
            reason: None,
        };
        let tidy = tidy_separators(vec![
            sep.clone(),
            a.clone(),
            sep.clone(),
            sep.clone(),
            a.clone(),
            sep.clone(),
        ]);
        assert_eq!(tidy, vec![a.clone(), sep, a]);
    }

    #[test]
    fn the_transfer_menu_follows_the_state() {
        let cases: Vec<(TransferState, Vec<&str>)> = vec![
            (TransferState::Queued, vec!["暂停", "取消"]),
            (TransferState::Planning, vec!["暂停", "取消"]),
            (TransferState::Running, vec!["暂停", "取消"]),
            (TransferState::Paused, vec!["继续", "取消"]),
            (TransferState::WaitingReconnect, vec!["取消"]),
            (TransferState::WaitingConflict, vec!["取消"]),
            (TransferState::Failed("x".into()), vec!["重试", "移除"]),
            (TransferState::Cancelled, vec!["重试", "移除"]),
            (TransferState::Skipped, vec!["重试", "移除"]),
            (TransferState::Done, vec!["移除"]),
        ];
        for (state, want) in cases {
            let nodes = build_transfer_menu(Direction::Upload, &state, false);
            let have: Vec<&str> = nodes.iter().map(MenuNode::label).collect();
            assert_eq!(have, want, "{state:?}");
        }
        // 已点击取消、等终态期间：右键菜单不再给出暂停 / 继续 / 取消。
        assert!(build_transfer_menu(Direction::Upload, &TransferState::Running, true).is_empty());
        assert!(build_transfer_menu(Direction::Upload, &TransferState::Paused, true).is_empty());
        let download_done = build_transfer_menu(Direction::Download, &TransferState::Done, false);
        let download_labels: Vec<&str> = download_done.iter().map(MenuNode::label).collect();
        assert_eq!(download_labels, vec!["打开所在文件夹", "移除"]);
        let local_copy_done =
            build_transfer_menu(Direction::LocalCopy, &TransferState::Done, false);
        let local_labels: Vec<&str> = local_copy_done.iter().map(MenuNode::label).collect();
        assert_eq!(local_labels, vec!["打开所在文件夹", "移除"]);
    }

    #[test]
    fn open_in_terminal_appears_only_on_single_remote_directory_and_reflects_terminal_state() {
        // 远端单个目录：在「打开」紧后方，终端已连接时可用。
        let dir = entry("subdir", EntryKind::Dir);
        let remote_dir = build_menu(&context(Side::Remote, false, vec![dir.clone()]));
        let names = labels(&remote_dir);
        assert_eq!(names[0], "打开");
        assert_eq!(names[1], "在终端中打开");
        assert_eq!(reason(&remote_dir, MenuAction::OpenInTerminal), None);

        // 终端未连接 / 找不到对应终端：菜单项置灰并写明原因。
        let mut ctx_down = context(Side::Remote, false, vec![dir.clone()]);
        ctx_down.terminal_unavailable_reason = Some("终端未连接".to_owned());
        let remote_down = build_menu(&ctx_down);
        assert_eq!(
            reason(&remote_down, MenuAction::OpenInTerminal).as_deref(),
            Some("终端未连接")
        );

        // 非 UTF-8 目录名：置灰并写明原因。
        let mut bad_dir = dir.clone();
        bad_dir.name_is_utf8 = false;
        let remote_bad = build_menu(&context(Side::Remote, false, vec![bad_dir]));
        assert_eq!(
            reason(&remote_bad, MenuAction::OpenInTerminal).as_deref(),
            Some(not_utf8_reason())
        );

        // 指向目录的远端符号链接同样可进入：显示该项。
        let mut link_dir = entry("link", EntryKind::Symlink);
        link_dir.target_kind = Some(TargetKind::Dir);
        let remote_link = build_menu(&context(Side::Remote, false, vec![link_dir]));
        assert!(find(&remote_link, MenuAction::OpenInTerminal).is_some());

        // 远端文件、多选目录、本地目录、空白处：均不显示。
        assert!(
            find(
                &build_menu(&context(
                    Side::Remote,
                    false,
                    vec![entry("a.txt", EntryKind::File)]
                )),
                MenuAction::OpenInTerminal
            )
            .is_none()
        );
        assert!(
            find(
                &build_menu(&context(
                    Side::Remote,
                    false,
                    vec![dir.clone(), entry("other", EntryKind::Dir)]
                )),
                MenuAction::OpenInTerminal
            )
            .is_none()
        );
        assert!(
            find(
                &build_menu(&context(Side::Local, false, vec![dir])),
                MenuAction::OpenInTerminal
            )
            .is_none()
        );
        assert!(
            find(
                &build_menu(&context(Side::Remote, true, vec![])),
                MenuAction::OpenInTerminal
            )
            .is_none()
        );
    }

    #[test]
    fn dual_server_menu_shows_transfer_to_peer_and_replaces_local_download() {
        let mut left_ctx = context(Side::Remote, false, vec![entry("a.txt", EntryKind::File)]);
        left_ctx.peer_transfer = Some(super::PeerTransferMenu {
            to_right: true,
            target_host: "db-1".to_owned(),
            target_dir: "/data".to_owned(),
            target_ready: true,
            source_ready: true,
            same_server: false,
        });
        left_ctx.hide_local_download = true;
        let left_nodes = build_menu(&left_ctx);
        match find(&left_nodes, MenuAction::TransferToRight) {
            Some(MenuNode::Item {
                label,
                hint,
                reason,
                ..
            }) => {
                assert_eq!(label, "传到右侧");
                assert_eq!(hint.as_deref(), Some("db-1:/data"));
                assert_eq!(reason, &None);
            }
            other => panic!("缺少传到右侧：{other:?}"),
        }
        match find(&left_nodes, MenuAction::DirectTransferToRight) {
            Some(MenuNode::Item {
                label,
                hint,
                reason,
                ..
            }) => {
                assert_eq!(label, "直传到右侧");
                assert_eq!(hint.as_deref(), Some("db-1:/data"));
                assert_eq!(reason, &None);
            }
            other => panic!("缺少直传到右侧：{other:?}"),
        }
        assert!(
            find(&left_nodes, MenuAction::Transfer).is_none(),
            "双服务器模式下不该出现「下载到本地」"
        );
        assert!(find(&left_nodes, MenuAction::DownloadTo).is_some());

        let mut right_ctx = context(Side::Remote, false, vec![entry("b.txt", EntryKind::File)]);
        right_ctx.peer_transfer = Some(super::PeerTransferMenu {
            to_right: false,
            target_host: "web-1".to_owned(),
            target_dir: "/srv".to_owned(),
            target_ready: false,
            source_ready: true,
            same_server: false,
        });
        right_ctx.hide_local_download = true;
        let right_nodes = build_menu(&right_ctx);
        match find(&right_nodes, MenuAction::TransferToLeft) {
            Some(MenuNode::Item {
                label,
                hint,
                reason,
                ..
            }) => {
                assert_eq!(label, "传到左侧");
                assert_eq!(hint.as_deref(), Some("web-1:/srv"));
                assert!(reason.is_some(), "对侧未连接时置灰并说明原因");
            }
            other => panic!("缺少传到左侧：{other:?}"),
        }
        assert!(find(&right_nodes, MenuAction::Transfer).is_none());
        assert!(find(&right_nodes, MenuAction::DownloadTo).is_some());
    }
}

#[cfg(test)]
mod icon_tests {
    use super::{MenuAction, Side, submenu_icon};

    #[test]
    fn every_menu_action_and_submenu_has_an_icon_on_both_sides() {
        use MenuAction::*;
        for action in [
            Open,
            OpenInTerminal,
            EditBuiltin,
            Transfer,
            TransferToRight,
            TransferToLeft,
            DirectTransferToRight,
            DirectTransferToLeft,
            DownloadTo,
            Copy,
            Paste,
            DirectPaste,
            CopyPath,
            Rename,
            MoveTo,
            Delete,
            Mkdir,
            Create,
            Permissions,
            Refresh,
            Reconnect,
            Properties,
            CompressTarGz,
            CompressZip,
            ExtractFolder,
            ExtractHere,
            TransferRetry,
            TransferPause,
            TransferResume,
            TransferCancel,
            TransferSwitchToRelay,
            TransferAbandonTracking,
        ] {
            // `icon` 是穷尽的 match，新加的动作不给图标编译不过；这里确认两栏都能取到。
            let _ = action.icon(Side::Local);
            let _ = action.icon(Side::Remote);
        }
        let _ = submenu_icon("新建");
        let _ = submenu_icon("压缩为");
    }
}
