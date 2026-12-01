//! 快捷命令的校验规则与 JSON 导入、导出、样板（U64 / issue #25）。
//!
//! 单条与整表的长度 / 控制字符 / 数量上限规则与 `sync::settings::check_quick_commands`
//! 共用同一份实现，避免导入和同步规则漂移。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

/// 导出 / 导入包装格式的标识与版本号（规格第 4 节）。
pub const FORMAT_ID: &str = "zeeterm-quick-commands";
pub const FORMAT_VERSION: u64 = 1;

/// 快捷命令条数与整份序列化字节数上限（与同步白名单一致）。
pub const QUICK_COMMANDS_MAX: usize = 500;
pub const QUICK_COMMANDS_MAX_BYTES: usize = 256 * 1024;

/// 单条字段字符数上限。
pub const ID_MAX_CHARS: usize = 64;
pub const NAME_MAX_CHARS: usize = 100;
pub const COMMAND_MAX_CHARS: usize = 8000;
pub const GROUP_MAX_CHARS: usize = 50;
pub const COLOR_MAX_CHARS: usize = 20;

/// 预设颜色 id（与界面 `quick_commands::COLORS` 一致）。
pub const PRESET_COLORS: [&str; 8] = [
    "red", "orange", "yellow", "green", "teal", "blue", "purple", "pink",
];

/// 单条校验模式：同步要求带 `id` 且保留未知颜色串，导入忽略 `id` 并要求 `name`/`command` 非空。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValidateMode {
    Sync,
    Import,
}

/// 导出 / 导入用的一条快捷命令（不含 `id`：导出时不写，导入时一律重新生成）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickCommandItem {
    pub name: String,
    pub command: String,
    pub group: Option<String>,
    pub enter: bool,
    pub color: Option<String>,
    pub no_suggest: bool,
}

impl QuickCommandItem {
    pub fn is_multiline(&self) -> bool {
        self.command.contains('\n') || self.command.contains('\r')
    }
}

/// 落库 / 内存里带 `id` 的一条快捷命令（用于和现有列表合并、去重和算精确字节数）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickCommandRecord {
    pub id: String,
    pub name: String,
    pub command: String,
    pub group: Option<String>,
    pub enter: bool,
    pub color: Option<String>,
    pub no_suggest: bool,
}

impl QuickCommandRecord {
    pub fn as_item(&self) -> QuickCommandItem {
        QuickCommandItem {
            name: self.name.clone(),
            command: self.command.clone(),
            group: self.group.clone(),
            enter: self.enter,
            color: self.color.clone(),
            no_suggest: self.no_suggest,
        }
    }
}

/// 整份 JSON 文件解析失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickJsonError {
    /// 文件超过 256 KB。
    TooLarge { max_bytes: usize },
    /// JSON 语法错误。
    InvalidJson(String),
    /// 顶层结构不对或 `format` 不是 `zeeterm-quick-commands`。
    InvalidFormat,
    /// `version` 高于本版本支持的 1。
    UnsupportedVersion(u64),
}

/// 单条快捷命令不合法的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickItemError {
    NotAnObject,
    InvalidId,
    MissingName,
    NameTooLong,
    NameControlChars,
    MissingCommand,
    CommandTooLong,
    CommandControlChars,
    InvalidGroup,
    GroupTooLong,
    GroupControlChars,
    InvalidColor,
    ColorTooLong,
    ColorControlChars,
    InvalidEnter,
    InvalidNoSuggest,
}

/// 一条合法的待导入命令（带预览所需的辅助信息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuickCommand {
    /// 在输入数组里的 1-based 序号。
    pub index: usize,
    pub item: QuickCommandItem,
    /// 文件里写了不认识的颜色 id：已当作无色，保留原值用于预览提示。
    pub unknown_color: Option<String>,
    pub is_multiline: bool,
}

/// 一条被跳过的无效命令和原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidQuickCommand {
    /// 在输入数组里的 1-based 序号。
    pub index: usize,
    /// 能读出来的话带上名称，方便用户在预览里定位是哪条。
    pub name_hint: Option<String>,
    pub reason: QuickItemError,
}

