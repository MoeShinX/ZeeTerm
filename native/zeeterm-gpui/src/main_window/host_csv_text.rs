//! 主机 CSV 导入导出界面文案（U64）。所有界面文字走 `HostCsvMsg` 的 `zh()` / `en()`，
//! 主机名、地址、分组路径、列名、代理名和系统错误原文原样显示，绝不出现密码或口令原文。

use zeeterm_core::error::ZeetermError;
use zeeterm_core::host_csv::{
    CsvExportOutcome, CsvImportOutcome, CsvParseError, CsvPlanNote, CsvRowError,
};

use super::ssh_import_text::plan_note_text;
use crate::i18n::{Msg, colon, count, is_en, list_sep, quote, t};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostCsvMsg {
    Title,
    Source,
    SelectAll,
    SelectNone,
    ChooseFile,
    FallbackGroupLabel,
    NoGroup,
    Import,
    Cancel,
    Exists,
    HasPassword,
    AuthPassword,
    AuthKey,
    AuthAgent,
    Via,
    ProxyNone,
    ProxyNamed,
    GroupPrefix,
    IgnoredColumnsPrefix,
    EmptyTitle,
    EmptyHint,
    SummaryPre,
    SummaryMid,
    SummaryPost,
    InvalidCountPre,
    InvalidCountPost,
    ProblemTooLarge,
    ProblemTooManyRowsPre,
    ProblemTooManyRowsPost,
    ProblemEmpty,
    ProblemUnclosedQuotePre,
    ProblemUnclosedQuotePost,
    ProblemBadEncoding,
    ProblemUnreadablePrefix,
    ProblemHint,
    ErrMissingLabel,
    ErrMissingHostname,
    ErrUnsupportedProtocolPre,
    ErrUnsupportedProtocolPost,
    ErrInvalidPortPre,
    ErrInvalidPortPost,
    ErrMissingUsername,
    ErrInvalidAuthPre,
    ErrInvalidAuthPost,
    ErrTelnetPasswordOnly,
    ErrMissingKeyPath,
    ErrInvalidLegacyPre,
    ErrInvalidLegacyPost,
    NoteProxyNotFoundPre,
    NoteProxyNotFoundPost,
    NoteProxyIgnoredWithJump,
    NotePassphraseNotOverwritten,
    ImportFailedPrefix,
    ImportedHostsPre,
    ImportedHostSuffix,
    ImportedGroupsPre,
    ImportedGroupSuffix,
    ImportedIdentitiesPre,
    ImportedIdentitySuffix,
    ExportedHostsPre,
    ExportedHostSuffix,
    ExportedSkippedSerialPre,
    ExportedSkippedSerialPost,
    ExportTemplateDone,
    ExportFailedPrefix,
    LinePrefix,
    LineSuffix,
    UnnamedRow,
}

