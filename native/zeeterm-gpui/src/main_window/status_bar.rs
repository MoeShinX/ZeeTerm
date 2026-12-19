//! 终端页底部的状态栏：左边是当前活动会话的服务器状态（CPU / 内存 / 磁盘 / 运行时间），右边常驻
//! 快捷命令栏、撰写栏两个开关（V2-U6 从标题栏挪来；任何终端标签都有，SSH / Telnet / 串口一样）。
//!
//! 服务器状态的数据来自 `status` 的进程级 hub，和状态窗口共用同一个轮询器，所以同一台主机不会因为
//! 开了状态栏又多一条采集；Telnet / 串口、没有活动会话或设置里关掉时左边是空的，条本身照常画。
//! 网速由 hub 用前后两次 `/proc/net/dev` 的累计流量算出来，刚连上还没有第二个样本时显示「—」。

use ::gpui::{Hsla, Stateful, px};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::MainWindow;
use super::app_lock_ui::{build_lock_menu, lock_tooltip};
use super::nav::MainView;
use crate::app_theme::Tokens;
use crate::i18n::{Msg, t};
use crate::icons::Ico;
use crate::status::{Level, StatusSummary, level_of, mib_gb_label, uptime_label};
use crate::typography::{Role, Typo as _};

/// 状态栏上的文案（应用自己的话；数字和 `--` / `—` 这类占位符不在这里）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusBarMsg {
    /// 快捷命令栏开关的悬停提示。
    QuickBar,
    /// 撰写栏开关的悬停提示。
    ComposeBar,
    /// 命令建议入口的悬停提示。
    Assist,
    /// 「选择建议」入口的悬停提示。
    SelectSuggestion,
    /// 服务器状态块最右的「概览」入口。
    Overview,
    /// 运行时间前面那一段（后面跟 `uptime_label`）。
    UptimePrefix,
    /// 采集失败但还留着上一次读数：错误前面那一段。
    DisconnectedPrefix,
    /// 一次读数都还没有、采集出错。
    CollectFailedPrefix,
    /// 一次读数都还没有、还在等第一个样本。
    CollectWaiting,
}

impl Msg for StatusBarMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::QuickBar => "快捷命令栏",
            Self::ComposeBar => "撰写栏",
            Self::Assist => "命令建议",
            Self::SelectSuggestion => "选择建议（用方向键选，Tab / Enter 填入）",
            Self::Overview => "概览",
            Self::UptimePrefix => "运行 ",
            Self::DisconnectedPrefix => "已断开：",
            Self::CollectFailedPrefix => "状态采集失败：",
            Self::CollectWaiting => "状态采集等待中…",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::QuickBar => "Quick Command Bar",
            Self::ComposeBar => "Compose Bar",
            Self::Assist => "Command Suggestions",
            Self::SelectSuggestion => {
                "Select a suggestion (arrow keys to pick, Tab / Enter to fill in)"
            }
            Self::Overview => "Overview",
            Self::UptimePrefix => "Uptime ",
            Self::DisconnectedPrefix => "Disconnected: ",
            Self::CollectFailedPrefix => "Failed to collect status: ",
            Self::CollectWaiting => "Waiting for status…",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::QuickBar => "Bilah Perintah Cepat",
            Self::ComposeBar => "Bilah Tulis",
            Self::Assist => "Saran Perintah",
            Self::SelectSuggestion => {
                "Pilih saran (tombol panah untuk memilih, Tab / Enter untuk mengisi)"
            }
            Self::Overview => "Ringkasan",
            Self::UptimePrefix => "Waktu aktif ",
            Self::DisconnectedPrefix => "Terputus: ",
            Self::CollectFailedPrefix => "Gagal mengumpulkan status: ",
            Self::CollectWaiting => "Menunggu status…",
        }
    }
}

