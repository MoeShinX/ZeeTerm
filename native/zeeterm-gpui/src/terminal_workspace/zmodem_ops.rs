//! 终端窗格的 ZMODEM（`rz` / `sz`）交互与进度浮层。
//!
//! 会话后台检测到 `ZRQINIT` / `ZRINIT` 后通过 `SessionEvent::ZmodemOffer` 通知界面：
//! - 界面打开原生目录 / 文件选择器（`cx.prompt_for_paths`）；
//! - 选好后把路径回传给当前连接代次的后端，取消则发 `CAN` 中止；
//! - 传输期间窗格内显示紧凑进度卡片，支持点击取消或按 `Esc` / `Ctrl+C` 中止，并屏蔽普通键盘输入。

use ::gpui::PathPromptOptions;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use zeeterm_core::zmodem::{ZmodemDirection, ZmodemOutcome, ZmodemProgress};

use super::*;
use crate::app_theme::Tokens;
use crate::icons::Ico;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PaneZmodem {
    Picking(ZmodemDirection),
    Transferring(ZmodemProgress),
}

#[derive(Clone, Copy, Debug)]
enum ZmodemMsg {
    ChooseSaveFolder,
    ChooseSendFiles,
    TitleReceive,
    TitleSend,
    PickingFolder,
    PickingFiles,
    CancelTransfer,
    DownloadDonePrefix,
    UploadDonePrefix,
    FilesCountPrefix,
    FilesCountMid,
    FilesCountClose,
    Cancelled,
    FailedPrefix,
}

impl Msg for ZmodemMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::ChooseSaveFolder => "选择 ZMODEM 保存目录",
            Self::ChooseSendFiles => "选择要通过 ZMODEM 发送的文件",
            Self::TitleReceive => "ZMODEM 接收",
            Self::TitleSend => "ZMODEM 发送",
            Self::PickingFolder => "等待选择保存目录…",
            Self::PickingFiles => "等待选择要发送的文件…",
            Self::CancelTransfer => "取消传输（Esc）",
            Self::DownloadDonePrefix => "ZMODEM 下载完成：",
            Self::UploadDonePrefix => "ZMODEM 上传完成：",
            Self::FilesCountPrefix => "",
            Self::FilesCountMid => " 个文件（",
            Self::FilesCountClose => "）",
            Self::Cancelled => "ZMODEM 传输已取消",
            Self::FailedPrefix => "ZMODEM 传输失败：",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::ChooseSaveFolder => "Choose ZMODEM download folder",
            Self::ChooseSendFiles => "Choose files to send via ZMODEM",
            Self::TitleReceive => "ZMODEM Receive",
            Self::TitleSend => "ZMODEM Send",
            Self::PickingFolder => "Waiting for folder selection…",
            Self::PickingFiles => "Waiting for file selection…",
            Self::CancelTransfer => "Cancel transfer (Esc)",
            Self::DownloadDonePrefix => "ZMODEM download complete: ",
            Self::UploadDonePrefix => "ZMODEM upload complete: ",
            Self::FilesCountPrefix => "",
            Self::FilesCountMid => " file(s) (",
            Self::FilesCountClose => ")",
            Self::Cancelled => "ZMODEM transfer cancelled",
            Self::FailedPrefix => "ZMODEM transfer failed: ",
        }
    }
}

pub(super) fn format_outcome_notice(outcome: &ZmodemOutcome) -> (StatusLevel, String) {
    match outcome {
        ZmodemOutcome::Succeeded {
            direction,
            files,
            bytes,
        } => {
            let prefix = match direction {
                ZmodemDirection::Receive => t(ZmodemMsg::DownloadDonePrefix),
                ZmodemDirection::Send => t(ZmodemMsg::UploadDonePrefix),
            };
            let size_text = crate::format::size(*bytes);
            let text = format!(
                "{prefix}{}{files}{}{size_text}{}",
                t(ZmodemMsg::FilesCountPrefix),
                t(ZmodemMsg::FilesCountMid),
                t(ZmodemMsg::FilesCountClose),
            );
            (StatusLevel::Info, text)
        }
        ZmodemOutcome::Cancelled { .. } => (StatusLevel::Info, t(ZmodemMsg::Cancelled).to_owned()),
        ZmodemOutcome::Failed { error, .. } => {
            let detail = crate::error_text::error_text(error);
            (
                StatusLevel::Error,
                format!("{}{}", t(ZmodemMsg::FailedPrefix), plain(&detail)),
            )
        }
    }
}

