//! 文件视图的渲染：把 `SftpDemo` 的状态画成界面。
//!
//! 外观对照 0.2.14 的 `SftpFilePane.tsx`（工具栏、列头、虚拟列表、状态栏）和 `SftpTabView.tsx`
//! （两栏 / 停靠布局、传输队列）。颜色一律从 `Tokens` 取，深浅两套主题自动跟着变。
//! 对话框和右键菜单在 `view_dialogs.rs`。

use std::ops::Range;

use ::gpui::{ExternalPaths, MouseButton, MouseDownEvent, SharedString, Window, px};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use zeeterm_core::sftp::path::file_name;
use zeeterm_core::sftp::transfer::{ConflictAction, Direction, TransferState};

use super::drag::{SftpDrag, SftpDragChip};
use super::engine::{conflict_compare, state_label};
use super::menu::Side;
use super::model::{
    Column, Entry, EntryKind, LinkBase, LinkInfo, adaptive_columns, cell_text, collapse_crumbs,
    compact_columns, hidden_count, local_at_top, local_crumbs, local_stacked, remote_crumbs,
};
use super::{Phase, SftpDemo, SftpMsg, queue};
use crate::app_theme::Tokens;
use crate::i18n::{Msg, t};
use crate::icons::Ico;
use crate::typography::{Role, Typo as _};

/// 本文件（文件视图的界面外壳）自己的文案。
#[derive(Clone, Copy, Debug)]
enum SftpViewMsg {
    CloseBusyPrefix,
    CloseBusySuffix,
    KeepTransferring,
    CancelAndClose,
    FollowCwd,
    FollowCwdTooltip,
    Back,
    Forward,
    Up,
    OpenInTerminalHere,
    Refresh,
    HideHidden,
    ShowHidden,
    Filter,
    CloseLocalPane,
    ReadingDir,
    NoMatches,
    NotConnected,
    EmptyDir,
    EmptyHiddenPrefix,
    EmptyHiddenSuffix,
    ShowLocalPane,
    HideLocalPane,
    LocalPaneButton,
    ThisComputer,
    NotUtf8Badge,
    Cancelling,
    Cancel,
    RelayRetry,
    Close,
    CancelDelete,
    ConflictTitlePrefix,
    ConflictWaitingPrefix,
    ConflictWaitingSuffix,
    SourcePrefix,
    TargetPrefix,
    Overwrite,
    Skip,
    Resume,
    Rename,
    OverwriteAll,
    SkipAll,
    QueueTitle,
    Collapse,
    Expand,
    QueueEmpty,
    QueueEmptyDual,
    ClearFinished,
    Pause,
    ResumeTransfer,
    Retry,
    CancelTransfer,
    Remove,
    Failed,
    ReconcileMismatch,
    SelectedPrefix,
    OpenFolder,
    SavedToPrefix,
    TargetPathPrefix,
    CopyPath,
    ShowDetails,
    HideDetails,
}

impl Msg for SftpViewMsg {
    fn zh(&self) -> &'static str {
        match *self {
            Self::CloseBusyPrefix => "还有 ",
            Self::CloseBusySuffix => " 项传输 / 删除没完成，关闭窗口会取消它们",
            Self::KeepTransferring => "继续传输",
            Self::CancelAndClose => "取消并关闭",
            Self::FollowCwd => "跟随终端目录",
            Self::FollowCwdTooltip => {
                "终端里 cd 之后，远端栏跟着换目录；在面板里手动换目录会自动关掉"
            }
            Self::Back => "后退 (Alt+←)",
            Self::Forward => "前进 (Alt+→)",
            Self::Up => "返回上级 (Backspace)",
            Self::OpenInTerminalHere => "在终端中打开此目录",
            Self::Refresh => "刷新 (F5)",
            Self::HideHidden => "隐藏隐藏文件",
            Self::ShowHidden => "显示隐藏文件",
            Self::Filter => "过滤",
            Self::CloseLocalPane => "关闭本地栏",
            Self::ReadingDir => "读取目录中…",
            Self::NoMatches => "没有匹配的条目",
            Self::NotConnected => "还没连上",
            Self::EmptyDir => "空目录",
            Self::EmptyHiddenPrefix => "空目录（",
            Self::EmptyHiddenSuffix => " 个隐藏文件）",
            Self::ShowLocalPane => "显示本地栏",
            Self::HideLocalPane => "隐藏本地栏",
            Self::LocalPaneButton => "本地",
            Self::ThisComputer => "此电脑",
            Self::NotUtf8Badge => "非 UTF-8 名字",
            Self::Cancelling => "取消中…",
            Self::Cancel => "取消",
            Self::RelayRetry => "改为经本机中转重试",
            Self::Close => "关闭",
            Self::CancelDelete => "取消删除",
            Self::ConflictTitlePrefix => "同名文件：",
            Self::ConflictWaitingPrefix => "另有 ",
            Self::ConflictWaitingSuffix => " 个在等",
            Self::SourcePrefix => "源 ",
            Self::TargetPrefix => "目标 ",
            Self::Overwrite => "覆盖",
            Self::Skip => "跳过",
            Self::Resume => "续传",
            Self::Rename => "重命名",
            Self::OverwriteAll => "全部覆盖",
            Self::SkipAll => "全部跳过",
            Self::QueueTitle => "传输队列",
            Self::Collapse => "收起",
            Self::Expand => "展开",
            Self::QueueEmpty => {
                "还没有传输任务。右键选“上传到远端 / 下载到本地”，或者把文件拖进来。"
            }
            Self::QueueEmptyDual => {
                "还没有传输任务。右键选“传到左侧 / 传到右侧”，或者把文件拖到另一栏。"
            }
            Self::ClearFinished => "清除历史",
            Self::Pause => "暂停",
            Self::ResumeTransfer => "继续",
            Self::Retry => "重试",
            Self::CancelTransfer => "取消",
            Self::Remove => "移除",
            Self::Failed => "失败",
            Self::ReconcileMismatch => "核对不一致",
            Self::SelectedPrefix => "选中 ",
            Self::OpenFolder => "打开所在文件夹",
            Self::SavedToPrefix => "保存至：",
            Self::TargetPathPrefix => "目标：",
            Self::CopyPath => "复制路径",
            Self::ShowDetails => "展开详情",
            Self::HideDetails => "收起详情",
        }
    }

    fn en(&self) -> &'static str {
        match *self {
            Self::CloseBusyPrefix => "",
            Self::CloseBusySuffix => {
                " transfer / delete tasks are unfinished; closing the window will cancel them"
            }
            Self::KeepTransferring => "Keep Transferring",
            Self::CancelAndClose => "Cancel and Close",
            Self::FollowCwd => "Follow Terminal Directory",
            Self::FollowCwdTooltip => {
                "After cd in the terminal, the remote pane follows; changing it manually in the pane turns this off"
            }
            Self::Back => "Back (Alt+←)",
            Self::Forward => "Forward (Alt+→)",
            Self::Up => "Up (Backspace)",
            Self::OpenInTerminalHere => "Open in Terminal",
            Self::Refresh => "Refresh (F5)",
            Self::HideHidden => "Hide Hidden Files",
            Self::ShowHidden => "Show Hidden Files",
            Self::Filter => "Filter",
            Self::CloseLocalPane => "Close Local Pane",
            Self::ReadingDir => "Reading directory…",
            Self::NoMatches => "No matching entries",
            Self::NotConnected => "Not connected",
            Self::EmptyDir => "Empty directory",
            Self::EmptyHiddenPrefix => "Empty (",
            Self::EmptyHiddenSuffix => " hidden)",
            Self::ShowLocalPane => "Show Local Pane",
            Self::HideLocalPane => "Hide Local Pane",
            Self::LocalPaneButton => "Local",
            Self::ThisComputer => "This PC",
            Self::NotUtf8Badge => "Non-UTF-8 name",
            Self::Cancelling => "Cancelling…",
            Self::Cancel => "Cancel",
            Self::RelayRetry => "Retry via This Computer",
            Self::Close => "Close",
            Self::CancelDelete => "Cancel Delete",
            Self::ConflictTitlePrefix => "Name conflict: ",
            Self::ConflictWaitingPrefix => "",
            Self::ConflictWaitingSuffix => " more waiting",
            Self::SourcePrefix => "Source ",
            Self::TargetPrefix => "Target ",
            Self::Overwrite => "Overwrite",
            Self::Skip => "Skip",
            Self::Resume => "Resume",
            Self::Rename => "Rename",
            Self::OverwriteAll => "Overwrite All",
            Self::SkipAll => "Skip All",
            Self::QueueTitle => "Transfer Queue",
            Self::Collapse => "Collapse",
            Self::Expand => "Expand",
            Self::QueueEmpty => {
                "No transfers yet. Right-click and choose \"Upload to Remote / Download to Local\", or drag files in."
            }
            Self::QueueEmptyDual => {
                "No transfers yet. Right-click and choose \"Transfer to Left / Transfer to Right\", or drag files to the other pane."
            }
            Self::ClearFinished => "Clear History",
            Self::Pause => "Pause",
            Self::ResumeTransfer => "Resume",
            Self::Retry => "Retry",
            Self::CancelTransfer => "Cancel",
            Self::Remove => "Remove",
            Self::Failed => "Failed",
            Self::ReconcileMismatch => "Mismatch",
            Self::SelectedPrefix => "Selected ",
            Self::OpenFolder => "Open Containing Folder",
            Self::SavedToPrefix => "Saved to: ",
            Self::TargetPathPrefix => "Target: ",
            Self::CopyPath => "Copy Path",
            Self::ShowDetails => "Show Details",
            Self::HideDetails => "Hide Details",
        }
    }
}

/// 顶部信息行的高度：和标签条、列头同高（32），不比它们高。
const HEADER_HEIGHT: f32 = 32.0;

/// 工具栏里过滤框的宽度：栏宽够就 120，窗口收窄时先让过滤框让位，免得它把路径栏挤没、
/// 还伸出栏外（独立文件窗口最窄 640，两栏各约 316）。停靠面板里一直是窄版。宽度还没量到（0）按宽版。
pub(super) fn filter_width(dock: bool, pane_width: f32) -> f32 {
    if dock {
        return 84.0;
    }
    match pane_width {
        w if w <= 0.0 || w >= 520.0 => 120.0,
        w if w >= 400.0 => 96.0,
        _ => 72.0,
    }
}

/// 传输行要不要换成三行的窄排法（名称 + 按钮 / 进度条 / 大小 + 状态）：只有停靠用的紧凑视图、而且整个视图
/// 窄到放不下一行的「名称 + 大小 + 状态 + 按钮」时才换。左侧边栏的文件页最窄 180 左右，一行排不下会把状态
/// 字截掉；右侧停靠最窄也有 320，宽度不到这个阈值，所以它的样子不变。宽度还没量到（0）按原来的排法。
pub(super) const QUEUE_NARROW_BELOW: f32 = 300.0;

pub(super) fn queue_narrow(dock: bool, view_width: f32) -> bool {
    dock && view_width > 0.0 && view_width < QUEUE_NARROW_BELOW
}

/// 停靠面板宽度不到 420 时，传输行换用紧凑排法（活跃行名称与按钮占一行、大小和状态放下一行，
/// 排队行保持单行并去掉大小；历史行隐藏用时和大小），保证 320px 最窄停靠宽度里文件名不被挤没。
/// 表头和左侧边栏仍按 `QUEUE_NARROW_BELOW`（300）判断，不跟着变。
pub(super) const QUEUE_ROW_STACK_BELOW: f32 = 420.0;

pub(super) fn queue_row_stacked(dock: bool, view_width: f32) -> bool {
    dock && view_width > 0.0 && view_width < QUEUE_ROW_STACK_BELOW
}

/// 宽版传输行里各可选列的可见性（独立文件窗口最窄 640px 时绝不溢出）：
/// 随视图宽度收窄按「来源→目标路径 → 剩余时间 → 速度」依次隐藏，始终保留名称（可伸缩）、大小、状态和按钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowColumns {
    path: bool,
    eta: bool,
    speed: bool,
}

fn row_columns(compact: bool, view_width: f32) -> RowColumns {
    if compact {
        return RowColumns {
            path: false,
            eta: false,
            speed: false,
        };
    }
    if view_width <= 0.0 {
        return RowColumns {
            path: true,
            eta: true,
            speed: true,
        };
    }
    RowColumns {
        path: view_width >= 960.0,
        eta: view_width >= 780.0,
        speed: view_width >= 680.0,
    }
}

/// 窄栏（独立文件窗口两栏各不到 400）里过滤框收成一个放大镜按钮，把地方让给路径栏，点开才是输入框。
/// 停靠面板的工具栏一直是固定窄版，不收。宽度还没量到（0）按宽版。
pub(super) fn filter_compact(dock: bool, pane_width: f32) -> bool {
    !dock && pane_width > 0.0 && pane_width < 400.0
}

/// 工具栏里过滤那一格占多宽：收起时是一个按钮（约 30），展开的窄栏给 120 好打字。
fn filter_slot(dock: bool, pane_width: f32, collapsed: bool) -> f32 {
    if collapsed {
        30.0
    } else if filter_compact(dock, pane_width) {
        120.0
    } else {
        filter_width(dock, pane_width)
    }
}

/// 工具栏里一个图标按钮（`Button::compact`）的宽度，和按钮之间的间距（`gap_1`）。
const TOOL_BUTTON_WIDTH: f32 = 32.0;
const TOOLBAR_GAP: f32 = 4.0;
/// 工具栏左右内边距（`px_2`）加一栏的边框。
const TOOLBAR_PADDING: f32 = 2.0 * 8.0 + 2.0;
/// 面包屑至少要有的宽度：放得下「… ›」加当前目录名的前几个字（再长的名字由它自己截断）。
/// 宽度不够时先收其它东西，不能把面包屑压成 0（停靠面板里本地栏比远端栏多一个关闭按钮，
/// 1554 px 宽的窗口、面板约 650 px 时两栏各约 320，本地栏连当前目录都看不到）。
pub(super) const MIN_CRUMBS_WIDTH: f32 = 80.0;
/// 极窄时给面包屑保底的宽度：别的按钮宁可被裁掉，也要让用户看到自己在哪一级。
const CRUMBS_FLOOR: f32 = 48.0;

/// 一栏工具栏这一帧的排法：哪些东西放、面包屑能分到多宽。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ToolbarPlan {
    /// 放「前进」按钮吗。
    pub(super) forward: bool,
    /// 过滤框收成放大镜按钮吗。
    pub(super) filter_collapsed: bool,
    /// 过滤框是输入框时的宽度。
    pub(super) filter_width: f32,
    /// 面包屑能用的宽度（`0` = 这一栏的宽度还没量到）。
    pub(super) crumbs: f32,
}

/// 工具栏里除了面包屑之外，固定要占的宽度（按钮、过滤那一格、间距、内边距）。
fn toolbar_fixed_width(forward: bool, _is_remote: bool, filter_slot: f32) -> f32 {
    // 后退、上级、刷新、隐藏文件；远端栏多一个「在终端中打开此目录」，本地栏多一个「关闭本地栏」。
    let buttons = 5 + usize::from(forward);
    // 控件个数 = 按钮 + 过滤那一格 + 面包屑，之间各有一个间距。
    let items = buttons + 2;
    TOOLBAR_PADDING
        + buttons as f32 * TOOL_BUTTON_WIDTH
        + filter_slot
        + (items - 1) as f32 * TOOLBAR_GAP
}

