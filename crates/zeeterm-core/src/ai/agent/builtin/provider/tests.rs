//! provider 层的集成式单测：每个 SSE 样本都用多种切块方式回放（整块、逐字节、随机块），
//! 结果必须完全一致；另外覆盖请求头 / 错误分类 / 传输层失败 / 真实 `reqwest` 传输（本机回环）。

use std::time::Duration;

use serde_json::{json, Value};

use super::testing::{random_chunks, Script, StubTransport};
use super::*;

const OPENAI_TEXT: &str = include_str!("fixtures/openai_text.sse");
const OPENAI_DEEPSEEK: &str = include_str!("fixtures/openai_reasoning_deepseek.sse");
const OPENAI_OPENROUTER: &str = include_str!("fixtures/openai_reasoning_openrouter.sse");
const OPENAI_TOOL_SINGLE: &str = include_str!("fixtures/openai_tool_call_single.sse");
const OPENAI_TOOL_PARALLEL: &str = include_str!("fixtures/openai_tool_call_parallel.sse");
const OPENAI_TOOL_SAME_INDEX: &str = include_str!("fixtures/openai_tool_call_same_index.sse");
const OPENAI_COMMENTS: &str = include_str!("fixtures/openai_comments_no_done.sse");
const OPENAI_MIDSTREAM_ERROR: &str = include_str!("fixtures/openai_error_midstream.sse");
const OPENAI_ERROR_401: &str = include_str!("fixtures/openai_error_401.json");
const OPENAI_RESPONSES_TEXT: &str = include_str!("fixtures/openai_responses_text.sse");
const OPENAI_RESPONSES_REASONING: &str =
    include_str!("fixtures/openai_responses_reasoning_text.sse");
const OPENAI_RESPONSES_TOOL_SINGLE: &str =
    include_str!("fixtures/openai_responses_tool_call_single.sse");
const OPENAI_RESPONSES_TOOL_PARALLEL: &str =
    include_str!("fixtures/openai_responses_tool_call_parallel.sse");
const OPENAI_RESPONSES_ERROR_EVENT: &str =
    include_str!("fixtures/openai_responses_error_event.sse");
const OPENAI_RESPONSES_TRUNCATED: &str = include_str!("fixtures/openai_responses_truncated.sse");
const GATEWAY_HTML: &str = include_str!("fixtures/gateway_error_page.html");
const ANTHROPIC_TEXT: &str = include_str!("fixtures/anthropic_text.sse");
const ANTHROPIC_THINKING: &str = include_str!("fixtures/anthropic_thinking_text.sse");
const ANTHROPIC_TOOL_USE: &str = include_str!("fixtures/anthropic_tool_use.sse");
const ANTHROPIC_MULTI: &str = include_str!("fixtures/anthropic_multi_block.sse");
const ANTHROPIC_OMITTED: &str = include_str!("fixtures/anthropic_omitted_thinking.sse");
const ANTHROPIC_ERROR_EVENT: &str = include_str!("fixtures/anthropic_error_event.sse");
const ANTHROPIC_ERROR_401: &str = include_str!("fixtures/anthropic_error_401.json");

const TEST_KEY: &str = "sk-test-SECRET-0123456789";

fn config(kind: ProviderKind) -> ProviderConfig {
    ProviderConfig::new(kind, "https://llm.example.test/v1", ApiKey::new(TEST_KEY))
}

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        system: "系统提示词".into(),
        messages: vec![Message::User {
            text: "你好".into(),
        }],
        tools: bridge_tool_specs(),
        max_output_tokens: 4096,
        reasoning: ReasoningParam::Off,
        temperature: None,
        cache_hint: false,
    }
}

type Outcome = (Result<AssistantTurn, ProviderError>, Vec<StreamEvent>);

async fn replay_script(kind: ProviderKind, script: Script) -> (Outcome, StubTransport) {
    let transport = StubTransport::new(script);
    let mut events = Vec::new();
    let result = stream_chat(&transport, &config(kind), &request("m"), &mut |e| {
        events.push(e)
    })
    .await;
    ((result, events), transport)
}

async fn replay(kind: ProviderKind, chunks: Vec<Vec<u8>>) -> Outcome {
    replay_script(kind, Script::sse(chunks)).await.0
}

/// 整块回放一次，再用逐字节和 40 种随机切法各回放一次，结果必须逐事件相同。
async fn replay_all_chunkings(kind: ProviderKind, fixture: &str) -> Outcome {
    let bytes = fixture.as_bytes();
    let whole = replay(kind, vec![bytes.to_vec()]).await;
    let one_byte: Vec<Vec<u8>> = bytes.iter().map(|b| vec![*b]).collect();
    assert_eq!(replay(kind, one_byte).await, whole, "逐字节切块结果不同");
    for seed in 1..=40u64 {
        let max = [3usize, 7, 16, 41, 130][(seed % 5) as usize];
        let chunks = random_chunks(bytes, seed, max);
        assert_eq!(
            replay(kind, chunks).await,
            whole,
            "随机切块（seed {seed}, 最大 {max} 字节）结果不同"
        );
    }
    whole
}

fn ok_turn(outcome: &Outcome) -> &AssistantTurn {
    match &outcome.0 {
        Ok(turn) => turn,
        Err(err) => panic!("应当成功，实际报错：{err}"),
    }
}

fn text(s: &str) -> StreamEvent {
    StreamEvent::TextDelta { text: s.into() }
}

fn reasoning(s: &str) -> StreamEvent {
    StreamEvent::ReasoningDelta { text: s.into() }
}

fn start(id: &str, name: &str) -> StreamEvent {
    StreamEvent::ToolCallStart {
        id: id.into(),
        name: name.into(),
    }
}

fn args(id: &str, s: &str) -> StreamEvent {
    StreamEvent::ToolCallArgsDelta {
        id: id.into(),
        json_fragment: s.into(),
    }
}

fn end(id: &str) -> StreamEvent {
    StreamEvent::ToolCallEnd { id: id.into() }
}

fn usage(input: u64, output: u64, cache_read: u64, cache_write: u64) -> StreamEvent {
    StreamEvent::Usage {
        input,
        output,
        cache_read,
        cache_write,
    }
}

fn stop(reason: StopReason) -> StreamEvent {
    StreamEvent::Stop { reason }
}

// ---------------------------------------------------------------- OpenAI 兼容

#[tokio::test]
async fn openai_plain_text_with_trailing_usage() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_TEXT).await;
    assert_eq!(
        outcome.1,
        vec![
            text("你好"),
            text("，我是"),
            text("终端助手。😀"),
            // prompt_tokens 24 里有 8 个命中缓存：input 只算没命中的 16。
            usage(16, 9, 8, 0),
            stop(StopReason::EndTurn),
        ]
    );
    let turn = ok_turn(&outcome);
    assert_eq!(turn.text, "你好，我是终端助手。😀");
    assert_eq!(turn.usage.total_input(), 24);
    assert_eq!(turn.stop, Some(StopReason::EndTurn));
    assert!(turn.tool_calls.is_empty() && turn.reasoning.is_empty());
}

#[tokio::test]
async fn openai_deepseek_reasoning_content_then_text() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_DEEPSEEK).await;
    assert_eq!(
        outcome.1,
        vec![
            reasoning("用户问磁盘，"),
            reasoning("先看 df。"),
            text("根分区"),
            text("用了 40%。"),
            // 用量在带 finish_reason 的内容块里；命中 64、未命中 36。
            usage(36, 30, 64, 0),
            stop(StopReason::EndTurn),
        ]
    );
    let turn = ok_turn(&outcome);
    assert_eq!(
        turn.reasoning,
        vec![ReasoningBlock::Thinking {
            text: "用户问磁盘，先看 df。".into(),
            signature: None
        }]
    );
    assert_eq!(turn.text, "根分区用了 40%。");
}

