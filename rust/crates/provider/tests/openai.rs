//! HTTP contract tests for the OpenAI-compat adapter: chat/completions
//! delta streams in, StreamEvent sequences out.

use std::sync::Arc;
use std::time::Duration;

use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::Message;
use kloop_protocol::OutputLimitKind;
use kloop_protocol::ReasoningEffort;
use kloop_protocol::StreamEvent;
use kloop_protocol::Usage;
use kloop_provider::ChatOutputCapField;
use kloop_provider::ChatReasoningField;
use kloop_provider::ChatReasoningSignature;
use kloop_provider::Credential;
use kloop_provider::Provider;
use kloop_provider::ProviderFailure;
use kloop_provider::ProviderFailureKind;
use kloop_provider::Reasoning;
use kloop_provider::StreamResult;
use serde_json::Value;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;

mod support;

use support::ChunkedSse;

fn sse_body(chunks: &[Value], done: bool) -> String {
    let mut body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    if done {
        body.push_str("data: [DONE]\n\n");
    }
    body
}

async fn mount_sse(server: &MockServer, body: String) {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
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
        .and(path("/chat/completions"))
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

fn openai(server: &MockServer) -> Provider {
    Provider::OpenAiCompat {
        cred: Credential::bearer("test-key"),
        base: server.uri(),
        output_cap_field: ChatOutputCapField::MaxTokens,
    }
}

async fn ok_events(server: &MockServer) -> Vec<StreamEvent> {
    collect(openai(server))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect()
}

fn terminal(outcome: AssistantOutcome, usage: Option<Usage>) -> StreamEvent {
    StreamEvent::Terminal {
        outcome,
        usage,
        reasoning_removals: Default::default(),
    }
}

/// With nothing declared, the chat rail asks for the same output cap as
/// Responses, and for the same reason: reasoning tokens come out of this
/// budget too, and there is no "retry with a bigger cap" step behind either
/// rail.
#[tokio::test]
async fn chat_requests_carry_the_openai_output_cap() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                json!({"choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 1}}),
            ],
            true,
        ),
    )
    .await;

    let provider = Arc::new(openai(&server));
    let mut rx = provider.stream("test-model", "be brief", &[Message::user_text("hi")], &[]);
    while rx.recv().await.is_some() {}

    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["max_tokens"], json!(65_536));
    assert!(
        body.get("tools").is_none(),
        "an empty tool list must be omitted, not sent as []: {body}"
    );
}

/// Official reasoning endpoints accept only `max_completion_tokens` and refuse
/// `max_tokens`; a profile can move the cap there. The compat field is then
/// absent, not sent alongside.
#[tokio::test]
async fn chat_output_cap_field_is_configurable() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})],
            true,
        ),
    )
    .await;
    let provider = Arc::new(Provider::OpenAiCompat {
        cred: Credential::bearer("test-key"),
        base: server.uri(),
        output_cap_field: ChatOutputCapField::MaxCompletionTokens,
    });
    let mut rx = provider.stream("test-model", "be brief", &[Message::user_text("hi")], &[]);
    while rx.recv().await.is_some() {}

    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["max_completion_tokens"], json!(65_536));
    assert!(
        body.get("max_tokens").is_none(),
        "only one cap field may be sent: {body}"
    );
}

/// A details block that is present but not an object is bad data. Chained
/// indexing would turn `"bad"` or `[]` into `Null` and silently report a cache
/// miss; the type check keeps the old rejection.
#[tokio::test]
async fn non_object_cache_details_are_protocol_errors() {
    for details in [json!("bad"), json!([])] {
        let server = MockServer::start().await;
        mount_sse(
            &server,
            sse_body(
                &[
                    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                    json!({"choices": [], "usage": {
                        "prompt_tokens": 9,
                        "completion_tokens": 1,
                        "prompt_tokens_details": details,
                    }}),
                ],
                true,
            ),
        )
        .await;

        let events = collect(openai(&server)).await;
        assert_eq!(events.len(), 1, "{events:?}");
        let error = events.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
        assert!(!error.is_retryable());
    }
}

/// A complete bad frame in the tail is not a cut connection: invalid UTF-8
/// still fails closed, because that frame arrived in full and the parser
/// rejected it.
#[tokio::test]
async fn invalid_utf8_tail_frame_after_finish_reason_still_fails() {
    let server = ChunkedSse::start(vec![
        format!(
            "data: {}\n\n",
            json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]}),
        )
        .into_bytes(),
        format!(
            "data: {}\n\n",
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        )
        .into_bytes(),
        b"data: \xff\n\n".to_vec(),
    ]);
    let provider = Provider::OpenAiCompat {
        cred: Credential::bearer("test-key"),
        base: server.base().to_string(),
        output_cap_field: ChatOutputCapField::MaxTokens,
    };

    let events = collect(provider).await;
    let error = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(error.after_semantic_output());
}

/// Text deltas, tool_calls accumulated across chunks by index, usage arriving
/// AFTER finish_reason (the include_usage contract), then [DONE].
#[tokio::test]
async fn accumulates_tool_calls_and_usage_across_chunks() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "thin"}}]}),
                json!({"choices": [{"index": 0, "delta": {"content": "king"}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": 0, "id": "c1", "function": {"name": "", "arguments": "{\"comm"}}
                ]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": 0, "function": {"name": "bash", "arguments": "and\":\"ls\"}"}},
                    {"index": 1, "id": "c2", "function": {"name": "read_file", "arguments": "{\"path\":\"x\"}"}}
                ]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": 0, "id": "", "function": {"name": "", "arguments": ""}}
                ]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
                json!({"choices": [], "usage": {"prompt_tokens": 88, "completion_tokens": 17}}),
            ],
            true,
        ),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(openai(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();

    assert!(matches!(&ok[0], StreamEvent::TextDelta(t) if t == "thin"));
    assert!(matches!(&ok[1], StreamEvent::TextDelta(t) if t == "king"));
    assert!(matches!(
        &ok[2],
        StreamEvent::BlockDone(AssistantBlock::Text { text }) if text == "thinking"
    ));
    assert!(matches!(
        &ok[3],
        StreamEvent::BlockDone(AssistantBlock::ToolUse { id, name, input })
            if id == "c1" && name == "bash" && input == &json!({"command": "ls"})
    ));
    assert!(matches!(
        &ok[4],
        StreamEvent::BlockDone(AssistantBlock::ToolUse { id, name, input })
            if id == "c2" && name == "read_file" && input == &json!({"path": "x"})
    ));
    assert!(matches!(
        &ok[5],
        StreamEvent::Terminal {
            outcome: AssistantOutcome::ToolUse,
            usage: Some(u),
            ..
        } if *u == Usage { input_tokens: 88, output_tokens: 17, ..Default::default() }
    ));
    assert_eq!(ok.len(), 6);
}

/// A gateway may attach usage to BOTH the `finish_reason` frame and the
/// trailing empty-choices frame (a GLM route sends two byte-identical copies).
/// The stream survives that and reports the last one, which is the frame the
/// `include_usage` contract calls final.
#[tokio::test]
async fn repeated_usage_keeps_the_last_report() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]}),
                json!({
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": {
                        "prompt_tokens": 17,
                        "completion_tokens": 120,
                        "prompt_tokens_details": {"cached_tokens": 5},
                        "cost": 4.617e-5,
                        "total_tokens": 137
                    }
                }),
                json!({
                    "choices": [],
                    "usage": {
                        "prompt_tokens": 17,
                        "completion_tokens": 126,
                        "prompt_tokens_details": {"cached_tokens": 5},
                        "cost": 4.617e-5,
                        "total_tokens": 143
                    }
                }),
            ],
            true,
        ),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(openai(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();

    assert_eq!(
        ok,
        vec![
            StreamEvent::TextDelta("hi".into()),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "hi".into() }),
            StreamEvent::Terminal {
                outcome: AssistantOutcome::EndTurn,
                usage: Some(Usage {
                    input_tokens: 12,
                    output_tokens: 126,
                    cache_read_input_tokens: 5,
                    cache_creation_input_tokens: 0,
                }),
                reasoning_removals: Default::default(),
            },
        ]
    );
}

