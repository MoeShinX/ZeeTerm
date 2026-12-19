//! 核心库错误的界面文案（V2-I18N 的最后一块）。
//!
//! 核心库只给出稳定错误码和结构化参数（`zeeterm_core::error::ErrorWithCode`）；这里按当前
//! 界面语言挑模板、把参数填进去。核心库的 `Display`（中文原文）留给日志、诊断和兜底：
//! 认不得的错误码就用原文上屏，宁可显示中文，也不能丢信息或露一个 `{path}` 占位符。
//!
//! 模板里的占位符和 `params()` 的键名一一对应；错误码是契约，见核心库的
//! `ErrorWithCode::code()`。
//!
//! 带 `Reason` 的错误（`InvalidInput`、`KeyLoad`、`Shell`……）的 `detail` 不再是核心里写死的
//! 中文：参数里有 `reason`（稳定 key），英文界面按 key 取 `reason_text` 里的整句；中文界面直接
//! 用核心给的中文原文（和以前逐字相同）。拨号链的 `Hop` 带着内层错误，这里递归生成整句。

use zeeterm_core::error::ErrorWithCode;

use crate::i18n::{Lang, Msg, current};

/// 一条核心错误的中英文模板。一个变体对应一个错误码（或少数措辞完全相同的码）。
#[derive(Clone, Copy, Debug)]
enum CoreErrorMsg {
    QuickTargetMissingUser,
    QuickTargetEmptyHost,
    QuickTargetBadPort,
    QuickTargetFormat,
    DnsFailed,
    ConnectTimeout,
    ProxyFailed,
    HopFailed,
    ConnectFailed,
    SshProtocolError,
    MissingServerKey,
    AuthFailed,
    ShellFailed,
    X11Failed,
    SftpUnavailableSys,
    ChannelLimit,
    DatabaseError,
    NotFoundEntity,
    InvalidInput,
    Internal,
    IdentityInUse,
    ProxyInUse,
    SecretError,
    CoreCancelled,
    AuthTimeout,
    AllAuthFailed,
    KeyLoadFailed,
    AgentUnavailable,
    RsaSha1Refused,
    KnownHostsFailed,
    HostKeyRejected,
    HostKeyChanged,
    HostKeyRevoked,
    HostKeyRekeyMismatch,
    NoCommonAlgorithm,
    SftpReplaceFailed,
    SftpNoSubsystem,
    SftpPermissionDenied,
    SftpNotFound,
    SftpAlreadyExists,
    SftpRemoteNoSpace,
    SftpLocalNoSpace,
    SftpDisconnected,
    SftpNonUtf8Name,
    SftpTooLarge,
    SftpRemoteStatus,
    SftpRemoteError,
    SftpLocalError,
    SftpTargetBusy,
    SftpRenameTargetExists,
    SftpNoFreeName,
    SftpCancelled,
    ArchiveUnsafeEntries,
    ArchiveDestSymlink,
    /// 整句就是一条 [`Reason`]（压缩 / 解压、服务器端 `cp`……）：`{detail}` 已经是当前语言。
    ReasonOnly,
    SyncFormat,
    SyncTooNew,
    SyncTooOld,
    SyncUnsupportedKdf,
    SyncWrongPassword,
    SyncTampered,
    SyncInvalidData,
    SyncDatabase,
    SyncIo,
    SyncStorage,
    SyncRateLimited,
    SyncLocalChanged,
    SyncNotConfigured,
    SyncInternal,
    StorageConflict,
    StorageTimeout,
    StorageUnavailable,
    StorageIo,
    LoginDenied,
    LoginProvider,
    LoginTimeout,
    LoginCancelled,
    LoginListen,
    LoginBrowser,
    LoginNetwork,
    LoginExchange,
    LoginInvalidClientId,
    HistoryInvalidAgent,
    HistoryInvalidId,
    HistoryNotFound,
    HistoryCorrupt,
    HistoryIo,
    X11Refused,
    X11NoReply,
    X11NoLocal,
    X11NoDisplay,
    X11Rejected,
    X11Timeout,
    X11Untrusted,
    X11Launch,
    X11UnknownCookie,
    X11BadSetup,
    X11TooMany,
    X11NotRegistered,
    AgentNotFound,
    AgentStartFailed,
    AgentTransport,
    AgentBusy,
    ZmodemInvalidDirectory,
    ZmodemFileTooLarge,
    ZmodemInsufficientDiskSpace,
    ZmodemExceededDeclaredSize,
    ZmodemExceededUnknownSizeLimit,
    ZmodemSizeMismatch,
    ZmodemTooManyRetries,
    ZmodemIdleTimeout,
    ZmodemDisconnected,
    ZmodemWriteFailed,
    ZmodemRemoteFileError,
    ZmodemProtocolRejected,
    ZmodemLocalReadFailed,
    ZmodemLocalWriteFailed,
    ZmodemFinalizeFailed,
    ZmodemWorkerStartFailed,
}