#[tokio::test]
async fn openai_openrouter_reasoning_field_and_comment_lines() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_OPENROUTER).await;
    assert_eq!(
        outcome.1,
        vec![
            reasoning("先想一下"),
            reasoning("，再回答。"),
            text("答案是 42。"),
            usage(12, 20, 0, 0),
            stop(StopReason::EndTurn),
        ]
    );
}

#[tokio::test]
async fn openai_single_tool_call_arguments_are_stitched() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_TOOL_SINGLE).await;
    assert_eq!(
        outcome.1,
        vec![
            start("call_test_001", "run_command"),
            args("call_test_001", "{\"comm"),
            args("call_test_001", "and\": \"df -"),
            args("call_test_001", "h\", \"timeout_sec\": 30}"),
            end("call_test_001"),
            usage(150, 22, 0, 0),
            stop(StopReason::ToolUse),
        ]
    );
    let turn = ok_turn(&outcome);
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].id, "call_test_001");
    assert_eq!(turn.tool_calls[0].name, "run_command");
    assert_eq!(
        turn.tool_calls[0].arguments,
        Ok(json!({"command": "df -h", "timeout_sec": 30}))
    );
}

#[tokio::test]
async fn openai_parallel_tool_calls_interleaved_by_index() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_TOOL_PARALLEL).await;
    assert_eq!(
        outcome.1,
        vec![
            text("我同时查两项。"),
            start("call_test_a", "run_command"),
            args("call_test_a", "{\"command\":"),
            start("call_test_b", "read_file"),
            args("call_test_a", " \"uptime\"}"),
            args("call_test_b", "{\"path\": \"/etc/os-release\""),
            args("call_test_b", ", \"max_bytes\": 2048}"),
            end("call_test_a"),
            end("call_test_b"),
            usage(200, 60, 0, 0),
            stop(StopReason::ToolUse),
        ]
    );
    let turn = ok_turn(&outcome);
    assert_eq!(turn.text, "我同时查两项。");
    assert_eq!(turn.tool_calls.len(), 2);
    assert_eq!(
        turn.tool_calls[0].arguments,
        Ok(json!({"command": "uptime"}))
    );
    assert_eq!(
        turn.tool_calls[1].arguments,
        Ok(json!({"path": "/etc/os-release", "max_bytes": 2048}))
    );
}

#[tokio::test]
async fn openai_same_index_with_new_id_is_a_new_call_and_stop_becomes_tool_use() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_TOOL_SAME_INDEX).await;
    assert_eq!(
        outcome.1,
        vec![
            start("call_g1", "stat"),
            args("call_g1", "{\"path\":\"/tmp\"}"),
            end("call_g1"),
            start("call_g2", "list_dir"),
            args("call_g2", "{\"path\":\"/var\"}"),
            end("call_g2"),
            // 服务端报的是 stop，但有工具调用：按 ToolUse 处理。
            stop(StopReason::ToolUse),
        ]
    );
}

#[tokio::test]
async fn openai_comments_bad_lines_and_missing_done_are_tolerated() {
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_COMMENTS).await;
    assert_eq!(
        outcome.1,
        vec![
            text("第一段"),
            text("第二段"),
            usage(5, 4096, 0, 0),
            stop(StopReason::MaxTokens),
        ]
    );
}

#[tokio::test]
async fn openai_crlf_line_endings() {
    let crlf = OPENAI_TOOL_SINGLE
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, &crlf).await;
    assert_eq!(ok_turn(&outcome).tool_calls.len(), 1);
}

#[tokio::test]
async fn openai_done_without_finish_reason_infers_stop() {
    let stream =
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, stream).await;
    assert_eq!(outcome.1, vec![text("hi"), stop(StopReason::EndTurn)]);
}

#[tokio::test]
async fn openai_tool_call_without_id_gets_a_synthesized_one() {
    let stream = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"function\":{\"name\":\"stat\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, stream).await;
    let turn = ok_turn(&outcome);
    assert_eq!(turn.tool_calls.len(), 1);
    assert!(!turn.tool_calls[0].id.is_empty());
    assert_eq!(turn.tool_calls[0].arguments, Ok(json!({})));
}

#[tokio::test]
async fn openai_tool_name_repeated_on_every_fragment_starts_once() {
    let stream = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"stat\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"stat\",\"arguments\":\"\\\"/\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, stream).await;
    let starts = outcome
        .1
        .iter()
        .filter(|e| matches!(e, StreamEvent::ToolCallStart { .. }))
        .count();
    assert_eq!(starts, 1);
    assert_eq!(
        ok_turn(&outcome).tool_calls[0].arguments,
        Ok(json!({"path": "/"}))
    );
}

#[tokio::test]
async fn openai_midstream_error_event_is_delivered_then_returned() {
    let (result, events) =
        replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_MIDSTREAM_ERROR).await;
    let err = result.expect_err("应当报错");
    assert_eq!(err.kind, ErrorKind::Server);
    assert!(err.retryable);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], text("处理到一半"));
    assert_eq!(events[1], StreamEvent::Error { error: err });
}

#[tokio::test]
async fn openai_stream_cut_before_finish_is_interrupted_and_retryable() {
    let cut = OPENAI_TEXT
        .find("\"finish_reason\":\"stop\"")
        .unwrap_or(OPENAI_TEXT.len());
    let (result, events) = replay(
        ProviderKind::OpenAiChat,
        vec![OPENAI_TEXT.as_bytes()[..cut].to_vec()],
    )
    .await;
    let err = result.expect_err("应当报错");
    assert_eq!(err.kind, ErrorKind::Interrupted);
    assert!(err.retryable);
    assert_eq!(
        events,
        vec![text("你好"), text("，我是"), text("终端助手。😀")]
    );
}

#[tokio::test]
async fn openai_invalid_tool_arguments_are_reported_not_hidden() {
    // 输出被长度上限截断，参数 JSON 没写完。
    let stream = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"write_file\",\"arguments\":\"{\\\"path\\\": \\\"/tmp/a\\\", \\\"cont\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, stream).await;
    let turn = ok_turn(&outcome);
    assert_eq!(turn.stop, Some(StopReason::MaxTokens));
    assert!(turn.tool_calls[0].arguments.is_err());
    // 放回历史时记成空对象，下一次请求不会因为非法 JSON 被拒。
    assert_eq!(turn.to_message().tool_calls[0].arguments, json!({}));
}

// ---------------------------------------------------------------- Anthropic

#[tokio::test]
async fn anthropic_plain_text_and_cache_usage() {
    let outcome = replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_TEXT).await;
    assert_eq!(
        outcome.1,
        vec![
            usage(25, 1, 400, 100),
            text("你好"),
            text("，我是终端助手。😀"),
            // message_delta 里的 output_tokens 是累计值，其余沿用 message_start 的。
            usage(25, 15, 400, 100),
            stop(StopReason::EndTurn),
        ]
    );
    let turn = ok_turn(&outcome);
    assert_eq!(
        turn.usage,
        Usage {
            input: 25,
            output: 15,
            cache_read: 400,
            cache_write: 100
        }
    );
    assert_eq!(turn.usage.total_input(), 525);
}

#[tokio::test]
async fn anthropic_thinking_with_signature_then_text() {
    let outcome = replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_THINKING).await;
    let turn = ok_turn(&outcome);
    assert_eq!(
        turn.reasoning,
        vec![ReasoningBlock::Thinking {
            text: "I need to find the GCD of 1071 and 462 using the Euclidean algorithm.\n\n1071 = 2 × 462 + 147\n462 = 3 × 147 + 21\n147 = 7 × 21 + 0".into(),
            signature: Some("EqQBCgIYAhIMtestsignaturebase64AAAA==".into()),
        }]
    );
    assert_eq!(
        turn.text,
        "The greatest common divisor of 1071 and 462 is **21**."
    );
    assert!(outcome.1.contains(&StreamEvent::ReasoningSignature {
        signature: "EqQBCgIYAhIMtestsignaturebase64AAAA==".into()
    }));
    assert_eq!(turn.usage.output, 120);
}