/// 解析整份快捷命令 JSON 后的预览数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuickCommands {
    pub valid: Vec<ParsedQuickCommand>,
    pub invalid: Vec<InvalidQuickCommand>,
}

/// 导入方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickImportMode {
    /// 默认：追加到现有列表后面，跳过 `(name, command, group)` 与现有某条相同的。
    Merge,
    /// 清空现有列表后导入（界面二次确认）。
    Replace,
}

/// 合并 / 替换后超出上限，拒绝导入（绝不静默截断）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickImportLimitError {
    TooManyCommands {
        total: usize,
        max: usize,
        excess: usize,
    },
    TooLargeBytes {
        total_bytes: usize,
        max_bytes: usize,
        excess_bytes: usize,
    },
}

/// 合并 / 替换计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickImportPlan {
    pub mode: QuickImportMode,
    /// 这次实际会导入的新条数。
    pub to_import: usize,
    /// 因重复而跳过的条数：合并时和现有列表重复的，以及文件里和前面某条重复的。
    pub skipped_duplicates: usize,
    /// 和 `ParsedQuickCommands::valid` 一一对应：这一条是否因重复被跳过（预览打标记用）。
    pub duplicates: Vec<bool>,
    /// 文件中不合法被跳过的条数。
    pub skipped_invalid: usize,
    /// 最终列表总条数。
    pub resulting_total: usize,
    /// 最终列表序列化为设置字符串后的字节数。
    pub resulting_bytes: usize,
    /// 超出 500 条或 256 KB 时非 `None`，界面禁止导入并显示超出多少。
    pub limit_error: Option<QuickImportLimitError>,
    /// 最终完整列表（当 `limit_error` 为 `None` 时可直接落库）。
    pub records: Vec<QuickCommandRecord>,
}

/// 同步配置校验入口（给 `sync::settings::check_quick_commands` 调，与 JSON 导入共用同一套字段规则）。
pub(crate) fn check_sync_quick_commands(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    if text.len() > QUICK_COMMANDS_MAX_BYTES {
        return false;
    }
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    items.len() <= QUICK_COMMANDS_MAX
        && items
            .iter()
            .all(|item| validate_item_value(item, ValidateMode::Sync).is_ok())
}

fn has_bad_control(text: &str, multiline: bool) -> bool {
    text.chars()
        .any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t')))
}

struct ValidatedItem {
    item: QuickCommandItem,
    unknown_color: Option<String>,
}

