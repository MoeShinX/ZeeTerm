//! AI 对话窗口：默认是真实智能体对话（opencode / Codex / Claude Code 三种，
//! [`crate::agent_host::start_agent`]，默认用哪个读设置库的 `ai_default_agent`）；
//! 调试版里还有一个写死脚本的离线演示（`dev_hooks`，发行版没有）。
//!
//! 离线演示**不启动任何智能体进程、不调用模型、不发起网络请求**，脚本按 100ms tick
//! 推进，执行模式只存在内存里，不写设置库。真实模式懒启动：第一次发送时才找安装、
//! 起智能体（Claude Code 是自己的进程，opencode / Codex 开在共用进程里）；宿主事件和确认请求都在同一个 100ms tick 里取走，界面线程不等待。
//! 产品拉起智能体用用户自己的配置（和 0.2.14 一致）；`ZEETERM_AGENT_E2E` 只是自动化测试
//! 是否拉起真实智能体的开关，窗口本身不读它。
//!
//! 真实模式的每个回合结束（或点「停止」时回合还在跑）后，会把对话写进
//! `<数据目录>\ai-history\<智能体>`（和历史面板、Tauri 版共用），写完在底部提示
//! 「已保存到历史」；写文件在后台线程，失败只提示，不影响对话本身。
//!
//! 执行模式沿用 `settings` 表的 `ai_exec_mode`（`manual` / `readonly` / `auto`），
//! 和 AI 智能体窗口、Tauri 版共用；真实模式下工具桥每次执行前都会重新读它。
//! 设置库打不开时窗口照常使用，只在底部提示。
//!
//! 模块划分（纯结构拆分，行为不变）：`text` 界面文案、`demo` 离线脚本、`model`
//! 数据模型、`state` 状态机、`approval` 执行模式与确认、`history` 历史存取、
//! `session` 会话生命周期、`actions` 用户操作、`view` / `history_view` /
//! `window_view` 渲染；嵌在主窗口面板里的那部分在 `embed` 等既有子模块。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use ::gpui::{
    App, ClickEvent, ClipboardItem, EventEmitter, FocusHandle, ImageSource, MouseButton, Resource,
    ScrollHandle, Subscription, Task, Window, WindowBounds, WindowOptions, anchored, deferred,
};
use gpui_kit::base::SelectableText;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::text::{SelectionFormat, TextView};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};
use zeeterm_core::ai::agent::builtin::FailureInfo;
use zeeterm_core::ai::agent::usage::ContextUsage;
use zeeterm_core::ai::agent::{AgentEvent, AgentModelCatalog, ImageAttachment};
use zeeterm_core::ai::bridge::{ApprovalRequest, ExecMode, ExecTargetReport, FileApproval};
use zeeterm_core::ai::files::make_diff;
use zeeterm_core::ai::history::{
    HistoryAnchor, HistoryDraft, HistoryMessage, HistoryRecord, HistoryStore, HistorySummary,
    is_secret_key, now_ms,
};
use zeeterm_core::ai::safety::DangerLevel;
use zeeterm_core::store::Database;

use crate::agent_host::{
    AgentSession, HostTarget, load_endpoint, send_with_images_unless_cancelled, start_agent,
    start_builtin_agent,
};
use crate::agent_setup::builtin::{self, RemoteModels};
use crate::agent_setup::{self, AgentKind, Availability};
use crate::agent_text::{
    BODY_PREVIEW_CHARS, LinkAction, MESSAGES_PER_PAGE, OUTPUT_PREVIEW_CHARS, OUTPUT_PREVIEW_LINES,
    clip_text, diff_summary, file_danger_reason, fold_diff, input_is_dangerous, link_action,
    markdown_fence, needs_expand, one_line_summary, redact_paths, visible_command_text,
    visible_start,
};
use crate::agent_tools::{
    self, CallView, ExecInfo, LastItem, Location, Phase, RetryNotice, ToolRow, Tracked,
};
use crate::ai_terminals::terminals;
use crate::app_theme::Tokens;
use crate::host_activity;
use crate::i18n::{Msg, t};
use crate::install_state;
use crate::menu_kit;
use crate::ssh_backend::runtime;

