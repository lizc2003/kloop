//! The sampling layer: one model request with bounded retry + backoff
//! ([`sample_with_retry`]), and the single stream-draining call underneath it
//! ([`sample_once`]). Split from the agent loop (`super`) so `turn_rounds` reads
//! as pure orchestration — it calls `sample_with_retry` and matches on
//! [`Sampled`]; the backoff, overflow/cancel classification, and stream
//! consumption all stay local here.

use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use tokio_util::sync::CancellationToken;

use super::Ui;
use crate::config::Config;
use crate::config::EffectiveWorkspace;
use crate::event::Delta;
use crate::event::Event;
use crate::event::Item;
use crate::event::ItemStatus;
use crate::provider_route::FrozenProviderAttempt;
use kloop_protocol::AssistantBlock;
use kloop_protocol::AssistantOutcome;
use kloop_protocol::ContentBlock;
use kloop_protocol::Message;
use kloop_protocol::ReasoningRemovals;
use kloop_protocol::StreamEvent;
use kloop_protocol::ToolDef;
use kloop_protocol::Usage;
use kloop_provider::Provider;
use kloop_provider::ProviderFailure;

pub(super) struct SampleOk {
    pub(super) blocks: Vec<ContentBlock>,
    pub(super) usage: Option<Usage>,
    pub(super) outcome: AssistantOutcome,
    pub(super) reasoning_removals: ReasoningRemovals,
    /// Tool calls whose arguments the model did not write as valid JSON, as
    /// (id, what to tell the model). They are ordinary `tool_use` blocks in
    /// `blocks` — the wire has no other legal shape — so the round has to be
    /// told separately not to run them.
    pub(super) invalid_tool_inputs: Vec<(String, String)>,
}

pub(super) enum Sampled {
    Ok(SampleOk),
    Overflow,
    Cancelled {
        partial: Vec<ContentBlock>,
        /// 取消前未收到任何 token、推理增量或完成块，才可撤回整个回合。
        /// partial 为空也可能已经显示了不可回放的推理增量，或收到尚未派发的工具调用。
        produced_nothing: bool,
    },
    /// A retryable failure exhausted the primary model's attempt budget and may
    /// proceed to the configured fallback model.
    Failed(ProviderFailure),
    /// A non-retryable failure ends the turn without replay or model fallback.
    Terminal(ProviderFailure),
    Partial {
        error: ProviderFailure,
        blocks: Vec<ContentBlock>,
    },
}

enum SampleError {
    Cancelled {
        partial: Vec<ContentBlock>,
        produced_nothing: bool,
    },
    Overflow,
    Provider(ProviderFailure),
    /// Retrying or falling back after semantic content would replay output.
    AfterOutput {
        error: ProviderFailure,
        partial: Vec<ContentBlock>,
    },
}

/// 普通采样请求的总尝试次数，包含首次。
const MAX_ATTEMPTS: u32 = 10;

