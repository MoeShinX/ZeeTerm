//! 临时 `0600` SSH 配置文件生成与 `ssh -G` 生效配置检查（含多级 `ProxyJump` 跳板机）。

use crate::error::{reason_keys as rk, Reason};
use crate::sftp::direct_copy::address::{
    validate_address, validate_port, validate_username, ValidatedAddress,
};

/// 多级 `ProxyJump` 递归检查的最大跳数上限，防止用户配置环路导致死循环。
pub const MAX_PROXY_JUMP_HOPS: usize = 10;

/// 生成写入执行机 `0600` 临时文件的 SSH 配置内容（P1 第 4 条）。
///
/// OpenSSH 配置按「先出现者生效」规则取值：
/// - 10 项安全参数和 2 项保活参数写在文件最前面，任何跳板机（`ProxyJump` 会把 `-F` 传给每一跳）和用户的
///   `~/.ssh/config`、`/etc/ssh/ssh_config` 都无法把 `StrictHostKeyChecking` 降成 `accept-new` / `no`，
///   也无法打开 `CheckHostIP`、`UpdateHostKeys`、`ForwardAgent`、`PermitLocalCommand` 或连接复用；
/// - 保活参数让 `ssh` 在链路断开约 45 秒后自己退出。不能只靠 `rsync --timeout`：目标拉源时它只看写得出去
///   写不出去，断了的链路照样能往本机缓冲里写，会一直等到 TCP 超时；
/// - 后面依次 `Include ~/.ssh/config` 与 `Include /etc/ssh/ssh_config`，保留用户的别名、`ProxyJump`
///   跳板机和 `IdentityFile` 密钥设置。
pub fn build_temp_ssh_config() -> &'static str {
    concat!(
        "BatchMode yes\n",
        "StrictHostKeyChecking yes\n",
        "ConnectTimeout 10\n",
        "ForwardAgent no\n",
        "ClearAllForwardings yes\n",
        "UpdateHostKeys no\n",
        "PermitLocalCommand no\n",
        "ControlMaster no\n",
        "ControlPath none\n",
        "CheckHostIP no\n",
        "ServerAliveInterval 15\n",
        "ServerAliveCountMax 3\n",
        "Include ~/.ssh/config\n",
        "Include /etc/ssh/ssh_config\n",
    )
}

/// `ssh -G` 输出里与安全检查相关的生效项。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshEffectiveConfig {
    /// 非 `none` 的生效 `ProxyCommand`。
    pub proxy_command: Option<String>,
    /// 非 `none` 的生效 `ProxyJump` 原始串（逗号分隔）。
    pub proxy_jump: Option<String>,
}

/// 解析 `LC_ALL=C ssh -F <cfg> ... -G -- <host>` 的标准输出。
pub fn parse_ssh_g_output(stdout: &str) -> SshEffectiveConfig {
    let mut cfg = SshEffectiveConfig::default();
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, rest)) = split_first_ws(line) else {
            continue;
        };
        let value = rest.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("none") {
            continue;
        }
        if key.eq_ignore_ascii_case("proxycommand") && cfg.proxy_command.is_none() {
            cfg.proxy_command = Some(value.to_owned());
        } else if key.eq_ignore_ascii_case("proxyjump") && cfg.proxy_jump.is_none() {
            cfg.proxy_jump = Some(value.to_owned());
        }
    }
    cfg
}

fn split_first_ws(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(char::is_whitespace)?;
    Some((&s[..idx], &s[idx..]))
}

/// `ProxyJump` 链条里的一跳规格：`[user@]host[:port]` 或 `[user@][ipv6][:port]`。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JumpHopSpec {
    pub user: Option<String>,
    pub address: ValidatedAddress,
    pub port: Option<u16>,
}

/// 解析 OpenSSH `ProxyJump` 的逗号分隔跳板列表，并对每一跳做白名单校验。
pub fn parse_proxy_jump_chain(
    runner_label: &str,
    raw_chain: &str,
) -> Result<Vec<JumpHopSpec>, Reason> {
    let mut hops = Vec::new();
    for part in raw_chain.split(',') {
        let spec = part.trim();
        if spec.is_empty() || spec.eq_ignore_ascii_case("none") {
            continue;
        }
        hops.push(parse_single_jump_hop(runner_label, spec)?);
    }
    Ok(hops)
}

fn parse_single_jump_hop(runner_label: &str, spec: &str) -> Result<JumpHopSpec, Reason> {
    let (user_part, host_port_part) = match spec.rsplit_once('@') {
        Some((u, hp)) => (Some(u), hp),
        None => (None, spec),
    };
    let user = match user_part {
        Some(u) => Some(validate_username(runner_label, u)?),
        None => None,
    };

    let (host_str, port_opt) = if let Some(after_open) = host_port_part.strip_prefix('[') {
        let Some((ipv6_body, tail)) = after_open.split_once(']') else {
            return Err(Reason::new(
                rk::DIRECT_SSH_CONFIG_ERROR,
                format!("检查 {runner_label} 上的 SSH 配置（ssh -G）失败：ProxyJump IPv6 缺少 ']'"),
            )
            .with("runner", runner_label)
            .with("detail", "unclosed '[' in ProxyJump"));
        };
        let port = if tail.is_empty() {
            None
        } else if let Some(port_text) = tail.strip_prefix(':') {
            let p: u16 = port_text.parse().map_err(|_| {
                Reason::new(
                    rk::DIRECT_SSH_CONFIG_ERROR,
                    format!(
                        "检查 {runner_label} 上的 SSH 配置（ssh -G）失败：ProxyJump 端口 '{port_text}' 不合法"
                    ),
                )
                .with("runner", runner_label)
                .with("detail", format!("invalid port '{port_text}' in ProxyJump"))
            })?;
            Some(validate_port(runner_label, p)?)
        } else {
            return Err(
                Reason::new(
                    rk::DIRECT_SSH_CONFIG_ERROR,
                    format!(
                        "检查 {runner_label} 上的 SSH 配置（ssh -G）失败：ProxyJump '{spec}' 格式不合法"
                    ),
                )
                .with("runner", runner_label)
                .with("detail", format!("invalid ProxyJump spec '{spec}'")),
            );
        };
        (format!("[{ipv6_body}]"), port)
    } else if let Some((h, p_str)) = host_port_part.rsplit_once(':') {
        // 如果还有第二个 ':'，说明是未加括号的裸 IPv6（没有端口），整串作为地址校验。
        if h.contains(':') {
            (host_port_part.to_owned(), None)
        } else {
            let p: u16 = p_str.parse().map_err(|_| {
                Reason::new(
                    rk::DIRECT_SSH_CONFIG_ERROR,
                    format!(
                        "检查 {runner_label} 上的 SSH 配置（ssh -G）失败：ProxyJump 端口 '{p_str}' 不合法"
                    ),
                )
                .with("runner", runner_label)
                .with("detail", format!("invalid port '{p_str}' in ProxyJump"))
            })?;
            (h.to_owned(), Some(validate_port(runner_label, p)?))
        }
    } else {
        (host_port_part.to_owned(), None)
    };

    let address = validate_address(runner_label, &host_str)?;
    Ok(JumpHopSpec {
        user,
        address,
        port: port_opt,
    })
}
