//! 主机 CSV 预览行与导入计划：纯函数，跳板机链、私钥凭据复用与去重直接复用 `ssh_config::plan`。

use std::collections::HashMap;
use std::path::Path;

use crate::model::{
    normalize_address, AuthMethod, Host, Identity, Protocol, Proxy, ProxyMode, DEFAULT_SSH_PORT,
    DEFAULT_TELNET_PORT,
};
use crate::ssh_config::load::join_native;
use crate::ssh_config::plan::{host_exists, plan_jumps, plan_key_identities, JumpInput};
use crate::ssh_config::{JumpTarget, PlanAuth, PlanNote, ProxyJump};

use super::parse::{ParsedCsv, RawCsvRow};

/// 主机密码凭据的命名后缀（和 `host_form::default_password_name` 保持同一条规则，
/// 落库数据不随界面语言改变）。
pub struct PasswordCredentialName;

impl PasswordCredentialName {
    pub fn for_host(host_name: &str) -> String {
        format!("{host_name} 的密码")
    }
}

/// 仅在导入期间驻留内存的敏感字符串（密码 / 私钥口令）。
///
/// 手写 `Debug` 一律打印 `***`，不让明文进入日志或断言输出。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretText(String);

impl SecretText {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn as_non_empty(&self) -> Option<&str> {
        (!self.0.is_empty()).then_some(self.0.as_str())
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            f.write_str("SecretText(\"\")")
        } else {
            f.write_str("SecretText(\"***\")")
        }
    }
}

/// 计划要对照的现有数据。
#[derive(Debug, Clone, Copy)]
pub struct CsvImportContext<'a> {
    pub hosts: &'a [Host],
    pub identities: &'a [Identity],
    pub proxies: &'a [Proxy],
    /// 用户目录：`KeyPath` 开头的 `~` 按它展开（连接时私钥路径原样读文件，不展开）；拿不到就原样保留。
    pub home: Option<&'a Path>,
}

/// 单行校验错误（有错的行不能勾选导入，错误列表里永不含密码或口令）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvRowError {
    MissingLabel,
    MissingHostname,
    /// `Hostname` 未通过 `host_save_in` 同一套地址校验（带结构化原因）。
    InvalidHostname(crate::error::Reason),
    /// 协议不是 `ssh` 或 `telnet`（含 `serial`）。
    UnsupportedProtocol(String),
    /// 端口不是 1–65535 的整数。
    InvalidPort(String),
    /// SSH 主机缺少用户名。
    MissingUsername,
    /// `Auth` 不是 `password` / `key` / `agent`。
    InvalidAuth(String),
    /// Telnet 主机只能用密码认证。
    TelnetPasswordOnly,
    /// `Auth=key` 时缺少 `KeyPath`。
    MissingKeyPath,
    /// `LegacyAlgorithms` 不是合法布尔值。
    InvalidLegacyAlgorithms(String),
}

/// CSV 行级提示（不影响勾选导入，用于预览里提醒用户）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvPlanNote {
    /// 复用了 `ssh_config::plan` 产出的跳板机提示。
    Jump(PlanNote),
    /// `Proxy` 写了名字但 ZeeTerm 里没有同名代理：已改为跟随默认代理。
    ProxyNotFound(String),
    /// 同时写了跳板机和代理：按表单规则有跳板机时不用代理。
    ProxyIgnoredWithJump,
    /// CSV 写了 `Passphrase`，但这次复用了已有（或前一行已带口令的）私钥凭据，没有覆盖原口令。
    PassphraseNotOverwritten,
}

/// 预览里的一行主机。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvRow {
    pub line: usize,
    pub label: String,
    /// 分组路径各段（空 = 未写分组，落库时放进对话框选的默认分组）。
    pub group_path: Vec<String>,
    pub protocol: Protocol,
    pub address: String,
    pub port: u16,
    pub username: String,
    pub auth_method: AuthMethod,
    /// 仅当 `auth_method == AuthMethod::Password` 时有效；绝不对外展示明文。
    pub(crate) password: SecretText,
    /// 仅当 `auth_method == AuthMethod::Key` 时有效。
    pub key_path: Option<String>,
    /// 仅当 `auth_method == AuthMethod::Key` 时有效；绝不对外展示明文。
    pub(crate) passphrase: SecretText,
    pub proxy_jump: ProxyJump,
    /// CSV 里的 `Proxy` 原始值（已 trim）。
    pub proxy_raw: String,
    pub tags: Vec<String>,
    pub legacy_algorithms: bool,
    /// 现有库里是否已有同协议、地址、端口、用户名的主机。
    pub exists: bool,
    pub errors: Vec<CsvRowError>,
}

