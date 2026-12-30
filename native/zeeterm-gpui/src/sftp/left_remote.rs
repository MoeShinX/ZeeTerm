//! N1 左栏服务器切换：在双栏文件视图的左栏把「本地」换成另一台 SSH 服务器。
//!
//! 左侧服务器本体是另一个 `Entity<SftpDemo>`（`is_left_child = true`），独立管理连接、目录、
//! 对话框和传输引擎；原有的 `local: Pane` 状态原样保留，换回「本地」时直接回到原目录。
//! 左视图不能再嵌套一层左视图；左侧边栏单栏模式不显示切换入口。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ::gpui::{App, Entity, MouseButton, ScrollHandle, SharedString, Subscription, Window, px};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use zeeterm_core::model::{Group, Host};

use super::header;
use super::menu::Side;
use super::{NEXT_SFTP, Phase, SftpDemo, SftpUiEvent};
use crate::app_theme::Tokens;
use crate::i18n::{Msg, t};
use crate::icons::Ico;
use crate::main_window::host_tree::{self, TreeRow};
use crate::main_window::widgets::{ButtonLook, text_button};
use crate::typography::{Role, Typo as _};

#[derive(Clone, Copy, Debug)]
enum LeftRemoteMsg {
    Local,
    SwitchTooltip,
    PickerTitle,
    SearchPlaceholder,
    NoMatches,
    NoSshHosts,
    RightPaneBadge,
    Reconnect,
    CloseLeftPane,
    SwitchBusyPrefix,
    SwitchBusyMiddle,
    SwitchBusySuffix,
    KeepTransferring,
    CancelAndSwitch,
    LocalSubtitle,
    RelayNotice,
}

impl Msg for LeftRemoteMsg {
    fn zh(&self) -> &'static str {
        match *self {
            Self::Local => "本地",
            Self::SwitchTooltip => "切换左栏来源（本地或另一台服务器）",
            Self::PickerTitle => "选择左栏来源",
            Self::SearchPlaceholder => "搜索主机名、地址、用户名或标签…",
            Self::NoMatches => "没有匹配的 SSH 主机",
            Self::NoSshHosts => "主机库里还没有 SSH 主机",
            Self::RightPaneBadge => "右侧当前",
            Self::Reconnect => "重新连接",
            Self::CloseLeftPane => "关闭左栏",
            Self::SwitchBusyPrefix => "还有 ",
            Self::SwitchBusyMiddle => " 项与「",
            Self::SwitchBusySuffix => "」相关的传输 / 操作没完成，切换会取消它们",
            Self::KeepTransferring => "继续传输",
            Self::CancelAndSwitch => "取消并切换",
            Self::LocalSubtitle => "本机文件系统",
            Self::RelayNotice => {
                "默认经本机中转。两台服务器之间已配置免密登录时，可以右键选择直传。"
            }
        }
    }

    fn en(&self) -> &'static str {
        match *self {
            Self::Local => "Local",
            Self::SwitchTooltip => "Switch left pane source (Local or another server)",
            Self::PickerTitle => "Choose Left Pane Source",
            Self::SearchPlaceholder => "Search host name, address, username, or tag…",
            Self::NoMatches => "No matching SSH hosts",
            Self::NoSshHosts => "No SSH hosts in the host vault yet",
            Self::RightPaneBadge => "Right pane",
            Self::Reconnect => "Reconnect",
            Self::CloseLeftPane => "Close Left Pane",
            Self::SwitchBusyPrefix => "",
            Self::SwitchBusyMiddle => " unfinished transfer / operation(s) involve \"",
            Self::SwitchBusySuffix => "\"; switching will cancel them",
            Self::KeepTransferring => "Keep Transferring",
            Self::CancelAndSwitch => "Cancel and Switch",
            Self::LocalSubtitle => "Local filesystem",
            Self::RelayNotice => {
                "Transfers relay through this computer by default. When passwordless SSH login is configured between the two servers, right-click to choose Direct Transfer."
            }
        }
    }
}

/// 左栏选中的目标：本地或某台 SSH 主机。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LeftTarget {
    Local,
    Host { id: i64, label: String },
}

/// 挂在父 `SftpDemo` 里的左侧服务器视图。
pub(super) struct LeftRemote {
    pub(super) host_id: i64,
    pub(super) host_label: String,
    pub(super) view_id: u64,
    pub(super) view: Entity<SftpDemo>,
    /// 与左视图共享的未完成工作计数，供父视图 `unfinished(&self)` 无 `cx` 同步读取。
    pub(super) unfinished: Arc<AtomicUsize>,
    /// 上一次同步到父状态栏的左视图状态文案（去重，避免每帧覆盖父状态栏）。
    last_seen_status: String,
    /// 上一次看到的左视图传输行数（有新增任务时自动展开底部统一队列）。
    last_seen_transfers: usize,
    _observe: Subscription,
    _events: Subscription,
}

/// 切换左侧服务器时如果还有未完成任务，先弹确认条。
pub(super) struct LeftSwitchPrompt {
    pub(super) target: LeftTarget,
    pub(super) unfinished: usize,
    pub(super) from_label: String,
}

/// 左栏主机选择器状态（打开时持有快照和搜索输入框）。
pub(super) struct LeftPickerState {
    groups: Vec<Group>,
    hosts: Vec<Host>,
    search: Entity<InputState>,
    query: String,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// 选择器列表里的一行（纯数据，便于单元测试）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PickerRow {
    Local,
    Group {
        name: String,
        depth: usize,
    },
    Ungrouped,
    Host {
        id: i64,
        name: String,
        subtitle: String,
        depth: usize,
    },
}

fn host_subtitle(host: &Host) -> String {
    let addr = if host.port == 22 {
        host.host.clone()
    } else {
        format!("{}:{}", host.host, host.port)
    };
    if host.username.trim().is_empty() {
        addr
    } else {
        format!("{}@{addr}", host.username)
    }
}

/// 按主机树现有分组与排序规则生成左栏选择器行：
/// 1. 第一项固定是「本地」（搜索词为空或命中「本地」/ `local` 时保留）；
/// 2. 只保留 SSH 主机（`host.supports_sftp()`），过滤掉 Telnet / 串口等非 SSH 主机；
/// 3. 不展示不含任何可见 SSH 主机的空分组；所有有匹配主机的分组默认展开。
pub(super) fn ssh_picker_rows(groups: &[Group], hosts: &[Host], query: &str) -> Vec<PickerRow> {
    let ssh_hosts: Vec<Host> = hosts
        .iter()
        .filter(|h| h.protocol.supports_sftp())
        .cloned()
        .collect();
    let trimmed = query.trim();
    let lowered = trimmed.to_lowercase();
    let show_local = lowered.is_empty()
        || LeftRemoteMsg::Local.zh().contains(&lowered)
        || LeftRemoteMsg::Local.en().to_lowercase().contains(&lowered)
        || LeftRemoteMsg::LocalSubtitle.zh().contains(&lowered)
        || LeftRemoteMsg::LocalSubtitle
            .en()
            .to_lowercase()
            .contains(&lowered);

    let mut rows = Vec::new();
    if show_local {
        rows.push(PickerRow::Local);
    }
    if ssh_hosts.is_empty() {
        return rows;
    }

    // 全部展开，让用户打开列表就能直接点到任何分组里的 SSH 主机。
    let mut expanded: BTreeSet<String> = BTreeSet::new();
    expanded.insert(host_tree::UNGROUPED_KEY.to_owned());
    for g in groups {
        expanded.insert(host_tree::group_key(Some(g.id)));
    }

    let filter = host_tree::tree_filter(groups, &ssh_hosts, trimmed, false);
    let host_by_id: HashMap<i64, &Host> = ssh_hosts.iter().map(|h| (h.id, h)).collect();
    let tree_rows = host_tree::visible_rows(groups, &ssh_hosts, filter.as_ref(), &expanded, false);

    // 只保留有可见 SSH 主机的分组（过滤掉本身不含 SSH 主机的空分组）。
    let non_empty_groups: HashSet<i64> = match &filter {
        Some(f) => f
            .counts
            .iter()
            .filter_map(|(&id, &count)| (count > 0).then_some(id))
            .collect(),
        None => host_tree::totals_by_group(groups, &ssh_hosts)
            .into_iter()
            .filter_map(|(id, count)| (count > 0).then_some(id))
            .collect(),
    };

    for row in tree_rows {
        match row {
            TreeRow::All { .. } | TreeRow::Divider => {}
            TreeRow::Group {
                id,
                name,
                depth,
                count,
                ..
            } => {
                if count > 0 && non_empty_groups.contains(&id) {
                    rows.push(PickerRow::Group { name, depth });
                }
            }
            TreeRow::Ungrouped { count, .. } => {
                if count > 0 {
                    rows.push(PickerRow::Ungrouped);
                }
            }
            TreeRow::Host { id, depth } => {
                if let Some(host) = host_by_id.get(&id) {
                    rows.push(PickerRow::Host {
                        id: host.id,
                        name: host.name.clone(),
                        subtitle: host_subtitle(host),
                        depth,
                    });
                }
            }
        }
    }
    rows
}

