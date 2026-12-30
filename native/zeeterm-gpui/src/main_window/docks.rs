// Adapted from Netcatty components/SftpSidePanel.tsx (via ui/src/components/sftp/SftpDockPanel.tsx)
//! 终端右侧的 AI 面板、文件（SFTP）停靠面板，以及 SFTP 主视图标签（0.2.14 `App.tsx` 的 `DockRow`、
//! `SftpDockPanel.tsx`、`SftpTabView.tsx`）。
//!
//! - AI 面板：每个窗口一个对话（`Entity<AgentChatDemo>`，嵌在面板里的紧凑形态），在第一条消息发出时
//!   锚定到当时聚焦窗格的主机，切标签 / 切分屏焦点都不换对话、不改目标（规则在 `anchor`）；之前的对话在历史里。
//! - 文件面板：跟随当前终端标签的主机，一台主机一个文件视图（`Entity<SftpDemo>`，停靠布局：远端在上、
//!   本地在下）；开的时候复用终端那条已认证连接。「在新标签中打开」把同一个视图挪到主视图标签里
//!   （连接和两栏目录原样带过去）。
//! - 三块同屏的宽度按 `dock_layout` 分配；宽度可拖、双击恢复，记在设置表里。
//! - 退出时进行中的传输 / AI 回合走同一个确认（`close_guard`，数据来自 `install_state` 登记）。

use crate::typography::UiTextXs as _;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use ::gpui::{Entity, MouseButton, SharedString, Window, px};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::MainWindow;
use super::anchor::Focus;
use super::bar_settings;
use super::close_guard;
use super::dock_layout::{self, DockLayout};
use super::modal::{Confirm, ConfirmAction, Modal};
use super::nav::MainView;
use super::panel_width::{self, DragStart, PanelKind};
use super::sidebar_files::SidePage;
use crate::agent_chat::{AgentChatDemo, AgentChatEvent, EmbedContext};
use crate::agent_host::HostTarget;
use crate::app_theme::Tokens;
use crate::i18n::{Msg, t};
use crate::icons::Ico;
use crate::settings::SftpDockSide;
use crate::sftp::SftpDemo;
use crate::ssh_backend::SshSessionFactory;
use crate::typography::{Role, Typo as _};

/// 面板标题区（图标 + 标题）的最小宽度：英文标题比中文长，右边的余额条 / 用量一多，标题会被挤成
/// "…"。有了这个下限，面板拖到最窄（`PANEL_MIN`）时也还能读到标题，不够的空间由右边的指示器让出来。
const DOCK_TITLE_MIN_WIDTH: f32 = 112.0;
/// AI 面板窄于这个宽度时，标题栏的余额提示只留按钮（文字放进悬停提示）。
const AI_HEADER_NARROW_WIDTH: f32 = 360.0;

/// 本文件（AI / 文件停靠面板、SFTP 标签）的界面文案。SFTP、AI 这类名字两个语言下写法相同；
/// 主机名、协议名、文件名来自用户或远端，照原样显示。
#[derive(Clone, Copy, Debug)]
pub(super) enum DockMsg {
    AiOnlyInTerminal,
    FileOnlyInTerminal,
    TooNarrow,
    AskAiCollapsedFiles,
    AllowAll,
    CancelAndClose,
    Quit,
    SftpNotConnected,
    AiAssistant,
    FilePanelTitle,
    /// 传给 `ssh_only_notice` 的功能名（后面直接接「仅 SSH 主机可用」）。
    FilePanelFeature,
    ShowLocalBar,
    HideLocalBar,
    LocalBar,
    OpenInNewTab,
    NonSshPrefix,
    NonSshSuffix,
    NoHostRecord,
    OpeningSftp,
    CloseAiPanel,
    CloseFilePanel,
    CloseTab,
    MoveToFileWindow,
    Reconnect,
    AskAiPromptPrefix,
    DockBesideTerminal,
    DockTip,
    DockNoTerminal,
    DockPanelBusy,
    Close,
}

impl Msg for DockMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::AiOnlyInTerminal => "AI 面板只在终端标签下可用",
            Self::FileOnlyInTerminal => "文件面板只在终端标签下可用",
            Self::TooNarrow => "窗口太窄，放不下两个面板：已收起 AI 面板",
            Self::AskAiCollapsedFiles => "窗口太窄，放不下两个面板：已收起文件面板以显示 AI",
            Self::AllowAll => "全部放行",
            Self::CancelAndClose => "取消并关闭",
            Self::Quit => "退出",
            Self::SftpNotConnected => "这个 SFTP 还没连上，连上之后再移",
            Self::AiAssistant => "AI 助手",
            Self::FilePanelTitle => "文件",
            Self::FilePanelFeature => "文件面板",
            Self::ShowLocalBar => "显示本地栏",
            Self::HideLocalBar => "隐藏本地栏",
            Self::LocalBar => "本地",
            Self::OpenInNewTab => "在新标签中打开",
            Self::NonSshPrefix => "这是一台 ",
            Self::NonSshSuffix => " 主机，文件面板仅 SSH 主机可用。",
            Self::NoHostRecord => "这个终端没有主机记录（快速连接）或还没连主机，不能用文件面板。",
            Self::OpeningSftp => "正在打开 SFTP…",
            Self::CloseAiPanel => "关闭 AI 面板",
            Self::CloseFilePanel => "关闭文件面板",
            Self::CloseTab => "关闭标签",
            Self::MoveToFileWindow => "移到文件窗口",
            Self::Reconnect => "重新连接",
            Self::DockBesideTerminal => "并排到终端",
            Self::DockTip => "把当前标签并排到这台主机的终端右侧（连接和传输不中断）",
            Self::DockNoTerminal => {
                "这台主机没有打开的终端标签，没法并排（面板必须挂在终端标签上）"
            }
            Self::DockPanelBusy => {
                "这台主机的终端标签右侧的文件面板里还有传输在进行，先等它们结束再并排"
            }
            Self::Close => "关闭",
            Self::AskAiPromptPrefix => "请帮我解释和分析下面这段终端输出：",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::AiOnlyInTerminal => "The AI panel is only available in terminal tabs",
            Self::FileOnlyInTerminal => "The file panel is only available in terminal tabs",
            Self::TooNarrow => {
                "The window is too narrow for both panels; the AI panel was collapsed"
            }
            Self::AskAiCollapsedFiles => {
                "The window is too narrow for both panels; the file panel was collapsed to show AI"
            }
            Self::AllowAll => "Allow All",
            Self::CancelAndClose => "Cancel and Close",
            Self::Quit => "Quit",
            Self::SftpNotConnected => {
                "This SFTP session is not connected yet; move it after it connects"
            }
            Self::AiAssistant => "AI Assistant",
            Self::FilePanelTitle => "Files",
            Self::FilePanelFeature => "File panel — ",
            Self::ShowLocalBar => "Show Local Pane",
            Self::HideLocalBar => "Hide Local Pane",
            Self::LocalBar => "Local",
            Self::OpenInNewTab => "Open in New Tab",
            Self::NonSshPrefix => "This is a ",
            Self::NonSshSuffix => " host; the file panel is only available for SSH hosts.",
            Self::NoHostRecord => {
                "This terminal has no host record (quick connect) or is not connected to a host, so the file panel is unavailable."
            }
            Self::OpeningSftp => "Opening SFTP…",
            Self::CloseAiPanel => "Close AI Panel",
            Self::CloseFilePanel => "Close File Panel",
            Self::CloseTab => "Close Tab",
            Self::MoveToFileWindow => "Move to File Window",
            Self::Reconnect => "Reconnect",
            Self::DockBesideTerminal => "Dock Beside Terminal",
            Self::DockTip => {
                "Dock this tab beside this host's terminal (the connection and transfers keep running)"
            }
            Self::DockNoTerminal => {
                "This host has no open terminal tab to dock beside (the panel has to sit on a terminal tab)"
            }
            Self::DockPanelBusy => {
                "The file panel beside this host's terminal still has transfers running; wait for them to finish first"
            }
            Self::Close => "Close",
            Self::AskAiPromptPrefix => "Please explain and analyze this terminal output:",
        }
    }
}

/// 「问 AI」预填提示的最大字符数：防止选中整屏超大日志把输入框卡死。
const ASK_AI_MAX_CHARS: usize = 8000;

/// 将终端选中的输出包装成发给 AI 面板的预填提示；空白文本返回空串。
pub(super) fn format_ask_ai_prompt(selected: &str) -> String {
    let trimmed = selected.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body: String = if trimmed.chars().count() > ASK_AI_MAX_CHARS {
        let mut s: String = trimmed.chars().take(ASK_AI_MAX_CHARS).collect();
        s.push_str("\n…");
        s
    } else {
        trimmed.to_owned()
    };
    let fence = if body.contains("```") { "~~~~" } else { "```" };
    format!(
        "{}\n{fence}\n{body}\n{fence}\n",
        t(DockMsg::AskAiPromptPrefix)
    )
}

/// 「并排到终端」被拒绝的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockRefusal {
    /// 这台主机没有终端标签（面板必须挂在终端标签上；不会自己开新终端）。
    NoTerminal,
    /// 那个终端标签的面板里已经有这台主机的另一个视图，而且还有传输在跑。
    PanelBusy,
}

impl DockRefusal {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::NoTerminal => t(DockMsg::DockNoTerminal),
            Self::PanelBusy => t(DockMsg::DockPanelBusy),
        }
    }
}

/// 「并排到终端」按钮 / 菜单项的字和悬停提示（文件窗口标题栏、文件窗口标签右键、主窗口文件标签右键共用）。
pub(crate) fn dock_label() -> &'static str {
    t(DockMsg::DockBesideTerminal)
}

/// 「重新连接」（SFTP 标签右键、文件窗口标签右键、面板标题栏共用的字）。
pub(crate) fn reconnect_label() -> &'static str {
    t(DockMsg::Reconnect)
}

pub(crate) fn dock_tip() -> &'static str {
    t(DockMsg::DockTip)
}

/// 这台主机的视图该挂到哪个终端标签上：有激活的终端标签并且就是这台主机的，用它；
/// 否则用这台主机的第一个终端标签；没有就是 `None`。`tabs` 是（标签号，聚焦窗格的主机）。
pub(crate) fn pick_dock_tab(
    tabs: &[(u64, Option<i64>)],
    active: Option<u64>,
    host_id: i64,
) -> Option<u64> {
    let of_host = |(_, host): &&(u64, Option<i64>)| *host == Some(host_id);
    active
        .filter(|active| tabs.iter().filter(of_host).any(|(id, _)| id == active))
        .or_else(|| tabs.iter().find(of_host).map(|(id, _)| *id))
}

/// 完整的路由：选标签；该标签的面板里已经有这台主机的**另一个**视图时（`docks.sftp` 一台主机一个视图），
/// 它还有传输在跑就拒绝，没有就换成这个（旧的收尾）。`existing_unfinished`：已有的另一个视图的未完成工作数
/// （`None` = 没有，或者就是同一个视图）。
pub(crate) fn dock_route(
    tabs: &[(u64, Option<i64>)],
    active: Option<u64>,
    host_id: i64,
    existing_unfinished: Option<usize>,
) -> Result<u64, DockRefusal> {
    let tab = pick_dock_tab(tabs, active, host_id).ok_or(DockRefusal::NoTerminal)?;
    match existing_unfinished {
        Some(unfinished) if unfinished > 0 => Err(DockRefusal::PanelBusy),
        _ => Ok(tab),
    }
}

