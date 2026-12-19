//! 终端窗格的 ZMODEM（`rz` / `sz`）交互与进度浮层。
//!
//! 会话后台检测到 `ZRQINIT` / `ZRINIT` 后通过 `SessionEvent::ZmodemOffer` 通知界面：
//! - 界面绝不直接弹系统选择框，而是在窗格右上角显示提示卡片（后台标签等切到前台再提示），
//!   期间不吞终端输出、不屏蔽常规键盘输入；
//! - 只有用户主动点击卡片上的「选择目录… / 选择文件…」才通知会话接管输出并打开原生选择框；
//! - 点击「忽略」或关闭卡片不发 CAN，进入 10 秒冷却；「本会话忽略 ZMODEM」则本会话不再检测；
//! - 传输期间右上角显示进度卡片，支持点击取消或按 `Esc` / `Ctrl+C` 中止，取消后显示「正在取消…」，
//!   直到后台工作线程安全退出并发回 `Finished` 事件后才清理界面状态。

use ::gpui::PathPromptOptions;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use zeeterm_core::zmodem::{ZmodemDirection, ZmodemOutcome, ZmodemProgress};

use super::*;
use crate::app_theme::Tokens;
use crate::icons::Ico;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PaneZmodem {
    /// 远端发来邀请：右上角显示确认卡片，不自动弹框、不吞输出、不屏蔽键盘输入。
    Prompting {
        direction: ZmodemDirection,
        /// 在后台标签收到邀请时推迟显示，切到前台后立刻呈现。
        deferred: bool,
    },
    /// 用户点击「选择…」后原生选择框打开中（已接管输出并屏蔽常规键盘输入）。
    Picking(ZmodemDirection),
    /// 传输进行中。
    Transferring(ZmodemProgress),
    /// 已发出取消请求，等待工作线程安全退出并收到 `Finished` 后再清状态。
    Cancelling(ZmodemDirection),
}

impl PaneZmodem {
    /// 是否已接管终端输出与常规键盘输入（卡片未确认前不接管）。
    pub(super) fn is_capturing(&self) -> bool {
        matches!(
            self,
            Self::Picking(_) | Self::Transferring(_) | Self::Cancelling(_)
        )
    }

    /// 浮层当前是否应绘制在窗格右上角（后台推迟中的卡片先不画）。
    pub(super) fn is_visible(&self) -> bool {
        !matches!(self, Self::Prompting { deferred: true, .. })
    }

    /// 聚焦窗格按 Esc / Ctrl+C 时是否应作为 ZMODEM 取消处理。
    pub(super) fn captures_cancel_key(&self) -> bool {
        matches!(self, Self::Picking(_) | Self::Transferring(_))
    }