/// The trailing `include_usage` frame lands on its own flush in the wild. A
/// body that is split across two HTTP chunks (finish_reason first, usage and
/// `[DONE]` second) must still report the authoritative usage: stopping at the
/// terminal frame would keep only what the first chunk happened to contain.
#[tokio::test]
async fn usage_flushed_after_finish_reason_is_not_lost() {
    let server = ChunkedSse::start(vec![
        format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        )
        .into_bytes(),
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [], "usage": {
                "prompt_tokens": 5,
                "completion_tokens": 1,
                "prompt_tokens_details": {"cached_tokens": 2},
            }}),
        )
        .into_bytes(),
    ]);
    let provider = Provider::OpenAiCompat {
        cred: Credential::bearer("test-key"),
        base: server.base().to_string(),
        output_cap_field: ChatOutputCapField::MaxTokens,
    };

    let events: Vec<StreamEvent> = collect(provider)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        events,
        vec![
            StreamEvent::TextDelta("hi".into()),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "hi".into() }),
            StreamEvent::Terminal {
                outcome: AssistantOutcome::EndTurn,
                usage: Some(Usage {
                    input_tokens: 3,
                    output_tokens: 1,
                    cache_read_input_tokens: 2,
                    cache_creation_input_tokens: 0,
                }),
                reasoning_removals: Default::default(),
            },
        ]
    );
}

/// `cached_tokens: null` is a report of "no hit", not bad data. The block is
/// auxiliary to the authoritative input/output counts, and a gateway that
/// zeroes it sends null rather than omitting it.
#[tokio::test]
async fn null_cached_tokens_counts_as_no_hit() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                json!({"choices": [], "usage": {
                    "prompt_tokens": 9,
                    "completion_tokens": 1,
                    "prompt_tokens_details": {"cached_tokens": null},
                }}),
            ],
            true,
        ),
    )
    .await;

    let events: Vec<StreamEvent> = collect(openai(&server))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Terminal { usage: Some(usage), .. })
            if *usage == Usage {
                input_tokens: 9,
                output_tokens: 1,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            }
    ));
}

/// reasoning_content deltas (deepseek-style; plain `reasoning` also accepted)
/// stream as ThinkingDelta and finalize into a Thinking block ahead of the text
/// block, signed with the field the text first came in.
#[tokio::test]
async fn reasoning_content_becomes_thinking_block() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"reasoning_content": "hmm, "}}]}),
                json!({"choices": [{"index": 0, "delta": {"reasoning": "two"}}]}),
                json!({"choices": [{"index": 0, "delta": {"content": "4"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(openai(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();
    assert!(matches!(&ok[0], StreamEvent::ThinkingDelta(t) if t == "hmm, "));
    assert!(matches!(&ok[1], StreamEvent::ThinkingDelta(t) if t == "two"));
    assert!(matches!(&ok[2], StreamEvent::TextDelta(t) if t == "4"));
    assert!(matches!(
        &ok[3],
        StreamEvent::BlockDone(AssistantBlock::Thinking { thinking, signature })
            if thinking == "hmm, two" && *signature == field_signature(ChatReasoningField::ReasoningContent)
    ));
    assert!(matches!(&ok[4], StreamEvent::BlockDone(AssistantBlock::Text { text }) if text == "4"));
    assert!(matches!(&ok[5], StreamEvent::Terminal { .. }));
    assert_eq!(ok.len(), 6);
}

/// Unknown delta keys are ignored, not fatal. Gateways attach metadata this
/// rail does not consume (`extra_content`), null legacy fields
/// (`function_call`) and their own extensions; failing on any of them made
/// those routes unusable.
#[tokio::test]
async fn unknown_delta_fields_are_ignored() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {
                    "content": "ok",
                    "extra_content": {"google": {"thought_signature": "sig"}},
                    "function_call": null,
                    "vendor_extension": {"nested": true},
                }}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert!(matches!(
        events.as_slice(),
        [
            Ok(StreamEvent::TextDelta(text)),
            Ok(StreamEvent::BlockDone(AssistantBlock::Text { text: block_text })),
            Ok(StreamEvent::Terminal {
                outcome: AssistantOutcome::EndTurn,
                ..
            })
        ] if text == "ok" && block_text == "ok"
    ));
}

/// The same leniency applies inside a tool call: Gemini's compat surface puts
/// thought signatures in `extra_content`, and other gateways add fields to
/// either level.
#[tokio::test]
async fn unknown_tool_call_fields_are_ignored() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0,
                    "id": "c1",
                    "type": "function",
                    "extra_content": {"google": {"thought_signature": "sig"}},
                    "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}", "vendor": 1},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            true,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert!(matches!(
        events.as_slice(),
        [
            Ok(StreamEvent::BlockDone(AssistantBlock::ToolUse { id, name, input })),
            Ok(StreamEvent::Terminal {
                outcome: AssistantOutcome::ToolUse,
                ..
            })
        ] if id == "c1" && name == "bash" && input == &json!({"command": "ls"})
    ));
}

/// `reasoning_text` is the third vendor spelling of the reasoning channel.
#[tokio::test]
async fn reasoning_text_alias_becomes_thinking_block() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"reasoning_text": "hmm"}}]}),
                json!({"choices": [{"index": 0, "delta": {"content": "4"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
    )
    .await;

    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::ThinkingDelta("hmm".into()),
            StreamEvent::TextDelta("4".into()),
            StreamEvent::BlockDone(AssistantBlock::Thinking {
                thinking: "hmm".into(),
                signature: field_signature(ChatReasoningField::ReasoningText),
            }),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "4".into() }),
            terminal(AssistantOutcome::EndTurn, None),
        ]
    );
}

/// Like pi, the first non-empty spelling in `reasoning_content`, `reasoning`,
/// `reasoning_text` order wins. An empty one is absent, and a second filled
/// one is the gateway mirroring itself, not a reason to fail the turn.
#[tokio::test]
async fn reasoning_aliases_take_the_first_non_empty_spelling() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {
                    "reasoning_content": "",
                    "reasoning": "a",
                    "reasoning_text": "x",
                }}]}),
                json!({"choices": [{"index": 0, "delta": {
                    "reasoning_content": "b",
                    "reasoning_text": "y",
                }}]}),
                json!({"choices": [{"index": 0, "delta": {"content": "4"}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
    )
    .await;

    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::ThinkingDelta("a".into()),
            StreamEvent::ThinkingDelta("b".into()),
            StreamEvent::TextDelta("4".into()),
            StreamEvent::BlockDone(AssistantBlock::Thinking {
                thinking: "ab".into(),
                signature: field_signature(ChatReasoningField::Reasoning),
            }),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "4".into() }),
            terminal(AssistantOutcome::EndTurn, None),
        ]
    );
}

fn field_signature(name: ChatReasoningField) -> String {
    ChatReasoningSignature::Field { name }.encode()
}

fn details(entries: Value, field: Option<ChatReasoningField>) -> ChatReasoningSignature {
    ChatReasoningSignature::Details {
        details: entries
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_object().unwrap().clone())
            .collect(),
        field,
    }
}