impl Msg for HostCsvMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::Title => "从 CSV 文件导入主机",
            Self::Source => "来源",
            Self::SelectAll => "全选",
            Self::SelectNone => "全不选",
            Self::ChooseFile => "选择其他文件…",
            Self::FallbackGroupLabel => "未填分组的主机放入",
            Self::NoGroup => "不分组",
            Self::Import => "导入",
            Self::Cancel => "取消",
            Self::Exists => "已存在",
            Self::HasPassword => "含密码",
            Self::AuthPassword => "密码",
            Self::AuthKey => "密钥 ",
            Self::AuthAgent => "ssh-agent",
            Self::Via => "经由 ",
            Self::ProxyNone => "不用代理",
            Self::ProxyNamed => "代理 ",
            Self::GroupPrefix => "分组 ",
            Self::IgnoredColumnsPrefix => "忽略了这些列：",
            Self::EmptyTitle => "这份 CSV 里没有数据行",
            Self::EmptyHint => "第一行是表头，下面至少要有一行主机数据。",
            Self::SummaryPre => "共 ",
            Self::SummaryMid => " 条，已选 ",
            Self::SummaryPost => " 条",
            Self::InvalidCountPre => "（",
            Self::InvalidCountPost => " 条有错）",
            Self::ProblemTooLarge => "文件超过 1 MB 上限，无法读取",
            Self::ProblemTooManyRowsPre => "数据行超过 ",
            Self::ProblemTooManyRowsPost => " 行上限，无法读取",
            Self::ProblemEmpty => "这个文件是空的，没有表头和数据",
            Self::ProblemUnclosedQuotePre => "第 ",
            Self::ProblemUnclosedQuotePost => " 行的双引号没有闭合",
            Self::ProblemBadEncoding => "文件不是 UTF-8 或 GBK 编码",
            Self::ProblemUnreadablePrefix => "读不了这个文件：",
            Self::ProblemHint => {
                "请确认文件是 UTF-8 或 GBK 编码的 CSV / TSV，且不超过 1 MB 和 2000 行。也可以先从侧栏导出 CSV 样板参考格式。"
            }
            Self::ErrMissingLabel => "缺少 Label（主机显示名称）",
            Self::ErrMissingHostname => "缺少 Hostname（主机地址）",
            Self::ErrUnsupportedProtocolPre => "不支持的协议 ",
            Self::ErrUnsupportedProtocolPost => "（仅支持 ssh / telnet）",
            Self::ErrInvalidPortPre => "端口 ",
            Self::ErrInvalidPortPost => " 不是 1–65535 的整数",
            Self::ErrMissingUsername => "SSH 主机缺少 Username（用户名）",
            Self::ErrInvalidAuthPre => "不支持的认证方式 ",
            Self::ErrInvalidAuthPost => "（仅支持 password / key / agent）",
            Self::ErrTelnetPasswordOnly => "Telnet 主机只能使用 password 认证",
            Self::ErrMissingKeyPath => "Auth 为 key 时必须填写 KeyPath",
            Self::ErrInvalidLegacyPre => "LegacyAlgorithms 值 ",
            Self::ErrInvalidLegacyPost => " 无效（应为 true / false / 1 / 0 / yes / no）",
            Self::NoteProxyNotFoundPre => "找不到代理",
            Self::NoteProxyNotFoundPost => "，已改为跟随默认代理",
            Self::NoteProxyIgnoredWithJump => "已配置跳板机，按规则不使用代理",
            Self::NotePassphraseNotOverwritten => "已复用现有私钥凭据，未覆盖其原有口令",
            Self::ImportFailedPrefix => "导入失败：",
            Self::ImportedHostsPre => "已导入 ",
            Self::ImportedHostSuffix => " 台主机",
            Self::ImportedGroupsPre => "，新建 ",
            Self::ImportedGroupSuffix => " 个分组",
            Self::ImportedIdentitiesPre => "、",
            Self::ImportedIdentitySuffix => " 条凭据",
            Self::ExportedHostsPre => "已导出 ",
            Self::ExportedHostSuffix => " 台主机",
            Self::ExportedSkippedSerialPre => "（跳过了 ",
            Self::ExportedSkippedSerialPost => " 台串口主机）",
            Self::ExportTemplateDone => "已导出主机 CSV 样板",
            Self::ExportFailedPrefix => "导出失败：",
            Self::LinePrefix => "第 ",
            Self::LineSuffix => " 行",
            Self::UnnamedRow => "（未命名）",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::Title => "Import Hosts from CSV",
            Self::Source => "Source",
            Self::SelectAll => "Select All",
            Self::SelectNone => "Select None",
            Self::ChooseFile => "Choose Another File…",
            Self::FallbackGroupLabel => "Group for rows without Group",
            Self::NoGroup => "No group",
            Self::Import => "Import",
            Self::Cancel => "Cancel",
            Self::Exists => "Already exists",
            Self::HasPassword => "Has password",
            Self::AuthPassword => "Password",
            Self::AuthKey => "Key ",
            Self::AuthAgent => "ssh-agent",
            Self::Via => "via ",
            Self::ProxyNone => "No proxy",
            Self::ProxyNamed => "Proxy ",
            Self::GroupPrefix => "Group ",
            Self::IgnoredColumnsPrefix => "Ignored columns: ",
            Self::EmptyTitle => "This CSV file has no host rows",
            Self::EmptyHint => "The first row is the header; add at least one host row below it.",
            Self::SummaryPre => "",
            Self::SummaryMid => " rows, ",
            Self::SummaryPost => " selected",
            Self::InvalidCountPre => " (",
            Self::InvalidCountPost => " invalid)",
            Self::ProblemTooLarge => "File exceeds the 1 MB limit and was not read",
            Self::ProblemTooManyRowsPre => "File exceeds the ",
            Self::ProblemTooManyRowsPost => " data-row limit and was not read",
            Self::ProblemEmpty => "This file is empty and has no header or rows",
            Self::ProblemUnclosedQuotePre => "Unclosed quote on line ",
            Self::ProblemUnclosedQuotePost => "",
            Self::ProblemBadEncoding => "File is not UTF-8 or GBK encoded",
            Self::ProblemUnreadablePrefix => "Could not read this file: ",
            Self::ProblemHint => {
                "Make sure the file is UTF-8 or GBK encoded CSV/TSV within 1 MB and 2000 rows. You can export the CSV template from the sidebar as a reference."
            }
            Self::ErrMissingLabel => "Missing Label",
            Self::ErrMissingHostname => "Missing Hostname",
            Self::ErrUnsupportedProtocolPre => "Unsupported protocol ",
            Self::ErrUnsupportedProtocolPost => " (only ssh / telnet allowed)",
            Self::ErrInvalidPortPre => "Port ",
            Self::ErrInvalidPortPost => " is not an integer from 1 to 65535",
            Self::ErrMissingUsername => "Missing Username for SSH host",
            Self::ErrInvalidAuthPre => "Unsupported Auth ",
            Self::ErrInvalidAuthPost => " (only password / key / agent allowed)",
            Self::ErrTelnetPasswordOnly => "Telnet hosts only support password authentication",
            Self::ErrMissingKeyPath => "KeyPath is required when Auth is key",
            Self::ErrInvalidLegacyPre => "Invalid LegacyAlgorithms value ",
            Self::ErrInvalidLegacyPost => " (expected true / false / 1 / 0 / yes / no)",
            Self::NoteProxyNotFoundPre => "Proxy ",
            Self::NoteProxyNotFoundPost => " was not found; using default proxy",
            Self::NoteProxyIgnoredWithJump => "Jump host is set; proxy disabled per host rules",
            Self::NotePassphraseNotOverwritten => {
                "Reusing existing key credential; its saved passphrase was not overwritten"
            }
            Self::ImportFailedPrefix => "Import failed: ",
            Self::ImportedHostsPre => "Imported ",
            Self::ImportedHostSuffix => " hosts",
            Self::ImportedGroupsPre => ", created ",
            Self::ImportedGroupSuffix => " groups",
            Self::ImportedIdentitiesPre => ", ",
            Self::ImportedIdentitySuffix => " credentials",
            Self::ExportedHostsPre => "Exported ",
            Self::ExportedHostSuffix => " hosts",
            Self::ExportedSkippedSerialPre => " (skipped ",
            Self::ExportedSkippedSerialPost => " serial)",
            Self::ExportTemplateDone => "Exported host CSV template",
            Self::ExportFailedPrefix => "Export failed: ",
            Self::LinePrefix => "Line ",
            Self::LineSuffix => "",
            Self::UnnamedRow => "(unnamed)",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Title => "Impor Host dari CSV",
            Self::Source => "Sumber",
            Self::SelectAll => "Pilih Semua",
            Self::SelectNone => "Pilih Tidak Ada",
            Self::ChooseFile => "Pilih Berkas Lain…",
            Self::FallbackGroupLabel => "Grup untuk baris tanpa Grup",
            Self::NoGroup => "Tanpa grup",
            Self::Import => "Impor",
            Self::Cancel => "Batal",
            Self::Exists => "Sudah ada",
            Self::HasPassword => "Punya kata sandi",
            Self::AuthPassword => "Kata Sandi",
            Self::AuthKey => "Kunci ",
            Self::AuthAgent => "ssh-agent",
            Self::Via => "via ",
            Self::ProxyNone => "Tanpa proksi",
            Self::ProxyNamed => "Proksi ",
            Self::GroupPrefix => "Grup ",
            Self::IgnoredColumnsPrefix => "Kolom yang diabaikan: ",
            Self::EmptyTitle => "Berkas CSV ini tidak memiliki baris host",
            Self::EmptyHint => {
                "Baris pertama adalah header; tambahkan minimal satu baris host di bawahnya."
            }
            Self::SummaryPre => "",
            Self::SummaryMid => " baris, ",
            Self::SummaryPost => " dipilih",
            Self::InvalidCountPre => " (",
            Self::InvalidCountPost => " tidak valid)",
            Self::ProblemTooLarge => "Berkas melebihi batas 1 MB dan tidak dibaca",
            Self::ProblemTooManyRowsPre => "Berkas melebihi ",
            Self::ProblemTooManyRowsPost => " batas baris data dan tidak dibaca",
            Self::ProblemEmpty => "Berkas ini kosong dan tidak memiliki header atau baris",
            Self::ProblemUnclosedQuotePre => "Kutipan belum tertutup di baris ",
            Self::ProblemUnclosedQuotePost => "",
            Self::ProblemBadEncoding => "Berkas bukan berkode UTF-8 atau GBK",
            Self::ProblemUnreadablePrefix => "Tidak dapat membaca berkas ini: ",
            Self::ProblemHint => {
                "Pastikan berkas adalah CSV/TSV berkode UTF-8 atau GBK dalam 1 MB dan 2000 baris. Anda dapat mengekspor template CSV dari bilah sisi sebagai referensi."
            }
            Self::ErrMissingLabel => "Label Hilang",
            Self::ErrMissingHostname => "Hostname Hilang",
            Self::ErrUnsupportedProtocolPre => "Protokol tidak didukung ",
            Self::ErrUnsupportedProtocolPost => " (hanya ssh / telnet yang diizinkan)",
            Self::ErrInvalidPortPre => "Port ",
            Self::ErrInvalidPortPost => " bukan bilangan bulat dari 1 sampai 65535",
            Self::ErrMissingUsername => "Nama Pengguna Hilang untuk Host SSH",
            Self::ErrInvalidAuthPre => "Auth tidak didukung ",
            Self::ErrInvalidAuthPost => " (hanya password / key / agent yang diizinkan)",
            Self::ErrTelnetPasswordOnly => "Host Telnet hanya mendukung autentikasi kata sandi",
            Self::ErrMissingKeyPath => "KeyPath diperlukan bila Auth adalah key",
            Self::ErrInvalidLegacyPre => "Nilai LegacyAlgorithms tidak valid ",
            Self::ErrInvalidLegacyPost => " (diharapkan true / false / 1 / 0 / yes / no)",
            Self::NoteProxyNotFoundPre => "Proksi ",
            Self::NoteProxyNotFoundPost => " tidak ditemukan; memakai proksi default",
            Self::NoteProxyIgnoredWithJump => {
                "Jump host diatur; proksi dinonaktifkan per aturan host"
            }
            Self::NotePassphraseNotOverwritten => {
                "Memakai ulang kredensial kunci yang ada; passphrase tersimpannya tidak ditimpa"
            }
            Self::ImportFailedPrefix => "Impor gagal: ",
            Self::ImportedHostsPre => "Diimpor ",
            Self::ImportedHostSuffix => " host",
            Self::ImportedGroupsPre => ", dibuat ",
            Self::ImportedGroupSuffix => " grup",
            Self::ImportedIdentitiesPre => ", ",
            Self::ImportedIdentitySuffix => " kredensial",
            Self::ExportedHostsPre => "Diekspor ",
            Self::ExportedHostSuffix => " host",
            Self::ExportedSkippedSerialPre => " (dilewati ",
            Self::ExportedSkippedSerialPost => " serial)",
            Self::ExportTemplateDone => "Template CSV host diekspor",
            Self::ExportFailedPrefix => "Ekspor gagal: ",
            Self::LinePrefix => "Baris ",
            Self::LineSuffix => "",
            Self::UnnamedRow => "(tanpa nama)",
        }
    }
}

