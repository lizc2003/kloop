//! HTTP contract tests for the Anthropic SSE adapter: scripted wire events
//! in, StreamEvent sequences out. What the live API validated once, these
//! keep validated forever.

use std::sync::Arc;

use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::IncompleteReason;
use kloop_protocol::Message;
use kloop_protocol::OutputLimitKind;
use kloop_protocol::ReasoningEffort;
use kloop_protocol::StreamEvent;
use kloop_protocol::Usage;
use kloop_provider::Credential;
use kloop_provider::Provider;
use kloop_provider::ProviderFailureKind;
use kloop_provider::Reasoning;
use kloop_provider::StreamResult;
use kloop_provider::ThinkingMode;
use kloop_provider::ThinkingSignaturePolicy;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

fn sse_body(events: &[serde_json::Value]) -> String {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e))
        .collect()
}

async fn mount_sse(server: &MockServer, body: String) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            // The production client is process-wide; close fixture sockets so a
            // recycled wiremock port cannot inherit an idle connection.
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .insert_header("connection", "close")
                .set_body_raw(body, "text/event-stream"),
        )
        .mount(server)
        .await;
}

async fn mount_bytes(server: &MockServer, body: Vec<u8>) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            // The production client is process-wide; close fixture sockets so a
            // recycled wiremock port cannot inherit an idle connection.
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .insert_header("connection", "close")
                .set_body_bytes(body),
        )
        .mount(server)
        .await;
}

async fn collect(provider: Provider) -> Vec<StreamResult> {
    let provider = Arc::new(provider);
    let mut rx = provider.stream("test-model", "system", &[Message::user_text("hi")], &[]);
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    events
}

fn anthropic(server: &MockServer) -> Provider {
    Provider::Anthropic {
        cred: Credential::api_key("test-key"),
        base: server.uri(),
        prompt_cache: true,
        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
    }
}

#[tokio::test]
async fn streams_text_and_tool_use_with_usage() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 120}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hel"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "lo"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "bash", "input": {}}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"comm"}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "and\":\"ls\"}"}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 30}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    let ok: Vec<StreamEvent> = events.into_iter().map(|e| e.unwrap()).collect();

    // Deltas stream through, blocks finalize accumulated, Done carries
    // stop_reason + usage.
    assert!(matches!(&ok[0], StreamEvent::TextDelta(t) if t == "hel"));
    assert!(matches!(&ok[1], StreamEvent::TextDelta(t) if t == "lo"));
    assert!(
        matches!(&ok[2], StreamEvent::BlockDone(AssistantBlock::Text { text }) if text == "hello")
    );
    assert!(matches!(
        &ok[3],
        StreamEvent::BlockDone(AssistantBlock::ToolUse { id, name, input })
            if id == "t1" && name == "bash" && input == &json!({"command": "ls"})
    ));
    assert!(matches!(
        &ok[4],
        StreamEvent::Terminal {
            outcome: AssistantOutcome::ToolUse,
            usage: Some(u),
            ..
        } if *u == Usage { input_tokens: 120, output_tokens: 30, ..Default::default() }
    ));
    assert_eq!(ok.len(), 5);
}

/// 工具、system 各占一个断点，最近两条消息各标记最后一个可缓存块；
/// 完整请求断言同时约束四个断点上限和未被标记的历史前缀。
#[tokio::test]
async fn request_body_carries_cache_breakpoints() {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
    let provider = Arc::new(anthropic(&server));
    let tools = [
        kloop_protocol::ToolDef {
            name: "bash".into(),
            description: "run a command".into(),
            schema: json!({"type": "object"}),
        },
        kloop_protocol::ToolDef {
            name: "read_file".into(),
            description: "read a file".into(),
            schema: json!({"type": "object"}),
        },
    ];
    let messages = vec![
        Message::user_text("hi"),
        Message::assistant(vec![ContentBlock::ToolUse {
            id: "t1".into(),
            name: "bash".into(),
            input: json!({"command": "ls"}),
        }]),
        Message {
            role: kloop_protocol::Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "ok".into(),
                    is_error: false,
                },
                ContentBlock::Text {
                    text: "continue".into(),
                },
            ],
            provider_provenance: None,
            injected: None,
            subdirectory_instructions: Vec::new(),
        },
    ];
    let mut rx = provider.stream("test-model", "be brief", &messages, &tools);
    while rx.recv().await.is_some() {}

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "POST");
    assert_eq!(requests[0].url.path(), "/v1/messages");
    assert_eq!(requests[0].headers["x-api-key"], "test-key");
    assert_eq!(requests[0].headers["anthropic-version"], "2023-06-01");
    assert!(
        requests[0].headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "test-model",
            "max_tokens": 64_000,
            "system": [{
                "type": "text",
                "text": "be brief",
                "cache_control": {"type": "ephemeral"},
            }],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [{
                    "type": "tool_use", "id": "t1", "name": "bash",
                    "input": {"command": "ls"},
                    "cache_control": {"type": "ephemeral"},
                }]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                    {
                        "type": "text", "text": "continue",
                        "cache_control": {"type": "ephemeral"},
                    },
                ]},
            ],
            "tools": [
                {"name": "bash", "description": "run a command",
                 "input_schema": {"type": "object"}},
                {"name": "read_file", "description": "read a file",
                 "input_schema": {"type": "object"},
                 "cache_control": {"type": "ephemeral"}},
            ],
            "stream": true,
        })
    );
}

