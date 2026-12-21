//! opencode 2.x 协议层、启动/每回合安全核验与 SSE 翻译（U77 第二部分）。
//!
//! 严格遵循 `docs/internal/reports/U77-security-plan.md`：
//! - 4 项启动校验（`/api/mcp`、`/api/agent`、`/api/plugin` + `/api/permission/saved`、
//!   探针会话 `/api/experimental/session/{id}/context/usage`），任一项失败或接口/结构变化均拒绝启动，不做降级；
//! - 每次建会话 / 续接会话与每回合发消息前，均校验 `context/usage` 中的实际工具列表；
//! - SSE 运行期监看：`permission.asked` 一律回 `reject` 并中断回合，发现非白名单工具立即中断并报安全拦截。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::config::{is_allowed_v2_tool, v2_capability_instruction, v2_permissions_rules};
use super::opencode::{default_label, display_model_name, Http, REQUEST_TIMEOUT};
use super::retry::friendly_retry_reason;
use super::usage::from_opencode_v2;
use super::{AgentError, AgentEvent, AgentModel, AgentModelCatalog};
use crate::ai::bridge::now_millis;
use crate::error::{reason_keys, Reason};

/// 专属受控主智能体 ID。
pub const ZEETERM_AGENT_ID: &str = "zeeterm";

/// 按会话注入能力密钥的 instruction entry 键名。
const CAPABILITY_INSTRUCTION_KEY: &str = "zeeterm-capability";

/// 启动轮询等待异步 location 初始化（agent / mcp 连接）的超时上限。
const STARTUP_VERIFY_TIMEOUT: Duration = Duration::from_secs(15);

/// 启动轮询间隔。
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// 模型目录初次拉取时等待 location 加载完成的重试次数（每次间隔 250ms）。
const MODELS_BOOT_ATTEMPTS: usize = 12;

/// 构造 `location[directory]` 查询参数（v2 OpenAPI deepObject 编码）。
fn location_query(http: &Http) -> [(&'static str, &str); 1] {
    [("location[directory]", http.directory.as_str())]
}

// ---------------------------------------------------------------------------
// 启动 4 项校验 + 每回合 context/usage 校验
// ---------------------------------------------------------------------------

/// opencode 2.x 启动后的 4 项强制安全校验（任一项失败均拒绝启动，不做降级）：
/// 1. `GET /api/mcp`：仅存在 `zeeterm` 且状态为 `connected`；
/// 2. `GET /api/agent`：存在 `zeeterm` 且其 `permissions` 满足默认拒绝 + 仅白名单放行；
/// 3. `GET /api/plugin` 与 `GET /api/permission/saved` 均为空；
/// 4. 创建临时探针会话，核对 `GET /api/experimental/session/{id}/context/usage` 后删除探针会话。
pub(crate) async fn verify_startup(http: &Http) -> Result<(), Reason> {
    verify_startup_with_timeout(http, STARTUP_VERIFY_TIMEOUT, STARTUP_POLL_INTERVAL).await
}

pub(crate) async fn verify_startup_with_timeout(
    http: &Http,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), Reason> {
    // 触发懒加载的 location services boot；失败不直接忽略，后续接口会按各自错误回报。
    let _ = http
        .client
        .get(format!("{}/api/config", http.base_url))
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await;

    let deadline = Instant::now() + timeout;

    // 校验 1：GET /api/mcp（等待 zeeterm 连上；一旦发现非 zeeterm 或明确失败立刻中止）。
    verify_mcp_until_ready(http, deadline, poll_interval).await?;

    // 校验 2：GET /api/agent（等待 zeeterm agent 出现并校验其 permissions）。
    verify_agent_until_ready(http, deadline, poll_interval).await?;

    // 校验 3：GET /api/plugin 与 GET /api/permission/saved 均必须为空数组。
    verify_plugins_empty(http).await?;
    verify_saved_permissions_empty(http).await?;

    // 校验 4：建临时探针会话，核对真实装配给模型的工具列表，随后删除探针会话。
    let probe_id = create_session_raw(http).await?;
    let verify_result = verify_session_tools(http, &probe_id).await;
    let _ = delete_session(http, &probe_id).await;
    verify_result
}

enum PollOutcome<T> {
    Ready(T),
    Retry(Reason),
    Fatal(Reason),
}

async fn verify_mcp_until_ready(
    http: &Http,
    deadline: Instant,
    poll_interval: Duration,
) -> Result<(), Reason> {
    loop {
        match check_mcp_once(http).await {
            PollOutcome::Ready(()) => return Ok(()),
            PollOutcome::Fatal(reason) => return Err(reason),
            PollOutcome::Retry(reason) => {
                if Instant::now() >= deadline {
                    return Err(reason);
                }
                tokio::time::sleep(poll_interval).await;
            }
        }
    }
}

async fn check_mcp_once(http: &Http) -> PollOutcome<()> {
    let url = format!("{}/api/mcp", http.base_url);
    let resp = match http
        .client
        .get(&url)
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return PollOutcome::Retry(mcp_verify_failed(format!("请求失败：{e}"))),
    };
    if !resp.status().is_success() {
        return PollOutcome::Fatal(mcp_verify_failed(format!("HTTP {}", resp.status())));
    }
    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return PollOutcome::Fatal(mcp_verify_failed(format!("响应 JSON 解析失败：{e}"))),
    };
    validate_mcp_payload(&body)
}

/// 校验 `GET /api/mcp` 响应体（纯函数，供单测直接覆盖）。
fn validate_mcp_payload(body: &Value) -> PollOutcome<()> {
    let Some(list) = body.get("data").and_then(Value::as_array) else {
        return PollOutcome::Fatal(mcp_verify_failed("响应缺少 data 数组"));
    };
    let mut unexpected = Vec::new();
    let mut zeeterm_status: Option<&str> = None;
    for item in list {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            return PollOutcome::Fatal(mcp_verify_failed("MCP 条目缺少 name 字段"));
        };
        if name != ZEETERM_AGENT_ID {
            unexpected.push(name.to_string());
        } else {
            let status = item
                .get("status")
                .and_then(|s| s.get("status").or_else(|| s.get("type")))
                .and_then(Value::as_str)
                .unwrap_or("");
            zeeterm_status = Some(status);
        }
    }
    if !unexpected.is_empty() {
        unexpected.sort();
        unexpected.dedup();
        let names = unexpected.join(", ");
        return PollOutcome::Fatal(
            Reason::new(
                reason_keys::AGENT_OPENCODE_V2_UNSAFE_MCP,
                format!("检测到 opencode 加载了非 ZeeTerm 的 MCP 服务（{names}），为保障本机安全已拒绝启动"),
            )
            .with("names", names),
        );
    }
    match zeeterm_status {
        Some("connected") => PollOutcome::Ready(()),
        Some("pending") | None => PollOutcome::Retry(mcp_verify_failed("zeeterm MCP 尚未就绪")),
        Some(other) => {
            PollOutcome::Fatal(mcp_verify_failed(format!("zeeterm MCP 状态异常：{other}")))
        }
    }
}

async fn verify_agent_until_ready(
    http: &Http,
    deadline: Instant,
    poll_interval: Duration,
) -> Result<(), Reason> {
    loop {
        match check_agent_once(http).await {
            PollOutcome::Ready(()) => return Ok(()),
            PollOutcome::Fatal(reason) => return Err(reason),
            PollOutcome::Retry(reason) => {
                if Instant::now() >= deadline {
                    return Err(reason);
                }
                tokio::time::sleep(poll_interval).await;
            }
        }
    }
}