impl Msg for CoreErrorMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::QuickTargetMissingUser => "快速连接串缺少用户名，格式应为 user@host[:port]",
            Self::QuickTargetEmptyHost => "快速连接串的主机名为空",
            Self::QuickTargetBadPort => "快速连接串的端口非法：{port}（应为 1-65535）",
            Self::QuickTargetFormat => "无法解析快速连接串：{detail}",
            Self::DnsFailed => "无法解析主机名 {host}: {detail}",
            Self::ConnectTimeout => "连接 {host}:{port} 超时（{seconds} 秒）",
            Self::ProxyFailed => "代理 {proxy}：{detail}",
            Self::HopFailed => "第 {index} 跳（{label}）：{detail}",
            Self::ConnectFailed => "连接 {host}:{port} 失败（试过 {tried}）：{detail}",
            Self::SshProtocolError => "SSH 协议错误：{detail}",
            Self::MissingServerKey => "服务器没有提供主机密钥",
            Self::AuthFailed => "认证失败：用户名或密码错误",
            Self::ShellFailed => "打开 shell 失败：{detail}",
            Self::X11Failed => "X11 转发没有开起来：{detail}",
            Self::SftpUnavailableSys => {
                "这台服务器没有开启 SFTP：sys 子系统请求被拒。请确认服务器装了 sftp 子系统（OpenSSH 的 /usr/lib/openssh/sftp-server，配置里 `Subsystem sftp` 没有被注释掉）"
            }
            Self::ChannelLimit => "服务器拒绝了新的通道（可能已达 MaxSessions 上限）：{detail}",
            Self::DatabaseError => "数据库错误：{detail}",
            Self::NotFoundEntity => "找不到{entity}（id={id}）",
            Self::InvalidInput => "输入不合法：{detail}",
            Self::Internal => "内部错误：{detail}",
            Self::IdentityInUse => "凭据「{name}」还被这些主机引用：{hosts}",
            Self::ProxyInUse => "代理「{name}」还被这些主机引用：{hosts}",
            Self::SecretError => "敏感信息处理失败：{detail}",
            Self::CoreCancelled => "已取消",
            Self::AuthTimeout => "认证超时（每一步最多 {seconds} 秒）",
            Self::AllAuthFailed => "认证失败，试过这些方法：{tried}\n服务器还支持：{remaining}",
            Self::KeyLoadFailed => "读私钥失败：{detail}",
            Self::AgentUnavailable => "ssh-agent 用不了：{detail}",
            Self::RsaSha1Refused => {
                "服务器只接受 SHA-1 的 ssh-rsa 签名，{key}是 RSA 密钥，默认不再用 SHA-1 签名。         可以在主机设置的\"高级\"里打开旧算法兼容，或者换用 Ed25519 / ECDSA 密钥"
            }
            Self::KnownHostsFailed => "known_hosts 读写失败：{detail}",
            Self::HostKeyRejected => "主机 {host}:{port} 的密钥被拒绝（指纹 {fingerprint}）",
            Self::HostKeyChanged => {
                "主机 {host}:{port} 的 {key_type} 密钥指纹和已保存的不一样\n已保存：{stored}（记录在 {stored_in}）\n本次收到：{presented}\n{advice}"
            }
            Self::HostKeyRevoked => {
                "主机 {host}:{port} 的密钥被标记为已吊销（@revoked）\n记录：{stored}（记录在 {stored_in}）\n本次收到：{presented}\n{advice}"
            }
            Self::HostKeyRekeyMismatch => {
                "rekey 时主机密钥变了：第一次 {first}，这次 {again}，已断开"
            }
            Self::NoCommonAlgorithm => {
                "和 {host}:{port} 协商不出共同的 {kind} 算法\n服务器提供：{theirs}\n我们提供：{ours}\n老服务器可以在主机设置的\"高级\"里打开旧算法兼容"
            }
            Self::SftpReplaceFailed => "{message}",
            Self::SftpNoSubsystem => {
                "这台服务器没有开启 SFTP：子系统请求被拒。请确认服务器装了 sftp 子系统（OpenSSH 的 /usr/lib/openssh/sftp-server，配置里 `Subsystem sftp` 没有被注释掉；通道在握手时断开的 话也可能是网络断了——{detail}）"
            }
            Self::SftpPermissionDenied => "没有权限：{path}",
            Self::SftpNotFound => "文件不存在：{path}",
            Self::SftpAlreadyExists => "已经存在：{path}",
            Self::SftpRemoteNoSpace => "远端磁盘空间不足：{path}",
            Self::SftpLocalNoSpace => "本地磁盘空间不足：{path}",
            Self::SftpDisconnected => "连接断了：{detail}",
            Self::SftpNonUtf8Name => "这个文件名不是 UTF-8（{name}），当前实现不能用原始字节操作它",
            Self::SftpTooLarge => "{path} 有 {size} 字节，超过 {limit} 字节的上限",
            Self::SftpRemoteStatus => "远端返回了不认识的错误码（{code}）：{message}",
            Self::SftpRemoteError => "远端错误：{detail}",
            Self::SftpLocalError => "本地文件操作失败（{path}）：{message}",
            Self::SftpTargetBusy => "另一个传输任务正在写 {path}，等它结束后再试",
            Self::SftpRenameTargetExists => "新名字 {name} 也已存在，请换一个名字再试",
            Self::SftpNoFreeName => {
                "{path} 旁边的自动改名（试了 {tried} 个名字）都已被占用，请手动换个名字，或先清理同名文件"
            }
            Self::SftpCancelled => "操作被取消",
            Self::ArchiveUnsafeEntries => "压缩包里有指向目录外的路径，已拒绝解压",
            Self::ArchiveDestSymlink => {
                "目标目录里有符号链接（{path}），解压可能写到目录外，已拒绝"
            }
            Self::ReasonOnly => "{detail}",
            Self::SyncFormat => "同步包格式不对：{detail}",
            Self::SyncTooNew => {
                "同步包的格式版本太新（v{found}，本软件只支持到 v{supported}），请先升级 ZeeTerm"
            }
            Self::SyncTooOld => "同步包的格式版本太旧（v{found}），这个版本不再支持",
            Self::SyncUnsupportedKdf => "同步包用了不支持的密钥派生算法：{kdf}（可能是新版本写的）",
            Self::SyncWrongPassword => "主密码错误（或文件头被改过）",
            Self::SyncTampered => "同步包被改过（认证失败），没有解密",
            Self::SyncInvalidData => "同步数据不合法：{detail}",
            Self::SyncDatabase => "数据库错误：{detail}",
            Self::SyncIo => "读写失败：{detail}",
            Self::SyncStorage => "存储出错：{detail}",
            Self::SyncRateLimited => "{service} 限流，{wait}后重试",
            Self::SyncLocalChanged => "同步期间本地有改动，稍后自动重新同步",
            Self::SyncNotConfigured => "还没有连接存储",
            Self::SyncInternal => "内部错误：{detail}",
            Self::StorageConflict => "云端数据已被别人改过",
            Self::StorageTimeout => "存储读写超时",
            Self::StorageUnavailable => "存储服务暂时不可用：{detail}",
            Self::StorageIo => "存储读写失败：{detail}",
            Self::LoginDenied => "你在浏览器里取消了授权，没有登录",
            Self::LoginProvider => "微软返回了错误：{detail}",
            Self::LoginTimeout => "5 分钟内没有完成登录，已经停止等待，可以重新登录",
            Self::LoginCancelled => "已取消登录",
            Self::LoginListen => "无法在本机开启登录回调的监听：{detail}",
            Self::LoginBrowser => "无法打开系统浏览器：{detail}",
            Self::LoginNetwork => "无法连接到微软的登录服务（网络不通或代理不可用）：{detail}",
            Self::LoginExchange => "{detail}",
            Self::LoginInvalidClientId => {
                "client ID 的格式不对（应该形如 xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx）"
            }
            Self::HistoryInvalidAgent => "不认识的智能体：{detail}",
            Self::HistoryInvalidId => "会话 id 不合法",
            Self::HistoryNotFound => "历史会话不存在",
            Self::HistoryCorrupt => "历史会话文件损坏：{detail}",
            Self::HistoryIo => "读写历史会话失败：{detail}",
            Self::X11Refused => "服务器拒绝了 X11 转发请求",
            Self::X11NoReply => "服务器没有回复 X11 转发请求：{detail}",
            Self::X11NoLocal => "本机没有可用的 X 服务器（{display}）",
            Self::X11NoDisplay => "本机没有 X 服务器（环境里没有 DISPLAY）",
            Self::X11Rejected => "本机 X 服务器（{display}）拒绝了连接：{reason}",
            Self::X11Timeout => "连接本机 X 服务器（{display}）超时",
            Self::X11Untrusted => "本机 X 服务器（{display}）的套接字不属于当前用户，已断开",
            Self::X11Launch => "没能启动本机 X 服务器：{detail}",
            Self::X11UnknownCookie => "收到一个 X11 连接，但它的认证信息不属于任何终端，已拒绝",
            Self::X11BadSetup => "X11 连接的握手包不合法、太大或超时，已关闭",
            Self::X11TooMany => "同时打开的 X11 连接太多，已拒绝新的连接",
            Self::X11NotRegistered => "没能登记这个终端的 X11 转发：{detail}",
            Self::AgentNotFound => "没有找到智能体：{detail}",
            Self::AgentStartFailed => "智能体启动失败：{detail}",
            Self::AgentTransport => "智能体通信出错：{detail}",
            Self::AgentBusy => "上一轮回复还没结束",
            Self::ZmodemInvalidDirectory => "选择的保存目录不可访问",
            Self::ZmodemFileTooLarge => {
                "文件 {name} 大小（{size} 字节）达到或超过 4 GiB，ZMODEM 协议不支持"
            }
            Self::ZmodemInsufficientDiskSpace => {
                "保存目录所在磁盘剩余空间不足（{name} 需要 {required} 字节，当前可用 {available} 字节）"
            }
            Self::ZmodemExceededDeclaredSize => {
                "远端发送的数据超过了声明的文件大小（{name}，声明 {declared} 字节），已中止"
            }
            Self::ZmodemExceededUnknownSizeLimit => {
                "未声明大小的文件最多接收 {limit}（{name}），已中止"
            }
            Self::ZmodemSizeMismatch => {
                "文件 {name} 传输结束时大小不符（声明 {expected} 字节，实际收到 {actual} 字节）"
            }
            Self::ZmodemTooManyRetries => "ZMODEM 重试或超时次数过多",
            Self::ZmodemIdleTimeout => "ZMODEM 传输长时间无数据进展，已中止",
            Self::ZmodemDisconnected => "ZMODEM 传输期间会话已断开",
            Self::ZmodemWriteFailed => "无法向远端写入 ZMODEM 数据",
            Self::ZmodemRemoteFileError => "远端报告文件读写错误",
            Self::ZmodemProtocolRejected => "远端未接受文件传输请求",
            Self::ZmodemLocalReadFailed => "读取本地文件 {name} 失败：{detail}",
            Self::ZmodemLocalWriteFailed => "写入本地文件 {name} 失败：{detail}",
            Self::ZmodemFinalizeFailed => "保存文件 {name} 失败：{detail}",
            Self::ZmodemWorkerStartFailed => "启动 ZMODEM 传输工作线程失败：{detail}",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::QuickTargetMissingUser => {
                "Quick connect is missing a user name (expected user@host[:port])"
            }
            Self::QuickTargetEmptyHost => "Quick connect has an empty host name",
            Self::QuickTargetBadPort => {
                "Quick connect has an invalid port: {port} (expected 1-65535)"
            }
            Self::QuickTargetFormat => "Cannot parse the quick connect string: {detail}",
            Self::DnsFailed => "Cannot resolve host name {host}: {detail}",
            Self::ConnectTimeout => "Timed out connecting to {host}:{port} ({seconds}s)",
            Self::ProxyFailed => "Proxy {proxy}: {detail}",
            Self::HopFailed => "Hop {index} ({label}): {detail}",
            Self::ConnectFailed => "Failed to connect to {host}:{port} (tried {tried}): {detail}",
            Self::SshProtocolError => "SSH protocol error: {detail}",
            Self::MissingServerKey => "The server did not offer a host key",
            Self::AuthFailed => "Authentication failed: wrong user name or password",
            Self::ShellFailed => "Failed to open a shell: {detail}",
            Self::X11Failed => "Could not start X11 forwarding: {detail}",
            Self::SftpUnavailableSys => {
                "This server has not enabled SFTP: the sys subsystem request was refused. Make sure the server has the sftp subsystem installed (OpenSSH's /usr/lib/openssh/sftp-server, with `Subsystem sftp` uncommented in the server config)"
            }
            Self::ChannelLimit => {
                "The server refused a new channel (possibly the MaxSessions limit): {detail}"
            }
            Self::DatabaseError => "Database error: {detail}",
            Self::NotFoundEntity => "Cannot find {entity} (id={id})",
            Self::InvalidInput => "Invalid input: {detail}",
            Self::Internal => "Internal error: {detail}",
            Self::IdentityInUse => "Credential \"{name}\" is still used by these hosts: {hosts}",
            Self::ProxyInUse => "Proxy \"{name}\" is still used by these hosts: {hosts}",
            Self::SecretError => "Failed to handle secret data: {detail}",
            Self::CoreCancelled => "Cancelled",
            Self::AuthTimeout => "Authentication timed out (at most {seconds}s per step)",
            Self::AllAuthFailed => {
                "Authentication failed; tried these methods: {tried}\nThe server also supports: {remaining}"
            }
            Self::KeyLoadFailed => "Failed to read the private key: {detail}",
            Self::AgentUnavailable => "ssh-agent is unavailable: {detail}",
            Self::RsaSha1Refused => {
                "The server only accepts SHA-1 ssh-rsa signatures, and {key} is an RSA key; SHA-1 signing is disabled by default. Enable legacy algorithm support in the host's Advanced settings, or use an Ed25519 / ECDSA key"
            }
            Self::KnownHostsFailed => "Failed to read or write known_hosts: {detail}",
            Self::HostKeyRejected => {
                "The host key for {host}:{port} was rejected (fingerprint {fingerprint})"
            }
            Self::HostKeyChanged => {
                "The {key_type} host key fingerprint for {host}:{port} does not match the saved one\nSaved: {stored} (recorded in {stored_in})\nReceived: {presented}\n{advice}"
            }
            Self::HostKeyRevoked => {
                "The host key for {host}:{port} is marked as revoked (@revoked)\nRecorded: {stored} (recorded in {stored_in})\nReceived: {presented}\n{advice}"
            }
            Self::HostKeyRekeyMismatch => {
                "The host key changed during rekey: first {first}, now {again}; disconnected"
            }
            Self::NoCommonAlgorithm => {
                "Cannot negotiate a common {kind} algorithm with {host}:{port}\nServer offers: {theirs}\nWe offer: {ours}\nFor older servers, enable legacy algorithm support in the host's Advanced settings"
            }
            Self::SftpReplaceFailed => "{message}",
            Self::SftpNoSubsystem => {
                "This server has not enabled SFTP: the subsystem request was refused. Make sure the server has the sftp subsystem installed (OpenSSH's /usr/lib/openssh/sftp-server, with `Subsystem sftp` uncommented in the server config; if the channel dropped during the handshake, the network may also be down — {detail})"
            }
            Self::SftpPermissionDenied => "Permission denied: {path}",
            Self::SftpNotFound => "No such file or directory: {path}",
            Self::SftpAlreadyExists => "Already exists: {path}",
            Self::SftpRemoteNoSpace => "Not enough space on the remote disk: {path}",
            Self::SftpLocalNoSpace => "Not enough space on the local disk: {path}",
            Self::SftpDisconnected => "Connection lost: {detail}",
            Self::SftpNonUtf8Name => {
                "This file name is not UTF-8 ({name}); the current implementation cannot operate on it with the original bytes"
            }
            Self::SftpTooLarge => "{path} is {size} bytes, over the {limit}-byte limit",
            Self::SftpRemoteStatus => {
                "The remote returned an unrecognized status code ({code}): {message}"
            }
            Self::SftpRemoteError => "Remote error: {detail}",
            Self::SftpLocalError => "Local file operation failed ({path}): {message}",
            Self::SftpTargetBusy => {
                "Another transfer is writing {path}; try again after it finishes"
            }
            Self::SftpRenameTargetExists => {
                "The new name {name} already exists; choose another name"
            }
            Self::SftpNoFreeName => {
                "Every automatic rename near {path} (tried {tried} names) is taken; choose a name manually or clean up the same-name files first"
            }
            Self::SftpCancelled => "Operation cancelled",
            Self::ArchiveUnsafeEntries => {
                "The archive contains paths that point outside the target directory; extraction was refused"
            }
            Self::ArchiveDestSymlink => {
                "The target directory contains a symlink ({path}); extracting might write outside it, so it was refused"
            }
            Self::ReasonOnly => "{detail}",
            Self::SyncFormat => "Invalid sync package: {detail}",
            Self::SyncTooNew => {
                "The sync package format (v{found}) is newer than this app supports (up to v{supported}); please update ZeeTerm first"
            }
            Self::SyncTooOld => {
                "The sync package format (v{found}) is too old and is no longer supported"
            }
            Self::SyncUnsupportedKdf => {
                "The sync package uses an unsupported key derivation algorithm: {kdf} (it may have been written by a newer version)"
            }
            Self::SyncWrongPassword => "Wrong master password (or the file header was modified)",
            Self::SyncTampered => {
                "The sync package was modified (authentication failed); it was not decrypted"
            }
            Self::SyncInvalidData => "Invalid sync data: {detail}",
            Self::SyncDatabase => "Database error: {detail}",
            Self::SyncIo => "Read/write failed: {detail}",
            Self::SyncStorage => "Storage error: {detail}",
            Self::SyncRateLimited => "{service} is rate limiting requests; retry in {wait}",
            Self::SyncLocalChanged => {
                "Local data changed during the sync; it will sync again shortly"
            }
            Self::SyncNotConfigured => "No storage is connected yet",
            Self::SyncInternal => "Internal error: {detail}",
            Self::StorageConflict => "The cloud data was changed by someone else",
            Self::StorageTimeout => "Storage read/write timed out",
            Self::StorageUnavailable => "The storage service is temporarily unavailable: {detail}",
            Self::StorageIo => "Storage read/write failed: {detail}",
            Self::LoginDenied => {
                "You cancelled the authorization in the browser, so you were not signed in"
            }
            Self::LoginProvider => "Microsoft returned an error: {detail}",
            Self::LoginTimeout => {
                "Sign-in was not completed within 5 minutes and waiting has stopped; you can sign in again"
            }
            Self::LoginCancelled => "Sign-in cancelled",
            Self::LoginListen => {
                "Cannot start listening for the sign-in callback on this computer: {detail}"
            }
            Self::LoginBrowser => "Cannot open the system browser: {detail}",
            Self::LoginNetwork => {
                "Cannot reach the Microsoft sign-in service (the network is down or the proxy is unavailable): {detail}"
            }
            Self::LoginExchange => "{detail}",
            Self::LoginInvalidClientId => {
                "The client ID format is invalid (it should look like xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx)"
            }
            Self::HistoryInvalidAgent => "Unknown agent: {detail}",
            Self::HistoryInvalidId => "Invalid conversation id",
            Self::HistoryNotFound => "The conversation history does not exist",
            Self::HistoryCorrupt => "The conversation history file is damaged: {detail}",
            Self::HistoryIo => "Failed to read or write the conversation history: {detail}",
            Self::X11Refused => "The server refused the X11 forwarding request",
            Self::X11NoReply => "The server did not reply to the X11 forwarding request: {detail}",
            Self::X11NoLocal => "There is no usable X server on this computer ({display})",
            Self::X11NoDisplay => {
                "There is no X server on this computer (the DISPLAY variable is not set)"
            }
            Self::X11Rejected => "The local X server ({display}) rejected the connection: {reason}",
            Self::X11Timeout => "Connecting to the local X server ({display}) timed out",
            Self::X11Untrusted => {
                "The socket of the local X server ({display}) belongs to another user; the connection was dropped"
            }
            Self::X11Launch => "Could not start the local X server: {detail}",
            Self::X11UnknownCookie => {
                "Received an X11 connection whose authentication does not belong to any terminal; it was refused"
            }
            Self::X11BadSetup => {
                "The X11 connection's setup packet was invalid, too large or timed out; it was closed"
            }
            Self::X11TooMany => {
                "Too many X11 connections are open at once; the new connection was refused"
            }
            Self::X11NotRegistered => {
                "Could not register X11 forwarding for this terminal: {detail}"
            }
            Self::AgentNotFound => "Agent not found: {detail}",
            Self::AgentStartFailed => "Failed to start the agent: {detail}",
            Self::AgentTransport => "Agent communication error: {detail}",
            Self::AgentBusy => "The previous turn has not finished yet",
            Self::ZmodemInvalidDirectory => "Selected download folder is not accessible",
            Self::ZmodemFileTooLarge => {
                "File {name} ({size} bytes) is 4 GiB or larger, which is not supported by ZMODEM"
            }
            Self::ZmodemInsufficientDiskSpace => {
                "Not enough disk space in the download folder ({name} requires {required} bytes, {available} bytes available)"
            }
            Self::ZmodemExceededDeclaredSize => {
                "Remote sent more data than the declared file size ({name}, declared {declared} bytes); transfer aborted"
            }
            Self::ZmodemExceededUnknownSizeLimit => {
                "Files without a declared size are limited to {limit} ({name}); transfer aborted"
            }
            Self::ZmodemSizeMismatch => {
                "File {name} ended with a size mismatch (declared {expected} bytes, received {actual} bytes)"
            }
            Self::ZmodemTooManyRetries => "Too many ZMODEM retries or timeouts",
            Self::ZmodemIdleTimeout => "ZMODEM transfer timed out with no progress",
            Self::ZmodemDisconnected => "Session disconnected during ZMODEM transfer",
            Self::ZmodemWriteFailed => "Failed to write ZMODEM data to the remote session",
            Self::ZmodemRemoteFileError => "Remote reported a file I/O error",
            Self::ZmodemProtocolRejected => "Remote did not accept the file transfer request",
            Self::ZmodemLocalReadFailed => "Failed to read local file {name}: {detail}",
            Self::ZmodemLocalWriteFailed => "Failed to write local file {name}: {detail}",
            Self::ZmodemFinalizeFailed => "Failed to save file {name}: {detail}",
            Self::ZmodemWorkerStartFailed => "Failed to start ZMODEM transfer worker: {detail}",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::QuickTargetMissingUser => {
                "Hubungkan cepat tidak memiliki nama pengguna (diharapkan user@host[:port])"
            }
            Self::QuickTargetEmptyHost => "Hubungkan cepat memiliki nama host kosong",
            Self::QuickTargetBadPort => {
                "Hubungkan cepat memiliki port tidak valid: {port} (diharapkan 1-65535)"
            }
            Self::QuickTargetFormat => "Tidak dapat mengurai string hubungkan cepat: {detail}",
            Self::DnsFailed => "Tidak dapat menyelesaikan nama host {host}: {detail}",
            Self::ConnectTimeout => "Timeout menghubungkan ke {host}:{port} ({seconds} dtk)",
            Self::ProxyFailed => "Proksi {proxy}: {detail}",
            Self::HopFailed => "Hop {index} ({label}): {detail}",
            Self::ConnectFailed => "Gagal terhubung ke {host}:{port} (mencoba {tried}): {detail}",
            Self::SshProtocolError => "Kesalahan protokol SSH: {detail}",
            Self::MissingServerKey => "Server tidak menawarkan host key",
            Self::AuthFailed => "Autentikasi gagal: nama pengguna atau kata sandi salah",
            Self::ShellFailed => "Gagal membuka shell: {detail}",
            Self::X11Failed => "Tidak dapat memulai penerusan X11: {detail}",
            Self::SftpUnavailableSys => {
                "Server ini belum mengaktifkan SFTP: permintaan subsistem sys ditolak. Pastikan server memasang subsistem sftp (OpenSSH /usr/lib/openssh/sftp-server, dengan `Subsystem sftp` tidak dikomentari di konfigurasi server)"
            }
            Self::ChannelLimit => "Server menolak kanal baru (mungkin batas MaxSessions): {detail}",
            Self::DatabaseError => "Kesalahan database: {detail}",
            Self::NotFoundEntity => "Tidak dapat menemukan {entity} (id={id})",
            Self::InvalidInput => "Input tidak valid: {detail}",
            Self::Internal => "Kesalahan internal: {detail}",
            Self::IdentityInUse => "Kredensial \"{name}\" masih dipakai host ini: {hosts}",
            Self::ProxyInUse => "Proksi \"{name}\" masih dipakai host ini: {hosts}",
            Self::SecretError => "Gagal menangani data rahasia: {detail}",
            Self::CoreCancelled => "Dibatalkan",
            Self::AuthTimeout => "Autentikasi timeout (maksimal {seconds} dtk per langkah)",
            Self::AllAuthFailed => {
                "Autentikasi gagal; metode yang dicoba: {tried}\nServer juga mendukung: {remaining}"
            }
            Self::KeyLoadFailed => "Gagal membaca private key: {detail}",
            Self::AgentUnavailable => "ssh-agent tidak tersedia: {detail}",
            Self::RsaSha1Refused => {
                "Server hanya menerima tanda tangan SHA-1 ssh-rsa, dan {key} adalah kunci RSA; penandatanganan SHA-1 dinonaktifkan secara default. Aktifkan dukungan algoritma legacy di pengaturan Lanjutan host, atau pakai kunci Ed25519 / ECDSA"
            }
            Self::KnownHostsFailed => "Gagal membaca atau menulis known_hosts: {detail}",
            Self::HostKeyRejected => {
                "Host key untuk {host}:{port} ditolak (sidik jari {fingerprint})"
            }
            Self::HostKeyChanged => {
                "Sidik jari host key {key_type} untuk {host}:{port} tidak cocok dengan yang tersimpan\nTersimpan: {stored} (tercatat di {stored_in})\nDiterima: {presented}\n{advice}"
            }
            Self::HostKeyRevoked => {
                "Host key untuk {host}:{port} ditandai dicabut (@revoked)\nTercatat: {stored} (tercatat di {stored_in})\nDiterima: {presented}\n{advice}"
            }
            Self::HostKeyRekeyMismatch => {
                "Host key berubah selama rekey: pertama {first}, sekarang {again}; terputus"
            }
            Self::NoCommonAlgorithm => {
                "Tidak dapat menegosiasikan algoritma {kind} yang sama dengan {host}:{port}\nServer menawarkan: {theirs}\nKami menawarkan: {ours}\nUntuk server lama, aktifkan dukungan algoritma legacy di pengaturan Lanjutan host"
            }
            Self::SftpReplaceFailed => "{message}",
            Self::SftpNoSubsystem => {
                "Server ini belum mengaktifkan SFTP: permintaan subsistem ditolak. Pastikan server memasang subsistem sftp (OpenSSH /usr/lib/openssh/sftp-server, dengan `Subsystem sftp` tidak dikomentari di konfigurasi server; bila kanal putus selama handshake, jaringan mungkin juga mati — {detail})"
            }
            Self::SftpPermissionDenied => "Izin ditolak: {path}",
            Self::SftpNotFound => "Tidak ada berkas atau direktori seperti itu: {path}",
            Self::SftpAlreadyExists => "Sudah ada: {path}",
            Self::SftpRemoteNoSpace => "Tidak cukup ruang di disk remote: {path}",
            Self::SftpLocalNoSpace => "Tidak cukup ruang di disk lokal: {path}",
            Self::SftpDisconnected => "Koneksi hilang: {detail}",
            Self::SftpNonUtf8Name => {
                "Nama berkas ini bukan UTF-8 ({name}); implementasi saat ini tidak dapat mengoperasikannya dengan byte asli"
            }
            Self::SftpTooLarge => "{path} berukuran {size} byte, melebihi batas {limit} byte",
            Self::SftpRemoteStatus => {
                "Remote mengembalikan kode status tidak dikenal ({code}): {message}"
            }
            Self::SftpRemoteError => "Kesalahan remote: {detail}",
            Self::SftpLocalError => "Operasi berkas lokal gagal ({path}): {message}",
            Self::SftpTargetBusy => {
                "Transfer lain sedang menulis {path}; coba lagi setelah selesai"
            }
            Self::SftpRenameTargetExists => "Nama baru {name} sudah ada; pilih nama lain",
            Self::SftpNoFreeName => {
                "Setiap nama otomatis di dekat {path} (mencoba {tried} nama) sudah dipakai; pilih nama manual atau bersihkan berkas senama dulu"
            }
            Self::SftpCancelled => "Operasi dibatalkan",
            Self::ArchiveUnsafeEntries => {
                "Arsip berisi path yang menunjuk keluar direktori target; ekstraksi ditolak"
            }
            Self::ArchiveDestSymlink => {
                "Direktori target berisi symlink ({path}); ekstrak mungkin menulis di luarnya, jadi ditolak"
            }
            Self::ReasonOnly => "{detail}",
            Self::SyncFormat => "Paket sinkronisasi tidak valid: {detail}",
            Self::SyncTooNew => {
                "Format paket sinkronisasi (v{found}) lebih baru daripada yang didukung aplikasi ini (hingga v{supported}); perbarui ZeeTerm dulu"
            }
            Self::SyncTooOld => {
                "Format paket sinkronisasi (v{found}) terlalu lama dan tidak lagi didukung"
            }
            Self::SyncUnsupportedKdf => {
                "Paket sinkronisasi memakai algoritma derivasi kunci yang tidak didukung: {kdf} (mungkin ditulis versi lebih baru)"
            }
            Self::SyncWrongPassword => "Kata sandi utama salah (atau header berkas diubah)",
            Self::SyncTampered => "Paket sinkronisasi diubah (autentikasi gagal); tidak didekripsi",
            Self::SyncInvalidData => "Data sinkronisasi tidak valid: {detail}",
            Self::SyncDatabase => "Kesalahan database: {detail}",
            Self::SyncIo => "Baca/tulis gagal: {detail}",
            Self::SyncStorage => "Kesalahan penyimpanan: {detail}",
            Self::SyncRateLimited => {
                "{service} membatasi kecepatan permintaan; coba lagi dalam {wait}"
            }
            Self::SyncLocalChanged => {
                "Data lokal berubah selama sinkronisasi; akan sinkron lagi sebentar"
            }
            Self::SyncNotConfigured => "Belum ada penyimpanan yang terhubung",
            Self::SyncInternal => "Kesalahan internal: {detail}",
            Self::StorageConflict => "Data cloud diubah orang lain",
            Self::StorageTimeout => "Baca/tulis penyimpanan timeout",
            Self::StorageUnavailable => "Layanan penyimpanan sementara tidak tersedia: {detail}",
            Self::StorageIo => "Baca/tulis penyimpanan gagal: {detail}",
            Self::LoginDenied => "Anda membatalkan otorisasi di browser, jadi tidak masuk",
            Self::LoginProvider => "Microsoft mengembalikan kesalahan: {detail}",
            Self::LoginTimeout => {
                "Masuk tidak selesai dalam 5 menit dan penungguan berhenti; Anda dapat masuk lagi"
            }
            Self::LoginCancelled => "Masuk dibatalkan",
            Self::LoginListen => {
                "Tidak dapat mulai mendengarkan callback masuk di komputer ini: {detail}"
            }
            Self::LoginBrowser => "Tidak dapat membuka browser sistem: {detail}",
            Self::LoginNetwork => {
                "Tidak dapat mencapai layanan masuk Microsoft (jaringan mati atau proksi tidak tersedia): {detail}"
            }
            Self::LoginExchange => "{detail}",
            Self::LoginInvalidClientId => {
                "Format ID klien tidak valid (seharusnya seperti xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx)"
            }
            Self::HistoryInvalidAgent => "Agen tidak diketahui: {detail}",
            Self::HistoryInvalidId => "ID percakapan tidak valid",
            Self::HistoryNotFound => "Riwayat percakapan tidak ada",
            Self::HistoryCorrupt => "Berkas riwayat percakapan rusak: {detail}",
            Self::HistoryIo => "Gagal membaca atau menulis riwayat percakapan: {detail}",
            Self::X11Refused => "Server menolak permintaan penerusan X11",
            Self::X11NoReply => "Server tidak membalas permintaan penerusan X11: {detail}",
            Self::X11NoLocal => "Tidak ada X server yang dapat dipakai di komputer ini ({display})",
            Self::X11NoDisplay => {
                "Tidak ada X server di komputer ini (variabel DISPLAY tidak diatur)"
            }
            Self::X11Rejected => "X server lokal ({display}) menolak koneksi: {reason}",
            Self::X11Timeout => "Menghubungkan ke X server lokal ({display}) timeout",
            Self::X11Untrusted => {
                "Socket X server lokal ({display}) milik pengguna lain; koneksi diputus"
            }
            Self::X11Launch => "Tidak dapat memulai X server lokal: {detail}",
            Self::X11UnknownCookie => {
                "Menerima koneksi X11 yang autentikasinya bukan milik terminal mana pun; ditolak"
            }
            Self::X11BadSetup => {
                "Paket setup koneksi X11 tidak valid, terlalu besar, atau timeout; ditutup"
            }
            Self::X11TooMany => {
                "Terlalu banyak koneksi X11 terbuka sekaligus; koneksi baru ditolak"
            }
            Self::X11NotRegistered => {
                "Tidak dapat mendaftarkan penerusan X11 untuk terminal ini: {detail}"
            }
            Self::AgentNotFound => "Agen tidak ditemukan: {detail}",
            Self::AgentStartFailed => "Gagal memulai agen: {detail}",
            Self::AgentTransport => "Kesalahan komunikasi agen: {detail}",
            Self::AgentBusy => "Giliran sebelumnya belum selesai",
            Self::ZmodemInvalidDirectory => "Folder unduhan terpilih tidak dapat diakses",
            Self::ZmodemFileTooLarge => {
                "Berkas {name} ({size} byte) berukuran 4 GiB atau lebih, yang tidak didukung ZMODEM"
            }
            Self::ZmodemInsufficientDiskSpace => {
                "Ruang disk tidak cukup di folder unduhan ({name} memerlukan {required} byte, tersedia {available} byte)"
            }
            Self::ZmodemExceededDeclaredSize => {
                "Remote mengirim data lebih banyak daripada ukuran berkas terdeklarasi ({name}, dideklarasikan {declared} byte); transfer dibatalkan"
            }
            Self::ZmodemExceededUnknownSizeLimit => {
                "Berkas tanpa ukuran terdeklarasi dibatasi ke {limit} ({name}); transfer dibatalkan"
            }
            Self::ZmodemSizeMismatch => {
                "Berkas {name} berakhir dengan ukuran tidak cocok (dideklarasikan {expected} byte, diterima {actual} byte)"
            }
            Self::ZmodemTooManyRetries => "Terlalu banyak percobaan ulang atau timeout ZMODEM",
            Self::ZmodemIdleTimeout => "Transfer ZMODEM timeout tanpa progres",
            Self::ZmodemDisconnected => "Sesi terputus selama transfer ZMODEM",
            Self::ZmodemWriteFailed => "Gagal menulis data ZMODEM ke sesi remote",
            Self::ZmodemRemoteFileError => "Remote melaporkan kesalahan I/O berkas",
            Self::ZmodemProtocolRejected => "Remote tidak menerima permintaan transfer berkas",
            Self::ZmodemLocalReadFailed => "Gagal membaca berkas lokal {name}: {detail}",
            Self::ZmodemLocalWriteFailed => "Gagal menulis berkas lokal {name}: {detail}",
            Self::ZmodemFinalizeFailed => "Gagal menyimpan berkas {name}: {detail}",
            Self::ZmodemWorkerStartFailed => "Gagal memulai worker transfer ZMODEM: {detail}",
        }
    }
}

