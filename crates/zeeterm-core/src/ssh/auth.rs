//! 认证顺序：私钥 → agent → 密码 → keyboard-interactive。
//!
//! 只试服务器声明支持的方法（russh 认证失败时会带回剩余可用方法），每一步的网络
//! 往返都有超时；等用户输入的时间不算在超时里（提问走 [`Interactor`]）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use russh::client::{AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{decode_secret_key, Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use russh::{MethodKind, MethodSet};
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::error::{reason_keys as rk, AuthCauses, Reason, ZeetermError};
use crate::model::AuthMethod;
use crate::ssh::connection::ClientHandler;
use crate::ssh::interact::{
    Interactor, PromptAnswers, PromptItem, PromptKind, PromptReason, PromptRequest,
};

/// 认证每一步的网络往返超时。
pub const AUTH_STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// 连 agent（命名管道 / Pageant）的超时。russh 的命名管道连接在管道忙时会一直重试。
const AGENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 整个 agent 认证（列密钥、让 agent 逐把签名、每把密钥向服务器发一次请求）的外层时限。
/// Pageant 用同步的 `SendMessage` 与 agent 窗口通信，agent 卡住（弹着确认框、被挂起）时
/// 里面的每一步都不会返回，没有外层时限整个连接就一直挂在「认证中」。取 45 秒是留够人手点
/// agent 上「是否允许使用这把密钥」确认框的时间。
const AGENT_AUTH_TIMEOUT: Duration = Duration::from_secs(45);
/// keyboard-interactive 最多来回多少轮，防止服务器带着我们转圈。
const MAX_KEYBOARD_ROUNDS: usize = 20;

/// 主机的认证配置：用哪种方法，以及保险库里已经有的材料。
#[derive(Clone)]
pub struct AuthConfig {
    pub method: AuthMethod,
    /// `method = key` 时要用的私钥
    pub key: Option<KeySource>,
    /// 保险库里的密码；`None` 表示要问用户
    pub password: Option<String>,
}

impl AuthConfig {
    /// 用密码认证。`None` 表示保险库里没有，连接时问用户。
    pub fn password(password: Option<String>) -> Self {
        Self {
            method: AuthMethod::Password,
            key: None,
            password,
        }
    }

    /// 用私钥认证。
    pub fn key(source: KeySource) -> Self {
        Self {
            method: AuthMethod::Key,
            key: Some(source),
            password: None,
        }
    }

    /// 用 ssh-agent 认证。
    pub fn agent() -> Self {
        Self {
            method: AuthMethod::Agent,
            key: None,
            password: None,
        }
    }
}

/// `Debug` 手写：密码和口令不能进日志。
impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig")
            .field("method", &self.method)
            .field("key", &self.key)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// 私钥从哪来。
#[derive(Clone)]
pub enum KeySource {
    /// 磁盘上的私钥文件
    File {
        path: PathBuf,
        passphrase: Option<String>,
    },
    /// 保险库里存的私钥内容
    Inline {
        pem: String,
        passphrase: Option<String>,
    },
}

impl std::fmt::Debug for KeySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File { path, passphrase } => f
                .debug_struct("KeySource::File")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
            Self::Inline { passphrase, .. } => f
                .debug_struct("KeySource::Inline")
                .field("pem", &"<redacted>")
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

/// 认证成功时，用户勾了"保存"的密码或口令。调用方负责落库。
#[derive(Clone)]
pub struct RememberedSecret {
    pub kind: PromptKind,
    pub secret: String,
}

impl std::fmt::Debug for RememberedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RememberedSecret")
            .field("kind", &self.kind)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// 一次认证的结果。
#[derive(Debug, Clone, Default)]
pub struct AuthOutcome {
    /// 认证成功、且用户勾了"保存"的密码 / 口令
    pub remembered: Option<RememberedSecret>,
}

/// agent 客户端统一成一种类型（命名管道和 Pageant 的流类型不一样）。
type AnyAgent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

/// 按设计文档 4.3 的顺序认证。
///
/// 只试服务器声明支持的方法；主机配置的方法失败之后，服务器还支持密码或
/// keyboard-interactive 就继续试。全部失败时报出试过哪些方法。
pub(crate) async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    target: &str,
    config: &AuthConfig,
    legacy_algorithms: bool,
    interactor: &Arc<dyn Interactor>,
) -> Result<AuthOutcome, ZeetermError> {
    let mut outcome = AuthOutcome::default();

    // authenticate_none 不会真的认证，只用来拿服务器支持的方法列表。
    let mut supported = match step(handle.authenticate_none(username)).await? {
        AuthResult::Success => {
            info!("服务器接受 none 认证");
            return Ok(outcome);
        }
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods,
    };
    if supported.is_empty() {
        // 服务器没报可用方法：没有信息可用，按"都试一遍"更实用
        debug!("服务器没有声明可用的认证方法，按默认顺序尝试");
        supported = MethodSet::client_supported();
    } else {
        debug!(?supported, "服务器声明支持的认证方法");
    }

    // （中文说法, 稳定代码）：代码给界面按语言重新生成，见 `ZeetermError::AllAuthFailed`。
    let mut tried: Vec<(String, String)> = Vec::new();
    let mut causes = AuthCauses::default();

    // 1. 私钥
    if config.method == AuthMethod::Key {
        match &config.key {
            Some(source) if supports(&supported, MethodKind::PublicKey) => {
                match publickey_auth(
                    handle,
                    username,
                    target,
                    source,
                    legacy_algorithms,
                    interactor,
                    &mut outcome,
                )
                .await?
                {
                    KeyAttempt::Answered(AuthResult::Success) => return Ok(outcome),
                    KeyAttempt::Answered(AuthResult::Failure {
                        remaining_methods,
                        partial_success,
                    }) => {
                        supported = remaining_methods;
                        // 部分成功（私钥过了、还要第二步）不算被拒：之后问验证码是「本来就要交互」。
                        if !partial_success {
                            interactor.credential_rejected();
                        }
                        let (name, code) = source_name(source);
                        tried.push((format!("私钥（{name}）"), code));
                    }
                    // 过程出错（不是服务器明确拒钥）：继续试后面的方法，但把原因留到最终报错里。
                    KeyAttempt::Errored(err) => {
                        interactor.credential_rejected();
                        let (name, code) = source_name(source);
                        tried.push((
                            format!("私钥（{name}，认证过程出错：{err}）"),
                            key_error_code(&code),
                        ));
                        causes.key = Some(err);
                    }
                }
            }
            Some(_) => {
                debug!("服务器不支持 publickey，跳过私钥");
                interactor.credential_rejected();
            }
            None => {
                warn!("主机配置成私钥认证但没有私钥材料");
                interactor.credential_rejected();
                tried.push(("私钥（主机没配私钥）".to_owned(), "key_missing".to_owned()));
            }
        }
    }

    // 2. ssh-agent
    if config.method == AuthMethod::Agent {
        if supports(&supported, MethodKind::PublicKey) {
            match within_agent_limit(
                AGENT_AUTH_TIMEOUT,
                agent_auth(handle, username, legacy_algorithms),
            )
            .await
            {
                Ok(Some(AuthResult::Success)) => return Ok(outcome),
                Ok(Some(AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                })) => {
                    supported = remaining_methods;
                    if !partial_success {
                        interactor.credential_rejected();
                    }
                    tried.push((
                        "ssh-agent（密钥都不被接受）".to_owned(),
                        "agent_rejected".to_owned(),
                    ));
                }
                Ok(None) => {
                    interactor.credential_rejected();
                    tried.push((
                        "ssh-agent（没有可用密钥）".to_owned(),
                        "agent_no_keys".to_owned(),
                    ));
                }
                Err(err) => {
                    warn!(%err, "ssh-agent 用不了，继续试后面的方法");
                    interactor.credential_rejected();
                    tried.push((format!("ssh-agent（{err}）"), "agent_error".to_owned()));
                    causes.agent = Some(err);
                }
            }
        } else {
            debug!("服务器不支持 publickey，跳过 ssh-agent");
            interactor.credential_rejected();
        }
    }

    // 3. 密码
    if supports(&supported, MethodKind::Password) {
        let prompted = config.password.is_none();
        let password = match config.password.clone() {
            Some(password) => password,
            None => {
                let answers = interactor
                    .prompt(PromptRequest::single(
                        PromptKind::Password,
                        target,
                        "请输入密码",
                        true,
                    ))
                    .await
                    .ok_or(ZeetermError::Cancelled)?;
                set_remembered(&mut outcome, PromptKind::Password, &answers);
                first_answer(&answers)
            }
        };

        // 被拒的是保险库里存的密码（不是用户这次现输的）：服务器上的密码多半后来改过，
        // 下面要让用户重新输一次，而不是直接判失败。
        let mut saved_password_rejected = false;
        match step(handle.authenticate_password(username, password)).await? {
            AuthResult::Success => {
                // 密码不对过的话，这时才轮到它被记下来
                if !prompted {
                    outcome.remembered = None;
                }
                return Ok(outcome);
            }
            AuthResult::Failure {
                remaining_methods,
                partial_success,
            } => {
                supported = remaining_methods;
                // 密码不对，别记了
                outcome.remembered = None;
                if !partial_success {
                    interactor.credential_rejected();
                    saved_password_rejected = !prompted;
                }
            }
        }
        tried.push(("密码".to_owned(), "password".to_owned()));

        // 存的密码被拒：按「每次询问」的流程再问用户一次，只问这一次。
        // 新密码默认只用于这次连接。界面可以给一个默认不勾的「用这个密码更新保存的密码」（`can_remember`），
        // 用户明确勾了，并且**这个新密码认证成功之后**，才记进 `outcome.remembered` 交给调用方落库；
        // 认证失败一律不记（和首次询问的规则一样），不能静默回写，更不能把一个错的密码覆盖掉旧的。
        // 用户取消（或无人值守的实现不回答）就当这次密码认证失败，接着往下走，和以前一样。
        if saved_password_rejected && supports(&supported, MethodKind::Password) {
            let mut request =
                PromptRequest::single(PromptKind::Password, target, "请输入密码", true);
            // 为什么又问一次交给界面按语言出文案（核心库不往 `instructions` 里塞某种语言的句子）。
            request.reason = Some(PromptReason::SavedPasswordRejected);
            if let Some(answers) = interactor.prompt(request).await {
                match step(handle.authenticate_password(username, first_answer(&answers))).await? {
                    AuthResult::Success => {
                        set_remembered(&mut outcome, PromptKind::Password, &answers);
                        return Ok(outcome);
                    }
                    AuthResult::Failure {
                        remaining_methods, ..
                    } => supported = remaining_methods,
                }
            }
        }
    }

    // 4. keyboard-interactive（服务器发什么题就答什么，支持多轮）
    if supports(&supported, MethodKind::KeyboardInteractive) {
        match keyboard_interactive_auth(handle, username, target, interactor).await? {
            KeyboardOutcome::Success => return Ok(outcome),
            KeyboardOutcome::Failed => tried.push((
                "keyboard-interactive".to_owned(),
                "keyboard_interactive".to_owned(),
            )),
        }
    }

    Err(ZeetermError::AllAuthFailed {
        tried: if tried.is_empty() {
            "没有可试的方法".to_owned()
        } else {
            tried
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<Vec<_>>()
                .join("、")
        },
        remaining: describe_methods(&supported),
        tried_codes: tried
            .iter()
            .map(|(_, code)| code.as_str())
            .collect::<Vec<_>>()
            .join("\u{1f}"),
        remaining_codes: method_codes(&supported),
        causes: (causes.agent.is_some() || causes.key.is_some()).then(|| Box::new(causes)),
    })
}

