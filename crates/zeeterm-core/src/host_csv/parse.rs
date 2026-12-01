//! RFC 4180 CSV 解析：支持引号、转义引号 `""`、字段内换行、CRLF / LF、空行跳过，
//! 以及根据表头行引号外是否含 Tab 自动识别分隔符（Tab 或逗号）。

use std::collections::HashMap;

/// 单个 CSV 文件最大字节数（1 MB）。
pub const MAX_CSV_BYTES: usize = 1024 * 1024;
/// 单个 CSV 文件最大数据行数（不含表头）。
pub const MAX_CSV_ROWS: usize = 2000;

/// 识别到的列分隔符。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsvDelimiter {
    Comma,
    Tab,
}

impl CsvDelimiter {
    fn as_char(self) -> char {
        match self {
            Self::Comma => ',',
            Self::Tab => '\t',
        }
    }
}

/// CSV 解析阶段的整体错误（整份文件无法继续预览）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvParseError {
    /// 文件超过 [`MAX_CSV_BYTES`]。
    TooLarge { max_bytes: usize },
    /// 数据行超过 [`MAX_CSV_ROWS`]。
    TooManyRows { max_rows: usize },
    /// 空文件（没有表头行）。
    Empty,
    /// 双引号没有闭合。
    UnclosedQuote { line: usize },
}

/// 规格第 1 节定义的 14 个标准列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Column {
    Label,
    Group,
    Protocol,
    Hostname,
    Port,
    Username,
    Auth,
    Password,
    KeyPath,
    Passphrase,
    ProxyJump,
    Proxy,
    Tags,
    LegacyAlgorithms,
}

impl Column {
    fn from_header(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "label" => Some(Self::Label),
            "group" => Some(Self::Group),
            "protocol" => Some(Self::Protocol),
            "hostname" => Some(Self::Hostname),
            "port" => Some(Self::Port),
            "username" => Some(Self::Username),
            "auth" => Some(Self::Auth),
            "password" => Some(Self::Password),
            "keypath" => Some(Self::KeyPath),
            "passphrase" => Some(Self::Passphrase),
            "proxyjump" => Some(Self::ProxyJump),
            "proxy" => Some(Self::Proxy),
            "tags" => Some(Self::Tags),
            "legacyalgorithms" => Some(Self::LegacyAlgorithms),
            _ => None,
        }
    }
}

/// 解析出的一行原始字段（密码和口令用 `SecretText` 包着，避免 `Debug` 泄漏）。
#[derive(Clone, PartialEq, Eq)]
pub struct RawCsvRow {
    /// 该行在源文件中的 1-based 起始行号。
    pub line: usize,
    pub label: String,
    pub group: String,
    pub protocol: String,
    pub hostname: String,
    pub port: String,
    pub username: String,
    pub auth: String,
    pub password: super::SecretText,
    pub key_path: String,
    pub passphrase: super::SecretText,
    pub proxy_jump: String,
    pub proxy: String,
    pub tags: String,
    pub legacy_algorithms: String,
}

impl std::fmt::Debug for RawCsvRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawCsvRow")
            .field("line", &self.line)
            .field("label", &self.label)
            .field("group", &self.group)
            .field("protocol", &self.protocol)
            .field("hostname", &self.hostname)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("auth", &self.auth)
            .field("password", &self.password)
            .field("key_path", &self.key_path)
            .field("passphrase", &self.passphrase)
            .field("proxy_jump", &self.proxy_jump)
            .field("proxy", &self.proxy)
            .field("tags", &self.tags)
            .field("legacy_algorithms", &self.legacy_algorithms)
            .finish()
    }
}

/// 解析好的整份 CSV。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCsv {
    pub delimiter: CsvDelimiter,
    /// 表头里不认识的列名（去首尾空格、按出现顺序去重），用于在预览顶部提示一次。
    pub unknown_columns: Vec<String>,
    pub rows: Vec<RawCsvRow>,
}

/// 解析已经解码成 UTF-8 的主机 CSV 文本。
///
/// 会先检查字节上限，再按表头行自动识别逗号 / Tab，最后按 RFC 4180 逐行拆字段。
pub fn parse_csv(input: &str) -> Result<ParsedCsv, CsvParseError> {
    if input.len() > MAX_CSV_BYTES {
        return Err(CsvParseError::TooLarge {
            max_bytes: MAX_CSV_BYTES,
        });
    }
    // 兜底去掉可能残留的 UTF-8 BOM（gpui 层也会去一次）。
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);

    let Some((header_start, header_line)) = first_non_empty_offset(text) else {
        return Err(CsvParseError::Empty);
    };
    let delimiter = detect_delimiter(&text[header_start..]);
    let mut reader = CsvReader::new(&text[header_start..], header_line, delimiter.as_char());

    let Some((_, header_fields)) = reader.next_record()? else {
        return Err(CsvParseError::Empty);
    };

    let mut column_index: HashMap<Column, usize> = HashMap::new();
    let mut unknown_columns: Vec<String> = Vec::new();
    for (idx, raw) in header_fields.iter().enumerate() {
        let trimmed = raw.trim();
        if let Some(col) = Column::from_header(trimmed) {
            column_index.entry(col).or_insert(idx);
        } else if !trimmed.is_empty() && !unknown_columns.iter().any(|u| u == trimmed) {
            unknown_columns.push(trimmed.to_owned());
        }
    }

    let mut rows = Vec::new();
    while let Some((line, fields)) = reader.next_record()? {
        // 空行（或者整行都是空白单元格）跳过。
        if fields.iter().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        if rows.len() >= MAX_CSV_ROWS {
            return Err(CsvParseError::TooManyRows {
                max_rows: MAX_CSV_ROWS,
            });
        }
        let get = |col: Column| -> String {
            column_index
                .get(&col)
                .and_then(|&idx| fields.get(idx))
                .cloned()
                .unwrap_or_default()
        };
        rows.push(RawCsvRow {
            line,
            label: get(Column::Label),
            group: get(Column::Group),
            protocol: get(Column::Protocol),
            hostname: get(Column::Hostname),
            port: get(Column::Port),
            username: get(Column::Username),
            auth: get(Column::Auth),
            password: super::SecretText::new(get(Column::Password)),
            key_path: get(Column::KeyPath),
            passphrase: super::SecretText::new(get(Column::Passphrase)),
            proxy_jump: get(Column::ProxyJump),
            proxy: get(Column::Proxy),
            tags: get(Column::Tags),
            legacy_algorithms: get(Column::LegacyAlgorithms),
        });
    }

    Ok(ParsedCsv {
        delimiter,
        unknown_columns,
        rows,
    })
}