/// 定这一栏工具栏的排法。先按原来的规则排（窄的独立窗口里收过滤框、去掉前进）；这样排下来面包屑
/// 还不到 [`MIN_CRUMBS_WIDTH`]，再依次：过滤框收成按钮（正在过滤时缩成最窄的输入框）→ 去掉「前进」
/// （Alt+→ 照样能用）；都做了还是窄，面包屑也至少保底 [`CRUMBS_FLOOR`]。
pub(super) fn toolbar_plan(
    dock: bool,
    is_remote: bool,
    pane_width: f32,
    filter_active: bool,
) -> ToolbarPlan {
    let compact = filter_compact(dock, pane_width);
    let mut plan = ToolbarPlan {
        forward: !compact,
        filter_collapsed: compact && !filter_active,
        filter_width: filter_slot(dock, pane_width, compact && !filter_active),
        crumbs: 0.0,
    };
    if pane_width <= 0.0 {
        return plan;
    }
    let fixed = |plan: &ToolbarPlan| {
        let slot = if plan.filter_collapsed {
            TOOL_BUTTON_WIDTH
        } else {
            plan.filter_width
        };
        toolbar_fixed_width(plan.forward, is_remote, slot)
    };
    if pane_width - fixed(&plan) < MIN_CRUMBS_WIDTH {
        if filter_active {
            plan.filter_width = plan.filter_width.min(72.0);
        } else {
            plan.filter_collapsed = true;
        }
    }
    if pane_width - fixed(&plan) < MIN_CRUMBS_WIDTH {
        plan.forward = false;
    }
    plan.crumbs = (pane_width - fixed(&plan)).max(CRUMBS_FLOOR);
    plan
}

/// 列表一行的高度（0.2.14 是 26，V2-U14 起 14px 文字配 34px 行，不挤）。
const ROW_HEIGHT: f32 = 34.0;

/// 盘符图标的颜色（0.2.14 的 `text-sky-400`）和符号链接（`text-emerald-500`）；文件夹是固定的黄色，见 `icons::folder_icon`。
const FOLDER_COLOR: u32 = 0x38BDF8;
const LINK_COLOR: u32 = 0x10B981;
/// 链接角标的直径（含 1px 边框）。
const LINK_BADGE_SIZE: f32 = 11.0;

/// 链接角标的三个颜色，全部取自当前皮肤的 token。
#[derive(Clone, Copy, Debug, PartialEq)]
struct LinkBadgeColors {
    bg: Hsla,
    border: Hsla,
    arrow: Hsla,
}

/// 正常链接：强调色底 + 强调色上最清楚的箭头；断链：危险色底 + 危险色上最清楚的箭头。两个都带一圈页面底色的描边，
/// 把角标和底下的图标隔开。试过「页面底色 + 强调色箭头」：深色皮肤上圆点和背景融在一起、7px 的细箭头几乎看不见。
fn link_badge_colors(broken: bool, tokens: &Tokens) -> LinkBadgeColors {
    let (bg, arrow) = if broken {
        (tokens.danger, tokens.on_danger)
    } else {
        (tokens.accent, tokens.on_accent)
    };
    LinkBadgeColors {
        bg,
        border: tokens.background,
        arrow,
    }
}

/// 链接的图标（Xftp 那种）：底是目标类型的图标（文件夹 / 文件），左下角叠一个小的快捷方式箭头
/// 表示「这是链接」；断链的角标换成警示色。
fn link_icon(info: &LinkInfo, name: &str, scale: f32, tokens: &Tokens) -> impl IntoElement {
    let base = match info.base {
        LinkBase::Folder => crate::icons::folder_icon(false, 16.0).into_any_element(),
        // 文件类链接的底图和普通文件一样按类型画（V2-U52），角标照旧。
        LinkBase::File => crate::file_icons::file_icon(name, scale, tokens),
    };
    // 角标：颜色全部跟主题走（强调色 / 危险色底，页面底色描边），断链整个换成危险色，
    // 一眼能和正常链接分开。圆形，和侧栏、标题栏上已经改过的徽标一致；尺寸比原来大 1px，留出 1px 的边框。
    let LinkBadgeColors {
        bg: badge_bg,
        border: badge_border,
        arrow,
    } = link_badge_colors(info.broken, tokens);
    div()
        .relative()
        .size(px(16.0))
        .flex_none()
        .child(base)
        .child(
            div()
                .absolute()
                .left(px(-3.0))
                .bottom(px(-2.0))
                .flex()
                .items_center()
                .justify_center()
                .size(px(LINK_BADGE_SIZE))
                .rounded_full()
                .border_1()
                .border_color(badge_border)
                .bg(badge_bg)
                .child(Icon::new(Ico::ArrowUpRight).size(px(8.0)).text_color(arrow)),
        )
}

fn rgb(hex: u32) -> Hsla {
    ::gpui::rgb(hex).into()
}

fn current_year(offset: i64) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    crate::datetime::civil_from_days((now + offset).div_euclid(86_400)).0
}

fn tool_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tip: impl Into<SharedString>,
    disabled: bool,
) -> Button {
    Button::new(id)
        .ghost()
        .compact()
        .icon(icon.into())
        .tooltip(tip)
        .disabled(disabled)
}

impl SftpDemo {
    /// 页头上的「本地」开关：显示 / 收起本地栏，同时写设置里的「显示本地栏」（新建的视图照此）。
    fn local_toggle(&self, tokens: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let hidden = self.local_hidden;
        let (hover, text) = (tokens.hover, tokens.text);
        div()
            .id("sftp-toggle-local")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_1()
            .rounded_full()
            .cursor_pointer()
            .typo(Role::Caption, tokens)
            .text_color(if hidden {
                tokens.text_muted
            } else {
                tokens.text
            })
            .when(!hidden, |d| d.bg(tokens.subtle))
            .hover(move |style| style.bg(hover).text_color(text))
            .tooltip(move |window, cx| {
                Tooltip::new(if hidden {
                    t(SftpViewMsg::ShowLocalPane)
                } else {
                    t(SftpViewMsg::HideLocalPane)
                })
                .build(window, cx)
            })
            .child(Icon::new(Ico::Monitor).size_3p5())
            .child(t(SftpViewMsg::LocalPaneButton))
            .on_click(move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    let hidden = this.local_hidden;
                    this.toggle_local_pane(!hidden, cx);
                });
            })
    }
}