/// The session id rides the Anthropic rail as a header, not a body field:
/// Anthropic's own cache is prefix-keyed and workspace-scoped, so the hint
/// exists for gateways in front of it, and `x-claude-code-session-id` is the
/// name their protocol already defines. The body is untouched either way.
#[tokio::test]
async fn session_id_rides_the_gateway_header_without_touching_the_body() {
    for (session, expected) in [
        (Some("sess-42"), Some("sess-42")),
        (Some(""), None),
        (None, None),
        // A thread id only has to be a safe filename. Non-ASCII would ride as
        // obs-text rather than be rejected, so the guard has to be ours.
        (Some("线程-1"), None),
        // Control characters are rejected by HeaderValue itself; assert the
        // outcome, not which layer caught it.
        (Some("a\u{7f}b"), None),
    ] {
        let server = MockServer::start().await;
        mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
        let provider = Arc::new(anthropic(&server));
        let attempt = provider.attempt_identity("test", 1, "test-model");
        let mut rx = provider.stream_attempt(
            &attempt,
            Reasoning::new(None, ThinkingMode::Unset),
            /*max_output_tokens*/ 4_096,
            session,
            "be brief",
            &[Message::user_text("hi")],
            &[],
        );
        while rx.recv().await.is_some() {}

        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests[0]
                .headers
                .get("x-claude-code-session-id")
                .and_then(|value| value.to_str().ok()),
            expected,
            "session {session:?}"
        );
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(
            body.get("prompt_cache_key").is_none(),
            "the Anthropic rail has no such body field: {body}"
        );
    }
}

/// With caching off the request is byte-identical to the pre-caching shape:
/// plain string system, no cache_control anywhere, and no `tools` field at all
/// when the request has no tools (an empty array is refused by schema-validating
/// endpoints; compaction sends this every time).
#[tokio::test]
async fn cache_off_sends_plain_request() {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
    let provider = Arc::new(Provider::Anthropic {
        cred: Credential::api_key("test-key"),
        base: server.uri(),
        prompt_cache: false,
        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
    });
    let mut rx = provider.stream("test-model", "be brief", &[Message::user_text("hi")], &[]);
    while rx.recv().await.is_some() {}

    let requests = server.received_requests().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "test-model",
            "max_tokens": 64_000,
            "system": "be brief",
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            ],
            "stream": true,
        })
    );
}

/// A history a chat service wrote reaches this rail after a `/provider` switch:
/// its ids go out legal and still paired. Two ids that would go out as one
/// never reach the wire at all.
#[tokio::test]
async fn tool_ids_from_another_rail_are_translated_before_the_wire() {
    let history = |first: &str, second: &str| {
        let mut messages = vec![Message::user_text("hi")];
        for id in [first, second] {
            messages.push(Message::assistant(vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "read_file".into(),
                input: json!({}),
            }]));
            messages.push(Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: "ok".into(),
                is_error: false,
            }]));
        }
        messages
    };
    let send = |messages: Vec<Message>| async move {
        let server = MockServer::start().await;
        mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
        let provider = Arc::new(Provider::Anthropic {
            cred: Credential::api_key("test-key"),
            base: server.uri(),
            prompt_cache: false,
            thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
        });
        let mut rx = provider.stream("test-model", "s", &messages, &[]);
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        (events, server.received_requests().await.unwrap())
    };

    let (_, requests) = send(history("functions.read_file:0", "functions.read_file:1")).await;
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    let pair = |id: &str| {
        [
            json!({"role": "assistant", "content": [
                {"type": "tool_use", "id": id, "name": "read_file", "input": {}},
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": "ok"},
            ]}),
        ]
    };
    let mut expected = vec![json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})];
    expected.extend(pair("functions_read_file_0_f9cc2c7822d54220"));
    expected.extend(pair("functions_read_file_1_92a89ddf6b6a6230"));
    assert_eq!(body["messages"], json!(expected));

    let (events, requests) = send(history("a.b", "a_b_2e7336dc8eba87ef")).await;
    assert_eq!(requests.len(), 0);
    let [Err(failure)] = events.as_slice() else {
        panic!("expected one failure, got {events:?}");
    };
    assert_eq!(failure.kind(), &ProviderFailureKind::Protocol);
}