pub(super) fn summary(total: usize, selected: usize, invalid: usize) -> String {
    let mut out = if is_en() {
        let noun = if total == 1 { " row, " } else { " rows, " };
        format!("{total}{noun}{selected}{}", t(HostCsvMsg::SummaryPost))
    } else {
        format!(
            "{}{total}{}{selected}{}",
            t(HostCsvMsg::SummaryPre),
            t(HostCsvMsg::SummaryMid),
            t(HostCsvMsg::SummaryPost),
        )
    };
    if invalid > 0 {
        out.push_str(&format!(
            "{}{invalid}{}",
            t(HostCsvMsg::InvalidCountPre),
            t(HostCsvMsg::InvalidCountPost),
        ));
    }
    out
}

pub(super) fn ignored_columns_banner(columns: &[String]) -> String {
    format!(
        "{}{}",
        t(HostCsvMsg::IgnoredColumnsPrefix),
        columns.join(list_sep())
    )
}

pub(super) fn line_label(line: usize) -> String {
    format!(
        "{}{line}{}",
        t(HostCsvMsg::LinePrefix),
        t(HostCsvMsg::LineSuffix)
    )
}

pub(super) fn row_error_text(err: &CsvRowError) -> String {
    match err {
        CsvRowError::MissingLabel => t(HostCsvMsg::ErrMissingLabel).to_owned(),
        CsvRowError::MissingHostname => t(HostCsvMsg::ErrMissingHostname).to_owned(),
        CsvRowError::InvalidHostname(reason) => {
            crate::error_text::error_text(&ZeetermError::InvalidInput(reason.clone()))
        }
        CsvRowError::UnsupportedProtocol(raw) => format!(
            "{}{}{}",
            t(HostCsvMsg::ErrUnsupportedProtocolPre),
            quote(raw),
            t(HostCsvMsg::ErrUnsupportedProtocolPost)
        ),
        CsvRowError::InvalidPort(raw) => format!(
            "{}{}{}",
            t(HostCsvMsg::ErrInvalidPortPre),
            quote(raw),
            t(HostCsvMsg::ErrInvalidPortPost)
        ),
        CsvRowError::MissingUsername => t(HostCsvMsg::ErrMissingUsername).to_owned(),
        CsvRowError::InvalidAuth(raw) => format!(
            "{}{}{}",
            t(HostCsvMsg::ErrInvalidAuthPre),
            quote(raw),
            t(HostCsvMsg::ErrInvalidAuthPost)
        ),
        CsvRowError::TelnetPasswordOnly => t(HostCsvMsg::ErrTelnetPasswordOnly).to_owned(),
        CsvRowError::MissingKeyPath => t(HostCsvMsg::ErrMissingKeyPath).to_owned(),
        CsvRowError::InvalidLegacyAlgorithms(raw) => format!(
            "{}{}{}",
            t(HostCsvMsg::ErrInvalidLegacyPre),
            quote(raw),
            t(HostCsvMsg::ErrInvalidLegacyPost)
        ),
    }
}