impl Render for SftpDemo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 没有组件库 `Root` 的窗口自己对齐 rem 基准（界面字号）；`Root` 管的窗口同一个值。
        crate::typography::sync_window_rem(window);
        let tokens = Tokens::current(cx);
        let entity = cx.entity();
        let dock = self.dock;

        // 顶部信息行：主机显示名 · 状态小点 + 状态。不再写"SFTP"：窗口 / 标签本身已经说明这是文件视图，
        // 大号字只会和主窗口的排版对不上（V2-U24）。字号字重一律走 `Role`。
        let header = h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(tokens.border)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .typo(Role::ItemName, &tokens)
                    .child(self.host_label.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .typo(Role::Caption, &tokens)
                    .text_color(tokens.text_faint)
                    .child("·"),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .items_center()
                    .typo(Role::Caption, &tokens)
                    .child(
                        div()
                            .size(px(8.0))
                            .flex_none()
                            .rounded_full()
                            .bg(super::header::phase_color(self.phase, &tokens)),
                    )
                    .child(super::header::phase_label(self.phase)),
            )
            .child(div().flex_1())
            .child(self.local_toggle(&tokens, cx));

        self.sync_left_active(window, cx);
        let show_pane_headers = !self.local_hidden && self.can_switch_left();
        let right_header = show_pane_headers.then(|| self.render_right_pane_header(&tokens));
        let remote_pane = self.render_pane(Side::Remote, right_header, &tokens, cx);
        let left_pane = (!self.local_hidden).then(|| {
            let left_header = self
                .can_switch_left()
                .then(|| self.render_left_pane_header(&tokens, cx));
            if let Some(left_view) = self.left_remote_entity() {
                left_view.update(cx, |child, cx| {
                    child.render_pane(Side::Remote, left_header, &tokens, cx)
                })
            } else {
                self.render_pane(Side::Local, left_header, &tokens, cx)
            }
        });
        // 本地栏和远端栏怎么排：设置选「自动」时按这个视图现在的宽度在左右 / 上下之间切换；
        // 两栏的目录、选区、滚动位置都存在 `Pane` 里，换排法只是换个容器，不会丢。
        let stacked = local_stacked(self.arrange, self.view_width.get(), dock);
        let (gap, pad) = if dock { (6.0, 6.0) } else { (8.0, 8.0) };
        let remote_slot = div().flex().flex_1().min_h_0().min_w_0().child(remote_pane);
        let body = match left_pane {
            None => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .p(px(pad))
                .child(remote_slot),
            Some(local_pane) => {
                let local_slot = div().flex().flex_1().min_h_0().min_w_0().child(local_pane);
                let body = div().flex().flex_1().min_h_0().gap(px(gap)).p(px(pad));
                if stacked {
                    // 上下排：远端在上，本地在下（目录列表是主角，窄的视图里先看到它）。
                    body.flex_col().child(remote_slot).child(local_slot)
                } else {
                    body.child(local_slot).child(remote_slot)
                }
            }
        };
        // 量文件列表区的高度（V2-U53）：它加上队列内容区的高度就是拖动队列时能分的总高度。只有拖过
        // 队列高度之后窗口 / 面板高度变了才需要重画（重新夹取），没拖过的视图量一下就算，不额外重画。
        let body = {
            let list_cell = self.list_height.clone();
            let watch = self.queue_height.is_some();
            let list_id = cx.entity_id();
            body.relative().child(
                canvas(
                    move |bounds, _, cx| {
                        let height = f32::from(bounds.size.height);
                        let before = list_cell.replace(height);
                        if watch && (before - height).abs() >= 1.0 {
                            cx.notify(list_id);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
        };

        // 窗口外壳的确认条：关窗口时还有没完成的传输 / 删除。
        let close_bar = self.close_prompt.then(|| {
            let keep_entity = entity.clone();
            let close_entity = entity.clone();
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(tokens.border)
                .child(div().flex_1().typo(Role::Body, &tokens).child(format!(
                    "{}{}{}",
                    t(SftpViewMsg::CloseBusyPrefix),
                    self.unfinished(),
                    t(SftpViewMsg::CloseBusySuffix)
                )))
                .child(
                    Button::new("sftp-close-keep")
                        .label(t(SftpViewMsg::KeepTransferring))
                        .compact()
                        .on_click(move |_, _, cx| {
                            keep_entity.update(cx, |this, cx| {
                                this.close_prompt = false;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Button::new("sftp-close-now")
                        .label(t(SftpViewMsg::CancelAndClose))
                        .compact()
                        .on_click(move |_, window, cx| {
                            close_entity.update(cx, |this, cx| {
                                this.close_confirmed = true;
                                this.close_with_cx(cx);
                            });
                            window.remove_window();
                        }),
                )
                .into_any_element()
        });

        // 停靠面板里的「跟随终端目录」开关（0.2.14 面板工具条）：终端里 cd 之后远端栏跟着换，
        // 在面板里手动换远端目录会自动关掉。只在连上之后显示。
        let follow_bar = (dock && self.phase == Phase::Ready).then(|| {
            let follow_entity = entity.clone();
            h_flex()
                .px_3()
                .py_2()
                .typo(Role::Body, &tokens)
                .border_b_1()
                .border_color(tokens.border)
                .child(
                    Checkbox::new("sftp-follow-cwd")
                        .checked(self.follow)
                        .label(t(SftpViewMsg::FollowCwd))
                        .tooltip(t(SftpViewMsg::FollowCwdTooltip))
                        .on_click(move |checked, _, cx| {
                            let checked = *checked;
                            follow_entity.update(cx, |this, cx| this.set_follow(checked, cx));
                        }),
                )
                .into_any_element()
        });

        let dual = self.has_left_remote();
        let left_view = self.left_remote_entity();
        let right_host = dual.then(|| self.host_label.clone());
        let left_busy = left_view.as_ref().and_then(|lv| {
            let label = lv.read(cx).host_label.clone();
            lv.update(cx, |child, cx| {
                child.render_busy_bar_for(Some(label.as_str()), "left-", &tokens, cx)
            })
        });
        let left_delete = left_view.as_ref().and_then(|lv| {
            let label = lv.read(cx).host_label.clone();
            lv.update(cx, |child, cx| {
                child.render_delete_bar_for(Some(label.as_str()), "left-", &tokens, cx)
            })
        });
        let left_paste_retry = left_view.as_ref().and_then(|lv| {
            let label = lv.read(cx).host_label.clone();
            lv.update(cx, |child, cx| {
                child.render_paste_retry_bar_for(Some(label.as_str()), "left-", &tokens, cx)
            })
        });
        // 两边同时有同名询问时一个一个问：优先显示右栏的队首，计数算上左栏等待数；右栏答完自动出左栏的。
        let left_conflicts = left_view.as_ref().map_or(0, |lv| {
            let child = lv.read(cx);
            child.conflicts.len() + child.direct_conflict_waiting_count()
        });
        let right_direct_conflicts = self.direct_conflict_waiting_count();
        let conflict_panel = if !self.conflicts.is_empty() {
            self.render_conflict_panel_for(
                left_conflicts + right_direct_conflicts,
                right_host.as_deref(),
                &tokens,
                cx,
            )
        } else if right_direct_conflicts > 0 {
            self.render_direct_conflict_panel_for(
                left_conflicts,
                right_host.as_deref(),
                &tokens,
                cx,
            )
        } else if let Some(lv) = &left_view {
            let label = lv.read(cx).host_label.clone();
            let has_std = !lv.read(cx).conflicts.is_empty();
            if has_std {
                let extra_dir = lv.read(cx).direct_conflict_waiting_count();
                lv.update(cx, |child, cx| {
                    child.render_conflict_panel_for(extra_dir, Some(label.as_str()), &tokens, cx)
                })
            } else {
                lv.update(cx, |child, cx| {
                    child.render_direct_conflict_panel_for(0, Some(label.as_str()), &tokens, cx)
                })
            }
        } else {
            None
        };
        let right_probing = self.render_direct_probing_bar_for("", &tokens, cx);
        let left_probing = left_view.as_ref().and_then(|lv| {
            lv.update(cx, |child, cx| {
                child.render_direct_probing_bar_for("left-", &tokens, cx)
            })
        });

        let overlay = self
            .render_left_picker(&tokens, cx)
            .or_else(|| self.render_dialog(&tokens, window, cx))
            .or_else(|| self.render_left_dialog(&tokens, window, cx));
        let width_cell = self.view_width.clone();
        let entity_id = cx.entity_id();
        v_flex()
            .id("sftp-root")
            .size_full()
            .relative()
            .track_focus(&self.focus)
            // 量整个视图的宽度（「自动」排列据此切换）；只在跨过阈值时才请求重画。
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let width = f32::from(bounds.size.width);
                        let before = width_cell.replace(width);
                        let threshold = super::model::SIDE_BY_SIDE_MIN_WIDTH;
                        if before <= 0.0 || (before < threshold) != (width < threshold) {
                            cx.notify(entity_id);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .bg(tokens.background)
            .typo(Role::Body, &tokens)
            .when(!dock, |root| root.child(header))
            .children(follow_bar)
            .child(body)
            .children(self.render_busy_bar_for(right_host.as_deref(), "", &tokens, cx))
            .children(left_busy)
            .children(right_probing)
            .children(left_probing)
            .children(self.render_delete_bar_for(right_host.as_deref(), "", &tokens, cx))
            .children(left_delete)
            .children(self.render_paste_retry_bar_for(right_host.as_deref(), "", &tokens, cx))
            .children(left_paste_retry)
            .children(self.render_left_switch_bar(&tokens, cx))
            .children(close_bar)
            .children(conflict_panel)
            .child(self.render_queue(&tokens, cx))
            .child(
                h_flex()
                    .h(px(26.0))
                    .px_3()
                    .items_center()
                    .border_t_1()
                    .border_color(tokens.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typo(Role::Caption, &tokens)
                            .text_color(if self.status_is_error {
                                tokens.danger
                            } else {
                                tokens.text_muted
                            })
                            .child(self.status.clone()),
                    ),
            )
            .children(overlay)
            // 拖队列高度时的窗口级鼠标监听（平时不挂，见 `queue_resize`）。
            .child(crate::tab_drag::sensor(
                &entity,
                self.queue_drag.is_some(),
                |this, event, _window, cx| this.queue_drag_move(event, cx),
                |this, _event, _window, cx| this.queue_drag_end(cx),
            ))
    }
}

// ---------------------------------------------------------------------------
// 一栏
// ---------------------------------------------------------------------------

impl SftpDemo {
    pub(super) fn render_pane(
        &mut self,
        side: Side,
        pane_header: Option<AnyElement>,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let dock = self.dock;
        let focused = self.is_active_pane(side);
        let is_remote = side == Side::Remote;
        let has_pane_header = pane_header.is_some();
        let offset = crate::datetime::local_utc_offset();
        let now_year = current_year(offset);

        // 量到的宽度：和上一帧用的差得多就重画一次（面包屑折叠、窄版列精简靠它）。
        let used = {
            let pane = self.pane_mut(side);
            pane.used_width = pane.measured_width.get();
            pane.used_width
        };
        let columns = if dock {
            compact_columns(if used > 0.0 { used } else { 10_000.0 })
        } else {
            adaptive_columns(is_remote, used)
        };

        let pane = self.pane(side);
        let can_back = pane.history.can_back();
        let can_forward = pane.history.can_forward();
        let at_top = if is_remote {
            pane.path.is_empty() || pane.path == "/"
        } else {
            local_at_top(&pane.path)
        };
        let show_hidden = pane.filter.show_hidden;
        let loading = pane.loading;
        let measure = pane.measured_width.clone();
        let entity_id = cx.entity_id();

        let id_suffix = if self.is_left_child {
            "left-remote"
        } else if is_remote {
            "remote"
        } else {
            "local"
        };
        let plan = toolbar_plan(
            dock,
            is_remote,
            used,
            pane.filter_open || !pane.filter.text.is_empty(),
        );
        let open_term_disabled = if is_remote {
            self.toolbar_open_in_terminal_disabled_reason()
        } else {
            None
        };
        let toolbar = {
            let (e_back, e_fwd, e_up, e_open_term, e_refresh, e_hidden, e_close) = (
                entity.clone(),
                entity.clone(),
                entity.clone(),
                entity.clone(),
                entity.clone(),
                entity.clone(),
                entity.clone(),
            );
            h_flex()
                .h(px(36.0))
                .flex_none()
                .px_2()
                .gap_1()
                .items_center()
                .border_b_1()
                .border_color(tokens.border)
                .child(
                    tool_button(
                        SharedString::from(format!("sftp-back-{id_suffix}")),
                        IconName::ArrowLeft,
                        t(SftpViewMsg::Back),
                        !can_back,
                    )
                    .on_click(move |_, _, cx| {
                        e_back.update(cx, |this, cx| this.step_history(side, -1, cx));
                    }),
                )
                // 窄栏里不放「前进」（Alt+→ 照样能用），把地方让给路径栏。
                .when(plan.forward, |bar| {
                    bar.child(
                        tool_button(
                            SharedString::from(format!("sftp-forward-{id_suffix}")),
                            IconName::ArrowRight,
                            t(SftpViewMsg::Forward),
                            !can_forward,
                        )
                        .on_click(move |_, _, cx| {
                            e_fwd.update(cx, |this, cx| this.step_history(side, 1, cx));
                        }),
                    )
                })
                .child(
                    tool_button(
                        SharedString::from(format!("sftp-up-{id_suffix}")),
                        IconName::ArrowUp,
                        t(SftpViewMsg::Up),
                        at_top,
                    )
                    .on_click(move |_, _, cx| {
                        e_up.update(cx, |this, cx| this.go_parent(side, cx));
                    }),
                )
                .child(self.render_path_bar(side, tokens, plan.crumbs, cx))
                .when(is_remote, |bar| {
                    let tip: SharedString = match &open_term_disabled {
                        Some(reason) => SharedString::from(format!(
                            "{}{}",
                            t(SftpViewMsg::OpenInTerminalHere),
                            crate::i18n::parens(reason)
                        )),
                        None => SharedString::from(t(SftpViewMsg::OpenInTerminalHere)),
                    };
                    bar.child(
                        tool_button(
                            SharedString::from(format!("sftp-open-in-terminal-{id_suffix}")),
                            Ico::Terminal,
                            tip,
                            open_term_disabled.is_some(),
                        )
                        .on_click(move |_, _, cx| {
                            e_open_term.update(cx, |this, cx| {
                                let path = this.remote.path.clone();
                                this.request_open_in_terminal(path, cx);
                            });
                        }),
                    )
                })
                .child(
                    tool_button(
                        SharedString::from(format!("sftp-refresh-{id_suffix}")),
                        IconName::RefreshCw,
                        t(SftpViewMsg::Refresh),
                        false,
                    )
                    .loading(loading)
                    .on_click(move |_, _, cx| {
                        e_refresh.update(cx, |this, cx| this.refresh(side, cx));
                    }),
                )
                .child(
                    tool_button(
                        SharedString::from(format!("sftp-hidden-{id_suffix}")),
                        if show_hidden {
                            IconName::Eye
                        } else {
                            IconName::EyeOff
                        },
                        if show_hidden {
                            t(SftpViewMsg::HideHidden)
                        } else {
                            t(SftpViewMsg::ShowHidden)
                        },
                        false,
                    )
                    .on_click(move |_, _, cx| {
                        e_hidden.update(cx, |this, cx| this.toggle_hidden(side, cx));
                    }),
                )
                .map(|bar| {
                    if plan.filter_collapsed {
                        let e_filter = entity.clone();
                        let input = pane.filter_input.clone();
                        bar.child(
                            tool_button(
                                SharedString::from(format!("sftp-filter-open-{id_suffix}")),
                                IconName::Search,
                                t(SftpViewMsg::Filter),
                                false,
                            )
                            .on_click(move |_, window, cx| {
                                e_filter.update(cx, |this, cx| {
                                    this.pane_mut(side).filter_open = true;
                                    cx.notify();
                                });
                                let focus = input.read(cx).focus_handle(cx);
                                window.focus(&focus, cx);
                            }),
                        )
                    } else {
                        bar.child(
                            div().w(px(plan.filter_width)).flex_none().child(
                                Input::new(&pane.filter_input).prefix(
                                    Icon::new(IconName::Search)
                                        .size_3()
                                        .text_color(tokens.text_muted),
                                ),
                            ),
                        )
                    }
                })
                .when(!is_remote && !has_pane_header, |bar| {
                    bar.child(
                        tool_button(
                            "sftp-close-local-pane",
                            IconName::Close,
                            t(SftpViewMsg::CloseLocalPane),
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            e_close.update(cx, |this, cx| this.toggle_local_pane(true, cx));
                        }),
                    )
                })
        };

        // 列头：和数据行共用同一份列宽。
        let header = {
            let order = pane.order;
            h_flex()
                .h(px(32.0))
                .flex_none()
                .px_2()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(tokens.border)
                .typo(Role::FieldLabel, tokens)
                .text_color(tokens.text_muted)
                .child(div().w(px(16.0)).flex_none())
                .children(columns.iter().copied().map(|column| {
                    let head_entity = entity.clone();
                    let sortable = column.sort_key();
                    let active = sortable.is_some_and(|key| order.key == key);
                    let arrow = active.then_some(if order.descending {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    });
                    let cell = h_flex()
                        .id(SharedString::from(format!(
                            "sftp-col-{id_suffix}-{}",
                            column.stable_id()
                        )))
                        .gap_0p5()
                        .items_center()
                        .rounded_full()
                        .when(column.right_aligned(), |d| d.justify_end())
                        .when(active, |d| d.text_color(tokens.text))
                        .child(div().truncate().child(column.label()))
                        .children(arrow.map(|icon| Icon::new(icon).size_3()));
                    let cell = match column.width() {
                        Some(width) => cell.w(px(width)).flex_none(),
                        None => cell.flex_1().min_w_0(),
                    };
                    match sortable {
                        Some(key) => {
                            let hover = tokens.hover;
                            cell.cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(move |_, _, cx| {
                                    head_entity
                                        .update(cx, |this, cx| this.toggle_sort(side, key, cx));
                                })
                                .into_any_element()
                        }
                        None => cell.into_any_element(),
                    }
                }))
        };

        // 列表（虚拟滚动）：20000 个条目也只画可见的那一段。
        let count = pane.rows.len();
        // 目录里只有被隐藏的文件：写「空目录（N 个隐藏文件）」并给一个「显示隐藏文件」的链接，别让人以为真空。
        let mut hidden_in_empty = 0;
        let empty_text = pane.rows.is_empty().then(|| {
            if pane.loading && pane.raw.is_empty() {
                t(SftpViewMsg::ReadingDir).to_owned()
            } else if !pane.filter.text.trim().is_empty() {
                t(SftpViewMsg::NoMatches).to_owned()
            } else if is_remote && self.phase != Phase::Ready && self.phase != Phase::Disconnected {
                t(SftpViewMsg::NotConnected).to_owned()
            } else {
                hidden_in_empty = hidden_count(&pane.raw, &pane.filter);
                if hidden_in_empty > 0 {
                    format!(
                        "{}{hidden_in_empty}{}",
                        t(SftpViewMsg::EmptyHiddenPrefix),
                        t(SftpViewMsg::EmptyHiddenSuffix)
                    )
                } else {
                    t(SftpViewMsg::EmptyDir).to_owned()
                }
            }
        });
        let show_hidden_link = (hidden_in_empty > 0).then(|| {
            let link_entity = entity.clone();
            let accent = tokens.accent;
            div()
                .id(SharedString::from(format!(
                    "sftp-show-hidden-link-{id_suffix}"
                )))
                .cursor_pointer()
                .text_color(accent)
                .hover(|style| style.underline())
                .child(t(SftpViewMsg::ShowHidden))
                .on_click(move |_, _, cx| {
                    link_entity.update(cx, |this, cx| this.toggle_hidden(side, cx));
                })
        });
        let list_columns = columns.clone();
        let row_tokens = *tokens;
        let rows_el = uniform_list(
            SharedString::from(format!("sftp-rows-{id_suffix}")),
            count,
            cx.processor(move |this, range: Range<usize>, window, cx| {
                this.render_rows(
                    side,
                    range,
                    &list_columns,
                    &row_tokens,
                    now_year,
                    offset,
                    window.scale_factor(),
                    cx,
                )
            }),
        )
        .track_scroll(&self.pane(side).scroll)
        .size_full();

        let key_entity = entity.clone();
        let menu_entity = entity.clone();
        let blank_entity = entity.clone();
        let focus_entity = entity.clone();
        let list = div()
            .id(SharedString::from(format!("sftp-list-{id_suffix}")))
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&self.pane(side).focus)
            .on_key_down(move |event, window, cx| {
                let handled =
                    key_entity.update(cx, |this, cx| this.key_down(side, event, window, cx));
                if handled {
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                focus_entity.update(cx, |this, cx| this.focus_pane(side, window, cx));
            })
            .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                blank_entity.update(cx, |this, cx| this.blank_right_down(side, window, cx));
            })
            .child(match empty_text {
                Some(text) => v_flex()
                    .p_4()
                    .gap_1p5()
                    .items_start()
                    .typo(Role::Body, tokens)
                    .text_color(tokens.text_muted)
                    .child(text)
                    .children(show_hidden_link)
                    .into_any_element(),
                None => rows_el.into_any_element(),
            })
            .context_menu(move |menu, window, cx| {
                super::view_dialogs::file_menu(menu, side, &menu_entity, window, cx)
            });

        let selected_count = pane.selection.paths.len();
        let footer = h_flex()
            .h(px(24.0))
            .flex_none()
            .px_2()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(tokens.border)
            .typo(Role::Caption, tokens)
            .child(super::nav::items_text(count, pane.raw.len()))
            .when(selected_count > 0, |bar| {
                bar.child(format!(
                    "{}{}",
                    t(SftpViewMsg::SelectedPrefix),
                    crate::i18n::count(
                        selected_count as u64,
                        t(SftpMsg::ItemCountSuffix),
                        "item",
                        "items"
                    )
                ))
            });

        let drop_entity = entity.clone();
        v_flex()
            .id(SharedString::from(format!("sftp-pane-{id_suffix}")))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .rounded(::gpui::px(crate::app_theme::CARD_RADIUS))
            .border_1()
            .border_color(if focused {
                tokens.accent
            } else {
                tokens.border
            })
            // 量这一栏的宽度。
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let width = f32::from(bounds.size.width);
                        let before = measure.get();
                        measure.set(width);
                        if (before - width).abs() > 1.0 {
                            cx.notify(entity_id);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(pane_header)
            .child(toolbar)
            .child(header)
            .child(list)
            .child(footer)
            // 另一栏拖来的条目：传到这一栏的当前目录（落在目录行上的由行自己接）。
            .drag_over::<SftpDrag>({
                let accent = tokens.accent;
                let view_id = self.view_id;
                move |style, drag, _, _| {
                    if super::drag::accepts_drag(drag.view_id, drag.side, view_id, side) {
                        style.border_color(accent)
                    } else {
                        style
                    }
                }
            })
            .on_drop::<SftpDrag>(cx.listener(move |this, drag: &SftpDrag, _window, cx| {
                this.drop_pane_drag(side, None, drag, cx);
            }))
            // 从资源管理器把文件 / 目录拖进来就上传到右边当前目录；拖到本地栏什么也不做。
            .when(is_remote, |pane| {
                let accent = tokens.accent;
                pane.drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent))
                    .on_drop(move |paths: &ExternalPaths, _window, cx| {
                        drop_entity.update(cx, |this, cx| this.handle_drop(paths, None, cx));
                    })
            })
            .into_any_element()
    }

    /// 路径栏：面包屑，点空白处（或 Ctrl+L）变成输入框。
    fn render_path_bar(
        &self,
        side: Side,
        tokens: &Tokens,
        crumbs_width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let pane = self.pane(side);
        let is_remote = side == Side::Remote;
        let id_suffix = if self.is_left_child {
            "left-remote"
        } else if is_remote {
            "remote"
        } else {
            "local"
        };

        if let Some(edit) = &pane.path_edit {
            let esc_entity = entity.clone();
            return div()
                .flex_1()
                .min_w_0()
                .on_key_down(move |event, window, cx| {
                    if event.keystroke.key == "escape" {
                        esc_entity
                            .update(cx, |this, cx| this.finish_path_edit(side, None, window, cx));
                        cx.stop_propagation();
                    }
                })
                .child(Input::new(&edit.input))
                .into_any_element();
        }

        let crumbs = if is_remote {
            remote_crumbs(&pane.path)
        } else {
            local_crumbs(&pane.path)
        };
        // 面包屑能用的宽度由工具栏的排法定（`toolbar_plan`：栏宽减去按钮、过滤那一格和间距，不够时先收别的）。
        // 量到了栏宽但剩得很少（窄栏）也要折叠成「… › 最后一级」，不能当成"还没量到"整串显示：
        // 那样溢出部分被裁掉，只剩第一级（C:、srv），反而是最没用的那段。
        let (hidden, shown) = collapse_crumbs(&crumbs, crumbs_width);
        let start_entity = entity.clone();
        let hover = tokens.hover;
        let mut bar = h_flex()
            .id(SharedString::from(format!("sftp-crumbs-{id_suffix}")))
            .flex_1()
            .min_w_0()
            // 极窄时别的按钮宁可被裁掉，面包屑至少留几个字的位置（量到宽度之后才保底）。
            .when(crumbs_width > 0.0, |bar| bar.min_w(px(CRUMBS_FLOOR)))
            .h(px(30.0))
            .px_0p5()
            .gap_0p5()
            .items_center()
            .overflow_hidden()
            .rounded(::gpui::px(crate::app_theme::CONTROL_RADIUS))
            .border_1()
            .border_color(tokens.background)
            .hover(move |style| style.border_color(hover))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                start_entity.update(cx, |this, cx| this.begin_path_edit(side, window, cx));
            });
        let crumb_tokens = *tokens;
        let crumb_button =
            |id: SharedString, label: String, target: String, entity: Entity<SftpDemo>| {
                div()
                    .id(id)
                    .px_1p5()
                    .py_0p5()
                    .rounded_full()
                    .truncate()
                    .typo(Role::Body, &crumb_tokens)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(label)
                    // 点某一级目录：去那里，不进入路径输入。
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.browse(side, &target, cx));
                    })
            };
        if crumbs.is_empty() {
            // 路径还没读出来：Windows 本地是“此电脑”，Linux 本地和远端一样是 `/`。
            let slash_root = is_remote || !cfg!(windows);
            let root = if slash_root {
                "/"
            } else {
                t(SftpViewMsg::ThisComputer)
            };
            let target = if slash_root { "/" } else { "" };
            bar = bar.child(crumb_button(
                SharedString::from(format!("crumb-root-{id_suffix}")),
                root.to_owned(),
                target.to_owned(),
                entity.clone(),
            ));
        }
        if !hidden.is_empty() {
            let ellipsis_entity = entity.clone();
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("crumb-ellipsis-{id_suffix}")))
                    .px_1p5()
                    .text_color(tokens.text_muted)
                    .child("…")
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        ellipsis_entity
                            .update(cx, |this, cx| this.begin_path_edit(side, window, cx));
                    }),
            );
        }
        for (index, crumb) in shown.iter().enumerate() {
            if index > 0 || !hidden.is_empty() {
                bar = bar.child(
                    Icon::new(IconName::ChevronRight)
                        .size_2p5()
                        .text_color(tokens.text_muted),
                );
            }
            let button = crumb_button(
                SharedString::from(format!("crumb-{id_suffix}-{}", crumb.path)),
                crumb.name.clone(),
                crumb.path.clone(),
                entity.clone(),
            );
            // 前面几级不压缩，放不下的由前面的折叠成“…”；最后一级（当前目录）名字太长时自己截断。
            bar = if index + 1 == shown.len() {
                bar.child(button.min_w_0().flex_shrink_1())
            } else {
                bar.child(button.flex_none())
            };
        }
        bar.into_any_element()
    }

    /// 列表里可见的那一段行。
    #[allow(clippy::too_many_arguments)]
    fn render_rows(
        &mut self,
        side: Side,
        range: Range<usize>,
        columns: &[Column],
        tokens: &Tokens,
        now_year: i64,
        offset: i64,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let pane = self.pane(side);
        let focused_pane = self.is_active_pane(side);
        let id_name = if self.is_left_child {
            "sftp-row-left-remote"
        } else {
            match side {
                Side::Remote => "sftp-row-remote",
                Side::Local => "sftp-row-local",
            }
        };
        let id_name_cell = if self.is_left_child {
            "sftp-name-left-remote"
        } else {
            match side {
                Side::Remote => "sftp-name-remote",
                Side::Local => "sftp-name-local",
            }
        };
        let hover = tokens.hover;
        let rows: Vec<(usize, Entry, bool, bool)> = range
            .filter_map(|index| {
                let entry = pane.rows.get(index)?.clone();
                let selected = pane.selection.contains(&entry);
                let focused =
                    focused_pane && pane.selection.focused.as_deref() == Some(&entry.path);
                Some((index, entry, selected, focused))
            })
            .collect();
        rows.into_iter()
            .map(|(index, entry, selected, focused)| {
                let operable = entry.name_is_utf8;
                // 链接（V2-U1 第 9 条）：图标按目标类型画，左下角叠快捷方式箭头；目标路径只放进悬停提示。
                let link = entry.link_info();
                let icon = match (&link, entry.kind) {
                    (Some(info), _) => {
                        link_icon(info, &entry.name, scale, tokens).into_any_element()
                    }
                    (None, EntryKind::Dir) => {
                        crate::icons::folder_icon(false, 16.0).into_any_element()
                    }
                    (None, EntryKind::Drive) => Icon::new(IconName::HardDrive)
                        .size_4()
                        .text_color(rgb(FOLDER_COLOR))
                        .into_any_element(),
                    // 其余文件按类型画：Windows 上系统图标优先，取不到用内置分类图标（V2-U52）。
                    _ => crate::file_icons::file_icon(&entry.name, scale, tokens),
                };
                let link_tip: Option<SharedString> =
                    link.as_ref().map(|info| info.tooltip().into());
                let name_cell = h_flex()
                    .id((id_name_cell, index))
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_hidden()
                    .child(div().truncate().child(entry.name.clone()))
                    .when_some(link_tip, |cell, tip| {
                        cell.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    .children((!operable).then(|| {
                        div()
                            .flex_none()
                            .typo(Role::Caption, tokens)
                            .child(t(SftpViewMsg::NotUtf8Badge))
                    }));
                let cells = columns
                    .iter()
                    .copied()
                    .filter(|c| *c != Column::Name)
                    .map(|column| {
                        div()
                            .w(px(column.width().unwrap_or(64.0)))
                            .flex_none()
                            .truncate()
                            .typo(Role::Caption, tokens)
                            .when(column.right_aligned(), |d| d.text_right())
                            .child(cell_text(column, &entry, now_year, offset))
                            .into_any_element()
                    });
                let down_entity = cx.entity();
                let right_entity = cx.entity();
                let up_entity = cx.entity();
                // 拖动：条目取松手时的选择（按下时没选中的会先被换成它）；落在目录行上就传进那个目录。
                let drag_payload = self.drag_payload(cx, side, &entry.path);
                let view_id = self.view_id;
                let drop_dir =
                    pane_row_accepts_internal_drop(operable, &entry).then(|| entry.path.clone());
                let drop_external_dir = remote_row_accepts_external_drop(operable, side, &entry)
                    .then(|| entry.path.clone());
                let drag_over_bg = tokens.accent_soft;
                h_flex()
                    .id((id_name, index))
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .items_center()
                    .typo(Role::Body, tokens)
                    .cursor_default()
                    .when(selected, |d| d.bg(tokens.accent_soft))
                    .when(!selected, |d| d.hover(move |style| style.bg(hover)))
                    .when(focused, |d| d.border_1().border_color(tokens.accent))
                    .when(!operable, |d| d.text_color(tokens.text_muted))
                    .child(div().w(px(16.0)).flex_none().child(icon))
                    .child(name_cell)
                    .children(cells)
                    .on_mouse_down(
                        MouseButton::Left,
                        move |event: &MouseDownEvent, window, cx| {
                            down_entity.update(cx, |this, cx| {
                                this.row_mouse_down(
                                    side,
                                    index,
                                    event.modifiers,
                                    event.click_count,
                                    window,
                                    cx,
                                )
                            });
                        },
                    )
                    .on_mouse_down(MouseButton::Right, move |_: &MouseDownEvent, window, cx| {
                        right_entity
                            .update(cx, |this, cx| this.row_right_down(side, index, window, cx));
                    })
                    .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                        // 拖动结束的那次松手不是点击。
                        if !cx.has_active_drag() {
                            up_entity.update(cx, |this, cx| this.row_mouse_up(side, index, cx));
                        }
                    })
                    .when(operable, |row| {
                        row.on_drag(drag_payload, move |drag, _offset, _window, cx| {
                            let label = drag
                                .view
                                .upgrade()
                                .map(|view| {
                                    view.update(cx, |this, _| {
                                        this.pane_mut(drag.side).pending_collapse = None;
                                        this.drag_label(drag.side, &drag.anchor)
                                    })
                                })
                                .unwrap_or_default();
                            cx.new(|_| SftpDragChip::new(label))
                        })
                    })
                    .when_some(drop_dir, |row, path| {
                        row.drag_over::<SftpDrag>(move |style, drag, _, _| {
                            if super::drag::accepts_drag(drag.view_id, drag.side, view_id, side) {
                                style.bg(drag_over_bg)
                            } else {
                                style
                            }
                        })
                        .on_drop::<SftpDrag>(cx.listener(
                            move |this, drag: &SftpDrag, _window, cx| {
                                if super::drag::accepts_drag(
                                    drag.view_id,
                                    drag.side,
                                    this.view_id,
                                    side,
                                ) {
                                    cx.stop_propagation();
                                    this.drop_pane_drag(side, Some(path.clone()), drag, cx);
                                }
                            },
                        ))
                    })
                    .when_some(drop_external_dir, |row, path| {
                        row.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drag_over_bg))
                            .on_drop::<ExternalPaths>(cx.listener(
                                move |this, paths: &ExternalPaths, _window, cx| {
                                    cx.stop_propagation();
                                    this.drop_external(paths, Some(path.clone()), cx);
                                },
                            ))
                    })
                    .into_any_element()
            })
            .collect()
    }

    // ---- 条上的提示 ----

    /// 服务器上正在压缩 / 检查 / 解压：一条带取消的提示。双服务器模式下前缀标明主机名。
    pub(super) fn render_busy_bar_for(
        &self,
        host_prefix: Option<&str>,
        id_prefix: &'static str,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let busy = self.busy.as_ref()?;
        let entity = cx.entity();
        let elapsed = busy.started.elapsed().as_secs();
        let body = match busy.kind {
            super::archive_ui::BusyKind::Paste => {
                super::clip::copying_text(busy.local, elapsed, busy.files)
            }
            kind => super::archive_ui::busy_text(kind, elapsed, busy.bytes),
        };
        let text = match host_prefix {
            Some(host) => format!("{host} · {body}"),
            None => body,
        };
        // 本地复制只是把任务排进队列，没有"服务器上"的东西可取消（要停就在队列里取消）。
        let cancellable = !busy.local;
        Some(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(tokens.border)
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .typo(Role::Body, tokens)
                        .child(text),
                )
                .when(cancellable, |bar| {
                    bar.child(
                        Button::new(SharedString::from(format!("{id_prefix}sftp-busy-cancel")))
                            .label(if busy.cancelling {
                                t(SftpViewMsg::Cancelling)
                            } else {
                                t(SftpViewMsg::Cancel)
                            })
                            .compact()
                            .disabled(busy.cancelling)
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |this, cx| this.cancel_busy(cx));
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    /// `cp` 跑了但失败：显示原因，点按钮才改经本机中转（不自动换办法）。双服务器模式下前缀标明主机名。
    pub(super) fn render_paste_retry_bar_for(
        &self,
        host_prefix: Option<&str>,
        id_prefix: &'static str,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let retry = self.paste_retry.as_ref()?;
        let relay_entity = cx.entity();
        let close_entity = cx.entity();
        let text = match host_prefix {
            Some(host) => format!("{host} · {}", retry.text),
            None => retry.text.clone(),
        };
        Some(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(tokens.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typo(Role::Body, tokens)
                        .text_color(tokens.danger)
                        .child(text),
                )
                .child(
                    Button::new(SharedString::from(format!("{id_prefix}sftp-paste-relay")))
                        .label(t(SftpViewMsg::RelayRetry))
                        .compact()
                        .on_click(move |_, _, cx| {
                            relay_entity.update(cx, |this, cx| this.retry_paste_via_relay(cx));
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "{id_prefix}sftp-paste-retry-close"
                    )))
                    .label(t(SftpViewMsg::Close))
                    .compact()
                    .on_click(move |_, _, cx| {
                        close_entity.update(cx, |this, cx| this.dismiss_paste_retry(cx));
                    }),
                )
                .into_any_element(),
        )
    }

    /// 递归删除进行中：进度和“取消删除”。双服务器模式下前缀标明主机名。
    pub(super) fn render_delete_bar_for(
        &self,
        host_prefix: Option<&str>,
        id_prefix: &'static str,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let job = self.deleting.as_ref()?;
        let entity = cx.entity();
        let body = format!(
            "{}{} {}{}{}{}",
            if job.cancelling {
                t(SftpMsg::CancelDeleting)
            } else {
                t(SftpMsg::Deleting)
            },
            job.name,
            t(SftpMsg::DeleteProgressMiddle),
            job.deleted,
            t(SftpMsg::DeleteProgressSuffix),
            if job.current.is_empty() {
                String::new()
            } else {
                format!(
                    "{}{}{}",
                    t(SftpMsg::ParenOpen),
                    file_name(&job.current),
                    t(SftpMsg::ParenClose)
                )
            }
        );
        let text = match host_prefix {
            Some(host) => format!("{host} · {body}"),
            None => body,
        };
        Some(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(tokens.border)
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .typo(Role::Body, tokens)
                        .child(text),
                )
                .child(
                    Button::new(SharedString::from(format!("{id_prefix}sftp-delete-cancel")))
                        .label(t(SftpViewMsg::CancelDelete))
                        .compact()
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| this.cancel_delete(cx));
                        }),
                )
                .into_any_element(),
        )
    }

    // ---- 同名文件面板 ----

    /// 引擎在等回答：放在传输队列上面，不挡文件列表。双服务器模式下标明主机名并合并另一侧的等待数。
    pub(super) fn render_conflict_panel_for(
        &self,
        extra_waiting: usize,
        host_prefix: Option<&str>,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.conflicts.front()?;
        let entity = cx.entity();
        let target_name = file_name(&prompt.info.target);
        let source = prompt.info.source.clone();
        let target = prompt.info.target.clone();
        let waiting = self.conflicts.len().saturating_sub(1) + extra_waiting;
        let can_resume_here = prompt.info.can_resume;
        let (source_line, target_line, hint_line) = conflict_compare(&prompt.info);
        let title = match host_prefix {
            Some(host) => format!(
                "[{host}] {}{target_name}",
                t(SftpViewMsg::ConflictTitlePrefix)
            ),
            None => format!("{}{target_name}", t(SftpViewMsg::ConflictTitlePrefix)),
        };
        let action = |id: &'static str, label: &'static str, action: ConflictAction, all: bool| {
            let entity = entity.clone();
            Button::new(id)
                .label(label)
                .compact()
                .on_click(move |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if all {
                            this.answer_all_conflicts(action, window, cx);
                        } else {
                            this.answer_conflict(action, window, cx);
                        }
                    });
                })
        };
        Some(
            v_flex()
                .mx_2()
                .mb_2()
                .rounded(::gpui::px(crate::app_theme::CARD_RADIUS))
                .border_1()
                .border_color(tokens.border)
                .child(
                    h_flex()
                        .h(px(28.0))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .child(div().typo(Role::ItemName, tokens).child(title))
                        .when(waiting > 0, |line| {
                            line.child(div().typo(Role::Caption, tokens).child(format!(
                                "{}{waiting}{}",
                                t(SftpViewMsg::ConflictWaitingPrefix),
                                t(SftpViewMsg::ConflictWaitingSuffix)
                            )))
                        })
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .typo(Role::Caption, tokens)
                                .child(format!("{}{source}", t(SftpViewMsg::SourcePrefix))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .typo(Role::Caption, tokens)
                                .child(format!("{}{target}", t(SftpViewMsg::TargetPrefix))),
                        ),
                )
                .child(
                    h_flex()
                        .px_2()
                        .pb_1()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text)
                                .child(source_line),
                        )
                        .child(
                            div()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text)
                                .child(target_line),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .typo(Role::Caption, tokens)
                                .child(hint_line),
                        ),
                )
                .child(
                    h_flex()
                        .px_2()
                        .pb_2()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            div()
                                .w(px(180.0))
                                .child(Input::new(&self.conflict_name_input)),
                        )
                        .child(action(
                            "sftp-conflict-overwrite",
                            t(SftpViewMsg::Overwrite),
                            ConflictAction::Overwrite,
                            false,
                        ))
                        .child(action(
                            "sftp-conflict-skip",
                            t(SftpViewMsg::Skip),
                            ConflictAction::Skip,
                            false,
                        ))
                        .when(can_resume_here, |row| {
                            row.child(action(
                                "sftp-conflict-resume",
                                t(SftpViewMsg::Resume),
                                ConflictAction::Resume,
                                false,
                            ))
                        })
                        .child(action(
                            "sftp-conflict-rename",
                            t(SftpViewMsg::Rename),
                            ConflictAction::Rename,
                            false,
                        ))
                        .child(action(
                            "sftp-conflict-overwrite-all",
                            t(SftpViewMsg::OverwriteAll),
                            ConflictAction::Overwrite,
                            true,
                        ))
                        .child(action(
                            "sftp-conflict-skip-all",
                            t(SftpViewMsg::SkipAll),
                            ConflictAction::Skip,
                            true,
                        )),
                )
                .into_any_element(),
        )
    }

    /// U80：正在检测能否直传提示条（随时可取消）。
    pub(super) fn render_direct_probing_bar_for(
        &self,
        id_prefix: &'static str,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use super::direct_ui::DirectUiMsg;
        let (job_id, src_host, dst_host) = self.active_probing_direct_row()?;
        let entity = cx.entity();
        let text = format!(
            "{}{src_host}{}{dst_host}{}",
            t(DirectUiMsg::ProbingBarPrefix),
            t(DirectUiMsg::ProbingBarArrow),
            t(DirectUiMsg::ProbingBarSuffix)
        );
        Some(
            h_flex()
                .id(SharedString::from(format!(
                    "{id_prefix}sftp-direct-probing-bar"
                )))
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(tokens.border)
                .bg(tokens.subtle)
                .child(
                    Icon::new(Ico::Zap)
                        .size_3p5()
                        .flex_none()
                        .text_color(tokens.accent),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typo(Role::Body, tokens)
                        .child(text),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "{id_prefix}sftp-direct-probing-cancel"
                    )))
                    .label(t(SftpViewMsg::Cancel))
                    .compact()
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.cancel_direct_transfer(job_id, cx));
                    }),
                )
                .into_any_element(),
        )
    }

    /// U80：直传开始前的顶层同名确认面板（文件给 3 个选项：覆盖 / 跳过 / 改名；目录给 4 个选项：
    /// 跳过整个目录 / 合并，同名文件跳过 / 合并，同名文件覆盖 / 改名）。
    pub(super) fn render_direct_conflict_panel_for(
        &self,
        extra_waiting: usize,
        host_prefix: Option<&str>,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use super::direct_ui::{DirectUiConflictAction, DirectUiMsg};
        let (job_id, conflict, own_more) = self.front_direct_conflict()?;
        let entity = cx.entity();
        let waiting = own_more + extra_waiting;
        let head_prefix = if conflict.is_dir {
            t(DirectUiMsg::ConflictDirTitlePrefix)
        } else {
            t(DirectUiMsg::ConflictFileTitlePrefix)
        };
        let title = match host_prefix {
            Some(host) => format!("[{host}] {head_prefix}{}", conflict.top_name),
            None => format!("{head_prefix}{}", conflict.top_name),
        };
        let action_btn = |id: &'static str, label: &'static str, act: DirectUiConflictAction| {
            let e = entity.clone();
            Button::new(id)
                .label(label)
                .compact()
                .on_click(move |_, window, cx| {
                    e.update(cx, |this, cx| this.answer_direct_conflict(act, window, cx));
                })
        };
        let cancel_entity = entity.clone();

        let mut choice_row = h_flex()
            .px_2()
            .pb_2()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                div()
                    .w(px(180.0))
                    .child(Input::new(&self.direct_conflict_name_input)),
            );
        if conflict.is_dir {
            choice_row = choice_row
                .child(action_btn(
                    "sftp-direct-conflict-skip-dir",
                    t(DirectUiMsg::ChoiceSkipWholeDir),
                    DirectUiConflictAction::DirSkipWhole,
                ))
                .child(action_btn(
                    "sftp-direct-conflict-merge-skip",
                    t(DirectUiMsg::ChoiceMergeSkipExisting),
                    DirectUiConflictAction::DirMergeSkipExisting,
                ))
                .child(action_btn(
                    "sftp-direct-conflict-merge-overwrite",
                    t(DirectUiMsg::ChoiceMergeOverwrite),
                    DirectUiConflictAction::DirMergeOverwrite,
                ))
                .child(action_btn(
                    "sftp-direct-conflict-rename",
                    t(DirectUiMsg::ChoiceRename),
                    DirectUiConflictAction::Rename,
                ));
        } else {
            choice_row = choice_row
                .child(action_btn(
                    "sftp-direct-conflict-overwrite",
                    t(DirectUiMsg::ChoiceOverwriteFile),
                    DirectUiConflictAction::FileOverwrite,
                ))
                .child(action_btn(
                    "sftp-direct-conflict-skip",
                    t(DirectUiMsg::ChoiceSkipFile),
                    DirectUiConflictAction::FileSkip,
                ))
                .child(action_btn(
                    "sftp-direct-conflict-rename",
                    t(DirectUiMsg::ChoiceRename),
                    DirectUiConflictAction::Rename,
                ));
        }
        choice_row = choice_row.child(
            Button::new("sftp-direct-conflict-cancel")
                .label(t(SftpViewMsg::Cancel))
                .compact()
                .on_click(move |_, _, cx| {
                    cancel_entity.update(cx, |this, cx| this.cancel_direct_transfer(job_id, cx));
                }),
        );

        let changed_files_line = (!conflict.changed_files.is_empty()).then(|| {
            let joined = conflict.changed_files.join(", ");
            let more = if conflict.changed_total > conflict.changed_files.len() {
                "…"
            } else {
                ""
            };
            format!(
                "{}{joined}{more}{}{}{}",
                t(DirectUiMsg::ConflictChangedFilesPrefix),
                t(DirectUiMsg::ConflictChangedFilesTotalPrefix),
                conflict.changed_total,
                t(DirectUiMsg::ConflictChangedFilesTotalSuffix),
            )
        });

        Some(
            v_flex()
                .mx_2()
                .mb_2()
                .rounded(::gpui::px(crate::app_theme::CARD_RADIUS))
                .border_1()
                .border_color(tokens.border)
                .child(
                    h_flex()
                        .h(px(28.0))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .child(div().typo(Role::ItemName, tokens).child(title))
                        .when(waiting > 0, |line| {
                            line.child(div().typo(Role::Caption, tokens).child(format!(
                                "{}{waiting}{}",
                                t(SftpViewMsg::ConflictWaitingPrefix),
                                t(SftpViewMsg::ConflictWaitingSuffix)
                            )))
                        })
                        .child(div().flex_1().truncate().typo(Role::Caption, tokens).child(
                            format!("{}{}", t(SftpViewMsg::SourcePrefix), conflict.source_path),
                        ))
                        .child(div().flex_1().truncate().typo(Role::Caption, tokens).child(
                            format!("{}{}", t(SftpViewMsg::TargetPrefix), conflict.target_path),
                        )),
                )
                .when_some(changed_files_line, |card, detail| {
                    card.child(
                        div()
                            .px_2()
                            .pb_1()
                            .typo(Role::Caption, tokens)
                            .text_color(tokens.caution)
                            .truncate()
                            .child(detail),
                    )
                })
                .child(choice_row)
                .into_any_element(),
        )
    }

    // ---- 传输队列 ----

    fn render_queue(&self, tokens: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let dock = self.dock;
        // 左侧边栏那种窄栏里只留核心计数和紧凑行，免得把文件名和状态挤没。
        let narrow = queue_narrow(dock, self.view_width.get());
        // 底部统一队列：右视图引擎的任务 + 左栏服务器子视图引擎的任务合在一起按 U78 规则归组与计数。
        let left_entity = self.left_remote_entity();
        let left_guard = left_entity.as_ref().map(|v| v.read(cx));
        let mut all_rows: Vec<&super::TransferRow> = self.transfers.iter().collect();
        if let Some(left) = &left_guard {
            all_rows.extend(left.transfers.iter());
        }
        let facts: Vec<queue::RowFacts<'_>> = all_rows.iter().map(|r| r.facts()).collect();
        let counts = queue::QueueCounts::from_rows(&facts);
        let grouped = queue::group_rows(&facts, self.queue_history_open);
        let toggle_entity = entity.clone();
        let hover = tokens.hover;
        // 展开没有、内容区按内容还是固定高度（拖动中看预览，V2-U53）。
        let (open, shown) = self.queue_shown();

        let stat_color = |tone: queue::StatTone| match tone {
            queue::StatTone::Accent => tokens.accent,
            queue::StatTone::Caution => tokens.caution,
            queue::StatTone::Danger => tokens.danger,
            queue::StatTone::Muted => tokens.text_muted,
        };
        let header_counts = if let Some(all_done) = counts.all_done_text() {
            let text = if narrow {
                counts.history_summary_text(true)
            } else {
                all_done
            };
            Some(
                div()
                    .min_w_0()
                    .truncate()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .child(text)
                    .into_any_element(),
            )
        } else if counts.total > 0 {
            let items = if narrow {
                counts.narrow_stats()
            } else if dock {
                let width = self.view_width.get();
                let cap = if width > 0.0 && width < 380.0 {
                    2
                } else if width > 0.0 && width < 480.0 {
                    3
                } else if width > 0.0 && width < 620.0 {
                    4
                } else {
                    8
                };
                counts.dock_stats(cap)
            } else {
                let width = self.view_width.get();
                if width > 0.0 && width < 700.0 {
                    counts.dock_stats(4)
                } else if width > 0.0 && width < 820.0 {
                    counts.dock_stats(5)
                } else {
                    counts.header_stats()
                }
            };
            if items.is_empty() {
                None
            } else {
                let mut row = h_flex()
                    .debug_selector(|| "sftp-queue-header-stats".to_owned())
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap_1()
                    .typo(Role::Caption, tokens);
                for (i, item) in items.into_iter().enumerate() {
                    if i > 0 {
                        row = row.child(div().flex_none().text_color(tokens.text_muted).child("·"));
                    }
                    row = row.child(
                        div()
                            .flex_none()
                            .text_color(stat_color(item.tone()))
                            .child(item.label()),
                    );
                }
                Some(row.into_any_element())
            }
        } else {
            None
        };

        // 表头不再显示总百分比：右侧只留总速度（dock 放不下就不写）和收起/展开。
        let speed_summary = (counts.running_speed_bps > 0
            && (!dock || self.view_width.get() >= 480.0))
            .then(|| {
                div()
                    .flex_none()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .child(queue::speed_text(counts.running_speed_bps))
            });

        // 窄边栏（<= 260px）有任务时省略「传输队列」标题并用折叠图标，给「进行中 1 · 失败 1」留足宽度。
        let show_title = !(narrow && header_counts.is_some());
        let header = h_flex()
            .id("sftp-queue-toggle")
            .debug_selector(|| "sftp-queue-toggle".to_owned())
            .h(px(30.0))
            .mx_2()
            .when(!narrow, |h| h.px_3().gap_2())
            .when(narrow, |h| h.px_2().gap_1p5())
            .items_center()
            .rounded(::gpui::px(crate::app_theme::CONTROL_RADIUS))
            .border_1()
            .border_color(tokens.border)
            .typo(Role::FieldLabel, tokens)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(Icon::new(Ico::FolderTree).size_3p5().flex_none())
            .when(show_title, |h| {
                h.child(div().flex_none().child(t(SftpViewMsg::QueueTitle)))
            })
            .children(header_counts)
            .child(div().flex_1())
            .children(speed_summary)
            .child(if narrow {
                Icon::new(if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size_3p5()
                .flex_none()
                .text_color(tokens.text_muted)
                .into_any_element()
            } else {
                div()
                    .flex_none()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .child(if open {
                        t(SftpViewMsg::Collapse)
                    } else {
                        t(SftpViewMsg::Expand)
                    })
                    .into_any_element()
            })
            .on_click(move |_, _, cx| {
                toggle_entity.update(cx, |this, cx| {
                    this.queue_open = !this.queue_open;
                    cx.notify();
                });
            });

        // 矮到连内容区都画不下（窗口很矮，列表优先）时不画，当作没有。
        let fixed = match shown {
            super::queue_resize::QueueBody::Fixed(height) => Some(height),
            super::queue_resize::QueueBody::Natural => None,
        };
        let draw_body = open && fixed.is_none_or(super::queue_height::has_room);
        if !draw_body {
            // 没有内容区时可用高度就是整个列表区；别留着上次的值。
            self.queue_content_height.set(0.0);
        }
        let content_cell = self.queue_content_height.clone();
        let body = draw_body.then(|| {
            let mut rows: Vec<AnyElement> = grouped
                .visible
                .iter()
                .map(|&idx| self.render_active_row(all_rows[idx], &entity, tokens))
                .collect();
            if grouped.history_count > 0 {
                let latest_name = grouped
                    .latest_done
                    .map(|idx| transfer_display_name(all_rows[idx]));
                rows.push(self.render_history_header(
                    &counts,
                    latest_name.as_deref(),
                    narrow,
                    &entity,
                    tokens,
                ));
                // 历史组收起时不为其下的几百条记录建元素（grouped.history 也是空的）。
                if self.queue_history_open {
                    for &idx in &grouped.history {
                        rows.push(self.render_history_row(all_rows[idx], narrow, &entity, tokens));
                    }
                }
            }
            v_flex()
                .relative()
                .mx_2()
                .mt_1()
                // 没拖过：按内容、最高 224（和以前一样）；拖过：固定高度，内部的列表滚动区撑满它。
                .when(fixed.is_none(), |d| d.max_h(px(224.0)))
                .when_some(fixed, |d, height| d.flex_none().h(px(height)))
                .rounded(::gpui::px(crate::app_theme::CARD_RADIUS))
                .border_1()
                .border_color(tokens.border)
                // 量内容区的高度：拖动从它现在的高度起算。
                .child(
                    canvas(
                        move |bounds, _, _| {
                            // 画布在边框里面：补上上下两条 1px 边框，量到的才是整个框的高度。
                            content_cell.set(f32::from(bounds.size.height) + 2.0);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(if all_rows.is_empty() {
                    div()
                        .px_3()
                        .py_3()
                        .typo(Role::Body, tokens)
                        .text_color(tokens.text_muted)
                        .child(t(if left_entity.is_some() {
                            SftpViewMsg::QueueEmptyDual
                        } else {
                            SftpViewMsg::QueueEmpty
                        }))
                        .into_any_element()
                } else {
                    v_flex()
                        .min_h_0()
                        .when(fixed.is_some(), |d| d.flex_1())
                        .child(
                            v_flex()
                                .id("sftp-transfers")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .children(rows),
                        )
                        .into_any_element()
                })
        });
        // 文件列表和队列之间的拖动条（V2-U53）：叠在队列区的上沿，上下各 3px 命中，不另占高度；
        // 悬停 / 拖动时中间出一条强调色细线。往上拖队列变高，双击恢复默认。
        let resize = {
            let down = entity.clone();
            let accent = tokens.accent;
            let dragging = self.queue_drag.is_some();
            div()
                .id("sftp-queue-resize")
                .group("sftp-queue-resize")
                .debug_selector(|| "sftp-queue-resize".to_owned())
                .absolute()
                .left_0()
                .right_0()
                .top(px(-3.0))
                .h(px(6.0))
                .flex()
                .items_center()
                .cursor_row_resize()
                .child(
                    div()
                        .w_full()
                        .h(px(2.0))
                        .when(dragging, move |d| d.bg(accent))
                        .group_hover("sftp-queue-resize", move |style| style.bg(accent)),
                )
                .on_mouse_down(MouseButton::Left, move |event, _window, cx| {
                    cx.stop_propagation();
                    down.update(cx, |this, cx| this.queue_drag_start(event, cx));
                })
        };
        v_flex()
            .relative()
            .flex_none()
            .py_1()
            .child(header)
            .children(body)
            .child(resize)
            .into_any_element()
    }

    /// 历史组收起/展开行：左边点开/收起，右边是「清除历史」（互不嵌套，点清除绝不触发展开）。
    fn render_history_header(
        &self,
        counts: &queue::QueueCounts,
        latest_done_name: Option<&str>,
        narrow: bool,
        entity: &Entity<Self>,
        tokens: &Tokens,
    ) -> AnyElement {
        let toggle_entity = entity.clone();
        let clear_entity = entity.clone();
        let hover = tokens.hover;
        let chevron = if self.queue_history_open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let summary_full = counts.history_summary_text(false);
        let skipped_warn = counts.history_skipped_text();
        let clear_label = t(SftpViewMsg::ClearFinished);
        let plan = plan_history_header(
            self.view_width.get(),
            narrow,
            &summary_full,
            skipped_warn.as_deref(),
            latest_done_name.is_some(),
            clear_label,
        );
        let summary = if plan.short_summary {
            counts.history_summary_text(true)
        } else {
            summary_full
        };
        let recent = plan
            .show_recent
            .then_some(latest_done_name)
            .flatten()
            .map(queue::recent_done_text);

        let clear_btn = Button::new("sftp-clear-finished")
            .debug_selector(|| "sftp-clear-finished".to_owned())
            .ghost()
            .compact()
            .icon(Icon::new(Ico::ListRestart))
            .when(plan.show_clear_label, |b| b.label(clear_label))
            .tooltip(clear_label)
            .on_click(move |_, _, cx| {
                clear_entity.update(cx, |this, cx| this.clear_finished(cx));
            });

        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(tokens.border)
            .child(
                h_flex()
                    .id("sftp-queue-history-toggle")
                    .debug_selector(|| "sftp-queue-history-toggle".to_owned())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .py_0p5()
                    .px_1()
                    .gap_1p5()
                    .items_center()
                    .rounded(::gpui::px(crate::app_theme::CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(
                        Icon::new(chevron)
                            .size_3p5()
                            .flex_none()
                            .text_color(tokens.text_muted),
                    )
                    .child(
                        div()
                            .debug_selector(|| "sftp-history-summary".to_owned())
                            .min_w_0()
                            .truncate()
                            .typo(Role::Caption, tokens)
                            .text_color(tokens.text)
                            .child(summary),
                    )
                    .children(skipped_warn.map(|warn| {
                        if plan.show_skipped_text {
                            h_flex()
                                .debug_selector(|| "sftp-history-skipped".to_owned())
                                .flex_none()
                                .gap_1()
                                .items_center()
                                .typo(Role::Caption, tokens)
                                .child(div().text_color(tokens.text_muted).child("·"))
                                .child(div().text_color(tokens.caution).child(warn))
                                .into_any_element()
                        } else {
                            let tip: SharedString = warn.into();
                            div()
                                .id("sftp-history-skipped-icon")
                                .debug_selector(|| "sftp-history-skipped".to_owned())
                                .flex_none()
                                .flex()
                                .items_center()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                })
                                .child(
                                    Icon::new(Ico::ShieldAlert)
                                        .size_3p5()
                                        .text_color(tokens.caution),
                                )
                                .into_any_element()
                        }
                    }))
                    .children(recent.map(|text| {
                        h_flex()
                            .debug_selector(|| "sftp-history-recent".to_owned())
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .items_center()
                            .typo(Role::Caption, tokens)
                            .text_color(tokens.text_muted)
                            .child(div().flex_none().child("·"))
                            .child(div().min_w_0().truncate().child(text))
                    }))
                    .on_click(move |_, _, cx| {
                        toggle_entity.update(cx, |this, cx| {
                            this.queue_history_open = !this.queue_history_open;
                            cx.notify();
                        });
                    }),
            )
            .child(div().flex_none().child(clear_btn))
            .into_any_element()
    }

    /// 前四组（需要处理 / 进行中 / 暂停与等重连 / 排队）的一行。所有元素 id 一律用 `row.id`。
    fn render_active_row(
        &self,
        row: &super::TransferRow,
        entity: &Entity<Self>,
        tokens: &Tokens,
    ) -> AnyElement {
        let compact = self.dock;
        let view_width = self.view_width.get();
        let narrow = queue_narrow(self.dock, view_width);
        let row_stacked = queue_row_stacked(self.dock, view_width);
        let cols = row_columns(compact, view_width);
        let id = row.id;
        let state = row.state.clone();
        let cancelling = row.cancelling;
        let direct_meta = row.direct.clone();
        let facts = row.facts();
        let mismatch = queue::reconcile_is_mismatch(&facts);
        let (
            is_queued,
            is_failed,
            is_unknown,
            is_waiting_conflict,
            has_progress_bar,
            percent,
            percent_label,
        ) = if let Some(dm) = &direct_meta {
            use zeeterm_core::sftp::direct_copy::DirectJobState as DS;
            let q = dm.state == DS::Queued;
            let unk = dm.state == DS::StatusUnknown;
            let att_conflict = matches!(dm.state, DS::NeedsAttention(_)) && dm.waiting_conflict;
            let fail = matches!(dm.state, DS::NeedsAttention(_)) && !dm.waiting_conflict;
            let has_bar = matches!(
                dm.state,
                DS::Probing | DS::Preparing | DS::Transferring | DS::Verifying | DS::Cancelling
            );
            // P2：总量还没算完时不显示百分比！
            let pct_val = dm.percent.map_or_else(
                || {
                    if row.total_bytes > 0 {
                        queue::row_percent(&state, row.done_bytes, row.total_bytes)
                    } else {
                        0.0
                    }
                },
                f32::from,
            );
            let pct_txt = dm.percent.map(|p| format!("{p}%"));
            (q, fail, unk, att_conflict, has_bar, pct_val, pct_txt)
        } else {
            let q = matches!(state, TransferState::Queued);
            let fail = matches!(state, TransferState::Failed(_));
            let has_bar = !q && !fail && !mismatch;
            let pct_val = queue::row_percent(&state, row.done_bytes, row.total_bytes);
            (
                q,
                fail,
                false,
                matches!(state, TransferState::WaitingConflict),
                has_bar,
                pct_val,
                Some(format!("{pct_val:.0}%")),
            )
        };
        let live = !row.is_direct() && !state.is_terminal();
        let is_dir = row.total_files > 1;
        let name = transfer_display_name(row);
        let icon = if row.is_direct() {
            Icon::new(Ico::Zap)
                .size_3p5()
                .flex_none()
                .text_color(tokens.accent)
        } else {
            transfer_direction_icon(row.direction, tokens)
        };
        let mode_badge = transfer_mode_badge(row, tokens);
        let host_pair = transfer_host_pair_text(row);

        let button = |suffix: &'static str, icon: Icon, tip: &'static str| {
            Button::new((suffix, id))
                .debug_selector(move || format!("{suffix}-{id}"))
                .ghost()
                .compact()
                .icon(icon)
                .tooltip(tip)
        };

        // 按钮区按自身按钮数量占宽，不占死 112px，保证 640px 窗口不溢出。
        let mut buttons = h_flex().flex_none().gap_1().justify_end();
        if let Some(dm) = &direct_meta {
            use super::direct_ui::DirectUiMsg;
            // 直传绝不提供暂停按钮；按状态严格提供重试直传 / 改用本机中转 / 不再跟踪 / 取消 / 移除。
            if dm.can_retry_or_recheck_row() && !dm.waiting_conflict {
                let e = entity.clone();
                let tip = if dm.is_process_unconfirmed() {
                    t(DirectUiMsg::MenuRecheckProcess)
                } else {
                    t(DirectUiMsg::MenuRetryDirect)
                };
                buttons = buttons.child(
                    button("xfer-retry", Icon::new(Ico::RotateCcw), tip)
                        .disabled(dm.switching_to_relay || dm.removing)
                        .on_click(move |_, _, cx| {
                            e.update(cx, |this, cx| this.retry_direct_transfer(id, cx))
                        }),
                );
            }
            if dm.can_switch_to_relay_row() && !dm.waiting_conflict {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-switch-relay",
                        Icon::new(Ico::ArrowLeftRight),
                        t(DirectUiMsg::MenuUseLocalRelay),
                    )
                    .disabled(dm.switching_to_relay || dm.removing)
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.switch_direct_to_relay(id, cx))
                    }),
                );
            }
            if dm.can_abandon_row() {
                let e = entity.clone();
                buttons = buttons.child(
                    Button::new(("xfer-abandon", id))
                        .debug_selector(move || format!("xfer-abandon-{id}"))
                        .ghost()
                        .compact()
                        .icon(Icon::new(Ico::Unplug))
                        .label(t(DirectUiMsg::MenuAbandonTracking))
                        .on_click(move |_, window, cx| {
                            e.update(cx, |this, cx| {
                                this.ask_abandon_direct_tracking(id, window, cx)
                            })
                        }),
                );
            }
            if dm.is_live_cancellable()
                || dm.state == zeeterm_core::sftp::direct_copy::DirectJobState::Cancelling
            {
                let e = entity.clone();
                let is_cancelling =
                    dm.state == zeeterm_core::sftp::direct_copy::DirectJobState::Cancelling;
                buttons = buttons.child(
                    button(
                        "xfer-cancel",
                        Icon::new(IconName::Close),
                        t(SftpViewMsg::CancelTransfer),
                    )
                    .disabled(is_cancelling)
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.cancel_direct_transfer(id, cx))
                    }),
                );
            }
            if dm.can_remove_row() && !dm.waiting_conflict {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-remove",
                        Icon::new(IconName::Close),
                        t(SftpViewMsg::Remove),
                    )
                    .disabled(dm.switching_to_relay || dm.removing)
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| {
                            let _ = this.remove_direct_transfer(id, cx);
                        })
                    }),
                );
            }
        } else {
            if mismatch && super::menu::transfer_can_open_folder(row.direction, &state) {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-open-folder",
                        Icon::new(Ico::FolderOpen),
                        t(SftpViewMsg::OpenFolder),
                    )
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.reveal_transfer_target(id, cx))
                    }),
                );
            }
            if super::menu::transfer_can_pause(&state) {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-pause",
                        Icon::new(IconName::Pause),
                        t(SftpViewMsg::Pause),
                    )
                    .disabled(cancelling)
                    .on_click(move |_, _, cx| e.update(cx, |this, cx| this.pause_transfer(id, cx))),
                );
            }
            if state == TransferState::Paused {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-resume",
                        Icon::new(IconName::Play),
                        t(SftpViewMsg::ResumeTransfer),
                    )
                    .disabled(cancelling)
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.resume_transfer(id, cx))
                    }),
                );
            }
            if super::menu::transfer_can_retry(&state) {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-retry",
                        Icon::new(Ico::RotateCcw),
                        t(SftpViewMsg::Retry),
                    )
                    .on_click(move |_, _, cx| e.update(cx, |this, cx| this.retry_transfer(id, cx))),
                );
            }
            if live {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-cancel",
                        Icon::new(IconName::Close),
                        t(SftpViewMsg::CancelTransfer),
                    )
                    .disabled(cancelling)
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.cancel_transfer(id, cx))
                    }),
                );
            }
            if is_failed || mismatch {
                let e = entity.clone();
                buttons = buttons.child(
                    button(
                        "xfer-remove",
                        Icon::new(IconName::Close),
                        t(SftpViewMsg::Remove),
                    )
                    .on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.remove_transfer(id, cx))
                    }),
                );
            }
        }

        let state_color = if is_failed || mismatch {
            tokens.danger
        } else if is_waiting_conflict || is_unknown {
            tokens.caution
        } else {
            tokens.text_muted
        };
        let state_text = if let Some(dm) = &direct_meta {
            dm.state_label()
        } else if cancelling {
            t(SftpViewMsg::Cancelling).to_owned()
        } else if mismatch {
            t(SftpViewMsg::ReconcileMismatch).to_owned()
        } else if is_failed {
            t(SftpViewMsg::Failed).to_owned()
        } else {
            state_label(&state)
        };

        let sizes = if is_queued {
            if row.total_bytes > 0 {
                super::props::size_long(row.total_bytes)
            } else {
                String::new()
            }
        } else if row.total_bytes > 0 || row.done_bytes > 0 {
            format!(
                "{} / {}",
                super::props::size_long(row.done_bytes),
                super::props::size_long(row.total_bytes)
            )
        } else {
            String::new()
        };

        let reconcile = mismatch
            .then(|| queue::reconcile_summary(&facts, row.elapsed()))
            .flatten();
        let menu_entity = entity.clone();
        let menu_direction = row.direction;
        let menu_state = state.clone();

        v_flex()
            .id(("sftp-xfer", id))
            .debug_selector(move || format!("sftp-xfer-{id}"))
            .w_full()
            .px_2()
            .py_1p5()
            .gap_1()
            .border_b_1()
            .border_color(tokens.border)
            .child(
                h_flex()
                    .when(narrow, |d| d.gap_1())
                    .when(!narrow, |d| d.gap_2())
                    .items_center()
                    .typo(Role::Body, tokens)
                    .child(icon)
                    .child(
                        // 名称列始终可伸缩，保证 640px 窗口及窄栏下不会挤没或溢出。
                        h_flex()
                            .gap_1()
                            .items_center()
                            .overflow_hidden()
                            .min_w_0()
                            .when(cols.path, |d| d.w(px(236.0)).flex_none())
                            .when(!cols.path, |d| d.flex_1())
                            .children(mode_badge)
                            .child(
                                div()
                                    .debug_selector(move || format!("xfer-name-{id}"))
                                    .truncate()
                                    .min_w_0()
                                    .child(name),
                            )
                            .children((!cols.path && !narrow).then_some(host_pair).flatten().map(
                                |hp| {
                                    div()
                                        .flex_none()
                                        .typo(Role::Caption, tokens)
                                        .text_color(tokens.text_muted)
                                        .child(hp)
                                },
                            ))
                            .children((is_dir && !narrow).then(|| {
                                div().flex_none().typo(Role::Caption, tokens).child(
                                    crate::i18n::parens(&format!(
                                        "{}/{}",
                                        row.done_files, row.total_files
                                    )),
                                )
                            })),
                    )
                    .when(cols.path, |line| {
                        line.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text_muted)
                                .child(row.route_text()),
                        )
                    })
                    .when(!row_stacked && !sizes.is_empty(), |line| {
                        line.child(
                            div()
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text)
                                .text_right()
                                .child(sizes.clone()),
                        )
                    })
                    .when(cols.speed && has_progress_bar, |line| {
                        let is_verifying = direct_meta.as_ref().is_some_and(|dm| {
                            dm.state == zeeterm_core::sftp::direct_copy::DirectJobState::Verifying
                        });
                        line.child(
                            div()
                                .w(px(76.0))
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_right()
                                .child(
                                    if matches!(state, TransferState::Running) && !is_verifying {
                                        queue::speed_text(row.speed_bps)
                                    } else {
                                        String::new()
                                    },
                                ),
                        )
                    })
                    .when(cols.eta && has_progress_bar, |line| {
                        let is_verifying = direct_meta.as_ref().is_some_and(|dm| {
                            dm.state == zeeterm_core::sftp::direct_copy::DirectJobState::Verifying
                        });
                        line.child(
                            div()
                                .w(px(72.0))
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_right()
                                .child(if state == TransferState::Running && !is_verifying {
                                    queue::eta_text(row.eta_secs)
                                } else {
                                    String::new()
                                }),
                        )
                    })
                    .when(!row_stacked, |line| {
                        line.child(
                            div()
                                .when(!is_unknown, |d| d.w(px(if compact { 88.0 } else { 110.0 })))
                                .flex_none()
                                .truncate()
                                .typo(Role::Caption, tokens)
                                .text_right()
                                .text_color(state_color)
                                .child(state_text.clone()),
                        )
                    })
                    // 停靠面板 < 420 但未到左侧边栏窄阈值时，排队行仍保持单行（去掉大小、状态按自身宽度排）。
                    .when(row_stacked && is_queued && !narrow, |line| {
                        line.child(
                            div()
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_right()
                                .text_color(state_color)
                                .child(state_text.clone()),
                        )
                    })
                    .child(buttons),
            )
            .when(has_progress_bar, |card| {
                card.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div().flex_1().min_w_0().child(
                                Progress::new(("xfer-progress", id))
                                    .value(percent)
                                    .color(tokens.accent),
                            ),
                        )
                        .when_some(percent_label, |bar, pct_txt| {
                            bar.child(
                                div()
                                    .w(px(40.0))
                                    .flex_none()
                                    .typo(Role::Caption, tokens)
                                    .text_right()
                                    .child(pct_txt),
                            )
                        }),
                )
            })
            // 停靠面板不到 420 时，非排队行把大小和状态挪到下一行，保证第一行只留名称与按钮、绝不挤没文件名。
            // 排队行保持单行（名称 + 按钮，320~419 时带紧凑状态字），不另起一行。
            .when(row_stacked && !is_queued, |card| {
                card.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .typo(Role::Caption, tokens)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(tokens.text)
                                .child(sizes),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_right()
                                .text_color(state_color)
                                .child(state_text),
                        ),
                )
            })
            .children(match &state {
                TransferState::Failed(reason) => Some(
                    div()
                        .typo(Role::Caption, tokens)
                        .text_color(tokens.danger)
                        .child(reason.clone()),
                ),
                _ => None,
            })
            .children(reconcile.map(|text| {
                div()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.danger)
                    .child(text)
            }))
            .children(
                direct_meta
                    .as_ref()
                    .and_then(|dm| {
                        dm.direction_detail_line(
                            row.source_host.as_deref(),
                            row.target_host.as_deref(),
                        )
                    })
                    .filter(|_| !narrow)
                    .map(|detail| {
                        div()
                            .typo(Role::Caption, tokens)
                            .text_color(tokens.text_muted)
                            .truncate()
                            .child(detail)
                    }),
            )
            .children(
                direct_meta
                    .as_ref()
                    .and_then(|dm| dm.scan_text())
                    .map(|scan| {
                        div()
                            .typo(Role::Caption, tokens)
                            .text_color(tokens.text_muted)
                            .child(scan)
                    }),
            )
            .children((!row.notes.is_empty()).then(|| {
                v_flex().children(
                    row.notes
                        .iter()
                        .map(|note| div().typo(Role::Caption, tokens).child(format!("· {note}"))),
                )
            }))
            .context_menu(move |menu, _window, cx| {
                super::view_dialogs::transfer_menu(
                    menu,
                    menu_direction,
                    &menu_state,
                    cancelling,
                    direct_meta.as_ref(),
                    id,
                    &menu_entity,
                    cx,
                )
            })
            .into_any_element()
    }

    /// 展开后的历史记录行：紧凑单行（无进度条），点右侧箭头展开/收起详情。
    fn render_history_row(
        &self,
        row: &super::TransferRow,
        narrow: bool,
        entity: &Entity<Self>,
        tokens: &Tokens,
    ) -> AnyElement {
        let row_stacked = queue_row_stacked(self.dock, self.view_width.get());
        let id = row.id;
        let state = row.state.clone();
        let direct_meta = row.direct.clone();
        let is_dir = row.total_files > 1;
        let name = transfer_display_name(row);
        let icon = if row.is_direct() {
            Icon::new(Ico::Zap)
                .size_3p5()
                .flex_none()
                .text_color(tokens.accent)
        } else {
            transfer_direction_icon(row.direction, tokens)
        };
        let mode_badge = transfer_mode_badge(row, tokens);
        let host_pair = transfer_host_pair_text(row);
        let expanded = self.queue_expanded_history.contains(&id);
        let facts = row.facts();
        let skipped_badge = queue::row_skipped_label(queue::row_skipped_count(&facts));
        let size_bytes = row.done_bytes.max(row.total_bytes);
        let size_label = if size_bytes > 0 {
            super::props::size_long(size_bytes)
        } else {
            String::new()
        };
        let duration_label = queue::elapsed_compact(row.elapsed());
        let state_color = match &direct_meta {
            Some(dm) if dm.state == zeeterm_core::sftp::direct_copy::DirectJobState::Done => {
                tokens.dot_connected
            }
            Some(_) => tokens.text_muted,
            None => match state {
                TransferState::Done => tokens.dot_connected,
                _ => tokens.text_muted,
            },
        };
        let state_text = match &direct_meta {
            Some(dm) => dm.state_label(),
            None => state_label(&state),
        };

        let button = |suffix: &'static str, icon: Icon, tip: &'static str| {
            Button::new((suffix, id))
                .debug_selector(move || format!("{suffix}-{id}"))
                .ghost()
                .compact()
                .icon(icon)
                .tooltip(tip)
        };

        let mut buttons = h_flex().flex_none().gap_0p5().items_center();
        if !row.is_direct() && super::menu::transfer_can_open_folder(row.direction, &state) {
            let e = entity.clone();
            buttons = buttons.child(
                button(
                    "xfer-open-folder",
                    Icon::new(Ico::FolderOpen),
                    t(SftpViewMsg::OpenFolder),
                )
                .on_click(move |_, _, cx| {
                    e.update(cx, |this, cx| this.reveal_transfer_target(id, cx))
                }),
            );
        }
        let can_retry_hist = match &direct_meta {
            Some(dm) => dm.state.can_retry(),
            None => super::menu::transfer_can_retry(&state),
        };
        if can_retry_hist {
            let e = entity.clone();
            let tip = if row.is_direct() {
                t(super::direct_ui::DirectUiMsg::MenuRetryDirect)
            } else {
                t(SftpViewMsg::Retry)
            };
            buttons = buttons.child(
                button("xfer-retry", Icon::new(Ico::RotateCcw), tip)
                    .on_click(move |_, _, cx| e.update(cx, |this, cx| this.retry_transfer(id, cx))),
            );
        }
        {
            let e = entity.clone();
            let (chevron, tip) = if expanded {
                (IconName::ChevronDown, t(SftpViewMsg::HideDetails))
            } else {
                (IconName::ChevronRight, t(SftpViewMsg::ShowDetails))
            };
            buttons = buttons.child(
                button("xfer-detail-toggle", Icon::new(chevron), tip).on_click(move |_, _, cx| {
                    e.update(cx, |this, cx| {
                        if !this.queue_expanded_history.remove(&id) {
                            this.queue_expanded_history.insert(id);
                        }
                        cx.notify();
                    });
                }),
            );
        }

        let detail = expanded.then(|| self.render_history_detail(row, entity, tokens));
        let menu_entity = entity.clone();
        let menu_direction = row.direction;
        let menu_state = state;

        v_flex()
            .id(("sftp-xfer", id))
            .debug_selector(move || format!("sftp-xfer-{id}"))
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(tokens.border)
            .child(
                h_flex()
                    .when(narrow, |d| d.gap_1())
                    .when(!narrow, |d| d.gap_2())
                    .items_center()
                    .typo(Role::Body, tokens)
                    .child(icon)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .items_center()
                            .overflow_hidden()
                            .children(mode_badge)
                            .child(
                                div()
                                    .debug_selector(move || format!("xfer-name-{id}"))
                                    .min_w_0()
                                    .truncate()
                                    .child(name),
                            )
                            .children(
                                (!row_stacked && !narrow)
                                    .then_some(host_pair)
                                    .flatten()
                                    .map(|hp| {
                                        div()
                                            .flex_none()
                                            .typo(Role::Caption, tokens)
                                            .text_color(tokens.text_muted)
                                            .child(hp)
                                    }),
                            )
                            .children((is_dir && !narrow).then(|| {
                                div()
                                    .flex_none()
                                    .typo(Role::Caption, tokens)
                                    .text_color(tokens.text_muted)
                                    .child(crate::i18n::parens(&format!(
                                        "{}/{}",
                                        row.done_files, row.total_files
                                    )))
                            }))
                            .children(skipped_badge.map(|badge| {
                                if row_stacked {
                                    let tip: SharedString = badge.into();
                                    div()
                                        .id(("xfer-skipped-icon", id))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip.clone()).build(window, cx)
                                        })
                                        .child(
                                            Icon::new(Ico::ShieldAlert)
                                                .size_3p5()
                                                .text_color(tokens.caution),
                                        )
                                        .into_any_element()
                                } else {
                                    div()
                                        .flex_none()
                                        .typo(Role::Caption, tokens)
                                        .text_color(tokens.caution)
                                        .child(badge)
                                        .into_any_element()
                                }
                            })),
                    )
                    .when(!row_stacked && !size_label.is_empty(), |line| {
                        line.child(
                            div()
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text_muted)
                                .child(size_label),
                        )
                    })
                    .when(!row_stacked && !duration_label.is_empty(), |line| {
                        line.child(
                            div()
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text_muted)
                                .child(duration_label),
                        )
                    })
                    .when(!narrow, |line| {
                        line.child(
                            div()
                                .flex_none()
                                .typo(Role::Caption, tokens)
                                .text_color(state_color)
                                .child(state_text),
                        )
                    })
                    .child(buttons),
            )
            .children(detail)
            .context_menu(move |menu, _window, cx| {
                super::view_dialogs::transfer_menu(
                    menu,
                    menu_direction,
                    &menu_state,
                    false,
                    direct_meta.as_ref(),
                    id,
                    &menu_entity,
                    cx,
                )
            })
            .into_any_element()
    }

    /// 历史记录展开后的详情区：保存/目标路径（下载/本地复制可点开文件夹）+ 复制路径、
    /// 来源 → 目标、核对结果与平均速度、说明。
    fn render_history_detail(
        &self,
        row: &super::TransferRow,
        entity: &Entity<Self>,
        tokens: &Tokens,
    ) -> AnyElement {
        let id = row.id;
        let can_open = super::menu::transfer_can_open_folder(row.direction, &row.state);
        let target_prefix = match row.direction {
            Direction::Download | Direction::LocalCopy => t(SftpViewMsg::SavedToPrefix),
            Direction::Upload | Direction::RemoteCopy => t(SftpViewMsg::TargetPathPrefix),
        };
        let facts = row.facts();
        let reconcile = queue::reconcile_summary(&facts, row.elapsed());

        let shown_target = row.shown_target().to_owned();
        let display_target = row.shown_target_with_host();
        let target_line = (!shown_target.is_empty()).then(|| {
            let open_entity = entity.clone();
            let copy_entity = entity.clone();
            let copy_path = shown_target.clone();
            let tip_path: SharedString = display_target.clone().into();
            let path_div = div()
                .id(("xfer-done-path", id))
                .flex_1()
                .min_w_0()
                .truncate()
                .typo(Role::Caption, tokens)
                .text_color(tokens.text_muted)
                .tooltip(move |window, cx| Tooltip::new(tip_path.clone()).build(window, cx))
                .child(format!("{target_prefix}{display_target}"));
            let path_el = if can_open {
                path_div
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        open_entity.update(cx, |this, cx| this.reveal_transfer_target(id, cx));
                    })
                    .into_any_element()
            } else {
                path_div.into_any_element()
            };
            h_flex().gap_1().items_center().child(path_el).child(
                Button::new(("xfer-copy-path", id))
                    .ghost()
                    .compact()
                    .icon(Icon::new(IconName::Copy))
                    .tooltip(t(SftpViewMsg::CopyPath))
                    .on_click(move |_, _, cx| {
                        copy_entity.update(cx, |this, cx| {
                            this.copy_transfer_path(copy_path.clone(), cx)
                        });
                    }),
            )
        });

        let route = row.route_text();
        let route_tip: SharedString = route.clone().into();
        let direct_route_line = row.direct.as_ref().and_then(|dm| {
            dm.direction_detail_line(row.source_host.as_deref(), row.target_host.as_deref())
        });
        v_flex()
            .id(("xfer-detail", id))
            .debug_selector(move || format!("xfer-detail-{id}"))
            .pl_6()
            .pr_1()
            .py_1()
            .gap_0p5()
            .children(target_line)
            .child(
                div()
                    .id(("xfer-route", id))
                    .min_w_0()
                    .truncate()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .tooltip(move |window, cx| Tooltip::new(route_tip.clone()).build(window, cx))
                    .child(route),
            )
            .children(direct_route_line.map(|line| {
                div()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .child(line)
            }))
            .children(reconcile.map(|text| {
                div()
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_muted)
                    .child(text)
            }))
            .children((!row.notes.is_empty()).then(|| {
                v_flex().children(row.notes.iter().map(|note| {
                    div()
                        .typo(Role::Caption, tokens)
                        .text_color(tokens.text_muted)
                        .child(format!("· {note}"))
                }))
            }))
            .into_any_element()
    }
}