    pub(super) fn direction(&self) -> ZmodemDirection {
        match self {
            Self::Prompting { direction, .. }
            | Self::Picking(direction)
            | Self::Cancelling(direction) => *direction,
            Self::Transferring(progress) => progress.direction,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ZmodemMsg {
    ChooseSaveFolder,
    ChooseSendFiles,
    OfferTitleReceive,
    OfferTitleSend,
    OfferHintCtrlC,
    ChooseFolderBtn,
    ChooseFilesBtn,
    IgnoreBtn,
    IgnoreForSessionBtn,
    DismissOfferTooltip,
    TitleReceive,
    TitleSend,
    PickingFolder,
    PickingFiles,
    CancellingTransfer,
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
            Self::OfferTitleReceive => "远端请求发送文件",
            Self::OfferTitleSend => "远端请求接收文件",
            Self::OfferHintCtrlC => "如果远端卡住，按 Ctrl+C 退出",
            Self::ChooseFolderBtn => "选择目录…",
            Self::ChooseFilesBtn => "选择文件…",
            Self::IgnoreBtn => "忽略",
            Self::IgnoreForSessionBtn => "本会话忽略 ZMODEM",
            Self::DismissOfferTooltip => "忽略本次请求",
            Self::TitleReceive => "ZMODEM 接收",
            Self::TitleSend => "ZMODEM 发送",
            Self::PickingFolder => "等待选择保存目录…",
            Self::PickingFiles => "等待选择要发送的文件…",
            Self::CancellingTransfer => "正在取消传输…",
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
            Self::OfferTitleReceive => "Remote wants to send files",
            Self::OfferTitleSend => "Remote is ready to receive files",
            Self::OfferHintCtrlC => "If remote is stuck, press Ctrl+C to exit",
            Self::ChooseFolderBtn => "Choose folder…",
            Self::ChooseFilesBtn => "Choose files…",
            Self::IgnoreBtn => "Ignore",
            Self::IgnoreForSessionBtn => "Ignore ZMODEM for this session",
            Self::DismissOfferTooltip => "Ignore this request",
            Self::TitleReceive => "ZMODEM Receive",
            Self::TitleSend => "ZMODEM Send",
            Self::PickingFolder => "Waiting for folder selection…",
            Self::PickingFiles => "Waiting for file selection…",
            Self::CancellingTransfer => "Cancelling transfer…",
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

    fn id(&self) -> &'static str {
        match self {
            Self::ChooseSaveFolder => "Pilih folder unduh ZMODEM",
            Self::ChooseSendFiles => "Pilih berkas untuk dikirim via ZMODEM",
            Self::OfferTitleReceive => "Remote ingin mengirim berkas",
            Self::OfferTitleSend => "Remote siap menerima berkas",
            Self::OfferHintCtrlC => "Bila remote macet, tekan Ctrl+C untuk keluar",
            Self::ChooseFolderBtn => "Pilih folder…",
            Self::ChooseFilesBtn => "Pilih berkas…",
            Self::IgnoreBtn => "Abaikan",
            Self::IgnoreForSessionBtn => "Abaikan ZMODEM untuk sesi ini",
            Self::DismissOfferTooltip => "Abaikan permintaan ini",
            Self::TitleReceive => "ZMODEM Terima",
            Self::TitleSend => "ZMODEM Kirim",
            Self::PickingFolder => "Menunggu pemilihan folder…",
            Self::PickingFiles => "Menunggu pemilihan berkas…",
            Self::CancellingTransfer => "Membatalkan transfer…",
            Self::CancelTransfer => "Batalkan transfer (Esc)",
            Self::DownloadDonePrefix => "Unduhan ZMODEM selesai: ",
            Self::UploadDonePrefix => "Unggahan ZMODEM selesai: ",
            Self::FilesCountPrefix => "",
            Self::FilesCountMid => " berkas (",
            Self::FilesCountClose => ")",
            Self::Cancelled => "Transfer ZMODEM dibatalkan",
            Self::FailedPrefix => "Transfer ZMODEM gagal: ",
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
    /// 每个节拍处理所有窗格的 ZMODEM 邀请卡片、后台标签切到前台后的延迟提示，以及结束通知。
    /// 绝不在此自动弹出原生系统选择框：必须等用户在窗格内卡片上点击「选择…」。
    pub(crate) fn flush_zmodem(&mut self, cx: &mut Context<Self>) {
        let active_tab = self.tabs.active_index();
        let locked = crate::app_lock::is_locked();
        let mut finished = Vec::new();
        let mut changed = false;

        for (tab_idx, tab) in self.tabs.items_mut().iter_mut().enumerate() {
            let is_active_tab = active_tab == Some(tab_idx);
            for pane in &mut tab.panes {
                if let Some(direction) = pane.zmodem_pending_offer.take() {
                    if locked {
                        pane.backend.zmodem_dismiss(pane.generation);
                    } else {
                        pane.zmodem_phase = Some(PaneZmodem::Prompting {
                            direction,
                            deferred: !is_active_tab,
                        });
                        changed = true;
                    }
                } else if is_active_tab
                    && let Some(PaneZmodem::Prompting { deferred, .. }) = pane.zmodem_phase.as_mut()
                    && *deferred
                {
                    // 后台标签切到前台后立刻显示之前推迟的提示卡片。
                    *deferred = false;
                    changed = true;
                }
                if let Some(outcome) = pane.zmodem_finished.take() {
                    finished.push(outcome);
                }
            }
        }

        for outcome in finished {
            let (level, text) = format_outcome_notice(&outcome);
            self.status.announce(level, text);
            changed = true;
        }

        if changed {
            cx.notify();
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

    /// 用户点击卡片上的「选择目录… / 选择文件…」后才通知会话接管输出并打开系统选择框。
    fn start_zmodem_picker(
        &mut self,
        pane_id: PaneId,
        generation: u64,
        direction: ZmodemDirection,
        cx: &mut Context<Self>,
    ) {
        if crate::app_lock::is_locked() {
            return;
        }
        let Some(pane) = self.find_live_pane_mut(pane_id, generation) else {
            return;
        };
        if !matches!(
            pane.zmodem_phase,
            Some(PaneZmodem::Prompting { direction: cur, .. }) if cur == direction
        ) {
            return;
        }
        pane.backend.zmodem_begin_picker(generation);
        pane.zmodem_phase = Some(PaneZmodem::Picking(direction));
        cx.notify();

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
        if !matches!(pane.zmodem_phase, Some(PaneZmodem::Picking(cur)) if cur == direction) {
            return;
        }
        let Some(paths) = picked.filter(|list| !list.is_empty()) else {
            // 已经进入选择框并接管了输出：发取消（会话层归还缓冲并发正规 CAN），等 Finished 后再清状态。
            pane.backend.zmodem_cancel(generation);
            pane.zmodem_phase = Some(PaneZmodem::Cancelling(direction));
            cx.notify();
            return;
        };
        match direction {
            ZmodemDirection::Receive => {
                if let Some(dir) = paths.into_iter().next() {
                    pane.backend.zmodem_accept_receive(generation, dir);
                } else {
                    pane.backend.zmodem_cancel(generation);
                    pane.zmodem_phase = Some(PaneZmodem::Cancelling(direction));
                }
            }
            ZmodemDirection::Send => {
                pane.backend.zmodem_accept_send(generation, paths);
            }
        }
        cx.notify();
    }

    /// 忽略当前 ZMODEM 提示卡片（不发 CAN，进入 10 秒冷却）。
    fn dismiss_pane_zmodem(&mut self, pane_id: PaneId, generation: u64, cx: &mut Context<Self>) {
        if let Some(pane) = self.find_live_pane_mut(pane_id, generation) {
            pane.backend.zmodem_dismiss(generation);
            pane.zmodem_pending_offer = None;
            if matches!(pane.zmodem_phase, Some(PaneZmodem::Prompting { .. })) {
                pane.zmodem_phase = None;
            }
            cx.notify();
        }
    }

    /// 本会话忽略 ZMODEM（后续输出全部原样显示，不再触发检测）。
    fn disable_pane_zmodem(&mut self, pane_id: PaneId, generation: u64, cx: &mut Context<Self>) {
        if let Some(pane) = self.find_live_pane_mut(pane_id, generation) {
            pane.backend.zmodem_disable_session(generation);
            pane.zmodem_pending_offer = None;
            match &pane.zmodem_phase {
                Some(PaneZmodem::Prompting { .. }) => {
                    pane.zmodem_phase = None;
                }
                Some(phase) => {
                    pane.zmodem_phase = Some(PaneZmodem::Cancelling(phase.direction()));
                }
                None => {}
            }
            cx.notify();
        }
    }

    /// 取消指定窗格当前正在等待选择或进行的 ZMODEM 传输。
    /// 传输进行中时只切到 `Cancelling`，等后台线程真正退出发回 `Finished` 后再清界面状态。
    pub(super) fn cancel_pane_zmodem(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        for tab in self.tabs.items_mut() {
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == pane_id) {
                let generation = pane.generation;
                if pane.state == PaneState::Live
                    && let Some(phase) = pane.zmodem_phase.as_ref()
                {
                    match phase {
                        PaneZmodem::Prompting { .. } => {
                            pane.backend.zmodem_dismiss(generation);
                            pane.zmodem_phase = None;
                            pane.zmodem_pending_offer = None;
                        }
                        PaneZmodem::Picking(dir)
                        | PaneZmodem::Transferring(ZmodemProgress { direction: dir, .. }) => {
                            let dir = *dir;
                            pane.backend.zmodem_cancel(generation);
                            pane.zmodem_phase = Some(PaneZmodem::Cancelling(dir));
                        }
                        PaneZmodem::Cancelling(_) => {}
                    }
                    cx.notify();
                }
                return;
            }
        }
    }

    /// 聚焦窗格是否正处于已接管的 ZMODEM 状态（用于拦截键盘输入、允许 Esc / Ctrl+C 取消）。
    /// 卡片等待确认期间不拦截键盘输入，方便用户正常打字或按 Ctrl+C。
    pub(super) fn active_pane_zmodem_id(&self) -> Option<PaneId> {
        let pane = self.pane()?;
        pane.zmodem_phase
            .as_ref()
            .filter(|p| p.captures_cancel_key())
            .map(|_| pane.id)
    }

    /// 画在窗格右上角的 ZMODEM 提示卡片 / 传输进度卡片。
    pub(super) fn zmodem_overlay(
        &self,
        pane_index: usize,
        pane: &Pane,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let phase = pane.zmodem_phase.as_ref()?;
        if !phase.is_visible() {
            return None;
        }
        let pane_id = pane.id;
        let generation = pane.generation;
        let entity = cx.entity();
        let dir = phase.direction();
        let icon = match dir {
            ZmodemDirection::Receive => Ico::Download,
            ZmodemDirection::Send => Ico::Upload,
        };
        let (title, is_prompt, width) = match phase {
            PaneZmodem::Prompting { .. } => (
                match dir {
                    ZmodemDirection::Receive => t(ZmodemMsg::OfferTitleReceive),
                    ZmodemDirection::Send => t(ZmodemMsg::OfferTitleSend),
                },
                true,
                ::gpui::px(300.0),
            ),
            _ => (
                match dir {
                    ZmodemDirection::Receive => t(ZmodemMsg::TitleReceive),
                    ZmodemDirection::Send => t(ZmodemMsg::TitleSend),
                },
                false,
                ::gpui::px(270.0),
            ),
        };

        let close_btn = if is_prompt {
            let entity = entity.clone();
            Some(
                Button::new(("zmodem-dismiss-x", pane_index))
                    .ghost()
                    .compact()
                    .icon(Ico::X)
                    .tooltip(t(ZmodemMsg::DismissOfferTooltip))
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| {
                            this.dismiss_pane_zmodem(pane_id, generation, cx);
                        });
                    }),
            )
        } else if !matches!(phase, PaneZmodem::Cancelling(_)) {
            let entity = entity.clone();
            Some(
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
            )
        } else {
            None
        };

        let body = match phase {
            PaneZmodem::Prompting { direction, .. } => {
                let direction = *direction;
                let choose_label = match direction {
                    ZmodemDirection::Receive => t(ZmodemMsg::ChooseFolderBtn),
                    ZmodemDirection::Send => t(ZmodemMsg::ChooseFilesBtn),
                };
                let choose_entity = entity.clone();
                let dismiss_entity = entity.clone();
                let disable_entity = entity;
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs_ui()
                            .text_color(tokens.text_muted)
                            .child(t(ZmodemMsg::OfferHintCtrlC)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new(("zmodem-choose", pane_index))
                                    .primary()
                                    .compact()
                                    .label(choose_label)
                                    .on_click(move |_, _, cx| {
                                        choose_entity.update(cx, |this, cx| {
                                            this.start_zmodem_picker(
                                                pane_id, generation, direction, cx,
                                            );
                                        });
                                    }),
                            )
                            .child(
                                Button::new(("zmodem-ignore", pane_index))
                                    .outline()
                                    .compact()
                                    .label(t(ZmodemMsg::IgnoreBtn))
                                    .on_click(move |_, _, cx| {
                                        dismiss_entity.update(cx, |this, cx| {
                                            this.dismiss_pane_zmodem(pane_id, generation, cx);
                                        });
                                    }),
                            ),
                    )
                    .child(
                        h_flex().items_center().child(
                            Button::new(("zmodem-disable-session", pane_index))
                                .ghost()
                                .compact()
                                .label(t(ZmodemMsg::IgnoreForSessionBtn))
                                .on_click(move |_, _, cx| {
                                    disable_entity.update(cx, |this, cx| {
                                        this.disable_pane_zmodem(pane_id, generation, cx);
                                    });
                                }),
                        ),
                    )
                    .into_any_element()
            }
            PaneZmodem::Picking(dir) => div()
                .text_xs_ui()
                .text_color(tokens.text_muted)
                .child(match dir {
                    ZmodemDirection::Receive => t(ZmodemMsg::PickingFolder),
                    ZmodemDirection::Send => t(ZmodemMsg::PickingFiles),
                })
                .into_any_element(),
            PaneZmodem::Cancelling(_) => div()
                .text_xs_ui()
                .text_color(tokens.text_muted)
                .child(t(ZmodemMsg::CancellingTransfer))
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
                .w(width)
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
                        .children(close_btn),
                )
                .child(body)
                .into_any_element(),
        )
    }