pub(super) fn csv_plan_note_text(note: &CsvPlanNote) -> String {
    match note {
        CsvPlanNote::Jump(inner) => plan_note_text(inner),
        CsvPlanNote::ProxyNotFound(name) => format!(
            "{}{}{}",
            t(HostCsvMsg::NoteProxyNotFoundPre),
            quote(name),
            t(HostCsvMsg::NoteProxyNotFoundPost)
        ),
        CsvPlanNote::ProxyIgnoredWithJump => t(HostCsvMsg::NoteProxyIgnoredWithJump).to_owned(),
        CsvPlanNote::PassphraseNotOverwritten => {
            t(HostCsvMsg::NotePassphraseNotOverwritten).to_owned()
        }
    }
}

pub(super) fn parse_error_headline(err: &CsvParseError) -> String {
    match err {
        CsvParseError::TooLarge { .. } => t(HostCsvMsg::ProblemTooLarge).to_owned(),
        CsvParseError::TooManyRows { max_rows } => format!(
            "{}{max_rows}{}",
            t(HostCsvMsg::ProblemTooManyRowsPre),
            t(HostCsvMsg::ProblemTooManyRowsPost),
        ),
        CsvParseError::Empty => t(HostCsvMsg::ProblemEmpty).to_owned(),
        CsvParseError::UnclosedQuote { line } => format!(
            "{}{line}{}",
            t(HostCsvMsg::ProblemUnclosedQuotePre),
            t(HostCsvMsg::ProblemUnclosedQuotePost),
        ),
    }
}