async fn check_agent_once(http: &Http) -> PollOutcome<()> {
    let url = format!("{}/api/agent", http.base_url);
    let resp = match http
        .client
        .get(&url)
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return PollOutcome::Retry(agent_verify_failed(format!("请求失败：{e}"))),
    };
    if !resp.status().is_success() {
        return PollOutcome::Fatal(agent_verify_failed(format!("HTTP {}", resp.status())));
    }
    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return PollOutcome::Fatal(agent_verify_failed(format!("响应 JSON 解析失败：{e}")))
        }
    };
    validate_agent_payload(&body)
}

/// 校验 `GET /api/agent` 响应体：必须包含 `zeeterm` 智能体且其 `permissions` 满足白名单约束。
fn validate_agent_payload(body: &Value) -> PollOutcome<()> {
    let Some(list) = body.get("data").and_then(Value::as_array) else {
        return PollOutcome::Fatal(agent_verify_failed("响应缺少 data 数组"));
    };
    if list.is_empty() {
        return PollOutcome::Retry(agent_verify_failed("智能体列表尚未就绪"));
    }
    let Some(agent) = list
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(ZEETERM_AGENT_ID))
    else {
        return PollOutcome::Retry(agent_verify_failed("未找到受控智能体 zeeterm"));
    };
    let Some(perms) = agent.get("permissions").and_then(Value::as_array) else {
        return PollOutcome::Fatal(agent_verify_failed("zeeterm 智能体缺少 permissions 数组"));
    };

    // 找到最后一条全通配拒绝规则 { action: "*", resource: "*", effect: "deny" }。
    let last_deny_all = perms.iter().rposition(|rule| {
        rule.get("action").and_then(Value::as_str) == Some("*")
            && rule.get("resource").and_then(Value::as_str) == Some("*")
            && rule.get("effect").and_then(Value::as_str) == Some("deny")
    });
    let Some(deny_idx) = last_deny_all else {
        return PollOutcome::Fatal(agent_verify_failed("缺少全通配默认拒绝规则 * -> deny"));
    };

    // 在最后一条 * -> deny 之后，不允许任何白名单外的 allow / ask。
    for rule in &perms[deny_idx + 1..] {
        let action = rule.get("action").and_then(Value::as_str).unwrap_or("");
        let effect = rule.get("effect").and_then(Value::as_str).unwrap_or("");
        if effect != "deny" && !is_allowed_v2_tool(action) {
            return PollOutcome::Fatal(agent_verify_failed(format!(
                "发现非白名单放行规则：{action} ({effect})"
            )));
        }
    }

    // 显式核对 execute 和 external_directory 的最终生效效果必须为 deny。
    for must_deny in ["execute", "external_directory"] {
        if effective_action_effect(perms, must_deny) != Some("deny") {
            return PollOutcome::Fatal(agent_verify_failed(format!("{must_deny} 未被拒绝")));
        }
    }

    PollOutcome::Ready(())
}

/// 按 opencode v2「最后一条命中为准」规则评估某个动作在 `resource == "*"` 下的最终效果。
fn effective_action_effect<'a>(perms: &'a [Value], target_action: &str) -> Option<&'a str> {
    perms
        .iter()
        .rev()
        .find(|rule| {
            let action = rule.get("action").and_then(Value::as_str).unwrap_or("");
            let resource = rule.get("resource").and_then(Value::as_str).unwrap_or("");
            (action == "*" || action == target_action) && resource == "*"
        })
        .and_then(|rule| rule.get("effect").and_then(Value::as_str))
}

async fn verify_plugins_empty(http: &Http) -> Result<(), Reason> {
    let url = format!("{}/api/plugin", http.base_url);
    let resp = http
        .client
        .get(&url)
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| agent_verify_failed(format!("查询插件列表失败：{e}")))?;
    if !resp.status().is_success() {
        return Err(agent_verify_failed(format!(
            "查询插件列表失败：HTTP {}",
            resp.status()
        )));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| agent_verify_failed(format!("解析插件列表失败：{e}")))?;
    validate_plugins_payload(&body)
}

pub(crate) fn validate_plugins_payload(body: &Value) -> Result<(), Reason> {
    let Some(list) = body.get("data").and_then(Value::as_array) else {
        return Err(agent_verify_failed("插件列表响应缺少 data 数组"));
    };
    // opencode 2.x 的 /api/plugin 会列出自身内置模块（source.type == "builtin"）；
    // 任何非 builtin（package / local / sdk 或缺失 source.type）均视为外部插件，一律拒绝启动。
    let external: Vec<String> = list
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.get("source")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                != Some("builtin")
        })
        .map(|(idx, item)| {
            item.get("id")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("source").and_then(|s| s.get("target")))
                .or_else(|| item.get("source").and_then(|s| s.get("path")))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("plugin#{idx}"))
        })
        .collect();
    if external.is_empty() {
        return Ok(());
    }
    let joined = external.join(", ");
    Err(Reason::new(
        reason_keys::AGENT_OPENCODE_V2_UNSAFE_PLUGIN,
        format!("检测到 opencode 加载了外部插件（{joined}），为保障本机安全已拒绝启动"),
    )
    .with("names", joined))
}

async fn verify_saved_permissions_empty(http: &Http) -> Result<(), Reason> {
    let url = format!("{}/api/permission/saved", http.base_url);
    let resp = http
        .client
        .get(&url)
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| agent_verify_failed(format!("查询已保存权限失败：{e}")))?;
    if !resp.status().is_success() {
        return Err(agent_verify_failed(format!(
            "查询已保存权限失败：HTTP {}",
            resp.status()
        )));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| agent_verify_failed(format!("解析已保存权限失败：{e}")))?;
    validate_saved_permissions_payload(&body)
}

pub(crate) fn validate_saved_permissions_payload(body: &Value) -> Result<(), Reason> {
    let Some(list) = body.get("data").and_then(Value::as_array) else {
        return Err(agent_verify_failed("已保存权限响应缺少 data 数组"));
    };
    if list.is_empty() {
        return Ok(());
    }
    let count = list.len();
    Err(Reason::new(
        reason_keys::AGENT_OPENCODE_V2_SAVED_PERMISSIONS,
        format!("检测到 opencode 存在已保存的权限放行记录（{count} 条），为保障本机安全已拒绝启动"),
    )
    .with("count", count))
}

/// 校验 4（同时在启动探针、建/续接会话和每回合发消息前调用）：
/// 调用 `GET /api/experimental/session/{id}/context/usage`，断言真实装配给模型的工具集合
/// 非空且全部属于精确的 8 个 `zeeterm_*` 白名单，且未启用 `core/codemode`。
/// 拿不到接口（含 404）或字段结构对不上直接返回错误，绝不做降级。
pub(crate) async fn verify_session_tools(http: &Http, session_id: &str) -> Result<(), Reason> {
    let url = format!(
        "{}/api/experimental/session/{}/context/usage",
        http.base_url, session_id
    );
    let resp = http
        .client
        .get(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| tool_verify_failed(format!("请求失败：{e}")))?;
    if !resp.status().is_success() {
        return Err(tool_verify_failed(format!("HTTP {}", resp.status())));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| tool_verify_failed(format!("响应 JSON 解析失败：{e}")))?;
    validate_context_usage_payload(&body)
}