/// The one Thinking block a response streamed, its signature decoded so that
/// `reasoning_details` compare as JSON objects, not as serialized text.
fn streamed_reasoning(events: &[StreamEvent]) -> (String, Option<ChatReasoningSignature>) {
    let mut thinking = events.iter().filter_map(|event| match event {
        StreamEvent::BlockDone(AssistantBlock::Thinking {
            thinking,
            signature,
        }) => Some((thinking.clone(), ChatReasoningSignature::decode(signature))),
        _ => None,
    });
    let block = thinking.next().expect("a thinking block");
    assert!(thinking.next().is_none());
    block
}

/// Stream `chunks`, record what came back the way core does (with provenance
/// for the same model), then send that history to the same model again and
/// return the assistant message of the second request body.
async fn replayed_assistant(chunks: &[Value]) -> (Vec<StreamEvent>, Value) {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(chunks, true)).await;
    let provider = Arc::new(openai(&server));
    let mut events = Vec::new();
    let mut rx = provider.stream("test-model", "s", &[Message::user_text("hi")], &[]);
    while let Some(event) = rx.recv().await {
        events.push(event.unwrap());
    }
    let blocks: Vec<ContentBlock> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::BlockDone(block) => Some(block.clone().into_content_block()),
            _ => None,
        })
        .collect();
    let results: Vec<ContentBlock> = blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: "ok".into(),
                is_error: false,
            }),
            _ => None,
        })
        .collect();
    let mut history = vec![
        Message::user_text("hi"),
        Message::assistant_from_provider(blocks, provider.response_provenance("test-model")),
    ];
    if !results.is_empty() {
        history.push(Message::tool_results(results));
    }
    let mut rx = provider.stream("test-model", "s", &history, &[]);
    while let Some(event) = rx.recv().await {
        event.unwrap();
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .cloned()
        .expect("an assistant message");
    (events, assistant)
}

fn read_call() -> Value {
    tool_delta(tool_call("c1", "read_file"))
}

fn read_call_wire() -> Value {
    json!([{
        "id": "c1",
        "type": "function",
        "function": {"name": "read_file", "arguments": "{}"},
    }])
}

/// DeepSeek/GLM-shaped models refuse a tool-call turn whose own reasoning is
/// not sent back (plan 324). Each raw spelling goes back in the field it came
/// in, next to the call it led to.
#[tokio::test]
async fn raw_reasoning_replays_in_the_field_it_came_in() {
    for field in [
        ChatReasoningField::ReasoningContent,
        ChatReasoningField::Reasoning,
        ChatReasoningField::ReasoningText,
    ] {
        let name = field.wire_name();
        let (events, assistant) = replayed_assistant(&[
            json!({"choices": [{"index": 0, "delta": {name: "need a file"}}]}),
            read_call(),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        ])
        .await;
        assert_eq!(
            streamed_reasoning(&events),
            (
                "need a file".to_string(),
                Some(ChatReasoningSignature::Field { name: field })
            ),
            "{name}"
        );
        assert_eq!(
            assistant,
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": read_call_wire(),
                name: "need a file",
            }),
            "{name}"
        );
    }
}

/// OpenRouter streams the readable text in `reasoning` and the structured,
/// signed form in `reasoning_details`. The details are merged like pi does and
/// go back verbatim; the raw field is then not written, the details being the
/// structured form of the same reasoning.
#[tokio::test]
async fn reasoning_details_replay_instead_of_the_raw_field() {
    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {
            "reasoning": "Plan",
            "reasoning_details": [
                {"type": "reasoning.text", "text": "Plan", "format": "anthropic-claude-v1", "index": 0},
            ],
        }}]}),
        json!({"choices": [{"index": 0, "delta": {
            "reasoning": ".",
            "reasoning_details": [{"type": "reasoning.text", "text": ".", "index": 0}],
        }}]}),
        json!({"choices": [{"index": 0, "delta": {
            "reasoning_details": [{"type": "reasoning.text", "signature": "sig", "index": 0}],
        }}]}),
        json!({"choices": [{"index": 0, "delta": {"content": "ok"}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ])
    .await;
    let merged = json!([{
        "type": "reasoning.text",
        "text": "Plan.",
        "format": "anthropic-claude-v1",
        "index": 0,
        "signature": "sig",
    }]);
    assert_eq!(
        streamed_reasoning(&events),
        (
            "Plan.".to_string(),
            Some(details(merged.clone(), Some(ChatReasoningField::Reasoning)))
        )
    );
    assert_eq!(
        assistant,
        json!({"role": "assistant", "content": "ok", "reasoning_details": merged})
    );
}

/// Encrypted reasoning with nothing readable still leaves a Thinking block —
/// empty text, details signature — and still goes back: it is what lets the
/// upstream resume its chain of thought after the tool result.
#[tokio::test]
async fn encrypted_details_alone_still_replay() {
    let encrypted = json!({"type": "reasoning.encrypted", "id": "c1", "data": "blob"});
    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [encrypted.clone()]}}]}),
        read_call(),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ])
    .await;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, StreamEvent::ThinkingDelta(_))),
        "nothing readable streamed: {events:?}"
    );
    assert_eq!(
        streamed_reasoning(&events),
        (
            String::new(),
            Some(details(json!([encrypted.clone()]), None))
        )
    );
    assert_eq!(
        assistant,
        json!({
            "role": "assistant",
            "content": null,
            "tool_calls": read_call_wire(),
            "reasoning_details": [encrypted],
        })
    );
}

/// A gateway may close the stream with the whole message instead of a delta.
/// Its `reasoning_details` are finished entries: two adjacent text entries
/// without an index are two entries, not fragments of one. Nothing here
/// conflicts, so only the message path keeps them apart — as deltas they would
/// merge.
#[tokio::test]
async fn complete_message_details_keep_their_boundaries() {
    let entries = json!([
        {"type": "reasoning.text", "text": "first", "signature": "s1"},
        {"type": "reasoning.text", "text": "second"},
    ]);
    let (events, assistant) = replayed_assistant(&[json!({"choices": [{
        "index": 0,
        "message": {"role": "assistant", "content": "ok", "reasoning_details": entries.clone()},
        "finish_reason": "stop",
    }]})])
    .await;
    assert_eq!(
        streamed_reasoning(&events),
        (String::new(), Some(details(entries.clone(), None)))
    );
    assert_eq!(
        assistant,
        json!({"role": "assistant", "content": "ok", "reasoning_details": entries})
    );
}

/// Kimi's coding endpoint streams the full thinking in `reasoning_content` and,
/// separately, a summary and an encrypted blob in its own `reasoning_details`
/// dialect (`summary` / `encrypted`, no `reasoning.` prefix). Following
/// opencode's Kimi cases, both go back: the text in its field, the details with
/// only type and payload — the streaming `index` is not echoed.
#[tokio::test]
async fn kimi_details_replay_next_to_reasoning_content() {
    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {"reasoning_content": "Let me"}}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning_content": " think"}}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"index": 0, "type": "summary", "summary": "Plan"},
        ]}}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"index": 0, "type": "summary", "summary": " tools"},
        ]}}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"index": 1, "type": "encrypted", "encrypted": "opaque"},
        ]}}]}),
        read_call(),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ])
    .await;
    assert_eq!(
        streamed_reasoning(&events),
        (
            "Let me think".to_string(),
            Some(details(
                json!([
                    {"index": 0, "type": "summary", "summary": "Plan tools"},
                    {"index": 1, "type": "encrypted", "encrypted": "opaque"},
                ]),
                Some(ChatReasoningField::ReasoningContent),
            ))
        )
    );
    assert_eq!(
        assistant,
        json!({
            "role": "assistant",
            "content": null,
            "tool_calls": read_call_wire(),
            "reasoning_content": "Let me think",
            "reasoning_details": [
                {"type": "summary", "summary": "Plan tools"},
                {"type": "encrypted", "encrypted": "opaque"},
            ],
        })
    );
}