/// Cache usage fields from message_start survive into Done: they are context
/// the window still holds, reported next to (not inside) input_tokens.
#[tokio::test]
async fn cache_usage_fields_are_parsed() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {
                "input_tokens": 10,
                "cache_read_input_tokens": 900,
                "cache_creation_input_tokens": 50,
            }}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(anthropic(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();
    assert!(matches!(
        &ok[0],
        StreamEvent::Terminal { usage: Some(u), .. }
            if *u == Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_input_tokens: 900,
                cache_creation_input_tokens: 50,
            }
    ));
}

/// A gateway may zero message_start's cache fields and report the cumulative
/// counts on message_delta; the later report wins, exactly as for a repeated
/// Chat usage frame. Otherwise the input looks like 0 and compaction triggers
/// far too late.
#[tokio::test]
async fn message_delta_cumulative_usage_overrides_message_start() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {
                "input_tokens": 0,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0,
            }}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {
                "output_tokens": 7,
                "input_tokens": 1_234,
                "cache_read_input_tokens": 1_000,
                "cache_creation_input_tokens": 34,
            }}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(anthropic(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();
    assert!(matches!(
        &ok[0],
        StreamEvent::Terminal { usage: Some(u), .. }
            if *u == Usage {
                input_tokens: 1_234,
                output_tokens: 7,
                cache_read_input_tokens: 1_000,
                cache_creation_input_tokens: 34,
            }
    ));
}

/// `cache_read_input_tokens: null` is a report of "no hit", not bad data. This
/// one arrives in message_start, where a protocol error makes every request
/// on that gateway fail before any output.
#[tokio::test]
async fn null_cache_fields_count_as_no_hit() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {
                "input_tokens": 10,
                "cache_read_input_tokens": null,
                "cache_creation_input_tokens": null,
            }}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(anthropic(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();
    assert!(matches!(
        &ok[0],
        StreamEvent::Terminal { usage: Some(u), .. }
            if *u == Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            }
    ));
}

/// A missing required count is a protocol error, not a process abort. The usage
/// block is a map once validated, and indexing a map by a missing key panics —
/// `get` keeps the failure typed and retryable-or-not by the same rules as any
/// other bad count.
#[tokio::test]
async fn missing_required_usage_counts_are_protocol_errors() {
    let cases = [
        json!({"type": "message_start", "message": {"usage": {}}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {}}),
    ];
    for bad in cases {
        let server = MockServer::start().await;
        let mut events =
            vec![json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}})];
        // Drop the valid opening frame when the case is itself a bad opening;
        // a message_delta still needs it.
        if bad["type"] == "message_start" {
            events.clear();
        }
        events.push(bad);
        events.push(json!({"type": "message_stop"}));
        mount_sse(&server, sse_body(&events)).await;

        let out = collect(anthropic(&server)).await;
        assert_eq!(out.len(), 1, "{out:?}");
        let error = out.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
        assert!(!error.is_retryable());
    }
}

#[tokio::test]
async fn stop_reasons_map_to_typed_outcomes() {
    let cases = [
        ("end_turn", AssistantOutcome::EndTurn),
        ("stop_sequence", AssistantOutcome::EndTurn),
        (
            "max_tokens",
            AssistantOutcome::OutputLimit(OutputLimitKind::MaxOutputTokens),
        ),
        (
            "model_context_window_exceeded",
            AssistantOutcome::OutputLimit(OutputLimitKind::ModelContextWindow),
        ),
        ("refusal", AssistantOutcome::Refused),
        (
            "pause_turn",
            AssistantOutcome::Incomplete(IncompleteReason::PauseTurn),
        ),
    ];
    let server = MockServer::start().await;
    for (reason, expected) in cases {
        mount_sse(
            &server,
            sse_body(&[
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 2}}}),
                json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 1}}),
                json!({"type": "message_stop"}),
            ]),
        )
        .await;
        let events = collect(anthropic(&server)).await;
        assert_eq!(events.len(), 1, "reason {reason}");
        assert!(matches!(
            events[0].as_ref().unwrap(),
            StreamEvent::Terminal { outcome, .. } if outcome == &expected
        ));
        server.reset().await;
    }
}

#[tokio::test]
async fn required_order_identity_and_stop_reason_fail_closed() {
    let cases = vec![
        vec![json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}})],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
        ],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "content_block": {"type": "text", "text": ""}}),
        ],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "t", "name": "", "input": {}}}),
        ],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "t", "name": "bash", "input": []}}),
        ],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_delta", "index": 7,
                "delta": {"type": "text_delta", "text": "orphan"}}),
        ],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "message_stop"}),
        ],
        vec![
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "future_reason"}, "usage": {"output_tokens": 1}}),
        ],
    ];
    let server = MockServer::start().await;
    for (index, events) in cases.into_iter().enumerate() {
        mount_sse(&server, sse_body(&events)).await;
        let result = collect(anthropic(&server)).await;
        assert_eq!(result.len(), 1, "case {index}");
        let error = result.into_iter().next().unwrap().unwrap_err();
        assert_eq!(
            error.kind(),
            &ProviderFailureKind::Protocol,
            "case {index}: {error}"
        );
        assert!(!error.is_retryable(), "case {index}");
        server.reset().await;
    }
}