/// 跳过文件开头的纯空行（`\r` / `\n`），返回表头行的字节偏移和 1-based 行号。
fn first_non_empty_offset(text: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    let mut line = 1;
    let bytes = text.as_bytes();
    while offset < bytes.len() {
        let line_start = offset;
        while offset < bytes.len() && bytes[offset] != b'\n' && bytes[offset] != b'\r' {
            offset += 1;
        }
        if !text[line_start..offset].trim().is_empty() {
            return Some((line_start, line));
        }
        if offset < bytes.len() {
            if bytes[offset] == b'\r' && bytes.get(offset + 1) == Some(&b'\n') {
                offset += 2;
            } else {
                offset += 1;
            }
            line += 1;
        }
    }
    None
}

/// 表头行里引号外面出现 Tab 就用 Tab，否则用逗号。
fn detect_delimiter(from_header: &str) -> CsvDelimiter {
    let mut in_quotes = false;
    let mut chars = from_header.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_quotes = false;
                }
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            '\t' => return CsvDelimiter::Tab,
            '\r' | '\n' => break,
            _ => {}
        }
    }
    CsvDelimiter::Comma
}

struct CsvReader<'a> {
    rest: &'a str,
    line: usize,
    delimiter: char,
}

impl<'a> CsvReader<'a> {
    fn new(rest: &'a str, line: usize, delimiter: char) -> Self {
        Self {
            rest,
            line,
            delimiter,
        }
    }

    fn next_record(&mut self) -> Result<Option<(usize, Vec<String>)>, CsvParseError> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        let start_line = self.line;
        let mut fields = Vec::new();
        loop {
            let (field, ended_by) = self.read_field(start_line)?;
            fields.push(field);
            match ended_by {
                FieldEnd::Delimiter => continue,
                FieldEnd::LineEnd | FieldEnd::Eof => break,
            }
        }
        Ok(Some((start_line, fields)))
    }

    fn read_field(&mut self, record_line: usize) -> Result<(String, FieldEnd), CsvParseError> {
        if let Some(after_open) = self.rest.strip_prefix('"') {
            self.rest = after_open;
            let mut out = String::new();
            let mut chars = self.rest.char_indices().peekable();
            while let Some((idx, ch)) = chars.next() {
                if ch == '"' {
                    if let Some(&(_, '"')) = chars.peek() {
                        chars.next();
                        out.push('"');
                    } else {
                        // 结束引号
                        self.rest = &self.rest[idx + 1..];
                        // 容忍闭合引号后到分隔符/行尾之间的尾部空白（如果恰好是分隔符或行尾直接消费）
                        if let Some(after) = self.rest.strip_prefix(self.delimiter) {
                            self.rest = after;
                            return Ok((out, FieldEnd::Delimiter));
                        }
                        if self.consume_line_end() {
                            return Ok((out, FieldEnd::LineEnd));
                        }
                        if self.rest.is_empty() {
                            return Ok((out, FieldEnd::Eof));
                        }
                        // 非标准尾随字符：继续读到分隔符或行尾
                        let (tail, end) = self.read_unquoted_tail();
                        out.push_str(&tail);
                        return Ok((out, end));
                    }
                } else {
                    if ch == '\n'
                        || (ch == '\r' && chars.peek().is_none_or(|&(_, next)| next != '\n'))
                    {
                        self.line += 1;
                    }
                    out.push(ch);
                }
            }
            return Err(CsvParseError::UnclosedQuote { line: record_line });
        }

        Ok(self.read_unquoted_tail())
    }

    fn read_unquoted_tail(&mut self) -> (String, FieldEnd) {
        for (idx, ch) in self.rest.char_indices() {
            if ch == self.delimiter {
                let value = self.rest[..idx].to_owned();
                self.rest = &self.rest[idx + ch.len_utf8()..];
                return (value, FieldEnd::Delimiter);
            }
            if ch == '\r' || ch == '\n' {
                let value = self.rest[..idx].to_owned();
                self.rest = &self.rest[idx..];
                self.consume_line_end();
                return (value, FieldEnd::LineEnd);
            }
        }
        let value = self.rest.to_owned();
        self.rest = "";
        (value, FieldEnd::Eof)
    }

    fn consume_line_end(&mut self) -> bool {
        if let Some(after) = self.rest.strip_prefix("\r\n") {
            self.rest = after;
            self.line += 1;
            true
        } else if let Some(after) = self.rest.strip_prefix('\n') {
            self.rest = after;
            self.line += 1;
            true
        } else if let Some(after) = self.rest.strip_prefix('\r') {
            self.rest = after;
            self.line += 1;
            true
        } else {
            false
        }
    }
}

enum FieldEnd {
    Delimiter,
    LineEnd,
    Eof,
}