/// 错误码 → 模板。认不得的码返回 `None`，由调用方退回核心库原文。
fn message_for(code: &str) -> Option<CoreErrorMsg> {
    Some(match code {
        "ssh.quick_target_missing_user" => CoreErrorMsg::QuickTargetMissingUser,
        "ssh.quick_target_empty_host" => CoreErrorMsg::QuickTargetEmptyHost,
        "ssh.quick_target_bad_port" => CoreErrorMsg::QuickTargetBadPort,
        "ssh.quick_target_format" => CoreErrorMsg::QuickTargetFormat,
        "ssh.dns_failed" => CoreErrorMsg::DnsFailed,
        "ssh.connect_timeout" => CoreErrorMsg::ConnectTimeout,
        "ssh.proxy_failed" => CoreErrorMsg::ProxyFailed,
        "ssh.hop_failed" => CoreErrorMsg::HopFailed,
        "ssh.connect_failed" => CoreErrorMsg::ConnectFailed,
        "ssh.protocol_error" => CoreErrorMsg::SshProtocolError,
        "ssh.missing_host_key" => CoreErrorMsg::MissingServerKey,
        "ssh.auth_failed" => CoreErrorMsg::AuthFailed,
        "ssh.shell_failed" => CoreErrorMsg::ShellFailed,
        "ssh.x11_forward_failed" => CoreErrorMsg::X11Failed,
        "ssh.sftp_unavailable" => CoreErrorMsg::SftpUnavailableSys,
        "ssh.channel_limit" | "sftp.channel_limit" => CoreErrorMsg::ChannelLimit,
        "store.database_error" => CoreErrorMsg::DatabaseError,
        "store.not_found" => CoreErrorMsg::NotFoundEntity,
        "core.invalid_input" | "sftp.invalid_input" => CoreErrorMsg::InvalidInput,
        "core.internal" | "sftp.internal" => CoreErrorMsg::Internal,
        "store.identity_in_use" => CoreErrorMsg::IdentityInUse,
        "store.proxy_in_use" => CoreErrorMsg::ProxyInUse,
        "store.secret_error" => CoreErrorMsg::SecretError,
        "core.cancelled" => CoreErrorMsg::CoreCancelled,
        "ssh.auth_timeout" => CoreErrorMsg::AuthTimeout,
        "ssh.all_auth_failed" => CoreErrorMsg::AllAuthFailed,
        "ssh.key_load_failed" => CoreErrorMsg::KeyLoadFailed,
        "ssh.agent_unavailable" => CoreErrorMsg::AgentUnavailable,
        "ssh.rsa_sha1_refused" => CoreErrorMsg::RsaSha1Refused,
        "ssh.known_hosts_failed" => CoreErrorMsg::KnownHostsFailed,
        "ssh.host_key_rejected" => CoreErrorMsg::HostKeyRejected,
        "ssh.host_key_changed" => CoreErrorMsg::HostKeyChanged,
        "ssh.host_key_revoked" => CoreErrorMsg::HostKeyRevoked,
        "ssh.host_key_rekey_mismatch" => CoreErrorMsg::HostKeyRekeyMismatch,
        "ssh.no_common_algorithm" => CoreErrorMsg::NoCommonAlgorithm,
        "sftp.replace_failed" => CoreErrorMsg::SftpReplaceFailed,
        "sftp.no_subsystem" => CoreErrorMsg::SftpNoSubsystem,
        "sftp.permission_denied" => CoreErrorMsg::SftpPermissionDenied,
        "sftp.not_found" => CoreErrorMsg::SftpNotFound,
        "sftp.already_exists" => CoreErrorMsg::SftpAlreadyExists,
        "sftp.remote_no_space" => CoreErrorMsg::SftpRemoteNoSpace,
        "sftp.local_no_space" => CoreErrorMsg::SftpLocalNoSpace,
        "sftp.disconnected" => CoreErrorMsg::SftpDisconnected,
        "sftp.non_utf8_name" => CoreErrorMsg::SftpNonUtf8Name,
        "sftp.too_large" => CoreErrorMsg::SftpTooLarge,
        "sftp.remote_status" => CoreErrorMsg::SftpRemoteStatus,
        "sftp.remote_error" => CoreErrorMsg::SftpRemoteError,
        "sftp.local_error" => CoreErrorMsg::SftpLocalError,
        "sftp.target_busy" => CoreErrorMsg::SftpTargetBusy,
        "sftp.rename_target_exists" => CoreErrorMsg::SftpRenameTargetExists,
        "sftp.no_free_name" => CoreErrorMsg::SftpNoFreeName,
        "sftp.cancelled" | "archive.cancelled" => CoreErrorMsg::SftpCancelled,
        "archive.unsafe_entries" => CoreErrorMsg::ArchiveUnsafeEntries,
        "archive.dest_symlink" => CoreErrorMsg::ArchiveDestSymlink,
        "archive.reason" | "sftp.cp_reason" | "core.reason" | "agent.other" => {
            CoreErrorMsg::ReasonOnly
        }
        "sync.format" => CoreErrorMsg::SyncFormat,
        "sync.format_too_new" => CoreErrorMsg::SyncTooNew,
        "sync.format_too_old" => CoreErrorMsg::SyncTooOld,
        "sync.unsupported_kdf" => CoreErrorMsg::SyncUnsupportedKdf,
        "sync.wrong_password" => CoreErrorMsg::SyncWrongPassword,
        "sync.tampered" => CoreErrorMsg::SyncTampered,
        "sync.invalid_data" => CoreErrorMsg::SyncInvalidData,
        "sync.database" => CoreErrorMsg::SyncDatabase,
        "sync.io" => CoreErrorMsg::SyncIo,
        "sync.storage" => CoreErrorMsg::SyncStorage,
        "sync.rate_limited" => CoreErrorMsg::SyncRateLimited,
        "sync.local_changed" => CoreErrorMsg::SyncLocalChanged,
        "sync.not_configured" => CoreErrorMsg::SyncNotConfigured,
        "sync.internal" => CoreErrorMsg::SyncInternal,
        "storage.conflict" => CoreErrorMsg::StorageConflict,
        "storage.timeout" => CoreErrorMsg::StorageTimeout,
        "storage.unavailable" => CoreErrorMsg::StorageUnavailable,
        "storage.io" => CoreErrorMsg::StorageIo,
        "sync.auth_failed" => CoreErrorMsg::SyncStorage,
        "storage.auth_failed" => CoreErrorMsg::StorageIo,
        "login.denied" => CoreErrorMsg::LoginDenied,
        "login.provider" => CoreErrorMsg::LoginProvider,
        "login.timeout" => CoreErrorMsg::LoginTimeout,
        "login.cancelled" => CoreErrorMsg::LoginCancelled,
        "login.listen" => CoreErrorMsg::LoginListen,
        "login.browser" => CoreErrorMsg::LoginBrowser,
        "login.network" => CoreErrorMsg::LoginNetwork,
        "login.exchange" => CoreErrorMsg::LoginExchange,
        "login.invalid_client_id" => CoreErrorMsg::LoginInvalidClientId,
        "history.invalid_agent" => CoreErrorMsg::HistoryInvalidAgent,
        "history.invalid_id" => CoreErrorMsg::HistoryInvalidId,
        "history.not_found" => CoreErrorMsg::HistoryNotFound,
        "history.corrupt" => CoreErrorMsg::HistoryCorrupt,
        "history.io" => CoreErrorMsg::HistoryIo,
        "x11f.server_refused" => CoreErrorMsg::X11Refused,
        "x11f.server_no_reply" => CoreErrorMsg::X11NoReply,
        "x11f.no_local_x_server" => CoreErrorMsg::X11NoLocal,
        "x11f.no_x_display" => CoreErrorMsg::X11NoDisplay,
        "x11f.local_x_server_rejected" => CoreErrorMsg::X11Rejected,
        "x11f.local_x_server_timeout" => CoreErrorMsg::X11Timeout,
        "x11f.local_x_server_untrusted" => CoreErrorMsg::X11Untrusted,
        "x11f.launch_failed" => CoreErrorMsg::X11Launch,
        "x11f.unknown_cookie" => CoreErrorMsg::X11UnknownCookie,
        "x11f.bad_setup" => CoreErrorMsg::X11BadSetup,
        "x11f.too_many_channels" => CoreErrorMsg::X11TooMany,
        "x11f.not_registered" => CoreErrorMsg::X11NotRegistered,

        "storage.rate_limited" => CoreErrorMsg::SyncRateLimited,
        "agent.not_found" => CoreErrorMsg::AgentNotFound,
        "agent.start_failed" => CoreErrorMsg::AgentStartFailed,
        "agent.transport" => CoreErrorMsg::AgentTransport,
        "agent.busy" => CoreErrorMsg::AgentBusy,
        "zmodem.invalid_directory" => CoreErrorMsg::ZmodemInvalidDirectory,
        "zmodem.file_too_large" => CoreErrorMsg::ZmodemFileTooLarge,
        "zmodem.insufficient_disk_space" => CoreErrorMsg::ZmodemInsufficientDiskSpace,
        "zmodem.exceeded_declared_size" => CoreErrorMsg::ZmodemExceededDeclaredSize,
        "zmodem.exceeded_unknown_size_limit" => CoreErrorMsg::ZmodemExceededUnknownSizeLimit,
        "zmodem.size_mismatch" => CoreErrorMsg::ZmodemSizeMismatch,
        "zmodem.too_many_retries" => CoreErrorMsg::ZmodemTooManyRetries,
        "zmodem.idle_timeout" => CoreErrorMsg::ZmodemIdleTimeout,
        "zmodem.disconnected" => CoreErrorMsg::ZmodemDisconnected,
        "zmodem.write_failed" => CoreErrorMsg::ZmodemWriteFailed,
        "zmodem.remote_file_error" => CoreErrorMsg::ZmodemRemoteFileError,
        "zmodem.protocol_rejected" => CoreErrorMsg::ZmodemProtocolRejected,
        "zmodem.local_read_failed" => CoreErrorMsg::ZmodemLocalReadFailed,
        "zmodem.local_write_failed" => CoreErrorMsg::ZmodemLocalWriteFailed,
        "zmodem.finalize_failed" => CoreErrorMsg::ZmodemFinalizeFailed,
        "zmodem.worker_start_failed" => CoreErrorMsg::ZmodemWorkerStartFailed,
        _ => return None,
    })
}