/// With no `reasoning_content` streamed, Kimi's summary is the reasoning: it is
/// shown, and it goes back as `reasoning_content` next to the details.
#[tokio::test]
async fn kimi_summary_stands_in_for_missing_reasoning_content() {
    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"index": 0, "type": "summary", "summary": "Plan"},
        ]}}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"index": 0, "type": "summary", "summary": " tools"},
            {"index": 1, "type": "encrypted", "encrypted": "opaque"},
        ]}}]}),
        json!({"choices": [{"index": 0, "delta": {"content": "Hello"}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ])
    .await;
    assert_eq!(streamed_reasoning(&events).0, "Plan tools");
    assert_eq!(
        assistant,
        json!({
            "role": "assistant",
            "content": "Hello",
            "reasoning_content": "Plan tools",
            "reasoning_details": [
                {"type": "summary", "summary": "Plan tools"},
                {"type": "encrypted", "encrypted": "opaque"},
            ],
        })
    );
}

/// Kimi expects `reasoning_content` on every replayed assistant message, so a
/// turn that streamed only an encrypted entry sends it empty, as opencode does.
#[tokio::test]
async fn kimi_encrypted_only_still_sends_reasoning_content() {
    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"index": 0, "type": "encrypted", "encrypted": "opaque"},
        ]}}]}),
        read_call(),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ])
    .await;
    assert_eq!(
        streamed_reasoning(&events),
        (
            String::new(),
            Some(details(
                json!([{"index": 0, "type": "encrypted", "encrypted": "opaque"}]),
                None
            ))
        )
    );
    assert_eq!(
        assistant,
        json!({
            "role": "assistant",
            "content": null,
            "tool_calls": read_call_wire(),
            "reasoning_content": "",
            "reasoning_details": [{"type": "encrypted", "encrypted": "opaque"}],
        })
    );
}

/// GitHub Copilot sends one `reasoning_opaque` per reasoning segment; like pi,
/// the last one goes back with the whole text, in the field the text came in.
/// An opaque value with no text goes back alone.
#[tokio::test]
async fn reasoning_opaque_replays_with_its_text() {
    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {"reasoning_text": "Read"}}]}),
        json!({"choices": [{"index": 0, "delta": {
            "reasoning_text": " it.",
            "reasoning_opaque": "op-1",
        }}]}),
        read_call(),
        json!({"choices": [{"index": 0, "delta": {"reasoning_opaque": "op-2"}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ])
    .await;
    assert_eq!(
        streamed_reasoning(&events),
        (
            "Read it.".to_string(),
            Some(ChatReasoningSignature::Opaque {
                field: Some(ChatReasoningField::ReasoningText),
                opaque: "op-2".into(),
            })
        )
    );
    assert_eq!(
        assistant,
        json!({
            "role": "assistant",
            "content": null,
            "tool_calls": read_call_wire(),
            "reasoning_text": "Read it.",
            "reasoning_opaque": "op-2",
        })
    );

    let (events, assistant) = replayed_assistant(&[
        json!({"choices": [{"index": 0, "delta": {
            "content": "Checking.",
            "reasoning_opaque": "op-only",
        }}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ])
    .await;
    assert_eq!(
        streamed_reasoning(&events),
        (
            String::new(),
            Some(ChatReasoningSignature::Opaque {
                field: None,
                opaque: "op-only".into(),
            })
        )
    );
    assert_eq!(
        assistant,
        json!({"role": "assistant", "content": "Checking.", "reasoning_opaque": "op-only"})
    );
}

/// The replay fields are known semantic fields now, so a wrong type is bad
/// data, not an unknown extension. Entries of a type this rail does not know
/// are skipped (pi does too): they only fail to replay.
#[tokio::test]
async fn replay_fields_are_type_checked() {
    for delta in [
        json!({"reasoning_details": "bad"}),
        json!({"reasoning_details": {"type": "reasoning.encrypted", "data": "x"}}),
        json!({"reasoning_opaque": 7}),
    ] {
        let server = MockServer::start().await;
        mount_sse(
            &server,
            sse_body(
                &[
                    json!({"choices": [{"index": 0, "delta": delta}]}),
                    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                ],
                true,
            ),
        )
        .await;
        let events = collect(openai(&server)).await;
        assert!(
            matches!(
                events.last(),
                Some(Err(error)) if error.kind() == &ProviderFailureKind::Protocol
            ),
            "{delta}: {events:?}"
        );
    }

    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {
                    "content": "ok",
                    "reasoning_details": [{"type": "reasoning.future", "data": "x"}],
                }}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
    )
    .await;
    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::TextDelta("ok".into()),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "ok".into() }),
            terminal(AssistantOutcome::EndTurn, None),
        ]
    );
}

/// `null` reads as absent inside a tool call too: gateways serialize the unset
/// `id`, `type`, `name` and `arguments` of a continuation delta, or a whole
/// `function`, as null (pi reads each of them through `?.`).
#[tokio::test]
async fn null_tool_call_fields_read_as_absent() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": "c1", "type": "function",
                    "function": {"name": "bash", "arguments": null},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": null, "type": null,
                    "function": {"name": null, "arguments": "{\"command\":\"ls\"}"},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": null, "type": null, "function": null,
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            true,
        ),
    )
    .await;

    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::BlockDone(AssistantBlock::ToolUse {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
            }),
            terminal(AssistantOutcome::ToolUse, None),
        ]
    );
}

/// Without a wire index, deltas join by call id and a new id starts a new
/// call, as in pi. A final `message` never carries an index at all, so the
/// same rule reads it.
#[tokio::test]
async fn tool_calls_without_an_index_join_by_id() {
    let streamed = vec![
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "id": "c1", "type": "function",
            "function": {"name": "bash", "arguments": "{\"comm"},
        }]}}]}),
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "id": "c1", "function": {"arguments": "and\":\"ls\"}"},
        }]}}]}),
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "id": "c2", "type": "function",
            "function": {"name": "read_file", "arguments": "{\"path\":\"x\"}"},
        }]}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ];
    let message = vec![json!({"choices": [{
        "index": 0,
        "message": {"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function",
             "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}},
            {"id": "c2", "type": "function",
             "function": {"name": "read_file", "arguments": "{\"path\":\"x\"}"}},
        ]},
        "finish_reason": "tool_calls",
    }]})];

    let server = MockServer::start().await;
    for wire in [streamed, message] {
        server.reset().await;
        mount_sse(&server, sse_body(&wire, true)).await;
        assert_eq!(
            ok_events(&server).await,
            vec![
                StreamEvent::BlockDone(AssistantBlock::ToolUse {
                    id: "c1".into(),
                    name: "bash".into(),
                    input: json!({"command": "ls"}),
                }),
                StreamEvent::BlockDone(AssistantBlock::ToolUse {
                    id: "c2".into(),
                    name: "read_file".into(),
                    input: json!({"path": "x"}),
                }),
                terminal(AssistantOutcome::ToolUse, None),
            ]
        );
    }
}

/// Core batches and runs tool calls in the order they arrive, so an indexed
/// call must keep its wire-index order even when a later delta lands first.
/// A read must not overtake a write because its chunk arrived earlier.
#[tokio::test]
async fn indexed_tool_calls_keep_wire_index_order() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 1, "id": "c2", "type": "function",
                    "function": {"name": "read_file", "arguments": "{\"path\":\"x\"}"},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": "c1", "type": "function",
                    "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            true,
        ),
    )
    .await;

    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::BlockDone(AssistantBlock::ToolUse {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
            }),
            StreamEvent::BlockDone(AssistantBlock::ToolUse {
                id: "c2".into(),
                name: "read_file".into(),
                input: json!({"path": "x"}),
            }),
            terminal(AssistantOutcome::ToolUse, None),
        ]
    );
}

