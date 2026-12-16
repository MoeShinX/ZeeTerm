//! 纯 Rust ZMODEM（`lrzsz`：`rz` / `sz`）协议检测与文件传输引擎。
//!
//! 不依赖任何界面框架；通过 [`ZmodemBridge`] 接入 SSH / Telnet / 串口会话循环。

use std::time::Duration;

use thiserror::Error;

use crate::error::ErrorWithCode;

pub mod crc;
pub mod detector;
pub mod frame;
#[cfg(test)]
mod replay_tests;
pub mod sanitize;
pub mod session;

pub use detector::{DetectOutcome, ZmodemDetector};
pub use frame::{FrameType, ZHeader};
pub use session::{
    CommandAction, FeedAction, WorkerDone, ZmodemBridge, ZmodemBridgeEvent, ZmodemCommand,
};

pub use frame::CAN_ABORT;

/// ZFILE 未声明文件大小时的单文件写盘硬上限（1 GiB）。
///
/// ZMODEM 协议的文件偏移只有 32 位（上限 4 GiB - 1），远端省略 `size` 时不能允许无限写盘；
/// 1 GiB 足以覆盖常规终端临时传输，同时把不可信或异常远端的磁盘写入风险限制在可控范围内。
pub const UNKNOWN_SIZE_HARD_LIMIT: u64 = 1024 * 1024 * 1024;

/// ZMODEM 协议 32 位位置字段可表示的最大文件大小（`u32::MAX`，即 4 GiB - 1）。
pub const MAX_PROTOCOL_FILE_SIZE: u64 = u32::MAX as u64;

/// 忽略或取消后默认冷却时长（10 秒）。
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(10);

/// 等待用户确认 / 选择文件的默认超时（60 秒）。
pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// 连续无数据进展的默认中止超时（2 分钟）。
///
/// 按「无进展」而非整个会话的墙钟时间计时：串口 115200 波特（约 11 KB/s）传输大文件或
/// 多文件可能持续数小时，只要持续有字节写盘或对端确认/推进发送偏移就会重新计时；同时
/// 2 分钟足以容忍慢速链路抖动与磁盘刷盘，又能在链路卡死或远端只发重复/无效帧不推进
/// 数据时及时中止（握手与协商阶段仍同时受 `max_retries` 和 `header_timeout` 约束）。
pub const DEFAULT_IDLE_PROGRESS_TIMEOUT: Duration = Duration::from_secs(120);

/// 传输方向（以本机客户端视角命名）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZmodemDirection {
    /// 远端执行 `sz`：本机接收并保存文件。
    Receive,
    /// 远端执行 `rz`：本机选择并发送文件。
    Send,
}

#[derive(Clone, Debug)]
pub struct ZmodemConfig {
    /// 是否强制转义所有控制字符（串口/非透明线路设为 `true`，SSH 设为 `false`）。
    pub esc_ctl: bool,
    /// 单步等待帧头/子包的超时时间。
    pub header_timeout: Duration,
    /// 最大重试次数。
    pub max_retries: usize,
    /// ZFILE 未提供文件大小时的写盘硬上限，默认 [`UNKNOWN_SIZE_HARD_LIMIT`]（1 GiB）。
    pub unknown_size_limit: u64,
    /// 忽略或取消后的冷却时长，默认 [`DEFAULT_COOLDOWN`]（10 秒）。
    pub cooldown: Duration,
    /// 等待用户确认或选择文件的超时，默认 [`DEFAULT_WAIT_TIMEOUT`]（60 秒）。
    pub wait_timeout: Duration,
    /// 连续无数据进展的超时时长，默认 [`DEFAULT_IDLE_PROGRESS_TIMEOUT`]（2 分钟）。
    pub idle_progress_timeout: Duration,
}

