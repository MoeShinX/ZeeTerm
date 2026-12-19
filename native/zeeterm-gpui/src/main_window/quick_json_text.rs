//! 快捷命令 JSON 导入导出界面文案（U64）。所有界面文字走 `QuickJsonMsg` 的 `zh()` / `en()`，
//! 命令名称、内容、分组名、未知颜色 id 和系统错误原文原样显示。

use zeeterm_core::quick_commands::{
    COLOR_MAX_CHARS, COMMAND_MAX_CHARS, GROUP_MAX_CHARS, NAME_MAX_CHARS, QuickImportLimitError,
    QuickImportMode, QuickImportPlan, QuickItemError, QuickJsonError,
};

use crate::i18n::{Msg, colon, count, is_en, quote, t};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuickJsonMsg {
    Title,
    Source,
    ChooseFile,
    Cancel,
    ModeLabel,
    ModeMerge,
    ModeReplace,
    ImportMergeBtn,
    ImportReplaceBtn,
    ConfirmReplaceBtn,
    ReplaceConfirmPre,
    ReplaceConfirmMid,
    ReplaceConfirmPost,
    SummaryImportPre,
    SummaryImportPost,
    SummaryDupPre,
    SummaryDupPost,
    SummaryInvalidPre,
    SummaryInvalidPost,
    BadgeMultiline,
    BadgeDuplicate,
    UnknownColorPre,
    UnknownColorPost,
    InvalidSectionTitle,
    EmptyTitle,
    EmptyHint,
    ProblemTooLarge,
    ProblemBadUtf8,
    ProblemInvalidJsonPrefix,
    ProblemInvalidFormat,
    ProblemUnsupportedVersionPre,
    ProblemUnsupportedVersionPost,
    ProblemUnreadablePrefix,
    ProblemHint,
    LimitCountPre,
    LimitCountMid,
    LimitCountExcessPre,
    LimitCountPost,
    LimitBytesPre,
    LimitBytesMid,
    LimitBytesExcessPre,
    LimitBytesPost,
    ErrNotObject,
    ErrMissingName,
    ErrNameTooLongPre,
    ErrNameControl,
    ErrMissingCommand,
    ErrCommandTooLongPre,
    ErrCommandControl,
    ErrInvalidGroup,
    ErrGroupTooLongPre,
    ErrGroupControl,
    ErrInvalidColor,
    ErrColorTooLongPre,
    ErrColorControl,
    ErrInvalidEnter,
    ErrInvalidNoSuggest,
    ErrCharsSuffix,
    EntryIndexPrefix,
    EntryIndexSuffix,
    ImportedMergePrefix,
    ImportedReplacePrefix,
    ExportedPrefix,
    CommandSuffix,
    ExportTemplateDone,
    ExportFailedPrefix,
}

