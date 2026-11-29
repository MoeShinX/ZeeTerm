//! 纯 Rust ZMODEM（`lrzsz`：`rz` / `sz`）协议检测与文件传输引擎。
//!
//! 不依赖任何界面框架；通过 [`ZmodemBridge`] 接入 SSH / Telnet / 串口会话循环。

use std::time::Duration;

use thiserror::Error;

pub mod crc;
pub mod detector;
pub mod frame;
pub mod sanitize;
pub mod session;

pub use detector::{DetectOutcome, ZmodemDetector};
pub use frame::{FrameType, ZHeader};
pub use session::{FeedAction, WorkerDone, ZmodemBridge, ZmodemBridgeEvent, ZmodemCommand};

pub use frame::CAN_ABORT;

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
}

impl Default for ZmodemConfig {
    fn default() -> Self {
        Self {
            esc_ctl: false,
            header_timeout: Duration::from_secs(15),
            max_retries: 10,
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
        message: String,
    },
}

#[derive(Debug, Error)]
pub enum ZmodemError {
    #[error("selected download folder is not accessible")]
    InvalidDirectory,
}