/// A call first seen by id (no index) must absorb a later delta that adds its
/// index, rather than opening a second slot and failing the whole turn with a
/// duplicate id. pi looks up the id when the index misses.
#[tokio::test]
async fn tool_call_index_binds_to_a_known_id() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "id": "c1", "type": "function",
                    "function": {"name": "bash", "arguments": "{\"comm"},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": "c1",
                    "function": {"arguments": "and\":\"ls\"}"},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            true,
        ),
    )
    .await;

    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::BlockDone(AssistantBlock::ToolUse {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
            }),
            terminal(AssistantOutcome::ToolUse, None),
        ]
    );
}

fn tool_delta(call: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": {"tool_calls": [call]}}]})
}

fn tool_call(id: &str, name: &str) -> Value {
    json!({"id": id, "type": "function", "function": {"name": name, "arguments": "{}"}})
}

fn tool_use(id: &str, name: &str) -> StreamEvent {
    StreamEvent::BlockDone(AssistantBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input: json!({}),
    })
}

/// Indexed calls are sorted by wire index among themselves, and an index-less
/// call keeps its arrival position. So an index-less write that came first is
/// not overtaken by an indexed read, and one index-less call does not undo the
/// order of the indexed calls around it.
#[tokio::test]
async fn mixed_index_tool_calls_sort_indexed_calls_in_place() {
    let indexed = |index: u64, id: &str, name: &str| {
        let mut call = tool_call(id, name);
        call["index"] = json!(index);
        call
    };
    let finish = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]});
    let cases = [
        (
            vec![tool_call("w", "write_file"), indexed(0, "r", "read_file")],
            vec![tool_use("w", "write_file"), tool_use("r", "read_file")],
        ),
        (
            vec![
                indexed(1, "r", "read_file"),
                indexed(0, "w", "write_file"),
                tool_call("b", "bash"),
            ],
            vec![
                tool_use("w", "write_file"),
                tool_use("r", "read_file"),
                tool_use("b", "bash"),
            ],
        ),
        // The index-less call keeps its middle slot; index 0, though it arrived
        // last, takes the first slot ahead of it.
        (
            vec![
                indexed(1, "r1", "read_file"),
                tool_call("w", "write_file"),
                indexed(0, "r0", "read_file"),
            ],
            vec![
                tool_use("r0", "read_file"),
                tool_use("w", "write_file"),
                tool_use("r1", "read_file"),
            ],
        ),
    ];
    let server = MockServer::start().await;
    for (calls, mut expected) in cases {
        server.reset().await;
        let mut wire: Vec<Value> = calls.into_iter().map(tool_delta).collect();
        wire.push(finish.clone());
        mount_sse(&server, sse_body(&wire, true)).await;
        expected.push(terminal(AssistantOutcome::ToolUse, None));
        assert_eq!(ok_events(&server).await, expected);
    }
}

/// One call cannot move to a second wire index: that is two calls sharing an
/// id, and merging them would splice their arguments.
#[tokio::test]
async fn tool_call_index_cannot_change_for_a_known_id() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": "c1", "type": "function",
                    "function": {"name": "bash", "arguments": "{}"},
                }]}}]}),
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 1, "id": "c1", "function": {"arguments": ""},
                }]}}]}),
            ],
            false,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(
        error
            .to_string()
            .contains("tool call index changed from 0 to 1"),
        "{error}"
    );
}

/// A frame without a choice is skipped, as in pi: Azure opens with
/// content-filter results under `choices: []` and no usage, and bookkeeping
/// frames may carry no `choices` at all. A choice may omit its index or carry
/// only the terminal, and Moonshot reports usage on the choice. Structure of
/// the wrong type is still bad data.
#[tokio::test]
async fn frames_and_choices_without_semantic_structure_are_tolerated() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [], "prompt_filter_results": [
                    {"prompt_index": 0, "content_filter_results": {}}
                ]}),
                json!({"id": "chatcmpl-1", "object": "chat.completion.chunk"}),
                json!({"choices": null}),
                json!({"choices": [{"delta": {"content": "hi"}}]}),
                json!({"choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "usage": {"prompt_tokens": 5, "completion_tokens": 1},
                }]}),
            ],
            true,
        ),
    )
    .await;
    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::TextDelta("hi".into()),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "hi".into() }),
            terminal(
                AssistantOutcome::EndTurn,
                Some(Usage {
                    input_tokens: 5,
                    output_tokens: 1,
                    ..Default::default()
                }),
            ),
        ]
    );

    for (frame, message) in [
        (json!({"choices": {"index": 0}}), "choices was not an array"),
        (json!([1]), "frame was not a JSON object"),
        (
            json!({"choices": [{"index": 0, "delta": "hi"}]}),
            "choice delta was not an object",
        ),
    ] {
        server.reset().await;
        mount_sse(&server, sse_body(&[frame], false)).await;
        let events = collect(openai(&server)).await;
        assert_eq!(events.len(), 1, "{message}");
        let error = events.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
        assert!(error.to_string().contains(message), "{error}");
    }
}

/// An unknown finish reason names the value that arrived, like the Responses
/// rail's unknown-event error, and does not retry: it is a wire change.
#[tokio::test]
async fn unknown_finish_reason_names_the_value() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "thinking_done"}]}),
            ],
            true,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    let error = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(
        error.to_string().contains("thinking_done"),
        "unknown reason must be named: {error}"
    );
}

/// `end` is another spelling of stop (pi maps it too). `error` and
/// `network_error` are the upstream failing mid-generation; the shared
/// classifier, keyed on the native reason when there is one, keeps quota and
/// permanent errors fatal and maps an overflow native reason to compaction
/// instead of retrying it, and the usual no-replay-after-output gate still
/// applies.
#[tokio::test]
async fn finish_reason_end_and_upstream_errors() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[json!({"choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": "end"}]})],
            true,
        ),
    )
    .await;
    assert_eq!(
        ok_events(&server).await,
        vec![
            StreamEvent::TextDelta("hi".into()),
            StreamEvent::BlockDone(AssistantBlock::Text { text: "hi".into() }),
            terminal(AssistantOutcome::EndTurn, None),
        ]
    );

    for (choice, label, kind, retryable) in [
        (
            json!({"index": 0, "delta": {}, "finish_reason": "error",
                   "native_finish_reason": "MALFORMED_FUNCTION_CALL"}),
            "MALFORMED_FUNCTION_CALL",
            ProviderFailureKind::Protocol,
            true,
        ),
        (
            json!({"index": 0, "delta": {}, "finish_reason": "network_error"}),
            "stream error (network_error)",
            ProviderFailureKind::Protocol,
            true,
        ),
        (
            json!({"index": 0, "delta": {}, "finish_reason": "error",
                   "native_finish_reason": "insufficient_quota"}),
            "insufficient_quota",
            ProviderFailureKind::Protocol,
            false,
        ),
        (
            json!({"index": 0, "delta": {}, "finish_reason": "error",
                   "native_finish_reason": "model_context_window_exceeded"}),
            "context window exceeded",
            ProviderFailureKind::ContextOverflow,
            false,
        ),
        (
            json!({"index": 0, "delta": {}, "finish_reason": "error",
                   "native_finish_reason": "authentication_error"}),
            "stream error (authentication_error): finish_reason error",
            ProviderFailureKind::Protocol,
            false,
        ),
    ] {
        server.reset().await;
        mount_sse(&server, sse_body(&[json!({"choices": [choice]})], true)).await;
        let events = collect(openai(&server)).await;
        assert_eq!(events.len(), 1, "{label}");
        let error = events.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &kind, "{error}");
        assert_eq!(error.is_retryable(), retryable, "{error}");
        if kind == ProviderFailureKind::Protocol {
            assert!(!error.after_semantic_output(), "{error}");
        }
        assert!(error.to_string().contains(label), "{error}");
    }

    server.reset().await;
    mount_sse(
        &server,
        sse_body(
            &[json!({"choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": "error"}]})],
            true,
        ),
    )
    .await;
    let events = collect(openai(&server)).await;
    let error = events.last().unwrap().as_ref().unwrap_err();
    assert!(error.after_semantic_output(), "{error}");
}