    /// 调试构建截图用：在本地演示标签里切换 ZMODEM 浮层状态（release 不编进去）。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_u74_zmodem(
        &mut self,
        stage: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match stage {
            "open" => {
                let pane = Pane::new(
                    Size {
                        cols: 100,
                        rows: 30,
                    },
                    self.settings.scrollback,
                    next_generation(),
                );
                let index = self.tabs.push(Tab::new("demo-shell".to_owned(), pane));
                self.tabs.select(index);
                if let Some(pane) = self.pane_mut() {
                    pane.driver
                        .pump_mut()
                        .feed_local(b"demo@host:~$ sz release-notes.tar.gz checksums.sha256\r\n");
                    pane.refresh();
                }
            }
            "prompt_recv" => {
                let pane = self.pane_mut().ok_or("当前没有活动终端窗格")?;
                pane.zmodem_phase = Some(PaneZmodem::Prompting {
                    direction: ZmodemDirection::Receive,
                    deferred: false,
                });
            }
            "progress" => {
                let pane = self.pane_mut().ok_or("当前没有活动终端窗格")?;
                pane.zmodem_phase = Some(PaneZmodem::Transferring(ZmodemProgress {
                    direction: ZmodemDirection::Receive,
                    file_name: "release-notes.tar.gz".to_owned(),
                    file_index: 1,
                    total_files: 2,
                    transferred: 3_670_016,
                    total_bytes: 5_242_880,
                    speed_bps: 1_843_200,
                }));
            }
            "done" => {
                let pane = self.pane_mut().ok_or("当前没有活动终端窗格")?;
                pane.zmodem_phase = None;
                pane.driver
                    .pump_mut()
                    .feed_local(b"Transfer complete.\r\ndemo@host:~$ ");
                pane.refresh();
                let (level, text) = format_outcome_notice(&ZmodemOutcome::Succeeded {
                    direction: ZmodemDirection::Receive,
                    files: 2,
                    bytes: 5_242_880,
                });
                self.status.announce(level, text);
            }
            other => return Err(format!("未知的 u74_zmodem 阶段：{other}")),
        }
        cx.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    // 不能 `use super::*`：它会带进 gpui 的 `test` 宏，盖住内置的 `#[test]`。
    use super::{PaneZmodem, format_outcome_notice, progress_ratio};
    use crate::terminal_workspace::StatusLevel;
    use zeeterm_core::zmodem::{ZmodemDirection, ZmodemError, ZmodemOutcome, ZmodemProgress};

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
        assert!(
            !text.contains("（2.0 KB)"),
            "全角左括号不应配半角右括号：{text}"
        );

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