impl CsvRow {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }

    /// 预览界面「含密码」小标记的依据（不暴露密码内容）。
    pub fn has_password(&self) -> bool {
        self.auth_method == AuthMethod::Password && !self.password.is_empty()
    }

    /// 分组路径的展示形式（`生产/香港`），未写时为 `None`。
    pub fn group_display(&self) -> Option<String> {
        (!self.group_path.is_empty()).then(|| self.group_path.join("/"))
    }
}

/// 导入计划里要新建的一条私钥文件凭据（可选带口令；手写 `Debug` 隐藏口令）。
#[derive(Clone, PartialEq, Eq)]
pub struct CsvNewKeyIdentity {
    pub name: String,
    pub path: String,
    pub(crate) passphrase: SecretText,
}

impl std::fmt::Debug for CsvNewKeyIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CsvNewKeyIdentity")
            .field("name", &self.name)
            .field("path", &self.path)
            .field("passphrase", &self.passphrase)
            .finish()
    }
}

/// 一行的计划结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvRowPlan {
    pub jump: JumpTarget,
    /// 私钥凭据复用 / 新建结果（密码 / agent 行恒为 `PlanAuth::Password`）。
    pub auth: PlanAuth,
    pub proxy_mode: ProxyMode,
    pub proxy_id: Option<i64>,
    pub notes: Vec<CsvPlanNote>,
}

/// 按当前勾选算出的整份 CSV 导入计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvImportPlan {
    pub rows: Vec<CsvRowPlan>,
    /// 要创建的行下标，按拓扑顺序（跳板机先于依赖它的主机）。
    pub order: Vec<usize>,
    /// 要新建的私钥文件凭据（含首次出现时附带的口令）。
    pub key_identities: Vec<CsvNewKeyIdentity>,
}

/// 把解析出的原始 CSV 行校验、规整成预览行，并标出已存在的主机。
pub fn build_rows(parsed: &ParsedCsv, ctx: &CsvImportContext<'_>) -> Vec<CsvRow> {
    parsed.rows.iter().map(|raw| build_one(raw, ctx)).collect()
}