/// The terminal reason is upstream-authored text too: a gateway that echoes the
/// request credential into it must not have it read back out in a retry note or
/// a rollout terminal. Both the known `error` path (via the shared classifier)
/// and the unknown-reason path (via `finish_label`) go through redaction.
#[tokio::test]
async fn finish_reason_never_carries_the_key_back() {
    let server = MockServer::start().await;
    for choice in [
        json!({"index": 0, "delta": {}, "finish_reason": "error",
               "native_finish_reason": "rejected Authorization: Bearer test-key"}),
        json!({"index": 0, "delta": {}, "finish_reason": "Bearer test-key"}),
    ] {
        server.reset().await;
        mount_sse(&server, sse_body(&[json!({"choices": [choice]})], true)).await;
        let events = collect(openai(&server)).await;
        let error = events.into_iter().next().unwrap().unwrap_err();
        let rendered = error.to_string();
        assert!(!rendered.contains("test-key"), "{rendered}");
        assert!(rendered.contains("[redacted]"), "{rendered}");
    }
}

/// z.ai's own terminal vocabulary: `model_context_window_exceeded` is the
/// Messages rail's typed context-window stop, with the output kept, and
/// `sensitive` is its safety interception. The context-window stop with
/// nothing written is the prompt alone filling the window: an overflow for
/// compaction, not a truncation to continue. Whitespace counts as written: it
/// already reached core, which replays streamed text, so it stays a truncation.
#[tokio::test]
async fn zai_finish_reasons_map_to_typed_outcomes() {
    let server = MockServer::start().await;
    let window = AssistantOutcome::OutputLimit(OutputLimitKind::ModelContextWindow);
    for (reason, content, outcome) in [
        ("model_context_window_exceeded", "hi", window.clone()),
        ("model_context_window_exceeded", "\n", window),
        ("sensitive", "hi", AssistantOutcome::Filtered),
    ] {
        server.reset().await;
        mount_sse(
            &server,
            sse_body(
                &[json!({"choices": [{"index": 0, "delta": {"content": content}, "finish_reason": reason}]})],
                true,
            ),
        )
        .await;
        assert_eq!(
            ok_events(&server).await,
            vec![
                StreamEvent::TextDelta(content.into()),
                StreamEvent::BlockDone(AssistantBlock::Text {
                    text: content.into()
                }),
                terminal(outcome, None),
            ],
            "{reason} {content:?}"
        );
    }

    server.reset().await;
    mount_sse(
        &server,
        sse_body(
            &[json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "model_context_window_exceeded"}]})],
            true,
        ),
    )
    .await;
    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert!(error.is_context_overflow(), "{error}");
}

/// An error frame's code/type is relay-authored like its message: it
/// classifies raw but is rendered only after redaction, wrapped or bare.
#[tokio::test]
async fn stream_error_label_never_carries_the_key_back() {
    let server = MockServer::start().await;
    for body in [
        format!(
            "data: {}\n\n",
            json!({"error": {"code": "key test-key rejected", "message": "denied"}})
        ),
        format!(
            "event: error\ndata: {}\n\n",
            json!({"type": "Bearer test-key", "message": "denied"})
        ),
    ] {
        server.reset().await;
        mount_sse(&server, body).await;
        let events = collect(openai(&server)).await;
        let error = events.into_iter().next().unwrap().unwrap_err();
        let rendered = error.to_string();
        assert!(!rendered.contains("test-key"), "{rendered}");
        assert!(rendered.contains("[redacted]"), "{rendered}");
    }
}

/// A bare error object under `event: error` is still an error frame, not a
/// choice-less frame to skip. Swallowing it would let a failed stream end as if
/// it had completed.
#[tokio::test]
async fn named_error_frame_without_a_wrapper_is_not_swallowed() {
    let server = MockServer::start().await;
    let error = json!({
        "message": "Upstream service temporarily unavailable",
        "type": "upstream_error",
    });
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
    assert!(error.to_string().contains("upstream_error"), "{error}");
    assert!(
        error
            .to_string()
            .contains("Upstream service temporarily unavailable"),
        "{error}"
    );
}

/// Cached prompt tokens ride INSIDE prompt_tokens on the OpenAI wire; the
/// adapter subtracts them out so input_tokens is the uncached remainder on
/// both rails and total() never double-counts.
#[tokio::test]
async fn cached_prompt_tokens_are_split_out_of_input() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": "stop"}]}),
                json!({"choices": [], "usage": {
                    "prompt_tokens": 1000,
                    "completion_tokens": 20,
                    "prompt_tokens_details": {"cached_tokens": 900},
                }}),
            ],
            true,
        ),
    )
    .await;

    let ok: Vec<StreamEvent> = collect(openai(&server))
        .await
        .into_iter()
        .map(|e| e.unwrap())
        .collect();
    let StreamEvent::Terminal {
        usage: Some(usage), ..
    } = ok.last().unwrap()
    else {
        panic!("expected Done with usage, got {:?}", ok.last());
    };
    assert_eq!(
        *usage,
        Usage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_input_tokens: 900,
            cache_creation_input_tokens: 0,
        }
    );
}

#[tokio::test]
async fn null_tool_calls_are_ignored_but_non_arrays_fail_closed() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "ok", "tool_calls": null}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
    )
    .await;
    let events = collect(openai(&server)).await;
    assert!(matches!(
        events.as_slice(),
        [
            Ok(StreamEvent::TextDelta(text)),
            Ok(StreamEvent::BlockDone(AssistantBlock::Text { text: block_text })),
            Ok(StreamEvent::Terminal {
                outcome: AssistantOutcome::EndTurn,
                ..
            })
        ] if text == "ok" && block_text == "ok"
    ));

    for invalid in [json!({"not": "an array"}), json!("not an array"), json!(42)] {
        server.reset().await;
        mount_sse(
            &server,
            sse_body(
                &[json!({
                    "choices": [{"index": 0, "delta": {"tool_calls": invalid}}]
                })],
                false,
            ),
        )
        .await;
        let events = collect(openai(&server)).await;
        assert_eq!(events.len(), 1);
        let error = events.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
        assert!(error.to_string().contains("tool_calls was not an array"));
    }
}
/// Non-empty malformed tool arguments fail closed before a ToolUse or Done is emitted.
#[tokio::test]
async fn empty_tool_identity_must_eventually_fill_and_nonempty_values_cannot_change() {
    let cases = vec![
        vec![
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": 0, "id": "", "function": {"name": "", "arguments": "{}"}}
            ]}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        ],
        vec![
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{}"}}
            ]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": 0, "id": "c2"}
            ]}}]}),
        ],
        vec![
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{}"}}
            ]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                {"index": 0, "function": {"name": "sh"}}
            ]}}]}),
        ],
    ];
    let server = MockServer::start().await;
    for (index, wire) in cases.into_iter().enumerate() {
        mount_sse(&server, sse_body(&wire, true)).await;
        let events = collect(openai(&server)).await;
        assert_eq!(events.len(), 1, "case {index}");
        let error = events.into_iter().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol, "case {index}");
        assert!(!error.after_semantic_output(), "case {index}");
        server.reset().await;
    }
}

