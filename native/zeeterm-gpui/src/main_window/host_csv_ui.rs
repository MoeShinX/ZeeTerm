//! 主机 CSV 导入、导出与样板对话框（U64 / issue #25）。
//!
//! 编码识别（UTF-8 / UTF-8 BOM / GBK）在这里用 `encoding_rs` 完成，交给核心库
//! `zeeterm_core::host_csv` 的一律是 UTF-8 `&str`。界面上任何地方都不显示密码和口令原文。

use std::path::PathBuf;

use ::gpui::{AnyElement, PathPromptOptions, SharedString, px};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use zeeterm_core::host_csv::{
    self, CsvImportContext, CsvImportPlan, CsvParseError, CsvRow, CsvRowPlan, JumpTarget,
    MAX_CSV_BYTES,
};
use zeeterm_core::model::{AuthMethod, Protocol, ProxyMode};

use super::MainWindow;
use super::host_csv_text::{
    HostCsvMsg, csv_plan_note_text, exported_toast, ignored_columns_banner, imported_toast,
    line_label, parse_error_headline, row_error_text, source_line, summary,
};
use super::modal::Modal;
use super::page_logic::flatten_groups;
use super::ssh_import::{display_path, key_file_name, real_home};
use super::widgets::{BadgeKind, ButtonLook, Choice, badge, error_note, note, select, text_button};
use crate::app_theme::Tokens;
use crate::i18n::t;
use crate::typography::{Role, Typo as _};

pub(super) const DIALOG_WIDTH: f32 = 620.0;
const LIST_MAX_HEIGHT: f32 = 380.0;

/// CSV 文件原始字节解码错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CsvDecodeError {
    TooLarge,
    BadEncoding,
}

/// 按规格第 1 节把原始字节解码成 UTF-8 文本：
/// 1. 超过 1 MB 直接拒；
/// 2. 带 UTF-8 BOM：去 BOM 按 UTF-8；
/// 3. 合法 UTF-8：按 UTF-8；
/// 4. 否则按 GBK 解码（Windows 中文版 Excel 默认编码），有非法字节报错。
pub(crate) fn decode_csv_bytes(bytes: &[u8]) -> Result<String, CsvDecodeError> {
    if bytes.len() > MAX_CSV_BYTES {
        return Err(CsvDecodeError::TooLarge);
    }
    if let Some(after_bom) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(after_bom)
            .map(ToOwned::to_owned)
            .map_err(|_| CsvDecodeError::BadEncoding);
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return Ok(utf8.to_owned());
    }
    encoding_rs::GBK
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(|cow| cow.into_owned())
        .ok_or(CsvDecodeError::BadEncoding)
}

/// 今天的本地日期 `YYYYMMDD`，用于默认导出文件名。
pub(super) fn today_yyyymmdd() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    crate::sync::format_stamp(now)
        .chars()
        .take(10)
        .filter(|c| *c != '-')
        .collect()
}

pub(super) fn default_export_dir() -> PathBuf {
    let home = real_home();
    if !home.as_os_str().is_empty() {
        home
    } else {
        crate::settings::data_dir()
    }
}

pub(super) enum CsvLoadProblem {
    TooLarge,
    BadEncoding,
    Unreadable(String),
    Parse(CsvParseError),
}

pub(super) struct CsvPreview {
    pub unknown_columns: Vec<String>,
    pub rows: Vec<CsvRow>,
    pub selected: Vec<bool>,
}

pub(super) enum CsvImportState {
    Problem(CsvLoadProblem),
    Ready(Box<CsvPreview>),
}

pub struct HostCsvImportDialog {
    pub(super) path: PathBuf,
    pub(super) home: PathBuf,
    pub(super) state: CsvImportState,
    /// CSV 里没写 `Group` 或分组为空的主机放入这里。
    pub(super) fallback_group: Option<i64>,
    pub(super) error: Option<String>,
}