/// 下一个对话的编号。
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

/// 脚本推进间隔；和 AI 智能体窗口、终端窗口的轮询节奏一致。
const TICK_INTERVAL: Duration = Duration::from_millis(100);
/// 会话事件一拍没取完（见 `session::drain_limited`）时，下一拍提前到这个间隔，别等满 100ms。
const BACKLOG_INTERVAL: Duration = Duration::from_millis(16);
/// 点了消息上的「复制」之后，对勾和「已复制」留多久。
const COPIED_FLASH: Duration = Duration::from_millis(1500);

/// 调试版里让窗口从离线演示开始的钩子（走 `dev_hooks`，发行版读不到）。
const DEMO_ENV: &str = "ZEETERM_AGENT_DEMO";

// 拆到子模块里的名字在这里留一份绑定：子模块用 `use super::*` 取用，路径不变。
use approval::{
    AllowAllGate, ModeSwitch, approval_input, mode_is_persisted, mode_label, open_settings_db,
};
use demo::{
    DENIED_ERROR, DemoInput, MARKDOWN_SAMPLE, STOPPED_ERROR, TurnEvent, TurnScript,
    demo_toggle_available, start_in_real_mode,
};
use fence::{StartVerdict, TurnFence};
use history::{
    HistorySaveOutcome, continue_conversation, delete_history_record, history_host,
    history_id_for_turn, history_meta, history_store, history_title, history_tool_status,
    load_history_record, resume_session_id,
};
use model::{
    ApprovalDetail, ApprovalState, AssistantMessage, BodyMode, CardKind, ChatMessage, HistoryPanel,
    ModelChoice, Notice, PREVIEW_LIMIT, PendingApproval, RealApproval, ToolCard, ToolInput,
    ToolStatus, assistant_copy_text, body_markdown, body_mode, card_detail_lines, card_status_text,
    clipped_body, content_preview, copy_group, copy_menu_choice, history_tool_card,
    host_names_label, model_choices, model_label, next_model_index, notice_copy_text,
    push_paragraph, redact_tool_input, selected_targets, toggle_host_selection,
    tool_history_status, tool_output_text,
};
use model_notes::{ModelNotes, Note};
use session::{HostEvent, load_hosts};
use state::ChatState;
use text::ChatMsg;
use view::{code_block_copy_text, link_click_notice, table_tsv};
use window_view::allow_all_dialog;

mod actions;
mod agent_ui;
mod approval;
mod builtin_ui;
mod composer;
mod demo;
mod embed;
mod exec_state;
mod fence;
mod follow_scroll;
mod history;
mod history_view;
mod model;
mod model_notes;
mod queue;
mod queue_view;
mod reason;
mod session;
mod state;
mod text;
mod usage_view;
mod view;
mod window_view;

#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod tests;

pub use approval::AgentChatEvent;
pub(crate) use approval::{
    allow_all_message, allow_all_title, load_exec_mode, mode_setting, mode_switch_needs_confirm,
    save_exec_mode,
};
// 设置页和面板显示执行模式用同一套（以库为准、按库版本跟随），见 `exec_state`。
pub(crate) use exec_state::ExecState;
pub(crate) use view::link_click_opens;

pub use embed::EmbedContext;

/// 「目标主机」里的一台主机；只留执行需要的字段。
type HostChoice = HostTarget;

