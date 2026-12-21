//! 智能体驱动层（AI-2）：把外部编码智能体（opencode，之后还有 codex 等）跑成受控
//! 进程，统一收口为「启动/停止、新建对话、发送消息、停止回合、统一的流式事件」。
//!
//! 进程启动、SSE 翻译、配置注入、发现和下载都在这层做，`src-tauri` 只做转接。

pub mod builtin;
pub mod claude;
pub mod codex;
pub mod config;
pub mod discovery;
pub mod download;
pub(crate) mod lifecycle;
pub mod opencode;
pub mod opencode_v2;
pub mod process;
pub mod retry;
pub mod scrub;
pub mod short_probe;
pub mod text;
pub mod translate;
pub mod usage;

use serde::{Deserialize, Serialize};

use crate::error::{reason_params, ErrorWithCode, Reason};
use crate::ssh::BoxFuture;

/// 驱动的统一流式事件。
///
/// 各驱动（opencode / 以后的 codex、Claude Code）都把它自己的事件流翻译成这组事件，
/// 上层（面板）只认这一套。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    /// 助手正文增量。
    TextDelta { text: String },
    /// 思考（推理）增量；模型没有就不发。
    ReasoningDelta { text: String },
    /// 工具调用开始。
    ToolStart {
        /// 和对应的 ToolEnd 配对。
        call_id: String,
        tool: String,
        input: serde_json::Value,
    },
    /// 工具调用结束（带结果）。
    ToolEnd {
        call_id: String,
        tool: String,
        /// 正常时是输出；出错时是错误文本。
        output: String,
        error: bool,
    },
    /// 一个回合结束（回复完、被停止、或出错后服务端都会收尾）。
    TurnEnd,
    /// 出错。错误文本直接面向用户展示。
    Error { message: String },
    /// 智能体遇到额度用完 / 限流 / 服务过载之类的错误，正在带退避地自动重试（opencode 的
    /// `session.status` 重试状态、Claude Code 的 `system/api_retry`、Codex 的 `willRetry`
    /// 错误通知）。界面据此在「思考中」旁给提示，免得像卡死了。同一回合最多放行
    /// [`retry::MAX_RETRIES`] 次，超限由各驱动停掉这一轮。
    Retrying {
        /// 第几次重试（从 1 开始）。
        attempt: u32,
        /// 已经友好化的原因，直接面向用户展示。
        reason: String,
        /// 距离下次重试大约还有几秒；对方没给或格式不认识就是 None。
        next_in_secs: Option<u64>,
    },
    /// 续接历史会话失败（智能体那边的会话已经不在），已经退成新会话继续：界面提示
    /// "之前的上下文没有带给 AI，只供回看"。
    ResumeFailed,
    /// 最近一轮的上下文用量（codex 的 `thread/tokenUsage/updated`、Claude Code 的 assistant `usage`、
    /// opencode 的 assistant `tokens`）。界面只显示在面板标题栏，不影响回合状态；数据来源和口径见
    /// [`usage`]。
    Usage { usage: usage::ContextUsage },
}

/// 一个可选模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModel {
    /// 请求时用的 id，形如 `provider/model`。
    pub id: String,
    /// 界面上展示的名字。
    pub name: String,
    /// 已知不可用（目前没有哪个智能体会设它；保留给以后）。
    /// 界面上给这类模型加"不可用"标记；能不能真用仍以后端返回为准。
    #[serde(default)]
    pub unavailable: bool,
}

/// 可用模型列表。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelCatalog {
    pub models: Vec<AgentModel>,
    /// 智能体自己的默认模型（可能不在列表里）。
    pub default: Option<String>,
    /// "默认"实际对应哪个模型的显示文字（例如 `opus · high`）。
    ///
    /// 和 `default` 分开：`default` 是选"默认"时发出去的 id（Claude Code 是占位的
    /// `default`，opencode 没配 `model` 时是 None），这里只给界面看。只在能从智能体
    /// 自己的配置 / 接口确定时才填，读不到就是 None（界面只显示"默认模型"，不猜）。
    #[serde(default)]
    pub default_label: Option<String>,
}