/// 主视图里的一个 SFTP 标签。
pub struct SftpTab {
    pub id: u64,
    pub host_id: i64,
    pub title: String,
    pub view: Entity<SftpDemo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockKind {
    Ai,
    Sftp,
}

pub struct DockState {
    pub ai_open: bool,
    /// 开着文件面板的终端标签（标签 id）。开关按标签记：在 A 开了，新开的标签 B 默认不开，
    /// 切回 A 还在。AI 面板的 `ai_open` 仍是全窗口一个值，不在这里。
    sftp_dock_tabs: HashSet<u64>,
    /// 面板里的对话：每个窗口一个，不随标签切换换对话（对话在第一条消息发出时锚定到当时的主机，
    /// 见 `anchor`）。第一次开面板时建，之后一直留着（面板关了、标签全关了对话也还在）。
    pub ai: Option<Entity<AgentChatDemo>>,
    /// 每台主机一个停靠用的文件视图（主机 id → 视图）。
    pub sftp: HashMap<i64, Entity<SftpDemo>>,
    pub sftp_tabs: Vec<SftpTab>,
    /// 主视图现在显示的 SFTP 标签；`None` = 显示终端。
    pub active_sftp: Option<u64>,
    /// 主视图里的编辑器标签（远端文件编辑），和 SFTP 标签并列。
    pub editor_tabs: Vec<super::editor_tabs::EditorTab>,
    /// 主视图现在显示的编辑器标签；`None` = 不是编辑器。
    pub active_editor: Option<u64>,
    next_tab: u64,
    pub drag: Option<(DockKind, DragStart)>,
    pub ai_live: Option<f32>,
    pub sftp_live: Option<f32>,
    /// 开着概览面板的终端标签：和文件面板一样按标签记，切到别的标签默认是关的（11-03 用户要求）。
    overview_tabs: HashSet<u64>,
    /// 概览面板「进程」一节现在看哪一档（CPU / 内存）；进程管理对话框打开时用它当默认分段。
    pub overview_procs: zeeterm_core::ssh::ProcMode,
    /// 概览面板左边缘正在被拖：按下时的指针和宽度，以及拖动过程中的临时宽度（松手才写设置表）。
    pub overview_drag: Option<DragStart>,
    pub overview_live: Option<f32>,
    /// 概览面板内容区的滚动位置（驱动脚本截图时把下面的几节滚进视野）。
    pub overview_scroll: ::gpui::ScrollHandle,
    pub net: VecDeque<(f64, f64)>,
    net_host: Option<i64>,
    net_revision: u64,
    /// 跟随终端目录：后台那次探测的结果（主机 id，终端目录）送回来的通道、有没有在探测、上次探测的时间。
    follow_rx: Option<std::sync::mpsc::Receiver<(i64, Option<String>)>>,
    follow_in_flight: bool,
    follow_last: Option<std::time::Instant>,
    /// 左侧边栏现在停在哪一页（只有「停靠位置」选了左侧边栏才会是「文件」，V2-U46；不持久化）。
    pub(super) side_page: SidePage,
    /// 上一个节拍看到的「停靠位置」设置：和现在的比，变了就做切换收尾（`None` = 还没看过，启动时不触发）。
    pub(super) dock_side_seen: Option<SftpDockSide>,
    /// 已订阅 `SftpUiEvent` 的文件视图（按实体 id 去重，视图回收或移走时自动清理）。
    sftp_subs: HashMap<::gpui::EntityId, Subscription>,
}

impl Default for DockState {
    fn default() -> Self {
        Self {
            ai_open: false,
            sftp_dock_tabs: HashSet::new(),
            ai: None,
            sftp: HashMap::new(),
            sftp_tabs: Vec::new(),
            active_sftp: None,
            editor_tabs: Vec::new(),
            active_editor: None,
            next_tab: 1,
            drag: None,
            ai_live: None,
            sftp_live: None,
            overview_tabs: HashSet::new(),
            overview_procs: zeeterm_core::ssh::ProcMode::Cpu,
            overview_drag: None,
            overview_live: None,
            overview_scroll: ::gpui::ScrollHandle::new(),
            net: VecDeque::new(),
            net_host: None,
            net_revision: 0,
            follow_rx: None,
            follow_in_flight: false,
            follow_last: None,
            side_page: SidePage::Hosts,
            dock_side_seen: None,
            sftp_subs: HashMap::new(),
        }
    }
}

impl DockState {
    pub fn sftp_tab_index(&self, id: u64) -> Option<usize> {
        self.sftp_tabs.iter().position(|tab| tab.id == id)
    }

    pub(super) fn next_tab_id(&mut self) -> u64 {
        let id = self.next_tab;
        self.next_tab += 1;
        id
    }

    /// 这个终端标签的文件面板开着没有；没有标签（`None`）就是没开。
    pub fn sftp_open_for(&self, tab: Option<u64>) -> bool {
        tab.is_some_and(|id| self.sftp_dock_tabs.contains(&id))
    }

    pub fn set_sftp_open_for(&mut self, tab: u64, open: bool) {
        if open {
            self.sftp_dock_tabs.insert(tab);
        } else {
            self.sftp_dock_tabs.remove(&tab);
        }
    }

    /// 关掉所有标签的右侧文件停靠标记（视图不动）：停靠位置改成左侧边栏时用。
    pub(super) fn close_all_sftp_docks(&mut self) {
        self.sftp_dock_tabs.clear();
    }

    /// 这个终端标签的概览面板开着没有；没有标签（`None`）就是没开。
    pub fn overview_open_for(&self, tab: Option<u64>) -> bool {
        tab.is_some_and(|id| self.overview_tabs.contains(&id))
    }

    pub fn set_overview_open_for(&mut self, tab: u64, open: bool) {
        if open {
            self.overview_tabs.insert(tab);
        } else {
            self.overview_tabs.remove(&tab);
        }
    }

    /// 标签关了 / 搬去别的窗口了：只留还活着的标签的记录（文件面板和概览面板都是）。
    /// 搬走的标签回来时记录已经没了，按「不开」处理（别的窗口没有停靠面板，开关带不过去）。
    pub fn forget_dead_sftp_tabs(&mut self, live: &HashSet<u64>) {
        self.sftp_dock_tabs.retain(|id| live.contains(id));
        self.overview_tabs.retain(|id| live.contains(id));
    }

    /// 终端页上现在是否画文件面板（布局计算也用这个值）。
    pub fn sftp_shown(&self, docks_available: bool, active_tab: Option<u64>) -> bool {
        docks_available && self.sftp_open_for(active_tab)
    }
}

fn panel_kind(kind: DockKind) -> PanelKind {
    match kind {
        DockKind::Ai => PanelKind::Ai,
        DockKind::Sftp => PanelKind::Sftp,
    }
}

pub(super) fn dock_icon_button(
    id: &'static str,
    icon: Icon,
    tip: &'static str,
    tokens: &Tokens,
) -> ::gpui::Stateful<Div> {
    let hover = tokens.hover;
    let text = tokens.text;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .flex_none()
        .rounded_full()
        .cursor_pointer()
        .text_color(tokens.text_muted)
        .hover(move |style| style.bg(hover).text_color(text))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .child(icon.size_4())
}

impl MainWindow {
    // ---- 开关 ----

    /// 终端页（不是 SFTP 标签）才有 AI / 文件面板。
    pub(super) fn docks_available(&self, cx: &App) -> bool {
        self.nav.view == MainView::Terminal
            && self.docks.active_sftp.is_none()
            && self.workspace.read(cx).tab_count() > 0
    }

    pub(crate) fn toggle_ai_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.docks_available(cx) {
            self.notice(t(DockMsg::AiOnlyInTerminal), window, cx);
            return;
        }
        self.docks.ai_open = !self.docks.ai_open;
        if self.docks.ai_open {
            // 打开面板：Tokenway 的余额重新取一次（最多每 60 秒一次，节流在 agent_setup::tokenway）。
            crate::agent_setup::tokenway::mark_balance_dirty();
            self.sync_tree_auto(cx);
            self.sync_docks(window, cx);
            self.enforce_dock_layout(window, cx);
        } else {
            self.sync_tree_auto(cx);
        }
        cx.notify();
    }