pub struct AgentChatDemo {
    /// 真实模式用的执行模式（读自设置库的 `ai_exec_mode`，和工具桥读的是同一个）和读写它的错误；
    /// 显示的值只跟着库走（写成功才变，别处改了会跟上，读不出来按逐条确认），见 `exec_state`。
    exec: ExecState,
    /// 离线演示用的执行模式：只存在内存里，**不写设置库**（审查 M2：旧版在演示里
    /// 点一下就把真实的审批策略改成了全部放行）。
    demo_mode: ExecMode,
    chat: ChatState,
    /// 设置库；打不开时为 `None`，窗口照常使用。
    db: Option<Database>,
    storage_error: Option<String>,
    /// 当前是不是真实模式（产品默认）；调试版里可以切到离线演示。
    real: bool,
    /// 主机库里的主机（可选的执行目标）。
    hosts: Vec<HostChoice>,
    /// 用户选中的目标主机 id；默认一台都不选。
    selected_hosts: Vec<i64>,
    /// 这个对话用哪个智能体（0.2.14：每个对话固定一个，中途换 = 新开对话）。默认读设置库的
    /// `ai_default_agent`，面板顶部的下拉可以改。
    agent: AgentKind,
    /// 三种智能体的最新状态（进程级的那一份，每个节拍刷新一次）。
    status: agent_setup::Snapshot,
    /// 已经套用到模型下拉的目录键（智能体 + 路径 + 版本）；换了才重新套用。
    applied_catalog: Option<String>,
    /// 「默认」+ 模型目录。
    models: Vec<ModelChoice>,
    model_index: usize,
    /// 真实会话；第一条消息发出时才建。
    session: Option<AgentSession>,
    /// 回合编号和"后台正在找安装 / 起进程"的标记：后台结果带着编号回来，只认当前的（见 `fence`）。
    fence: TurnFence,
    /// 这个窗口给安装前检查登记的真实回合；回合进行中是 `Some`，窗口没了随 `Drop` 撤销。
    ai_turn: Option<install_state::Registration>,
    /// 这次启动的取消标记：启动期间点停止 / 新对话就置位，后台任务发第一条消息前会看它。
    start_cancel: Option<Arc<AtomicBool>>,
    /// 这个窗口登记在「AI 使用中」里的主机。
    activity_hosts: Vec<i64>,
    /// 这个对话在 AI 终端登记表里的编号（标签上的活动点按对话各记一份）。
    owner_id: u64,
    /// 「思考中」上次画出来时的已等秒数：秒数变了才重画（节拍里 100 ms 一次，不用每次都画）。
    thinking_sec: Option<u64>,
    /// 起进程期间用户点了「停止」：会话起来之后直接关掉。
    stop_requested: bool,
    /// 后台结果出口和入口。
    host_tx: Sender<HostEvent>,
    host_rx: Receiver<HostEvent>,
    /// 上一拍会话事件没取完（限量停下）：下一拍要提前来，排队消息也要等追平了才发（见 `drain_session`）。
    drain_backlog: bool,
    /// 启动 / 发送失败的底部提示。
    footer_error: Option<String>,
    /// 点链接之后的底部提示（复制了什么网址，或为什么没复制）。
    link_notice: Option<Notice>,
    /// 刚点过「复制」的那条消息的键和时刻：键对上的按钮在 [`COPIED_FLASH`] 内显示对勾和「已复制」。
    copied: Option<(String, Instant)>,
    /// 对话区最多画多少条消息（更早的折叠，点按钮再多画一页）。
    shown_messages: usize,
    /// 历史面板：关着 / 列表 / 查看一条。
    history: HistoryPanel,
    /// 历史列表缓存（打开面板和增删之后刷新）。
    history_rows: Vec<HistorySummary>,
    /// 后台正在读取历史列表。
    history_loading: bool,
    /// 历史列表后台加载代次：关闭面板、切换智能体或再次刷新时递增，丢弃旧结果。
    history_load_gen: u64,
    /// 当前对话开始（或续接）时对应的清空历史代次，用于感知设置页「清空历史」。
    history_clear_epoch: u64,
    /// 是否已经提示过当前历史在别的窗口被删除（避免重复刷屏）。
    history_deleted_notice_shown: bool,
    /// 历史列表 / 查看 / 删除的错误（`HistoryError` 的文字）。
    history_error: Option<String>,
    /// 已点过一次「删除」的历史 id；同一时间只允许一行。
    history_armed: Option<String>,
    /// 查看历史时最多画多少条消息。
    history_shown: usize,
    /// 查看历史时已经选择显示全部输出的消息下标。
    history_full: HashSet<usize>,
    /// 点「继续」后记下的智能体会话 id：下一次懒启动时交给驱动，之后清掉。
    pending_resume: Option<String>,
    /// 这次启动要的是续接：会话起来后没接上（opencode / codex 立刻知道）就提示"上下文没带过去"。
    resume_requested: bool,
    /// 要补给模型的旁注（续接后的新密钥、改绑目标、终端换了）：只拼进发给智能体的文本，不进界面
    /// 和历史；消息发出去之后才清（见 `model_notes`）。
    model_notes: ModelNotes,
    /// 启动失败时要放回输入框的那条消息（0.2.14：启动失败输入框里的字不丢，消息也不进对话）。
    unsent_text: Option<String>,
    /// 启动失败时要放回输入框的待发图片附件。
    unsent_images: Vec<crate::clipboard_image::PastedImage>,
    /// 输入框里当前已粘贴、等待随下一条消息发送的图片附件。
    pending_images: Vec<crate::clipboard_image::PastedImage>,
    /// 后台正在读取的粘贴图片名额（避免连贴时超限）。
    loading_image_slots: usize,
    /// 对话代次：新对话或续接另一条历史后递增，用于丢弃切对话前尚未读完的粘贴图片。
    conversation_gen: u64,
    /// 失败后等着放回输入框（放回需要窗口，节拍里做）。
    restore_input: Option<String>,
    /// 「已打开历史会话…」的底部提示。
    resume_notice: Option<String>,
    /// 这个对话的历史 id：第一次真实发送时分配，之后的回合写回同一个文件；「新对话」清空，
    /// 「继续」历史会话时换成那条历史的 id。
    history_id: Option<String>,
    /// 存历史的结果：成功是「已保存到历史」，失败是 `HistoryError` 的文字。
    history_save: Option<Notice>,
    /// 正在编辑的排队消息：编号 + 编辑用的输入框（保存或取消后清掉）。
    queue_edit: Option<(u64, Entity<TextareaState>)>,
    /// 输入框现在显示的是不是「回合进行中」的提示（变了才去改占位文字）。
    placeholder_queueing: bool,
    input: Entity<TextareaState>,
    scroll: ScrollHandle,
    /// 按用户意图驱动的自动跟底状态（嵌入面板与独立窗口共用，见 `follow_scroll`）。
    follow: Rc<RefCell<follow_scroll::FollowScroll>>,
    focus: FocusHandle,
    /// 嵌在主窗口面板里时才有：目标主机标签、模型 / 强度选择、输入框高度（见 `embed`）。
    embed: Option<embed::Embed>,
    /// 内置助手（V2-A4）：选中的接口、能力合成要的配置（见 `builtin_ui`）。
    builtin: builtin_ui::BuiltinPanel,
    /// 独立窗口里「全部放行」的确认状态（嵌入面板的确认由主窗口弹，见 [`AgentChatEvent`]）。
    allow_all_gate: AllowAllGate,
    _input_events: Subscription,
    _tick: Task<()>,
}