/// 单条快捷命令校验（同步与 JSON 导入共用）。
fn validate_item_value(value: &Value, mode: ValidateMode) -> Result<ValidatedItem, QuickItemError> {
    let Some(obj) = value.as_object() else {
        return Err(QuickItemError::NotAnObject);
    };

    // 同步模式校验 `id`；导入模式忽略文件里的 `id`。
    if mode == ValidateMode::Sync {
        match obj.get("id") {
            Some(Value::String(id))
                if id.chars().count() <= ID_MAX_CHARS && !has_bad_control(id, false) => {}
            _ => return Err(QuickItemError::InvalidId),
        }
    }

    let name_raw = match obj.get("name") {
        Some(Value::String(text)) => text,
        _ => return Err(QuickItemError::MissingName),
    };
    if mode == ValidateMode::Import && name_raw.trim().is_empty() {
        return Err(QuickItemError::MissingName);
    }
    let name = if mode == ValidateMode::Import {
        name_raw.trim().to_owned()
    } else {
        name_raw.clone()
    };
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(QuickItemError::NameTooLong);
    }
    if has_bad_control(&name, false) {
        return Err(QuickItemError::NameControlChars);
    }

    let command_raw = match obj.get("command") {
        Some(Value::String(text)) => text,
        _ => return Err(QuickItemError::MissingCommand),
    };
    if mode == ValidateMode::Import && command_raw.trim().is_empty() {
        return Err(QuickItemError::MissingCommand);
    }
    if command_raw.chars().count() > COMMAND_MAX_CHARS {
        return Err(QuickItemError::CommandTooLong);
    }
    if has_bad_control(command_raw, true) {
        return Err(QuickItemError::CommandControlChars);
    }

    let group = match obj.get("group") {
        None => None,
        Some(Value::Null) if mode == ValidateMode::Import => None,
        Some(Value::String(text)) => {
            let trimmed = if mode == ValidateMode::Import {
                text.trim()
            } else {
                text.as_str()
            };
            if trimmed.chars().count() > GROUP_MAX_CHARS {
                return Err(QuickItemError::GroupTooLong);
            }
            if has_bad_control(trimmed, false) {
                return Err(QuickItemError::GroupControlChars);
            }
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Some(_) => return Err(QuickItemError::InvalidGroup),
    };

    let mut unknown_color = None;
    let color = match obj.get("color") {
        None => None,
        Some(Value::Null) if mode == ValidateMode::Import => None,
        Some(Value::String(text)) => {
            if text.chars().count() > COLOR_MAX_CHARS {
                return Err(QuickItemError::ColorTooLong);
            }
            if has_bad_control(text, false) {
                return Err(QuickItemError::ColorControlChars);
            }
            if mode == ValidateMode::Import {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else if PRESET_COLORS.contains(&trimmed) {
                    Some(trimmed.to_owned())
                } else {
                    unknown_color = Some(trimmed.to_owned());
                    None
                }
            } else {
                Some(text.clone())
            }
        }
        Some(_) => return Err(QuickItemError::InvalidColor),
    };

    let enter = match obj.get("enter") {
        None => true,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(QuickItemError::InvalidEnter),
    };

    let no_suggest = match obj.get("no_suggest") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(QuickItemError::InvalidNoSuggest),
    };

    Ok(ValidatedItem {
        item: QuickCommandItem {
            name,
            command: command_raw.clone(),
            group,
            enter,
            color,
            no_suggest,
        },
        unknown_color,
    })
}

/// 解析快捷命令 JSON（支持包装对象和裸数组，去 UTF-8 BOM，限制 256 KB）。
pub fn parse_quick_commands_json(raw: &str) -> Result<ParsedQuickCommands, QuickJsonError> {
    if raw.len() > QUICK_COMMANDS_MAX_BYTES {
        return Err(QuickJsonError::TooLarge {
            max_bytes: QUICK_COMMANDS_MAX_BYTES,
        });
    }
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let value: Value =
        serde_json::from_str(text).map_err(|err| QuickJsonError::InvalidJson(err.to_string()))?;

    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut obj) => {
            if let Some(format) = obj.get("format") {
                if format.as_str() != Some(FORMAT_ID) {
                    return Err(QuickJsonError::InvalidFormat);
                }
            }
            if let Some(version) = obj.get("version") {
                let Some(ver) = version.as_u64() else {
                    return Err(QuickJsonError::InvalidFormat);
                };
                if ver > FORMAT_VERSION {
                    return Err(QuickJsonError::UnsupportedVersion(ver));
                }
            }
            match obj.remove("commands") {
                Some(Value::Array(items)) => items,
                _ => return Err(QuickJsonError::InvalidFormat),
            }
        }
        _ => return Err(QuickJsonError::InvalidFormat),
    };

    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    for (idx, entry) in items.iter().enumerate() {
        let index = idx + 1;
        match validate_item_value(entry, ValidateMode::Import) {
            Ok(validated) => {
                let is_multiline = validated.item.is_multiline();
                valid.push(ParsedQuickCommand {
                    index,
                    item: validated.item,
                    unknown_color: validated.unknown_color,
                    is_multiline,
                });
            }
            Err(reason) => {
                let name_hint = entry
                    .as_object()
                    .and_then(|o| o.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let truncated: String = s.chars().take(40).collect();
                        truncated
                    });
                invalid.push(InvalidQuickCommand {
                    index,
                    name_hint,
                    reason,
                });
            }
        }
    }

    Ok(ParsedQuickCommands { valid, invalid })
}