    /// 终端右键「问 AI」：展开 AI 面板并将选中的终端输出以代码块预填进输入框。
    /// 若文件面板也开着且两个放不下，优先收起文件面板、留下 AI 并提示一次。
    pub(crate) fn ask_ai_with_selection(
        &mut self,
        selected: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.docks_available(cx) {
            self.notice(t(DockMsg::AiOnlyInTerminal), window, cx);
            return;
        }
        let prompt = format_ask_ai_prompt(&selected);
        if prompt.is_empty() {
            return;
        }
        self.docks.ai_open = true;
        crate::agent_setup::tokenway::mark_balance_dirty();
        self.sync_tree_auto(cx);
        if self.dock_layout_now(cx).collapse_ai
            && !self.sidebar_mode(cx)
            && let Some(tab) = self.workspace.read(cx).active_tab_id()
            && self.docks.sftp_open_for(Some(tab))
        {
            self.docks.set_sftp_open_for(tab, false);
            self.sync_tree_auto(cx);
            self.notice(t(DockMsg::AskAiCollapsedFiles), window, cx);
        }
        self.sync_docks(window, cx);
        self.enforce_dock_layout(window, cx);
        if let Some(chat) = self.docks.ai.clone() {
            chat.update(cx, |chat, cx| chat.prefill_prompt(prompt, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn toggle_sftp_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 停靠位置选了左侧边栏：入口改成「展开侧边栏并切到文件页」，再按一次切回主机页（V2-U46）。
        if self.sidebar_mode(cx) {
            if !self.sidebar_entry(true, window, cx) {
                self.notice(t(DockMsg::FileOnlyInTerminal), window, cx);
            }
            return;
        }
        let was_open = self
            .docks
            .sftp_open_for(self.workspace.read(cx).active_tab_id());
        self.set_sftp_dock(!was_open, window, cx);
    }

    /// 开 / 关当前终端标签的文件面板（开着时再要求开 = 不动）。
    pub(crate) fn set_sftp_dock(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 左侧边栏模式：「打开」= 显示文件页，「关闭」= 回到主机页（只在文件页上才动）。
        if self.sidebar_mode(cx) {
            if open {
                if !self.sidebar_entry(false, window, cx) {
                    self.notice(t(DockMsg::FileOnlyInTerminal), window, cx);
                }
            } else if self.docks.side_page == SidePage::Files {
                self.show_sidebar_hosts(cx);
            }
            return;
        }
        if !self.docks_available(cx) {
            self.notice(t(DockMsg::FileOnlyInTerminal), window, cx);
            return;
        }
        // Telnet / 串口主机没有 SFTP：打开面板之前拦下来说明（已经开着的面板随时可以关）。
        let Some(tab) = self.workspace.read(cx).active_tab_id() else {
            return;
        };
        let was_open = self.docks.sftp_open_for(Some(tab));
        if was_open == open {
            return;
        }
        if open && !self.active_caps(cx).sftp {
            let host = self.workspace.read(cx).active_host_id();
            self.ssh_only_notice(host, t(DockMsg::FilePanelFeature), window, cx);
            return;
        }
        self.docks.set_sftp_open_for(tab, open);
        self.sync_tree_auto(cx);
        if open {
            self.sync_docks(window, cx);
            // 上一次连接失败后面板关掉又打开：再试一次（视图还留着，不重试就一直停在「还没连上」）。
            let host = self.workspace.read(cx).active_host_id();
            if let Some(view) = host.and_then(|host| self.docks.sftp.get(&host).cloned()) {
                view.update(cx, |view, cx| view.retry_if_failed(cx));
            }
            self.enforce_dock_layout(window, cx);
        }
        cx.notify();
    }

    // ---- 宽度 ----

    fn ai_width_stored(&self) -> f32 {
        self.docks.ai_live.unwrap_or(self.store.bars().ai_width)
    }

    fn sftp_width_stored(&self) -> f32 {
        self.docks.sftp_live.unwrap_or(self.store.bars().sftp_width)
    }

    /// 文件面板想要的宽度：用户拖过（存的宽度不是出厂默认）就用他的；没拖过，显示本地栏时取窗口内容区的
    /// 一半（够左右排两栏），只显示远端保持窄宽度。双击把手恢复的就是「没拖过」。
    fn sftp_desired_width(&self, cx: &App) -> f32 {
        let local_shown = self
            .workspace
            .read(cx)
            .active_host_id()
            .and_then(|host| self.docks.sftp.get(&host))
            .map(|view| !view.read(cx).local_hidden())
            // 视图还没建出来（刚按下快捷键的这一帧）：按设置里的「显示本地栏」估。
            .unwrap_or_else(|| self.workspace.read(cx).settings().sftp_show_local);
        panel_width::sftp_desired(
            self.sftp_width_stored(),
            local_shown,
            self.window_width,
            self.tree_reserved(),
        )
    }

    /// 当前终端页是否有右侧停靠面板（AI 或文件）打开。
    pub(super) fn has_right_dock_open(&self, cx: &App) -> bool {
        let visible = self.docks_available(cx);
        let ai_open = visible && self.docks.ai_open;
        let sftp_open = !self.sidebar_mode(cx)
            && self
                .docks
                .sftp_shown(visible, self.workspace.read(cx).active_tab_id());
        ai_open || sftp_open
    }

    /// 窗口变窄或开关右侧停靠面板时，按需要临时收起 / 自动恢复主机树（不改用户保存的 `tree.collapsed`）。
    pub(super) fn sync_tree_auto(&mut self, cx: &App) {
        let visible = self.docks_available(cx);
        let ai_open = visible && self.docks.ai_open;
        let sftp_open = !self.sidebar_mode(cx)
            && self
                .docks
                .sftp_shown(visible, self.workspace.read(cx).active_tab_id());
        let tree_width = crate::window_state::clamp_tree_width(self.tree.width, self.window_width);
        let aside_reserved = if self.panels_on_page() && self.panels.visible().is_some() {
            self.panel_width_now(self.window_width)
        } else {
            0.0
        };
        let sftp_desired = if sftp_open {
            let local_shown = self
                .workspace
                .read(cx)
                .active_host_id()
                .and_then(|host| self.docks.sftp.get(&host))
                .map(|view| !view.read(cx).local_hidden())
                .unwrap_or_else(|| self.workspace.read(cx).settings().sftp_show_local);
            panel_width::sftp_desired(
                self.sftp_width_stored(),
                local_shown,
                self.window_width,
                tree_width,
            )
        } else {
            self.sftp_width_stored()
        };
        self.tree.auto_collapse = dock_layout::update_tree_auto(
            self.tree.auto_collapse,
            dock_layout::TreeAutoInput {
                window_width: self.window_width,
                tree_width,
                aside_reserved,
                user_collapsed: self.tree.collapsed,
                tree_on_page: self.nav.view.has_sidebar(),
                ai_open,
                sftp_open,
                ai_desired: self.ai_width_stored(),
                sftp_desired,
                overview_open: visible && self.overview_open(cx),
                overview_pref: self.overview_pref(),
            },
        );
    }

    /// 主机树展开时占的宽度：算终端最少保留宽度时要先扣掉。
    pub(super) fn tree_reserved(&self) -> f32 {
        if self.tree_collapsed_now() || !self.nav.view.has_sidebar() {
            0.0
        } else {
            crate::window_state::clamp_tree_width(self.tree.width, self.window_width)
        }
    }

    pub(super) fn dock_layout_now(&self, cx: &App) -> DockLayout {
        self.frame_now(cx).docks
    }

    /// 终端页这一帧的横向分配：停靠面板宽度、概览宽度、终端区宽度（纯函数 `dock_layout::resolve`）。
    pub(super) fn frame_now(&self, cx: &App) -> dock_layout::Resolved {
        let visible = self.docks_available(cx);
        dock_layout::resolve(dock_layout::Frame {
            window_width: self.window_width,
            outer_reserved: self.tree_reserved()
                + if self.panels_on_page() && self.panels.visible().is_some() {
                    self.panel_width_now(self.window_width)
                } else {
                    0.0
                },
            ai_open: visible && self.docks.ai_open,
            // 左侧边栏模式下右侧不再有文件停靠（它的位置换成了侧边栏的文件页）。
            sftp_open: !self.sidebar_mode(cx)
                && self
                    .docks
                    .sftp_shown(visible, self.workspace.read(cx).active_tab_id()),
            ai_desired: self.ai_width_stored(),
            sftp_desired: self.sftp_desired_width(cx),
            // 服务器概览开着时先给它留出想要的宽度：概览停靠在终端右边、宽度上限要给终端
            // 留 360，窗口不大时 AI / 文件面板不先让位，它就会被挤到最小宽度以下
            // （圆环换成两列、文字截断）。概览关掉后这里归零，面板宽度原样恢复。
            overview_open: visible && self.overview_open(cx),
            overview_pref: self.overview_pref(),
        })
    }

    /// 概览面板想要的宽度（设置里存的，或拖动中的临时值）；上下限由 `dock_layout::resolve` 按
    /// 概览自己的规则夹：先按它想要的宽度给停靠面板让位，再按停靠面板实际让出的结果夹最终宽度。
    fn overview_pref(&self) -> f32 {
        self.docks
            .overview_live
            .unwrap_or(self.store.bars().overview_width)
    }

    /// 两块都开、窗口又太窄：收起 AI 面板并提示一次（窗口变宽后不自动再展开）。
    pub(super) fn enforce_dock_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tree_auto(cx);
        let layout = self.dock_layout_now(cx);
        if layout.collapse_ai && self.docks.ai_open {
            self.docks.ai_open = false;
            self.sync_tree_auto(cx);
            self.notice(t(DockMsg::TooNarrow), window, cx);
        }
    }

    /// 概览面板停靠在终端右边（终端让出宽度），它的宽度上限要给终端留出至少 360：已占着的树、侧栏、AI / 文件面板都算在内。
    pub(super) fn overview_reserved(&self, cx: &App) -> f32 {
        let layout = self.dock_layout_now(cx);
        let aside = if self.panels_on_page() && self.panels.visible().is_some() {
            self.panel_width_now(self.window_width)
        } else {
            0.0
        };
        self.tree_reserved() + aside + layout.ai_width + layout.sftp_width
    }

    pub(super) fn docks_mouse_move(
        &mut self,
        event: &::gpui::MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overview_mouse_move(event, cx) {
            return true;
        }
        let Some((kind, start)) = self.docks.drag else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.commit_dock_width(kind, cx);
            return true;
        }
        let layout = self.dock_layout_now(cx);
        let other = match kind {
            DockKind::Ai => layout.sftp_width,
            DockKind::Sftp => layout.ai_width,
        };
        let width = panel_width::dragged_width(
            panel_kind(kind),
            start,
            f32::from(event.position.x),
            self.window_width,
            self.tree_reserved() + other,
        );
        match kind {
            DockKind::Ai => self.docks.ai_live = Some(width),
            DockKind::Sftp => self.docks.sftp_live = Some(width),
        }
        cx.notify();
        true
    }

    pub(super) fn docks_mouse_up(&mut self, cx: &mut Context<Self>) {
        self.overview_mouse_up(cx);
        if let Some((kind, _)) = self.docks.drag {
            self.commit_dock_width(kind, cx);
        }
    }

    fn commit_dock_width(&mut self, kind: DockKind, cx: &mut Context<Self>) {
        self.docks.drag = None;
        let (live, key) = match kind {
            DockKind::Ai => (self.docks.ai_live.take(), PanelKind::Ai.setting_key()),
            DockKind::Sftp => (self.docks.sftp_live.take(), PanelKind::Sftp.setting_key()),
        };
        if let Some(width) = live
            && let Err(err) = self
                .store
                .write_bar_setting(|db| bar_settings::write_number(db, key, width))
        {
            tracing::warn!(%err, "保存面板宽度失败");
        }
        cx.notify();
    }

    fn reset_dock_width(&mut self, kind: DockKind, cx: &mut Context<Self>) {
        let (key, width) = match kind {
            DockKind::Ai => (PanelKind::Ai.setting_key(), PanelKind::Ai.default_width()),
            DockKind::Sftp => (
                PanelKind::Sftp.setting_key(),
                PanelKind::Sftp.default_width(),
            ),
        };
        if let Err(err) = self
            .store
            .write_bar_setting(|db| bar_settings::write_number(db, key, width))
        {
            tracing::warn!(%err, "保存面板宽度失败");
        }
        cx.notify();
    }

    // ---- 节拍：创建 / 回收面板里的实体，把上下文送进去 ----

    fn host_targets(&self) -> Vec<HostTarget> {
        self.store
            .hosts()
            .iter()
            .map(|host| {
                let mut target =
                    HostTarget::plain(host.id, host.name.clone(), host.username.clone());
                // Telnet / 串口主机：列在对话里但不能当目标，原因和工具桥给的是同一句。
                target.refusal = host.protocol.ai_exec_refusal();
                target
            })
            .collect()
    }

    /// 每个节拍送给 AI 面板的上下文：当前标签聚焦窗格、还开着终端的主机和终端。主机按「这个窗口里还有
    /// 标签（含分屏里没聚焦的、已断开的）」加「全进程的终端登记表里有」（别的窗口里的标签）算。
    fn ai_context(&self, hosts: Vec<HostTarget>, cx: &App) -> EmbedContext {
        let ws = self.workspace.read(cx);
        let registry = crate::ai_terminals::terminals();
        let mut open_hosts = ws.pane_host_ids();
        open_hosts.extend(registry.open_host_ids());
        let focus = match ws.active_host_id() {
            Some(id) => self.store.host(id).map(|host| Focus::Host {
                id: host.id,
                name: host.name.clone(),
                refusal: host.protocol.ai_exec_refusal(),
            }),
            None => ws
                .active_quick()
                .map(|(terminal, label)| Focus::Quick { terminal, label }),
        };
        EmbedContext {
            focus,
            open_hosts,
            open_terminals: registry.open_terminal_ids(),
            hosts,
        }
    }

    pub(super) fn sync_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 设置里换了停靠位置：先收尾（关 / 开右侧停靠标记、换侧边栏的页），下面建视图按新位置走。
        self.on_dock_side_changed(cx);
        // AI 终端登记表：聚焦窗格每个节拍标一次（幂等），AI 把「这台主机的焦点终端」认成它。
        if let Some(id) = self.workspace.read(cx).active_terminal_id() {
            crate::ai_terminals::terminals().mark_focused(&id);
        }
        // AI 卡片上点了「查看终端」：切到那个终端所在的标签（目标还没连上的，切到这台主机的标签）。
        if let Some((target, session)) = crate::agent_setup::take_view_terminal_request() {
            self.show_view(MainView::Terminal, window, cx);
            self.workspace.update(cx, |ws, cx| {
                let found = session
                    .as_deref()
                    .is_some_and(|session| ws.select_terminal(session, cx));
                if !found
                    && let Some(host_id) = zeeterm_core::ai::protocol::parse_host_target_id(&target)
                {
                    ws.select_host_tab(host_id, cx);
                }
            });
        }
        // AI 面板里点了「重新连接 <主机>」：为绑定的主机开一个标签。
        if let Some(host_id) = crate::agent_setup::take_open_host_request() {
            self.open_host_in_new_tab(host_id, window, cx);
        }
        // 标签上的 AI 活动点：AI 在哪个终端里执行命令，那个标签亮一个点。
        let dots: Vec<(u64, bool)> = self
            .workspace
            .read(cx)
            .tab_infos()
            .iter()
            .map(|info| (info.id, info.ai_active))
            .collect();
        if dots != self.ai_dots {
            self.ai_dots = dots;
            cx.notify();
        }
        // AI 在对话里改了某台主机的记忆：主机属性里开着的记忆框跟着刷新。
        let (seen, changed) = crate::host_activity::memory_changes_since(self.memory_seen);
        self.memory_seen = seen;
        if !changed.is_empty() {
            self.refresh_memory_from_ai(&changed, window, cx);
        }
        let (tab_hosts, active_tab, active_origin) = {
            let ws = self.workspace.read(cx);
            (ws.tab_hosts(), ws.active_tab_id(), ws.active_origin())
        };
        // 主机树跟随活动标签的兜底：切标签的路径不止 `select_tab` 一条（AI 卡片「查看终端」、文件视图
        // 并回主窗口、别的窗口合并进来……），活动标签或它的主机变了而还没跟过，这里补上。
        let active_host = self.workspace.read(cx).active_host_id();
        if (active_tab, active_host) != self.followed_tab {
            self.follow_active_tab_host(active_host, cx);
        }
        let open_hosts: HashSet<i64> = tab_hosts.iter().filter_map(|(_, host)| *host).collect();
        let hosts = self.host_targets();

        // AI 面板里点了「去设置」/「下载」：打开设置页（那里有各智能体的路径、检测、下载）。
        if crate::agent_setup::take_settings_request() {
            self.show_view(MainView::Settings, window, cx);
            // 这些按钮（内置助手没配接口、opencode 下载、路径）要的都在 AI 这一类里。
            self.set_settings_section(crate::settings_nav::SettingsSection::Ai, cx);
        }

        let live: HashSet<u64> = tab_hosts.iter().map(|(id, _)| *id).collect();
        // AI：整个窗口一个对话，开着面板时补一个；不随标签切换、标签关了也留着（对话锚定在主机上，
        // 绑定的主机没有打开的终端时对话失效，由用户决定，见 `anchor`）。
        if self.docks.ai_open && self.docks.ai.is_none() {
            let height = self.store.bars().ai_input_height;
            let chat = cx.new(|cx| AgentChatDemo::new_embedded(window, cx, height));
            // 面板里选了「全部放行」：确认框归主窗口弹（和别的确认框同一套），确认后再回写模式。
            cx.subscribe_in(
                &chat,
                window,
                |this, _chat, event, window, cx| match event {
                    AgentChatEvent::ConfirmAllowAll => this.ask_allow_all_commands(cx),
                    AgentChatEvent::SaveQuickCommand(cmd) => {
                        this.open_quick_new_with_command(cmd.clone(), window, cx);
                    }
                },
            )
            .detach();
            self.docks.ai = Some(chat);
            // 面板实体是节拍里补的：不通知主窗口重画，它就一直是空白，直到别的什么触发重绘。
            cx.notify();
        }
        if let Some(chat) = self.docks.ai.clone() {
            let ctx = self.ai_context(hosts.clone(), cx);
            chat.update(cx, |chat, cx| chat.set_context(ctx, cx));
        }

        // 文件面板：当前标签的主机补一个视图（复用终端那条已认证连接）；没有标签开着的主机、
        // 又没有未结束传输的视图回收掉（连接回到池里）。
        // 标签关了 / 搬走了：它的文件面板开关记录一起清掉。
        self.docks.forget_dead_sftp_tabs(&live);
        // 终端窗格眼下持有的连接递给这台主机的文件视图：首次连接失败的视图，等终端重连成功后
        // 会用这条新连接自动重试一次（见 `sftp::reconnect`）。
        if let Some((host_id, factory)) = active_origin.clone()
            && let Some(view) = self.docks.sftp.get(&host_id).cloned()
        {
            view.update(cx, |view, cx| view.offer_factory(factory, cx));
        }
        // 右侧停靠开着（右侧模式）或侧边栏的文件页正显示当前标签（左侧模式）：补一个视图。
        if ((!self.sidebar_mode(cx) && self.docks.sftp_open_for(active_tab))
            || self.sidebar_files_live(cx))
            && let Some((host_id, factory)) = active_origin
            && self.caps_of(host_id).sftp
            && !self.docks.sftp.contains_key(&host_id)
        {
            let view = cx.new(|cx| SftpDemo::new_embedded(window, cx, host_id, factory, true));
            self.docks.sftp.insert(host_id, view);
        }
        // 设置页改了「本地栏排列」：停靠面板和主视图标签里的视图都跟着换（文件窗口里的视图下次新开时生效）。
        let arrange = self.workspace.read(cx).settings().sftp_local_layout;
        for view in self
            .docks
            .sftp
            .values()
            .cloned()
            .chain(self.docks.sftp_tabs.iter().map(|tab| tab.view.clone()))
        {
            view.update(cx, |view, cx| view.set_arrange(arrange, cx));
        }
        // 设置页的「显示本地栏」开关同样推给手里的视图（视图自己的开关也写设置，所以两边总是一致）。
        let local_hidden = !self.workspace.read(cx).settings().sftp_show_local;
        // 左侧边栏模式下停靠实体强制只显示远端一栏（视图层的覆盖，不写设置里的「显示本地栏」；
        // 换回右侧后下一拍按设置恢复）。主视图标签里的视图仍照设置。
        let sidebar_mode = self.sidebar_mode(cx);
        let dock_local_hidden = local_hidden || sidebar_mode;
        for view in self.docks.sftp.values() {
            view.update(cx, |view, cx| {
                view.set_sidebar_single(sidebar_mode, cx);
                view.set_local_hidden(dock_local_hidden, cx);
            });
        }
        for view in self.docks.sftp_tabs.iter().map(|tab| tab.view.clone()) {
            view.update(cx, |view, cx| {
                view.set_sidebar_single(false, cx);
                view.set_local_hidden(local_hidden, cx);
            });
        }
        // 同步各 SFTP 视图对应终端的可用状态，并确保都已订阅「在终端中打开」事件（U75）。
        let mut live_sftp_ids: HashSet<::gpui::EntityId> = HashSet::new();
        let dock_views: Vec<(i64, Entity<SftpDemo>)> = self
            .docks
            .sftp
            .iter()
            .map(|(&host_id, view)| (host_id, view.clone()))
            .collect();
        for (host_id, view) in dock_views {
            live_sftp_ids.insert(view.entity_id());
            self.ensure_sftp_subscribed(&view, window, cx);
            let state = self.workspace.read(cx).terminal_cd_state(host_id, true);
            let left_host = view.read(cx).left_remote_host_id();
            let left_state =
                left_host.map(|left_id| self.workspace.read(cx).terminal_cd_state(left_id, false));
            view.update(cx, |view, cx| {
                view.set_terminal_state(state, cx);
                if let Some(left_state) = left_state {
                    view.set_left_terminal_state(left_state, cx);
                }
            });
        }
        let tab_views: Vec<(i64, Entity<SftpDemo>)> = self
            .docks
            .sftp_tabs
            .iter()
            .map(|tab| (tab.host_id, tab.view.clone()))
            .collect();
        for (host_id, view) in tab_views {
            live_sftp_ids.insert(view.entity_id());
            self.ensure_sftp_subscribed(&view, window, cx);
            let state = self.workspace.read(cx).terminal_cd_state(host_id, false);
            let left_host = view.read(cx).left_remote_host_id();
            let left_state =
                left_host.map(|left_id| self.workspace.read(cx).terminal_cd_state(left_id, false));
            view.update(cx, |view, cx| {
                view.set_terminal_state(state, cx);
                if let Some(left_state) = left_state {
                    view.set_left_terminal_state(left_state, cx);
                }
            });
        }
        self.docks
            .sftp_subs
            .retain(|id, _| live_sftp_ids.contains(id));
        let hosts_in_tabs: HashSet<i64> =
            self.docks.sftp_tabs.iter().map(|tab| tab.host_id).collect();
        let stale: Vec<i64> = self
            .docks
            .sftp
            .iter()
            .filter(|(host, view)| {
                !open_hosts.contains(host)
                    && !hosts_in_tabs.contains(host)
                    && view.read(cx).unfinished() == 0
            })
            .map(|(host, _)| *host)
            .collect();
        for host in stale {
            if let Some(view) = self.docks.sftp.remove(&host) {
                view.update(cx, |view, cx| view.shutdown_embedded(cx));
            }
        }
        // 切到一个开着文件面板的标签、窗口又窄：和手动打开时一样收起 AI 面板。
        self.enforce_dock_layout(window, cx);
        self.poll_follow(cx);
    }

