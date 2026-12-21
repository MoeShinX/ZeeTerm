//! OpenAI Responses API（`POST {base}/responses`）：请求体构造 + SSE 流解析。
//!
//! 核对依据为 OpenAI 当前官方文档（2026-12-16，链接汇总在交付报告里）：
//! - POST `/responses` 请求模型与响应对象：`https://developers.openai.com/api/reference/resources/responses/methods/create/`
//! - 流式事件：`https://developers.openai.com/api/reference/resources/responses/streaming-events/`
//! - 工具调用：`https://developers.openai.com/api/docs/guides/function-calling?api-mode=responses`
//! - 迁移指南：`https://developers.openai.com/api/docs/guides/migrate-to-responses`
//!
//! # 请求
//! - 地址：`{base_url}/responses`，Base URL 由用户填（已带版本段如 `/v1`）；已经以
//!   `/responses` 结尾就不再追加。
//! - 鉴权：`Authorization: Bearer <key>`；Key 为空（勾选「不需要 Key」）时不发此头。
//! - 固定发 `stream: true` 与 `store: false`（不依赖服务端保存状态，不使用 `previous_response_id`，
//!   每次都带上本地完整对话历史）。
//! - 系统提示词走 `instructions`（为空则省略）；对话历史走 `input` 数组：
//!   - `Message::User` → `{"role": "user", "content": text}`
//!   - `Message::Assistant` → 先按原序回传带加密内容的 `ReasoningBlock::ResponsesItem`（`type: "reasoning"`；
//!     没有 `encrypted_content` 的不回传，因为 `store: false` 下只带 id 会被服务端拒绝），
//!     再写非空正文 `{"role": "assistant", "content": text}`，再写每个工具调用
//!     `{"type": "function_call", "call_id": ..., "name": ..., "arguments": ...}`。
//!     其它 provider 产出的 `Thinking` / `Redacted` 块按约定忽略。
//!   - `Message::ToolResult` → `{"type": "function_call_output", "call_id": ..., "output": ...}`
//! - 输出上限：`max_output_tokens`。
//! - 工具定义：`{"type": "function", "name": ..., "description": ..., "parameters": ...}`（扁平结构）。
//! - 思考参数（由上层能力识别 + 用户手动覆盖折算进 `request.reasoning`）：
//!   - `Effort("none")` → 仅发 `reasoning: {"effort": "none"}`（不带 `summary` / `include`）；
//!   - 其它 `Effort(e)` → `reasoning: {"effort": e, "summary": "auto"}` + `include: ["reasoning.encrypted_content"]`；
//!   - `Auto` / `Budget(_)` → `reasoning: {"summary": "auto"}` + `include: ["reasoning.encrypted_content"]`；
//!   - `Off` / `Unspecified` → 两者都不发，避免非推理模型报 400。
//!
//! # 流
//! - `response.output_text.delta` → `StreamEvent::TextDelta`
//! - `response.reasoning_summary_text.delta` → `StreamEvent::ReasoningDelta`
//! - `response.output_item.added`（`type == "function_call"`）→ `StreamEvent::ToolCallStart`
//! - `response.function_call_arguments.delta` → `StreamEvent::ToolCallArgsDelta`
//! - `response.function_call_arguments.done` → 补齐未收过增量的完整参数并结束该调用
//! - `response.output_item.done`：
//!   - `type == "reasoning"` → 产出 `StreamEvent::ResponsesReasoningItem`（带着 `id`、
//!     `encrypted_content`、`summary`；若此前没收过任何摘要增量但 `summary` 非空，也补发一条
//!     `ReasoningDelta` 给界面展示）
//!   - `type == "function_call"` → 兜底启动 / 补参数 / 结束该调用
//!   - `type == "message"` → 兜底未收过文本增量的纯正文，并检查是否含 `refusal`
//! - `response.completed` → 先发 `Usage`（`input = input_tokens - cached_tokens`，与全仓口径一致），
//!   再发 `Stop`（有工具调用报 `ToolUse`，有 refusal 报 `ContentFilter`，否则 `EndTurn`）
//! - `response.incomplete` → 发 `Usage` + `Stop`（按 `incomplete_details.reason` 映射）
//! - `response.failed` / `error` → 发 `StreamEvent::Error`
//! - 其它或未知事件类型：忽略。

