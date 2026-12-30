//! 直传目标地址与用户名的白名单校验、IPv6 规范化及候选地址提取。

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::error::{reason_keys as rk, Reason};

/// 经过白名单校验的目标主机地址（区分 IPv6 与 IPv4 / 域名）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ValidatedAddress {
    /// 不带方括号的主机地址（传给 `ssh ... -- <raw_host>`）。
    raw_host: String,
    /// 是否为 IPv6 字面量（传给 `rsync` 远端规格时需加 `[...]`）。
    is_ipv6: bool,
}

impl ValidatedAddress {
    /// 传给 OpenSSH `ssh` / `ssh -G` 命令行位置参数的裸主机名或 IP（不带方括号）。
    pub fn ssh_host(&self) -> &str {
        &self.raw_host
    }

    /// 是否为 IPv6 字面量。
    pub fn is_ipv6(&self) -> bool {
        self.is_ipv6
    }

    /// 传给 `rsync` `<user>@<host>:<path>` 的主机部分（IPv6 自动包上方括号）。
    pub fn rsync_host(&self) -> String {
        if self.is_ipv6 {
            format!("[{}]", self.raw_host)
        } else {
            self.raw_host.clone()
        }
    }

    /// 用于界面与报错展示的 `host:port`（IPv6 写成 `[addr]:port`）。
    pub fn display_host_port(&self, port: u16) -> String {
        if self.is_ipv6 {
            format!("[{}]:{port}", self.raw_host)
        } else {
            format!("{}:{port}", self.raw_host)
        }
    }

    /// 提示用户在执行机终端手动确认指纹时使用的 `ssh` 参数片段。
    pub fn manual_ssh_hint(&self, user: &str, port: u16) -> String {
        if port == 22 {
            format!("{user}@{}", self.raw_host)
        } else {
            format!("-p {port} {user}@{}", self.raw_host)
        }
    }
}

/// 一个待探测的候选连接端点（内网地址优先，其次 ZeeTerm 保存的地址）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CandidateEndpoint {
    pub address: ValidatedAddress,
    pub port: u16,
    /// 是否来自对端 `$SSH_CONNECTION` 的服务器侧地址。
    pub from_ssh_connection: bool,
}

impl CandidateEndpoint {
    pub fn display_target(&self) -> String {
        self.address.display_host_port(self.port)
    }
}

fn unsafe_endpoint(host_label: &str, detail_zh: impl Into<String>, detail_en: &str) -> Reason {
    let zh = detail_zh.into();
    Reason::new(
        rk::DIRECT_UNSAFE_ENDPOINT,
        format!("{host_label} 的目标地址或用户名包含不安全字符（{zh}），已拒绝执行"),
    )
    .with("host", host_label)
    .with("detail", detail_en)
}

/// 校验端口（1..=65535）。
pub fn validate_port(host_label: &str, port: u16) -> Result<u16, Reason> {
    if port == 0 {
        return Err(unsafe_endpoint(
            host_label,
            "端口不能为 0",
            "port cannot be 0",
        ));
    }
    Ok(port)
}