/// 数值颜色：80% 黄、95% 红，其余用次级文字色（同 0.2.14 的 `usageClass`）。
fn level_color(percent: Option<u8>, tokens: &Tokens) -> Hsla {
    match percent.map(level_of) {
        Some(Level::Critical) => tokens.danger,
        Some(Level::Warn) => tokens.caution,
        _ => tokens.text_muted,
    }
}

/// 一格宽的迷你条（0.2.14 `MiniBar`：宽 36、高 6），宽度跟着用量走。
fn mini_bar(percent: u8, tokens: &Tokens) -> impl IntoElement {
    let fill = match level_of(percent) {
        Level::Critical => tokens.danger,
        Level::Warn => tokens.dot_connecting,
        Level::Normal => tokens.text_muted,
    };
    div()
        .w(px(36.0))
        .h(px(6.0))
        .flex_none()
        .rounded_full()
        .overflow_hidden()
        .bg(tokens.subtle)
        .child(
            div()
                .h_full()
                .w(::gpui::relative(f32::from(percent.min(100)) / 100.0))
                .rounded_full()
                .bg(fill),
        )
}

/// 状态栏里的一项：图标 + 数值 + 迷你条。没有读数时数值显示 `--`。
fn metric(icon: Icon, value: String, percent: Option<u8>, tokens: &Tokens) -> impl IntoElement {
    let color = level_color(percent, tokens);
    h_flex()
        .flex_none()
        .gap_1()
        .items_center()
        .child(icon.size_3().text_color(color))
        .child(
            div()
                .font_family(crate::fonts::mono_text_family())
                .text_color(color)
                .child(value),
        )
        .children(percent.map(|p| mini_bar(p, tokens)))
}

/// 网速一项的文字：收 / 发；还没有两个样本（刚连上）显示「—」。
fn net_label(summary: &StatusSummary) -> (String, String) {
    match summary.net_rate {
        Some((rx, tx)) => (crate::format::speed(rx), crate::format::speed(tx)),
        None => ("—".to_owned(), "—".to_owned()),
    }
}

/// 命令栏 / 撰写栏开关所在的这一条要不要画开关：只在终端页、有标签、不是 SFTP / 编辑器标签时
/// （这几种情况和底部两条栏本身出现的条件一致）。欢迎页、主机页、设置页没有终端。
pub(super) fn bar_switches_visible(view: MainView, tab_count: usize, file_tab: bool) -> bool {
    view == MainView::Terminal && tab_count > 0 && !file_tab
}

/// 状态栏的高度：固定值，开关常驻时终端区域不会因为服务器状态出现 / 消失而跳动。
pub(super) const STATUS_BAR_HEIGHT: f32 = 26.0;

/// 状态栏右侧的小图标开关（开着时高亮）；`occlude` 让点它不会同时触发底下「点状态栏开概览」。
fn switch_button(
    id: &'static str,
    icon: Ico,
    tooltip: &'static str,
    on: bool,
    tokens: &Tokens,
) -> Stateful<Div> {
    let hover = tokens.hover;
    let text = tokens.text;
    div()
        .id(id)
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .flex_none()
        .rounded_full()
        .cursor_pointer()
        .text_color(if on { tokens.accent } else { tokens.text_muted })
        .when(on, |d| d.bg(tokens.accent_soft))
        .hover(move |style| style.bg(hover).text_color(text))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(Icon::new(icon).size_4())
}

impl MainWindow {
    /// 现在这一帧状态栏上有没有两个开关。
    pub(super) fn bar_switches_now(&self, cx: &App) -> bool {
        let tab_count = self.workspace.read(cx).tab_count();
        let file_tab = self.docks.active_sftp.is_some() || self.docks.active_editor.is_some();
        bar_switches_visible(self.nav.view, tab_count, file_tab)
    }

