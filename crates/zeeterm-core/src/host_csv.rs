//! 主机 CSV 导入、导出与样板（U64 / issue #25）。
//!
//! 职责全部在核心库，不碰界面、不碰文件系统、不加第三方 CSV 依赖：
//! - 解析（[`parse_csv`]）：RFC 4180，自动识别逗号 / Tab，限制大小与行数；
//! - 预览与计划（[`build_rows`]、[`default_selection`]、[`plan_import`]）：纯函数，
//!   去重、跳板机链、私钥文件凭据复用直接共用 `ssh_config::plan` 的实现；
//! - 落库（[`Database::import_csv_hosts`]）：单个事务新建分组、密码凭据、私钥凭据和主机，
//!   提交后只通知同步一次；
//! - 导出与样板（[`export_hosts_csv`]、[`hosts_csv_template`]）：UTF-8 BOM + CRLF，
//!   导出永不含 `Password` / `Passphrase` 列。

mod apply;
mod export;
mod parse;
mod plan;

#[cfg(test)]
mod tests;

pub use crate::ssh_config::{ChainIssue, JumpTarget, PlanAuth, PlanNote};
pub use apply::CsvImportOutcome;
pub use export::{export_hosts_csv, hosts_csv_template, CsvExportOutcome};
pub use parse::{
    parse_csv, CsvDelimiter, CsvParseError, ParsedCsv, RawCsvRow, MAX_CSV_BYTES, MAX_CSV_ROWS,
};
pub use plan::{
    build_rows, default_selection, plan_import, CsvImportContext, CsvImportPlan, CsvNewKeyIdentity,
    CsvPlanNote, CsvRow, CsvRowError, CsvRowPlan, PasswordCredentialName, SecretText,
};