/// 规划合并或替换导入：一律给新导入条目生成全新的 `id`，校验合并后不超 500 条且不超 256 KB。
pub fn plan_quick_commands_import(
    parsed: &ParsedQuickCommands,
    existing: &[QuickCommandRecord],
    mode: QuickImportMode,
) -> QuickImportPlan {
    plan_quick_commands_import_with_id_gen(parsed, existing, mode, crate::store::new_uid)
}

pub(crate) fn plan_quick_commands_import_with_id_gen(
    parsed: &ParsedQuickCommands,
    existing: &[QuickCommandRecord],
    mode: QuickImportMode,
    mut next_id: impl FnMut() -> String,
) -> QuickImportPlan {
    let mut records: Vec<QuickCommandRecord> = match mode {
        QuickImportMode::Merge => existing.to_vec(),
        QuickImportMode::Replace => Vec::new(),
    };

    // 合并时先放现有的；文件里自己重复的条目（两种模式都算）也只留第一条。
    let mut seen: HashSet<(&str, &str, Option<&str>)> = match mode {
        QuickImportMode::Merge => existing
            .iter()
            .map(|r| (r.name.as_str(), r.command.as_str(), r.group.as_deref()))
            .collect(),
        QuickImportMode::Replace => HashSet::new(),
    };

    let mut to_import = 0usize;
    let mut skipped_duplicates = 0usize;
    let mut duplicates = Vec::with_capacity(parsed.valid.len());
    for entry in &parsed.valid {
        let key = (
            entry.item.name.as_str(),
            entry.item.command.as_str(),
            entry.item.group.as_deref(),
        );
        let duplicate = !seen.insert(key);
        duplicates.push(duplicate);
        if duplicate {
            skipped_duplicates += 1;
            continue;
        }
        records.push(QuickCommandRecord {
            id: next_id(),
            name: entry.item.name.clone(),
            command: entry.item.command.clone(),
            group: entry.item.group.clone(),
            enter: entry.item.enter,
            color: entry.item.color.clone(),
            no_suggest: entry.item.no_suggest,
        });
        to_import += 1;
    }

    let resulting_total = records.len();
    let serialized = serialize_records(&records);
    let resulting_bytes = serialized.len();

    let limit_error = if resulting_total > QUICK_COMMANDS_MAX {
        Some(QuickImportLimitError::TooManyCommands {
            total: resulting_total,
            max: QUICK_COMMANDS_MAX,
            excess: resulting_total - QUICK_COMMANDS_MAX,
        })
    } else if resulting_bytes > QUICK_COMMANDS_MAX_BYTES {
        Some(QuickImportLimitError::TooLargeBytes {
            total_bytes: resulting_bytes,
            max_bytes: QUICK_COMMANDS_MAX_BYTES,
            excess_bytes: resulting_bytes - QUICK_COMMANDS_MAX_BYTES,
        })
    } else {
        None
    };

    QuickImportPlan {
        mode,
        to_import,
        skipped_duplicates,
        duplicates,
        skipped_invalid: parsed.invalid.len(),
        resulting_total,
        resulting_bytes,
        limit_error,
        records,
    }
}

/// 序列化成设置表 `quick_commands` 存放的数组 JSON 字符串（格式与界面 `serialize_commands` 一致）。
pub fn serialize_records(list: &[QuickCommandRecord]) -> String {
    let items: Vec<Value> = list
        .iter()
        .map(|item| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(item.id));
            obj.insert("name".into(), json!(item.name));
            obj.insert("command".into(), json!(item.command));
            if let Some(group) = &item.group {
                obj.insert("group".into(), json!(group));
            }
            obj.insert("enter".into(), json!(item.enter));
            if let Some(color) = item.color.as_deref().filter(|c| PRESET_COLORS.contains(c)) {
                obj.insert("color".into(), json!(color));
            }
            if item.no_suggest {
                obj.insert("no_suggest".into(), json!(true));
            }
            Value::Object(obj)
        })
        .collect();
    Value::Array(items).to_string()
}