/// Arguments are a string the model wrote; an unreadable one is its mistake to
/// fix, so the stream completes with a call the turn can answer instead of
/// dying on it. Repair handles the shapes it can read unambiguously — this one
/// it cannot.
#[tokio::test]
async fn malformed_arguments_come_back_as_an_invalid_call() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{oops"}}
                ]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            true,
        ),
    )
    .await;

    let events: Vec<StreamEvent> = collect(openai(&server))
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
        ("c1", "bash", "{oops")
    );
    assert!(error.contains("column"), "{error}");
}

/// The mistake models actually make, and the one that cost a whole turn before:
/// a value left unquoted. It is repaired into the call the model meant.
#[tokio::test]
async fn repairable_arguments_still_reach_the_tool() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"tool_calls": [
                    {"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{\"command\": \"ls\", \"description\": 看一眼}"}}
                ]}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            ],
            true,
        ),
    )
    .await;

    let events: Vec<StreamEvent> = collect(openai(&server))
        .await
        .into_iter()
        .map(|event| event.unwrap())
        .collect();
    assert!(matches!(
        &events[0],
        StreamEvent::BlockDone(AssistantBlock::ToolUse { id, name, input })
            if id == "c1" && name == "bash"
                && input == &json!({"command": "ls", "description": "看一眼"})
    ));
}

#[tokio::test]
async fn http_overflow_maps_to_overflow_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"error":{"message":"This model's maximum context length is 128000 tokens","code":"context_length_exceeded"}}"#,
        ))
        .mount(&server)
        .await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::ContextOverflow);
}

/// A stream that dies before finish_reason/[DONE] yields an error event, not
/// a fabricated Done — the agent retries on it.
#[tokio::test]
async fn stream_dying_mid_flight_is_an_error() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[json!({"choices": [{"index": 0, "delta": {"content": "par"}}]})],
            false,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0].as_ref().unwrap(),
        StreamEvent::TextDelta(t) if t == "par"
    ));
    let error = events.into_iter().nth(1).unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
    assert!(error.to_string().contains("ended before finish_reason"));
}

#[tokio::test]
async fn finish_reason_succeeds_without_done_sentinel() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[
                json!({"choices": [{"index": 0, "delta": {"content": "ok"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            false,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert!(matches!(
        events.last().unwrap().as_ref().unwrap(),
        StreamEvent::Terminal {
            outcome: AssistantOutcome::EndTurn,
            ..
        }
    ));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Ok(StreamEvent::Terminal { .. }) | Err(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn done_without_finish_reason_is_not_completion() {
    let server = MockServer::start().await;
    mount_sse(&server, sse_body(&[], true)).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
}

#[tokio::test]
async fn semantic_frame_after_done_fails_closed() {
    let server = MockServer::start().await;
    let finish = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    mount_sse(&server, format!("data: [DONE]\n\ndata: {finish}\n\n")).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(!error.after_semantic_output());
}

#[tokio::test]
async fn finish_reason_is_low_latency_but_later_complete_semantic_frames_fail_closed() {
    let finish = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    let server = MockServer::start().await;

    let mut partial_tail = sse_body(std::slice::from_ref(&finish), false);
    partial_tail.push_str("data: [DO");
    mount_sse(&server, partial_tail).await;
    let events = collect(openai(&server)).await;
    assert!(matches!(
        events.as_slice(),
        [Ok(StreamEvent::Terminal {
            outcome: AssistantOutcome::EndTurn,
            ..
        })]
    ));

    // OpenRouter repeats the terminal on a trailing frame (pi keeps a test for
    // it): the same reason again is not new data and the stream completes.
    server.reset().await;
    mount_sse(&server, sse_body(&[finish.clone(), finish.clone()], false)).await;
    assert_eq!(
        ok_events(&server).await,
        vec![terminal(AssistantOutcome::EndTurn, None)]
    );

    // A different reason, or content, after the terminal contradicts the
    // outcome already in hand.
    for late in [
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]}),
        json!({"choices": [{"index": 0, "delta": {"content": "more"}}]}),
    ] {
        server.reset().await;
        mount_sse(&server, sse_body(&[finish.clone(), late], false)).await;
        let events = collect(openai(&server)).await;
        let error = events.last().unwrap().as_ref().unwrap_err();
        assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
        assert!(!error.is_retryable());
    }

    server.reset().await;
    mount_bytes(&server, b"data: \xff\n\n".to_vec()).await;
    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn malformed_sse_json_is_a_terminal_protocol_error() {
    let server = MockServer::start().await;
    mount_sse(&server, "data: {oops\n\n".into()).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn http_status_and_retry_after_remain_typed() {
    let limited = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "120")
                .set_body_string("slow down"),
        )
        .mount(&limited)
        .await;
    let events = collect(openai(&limited)).await;
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Http { status: 429 });
    assert!(error.is_retryable());
    assert_eq!(
        error.retry_after(),
        Some(std::time::Duration::from_secs(60))
    );

    let bad_request = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad request"))
        .mount(&bad_request)
        .await;
    let events = collect(openai(&bad_request)).await;
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Http { status: 400 });
    assert!(!error.is_retryable());
    assert_eq!(error.retry_after(), None);
}

/// One HTTP error response, and the single failure the chat rail makes of it.
async fn http_failure(response: ResponseTemplate) -> ProviderFailure {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(response)
        .mount(&server)
        .await;
    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    events.into_iter().next().unwrap().unwrap_err()
}

/// Overflow, throttle and exhausted quota are three different answers, and the
/// server's own retry headers outrank the status allowlist.
#[tokio::test]
async fn http_errors_tell_overflow_throttle_and_quota_apart() {
    let quota = r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","code":"insufficient_quota"}}"#;
    let cases = [
        // A wording the pre-table substrings missed: this was a plain 400.
        ResponseTemplate::new(400).set_body_string(
            "The input (300000 tokens) is longer than the model's context length (262144 tokens).",
        ),
        // Waiting cannot refill a quota, so the Retry-After goes with the retry.
        ResponseTemplate::new(429)
            .insert_header("Retry-After", "30")
            .set_body_string(quota),
        // Matches the overflow table's `too many tokens`; the 429 says throttle.
        ResponseTemplate::new(429)
            .set_body_string("Too many tokens, please wait before trying again."),
        // A free-tier throttle that links to `/account/billing`: the link is
        // not a quota report, so the 429 stays retryable.
        ResponseTemplate::new(429).set_body_string(
            "Rate limit reached for gpt-4o. \
             Visit https://platform.openai.com/account/billing for limits.",
        ),
        // 5xx is the server's fault even when the body mentions the window.
        ResponseTemplate::new(503)
            .set_body_string(r#"{"error":{"code":"context_length_exceeded"}}"#),
        ResponseTemplate::new(429)
            .insert_header("x-should-retry", "false")
            .insert_header("Retry-After", "5")
            .set_body_string("slow down"),
        ResponseTemplate::new(409)
            .insert_header("x-should-retry", "true")
            .insert_header("Retry-After", "5")
            .set_body_string("conflict"),
        // An explicit "retry" does not buy a quota back either.
        ResponseTemplate::new(429)
            .insert_header("x-should-retry", "true")
            .set_body_string(quota),
        ResponseTemplate::new(503)
            .insert_header("retry-after-ms", "1500")
            .insert_header("Retry-After", "20")
            .set_body_string("overloaded"),
    ];
    let mut verdicts = Vec::new();
    for response in cases {
        let error = http_failure(response).await;
        verdicts.push((
            error.kind().clone(),
            error.is_retryable(),
            error.retry_after(),
        ));
    }
    let http = |status| ProviderFailureKind::Http { status };
    assert_eq!(
        verdicts,
        vec![
            (ProviderFailureKind::ContextOverflow, false, None),
            (http(429), false, None),
            (http(429), true, None),
            (http(429), true, None),
            (http(503), true, None),
            (http(429), false, None),
            (http(409), true, Some(Duration::from_secs(5))),
            (http(429), false, None),
            (http(503), true, Some(Duration::from_millis(1500))),
        ]
    );
}

/// The real gateway frame: a proxy relays a transient upstream error as a
/// named `event: error` frame. It must surface the true `type` and be retryable,
/// not degrade into the misleading "unknown SSE event name".
#[tokio::test]
async fn named_error_event_surfaces_upstream_error_and_is_retryable() {
    let server = MockServer::start().await;
    let delta = json!({"choices": [{"index": 0, "delta": {"content": "par"}}]});
    let error = json!({"error": {
        "message": "Upstream service temporarily unavailable",
        "type": "upstream_error",
    }});
    mount_sse(
        &server,
        format!("data: {delta}\n\nevent: error\ndata: {error}\n\n"),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0].as_ref().unwrap(),
        StreamEvent::TextDelta(t) if t == "par"
    ));
    let error = events.into_iter().nth(1).unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
    assert!(error.to_string().contains("upstream_error"));
    assert!(!error.to_string().contains("unknown SSE event name"));
}

/// The relay's own sentence reaches the reader. Without it every transient
/// upstream failure renders as a bare `stream error (server_error)`, which says
/// the class but not the cause — the note the user is left staring at.
#[tokio::test]
async fn named_error_event_carries_the_relayed_message() {
    let server = MockServer::start().await;
    let error = json!({"error": {
        "message": "Upstream service temporarily unavailable",
        "type": "server_error",
    }});
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert!(error.is_retryable());
    assert_eq!(
        error.to_string(),
        "provider stream interrupted: openai-compat stream error (server_error): \
         Upstream service temporarily unavailable"
    );
}

/// A relay that echoes the request's credential into its error message must not
/// have it read back out in a note. Same rule as the HTTP error body — the SSE
/// frame is no more trustworthy than the body is.
#[tokio::test]
async fn a_relayed_message_never_carries_the_key_back() {
    let server = MockServer::start().await;
    let error = json!({"error": {
        // The key this fixture actually sends (`openai()` above).
        "message": "rejected Authorization: Bearer test-key",
        "type": "server_error",
    }});
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    let error = events.into_iter().next().unwrap().unwrap_err();
    let rendered = error.to_string();
    assert!(!rendered.contains("test-key"), "{rendered}");
    assert!(rendered.contains("[redacted]"), "{rendered}");
}

/// A frame with no usable message still names the class rather than trailing an
/// empty colon.
#[tokio::test]
async fn named_error_event_without_a_message_stays_bare() {
    let server = MockServer::start().await;
    let error = json!({"error": {"message": "   ", "type": "server_error"}});
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(
        error.to_string(),
        "provider stream interrupted: openai-compat stream error (server_error)"
    );
}

/// A named error frame whose type is a client-side/permanent class stays fatal.
#[tokio::test]
async fn named_error_event_with_fatal_type_stays_fatal() {
    let server = MockServer::start().await;
    let error = json!({"error": {"message": "bad", "type": "invalid_request_error"}});
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("invalid_request_error"));
}