impl Msg for QuickJsonMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::Title => "导入快捷命令",
            Self::Source => "来源",
            Self::ChooseFile => "选择其他文件…",
            Self::Cancel => "取消",
            Self::ModeLabel => "导入方式",
            Self::ModeMerge => "合并（追加，跳过重复）",
            Self::ModeReplace => "替换（清空现有）",
            Self::ImportMergeBtn => "导入",
            Self::ImportReplaceBtn => "替换导入",
            Self::ConfirmReplaceBtn => "确认替换",
            Self::ReplaceConfirmPre => "将清空现有的 ",
            Self::ReplaceConfirmMid => " 条快捷命令，并替换为文件中的 ",
            Self::ReplaceConfirmPost => " 条。请再次点击「确认替换」继续。",
            Self::SummaryImportPre => "可导入 ",
            Self::SummaryImportPost => " 条",
            Self::SummaryDupPre => "，重复跳过 ",
            Self::SummaryDupPost => " 条",
            Self::SummaryInvalidPre => "，无效跳过 ",
            Self::SummaryInvalidPost => " 条",
            Self::BadgeMultiline => "多行",
            Self::BadgeDuplicate => "重复，将跳过",
            Self::UnknownColorPre => "未知颜色",
            Self::UnknownColorPost => "，已当作默认无色",
            Self::InvalidSectionTitle => "以下条目不合法，已跳过",
            Self::EmptyTitle => "这份文件里没有快捷命令",
            Self::EmptyHint => "文件里的 commands 数组为空。",
            Self::ProblemTooLarge => "文件超过 256 KB 上限，无法读取",
            Self::ProblemBadUtf8 => "文件不是合法的 UTF-8 编码",
            Self::ProblemInvalidJsonPrefix => "JSON 格式不正确：",
            Self::ProblemInvalidFormat => "不是 ZeeTerm 快捷命令文件",
            Self::ProblemUnsupportedVersionPre => "文件版本（v",
            Self::ProblemUnsupportedVersionPost => "）太新，当前版本不支持",
            Self::ProblemUnreadablePrefix => "读不了这个文件：",
            Self::ProblemHint => {
                "请确认文件是 UTF-8 编码的 ZeeTerm 快捷命令 JSON（支持包装格式和裸数组），且不超过 256 KB。也可以先导出样板参考格式。"
            }
            Self::LimitCountPre => "导入后共 ",
            Self::LimitCountMid => " 条，超过上限 ",
            Self::LimitCountExcessPre => " 条（超出 ",
            Self::LimitCountPost => " 条），无法导入。",
            Self::LimitBytesPre => "导入后整份数据共 ",
            Self::LimitBytesMid => " 字节，超过 256 KB 上限（超出 ",
            Self::LimitBytesExcessPre => "",
            Self::LimitBytesPost => " 字节），无法导入。",
            Self::ErrNotObject => "条目不是 JSON 对象",
            Self::ErrMissingName => "缺少名称（name）或名称为空",
            Self::ErrNameTooLongPre => "名称不能超过 ",
            Self::ErrNameControl => "名称不能包含控制字符",
            Self::ErrMissingCommand => "缺少命令（command）或命令为空",
            Self::ErrCommandTooLongPre => "命令不能超过 ",
            Self::ErrCommandControl => "命令只能包含换行和 Tab 控制字符",
            Self::ErrInvalidGroup => "分组（group）必须是字符串",
            Self::ErrGroupTooLongPre => "分组名不能超过 ",
            Self::ErrGroupControl => "分组名不能包含控制字符",
            Self::ErrInvalidColor => "颜色（color）必须是字符串",
            Self::ErrColorTooLongPre => "颜色标识不能超过 ",
            Self::ErrColorControl => "颜色标识不能包含控制字符",
            Self::ErrInvalidEnter => "enter 必须是布尔值（true / false）",
            Self::ErrInvalidNoSuggest => "no_suggest 必须是布尔值（true / false）",
            Self::ErrCharsSuffix => " 个字符",
            Self::EntryIndexPrefix => "第 ",
            Self::EntryIndexSuffix => " 条",
            Self::ImportedMergePrefix => "已导入 ",
            Self::ImportedReplacePrefix => "已替换为 ",
            Self::ExportedPrefix => "已导出 ",
            Self::CommandSuffix => " 条快捷命令",
            Self::ExportTemplateDone => "已导出快捷命令 JSON 样板",
            Self::ExportFailedPrefix => "导出失败：",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::Title => "Import Quick Commands",
            Self::Source => "Source",
            Self::ChooseFile => "Choose Another File…",
            Self::Cancel => "Cancel",
            Self::ModeLabel => "Import mode",
            Self::ModeMerge => "Merge (append, skip duplicates)",
            Self::ModeReplace => "Replace (clear existing)",
            Self::ImportMergeBtn => "Import",
            Self::ImportReplaceBtn => "Replace & Import",
            Self::ConfirmReplaceBtn => "Confirm Replace",
            Self::ReplaceConfirmPre => "This will clear your ",
            Self::ReplaceConfirmMid => " existing quick commands and replace them with ",
            Self::ReplaceConfirmPost => " imported items. Click \"Confirm Replace\" to proceed.",
            Self::SummaryImportPre => "Ready to import ",
            Self::SummaryImportPost => "",
            Self::SummaryDupPre => ", skipping ",
            Self::SummaryDupPost => " duplicate(s)",
            Self::SummaryInvalidPre => ", skipping ",
            Self::SummaryInvalidPost => " invalid",
            Self::BadgeMultiline => "Multi-line",
            Self::BadgeDuplicate => "Duplicate",
            Self::UnknownColorPre => "Unknown color ",
            Self::UnknownColorPost => "; treated as default (no color)",
            Self::InvalidSectionTitle => "Invalid entries (skipped)",
            Self::EmptyTitle => "No quick commands in this file",
            Self::EmptyHint => "The commands array is empty.",
            Self::ProblemTooLarge => "File exceeds the 256 KB limit and was not read",
            Self::ProblemBadUtf8 => "File is not valid UTF-8",
            Self::ProblemInvalidJsonPrefix => "Invalid JSON: ",
            Self::ProblemInvalidFormat => "Not a ZeeTerm quick commands file",
            Self::ProblemUnsupportedVersionPre => "File version (v",
            Self::ProblemUnsupportedVersionPost => ") is too new for this version of ZeeTerm",
            Self::ProblemUnreadablePrefix => "Could not read this file: ",
            Self::ProblemHint => {
                "Make sure the file is UTF-8 encoded ZeeTerm quick commands JSON (wrapped object or bare array) within 256 KB. You can export the JSON template as a reference."
            }
            Self::LimitCountPre => "Resulting total is ",
            Self::LimitCountMid => " items, exceeding the limit of ",
            Self::LimitCountExcessPre => " (over by ",
            Self::LimitCountPost => "); cannot import.",
            Self::LimitBytesPre => "Resulting size is ",
            Self::LimitBytesMid => " bytes, exceeding the 256 KB limit (over by ",
            Self::LimitBytesExcessPre => "",
            Self::LimitBytesPost => " bytes); cannot import.",
            Self::ErrNotObject => "Entry is not a JSON object",
            Self::ErrMissingName => "Missing or empty name",
            Self::ErrNameTooLongPre => "Name must be at most ",
            Self::ErrNameControl => "Name cannot contain control characters",
            Self::ErrMissingCommand => "Missing or empty command",
            Self::ErrCommandTooLongPre => "Command must be at most ",
            Self::ErrCommandControl => {
                "Command may only contain line breaks and Tab as control characters"
            }
            Self::ErrInvalidGroup => "group must be a string",
            Self::ErrGroupTooLongPre => "Group name must be at most ",
            Self::ErrGroupControl => "Group name cannot contain control characters",
            Self::ErrInvalidColor => "color must be a string",
            Self::ErrColorTooLongPre => "Color id must be at most ",
            Self::ErrColorControl => "Color id cannot contain control characters",
            Self::ErrInvalidEnter => "enter must be a boolean (true / false)",
            Self::ErrInvalidNoSuggest => "no_suggest must be a boolean (true / false)",
            Self::ErrCharsSuffix => " characters",
            Self::EntryIndexPrefix => "#",
            Self::EntryIndexSuffix => "",
            Self::ImportedMergePrefix => "Imported ",
            Self::ImportedReplacePrefix => "Replaced with ",
            Self::ExportedPrefix => "Exported ",
            Self::CommandSuffix => " quick commands",
            Self::ExportTemplateDone => "Exported quick commands JSON template",
            Self::ExportFailedPrefix => "Export failed: ",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Title => "Impor Perintah Cepat",
            Self::Source => "Sumber",
            Self::ChooseFile => "Pilih Berkas Lain…",
            Self::Cancel => "Batal",
            Self::ModeLabel => "Mode impor",
            Self::ModeMerge => "Gabungkan (tambah, lewati duplikat)",
            Self::ModeReplace => "Ganti (bersihkan yang ada)",
            Self::ImportMergeBtn => "Impor",
            Self::ImportReplaceBtn => "Ganti & Impor",
            Self::ConfirmReplaceBtn => "Konfirmasi Ganti",
            Self::ReplaceConfirmPre => "Ini akan membersihkan ",
            Self::ReplaceConfirmMid => " perintah cepat yang ada dan menggantinya dengan ",
            Self::ReplaceConfirmPost => {
                " item diimpor. Klik \"Konfirmasi Ganti\" untuk melanjutkan."
            }
            Self::SummaryImportPre => "Siap impor ",
            Self::SummaryImportPost => "",
            Self::SummaryDupPre => ", melewati ",
            Self::SummaryDupPost => " duplikat",
            Self::SummaryInvalidPre => ", melewati ",
            Self::SummaryInvalidPost => " tidak valid",
            Self::BadgeMultiline => "Multi-baris",
            Self::BadgeDuplicate => "Gandakan",
            Self::UnknownColorPre => "Warna tidak diketahui ",
            Self::UnknownColorPost => "; diperlakukan sebagai default (tanpa warna)",
            Self::InvalidSectionTitle => "Entri tidak valid (dilewati)",
            Self::EmptyTitle => "Tidak ada perintah cepat dalam berkas ini",
            Self::EmptyHint => "Array commands kosong.",
            Self::ProblemTooLarge => "Berkas melebihi batas 256 KB dan tidak dibaca",
            Self::ProblemBadUtf8 => "Berkas bukan UTF-8 yang valid",
            Self::ProblemInvalidJsonPrefix => "JSON tidak valid: ",
            Self::ProblemInvalidFormat => "Bukan berkas perintah cepat ZeeTerm",
            Self::ProblemUnsupportedVersionPre => "Versi berkas (v",
            Self::ProblemUnsupportedVersionPost => ") terlalu baru untuk versi ZeeTerm ini",
            Self::ProblemUnreadablePrefix => "Tidak dapat membaca berkas ini: ",
            Self::ProblemHint => {
                "Pastikan berkas adalah JSON perintah cepat ZeeTerm berkode UTF-8 (objek terbungkus atau array polos) dalam 256 KB. Anda dapat mengekspor template JSON sebagai referensi."
            }
            Self::LimitCountPre => "Total hasil adalah ",
            Self::LimitCountMid => " item, melebihi batas ",
            Self::LimitCountExcessPre => " (kelebihan ",
            Self::LimitCountPost => "); tidak dapat diimpor.",
            Self::LimitBytesPre => "Ukuran hasil adalah ",
            Self::LimitBytesMid => " byte, melebihi batas 256 KB (kelebihan ",
            Self::LimitBytesExcessPre => "",
            Self::LimitBytesPost => " byte); tidak dapat diimpor.",
            Self::ErrNotObject => "Entri bukan objek JSON",
            Self::ErrMissingName => "Nama hilang atau kosong",
            Self::ErrNameTooLongPre => "Nama maksimal ",
            Self::ErrNameControl => "Nama tidak boleh berisi karakter kontrol",
            Self::ErrMissingCommand => "Perintah hilang atau kosong",
            Self::ErrCommandTooLongPre => "Perintah maksimal ",
            Self::ErrCommandControl => {
                "Perintah hanya boleh berisi line break dan Tab sebagai karakter kontrol"
            }
            Self::ErrInvalidGroup => "grup harus berupa string",
            Self::ErrGroupTooLongPre => "Nama grup maksimal ",
            Self::ErrGroupControl => "Nama grup tidak boleh berisi karakter kontrol",
            Self::ErrInvalidColor => "warna harus berupa string",
            Self::ErrColorTooLongPre => "ID warna maksimal ",
            Self::ErrColorControl => "ID warna tidak boleh berisi karakter kontrol",
            Self::ErrInvalidEnter => "enter harus boolean (true / false)",
            Self::ErrInvalidNoSuggest => "no_suggest harus boolean (true / false)",
            Self::ErrCharsSuffix => " karakter",
            Self::EntryIndexPrefix => "#",
            Self::EntryIndexSuffix => "",
            Self::ImportedMergePrefix => "Diimpor ",
            Self::ImportedReplacePrefix => "Diganti dengan ",
            Self::ExportedPrefix => "Diekspor ",
            Self::CommandSuffix => " perintah cepat",
            Self::ExportTemplateDone => "Template JSON perintah cepat diekspor",
            Self::ExportFailedPrefix => "Ekspor gagal: ",
        }
    }
}