    /// 确保 `view` 已挂上 `SftpUiEvent` 订阅（按 `EntityId` 去重，视图移进移出都不重复订阅）。
    fn ensure_sftp_subscribed(
        &mut self,
        view: &Entity<SftpDemo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = view.entity_id();
        if self.docks.sftp_subs.contains_key(&id) {
            return;
        }
        let sub = cx.subscribe_in(
            view,
            window,
            |this, view, event: &crate::sftp::SftpUiEvent, window, cx| match event {
                crate::sftp::SftpUiEvent::OpenInTerminal {
                    host_id,
                    dock,
                    path,
                    shell,
                } => {
                    this.handle_open_in_terminal(
                        view.clone(),
                        *host_id,
                        *dock,
                        path.clone(),
                        *shell,
                        window,
                        cx,
                    );
                }
            },
        );
        self.docks.sftp_subs.insert(id, sub);
    }

    /// 响应文件面板「在终端中打开」：检查目标终端状态后发 `cd` 并切焦点；被拒绝时在文件面板状态栏提示。
    #[allow(clippy::too_many_arguments)]
    fn handle_open_in_terminal(
        &mut self,
        view: Entity<SftpDemo>,
        host_id: i64,
        dock: bool,
        path: String,
        shell: zeeterm_core::ai::shell_kind::InteractiveShell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.workspace.update(cx, |ws, cx| {
            ws.send_cd_to_host(host_id, dock, &path, shell, cx)
        });
        view.update(cx, |view, cx| {
            view.show_terminal_cd_result(&path, result, cx);
        });
        if result.is_ok() {
            // 给远端 shell 留出一个轮询周期执行 cd，避免「跟随终端目录」立刻读到旧目录把面板拉回去。
            self.docks.follow_last = Some(std::time::Instant::now());
            self.docks.active_sftp = None;
            self.docks.active_editor = None;
            self.show_view(MainView::Terminal, window, cx);
            self.focus_content(window, cx);
            cx.notify();
        }
    }