/// 驱动出错。
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// 没找到可用的智能体。
    #[error("没有找到智能体：{0}")]
    NotFound(Reason),
    /// 进程没起来 / 没在超时内就绪。
    #[error("智能体启动失败：{0}")]
    StartFailed(Reason),
    /// HTTP / SSE / JSON-RPC 通信出错。
    #[error("智能体通信出错：{0}")]
    Transport(Reason),
    /// 上一个回合还没结束。
    #[error("上一轮回复还没结束")]
    Busy,
    #[error("{0}")]
    Other(Reason),
}

/// 错误码与结构化参数：界面按它们出当前语言的整句（`Display` 的中文只留给日志和兜底）。
impl ErrorWithCode for AgentError {
    fn code(&self) -> &'static str {
        match self {
            AgentError::NotFound(_) => "agent.not_found",
            AgentError::StartFailed(_) => "agent.start_failed",
            AgentError::Transport(_) => "agent.transport",
            AgentError::Busy => "agent.busy",
            AgentError::Other(_) => "agent.other",
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            AgentError::NotFound(reason)
            | AgentError::StartFailed(reason)
            | AgentError::Transport(reason)
            | AgentError::Other(reason) => reason_params(reason),
            AgentError::Busy => Vec::new(),
        }
    }

    fn causes(&self) -> Vec<(&'static str, &dyn ErrorWithCode)> {
        match self {
            AgentError::NotFound(reason)
            | AgentError::StartFailed(reason)
            | AgentError::Transport(reason)
            | AgentError::Other(reason) => reason.causes(),
            AgentError::Busy => Vec::new(),
        }
    }
}

/// 用户随消息附带的图片（剪贴板粘贴等）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAttachment {
    /// MIME 类型，例如 `image/png`、`image/jpeg`、`image/webp`、`image/gif`。
    pub mime: String,
    /// 编码后的图片原始字节。
    pub data: Vec<u8>,
}

impl ImageAttachment {
    /// 拼成 RFC 2397 `data:<mime>;base64,...` URI。
    pub fn data_url(&self) -> String {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&self.data);
        format!("data:{};base64,{encoded}", self.mime)
    }

    /// 只取纯 base64 内容（Anthropic / Claude Code 的 `source.data` 格式）。
    pub fn base64_data(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    /// 按 MIME 推导文件扩展名（用于 OpenCode 等需要带 `filename` / `name` 的接口）。
    pub fn extension(&self) -> &'static str {
        match self.mime.as_str() {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "png",
        }
    }
}

/// 一个对话的驱动句柄。opencode 实现它；AI-3/AI-4 的驱动也实现它。
pub trait AgentConversation: Send + Sync {
    /// 智能体侧的会话 id（opencode 就是 `ses_...`）。
    fn session_id(&self) -> &str;

    /// 续接用的会话标识（存进历史记录）。默认就是 [`Self::session_id`]；Claude Code 的
    /// 会话 id 是第一次发消息后才知道的，它自己覆盖。
    fn resume_id(&self) -> Option<String> {
        Some(self.session_id().to_string())
    }

    /// 驱动动态生成的密钥也要从历史文本中抹掉，包括已经撤销的 session 密钥。
    fn history_secrets(&self) -> Vec<String> {
        Vec::new()
    }

    /// 这个对话所在的进程是不是已经没了（意外退出 / 被杀 / 空闲关停）。只有共用进程的驱动
    /// （opencode / codex）会真的返回 true；上层据此在下一次发消息前换一个新进程、
    /// 以同一把能力密钥和 [`Self::resume_id`] 重开对话，而不是让用户新开一个。
    fn runtime_closed(&self) -> bool {
        false
    }

    /// 查可用模型。
    fn models<'a>(&'a self) -> BoxFuture<'a, Result<AgentModelCatalog, AgentError>>;

    /// 发一条用户消息并启动一个回合。`model` 形如 `provider/model`，None 用默认。
    fn send<'a>(
        &'a self,
        text: &'a str,
        model: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AgentError>>;

    /// 发一条可附带图片的用户消息。默认实现退回纯文本 `send`（由各驱动按协议覆写）。
    fn send_with_images<'a>(
        &'a self,
        text: &'a str,
        images: &'a [ImageAttachment],
        model: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        let _ = images;
        self.send(text, model)
    }

    /// 停止当前回合。没有回合在跑时是空操作。
    fn stop<'a>(&'a self) -> BoxFuture<'a, Result<(), AgentError>>;

    /// 结束对话：停掉事件流并杀掉进程（含子进程树）。
    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()>;
}