#[tokio::test]
async fn unsupported_content_blocks_fail_closed() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "server_tool_use", "id": "s1"}}),
        ]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("unsupported content block"));
}

#[tokio::test]
async fn concurrent_same_kind_display_blocks_fail_closed() {
    let server = MockServer::start().await;
    for block in [
        json!({"type": "text", "text": ""}),
        json!({"type": "thinking", "thinking": "", "signature": ""}),
    ] {
        mount_sse(
            &server,
            sse_body(&[
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
                json!({"type": "content_block_start", "index": 0, "content_block": block.clone()}),
                json!({"type": "content_block_start", "index": 1, "content_block": block}),
            ]),
        )
        .await;
        let events = collect(anthropic(&server)).await;
        assert_eq!(events.len(), 1);
        let error = events.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
        assert!(!error.after_semantic_output());
        server.reset().await;
    }
}

#[tokio::test]
async fn terminal_is_low_latency_but_later_complete_semantic_frames_fail_closed() {
    let terminal = [
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];
    let server = MockServer::start().await;

    let mut partial_tail = sse_body(&terminal);
    partial_tail.push_str("event: ping\ndata: {");
    mount_sse(&server, partial_tail).await;
    let events = collect(anthropic(&server)).await;
    assert!(matches!(
        events.as_slice(),
        [Ok(StreamEvent::Terminal {
            outcome: AssistantOutcome::EndTurn,
            ..
        })]
    ));

    server.reset().await;
    let duplicate = sse_body(&[
        terminal[0].clone(),
        terminal[1].clone(),
        terminal[2].clone(),
        terminal[2].clone(),
    ]);
    mount_sse(&server, duplicate).await;
    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());

    server.reset().await;
    mount_bytes(&server, b"event: message_start\ndata: \xff\n\n".to_vec()).await;
    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
}

/// The thinking SSE contract: thinking_delta streams as ThinkingDelta events,
/// signature_delta accumulates silently, and the finished block carries both
/// — followed by a complete-at-start redacted_thinking block.
#[tokio::test]
async fn thinking_blocks_stream_and_finalize_with_signature() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "let me"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": " see"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-abc"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "redacted_thinking", "data": "blob"}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "text_delta", "text": "answer"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 8}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(anthropic(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();
    assert!(matches!(&ok[0], StreamEvent::ThinkingDelta(t) if t == "let me"));
    assert!(matches!(&ok[1], StreamEvent::ThinkingDelta(t) if t == " see"));
    assert!(matches!(
        &ok[2],
        StreamEvent::BlockDone(AssistantBlock::Thinking { thinking, signature })
            if thinking == "let me see" && signature == "sig-abc"
    ));
    assert!(matches!(
        &ok[3],
        StreamEvent::BlockDone(AssistantBlock::RedactedThinking { data }) if data == "blob"
    ));
    assert!(matches!(&ok[4], StreamEvent::TextDelta(t) if t == "answer"));
    assert!(
        matches!(&ok[5], StreamEvent::BlockDone(AssistantBlock::Text { text }) if text == "answer")
    );
    assert!(matches!(&ok[6], StreamEvent::Terminal { .. }));
    assert_eq!(ok.len(), 7);
}

#[tokio::test]
async fn thinking_signature_can_arrive_after_block_start() {
    let server = MockServer::start().await;
    for (content, signature) in [
        (json!({"type": "thinking", "thinking": ""}), "sig-abc"),
        (
            json!({"type": "thinking", "thinking": "", "signature": ""}),
            "sig-abc",
        ),
        (
            json!({"type": "thinking", "thinking": "", "signature": "seed-"}),
            "seed-sig-abc",
        ),
    ] {
        server.reset().await;
        mount_sse(
            &server,
            sse_body(&[
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
                json!({"type": "content_block_start", "index": 0, "content_block": content}),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "思考"}}),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-"}}),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "abc"}}),
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 8}}),
                json!({"type": "message_stop"}),
            ]),
        )
        .await;
        let events: Vec<_> = collect(anthropic(&server))
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            events,
            vec![
                StreamEvent::ThinkingDelta("思考".into()),
                StreamEvent::BlockDone(AssistantBlock::Thinking {
                    thinking: "思考".into(),
                    signature: signature.into(),
                }),
                StreamEvent::Terminal {
                    outcome: AssistantOutcome::EndTurn,
                    usage: Some(Usage {
                        input_tokens: 10,
                        output_tokens: 8,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    }),
                    reasoning_removals: Default::default(),
                },
            ]
        );
    }
}