#[tokio::test]
async fn anthropic_tool_use_fragments() {
    let outcome = replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_TOOL_USE).await;
    assert_eq!(
        outcome.1,
        vec![
            usage(472, 2, 0, 0),
            text("Okay"),
            text(", let's check the disk:"),
            start("toolu_test_0001", "run_command"),
            args("toolu_test_0001", "{\"command\":"),
            args("toolu_test_0001", " \"df"),
            args("toolu_test_0001", " -h\"}"),
            end("toolu_test_0001"),
            usage(472, 89, 0, 0),
            stop(StopReason::ToolUse),
        ]
    );
    let turn = ok_turn(&outcome);
    assert_eq!(turn.text, "Okay, let's check the disk:");
    assert_eq!(
        turn.tool_calls[0].arguments,
        Ok(json!({"command": "df -h"}))
    );
}

#[tokio::test]
async fn anthropic_multi_block_mix_with_redacted_and_unknown_blocks() {
    let outcome = replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_MULTI).await;
    let turn = ok_turn(&outcome);
    assert_eq!(
        turn.reasoning,
        vec![
            ReasoningBlock::Thinking {
                text: "两件事可以并行。".into(),
                signature: Some("sigFirstBlockAAAA".into())
            },
            ReasoningBlock::Redacted {
                data: "EmwKAhgBEgyredactedDataBlob".into()
            },
        ]
    );
    assert_eq!(turn.text, "我先查两项。");
    // server_tool_use 块（含它的 input_json_delta）整个被忽略。
    assert_eq!(turn.tool_calls.len(), 2);
    assert_eq!(turn.tool_calls[0].id, "toolu_test_a");
    assert_eq!(
        turn.tool_calls[0].arguments,
        Ok(json!({"command": "uptime"}))
    );
    // 没有任何参数片段的工具调用 = 空对象。
    assert_eq!(turn.tool_calls[1].name, "list_targets");
    assert_eq!(turn.tool_calls[1].arguments, Ok(json!({})));
    assert_eq!(
        turn.usage,
        Usage {
            input: 10,
            output: 77,
            cache_read: 2048,
            cache_write: 0
        }
    );
    assert_eq!(turn.stop, Some(StopReason::ToolUse));
    let ends = outcome
        .1
        .iter()
        .filter(|e| matches!(e, StreamEvent::ToolCallEnd { .. }))
        .count();
    assert_eq!(ends, 2);
}

#[tokio::test]
async fn anthropic_omitted_thinking_keeps_the_signature() {
    let outcome = replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_OMITTED).await;
    let turn = ok_turn(&outcome);
    assert_eq!(
        turn.reasoning,
        vec![ReasoningBlock::Thinking {
            text: String::new(),
            signature: Some("sigOmittedAAAA".into())
        }]
    );
    assert_eq!(turn.stop, Some(StopReason::MaxTokens));
    // 没有可显示的思考增量。
    assert!(!outcome
        .1
        .iter()
        .any(|e| matches!(e, StreamEvent::ReasoningDelta { .. })));
}

#[tokio::test]
async fn anthropic_error_event_after_partial_text() {
    let (result, events) =
        replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_ERROR_EVENT).await;
    let err = result.expect_err("应当报错");
    assert_eq!(err.kind, ErrorKind::Overloaded);
    assert!(err.retryable);
    assert_eq!(events.last(), Some(&StreamEvent::Error { error: err }));
    assert!(events.contains(&text("写到一半")));
}

#[tokio::test]
async fn anthropic_stream_cut_before_message_delta_is_interrupted() {
    let cut = ANTHROPIC_TEXT
        .find("event: message_delta")
        .unwrap_or(ANTHROPIC_TEXT.len());
    let (result, _) = replay(
        ProviderKind::Anthropic,
        vec![ANTHROPIC_TEXT.as_bytes()[..cut].to_vec()],
    )
    .await;
    let err = result.expect_err("应当报错");
    assert_eq!((err.kind, err.retryable), (ErrorKind::Interrupted, true));
}

#[tokio::test]
async fn anthropic_ping_only_stream_is_not_a_reply() {
    let (result, _) = replay(
        ProviderKind::Anthropic,
        vec![b"event: ping\ndata: {\"type\": \"ping\"}\n\n".to_vec()],
    )
    .await;
    assert_eq!(result.expect_err("应当报错").kind, ErrorKind::Interrupted);
}

// ---------------------------------------------------------------- 往返：回合 → 历史 → 请求体