pub(super) fn source_line(path_shown: &str) -> String {
    colon(t(QuickJsonMsg::Source), path_shown)
}

pub(super) fn summary_line(plan: &QuickImportPlan) -> String {
    let mut out = if is_en() {
        format!(
            "{}{}",
            t(QuickJsonMsg::SummaryImportPre),
            count(
                plan.to_import as u64,
                t(QuickJsonMsg::SummaryImportPost),
                "item",
                "items",
            )
        )
    } else if crate::i18n::is_id() {
        // `SummaryImportPost` 的印尼文是空串（英文靠 `count` 补名词），这里直接用「item」。
        format!(
            "{}{} item",
            t(QuickJsonMsg::SummaryImportPre),
            plan.to_import,
        )
    } else {
        format!(
            "{}{}{}",
            t(QuickJsonMsg::SummaryImportPre),
            plan.to_import,
            t(QuickJsonMsg::SummaryImportPost),
        )
    };
    if plan.skipped_duplicates > 0 {
        out.push_str(&format!(
            "{}{}{}",
            t(QuickJsonMsg::SummaryDupPre),
            plan.skipped_duplicates,
            t(QuickJsonMsg::SummaryDupPost),
        ));
    }
    if plan.skipped_invalid > 0 {
        out.push_str(&format!(
            "{}{}{}",
            t(QuickJsonMsg::SummaryInvalidPre),
            plan.skipped_invalid,
            t(QuickJsonMsg::SummaryInvalidPost),
        ));
    }
    out
}