    /// 终端页底部的状态栏：左边是服务器状态（只在 SSH 连接且设置里开着时有内容），右边常驻
    /// 快捷命令栏、撰写栏两个开关。条的高度固定，所以服务器状态出现 / 消失终端区域不跳；
    /// 没有终端的页面（欢迎页、主机页、设置页）整条不画。
    pub(super) fn render_status_bar(
        &self,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let switches_on = self.bar_switches_now(cx);
        if self.status_host.is_none() && !switches_on {
            return None;
        }
        let overview_open = self.overview_open(cx) && self.status_host.is_some();
        let entity = cx.entity();
        let bar = h_flex()
            .id("status-bar")
            .h(px(STATUS_BAR_HEIGHT))
            .w_full()
            .flex_none()
            .px_3()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(tokens.divider)
            .bg(if overview_open {
                tokens.hover
            } else {
                tokens.background
            })
            .typo(Role::Caption, tokens);
        // 左边这块（服务器状态）可点：打开 / 关上服务器概览（同 0.2.14）。
        let stats_area = h_flex()
            .id("status-stats")
            .flex_1()
            .min_w_0()
            .h_full()
            // 窗口很窄时服务器状态各项放不下：裁掉，不压到右边的开关上。
            .overflow_hidden()
            .gap_3()
            .items_center()
            .when(self.status_host.is_some(), |d| {
                let entity = entity.clone();
                d.cursor_pointer().on_click(move |_, _window, cx| {
                    entity.update(cx, |this, cx| this.toggle_overview(cx));
                })
            });
        let stats_area = match self.status_host {
            Some(_) => self.fill_status_stats(stats_area, overview_open, tokens),
            None => stats_area,
        };
        let switches = switches_on.then(|| {
            let (quick_entity, compose_entity) = (entity.clone(), entity.clone());
            let (assist_entity, assist_lit) = (entity.clone(), self.assist_button_lit(cx));
            let (select_entity, select_lit) = (
                entity.clone(),
                self.workspace.read(cx).suggest_in_select_mode(),
            );
            let (history_entity, history_lit) = (entity.clone(), self.history_panel_visible());
            let (lock_entity, lock_menu_entity) = (entity.clone(), entity.clone());
            let lock_enabled = self.lock_enabled();
            let menu_tokens = *tokens;
            h_flex()
                .flex_none()
                .gap_0p5()
                .items_center()
                .child(
                    switch_button(
                        "quick-switch",
                        Ico::Command,
                        t(StatusBarMsg::QuickBar),
                        self.quick_bar_open(),
                        tokens,
                    )
                    .on_click(move |_, window, cx| {
                        quick_entity.update(cx, |this, cx| this.toggle_quick_bar(window, cx));
                    }),
                )
                .child(
                    switch_button(
                        "compose-switch",
                        Ico::SquarePen,
                        t(StatusBarMsg::ComposeBar),
                        self.compose_bar_open(),
                        tokens,
                    )
                    .on_click(move |_, window, cx| {
                        compose_entity.update(cx, |this, cx| this.toggle_compose_bar(window, cx));
                    }),
                )
                // 命令建议（P3）：点开是状态说明 + 本次启用 Bash / Zsh 集成 + 复制脚本。
                .child(
                    switch_button(
                        "assist-switch",
                        Ico::ListChecks,
                        t(StatusBarMsg::Assist),
                        assist_lit,
                        tokens,
                    )
                    .on_click(move |_, window, cx| {
                        assist_entity.update(cx, |this, cx| this.toggle_assist_dialog(window, cx));
                    }),
                )
                // 选择建议：显式进入本地选择模式（默认没有快捷键）；没有候选时点了没有反应。
                .child(
                    switch_button(
                        "assist-select-switch",
                        Ico::List,
                        t(StatusBarMsg::SelectSuggestion),
                        select_lit,
                        tokens,
                    )
                    .on_click(move |_, window, cx| {
                        select_entity.update(cx, |this, cx| this.assist_select_clicked(window, cx));
                    }),
                )
                // 命令历史（V2-U48）：开 / 关右侧侧栏里的命令历史面板，点一行把命令填回终端。
                .child(
                    switch_button(
                        "history-switch",
                        Ico::Clock,
                        Self::history_switch_tip(),
                        history_lit,
                        tokens,
                    )
                    .debug_selector(|| "history-switch".to_owned())
                    .on_click(move |_, window, cx| {
                        history_entity.update(cx, |this, cx| this.toggle_history_panel(window, cx));
                    }),
                )
                // 锁屏（V2-U26）：左键锁定（没启用时去设置里设密码），右键菜单。锁着的时候这条栏本身不画，
                // 所以这个按钮恒为不高亮。
                .child(
                    switch_button("lock-switch", Ico::Lock, lock_tooltip(), false, tokens)
                        .on_click(move |_, window, cx| {
                            lock_entity.update(cx, |this, cx| this.lock_button_clicked(window, cx));
                        })
                        .context_menu(move |menu, _window, _cx| {
                            build_lock_menu(menu, lock_enabled, &lock_menu_entity, &menu_tokens)
                        }),
                )
        });
        Some(bar.child(stats_area).children(switches))
    }

