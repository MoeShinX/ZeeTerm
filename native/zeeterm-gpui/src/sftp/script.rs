//! 调试驱动（`ZEETERM_MAIN_SCRIPT` 的 `act:sftp_ui:...`）用的入口：按名字选中、按动作名触发菜单项、
//! 操作对话框、检查结果。它们调的是和菜单 / 对话框按钮同一批方法，所以验收脚本走的是真实的动作路径；
//! 真实鼠标和键盘事件另用 `click:` / `key:` 步骤。
//!
//! 返回 `Ok(true)` = 做完了 / 检查通过，`Ok(false)` = 还没到（驱动稍后再问一次），`Err` = 失败。

// 本文件的入口（script_ui / script_rows 等）只在 debug 构建（见各自的 cfg），这里连
// 只被它们用到的 import 一起门掉。
#[cfg(debug_assertions)]
use ::gpui::Window;
#[cfg(debug_assertions)]
use gpui_kit::*;
#[cfg(debug_assertions)]
use zeeterm_core::sftp::archive::ConflictPolicy;

use super::SftpDemo;
#[cfg(debug_assertions)]
use super::dialogs::{Dialog, NameKind};
#[cfg(debug_assertions)]
use super::menu::{MenuAction, MenuNode, Side, build_menu};
#[cfg(debug_assertions)]
use super::model::SortKey;
#[cfg(debug_assertions)]
use super::move_to::Choice;
#[cfg(debug_assertions)]
use super::props;
#[cfg(debug_assertions)]
use super::props::{CalcPhase, PermBit, aggregate};

#[cfg(debug_assertions)]
fn side_of(raw: &str) -> Result<Side, String> {
    match raw {
        "remote" => Ok(Side::Remote),
        "local" => Ok(Side::Local),
        other => Err(format!("栏只能是 remote 或 local，不是 {other:?}")),
    }
}

#[cfg(debug_assertions)]
fn action_of(raw: &str) -> Result<MenuAction, String> {
    Ok(match raw {
        "open" => MenuAction::Open,
        "edit" => MenuAction::EditBuiltin,
        "transfer" => MenuAction::Transfer,
        "transfer_to_right" => MenuAction::TransferToRight,
        "transfer_to_left" => MenuAction::TransferToLeft,
        "direct_to_right" => MenuAction::DirectTransferToRight,
        "direct_to_left" => MenuAction::DirectTransferToLeft,
        "download_to" => MenuAction::DownloadTo,
        "copy" => MenuAction::Copy,
        "paste" => MenuAction::Paste,
        "direct_paste" => MenuAction::DirectPaste,
        "copy_path" => MenuAction::CopyPath,
        "rename" => MenuAction::Rename,
        "move" => MenuAction::MoveTo,
        "delete" => MenuAction::Delete,
        "mkdir" => MenuAction::Mkdir,
        "create" => MenuAction::Create,
        "upload_files" => MenuAction::UploadFiles,
        "upload_folders" => MenuAction::UploadFolders,
        "perms" => MenuAction::Permissions,
        "refresh" => MenuAction::Refresh,
        "reconnect" => MenuAction::Reconnect,
        "props" => MenuAction::Properties,
        "tgz" => MenuAction::CompressTarGz,
        "zip" => MenuAction::CompressZip,
        "extract_folder" => MenuAction::ExtractFolder,
        "extract_here" => MenuAction::ExtractHere,
        other => return Err(format!("不认识的菜单动作 {other:?}")),
    })
}

#[cfg(debug_assertions)]
fn bit_of(raw: &str) -> Result<PermBit, String> {
    Ok(match raw {
        "ur" => PermBit::OwnerRead,
        "uw" => PermBit::OwnerWrite,
        "ux" => PermBit::OwnerExecute,
        "gr" => PermBit::GroupRead,
        "gw" => PermBit::GroupWrite,
        "gx" => PermBit::GroupExecute,
        "or" => PermBit::OthersRead,
        "ow" => PermBit::OthersWrite,
        "ox" => PermBit::OthersExecute,
        other => return Err(format!("不认识的权限位 {other:?}")),
    })
}

#[cfg(debug_assertions)]
fn names(raw: &str) -> Vec<&str> {
    raw.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect()
}

impl SftpDemo {
    #[cfg(debug_assertions)]
    fn script_rows(&self, side: Side) -> Vec<String> {
        self.pane(side)
            .rows
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    #[cfg(debug_assertions)]
    fn dialog_kind(&self) -> &'static str {
        match &self.dialog {
            None => "none",
            Some(Dialog::Name(_)) => "name",
            Some(Dialog::Delete(_)) => "delete",
            Some(Dialog::Permissions(_)) => "perm",
            Some(Dialog::Properties(_)) => "props",
            Some(Dialog::DownloadTo(_)) => "download",
            Some(Dialog::ExtractConflict(_)) => "extract",
            Some(Dialog::OverwriteRename(_)) => "overwrite",
            Some(Dialog::MoveTo(_)) => "move",
            Some(Dialog::MoveConflict(_)) => "move_conflict",
            Some(Dialog::MoveSummary(_)) => "move_summary",
            Some(Dialog::DirectUnavailable(_)) => "direct_unavailable",
            Some(Dialog::DirectAbandon(_)) => "direct_abandon",
        }
    }