fn build_one(raw: &RawCsvRow, ctx: &CsvImportContext<'_>) -> CsvRow {
    let mut errors = Vec::new();

    let label = raw.label.trim().to_owned();
    if label.is_empty() {
        errors.push(CsvRowError::MissingLabel);
    }

    let group_path = parse_group_path(&raw.group);

    let proto_trimmed = raw.protocol.trim();
    let protocol = match proto_trimmed.to_ascii_lowercase().as_str() {
        "" | "ssh" => Protocol::Ssh,
        "telnet" => Protocol::Telnet,
        _ => {
            errors.push(CsvRowError::UnsupportedProtocol(proto_trimmed.to_owned()));
            Protocol::Ssh
        }
    };

    let address = normalize_address(&raw.hostname);
    if address.is_empty() {
        errors.push(CsvRowError::MissingHostname);
    } else if let Err(reason) = crate::ssh::known_hosts::check_host_address(&address) {
        errors.push(CsvRowError::InvalidHostname(reason));
    }

    let port_trimmed = raw.port.trim();
    let default_port = match protocol {
        Protocol::Telnet => DEFAULT_TELNET_PORT,
        _ => DEFAULT_SSH_PORT,
    };
    let port = if port_trimmed.is_empty() {
        default_port
    } else {
        match port_trimmed.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => {
                errors.push(CsvRowError::InvalidPort(port_trimmed.to_owned()));
                default_port
            }
        }
    };

    let username = raw.username.trim().to_owned();
    if protocol == Protocol::Ssh && username.is_empty() {
        errors.push(CsvRowError::MissingUsername);
    }

    let key_path_trimmed = expand_home(raw.key_path.trim(), ctx.home);
    let auth_trimmed = raw.auth.trim();
    let auth_method = match auth_trimmed.to_ascii_lowercase().as_str() {
        "" => {
            if !key_path_trimmed.is_empty() {
                AuthMethod::Key
            } else {
                AuthMethod::Password
            }
        }
        "password" => AuthMethod::Password,
        "key" => AuthMethod::Key,
        "agent" => AuthMethod::Agent,
        _ => {
            errors.push(CsvRowError::InvalidAuth(auth_trimmed.to_owned()));
            AuthMethod::Password
        }
    };

    if protocol == Protocol::Telnet && auth_method != AuthMethod::Password {
        errors.push(CsvRowError::TelnetPasswordOnly);
    }
    if auth_method == AuthMethod::Key && key_path_trimmed.is_empty() {
        errors.push(CsvRowError::MissingKeyPath);
    }

    let legacy_trimmed = raw.legacy_algorithms.trim();
    let legacy_algorithms = match legacy_trimmed.to_ascii_lowercase().as_str() {
        "" | "false" | "0" | "no" => false,
        "true" | "1" | "yes" => protocol == Protocol::Ssh,
        _ => {
            errors.push(CsvRowError::InvalidLegacyAlgorithms(
                legacy_trimmed.to_owned(),
            ));
            false
        }
    };

    let proxy_jump = parse_proxy_jump(&raw.proxy_jump);
    let proxy_raw = raw.proxy.trim().to_owned();
    let tags = parse_tags(&raw.tags);

    let exists = errors.is_empty() && host_exists(ctx.hosts, protocol, &address, port, &username);

    CsvRow {
        line: raw.line,
        label,
        group_path,
        protocol,
        address,
        port,
        username,
        auth_method,
        password: if auth_method == AuthMethod::Password {
            raw.password.clone()
        } else {
            SecretText::default()
        },
        key_path: (auth_method == AuthMethod::Key && !key_path_trimmed.is_empty())
            .then_some(key_path_trimmed),
        passphrase: if auth_method == AuthMethod::Key {
            raw.passphrase.clone()
        } else {
            SecretText::default()
        },
        proxy_jump,
        proxy_raw,
        tags,
        legacy_algorithms,
        exists,
        errors,
    }
}

/// 预览打开时的默认勾选：合法且不存在的行勾选；有错或已存在的行不勾。
pub fn default_selection(rows: &[CsvRow]) -> Vec<bool> {
    rows.iter()
        .map(|row| row.is_valid() && !row.exists)
        .collect()
}