/// 历史行按可用宽度依次舍弃元素：最近文件名 → 清除按钮文字 → 跳过提示文字（换图标）→ 摘要缩成「已完成 N」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryHeaderPlan {
    show_recent: bool,
    show_clear_label: bool,
    show_skipped_text: bool,
    short_summary: bool,
}

fn approx_caption_width(text: &str) -> f32 {
    text.chars()
        .map(|ch| if ch.is_ascii() { 7.6 } else { 13.0 })
        .sum()
}

fn plan_history_header(
    view_width: f32,
    narrow: bool,
    summary_full: &str,
    skipped_text: Option<&str>,
    has_recent: bool,
    clear_label: &str,
) -> HistoryHeaderPlan {
    if narrow {
        return HistoryHeaderPlan {
            show_recent: false,
            show_clear_label: false,
            show_skipped_text: false,
            short_summary: true,
        };
    }
    if view_width <= 0.0 {
        return HistoryHeaderPlan {
            show_recent: has_recent,
            show_clear_label: true,
            show_skipped_text: skipped_text.is_some(),
            short_summary: false,
        };
    }
    let avail = (view_width - 66.0).max(0.0);
    let clear_icon_w = 28.0_f32;
    let clear_full_w = clear_icon_w + 10.0 + approx_caption_width(clear_label);
    let summary_w = approx_caption_width(summary_full);
    let skipped_text_w = skipped_text.map_or(0.0, |s| 14.0 + approx_caption_width(s));
    let skipped_icon_w = if skipped_text.is_some() { 26.0 } else { 0.0 };
    let recent_min_w = if has_recent { 110.0 } else { 0.0 };

    let show_recent =
        has_recent && (summary_w + skipped_text_w + recent_min_w + clear_full_w <= avail);
    let show_clear_label = show_recent || (summary_w + skipped_text_w + clear_full_w <= avail);
    let clear_w = if show_clear_label {
        clear_full_w
    } else {
        clear_icon_w
    };
    let show_skipped_text =
        skipped_text.is_some() && (summary_w + skipped_text_w + clear_w <= avail);
    let skipped_w = if show_skipped_text {
        skipped_text_w
    } else {
        skipped_icon_w
    };
    let short_summary = summary_w + skipped_w + clear_w > avail;

    HistoryHeaderPlan {
        show_recent,
        show_clear_label,
        show_skipped_text,
        short_summary,
    }
}