    /// AI 面板要切到「全部放行」：先弹确认框，确认才真的写设置。
    fn ask_allow_all_commands(&mut self, cx: &mut Context<Self>) {
        self.modal = Some(Modal::Confirm(Confirm {
            title: crate::agent_chat::allow_all_title().to_owned(),
            message: crate::agent_chat::allow_all_message().to_owned(),
            confirm_label: Some(t(DockMsg::AllowAll).to_owned()),
            destructive: true,
            action: ConfirmAction::AllowAllCommands,
        }));
        cx.notify();
    }

    /// 确认框点了「全部放行」。
    pub(super) fn do_allow_all_commands(&mut self, cx: &mut Context<Self>) {
        if let Some(chat) = self.docks.ai.clone() {
            chat.update(cx, |chat, cx| {
                chat.set_mode_explicit(zeeterm_core::ai::bridge::ExecMode::Auto, cx);
            });
        }
    }

    /// 跟随终端目录（0.2.14 `useTerminalCwd`）：停靠面板开着、这台主机的文件视图开着跟随时，每 1.5 秒
    /// 问一次焦点终端在哪个目录；上一次没回来就不再问。走终端连接上的 exec 通道，不往终端里敲东西。
    fn poll_follow(&mut self, cx: &mut Context<Self>) {
        // 先收上一次的结果。
        if let Some(rx) = &self.docks.follow_rx {
            while let Ok((host, cwd)) = rx.try_recv() {
                self.docks.follow_in_flight = false;
                if let Some(view) = self.docks.sftp.get(&host).cloned() {
                    view.update(cx, |view, cx| view.follow_to(cwd.as_deref(), cx));
                }
            }
        }
        if self.docks.follow_in_flight || !self.follow_polls_now(cx) {
            return;
        }
        let Some(host) = self.workspace.read(cx).active_host_id() else {
            return;
        };
        let Some(view) = self.docks.sftp.get(&host) else {
            return;
        };
        let wanted = {
            let view = view.read(cx);
            view.follow() && view.is_ready()
        };
        if !wanted {
            return;
        }
        let due = self.docks.follow_last.is_none_or(|last| {
            last.elapsed() >= std::time::Duration::from_millis(crate::sftp::FOLLOW_POLL_MS)
        });
        if !due {
            return;
        }
        let Some((connection, ordinal, live)) = self.workspace.read(cx).active_shell_position()
        else {
            return;
        };
        let Ok(runtime) = crate::ssh_backend::runtime() else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.docks.follow_rx = Some(rx);
        self.docks.follow_in_flight = true;
        self.docks.follow_last = Some(std::time::Instant::now());
        runtime.spawn(async move {
            let shells = zeeterm_core::ssh::probe_shell_cwds(&connection).await;
            let cwd = zeeterm_core::ssh::pick_shell(&shells, ordinal, live)
                .map(|shell| shell.cwd.clone());
            let _ = tx.send((host, cwd));
        });
    }

    /// 调试驱动：直接塞一段网速历史（假状态没有真实的轮询来攒曲线），并让「换了主机就清空」认得它。
    #[cfg(debug_assertions)]
    pub(super) fn dev_seed_net(&mut self, host: i64, revision: u64, points: Vec<(f64, f64)>) {
        self.docks.net = points.into();
        self.docks.net_host = Some(host);
        self.docks.net_revision = revision;
    }

    /// 状态栏的网速历史（概览面板的曲线）：换了主机就重新记。
    pub(super) fn record_net_history(&mut self) {
        let Some(host) = self.status_host else {
            self.docks.net.clear();
            self.docks.net_host = None;
            return;
        };
        if self.docks.net_host != Some(host) {
            self.docks.net.clear();
            self.docks.net_host = Some(host);
            self.docks.net_revision = 0;
        }
        let Some(status) = &self.status else {
            return;
        };
        if status.revision == self.docks.net_revision {
            return;
        }
        self.docks.net_revision = status.revision;
        if let Some((rx, tx)) = status.summary.as_ref().and_then(|s| s.net_rate) {
            super::overview::push_net_point(&mut self.docks.net, (rx, tx));
        }
    }

    // ---- SFTP 主视图标签 ----

    /// 在主视图里打开这台主机的文件视图（同一台主机已经有标签就切过去）。
    pub(crate) fn open_sftp_tab(
        &mut self,
        host_id: i64,
        factory: Option<Arc<SshSessionFactory>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.store.host(host_id).map(|host| host.name.clone()) else {
            return;
        };
        if let Some(tab) = self
            .docks
            .sftp_tabs
            .iter()
            .find(|tab| tab.host_id == host_id)
        {
            let id = tab.id;
            self.select_sftp_tab(id, window, cx);
            return;
        }
        // 这台主机停靠面板里已经有视图：挪过来（连接和目录原样带过去）。
        let view = match self.docks.sftp.remove(&host_id) {
            Some(view) => {
                view.update(cx, |view, cx| view.set_dock_layout(false, cx));
                view
            }
            None => cx.new(|cx| SftpDemo::new_embedded(window, cx, host_id, factory, false)),
        };
        // 文件窗口开着：新开的 SFTP 放进文件窗口（同 0.2.14）。
        if crate::file_window::is_open(cx) {
            crate::file_window::adopt(cx, host_id, format!("{name} (SFTP)"), view);
            return;
        }
        self.push_sftp_tab(host_id, name, view, window, cx);
    }

    fn push_sftp_tab(
        &mut self,
        host_id: i64,
        name: String,
        view: Entity<SftpDemo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.docks.next_tab_id();
        self.docks.sftp_tabs.push(SftpTab {
            id,
            host_id,
            title: format!("{name} (SFTP)"),
            view,
        });
        self.select_sftp_tab(id, window, cx);
    }

    /// 停靠面板的「在新标签中打开」：同一个视图挪到主视图标签里。
    pub(crate) fn undock_sftp(
        &mut self,
        host_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.docks.sftp.remove(&host_id) else {
            return;
        };
        let Some(name) = self.store.host(host_id).map(|host| host.name.clone()) else {
            return;
        };
        view.update(cx, |view, cx| view.set_dock_layout(false, cx));
        // 从侧边栏的文件页点「在新标签中打开」：视图挪走后侧边栏回到主机页（不然文件页会再给这台主机另建一个视图）。
        if self.sidebar_mode(cx) {
            self.docks.side_page = SidePage::Hosts;
        }
        // 面板是当前终端标签开的：挪成主视图标签后，这个标签的面板收起。
        if let Some(tab) = self.workspace.read(cx).active_tab_id() {
            self.docks.set_sftp_open_for(tab, false);
        }
        // 文件窗口开着：拆出来的标签放进文件窗口（同 0.2.14 `undockToTab`）。
        if crate::file_window::is_open(cx) {
            crate::file_window::adopt(cx, host_id, format!("{name} (SFTP)"), view);
            return;
        }
        self.push_sftp_tab(host_id, name, view, window, cx);
    }