#[tokio::test]
async fn anthropic_turn_round_trips_into_the_next_request() {
    let outcome = replay_all_chunkings(ProviderKind::Anthropic, ANTHROPIC_MULTI).await;
    let assistant = ok_turn(&outcome).to_message();
    let mut req = request("claude-test");
    req.messages.push(Message::Assistant(assistant));
    req.messages.push(Message::ToolResult {
        call_id: "toolu_test_a".into(),
        content: "up 3 days".into(),
        is_error: false,
    });
    req.messages.push(Message::ToolResult {
        call_id: "toolu_test_b".into(),
        content: "[]".into(),
        is_error: false,
    });
    let body = anthropic::build_body(&req, &AnthropicOptions::default());
    let blocks = &body["messages"][1]["content"];
    let types: Vec<&str> = blocks
        .as_array()
        .map(|b| b.iter().filter_map(|x| x["type"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        types,
        [
            "thinking",
            "redacted_thinking",
            "text",
            "tool_use",
            "tool_use"
        ]
    );
    assert_eq!(blocks[0]["signature"], "sigFirstBlockAAAA");
    assert_eq!(blocks[1]["data"], "EmwKAhgBEgyredactedDataBlob");
    assert_eq!(
        body["messages"][2]["content"].as_array().map(Vec::len),
        Some(2)
    );
}

#[tokio::test]
async fn deepseek_turn_round_trips_with_reasoning_content() {
    let mut req = request("deepseek-v4-flash");
    let outcome = replay_all_chunkings(ProviderKind::OpenAiChat, OPENAI_DEEPSEEK).await;
    req.messages
        .push(Message::Assistant(ok_turn(&outcome).to_message()));
    let body = openai_chat::build_body(&req, &OpenAiOptions::default());
    assert_eq!(
        body["messages"][2]["reasoning_content"],
        "用户问磁盘，先看 df。"
    );
    assert_eq!(body["messages"][2]["content"], "根分区用了 40%。");
}

// ---------------------------------------------------------------- HTTP 错误与传输失败

#[tokio::test]
async fn http_401_is_auth_not_retryable_for_both_kinds() {
    for (kind, body) in [
        (ProviderKind::OpenAiChat, OPENAI_ERROR_401),
        (ProviderKind::Anthropic, ANTHROPIC_ERROR_401),
    ] {
        let ((result, events), _) =
            replay_script(kind, Script::body(401, "application/json", body.as_bytes())).await;
        let err = result.expect_err("应当报错");
        assert_eq!(err.kind, ErrorKind::Auth, "{kind:?}");
        assert!(!err.retryable);
        assert_eq!(err.status, Some(401));
        assert!(events.is_empty());
    }
}

#[tokio::test]
async fn http_errors_are_classified() {
    let cases: [(u16, &str, ErrorKind, bool); 6] = [
        (
            403,
            r#"{"error":{"message":"forbidden"}}"#,
            ErrorKind::Auth,
            false,
        ),
        (
            404,
            r#"{"error":{"message":"model not found"}}"#,
            ErrorKind::NotFound,
            false,
        ),
        (
            429,
            r#"{"error":{"message":"slow down"}}"#,
            ErrorKind::RateLimited,
            true,
        ),
        (
            500,
            r#"{"error":{"message":"oops"}}"#,
            ErrorKind::Server,
            true,
        ),
        (503, "", ErrorKind::Overloaded, true),
        (
            400,
            r#"{"error":{"message":"bad"}}"#,
            ErrorKind::BadRequest,
            false,
        ),
    ];
    for (status, body, kind, retryable) in cases {
        let script =
            Script::body(status, "application/json", body.as_bytes()).header("retry-after", "12");
        let ((result, _), _) = replay_script(ProviderKind::OpenAiChat, script).await;
        let err = result.expect_err("应当报错");
        assert_eq!(
            (err.kind, err.retryable),
            (kind, retryable),
            "HTTP {status}"
        );
        if status == 429 {
            assert_eq!(err.retry_after, Some(Duration::from_secs(12)));
        }
    }
}

#[tokio::test]
async fn http_error_body_that_echoes_the_key_is_scrubbed() {
    let body = format!(r#"{{"error":{{"message":"Invalid key {TEST_KEY}"}}}}"#);
    let ((result, _), _) = replay_script(
        ProviderKind::OpenAiChat,
        Script::body(401, "application/json", body.as_bytes()),
    )
    .await;
    let shown = result.expect_err("应当报错").to_string();
    assert!(
        !shown.contains(TEST_KEY) && !shown.contains("SECRET"),
        "{shown}"
    );
}

#[tokio::test]
async fn html_bodies_are_not_sse() {
    // 200 + HTML（填错了地址 / 网关登录页）。
    let ((result, events), _) = replay_script(
        ProviderKind::OpenAiChat,
        Script::body(200, "text/html; charset=utf-8", GATEWAY_HTML.as_bytes()),
    )
    .await;
    let err = result.expect_err("应当报错");
    assert_eq!((err.kind, err.retryable), (ErrorKind::NotSse, false));
    assert!(err.message.contains("网页"), "{}", err.message);
    assert!(events.is_empty());
    // 没带 content-type 也一样认得出来，而且不管怎么切块。
    for seed in 1..=10u64 {
        let script = Script {
            status: 200,
            headers: vec![],
            chunks: random_chunks(GATEWAY_HTML.as_bytes(), seed, 5),
            then_error: None,
            post_error: None,
        };
        let ((result, _), _) = replay_script(ProviderKind::Anthropic, script).await;
        assert_eq!(
            result.expect_err("应当报错").kind,
            ErrorKind::NotSse,
            "seed {seed}"
        );
    }
    // 502 + HTML：是网关 5xx，可重试，不回显网页内容。
    let ((result, _), _) = replay_script(
        ProviderKind::OpenAiChat,
        Script::body(502, "text/html", GATEWAY_HTML.as_bytes()),
    )
    .await;
    let err = result.expect_err("应当报错");
    assert_eq!(
        (err.kind, err.retryable, err.detail),
        (ErrorKind::Server, true, None)
    );
}

#[tokio::test]
async fn plain_json_completion_and_empty_body_are_not_sse() {
    let json_reply = br#"{"id":"x","choices":[{"message":{"content":"hi"}}]}"#;
    let ((result, _), _) = replay_script(
        ProviderKind::OpenAiChat,
        Script::body(200, "application/json", json_reply),
    )
    .await;
    let err = result.expect_err("应当报错");
    assert_eq!(err.kind, ErrorKind::NotSse);
    assert!(err.message.contains("JSON"));
    let ((result, _), _) = replay_script(ProviderKind::OpenAiChat, Script::sse(vec![])).await;
    let err = result.expect_err("应当报错");
    assert_eq!(err.kind, ErrorKind::NotSse);
    assert!(err.message.contains("空内容"));
    // 200 + 错误 JSON：按里面的错误类型分类（这里是过载，可重试）。
    let ((result, _), _) = replay_script(
        ProviderKind::Anthropic,
        Script::body(
            200,
            "application/json",
            br#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        ),
    )
    .await;
    let err = result.expect_err("应当报错");
    assert_eq!((err.kind, err.retryable), (ErrorKind::Overloaded, true));
}

#[tokio::test]
async fn sse_without_content_type_header_still_works() {
    let script = Script {
        status: 200,
        headers: vec![],
        chunks: random_chunks(OPENAI_TEXT.as_bytes(), 3, 9),
        then_error: None,
        post_error: None,
    };
    let ((result, _), _) = replay_script(ProviderKind::OpenAiChat, script).await;
    assert_eq!(
        result.map(|t| t.text).ok().as_deref(),
        Some("你好，我是终端助手。😀")
    );
}

#[tokio::test]
async fn redirect_is_reported_with_the_target() {
    let script = Script::body(301, "text/html", b"moved").header(
        "location",
        "https://elsewhere.example.test/v1/chat/completions",
    );
    let ((result, _), _) = replay_script(ProviderKind::OpenAiChat, script).await;
    let err = result.expect_err("应当报错");
    assert_eq!((err.kind, err.retryable), (ErrorKind::Redirect, false));
    assert!(err.message.contains("elsewhere.example.test"));
}

#[tokio::test]
async fn connection_failure_and_mid_stream_drop() {
    let mut script = Script::sse(vec![]);
    script.post_error = Some(TransportError::Connect("dns error".into()));
    let ((result, _), _) = replay_script(ProviderKind::OpenAiChat, script).await;
    let err = result.expect_err("应当报错");
    assert_eq!((err.kind, err.retryable), (ErrorKind::Connect, true));

    // 收了一半，连接被重置。
    let mut script = Script::sse(random_chunks(&OPENAI_TEXT.as_bytes()[..700], 5, 50));
    script.then_error = Some(TransportError::Interrupted("connection reset".into()));
    let ((result, events), _) = replay_script(ProviderKind::OpenAiChat, script).await;
    let err = result.expect_err("应当报错");
    assert_eq!((err.kind, err.retryable), (ErrorKind::Interrupted, true));
    assert!(!events.is_empty(), "断开之前的内容已经交出去了");

    let mut script = Script::sse(vec![]);
    script.post_error = Some(TransportError::Timeout("slow".into()));
    let ((result, _), _) = replay_script(ProviderKind::Anthropic, script).await;
    assert_eq!(result.expect_err("应当报错").kind, ErrorKind::Timeout);
}

// ---------------------------------------------------------------- 请求构造（经 stream_chat 发出去的样子）

#[tokio::test]
async fn openai_request_url_headers_and_body() {
    let (_, transport) = replay_script(
        ProviderKind::OpenAiChat,
        Script::sse(vec![OPENAI_TEXT.as_bytes().to_vec()]),
    )
    .await;
    let sent = transport.last_request().expect("发出了请求");
    assert_eq!(sent.url, "https://llm.example.test/v1/chat/completions");
    let header = |name: &str| {
        sent.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(
        header("authorization"),
        Some(format!("Bearer {TEST_KEY}").as_str())
    );
    assert_eq!(header("accept"), Some("text/event-stream"));
    assert_eq!(header("content-type"), Some("application/json"));
    assert!(header("x-api-key").is_none());
    let body: Value = serde_json::from_slice(&sent.body).unwrap_or(Value::Null);
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"].as_array().map(Vec::len), Some(8));
    assert_eq!(body["messages"][0]["role"], "system");
}

#[tokio::test]
async fn anthropic_request_url_headers_and_body() {
    let (_, transport) = replay_script(
        ProviderKind::Anthropic,
        Script::sse(vec![ANTHROPIC_TEXT.as_bytes().to_vec()]),
    )
    .await;
    let sent = transport.last_request().expect("发出了请求");
    assert_eq!(sent.url, "https://llm.example.test/v1/messages");
    let header = |name: &str| {
        sent.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(header("x-api-key"), Some(TEST_KEY));
    assert_eq!(header("anthropic-version"), Some("2023-06-01"));
    assert!(header("authorization").is_none());
    let body: Value = serde_json::from_slice(&sent.body).unwrap_or(Value::Null);
    assert_eq!(body["max_tokens"], 4096);
    assert_eq!(body["system"], "系统提示词");
}

#[test]
fn empty_key_sends_no_auth_header_and_extra_headers_pass_through() {
    let mut cfg = ProviderConfig::new(
        ProviderKind::OpenAiChat,
        "http://local.example.test/v1",
        ApiKey::default(),
    );
    cfg.extra_headers
        .push(("HTTP-Referer".into(), "https://app.example.test".into()));
    let sent = build_http_request(&cfg, &request("m"))
        .map(|r| r.headers)
        .unwrap_or_default();
    assert!(!sent.iter().any(|(k, _)| k == "authorization"));
    assert!(sent.iter().any(|(k, _)| k == "HTTP-Referer"));
}

#[test]
fn debug_output_never_contains_key_or_conversation() {
    let cfg = config(ProviderKind::Anthropic);
    let req = request("m");
    let sent = build_http_request(&cfg, &req).expect("构造请求");
    for shown in [
        format!("{cfg:?}"),
        format!("{sent:?}"),
        format!("{req:?}"),
        format!("{:?}", cfg.api_key),
    ] {
        assert!(!shown.contains("SECRET"), "{shown}");
        assert!(
            !shown.contains("系统提示词") && !shown.contains("你好"),
            "{shown}"
        );
    }
}

// ---------------------------------------------------------------- 真实 reqwest 传输（本机回环服务）

mod loopback {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 起一个只服务一次连接的本机 HTTP 服务：读完请求，按 `pieces` 分段写响应，返回收到的请求原文。
    async fn serve_once(pieces: Vec<Vec<u8>>) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return Vec::new();
            };
            let mut received = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = socket.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
                if let Some(at) = received.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&received[..at]).to_lowercase();
                    let want: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if received.len() >= at + 4 + want {
                        break;
                    }
                }
            }
            for piece in pieces {
                if socket.write_all(&piece).await.is_err() {
                    break;
                }
                let _ = socket.flush().await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = socket.shutdown().await;
            received
        });
        (port, handle)
    }

    fn http_head(status_line: &str, extra: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status_line}\r\n{extra}connection: close\r\n\r\n").into_bytes()
    }

    #[tokio::test]
    async fn real_transport_streams_an_sse_reply() {
        let mut pieces = vec![http_head("200 OK", "content-type: text/event-stream\r\n")];
        pieces.extend(random_chunks(OPENAI_TOOL_PARALLEL.as_bytes(), 11, 200));
        let (port, server) = serve_once(pieces).await;
        let transport = ReqwestTransport::build(None).expect("客户端");
        let cfg = ProviderConfig::new(
            ProviderKind::OpenAiChat,
            format!("http://{}:{port}/v1", Ipv4Addr::LOCALHOST),
            ApiKey::new(TEST_KEY),
        );
        let mut events = Vec::new();
        let turn = stream_chat(&transport, &cfg, &request("m"), &mut |e| events.push(e))
            .await
            .expect("应当成功");
        assert_eq!(turn.tool_calls.len(), 2);
        assert_eq!(turn.stop, Some(StopReason::ToolUse));
        let received = String::from_utf8_lossy(&server.await.unwrap_or_default()).to_string();
        assert!(
            received.starts_with("POST /v1/chat/completions HTTP/1.1"),
            "{received}"
        );
        let lower = received.to_lowercase();
        assert!(lower.contains(&format!(
            "authorization: bearer {}",
            TEST_KEY.to_lowercase()
        )));
        assert!(lower.contains("accept: text/event-stream"));
    }

    #[tokio::test]
    async fn real_transport_maps_401_and_redirect() {
        let body = ANTHROPIC_ERROR_401;
        let (port, _server) = serve_once(vec![
            http_head(
                "401 Unauthorized",
                &format!(
                    "content-type: application/json\r\ncontent-length: {}\r\n",
                    body.len()
                ),
            ),
            body.as_bytes().to_vec(),
        ])
        .await;
        let transport = ReqwestTransport::build(None).expect("客户端");
        let cfg = ProviderConfig::new(
            ProviderKind::Anthropic,
            format!("http://{}:{port}", Ipv4Addr::LOCALHOST),
            ApiKey::new(TEST_KEY),
        );
        let err = stream_chat(&transport, &cfg, &request("m"), &mut |_| {})
            .await
            .expect_err("应当报错");
        assert_eq!(err.kind, ErrorKind::Auth);

        let (port, _server) = serve_once(vec![http_head(
            "301 Moved Permanently",
            "location: https://elsewhere.example.test/v1/messages\r\ncontent-length: 0\r\n",
        )])
        .await;
        let cfg = ProviderConfig::new(
            ProviderKind::Anthropic,
            format!("http://{}:{port}", Ipv4Addr::LOCALHOST),
            ApiKey::new(TEST_KEY),
        );
        let err = stream_chat(&transport, &cfg, &request("m"), &mut |_| {})
            .await
            .expect_err("应当报错");
        assert_eq!(err.kind, ErrorKind::Redirect);
    }

    #[tokio::test]
    async fn real_transport_reports_connection_refused() {
        // 先占一个端口再释放，保证这个端口上没人监听。
        let port = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind");
            listener.local_addr().expect("addr").port()
        };
        let transport = ReqwestTransport::build(None).expect("客户端");
        let cfg = ProviderConfig::new(
            ProviderKind::OpenAiChat,
            format!("http://{}:{port}/v1", Ipv4Addr::LOCALHOST),
            ApiKey::new(TEST_KEY),
        );
        let err = stream_chat(&transport, &cfg, &request("m"), &mut |_| {})
            .await
            .expect_err("应当报错");
        assert_eq!((err.kind, err.retryable), (ErrorKind::Connect, true));
    }

    #[tokio::test]
    async fn real_transport_server_hangs_up_mid_stream() {
        let mut pieces = vec![http_head("200 OK", "content-type: text/event-stream\r\n")];
        pieces.push(OPENAI_TEXT.as_bytes()[..300].to_vec());
        let (port, _server) = serve_once(pieces).await;
        let transport = ReqwestTransport::build(None).expect("客户端");
        let cfg = ProviderConfig::new(
            ProviderKind::OpenAiChat,
            format!("http://{}:{port}/v1", Ipv4Addr::LOCALHOST),
            ApiKey::new(TEST_KEY),
        );
        let err = stream_chat(&transport, &cfg, &request("m"), &mut |_| {})
            .await
            .expect_err("应当报错");
        assert!(err.retryable, "{err}");
    }
}