fn transfer_display_name(row: &super::TransferRow) -> String {
    if row.is_direct() && !row.name.is_empty() {
        return row.name.clone();
    }
    let is_dir = row.total_files > 1;
    let name_source = if is_dir {
        row.source.as_str()
    } else {
        row.current.as_deref().unwrap_or(row.source.as_str())
    };
    let cut = name_source.rfind(['/', '\\']).map_or(0, |i| i + 1);
    name_source[cut..].to_owned()
}

/// 跨服务器传输行上的「直传」或「本机中转」徽标（普通上传/下载/本地复制/同机不加徽标）。
fn transfer_mode_badge(row: &super::TransferRow, tokens: &Tokens) -> Option<AnyElement> {
    use super::direct_ui::DirectUiMsg;
    if row.is_direct() {
        return Some(
            div()
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded_full()
                .bg(tokens.accent_soft)
                .typo(Role::Caption, tokens)
                .text_color(tokens.accent)
                .child(t(DirectUiMsg::BadgeDirect))
                .into_any_element(),
        );
    }
    let is_cross_relay = row.direction == Direction::RemoteCopy
        && (row.peer.is_some()
            || (row.source_host.is_some()
                && row.target_host.is_some()
                && row.source_host != row.target_host));
    if is_cross_relay {
        return Some(
            div()
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded_full()
                .bg(tokens.subtle)
                .border_1()
                .border_color(tokens.border)
                .typo(Role::Caption, tokens)
                .text_color(tokens.text_muted)
                .child(t(DirectUiMsg::BadgeLocalRelay))
                .into_any_element(),
        );
    }
    None
}