/// 核心错误 → 当前界面语言的一句话。
///
/// 错误码认得就把模板填好后返回；认不得、或者模板缺少对应参数，都退回核心库的
/// `Display` 原文——上屏中文也比露出一行 `{path}` 或丢掉细节强。
pub(crate) fn error_text<E: ErrorWithCode>(err: &E) -> String {
    error_text_in(current(), err)
}

/// 指定语言生成文案（测试用；界面走 [`error_text`] 读当前语言）。
pub(crate) fn error_text_in<E: ErrorWithCode + ?Sized>(lang: Lang, err: &E) -> String {
    let Some(msg) = message_for(err.code()) else {
        return err.to_string();
    };
    let template = match lang {
        Lang::Zh => msg.zh(),
        Lang::En => msg.en(),
        Lang::Id => msg.id(),
    };
    let mut params = err.params();
    localize_params(lang, err, &mut params);
    fill(template, &params).unwrap_or_else(|| err.to_string())
}

/// 一条 [`Reason`] 当前语言的整句（不带"输入不合法："这类前缀）。表单旁边只显示原因时用。
pub(crate) fn reason_text(reason: &zeeterm_core::error::Reason) -> String {
    reason_text_in(current(), reason)
}

/// 同上，`None` 还是 `None`。
pub(crate) fn reason_text_opt(reason: Option<&zeeterm_core::error::Reason>) -> Option<String> {
    reason.map(reason_text)
}