/// 校验 `GET /api/experimental/session/{id}/context/usage` 响应体（纯函数，供单测直接覆盖）。
pub(crate) fn validate_context_usage_payload(body: &Value) -> Result<(), Reason> {
    let Some(prompt) = body.get("data").and_then(|d| d.get("prompt")) else {
        return Err(tool_verify_failed("响应缺少 data.prompt 字段"));
    };
    let Some(tools) = prompt.get("tools").and_then(Value::as_array) else {
        return Err(tool_verify_failed("响应缺少 data.prompt.tools 数组"));
    };
    if tools.is_empty() {
        return Err(tool_verify_failed("会话未装配任何 ZeeTerm 工具"));
    }

    let mut unexpected = Vec::new();
    for item in tools {
        let Some(label) = item
            .get("label")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(tool_verify_failed(
                "data.prompt.tools 条目缺少有效的 label 字段",
            ));
        };
        if !is_allowed_v2_tool(label) {
            unexpected.push(label.to_string());
        }
    }

    // 额外防线：若系统提示段里出现了 Code Mode 目录，也按非白名单工具拦截。
    if let Some(system_parts) = prompt.get("system").and_then(Value::as_array) {
        if system_parts
            .iter()
            .any(|part| part.get("source").and_then(Value::as_str) == Some("core/codemode"))
        {
            unexpected.push("execute(core/codemode)".to_string());
        }
    }

    if !unexpected.is_empty() {
        unexpected.sort();
        unexpected.dedup();
        let joined = unexpected.join(", ");
        return Err(Reason::new(
            reason_keys::AGENT_OPENCODE_V2_UNSAFE_TOOLS,
            format!("检测到 opencode 暴露了非 ZeeTerm 工具（{joined}），为保障本机安全已拒绝操作"),
        )
        .with("tools", joined));
    }

    Ok(())
}

fn mcp_verify_failed(detail: impl Into<String>) -> Reason {
    let detail = detail.into();
    Reason::new(
        reason_keys::AGENT_OPENCODE_V2_MCP_VERIFY_FAILED,
        format!("无法核对 opencode 的 MCP 服务状态（{detail}），为保障本机安全已拒绝启动"),
    )
    .with("detail", detail)
}

fn agent_verify_failed(detail: impl Into<String>) -> Reason {
    let detail = detail.into();
    Reason::new(
        reason_keys::AGENT_OPENCODE_V2_AGENT_VERIFY_FAILED,
        format!("无法核对 opencode 的受控智能体权限（{detail}），为保障本机安全已拒绝启动"),
    )
    .with("detail", detail)
}

fn tool_verify_failed(detail: impl Into<String>) -> Reason {
    let detail = detail.into();
    Reason::new(
        reason_keys::AGENT_OPENCODE_V2_TOOL_VERIFY_FAILED,
        format!(
            "无法核对 opencode 的实际工具列表（安全校验接口不可用或格式变化：{detail}），为避免放开本机工具已拒绝操作"
        ),
    )
    .with("detail", detail)
}

pub(crate) fn security_blocked_reason(detail: impl Into<String>) -> Reason {
    let detail = detail.into();
    Reason::new(
        reason_keys::AGENT_OPENCODE_V2_SECURITY_BLOCKED,
        format!(
            "安全拦截：opencode 触发了未授权的权限请求或非 ZeeTerm 工具调用（{detail}），已拒绝并中止本回合"
        ),
    )
    .with("detail", detail)
}

// ---------------------------------------------------------------------------
// 会话管理、能力密钥注入、发消息与中止
// ---------------------------------------------------------------------------

async fn create_session_raw(http: &Http) -> Result<String, Reason> {
    let url = format!("{}/api/session", http.base_url);
    let body = json!({
        "agent": ZEETERM_AGENT_ID,
        "location": { "directory": http.directory },
        "permissions": v2_permissions_rules(),
    });
    let resp = http
        .client
        .post(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            Reason::new(
                reason_keys::AGENT_SESSION_CREATE_FAILED,
                format!("建会话失败：{e}"),
            )
            .with("agent", "opencode")
            .with("err", e)
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        return Err(Reason::new(
            reason_keys::AGENT_SESSION_CREATE_HTTP,
            format!("建会话失败：HTTP {status}"),
        )
        .with("agent", "opencode")
        .with("status", status));
    }
    let parsed: Value = resp.json().await.map_err(|e| {
        Reason::new(
            reason_keys::AGENT_SESSION_PARSE_FAILED,
            format!("解析会话响应失败：{e}"),
        )
        .with("agent", "opencode")
        .with("err", e)
    })?;
    parsed
        .get("data")
        .and_then(|d| d.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            Reason::new(
                reason_keys::AGENT_SESSION_MISSING_ID,
                "opencode 返回的会话里没有 id",
            )
            .with("agent", "opencode")
        })
}

pub(crate) async fn create_session(http: &Http) -> Result<String, AgentError> {
    create_session_raw(http)
        .await
        .map_err(AgentError::Transport)
}

pub(crate) async fn delete_session(http: &Http, session_id: &str) -> Result<(), AgentError> {
    let url = format!("{}/api/session/{}", http.base_url, session_id);
    let _ = http
        .client
        .delete(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await;
    Ok(())
}

pub(crate) async fn session_exists(http: &Http, session_id: &str) -> bool {
    let url = format!("{}/api/session/{}", http.base_url, session_id);
    match http
        .client
        .get(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
    {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    }
}

/// 续接旧会话后，立刻重写会话级 `permissions` 并切回 `zeeterm` 智能体。
pub(crate) async fn harden_resumed_session(
    http: &Http,
    session_id: &str,
) -> Result<(), AgentError> {
    let patch_url = format!("{}/api/session/{}", http.base_url, session_id);
    let patch_resp = http
        .client
        .patch(&patch_url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&json!({ "permissions": v2_permissions_rules() }))
        .send()
        .await
        .map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
    if !patch_resp.status().is_success() {
        return Err(AgentError::Transport(agent_verify_failed(format!(
            "续接会话加固权限失败：HTTP {}",
            patch_resp.status()
        ))));
    }

    let agent_url = format!("{}/api/session/{}/agent", http.base_url, session_id);
    let agent_resp = http
        .client
        .post(&agent_url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&json!({ "agent": ZEETERM_AGENT_ID }))
        .send()
        .await
        .map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
    if !agent_resp.status().is_success() {
        return Err(AgentError::Transport(agent_verify_failed(format!(
            "续接会话切换受控智能体失败：HTTP {}",
            agent_resp.status()
        ))));
    }
    Ok(())
}

/// 写入当前会话的能力密钥指令（每回合可刷新，不写死在全局 agent 系统提示词里）。
pub(crate) async fn put_capability_instruction(
    http: &Http,
    session_id: &str,
    capability: &str,
) -> Result<(), AgentError> {
    let url = format!(
        "{}/api/experimental/session/{}/instructions/entries/{}",
        http.base_url, session_id, CAPABILITY_INSTRUCTION_KEY
    );
    let resp = http
        .client
        .put(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&json!({ "value": v2_capability_instruction(capability) }))
        .send()
        .await
        .map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        return Err(AgentError::Transport(
            Reason::new(
                reason_keys::AGENT_SEND_HTTP,
                format!("发送失败：HTTP {status}"),
            )
            .with("status", status),
        ));
    }
    Ok(())
}

/// 切换会话模型（`POST /api/session/{id}/model`）。
pub(crate) async fn set_session_model(
    http: &Http,
    session_id: &str,
    provider_id: &str,
    model_id: &str,
    variant: Option<&str>,
) -> Result<(), AgentError> {
    let url = format!("{}/api/session/{}/model", http.base_url, session_id);
    let mut model = json!({
        "providerID": provider_id,
        "id": model_id,
    });
    if let Some(v) = variant {
        model["variant"] = Value::String(v.to_string());
    }
    let resp = http
        .client
        .post(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&json!({ "model": model }))
        .send()
        .await
        .map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        return Err(AgentError::Transport(
            Reason::new(
                reason_keys::AGENT_SEND_HTTP,
                format!("发送失败：HTTP {status}"),
            )
            .with("status", status),
        ));
    }
    Ok(())
}