// ---------------------------------------------------------------- 可选的联网自测

/// 设了 `ZEETERM_AI_TEST_BASE` / `ZEETERM_AI_TEST_KEY` / `ZEETERM_AI_TEST_MODEL` / `ZEETERM_AI_TEST_KIND`
/// （`openai` | `anthropic`）才会真的发请求：
/// `cargo test -p zeeterm-core live_round_trip -- --ignored --nocapture`。
#[tokio::test]
#[ignore = "联网自测：需要设置 ZEETERM_AI_TEST_BASE / KEY / MODEL / KIND"]
async fn live_round_trip() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(base), Some(key), Some(model), Some(kind)) = (
        var("ZEETERM_AI_TEST_BASE"),
        var("ZEETERM_AI_TEST_KEY"),
        var("ZEETERM_AI_TEST_MODEL"),
        var("ZEETERM_AI_TEST_KIND"),
    ) else {
        eprintln!("跳过：没有设置 ZEETERM_AI_TEST_BASE / ZEETERM_AI_TEST_KEY / ZEETERM_AI_TEST_MODEL / ZEETERM_AI_TEST_KIND");
        return;
    };
    let kind = match kind.to_lowercase().as_str() {
        "openai" => ProviderKind::OpenAiChat,
        "anthropic" => ProviderKind::Anthropic,
        other => {
            eprintln!("跳过：ZEETERM_AI_TEST_KIND 要么 openai 要么 anthropic，收到 {other:?}");
            return;
        }
    };
    let cfg = ProviderConfig::new(kind, base, ApiKey::new(key));
    let transport = ReqwestTransport::build(None).expect("客户端");
    let mut req = request(&model);
    req.system = "Answer in as few words as possible.".into();
    req.messages = vec![Message::User {
        text: "Reply with the single word: pong".into(),
    }];
    req.tools.clear();
    req.max_output_tokens = 256;
    let mut events = 0usize;
    let turn = stream_chat(&transport, &cfg, &req, &mut |_| events += 1)
        .await
        .expect("联网请求失败");
    // 只打印规模，不打印回复正文。
    eprintln!(
        "联网自测通过：{events} 个事件，回复 {} 字符，用量 {:?}，结束原因 {:?}",
        turn.text.chars().count(),
        turn.usage,
        turn.stop
    );
    assert!(events > 0 && turn.stop.is_some());
}