#[tokio::test]
async fn completed_thinking_without_signature_fails_before_tool_use() {
    let server = MockServer::start().await;
    for (content, thinking_delta) in [
        (json!({"type": "thinking", "thinking": ""}), Some("思考")),
        (
            json!({"type": "thinking", "thinking": "", "signature": ""}),
            Some("思考"),
        ),
        (json!({"type": "thinking", "thinking": "思考"}), None),
        (
            json!({"type": "thinking", "thinking": "思考", "signature": ""}),
            None,
        ),
        (json!({"type": "thinking", "thinking": ""}), Some(" ")),
    ] {
        for signature_delta in [None, Some("")] {
            server.reset().await;
            let mut wire = vec![
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
                json!({"type": "content_block_start", "index": 0, "content_block": content}),
            ];
            if let Some(thinking) = thinking_delta {
                wire.push(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": thinking}}));
            }
            if let Some(signature) = signature_delta {
                wire.push(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": signature}}));
            }
            wire.extend([
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "call-1", "name": "record_note", "input": {"body": "note"}}}),
                json!({"type": "content_block_stop", "index": 1}),
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 8}}),
                json!({"type": "message_stop"}),
            ]);
            mount_sse(&server, sse_body(&wire)).await;
            let mut events = collect(anthropic(&server)).await.into_iter();
            if let Some(thinking) = thinking_delta {
                assert_eq!(
                    events.next().unwrap().unwrap(),
                    StreamEvent::ThinkingDelta(thinking.into())
                );
            }
            let error = events.next().unwrap().unwrap_err();
            assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
            assert!(!error.is_retryable());
            assert_eq!(error.after_semantic_output(), thinking_delta.is_some());
            assert!(error.to_string().contains("thinking signature"));
            assert!(events.next().is_none());
        }
    }
}

#[tokio::test]
async fn optional_unsigned_thinking_survives_a_tool_round_and_replay() {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(&[
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "thought"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "call-1", "name": "record_note", "input": {"body": "note"}}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 8}}),
        json!({"type": "message_stop"}),
    ])).await;
    let provider = Arc::new(Provider::Anthropic {
        cred: Credential::api_key("test-key"),
        base: server.uri(),
        prompt_cache: false,
        thinking_signature: ThinkingSignaturePolicy::Optional,
    });
    let mut stream = provider.stream("test-model", "system", &[Message::user_text("hi")], &[]);
    let mut events = Vec::new();
    while let Some(event) = stream.recv().await {
        events.push(event.unwrap());
    }
    let blocks = vec![
        AssistantBlock::Thinking {
            thinking: "thought".into(),
            signature: String::new(),
        },
        AssistantBlock::ToolUse {
            id: "call-1".into(),
            name: "record_note".into(),
            input: json!({"body": "note"}),
        },
    ];
    assert_eq!(
        events,
        vec![
            StreamEvent::ThinkingDelta("thought".into()),
            StreamEvent::BlockDone(blocks[0].clone()),
            StreamEvent::BlockDone(blocks[1].clone()),
            StreamEvent::Terminal {
                outcome: AssistantOutcome::ToolUse,
                usage: Some(Usage {
                    input_tokens: 10,
                    output_tokens: 8,
                    cache_read_input_tokens: 0,
                    cache_creation_input_tokens: 0
                }),
                reasoning_removals: Default::default(),
            },
        ]
    );
    server.reset().await;
    mount_sse(&server, sse_body(&[
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 20}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": "answer"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 8}}),
        json!({"type": "message_stop"}),
    ])).await;
    let messages = vec![
        Message::user_text("hi"),
        Message::assistant_from_provider(
            blocks
                .into_iter()
                .map(AssistantBlock::into_content_block)
                .collect(),
            provider.response_provenance("test-model"),
        ),
        Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content: "recorded".into(),
            is_error: false,
        }]),
    ];
    let mut stream = provider.stream("test-model", "system", &messages, &[]);
    while let Some(event) = stream.recv().await {
        event.unwrap();
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = requests[0].body_json().unwrap();
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "thought"},
                {"type": "tool_use", "id": "call-1", "name": "record_note", "input": {"body": "note"}},
            ]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call-1", "content": "recorded"}]},
        ])
    );
}