fn load_picker_catalog() -> (Vec<Group>, Vec<Host>) {
    let Ok(db) = crate::host_db::open_database() else {
        return (Vec::new(), Vec::new());
    };
    let groups = db.group_list().unwrap_or_default();
    let hosts = db.host_list().unwrap_or_default();
    (groups, hosts)
}

impl SftpDemo {
    /// 作为另一个 `SftpDemo` 的左侧服务器子视图创建：只显示自己的远端栏，不嵌套左栏，
    /// 如果与右侧是同一台主机则直接复用右侧已连上的连接，否则通过 `factory_for_host`
    /// 复用连接池里的终端连接或走现有认证流程。
    pub(super) fn new_left_child(
        window: &mut Window,
        cx: &mut Context<Self>,
        host_id: i64,
        host_label: String,
        factory: Option<Arc<crate::ssh_backend::SshSessionFactory>>,
        dock: bool,
        fixture: bool,
    ) -> Self {
        let n = NEXT_SFTP.fetch_add(1, Ordering::Relaxed);
        let mut child = Self::new(
            window,
            cx,
            host_id,
            format!("sftp-left-child-{n}"),
            factory,
            None,
        );
        child.host_label = host_label;
        child.is_left_child = true;
        child.local_hidden = true;
        child.dock = dock;
        child.follow = false;
        if fixture && !child.fixture {
            child.fixture = true;
            child.phase = Phase::Ready;
            let dir = "/srv/www".to_owned();
            let rows = super::fixture::entries(&dir);
            child.set_remote_listing(dir, rows, super::model::NavMode::Visit, None);
        }
        child
    }

    /// 左侧边栏单栏模式开关（由 `MainWindow::sync_docks` 同步）：单栏时不显示左栏切换入口。
    pub fn set_sidebar_single(&mut self, single: bool, cx: &mut Context<Self>) {
        if self.sidebar_single != single {
            self.sidebar_single = single;
            if single {
                self.left_picker = None;
            }
            cx.notify();
        }
    }

    /// 左栏当前打开的远端服务器主机 id（没有就是 `None`，表示左栏是本地）。
    pub fn left_remote_host_id(&self) -> Option<i64> {
        self.left_remote.as_ref().map(|left| left.host_id)
    }

    /// 同步左侧服务器对应终端的可用状态（供左侧工具栏「在终端中打开」使用）。
    pub(crate) fn set_left_terminal_state(
        &mut self,
        state: zeeterm_core::sftp::terminal_cd::TerminalTargetState,
        cx: &mut Context<Self>,
    ) {
        if let Some(left) = &self.left_remote {
            left.view
                .update(cx, |view, cx| view.set_terminal_state(state, cx));
        }
    }

    /// 当前是否处于「左栏为服务器」状态。
    pub(super) fn has_left_remote(&self) -> bool {
        self.left_remote.is_some()
    }

    /// 左侧服务器的实体引用（若有）。
    pub(super) fn left_remote_entity(&self) -> Option<Entity<SftpDemo>> {
        self.left_remote.as_ref().map(|left| left.view.clone())
    }

    /// 是否允许显示左栏切换入口（左子视图与左侧边栏单栏模式不显示）。
    pub(super) fn can_switch_left(&self) -> bool {
        !self.is_left_child && !self.sidebar_single
    }

    /// 同步 `unfinished_atomic`（所有会影响 `unfinished_work()` 的位置调用）。
    pub(super) fn sync_unfinished_atomic(&self) {
        self.unfinished_atomic
            .store(self.unfinished_work(), Ordering::Relaxed);
    }

    /// 与当前左栏服务器相关的未完成任务数（两个方向都算）：
    /// - 左视图自己引擎里的未完成传输、删除、压缩/解压；
    /// - 父视图（右栏）引擎里源来自左视图的未完成跨主机传输。
    pub(super) fn left_related_unfinished(&self, cx: &App) -> usize {
        let Some(left) = &self.left_remote else {
            return 0;
        };
        let left_own = left.view.read(cx).unfinished_work();
        let peer_id = super::paste::peer_name(left.view_id);
        let right_from_left = self
            .transfers
            .iter()
            .filter(|row| {
                row.direct.is_none()
                    && !row.state.is_terminal()
                    && row.peer.as_ref().is_some_and(|peer| peer.name == peer_id)
            })
            .count();
        let right_direct_from_left = self.count_direct_unfinished_from_peer(left.view_id, cx);
        left_own + right_from_left + right_direct_from_left
    }

