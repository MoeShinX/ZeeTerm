//! 快捷命令 JSON 导入、导出与样板对话框（U64 / issue #25）。
//!
//! 解析、校验、合并去重、替换和上限检查都在 `zeeterm_core::quick_commands`；
//! 这里负责选文件、预览、合并/替换切换（替换带二次确认）以及调用 `save_quick_commands` 落库。

use std::collections::HashSet;
use std::path::PathBuf;

use ::gpui::{AnyElement, PathPromptOptions, SharedString, px};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use zeeterm_core::quick_commands::{
    self, ParsedQuickCommands, QUICK_COMMANDS_MAX_BYTES, QuickCommandItem, QuickCommandRecord,
    QuickImportMode, QuickImportPlan, QuickJsonError,
};

use super::MainWindow;
use super::host_csv_ui::{default_export_dir, today_yyyymmdd};
use super::modal::Modal;
use super::quick_commands::QuickCommand;
use super::quick_json_text::{
    QuickJsonMsg, exported_toast, imported_toast, invalid_entry_line, limit_error_text,
    parse_error_headline, replace_confirm_warning, source_line, summary_line, unknown_color_note,
};
use super::ssh_import::{display_path, real_home};
use super::widgets::{BadgeKind, ButtonLook, badge, error_note, note, segmented, text_button};
use crate::app_theme::Tokens;
use crate::i18n::t;
use crate::typography::{Role, Typo as _};

pub(super) const DIALOG_WIDTH: f32 = 580.0;
const LIST_MAX_HEIGHT: f32 = 340.0;

pub(super) enum QuickJsonLoadProblem {
    TooLarge,
    BadUtf8,
    Unreadable(String),
    Parse(QuickJsonError),
}

pub(super) enum QuickJsonState {
    Problem(QuickJsonLoadProblem),
    Ready(Box<ParsedQuickCommands>),
}

pub struct QuickJsonImportDialog {
    pub(super) path: PathBuf,
    pub(super) home: PathBuf,
    pub(super) state: QuickJsonState,
    pub(super) mode: QuickImportMode,
    /// 替换模式的二次确认状态：切模式或换文件时自动归零。
    pub(super) replace_armed: bool,
}

fn to_records(list: &[QuickCommand]) -> Vec<QuickCommandRecord> {
    list.iter()
        .map(|cmd| QuickCommandRecord {
            id: cmd.id.clone(),
            name: cmd.name.clone(),
            command: cmd.command.clone(),
            group: cmd.group.clone(),
            enter: cmd.enter,
            color: cmd.color.clone(),
            no_suggest: cmd.no_suggest,
        })
        .collect()
}

fn from_records(list: Vec<QuickCommandRecord>) -> Vec<QuickCommand> {
    list.into_iter()
        .map(|rec| QuickCommand {
            id: rec.id,
            name: rec.name,
            command: rec.command,
            group: rec.group,
            enter: rec.enter,
            color: rec.color,
            no_suggest: rec.no_suggest,
        })
        .collect()
}

fn to_items(list: &[QuickCommand]) -> Vec<QuickCommandItem> {
    list.iter()
        .map(|cmd| QuickCommandItem {
            name: cmd.name.clone(),
            command: cmd.command.clone(),
            group: cmd.group.clone(),
            enter: cmd.enter,
            color: cmd.color.clone(),
            no_suggest: cmd.no_suggest,
        })
        .collect()
}