#[tokio::test]
async fn required_signature_rejects_unsigned_history_before_network_io() {
    let server = MockServer::start().await;
    let provider = Arc::new(anthropic(&server));
    let messages = [Message::assistant_from_provider(
        vec![ContentBlock::Thinking {
            thinking: "thought".into(),
            signature: String::new(),
        }],
        provider.response_provenance("test-model"),
    )];
    let mut stream = provider.stream("test-model", "system", &messages, &[]);
    let error = stream.recv().await.unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(
        error
            .to_string()
            .contains("cannot replay thinking without a signature")
    );
    assert!(!error.after_semantic_output());
    assert!(stream.recv().await.is_none());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn empty_thinking_is_dropped_but_signature_only_thinking_is_preserved() {
    let server = MockServer::start().await;
    for (content, signature) in [
        (json!({"type": "thinking", "thinking": ""}), ""),
        (
            json!({"type": "thinking", "thinking": "", "signature": ""}),
            "",
        ),
        (
            json!({"type": "thinking", "thinking": "", "signature": "sig-start"}),
            "sig-start",
        ),
    ] {
        for signature_delta in [None, Some("sig-delta")] {
            server.reset().await;
            let mut wire = vec![
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
                json!({"type": "content_block_start", "index": 0, "content_block": content}),
            ];
            if let Some(signature) = signature_delta {
                wire.push(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": signature}}));
            }
            wire.extend([
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": "answer"}}),
                json!({"type": "content_block_stop", "index": 1}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 8}}),
                json!({"type": "message_stop"}),
            ]);
            mount_sse(&server, sse_body(&wire)).await;
            let events: Vec<_> = collect(anthropic(&server))
                .await
                .into_iter()
                .map(Result::unwrap)
                .collect();
            let signature = format!("{signature}{}", signature_delta.unwrap_or_default());
            let mut expected = Vec::new();
            if !signature.is_empty() {
                expected.push(StreamEvent::BlockDone(AssistantBlock::Thinking {
                    thinking: String::new(),
                    signature,
                }));
            }
            expected.extend([
                StreamEvent::BlockDone(AssistantBlock::Text {
                    text: "answer".into(),
                }),
                StreamEvent::Terminal {
                    outcome: AssistantOutcome::EndTurn,
                    usage: Some(Usage {
                        input_tokens: 10,
                        output_tokens: 8,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    }),
                    reasoning_removals: Default::default(),
                },
            ]);
            assert_eq!(events, expected);
        }
    }
}

#[tokio::test]
async fn malformed_thinking_signatures_fail_closed() {
    let server = MockServer::start().await;
    for policy in [
        ThinkingSignaturePolicy::Required,
        ThinkingSignaturePolicy::Optional,
    ] {
        for phase in ["start", "delta"] {
            for invalid in [json!(null), json!(42), json!(true), json!([]), json!({})] {
                server.reset().await;
                let mut content = json!({"type": "thinking", "thinking": "", "signature": ""});
                if phase == "start" {
                    content["signature"] = invalid.clone();
                }
                let mut events = vec![
                    json!({"type": "message_start", "message": {"usage": {"input_tokens": 10}}}),
                    json!({"type": "content_block_start", "index": 0, "content_block": content}),
                ];
                if phase == "delta" {
                    events.push(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": invalid}}));
                }
                events.extend([
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 8}}),
                json!({"type": "message_stop"}),
            ]);
                mount_sse(&server, sse_body(&events)).await;
                let events = collect(Provider::Anthropic {
                    cred: Credential::api_key("test-key"),
                    base: server.uri(),
                    prompt_cache: true,
                    thinking_signature: policy,
                })
                .await;
                assert_eq!(events.len(), 1, "{phase}");
                let error = events.into_iter().next().unwrap().unwrap_err();
                assert_eq!(error.kind(), &ProviderFailureKind::Protocol, "{phase}");
                assert!(!error.is_retryable(), "{phase}");
                assert!(error.to_string().contains("thinking signature"), "{phase}");
            }
        }
    }
}

/// History thinking blocks replay verbatim (signature included, empty text
/// included) and the moving cache breakpoint skips them; the thinking request
/// field follows the configured mode. `max_tokens` is the number the route
/// resolved (answer room plus the budget, there) — the adapter adds nothing.
#[tokio::test]
async fn thinking_replay_and_request_modes() {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
    let provider = Arc::new(Provider::Anthropic {
        cred: Credential::api_key("test-key"),
        base: server.uri(),
        prompt_cache: true,
        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
    });
    // Contrived: a trailing assistant message ending in thinking, to pin the
    // breakpoint-skips-thinking rule.
    let messages = vec![
        Message::user_text("hi"),
        Message::assistant_from_provider(
            vec![
                ContentBlock::Thinking {
                    thinking: String::new(),
                    signature: "sig".into(),
                },
                ContentBlock::Text { text: "so".into() },
                ContentBlock::RedactedThinking { data: "d".into() },
            ],
            provider.response_provenance("test-model"),
        ),
    ];
    let attempt = provider.attempt_identity("test", 1, "test-model");
    let mut rx = provider.stream_attempt(
        &attempt,
        Reasoning::new(Some(ReasoningEffort::High), ThinkingMode::Budget(2048)),
        /*max_output_tokens*/ 4_096,
        /*cache_key*/ None,
        "s",
        &messages,
        &[],
    );
    while rx.recv().await.is_some() {}

    let requests = server.received_requests().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body["thinking"],
        json!({"type": "enabled", "budget_tokens": 2048})
    );
    assert_eq!(
        body.get("output_config"),
        None,
        "a budget-dialect model reads no effort field; sending one is an error there"
    );
    assert_eq!(body["max_tokens"], json!(4_096));
    assert_eq!(
        body["messages"][1]["content"],
        json!([
            {"type": "thinking", "thinking": "", "signature": "sig"},
            {
                "type": "text", "text": "so",
                "cache_control": {"type": "ephemeral"},
            },
            {"type": "redacted_thinking", "data": "d"},
        ]),
        "replay is verbatim; the breakpoint lands on the last cacheable block"
    );
}