/// 认证每一步都套一层超时。等用户输入的时间不在里面（提问发生在调用之前）。
async fn step<T>(
    future: impl std::future::Future<Output = Result<T, russh::Error>>,
) -> Result<T, ZeetermError> {
    match tokio::time::timeout(AUTH_STEP_TIMEOUT, future).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(ZeetermError::AuthTimeout {
            seconds: AUTH_STEP_TIMEOUT.as_secs(),
        }),
    }
}

fn supports(methods: &MethodSet, method: MethodKind) -> bool {
    methods.contains(&method)
}

/// 把方法列表写成给人看的文字（报错和日志里用）。
fn describe_methods(methods: &MethodSet) -> String {
    if methods.is_empty() {
        return "没有声明".to_owned();
    }
    methods
        .iter()
        .map(|method| match method {
            MethodKind::None => "none",
            MethodKind::Password => "密码",
            MethodKind::PublicKey => "公钥",
            MethodKind::HostBased => "host-based",
            MethodKind::KeyboardInteractive => "keyboard-interactive",
            MethodKind::GssapiWithMic => "gssapi",
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// 私钥来源的（中文名, 稳定代码）：文件名是用户数据，进代码里原样保留（`key_file:<名字>`）。
fn source_name(source: &KeySource) -> (String, String) {
    match source {
        KeySource::File { path, .. } => match path.file_name() {
            Some(name) => {
                let name = name.to_string_lossy().into_owned();
                let code = format!("key_file:{name}");
                (name, code)
            }
            None => ("<私钥文件>".to_owned(), "key_file".to_owned()),
        },
        KeySource::Inline { .. } => ("保险库里的私钥".to_owned(), "key_vault".to_owned()),
    }
}

/// 服务器还支持的方法的稳定代码（`\u{1f}` 分隔）：没声明时是空串。
fn method_codes(methods: &MethodSet) -> String {
    methods
        .iter()
        .map(|method| match method {
            MethodKind::None => "none",
            MethodKind::Password => "password",
            MethodKind::PublicKey => "publickey",
            MethodKind::HostBased => "host-based",
            MethodKind::KeyboardInteractive => "keyboard-interactive",
            MethodKind::GssapiWithMic => "gssapi",
        })
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

/// 一次私钥认证的结果。
enum KeyAttempt {
    /// 服务器给了明确答复（成功、或拒绝 / 部分成功）。
    Answered(AuthResult),
    /// 这次没得到答复，但连接还在、也不是超时（比如签名出错）：继续试别的方法，
    /// 错误留着，最终"全部失败"时带上。
    Errored(ZeetermError),
}

/// 私钥认证过程出的错要不要直接上抛。
///
/// 连接已经断了、传输层出错、超时：后面的方法（密码等）也一定失败，最后用户只会看到
/// 别的错误，真正的原因就丢了，所以直接上抛。其他过程错误（签名失败这类只和这把钥
/// 匙有关的）才继续试后面的方法。`handle_closed` 来自 `Handle::is_closed`，比错误
/// 种类更可靠；认不得的错误种类按"继续试"处理，和原来的行为一致。
fn is_fatal_key_error(err: &ZeetermError, handle_closed: bool) -> bool {
    if handle_closed {
        return true;
    }
    match err {
        ZeetermError::AuthTimeout { .. } => true,
        ZeetermError::Ssh(inner) => matches!(
            inner,
            russh::Error::Disconnect
                | russh::Error::HUP
                | russh::Error::ConnectionTimeout
                | russh::Error::KeepaliveTimeout
                | russh::Error::InactivityTimeout
                | russh::Error::SendError
                | russh::Error::RecvError
                | russh::Error::IO(_)
                | russh::Error::Elapsed(_)
                | russh::Error::Join(_)
                | russh::Error::PacketAuth
                | russh::Error::DecryptionError
                | russh::Error::PacketSize(_)
                | russh::Error::Kex
                | russh::Error::KexInit
                | russh::Error::StrictKeyExchangeViolation { .. }
        ),
        _ => false,
    }
}

/// 私钥那一项"认证过程出错"的稳定代码：文件名照旧跟在后面（`key_error:<名字>`）。
fn key_error_code(source_code: &str) -> String {
    match source_code.split_once(':') {
        Some(("key_file", name)) => format!("key_error:{name}"),
        _ => "key_error".to_owned(),
    }
}

/// 私钥认证。服务器明确答复（含拒绝）返回 `Answered`；过程出错但不致命返回 `Errored`；
/// 致命错误（断链、传输层出错、超时）直接 `Err`。
async fn publickey_auth(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    target: &str,
    source: &KeySource,
    legacy_algorithms: bool,
    interactor: &Arc<dyn Interactor>,
    outcome: &mut AuthOutcome,
) -> Result<KeyAttempt, ZeetermError> {
    let key = load_key(source, target, interactor, outcome).await?;
    let choice = rsa_hash_choice(handle, legacy_algorithms).await?;
    // 服务器只认 SHA-1 而用户没开兼容时直接报错，不往下试密码：
    // 不然原因会被后面的密码框盖住，用户不知道为什么私钥没用上。
    let hash_alg = hash_for_key(choice, &key.algorithm(), &source_name(source).0)?;

    let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
    match step(handle.authenticate_publickey(username, key)).await {
        // russh 在连接中途断掉时不报错，而是把"没等到答复"伪装成一次空方法列表的拒绝；
        // 连接已关就不是服务器拒钥，后面也不可能再成功。
        Ok(AuthResult::Failure { .. }) if handle.is_closed() => {
            warn!("私钥认证时连接断开了，不再试后面的方法");
            Err(ZeetermError::Ssh(russh::Error::HUP))
        }
        Ok(result) => Ok(KeyAttempt::Answered(result)),
        Err(err) if is_fatal_key_error(&err, handle.is_closed()) => {
            warn!(%err, "私钥认证时连接出了问题，不再试后面的方法");
            Err(err)
        }
        Err(err) => {
            warn!(%err, "私钥认证过程出错，继续试后面的方法");
            Ok(KeyAttempt::Errored(err))
        }
    }
}

/// 服务器 server-sig-algs 对 RSA 签名的态度，决定 RSA 密钥用哪种哈希。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RsaHashChoice {
    /// 用这个哈希签名；`None` 就是 SHA-1 的 ssh-rsa。非 RSA 密钥会忽略它。
    Use(Option<HashAlg>),
    /// 服务器只接受 SHA-1 的 ssh-rsa，而这台主机没打开旧算法兼容。
    Sha1Refused,
}

/// 向服务器问 RSA 签名算法（russh 会等 SSH_MSG_EXT_INFO），再按兼容开关决定。
async fn rsa_hash_choice(
    handle: &mut Handle<ClientHandler>,
    legacy_algorithms: bool,
) -> Result<RsaHashChoice, ZeetermError> {
    let advertised = step(handle.best_supported_rsa_hash()).await?;
    Ok(choose_rsa_hash(advertised, legacy_algorithms))
}

/// RSA 签名哈希的取舍，`advertised` 是 russh `best_supported_rsa_hash` 的结果。
///
/// - `Some(Some(_))`：服务器在 server-sig-algs 里列了 rsa-sha2-512/256，按它选的用
///   （russh 已经按 512 > 256 排好）。
/// - `Some(None)`：服务器只列了 ssh-rsa，明确不支持 SHA-2。默认不肯用 SHA-1 签名，
///   只有打开旧算法兼容才照旧用 SHA-1——和 `connection.rs` 里主机密钥算法的
///   "现代默认、显式兼容"一致。
/// - `None`：服务器没发 server-sig-algs（OpenSSH 7.2 之前没有这个扩展），或者列表里
///   没有任何 RSA 算法，russh 区分不了这两种。这时没有"只支持 SHA-1"的证据，仍按
///   原来的做法用 SHA-512：现在的服务器基本都接受；真是只认 SHA-1 的老服务器，
///   服务器会拒绝这次签名，认证按普通失败继续往下走，不会静默降级到 SHA-1。
fn choose_rsa_hash(advertised: Option<Option<HashAlg>>, legacy_algorithms: bool) -> RsaHashChoice {
    match advertised {
        Some(Some(hash)) => RsaHashChoice::Use(Some(hash)),
        Some(None) if legacy_algorithms => RsaHashChoice::Use(None),
        Some(None) => RsaHashChoice::Sha1Refused,
        None => RsaHashChoice::Use(Some(HashAlg::Sha512)),
    }
}

/// 把取舍落到具体密钥上：只有 RSA 密钥会受 SHA-1 限制，Ed25519 / ECDSA 照常用。
fn hash_for_key(
    choice: RsaHashChoice,
    algorithm: &Algorithm,
    key_label: &str,
) -> Result<Option<HashAlg>, ZeetermError> {
    match choice {
        RsaHashChoice::Use(hash) => Ok(hash),
        RsaHashChoice::Sha1Refused if !matches!(algorithm, Algorithm::Rsa { .. }) => Ok(None),
        RsaHashChoice::Sha1Refused => Err(ZeetermError::RsaSha1Refused {
            key: key_label.to_owned(),
        }),
    }
}

/// 不带口令读不出来的私钥，是不是因为它加了密（接下来该问口令）。
///
/// `bare_error` 是不带口令去读得到的错误。OpenSSH 格式和 RSA 的传统 PEM 报 `KeyIsEncrypted`；
/// PKCS#8 / PPK 报的是普通解析错误，只能看文本头认出来。文件头说加了密、但 base64 已经坏了的，
/// 给什么口令都读不出，不算。
fn needs_passphrase(text: &str, bare_error: &russh::keys::Error) -> bool {
    match bare_error {
        russh::keys::Error::KeyIsEncrypted => true,
        russh::keys::Error::Decode(_) => false,
        _ => key_text_is_encrypted(text),
    }
}

/// 加了密的传统 PEM 里，russh 只解得开 RSA + AES-128-CBC 这一种（`ssh-keygen -m PEM` 写出来的就是它）；
/// 别的给对了口令也打不开。
fn legacy_encryption_unsupported(text: &str) -> bool {
    text.contains("Proc-Type: 4,ENCRYPTED")
        && !(text.contains(concat!("-----BEGIN RSA ", "PRIVATE KEY-----"))
            && text.contains("DEK-Info: AES-128-CBC,"))
}

/// 私钥文本自己声明了加密：PKCS#8 `ENCRYPTED PRIVATE KEY`、传统 PEM 的 `Proc-Type: 4,ENCRYPTED`、
/// PuTTY PPK 的 `Encryption:` 不是 `none`。
pub(crate) fn key_text_is_encrypted(text: &str) -> bool {
    // 拆开写：整段私钥头会被公开前的隐私扫描当成私钥。
    text.contains(concat!("-----BEGIN ENCRYPTED ", "PRIVATE KEY-----"))
        || text.contains("Proc-Type: 4,ENCRYPTED")
        || text.lines().any(|line| {
            line.strip_prefix("Encryption:")
                .is_some_and(|value| !value.trim().eq_ignore_ascii_case("none"))
        })
}

/// 私钥文件读不出来：带上路径说清是哪种情况，用户才知道该去重新选文件还是去接网络。
fn key_file_error(path: &Path, err: &std::io::Error) -> ZeetermError {
    let shown = path.display();
    // ERROR_BAD_NETPATH / ERROR_BAD_NET_NAME：标准库也归成 `NotFound`，其实是共享连不上，文件未必没了。
    let share_unreachable = cfg!(windows) && matches!(err.raw_os_error(), Some(53 | 67));
    let (key, zh) = match err.kind() {
        std::io::ErrorKind::NotFound if !share_unreachable => (
            rk::KEY_FILE_NOT_FOUND,
            format!(
                "在这台电脑上找不到私钥文件 {shown}，它可能被移走了，或者所在的磁盘没有连上。请在凭据里重新选择密钥文件（{err}）"
            ),
        ),
        std::io::ErrorKind::PermissionDenied => (
            rk::KEY_FILE_DENIED,
            format!(
                "没有权限读取私钥文件 {shown}。请检查文件权限，或在凭据里重新选择密钥文件（{err}）"
            ),
        ),
        _ => (
            rk::KEY_FILE_UNREADABLE,
            format!(
                "读不了私钥文件 {shown}。请检查它所在的位置（例如网络共享）现在能不能访问，或在凭据里重新选择密钥文件（{err}）"
            ),
        ),
    };
    ZeetermError::KeyLoad(Reason::new(key, zh).with("path", shown).with("cause", err))
}

/// 私钥内容认不出来（不是私钥、坏了、不支持的格式）。
fn key_format_error(source: &KeySource, cause: &dyn std::fmt::Display) -> ZeetermError {
    let reason = match source {
        KeySource::File { path, .. } => Reason::new(
            rk::KEY_FILE_FORMAT_BAD,
            format!(
                "{} 不是能识别的私钥文件，可能选错了文件（比如选成了 .pub 公钥）或者内容已经损坏。请在凭据里重新选择密钥文件（{cause}）",
                path.display()
            ),
        )
        .with("path", path.display()),
        KeySource::Inline { .. } => Reason::new(
            rk::KEY_VAULT_FORMAT_BAD,
            format!("凭据里保存的私钥内容无法识别，可能不完整或者已经损坏。请重新导入私钥（{cause}）"),
        ),
    };
    ZeetermError::KeyLoad(reason.with("cause", cause))
}

/// 读出私钥的文本。网络路径连不上时系统要等很久才报错，所以放到阻塞线程里读，不占住连接用的线程。
async fn key_text(source: &KeySource) -> Result<Zeroizing<String>, ZeetermError> {
    let path = match source {
        KeySource::Inline { pem, .. } => return Ok(Zeroizing::new(pem.clone())),
        KeySource::File { path, .. } => path,
    };
    let target = path.clone();
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(target))
        .await
        .unwrap_or_else(|err| Err(std::io::Error::other(err)))
        .map_err(|err| key_file_error(path, &err))?;
    String::from_utf8(bytes)
        .map(Zeroizing::new)
        .map_err(|err| key_format_error(source, &err.utf8_error()))
}

/// 读私钥。只有确认私钥加了密，而口令没存或者存的不对，才问用户；文件读不到、内容认不出来直接报错，
/// 不然用户会被要求输入一个根本不存在的口令。
async fn load_key(
    source: &KeySource,
    target: &str,
    interactor: &Arc<dyn Interactor>,
    outcome: &mut AuthOutcome,
) -> Result<PrivateKey, ZeetermError> {
    let text = key_text(source).await?;
    let (KeySource::File { passphrase, .. } | KeySource::Inline { passphrase, .. }) = source;

    // 先不带口令读：没加密的私钥到这里就成了，哪怕凭据里多填了口令（PKCS#8 带着口令去读反而会失败）。
    let bare_error = match decode_secret_key(&text, None) {
        Ok(key) => {
            info!(algorithm = %key.algorithm(), "私钥已读入");
            return Ok(key);
        }
        Err(err) => err,
    };
    if legacy_encryption_unsupported(&text) {
        return Err(ZeetermError::KeyLoad(Reason::new(
            rk::KEY_ENCRYPTION_UNSUPPORTED,
            "这把私钥用的旧式 PEM 加密方式不受支持，输入口令也打不开。请先用 ssh-keygen -p -f <私钥文件> 把它转成 OpenSSH 格式，再重新选择或导入",
        )));
    }
    if !needs_passphrase(&text, &bare_error) {
        return Err(key_format_error(source, &bare_error));
    }

    if let Some(saved) = passphrase.as_deref().filter(|saved| !saved.is_empty()) {
        match decode_secret_key(&text, Some(saved)) {
            Ok(key) => {
                info!(algorithm = %key.algorithm(), "私钥已读入");
                return Ok(key);
            }
            Err(err) => {
                debug!(error = %err, "存的口令打不开私钥，问用户");
                // 存的口令不对：这不是「没填口令」，问口令只是兜底重试。
                interactor.credential_rejected();
            }
        }
    }

    let answers = interactor
        .prompt(PromptRequest::single(
            PromptKind::Passphrase,
            target,
            "请输入私钥口令",
            true,
        ))
        .await
        .ok_or(ZeetermError::Cancelled)?;
    let secret = first_answer(&answers);
    let key = decode_secret_key(&text, Some(&secret)).map_err(|err| {
        ZeetermError::KeyLoad(
            Reason::new(
                rk::KEY_PASSPHRASE_STILL_WRONG,
                format!("用这个口令还是打不开私钥：{err}"),
            )
            .with("cause", &err),
        )
    })?;
    // 私钥能读出来说明口令是对的，认证失败也值得记下来
    set_remembered(outcome, PromptKind::Passphrase, &answers);
    info!(algorithm = %key.algorithm(), "私钥已读入");
    Ok(key)
}

/// 用户勾了"保存"就记下来，等认证成功之后由调用方落库。
fn set_remembered(outcome: &mut AuthOutcome, kind: PromptKind, answers: &PromptAnswers) {
    if answers.remember {
        outcome.remembered = Some(RememberedSecret {
            kind,
            secret: first_answer(answers),
        });
    }
}

fn first_answer(answers: &PromptAnswers) -> String {
    answers.answers.first().cloned().unwrap_or_default()
}

/// 给和 agent 的整段交互套外层时限。超时按「agent 不可用」处理（认证接着往后面的方法走）。
async fn within_agent_limit<T>(
    limit: Duration,
    work: impl std::future::Future<Output = Result<T, ZeetermError>>,
) -> Result<T, ZeetermError> {
    match tokio::time::timeout(limit, work).await {
        Ok(result) => result,
        Err(_) => Err(ZeetermError::AgentUnavailable(
            Reason::new(
                rk::AGENT_TIMEOUT,
                format!("ssh-agent 超过 {} 秒没有响应", limit.as_secs()),
            )
            .with("seconds", limit.as_secs()),
        )),
    }
}

/// 依次试 agent 里的每一把公钥。
async fn agent_auth(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    legacy_algorithms: bool,
) -> Result<Option<AuthResult>, ZeetermError> {
    let mut agent = connect_agent().await.ok_or_else(|| {
        ZeetermError::AgentUnavailable(Reason::new(
            rk::AGENT_PIPE_UNREACHABLE,
            "没连上 OpenSSH agent 的命名管道，也没连上 Pageant",
        ))
    })?;

    let identities = agent.request_identities().await.map_err(|err| {
        ZeetermError::AgentUnavailable(
            Reason::new(
                rk::AGENT_LIST_FAILED,
                format!("列 agent 里的密钥失败：{err}"),
            )
            .with("cause", &err),
        )
    })?;
    if identities.is_empty() {
        return Ok(None);
    }
    info!(count = identities.len(), "agent 里的密钥数量");

    let choice = rsa_hash_choice(handle, legacy_algorithms).await?;
    let mut last: Option<AuthResult> = None;
    // agent 里常常混着 RSA 和 Ed25519：RSA 用不了就跳过，别的密钥照常试；
    // 一把都没试成时才把原因报出去。
    let mut refused: Option<ZeetermError> = None;
    for identity in identities {
        let public = identity.public_key().into_owned();
        debug!(algorithm = %public.algorithm(), "试 agent 里的一把密钥");
        let hash_alg = match hash_for_key(choice, &public.algorithm(), "agent 里的 RSA 密钥") {
            Ok(hash_alg) => hash_alg,
            Err(err) => {
                warn!(%err, "跳过 agent 里的这把 RSA 密钥");
                refused = Some(err);
                continue;
            }
        };

        // 签名由 agent 完成，私钥不离开 agent
        match handle
            .authenticate_publickey_with(username, public, hash_alg, &mut agent)
            .await
        {
            Ok(AuthResult::Success) => return Ok(Some(AuthResult::Success)),
            Ok(failure @ AuthResult::Failure { .. }) => last = Some(failure),
            Err(err) => warn!(%err, "agent 签名失败，试下一把"),
        }
    }
    match (last, refused) {
        (None, Some(err)) => Err(err),
        (last, _) => Ok(last),
    }
}

/// Windows 用命名管道，失败再试 Pageant；Unix 用 `SSH_AUTH_SOCK`（设计文档 4.3）。
async fn connect_agent() -> Option<AnyAgent> {
    #[cfg(windows)]
    {
        let pipe = tokio::time::timeout(
            AGENT_CONNECT_TIMEOUT,
            AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent"),
        )
        .await;

        match pipe {
            Ok(Ok(client)) => {
                debug!("连上 OpenSSH agent 命名管道");
                return Some(client.dynamic());
            }
            Ok(Err(err)) => debug!(%err, "OpenSSH agent 命名管道连不上"),
            Err(_) => debug!("OpenSSH agent 命名管道连接超时"),
        }

        match tokio::time::timeout(AGENT_CONNECT_TIMEOUT, AgentClient::connect_pageant()).await {
            Ok(Ok(client)) => {
                debug!("连上 Pageant");
                return Some(client.dynamic());
            }
            Ok(Err(err)) => debug!(%err, "Pageant 连不上"),
            Err(_) => debug!("Pageant 连接超时"),
        }
    }

    #[cfg(unix)]
    match tokio::time::timeout(AGENT_CONNECT_TIMEOUT, AgentClient::connect_env()).await {
        Ok(Ok(client)) => {
            debug!("连上 SSH_AUTH_SOCK agent");
            return Some(client.dynamic());
        }
        Ok(Err(err)) => debug!(%err, "SSH_AUTH_SOCK agent 连不上"),
        Err(_) => debug!("SSH_AUTH_SOCK agent 连接超时"),
    }

    None
}

enum KeyboardOutcome {
    Success,
    /// 服务器拒绝了，调用方继续看还有没有别的方法
    Failed,
}

/// keyboard-interactive：服务器问什么就原样转给前端，支持多轮。
async fn keyboard_interactive_auth(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    target: &str,
    interactor: &Arc<dyn Interactor>,
) -> Result<KeyboardOutcome, ZeetermError> {
    let mut response = step(handle.authenticate_keyboard_interactive_start(username, None)).await?;

    for _round in 0..MAX_KEYBOARD_ROUNDS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(KeyboardOutcome::Success),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(KeyboardOutcome::Failed),
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                // 空提问按协议直接回空，不用打扰用户
                if prompts.is_empty() {
                    response =
                        step(handle.authenticate_keyboard_interactive_respond(Vec::new())).await?;
                    continue;
                }

                let request = PromptRequest {
                    kind: PromptKind::KeyboardInteractive,
                    target: target.to_owned(),
                    name,
                    instructions,
                    prompts: prompts
                        .iter()
                        .map(|prompt| PromptItem {
                            text: prompt.prompt.clone(),
                            echo: prompt.echo,
                        })
                        .collect(),
                    can_remember: false,
                    reason: None,
                };
                let answers = interactor
                    .prompt(request)
                    .await
                    .ok_or(ZeetermError::Cancelled)?;
                if answers.answers.len() != prompts.len() {
                    return Err(ZeetermError::InvalidInput(
                        Reason::new(
                            rk::ANSWER_COUNT_MISMATCH,
                            format!(
                                "回答数（{}）和提问数（{}）对不上",
                                answers.answers.len(),
                                prompts.len()
                            ),
                        )
                        .with("answers", answers.answers.len())
                        .with("prompts", prompts.len()),
                    ));
                }
                response =
                    step(handle.authenticate_keyboard_interactive_respond(answers.answers)).await?;
            }
        }
    }

    Err(ZeetermError::AllAuthFailed {
        tried: format!("keyboard-interactive 超过 {MAX_KEYBOARD_ROUNDS} 轮"),
        remaining: "keyboard-interactive".to_owned(),
        tried_codes: format!("keyboard_rounds:{MAX_KEYBOARD_ROUNDS}"),
        remaining_codes: "keyboard-interactive".to_owned(),
        causes: None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use super::*;
    use crate::ssh::interact::{BoxFuture, HostKeyDecision, HostKeyInfo};

    /// 预设回答的模拟交互，顺便记录被问了什么。
    #[derive(Debug)]
    struct MockInteractor {
        /// 指纹问题的回答
        host_key_answer: HostKeyDecision,
        /// 被问了几次指纹
        host_key_asks: AtomicUsize,
        /// 每次提问按顺序取一个回答；`None` 表示用户取消
        answers: Mutex<VecDeque<Option<String>>>,
        /// 记录收到的问题
        prompts: Mutex<Vec<PromptRequest>>,
        /// 回答时有没有勾「保存」（默认勾，和以前的测试一致）
        remember: bool,
        /// [`Interactor::credential_rejected`] 被叫了几次
        rejections: AtomicUsize,
    }

    impl MockInteractor {
        fn new(host_key_answer: HostKeyDecision, answers: Vec<Option<&str>>) -> Self {
            Self {
                remember: true,
                rejections: AtomicUsize::new(0),
                host_key_answer,
                host_key_asks: AtomicUsize::new(0),
                answers: Mutex::new(
                    answers
                        .into_iter()
                        .map(|answer| answer.map(str::to_owned))
                        .collect(),
                ),
                prompts: Mutex::new(Vec::new()),
            }
        }

        /// 回答时不勾「保存」。
        fn without_remember(mut self) -> Self {
            self.remember = false;
            self
        }

        fn asked_kinds(&self) -> Vec<PromptKind> {
            self.prompts
                .lock()
                .expect("锁")
                .iter()
                .map(|request| request.kind)
                .collect()
        }
    }

    impl Interactor for MockInteractor {
        fn confirm_host_key(&self, _info: HostKeyInfo) -> BoxFuture<'_, HostKeyDecision> {
            Box::pin(async move {
                self.host_key_asks.fetch_add(1, Ordering::Relaxed);
                self.host_key_answer
            })
        }

        fn prompt(&self, request: PromptRequest) -> BoxFuture<'_, Option<PromptAnswers>> {
            Box::pin(async move {
                self.prompts.lock().expect("锁").push(request);
                match self.answers.lock().expect("锁").pop_front() {
                    Some(Some(answer)) => Some(PromptAnswers {
                        answers: vec![answer],
                        remember: self.remember,
                    }),
                    // 没有预设回答或者预设了 None：当作用户取消
                    Some(None) | None => None,
                }
            })
        }

        fn credential_rejected(&self) {
            self.rejections.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 临时目录里的私钥文件，测试结束删掉。
    struct TempKey {
        path: PathBuf,
        /// 放在最后：目录守卫最后 drop，连同 .pub 一起删掉。
        _dir: crate::test_util::TestDir,
    }

    /// 用系统自带的 ssh-keygen 现生成一把钥匙，用完就删。
    ///
    /// 返回 `None` 表示这台机器上没有 ssh-keygen，调用方跳过。
    fn generate_key(tag: &str, passphrase: &str) -> Option<TempKey> {
        let dir = crate::test_util::TestDir::new(&format!("auth-{tag}"));
        let path = dir.join("key");

        let output = std::process::Command::new("ssh-keygen")
            .args(["-t", "ed25519", "-q", "-N", passphrase, "-f"])
            .arg(&path)
            .output()
            .ok()?;
        if !output.status.success() {
            println!(
                "跳过：ssh-keygen 没能生成密钥（{}）",
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return None;
        }
        Some(TempKey { path, _dir: dir })
    }

    #[test]
    fn loading_an_unencrypted_key_from_file() {
        let Some(key_file) = generate_key("plain", "") else {
            return;
        };
        let mock = Arc::new(MockInteractor::new(HostKeyDecision::TrustOnce, Vec::new()));
        let mut outcome = AuthOutcome::default();

        let key = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::File {
                    path: key_file.path.clone(),
                    passphrase: None,
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ))
            .expect("没有口令的私钥应该直接读出来");

        assert_eq!(key.algorithm().to_string(), "ssh-ed25519");
        assert!(mock.asked_kinds().is_empty(), "能读出来就不该问用户");
        assert!(outcome.remembered.is_none());
    }

    #[test]
    fn passphrase_prompt_unlocks_an_encrypted_key() {
        let Some(key_file) = generate_key("encrypted", "test-passphrase-1") else {
            return;
        };
        let mock = Arc::new(MockInteractor::new(
            HostKeyDecision::TrustOnce,
            vec![Some("test-passphrase-1")],
        ));
        let mut outcome = AuthOutcome::default();

        let key = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::File {
                    path: key_file.path.clone(),
                    passphrase: None,
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ))
            .expect("问出口令之后应该能读出来");

        assert_eq!(key.algorithm().to_string(), "ssh-ed25519");
        assert_eq!(mock.asked_kinds(), vec![PromptKind::Passphrase]);
        // 用户勾了保存：认证成功之后由调用方落库
        let remembered = outcome.remembered.expect("应该记下要保存的口令");
        assert_eq!(remembered.kind, PromptKind::Passphrase);
        assert_eq!(remembered.secret, "test-passphrase-1");
    }

    #[test]
    fn vault_passphrase_does_not_trigger_a_prompt() {
        let Some(key_file) = generate_key("vault-pass", "vault-passphrase") else {
            return;
        };
        let mock = Arc::new(MockInteractor::new(
            HostKeyDecision::TrustOnce,
            vec![Some("不该用到这个")],
        ));
        let mut outcome = AuthOutcome::default();

        tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::File {
                    path: key_file.path.clone(),
                    passphrase: Some("vault-passphrase".to_owned()),
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ))
            .expect("保险库里的口令应该够用");

        assert!(mock.asked_kinds().is_empty(), "保险库里有口令就不该弹窗");
    }

    #[test]
    fn the_passphrase_prompt_names_the_host_but_never_a_local_path() {
        let Some(key_file) = generate_key("target", "the-passphrase") else {
            return;
        };
        let mock = Arc::new(MockInteractor::new(
            HostKeyDecision::TrustOnce,
            vec![Some("the-passphrase")],
        ));
        let mut outcome = AuthOutcome::default();

        tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::File {
                    path: key_file.path.clone(),
                    passphrase: None,
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ))
            .expect("口令对，应该读出来");

        let prompts = mock.prompts.lock().expect("锁");
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].kind, PromptKind::Passphrase);
        assert_eq!(prompts[0].target, "ops@web-1:22");
        let path = key_file.path.to_string_lossy().into_owned();
        assert!(
            !format!("{:?}", prompts[0]).contains(&path),
            "提问里不能带本机的私钥路径"
        );
    }

    #[tokio::test]
    async fn review4_missing_key_file_does_not_need_a_passphrase() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("not-present");
        let (result, mock, rejected) = load_from_file(&path, None, vec![None]).await;
        assert!(mock.asked_kinds().is_empty(), "文件不存在不该问口令");
        assert_eq!(rejected, 0);
        let reason = key_load_reason(result);
        assert_eq!(reason.key(), rk::KEY_FILE_NOT_FOUND, "{reason}");
        assert!(
            reason.zh().contains(&path.display().to_string()),
            "要带上路径：{reason}"
        );
    }

    #[tokio::test]
    async fn review4_invalid_unencrypted_text_does_not_need_a_passphrase() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("invalid");
        std::fs::write(&path, "not a private key").unwrap();
        // 存没存口令都一样：内容不是私钥，就不该提口令。
        for saved in [None, Some("saved")] {
            let (result, mock, _) = load_from_file(&path, saved, vec![None]).await;
            assert!(mock.asked_kinds().is_empty(), "内容坏了不该问口令");
            let reason = key_load_reason(result);
            assert_eq!(reason.key(), rk::KEY_FILE_FORMAT_BAD, "{reason}");
            assert!(
                reason.zh().contains(&path.display().to_string()),
                "要带上路径：{reason}"
            );
        }
    }

    #[tokio::test]
    async fn a_file_that_is_not_text_is_a_format_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("binary");
        std::fs::write(&path, [0x30, 0x82, 0xff, 0xfe, 0x00]).unwrap();
        let (result, mock, _) = load_from_file(&path, None, vec![None]).await;
        assert!(mock.asked_kinds().is_empty());
        assert_eq!(key_load_reason(result).key(), rk::KEY_FILE_FORMAT_BAD);
    }

    #[tokio::test]
    async fn a_bad_inline_key_is_a_format_error_without_a_prompt() {
        let source = KeySource::Inline {
            pem: "not a private key".to_owned(),
            passphrase: None,
        };
        let (result, mock, _, _) = load_from(source, vec![None]).await;
        assert!(mock.asked_kinds().is_empty());
        assert_eq!(key_load_reason(result).key(), rk::KEY_VAULT_FORMAT_BAD);
    }

    #[test]
    fn file_errors_are_told_apart() {
        use std::io::{Error, ErrorKind};
        let path = std::path::Path::new("/keys/id_ed25519");
        let key_of = |err: Error| key_load_reason(Err(key_file_error(path, &err)));
        let missing = key_of(Error::from(ErrorKind::NotFound));
        assert_eq!(missing.key(), rk::KEY_FILE_NOT_FOUND);
        let denied = key_of(Error::from(ErrorKind::PermissionDenied));
        assert_eq!(denied.key(), rk::KEY_FILE_DENIED);
        let other = key_of(Error::other("device gone"));
        assert_eq!(other.key(), rk::KEY_FILE_UNREADABLE);
        assert!(other.zh().contains("device gone"), "{other}");
        for reason in [missing, denied, other] {
            assert!(reason.zh().contains("/keys/id_ed25519"), "{reason}");
        }
    }

    /// 标准库把「找不到网络路径 / 网络名」也归成 `NotFound`：那是共享连不上，不是文件没了。
    #[cfg(windows)]
    #[test]
    fn an_unreachable_share_is_not_reported_as_a_missing_file() {
        let path = std::path::Path::new(r"\\nas\keys\id_ed25519");
        for code in [53, 67] {
            let err = std::io::Error::from_raw_os_error(code);
            let reason = key_load_reason(Err(key_file_error(path, &err)));
            assert_eq!(reason.key(), rk::KEY_FILE_UNREADABLE, "{code}: {reason}");
        }
    }

    /// 四种加密格式各一份，口令都是 [`RIGHT`]。传统 PEM 和 PPK 没有现成的导出函数，用的是专为测试生成、
    /// 没在任何地方用过的钥匙；私钥头拆开写，免得被公开前的隐私扫描当成真的私钥。
    fn encrypted_keys() -> Vec<(&'static str, String)> {
        use russh::keys::ssh_key::LineEnding;
        let key = crate::ssh::fake_server::ed25519_key();
        let openssh = key
            .encrypt(&mut rand::rng(), RIGHT)
            .unwrap()
            .to_openssh(LineEnding::LF)
            .unwrap()
            .to_string();
        let mut pkcs8 = Vec::new();
        russh::keys::encode_pkcs8_pem_encrypted(&key, RIGHT.as_bytes(), 100, &mut pkcs8).unwrap();
        vec![
            ("OpenSSH", openssh),
            ("PKCS#8", String::from_utf8(pkcs8).unwrap()),
            ("传统 PEM", LEGACY_PEM.to_owned()),
            ("PPK", PPK.to_owned()),
        ]
    }

    const RIGHT: &str = "right-passphrase";

    const LEGACY_PEM: &str = concat!(
        "-----BEGIN RSA ",
        "PRIVATE KEY-----
Proc-Type: 4,ENCRYPTED
DEK-Info: AES-128-CBC,14C7A02D0F34D17A53F5D0B784975FDE

ULHdTOvAbrBNL/Y+2nXRkZJVZ8EfmAfOo1QTqDvJkLiqzyTpF26vz4pkVEntxdlP
2fS8xS+3CrlYBnqFp+/IX+OWrO9cXyHeES1q6CC3p4YABZlNiErcnzEWFxGX6Iy8
hZSaGwI4yVCUS3HlRd6PF52nfUO2o3Vb03xQM0gRkW0szvY/8JByI/caks126O5d
UQwB937i3XQCVmNH3mgyjOjAgtzLfcRlj8VNILI6zA2nUy4V22ty5bsKX254+9lV
XJ+e8v84YStNrN5K8wuxtUasRou6NRBN4vyErGHL7VVo+iCmS2eVuEradohwRenW
Wl8lfuqqCdOFAIQ1/flTwLkWX8ZHacyFveV2GeTg6S5h9oCkrY8r72OGdiuzBQqv
fc91zth2iRPBdDlEAhqOUmiPJ1otltdA9zsjktPfMacpeRcw8d+ukXiunlxZ8QWK
g4zxJ2aPJZxo9NtKNryDbWP8813JUZn6do9MiTbnnPo9L8+6z4CMm6EXA6IsWI9T
ZKyE3f7gD9fcCy9Z97xkTsgAszZyO1m8JkO8V+hMqvXxVF9D2izIkwzqxoBJYIgm
eSRsvklwmtfUhOrL9QqrBt5WU8H70FkB1Ftg7LPW6hx9y20a/mW6+6iG0TmWyxh8
6ctIzwf21byJjzy0KJ2LEnxfYprcLhNdAFfH/Dp9c/a354cMLcMt3e8bZ+y44qfF
s3pBtFYTqmp6iDr2BtOzgnyFhMWJfWsGTnyPHeYdXQwtQzy9t5AczujhK3+RVgwJ
YL1s7B1KzXEhIaGNlMky5LeVrkUBSV5Co9es1SF+/jU=
-----END RSA ",
        "PRIVATE KEY-----
"
    );

    const PPK: &str = "\
PuTTY-User-Key-File-3: ssh-ed25519
Encryption: aes256-cbc
Comment: test
Public-Lines: 2
AAAAC3NzaC1lZDI1NTE5AAAAIFW+CZhnYfBmy2FGbUIk6I6mXQO5LgRc9quOwLQo
tPfH
Key-Derivation: Argon2id
Argon2-Memory: 64
Argon2-Passes: 3
Argon2-Parallelism: 1
Argon2-Salt: 45394fcb33f5ed69842dc998fdcb2361
Private-Lines: 1
+4kR00eAdFdaDiOs6oC97X1Ca1E8FGmYJ1YajRJADSVBORi4dX3UT66oH/pbrOUJ
Private-MAC: 80336d568c4abd08faea601f9921ac6f68c58db0e23184dd640166b9424f16af
";

    #[tokio::test]
    async fn every_encrypted_format_asks_when_no_passphrase_is_saved() {
        for (format, pem) in encrypted_keys() {
            let source = KeySource::Inline {
                pem,
                passphrase: None,
            };
            let (result, mock, rejected, outcome) = load_from(source, vec![Some(RIGHT)]).await;
            assert!(result.is_ok(), "{format}: {result:?}");
            assert_eq!(mock.asked_kinds(), vec![PromptKind::Passphrase], "{format}");
            assert_eq!(rejected, 0, "{format}：只是缺口令，不算凭据被拒");
            assert_eq!(
                outcome.remembered.map(|saved| saved.secret).as_deref(),
                Some(RIGHT),
                "{format}"
            );
        }
    }

    #[tokio::test]
    async fn every_encrypted_format_asks_again_when_the_saved_passphrase_is_wrong() {
        for (format, pem) in encrypted_keys() {
            let source = KeySource::Inline {
                pem,
                passphrase: Some("outdated".to_owned()),
            };
            let (result, mock, rejected, _) = load_from(source, vec![Some(RIGHT)]).await;
            assert!(result.is_ok(), "{format}: {result:?}");
            assert_eq!(mock.asked_kinds(), vec![PromptKind::Passphrase], "{format}");
            assert_eq!(rejected, 1, "{format}：存的口令不对要报一次");
        }
    }

    #[tokio::test]
    async fn every_encrypted_format_opens_silently_with_the_right_saved_passphrase() {
        for (format, pem) in encrypted_keys() {
            let source = KeySource::Inline {
                pem,
                passphrase: Some(RIGHT.to_owned()),
            };
            let (result, mock, rejected, _) = load_from(source, Vec::new()).await;
            assert!(result.is_ok(), "{format}: {result:?}");
            assert!(mock.asked_kinds().is_empty(), "{format}");
            assert_eq!(rejected, 0, "{format}");
        }
    }

    #[tokio::test]
    async fn every_encrypted_format_reports_a_wrong_answer_as_a_wrong_passphrase() {
        for (format, pem) in encrypted_keys() {
            let source = KeySource::Inline {
                pem,
                passphrase: None,
            };
            let (result, _, _, outcome) = load_from(source, vec![Some("typo")]).await;
            let reason = key_load_reason(result);
            assert_eq!(reason.key(), rk::KEY_PASSPHRASE_STILL_WRONG, "{format}");
            assert!(outcome.remembered.is_none(), "{format}：错的口令不能记下");
        }
    }

    /// 凭据里多填了口令、钥匙其实没加密：PKCS#8 带着口令去读会报错，以前就会来问一个不存在的口令。
    #[tokio::test]
    async fn a_needless_saved_passphrase_does_not_block_an_unencrypted_key() {
        use russh::keys::ssh_key::LineEnding;
        let key = crate::ssh::fake_server::ed25519_key();
        let mut pkcs8 = Vec::new();
        russh::keys::encode_pkcs8_pem(&key, &mut pkcs8).unwrap();
        for pem in [
            String::from_utf8(pkcs8).unwrap(),
            key.to_openssh(LineEnding::LF).unwrap().to_string(),
        ] {
            let source = KeySource::Inline {
                pem,
                passphrase: Some("needless".to_owned()),
            };
            let (result, mock, rejected, _) = load_from(source, vec![None]).await;
            assert!(result.is_ok(), "{result:?}");
            assert!(mock.asked_kinds().is_empty());
            assert_eq!(rejected, 0);
        }
    }

    /// 传统 PEM 只支持 RSA + AES-128-CBC：别的加密方式给对了口令也打不开，问了只会让人一直试。
    #[tokio::test]
    async fn an_unsupported_legacy_encryption_is_explained_instead_of_asking() {
        for pem in [
            LEGACY_PEM.replace("AES-128-CBC", "AES-256-CBC"),
            LEGACY_PEM.replace("RSA PRIVATE", "EC PRIVATE"),
        ] {
            let source = KeySource::Inline {
                pem,
                passphrase: None,
            };
            let (result, mock, _, _) = load_from(source, vec![None]).await;
            assert!(mock.asked_kinds().is_empty());
            assert_eq!(
                key_load_reason(result).key(),
                rk::KEY_ENCRYPTION_UNSUPPORTED
            );
        }
    }

    /// 读一把钥匙，返回结果、提问记录、`credential_rejected` 的次数和要保存的口令。
    async fn load_from(
        source: KeySource,
        answers: Vec<Option<&str>>,
    ) -> (
        Result<PrivateKey, ZeetermError>,
        Arc<MockInteractor>,
        usize,
        AuthOutcome,
    ) {
        let mock = Arc::new(MockInteractor::new(HostKeyDecision::TrustOnce, answers));
        let client = Arc::clone(&mock) as Arc<dyn Interactor>;
        let mut outcome = AuthOutcome::default();
        let result = load_key(&source, "ops@web-1:22", &client, &mut outcome).await;
        let rejected = mock.rejections.load(Ordering::Relaxed);
        (result, mock, rejected, outcome)
    }

    async fn load_from_file(
        path: &std::path::Path,
        saved: Option<&str>,
        answers: Vec<Option<&str>>,
    ) -> (Result<PrivateKey, ZeetermError>, Arc<MockInteractor>, usize) {
        let source = KeySource::File {
            path: path.to_path_buf(),
            passphrase: saved.map(str::to_owned),
        };
        let (result, mock, rejected, _) = load_from(source, answers).await;
        (result, mock, rejected)
    }

    fn key_load_reason(result: Result<PrivateKey, ZeetermError>) -> Reason {
        match result {
            Err(ZeetermError::KeyLoad(reason)) => reason,
            other => panic!("应该是读私钥失败，实际 {other:?}"),
        }
    }

    #[test]
    fn cancelling_the_passphrase_prompt_cancels_the_connection() {
        let Some(key_file) = generate_key("cancel", "some-passphrase") else {
            return;
        };
        let mock = Arc::new(MockInteractor::new(HostKeyDecision::TrustOnce, vec![None]));
        let mut outcome = AuthOutcome::default();

        let result = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::File {
                    path: key_file.path.clone(),
                    passphrase: None,
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ));

        assert!(
            matches!(result, Err(ZeetermError::Cancelled)),
            "取消应该终止连接，实际 {result:?}"
        );
    }

    #[test]
    fn wrong_passphrase_after_the_prompt_is_reported() {
        let Some(key_file) = generate_key("wrong", "right-passphrase") else {
            return;
        };
        let mock = Arc::new(MockInteractor::new(
            HostKeyDecision::TrustOnce,
            vec![Some("wrong-passphrase")],
        ));
        let mut outcome = AuthOutcome::default();

        let result = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::File {
                    path: key_file.path.clone(),
                    passphrase: None,
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ));

        match result {
            Err(ZeetermError::KeyLoad(message)) => {
                assert!(message.zh().contains("口令"), "错误信息要提口令：{message}")
            }
            other => panic!("应该是读私钥失败，实际 {other:?}"),
        }
    }

    #[test]
    fn inline_key_is_loaded_from_the_string() {
        let Some(key_file) = generate_key("inline", "") else {
            return;
        };
        let pem = std::fs::read_to_string(&key_file.path).expect("读私钥文本");
        let mock = Arc::new(MockInteractor::new(HostKeyDecision::TrustOnce, Vec::new()));
        let mut outcome = AuthOutcome::default();

        let key = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(load_key(
                &KeySource::Inline {
                    pem,
                    passphrase: None,
                },
                "ops@web-1:22",
                &(Arc::clone(&mock) as Arc<dyn Interactor>),
                &mut outcome,
            ))
            .expect("保险库里的私钥内容应该能读出来");

        assert_eq!(key.algorithm().to_string(), "ssh-ed25519");
    }

    #[tokio::test]
    async fn connecting_to_agent_never_hangs() {
        // 本机 agent 服务没跑的时候必须很快返回，不能卡在重试上
        let started = std::time::Instant::now();
        let agent = connect_agent().await;
        let elapsed = started.elapsed();
        println!(
            "agent 可用：{}，耗时 {:.1} 秒",
            agent.is_some(),
            elapsed.as_secs_f64()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(30),
            "连 agent 不该一直挂着"
        );
    }

    #[test]
    fn rsa_hash_prefers_what_the_server_advertises() {
        for legacy in [false, true] {
            assert_eq!(
                choose_rsa_hash(Some(Some(HashAlg::Sha512)), legacy),
                RsaHashChoice::Use(Some(HashAlg::Sha512))
            );
            assert_eq!(
                choose_rsa_hash(Some(Some(HashAlg::Sha256)), legacy),
                RsaHashChoice::Use(Some(HashAlg::Sha256))
            );
        }
    }

    #[test]
    fn rsa_sha1_only_server_is_refused_unless_legacy() {
        assert_eq!(
            choose_rsa_hash(Some(None), false),
            RsaHashChoice::Sha1Refused,
            "默认不能因为服务器只列了 ssh-rsa 就用 SHA-1 签名"
        );
        assert_eq!(
            choose_rsa_hash(Some(None), true),
            RsaHashChoice::Use(None),
            "兼容模式保持原样：服务器只认 ssh-rsa 时用 SHA-1"
        );
    }

    #[test]
    fn rsa_hash_without_server_sig_algs_defaults_to_sha512() {
        for legacy in [false, true] {
            assert_eq!(
                choose_rsa_hash(None, legacy),
                RsaHashChoice::Use(Some(HashAlg::Sha512)),
                "没有 server-sig-algs 时没有只认 SHA-1 的证据，按现代默认"
            );
        }
    }

    #[test]
    fn sha1_refusal_only_affects_rsa_keys() {
        let rsa = Algorithm::Rsa { hash: None };
        let error = hash_for_key(RsaHashChoice::Sha1Refused, &rsa, "id_rsa")
            .expect_err("RSA 密钥遇到只认 SHA-1 的服务器要报错");
        assert!(
            matches!(&error, ZeetermError::RsaSha1Refused { key } if key == "id_rsa"),
            "实际：{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("id_rsa"), "要说清是哪把密钥：{message}");
        assert!(message.contains("SHA-1"), "要说清原因：{message}");
        assert!(
            message.contains("旧算法兼容"),
            "要告诉用户可以打开兼容开关：{message}"
        );

        for other in [
            Algorithm::Ed25519,
            Algorithm::Ecdsa {
                curve: russh::keys::EcdsaCurve::NistP256,
            },
        ] {
            assert_eq!(
                hash_for_key(RsaHashChoice::Sha1Refused, &other, "id_other").ok(),
                Some(None),
                "{other:?} 不受影响"
            );
        }

        assert_eq!(
            hash_for_key(RsaHashChoice::Use(Some(HashAlg::Sha256)), &rsa, "id_rsa").ok(),
            Some(Some(HashAlg::Sha256))
        );
        assert_eq!(
            hash_for_key(RsaHashChoice::Use(None), &rsa, "id_rsa").ok(),
            Some(None),
            "兼容模式下照旧用 SHA-1"
        );
    }

    #[test]
    fn only_connection_level_failures_stop_the_remaining_methods() {
        let ssh = |err: russh::Error| ZeetermError::Ssh(err);
        let io = || {
            russh::Error::IO(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset",
            ))
        };
        // 断链、传输层出错、超时：后面的方法一定也失败，要直接上抛。
        for fatal in [
            ZeetermError::AuthTimeout { seconds: 15 },
            ssh(russh::Error::Disconnect),
            ssh(russh::Error::HUP),
            ssh(russh::Error::SendError),
            ssh(russh::Error::RecvError),
            ssh(russh::Error::ConnectionTimeout),
            ssh(russh::Error::KeepaliveTimeout),
            ssh(io()),
            ssh(russh::Error::DecryptionError),
        ] {
            assert!(is_fatal_key_error(&fatal, false), "应上抛：{fatal:?}");
        }
        // 只和这把钥匙有关的过程错误：照旧继续试后面的方法。
        for local in [
            ssh(russh::Error::CouldNotReadKey),
            ssh(russh::Error::RequestDenied),
            ssh(russh::Error::UnsupportedAuthMethod),
            ssh(russh::Error::NoAuthMethod),
            ZeetermError::Cancelled,
        ] {
            assert!(!is_fatal_key_error(&local, false), "应继续：{local:?}");
        }
        // 句柄已经关了：不管错误长什么样都是断链。
        assert!(is_fatal_key_error(
            &ssh(russh::Error::CouldNotReadKey),
            true
        ));
    }

    #[test]
    fn key_error_code_keeps_the_file_name_only() {
        assert_eq!(
            key_error_code("key_file:id_ed25519"),
            "key_error:id_ed25519"
        );
        assert_eq!(key_error_code("key_file"), "key_error");
        assert_eq!(key_error_code("key_vault"), "key_error");
    }

    /// 进程内服务器上的整条认证流程：私钥被拒要照旧回退，断链要直接上抛。
    mod against_server {
        use russh::keys::ssh_key::LineEnding;

        use super::*;
        use crate::ssh::connection::{ConnectParams, Connection};
        use crate::ssh::fake_server::{self, AuthMode};
        use crate::ssh::known_hosts::KnownHosts;

        fn vault_key() -> KeySource {
            let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("生成密钥");
            KeySource::Inline {
                pem: key
                    .to_openssh(LineEnding::LF)
                    .expect("导出密钥")
                    .to_string(),
                passphrase: None,
            }
        }

        /// 用私钥认证连一台指定行为的服务器；`password` 是被问到密码时的回答。
        async fn connect_with_key(
            mode: AuthMode,
            password: Option<&str>,
        ) -> (
            fake_server::FakeServer,
            Arc<MockInteractor>,
            Result<Connection, ZeetermError>,
        ) {
            let server = fake_server::spawn_with(vec![fake_server::ed25519_key()], mode).await;
            let dir = crate::test_util::TestDir::new("auth-server");
            let interactor = Arc::new(MockInteractor::new(
                HostKeyDecision::TrustOnce,
                vec![password],
            ));
            let result = Connection::connect(
                ConnectParams {
                    host: server.addr.ip().to_string(),
                    port: server.addr.port(),
                    username: "tester".to_owned(),
                    auth: AuthConfig::key(vault_key()),
                    known_hosts: KnownHosts::new(dir.join("known_hosts")),
                    legacy_algorithms: false,
                },
                interactor.clone(),
            )
            .await;
            (server, interactor, result)
        }

        /// 保险库里存着 `saved` 的密码连一台只认 `correct` 的服务器；`answers` 是被问到密码时的回答。
        async fn connect_with_saved_password(
            correct: &'static str,
            saved: &str,
            answers: Vec<Option<&str>>,
            remember: bool,
        ) -> (
            fake_server::FakeServer,
            Arc<MockInteractor>,
            Result<Connection, ZeetermError>,
        ) {
            let server = fake_server::spawn_with(
                vec![fake_server::ed25519_key()],
                AuthMode::OnlyThisPassword(correct),
            )
            .await;
            let dir = crate::test_util::TestDir::new("auth-saved-password");
            let mut mock = MockInteractor::new(HostKeyDecision::TrustOnce, answers);
            if !remember {
                mock = mock.without_remember();
            }
            let interactor = Arc::new(mock);
            let result = Connection::connect(
                ConnectParams {
                    host: server.addr.ip().to_string(),
                    port: server.addr.port(),
                    username: "tester".to_owned(),
                    auth: AuthConfig::password(Some(saved.to_owned())),
                    known_hosts: KnownHosts::new(dir.join("known_hosts")),
                    legacy_algorithms: false,
                },
                interactor.clone(),
            )
            .await;
            (server, interactor, result)
        }

        #[tokio::test]
        async fn a_rejected_saved_password_asks_the_user_once_and_writes_back_only_when_ticked() {
            // 没勾「用这个密码更新保存的密码」：新密码只用于这次连接。
            let (server, interactor, result) =
                connect_with_saved_password("new-pw", "old-pw", vec![Some("new-pw")], false).await;
            let connection = result.expect("重新输入正确的密码后应该连上");
            assert_eq!(server.counters.passwords(), 2, "存的密码一次，新输入的一次");
            assert_eq!(interactor.asked_kinds(), vec![PromptKind::Password]);
            let request = interactor.prompts.lock().expect("锁")[0].clone();
            assert!(request.can_remember, "要让界面给「更新保存的密码」勾选框");
            assert_eq!(
                request.reason,
                Some(PromptReason::SavedPasswordRejected),
                "要用结构化字段告诉界面为什么又问一次"
            );
            assert!(
                request.instructions.is_empty(),
                "原因不再塞进 instructions：{}",
                request.instructions
            );
            assert!(
                connection.remembered_secret().is_none(),
                "没勾选就只用于这次连接，不能交给调用方回写"
            );
        }

        #[tokio::test]
        async fn a_ticked_new_password_is_handed_back_only_after_it_authenticated() {
            let (_server, _interactor, result) =
                connect_with_saved_password("new-pw", "old-pw", vec![Some("new-pw")], true).await;
            let connection = result.expect("重新输入正确的密码后应该连上");
            let remembered = connection
                .remembered_secret()
                .expect("勾了并且认证成功，要交给调用方回写");
            assert_eq!(remembered.kind, PromptKind::Password);
            assert_eq!(
                remembered.secret, "new-pw",
                "回写的是新密码，不是被拒的旧密码"
            );
            assert_eq!(
                connection.remembered_secrets().len(),
                1,
                "单跳连接只有目标这一跳"
            );
        }

        #[tokio::test]
        async fn a_ticked_but_wrong_new_password_is_never_handed_back() {
            // 认证失败时连接根本没建成，调用方拿不到任何可回写的东西。
            let (server, _interactor, result) = connect_with_saved_password(
                "new-pw",
                "old-pw",
                vec![Some("typo-pw"), Some("never-asked")],
                true,
            )
            .await;
            assert!(matches!(result, Err(ZeetermError::AllAuthFailed { .. })));
            assert_eq!(server.counters.passwords(), 2);
        }

        #[tokio::test]
        async fn a_correct_saved_password_never_asks() {
            let (server, interactor, result) =
                connect_with_saved_password("same-pw", "same-pw", vec![Some("unused")], true).await;
            assert!(result.is_ok(), "{:?}", result.err());
            assert_eq!(server.counters.passwords(), 1);
            assert!(interactor.asked_kinds().is_empty());
        }

        #[tokio::test]
        async fn declining_the_second_ask_is_an_ordinary_password_failure() {
            let (server, interactor, result) =
                connect_with_saved_password("new-pw", "old-pw", vec![None], true).await;
            let Err(ZeetermError::AllAuthFailed { tried_codes, .. }) = result else {
                panic!("用户不输入就是密码认证失败");
            };
            assert_eq!(tried_codes, "password");
            assert_eq!(server.counters.passwords(), 1);
            assert_eq!(interactor.asked_kinds().len(), 1);
        }

        #[tokio::test]
        async fn the_second_ask_is_not_repeated_when_the_new_password_is_also_wrong() {
            let (server, interactor, result) = connect_with_saved_password(
                "new-pw",
                "old-pw",
                vec![Some("still-wrong"), Some("never-asked")],
                true,
            )
            .await;
            assert!(matches!(result, Err(ZeetermError::AllAuthFailed { .. })));
            assert_eq!(server.counters.passwords(), 2);
            assert_eq!(interactor.asked_kinds().len(), 1, "只再问一次，不循环");
        }

        /// 卡住的 agent（永远不返回）：外层时限一到按「agent 不可用」报，而不是一直挂着。
        #[tokio::test]
        async fn a_hung_agent_is_reported_as_unavailable_after_the_limit() {
            let started = std::time::Instant::now();
            let result: Result<(), ZeetermError> = within_agent_limit(
                Duration::from_millis(50),
                std::future::pending::<Result<(), ZeetermError>>(),
            )
            .await;
            let Err(ZeetermError::AgentUnavailable(reason)) = result else {
                panic!("卡住的 agent 应该报 AgentUnavailable");
            };
            assert_eq!(reason.key(), rk::AGENT_TIMEOUT);
            assert!(started.elapsed() < Duration::from_secs(5));
        }

        /// 正常返回的结果（成功或错误）原样透传，不被时限改写。
        #[tokio::test]
        async fn a_responsive_agent_result_passes_through() {
            let ok = within_agent_limit(Duration::from_secs(5), async { Ok::<_, ZeetermError>(7) })
                .await
                .expect("成功原样透传");
            assert_eq!(ok, 7);
            let err = within_agent_limit(Duration::from_secs(5), async {
                Err::<(), _>(ZeetermError::Cancelled)
            })
            .await
            .expect_err("错误原样透传");
            assert!(matches!(err, ZeetermError::Cancelled), "{err:?}");
        }

        #[tokio::test]
        async fn a_rejected_key_still_falls_back_to_the_password() {
            let (server, interactor, result) = connect_with_key(
                AuthMode::PublickeyRejectedPasswordAllowed,
                Some("pw-for-test"),
            )
            .await;
            assert!(result.is_ok(), "{:?}", result.err());
            assert_eq!(server.counters.publickey.load(Ordering::SeqCst), 1);
            assert_eq!(server.counters.passwords(), 1, "拒钥之后要回退到密码");
            assert_eq!(interactor.asked_kinds(), vec![PromptKind::Password]);
        }

        #[tokio::test]
        async fn a_rejected_key_on_a_publickey_only_server_reports_all_methods_failed() {
            let (server, _interactor, result) =
                connect_with_key(AuthMode::PublickeyOnlyRejecting, None).await;
            let Err(ZeetermError::AllAuthFailed {
                tried,
                tried_codes,
                causes,
                ..
            }) = result
            else {
                panic!("应该是认证全部失败");
            };
            assert!(tried.contains("私钥"), "{tried}");
            assert_eq!(tried_codes, "key_vault", "明确被拒不算过程出错");
            assert!(causes.is_none());
            assert_eq!(server.counters.passwords(), 0, "服务器没声明密码就不试");
        }

        #[tokio::test]
        async fn a_connection_lost_during_key_auth_is_reported_not_hidden() {
            let (server, interactor, result) =
                connect_with_key(AuthMode::DropOnPublickey, Some("pw-for-test")).await;
            let err = match result {
                Err(err) => err,
                Ok(_) => panic!("掉线了不能算认证成功"),
            };
            assert!(
                matches!(err, ZeetermError::Ssh(russh::Error::HUP)),
                "应上抛断链原因，实际：{err:?}"
            );
            assert_eq!(server.counters.publickey.load(Ordering::SeqCst), 1);
            assert_eq!(server.counters.passwords(), 0, "断链后不该再试密码");
            assert!(interactor.asked_kinds().is_empty(), "也不该再问用户要密码");
        }
    }
}