pub(super) fn imported_toast(outcome: CsvImportOutcome) -> String {
    let hosts = count(
        outcome.hosts_created as u64,
        t(HostCsvMsg::ImportedHostSuffix),
        "host",
        "hosts",
    );
    let groups = count(
        outcome.groups_created as u64,
        t(HostCsvMsg::ImportedGroupSuffix),
        "group",
        "groups",
    );
    let idents = count(
        outcome.identities_created as u64,
        t(HostCsvMsg::ImportedIdentitySuffix),
        "credential",
        "credentials",
    );
    format!(
        "{}{hosts}{}{groups}{}{idents}",
        t(HostCsvMsg::ImportedHostsPre),
        t(HostCsvMsg::ImportedGroupsPre),
        t(HostCsvMsg::ImportedIdentitiesPre),
    )
}

pub(super) fn exported_toast(outcome: &CsvExportOutcome) -> String {
    let hosts = count(
        outcome.exported as u64,
        t(HostCsvMsg::ExportedHostSuffix),
        "host",
        "hosts",
    );
    let mut text = format!("{}{hosts}", t(HostCsvMsg::ExportedHostsPre));
    if outcome.skipped_serial > 0 {
        text.push_str(&format!(
            "{}{}{}",
            t(HostCsvMsg::ExportedSkippedSerialPre),
            outcome.skipped_serial,
            t(HostCsvMsg::ExportedSkippedSerialPost),
        ));
    }
    text
}