    /// 服务器状态那一块的内容：有读数时 CPU / 内存 / 磁盘 / 网速 / 运行时间，没有读数时说明原因，
    /// 最右是「概览」入口。
    fn fill_status_stats(
        &self,
        area: Stateful<Div>,
        overview_open: bool,
        tokens: &Tokens,
    ) -> Stateful<Div> {
        let status = self.status.as_ref();
        let summary: Option<&StatusSummary> = status.and_then(|s| s.summary.as_ref());
        let error = status.and_then(|s| s.error.as_deref());
        let overview_entry = h_flex()
            .flex_none()
            .gap_1()
            .items_center()
            .text_color(if overview_open {
                tokens.accent
            } else {
                tokens.text_muted
            })
            .child(Icon::new(Ico::CircleGauge).size_3())
            .child(t(StatusBarMsg::Overview));
        match summary {
            Some(s) => {
                let stats = &s.stats;
                let (rx, tx) = net_label(s);
                let mem_text = match (stats.mem_used_mib, stats.mem_total_mib) {
                    (Some(used), Some(total)) => format!(
                        "{}/{}",
                        mib_gb_label(Some(used as f64), 1),
                        mib_gb_label(Some(total as f64), 1)
                    ),
                    _ => "--".to_owned(),
                };
                let disk_text = match (stats.disk_used_mib, stats.disk_total_mib) {
                    (Some(used), Some(total)) => format!(
                        "{}/{}",
                        mib_gb_label(Some(used), 0),
                        mib_gb_label(Some(total), 0)
                    ),
                    _ => "--".to_owned(),
                };
                area.child(metric(
                    Icon::new(IconName::Cpu),
                    stats
                        .cpu_percent
                        .map_or_else(|| "--".to_owned(), |p| format!("{p}%")),
                    stats.cpu_percent,
                    tokens,
                ))
                .child(metric(
                    Icon::new(IconName::MemoryStick),
                    mem_text,
                    s.mem_percent(),
                    tokens,
                ))
                .child(metric(
                    Icon::new(IconName::HardDrive),
                    disk_text,
                    stats.disk_percent,
                    tokens,
                ))
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .items_center()
                        .child(
                            Icon::new(IconName::ArrowDown)
                                .size_3()
                                .text_color(tokens.dot_connected),
                        )
                        .child(
                            div()
                                .min_w(px(52.0))
                                .font_family(crate::fonts::mono_text_family())
                                .child(rx),
                        )
                        .child(
                            Icon::new(IconName::ArrowUp)
                                .size_3()
                                .text_color(tokens.accent),
                        )
                        .child(
                            div()
                                .min_w(px(52.0))
                                .font_family(crate::fonts::mono_text_family())
                                .child(tx),
                        ),
                )
                .when_some(stats.uptime_secs, |d, secs| {
                    d.child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .items_center()
                            .child(Icon::new(Ico::Clock).size_3())
                            .child(format!(
                                "{}{}",
                                t(StatusBarMsg::UptimePrefix),
                                uptime_label(secs)
                            )),
                    )
                })
                // 采集失败但还留着上一次的数据：标出来，别让旧数字冒充实时。
                .when_some(error, |d, error| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(tokens.danger)
                            .child(format!("{}{error}", t(StatusBarMsg::DisconnectedPrefix))),
                    )
                })
                .child(div().flex_1())
                .child(overview_entry)
            }
            None => area
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if error.is_some() {
                            tokens.danger
                        } else {
                            tokens.text_muted
                        })
                        .child(match error {
                            Some(error) => {
                                format!("{}{error}", t(StatusBarMsg::CollectFailedPrefix))
                            }
                            None => t(StatusBarMsg::CollectWaiting).to_owned(),
                        }),
                )
                .child(div().flex_1())
                .child(overview_entry),
        }
    }
}