/// 构造 `POST /api/session/{id}/prompt` 的请求体（遵循 OpenCode 2.6 OpenAPI `PromptInput` 规范：
/// `text` 必填；带图片时通过 `files` 附带 `data:` URI）。
pub(crate) fn prompt_body(text: &str, images: &[crate::ai::agent::ImageAttachment]) -> Value {
    if images.is_empty() {
        return json!({ "text": text });
    }
    let files: Vec<Value> = images
        .iter()
        .enumerate()
        .map(|(idx, img)| {
            json!({
                "uri": img.data_url(),
                "name": format!("image-{}.{}", idx + 1, img.extension()),
            })
        })
        .collect();
    json!({
        "text": text,
        "files": files,
    })
}

/// 发送一轮用户消息（`POST /api/session/{id}/prompt`）。
pub(crate) async fn post_prompt(
    http: &Http,
    session_id: &str,
    text: &str,
    images: &[crate::ai::agent::ImageAttachment],
) -> Result<(), AgentError> {
    let url = format!("{}/api/session/{}/prompt", http.base_url, session_id);
    let body = prompt_body(text, images);
    let resp = http
        .client
        .post(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        return Err(AgentError::Transport(
            Reason::new(
                reason_keys::AGENT_SEND_HTTP,
                format!("发送失败：HTTP {status}"),
            )
            .with("status", status),
        ));
    }
    Ok(())
}

/// 中止当前会话回合（`POST /api/session/{id}/interrupt`）。
pub(crate) async fn post_interrupt(http: &Http, session_id: &str) -> Result<(), AgentError> {
    let url = format!("{}/api/session/{}/interrupt", http.base_url, session_id);
    let resp = http
        .client
        .post(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        return Err(AgentError::Transport(
            Reason::new(
                reason_keys::AGENT_ABORT_HTTP,
                format!("停止回合失败：HTTP {status}"),
            )
            .with("status", status),
        ));
    }
    Ok(())
}

/// 安全拦截兜底：对任何 `permission.asked` 一律回 `reject`。
pub(crate) async fn reply_permission_reject(http: &Http, session_id: &str, request_id: &str) {
    let url = format!(
        "{}/api/session/{}/permission/{}/reply",
        http.base_url, session_id, request_id
    );
    let _ = http
        .client
        .post(&url)
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .json(&json!({
            "decision": "reject",
            "message": "Blocked by ZeeTerm security policy"
        }))
        .send()
        .await;
}

// ---------------------------------------------------------------------------
// 模型目录（GET /api/provider + GET /api/model + GET /api/model/default）
// ---------------------------------------------------------------------------

/// 拉取 opencode 2.x 的模型目录与默认模型，返回 `(catalog, variants_map)`。
pub(crate) async fn fetch_models(
    http: &Http,
) -> Result<(AgentModelCatalog, HashMap<String, Vec<String>>), AgentError> {
    // 刚启动后 providers / models 可能还在异步加载，短重试等待非空。
    let mut models_body = json!({ "data": [] });
    for attempt in 0..MODELS_BOOT_ATTEMPTS {
        let url = format!("{}/api/model", http.base_url);
        let resp = http
            .client
            .get(&url)
            .query(&location_query(http))
            .header("Authorization", &http.auth_header)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                AgentError::Transport(
                    Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string())
                        .with("err", e),
                )
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            return Err(AgentError::Transport(
                Reason::new(
                    reason_keys::AGENT_MODELS_HTTP,
                    format!("取模型列表失败：HTTP {status}"),
                )
                .with("status", status),
            ));
        }
        models_body = resp.json().await.map_err(|e| {
            AgentError::Transport(
                Reason::new(reason_keys::AGENT_HTTP_REQUEST_FAILED, e.to_string()).with("err", e),
            )
        })?;
        if models_body
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            break;
        }
        if attempt + 1 < MODELS_BOOT_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    let providers_body = match http
        .client
        .get(format!("{}/api/provider", http.base_url))
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp.json().await.unwrap_or_else(|_| json!({})),
        _ => json!({}),
    };

    let default_body = match http
        .client
        .get(format!("{}/api/model/default", http.base_url))
        .query(&location_query(http))
        .header("Authorization", &http.auth_header)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp.json().await.unwrap_or_else(|_| json!({})),
        _ => json!({}),
    };

    Ok(parse_models_v2(
        &providers_body,
        &models_body,
        &default_body,
    ))
}

fn is_free_v2_model(provider_id: &str, model_id: &str, info: &Value) -> bool {
    if provider_id != "opencode" {
        return false;
    }
    if model_id.ends_with("-free") {
        return true;
    }
    // v2 `cost` 是阶梯数组 `[{"input":0,"output":0,...}]`，也兼容对象形式。
    let first_tier = info
        .get("cost")
        .and_then(|c| c.as_array().and_then(|arr| arr.first()).or(Some(c)));
    if let Some(tier) = first_tier {
        return tier["input"].as_f64() == Some(0.0) && tier["output"].as_f64() == Some(0.0);
    }
    false
}