impl Default for ZmodemConfig {
    fn default() -> Self {
        Self {
            esc_ctl: false,
            header_timeout: Duration::from_secs(15),
            max_retries: 10,
            unknown_size_limit: UNKNOWN_SIZE_HARD_LIMIT,
            cooldown: DEFAULT_COOLDOWN,
            wait_timeout: DEFAULT_WAIT_TIMEOUT,
            idle_progress_timeout: DEFAULT_IDLE_PROGRESS_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZmodemProgress {
    pub direction: ZmodemDirection,
    pub file_name: String,
    pub file_index: usize,
    pub total_files: usize,
    pub transferred: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZmodemOutcome {
    Succeeded {
        direction: ZmodemDirection,
        files: usize,
        bytes: u64,
    },
    Cancelled {
        direction: ZmodemDirection,
    },
    Failed {
        direction: ZmodemDirection,
        error: ZmodemError,
    },
}

/// ZMODEM 结构化错误（带稳定错误码与参数，界面按当前语言生成整句）。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ZmodemError {
    #[error("选择的保存目录不可访问")]
    InvalidDirectory,

    #[error("文件 {name} 大小（{size} 字节）达到或超过 4 GiB，ZMODEM 协议不支持")]
    FileTooLarge { name: String, size: u64 },

    #[error(
        "保存目录所在磁盘剩余空间不足（{name} 需要 {required} 字节，当前可用 {available} 字节）"
    )]
    InsufficientDiskSpace {
        name: String,
        required: u64,
        available: u64,
    },

    #[error("远端发送的数据超过了声明的文件大小（{name}，声明 {declared} 字节），已中止")]
    ExceededDeclaredSize { name: String, declared: u64 },

    #[error("未声明大小的文件最多接收 {}（{name}），已中止", format_byte_limit(*.limit))]
    ExceededUnknownSizeLimit { name: String, limit: u64 },

    #[error("文件 {name} 传输结束时大小不符（声明 {expected} 字节，实际收到 {actual} 字节）")]
    SizeMismatch {
        name: String,
        expected: u64,
        actual: u64,
    },

    #[error("ZMODEM 重试或超时次数过多")]
    TooManyRetries,

    #[error("ZMODEM 传输长时间无数据进展，已中止")]
    IdleTimeout,

    #[error("ZMODEM 传输期间会话已断开")]
    Disconnected,

    #[error("无法向远端写入 ZMODEM 数据")]
    WriteFailed,

    #[error("远端报告文件读写错误")]
    RemoteFileError,

    #[error("远端未接受文件传输请求")]
    ProtocolRejected,

    #[error("读取本地文件 {name} 失败：{detail}")]
    LocalReadFailed { name: String, detail: String },

    #[error("写入本地文件 {name} 失败：{detail}")]
    LocalWriteFailed { name: String, detail: String },

    #[error("保存文件 {name} 失败：{detail}")]
    FinalizeFailed { name: String, detail: String },

    #[error("启动 ZMODEM 传输工作线程失败：{detail}")]
    WorkerStartFailed { detail: String },
}

impl ErrorWithCode for ZmodemError {
    fn code(&self) -> &'static str {
        match self {
            Self::InvalidDirectory => "zmodem.invalid_directory",
            Self::FileTooLarge { .. } => "zmodem.file_too_large",
            Self::InsufficientDiskSpace { .. } => "zmodem.insufficient_disk_space",
            Self::ExceededDeclaredSize { .. } => "zmodem.exceeded_declared_size",
            Self::ExceededUnknownSizeLimit { .. } => "zmodem.exceeded_unknown_size_limit",
            Self::SizeMismatch { .. } => "zmodem.size_mismatch",
            Self::TooManyRetries => "zmodem.too_many_retries",
            Self::IdleTimeout => "zmodem.idle_timeout",
            Self::Disconnected => "zmodem.disconnected",
            Self::WriteFailed => "zmodem.write_failed",
            Self::RemoteFileError => "zmodem.remote_file_error",
            Self::ProtocolRejected => "zmodem.protocol_rejected",
            Self::LocalReadFailed { .. } => "zmodem.local_read_failed",
            Self::LocalWriteFailed { .. } => "zmodem.local_write_failed",
            Self::FinalizeFailed { .. } => "zmodem.finalize_failed",
            Self::WorkerStartFailed { .. } => "zmodem.worker_start_failed",
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::InvalidDirectory
            | Self::TooManyRetries
            | Self::IdleTimeout
            | Self::Disconnected
            | Self::WriteFailed
            | Self::RemoteFileError
            | Self::ProtocolRejected => Vec::new(),
            Self::FileTooLarge { name, size } => {
                vec![("name", name.clone()), ("size", size.to_string())]
            }
            Self::InsufficientDiskSpace {
                name,
                required,
                available,
            } => vec![
                ("name", name.clone()),
                ("required", required.to_string()),
                ("available", available.to_string()),
            ],
            Self::ExceededDeclaredSize { name, declared } => {
                vec![("name", name.clone()), ("declared", declared.to_string())]
            }
            Self::ExceededUnknownSizeLimit { name, limit } => {
                vec![("name", name.clone()), ("limit", format_byte_limit(*limit))]
            }
            Self::SizeMismatch {
                name,
                expected,
                actual,
            } => vec![
                ("name", name.clone()),
                ("expected", expected.to_string()),
                ("actual", actual.to_string()),
            ],
            Self::LocalReadFailed { name, detail }
            | Self::LocalWriteFailed { name, detail }
            | Self::FinalizeFailed { name, detail } => {
                vec![("name", name.clone()), ("detail", detail.clone())]
            }
            Self::WorkerStartFailed { detail } => vec![("detail", detail.clone())],
        }
    }
}

fn format_byte_limit(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    const KIB: u64 = 1024;
    if bytes > 0 && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes > 0 && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else if bytes > 0 && bytes.is_multiple_of(KIB) {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} B")
    }
}