#[cfg(test)]
mod tests {
    // 不能 `use super::*`：它会带进 gpui 的 `test` 宏，盖住内置的 `#[test]`。
    use super::{STATUS_BAR_HEIGHT, bar_switches_visible};
    use crate::main_window::nav::MainView;

    #[test]
    fn the_bar_switches_follow_the_terminal() {
        assert!(bar_switches_visible(MainView::Terminal, 1, false));
        assert!(
            bar_switches_visible(MainView::Terminal, 3, false),
            "任何终端标签都有开关，和协议、服务器状态栏设置无关"
        );
        for view in [MainView::Welcome, MainView::Vault, MainView::Settings] {
            assert!(!bar_switches_visible(view, 2, false), "{view:?} 没有终端");
        }
        assert!(!bar_switches_visible(MainView::Terminal, 0, false));
        assert!(
            !bar_switches_visible(MainView::Terminal, 2, true),
            "SFTP / 编辑器标签里不画底部两条栏，开关也不出现"
        );
    }

    #[test]
    fn the_status_bar_height_is_fixed() {
        // 栏高的上限（`bars::area_height`）按这个高度扣；改它要一起改。
        assert_eq!(STATUS_BAR_HEIGHT, 26.0);
    }

    #[test]
    fn warn_metric_uses_readable_caution_color_on_every_skin() {
        use super::level_color;
        use crate::app_theme::{SKINS, Tokens};
        for skin in SKINS {
            let tokens = Tokens::for_skin(skin);
            assert_eq!(
                level_color(Some(85), &tokens),
                tokens.caution,
                "{} 浅色/深色告警文字都应走对比度达标的 caution 色",
                skin.id
            );
            assert_eq!(level_color(Some(96), &tokens), tokens.danger);
            assert_eq!(level_color(Some(20), &tokens), tokens.text_muted);
        }
    }

    #[test]
    fn every_status_bar_message_keeps_its_chinese_and_has_english() {
        use super::StatusBarMsg;
        use crate::i18n::Msg as _;
        // 中文是原来那句，一字不改（含全角冒号、省略号、行尾空格）。
        assert_eq!(StatusBarMsg::QuickBar.zh(), "快捷命令栏");
        assert_eq!(StatusBarMsg::ComposeBar.zh(), "撰写栏");
        assert_eq!(StatusBarMsg::Overview.zh(), "概览");
        assert_eq!(StatusBarMsg::UptimePrefix.zh(), "运行 ");
        assert_eq!(StatusBarMsg::DisconnectedPrefix.zh(), "已断开：");
        assert_eq!(StatusBarMsg::CollectFailedPrefix.zh(), "状态采集失败：");
        assert_eq!(StatusBarMsg::CollectWaiting.zh(), "状态采集等待中…");
        for key in [
            StatusBarMsg::QuickBar,
            StatusBarMsg::ComposeBar,
            StatusBarMsg::Overview,
            StatusBarMsg::UptimePrefix,
            StatusBarMsg::DisconnectedPrefix,
            StatusBarMsg::CollectFailedPrefix,
            StatusBarMsg::CollectWaiting,
        ] {
            assert!(!key.en().is_empty(), "{key:?} 缺英文");
        }
    }
}