    /// 驱动脚本的统一入口，见文件头。
    #[cfg(debug_assertions)]
    pub fn script_ui(
        &mut self,
        command: &str,
        args: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let arg = |index: usize| args.get(index).copied().unwrap_or("");
        let rest = |from: usize| args.get(from..).unwrap_or(&[]).join(":");
        match command {
            "focus" => {
                let side = side_of(arg(0))?;
                self.focus_pane(side, window, cx);
            }
            // select:<栏>:<名字,名字>
            "select" => {
                let side = side_of(arg(0))?;
                let wanted: Vec<String> = names(&rest(1))
                    .into_iter()
                    .filter_map(|name| {
                        self.pane(side)
                            .rows
                            .iter()
                            .find(|e| e.name == name)
                            .map(|e| e.path.clone())
                    })
                    .collect();
                if wanted.len() != names(&rest(1)).len() {
                    return Ok(false);
                }
                let pane = self.pane_mut(side);
                let rows = std::mem::take(&mut pane.rows);
                pane.selection.select_paths(&rows, &wanted);
                pane.rows = rows;
            }
            // select_index:<栏>:<行号>（从 0 数；名字没法写进脚本时用，比如非 UTF-8 的名字）
            "select_index" => {
                let side = side_of(arg(0))?;
                let index: usize = arg(1).parse().map_err(|_| "行号不是数字")?;
                let Some(path) = self.pane(side).rows.get(index).map(|e| e.path.clone()) else {
                    return Ok(false);
                };
                let pane = self.pane_mut(side);
                let rows = std::mem::take(&mut pane.rows);
                pane.selection.select_paths(&rows, &[path]);
                pane.rows = rows;
            }
            "select_all" => {
                let pane = self.pane_mut(side_of(arg(0))?);
                let rows = std::mem::take(&mut pane.rows);
                pane.selection.select_all(&rows);
                pane.rows = rows;
            }
            "clear_select" => self.pane_mut(side_of(arg(0))?).selection.clear(),
            // assert_selected:<栏>:<名字,名字>（顺序按显示顺序）
            "assert_selected" => {
                let side = side_of(arg(0))?;
                let have: Vec<String> = self
                    .pane(side)
                    .selected()
                    .into_iter()
                    .map(|e| e.name)
                    .collect();
                let want: Vec<String> = names(&rest(1)).into_iter().map(str::to_owned).collect();
                if have != want {
                    return Err(format!("选中的是 {} 项，和预期不同", have.len()));
                }
            }
            "assert_selected_count" => {
                let have = self.pane(side_of(arg(0))?).selected().len();
                let want: usize = arg(1).parse().map_err(|_| "个数不是数字")?;
                if have != want {
                    return Err(format!("选中 {have} 项，预期 {want} 项"));
                }
            }
            "assert_rows" => {
                let side = side_of(arg(0))?;
                let want: usize = arg(1).parse().map_err(|_| "个数不是数字")?;
                let have = self.pane(side).rows.len();
                if have != want {
                    return Ok(false);
                }
            }
            // assert_has:<栏>:<名字>[:absent]
            "assert_has" => {
                let side = side_of(arg(0))?;
                let present = self.script_rows(side).iter().any(|n| n == arg(1));
                if present == (arg(2) == "absent") {
                    return Ok(false);
                }
            }
            // assert_contains:<栏>:<名字里的一段>：有一行的名字包含它（名字里有冒号时 assert_has 不好写）
            "assert_contains" => {
                let side = side_of(arg(0))?;
                let needle = arg(1);
                if !self.script_rows(side).iter().any(|n| n.contains(needle)) {
                    return Ok(false);
                }
            }
            // sort:<栏>:<name|size|mtime|kind>
            "sort" => {
                let key = match arg(1) {
                    "name" => SortKey::Name,
                    "size" => SortKey::Size,
                    "mtime" => SortKey::Mtime,
                    "kind" => SortKey::Kind,
                    other => return Err(format!("不认识的排序列 {other:?}")),
                };
                self.toggle_sort(side_of(arg(0))?, key, cx);
            }
            // assert_order:<栏>:<名字,名字>（显示顺序的开头几个）
            "assert_order" => {
                let rows = self.script_rows(side_of(arg(0))?);
                let joined = rest(1);
                let want = names(&joined);
                let have: Vec<&str> = rows.iter().take(want.len()).map(String::as_str).collect();
                if have != want {
                    return Err(format!("显示顺序的开头是 {have:?}，预期 {want:?}"));
                }
            }
            // assert_files_order:<栏>:<名字,名字>（不算文件夹，只看文件的显示顺序开头）
            "assert_files_order" => {
                let side = side_of(arg(0))?;
                let rows: Vec<String> = self
                    .pane(side)
                    .rows
                    .iter()
                    .filter(|e| e.kind != super::model::EntryKind::Dir)
                    .map(|e| e.name.clone())
                    .collect();
                let joined = rest(1);
                let want = names(&joined);
                let have: Vec<&str> = rows.iter().take(want.len()).map(String::as_str).collect();
                if have != want {
                    return Err(format!("文件的显示顺序开头是 {have:?}，预期 {want:?}"));
                }
            }
            // filter:<栏>:<文字>
            "filter" => {
                let side = side_of(arg(0))?;
                let text = rest(1);
                let input = self.pane(side).filter_input.clone();
                // `set_value` 不发 Change 事件：和输入框的 Change 处理走同一步，直接把过滤文字交给列表。
                input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                let pane = self.pane_mut(side);
                pane.filter.text = text;
                pane.refilter();
            }
            "hidden" => {
                let side = side_of(arg(0))?;
                let want = arg(1) == "on";
                if self.pane(side).filter.show_hidden != want {
                    self.toggle_hidden(side, cx);
                }
            }
            // goto:<栏>:<路径>
            "goto" => {
                let side = side_of(arg(0))?;
                let path = rest(1);
                self.browse(side, &path, cx);
            }
            "back" => self.step_history(side_of(arg(0))?, -1, cx),
            "forward" => self.step_history(side_of(arg(0))?, 1, cx),
            "up" => self.go_parent(side_of(arg(0))?, cx),
            "refresh" => self.refresh(side_of(arg(0))?, cx),
            // assert_mode:<栏>:<名字>:<四位八进制>：列表里这一项的权限
            "assert_mode" => {
                let side = side_of(arg(0))?;
                let mode = self
                    .pane(side)
                    .raw
                    .iter()
                    .find(|e| e.name == arg(1))
                    .and_then(|e| e.permissions)
                    .map(|m| format!("{:04o}", m & 0o7777));
                if mode.as_deref() != Some(arg(2)) {
                    return Ok(false);
                }
            }
            // assert_path:<栏>:<路径>
            "assert_path" => {
                let side = side_of(arg(0))?;
                if self.pane(side).path != rest(1) {
                    return Ok(false);
                }
            }
            // menu:<栏>:<动作>：对当前选择（没有选择就是空白处）触发菜单项，和点菜单一样。
            "menu" => {
                let side = side_of(arg(0))?;
                let action = action_of(arg(1))?;
                if side == Side::Remote {
                    self.ensure_archive_caps(cx);
                }
                let context = self.menu_context(side);
                let wanted = build_menu(&context);
                let enabled = find_enabled(&wanted, action);
                match enabled {
                    None => return Err(format!("菜单里没有 {:?}", arg(1))),
                    Some(false) => return Ok(false),
                    Some(true) => {}
                }
                self.run_menu_action(side, action, context.entries, context.blank, window, cx);
            }
            // assert_menu:<栏>:<动作>:<enabled|disabled|absent>
            "assert_menu" => {
                let side = side_of(arg(0))?;
                let action = action_of(arg(1))?;
                let context = self.menu_context(side);
                let state = match find_enabled(&build_menu(&context), action) {
                    None => "absent",
                    Some(true) => "enabled",
                    Some(false) => "disabled",
                };
                if state != arg(2) {
                    return Ok(false);
                }
            }
            "assert_dialog" => {
                if self.dialog_kind() != arg(0) {
                    return Ok(false);
                }
            }
            "dialog_text" => {
                let text = rest(0);
                let input = match &self.dialog {
                    Some(Dialog::Name(d)) => d.input.clone(),
                    Some(Dialog::Permissions(d)) => d.octal.clone(),
                    Some(Dialog::DownloadTo(d)) => d.input.clone(),
                    Some(Dialog::MoveTo(d)) => d.input.clone(),
                    _ => return Err("当前对话框没有输入框".to_owned()),
                };
                input.update(cx, |state, cx| state.set_value(text, window, cx));
            }
            "dialog_ok" => match &self.dialog {
                Some(Dialog::Delete(_)) => self.confirm_delete(window, cx),
                Some(Dialog::OverwriteRename(_)) => self.confirm_overwrite_rename(window, cx),
                Some(Dialog::MoveTo(_)) => self.confirm_move_to(window, cx),
                Some(Dialog::MoveConflict(_)) => {
                    return Err("同名询问用 move_choice 回答".to_owned());
                }
                Some(_) => self.dialog_enter(window, cx),
                None => return Err("没有对话框".to_owned()),
            },
            "dialog_cancel" => self.close_dialog(window, cx),
            // ---- 「移动到…」对话框（V2-U23）----
            // move_browse:<路径>：浏览到这个文件夹（输入框跟着变）
            "move_browse" => self.move_browse_to(rest(0), window, cx),
            "move_up" => self.move_up(window, cx),
            // move_select:<名字> / move_open:<名字>：单击 / 双击浏览列表里的子文件夹（列表还没读回来返回“还没到”）
            "move_select" | "move_open" => {
                let Some(Dialog::MoveTo(d)) = &self.dialog else {
                    return Err("当前不是「移动到」对话框".to_owned());
                };
                let name = rest(0);
                let Some(path) = d
                    .browse
                    .folders
                    .iter()
                    .find(|f| f.name == name)
                    .map(|f| f.path.clone())
                else {
                    return Ok(false);
                };
                if command == "move_select" {
                    self.move_select_folder(path, window, cx);
                } else {
                    self.move_browse_to(path, window, cx);
                }
            }
            // move_enter：在目标输入框里按 Enter
            "move_enter" => self.move_enter(window, cx),
            // move_new_folder_open：展开「新建文件夹」的名字行；move_new_folder:<名字>：填名字并创建
            "move_new_folder_open" => {
                if matches!(&self.dialog, Some(Dialog::MoveTo(d)) if d.new_folder.is_none()) {
                    self.toggle_new_folder(window, cx);
                }
            }
            "move_new_folder" => {
                if matches!(&self.dialog, Some(Dialog::MoveTo(d)) if d.new_folder.is_none()) {
                    self.toggle_new_folder(window, cx);
                }
                let Some(Dialog::MoveTo(d)) = &self.dialog else {
                    return Err("当前不是「移动到」对话框".to_owned());
                };
                let input = d.new_folder.clone().ok_or("新建文件夹的名字行没展开")?;
                let name = rest(0);
                input.update(cx, |state, cx| state.set_value(name, window, cx));
                self.confirm_new_folder(window, cx);
            }
            // assert_move_dir:<路径>：浏览列表现在显示的是这个文件夹（读完了）
            "assert_move_dir" => {
                let Some(Dialog::MoveTo(d)) = &self.dialog else {
                    return Err("当前不是「移动到」对话框".to_owned());
                };
                if d.browse.loading || d.browse.dir != rest(0) {
                    return Ok(false);
                }
            }
            // assert_move_folders:<名字,名字>：浏览列表里的子文件夹（按显示顺序，必须完全一致）
            "assert_move_folders" => {
                let Some(Dialog::MoveTo(d)) = &self.dialog else {
                    return Err("当前不是「移动到」对话框".to_owned());
                };
                if d.browse.loading {
                    return Ok(false);
                }
                let have: Vec<&str> = d.browse.folders.iter().map(|f| f.name.as_str()).collect();
                let joined = rest(0);
                let want = names(&joined);
                if have != want {
                    return Err(format!("浏览列表里是 {have:?}，预期 {want:?}"));
                }
            }
            // assert_move_check:<ok|same|self|invalid>：按钮置灰的原因 / 可以移动
            "assert_move_check" => {
                use super::move_to::{DestCheck, check_destination};
                let Some(Dialog::MoveTo(d)) = &self.dialog else {
                    return Err("当前不是「移动到」对话框".to_owned());
                };
                let text = d.input.read(cx).value().to_string();
                let state = match check_destination(d.side, &d.entries, &text) {
                    DestCheck::Ok(_) => "ok",
                    DestCheck::SameFolder => "same",
                    DestCheck::IntoSelf => "self",
                    DestCheck::Invalid(_) => "invalid",
                };
                if state != arg(0) {
                    return Err(format!("目标检查结果是 {state}，预期 {}", arg(0)));
                }
            }
            // assert_move_input:<路径>
            "assert_move_input" => {
                let Some(Dialog::MoveTo(d)) = &self.dialog else {
                    return Err("当前不是「移动到」对话框".to_owned());
                };
                let text = d.input.read(cx).value().to_string();
                if text != rest(0) {
                    return Err(format!("输入框里是 {text:?}"));
                }
            }
            // move_choice:<replace|skip|abort>[:all]：回答同名询问
            "move_choice" => {
                if !matches!(self.dialog, Some(Dialog::MoveConflict(_))) {
                    return Ok(false);
                }
                if arg(1) == "all" {
                    self.set_move_apply_rest(true, cx);
                }
                match arg(0) {
                    "replace" => self.answer_move_conflict(Choice::Replace, window, cx),
                    "skip" => self.answer_move_conflict(Choice::Skip, window, cx),
                    "abort" => self.abort_move(window, cx),
                    other => return Err(format!("不认识的选择 {other:?}")),
                }
            }
            // assert_moving:none|some
            "assert_moving" => {
                if self.moving.is_some() != (arg(0) == "some") {
                    return Ok(false);
                }
            }
            // assert_name_error:<yes|no>
            "assert_name_ok" => {
                let Some(Dialog::Name(d)) = &self.dialog else {
                    return Err("当前不是新建 / 重命名对话框".to_owned());
                };
                let text = d.input.read(cx).value().to_string();
                let ok =
                    super::dialogs::validate_name(&text, d.side) == super::dialogs::NameCheck::Ok;
                if ok != (arg(0) == "yes") {
                    return Err("名字校验结果和预期不同".to_owned());
                }
            }
            "assert_name_kind" => {
                let Some(Dialog::Name(d)) = &self.dialog else {
                    return Ok(false);
                };
                let kind = match d.kind {
                    NameKind::Mkdir => "mkdir",
                    NameKind::Create => "create",
                    NameKind::Rename => "rename",
                };
                if kind != arg(0) {
                    return Err("名字对话框的种类和预期不同".to_owned());
                }
            }
            "perm_bit" => self.toggle_perm_bit(bit_of(arg(0))?, window, cx),
            "perm_recursive" => {
                if let Some(Dialog::Permissions(d)) = &mut self.dialog {
                    d.recursive = arg(0) == "on";
                } else {
                    return Err("当前不是权限对话框".to_owned());
                }
            }
            // assert_perm:<八进制，3 位>
            "assert_perm" => {
                let Some(Dialog::Permissions(d)) = &self.dialog else {
                    return Err("当前不是权限对话框".to_owned());
                };
                let want = props::octal_text(d.matrix.to_mode());
                if want != arg(0) {
                    return Err(format!("勾选框对应的权限是 {want}，预期 {}", arg(0)));
                }
            }
            "calc" => match arg(0) {
                "start" => self.start_calcs(cx),
                "cancel" => self.cancel_calcs(cx),
                other => return Err(format!("calc 只有 start / cancel，不是 {other:?}")),
            },
            // assert_calc:<running|done|cancelled|failed|idle>
            "assert_calc" => {
                let Some(Dialog::Properties(d)) = &self.dialog else {
                    return Err("当前不是属性对话框".to_owned());
                };
                let phase = aggregate(&d.calcs).phase;
                let name = match phase {
                    CalcPhase::Idle => "idle",
                    CalcPhase::Running => "running",
                    CalcPhase::Done => "done",
                    CalcPhase::Cancelled => "cancelled",
                    CalcPhase::Failed => "failed",
                };
                if name != arg(0) {
                    return Ok(false);
                }
            }
            // assert_calc_text:<子串>
            "assert_calc_text" => {
                let Some(Dialog::Properties(d)) = &self.dialog else {
                    return Err("当前不是属性对话框".to_owned());
                };
                let text = props::calc_text(&aggregate(&d.calcs));
                if !text.contains(&rest(0)) {
                    return Err(format!("计算结果是「{text}」，里面没有预期的文字"));
                }
            }
            "props_perms" => self.properties_to_permissions(window, cx),
            "extract_choice" => match arg(0) {
                "skip" => self.choose_extract(ConflictPolicy::SkipExisting, window, cx),
                "overwrite" => self.choose_extract(ConflictPolicy::Overwrite, window, cx),
                "cancel" => self.cancel_extract_choice(window, cx),
                other => return Err(format!("不认识的选择 {other:?}")),
            },
            // assert_clip:<栏>:<个数>：应用内剪贴板里是哪一栏复制的、几项（none = 空的）
            "assert_clip" => {
                let have = super::clip::summary();
                if arg(0) == "none" {
                    if have.is_some() {
                        return Ok(false);
                    }
                } else if have
                    != Some((
                        side_of(arg(0))?,
                        arg(1).parse().map_err(|_| "个数不是数字")?,
                    ))
                {
                    return Ok(false);
                }
            }
            // assert_paste_retry:yes|no：有没有"改为经本机中转重试"的提示条
            "assert_paste_retry" => {
                if self.paste_retry.is_some() != (arg(0) == "yes") {
                    return Ok(false);
                }
            }
            // paste_retry_relay：点条上的"改为经本机中转重试"
            "paste_retry_relay" => {
                if self.paste_retry.is_none() {
                    return Err("没有可重试的粘贴".to_owned());
                }
                self.retry_paste_via_relay(cx);
            }
            // paste_into:<栏>:<文件夹路径>：粘贴进指定文件夹（右键在文件夹上粘贴走的就是它）
            "paste_into" => {
                let side = side_of(arg(0))?;
                self.paste_into(side, rest(1), cx);
            }
            // assert_busy:none|some
            "assert_busy" => {
                if self.busy.is_some() != (arg(0) == "some") {
                    return Ok(false);
                }
            }
            // assert_status:<子串>
            "assert_status" => {
                if !self.status.contains(&rest(0)) {
                    return Ok(false);
                }
            }
            "assert_no_error" => {
                if self.status_is_error {
                    return Err(format!("状态栏是出错提示：{}", self.status));
                }
            }
            "queue" => {
                self.queue_open = arg(0) == "open";
            }
            // queue_demo:<mixed|mixed_open|all_done>：只在调试构建里给离线真机截图灌样例传输队列。
            "queue_demo" => {
                self.seed_queue_demo(arg(0));
            }
            // queue_drag:<dy>：像鼠标在文件列表和队列之间的拖动条上按下、挪 dy 像素（负 = 往上）、松手（V2-U53，
            // 走的是和真鼠标同一套高度规则；真鼠标事件由窗口测试覆盖）。queue_drag:default = 双击恢复默认。
            "queue_drag" => {
                if arg(0) == "default" {
                    self.script_queue_reset(cx);
                } else {
                    let dy: f32 = arg(0).parse().map_err(|_| "dy 不是数字")?;
                    self.script_queue_drag(dy, cx);
                }
            }
            // assert_queue_height:<default|set|px>：存的高度是不是没拖过 / 拖过了 / 是这个值（误差 1 像素内）
            "assert_queue_height" => {
                let ok = match arg(0) {
                    "default" => self.queue_height.is_none(),
                    "set" => self.queue_height.is_some(),
                    raw => {
                        let want: f32 = raw.parse().map_err(|_| "高度不是数字")?;
                        self.queue_height.is_some_and(|h| (h - want).abs() < 1.0)
                    }
                };
                if !ok {
                    return Ok(false);
                }
            }
            // retry_last：重试最后一个失败 / 取消 / 跳过的任务
            "retry_last" => {
                let id = self
                    .transfers
                    .iter()
                    .rev()
                    .find(|row| super::menu::transfer_can_retry(&row.state))
                    .map(|row| row.id)
                    .ok_or("没有能重试的任务")?;
                self.retry_transfer(id, cx);
            }
            // assert_path_edit:<栏>:<yes|no>：路径栏现在是不是输入框
            "assert_path_edit" => {
                let side = side_of(arg(0))?;
                if self.pane(side).path_edit.is_some() != (arg(1) == "yes") {
                    return Ok(false);
                }
            }
            // assert_transfer:<状态文字的一段>：队列里有一行的状态文字包含它（如 已暂停 / 已取消 / 已完成）
            "assert_transfer" => {
                let needle = rest(0);
                if !self
                    .transfers
                    .iter()
                    .any(|row| super::engine::state_label(&row.state).contains(&needle))
                {
                    return Ok(false);
                }
            }
            // assert_transfer_count:<个数>：队列里一共有几行（拖放取消 / 拖到不收的地方，不该多出任务）
            "assert_transfer_count" => {
                let want: usize = arg(0).parse().map_err(|_| "个数不是数字")?;
                if self.transfers.len() != want {
                    return Ok(false);
                }
            }
            // assert_reconcile:<子串>：队列里有一行的对账文字包含它
            "assert_reconcile" => {
                let found = self.transfers.iter().any(|row| {
                    super::queue::reconcile_summary(&row.facts(), row.elapsed())
                        .is_some_and(|text| text.contains(&rest(0)))
                });
                if !found {
                    return Ok(false);
                }
            }
            "assert_row_error" => {
                let found = self.transfers.iter().any(|row| {
                    matches!(&row.state, zeeterm_core::sftp::transfer::TransferState::Failed(reason) if reason.contains(&rest(0)))
                });
                if !found {
                    return Ok(false);
                }
            }
            // mkdir_local:<路径>：脚本用的本地准备（只在本地栏当前目录下建）
            "local_prepare" => {
                let base = std::path::PathBuf::from(&self.local.path);
                for spec in rest(0).split(',').filter(|s| !s.is_empty()) {
                    let (kind, name) =
                        spec.split_once('=').ok_or("格式是 d=名字 或 f=名字=内容")?;
                    let (name, content) = name.split_once('=').unwrap_or((name, "x"));
                    let path = base.join(name);
                    match kind {
                        "d" => std::fs::create_dir_all(&path).map_err(|e| e.to_string())?,
                        "f" => {
                            if let Some(parent) = path.parent() {
                                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                            }
                            std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
                        }
                        other => return Err(format!("不认识的准备类型 {other:?}")),
                    }
                }
                self.refresh(Side::Local, cx);
            }
            // assert_local_file:<相对本地栏当前目录的路径>:<内容>
            "assert_local_file" => {
                let path = std::path::PathBuf::from(&self.local.path).join(arg(0));
                let expected = rest(1).replace(r"\n", "\n");
                match std::fs::read(&path) {
                    Ok(bytes) if bytes == expected.as_bytes() => {}
                    Ok(_) => return Err("本地文件的内容和预期不同".to_owned()),
                    Err(_) => return Ok(false),
                }
            }
            // assert_local_size:<相对路径>:<字节数>
            "assert_local_size" => {
                let path = std::path::PathBuf::from(&self.local.path).join(arg(0));
                let want: u64 = arg(1).parse().map_err(|_| "大小不是数字")?;
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() == want => {}
                    _ => return Ok(false),
                }
            }
            // queue_height:<像素|none>：仅调试截图用，不写盘，方便一次看清分组与历史行。
            "queue_height" => {
                if arg(0) == "none" {
                    self.queue_height = None;
                } else {
                    let px_val: f32 = arg(0).parse().map_err(|_| "高度不是数字")?;
                    self.queue_height = Some(px_val);
                }
            }
            // left_remote_demo:<host_id>:<label>：仅调试截图用，把左栏切到指定服务器（夹具模式下离线就绪）。
            "left_remote_demo" => {
                let id: i64 = arg(0).parse().map_err(|_| "host_id 不是数字")?;
                let label = if arg(1).is_empty() {
                    format!("server-{id}")
                } else {
                    arg(1).to_owned()
                };
                self.local_hidden = false;
                self.request_left_target(
                    super::left_remote::LeftTarget::Host { id, label },
                    window,
                    cx,
                );
            }
            // left_picker_open / left_picker_close：仅调试截图用，打开/关闭左栏来源选择器。
            "left_picker_open" => {
                self.local_hidden = false;
                self.open_left_picker(window, cx);
            }
            "left_picker_close" => {
                self.close_left_picker(window, cx);
            }
            // seed_dual_queue：仅调试截图用，在左右两个视图里塞跨服务器传输行，验证合并队列与主机路径。
            "seed_dual_queue" => {
                self.seed_dual_queue_demo(cx);
            }
            // u80_demo:<menu|probing|unavailable|queue_mixed|states>：仅调试构建离线截图用（假数据，不连真实服务器）。
            "u80_demo" => {
                self.seed_u80_demo(arg(0), window, cx)?;
            }
            // u80_live:<step>：驱动进程内假 DirectHost 跑真实 DirectCopySession 状态机以截取真实传输中/核对中/同名面板/重选画面。
            "u80_live" => {
                let done = self.step_u80_live(arg(0), window, cx)?;
                cx.notify();
                return Ok(done);
            }
            other => return Err(format!("sftp_ui 不认识 {other:?}")),
        }
        cx.notify();
        Ok(true)
    }

    /// 离线演示数据（仅 debug 构建，用于界面截图验证，不连真实服务器）。
    #[cfg(debug_assertions)]
    fn seed_queue_demo(&mut self, preset: &str) {
        use std::time::{Duration, Instant};
        use zeeterm_core::sftp::transfer::{Direction, TransferState};

        let now = Instant::now();
        let make = |id: u64,
                    name: &str,
                    dir: Direction,
                    source: &str,
                    target: &str,
                    state: TransferState,
                    done: u64,
                    total: u64,
                    speed: u64,
                    eta: Option<u64>,
                    elapsed_secs: Option<u64>,
                    finished_ago_secs: Option<u64>| {
            let mut row = super::TransferRow::new(
                id,
                name.to_owned(),
                dir,
                None,
                source.to_owned(),
                target.to_owned(),
            );
            row.state = state;
            row.total_files = 1;
            row.done_files = u64::from(matches!(row.state, TransferState::Done));
            row.done_bytes = done;
            row.total_bytes = total;
            row.speed_bps = speed;
            row.eta_secs = eta;
            if let Some(ago) = finished_ago_secs {
                let fin = now.checked_sub(Duration::from_secs(ago)).unwrap_or(now);
                row.finished = Some(fin);
                if let Some(el) = elapsed_secs {
                    row.started = fin.checked_sub(Duration::from_secs(el)).unwrap_or(fin);
                }
            }
            row
        };

        self.transfers.clear();
        self.queue_expanded_history.clear();
        self.queue_open = true;

        match preset {
            "all_done" => {
                self.queue_history_open = false;
                self.transfers.push(make(
                    9001,
                    "release-core-1.8.tar.gz",
                    Direction::Download,
                    "/opt/releases/release-core-1.8.tar.gz",
                    "C:\\Downloads\\releases\\release-core-1.8.tar.gz",
                    TransferState::Done,
                    2_450_000_000,
                    2_450_000_000,
                    0,
                    None,
                    Some(112),
                    Some(20),
                ));
                self.transfers.push(make(
                    9002,
                    "assets-pack-2026.zip",
                    Direction::Download,
                    "/opt/releases/assets-pack-2026.zip",
                    "C:\\Downloads\\releases\\assets-pack-2026.zip",
                    TransferState::Done,
                    3_180_000_000,
                    3_180_000_000,
                    0,
                    None,
                    Some(168),
                    Some(5),
                ));
                self.transfers.push(make(
                    9003,
                    "checksums.sha256",
                    Direction::Upload,
                    "C:\\Downloads\\releases\\checksums.sha256",
                    "/opt/releases/checksums.sha256",
                    TransferState::Done,
                    1_190_000_000,
                    1_190_000_000,
                    0,
                    None,
                    Some(64),
                    Some(1),
                ));
            }
            _ => {
                let open_history = preset == "mixed_open";
                self.queue_history_open = open_history;
                if !open_history {
                    // 失败
                    self.transfers.push(make(
                        9101,
                        "db-snapshot.sql.gz",
                        Direction::Upload,
                        "C:\\Work\\db-snapshot.sql.gz",
                        "/srv/backups/db-snapshot.sql.gz",
                        TransferState::Failed("Permission denied on /srv/backups".to_owned()),
                        12_400_000,
                        84_000_000,
                        0,
                        None,
                        None,
                        Some(30),
                    ));
                }
                // 进行中
                self.transfers.push(make(
                    9102,
                    "server-pkg-2.4.tar.gz",
                    Direction::Download,
                    "/opt/packages/server-pkg-2.4.tar.gz",
                    "C:\\Downloads\\server-pkg-2.4.tar.gz",
                    TransferState::Running,
                    994_000_000,
                    1_460_000_000,
                    4_200_000,
                    Some(111),
                    None,
                    None,
                ));
                if !open_history {
                    // 已暂停
                    self.transfers.push(make(
                        9103,
                        "media-archive.zip",
                        Direction::Download,
                        "/opt/packages/media-archive.zip",
                        "C:\\Downloads\\media-archive.zip",
                        TransferState::Paused,
                        180_000_000,
                        620_000_000,
                        0,
                        None,
                        None,
                        None,
                    ));
                    // 排队中
                    self.transfers.push(make(
                        9104,
                        "worker-image.tar",
                        Direction::Download,
                        "/opt/packages/worker-image.tar",
                        "C:\\Downloads\\worker-image.tar",
                        TransferState::Queued,
                        0,
                        412_000_000,
                        0,
                        None,
                        None,
                        None,
                    ));
                }
                // 历史：已完成（最近）
                self.transfers.push(make(
                    9106,
                    "app-bundle-1.1.8.tar.gz",
                    Direction::Download,
                    "/opt/packages/app-bundle-1.1.8.tar.gz",
                    "C:\\Downloads\\app-bundle-1.1.8.tar.gz",
                    TransferState::Done,
                    362_000_000,
                    362_000_000,
                    0,
                    None,
                    Some(94),
                    Some(2),
                ));
                // 历史：已完成但有跳过内容（部分跳过文件 + 规划跳过符号链接，核对一致）
                let mut skipped_dir = make(
                    9107,
                    "config-bundle",
                    Direction::Upload,
                    "C:\\Work\\config-bundle",
                    "/etc/app/config-bundle",
                    TransferState::Done,
                    48_000_000,
                    60_000_000,
                    0,
                    None,
                    Some(15),
                    Some(12),
                );
                skipped_dir.total_files = 14;
                skipped_dir.done_files = 14;
                skipped_dir.skipped_files = 1;
                skipped_dir.skipped_bytes = 12_000_000;
                skipped_dir.skipped_notes = 1;
                skipped_dir.notes = vec![
                    "Skipped symlink: current".to_owned(),
                    "Skipped existing file: local.env".to_owned(),
                ];
                self.transfers.push(skipped_dir);
                // 历史：已取消、已跳过
                self.transfers.push(make(
                    9108,
                    "old-log.tar.gz",
                    Direction::Download,
                    "/var/log/old-log.tar.gz",
                    "C:\\Downloads\\old-log.tar.gz",
                    TransferState::Cancelled,
                    4_000_000,
                    90_000_000,
                    0,
                    None,
                    Some(4),
                    Some(25),
                ));
                self.transfers.push(make(
                    9109,
                    "README.md",
                    Direction::Upload,
                    "C:\\Work\\README.md",
                    "/opt/packages/README.md",
                    TransferState::Skipped,
                    0,
                    12_400,
                    0,
                    None,
                    Some(1),
                    Some(40),
                ));
                if open_history {
                    self.queue_expanded_history.insert(9106);
                }
            }
        }
    }

    /// 双服务器合并队列离线演示数据（仅 debug 构建，用于 N1 截图验证）。
    #[cfg(debug_assertions)]
    fn seed_dual_queue_demo(&mut self, cx: &mut Context<Self>) {
        use std::time::{Duration, Instant};
        use zeeterm_core::sftp::transfer::{Direction, TransferState};

        let now = Instant::now();
        let right_host = self.host_label.clone();
        let left_host = self
            .left_remote
            .as_ref()
            .map_or_else(|| "web-1".to_owned(), |l| l.host_label.clone());

        let make = |id: u64,
                    name: &str,
                    src_host: &str,
                    dst_host: &str,
                    src: &str,
                    dst: &str,
                    state: TransferState,
                    done: u64,
                    total: u64,
                    speed: u64,
                    eta: Option<u64>,
                    elapsed_secs: Option<u64>,
                    finished_ago_secs: Option<u64>| {
            let mut row = super::TransferRow::new(
                id,
                name.to_owned(),
                Direction::RemoteCopy,
                None,
                src.to_owned(),
                dst.to_owned(),
            );
            row.source_host = Some(src_host.to_owned());
            row.target_host = Some(dst_host.to_owned());
            row.state = state;
            row.total_files = 1;
            row.done_files = u64::from(matches!(row.state, TransferState::Done));
            row.done_bytes = done;
            row.total_bytes = total;
            row.speed_bps = speed;
            row.eta_secs = eta;
            if let Some(ago) = finished_ago_secs {
                let fin = now.checked_sub(Duration::from_secs(ago)).unwrap_or(now);
                row.finished = Some(fin);
                if let Some(el) = elapsed_secs {
                    row.started = fin.checked_sub(Duration::from_secs(el)).unwrap_or(fin);
                }
            }
            row
        };

        self.transfers.clear();
        self.queue_expanded_history.clear();
        self.queue_open = true;
        self.queue_history_open = true;

        // 左 → 右（存放在右视图引擎里）
        self.transfers.push(make(
            9301,
            "release-2026.tar.gz",
            &left_host,
            &right_host,
            "/srv/www/release-2026.tar.gz",
            "/srv/data/release-2026.tar.gz",
            TransferState::Running,
            84_000_000,
            128_000_000,
            14_500_000,
            Some(3),
            None,
            None,
        ));
        self.transfers.push(make(
            9302,
            "nginx.conf",
            &left_host,
            &right_host,
            "/srv/www/nginx.conf",
            "/srv/data/nginx.conf",
            TransferState::Done,
            4_096,
            4_096,
            0,
            None,
            Some(1),
            Some(12),
        ));
        self.queue_expanded_history.insert(9302);

        // 右 → 左（存放在左视图引擎里）
        if let Some(left) = self.left_remote_entity() {
            left.update(cx, |child, _| {
                child.transfers.clear();
                child.transfers.push(make(
                    9303,
                    "db-backup.sql.gz",
                    &right_host,
                    &left_host,
                    "/srv/data/db-backup.sql.gz",
                    "/srv/www/db-backup.sql.gz",
                    TransferState::Paused,
                    32_000_000,
                    96_000_000,
                    0,
                    None,
                    None,
                    None,
                ));
                child.transfers.push(make(
                    9304,
                    "schema-v4.sql",
                    &right_host,
                    &left_host,
                    "/srv/data/schema-v4.sql",
                    "/srv/www/schema-v4.sql",
                    TransferState::Done,
                    28_672,
                    28_672,
                    0,
                    None,
                    Some(2),
                    Some(30),
                ));
                child.sync_install_state();
            });
        }
        self.sync_install_state();
    }

    /// U80 服务器间直传离线截图夹具（仅 debug 构建，全部使用离线假主机与假数据，不碰任何真实服务器）。
    #[cfg(debug_assertions)]
    fn seed_u80_demo(
        &mut self,
        preset: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use std::time::{Duration, Instant};
        use zeeterm_core::sftp::direct_copy::{
            DirectDirection, DirectJobState, DirectionAttempt, classify_ssh_probe_error,
            validate_address, verified_count_and_size_summary,
        };
        use zeeterm_core::sftp::transfer::{Direction, TransferState};

        use super::clip::{self, ClipContent, ClipItem, ClipSource};
        use super::direct_ui::{
            DirectRowMeta, DirectUiMsg, DirectUnavailableDialog, format_attempts_lines,
        };
        use crate::error_text::reason_text;
        use crate::i18n::t;

        // 统一准备双服务器并排假视图：左栏 web-1 (/srv/www)，右栏 db-1 (/srv/data)
        self.host_label = "db-1".to_owned();
        self.local_hidden = false;
        if self.left_remote.is_none() {
            self.request_left_target(
                super::left_remote::LeftTarget::Host {
                    id: 902,
                    label: "web-1".to_owned(),
                },
                window,
                cx,
            );
        }
        self.fixture_navigate("/srv/data", super::model::NavMode::Visit, cx);
        self.dialog = None;
        self.transfers.clear();
        self.direct_jobs.clear();
        self.queue_expanded_history.clear();

        let clip_source = ClipSource {
            view: 9902,
            server_key: Some("deploy@10.20.1.11:22".to_owned()),
            provider: None,
            source_slot: None,
            direct_slot: None,
            host_label: Some("web-1".to_owned()),
        };

        let now = Instant::now();
        let make_direct_row = |id: u64,
                               name: &str,
                               src_host: &str,
                               dst_host: &str,
                               src: &str,
                               dst: &str,
                               dstate: DirectJobState,
                               tstate: TransferState,
                               dir_used: Option<DirectDirection>,
                               addr_used: Option<&str>,
                               done: u64,
                               total: u64,
                               files: (u64, u64),
                               pct: Option<u8>,
                               speed: u64,
                               eta: Option<u64>,
                               elapsed_secs: Option<u64>,
                               finished_ago_secs: Option<u64>| {
            let mut row = super::TransferRow::new(
                id,
                name.to_owned(),
                Direction::RemoteCopy,
                None,
                src.to_owned(),
                dst.to_owned(),
            );
            row.source_host = Some(src_host.to_owned());
            row.target_host = Some(dst_host.to_owned());
            row.state = tstate;
            row.done_files = files.0;
            row.total_files = files.1;
            row.done_bytes = done;
            row.total_bytes = total;
            row.speed_bps = speed;
            row.eta_secs = eta;
            row.cancelling = dstate == DirectJobState::Cancelling;
            if let Some(ago) = finished_ago_secs {
                let fin = now.checked_sub(Duration::from_secs(ago)).unwrap_or(now);
                row.finished = Some(fin);
                if let Some(el) = elapsed_secs {
                    row.started = fin.checked_sub(Duration::from_secs(el)).unwrap_or(fin);
                }
            }
            let verified_summary = (dstate == DirectJobState::Done)
                .then(|| reason_text(&verified_count_and_size_summary(files.0, done)));
            row.direct = Some(DirectRowMeta {
                state: dstate,
                waiting_conflict: false,
                is_resuming: false,
                switching_to_relay: false,
                removing: false,
                process_stop_unconfirmed: false,
                temp_dir_prepared: false,
                direction_used: dir_used,
                address_used: addr_used.map(str::to_owned),
                percent: pct,
                verified_summary,
                scan_progress: None,
                temp_dir: format!("/srv/data/.zeeterm-direct-tmp-zt_demo_{id}"),
                remote_started: true,
            });
            row
        };

        match preset {
            "menu" => {
                // 预置来自另一台服务器 web-1 的剪贴板内容，并选中右栏的 app.tar.gz，右键菜单同时出现「直传到左侧」和「直传粘贴」！
                clip::set(ClipContent {
                    side: Side::Remote,
                    items: vec![ClipItem {
                        path: "/srv/www/releases".to_owned(),
                        is_dir: true,
                    }],
                    source: clip_source,
                });
                let wanted = vec!["/srv/data/app.tar.gz".to_owned()];
                let rows = std::mem::take(&mut self.remote.rows);
                self.remote.selection.select_paths(&rows, &wanted);
                self.remote.rows = rows;
                self.queue_open = false;
                self.say(super::left_remote::relay_notice_text());
            }
            "probing" => {
                self.queue_open = true;
                self.queue_history_open = false;
                self.transfers.push(make_direct_row(
                    9501,
                    "app.tar.gz",
                    "web-1",
                    "db-1",
                    "/srv/www/app.tar.gz",
                    "/srv/data/app.tar.gz",
                    DirectJobState::Probing,
                    TransferState::Planning,
                    None,
                    None,
                    0,
                    48_234_496,
                    (0, 1),
                    None,
                    0,
                    None,
                    None,
                    None,
                ));
                self.say(t(DirectUiMsg::StatusProbingStarted));
            }
            "unavailable" => {
                self.queue_open = false;
                // H13.7：使用与真实探测完全一致的 `classify_ssh_probe_error` + `format_attempts_lines` 生成推/拉原因，不手写假文字
                let push_addr =
                    validate_address("db-1", "10.20.1.12").map_err(|e| e.to_string())?;
                let pull_addr =
                    validate_address("web-1", "10.20.1.11").map_err(|e| e.to_string())?;
                let push_attempts = [DirectionAttempt {
                    target: Some(push_addr.display_host_port(22)),
                    reason: classify_ssh_probe_error(
                        "web-1",
                        &push_addr,
                        22,
                        "deploy",
                        "Host key verification failed.\r\n",
                    ),
                }];
                let pull_attempts = [DirectionAttempt {
                    target: Some(pull_addr.display_host_port(22)),
                    reason: classify_ssh_probe_error(
                        "db-1",
                        &pull_addr,
                        22,
                        "deploy",
                        "deploy@10.20.1.11: Permission denied (publickey,password).\r\n",
                    ),
                }];
                self.dialog = Some(Dialog::DirectUnavailable(DirectUnavailableDialog {
                    job_id: 9502,
                    source_host: "web-1".to_owned(),
                    target_host: "db-1".to_owned(),
                    push_lines: format_attempts_lines(&push_attempts),
                    pull_lines: format_attempts_lines(&pull_attempts),
                    items: vec![ClipItem {
                        path: "/srv/www/app.tar.gz".to_owned(),
                        is_dir: false,
                    }],
                    target_dir: "/srv/data".to_owned(),
                    source_clip: clip_source,
                    is_retry_after_attempt: false,
                }));
                window.focus(&self.dialog_focus, cx);
            }
            "queue_mixed" => {
                self.queue_open = true;
                self.queue_history_open = true;
                self.queue_height = Some(465.0);

                // 1. 直传进行中（Push 方向 + 内网地址）
                self.transfers.push(make_direct_row(
                    9601,
                    "releases",
                    "web-1",
                    "db-1",
                    "/srv/www/releases",
                    "/srv/data/releases",
                    DirectJobState::Transferring,
                    TransferState::Running,
                    Some(DirectDirection::Push),
                    Some("deploy@10.20.1.12:22"),
                    312_000_000,
                    480_000_000,
                    (142, 210),
                    Some(65),
                    68_500_000,
                    Some(2),
                    None,
                    None,
                ));
                // 2. 本机中转进行中（对照直传徽标与独立并发）
                let mut relay_run = super::TransferRow::new(
                    9602,
                    "nginx.conf".to_owned(),
                    Direction::RemoteCopy,
                    None,
                    "/srv/www/nginx.conf".to_owned(),
                    "/srv/data/nginx.conf".to_owned(),
                );
                relay_run.source_host = Some("web-1".to_owned());
                relay_run.target_host = Some("db-1".to_owned());
                relay_run.state = TransferState::Running;
                relay_run.total_files = 1;
                relay_run.done_bytes = 12_288;
                relay_run.total_bytes = 24_576;
                relay_run.speed_bps = 1_200_000;
                relay_run.eta_secs = Some(1);
                self.transfers.push(relay_run);

                // 3. 直传进行中 #2（Pull 方向）
                self.transfers.push(make_direct_row(
                    9603,
                    "logs-2026-12.tar.zst",
                    "db-1",
                    "web-1",
                    "/srv/data/logs-2026-12.tar.zst",
                    "/srv/www/logs-2026-12.tar.zst",
                    DirectJobState::Transferring,
                    TransferState::Running,
                    Some(DirectDirection::Pull),
                    Some("deploy@10.20.1.12:22"),
                    96_000_000,
                    240_000_000,
                    (0, 1),
                    Some(40),
                    42_000_000,
                    Some(3),
                    None,
                    None,
                ));

                // 4. 直传第 3 个任务：排进「排队」（已有 2 个直传在跑）
                self.transfers.push(make_direct_row(
                    9604,
                    "shared-assets",
                    "web-1",
                    "db-1",
                    "/srv/www/shared-assets",
                    "/srv/data/shared-assets",
                    DirectJobState::Queued,
                    TransferState::Queued,
                    None,
                    None,
                    0,
                    128_000_000,
                    (0, 36),
                    None,
                    0,
                    None,
                    None,
                    None,
                ));

                // 5. 历史：直传已完成（展开详情展示方向、地址及「已核对数量和大小」）
                self.transfers.push(make_direct_row(
                    9605,
                    "app.tar.gz",
                    "web-1",
                    "db-1",
                    "/srv/www/app.tar.gz",
                    "/srv/data/app.tar.gz",
                    DirectJobState::Done,
                    TransferState::Done,
                    Some(DirectDirection::Push),
                    Some("deploy@10.20.1.12:22"),
                    48_234_496,
                    48_234_496,
                    (1, 1),
                    Some(100),
                    0,
                    None,
                    Some(2),
                    Some(10),
                ));
                self.queue_expanded_history.insert(9605);
            }
            "states" => {
                self.queue_open = true;
                self.queue_history_open = true;
                self.queue_height = Some(280.0);

                // 1. 取消中（归进行中，取消按钮禁用）
                self.transfers.push(make_direct_row(
                    9701,
                    "big.bin",
                    "web-1",
                    "db-1",
                    "/srv/www/big.bin",
                    "/srv/data/big.bin",
                    DirectJobState::Cancelling,
                    TransferState::Running,
                    Some(DirectDirection::Push),
                    Some("deploy@10.20.1.12:22"),
                    124_000_000,
                    300_000_000,
                    (0, 1),
                    Some(41),
                    0,
                    None,
                    None,
                    None,
                ));

                // 2. 状态未知，等待重连（归暂停/等重连，只显示「不再跟踪」，无重试/改中转/移除/暂停）
                self.transfers.push(make_direct_row(
                    9702,
                    "releases",
                    "web-1",
                    "db-1",
                    "/srv/www/releases",
                    "/srv/data/releases",
                    DirectJobState::StatusUnknown,
                    TransferState::WaitingReconnect,
                    Some(DirectDirection::Push),
                    Some("deploy@10.20.1.12:22"),
                    64_000_000,
                    180_000_000,
                    (18, 52),
                    Some(35),
                    0,
                    None,
                    None,
                    None,
                ));

                // 3. 已取消（归历史）
                self.transfers.push(make_direct_row(
                    9703,
                    "old-archive.tar.gz",
                    "db-1",
                    "web-1",
                    "/srv/data/old-archive.tar.gz",
                    "/srv/www/old-archive.tar.gz",
                    DirectJobState::Cancelled,
                    TransferState::Cancelled,
                    Some(DirectDirection::Pull),
                    Some("deploy@10.20.1.12:22"),
                    16_000_000,
                    90_000_000,
                    (0, 1),
                    None,
                    0,
                    None,
                    Some(3),
                    Some(15),
                ));
            }
            other => return Err(format!("未知的 u80_demo 预设：{other:?}")),
        }
        self.sync_install_state();
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn step_u80_live(
        &mut self,
        step: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        u80_live::run_step(self, step, window, cx)
    }
}