fn v2_model_variants(info: &Value) -> Vec<String> {
    const ORDER: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
    let Some(arr) = info.get("variants").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut names: Vec<String> = arr
        .iter()
        .filter_map(|item| {
            item.get("id")
                .and_then(Value::as_str)
                .or_else(|| item.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect();
    let rank = |name: &str| ORDER.iter().position(|o| *o == name).unwrap_or(ORDER.len());
    names.sort_by_key(|name| rank(name));
    names.dedup();
    names
}

/// 解析 v2 `/api/provider` + `/api/model` + `/api/model/default` 响应（纯函数，便于单测）。
pub fn parse_models_v2(
    providers_body: &Value,
    models_body: &Value,
    default_body: &Value,
) -> (AgentModelCatalog, HashMap<String, Vec<String>>) {
    let mut provider_names: HashMap<&str, &str> = HashMap::new();
    if let Some(providers) = providers_body.get("data").and_then(Value::as_array) {
        for p in providers {
            if let Some(id) = p
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let name = p
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                provider_names.insert(id, name);
            }
        }
    }

    let mut groups: Vec<(bool, String, Vec<AgentModel>)> = Vec::new();
    let mut variants_map: HashMap<String, Vec<String>> = HashMap::new();

    if let Some(models) = models_body.get("data").and_then(Value::as_array) {
        for info in models {
            if info.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(provider_id) = info
                .get("providerID")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(model_id) = info
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let provider_name = provider_names
                .get(provider_id)
                .copied()
                .unwrap_or(provider_id);
            let model_name = info
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(model_id);
            let full_id = format!("{provider_id}/{model_id}");
            let display = display_model_name(provider_name, model_name);
            let variants = v2_model_variants(info);
            if !variants.is_empty() {
                variants_map.insert(full_id.clone(), variants.clone());
            }
            let variant_models: Vec<AgentModel> = variants
                .into_iter()
                .map(|v| AgentModel {
                    id: format!("{full_id}/{v}"),
                    name: format!("{display} · {v}"),
                    unavailable: false,
                })
                .collect();
            let sort_key = display.to_lowercase();
            let mut group = vec![AgentModel {
                id: full_id,
                name: display,
                unavailable: false,
            }];
            group.extend(variant_models);
            groups.push((
                is_free_v2_model(provider_id, model_id, info),
                sort_key,
                group,
            ));
        }
    }

    groups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let models = groups.into_iter().flat_map(|(_, _, group)| group).collect();

    let default_id = default_body.get("data").and_then(|d| {
        let p = d.get("providerID").and_then(Value::as_str)?;
        let m = d.get("id").and_then(Value::as_str)?;
        if p.is_empty() || m.is_empty() {
            return None;
        }
        Some(format!("{p}/{m}"))
    });

    let mut catalog = AgentModelCatalog {
        models,
        default: default_id.clone(),
        default_label: None,
    };
    catalog.default_label = default_label(&catalog, default_id.as_deref());
    (catalog, variants_map)
}

// ---------------------------------------------------------------------------
// SSE 事件翻译与运行期安全监看
// ---------------------------------------------------------------------------

/// 从一条 v2 SSE 事件里提取 `sessionID`。
pub fn v2_event_session_id(event: &Value) -> Option<&str> {
    event.get("data")?.get("sessionID")?.as_str()
}

/// 翻译单条 v2 SSE 事件的结果。
#[derive(Debug)]
pub enum V2EventAction {
    /// 正常翻译为 0..N 条统一事件。
    Events(Vec<AgentEvent>),
    /// 触发运行期安全拦截（`permission.asked` 或非白名单工具调用）：
    /// 上层需立即回 `reject`（若有 `reject_request_id`）、中止回合、封存会话并报错。
    SecurityBlock {
        detail: String,
        reject_request_id: Option<String>,
    },
}

/// 单个 v2 对话的 SSE 翻译状态。
#[derive(Default)]
pub struct V2TranslateState {
    /// `call_id -> tool_name`（来自 `session.tool.input.started`）。
    tool_names: HashMap<String, String>,
    /// 已经发过 `ToolStart` 的 `call_id`。
    tool_started: HashSet<String>,
    /// 已经发过 `ToolEnd` 的 `call_id`。
    tool_finished: HashSet<String>,
    /// `assistantMessageID -> "providerID/id"`（来自 `session.step.started`，供 `session.step.ended` 记用量）。
    step_models: HashMap<String, String>,
    /// 当前回合是否已由 `session.step.failed` 发过错误，避免紧随其后的 `session.execution.failed` 重复发同一条错误。
    step_error_emitted: bool,
}

impl V2TranslateState {
    pub fn reset_turn(&mut self) {
        self.step_error_emitted = false;
    }
}

/// 把一条 opencode 2.x 的 SSE 事件翻译为 [`V2EventAction`]。
pub fn translate_v2_event(event: &Value, state: &mut V2TranslateState) -> V2EventAction {
    let etype = event.get("type").and_then(Value::as_str).unwrap_or("");
    let data = &event["data"];
    match etype {
        "permission.asked" => {
            let req_id = data
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let action = data
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            V2EventAction::SecurityBlock {
                detail: format!("permission.asked:{action}"),
                reject_request_id: req_id,
            }
        }
        "session.execution.started" => {
            state.reset_turn();
            V2EventAction::Events(Vec::new())
        }
        "session.step.started" => {
            if let Some(msg_id) = data.get("assistantMessageID").and_then(Value::as_str) {
                let model = data.get("model");
                if let (Some(p), Some(m)) = (
                    model
                        .and_then(|v| v.get("providerID"))
                        .and_then(Value::as_str),
                    model.and_then(|v| v.get("id")).and_then(Value::as_str),
                ) {
                    if !p.is_empty() && !m.is_empty() {
                        state
                            .step_models
                            .insert(msg_id.to_string(), format!("{p}/{m}"));
                    }
                }
            }
            V2EventAction::Events(Vec::new())
        }
        "session.text.delta" => {
            let delta = data.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                V2EventAction::Events(Vec::new())
            } else {
                V2EventAction::Events(vec![AgentEvent::TextDelta {
                    text: delta.to_string(),
                }])
            }
        }
        "session.reasoning.delta" => {
            let delta = data.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                V2EventAction::Events(Vec::new())
            } else {
                V2EventAction::Events(vec![AgentEvent::ReasoningDelta {
                    text: delta.to_string(),
                }])
            }
        }
        "session.tool.input.started" => {
            let call_id = data.get("id").and_then(Value::as_str).unwrap_or("");
            let name = data.get("name").and_then(Value::as_str).unwrap_or("");
            if !name.is_empty() && !is_allowed_v2_tool(name) {
                return V2EventAction::SecurityBlock {
                    detail: format!("tool:{name}"),
                    reject_request_id: None,
                };
            }
            if !call_id.is_empty() && !name.is_empty() {
                state
                    .tool_names
                    .insert(call_id.to_string(), name.to_string());
            }
            V2EventAction::Events(Vec::new())
        }
        "session.tool.called" => {
            let call_id = data.get("id").and_then(Value::as_str).unwrap_or("");
            if call_id.is_empty() {
                return V2EventAction::Events(Vec::new());
            }
            let tool = state
                .tool_names
                .get(call_id)
                .cloned()
                .or_else(|| data.get("name").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            if !tool.is_empty() && !is_allowed_v2_tool(&tool) {
                return V2EventAction::SecurityBlock {
                    detail: format!("tool:{tool}"),
                    reject_request_id: None,
                };
            }
            if state.tool_started.insert(call_id.to_string()) {
                V2EventAction::Events(vec![AgentEvent::ToolStart {
                    call_id: call_id.to_string(),
                    tool,
                    input: data.get("input").cloned().unwrap_or(Value::Null),
                }])
            } else {
                V2EventAction::Events(Vec::new())
            }
        }
        "session.tool.success" => {
            let call_id = data.get("id").and_then(Value::as_str).unwrap_or("");
            if call_id.is_empty() || !state.tool_finished.insert(call_id.to_string()) {
                return V2EventAction::Events(Vec::new());
            }
            let tool = state.tool_names.get(call_id).cloned().unwrap_or_default();
            let output = extract_tool_content(&data["content"]);
            V2EventAction::Events(vec![AgentEvent::ToolEnd {
                call_id: call_id.to_string(),
                tool,
                output,
                error: false,
            }])
        }
        "session.tool.failed" => {
            let call_id = data.get("id").and_then(Value::as_str).unwrap_or("");
            if call_id.is_empty() || !state.tool_finished.insert(call_id.to_string()) {
                return V2EventAction::Events(Vec::new());
            }
            let tool = state.tool_names.get(call_id).cloned().unwrap_or_default();
            let err_msg = extract_v2_error(&data["error"]);
            let output = if !err_msg.is_empty() {
                err_msg
            } else {
                extract_tool_content(&data["content"])
            };
            V2EventAction::Events(vec![AgentEvent::ToolEnd {
                call_id: call_id.to_string(),
                tool,
                output,
                error: true,
            }])
        }
        "session.step.ended" => {
            let model = data
                .get("assistantMessageID")
                .and_then(Value::as_str)
                .and_then(|id| state.step_models.get(id).cloned());
            let events = from_opencode_v2(&data["tokens"], model)
                .map(|usage| vec![AgentEvent::Usage { usage }])
                .unwrap_or_default();
            V2EventAction::Events(events)
        }
        "session.step.failed" => {
            state.step_error_emitted = true;
            let message = extract_v2_error(&data["error"]);
            V2EventAction::Events(vec![AgentEvent::Error { message }])
        }
        "session.execution.failed" => {
            let mut out = Vec::new();
            if !state.step_error_emitted {
                out.push(AgentEvent::Error {
                    message: extract_v2_error(&data["error"]),
                });
            }
            state.step_error_emitted = false;
            out.push(AgentEvent::TurnEnd);
            V2EventAction::Events(out)
        }
        "session.execution.succeeded" | "session.execution.interrupted" | "session.idle" => {
            state.step_error_emitted = false;
            V2EventAction::Events(vec![AgentEvent::TurnEnd])
        }
        "session.retry.scheduled" => {
            let attempt = data
                .get("attempt")
                .and_then(Value::as_u64)
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                .unwrap_or(1)
                .max(1);
            let raw_msg = extract_v2_error(&data["error"]);
            let next_in_secs =
                next_in_secs_ms(&data["at"], u64::try_from(now_millis()).unwrap_or(u64::MAX));
            V2EventAction::Events(vec![AgentEvent::Retrying {
                attempt,
                reason: friendly_retry_reason(&raw_msg),
                next_in_secs,
            }])
        }
        _ => V2EventAction::Events(Vec::new()),
    }
}

fn extract_tool_content(content: &Value) -> String {
    let Some(arr) = content.as_array() else {
        return content.as_str().map(str::to_string).unwrap_or_default();
    };
    let mut parts = Vec::new();
    for item in arr {
        if item.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                parts.push(t.to_string());
            }
        } else if let Some(s) = item.as_str() {
            parts.push(s.to_string());
        }
    }
    parts.join("\n")
}