/// 跨服务器行在窄/中宽或历史行里简短标明「哪台到哪台」（如 `web-1 → db-1`）。
fn transfer_host_pair_text(row: &super::TransferRow) -> Option<String> {
    let (Some(src), Some(dst)) = (&row.source_host, &row.target_host) else {
        return None;
    };
    if src.is_empty() || dst.is_empty() || (!row.is_direct() && src == dst && row.peer.is_none()) {
        return None;
    }
    Some(format!("{src} → {dst}"))
}

fn transfer_direction_icon(direction: Direction, tokens: &Tokens) -> Icon {
    match direction {
        Direction::Upload => Icon::new(IconName::ArrowUp)
            .size_4()
            .flex_none()
            .text_color(rgb(FOLDER_COLOR)),
        Direction::Download => Icon::new(IconName::ArrowDown)
            .size_3p5()
            .flex_none()
            .text_color(rgb(LINK_COLOR)),
        _ => Icon::new(IconName::Copy)
            .size_3p5()
            .flex_none()
            .text_color(tokens.caution),
    }
}

fn pane_row_accepts_internal_drop(operable: bool, entry: &Entry) -> bool {
    operable && entry.is_enterable()
}

fn remote_row_accepts_external_drop(operable: bool, side: Side, entry: &Entry) -> bool {
    operable && side == Side::Remote && entry.is_enterable() && !entry.is_drive()
}