/// Adaptive and off modes map to their wire shapes; Unset sends no field. The
/// cap is the route's number whatever the mode.
#[tokio::test]
async fn thinking_mode_field_shapes() {
    let server = MockServer::start().await;
    for (mode, expected) in [
        (ThinkingMode::Unset, None),
        (ThinkingMode::Off, Some(json!({"type": "disabled"}))),
        (ThinkingMode::Adaptive, Some(json!({"type": "adaptive"}))),
    ] {
        server.reset().await;
        mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
        let provider = Arc::new(Provider::Anthropic {
            cred: Credential::api_key("test-key"),
            base: server.uri(),
            prompt_cache: true,
            thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
        });
        let attempt = provider.attempt_identity("test", 1, "test-model");
        let mut rx = provider.stream_attempt(
            &attempt,
            Reasoning::new(None, mode),
            /*max_output_tokens*/ 4_096,
            /*cache_key*/ None,
            "s",
            &[Message::user_text("hi")],
            &[],
        );
        while rx.recv().await.is_some() {}
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body.get("thinking").cloned(), expected, "mode {mode:?}");
        assert_eq!(body["max_tokens"], json!(4_096), "mode {mode:?}");
    }
}

/// Even here, where the wire is Anthropic's own, the argument string is the
/// model's. An unreadable one is handed back as a call the turn can answer,
/// not as a dead stream.
#[tokio::test]
async fn malformed_tool_input_comes_back_as_an_invalid_call() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "t1", "name": "bash", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{not json"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 3}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let events: Vec<StreamEvent> = collect(anthropic(&server))
        .await
        .into_iter()
        .map(|event| event.unwrap())
        .collect();
    let [
        StreamEvent::BlockDone(block),
        StreamEvent::Terminal { outcome, .. },
    ] = &events[..]
    else {
        panic!("expected one invalid call and a terminal, got {events:?}");
    };
    assert_eq!(outcome, &AssistantOutcome::ToolUse);
    let AssistantBlock::InvalidToolUse {
        id,
        name,
        raw,
        error,
    } = block
    else {
        panic!("expected an invalid call, got {block:?}");
    };
    assert_eq!(
        (id.as_str(), name.as_str(), raw.as_str()),
        ("t1", "bash", "{not json")
    );
    assert!(error.contains("column"), "{error}");
}

#[tokio::test]
async fn http_overflow_maps_to_overflow_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
        ))
        .mount(&server)
        .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::ContextOverflow);
}

/// `request_too_large` is the request body over its byte limit, not the prompt
/// over the window: compaction trims tokens and may not shrink the bytes, so it
/// stays an ordinary fatal HTTP failure instead of triggering a summary.
#[tokio::test]
async fn http_request_too_large_is_not_an_overflow() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(413).set_body_string(
            r#"{"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#,
        ))
        .mount(&server)
        .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(
        (
            error.kind().clone(),
            error.is_retryable(),
            error.retry_after()
        ),
        (ProviderFailureKind::Http { status: 413 }, false, None)
    );
}

/// The label outranks the prose: a `rate_limit_error` whose message says "too
/// many tokens" is a throttle to wait out, not an overflow to pay a summary for.
#[tokio::test]
async fn stream_rate_limit_error_mentioning_tokens_is_not_an_overflow() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[json!({"type": "error", "error": {
            "type": "rate_limit_error",
            "message": "Too many tokens, please wait before trying again.",
        }})]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(
        (error.kind().clone(), error.is_retryable()),
        (ProviderFailureKind::Protocol, true)
    );
}

/// Anthropic's `overloaded_error` (HTTP 529) is transient — surfaced faithfully
/// and retryable (retry is still gated on no prior semantic output upstream).
#[tokio::test]
async fn stream_error_event_surfaces_as_error() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "try later"}}),
        ]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
    assert!(error.to_string().contains("overloaded_error"));
}

/// A client-side/permanent error type stays fatal.
#[tokio::test]
async fn stream_error_event_with_fatal_type_stays_fatal() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "error", "error": {"type": "authentication_error", "message": "bad key"}}),
        ]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("authentication_error"));
}

/// A stream that dies without message_stop emits one typed incomplete error;
/// an unfinished content block is never fabricated.
#[tokio::test]
async fn stream_without_message_stop_is_an_error() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "partial"}}),
        ]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0].as_ref().unwrap(),
        StreamEvent::TextDelta(t) if t == "partial"
    ));
    let error = events[1].as_ref().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
    assert!(error.to_string().contains("before message_stop"));
}