#[cfg(debug_assertions)]
mod u80_live {
    use std::collections::{BTreeMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use std::time::Duration;

    use ::gpui::Window;
    use gpui_kit::*;
    use zeeterm_core::error::{Reason, reason_keys as rk};
    use zeeterm_core::sftp::direct_copy::{
        DirectDirection, DirectEndpointSpec, DirectHost, DirectJobState, EntryKindTag,
        decode_files_from_write_script, decode_land_script,
    };
    use zeeterm_core::sftp::path as remote_path;
    use zeeterm_core::ssh::BoxFuture;
    use zeeterm_core::ssh::connection::{ExecCapture, ExecStreamCapture, ExecStreamKind};

    use super::super::SftpDemo;
    use super::super::clip::{ClipItem, ClipSource};
    use super::super::direct_ui::{
        DirectEndpointSlot, DirectLiveEndpoint, DirectUiConflictAction, direct_route_cache,
    };

    #[derive(Clone)]
    struct LiveNode {
        kind: EntryKindTag,
        size: usize,
        mtime: i64,
        ctime: i64,
    }

    struct ScriptFakeDirectHost {
        key: String,
        boot_id: String,
        home_dir: String,
        internal_ip: String,
        closed: AtomicBool,
        hold_transfer: AtomicBool,
        hold_verify_scan: AtomicBool,
        arm_peer_verify_hold_after_rsync: AtomicBool,
        fs: Mutex<BTreeMap<String, LiveNode>>,
        tokens: Mutex<BTreeMap<String, String>>,
        clock: std::sync::atomic::AtomicI64,
        procs: Mutex<Vec<(u32, String)>>,
        next_pid: Mutex<u32>,
        peer: Mutex<Option<Weak<ScriptFakeDirectHost>>>,
    }

    impl ScriptFakeDirectHost {
        fn new(key: &str, boot_id: &str, internal_ip: &str) -> Arc<Self> {
            let mut fs = BTreeMap::new();
            for d in [
                "/",
                "/home",
                "/home/deploy",
                "/srv",
                "/srv/www",
                "/srv/data",
            ] {
                fs.insert(
                    d.to_owned(),
                    LiveNode {
                        kind: EntryKindTag::Dir,
                        size: 0,
                        mtime: 10,
                        ctime: 10,
                    },
                );
            }
            Arc::new(Self {
                key: key.to_owned(),
                boot_id: boot_id.to_owned(),
                home_dir: "/home/deploy".to_owned(),
                internal_ip: internal_ip.to_owned(),
                closed: AtomicBool::new(false),
                hold_transfer: AtomicBool::new(false),
                hold_verify_scan: AtomicBool::new(false),
                arm_peer_verify_hold_after_rsync: AtomicBool::new(false),
                fs: Mutex::new(fs),
                tokens: Mutex::new(BTreeMap::new()),
                clock: std::sync::atomic::AtomicI64::new(200),
                procs: Mutex::new(Vec::new()),
                next_pid: Mutex::new(7000),
                peer: Mutex::new(None),
            })
        }

        fn link(a: &Arc<Self>, b: &Arc<Self>) {
            *a.peer.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::downgrade(b));
            *b.peer.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::downgrade(a));
        }