#[cfg(test)]
mod list_size_tests {
    use super::super::menu::Side;
    use super::super::model::{Entry, EntryKind, TargetKind};
    use crate::typography::Role;

    #[test]
    fn history_header_drops_items_in_priority_order_as_width_shrinks() {
        let summary = "Done 2 · Cancelled 1 · Skipped 1";
        let skipped = Some("1 item has skipped entries");
        let clear = "Clear History";

        let wide = super::plan_history_header(900.0, false, summary, skipped, true, clear);
        assert!(
            wide.show_recent
                && wide.show_clear_label
                && wide.show_skipped_text
                && !wide.short_summary
        );

        // 先去掉「最近：文件名」
        let no_recent = super::plan_history_header(670.0, false, summary, skipped, true, clear);
        assert!(
            !no_recent.show_recent
                && no_recent.show_clear_label
                && no_recent.show_skipped_text
                && !no_recent.short_summary
        );

        // 再去掉清除按钮文字（仅留图标）
        let icon_clear = super::plan_history_header(580.0, false, summary, skipped, true, clear);
        assert!(
            !icon_clear.show_recent
                && !icon_clear.show_clear_label
                && icon_clear.show_skipped_text
                && !icon_clear.short_summary
        );

        // 再把跳过提示文字换成警示色图标
        let icon_skip = super::plan_history_header(420.0, false, summary, skipped, true, clear);
        assert!(
            !icon_skip.show_recent
                && !icon_skip.show_clear_label
                && !icon_skip.show_skipped_text
                && !icon_skip.short_summary
        );

        // 最后摘要缩成「Done 2」
        let short = super::plan_history_header(320.0, false, summary, skipped, true, clear);
        assert!(
            !short.show_recent
                && !short.show_clear_label
                && !short.show_skipped_text
                && short.short_summary
        );
    }

