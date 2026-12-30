//! 用户操作：新对话、排队消息、历史面板、执行模式、确认回答和复制。
//!
//! 都是「点一下按钮」的入口，界面状态怎么变由这里决定，渲染在 `view`。

use super::*;

/// 合并「问 AI」预填提问与输入框里已有的草稿：已有内容时在其后空一行追加，不覆盖用户打了一半的字。
pub(super) fn merge_prefill_prompt(existing: &str, prompt: &str) -> String {
    if existing.trim().is_empty() {
        prompt.to_owned()
    } else {
        format!("{}\n\n{prompt}", existing.trim_end())
    }
}

/// 把新粘贴的图片追加进待发列表，最多保留 `MAX_CHAT_IMAGES` 张，返回因超限而丢弃的张数。
pub(super) fn append_pending_images_capped(
    pending: &mut Vec<crate::clipboard_image::PastedImage>,
    incoming: Vec<crate::clipboard_image::PastedImage>,
) -> usize {
    let remaining = crate::clipboard_image::MAX_CHAT_IMAGES.saturating_sub(pending.len());
    let overflow = incoming.len().saturating_sub(remaining);
    pending.extend(incoming.into_iter().take(remaining));
    overflow
}

impl AgentChatDemo {
    /// 当前模式下生效的执行模式。
    pub(super) fn current_mode(&self) -> ExecMode {
        if self.real {
            self.exec.mode
        } else {
            self.demo_mode
        }
    }

    /// 每个节拍：别的窗口 / 设置页改了执行模式，这个面板的显示跟上（只在库版本翻动时才读库）。
    /// 离线演示的模式只在内存里，不对齐。
    pub(super) fn sync_exec_mode(&mut self) -> bool {
        if !self.real {
            return false;
        }
        let Some(db) = self.db.as_ref() else {
            return false;
        };
        self.exec
            .poll(db.data_version().ok(), || load_exec_mode(db))
    }