pub(super) fn source_line(path_shown: &str) -> String {
    colon(t(HostCsvMsg::Source), path_shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_host_csv_message_has_zh_and_en() {
        let all = [
            HostCsvMsg::Title,
            HostCsvMsg::Source,
            HostCsvMsg::SelectAll,
            HostCsvMsg::SelectNone,
            HostCsvMsg::ChooseFile,
            HostCsvMsg::FallbackGroupLabel,
            HostCsvMsg::NoGroup,
            HostCsvMsg::Import,
            HostCsvMsg::Cancel,
            HostCsvMsg::Exists,
            HostCsvMsg::HasPassword,
            HostCsvMsg::AuthPassword,
            HostCsvMsg::AuthKey,
            HostCsvMsg::AuthAgent,
            HostCsvMsg::Via,
            HostCsvMsg::ProxyNone,
            HostCsvMsg::ProxyNamed,
            HostCsvMsg::GroupPrefix,
            HostCsvMsg::IgnoredColumnsPrefix,
            HostCsvMsg::EmptyTitle,
            HostCsvMsg::EmptyHint,
            HostCsvMsg::ProblemTooLarge,
            HostCsvMsg::ProblemEmpty,
            HostCsvMsg::ProblemBadEncoding,
            HostCsvMsg::ProblemUnreadablePrefix,
            HostCsvMsg::ProblemHint,
            HostCsvMsg::ErrMissingLabel,
            HostCsvMsg::ErrMissingHostname,
            HostCsvMsg::ErrMissingUsername,
            HostCsvMsg::ErrTelnetPasswordOnly,
            HostCsvMsg::ErrMissingKeyPath,
            HostCsvMsg::NoteProxyIgnoredWithJump,
            HostCsvMsg::NotePassphraseNotOverwritten,
            HostCsvMsg::ImportFailedPrefix,
            HostCsvMsg::ExportTemplateDone,
            HostCsvMsg::ExportFailedPrefix,
            HostCsvMsg::UnnamedRow,
        ];
        for msg in all {
            assert!(!msg.zh().is_empty(), "{msg:?} 缺中文");
            assert!(!msg.en().is_empty(), "{msg:?} 缺英文");
            assert!(!msg.id().is_empty(), "{msg:?} 缺印尼文");
        }
    }

    #[test]
    fn imported_and_exported_toasts_include_all_counts() {
        let toast = imported_toast(CsvImportOutcome {
            hosts_created: 3,
            groups_created: 2,
            identities_created: 1,
        });
        assert!(toast.contains('3') && toast.contains('2') && toast.contains('1'));

        let exp = exported_toast(&CsvExportOutcome {
            csv: String::new(),
            exported: 5,
            skipped_serial: 2,
        });
        assert!(exp.contains('5') && exp.contains('2'));
    }
}