fn read_quick_json_utf8(path: &std::path::Path) -> Result<String, QuickJsonLoadProblem> {
    let meta =
        std::fs::metadata(path).map_err(|err| QuickJsonLoadProblem::Unreadable(err.to_string()))?;
    if meta.len() > QUICK_COMMANDS_MAX_BYTES as u64 {
        return Err(QuickJsonLoadProblem::TooLarge);
    }
    let bytes =
        std::fs::read(path).map_err(|err| QuickJsonLoadProblem::Unreadable(err.to_string()))?;
    if bytes.len() > QUICK_COMMANDS_MAX_BYTES {
        return Err(QuickJsonLoadProblem::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| QuickJsonLoadProblem::BadUtf8)
}

impl MainWindow {
    // ---- 导入入口与文件选择 ----

    pub(crate) fn open_quick_json_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        self.quick_json_browse(window, cx);
    }

    pub(super) fn quick_json_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, _window, cx| {
                    this.load_quick_json(path, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn load_quick_json(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let state = match read_quick_json_utf8(&path) {
            Ok(text) => match quick_commands::parse_quick_commands_json(&text) {
                Ok(parsed) => QuickJsonState::Ready(Box::new(parsed)),
                Err(err) => QuickJsonState::Problem(QuickJsonLoadProblem::Parse(err)),
            },
            Err(problem) => QuickJsonState::Problem(problem),
        };
        self.modal = Some(Modal::QuickJsonImport(Box::new(QuickJsonImportDialog {
            path,
            home: real_home(),
            state,
            mode: QuickImportMode::Merge,
            replace_armed: false,
        })));
        cx.notify();
    }

    pub(super) fn quick_json_set_mode(&mut self, mode: QuickImportMode, cx: &mut Context<Self>) {
        if let Some(Modal::QuickJsonImport(dialog)) = &mut self.modal
            && dialog.mode != mode
        {
            dialog.mode = mode;
            dialog.replace_armed = false;
        }
        cx.notify();
    }

    fn quick_json_plan(
        &self,
        parsed: &ParsedQuickCommands,
        mode: QuickImportMode,
    ) -> QuickImportPlan {
        let existing = to_records(&self.bar_settings().commands);
        quick_commands::plan_quick_commands_import(parsed, &existing, mode)
    }

    /// 主按钮点击：合并模式直接落库；替换模式先进入二次确认，再次点击才真正清空并替换。
    pub(crate) fn quick_json_confirm(
        &mut self,
        from_enter: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Modal::QuickJsonImport(dialog)) = &self.modal else {
            return;
        };
        let QuickJsonState::Ready(parsed) = &dialog.state else {
            return;
        };
        let mode = dialog.mode;
        let armed = dialog.replace_armed;
        let plan = self.quick_json_plan(parsed, mode);
        if plan.limit_error.is_some() {
            return;
        }
        // 合并模式没有可导入项时不写库；替换模式也不允许用 0 条静默清空（除非明确有合法条目）。
        if plan.to_import == 0 && mode == QuickImportMode::Merge {
            return;
        }
        if mode == QuickImportMode::Replace {
            if from_enter {
                // 替换有破坏性，回车不代点确认。
                return;
            }
            if !armed {
                if let Some(Modal::QuickJsonImport(dialog)) = &mut self.modal {
                    dialog.replace_armed = true;
                }
                cx.notify();
                return;
            }
        }

        let imported_count = plan.to_import;
        let next = from_records(plan.records);
        self.modal = None;
        self.save_quick_commands(&next, window, cx);
        self.focus_content(window, cx);
        self.notice(&imported_toast(mode, imported_count), window, cx);
        cx.notify();
    }

    // ---- 导出与样板 ----

    pub(crate) fn export_quick_json_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = default_export_dir();
        let suggested = format!("zeeterm-quick-commands-{}.json", today_yyyymmdd());
        let receiver = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let items = to_items(&this.bar_settings().commands);
                    let count = items.len();
                    let json = quick_commands::export_quick_commands_json(&items);
                    match std::fs::write(&path, json.as_bytes()) {
                        Ok(()) => this.notice(&exported_toast(count), window, cx),
                        Err(err) => this.notice_error(
                            &format!("{}{err}", t(QuickJsonMsg::ExportFailedPrefix)),
                            window,
                            cx,
                        ),
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn export_quick_json_template_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = default_export_dir();
        let receiver = cx.prompt_for_new_path(&dir, Some("zeeterm-quick-commands-template.json"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let json = quick_commands::quick_commands_template_json();
                    match std::fs::write(&path, json.as_bytes()) {
                        Ok(()) => this.notice(t(QuickJsonMsg::ExportTemplateDone), window, cx),
                        Err(err) => this.notice_error(
                            &format!("{}{err}", t(QuickJsonMsg::ExportFailedPrefix)),
                            window,
                            cx,
                        ),
                    }
                });
            }
        })
        .detach();
    }

    // ---- 画对话框 ----

    pub(super) fn quick_json_import_body(
        &self,
        dialog: &QuickJsonImportDialog,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        match &dialog.state {
            QuickJsonState::Ready(parsed) => {
                self.quick_json_preview(dialog, parsed, tokens, &entity)
            }
            QuickJsonState::Problem(problem) => {
                self.quick_json_problem(dialog, problem, tokens, &entity)
            }
        }
    }

    fn quick_json_problem(
        &self,
        dialog: &QuickJsonImportDialog,
        problem: &QuickJsonLoadProblem,
        tokens: &Tokens,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let shown = display_path(&dialog.path, &dialog.home);
        let headline = match problem {
            QuickJsonLoadProblem::TooLarge => t(QuickJsonMsg::ProblemTooLarge).to_owned(),
            QuickJsonLoadProblem::BadUtf8 => t(QuickJsonMsg::ProblemBadUtf8).to_owned(),
            QuickJsonLoadProblem::Unreadable(err) => {
                format!("{}{err}", t(QuickJsonMsg::ProblemUnreadablePrefix))
            }
            QuickJsonLoadProblem::Parse(err) => parse_error_headline(err),
        };
        let (cancel, browse) = (entity.clone(), entity.clone());
        v_flex()
            .gap_4()
            .child(
                div()
                    .typo(Role::GroupTitle, tokens)
                    .child(t(QuickJsonMsg::Title)),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(error_note(SharedString::from(headline), tokens.danger))
                    .child(
                        div()
                            .typo(Role::Caption, tokens)
                            .font_family(crate::fonts::mono_text_family())
                            .child(SharedString::from(shown)),
                    )
                    .child(note(t(QuickJsonMsg::ProblemHint), tokens)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(text_button(
                        "quick-json-cancel",
                        t(QuickJsonMsg::Cancel),
                        ButtonLook::Outline,
                        move |_, window, cx| {
                            cancel.update(cx, |this, cx| this.close_modal(window, cx));
                        },
                    ))
                    .child(text_button(
                        "quick-json-browse",
                        t(QuickJsonMsg::ChooseFile),
                        ButtonLook::Primary,
                        move |_, window, cx| {
                            browse.update(cx, |this, cx| this.quick_json_browse(window, cx));
                        },
                    )),
            )
            .into_any_element()
    }

    fn quick_json_preview(
        &self,
        dialog: &QuickJsonImportDialog,
        parsed: &ParsedQuickCommands,
        tokens: &Tokens,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let existing_cmds = &self.bar_settings().commands;
        let plan = self.quick_json_plan(parsed, dialog.mode);
        let existing_keys: HashSet<(&str, &str, Option<&str>)> = existing_cmds
            .iter()
            .map(|c| (c.name.as_str(), c.command.as_str(), c.group.as_deref()))
            .collect();

        let source = source_line(&display_path(&dialog.path, &dialog.home));
        let mode_picker = {
            let pick = entity.clone();
            v_flex()
                .gap_1p5()
                .child(
                    div()
                        .typo(Role::FieldLabel, tokens)
                        .child(t(QuickJsonMsg::ModeLabel)),
                )
                .child(segmented(
                    "quick-json-mode",
                    vec![
                        (
                            t(QuickJsonMsg::ModeMerge).to_owned(),
                            dialog.mode == QuickImportMode::Merge,
                            None,
                        ),
                        (
                            t(QuickJsonMsg::ModeReplace).to_owned(),
                            dialog.mode == QuickImportMode::Replace,
                            None,
                        ),
                    ],
                    move |index, _window, cx| {
                        let mode = if index == 0 {
                            QuickImportMode::Merge
                        } else {
                            QuickImportMode::Replace
                        };
                        pick.update(cx, |this, cx| this.quick_json_set_mode(mode, cx));
                    },
                ))
        };

        let header_bar = {
            let browse = entity.clone();
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .typo(Role::FieldLabel, tokens)
                        .child(SharedString::from(summary_line(&plan))),
                )
                .child(text_button(
                    "quick-json-other-file",
                    t(QuickJsonMsg::ChooseFile),
                    ButtonLook::Ghost,
                    move |_, window, cx| {
                        browse.update(cx, |this, cx| this.quick_json_browse(window, cx));
                    },
                ))
        };

        let mut list_items: Vec<AnyElement> = Vec::new();
        if parsed.valid.is_empty() && parsed.invalid.is_empty() {
            list_items.push(
                v_flex()
                    .w_full()
                    .py_6()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .typo(Role::Body, tokens)
                            .text_color(tokens.text_muted)
                            .child(t(QuickJsonMsg::EmptyTitle)),
                    )
                    .child(note(t(QuickJsonMsg::EmptyHint), tokens))
                    .into_any_element(),
            );
        }

        for (idx, entry) in parsed.valid.iter().enumerate() {
            let is_dup = dialog.mode == QuickImportMode::Merge
                && existing_keys.contains(&(
                    entry.item.name.as_str(),
                    entry.item.command.as_str(),
                    entry.item.group.as_deref(),
                ));
            let first_line = entry
                .item
                .command
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            let color_hex = entry
                .item
                .color
                .as_deref()
                .and_then(super::quick_commands::color_style)
                .map(|(_, hex)| hex);
            list_items.push(
                v_flex()
                    .id(("quick-json-row", idx))
                    .w_full()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded(px(crate::app_theme::CARD_RADIUS))
                    .border_1()
                    .border_color(tokens.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when_some(color_hex, |row, hex| {
                                row.child(
                                    div()
                                        .size(px(8.0))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(::gpui::Hsla::from(::gpui::rgba((hex << 8) | 0xFF))),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .typo(Role::ItemName, tokens)
                                    .child(SharedString::from(entry.item.name.clone())),
                            )
                            .when_some(entry.item.group.clone(), |row, group| {
                                row.child(badge(group, BadgeKind::Outline, tokens))
                            })
                            .when(entry.is_multiline, |row| {
                                row.child(badge(
                                    t(QuickJsonMsg::BadgeMultiline),
                                    BadgeKind::Neutral,
                                    tokens,
                                ))
                            })
                            .when(is_dup, |row| {
                                row.child(badge(
                                    t(QuickJsonMsg::BadgeDuplicate),
                                    BadgeKind::Outline,
                                    tokens,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .typo(Role::Caption, tokens)
                            .font_family(crate::fonts::mono_text_family())
                            .child(SharedString::from(first_line)),
                    )
                    .when_some(entry.unknown_color.as_deref(), |card, raw| {
                        card.child(
                            div()
                                .typo(Role::Caption, tokens)
                                .text_color(tokens.text_faint)
                                .child(SharedString::from(unknown_color_note(raw))),
                        )
                    })
                    .into_any_element(),
            );
        }

        if !parsed.invalid.is_empty() {
            list_items.push(
                v_flex()
                    .w_full()
                    .gap_1()
                    .pt_1()
                    .child(
                        div()
                            .typo(Role::FieldLabel, tokens)
                            .child(t(QuickJsonMsg::InvalidSectionTitle)),
                    )
                    .children(parsed.invalid.iter().map(|bad| {
                        error_note(
                            SharedString::from(invalid_entry_line(
                                bad.index,
                                bad.name_hint.as_deref(),
                                &bad.reason,
                            )),
                            tokens.danger,
                        )
                    }))
                    .into_any_element(),
            );
        }

        let blocked = plan.limit_error.is_some()
            || (dialog.mode == QuickImportMode::Merge && plan.to_import == 0);
        let (btn_label, btn_look) = match dialog.mode {
            QuickImportMode::Merge => (t(QuickJsonMsg::ImportMergeBtn), ButtonLook::Primary),
            QuickImportMode::Replace if dialog.replace_armed => {
                (t(QuickJsonMsg::ConfirmReplaceBtn), ButtonLook::Danger)
            }
            QuickImportMode::Replace => (t(QuickJsonMsg::ImportReplaceBtn), ButtonLook::Danger),
        };

        let (cancel, confirm) = (entity.clone(), entity.clone());
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .typo(Role::GroupTitle, tokens)
                            .child(t(QuickJsonMsg::Title)),
                    )
                    .child(
                        div()
                            .typo(Role::Caption, tokens)
                            .font_family(crate::fonts::mono_text_family())
                            .truncate()
                            .child(SharedString::from(source)),
                    ),
            )
            .child(mode_picker)
            .child(header_bar)
            .child(
                v_flex()
                    .id("quick-json-list")
                    .w_full()
                    .gap_2()
                    .max_h(px(LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .children(list_items),
            )
            .children(
                plan.limit_error.as_ref().map(|err| {
                    error_note(SharedString::from(limit_error_text(err)), tokens.danger)
                }),
            )
            .when(
                dialog.mode == QuickImportMode::Replace
                    && dialog.replace_armed
                    && plan.limit_error.is_none(),
                |d| {
                    d.child(error_note(
                        SharedString::from(replace_confirm_warning(
                            existing_cmds.len(),
                            plan.to_import,
                        )),
                        tokens.danger,
                    ))
                },
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(text_button(
                        "quick-json-cancel",
                        t(QuickJsonMsg::Cancel),
                        ButtonLook::Outline,
                        move |_, window, cx| {
                            cancel.update(cx, |this, cx| this.close_modal(window, cx));
                        },
                    ))
                    .child(
                        text_button(
                            "quick-json-confirm",
                            btn_label,
                            btn_look,
                            move |_, window, cx| {
                                confirm.update(cx, |this, cx| {
                                    this.quick_json_confirm(false, window, cx)
                                });
                            },
                        )
                        .disabled(blocked),
                    ),
            )
            .into_any_element()
    }
}