// ---------------------------------------------------------------- A3 追加：用户没选思考 / 错误码 / 列模型

#[test]
fn unspecified_reasoning_sends_nothing_even_for_deepseek_while_off_disables_it() {
    let build = |model: &str, reasoning: ReasoningParam| {
        let mut req = request(model);
        req.reasoning = reasoning;
        openai_chat::build_body(&req, &OpenAiOptions::default())
    };
    for model in ["gpt-5.5", "deepseek-v4-flash"] {
        let body = build(model, ReasoningParam::Unspecified);
        assert!(body.get("thinking").is_none(), "{model}");
        assert!(body.get("reasoning_effort").is_none(), "{model}");
    }
    // 明确关闭：DeepSeek 发 disabled，别家什么都不发。
    assert_eq!(
        build("deepseek-v4-flash", ReasoningParam::Off)["thinking"],
        json!({"type": "disabled"})
    );
    assert!(build("gpt-5.5", ReasoningParam::Off)
        .get("thinking")
        .is_none());
    // Anthropic：Unspecified 和 Off 一样什么都不发。
    let mut req = request("claude-test");
    req.reasoning = ReasoningParam::Unspecified;
    let body = anthropic::build_body(&req, &AnthropicOptions::default());
    assert!(body.get("thinking").is_none() && body.get("output_config").is_none());
}