#[tokio::test]
async fn malformed_sse_json_is_a_terminal_protocol_error() {
    let server = MockServer::start().await;
    mount_sse(&server, "event: message_start\ndata: {oops\n\n".into()).await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn message_stop_does_not_close_an_unfinished_block() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "t1", "name": "bash", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"command\":"}}),
            json!({"type": "message_stop"}),
        ]),
    )
    .await;

    let events = collect(anthropic(&server)).await;
    assert_eq!(events.len(), 1, "partial tool JSON must stay invisible");
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("unfinished content blocks"));
}

/// The session effort renders into `output_config` on this rail (its own
/// spelling — `reasoning`/`reasoning_effort` belong to the OpenAI rails).
///
/// Two levels never reach that field. `none` is not an effort value here at
/// all — "do no reasoning" is the `thinking` parameter, so the route resolves
/// it to a disabled mode and no `output_config` goes out. And a budget-dialect
/// model has already taken the whole of the effort as a token count, so sending
/// one would be an error on exactly the models that read budgets.
///
/// The mode itself arrives resolved: picking it from the model and the session
/// effort is the route's job (`ThinkingRouting`), not the renderer's.
#[tokio::test]
async fn effort_and_thinking_render_as_one_knob() {
    for (effort, mode, output_config, thinking) in [
        (None, ThinkingMode::Unset, None, None),
        (
            Some(ReasoningEffort::XHigh),
            ThinkingMode::Adaptive,
            Some(json!({"effort": "xhigh"})),
            Some(json!({"type": "adaptive"})),
        ),
        (
            Some(ReasoningEffort::None),
            ThinkingMode::Off,
            None,
            Some(json!({"type": "disabled"})),
        ),
        (
            Some(ReasoningEffort::Medium),
            ThinkingMode::Budget(8192),
            None,
            Some(json!({"type": "enabled", "budget_tokens": 8192})),
        ),
    ] {
        let server = MockServer::start().await;
        mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
        let provider = Arc::new(anthropic(&server));
        let attempt = provider.attempt_identity("anthropic", 1, "test-model");
        let mut rx = provider.stream_attempt(
            &attempt,
            Reasoning::new(effort, mode),
            /*max_output_tokens*/ 4_096,
            /*cache_key*/ None,
            "s",
            &[Message::user_text("hi")],
            &[],
        );
        while rx.recv().await.is_some() {}
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body.get("output_config").cloned(),
            output_config,
            "{effort:?}"
        );
        assert_eq!(body.get("thinking").cloned(), thinking, "{effort:?}");
    }
}

/// A disabled mode sends the disabled field and nothing else — no `output_config`
/// rides along to contradict it. (Which efforts resolve to this mode is the
/// route's business; see `ThinkingRouting` in core.)
#[tokio::test]
async fn a_disabled_mode_sends_no_effort_alongside_it() {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(&[json!({"type": "message_stop"})])).await;
    let provider = Arc::new(Provider::Anthropic {
        cred: Credential::api_key("test-key"),
        base: server.uri(),
        prompt_cache: false,
        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
    });
    let attempt = provider.attempt_identity("anthropic", 1, "test-model");
    let mut rx = provider.stream_attempt(
        &attempt,
        Reasoning::new(Some(ReasoningEffort::None), ThinkingMode::Off),
        /*max_output_tokens*/ 4_096,
        /*cache_key*/ None,
        "s",
        &[Message::user_text("hi")],
        &[],
    );
    while rx.recv().await.is_some() {}
    let requests = server.received_requests().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
    assert!(body.get("output_config").is_none());
}

/// The Messages wire has two credential spellings in the wild — Anthropic's own
/// SDK sends `x-api-key` or `Authorization: Bearer`, and gateways in front of it
/// pick one — so the credential decides, not the rail. The mock only answers a
/// Bearer request: anything else falls through to a 404 and the stream fails.
#[tokio::test]
async fn the_credential_spelling_travels_with_the_credential() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .insert_header("connection", "close")
                .set_body_raw(
                    sse_body(&[
                        json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
                        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ok"}}),
                        json!({"type": "content_block_stop", "index": 0}),
                        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
                        json!({"type": "message_stop"}),
                    ]),
                    "text/event-stream",
                ),
        )
        .mount(&server)
        .await;

    let events = collect(Provider::Anthropic {
        cred: Credential::bearer("test-key"),
        base: server.uri(),
        prompt_cache: true,
        thinking_signature: kloop_provider::ThinkingSignaturePolicy::Required,
    })
    .await;
    assert!(matches!(
        events.last().unwrap().as_ref().unwrap(),
        StreamEvent::Terminal { .. }
    ));
}

/// A wrong base URL and a dead gateway both answer 404, and the body says
/// nothing about which path was asked for — the endpoint is a configured base
/// plus a rail-chosen suffix, so the failure has to name the whole thing.
#[tokio::test]
async fn http_failures_name_the_endpoint_they_were_sent_to() {
    let server = MockServer::start().await;
    let events = collect(anthropic(&server)).await;
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Http { status: 404 });
    assert!(
        error
            .to_string()
            .contains(&format!("{}/v1/messages", server.uri())),
        "{error}"
    );
}