    pub(crate) fn select_sftp_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.docks.sftp_tab_index(id).is_none() {
            return;
        }
        self.nav = self.nav.show(MainView::Terminal);
        self.docks.active_sftp = Some(id);
        self.docks.active_editor = None;
        self.save_layout();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 双击 SFTP 标签 = 复制：对同一台主机再开一个文件视图，紧挨在原标签右边，目录和连接都沿用原标签
    /// （和文件窗口里的 `FileWindow::duplicate_tab` 同一套规则）。连接已断开时不开新标签。
    pub(crate) fn duplicate_sftp_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.docks.sftp_tab_index(id) else {
            return;
        };
        let (host_id, title, view) = {
            let tab = &self.docks.sftp_tabs[index];
            (tab.host_id, tab.title.clone(), tab.view.clone())
        };
        let spec = match view.read(cx).clone_spec() {
            Ok(spec) => spec,
            Err(refusal) => {
                self.notice(refusal.message(), window, cx);
                return;
            }
        };
        let copy = cx.new(|cx| SftpDemo::new_clone(window, cx, spec));
        copy.update(cx, |copy, cx| copy.set_dock_layout(false, cx));
        let new_id = self.docks.next_tab_id();
        let at = crate::file_window::insert_after(index).min(self.docks.sftp_tabs.len());
        self.docks.sftp_tabs.insert(
            at,
            SftpTab {
                id: new_id,
                host_id,
                title,
                view: copy,
            },
        );
        self.select_sftp_tab(new_id, window, cx);
    }

    pub(crate) fn close_sftp_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.docks.sftp_tab_index(id) else {
            return;
        };
        let tab = &self.docks.sftp_tabs[index];
        let unfinished = tab.view.read(cx).unfinished();
        if let Some((title, message)) = close_guard::close_sftp_prompt(&tab.title, unfinished) {
            self.modal = Some(Modal::Confirm(Confirm {
                title,
                message,
                confirm_label: Some(t(DockMsg::CancelAndClose).to_owned()),
                destructive: true,
                action: ConfirmAction::CloseSftpTab(id),
            }));
            cx.notify();
            return;
        }
        self.do_close_sftp_tab(id, window, cx);
    }

    pub(crate) fn do_close_sftp_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.docks.sftp_tab_index(id) else {
            return;
        };
        let tab = self.docks.sftp_tabs.remove(index);
        tab.view.update(cx, |view, cx| view.shutdown_embedded(cx));
        self.after_sftp_tab_removed(id, index, window, cx);
    }

    /// 摘掉一个 SFTP 标签之后：它是当前显示的就回到旁边的标签；没有就回终端 / 主机页。
    fn after_sftp_tab_removed(
        &mut self,
        id: u64,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.docks.active_sftp == Some(id) {
            self.docks.active_sftp = None;
            let next = self
                .docks
                .sftp_tabs
                .get(index)
                .or_else(|| self.docks.sftp_tabs.last())
                .map(|tab| tab.id);
            match next {
                Some(next) => self.select_sftp_tab(next, window, cx),
                None => self.fall_back_after_extra_tab(window, cx),
            }
        }
        cx.notify();
    }

    // ---- 独立文件窗口 ----

    /// 标签右键「移到文件窗口」：同一个视图交给文件窗口（连接、传输队列、目录都原样带过去，不重连）。
    /// 还没连上的不移（没有会话可交，同 0.2.14）。
    pub(crate) fn move_sftp_tab_to_file_window(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.docks.sftp_tab_index(id) else {
            return;
        };
        if !self.docks.sftp_tabs[index].view.read(cx).is_ready() {
            self.notice(t(DockMsg::SftpNotConnected), window, cx);
            return;
        }
        let tab = self.docks.sftp_tabs.remove(index);
        self.after_sftp_tab_removed(id, index, window, cx);
        crate::file_window::adopt(cx, tab.host_id, tab.title, tab.view);
    }

    /// 文件窗口交回来的视图：作为 SFTP 标签放进主视图（任务不中断）。
    pub(crate) fn adopt_sftp_view(
        &mut self,
        host_id: i64,
        title: String,
        view: Entity<SftpDemo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        view.update(cx, |view, cx| {
            view.set_dock_layout(false, cx);
            view.rebind_window(window, cx);
        });
        let id = self.docks.next_tab_id();
        self.docks.sftp_tabs.push(SftpTab {
            id,
            host_id,
            title,
            view,
        });
        self.select_sftp_tab(id, window, cx);
    }

    // ---- 并排到终端 ----

    /// 这个文件视图现在能不能并排到 `host_id` 的终端标签右侧；能就返回要挂的终端标签号。
    pub(crate) fn dock_check(
        &self,
        host_id: i64,
        view: &Entity<SftpDemo>,
        cx: &gpui::App,
    ) -> Result<u64, DockRefusal> {
        let workspace = self.workspace.read(cx);
        let existing = self
            .docks
            .sftp
            .get(&host_id)
            .filter(|existing| existing.entity_id() != view.entity_id())
            .map(|existing| existing.read(cx).unfinished());
        dock_route(
            &workspace.tab_hosts(),
            workspace.active_tab_id(),
            host_id,
            existing,
        )
    }

    /// 把同一个视图实体挂到这台主机的终端标签的停靠面板上（`set_dock_layout(true)`，连接、目录、传输都不断），
    /// 切到那个终端标签、打开面板、主窗口到前台。拒绝时原样返回原因，视图没动。
    pub(crate) fn dock_sftp_view(
        &mut self,
        host_id: i64,
        view: Entity<SftpDemo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), DockRefusal> {
        let tab = self.dock_check(host_id, &view, cx)?;
        // 这个终端标签的面板里已经有这台主机的另一个视图（没有传输在跑）：让位给这一个。
        if let Some(old) = self.docks.sftp.remove(&host_id)
            && old.entity_id() != view.entity_id()
        {
            old.update(cx, |old, cx| old.shutdown_embedded(cx));
        }
        view.update(cx, |view, cx| {
            view.set_dock_layout(true, cx);
            view.rebind_window(window, cx);
        });
        self.docks.sftp.insert(host_id, view);
        if self.sidebar_mode(cx) {
            // 左侧边栏模式：「并排到终端」= 挂到侧边栏的文件页（右侧没有文件停靠）。
            self.docks.side_page = SidePage::Files;
            self.tree.collapsed = false;
        } else {
            self.docks.set_sftp_open_for(tab, true);
        }
        self.docks.active_sftp = None;
        self.docks.active_editor = None;
        let index = self
            .workspace
            .read(cx)
            .tab_hosts()
            .iter()
            .position(|(id, _)| *id == tab);
        if let Some(index) = index {
            self.workspace.update(cx, |ws, cx| ws.select_tab(index, cx));
        }
        self.nav = self.nav.show(MainView::Terminal);
        self.sync_docks(window, cx);
        self.enforce_dock_layout(window, cx);
        self.save_layout();
        window.activate_window();
        cx.notify();
        Ok(())
    }

    /// 主窗口文件标签右键「并排到终端」：先查能不能挂，能才摘下标签（失败时标签原样留着，并说明原因）。
    pub(crate) fn dock_sftp_tab_to_terminal(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.docks.sftp_tab_index(id) else {
            return;
        };
        let (host_id, view) = {
            let tab = &self.docks.sftp_tabs[index];
            (tab.host_id, tab.view.clone())
        };
        if let Err(refusal) = self.dock_check(host_id, &view, cx) {
            self.notice(refusal.text(), window, cx);
            return;
        }
        let tab = self.docks.sftp_tabs.remove(index);
        self.after_sftp_tab_removed(id, index, window, cx);
        if let Err(refusal) = self.dock_sftp_view(host_id, tab.view.clone(), window, cx) {
            // 查过了不该走到这里；万一失败，标签放回原处，不丢。
            self.docks
                .sftp_tabs
                .insert(index.min(self.docks.sftp_tabs.len()), tab);
            self.notice(refusal.text(), window, cx);
        }
    }

    // ---- 退出 ----

    /// 真正退出前先看一眼进行中的工作；有就弹确认（返回 `false` 先别退），没有返回 `true`。
    pub(crate) fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        let work = crate::install_state::snapshot();
        let sessions = self
            .workspace
            .read(cx)
            .tab_infos()
            .iter()
            .filter(|info| {
                matches!(
                    info.status,
                    crate::terminal_workspace::TabStatus::Connected
                        | crate::terminal_workspace::TabStatus::Connecting
                )
            })
            .count();
        let others = close_guard::quit_prompt_with_sessions(work, sessions);
        // 有编辑器没保存：先问保存还是丢掉；传输、AI 回合这些别的后果写进同一个框（0.2.14 的合并确认）。
        if self.ask_unsaved_before_quit(others.as_ref().map(|(_, message)| message.clone()), cx) {
            return false;
        }
        let Some((title, message)) = others else {
            return true;
        };
        self.modal = Some(Modal::Confirm(Confirm {
            title,
            message,
            confirm_label: Some(t(DockMsg::Quit).to_owned()),
            destructive: true,
            action: ConfirmAction::QuitApp,
        }));
        cx.notify();
        false
    }

    /// 真正退出：先把所有未保存编辑器的草稿并行刷盘（共用 3 秒截止时间），这一步在 `finalize_quit`
    /// 收掉终端和连接之前。写失败或超时时不退出、弹窗列文件（系统关机 / 注销时不弹窗）。
    /// 返回 `true` 表示继续退出，`false` 表示已弹窗拦下退出。
    pub(crate) fn do_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let failures = self.flush_unsaved_editor_drafts(crate::remote_editor::QUIT_FLUSH_WAIT, cx);
        if !failures.is_empty() && !is_system_shutting_down() {
            self.modal = Some(Modal::DraftFlushFailed(super::editor_tabs::DraftFlushAsk {
                failures,
            }));
            cx.notify();
            return false;
        }
        self.skip_shutdown_draft_flush = true;
        self.finalize_quit(window, cx);
        cx.quit();
        true
    }
}