pub(super) fn replace_confirm_warning(existing: usize, incoming: usize) -> String {
    format!(
        "{}{existing}{}{incoming}{}",
        t(QuickJsonMsg::ReplaceConfirmPre),
        t(QuickJsonMsg::ReplaceConfirmMid),
        t(QuickJsonMsg::ReplaceConfirmPost),
    )
}

pub(super) fn unknown_color_note(raw: &str) -> String {
    format!(
        "{}{}{}",
        t(QuickJsonMsg::UnknownColorPre),
        quote(raw),
        t(QuickJsonMsg::UnknownColorPost),
    )
}

pub(super) fn limit_error_text(err: &QuickImportLimitError) -> String {
    match err {
        QuickImportLimitError::TooManyCommands { total, max, excess } => format!(
            "{}{total}{}{max}{}{excess}{}",
            t(QuickJsonMsg::LimitCountPre),
            t(QuickJsonMsg::LimitCountMid),
            t(QuickJsonMsg::LimitCountExcessPre),
            t(QuickJsonMsg::LimitCountPost),
        ),
        QuickImportLimitError::TooLargeBytes {
            total_bytes,
            excess_bytes,
            ..
        } => format!(
            "{}{total_bytes}{}{}{excess_bytes}{}",
            t(QuickJsonMsg::LimitBytesPre),
            t(QuickJsonMsg::LimitBytesMid),
            t(QuickJsonMsg::LimitBytesExcessPre),
            t(QuickJsonMsg::LimitBytesPost),
        ),
    }
}