        fn put_dir(&self, path: &str) {
            let norm = remote_path::normalize(path);
            let mut fs = self.fs.lock().unwrap_or_else(|p| p.into_inner());
            let mut cur = String::new();
            for seg in norm.split('/').filter(|s| !s.is_empty()) {
                cur.push('/');
                cur.push_str(seg);
                fs.entry(cur.clone()).or_insert(LiveNode {
                    kind: EntryKindTag::Dir,
                    size: 0,
                    mtime: 100,
                    ctime: 100,
                });
            }
        }

        fn put_file_sized(&self, path: &str, size: usize) {
            let norm = remote_path::normalize(path);
            let parent = remote_path::parent(&norm);
            self.put_dir(&parent);
            let tick = self.clock.fetch_add(1, Ordering::SeqCst);
            self.fs.lock().unwrap_or_else(|p| p.into_inner()).insert(
                norm,
                LiveNode {
                    kind: EntryKindTag::File,
                    size,
                    mtime: tick,
                    ctime: tick,
                },
            );
        }
    }

    fn unquote_after(script: &str, prefix: &str) -> Option<String> {
        let idx = script.find(prefix)?;
        let rest = script[idx + prefix.len()..].strip_prefix('\'')?;
        let bytes = rest.as_bytes();
        let mut out = String::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\'' {
                if rest[i..].starts_with("'\\''") {
                    out.push('\'');
                    i += 4;
                    continue;
                }
                return Some(out);
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        None
    }

    fn unquote_all_tokens(mut s: &str) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(start) = s.find('\'') {
            let bytes = &s.as_bytes()[start + 1..];
            let mut val = Vec::new();
            let mut i = 0;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes[i..].starts_with(b"'\\''") {
                        val.push(b'\'');
                        i += 4;
                        continue;
                    }
                    s = &s[start + 1 + i + 1..];
                    closed = true;
                    break;
                }
                val.push(bytes[i]);
                i += 1;
            }
            out.push(String::from_utf8_lossy(&val).into_owned());
            if !closed {
                break;
            }
        }
        out
    }

    fn ok_cap(stdout: impl Into<String>) -> ExecCapture {
        ExecCapture {
            stdout: stdout.into(),
            stderr: String::new(),
            stdout_truncated_bytes: 0,
            stderr_truncated_bytes: 0,
            exit_code: Some(0),
            timed_out: false,
            cancelled: false,
            duration_ms: 1,
        }
    }

    impl DirectHost for ScriptFakeDirectHost {
        fn server_key(&self) -> &str {
            &self.key
        }

        fn connection_epoch(&self) -> u64 {
            1
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        fn exec_script<'a>(
            &'a self,
            script: &'a str,
            _wait: Duration,
            cancel: &'a AtomicBool,
        ) -> BoxFuture<'a, Result<ExecCapture, zeeterm_core::error::ZeetermError>> {
            Box::pin(async move {
                if self.is_closed() {
                    return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                        rk::CONNECTION_CLOSED,
                        "closed",
                    )));
                }
                if cancel.load(Ordering::SeqCst) {
                    return Ok(ExecCapture {
                        cancelled: true,
                        exit_code: None,
                        ..ok_cap("")
                    });
                }
                if script.starts_with("# zt-op: host-prereq\n") {
                    return Ok(ok_cap(format!(
                        "OS=Linux\nHAS_SSH=1\nHAS_RSYNC=1\nRSYNC_LINE=rsync  version 3.5.0  protocol version 32\nBOOT_ID={}\nHAS_LN_T=1\nSSH_CONN=10.20.1.1 51000 {} 22\n",
                        self.boot_id, self.internal_ip
                    )));
                }
                if script.starts_with("# zt-op: write-token\n") {
                    if let Some(pos) = script.find(".zeeterm-direct-id-") {
                        let name: String = script[pos..]
                            .chars()
                            .take_while(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
                            })
                            .collect();
                        let val = unquote_after(script, "printf '%s\\n' ").unwrap_or_default();
                        self.tokens
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(name, val);
                    }
                    return Ok(ok_cap(format!("BOOT_ID={}\n", self.boot_id)));
                }
                if script.starts_with("# zt-op: write-ssh-cfg\n")
                    || script.starts_with("# zt-op: remove-home-temp\n")
                    || script.starts_with("# zt-op: cleanup-runner-files\n")
                {
                    if let Some(pos) = script.find(".zeeterm-direct-id-") {
                        let name: String = script[pos..]
                            .chars()
                            .take_while(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
                            })
                            .collect();
                        self.tokens
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .remove(&name);
                    }
                    return Ok(ok_cap(""));
                }
                if script.starts_with("# zt-op: ssh-g\n") {
                    return Ok(ok_cap("proxycommand none\n"));
                }
                if script.starts_with("# zt-op: ssh-probe\n") {
                    let name: String = script
                        .find(".zeeterm-direct-id-")
                        .map(|pos| {
                            script[pos..]
                                .chars()
                                .take_while(|c| {
                                    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let Some(peer) = self
                        .peer
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .as_ref()
                        .and_then(Weak::upgrade)
                    else {
                        return Ok(ok_cap(""));
                    };
                    let tok = peer
                        .tokens
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&name)
                        .cloned()
                        .unwrap_or_default();
                    return Ok(ok_cap(format!(
                        "REMOTE_TOKEN={tok}\nREMOTE_BOOT_ID={}\nREMOTE_RSYNC=1\n",
                        peer.boot_id
                    )));
                }
                if script.starts_with("# zt-op: query-home\n") {
                    return Ok(ok_cap(format!("HOME={}\n", self.home_dir)));
                }
                if script.starts_with("# zt-op: realpath-boot-batch\n") {
                    let mut out = format!("BOOT={}\n", self.boot_id);
                    let lines: Vec<&str> = script.lines().collect();
                    for (i, line) in lines.iter().enumerate() {
                        if let Some(p_raw) = unquote_after(line, "p=") {
                            let p = remote_path::normalize(&p_raw);
                            if let Some(item_line) = lines
                                .get(i + 2)
                                .and_then(|l| l.strip_prefix("printf 'ITEM="))
                            {
                                let idx_s = item_line.split("\\t").next().unwrap_or("0");
                                out.push_str(&format!("ITEM={idx_s}\t{p}\n"));
                            }
                        }
                    }
                    return Ok(ok_cap(out));
                }
                if script.starts_with("# zt-op: check-symlink-dirs\n") {
                    return Ok(ok_cap("OK=1\n"));
                }
                if script.starts_with("# zt-op: prepare-temp-dir\n") {
                    let root = unquote_after(script, "root=").unwrap_or_default();
                    let tmp = unquote_after(script, "tmp=").unwrap_or_default();
                    if !root.is_empty() {
                        self.put_dir(&root);
                    }
                    if !tmp.is_empty() {
                        self.put_dir(&tmp);
                    }
                    return Ok(ok_cap("READY=1\n"));
                }
                if script.starts_with("# zt-op: prepare-stage-dir\n") {
                    if let Some(st) = unquote_after(script, "d=") {
                        let inside = format!("{}/", remote_path::normalize(&st));
                        self.fs
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .retain(|k, _| !k.starts_with(&inside));
                        self.put_dir(&st);
                    }
                    return Ok(ok_cap(""));
                }
                if script.starts_with("# zt-op: exclusive-mkdir-batch\n") {
                    let mut out = String::new();
                    for line in script.lines() {
                        let Some(rest) = line.strip_prefix("do_one ") else {
                            continue;
                        };
                        let idx_s = rest.split_whitespace().next().unwrap_or("0");
                        let quoted = unquote_all_tokens(rest);
                        if quoted.len() < 2 {
                            continue;
                        }
                        let d = remote_path::normalize(&quoted[0]);
                        let owned = quoted[1] == "1";
                        let exists = self
                            .fs
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .contains_key(&d);
                        if exists {
                            if owned {
                                out.push_str(&format!("ITEM={idx_s}|OK\n"));
                                continue;
                            }
                            out.push_str(&format!("ITEM={idx_s}|TAKEN\n"));
                            break;
                        }
                        self.put_dir(&d);
                        out.push_str(&format!("ITEM={idx_s}|CREATED\n"));
                    }
                    return Ok(ok_cap(out));
                }
                if script.starts_with("# zt-op: chmod-top-dirs-batch\n") {
                    return Ok(ok_cap("CHMOD_OK=1\n"));
                }
                if script.starts_with("# zt-op: sub-mkdir-batch\n") {
                    let mut out = String::from("UMASK=0022\n");
                    for line in script.lines().filter(|l| l.starts_with("sub_dir '")) {
                        let q = unquote_all_tokens(line);
                        if let [idx, _, dir] = q.as_slice() {
                            self.put_dir(dir);
                            out.push_str(&format!("ITEM={idx}|CREATED|\n"));
                        }
                    }
                    return Ok(ok_cap(out));
                }
                if script.starts_with("# zt-op: land-staged-batch\n") {
                    let mut out = String::new();
                    for item in decode_land_script(script) {
                        let st = remote_path::normalize(&item.staged_path);
                        let dst = remote_path::normalize(&item.final_path);
                        let mut fs = self.fs.lock().unwrap_or_else(|p| p.into_inner());
                        let current = fs.get(&dst).map(|n| (n.size as u64, n.mtime));
                        if current != item.expected.map(|e| (e.size, e.mtime_sec)) {
                            out.push_str(&format!("ITEM={}|BLOCKED|\n", item.index));
                            continue;
                        }
                        let Some(node) = fs.remove(&st) else {
                            out.push_str(&format!("ITEM={}|GONE|\n", item.index));
                            continue;
                        };
                        let (size, tick) = (node.size, node.mtime);
                        fs.insert(dst, node);
                        // 每次写入的时间都不同，拿它当 inode
                        out.push_str(&format!(
                            "ITEM={}|HERE|1|{tick}|{size}|{tick}|{tick}\n",
                            item.index
                        ));
                    }
                    return Ok(ok_cap(out));
                }
                if script.starts_with("# zt-op: remove-temp-dir\n") {
                    let d_raw = unquote_after(script, "d=").unwrap_or_default();
                    if !d_raw.is_empty() {
                        let d = remote_path::normalize(&d_raw);
                        let prefix = format!("{d}/");
                        self.fs
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .retain(|k, _| k != &d && !k.starts_with(&prefix));
                    }
                    return Ok(ok_cap("CLEANED=1\n"));
                }
                if script.starts_with("# zt-op: stop-task\n") {
                    let tag = unquote_after(script, "tag=").unwrap_or_default();
                    self.procs
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .retain(|(_, t)| t != &tag);
                    return Ok(ok_cap("STOP_RESULT=STOPPED\n"));
                }
                if script.starts_with("# zt-op: clean-stale-temp\n") {
                    return Ok(ok_cap("STATUS=GONE\n"));
                }
                Ok(ok_cap(""))
            })
        }

        fn exec_script_streaming<'a>(
            &'a self,
            script: &'a str,
            _idle_timeout: Option<Duration>,
            _tail_bytes: usize,
            cancel: &'a AtomicBool,
            on_chunk: &'a (dyn Fn(ExecStreamKind, &[u8]) + Send + Sync),
        ) -> BoxFuture<'a, Result<ExecStreamCapture, zeeterm_core::error::ZeetermError>> {
            Box::pin(async move {
                if self.is_closed() {
                    return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                        rk::CONNECTION_CLOSED,
                        "closed",
                    )));
                }
                if script.starts_with("# zt-op: scan-tree\n") {
                    while self.hold_verify_scan.load(Ordering::SeqCst)
                        && !cancel.load(Ordering::SeqCst)
                        && !self.is_closed()
                    {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                    let root = remote_path::normalize(
                        &unquote_after(script, "root=").unwrap_or_else(|| "/".to_owned()),
                    );
                    let tops_line = script
                        .lines()
                        .find(|l| l.starts_with("for item in "))
                        .unwrap_or("");
                    let raw_tops = tops_line
                        .strip_prefix("for item in ")
                        .and_then(|s| s.strip_suffix("; do"))
                        .unwrap_or("");
                    let wanted: HashSet<String> = unquote_all_tokens(raw_tops)
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect();
                    let root_prefix = if root == "/" {
                        "/".to_owned()
                    } else {
                        format!("{root}/")
                    };
                    let snap: Vec<(String, LiveNode)> = self
                        .fs
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let mut out = Vec::new();
                    for (p, n) in snap {
                        let Some(rel) = p.strip_prefix(&root_prefix) else {
                            continue;
                        };
                        let top_seg = rel.split('/').next().unwrap_or(rel);
                        if rel.is_empty() || !wanted.contains(top_seg) {
                            continue;
                        }
                        let (code, mode_oct) = match n.kind {
                            EntryKindTag::File => ("F", "644"),
                            EntryKindTag::Dir => ("D", "755"),
                            EntryKindTag::Symlink => ("L", "0"),
                            EntryKindTag::Special => ("S", "0"),
                        };
                        out.extend_from_slice(
                            format!(
                                "{code}\0./{rel}\0{}\0{}\0{}\0{mode_oct}\0",
                                n.size, n.mtime, n.ctime
                            )
                            .as_bytes(),
                        );
                    }
                    if !out.is_empty() {
                        on_chunk(ExecStreamKind::Stdout, &out);
                    }
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: out.len() as u64,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                }

                if script.starts_with("# zt-op: land-receipts\n") {
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: 0,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                }
                if script.starts_with("# zt-op: stage-idents\n") {
                    let stage = format!("{}/", unquote_after(script, "d=").unwrap_or_default());
                    let mut out = String::new();
                    for (path, n) in self.fs.lock().unwrap_or_else(|p| p.into_inner()).iter() {
                        if let Some(rel) = path.strip_prefix(&stage)
                            && n.kind == EntryKindTag::File
                        {
                            let (size, tick) = (n.size, n.mtime);
                            out.push_str(&format!("1\0{tick}\0{size}\0{tick}\0{rel}\0"));
                        }
                    }
                    on_chunk(ExecStreamKind::Stdout, out.as_bytes());
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        stdout_total_bytes: out.len() as u64,
                        stderr_total_bytes: 0,
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                }

                let tag = unquote_after(script, "ZT_TASK=").unwrap_or_default();
                let Some(peer) = self
                    .peer
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .and_then(Weak::upgrade)
                else {
                    return Ok(ExecStreamCapture {
                        stdout_tail: String::new(),
                        stderr_tail: "missing peer".to_owned(),
                        stdout_total_bytes: 0,
                        stderr_total_bytes: 12,
                        exit_code: Some(1),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                    });
                };
                let pid = {
                    let mut g = self.next_pid.lock().unwrap_or_else(|p| p.into_inner());
                    *g += 1;
                    *g
                };
                self.procs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((pid, tag.clone()));
                peer.procs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((pid + 1000, tag.clone()));
                on_chunk(
                    ExecStreamKind::Stdout,
                    format!("__ZT_PID={pid}\n").as_bytes(),
                );

                if self.hold_transfer.load(Ordering::SeqCst) {
                    on_chunk(
                        ExecStreamKind::Stdout,
                        b"     25,165,824  39%   42.50MB/s    0:00:01 (xfr#1, to-chk=1/3)\r",
                    );
                    while self.hold_transfer.load(Ordering::SeqCst)
                        && !cancel.load(Ordering::SeqCst)
                        && !self.is_closed()
                    {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                    if self.is_closed() {
                        return Err(zeeterm_core::error::ZeetermError::Shell(Reason::new(
                            rk::CONNECTION_CLOSED,
                            "closed",
                        )));
                    }
                    if cancel.load(Ordering::SeqCst) {
                        return Ok(ExecStreamCapture {
                            stdout_tail: String::new(),
                            stderr_tail: String::new(),
                            stdout_total_bytes: 64,
                            stderr_total_bytes: 0,
                            exit_code: None,
                            timed_out: false,
                            cancelled: true,
                            duration_ms: 10,
                        });
                    }
                }

                let raw = decode_files_from_write_script(script).unwrap_or_default();
                let rels: Vec<String> = raw
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| String::from_utf8(s.to_vec()).ok())
                    .collect();
                let rsync_line = script
                    .lines()
                    .find(|l| l.starts_with("rsync "))
                    .unwrap_or("")
                    .trim_end_matches(" &");
                let after_sep = rsync_line.split(" -- ").nth(1).unwrap_or("");
                let src_root = unquote_after(after_sep, "").unwrap_or_default();
                let dst_spec = after_sep
                    .find("' ")
                    .and_then(|pos| unquote_after(&after_sep[pos + 2..], ""))
                    .unwrap_or_default();
                let dst_root = dst_spec
                    .rsplit_once(':')
                    .map(|(_, p)| p.to_owned())
                    .unwrap_or_default();

                let mut sent = 0usize;
                for rel in &rels {
                    let sp = remote_path::normalize(&remote_path::join(&src_root, rel));
                    let dp = remote_path::normalize(&remote_path::join(&dst_root, rel));
                    let node = self
                        .fs
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&sp)
                        .cloned();
                    if let Some(n) = node {
                        match n.kind {
                            EntryKindTag::Dir => peer.put_dir(&dp),
                            EntryKindTag::File => {
                                peer.put_file_sized(&dp, n.size);
                                sent += n.size;
                            }
                            _ => {}
                        }
                    }
                }
                on_chunk(
                    ExecStreamKind::Stdout,
                    format!("  {sent} 100%   58.00MB/s    0:00:00 (xfr#2, to-chk=0/3)\r")
                        .as_bytes(),
                );
                self.procs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|(_, t)| t != &tag);
                peer.procs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|(_, t)| t != &tag);
                if self
                    .arm_peer_verify_hold_after_rsync
                    .swap(false, Ordering::SeqCst)
                {
                    peer.hold_verify_scan.store(true, Ordering::SeqCst);
                }
                Ok(ExecStreamCapture {
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    stdout_total_bytes: 96,
                    stderr_total_bytes: 0,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    duration_ms: 2,
                })
            })
        }
    }

    struct LiveDemoRig {
        src_host: Arc<ScriptFakeDirectHost>,
        dst_host: Arc<ScriptFakeDirectHost>,
        src_slot: DirectEndpointSlot,
    }

    static LIVE_RIG: OnceLock<Mutex<Option<LiveDemoRig>>> = OnceLock::new();

    fn rig_slot() -> &'static Mutex<Option<LiveDemoRig>> {
        LIVE_RIG.get_or_init(|| Mutex::new(None))
    }

    fn reset_rig(
        view: &mut SftpDemo,
        window: &mut Window,
        cx: &mut Context<SftpDemo>,
    ) -> LiveDemoRig {
        view.host_label = "db-1".to_owned();
        view.local_hidden = false;
        if view.left_remote.is_none() {
            view.request_left_target(
                super::super::left_remote::LeftTarget::Host {
                    id: 902,
                    label: "web-1".to_owned(),
                },
                window,
                cx,
            );
        }
        view.fixture_navigate("/srv/data", super::super::model::NavMode::Visit, cx);
        view.dialog = None;
        view.transfers.clear();
        view.direct_jobs.clear();
        view.queue_expanded_history.clear();
        view.queue_open = true;
        view.queue_history_open = false;
        view.queue_height = Some(250.0);

        let key_src = "deploy@10.20.1.11:22";
        let key_dst = "deploy@10.20.1.12:22";
        direct_route_cache().invalidate_host(key_src);
        direct_route_cache().invalidate_host(key_dst);

        let src_host = ScriptFakeDirectHost::new(key_src, "boot-live-web-1", "10.20.1.11");
        let dst_host = ScriptFakeDirectHost::new(key_dst, "boot-live-db-1", "10.20.1.12");
        ScriptFakeDirectHost::link(&src_host, &dst_host);

        let src_ep = DirectLiveEndpoint {
            server_key: key_src.to_owned(),
            host: Arc::clone(&src_host) as Arc<dyn DirectHost>,
            spec: DirectEndpointSpec {
                label: "web-1".to_owned(),
                saved_host: "10.20.1.11".to_owned(),
                saved_port: 22,
                username: "deploy".to_owned(),
            },
        };
        let dst_ep = DirectLiveEndpoint {
            server_key: key_dst.to_owned(),
            host: Arc::clone(&dst_host) as Arc<dyn DirectHost>,
            spec: DirectEndpointSpec {
                label: "db-1".to_owned(),
                saved_host: "10.20.1.12".to_owned(),
                saved_port: 22,
                username: "deploy".to_owned(),
            },
        };

        let src_slot: DirectEndpointSlot = Arc::new(Mutex::new(Some(src_ep.clone())));
        if let Some(left) = view.left_remote_entity() {
            left.update(cx, |child, _| {
                *child
                    .direct_endpoint
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(src_ep);
            });
        }
        *view
            .direct_endpoint
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(dst_ep);

        let rig = LiveDemoRig {
            src_host: Arc::clone(&src_host),
            dst_host: Arc::clone(&dst_host),
            src_slot: Arc::clone(&src_slot),
        };
        *rig_slot().lock().unwrap_or_else(|p| p.into_inner()) = Some(LiveDemoRig {
            src_host,
            dst_host,
            src_slot,
        });
        rig
    }

    fn make_clip_source(src_slot: &DirectEndpointSlot) -> ClipSource {
        ClipSource {
            view: 9902,
            server_key: Some("deploy@10.20.1.11:22".to_owned()),
            provider: None,
            source_slot: None,
            direct_slot: Some(Arc::downgrade(src_slot)),
            host_label: Some("web-1".to_owned()),
        }
    }

    pub(super) fn run_step(
        view: &mut SftpDemo,
        step: &str,
        window: &mut Window,
        cx: &mut Context<SftpDemo>,
    ) -> Result<bool, String> {
        view.poll_events(window, cx);
        match step {
            // 1. 跑假服务器得到的真实传输中画面（含非零总大小、推/拉方向与地址）
            "start_transfer" => {
                let rig = reset_rig(view, window, cx);
                rig.src_host
                    .put_file_sized("/srv/www/releases/app-v2.tar.gz", 48_234_496);
                rig.src_host
                    .put_file_sized("/srv/www/releases/worker.bin", 16_777_216);
                rig.src_host.hold_transfer.store(true, Ordering::SeqCst);
                let clip_src = make_clip_source(&rig.src_slot);
                view.start_direct_transfer(
                    vec![ClipItem {
                        path: "/srv/www/releases".to_owned(),
                        is_dir: true,
                    }],
                    Some("/srv/data".to_owned()),
                    clip_src,
                    cx,
                );
                Ok(true)
            }
            "wait_transferring" => Ok(view.transfers.first().is_some_and(|row| {
                row.total_bytes == 65_011_712
                    && row.done_bytes == 25_165_824
                    && row.direct.as_ref().is_some_and(|m| {
                        m.state == DirectJobState::Transferring
                            && m.direction_used == Some(DirectDirection::Push)
                    })
            })),
            // 2. 放行 rsync 并挂在收尾核对阶段，真实展示「核对中」状态
            "advance_to_verifying" => {
                if let Some(rig) = rig_slot()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                {
                    rig.src_host
                        .arm_peer_verify_hold_after_rsync
                        .store(true, Ordering::SeqCst);
                    rig.src_host.hold_transfer.store(false, Ordering::SeqCst);
                }
                Ok(true)
            }
            "wait_verifying" => Ok(view.transfers.first().is_some_and(|row| {
                row.total_bytes == 65_011_712
                    && row
                        .direct
                        .as_ref()
                        .is_some_and(|m| m.state == DirectJobState::Verifying)
            })),
            "finish_verifying" => {
                if let Some(rig) = rig_slot()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                {
                    rig.dst_host.hold_verify_scan.store(false, Ordering::SeqCst);
                }
                Ok(true)
            }
            "wait_done" => Ok(view.transfers.first().is_some_and(|row| {
                row.direct
                    .as_ref()
                    .is_some_and(|m| m.state == DirectJobState::Done)
            })),
            // 3. 真实假服务器驱动出的顶层单文件同名面板（覆盖 / 跳过 / 改名）
            "start_conflict_file" => {
                let rig = reset_rig(view, window, cx);
                rig.src_host
                    .put_file_sized("/srv/www/app.tar.gz", 48_234_496);
                rig.dst_host
                    .put_file_sized("/srv/data/app.tar.gz", 41_943_040);
                let clip_src = make_clip_source(&rig.src_slot);
                view.start_direct_transfer(
                    vec![ClipItem {
                        path: "/srv/www/app.tar.gz".to_owned(),
                        is_dir: false,
                    }],
                    Some("/srv/data".to_owned()),
                    clip_src,
                    cx,
                );
                Ok(true)
            }
            "wait_conflict" => Ok(view.front_direct_conflict().is_some()),
            "cancel_front" => {
                if let Some(id) = view.transfers.first().map(|r| r.id) {
                    view.cancel_direct_transfer(id, cx);
                }
                Ok(true)
            }
            "wait_cancelled" => Ok(view.transfers.first().is_some_and(|row| {
                row.direct
                    .as_ref()
                    .is_some_and(|m| m.state == DirectJobState::Cancelled)
            })),
            // 4. 真实假服务器驱动出的顶层文件夹同名面板（4 种选择）
            "start_conflict_dir" => {
                let rig = reset_rig(view, window, cx);
                rig.src_host
                    .put_file_sized("/srv/www/releases/app-v2.tar.gz", 48_234_496);
                rig.src_host
                    .put_file_sized("/srv/www/releases/config.toml", 4_096);
                rig.dst_host
                    .put_file_sized("/srv/data/releases/existing.toml", 2_048);
                let clip_src = make_clip_source(&rig.src_slot);
                view.start_direct_transfer(
                    vec![ClipItem {
                        path: "/srv/www/releases".to_owned(),
                        is_dir: true,
                    }],
                    Some("/srv/data".to_owned()),
                    clip_src,
                    cx,
                );
                Ok(true)
            }
            // 5. 「需要处理」里重新选择：先选「合并，同名文件跳过」进传输中，再断线 + 目标目录内文件被外部创建/修改 + 重连，弹出带变化文件清单的目录重选面板！
            "answer_merge_skip_and_hold" => {
                if let Some(rig) = rig_slot()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                {
                    rig.src_host.hold_transfer.store(true, Ordering::SeqCst);
                }
                view.answer_direct_conflict(
                    DirectUiConflictAction::DirMergeSkipExisting,
                    window,
                    cx,
                );
                Ok(true)
            }
            "wait_transferring_any" => Ok(view.transfers.first().is_some_and(|row| {
                row.direct
                    .as_ref()
                    .is_some_and(|m| m.state == DirectJobState::Transferring)
            })),
            "disconnect_target" => {
                if let Some(rig) = rig_slot()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                {
                    rig.dst_host.closed.store(true, Ordering::SeqCst);
                    rig.src_host.hold_transfer.store(false, Ordering::SeqCst);
                }
                view.handle_direct_disconnect(cx);
                Ok(true)
            }
            "wait_unknown" => Ok(view.transfers.first().is_some_and(|row| {
                row.direct
                    .as_ref()
                    .is_some_and(|m| m.state == DirectJobState::StatusUnknown)
            })),
            "modify_target_and_reconnect" => {
                let dst_ep_opt = if let Some(rig) = rig_slot()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                {
                    rig.dst_host
                        .put_file_sized("/srv/data/releases/app-v2.tar.gz", 12_345);
                    rig.dst_host
                        .put_file_sized("/srv/data/releases/config.toml", 8_192);
                    rig.dst_host.closed.store(false, Ordering::SeqCst);
                    Some(DirectLiveEndpoint {
                        server_key: "deploy@10.20.1.12:22".to_owned(),
                        host: Arc::clone(&rig.dst_host) as Arc<dyn DirectHost>,
                        spec: DirectEndpointSpec {
                            label: "db-1".to_owned(),
                            saved_host: "10.20.1.12".to_owned(),
                            saved_port: 22,
                            username: "deploy".to_owned(),
                        },
                    })
                } else {
                    None
                };
                if let Some(dst_ep) = dst_ep_opt {
                    *view
                        .direct_endpoint
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Some(dst_ep);
                    view.resume_unknown_direct_jobs_if_connected(cx);
                }
                Ok(true)
            }
            "wait_rechoose" => Ok(view
                .front_direct_conflict()
                .is_some_and(|(_, c, _)| !c.changed_files.is_empty())),
            other => Err(format!("未知的 u80_live 步骤：{other:?}")),
        }
    }
}

/// 菜单里这个动作能不能点：`None` = 菜单里没有，`Some(true)` = 可点，`Some(false)` = 置灰。
#[cfg(debug_assertions)]
fn find_enabled(nodes: &[MenuNode], action: MenuAction) -> Option<bool> {
    for node in nodes {
        match node {
            MenuNode::Item {
                action: a, reason, ..
            } if *a == action => return Some(reason.is_none()),
            MenuNode::Submenu { children, .. } => {
                if let Some(found) = find_enabled(children, action) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}