/// 按当前勾选算出整份计划（复用 `ssh_config::plan` 的跳板机链与私钥凭据规划）。
pub fn plan_import(
    rows: &[CsvRow],
    selected: &[bool],
    ctx: &CsvImportContext<'_>,
) -> CsvImportPlan {
    // 有错的行无论调用方怎么传，都不能进入导入计划。
    let effective_selected: Vec<bool> = rows
        .iter()
        .enumerate()
        .map(|(idx, row)| row.is_valid() && selected.get(idx).copied().unwrap_or(false))
        .collect();

    let jump_inputs: Vec<JumpInput<'_>> = rows
        .iter()
        .map(|row| JumpInput {
            name: &row.label,
            eligible_as_jump: row.is_valid() && row.protocol == Protocol::Ssh,
            proxy_jump: &row.proxy_jump,
        })
        .collect();
    let jump_plan = plan_jumps(&jump_inputs, &effective_selected, ctx.hosts);

    let key_paths: Vec<Option<&str>> = rows.iter().map(|row| row.key_path.as_deref()).collect();
    let key_plan = plan_key_identities(&key_paths, &effective_selected, ctx.identities);

    // 现有代理按名称索引（重名取 id 最小的，结果稳定）。
    let mut proxy_by_name: HashMap<&str, &Proxy> = HashMap::new();
    for proxy in ctx.proxies {
        let slot = proxy_by_name.entry(proxy.name.trim()).or_insert(proxy);
        if proxy.id < slot.id {
            *slot = proxy;
        }
    }

    // 把新建私钥凭据和口令配对：只有新建凭据时写口令，复用已有凭据或重复路径已有口令时不覆盖并加提示。
    let mut key_identities: Vec<CsvNewKeyIdentity> = key_plan
        .identities
        .into_iter()
        .map(|item| CsvNewKeyIdentity {
            name: item.name,
            path: item.path,
            passphrase: SecretText::default(),
        })
        .collect();

    let mut row_plans = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        let mut notes: Vec<CsvPlanNote> = jump_plan.notes[idx]
            .iter()
            .cloned()
            .map(CsvPlanNote::Jump)
            .collect();

        let jump = jump_plan.jumps[idx].clone();
        let auth = key_plan.auth[idx].clone();

        // 口令处理：复用已有凭据时不覆盖并提示；新建凭据只接受第一次非空口令。
        if effective_selected[idx] && !row.passphrase.is_empty() {
            match auth {
                PlanAuth::ExistingKey(_) => {
                    notes.push(CsvPlanNote::PassphraseNotOverwritten);
                }
                PlanAuth::NewKey(pos) => {
                    if let Some(new_key) = key_identities.get_mut(pos) {
                        if new_key.passphrase.is_empty() {
                            new_key.passphrase = row.passphrase.clone();
                        } else if new_key.passphrase != row.passphrase {
                            notes.push(CsvPlanNote::PassphraseNotOverwritten);
                        }
                    }
                }
                PlanAuth::Password => {}
            }
        } else if !effective_selected[idx]
            && row.is_valid()
            && !row.passphrase.is_empty()
            && row.key_path.as_deref().is_some_and(|path| {
                // 未勾选但路径命中已有私钥凭据：预览里也提前给出口令不覆盖提示，方便用户决策。
                let target = crate::ssh_config::load::path_key(std::path::Path::new(path));
                ctx.identities.iter().any(|id| {
                    id.kind == crate::model::IdentityKind::KeyFile
                        && id.key_path.as_deref().is_some_and(|p| {
                            crate::ssh_config::load::path_key(std::path::Path::new(p)) == target
                        })
                })
            })
        {
            notes.push(CsvPlanNote::PassphraseNotOverwritten);
        }

        // 代理策略：有跳板机时照表单规则不用代理。
        let (proxy_mode, proxy_id) = if jump != JumpTarget::None {
            if !row.proxy_raw.is_empty() && !row.proxy_raw.eq_ignore_ascii_case("none") {
                notes.push(CsvPlanNote::ProxyIgnoredWithJump);
            }
            (ProxyMode::None, None)
        } else if row.proxy_raw.is_empty() {
            (ProxyMode::Default, None)
        } else if row.proxy_raw.eq_ignore_ascii_case("none") {
            (ProxyMode::None, None)
        } else if let Some(proxy) = proxy_by_name.get(row.proxy_raw.as_str()) {
            (ProxyMode::Custom, Some(proxy.id))
        } else {
            notes.push(CsvPlanNote::ProxyNotFound(row.proxy_raw.clone()));
            (ProxyMode::Default, None)
        };

        row_plans.push(CsvRowPlan {
            jump,
            auth,
            proxy_mode,
            proxy_id,
            notes,
        });
    }

    CsvImportPlan {
        rows: row_plans,
        order: jump_plan.order,
        key_identities,
    }
}

/// `~`、`~/…`、`~\…` 展开成用户目录下的路径（同 SSH 配置导入的 `IdentityFile`）；其余原样。
fn expand_home(raw: &str, home: Option<&Path>) -> String {
    let Some(home) = home.filter(|home| !home.as_os_str().is_empty()) else {
        return raw.to_owned();
    };
    match raw
        .strip_prefix("~/")
        .or_else(|| raw.strip_prefix("~\\"))
        .or_else(|| (raw == "~").then_some(""))
    {
        Some(rest) => join_native(home, rest).to_string_lossy().into_owned(),
        None => raw.to_owned(),
    }
}

fn parse_group_path(raw: &str) -> Vec<String> {
    raw.split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_proxy_jump(raw: &str) -> ProxyJump {
    let hops: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|hop| !hop.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if hops.is_empty() {
        ProxyJump::Unset
    } else {
        ProxyJump::Hops(hops)
    }
}

fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for segment in raw.split(';') {
        let tag = segment.trim();
        if !tag.is_empty() && !tags.iter().any(|existing| existing == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags
}