impl HostCsvImportDialog {
    fn selected_count(&self) -> usize {
        match &self.state {
            CsvImportState::Ready(preview) => preview
                .rows
                .iter()
                .zip(preview.selected.iter())
                .filter(|(row, on)| row.is_valid() && **on)
                .count(),
            CsvImportState::Problem(_) => 0,
        }
    }
}

fn detail_text(row: &CsvRow) -> String {
    let addr = if row.address.contains(':') {
        format!("[{}]", row.address)
    } else {
        row.address.clone()
    };
    if row.username.is_empty() {
        format!("{addr}:{}", row.port)
    } else {
        format!("{}@{addr}:{}", row.username, row.port)
    }
}

fn read_and_decode_csv(path: &std::path::Path) -> Result<String, CsvLoadProblem> {
    let meta =
        std::fs::metadata(path).map_err(|err| CsvLoadProblem::Unreadable(err.to_string()))?;
    if meta.len() > MAX_CSV_BYTES as u64 {
        return Err(CsvLoadProblem::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(|err| CsvLoadProblem::Unreadable(err.to_string()))?;
    decode_csv_bytes(&bytes).map_err(|err| match err {
        CsvDecodeError::TooLarge => CsvLoadProblem::TooLarge,
        CsvDecodeError::BadEncoding => CsvLoadProblem::BadEncoding,
    })
}

impl MainWindow {
    // ---- 导入入口与文件选择 ----

    pub(crate) fn open_host_csv_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        self.host_csv_browse(window, cx);
    }

    pub(super) fn host_csv_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                    this.load_host_csv(path, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn load_host_csv(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let fallback_group = match &self.modal {
            Some(Modal::HostCsvImport(dialog)) => dialog.fallback_group,
            _ => None,
        };
        let home = real_home();
        let state = match read_and_decode_csv(&path) {
            Ok(text) => match host_csv::parse_csv(&text) {
                Ok(parsed) => {
                    let context = CsvImportContext {
                        hosts: self.store.hosts(),
                        identities: self.store.identities(),
                        proxies: self.store.proxies(),
                        home: Some(home.as_path()),
                    };
                    let rows = host_csv::build_rows(&parsed, &context);
                    let selected = host_csv::default_selection(&rows);
                    CsvImportState::Ready(Box::new(CsvPreview {
                        unknown_columns: parsed.unknown_columns,
                        rows,
                        selected,
                    }))
                }
                Err(err) => CsvImportState::Problem(CsvLoadProblem::Parse(err)),
            },
            Err(problem) => CsvImportState::Problem(problem),
        };
        self.modal = Some(Modal::HostCsvImport(Box::new(HostCsvImportDialog {
            path,
            home,
            state,
            fallback_group,
            error: None,
        })));
        cx.notify();
    }

    // ---- 勾选与默认分组 ----

    pub(super) fn host_csv_toggle(&mut self, index: usize, value: bool, cx: &mut Context<Self>) {
        if let Some(Modal::HostCsvImport(dialog)) = &mut self.modal
            && let CsvImportState::Ready(preview) = &mut dialog.state
            && preview.rows.get(index).is_some_and(CsvRow::is_valid)
            && let Some(slot) = preview.selected.get_mut(index)
        {
            *slot = value;
            dialog.error = None;
        }
        cx.notify();
    }

    pub(super) fn host_csv_select_all(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(Modal::HostCsvImport(dialog)) = &mut self.modal
            && let CsvImportState::Ready(preview) = &mut dialog.state
        {
            for (row, slot) in preview.rows.iter().zip(preview.selected.iter_mut()) {
                *slot = value && row.is_valid();
            }
            dialog.error = None;
        }
        cx.notify();
    }

    pub(super) fn host_csv_set_group(&mut self, group: Option<i64>, cx: &mut Context<Self>) {
        if let Some(Modal::HostCsvImport(dialog)) = &mut self.modal {
            dialog.fallback_group = group;
        }
        cx.notify();
    }

    // ---- 计划与落库 ----

    fn host_csv_plan(&self, preview: &CsvPreview) -> CsvImportPlan {
        // `home` 只在生成预览行时用（展开 `KeyPath` 的 `~`），算计划用不到。
        let context = CsvImportContext {
            hosts: self.store.hosts(),
            identities: self.store.identities(),
            proxies: self.store.proxies(),
            home: None,
        };
        host_csv::plan_import(&preview.rows, &preview.selected, &context)
    }

    pub(crate) fn host_csv_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::HostCsvImport(dialog)) = &self.modal else {
            return;
        };
        let CsvImportState::Ready(preview) = &dialog.state else {
            return;
        };
        if dialog.selected_count() == 0 {
            return;
        }
        let plan = self.host_csv_plan(preview);
        let fallback_group = dialog.fallback_group;
        let result = self.store.db().and_then(|db| {
            db.import_csv_hosts(&preview.rows, &plan, fallback_group)
                .map_err(|err| crate::error_text::error_text(&err))
        });
        match result {
            Ok(outcome) => {
                self.modal = None;
                self.store.reload();
                self.focus_content(window, cx);
                self.notice(&imported_toast(outcome), window, cx);
            }
            Err(message) => {
                self.store.reload();
                if let Some(Modal::HostCsvImport(dialog)) = &mut self.modal {
                    dialog.error = Some(message);
                }
            }
        }
        cx.notify();
    }

    // ---- 导出与样板 ----

    pub(crate) fn export_hosts_csv_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = default_export_dir();
        let suggested = format!("zeeterm-hosts-{}.csv", today_yyyymmdd());
        let receiver = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let outcome = host_csv::export_hosts_csv(
                        this.store.hosts(),
                        this.store.groups(),
                        this.store.identities(),
                        this.store.proxies(),
                    );
                    match std::fs::write(&path, outcome.csv.as_bytes()) {
                        Ok(()) => this.notice(&exported_toast(&outcome), window, cx),
                        Err(err) => this.notice_error(
                            &format!("{}{err}", t(HostCsvMsg::ExportFailedPrefix)),
                            window,
                            cx,
                        ),
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn export_hosts_csv_template_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = default_export_dir();
        let receiver = cx.prompt_for_new_path(&dir, Some("zeeterm-hosts-template.csv"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let content = host_csv::hosts_csv_template();
                    match std::fs::write(&path, content.as_bytes()) {
                        Ok(()) => this.notice(t(HostCsvMsg::ExportTemplateDone), window, cx),
                        Err(err) => this.notice_error(
                            &format!("{}{err}", t(HostCsvMsg::ExportFailedPrefix)),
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

    pub(super) fn host_csv_import_body(
        &self,
        dialog: &HostCsvImportDialog,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        match &dialog.state {
            CsvImportState::Ready(preview) => {
                self.host_csv_preview(dialog, preview, tokens, &entity)
            }
            CsvImportState::Problem(problem) => {
                self.host_csv_problem(dialog, problem, tokens, &entity)
            }
        }
    }

    fn host_csv_problem(
        &self,
        dialog: &HostCsvImportDialog,
        problem: &CsvLoadProblem,
        tokens: &Tokens,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let shown = display_path(&dialog.path, &dialog.home);
        let headline = match problem {
            CsvLoadProblem::TooLarge => t(HostCsvMsg::ProblemTooLarge).to_owned(),
            CsvLoadProblem::BadEncoding => t(HostCsvMsg::ProblemBadEncoding).to_owned(),
            CsvLoadProblem::Unreadable(err) => {
                format!("{}{err}", t(HostCsvMsg::ProblemUnreadablePrefix))
            }
            CsvLoadProblem::Parse(err) => parse_error_headline(err),
        };
        let (cancel, browse) = (entity.clone(), entity.clone());
        v_flex()
            .gap_4()
            .child(
                div()
                    .typo(Role::GroupTitle, tokens)
                    .child(t(HostCsvMsg::Title)),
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
                    .child(note(t(HostCsvMsg::ProblemHint), tokens)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(text_button(
                        "host-csv-cancel",
                        t(HostCsvMsg::Cancel),
                        ButtonLook::Outline,
                        move |_, window, cx| {
                            cancel.update(cx, |this, cx| this.close_modal(window, cx));
                        },
                    ))
                    .child(text_button(
                        "host-csv-browse",
                        t(HostCsvMsg::ChooseFile),
                        ButtonLook::Primary,
                        move |_, window, cx| {
                            browse.update(cx, |this, cx| this.host_csv_browse(window, cx));
                        },
                    )),
            )
            .into_any_element()
    }

    fn host_csv_preview(
        &self,
        dialog: &HostCsvImportDialog,
        preview: &CsvPreview,
        tokens: &Tokens,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let plan = self.host_csv_plan(preview);
        let total = preview.rows.len();
        let valid_total = preview.rows.iter().filter(|r| r.is_valid()).count();
        let invalid_total = total - valid_total;
        let chosen = dialog.selected_count();
        let source = source_line(&display_path(&dialog.path, &dialog.home));

        let controls = {
            let (all, none, browse) = (entity.clone(), entity.clone(), entity.clone());
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .typo(Role::FieldLabel, tokens)
                        .child(SharedString::from(summary(total, chosen, invalid_total))),
                )
                .child(
                    text_button(
                        "host-csv-all",
                        t(HostCsvMsg::SelectAll),
                        ButtonLook::Ghost,
                        move |_, _, cx| {
                            all.update(cx, |this, cx| this.host_csv_select_all(true, cx))
                        },
                    )
                    .disabled(valid_total == 0),
                )
                .child(
                    text_button(
                        "host-csv-none",
                        t(HostCsvMsg::SelectNone),
                        ButtonLook::Ghost,
                        move |_, _, cx| {
                            none.update(cx, |this, cx| this.host_csv_select_all(false, cx))
                        },
                    )
                    .disabled(valid_total == 0),
                )
                .child(text_button(
                    "host-csv-other-file",
                    t(HostCsvMsg::ChooseFile),
                    ButtonLook::Ghost,
                    move |_, window, cx| {
                        browse.update(cx, |this, cx| this.host_csv_browse(window, cx));
                    },
                ))
        };

        let unknown_banner = (!preview.unknown_columns.is_empty()).then(|| {
            div()
                .w_full()
                .px_3()
                .py_1p5()
                .rounded(px(crate::app_theme::CARD_RADIUS - 2.0))
                .bg(tokens.subtle)
                .typo(Role::Caption, tokens)
                .child(SharedString::from(ignored_columns_banner(
                    &preview.unknown_columns,
                )))
        });

        let mut list_items: Vec<AnyElement> = Vec::new();
        if total == 0 {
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
                            .child(t(HostCsvMsg::EmptyTitle)),
                    )
                    .child(note(t(HostCsvMsg::EmptyHint), tokens))
                    .into_any_element(),
            );
        }
        for (index, row) in preview.rows.iter().enumerate() {
            let selected = row.is_valid() && preview.selected.get(index).copied().unwrap_or(false);
            list_items.push(self.host_csv_row(
                index,
                row,
                &plan.rows[index],
                &preview.rows,
                selected,
                tokens,
                entity,
            ));
        }

        // 没写 Group 或分组为空的主机才用默认分组下拉；有现有分组时显示。
        let needs_fallback_group = preview.rows.iter().any(|r| r.group_path.is_empty());
        let group_row = (needs_fallback_group && !self.store.groups().is_empty()).then(|| {
            let groups = self.store.groups();
            let mut choices = vec![Choice::new(
                t(HostCsvMsg::NoGroup),
                dialog.fallback_group.is_none(),
            )];
            let mut targets: Vec<Option<i64>> = vec![None];
            for (group, depth) in flatten_groups(groups) {
                choices.push(
                    Choice::new(group.name.clone(), dialog.fallback_group == Some(group.id))
                        .depth(depth),
                );
                targets.push(Some(group.id));
            }
            let current = dialog
                .fallback_group
                .and_then(|id| groups.iter().find(|group| group.id == id))
                .map_or_else(
                    || t(HostCsvMsg::NoGroup).to_owned(),
                    |group| group.name.clone(),
                );
            let pick_entity = entity.clone();
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .typo(Role::FieldLabel, tokens)
                        .child(t(HostCsvMsg::FallbackGroupLabel)),
                )
                .child(div().flex_1().min_w_0().child(select(
                    "host-csv-group",
                    current,
                    choices,
                    move |index: usize, _window: &mut Window, cx: &mut App| {
                        let Some(target) = targets.get(index).copied() else {
                            return;
                        };
                        pick_entity.update(cx, |this, cx| this.host_csv_set_group(target, cx));
                    },
                )))
        });

        let (cancel, confirm) = (entity.clone(), entity.clone());
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .typo(Role::GroupTitle, tokens)
                            .child(t(HostCsvMsg::Title)),
                    )
                    .child(
                        div()
                            .typo(Role::Caption, tokens)
                            .font_family(crate::fonts::mono_text_family())
                            .truncate()
                            .child(SharedString::from(source)),
                    ),
            )
            .children(unknown_banner)
            .child(controls)
            .child(
                v_flex()
                    .id("host-csv-list")
                    .w_full()
                    .gap_2()
                    .max_h(px(LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .children(list_items),
            )
            .children(group_row)
            .children(dialog.error.as_ref().map(|error| {
                error_note(
                    SharedString::from(format!("{}{error}", t(HostCsvMsg::ImportFailedPrefix))),
                    tokens.danger,
                )
            }))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(text_button(
                        "host-csv-cancel",
                        t(HostCsvMsg::Cancel),
                        ButtonLook::Outline,
                        move |_, window, cx| {
                            cancel.update(cx, |this, cx| this.close_modal(window, cx));
                        },
                    ))
                    .child(
                        text_button(
                            "host-csv-confirm",
                            t(HostCsvMsg::Import),
                            ButtonLook::Primary,
                            move |_, window, cx| {
                                confirm.update(cx, |this, cx| this.host_csv_confirm(window, cx));
                            },
                        )
                        .disabled(chosen == 0),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn host_csv_row(
        &self,
        index: usize,
        row: &CsvRow,
        plan: &CsvRowPlan,
        rows: &[CsvRow],
        selected: bool,
        tokens: &Tokens,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let valid = row.is_valid();
        let display_label = if row.label.is_empty() {
            format!("{} {}", line_label(row.line), t(HostCsvMsg::UnnamedRow))
        } else {
            row.label.clone()
        };

        let mut facts: Vec<String> = Vec::new();
        if let Some(group) = row.group_display() {
            facts.push(format!("{}{group}", t(HostCsvMsg::GroupPrefix)));
        }
        let auth_text = match row.auth_method {
            AuthMethod::Password => t(HostCsvMsg::AuthPassword).to_owned(),
            AuthMethod::Key => match &row.key_path {
                Some(path) => format!("{}{}", t(HostCsvMsg::AuthKey), key_file_name(path)),
                None => t(HostCsvMsg::AuthKey).trim_end().to_owned(),
            },
            AuthMethod::Agent => t(HostCsvMsg::AuthAgent).to_owned(),
        };
        facts.push(auth_text);

        let jump = match &plan.jump {
            JumpTarget::None => None,
            JumpTarget::Row(target) => rows.get(*target).map(|other| other.label.clone()),
            JumpTarget::Existing { name, .. } => Some(name.clone()),
        };
        if let Some(name) = jump {
            facts.push(format!("{}{name}", t(HostCsvMsg::Via)));
        } else {
            match plan.proxy_mode {
                ProxyMode::Default => {}
                ProxyMode::None => facts.push(t(HostCsvMsg::ProxyNone).to_owned()),
                ProxyMode::Custom => {
                    if let Some(proxy_id) = plan.proxy_id
                        && let Some(proxy) = self.store.proxies().iter().find(|p| p.id == proxy_id)
                    {
                        facts.push(format!("{}{}", t(HostCsvMsg::ProxyNamed), proxy.name));
                    }
                }
            }
        }

        let notes: Vec<String> = plan.notes.iter().map(csv_plan_note_text).collect();
        let errors: Vec<String> = row.errors.iter().map(row_error_text).collect();
        let toggle = entity.clone();

        v_flex()
            .id(("host-csv-row", index))
            .w_full()
            .gap_1()
            .px_3()
            .py_2()
            .rounded(px(crate::app_theme::CARD_RADIUS))
            .border_1()
            .border_color(if valid { tokens.border } else { tokens.danger })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Checkbox::new(SharedString::from(format!("host-csv-check-{index}")))
                            .checked(selected)
                            .disabled(!valid)
                            .label(SharedString::from(display_label))
                            .on_click(move |value, _, cx| {
                                let value = *value;
                                toggle
                                    .update(cx, |this, cx| this.host_csv_toggle(index, value, cx));
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typo(Role::Caption, tokens)
                            .font_family(crate::fonts::mono_text_family())
                            .child(SharedString::from(detail_text(row))),
                    )
                    .when(row.protocol != Protocol::Ssh, |line| {
                        line.child(badge(row.protocol.label(), BadgeKind::Outline, tokens))
                    })
                    .when(row.has_password(), |line| {
                        line.child(badge(
                            t(HostCsvMsg::HasPassword),
                            BadgeKind::Neutral,
                            tokens,
                        ))
                    })
                    .when(row.exists, |line| {
                        line.child(badge(t(HostCsvMsg::Exists), BadgeKind::Outline, tokens))
                    }),
            )
            .when(valid, |card| {
                card.child(
                    div()
                        .pl(px(26.0))
                        .typo(Role::Caption, tokens)
                        .child(SharedString::from(facts.join(" · "))),
                )
            })
            .children(errors.into_iter().map(|err| {
                div()
                    .pl(px(26.0))
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.danger)
                    .child(SharedString::from(err))
            }))
            .children(notes.into_iter().map(|line| {
                div()
                    .pl(px(26.0))
                    .typo(Role::Caption, tokens)
                    .text_color(tokens.text_faint)
                    .child(SharedString::from(line))
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{CsvDecodeError, decode_csv_bytes, today_yyyymmdd};
    use zeeterm_core::host_csv::MAX_CSV_BYTES;

    #[test]
    fn decodes_utf8_utf8_bom_gbk_and_rejects_invalid_bytes_and_oversized() {
        // 1. 纯 UTF-8
        let utf8 = "Label,Group,Hostname\nweb,生产/香港,192.0.2.1\n";
        assert_eq!(decode_csv_bytes(utf8.as_bytes()).unwrap(), utf8);

        // 2. 带 UTF-8 BOM：去掉 BOM
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(utf8.as_bytes());
        assert_eq!(decode_csv_bytes(&with_bom).unwrap(), utf8);

        // 3. GBK（Excel 中文版另存为 CSV 的默认编码）
        let (gbk_bytes, _, had_errors) = encoding_rs::GBK.encode(utf8);
        assert!(!had_errors);
        assert!(
            std::str::from_utf8(&gbk_bytes).is_err(),
            "GBK 含非 UTF-8 字节"
        );
        assert_eq!(decode_csv_bytes(&gbk_bytes).unwrap(), utf8);

        // 4. 乱码 / 既不是 UTF-8 也不是 GBK 的字节序列
        let garbage = [0xFFu8, 0xFE, 0x80, 0xFF, 0xC1, 0x00];
        assert_eq!(decode_csv_bytes(&garbage), Err(CsvDecodeError::BadEncoding));

        // 5. 超过 1 MB 直接拒
        let huge = vec![b'a'; MAX_CSV_BYTES + 1];
        assert_eq!(decode_csv_bytes(&huge), Err(CsvDecodeError::TooLarge));
    }

    #[test]
    fn today_yyyymmdd_has_eight_ascii_digits() {
        let date = today_yyyymmdd();
        assert_eq!(date.len(), 8, "{date}");
        assert!(date.chars().all(|c| c.is_ascii_digit()), "{date}");
    }
}