pub(super) fn parse_error_headline(err: &QuickJsonError) -> String {
    match err {
        QuickJsonError::TooLarge { .. } => t(QuickJsonMsg::ProblemTooLarge).to_owned(),
        QuickJsonError::InvalidJson(detail) => {
            format!("{}{detail}", t(QuickJsonMsg::ProblemInvalidJsonPrefix))
        }
        QuickJsonError::InvalidFormat => t(QuickJsonMsg::ProblemInvalidFormat).to_owned(),
        QuickJsonError::UnsupportedVersion(ver) => format!(
            "{}{ver}{}",
            t(QuickJsonMsg::ProblemUnsupportedVersionPre),
            t(QuickJsonMsg::ProblemUnsupportedVersionPost),
        ),
    }
}

pub(super) fn item_error_text(err: &QuickItemError) -> String {
    match err {
        QuickItemError::NotAnObject => t(QuickJsonMsg::ErrNotObject).to_owned(),
        QuickItemError::InvalidId => t(QuickJsonMsg::ErrNotObject).to_owned(),
        QuickItemError::MissingName => t(QuickJsonMsg::ErrMissingName).to_owned(),
        QuickItemError::NameTooLong => format!(
            "{}{NAME_MAX_CHARS}{}",
            t(QuickJsonMsg::ErrNameTooLongPre),
            t(QuickJsonMsg::ErrCharsSuffix),
        ),
        QuickItemError::NameControlChars => t(QuickJsonMsg::ErrNameControl).to_owned(),
        QuickItemError::MissingCommand => t(QuickJsonMsg::ErrMissingCommand).to_owned(),
        QuickItemError::CommandTooLong => format!(
            "{}{COMMAND_MAX_CHARS}{}",
            t(QuickJsonMsg::ErrCommandTooLongPre),
            t(QuickJsonMsg::ErrCharsSuffix),
        ),
        QuickItemError::CommandControlChars => t(QuickJsonMsg::ErrCommandControl).to_owned(),
        QuickItemError::InvalidGroup => t(QuickJsonMsg::ErrInvalidGroup).to_owned(),
        QuickItemError::GroupTooLong => format!(
            "{}{GROUP_MAX_CHARS}{}",
            t(QuickJsonMsg::ErrGroupTooLongPre),
            t(QuickJsonMsg::ErrCharsSuffix),
        ),
        QuickItemError::GroupControlChars => t(QuickJsonMsg::ErrGroupControl).to_owned(),
        QuickItemError::InvalidColor => t(QuickJsonMsg::ErrInvalidColor).to_owned(),
        QuickItemError::ColorTooLong => format!(
            "{}{COLOR_MAX_CHARS}{}",
            t(QuickJsonMsg::ErrColorTooLongPre),
            t(QuickJsonMsg::ErrCharsSuffix),
        ),
        QuickItemError::ColorControlChars => t(QuickJsonMsg::ErrColorControl).to_owned(),
        QuickItemError::InvalidEnter => t(QuickJsonMsg::ErrInvalidEnter).to_owned(),
        QuickItemError::InvalidNoSuggest => t(QuickJsonMsg::ErrInvalidNoSuggest).to_owned(),
    }
}