#[test]
fn http_errors_keep_the_server_code_for_the_ui_to_recognize() {
    let err = ProviderError::from_http(
        402,
        &[],
        r#"{"error":{"code":"zeeterm_requires_topup","message":"需要充值"}}"#.as_bytes(),
    );
    assert_eq!(err.kind, ErrorKind::Quota);
    assert_eq!(err.code.as_deref(), Some("zeeterm_requires_topup"));
    assert_eq!(err.detail.as_deref(), Some("需要充值"));
    // 没有 code 时取 type；数字 code 转成文字；纯文字错误没有 code。
    let err = ProviderError::from_http(
        400,
        &[],
        br#"{"error":{"message":"bad","type":"invalid_request_error"}}"#,
    );
    assert_eq!(err.code.as_deref(), Some("invalid_request_error"));
    let err = ProviderError::from_http(500, &[], br#"{"error":{"message":"x","code":1234}}"#);
    assert_eq!(err.code.as_deref(), Some("1234"));
    assert_eq!(
        ProviderError::from_http(502, &[], b"<html>bad gateway</html>").code,
        None
    );
    assert_eq!(
        ProviderError::from_http(500, &[], br#"{"error":"text"}"#).code,
        None
    );
    // 流里的错误事件：type 就是 code。
    let err = ProviderError::from_stream_error("overloaded_error", "busy");
    assert_eq!(err.code.as_deref(), Some("overloaded_error"));
}

#[test]
fn models_request_has_the_right_url_and_auth_for_each_kind() {
    let openai = build_models_request(&ProviderConfig::new(
        ProviderKind::OpenAiChat,
        "https://llm.example.test/v1/",
        ApiKey::new(TEST_KEY),
    ));
    assert_eq!(openai.url, "https://llm.example.test/v1/models");
    assert!(openai
        .headers
        .iter()
        .any(|(k, v)| k == "authorization" && v == &format!("Bearer {TEST_KEY}")));
    assert!(openai.body.is_empty());
    // 误把完整的聊天地址当 Base URL 填了。
    let url = |kind, base: &str| {
        build_models_request(&ProviderConfig::new(kind, base, ApiKey::new(""))).url
    };
    assert_eq!(
        url(ProviderKind::OpenAiChat, "https://h/v1/chat/completions"),
        "https://h/v1/models"
    );
    assert_eq!(
        url(ProviderKind::OpenAiResponses, "https://h/v1/"),
        "https://h/v1/models"
    );
    assert_eq!(
        url(ProviderKind::OpenAiResponses, "https://h/v1/responses"),
        "https://h/v1/models"
    );
    let responses_models = build_models_request(&ProviderConfig::new(
        ProviderKind::OpenAiResponses,
        "https://llm.example.test/v1/responses",
        ApiKey::new(TEST_KEY),
    ));
    assert_eq!(responses_models.url, "https://llm.example.test/v1/models");
    assert!(responses_models
        .headers
        .iter()
        .any(|(k, v)| k == "authorization" && v == &format!("Bearer {TEST_KEY}")));
    let responses_no_key = build_models_request(&ProviderConfig::new(
        ProviderKind::OpenAiResponses,
        "http://localhost:11434/v1/responses",
        ApiKey::new(""),
    ));
    assert!(responses_no_key
        .headers
        .iter()
        .all(|(k, _)| k != "authorization"));
    assert_eq!(
        url(ProviderKind::Anthropic, "https://h"),
        "https://h/v1/models"
    );
    assert_eq!(
        url(ProviderKind::Anthropic, "https://h/v1"),
        "https://h/v1/models"
    );
    assert_eq!(
        url(ProviderKind::Anthropic, "https://h/v1/messages"),
        "https://h/v1/models"
    );
    let anthropic = build_models_request(&config(ProviderKind::Anthropic));
    assert!(anthropic
        .headers
        .iter()
        .any(|(k, v)| k == "x-api-key" && v == TEST_KEY));
    assert!(anthropic
        .headers
        .iter()
        .any(|(k, _)| k == "anthropic-version"));
    // 没有 Key（Ollama）就不发鉴权头。
    let none = build_models_request(&ProviderConfig::new(
        ProviderKind::OpenAiChat,
        "http://localhost:11434/v1",
        ApiKey::new(""),
    ));
    assert!(none.headers.iter().all(|(k, _)| k != "authorization"));
}

#[tokio::test]
async fn the_default_get_is_unsupported_and_the_stub_does_not_pretend_otherwise() {
    let transport = StubTransport::new(Script::sse(vec![]));
    let request = build_models_request(&config(ProviderKind::OpenAiChat));
    let err = transport.get(request).await.expect_err("桩不支持 GET");
    assert!(err.to_string().contains("不支持 GET"));
}

mod loopback_get {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn real_transport_can_get_the_model_list() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let body = r#"{"data":[{"id":"m-1"},{"id":"m-2"}]}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        let transport = ReqwestTransport::build(None).unwrap();
        let cfg = ProviderConfig::new(
            ProviderKind::OpenAiChat,
            format!("http://{}:{port}/v1", Ipv4Addr::LOCALHOST),
            ApiKey::new(TEST_KEY),
        );
        let mut response = transport.get(build_models_request(&cfg)).await.unwrap();
        assert_eq!(response.status, 200);
        let mut body = Vec::new();
        while let Some(chunk) = response.body.next_chunk().await.unwrap() {
            body.extend(chunk);
        }
        let ids = crate::ai::agent::builtin::catalog::parse_models_endpoint(
            &String::from_utf8_lossy(&body),
        );
        assert_eq!(ids.len(), 2);
        let received = server.await.unwrap();
        assert!(
            received.starts_with("GET /v1/models HTTP/1.1"),
            "{received}"
        );
        assert!(received.to_lowercase().contains("authorization: bearer"));
    }
}

#[tokio::test]
async fn openai_responses_stream_chat_multi_turn_with_reasoning_replay_and_tool_call() {
    use crate::ai::agent::builtin::provider::types::ReasoningParam;

    let turn1_sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n",
        "event: response.reasoning_summary_text.delta\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"summary_index\":0,\"delta\":\"先查磁盘\"}\n\n",
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"encrypted_content\":\"enc_turn1_blob\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"先查磁盘\"}]}}\n\n",
        "event: response.output_item.added\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_df\",\"name\":\"run_command\",\"arguments\":\"\"}}\n\n",
        "event: response.function_call_arguments.delta\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":1,\"delta\":\"{\\\"command\\\":\\\"df -h\\\"}\"}\n\n",
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_df\",\"name\":\"run_command\",\"arguments\":\"{\\\"command\\\":\\\"df -h\\\"}\"}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":50,\"output_tokens\":20,\"input_tokens_details\":{\"cached_tokens\":10},\"output_tokens_details\":{\"reasoning_tokens\":8}}}}\n\n",
    );
    let turn2_sse = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"磁盘空间充足\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_2\",\"status\":\"completed\",\"usage\":{\"input_tokens\":90,\"output_tokens\":12}}}\n\n",
    );

    let cfg = ProviderConfig::new(
        ProviderKind::OpenAiResponses,
        "https://api.example.com/v1",
        ApiKey::new(TEST_KEY),
    );

    let mut req = ChatRequest {
        model: "gpt-5".to_owned(),
        system: "你是 SSH 运维助手".to_owned(),
        messages: vec![Message::User {
            text: "看看磁盘".to_owned(),
        }],
        tools: vec![ToolSpec {
            name: "run_command".to_owned(),
            description: "执行命令".to_owned(),
            input_schema: json!({"type": "object", "properties": {"command": {"type": "string"}}}),
        }],
        max_output_tokens: 1024,
        temperature: Some(0.2),
        reasoning: ReasoningParam::Effort("medium".to_owned()),
        cache_hint: false,
    };

    let t1 = StubTransport::new(Script::sse(vec![turn1_sse.as_bytes().to_vec()]));
    let mut streamed_thinking = String::new();
    let res1 = stream_chat(&t1, &cfg, &req, &mut |ev| {
        if let StreamEvent::ReasoningDelta { text } = ev {
            streamed_thinking.push_str(&text);
        }
    })
    .await
    .expect("第一轮成功");
    assert_eq!(streamed_thinking, "先查磁盘");
    assert_eq!(res1.stop, Some(StopReason::ToolUse));
    assert_eq!(res1.tool_calls.len(), 1);
    assert_eq!(res1.tool_calls[0].id, "call_df");
    // Usage::input 扣除 cache_read（50 - 10 = 40），与 OpenAI Chat 口径一致。
    assert_eq!(res1.usage.input, 40);
    assert_eq!(res1.usage.output, 20);
    assert_eq!(res1.usage.cache_read, 10);
    assert_eq!(
        res1.reasoning,
        vec![ReasoningBlock::ResponsesItem {
            id: "rs_1".to_owned(),
            encrypted_content: Some("enc_turn1_blob".to_owned()),
            summary: vec!["先查磁盘".to_owned()],
        }]
    );
    assert_eq!(
        t1.last_request().unwrap().url,
        "https://api.example.com/v1/responses"
    );

    // 第二轮回传第一轮产出的 reasoning item、function_call 和 function_call_output。
    req.messages.push(Message::Assistant(AssistantMessage {
        text: res1.text,
        reasoning: res1.reasoning,
        tool_calls: res1
            .tool_calls
            .into_iter()
            .map(|c| ToolCall {
                id: c.id,
                name: c.name,
                arguments: c.arguments.expect("有效 JSON 参数"),
            })
            .collect(),
    }));
    req.messages.push(Message::ToolResult {
        call_id: "call_df".to_owned(),
        content: "/dev/sda1 40%".to_owned(),
        is_error: false,
    });
    let t2 = StubTransport::new(Script::sse(vec![turn2_sse.as_bytes().to_vec()]));
    let res2 = stream_chat(&t2, &cfg, &req, &mut |_| {})
        .await
        .expect("第二轮成功");
    assert_eq!(res2.stop, Some(StopReason::EndTurn));
    assert_eq!(res2.text, "磁盘空间充足");

    let recorded2 = t2.last_request().unwrap();
    assert_eq!(recorded2.url, "https://api.example.com/v1/responses");
    let body2: Value = serde_json::from_slice(&recorded2.body).unwrap();
    assert_eq!(body2["store"], json!(false));
    assert_eq!(body2["include"], json!(["reasoning.encrypted_content"]));
    let input = body2["input"].as_array().unwrap();
    assert_eq!(input[1]["type"], "reasoning");
    assert_eq!(input[1]["id"], "rs_1");
    assert_eq!(input[1]["encrypted_content"], "enc_turn1_blob");
    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[2]["call_id"], "call_df");
    assert_eq!(input[3]["type"], "function_call_output");
    assert_eq!(input[3]["call_id"], "call_df");
}