/// 系统正在关机或注销：退出时不能弹窗拦住系统，尽力落盘后直接退（U79 D3）。
pub(crate) fn is_system_shutting_down() -> bool {
    #[cfg(windows)]
    {
        // SAFETY: `GetSystemMetrics` 只读系统状态，不接受指针。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_SHUTTINGDOWN,
            ) != 0
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

impl MainWindow {
    /// 窗口真正关闭：AI 会话、文件视图的连接都收尾。
    pub(super) fn shutdown_docks(&mut self, cx: &mut Context<Self>) {
        self.docks.ai = None;
        for (_, view) in self.docks.sftp.drain() {
            view.update(cx, |view, cx| view.shutdown_embedded(cx));
        }
        for tab in self.docks.sftp_tabs.drain(..) {
            tab.view.update(cx, |view, cx| view.shutdown_embedded(cx));
        }
    }

    // ---- 画 ----

    /// 终端右边的 AI / 文件面板（按 终端｜AI｜文件 的顺序）。
    pub(super) fn render_docks(
        &mut self,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if !self.docks_available(cx) {
            return out;
        }
        let layout = self.dock_layout_now(cx);
        if self.docks.ai_open && layout.ai_width > 0.0 {
            let close = cx.entity();
            // 刚打开面板、对话实体还没建：下一个节拍会补上，这半秒里先把壳子（宽度）留着，布局不跳。
            let chat = self.docks.ai.clone();
            let narrow = layout.ai_width < AI_HEADER_NARROW_WIDTH;
            // 标题栏右侧（关闭按钮左边）：上下文用量指示器（V2-U15）。
            let actions: Vec<AnyElement> = chat
                .as_ref()
                .map(|chat| {
                    let panel = chat.read(cx);
                    // Tokenway 的余额（V2-A5）在上下文指示器左边。
                    let mut items: Vec<AnyElement> =
                        panel.balance_chip(tokens, narrow).into_iter().collect();
                    // 标题栏里空间紧：上下文指示器只留百分比和箭头（「上下文」在悬停提示里）。
                    items.push(panel.usage_meter(chat.clone(), tokens, true));
                    items
                })
                .unwrap_or_default();
            let body = match chat {
                Some(chat) => chat.into_any_element(),
                None => div().into_any_element(),
            };
            out.push(self.dock_shell(
                DockKind::Ai,
                layout.ai_width,
                t(DockMsg::AiAssistant).into(),
                None,
                actions,
                body,
                move |window, cx| {
                    close.update(cx, |this, cx| this.toggle_ai_panel(window, cx));
                },
                tokens,
                cx,
            ));
        }
        if layout.sftp_width > 0.0
            && self
                .docks
                .sftp_open_for(self.workspace.read(cx).active_tab_id())
        {
            let host_id = self.workspace.read(cx).active_host_id();
            out.push(self.render_sftp_dock(host_id, layout.sftp_width, tokens, cx));
        }
        out
    }

    fn render_sftp_dock(
        &mut self,
        host_id: Option<i64>,
        width: f32,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let label: SharedString = host_id
            .and_then(|id| self.store.host(id).map(|host| host.name.clone()))
            .unwrap_or_default()
            .into();
        let view = host_id.and_then(|id| self.docks.sftp.get(&id).cloned());
        let local_hidden = view
            .as_ref()
            .map(|view| view.read(cx).local_hidden())
            .unwrap_or(false);
        let mut actions: Vec<AnyElement> = Vec::new();
        // 「本地」是开关：改当前视图，同时写设置里的「显示本地栏」（视图回收 / 重建后照此）。
        if let Some(view) = view.as_ref() {
            let view = view.clone();
            let (hover, text, accent_bg) = (tokens.hover, tokens.text, tokens.subtle);
            actions.push(
                div()
                    .id("sftp-show-local")
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_1()
                    .rounded_full()
                    .text_xs_ui()
                    .cursor_pointer()
                    .text_color(if local_hidden {
                        tokens.text_muted
                    } else {
                        tokens.text
                    })
                    .when(!local_hidden, move |d| d.bg(accent_bg))
                    .hover(move |style| style.bg(hover).text_color(text))
                    .tooltip(move |window, cx| {
                        Tooltip::new(if local_hidden {
                            t(DockMsg::ShowLocalBar)
                        } else {
                            t(DockMsg::HideLocalBar)
                        })
                        .build(window, cx)
                    })
                    .child(Icon::new(Ico::Monitor).size_3p5())
                    .child(t(DockMsg::LocalBar))
                    .on_click(move |_, _window, cx| {
                        view.update(cx, |view, cx| {
                            let hidden = view.local_hidden();
                            view.toggle_local_pane(!hidden, cx);
                        });
                    })
                    .into_any_element(),
            );
        }
        // 连不上 / 连上之后断了：标题栏上多一个「重新连接」（回到原来的目录）。
        if let Some(view) = view.as_ref().filter(|view| view.read(cx).is_down()) {
            let view = view.clone();
            actions.push(
                dock_icon_button(
                    "sftp-reconnect",
                    Icon::new(Ico::RotateCcw),
                    t(DockMsg::Reconnect),
                    tokens,
                )
                .on_click(move |_, _window, cx| {
                    view.update(cx, |view, cx| {
                        view.reconnect(cx);
                    });
                })
                .into_any_element(),
            );
        }
        if let Some(host_id) = host_id.filter(|id| self.docks.sftp.contains_key(id)) {
            let entity = entity.clone();
            actions.push(
                dock_icon_button(
                    "sftp-undock",
                    Icon::new(IconName::ExternalLink),
                    t(DockMsg::OpenInNewTab),
                    tokens,
                )
                .on_click(move |_, window, cx| {
                    entity.update(cx, |this, cx| this.undock_sftp(host_id, window, cx));
                })
                .into_any_element(),
            );
        }
        let non_ssh = host_id
            .and_then(|id| self.store.host(id))
            .filter(|host| !host.protocol.supports_sftp())
            .map(|host| crate::ops_text::protocol_label(host.protocol.protocol));
        let body: AnyElement = match (host_id, view) {
            _ if non_ssh.is_some() => div()
                .p_4()
                .text_sm()
                .text_color(tokens.text_muted)
                .child(SharedString::from(format!(
                    "{}{}{}",
                    t(DockMsg::NonSshPrefix),
                    non_ssh.unwrap_or_default(),
                    t(DockMsg::NonSshSuffix)
                )))
                .into_any_element(),
            (None, _) => div()
                .p_4()
                .text_sm()
                .text_color(tokens.text_muted)
                .child(t(DockMsg::NoHostRecord))
                .into_any_element(),
            (Some(_), Some(view)) => view.into_any_element(),
            (Some(_), None) => div()
                .p_4()
                .text_sm()
                .text_color(tokens.text_muted)
                .child(t(DockMsg::OpeningSftp))
                .into_any_element(),
        };
        let close = entity.clone();
        self.dock_shell(
            DockKind::Sftp,
            width,
            t(DockMsg::FilePanelTitle).into(),
            Some(label),
            actions,
            body,
            move |window, cx| {
                close.update(cx, |this, cx| this.toggle_sftp_dock(window, cx));
            },
            tokens,
            cx,
        )
    }

    /// 面板外壳：左边缘拖宽（双击恢复）、标题栏、内容区。
    #[allow(clippy::too_many_arguments)]
    fn dock_shell(
        &mut self,
        kind: DockKind,
        width: f32,
        title: SharedString,
        subtitle: Option<SharedString>,
        actions: Vec<AnyElement>,
        body: AnyElement,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let handle = {
            let down = entity.clone();
            div()
                .id(match kind {
                    DockKind::Ai => "ai-dock-resize",
                    DockKind::Sftp => "sftp-dock-resize",
                })
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-3.0))
                .w(px(6.0))
                .cursor_col_resize()
                .on_mouse_down(MouseButton::Left, move |event, _window, cx| {
                    cx.stop_propagation();
                    let double = event.click_count >= 2;
                    let start = DragStart {
                        pointer_x: f32::from(event.position.x),
                        width,
                    };
                    down.update(cx, |this, cx| {
                        if double {
                            this.reset_dock_width(kind, cx);
                        } else {
                            this.docks.drag = Some((kind, start));
                            cx.notify();
                        }
                    });
                })
        };
        let close = dock_icon_button(
            match kind {
                DockKind::Ai => "ai-dock-close",
                DockKind::Sftp => "sftp-dock-close",
            },
            Icon::new(IconName::Close),
            match kind {
                DockKind::Ai => t(DockMsg::CloseAiPanel),
                DockKind::Sftp => t(DockMsg::CloseFilePanel),
            },
            tokens,
        )
        .on_click(move |_, window, cx| on_close(window, cx));
        let icon = match kind {
            DockKind::Ai => Icon::new(IconName::Bot),
            DockKind::Sftp => Icon::new(Ico::FolderTree),
        };
        v_flex()
            .id(match kind {
                DockKind::Ai => "ai-dock",
                DockKind::Sftp => "sftp-dock",
            })
            .relative()
            .flex_none()
            .h_full()
            .w(px(width))
            .min_h_0()
            .bg(tokens.background)
            .border_l_1()
            .border_color(tokens.divider)
            .child(handle)
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(tokens.divider)
                    .child(
                        // 右边的指示器（余额、用量）多起来时，标题先让位截断，但不能只剩"…"：
                        // 标题区有个最小宽度，再窄就轮到右边的指示器缩（见下面 `actions` 的容器）。
                        h_flex()
                            .flex_1()
                            .min_w(px(DOCK_TITLE_MIN_WIDTH))
                            .gap_2()
                            .items_center()
                            .child(icon.size_4().flex_none().text_color(tokens.accent))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .children(subtitle.map(|text| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typo(Role::Caption, tokens)
                                    .child(text)
                            })),
                    )
                    .child(
                        // 指示器（余额、用量）在标题让到下限之后先缩（余额文字截断），关闭按钮始终留着。
                        h_flex()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_0p5()
                            .items_center()
                            .justify_end()
                            .children(actions),
                    )
                    .child(h_flex().flex_none().items_center().child(close)),
            )
            .child(div().flex_1().min_h_0().w_full().child(body))
            .into_any_element()
    }

    // ---- 标题栏上的 SFTP 标签 ----

    pub(super) fn render_sftp_tab(
        &self,
        tab: &SftpTab,
        index: usize,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let active = self.docks.active_sftp == Some(tab.id) && self.nav.view == MainView::Terminal;
        let id = tab.id;
        let hover = tokens.hover;
        let text = tokens.text;
        let muted = tokens.text_muted;
        let select = entity.clone();
        let close = entity.clone();
        let middle = entity.clone();
        let menu_move = entity.clone();
        let menu_close = entity.clone();
        let drag_entity = entity.clone();
        let drag_title = tab.title.clone();
        // 连不上 / 断了才有右键「重新连接」。
        let reconnect_view = tab.view.read(cx).is_down().then(|| tab.view.clone());
        // 这台主机有终端标签、面板也没被占着才有右键「并排到终端」。
        let can_dock = self.dock_check(tab.host_id, &tab.view, cx).is_ok();
        let menu_dock = entity.clone();
        let dragging = self.dragging_tab() == Some(crate::tab_drag::DragKey::Sftp(id));
        let title: SharedString = tab.title.clone().into();
        div()
            .id(("sftp-tab", index))
            .occlude()
            .relative()
            .flex()
            .items_center()
            .gap(px(super::tab_strip::TAB_GAP))
            .h(px(super::tab_strip::TAB_HEIGHT))
            .min_w(px(super::tab_strip::TAB_MIN_WIDTH))
            .max_w(px(super::tab_strip::TAB_MAX_WIDTH))
            .pl(px(super::tab_strip::TAB_PAD_LEFT))
            .pr(px(super::tab_strip::TAB_PAD_RIGHT))
            .flex_shrink(1.0)
            .mb(px(super::titlebar::tab_row_margin_bottom()))
            .rounded_full()
            .border_1()
            .text_size(crate::typography::ui_text_px(
                super::tab_strip::TAB_TEXT_SIZE,
            ))
            .cursor_pointer()
            .when(dragging, |d| d.opacity(0.4))
            .when(active, |d| {
                d.border_color(tokens.accent.opacity(0.45))
                    .bg(tokens.accent_soft)
                    .text_color(text)
            })
            .when(!active, |d| {
                d.border_color(::gpui::Hsla::transparent_black())
                    .text_color(muted)
                    .hover(move |style| style.bg(hover))
            })
            .tooltip({
                let title = title.clone();
                move |window, cx| Tooltip::new(title.clone()).build(window, cx)
            })
            // 记下这个标签画出来的真实位置，拖动换位用（见 `tab_drag::TabSpans`）。
            .child(
                self.tab_dragger
                    .spans()
                    .track(crate::tab_drag::DragKey::Sftp(id)),
            )
            .child(
                Icon::new(Ico::FolderTree)
                    .size_3p5()
                    .text_color(tokens.accent),
            )
            .child(div().flex_1().min_w_0().truncate().child(title))
            .child(
                div()
                    .id(("sftp-tab-close", index))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(super::tab_strip::TAB_CLOSE_SIZE))
                    .flex_none()
                    .rounded_full()
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover).text_color(text))
                    .tooltip(|window, cx| Tooltip::new(t(DockMsg::CloseTab)).build(window, cx))
                    .child(Icon::new(IconName::Close).size_3())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        close.update(cx, |this, cx| this.close_sftp_tab(id, window, cx));
                    }),
            )
            // 单击切换、双击复制标签（和文件窗口里的标签一样，见 `file_window::is_duplicate_click`）。
            .on_click(move |event, window, cx| {
                // 拖完松手那一下不算点击（见终端标签同处的说明）。
                if select.read(cx).tab_dragger.just_dragged() {
                    return;
                }
                if crate::file_window::is_duplicate_click(event.click_count()) {
                    select.update(cx, |this, cx| this.duplicate_sftp_tab(id, window, cx));
                } else {
                    select.update(cx, |this, cx| this.select_sftp_tab(id, window, cx));
                }
            })
            .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                middle.update(cx, |this, cx| this.close_sftp_tab(id, window, cx));
            })
            // 左键按下记下起点：拖出窗口 / 拖到文件窗口的标签栏上松手 = 放进文件窗口。
            .on_mouse_down(MouseButton::Left, move |event, _window, cx| {
                let pos = (f32::from(event.position.x), f32::from(event.position.y));
                let title = drag_title.clone();
                // 重画一帧：窗口级的鼠标监听（`tab_drag::sensor`）要等有按下的标签才挂上去。
                drag_entity.update(cx, |this, cx| {
                    this.press_sftp_tab(id, title, pos);
                    cx.notify();
                });
            })
            .context_menu(move |menu, _window, cx| {
                let tokens = Tokens::current(cx);
                let to_files = menu_move.clone();
                let close = menu_close.clone();
                let menu = match reconnect_view.clone() {
                    Some(view) => menu.item(
                        crate::menu_kit::row(&tokens, t(DockMsg::Reconnect), Ico::RotateCcw)
                            .on_click(move |_, _window, cx| {
                                view.update(cx, |view, cx| {
                                    view.reconnect(cx);
                                });
                            }),
                    ),
                    None => menu,
                };
                let menu = if can_dock {
                    let dock = menu_dock.clone();
                    menu.item(
                        crate::menu_kit::row(&tokens, dock_label(), Ico::Columns2).on_click(
                            move |_, window, cx| {
                                dock.update(cx, |this, cx| {
                                    this.dock_sftp_tab_to_terminal(id, window, cx);
                                });
                            },
                        ),
                    )
                } else {
                    menu
                };
                menu.item(
                    crate::menu_kit::row(
                        &tokens,
                        t(DockMsg::MoveToFileWindow),
                        Ico::SquareArrowOutUpRight,
                    )
                    .on_click(move |_, window, cx| {
                        to_files.update(cx, |this, cx| {
                            this.move_sftp_tab_to_file_window(id, window, cx);
                        });
                    }),
                )
                .item(
                    crate::menu_kit::row(&tokens, t(DockMsg::Close), Ico::X).on_click(
                        move |_, window, cx| {
                            close.update(cx, |this, cx| this.close_sftp_tab(id, window, cx));
                        },
                    ),
                )
            })
            .into_any_element()
    }

    /// 主视图里显示的 SFTP 标签内容（没有就 `None`）。
    pub(super) fn active_sftp_view(&self) -> Option<Entity<SftpDemo>> {
        let id = self.docks.active_sftp?;
        self.docks
            .sftp_tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.view.clone())
    }
}