    #[test]
    fn row_columns_hide_progressively_down_to_640px() {
        // 宽窗口全开
        let wide = super::row_columns(false, 1024.0);
        assert!(wide.path && wide.eta && wide.speed);
        // 820px：先隐藏路径，保留速度和剩余时间
        let mid = super::row_columns(false, 820.0);
        assert!(!mid.path && mid.eta && mid.speed);
        // 720px：再隐藏剩余时间，保留速度
        let tighter = super::row_columns(false, 720.0);
        assert!(!tighter.path && !tighter.eta && tighter.speed);
        // 640px 独立文件窗口最窄宽度：三个可选列全隐藏，仅留名称/大小/状态/按钮
        let min_win = super::row_columns(false, 640.0);
        assert!(!min_win.path && !min_win.eta && !min_win.speed);
        // dock 紧凑视图一律隐藏可选列
        let dock = super::row_columns(true, 1024.0);
        assert!(!dock.path && !dock.eta && !dock.speed);
    }

    #[test]
    fn drop_target_rows_require_utf8_and_support_directory_symlinks() {
        let make = |kind: EntryKind, target_kind: Option<TargetKind>, utf8: bool| Entry {
            name: "sub".to_owned(),
            path: "/srv/sub".to_owned(),
            kind,
            size: None,
            mtime: None,
            permissions: None,
            owner: None,
            hidden: false,
            link_target: None,
            target_kind,
            name_is_utf8: utf8,
        };
        let dir = make(EntryKind::Dir, None, true);
        let dir_link = make(EntryKind::Symlink, Some(TargetKind::Dir), true);
        let file_link = make(EntryKind::Symlink, Some(TargetKind::File), true);
        let broken_link = make(EntryKind::Symlink, None, true);
        let bad_utf8_dir = make(EntryKind::Dir, None, false);

        assert!(super::remote_row_accepts_external_drop(
            true,
            Side::Remote,
            &dir
        ));
        assert!(super::remote_row_accepts_external_drop(
            true,
            Side::Remote,
            &dir_link
        ));
        assert!(!super::remote_row_accepts_external_drop(
            true,
            Side::Local,
            &dir
        ));
        assert!(!super::remote_row_accepts_external_drop(
            true,
            Side::Remote,
            &file_link
        ));
        assert!(!super::remote_row_accepts_external_drop(
            true,
            Side::Remote,
            &broken_link
        ));
        assert!(!super::remote_row_accepts_external_drop(
            false,
            Side::Remote,
            &bad_utf8_dir
        ));
        assert!(super::pane_row_accepts_internal_drop(true, &dir_link));
        assert!(!super::pane_row_accepts_internal_drop(false, &bad_utf8_dir));
    }

    #[test]
    fn only_a_narrow_docked_view_stacks_the_transfer_row() {
        // 左侧边栏最窄 180：换三行排法，状态字不被截。
        assert!(super::queue_narrow(true, 180.0));
        assert!(super::queue_narrow(true, 299.0));
        // 右侧停靠最窄 320：排法不变。
        assert!(!super::queue_narrow(
            true,
            crate::main_window::panel_width::PANEL_MIN
        ));
        assert!(!super::queue_narrow(true, 420.0));
        // 文件标签 / 独立文件窗口不是停靠视图，再窄也不换；宽度还没量到（0）按原来的排法。
        assert!(!super::queue_narrow(false, 180.0));
        assert!(!super::queue_narrow(true, 0.0));
        // 传输行独立阈值（420）：右侧停靠 320~419 走堆叠/精简排法，420 及以上恢复单行，表头窄阈值仍留在 300。
        assert!(super::queue_row_stacked(true, 180.0));
        assert!(super::queue_row_stacked(true, 320.0));
        assert!(super::queue_row_stacked(true, 419.0));
        assert!(!super::queue_row_stacked(true, 420.0));
        assert!(!super::queue_row_stacked(false, 320.0));
        assert!(!super::queue_row_stacked(true, 0.0));
    }

    #[test]
    fn the_filter_box_gives_way_in_narrow_panes() {
        assert_eq!(super::filter_width(true, 600.0), 84.0);
        assert_eq!(super::filter_width(false, 0.0), 120.0);
        assert_eq!(super::filter_width(false, 540.0), 120.0);
        assert_eq!(super::filter_width(false, 450.0), 96.0);
        assert_eq!(super::filter_width(false, 316.0), 72.0);
        // 窄栏（独立文件窗口最窄时两栏各约 316）：过滤框收成按钮，点开或有文字时才是输入框。
        assert!(super::filter_compact(false, 316.0));
        assert!(!super::filter_compact(false, 450.0));
        assert!(!super::filter_compact(true, 316.0), "停靠面板不收");
        assert!(!super::filter_compact(false, 0.0), "还没量到按宽版");
        // 窄栏里没点开、也没在过滤时才收成按钮。
        assert!(super::toolbar_plan(false, true, 316.0, false).filter_collapsed);
        assert!(!super::toolbar_plan(false, true, 316.0, true).filter_collapsed);
        assert_eq!(super::filter_slot(false, 316.0, true), 30.0);
        assert_eq!(super::filter_slot(false, 316.0, false), 120.0);
    }

    /// 停靠面板里本地栏比远端栏多一个「关闭本地栏」按钮：1554 px 宽的窗口、面板约 650 px 时两栏各约 320，
    /// 以前面包屑分到 0（本地栏）或几乎 0（远端栏），连当前目录都看不见。
    #[test]
    fn the_breadcrumb_always_keeps_room_in_the_toolbar() {
        use super::{CRUMBS_FLOOR, MIN_CRUMBS_WIDTH, toolbar_plan};
        for dock in [true, false] {
            for is_remote in [true, false] {
                for width in (150..=1600).map(|w| w as f32) {
                    // 正在过滤的栏过滤框要留着输入，保底就行；其余情况都要给够 MIN。
                    let plan = toolbar_plan(dock, is_remote, width, false);
                    assert!(plan.crumbs >= CRUMBS_FLOOR, "{dock} {is_remote} {width}");
                    if width >= 316.0 {
                        assert!(
                            plan.crumbs >= MIN_CRUMBS_WIDTH,
                            "dock={dock} remote={is_remote} 宽 {width}：面包屑只有 {}",
                            plan.crumbs
                        );
                    }
                    let typing = toolbar_plan(dock, is_remote, width, true);
                    assert!(typing.crumbs >= CRUMBS_FLOOR);
                    assert!(!typing.filter_collapsed, "正在过滤时过滤框不收");
                }
            }
        }
    }

    #[test]
    fn the_filter_collapses_before_the_breadcrumb_disappears() {
        use super::toolbar_plan;
        // 复现的现场：停靠面板里两栏各 321 px 宽。
        let remote = toolbar_plan(true, true, 321.0, false);
        let local = toolbar_plan(true, false, 321.0, false);
        assert!(
            remote.filter_collapsed && local.filter_collapsed,
            "过滤框先收成按钮"
        );
        assert!(local.crumbs >= 80.0 && remote.crumbs >= 80.0);
        // 远端栏有「在终端中打开此目录」、本地栏有「关闭本地栏」，宽度 321 时两栏都要去掉「前进」来保面包屑。
        assert!(!local.forward && !remote.forward);
        // 宽的时候什么都不收：停靠面板整栏（上下排）、独立窗口宽栏。
        let wide = toolbar_plan(true, false, 650.0, false);
        assert!(wide.forward && !wide.filter_collapsed);
        assert_eq!(wide.filter_width, 84.0);
        let window = toolbar_plan(false, true, 700.0, false);
        assert!(window.forward && !window.filter_collapsed);
        assert_eq!(window.filter_width, 120.0);
        // 没量到宽度：按原来的宽版排，面包屑宽度是 0（整串显示）。
        let unmeasured = toolbar_plan(true, false, 0.0, false);
        assert!(unmeasured.forward && !unmeasured.filter_collapsed);
        assert_eq!(unmeasured.crumbs, 0.0);
    }

    #[test]
    fn narrow_standalone_panes_keep_their_old_layout() {
        use super::toolbar_plan;
        // 独立文件窗口最窄时两栏各约 316：不放「前进」、过滤框是按钮（0.2.14 起的行为）。
        for is_remote in [true, false] {
            let plan = toolbar_plan(false, is_remote, 316.0, false);
            assert!(!plan.forward && plan.filter_collapsed);
        }
        // 不到 400 的窄栏：正在过滤时输入框保底缩到 72 以保证面包屑不低于 80。
        assert_eq!(toolbar_plan(false, true, 390.0, true).filter_width, 72.0);
        // 宽度足够（420）时不缩过滤框。
        assert_eq!(toolbar_plan(false, true, 420.0, true).filter_width, 96.0);
    }

    #[test]
    fn file_rows_are_roomy_enough_for_14px_names() {
        // V2-U14：文件名走 Body（14px 主文字色），行高 32–34px，次要列走 Caption 但不低于 12px。
        assert!((32.0..=34.0).contains(&super::ROW_HEIGHT));
        assert_eq!(Role::Body.spec().size, 14.0);
        assert!(Role::Caption.spec().size >= 12.0);
        assert!(super::ROW_HEIGHT >= Role::Body.spec().size * Role::Body.spec().leading);
    }
}

#[cfg(test)]
mod link_badge_tests {
    // 不能 `use super::*`：gpui_kit 的通配导出里有一个叫 `test` 的宏，会盖掉 `#[test]`。
    use ::gpui::Hsla;

    use super::link_badge_colors;
    use crate::app_theme::{SKINS, Tokens, contrast};

    fn hex(color: Hsla) -> u32 {
        let rgba = ::gpui::Rgba::from(color);
        let byte = |v: f32| (v * 255.0).round() as u32;
        (byte(rgba.r) << 16) | (byte(rgba.g) << 8) | byte(rgba.b)
    }

    #[test]
    fn the_link_badge_follows_the_skin_and_broken_links_use_danger() {
        for skin in SKINS {
            let tokens = Tokens::for_skin(skin);
            let ok = link_badge_colors(false, &tokens);
            let broken = link_badge_colors(true, &tokens);
            // 跟着主题走：不再是写死的白底蓝箭头。
            assert_eq!(ok.bg, tokens.accent, "{}", skin.id);
            assert_eq!(ok.arrow, tokens.on_accent, "{}", skin.id);
            assert_eq!(broken.bg, tokens.danger, "{}", skin.id);
            assert_eq!(broken.arrow, tokens.on_danger, "{}", skin.id);
            // 断链和正常链接一眼能分开。
            assert_ne!(ok.bg, broken.bg, "{}", skin.id);
            // 箭头在自己的底上看得清（非文字图形，取 WCAG 的 3 : 1）。
            assert!(
                contrast(hex(ok.arrow), hex(ok.bg)) >= 3.0,
                "{}: 正常链接的箭头对底色不够清楚",
                skin.id
            );
            assert!(
                contrast(hex(broken.arrow), hex(broken.bg)) >= 3.0,
                "{}: 断链的箭头对底色不够清楚",
                skin.id
            );
        }
    }
}