fn progress_ratio(transferred: u64, total_bytes: u64) -> f32 {
    if total_bytes == 0 {
        return 0.0;
    }
    ((transferred as f64) / (total_bytes as f64)).clamp(0.0, 1.0) as f32
}

impl TerminalWorkspace {
    /// 每个节拍处理所有窗格的 ZMODEM 传输邀请与结束提示（后台标签页同样处理）。
    pub(crate) fn flush_zmodem(&mut self, cx: &mut Context<Self>) {
        let mut offers = Vec::new();
        let mut finished = Vec::new();
        for tab in self.tabs.items_mut() {
            for pane in &mut tab.panes {
                if let Some(direction) = pane.zmodem_pending_offer.take() {
                    offers.push((pane.id, pane.generation, direction));
                }
                if let Some(outcome) = pane.zmodem_finished.take() {
                    finished.push(outcome);
                }
            }
        }

        for outcome in finished {
            let (level, text) = format_outcome_notice(&outcome);
            self.status.announce(level, text);
            cx.notify();
        }

        if offers.is_empty() {
            return;
        }

        let locked = crate::app_lock::is_locked();
        for (pane_id, generation, direction) in offers {
            if locked {
                self.cancel_pane_zmodem_for(pane_id, generation, cx);
                continue;
            }
            let receiver = match direction {
                ZmodemDirection::Receive => cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(t(ZmodemMsg::ChooseSaveFolder).into()),
                }),
                ZmodemDirection::Send => cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: true,
                    prompt: Some(t(ZmodemMsg::ChooseSendFiles).into()),
                }),
            };
            cx.spawn(async move |this, cx| {
                let picked = receiver.await.ok().and_then(Result::ok).flatten();
                let _ = this.update(cx, |this, cx| {
                    this.apply_zmodem_pick(pane_id, generation, direction, picked, cx);
                });
            })
            .detach();
        }
    }

    fn find_live_pane_mut(&mut self, pane_id: PaneId, generation: u64) -> Option<&mut Pane> {
        for tab in self.tabs.items_mut() {
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id)
                && pane.state == PaneState::Live
                && pane.generation == generation
            {
                return Some(pane);
            }
        }
        None
    }

    fn apply_zmodem_pick(
        &mut self,
        pane_id: PaneId,
        generation: u64,
        direction: ZmodemDirection,
        picked: Option<Vec<std::path::PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.find_live_pane_mut(pane_id, generation) else {
            return;
        };
        let Some(paths) = picked.filter(|list| !list.is_empty()) else {
            pane.backend.zmodem_cancel(generation);
            pane.zmodem_phase = None;
            cx.notify();
            return;
        };
        match direction {
            ZmodemDirection::Receive => {
                if let Some(dir) = paths.into_iter().next() {
                    pane.backend.zmodem_accept_receive(generation, dir);
                } else {
                    pane.backend.zmodem_cancel(generation);
                    pane.zmodem_phase = None;
                }
            }
            ZmodemDirection::Send => {
                pane.backend.zmodem_accept_send(generation, paths);
            }
        }
        cx.notify();
    }

    /// 取消指定窗格当前正在等待或进行的 ZMODEM 传输。
    pub(super) fn cancel_pane_zmodem(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        for tab in self.tabs.items_mut() {
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id) {
                let generation = pane.generation;
                if pane.state == PaneState::Live && pane.zmodem_phase.is_some() {
                    pane.backend.zmodem_cancel(generation);
                    pane.zmodem_phase = None;
                    pane.zmodem_pending_offer = None;
                    cx.notify();
                }
                return;
            }
        }
    }

    fn cancel_pane_zmodem_for(&mut self, pane_id: PaneId, generation: u64, cx: &mut Context<Self>) {
        if let Some(pane) = self.find_live_pane_mut(pane_id, generation) {
            pane.backend.zmodem_cancel(generation);
            pane.zmodem_phase = None;
            pane.zmodem_pending_offer = None;
            cx.notify();
        }
    }

    /// 聚焦窗格是否正处于 ZMODEM 传输中（用于拦截键盘输入、允许 Esc / Ctrl+C 取消）。
    pub(super) fn active_pane_zmodem_id(&self) -> Option<PaneId> {
        let pane = self.pane()?;
        pane.zmodem_phase.as_ref().map(|_| pane.id)
    }

    /// 画在窗格右上角的 ZMODEM 传输状态 / 进度卡片。
    pub(super) fn zmodem_overlay(
        &self,
        pane_index: usize,
        pane: &Pane,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let phase = pane.zmodem_phase.as_ref()?;
        let pane_id = pane.id;
        let entity = cx.entity();
        let dir = match phase {
            PaneZmodem::Picking(dir) => *dir,
            PaneZmodem::Transferring(p) => p.direction,
        };
        let (icon, title) = match dir {
            ZmodemDirection::Receive => (Ico::Download, t(ZmodemMsg::TitleReceive)),
            ZmodemDirection::Send => (Ico::Upload, t(ZmodemMsg::TitleSend)),
        };

        let body = match phase {
            PaneZmodem::Picking(dir) => div()
                .text_xs_ui()
                .text_color(tokens.text_muted)
                .child(match dir {
                    ZmodemDirection::Receive => t(ZmodemMsg::PickingFolder),
                    ZmodemDirection::Send => t(ZmodemMsg::PickingFiles),
                })
                .into_any_element(),
            PaneZmodem::Transferring(progress) => {
                let ratio = progress_ratio(progress.transferred, progress.total_bytes);
                let name_line = if progress.total_files > 1 {
                    format!(
                        "{} ({}/{})",
                        progress.file_name, progress.file_index, progress.total_files
                    )
                } else {
                    progress.file_name.clone()
                };
                let size_line = if progress.total_bytes > 0 {
                    format!(
                        "{} / {}",
                        crate::format::size(progress.transferred),
                        crate::format::size(progress.total_bytes)
                    )
                } else {
                    crate::format::size(progress.transferred)
                };
                let speed_line = crate::format::speed(progress.speed_bps as f64);

                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .text_xs_ui()
                            .text_color(tokens.text)
                            .child(name_line),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(::gpui::px(4.0))
                            .rounded_full()
                            .bg(tokens.subtle)
                            .overflow_hidden()
                            .child(div().h_full().w(::gpui::relative(ratio)).bg(tokens.accent)),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .text_xs_ui()
                            .text_color(tokens.text_muted)
                            .child(size_line)
                            .child(speed_line),
                    )
                    .into_any_element()
            }
        };

        Some(
            v_flex()
                .id(("zmodem-overlay", pane_index))
                .absolute()
                .top(::gpui::px(8.0))
                .right(::gpui::px(14.0))
                .w(::gpui::px(270.0))
                .gap_1p5()
                .p_2()
                .rounded(::gpui::px(crate::app_theme::CONTROL_RADIUS))
                .border_1()
                .border_color(tokens.border)
                .bg(tokens.surface)
                .shadow_md()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(Icon::new(icon).size_3p5().text_color(tokens.accent))
                                .child(
                                    div()
                                        .text_xs_ui()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(tokens.text)
                                        .child(title),
                                ),
                        )
                        .child(
                            Button::new(("zmodem-cancel", pane_index))
                                .ghost()
                                .compact()
                                .icon(Ico::X)
                                .tooltip(t(ZmodemMsg::CancelTransfer))
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.cancel_pane_zmodem(pane_id, cx);
                                    });
                                }),
                        ),
                )
                .child(body)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    // 不能 `use super::*`：它会带进 gpui 的 `test` 宏，盖住内置的 `#[test]`。
    use super::{format_outcome_notice, progress_ratio};
    use crate::terminal_workspace::StatusLevel;
    use zeeterm_core::zmodem::{ZmodemDirection, ZmodemError, ZmodemOutcome};

    #[test]
    fn outcome_notices_sanitize_control_chars_and_format_counts() {
        let (lvl, text) = format_outcome_notice(&ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Receive,
            files: 2,
            bytes: 2048,
        });
        assert_eq!(lvl, StatusLevel::Info);
        assert!(text.contains("2"));
        assert!(text.contains("2.0 KB"));
        assert!(!text.contains("（2.0 KB)"), "全角左括号不应配半角右括号：{text}");

        let (lvl, text) = format_outcome_notice(&ZmodemOutcome::Failed {
            direction: ZmodemDirection::Send,
            error: ZmodemError::LocalReadFailed {
                name: "bad\x1b[2Jfile".to_owned(),
                detail: "err".to_owned(),
            },
        });
        assert_eq!(lvl, StatusLevel::Error);
        assert!(!text.contains("\x1b"));
        assert!(text.contains("bad[2Jfile"));
    }

    #[test]
    fn progress_ratio_clamps_and_handles_zero_total() {
        assert_eq!(progress_ratio(0, 0), 0.0);
        assert_eq!(progress_ratio(50, 100), 0.5);
        assert_eq!(progress_ratio(200, 100), 1.0);
    }
}