/// 按白名单校验 SSH 登录用户名：
/// - 不能为空，不能超过 64 字节；
/// - 严禁 `-` 开头（防止被 `ssh` / `rsync` 当作命令行选项）；
/// - 不能是 `.` 或 `..`；
/// - 仅允许 ASCII 字母、数字、`_`、`.`、`-`。
pub fn validate_username(host_label: &str, username: &str) -> Result<String, Reason> {
    if username.is_empty() {
        return Err(unsafe_endpoint(
            host_label,
            "用户名为空",
            "user name is empty",
        ));
    }
    if username.len() > 64 {
        return Err(unsafe_endpoint(
            host_label,
            "用户名过长",
            "user name exceeds 64 characters",
        ));
    }
    if username.starts_with('-') {
        return Err(unsafe_endpoint(
            host_label,
            "用户名不能以 '-' 开头",
            "user name starts with '-'",
        ));
    }
    if username == "." || username == ".." {
        return Err(unsafe_endpoint(
            host_label,
            "用户名不合法",
            "invalid user name '.' or '..'",
        ));
    }
    if let Some(bad) = username
        .chars()
        .find(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')))
    {
        return Err(unsafe_endpoint(
            host_label,
            format!("用户名含不允许的字符 '{bad}'"),
            &format!("user name contains disallowed character '{bad}'"),
        ));
    }
    Ok(username.to_owned())
}

/// 按白名单校验主机地址（支持 IPv4、域名/SSH 别名、带或不带方括号的 IPv6）：
/// - 不能为空，不能超过 255 字节；
/// - 严禁 `-` 开头（包括方括号内外），防止注入 `-oProxyCommand=...` 等选项；
/// - 方括号包起来的地址必须是合法 IPv6 字面量（不含 `%zone` 作用域，跨机无意义且带特殊字符）；
/// - 裸地址如果含 `:`，必须是合法 IPv6 字面量（若为 `::ffff:a.b.c.d` 映射地址则规范化为 IPv4）；
/// - 其余地址仅允许 `[A-Za-z0-9._-]`，且不能是 `.` 或 `..`。
pub fn validate_address(host_label: &str, raw: &str) -> Result<ValidatedAddress, Reason> {
    if raw.is_empty() {
        return Err(unsafe_endpoint(host_label, "地址为空", "address is empty"));
    }
    if raw.len() > 255 {
        return Err(unsafe_endpoint(
            host_label,
            "地址过长",
            "address exceeds 255 characters",
        ));
    }
    if raw.starts_with('-') {
        return Err(unsafe_endpoint(
            host_label,
            "地址不能以 '-' 开头",
            "address starts with '-'",
        ));
    }

    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return parse_clean_ipv6(host_label, inner);
    }
    if raw.contains('[') || raw.contains(']') {
        return Err(unsafe_endpoint(
            host_label,
            "方括号不配对",
            "unmatched brackets in address",
        ));
    }
    if raw.contains(':') {
        return parse_clean_ipv6(host_label, raw);
    }

    if raw == "." || raw == ".." {
        return Err(unsafe_endpoint(
            host_label,
            "地址不能是 '.' 或 '..'",
            "address cannot be '.' or '..'",
        ));
    }
    if let Some(bad) = raw
        .chars()
        .find(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')))
    {
        return Err(unsafe_endpoint(
            host_label,
            format!("地址含不允许的字符 '{bad}'"),
            &format!("address contains disallowed character '{bad}'"),
        ));
    }

    // 如果是纯数字与点但又不是合法域名/IPv4，保持按普通主机名交给 ssh，但确保没有任何危险字符。
    if let Ok(v4) = raw.parse::<Ipv4Addr>() {
        return Ok(ValidatedAddress {
            raw_host: v4.to_string(),
            is_ipv6: false,
        });
    }

    Ok(ValidatedAddress {
        raw_host: raw.to_owned(),
        is_ipv6: false,
    })
}

fn parse_clean_ipv6(host_label: &str, text: &str) -> Result<ValidatedAddress, Reason> {
    if text.is_empty() {
        return Err(unsafe_endpoint(
            host_label,
            "IPv6 地址为空",
            "empty IPv6 address",
        ));
    }
    if text.starts_with('-') {
        return Err(unsafe_endpoint(
            host_label,
            "地址不能以 '-' 开头",
            "address starts with '-'",
        ));
    }
    if text.contains('%') {
        return Err(unsafe_endpoint(
            host_label,
            "跨服务器直传不支持带网卡作用域（%）的链路本地 IPv6 地址",
            "IPv6 zone index '%' is not supported across servers",
        ));
    }
    if !text
        .chars()
        .all(|ch| ch.is_ascii_hexdigit() || matches!(ch, ':' | '.'))
    {
        return Err(unsafe_endpoint(
            host_label,
            "IPv6 地址含非法字符",
            "IPv6 address contains invalid characters",
        ));
    }
    let parsed = text.parse::<Ipv6Addr>().map_err(|_| {
        unsafe_endpoint(
            host_label,
            format!("IPv6 地址格式不合法：{text}"),
            "malformed IPv6 address",
        )
    })?;
    // 双栈 sshd 在 $SSH_CONNECTION 里常把 IPv4 写成 ::ffff:10.0.0.2；规范化回 IPv4，
    // 避免在纯 IPv4 路由的执行机上按 IPv6 拨号失败。
    if let Some(mapped_v4) = parsed.to_ipv4_mapped() {
        return Ok(ValidatedAddress {
            raw_host: mapped_v4.to_string(),
            is_ipv6: false,
        });
    }
    Ok(ValidatedAddress {
        raw_host: parsed.to_string(),
        is_ipv6: true,
    })
}

/// 从远端 `$SSH_CONNECTION`（`client_ip client_port server_ip server_port`）提取服务器侧地址与端口。
///
/// 格式不对、端口超界或地址通不过白名单（含链路本地 `fe80::` / `127.0.0.0/8` / `::1` 回环地址）时返回 `None`，
/// 因为另一台服务器连回环或链路本地地址只会连到它自己。
pub fn parse_ssh_connection_server(
    host_label: &str,
    ssh_connection: &str,
) -> Option<(ValidatedAddress, u16)> {
    let mut parts = ssh_connection.split_whitespace();
    let _client_ip = parts.next()?;
    let _client_port = parts.next()?;
    let server_ip = parts.next()?;
    let server_port_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let port: u16 = server_port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    let addr = validate_address(host_label, server_ip).ok()?;
    // 过滤回环地址与 IPv6 链路本地地址：执行机连 127.0.0.1 或 ::1 会连到执行机自己！
    if let Ok(v4) = addr.ssh_host().parse::<Ipv4Addr>() {
        if v4.is_loopback() || v4.is_unspecified() {
            return None;
        }
    }
    if let Ok(v6) = addr.ssh_host().parse::<Ipv6Addr>() {
        if v6.is_loopback() || v6.is_unspecified() || v6.is_unicast_link_local() {
            return None;
        }
    }
    Some((addr, port))
}

/// 按 P1 第 3 条生成目标主机的候选地址列表：
/// 1. 先试对端 `$SSH_CONNECTION` 里的服务器地址和端口（若合法且非回环/链路本地）；
/// 2. 再试 ZeeTerm 里保存的地址和端口（若与第 1 项重复则去重）。
pub fn candidate_endpoints(
    host_label: &str,
    saved_host: &str,
    saved_port: u16,
    peer_ssh_connection: Option<&str>,
) -> Result<Vec<CandidateEndpoint>, Reason> {
    let saved_port = validate_port(host_label, saved_port)?;
    let saved_addr = validate_address(host_label, saved_host)?;

    let mut out = Vec::with_capacity(2);
    if let Some(conn_env) = peer_ssh_connection {
        if let Some((internal_addr, internal_port)) =
            parse_ssh_connection_server(host_label, conn_env)
        {
            out.push(CandidateEndpoint {
                address: internal_addr,
                port: internal_port,
                from_ssh_connection: true,
            });
        }
    }
    let same_as_internal = out
        .first()
        .is_some_and(|first| first.address == saved_addr && first.port == saved_port);
    if !same_as_internal {
        out.push(CandidateEndpoint {
            address: saved_addr,
            port: saved_port,
            from_ssh_connection: false,
        });
    }
    Ok(out)
}