pub(crate) fn reason_text_in(lang: Lang, reason: &zeeterm_core::error::Reason) -> String {
    if lang == Lang::Id {
        let mut params = vec![("reason", reason.key().to_owned())];
        params.extend(reason.params().iter().cloned());
        for (name, inner) in reason.causes() {
            params.push((name, error_text_in(lang, inner)));
        }
        if let Some(sentence) = crate::reason_text::sentence_id(reason.key(), &params) {
            return sentence;
        }
    }
    if lang == Lang::En {
        let mut params = vec![("reason", reason.key().to_owned())];
        params.extend(reason.params().iter().cloned());
        for (name, inner) in reason.causes() {
            params.push((name, error_text_in(lang, inner)));
        }
        if let Some(sentence) = crate::reason_text::sentence(reason.key(), &params) {
            return sentence;
        }
    }
    reason.zh().to_owned()
}

/// 把参数里"要按语言出词"的几项换成当前语言：`Reason` 的整句、`NotFound` 的对象名、`Hop` 的
/// 步骤和内层错误。用户数据（路径、主机名……）和第三方库 / 系统错误原文不动。
fn localize_params<E: ErrorWithCode + ?Sized>(
    lang: Lang,
    err: &E,
    params: &mut Vec<(&'static str, String)>,
) {
    fn get<'a>(params: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
        params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
    fn set(params: &mut [(&'static str, String)], name: &str, value: String) {
        if let Some(slot) = params.iter_mut().find(|(key, _)| *key == name) {
            slot.1 = value;
        }
    }

    // 原因里的内层错误（`Reason::caused_by`）：按当前语言生成整句，英文模板里用 `{cause}` 等占位。
    for (name, inner) in err.causes() {
        let text = error_text_in(lang, inner);
        match params.iter_mut().find(|(key, _)| *key == name) {
            Some(slot) => slot.1 = text,
            None => params.push((name, text)),
        }
    }
    if lang == Lang::En && matches!(err.code(), "ssh.host_key_changed" | "ssh.host_key_revoked") {
        let source = get(params, "source").unwrap_or_default().to_owned();
        let path = get(params, "source_path").unwrap_or_default().to_owned();
        let hint = get(params, "forget_hint").unwrap_or_default().to_owned();
        set(params, "stored_in", host_key_stored_in_en(&source, &path));
        set(params, "advice", host_key_advice_en(&source, &hint));
    }
    if lang == Lang::Id && matches!(err.code(), "ssh.host_key_changed" | "ssh.host_key_revoked") {
        let source = get(params, "source").unwrap_or_default().to_owned();
        let path = get(params, "source_path").unwrap_or_default().to_owned();
        let hint = get(params, "forget_hint").unwrap_or_default().to_owned();
        set(params, "stored_in", host_key_stored_in_id(&source, &path));
        set(params, "advice", host_key_advice_id(&source, &hint));
    }
    if matches!(err.code(), "sync.rate_limited" | "storage.rate_limited")
        && let Some(secs) = get(params, "secs").and_then(|secs| secs.parse::<u64>().ok())
    {
        params.push(("wait", wait_text(lang, secs)));
    }
    if lang == Lang::En
        && let Some(key) = get(params, "reason")
        && let Some(sentence) = crate::reason_text::sentence(key, params)
    {
        set(params, "detail", sentence.clone());
        set(params, "message", sentence);
    }
    if lang == Lang::Id
        && let Some(key) = get(params, "reason")
        && let Some(sentence) = crate::reason_text::sentence_id(key, params)
    {
        set(params, "detail", sentence.clone());
        set(params, "message", sentence);
    }
    if err.code() == "store.not_found"
        && let Some(noun) = get(params, "entity").map(|key| entity_noun(lang, key))
    {
        set(params, "entity", noun);
    }
    if lang == Lang::En && err.code() == "ssh.all_auth_failed" {
        let agent = get(params, "agent").map(str::to_owned);
        let key = get(params, "key").map(str::to_owned);
        let tried = tried_methods_en(
            get(params, "tried_codes").unwrap_or_default(),
            agent.as_deref(),
            key.as_deref(),
        );
        let offered = offered_methods_en(get(params, "remaining_codes").unwrap_or_default());
        set(params, "tried", tried);
        set(params, "remaining", offered);
    }
    if lang == Lang::Id && err.code() == "ssh.all_auth_failed" {
        let agent = get(params, "agent").map(str::to_owned);
        let key = get(params, "key").map(str::to_owned);
        let tried = tried_methods_id(
            get(params, "tried_codes").unwrap_or_default(),
            agent.as_deref(),
            key.as_deref(),
        );
        let offered = offered_methods_id(get(params, "remaining_codes").unwrap_or_default());
        set(params, "tried", tried);
        set(params, "remaining", offered);
    }
    if let Some(cause) = err.cause() {
        let inner = error_text_in(lang, cause);
        let stage_msg = match get(params, "stage") {
            Some("handshake") => ExtraMsg::StageHandshake,
            Some("tunnel") => ExtraMsg::StageTunnel,
            _ => ExtraMsg::StageConnect,
        };
        let stage = fill(
            pick(lang, &stage_msg),
            &[("via", get(params, "via").unwrap_or_default().to_owned())],
        )
        .unwrap_or_default();
        let detail = fill(
            pick(lang, &ExtraMsg::HopDetail),
            &[("stage", stage), ("inner", inner)],
        )
        .unwrap_or_default();
        set(params, "detail", detail);
    }
}

/// "还要等多久"：中文逐字等于核心的 `wait_text`，英文和印尼文按同样的进位规则。
fn wait_text(lang: Lang, secs: u64) -> String {
    match lang {
        Lang::Zh => zeeterm_core::sync::storage::wait_text(secs),
        Lang::Id => {
            if secs < 60 {
                format!("sekitar {} detik", secs.max(1))
            } else if secs <= 2 * 3600 {
                format!("sekitar {} menit", secs.div_ceil(60))
            } else {
                format!("sekitar {} jam", secs.div_ceil(3600))
            }
        }
        Lang::En => {
            if secs < 60 {
                let n = secs.max(1);
                format!("about {n} second{}", if n == 1 { "" } else { "s" })
            } else if secs <= 2 * 3600 {
                let n = secs.div_ceil(60);
                format!("about {n} minute{}", if n == 1 { "" } else { "s" })
            } else {
                let n = secs.div_ceil(3600);
                format!("about {n} hour{}", if n == 1 { "" } else { "s" })
            }
        }
    }
}

/// 主机密钥旧记录在哪儿（`HostKeySource` 的参数 → 英文）。
fn host_key_stored_in_en(source: &str, path: &str) -> String {
    if source == "system" {
        format!("the system file {path} (read-only for us)")
    } else {
        "ZeeTerm's own known_hosts".to_owned()
    }
}

fn host_key_stored_in_id(source: &str, path: &str) -> String {
    if source == "system" {
        format!("berkas sistem {path} (read-only untuk kami)")
    } else {
        "known_hosts ZeeTerm sendiri".to_owned()
    }
}

/// 主机密钥变化时的处理建议（英文）。
fn host_key_advice_en(source: &str, hint: &str) -> String {
    if source == "system" {
        format!(
            "This old record is in a read-only system file that we cannot change. After confirming the server changed its key, run this on the command line:\n  {hint}"
        )
    } else {
        "If you are sure the server changed its key, open the host's Advanced settings and click \"Clear Saved Fingerprint\"".to_owned()
    }
}

fn host_key_advice_id(source: &str, hint: &str) -> String {
    if source == "system" {
        format!(
            "Catatan lama ini ada di berkas sistem read-only yang tidak dapat kami ubah. Setelah memastikan server memang mengganti kuncinya, jalankan ini di baris perintah:\n  {hint}"
        )
    } else {
        "Bila Anda yakin server mengganti kuncinya, buka pengaturan Lanjutan host dan klik \"Bersihkan Sidik Jari Tersimpan\"".to_owned()
    }
}

/// X11 失败写进终端的那一行（不含颜色）：`X11: <原因和怎么办>`，跟随界面语言。
/// 启动时用 [`zeeterm_core::x11::set_notice_renderer`] 装给核心库。
pub(crate) fn x11_notice_line(failure: &zeeterm_core::x11::X11Failure) -> String {
    let advice = match current() {
        Lang::Zh => failure.advice(),
        Lang::En => x11_advice_en(failure),
        Lang::Id => x11_advice_id(failure),
    };
    fill(pick(current(), &ExtraMsg::X11Notice), &[("advice", advice)]).unwrap_or_default()
}

fn x11_advice_en(failure: &zeeterm_core::x11::X11Failure) -> String {
    let mut params = failure.params();
    for (name, inner) in failure.causes() {
        let text = error_text_in(Lang::En, inner);
        match params.iter_mut().find(|(key, _)| *key == name) {
            Some(slot) => slot.1 = text,
            None => params.push((name, text)),
        }
    }
    let get = |name: &str| {
        params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let detail = get("detail");
    let display = get("display");
    match ErrorWithCode::code(failure) {
        "x11f.server_refused" => "The server did not agree to X11 forwarding. Set X11Forwarding yes in the server's sshd_config and install xauth; opened as a plain terminal.".to_owned(),
        "x11f.server_no_reply" => format!("The server did not reply to the X11 forwarding request ({detail}); opened as a plain terminal."),
        "x11f.no_local_x_server" => {
            let tail = if get("installable") == "1" {
                "You can install VcXsrv in one click in Settings, "
            } else {
                ""
            };
            if cfg!(unix) {
                format!("There is no usable X server on this computer (connecting to {display} failed). {tail}Make sure the X server of the current desktop session (Xorg or Xwayland) is running and the DISPLAY variable points to it, then reconnect.")
            } else {
                format!("There is no usable X server on this computer (connecting to {display} failed). {tail}or start an X server such as X410 / MobaXterm first and reconnect.")
            }
        }
        "x11f.no_x_display" => "There is no X server on this computer (the DISPLAY variable is not set). On Linux an X server is provided by Xwayland (Wayland desktops) or Xorg; a pure Wayland session without Xwayland, or a headless SSH login, has none. Opened as a plain terminal.".to_owned(),
        "x11f.local_x_server_rejected" => {
            let passthrough = get("passthrough") == "1";
            let hint = match (cfg!(unix), passthrough) {
                (true, true) => "ZeeTerm did not find authentication data for this display in the authority file (XAUTHORITY or ~/.Xauthority): make sure XAUTHORITY points to the current session's authority file, or allow the current user with xhost (for example xhost +SI:localuser:$USER).",
                (true, false) => "The authentication data for this display in the authority file was rejected: make sure XAUTHORITY points to the current session's authority file.",
                (false, true) => "This is an X server you started yourself, so ZeeTerm cannot get its authentication data: turn off access control in its settings (for example tick Disable access control in VcXsrv), or configure authentication and try again.",
                (false, false) => "Close it and let ZeeTerm start a new one.",
            };
            format!("The local X server ({display}) rejected the connection ({}). {hint}", get("reason"))
        }
        "x11f.local_x_server_timeout" => format!("Connecting to the local X server ({display}) timed out; make sure it is running and not blocked by a firewall."),
        "x11f.local_x_server_untrusted" => format!("The socket of the local X server ({display}) belongs to another user (and is not root), so the connection was dropped to avoid handing your authentication data to someone else. Make sure this display number is served by an X server in your own session; if another user owns it, use a different display number. Opened as a plain terminal."),
        "x11f.launch_failed" => format!("Could not start the local X server: {detail}. Opened as a plain terminal."),
        "x11f.unknown_cookie" => "The authentication data of an X11 connection from the remote side is wrong, so it was refused (another terminal may have been closed).".to_owned(),
        "x11f.bad_setup" => "An X11 connection from the remote side had an invalid setup or timed out, so it was closed.".to_owned(),
        "x11f.too_many_channels" => "Too many X11 connections are open at once; the new connection was refused.".to_owned(),
        "x11f.not_registered" => format!("Could not enable X11 forwarding for this terminal: {detail}. Opened as a plain terminal."),
        _ => failure.advice(),
    }
}

fn x11_advice_id(failure: &zeeterm_core::x11::X11Failure) -> String {
    let mut params = failure.params();
    for (name, inner) in failure.causes() {
        let text = error_text_in(Lang::Id, inner);
        match params.iter_mut().find(|(key, _)| *key == name) {
            Some(slot) => slot.1 = text,
            None => params.push((name, text)),
        }
    }
    let get = |name: &str| {
        params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let detail = get("detail");
    let display = get("display");
    match ErrorWithCode::code(failure) {
        "x11f.server_refused" => "Server tidak menyetujui penerusan X11. Atur X11Forwarding yes di sshd_config server dan pasang xauth; dibuka sebagai terminal biasa.".to_owned(),
        "x11f.server_no_reply" => format!("Server tidak membalas permintaan penerusan X11 ({detail}); dibuka sebagai terminal biasa."),
        "x11f.no_local_x_server" => {
            let tail = if get("installable") == "1" {
                "Anda dapat memasang VcXsrv sekali klik di Pengaturan, "
            } else {
                ""
            };
            if cfg!(unix) {
                format!("Tidak ada X server yang dapat dipakai di komputer ini (menghubungkan ke {display} gagal). {tail}Pastikan X server sesi desktop saat ini (Xorg atau Xwayland) berjalan dan variabel DISPLAY menunjuknya, lalu sambungkan kembali.")
            } else {
                format!("Tidak ada X server yang dapat dipakai di komputer ini (menghubungkan ke {display} gagal). {tail}atau mulai X server seperti X410 / MobaXterm dulu lalu sambungkan kembali.")
            }
        }
        "x11f.no_x_display" => "Tidak ada X server di komputer ini (variabel DISPLAY tidak diatur). Di Linux X server disediakan Xwayland (desktop Wayland) atau Xorg; sesi Wayland murni tanpa Xwayland, atau login SSH headless, tidak punya. Dibuka sebagai terminal biasa.".to_owned(),
        "x11f.local_x_server_rejected" => {
            let passthrough = get("passthrough") == "1";
            let hint = match (cfg!(unix), passthrough) {
                (true, true) => "ZeeTerm tidak menemukan data autentikasi untuk display ini dalam berkas authority (XAUTHORITY atau ~/.Xauthority): pastikan XAUTHORITY menunjuk berkas authority sesi saat ini, atau izinkan pengguna saat ini dengan xhost (misalnya xhost +SI:localuser:$USER).",
                (true, false) => "Data autentikasi untuk display ini dalam berkas authority ditolak: pastikan XAUTHORITY menunjuk berkas authority sesi saat ini.",
                (false, true) => "Ini X server yang Anda mulai sendiri, jadi ZeeTerm tidak dapat memperoleh data autentikasinya: matikan kontrol akses di pengaturannya (misalnya centang Disable access control di VcXsrv), atau konfigurasikan autentikasi dan coba lagi.",
                (false, false) => "Tutup dan biarkan ZeeTerm memulai yang baru.",
            };
            format!("X server lokal ({display}) menolak koneksi ({}). {hint}", get("reason"))
        }
        "x11f.local_x_server_timeout" => format!("Menghubungkan ke X server lokal ({display}) timeout; pastikan berjalan dan tidak diblokir firewall."),
        "x11f.local_x_server_untrusted" => format!("Socket X server lokal ({display}) milik pengguna lain (dan bukan root), jadi koneksi diputus agar data autentikasi Anda tidak diberikan ke orang lain. Pastikan nomor display ini dilayani X server di sesi Anda sendiri; bila pengguna lain yang memilikinya, pakai nomor display lain. Dibuka sebagai terminal biasa."),
        "x11f.launch_failed" => format!("Tidak dapat memulai X server lokal: {detail}. Dibuka sebagai terminal biasa."),
        "x11f.unknown_cookie" => "Data autentikasi koneksi X11 dari sisi remote salah, jadi ditolak (terminal lain mungkin sudah ditutup).".to_owned(),
        "x11f.bad_setup" => "Koneksi X11 dari sisi remote memiliki setup tidak valid atau timeout, jadi ditutup.".to_owned(),
        "x11f.too_many_channels" => "Terlalu banyak koneksi X11 terbuka sekaligus; koneksi baru ditolak.".to_owned(),
        "x11f.not_registered" => format!("Tidak dapat mengaktifkan penerusan X11 untuk terminal ini: {detail}. Dibuka sebagai terminal biasa."),
        _ => failure.advice(),
    }
}

/// 在一张 `Msg` 表里按语言取词。
fn pick(lang: Lang, msg: &impl Msg) -> &'static str {
    match lang {
        Lang::Zh => msg.zh(),
        Lang::En => msg.en(),
        Lang::Id => msg.id(),
    }
}

/// `AllAuthFailed` 里"试过哪些方法"的英文（`\u{1f}` 分隔的稳定代码 → 一句话）；用户数据（私钥文件名）原样保留。
pub(crate) fn tried_methods_en(codes: &str, agent: Option<&str>, key: Option<&str>) -> String {
    if codes.is_empty() {
        return "no method could be tried".to_owned();
    }
    codes
        .split('\u{1f}')
        .map(|code| match code.split_once(':') {
            Some(("key_file", name)) => format!("private key ({name})"),
            Some(("key_error", name)) => match key {
                Some(reason) => format!("private key ({name}: {reason})"),
                None => format!("private key ({name}: the exchange with the server failed)"),
            },
            Some(("keyboard_rounds", rounds)) => {
                format!("keyboard-interactive (more than {rounds} rounds)")
            }
            _ => match code {
                "key_file" => "private key (<key file>)".to_owned(),
                "key_vault" => "private key (the key stored in the vault)".to_owned(),
                "key_error" => match key {
                    Some(reason) => format!("private key ({reason})"),
                    None => "private key (the exchange with the server failed)".to_owned(),
                },
                "key_missing" => "private key (none configured for this host)".to_owned(),
                "agent_rejected" => "ssh-agent (none of its keys were accepted)".to_owned(),
                "agent_no_keys" => "ssh-agent (no usable keys)".to_owned(),
                "agent_error" => match agent {
                    Some(reason) => format!("ssh-agent ({reason})"),
                    None => "ssh-agent (not usable)".to_owned(),
                },
                "password" => "password".to_owned(),
                "keyboard_interactive" => "keyboard-interactive".to_owned(),
                other => other.to_owned(),
            },
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn tried_methods_id(codes: &str, agent: Option<&str>, key: Option<&str>) -> String {
    if codes.is_empty() {
        return "tidak ada metode yang dapat dicoba".to_owned();
    }
    codes
        .split('\u{1f}')
        .map(|code| match code.split_once(':') {
            Some(("key_file", name)) => format!("private key ({name})"),
            Some(("key_error", name)) => match key {
                Some(reason) => format!("private key ({name}: {reason})"),
                None => format!("private key ({name}: pertukaran dengan server gagal)"),
            },
            Some(("keyboard_rounds", rounds)) => {
                format!("keyboard-interactive (lebih dari {rounds} putaran)")
            }
            _ => match code {
                "key_file" => "private key (<berkas kunci>)".to_owned(),
                "key_vault" => "private key (kunci yang disimpan di vault)".to_owned(),
                "key_error" => match key {
                    Some(reason) => format!("private key ({reason})"),
                    None => "private key (pertukaran dengan server gagal)".to_owned(),
                },
                "key_missing" => {
                    "private key (tidak ada yang dikonfigurasi untuk host ini)".to_owned()
                }
                "agent_rejected" => "ssh-agent (tidak satu pun kuncinya diterima)".to_owned(),
                "agent_no_keys" => "ssh-agent (tidak ada kunci yang dapat dipakai)".to_owned(),
                "agent_error" => match agent {
                    Some(reason) => format!("ssh-agent ({reason})"),
                    None => "ssh-agent (tidak dapat dipakai)".to_owned(),
                },
                "password" => "kata sandi".to_owned(),
                "keyboard_interactive" => "keyboard-interactive".to_owned(),
                other => other.to_owned(),
            },
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `AllAuthFailed` 里"服务器还支持哪些方法"的英文。
pub(crate) fn offered_methods_en(codes: &str) -> String {
    if codes.is_empty() {
        return "none declared".to_owned();
    }
    codes
        .split('\u{1f}')
        .map(|code| match code {
            "publickey" => "public key",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn offered_methods_id(codes: &str) -> String {
    if codes.is_empty() {
        return "tidak ada yang dinyatakan".to_owned();
    }
    codes
        .split('\u{1f}')
        .map(|code| match code {
            "publickey" => "kunci publik",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `NotFound` 的对象名（核心给的是稳定英文标识）。认不得的标识原样显示。
fn entity_noun(lang: Lang, key: &str) -> String {
    let msg = match key {
        "group" => ExtraMsg::EntityGroup,
        "host" => ExtraMsg::EntityHost,
        "identity" => ExtraMsg::EntityIdentity,
        "proxy" => ExtraMsg::EntityProxy,
        "port_forward" => ExtraMsg::EntityPortForward,
        "ai_endpoint" => ExtraMsg::EntityAiEndpoint,
        other => return other.to_owned(),
    };
    pick(lang, &msg).to_owned()
}

/// 不属于某一个错误码的几段词：`NotFound` 的对象名、拨号链某一跳出错的步骤、整句的拼法。
#[derive(Clone, Copy)]
enum ExtraMsg {
    EntityGroup,
    EntityHost,
    EntityIdentity,
    EntityProxy,
    EntityPortForward,
    EntityAiEndpoint,
    StageConnect,
    StageHandshake,
    StageTunnel,
    HopDetail,
    X11Notice,
}

impl Msg for ExtraMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::EntityGroup => "分组",
            Self::EntityHost => "主机",
            Self::EntityIdentity => "凭据",
            Self::EntityProxy => "代理",
            Self::EntityPortForward => "端口转发",
            Self::EntityAiEndpoint => "ZeePilot 接口",
            Self::StageConnect => "连接",
            Self::StageHandshake => "SSH 握手或认证",
            Self::StageTunnel => "经跳板机 {via} 打开转发通道",
            Self::HopDetail => "{stage}失败：{inner}",
            Self::X11Notice => "X11：{advice}",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::EntityGroup => "group",
            Self::EntityHost => "host",
            Self::EntityIdentity => "credential",
            Self::EntityProxy => "proxy",
            Self::EntityPortForward => "port forward",
            Self::EntityAiEndpoint => "ZeePilot endpoint",
            Self::StageConnect => "Connection",
            Self::StageHandshake => "SSH handshake or authentication",
            Self::StageTunnel => "Opening a forwarding channel through jump host {via}",
            Self::HopDetail => "{stage} failed: {inner}",
            Self::X11Notice => "X11: {advice}",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::EntityGroup => "grup",
            Self::EntityHost => "host",
            Self::EntityIdentity => "kredensial",
            Self::EntityProxy => "proksi",
            Self::EntityPortForward => "penerusan port",
            Self::EntityAiEndpoint => "Endpoint ZeePilot",
            Self::StageConnect => "Koneksi",
            Self::StageHandshake => "Handshake atau autentikasi SSH",
            Self::StageTunnel => "Membuka kanal penerusan lewat jump host {via}",
            Self::HopDetail => "{stage} gagal: {inner}",
            Self::X11Notice => "X11: {advice}",
        }
    }
}

/// 把 `{key}` 占位符换成参数值；有占位符对不上参数时返回 `None`。
///
/// 参数值里允许出现 `{`（路径、远端消息都可能带），所以不能靠"替换后再看有没有花括号"
/// 判断，而是按占位符逐个查表。
pub(crate) fn fill(template: &str, params: &[(&'static str, String)]) -> Option<String> {
    let mut out = String::with_capacity(template.len() + params.len() * 16);
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = rest[start..].find('}')?;
        let key = &rest[start + 1..start + end];
        let value = params.iter().find(|(name, _)| *name == key)?;
        out.push_str(&value.1);
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod fix3_tests;

#[cfg(test)]
mod tests {
    use std::fmt;

    use zeeterm_core::error::{ErrorWithCode, ZeetermError};
    use zeeterm_core::sftp::error::SftpError;

    use super::{CoreErrorMsg, error_text, error_text_in, fill, message_for};
    use crate::i18n::{Lang, Msg};

    /// 快速连接粘贴 ssh 命令写法时新增的两条原因，中英文都要说清楚是哪一种问题。
    #[test]
    fn quick_connect_ssh_command_errors_read_well_in_all_three_languages() {
        let twice =
            zeeterm_core::model::parse_quick_target("ssh ops@192.0.2.10:22 -p 2222").unwrap_err();
        let option =
            zeeterm_core::model::parse_quick_target("ssh -i key ops@192.0.2.10").unwrap_err();
        let (twice_zh, twice_en) = (
            error_text_in(Lang::Zh, &twice),
            error_text_in(Lang::En, &twice),
        );
        assert!(twice_zh.contains("端口写了两次"), "{twice_zh}");
        assert!(twice_en.contains("port is given twice"), "{twice_en}");
        let twice_id = error_text_in(Lang::Id, &twice);
        assert!(twice_id.contains("Port diberikan dua kali"), "{twice_id}");
        let (option_zh, option_en) = (
            error_text_in(Lang::Zh, &option),
            error_text_in(Lang::En, &option),
        );
        assert!(
            option_zh.contains("'-i'") && option_zh.contains("-p"),
            "{option_zh}"
        );
        assert!(
            option_en.contains("'-i'") && option_en.contains("-p"),
            "{option_en}"
        );
        assert!(
            !option_en.chars().any(|c| ('一'..='鿿').contains(&c)),
            "{option_en}"
        );
        let option_id = error_text_in(Lang::Id, &option);
        assert!(
            option_id.contains("'-i'") && option_id.contains("-p"),
            "{option_id}"
        );
        assert!(
            !option_id.chars().any(|c| ('一'..='鿿').contains(&c)),
            "{option_id}"
        );
    }

    /// 每一条模板都要有两个语言、且不能是空串。
    #[test]
    fn every_template_has_all_three_languages() {
        let all = [
            CoreErrorMsg::QuickTargetMissingUser,
            CoreErrorMsg::QuickTargetEmptyHost,
            CoreErrorMsg::QuickTargetBadPort,
            CoreErrorMsg::QuickTargetFormat,
            CoreErrorMsg::DnsFailed,
            CoreErrorMsg::ConnectTimeout,
            CoreErrorMsg::ProxyFailed,
            CoreErrorMsg::HopFailed,
            CoreErrorMsg::ConnectFailed,
            CoreErrorMsg::SshProtocolError,
            CoreErrorMsg::MissingServerKey,
            CoreErrorMsg::AuthFailed,
            CoreErrorMsg::ShellFailed,
            CoreErrorMsg::X11Failed,
            CoreErrorMsg::SftpUnavailableSys,
            CoreErrorMsg::ChannelLimit,
            CoreErrorMsg::DatabaseError,
            CoreErrorMsg::NotFoundEntity,
            CoreErrorMsg::InvalidInput,
            CoreErrorMsg::Internal,
            CoreErrorMsg::IdentityInUse,
            CoreErrorMsg::ProxyInUse,
            CoreErrorMsg::SecretError,
            CoreErrorMsg::CoreCancelled,
            CoreErrorMsg::AuthTimeout,
            CoreErrorMsg::AllAuthFailed,
            CoreErrorMsg::KeyLoadFailed,
            CoreErrorMsg::AgentUnavailable,
            CoreErrorMsg::RsaSha1Refused,
            CoreErrorMsg::KnownHostsFailed,
            CoreErrorMsg::HostKeyRejected,
            CoreErrorMsg::HostKeyChanged,
            CoreErrorMsg::HostKeyRevoked,
            CoreErrorMsg::HostKeyRekeyMismatch,
            CoreErrorMsg::NoCommonAlgorithm,
            CoreErrorMsg::SftpReplaceFailed,
            CoreErrorMsg::SftpNoSubsystem,
            CoreErrorMsg::SftpPermissionDenied,
            CoreErrorMsg::SftpNotFound,
            CoreErrorMsg::SftpAlreadyExists,
            CoreErrorMsg::SftpRemoteNoSpace,
            CoreErrorMsg::SftpLocalNoSpace,
            CoreErrorMsg::SftpDisconnected,
            CoreErrorMsg::SftpNonUtf8Name,
            CoreErrorMsg::SftpTooLarge,
            CoreErrorMsg::SftpRemoteStatus,
            CoreErrorMsg::SftpRemoteError,
            CoreErrorMsg::SftpLocalError,
            CoreErrorMsg::SftpTargetBusy,
            CoreErrorMsg::SftpRenameTargetExists,
            CoreErrorMsg::SftpNoFreeName,
            CoreErrorMsg::SftpCancelled,
            CoreErrorMsg::ArchiveUnsafeEntries,
            CoreErrorMsg::ArchiveDestSymlink,
            CoreErrorMsg::ReasonOnly,
            CoreErrorMsg::SyncFormat,
            CoreErrorMsg::SyncTooNew,
            CoreErrorMsg::SyncTooOld,
            CoreErrorMsg::SyncUnsupportedKdf,
            CoreErrorMsg::SyncWrongPassword,
            CoreErrorMsg::SyncTampered,
            CoreErrorMsg::SyncInvalidData,
            CoreErrorMsg::SyncDatabase,
            CoreErrorMsg::SyncIo,
            CoreErrorMsg::SyncStorage,
            CoreErrorMsg::SyncRateLimited,
            CoreErrorMsg::SyncLocalChanged,
            CoreErrorMsg::SyncNotConfigured,
            CoreErrorMsg::SyncInternal,
            CoreErrorMsg::StorageConflict,
            CoreErrorMsg::StorageTimeout,
            CoreErrorMsg::StorageUnavailable,
            CoreErrorMsg::StorageIo,
            CoreErrorMsg::LoginDenied,
            CoreErrorMsg::LoginProvider,
            CoreErrorMsg::LoginTimeout,
            CoreErrorMsg::LoginCancelled,
            CoreErrorMsg::LoginListen,
            CoreErrorMsg::LoginBrowser,
            CoreErrorMsg::LoginNetwork,
            CoreErrorMsg::LoginExchange,
            CoreErrorMsg::LoginInvalidClientId,
            CoreErrorMsg::HistoryInvalidAgent,
            CoreErrorMsg::HistoryInvalidId,
            CoreErrorMsg::HistoryNotFound,
            CoreErrorMsg::HistoryCorrupt,
            CoreErrorMsg::HistoryIo,
            CoreErrorMsg::X11Refused,
            CoreErrorMsg::X11NoReply,
            CoreErrorMsg::X11NoLocal,
            CoreErrorMsg::X11NoDisplay,
            CoreErrorMsg::X11Rejected,
            CoreErrorMsg::X11Timeout,
            CoreErrorMsg::X11Untrusted,
            CoreErrorMsg::X11Launch,
            CoreErrorMsg::X11UnknownCookie,
            CoreErrorMsg::X11BadSetup,
            CoreErrorMsg::X11TooMany,
            CoreErrorMsg::X11NotRegistered,
            CoreErrorMsg::AgentNotFound,
            CoreErrorMsg::AgentStartFailed,
            CoreErrorMsg::AgentTransport,
            CoreErrorMsg::AgentBusy,
        ];
        for msg in all {
            assert!(!msg.zh().is_empty(), "{msg:?} 缺中文");
            assert!(!msg.en().is_empty(), "{msg:?} 缺英文");
            assert!(!msg.id().is_empty(), "{msg:?} 缺印尼文");
            // 英文模板里不能再漏中文（参数值可能是中文，那是数据；模板本身必须是英文）。
            assert!(
                !msg.en().chars().any(|ch| {
                    let code = ch as u32;
                    (0x4E00..=0x9FFF).contains(&code)
                }),
                "{msg:?} 的英文模板里有中文"
            );
        }
    }

    /// 中文模板必须和核心库 `Display` 一字不差：语言是中文时，用户看到的和以前完全一样。
    #[test]
    fn chinese_text_matches_the_core_display() {
        let denied = SftpError::PermissionDenied {
            path: "/etc/shadow".into(),
        };
        assert_eq!(error_text_in(Lang::Zh, &denied), denied.to_string());

        let too_large = SftpError::TooLarge {
            path: "/var/log/big".into(),
            size: 4096,
            limit: 1024,
        };
        assert_eq!(error_text_in(Lang::Zh, &too_large), too_large.to_string());

        let no_subsystem = SftpError::NoSubsystem("eof".into());
        assert_eq!(
            error_text_in(Lang::Zh, &no_subsystem),
            no_subsystem.to_string()
        );

        let timeout = ZeetermError::ConnectTimeout {
            host: "web-1".into(),
            port: 22,
            seconds: 10,
        };
        assert_eq!(error_text_in(Lang::Zh, &timeout), timeout.to_string());

        let auth = ZeetermError::AllAuthFailed {
            tried: "password, publickey".into(),
            remaining: "keyboard-interactive".into(),
            tried_codes: "password\u{1f}key_vault".into(),
            remaining_codes: "keyboard-interactive".into(),
            causes: None,
        };
        assert_eq!(error_text_in(Lang::Zh, &auth), auth.to_string());

        let rsa = ZeetermError::RsaSha1Refused {
            key: "id_rsa".into(),
        };
        assert_eq!(error_text_in(Lang::Zh, &rsa), rsa.to_string());

        let changed =
            ZeetermError::HostKeyChanged(Box::new(zeeterm_core::error::HostKeyMismatch {
                host: "web-1".into(),
                port: 22,
                key_type: "ssh-ed25519".into(),
                stored: "SHA256:old".into(),
                presented: "SHA256:new".into(),
                stored_in: "own".into(),
                advice: "clear".into(),
                source: zeeterm_core::error::HostKeySource::Own,
            }));
        assert_eq!(error_text_in(Lang::Zh, &changed), changed.to_string());

        let no_common =
            ZeetermError::NoCommonAlgorithm(Box::new(zeeterm_core::error::NoCommonAlgorithmInfo {
                host: "web-1".into(),
                port: 22,
                kind: "kex".into(),
                ours: "curve25519".into(),
                theirs: "diffie-hellman-group1".into(),
            }));
        assert_eq!(error_text_in(Lang::Zh, &no_common), no_common.to_string());
    }

    /// 英文界面要出英文模板，参数填进去；核心库的中文原文不再出现在文案里。
    #[test]
    fn english_text_uses_the_english_template_with_params() {
        let denied = SftpError::PermissionDenied {
            path: "/etc/shadow".into(),
        };
        let text = error_text_in(Lang::En, &denied);
        assert_eq!(text, "Permission denied: /etc/shadow");
        assert!(!text.contains("没有权限"), "{text}");

        let too_large = SftpError::TooLarge {
            path: "/var/log/big".into(),
            size: 4096,
            limit: 1024,
        };
        assert_eq!(
            error_text_in(Lang::En, &too_large),
            "/var/log/big is 4096 bytes, over the 1024-byte limit"
        );

        let timeout = ZeetermError::ConnectTimeout {
            host: "web-1".into(),
            port: 2222,
            seconds: 10,
        };
        assert_eq!(
            error_text_in(Lang::En, &timeout),
            "Timed out connecting to web-1:2222 (10s)"
        );

        let changed =
            ZeetermError::HostKeyChanged(Box::new(zeeterm_core::error::HostKeyMismatch {
                host: "web-1".into(),
                port: 22,
                key_type: "ssh-ed25519".into(),
                stored: "SHA256:old".into(),
                presented: "SHA256:new".into(),
                stored_in: "own".into(),
                advice: "clear".into(),
                source: zeeterm_core::error::HostKeySource::Own,
            }));
        let text = error_text_in(Lang::En, &changed);
        assert!(
            text.starts_with("The ssh-ed25519 host key fingerprint for web-1:22"),
            "{text}"
        );
        assert!(
            text.contains("SHA256:old") && text.contains("SHA256:new"),
            "{text}"
        );
    }

    /// 默认入口按进程当前语言（测试进程没切过语言 = 中文）。
    #[test]
    fn default_entry_uses_the_current_language() {
        assert_eq!(crate::i18n::current(), Lang::Zh);
        let denied = SftpError::PermissionDenied {
            path: "/etc".into(),
        };
        assert_eq!(error_text(&denied), denied.to_string());
    }

    /// 认不得的错误码退回核心库原文（不能崩、不能丢信息）。
    #[test]
    fn unknown_codes_fall_back_to_the_core_display() {
        struct Unknown;

        impl fmt::Display for Unknown {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "某个新错误的原文")
            }
        }

        impl ErrorWithCode for Unknown {
            fn code(&self) -> &'static str {
                "demo.unknown"
            }
        }

        let err = Unknown;
        assert_eq!(error_text_in(Lang::Zh, &err), "某个新错误的原文");
        assert_eq!(error_text_in(Lang::En, &err), "某个新错误的原文");
    }

    /// 码认得但参数对不上（新库换了参数名）：退回原文，不能露出 `{path}`。
    #[test]
    fn missing_params_fall_back_to_the_core_display() {
        struct Broken;

        impl fmt::Display for Broken {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "没有权限：/etc")
            }
        }

        impl ErrorWithCode for Broken {
            fn code(&self) -> &'static str {
                "sftp.permission_denied"
            }
        }

        assert_eq!(error_text_in(Lang::En, &Broken), "没有权限：/etc");
    }

    #[test]
    fn placeholder_filling_handles_braces_in_values() {
        assert_eq!(
            fill("{path}", &[("path", "C:\\a{b}.txt".to_owned())]),
            Some("C:\\a{b}.txt".to_owned())
        );
        assert_eq!(fill("no params", &[]), Some("no params".to_owned()));
        assert_eq!(fill("{path}", &[("other", "x".to_owned())]), None);
    }

    /// 核心库发出来的码都要有模板：这里把已知的 55 个码列出来（契约清单）。
    #[test]
    fn every_known_code_has_a_template() {
        let codes = [
            "ssh.quick_target_missing_user",
            "ssh.quick_target_empty_host",
            "ssh.quick_target_bad_port",
            "ssh.quick_target_format",
            "ssh.dns_failed",
            "ssh.connect_timeout",
            "ssh.proxy_failed",
            "ssh.hop_failed",
            "ssh.connect_failed",
            "ssh.protocol_error",
            "ssh.missing_host_key",
            "ssh.auth_failed",
            "ssh.shell_failed",
            "ssh.x11_forward_failed",
            "ssh.sftp_unavailable",
            "ssh.channel_limit",
            "store.database_error",
            "store.not_found",
            "core.invalid_input",
            "core.internal",
            "store.identity_in_use",
            "store.proxy_in_use",
            "store.secret_error",
            "core.cancelled",
            "ssh.auth_timeout",
            "ssh.all_auth_failed",
            "ssh.key_load_failed",
            "ssh.agent_unavailable",
            "ssh.rsa_sha1_refused",
            "ssh.known_hosts_failed",
            "ssh.host_key_rejected",
            "ssh.host_key_changed",
            "ssh.host_key_revoked",
            "ssh.host_key_rekey_mismatch",
            "ssh.no_common_algorithm",
            "sftp.replace_failed",
            "sftp.no_subsystem",
            "sftp.channel_limit",
            "sftp.permission_denied",
            "sftp.not_found",
            "sftp.already_exists",
            "sftp.remote_no_space",
            "sftp.local_no_space",
            "sftp.disconnected",
            "sftp.non_utf8_name",
            "sftp.too_large",
            "sftp.remote_status",
            "sftp.remote_error",
            "sftp.local_error",
            "sftp.target_busy",
            "sftp.rename_target_exists",
            "sftp.no_free_name",
            "sftp.cancelled",
            "sftp.invalid_input",
            "sftp.internal",
            "agent.not_found",
            "agent.start_failed",
            "agent.transport",
            "agent.busy",
            "agent.other",
        ];
        assert_eq!(codes.len(), 60, "码清单要跟着契约更新");
        for code in codes {
            assert!(message_for(code).is_some(), "{code} 缺模板");
        }
    }
    fn has_cjk(text: &str) -> bool {
        text.chars()
            .any(|ch| matches!(ch as u32, 0x4E00..=0x9FFF | 0x3000..=0x303F | 0xFF00..=0xFFEF))
    }

    /// 把参数值（第三方 / 系统错误原文，可能是系统语言的）拿掉后，整句不能再有汉字。
    fn english_apart_from(text: &str, data: &[&str]) -> bool {
        let mut rest = text.to_owned();
        for piece in data {
            rest = rest.replace(piece, "");
        }
        !has_cjk(&rest)
    }

    fn param(err: &ZeetermError, name: &str) -> String {
        err.params()
            .into_iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
            .unwrap_or_default()
    }

    /// 每个会上屏的原因 key 都要有英文整句（`TEXT` 是故意不上屏的内部诊断，不要求）。
    #[test]
    fn every_reason_key_has_an_english_sentence() {
        for key in zeeterm_core::error::reason_keys::ALL {
            if *key == zeeterm_core::error::reason_keys::TEXT {
                continue;
            }
            let text = crate::reason_text::english(key).unwrap_or_else(|| panic!("{key} 缺英文"));
            assert!(!text.is_empty() && !has_cjk(text), "{key}: {text}");
        }
    }

    fn database_with_key_file(path: &str) -> (zeeterm_core::store::Database, i64) {
        let db = zeeterm_core::store::Database::open_in_memory().expect("内存库");
        let identity = db
            .identity_save(&zeeterm_core::model::IdentityDraft {
                id: None,
                name: "deploy".to_owned(),
                kind: zeeterm_core::model::IdentityKind::KeyFile,
                key_path: Some(path.to_owned()),
                secret: None,
                passphrase: None,
            })
            .expect("存凭据");
        (db, identity.id)
    }

    /// 公钥安装对话框：不存在的私钥文件，英文界面是完整英文句子，路径参数原样在。
    #[test]
    fn a_missing_private_key_file_reads_as_english_with_its_path() {
        let path = r"C:\keys\no-such-key";
        let (db, id) = database_with_key_file(path);
        let err = db.identity_public_key(id).unwrap_err();
        let text = error_text_in(Lang::En, &err);
        assert!(
            text.starts_with(&format!(
                "Invalid input: Cannot read the private key file {path}: "
            )),
            "{text}"
        );
        // 后面的原因是系统给的错误文本（跟系统语言），不翻译。
        assert!(
            english_apart_from(&text, &[&param(&err, "cause")]),
            "{text}"
        );
        // 中文界面和核心库的中文原文逐字相同。
        assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
    }

    /// 不支持的私钥内容、错误口令：原因整句英文。
    #[test]
    fn unreadable_private_key_content_and_wrong_passphrase_read_as_english() {
        let junk = zeeterm_core::ssh::keygen::public_key_of("not a private key", None).unwrap_err();
        let generated = zeeterm_core::ssh::keygen::generate(
            zeeterm_core::ssh::keygen::KeyAlgorithm::Ed25519,
            "c",
            Some("right"),
        )
        .expect("生成");
        let wrong =
            zeeterm_core::ssh::keygen::public_key_of(&generated.private_openssh, Some("wrong"))
                .unwrap_err();
        for err in [junk, wrong] {
            let text = error_text_in(Lang::En, &err);
            assert!(
                text.starts_with(
                    "Invalid input: Cannot read this private key (wrong passphrase, or not a supported private key format): "
                ),
                "{text}"
            );
            assert!(
                english_apart_from(&text, &[&param(&err, "cause")]),
                "{text}"
            );
            assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
        }
    }

    /// 主机表单保存的校验：名称空、端口 0、地址带空格。
    #[test]
    fn host_form_validation_reads_as_english() {
        use zeeterm_core::model::{AuthMethod, HostDraft, ProxyMode};
        let db = zeeterm_core::store::Database::open_in_memory().expect("内存库");
        let draft = |name: &str, host: &str, port: u16| HostDraft {
            protocol: None,
            id: None,
            group_id: None,
            name: name.to_owned(),
            host: host.to_owned(),
            port,
            username: "ops".to_owned(),
            auth_method: AuthMethod::Password,
            identity_id: None,
            proxy_id: None,
            jump_host_id: None,
            proxy_mode: ProxyMode::None,
            tags: Vec::new(),
            sort: 0,
            legacy_algorithms: false,
        };
        let cases = [
            (
                draft("  ", "192.0.2.7", 22),
                "Invalid input: The host's name cannot be empty",
            ),
            (
                draft("a", "192.0.2.7", 0),
                "Invalid input: The port must be between 1 and 65535",
            ),
            (
                draft("a", "bad host", 22),
                "Invalid input: The address cannot contain whitespace or control characters: only a domain name, IPv4 or IPv6 address is allowed",
            ),
        ];
        for (request, want) in cases {
            let err = db.host_save(&request).unwrap_err();
            assert_eq!(error_text_in(Lang::En, &err), want);
            assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
        }
    }

    /// 带参数的原因：用户数据原样留着，其余是英文。
    #[test]
    fn reasons_with_params_keep_user_data_verbatim() {
        use zeeterm_core::error::{Reason, reason_keys as rk};
        let err = ZeetermError::InvalidInput(
            Reason::new(rk::IDENTITY_NOT_KEY, "（中文原文）").with("name", "生产密钥"),
        );
        assert_eq!(
            error_text_in(Lang::En, &err),
            "Invalid input: Credential \"生产密钥\" is not a private key credential and cannot be used for key authentication"
        );
        // 没有 key 的文字（内部诊断）：两种语言都原样。
        let plain = ZeetermError::Internal("内部断言".into());
        assert_eq!(error_text_in(Lang::En, &plain), "Internal error: 内部断言");
        // key 认得但参数对不上：退回中文原文，不露 `{name}`。
        let broken = ZeetermError::InvalidInput(Reason::new(rk::IDENTITY_NOT_KEY, "（中文原文）"));
        assert_eq!(
            error_text_in(Lang::En, &broken),
            "Invalid input: （中文原文）"
        );
    }

    #[test]
    fn not_found_names_the_thing_in_each_language() {
        use zeeterm_core::error::Entity;
        for entity in [
            Entity::Group,
            Entity::Host,
            Entity::Identity,
            Entity::Proxy,
            Entity::PortForward,
            Entity::AiEndpoint,
        ] {
            let err = ZeetermError::NotFound { entity, id: 3 };
            assert_eq!(error_text_in(Lang::Zh, &err), err.to_string(), "{entity:?}");
            let en = error_text_in(Lang::En, &err);
            assert!(
                en.starts_with("Cannot find ") && en.ends_with("(id=3)"),
                "{en}"
            );
            assert!(!has_cjk(&en), "{en}");
        }
    }

    /// 连接错误：跳点的内层错误按语言逐层生成，不再是预拼好的中文。
    #[test]
    fn hop_errors_are_composed_per_language() {
        use zeeterm_core::error::HopStage;
        let hop = |stage| ZeetermError::Hop {
            index: 1,
            label: "Target web-1".into(),
            stage,
            source: Box::new(ZeetermError::Connect {
                host: "127.0.0.1".into(),
                port: 1,
                tried: "127.0.0.1:1".into(),
                source: std::io::Error::other("refused"),
            }),
        };
        let connect = hop(HopStage::Connect);
        assert_eq!(error_text_in(Lang::Zh, &connect), connect.to_string());
        assert_eq!(
            error_text_in(Lang::En, &connect),
            "Hop 1 (Target web-1): Connection failed: Failed to connect to 127.0.0.1:1 (tried 127.0.0.1:1): refused"
        );
        let tunnel = hop(HopStage::Tunnel {
            via: "jump-1".into(),
        });
        assert_eq!(error_text_in(Lang::Zh, &tunnel), tunnel.to_string());
        assert!(error_text_in(Lang::En, &tunnel).starts_with(
            "Hop 1 (Target web-1): Opening a forwarding channel through jump host jump-1 failed: "
        ));
        let handshake = ZeetermError::Hop {
            index: 2,
            label: "web-1".into(),
            stage: HopStage::Handshake,
            source: Box::new(ZeetermError::AuthFailed),
        };
        assert_eq!(error_text_in(Lang::Zh, &handshake), handshake.to_string());
        assert_eq!(
            error_text_in(Lang::En, &handshake),
            "Hop 2 (web-1): SSH handshake or authentication failed: Authentication failed: wrong user name or password"
        );
    }

    /// 代理握手失败 + IPv6 提示：英文补一句出口提示。
    #[test]
    fn proxy_failures_with_the_ipv6_hint_read_as_english() {
        use zeeterm_core::error::{Reason, reason_keys as rk};
        let reason = Reason::new(rk::SOCKS_HOST_UNREACHABLE, "代理说目标主机不可达。（提示）")
            .with("ipv6_hint", "1");
        let err = ZeetermError::Proxy {
            proxy: "socks5 127.0.0.1:1080".into(),
            detail: reason,
        };
        let text = error_text_in(Lang::En, &err);
        assert!(
            text.starts_with(
                "Proxy socks5 127.0.0.1:1080: The proxy says the target host is unreachable. The target is an IPv6 address"
            ),
            "{text}"
        );
        assert!(!has_cjk(&text), "{text}");
    }
    /// 认证全部失败：试过的方法和服务器还支持的方法按语言重新生成，私钥文件名原样保留。
    #[test]
    fn all_auth_failed_lists_the_methods_in_each_language() {
        let err = ZeetermError::AllAuthFailed {
            tried: "私钥（id_ed25519）、密码".into(),
            remaining: "keyboard-interactive、公钥".into(),
            tried_codes: "key_file:id_ed25519\u{1f}password".into(),
            remaining_codes: "keyboard-interactive\u{1f}publickey".into(),
            causes: None,
        };
        assert_eq!(error_text_in(Lang::Zh, &err), err.to_string());
        assert_eq!(
            error_text_in(Lang::En, &err),
            "Authentication failed; tried these methods: private key (id_ed25519), password\nThe server also supports: keyboard-interactive, public key"
        );
        let none = ZeetermError::AllAuthFailed {
            tried: "没有可试的方法".into(),
            remaining: "没有声明".into(),
            tried_codes: String::new(),
            remaining_codes: String::new(),
            causes: None,
        };
        let en = error_text_in(Lang::En, &none);
        assert!(!has_cjk(&en), "{en}");
    }

    #[test]
    fn zmodem_errors_render_cleanly_in_zh_and_en() {
        use zeeterm_core::zmodem::{UNKNOWN_SIZE_HARD_LIMIT, ZmodemError};
        let samples = vec![
            ZmodemError::InvalidDirectory,
            ZmodemError::FileTooLarge {
                name: "big.iso".into(),
                size: 5_000_000_000,
            },
            ZmodemError::InsufficientDiskSpace {
                name: "dump.bin".into(),
                required: 1000,
                available: 100,
            },
            ZmodemError::ExceededDeclaredSize {
                name: "a.bin".into(),
                declared: 10,
            },
            ZmodemError::ExceededUnknownSizeLimit {
                name: "stream.bin".into(),
                limit: UNKNOWN_SIZE_HARD_LIMIT,
            },
            ZmodemError::SizeMismatch {
                name: "b.bin".into(),
                expected: 100,
                actual: 50,
            },
            ZmodemError::TooManyRetries,
            ZmodemError::IdleTimeout,
            ZmodemError::Disconnected,
            ZmodemError::WriteFailed,
            ZmodemError::RemoteFileError,
            ZmodemError::ProtocolRejected,
            ZmodemError::LocalReadFailed {
                name: "in.txt".into(),
                detail: "permission denied".into(),
            },
            ZmodemError::LocalWriteFailed {
                name: "out.txt".into(),
                detail: "disk full".into(),
            },
            ZmodemError::FinalizeFailed {
                name: "out.txt".into(),
                detail: "io error".into(),
            },
            ZmodemError::WorkerStartFailed {
                detail: "os error".into(),
            },
        ];
        for err in samples {
            let zh = error_text_in(Lang::Zh, &err);
            assert_eq!(zh, err.to_string(), "code={}", err.code());
            assert!(!zh.contains('{'), "未替换占位符：{zh}");
            let en = error_text_in(Lang::En, &err);
            assert!(!has_cjk(&en), "英文文案不应含中文：{en}");
            assert!(!en.contains('{'), "未替换占位符：{en}");
        }
    }
}