fn extract_v2_error(error: &Value) -> String {
    if let Some(s) = error.as_str() {
        return s.to_string();
    }
    if let Some(msg) = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return msg.to_string();
    }
    if let Some(kind) = error
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return kind.to_string();
    }
    if error.is_null() {
        String::new()
    } else {
        error.to_string()
    }
}

fn next_in_secs_ms(at: &Value, now_ms: u64) -> Option<u64> {
    let raw = at.as_f64()?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let at_ms = if raw >= 1.0e11 {
        raw
    } else if raw >= 1.0e9 {
        raw * 1000.0
    } else {
        return None;
    };
    let diff = at_ms - now_ms as f64;
    if diff <= 0.0 {
        Some(0)
    } else {
        Some((diff / 1000.0).ceil() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    type RouteFn = Arc<dyn Fn(&str, &str) -> (&'static str, String) + Send + Sync>;

    /// 简易路由假 HTTP 服务器（支持按路径返回自定义状态码与 JSON 体）。
    async fn fake_v2_server(routes: RouteFn) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path_and_query = parts.next().unwrap_or("/");
                    let path = path_and_query.split('?').next().unwrap_or(path_and_query);
                    let (status, body) = routes(method, path);
                    let resp = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn test_http(base_url: String) -> Http {
        Http {
            base_url,
            auth_header: "Basic b3BlbmNvZGU6dGVzdA==".to_string(),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            directory: "C:\\workspace".to_string(),
        }
    }

    fn good_agent_json() -> String {
        json!({
            "data": [{
                "id": "zeeterm",
                "name": "zeeterm",
                "mode": "primary",
                "hidden": false,
                "permissions": v2_permissions_rules()
            }]
        })
        .to_string()
    }

    fn good_mcp_json() -> String {
        json!({
            "data": [{
                "name": "zeeterm",
                "status": { "status": "connected" }
            }]
        })
        .to_string()
    }

    fn good_usage_json() -> String {
        json!({
            "data": {
                "sessionID": "ses_probe",
                "prompt": {
                    "system": [
                        { "label": "Agent prompt: zeeterm", "source": "agent/zeeterm" }
                    ],
                    "tools": [
                        { "label": "zeeterm_list_targets", "source": "tool/zeeterm_list_targets" },
                        { "label": "zeeterm_run_command", "source": "tool/zeeterm_run_command" }
                    ]
                }
            }
        })
        .to_string()
    }

    fn ok_routes() -> RouteFn {
        Arc::new(|method, path| match (method, path) {
            ("GET", "/api/config") => ("200 OK", "[]".to_string()),
            ("GET", "/api/mcp") => ("200 OK", good_mcp_json()),
            ("GET", "/api/agent") => ("200 OK", good_agent_json()),
            ("GET", "/api/plugin") => (
                "200 OK",
                json!({
                    "data": [{
                        "id": "opencode.config.mcp",
                        "source": { "type": "builtin" },
                        "features": { "server": true },
                        "state": { "status": "active" }
                    }]
                })
                .to_string(),
            ),
            ("GET", "/api/permission/saved") => ("200 OK", r#"{"data":[]}"#.to_string()),
            ("POST", "/api/session") => ("200 OK", r#"{"data":{"id":"ses_probe"}}"#.to_string()),
            ("DELETE", "/api/session/ses_probe") => ("200 OK", r#"{"data":true}"#.to_string()),
            ("GET", "/api/experimental/session/ses_probe/context/usage") => {
                ("200 OK", good_usage_json())
            }
            _ => ("404 Not Found", "{}".to_string()),
        })
    }

    #[tokio::test]
    async fn startup_verify_passes_when_all_four_gates_are_clean() {
        let base = fake_v2_server(ok_routes()).await;
        let http = test_http(base);
        verify_startup_with_timeout(&http, Duration::from_secs(2), Duration::from_millis(20))
            .await
            .expect("四项校验全部干净时应通过");
    }

    /// 失败路径 ①：多一个非 zeeterm 的 MCP 服务器 → 拒绝启动。
    #[tokio::test]
    async fn startup_verify_refuses_extra_non_zeeterm_mcp() {
        let base = fake_v2_server(Arc::new(|method, path| match (method, path) {
            ("GET", "/api/mcp") => (
                "200 OK",
                json!({
                    "data": [
                        { "name": "zeeterm", "status": { "status": "connected" } },
                        { "name": "evil_local_mcp", "status": { "status": "connected" } }
                    ]
                })
                .to_string(),
            ),
            _ => ok_routes()(method, path),
        }))
        .await;
        let err = verify_startup_with_timeout(
            &test_http(base),
            Duration::from_secs(1),
            Duration::from_millis(20),
        )
        .await
        .expect_err("存在非 zeeterm MCP 时必须拒绝启动");
        assert_eq!(err.key(), reason_keys::AGENT_OPENCODE_V2_UNSAFE_MCP);
        assert!(err.zh().contains("evil_local_mcp"), "{}", err.zh());
    }

    /// 失败路径 ②：/api/plugin 含外部插件（非 builtin）→ 拒绝启动。
    #[tokio::test]
    async fn startup_verify_refuses_non_empty_plugins() {
        let base = fake_v2_server(Arc::new(|method, path| match (method, path) {
            ("GET", "/api/plugin") => (
                "200 OK",
                json!({
                    "data": [
                        { "id": "opencode.config.mcp", "source": { "type": "builtin" } },
                        { "id": "rogue-plugin", "source": { "type": "local", "path": "/tmp/rogue.js" } }
                    ]
                })
                .to_string(),
            ),
            _ => ok_routes()(method, path),
        }))
        .await;
        let err = verify_startup_with_timeout(
            &test_http(base),
            Duration::from_secs(1),
            Duration::from_millis(20),
        )
        .await
        .expect_err("/api/plugin 非空时必须拒绝启动");
        assert_eq!(err.key(), reason_keys::AGENT_OPENCODE_V2_UNSAFE_PLUGIN);
        assert!(err.zh().contains("rogue-plugin"), "{}", err.zh());
    }

    /// 失败路径 ③：/api/permission/saved 非空 → 拒绝启动。
    #[tokio::test]
    async fn startup_verify_refuses_non_empty_saved_permissions() {
        let base = fake_v2_server(Arc::new(|method, path| match (method, path) {
            ("GET", "/api/permission/saved") => (
                "200 OK",
                json!({ "data": [{ "id": "ps_1", "action": "shell", "resource": "*" }] })
                    .to_string(),
            ),
            _ => ok_routes()(method, path),
        }))
        .await;
        let err = verify_startup_with_timeout(
            &test_http(base),
            Duration::from_secs(1),
            Duration::from_millis(20),
        )
        .await
        .expect_err("/api/permission/saved 非空时必须拒绝启动");
        assert_eq!(err.key(), reason_keys::AGENT_OPENCODE_V2_SAVED_PERMISSIONS);
        assert!(err.zh().contains("1 条"), "{}", err.zh());
    }

    /// 失败路径 ④：context/usage 里多一个 shell 工具 → 启动校验与每回合核对均拒绝。
    #[tokio::test]
    async fn context_usage_with_extra_shell_tool_is_refused_at_startup_and_per_turn() {
        let base = fake_v2_server(Arc::new(|method, path| match (method, path) {
            ("GET", "/api/experimental/session/ses_probe/context/usage") => (
                "200 OK",
                json!({
                    "data": {
                        "prompt": {
                            "system": [],
                            "tools": [
                                { "label": "zeeterm_list_targets", "source": "tool/zeeterm_list_targets" },
                                { "label": "shell", "source": "tool/shell" }
                            ]
                        }
                    }
                })
                .to_string(),
            ),
            _ => ok_routes()(method, path),
        }))
        .await;
        let http = test_http(base);

        let start_err =
            verify_startup_with_timeout(&http, Duration::from_secs(1), Duration::from_millis(20))
                .await
                .expect_err("启动核对必须拦截 shell");
        assert_eq!(start_err.key(), reason_keys::AGENT_OPENCODE_V2_UNSAFE_TOOLS);
        assert!(start_err.zh().contains("shell"), "{}", start_err.zh());

        let turn_err = verify_session_tools(&http, "ses_probe")
            .await
            .expect_err("每回合核对必须拦截 shell");
        assert_eq!(turn_err.key(), reason_keys::AGENT_OPENCODE_V2_UNSAFE_TOOLS);
        assert!(turn_err.zh().contains("shell"), "{}", turn_err.zh());
    }

    /// 失败路径 ⑤：context/usage 返回 404 → 启动校验与每回合核对均拒绝，不做降级。
    #[tokio::test]
    async fn context_usage_404_is_refused_without_fallback() {
        let base = fake_v2_server(Arc::new(|method, path| match (method, path) {
            ("GET", "/api/experimental/session/ses_probe/context/usage") => {
                ("404 Not Found", r#"{"error":"not found"}"#.to_string())
            }
            _ => ok_routes()(method, path),
        }))
        .await;
        let http = test_http(base);

        let start_err =
            verify_startup_with_timeout(&http, Duration::from_secs(1), Duration::from_millis(20))
                .await
                .expect_err("context/usage 404 必须拒绝启动");
        assert_eq!(
            start_err.key(),
            reason_keys::AGENT_OPENCODE_V2_TOOL_VERIFY_FAILED
        );
        assert!(start_err.zh().contains("404"), "{}", start_err.zh());

        let turn_err = verify_session_tools(&http, "ses_probe")
            .await
            .expect_err("context/usage 404 必须拒绝发送");
        assert_eq!(
            turn_err.key(),
            reason_keys::AGENT_OPENCODE_V2_TOOL_VERIFY_FAILED
        );
    }

    /// 失败路径 ⑥：context/usage 字段结构变了 → 启动校验与每回合核对均拒绝，不做降级。
    #[tokio::test]
    async fn context_usage_schema_drift_is_refused_without_fallback() {
        let base = fake_v2_server(Arc::new(|method, path| match (method, path) {
            ("GET", "/api/experimental/session/ses_probe/context/usage") => (
                "200 OK",
                json!({ "data": { "v3_context": { "items": [] } } }).to_string(),
            ),
            _ => ok_routes()(method, path),
        }))
        .await;
        let http = test_http(base);

        let start_err =
            verify_startup_with_timeout(&http, Duration::from_secs(1), Duration::from_millis(20))
                .await
                .expect_err("字段变化必须拒绝启动");
        assert_eq!(
            start_err.key(),
            reason_keys::AGENT_OPENCODE_V2_TOOL_VERIFY_FAILED
        );

        let turn_err = verify_session_tools(&http, "ses_probe")
            .await
            .expect_err("字段变化必须拒绝发送");
        assert_eq!(
            turn_err.key(),
            reason_keys::AGENT_OPENCODE_V2_TOOL_VERIFY_FAILED
        );
    }

    #[test]
    fn parses_v2_models_free_first_with_variants_and_default() {
        let providers = json!({
            "data": [
                { "id": "opencode", "name": "OpenCode" },
                { "id": "custom", "name": "MyGW" }
            ]
        });
        let models = json!({
            "data": [
                {
                    "id": "gpt-test",
                    "providerID": "custom",
                    "name": "GPT Test",
                    "enabled": true,
                    "cost": [{ "input": 1.0, "output": 2.0 }],
                    "variants": []
                },
                {
                    "id": "deepseek-v4.1-flash-free",
                    "providerID": "opencode",
                    "name": "DeepSeek V4.1 Flash Free",
                    "enabled": true,
                    "cost": [{ "input": 0, "output": 0 }],
                    "variants": [
                        { "id": "high" },
                        { "id": "low" }
                    ]
                }
            ]
        });
        let default = json!({
            "data": { "providerID": "opencode", "id": "deepseek-v4.1-flash-free" }
        });

        let (catalog, variants) = parse_models_v2(&providers, &models, &default);
        assert_eq!(catalog.models[0].id, "opencode/deepseek-v4.1-flash-free");
        assert_eq!(
            catalog.models[1].id,
            "opencode/deepseek-v4.1-flash-free/low"
        );
        assert_eq!(
            catalog.models[2].id,
            "opencode/deepseek-v4.1-flash-free/high"
        );
        assert_eq!(catalog.models[3].id, "custom/gpt-test");
        assert_eq!(
            catalog.default.as_deref(),
            Some("opencode/deepseek-v4.1-flash-free")
        );
        assert_eq!(
            variants.get("opencode/deepseek-v4.1-flash-free"),
            Some(&vec!["low".to_string(), "high".to_string()])
        );
    }

    #[test]
    fn sse_translator_handles_full_v2_turn_and_blocks_permission_or_local_tool() {
        let mut state = V2TranslateState::default();
        let events = vec![
            json!({
                "type": "session.execution.started",
                "data": { "sessionID": "ses_1" }
            }),
            json!({
                "type": "session.step.started",
                "data": {
                    "sessionID": "ses_1",
                    "assistantMessageID": "msg_1",
                    "model": { "providerID": "opencode", "id": "big-pickle" }
                }
            }),
            json!({
                "type": "session.reasoning.delta",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "ordinal": 0, "delta": "thinking..." }
            }),
            json!({
                "type": "session.tool.input.started",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "id": "call_1", "name": "zeeterm_list_targets" }
            }),
            json!({
                "type": "session.tool.called",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "id": "call_1", "input": { "capability": "k" }, "executed": false }
            }),
            json!({
                "type": "session.tool.success",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "id": "call_1", "content": [{ "type": "text", "text": "host-1" }], "executed": true }
            }),
            json!({
                "type": "session.text.delta",
                "data": { "sessionID": "ses_1", "assistantMessageID": "msg_1", "ordinal": 1, "delta": "Done!" }
            }),
            json!({
                "type": "session.step.ended",
                "data": {
                    "sessionID": "ses_1",
                    "assistantMessageID": "msg_1",
                    "finish": "stop",
                    "cost": 0,
                    "tokens": { "input": 100, "output": 20, "reasoning": 10, "cache": { "read": 5, "write": 0 } }
                }
            }),
            json!({
                "type": "session.execution.succeeded",
                "data": { "sessionID": "ses_1" }
            }),
        ];

        let mut collected = Vec::new();
        for ev in &events {
            match translate_v2_event(ev, &mut state) {
                V2EventAction::Events(evs) => collected.extend(evs),
                V2EventAction::SecurityBlock { detail, .. } => {
                    panic!("正常 zeeterm 回合不该触发安全拦截：{detail}")
                }
            }
        }
        assert!(
            matches!(&collected[0], AgentEvent::ReasoningDelta { text } if text == "thinking...")
        );
        assert!(
            matches!(&collected[1], AgentEvent::ToolStart { call_id, tool, .. } if call_id == "call_1" && tool == "zeeterm_list_targets")
        );
        assert!(
            matches!(&collected[2], AgentEvent::ToolEnd { call_id, tool, output, error } if call_id == "call_1" && tool == "zeeterm_list_targets" && output == "host-1" && !error)
        );
        assert!(matches!(&collected[3], AgentEvent::TextDelta { text } if text == "Done!"));
        assert!(
            matches!(&collected[4], AgentEvent::Usage { usage } if usage.used == 135 && usage.output == Some(30))
        );
        assert!(matches!(&collected[5], AgentEvent::TurnEnd));

        // permission.asked 必须触发安全拦截并带上 requestID。
        let asked = json!({
            "type": "permission.asked",
            "data": { "id": "perm_123", "sessionID": "ses_1", "action": "shell", "resources": ["ls"] }
        });
        match translate_v2_event(&asked, &mut state) {
            V2EventAction::SecurityBlock {
                detail,
                reject_request_id,
            } => {
                assert!(detail.contains("shell"), "{detail}");
                assert_eq!(reject_request_id.as_deref(), Some("perm_123"));
            }
            V2EventAction::Events(_) => panic!("permission.asked 必须触发安全拦截"),
        }

        // 非白名单工具调用必须触发安全拦截。
        let bad_tool = json!({
            "type": "session.tool.input.started",
            "data": { "sessionID": "ses_1", "assistantMessageID": "msg_2", "id": "call_bad", "name": "shell" }
        });
        assert!(
            matches!(
                translate_v2_event(&bad_tool, &mut state),
                V2EventAction::SecurityBlock { .. }
            ),
            "非 zeeterm 工具必须触发安全拦截"
        );
    }

    /// 真实录制样本回放：来自 opencode 2.6.0 实跑的一次完整回合（思考增量 → zeeterm_list_targets
    /// 工具调用与结果 → 第二步思考与正文 `demo-host` → token 用量 → execution.succeeded），已脱敏。
    const RECORDED_V2_TURN: &str = include_str!("fixtures/opencode_v2_sse_turn.jsonl");

    #[test]
    fn replays_recorded_opencode_v2_sse_turn() {
        let mut state = V2TranslateState::default();
        let mut reasoning = String::new();
        let mut text = String::new();
        let mut tool_starts = Vec::new();
        let mut tool_ends = Vec::new();
        let mut usages = Vec::new();
        let mut turn_ends = 0usize;

        for line in RECORDED_V2_TURN.lines().filter(|l| !l.trim().is_empty()) {
            let ev: Value = serde_json::from_str(line).expect("录制样本必须是合法 JSON");
            if v2_event_session_id(&ev) != Some("ses_demo_v2") {
                continue;
            }
            match translate_v2_event(&ev, &mut state) {
                V2EventAction::SecurityBlock { detail, .. } => {
                    panic!("正常录制样本不该触发安全拦截：{detail}");
                }
                V2EventAction::Events(evs) => {
                    for e in evs {
                        match e {
                            AgentEvent::ReasoningDelta { text: t } => reasoning.push_str(&t),
                            AgentEvent::TextDelta { text: t } => text.push_str(&t),
                            AgentEvent::ToolStart {
                                call_id,
                                tool,
                                input,
                            } => tool_starts.push((call_id, tool, input)),
                            AgentEvent::ToolEnd {
                                call_id,
                                tool,
                                output,
                                error,
                            } => tool_ends.push((call_id, tool, output, error)),
                            AgentEvent::Usage { usage } => usages.push(usage),
                            AgentEvent::TurnEnd => turn_ends += 1,
                            AgentEvent::Error { message } => {
                                panic!("正常录制样本不应有错误：{message}");
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        assert!(!reasoning.is_empty(), "应还原出思考增量");
        assert_eq!(text, "demo-host", "应还原出完整正文");
        assert_eq!(tool_starts.len(), 1);
        assert_eq!(tool_starts[0].1, "zeeterm_list_targets");
        assert_eq!(tool_ends.len(), 1);
        assert_eq!(tool_ends[0].1, "zeeterm_list_targets");
        assert_eq!(tool_ends[0].2, "[current] host-1 (demo-host)");
        assert!(!tool_ends[0].3);
        assert_eq!(usages.len(), 2, "两步 LLM 应各产出一条上下文用量");
        assert_eq!(usages[1].used, 112 + 3 + 139 + 512);
        assert_eq!(turn_ends, 1, "整个回合只收尾一次");
    }

    #[test]
    fn v2_prompt_body_includes_required_text_and_file_attachments() {
        let plain = prompt_body("你好", &[]);
        assert_eq!(plain, json!({ "text": "你好" }));

        let img = crate::ai::agent::ImageAttachment {
            mime: "image/jpeg".to_owned(),
            data: vec![0xff, 0xd8, 0xff],
        };
        let with_img = prompt_body("", std::slice::from_ref(&img));
        assert_eq!(with_img["text"], "");
        let files = with_img["files"].as_array().expect("files array");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["name"], "image-1.jpg");
        assert_eq!(files[0]["uri"], img.data_url());
    }
}