use serde_json::{json, Map, Value};

use super::error::ProviderError;
use super::openai_chat::temperature_json;
use super::sse::SseEvent;
use super::types::{
    AssistantMessage, ChatRequest, Message, ReasoningBlock, ReasoningParam, StopReason,
    StreamEvent, Usage,
};

/// 完整地址。
pub fn endpoint_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/responses") {
        base.to_string()
    } else {
        format!("{base}/responses")
    }
}

fn push_assistant_items(out: &mut Vec<Value>, assistant: &AssistantMessage) {
    for block in &assistant.reasoning {
        if let ReasoningBlock::ResponsesItem {
            id,
            encrypted_content,
            summary,
        } = block
        {
            // 我们固定 `store: false`，服务端不保留 reasoning item：只带 id 回传会被拒
            // （"Item with id ... not found"），整轮失败。网关没给加密内容的思考块就不回传，
            // 模型少了上一轮的思考，但对话能继续。
            let Some(enc) = encrypted_content.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            let mut item = Map::new();
            item.insert("type".into(), json!("reasoning"));
            if !id.is_empty() {
                item.insert("id".into(), json!(id));
            }
            let summary_items: Vec<Value> = summary
                .iter()
                .map(|text| json!({"type": "summary_text", "text": text}))
                .collect();
            item.insert("summary".into(), Value::Array(summary_items));
            item.insert("encrypted_content".into(), json!(enc));
            out.push(Value::Object(item));
        }
    }
    if !assistant.text.is_empty() {
        out.push(json!({
            "role": "assistant",
            "content": assistant.text,
        }));
    }
    for call in &assistant.tool_calls {
        out.push(json!({
            "type": "function_call",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments.to_string(),
        }));
    }
}

/// 构造请求体。
pub fn build_body(request: &ChatRequest) -> Value {
    let mut input: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message {
            Message::User { text } => {
                input.push(json!({"role": "user", "content": text}));
            }
            Message::UserWithImages { text, images } => {
                let mut parts = Vec::with_capacity(images.len() + 1);
                if !text.trim().is_empty() || images.is_empty() {
                    parts.push(json!({"type": "input_text", "text": text}));
                }
                for image in images {
                    parts.push(json!({
                        "type": "input_image",
                        "image_url": image.data_url(),
                    }));
                }
                input.push(json!({"role": "user", "content": parts}));
            }
            Message::Assistant(assistant) => push_assistant_items(&mut input, assistant),
            Message::ToolResult {
                call_id, content, ..
            } => {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": content,
                }));
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("input".into(), Value::Array(input));
    body.insert("stream".into(), json!(true));
    body.insert("store".into(), json!(false));
    if !request.system.is_empty() {
        body.insert("instructions".into(), json!(request.system));
    }
    if request.max_output_tokens > 0 {
        body.insert("max_output_tokens".into(), json!(request.max_output_tokens));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    match &request.reasoning {
        ReasoningParam::Effort(effort) if effort == "none" => {
            body.insert("reasoning".into(), json!({"effort": "none"}));
        }
        ReasoningParam::Effort(effort) => {
            body.insert(
                "reasoning".into(),
                json!({"effort": effort, "summary": "auto"}),
            );
            body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        }
        ReasoningParam::Auto | ReasoningParam::Budget(_) => {
            body.insert("reasoning".into(), json!({"summary": "auto"}));
            body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        }
        ReasoningParam::Off | ReasoningParam::Unspecified => {}
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), temperature_json(temperature));
    }
    Value::Object(body)
}

#[derive(Debug)]
struct CallSlot {
    item_id: Option<String>,
    output_index: Option<i64>,
    call_id: String,
    name: String,
    started: bool,
    saw_args_delta: bool,
    ended: bool,
}