/// 导出快捷命令为带缩进的包装 JSON（不含 `id`）。
pub fn export_quick_commands_json(items: &[QuickCommandItem]) -> String {
    let commands: Vec<Value> = items
        .iter()
        .map(|item| {
            let mut obj = Map::new();
            obj.insert("name".into(), json!(item.name));
            obj.insert("command".into(), json!(item.command));
            if let Some(group) = &item.group {
                obj.insert("group".into(), json!(group));
            }
            obj.insert("enter".into(), json!(item.enter));
            if let Some(color) = item.color.as_deref().filter(|c| PRESET_COLORS.contains(c)) {
                obj.insert("color".into(), json!(color));
            }
            if item.no_suggest {
                obj.insert("no_suggest".into(), json!(true));
            }
            Value::Object(obj)
        })
        .collect();
    let wrapper = json!({
        "format": FORMAT_ID,
        "version": FORMAT_VERSION,
        "commands": commands,
    });
    let mut text = serde_json::to_string_pretty(&wrapper).unwrap_or_else(|_| "{}".to_owned());
    text.push('\n');
    text
}

/// 生成快捷命令 JSON 样板（规格第 4 节那两条示例，带缩进）。
pub fn quick_commands_template_json() -> String {
    let wrapper = json!({
        "format": FORMAT_ID,
        "version": FORMAT_VERSION,
        "commands": [
            {
                "name": "查看磁盘",
                "command": "df -h",
                "group": "常用",
                "enter": true
            },
            {
                "name": "多行示例",
                "command": "cd /var/log\nls -lt | head",
                "group": "日志",
                "enter": false,
                "color": "blue",
                "no_suggest": false
            }
        ]
    });
    let mut text = serde_json::to_string_pretty(&wrapper).unwrap_or_else(|_| "{}".to_owned());
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::settings::validate_value;

    fn record(id: &str, name: &str, command: &str, group: Option<&str>) -> QuickCommandRecord {
        QuickCommandRecord {
            id: id.to_owned(),
            name: name.to_owned(),
            command: command.to_owned(),
            group: group.map(ToOwned::to_owned),
            enter: true,
            color: None,
            no_suggest: false,
        }
    }

    #[test]
    fn reads_both_wrapped_and_bare_array_and_strips_bom() {
        let wrapped = format!("\u{feff}{}", quick_commands_template_json());
        let parsed = parse_quick_commands_json(&wrapped).expect("包装格式应能读");
        assert!(parsed.invalid.is_empty());
        assert_eq!(parsed.valid.len(), 2);
        assert_eq!(parsed.valid[0].item.name, "查看磁盘");
        assert!(!parsed.valid[0].is_multiline);
        assert_eq!(parsed.valid[1].item.name, "多行示例");
        assert!(parsed.valid[1].is_multiline);
        assert!(!parsed.valid[1].item.enter);
        assert_eq!(parsed.valid[1].item.color.as_deref(), Some("blue"));

        // 裸数组（含设置表原样内容 + 额外不认识字段 + 旧 id）：旧 id 一律忽略。
        let bare = r#"[
            { "id": "old-id-1", "name": "端口", "command": "ss -tlnp", "extra_field": 123 }
        ]"#;
        let parsed = parse_quick_commands_json(bare).expect("裸数组应能读");
        assert_eq!(parsed.valid.len(), 1);
        assert!(parsed.valid[0].item.enter, "enter 缺省为 true");
        assert!(!parsed.valid[0].item.no_suggest, "no_suggest 缺省为 false");
        let plan = plan_quick_commands_import(&parsed, &[], QuickImportMode::Merge);
        assert_ne!(plan.records[0].id, "old-id-1", "导入时必须重新生成 id");
    }

    #[test]
    fn validates_format_version_and_size_limit() {
        assert_eq!(
            parse_quick_commands_json(r#"{"format":"other","version":1,"commands":[]}"#),
            Err(QuickJsonError::InvalidFormat)
        );
        assert_eq!(
            parse_quick_commands_json(
                r#"{"format":"zeeterm-quick-commands","version":2,"commands":[]}"#
            ),
            Err(QuickJsonError::UnsupportedVersion(2))
        );
        assert_eq!(
            parse_quick_commands_json(r#"{"format":"zeeterm-quick-commands","version":1}"#),
            Err(QuickJsonError::InvalidFormat)
        );
        assert_eq!(
            parse_quick_commands_json(&" ".repeat(QUICK_COMMANDS_MAX_BYTES + 1)),
            Err(QuickJsonError::TooLarge {
                max_bytes: QUICK_COMMANDS_MAX_BYTES
            })
        );
    }

    #[test]
    fn skips_invalid_items_with_reasons_and_clears_unknown_color() {
        let input = json!([
            { "name": "", "command": "ls" },
            { "name": "a".repeat(101), "command": "ls" },
            { "name": "bad\u{1b}name", "command": "ls" },
            { "name": "empty-cmd", "command": "   " },
            { "name": "esc-cmd", "command": "echo \u{1b}[31mhi" },
            { "name": "long-group", "command": "ls", "group": "g".repeat(51) },
            { "name": "bad-enter", "command": "ls", "enter": "yes" },
            "not-an-object",
            { "name": "ok-color", "command": "echo hi\t1\nls", "color": "magenta" }
        ])
        .to_string();

        let parsed = parse_quick_commands_json(&input).expect("整份应能解析");
        assert_eq!(parsed.valid.len(), 1);
        assert_eq!(parsed.invalid.len(), 8);
        assert_eq!(parsed.invalid[0].reason, QuickItemError::MissingName);
        assert_eq!(parsed.invalid[1].reason, QuickItemError::NameTooLong);
        assert_eq!(parsed.invalid[2].reason, QuickItemError::NameControlChars);
        assert_eq!(parsed.invalid[3].reason, QuickItemError::MissingCommand);
        assert_eq!(
            parsed.invalid[4].reason,
            QuickItemError::CommandControlChars
        );
        assert_eq!(parsed.invalid[5].reason, QuickItemError::GroupTooLong);
        assert_eq!(parsed.invalid[6].reason, QuickItemError::InvalidEnter);
        assert_eq!(parsed.invalid[7].reason, QuickItemError::NotAnObject);

        // 未知颜色当作无色并给出提示；合法命令里的换行和 Tab 允许。
        assert_eq!(parsed.valid[0].item.color, None);
        assert_eq!(parsed.valid[0].unknown_color.as_deref(), Some("magenta"));
        assert!(parsed.valid[0].is_multiline);
    }

    #[test]
    fn merge_deduplicates_by_name_command_group_and_replace_clears_existing() {
        let existing = vec![
            record("e1", "查看磁盘", "df -h", Some("常用")),
            record("e2", "保留", "uptime", None),
        ];
        let parsed = parse_quick_commands_json(&quick_commands_template_json()).expect("解析");

        let merge = plan_quick_commands_import(&parsed, &existing, QuickImportMode::Merge);
        assert!(merge.limit_error.is_none());
        assert_eq!(merge.skipped_duplicates, 1, "查看磁盘 与现有重复");
        assert_eq!(merge.to_import, 1);
        assert_eq!(merge.records.len(), 3);
        assert_eq!(merge.records[0].id, "e1");
        assert_eq!(merge.records[1].id, "e2");
        assert_eq!(merge.records[2].name, "多行示例");

        // 替换模式清空现有，全部导入。
        let replace = plan_quick_commands_import(&parsed, &existing, QuickImportMode::Replace);
        assert!(replace.limit_error.is_none());
        assert_eq!(replace.skipped_duplicates, 0);
        assert_eq!(replace.to_import, 2);
        assert_eq!(replace.records.len(), 2);
        assert_eq!(replace.records[0].name, "查看磁盘");
        assert_eq!(replace.records[1].name, "多行示例");
        assert_eq!(merge.duplicates, vec![true, false]);
        assert_eq!(replace.duplicates, vec![false, false]);

        // 计划结果序列化后必须通过同步设置校验。
        let serialized = serialize_records(&merge.records);
        assert!(validate_value("quick_commands", &Value::String(serialized)).is_ok());
    }

    #[test]
    fn duplicates_inside_the_file_keep_only_the_first_in_both_modes() {
        let text = r#"[
            {"name": "a", "command": "ls", "group": "g"},
            {"name": "a", "command": "ls", "group": "g", "enter": false},
            {"name": "a", "command": "ls"},
            {"name": "b", "command": "ls", "group": "g"}
        ]"#;
        let parsed = parse_quick_commands_json(text).expect("解析");
        for mode in [QuickImportMode::Merge, QuickImportMode::Replace] {
            let plan = plan_quick_commands_import(&parsed, &[], mode);
            assert_eq!(plan.duplicates, vec![false, true, false, false], "{mode:?}");
            assert_eq!(plan.skipped_duplicates, 1, "{mode:?}");
            assert_eq!(plan.to_import, 3, "{mode:?}");
            assert!(plan.records[0].enter, "留下的是第一条");
        }
    }

    #[test]
    fn rejects_over_500_items_and_over_256kb_without_truncating() {
        let existing: Vec<QuickCommandRecord> = (0..499)
            .map(|i| record(&format!("id-{i}"), &format!("n{i}"), "echo ok", None))
            .collect();
        let parsed = parse_quick_commands_json(&quick_commands_template_json()).expect("解析");
        let plan = plan_quick_commands_import(&parsed, &existing, QuickImportMode::Merge);
        assert_eq!(
            plan.limit_error,
            Some(QuickImportLimitError::TooManyCommands {
                total: 501,
                max: QUICK_COMMANDS_MAX,
                excess: 1,
            })
        );

        // 超过 256 KB（单条命令 7500 字节，36 条约 270 KB，条数没超 500 但字节超了）。
        let big_cmd = "x".repeat(7500);
        let existing_big: Vec<QuickCommandRecord> = (0..34)
            .map(|i| record(&format!("b-{i}"), &format!("big-{i}"), &big_cmd, None))
            .collect();
        let incoming = json!([
            { "name": "extra-1", "command": big_cmd },
            { "name": "extra-2", "command": big_cmd },
        ])
        .to_string();
        let parsed_big = parse_quick_commands_json(&incoming).expect("解析");
        let plan_big =
            plan_quick_commands_import(&parsed_big, &existing_big, QuickImportMode::Merge);
        assert!(matches!(
            plan_big.limit_error,
            Some(QuickImportLimitError::TooLargeBytes {
                max_bytes: QUICK_COMMANDS_MAX_BYTES,
                excess_bytes,
                ..
            }) if excess_bytes > 0
        ));
    }

    #[test]
    fn export_and_reimport_roundtrip_matches_and_omits_id() {
        let items = vec![
            QuickCommandItem {
                name: "查看磁盘".into(),
                command: "df -h".into(),
                group: Some("常用".into()),
                enter: true,
                color: None,
                no_suggest: false,
            },
            QuickCommandItem {
                name: "敏感脚本".into(),
                command: "echo a\necho b".into(),
                group: None,
                enter: false,
                color: Some("teal".into()),
                no_suggest: true,
            },
        ];
        let exported = export_quick_commands_json(&items);
        assert!(!exported.contains("\"id\""), "导出不含 id：{exported}");
        assert!(exported.contains("\"format\": \"zeeterm-quick-commands\""));
        assert!(exported.contains("\"version\": 1"));

        let parsed = parse_quick_commands_json(&exported).expect("导出结果应能再导入");
        assert!(parsed.invalid.is_empty());
        let roundtripped: Vec<QuickCommandItem> =
            parsed.valid.into_iter().map(|entry| entry.item).collect();
        assert_eq!(roundtripped, items);
    }
}
