# kloop 设计：基础：五个赌注、异步边界、平台 shell

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

## The five bets

1. **Append-only history + offload at record time.** History is only ever
   appended — a turn's input waits outside it until the turn produces something
   (see *A turn that never happened*), and once in, nothing is rewritten except
   by compaction. A tool result over `OFFLOAD_CAP_CHARS` (32000) is spilled to the
   session store when recorded; the history keeps a **scale-first** header
   (character count, line count, the spilled file's **absolute path**), an
   optional one-line shape for a JSON body (`N items` / `N keys: …`), and a
   head/tail preview whose middle marker states how many characters it dropped.
   The line count is what makes in-place slicing with `sed`/`python3 -c` possible,
   and the shape line is what a head/tail of a single-line array cannot show
   (codex's `Total output lines` and item-aware truncation, cut down to one line).

   **One round of results has its own cap.** A per-result cap only ever judges
   one call, so ten results of 31999 chars each pass it untouched and put
   ~320000 chars into one round. `ROUND_OFFLOAD_CAP_CHARS` (4 × the per-result
   cap = 128000) bounds a round's tool results *together*: over budget, the
   round spills its largest results — largest first, stopping the moment it is
   back under — through the same preview-plus-path shape. This is cc's
   `MAX_TOOL_RESULTS_PER_MESSAGE_CHARS` (200000 over a 50000 per-result cap),
   same 4:1 ratio and same largest-first selection. A spill that cannot reach
   disk leaves its result **inline and whole**: it was under the per-result cap,
   so destroying content to defend a context budget is the worse trade, and the
   budget deliberately loses when the disk does. A per-result spill has no such
   option and still truncates. A result smaller than the preview-plus-path that
   would replace it is left alone and stops the pass — a round that is over
   budget only by having many small results has no spill that helps, and paying
   context for pointers instead of content would be the worst of both.

   **There is no reader tool.** The artifact is an ordinary file, so the ordinary
   tools open it — which is cc's shape: it hands back an `outputFile` path and
   the model reads it with `Read`/`Bash`, and its own `Read` has no raw mode
   either. The pointer's advice is to query the file **in place** rather than
   read it back: `python3 -c` printing three fields never pulls the document
   into the conversation. That is the whole technique — no wrapper primitive is
   needed, which is why `run_program` is off by default (see **One door onto the
   code engine**).

   Two gates had to open for that path, and **the permission gate is the one
   that binds** — it runs before the sandbox and is immune to
   `--permission-mode bypass`. It exempts one file *name* (`off-*.txt`,
   `bg-*.out`, with exactly 11 Base58 characters) rather than one directory:
   those are
   the model's own output, which it was handed a preview of and this exact path,
   so re-reading one discloses nothing a tool would not have returned anyway.
   The sandbox's exemption is coarser by construction — it re-allows reads under
   `offload/` as a whole, having no file-name rule of its own — and that is safe
   only because the gate in front of it refuses first and `offload/` holds
   nothing but spilled output.
   `config.toml` (the provider credential) and `sessions/` (every project's
   transcript) stay sensitive, writes stay denied, and a `..` forfeits the
   exemption — as it does for `.kloop/worktrees/`, the other structural
   exemption this one is modelled on. The string layer masks **per token**, so
   exempting one path never unmasks a `.kloop` mention sitting beside it in the
   same command. 随机 ID 保留原始大小写，先按 Base58 校验，再中和豁免 token、折叠
   敏感目录名；文件名前缀、扩展名与 `offload` 目录名按文件系统口径比较。路径判定、
   Bash 与 PowerShell 扫描共用这一顺序，不能先把合法的 `L` 变成 Base58 排除的 `l`。

   Whatever reads a spilled result must stay strictly under `OFFLOAD_CAP_CHARS`,
   or the reply spills again and hands back a byte-identical preview under a
   fresh path. `read_file`'s `READ_CONTENT_CHARS` (30000) is the budget that
   respects it today.

   This is also why `web_fetch` has no text cap: bounding what the model sees is
   this seam's job, and a cap in the fetcher deletes the rest of the artifact
   instead of keeping it on disk.

   Whatever bounds a result, the result says so. A partial `read_file` ends with
   `[showing lines X-Y of N; call read_file with offset=Y+1 to continue]` — the
   total was always known and withholding it just made the model reread the file
   with a bigger `limit`. A complete read appends nothing. `web_fetch` likewise
   flags a client-rendered shell (scripts present, markup far larger than the
   text it yields, text under 200 chars) instead of handing back
   "You need to enable JavaScript to run this app." as if it were the page.

   Offload decides what *enters* the history; what a request keeps *carrying*
   is a second layer that never writes history — see **Request-time reduction**
   under Compaction. The sentence above still holds: nothing is rewritten
   except by compaction.
2. **Continuation signal = presence of `tool_use` blocks.** Never
   `stop_reason` — it is unreliable across providers.
3. **Concurrency safety decided per call, by name AND input.**
   `is_concurrency_safe(name, input)` parses bash commands for read-onlyness;
   consecutive safe calls run as one concurrent batch, everything else runs
   sequentially. Built-ins answer from the one `Builtin` enum (below), so the
   verdict is a written judgement rather than whatever the default arm was.
   A batch is never split to bound it — grouping and the `tool_search` ordering
   barrier stay exactly as classified — but at most `MAX_CONCURRENT_TOOL_CALLS`
   (10) of a batch run at once, so a round of 50 read-only `bash` calls is 10
   processes at a time, not 50. One number for every tool, as in cc
   (`CLAUDE_CODE_MAX_TOOL_USE_CONCURRENCY`, 10) and deepseek-harness
   (`DEFAULT_MAX_PARALLEL_TOOL_CALLS`, 10); results still come back in request
   order.
4. **Sub-agents recurse into the same `run_turn` loop** (depth capped at 1;
   `Pin<Box<dyn Future>>` breaks the type recursion).
5. **Provider seam.** Internals speak Anthropic Messages shape only; adapters
   translate Anthropic native SSE and OpenAI-compat `tool_calls` streaming
   into one `StreamEvent` enum. A Mock provider enables keyless end-to-end
   runs. Responses 将已知带外事件 `codex.*`、`responsesapi.*` 与 `keepalive`
   作为无操作处理。响应内的 `response.metadata` 必须携带当前已建立的 `response_id`
   和对象型 `metadata`；校验后丢弃，不产生正文、工具、reasoning、终态或 usage，
   也不能借它建立或更换响应身份。其他未知 SSE 事件继续拒绝并给出事件名。
   Responses function-call
   arguments are reconciled by JSON value (the proxy may stream compact deltas
   but echo a pretty-printed `.done`), and a call whose arguments were never
   streamed — a relay delivering the whole object only in `.done` — takes that
   `.done` as its value; text and reasoning stay byte-exact, and arguments that
   diverge once something did stream still fail closed. Tool arguments are a string
   the model wrote, so all three rails treat a broken one as the model's
   mistake rather than a broken wire: a whitelist repairs the few unambiguous
   slips (an unquoted value, a raw newline inside a string, a trailing comma)
   and `serde_json` still rules on the result, while anything else becomes an
   invalid call — recorded as an ordinary `tool_use` with empty input, never
   dispatched, and answered with a failed `tool_result` carrying the parser's
   complaint and the model's own text, so the turn keeps its other calls and
   the model rewrites that one next round.

   合法 JSON 中错用参数名，也只修正已知且无歧义的拼写。
   `normalize_tool_uses` 在解包 `call_tool` 的同一入口归一化参数，让并发分批、
   hooks、权限门、审批预览和执行器读取同一个形状；以 `file_path` 送来的路径必须
   就是权限规则匹配的路径。四个文件内置工具继续接受既定同义词：`file_path` →
   `path`，`old_str`/`new_str`/`file_text` → `old_string`/`new_string`/`content`，
   以及 notebook 的 `path`/`file_path` → `notebook_path`。归一化只填缺席的标准键，
   标准键已存在时无论类型都不改；多个同义词值不同时也不猜。被采用的别名会删除，
   后续仍由各工具自己的解析器校验；文件工具缺参时同时报告标准名和实际收到的键。

   `ask_user_question` 在同一入口只把 `questions[]` 每项的 `multiSelect` 改成
   `multi_select`，不递归改写其他位置。两种拼写同时出现时保留原输入，交给严格
   解析器拒绝，即使值相同也不合并；别名值不作类型转换，null、字符串、数字仍拒绝，
   多选禁止 preview 等领域约束也照常执行。模型 schema 和共享 `Question` /
   `QuestionRequest` 的序列化、反序列化仍只认 snake_case，前端协议不增加别名。
   这些规则只作用于指定内置工具，外部工具的参数不改。Responses
   requests also carry `prompt_cache_key` — the session id, shared by this
   session's sampling and compaction — so the growing prefix keeps landing on a
   backend that already holds it; a sub-agent sends its own `{parent}-{agent-*}`
   instead, its prefix having nothing in common with the parent's. An unbound
   session (`--mock`, tests) sends no field.
   The Anthropic rail carries the same id as the `x-claude-code-session-id`
   header instead: that API has no such body field (its cache is prefix-keyed
   and workspace-scoped, needing no affinity hint), so the id is there for the
   gateways in front of it, under the name their protocol already defines. A
   non-ASCII or empty id is dropped rather than sent — the header is a hint,
   and one a gateway chokes on costs more than a missing one. The chat rail
   spells it as Responses does.

Provider 采样有界且保留错误类型：每次尝试有一个终态，三条协议都受连接打开（300s）、
块空闲（15m）、总时长（30m）、响应体（10 MiB）和 SSE 帧（1 MiB）的限制。SSE 的行结束符
按规范认 LF、CRLF 和单独 CR，两个连续结束符即空行分帧；块边界上的 CR 先不判定，等下一
字节确认是单独 CR 还是 CRLF 的前半。帧上限按帧内容计、不含空行分隔符，所以同一字节流不会
因为分块位置不同而一边通过一边被拒。可安全重试的传输、打开、读取、HTTP 和不完整 EOF
失败，普通采样请求最多尝试 10 次（含首次）；
已有可回放输出时仍走既有的续传边界。没有服务端等待提示时，指数退避从 250ms 开始
逐次翻倍，附加 0–249ms 抖动，单次等待最多 60s；等待可被用户取消。 Whether an HTTP
failure is retryable is decided in order (plan 206): a context overflow (see
**Reactive** below) never is; `x-should-retry: false` forbids it; a body in the
quota/billing wording (`insufficient_quota`, `quota exceeded`, `out of budget`,
`billing_hard_limit`, `check your plan and billing`) forbids it too, whatever the
status or the header says, since no wait refills a quota; a free-tier throttle
that merely links to `/account/billing` is not that wording and keeps retrying;
`x-should-retry: true` admits any status, 409 included;
otherwise the 408/429/5xx allowlist decides. The server's delay rides only a
retryable failure — `retry-after-ms` first, then `Retry-After` — capped at 60s,
and a longer one is capped and waited out, not refused. Stream-level errors on
all three wires are surfaced faithfully by their real `code`/`type` and
classified by a small fatal blacklist (auth, permission, quota, policy,
invalid-request, request-too-large, billing) plus the same quota wording the
HTTP path reads, so a relay that files an exhausted quota under a transient type
still stops; every other stream error — transient upstream, overload, and
rate-limit conditions included — defaults to retryable, the inverse of the
HTTP-status allowlist and gated by the same no-semantic-output rule. Both paths
ask one module (`provider/src/classify.rs`). The error's code/type label
classifies raw but is rendered only after redaction and bounding
(`wire_value_excerpt`), on every rail: a relay writes it as freely as the
message. The same excerpt names unknown event types and finish reasons and the
Responses incomplete reason a recorded outcome keeps. Not yet covered: the
Responses errors that quote a changed response id or an output item's type and
status still render those strings as received. A Chat `finish_reason` of `error`
or `network_error` is the same kind of upstream failure reported in the terminal
and goes through that classifier, keyed on OpenRouter's `native_finish_reason`
when present: quota and permanent labels (`authentication_error`, …) stay fatal,
a context-window overflow asks for compaction, and everything else retries. z.ai's
own terminals map to typed outcomes: `model_context_window_exceeded` is the same
context-window output limit the Messages rail reports under that token, and
`sensitive` is a filtered response. When that context-window stop arrives with
no text and no tool call, the prompt alone filled the window: it is a context
overflow for compaction, since asking to continue would only grow the prompt.
Whitespace is text here, not nothing: it has already streamed, and core replays
any streamed text, so an overflow then would end the turn as failed after
output; as an output limit it costs one continuation round, whose longer prompt
overflows with nothing written and compacts. An unknown reason is a wire
change, does not retry, and is redacted and bounded before it is named. A named
Chat `event: error` frame is recognized
and read rather than rejected as an unknown event name, including a bare error
object without the `{"error": ...}` wrapper. A Chat stream that
reports `usage` more than once — a gateway attaching its own copy to the
`finish_reason` frame on top of the trailing empty-choices frame
`include_usage` promises — keeps the last report rather than failing; a report
on the choice instead of the frame (Moonshot) is read when the frame has none.
Chat tool calls are emitted in execution order, which is the order core batches
and runs them: an index-less call keeps its absolute arrival slot, and the
indexed calls fill the remaining slots in wire-index order. One index-less call
therefore cannot undo the index order around it, but a later-arriving lower
index can still land in a slot ahead of it (index 1, index-less, index 0 runs as
index 0, index-less, index 1); global index order wins over arrival. A
call first seen by id absorbs a later index for that id instead of becoming a
second call; one call moving to a second index fails.
`finish_reason` is the semantic terminal, not the end of the body: the rail keeps
reading for the usage tail, bounded by a five-second post-terminal grace, because
that frame often arrives on its own flush. A trailing frame that repeats the same
`finish_reason` (OpenRouter) adds nothing and is accepted; a different one fails. A provider that closes without
`[DONE]`, or whose connection ends or idles mid-frame after the terminal, ends
the stream with the outcome already in hand and only the usage missing. Bad data
that did arrive still fails closed: a complete frame the parser rejects (invalid
UTF-8, an oversized frame), a residual that is not valid UTF-8, a body over the
response cap, a malformed frame, or a semantic delta after the terminal. A frame
carrying `event:` but
no `data:` is a heartbeat and is not dispatched on any rail. Requests with no
tools omit the field rather than sending an empty array, which
schema-validating endpoints refuse. An absent or null auxiliary cache count
(`prompt_tokens_details.cached_tokens`, `input_tokens_details.cached_tokens`,
`cache_read_input_tokens`, `cache_creation_input_tokens`) means "no hit" and
counts as 0; a details block or count of another type is still bad data. On
Messages, an `input_tokens`/cache field reported again on `message_delta` is the
cumulative report and overrides `message_start`. Core retains provider
outcomes and failures inside typed turn errors;
string rendering happens only at CLI/TUI/native protocol 1.0 boundaries.
Cancellation remains a distinct core terminal, aborts the producer task, and
orphan patching still keeps history legal after interruption.

Anthropic 的 `thinking` 开始块可以省略 `signature`，适配器先以空串累积，后续
`signature_delta` 按到达顺序追加。Messages provider 的 `thinking_signature` 默认是
`"required"`：块结束时有正文而最终无签名仍报协议错；provider 直接收到未投影的
无签名历史，也在网络 IO 之前拒绝。确认网关支持无签名回放后，可仅为该 profile
显式设为 `"optional"`：
完成块保留正文及空签名，以原 provenance 入库，并在同一路由上原样回传；缺席签名不
伪造值，也不将推理改写为普通正文。这个配置不改变 thinking 模式、effort 或缓存开关。
正文和签名都为空的块仍丢弃，仅含签名的块仍保留。显式携带的签名和 signature_delta
必须是字符串，null、字段类型错误及其他流式结构错误在两种策略下都拒绝。

签名策略写入 Messages 路由 receipt，其他三条轨记为缺席。同一 profile 修改策略后，重开会话会新增
`reopened` revision。缺少策略的 Messages receipt 与任何配置都不相符，不做“采用当前策略”的特殊处理：
直接恢复它或在它之下投影请求都会拒绝，打开会话时则和其他路由差异一样补一条 `reopened` revision。
切到 `required` 时，采样和压缩共用的请求投影会移除含
无签名正文的消息中的全部推理，保留正文、工具调用及结果，并标记 `continuity: filtered`；
过滤后为空的 assistant 消息不发送。仅含已签名推理的消息仍可原样回放，避免因策略
变化而无谓损失上下文。原始历史不修改，切回 `optional` 后同一端点和模型上的推理可
恢复回放。策略属于路由的回放契约，不改变端点 fingerprint 或原 provenance。

取消或失败时，只有已完成的块能进入部分历史；无签名完成块仅在当前冻结 provider
明确允许时保留，尚未完成的推理 delta 不能据此入库。该兼容项只证明客户端保留并
发送了文本，HTTP 成功不能证明网关内部实际使用了它，也不保证推理质量或缓存命中。

Every provider-produced assistant message also carries private replay
provenance: provider endpoint identity, API family, and exact final wire model.
Reasoning replays only on an exact match of provider, endpoint, API family and
model. The route revision is not compared: changing effort, or switching away
and back, still sends a model its own reasoning. Anthropic Messages and OpenAI
Responses replay reasoning text plus signature/encrypted/redacted payloads;
legacy reasoning without provenance, a provider/family switch, or a model switch
fails closed before network I/O and cannot silently fall back. Compaction
keeps the recent tail verbatim, while resume and fork preserve this provenance
with the complete message. Public `thread/read` and event snapshots remove the
private provenance, signatures, encrypted content, and redacted blobs; only the
same display reasoning text already emitted by live `reasoning` items remains.

Reasoning replay on OpenAI Chat (plan 324, after pi; the conflict rule and the
Kimi dialect follow opencode) has no provider-level signature contract — the
Chat receipt's `thinking_signature` stays absent. Each thinking block instead records its source in its signature,
as JSON tagged by `kind`: `field` names the raw field its text first came in
(`reasoning_content`, `reasoning` or `reasoning_text`); `details` holds the
`reasoning_details` entries, with the field of the text when there was one;
`opaque` holds GitHub Copilot's last `reasoning_opaque`, with the field of its
text when there was one. When a response carries several, details win over
opaque, and opaque over the bare field. Details entries streamed as deltas are
merged as pi merges them: adjacent text or summary fragments join, a late
signature or format fills in, and encrypted entries stay separate. Two fragments
that each carry a different id, index, format or signature are two entries and
are not joined, which is opencode's conflict rule, except that an empty string
counts as absent. If a fragment carried `format: ""` and a later fragment of the
same index brought the real format and the signature, opencode's rule would split
the text from its signature. Entries that arrive in a
complete `message` are finished and are never joined. Two dialects are kept.
OpenRouter's `reasoning.text` / `reasoning.summary` / `reasoning.encrypted`
entries are the structured form of the same reasoning. Kimi's `summary` /
`encrypted` entries are a separate summary and encrypted blob next to the full
thinking in `reasoning_content`; when no raw field streamed, the Kimi summary
becomes the thinking text. A response that streamed only encrypted details or
an opaque value still leaves a thinking block, with empty text, because the
signature is what the upstream needs to continue. On the same route the adapter
writes the source back. OpenRouter details go back verbatim and the raw field is
then not written. Kimi details go back with only their type and payload, and the
stream-only `index` is not echoed. The text goes back in its field as well,
`reasoning_content` when none was recorded, and as an empty string when only
encrypted entries came, because Kimi expects that field on every replayed
assistant message; this follows opencode's Kimi cases.
Opaque goes back next to the text in its field; otherwise the text goes back in
its field. An assistant message left with reasoning only is not
sent, since Chat requires text or tool calls. Thinking whose signature is empty
or does not decode is stripped by the request view, because it cannot prove its
source: this covers sessions written before plan 324, and anything another rail
signed. If that leaves no reasoning in a message, the message's provenance is
cleared, as on a route change. Reasoning from another rail is never sent as Chat
reasoning, and Chat reasoning is never sent to another rail. Chat never carries
redacted reasoning. Gemini's `extra_content` thought signatures are not
replayed. The context estimate serializes the stored block, not the request
view. On the reasoning's own route, when details repeat the text, that reasoning
counts twice while it goes out once; before replay the same text counted once
and went out not at all, so the margin there is unchanged. After a route change
the request view strips the whole block while the estimate still counts text and
details, so the margin grows to about twice what it was before replay. Anthropic
signatures and Responses `encrypted_content` behave the same way. The error is
high, and it lasts only until a usage report re-anchors the estimate, so it
shows only where no anchor covers the reasoning: right after resume, or anything
else that clears the anchor, the first request on a new route can predict
overflow early.
Correcting it would mean estimating the request view of the current route on
every predictive check, for all three rails, not decoding Chat signatures alone.

## Blocking IO and the async runtime (plan 265)

Core's filesystem and git helpers are synchronous functions. Async callers
reach them through `tokio::task::spawn_blocking` (or a thin wrapper such as
`tools::changed_reads_reminder_async`), never by calling `std::fs::*` or
`std::process::Command` directly inside an async fn. A runtime worker is shared
with every other future on its thread, so one slow stat, hash, or child process
there is a stalled approval or `turn/interrupt` elsewhere. The same rule governs
locks: no IO and no process spawn while a std `Mutex` is held. A process is
created first and the lock only publishes it; losing the shutdown race reaps the
child instead of leaving it untracked (background bash). Async locks are for
awaiting a turn, not for covering filesystem work.

A round boundary's changed-read check is the concrete case that set the rule: it
stats every re-armable read path and hashes the ones whose metadata moved, so it
runs on the blocking pool. Its open is non-blocking and its handle is re-checked
for regular-file shape — a read path replaced by a FIFO must not park a worker —
and a file past 16 MiB is called rewritten without being read. The hash itself is
budgeted by the bytes actually read, not only by the size the path reported, so a
file that grows or is swapped for a larger one after that check still cannot make
the scan unbounded. Thread creation
follows the same split in the server: the per-thread Config build (project
context, sandbox, skills, git probes) runs on the blocking pool, the read loop
receives the finished handle, registers the thread, and answers the request. The
read loop `select!`s between the next frame and such a build; the frame reader
keeps its partial frame on the reader so losing that race cannot drop bytes.

`make async-io` lists `std::fs::` / `std::process::Command` calls inside async
fn bodies. It is a manual review aid, not part of `make check`: calls under
`spawn_blocking`, tests, and lines marked `// async-io-ok: <why>` are skipped,
and every remaining hit is a question for the reviewer.

## One door onto the code engine

The QuickJS engine (`kloop-codemode`) has two possible model-facing doors:
`run_program` (orchestrate **tools**, plus agents) and `workflow` (orchestrate
**agents only** — no `tools` object, no `Date`, no `performance` clock, no
randomness, always background, durable `wf_*` resume). They are one
implementation: `workflow` reuses the same engine, the same `HostBridge` seam and
the same journal, and the two share their concurrency caps.

`SurfaceCapabilities::program` decides whether `run_program` (and `stop_program`,
which has nothing to stop without it) reaches the model. **It is off by default,
and nothing is deleted** — the engine, `CoreBridge` with its full gate re-entry,
the journal and the MCP structured-result path are all still there, so flipping
the flag restores the previous surface exactly.

The reason is a measurement, not a preference. A code runtime is self-consistent
as the *only* tool (codex) or as *absent*, with the shell filling the role (cc,
whose `Read` has no raw mode either — it reads a 2 MB spec with `curl -o` plus
`python3 -c`). As one of sixteen discrete tools it is never the locally cheapest
choice, and the model correctly never chooses it: **2 uses across 45 sessions,
against 1666 `bash` calls**, and 0 uses across the real review sessions run
alongside them. Its three roles each lost ground — extraction is better served by
`bash` + `python3 -c` (the fastest measured run used exactly that), agent fan-out
overlaps `workflow`, and the mixed tool-plus-agent orchestration only it can
express was used 0 times in 25 calls.

`workflow` stays because it is not competing with `bash` at all: it does agent
orchestration, which the shell cannot express, and its own 0 usage is a policy
("only when the user asked for multi-agent orchestration") rather than a loss.

Honest limits: two acceptance questions after the switch came in at 2 rounds
(matching the best measurement ever taken) and 5 rounds (against 3 with
`run_program`, the extra rounds spent iterating on a `python3` heredoc). n=1 each,
one model, one scenario. If that second shape recurs in real use, the flag is one
line.

## Claude Code 2.1.220 parity baseline

Plans 48–59 pin comparison to one exact Claude Code 2.1.220 darwin-arm64 binary. The auditable corpus is **not in this repository** and is not redistributable: its captures embed that product's own system prompt and tool definitions. It stays git-ignored under `refs/claude-code-2.1.220/` on the machine that generated it, and `make parity` skips when it is absent. The final generated snapshot contains:

- 14 executed local profiles, 218 captures, and 65 two-capture determinism groups;
- 214 static-evidence records;
- 62 matrix rows × 8 dimensions = 496 cells;
- 24 `same`, 141 `compatible`, 169 `intentional-diff`, 5 `missing`, 133 `unknown`, and 24 `n/a` cells;
- 7 executable pair contracts covering all 24 `same` cells;
- 108 generated per-cell exact-bundle profile bridges.

The verifier requires every bundle record to be byte-anchored, static evidence to cover the cited dimension, dimension-specific typed CC runtime witnesses with explicit required-tool sets for composite rows, bilateral evidence for `compatible`/`intentional-diff`, an exact three-ID kloop-only allowlist, matrix-bound profile-bridge fixtures, byte-deterministic native reports, and fresh generated artifacts. It rejects metadata result spoofing, report/matrix/profile-bridge tampering, and unanchored descriptive locators. The default verifier checks the pinned executable and exact bundle bytes; `--corpus-only` retains corpus, matrix, pair, bridge, native Rust report, sensitive-data, and fail-closed checks without reading the target binary.

Plan 59 also runs five core-dispatch cross-tool scenarios: file/search→Bash→Worktree with isolated Git subprocess configuration; exact-count background Bash→Agent→scheduler reinjection and live shutdown; selective ToolSource/resource→local Web seam with observed approval-before-dispatch and denied-call isolation; Ask→Plan→Workflow; and Notebook→file mutation with LSP negative boundary. The report records `target_entrypoint=local-cli` separately from `kloop_entrypoint=core-dispatch-test-harness`, so it does not claim to execute CLI startup wiring. Seam-only, surface-gated, and negative-boundary branches are labeled as such and are not counted as execution of absent MCP transport, Monitor, PTY, or LSP surfaces.

The accepted scope is only exact 2.1.220, darwin-arm64 local CLI, `team=false`, `remote=false`, and the condition vectors recorded in `manifest.json`. The result is **limited behavioral compatibility**, not full-tool parity, wire/schema/UI identity, or a drop-in replacement claim. The five out-of-scope SendMessage `missing` cells, accepted safety differences, condition-bound `unknown`, profile/surface `n/a`, and three kloop-only rows remain explicit.

See [methodology and history](../refs/README.md), [Plan 59 final acceptance](../docs/plan/59-tool-parity-acceptance.md), and [capability report](../docs/capability-report.md).

## Platform shell support

| Runtime | Bash-family tool | PowerShell tool | Process-tree ownership | OS filesystem/network sandbox |
|---|---|---|---|---|
| macOS | the user's `$SHELL` (`sh`/`bash`/`zsh`), else a frozen executable POSIX `sh`; the login environment is captured once and commands run non-login (`-c`) carrying it; command analysis parses bash syntax and models zsh precommand modifiers and `=cmd` only in risk views | not registered | dedicated process group | Seatbelt for Bash by default |
| Linux | the user's `$SHELL` (`sh`/`bash`/`zsh`), else a frozen executable POSIX `sh`; WSL uses an executable `/bin/bash` | not registered | dedicated process group | not implemented |
| Native Windows | validated Git for Windows `bin\bash.exe -lc`, registered only when available | highest trusted PowerShell 7 MSI/MSIX `pwsh.exe`, falling back to Windows PowerShell 5.1; foreground-only | kill-on-close root Job established before user code; every Bash/PowerShell spawn also debug-gates descendants into a fixed containment Job set | not implemented |

Shell executables are resolved once at startup and inherited unchanged by server
threads, sub-agents, worktrees, and code mode. Unix discovery skips non-executable
`sh` candidates and validates the final regular-file executable, including the
fallback and a symlink's target. On Unix the shell is the user's own `$SHELL`
when its validated basename is `sh`, `bash`, or `zsh` and it is an executable
regular file; the flavor is zsh when either the validated name or the canonicalized
target is named `zsh` (so an arbitrary link name cannot drop `-f`). `[shells].bash` pins an explicit absolute path
(Windows or Unix), and WSL keeps its validated `/bin/bash`. A shell kloop cannot
classify falls through to the frozen `sh` lookup.

**用户 shell 与一次性登录环境捕获（Plan 223）。** 登录 POSIX shell 会再次读
`/etc/profile`；macOS 的 `path_helper` 因此可能把 `/usr/bin` 排到用户已前置的
Homebrew 之前。kloop 在启动时用用户 shell 跑一次 `-lc` 和带标记的 `env -0`
（5s 超时、1 MiB 上限），后续命令用非登录 shell。捕获同时记录新增与删除：
profile 主动 unset 的变量不能沿父进程继承回来；值不是 UTF-8 的变量仍保留其名字，
避免误判为删除。探针使用独立进程组，每条退出路径都清整组，包括非零退出与后代
占着 stdout 的情况。

密钥与启动钩子 `BASH_ENV`/`ENV` 从捕获和配置覆盖中剔除，也在执行命令前再次清除，
避免嵌套 bash 又加载它们。`PWD`、`OLDPWD`、`SHLVL`、`_` 由每次 shell 自己派生。
其余 `[env]` 值覆盖捕获值，并参加启动文件之后的恢复，因此配置优先级在 shell 内仍成立。
`SHELLOPTS`、`BASHOPTS`、`UID` 等 shell 内建只读变量仅通过进程环境继承，不在回放
脚本中再次 export 或 unset；bash 可在启动时导入选项，执行回放不会因只读赋值与
`errexit` 提前退出。

环境恢复必须发生在启动文件之后：zsh 的 `-f` 压不住 `/etc/zshenv`。回放脚本放在
排他创建的随机临时文件中，创建权限为 0600，写完收紧到 0400；快照通过 `Arc` 持有文件，
最后一个持有者正常释放时删除。捕获表是数据源，文件只是可重建的缓存：每次构造命令参数时
在共享锁内检查文件，缺失就从捕获表重新生成，避免清理临时目录后整会话的 shell 失效；
并发会话与子 agent 共用同一个缓存，不重复创建。重建失败时本次命令退回登录 `-lc`，
仍注入已捕获的环境，保留捕获供后续命令重试。每次运行时准备失败都通过 `Event::Note`
告警，包含临时目录与 I/O 原因、本次 `-lc` 降级及后续重试；前台、后台与沙箱升级后的
重跑共用这一路径。文件缺失但重建成功时不告警。检查之后至 shell source 之前仍可能被外部
清理器删除；这种竞争下本次 source 失败会退出，下次命令再次重建，不会永久卡住。
环境本身仍逐项注入子进程，启动参数只携带文件路径，
不再把整份环境重复放入单个变量或参数，避免新增单条或总启动长度限制。
固定 prelude 先 source 文件，再执行命令。原命令始终留在位置参数中，回放不借用可被
export/unset 覆盖的普通变量；eval 展开原命令后先清空位置参数，保留原来的 `$# = 0`
语义。回放失败即退出，不在未恢复的环境中继续执行。

捕获与 shell 身份同为进程级，共享给会话、子 agent 与 worktree。捕获失败时发启动警告并
退回旧的登录 `-lc`；启动时临时文件准备失败会单独报告临时目录路径与原始 I/O 错误，
保留成功捕获的环境供工具路径重试。`[shells].login_env = false` 主动保留旧行为。
On Windows, Job
containment is mandatory even
though restricted-token/AppContainer filesystem and network sandboxing are not
implemented; no setting or per-call field disables the Job. The debug gate is a
process-tree ownership boundary, not a defense against protected processes or a
child that installs its own debugger. The pinned Claude Code parity target is
darwin-arm64, so this native Windows surface is a kloop contract, not a new
`same`/`compatible` claim for the pinned PowerShell matrix row.