/// OpenAI Responses SSE 流解码器。
#[derive(Debug, Default)]
pub struct ResponsesDecoder {
    slots: Vec<CallSlot>,
    saw_reasoning_delta: bool,
    saw_text_delta_ids: Vec<String>,
    saw_any_text_delta: bool,
    saw_refusal: bool,
    done_seen: bool,
    errored: bool,
    synth_counter: u32,
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn usage_from(value: &Value) -> Usage {
    let num = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
    let input_total = num(value.get("input_tokens"));
    let cached = num(value
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens")));
    let output = num(value.get("output_tokens"));
    Usage {
        input: input_total.saturating_sub(cached),
        output,
        cache_read: cached,
        cache_write: 0,
    }
}

fn extract_summary(item: &Value) -> Vec<String> {
    item.get("summary")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|part| {
                    str_field(part, "text")
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_error(value: &Value) -> ProviderError {
    let err_obj = value
        .get("error")
        .filter(|e| e.is_object())
        .unwrap_or(value);
    let kind = str_field(err_obj, "code")
        .or_else(|| str_field(err_obj, "type"))
        .unwrap_or("");
    let message = str_field(err_obj, "message")
        .or_else(|| value.get("error").and_then(Value::as_str))
        .unwrap_or("");
    ProviderError::from_stream_error(kind, message)
}

impl ResponsesDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_done(&self) -> bool {
        self.done_seen || self.errored
    }

    pub fn push(&mut self, event: &SseEvent) -> Vec<StreamEvent> {
        let data = event.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Vec::new();
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let kind = str_field(&chunk, "type")
            .or(event.event.as_deref())
            .unwrap_or("");

        let mut out = Vec::new();
        match kind {
            "response.output_text.delta" => {
                if let Some(delta) = str_field(&chunk, "delta").filter(|t| !t.is_empty()) {
                    if let Some(item_id) = str_field(&chunk, "item_id") {
                        if !self.saw_text_delta_ids.iter().any(|id| id == item_id) {
                            self.saw_text_delta_ids.push(item_id.to_string());
                        }
                    }
                    self.saw_any_text_delta = true;
                    out.push(StreamEvent::TextDelta {
                        text: delta.to_string(),
                    });
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = str_field(&chunk, "delta").filter(|t| !t.is_empty()) {
                    self.saw_reasoning_delta = true;
                    out.push(StreamEvent::ReasoningDelta {
                        text: delta.to_string(),
                    });
                }
            }
            "response.output_item.added" => {
                let output_index = chunk.get("output_index").and_then(Value::as_i64);
                if let Some(item) = chunk.get("item") {
                    match str_field(item, "type").unwrap_or("") {
                        "function_call" => self.on_call_added(output_index, item, &mut out),
                        "reasoning" => self.saw_reasoning_delta = false,
                        _ => {}
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let item_id = str_field(&chunk, "item_id");
                let output_index = chunk.get("output_index").and_then(Value::as_i64);
                if let Some(delta) = str_field(&chunk, "delta").filter(|t| !t.is_empty()) {
                    if let Some(idx) = self.find_slot(item_id, output_index, None) {
                        let slot = &mut self.slots[idx];
                        slot.saw_args_delta = true;
                        out.push(StreamEvent::ToolCallArgsDelta {
                            id: slot.call_id.clone(),
                            json_fragment: delta.to_string(),
                        });
                    }
                }
            }
            "response.function_call_arguments.done" => {
                let item_id = str_field(&chunk, "item_id");
                let output_index = chunk.get("output_index").and_then(Value::as_i64);
                let args = str_field(&chunk, "arguments").filter(|t| !t.is_empty());
                if let Some(idx) = self.find_slot(item_id, output_index, None) {
                    let slot = &mut self.slots[idx];
                    if !slot.saw_args_delta {
                        if let Some(full) = args {
                            slot.saw_args_delta = true;
                            out.push(StreamEvent::ToolCallArgsDelta {
                                id: slot.call_id.clone(),
                                json_fragment: full.to_string(),
                            });
                        }
                    }
                    if !slot.ended && slot.started {
                        slot.ended = true;
                        out.push(StreamEvent::ToolCallEnd {
                            id: slot.call_id.clone(),
                        });
                    }
                }
            }
            "response.output_item.done" => {
                let output_index = chunk.get("output_index").and_then(Value::as_i64);
                if let Some(item) = chunk.get("item") {
                    match str_field(item, "type").unwrap_or("") {
                        "function_call" => self.on_call_done(output_index, item, &mut out),
                        "reasoning" => self.on_reasoning_done(item, &mut out),
                        "message" => self.on_message_done(item, &mut out),
                        _ => {}
                    }
                }
            }
            "response.completed" => {
                self.end_open_calls(&mut out);
                let response = chunk.get("response");
                if let Some(usage) = response
                    .and_then(|r| r.get("usage"))
                    .filter(|u| u.is_object())
                {
                    out.push(StreamEvent::usage(usage_from(usage)));
                }
                let had_calls = self.slots.iter().any(|s| s.started)
                    || response
                        .and_then(|r| r.get("output"))
                        .and_then(Value::as_array)
                        .is_some_and(|items| {
                            items
                                .iter()
                                .any(|i| str_field(i, "type") == Some("function_call"))
                        });
                let reason = if had_calls {
                    StopReason::ToolUse
                } else if self.saw_refusal {
                    StopReason::ContentFilter
                } else {
                    StopReason::EndTurn
                };
                out.push(StreamEvent::Stop { reason });
                self.done_seen = true;
            }
            "response.incomplete" => {
                self.end_open_calls(&mut out);
                let response = chunk.get("response");
                if let Some(usage) = response
                    .and_then(|r| r.get("usage"))
                    .filter(|u| u.is_object())
                {
                    out.push(StreamEvent::usage(usage_from(usage)));
                }
                let raw_reason = response
                    .and_then(|r| r.get("incomplete_details"))
                    .and_then(|d| str_field(d, "reason"));
                let reason = match raw_reason {
                    Some("max_output_tokens") | None => StopReason::MaxTokens,
                    Some("content_filter") => StopReason::ContentFilter,
                    Some(other) => StopReason::Other(other.to_string()),
                };
                out.push(StreamEvent::Stop { reason });
                self.done_seen = true;
            }
            "response.failed" => {
                self.errored = true;
                let source = chunk.get("response").unwrap_or(&chunk);
                out.push(StreamEvent::Error {
                    error: extract_error(source),
                });
            }
            "error" => {
                self.errored = true;
                out.push(StreamEvent::Error {
                    error: extract_error(&chunk),
                });
            }
            _ => {}
        }
        out
    }

    pub fn finish(&mut self) -> Result<Vec<StreamEvent>, ProviderError> {
        if self.done_seen || self.errored {
            return Ok(Vec::new());
        }
        Err(ProviderError::interrupted(
            "流在结束标记（response.completed）之前就关了",
        ))
    }

    fn next_synth_id(&mut self) -> String {
        self.synth_counter += 1;
        format!("call_{}", self.synth_counter)
    }

    fn find_slot(
        &self,
        item_id: Option<&str>,
        output_index: Option<i64>,
        call_id: Option<&str>,
    ) -> Option<usize> {
        if let Some(id) = item_id.filter(|s| !s.is_empty()) {
            if let Some(pos) = self
                .slots
                .iter()
                .rposition(|s| s.item_id.as_deref() == Some(id))
            {
                return Some(pos);
            }
        }
        if let Some(cid) = call_id.filter(|s| !s.is_empty()) {
            if let Some(pos) = self.slots.iter().rposition(|s| s.call_id == cid) {
                return Some(pos);
            }
        }
        if let Some(oi) = output_index {
            if let Some(pos) = self.slots.iter().rposition(|s| s.output_index == Some(oi)) {
                return Some(pos);
            }
        }
        None
    }

    fn on_call_added(
        &mut self,
        output_index: Option<i64>,
        item: &Value,
        out: &mut Vec<StreamEvent>,
    ) {
        let item_id = str_field(item, "id").filter(|s| !s.is_empty());
        let call_id = str_field(item, "call_id")
            .filter(|s| !s.is_empty())
            .or(item_id)
            .map(str::to_string)
            .unwrap_or_else(|| self.next_synth_id());
        let name = str_field(item, "name").unwrap_or("").to_string();
        let initial_args = str_field(item, "arguments").filter(|s| !s.is_empty());

        let idx = if let Some(existing) = self.find_slot(item_id, output_index, Some(&call_id)) {
            existing
        } else {
            self.slots.push(CallSlot {
                item_id: item_id.map(str::to_string),
                output_index,
                call_id: call_id.clone(),
                name: name.clone(),
                started: false,
                saw_args_delta: false,
                ended: false,
            });
            self.slots.len() - 1
        };
        let slot = &mut self.slots[idx];
        if !slot.started && !slot.name.is_empty() {
            slot.started = true;
            out.push(StreamEvent::ToolCallStart {
                id: slot.call_id.clone(),
                name: slot.name.clone(),
            });
        }
        if let Some(args) = initial_args {
            slot.saw_args_delta = true;
            out.push(StreamEvent::ToolCallArgsDelta {
                id: slot.call_id.clone(),
                json_fragment: args.to_string(),
            });
        }
    }

    fn on_call_done(
        &mut self,
        output_index: Option<i64>,
        item: &Value,
        out: &mut Vec<StreamEvent>,
    ) {
        let item_id = str_field(item, "id").filter(|s| !s.is_empty());
        let call_id = str_field(item, "call_id")
            .filter(|s| !s.is_empty())
            .or(item_id)
            .map(str::to_string);
        let name = str_field(item, "name").filter(|s| !s.is_empty());
        let args = str_field(item, "arguments").filter(|s| !s.is_empty());

        let idx = match self.find_slot(item_id, output_index, call_id.as_deref()) {
            Some(pos) => pos,
            None => {
                let resolved_call_id = call_id.unwrap_or_else(|| self.next_synth_id());
                self.slots.push(CallSlot {
                    item_id: item_id.map(str::to_string),
                    output_index,
                    call_id: resolved_call_id,
                    name: name.unwrap_or("").to_string(),
                    started: false,
                    saw_args_delta: false,
                    ended: false,
                });
                self.slots.len() - 1
            }
        };
        let slot = &mut self.slots[idx];
        if slot.name.is_empty() {
            if let Some(n) = name {
                slot.name = n.to_string();
            }
        }
        if !slot.started && !slot.name.is_empty() {
            slot.started = true;
            out.push(StreamEvent::ToolCallStart {
                id: slot.call_id.clone(),
                name: slot.name.clone(),
            });
        }
        if !slot.saw_args_delta {
            if let Some(full) = args {
                slot.saw_args_delta = true;
                out.push(StreamEvent::ToolCallArgsDelta {
                    id: slot.call_id.clone(),
                    json_fragment: full.to_string(),
                });
            }
        }
        if !slot.ended && slot.started {
            slot.ended = true;
            out.push(StreamEvent::ToolCallEnd {
                id: slot.call_id.clone(),
            });
        }
    }

    fn on_reasoning_done(&mut self, item: &Value, out: &mut Vec<StreamEvent>) {
        let id = str_field(item, "id").unwrap_or("").to_string();
        let encrypted_content = str_field(item, "encrypted_content")
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let summary = extract_summary(item);
        if !self.saw_reasoning_delta && !summary.is_empty() {
            out.push(StreamEvent::ReasoningDelta {
                text: summary.join("\n"),
            });
        }
        self.saw_reasoning_delta = false;
        if !id.is_empty() || encrypted_content.is_some() || !summary.is_empty() {
            out.push(StreamEvent::ResponsesReasoningItem {
                id,
                encrypted_content,
                summary,
            });
        }
    }

    fn on_message_done(&mut self, item: &Value, out: &mut Vec<StreamEvent>) {
        let item_id = str_field(item, "id");
        let already_streamed = match item_id {
            Some(id) => self.saw_text_delta_ids.iter().any(|seen| seen == id),
            None => self.saw_any_text_delta,
        };
        let Some(parts) = item.get("content").and_then(Value::as_array) else {
            return;
        };
        for part in parts {
            match str_field(part, "type").unwrap_or("") {
                "output_text" if !already_streamed => {
                    if let Some(text) = str_field(part, "text").filter(|t| !t.is_empty()) {
                        out.push(StreamEvent::TextDelta {
                            text: text.to_string(),
                        });
                    }
                }
                "refusal" => {
                    self.saw_refusal = true;
                    if !already_streamed {
                        if let Some(text) = str_field(part, "refusal").filter(|t| !t.is_empty()) {
                            out.push(StreamEvent::TextDelta {
                                text: text.to_string(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn end_open_calls(&mut self, out: &mut Vec<StreamEvent>) {
        for slot in &mut self.slots {
            if slot.started && !slot.ended {
                slot.ended = true;
                out.push(StreamEvent::ToolCallEnd {
                    id: slot.call_id.clone(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::agent::builtin::provider::error::ErrorKind;
    use crate::ai::agent::builtin::provider::sse::SseParser;
    use crate::ai::agent::builtin::provider::types::{ToolCall, ToolSpec, TurnAccumulator};

    fn base_request() -> ChatRequest {
        ChatRequest {
            model: "gpt-5.2".to_string(),
            system: "You are a helpful ops assistant.".to_string(),
            messages: vec![Message::User {
                text: "check disk".to_string(),
            }],
            tools: Vec::new(),
            max_output_tokens: 2048,
            reasoning: ReasoningParam::Unspecified,
            temperature: None,
            cache_hint: false,
        }
    }

    fn feed_sse(raw: &str) -> (Vec<StreamEvent>, Result<Vec<StreamEvent>, ProviderError>) {
        let mut parser = SseParser::new();
        let mut decoder = ResponsesDecoder::new();
        let mut events = Vec::new();
        for sse in parser.push(raw.as_bytes()) {
            events.extend(decoder.push(&sse));
            if decoder.is_done() {
                break;
            }
        }
        if !decoder.is_done() {
            for sse in parser.finish() {
                events.extend(decoder.push(&sse));
            }
        }
        let end = decoder.finish();
        (events, end)
    }

    #[test]
    fn endpoint_url_appends_responses_unless_already_present() {
        assert_eq!(
            endpoint_url("https://api.example.com/v1"),
            "https://api.example.com/v1/responses"
        );
        assert_eq!(
            endpoint_url("https://api.example.com/v1/"),
            "https://api.example.com/v1/responses"
        );
        assert_eq!(
            endpoint_url("https://api.example.com/v1/responses"),
            "https://api.example.com/v1/responses"
        );
        assert_eq!(
            endpoint_url("https://api.example.com/v1/responses/"),
            "https://api.example.com/v1/responses"
        );
    }

    #[test]
    fn build_body_sets_store_false_and_maps_multiturn_tools_and_reasoning() {
        let mut req = base_request();
        req.reasoning = ReasoningParam::Effort("high".into());
        req.tools = vec![ToolSpec {
            name: "run_cmd".into(),
            description: "run shell command".into(),
            input_schema: json!({"type": "object", "properties": {"cmd": {"type": "string"}}}),
        }];
        req.messages = vec![
            Message::User {
                text: "check disk".into(),
            },
            Message::Assistant(AssistantMessage {
                text: "Let me check.".into(),
                reasoning: vec![
                    ReasoningBlock::Thinking {
                        text: "foreign thinking".into(),
                        signature: Some("sig".into()),
                    },
                    ReasoningBlock::Redacted {
                        data: "foreign-redacted".into(),
                    },
                    ReasoningBlock::ResponsesItem {
                        id: "rs_1".into(),
                        encrypted_content: Some("enc_blob_1".into()),
                        summary: vec!["Check df -h".into()],
                    },
                ],
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "run_cmd".into(),
                    arguments: json!({"cmd": "df -h"}),
                }],
            }),
            Message::ToolResult {
                call_id: "call_1".into(),
                content: "/dev/sda1 40%".into(),
                is_error: false,
            },
        ];

        let body = build_body(&req);
        assert_eq!(body["model"], "gpt-5.2");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["instructions"], "You are a helpful ops assistant.");
        assert_eq!(body["max_output_tokens"], 2048);
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(
            body["reasoning"],
            json!({"effort": "high", "summary": "auto"})
        );
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(
            body["tools"],
            json!([{
                "type": "function",
                "name": "run_cmd",
                "description": "run shell command",
                "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}
            }])
        );

        let input = body["input"].as_array().expect("input array");
        assert_eq!(input.len(), 5);
        assert_eq!(input[0], json!({"role": "user", "content": "check disk"}));
        assert_eq!(
            input[1],
            json!({
                "type": "reasoning",
                "id": "rs_1",
                "summary": [{"type": "summary_text", "text": "Check df -h"}],
                "encrypted_content": "enc_blob_1"
            })
        );
        assert_eq!(
            input[2],
            json!({"role": "assistant", "content": "Let me check."})
        );
        assert_eq!(
            input[3],
            json!({
                "type": "function_call",
                "call_id": "call_1",
                "name": "run_cmd",
                "arguments": "{\"cmd\":\"df -h\"}"
            })
        );
        assert_eq!(
            input[4],
            json!({
                "type": "function_call_output",
                "call_id": "call_1",
                "output": "/dev/sda1 40%"
            })
        );
    }

    /// 有的网关不返回 `encrypted_content`：这样的思考块不能回传（`store: false` 下服务端
    /// 找不到那个 id，会拒绝整轮），只回传带加密内容的。
    #[test]
    fn reasoning_items_without_encrypted_content_are_not_replayed() {
        let mut req = base_request();
        req.messages = vec![
            Message::User {
                text: "check disk".into(),
            },
            Message::Assistant(AssistantMessage {
                text: "Let me check.".into(),
                reasoning: vec![
                    ReasoningBlock::ResponsesItem {
                        id: "rs_no_enc".into(),
                        encrypted_content: None,
                        summary: vec!["summary only".into()],
                    },
                    ReasoningBlock::ResponsesItem {
                        id: "rs_empty_enc".into(),
                        encrypted_content: Some(String::new()),
                        summary: vec![],
                    },
                    ReasoningBlock::ResponsesItem {
                        id: "rs_ok".into(),
                        encrypted_content: Some("enc_ok".into()),
                        summary: vec![],
                    },
                ],
                tool_calls: vec![],
            }),
        ];

        let body = build_body(&req);
        let input = body["input"].as_array().expect("input array");
        let reasoning: Vec<&Value> = input
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .collect();
        assert_eq!(reasoning.len(), 1, "{input:?}");
        assert_eq!(reasoning[0]["id"], "rs_ok");
        assert_eq!(reasoning[0]["encrypted_content"], "enc_ok");
        assert!(!body.to_string().contains("rs_no_enc"));
        assert!(!body.to_string().contains("rs_empty_enc"));
        assert_eq!(
            input.last(),
            Some(&json!({"role": "assistant", "content": "Let me check."}))
        );
    }

    #[test]
    fn reasoning_fields_are_omitted_when_off_or_unspecified_and_auto_enables_summary() {
        for reasoning in [ReasoningParam::Off, ReasoningParam::Unspecified] {
            let mut req = base_request();
            req.reasoning = reasoning;
            let body = build_body(&req);
            assert!(body.get("reasoning").is_none());
            assert!(body.get("include").is_none());
        }

        let mut auto_req = base_request();
        auto_req.reasoning = ReasoningParam::Auto;
        let auto_body = build_body(&auto_req);
        assert_eq!(auto_body["reasoning"], json!({"summary": "auto"}));
        assert_eq!(auto_body["include"], json!(["reasoning.encrypted_content"]));

        let mut none_req = base_request();
        none_req.reasoning = ReasoningParam::Effort("none".into());
        let none_body = build_body(&none_req);
        assert_eq!(none_body["reasoning"], json!({"effort": "none"}));
        assert!(none_body.get("include").is_none());
    }

    #[test]
    fn decodes_plain_text_stream_and_ignores_unknown_events() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n",
            "event: response.some_future_event\n",
            "data: {\"type\":\"response.some_future_event\",\"foo\":123}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"delta\":\"Hello \"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"delta\":\"world!\"}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello world!\"}]}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":40},\"output_tokens\":12}}}\n\n",
        );

        let (events, end) = feed_sse(sse);
        assert!(end.is_ok());
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    text: "Hello ".into()
                },
                StreamEvent::TextDelta {
                    text: "world!".into()
                },
                StreamEvent::Usage {
                    input: 60,
                    output: 12,
                    cache_read: 40,
                    cache_write: 0,
                },
                StreamEvent::Stop {
                    reason: StopReason::EndTurn
                },
            ]
        );
    }

    #[test]
    fn decodes_reasoning_summary_and_encrypted_item_for_replay() {
        let sse = concat!(
            "event: response.output_item.added\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_9\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
            "event: response.reasoning_summary_text.delta\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_9\",\"delta\":\"Inspect \"}\n\n",
            "event: response.reasoning_summary_text.delta\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_9\",\"delta\":\"logs.\"}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_9\",\"type\":\"reasoning\",\"encrypted_content\":\"gAAAA_secret\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Inspect logs.\"}]}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_2\",\"delta\":\"All clear.\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":50,\"output_tokens\":20}}}\n\n",
        );

        let (events, end) = feed_sse(sse);
        assert!(end.is_ok());
        let mut acc = TurnAccumulator::new();
        for ev in &events {
            acc.push(ev);
        }
        let turn = acc.finish();
        assert_eq!(turn.text, "All clear.");
        assert_eq!(
            turn.reasoning,
            vec![ReasoningBlock::ResponsesItem {
                id: "rs_9".into(),
                encrypted_content: Some("gAAAA_secret".into()),
                summary: vec!["Inspect logs.".into()],
            }]
        );
        assert_eq!(turn.stop, Some(StopReason::EndTurn));
    }

    #[test]
    fn decodes_multiple_tool_calls_in_one_turn() {
        let sse = concat!(
            "event: response.output_item.added\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_a\",\"name\":\"read_file\",\"arguments\":\"\"}}\n\n",
            "event: response.function_call_arguments.delta\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":0,\"delta\":\"{\\\"path\\\":\\\"/etc/hosts\\\"\"}\n\n",
            "event: response.function_call_arguments.delta\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":0,\"delta\":\"}\"}\n\n",
            "event: response.function_call_arguments.done\n",
            "data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc_1\",\"output_index\":0,\"arguments\":\"{\\\"path\\\":\\\"/etc/hosts\\\"}\"}\n\n",
            "event: response.output_item.added\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"fc_2\",\"type\":\"function_call\",\"call_id\":\"call_b\",\"name\":\"uptime\",\"arguments\":\"\"}}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"fc_2\",\"type\":\"function_call\",\"call_id\":\"call_b\",\"name\":\"uptime\",\"arguments\":\"{}\"}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":80,\"output_tokens\":30}}}\n\n",
        );

        let (events, end) = feed_sse(sse);
        assert!(end.is_ok());
        let mut acc = TurnAccumulator::new();
        for ev in &events {
            acc.push(ev);
        }
        let turn = acc.finish();
        assert_eq!(turn.stop, Some(StopReason::ToolUse));
        assert_eq!(turn.tool_calls.len(), 2);
        assert_eq!(turn.tool_calls[0].id, "call_a");
        assert_eq!(turn.tool_calls[0].name, "read_file");
        assert_eq!(
            turn.tool_calls[0].arguments,
            Ok(json!({"path": "/etc/hosts"}))
        );
        assert_eq!(turn.tool_calls[1].id, "call_b");
        assert_eq!(turn.tool_calls[1].name, "uptime");
        assert_eq!(turn.tool_calls[1].arguments, Ok(json!({})));
    }

    #[test]
    fn failed_and_error_events_emit_provider_error_and_midstream_eof_is_interrupted() {
        let failed_sse = concat!(
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"slow down\"}}}\n\n",
        );
        let (events, end) = feed_sse(failed_sse);
        assert!(end.is_ok());
        assert!(matches!(
            events.as_slice(),
            [StreamEvent::Error { error }] if error.kind == ErrorKind::RateLimited
        ));

        let err_sse = concat!(
            "event: error\n",
            "data: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"boom\"}\n\n",
        );
        let (events, _) = feed_sse(err_sse);
        assert!(matches!(
            events.as_slice(),
            [StreamEvent::Error { error }] if error.kind == ErrorKind::Server
        ));

        let truncated_sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        );
        let (events, end) = feed_sse(truncated_sse);
        assert_eq!(events.len(), 1);
        let err = end.expect_err("truncated stream must fail");
        assert_eq!(err.kind, ErrorKind::Interrupted);
    }
}