impl EventEmitter<AgentChatEvent> for AgentChatDemo {}

impl AgentChatDemo {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();

        let (db, storage_error) = match open_settings_db() {
            Ok(db) => (Some(db), None),
            Err(err) => (None, Some(err)),
        };
        // 版本先于模式读取：读完之后别的窗口再写，下一个节拍会发现版本变了而重读。
        let exec = match &db {
            Some(db) => ExecState::new(db.data_version().ok(), load_exec_mode(db)),
            None => ExecState::unavailable(),
        };

        let demo_hook = crate::dev_hooks::var(DEMO_ENV);
        let real = start_in_real_mode(demo_hook.as_deref());
        let (hosts, host_error) = load_hosts(db.as_ref());
        let (host_tx, host_rx) = std::sync::mpsc::channel();
        let agent = agent_setup::default_agent(db.as_ref());

        // 不设 `auto_grow`：嵌入面板（可拖高度，默认 75px）和独立窗口（固定 72px）都由外层
        // `.h(...)` 决定框高；`auto_grow(1, 4)` 会把内部文本元素的 `min_size.height` 顶到
        // 4 行高，反过来撑破 75px / 72px 框盖住下方工具栏，同时把拖高后的显示行数锁死在 4 行。
        // 保持默认 `PlainText`（`rows = 1`）时，文本框精确填满外层高度，超出即框内滚动。
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t(ChatMsg::InputPlaceholder))
                .submit_on_enter(true)
        });
        let _input_events = cx.subscribe_in(&input, window, |this, _input, event, window, cx| {
            if let InputEvent::PressEnter { shift, .. } = event
                && !*shift
            {
                this.send(window, cx);
            }
        });

        let mut this = Self {
            exec,
            demo_mode: ExecMode::Manual,
            chat: ChatState::default(),
            db,
            storage_error,
            real,
            hosts,
            selected_hosts: Vec::new(),
            agent,
            status: agent_setup::snapshot(),
            applied_catalog: None,
            models: vec![ModelChoice::default()],
            model_index: 0,
            session: None,
            fence: TurnFence::default(),
            ai_turn: None,
            start_cancel: None,
            activity_hosts: Vec::new(),
            owner_id: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            thinking_sec: None,
            stop_requested: false,
            host_tx,
            host_rx,
            drain_backlog: false,
            footer_error: host_error,
            link_notice: None,
            copied: None,
            shown_messages: MESSAGES_PER_PAGE,
            history: HistoryPanel::Closed,
            history_rows: Vec::new(),
            history_loading: false,
            history_load_gen: 0,
            history_clear_epoch: history_store().current_clear_epoch(),
            history_deleted_notice_shown: false,
            history_error: None,
            history_armed: None,
            history_shown: MESSAGES_PER_PAGE,
            history_full: HashSet::new(),
            pending_resume: None,
            resume_requested: false,
            model_notes: ModelNotes::default(),
            unsent_text: None,
            unsent_images: Vec::new(),
            pending_images: Vec::new(),
            loading_image_slots: 0,
            conversation_gen: 0,
            restore_input: None,
            resume_notice: None,
            history_id: None,
            history_save: None,
            queue_edit: None,
            placeholder_queueing: false,
            input,
            scroll: ScrollHandle::new(),
            follow: Rc::new(RefCell::new(follow_scroll::FollowScroll::new())),
            focus,
            embed: None,
            builtin: builtin_ui::BuiltinPanel::default(),
            allow_all_gate: AllowAllGate::default(),
            _input_events,
            _tick: Task::ready(()),
        };
        if this.is_builtin() {
            this.pick_default_builtin_endpoint();
        }
        this._tick = cx.spawn_in(window, async move |this, cx| {
            let mut interval = TICK_INTERVAL;
            loop {
                cx.background_executor().timer(interval).await;
                let alive = this.update_in(cx, |this, window, cx| {
                    let mut changed = this.sync_agent_state();
                    if this.sync_exec_mode() {
                        changed = true;
                    }
                    if this.sync_external_history_deletions(cx) {
                        changed = true;
                    }
                    if let Some(text) = this.restore_input.take() {
                        this.input
                            .update(cx, |state, cx| state.set_value(text, window, cx));
                        changed = true;
                    }
                    if this.poll_host_events(cx) {
                        changed = true;
                    }
                    if this.drain_session() {
                        changed = true;
                    }
                    // 会话事件还没取完时不发排队消息：旧回合 TurnEnd 之后队列里可能还有它的尾巴，
                    // 抢先开新回合会让这些事件落进新回合。
                    if !this.drain_backlog && this.flush_queue(window, cx) {
                        changed = true;
                    }
                    if this.sync_input_placeholder(window, cx) {
                        changed = true;
                    }
                    if !this.drain_backlog && this.flush_queue(window, cx) {
                        changed = true;
                    }
                    if this.chat.advance(this.demo_mode) {
                        changed = true;
                    }
                    if this.thinking_tick() {
                        changed = true;
                    }
                    // 「已复制」的对勾到点就收回；只重画，不能借 `changed` 把对话滚到底部。
                    if this.expire_copied() {
                        cx.notify();
                    }
                    if changed {
                        // 是否跟底只看用户意图（见 `follow_scroll`），嵌入面板与独立窗口一致；
                        // 真正贴底由 `FollowScrollFrame` 在每帧 `prepaint`（含异步 Markdown 重排帧）保证。
                        this.scroll_if_following();
                        cx.notify();
                    }
                    this.drain_backlog
                });
                match alive {
                    Ok(backlog) => {
                        interval = if backlog {
                            BACKLOG_INTERVAL
                        } else {
                            TICK_INTERVAL
                        };
                    }
                    Err(_) => break,
                }
            }
        });
        this
    }

    /// 打开窗口时把焦点放到输入框，方便直接输入。
    pub fn input_focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }

    /// 用户动作明确要求回到最底（发新消息、点「回到底部」、新对话、继续历史等）：恢复跟随并贴底。
    pub(super) fn jump_to_bottom(&mut self) {
        self.follow.borrow_mut().jump_to_bottom();
        self.scroll.scroll_to_bottom();
    }

    /// 内容或回合状态自身变化：仅在用户仍处于跟随模式时保持贴底，绝不打断用户上翻阅读。
    pub(super) fn scroll_if_following(&mut self) {
        if self.follow.borrow().is_following() {
            self.scroll.scroll_to_bottom();
        }
    }

    /// 当前是否处于「自动跟到底部」模式。
    #[cfg(any(test, debug_assertions))]
    pub(super) fn is_following_bottom(&self) -> bool {
        self.follow.borrow().is_following()
    }

    /// 是否显示「回到底部」悬浮按钮：仅在不跟随、历史面板关闭、有消息、且确实不在底部时显示。
    pub(super) fn show_back_to_bottom(&self) -> bool {
        if self.history != HistoryPanel::Closed {
            return false;
        }
        let off = f32::from(self.scroll.offset().y);
        let max = f32::from(self.scroll.max_offset().y);
        self.follow
            .borrow()
            .show_back_to_bottom(off, max, !self.chat.messages.is_empty())
    }

    /// 键盘翻页（PageUp / PageDown / Home / End）：仅在未聚焦输入框、历史面板关闭且无修饰键时响应，
    /// 并同步更新自动跟随意图。
    pub(super) fn handle_scroll_key(
        &mut self,
        event: &::gpui::KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.history != HistoryPanel::Closed {
            return;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.shift || mods.function {
            return;
        }
        if self.input.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        if self
            .queue_edit
            .as_ref()
            .is_some_and(|(_, state)| state.read(cx).focus_handle(cx).is_focused(window))
        {
            return;
        }
        let max_y = f32::from(self.scroll.max_offset().y);
        if max_y <= 1.0 {
            return;
        }
        let cur_y = f32::from(self.scroll.offset().y);
        let page = f32::from(self.scroll.bounds().size.height).max(160.0) * 0.85;
        let (new_y, up) = match event.keystroke.key.as_str() {
            "pageup" => ((cur_y + page).min(0.0), true),
            "pagedown" => ((cur_y - page).max(-max_y), false),
            "home" => (0.0, true),
            "end" => (-max_y, false),
            _ => return,
        };
        let cur_x = self.scroll.offset().x;
        self.scroll.set_offset(::gpui::point(cur_x, px(new_y)));
        self.follow.borrow_mut().on_user_scroll_to(new_y, max_y, up);
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for AgentChatDemo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 没有组件库 `Root` 的窗口自己对齐 rem 基准（界面字号）；`Root` 管的窗口同一个值。
        crate::typography::sync_window_rem(window);
        // 嵌在主窗口右侧面板里时画紧凑版（标题由面板外壳画），独立窗口画完整版。
        if self.embed.is_some() {
            return self.render_embedded(window, cx);
        }
        let asking = self.allow_all_gate.asking();
        let window_view = self.render_window(cx).into_any_element();
        let dialog = asking.then(|| allow_all_dialog(&cx.entity(), window, cx));
        div()
            .size_full()
            .relative()
            .child(window_view)
            .children(dialog)
            .into_any_element()
    }
}

impl Drop for AgentChatDemo {
    fn drop(&mut self) {
        // 窗口关掉：显式 shutdown 会话、收回回合计数和「AI 使用中」标记。
        self.teardown();
    }
}

/// 打开 AI 对话窗口；同一个进程可以开多个。
pub fn open_agent_chat_window(cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            size(::gpui::px(920.0), ::gpui::px(640.0)),
            cx,
        )),
        focus: true,
        ..crate::window_frame::app_options()
    };
    let _ = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| AgentChatDemo::new(window, cx));
        window.set_window_title(t(ChatMsg::WindowTitle));
        window.focus(&view.read(cx).input_focus_handle(cx), cx);
        view
    });
}