#[tokio::test]
async fn live_openai_responses_connectivity_from_env() {
    let base_url = match std::env::var("ZEETERM_RESPONSES_LIVE_BASE_URL") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => {
            eprintln!(
                "skipping live_openai_responses_connectivity_from_env: ZEETERM_RESPONSES_LIVE_BASE_URL not set"
            );
            return;
        }
    };
    let model = match std::env::var("ZEETERM_RESPONSES_LIVE_MODEL") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => {
            eprintln!(
                "skipping live_openai_responses_connectivity_from_env: ZEETERM_RESPONSES_LIVE_MODEL not set"
            );
            return;
        }
    };
    let api_key = std::env::var("ZEETERM_RESPONSES_LIVE_API_KEY").unwrap_or_default();

    let transport = ReqwestTransport::build(None).expect("构建真实传输");
    let cfg = ProviderConfig::new(
        ProviderKind::OpenAiResponses,
        base_url,
        ApiKey::new(api_key),
    );

    // 1. 普通对话一轮
    let plain_req = ChatRequest {
        model: model.clone(),
        system: "Reply with a single short word.".to_owned(),
        messages: vec![Message::User {
            text: "Say pong.".to_owned(),
        }],
        tools: Vec::new(),
        max_output_tokens: 64,
        temperature: None,
        reasoning: crate::ai::agent::builtin::provider::types::ReasoningParam::Unspecified,
        cache_hint: false,
    };
    let plain = stream_chat(&transport, &cfg, &plain_req, &mut |_| {})
        .await
        .expect("普通对话连通成功");
    assert!(!plain.text.trim().is_empty());

    // 2. 工具调用一轮 + 回传结果
    let mut tool_req = ChatRequest {
        model,
        system: "When asked for a host echo, call the echo_tool once, then report the result."
            .to_owned(),
        messages: vec![Message::User {
            text: "Call echo_tool with value hello.".to_owned(),
        }],
        tools: vec![ToolSpec {
            name: "echo_tool".to_owned(),
            description: "Echo a short string".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "value": { "type": "string" } },
                "required": ["value"],
                "additionalProperties": false
            }),
        }],
        max_output_tokens: 256,
        temperature: None,
        reasoning: crate::ai::agent::builtin::provider::types::ReasoningParam::Unspecified,
        cache_hint: false,
    };
    let turn1 = stream_chat(&transport, &cfg, &tool_req, &mut |_| {})
        .await
        .expect("工具调用第一轮成功");
    assert!(!turn1.tool_calls.is_empty());
    let call_id = turn1.tool_calls[0].id.clone();
    tool_req.messages.push(Message::Assistant(AssistantMessage {
        text: turn1.text,
        reasoning: turn1.reasoning,
        tool_calls: turn1
            .tool_calls
            .into_iter()
            .map(|c| ToolCall {
                id: c.id,
                name: c.name,
                arguments: c.arguments.expect("有效 JSON 参数"),
            })
            .collect(),
    }));
    tool_req.messages.push(Message::ToolResult {
        call_id,
        content: "echoed: hello".to_owned(),
        is_error: false,
    });
    let turn2 = stream_chat(&transport, &cfg, &tool_req, &mut |_| {})
        .await
        .expect("工具调用第二轮成功");
    assert!(!turn2.text.trim().is_empty());
}

#[tokio::test]
async fn openai_responses_fixtures_replay_identically_across_all_chunkings() {
    // 1. 纯文字
    let out = replay_all_chunkings(ProviderKind::OpenAiResponses, OPENAI_RESPONSES_TEXT).await;
    let turn = ok_turn(&out);
    assert_eq!(turn.text, "你好，世界！");
    assert_eq!(turn.stop, Some(StopReason::EndTurn));
    assert_eq!(turn.usage.input, 100);
    assert_eq!(turn.usage.cache_read, 20);
    assert_eq!(turn.usage.output, 34);
    assert!(out.1.contains(&text("你好，")));
    assert!(out.1.contains(&text("世界！")));

    // 2. 思考加文字
    let out = replay_all_chunkings(ProviderKind::OpenAiResponses, OPENAI_RESPONSES_REASONING).await;
    let turn = ok_turn(&out);
    assert_eq!(turn.text, "结论在这里。");
    assert_eq!(turn.stop, Some(StopReason::EndTurn));
    assert_eq!(
        turn.reasoning,
        vec![ReasoningBlock::ResponsesItem {
            id: "rs_1".into(),
            encrypted_content: Some("enc_blob_abc".into()),
            summary: vec!["先分析原因".into()],
        }]
    );
    assert!(out.1.contains(&reasoning("先分析")));
    assert!(out.1.contains(&reasoning("原因")));

    // 3. 单个工具调用
    let out =
        replay_all_chunkings(ProviderKind::OpenAiResponses, OPENAI_RESPONSES_TOOL_SINGLE).await;
    let turn = ok_turn(&out);
    assert_eq!(turn.stop, Some(StopReason::ToolUse));
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].id, "call_single_1");
    assert_eq!(turn.tool_calls[0].name, "run_command");
    assert_eq!(
        turn.tool_calls[0].arguments.as_ref().unwrap(),
        &json!({"command": "uname -a"})
    );
    assert!(out.1.contains(&start("call_single_1", "run_command")));

    // 4. 多个并行工具调用
    let out = replay_all_chunkings(
        ProviderKind::OpenAiResponses,
        OPENAI_RESPONSES_TOOL_PARALLEL,
    )
    .await;
    let turn = ok_turn(&out);
    assert_eq!(turn.stop, Some(StopReason::ToolUse));
    assert_eq!(turn.tool_calls.len(), 2);
    assert_eq!(turn.tool_calls[0].id, "call_a");
    assert_eq!(turn.tool_calls[1].id, "call_b");
    assert_eq!(
        turn.tool_calls[0].arguments.as_ref().unwrap(),
        &json!({"command": "df -h"})
    );
    assert_eq!(
        turn.tool_calls[1].arguments.as_ref().unwrap(),
        &json!({"path": "/etc/os-release"})
    );

    // 5. 错误事件
    let out =
        replay_all_chunkings(ProviderKind::OpenAiResponses, OPENAI_RESPONSES_ERROR_EVENT).await;
    let err = out.0.expect_err("response.failed 应返回错误");
    assert_eq!(err.kind, ErrorKind::RateLimited);
    assert_eq!(err.code.as_deref(), Some("rate_limit_exceeded"));

    // 6. 中途断流
    let out = replay_all_chunkings(ProviderKind::OpenAiResponses, OPENAI_RESPONSES_TRUNCATED).await;
    let err = out.0.expect_err("缺少终结事件应返回 Interrupted");
    assert_eq!(err.kind, ErrorKind::Interrupted);
}

#[test]
fn multimodal_user_message_serializes_for_all_builtin_providers() {
    let img = crate::ai::agent::ImageAttachment {
        mime: "image/png".to_owned(),
        data: vec![137, 80, 78, 71],
    };
    let mut req = request("gpt-5");
    req.messages = vec![Message::UserWithImages {
        text: "请分析截图".into(),
        images: vec![img.clone()],
    }];

    // OpenAI Chat Completions: content array with text + image_url
    let chat_http = build_http_request(&config(ProviderKind::OpenAiChat), &req).expect("chat req");
    let chat_body: Value = serde_json::from_slice(&chat_http.body).expect("chat json");
    let chat_content = chat_body["messages"][1]["content"]
        .as_array()
        .expect("chat content array");
    assert_eq!(chat_content.len(), 2);
    assert_eq!(chat_content[0]["type"], "text");
    assert_eq!(chat_content[0]["text"], "请分析截图");
    assert_eq!(chat_content[1]["type"], "image_url");
    assert_eq!(chat_content[1]["image_url"]["url"], img.data_url());

    // OpenAI Responses API: content array with input_text + input_image
    let resp_http =
        build_http_request(&config(ProviderKind::OpenAiResponses), &req).expect("responses req");
    let resp_body: Value = serde_json::from_slice(&resp_http.body).expect("responses json");
    let resp_content = resp_body["input"][0]["content"]
        .as_array()
        .expect("responses content array");
    assert_eq!(resp_content.len(), 2);
    assert_eq!(resp_content[0]["type"], "input_text");
    assert_eq!(resp_content[0]["text"], "请分析截图");
    assert_eq!(resp_content[1]["type"], "input_image");
    assert_eq!(resp_content[1]["image_url"], img.data_url());

    // Anthropic Messages API: content array with base64 image + text
    let anth_http =
        build_http_request(&config(ProviderKind::Anthropic), &req).expect("anthropic req");
    let anth_body: Value = serde_json::from_slice(&anth_http.body).expect("anthropic json");
    let anth_content = anth_body["messages"][0]["content"]
        .as_array()
        .expect("anthropic content array");
    assert_eq!(anth_content.len(), 2);
    assert_eq!(anth_content[0]["type"], "image");
    assert_eq!(anth_content[0]["source"]["type"], "base64");
    assert_eq!(anth_content[0]["source"]["media_type"], "image/png");
    assert_eq!(anth_content[0]["source"]["data"], img.base64_data());
    assert_eq!(anth_content[1]["type"], "text");
    assert_eq!(anth_content[1]["text"], "请分析截图");
}