/// 第 `attempt` 次失败后的等待（从 0 计数）：指数退避加 0–249ms 抖动，
/// 单次最多 60 秒；优先采用 provider 已限幅的 Retry-After。
pub(crate) fn retry_delay(attempt: u32, error: &ProviderFailure) -> Duration {
    let jitter = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()) % 250)
        .unwrap_or(0);
    let base_delay = Duration::from_millis(250).saturating_mul(2_u32.saturating_pow(attempt));
    let local_delay = (base_delay + Duration::from_millis(jitter)).min(Duration::from_secs(60));
    error.retry_after().unwrap_or(local_delay)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn sample_with_retry(
    cfg: &Arc<Config>,
    provider_attempt: &FrozenProviderAttempt,
    mut projected: Vec<Message>,
    injected: Option<&str>,
    tools: &[ToolDef],
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    stream_text: bool,
    workspace: &EffectiveWorkspace,
    item_seq: &mut u64,
    on_response: impl FnOnce() + Send,
) -> Sampled {
    // `projected` is the request view, reduced once by the caller: every retry
    // below sends these exact bytes. The caller hands over ownership so the
    // synthetic first message can be inserted with a pointer move instead of
    // copying the whole history a second time.
    //
    // Project instructions, the (depth-0) skills catalog, and the deferred-tools
    // notice ride every request as a synthetic first user message. Never
    // recorded: resume rereads fresh files, and compaction cannot swallow it.
    if let Some(context) = injected {
        projected.insert(0, Message::user_text(context));
    }
    let messages = projected.as_slice();
    let mut on_response = Some(on_response);
    for attempt in 0..MAX_ATTEMPTS {
        if cancel.is_cancelled() {
            return Sampled::Cancelled {
                partial: Vec::new(),
                produced_nothing: true,
            };
        }
        // Reborrow: a retry within this turn keeps counting up from the same
        // sequence, so a message that only lands on the second attempt still
        // gets a fresh id.
        match sample_once(
            cfg,
            provider_attempt,
            messages,
            tools,
            ui,
            cancel,
            stream_text,
            workspace,
            &mut *item_seq,
            &mut on_response,
        )
        .await
        {
            Ok(ok) => return Sampled::Ok(ok),
            Err(SampleError::Cancelled {
                partial,
                produced_nothing,
            }) => {
                return Sampled::Cancelled {
                    partial,
                    produced_nothing,
                };
            }
            // Retrying an oversized request verbatim can never succeed; hand
            // it straight to the reactive compaction path.
            Err(SampleError::Overflow) => return Sampled::Overflow,
            Err(SampleError::AfterOutput { error, partial }) => {
                return Sampled::Partial {
                    error,
                    blocks: partial,
                };
            }
            Err(SampleError::Provider(error)) => {
                if !error.is_retryable() {
                    return Sampled::Terminal(error);
                }
                if attempt + 1 == MAX_ATTEMPTS {
                    return Sampled::Failed(error);
                }
                let delay = retry_delay(attempt, &error);
                ui.emit(&Event::Note(format!(
                    "sampling failed (attempt {}/{MAX_ATTEMPTS}), retrying in {delay:?}: {error}",
                    attempt + 1
                )));
                tokio::select! {
                    // Waiting out a backoff means the attempt before it failed
                    // without semantic output — an attempt that had produced
                    // any would have come back `AfterOutput`, which never
                    // retries. So nothing has reached the conversation and the
                    // turn is still takeable-back.
                    _ = cancel.cancelled() => return Sampled::Cancelled {
                        partial: Vec::new(),
                        produced_nothing: true,
                    },
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
    unreachable!("retry loop always returns")
}

#[allow(clippy::too_many_arguments)]
async fn sample_once(
    cfg: &Arc<Config>,
    provider_attempt: &FrozenProviderAttempt,
    messages: &[Message],
    tools: &[ToolDef],
    ui: &Arc<dyn Ui>,
    cancel: &CancellationToken,
    stream_text: bool,
    workspace: &EffectiveWorkspace,
    item_seq: &mut u64,
    on_response: &mut Option<impl FnOnce() + Send>,
) -> Result<SampleOk, SampleError> {
    let system = &workspace.system;
    let mut rx = provider_attempt.provider().stream_attempt(
        provider_attempt.identity(),
        provider_attempt.reasoning(),
        provider_attempt.max_output_tokens(),
        cfg.cache_key(),
        system,
        messages,
        tools,
    );
    let mut blocks: Vec<AssistantBlock> = Vec::new();
    // Open assistant/reasoning items, one of each at a time: a delta opens the
    // item (front-ends see `ItemStarted`), later deltas stream into it, and its
    // `BlockDone` finalizes it. A sub-agent (`stream_text` false) emits no
    // message items — its text is internal. `item_seq` is owned by the turn
    // (threaded from `turn_rounds`), so ids are turn-unique, not per-round. See
    // [`crate::event`].
    let mut text_item: Option<String> = None;
    let mut think_item: Option<String> = None;
    let mut text_accum = String::new();
    let mut think_accum = String::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                finish_open_items(
                    ui,
                    &mut text_item,
                    &mut think_item,
                    &text_accum,
                    &think_accum,
                    ItemStatus::Failed,
                );
                // 消费 blocks 前同时检查完成块和两类增量。只有三者全空才可撤回整个回合；
                // 已显示但尚未完成的推理不能回放，partial 为空不能据此认定没有输出。
                let produced_nothing =
                    blocks.is_empty() && text_accum.is_empty() && think_accum.is_empty();
                return Err(SampleError::Cancelled {
                    partial: replayable_partial(blocks, &text_accum, provider_attempt.provider()),
                    produced_nothing,
                });
            },
            event = async {
                let event = rx.recv().await;
                // 先确认输入，再投影这份请求的任何模型输出。
                let responded = match &event {
                    Some(Ok(StreamEvent::TextDelta(text) | StreamEvent::ThinkingDelta(text))) => {
                        !text.is_empty()
                    }
                    Some(Ok(StreamEvent::BlockDone(_) | StreamEvent::Terminal { .. })) => true,
                    Some(Err(_)) | None => false,
                };
                if responded && let Some(accept) = on_response.take() {
                    accept();
                }
                event
            } => match event {
                None => unreachable!(
                    "ProviderStream materializes premature producer close as a typed failure"
                ),
                Some(Err(error)) => {
                    finish_open_items(
                        ui,
                        &mut text_item,
                        &mut think_item,
                        &text_accum,
                        &think_accum,
                        ItemStatus::Failed,
                    );
                    // 已完成的工具调用虽不进 partial，也代表调用方已看到行动决定，不能重采样。
                    // 不可回放的推理没有留下历史；若也没有工具决定，重试不会重复已记录的输出。
                    let decided_to_act = blocks
                        .iter()
                        .any(|block| matches!(block, AssistantBlock::ToolUse { .. }));
                    let partial = if error.after_semantic_output() {
                        replayable_partial(blocks, &text_accum, provider_attempt.provider())
                    } else {
                        Vec::new()
                    };
                    return Err(if !partial.is_empty() || decided_to_act {
                        SampleError::AfterOutput { error, partial }
                    } else if error.is_context_overflow() {
                        SampleError::Overflow
                    } else {
                        // Semantic output happened, but only as reasoning that
                        // cannot be replayed — the half-streamed thinking was
                        // already sealed Failed and nothing reached history. The
                        // one reason `AfterOutput` exists is that re-requesting
                        // would repeat output the caller already has; with
                        // nothing carried forward there is nothing to repeat. So
                        // this is an ordinary retryable failure, and skipping the
                        // retry loop here is what used to end the whole turn on a
                        // transient `server_error`.
                        SampleError::Provider(error)
                    });
                }
                Some(Ok(StreamEvent::TextDelta(t))) => {
                    text_accum.push_str(&t);
                    if stream_text && !t.is_empty() {
                        let id = open_item(&mut text_item, item_seq, "msg", ui, || {
                            Item::AssistantMessage {
                                text: String::new(),
                                status: ItemStatus::InProgress,
                            }
                        });
                        ui.emit(&Event::ItemDelta { id, delta: Delta::Text(t) });
                    }
                }
                Some(Ok(StreamEvent::ThinkingDelta(t))) => {
                    think_accum.push_str(&t);
                    if stream_text && !t.is_empty() {
                        let id = open_item(&mut think_item, item_seq, "reasoning", ui, || {
                            Item::Reasoning {
                                text: String::new(),
                                status: ItemStatus::InProgress,
                            }
                        });
                        ui.emit(&Event::ItemDelta { id, delta: Delta::Reasoning(t) });
                    }
                }
                Some(Ok(StreamEvent::BlockDone(block))) => {
                    if stream_text {
                        match &block {
                            AssistantBlock::Text { text } => {
                                let id = open_item(&mut text_item, item_seq, "msg", ui, || {
                                    Item::AssistantMessage {
                                        text: String::new(),
                                        status: ItemStatus::InProgress,
                                    }
                                });
                                let _ = text_item.take();
                                ui.emit(&Event::ItemCompleted {
                                    id,
                                    item: Item::AssistantMessage {
                                        text: text.clone(),
                                        status: ItemStatus::Completed,
                                    },
                                });
                            }
                            AssistantBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                                let id = open_item(
                                    &mut think_item,
                                    item_seq,
                                    "reasoning",
                                    ui,
                                    || Item::Reasoning {
                                        text: String::new(),
                                        status: ItemStatus::InProgress,
                                    },
                                );
                                let _ = think_item.take();
                                ui.emit(&Event::ItemCompleted {
                                    id,
                                    item: Item::Reasoning {
                                        text: thinking.clone(),
                                        status: ItemStatus::Completed,
                                    },
                                });
                            }
                            AssistantBlock::Thinking { .. }
                            | AssistantBlock::RedactedThinking { .. }
                            | AssistantBlock::ToolUse { .. }
                            | AssistantBlock::InvalidToolUse { .. } => {}
                        }
                    }
                    match &block {
                        AssistantBlock::Text { .. } => text_accum.clear(),
                        AssistantBlock::Thinking { .. } => think_accum.clear(),
                        AssistantBlock::RedactedThinking { .. }
                        | AssistantBlock::ToolUse { .. }
                        | AssistantBlock::InvalidToolUse { .. } => {}
                    }
                    blocks.push(block);
                }
                Some(Ok(StreamEvent::Terminal { outcome, usage, reasoning_removals })) => {
                    if text_item.is_some()
                        || think_item.is_some()
                        || !text_accum.is_empty()
                        || !think_accum.is_empty()
                    {
                        finish_open_items(
                            ui,
                            &mut text_item,
                            &mut think_item,
                            &text_accum,
                            &think_accum,
                            ItemStatus::Failed,
                        );
                        return Err(SampleError::AfterOutput {
                            error: ProviderFailure::protocol(
                                "provider terminal arrived before display output closed",
                            )
                            .with_semantic_output(true),
                            partial: replayable_partial(blocks, &text_accum, provider_attempt.provider()),
                        });
                    }
                    let mut invalid_tool_inputs = Vec::new();
                    let blocks = blocks
                        .into_iter()
                        .map(|block| {
                            if let Some((id, name, raw, error)) = block.invalid_tool_use() {
                                invalid_tool_inputs
                                    .push((id.to_string(), invalid_input_message(name, raw, error)));
                            }
                            block.into_content_block()
                        })
                        .collect();
                    return Ok(SampleOk {
                        blocks,
                        usage,
                        outcome,
                        reasoning_removals,
                        invalid_tool_inputs,
                    });
                }
            }
        }
    }
}

