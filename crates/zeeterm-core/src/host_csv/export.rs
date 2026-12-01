//! 主机 CSV 导出与样板生成（UTF-8 带 BOM，CRLF 换行，逗号分隔，永不导出密码与口令）。

use std::collections::{HashMap, HashSet};

use crate::model::{
    normalize_address, AuthMethod, Group, Host, Identity, IdentityKind, Protocol, Proxy, ProxyMode,
};

const UTF8_BOM: char = '\u{feff}';
const CRLF: &str = "\r\n";

/// 导出列（规格第 1 节顺序，不含 `Password` 和 `Passphrase`）。
const EXPORT_HEADERS: [&str; 12] = [
    "Label",
    "Group",
    "Protocol",
    "Hostname",
    "Port",
    "Username",
    "Auth",
    "KeyPath",
    "ProxyJump",
    "Proxy",
    "Tags",
    "LegacyAlgorithms",
];

/// 样板列（规格第 1 节全 14 列，含 `Password` 和 `Passphrase`）。
const TEMPLATE_HEADERS: [&str; 14] = [
    "Label",
    "Group",
    "Protocol",
    "Hostname",
    "Port",
    "Username",
    "Auth",
    "Password",
    "KeyPath",
    "Passphrase",
    "ProxyJump",
    "Proxy",
    "Tags",
    "LegacyAlgorithms",
];

/// 导出结果：UTF-8 BOM + CRLF 文本，以及导出 / 跳过（串口）计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvExportOutcome {
    pub csv: String,
    pub exported: usize,
    pub skipped_serial: usize,
}

/// 导出所有 SSH 与 Telnet 主机为 CSV（跳过串口主机，绝不含 `Password` / `Passphrase`）。
pub fn export_hosts_csv(
    hosts: &[Host],
    groups: &[Group],
    identities: &[Identity],
    proxies: &[Proxy],
) -> CsvExportOutcome {
    let groups_by_id: HashMap<i64, &Group> = groups.iter().map(|g| (g.id, g)).collect();
    let identities_by_id: HashMap<i64, &Identity> = identities.iter().map(|i| (i.id, i)).collect();
    let proxies_by_id: HashMap<i64, &Proxy> = proxies.iter().map(|p| (p.id, p)).collect();
    let hosts_by_id: HashMap<i64, &Host> = hosts.iter().map(|h| (h.id, h)).collect();

    let mut out = String::new();
    out.push(UTF8_BOM);
    write_record(&mut out, &EXPORT_HEADERS);

    let mut exported = 0usize;
    let mut skipped_serial = 0usize;

    for host in hosts {
        if host.protocol.protocol == Protocol::Serial {
            skipped_serial += 1;
            continue;
        }
        let group = host
            .group_id
            .map(|id| group_full_path(id, &groups_by_id))
            .unwrap_or_default();
        let protocol = host.protocol.protocol.as_str();
        let hostname = normalize_address(&host.host);
        let port = host.port.to_string();
        let auth = host.auth_method.as_str();
        // 只在凭据是私钥文件时写路径，内嵌私钥和 agent 留空。
        let key_path = if host.auth_method == AuthMethod::Key {
            host.identity_id
                .and_then(|id| identities_by_id.get(&id))
                .filter(|ident| ident.kind == IdentityKind::KeyFile)
                .and_then(|ident| ident.key_path.as_deref())
                .unwrap_or("")
        } else {
            ""
        };
        // 只写直接的那一跳。
        let proxy_jump = host
            .jump_host_id
            .and_then(|id| hosts_by_id.get(&id))
            .map(|jump| jump.name.as_str())
            .unwrap_or("");
        let proxy = match host.proxy_mode {
            ProxyMode::Default => "",
            ProxyMode::None => "none",
            ProxyMode::Custom => host
                .proxy_id
                .and_then(|id| proxies_by_id.get(&id))
                .map(|p| p.name.as_str())
                .unwrap_or(""),
        };
        let tags = host.tags.join(";");
        let legacy = if host.legacy_algorithms {
            "true"
        } else {
            "false"
        };

        write_record(
            &mut out,
            &[
                host.name.as_str(),
                group.as_str(),
                protocol,
                hostname.as_str(),
                port.as_str(),
                host.username.as_str(),
                auth,
                key_path,
                proxy_jump,
                proxy,
                tags.as_str(),
                legacy,
            ],
        );
        exported += 1;
    }

    CsvExportOutcome {
        csv: out,
        exported,
        skipped_serial,
    }
}

/// 生成主机 CSV 样板（不读库，UTF-8 BOM + CRLF，含 `Password` / `Passphrase` 列和 3 行示例）。
pub fn hosts_csv_template() -> String {
    let mut out = String::new();
    out.push(UTF8_BOM);
    write_record(&mut out, &TEMPLATE_HEADERS);
    // 1. 密码登录的 SSH 主机，带两级分组和标签
    write_record(
        &mut out,
        &[
            "bastion-hk",
            "生产/香港",
            "ssh",
            "192.0.2.10",
            "22",
            "root",
            "password",
            "change-me",
            "",
            "",
            "",
            "none",
            "跳板;生产",
            "false",
        ],
    );
    // 2. 私钥登录的主机，经第一台跳板
    write_record(
        &mut out,
        &[
            "app-01",
            "生产/香港",
            "ssh",
            "192.0.2.20",
            "22",
            "admin",
            "key",
            "",
            "~/.ssh/id_ed25519",
            "change-me",
            "bastion-hk",
            "",
            "应用;web",
            "false",
        ],
    );
    // 3. Telnet 主机，端口留空
    write_record(
        &mut out,
        &[
            "switch-01",
            "网络设备",
            "telnet",
            "192.0.2.30",
            "",
            "admin",
            "password",
            "change-me",
            "",
            "",
            "",
            "",
            "交换机",
            "false",
        ],
    );
    out
}

fn group_full_path(group_id: i64, groups: &HashMap<i64, &Group>) -> String {
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    let mut current = Some(group_id);
    while let Some(id) = current {
        if !seen.insert(id) {
            break;
        }
        let Some(group) = groups.get(&id) else {
            break;
        };
        parts.push(group.name.as_str());
        current = group.parent_id;
    }
    parts.reverse();
    parts.join("/")
}

fn write_record(out: &mut String, fields: &[&str]) {
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_field(out, field);
    }
    out.push_str(CRLF);
}

/// RFC 4180 字段转义：含逗号、引号、换行或首尾空白时加双引号，内部 `"` 写成 `""`。
fn write_field(out: &mut String, field: &str) {
    let needs_quote = field.contains([',', '"', '\n', '\r'])
        || field.starts_with(char::is_whitespace)
        || field.ends_with(char::is_whitespace);
    if !needs_quote {
        out.push_str(field);
        return;
    }
    out.push('"');
    for ch in field.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}