pub(super) fn invalid_entry_line(
    index: usize,
    name_hint: Option<&str>,
    err: &QuickItemError,
) -> String {
    let head = match name_hint {
        Some(name) => format!(
            "{}{index}{} ({name})",
            t(QuickJsonMsg::EntryIndexPrefix),
            t(QuickJsonMsg::EntryIndexSuffix),
        ),
        None => format!(
            "{}{index}{}",
            t(QuickJsonMsg::EntryIndexPrefix),
            t(QuickJsonMsg::EntryIndexSuffix),
        ),
    };
    colon(&head, &item_error_text(err))
}

pub(super) fn imported_toast(mode: QuickImportMode, n: usize) -> String {
    let prefix = match mode {
        QuickImportMode::Merge => t(QuickJsonMsg::ImportedMergePrefix),
        QuickImportMode::Replace => t(QuickJsonMsg::ImportedReplacePrefix),
    };
    format!(
        "{prefix}{}",
        count(
            n as u64,
            t(QuickJsonMsg::CommandSuffix),
            "quick command",
            "quick commands"
        )
    )
}

pub(super) fn exported_toast(n: usize) -> String {
    format!(
        "{}{}",
        t(QuickJsonMsg::ExportedPrefix),
        count(
            n as u64,
            t(QuickJsonMsg::CommandSuffix),
            "quick command",
            "quick commands"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_quick_json_message_has_zh_and_en() {
        let all = [
            QuickJsonMsg::Title,
            QuickJsonMsg::Source,
            QuickJsonMsg::ChooseFile,
            QuickJsonMsg::Cancel,
            QuickJsonMsg::ModeLabel,
            QuickJsonMsg::ModeMerge,
            QuickJsonMsg::ModeReplace,
            QuickJsonMsg::ImportMergeBtn,
            QuickJsonMsg::ImportReplaceBtn,
            QuickJsonMsg::ConfirmReplaceBtn,
            QuickJsonMsg::BadgeMultiline,
            QuickJsonMsg::BadgeDuplicate,
            QuickJsonMsg::InvalidSectionTitle,
            QuickJsonMsg::EmptyTitle,
            QuickJsonMsg::EmptyHint,
            QuickJsonMsg::ProblemTooLarge,
            QuickJsonMsg::ProblemBadUtf8,
            QuickJsonMsg::ProblemInvalidFormat,
            QuickJsonMsg::ProblemHint,
            QuickJsonMsg::ErrNotObject,
            QuickJsonMsg::ErrMissingName,
            QuickJsonMsg::ErrNameControl,
            QuickJsonMsg::ErrMissingCommand,
            QuickJsonMsg::ErrCommandControl,
            QuickJsonMsg::ErrInvalidGroup,
            QuickJsonMsg::ErrGroupControl,
            QuickJsonMsg::ErrInvalidColor,
            QuickJsonMsg::ErrColorControl,
            QuickJsonMsg::ErrInvalidEnter,
            QuickJsonMsg::ErrInvalidNoSuggest,
            QuickJsonMsg::ExportTemplateDone,
            QuickJsonMsg::ExportFailedPrefix,
        ];
        for msg in all {
            assert!(!msg.zh().is_empty(), "{msg:?} 缺中文");
            assert!(!msg.en().is_empty(), "{msg:?} 缺英文");
            assert!(!msg.id().is_empty(), "{msg:?} 缺印尼文");
        }
    }

    #[test]
    fn limit_errors_report_exact_excess() {
        let c = limit_error_text(&QuickImportLimitError::TooManyCommands {
            total: 512,
            max: 500,
            excess: 12,
        });
        assert!(c.contains("512") && c.contains("500") && c.contains("12"));

        let b = limit_error_text(&QuickImportLimitError::TooLargeBytes {
            total_bytes: 270_000,
            max_bytes: 262_144,
            excess_bytes: 7_856,
        });
        assert!(b.contains("270000") && b.contains("7856"));
    }
}