    /// 终端右键「问 AI」：切回对话页，把预填提问合并进输入框（已有草稿时追加不覆盖）并聚焦。
    pub fn prefill_prompt(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
        self.history = HistoryPanel::Closed;
        let existing = self.input.read(cx).value().to_string();
        let merged = merge_prefill_prompt(&existing, &prompt);
        self.input
            .update(cx, |state, cx| state.set_value(merged, window, cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// AI 回复的代码块点「存为快捷命令」：通知主窗口打开新建快捷命令框并预填命令。
    pub(super) fn request_save_quick_command(&mut self, code: String, cx: &mut Context<Self>) {
        if code.trim().is_empty() {
            return;
        }
        cx.emit(AgentChatEvent::SaveQuickCommand(code));
    }

    /// 拦截 `Textarea` 的粘贴载荷（快捷键 `Ctrl+V`/`Cmd+V`/`Shift+Insert` 及右键菜单「粘贴」均走这里）：
    /// 若剪贴板是图片（或复制的图片文件）则先按剩余名额截断再收进待发附件列表（文件放后台读），
    /// 并消费本次粘贴；普通文本或空内容返回 `false` 交给输入框照常插入。
    pub(super) fn handle_clipboard_paste(
        &mut self,
        item: &::gpui::ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        let remaining = crate::clipboard_image::MAX_CHAT_IMAGES
            .saturating_sub(self.pending_images.len() + self.loading_image_slots);
        match crate::clipboard_image::inspect_clipboard_for_chat(item, remaining) {
            crate::clipboard_image::ClipboardInspect::Images { images, overflow } => {
                let extra_overflow = self.append_pending_images(images);
                if overflow + extra_overflow > 0 {
                    self.footer_error = Some(self.image_limit_message());
                } else {
                    self.footer_error = None;
                }
                cx.notify();
                true
            }
            crate::clipboard_image::ClipboardInspect::ImagePaths { paths, overflow } => {
                if paths.is_empty() {
                    if overflow > 0 {
                        self.footer_error = Some(self.image_limit_message());
                        cx.notify();
                    }
                    return true;
                }
                let reserved = paths.len();
                self.loading_image_slots += reserved;
                let conv_gen = self.conversation_gen;
                cx.spawn(async move |this, cx| {
                    let loaded = cx
                        .background_executor()
                        .spawn(async move { crate::clipboard_image::load_image_paths(&paths) })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.conversation_gen != conv_gen {
                            return;
                        }
                        this.loading_image_slots =
                            this.loading_image_slots.saturating_sub(reserved);
                        match loaded {
                            Ok(images) => {
                                let extra_overflow = this.append_pending_images(images);
                                if overflow + extra_overflow > 0 {
                                    this.footer_error = Some(this.image_limit_message());
                                } else {
                                    this.footer_error = None;
                                }
                            }
                            Err(reason) => {
                                this.footer_error = Some(reason);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                true
            }
            crate::clipboard_image::ClipboardInspect::Error(reason) => {
                self.footer_error = Some(reason);
                cx.notify();
                true
            }
            crate::clipboard_image::ClipboardInspect::Text(_)
            | crate::clipboard_image::ClipboardInspect::Empty => false,
        }
    }

    fn image_limit_message(&self) -> String {
        format!(
            "{}{}{}",
            t(ChatMsg::ImageCountLimitPrefix),
            crate::clipboard_image::MAX_CHAT_IMAGES,
            t(ChatMsg::ImageCountLimitSuffix)
        )
    }

    /// 把一批图片放进待发附件列表，超出上限的丢弃并返回丢弃数量。
    pub(super) fn append_pending_images(
        &mut self,
        images: Vec<crate::clipboard_image::PastedImage>,
    ) -> usize {
        append_pending_images_capped(&mut self.pending_images, images)
    }

    /// 移除单张待发图片。
    pub(super) fn remove_pending_image(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.pending_images.len() {
            self.pending_images.remove(index);
            cx.notify();
        }
    }

    /// 渲染输入框顶部的已粘贴图片附件标签条（没有图片、也没有在读的时返回 `None`）。
    pub(super) fn render_pending_images(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.pending_images.is_empty() && self.loading_image_slots == 0 {
            return None;
        }
        use crate::icons::Ico;
        use crate::typography::UiTextXs as _;

        let tokens = Tokens::current(cx);
        let entity = cx.entity();
        let chips: Vec<AnyElement> = self
            .pending_images
            .iter()
            .enumerate()
            .map(|(idx, img)| {
                let entity = entity.clone();
                let label = format!(
                    "{} · {}",
                    img.display_label(idx + 1),
                    crate::clipboard_image::format_image_size(img.bytes.len())
                );
                h_flex()
                    .id(("ai-pending-img", idx))
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded(::gpui::px(6.0))
                    .border_1()
                    .border_color(tokens.border)
                    .bg(tokens.surface)
                    .text_xs_ui()
                    .text_color(cx.theme().foreground)
                    .child(
                        Icon::new(Ico::FileImage)
                            .size(::gpui::px(12.0))
                            .text_color(tokens.accent),
                    )
                    .child(div().max_w(::gpui::px(180.0)).truncate().child(label))
                    .child(
                        Button::new(("ai-pending-img-rm", idx))
                            .ghost()
                            .compact()
                            .icon(Ico::X)
                            .tooltip(t(ChatMsg::RemoveImage))
                            .on_click(move |_, _window, cx| {
                                entity.update(cx, |this, cx| this.remove_pending_image(idx, cx));
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        Some(
            h_flex()
                .id("ai-pending-images")
                .w_full()
                .flex_wrap()
                .gap_1()
                .px_2()
                .pt_1p5()
                .children(chips)
                .when(self.loading_image_slots > 0, |bar| {
                    bar.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .text_xs_ui()
                            .text_color(tokens.text_muted)
                            .child(t(ChatMsg::ImagesLoading)),
                    )
                })
                .into_any_element(),
        )
    }

    /// 输入框里的字加进待发送队列（回合进行中按 Enter）。
    pub(super) fn enqueue_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if self.chat.enqueue(&text).is_none() {
            return;
        }
        self.input.update(cx, |state, cx| state.clean(window, cx));
        self.jump_to_bottom();
        cx.notify();
    }

    /// 队列删掉一条。
    pub(super) fn queue_remove(&mut self, id: u64, cx: &mut Context<Self>) {
        if self
            .queue_edit
            .as_ref()
            .is_some_and(|(edit_id, _)| *edit_id == id)
        {
            self.queue_edit = None;
        }
        if self.chat.queue.remove(id) {
            cx.notify();
        }
    }

    /// 开始编辑一条：弹出编辑框，内容是这条现在的文字。
    pub(super) fn queue_begin_edit(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self.chat.queue.text_of(id).map(str::to_owned) else {
            return;
        };
        if !self.chat.queue.begin_edit(id) {
            return;
        }
        let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 4));
        state.update(cx, |state, cx| state.set_value(text, window, cx));
        self.queue_edit = Some((id, state));
        cx.notify();
    }

    /// 保存编辑（空白 = 删除这条）。
    pub(super) fn queue_save_edit(&mut self, cx: &mut Context<Self>) {
        if let Some((id, state)) = self.queue_edit.take() {
            let text = state.read(cx).value().to_string();
            self.chat.queue.edit(id, &text);
            cx.notify();
        }
    }

    /// 不保存地放弃编辑。
    pub(super) fn queue_cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.queue_edit = None;
        self.chat.queue.cancel_edit();
        cx.notify();
    }

    /// 「打断并发送」：走现有停止链结束当前回合，旧回合收尾后立刻发队列。
    /// 会话还在后台起的时候不提供（没有回合可打断，停止只会让会话起来就被关掉）。
    pub(super) fn interrupt_and_send(&mut self, cx: &mut Context<Self>) {
        if !self.real || self.session.is_none() || !self.chat.queue_can_interrupt() {
            return;
        }
        self.stop_turn(true, cx);
        cx.notify();
    }

    /// 用户点了停止后，队列留着没发：「现在发送」。
    pub(super) fn queue_send_now(&mut self, cx: &mut Context<Self>) {
        self.chat.queue.release();
        // 正在编辑的先按已保存的内容算（放弃没存的改动），免得点了发送却什么也没发。
        if self.queue_edit.take().is_some() {
            self.chat.queue.cancel_edit();
        }
        cx.notify();
    }

    /// 回合进行中输入框的占位文字换成「Enter 加入待发送队列」，结束后换回来。返回有没有改。
    pub(super) fn sync_input_placeholder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let queueing = self.real && self.chat.is_running();
        if queueing == self.placeholder_queueing {
            return false;
        }
        self.placeholder_queueing = queueing;
        let text = if queueing {
            t(ChatMsg::InputPlaceholderRunning)
        } else {
            t(ChatMsg::InputPlaceholder)
        };
        self.input
            .update(cx, |state, cx| state.set_placeholder(text, window, cx));
        true
    }

    /// 节拍里调用：队列该发就发。发不出去（智能体不可用）放回队首并扣住。
    pub(super) fn flush_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.real {
            return false;
        }
        let Some(text) = self.chat.take_queue_to_send(Instant::now()) else {
            return false;
        };
        if self.history != HistoryPanel::Closed {
            self.close_history();
        }
        if let Some(reason) = self.blocked_reason().or_else(|| self.anchor_gate()) {
            self.chat.queue.put_back(&text);
            self.footer_error = Some(reason);
            return true;
        }
        self.send_real_with(text, false, window, cx);
        true
    }

    /// 「新对话」：关掉真实会话并清空消息；演示脚本一起取消。
    pub(super) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        self.end_current_conversation(cx);
        // 新对话不接旧会话：点过「继续」但还没发送的续接 id 一起丢掉。
        self.pending_resume = None;
        self.resume_notice = None;
        // 新对话另起一条历史：下一次发送重新分配 id，不覆盖上一个对话的文件。
        self.history_id = None;
        self.history_save = None;
        self.history_clear_epoch = history_store().current_clear_epoch();
        self.history_deleted_notice_shown = false;
        self.link_notice = None;
        self.shown_messages = MESSAGES_PER_PAGE;
        self.close_history();
        self.queue_edit = None;
        self.pending_images.clear();
        self.unsent_images.clear();
        self.loading_image_slots = 0;
        self.conversation_gen = self.conversation_gen.wrapping_add(1);
        self.chat.new_conversation();
        // 新对话回到未锁定：目标栏重新跟着当前聚焦窗格，`@` 的主机清空。
        self.reset_anchor();
        self.sync_ai_turn_count();
        self.sync_host_activity();
        self.footer_error = None;
        self.jump_to_bottom();
        cx.notify();
    }

    /// 「Markdown 示例」：追加一条静态助手消息，只走本地渲染，不碰脚本和模型。
    pub(super) fn append_markdown_sample(&mut self, cx: &mut Context<Self>) {
        self.chat
            .messages
            .push(ChatMessage::Assistant(AssistantMessage {
                text: MARKDOWN_SAMPLE.to_owned(),
                ..AssistantMessage::default()
            }));
        // 不碰 `active`：正在跑的回合继续写它自己的那条消息。
        self.jump_to_bottom();
        cx.notify();
    }

    /// 「历史」：开 / 关面板；打开时在后台刷新列表（不阻塞界面线程）。
    pub(super) fn toggle_history(&mut self, cx: &mut Context<Self>) {
        if self.history == HistoryPanel::Closed {
            self.history = HistoryPanel::List;
            self.history_armed = None;
            self.refresh_history(cx);
        } else {
            self.close_history();
        }
        cx.notify();
    }

    /// 关面板（「历史」按钮 / 关闭 / 继续之后都走这里）。
    pub(super) fn close_history(&mut self) {
        self.history = HistoryPanel::Closed;
        self.history_armed = None;
        self.history_loading = false;
        self.history_load_gen = self.history_load_gen.wrapping_add(1);
    }

    /// 在后台重新读当前智能体的历史列表；关闭面板或换了智能体后旧结果丢掉。
    pub(super) fn refresh_history(&mut self, cx: &mut Context<Self>) {
        self.history_load_gen = self.history_load_gen.wrapping_add(1);
        let load_gen = self.history_load_gen;
        let agent = self.agent;
        let data_dir = crate::settings::data_dir();
        self.history_loading = true;
        self.history_error = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    HistoryStore::new(&data_dir)
                        .list(agent.id())
                        .map_err(|err| crate::error_text::error_text(&err))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.history_load_gen != load_gen
                    || this.history != HistoryPanel::List
                    || this.agent != agent
                {
                    return;
                }
                this.history_loading = false;
                match result {
                    Ok(rows) => {
                        this.history_rows = rows;
                        this.history_error = None;
                    }
                    Err(err) => {
                        this.history_rows.clear();
                        this.history_error =
                            Some(format!("{}{err}", t(ChatMsg::ReadHistoryFailedPrefix)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 「查看」：读整条历史，只读显示在面板里。
    pub(super) fn open_history(&mut self, id: &str, cx: &mut Context<Self>) {
        self.history_armed = None;
        match load_history_record(self.agent, id) {
            Ok(record) => {
                self.history = HistoryPanel::Detail(Box::new(record));
                self.history_error = None;
                self.history_shown = MESSAGES_PER_PAGE;
                self.history_full.clear();
            }
            Err(err) => {
                self.history = HistoryPanel::List;
                self.history_error = Some(format!("{}{err}", t(ChatMsg::OpenHistoryFailedPrefix)));
            }
        }
        cx.notify();
    }

    /// 「删除」：第一下只武装确认，第二下才真删；同一时间只允许一行。
    /// 删除正在使用的对话时，先标记删除并停掉回合（不触发保存），再删文件并回到新对话。
    pub(super) fn delete_history(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.history_armed.as_deref() != Some(id) {
            self.history_armed = Some(id.to_owned());
            cx.notify();
            return;
        }
        let deleting_current = self.history_id.as_deref() == Some(id);
        let known_session_id = if deleting_current {
            self.session
                .as_ref()
                .and_then(|s| s.conversation.resume_id())
                .or_else(|| self.pending_resume.clone())
        } else {
            None
        };
        // 先在进程级登记删除，阻止停回合或在途的保存与内置助手记录把文件写回。
        history_store().mark_deleted(self.agent.id(), id, known_session_id.as_deref());
        if deleting_current && self.chat.is_running() {
            self.stop_turn_without_save(cx);
        }
        match delete_history_record(self.agent, id, known_session_id.as_deref()) {
            Ok(()) => {
                self.history_armed = None;
                self.history_error = None;
                if deleting_current {
                    self.new_conversation(cx);
                } else {
                    if matches!(&self.history, HistoryPanel::Detail(record) if record.id.as_str() == id)
                    {
                        self.history = HistoryPanel::List;
                    }
                    self.refresh_history(cx);
                }
            }
            Err(err) => {
                self.history_armed = None;
                self.history_error =
                    Some(format!("{}{err}", t(ChatMsg::DeleteHistoryFailedPrefix)));
            }
        }
        cx.notify();
    }

    /// 「取消」：撤掉删除确认。
    pub(super) fn disarm_history_delete(&mut self, cx: &mut Context<Self>) {
        if self.history_armed.take().is_some() {
            cx.notify();
        }
    }

    /// 「继续」：先结束当前对话，把那条历史的消息放回对话区、历史 id 换成它的，
    /// 记住智能体会话 id，下一次懒启动时接上（Claude Code 用 `--resume`，别的用各自的续接）。
    ///
    /// 旧版不清当前对话也不换 id，续接后的消息会连同屏幕上原来的对话一起写进**原来那条**
    /// 历史文件，把两个对话写串（审查 H4）。
    pub(super) fn continue_history(&mut self, id: &str, cx: &mut Context<Self>) {
        let record = match load_history_record(self.agent, id) {
            Ok(record) => record,
            Err(err) => {
                self.history = HistoryPanel::List;
                self.history_error = Some(format!("{}{err}", t(ChatMsg::OpenHistoryFailedPrefix)));
                cx.notify();
                return;
            }
        };
        // 先确认能续接（有智能体会话标识），再动当前对话。
        if let Err(err) = resume_session_id(&record) {
            self.footer_error = Some(err);
            cx.notify();
            return;
        }
        // 当前对话还在跑：先停掉并留一份（用旧的历史 id），再换成要继续的那条。
        if self.chat.is_running() {
            self.stop(cx);
        }
        self.end_current_conversation(cx);
        if let Err(err) = continue_conversation(
            &mut self.chat,
            &mut self.history_id,
            &mut self.pending_resume,
            &record,
        ) {
            self.footer_error = Some(err);
            cx.notify();
            return;
        }
        self.queue_edit = None;
        self.pending_images.clear();
        self.unsent_images.clear();
        self.loading_image_slots = 0;
        self.conversation_gen = self.conversation_gen.wrapping_add(1);
        self.history_save = None;
        self.history_clear_epoch = history_store().current_clear_epoch();
        self.history_deleted_notice_shown = false;
        self.link_notice = None;
        self.shown_messages = MESSAGES_PER_PAGE;
        // 回到它当初锚定的主机（旧历史没有锚定就保持未锁定）。
        self.restore_anchor(record.anchor.as_ref());
        self.sync_ai_turn_count();
        self.sync_host_activity();
        self.real = true;
        self.close_history();
        self.footer_error = None;
        self.resume_notice = Some(
            match (self.embed.is_some(), record.anchor.is_some()) {
                (false, _) => t(ChatMsg::ResumeSelected),
                (true, true) => t(ChatMsg::ResumeAnchored),
                (true, false) => t(ChatMsg::ResumeUnanchored),
            }
            .to_owned(),
        );
        self.jump_to_bottom();
        cx.notify();
    }

    /// 「真实 Claude」/「离线演示」：在两种模式之间切换。只有调试版有这个入口。
    pub(super) fn toggle_real(&mut self, cx: &mut Context<Self>) {
        if !demo_toggle_available() {
            return;
        }
        if self.real {
            // 回离线：先把真实会话关掉，别在后台留进程。
            self.end_current_conversation(cx);
            // 续接是真实模式的事：回离线之后不能再拿旧 id 起进程。
            self.pending_resume = None;
            self.resume_notice = None;
            self.chat.stop();
            self.sync_ai_turn_count();
            self.sync_host_activity();
            self.real = false;
        } else {
            self.real = true;
            self.footer_error = None;
        }
        cx.notify();
    }

    /// 点一台主机：加进目标或从目标里去掉；已有会话就马上同步给桥。
    pub(super) fn toggle_host(&mut self, id: i64, cx: &mut Context<Self>) {
        toggle_host_selection(&mut self.selected_hosts, id);
        let targets = self.selected_targets();
        if let Some(session) = self.session.as_ref() {
            session.sync_hosts(&targets);
        }
        self.sync_host_activity();
        cx.notify();
    }

    pub(super) fn cycle_model(&mut self, cx: &mut Context<Self>) {
        self.model_index = next_model_index(self.models.len(), self.model_index);
        cx.notify();
    }

    /// 当前选中的模型 id；「默认」是 `None`。
    pub(super) fn selected_model(&self) -> Option<String> {
        // 主窗口里的面板：模型和强度是两个选择，发的是它们拼出来的平铺 id。
        if let Some(embed) = &self.embed {
            return embed.model_for_send();
        }
        self.models
            .get(self.model_index)
            .and_then(|model| model.id.clone())
    }

    /// 「执行模式」下拉里选了一项。
    ///
    /// 真实模式写回设置库（工具桥每次执行前读它）；离线演示只改内存里的 `demo_mode`，
    /// 不碰设置库。切到「全部放行」要先确认：嵌入面板请主窗口弹框，独立窗口自己弹。
    pub(super) fn request_mode(&mut self, mode: ExecMode, cx: &mut Context<Self>) {
        match self.allow_all_gate.request(self.current_mode(), mode) {
            ModeSwitch::Apply => self.set_mode_explicit(mode, cx),
            ModeSwitch::Ask if self.embed.is_some() => {
                self.allow_all_gate.cancel();
                cx.emit(AgentChatEvent::ConfirmAllowAll);
            }
            ModeSwitch::Ask => cx.notify(),
        }
    }

    pub(super) fn confirm_allow_all(&mut self, cx: &mut Context<Self>) {
        if let Some(mode) = self.allow_all_gate.confirm() {
            self.set_mode_explicit(mode, cx);
        }
        cx.notify();
    }

    pub(super) fn cancel_allow_all(&mut self, cx: &mut Context<Self>) {
        self.allow_all_gate.cancel();
        cx.notify();
    }

    pub(super) fn write_mode(&self, mode: ExecMode) -> Result<(), String> {
        match &self.db {
            Some(db) => save_exec_mode(db, mode),
            None => Err(format!(
                "{}{}{}",
                t(ChatMsg::SettingsUnavailablePrefix),
                self.storage_error
                    .as_deref()
                    .unwrap_or(t(ChatMsg::SettingsOpenFailed)),
                t(ChatMsg::SettingsUnavailableModeSuffix)
            )),
        }
    }

    /// 确认/拒绝一个待确认工具；真实确认回填给宿主，演示确认推进脚本。
    pub(super) fn answer_approval(&mut self, call_id: &str, allow: bool, cx: &mut Context<Self>) {
        let changed = if let Some(id) = self.chat.real_approval(call_id) {
            let live = self
                .session
                .as_ref()
                .is_some_and(|session| session.resolve_approval(id, allow));
            self.chat.resolve_real_approval(call_id, allow, live)
        } else {
            self.chat.resolve_approval(call_id, allow)
        };
        if changed {
            self.scroll_if_following();
            cx.notify();
        }
    }

    /// 点了 Markdown 链接。所有链接 handler（渲染、原文、历史）都走这里：校验后只复制网址。
    pub(super) fn open_link(&mut self, raw: &str, cx: &mut Context<Self>) {
        let (notice, copy) = link_click_notice(raw);
        if let Some(url) = copy {
            crate::chat_copy::write(url, cx);
        }
        self.link_notice = Some(notice);
        cx.notify();
    }

    /// 复制一段文字（命令全文等）。
    pub(super) fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        crate::chat_copy::write(text, cx);
    }

    /// 消息上的「复制」按钮 / 右键菜单的「复制」：写剪贴板，并让键对上的按钮闪一下对勾。
    pub(super) fn copy_message(&mut self, key: &str, text: String, cx: &mut Context<Self>) {
        crate::chat_copy::write(text, cx);
        self.copied = Some((key.to_owned(), Instant::now()));
        cx.notify();
    }

    /// 对勾到点了就收回；返回有没有变化。
    pub(super) fn expire_copied(&mut self) -> bool {
        if self
            .copied
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= COPIED_FLASH)
        {
            self.copied = None;
            return true;
        }
        false
    }

    pub(super) fn is_copied(&self, key: &str) -> bool {
        self.copied.as_ref().is_some_and(|(k, _)| k == key)
    }
}

#[cfg(test)]
mod prefill_tests {
    use super::merge_prefill_prompt;

    #[test]
    fn prefill_prompt_appends_to_existing_draft_instead_of_overwriting() {
        assert_eq!(merge_prefill_prompt("", "prompt"), "prompt");
        assert_eq!(merge_prefill_prompt("   \n ", "prompt"), "prompt");
        assert_eq!(
            merge_prefill_prompt("帮我看看这个报错  \n", "```\nerr\n```"),
            "帮我看看这个报错\n\n```\nerr\n```"
        );
    }
}