    #[test]
    fn prompting_does_not_capture_input_and_background_prompt_stays_hidden() {
        let bg = PaneZmodem::Prompting {
            direction: ZmodemDirection::Receive,
            deferred: true,
        };
        assert!(!bg.is_capturing());
        assert!(!bg.is_visible());
        assert!(!bg.captures_cancel_key());

        let fg = PaneZmodem::Prompting {
            direction: ZmodemDirection::Receive,
            deferred: false,
        };
        assert!(!fg.is_capturing());
        assert!(fg.is_visible());
        assert!(!fg.captures_cancel_key());

        let picking = PaneZmodem::Picking(ZmodemDirection::Send);
        assert!(picking.is_capturing());
        assert!(picking.captures_cancel_key());

        let transferring = PaneZmodem::Transferring(ZmodemProgress {
            direction: ZmodemDirection::Receive,
            file_name: "demo.bin".to_owned(),
            file_index: 1,
            total_files: 1,
            transferred: 512,
            total_bytes: 1024,
            speed_bps: 1024,
        });
        assert!(transferring.is_capturing());
        assert!(transferring.captures_cancel_key());

        let cancelling = PaneZmodem::Cancelling(ZmodemDirection::Receive);
        assert!(cancelling.is_capturing());
        assert!(!cancelling.captures_cancel_key());
    }
}