    /// 打开左栏来源选择器（从主机库读 SSH 主机和分组）。
    pub(super) fn open_left_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_switch_left() {
            return;
        }
        let (groups, hosts) = load_picker_catalog();
        self.open_left_picker_with(groups, hosts, window, cx);
    }

    /// 使用指定的主机和分组快照打开左栏选择器（测试与调试夹具也可以直接调用）。
    pub(super) fn open_left_picker_with(
        &mut self,
        groups: Vec<Group>,
        hosts: Vec<Host>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_switch_left() {
            return;
        }
        let search = cx
            .new(|cx| InputState::new(window, cx).placeholder(t(LeftRemoteMsg::SearchPlaceholder)));
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe(&search, |_this, _input, cx| cx.notify()));
        subscriptions.push(cx.subscribe(&search, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                if let Some(picker) = &mut this.left_picker
                    && picker.query != text
                {
                    picker.query = text;
                    cx.notify();
                }
            }
        }));
        let focus = search.read(cx).focus_handle(cx);
        self.left_picker = Some(LeftPickerState {
            groups,
            hosts,
            search,
            query: String::new(),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn close_left_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.left_picker.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// 用户在选择器里点了一个目标：如果当前左栏服务器有未完成任务，先弹确认条；否则直接切换。
    pub(super) fn request_left_target(
        &mut self,
        target: LeftTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_switch_left() {
            return;
        }
        self.left_picker = None;
        let same = match (&self.left_remote, &target) {
            (None, LeftTarget::Local) => true,
            (Some(left), LeftTarget::Host { id, .. }) => left.host_id == *id,
            _ => false,
        };
        if same {
            self.left_switch_prompt = None;
            cx.notify();
            return;
        }
        let unfinished = self.left_related_unfinished(cx);
        if unfinished > 0 {
            let from_label = self
                .left_remote
                .as_ref()
                .map(|l| l.host_label.clone())
                .unwrap_or_default();
            self.left_switch_prompt = Some(LeftSwitchPrompt {
                target,
                unfinished,
                from_label: from_label.clone(),
            });
            self.warn(format!(
                "{}{unfinished}{}{from_label}{}",
                t(LeftRemoteMsg::SwitchBusyPrefix),
                t(LeftRemoteMsg::SwitchBusyMiddle),
                t(LeftRemoteMsg::SwitchBusySuffix),
            ));
            cx.notify();
            return;
        }
        self.apply_left_target(target, window, cx);
    }

    /// 确认条点「继续传输」：保持当前左栏不变。
    pub(super) fn cancel_left_switch(&mut self, cx: &mut Context<Self>) {
        if self.left_switch_prompt.take().is_some() {
            cx.notify();
        }
    }

    /// 确认条点「取消并切换」：取消两个方向与旧左栏相关的任务，然后切到新目标。
    pub(super) fn confirm_left_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.left_switch_prompt.take() else {
            return;
        };
        if let Some(left) = &self.left_remote {
            let peer_id = super::paste::peer_name(left.view_id);
            let left_view_id = left.view_id;
            let cancel_ids: Vec<_> = self
                .transfers
                .iter()
                .filter(|row| {
                    row.direct.is_none()
                        && !row.state.is_terminal()
                        && row.peer.as_ref().is_some_and(|peer| peer.name == peer_id)
                })
                .map(|row| row.id)
                .collect();
            for id in cancel_ids {
                self.cancel_transfer(id, cx);
            }
            let direct_cancel_ids: Vec<_> = self
                .transfers
                .iter()
                .filter(|row| {
                    row.direct.as_ref().is_some_and(|m| m.state.is_unfinished())
                        && self
                            .direct_jobs
                            .get(&row.id)
                            .is_some_and(|ctrl| ctrl.source_clip.view == left_view_id)
                })
                .map(|row| row.id)
                .collect();
            for id in direct_cancel_ids {
                self.cancel_direct_transfer(id, cx);
            }
        }
        self.apply_left_target(prompt.target, window, cx);
    }

    /// 真正执行左栏切换（关闭旧左视图、按需建立新左视图；换回本地时原 `local` 栏状态不动）。
    pub(super) fn apply_left_target(
        &mut self,
        target: LeftTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.left_picker = None;
        self.left_switch_prompt = None;
        self.shutdown_left_remote(cx);
        match target {
            LeftTarget::Local => {
                // 原 `self.local` 状态一直在内存里，换回本地直接恢复原目录与选区。
                self.focus_pane(Side::Local, window, cx);
                cx.notify();
            }
            LeftTarget::Host { id, label } => {
                // 若和右侧是同一台主机且右侧连接仍活着，直接复用已有连接不重新握手；
                // 否则传 `None`，由 `load_first` → `factory_for_host` 复用连接池里的终端连接或走认证流程。
                let reuse_factory = (id == self.host_id)
                    .then(|| {
                        self.factory
                            .as_ref()
                            .filter(|f| !f.connection().is_closed())
                            .cloned()
                    })
                    .flatten();
                let dock = self.dock;
                let fixture = self.fixture;
                let host_label = if label.trim().is_empty() {
                    super::engine::host_label(id)
                } else {
                    label
                };
                let label_for_child = host_label.clone();
                let child = cx.new(|cx| {
                    SftpDemo::new_left_child(
                        window,
                        cx,
                        id,
                        label_for_child,
                        reuse_factory,
                        dock,
                        fixture,
                    )
                });
                self.attach_left_child(id, host_label, child.clone(), cx);
                child.update(cx, |view, cx| view.focus_pane(Side::Remote, window, cx));
            }
        }
    }

    /// 挂接一个已经建好的左栏子视图（正式切换和离线测试共用）。
    pub(super) fn attach_left_child(
        &mut self,
        host_id: i64,
        host_label: String,
        child: Entity<SftpDemo>,
        cx: &mut Context<Self>,
    ) {
        let parent_weak = cx.entity().downgrade();
        child.update(cx, |c, _| {
            c.parent_peer = Some(parent_weak);
        });
        let (view_id, unfinished, initial_status, initial_transfers) = {
            let read = child.read(cx);
            (
                read.view_id,
                Arc::clone(&read.unfinished_atomic),
                read.status.clone(),
                read.transfers.len(),
            )
        };
        let observe = cx.observe(&child, |this, child, cx| {
            let (status, is_err, transfers_len) = {
                let c = child.read(cx);
                (c.status.clone(), c.status_is_error, c.transfers.len())
            };
            if let Some(left) = &mut this.left_remote
                && left.view.entity_id() == child.entity_id()
            {
                if transfers_len > left.last_seen_transfers {
                    this.queue_open = true;
                }
                left.last_seen_transfers = transfers_len;
                if status != left.last_seen_status && !status.is_empty() {
                    left.last_seen_status = status.clone();
                    let label = left.host_label.clone();
                    let formatted = format!("{label} · {status}");
                    if is_err {
                        this.warn(formatted);
                    } else {
                        this.say(formatted);
                    }
                }
            }
            this.show_relay_notice_once(cx);
            cx.notify();
        });
        let events = cx.subscribe(&child, |_this, _child, event: &SftpUiEvent, cx| {
            cx.emit(event.clone());
        });
        self.left_remote = Some(LeftRemote {
            host_id,
            host_label,
            view_id,
            view: child,
            unfinished,
            last_seen_status: initial_status,
            last_seen_transfers: initial_transfers,
            _observe: observe,
            _events: events,
        });
        self.show_relay_notice_once(cx);
        cx.notify();
    }

    /// 左栏第一次连上另一台服务器时，说一句文件要经本机中转（每个视图只说一次）。
    ///
    /// 等左栏读出首个目录再说：连接过程里状态栏一直在变，说早了马上被「N 项」盖掉，连不上时又会
    /// 盖掉错误。左右是同一台时在服务器上直接复制，不经过本机，不说。
    fn show_relay_notice_once(&mut self, cx: &App) {
        if self.relay_notice_shown {
            return;
        }
        let Some(left) = &self.left_remote else {
            return;
        };
        let child = left.view.read(cx);
        if child.phase != Phase::Ready {
            return;
        }
        let same_server = match (&child.channel, &self.channel) {
            (Some(left), Some(right)) => left.server_key() == right.server_key(),
            _ => left.host_id == self.host_id,
        };
        if same_server {
            return;
        }
        self.relay_notice_shown = true;
        self.say(t(LeftRemoteMsg::RelayNotice));
    }

    /// 左右都是服务器时，键盘在哪一栏（列表或过滤框），哪一栏就是当前栏；键盘在别处时保持原样。
    /// 两栏各是一个视图、各自的 `focused_side` 都是远端栏，只看它会两边都画成选中。
    pub(super) fn sync_left_active(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(left) = self.left_remote_entity() else {
            return;
        };
        let has_keyboard = |view: &SftpDemo, cx: &App| {
            view.remote.focus.is_focused(window)
                || view
                    .remote
                    .filter_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
        };
        if has_keyboard(left.read(cx), cx) {
            self.left_active = true;
        } else if has_keyboard(self, cx) {
            self.left_active = false;
        }
        let active = self.left_active;
        left.update(cx, |view, _| view.left_active = active);
    }

    /// `side` 是不是当前栏（画选中边框和行光标）。
    pub(super) fn is_active_pane(&self, side: Side) -> bool {
        if self.is_left_child {
            self.left_active
        } else if self.has_left_remote() {
            side == Side::Remote && !self.left_active
        } else {
            self.focused_side == side
        }
    }

    /// 关闭并移除左侧服务器视图（不改动 `self.local`）。
    pub(super) fn shutdown_left_remote(&mut self, cx: &mut Context<Self>) {
        if let Some(left) = self.left_remote.take() {
            left.view.update(cx, |view, cx| view.shutdown_embedded(cx));
        }
    }

    /// 左侧服务器子视图里的对话框（如有），渲染到父视图顶层居中。
    pub(super) fn render_left_dialog(
        &mut self,
        tokens: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let left_view = self.left_remote.as_ref()?.view.clone();
        left_view.update(cx, |child, cx| child.render_dialog(tokens, window, cx))
    }

    /// 左栏顶部的来源切换条：「本地 ▾」或「<状态点> <主机名> ▾」（窄栏截断 + 悬停全名）。
    pub(super) fn render_left_pane_header(
        &self,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let hover = tokens.hover;
        let text = tokens.text;
        let (label, tip, dot_color, left_down) = match &self.left_remote {
            None => (
                t(LeftRemoteMsg::Local).to_owned(),
                t(LeftRemoteMsg::SwitchTooltip).to_owned(),
                None,
                false,
            ),
            Some(left) => {
                let child = left.view.read(cx);
                let phase = child.phase;
                let phase_text = header::phase_label(phase);
                let tip = format!("{} · {phase_text}", left.host_label);
                (
                    left.host_label.clone(),
                    tip,
                    Some(header::phase_color(phase, tokens)),
                    child.is_down(),
                )
            }
        };
        let open_entity = entity.clone();
        let close_entity = entity.clone();
        let reconnect_entity = self.left_remote.as_ref().map(|l| l.view.clone());
        let trigger = h_flex()
            .id("sftp-left-source-trigger")
            .min_w_0()
            .max_w_full()
            .px_2()
            .py_0p5()
            .gap_1p5()
            .items_center()
            .rounded_full()
            .cursor_pointer()
            .bg(tokens.subtle)
            .typo(Role::Caption, tokens)
            .text_color(tokens.text)
            .hover(move |style| style.bg(hover).text_color(text))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(match dot_color {
                Some(color) => div()
                    .size(px(8.0))
                    .flex_none()
                    .rounded_full()
                    .bg(color)
                    .into_any_element(),
                None => Icon::new(Ico::Monitor)
                    .size_3p5()
                    .text_color(tokens.text_muted)
                    .into_any_element(),
            })
            .child(div().min_w_0().truncate().child(label))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size_3()
                    .flex_none()
                    .text_color(tokens.text_muted),
            )
            .on_click(move |_, window, cx| {
                open_entity.update(cx, |this, cx| this.open_left_picker(window, cx));
            });

        h_flex()
            .h(px(30.0))
            .flex_none()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(tokens.border)
            .bg(tokens.surface)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .child(trigger),
            )
            .when_some(
                left_down.then_some(reconnect_entity).flatten(),
                |bar, view| {
                    bar.child(
                        Button::new("sftp-left-reconnect")
                            .ghost()
                            .compact()
                            .icon(Icon::new(Ico::RotateCcw))
                            .tooltip(t(LeftRemoteMsg::Reconnect))
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| {
                                    this.reconnect(cx);
                                });
                            }),
                    )
                },
            )
            .child(
                Button::new("sftp-close-local-pane")
                    .ghost()
                    .compact()
                    .icon(Icon::new(IconName::Close))
                    .tooltip(t(LeftRemoteMsg::CloseLeftPane))
                    .on_click(move |_, _, cx| {
                        close_entity.update(cx, |this, cx| this.toggle_local_pane(true, cx));
                    }),
            )
            .into_any_element()
    }

    /// 右栏顶部的精简主机标识条（双栏展开时与左栏来源切换条对齐，停靠模式也一眼分清左右主机）。
    pub(super) fn render_right_pane_header(&self, tokens: &Tokens) -> AnyElement {
        let phase_text = header::phase_label(self.phase);
        let tip = format!("{} · {phase_text}", self.host_label);
        h_flex()
            .id("sftp-right-source-header")
            .h(px(30.0))
            .flex_none()
            .px_2()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(tokens.border)
            .bg(tokens.surface)
            .typo(Role::Caption, tokens)
            .text_color(tokens.text)
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(
                div()
                    .size(px(8.0))
                    .flex_none()
                    .rounded_full()
                    .bg(header::phase_color(self.phase, tokens)),
            )
            .child(div().min_w_0().truncate().child(self.host_label.clone()))
            .into_any_element()
    }

    /// 左栏来源切换确认条（还有未完成任务时显示）。
    pub(super) fn render_left_switch_bar(
        &self,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.left_switch_prompt.as_ref()?;
        let keep_entity = cx.entity();
        let switch_entity = cx.entity();
        Some(
            h_flex()
                .id("sftp-left-switch-bar")
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(tokens.border)
                .child(div().flex_1().typo(Role::Body, tokens).child(format!(
                    "{}{}{}{}{}",
                    t(LeftRemoteMsg::SwitchBusyPrefix),
                    prompt.unfinished,
                    t(LeftRemoteMsg::SwitchBusyMiddle),
                    prompt.from_label,
                    t(LeftRemoteMsg::SwitchBusySuffix),
                )))
                .child(
                    Button::new("sftp-left-switch-keep")
                        .label(t(LeftRemoteMsg::KeepTransferring))
                        .compact()
                        .on_click(move |_, _, cx| {
                            keep_entity.update(cx, |this, cx| this.cancel_left_switch(cx));
                        }),
                )
                .child(
                    Button::new("sftp-left-switch-confirm")
                        .label(t(LeftRemoteMsg::CancelAndSwitch))
                        .compact()
                        .on_click(move |_, window, cx| {
                            switch_entity
                                .update(cx, |this, cx| this.confirm_left_switch(window, cx));
                        }),
                )
                .into_any_element(),
        )
    }

    /// 左栏主机选择列表浮层（整个视图居中，避免窄栏裁切）。
    pub(super) fn render_left_picker(
        &self,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let picker = self.left_picker.as_ref()?;
        let entity = cx.entity();
        let close_scrim = entity.clone();
        let close_key = entity.clone();
        let close_btn = entity.clone();
        let rows = ssh_picker_rows(&picker.groups, &picker.hosts, &picker.query);
        let current_left_host = self.left_remote.as_ref().map(|l| l.host_id);
        let right_host = self.host_id;
        let has_any_ssh = picker.hosts.iter().any(|h| h.protocol.supports_sftp());
        let hover = tokens.hover;
        let accent = tokens.accent;
        let accent_soft = tokens.accent_soft;

        let list_items: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(idx, row)| match row {
                PickerRow::Local => {
                    let selected = current_left_host.is_none();
                    let pick = entity.clone();
                    h_flex()
                        .id(("sftp-picker-local", idx))
                        .h(px(36.0))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(crate::app_theme::CONTROL_RADIUS))
                        .cursor_pointer()
                        .when(selected, |d| d.bg(accent_soft))
                        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                        .child(
                            Icon::new(Ico::Monitor)
                                .size_4()
                                .flex_none()
                                .text_color(if selected { accent } else { tokens.text_muted }),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .typo(Role::ItemName, tokens)
                                        .child(t(LeftRemoteMsg::Local)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typo(Role::Caption, tokens)
                                        .text_color(tokens.text_muted)
                                        .child(t(LeftRemoteMsg::LocalSubtitle)),
                                ),
                        )
                        .when(selected, |d| {
                            d.child(Icon::new(IconName::Check).size_3p5().text_color(accent))
                        })
                        .on_click(move |_, window, cx| {
                            pick.update(cx, |this, cx| {
                                this.request_left_target(LeftTarget::Local, window, cx);
                            });
                        })
                        .into_any_element()
                }
                PickerRow::Group { name, depth } => h_flex()
                    .id(("sftp-picker-group", idx))
                    .pt_2()
                    .pb_0p5()
                    .pl(px(8.0 + depth as f32 * 14.0))
                    .pr_2()
                    .gap_1p5()
                    .items_center()
                    .typo(Role::FieldLabel, tokens)
                    .text_color(tokens.text_muted)
                    .child(Icon::new(Ico::Folder).size_3().flex_none())
                    .child(div().min_w_0().truncate().child(name))
                    .into_any_element(),
                PickerRow::Ungrouped => h_flex()
                    .id(("sftp-picker-ungrouped", idx))
                    .pt_2()
                    .pb_0p5()
                    .pl(px(8.0))
                    .pr_2()
                    .typo(Role::FieldLabel, tokens)
                    .text_color(tokens.text_muted)
                    .child(host_tree::ungrouped_label())
                    .into_any_element(),
                PickerRow::Host {
                    id,
                    name,
                    subtitle,
                    depth,
                } => {
                    let selected = current_left_host == Some(id);
                    let is_right = id == right_host;
                    let pick = entity.clone();
                    let target_name = name.clone();
                    h_flex()
                        .id(("sftp-picker-host", idx))
                        .h(px(36.0))
                        .pl(px(12.0 + depth as f32 * 14.0))
                        .pr_2p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(crate::app_theme::CONTROL_RADIUS))
                        .cursor_pointer()
                        .when(selected, |d| d.bg(accent_soft))
                        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                        .child(
                            Icon::new(Ico::Server)
                                .size_3p5()
                                .flex_none()
                                .text_color(if selected { accent } else { tokens.text_muted }),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .typo(Role::ItemName, tokens)
                                                .child(name),
                                        )
                                        .when(is_right, |row| {
                                            row.child(
                                                div()
                                                    .flex_none()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(tokens.subtle)
                                                    .typo(Role::Caption, tokens)
                                                    .text_color(tokens.text_muted)
                                                    .child(t(LeftRemoteMsg::RightPaneBadge)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typo(Role::Caption, tokens)
                                        .text_color(tokens.text_muted)
                                        .child(subtitle),
                                ),
                        )
                        .when(selected, |d| {
                            d.child(Icon::new(IconName::Check).size_3p5().text_color(accent))
                        })
                        .on_click(move |_, window, cx| {
                            pick.update(cx, |this, cx| {
                                this.request_left_target(
                                    LeftTarget::Host {
                                        id,
                                        label: target_name.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            });
                        })
                        .into_any_element()
                }
            })
            .collect();

        let empty_note = if list_items.is_empty() {
            Some(
                div()
                    .p_3()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .child(if !has_any_ssh {
                        t(LeftRemoteMsg::NoSshHosts)
                    } else {
                        t(LeftRemoteMsg::NoMatches)
                    }),
            )
        } else {
            None
        };

        Some(
            div()
                .id("sftp-left-picker-scrim")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(super::view_dialogs::dialog_scrim_color())
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    close_scrim.update(cx, |this, cx| this.close_left_picker(window, cx));
                })
                .on_key_down(move |event, window, cx| {
                    if !event.keystroke.modifiers.modified() && event.keystroke.key == "escape" {
                        close_key.update(cx, |this, cx| this.close_left_picker(window, cx));
                        cx.stop_propagation();
                    }
                })
                .child(
                    v_flex()
                        .id("sftp-left-picker-card")
                        .w(px(360.0))
                        .max_w_full()
                        .max_h(px(460.0))
                        .m_2()
                        .p_3()
                        .gap_2()
                        .rounded(px(crate::app_theme::PANEL_RADIUS))
                        .bg(tokens.background)
                        .border_1()
                        .border_color(tokens.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .typo(Role::ItemName, tokens)
                                        .child(t(LeftRemoteMsg::PickerTitle)),
                                )
                                .child(
                                    text_button(
                                        "sftp-left-picker-close",
                                        SharedString::from("×"),
                                        ButtonLook::Ghost,
                                        move |_, window, cx| {
                                            close_btn.update(cx, |this, cx| {
                                                this.close_left_picker(window, cx)
                                            });
                                        },
                                    )
                                    .compact(),
                                ),
                        )
                        .child(
                            Input::new(&picker.search).prefix(
                                Icon::new(IconName::Search)
                                    .size_3p5()
                                    .text_color(tokens.text_muted),
                            ),
                        )
                        .child(
                            div()
                                .id("sftp-left-picker-list")
                                .flex_1()
                                .min_h_0()
                                .max_h(px(340.0))
                                .overflow_y_scroll()
                                .track_scroll(&picker.scroll)
                                .child(
                                    v_flex().gap_0p5().children(list_items).children(empty_note),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(any(test, debug_assertions))]
pub(super) fn relay_notice_text() -> &'static str {
    t(LeftRemoteMsg::RelayNotice)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use ::gpui::AppContext as _;
    use zeeterm_core::model::{AuthMethod, Group, Host, Protocol, ProtocolSettings, ProxyMode};
    use zeeterm_core::sftp::transfer::backend::TransferChannelProvider;
    use zeeterm_core::sftp::transfer::{Direction, TransferState};
    use zeeterm_core::sftp::{SftpChannel, SftpError};
    use zeeterm_core::ssh::BoxFuture;

    use super::{LeftTarget, PickerRow, ssh_picker_rows};
    use crate::sftp::paste::PeerRef;
    use crate::sftp::{Phase, SftpDemo, TransferRow};

    struct DummyProvider;
    impl TransferChannelProvider for DummyProvider {
        fn channel<'a>(&'a self) -> BoxFuture<'a, Result<Arc<SftpChannel>, SftpError>> {
            Box::pin(async { Err(SftpError::Remote("dummy".to_owned())) })
        }
    }

    fn group(id: i64, name: &str, parent_id: Option<i64>, sort: i64) -> Group {
        Group {
            id,
            name: name.to_owned(),
            parent_id,
            sort,
        }
    }

    fn host(id: i64, name: &str, group_id: Option<i64>, protocol: Protocol) -> Host {
        let settings = ProtocolSettings {
            protocol,
            ..Default::default()
        };
        Host {
            id,
            name: name.to_owned(),
            host: format!("10.0.0.{id}"),
            port: 22,
            username: "deploy".to_owned(),
            auth_method: AuthMethod::Password,
            identity_id: None,
            group_id,
            tags: Vec::new(),
            jump_host_id: None,
            proxy_id: None,
            proxy_mode: ProxyMode::Default,
            protocol: settings,
            sort: 0,
            legacy_algorithms: false,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn test_sftp_view(
        window: &mut ::gpui::Window,
        cx: &mut ::gpui::Context<SftpDemo>,
        host_id: i64,
        label: &str,
    ) -> SftpDemo {
        let mut view = SftpDemo::new_embedded(window, cx, host_id, None, false);
        view.fixture = true;
        view.phase = Phase::Ready;
        view.host_label = label.to_owned();
        view.local_hidden = false;
        view
    }

    #[test]
    fn picker_lists_local_first_then_ssh_only_hosts_in_group_order() {
        let groups = vec![group(1, "Prod", None, 1), group(2, "EmptyNonSsh", None, 2)];
        let hosts = vec![
            host(10, "web-1", Some(1), Protocol::Ssh),
            host(11, "switch-telnet", Some(2), Protocol::Telnet),
            host(12, "console-serial", None, Protocol::Serial),
            host(13, "db-1", None, Protocol::Ssh),
        ];
        let rows = ssh_picker_rows(&groups, &hosts, "");
        assert_eq!(rows.first(), Some(&PickerRow::Local));
        // Telnet / Serial 主机和只含非 SSH 主机的分组都不出现。
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r, PickerRow::Host { id, .. } if *id == 11 || *id == 12))
        );
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r, PickerRow::Group { name, .. } if name == "EmptyNonSsh"))
        );
        // Prod 分组里的 web-1 和未分组里的 db-1 都在。
        assert!(
            rows.iter()
                .any(|r| matches!(r, PickerRow::Group { name, .. } if name == "Prod"))
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r, PickerRow::Host { id: 10, .. }))
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r, PickerRow::Host { id: 13, .. }))
        );
    }

    #[test]
    fn picker_search_filters_by_host_name_group_and_local() {
        let groups = vec![group(1, "Prod", None, 1), group(2, "Staging", None, 2)];
        let hosts = vec![
            host(10, "web-1", Some(1), Protocol::Ssh),
            host(11, "db-1", Some(2), Protocol::Ssh),
        ];
        let by_host = ssh_picker_rows(&groups, &hosts, "web");
        assert_eq!(by_host.len(), 2); // Group Prod + Host web-1 (Local 不匹配 "web")
        assert!(
            by_host
                .iter()
                .any(|r| matches!(r, PickerRow::Host { id: 10, .. }))
        );

        let by_group = ssh_picker_rows(&groups, &hosts, "staging");
        assert!(
            by_group
                .iter()
                .any(|r| matches!(r, PickerRow::Host { id: 11, .. }))
        );
        assert!(
            !by_group
                .iter()
                .any(|r| matches!(r, PickerRow::Host { id: 10, .. }))
        );

        let by_local = ssh_picker_rows(&groups, &hosts, "local");
        assert_eq!(by_local, vec![PickerRow::Local]);
    }

    #[::gpui::test]
    fn switching_left_to_server_and_back_preserves_local_dir_and_blocks_nesting(
        cx: &mut ::gpui::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| test_sftp_view(window, cx, 101, "db-1"));
        let original_local_dir = "/tmp/my-local-dir".to_owned();
        cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.local.path = original_local_dir.clone();
                this.request_left_target(
                    LeftTarget::Host {
                        id: 202,
                        label: "web-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            let read = view.read(cx);
            assert!(read.has_left_remote());
            assert_eq!(read.left_remote_host_id(), Some(202));
            assert_eq!(
                read.local.path, original_local_dir,
                "切到服务器时保留本地路径"
            );
            // 左子视图禁止嵌套，且自己没有左栏。
            let child = read.left_remote_entity().expect("left child");
            let child_read = child.read(cx);
            assert!(child_read.is_left_child);
            assert!(!child_read.can_switch_left());
            assert!(!child_read.has_left_remote());

            // 可以选右侧同一台主机。
            view.update(cx, |this, cx| {
                this.request_left_target(
                    LeftTarget::Host {
                        id: 101,
                        label: "db-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(view.read(cx).left_remote_host_id(), Some(101));

            // 切回本地：原来的本地路径完好无损。
            view.update(cx, |this, cx| {
                this.request_left_target(LeftTarget::Local, window, cx);
            });
            let read = view.read(cx);
            assert!(!read.has_left_remote());
            assert_eq!(read.local.path, original_local_dir);
        });
    }

    #[::gpui::test]
    fn switching_left_with_unfinished_tasks_prompts_and_handles_both_directions(
        cx: &mut ::gpui::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| test_sftp_view(window, cx, 101, "db-1"));
        let provider: Arc<dyn TransferChannelProvider> = Arc::new(DummyProvider);
        cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.request_left_target(
                    LeftTarget::Host {
                        id: 202,
                        label: "web-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            let (child, left_view_id) = {
                let r = view.read(cx);
                let l = r.left_remote.as_ref().expect("left");
                (l.view.clone(), l.view_id)
            };
            // 右传左（在左子视图引擎里）1 项 + 左传右（在父视图引擎里，peer 指向左视图）1 项。
            child.update(cx, |c, _| {
                c.transfers.push(TransferRow::new(
                    9001,
                    "a.bin".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/r/a.bin".to_owned(),
                    "/l/a.bin".to_owned(),
                ));
                c.sync_install_state();
            });
            view.update(cx, |this, _| {
                let mut row = TransferRow::new(
                    9002,
                    "b.bin".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/l/b.bin".to_owned(),
                    "/r/b.bin".to_owned(),
                );
                row.peer = Some(PeerRef {
                    name: crate::sftp::paste::peer_name(left_view_id),
                    server_key: "u@web-1:22".to_owned(),
                    provider: Arc::downgrade(&provider),
                    source_slot: None,
                });
                this.transfers.push(row);
                this.sync_install_state();
            });

            assert_eq!(view.read(cx).unfinished(), 2);
            assert_eq!(view.read(cx).left_related_unfinished(cx), 2);

            // 尝试切换回本地：应当先弹确认条，不直接切换。
            view.update(cx, |this, cx| {
                this.request_left_target(LeftTarget::Local, window, cx);
            });
            assert!(view.read(cx).has_left_remote(), "有未完成任务不能静默切换");
            assert_eq!(
                view.read(cx)
                    .left_switch_prompt
                    .as_ref()
                    .map(|p| p.unfinished),
                Some(2)
            );

            // 点「继续传输」：留在原服务器，确认条消失。
            view.update(cx, |this, cx| this.cancel_left_switch(cx));
            assert!(view.read(cx).has_left_remote());
            assert!(view.read(cx).left_switch_prompt.is_none());

            // 再次请求并点「取消并切换」：切换回本地，左视图被收尾。
            view.update(cx, |this, cx| {
                this.request_left_target(LeftTarget::Local, window, cx);
                this.confirm_left_switch(window, cx);
            });
            assert!(!view.read(cx).has_left_remote());
            assert_eq!(child.read(cx).unfinished_atomic.load(Ordering::Relaxed), 0);
        });
    }

    #[::gpui::test]
    fn lifecycle_forwards_dock_rebind_sidebar_clone_and_shutdown(cx: &mut ::gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| test_sftp_view(window, cx, 101, "db-1"));
        cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.request_left_target(
                    LeftTarget::Host {
                        id: 202,
                        label: "web-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            let child = view.read(cx).left_remote_entity().expect("child");

            // set_dock_layout 透传给左视图。
            view.update(cx, |this, cx| this.set_dock_layout(true, cx));
            assert!(child.read(cx).dock);
            view.update(cx, |this, cx| this.set_dock_layout(false, cx));
            assert!(!child.read(cx).dock);

            // rebind_window 透传给左视图且关闭选择器。
            let old_ime = child.read(cx).ime_key.clone();
            view.update(cx, |this, cx| {
                this.open_left_picker_with(Vec::new(), Vec::new(), window, cx);
                assert!(this.left_picker.is_some());
                this.rebind_window(window, cx);
            });
            assert!(view.read(cx).left_picker.is_none());
            assert_ne!(child.read(cx).ime_key, old_ime);

            // 左侧边栏单栏模式关闭切换入口。
            view.update(cx, |this, cx| this.set_sidebar_single(true, cx));
            assert!(!view.read(cx).can_switch_left());
            view.update(cx, |this, cx| this.set_sidebar_single(false, cx));
            assert!(view.read(cx).can_switch_left());

            // 复制标签总是从本地开始，不带走左栏服务器。
            let spec = view.read(cx).clone_spec().expect("clone_spec");
            let cloned = cx.new(|cx| SftpDemo::new_clone(window, cx, spec));
            assert!(!cloned.read(cx).has_left_remote());

            // 左子视图上有未完成任务时，shutdown_embedded 一并收尾。
            child.update(cx, |c, _| {
                c.transfers.push(TransferRow::new(
                    9003,
                    "c.bin".to_owned(),
                    Direction::Download,
                    None,
                    "/a".to_owned(),
                    "/b".to_owned(),
                ));
                c.sync_install_state();
            });
            assert_eq!(view.read(cx).unfinished(), 1);
            view.update(cx, |this, cx| this.shutdown_embedded(cx));
            assert!(!view.read(cx).has_left_remote());
            assert_eq!(view.read(cx).unfinished(), 0);
            assert_eq!(child.read(cx).unfinished_atomic.load(Ordering::Relaxed), 0);

            // 左子视图里删除只针对远端，不碰本地文件。
            let tmp = tempfile::tempdir().expect("tempdir");
            let local_file = tmp.path().join("keep.txt");
            std::fs::write(&local_file, b"keep").expect("write");
            child.update(cx, |c, _| {
                c.local.path = tmp.path().display().to_string();
                let mut row = TransferRow::new(
                    9004,
                    "done.bin".to_owned(),
                    Direction::Download,
                    None,
                    "/a".to_owned(),
                    "/b".to_owned(),
                );
                row.state = TransferState::Done;
                c.transfers.push(row);
            });
            assert!(local_file.exists());
        });
    }

    #[::gpui::test]
    fn cross_pane_drag_and_menu_transfer_keep_clipboard_and_guard_dir_switch(
        cx: &mut ::gpui::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (right, cx) = cx.add_window_view(|window, cx| test_sftp_view(window, cx, 101, "db-1"));
        let (other_tab, _) =
            cx.add_window_view(|window, cx| test_sftp_view(window, cx, 303, "ops-1"));
        cx.update(|window, cx| {
            // 先在应用内剪贴板放一条哨兵内容，验证拖放与右键传输绝不覆盖剪贴板。
            crate::sftp::clip::set(crate::sftp::clip::ClipContent {
                side: crate::sftp::menu::Side::Remote,
                items: vec![crate::sftp::clip::ClipItem {
                    path: "/keep/sentinel.txt".to_owned(),
                    is_dir: false,
                }],
                source: crate::sftp::clip::ClipSource {
                    view: 999,
                    server_key: Some("u@sentinel:22".to_owned()),
                    provider: None,
                    source_slot: None,
                    direct_slot: None,
                    host_label: Some("sentinel".to_owned()),
                },
            });

            right.update(cx, |this, cx| {
                this.remote.path = "/data".to_owned();
                this.request_left_target(
                    LeftTarget::Host {
                        id: 202,
                        label: "web-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            let left = right.read(cx).left_remote_entity().expect("left child");
            let file_on_left = crate::sftp::model::Entry {
                name: "app.tar.gz".to_owned(),
                path: "/srv/app.tar.gz".to_owned(),
                kind: crate::sftp::model::EntryKind::File,
                target_kind: None,
                link_target: None,
                size: Some(128),
                mtime: None,
                permissions: None,
                owner: None,
                hidden: false,
                name_is_utf8: true,
            };
            left.update(cx, |l, _| {
                l.remote.path = "/srv".to_owned();
                l.remote.rows = vec![file_on_left.clone()];
            });
            other_tab.update(cx, |o, _| {
                o.remote.path = "/ops".to_owned();
                o.remote.rows = vec![crate::sftp::model::Entry {
                    path: "/ops/script.sh".to_owned(),
                    name: "script.sh".to_owned(),
                    ..file_on_left.clone()
                }];
            });

            // 双服务器菜单上下文：左栏「传到右侧」、右栏「传到左侧」、都不显示「下载到本地」。
            let left_menu = left
                .read(cx)
                .menu_context_with_peer(crate::sftp::menu::Side::Remote, cx);
            assert!(left_menu.hide_local_download);
            assert_eq!(
                left_menu.peer_transfer.as_ref().map(|p| (
                    p.to_right,
                    p.target_host.as_str(),
                    p.target_dir.as_str()
                )),
                Some((true, "db-1", "/data"))
            );
            let right_menu = right
                .read(cx)
                .menu_context_with_peer(crate::sftp::menu::Side::Remote, cx);
            assert!(right_menu.hide_local_download);
            assert_eq!(
                right_menu.peer_transfer.as_ref().map(|p| (
                    p.to_right,
                    p.target_host.as_str(),
                    p.target_dir.as_str()
                )),
                Some((false, "web-1", "/srv"))
            );

            // 目标正在切换目录时，拖放和右键都会被拒绝并给出切换中提示。
            let drag_from_left = left.update(cx, |l, cx| {
                l.drag_payload(cx, crate::sftp::menu::Side::Remote, "/srv/app.tar.gz")
            });
            right.update(cx, |r, cx| {
                r.remote.loading = true;
                r.remote.pending_path = Some("/data/next".to_owned());
                r.drop_pane_drag(crate::sftp::menu::Side::Remote, None, &drag_from_left, cx);
            });
            assert_eq!(
                right.read(cx).status,
                crate::i18n::t(crate::sftp::SftpMsg::OpsRemoteDirSwitching)
            );
            // 落到具体子目录行上（onto = Some）不被当前目录切换拦住，而是进入 start_paste（夹具无通道报未连上）。
            right.update(cx, |r, cx| {
                r.drop_pane_drag(
                    crate::sftp::menu::Side::Remote,
                    Some("/data/sub".to_owned()),
                    &drag_from_left,
                    cx,
                );
            });
            assert_eq!(
                right.read(cx).status,
                crate::i18n::t(crate::sftp::SftpMsg::NotConnectedYet)
            );

            // 跨标签拖动（other_tab → right）：同样走唯一入口，不碰剪贴板。
            let drag_from_other = other_tab.update(cx, |o, cx| {
                o.drag_payload(cx, crate::sftp::menu::Side::Remote, "/ops/script.sh")
            });
            right.update(cx, |r, cx| {
                r.remote.loading = false;
                r.remote.pending_path = None;
                r.status.clear();
                r.drop_pane_drag(crate::sftp::menu::Side::Remote, None, &drag_from_other, cx);
            });
            assert_eq!(
                right.read(cx).status,
                crate::i18n::t(crate::sftp::SftpMsg::NotConnectedYet)
            );

            // 右键「传到右侧」走同一个入口。
            right.update(cx, |r, _| r.status.clear());
            left.update(cx, |l, cx| {
                l.run_menu_action(
                    crate::sftp::menu::Side::Remote,
                    crate::sftp::menu::MenuAction::TransferToRight,
                    vec![file_on_left.clone()],
                    false,
                    window,
                    cx,
                );
            });
            assert_eq!(
                right.read(cx).status,
                crate::i18n::t(crate::sftp::SftpMsg::NotConnectedYet)
            );

            // 剪贴板里的哨兵内容完好无损。
            let clip_after = crate::sftp::clip::get().expect("clipboard must stay intact");
            assert_eq!(clip_after.items.len(), 1);
            assert_eq!(clip_after.items[0].path, "/keep/sentinel.txt");
            crate::sftp::clip::clear();

            // 切回本地后菜单恢复正常「下载到本地」。
            right.update(cx, |r, cx| {
                r.request_left_target(LeftTarget::Local, window, cx);
            });
            let restored_menu = right
                .read(cx)
                .menu_context_with_peer(crate::sftp::menu::Side::Remote, cx);
            assert!(!restored_menu.hide_local_download);
            assert!(restored_menu.peer_transfer.is_none());
        });
    }

    #[::gpui::test]
    fn relay_notice_fires_once_and_route_text_prefixes_hosts(cx: &mut ::gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| test_sftp_view(window, cx, 101, "db-1"));
        cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.request_left_target(
                    LeftTarget::Host {
                        id: 202,
                        label: "web-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                view.read(cx).status,
                crate::i18n::t(super::LeftRemoteMsg::RelayNotice)
            );
            assert!(view.read(cx).relay_notice_shown);

            // 再切到另一台服务器不再重复覆盖成中转提示。
            view.update(cx, |this, cx| {
                this.say("custom status");
                this.request_left_target(
                    LeftTarget::Host {
                        id: 203,
                        label: "web-2".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            assert_ne!(
                view.read(cx).status,
                crate::i18n::t(super::LeftRemoteMsg::RelayNotice)
            );
        });

        // 队列路径格式：跨主机带主机名，普通传输不带。
        let mut cross = TransferRow::new(
            1,
            "a".to_owned(),
            Direction::RemoteCopy,
            None,
            "/srv/a".to_owned(),
            "/data/a".to_owned(),
        );
        cross.source_host = Some("web-1".to_owned());
        cross.target_host = Some("db-1".to_owned());
        assert_eq!(cross.route_text(), "web-1:/srv/a → db-1:/data/a");
        assert_eq!(cross.shown_target_with_host(), "db-1:/data/a");

        let plain = TransferRow::new(
            2,
            "b".to_owned(),
            Direction::Upload,
            None,
            "/local/b".to_owned(),
            "/remote/b".to_owned(),
        );
        assert_eq!(plain.route_text(), "/local/b → /remote/b");
    }

    #[::gpui::test]
    fn unified_queue_routes_actions_clears_both_sides_and_surfaces_left_status(
        cx: &mut ::gpui::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| test_sftp_view(window, cx, 101, "db-1"));
        cx.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.request_left_target(
                    LeftTarget::Host {
                        id: 202,
                        label: "web-1".to_owned(),
                    },
                    window,
                    cx,
                );
            });
            let left = view.read(cx).left_remote_entity().expect("left child");

            // 右视图 1 条 Done + 1 条 Failed；左视图 1 条 Done + 1 条 Failed（全局唯一 id）。
            view.update(cx, |r, _| {
                let mut done = TransferRow::new(
                    5001,
                    "r-done.txt".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/l/r-done.txt".to_owned(),
                    "/r/r-done.txt".to_owned(),
                );
                done.state = TransferState::Done;
                let mut fail = TransferRow::new(
                    5002,
                    "r-fail.txt".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/l/r-fail.txt".to_owned(),
                    "/r/r-fail.txt".to_owned(),
                );
                fail.state = TransferState::Failed("net err".to_owned());
                r.transfers.push(done);
                r.transfers.push(fail);
            });
            left.update(cx, |l, cx| {
                let mut done = TransferRow::new(
                    5003,
                    "l-done.txt".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/r/l-done.txt".to_owned(),
                    "/l/l-done.txt".to_owned(),
                );
                done.state = TransferState::Done;
                let mut fail = TransferRow::new(
                    5004,
                    "l-fail.txt".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/r/l-fail.txt".to_owned(),
                    "/l/l-fail.txt".to_owned(),
                );
                fail.state = TransferState::Failed("disk full".to_owned());
                l.transfers.push(done);
                l.transfers.push(fail);
                cx.notify();
            });

            // 1. 移除左视图的失败行（5004）：精确转给左视图，右视图不受影响。
            view.update(cx, |r, cx| r.remove_transfer(5004, cx));
            assert_eq!(left.read(cx).transfers.len(), 1);
            assert_eq!(left.read(cx).transfers[0].id, 5003);
            assert_eq!(view.read(cx).transfers.len(), 2);

            // 2. 清除历史：左右两边的 Done（5001、5003）同时清掉，失败行（5002）保留。
            view.update(cx, |r, cx| r.clear_finished(cx));
            assert!(left.read(cx).transfers.is_empty(), "左视图的历史也应被清除");
            assert_eq!(view.read(cx).transfers.len(), 1);
            assert_eq!(view.read(cx).transfers[0].id, 5002);

            // 3. 左视图出错状态通过 observe 透出到父状态栏，并标明主机名。
            left.update(cx, |l, cx| {
                l.warn("permission denied");
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|_window, cx| {
            let left = view.read(cx).left_remote_entity().expect("left child");
            assert!(view.read(cx).status_is_error);
            assert!(
                view.read(cx).status.contains("web-1")
                    && view.read(cx).status.contains("permission denied"),
                "status={}",
                view.read(cx).status
            );

            // 4. 两边同时有同名冲突时渲染不会崩，且一次只显示一个冲突面板。
            let make_conflict = |id: u64, target: &str| crate::sftp::engine::ConflictPrompt {
                id,
                info: zeeterm_core::sftp::transfer::ConflictInfo {
                    job: id,
                    direction: Direction::RemoteCopy,
                    source: target.to_owned(),
                    target: target.to_owned(),
                    source_size: Some(10),
                    target_size: Some(20),
                    source_mtime: None,
                    target_mtime: None,
                    can_resume: false,
                    suggested_target: format!("{target}-copy"),
                    batch: None,
                },
            };
            view.update(cx, |r, _| {
                r.conflicts.push_back(make_conflict(1, "/data/dup.txt"));
            });
            left.update(cx, |l, _| {
                l.conflicts.push_back(make_conflict(2, "/srv/dup.txt"));
            });
            assert_eq!(view.read(cx).conflicts.len(), 1);
            assert_eq!(left.read(cx).conflicts.len(), 1);
        });
        // 触发一次完整绘制，验证合并队列、主机标签提示条和冲突面板均正常渲染。
        cx.run_until_parked();
    }

    #[test]
    fn identical_paths_on_two_hosts_always_read_from_source_peer() {
        struct Named(&'static str);
        impl TransferChannelProvider for Named {
            fn channel<'a>(&'a self) -> BoxFuture<'a, Result<Arc<SftpChannel>, SftpError>> {
                let who = self.0;
                Box::pin(async move { Err(SftpError::Remote(format!("host:{who}"))) })
            }
        }
        use zeeterm_core::sftp::transfer::backend::{SftpEndpoints, TransferEndpoints};
        let target: Arc<dyn TransferChannelProvider> = Arc::new(Named("target-db"));
        let source: Arc<dyn TransferChannelProvider> = Arc::new(Named("source-web"));
        let endpoints = SftpEndpoints::new(target);
        endpoints.register_peer("view-left", source);
        let rt = crate::ssh_backend::runtime().expect("runtime");
        let err = rt
            .block_on(endpoints.pair(
                Direction::RemoteCopy,
                Some("view-left"),
                "/srv/same.txt",
                "/srv/same.txt",
                "owner",
            ))
            .err()
            .expect("dummy provider fails when opening source channel")
            .to_string();
        assert!(
            err.contains("host:source-web"),
            "同名同路径跨主机复制必须从源主机读，实际={err}"
        );
        assert!(!err.contains("host:target-db"), "不能读目标主机：{err}");
    }
}