#[cfg(test)]
mod tests {
    // 不能 `use super::*`：它会带进 gpui 的 `test` 宏，盖住内置的 `#[test]`。
    use super::{DockMsg, DockRefusal, DockState, dock_route, pick_dock_tab};
    use crate::i18n::Msg as _;
    use crate::main_window::dock_layout::{Input, compute};
    use std::collections::HashSet;

    fn input(docks: &DockState, tab: Option<u64>, available: bool, ai: bool) -> Input {
        Input {
            window_width: 1200.0,
            ai_open: available && ai,
            sftp_open: docks.sftp_shown(available, tab),
            ai_desired: 400.0,
            sftp_desired: 420.0,
            reserved: 0.0,
        }
    }

    #[test]
    fn sftp_dock_belongs_to_the_tab_that_opened_it() {
        let mut docks = DockState::default();
        assert!(!docks.sftp_open_for(Some(1)));
        docks.set_sftp_open_for(1, true);
        // 新开的标签 B 默认没有。
        assert!(!docks.sftp_open_for(Some(2)));
        // 切回 A 还在。
        assert!(docks.sftp_open_for(Some(1)));
        // 没有标签就是没开。
        assert!(!docks.sftp_open_for(None));
    }

    #[test]
    fn toggling_one_tab_leaves_the_others_alone() {
        let mut docks = DockState::default();
        docks.set_sftp_open_for(1, true);
        docks.set_sftp_open_for(2, true);
        docks.set_sftp_open_for(1, false);
        assert!(!docks.sftp_open_for(Some(1)));
        assert!(docks.sftp_open_for(Some(2)));
        // 重复开 / 关是幂等的。
        docks.set_sftp_open_for(2, true);
        docks.set_sftp_open_for(3, false);
        assert!(docks.sftp_open_for(Some(2)));
        assert!(!docks.sftp_open_for(Some(3)));
    }

    #[test]
    fn closed_or_moved_tabs_lose_their_record() {
        let mut docks = DockState::default();
        docks.set_sftp_open_for(1, true);
        docks.set_sftp_open_for(2, true);
        let live: HashSet<u64> = [2, 3].into_iter().collect();
        docks.forget_dead_sftp_tabs(&live);
        assert!(!docks.sftp_open_for(Some(1)), "关掉的标签 1 清掉");
        assert!(docks.sftp_open_for(Some(2)));
        // 标签 1 之后以同一个 id 回来（从别的窗口合并回来）：按不开处理。
        let live: HashSet<u64> = [1, 2, 3].into_iter().collect();
        docks.forget_dead_sftp_tabs(&live);
        assert!(!docks.sftp_open_for(Some(1)));
    }

    #[test]
    fn layout_follows_the_current_tab() {
        let mut docks = DockState::default();
        docks.set_sftp_open_for(1, true);
        let a = compute(input(&docks, Some(1), true, false));
        assert_eq!(a.sftp_width, 420.0);
        assert_eq!(a.terminal_width, 780.0);
        let b = compute(input(&docks, Some(2), true, false));
        assert_eq!(b.sftp_width, 0.0);
        assert_eq!(b.terminal_width, 1200.0);
        // 不在终端页（面板不可用）时 A 的面板也不占宽度。
        let away = compute(input(&docks, Some(1), false, false));
        assert_eq!(away.sftp_width, 0.0);
    }

    #[test]
    fn ai_panel_stays_global_while_sftp_is_per_tab() {
        let mut docks = DockState::default();
        docks.set_sftp_open_for(1, true);
        // AI 开着、窗口 900 宽：A 要放两块 → 收起 AI；B 只有 AI → 不收。
        let mut narrow_a = input(&docks, Some(1), true, true);
        narrow_a.window_width = 900.0;
        assert!(compute(narrow_a).collapse_ai);
        let mut narrow_b = input(&docks, Some(2), true, true);
        narrow_b.window_width = 900.0;
        let b = compute(narrow_b);
        assert!(!b.collapse_ai);
        assert!(b.ai_width > 0.0);
    }

    #[test]
    fn the_overview_is_remembered_per_tab_and_closed_on_other_tabs() {
        let mut docks = DockState::default();
        docks.set_overview_open_for(1, true);
        assert!(docks.overview_open_for(Some(1)));
        // 切到别的标签：默认关；没有标签也算关。
        assert!(!docks.overview_open_for(Some(2)));
        assert!(!docks.overview_open_for(None));
        // 标签 1 关掉了：记录跟着清掉，同号的新标签不会继承。
        docks.forget_dead_sftp_tabs(&HashSet::from([2]));
        assert!(!docks.overview_open_for(Some(1)));
    }

    const TABS: [(u64, Option<i64>); 4] = [(1, Some(7)), (2, None), (3, Some(9)), (4, Some(7))];

    #[test]
    fn the_dock_goes_to_the_active_terminal_of_the_host_else_its_first_one() {
        // 激活的终端标签就是这台主机的：用它（哪怕不是第一个）。
        assert_eq!(pick_dock_tab(&TABS, Some(4), 7), Some(4));
        // 激活的是别的主机 / 空标签 / 没有激活的：用这台主机的第一个终端标签。
        assert_eq!(pick_dock_tab(&TABS, Some(3), 7), Some(1));
        assert_eq!(pick_dock_tab(&TABS, Some(2), 7), Some(1));
        assert_eq!(pick_dock_tab(&TABS, None, 7), Some(1));
        assert_eq!(pick_dock_tab(&TABS, None, 9), Some(3));
        // 激活标签号不存在：同样退到第一个。
        assert_eq!(pick_dock_tab(&TABS, Some(99), 9), Some(3));
    }

    #[test]
    fn without_a_terminal_tab_for_the_host_nothing_is_docked() {
        assert_eq!(pick_dock_tab(&TABS, Some(1), 5), None);
        assert_eq!(
            dock_route(&TABS, Some(1), 5, None),
            Err(DockRefusal::NoTerminal)
        );
        assert_eq!(dock_route(&[], None, 7, None), Err(DockRefusal::NoTerminal));
        // 没有终端标签时，哪怕面板里有视图也先说没有终端。
        assert_eq!(
            dock_route(&TABS, None, 5, Some(3)),
            Err(DockRefusal::NoTerminal)
        );
    }

    #[test]
    fn an_existing_panel_view_with_running_transfers_blocks_the_dock() {
        // 面板里没有这台主机的视图 / 就是同一个视图：直接挂。
        assert_eq!(dock_route(&TABS, Some(1), 7, None), Ok(1));
        // 已有另一个视图但空闲：让位（路由放行，调用方负责收尾旧视图）。
        assert_eq!(dock_route(&TABS, Some(1), 7, Some(0)), Ok(1));
        // 它还有传输在跑：拒绝，别丢它的任务。
        assert_eq!(
            dock_route(&TABS, Some(1), 7, Some(2)),
            Err(DockRefusal::PanelBusy)
        );
    }

    #[test]
    fn the_dock_entry_texts_exist_in_both_languages() {
        for msg in [
            DockMsg::DockBesideTerminal,
            DockMsg::DockTip,
            DockMsg::DockNoTerminal,
            DockMsg::DockPanelBusy,
            DockMsg::AskAiCollapsedFiles,
            DockMsg::Reconnect,
        ] {
            assert!(!msg.zh().is_empty() && !msg.en().is_empty());
            assert_ne!(msg.zh(), msg.en());
        }
        assert!(!DockRefusal::NoTerminal.text().is_empty());
        assert_ne!(
            DockRefusal::NoTerminal.text(),
            DockRefusal::PanelBusy.text()
        );
    }

    #[gpui::test]
    fn narrow_window_ai_panel_gets_full_min_width_and_ask_ai_collapses_file_dock(
        cx: &mut ::gpui::TestAppContext,
    ) {
        use crate::main_window::MainWindow;
        use crate::main_window::nav::MainView;
        use crate::main_window::panel_width::PANEL_MIN;
        use crate::settings::{SftpDockSide, SftpLocalDir};
        use crate::settings_store::AppSettings;

        if std::env::var_os("ZEETERM_DATA_DIR").is_none() {
            return;
        }
        let local = tempfile::Builder::new()
            .prefix("zeeterm-u79-l1-")
            .tempdir()
            .expect("tempdir");
        let local_path = local.path().to_string_lossy().into_owned();
        cx.update(|cx| {
            gpui_kit::init(cx);
            let settings = AppSettings::init_for_test(cx);
            settings.update(cx, |model, mcx| {
                model.update_with(mcx, |s| {
                    s.sftp_local_dir = SftpLocalDir::Custom;
                    s.sftp_local_dir_custom = local_path.clone();
                    s.sftp_dock_side = SftpDockSide::Right;
                });
            });
        });
        let window = cx.add_window(MainWindow::new);
        window
            .update(cx, |main, window, cx| {
                main.show_view(MainView::Terminal, window, cx);
                let tab_id = main
                    .workspace
                    .update(cx, |ws, _cx| ws.push_test_host_tab("web-1", 7));
                main.tree.collapsed = false;
                main.tree.width = 220.0;
                main.window_width = 720.0;

                // 1. 720 宽打开 AI：临时收起主机树（不改保存的 tree.collapsed），AI 宽度至少 320。
                main.toggle_ai_panel(window, cx);
                let layout = main.dock_layout_now(cx);
                assert!(
                    layout.ai_width >= PANEL_MIN,
                    "720 宽下 AI 面板宽度应 >= {PANEL_MIN}，实际 = {}",
                    layout.ai_width
                );
                assert!(
                    !main.tree.collapsed,
                    "临时收起不能修改用户保存的 tree.collapsed"
                );
                assert!(main.tree_collapsed_now(), "界面上主机树处于临时收起状态");

                // 1b. 放宽到 904 仍在 24px 迟滞带内，保持收起；到 960 自动恢复。
                main.window_width = 904.0;
                main.sync_tree_auto(cx);
                assert!(main.tree_collapsed_now(), "904 在迟滞带内保持收起");
                main.window_width = 960.0;
                main.sync_tree_auto(cx);
                assert!(!main.tree_collapsed_now(), "960 放宽后自动展开回来");

                // 1c. 手动操作优先：720 自动收起后用户手动点展开，不再被自动收起。
                main.window_width = 720.0;
                main.sync_tree_auto(cx);
                assert!(main.tree_collapsed_now());
                main.toggle_tree(cx);
                assert!(!main.tree_collapsed_now(), "用户手动展开后必须保持展开");
                main.sync_tree_auto(cx);
                assert!(!main.tree_collapsed_now(), "手动优先，不再自动收起");

                // 2. 800 宽、文件面板已开：点「问 AI」应收起文件面板、留下 AI 并提示。
                main.toggle_ai_panel(window, cx); // 先关 AI（同时清空手动覆盖）
                main.window_width = 800.0;
                main.docks.set_sftp_open_for(tab_id, true);
                #[cfg(debug_assertions)]
                main.test_notices.clear();
                main.ask_ai_with_selection("error: disk full".to_owned(), window, cx);
                assert!(main.docks.ai_open, "点「问 AI」后 AI 面板必须开着");
                assert!(
                    !main.docks.sftp_open_for(Some(tab_id)),
                    "两个放不下时应改收起文件面板，而不是收起 AI"
                );
                #[cfg(debug_assertions)]
                assert!(
                    !main.test_notices.is_empty(),
                    "收起文件面板留下 AI 时应提示一次"
                );
            })
            .expect("window");
    }
}