/// A relay that files an exhausted quota under a transient type is still out of
/// quota: the stream path reads the same quota wording the HTTP path does.
#[tokio::test]
async fn named_error_event_with_quota_message_is_fatal_whatever_its_type() {
    let server = MockServer::start().await;
    let error = json!({"error": {
        "message": "You exceeded your current quota, please check your plan and billing details.",
        "type": "server_error",
    }});
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(
        (error.kind().clone(), error.is_retryable()),
        (ProviderFailureKind::Protocol, false)
    );
}

/// Overflow still wins first, even when wrapped in a named error frame.
#[tokio::test]
async fn named_error_event_with_overflow_message_maps_to_overflow() {
    let server = MockServer::start().await;
    let error = json!({"error": {
        "message": "This model's maximum context length is 128000 tokens",
        "type": "invalid_request_error",
    }});
    mount_sse(&server, format!("event: error\ndata: {error}\n\n")).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::ContextOverflow);
}

/// The unnamed `data:{"error":...}` body classifies identically to the named
/// frame — one shared surfacing/retry path.
#[tokio::test]
async fn unnamed_error_body_uses_same_classification() {
    let server = MockServer::start().await;
    mount_sse(
        &server,
        sse_body(
            &[json!({"error": {"type": "upstream_error", "message": "temporarily unavailable"}})],
            false,
        ),
    )
    .await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(error.is_retryable());
    assert!(error.to_string().contains("upstream_error"));
}

/// Any named event other than `error` is still rejected — the narrow gate holds.
#[tokio::test]
async fn unknown_non_error_named_event_still_fails_closed() {
    let server = MockServer::start().await;
    mount_sse(&server, "event: something\ndata: {}\n\n".into()).await;

    let events = collect(openai(&server)).await;
    assert_eq!(events.len(), 1);
    let error = events.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error.kind(), &ProviderFailureKind::Protocol);
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("unknown SSE event name"));
}

/// The chat rail carries the session id in the same body field as Responses.
/// Both halves are measured: the field is accepted (against a control row that
/// sent nothing and also succeeded), and caching works on this rail — an
/// identical 3,076-token prompt reported `cached_tokens: 2816` on its third
/// send. The test asserts only the wire shape; hit rates belong to the
/// endpoint, not to us.
#[tokio::test]
async fn chat_carries_the_session_id_as_prompt_cache_key() {
    for (cache_key, expected) in [
        (Some("sess-7"), Some(json!("sess-7"))),
        (Some(""), None),
        (None, None),
    ] {
        let server = MockServer::start().await;
        mount_sse(&server, sse_body(&[], /*done*/ true)).await;
        let provider = Arc::new(openai(&server));
        let attempt = provider.attempt_identity("chat", 1, "test-model");
        let mut rx = provider.stream_attempt(
            &attempt,
            Reasoning::new(None, kloop_provider::ThinkingMode::Unset),
            /*max_output_tokens*/ 4_096,
            cache_key,
            "s",
            &[Message::user_text("hi")],
            &[],
        );
        while rx.recv().await.is_some() {}
        let requests = server.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body.get("prompt_cache_key").cloned(),
            expected,
            "cache_key {cache_key:?}"
        );
    }
}

/// The chat rail spells the knob `reasoning_effort` (a bare string, not the
/// nested object the other two rails use). It is absent unless the session set
/// an effort, because a non-reasoning model rejects the field.
#[tokio::test]
async fn effort_maps_to_reasoning_effort_field() {
    for (effort, expected) in [
        (None, None),
        (Some(ReasoningEffort::None), Some(json!("none"))),
    ] {
        let server = MockServer::start().await;
        mount_sse(&server, sse_body(&[], /*done*/ true)).await;
        let provider = Arc::new(openai(&server));
        let attempt = provider.attempt_identity("chat", 1, "test-model");
        let mut rx = provider.stream_attempt(
            &attempt,
            Reasoning::new(effort, kloop_provider::ThinkingMode::Unset),
            /*max_output_tokens*/ 4_096,
            None,
            "s",
            &[Message::user_text("hi")],
            &[],
        );
        while rx.recv().await.is_some() {}
        let requests = server.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body.get("reasoning_effort").cloned(),
            expected,
            "{effort:?}"
        );
    }
}