/// What the model is told when its own tool arguments could not be read. It
/// gets the parser's complaint and its own text back: without the text it has
/// nothing to compare against and tends to resend the same string.
fn invalid_input_message(name: &str, raw: &str, error: &str) -> String {
    format!(
        "{name} was not run: its arguments were not valid JSON ({error}). \
         You sent: {raw}\nCall {name} again with valid JSON arguments."
    )
}

fn replayable_partial(
    blocks: Vec<AssistantBlock>,
    open_text: &str,
    provider: &Provider,
) -> Vec<ContentBlock> {
    let mut replayable: Vec<ContentBlock> = blocks
        .into_iter()
        .filter_map(|block| match block {
            AssistantBlock::Text { text } => Some(ContentBlock::Text { text }),
            AssistantBlock::RedactedThinking { data } => {
                Some(ContentBlock::RedactedThinking { data })
            }
            AssistantBlock::Thinking {
                thinking,
                signature,
            } if !signature.is_empty() || provider.allows_unsigned_thinking() => {
                Some(ContentBlock::Thinking {
                    thinking,
                    signature,
                })
            }
            AssistantBlock::Thinking { .. }
            | AssistantBlock::ToolUse { .. }
            | AssistantBlock::InvalidToolUse { .. } => None,
        })
        .collect();
    if !open_text.is_empty() {
        replayable.push(ContentBlock::Text {
            text: open_text.to_string(),
        });
    }
    replayable
}

fn finish_open_items(
    ui: &Arc<dyn Ui>,
    text_item: &mut Option<String>,
    think_item: &mut Option<String>,
    text: &str,
    thinking: &str,
    status: ItemStatus,
) {
    if let Some(id) = text_item.take() {
        ui.emit(&Event::ItemCompleted {
            id,
            item: Item::AssistantMessage {
                text: text.to_string(),
                status,
            },
        });
    }
    if let Some(id) = think_item.take() {
        ui.emit(&Event::ItemCompleted {
            id,
            item: Item::Reasoning {
                text: thinking.to_string(),
                status,
            },
        });
    }
}

/// Return the open item's id, opening it (assigning an id and emitting
/// `ItemStarted`) on first use. `make` builds the empty starting item.
fn open_item(
    slot: &mut Option<String>,
    seq: &mut u64,
    prefix: &str,
    ui: &Arc<dyn Ui>,
    make: impl FnOnce() -> Item,
) -> String {
    if let Some(id) = slot {
        return id.clone();
    }
    let id = format!("{prefix}-{seq}");
    *seq += 1;
    ui.emit(&Event::ItemStarted {
        id: id.clone(),
        item: make(),
    });
    *slot = Some(id.clone());
    id
}
