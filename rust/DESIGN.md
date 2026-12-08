# kloop — design and behaviour

This is the authority on what kloop does today and why each trade-off is what it
is. It is a specification, not an introduction: the repository's README is the
way in. Keep it current by **rewriting** the section a change affects — a doc
that is only ever appended to is how yesterday's behaviour survives as today's
claim.

k is for keel. The engine started as a ~1200-line single crate built to validate
the five architectural bets below; it is now ten crates, and every bet held.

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
ask one module (`provider/src/classify.rs`). A named Chat `event: error` frame is recognized
and read rather than rejected as an unknown event name. A Chat stream that
reports `usage` more than once — a gateway attaching its own copy to the
`finish_reason` frame on top of the trailing empty-choices frame
`include_usage` promises — keeps the last report rather than failing.
`finish_reason` is the semantic terminal, not the end of the body: the rail keeps
reading for the usage tail, bounded by a five-second post-terminal grace, because
that frame often arrives on its own flush. A provider that closes without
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

签名策略写入 Messages 路由 receipt。同一 profile 修改策略后，重开会话会新增
`reopened` revision；旧 receipt 缺少此字段表示策略未知，首次重开同样记录当前策略，
不直接推断为 `required`。切到 `required` 时，采样和压缩共用的请求投影会移除含
无签名正文的消息中的全部推理，保留正文、工具调用及结果，并标记 `continuity: filtered`；
过滤后为空的 assistant 消息不发送。仅含已签名推理的消息仍可原样回放，避免因策略
变化而无谓损失上下文。原始历史不修改，切回 `optional` 后同一端点和模型上的推理可
恢复回放。策略属于路由的回放契约，不改变端点 fingerprint 或原 provenance。

取消或失败时，只有已完成的块能进入部分历史；无签名完成块仅在当前冻结 provider
明确允许时保留，尚未完成的推理 delta 不能据此入库。该兼容项只证明客户端保留并
发送了文本，HTTP 成功不能证明网关内部实际使用了它，也不保证推理质量或缓存命中。

Every provider-produced assistant message also carries private replay
provenance: provider endpoint identity, API family, and exact final wire model.
Anthropic Messages and OpenAI Responses replay reasoning text plus
signature/encrypted/redacted payloads only on an exact match; legacy reasoning
without provenance, a provider/family switch, or a model switch fails closed
before network I/O and cannot silently fall back. OpenAI Chat keeps its existing
intentional boundary and strips reasoning instead of replaying it — including
the reasoning it produced itself, since a chat model that streams
`reasoning_content` writes signature-less thinking into history under chat
provenance; that shape is valid to store and read back, and only replay is
withheld. Compaction
keeps the recent tail verbatim, while resume and fork preserve this provenance
with the complete message. Public `thread/read` and event snapshots remove the
private provenance, signatures, encrypted content, and redacted blobs; only the
same display reasoning text already emitted by live `reasoning` items remains.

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
**agents only** — no `tools` object, no `Date`, no randomness, always background,
durable `wf_*` resume). They are one implementation: `workflow` reuses the same
engine, the same `HostBridge` seam and the same journal, and the two share their
concurrency caps.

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
| macOS | the user's `$SHELL` (`sh`/`bash`/`zsh`), else a frozen executable POSIX `sh`; the login environment is captured once and commands run non-login (`-c`) carrying it | not registered | dedicated process group | Seatbelt for Bash by default |
| Linux | the user's `$SHELL` (`sh`/`bash`/`zsh`), else a frozen executable POSIX `sh`; WSL uses an executable `/bin/bash` | not registered | dedicated process group | not implemented |
| Native Windows | validated Git for Windows `bin\bash.exe -lc`, registered only when available | highest trusted PowerShell 7 MSI/MSIX `pwsh.exe`, falling back to Windows PowerShell 5.1; foreground-only | kill-on-close root Job established before user code; every Bash/PowerShell spawn also debug-gates descendants into a fixed containment Job set | not implemented |

Shell executables are resolved once at startup and inherited unchanged by server
threads, sub-agents, worktrees, and code mode. Unix discovery skips non-executable
`sh` candidates and validates the final regular-file executable, including the
fallback and a symlink's target. On Unix the shell is the user's own `$SHELL`
when it is one the command analysis already understands (`sh`, `bash`, or `zsh`)
and an executable regular file; `[shells].bash` pins an explicit absolute path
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

## Compaction (Phase 2, first slice)

Two complementary defenses keep long sessions inside the context window
(`src/compact.rs`), both validated first in a dry run on a production codex
fork:

- **Predictive**: before each sampling round, estimate the next request plus
  one round of growth (output cap bounded at 20k + 15k tool-result reserve);
  compact BEFORE the request when it would overflow. The estimate is
  `estimate_request`: once a provider response has reported usage, that count
  is the whole previous request — system prompt, tool array and injected first
  message included — and only history recorded since is added on top; before
  one exists (a fresh session, or right after a compaction drops the anchor)
  history's estimate covers history alone, so the system prompt, this round's
  tools and the injected context are estimated and added. Adding them on top of
  an anchor counted them twice (the injected context was, until 2026-09-23);
  leaving them out before one missed ~10k tokens in this repository. One round
  builds that injected first message once, at the round boundary, and the
  predictive estimate, the ceiling estimate, the request and the gauge all read
  that build. The request view is handed to sampling by value, so the synthetic
  message is inserted at the head by moving pointers instead of copying the
  history a second time. The same function feeds the in-turn gauge, and
  `context_estimate` gives every front end's between-turn gauge and `/cost` the
  same number. The text estimate is one function
  (`history::estimate_text_tokens` and its message/tool siblings):
  an ASCII byte is a quarter token and any other character one token, so ASCII
  (code, English, JSON, base64) estimates exactly as bytes/4 did while a CJK
  character, three UTF-8 bytes, is no longer three quarters of a token. This
  repository's mixed Chinese/English `AGENTS.md` moved from ~937 to ~1149.
  Images are the one block that is not measured by its bytes: each costs a
  fixed 1,600 tokens, roughly the API's visual-token bill, where serializing
  the base64 payload would put one 400 KB screenshot near 130,000 and compact a
  conversation that is nowhere near the window.
  Windows at or below the growth reserve skip prediction — a non-positive
  threshold would mean "always compact".
  A predictive failure is not fatal — the round samples anyway and may still
  overflow into the reactive path — but it is not free either: the summary
  request carries nearly the whole history, the most expensive request of the
  round, and the next turn is still over the line and would pay for it again.
  So two consecutive failures (a user cancel is not one) pause predictive
  compaction for the rest of that turn and the next three turns, with one note
  saying so. Counted in turns, not rounds: one turn can run dozens of rounds, and a
  three-round pause would be over before it saved anything. Any applied compaction — predictive, reactive
  or `/compact`, all landing in `History::replace_all` — closes the breaker and
  clears the count, and so does a pause running out. The breaker is only
  consulted by the predictive path: reactive compaction is the turn's last way
  out and `/compact` is the user asking. It lives on `History`
  (`compact::CompactionBreaker`), memory-only like the usage anchor, so resume
  starts closed and every sub-agent has its own.
- **Reactive**: a request rejected as too large for the window compacts once
  per turn and retries; a second overflow surfaces as an error instead of
  looping. "Too large" is read from the error text against one table of
  per-provider wordings (plan 206, ported from pi: Anthropic, OpenAI, Gemini,
  xAI, Groq, OpenRouter, Together, llama.cpp, LM Studio, Mistral, DashScope,
  Ollama, …; plus Volcengine Ark's three per-model wordings, found by real
  overflow tests because pi's table had none of them), with a throttle veto (`rate limit`, `too many requests`,
  `throttling`, `service unavailable`): the wider the table, the more a
  throttle like `Too many tokens, please wait` looks like an overflow, and a
  summary pays to fix what a few seconds' wait would. Over HTTP only a 4xx
  other than 429 can be an overflow — a 5xx is the server's fault and a 429 is
  throttling whatever its body says; in-stream, where there is no status, a
  throttle/overload label (`rate_limit_error`, `overloaded_error`,
  `rate_limit_exceeded`) outranks the text. Anthropic's `request_too_large`
  (413) is deliberately not an overflow: it is the body's byte size, which
  token-based trimming may not shrink, so it stays an ordinary fatal failure.

Compaction itself uses one internal seam for predictive admission, reactive overflow recovery, and manual `/compact`. It asks the model for a stable handoff summary — eleven sections, with an `<analysis>` scratchpad the canonicalizer drops before the summary reaches context (best-effort, as is the `<summary>` unwrap: an unpaired tag is scaffolding around real text and is dropped too, since a literal tag left in front of the summary is prompt wording in the model's context), plus a pointer to the session transcript so a dropped detail can be fetched instead of re-derived — canonicalizes the result to one summary marker (replacing an older summary rather than stacking markers), keeps a recent tail verbatim (`KEEP_RECENT_TOKENS`) (never splitting a tool_use/tool_result pair at the boundary), and replaces the rest — the one sanctioned rewrite of the append-only history. The replacement is `[UserAnchors?, DroppedPrefix?, ContextSummary, RestoredFiles?, tail…]`, and **only the summary is the model's** (plan 203). `UserAnchors` is the user's own words from every folded prefix so far — the original request (≤4,000 chars, head and tail kept) and later messages (≤2,000 chars each, 4,096 estimated tokens filled newest first, the rest counted as omitted) — copied by the runtime and inherited only from the previous generation's anchors, whose fixed format it parses back; it never reads the summary text. Asking the model to quote the user was not a guarantee: each compaction re-summarizes the previous summary, and by the third generation an early "do not do X" had been paraphrased away. So the prompt's user-message section now asks only how intent changed. "The user's words" means `injected` is `None` or `Steering` and no tool result: sub-agent results, scheduled prompts, peer messages, hook stdout (`Injected::Hook`) and harness reminders or recovery nudges (`Injected::Harness`) are not. The user's messages still in the kept tail are not repeated. `RestoredFiles` 恢复至多五个文件各自最近一次成功读取的实际行段，按读取时间从新到旧排列并规范化路径去重；不把文件头当作读取范围，也不把更早读过的其他范围重新堆回来。运行时按 tool ID 配对成功的文本结果，从连续编号的实际输出确定范围；失败、无结果、非文本、EOF 提醒与未读完整的超长行不提供覆盖。尾部保留的成功读取范围先合并覆盖，再从候选行段扣除，保留同一文件仍缺失的部分。notebook、缺失、非文本与拒绝读取的路径跳过。每文件至多 12,000 字符，总量至多 40,000 字符（含标题、路径和分隔符），且不超过替换结果剩余窗口的四分之一；放不下完整行段时先缩短到能装下的整行，连一行都装不下且总预算仍有剩余则继续尝试后面的候选。每个行段预读前检查总字符和 token 预算，任一归零即退出整个候选循环。单文件余量低于最小渲染段时，仅结束该文件的行段循环。实际字符额度取总余量与单文件余量的较小值，`fit_page` 再以当前路径的同一最小段下限检查，未达到则在 metadata 与内容读取前返回。最小段包含分隔符、路径、单数字行号标题与编号空行，按字符计数，恰好达到仍允许恢复；当前路径不可容纳不终止后续候选，更短路径仍可能装下。仍使用 `read_file` 的原始行号和续读提示。 They are read through the real `read_file` dispatch on `ToolCtx::harness`, so the permission gate applies and the read leaves the same `FileState` observation a model read does: the file is editable at once, plan 197's changed-read reminder covers it afterwards, and its lines count as in context (so `forget_context_reads` now runs *before* these reads rather than after the replacement). Each file is sized from disk before its read, since a read whose lines are then left out would register lines the model does not have. It is written into the replacement and persisted with the `Compacted` line rather than injected fresh on each request, unlike chord: the per-request injection sits at the head of the prompt, where content re-read from disk would break the prompt cache from the first byte whenever a file changed; written once, it is byte-stable and identical after resume, and staleness is plan 197's job. Planning skips every leading compaction product (`fold_start`), and anchors are taken before an overflow shrinks the summary request, so what the user said survives even a dropped prefix. If an existing summary has no newly foldable messages, compaction is a no-op: it does not call the provider or mutate history, usage, or rollout. A successful summary response with provider usage also enters the durable usage ledger before the compacted marker; compaction rewrites provider history, not the transcript's accumulated provider facts. Context-pressure admission uses the resettable estimate/anchor, while the ledger remains historical accounting; they are separate. A summary request that is itself rejected as too large — the case that used to end the turn, since reactive compaction resends nearly the whole history — drops the oldest slice of what it was going to summarize (a leading `tool_use`/`tool_result` pair whole when the budget lands on it) and retries; the abandoned messages are announced by a `DROPPED_PREFIX` marker at the head of the rebuilt history, and the size that was refused becomes a ceiling on the planning window for the rest of the session (a configured window is a claim, a rejection is a measurement). 摘要请求的其他可重试 provider 失败使用独立的 `MAX_SUMMARY_ATTEMPTS = 3` 上限（含首次），普通采样的 10 次预算不传入压缩；两者只共用指数退避与 `Retry-After` 的等待计算（`retry_delay`）。摘要完整返回前没有可见输出，重试不会重复用户已看到的内容；因此上面的断路器计数仍是重试耗尽后的真实失败，而不是单次 5xx。 Failed or cancelled summary requests otherwise leave history untouched. A manual `/compact <focus>` appends the user's focus to the closing instruction and changes nothing else about the request (see `/compact` under slash commands); the automatic triggers never carry one. The request half — send, shrink on overflow, retry, canonicalize (`sample_shrinking`) — is also what a summarizing rewind sends its abandoned turns through (see **Fork (and rewind)**).

摘要中的进度和下一步以被摘要段的末尾为截止点；保留尾部可能已经推进这些工作。运行时在每次替换结果的摘要标记后写入固定边界说明，提醒后续模型用较新的原始消息更新状态；模型回显的说明先剥离，避免多次压缩后重复堆叠，也不把只含说明的响应当成有效摘要。摘要请求第 9 项也明确这个截止点，十一项信息契约不变。说明随替换结果持久化，resume 原样重放；不新增摘要调用，也不改变 rewind 的分支摘要。

The usable window is decided by two different kinds of statement. What the model
can take is a **fact** about the model, written once in its own `[models."<id>"]`
table and shared by every provider that routes to it. What the gateway will
actually hand out is **configuration**, and only the operator knows it, so it
stays on the provider block. The budget is the smaller of the two:

```toml
[providers.gw_router]
context_window = 200000        # what this gateway hands out

[models."gpt-5.6-sol"]
context_window = 272000        # what the model itself takes
```

Neither side is privileged by being the provider: the smaller number decides, so
a model narrower than the gateway's cap lowers the budget exactly as the cap
does — which is what makes the model table worth filling in for every model a
provider lists, not just the one it defaults to. When every model a provider
lists shares one window, stating it once on the provider is accepted, the demo
included; the cost is that a smaller model
added to that list later inherits the larger number until it gets its own entry,
and nothing checks for that. The budget is re-derived for
the new (provider, model) pair on every `/provider` switch — carrying the old
number across would mean a smaller window is only discovered by being rejected.
(`/context` pins a number for the session; configuration never does.) When
neither side declares anything, 200000 applies. **That default is a floor for the undeclared case, never a third term in
the `min`** — if it took part, declaring a real 1M window would still compact at
200000. A window set too low is invisible (it just compacts earlier than it had
to); a window set too high costs one rejected request — the turn's own sampling
or a compaction summary, whichever hits it first — before the measured ceiling
takes over for the rest of the session. The sampling path measures the request
it actually sends: after predictive compaction has rewritten history and the
step-boundary reminders are in, so the ceiling describes what the provider
refused rather than the pre-compaction estimate.

`[models."<id>"]` may also declare `efforts`, the reasoning levels that model
accepts. Omitting the key declares nothing and every level is allowed — the
provider still gets to refuse. Declaring it makes the check local: a configured
`effort` outside the list fails at startup, and `/effort` refuses on the spot
instead of spending a request to find out. An empty array is rejected rather than
read as "supports nothing" — write `["none"]` for that. **A declared list means
exactly that list, `none` included**: on the two OpenAI rails `none` leaves kloop
as an ordinary wire value (`"effort": "none"`) that a model can reject like any
other, so exempting it would wave through the one value the list was written to
exclude. A model that should be allowed to stop reasoning lists `none`.
`/effort unset` is a different thing and no list gates it — it sends no effort
field at all, so there is nothing for a model to accept or reject. The list has a
second use: it is also what the route picker offers, so a level left out of the
declaration stops being "one day `/effort xhigh` is mysteriously refused" and
becomes a row visibly missing from a list.

### Request-time reduction (plan 200)

Offload only judges a result when it is recorded, and compaction only acts near
the window, so between them a 25000-char `read_file` rode every request of a
long task long after the model was done with it. `core/src/request_reduction.rs`
closes that gap **in the request, never in the history**: before each sampling
request `History::request_view` swaps some old `ToolResult` texts for stubs.
`items`, the session file, resume and fork keep every byte; only result text
changes, so ids, error flags and message/block order — and with them
tool_use/tool_result pairing — cannot break. 请求视图在 `sample_with_retry` 之外每轮只构造一次；同一请求的最多 10 次尝试发送相同字节。

**The prompt cache is a constraint, not a cost to weigh.** All three rails cache
the request prefix, and any changed byte re-bills everything after it. chord,
the design this follows, trades cache for size with an amortisation gate
(`saved × 30 ≥ 9 × rewritten tail`); kloop does not trade at all (user decision,
2026-09-24): **a new stub lands only when the cache is already cold**, and a
stub once sent is sent byte for byte from then on (kept by `tool_use_id`, even
if its reason stops holding). Cold means one of: this (provider, endpoint,
model) has not been asked anything by this history; it has been idle past its
TTL — 5 minutes on Anthropic (the ephemeral default kloop sends), an hour on
the two OpenAI rails (their cache lasts "up to an hour", so only past that is it
certainly gone); or compaction just rewrote the history
(`replace_all` resets the state). A `/clear` is a new session and a new
History, so it starts cold anyway. Between those moments proposals simply wait.
The cost is that a long unattended run may never go cold and leans on
compaction as before; an interactive session goes cold whenever the user stops
to think.

What is stubbed (thresholds are chord's, bytes read as chars — tune from
dogfood): `read_file` over 3000 chars once **stale** (a later successful
`edit_file`/`write_file`/`notebook_edit` of the same normalized path) or
**superseded** (a later successful read covering its lines) — a still-valid read
is never stubbed; `grep`/`glob` and `bash`/`powershell`/`bash_output` over 3000
chars at age ≥ 2; anything not built in (MCP, web) and `call_tool` over 1500
chars at age ≥ 3; a failed call of any of these at age ≥ 4. Age is the number
of assistant messages after the result, so parallel calls share it. Everything
else — `skill`, sub-agent results, answers, edits' own results, image-bearing
results, offload previews — is never touched. Validity is judged **from history
alone**, never the disk, so resume re-derives the same answer; external changes
are `remind_changed_reads`' job. Each stub keeps what lets the model continue
without the original (read: path, line range, size, why; search: up to 20 file
names and the line count; shell: the last 20 lines ≤ 1500 chars; external: the
first 500 chars) and points at the original, written through the offload
store's `off-*.txt` naming so the permission/sandbox exemption above covers
it. A stub is a pure function of the result and the call — nothing time-relative
in it. If the original cannot be written the result goes out whole, as with the
round budget.

An identical `grep`/`glob`/external call issued after its stub was sent means
the stub cut too deep: the new result is exempt for good (the old stub stays —
changing it would rewrite a sent prefix). A repeated shell command is not such a
signal (test suites are re-run all the time), and a repeated read is already
handled by "superseded".

**Stubs are recorded before they are sent.** Each new stub is appended to the
session file as a `request_stub` line first, and only a stub that reached the
file is used — otherwise the result goes out whole this time (a write failure
already stops the session file for good, so there is nothing to redo later).
Without it, a session resumed inside the TTL would send originals where the
provider holds stubs, and pay a cache write for the whole tail; with it, a
resumed session sends the same bytes and writes no original twice. A resumed
session uses its file's mtime as the time of the last request — never earlier
than the real one, so idleness is not overstated. Recall exemptions are not
recorded; they follow from the stubs and positions, and are worked out again.
A rewind (`History::branch`) keeps the live request reduction state because the
branch shares the cached prefix. It writes stubs frozen after the cut for results
before it to the branch's file, so a later resume sends the same bytes. Sub-agents
have their own histories and therefore their own state. The token estimate
needs no change — its anchor is the provider's count of the reduced request —
and `/context` sizes history as sent. The summary request that compaction makes
still reads the unreduced history. `[context] request_reduction = false` turns it
all off; since history is untouched, the next request is simply whole again.

## Session persistence (Phase 2, second slice)

### Where sessions live

Sessions are global and partitioned by project, not stored below the working
directory (`crates/core/src/session_store.rs`):

```
~/.kloop/projects/v1/{project-id}/
    permissions.json      durable project approvals
    project.lock          cross-process project-label update lock
    project.json          the partition's label, atomically replaced and pretty:
                          version, project_id, anchor — plus granted_at when
                          a human answered yes here
    sessions/{id}.jsonl   transcripts, including `{parent}-{agent-*}` sub-agents
    offload/              off-*.txt and background shell bg-*.out
    memory/               project memory, one {name}.md per entry (plan 307);
                          created on its first write
    program-runs/         run_program artifacts (RunStore anchors on offload's
    workflow-runs/        parent, so run state follows the session store)
```

`{project-id}` is the `ProjectId` the durable permission store already uses,
derived from the **Git common directory** — so every subdirectory and every
linked worktree of one repository shares a single history, and
`--list-sessions --all` can enumerate every project on the machine. A cwd-local
layout cannot answer "show me all my sessions": a transcript is only findable
from the exact directory that wrote it. `project.json` labels the partition
with the path it was named after, so cross-project listings print real
directories rather than digests.

项目与工作区身份对规范路径做带域隔离的 SHA-256，取摘要前 128 位，以固定 25 位全小写
Base36 编码，分别加 `p1_` / `w1_` 前缀，目录名共 28 字符。
只使用小写字符，避免在不区分大小写的文件系统上引入额外别名。
不读取或迁移旧格式目录。`project.json` 的标签与信任时间更新
共用 `project.lock`，在锁内读改写，再以排他创建的临时文件原子替换，避免多个
实例丢掉对方刚写的 `granted_at`。

分区目录不能是符号链接。项目存储（`permissions.json` 与信任记录）用目录句柄逐级打开，
读写和标签写入都不跟随链接。会话存储和项目记忆不走句柄，而是在创建/读取前按路径检查：
`ensure_with` 在写 `project.json` 之前拒绝符号链接的分区，否则启动会把链接目标的标签
改写成本项目，连同对方的 `granted_at` 一起带过来；记忆存储在读写时同样拒绝符号链接的
分区和 `memory/` 目录。在 Unix 上，三处遇到目录符号链接时报同一句话（`paths::shell_path`
渲染，家目录缩成 `~/`，含空白或 shell 元字符的路径整体加引号）；Windows 上 `shell_path`
返回原生路径，项目存储也不会生成这条逐项修复提示。会话/记忆的检查是路径检查，检查与
打开之间目录被替换的竞态不在覆盖范围内；项目存储用目录句柄，不受这条路径竞态影响。
会话/记忆对 `projects/v1` 等更高层祖先仍按路径解析。

所有 Git 调用都经 `crates/core/src/git.rs`：统一加 `-C <目录>`，清掉从 hook 或
包装器继承的仓库选择变量（`GIT_DIR`、`GIT_WORK_TREE`、`GIT_INDEX_FILE`、
`GIT_COMMON_DIR` 等），并固定 `LC_ALL=LANG=C`。worktree 生命周期、启动时的分支与
status 快照、TUI 分支、scheduler 分区都用这个入口，不再各自拼环境或重复解析 cwd。
需要屏蔽用户全局/系统配置的身份探测走 `hermetic_command`；worktree 变更与快照走
`command`，保留用户自己的 Git 配置。一次启动只 `WorkspaceIdentity::resolve` 一次
cwd，会话分区、权限层、信任询问与 scheduler key 共用同一份身份。

That label is **written once and never rewritten while it still agrees with the
project it names**, and the anchor is why that is safe: the `ProjectId` is a
hash *of* the anchor, so the anchor a launch resolves is the same one an earlier
launch wrote, and there is nothing to update. The rule is "leave a label that
already names this project and this anchor alone, byte for byte" — absent,
unreadable, another project, or another anchor is replaced, so a damaged label
repairs itself. This is what lets the trust grant live in the same file as the
label (see Workspace trust below) without either writer erasing the other. A
repair carries a grant forward rather than dropping it — that field records a
human's answer, which this writer never observed — and that much
read-modify-write still needs no lock: nothing acts on the field, so the worst a
race can lose is the note, never the decision.

Consequences worth knowing:

- the partition directory is shared with the permission store, which refuses to
  open one that group or other can reach, so every level is created `0700`; the
  label file is `0600` for a sharper reason than tidiness — the CLI's grant
  reads that file through the same permission check before writing into it, so a
  world-readable label would make the grant fail;
- `~/.kloop` is denied read and write inside the sandbox — it holds the provider
  credential and every project's transcript — **except** for spilled tool output,
  carved back out as the whole `offload/` directory. The sandbox has no
  file-name rule, so the name rule (`offload/off-*.txt`, `offload/bg-*.out`)
  lives in the permission gate above it, which refuses first — `offload/` holds
  nothing else, which is what makes a directory-wide carve-out harmless here. The
  carve-out is read-only: writes stay denied with the rest of the
  store, and the deny/allow pair is emitted in that order because seatbelt takes
  the last matching rule. Read and write are denied *together* on purpose, and a
  test holds that pairing for every denied path: denies match by path, so a shell
  that could still write inside the tree would move a file out and read it under
  its new name. In-process readers are unaffected (`read_file`,
  `bash_output`), and a background shell's output file is opened by the parent
  and inherited as a descriptor;
- `--resume`/`--fork` stay inside the current project. An id that belongs to
  another one is refused by name (`session 'X' belongs to /path; run kloop
  there`) rather than adopted into the wrong repository. `thread/resume` does
  search every partition, because a thread pins its own cwd at `thread/start`
  and carries only an id afterwards;
- `--mock` is hermetic — it resolves neither HOME nor Git — so it keeps an
  unpartitioned store at `<cwd>/.kloop/{sessions,offload}` and never writes
  into a real project's bucket. It is the only mode that keeps session state
  in a `.kloop` directory below the working directory; everything else under a
  project's `.kloop` is a managed worktree (`worktrees/`) or input kloop never
  creates (`rules/`, `skills/`, `commands/`). None of it is a secret, which is
  why the read gate passes a project's `.kloop` whole and guards only the
  private `~/.kloop`.

`crates/core/src/rollout.rs` 保留追加写入器及公开门面；`rollout/line.rs` 定义
JSONL 行、快照与错误的序列化表示；`rollout/validate.rs` 负责完整行读取、格式版本、
信封链、provider 路由与消息来源校验，以及单次解析重放；`rollout/sessions.rs`
负责只读检查、显式恢复、配对修复、fork、摘要与目录查询。实现子模块均为私有，
原有 `rollout::` 公开路径不变；读取入口仍沿用各自原有的校验与写入边界。

Every session is persisted to `{project store}/sessions/{id}.jsonl`,
one JSON line per recorded message or
provider-usage record, written through as the history records — so a killed
process loses at most the line being written. The file appears at startup: it
is created empty, with create-new, as the one step that picks the id, so a
concurrent process that picked the same timestamp fails that create and moves
on to the next suffix instead of sharing the file. A writer that never gets
past its opening preamble — the
`session` and `provider_route_initial` lines — **removes the file again when it
is dropped** (plan 115): launching kloop and quitting without a word leaves no
session, and cannot beat the last real conversation to `--continue`. Only a file
that writer created is ever removed, and only while it holds nothing else — a
resumed or forked session's file is never touched. On Unix the writer leases the
transcript itself (plan 251) — `flock` is advisory, so readers that never take it
are unaffected — and no sidecar is ever created. Reads, truncation and appends
go through the transcript handle that lease owns, never through the path, so an
unlink followed by the same id being reused cannot move this writer's bytes into
the new owner's transcript; the empty file is unlinked while the lease is still
held, and a failed unlink leaves it in place rather than retrying after the
lease is released (another process could have reused the id in that gap).
Windows
`LockFileEx` is mandatory — a second handle, even in the same process, cannot
read the locked bytes — so there the lease is a sidecar `.lock` and the
transcript stays readable by `thread/read`, `thread/list` and forks; all I/O
still uses the transcript handle, and an empty session removes both files.
A writer that fails to acquire the lease removes nothing: the file then belongs
to whoever won it. A preamble-only file a
hard kill leaves behind is an empty session rather than a corrupt one: its
timeline may not have its initial route yet, which replay accepts as long as no
history message or usage line needs one, and the first turn writes it. A file
whose **first** line is not intact is still refused instead of reading as an
empty session, so recovery can never truncate a transcript it could not begin
to read. A failed append poisons its writer for the rest of its life: the
partial `writeln!` may have left a fragment the next line would glue itself
to, and no reader can recover past that. A `provider_usage` line preserves
the actual model, operation (`sampling` or `compaction`), and all four canonical
provider-reported categories (input, output, cache-read input, cache-creation
input). It is historical transcript data, separate from the resettable context
estimate and never enters provider replay, public display events, or snapshots.
Responses 的 `responses_reasoning_removals` 行记录终态回报的推理条目丢弃原因和计数，
以及实际 provider、模型、路由版本和请求用途。普通采样、压缩和回退摘要都写在发起请求的会话，
即使没有用量报告也可记录。恢复对话时只读取该行的链式元数据，fork 保留其复制范围内的诊断。
The same append-only chain also carries recovery-only `session`
records (the canonical cwd and resolved model) and display `turn_terminal`
records (completed/max_rounds/aborted/stopped/error, positioned after a message index).
Every turn that happened writes exactly one, from the agent loop's own exits
rather than from a front end — including the two that end a turn before its
first sampling request — so a transcript always says why the turn stopped; a
slash-command line is not a model turn and records none. Neither does a turn
interrupted before the model produced anything: it writes no line at all, not
even `aborted` (see **A turn that never happened** below). Error terminals add an internal typed
provider outcome/failure while preserving the protocol 1.0 status/error
projection; terminals never enter provider replay or token accounting. If a stream fails or is cancelled after visible text, that
partial assistant block and its provider provenance are recorded before the
terminal, so restart/fork keeps the replay boundary without generating a second
answer. Compaction appends a `compacted` marker line carrying the
full replacement history (the codex rollout pattern): the file stays
append-only and auditable, replay swaps in the replacement and keeps reading,
and superseded terminal indices are discarded with the replaced history.
A `request_stub` line records a tool result that requests carry as a stub
from then on (see **Request-time reduction**). Like `provider_usage` it is not
part of the conversation — replay leaves the messages alone and collects the
stubs beside them — and a `compacted` marker voids every stub before it.
A `tool_started` line (plan 204) records that one call is about to run: it is
written after every gate (hooks, permission) has passed and nothing below can
refuse the call, and only for a call that **may have side effects** — one that
is not concurrency-safe, plus `run_agent`/`workflow`/`run_program`, which are
batched as safe but whose children write and run things all the same. Reads go
unrecorded: repeating them costs nothing, and they are most of every concurrent
batch. The session file belongs to the turn's `History`, which the tool
dispatcher cannot reach, so the call sends its id to the turn over a channel
and waits for the acknowledgement; the rollout therefore says "started" before
the effect can begin, never after. It is the one line that is `sync_data`'d:
every other line is written but left in the page cache, which survives a
process kill and loses only a power cut's worth of tail, whereas a lost
`tool_started` would err toward danger — it would tell the model that a call
that may have acted never ran. Replay never puts it in the conversation; only
pairing repair reads it. Calls a program fires write no `tool_started` — the
program's own call is the one the session has to judge — and a sub-agent's
turn records into its own file.
An `approval` line (plan 283) records one permission question about a call, or
a memory that answered one: which door asked (`gate`, or `escalation` after a
sandbox denial), why (`hazard`, `ask_rule`, `incomplete_parse`, `uncontained`,
`outside_workspace`, `tool`, `sandbox_denied`, `escalated_before_run` — a
remembered escalation that took the call out of the sandbox before it ran, so
neither door asked), the clipped
detail, the session keys and durable rules a remembering answer would write,
the scopes offered, and the answer (`allowed` with its scope, `denied`,
`stopped`, `no_approver`, or `remembered` by a project rule or the session
cache). Memory-answered lines exist so the counts can say what memory saved,
not only what it failed to. It travels over the same per-call channel as
`tool_started` — which is why `run_one` binds that channel to the call's id,
so the gate and the bash escalation below it need not know the id — and is
written whether or not the call is from a program. A background Program keeps
calling tools after the dispatch that started it returned, taking the round's
channel with it; its questions go to the history's backlog instead and are
written before the next line the history writes. A rewind writes the backlog
into the file it is leaving and gives the branch a backlog of its own, so a
question never lands in a branch it was not asked in. Nothing on the resume path
reads it: it is for offline counting (`permissions/approval_replay.rs`, an
ignored test that replays the local corpus through the real gate). Prompts
withdrawn by a stop or cancel leave no line, and harness commands (`!cmd`, a
scheduled check) have no session channel and record nothing.

Every line carries an envelope — `id` (`{session}#{seq}`, no rand
dependency), `parent` (previous line's id, linked across resumed runs), `ts`
(unix ms). Within one file the chain is purely sequential; a forked file's
first line carries a cross-file parent (see Fork below). Unknown fields are
ignored on read (locked by test), so the format grows additively without a
version bump. A new line *type* is not additive in that sense: a binary older
than it refuses the whole file (`intact_lines` treats an unknown `type` as a
corrupt complete line), as happened with `tool_started` and `approval`.

The case additive growth cannot cover is a change that makes an older file parse
into the *wrong* meaning, so a file's first line also carries `format_version`
(`SESSION_FORMAT_VERSION`, currently 1). It takes the same first-line-only shape
as `subagent_of` and is stamped in `next_meta` rather than by each constructor,
which is what makes it impossible for a new construction path to forget; a fork
renumbers its copied prefix, so the version is re-stamped onto whichever line
became that file's first one. A reader validates it before anything else and
refuses three cases distinctly — no version, a version it does not know, and a
version on any line but the first — without rewriting the file on the way out.
Old sessions are not migrated, the same stance the route timeline already takes.

**Field names are snake_case wherever kloop owns the name** — the envelope, every
line payload, the JSON-RPC surface, and the on-disk trust and policy records.
Rust field names already are, so this is the serde default and not an
annotation: a struct that serializes to JSON carries no `rename_all` at all, and
only an enum needs an explicit `#[serde(rename_all = "snake_case")]`, to bring
its variant tags down from PascalCase. The rule follows what every reference
harness does rather than a house style — codex, grok-build and CodeWhale all
write snake_case rollouts because Rust field names are snake_case, and the two
TypeScript agents write camelCase for the same reason; translating a field name
across that boundary is the thing nobody does, and doing it is how one file ends
up holding both spellings. Three kinds of key are exempt because kloop does not
own them: JSON Schema keywords inside tool definitions (`additionalProperties`,
`minItems`), MCP wire fields (`protocolVersion`, `mimeType`, `inputSchema`), and
provider-reported payloads echoed verbatim (the four `Usage` token counts). A
flattened payload has to carry its own context in the name, because flattening
drops the object that would otherwise supply it: a route receipt lands beside
`type`/`id`/`parent`/`ts` at the line's top level, so its revision is
`route_revision` and its boundary `route_boundary` — while the same revision
nested under a snapshot's `route` object stays `revision`, and a provenance
stamp that refers to that route spells it the same way rather than inventing
`origin_boundary`.

Resume replays the file, then makes the history legal and consistent again. Read-only inspection (`thread/read`, `thread/list`, session pickers and event seeds) performs the same normalization only in memory and never changes the JSONL file:

- pairing is repaired in both directions (as in claude-code): stray
  `tool_result` blocks answering nothing are dropped, and every unanswered
  `tool_use` gets an `is_error` result that says which way the session died
  around it (plan 204). A call with a `tool_started` line anywhere in the file
  gets `interrupted: … It may have taken effect, fully or partly. Check the
  current state before repeating it. If it took effect partly, finish only
  what remains instead of repeating it.`; any other gets `not run: … Nothing
  happened; calling it again is safe.` Both sentences of the first text earn
  their place in a real-model run (plan 204 §九): the old bare `interrupted`
  was mostly rerun blind, "check" alone got it checked and then still rerun
  whole half the time, and only with "finish only what remains" did it
  complete just the missing part. A round's results are recorded as one
  message, so a crash on its third call leaves the first two unanswered too —
  they started, so they read "check first", which is what lets the model find
  out they already happened. A read that died midway reads "not run", which is
  as safe to act on. The live cancellation path (Ctrl+C) is not this: it knows
  how far each call got and keeps its own plain `interrupted`. A file written
  before `tool_started` existed reads every orphan as "not run" — no version
  check, per the no-compatibility stance;
- a torn tail (crash mid-append) is truncated to the last intact line —
  physically, before appending resumes, so the partial bytes can't merge
  with the next line and orphan everything after (read-only paths never modify
  the file, including invalid UTF-8 tail bytes). Recovery reads, truncates and
  appends through the one handle the lease locked, so the bytes it validated
  are the bytes it truncates even if the path is unlinked and its id reused
  meanwhile; taking the lease after the read would also leave a window in which
  another writer appends past the computed sequence;
- when in-memory pairing repair changes a legacy session, explicit resume
  appends one `repaired` rollout marker containing the canonical messages,
  terminal boundaries and repair statistics. The marker is replay-only metadata:
  it does not enter provider history, public protocol/events or the provider
  usage ledger. A second resume is a no-op and does not append another marker;
- offload 使用新的随机 ID，以排他创建取得文件句柄后直接写入；遇到已有文件
  重新生成，不扫描目录恢复序号。恢复历史中的旧指针不会被覆盖。usage anchor
  不持久化，第一次采样响应重新锚定；provider usage 仍在同一重放中恢复，
  后续消息行撕裂不影响已经完整写下的 usage 行。


Server and CLI client-supplied session ids are restricted to one safe filename
component; path separators, traversal forms, absolute paths, control characters
and symlinked session leaves are rejected before any session file is read or
written. Every new session — CLI start, `/clear`, a fork, a server thread —
claims its JSONL with that same create-new step, so a timestamp collision can
neither truncate nor share an existing transcript.

可写 rollout 的租约在 Unix 上就是会话文件自身的跨进程独占 flock：会话文件从不
被替换或 rename，inode 是稳定身份，所以没有 `.lock` 可累积，也没有“锁文件与
数据文件谁先删”的竞态。Windows 的 `LockFileEx` 是**强制锁**，第二个句柄（同进程
也算）读不到被锁字节，会把 `thread/read`、`thread/list` 和 fork 全部挡住，所以
Windows 的租约落在同名 `.lock` sidecar 上，transcript 保持可读；两条平台的读写、
截断都走租约持有的 transcript 句柄，空会话退出时由 writer 在持锁状态下删除
（Windows 连同 sidecar）。**没抢到租约的 writer 不删除任何东西**：它创建的文件
此时已归抢到租约的进程。恢复已有会话先锁租约再读一次，缺失的文件报错而不会被
顺手创建成空会话；校验、修复或截断都在同一份字节上进行。已有实例仍持有会话时，
第二个 writer 明确报错。只读列表、inspect 与快照不取锁，也不会为查看记录截断
文件。`StateLock` 继续服务 `project.lock`、`mcp-oauth.lock` 这类没有数据文件可
依附的旁路串行化。子 agent 的 JSONL 同样用排他创建，禁止把新历史追加到已有同名
日志。

Session ids are UTC timestamps (`YYYYMMDD-HHMMSS`, no rand/chrono
dependency; a second session in the same second gets `-2`, then `-3`);
`--resume` picks the most recently modified session, `--resume
<id>` a specific one, `--list-sessions` shows this project's sessions and
`--list-sessions --all` every project's.

`--resume` with no id opens the full-screen picker (plan 162): one card per
session — the first user prompt, then how long ago it was last written and how
big it is — with `↑↓` to move, typing to filter (case-insensitive substring over
the prompt and the id), Enter to resume and Esc to cancel, which exits without
starting anything. It asks for a viewport as tall as the list needs rather than
the whole screen, and hands the terminal back cleared, so the session banner
prints where the picker began. Raw mode and that hand-back are owned by one
guard and undone in `Drop`, so a failed draw or read — an autoresize while the
picker is up is the easy one — cannot leave the shell raw; the picker's backend
is the same `PinnedBackend` as the main TUI's, so a resize answers from the last
cursor position instead of a CPR the terminal may not reply to. Because a
`Paragraph`-only frame never sets a cursor, each picker frame then parks the
cursor on the viewport's top row: both ratatui's resize anchoring and
`PinnedBackend`'s cached answer read the last known position, and without one
the two disagree (last changed cell vs construction probe), so a resize
re-anchored the viewport at row 0 and cleared the shell output above it. Off a terminal (a pipe, a harness, a terminal
that refuses raw mode) it falls back to the numbered stdout list it used to be.
Rows are built from `session_digest`, which reads each file only up to its first
user line: replaying dozens of megabyte-sized transcripts just to label them is
what a list of 74 sessions cannot afford. A line that is not UTF-8 is skipped
like any other unparseable line, so a torn multi-byte tail cannot turn a row
into an unreadable error row and lose its lineage (which would put a sub-agent
transcript back in the picker). `--list-sessions` reads the same digest instead
of replaying every transcript, and `--continue` takes the first row that
qualifies, digesting no session behind it; the listing therefore reports the
prompt and lineage, not a message count. The server's `thread/list` needs more
(message count, cwd, last route) and must not advertise a transcript that
`thread/read` or `thread/resume` would refuse, so it reads a different,
validated summary: one full scan under the same format, parent-chain, envelope
and provider-timeline checks a replay performs, but with no replayed history and
no pairing repair. That scan runs on the blocking pool (see **Transport and read
loop**), so it cannot stall the read loop; the CLI picker never pays for it.
Native-protocol
sessions additionally restore the exact canonical cwd and resolved model that
were pinned at `thread/start`; a legacy rollout without this metadata remains
readable but requires its original `cwd` once on `thread/resume` before it is
migrated and safely resumable.

A session that is opened again — `--continue`, `--resume`, `--fork`,
`thread/resume`, `thread/fork` — starts on the route a brand-new session would
start on: `provider` and the selected profile's `model`, plus their env
overrides as they read right now. A `/provider` switch is a decision about a running conversation, so it lives
as long as that session does and does not outlive it; an in-process rewind is not
a reopen, and carries the live route onto the branch rather than restoring the
one recorded at the cut. When the route a session opens on differs from the one
it was last written on, the hop is a durable `reopened` route revision plus a
note saying where it moved, so changing the default moves old sessions the next
time they are opened instead of silently continuing to bill the provider they
were started on. The same path is what makes a renamed or deleted provider
harmless: the recorded receipt is a record of what ran, never a claim about what
is configured now, and earlier receipts are not re-checked against today's
catalog at all. Reasoning the new rail cannot replay is dropped from the request
view (`continuity: filtered`), exactly as after an explicit switch, while the
canonical transcript keeps it. A session that stopped after its preamble has no
timeline to hop from: opening it writes the initial revision instead, exactly
like a fresh session. The CLI and the server share that branch — the CLI used to
call adopt unconditionally and refuse to open such a file.

### A turn that never happened

Someone sends a message, sees the typo, and hits esc. Recording the message
when the turn *starts* leaves that typo in the session forever, unanswered and
in front of the model on the next request. So a turn's input is **staged**, not
recorded: it rides the request view and the context estimate, while `messages()`
— the view compaction, the rollout and the transcript work from — does not see
it. The first write that has to order itself after it commits it, at the write
entry point rather than in the callers, which is why `drain_inbox`'s steering
messages can never land in front of the message they steer. Two writes
deliberately do not commit: `replace_all`, because compaction's replacement was
computed from a `messages()` that excluded the staged input and committing
first would replace it away (it belongs after the summary, being the newest
thing in the conversation), and `record_provider_usage`, because compaction
records one between computing that replacement and installing it — the agent
loop commits explicitly when it accepts a round instead, which keeps a turn's
usage line behind the message that paid for it.

A turn that ends `Aborted` with its input still staged therefore did not
happen: `items` are untouched, the session file gains no message and no
terminal line, and the input goes back to the front end — the TUI drops the cells it
echoed and refills the composer, the server discards the turn from its
snapshot. The one line it can leave is a `request_stub`: the request did go
out, and the provider may hold its prefix, stub included — so that stub is
recorded like any other, and it carries nothing of the input or of the turn.
Two interrupts stay on the recorded path. An `Error` is worth keeping
("I asked this and it broke" is history, and a failure line with nothing in
front of it reads as a failure from nowhere), and an interrupt with steering
already queued keeps the message that steering answers.

That test is about the turn's *input*, not about whatever else the turn staged.
A pre-turn hook's stdout is staged behind the input — the model sees it in the
request, the timeline never sees it, and it is committed or dropped together
with the turn. So "something is staged" alone does not mean "the turn never
happened". Both inputs a front-end can send — the user's text and a `/name`
skill's expanded prompt — go through the session driver, which stages them; a
turn whose staged input produced nothing is the turn that did not happen. A
delivery turn records scheduled prompts and background results when it drains
them, before the request that carries them. An interrupt still records the
turn's terminal. A hook context staged for an interrupted turn is
dropped either way; left behind, it would ride in front of the next turn's input
and be handed back as that input when the next turn is interrupted.

The test is what reached the stream — `blocks`, accumulated text and
accumulated reasoning all empty — not what survived into history. Unsigned
reasoning is dropped on the way in, so a round can record nothing at all after
two minutes of visible thinking, and that is not a turn that never happened.

### Fork (and rewind)

`--fork <id>#<seq>` branches a new session off an existing one at line
`#<seq>` and continues there (`--fork <id>` forks at the end). This also
covers rewind: fork your own session at an earlier point and take the other
road — cheaper than an in-place rewind mechanism, and codex upstream is
deprecating its rollback API in favor of exactly this.

Mechanics (the shape both references converged on — cc's `/branch` and
codex's `thread/fork` both copy, neither replays across files):

- the kept prefix (`#1..=#<seq>`) is physically copied into a brand-new
  session file, re-enveloped under the new stem with timestamps preserved;
  the source file is never touched;
- the fork's first line carries a cross-file parent — `{source}#{seq}` —
  as lineage metadata only; replay stays single-file, so `--resume` works
  on a fork unchanged and forks can be forked again. `--list-sessions`
  shows the lineage as `[forked from {source}#{seq}]`;
- a cut is legal only where the kept prefix ends a complete exchange (the
  next line must start a fresh user turn — cc's `/rewind` whitelist rule;
  a rewind's branch summary, below, is not one), which makes splitting a
  tool_use/tool_result pair impossible by construction; an illegal cut
  lists the legal points near it;
- a compacted marker inside the prefix replays as usual; a cut at a legal
  point *before* one forks the raw pre-compaction history, which never
  left the file;
- offload files are shared across branches (pointers are copied text; the
  dir-scanning counter already prevents clobbering);
- usage records in the kept raw prefix become the branch's baseline, while
  records after the cut remain only on the source; the branches then accumulate
  independently. Context anchors still reset and re-anchor after the fork.

Server mode exposes the same mechanism as `thread/fork {thread_id, cut?}`
(omit `cut` to fork at the end): it copies the prefix, restores the source's
pinned cwd/model, spawns the fork as a live thread, and returns
`{thread:{id,cwd,model,resumable}, message_count}` so the client can
`turn/start` on it right away. The source may be dormant or active-and-idle;
a fork is rejected while its turn is running so an in-flight exchange cannot
be copied before its terminal record closes the prefix.

In the TUI, **Ctrl+R** (when idle) opens a rewind picker: it lists the turn
boundaries the session can rewind to — each previewed by the user message it
would drop — and Enter forks at the chosen point *in place*. Unlike `--fork`,
you don't leave the process: History swaps onto the branch and the transcript
rebuilds to the earlier state. The branch is a new session file, so it runs as
a new session — the same seam as `/clear` (see **Slash commands**): new id,
fresh session state, the old session's background work stopped. The id matters
beyond the file name: the compaction summary's transcript pointer, the prompt
cache key, sub-agent file names and the scheduler's owner all read it, and
before plan 205 a rewind left them on the parent. The fresh file observations
mean a file read before the cut must be read again before it is edited. The
next message continues the new branch; the old one stays on disk,
forkable/resumable, and holds the abandoned turns in full. Esc cancels. The
picker's points are exactly the cuts `fork_session` accepts, so a selection can
never be rejected. Rewind is idle-only — a running turn owns History (Ctrl+C
first). The orchestration lives in core (`rewind::rewind`) and the TUI swaps
in the Config and History it hands back — the split `/clear` has. The live
route is carried onto the branch as one `reopened` revision; if that write
fails, the branch stays on the last route its own timeline records (and a note
says so) instead of on the live route, whose revision the branch never
recorded — stamping it onto later messages would make the whole branch fail
provenance validation on the next resume.

**A rewind does not undo anything on disk** — kloop keeps no file snapshots.
The files the abandoned turns changed stay changed while the branch's model
remembers the workspace as it was at the cut, and its fresh `FileState` means
plan 197's changed-file reminder does not fire for them either. Pressing `s`
instead of Enter (plan 210) closes that gap for the price of one request:
before anything is swapped, what the live History has past its longest common
prefix with the branch — by content, so after a compaction the summary and
anchors go out too, repeating a little of what the branch holds — is
summarized through compaction's request path (same system prompt, no tools,
shrink on overflow, transient retry; like `/compact`, the compaction breaker
is neither consulted nor charged), under an instruction that the abandoned
requests are not current ones — a rewind is so often the user retracting one.
The runtime then appends the files the abandoned turns wrote with
`edit_file`/`write_file`/`notebook_edit` (calls that did not fail; what a
shell command wrote is the summary's to name) and the *old* session's
transcript pointer, and records it on the branch as one
`Injected::BranchSummary` message, with its usage
(`UsageOperation::BranchSummary`) on the branch's ledger. Files only read are
not listed: the branch has to read them again anyway. The summary is not a
turn, so the branch's next rewind point is the user's next message and
rewinding there keeps it. The wait is busy like a slash command: Esc cancels
the whole rewind (the branch file just forked is deleted, nothing else
changed; Enter is the way to rewind without a summary), and Enter keeps the
draft rather than steering it into the session being left. A failed summary
does not stop the rewind: it lands without one, and a note names the old
session file. `--fork` and `thread/fork` do not offer it — they abandon
nothing, since the source stays resumable.

### Sub-agent sessions

A sub-agent the `run_agent` tool spawns (synchronous batch or `background: true`)
writes its own session file next to the parent's, so its full transcript is
auditable — the parent's tool_result keeps only the sub-agent's final text,
while the file records every tool call it made. Both references converged on
this (cc's `subagents/agent-<id>.jsonl` sidechains, codex's one rollout per
child thread); kloop keeps its flat, single-file layout rather than cc's
nested dirs or codex's SQLite `thread_spawn_edges`:

- 子 agent 文件为 `{parent id}-{agent-*}.jsonl`，名字保留父子关系；随机 agent ID
  避免实例间重复，JSONL 排他创建进一步拒绝复用已有日志；
- its first line carries `subagent_of` = `{parent id}#{seq}` of the parent
  turn's assistant line that made the spawning `run_agent` call — a *line-level*
  back-pointer (finer than either reference's session-level link), independent
  of the fork `parent` field since a sub-agent history is wholly its own (no
  prefix copied);
- lines are written through live as the sub-agent records them, so even a
  `stop_agent`-cancelled child leaves its partial transcript on disk;
- `--list-sessions` shows sub-agent sessions labelled `[sub-agent of …]`, but
  the default `--resume`/`--continue` picker skips them (they are reachable
  only by explicit id) — matching cc hiding sidechains and codex's source
  filter, while still keeping them visible for audit. The picker also skips a
  session that replays as an empty conversation (plan 115), so a shell left by a
  hard kill cannot win `--continue` on recency; `--list-sessions` still reports
  it, being a diagnostic view of what is actually on disk;
- the parent's `run_agent {background:true}` reply names the child's session log so
  a human reading the parent transcript can jump to it. A parent with no
  session (`--mock`, tests) leaves the sub-agent in memory, as before.

## Workspace trust

Before any front-end reads the working directory, an interactive launch asks
once per project whether this directory is trusted (`crates/cli/src/trust.rs`,
plan 193): a raw-mode two-option list — `No, exit` / `Yes, I trust this
directory` — with the exit preselected, so a stray Enter is the safe answer.
Arrow keys move, Enter settles, and Esc / Ctrl+C / an unreadable terminal all
mean exit. A terminal that will not go raw falls back to a one-line read with
the same default. Answering no exits with status 0.

**The answer is the project's own directory** under the private state root,
`~/.kloop/projects/v1/<ProjectId>/`: nothing but kloop creates it, so its
existence means this machine's owner has already run here — whether it holds a
grant record, transcripts, or durable approvals. That is what keeps the
question a one-time event instead of something every project predating it would
meet, and it is why answering yes writes the partition's own label
(`project.json`) with `granted_at` in it: creating the directory is the point,
and the record is what a human finds later when they wonder where the grant
came from. No reader acts on that record — the anchor beside it is read back
(for cross-project listings), the grant is not — and the label is written once,
so an ordinary start leaves a file that already names its project alone, while a
repair of a damaged one carries the grant forward (plan 196). That is what lets
the grant and the anchor share one file with no lock between them. A label without `granted_at` is a project nobody was ever asked
about: a `--headless` or `--serve` run created it, and those are trusted by
whoever launched them. Revoking is deleting the directory. Trust is not a rule,
which is why it does not live in the rule table beside it.

The question exists because kloop's *policy* surface is closed to the
repository but its *instruction* surface is not. Permissions, hooks, MCP
servers and the sandbox come only from the one private `~/.kloop/config.toml`
(plan 46 deleted cwd config), so a hostile checkout cannot move the gate. It
can still steer the model: `AGENTS.md`, `.kloop/rules/*.md` and
`AGENTS.local.md` ride into the system prompt (those three names and no others
— there is no `CLAUDE.md` fallback in the discovery layer), the project's own
skills are model-activatable, and a skill body's `` !`cmd` `` inline really
executes. Since the contained-writes layer
below, an in-cwd file write does not stop for a human either.

Each interactive launch also prints a full-width rule before anything else, so
several kloop runs in one scrollback are told apart at a glance.

The answer is keyed by `ProjectId`, so a Git project is trusted once for every
subdirectory and linked worktree, and a plain directory is trusted as itself
(`WorkspaceIdentity::resolve` gives a directory-domain id when there is no Git
repository). A record that is missing, unreadable, unparseable, version-bumped
or stamped with another project reads as untrusted and the question comes back.
When the identity itself is unavailable (a broken Git probe), the question is
asked every time and the prompt says the answer cannot be remembered.

`--headless` and `--serve` never ask: they are started by something that
already made that call, and whoever launches them owns it. `--mock` is
hermetic and never touches the durable store, and a non-TTY stdin has nobody
behind it. Switching cwd mid-session through the worktree tool does not re-ask
— that call is a `[existing worktree]` hazard and is approved on its own.

## Permissions (Phase 2, third slice)

Every tool call passes a layered gate before executing
(`crates/core/src/permissions.rs`), shaped after claude-code's permission
pipeline, with the bash analysis ported from codex's `shell-command` crate:

```
global deny → sensitive-read/write hard block → plan-mode read-only gate → bypass →
safety checks → global ask → session scheduler controls → sandbox auto-allow →
read-only self-verdict → contained writes → project allow → WorkspaceId-scoped session
cache → ask the user
```

`permissions.rs` 保留公开类型、门面和完整 `impl Permissions`；管线与审批、升级、
模式切换的顺序集中在同一处。`permissions/rule.rs` 负责规则语法与 allow/deny/ask
的匹配，`policy.rs` 持有全局约束、项目策略与工作区会话状态，`facts.rs` 采集调用的
shell、路径和危险特征，`argv_roles.rs` 持有各命令的参数角色表，`describe.rs`
构造审批记忆载荷与展示文案，`verdict.rs` 定义门交出的执行约定。规则匹配读取
调用事实，项目策略复用规则匹配；事实模块不依赖 `Permissions`。所有原有公开路径
由父模块保留，内部状态与帮助项仅向实际调用者开放。

**只读判定的第二个来源**（plan 303）：外部 source 工具默认不因自己的声明免问。MCP
目录把服务器声明的 `readOnlyHint`/`destructiveHint`/`openWorldHint` 作为
`SourceApproval` 交给门：标注只用于审批卡提示；只有服务器配置了
`trust_readonly_hint = true`、工具声明 `readOnlyHint: true` 且没有声明
`destructiveHint: true` 时，`CallFacts::trusted_readonly` 才让第 9 层只读自判回答这次
调用。deny 规则、敏感路径、hazard、显式 ask 与 plan 模式仍在它之前判定：plan 模式只认
kloop 自己判定的只读集合；标注冲突时继续按普通外部工具的权限规则判定。
审批读取的是分发时冻结的来源槽位与版本，不按名称重新解析来源；标准化的全名可能被多台
服务器拼成同一个，重新解析会把别家的标注借给这次调用。取标注时若发现版本过期，
调用在进入权限门前报错，避免为已失效的调用询问或保存授权。执行在审批等待之后仍复核同一个版本。

**门判定一次，执行照单执行**（plan 266）。分发入口把一条 bash 命令解析一次
（`BashFacts`，随调用下传），并发分批、权限门和执行读同一份事实；门对每一次放行
同时产出一份 `Verdict`：进不进沙箱（`Contained`/`Escalated`/`None`）、是否依赖沙箱
保护字面正文（`Required`/`Clear`/`Unchecked`），以及审批带回的提示。执行层不再自己
判断升级记忆或保护要求：`Escalated` 就是跳过沙箱内的尝试，`Contained` 就是用
workspace 策略，`Protection::Required` 在第一次不带沙箱的启动前拒绝。后台 bash 没有
拒绝后重跑的循环，门的 `Verdict` 对它是 `Contained`。

**deny 始终优先于 allow 与 bypass**。`bypass` 是用户显式选择的免审批模式：
危险命令、仓库内部写入的确认、显式 ask 规则、复杂 shell 脚本和主动脱沙箱都不再弹权限审批。
普通调用仍使用已配置的 OS 沙箱；只有调用主动脱沙箱或失败后升级才脱离沙箱。
Credential-bearing/read-sensitive
paths are an even earlier hard boundary: `read_file` refuses them, grep/glob filter
them before reading, and Bash checks literal plus canonical paths before
sandbox/read-only/bypass. 名字只有一份（`permissions/sensitive.rs`）：凭据目录
（`.ssh`、`.gnupg`、`.aws`）、kloop 目录名 `.kloop`、rc 文件与 `.env*` 的判定同时供路径检查、
Bash 原文扫描、递归搜索、glob 拼写与沙箱凭据根使用。
已识别的凭据与 agent state 写入同样在审批之前硬拒绝，覆盖原生文件工具、重定向和
角色表中的输出；保留字面、规范路径及未知词中的已知敏感分量。已定位但词值未知的
写目标也硬拒绝；仅因执行未建模而保留的未知写效果仍用于显式 deny/ask，
不据此宣称完整文件隔离；实际沙箱的保护范围另行核验。
`.kloop` 的读取分两种（plan 271）。凭据、OAuth token 与所有项目的转录只在私有状态根
`~/.kloop`；项目里的 `.kloop/` 只放 worktree 与 rules、skills、commands，没有秘密。读取时
**能证明**不是私有状态根的 `.kloop` 整个放行（里面的凭据名、嵌套的 `.kloop` 照旧再判）；
`~/.kloop` 和证明不了的一律按名字硬拦，只豁免溢出文件与 worktree。证明的条件：拼写的落点
可信——原生工具解析出的物理路径；或 Bash 只读命令里的绝对拼写，cwd 已知时也包括相对
拼写（会写或未知的命令、`git` 可能自带 `-C`、`bwrap --bind` 一类换目录换根的选项，不算）；
拼写里没有 `..`（词法归一化会先消掉它，可能跨过符号链接；Bash 拼写另按物理落点再判一次，
只会多拦）；Windows 上有根无盘符的 Git Bash `/c/…` 不算——并且目录真实存在、与
`~/.kloop` 不是同一个文件（按 dev+inode 比，firmlink、bind mount 也认得出）。glob 分量能
拼出 `.kloop` 时看父目录下的 `.kloop`。`~/.kloop` 里不开放任何条目：任何能读的目录都会
变成跳板——`cd ~/.kloop/skills && cat ../config.toml`、`ln -s` 再走 `..`——之后的拼写里
不再出现 `.kloop`，按名字永远拦不住。写入不分位置，只豁免 worktree；Bash 里会写的命令
本就不定位，`cp x .kloop/rules/` 在读取门就按名字硬拦。原文扫描按名字认 `~/.kloop` 与
`/.kloop/`，逐 token 中和 worktree；只读命令里已证明落在项目 `.kloop` 的词（含读重定向）
按字节范围抹掉后再扫；数据与输出角色不能删除敏感目录的原文证据。
迭代记录：首版只认私有状态根、证明的方向反了（证明不了就放行）；第二版按 `.kloop` 下
第一层条目判，留下了 `~/.kloop` 里的跳板。两版都在审查中被具体输入推翻，见 plan 271。
Bash 的判定按“访问方式 × 路径类别”两轴：`.git` 是仓库
内部，元数据访问（`ls`、`stat`、`du`、`tree`、`find` 的 stat/列目录）不算
读取，只有内容访问（`cat`、`grep`、`sed`、解释器等；未识别命令默认按内容访问）
才硬拦；`~/.kloop`（及证明不了不是它的 `.kloop`）、`.ssh`、`.gnupg`、`.aws`、`.env*`
和 rc 文件是凭据或 agent state，元数据访问也硬拦。元数据判定按命令的真实选项解析：du 的 `-X`/
`--exclude-from`/`--files0-from` 无论独立、组合（`-sX`）还是附着（`-XFILE`）
都算打开文件；tree 的 `-o`/`--outfile` 和 find 的 `-fprint*`/`-fprintf`/`-fls`
是输出文件，进入写入规则；凭据和 agent state 输出硬拒绝，仓库内部输出逐次确认，
不算内容读取。tree 的 `-R` 会在每层生成
`00Tree.html`，仍作为未建模执行形状保守检查。tree 的
`--fromfile`/`--fromtabfile`/`--gitignore`/`--gitfile`/`--infofile`/`--hintro`/
`--houtro` 读文件，find 的 `-files0-from` 读文件，按内容访问处理。这些
开关只按实际作为选项消费的位置计算：被 `-I`/`-P` 等操作数吃掉的 token
（`-I -old*`、`-I --gitignore`）是模式，`--` 之后同样不再当选项。tree 的未知
选项（长或短）一律不计为只读调用：未知长选项可能带操作数并吞掉后面的 `--`，
把 `-o` 重新暴露成写入开关。
`find`/`grep`/`rg`/`du`/`tree` 参数按角色检查：完整识别参数语法和访问方向时，
匹配谓词与字面量参数（`-name`/`-path`、`-g`/`--glob`、`--exclude`、`-I` 等）
才免于被当作读取目标；支持 find 的括号、否定、与/或、隐式与和多个模式，以及
grep/rg 的 `-e`/`--regexp` 与 `-f`/`--file` 两种模式来源。搜索根（含 BSD `-f`）、
模式文件（`-f`/`--file`）、`--ignore-file`、`--exclude-from`、`--files0-from`、
`-newer`/`-samefile` 的参考文件等仍走原文与规范路径检查。`tree --fromfile` 是
无参数开关，启用后所有位置参数仍作为输入路径检查，不消耗其后的选项或 `--`。
附着在 `--opt=value` 或 `-Xvalue` 里的值按命令支持的语法与角色处理；tree 的
`-L<n>` 只消费开头的十进制数字，其后只认可已知无参开关（如 `-L2a`、`-L2h`、
`-L2U`）；后缀含带操作数的选项或未知字符时，整条调用退回逐参数检查。其它带
操作数的短选项若后面仍有字符也退回全查，避免把 `-Ia` 误当成附着模式。
`echo`/`printf` 的参数只是文本，
不参与路径检查。未知命令、缺参、不完整表达式或未建模的执行/写入动作退回逐参数检查；
元数据命令的未知选项逐值按元数据路径检查，其他未知选项按内容访问保守处理。
`grep`/`rg` 带执行效果的形式不消费角色豁免；`sed`/`awk`/解释器的程序文本继续整体扫描。
Bash 原文的敏感目录 needle 仍优先，数据与输出词也保留；对边界明确、带引用
分隔符的 `cat` heredoc 写固定文件，可只跳过
正文中已确认由实际 macOS 策略保护的 home 凭据路径。每处命中都要落在当前 home 的
`.ssh`、`.aws` 或 `.gnupg` 根内，并核对原文与规范路径的读写拒绝、根自身的符号链接
和读取 carve-out；`..`、相对路径、其它用户路径、保护外 needle 与覆盖不明都保留拒绝。
不解析 Rust/Python 字符串、不推算生成程序的文件访问；后续代码的边界由相同 OS 策略承担。
无沙箱和未支持平台保持原文保守扫描，`.kloop`、`.git`、rc 文件与 `.env*` 不属于该例外。
递归搜索（`grep -r`/`rg --hidden` 一类）按命令自己的选项簇判定是否真的递归：grep 的
`-rn`/`-Rl`/`-d recurse`/`--directories=recurse` 与 rg 的 `-uu`/`-.`/`--unrestricted`/
`--hidden` 都算；夹了未收录选项、选项簇解析失败时，仍按同一组拼写复核（`rg --no-config
-.` 不会因为多一个选项丢掉递归证据）。搜索根只取位置参数：`-f patterns.txt` 是模式来源
而不是根（`rg -uu -f patterns.txt` 仍然搜 cwd）；没有路径参数才在 cwd 下递归，明确给了
普通文件就只读那个文件，不能拿 cwd 顶替。根自身或祖先落在敏感目录下、根把私有状态根
`~/.kloop` 包在里面（子项只看一层，`grep -r … /Users` 靠这一条），或根的直接子项里出现
凭据名字（含 `.env*`）就硬拦。直接子项是 `.kloop` 时按上面的证明判：项目的（用过
worktree 的仓库根上的 `grep -rn`）放行，证明不了的拦。`.git` 不在这份递归名单里：否则
任何仓库内的 `grep -r` 都要被拦，而 `.git` 的内容访问由路径参数判定覆盖。根按会话 cwd
解析，`cd` 之后的相对根不重新定位——这是 plan 243 之前就有的缺口。
未展开的 glob 拼写不访问文件系统：以 `.` 开头且含 `*`/`?`/`[`/`{` 的分量，与名单里的
名字（含 `.env*` 这一族）**真的存在交集**才按敏感处理——`.en?`、`.gi?`、`.s*`、`.e*`
拦，长度不够的 `.??`、字符类排除 `n` 的 `.e[ab]*`、拼不出名字的 `.c*`，以及 shell 的
glob 本就不匹配点开头名字的 `*.env` 照旧放行；交集按模式自动机吃前缀判定，不再只看
字面前缀。字符类按 glob 语义解析（否定类 `[!]]` 的第一个 `]` 是成员），花括号/转义这类
未建模语法仍保留字面前缀的排除判断（`.c{ache,onfig}` 放行）。引用不会让模式变成字面量：
还原后的拼写仍按 glob 判定（`cat ".en?"` 也拦），宁可多拦一次也不放过拼写上的交集。
读取侧与写入侧共用词求值：`cat < .en?` 和 `cat .en?` 一样被拦；`echo`/`printf` 的参数
即使含动态词（`echo "$PWD/.env"`）仍是文本。`shell/word.rs` 从语法树保留有序词片段：
字面文本、home、完整变量名、模式与未知展开，各自带未引用/单引号/双引号状态。
权限层只消费统一求值的 `Resolved` / `Partial` / `Unknown`，不再解析源文本或猜前缀。
`~` 只在词首未引用时展开；`$HOME`/`${HOME}` 按变量节点展开，与前后空引用或后缀引用无关
（`""$HOME/.bashrc`、`$HOME/'.bashrc'` 同为 home 内 rc 文件）。拼接按字符串语义：
`"$HOME.bashrc"` 是 home 名字后接 `.bashrc` 的兄弟文件；`$HOMEBREW_PREFIX` 是另一变量。
双引号里的 `'` 保留在文件名中；单引号、转义后的 `$` 和被引用的 `~` 不展开。
求值不执行 shell、不展开目录、不模拟参数运算或命令替换，也不猜 `~user` 的账户目录。
只有回放到实际工具 shell 的 `HOME` 参与 home 展开；登录环境无法回放、缺少 `HOME` 或
使用未知分词规则时保留未知，不猜 kloop 主进程的 home。脚本含变量赋值、函数、算术或
未建模的环境修改时同样不推算；嵌套 `-c` 继承不确定性，登录或交互 shell（`-l`、`-i`、
`--login`）读的启动文件也不可当成已知环境，`-e`、`-u`、`-o pipefail` 等选项不影响这一点。
未引用变量可能分词/glob 时同样保留为 `Partial`。未知片段带不可成为真实文件名的占位，不用它查询规范落点；已知敏感分量仍参与风险判断。

写效果区分已知路径、已定位但落点未决的目标、以及仅知执行可能写入的未建模效果；
cwd 会变化的相对目标也保留，不能因解析失败从 deny/ask 输入中消失。
已定位的重定向或命令输出目标词值未知时，不能排除凭据或 agent state，按写入风险
硬拒绝；不把输出伪装成敏感读取。目标词值已知、仅 cwd 未知时继续按拼写检查敏感分量，
沿用原审批，不扩大成硬拒绝。解析错误或达到界限时仍保留未建模的未知写效果，
不单凭执行不透明新增硬拒绝。已知目标按字面与规范路径匹配；未决目标与未建模效果
无法证明与显式 `bash_write` deny/ask 不相交，保守命中这些规则，deny 仍优先于硬拒绝。
局部求值结果只用于风险收紧，不能授予文件范围 allow、只读、并发或前缀记忆。
`/dev/null`、`/dev/stdout`、`/dev/stderr`、`/dev/tty` 是纯流设备，不当作敏感目标。

The macOS sandbox denies model-shell reads and writes across the private `~/.kloop`
state tree, including `config.toml`, `mcp-oauth.json`, and
`projects/v1/<ProjectId>/permissions.json` plus its lock, even through symlinks.
CLI 同时为当前 home 的 `.ssh`、`.aws`、`.gnupg` 添加递归读写拒绝（名单与权限判定同源），保留字面与
规范名字；不存在的叶子也解析最近存在祖先，不读取凭据内容。配对的拒写阻止移动凭据文件或
根本身；Seatbelt 还对拒写路径的祖先目录条目添加 literal `file-write-unlink` 拒绝，防止把
整个父目录改名后再读取。它不把祖先子树变为只读，普通兄弟文件仍可编辑。
Private-store directory and leaf checks also reject open permissions, symlinks,
and non-regular entries. Provider/search key env vars are removed from model
shell children.
The direct file tools bind canonical descriptors to their permission facts; this
is stronger than a pathname-only check. Unsandboxed Bash remains a policy check,
not a filesystem transaction: a hostile same-UID process can race a checked
pathname before the child opens it. Use the OS sandbox for adversarial process
containment.

The sandbox auto-allow layer is the sandbox/approval coupling — see OS sandbox
below: a bash call the OS sandbox will contain skips everything beneath this
layer, while deny rules, sensitive reads, safety checks and explicit ask rules
keep their say (the ask-rule half is deliberately stricter than cc's
autoAllowBashIfSandboxed). The model has no way to opt a call out of the sandbox
(plan 283 removed `disable_sandbox`); only a remembered escalation runs a call
uncontained, and the layer credits it the same way.

**Bash 严格授权与局部风险共用真实语法树**（`crates/core/src/shell.rs`、`shell/facts.rs`、`shell/word.rs`，
tree-sitter-bash）。一次解析保留命令的严格字面/未知参数、词结构与位置、重定向方向/fd/词目标、
heredoc 正文范围/引用状态/消费命令、管道/替换/复合结构与 cwd 是否未知，以及不完整证据。
反斜杠换行导致的相邻 AST 词按连续源范围合并，严格授权保持 opaque。
动态参数不能删除后重新对齐角色。遇到 `cd` 不推算新 cwd，相对输出不生成路径授权；
已知敏感类别仍参与风险判断。支持的 `-c` 包裹有界递归，未知 wrapper 选项保持 opaque。
解析错误、缺失节点、超过 1 MiB、20,000 个节点或 128 层语法树、递归超限时不给正文例外或完整授权。
普通字面命令可由 `&&` / `||` / `;` / `|` / 换行连接，`bash -c "…"` 递归解包。
固定输出重定向（`>` / `>>` / `>|` / `&>` / `&>>`）进入 `WithWrites`，同时保留
全部 argv 和每个输出目标，不把写入藏进命令参数或丢掉。复合脚本的目标要求绝对路径；
单命令可用相对目标，多命令相对目标仍 opaque，避免把运行中变化的 cwd 当成工具初始 cwd。
文件范围授权目前限 Unix；Windows Git Bash 的 POSIX/原生路径映射未建模，权限层仍把文件输出
视为 opaque，不用原生 cwd 猜它的目标。
只有 `echo` 参数中的 `$?` / `${?}` 作为纯数据展开，以稳定占位符参与分析，执行仍使用原文。
命令名、重定向目标和其它命令参数不获此例外。输入重定向、heredoc、动态目标、子 shell、
命令/进程替换、其它展开、变量赋值与控制流仍 opaque：manual 下不能靠解析或 allow 规则
放行，只能由沙箱、逐字会话同意或本次审批决定；bypass 跳过审批，前置硬限制仍生效。
局部命令、输入和固定输出即使在 opaque 脚本内也继续参与 deny、ask、敏感读取和危险判断。
部分命令的 deny 前缀只看第一个未知词之前的连续字面词；完整命令才可匹配无通配的精确规则。
含未决读取的调用（plan 284 起不再整条硬拒）另按可能命中判定：未知词可能展开成任意个词
（含零个），已知前缀（按 syntax 视图求值，每层包装器视图各算一次）与规则在公共长度上一致
即算命中——`git $X push` 命中 `bash(git push *)`，`git status "$X"` 不命中；无通配的精确
规则还要求已知前缀不长于规则。原本就放行的调用（`rm "$f"`）不走这条，不新增拒绝。
未决读取与字面正文的凭据保护是两个独立事实，同一条命令可以同时带着两者：前者决定
deny/ask 是否按可能命中，后者决定能否离开沙箱，任一个都不能被另一个覆盖。
这些证据始终不能进入 allow、只读、并发、项目持久化或前缀记忆。
正文例外首批只认无文件参数的 `cat`（或 `/bin/cat`、`/usr/bin/cat`），一个默认 stdin
heredoc 加一个默认 stdout 的 `>` 固定文件输出；支持完整单/双引号、反斜杠分隔符和 `<<-`。
直接给解释器、管道/替换/未知复合结构、多 heredoc、非标准 fd 或附加重定向均不获例外。
同一行藏在 heredoc 节点内的可执行兄弟也不获例外。只屏蔽认可的正文范围，执行原文完整保留。
heredoc 调用仍 opaque：不只读、不并发，普通批准最多逐字记住工作区会话，不生成项目或升级前缀。
`2>&1` / `>&2` / `…>/dev/null` 等纯流重定向继续不增加文件效果。
`WithWrites` 永远不是只读调用，也不能并发批处理；已识别 argv 继续经过 deny、危险命令
和敏感读写检查；已识别的凭据与 agent state 输出硬拒绝，仓库内部与非流 `/dev` 目标
在 manual 下强制逐次确认
（`/dev/null`、`/dev/stdout`、`/dev/stderr`、`/dev/tty` 是纯流设备，不在此列）。
只读分类器同时检查命令选项：`find -delete`、`rg --pre`、`git -C` / `--git-dir` /
`log --output`、`base64 -o` 与超出 `sed -n Np` 查询形式的调用都不算只读。
独立的危险分类器在 manual 下强制确认，即使命中了 allow 规则；bypass 跳过这层。
包装器（`sudo`、`env`、`timeout`、`nice`、`xargs` 等）的统一分析同时返回剥离后的
argv、每层已定位包装器、环境/cwd 不确定性、参数替换串及其作用的 argv、包装器自带
未知写入与选项语法是否完整。完整只表示能定位被包命令，不保证没有未知效果。
`env -S` / `--split-string` 把一个词拆成整条命令行，被包命令不在任何单个参数里，按未知
执行体处理：`env -S 'cat .env'` 此前绕过敏感读取硬拒绝（plan 272）。附着值（`-S'…'`）、
GNU 接受的无歧义长选项缩写（`--s=…`）与短选项簇都算；簇里带操作数的字母（`u`、`C`、`P`、
`a`）之后整簇是它的值，所以 `-uSSH_AUTH_SOCK` 仍是普通的取消变量。遇到未知选项时分不清
后面哪个词是选项，其后任何位置出现 split-string 都按未知执行体处理（`env --debug -S …`），
被包命令自己的 `-S` 也会被算进去。代价是 `env -S 'ls -la'` 这类良性写法也被拒。`env` 的
短选项按 getopt 读簇（`-iuNAME`、`-iu NAME`、`-iv`、BSD 的 `-P altpath`），能定位被包命令；
`-a` / `--argv0` 改写 argv[0]，`-bash` 这样的值让 shell 按登录 shell 读启动文件，所以与 `-C`
一样让嵌套分析的 HOME 和 cwd 未知。`exec [-cl] [-a name]` 与 `builtin` 同样按包装器剥离：
`exec sh -c 'cat .env'` 执行的正文与直接写 `sh -c` 相同，此前因 `exec` 未建模而无人分析，
敏感读取与危险命令审批都会漏（plan 281）；`-l`、`-a` 让 HOME 与 cwd 未知，`-c` 让环境未知。
bash 的 `builtin` 接受一个 `--` 结束选项，`builtin -- exec sh -c …` 照常执行，剥离时一并去掉。其余未知选项仍做近似剥离。包装器无法定位时（未知选项、`sudo -R` 这类未建模的带值选项），
近似剩余部分里只要有可能进入 `-c` 模式的 `sh`/`bash`/`zsh`，就按未知执行体处理：完整路径
会递归分析的正文，不完整路径此前直接跳过，`sudo -X sh -c 'cat .env'` 因而在 bypass 下放行
（plan 272）。不进入 `-c` 模式的写法（`env --debug ls`、`env --debug sh script.sh`）不受影响。
`command` 的执行形式同样剥离，`-v`/`-V` 查询形式不当作执行。包装器参数按词事实求值，
使用去除 shell 转义后的真实字节；单独的 `{}` 作为字面默认替换串处理。
`env NAME="$VALUE"` 中名称固定、值保持单个参数的赋值仍可继续定位；双引号中的命令
替换与 `$*` 同样是单值，其内部命令继续独立采集风险。未知名称、未引用的分词和 `$@`
这类多值展开不获此例外，赋值占位也不能用于推断 shell 正文。
每个包装器的带操作数选项按自己的语法消费（`xargs -I marker`、`timeout -s KILL`、
`time -o FILE`）；`xargs -I` 改写参数、`time -o` 自己写报告文件，都保留未知写效果。
替换串没有进入执行体时，仍采集内层字面 `-c` 脚本的命令和重定向；直接交给子命令的
替换词保留位置和已知前后缀，替换片段标为未知。若替换会改变中间包装器的命令/选项、
shell 的参数或 `-c` 正文，或后续动态参数无法排除替换，则整段执行体未知：替换还可能
注入引号、命令分隔符和重定向，不能把原脚本的词当成实际执行事实。动态词让包装器
控制或其内层命令定位失败时，即使尚未看到 `-I`，也生成未知执行体；
`xargs $OPTS …` 和 `env $OPTS xargs …` 不能靠字面前缀漏掉替换。未知执行体保守命中
`bash(...)` deny/ask，已知命令的未知参数按可能匹配判定；这套事实只进入风险判定。
字面值与替换后的未知片段共用参数角色表，角色保留内容读取、元数据访问、元数据写入
与输出文件的方向，独立于只读授权。Git commit 先消费全局选项再定位子命令；ls/stat
的格式值不是路径，tree 的 `-o`/`--outfile` 与 find 的 `-fprint*`/`-fprintf`/`-fls`
是输出，与重定向共用写入 deny/ask、凭据或 agent state 的硬拒绝以及仓库内部写确认。
目标被变量、命令替换或 xargs 改写成未知时，同样先于 bypass 与审批按写入风险拒绝。
角色不再屏蔽原文；未知语法继续逐参数保守检查。读取判定区分明确敏感、未决和未命中。
明确敏感（拼写或规范路径落在凭据/agent state，含未知片段里的已知敏感名）一律硬拒绝。
未决指未知值占据读取位置，或命令不在角色表里而参数含未知值；变量、命令替换、xargs 与
读重定向同等对待，一条未决不会让后面的明确敏感读取漏检。未决只在两种情况下硬拒绝
（plan 284）：执行体本身未知——命令名未知、包装器无法定位、动态 `-c` 正文或 xargs 替换
（`BashFacts::reliable` 为假）；或同一条命令原文里写出了凭据文件名（`.env*`、rc 文件，
按 shell 分隔符与 `/` 切词），未知目标很可能就是它。其余未决读取（`mysql -e "CREATE
DATABASE $DB"`、`gofmt -l "$f"`、`cat "$FOO"`）照普通命令走：沙箱内自动放行，由 OS 沙箱挡
凭据目录与 `~/.kloop`；无沙箱时未知参数证明不了只读，进入普通审批；bypass 直接执行，
plan 285 起也不进沙箱，没有运行时兜底。
接受的缺口：沙箱运行时不挡 `.env*` 与 rc 文件，跨调用把这些名字送进变量（上一条命令写进
文件、下一条读出来当路径）不再静态拦截。此前未决一律硬拒绝，报错说成“敏感路径”，
日常带变量的命令全被拦，模型连把变量改写成字面值都不试。
有限的字面 `for` 是一条例外：顶层脚本只有一个普通 `for`、列表是固定非选项值，
变量是普通小写标量名（允许数字与下划线，排除 shell 内建特殊参数），且语法和命令能排除
变量改写时，分析正文时把独立的 `"$var"` / `"${var}"` 按每个值各展开一份，再走与字面
写法相同的整套分析：包装器剥离、xargs 改写与嵌套 `-c` 正文递归照常进行，所以
`for s in 'cat .env'; do bash -c "$s"; done` 与 `bash -c 'cat .env'` 同样拒绝。
值个数 × 正文引用次数至多 64；嵌套脚本里的循环不展开，免得绑定值再作为脚本时逐层相乘。
裸命令只认已建模的不改父 shell 变量的命令，其它命令须为绝对可执行路径；未知命令不猜。
命令参数和读写重定向共用这些值，任一值命中敏感路径仍拒绝。赋值、read、eval、source、
printf 的变量输出、动态命令、嵌套循环与其它未建模语法都取消这项细化；未引用变量、
拼接词、动态列表和可能生成选项的值仍未知。因此逐项 `cargo test -- "$t"` 不再把固定
测试名误当未知路径，也不把测试程序的全部参数视为数据。严格分析仍为 opaque，原来的
未知词身份不产生只读、前缀或路径授权。危险判断与 deny/ask 规则都同时看展开后的字面
视图（`CommandFact::bound_risk_argv`）：包装器按字面剥离后，被包命令名或参数在未知词
视图里只是占位，`for w in shred; do env "$w" x; done` 曾在 manual 下不经确认放行（plan 272），
`for w in rm; do env "$w" -rf build; done` 曾在 bypass 下绕过 `bash(rm *)` deny（plan 282）；
任一视图命中即生效。allow 不消费这个视图。
双引号单值赋值只证明参数边界，不证明值安全：同一条命令里
`echo .env > list; env FOO="$(cat list)" sh -c 'cat "$FOO"'` 按凭据文件名硬拒绝；拆成两次
调用时第二条只是未决读取，按上文放行（plan 284 接受的缺口）。
单值赋值后只操作已知普通目标（如 touch notes.txt）仍允许。
路径参数中的凭据与 agent state 名称和元数据同样受保护：`touch`/`mkdir`/`chmod`、ls/stat 等
命令的已知敏感元数据目标硬拒绝，xargs 替换后的未知元数据目标因执行体未知仍硬拒绝，
变量给出的未知元数据目标（`ls -l "$DIR"`）按上文的未决读取处理；
已知普通目标照常允许。元数据操作不因此成为危险命令，元数据写入仍保留写入方向。
名称限制按路径角色生效：`echo .env`、`find . -name .env`、`git commit -m .env`、
`rg -e .env` 中的 `.env` 是明确的数据或模式，继续允许；敏感目录的原文保守检查仍保留。
`git commit -m` 的消息、`rg -e` 的模式、格式和权限值按数据处理。
整词未知的自由参数可能生成新选项，不能猜它只是模式；
已知 `--message=`/`-m` 等前缀与显式选项的值仍保留固定角色。已知 `rm` 不读取文件正文，
保持危险确认；直接 `echo`/`printf` 的替换参数仍是数据。参数可能被替换时，内层
home/cwd 也按未知处理；`xargs --process-slot-var=` 则向内层传播环境不确定性。
未知效果不能生成 allow、只读、并发或前缀授权。deny/危险前缀保留每层已定位的包装器
与实际命令，只有未知选项导致定位失败时才对剩余 argv 的每个起点各试一次；
参数替换由未知词事实承载，不能把
`echo command` 的数据当成包装器。allow 与只读判定不消费这套近似。
`env` 的赋值、`-u`/`--unset`、`-i`/`--ignore-environment` 以及 sudo 的
环境重置都会使内层 home 未知；带操作数的选项按包装器语法消费，嵌套链累积这些效果。
未知选项、缺失/动态的包装器操作数、动态命令名保留未知写效果，不能因剥离停在操作数上
就假装没有写入。字面前缀已包含被包命令名时，普通动态参数不会降低整段事实的可靠性，
也不会凭空增加未知写效果；调用仍 opaque，不据此扩大 allow、只读或正文豁免的范围。
完整 argv 与字面前缀共用后续脚本分析：动态 `-c` 脚本文本保留未知效果，字面脚本文本后
即使带动态位置参数，脚本里的命令与重定向仍须分析。
风险事实按 shell 自己的选项语法定位 `-c` 正文：sh/bash/zsh 都取选项结束后的第一个操作数，
越过无值短选项簇、簇尾 `o` 加下一个词（`-o 名字`、`-eo pipefail`）、`--` 与
`--login`/`--noprofile`/`--norc`/`--posix`，所以 `bash -e -c`、`bash -c -- …`、
`bash -euo pipefail -c` 的正文照样递归分析。三者语义不一致的形状不猜：`o` 后还有字符时
bash 取下一个词、zsh 取簇里余下的部分（`-oshwordsplit`），`-O` 只在 bash 取值。
这些与其它长选项等认不出的形状若可能进入 `-c` 模式，执行体按未知处理，硬拒绝无法排除的
敏感读取；不能把正文当普通参数逐个查路径。严格授权仍只认 `shell -c|-lc 脚本`。
这些环境修改只作用于被启动的命令，外层重定向与后续兄弟命令仍使用父环境。
规则匹配和上下文采集共用这份包装器知识，权限层不另列一份环境修改名单。
The danger classifier is a blocklist, so what it holds is chosen
by one rule rather than by how alarming a command looks: **the damage is
irreversible and git is not the way back** — `rm -rf`, `dd of=…`, `mkfs*`,
`shred`, and any of them behind `sudo`. `git clean -fdx` and `git reset --hard`
are deliberately absent: inside a repository those are the recovery path.
设备输出（`… > /dev/sda`）由固定输出路径检查强制确认；动态目标仍 opaque。
同一条标准也划出了一个例外（plan 286）：`rm` 的每个操作数都是不含变量、glob、花括号的字面
绝对路径，解析到真实落点后严格在 `/tmp` 或 `$TMPDIR` 之内，既不在工作区里，也不是工作区或某个临时根
的本身或祖先（工作区在临时目录里、`$TMPDIR` 嵌在 `/tmp` 下时，递归删上级目录会把它们一起删掉），也不是
敏感路径时，删的只是一次性的探针和日志，不算危险命令。临时根的祖先检查覆盖解析过程经过的目录项，
包括中间的符号链接、链接目标及 `..` 回退前的目录。删除其中任何一项都会中断该临时路径。
`$TMPDIR` 是 `/`、家目录或其祖先时不算临时目录；操作数后面再跟选项（BSD 与 GNU 语义不同）、
命令位置上出现 `sudo`/`doas`（提权）或 `xargs`（从 stdin 往后追加操作数，固定参数里的临时路径替追加的那些
作不了保；只看原命令和各包装器视图的第一个词，名叫 `xargs` 的临时文件不算）、循环绑定这些带未知值的视图，
都照旧确认。只在 Unix 上生效。

**Rules** are split by lifetime. Global `~/.kloop/config.toml` provides only
process-wide constraints:

```toml
[permissions]
deny = ["bash(git push *)", "read_file(**/*.pem)"]
ask = ["bash(cargo publish *)"]   # manual 下始终确认，即使项目已批准
```

Durable allow rules live instead in the user-private, per-project
`~/.kloop/projects/v1/<ProjectId>/permissions.json` store. Legacy
`[permissions].allow` fails startup with a secret-safe migration error: kloop
neither applies, silently ignores, rewrites, nor automatically migrates it.
Remove the legacy entry and approve again in each project.

项目权限文件加载失败时，本会话停用项目持久授权。加载失败包括权限位超过文件 0600 或
目录 0700、符号链接或其他非普通条目、JSON 无效、`revision` 为 0 和规则无效。警告以 `⚠ ` 开头
（`kloop_core::event::warning_note`），TUI 用黄色粗体预览 40 行，plain 和 headless
在 stderr 打印完整警告。直接复制警告中的 `kloop --check-permissions <project-id>`，
从任意工作目录读取该项目的完整报告。省略 ID 时按当前目录确定项目。没有记录过权限文件（项目目录或文件不存在；加载结果的 `revision` 为 0 只表示这一种情况，kloop 写下的文件从 1 起，手写的 0 按无效处理）时不报“有效”，而是说明没有记录：显式给出的 ID 以非零状态退出（多半是抄错了），当前目录的项目正常退出（只是还没记过授权）。两种调用都以只读方式
检查权限文件，无需启动会话或连接提供商。报告包含加载错误、文件路径和逐条修法。Unix 路径将家
目录缩成 `~/`，余下部分有白名单外的字符时用单引号包起来。其他平台显示原生路径。
JSON 诊断给出类别和行列。缺失或重复字段可显示模式定义的字段名，未知字段一律只显示
错误类别和行列。文件中的键和值可能包含密钥。

An invalid rule is reported by the loader itself, which has already read the
file safely: `InvalidRules` carries one fix per distinct reason, the entries
grouped (`remove entries 2–4, 7 of "allow": <why>`). The reasons name a known
tool and, for an escalation rule headed by a read-only command, that command's
name. The rule text can contain secrets from a command line. Any
other failure is looked at again by `private_store::inspect_private_file`,
which walks the loader's own path on unix — one directory handle per level,
`openat`/`statat` without following links, the file opened
`O_NOFOLLOW | O_NONBLOCK` and confirmed regular with `fstat`. It records modes
from opened handles and compares their identities with the initial observations.
A changed entry, symlink, unexpected type or inaccessible entry stops the walk.
The report identifies that entry and suppresses the collected mode fixes. Its fixes
are `run: chmod 700 <dir>` / `run: chmod 600 <file>` for each loose mode, the
entry to replace, and — when it reaches a regular file — the grouped rule
fixes too, so a loose mode and bad rules are reported in one go. Other
platforms use the loader's error. On Windows the error identifies the directory
where traversal failed, including a rejected junction. The generic edit-or-delete
suggestion is a fallback on Unix. On Windows it requires the loader to have read
invalid policy contents from a regular file. Deleting the policy forgets the
project's remembered approvals.

`tool_name` covers the whole tool; `bash(<tokens>)` matches one command's
leading argv tokens (trailing `*` = any remainder, no `*` = exact), applied
per segment — in a chain every segment must be read-only or allowed, while a
single denied segment poisons the whole chain; an *unparseable* script has no
rule form at all (see **Asking** below); `write_file(<glob>)` /
`edit_file(<glob>)` / `read_file(<glob>)` decide **allow** on the canonical
target only — an absolute glob against the canonical absolute path, a relative
glob against the canonical cwd-relative path, so a relative glob never reaches
outside the cwd — and `notebook_edit(<glob>)` likewise on `notebook_path`;
deny/ask still match the original spelling as well, so an alias cannot dodge a
rule. `**` globs are supported.

固定 Bash 输出还要求每个目标匹配 `bash_write(<glob>)`，单独的命令前缀或 whole-tool
`bash` 不覆盖重定向写入。普通审批同时记命令前缀与规范目标的父目录（如
`bash(make check *)` + `bash_write(/tmp/**)`；本机规范路径可能显示 `/private/tmp`）。
新写入 allow 只按规范路径或其 cwd 相对形式匹配，原路径别名不能带着日志目录授权越界；
相对 glob 只匹配 cwd 内的规范相对目标，绝对 glob 只匹配规范绝对目标。旧版保存的
`bash_write(**)` / `sandbox_escalate_write(**)` 因此也只覆盖 cwd 内，不再匹配外部绝对路径。
目标等于 cwd 本身（规范相对路径为空，如 `>` 后接 `.` / `./` / `logs/..`）时，
整组不生成命令前缀/目录记忆，也不提供 Project。只有非空相对目标的父目录为空
（如 `check.log`）时，才将新规则和会话键锚到规范 cwd，不生成裸通配范围或空目录键；
相对目标不能因缺少 parent 回退到 cwd 外。项目目录授权仍递归覆盖其子目录。
deny / ask 仍同时匹配原文与规范路径。
新写入 glob 保留目录名的前导空白。
目录含 glob 元字符或位于文件系统根时不自动生成
持久模式。会话缓存也同时包含命令与目录，换日志名、测试参数仍可复用，换目录或追加未批准
写入则重新询问；重启后由同一项目规则复核。

**File writes** get path safety：`.kloop`/`.ssh`/`.gnupg`/`.aws`、shell/git rc 文件与
`.env*` 的已识别写入硬拒绝，bypass、allow 与审批都不能覆盖。`.git` 写入在 manual 下
每次确认，allow 规则和目录内自动放行不能覆盖，bypass 下免审批。`.kloop` 下只有
`worktrees/` 豁免；项目 `.kloop` 读取放行，但写进 `rules/`、`skills/`、`commands/`
会引导以后的会话，仍按 agent state 硬拒绝。
目录外写入不享有 contained-writes 自动放行，仍可由 bypass 或对应批准放行。

**Asking**: `y` allows once. `a` allows for this session in the current
workspace; its cache is partitioned by `WorkspaceId`. Bash remembers a two-word
command prefix — approving `git commit` never covers `git rebase` — but only
when both words describe the command itself: a wrapper as the first word
(`timeout`/`env`/`nice`/`xargs`/`sudo`/…) or an option or assignment as the
second word makes the prefix describe one call's parameters, so those commands
are remembered **verbatim** instead (`timeout 600 cargo test` never covers
`timeout 600 git push`), for this session only and with `p` not offered. File
writes remember the canonical parent directory; a file at the cwd root anchors
to the canonical cwd, and a parent that is `/` or contains glob metacharacters
yields no memory at all. A bash script the parser cannot vouch for (a
dynamic/input redirect, a substitution, an assignment — `cat > probe.go <<'EOF'`
is the usual shape) has no prefix to key on and is instead remembered
**verbatim**, for this session only: that exact command text, and only that one.
`p` is not offered for it — the key is the whole command, so a stored copy could
only ever match a byte-identical re-run, and a real command carries this run's
own test filter and package list (measured on one project: 38 such rules on
disk, 0 hits between them). The prompt echoes `only this exact command text`
rather than reprinting the command already on screen. Running a command and
running it outside the sandbox are separate consents: neither `bash(...)` nor
the whole-tool `bash` rule covers an escalation, which needs a
`sandbox_escalate(...)` rule or a remembered escalation (OS sandbox below); and
a whole-tool `bash` allow vouches for no opaque script at all, since it was
written without anyone having read this one. Bash 的原文或规范路径
命中敏感读取时直接硬拦截，bypass 与会话批准都不能覆盖。Opaque *PowerShell* 不进入会话记忆：
manual 下每次询问或匹配 whole-tool allow；bypass 下直接放行。`p`
allows for the current `ProjectId` across sessions and linked
worktrees, persisting the suggested rule (for example `bash(cargo build *)`) to
`~/.kloop/projects/v1/<ProjectId>/permissions.json`. If persistence fails — or a
suggested rule cannot be parsed, in which case `p` is not offered — only the
current call runs and the UI says the grant was not saved. A
shared child in the same workspace sees its parent's cache; an isolated
worktree starts with an empty WorkspaceId partition, while the base partition
survives the transition. Sub-agents share the session mode/approver and project
policy.

**No stops the turn** (plan 216). `n` (Esc in the TUI) is "No, and tell kloop
what to do differently", and only an ended turn keeps that promise — it is
codex's `ReviewDecision::Abort`, whose row reads the same. The refused call gets
an `is_error` result saying the user stopped the turn to say what to do instead;
calls in the same batch that have not started do not run (`Not run: …`) —
including a contained write that would never have asked, since "stop" was said
about the batch and not about asking; calls already running finish; no further
round is sampled, and the turn ends `stopped`. Core keeps two refusals,
`Decision::Deny` (not this call, carry on) and `Decision::Stop`, because not
every refusal comes from a person who will speak next:

| source | answer |
|---|---|
| TUI No / Esc; plain `n`, any answer naming an unoffered scope, EOF | Stop |
| server `cancel`; unknown, missing or malformed reply; client gone | Stop |
| server `decline` | Deny |
| headless | Deny — nobody would speak next, so stopping would only fail the task |

The stop is a `CancellationToken` on `ToolCtx` next to `cancel`, meaning
something else: `cancel` interrupts now, `stop` lets the batch finish. It follows
the foreground turn tree — a foreground sub-agent, a workflow child and a
foreground program's calls share their caller's, so a No inside them ends the
caller's turn too (`run_agent` says the user stopped it) — while a background
agent or program has its own: a No inside it ends that one alone, and the main
agent hears why in its reinjected result. An approval still waiting in the
stopped tree is withdrawn rather than asked: the wait races the token, the loser
is dropped, the reply channel closes, and the TUI drops closed prompts from its
queue on the next event. A `!cmd` injection and a scheduled check run outside
any turn and read a Stop as a plain denial.

**Change previews**: when a `write_file`/`edit_file`/`notebook_edit` reaches
the prompt, the request carries a line-numbered diff (`crates/core/src/diff.rs`,
`similar`) so you approve what you can see, not just a path — approving an
invisible edit is meaningless. Notebook previews identify the edit mode and cell
ID, then diff that cell's source. Following claude-code and codex (which
independently converge on it), `edit_file` **reads the target, applies the edit,
and diffs the whole file** — the change shown in its real surrounding lines with
real line numbers, not the edit strings in isolation. `write_file` diffs an
existing file old→new,
or shows a `(new file)` insert preview for a fresh path. Only a missing target is
`(new file)`: an existing binary file is labelled
`(overwriting existing binary file, N bytes)`, one over the diff limit keeps
`(overwriting existing file, N bytes)`, and any other read failure
(permissions, a directory, a file that moved) says
`(existing file could not be previewed)` — the approver is told what is being
replaced, or that kloop could not tell. When the file can't be
read, is over 1 MiB, or the `old_string` doesn't uniquely match, it falls back
to diffing the two edit strings (numbered from 1) — claude-code's same
degradation. Each line is `{+/-/space}{line-number}  {content}`; hunks carry
three lines of context separated by `⋮`, minified lines are clipped, and the
whole preview is capped only by a generous 500-line ceiling (a runaway
minified whole-file overwrite can't blow up) — ordinary edits are never cut.
The TUI colors the preview (green adds, red deletes, dim context) inside the
inline choice panel and **scrolls it** (PageUp/PageDown, with a `PgUp/PgDn
scroll` hint on the panel's key-hint row and the numbered answers pinned below
it), the plain REPL prints the same ANSI, the server adds a `preview` field to
`approval/request`. The preview carries its **kind** (`ConfirmPreview::FileChange`
/ `Plan`) rather than a bare string: a diff is the only thing that should be read
by its leading `+`/`-`, and all three frontends used to assume every preview was
one — colouring a plan's bullets as deletions, counting them into a `+0 -N`
summary, and reporting a plan approval over the wire as a file change. Alongside the flat one-line `description` every frontend can
print, the request carries `title` / `detail` / `notice` — the same facts pulled
apart for a frontend that lays a prompt out over several lines.

**Modes**: one flag `--permission-mode <mode>` picks the gate mode — `manual`
(the default when the flag is omitted — ask for anything the gate cannot vouch
for on its own), `bypass`（跳过全部工具权限审批，保留 deny 与敏感读写硬拦截，
默认仍在已配置的 OS 沙箱内执行）, or
`plan` (read-only until the plan is approved, below). `--mock` disables the gate
entirely — nobody is at the keyboard. In the TUI, **shift+Tab** cycles the mode
live (manual ⇄ plan; the status bar shows the current one), while bypass stays
opt-in via the flag. (cc calls the ask-first mode `default` internally but
labels it "Manual"; kloop drops the `default` name entirely — `manual` is the one
name, value and label alike.)

**There is no `accept-edits` mode**, and the layer that replaced it is the
file-tool counterpart of sandbox auto-allow. `write_file` / `edit_file` /
`notebook_edit` resolve and open their target *before* the gate runs, so a path
landing inside the working directory is contained by construction — the same
argument that lets a sandboxed bash call skip the human, and a property of the
call rather than a trust level the user dials. Holding that behind a mode also
left `manual` incoherent: with sandbox auto-allow on (the default), `bash: sed
-i src/x.rs` already ran unasked while `edit_file src/x.rs` stopped to ask, so
the confirmation was gating the *tool*, not the write. Merging costs the
blocking diff review, and that has an exact replacement one layer above:
`[permissions].ask = ["edit_file(**)"]` confirms every edit, is never cached or
remembered, and can be narrowed to a single directory. A mode one config line
restores is not worth a mode. Everything above the layer is untouched — deny
rules, the sensitive-path safety check (`.git`, `.kloop`, `.env*` ask even
in-cwd), plan mode, explicit ask rules — and a write that escapes the cwd still
asks, including a worktree sub-agent reaching back into the main tree.

**Plan mode** (`--permission-mode plan`, cc's `plan`) keeps exploration
read-only until the user approves a plan. 全局 deny 与敏感路径硬拦截优先。
前台 Bash 遇到会落盘的输出重定向（`/dev/null` 丢弃与纯数字 fd 复制除外）、
危险命令、显式 ask 或不完整的解析事实时直接拒绝。已配置工作区沙箱且本机
Seatbelt 可应用时（启动探针缓存），通过权限门的前台 Bash 使用 Plan 专用只读
策略，可运行静态分类器未收录的查询，例如 `go env GOROOT` 和 `git grep`。该策略
保留凭据和私有状态读保护、清空可写根，只重新允许 `/dev/null` 的丢弃写。已配置
工作区沙箱但 Seatbelt 无法应用（嵌套在别的沙箱里或探针失败）时直接拒绝并提示
用探索工具，不把 `git status` 等命令静默降级为无隔离执行；仅工作区未配置沙箱时
才走静态只读判定（只读命令放行，未收录命令拒绝并提示用探索工具）。
Bash 被沙箱拒绝时返回命令结果并附 Plan 提示，普通非零退出不附提示。后台 Bash
调用在 Plan 模式直接拒绝（权限门与执行层各有一道）。子代理的工具调用也逐条经过
同一权限门。
A plan-mode reminder rides every request. The top-level model can
call **`enter_plan_mode {}`** from manual or bypass; entering is
idempotent and remembers the exact previous mode. When ready, it calls
**`exit_plan_mode`** with the plan text. **The plan goes in the transcript, not
in the prompt**: a panel body is a handful of rows and the first thing a short
terminal takes away, while a plan routinely runs past forty — the plan that
prompted this rule got eight of its forty-seven rows, coloured as a diff, and
was twice rejected by a user who had never seen it. So the request tags the text
`ConfirmPreview::Plan`, the TUI writes it into the transcript as markdown the
moment the prompt is queued and leaves the panel one question and two answers
(twenty rows down to ten, and the conversation no longer covered), the plain
REPL prints it uncoloured, and the server sends `kind:"plan"`. In the TUI the
plan takes the place of its own `exit_plan_mode` row: left above it, that row
would sit Running and hold every scrollback commit until the answer, and would
end `✓` on a decline, which is not a tool error. With the row gone, the pending
plan flows into scrollback like any other settled text while its panel is up:
its text never changes, so all of it is settled, and it only has to stay the live
cell itself because the answer appends its mark below it (plan 214, plan 215).
A plan taller than the screen is read in full before it is answered, not after. Each plan is marked with how it ended (`✓ approved` / `✗ not approved`), because the cell is
on screen before there is an answer — so a rejected plan stays put with the one
that replaced it below it, which is the comparison a rejection invites. Approve
restores the remembered mode and the model implements; a No leaves the session
in Plan and ends the turn, so the user's next message says what to change (a
server `decline` stays in Plan and lets the model keep planning). So the plan
has to be decided before it is shown — one that closed with "choose A, B or C"
left the user nowhere to answer (plan 216) — and the **plan-mode reminder**, the
text every plan-mode request carries, says what to do about it in three actions:
a choice that changes what gets built (approach, behaviour, interface, scope)
and could go either way is asked before the plan is written, through
`ask_user_question`, even with a default in mind, which goes first as the
recommended option; style and convention are the model's to settle from the
code; and the plan carries no alternatives, optional steps or closing "confirm".
A front-end without questions (a server client that did not advertise them) is
told to ask in its reply and end the turn instead. The wording was measured with
real models across the three configured providers, on two requests with a real
fork and two without: the first version, which only said the plan must be
decided and put the rule in the tool description alone, left 5 of 16 forked
plans ending in an open choice; "ask even with a default" alone fixed that but
made the small default model ask which docstring style to use; the shipped text
had 0 of 15 open endings and 0 of 9 needless questions. The test pins it whole —
re-measure before editing it. The `exit_plan_mode` description says the same in
short, and to put the plan in the argument and not repeat it in the reply — it
is now shown in full.
Sub-agents inherit Plan mode and are read-only, but cannot enter or exit it;
their reminder says to report findings and leave the plan to the top level.
The provider tool array advertises both controls for the whole session, so mode
changes do not invalidate the prompt-cache prefix.

**General questions are not approvals.** The depth-0-only
`ask_user_question` tool uses a separate `Questioner` contract and can ask one
to four bounded single- or multi-select questions, with Other text and option
previews.
模型工具 schema 与运行时校验共用文本上限：正文 1,000、短标题 `header` 32、
选项标签 100、描述 2,000、预览 10,000、`metadata.source` 200 个 Unicode 字符。
这些字段在 schema 中声明 `minLength: 1` / `maxLength`，并以 `pattern: ".*\\S.*"`
提示至少包含一个非空白字符；运行时仍以 `trim().is_empty()` 裁决空白。工具说明
同时声明合计最多 50,000 字符。`header` 的说明明确它只是短展示标题，完整问题放在
`question`；输入超限仍由运行时拒绝，不截断或改写。标题显示由 TUI 按终端列宽
截断，不以显示宽度代替输入字符上限；多题把 `(n/总数)` 放在标题之前，让 32 字符
长标题在常见窄窗口下截断时仍保留进度。选项标签唯一、多选禁用预览、
总量与空白文本等跨字段/领域约束继续由共享 `QuestionRequest::validate` 校验。
There is no notes step after picking an option (plan 214 dropped it):
Other text already says "A, but…", and a step that appeared only for options
with a preview read as noise. An answer is recorded only as the matching tool result;
explicit cancel is a non-error result, while EOF, disconnect, a dropped reply,
or an unsupported client fails closed. Plain and TUI sessions render the
question directly (TUI questions and approvals share one FIFO modal owner), and
the native server uses a separately negotiated `question/request` reverse RPC.
Headless mode never guesses an answer.

## TUI (Phase 2, fourth slice)

The default entry point is a ratatui terminal UI. It renders **inline** (no
alternate screen, plan 38 slice 0): a full-height viewport holds the still-live
tail — the streaming answer, any running tool rows, a one-line status row, and
the input — while whatever no longer fits (finished cells, and the settled lines
of an answer still arriving) scrolls up into the terminal's **native
scrollback**, so the mouse wheel, text selection, and Cmd+F reach history
directly (the UI keeps no scroll of its own). Tool calls render as
human-readable rows (plan 38 slice 2, `crates/tui/src/toolrow.rs`): a
status-marked verb and its key argument — `● Bash` (running, cyan) over the
model's one-line summary, `✓ Read src/main.rs`, `✓ Grep TODO in src`,
`✗ Write notes.txt` (failed, red), `✓ Enter worktree feature-x`, an MCP
`server__tool` verbatim — over a few lines of the result indented under a `└`
gutter (double-limited by lines and chars, control chars sanitized, the rest
left in history/offload). A shell tool (`bash`, `powershell`) puts the command
it runs on a **row of its own** between the two (`  $ ls -la`, `  PS> …`): on
the header it shared the width with the model's summary and lost its tail to
truncation exactly when it was longest. Whitespace inside a row (a heredoc's
newlines, a tab) collapses to a space rather than vanishing and gluing the two
sides together. A call whose arguments are still streaming has no command yet,
so it gets no command row. Every built-in has a
row of its own; the raw-name-plus-JSON fallback is for source tools, and a guard
test over the catalog keeps it that way. `edit_file` shows a one-line `- old` /
`+ new` diff from its input instead. `ask_user_question` is the one row that
does not preview its result: that result is written for the model
(`Your questions have been answered: "<the full question>"="…"`), so its first
line is boilerplate and the choice sits behind a question text long enough to be
truncated away. The row instead names the question by the panel's own short
header (`Ask Layout`, or `Ask 2 questions`) and puts one line per question
under it — the header, dim, then the chosen labels (and any typed-in text) in
the row's own weight; a cancelled question is one `cancelled — no answer` line.
Answers are paired with questions by walking the result's exact entry
boundaries — `"<question>"=` after the intro sentence, then the `, ` that joins
the entries — rather than searching ahead for each question, because the one
free text an entry carries (the selected preview) can quote a later question
verbatim. That preview is skipped only by the text of the option the answer
names; an answer can join labels with `, ` and labels may nest, so when the
picked option cannot be pinned down, or its preview is not the whole of what
follows (the UI keeps only the result's first 4000 characters), the row falls
back to the plain preview rather than guess. Permission prompts, model
questions, and the provider and rewind pickers all render through one **inline
choice panel** (plan 104,
`crates/tui/src/choice.rs`) that sits directly on the composer's top rule —
not a popup centered over the viewport, so the conversation that led to the
prompt stays on screen instead of being cleared out from under it. A panel is a
brand-accented header (`▌ Bash command` — every built-in has a human name;
only an MCP tool keeps the raw name, because that is the one the user
configured), the pinned subject it acts on, a yellow one-line notice when
something warrants a pause (a hazard, a sub-agent, no OS sandbox), the
scrollable preview (a file-change diff; a plan is in the transcript instead, so
its panel has no body at all), and numbered answers: `↑↓` (or `j`/`k`) moves, `1`–`9`
picks a row directly, Enter takes the cursor row, and Esc is
always the last row — No (which ends the turn), or cancel. Approvals keep their `y`/`a`/`p`/`n`
letters for fingers that know them. The diff keeps its GitHub-style `+N -M`
summary (green/red) above the line-numbered body (plan 38 slice 6) and scrolls
with PgUp/PgDn, while the header, subject, options and key hint stay put. The
panel is live chrome, counted in the same frozen-height budget as the activity,
todo, and queued-steer rows, so a scrollback commit can never scroll it away —
and so the commit does not pause for it: what an open panel pushes off the top of the tail
goes to scrollback like anything else (plan 215; holding it back left the top of
a long answer above a bash approval on no screen and in no scrollback). The cost:
when the panel closes, the rows it frees stay blank at the top of the viewport
until new output fills them; scrollback itself stays continuous. Prompts from a
concurrent tool batch queue and are answered in order; a No stops the turn tree
that asked (see Permissions), and that tree's prompts still in the queue are
withdrawn by core and leave it unasked.

问答面板进入 `Type something else` 后，用独立的 `Composer` 维护自由回答与字素光标。
左右、Home/End、Ctrl+A/E/B/F 和按词移动沿用主输入框键位，Backspace/Delete 在光标处
按完整字素删除；普通 Enter 提交，Shift+Enter、Alt+Enter、Ctrl+J 换行，Esc 取消。
渲染和上下移动共用扣除 `Your answer > ` 前缀后的视觉行宽；长回答软折行，先按八行
窗口跟随光标，再按面板剩余高度围绕光标裁剪，不能只截取开头或把光标落到提示行。
该阶段没有绑定翻页键，编辑窗口的裁剪不追加 `PgUp/PgDn scroll`。合法问答禁止
多选搭配 preview，单选进入自由输入时没有已选预览，因此正常入口不会组合编辑器与
预览 body。通用 `Panel` 仍防御性地保证：即使调用方组合 editor 与被裁剪的 body，
也不追加翻页提示；滚动提示只属于真正响应 PgUp/PgDn 的选项阶段。
粘贴插在当前光标处，长粘贴也保留可编辑正文；换行归一化沿用入口规则。提交仍去掉
回答首尾空白，空回答不提交；每题独立清空编辑状态，主输入草稿与其历史不参与问答。

Notices — a retry, a mode switch, a resumed session, a failed turn, a turn a
No ended (`stopped — tell kloop what to do differently`, since nothing else on
screen says whose move it is) — render as
dim bracketed **notes** (`[error: provider http error: openai-responses http
403: …]`). A note **wraps** to the terminal width, continuation rows indented one
column under the bracket, so a provider's error body reads to its end instead of
being cut at the right edge; past 10 rows it stops and says how many lines it
dropped (the body of an HTTP error is only bounded at 64 KiB upstream).

**Terminal attention signals (plan 304)** travel outside the frame writer,
between draws, and never carry the subject of a prompt: only a category
(`Waiting for approval: Bash command`, `Turn completed`, `Turn failed`,
`Stopped: max rounds reached`). The TUI enables focus reporting (CSI 1004) and
treats a terminal that never reports it as unfocused. The input thread publishes
the latest focus independently of key events. The UI reads it just before
delivering alerts, after processing the agent event batch. A turn ending
(completed, failed, max rounds) or a live approval/question at the front of a
batch triggers one alert while unfocused. A turn the user ended with Esc,
Ctrl+C, or a No stays silent. If the user leaves while a batch still needs its
first alert, the notification describes the panel currently waiting for input.
The worker reports a turn outcome for model turns, including an autowake or a
slash skill that ran the model. Ordinary slash commands, rewinds, and empty
autowakes clear the busy state with `OperationFinished`. `[tui] notification` picks the transport —
`auto` (default), `bell`, `osc9`, `osc99`, `osc777`, or `off`. `auto` uses
OSC 9 for iTerm2/WezTerm/Warp, kitty's OSC 99 (title chunk, body chunk, focus
close, grouped by the process id so sessions do not replace each other), OSC
777 for Ghostty/foot/urxvt, and BEL everywhere else. Detection reads
`TERM_PROGRAM`, falls back to `LC_TERMINAL` when a multiplexer overwrites it with
its own name, then `TERM`. Inside tmux, `auto` checks the pane's effective
`allow-passthrough` at startup. It uses OSC with DCS passthrough if the setting
is `all` and the outer terminal is recognized. A value of `on` covers only
visible panes, so it uses BEL, as it does when the setting is `off` or the query
fails. Explicit OSC settings use DCS passthrough inside tmux.

The tab carries the same lifecycle separately from the desktop signal:
`Working` (orange), `Waiting` for an approval or question (blue), `Done`
(green), and `Error` (red), cleared when the process exits or the user ends a
turn. Direct iTerm2 3.7+ sessions get OSC 21337 (`status`, `indicator`,
`detail`); every terminal gets OSC 7501 (`state=working|blocked|done|error|
clear:app=kloop`, with `kind=permission|question` while blocked), which unknown
terminals ignore. `[tui] tab_status = false` turns both off.

The session opens with a **banner** (plan 38 slice 6, a rounded brand-coloured
box): `>_ kloop` — with the build stamp dim beside the title, `v0.1.0 (2319ea3)`
(plan 161) — over the model, cwd, git branch, and starting mode, then it
scrolls into scrollback as the conversation grows. The cwd contracts the process
home directory (`std::env::home_dir()`, the same lookup the permission layer
uses) to `~`, so the header stays short. The stamp is the crate
version plus the commit `crates/cli/build.rs` embedded at compile time, so a
running kloop says which source it was built from; the sha names the commit the
build sat on, not a claim that the tree was clean. Outside a checkout there is
no commit and the stamp is the bare version; `KLOOP_BUILD_SHA` (at build time)
and `KLOOP_VERSION` (at run time) override it. A box too narrow for the whole
stamp drops it rather than showing half a sha, which would name another commit. Colour uses a restrained
palette: a vivid **cyan-blue** RGB accent (`#4fb3c8`) marks kloop itself (the
banner, working spinner, and mode badge), ANSI **cyan** marks input/selection/
status (the `›` prompt, running tool marks, and approval action bar),
**green**/**red** are success/additions and errors/deletions, and secondary text
is dim. The custom brand colour intentionally stays separate from semantic
cyan, so agent chrome remains recognizable without the previous pink cast.

Assistant messages render as **markdown** (plan 38 slice 1, `crates/tui/src/markdown.rs`
via `pulldown-cmark`): headings and `**bold**`/`*italic*`/`~~strike~~` weight,
inline `code`, fenced code blocks, ordered and unordered lists with a hanging
indent, block quotes with a `│` bar, and GitHub-style tables drawn with
box-drawing borders (`┌┬┐ ├┼┤ └┴┘`) and per-column alignment. A single newline
inside a paragraph reflows to a space (CommonMark soft break), so answers re-wrap
to the terminal width. Widths are measured per **grapheme cluster** with the same
`text_layout` helper the composer uses, never as a per-char sum: a ZWJ family
emoji is 2 columns, not 8, and `❤️` is 2, not 1, so a table's borders line up and
a paragraph does not wrap a column early around them. Only code blocks expand
tabs; prose that reaches the renderer with one has it counted as the one column
`UnicodeWidthStr` gives it and dropped by ratatui, which is why paste expands
tabs on the way in (below).

Emphasis is ranked so a **verdict** survives the prose around it (plan 114): bold
spans and `#`/`##` headings take the brand accent, so the conclusion a model marks
up is the brightest thing in its own paragraph, while code carries a foreground
only — ANSI cyan, no filled background. (The dim-grey chip behind every span made
dense review prose read as a wall of blocks: `30s`, `status=0` and the like
outweighed the sentence that judged them.) Fenced blocks are set off by a
two-column indent rather than a padded rectangle, a thematic break (`---`) is a
short 16-column dash run rather than a full-width bar (a four-finding review
writes four of them, and it stays distinct from the full-width rule that closes a
turn), list bullets change glyph by depth (`•`, `-`, `·`) so nesting reads as
nesting, a list keeps the blank lines its author wrote — item by item, from the
source line above each one, not from whether the list as a whole is loose: one
blank line late in a list makes all of it loose, and the items above it may be
in scrollback already (plan 215), so `- a`/`- b`/blank/`- c` keeps `a` and `b`
tight and sets `c` off — and a link keeps its URL in dim
parentheses after the text — a terminal cannot click the underline. The base
prompt carries the other half of this: lead a finding with its conclusion, in
bold, then the reasoning.

Fenced code blocks that name a supported language are **syntax-highlighted**
(plan 38 slice 7, `synoptic`): a tight theme-safe palette — keywords magenta,
strings green, comments dim, types/functions cyan, everything else (operators and
digits included, or a shell block lights up every `.`, `/` and `=1`) plain, and
never yellow/blue. While a
message is still streaming, the part up to the last **stable boundary** — a whole
blank line, a closed code fence, or the start of the line where the last block
begins — is rendered as markdown and the forming tail shows raw, so a
half-written table never reflows mid-stream. The last of those is what lets a
long tight list settle item by item: it has no blank line in it until it ends,
and every block above the last one is closed — only the open one can still be
continued, gain a row, or turn into a setext heading (plan 215's real-model run
caught a sixty-item list clipped for three seconds before this). A message that ends
inside an open code fence renders whole — the parser closes the fence at the end
— so code shows highlighted as it is written. The streaming render also says how
many of its lines are **settled**: `markdown_lines` of the finished message will
start with exactly those lines, styles included, whatever arrives next. That is
what lets the commit freeze a long answer line by line while it is still arriving
(below), and it rests on a property the renderer keeps on purpose — nothing may
reach back across a boundary and change what is above it. List spacing did, and
now follows the source locally (above); the known exceptions are a
reference-style link defined below its use (the render appends ` (url)` once the
definition arrives) and an HTML block spanning blank lines (`<details>` and the
like). Both are rare in model output and cost a line or two repeated or dropped
at the seam, so they are accepted (plan 215). Only whole lines count toward a
boundary (`para` then a line of spaces can still become one paragraph), and a
fence line inside an open fence stops the settled part just above it: until the
outer fence closes, the prefix cannot know `normalize_nested_fences` will
lengthen it. Code settles line by line because synoptic tokenizes left to right
with no lookahead — a block comment still open colours its lines the same as one
already closed.

Structure (`crates/tui`): the agent runs on its own tokio task and owns
`History`; `ChannelUi` implements `Ui`, `Approver`, and `Questioner` by
forwarding everything as events over an mpsc channel (approval/question answers
travel back over oneshots; dropped question replies are Unavailable rather than
invented answers). Questions and approvals share one FIFO modal owner so
concurrent interactions never overlap. Keys arrive from a dedicated
poll thread (`poll(200ms)+read`, not crossterm's `EventStream`), so the reader
lock is released between polls and shutdown is observed within 200ms; the
viewport's construction probe is the only cursor query, and it runs before the
thread starts. A panic hook installed for the session sends `Quit` so the single
UI owner restores the terminal, then chains the hook it found; `run` puts that
hook back before returning instead of leaving the session's hook (and its event
sender) in front for the rest of the process.
The UI loop `select!`s those key events against agent events, folds both into
pure state (`App`, whose `cells` are the uncommitted tail), and renders via
pure cell→line functions — which is what makes the transcript logic testable
without a terminal. `Terminal::draw` owns autoresize. After a completed frame,
the backend captures one physical size and pins `Backend::size()` through
confirmation, any irreversible overflow commit, and its repaint. If the captured
geometry already differs from the completed frame, the loop redraws first;
repeated resize churn skips commit for that frame. Once lines must freeze,
`insert_before` writes them to native scrollback, clear succeeds, the App drains
the cells that left whole, and the loop immediately repaints the tail while the
size fence is still held. The first draw is not handed to the terminal before
this: it overflows, so its top is clipped until the commit, and it goes out in
the same synchronized frame as the commit and the repaint — handed over alone, a
line would be on no screen and in no scrollback for one frame (plan 215). The rule the commit keeps is that **every rendered line
is either on screen or in scrollback** (plan 215): `draw` bottom-anchors the tail
and clips what does not fit, so whatever overflows is frozen — exactly that much,
so a tall final message (the last turn on `-c` resume, trailed by a one-line
note) is never stranded behind a full-screen blank pad (plan 99). Freezing goes
by line. Each cell says how tall it is on screen, how many of its leading lines
are settled, and whether it may leave whole (`render::FramePlan`, whose one plan
per frame both the draw and the commit read, so the lines written to scrollback
are the lines that were on screen); one pure `freeze_target` lets cells leave whole while they fit in the
overflow, then freezes the settled prefix of the next one down to exactly the
overflow, and the viewport picks that cell up one line below the seam. A finished
cell is settled throughout and may leave. A streaming answer is settled as far
as its streaming render says and stays put — it can still grow, or be replaced
on completion (a replacement that does not continue the old text gives up the
seam, so a stretch of scrollback repeats rather than goes missing). Live
thinking is one clock line and stays. A waiting plan is settled throughout but
stays, since its answer appends to it. A running tool or sub-agent row is
settled nowhere and holds its place until the tail from it on is four screens
tall — nothing grows behind it while the model waits on it. A running background
task or queued message row is replaced in place, so settled nowhere, but it goes
whenever the tail needs the room, because once frozen its terminal update is
appended as a row of its own; one that does not fit the overflow goes whole,
leaving a few blank rows at the top rather than a clipped one. Otherwise the
last cell never leaves whole — the overflow is always less than what is live —
and only gives up its settled prefix. The one case
the rule cannot cover is a forming part that is itself taller than the viewport:
in practice a table still being written that is taller than the screen, which
reaches scrollback once it is complete. Earlier the commit had four ways to hold
a top back — a streaming answer, the last cell, a running row, an open panel —
and plans 99, 121 and 214 each opened one of them a little; plan 215 turned the
rule around. A width change counts the head's frozen prefix as zero (it was
wrapped for another width), so the cell comes back whole and re-freezes, and
scrollback repeats a stretch (plan 121). Because
the inline viewport is the full terminal height,
`insert_before` runs Ratatui's default path (the `scrolling-regions` cargo
feature is deliberately off): it scrolls committed lines into scrollback with
plain line feeds (`append_lines`) at the bottom row, not the DECSTBM one-row
scroll region that iTerm2 smears. Each `insert_before` on a full-height viewport
costs one full-screen scroll + clear regardless of how tall the block is, so a
`-c` resume that commits a long backlog coalesces it into a few tall batches
(capped rows each) rather than one `insert_before` per cell — the difference
between a resume that lands at once and one that visibly scrolls the whole
history for seconds. A batch taller than `u16::MAX` rows — one cell holding a
huge `-c` output, committed on a narrow terminal — is cut into insertable
pieces; the height argument is a `u16`, so the cast used to wrap and commit the
rest nowhere. That default path blits every buffer cell verbatim,
including the `" "` placeholder each wide (CJK/emoji) grapheme reserves for its
second column; `Terminal::draw`'s diff drops those but `insert_before` does not,
so the backend wrapper mirrors that skip for every draw — otherwise
committed-to-scrollback CJK reads `关 键 逻 辑` while the live tail reads `关键逻辑`.
That default path also ends by clearing the whole inline viewport, which is
where the commit could go visibly wrong: ratatui-crossterm flushes each command
on its own, so the clear used to reach the terminal by itself and the screen sat
blank until the repaint arrived — and `Terminal::clear` opens by asking the
terminal where the cursor is (`ESC[6n`), a reply that waits on crossterm's
reader lock, held for up to one 200ms input poll. Measured through the PTY
harness, that left the screen black for 205–335ms per commit. So kloop adds no
clear of its own (`insert_before` already did it), buffers every byte of a frame
into one write wrapped in synchronized output (DEC mode 2026, ignored by
terminals without it) — clear and repaint are presented as one update instead of
a blank screen followed by a repaint — and stops querying the cursor after the
viewport exists. The construction probe is the only `ESC[6n` the TUI sends; every
later query (a commit's clear, a resize's anchoring) answers from the position
the last frame set, which is where the cursor actually is because kloop owns the
terminal. A shrink can leave that cached row below the new bottom; it is clamped
to the current size first, mirroring the terminal, because ratatui's inline
resize would otherwise anchor the viewport at an off-screen row. That takes the
round trip out of the commit and makes a resize
independent of a CPR reply: a front-end can hand the terminal to another client
without taking kloop down when that client resizes the pane. If even the
construction probe gets no reply, the backend falls back to the origin — a
full-height viewport computes the same top row from any answer — after
crossterm's 2s timeout, and the session still starts.
A resize that arrives during the transaction
becomes visible only to the next frame, so commit and repaint cannot split across
two geometries. Key handling receives the final repaint's viewport. Composer wrapping,
cursor projection, visible height, and ↑/↓ navigation likewise come from one
canonical visual-row layout.
Streaming deltas are drained in batches so a burst of tokens redraws once, not
per token.

A frame derives its expensive parts **once** (plan 263). `render::FramePlan`
holds the rendered tail cells, the mutable chrome above the composer, and the
composer's own wrapped rows; the draw and the overflow commit read that one
plan, where the commit used to render the whole tail again, and the repaint
after a commit plans again because the tail it draws is a different one. Cells
that cannot change are memoized across frames in `render::ShownCache`, keyed by
the cell itself (content, width, liveness) rather than by a revision the App
would have to maintain: a sealed answer above a streaming one is parsed on the
frame it enters the cache and never again, and the open last cell — the one
whose text is arriving — is the only one re-parsed every frame. A frame
therefore costs a bounded number of markdown parses that does not grow with the
length of the answer or the number of consumers (a test counts parser runs
through the real draw path); the transcript builder also clones only the lines
that can still fit the viewport. Work that blocks — an `@` completion walk over
the whole tree, an OS clipboard read with PNG encoding, a dropped image file's
read, a `git` branch lookup after a cwd change — runs on the blocking pool and
reports back over a task channel; the loop drops a result whose query or
directory it has already moved past (a dismissed completion menu bumps a popup
generation, which is what invalidates a search the same unchanged token would
otherwise let reopen it), and file searches are debounced so a burst of
keystrokes starts one walk rather than one per key. A paste reserves its
`[Image #N]` in the draft when the key is pressed: the label is ordinary draft
content from that moment, so edits carry it along, a second paste lands after
the first, and the bytes fill that exact label when they arrive (a read that
produces no image replaces the label with the paste's text in one splice, in
whichever draft holds the label, running the same post-edit boundary repair a
normal edit does (a fallback that starts with a combining mark would otherwise
glue itself to the label before it), with the cursor keeping its distance past
the label (text typed while the read ran stays behind it) and snapped to a
grapheme boundary — the two sides can join into one, so deleting
the label and inserting at its old start is not the same edit; a label deleted,
or a draft sent or cleared meanwhile, is refused — with a note when the draft
itself went). History recall
swaps documents, so the reserved draft is looked up alongside the visible one:
the image lands in the input it was pasted into and is waiting when the user
returns, and the swap advances the document generation a held submit is bound
to. Filling a label changes no text and no cursor, so a completion menu opened
while the bytes loaded stays open. Enter is held while a paste is loading and,
once it lands, submits the draft directly rather than replaying the key: same
document and no panel or popup on the keyboard, or not at all. An image can
therefore never ride the next message instead of the one the user sent, and a
held Enter can never answer an approval that appeared while the bytes were
loading.

Keys follow Claude Code: Enter sends when idle, or **steers** while a turn runs
(the text waits in a queued area above the composer until the model actually
receives it — see below); **Esc** is about the composer first: while it holds
anything (text or an attached image) Esc is a **two-tap clear** — the first
press arms a "press
esc again to clear input" hint, the second clears, any other key disarms, the
same shape as Ctrl+C. Only once there is nothing left to lose does Esc reach the
running turn, where it interrupts on the **first** press (nothing to confirm).
So a half-written message cannot be dropped by a single key aimed at the turn,
and the status line and footer name whichever of the two the next press will do; **Ctrl+C** is a two-tap exit (the first press arms a "press Ctrl+C again
to exit" hint, the second quits, any other key disarms) — the same everywhere,
including inside a choice panel, so it is the single quit path (Ctrl+D is
disabled); Ctrl+R (idle) opens the rewind picker (see
[Fork](#fork-and-rewind)). Scrolling back through history is the terminal's job
now (native scrollback). While a choice panel is selecting an option it captures
the keyboard, with the same keys on every surface: ↑↓ (or j/k) move, 1–9 pick a row, Enter
takes the cursor row, Esc is the last row (No / cancel), and PgUp/PgDn scroll
a tall preview. Approvals also answer to y/a/p/n.
`--plain` keeps the old line-based REPL; `--mock` stays on plain output.

The input is a **multi-line composer** (Plan 38 slice 3, hardened by Plan 76,
`crates/tui/src/composer.rs`) with a `›` prompt over a dim placeholder when
empty. Its document coordinates are strong UTF-8 byte offsets, but the cursor
only lands on extended-grapheme boundaries: **Left/Right, Backspace, and forward
Delete** cross a whole combining sequence, ZWJ emoji, skin-tone emoji, flag, or
wide glyph. Home/End retain hard logical-line semantics; **↑/↓ follow soft-wrapped
visual rows** at the current viewport width, preserve a display-column goal over
short/CJK rows, and enter history only at the first/last visual row. One canonical
layout drives wrapping, cursor row/column, the eight-row window, and composer
height, so Unicode scalar count, grapheme boundaries, display columns, and visual
rows are never treated as interchangeable coordinates. On Unix, kloop
best-effort requests the terminal's keyboard-enhancement disambiguation mode;
when the terminal and any multiplexer/SSH hop pass CSI-u through,
**Shift+Enter** inserts a newline instead of submitting. **Alt+Enter / Ctrl+J**
do the same, with Ctrl+J remaining the reliable fallback for legacy terminals
that encode Shift+Enter as ordinary Enter. Composer newline keys keep this
meaning while a completion menu is open; bare **Tab / Enter** still accepts the
highlighted completion. **Alt+letter** is a Meta chord, not text: macOS Terminal
sends Option+← as `ESC b`, which crossterm parses as Alt+'b', so an unbound
Alt+char (Alt+Q) is swallowed rather than typed, and an `AltGr` letter (which
reaches Windows as Ctrl+Alt) is swallowed too (plan 213).

**Ctrl+A / Ctrl+E** jump to the hard line start / end and **Ctrl+B / Ctrl+F**
step one grapheme, matching the arrows and Home/End. Readline **word motion** is
bound: **Alt+B / Alt+F**, **Alt+←/→** and **Ctrl+←/→**. A **word** here is a
character class, not a dictionary one: letters, digits and `_` are one run,
punctuation another, the whitespace between them is skipped, and `\n` counts as
whitespace so motion crosses hard lines. A CJK run is therefore a single word, and
every step stays on a grapheme boundary. **Nothing here deletes**: with no undo
(plan 211), one press of Backspace/Delete removes exactly one unit the user can
see — a grapheme, or a whole atom (a large paste or an image, both described
below). An atom is larger than a grapheme, but it is a single visible item that
pasting again brings back, so a slip costs one re-paste rather than typed text
the user never saw go. Range deletes — Ctrl+W, Ctrl+U, Ctrl+K, Alt+D, and the Meta
Backspace/Delete chords — are left unbound, and the kill ring is out of scope.

A large text paste becomes an indivisible, range-addressed **paste atom** with a
stable ID. Its `[Pasted #N: M chars · <preview>]` label shows the payload's first
non-blank line (whitespace folded to single spaces, control characters dropped,
cut to 24 columns; a whitespace-only paste has no preview) — the count alone let
a clipboard holding only the tail of the intended selection go out unnoticed.
The label is only a projection: submission,
command submission (`/name <paste>` reaches the command — the skill, the
summarizer — as its content, not as a label), history recall, draft restore,
and steering expand that exact payload once, while
identical text typed by the user remains literal. The label is a **composer**
affordance only — once the turn is sent, the transcript echoes the expanded text
in full (the same text a resumed session replays out of history). Bracketed paste canonicalizes
at the TUI ingress: CRLF and CR line endings become the Composer's LF logical
newline, a tab becomes four spaces (a raw `\t` counts one column in the layout
but ratatui filters the control char out, so it would shift the cursor and show
nothing), and every other control character is dropped — surrounding spaces and
trailing newlines are preserved (no trim). Word scans treat an atom as one cell, so a word step never stops on the
spaces or punctuation inside its label; adjacent Backspace/Delete removes it
whole. The cursor never rests inside a label: the visual layout reads the display
text alone and can draw such a byte, so `up`/`down` land on the atom's edge (start
when stepping up, end when stepping down). A range edit that cuts one — completion
accept — materializes its payload before editing.
**Ctrl+V / Alt+V** pastes an image straight off the OS clipboard (a screenshot,
browser copy, or Finder-copied file); a pasted or dragged single-line
**image-file path** attaches too, while ordinary bracketed paste remains text.
Both reuse the `--image` ingestion in `crates/tui/src/clipboard.rs` via `arboard`.
A pasted path is opened with `O_NONBLOCK` before `fstat` on Unix (Windows checks
metadata first) and must be a regular file within the same 5 MiB cap; otherwise
the path stays a text paste and a note says why — a FIFO must never park the
blocking pool, and an oversized file is refused from metadata before any bytes
are read (the read itself is bounded as well). The blocking read runs under a
10-second deadline because a hard-mounted network file can stall `open`, `stat`,
or `read` indefinitely. The deadline releases the loop and a held Enter, but it
cannot cancel the thread: a timed-out read finishes on its own and its result is
dropped. At most four pasted-image probes may occupy blocking threads at once;
when all four are held by reads that have not returned, a new path is not started
or queued — it falls back to text with a note, so a dead mount cannot consume the
pool shared by file search and clipboard work.

**图片也是原子(plan 242,照 codex)**:粘贴时在光标处插入 `[Image #N]`,与文字
随意混排;光标进不去、按词移动一步跨过、相邻 Backspace/Delete 整块删掉，与粘贴
占位同一套规则。**编号在一次输入里按粘贴先后递增、不复用也不重编**(用户
2026-10-28 定，不照 codex 的连续重编):删掉一张，其余编号不变，用户才认得出删的
是哪张;新图取这次输入用过的最大号 + 1,删掉的号不再出现。最大号记在草稿上：提交
或清空后下一条输入从 #1 重新开始，↑ 翻回的旧草稿、中断放回的草稿、slash 命令留下
的图都接着各自的号(slash 命令一张图都没留下时，下一条同样从 #1 起)。因此不同消息里的 `[Image #1]` 指的是各自那条消息里的图。
图片没有文字形态，所以切进标签的范围编辑(补全替换)直接删掉那张图，而不是像粘贴
占位那样展开;插入图片、或打字/删除让相邻字素粘到标签上(组合符跟在后面、Prepend
字符在前面)时，则在粘连的一侧补一个空格隔开，图片不丢——一次按键不会删掉一张图。
原子在输入框里以青色显示。
提交时正文在前、`[Image #N]` 原样留在正文里，图片按占位在正文里出现的先后跟在
后面：每张图在正文里恰有一个占位，所以第 k 张就是读者从左往右遇到的第 k 个
`[Image #N]`,与编号大小无关(用户 2026-10-28 定);`--image` 的图排在它们之后。
**前提是正文里没有用户自己带进来的 `[Image #N]` 字面量**(手敲的，或粘进来的旧消息
——大段粘贴展开后照样吐出这行字):按先后数时它也算一个占位，会把其后真实占位的
对应整体挪一位。composer 分得清哪些是原子，模型分不清;这一点不设守卫，按罕见情形
接受。**不在每张图前另加标签文本块**:OpenAI chat 与 Responses 适配器把一条用户
消息的文本块拼成一段、图片统一放到最后，单独的标签会被粘到正文末尾——“正文在前、
图片块按序在后”是三条 provider 路径都能原样保住的唯一块顺序。
steer 同样带上正文里的图片(见 Steering 一节)。图片数据以 `Arc` 共享，草稿进历史、
↑ 翻回时图片随之恢复;slash 命令只收文字，命令行里的图片留在输入框作为下一条草稿;
turn 在模型产出任何东西前被打断时，提交时的草稿原样放回(图片在原位),此后的
`--image` 图接在末尾。转录回显与 resume 回放一致：正文一行，每张图另起一行
`[image: {media_type}]`。连按两次 Esc 清空草稿时图片随正文一起清掉。

Copying two lines therefore keeps one logical newline between them even when the
terminal supplies CRLF or CR bytes.

Typing a **`/`** at the start of the line or a **`@`** that starts a mention
opens a **completion menu** (plan 38 slice 4, `crates/tui/src/menu.rs`) that
floats just above the composer: `/` filters the slash-command catalog (built-ins
plus loaded skills and user commands — the same set `commands::run` dispatches),
and `@` lists files, searched from the project cwd off-thread with the same
`ignore` crate the `grep`/`glob` tools use (`kloop_core::fs_complete`, so it
honors .gitignore and prunes `.git`/`.hg`/`.svn`/`.jj` — one predicate over all
four, whether each is a directory or a worktree pointer file; otherwise an empty
query in a git repo fills the scan cap with `.git/objects`).
提及起点与正文注入共用 `kloop_core::mention::starts_mention`。文本开头、空白、ASCII 开括号或引号
（`( [ { < " '`）和非 ASCII 非字母数字字符直接提供边界。紧邻 `@` 的是非 ASCII 字母数字时才回扫。
紧接 ASCII 字母数字的「和」「与」「與」「及」「或」「と」「や」和以「的」结尾的文字段按正文分隔，
例如 `请看@Makefile和@b.rs` 和 `macOS/Linux的@a.rs`。其余字母数字段连同 `-`、`_`、`+` 一起回看，
段前遇到 `/`、`\` 或 `@` 时保留为原路径，例如 `assets/logo-图标@2x` 和 `@logo图标@2x`。
TUI 从光标前最后一个合法 `@` 开始替换，闭合后直接结束查询。CJK 句读（`。，、；：！？…～`）结束当前提及。
例如 `请看@a.rs。详见v1.2` 会保持菜单关闭；新的合法 `@` 仍能开启补全，例如 `@a.rs，@b.rs` 的第二个。
这些句读结束当前查询，同一查询的后续字符不会让它重开。补全含这些句读的文件名时，在模糊查询里跳过它们，
例如 `@docs/你好世界` 可选中 `docs/你好，世界.md` 并插入完整路径。连接词/「的」规则与路径同形时
按正文优先，例如 `assets/Makefile和@2x.md`、`@logo和@2x` 可能被拆成提及；彻底区分需要显式转义，当前
规则不提供。
括号和方向引号按栈配对，`(@app/(auth)/login.tsx)` 到最外层 `)` 才闭合。普通引号只闭合同种引号开头的
提及，`@docs/O'Brien.md` 的撇号参与查询。

**↑/↓** move the selection, **Tab / Enter** complete the highlighted entry into the
composer (Enter completes rather than submits while the menu is open), **Esc**
dismisses it, and every other key edits the query and re-filters. At most one
menu is open at a time, and a pending approval prompt or rewind picker takes
precedence. The slash menu is suppressed
while a turn runs, but a `/` line typed then is not automatically steering text:
when its first word names a known command or skill — the same catalog the menu
lists — the draft stays in the composer and a hint row above it says the
command runs once the turn ends (press Enter again then). Any other `/` line
(`/usr/bin is wrong`) steers as usual. A submitted slash line
echoes into the transcript like a user turn — it records no user message, but
`/compact` can work for a minute, and the echo is what says the command was
accepted. Trigger detection carries the exact byte range and cursor identity
through file search and popup accept; late results with the same query at
another position are rejected instead of editing the wrong token. A token that
falls inside a **paste atom's label** does not trigger at all: a big paste whose
preview ends in `@` leaves the cursor on `@]`, whose `]` matches a path like
`app/[id]/page.tsx`, and accepting a completion there would rewrite the whole
paste the label stands for.

While a turn runs, an **animated status line** (plan 38 slice 5,
`crates/tui/src/anim.rs`) sits just above the composer: a braille spinner, a
"shimmer" light band sweeping the verb, and `(elapsed · esc to interrupt)` —
or `(elapsed · esc esc to clear input)` while a draft sits in the composer,
since that is what the key would actually do. Between the two taps the row is
replaced by the unmissable `press esc again to clear input`, in the same slot
Ctrl+C's `press Ctrl+C again to exit` uses (and it shows when idle too, where
there is no activity row otherwise). The
**footer** carries the mode badge, the session's git branch, and the key hints
on the left and the **system status** — model name and a context gauge
(`model · N% ctx`, refreshed at the end
of every agent round from the same usage accounting `/cost` reads, so a
long turn's gauge moves while it runs, and once more after a slash command, so
`/compact` and `/clear` move it without any turn at all) — flush right (dropped
on a narrow row so the left side wins). The branch is omitted outside a
repository and cut with `…` past 24 columns; it sits before the hints so the
branch survives a narrow row. Leaving a worktree re-reads the original
checkout's branch (the core event says only "left the worktree"), and the
completion menu replaces just the hints, so neither the badge nor the branch
ever disappears. The bar therefore reads
`[manual]  main · shift+Tab mode · Ctrl+R rewind · Ctrl+C to exit`: the banner
that first names the branch scrolls into scrollback, the footer does not. 百分比
分母来自当前路由的配置窗口：成功的
provider/model 切换把重算后的窗口与路由一起送到 TUI，不能沿用启动时的值；
未知窗口显示估算 token 数。运行中的操作同时冻结路由与窗口，结束后才展示新选择，
旧 revision 的切换事件不能覆盖新窗口。`/clear` 与 rewind 也同步新会话的窗口。
A **thinking block** shows a CC-style verb and
elapsed rather than its text: `∗ Thinking… (Xs)` while it streams, `∗ Thought for
Xs` once sealed. The animation self-drives — a frame tick wakes the loop only
while a turn runs, so an idle session redraws on nothing and spends no CPU (tokio
plays the FrameRequester role); `KLOOP_NO_ANIM` (or a `dumb` terminal) freezes
the spinner and drops the shimmer for reduced motion. The pure `App` has no
clock — the event loop owns the timing and feeds it in as a `Hud` each frame.
When the turn stops, that same clock stamps a **closing rule** into the transcript
(plan 114): a dim full-width `── Worked for 12m05s ───…`. A turn that simply stops
producing output leaves the screen looking like it is still working; this is where
the eye stops, and once both turns are in scrollback it is the seam between them.

`--resume` replays the saved session into the tail (user/assistant text plus
tool status rows re-derived from the recorded tool_use/tool_result pairs); a
long history scrolls straight into native scrollback, so a resumed session
starts with its recent conversation visible instead of a blank screen. What it
replays is the conversation, not the plumbing (plan 116): a user-role message is
not necessarily the user talking — the inbox reinjects sub-agent results,
background program/workflow/shell reports, scheduled prompts and peer messages as
user text so the model folds them in, hook stdout and harness reminders
(todos, changed reads, truncation/stream-resume/structured-output nudges) ride
the same way, compaction swaps a folded prefix for its runtime-written
anchors, a summary marker and restored files, and a summarizing rewind opens
its branch with what the dropped turns learned (`BranchSummary`). So the
**producer records what it made**:
`Message.injected` carries a `kloop_protocol::Injected` kind (internal, like
`provider_provenance` — adapters build request wire field by field, so it never
reaches a provider), and replay reads that. Steering gives back what the user
typed; every other kind collapses to a one-line note carrying its own id
(`sub-agent result · agent-1`), so two reinjections in one turn stay apart,
instead of pasting a sub-agent's twenty-thousand-character summary into the
transcript as if it had been typed. Matching the framing prose instead would
break the moment that prose is reworded — which is exactly what happened while
this was being written. A run of thinking blocks (no timing survives on disk, so
each renders the same bare `∗ Thought`) folds into one row, keeping every block's
text behind it.

`kloop app-server`（别名 `kloop --serve`）通过 stdio 提供 JSON-RPC 2.0 原生 agent
协议，协议版本为 `1.0`；`initialize` 拒绝其他版本，不做降级。core 向所有前端
发送同一套 Event 流。

服务端根模块保留 serve/write loop、私有 `Server` 与线程/交互状态、握手、完整
方法分发表和交互响应路由。`dto.rs` 承载公开 DTO 与注入回调，并从根模块重导出；
`params.rs` 负责参数解析、运行时映射与错误分类。`methods/{threads,query,turn}.rs`
分别实现线程生命周期、查询/provider 切换入队和 turn 操作，共享原来的私有字段；
`methods.rs` 仅声明三个子模块。`worker.rs` 拥有每线程 History、操作串行化及
turn/命令执行，`thread_ui.rs` 适配事件、审批和提问；两者共用原来的状态与交互回执。

**Transport and read loop.** Inbound frames are read as bounded bytes, not as an
unbounded `lines()` stream: a frame over 8 MiB is drained to its newline and
answered with `PARSE_ERROR` (`id:null`), and a frame that is not UTF-8 gets the
same answer. Neither ends the server — later requests keep working from a clean
line boundary. Only a real input IO error ends `serve`, and even then it runs
the normal shutdown (cancel every turn, clear pending interactions, let the
writer drain). Outbound frames are serialized once and queued as bytes: the
writer only appends the newline. The output queue is deliberately unbounded
(same choice as the event ring's non-blocking publish): a client that stops
reading stdout makes memory grow instead of applying backpressure that could
deadlock a turn or its cancellation. Read-only methods that may touch whole
transcripts (`thread/list`, `thread/read`, `config/read`, `skills/list`) run on
the blocking pool, so a large page or a dormant-session replay cannot hold up
approvals or `turn/interrupt`; JSON-RPC responses may therefore arrive out of
order, and clients match them by id. Thread creation (`thread/start`,
`thread/resume`, `thread/fork`) uses the same pool for its per-thread Config
build: the read loop starts the build, keeps reading, and registers the thread
and answers the request when the finished handle comes back — so a slow context
gather, sandbox, or skills scan on one thread cannot delay another thread's
interrupt. When input ends, a shutdown token cancels running turns, stops idle
deliveries and releases pending interactions. Workers answer queued provider
operations and emit `turn/completed` with `aborted` for accepted turns that have
yet to start. Accepted builds and reads have a bounded grace for their responses.
The asynchronous read task owns the output sender and can answer with an error
while its blocking work is still running. The read loop owns each unregistered
fork's removal guard and drops it before returning a build error. The async
task awaiting the build sends a completion to the read loop even if the factory
panics. When a build times out, the writer gets a bounded flush. The CLI shuts
the runtime down with a deadline: a blocking task cannot be aborted, and the
default runtime drop would wait for it. After a non-model operation (`/provider`,
`thread/provider/switch`, a slash command) releases the thread's single-flight
gate, the worker re-announces a non-empty inbox: a steer or scheduled delivery
that arrived while `running` was already set would otherwise sit there until an
unrelated event. A model turn instead re-announces only activity that arrived
during it: a turn blocked by a `pre_turn` hook exits without draining the queue,
and waking that same batch again would run the hook forever.

**Provider catalog and session route.** `provider/catalog/read {}` returns only configured provider IDs, API families, ordered model allowlists, fallback models, and bounded availability codes. Credentials, endpoints, and private provenance never cross this boundary. `thread/start {cwd?, provider_id?, model?}` selects the initial route. `thread/provider/switch {thread_id, provider_id, model?, expected_route_revision}` is idle-only, shares the turn/compact single-flight gate, and appends a typed durable transition before publishing the new route and the sequenced `thread/provider/changed` event. A `/provider …` turn input on the idle path goes through the same transaction and publishes the route before its success text, so a client that reacts by reading `thread/read` or `thread/events/sync` sees the route it was just told about. The response, changed event, and route-aware snapshots carry the same bounded `continuity` (`preserved` or `filtered`) and the route's `effort` (absent when no effort field is sent; a route read off disk reports what a session there would start at, since effort is session-local — see **Reasoning effort** below). A switch creates no turn, message, terminal, or usage record; typed busy/CAS, unavailable targets, and persistence failures leave the old route untouched. `model` and `provider_id` are trimmed before lookup, so `" m "` and `"m"` name the same allowlisted model; one parser serves `thread/start` and `thread/provider/switch`.


**Handshake.** `initialize {client_info, protocol_version, capabilities}` →
`{server_info, protocol_version, capabilities}` accepts exactly protocol `"1.0"`
and gates every other method until it succeeds. Plan 63 changes the scoped
approval schema in place because the native protocol had no external users; it
does not add a compatibility adapter, fallback, alias, or silent downgrade.
The same rule covers the number itself: the wire evolves in place and the
version does not move with it (plan 92 had bumped it to `"2.0"`; it went back
to `"1.0"` on 2026-09-23).
Capabilities are structured: `{streaming, subagents, mcp,
images, approvals:{scopes:["once","workspace_session","project"]}, questions,
events:{sequence:true,sync:true,snapshot:true}, threads:{list,
read,resume,fork}, providers:{catalog:true,switch:true}, config:{read}, skills:{list},
mcp_servers:{status}}`. Event recovery is part of the only current protocol contract,
not an opt-in compatibility switch; the Desktop adapter rejects a server that does
not advertise all three event capabilities.

**Methods:** `thread/start {cwd?, provider_id?, model?}` → `{thread:{id,route}}`;
`thread/list {limit?, cursor?}` → `{threads, next_cursor}` (newest first,
sub-agent sidechains hidden, `limit` capped at 500); `thread/read {thread_id}` →
`{thread:{id,cwd,route,resumable,forked_from,messages,terminals}}`;
`thread/resume {thread_id}` and `thread/fork {thread_id, cut?}` →
`{thread:{id,cwd,route,resumable}, message_count}`; `turn/start {thread_id,
input}` → `{turn:{id}}`, `turn/steer {thread_id, input, expected_turn_id?}` →
`{turn_id}` (see **Steering** for the window it is admitted against),
`turn/interrupt {thread_id}`. Old rollouts without route timelines are rejected,
not migrated. A `thread_id` the client supplies must be ASCII letters, digits,
`.`, `-` or `_` and cannot start with `.` — server-minted ids
(`YYYYMMDD-HHMMSS[-N]`) always are, and the constraint is what lets a thread id
be used unescaped as a filename, an HTTP header value, and a log field.
`input` is a string or an array of content parts
(`{type:"text",text}` / `{type:"image",source:{…}}`), the same for `turn/start`
and `turn/steer`; image parts follow the text (for a steer, the framed steering
text). A part that is neither text nor an image is refused (`INVALID_PARAMS`) by
both, in the one shared parser, rather than reaching a provider that rejects or
drops it.

**Read-only discovery:** `provider/catalog/read {}` returns configured provider IDs, API families, ordered model allowlists, and bounded availability codes; `config/read {cwd? | thread_id?}` returns an explicit non-sensitive allowlist including the active route; `skills/list {cwd? | thread_id?, force_reload?}` returns skill metadata without bodies, allowed-tool rules, or user commands; and `mcp_server_status/list {}` returns the immutable startup discovery snapshot. Read methods reject unknown parameters, accept at most one scope selector, and canonicalize cwd before invoking their reader.

Every thread is its own tokio task owning a History and a session provider state. Turns, manual compaction, and child admission freeze a `FrozenProviderRoute`/`FrozenProviderAttempt`; later switches cannot change an in-flight request or a running child. Canonical history is never rewritten by a switch. Only a durable route change — an explicit switch, or the `reopened` revision a session writes when it opens on a different route than it was written on — may authorize a lossy reasoning request view; exact-compatible A→B→A replay remains byte-preserving. `thread/resume` and `thread/fork` take no provider/model of their own and carry none into the config factory: a reopened thread is built on the configured default and adopts it, advancing the recorded timeline instead of rebuilding it as a fresh initial route (which would refuse every session that had switched providers). Public snapshots/events never expose endpoints, credentials, route history, signatures, or encrypted/redacted reasoning.

Plan 92 的 2026-10-21 本机验收覆盖并发 switch CAS、turn/manual compact 的 busy 门、
独立 thread、旧背景 child 与新前景 child、压缩后的 tail/usage/replay，以及三 rail 的
42 组历史 request-view 组合；plain/TUI 另经真实二进制和本地 HTTP/PTY 完成 A→B→A。
42 组是 core 投影测试，真实三 rail 网络闭环仍以 2026-08-19 记录为准。fallback 已由
Plan 158 删除，不能继续列为 catalog 字段或运行中的 attempt。
**Events** stream per active thread. Every public notification carries
`thread_id`, one opaque `event_generation`, and a decimal-string `seq`; `seq`
starts at `"1"`, increases strictly across turns in that generation, and never
uses a JavaScript number. Turn-scoped notifications also carry `turn_id` where
applicable. JSON-RPC responses/errors and the `approval/request` /
`question/request` reverse requests are outside this sequence and use the
independent request-id space. The public methods are: `turn/started {turn:{id}}`;
then the turn's items as
`item/started` / `item/delta {item_id, channel, text}` (channel ∈
`text`/`reasoning`/`output`) / `item/completed`, where `item.type` ∈
`assistant_message` / `reasoning` / `tool_call` / `sub_agent` (a tool call
carries its full `input`, and `output` + `agent` label when present); plus
`thread/background_task/updated {task:{id, kind, description, command?,
status, output_path?, detail?, run_id?}}` for session-scoped bash/agent/program/workflow work (`run_id` is present for Program `run-*` and Workflow `wf_*`; **no
`turn_id`**, because completion may arrive after the launching turn),
`thread/agent_message/updated {message_id,from,to,summary,status}`
for the separate Local Agent Mailbox lifecycle (`status` ∈ `queued` / `delivered` /
`undeliverable`; **no `turn_id` and no message body, context ID, or Task ID**),
`thread/scheduler/updated {task:{id, origin:"cron"|"loop_wakeup",
status:"scheduled"|"fired"|"cancelled"|"failed", scheduled_for_ms?, reason?, detail?}}`
for owner-scoped scheduler lifecycle (**no `turn_id`**),
`thread/token_usage/updated {token_usage:{total}}`, `note {text}`,
`thread/cwd/updated {cwd, branch}`; and `turn/completed {turn:{id, status,
error?}}`. A `turn/start` whose input is a slash command (`/help`, `/cost`, `/context`, `/compact`, `/clear`, and an inert `/exit`) runs the command instead of the model: its output comes back as a `system` notification, `/clear` is refused with a `system` note pointing at `thread/start` (a thread is one session addressed by its id; switching the session under that id is what `thread/start` exists to avoid), `/compact` emits a `note` before it starts (its result exists only once the summary request is over, which is the whole wait), and the turn bracket is unchanged. `/provider` is the exception: it uses the idle provider transaction directly, emits the bounded provider result (and `thread/provider/changed` on a real switch), and creates no turn bracket, no projected turn, no steering window, and no usage event. The `turn/start` response still carries a turn id for protocol shape, but no event ever uses it and `thread/events/sync` shows no `in_progress` turn for the command. `/effort` and `/model` run on the ordinary command path but likewise re-freeze the session route, so a new `effort` or model reaches the next turn and the published route.

**Event recovery.** `thread/events/sync {thread_id, event_cursor?}` is the one
atomic recovery entry point for an active thread. The typed cursor is
`{thread_id,generation,seq}` and is unrelated to the `thread/list` pagination
cursor. Its thread/generation strings must be non-empty and `seq` must be a
base-10 `u64` string; a foreign thread, malformed/overflow value, or a
same-generation future sequence is `INVALID_PARAMS`. Dormant threads must first
be resumed.

With a retained same-generation cursor, sync returns
`{mode:"replay",generation,high_water_seq,events,event_cursor}`. `events` is the
continuous interval `(cursor.seq, high_water_seq]` using the exact live
`{method,params}` envelopes; a cursor already at high water produces an empty
replay. With no cursor, an old generation, or a cursor older than retention, it
returns `{mode:"snapshot",reason:"initial"|"generation_changed"|"cursor_expired",
generation,high_water_seq,snapshot,event_cursor}`. Snapshot schema v1 contains the
rollout-seeded persisted messages/runtime/terminals plus the current
generation's materialized turns/items/notices and latest thread-scoped state.
It is a read-only display projection, never an instruction to redispatch a tool,
restart a process, redeliver mailbox content, or recreate an approval.

Each active thread retains at most 4,096 public envelopes or 16 MiB of encoded
event data, whichever limit is reached first. Eviction affects replay only; the
materialized snapshot remains complete. The generation, ring, and snapshot tail
are process memory, not a durable public-event journal. Resume or server restart
creates a new generation, seeds persisted history from the rollout, resets
volatile execution state, and resolves an old cursor with a
`generation_changed` full snapshot. Sequence/cursor/envelope data is never
written into rollout history or provider replay.

The client starts sync as soon as `thread/start`, `thread/resume`, or
`thread/fork` has produced an active thread and buffers live notifications while
the request is pending. It installs a snapshot by full replacement, applies a
replay from the existing baseline, drops same-generation duplicates, and only
advances through strictly contiguous sequences. A gap starts another sync;
unknown but well-formed sequenced methods still advance the cursor before the
business adapter ignores them. A missing or malformed generation/sequence is a
hard protocol failure—there is no direct-ingest fallback.

**Interactions use two independent reverse requests.** Permission decisions use
`approval/request {thread_id, turn_id, kind:"command"|"file_change"|"plan",
description, preview?, remember_rules?, approval_scopes}` (the kind comes from
core, which knows what it built — it used to be read off `preview.is_some()`,
which made every plan arrive as a file change) (server ids are integers
in the server's own counter space), answered `{"decision": "accept" |
"accept_for_session" | "accept_for_project" | "decline" | "cancel"}`. The two
refusals are codex's: `decline` refuses the call and the model carries on,
`cancel` refuses it and ends the turn once its batch is done (`turn/completed`
status `stopped`, plan 216 — what a person's No means everywhere else). The
request is authoritative: the client must offer only its advertised scopes, and
core rejects a response outside that set. `accept_always`, unknown, missing and
malformed replies, and EOF/disconnect, all fail closed the way `cancel` does — a
broken approval channel is no reason to let the model keep acting; a late reply
answers nothing. Approval payloads never contain
the ProjectId, raw identity anchor, state path, policy body, or revision.
General model questions use
`question/request {thread_id, turn_id, question_index, question}` only when the
client advertised `capabilities.questions: true`; each question is answered
`{"outcome":"answered","selected":[...],"other"?}` or
`{"outcome":"cancelled"}`. Unknown, malformed, mismatched, disconnected, or
dropped replies fail closed and pending reverse requests are removed when their
turn is interrupted.

```jsonc
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":"2.0","capabilities":{"events":{"sequence":true,"sync":true,"snapshot":true},"providers":{"catalog":true,"switch":true}}}}
← {"jsonrpc":"2.0","id":1,"result":{"server_info":{"name":"kloop","version":"0.1.0"},"protocol_version":"2.0","capabilities":{"streaming":true,"subagents":true,"mcp":true,"images":true,"providers":{"catalog":true,"switch":true},"events":{"sequence":true,"sync":true,"snapshot":true},"threads":{"list":true,"read":true,"resume":true,"fork":true},"config":{"read":true},"skills":{"list":true},"mcp_servers":{"status":true}}}}
→ {"jsonrpc":"2.0","id":2,"method":"thread/start","params":{"provider_id":"anthropic","model":"claude-sonnet-5"}}
← {"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"20260721-135146","route":{"revision":1,"provider_id":"anthropic","api_family":"anthropic_messages","model":"claude-sonnet-5"}}}}
→ {"jsonrpc":"2.0","id":3,"method":"thread/events/sync","params":{"thread_id":"20260721-135146"}}
← {"jsonrpc":"2.0","id":3,"result":{"mode":"snapshot","reason":"initial","generation":"g","high_water_seq":"0","snapshot":{"schema_version":1,"thread":{"id":"20260721-135146","cwd":"…","route":{"revision":1,"provider_id":"anthropic","api_family":"anthropic_messages","model":"claude-sonnet-5"},"resumable":true},"history":{"messages":[],"runtime":{"cwd":"…"},"terminals":[]},"tail":{"turns":[],"notices":[],"background_tasks":[],"agent_messages":[],"scheduled_tasks":[],"token_usage":null,"cwd":{"path":"…","branch":null}},"recovery":{"source":"fresh","volatile_state":"live"}},"event_cursor":{"thread_id":"20260721-135146","generation":"g","seq":"0"}}}
→ {"jsonrpc":"2.0","id":4,"method":"turn/start","params":{"thread_id":"20260721-135146","input":"create s2.txt"}}
← {"jsonrpc":"2.0","id":4,"result":{"turn":{"id":1}}}
← {"jsonrpc":"2.0","method":"turn/started","params":{"thread_id":"…","event_generation":"g","seq":"1","turn":{"id":1}}}
← {"jsonrpc":"2.0","id":1,"method":"approval/request","params":{"thread_id":"…","turn_id":1,"kind":"file_change","description":"write_file: s2.txt","remember_rules":["write_file(*)"],"approval_scopes":["once","workspace_session","project"],"preview":"(new file)\n+1  hello"}}
→ {"jsonrpc":"2.0","id":1,"result":{"decision":"accept_for_project"}}
← {"jsonrpc":"2.0","method":"item/completed","params":{"thread_id":"…","event_generation":"g","seq":"7","turn_id":1,"item":{"id":"…","type":"tool_call","name":"write_file","status":"completed"}}}
← {"jsonrpc":"2.0","method":"turn/completed","params":{"thread_id":"…","event_generation":"g","seq":"8","turn":{"id":1,"status":"completed"}}}
```

## MCP client (Phase 2, sixth slice)

kloop connects to external MCP tool servers over one of two transports: a
local child process over **stdio** (JSON-RPC 2.0, newline-delimited JSON — one
object per line) or a remote endpoint over **streamable HTTP** (plan 34).
Declare servers in global `~/.kloop/config.toml`; `command`
selects stdio, `url` selects HTTP (exactly one, or it's a config error):

```toml
[mcp.servers.fs]                                   # stdio: local child process
command = ["npx", "-y", "@modelcontextprotocol/server-filesystem", "sandbox"]
env = { }                                          # merged onto the process env
readonly_tools = ["read_text_file", "list_directory"]   # concurrent-dispatch eligible
trust_readonly_hint = true                         # opt in: server-declared readOnlyHint may skip approval

[mcp.servers.remote]                               # streamable HTTP: static bearer
url = "https://mcp.example.com/mcp"
bearer_token = "sk-..."                            # the token itself; this file is 0600
http_headers = { X-Tenant = "acme" }               # static extra request headers
readonly_tools = ["search"]

[mcp.servers.github]                               # streamable HTTP: OAuth (plan 34b)
url = "https://api.githubcopilot.com/mcp/"
# oauth_client_id = "..."                          # optional: skip dynamic registration
# oauth_scopes = ["repo", "read:user"]             # optional: override discovered scopes
```

Annotations from `tools/list` are advisory (plan 303). kloop parses
`readOnlyHint`, `destructiveHint` and `openWorldHint`, and the approval card
attributes the hints a server explicitly set to `true` to the server
(`server declares: …`); by default they do not change who gets asked.
`trust_readonly_hint = true` opts one server into the only relaxation: a tool
that declares `readOnlyHint: true` and does **not** declare
`destructiveHint: true` reaches the gate's read-only self-verdict, so it runs
without a question unless a deny/ask rule, hazard or sensitive path already
decided otherwise. Plan mode admits only kloop's own read-only verdict. A
contradictory pair (`readOnlyHint` and `destructiveHint` both true) follows the
ordinary external-tool approval rules. The
metadata is rebuilt with every catalog generation; approval reads it from the
source and version frozen before hooks and permission, never by re-resolving
the qualified name, and execution still checks that same version after any
approval wait. For a server with dynamic stdio discovery, the reader advances
the notification revision on every `tools/list_changed`. A tool catalog is
current only while the revision sampled before its `tools/list` still matches.
This also applies while startup waits for other servers and while the refresh
worker waits to run. Startup retains the connection if the first list succeeds
with a pending catalog change. The existing refresh worker retries transient
list errors, and a current list makes the tools available again.

`bearer_token` is spelled into `Authorization: Bearer <token>` at connect
time. It is written in the config like every other credential kloop uses — no
environment variable is read for it (plan 172) — and written-but-empty is
refused. Over HTTP, one POST carries each request, the reply comes back as
`application/json` or a short-lived `text/event-stream`, and the server's
`Mcp-Session-Id` header rides every subsequent request; a `404` for a
session-bearing request re-runs the handshake once but does **not** transparently
replay the original operation. The adapter first revalidates capabilities and the
tool catalog under its lifecycle gate; only a later freshly discovered call may
retry. Idempotent methods (`initialize`, `tools/list`, `resources/read`, …)
retry 408/429/5xx and transient network errors (250ms, 1s, then a final try),
while 401/403 are terminal. A non-idempotent `tools/call` replays only when the
server cannot have run it — a connect failure, or a 429/503 that says "not
processed" — because a gateway 502/504 or a reset while reading the reply may
follow a completed side effect. Every HTTP request carries its own deadline and
connection setup has a separate connect budget, so a host that accepts and then
stalls cannot pin the transport.

Abandoning a request also tells the server to stop: `notifications/cancelled`
carries that request's id and a reason that distinguishes a client-side
interruption from the request's own timeout. Both transports only cancel a
request that was actually sent: stdio records how far its frame got, so one
abandoned while still queued writes nothing and one abandoned mid-write closes
the link while the writer lock is still held (its prefix may be in the pipe;
releasing the lock first would let a queued writer pass its health check and
glue a frame to it). The same close-before-unlock rule covers request,
notification and refusal writes. A sent one has the notice written by the
marker's `Drop` on a detached task that waits a bounded time for the writer and
closes the link if the notice itself stalls. Over HTTP the notice is a separate
bounded POST carrying the session, protocol-version and bearer. It first uses
the bearer that attempt actually sent, because the MCP session belongs to that
account; if the server rejects it with a 401 it retries once with the session's
current in-memory token, which covers a same-account rotation (including one
another process performed) without ever starting a refresh. The retry is
guarded by a login identity minted at login and preserved by every refresh
(and by a peer's write to the shared store): a re-login that replaced the
credential never sends its token — and a possibly same-numbered request of its
own — against the old session. The fallback is read only after the 401, so a
refresh that finished during the wait is picked up. The active state arms only
around `send()`-through-reply, so a drop during token acquisition, an OAuth
refresh or a retry backoff cancels nothing.
A status that is a definite rejection (4xx, and 429/503) disarms before its
body is read, while a 408 or other 5xx keeps the notice armed until the body
finishes because the upstream may still be running. A closed transport refuses
queued writes and the reader stops, `initialize` is never cancelled (the spec
forbids it), a request that was answered sends nothing, and a late response to
a cancelled id is still dropped silently instead of being treated as a
protocol error.

**OAuth (plan 34b).** A remote server with no `bearer_token` takes the
OAuth 2.1 authorization-code path — the way the hosted MCP servers (GitHub,
Linear, Notion) authenticate a user. Log in once:

```
kloop mcp login github
```

This runs two-step discovery (RFC 9728 → RFC 8414, from the server's `401
WWW-Authenticate` header), registers a client if none is preconfigured
(RFC 7591 dynamic client registration), opens your browser to authorize with
PKCE (S256) + a CSRF `state`, catches the redirect on a loopback listener, and
saves the token to `~/.kloop/mcp-oauth.json` (mode `0600`, keyed by
`name|hash(url)`, with an **absolute** expiry and a per-login
`credential_id` that refreshes preserve). A file that no longer parses
(including one written before that field existed) is reported when read, and a
fresh login replaces it instead of failing, so an upgrade cannot lock the user
out of re-login; when only one entry is unreadable, the other entries are
salvaged and kept in the rewritten file. The endpoints discovery
returns are checked before use: `authorization_endpoint`, `token_endpoint`, and
`registration_endpoint` must be `http` or `https` (plain `http` is allowed on
any host; only the scheme is judged); any other scheme (`file:`, `smb:`, a
registered app scheme) is rejected naming the field and scheme, so server
metadata cannot steer the hand-off into a local handler or share mount. The CLI
builds the opener command through the same check and hands the OS the parsed
URL, not the raw string, so parsing quirks cannot make it open a different
address than the one that was validated.
The browser hand-off never goes
through a shell: on Windows it is `rundll32 url.dll,FileProtocolHandler <url>`,
so the `&`-joined authorization query stays one argument instead of being split
by `cmd`. The loopback listener gives each connection a short lease and ignores
requests it did not ask for (another path, a mismatched `state`, an `error=`
redirect without this flow's `state`, a pre-connect that never sends a request
line), so nothing else on the machine can cancel the login; only the matching
redirect ends it. Thereafter kloop injects the bearer per request and refreshes
it proactively before expiry (and once more on a 401). A refresh never runs on
the caller's future: it is spawned as an owned task, so Esc or a request
deadline that cancels the caller cannot drop a token the provider has already
rotated. Refreshes of one credential are serialized across processes by a
per-credential lock (`mcp-oauth-refresh-<hash>.lock`, held until the new
credential is written), so another process waits, re-reads and adopts the
winner instead of replaying the old refresh token. Adoption and
compare-and-swap move the whole refreshable credential (`token_endpoint`,
`client_id`, and token), so a fresh `kloop mcp login` that rotates the DCR
`client_id` or authorization-server endpoint never leaves an older session
sending the new refresh token to the old endpoint or client. If an adopted
stored credential is itself near expiry, the session refreshes from it right
away under the lock; on the 401 path, adopting a stored credential that also
401s (e.g. no `expires_in` or revoked early) still gets one real refresh before
demanding a fresh login. The token file's own `mcp-oauth.lock` wraps each
read and read-modify-write, so a `kloop mcp login` that lands during a refresh
still wins: a refreshed credential is written only while the stored entry still
matches the session's last confirmed on-disk baseline, and otherwise the
session adopts the newer credential (a definitive rejection re-reads for the
same reason, without letting a store read error mask the rejection). A removed
entry (logout) is never recreated. Every OAuth request — discovery,
registration, exchange, refresh — carries its own deadline, so a stalled token
endpoint cannot hold a request or the per-credential refresh lock for longer
than that. A refresh rejected for good (400/401 carrying
`invalid_grant`/`invalid_client`/`unauthorized_client`) marks the server as
needing a fresh login only when no newer credential was stored meanwhile; the
flag clears on the next successful refresh, and 5xx/429 or network failures stay
transient and are retried by the next request. A refreshed token that cannot be
written stays in memory without advancing the on-disk baseline (so this process
keeps using the rotated refresh token and can persist once the store recovers,
though an unwritable store cannot inform peer processes), and is reported on the
front-end's note channel (the TUI transcript while the TUI runs, reverting to
`eprint_note` as soon as the TUI exits).

关停开始时先禁止所有 OAuth 会话启动新的刷新请求，再关闭 transport。
启动任务和登记句柄与关停置位共用一把会话内的锁，
确保关停等待能看到每个已启动且仍在运行的刷新。transport 关闭后，各会话共用
五秒等待预算，让已经发出的请求完成落盘。

Startup never blocks: a server that needs OAuth but has no stored token degrades
to a warning pointing at `kloop mcp login <name>`. Keyring storage, the legacy
SSE transport, and the manual-paste (no-browser) fallback are out of scope (see
the plan).

Servers are planned and connected once at startup, and they connect
concurrently: each one's spawn → `initialize` → `notifications/initialized` →
`tools/list` (with bounded `nextCursor` pagination) runs alongside every other
server's, so startup waits for the slowest server rather than the sum, and a
per-server hang costs only that server's own timeout. Sources, statuses and
warnings are folded back in configuration order, because tool-name collision
precedence and the startup warning stream depend on it. A process-owned
lifecycle supervisor then owns every
stdio child, transport-health monitor, and refresh worker, performs explicit
shutdown/reap on every frontend exit, and uses Drop only as an error-path abort
fallback. Stdio EOF/read/write failure and request timeout publish a bounded
health transition, fail all pending requests, and close the matching refresh
worker; dropping a cancelled request also removes its pending route immediately.
A stdio write shares the request's deadline (queueing for the write lock
included), so a child that stops draining stdin cannot park a request and the
lock forever; the reader task answers unsupported server requests on a
best-effort basis and never waits for that lock, so it keeps reading stdout
instead of deadlocking against a full stdin pipe. A refusal write that stalls
is treated as failure rather than success: a cancelled `write_all` may have
left a partial frame, and the transport closes instead of gluing the next
message to it.

The TUI splits "the screen is up" from "the first turn may run". Its `Config` is
built over planned sources (each server source plus the shared resource helpers,
which read `Starting` until their handshake settles), the first frame carries a
`MCP connecting k/N` footer line, and the handshakes run against the live
terminal so a slow server is visible instead of a blank start. Input is ignored
while that line is present — except the quit chords — so no turn or slash
command can run against a half-known catalog: the first turn still sees the
complete snapshot, and `mcp_server_status/list` keeps its startup-snapshot
contract. Autowake obeys the same gate, because a scheduler fire or a finished
sub-agent can otherwise start that first turn without a keypress; when the gate
opens the loop re-checks the inbox once, so work queued during the wait is
delivered immediately instead of stranded until unrelated activity. Warnings
from the deferred connect go to the transcript as notes
(stderr would fight the viewport), and the tool-merge pass runs once the
catalogs exist. Headless and server mode still connect before they start,
because they have nothing to show until the catalog settles. Plain also has
nothing to show, but it asks the trust question first; its servers stay planned
until that answer is in, so declining trust never leaves a configured stdio
server running in the checkout.

启动门的 PTY 回归用显式屏障阻塞 MCP `tools/list` 响应：先确认请求已到达，
在屏障关闭期间观察 provider 零请求，再由测试放行并核对首请求含定时 prompt
与 MCP 工具。观察时长不决定握手何时完成；预置一次性任务避免跨分钟重投递，
夹具析构也会放行屏障，防止失败路径等待 server 锁。

Each configured server has one source-owned, in-memory readiness receipt. It
binds the server identity and a secret-free endpoint digest to auth availability,
capability summary, catalog generation, monotonic readiness revision, refresh
state, last health result, and a fixed failure class. The HTTP binding hashes
only scheme/host/port (not userinfo, path, query, headers, or credentials); the
stdio binding hashes only executable identity and environment names (not argv or
environment values). Its lifecycle distinguishes planned / starting / ready /
stale / degraded / failed / closed. It never stores or projects raw
command/URL/header/token/error-body data and is neither a permission grant nor a
second registry. A startup-failed server retains an empty source route, so an
exact `{server}__{tool}` request and all three resource helpers report that the
configured server is unavailable—not `unknown tool`, `no deferred tool`, or
`Server not found`—before hooks or approval.

Each advertised tool joins the model catalog as `{server}__{tool}` with its
inputSchema passed through verbatim. A stdio server advertising
`tools.listChanged` drives an atomic catalog refresh: burst notifications
coalesce, receiver lag still marks the catalog dirty, and list failures retry
within a fixed bound. Refresh first marks the source stale; success publishes the
complete replacement catalog and increments both catalog generation and
readiness revision. Exhausted retries retain the last-known catalog internally
but mark it degraded and hide it from discovery/call until a later successful
refresh; recovery therefore requires fresh tool discovery even when a tool name
is unchanged. Streamable HTTP still has no long-lived server-notification stream,
so its catalog is explicitly startup-fixed. A recovered HTTP 404 session emits a
lifecycle event and revalidates the catalog once rather than treating a new wire
session as proof that the old catalog is current; OAuth refresh/relogin state is
likewise reflected in readiness. MCP startup failure never blocks kloop. The
warning and the server status name one safe category — could not start the
process, no response before the deadline, `HTTP <status>`, authentication
rejected, or protocol/transport error — because the raw chain can quote URL
credentials, commands, or env and Desktop forwards statuses into its WebView.
Name sanitization folds everything outside `[A-Za-z0-9_]` to `_` (so persisted
allow rules round-trip through the permission-rule grammar); collisions warn at
startup and the colliding later definitions are skipped.

`initialize` may also carry a server-authored `instructions` string, and kloop
hands it to the model as untrusted text. Only a string is accepted (any other
JSON type is ignored and the handshake still succeeds); control and
bidirectional-override characters are stripped (newlines and tabs survive), the
result is trimmed, and it is capped at 4 KiB on a character boundary with a
truncation marker. It never enters the system prompt, and it is labeled as
server-authored rather than as kloop or project instructions. Placement follows
the tools and the request's final allowlist: when the server's definitions are
inline, the paragraph is attached at request-build time to that server's first
definition that survived the agent-type allowlist — so a restricted sub-agent
still receives it with a tool it can call, and a server with many tools does not
repeat it. When its catalog is deferred, the `tool_search` result that publishes
the server's definitions carries the paragraph, read atomically with that
definition's schema and version. The Program API is generated from the clean
catalog, so the paragraph is not duplicated into `run_program`'s TypeScript
summary. Deferred search output keeps trusted diagnostics and untrusted server
paragraphs in separate blocks, and truncates a paragraph rather than letting the
extra text push the whole result over the per-result offload cap (which would
hide the schemas the search exists to deliver). A result that is at or just
below the cap is left inline without a paragraph when no meaningful block fits;
only a result already strictly over the cap is offloaded. In that case the full
paragraph is kept because the file should contain it, and it is placed after the
response header so the head preview still shows the server name and untrusted
label while the tail preview keeps the schema tail. The added text also counts
toward the round budget; a round already near 128 000 chars may still offload
the longest result, which is the existing history policy rather than a
tool_search decision. Request assembly and route checks read definitions without
building the paragraph; only the final inline attachment and the selected search
results format it. A reconnect that changes the text is picked up through the
ordinary catalog refresh and invalidates old unlocks; a deferred server's
instructions never touch the request prefix until the model searches.

`tool_search` 在解析匹配项前读取来源的目录与就绪版本，发布前按已解析定义记录的实际来源复核。
同一来源的匹配版本不一致，或来源版本在两次读取间变化时，搜索丢弃该来源的匹配与说明，并提示重搜。
动态来源发布新目录或改变就绪状态时同步推进对应版本。工具不可用时，诊断优先采用其所属目录的状态，
目录里找不到该工具时再用名称前缀。其他来源仍可正常发布。调用门禁负责拒绝发布后失效的凭据。

Calls go out with the raw server-side tool name only after core has frozen both
the source's catalog generation and readiness revision. Deferred discovery and a
Program manifest bind the same pair; core checks availability before hooks and
permission, checks the binding again after a pre-tool hook, and the adapter
rechecks under its call/refresh gate immediately before wire I/O. Availability
therefore never authorizes a call: ordinary permission, hooks, sandbox and
concurrency rules remain unchanged once the server is ready. Text content is
flattened; supported image blocks are lifted into canonical model image blocks,
while unsupported binary/audio content degrades to explicit text tags.
`isError: true` surfaces as an is_error tool_result — the same shape as a failing
built-in. MCP tools run serially unless listed in `readonly`, and always ask for
permission unless covered by the current project's durable whole-tool rule or
the WorkspaceId-scoped session cache — the `a`/`p` answers remember ordinary MCP
tools at workspace-session/project granularity. Resource reads are the exception
below.

Layering: core only knows the `ToolSource` trait (`tools/mod.rs`); the wire
client is the `kloop-mcp` crate (protocol layer transport-agnostic behind a
`Transport` trait — stdio and HTTP both implement it; it pulls `reqwest` for
the HTTP transport and the OAuth wire — PKCE/discovery/token exchange/refresh in
`oauth.rs` — but core never depends on it); the CLI glues them (config parsing,
secret resolution, namespacing, the adapter, and the OAuth login command + token
store in `mcp_auth.rs`, so nothing with a terminal/config-file side-effect
leaks into the wire crate). CLI 内部由 `mcp.rs` 保留启动编排和原有公开门面；
`mcp/config.rs` 负责配置、脱敏与命名，`mcp/lifecycle.rs` 负责就绪回执、健康监控
与生命周期所有权，`mcp/tools.rs` 持有每个服务的运行期状态、目录与刷新，
`mcp/resources.rs` 实现三个资源工具。资源工具继续复用对应工具源的就绪状态和
调用/刷新锁；配置层不依赖连接或生命周期。拆分不改变回执字段、故障分类和
启动状态快照的语义。

### MCP resources

Whenever MCP is configured, kloop exposes three global resource helpers. Each
helper routes through the same per-server readiness receipt; a ready server must
also advertise `resources`, while a failed/degraded/stale server reports its
availability state before URI lookup or approval. A requested `server` matches
its exact spelling first; the normalized fallback (case and punctuation folded)
is used only when it names exactly one configured server, so `Foo` and `foo`
remain two distinct servers. The helpers are always deferred
behind `tool_search`, even when the ordinary tool count is below the threshold:

- **list_mcp_resources** `{server?}` lists one server or aggregates all
  resources-capable servers concurrently. It is catalog-only and auto-allowed.
  Single-server and all-server failures are errors; a partial aggregate keeps
  successful entries and names the failed servers.
- **read_mcp_resource** `{server, uri}` reads text or a supported image resource.
  It refreshes `resources/list` first and accepts only a URI the server currently
  advertises; the model-selected server/URI goes through normal external-tool
  approval instead of being treated as intrinsically safe because the operation
  is read-only. Dynamic URI requests advertise Once only and deliberately do not
  produce WorkspaceSession or Project grants; use bypass mode only when broad
  server/resource access is intentional.
- **read_mcp_resource_dir** `{server, uri}` lists direct children through the
  `io.modelcontextprotocol/skills` `directoryRead` extension. It has the same
  current-catalog and approval rule and fails clearly when the capability or URI
  is unsuitable.

Both stdio frames and HTTP JSON/SSE response bodies have an 8 MiB wire cap
before JSON parsing. The SSE parser accepts CRLF, LF, and lone-CR line endings
both inside a frame and as the blank-line separator, and holds an ambiguous
trailing CR until the next byte or stream end. Blank lines are dropped before
the next frame, and the unfinished-frame cap counts frame content, excluding a
trailing run of line terminators that may be the separator, so neither a split
CRLF nor a separator straddling a chunk can change the verdict. The SSE cap
counts `data` bytes, and each frame's content is capped on its own whether it is
complete or unfinished; keep-alive comments are not `data` bytes, so a
long-running call may receive separate comment frames for as long as it runs
without eating the budget its actual messages need. Tool/resource pagination then rejects repeated cursors and
adds page/item/byte budgets; resource reads also cap content count/bytes, while
tools/call validates content count and supported image base64/decoded size before
an image can enter history. Large text within those wire budgets still uses the
ordinary History offload path. Supported
image MIME types become model image blocks; other blobs never inject raw base64.
Resource templates, prompts, sampling/elicitation/roots, and HTTP server-notification
subscription remain outside this slice.

### Deferred tools + tool_search

Past 30 total tools (`[mcp].defer_threshold` overrides; built-ins never
defer), external source definitions stop being sent to the model. A source may
also force selected helpers to defer below that threshold (the MCP resource
helpers do this). The request carries the built-ins plus two extra tools, and
the synthetic context message lists the deferred names:

- **tool_search** `{query, max_results=5}` — `select:<name>[,<name>...]`
  fetches exact tools case-insensitively and deduplicates one selection;
  otherwise exact/prefix names and keyword terms are ranked over name,
  description and schema. Prefix a required term with `+`. `max_results` must
  be a positive integer. Matching tools' full definitions (description + JSON
  schema) come back in the result and unlock at the exact source-definition
  generation that supplied that schema.
- **call_tool** `{tool_name, params}` — the standard deferred execution path for
  providers that refuse to emit calls to names absent from the original tool
  array (some OpenAI-compat models). Dispatch unwraps the envelope up front, so
  permissions, hooks, concurrency and the UI all judge the real tool name;
  direct calls remain a compatibility optimization for providers that permit
  undeclared names.

The per-call gate answers by name. A built-in is recognized from the catalog
table without building schemas; a source tool is looked up in the merged names
(after the threshold check, then its own `should_defer`), and `select:`
compares names against the already-computed deferred set. None of these
materializes the tool definitions — dispatch must not regenerate run_program's
TypeScript API or clone source schemas just to ask whether one name is
deferred.

`tool_search` is an ordering barrier rather than a read-only concurrent call: in
one assistant response, `tool_search` followed by a deferred source call
publishes the receipt before that call runs; the reverse order deterministically
bounces the still-locked call.

Searching never mutates the current provider tool array or deferred-name notice,
so the request prefix stays cache-friendly. A successful dynamic MCP refresh is
picked up when the next sampling round rebuilds its source snapshot. Unlocks are
capability receipts, not a session-wide `name -> generation` permission: each
receipt binds the immutable source owner slot and definition generation to the
current `WorkspaceId`/effective cwd, worktree transition epoch, permission
policy/session epoch, agent identity/depth, and tool allowlist. If any of those
scopes changes — including entering/leaving a session worktree, a permission
mode or cached approval change, a policy refresh/invalidation, or a child
authority boundary — the old receipt fails closed and the model must search
again. Operations sharing the same live Config and authority share receipts;
same-session compaction keeps them, while child agents and fresh resume/fork
Configs start empty. Rewind and `/clear` start a new session, whose Config
starts empty too; isolated worktrees never inherit them.

The schema and generation are taken from one atomic source snapshot. MCP calls
hold a shared generation gate through the wire request; refresh takes the write
side, so an already-started call completes before publication or a published
replacement rejects the stale call — no check→await race can route through a
new catalog. Calling a deferred tool before searching likewise bounces with
guidance and does not unlock it. Permission rules and the approval cache keep
whole-tool-name granularity; source-forced helpers remain deferred. A
`run_program` bypasses only the deferred discovery lock because its callable
manifest was already exposed in that provider request. The manifest freezes each
source owner/generation and read-only verdict for foreground and background
execution; a post-sampling refresh, same-name owner switch, or newly appearing
tool fails closed instead of changing what old JavaScript can call. Workspace,
permission, sandbox, hooks, and ordinary tool-call gates still apply. Below the
threshold ordinary source tools ship inline. A typed declaration carries a
label capped at 120 characters, elided with `…`: the tool's full description is
already in the same request's catalog, so the manifest is a signature index, not
a second copy. Deferred tools are the exception — no catalog entry backs them,
so their manifest line keeps the whole description.

## Hooks (Phase 2, seventh slice)

External command hooks fire at six points: before/after a turn
(`pre_turn` / `post_turn`), before/after a tool call (`pre_tool` /
`post_tool`), and around a sub-agent's turn (`subagent_start` /
`subagent_stop`). Declare them in global `~/.kloop/config.toml`:

```toml
[[hooks]]
event = "pre_tool"            # pre_turn|post_turn|pre_tool|post_tool|subagent_start|subagent_stop
command = ["./guard.sh"]      # argv, not a shell string
matcher = "bash"              # exact filter: tool name on tool events,
                              # agent type on subagent_start/subagent_stop
timeout_ms = 5000             # optional, default 10000
```

The event arrives as one line of JSON on the hook's stdin: `event` and
`session_id` always, plus `tool_name`/`tool_input` on tool events,
`tool_result`/`is_error` on `post_tool`, and `agent`/`agent_type` on the
sub-agent events. Exit code 0 allows; exit code **2
blocks** on the "start"/pre events — `pre_turn`, `pre_tool`, `subagent_start`
(cc's convention — a block must be an explicit signal): a blocked `pre_tool`
call never runs and the model gets an is_error tool_result (`blocked by hook:
…`, the reason read from stderr — stdout is the context channel), a blocked
`pre_turn`/`subagent_start` means the turn never starts. Every other outcome
fails **open** with a warning: any other exit code, exit 2 on a stop/post
event, a spawn failure, a timeout — a broken hook script is a malfunction,
not a policy decision (the permission gate is the enforcement layer).
Whatever an allowing hook prints on stdout is injected into history as a
`[{event} hook]`-prefixed user message the model sees. The payload write and the
stdout/stderr reads run concurrently: a hook that echoes its input stops reading
stdin once its stdout pipe fills, and a `post_tool` payload carrying a large
tool result is enough to deadlock a write-then-wait runner until the timeout.
Both output streams are drained to EOF while retaining at most 64 KiB, and a
capped stream says how many bytes were dropped, so one chatty hook cannot flood
the history it is injected into. The cap is final: bytes freed by cutting a
partial character are not refilled.

**Sub-agents** (dispatched by the `run_agent` tool) fire `subagent_start` /
`subagent_stop` **instead of** `pre_turn` / `post_turn` — the split both cc
(`Stop`→`SubagentStop`) and codex ("child turns run SubagentStop")
converge on, so a "when the main agent finishes" hook and a "when a
sub-agent finishes" hook are cleanly separable. `subagent_stop` carries the
sub-agent's own `agent` label, its `agent_transcript_path` (the child session
file, omitted for an in-memory sub-agent) and its `last_assistant_message`
(the result) — enough for an audit or notification hook. A sub-agent's
`pre_tool` / `post_tool` additionally carry an `agent` field (`agent-*`);
main-agent tool events omit it, so their payload is byte-identical to before.

A `matcher` on `subagent_start` / `subagent_stop` filters by **agent type** —
the `agent_type` `run_agent` dispatched to, not the `agent-*` label, which is
only a spawn counter. A sub-agent started without a type (`run_agent` omitted
`agent_type`, or a `fork` skill spawned it) reports the type `default`, so
`matcher = "reviewer"` does **not** fire for it and `matcher = "default"`
selects exactly those. Naming that case rather than treating it as "no value"
is deliberate: it is what codex and deepseek-harness do, and it keeps a
configured matcher from silently ceasing to apply. The type is in the payload
as `agent_type`, so a hook reads the name instead of learning it here.

Ordering with permissions: `pre_tool` hooks run **before** the permission
gate — hooks are automation policy, the permission prompt is the human's
last word; a hook block means there is nothing left to ask about. Hooks run
in config order; the first block short-circuits the rest. Sub-agents inherit
the parent's hook set and session id. `--mock` runs without hooks (hermetic).

## Project context (Phase 2, eighth slice)

At startup kloop assembles what the model knows about where it is:

- **系统提示词** = 基础正文 + 环境块（工作目录、平台、UTC 日期、是否 Git 仓库）+
  标明仅为开场状态的 Git 快照（分支、至多 1000 字节的 `git status --short`、最近五条
  提交）。基础正文默认是 provider 中立的分节方针 `BASE_SYSTEM`，工具用法留在各工具
  说明中。用户可在全局 `~/.kloop/config.toml` 顶层设置
  `system_prompt_file = 'system-prompt.md'`，用独立 UTF-8 文件整体替换内置基础正文；
  正文原样保留，不解析 TOML、导入、模板或 shell 内容，环境与 Git 快照仍由程序追加。
  路径相对于配置文件所在目录解析，也接受绝对路径，不依赖会话 cwd。路径须为非空白
  字符串；文件缺失、不可读、非普通文件、非 UTF-8 或正文为空白均启动报错，不回退内置。
  Unix 先以非阻塞方式打开，再检查同一文件描述符的类型，避免 FIFO 挂住启动。
  只提供文件入口，没有内联 `system_prompt`。进程启动时读取一次；修改后重启才生效，
  新建与恢复会话都使用本次进程读到的正文，服务端新线程也不重新读文件。
- **Instruction files**: one name per directory, `AGENTS.md`. Layers, in order:
  `~/.kloop/` (global), then every directory from the git root down to cwd
  (closest to cwd last). Within each project directory the order is the main
  file, then `.kloop/rules/*.md` (modular fragments, loaded sorted), then a
  private `AGENTS.local.md` override (gitignore it — loaded last, so it wins).
  Without a git root only cwd is consulted. Missing files are simply absent.
  Total budget 32 KiB across all files — over it, the overflowing file is
  truncated and the rest skipped, with startup warnings. `AGENTS.md` is the only
  name read; a reader that wants a different filename points at it with `@`.
- **`@import`**: any instruction file can pull in another with a line like
  `@./coding-style.md` (also `@../x.md`, `@~/x.md`, `@/abs/x.md`) — resolved
  relative to the importing file, expanded recursively (depth ≤ 5, cycles
  broken by path), with the imported content placed right after the file that
  references it. `@` only triggers at a line start or after whitespace (so
  `a@b.com` and prose `@mentions` are left alone) and imports inside fenced
  code blocks are ignored. A missing import is skipped with a startup warning,
  never an error.
- **The project boundary is the resolved file's location, not its name**:
  every project/local file — the top-level `AGENTS.md`, each
  `.kloop/rules/*.md`, `AGENTS.local.md`, and every `@import` — is
  canonicalized before it is read and skipped with a startup warning when the
  target lands outside the project (git root, or cwd without one). A global
  `~/.kloop/` file may point anywhere. Symlinks are followed first: a repo
  that checks in `AGENTS.md -> ~/.ssh/id_rsa` gets a warning, not the file's
  bytes in `<project-instructions>`, because this read happens inside kloop
  and would otherwise bypass the sandbox's private-state denial. Sharing one
  rules file across repositories means placing it in the global layer, not
  linking outside the tree.
- Following cc and codex, startup-chain instruction files do **not** go into
  the system prompt: they ride every sampling request as a synthetic first user
  message (`<project-instructions>…</project-instructions>`) that is never
  recorded to history — so `--resume` picks up fresh edits and compaction
  can't swallow the rules. The overflow prediction accounts for it separately.
  Subdirectory `AGENTS.md` takes the other route and is recorded with the tool
  result, as the next bullet describes.
- **子目录 `AGENTS.md` 按需加载（plan 306）**。成功的 `read_file`、`edit_file`、
  `write_file` 或 `notebook_edit` 会检查目标所在目录至启动链之间的目录。边界是 Git 根，
  无 Git 根时取 cwd，兄弟目录也在范围内。子目录加载只认 `AGENTS.md`，`@import` 沿用
  启动加载规则。说明与工具结果同条入历史，结构化字段存工具调用 ID、目录和正文。
  单次 8 KiB，会话 32 KiB，计入分隔符。接近单结果上限时收紧附件，已经超限的
  工具正文会先落盘。请求在工具正文落盘、精简之后，将说明渲染到对应结果末尾。
  请求前缀继续由启动链提供。恢复与分叉保留附件，压缩折掉消息后释放目录和预算。
  已加载集合与已用字节只从附件字段推导。附件目录随字段持久化，因此非 UTF-8 目录在
  懒加载发现时跳过——serde 拒绝这种 `PathBuf`，不能让一次附件把整个会话落盘关掉。
  本地 TUI 重放只读消息正文，不渲染结构化附件；服务端快照会渲染，这是已知展示差异。
- 启动与按需加载共用普通文件、有界 UTF-8 读取和目录约束。项目及本地说明读取前
  检查原路径和规范路径的敏感性，复用文件工具的句柄校验与硬链接拒绝。全局层由用户
  配置。交互入口先确认工作区信任，`--serve` 和 `--headless` 由启动方负责信任决定。
  按需发现比较派发前后的工作树世代，发生切换时本轮跳过附件。发现任务最多并行四个，
  名额持有到任务退出。额满、等待两秒或取消时跳过附件，已完成的工具结果照常入历史。

- **项目记忆（plan 307）**。项目级跨会话记忆存于
  `~/.kloop/projects/v1/<ProjectId>/memory/`，一条记忆一个 `<name>.md`，frontmatter 记
  name、description、type（user/feedback/project/reference），正文随后。会话开始时扫描这些
  文件生成 `<project-memory>` 索引，放在首轮合成消息中 project instructions 之后；索引在
  Config 构建时冻结，会话内 `memory` 工具写入只落盘、不改变请求前缀，`/clear` 与新会话重新
  扫描。不单独维护索引文件，避免索引与正文两份真相和更新竞态。
  索引按文件 mtime 倒序（同一时间按名字），超出预算时整条丢弃最旧的条目并提示用
  `memory` 的 `list`。索引首遍只为闭合标签预留空间，每条记录已自带换行，恰好 8 KiB 的
  完整索引保留全部条目。超过 8 KiB 才计入截断提示并整条丢弃最旧条目。`list` 返回完整列表，
  不受注入预算限制。描述压成一行、最多 200 字符，且不能出现 `<project-memory` /
  `</project-memory` 边界标签。写入时拒绝，解析手工文件时当坏条目跳过。描述要写事实本身，
  因为下个会话默认只看到这一行，正文要模型主动 `read`。
- `memory` 工具（list/read/write/delete）是模型唯一入口：`~/.kloop` 对文件工具和沙箱仍是
  硬拦，工具本身在私有存储内完成写入。权限门按动作判只读：`list`/`read` 只读，
  `write`/`delete` 不是，所以 plan mode 拒绝写删；普通模式下写删与 cron 控制同在第 7 层
  自动放行（用户选定不审批），deny、plan mode、危险判定和显式 ask 规则仍优先。写入只允许
  主 agent 的**直接调用**：sub-agent 的调用在 TUI 里折进 Agent 行，run_program 的内层调用
  又不落独立的持久历史行，两者都满足不了“每次写入有一行”，所以 `ctx.depth > 0` 或
  `ctx.from_program` 时写删报错，读仍可用；sub-agent 的索引段会额外注明只读。每次写入在
  transcript 里是普通工具行，`/memory` 列出、显示、删除。上限：名称 64 字节、描述 200 字符、
  正文 16 KiB、索引 8 KiB。目录 0700、文件 0600，临时文件 rename 原子写；rename 落地后的
  父目录同步是 best-effort（Windows 用 backup semantics 打开目录），失败只表示持久性未确认，
  不算写入失败。记忆写入/删除持锁；读写都拒绝符号链接的 `memory/` 目录和项目分区（规则见
  「Where sessions live」），读取跳过符号链接条目、非普通文件和坏文件。
  `delete` 不因一次空删除创建目录或锁；启动时索引读失败仍保留 store 并警告，`/clear` 后可重读。
  默认基础正文新增 `# Memory` 说明什么值得记、什么不记；索引本身注明这是回忆不是指令，
  漂移事实先核实。
- 不提供用户级全局层和后台抽取；`user` 类型记忆也留在项目目录，换仓库需要重新积累。

项目指令的纯组装位于 `core/src/context.rs`，无需文件系统即可测试；指令文件的发现
（启动链与按需加载共用一套安全规则）位于 `core/src/instructions.rs`；项目记忆的存储、
索引与冻结快照位于 `core/src/memory.rs`；`cli/src/context.rs`
只采集环境与 Git 快照。基础正文由 CLI 启动层按全局配置读取，普通会话与服务端共用
同一份快照；服务端各线程按自己的 cwd 收集项目指令、环境与 Git 状态。普通子 agent 随
Config 继承正文，自定义 agent 类型的 `system` 仍整体覆盖；worktree 继续由既有逻辑改写
工作目录。
`--mock` 保持隔离，不读取配置或提示词文件，也不运行 Git，始终使用内置正文与工作目录行。

## File tools (Plans 49, 57, and 61)

`read_file`, `write_file`, `edit_file`, and `notebook_edit` share session-scoped
file observations (`core/src/file_state.rs`) rather than trusting a path forever:

- **read_file** resolves and opens a canonical no-follow regular-file descriptor
  before permission, so an approval wait cannot retarget a benign alias into a
  sensitive file. Ordinary text/images are capped at 5 MiB raw input; lowercase
  `.ipynb` keeps its 10 MiB Notebook limit. Each bounded read checks the opened
  handle's length before allocation, reads at most limit + 1, and verifies metadata,
  object identity, and content version afterward. Text lines are scanned without a
  whole-file line index, numbered, and capped at `READ_CONTENT_CHARS` model-visible characters;
  `offset`/`limit`, trailing empty lines, PDF/non-UTF-8 errors, and structured
  PNG/JPEG/GIF/WebP blocks retain their prior behavior. CRLF is shown as logical LF,
  while an isolated `\r` remains content. A line too long to render within the
  character budget is shown as a prefix, and that prefix counts as covering the
  line: the notice says its tail was not shown, the coverage table advances past
  it, and the whole-file fingerprint is still what the stale check compares. Without
  that, a minified JS/JSON/SVG file (one line over 30 000 characters) could never
  reach a complete read and therefore never earn `write_file`. On Unix, regular files
  with multiple hard
  links are rejected because pathname sensitivity cannot safely classify another
  name for the same inode.
- Only a range that reaches the model in a final successful `tool_result` qualifies
  an existing file for mutation: a complete one for `write_file`/`notebook_edit`,
  any one at all for `edit_file` (Plan 155). Preview reads, errors, permission
  rejection, post-hook cancellation, restored sessions, sub-agents, and separate
  worktrees do not inherit authority. Observations include stable file identity, so
  delete/recreate cannot inherit old coverage even when bytes and metadata resemble
  the previous object. The bounded table is process-memory only and deterministically
  evicts old entries.
- A mutation clears its path before it starts, because past that point a directory, a
  temp file, or a rename may already exist and a cancelled `await` must not leave a
  read standing over replaced bytes. A refusal that never reached the write puts the
  record back (Plan 195): the file is as the read found it, so "this session read this
  path" is still true, and dropping it reported one root cause twice — the next
  mutation of the same turn was refused for never having read a file the model did
  read. That reverses Plan 57's conservative clear for `notebook_edit`, where one
  wrong `cell_id` used to cost the notebook qualification. The single exception is a
  target that is gone: nothing describes a missing path, reading one records nothing,
  and `write_file` reads a leftover record as a stale one — so keeping it would refuse
  every later write of that path with no way left to lift the refusal. Vacancy is also
  required: a record staged by a mutation that did commit is never displaced by an
  older read.
- **write_file** writes the model-provided full content exactly as supplied; it does
  not inherit old line endings and its replacement content is not limited by the
  5 MiB Read/Edit ceiling. For a new leaf it may plan missing parent directories,
  show that plan during approval, and create them only after approval while holding
  the effective-target path lock. Replacing an existing file still requires a
  complete fresh read.
- **edit_file** requires an existing UTF-8 target of at most 5 MiB that this
  session has read at least once — any range, including one that never showed the
  `old_string` (Plan 155, overturning Plan 49's complete-read rule for this one
  tool). What keeps a narrow read honest is that `old_string` must still match the
  bytes on disk uniquely, which is where every reference implementation draws the
  line or looser. A target that changed since that read is reported, not refused
  (Plan 195): the admission check could be satisfied by any 30-line read, including
  one that never covered the `old_string`, so it charged a round trip without buying
  the freshness it named — and charged it before the anchor's verdict, the one thing
  that decides whether the edit is honest, had been computed at all. The fact now
  travels on all three outcomes, placed directly after the path, and is decided by
  the observation's whole-file fingerprint so that a `touch` or a `chmod` says
  nothing. `write_file` and `notebook_edit` keep refusing: the first replaces every
  byte and would discard whatever the change was, the second addresses cells it never
  saw. Freshness between kloop's own read and kloop's rename is unaffected — the
  commit's compare-and-swap is what stops a change landing inside that window, and it
  is now `edit_file`'s only freshness guard.
  Matching has three layers, each tried only when every earlier one found nothing, so
  a looser layer never outvotes an exact match elsewhere. **Raw exact** wins. **LF
  fallback**: LF input matches CRLF text; the helper maps logical offsets back to raw
  byte ranges, restores local (or dominant) EOLs in replacement text, and leaves all
  unmatched bytes—including mixed EOLs and isolated `\r`—unchanged. **Punctuation
  tolerance** (Plan 201), over that same logical view: curly quotes, the three dashes
  and full-width CJK separators fold to ASCII, and one space after `, ; : . ! ? ( )`
  is optional. Nothing else about whitespace is forgiven — not after quotes or hyphens
  (`" foo"`, `- foo` mean something), and never indentation, which is content in
  Python, YAML and Makefiles; guessing the model's intended indentation and writing
  the guess is dearer than one failed round. A tolerant match writes only the part of
  `new_string` that differs from `old_string`; the shared prefix and suffix keep the
  file's bytes, so renaming one word never straightens the quotes around it. The
  result names the layer and line; ambiguity says the count was tolerant. The tool
  description deliberately does not mention the layer (chord's call too): advertised,
  "close enough" becomes the target and the fallback becomes the norm. The CRLF
  sentence stays in it because that one is a promise about the file, not a tolerance.
  Executor and approval preview use this one helper, so duplicate/`replace_all`
  decisions and shown bytes cannot drift. The fallback's working set stays small on
  a 5 MiB miss: the logical view stores only the offsets of CRLFs it removed instead
  of a USize per raw byte, folded spans are one packed word per character (start is
  the previous span's end, and one high bit marks an absorbed space), and the
  closest-match line ceiling is checked before the text is copied into LF form.
  When all three miss, the refusal is built to stop the one reaction it used to
  invite — retyping `old_string` from memory. It searches the file (line windows of
  the block's height ±1, seeded by the block's rarest line that survives verbatim,
  banded edit distance) for the nearest block at ≥ 60% similarity. Up to three
  differing lines are listed as the file's line beside the model's, with the first
  differing character after folding, plus any whole-line surplus on either side
  (blank lines called out, since an extra blank line is the commonest drift). More
  than that and a listing would only invite retyping the lines in between, so it
  names one `read_file` over the window instead. Below 60%, or for an `old_string`
  over 2 000 characters or a file over 10 000 lines, there is no guess: a plausible
  wrong "closest match" is worse than none, and the message says to re-read and
  rebuild rather than resend. The measurement that sized this was thin — one real
  "not found" in 161 dogfood edits — so the layer is a floor under a rare failure,
  not a fix for a common one.
  When it refuses an unread target (Plan 156), the message names the line `old_string`
  lands on (under the same three layers) and one read that clears it — a 60-line
  window starting 20 lines ahead of the match, which both qualifies the file and shows
  the model what it is about to change. That window is only useful advice under Plan
  155; while a complete read was the rule, the hint had to point at the first *unread*
  line instead. An `old_string` that no layer places adds nothing to that refusal:
  the nearest-block diagnosis belongs to the read-and-missed failure, not this one.
- **A read that went stale is named at the next round boundary (Plan 197).** Plan
  195's note only speaks when the model edits; a model that answers from a read a
  `cargo fmt`, a `sed -i` or the user's editor has since rewritten gets no signal at
  all. So at every round boundary, at every depth (a sub-agent has a `FileState` of
  its own), the observations are checked against disk and the paths whose bytes
  changed are named in a `<system-reminder>` — **names only, never content**. After
  Plan 195 a stale read costs an edit nothing, so feeding the new bytes in ahead
  would save no round trip; it would only buy information, priced as a whole file. A
  line per path is what information costs, and the model decides whether to read
  again. The criterion is `FileVersion::same_content`, the one `edit_file`'s note
  uses, and a test asks both about the same `touch`/`chmod` so they cannot drift.
  Cost: one stat per observation, a hash only when metadata moved (a metadata-only
  result is remembered so the next boundary does not hash again). Each change is
  named **once per read**: a named path is skipped until a read or a write replaces
  its observation, because saying it twice adds nothing to what the model holds —
  and a log file something keeps appending to would otherwise be named every
  round. Changes the model made itself through `bash` are named too; its own
  `edit_file`/`write_file` refresh the observation and are not. A deleted path is
  named as deleted. Past 10 names the list becomes a count — measured, see
  `CHANGED_READS_NAMED_MAX`. The reminder is recorded as a user message of its own
  at the end of history, the same place and shape as Plan 190's todo reminder. It
  cannot ride a tool result the way the reread advisory does, because it belongs to
  none: it is about what happened between two rounds. As a plain message it needs no
  new rollout item, and replay and resume show it where the model saw it.
- Mutation preflight binds either the existing direct parent or the nearest existing
  ancestor after pre-hooks but before permission. Original spelling and the frozen
  effective target both reach the gate; approval itself has no directory side
  effects. After approval, Unix walks missing components with
  `mkdirat` + `openat(O_DIRECTORY|O_NOFOLLOW)`. Windows uses retained directory
  HANDLEs, `NtCreateFile(RootDirectory=...)`, rejects every reparse point, and binds
  volume + 128-bit file ID. No Windows pathname-open/rename fallback is used.
- At the final parent, target reads, streaming fingerprints/equality checks,
  same-directory exclusive temp creation, final freshness/identity checks, rename,
  and cleanup stay capability-relative. A new leaf's commit uses a **non-replacing**
  rename: Linux `renameat2(RENAME_NOREPLACE)`, macOS `renameatx_np(RENAME_EXCL)`,
  and `linkat(temp→leaf)` + `unlinkat(temp)` on filesystems or kernels that refuse
  the flag. A plain `renameat` there would silently replace a leaf created after the
  final freshness check, which is the race the check exists to lose. Unix also uses
  `unlinkat` plus file and directory sync; a directory fsync the filesystem refuses
  after the rename landed (EINVAL/ENOSYS on some FUSE and network mounts) is reported
  in the tool result as unconfirmed durability, not as a failed edit — the bytes are
  already visible, and reporting failure sent the model to retry an edit that had
  happened. Windows flushes the file handle and uses
  `NtSetInformationFile(FileRenameInformationEx)` with a retained parent HANDLE for
  handle-relative atomic visibility. Windows does not claim a portable
  POSIX-equivalent directory-entry durability guarantee. On Windows, failed nested
  writes release their retained child handles, reopen each cleanup candidate relative
  to its retained parent, revalidate stable identity, and set disposition only on an
  empty matching handle; existing, competitor-created, replaced, or non-empty
  directories are not deleted. POSIX has no portable atomic handle-bound `rmdir`: an
  inode check followed by `unlinkat(name)` can race with a same-UID name swap. Failed Unix
  nested writes therefore conservatively leave their newly created empty
  directories rather than risk deleting a replacement. Existing modes are
  preserved; new Unix files/directories use 0666/0777 filtered by umask, while
  Windows inherits parent ACLs. Symbolic/reparse leaves, FIFOs, other non-regular
  targets, parent retargets, and leaf-appeared races fail closed.

The capability boundary closes approval-time alias retargeting; it is not a
filesystem transaction against a hostile same-UID process. POSIX still leaves a
small final identity-check-to-`renameat` namespace window, documented in Plan 49.

The complete-read requirement and fail-on-any-drift Edit policy are deliberately
stricter than Claude Code 2.1.220, which accepts partial qualification in some
paths and may stale-recover an unambiguous edit. Plan 49's executor-level hook
fixtures and dependent mutation pair use the same normalized call inputs as the
real-dispatch kloop report; generated contracts in
the corpus's `paired-parity.json` compare call/event/result/order/workspace
projections and require exact-bundle bridges for cross-profile cells. Detailed
policy differences remain in `tool-matrix.json`.

### Reread advisory (Plan 151)

A `read_file` whose line range intersects one this agent already put in front of
the model is redundant: those lines are still in the conversation. Every third
such read appends a `<system-reminder>` to the result naming the file. It is
advisory only — the read runs, the result is whole, nothing is blocked or
delayed — and it rides on the tool result rather than a history entry of its own,
so a replayed rollout reproduces it in place.

Only a *strict* intersection counts, so paging forward (`offset=1,limit=100`
then `offset=101,limit=100`) never triggers it, and the range recorded is the one
that actually reached the model, not the one requested. Two resets keep the count
honest: compaction clears every range (the folded results left the context, so
reading those lines again is correct), and a file whose version changed starts
over (the lines in context no longer describe it). Keying that second reset on
the file version rather than on which tool wrote is what makes an out-of-band
edit — a `bash` heredoc, another process — count. Counts are per agent, falling
out of the fresh `FileState` a sub-agent already receives.

The period is measured, not chosen: replaying 1 691 real `read_file` calls,
13.8% read over lines still in context, in 172 runs whose longest reached 7. A
3/5/8 ladder would have fired 15 times, 14 of them at the 3.
`scripts/tool-usage.py read_file --since 20260903 --overlap` recomputes it.
`grep` has no equivalent rule — the same pattern against a different path is a
new result, not a reread — and deliberately gets none.

### Tool argument contracts (Plan 267)

Each built-in still publishes a hand-written JSON schema, but the parser is
the authority for what a call means, and the two are pinned to the same key set:
`every_schema_matches_its_parsers_accepted_keys` walks `Builtin::ALL` and
compares `schema.properties` against the keys that tool's parser accepts. A
field removed from a parser but left in the schema — the `max_rounds` drift that
survived across `run_agent`, its TypeScript declaration and two bridges — fails
that test instead of surviving as a call the model is invited to make and the
runtime always refuses. Schemas are closed (`additionalProperties: false`) and
every parser rejects an unknown key.

The shared helpers live in `tools/args.rs` rather than in each tool:

- explicit `null` is omission for optional fields (the model uses it for "not
  filled in"); a required field still reports that it is missing;
- unknown keys, wrong types and required-field failures use one shape per tool
  (`<tool>: unknown field 'x'` / `<tool>: key must be a string`), and an echoed
  model-supplied key is control-character-sanitized and character-bounded;
- a missing required argument still lists the other keys the call carried, so a
  model that used another harness's spelling can see that its key went nowhere.

`run_agent`'s structured Workflow variant reads the same options through a
`deny_unknown_fields` serde struct, so `isolation: 1` and misspelled options are
errors rather than silently degrading to the default. Both `call_agent` bridges
(`run_program` and `workflow`) share one `AgentCallGate` for the journal claim,
the total-call cap, the live slot and cancellation re-checks; each keeps only
its option mapping and error wording. `send_message` and the mailbox share one
payload validator, and `is_unicode_line_separator` has one definition.

`run_program`'s generated TypeScript `AgentOptions` is derived from `run_agent`'s
schema (`agent_type`/`model`) instead of being a second hand-written copy;
`OrchestrationScope` and the helper signatures remain hand-written because they
describe the orchestration API, not a tool input.

### Per-call tool budgets (Plan 151)

Every tool call runs under a budget declared by the tool itself — a `Builtin`
arm, or `ToolSource::call_timeout` for an external source — rather than by a
table of names in the dispatcher, so a budget cannot silently stop applying
because a name was misspelled. The default is **no budget**: a tool waiting on a
person or running a whole sub-agent has no deadline anyone could pick for it.
What carries one:

| tool | budget | why |
|---|---|---|
| `bash` | its own `timeout_ms` (default 60 s) + 30 s | the inner bound ends the call at the requested budget (handing the tree to the background), so the outer one only catches a `bash` that failed to return — and never overrides the value the model asked for |
| `read_file` / `grep` / `glob` | 60 s | a floor under a wedged mount, not a budget real work meets: across 742 calls that had a round to themselves these peaked at 0.03 s, 4.65 s and 0.05 s |
| any external source tool | 300 s, source-overridable | the hole this exists for — before it, an MCP server that stopped answering hung the session with no bound at all |
| everything else | none | `run_agent`, `run_program`, `workflow`, `ask_user_question`, plan mode and the local state tools |

The budget is armed around the executor, **after** the permission gate: a human
deciding whether to approve a call is not the tool hanging, and this repo's own
logs show approval waits are by far the slowest thing a call does (`skill` at
3 304 s). On expiry the call's own cancellation token — a child of the turn's, so
an interrupted turn still behaves exactly as before — is cancelled first and the
call is given until the budget, capped at 5 s, to settle; only a call still
running after that has its future dropped. Cancelling first is what lets a tool
kill its process, remove its temp file and release its lock; dropping second is
what actually ends a hang, and for an external source it is the only mechanism
available, since that seam passes no token.

The model is told the truth about both: `timed out after 60s … Nothing killed
it: a tool that does not honour cancellation may still be running in the
background`. One timeout never fails the rest of its concurrent batch, and a
call that finished despite the cancellation keeps its real result rather than
being overwritten with a timeout.

### Dropped tool futures (Plan 249)

Dispatch can drop a tool future at any await, not only at the two explicit
"timed out / interrupted" results. Once the turn is cancelled, `run_one`'s
`select!` keeps waiting only for a foreground Bash that already spawned, a
committed local send, or an expired budget; every other call has its future
dropped, and a tool that ignores cancellation may still be running. So a
resource created before that point is released by whoever owns it, never by
code after the next `?`. Synchronous resources use
`cleanup::RemoveFileOnDrop`: it is armed when the file is created and disarmed
only once a lasting owner has taken it, which covers a cancelled turn as well
as an early error. Asynchronous teardown is owned by a session-tracked
supervisor (`Config::cleanup_tasks`, a `TaskTracker`): a foreground or workflow
sub-agent's worktree lives in that supervisor rather than in the tool future,
so cancellation still runs `worktree::finish` and emits the agent-end event;
session shutdown closes the tracker and waits for it under the same 2 s bound
as the other background workers.

Session forks follow the same rule from the other direction: the fresh branch
file is guarded from the moment `fork_session` creates it and disarmed only
after the history or thread that owns it takes over — a failure in
`recover_for_writing`, `replace_session`, or `resume_options` removes it
instead of leaving a newer-mtime file for `--continue` or `thread/list` to
pick up.

### Notebook cells (Plan 57)

A lowercase `.ipynb` path passed to `read_file` is rendered cell-by-cell rather
than as raw JSON. Markdown, code, and raw source preserve cell order and IDs;
missing IDs are displayed as `cell-N` without modifying the file. Code outputs
preserve text/image/text order, and supported PNG/JPEG/GIF/WebP outputs use the
same structured image blocks as ordinary image reads. Markdown attachments are
not treated as code outputs. Notebook input is capped at 10 MiB, visible text at
the same 30,000-character budget an ordinary read uses, and decoded output images
at 16 files / 5 MiB total. The budget used to be 7,000, which made any notebook
that large permanently uneditable (`editable=false` ⇒ no `notebook_edit`
qualification) while an ordinary file of the same size still qualified; paging a
notebook is rejected instead of presenting partial cells as complete.

A complete, untruncated cell-aware read grants a separate notebook-qualified
observation. The model-visible **`notebook_edit`** tool then accepts an absolute
lowercase `.ipynb` `notebook_path`, required `new_source`, optional `cell_id`,
`cell_type` (`code|markdown`), and `edit_mode` (`replace|insert|delete`, default
`replace`). Replace preserves unknown fields and metadata, while resetting code
outputs/execution count. A `cell_type` change moves the fields nbformat validates
per type: code gains `execution_count: null` and `outputs: []` and loses
`attachments`; markdown loses `execution_count` and `outputs` (both make
`nbformat.validate` reject the document). Insert requires a type and creates an
8-hex ID for nbformat 4.5+; delete removes only the selected cell. The ordered
serializer preserves untouched object order, uses one-space indentation, and
emits no trailing newline.

`notebook_edit` requires the current file to be complete, fresh, and
notebook-qualified. A generic raw read or ordinary `write_file`/`edit_file` does
not grant that authority. It reuses the same retained parent descriptor, keyed
path lock, no-follow opens, final version check, same-directory synced temporary
file, atomic rename, cleanup, and parent sync as other mutations. Failed edits
leave bytes unchanged and conservatively clear qualification. Worktree switches
use a fresh `FileState`, so a read in the main checkout cannot authorize an edit
inside the worktree. Permission rules and approval previews use
`notebook_path` as a first-class canonical path and show a cell-source diff.

The pinned Claude Code 2.1.220 profile did not expose a standalone
`NotebookRead`; its behavior is likewise an internal `Read(.ipynb)` adapter.
Plan 57 also found plugin-backed LSP locators, but `ENABLE_LSP_TOOL=1` alone did
not register LSP and no authoritative hermetic enabled-plugin profile was
available. kloop therefore has no speculative production LSP client; that
matrix row remains `unknown` rather than being called globally missing.

## Search tools (Phase 2, ninth slice; Plan 49 parity pass)

Dedicated read-only `grep` and `glob` tools (`core/src/tools/search.rs`), built on
ripgrep's own crates (`grep-searcher`/`grep-regex`/`ignore`) — no external
binary, no shell-quoting pain, and both are read-only by verdict: they skip
the approval gate and join concurrent tool batches. Shapes follow cc's
Grep/Glob:

- **grep**: `pattern` (Rust regex) plus `path`, `glob`, `type` filters;
  empty JSON strings for `glob`/`type` mean “filter omitted” (whitespace is
  not trimmed); `output_mode` = `files_with_matches` (default,
  newest-first) | `content`
  (`path:line:text`, `-n`/`-A`/`-B`/`-C`, `context`, and `-o` supported) |
  `count`; `-i`, `multiline`, and numeric-or-string `head_limit`/`offset`
  paging (default 250). An explicitly supplied single-file path uses CC's
  basename-free content format. Honors .gitignore, searches hidden files,
  never descends into VCS dirs, skips binary files, binds each candidate to a
  canonical no-follow regular-file descriptor before filtering and searches that
  descriptor (not a later pathname lookup), clips matched lines at 500
  characters, caps model-facing text at 30,000 characters, and stops after a
  20s budget with a partial-results note.
- **glob**: gitignore-style `pattern` under `path` (an empty pattern lists the
  tree), newest-first, capped at exactly 100 paths with an explicit count of
  paths actually shown after the character cap. Code-mode callers receive the
  count-capped array. 搜索根用 `metadata` 校验并跟随目录符号链接。路径不存在、目标或
  中间分量类型错误、其他 I/O 错误分别报告，后者带原始错误原因。正式遍历正常结束且无
  可见匹配时，诊断遍历关闭 `.ignore`、Git 忽略文件、全局规则与 `info/exclude`，沿用同一
  模式、VCS 目录排除和读权限过滤。两次遍历共用 20 秒预算，诊断最多检查 4096 个条目，
  含模式不匹配及被排除的条目。首个可见匹配只给模型文本追加忽略规则提示，候选路径
  和内容不进入结果。达到预算、出现遍历错误或没有可见候选时保留原空结果。

Two deliberate deviations from cc (documented in plan 14): `glob` honors
.gitignore (cc's does not — a Rust tree would drown in `target/`), and the
newest-first sort happens before the cap so truncation drops the stalest
files, not the freshest. cc has no LS tool anymore; kloop follows (bash `ls`
is already read-only-whitelisted).

Both read tools honor the read gate's blocklist uniformly (cc's
`getFileReadIgnorePatterns`; `Permissions::read_path_blocked`, plan 31): a file
covered by a `read_file` deny rule (`read_file(**/*.pem)`, or the whole-tool
`read_file` form) or on the sensitive-path list (`.env*`, `.ssh`, `.git`, the
private `~/.kloop`, …) is dropped from grep/glob output — before its contents are read —
so a deny meant for reads is not slipped by grep, and secrets do not leak
through a search. Grep also skips files with multiple hard links because the
pathname cannot classify another name for the same inode. Each reason has its own
count: deny/sensitive files are `[N paths hidden by deny/sensitive rules]`, hard
links are `[N paths skipped: multiple hard links]`, and a candidate that could not
be opened (EACCES, a leaf that vanished, a non-regular file) is
`[N files could not be opened for reading]` — a hard link used to be counted as a
deny, and every other open error used to disappear, so a filtered result could
claim nothing was hidden. These are output
filters, not an approval prompt (a tree walk touches too many paths for the
gate's one-path ask); it applies in every mode but `--mock`, `--permission-mode
bypass` included.

## Foreground bash lifecycle (Plan 50 parity pass)

Foreground `bash` runs the user's shell (the Unix `$SHELL` when kloop can
classify it, else a frozen executable POSIX `sh`; WSL validates `/bin/bash`;
native Windows uses only a validated Git for Windows `bin\bash.exe`). With a
captured login environment the command runs non-login (`-c`) carrying it; without
one it runs `-lc`, whose `/etc/profile` re-initialization is then the login
behavior the user's own profile expects. Unix discovery skips non-executable
`sh` candidates and validates the fallback/symlink target; Windows never
substitutes PowerShell,
`cmd.exe`, WSL, Cygwin, BusyBox, or an arbitrary PATH `sh.exe`. stdin is closed
and stdout/stderr use separate pipes. Both pipes are drained concurrently to
EOF, so a child filling one stream cannot deadlock behind an unread other
stream. Each stream retains at most 1 MiB while continuing to drain
discarded bytes, and a cap that lands inside a multi-byte character is cut back
to the boundary so the retained bytes never decode as U+FFFD (nor absorb the
first bytes of the other stream when the two are merged); that trims a byte or
two, and the capture is final from then on — later chunks are counted but not
kept, so the buffer stays a prefix of the stream rather than a splice. The readers write into
shared buffers rather than owning them, which is what lets a drain that outlives
the reap bound still contribute: a descendant that left the process group keeps
its inherited pipes open after the tree is reaped, and that case now returns the
command's output and exit status plus one line saying the pipe stayed open,
instead of failing a command that succeeded. The merged model-facing result is
UTF-8 lossy, capped at 30,000 characters, and says how many captured characters
and additional bytes were omitted. When the cap cuts it, the whole captured text
is first written to the offload store and the notice names that file and its
line count, so the model reads the rest instead of re-running the command (plan
272: 6 of 11 measured reviews had a diff cut this way). The inline excerpt keeps
stdout's head and reserves up to 8,000 characters at the tail of stderr, so a
failure reason written there survives a stdout that alone fills the budget; a
seam marker separates the two parts when both the cut and stderr are present. A
sandboxed bash run is formatted (and spilled) only when its own result is what
the model gets: an approved escalation returns the unsandboxed re-run instead,
so the first run's text is never saved. The sandbox-denial check reads the whole
captured text, not the inline part — stdout comes first, so with more than the
inline budget on stdout a denial line on stderr was cut away and neither the
escalation nor the hint appeared. stdout precedes stderr in the canonical result,
followed by `[exit status N]` or `[killed by signal]`; an empty successful run
returns `(no output)`.

`timeout_ms` is bounded to 1..=600,000 on both `bash` and `powershell` through
one shared check, and a value outside it is rejected before anything is spawned;
`bash`'s background form ignores the field, so it is not validated there. A
foreground `bash` call whose budget expires is not killed: the live process
tree, its sandbox, and its pipes are handed to the background registry (Plan
300). The bytes captured so far form the inline result (formatted exactly as a
normal result, including the spilling rule) and the beginning of the new
`bg-*.out`; both capture locks are held while the prefixes are queued ahead of
the readers switching to forwarding, so no byte is lost or reordered within a
stream.
The result then names the background ID and output path and gives the blocking
`bash_output` example, instead of `[timed out after N ms]`. Promotion is the
default only for model-issued foreground calls: plan-mode calls, scheduled
checks, PowerShell, Program-issued calls, and injected `!cmd` commands keep the
old kill-and-report timeout. The scheduler has no model turn to use the ID; plan
mode may not leave background work running, whether or not it has a workspace
sandbox; PowerShell has no background registry; a Program cannot call
`bash_output` or `stop_bash`, and an injected command's output is consumed
synchronously. Promotion requires both controls in the caller's tool catalog
and allowlist. A global whole-tool deny on either control also keeps the
kill-and-report timeout. If the registry closes first or the output file
cannot be created, the tree is killed and the result carries
`[timed out after N ms]` plus the reason it could not continue. Turn
interruption keeps its exact `interrupted` text — the dispatcher and the
transcript contract key on it — and deliberately drops the partial capture;
cancellation is checked before the timeout branch, so an interrupt at the same
instant never promotes. A successful hand-off is different: dispatch treats the
receipt as an irreversible commit, so a turn cancellation that lands during the
post-tool hook waits for the hook and keeps the result instead of replacing it
with `interrupted` and stranding a shell the model can no longer name.

`bash` also takes an optional `description` (Plan 156) under the same display-only
contract as `run_agent`/`run_program`: at most 200 Unicode characters, nonblank,
single-line, control-character-free, and rejected before anything is spawned.
It never reaches the shell and never changes the result — the transcript
row leads with it and keeps the command after it, so a row truncated to a narrow
terminal still says what a long one-liner is for. The session-owned background
lifecycle row (`BackgroundTaskUpdated`, below) reads the same way: `Bash(bg-*)`
and the description lead, and the command gets a full-width row of its own. When
the model gave no description, the one-line projections fall back to the command;
the terminal notification written into history names the job by that label
instead of re-quoting the whole command.

The schema keeps it optional (a call without one runs as before), but its prose
says what the field is for and asks for one on every call. A model settles on
its first `bash` call of a session and copies that shape for the rest of it, so
the wording that call reads decides a whole session: the original "optional
display label, never changes the result", borrowed from `run_agent`, let whole
sessions go without a single description.

Every spawn owns a complete process tree: a dedicated process group on Unix or
a fixed pair of dedicated Job Objects on native Windows. Windows creates the root
suspended, assigns it to a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job, and resumes it
only after assignment succeeds; create/assign/resume failure is fail-closed and
never falls back to a bare child. Every Windows Bash and PowerShell root also runs
under `DEBUG_PROCESS`: each process gets exactly one first-chance initial
breakpoint consumed by the debugger, while later breakpoints and all other
exceptions remain unhandled. A descendant create event is admitted to the root or
containment Job before its first thread continues. Admission and termination use
one lifecycle mutex, so termination permanently closes admission before killing
both Jobs and a late event process cannot escape. Debug image/DLL file handles are
closed explicitly; process/thread debug handles remain owned by the debugger
contract and are closed by the system after their exit events are continued.

The stdio handle-list owns both its attribute storage and handle-value array until
`CreateProcessW` completes. A workspace-wide child-creation gate serializes that
short inheritable-handle window with hook, MCP, Git, and other kloop process
spawns, so an unrelated child cannot steal a pipe writer. Environment keys retain
raw UTF-16 and use Windows ordinal case-insensitive comparison; a cancellable wait
future re-polls one persistent process waiter instead of leaking a blocking waiter
on each watchdog tick. A timeout or turn cancellation terminates the entire tree,
explicitly waits/reaps the direct shell child, confirms the tree is empty, and
finishes the debugger within one shared absolute cleanup deadline; it never stacks
separate phase timeouts or performs an unbounded thread join. Only then are pipes
drained under their own short bound. If the shell leader exits normally while a
descendant remains, foreground completion terminates that residual tree before
waiting for EOF. A synchronous Drop guard closes admission and terminates the Jobs
without sleeping or joining. The dispatch layer preserves the boundary:
cancellation during hooks or approval cannot spawn the command; once foreground
Bash has spawned, dispatch waits for cleanup rather than dropping the future and
returning early. Concurrent read-only Bash calls each finish their own cleanup
before paired interrupted results are returned.

These are intentional safety differences from the pinned Claude Code 2.1.220
behavior. Both implementations promote a stubborn timeout to background work
now, but by different contracts: kloop promotes only when its own foreground
budget expires, hands the same process tree over, and leaves plan-mode,
scheduled, and PowerShell runs on kill-and-report. Its running SIGINT path
reports `interrupted` and reaps the tree, where cc reports a user
rejection/abort; the isolated fixtures observe TERM-ignoring descendants still
alive after both of cc's results. kloop keeps no-survivor foreground
cancellation, its native `timeout_ms`/result envelope, and the stricter
permission/sandbox pipeline. Both implementations do agree on input-dependent
batching: read-only calls may overlap, while opaque calls execute serially.

## Background bash (Phase 2, tenth slice)

`bash` takes `background`: the command starts in its own owned process
tree (Unix process group or Windows Job), stdout/stderr interleave straight into
a file under the session store's `offload/`
(`bg-*.out`, fd-level — no reader tasks, no pipe deadlock), and the tool
returns immediately with the ID and the output path.

A foreground call promoted at its budget joins this same registry without a
restart (Plan 300): the output file starts with the bytes already captured
(stdout prefix, then stderr prefix), the two foreground pipe readers switch to
forwarding their chunks to that file, and the monitor then owns the child
exactly as it would after a native background launch. Each stream keeps its
own order; cross-stream order after the hand-off is chunk-arrival order, since
the separate pipes never exposed the original interleaving. The captured
prefix is capped by the foreground buffer (1 MiB per stream, with dropped bytes
reported), while everything after the hand-off is written in full until the
registry's 1 GiB watchdog. Promoted shells publish the same lifecycle and
completion notification, accept `stop_bash`, and have the same lack of a total
duration cap as `background: true`; only their output plumbing differs.
Completion is not reported until the readers and writer have finished. A reader
or writer error, or a pipe that stays open past the reap bound, makes the shell
`failed` rather than `completed`, even if the child exited 0: the output file is
then not the complete record. Each write awaits the previous write's result.
When the queue empties, the writer also awaits the last write through
`flush` (no disk sync), so a failure is visible even when the command goes
quiet. The monitor observes the writer while the process runs and terminates
the tree on error, using the existing watchdog to retry a failed termination.
After the readers end, the monitor awaits any remaining writes before
publishing the terminal state. A stalled filesystem can delay publication
indefinitely.

Companions:

- **bash_output** `{bash_id, block=true, timeout_ms=30000}` — blocks until
  the specified command finishes (or the timeout), or peeks with `block=false`.
  `timeout_ms` is a maximum wait (up to 600,000 ms), not a fixed delay: completion
  returns early. Both tool descriptions direct dependent steps here instead of
  `sleep` or shell polling, and the launch receipt includes a runnable example
  with the actual ID. Steps without that dependency can continue other work.
  A wait that ran out of time says so — `still <state> after <timeout_ms>ms` —
  while a peek or a finish reports `running` / `completed (exit 0)` / `failed
  (exit N)` / `killed (reason)`, plus the last 30k bytes of output (read the
  file with `read_file` for more). A shell that finished but whose result is
  still being delivered (`Finishing`) is the one active state that does not say
  `still <state>`: it says `the command finished; its result is still being
  delivered after <timeout_ms>ms`, because "still finishing" reads as work in
  progress and sends the model back to wait for a job that is already over.
  That tail starts on a UTF-8 character boundary even when the byte offset would
  land inside a character. Read-only: skips the gate, joins concurrent batches.
  These are instructions to the model; unit tests of the text and early return
  do not establish that the
  wording changes its tool choices. In plan 220's incident-context replay,
  fixed sleeps occurred in 30/30 old-wording and 27/30 new-wording samples;
  only 3/30 new-wording samples chose blocking `bash_output`. This wording
  alone does not reliably prevent the reported behavior. A fresh comparison
  with the harness reminder below found 27 fixed sleeps in 30 control samples,
  while the revised runtime produced 27 blocking `bash_output` calls, two
  nonblocking `bash_output` calls, and one upstream failure in 30 samples;
  none of its completed replies used a fixed sleep.
- **stop_bash** `{bash_id}` — terminates the whole owned process tree and waits
  up to 5 s for the registry to confirm. If the shell is still active when that
  window closes, it says `stop requested for <id> (<command>); it is still
  <state>` instead of claiming the stop completed. Auto-allowed: it can only
  signal processes this agent itself started. A failed terminate is retried on
  every watchdog tick rather than abandoned after the first error.

Both waiters subscribe to the registry's activity watch instead of polling the
table every 100 ms: any terminal transition wakes them, and every wake re-reads
the current state (a change may belong to another shell).

Semantics: permission checks are identical to foreground bash (the command
string is what's judged, not where it runs); `timeout_ms` is ignored in
background mode (cc drops the timer too); interrupting a turn never touches
background shells. Every shell publishes a session-scoped lifecycle
(`running` → exactly one `completed` / `failed` / `cancelled`) to all
frontends. On terminal state, the launching agent's step-boundary inbox receives
only the status, summary, and output-file pointer — command output stays in the
file. A running turn sees it at the next sampling boundary; the TUI autowakes
when idle; plain/server deliver it on the next turn. `stop_bash`, a 1 GiB
output-file watchdog, and explicit session shutdown reap the whole process
tree. 后台 Bash ID 统一为 `bg-` 加 11 位 Base58 随机串；UI、工具回执和
`offload/<id>.out` 使用同一个 ID。输出文件以 `create_new` 排他分配，遇到重名
重新生成，并把已取得的句柄直接交给子进程，禁止随后按路径重新打开覆盖。

At sampling boundaries, active shell IDs also produce a separate
`Injected::Harness` message at the end of history. The system treats tool
output as data, so the launch receipt alone is not the authoritative channel
for the waiting instruction. The reminder directs dependent work to blocking
`bash_output`, including commands whose results go to another log file;
independent work can continue. It lists only active native jobs. The reminder
builder sorts IDs lexicographically before rendering the list and choosing the
example ID, so callers need not sort them. It is suppressed when the agent
cannot use `bash_output`. The registry
is session-scoped and shared with sub-agents: a child with access to
`bash_output` receives the same active-job list in its own history and can read
the parent or a peer's job through that tool. This reminder is deliberately not
suppressed by agent depth. Each history deduplicates an unchanged reminder;
completion clears that state without
appending another message. Earlier reminders remain in append-only history;
querying their IDs still returns the job's current status and output.
Compaction and rebase reset the deduplication memo, and the round loop
rechecks after predictive compaction so a live job's reminder is restored
before sampling. Every path that replaces history items must reset that memo;
both current replacement paths have regression coverage. The message is
persisted with the history, leaving the system prompt and earlier cache prefix
unchanged. Shell scripts retain their
original semantics, including legitimate uses of `sleep`.

Literal regression assertions pin the complete measured reminder wording
independently of the renderer, with the timeout derived from its constant.
They detect text drift; model compliance still requires real-model sampling.

Session shutdown closes both background registries before worktree teardown,
requests cooperative cancellation, then bounds the wait (worker abort or shell
SIGKILL fallback). Late terminal events are thread/session scoped rather than
being attached to a fake turn id; a terminal transition wins once, so a stop /
natural-completion race cannot reinject or notify twice. The shell registry
remains separate from the agent/program/workflow registry because it owns an output file
and reinjects only a pointer, while the other executions reinject result bodies.

Deliberately not ported: cc's stall policy and model-visible `Monitor`. kloop's
timeout promotion (Plan 300) is narrower: it is triggered only by the
foreground budget, never by a stall heuristic, and it hands the process over
as-is. Exact 2.1.220 evidence shows Monitor is a
different, server-flagged (`tengu_amber_sentinel`, default off) tool for
streaming every command stdout line or WebSocket frame; the clean CLI profile
does not expose it. See `docs/plan/51-background-monitor-parity.md`.

## Native Windows PowerShell (Plan 62)

Native Windows conditionally registers a separate foreground-only
`powershell {command, description?, timeout_ms?}` tool. Its optional
`description` is the same display-only one-line label as `bash`'s — it heads the
`PowerShell` row above the `PS>` script line, never reaches PowerShell, and never
changes the result. Startup chooses the highest trusted
PowerShell 7 installation: versioned MSI roots plus installed official
`Microsoft.PowerShell[_-LTS]_8wekyb3d8bbwe` MSIX package roots resolved through
the Windows package API. Candidates are ranked by the executable's file-version
resource. A reported v7 resource is authoritative and a reported non-v7 resource
is rejected; only the Win32 "version resource missing" result may fall back to
trusted MSI directory or official package metadata. Access, query, signature, and
format failures are invalid rather than metadata fallbacks. This handles MSI's
fixed `PowerShell\7` directory without letting an older MSIX outrank a newer
binary. Startup never trusts an arbitrary PATH `pwsh.exe`. It then falls back to
Windows PowerShell 5.1. An explicit `[shells].powershell` absolute executable
path takes precedence. PowerShell availability is independent of Git Bash, so a
Windows session may expose one or both shell families. The resolved executable
and flavor are frozen into the runtime snapshot.

The executor passes a UTF-16LE `EncodedCommand` to a fixed
`-NoLogo -NoProfile -NonInteractive -EncodedCommand` argv. It does not use a
temporary script, `Invoke-Expression`, a profile, or `ExecutionPolicy Bypass`.
The payload sets UTF-8 console/native output encoding, clears `$LASTEXITCODE`
before the original script, and runs that script in a `try` inside its own
script block. A `finally` immediately snapshots final `$?` and `$LASTEXITCODE`,
so a top-level `return` cannot bypass status capture; the wrapper then compares
newly-added `$Error` entries. New PowerShell errors return 1; a successful final
PowerShell operation returns 0 even if an earlier native command left a stale
nonzero code; an otherwise-failed final native command propagates its nonzero
code; all other failures return 1. Multiline text, Unicode, here-strings,
trailing comments, `return` output, and explicit `exit N` retain their meaning.
Hooks, permission prompts, events, history, and `PowerShell PS>` TUI rows always
carry the original script, never the encoded payload.

PowerShell v1 has no background mode, stdin/PTY/session channel, executable
override, or sandbox escape field; unknown fields are rejected even if a caller
bypasses the published schema. It reuses the bounded dual-pipe foreground
executor, credential environment scrub, timeout/cancellation cleanup, and the
mandatory Windows Job set. The Jobs are process-tree containment only: Windows
still has no restricted-token/AppContainer filesystem or network sandbox. Every
Windows Bash and PowerShell process uses the fail-closed debug gate because an
MSIX-hosted `Start-Process` descendant may not remain in the root Job. The root
is still assigned before resume; each descendant create event is admitted under
the same lifecycle lock that permanently closes admission during termination,
then any non-member is assigned to the second kill-on-close Job before its first
thread continues. Open, membership, assignment, or debug-continuation failure
terminates the event process and both Jobs. Cleanup owns this fixed Job set and
never falls back to PID scanning, a bare child, uncontrolled breakaway, or
direct-child kill.

All PowerShell execution in one session also shares one exclusive async gate.
Direct calls and foreground/background code-mode programs therefore cannot
overlap even when they use separate dispatch rounds or `CoreBridge` instances;
Config clones and sub-agents share the gate, while independent server sessions do
not. The gate is acquired after hooks and permission approval but before spawn,
so cancellation while waiting creates no process. It is released before
post-tool hooks and is never held around `run_program`, `run_agent`, `skill`,
`wait_for_activity`, or other orchestration wrappers.

Permissions treat every PowerShell script as `PowerShellOpaque`; the Bash AST
and read-only classifier are never applied. Plan mode rejects it without asking;
manual 每次询问，除非当前项目已有 whole-tool `powershell` allow；bypass 直接放行。
whole-tool `deny` 在所有模式下直接拒绝，`ask` 在 manual 下优先于 allow；
`powershell(...)` prefix rules are rejected, and
interactive approvals authorize only that one call — no opaque script is cached or
persisted by a PowerShell prompt. Prompts are labeled
`[unclassified PowerShell]`；额外的原文匹配器让明显的 Windows 敏感路径在 manual
下强制确认，bypass 跳过确认。这不是 PowerShell 数据流分析，也不是敏感读取硬拦截。

## Scheduler (Plan 58)

实现按职责分在 `core/src/scheduler.rs` 与两个私有子模块（plan 181）：父模块保留
时钟、任务数据类型、调度策略与 check 生命周期；`scheduler/cron.rs` 负责五字段解析、
时区转换、字段跳跃与 DST offset 折半；`scheduler/store.rs` 负责私有文件、跨进程锁、
存储校验与原子持久化，加载时仍调用 cron 解析器校验表达式。三个原有公开类型
`CronSpec`、`SchedulerTimeZone`、`DurableStore` 从父模块重导出，调用方路径不变。
私有存储与 CLI 的 `private_store` 仍各自维护，未作跨 crate 合并。

The scheduler is an in-process, depth-zero, owner-scoped surface. Its model-visible
tools are strict `cron_create`, `cron_delete`, `cron_list`, and `schedule_wakeup`;
`/loop` translates fixed intervals into cron instructions and uses dynamic wakeups when
no interval is supplied. `cron_create` requires `cron` and `prompt`, defaults
`recurring` to `true` and `durable` to `false`, and accepts a five-field local-time cron
expression. A recurring job lives for at most seven days: its final due tick is delivered,
then the job is deleted. `schedule_wakeup` normally requires `delay_seconds`, `reason`,
and `prompt`; it rounds, clamps to 60–3600 seconds, aligns to the next minute, and
atomically replaces the owner's previous dynamic wakeup. `stop:true` clears only that
dynamic slot, never fixed recurring cron jobs.

**`cron_create.check` (plan 199)** is an optional shell command run at each fire,
before anything is delivered: exit 0 skips the fire (the job still rearms; nothing
enters the Inbox, no delivery turn starts), a non-zero exit delivers the prompt with
`[scheduled check `…` failed]` and the check's output appended, and a check with no
verdict — refused by the gate, failed to spawn, or no runner bound — delivers too, with
`could not run: <reason>`. A broken check that went silent would be a job that silently
stopped firing, so uncertainty always wakes the model. The check faces the **full bash
gate on every fire** (`check_call`, then the same foreground run with sandbox and
escalation) — the `/name` `` !`cmd` `` injection path's shape, through a shared
`ToolCtx::harness` — so an unapproved check prompts when it fires, and a remembered
approval is what makes it quiet; there is no create-time pass that later fires run on.
The scheduler owns *when* and a `CheckRunner` owns *how*; the tools bind one holding the
session Config on the first scheduler tool call, and because that Config holds the
scheduler, `Scheduler::shutdown` takes the runner out and aborts running checks to
break the cycle. A check runs off the worker loop, one per job: a fire that finds its
job's previous check still running is skipped, not queued. A durable job's check is
stored with it (absent in older files, which read unchanged) and runs in, and under the
gate of, whichever runtime claims the fire. `schedule_wakeup` has no check: it is the
model's own next step, not unattended polling.

These names are intentionally native. kloop exposes `schedule_wakeup.delay_seconds`,
not Claude Code's `ScheduleWakeup.delaySeconds`, and provides no PascalCase compatibility
aliases. The tools appear only on a scheduler-capable depth-zero owner surface; they are
not available to sub-agents, mocks, or the `run_program` TypeScript API. `cron_list` may
run concurrently; scheduler mutations are serialized.

Session-only jobs exist only in the in-process registry and disappear at shutdown.
Durable jobs are stored at:

```text
~/.kloop/scheduler/<project-key>/scheduled_tasks.json
~/.kloop/scheduler/<project-key>/scheduled_tasks.lock
```

The project key is the `ProjectId` of `WorkspaceIdentity::session_partition` — the same
partition sessions and durable approvals use — so a primary checkout and its worktrees share
one key and a non-Git project uses its own canonical cwd. Scheduling therefore never runs Git
itself: the identity is already resolved for the session, an unavailable probe still yields a
directory-domain key, and paths are hashed by their raw OS bytes rather than a lossy spelling.
任务 ID 为 `job-` 加 11 位随机 Base58；持久任务的查重与插入在同一个
存储锁事务内，内存任务在注册表互斥锁内完成。不查找或迁移旧目录。
A durable job is bound to its creating session/thread owner. Other owners cannot list,
delete, or claim it; competing runtimes of the same owner claim under the store lock and
deliver only once. A late durable one-shot remains pending in a headless run or a
server session without question capability until that owner resumes through a
questions-capable interactive frontend.

`CronSpec::next_after` walks candidates by whole calendar fields rather than one
minute at a time. A day is the atom there, because the dom/dow OR rule makes it
one, so an expression that is legal but never fires (`0 0 30 2 *`) exhausts its
one-year window in hundreds of steps instead of 527,040 timezone conversions. A
step is only taken as far as the UTC offset is known to be constant and halves
toward the transition otherwise, which keeps a DST gap firing once and a DST fold
firing twice.

The dom/dow rule is Vixie's, keyed on the **field text**: either field beginning
with `*` makes the pair an AND, otherwise it is an OR. Coverage is not the
signal — `1-31` lists every day but is a restricted field, so `0 0 1-31 * 1`
fires daily rather than only on Mondays, while `*/2` on dom keeps the AND side.

The worker polls the durable store only while this session actually holds a
durable job; a session with none sleeps on in-process change notifications and
never touches the disk. When it does poll, the interval is fifteen seconds, which
bounds only how soon a job written by a second runtime of the same session is
noticed — single delivery is the store lock's job, not the interval's — and stays
well under the one minute past which a claim would count as missed and need the
user's confirmation.

The wall clock decides when a job is due, but a sleep runs on the monotonic
timer, which does not advance while the machine is suspended: one
`sleep_until(deadline)` would wake hours late after a laptop sleep and fire the
job it was waiting for at the wrong time. `SystemClock` sleeps in bounded steps
and re-reads the wall clock after each one, so a clock jump ends the wait at the
first step instead of waiting out a delay that no longer corresponds to wall
time. `ManualClock` already re-checks on every wake.

Due work enters the typed Inbox rather than mutating an in-flight provider request. The
TUI sends one idle `Wake`; the plain frontend selects between stdin and Inbox activity; and
the server allocates a real increasing turn id for a single-flight delivery turn. Headless
stops the scheduler after its main turn and before background task/shell shutdown:
session-only jobs disappear, while durable jobs remain. Scheduler lifecycle is separate
from background Bash and agent registries. It never installs or modifies `crontab`,
`launchd`, `systemd` timers, login items, or any system scheduler.

## Web tools (Phase 2, eleventh slice)

`web_fetch` and `web_search` have their agent-facing contracts (names,
descriptions, and JSON schemas) in `crates/core/src/tools/web.rs`. Their network
operations remain implemented in the `kloop-web` crate and are bound to core's
`ToolSource` seam by the CLI (exactly like MCP servers — core stays
network-free, reqwest lives only in provider and web):

- **web_fetch** `{url}` (strict; unknown fields rejected) — HTTP upgraded to
  HTTPS, embedded credentials and 2000-char URLs rejected, SSRF guard
  (loopback/private/link-local/CGNAT/metadata ranges refused; literal addresses
  are judged directly and DNS names twice — once per hop, and again in a custom
  `reqwest::dns::Resolve` that filters the addresses the connection actually
  uses, so a rebinding answer cannot slip between check and connect; the per-hop
  lookup stays because with an HTTP proxy reqwest resolves only the proxy, and a
  privately-resolving target would otherwise go unseen — and it fails closed: a
  name this host cannot resolve is refused rather than handed to a proxy, which
  could resolve it into the internal network; proxy endpoints from
  `ALL_PROXY`/`HTTPS_PROXY`/`HTTP_PROXY` (either case, `host:port` accepted, none
  under CGI as in reqwest) are the user's declared egress route and are exempt
  from the public-address filter; that exemption is bound to the proxy leg, not
  to the name — the proxy endpoint is refused as a fetch target outright, because
  a `NO_PROXY` match would otherwise connect to it directly and bypass the
  address check),
  same-site redirects followed (max 5), cross-host redirects reported for an
  explicit re-fetch, 20 MiB download cap (paired with the 90s whole-request
  timeout), HTML→text.
  非成功 HTTP 响应保持工具失败，保留状态码和请求地址，按状态补充原因与下一步：
  401 / 403 指向已有认证或授权渠道，404 保留“缺失或对匿名访问隐藏”的不确定性；
  只有可识别的 PR 形状地址（`<owner>/<repo>/pull|pulls/<number>`，含自托管路径前缀与
  尾斜杠）才附 Git 提示：先对照当前 Git remotes，匹配才使用已有 Git 访问查询 PR refs、
  fetch 缺失对象，提醒 head ref 不提供实际目标分支、`git pull` 会改动当前分支和工作区。
  没有 forge 名单时两段的仓库路径与普通 URL 无法区分，所以其他 404 只给通用指引。
  这不读取本地仓库、不自动执行 Git。410 建议确认当前位置，
  429 提示稍后重试并把 `Retry-After` 的值带到模型面前（合法值只有秒数或 HTTP 日期，
  过长或为空的不重复，避免把不可信值当成事实）；其余暂时性服务错误不猜原因。
  不把错误响应正文作为页面内容或审查证据；不自动重试、不改换 URL、不探查凭据。
  DNS、传输、地址限制和权限门仍保留各自失败来源（plan 227、228）。
  正文类型除 `text/*` 与空类型外，先剥掉参数，再按**明确类型名单**（含 `x-` 别名与旧
  拼写：json / x-json / json5 / ndjson / x-ndjson / json-seq / xml / x-xml / xml-dtd /
  javascript / x-javascript / ecmascript / yaml / toml / sh / x-sh / x-shellscript /
  sql / x-sql / csv / markdown 等）或**结构化后缀**（`+json` / `+xml` / `+yaml` / `+toml`
  / `+text`）判断。**不按标记子串判断**：标记不蕴含文本——`xml` 出现在二进制的 OOXML
  文档里（`…openxmlformats…wordprocessingml.document`）、`sql` 出现在
  `application/x-sqlite3`、`x-sh` 出现在 `application/x-sharedlib` 与
  `application/x-shockwave-flash`，这三种都曾被当作文本送进模型。名单之外的类型仍拒绝；
  参数先剥掉，所以也不能靠参数夹带标记。二进制一律拒绝，不用有损解码冒充文本。
  类型判断发生在读 body 之前（plan 261）：指向 PDF 或压缩包的 URL 不再先下满
  20 MiB 才报 unsupported；空 Content-Type 仍按正文开头的 `<` 嗅探。
  正文编码取自 Content-Type 的 `charset` 参数；HTML 在没有该参数时再看头部
  1024 字节内的 `<meta charset>` 与 `http-equiv` 的 content，BOM 由
  `encoding_rs` 优先于两者。预扫描先跳过 HTML 注释——注释里的
  `<meta charset=…>` 不是声明，否则会盖掉紧跟其后的真实声明并静默解出乱码。
  只有正文里的 `<!--` 才算注释：属性值里的 `<!--` 是数据，按注释处理会连同其后
  的真实声明一起丢掉；HTML→text 的注释剥离也按同一规则识别标签与引号边界。
  两处扫描都只在真正的标签起点调用标签尾定位，且标签不闭合就结束——否则正文里大量
  孤立 `<` 会让整段重扫退化成平方复杂度，而这段同步转换无法被 HTTP 超时打断。
  已知编码（GBK、Shift_JIS 等）按声明解码；未声明
  编码仍按 UTF-8 有损解码。声明了无法识别的编码、或字节不符合声明编码时，退回
  有损解码并在正文尾部注明——旧的无条件 `from_utf8_lossy` 会把 GBK 页面变成
  满屏 U+FFFD 却仍像一次成功抓取（plan 261）。
  跟随同站跳转后，正文尾部标注最终落地的地址——跳转是静默的，登录页或中间页
  否则会以“就是被请求的文档”的样子送达（假成功，比它掩盖的 404 更危险，plan 231）。
  Download truncation is reported. There is **no model-text cap**: the body is a
  fetched artifact, and clipping one deletes evidence that the offload seam would
  otherwise keep on disk (bet 1). Everything downloaded is handed to core, which
  spills it and gives the model a preview plus a queryable path. The description
  steers a *first* fetch of a large target into `run_program`, where the body
  lives in a JS variable and never enters the context at all; a body already
  saved to a file is queried in place rather than fetched again. That
  split matters — while both hints stood unscoped, a live run re-downloaded the
  same 2.1 MB on every retry.

  **The download cap is a safety bound, not the visibility decision** (plan 232):
  三处尺寸边界里只有 core 的 offload 层保留工件——工具内联上限（fetch 的
  `MAX_DOWNLOAD_BYTES`、bash 的前台输出上限）会裁掉，search 的 50k 上限裁的是就地
  合成的结果（没有工件可失）。所以 fetch 的上限设在正常目标之上（20 MiB），并**与
  `FETCH_TIMEOUT` 成对**（90s）：只抬字节会让慢链路变成超时，超时丢掉的是整个正文，
  比分页截断更差；90s 仍在 core 给外部工具的 300s 预算内。截断时提示写明上限、
  说明**剩余内容这个工具取不回**、不要重复抓取；要取回 20 MiB 以上的目标需要 Range
  续传（新增 schema 字段 + 每个区间重走 SSRF 门禁），暂不做。
- **web_search**（plan 233、234）输入为严格的 `{query, allowed_domains?,
  blocked_domains?, start_date?, end_date?, exact_match?}`。去掉首尾空白后 query
  至少两个字符，允许/排除域名列表仍互斥；域名在请求前规范化为 host，兼容 URL、
  `*.` 前缀和尾点，非法项、非 HTTP(S) URL 与嵌入凭据明确拒绝。日期必须为真实的
  `YYYY-MM-DD` 日历日期，起始不得晚于结束；`exact_match` 默认 false，true 时
  query 必须至少含一个双引号内的非空短语，且引号成对，标点不保证逐字匹配。
  `SearchBackend` 收到完整 `SearchRequest` 与内部固定五条限制。Tavily（默认）
  保持 basic：域名传 `include_domains`（restrict）或 `exclude_domains`；日期传
  同名字段并开启 `filter_by_published_date`，要求服务端移除日期未知来源；精确
  匹配传 `exact_match`，始终请求 `include_published_date`，不请求生成回答或正文。
  Brave 把域名转成 `site:` / `OR` / `NOT site:`，多个允许域名各带完整 query，
  短语沿用原有引号；日期经 `freshness` 传区间，单边日期在发请求前说明适配器
  限制。操作符是服务端实验能力，发出条件不等于本地证明了引擎的严格执行。
  DeepSeek 使用独立的 `/v1/tools/search`，Bearer 鉴权，显式发送最终 `query`、
  `count`（内部仍固定五条）与 `need_content: false`，不调用模型或下载正文。
  允许域名转成各带完整查询的 `site:` / `OR` 分支，排除域名用 `-site:`，日期
  用 `after:` / `before:` 并进入每个分支，短语保留查询引号。日期沿用服务端
  before/after 语义，不在本地承诺日期或短语的严格匹配。包含生成操作符的最终
  查询最多 128 个 Unicode 字符，超限在请求前报错，不能截断查询或丢掉过滤；
  工具说明提示该限制及日期/短语需复核：真实样本出现 UTC 日期跨日前移、随机
  精确短语仍返回无关候选。响应取面向模型的 `summary`，不重复拼接短摘要或正文。
  返回 URL 继续按 HTTP(S)、精确 host/子域边界复核；非空候选全部被本地移除时
  写明候选被筛掉，与服务端空数组的 `No results found` 区分。结果信封或数组错型、
  缺失数组和畸形条目均为响应错误，不以默认空数组掩盖。
  `SearchHit.date` 保留 Tavily `published_date` / Brave `page_age` / DeepSeek `date`，输出标为
  服务端估计的发布或更新时间；缺失/null/空白不编造。provider JSON 响应用独立
  常量限 5 MiB（修复原先共用 fetch 20 MiB 常量却报 5 MB 的漂移），合成模型输出
  仍限 50k 字符；语言参数、条数调整、多查询、缓存和自动后端切换不在本批。
  `[web]` in the global `~/.kloop/config.toml` holds both halves —
  `search_provider` selects `tavily` (default), `brave`, or `deepseek`, and
  `api_key` carries the selected backend's key — this table is the
  only source: no environment variable is read, because every other credential
  kloop uses is already written in that one 0600 file, and a key that only an
  exported variable can carry works for whoever knows the variable's name and
  silently degrades for everyone else. Without a key the tool is simply not
  registered and web_fetch carries on — a kloop without web_search, not a
  machine configured wrong, so startup says nothing. What does warn is a
  `search_provider` nobody implements, an intent kloop cannot carry out; an
  `api_key` written empty is refused outright.

Both are read-only for concurrency; the permission gate treats them like any
external tool (ask by default, with ordinary durable grants scoped to the
current project and temporary grants scoped to the current WorkspaceId
session). Deliberately not ported from CC 2.1.220: WebFetch's mandatory
`prompt` plus secondary small-model processing, the 15-minute fetch cache,
turndown-style HTML→Markdown, and the preapproved-domain list. Exact Plan 55
evidence proves CC WebSearch success/empty/server-tool error through a hermetic
`ANTHROPIC_BASE_URL` side query, but leaves CC WebFetch transport, WebSearch
timeout/large/dynamic-concurrency/CCR branches, and true remote-agent execution
unknown rather than weakening kloop's safety policy to manufacture fixtures.

## Parallel sub-agents (Phase 2, twelfth slice)

The `run_agent` tool dispatches concurrently (cc shape): `is_concurrency_safe`
marks `run_agent` unconditionally safe, so consecutive run_agent calls in one response
run as parallel sub-agents inside the ordinary concurrent batch — under the same
`MAX_CONCURRENT_TOOL_CALLS` as every other tool, which is also cc's shape (its
`AgentTool` shares the one cap with `Read`). Results stay
paired to their `tool_use_id`s in request order; one sub-agent failing (bad
input, error, panic) becomes its own `is_error` tool_result without sinking
the batch. Sub-agents' own writes are still gated individually — hooks and
the shared permission gate see every inner call, and concurrent approval
prompts serialize (the TUI already queues; the plain REPL takes a mutex so
one prompt owns the terminal at a time).

每次 spawn 生成 `agent-` 加 11 位随机 Base58 的标签，作为带类型的会话内身份。
While live, the same canonical label is its Local
Agent Mailbox address; `main` is the root address. The address is ephemeral and
resolves only inside that session — it is not a remote endpoint, Agent Card, or
Task ID. Core's `Event` stream (plan 39) carries the display label end to end.
`run_agent.description` is optional display metadata: at most 200 Unicode
characters, nonblank, single-line, and control-character-free. It labels the
launch response and foreground/background lifecycle row but never replaces or
modifies the child prompt; omission falls back to the first-line prompt preview.
Invalid metadata fails before label allocation, worktree creation, registration,
or spawn. A configured `agent_type` remains a display decoration rather than an
instance identity.
**Sampling rounds are capped at a fixed 200 for every child** — `run_agent`, a
structured Workflow `agent()` (which may name a smaller cap alongside its
`schema`, never a larger one), and a `context: fork` skill. The number is not a
knob the model gets: asked to pick one it guessed 12 and 10 for an 11-file
review and ran out, while no cap at all once let a child run 158 rounds and
turned 70 provider requests into 342. Hitting the cap returns what the child
produced (plan 108), which is what makes a fixed bound safe. The recursion-depth
and background-concurrency limits stay separate. An `Item::ToolCall` names the
`agent` that made the call ("" = main agent), and an `Item::SubAgent` (started →
completed) brackets the sub-agent's life.
Presentation per frontend:

- **TUI**: one live row per sub-agent (`… agent-1 <task> — 3 tools · bash
  {...}`) that folds its tool calls into a counter plus a latest-call
  preview — parallel agents never interleave rows — and collapses to
  `✓ agent-1 <task> (3 tool uses)` when it ends. A row still Running when
  the turn dies (interrupt drops the task future) is patched to failed.
- **plain**: dim notes, `agent-1 · bash {...}` per call.
- **server**: a `sub_agent` item brackets the sub-agent (`item/started` →
  `item/completed`); its own `tool_call` items carry an `"agent"` field
  (main-agent calls omit it).

### Custom agent types

A `run_agent` call can target a named specialized agent via the `agent_type`
parameter. Types are defined in global `~/.kloop/config.toml`:

```toml
[agents.researcher]
description = "Read-only code searcher — locates things in the repo."
system = "You are a code search sub-agent. Use grep/glob, read files, report concisely."
model = "claude-haiku-4-5"      # optional; omitted inherits the parent's model
tools = ["grep", "glob", "read_file"]   # optional; omitted inherits the full set
```

Each field overrides the sub-agent's Config (cc's `.claude/agents`
semantics): `system` **replaces** the system prompt (not concatenated),
`model` swaps the model (the point of a cheap searcher), and `tools` is an
exact allowlist — the sub-agent's tool defs are filtered to it and a call to
anything outside is rejected at dispatch (`send_message`, and
`list_agents` always stay available as runtime infrastructure, so a restricted
agent can read back a truncated result and coordinate with live peers).
Only `description` is required; it is shown to the model in the run_agent tool's
description so it can pick a type, and an unknown `agent_type` is an
is_error result naming the available ones. Sub-agents still can't spawn
further sub-agents, and they share the parent's permission gate — the human's
last word doesn't loosen inside a sub-agent. `--mock` reads no config, so it
sees no types.

Sub-agent transcripts are persisted in their own `{parent}-agent-*.jsonl` files with a `subagent_of` back-pointer, synchronous and background dispatch share that audit path, and sub-agent hooks/tool events carry the agent label. `run_agent {"background": true}` plus `wait_for_activity`/`stop_agent` and the completion inbox are described below. Still deliberate: per-type effort/max-turn policy is not exposed; the fixed child cap is the only bound.

### Worktree isolation

kloop has two intentionally separate worktree lifecycles. Both use the shared
provenance-aware Git implementation in `crates/core/src/worktree.rs`, but they
do not share ownership, an active slot, or deletion rights:

- **Agent isolation**: `run_agent {"prompt":"...","isolation":"worktree"}` creates an
  agent-owned checkout from the current HEAD. A clean agent worktree is removed when
  the agent finishes; a worktree with uncommitted changes, commits, or an uncertain
  Git probe is retained and reported. A directory is build output only when the
  ignore rule that decides it names a directory (`target/`, `secrets/`,
  `tmp/`): a tree holding only those is removed and the discarded names are
  reported. Any such rule counts, because pattern text cannot tell a build cache
  from a hand-written directory. Directories matched only by a non-directory
  rule (`/*`, a bare `node_modules`) or by a directory rule whose last segment
  is made only of wildcards stay content, whether that rule covers every
  directory at its level (`/*/`, `?*/`, `packages/*/` — the whitelist shape) or
  only a class of them (`[!.]*/` skips dot directories, `[[:alpha:]]*/`
  digit-led ones). `*`, `?`, and bracket expressions are the wildcards, read as
  Git reads them; an escaped character is literal. Ignored *files*
  (`.env.local`, local configs) stay content too. Parallel agent worktree
  mutations are serialized per Git common directory.
- **Session worktrees**: at depth zero, and only when the current frontend
  enables the worktree surface, the model may create or enter a worktree and
  move the whole session into it. `kloop --worktree[=<name>]` is the separate
  CLI startup shortcut; its optional CLI value is not the model-tool schema.

The session tools use strict inputs:

```json
{"name": "feature/parser"}                        // enter_worktree
{"path": "/absolute/registered/worktree"}        // enter_worktree
{}                                                 // generated name
{"action": "keep"}                               // exit_worktree
{"action": "remove", "discard_changes": true}  // exit_worktree
```

`name` and `path` are optional but mutually exclusive. Explicit nulls, wrong
types, and unknown fields are rejected. Names are at most 64 characters and
may use `/`-separated ASCII letter/digit/dot/underscore/dash segments; `/` is
encoded as `+`. Managed trees live at `.kloop/worktrees/<encoded-name>` on
`kloop-worktree-<encoded-name>` — kloop's own namespace, not another agent's
(cc uses `.claude/worktrees` + `worktree-<slug>`). An existing `path` is resolved
against the session's effective cwd — never the process cwd, which differs in
server threads and after entering a worktree — then it must canonicalize to a
registered worktree with the same Git common directory. Entering by path grants
**External** custody only.

省略名称时生成 `wt-` 加 11 位随机 Base58；子 agent 隔离树使用其随机 agent ID。
明确指定的名称仍拒绝重名，Git 负责分支与目录的排他创建。共享 Git common
directory 的 `info/exclude` 更新使用 `.kloop-exclude.lock`，锁内重新读取，写入
排他创建的临时文件后原子替换，避免不同进程的读改写互相覆盖。替换沿用目标文件
已有的权限位：`info/exclude` 属于用户的仓库（通常 0644），不能因为 kloop 的
临时文件是 0600 就把它变成私有文件。

创建的删除守卫 `CreationGuard` 只在 `git worktree add` 返回成功后建立。add 失败或
完成前取消时，尚不能证明同名树/分支属于本次调用，因此不按名称强制回滚；这段期间
可能留下本次调用的部分资源。add 成功后的验证失败在锁内回滚，验证期间取消则把回滚
交给会话的 `cleanup_tasks`，通过验证后才解除守卫。

注册表是逐条容错的：`git worktree list` 中某个目录已被手工删除或所在卷未挂载时，
该条目在列表阶段跳过，不让整仓的 create/enter/exit/finish 一起失败；操作该目标
本身仍会在 canonicalize 或注册匹配处给出明确错误。第一条注册（仓库根）例外：它
不可解析就直接失败，不会把某个 linked worktree 提升成根。文件系统探测、`info/exclude`
的 flock 和 identity 的 Git 探测都在阻塞线程池执行，worktree 的异步路径不持异步锁
做阻塞 IO。

Nesting the trees under `.kloop/` costs one exemption, because `.kloop` is
otherwise a sensitive path component: a write there is privilege escalation and
a *read* is a hard, unapprovable deny. `.kloop` immediately followed by
`worktrees` is therefore treated as structural in `path_is_sensitive` and in the
two raw-command screens — and nowhere else. The exemption is skipped entirely
for any path or command carrying `..`, so `.kloop/worktrees/../sessions` cannot
walk out through it, and a `.kloop` nested *inside* a worktree stays sensitive.
cc pays the same price for the same tidiness (`isDangerousFilePathToAutoEdit`);
codex does not need to, because it only protects the top level of each
writable root rather than every path component. The sandbox needs no exemption:
its writable roots are a disjunction, so the worktree's own root grants the
write regardless of the repo root's read-only `.kloop`.

`exit_worktree` always requires an explicit action. `keep` restores the base cwd
and leaves the checkout and branch intact. `remove` may delete only the
Managed tree created by this session. By default it refuses tracked, staged,
untracked, or ignored *files* and commits after the recorded base. Only a
directory whose deciding ignore rule names a directory (`target/`, `secrets/`,
`tmp/`) is discarded as build output; directories matched by a non-directory
rule (`/*`, bare `node_modules`) or an all-wildcard directory rule (`/*/`,
`?*/`, `packages/*/`) stay content and block removal.
Discarded names are reported. `discard_changes:true` may override only those
successfully observed content changes. It never overrides
repository/path/registration/branch/base/owner provenance failures, and it
cannot delete an External, task-owned, or previous-session tree. A
refused/failed removal keeps the active handle and cwd so the operation can be
retried or kept safely.

Entering a session tree changes the complete effective workspace anchor:
Read/Write/Edit, Glob/Grep, Bash, permissions, sandbox writable roots, fresh
file-observation state, and the system prompt's `Working directory:` all follow
the new cwd. Main checkout and linked worktrees with the same `ProjectId` share
one live durable project policy; their `WorkspaceId` session-cache partitions do
not. An isolated worktree starts with an empty partition, and exiting restores
the still-live base partition. Successful enter and exit operations emit
`CwdChanged`, which keeps the TUI header/search root and server cwd projection
synchronized. A shared child agent inherits the active effective cwd; an
isolated task branches from that workspace's current HEAD into its own
task-owned tree.

There is no automatic merge, rebase, commit, push, or discard. Session shutdown
has no implicit remove intent, so an active session tree is retained even when
clean. Task-owned clean trees still use their separate automatic cleanup rule.
Use `git worktree list` to inspect retained trees and merge or remove them
explicitly.

## OS sandbox (Phase 2, thirteenth slice)

On macOS, bash commands run inside a seatbelt sandbox by default
(`crates/core/src/sandbox/`, executed via `/usr/bin/sandbox-exec` with a
deny-by-default SBPL profile — the shape cc and codex converged on):

- **Writes** are allow-listed: the current workspace-derived root + `/tmp` +
  `$TMPDIR` + the platform user cache directory (`~/Library/Caches` on macOS,
  else `$XDG_CACHE_HOME` or `~/.cache`) + configured explicit extras. The cache
  root is granted because compiling anything writes an object cache there
  (Go's `GOCACHE` defaults under it) and everything below it is rebuildable by
  definition; denying it does not contain a review, it turns every build into an
  approval prompt. Only the conventional location is granted — a toolchain
  pointed elsewhere by an environment variable is user configuration, and an
  explicit extra root covers it. Entering or creating a worktree
  **replaces** the derived root rather than appending to the old policy; tmp and
  cache roots and explicit extras survive, and the old main checkout remains
  writable only when the user explicitly listed it as an extra. Inside a
  writable root, `.git/hooks`, `.git/config`, `.git/commondir`,
  `.git/config.worktree` and `.kloop` stay read-only (they are
  privilege-escalation surfaces — hooks and git config run code, `commondir`
  swaps the whole config directory, and project `.kloop` contains agent
  instructions/state; the rest of `.git` stays writable so `git commit` works
  sandboxed). `.kloop` 是符号链接时，它的整条解析链也只读：每个符号链接条目（换个
  目标就改道）、第一个缺失分量（悬空链接——建成链接改道，建成目录写进内容下次会话
  就会加载）和最终落点，都按物理路径列入；链上已存在的普通目录作为它们的祖先，由
  下面的 rename/unlink 固定挡住替换。seatbelt 按物理落点匹配，只排除字面写法时，
  经链接就能写进 skills/commands 与托管 worktree 的 `.git` 指针；落点在另一个可写根
  里时，由“外层根带上内层根的只读子路径”那一步带过去。
  这些只读子路径在可写根内的祖先（关键是
  `<root>/.git`）同时被固定为不可 rename/unlink：否则先把 `.git` 改名，再往
  新名字下写 hooks，`require-not subpath .git/hooks` 就不再生效。权限门和沙箱
  共用同一个“最近存在的祖先 + 缺失后缀”解析函数：`..` 先经过符号链接再回退，
  断链或解析失败返回无可信落点，不能退到父目录；没有落点时 allow 规则不生成
  也不匹配，deny/ask 仍按原拼写和最近祖先的保守别名命中。
  `.git/modules/**` 与 `.git/worktrees/**` 的个数不固定、还可能在会话里新建，
  所以按 SBPL regex 匹配而不是建策略时枚举（SBPL 不支持给分组加 `*`，嵌套深度
  用 `.*` 表示）：子模块的 `config`、`config.worktree`、`commondir` 与 `hooks`
  子树，linked worktree 的 `commondir`、`gitdir`、`config.worktree` 都只读。
  这些是 **profile 级 deny**，不受“另一个可写根盖住这里”的影响（一个显式可写根
  落在 `.git/modules` 里也一样）。两组的分量不同。**linked worktree 的 admin
  目录是边界**：`.git/worktrees` 及其直接子项也不能新建、改名或删除——seatbelt
  按物理落点匹配、改名目录又不检查后代，否则把 admin 目录挪出去改完再挪回来，
  文件名的保护就落空。kloop 清理托管 worktree 时那次不带 `--force` 的
  `git worktree remove` 先核对 worktree 的 `.git` 指回 admin 目录（指针被换掉时
  git 拒绝删除，实测），再在 worktree 里跑 `status`、读 admin 目录的 `commondir`
  与 `config.worktree`（后者 `verify_provenance` 发现不了），所以对 kloop 自己
  要挡的只有 admin 目录。这条边界的前提是 `<root>/.git` 本身就是真正的 git 目录：
  `.git` 是符号链接或 `--separate-git-dir` 指到可写根里别处时，admin 目录不在
  `<root>/.git/worktrees` 下，这些规则落不到那里（见下）。用户在终端里对托管
  worktree 跑 git 时读的是它的 `.git` 指针，那个文件在只读的 `.kloop` 里
  （`.kloop` 是符号链接时连落点一起只读，见上）。**子模块的 gitdir 不是边界**：
  子模块工作目录的 `.git` 指针可写（见下），一个命令能把整个 gitdir 换成自带
  config 的目录；modules 下的规则只让
  “原地改 config/hooks”这种直白写法失败，所以不固定 modules 的目录项——固定了
  也只多出副作用（子模块里 rebase 收尾删不掉 `rebase-merge`），挡不住换条路。
  已有模块目录内的 index/objects 仍可写，所以在子模块里 `git add`、`git commit`、
  rebase 照常；`git submodule add/init`（写 `.git/config`）、`git worktree
  add/remove` 在沙箱里会走升级。
  `<root>/.git` 是文件时（linked worktree、`--separate-git-dir`）连文件本身也只读：
  它的 `gitdir:` 行一改，整份 git 目录就换了。
  保护**只认每个可写根自己的 `<root>/.git`**。`.git` 是符号链接、
  `--separate-git-dir` 指到工作区另一个目录、以及工作区里更深的仓库（clone 出来
  的、子模块工作目录的 `.git` 指针、旧式子模块）都不按 git 目录识别。这一点
  **挡不住**父仓库替它们执行代码：沙箱里可以 `git init` 一个子目录、改它的
  `.git/config`，再往（可写的）index 里加一条指向它的 gitlink，用户在终端里对
  父仓库跑 `git status` 就会进去执行它的 `core.fsmonitor`。要堵住只能连工作区里的
  `git init`/`clone` 一起拒，每次都走升级；按“尽量不打扰用户”取舍，不挡，也就
  不再给更深的 `.git` 指针或嵌套仓库的 modules 单独加规则——那只会让递归 clone、
  删除带子模块的检出走升级，换不来安全。kloop 自己触发的 git 读仍然安全（见下：
  `-c core.fsmonitor=false` 会随 `GIT_CONFIG_PARAMETERS` 传给子模块，外加只读
  profile）。
  `core.hooksPath` 指向工作区里被跟踪的目录（husky 的 `.husky/`）**不**保护：
  那些文件在 diff 里看得见，保护只会让每次 `npx husky` 走升级。
  kloop 自己的只读 git（开会话的 `git status`/`git log`、worktree 检查的
  `status`/`rev-list`/`check-ignore`、分支显示）走 `git::read_command`：固定加
  `--no-optional-locks`、`-c core.fsmonitor=false`、`-c log.showSignature=false`，
  能用 seatbelt 时整条放进只读 profile。这个 profile 沿用 Bash 沙箱对凭据目录
  （`.ssh` 等）与 kloop 私有状态的读拒绝：`status` 比较内容时会运行仓库属性选中的
  过滤器（clean/process），进程本身不能读凭据；写只开 `$TMPDIR`（字面与规范两种
  写法都放进去：它在 `/var` 下，seatbelt 按 `/private/var/…` 匹配）与仓库
  `lfs` 目录——Git LFS 这类 `required` 过滤器要建临时文件，全禁写会让 `status`
  失败、启动快照消失并中断 worktree 清理。外层已有沙箱（kloop 里的 kloop、执行器
  沙箱）时 seatbelt 不能嵌套，只保留硬化参数。没有 Seatbelt 的平台也仍会运行
  过滤器，但那里 Bash 本来就没有 OS 沙箱：模型命令已经拥有用户的全部权限，过滤器
  不额外提权。这只挡 kloop 自己触发的那一次，用户终端里的 git 仍靠上面的只读清单
  （及其写明的不覆盖范围）。
  The user-private
  `~/.kloop` state tree is a
  separate recursive deny-read/deny-write boundary. 当前 home 下 `.ssh`、`.aws`、`.gnupg`
  同样递归拒读与拒写；它们不享受 offload 的读取例外。
- **两个能绕过写限制的 fcntl 在每条 profile 里都显式拒绝**：`F_MAKECOMPRESSED`（80）与
  `F_TRANSFEREXTENTS`（110）通过只读描述符改动文件，`file-write*` 与 `file-ioctl` 都看不到它们；
  seatbelt 的 `(deny default)` 又不管 `system-fcntl`。所以 profile 里固定带
  `(deny system-fcntl (fcntl-command 80 110))`，文件本身可写时也一样。真实 seatbelt 实测：只读与
  工作区写两种策略下两个命令都返回 `EPERM`、夹具文件的内容与元数据不变，普通读与工作区写照常（plan 290）。
- **Reads** are full-disk apart from explicit credential/state denies; **network** is off unless configured — with one
  deliberate exception for the workspace-write policy: **loopback**. Its default admits `bind`,
  `listen` and `connect` on this machine, because that is where the project's
  own test servers listen (Go's `httptest` takes a loopback port for nearly
  every HTTP test, and refusing it drove one real session to escalate out of
  the sandbox and stay out for 15 commands). Two limits ride along, both
  measured rather than assumed. Seatbelt's network filter matches only on the
  host being `localhost`: the port it appears to match is never consulted, and
  on the *local* address it does not discriminate at all — so a sandboxed
  process can listen on **every interface**, not only loopback, and no rule can
  tell a test server's random port from a proxy's. So **what a denied network
  actually denies is the direct route off the machine**: on a host running a
  loopback proxy, a client that reads `HTTPS_PROXY` still gets out. kloop does
  not close that by editing the command's environment (plan 170 stripped the
  proxy variables; plan 173 stopped): a command has to behave the same run by
  hand as run here, and a boundary maintained by quietly removing the user's
  own configuration reads as a guarantee it cannot keep. Credentials are the
  one exception — see below — because those belong to this process, not to the
  command.
- **Plan 模式 Bash** 从有效工作区策略保留凭据和私有状态读保护，清空可写根和写拒绝清单。
  专用策略关闭回环和其他网络连接、文件写入（只保留 base 的 `/dev/null` 丢弃写）、设备控制，
  以及全部 Mach lookup／register（实测全禁下 `whoami`/`id` 仍正常返回，无需放行目录服务
  白名单；依赖 `cfprefsd` 的偏好读取不可用）。后代进程继承约束。是否可应用由缓存的 Seatbelt
  探针决定：已配置工作区策略但探针失败（包括嵌套在别的沙箱里）时直接拒绝 Plan Bash 并提示
  改用探索工具，不静默降级为无隔离执行。执行层按只读判决启动一次，沿用前台超时、取消和输出
  限制。沙箱拒绝时返回命令结果与 Plan 提示，普通非零退出不附提示。已记住的项目和会话写入、
  网络与脱沙箱授权只适用于常规执行。批准 `exit_plan_mode` 后恢复进入前的权限模式。
- **`/bin/ps` does not run inside the sandbox.** It is setuid root, and a
  sandboxed process may not exec a setuid binary, so `ps` fails with
  `operation not permitted` and goes to the full escalation, allowed once
  (`ps -axo …` has no stable prefix to remember); `pgrep` fails too (it asks a
  system service the profile does not reach). Plan 288 tried a profile
  exception, `(allow process-exec (literal "/bin/ps") (with no-sandbox))`, and
  reverted it: an exec rule names a binary, not a caller, so every descendant of
  a contained command — a build script an ordinary `cargo test` runs — could
  start `ps -E` uncontained and print other processes' environments without the
  gate ever seeing that `ps`. An approval-free process listing has to be one
  kloop launches itself, with arguments it has checked.
- **Sandboxed = fewer questions** (`trust_sandboxed`, default on): a bash call
  the sandbox will contain skips the asking layers of the permission gate when
  its parse tree and local facts are complete — including opaque control flow
  that the strict whitelist cannot authorize but can still analyze. A script
  whose parse failed, or that hit the node/wrapper limit, keeps the asking
  layers: bash still executes the lines it did parse, and missing facts must not
  be read as safety. Deny rules, safety checks (a visible
  `rm -rf` outside the temp directories still confirms) and explicit ask rules stay in force above it.
  The accepted trade-off: a contained command can still modify the workspace
  without a prompt — protected `.git` internals aside, git history is the
  recovery path. `trust_sandboxed = false` reverts to pure containment (approve
  first, then run sandboxed). `--permission-mode bypass` 跳过全部工具权限审批，
  包括复杂脚本和危险命令，bash 也不进 OS 沙箱（plan 285）：ssh、git over SSH、
  `security` 读 Keychain、DNS 与非 HTTP 网络照本机身份工作。此前 bypass 仍先在沙箱内跑、
  被拒后免审批脱沙箱重跑，留在沙箱里只剩运行时挡凭据读取：凭据读被拒从不升级，ssh 永远
  拿不到身份；系统服务连接（Keychain 的 `com.apple.SecurityServer`）被拒不在拒绝分类里，
  命令带着误导性的输出失败；能升级的也要跑两遍。依赖字面正文例外的调用
  （`Protection::Required`）仍只在沙箱内跑，任何模式都不能升级移除它。deny 与敏感读写
  硬拦截仍优先；用户选择该模式即接受代价：用变量绕开拼写的凭据读取不再有运行时兜底。

On platforms without an OS shell sandbox, worktree separation still anchors
ordinary relative paths and parallel edits, but it cannot contain a model that
deliberately writes the old checkout by absolute path. Windows process Job
Objects contain process lifetime, not filesystem access.

When a sandboxed command fails — including a zero exit that may hide the
failure: bash reports only the last command's status, so `make test 2>&1 | tail
-20` or `make install; echo done` exits 0 even when the part that did the work
was denied; the zero counts when the command that sets the status is read-only
and something else had an effect or a redirect writes, and that command is not
simply the last one the analysis lists, since a `-c` wrapper's script is listed
before the wrapper, one level deeper, and the wrapper's status is its script's —
kloop asks what the sandbox refused, and **the system log is the witness**
(plan 283 stage 2a). Every deny rule in the profile carries a per-call marker
(`(with message "kloop-deny-…")`), and a `log stream` filtered on it runs
alongside the command (ready in about 6 ms; the command starts only once it
is), so the kernel's records — `file-write-create <path>`,
`network-outbound …`, `file-read-data <path>` — are processed for this call
alone, concurrent calls notwithstanding. The events are not persisted (`log
show` finds none, `--info --debug` included), so they can only be caught live.
收集任务逐行解析，忽略进程启动的噪声（`sysctl-read`、日志服务的 `mach-lookup`、
对 `/dev/dtracehelper` 和 `/dev/tty` 的写入）。`/dev` 以外的写入按操作和路径去重，
保留首次出现顺序，归为 `file write`。网络和受保护路径的读取只保留首条证据，
依次排在写入之后。受保护的读取不提供升级。收到第 257 条不同的写入拒绝时结束收集，
提示证据超限并保留首条写入证据。
A failure the log shows nothing relevant for was not the
sandbox's doing, whatever its output says (a test named `sandbox_…`, a failed
`echo ===`). A masked zero is the other way round: a run can be refused on
purpose and still succeed (a test that expects `PermissionError` and catches
it), so the log alone never says the work failed — only output showing the
OS's own refusal text does, and the log then says precisely what was refused. Two things the log does not show are read off the output: a nested
`sandbox-exec` (`sandbox_apply: Operation not permitted`, a built-in refusal the
marker does not reach — `nested sandbox`) and the OS's own refusal text. The
latter is not a fallback for dropped events but the only evidence for
refusals the log never tags: in plan 283's week of records every
`unclassified` denial came from it — a setuid `ps`, a Rust
`Operation not permitted (os error 1)`, an `Os { … message: "Operation not
permitted" }`. That text counts only where an error puts it (plan 283 section
13, candidate 4): the whole line, or right after `:`, a quote, `]` or `(`, and
followed by the line end, `:`, a quote, `,`, `;`, `)` or ` (`. A file's content
quoting the phrase — a `grep` hit on a comment, a backticked doc — is not this
run's failure. Without a watch — another platform, a `log`
that does not answer within 500 ms, a background command — the output is all
there is: the keyword classifier ported from codex (plus DNS-failure shapes when
the network is denied) for a failure, and for a masked zero only strong
evidence, the OS's own refusal text (EPERM, EACCES, EROFS) or a resolver's own
failure text (`could not resolve host`, `nodename nor servname`, `getaddrinfo
ENOTFOUND`, Go's `no such host`…), never a bare name such as `sandbox` or
`getaddrinfo` that a passing test run prints in its own test names. Either way
**kloop decides whether it leaves the sandbox; the model
cannot** (plan 283). The bash tool has no `disable_sandbox` parameter any more —
a call still carrying it fails as an unknown field, and dispatch checks bash
input before the gate so nobody is asked about a call that could never run —
and there is no `[sandbox] escalate` switch. The parameter was the model's own
way out, and project instructions written for an outer executor ("run tests
outside the sandbox") pushed it onto every `cargo test`; measured, it was 67 of
108 replayed questions.

- **Widening** (plan 283 stage 2b): a refused network or a refused write
  outside the writable roots is answered by widening the sandbox by exactly that
  and re-running inside it — see **Capabilities** below. Only what cannot be
  widened goes on to the escalation.
- **Escalation** (codex's retry-on-denial): 沙箱拒绝后，在同一次工具调用内决定是否
  脱沙箱重跑。非 bypass 模式下先查已有升级授权，再询问用户；用户拒绝则保留失败并告诉
  模型不要重试；`--permission-mode bypass` 自动放行（plan 285 起 bypass 的普通调用不进沙箱，
  走到这里的只剩会话中途切进 bypass 的调用）。升级结果携带实际放行来源；前缀区分
  用户批准、bypass 自动放行与已有升级授权，同时保留拒绝类型和证据。无人被询问时不写成
  “用户批准后重跑”。
- **Nobody to ask** (headless, tests): neither is offered; the failure stands, and the result ends
  with a hint that names the boundary and points the model at the user — take a
  different approach, or say what access the command needs — never at a retry.
  A background command has no escalation loop, so its hint says to run the
  command in the foreground, where kloop asks.

The tool description says the same from the other side: the model cannot turn
the sandbox off, and a sandbox-looking failure that carries no such note was not
recognized as a denial — report it to the user rather than work around it.

The escalation ask says **what** was refused — `file write`, `network`,
`nested sandbox` or `unclassified` — plus the kernel's record of it (the
failure line when there was no log to watch). A blocked socket and a
blocked write both read as `operation not permitted` on macOS and are answered
with completely different knobs, so the class is the actionable half; the same
line is carried into the escalated result, which is otherwise the only record of
why containment was removed.

**Capabilities** (plan 283 stage 2b). The sandbox refuses only a few things,
and two of them can be granted without lifting the rest: the network, and
writes to a directory. Asking about those, not about "running without the
sandbox", is what makes a yes reusable: the consent is to a capability, so the
next command that needs it is covered whatever its text.

- **Network**: once, for every bash command this workspace session (the
  session-cache key `sandbox_network:*`), or for this project by program —
  `sandbox_network(curl)`, one rule per program with an effect, known wrappers
  stripped; a command is covered when every such program is. The program, not
  a two-word prefix: reaching the network is what `curl` or `dig` is for, and
  the second word is an option or a host. An opaque script names no programs
  and gets the session scope only. Writes stay limited — the sandbox stays on.
- **Write**: the parent directories of the refused paths the system log
  reported, once or for this project — `sandbox_write(<dir>)`, a writable root
  added to every contained bash call in the project. A refused path inside a
  known package cache offers the cache's root instead (plan 287), because those
  caches split by package and a parent covers one package only: the Go module
  cache (`$GOMODCACHE`, else `$GOPATH`'s first entry or `~/go`, plus
  `pkg/mod`), Go telemetry under the user config directory, npm
  (`$npm_config_cache` or `~/.npm`), cargo's `registry` and `git` under
  `$CARGO_HOME` or `~/.cargo`, `~/.m2/repository`, and `caches` under
  `$GRADLE_USER_HOME` or `~/.gradle`. The variables are kloop's own (bash
  inherits them), only absolute values count, and a root that fails the checks
  below falls back to the parent. 目录授权必须覆盖同一次运行中全部写入拒绝。
  日志证据超限时，沿用无法提议目录的脱沙箱审批流程。
  The command also goes to full escalation if any
  refused path or its parent — as spelled or at its resolved entry — is
  already decided by the policy, a refusal lacks a path, a logged
  `file-write-unlink` targets a guarded entry (spelled or resolved), or
  the parent would be unsafe to grant. The log keeps the operation for
  each write, so other operations on a guarded entry can still get a
  directory offer. A parent that is merely unnameable (glob
  characters in its name, so no rule can spell it) still lifts to a covering
  cache root. The offer shows the resolved directory and stores that same
  path in `sandbox_write(<dir>)`. Each use checks that the path still resolves
  verbatim to itself, and the profile gets that exact path; a directory that
  has since become a symlink stops granting anything until a fresh approval.
  A rule spelled non-canonically (a trailing slash, `.`, `..` or `//`) can
  never resolve to itself, so it is a parse error, not a rule kept and
  ignored — like any invalid rule it disables the project's durable approvals
  for the session until it is removed (no compatibility, 2026-11-20). Caches are not made
  writable by default: a sandboxed run could then plant code in an unpacked
  module that a later uncontained build executes. Only a plain directory is
  offered, judged both as spelled and as resolved. It must be absolute and
  below the filesystem root. Home and directories containing it are excluded.
  Home is also compared both ways, since the log reports real paths and `$HOME` may lead through a
  symlink. The rule permits no glob characters,
  nothing the permission layer treats as sensitive (`.git`, `.kloop`,
  credential directories), and not one the policy already decides (inside a
  writable root, where the refusal came from a protected subpath, or inside a
  denied path). The added root gets the usual protected subpaths, and every
  write deny still wins over it. Write allows are a union across roots, so a
  root containing another — a granted parent of the workspace, or a configured
  extra root above it — also carries the inner root's protected subpaths
  (`.git/hooks`, `.git/config`, `.kloop`) and their rename guards; without that
  the inner protections would be writable through the outer root. No session scope: a directory is about the
  project, and nothing is gained by asking again next session.

The gate puts remembered capabilities into the `Verdict` (`grants`), and the
executor widens the contained policy by them before the run, so a covered
command is neither asked nor re-run. The question itself checks again: a
consent given since the verdict — another sub-agent's session-wide network, a
project rule just written — answers it without asking. After a consent the command re-runs inside
the widened sandbox (`[Re-ran inside the sandbox with network access after user
approval; it had been denied (network): …]`); if that run is refused the other
capability, it is asked again, at most three widenings per call, after which a
refusal goes to the escalation. A declined or stopped widening keeps the
refusal and says the sandbox was not widened. Bypass widens without asking (since plan 285
an ordinary bypass call never runs contained in the first place).
Nested sandboxes, unclassified refusals, writes that cannot be offered and
anything left after the widenings still go to the full escalation below.

Escalation consent offers exactly two answers (plan 283): **once**, or **for this
project** — a `sandbox_escalate(<prefix> *)` rule at the granularity bash
approvals use, a two-word command prefix. There is no session scope: asking
again every session adds a question and no safety, and the session-wide
wildcard it used to offer was bypass by another name. There is no exact-text
memory either: the key was the whole command, which carries this run's own test
filter and `| tail -20`, so it never matched again. 可解析但两词前缀不描述命令本身的
调用（`timeout 600 cargo test`、`git -C ../lib status`）和带未知效果的包装器（`xargs -I`、
`time -o`，含嵌套形式）只能允许一次；前者仍能被已有的精确升级规则认领，不写新的。
普通沙箱内批准是另一种同意。固定文件输出还必须逐个匹配 `sandbox_escalate_write(<glob>)`。升级与普通
审批一样只记有效果的段：只读段（含 `cd`、`| tail -20`、`| grep`）既不进键也不参与匹配
（plan 283）——沙箱限制的是写和网络，敏感读取由解析结果硬拦截，`cd` 本身没有效果、
相对写入目标另行解析。于是 `cd <dir> && make check 2>&1 | tail -80` 由
`sandbox_escalate(make check *)` 覆盖，询问提议的也是这条，不再退成逐字记忆或写下
`sandbox_escalate(cd <dir> *)`；只剩写入的命令（`echo x > /elsewhere/f`）由写入规则单独
覆盖。以“不论参数都只读”的命令（`cd`、`echo`、`cat`……）开头的 `sandbox_escalate` 规则因此永远命不中，
解析时直接判非法；早先写下的这类规则会让整份项目权限文件判为无效，本会话的项目授权停用并提示，删掉即可
（2026-11-20 用户定：不考虑兼容，不保留读取旧规则的代码）。只读与否看参数的命令（`sed -n`、`find`）不在此列。普通 `bash_write` 与升级写入规则不能互相替代。`p` 的持久化失败仍放行这一次，并和普通权限门一样报告规则没有保存。
A remembered **per-command** rule is consulted **before** the sandboxed attempt,
not after it fails: the command runs uncontained from the start and the result
says so (`[Ran without the sandbox: a remembered sandbox_escalate rule …]`).
The gate makes that decision once, in its `Verdict`; execution reads `Escalated`
and skips the sandbox, so it cannot disagree with the layer that auto-allowed
the call.
Consulting it only at the denial would save the question but still pay for the
contained run — which is the expensive half, the one that compiles the test
binary and binds the port before finding out it may not. It is deliberately not
a `bash(...)` rule: *may run* and *may run uncontained* are different
permissions, so neither form matches the other's check.

Opaque scripts (an assignment, a substitution) cannot be keyed on at all, so
leaving the sandbox for one is allowed once at a time. They used to get a
session-wide wildcard — every escalation for the rest of the session — for a
review's probe scripts, whose real need was the network; that is now a
capability the session can grant (above), which keeps the writes contained. The
prompt says what a yes means: the command runs with full access to the user's
files and network, including any code it builds or executes. A parseable
command whose memory cannot be expressed safely — a write whose parent scope is
`/`, glob characters, an unwritable rule token — likewise offers only `Once`.
Without the per-command rule, a test suite that binds a local port re-asked on
every run — one measured review spent 20 minutes of its 63 on escalation
round-trips, against 1 minute for the same review without them.

字面正文例外使用独立的执行上下文，不能用 `trust_sandboxed` 或免审批 bool 代替实际保护。
关闭自动放行但保留沙箱时仍可通过敏感门，随后按 opaque 规则审批。保护要求由权限门在
产出 `Verdict` 时算一次；前景、背景和直接前景执行器（包括 scheduler）只读
`Protection::Required`，在第一次不带沙箱的启动前拒绝，拒绝后的分支只提示保护要求、
不提供升级。已有逐命令升级记忆若会把这条调用带出沙箱，门在判定 `Escalated` 时就直接
硬拒绝（这类正文都是 heredoc，解析为 opaque，没有任何升级记忆能记住它，所以这一支是
防御）；保护要求由拒绝后的分支优先处理。沙箱失败也不询问或自动
脱沙箱重跑。无策略、平台不支持或缺少必要读写拒绝均保持拒绝，旧升级同意不能覆盖该要求。未依赖这次正文例外的调用保持
现有升级行为。

Otherwise escalation is per call — the next command is sandboxed again —
and the command already cleared the permission gate (deny rules and safety
checks sit above the sandbox), so escalation asks only about removing
containment.

```toml
[sandbox]
enabled = true            # default; false turns the sandbox off
allow_network = false     # default; true appends the network allow rules
writable_roots = []       # extra writable directories
trust_sandboxed = true    # default; false = ask first, then run sandboxed
```

`enabled = false` is the whole off switch; no environment variable overrides
it. Linux currently has no OS filesystem/network sandbox and runs Bash without
that containment, while the permission gate and Unix process-group ownership
remain active. Native Windows also has no restricted-token/AppContainer
filesystem/network sandbox, but every model-controlled Bash or PowerShell
process is still assigned to a mandatory Job Object before user code runs;
`[sandbox]` never disables process-tree ownership. A missing
`sandbox-run_program` on macOS warns and falls back to the permission gate plus
process group. Sandboxed processes see `KLOOP_SANDBOX=seatbelt` (and
`KLOOP_SANDBOX_NETWORK_DISABLED=1`) as detection hints. kloop's own tests use it:
seatbelt cannot nest (an outer profile with any restriction makes the inner
`sandbox_apply` fail), so every test that really runs `sandbox-exec` skips itself
inside kloop's sandbox and everything else runs there as usual. That is
kloop-core's real-seatbelt tests and the PTY scenario whose child kloop runs a
real Bash call; the integration tests carry their own copy of the check, since
kloop-core's helper is test-only and out of their reach. A full run must not
skip them: `make test`/`make check` first try to nest `sandbox-exec` and fail at
once with the real denial line if they cannot — which is what the escalation
classifier needs to see — and set `KLOOP_REQUIRE_SEATBELT_TESTS=1`, which turns
the skip off (plan 283). An empty value, `0` or `false` counts as unset, since
that is how people and models read `=0`. `--mock` never
sandboxes.

## Root-owned session todo list (Plans 71–74, 187, 188, 190)

The todo list is a **session-scoped flat list of work owned by the root/main
Agent**. Only depth 0 receives or may execute its one native snake_case tool:

- `todo_write {todos: [{subject, status}, …]}` **replaces the whole list** and
  returns the list that is now live. An empty array clears it. Statuses are
  `pending | in_progress | completed` and may move in any direction. There is
  no other todo tool: no read, no per-row patch, no delete, and no ID.

**Plan 188 collapsed five CRUD tools into this one, and gave it back the name
plan 71 retired.** Plan 71 replaced the old ID-free `todo_write` checklist
precisely because a checklist "cannot carry stable IDs, owner or a dependency
graph" — and today none of the three exists: owner left with plan 73, the
dependency graph with plan 187, and **a stable ID was only ever the address
those two needed**. Whole-table overwrite addresses nothing, so what plan 71
rejected was an inability to carry three things that have since been deleted
for their own reasons.

Reviving the name was a second decision, taken after the tool briefly shipped
as `task_write`. `task` is **overloaded in kloop** — `BackgroundTask`,
`ScheduledTask`, and this list — and the overload is paid on every call: the
tool description has to spend characters on "it starts nothing, assigns
nothing", and this section had to spend a sentence separating list state from
execution lifecycle. `todo` names exactly one thing. The old and new tools are
not the same tool (old: `{content, activeForm, status}`, every depth, one list
per agent; new: `{subject, status}`, depth-0 only, one list per session), so a
resumed transcript's old call fails on its field names rather than being
silently reinterpreted.

The argument for one call is consistency, not brevity. Plan 74's live
acceptance showed both provider paths driving the five tools correctly, so the
model **can** use CRUD; what CRUD asks is that it stay correct *across rounds* —
remember the IDs, remember which row is `in_progress`, emit `task_update` at the
right moment — while nothing tells it what the list currently looks like
(`TodoUpdated` reaches the TUI, never the context; the round-boundary reminder
below is a backstop measured in rounds, not a per-round mirror). A whole-table
write makes consistency a property of one output: everything that is wrong is
visible while it is being written. It also costs one call instead of N creates
plus 2N updates, and one definition (241 characters) instead of five (1597)
resent on every request.

**`description` went with the CRUD set.** Re-sending the whole list every round
cannot carry an 8 KiB field per row, and once subject is the only text,
`task_get` — which existed solely because `task_list` omitted descriptions —
had nothing left to return. A task is one line and a status; detailed
instructions belong in the message or a plan file, not in a panel row. Subject
stays capped at 200 single-line characters, and the list at 256 rows.

Validation is whole-list and happens before anything is stored: an over-long
list, an empty/multi-line/over-long subject, an unknown status, or **any field
other than `subject` and `status`** is a strict rejection that leaves the
previous list byte-identical. That covers every field Claude Code's task record
carries and a kloop row does not (`owner`, `id`, `description`, dependencies)
without naming any of them: the row schema is closed, so there is no list to
keep up to date. **A write whose content
equals the current list advances no revision and publishes no snapshot**, so a
model that restates the same list every round never flickers the panel.

Plan 187 had already deleted `blocked_by`/`blocks` outright. Plan 71 built the
graph as a multi-agent coordination mechanism: children claimed tasks and a
dependent was gated until its blockers completed. Plan 72 made the graph
depth-0 root-owned and took that world away; what survived was cycle detection
defending the graph against itself and a blocker gate stopping its only writer
from moving on. This is the same judgement plan 73 applied to `owner` — a
constraint that cannot form a runtime invariant is description text the model
pays for on every call.

The registry is an `Arc<TodoRegistry>` on `Config`. Child Configs retain the Arc
as an internal session service, but their depth>0 catalogs omit the tool and the
dispatcher rejects stale or forged calls before allowlists, hooks, permissions,
or the registry. Foreground children return through their `run_agent` tool
result; background children return through `SubAgentResult` in the parent Inbox.
Neither path automatically changes the list: root decides when to rewrite it.
There is no per-child todo list, assignment/owner field, Team claim, or
list-to-execution binding. **Nothing reserves the five retired `task_*` names**,
and nothing maps them to `todo_write`: a name kloop no longer offers is not
kloop's to hold, so an MCP server may serve `task_create` and it is that
server's tool. Only the live catalog and the `structured_output` protocol name
are reserved. A call to a name the catalog does not carry gets one answer,
`unknown tool: <name>` — the same answer whether the name was retired or never
existed.

Independent CLI sessions/native server threads, a resumed process, a `/clear`
and a TUI rewind all get fresh empty registries; the list is not written to
rollout or reconstructed from history. (Per-thread isolation
is no longer observable from the tool surface — a whole-table write returns the
table the caller just sent either way — so the core registry test is what pins
it.) Every panel-visible mutation publishes a revisioned canonical full
snapshot, and the TUI accepts only a newer revision — except across a session
switch, where the new registry's revisions start over and its snapshot replaces
the old list outright. Task rows, activity,
the composer's canonical visual rows, and overflow commit all consume the same
viewport-height budget; no independently counted string-line total can make live
chrome freeze into scrollback.

**The model is handed its own list back when the list stands still (plan
190).** Nothing else tells it: `TodoUpdated` is a TUI event, there is no read
tool, and the only view the model has is its own `todo_write` arguments, which
a few rounds of tool output push out of reach. At every depth-0 round boundary
the registry is asked for a reminder; when one is due it is appended to history
as a user message wrapping a `<system-reminder>` block, and that block is a
direct projection of the snapshot — one renderer, so the panel, the tool result
and the reminder cannot disagree about what the list says.

**提醒的位置决定前缀是否稳定。** 提醒追加在历史末尾，不进入会话稳定的首条
合成 user 消息（项目指示、skills、延迟工具目录）；改写后者会使其后的历史前缀失配，
它之前的 system/tools 仍可能命中。不能把大增量造成的命中率分母变化写成缓存失效，
plan 120 第六、七节已经纠正早期解释。round 边界保证请求期间不做部分写入，
不插进同一轮的 `tool_result` 块中。Mock 端到端回归逐轮检查旧 messages 的序列化
字节仍是下次请求的前缀，并检查 system/tools/cache key 不变；它证明请求形状，
不保证真实网关的缓存行为。Plan 190 分别记录多模型真实使用观察、同任务新旧对照
和固定轨迹的真实 usage；输入前缀稳定也不等于模型一定会建表或及时更新。

Due means the list has stood still for 8 boundaries **and** this revision has
not been announced yet — one rule, no second clock. A write resets the count,
so a model that keeps its list current is never reminded; restating the same
list does not reset it, because that advances no revision and nothing actually
moved. A `/clear` is a new registry, so the throttle starts over with it.
Depth > 0 is skipped outright: a sub-agent has no
`todo_write` and no list, so a reminder there is pure noise, and its boundaries
do not advance the root's count either.

**What it says depends on whether anything in the list is still open.** Rows
the model can still act on are handed back as they stand. A list with none —
empty, or finished to the last row — is the same situation as having written
none at all, so it gets a notice saying so instead of a projection nobody can
act on. **That notice never suggests clearing the finished list**: clearing
costs a round and buys nothing, because the panel has already left the composer
when the turn ended and the list reaches the context through this reminder and
nowhere else. A write replaces the whole list, so the only call worth making
there is the new list itself — and that one is the call the base prompt says is
worth a round of its own. Folding the empty list into the same branch also
retires its separate once-per-conversation clock: an empty list leaves revision
0 only through a write (which fills it) — a new conversation is a new
registry — so once per revision already means once per conversation for it.

Eight is chosen to be a backstop rather than a metronome, and it is the one
number here with no derivation. cc's equivalent nag waits ten assistant turns
since the tool was last *called* and may repeat on the same list; kloop counts
rounds since the list last *changed* — the stricter of the two, since a
restatement is not a change — waits eight of them, and never repeats on the
same revision. The bound that matters is not the interval but the once: over a
long session cc's shape can deliver several reminders about one unchanged list,
and this one delivers exactly one.

The reminder is the second half of an answer whose first half is free. Plan 190
started from a session where the model listed six candidate steps in prose and
recorded none of them, and the base prompt was part of the reason: it said to
send list updates in the same round as the work they describe and never as a
round of their own, which at the moment a plan takes shape forbids the one call
that should happen — there is no work yet to carry it. The prompt now separates
the two: **writing the list down when the plan is clear is worth a round of its
own**, and only the updates after it ride along with the work. That half is
session-stable and costs no cache; the reminder exists for the rounds after it,
where the model has the list but has stopped looking at it.

`todo_write` uses the ordinary `tool_call` lifecycle. A successful list-changing
write additionally emits internal `TodoUpdated`; only the TUI projects it
as a read-only live list immediately above the composer. `Ctrl+T` toggles that
projection without mutating the registry. When a turn ends the panel
**retires**: it leaves the composer and takes its `Ctrl+T` hint with it, while
the snapshot, its revision fence, the registry records and the `Ctrl+T`
preference all survive — the next accepted snapshot brings it back with no
keypress. Retirement is unconditional (plan 114): the panel tracks a turn in
flight, not a standing checklist, and an unfinished list is the common case — a
model that has delivered its answer rarely goes back to tick its own boxes, and
a checklist pinned above an idle composer reads as work still running. Plain
mode prints no checklist, and server/headless add no Task notification, native
item, or public wire. The permission gate auto-allows this session-memory
operation (including in plan mode); the write is serial. Program/Workflow
JavaScript and real child Agents cannot call it.

## Steering — mid-turn injection (Phase 2, fifteenth slice)

Type a message while a turn is running and it **steers** instead of being
dropped: it queues, and is delivered to the model as a user message at the
next round boundary — never spliced into an in-flight request. It does not
interrupt the current tools (Ctrl+C stays the hard stop). This is a general
**step-boundary injection queue** (`Config.inbox`, a signalling `Inbox` of
typed `InboxItem`s); its producers are user steering, Local Agent Mailbox
messages and delivery failures, background sub-agent/program/workflow results,
scheduled prompts, and background-shell terminal pointers, each with its own
framing.

The mechanism is a straight drain of `Config.inbox` plus its typed Local Agent
Mailbox at round boundaries in the agent loop (`core/src/agent.rs`): at the
**top of each round** (delivering steers and peer messages that arrived during
the previous round before the next sampling; the steering drain runs after
predictive compaction), and again in an **end guard** — when the model returns
no tool calls, a late ordinary Inbox item keeps the turn going instead of
ending it. The guard decides without draining: the item stays queued for the
next round's drain, so an interruption after the guard but before that sampling
leaves a non-empty inbox for the idle delivery turn rather than a message in
history that no request carried. The predictive check adds `Inbox`'s estimate of
the queued items to its trigger calculation. The estimate includes text, images,
and a bounded preview for offloaded machine results.
After predictive compaction returns, the turn checks cancellation once more
before draining: the summary tail restores dropped files and can finish
`Applied` even when Esc shortened it, and the main request has still not gone
out at that point. Peer-message pending state is checked by
the same final gate but claimed only at the next round top, so one provider
sampling sees at most one bounded FIFO batch (8 messages / 32 KiB) and no message
is inserted into an in-flight request. Each injected item has producer-specific
framing: user steering says the user interjected; a Local Agent message carries
its `message-N`, sender, summary, and bounded body while explicitly identifying
itself as intermediate peer communication rather than a user instruction or
completion. It is recorded to history (and rollout) as a normal user message, so
it survives compaction and replays on resume; because it is recorded right after
the round's `tool_result` blocks (a separate user message), it never interleaves
tool results with regular text — the ordering constraint both cc and codex call
out.

Each **sub-agent gets its own fresh queue** (the `run_agent` tool resets it on the
cloned Config), so a running sub-agent never drains the parent's steering. TUI
enqueues on Enter-while-running together with the images its `[Image #N]`
placeholders name — `InboxItem::Steer { text, images }` becomes the framed text
followed by the images, the same shape as an ordinary turn's user message (plan
242). The text waits in the live queued area above the composer. The TUI opts
into staging the steers in each inbox batch. The drain records the other items
before sampling and places them ahead of the staged steers. Both groups retain
their internal queue order. The steers ride the request and join history on
the first model output or successful terminal event. Core then emits
`Event::SteerDelivered { text }` in queue order before projecting that output.
Esc before this point rolls back the staged steers and returns them to the head
of the inbox, ahead of input that arrived during sampling. An idle delivery turn
can then pick them up with the same images and order. Request failures retain
the steers in history for error recovery, including reactive
compaction. The TUI moves each confirmed entry into a User cell, matching the
model's order and the resumed transcript. A session switch discards any
queue left from the old session and appends a System line naming the messages
that were not sent. Typing during `/clear` can add to that queue (the command
never drains the inbox); typing during a summarizing rewind stays in the
composer, because `submit_draft` refuses to submit while `rewinding`. Server
mode enqueues via `turn/steer {thread_id, input}`
(while a turn runs it folds in at the next round boundary; while idle the thread
worker's inbox-activity branch allocates a delivery turn), carrying image parts
the same way; its `record_input` already places the steer, so the delivery event
has no server or headless projection.

**The steer window (plan 198).** A steer that arrives just as a turn is ending
has a gap to fall into: after the turn's last drain (the end guard above) and
before the server clears the running turn id, a steer used to be acknowledged
as `{turn_id: N}` and then consumed by delivery turn N+1 — the answer was a lie,
and a client amending turn N got a new turn opening with its amendment. The
fix is a **steer window** kept inside the `Inbox`, under the same lock as the
queue: the server opens it with its turn id when a turn (or delivery turn)
starts. The end guard checks the queue with `keeps_turn_going` and closes the
window in the same critical section if the queue is empty. A nonempty queue
keeps the turn going and the window open. The server also closes it
at `turn/interrupt` and at every turn end, for the endings that never reach the
guard. The guard checks "a local agent may not finish yet" first, so it never
closes the window and then keeps the turn going. `turn/steer` pushes through
`push_steer`, which reads the window in the same critical section: the returned
`turn_id` is the window's (null when closed), so it is never a turn that has
stopped looking. With `expected_turn_id`, the steer is enqueued only if that
turn's window is open; otherwise nothing is enqueued and the error carries
`data.kind` `no_active_turn` (idle, or past the last drain) or `turn_mismatch`
(with `active_turn_id`). Whether to re-send as a plain steer is the client's
call; the server never retries. Without `expected_turn_id` the behavior is
unchanged. The TUI and plain frontends never open a window — the Enter-while-
running steer is not conditional — so the guard's close is a no-op for them,
and a sub-agent's fresh inbox never has one. The plain REPL cannot accept a
second stdin line while a turn owns the foreground, so it still has no
mid-turn steering input; its idle loop does select inbox activity for background
result/scheduler delivery. All three share the same boundary-safe drain path.
This is the cc/codex convergence: steering is enqueue-not-interrupt, delivered
only between steps (see `refs/README.md`).

## Session driver (plan 269)

One object owns the state a turn mutates: `core/src/driver.rs`'s
`SessionDriver` holds the `Config`, the `History`, the session provider state,
and the `--image` blocks that ride the first user turn. A front-end hands it one
`Input` and projects the returned `Report`:

- `Message { text, images }` — the user's text, staged and never recorded up
  front;
- `Command { line }` — a `/…` line. The command may answer, ask for a new
  session, change the route, or expand a skill into a turn whose prompt is
  staged exactly like a message;
- `Wake` — a delivery turn with no new text; the inbox items are its input.

`TurnReport` carries the outcome and, when an interrupt before the model
produced anything took the whole turn back, the input itself. For an expanded
skill turn that input is the command line the user typed, not the prompt the
skill expanded to: retrying `/name args` must run the skill again, and a body
that happens to start with `/` would otherwise run a different command.
`CommandReport` carries the output, `quit`, `new_session`, `route_changed`, the
picker stage and an expanded turn. Cancelling a skill expansion reports `Aborted`
with the original command even when the embedded command exits with an error.
Its `entered_loop` flag stays false, so the pending inbox work still gets
re-announced. `--image` blocks that rode the turn are re-armed
on the driver, so whichever input comes next carries them (a command has no
composer text they could ride). The TUI gives any new text or paste priority over
the returned command. In a composer that contains only images, it restores the
command text and preserves the image numbers and pending reads. The driver owns the `/clear` swap
(`start_fresh_session`), rewind, the two idle provider transactions
(`switch_provider`, `provider_command`), the idle-inbox debt
(`reannounce_if_owed`), and the end-of-session sequence (`shutdown_session`).
Every fallible step is computed before the state it belongs to is replaced, so a
failed `/clear` leaves the old session intact. Rewind builds the branch History
and provider state before retiring the old session. After the old background
work stops, any queued approval records flush to the old session's rollout.

The front-end keeps its event loop, its cancellation token, and the shape of its
turn bracket: the TUI's `TurnEnded`, the server's `turn/started` and
`turn/completed` notifications, headless's NDJSON lines. Those are wire
contracts, not session state. The server still preflights an idle provider
switch against `ThreadHandle.provider_state` before the worker sees the request;
the handle and the driver share the same `Arc<SessionProviderState>`.

`agent::run_turn` and `agent::run_turn_with_input` are crate-private for the
same reason. Recording a message before running its turn is what left a
pre-turn hook's context staged behind a turn that never happened (plan 250), and
there is now one entry that stages. Everything the four front-ends can compare —
the rollout a sequence of inputs leaves behind — goes through it, and
`cli/tests/session_rollout_parity.rs` drives the same prompt through the TUI,
plain, headless and the server and compares the model-visible messages.

## Slash commands (Phase 2, sixteenth slice)

An input line starting with `/` is a **built-in command**, not a message to
the model. The set is small and lives one-file-per-command under
`core/src/commands/` (the directory listing *is* the catalog). The dispatcher
splits the line at the first whitespace into name and trimmed arguments. The
commands that take none — `/help`, `/cost`, `/context`, `/clear`, `/exit` —
**refuse** extra words (`/clear takes no arguments; nothing was done`) rather
than run without them: `/clear then look at X` would otherwise start a new
session and lose "look at X" without a word, the same silent drop plan 209
fixed for `/compact`. The references split two other ways — codex and pi send
the whole line to the model as a message, cc runs the command and drops the
rest — and neither tells the user the command did not take them.

- `/help` — list the commands, then the loaded skills (they are `/name`-invocable
  too, so leaving them out hid the builtins from everyone; a builtin is tagged
  as such, a user command likewise).
- `/skills` — list the loaded skills with where each came from (a disk skill's
  directory, `builtin`, or `user command`); `/skills <name>` prints that
  skill's full instructions. A builtin has no file to open, so this is the only
  way to read what a same-named `SKILL.md` of your own would be replacing. This
  is the local REPL, not the `skills/list` read surface — that one withholds
  bodies on purpose, because it answers a client over the wire.
- `/provider`, `/model`, `/effort` — three entry points into **one** route
  wizard, not three commands: `/provider <provider> [model] [effort]` from the
  top, `/model <model> [effort]` inside the current provider, `/effort <level>`
  on the current model (see **Provider catalog and session route** above and
  **Reasoning effort** below). Called bare, each prints its own list and — in the
  TUI — opens the picker at its own stage, walking down to the effort list from
  there; Esc backs out one stage at a time and closes at the stage the command
  opened, so `/effort` never drops into a model list nobody asked for. The walk
  sends **one** command line, because provider, model and effort are one decision
  and belong on one route revision. Arguments still work and skip the picker
  entirely; `/effort unset` sends no effort field at all.
- `/cost` — the current model and context-window estimate (`~used / window
  tokens (pct%)`, the same `context_estimate` the gauge shows), plus
  durable provider-reported usage across all models in the current transcript:
  input, output, cache-read input, cache-creation input, and reported-response
  count. An empty ledger is `unavailable`; a reported all-zero response remains
  available as four zeros. A final `cache hit: <read> of <prompt> prompt tokens
  (pct%)` line sums those rows into the prefix-cache hit rate for the whole
  transcript — cache **creation** counts in the denominator, because writing
  the prefix means this request did not read it. Plan 120 measured that this
  rate is a function of how much each round appends, so it belongs where you
  can watch it mid-session rather than recompute it from a rollout afterwards.
  The command reports no prices, billable total, quota, or budget, and it does
  not aggregate child-agent transcripts.
- `/context` — `/cost` says how full, this says full of what: the system
  prompt, each part of the injected first message (plan-mode reminder, project
  instructions, skills catalog, deferred-tool notice — read from the same
  labeled list the request is built from, so the breakdown cannot drift), the
  depth-0 tool array with its three largest tools named, and history split by
  block kind (user text, **injected text** — steering, scheduled prompts,
  reminders, compaction summaries, which can dwarf what the user typed —
  assistant text, reasoning, images, tool calls, tool results). Every row is the
  session's one text estimate (see **Predictive** compaction) so rows compare
  with each other — image blocks too, top-level or inside a tool result, at the
  same fixed per-image cost (plan 272: the breakdown used to serialize their
  base64, putting a ~100k `images` row under a ~1.6k history total); the total is the sum of the top-level rows, and once a
  provider response exists its measured size is printed beside it rather than
  mixed in. History is sized **as sent**: a result carried as a stub (see
  **Request-time reduction**) counts as its stub, and a
  `request reduction: N results stubbed, ~X tokens saved` line says so.
- `/compact [focus]` — summarize and shrink the conversation now, instead of
  waiting for the predictive/reactive triggers. Words after the command are a
  **focus** for this one summary (plan 209, pi's shape). They are appended to
  the summary request's closing instruction, in the same last message: the
  system prompt and every earlier message stay byte-identical, and the overflow
  shrink, which drops the oldest messages, never drops it. A preamble says the
  user asked for this compaction; give the focus more detail in the sections it
  touches and keep every section; it is not a task request, an approval or a
  change of intent; sections 1, 2 and 9 come from the conversation alone. That
  last clause is measured on a real model: a focus naming the user's next plan
  ("next I'll rewrite X") came back as section 9's next step in 2 of 2 runs
  without it, and in 0 of 6 with it (half still mention the plan, labeled as
  not a task); forbidding any mention of it cost whole sections in 2 of 4.
  The focus is stored nowhere — not in the rollout (the `compacted` line
  carries only the replacement, which already embodies it), not in
  `UserAnchors` (the `/compact` line never enters History, the only place
  anchors read), and not carried to later automatic compactions, which never
  take one. Over 2,000 characters it is **refused, not cut**
  (`compaction not started: focus is N chars, limit 2000`, before the note,
  the request, or any History change): slash lines go out with pastes expanded
  (plan 213), a pasted block could push the summary request into the shrink
  that drops history, and cutting would change the user's words unannounced.
  The reply says whether the focus landed — `… kept verbatim (with focus)`, or
  on a no-op `… nothing new to summarize (focus not applied)`: an
  already-compacted history is not re-summarized for a focus, since summarizing
  a summary cannot recover what it dropped.
- `/clear` — end this session and start a new one (plan 205, codex's
  semantics): a new id and a new rollout whose first line is the route in effect
  right now (`/provider` included), and the TUI wipes the terminal *and its
  scrollback* and opens on a new banner. The old file gets no further line — no
  empty `compacted` marker — so `--resume` returns to it exactly as it was. A
  new session that never gets a message removes its own file (the rollout's
  preamble-only rule), so repeated `/clear`s leave no empty sessions behind.
  **Why a new session rather than emptying this one:** emptying is a list of
  things to reset, and that list falls behind every time `Config` grows — the
  in-place version missed file observations (a file the model never saw stayed
  editable), running background work (results landed in the emptied
  conversation), the scheduler's owner and the session id itself (cache key,
  transcript pointer). `Config::fresh_session` instead destructures `Config`
  without `..`, so a new field does not compile until it is sorted into one of
  two kinds. **Carried over** is what belongs to the process or to the user's
  way of working: the provider catalog and current route, system prompt, cwd
  and directories, context budget, hooks, tool sources, sandbox, agent types,
  skills, surface, and the global and project permission layers. **New** is
  everything the conversation accumulated: file observations, todo list,
  deferred-tool receipts, inbox, local-agent root, background shells and
  executions, scheduler (a scheduler never changes owner; durable tasks stay
  under the old session's id and come back with it), the worktree slot, and the
  permission session layer — the mode stays, remembered approvals do not, and
  plan mode falls back to the mode it was entered from. The old session's
  background work is stopped (reported by count), and a worktree it entered is
  kept on disk while the new session starts back in `cwd`. The swap itself is
  `SessionDriver::start_fresh_session`, so no front-end owns the History being
  replaced. The server refuses `/clear` (see the native protocol); there,
  `thread/start` is the new session.
- `/exit` — quit. The TUI and plain REPL exit (the TUI with the same clean
  teardown as a two-tap Ctrl+C; plain also exits on one Ctrl+C); in server mode
  it is inert — quitting one thread must not stop a multi-session process, so it
  just relays a note.

**Reasoning effort.** `/effort` is a session-local knob over one bounded
vocabulary — `none`, `low`, `medium`, `high`, `xhigh`, `max` — that each rail
renders into its own request field: Anthropic `output_config.effort`, Responses
`reasoning.effort` (with `summary: "auto"`), Chat `reasoning_effort`. Those six
are the levels live endpoints were measured to accept; a seventh, `minimal`, was
carried in the first draft from a stale prior and removed once every model
measured refused it.

`none` is the one level that is not merely a different field name: on the
Anthropic rail "do no reasoning" is the *thinking* parameter, so `/effort none`
sends `thinking: {"type":"disabled"}` and no `output_config` at all, and it
outranks a profile's own `thinking` setting (it is the later, session-level
instruction). Every other level rides `output_config.effort` and leaves the
configured thinking mode alone.

**Which subset a model accepts is the model's own contract, not the rail's**, so
kloop enforces only its own spelling (`/effort hgih` is refused locally) and lets
the model's error settle the rest — those errors name the supported set, and a
per-rail table was measured wrong in both directions before it was deleted.
`/effort unset` sends no field at all, leaving the provider's own default in
force; that is also the startup state, so the chat rail's field (which only
reasoning models accept) never appears unless asked for. It is deliberately not
spelled `off`, because `none` is a real level meaning "do no reasoning" and the
two would read as synonyms. The initial value is the selected profile's own
`effort`.

The picker's effort stage lists `unset` first and then exactly what the model
declared (everything, when it declared nothing). `unset` is always there and
`none` never gets an exemption, which is the same rule the validation uses — and
the two are not synonyms: measured on 2026-09-17 against one gateway's
`deepseek-v4-flash-0731`, sending no field still produced 64 reasoning tokens
while `effort: "none"` produced zero and no reasoning block at all. The same run
found `low → high` reliably more than doubles the reasoning tokens spent, and
`max` unpredictable — two runs of one question came back 665 and 5418.

A change applies from the next turn: the effort rides the frozen provider route,
so child agents and compaction sample at the same value, and it appears in the
TUI footer and in `ActiveProviderRoute.effort`. It is deliberately **not** part
of the durable route timeline — route revision and receipts are route *identity*
(what reasoning replay is matched against), and an effort change leaves recorded
reasoning replayable. A resumed session therefore re-seeds effort from
configuration. A `/provider` switch carries an explicitly set effort along
(including an explicit `unset`); a session that never ran `/effort` follows each
provider's configured value. A level named *in* the switch overrides both and
lands in the same revision as the switch — splitting one decision into two
revisions would read, months later, as a user who changed their mind twice. Changing effort mid-conversation invalidates the
Anthropic prompt cache (the request prefix changes), so the next turn re-pays
cache creation.

An unknown `/name` lists the available commands (the same discoverable shape
as an unknown `agent_type`). A slash command is diagnosed by
`commands::is_command` as `/` plus one word that contains no `/`, so a pasted
absolute path (`/usr/bin is wrong`, `/tmp/report.md, review this`) is an
ordinary message at every front-end, not a command named after the path. A
loaded skill whose frontmatter name contains `/` (`name: team/review`) is the
exception: `is_command_or_skill` (and the TUI's catalog) checks the exact name
first, because `commands::run` resolves that same word.
Commands run **only when idle** — they read or rewrite History, which a running
turn is otherwise using. So while a turn runs,
a `/`-line whose first word names a **known** command or skill is *parked*: the
draft stays in the composer, Enter is a no-op that leaves it there, and a hint
row above the composer says it runs when the turn ends. The catalog decides
that question — a known name parks, anything else is steering. The plain REPL runs them inline (it owns
History); the TUI routes them to its worker (which owns History) so a slow
`/compact` shows as busy and Ctrl+C interrupts it like a turn. Only cc has
this feature among the three references (claw has built-in slash but no user
templates; the codex checkout has neither) — the shape follows cc.
Server mode runs the same commands: a `turn/start` with a `/`-prefixed input is
dispatched to the command layer in the thread worker (see the server section
above). User-defined `.kloop/commands/*.md` prompt templates plug into this same
seam — see **User commands** under Skills below.

## Code mode (Phase 2, seventeenth slice)

The `run_program` tool (`core/src/tools/codemode.rs`) is CodeAct: instead of one
`tool_use` per step, the model writes **a JavaScript program** that orchestrates
tools and sub-agents — loops, fan-out, pipelines and filters expressed in code.
Intermediate results stay in program variables; only what the program `return`s
comes back to the model, so a 100-item loop is one tool_result instead of 100.
`log(...)` streams live to the user as the program runs — progress narration for
the human, deliberately kept out of the model's context. This is the industry's
"code mode" pattern (Cloudflare coined it; codex
uses in-process V8; cc's dynamic workflows use Node; Anthropic's
code-execution-with-MCP is the token argument).

The engine is **QuickJS** via `rquickjs`, in the `kloop-codemode` crate. QuickJS
over V8 is deliberate: V8 is ~40MB linked plus a sidecar to move it out of the
binary (codex's shape), against kloop's minimalism; QuickJS is a few hundred KB,
gives real isolation (no fs/network/console/module import — a program's only
reach outside is the tools), and — unlike V8, which keeps process-global engine
state — a fresh runtime is built and fully dropped per program. rquickjs's async
runtime maps Rust futures to JS promises natively, so `await tools.x()` and
`Promise.all` work without the manual promise-resolver plumbing bare V8 forces.

The program calls:

```ts
declare const tools: { read_file(args: { path: string; … }): Promise<string>; … };
type AgentOptions = { agent_type?: string; model?: string };
type OrchestrationScope = {
  agent(prompt: string, opts?: AgentOptions): Promise<string>;
  parallel<T>(thunks: Array<(scope: OrchestrationScope) => Promise<T> | T>): Promise<Array<T | null>>;
  pipeline(items: any[], ...stages: Array<(prev: any, item: any, index: number, scope: OrchestrationScope) => any>): Promise<any[]>;
};
declare function agent(prompt: string, opts?: AgentOptions): Promise<string>;
declare function log(msg: unknown): void;
declare function parallel<T>(thunks: Array<(scope: OrchestrationScope) => Promise<T> | T>): Promise<Array<T | null>>;
declare function pipeline(items: any[], ...stages: Array<(prev: any, item: any, index: number, scope: OrchestrationScope) => any>): Promise<any[]>;
```

`parallel` is a barrier (all thunks, failures→null); `pipeline` runs each item
through every stage as its own chain with **no barrier between stages** — a fast
item reaches stage 3 while a slow one is still in stage 1. Concurrent callbacks
must use their explicit scope: `parallel([(scope) => scope.agent(...)])`, or the
fourth argument of a pipeline stage. Nested fan-out uses `scope.parallel` /
`scope.pipeline`. Calling global `agent`/`parallel`/`pipeline` from such a
callback fails closed because it has no topology-stable resume identity. Global
`agent()` remains available before/after helpers and for top-level
`Promise.all` calls whose invocation order is explicit. `AgentOptions` carries
`agent_type` and `model` only: a program cannot set a child's round cap, which is
the same fixed bound every other child gets.

The `tools` API and its TypeScript declarations are generated from the tool
schemas and carried in `run_program`'s description (typed declarations markedly
improve how reliably models call tools — the references converge on this).
**External source (MCP) tools are exposed too**, not just built-ins: below the
defer threshold they get full typed declarations alongside the built-ins; past
it (too many to type in full) they degrade to a compact name + description
manifest but stay callable — `tools.<server>__<tool>(args)` routes through the
same gate. A program call bypasses only the *deferred-tool lock* (the tool is
already exposed on `tools`, so it is "loaded" for the program's purposes); the
top-level model still `tool_search`es to direct-call, and every other gate
(deny, permission, sandbox, hooks) applies unchanged. This is "code execution
with MCP" — orchestrate several MCP tools + built-ins + `agent()` in one program
with intermediate results off the context window.

An MCP tool resolves to its structured `CallToolResult` object
(`Promise<CallToolResult>` — `.content[]`, `.structuredContent`), not flat text,
so a program reads typed fields without parsing. Built-ins stay `Promise<string>`
— except `glob`, whose result is naturally a list, so a program gets a
`string[]` of paths. Both ride a per-call sink on `ToolCtx`: `execute_tool` drops
the structured value there and the bridge returns it to the program, while the
model-facing tool_result still gets the flattened text. An `isError` MCP result
throws (the program `try/catch`es it), same as a built-in. (This follows
codex, whose built-ins are strings by default and objects only where the data
is inherently structured; `grep` stays a string — its shape is output-mode
dependent, so a program splits its lines per mode.)

**The safety story is enforced twice.** The QuickJS prelude captures its raw
host functions in a private closure and removes `__call_tool`, `__agent`,
`__log`, and `__phase` before model source runs. Independently, core gives
`CoreBridge` the exact per-run callable catalog and rejects any forged/noncatalog
name before hooks, permissions, or dispatch. Every legitimate
`tools.<name>(...)` and `agent(...)` then re-enters the same gated path as a
direct call — `run_one` (catalog → deferred lock → hooks → permission gate →
sandbox → execute) and `run_agent_tool`. A denied tool is refused *inside* the
program (the model catches the exception); a sandboxed command is still
sandboxed. Recursive runners and background control (`run_program`, `workflow`,
`run_agent`, wait/stop) are neither described nor host-callable from Program.
The `kloop-codemode` crate is engine-only and knows nothing of permissions; it
calls back through a `HostBridge` trait, which `core/src/tools/codemode.rs`
implements over the gate — that inversion avoids a crate cycle. `run_program`
itself is auto-allowed (like `run_agent`): it touches nothing directly.
`Promise.all` tool calls retain the normal concurrency rule (read-only calls
batch, writes take an exclusive lock). Consecutive `run_program` calls batch
concurrently for the same reason `workflow` does — the outer call touches
nothing, and every op the program makes re-enters the whole gate.

**Resource limits** (`Limits`, per Program/Workflow run) are two layers. Engine
limits guard the interpreter: a QuickJS heap cap, a stack cap, and an interrupt
handler that kills a runaway synchronous loop (a CPU-burst deadline that ignores
await-suspended time) or a user Ctrl+C. The handler only fires *while JS
executes*, so a returning host call is what marks the end of a synchronous
burst; the tick-gap heuristic alone treated a program making many quick tool
calls as one endless burst and killed it for waiting, not computing. A program
suspended on a promise that never settles has no tick and no host future at all,
so the engine races the cancellation token against the whole execution — that
race, not the handler, is what lets `stop_program` end it. Both agent bridges
also check the token at entry and prefer it in their slot `select!`, so a stopped
Program or Workflow cannot start one more child. Orchestration limits are:

- `max_agents` — hard cap on total live-miss `agent()` calls (default 1000); the
  next call throws instead of allowing an unbounded loop.
- `max_concurrency` — live child sampling cap (default 16); excess calls wait on
  a cancellation-aware semaphore, so independent pipeline items keep flowing
  without launching thousands of model requests. Journal hits consume no slot.
- `max_items` — hard cap on one `parallel()`/`pipeline()` input (default 4096);
  over-limit calls throw and never silently truncate.

All six knobs override via `[program]` in global `~/.kloop/config.toml`
(`memory_mb`, `stack_kb`, `cpu_secs`, `max_agents`, `max_concurrency`,
`max_items`) — the section is named after the `run_program` tool it bounds.
`memory_mb` and `stack_kb` are converted to bytes with checked arithmetic; a
value that would overflow is a startup error, not a wrapped or saturated limit.
Detached Agent/Program/Workflow executions retain their separate,
session-wide cap of 8.

A running program is observable, not a black box: each `tools.<name>(...)` and
`agent(...)` shows as its own tool line (the ops go through `run_one`, which
emits the same UI lifecycle a direct call does) and `log(...)` prints live.

**Background programs**: `run_program {"background": true}` fires and forgets.
Its optional `description` follows the same 200-character display-only contract as
Agent and falls back to a first-line source preview. Validation happens before the
run store is opened; description never enters `source.js`, the manifest, source
identity, or journal replay keys. The launch response has two intentionally
different identities: transient
`program-*` belongs to this session and is the only ID accepted by
`stop_program`; durable `run-*` names the persisted source/journal and is the only
ID accepted by `resume_from_run_id`. The result is delivered to the parent as a
later message, so a long fan-out/migration does not hold up the turn. Oversized
successful results use the same offload store as tool results: history receives
a bounded head/tail preview plus the spilled file's path, not an unbounded
user message. Background Program shares `BackgroundExecutions`, inbox activity,
`wait_for_activity`, and idle autodelivery with background Agent and Workflow.
Both Program Running and its unique terminal `BackgroundTaskUpdated` carry the
same durable `run-*`; native wire projects it through the existing optional
`run_id` field without adding a turn owner or changing protocol version. The shell registry stays separate because a shell has its own output file and
reinjects only a terminal pointer. Deliberately **not** copied from codex: its
cell/observation-frontier machinery (incremental pull-based output streamed to
the model between `yield`s) — kloop is push-based on completion and `log()`
already streams progress to the user live.

**Journal resume v3**: every new Program run atomically persists the original
`source.js` and a versioned manifest before any worker starts. Resume first
validates the Program namespace/run ID and requires byte-identical source; a
changed source or a run without the source contract fails before opening the
journal or spawning an agent. Each completed live `agent()` is stored as a
structured record containing its topology call ID, complete prompt/options JSON,
result, and its validated private child-execution receipt in
`.kloop/program-runs/<run-id>/journal.jsonl`. Top-level calls use a root ordinal;
scoped helper calls include helper/branch/item/stage and local ordinal. A hit
requires both identity and complete input, so opposite future completion orders
and repeated prompts cannot cross-wire results. Journal v1/v2 and future-version
entries are safe cache misses; there is no migration or dual-write path. A
missing or invalid receipt on an otherwise valid v3 result remains unavailable
audit evidence rather than becoming a cache key or execution checkpoint. Each
record is appended as one JSONL line and fsynced, so the file grows linearly
with completed calls instead of being rewritten (and fsynced twice) every time,
and a later line for the same topology ID wins on reopen. Only successful
`agent()` calls are journaled. Appends share the run-file byte cap: the first
one that cannot be written publishes a single Note and stops claiming resume
coverage — `is_active()` reports what is actually on disk, so a run that
journaled nothing no longer advertises a resume hint that would replay nothing.
Writing in place changes what the file has to be: the open is non-blocking (a
FIFO would otherwise hang it before any type check), the target must be a
single-link regular file probed through the opened handle — the same check the
file tools use, so Unix and Windows agree — because a hard link would send the
record into whatever else shares the inode, and a freshly created file is
followed by a directory sync so the entry itself survives a crash. An append that
created the file and then failed removes it, so the next attempt is a create
again rather than one that silently skips that sync. Reopening cuts an
unterminated tail left by a killed append — leaving it would merge the next
record into that line — and decodes each line on its own, so one damaged line
cannot hide the records before it; when the tail cannot be cut, appends stop and
report it once instead of writing past it. Appends from concurrent completions
serialize on one lock, so two records cannot interleave into an unparseable line.
Replay is best-effort memoization of
that model call — it does not make generated text deterministic, prove unchanged
workspace state, or provide exactly-once semantics for external side effects.

Each Program attempt, including foreground and resume, also gets a fresh private
`program-*` linked to its durable `run-*` in bounded
`.kloop/program-runs/<run-id>/provenance.json`. The append-preserved v1 sidecar
stores at most 32 validated 2 KiB receipts in a 128 KiB file. It is private audit
metadata: no prompt, command, raw path, endpoint, credential, provider/model,
billing field, Event, Inbox body, or server wire field is stored there. Missing
metadata starts with the current attempt; malformed/unknown/oversized history is
left untouched and cannot block execution or authorize/infer a route.

**Not done** (deferred, with reason): a token `budget` primitive — cc's
`budget.total` ships as a hardcoded `null` placeholder (its hard cap never
fires), and kloop has no turn-level budget source, so a budget object would be a
no-op until there's a real source to feed it; a richer progress view (cc's
`/workflows` tree — kloop shows a flat live trace); saving a program as a named,
reusable command (cc does this by writing a file into `.claude/workflows/` — for
kloop that's the same seam as user commands, the User-commands slice under
Skills, not a code-mode one). See `docs/plan/24-code-mode.md` and
`docs/plan/27-codemode-mcp-tools.md`.

## Workflow orchestration (Plan 53)

`workflow` is a separate, depth-0-only orchestration tool; it is not an alias
for `run_program`. It always launches in the background and returns a
`workflow-*` execution id, a stable `wf_*` run id, the managed script path, and
resume guidance before any agent work completes. `stop_workflow` accepts only
the execution id; the durable run id is only for resume. The script must begin
with a pure-literal
`export const meta = {name, description, phases?}` declaration and then has only
these host capabilities. `meta.description` is the sole display source for launch,
lifecycle, manifest, and UI; the legacy top-level `description`/`title` inputs are
accepted-but-ignored and cannot override script metadata:

```ts
declare const args: unknown;
declare const meta: Readonly<unknown>;
declare function agent(prompt, opts?);
declare function log(message);
declare function phase(title);
declare function parallel(thunks: Array<(scope) => unknown>);
declare function pipeline(items, ...stages /* (prev, item, index, scope) */);
```

There is deliberately no `tools`, raw `__*` host bridge, filesystem, network,
process, module import, `Date.now()`, or randomness in this runtime profile. The
raw agent/log/phase functions are captured privately and removed before script
execution. Workflow code controls deterministic topology; each child `agent()`
still re-enters the ordinary sub-agent runner and every child tool call still
passes the normal catalog → hook → permission → sandbox → executor chain.
Concurrent callbacks use `scope.agent` and propagate nested helpers through that
scope, exactly as in Program. `parallel` is a barrier and `pipeline` is
per-item/no-stage-barrier. `phase()` updates display-only background detail and
`log()` emits live notes; neither is a checkpoint, transaction, idempotency, or
exactly-once boundary, and neither changes the return value.

The meta literal and the body are checked on the parse tree, not by recursion:
the tree is walked iteratively with a nesting limit (1024 levels for the script,
64 for the meta literal), because a deeply nested source inside the size limit is
too deep for the worker's stack. Only the node kinds that can name a forbidden
construct are inspected, and `Math.random` is recognised by its object and
property fields rather than by collapsing each node's whole text. `max_rounds`
belongs to a structured `agent()` only (see the `schema` paragraph below); a
plain Workflow agent carries the same fixed 200-round cap as `run_agent` and
rejects the option instead of silently ignoring it.

Each run is stored under `.kloop/workflow-runs/<run-id>/`; a versioned
manifest governs its managed script, args, journal, terminal result/error, and
private bounded `provenance.json` attempt history. Every launch/resume receives a
fresh `workflow-*` while retaining the same durable `wf_*`; the Workflow itself
is explicitly not a local mailbox peer. A later call with `resume_from_run_id`
may use an edited managed script: journal v3 reuses only `agent()` results whose
topology ID and complete structured input still match, including native JSON
objects/arrays; moved or changed calls run live, and v1, v2, and future-version
entries are safe cache misses with no migration or dual write. A missing or
invalid receipt in an otherwise complete v3 result means only that historical
audit evidence is unavailable; it does not invalidate the cache result or infer
a live route. The sidecar follows the same 32-attempt/2 KiB-per-receipt/128 KiB
bounds and preserve-on-invalid policy as Program. Both remain best-effort model-
call memoization/audit evidence rather than workspace validation, authorization,
or exactly-once side effects.
`script_path` is accepted only when it resolves to that run's managed script;
arbitrary workspace paths, separators, traversal, and symlink escapes are
rejected. On Unix, namespace/run directories and artifact read/write/rename/
lease operations are descriptor-relative with no-follow; the non-Unix fallback
revalidates paths but does not claim race-hard reparse-point safety until the
future Windows backend lands. Background completion/failure is persisted as
`result.json`/`error.txt`, delivered with a bounded summary at a step boundary,
and observable through global `wait_for_activity`; cancellation uses
`stop_workflow {workflow_id}` with `workflow-*`, never durable `wf_*`.

Passing `schema` in a Workflow `agent()` call activates the internal
**`structured_output`** protocol for that child. The requested JSON Schema is
installed as a one-turn synthetic tool definition, then the host validates the
returned object/array/scalar again. This is the only `agent()` form that accepts
`max_rounds`, and the value may only tighten the fixed 200-round cap. Invalid
values receive a paired error result
and bounded retry; a missing call receives a nudge; exhaustion rejects the
Workflow promise rather than falling back to unvalidated text. A valid value
ends the child turn and reaches JavaScript as its native JSON type. A value
accepted just before late work pulls the child into another round is kept with
the turn: if the model then ends without calling the tool again, that value is
the result rather than a missed-delivery nudge. That final ending drains late
work before taking the value, so a message that lands during the closing
sampling is answered instead of being completed past and then dropped when the
child's lease closes. This
synthetic tool never appears in the main registry, `run_program`, a frontend
capability, or an ordinary child without `schema`.

Named/nested workflows, token budget, remote execution, and arbitrary file
resolution are intentional first-release omissions.

## Async sub-agents (Phase 2, eighteenth slice)

`run_agent` takes `background: true`: instead of blocking and returning the
sub-agent's final text, it returns a typed `agent-*` execution ID immediately and
delivers the result to the parent Inbox automatically when it finishes. Program
and Workflow use the same delivery boundary while retaining separate durable
identities:

| wire tool | UI product | execution ID (status/stop) | durable ID (resume) |
|---|---|---|---|
| `bash {background:true}` | Shell | `bg-*` | — |
| `run_agent {background:true}` | Agent | `agent-*` | — |
| `run_program {background:true}` | Program | `program-*` | `run-*` |
| `workflow` | Workflow | `workflow-*` | `wf_*` |

这些资源统一从 OS 随机源读取 64 位，以固定 11 位 Base58 编码；随机串只含
字母和数字，排除 `0/O/I/l`，不含 `-` 或 `_`。类型前缀保留，界面、工具参数
与路径沿用同一 ID，不另建短编号映射。`off-*`、`job-*` 和自动 worktree 名同样
遵循此规则。文件与 run 目录排他创建，冲突重新生成；Program / Workflow 的
执行 ID 在持有 run 租约时检查已有 provenance。恢复 run 保留 durable ID，
每次执行重新分配 execution ID。输入只按不透明的安全路径组件处理，不解析
数字序号，不扫描或恢复计数器。rollout 的行号、mail 的 `message-N` 与 journal
拓扑序号仍表达各自范围内的顺序，不能与共享资源身份混为一谈。

Passing `run-*` to any typed stop fails closed and directs the caller to the
launch response's `program-*`; `wf_*` behaves likewise for Workflow. Background
control remains resource specific:

- `wait_for_activity {timeout_ms?}` is a non-draining global session activity
  barrier, not a status or output getter. Call it once only when the current model
  step truly needs to block for any shell, Agent, Program, Workflow, or Inbox
  activity. Results still arrive at the next step/final/idle delivery boundary if
  the tool is never called. A timeout is not a resource failure, consumes nothing,
  and must not become a short-period polling loop. Its report separates work that
  is still running from work that already finished and is delivering its result:
  both registries count a finished-but-undelivered item as active on purpose (a
  waiter must not read zero before the delivery exists), so the wording names
  the delivery instead of calling that item running.
- `stop_agent {agent_id}` accepts only `agent-*`.
- `stop_program {program_id}` accepts only `program-*`.
- `stop_workflow {workflow_id}` accepts only `workflow-*`, never durable `wf_*`.
- Shells retain `bash_output {bash_id}` for file-backed output and use
  `stop_bash {bash_id}` for `bg-*`.

Passing an ID to the wrong stop tool fails and names the correct tool. The
executor also enforces the declared schemas: `wait_for_activity` rejects every
resource-ID field, and a non-boolean `background` never falls back to foreground
execution. This keeps agent results, code-mode results, Workflow artifacts, and
shell output files from collapsing into a misleading universal task handle.

Internally, every admitted Agent, Program attempt, Workflow attempt, and
background shell mints one immutable, validated execution-provenance receipt.
Its typed transient/durable identities, flat enclosing-execution reference,
Agent-only mailbox route, rollout references, workspace disposition, admission
authority, and terminal/delivery owner are frozen before registration or spawn.
Session/thread are domain-separated opaque references even though both currently
originate from the session ID. Program, Workflow, and Shell receipts cannot claim
mailbox membership; execution, durable run, worktree ownership, rollout, and
root Task identities are never parsed into one another. Receipts are core-private
and bounded to 2 KiB: Events, tool results, provider history, Inbox framing,
native/server wire, CLI/TUI/headless projections, Task ownership, and usage
accounting keep their existing shapes.

Mechanism: the detached sub-agent (its own tokio task, on its **own** cancel
token so a finished parent turn never kills it) reinjects its result into the
parent's `Config.inbox` — the same step-boundary queue as steering — as a framed
`InboxItem::SubAgentResult`, drained into history at the next round boundary
(the drain side was already built for steering; this is the queue's second
consumer). A short success passes through verbatim; an oversized success is
stored in the session offload directory and reinjected as a bounded head/tail
preview plus the spilled file's path. Program success uses the same drain-time
rule. A failure is already truncated (~900 tokens, codex's cap) with
re-dispatch guidance; an **interrupted sub-agent reinjects nothing** (codex's
`is_final` — its partial output is noise, and cc diverges here by delivering a
`killed` partial). One the user stopped with a No shows as stopped too, but it
does reinject a note saying so and asking the model to wait for the user rather
than re-dispatch — the model did not stop it and would not otherwise know why it
ended (plan 216). A `BackgroundExecutions`
registry (`core/src/tools/background_executions.rs`) tracks detached agents,
programs, and Workflows with the admission receipt itself, enforces one shared
concurrency cap (8), and reaps on session end. Its typed registration handle
fences attach/finish against the exact stored receipt, while stop input is parsed
only to locate the entry and provide wrong-tool diagnostics. It remains separate
from the background-shell registry because shell output is file-backed; that
registry stores its own typed shell receipt/registration. Both retain Plan 51's
atomic stop-vs-completion arbitration, so panic/forced abort still publishes
exactly one terminal state. The two registries keep separate state machines and
separate tables, but what they do identically lives in
`core/src/tools/background_registry.rs`: the activity watch and its `wait_until`,
the close → cooperative cancel → wait → hard kill/abort → one more second →
report-stragglers shutdown, and the emitter every supervisor calls — including
the `ExecutionStatus` mapping and the only detail line a terminal row carries.
The merge stops at the seam: a shell still kills a process tree and a detached
execution still cancels and aborts a worker. Agent, Program, and Workflow
completion messages retain their canonical typed IDs as `[Agent agent-*]`,
`[Program program-*] run run-*`, and `[Workflow workflow-*] run wf_*`; the
private receipt is never placed in the message, and only the result body is
eligible for offload.

The TUI renders this event as a session-owned lifecycle row, not as a turn-owned
sub-agent row or an uncorrelated Note. Running/phase/terminal updates with the
same execution ID replace one mutable live-tail row. A Running row stays in the
live tail while there is room for it; once the tail needs its rows it goes into
immutable scrollback (plan 215 — pinning it in place clipped the top of whatever
streamed in after it), later Running updates are ignored, and the unique terminal
update is appended as a linked row with the same typed ID. `/clear` and rewind stop the
old session's work and reset the UI indices; a straggler's late terminal still
starts a fresh identifiable row. This
is an event projection, not a resource manager: there is no list/hydration,
universal stop, status getter, or output panel.

**Autowake** closes the loop when the parent turn has already ended: every
interactive frontend subscribes to inbox activity and starts a delivery turn only
while the session is idle. The TUI dispatches a `Wake`; the plain REPL selects
between stdin and inbox activity; the native server's thread worker selects
between client turns and inbox activity and allocates a fresh monotonic turn ID.
A *running* turn drains at its own round boundary, so autowake never races a
second turn against it. Whatever the front-end's select saw while it was busy is
easy to lose, so the session driver owns the re-check rule
(`reannounce_if_owed`): an operation that was not a model turn — a command
drains nothing — always re-announces a non-empty inbox, while a model turn
re-announces only what arrived *during* it. Re-announcing the batch a failed
pre-turn turn started for would retry it forever. The exception is an
interrupted turn: if it left the inbox non-empty, dispatch re-arms the activity
it consumed at the start, so a delivery turn cut short during predictive
compaction still gets another attempt. The TUI also re-checks at its
own event boundary, which closes the same window for events queued behind
`TurnEnded`. Headless one-shot execution remains bounded and does not expose
this idle session surface; its teardown nevertheless reuses the selected
text/NDJSON UI sink, so a queued mailbox event still receives its shutdown
`undeliverable` terminal on the same stream.
Sub-agents cannot spawn further sub-agents, so the whole background surface — `run_agent`, `wait_for_activity`, `stop_agent` — stays depth-0. One gate table answers for both halves of that: a child's catalog omits the tools, and the dispatcher refuses them before allowlists, hooks, permissions, or the handler, exactly as it does `todo_write` and the front-end surface block (`ask_user_question`, `cron_*`, `schedule_wakeup`, the plan-mode pair, `workflow`/`stop_workflow`, `run_program`/`stop_program`, the worktree pair), which a session whose front-end does not enable them is refused at depth 0 too.

### Local Agent Mailbox (Plan 70)

Every real Agent at every depth has two strict built-ins:

- `send_message {to,message,summary?}` queues one bounded text message for an
  exact live peer address (`main` or `agent-*`). The runtime, not the model,
  supplies sender, `message-N`, opaque local context, and lifecycle state. A
  successful result means **queued**, not read, understood, replied to, or
  completed. The body is at most 8 KiB; the optional one-line summary is at most
  200 Unicode scalars / 1 KiB, or is derived from the first visible body line.
- `list_agents {}` returns the other currently open Agents in that session with
  parent, optional configured type, bounded description, and exact address. It
  is only a momentary local roster; a returned peer can close immediately.

The session directory uses one mutex to linearize address lifecycle, quotas,
enqueue/claim/ack, and close races. Per-target pending peer mail is bounded to 32
messages / 128 KiB; a sender can enqueue 64 messages; the session accepts at
most 256 messages / 512 KiB cumulatively. Quota failure allocates no ID and
emits no lifecycle event. System-generated delivery failures do not consume
model send quotas and coalesce by reason into bounded notifications containing
typed target/message-ID groups. A natural child close first rejects later sends,
then waits for already committed mail to cross a round boundary. Forced close
or session shutdown resolves every unclaimed message exactly once as
`undeliverable` and wakes a still-live sender with message IDs only; already
committed delivery claims are never double-resolved. Final route removal releases
the closed Agent's Inbox and metadata rather than retaining session-long
tombstones. Message lifecycle is an independent core event and never mutates the
Agent's `BackgroundTask` terminal or completion delivery.

The TUI upserts one body-free row per message ID; plain output uses the same
bounded lifecycle note; native server/headless JSON emits the independent
`thread/agent_message/updated` notification documented above. The sender's tool
event input also contains only target, summary, and byte count, while its
canonical audited tool input and the recipient's framed history retain the body.
Program/Workflow JavaScript bridges cannot call either tool directly, although
real child Agents launched by those runtimes can. Messaging does not transfer
permissions, workspace, sandbox, hooks, or tool catalogs.

Foreground `run_agent` blocks the parent's model loop, so the parent cannot send
a mid-run follow-up from that same loop; use `background:true` when live
parent→child coordination is required. Final foreground/background completion
still travels through the existing tool result / `SubAgentResult` path and is
not inferred from a peer message.

This is an **A2A-aligned local envelope**, not A2A support. The local `to` is an
in-process transport address and is excluded from an A2A Message projection;
`message-N` is not an A2A Task ID, and `agent-*` is not an Agent Card endpoint.
Remote discovery, Agent Cards, HTTP/JSON-RPC/gRPC, streaming/push, authentication,
A2A Task lifecycle, and artifacts require a separate gateway.

Plan 52 fixed the semantic boundary against Claude Code 2.1.220; Plan 66 later
renamed the native surface without adding compatibility aliases:

- kloop exposes `run_agent` and defaults to **synchronous** execution; Claude
  Code `Agent` requires both `description` and `prompt` and defaults to background
  unless `run_in_background:false` is explicit.
- kloop exposes the native snake_case `todo_write` list above only to the
  depth-0 root Agent, not as PascalCase Claude Code adapters or a child/Team
  collaboration surface. Child completion is an execution result; root
  explicitly rewrites the list. Claude Code's four-tool registry addresses rows
  by stable ID and its update carries owner, metadata, deletion and
  bidirectional dependencies; kloop has none of them — plan 73 removed `owner`,
  plan 187 removed `blocked_by`/`blocks`, and plan 188 replaced the CRUD set
  with one whole-table write that has nothing to address — under the name cc
  itself uses for that shape. The TUI-only internal
  snapshot projection is not a public Task wire. There are no
  `TaskOutput`/`TaskStop` aliases: those names belong to execution resources in
  Claude Code, while kloop keeps list state separate from
  Agent/Program/Workflow/Shell lifecycle.
- `wait_for_activity` is non-draining and ID-free. Typed `stop_agent`,
  `stop_program`, `stop_workflow`, and `stop_bash` deliberately replace a
  universal TaskStop façade.
- `Config.inbox` remains the typed step-boundary delivery queue. Plan 70 adds
  strict session-local `send_message` / `list_agents` over a separate live Agent
  directory; it does not connect remote/cloud or user team state.
- Consecutive synchronous `run_agent` calls remain dispatcher-parallel; detached
  agent/program/workflow work remains capped at 8 per session.

The Plan 52 executable report now consumes the native run_agent/todo-list/wait
surface while retaining the original Claude Code fixture corpus. Plan 66's
dispatcher tests separately lock all twelve cross-resource stop combinations,
the durable `wf_*` boundary, and strict background/wait parsing. Plan 71 added
Task V2 and removed the old checklist; Plan 72 supersedes only its child-sharing
contract by making the session graph root-owned and child execution result-only.
Plan 74 extended that graph to five tools and locked strict clear, atomic
rollover, ID high-water, revisioned full-snapshot ordering, ordinary ToolCall
rows, and the absence of public Task wire without changing any pinned Claude
Code raw/normalized fixture. Plan 187 then deleted the dependency graph and the
forward-only status rule, and Plan 188 the CRUD set itself: the native report's
task scenario is now one whole-table write, a rewrite, an unchanged rewrite that
publishes nothing, an empty-array clear, and rejection probes for every Claude
Code task field a kloop row does not carry. Nothing under `fixtures/` moved for any of it. See
`docs/plan/52-agent-task-team-parity.md`,
`docs/plan/66-background-tool-naming.md`,
`docs/plan/71-task-v2-session-graph.md`,
`docs/plan/72-task-v2-root-owned-session-graph.md`,
`docs/plan/73-task-v2-remove-owner.md`,
`docs/plan/74-task-graph-tui.md`,
`docs/plan/187-a-graph-with-only-one-writer.md`, and
`docs/plan/188-one-table-one-call.md`.

## Skills (Phase 2, nineteenth slice)

A **skill** is a reusable instruction pack the model can pull in on its own when a
task matches it. It follows the public Agent Skills format, so a skill downloaded
from the ecosystem works as-is: a directory `<name>/SKILL.md` with YAML
frontmatter (`name` optional — defaults to the directory; `description` required)
followed by a markdown body:

```markdown
---
name: commit
description: Write a conventional-commit message and commit. Use when the user asks to commit changes.
---

Run `git diff --staged`, then write a Conventional Commits message and commit
with it. Scripts live in ${CLAUDE_SKILL_DIR}/scripts. The change to describe: $ARGUMENTS
```

Discovery (`core/src/skills.rs` parses; the CLI walks the dirs): project
`.kloop/skills/` (cwd-relative), then global `~/.kloop/skills/`. Drop an
ecosystem skill's directory into either and it works as-is — the SKILL.md format
is what matters, so kloop scans only its own `.kloop/`, not cc's `.claude/`. The
project layer wins on a name collision, so it overrides a global skill; a
malformed skill (no `description`, bad frontmatter) is skipped with a startup
warning, never an error.

**Builtin skills** ship inside the binary, so a repository that has never heard
of kloop still gets them: `code-review` (plan 119), an inline skill carrying the
review contract — a finding needs `file:line`, a one-sentence claim and a
concrete failure scenario; every candidate investigated gets a written verdict
(confirmed / downgraded / excluded) so none disappears silently — a downgraded
candidate is still a defect someone acts on, so it rides in the findings list at
its true severity instead of the excluded tail, where a reader takes it for one
more "checked, it is fine" line (plan 148) — written down as it occurs in the
turn's visible text because reasoning is not somewhere the model can read back
from, and never excluded on what the change's own commit message or doc claims
about itself; evidence comes from the repository under
review, so a question that seems to need an outside fact is re-asked as "what
does this code do with that input" and settled locally rather than by searching
an upstream's docs — the few facts only the user has (what is deployed there,
why the switch was added) end the report as a question carrying the verdict each
answer would produce; and a review runs the affected package's tests, never the
project's pre-merge gate. With no target it covers the working tree plus untracked
files, which `git diff HEAD` leaves out (plan 272). It runs **inline**, in the conversation that asked for
it: a forked review keeps its evidence in the sub-agent, so the delegating agent
— which must not take a sub-agent's report as fact — is left re-collecting it
(measured: 42 minutes and 254 sub-agent tool calls, then 67 more in the parent
plus a second reviewer).
They come last in precedence: writing `.kloop/skills/code-review/SKILL.md` replaces the
shipped one. A builtin has no directory (so its body cannot use
`${CLAUDE_SKILL_DIR}`), and `skills/list` reports it with `scope: "builtin"` and
an empty `path`. `--mock` skips disk discovery but keeps the builtins — they
touch no filesystem, so hermetic runs are unaffected.

开发用 `scripts/review-bench.py pipeline <out> --commit <rev>` 提供自动独立复核实验
（plan 276）。外层先冻结目标 SHA 与第一父版本，再用临时 HOME 和只有两次快照提交的
仓库执行一次真实初审，后来的修复不进对象库。实验只给审查正文增加结构化候选账本；
A、B 共用这一份初审，不人工补候选、改问题或挑片段。仅把 excluded 的中性问题和源码
锚点交给证据准备器：从固定 Git blob 取锚点前后各 80 行，并按行差异映射另一版本；
同文件窗口跨候选合并并共享引用，缺文件/空文件明确标注，整包默认 160,000 字符。
锚点必须是 Git blob 中的实际行；无效锚点或超预算明确
失败，不静默裁剪；没有账本不等于空清单。空 excluded 清单跳过复核请求。

`pipeline` 先让真实 kloop 向本机接收端发送一次请求，临时配置只替换所选端点，捕获
解析后的模型、effort、输出预算及其他采样字段；复核复用这些字段，移除初审历史与
系统指令。默认只发一次无工具 Responses 请求，不重试，隐藏原报告、原裁决和
排除理由。传输预算为开流 300 秒、空闲 900 秒、收到响应头后的正文 1,800 秒硬截止；
父进程另以开流 + 正文 + 5 秒兜底。该开发传输实现需要 Unix 的定时信号。
保存两份报告、冻结证据、原始响应、各阶段用量及包含准备成本的总耗时；失败和缺失
usage 均保留。`pipeline-recheck <initial-out> <new-out>` 可从交付成功、尚未请求复核的
初审恢复材料准备，核对原报告与账本、沿用冻结窗口和预算；不重跑初审，不修改旧失败，
已尝试复核的记录不能通过此入口重试：即将发出复核请求时以独占创建在初审目录写下
`recheck-attempt.json`（原 `meta.json` 不动），同一份初审只能恢复出一次请求；恢复在发请求
之前失败不占用这次尝试。恢复记录的 `wall_s` 是两段累计执行时间，另记
`resume_wall_s`，不包含中途人工修脚本的等待时间。窗口外的调用、公共依赖语义、
重命名前路径或其他缺失事实仍可能导致 unresolved，
源码锚点也受初审覆盖限制，不能找回完全没进入初审账本的缺陷。

显式 `pipeline --evidence-tools` 可给复核开放有界的只读补查（plan 277）；
`evidence-recheck <packet-dir> <out> --sampling <protocol.json> [--with-tools]` 可复用
冻结材料进行有/无工具对照。后一入口核对正常配置摘要，使用本机二进制捕获的采样字段，
两组初始提示相同。三种工具只允许按候选查询锁定依赖、搜索字面文本和读取行段：
仓库源码只从固定目标及父版本的 Git blob 读取；公共依赖只读本机 Cargo 缓存的
`.crate`，整份归档的 SHA-256 必须匹配相应版本 `Cargo.lock` 的 registry checksum。
不使用可变的解压目录，不下载依赖，不沿归档符号链接读取宿主文件；缺缓存、版本含糊、
非法路径或超限明确返回 unavailable。补查文本也作为不可信数据处理。

补查实验默认最多 8 次请求（含最终停止补查的裁决）、64 次工具执行、额外 160,000 字符；
每次读取最多 200 行/24,000 字符，每次搜索最多 12 处并标注截断。保留完整的本轮
reasoning 与函数调用/结果回放，预算耗尽后移除工具并要求裁决；传输、格式或引用失败
不重试。初始提示与预算耗尽的最后请求列出各候选可引用编号，原 E 与补查 S 均受同一
授权约束；即使引用校验失败，也保存裁决时的证据包供核对。新证据带版本、行号、
内容摘要及依赖校验和，按候选授予引用；失败工具调用
不会授权已收集但未返回的片段。原包先逐行核对冻结 Git，最终机械校验只接受原有或该
候选实际取得的来源；这些约束保证来源与边界，不保证模型正确解释依赖语义。

显式 `--decision-contract` 可在 `pipeline` 或 `evidence-recheck` 中改用结构化提交
（plan 278）。默认函数方式每轮列出只读查询与 `submit_review`，要求选择函数；查询预算耗尽或
到最后一轮时只留提交函数并强制选择它。提交是交付动作，不执行源码查询、不计入
64 次查询预算，也不追加请求。裁决参数以候选编号为必填对象属性，每项都要求 verdict、
severity、reason、comparison、basis、evidence、missing；动态函数 schema 将引用限定
在该候选已有来源和各自的真实行范围，补查后更新。正文、混合查询/提交、重复提交、
漏字段、额外/重复属性、引用越权或格式错误均拒收；不自动补字段或退回自由正文。
原始响应、提交参数、证据包与错误状态保留，本地校验独立于供应商是否执行 strict。

结构化确认和排除必须写明同一输入、修改前行为、修改后行为；排除依据分为失败被否定、
同一故障原已存在、变化无害；未知事实用 unresolved 并写明缺口。提示要求检查未知、
空值或默认值的实际消费方，不把更保守或符合新文档当作行为证明。前后比较与依据
随归一化裁决进入报告；结构可校验，具体例子及结论仍须人工核对。结构化提交也可不
开放补查，此时一次请求只交付裁决。该选项和源码补查均默认关闭。

默认本地校验失败即终止。另加显式 `--repair-decision` 时，单独一次提交函数的参数
校验失败可向模型反馈错误、必填候选编号和引用权限，额外允许一次完整重交；需要同时
开启 `--decision-contract`。这一请求只留提交函数，不再读源码，也不重用未通过的条目
拼出成功结果；只有完整重交通过才交付。修复前后原文、错误反馈、每次用量均保存，
`repair_requests` 记录实际修复数，总请求上限从 8 变为 9（不开补查时从 1 变为 2）。
第二次校验失败、传输失败、混合查询/提交或非提交正文仍停止，不追加请求。强制选择
与 strict 只是发给供应商的约束，不能当作其已执行 schema 的证据。

另加 `--decision-text` 可选择结构化文本（plan 279），必须同时开 `--decision-contract`。
它将相同候选 schema 放进 `text.format`，最终交付一个 JSON 文本对象，不提供提交函数。
开放补查时只列源码工具并允许继续查询或直接交文本；最后一轮及修复轮移除查询工具。
完整文本仍走同一个本地候选/字段/行为比较/引用校验，不剥代码围栏、不补字段、不择取
部分成功条目。配合 `--repair-decision` 时将原响应保留在历史中，以用户消息反馈错误，
仍只额外一次完整重交。该选择改变实验的交付和工具选择方式，不默认启用；兼容请求
与最终历史重放不能代替初审、补查、交付整条路径的真实验证。

`stream-audit <response.sse>` 是离线函数参数诊断（plan 279）：按条目标识核对新增条目
中的可选初始参数、参数增量、参数完成、条目完成与终态中的参数，另列 JSON 是否
可解析。输出只含事件数量、参数字节数与一致性，不回显参数或推理，也不修复内容、
发网络请求或改变裁决验收。各表示一致仍可能全部是非法参数；本地捕获只能定位到
接口边界，不能据此区分上游模型生成和服务端转换。

`rollout-recheck <pipeline-out> <out>`（plan 281）对同一份初审账本做配对复核，只把证据
换成初审在 rollout 里实际读过、且来源与行号都明确的行：`read_file` 返回的行号、grep 工具
输出的 `路径:行号:`（相对路径按会话工作目录解析；指定单个文件时为 `行号:`）、bash 输出里绝对
路径的 `路径:行号:`。`sed`、`cat`、`nl`、`git show REV:path` 等的来源要从命令推断，推断做不全
（管道、重定向、文件参数、条件分支），一律不计；bash 输出里的相对路径、`git grep` 的 `REV:路径`
相对 cwd，跳过并计数，不按仓库根猜；bash 输出里的 git 补丁同样不计——路径相对哪个仓库、哪一级
目录取决于 cwd、`git -C` 与 `diff.relative` 配置，输出看不出来。DeepSeek 初审只用 bash 读代码
（`sed`、相对路径 grep、`git diff`），plan 281 的两份 rollout 按此规则一行证据都取不到；结果被
会话换成落盘预览时一行不计；
超出解析假设的单条记录跳过并计数，不中断准备。
交付方式与补查沿用 A 组冻结的设置（与 `pipeline` 共用 `dispatch_recheck`），两组只差证据；只保留对应版本 Git blob 中存在
的行，间隔不超过 3 行的合并成段。超预算时先取 excluded 锚点所在文件，再按首次读取顺序
整段取舍，丢弃段记入包内。要求 A 组已有结果（发过请求、无候选，或账本保存后准备失败），
发请求前以独占文件登记，不重试。实测无明确收益，仅作开发入口。

`run --commit <rev> --preload`（plan 282）把改动预先附在审查提示后：diff stat、代码文件按
`git diff -W`（快照仓库写入内置 rust/python 函数识别，两组相同）带完整函数、其余文件 3 行
上下文。`probe-batching` 直接请求 Responses，统计一次回复里的函数调用数与上游路由（路由名
只留本机）。两者都是开发实验：预载实测更慢、召回更低，未接入 `/code-review`。

原有 `recheck-prepare` / `recheck` 仍支持人工清单（plan 273–275）：前者冻结指定片段，
真值、来源与原裁决只留在本地；后者默认 high、8,192 输出 token、120 秒整次截止，
这些是该入口的实验预算，不是正常 agent 或 `pipeline` 的默认请求参数。
这些入口的裁决均区分 confirmed、excluded、unresolved，严重度仅用于已确认缺陷。
引用可机械校验，具体触发条件和论证仍须人工核对；标签匹配、有效 JSON 和少量样本
不能代表端到端召回收益。内置 code-review skill、共享 agent 循环和 `/code-review`
均不自动调用这些实验入口。

Two ways to trigger a skill, both expanding the **same** body:

- **模型按描述选择**。上下文只注入 `name` + `description`，正文到激活时才加载；
  目录与延迟工具提示一起注入，在会话内保持稳定以复用 prompt cache。目录和 `skill`
  工具说明要求：开始任务前先匹配；用户要求使用某个 skill，或任务符合其描述时，
  **第一个工具调用必须是 `skill({"name": ..., "arguments": ...})`；该轮响应只调用匹配
  的 skill，等结果返回后再使用其他工具或给出实质答复**，随后遵循返回的指令。
  只提到 skill 或打算使用它不算激活；没有匹配项则正常继续。这是模型指令，运行时
  不解析自然语言，也不保证自动调用。`skill` 与 `run_agent` 一样只在 depth 0 且有已加载
  skill 时提供；子代理接收聚焦任务，不带整个目录。
- **The user invokes it** as `/name args` — the same slash seam as the built-in
  commands (`core/src/commands/`). An unknown `/name` lists skills alongside the
  built-ins. The expansion runs as a turn (recorded as a user message), in all
  three front-ends; `context: fork` is a model-delegation concern, so a
  user-invoked skill always runs inline in the user's own conversation.

A skill runs one of two ways (its `context` frontmatter field):

- **`inline`** (default): the expanded body becomes the `skill` tool's result,
  so the instructions enter the conversation and the turn continues — kloop
  returns the body as a tool result rather than queueing a separate user message
  like cc's SkillTool.
- **`fork`**: the body runs as an **isolated sub-agent** (reusing the `run_agent`
  machinery), and only its final result comes back — the skill's intermediate
  work (tool calls, scratch output) stays out of the delegating model's context.
  A `model` frontmatter field overrides the sub-agent's model, and
  `allowed-tools` restricts its tool set (a YAML list or space/comma string; cc
  tool names like `Read`/`Bash` are mapped to kloop's, kloop-native and MCP
  names pass through) — a capability limit, not a permission grant, so the tools
  still face the gate. 名字没有对应工具时（cc 独有的工具、拼写错误）启动 fork 会
  用一条 note 点出来：这是收窄而不是授权，全是这样的名字时子代理几乎无工具可用，
  作者不该靠调试猜。 A sub-agent can't spawn one, so a fork skill triggered at
  depth ≥ 1 degrades to inline.

Expansion substitutes `$ARGUMENTS` (the whole argument string), `$N` (the Nth
shell-split word, 0-indexed), and `${CLAUDE_SKILL_DIR}` (the skill's directory,
so a skill can point at its own bundled `scripts/*`). When the body has no
argument placeholder but arguments were given, they are appended as an
`ARGUMENTS:` line. A skill **does not execute anything itself**: to run a bundled
script the model issues a normal `bash` call on the `${CLAUDE_SKILL_DIR}` path,
which faces the permission gate like any command. 正文里的 `!cmd` / `@file` 注入在
调用内展开，每条各自过门禁；因此该调用不参与并发安全批次（与并发读并行会让注入命令的
写入与读取竞争），并按"可能已产生副作用"记录 ToolStarted——崩溃恢复不能把跑过命令的
调用说成"未运行，可安全重试"（plan 204、231）。The `skill` tool is read-only
(activating a skill has no system side effect — cc never prompts for it); a fork
skill's sub-agent and any tool an inline skill's instructions later prompt are
each gated on their own.

Plan 54's exact 2.1.220 fixtures confirm this as the same model-visible,
progressively disclosed capability, with an intentional surface/lifecycle
difference: Claude Code names the tool `Skill {skill,args}` and queues the
expanded body as a companion user block; kloop keeps `skill {name,arguments}`
and returns the inline/fork result through the normal tool-result path. User
commands remain slash-only rather than becoming model-invocable skills.

Skills converge across cc (full system) and claw (archived subsystem); the
codex checkout has neither. **Not done** (deferred): `effort`
frontmatter (a provider-baked reasoning param), bundled files with lazy
extraction, `paths` conditional activation, usage-frequency ranking, remote
(`gs://`/`s3://`) and MCP skills, `` !`cmd` `` frontmatter shell expansion,
`${CLAUDE_SESSION_ID}` substitution. See `docs/plan/28-skills.md`.

### User commands (Phase 2, plan 36)

A **user command** is a `/name` shortcut you drop in as a single markdown file —
the same shape cc converged on when it folded its `.claude/commands/` into the
skills mechanism (`loadedFrom: commands_DEPRECATED`). kloop follows suit: a
command is **not a separate system**, just a second discovery root feeding the
same skill registry. Discovery adds project `.kloop/commands/*.md` (cwd-relative)
then global `~/.kloop/commands/`; each top-level `*.md` becomes one command
(subdirectory namespaces are deferred).

A command file is lighter than a `SKILL.md`:

- The **command name is the file stem** (`deploy.md` → `/deploy`); a frontmatter
  `name` is ignored (matches cc).
- **Frontmatter is optional**, and `description` may be omitted — it then falls
  back to the body's first non-empty line (markdown header stripped, truncated to
  100 chars), so the smallest command is a plain `.md` file with no `---` block.

```markdown
Run the deploy for $ARGUMENTS, then post the release notes.
```

Everything else is **reused** from skills: the same `$ARGUMENTS`/`$N`/
`${CLAUDE_SKILL_DIR}` expansion, and the same `/name args` slash seam (an unknown
`/name` lists commands alongside skills and the built-ins). The one deliberate
difference is **who may invoke it**: a command is a user shortcut, so it is
`/name`-only — it is kept out of the model's catalog and the `skill` tool
(`SkillSource::Command`; cc's legacy `disable-model-invocation` default), whereas
a `SKILL.md` skill is model-selectable. On a name collision a skill wins (the
directory form is fuller), so a command only fills a name no skill claimed. A
malformed command is skipped with a startup warning, never an error; `--mock`
skips discovery entirely.

**Injections** (`` !`cmd` `` and `@file`) run at `/name` expansion time — before
the turn — so the model sees fresh output, not the raw markers
(`core/src/tools/inject.rs`). The two trigger paths differ in when argument
substitution happens: a user-typed `/name` substitutes first (the user typing
the command is the one who would run it), while the model's `skill` tool scans
the author-written body first and substitutes around the markers, so a
model-supplied `arguments` string that contains `` !`cmd` `` or `@path` stays
literal text.

- **`` !`cmd` `` / ```` ```!\n…\n``` ````** — an embedded shell command is
  executed and its output inlined in place. It runs through the **same permission
  gate a real `bash` call faces** (deny → safety checks → ask → approver → cache,
  then the OS sandbox): a `!cmd` is not privileged because a command author wrote
  it. A blocked or failed command aborts the expansion — the error is shown and
  no turn runs — while a command that merely exits non-zero inlines its output
  (with the `[exit N]` tail), like the bash tool. A Stop answer cancels the turn
  exactly as it does for a real call, and a permission notice (e.g. a project
  rule that could not be saved) is surfaced. On the `skill` path the command also
  runs the `pre_tool` hook a bash call would — it executes inside a turn, where
  hooks are the automation policy; the slash path predates turn hooks and keeps
  its original shape. The inline form only fires when `!` sits at line start or
  after whitespace (so `foo!`bar`` and `$!` don't).
- **`@file`** — 解析到可读文件后，将内容附在提示末尾，原文保留。起点使用与 TUI 相同的
  `kloop_core::mention::starts_mention`，所以 `请看@docs/README和@b.rs` 能扫描到两个路径，
  `assets/logo-图标@2x.png`、`a@b.com`、`https://x/@docs`、`\@`、`@@`、`$@` 保留为普通文本。
  连接词/「的」规则与路径同形时按正文优先。例如 `assets/Makefile和@2x.md` 会被提取为 `2x.md`，并在
  工作目录下查找。若该文件存在、权限允许且能读出文本，内容会误附进提示。正文仍按 ASCII 路径字符提取。
  `read_path_blocked` 执行拒绝规则和敏感路径检查（plan 31）。被阻止的文件只附提示，找不到对应文件的
  提及保持原样。读取在线程池中进行，最多读取 100 KB 加几个字节用于检查 UTF-8 边界，附加内容最多
  100 KB。上限以后的二进制字节不会使前面的文本失效。

Both trigger paths expand injections on the same body: the user's `/name` and a
model-activated skill (the `skill` tool). Because a `!cmd` always faces the bash
gate, "the model picked a skill that runs a command" is gated exactly like the
model calling bash directly — a `fork` skill expands before forking, so its
sub-agent sees the resolved output. (kloop has no remote/MCP skills, so cc's
"never run an MCP skill's `!cmd`" carve-out has no analogue.)

**Not done** (deferred): `allowed-tools` frontmatter pre-authorizing a command's
own `!cmd`; `@file#Lstart-end` line ranges and `@~/…` home expansion;
subdirectory `namespace:command`; commands entering the model catalog. See
`docs/plan/36-custom-commands.md`.

## Image input (Phase 2, twentieth slice)

The target models see (sonnet-5, OpenAI vision models); kloop can now feed them
images. `--image <path>` (repeatable) attaches local image files to the first
user turn:

```sh
cargo run -- --image screenshot.png        # then ask "what's in this screenshot?"
cargo run -- --image a.png --image b.jpg   # multiple images ride one turn
```

- **Accepted**: png / jpeg / gif / webp, sniffed from magic bytes (not the
  extension), each ≤ 5 MiB. Oversized images are refused (client-side resizing
  is deferred — shrink and retry). Only local files: a path that looks like a
  remote URL is refused outright, keeping the SSRF surface narrow (matching
  codex, which also takes base64 only).
- **Three rails, one canonical block** (`Image { source: Base64 { media_type,
  data } }`, Anthropic's shape): the anthropic adapter serializes it straight to
  `{type:"image", source:{type:"base64", …}}`; openai-chat translates to an
  `image_url` data URL (`data:{mime};base64,{data}`, `detail:"auto"`); Responses
  to `{type:"input_image", image_url:"data:…", detail:"auto"}`. Anthropic has no
  `detail` field, and kloop does not expose it yet (defaulting the OpenAI rails
  to `auto`).
- **Persistence**: images inline into the rollout as base64 — never offloaded,
  unlike large tool output, because the bytes must reach the model as-is. So
  `--resume` replays them and the model can still refer back to an image from an
  earlier turn. The TUI transcript shows a `[image: {media_type}]` placeholder
  for a resumed image (the base64 is not printed).

### Tool-read images (slice 2)

`read_file` reads images too, not just the user. Point it at an image file and
it returns the picture for the model to see (cc's Read is one tool for both):
the bytes are sniffed from magic bytes, and png/jpeg/gif/webp up to 5 MiB come
back as an image — offset/limit don't apply. A binary that is neither UTF-8 text
nor a supported image is a clean error.

```sh
# "look at logo.png and describe it" → the model calls read_file(logo.png)
```

**Pixels, not just bytes (Plan 156).** A byte cap alone does not bound an image:
a high-compression JPEG can be 500 KB and 6000×4000. What that costs is not model
tokens — the API downscales an oversized image itself and caps the visual-token
bill — but request bytes, and kloop re-sends the whole conversation every turn.
Two documented API rules make it a correctness matter too: an image over
8000×8000 is rejected outright, and a request carrying more than 20 image blocks
applies a stricter per-image dimension limit to *all* of them, the documented
remedy being to keep every image within 2000 px. So `core/src/image.rs` now
measures before it sends:

- **Untouched when it already fits.** Within 3.75 MiB raw (3/4 of the cap, so the
  base64 stays inside the tightest documented per-image ceiling — 5 MB on Amazon
  Bedrock and Google Cloud; the Claude API direct allows 10 MB) *and* within
  2000 px on both sides, the source bytes go out byte-identical.
- **Otherwise a ladder**: fit inside a 2000 px box (never upscaling, aspect ratio
  preserved, Lanczos3), then try PNG and keep it if it fits, else descend a JPEG
  quality ladder (80/60/40/20). Still too big, drop the long edge to 3/4 and
  repeat, down to a 256 px floor, then refuse. PNG is tried first at every rung
  rather than taking whichever is smaller: kloop's images are overwhelmingly
  screenshots, and the API's own guidance is that heavy JPEG compression makes
  text hard to read. A photo's PNG won't fit and falls to JPEG on its own.
- **Decompression-bomb guards** run on the header, before any pixel buffer is
  allocated: 64 megapixels and a 256 MiB decode allocation ceiling. A 68-byte PNG
  is free to claim 40000×40000; this is what stops it.
- **A downscale is never silent.** `read_file` appends a `<system-reminder>`
  naming both sizes, because the model is about to read pixels and any coordinate
  it reports comes off the copy it was actually shown.
- Bytes that sniff as an image but have no readable header keep the pre-pixel
  behaviour — sent as they are rather than refused.

The 5 MiB *read* ceiling is unchanged: a larger file is still refused rather than
read and shrunk. Raising it is Plan 61's decision, not this one's.

- **`tool_result` content is `string | array`** (`ToolResultContent`): text
  results stay a bare string (old sessions round-trip unchanged); an image
  result carries a block array — exactly Anthropic's own `tool_result.content`
  shape.
- **Three rails again**: anthropic embeds the image natively in the
  `tool_result` (serde does it for free); Responses carries it natively too, in
  the `function_call_output` output items (`input_image`); openai-chat's `tool`
  role **cannot** hold an image, so the image is **relocated** to a trailing
  `user` message (`[tool output contains image data attached in the following
  message]` placeholder + a `Tool output for call_id …:` user message with the
  data URL) — a proven shape, so no information is lost on that rail.
- **MCP tools return images too**: an MCP tool whose result carries an image
  content block (`{type:"image", data, mimeType}`) is lifted into the same
  canonical image block (when the mime is one the models accept — png/jpeg/gif/
  webp; anything else stays an `[image: …]` tag rather than risk an API
  rejection). Surrounding text folds into text blocks around it. So an MCP tool
  that hands back a screenshot is seen, not summarized to a placeholder.

Verified against real keys: sonnet-5 (anthropic, native embed) and a vision
model (openai-chat, relocation) both read a secret token painted into a test PNG
via `read_file`; the image inlines into the rollout (not offloaded) and replays
correctly on `--resume`. MCP image results verified end-to-end on both rails (a
stub MCP tool returned a badge image; sonnet-5 via the native embed and
gpt-5.4-mini via relocation both read its text), with the canonical
`[text, image]` blocks inlined in the rollout. The Responses rail is covered by a
unit-test contract (no official Responses endpoint to hit — same as slice 1 /
plan 15).

**Not done** (deferred): client-side downscaling; a drop-images-when-unsupported
token saver / model-vision capability probe; per-request media-count cap;
PDF/document blocks; remote-URL images; exposing `detail`. TUI bracketed text
paste, single-line image-path paste/drag, and OS clipboard image attachment are
implemented; this dev-only PTY test surface is not a production interactive
process channel. See `docs/plan/29-image-input.md`.

## Headless mode (Phase 2, twenty-first slice)

`kloop --headless` runs one turn without a REPL or TUI and exits — the form
scripts, pipes, and CI need. cc's `--print` and codex's `exec` crate converged
here independently, so kloop takes the intersection (under a self-describing name
rather than cc's output-flavored `--print`; no short alias, headless is not a hot
path).

```sh
# prompt as a positional argument; the final answer is the only thing on stdout
kloop --headless "summarize what CHANGELOG.md says" > summary.txt

# or pipe it on stdin (both sources combine: positional first, then a newline,
# then stdin). "Piped" is the file type, not the absence of a terminal: a pipe or
# a redirect is read to EOF, while a socket or a character device on fd 0 counts
# as no stdin at all. A parent that keeps its end of a socket open never sends
# EOF, and reading it blocked whole runs before their first sampling request; a
# prompt genuinely sent that way now costs a "no prompt" refusal instead. A read
# that has not finished in two seconds says so on stderr, so a slow producer can
# never again look like a slow model.
git diff | kloop --headless "review this diff"

# machine-readable event stream (reuses the native protocol's item events)
kloop --headless --json "fix the failing test" | jq -c 'select(.method=="item/started")'

# runaway guardrail for scripts; resume a session and run headless on it
kloop --headless --max-rounds 8 "keep going"
kloop -r 20260716-101500 --headless "and now write the tests"

# hermetic end-to-end demo, no key (great for CI)
kloop --mock --headless --json
```

- **Prompt = positional argument and/or piped stdin** (either alone, or both
  combined). Neither present is an error. `--headless` is a mode switch, not a
  value holder — the prompt never rides the flag itself (cc's shape). Because
  stdin is the prompt, a bare `--resume` (the numbered picker, which reads
  stdin) is rejected here; an explicit id, `-c`, and `--fork` all work.
- **Two output contracts.** Default (human): the final answer prints once to
  **stdout**, progress notes go to **stderr**, so `result=$(kloop --headless "…")`
  captures a clean result. `--json` (machine): every event is one NDJSON line on
  stdout — `turn/started`, `item/started|delta|completed`,
  `thread/background_task/updated`, `thread/scheduler/updated`,
  `thread/token_usage/updated`, `note`,
  `turn/completed` — the **exact same item vocabulary the native protocol server
  emits** (via one shared `project_event`), `thread_id` and all. One event
  vocabulary, two front-ends. Session notices (`[resumed session …]`,
  `[forked …]`) are diagnostics and go to stderr, so neither contract's stdout
  ever starts with a plain-text line.
- **Approval defaults to deny.** There is nobody at the keyboard, so any
  permission ask is auto-denied (fail-safe, like server mode's "reply lost =
  deny"). What never reaches the approver still runs: existing project grants,
  `--permission-mode bypass`, sandbox trust, and contained in-cwd file writes —
  a headless run edits its own working directory without a flag, the same way
  it already ran sandboxed bash.
- **Interactive control surfaces are absent.** Headless installs neither a
  `Questioner` nor detached Workflow lifecycle, so `ask_user_question`,
  `enter_plan_mode`, and `workflow` are not advertised. It never reads stdin
  for a model-generated dialog or manufactures a default answer; use plain,
  TUI, or a questions-capable native-protocol client for those flows.
- **Exit code** is `0` on a clean finish, `1` on error, interruption (Ctrl+C),
  or hitting `--max-rounds`. Without that explicit flag, headless uses the same
  unbounded turn loop as interactive/server mode. In human text mode, a
  refusal/filter/incomplete response or exhausted output-limit recovery still
  prints any usable assistant text once, reports the stable failure on stderr,
  and exits `1`; a valid empty EndTurn writes no placeholder line.
- The session persists to the same project store as every other mode, so a
  headless run is resumable (`--resume <id>`) and forkable afterward.
- **Scheduler shutdown.** After the main headless turn, kloop stops the scheduler before
  background task/shell shutdown. Session-only scheduled jobs disappear; durable jobs remain
  pending until their owner resumes in a questions-capable interactive frontend.

`--max-rounds` and `--json` are `--headless`-only; a bare prompt without it
is an error (interactive mode takes its input at the prompt). Not done (deferred, server
mode already covers the programmatic side): `--permission-prompt-tool`
delegation, `--input-format stream-json`, budget/goal guardrails,
`--output-schema`. See `docs/plan/33-exec-mode.md`.

`--help`, `-V`/`--version`, and `--list-sessions` are local fast paths: they
return before provider credential resolution, runtime loading, and MCP
connection. `--version` prints the same stamp the banner carries
(`kloop v0.1.0 (2319ea3)`, plan 161), so "which build is this" is answerable
without starting a session; `-v` is deliberately not an alias, leaving the
lowercase letter for a future verbose flag. They remain usable with a
missing key or malformed provider config. The headless, provider, and compaction
contract regressions added in Plan 84 use only local fixtures; the retired claw-code
snapshot is not a runtime dependency.

## Running

仓库根的 `Makefile` 包装工作区命令：`make` 构建 release，`make debug` 构建 debug，
`make test` 跑 workspace 的 debug 全量测试。提交验证按变更影响分级：纯说明、设计、计划
或开发约定修订，且不影响构建、运行或测试输入时，只核对文档内容、引用、状态与差异，
运行 `git diff --check`，暂存后再运行 `git diff --cached --check`，不编译、不跑测试。
源码、依赖、构建/运行配置、脚本、测试、夹具、快照、内置提示词或 skills 等运行时输入的
变更，提交前仍须 `make check` 全绿；被编译或加载的 Markdown 不属于纯文档，混合或
不确定影响的变更也走完整门禁。用户明确要求的额外验证另行执行。

`make check` 本身始终运行 fmt + clippy + debug 全量测试 + parity，不按文件类型自动跳过。
parity 对照本机语料校验 kloop 自己的原生报告，能发现单测仍绿的行为漂移；没有语料时跳过。
`make mock`、`make parity` 可单独运行，其余目标见 `make help`。这些命令都进入工作区所在的
`rust/` 执行；完整规则以根 `AGENTS.md` 为准。

`make test` 及包含它的 `make check` 需要在本机终端或经批准的外层执行沙箱之外运行。
测试包含真实 macOS 沙箱与进程集成，嵌套沙箱会导致 `sandbox_apply: Operation not permitted`，
PTY 还可能停在意外出现的沙箱升级审批上直到超时。这不是要求关闭 kloop 自身沙箱或放宽
测试断言；执行器需要审批时按权限规则申请，不能绕过审批。手动 release 测试同样需要
这个执行环境。

`make check-release` 是按需手动运行的检查：fmt + release clippy（workspace、全部 target
与 feature、`-D warnings`）+ workspace release 全量测试 + 同一条 parity；parity 的报告
生成仍使用自己的 debug 测试流程。`make test-release` 可单独跑 release 全量测试。
2026-10-10 用户因耗时决定将 release 检查从提交门禁分离，不自动追加运行。

`make install` puts the release binary in `$BINDIR` (default `~/.local/bin`;
override `PREFIX` or `BINDIR`) and, **only when `~/.kloop/config.toml` does not
exist**, copies `config/config-demo.toml` there — creating `~/.kloop` as 0700 and
the file as 0600, the modes kloop requires — then tells you to edit it before the
first run. An existing config is never read, rewritten or backed up: it holds this
machine's gateway and credential, so the install has nothing to say about it.
`make uninstall` removes the binary and leaves `~/.kloop` alone.

Building the workspace requires Rust 1.98 or newer and uses Rust edition
2024. The repository's `rust/rust-toolchain.toml` pins development to
Rust 1.98.1 with rustfmt and clippy, and since the CI matrix was removed that pin
is the only toolchain any gate runs on, so `rust-version` names the same minor
rather than an older floor nothing checks. 1.98 is also a hard floor on macOS 27:
before it, rustc's post-link strip (`rust-objcopy`, on by default in release)
could leave a Mach-O's LINKEDIT string pool 4-byte aligned, and macOS 27's dyld
refuses such an image — a release build then dies with `can't find crate for
<some>_macro` when the stripped proc-macro dylib will not load
(rust-lang/rust#158410). The terminal stack is
Ratatui 0.30.2 with its explicit `crossterm_0_29` integration, Crossterm 0.29.0
(`event-stream` retained), `unicode-width` 0.2.2, and
`unicode-segmentation` 1.13.3. The Unix-only real-binary PTY harness uses
vt100 0.16.2; portable-pty, vt100, tempfile, insta 1 (whole-screen baselines),
and its fixture wiremock remain dev edges rather than production or Windows
dependencies.

HTTP (providers, `web_fetch`/`web_search`, MCP over HTTP and its OAuth) goes
through reqwest 0.13 with rustls on the aws-lc-rs provider. Server certificates
are checked against the **operating system's trust store**
(`rustls-platform-verifier`), not a root list compiled into the binary: a CA the
machine already trusts (a corporate TLS-inspecting proxy's, say) works without
configuration, and a Linux host needs its system CA bundle installed. Proxies
still come only from the `HTTP(S)_PROXY`/`NO_PROXY` environment; reqwest's
`system-proxy` feature stays off, so macOS/Windows system proxy settings are not
read. The C parts of the build (QuickJS, tree-sitter, aws-lc) need a C compiler
for the target; on the usual targets none of them needs libclang or CMake.
x86_64 Windows is the exception for aws-lc: it wants NASM on `PATH`, or
`AWS_LC_SYS_PREBUILT_NASM=1` to link the assembly objects aws-lc ships instead
(ring, the provider before reqwest 0.13, needed neither).

```sh
# usage summary of every flag
cargo run -- --help

# keyless demo: scripted Mock provider exercises all five bets (plain output)
cargo run -- --mock

# The only automatically discovered TOML config is ~/.kloop/config.toml. It
# contains provider/model plus global permission deny/ask constraints, MCP, web,
# hooks, sandbox, agents, and codemode. Durable allow is separate user-private
# ProjectStore state. A cwd .kloop/config.toml is never read or merged; cwd
# remains the workspace anchor for project instructions, skills, tools,
# permissions, and sandbox paths.
#
# Daily provider route configuration lives in that process-global file. The
# directory must have no group/other access (kloop creates it as 0700), and the
# file must be mode 0600:
#
#   provider = "gw_router"           # this session's initial provider
#   system_prompt_file = 'system-prompt.md'   # optional, relative to ~/.kloop/
#
#   [providers.gw_router]
#   wire_api = "responses"             # responses | chat | messages
#   base_url = "https://example/v1"
#   auth_header = { Authorization = "Bearer ..." }   # or { x-api-key = "..." }
#   model = "gpt-5.6-sol"               # this provider's default model
#   models = ["gpt-5.6-sol", "gpt-5.6-mini"]   # optional; omitted = just `model`
#   context_window = 200000             # optional; what this gateway caps at
#   max_output_tokens = 128000          # optional; per-call output (see below)
#
#   [models."gpt-5.6-sol"]              # facts about the model, not settings
#   context_window = 272000
#   efforts = ["low", "high", "xhigh", "max"]
#
#   [models."claude-haiku-4-5"]         # a model whose only dial is a budget
#   thinking_budget = { low = 2048, high = 16384 }
#   max_output_tokens = 64000           # optional; the most one call may ask for
#
# auth_header is one credential written the way the endpoint reads it, not a bag
# of request headers: kloop sends exactly that spelling and nothing else. The two
# legal spellings are `x-api-key` and `Authorization: Bearer`, and both are valid
# on every wire_api — which header a gateway wants is the gateway's business, and
# the Messages wire has both in the wild. Writing two is an error. The set stays
# closed because everything downstream assumes one known secret: it is stripped
# out of provider-authored error text, and availability is whether a profile got
# a credential at all.
#
# Every configured profile declares a stable id, API family, default model, and
# ordered model allowlist. Unselected profiles may be unavailable because their
# credential is absent; they remain visible with a bounded availability code and
# are checked only when selected. No model discovery or credential editing occurs
# at runtime. kloop appends /v1/messages, /chat/completions, or /responses.

# The file is the whole of it (plan 172). No environment variable names a
# provider, a model, a base URL, a key or an effort — one file answers "what
# will this run talk to", so the answer cannot change with the shell that
# started it. A missing or empty ~/.kloop/config.toml is a startup error, not
# a fallback to ANTHROPIC_API_KEY.
#
# One thing crosses that line, in the other direction: `[env]` in the same file
# sets variables for this process and for every command it runs — a proxy, a CA
# bundle, whatever the machine needs. It is not a configuration source (nothing
# is read from it back into kloop's settings), and **a name written there wins
# over the same name in the environment**: one file decides what this run's
# environment is, for the same reason it decides everything else about the run.
# Names it leaves out are inherited untouched. `HOME` cannot be set there: the
# file was just read from it. A name containing '=' or NUL, and a value
# containing NUL, are startup errors (only the name is ever quoted); `set_var`
# would panic on them, and this table is applied before the runtime exists.
# A name written there also wins over the login
# shell's own export. Plan 223 在捕获后合并 `[env]` 的实际值，并在 shell 启动文件之后
# 再恢复一次，保持 `[env]` > 登录环境 > 继承环境。模型 shell 的密钥过滤、启动钩子
# 移除及 shell 自己派生的变量不受该覆盖规则改变。
#
# There is no scope above the profile for
# either model or effort: both belong to the provider that has to send them,
# and the profile's own `effort` seeds the session effort that /effort then
# owns. Only the spelling is checked at load: which levels a model takes is
# the model's own contract, stated in its own error.
# Provider/search keys are stripped from model-controlled shell environments.
#
# Reasoning is one knob: `effort` (profile key or /effort). How it
# reaches the wire is the model's business, not the user's. Most models take the
# level on `output_config.effort` and think adaptively; a model that reads a token
# budget instead declares `thinking_budget` in its `[models."<id>"]` table, one
# budget per level, and kloop renders the chosen level into that field and sends
# no effort field at all (those models reject one). A budget table's keys are also
# that model's accepted levels, so declaring both it and `efforts` is an error, and
# a model that takes no effort field at all is expressible for the first time.
# `effort = "none"` means "do no reasoning" everywhere, which on Messages is a
# disabled thinking field.
#
# On the Messages rail kloop sends `thinking: {"type": "adaptive"}` by default.
# Omitting the field is not neutral: several models read a missing `thinking` as
# "do not think at all", so a silent default would run them without reasoning
# while still paying for a configured effort.
#
# No provider key speaks about that field at all: it is derived from the rail, the
# model and the effort, so nothing in a profile can contradict the effort asked
# for. A gateway that cannot take the field would 400, loudly and with its
# endpoint named; a key for that case will be added when one turns up, not before.
#
# thinking_signature 仅用于 Messages，省略时为 "required"；config-demo 的 Messages
# profile 显式设为 "optional"。该值用于支持无签名 thinking 回放的网关，完成块将保留
# 并原样回传，包括中断后的部分历史。其他 provider 不继承此策略，已有签名不改写；
# 它不控制 thinking 请求字段。改回 required 后，重开会话记录新路由 revision，
# 请求视图过滤含无签名 thinking 消息的推理；原始历史保留，切回 optional 可恢复。
#
# prompt_cache 仅用于 Messages，默认开启：最后一个工具、system 块、最近两条消息
# 各占一个 cache_control 断点，总数不超过四个。每条消息只标最后一个可缓存的顶层块；
# thinking、redacted_thinking 和空文本不能承载断点，整条消息无合适块时不标记，也不
# 回填到更早消息。断点只注入发送视图，不写入历史，仍使用默认五分钟 ephemeral TTL。
# 两个消息断点随会话向前移动，为单个断点的有限回看窗口提供补充；实际命中由 usage
# 的 cache_read/cache_creation 计数确认。仅在网关拒绝该字段时关闭此开关。
# Cache reads are best-effort when a gateway changes upstream cache scopes.
# A miss is a normal result and does not trigger an error or retry. Validation
# covers requests, replay, and usage; consistent hits and savings are not guaranteed.
#
# Every call asks for an explicit output cap: predictive compaction needs a
# number to reserve against (at most 20,000 of it), and the request, that reserve
# and the reasoning-only error below all read the one number the route resolved
# for the attempt. On every rail reasoning is spent from that same budget —
# adaptive thinking on Messages included — so the cap has to hold both; at 32,768
# an xhigh round was measured spending all of it on reasoning with no answer.
# Undeclared, the rail default applies: 64,000 on Messages (the largest every model
# measured takes; Haiku 4.5 refuses 64,001) and 65,536 on Responses and Chat
# Completions. `max_output_tokens` may be declared on a provider (what the gateway
# gives) and in a model's table (what the model takes); both declared, the smaller
# wins, and either may raise the default, which is a guess and not a measurement.
# A budget-dialect model asks for 8,192 of answer room plus its budget, never past
# the cap, and startup refuses a budget that is not below the cap on any Messages
# provider that lists the model. The Chat rail writes the cap into `max_tokens` by
# default; official OpenAI reasoning models accept only `max_completion_tokens`
# and refuse the older name, while compat gateways usually know only `max_tokens`,
# so a chat profile selects the field with
# `output_cap_field = "max_completion_tokens"`. That key is refused on the other
# two rails, where the body field is not a choice.
#
# Stream guards are fixed provider-internal safety defaults, not user config:
# 300s response-header open, 15m per-chunk idle, 30m wall-clock, 10 MiB total
# response, 1 MiB per unfinished SSE frame, and 30s to read an error response
# body (already failed; it must not wait out the model-start budget). Anthropic requires message_stop;
# Responses requires response.completed/incomplete; Chat requires finish_reason
# ([DONE] only ends the transport). Complete frames and EOF residuals are strict
# UTF-8; malformed JSON, unknown semantic events, unclosed output items,
# unclosed message parts, missing final tool identity, and non-object arguments
# fail closed. Responses message/function_call item status remains required. A
# reasoning item may omit status on added/done (a production wire shape); when
# present, added must still say in_progress, while done accepts completed or
# incomplete: a response that runs out of output budget stamps incomplete on
# every item it emitted, including byte-complete function calls, so that status
# describes the response and not the item. Explicit null or any other value
# fails and names what it got, and an item reporting truncation under a
# completed response fails closed.
# The lifecycle frames (response.created/in_progress) are read for identity
# only: their status is never consumed downstream, so a missing key or an
# unfamiliar value there is not a violation, while the terminal frames still
# require it to tell completed from incomplete. Part-opening frames
# (*_part.added) may likewise omit their text/refusal field — an opening part
# holds nothing yet, every character arrives as a delta — but the closing .done
# twin still requires it, since that value is compared against the accumulated
# deltas. Reasoning parts go further and need no part frames at all: one wire
# opens every summary part but closes only the last, another streams raw
# reasoning_text deltas on a content_index that no content_part.added ever
# announced and closes nothing, so a reasoning part opens on whichever frame
# addresses it first and may never be closed. What verifies that channel is the
# item boundary — indices must be dense and each accumulated part must equal the
# final summary/content entry at its position — so an index the server never
# accounted for still fails, one frame later. Message parts keep both frames
# strictly, because their opening frame is what decides text vs refusal.
# Optional Agent/Program/Workflow string controls likewise expose the same
# non-empty ID/metadata constraints enforced by their strict runtime parsers;
# nullable options use null for omission, while an empty identity remains invalid.
# run_agent/run_program description likewise accepts omission/null or a bounded,
# single-line string containing at least one non-whitespace character; empty or
# whitespace-only labels still fail before any Agent/Program side effect.
# run_agent advertises agent_type only when custom types exist, as null or an
# enum of the configured names, and does not invent a general-purpose alias.
#
# Adapters publish only Text/Thinking/RedactedThinking/ToolUse blocks plus a
# mandatory typed outcome. EndTurn, ToolUse, output limits, refusal, filtering,
# and incomplete responses are distinct: only output limits enter bounded
# continuation; refusal/filter/incomplete never retry, fallback, or dispatch a
# tool. Continuation needs visible text to continue from: a round cut off at the
# output cap with none spent all of it reasoning, which the next request may not
# see (one gateway was measured not counting it as input), so asking again only
# redraws the round. It ends the turn instead, as its own error naming the cap,
# keeping whatever text earlier rounds produced. The answer is accumulated as
# segments: a round that follows a truncation nudge (or stream resume) appends
# to the last segment without a separator, any other round starts a new
# paragraph. A whitespace-only continuation is kept — it can be the space
# between two words split across a dropped stream. Success and error exits both
# return that accumulated text, so a tool round between the halves neither
# drops its own text nor rewrites the concatenation of the cut-off pieces. A truncated Responses terminal (incomplete_details.reason length or
# max_output_tokens — one event, two vendor spellings) is an output limit, and
# the complete tool calls such a response already emitted still dispatch as
# ToolUse, since truncation lands on item boundaries and those calls carry the
# whole argument contract; content_filter outranks them. ToolUse must agree
# bidirectionally with unique, valid tool blocks. A valid empty EndTurn creates
# no assistant history placeholder. Display items with partial text close as
# failed on stream error, while completed blocks stay
# completed; native protocol 1.0 keeps the existing item/completed method and
# carries that distinction in the item's status field. Core turn errors retain
# AssistantOutcome or ProviderFailure rather than recovering either from text.
# Assistant history binds reasoning to provider endpoint identity + API family +
# exact final wire model. Messages/Responses replay only an exact match; legacy,
# cross-provider/family/model reasoning fails before I/O, while Chat strips it.
# Responses 终态通过 `input_transformations` 回报的 reasoning 丢弃按原因记入会话诊断，跳过 `turn_boundary`。
# Native thread/read and event snapshots omit replay provenance and opaque bytes.
# Tool-call ids are the other thing a switch carries across (plan 207), and they
# are translated in the adapter, on the way out — never in history, the request
# view, rollout, tools, UI or request-reduction stubs, which all keep the id the
# minting provider sent. Only an id the target rail refuses is rewritten, as
# `{id with non-[A-Za-z0-9_-] as _, cut to 47}_{first 8 bytes of sha256(id), hex}`;
# measured, Messages refuses characters outside [A-Za-z0-9_-] (64 kept as a cap
# too, unmeasured), Responses refuses over 64 bytes, and Chat takes any id, so
# Chat translates nothing. The rewrite is a function of the id alone: a call and
# its result reach the same wire id independently, every request renders it the
# same way (the cached prefix survives), and a session that never switches sends
# the bytes it always did. Ids repeated across messages are left as they are —
# chat services number calls per turn, and no rail measured refused a repeat.
# Two different ids that would go out as one fail before I/O as a protocol error.
#
# The ignored native primitive evaluator accepts all three rails. Its Program
# contract uses two explicit client turns: the first returns a Durable Run ID,
# the second supplies that exact ID and byte-identical source. It still requires
# two outer run_program calls and only one journaled child Agent spawn; runtime
# never auto-resumes or promises exactly-once ordinary tool side effects.
# Responses must be selected explicitly and needs KLOOP_EFFORT so it actually
# produces and validates reasoning items. Its real-test watchdog defaults to 900s
# (300s on other rails) and can be overridden with
# KLOOP_REAL_EVALUATOR_TIMEOUT_SECS=60..3600. These variables are the TEST's
# input, not kloop's: the harness turns them into the ~/.kloop/config.toml it
# hands the child. Provide private OPENAI_* compatibility env without printing
# or committing it:
# KLOOP_PROVIDER=openai-responses KLOOP_EFFORT=high \
#   cargo test -p kloop --test real_agent_program_workflow \
#   real_agent_program_workflow_contract -- --exact --ignored --nocapture
# The cross-rail evaluator keeps both credentials in process memory (it does not
# write a temporary provider config) and runs Anthropic → Chat → Responses →
# Anthropic in one native session while checking route receipts, provenance,
# usage, Chat's no-reasoning history contract and public redaction:
# KLOOP_EFFORT=high cargo test -p kloop-server --test server \
#   real_three_rail_route_switch_contract -- --exact --ignored --nocapture

# line-based REPL instead of the TUI
cargo run -- --plain

# attach local images to the first user turn (repeatable) — see Image input
cargo run -- --image screenshot.png

# native agent protocol server on stdio (see Native agent protocol)
cargo run -- app-server            # alias: cargo run -- --serve
cargo run -- app-server --mock     # keyless: scripted provider behind the protocol

# sessions (-c = --continue, -r = --resume, mirroring cc)
cargo run -- --list-sessions   # this project's sessions, most recent first
cargo run -- --list-sessions --all   # every project on the machine
cargo run -- -c                # continue the most recent session (--continue)
cargo run -- -r                # pick a session from a numbered list (--resume)
cargo run -- -r <id>           # continue a specific session
cargo run -- --fork <id>#<seq> # branch off a session at line #<seq> (rewind)
cargo run -- --fork <id>       # branch off a session at its end

# MCP servers come from global ~/.kloop/config.toml — see MCP client above
# [mcp].defer_threshold = <n> tunes when MCP tool defs defer behind tool_search
# (default 30 total tools; lower it to exercise deferral with a small server,
# raise it to effectively disable)

# permissions: global constraints come from [permissions] in that same file;
# project approvals persist in ~/.kloop/projects/v1/<ProjectId>/permissions.json
# in-cwd file writes are contained and never ask; [permissions].ask =
# ["edit_file(**)"] brings a confirmation back for every edit
cargo run -- --permission-mode bypass              # 免审批，deny/敏感读写硬拦截仍生效

# OS sandbox (macOS Seatbelt; see OS sandbox above): [sandbox] enabled = false
# turns it off. This never disables Unix process groups or Windows Job Objects.
```

Interrupting a running turn patches history so it stays legal either way. In
the TUI, Esc interrupts once the composer is empty (while it is not, Esc is the
two-tap clear) and Ctrl+C (two taps) exits (see the TUI section). In
`--plain`, one Ctrl+C cancels any running operation, waits for that repair, and
then exits; `exit` and `/exit` also quit. As in a conventional line-based REPL,
an actual stdin EOF ends input, but it is not advertised as an application key.
One reader thread owns stdin for the whole front-end; the REPL prompt and the
approval/question prompts take lines from the same queue, so whichever asks at
that moment gets the line. A line typed at a prompt therefore answers it, and no
second reader can turn it into a message that reappears afterwards; a line typed
between turns waits for the next REPL prompt.
Every session is saved and resumable — see Session persistence above.

## Behavior evals

这是一份供人和 agent 执行、核对的 Markdown 协议，不是运行时功能；不会自动加载、
调度实验或强制执行。通用规则以本节为准，每次实验在对应 `docs/plan/` 文件的「实测协议」
中填写具体口径，跑完在同处补结果。方法来自 plan 204、209、216、220 的专项实测记录；
本协议的定稿没有重新运行这些实验。

### 观察范围与控制变量

- **触发点重放**：恢复到预定的消息或状态边界，只观察指定回复或动作。若只需判断模型的
  工具选择，就在执行前截住调用，不把拒绝后的再次选择算进同一个样本。首轮选对工具
  不能证明后续执行、后台作业收尾或端到端耗时正确。
- **完整任务验收**：从固定工作区和输入开始，执行到预定终点，用文件、测试、工具结果或
  状态判定完成情况。单 turn 可用 headless；追问、审批等交互使用具备对应能力的前端。
  不能为了统一执行器而悄悄删掉被测交互。
- 一次 A/B 比较只改变一个已声明的因素。固定输入、恢复边界、`provider_id/model`、rail、
  推理档位、输出上限、重试设置、工具清单、相关提示和环境；记录两臂源码版本、实际
  二进制身份及配置差异。提示或工具描述编译在二进制里时，两臂不能只靠换配置表示。
- 真实现场、重建夹具与新增用户提示必须区分。列出恢复了哪些会话、裁剪、压缩、后台
  作业或缓存状态，哪些无法恢复；不要将重新生成的系统环境称为事发时的完整快照。
  两臂各用独立状态副本，不能让一臂修改另一臂的后续输入。
- 被测因素必须真的触发。涉及模型输入的改动，正式采样前核对同一边界的实际请求，
  差异只能来自声明的因素，不能给 treatment 额外暗示；正式样本也记录核对结果。
  完整任务在分支后自然产生不同历史，不要求后续请求逐字相同。纯执行层改动则核对
  被测路径确实执行，不能机械要求两臂请求不同。

### 跑前固定口径

- 写清问题、主指标、评分依据及必要的副作用检查。优先用可检查的工具调用、文件、
  测试和状态判定，不以模型「我完成了」的自述代替验收。目标失败次数归零时，还要
  确认相关功能仍在、该做的动作仍发生；夹具要包含容易误触规则的对照情形。
- 先列出预定的 `(case, variant, run)` 样本，明确每臂样本数和配对关系。样本量按要回答
  的问题和预算预定，没有统一的题数、模型或「每臂三次」标准。三次冒烟不能自动升级
  成稳定性结论。
- 交替 A/B 与 B/A 顺序，预定并发、墙钟超时、最大轮次、重试口径、预算与停止规则。
  交替只能减轻顺序偏差，不能保证消除限流或缓存干扰；相关状态与异常仍需记录。
  会执行工具的实验还要说明权限、隔离和超时后的进程收尾方式。
- 探索与正式确认分开记，不把探索中成功的样本混进正式分母。不根据中途结果改变
  输入、评分、样本数或补算成功；调整后作为新一轮协议记录。提前停止时保留已发生
  的观测和未完成清单，不将其冒充预定实验已完成。

### 结果与证据边界

- 保留预定分母与逐样本身份，报告实际启动、可观察或可评分、未达目标、技术失败、
  缺失、重复与不可评分的计数。技术失败不能静默丢弃、补样成成功或伪装成模型低分；
  重试属于同一样本的哪些尝试按跑前口径记录，不能挑最有利的一次。
- 主指标的分母和技术失败处理在跑前写清。若报告「预定样本中达成目标的比例」，失败
  仍保留在分母，并另列原因；若另报可评分样本的通过率，必须同时给出完整预定计数，
  不得把条件通过率当成完整实验成功率。评分器崩溃是不可评分，不是任务做错。
- 配对按预定清单核对，每臂恰好一个有效观测才是完整对；缺失、重复或不可评分的对
  单列。只用完整对计算的差值必须明示实际覆盖，不得冒充全体预定样本的配对效果。
  不强搬「任一失败就不发布整集通过率」的框架政策，也不让残缺配对悄悄消失。
- 缺少 token、请求数或耗时等遥测时记「不可得」，不写零；报告成本时说明采样、压缩
  及子 agent 等统计边界。小样本中的零次失败不是保证，零差值或未显著不等于效果相同。
  区间或检验只能作为补充，结论须限定在实际模型、上下文、夹具和观察范围内。
- 原始请求、回复、会话、生成代码和凭据只留本机私有目录，不提交；plan 只记录不含
  敏感内容的方法、汇总与限制。本机证据位置与版本可另记在私有实验记录中，仓库里
  不写个人绝对路径或凭据。真实 API 的代理、key 和预算另向用户确认，不凭旧实验授权。
- 独立 HOME/工作区隔离状态，不等于密封环境；本机工具可能读到工作区外的内容，仅将
  评分器移到仓库外也不能证明被测者看不到。会执行工具的实验须声明这个边界，不能把
  bypass 权限或临时目录当作安全隔离。需要密封时另行设计、验证隔离，本协议不预选 Docker。

### 每次实验的记录模板

以下内容写进该任务的 plan，执行前填完前七项；本机私有输入仅写来源类别和恢复方法，
不复制原始捕获或凭据。跑完补后三项，不另造一套必须遵循的 JSON schema。

```text
问题与观察范围：要验证什么；触发点重放/完整任务；观察终点。
control / treatment：两臂版本与唯一被测差异。
输入与恢复边界：case、上下文来源、恢复状态、重建夹具及无法恢复的状态。
环境与参数：模型/rail、推理档位、输出上限、提示/工具、配置与隔离边界。
指标与评分依据：主指标、副作用检查、分母、技术失败及不可评分处理。
样本与执行规则：预定清单、数量、顺序、并发、超时/轮次、重试、预算与停止条件。
请求/路径核对：被测因素如何触发；预采样差异检查；正式样本如何核对。
实际计数与配对：逐样本结果、完整分母、失败原因、缺失/重复、配对覆盖、遥测边界。
协议偏离：探索与确认分开；中断、改动、重试及未完成项。
结论与限制：回答了什么、没有验证什么；不把局部选择写成端到端保证。
```

本节不新增执行器、脚本、题库或门禁目标。重复需求明确后，再为自动核对和汇总提取工具；
语言不预选 Rust，脚本也能接入测试门禁。任何工具化实现另行立项，不是本设计承诺的下一步。

## Verification

真实模型行为评测不属于 `make check`，按上面的「Behavior evals」协议单独开展；
确定性测试或文档门禁通过，不能代替真实模型效果证据。

`cargo test` runs the full workspace suite:

- **kloop-protocol** — wire-format contract (exact JSON shapes, `is_error`
  omission rule, role casing, serde round-trip).
- **kloop-provider** — history-translation unit tests plus wiremock HTTP
  contracts for Anthropic Messages, OpenAI Chat Completions, and OpenAI
  Responses: strict item/part/order/identity closure, typed semantic outcomes,
  delta/final-value agreement, usage capture, strict UTF-8 terminal tails,
  typed HTTP/timeout/protocol failures, overflow/throttle/quota
  classification, fixed transport and SSE caps, `x-should-retry` and the two
  retry-delay headers, fail-closed tool input, producer cancellation, and mid-stream
  death.
- **kloop-core** — every tool's execute path (output/exit capture, timeout
  kill, line numbering, parent-dir creation, edit ambiguity, offload id
  validation, depth guard), dispatch ordering + orphan patching +
  mid-execution cancel, history offload + usage-anchor math, compaction
  rebuild/failure-leaves-history-untouched/boundary pairing, and agent-loop
  end-to-end over the Mock provider: tool batching, predictive + reactive
  compaction, truncation continuation, retry/fallback, max-rounds,
  pre-cancelled abort, sub-agent round-trip, denied-tool-continues-turn;
  custom agent types (type lookup + unknown-type error listing, tool
  allowlist gating with the coordination exception, agent_type routing the
  sub-agent's system/model/filtered tools through the recorded request,
  dispatch rejecting a tool outside the allowlist, `[agents.<name>]` parsing
  with malformed-field rejection); shell analysis contracts (word-only
  parsing, quote/concatenation
  unwrapping, opaque-construct rejection, stream-only redirects kept parseable,
  固定输出显式保留且命令/目录两种授权缺一不可，动态/输入重定向仍 opaque，
  echo 退出码展开边界，日志规则跨会话复用与沙箱首跑跳过，`bash -c` unwrap, read-only option
  vetting, git option-injection, dangerous-through-wrappers); permission
  pipeline (deny-beats-allow-and-bypass, wrapper-stripped deny, bypass 全部工具免审批、
  manual safety checks, sensitive paths never cached, ask-rules-over-allow,
  contained-writes cwd boundary, glob rules, WorkspaceId-partitioned session cache,
  ProjectId identity and durable ProjectStore publication/RMW, legacy
  `[permissions].allow` rejection, opaque scripts cacheable for the
  session but never durable, `ConfirmRequest.preview` carrying a
  kind-tagged edit/write diff while other calls carry none and a plan exit
  carries `ConfirmPreview::Plan`); Windows shell contracts
  (Git for Windows layout discovery, conditional catalog, CreateProcessW
  suspended→Job assignment→resume fail-closed ordering, leader-exit/inherited-
  pipe cleanup, idempotent terminate, Drop and handle-count checks, fixed
  PowerShell EncodedCommand argv, PowerShell 7/5.1 native script/exit/error/
  large-output/descendant cases, and opaque permission truth table); change-preview generation
  (line-numbered added/deleted/changed lines, distant-hunk splitting,
  long-line clipping, modest diffs uncut vs the 500-line ceiling marker,
  write-file existing-vs-new-file
  previews, edit_file reading the file and applying the edit vs the
  two-string fallback); hook execution (all four points fire
  in order around a real turn, exit-2 pre_tool block becomes an is_error
  tool_result and the command never runs, blocked pre_turn prevents sampling,
  block reason stderr>stdout>status, non-2 exits fail open even on pre
  events, stdout-injection shape, stdin event JSON contract,
  timeout/spawn-failure fail open with warnings, matcher filtering, block
  short-circuits later hooks, exit 2 on post events only warns); rollout
  round-trip, envelope
  chain (ids link across restarts, no collisions), compacted marker replay,
  two-way pairing repair on resume, torn-tail physical truncation,
  unknown-field forward compatibility, 随机 ID 编码与排他创建撞名重试、会话写租约, and a full
  persist → restart → resume turn over the Mock provider; fork contracts
  (prefix copy with cross-file lineage and preserved timestamps, branches
  append independently, illegal cuts rejected with nearby legal points,
  cuts before/at a compacted marker replay each side, fork-of-a-fork,
  branches share the offload dir without clobbering); sandbox contracts
  (exact SBPL profile assembly and `-D` param list, workspace-derived root
  replacement across worktrees while preserving tmp/explicit extras, recursive
  private-state read/write denial, canonical/literal dedup, denial-detection
  table incl. the
  network-off DNS extension, `[no sandbox]` approval tag, auto-allow
  layering: contained calls skip asking while deny/safety/ask-rules
  outrank the sandbox; escalation-consent decision/mode mapping) plus
  macOS-only integration against the real `sandbox-run_program` (write
  inside/outside a writable root with the denial hint, protected subpath,
  no way out of the sandbox but the escalation (the removed
  `disable_sandbox` is an unknown field, rejected before the gate), real-seatbelt
  tests skipping themselves when nested, network denied where a bare run
  connects, background shell sandboxed with inherited-fd output, contained
  bash running with no approver present, the escalation loop re-running a
  denied command unsandboxed on approval and warning off retry when
  declined).
- **kloop-tui** — Ui/Approver→channel event contract (call order, confirm
  decision round-trip, dropped-reply-means-deny), App state folding (delta
  accumulation and splitting, tool status resolution by id, confirm queueing and
  keyboard capture, popup scroll keys with offset reset on advance,
  interrupt/quit commands, turn-end cleanup), and terminal-correct composer
  contracts: strong byte ranges, whole-grapheme cursor/edit/Delete over combining,
  ZWJ/skin-tone/flag/CJK input, one hard+soft visual-row layout for navigation,
  windowing, cursor projection and height, display-column goal preservation, exact
  completion ranges, stable paste-atom expansion/history/draft/steer behavior, and
  image atoms (placement, renumbering, history, restore). Pure rendering additionally covers grapheme-safe
  wrap/truncate, per-cell-kind lines, tool-row collapse, diff colors, live-chrome
  reservation, exact/narrow cursor bounds, and popup windowing through Ratatui
  `TestBackend`. TestBackend proves deterministic layout/composition and synthetic
  scrollback; it does not prove real terminal input or native scrollback retention.
- **kloop-server** — wire envelope contract (request/response/notification
  shapes, string-or-int ids, request-vs-approval-response disambiguation),
  plus duplex-driven exact native protocol 1.0 tests against the real serve loop:
  structured approval scopes, `accept_for_project`, protocol 2.0/`accept_always` rejection,
  delta streaming and completion, approval deny/allow
  round-trips (file provably not/created, the change `preview` reaching the
  client), parallel threads with no event
  cross-tagging and no same-second id collisions, busy-thread rejection,
  interrupt-while-pending-approval, protocol-error resilience, and sessions
  surviving a server restart (list/resume/re-run over the same files).
- **kloop-mcp** — wire-contract tests against an in-process mock MCP server
  on a duplex pipe: exact handshake JSON (initialize params + the id-less
  initialized notification), tools/list cursor pagination with whole-object
  schema passthrough, tools/call round-trip with content-block rendering,
  isError→Err and JSON-RPC-error→Err mapping, EOF fails pending requests,
  server-initiated requests refused with -32601 amid noise, concurrent
  calls routed by id. Streamable HTTP transport (plan 34) has wiremock
  contract tests: HTTP handshake + paginated tools/list echoing the
  `Mcp-Session-Id`/`MCP-Protocol-Version` headers, tools/call over an SSE
  response with an image block, bearer-header injection, 5xx retry then
  success, 401 terminal (no retry), and 404 session-expiry re-handshaking once.
  OAuth (plan 34b) is tested in `oauth.rs`: `WWW-Authenticate` parsing,
  path-aware discovery candidates, two-step discovery + DCR + token exchange
  over wiremock (verifier/resource sent, absolute `expires_at`), a real loopback
  callback (matching state, CSRF rejection, timeout), proactive + refresh-fail
  session behaviour, and full login end-to-end with a mock browser; the CLI's
  `mcp_auth.rs` covers the keyed 0600 token store. The transport's 401→refresh
  →replay is a `http.rs` test.
- **kloop-codemode** — the QuickJS engine in isolation: the async op bridge
  (a tool call returns a JS promise resolved from a Rust future), real
  concurrency proven with a 2-party barrier that a serial engine would
  deadlock, the `parallel` helper turning failures into null, `pipeline`'s
  per-item no-barrier flow (proven with a gate that would deadlock a
  per-stage barrier) plus its failure→null and stage-args contract, sandboxing
  (no fetch/require/process/console, import rejected), result coercion,
  program-error surfacing, and each resource limit (runaway-loop kill,
  cancellation, memory cap). Its core wiring (`tools::codemode`) tests the
  op layer re-entering the real permission gate (a denied tool refused
  inside the program while a read-only one passes), `agent()` spawning a
  real sub-agent, intermediate results staying off the result, `log()`
  streaming live to the UI (with the op's tool line ordered between two logs)
  while staying out of the result, and the TypeScript-API generation; an
  agent-level test drives one `run_program` tool_use over Mock and asserts the next
  request carries only the program's return value, never the content it read
  internally.
- **kloop (cli)** — argument parsing, UTC timestamp session ids (epoch,
  known dates, leap day), strict global deny/ask parsing with legacy allow
  rejection, private config/OAuth/ProjectStore I/O, per-ProjectId schema and
  lock-protected multi-process RMW, `[mcp.servers]`
  parsing (round-trip, malformed rejection), rule-safe name sanitization,
  and `[[hooks]]` parsing (round-trip, defaults, malformed rejection).
- **kloop TUI PTY (Unix only)** — `cargo test -p kloop --test tui_pty --
  --nocapture` launches the real default binary in a sealed `portable-pty`, serves
  deterministic loopback OpenAI-compatible SSE, answers the viewport's
  construction CPR (and can stop answering afterwards), and feeds raw output
  incrementally to a zero-history `vt100` parser. The suite covers
  boot/bracketed-paste/no alternate screen, shrink/grow resize without a second
  CPR, a grow-past-boot-height → commit → shrink that keeps the viewport on
  screen, ordered scroll-region→clear→repaint overflow facts, double-Ctrl+C
  restoration, exact UTF-8 input through grapheme edits, and three pure-layout
  scenarios (a markdown reply with a list and a code block, a tool call with its
  result, a result past the preview cap). Captured request projections exclude
  headers/Authorization and raw ANSI is bounded fail-closed. Seven tests also
  assert the whole settled screen against a checked-in `insta` baseline (plan
  149), 8 baselines in all, each bound to its own `rows×cols`: `stable_text()`
  emits size, cursor and screen text with the per-run noise normalized away —
  mock port and sandbox path by literal substitution, elapsed readouts by an
  anchored `<elapsed>` token (the turn-end rule is rebuilt to the width it
  occupies, so `0s` and `10s` produce the same line), the spinner frozen by
  `KLOOP_NO_ANIM`, the banner's build stamp pinned to `v0.0.0 (0000000)` by
  `KLOOP_VERSION` so a commit does not move every frame, and the workspace placed
  under `$HOME` so the banner prints a fixed-width `~/workspace` instead of a temp
  path that resizes its box. 整屏快照、提示/状态行计数与最终光标检查必须使用
  `wait_for_quiescent` 返回的同一个稳定帧；`wait_for` 只表示局部就绪，PTY 的读取片段
  可能先包含输入提示、后包含状态行，不能在等待静默之前做整屏完整性断言。
  两轮溢出与缩放测试都遵守这条约束，保留原有计数与快照，不靠放宽断言或重试掩盖错误。
  `cargo insta review` accepts an intended change.

One repository-wide invariant rides in the binary's integration tests, because it
belongs to no single crate: `doc_placement.rs` pins a doc comment to the item it
describes.

**There is no file-size gate.** Plan 176 built one — a per-file code-line ratchet
(`architecture-policy.toml` + `architecture-baseline.toml` +
`tests/architecture.rs`), 23 oversized files frozen at their current counts,
everything else capped at 800. Plan 187 deleted it. The ratchet failed in two
directions, not one: a file that **grew** past its frozen count failed the gate,
which was the point, but a file that **shrank** below it failed too, demanding a
`make arch-baseline` run and a baseline commit before the suite would go green.
The second half fired on exactly the work the ratchet was supposed to encourage,
and since plans 177–186 are a batch whose entire purpose is shrinking those 23
files, it was going to fire on every one of them. Module layering was never
policed either: Cargo enforces crate dependencies at compile time, and kloop has
no domain/app/adapter split to declare. File size is back to a review judgement
that AGENTS.md states and a reader applies — like every other style constraint in
this repository.

Beyond the suite: `cargo run -p kloop -- --mock` exercises six scripted
rounds. Plan 63 acceptance also runs the real stdio binary for an exact native
protocol 1.0 handshake and protocol 2.0 refusal, plus the Desktop companion's Bun,
production-build, Rust test/clippy/fmt gates. Those deterministic gates cover
Once/WorkspaceSession/Project wire decisions and persistence-failure behavior;
they do not claim a manual GUI click-through or native Windows runtime where it
was not run. Earlier real-key adapter runs cover offload round-trips,
mid-session predictive compaction, and truncation recovery.

There is no CI. The GitHub Actions workflow — a macOS/Linux/Windows matrix plus a
1.96.1 MSRV job — was deleted on 2026-09-22, at the user's call. Every run it ever
made had failed at the same step, locked all-target/all-feature workspace clippy
under `-D warnings`: the matrix asked for `+stable`, which had moved on to 1.98.1,
while the repository pinned 1.96.1, so the only thing the matrix reported was the
distance between its own toolchain and the project's (the 1.96.1 MSRV job beside
it stayed green throughout). `make check` on the developer's machine is now the
whole code-change gate, and it runs on macOS only. Documentation-only changes
follow the lighter checks described under Running. Composer/unit/render/TestBackend
correctness is cross-platform *code* — those suites carry no `cfg` — but nothing
executes it on Linux or Windows; the native Windows evidence on record comes from
a manual Windows 10 x64 run, from lifting a module into a scratch crate for a
`--target x86_64-pc-windows-msvc` check, and from whole-workspace
`cargo clippy --target x86_64-pc-windows-msvc` with a stand-in C compiler for that
triple (lesson 201 in `docs/plan/LESSONS.md`) — which type-checks every `cfg(windows)` line but
neither links nor runs anything. The real-binary TUI PTY
harness is `cfg(unix)` with Unix-only dev
dependencies: it proves CPR, input/resize, terminal mode sequences, and the
captured visible viewport on POSIX; a Windows skip/non-applicable build is not a
ConPTY execution pass. Its `vt100` screen has zero history and is deliberately not
used to claim DECSTBM/native scrollback retention or terminal-specific grapheme
shaping — TestBackend remains the synthetic scrollback oracle, and physical
Terminal.app/iTerm2 behavior is separate manual evidence. This test-only PTY does
not reopen Plan 30's production `write_stdin`/interactive-process decision.
Windows additionally keeps the Plan 61 file-safety gates and focused process-tree,
Bash, PowerShell, and permission selectors. The full exact-binary verifier remains
a pinned darwin-host check; Windows native tests do not create Claude Code Windows
parity evidence. On Windows, corpus-only still checks immutable fixture hashes,
normalization/tamper gates, generated matrix/pairs/bridges, cross-platform native
reports, and sensitive-data rules. POSIX descriptor/ctime/symlink/publication/PTY
self-tests and the Darwin-arm64-only Plan 59 report remain platform-gated rather
than being presented as Windows execution.

## Layout

Cargo workspace, ten crates; the main dependency graph remains a strict line up
to core, then two sibling frontends under the cli, with the MCP wire client, Web
network operations, and the QuickJS code-mode engine kept behind explicit seams.
The small `kloop-process-spawn` utility is shared by core/MCP/CLI/TUI for
process-wide child-creation serialization and owns the cross-platform child
process tree (process group on Unix, Job Object on Windows) that core's shells
and the MCP stdio transport both use
(protocol ← provider ← core ← {tui, server} ← cli; protocol ← mcp ← cli;
web ← cli; codemode ← core):

```
crates/protocol/    kloop-protocol — zero-dependency leaf
  src/lib.rs        canonical wire types (Anthropic Messages shape),
                    StreamEvent, Usage, ToolDef

crates/provider/    kloop-provider — the adapter seam; owns reqwest
  src/lib.rs        Provider enum + stream() dispatch; Mock with scripted turns
  src/failure.rs    typed provider failures + retry metadata
  src/stream.rs     single-terminal stream owner + open/read/size guards
  src/anthropic.rs  Anthropic native SSE adapter
  src/openai.rs     OpenAI-compat chat/completions translation
  src/responses.rs  OpenAI Responses translation
  src/tool_id.rs    tool-call ids as each rail will take them
  src/sse.rs        bounded incremental SSE parser

crates/process-spawn/ process-wide child-creation gate + owned process trees
  src/lib.rs        spawn/output helpers that take the Windows creation gate;
                    `resolve_program` (Windows: child cwd then the child's PATH,
                    `.exe` like `Command`) and the pure resolution rule
  src/process_tree/
    mod.rs          ProcessSpec/Child/Killer façade, piped stdin/stdout/stderr,
                    lifecycle tests
    batch.rs        cmd.exe command line for `.bat`/`.cmd` (second-pass
                    escaping: quotes doubled, trailing backslashes, `%` no-op;
                    verbatim `\\?\` paths converted, NUL rejected)
    unix.rs         process-group spawn, kill, reap, and residual checks
    windows.rs      suspended CreateProcessW, stdio handle list (including the
                    stdin pipe), Job Object RAII, descendant debugging; batch
                    scripts launch through cmd.exe with `batch.rs`'s command line

crates/core/        kloop-core — the agent, network-free
  src/config.rs     Config (construction is the caller's concern)
  src/history.rs    append-only history, record-time offloading,
                    context estimation, provider usage ledger ownership
  src/usage.rs      canonical per-response records + checked aggregate
  src/driver.rs     SessionDriver: one staged entry for messages, commands and
                    idle wakes, plus /clear, rewind, provider transactions,
                    the idle-inbox debt and session shutdown
  src/shell_env.rs   the user's login environment, captured once
  src/shell_programs.rs shell identities, `$SHELL`/override resolution, Windows trusted discovery
  src/tools/        the tool seam and the built-in tools
    mod.rs          catalog assembly, batched dispatch with hook+permission
                    gating; ToolSource seam for external (MCP) tools
    builtin.rs      the Builtin enum: every built-in tool once, with the
                    definition, gate, concurrency and read-only verdicts,
                    dispatch arm and panel title the compiler makes you
                    write for a new variant
    bash.rs         Bash 工具入口、前台执行与共用的 shell 启动配置；
                    有界管道读取只供前台使用，重导出原有后台接口
    bash/background.rs 会话级 BackgroundShells 注册表、监控与 Drop，
                    bash_output/stop_bash；复用父模块的启动配置与回收超时
    bash/testutil.rs 前台、后台测试共用的进程树、事件与沙箱夹具
    powershell.rs   foreground-only fixed EncodedCommand PowerShell executor
    fs.rs           read/write/edit file: what the tools mean — input parsing,
                    the mutation/commit pipeline, read qualification, paging.
                    Its only `#[cfg]` is the platform `mod` below
    fs/unix.rs      openat/NOFOLLOW opens, dev+inode identity, nlink, renameat
    fs/windows.rs   NtCreateFile below a retained handle, volume+128-bit file id,
                    FileRenameInformationEx, and the name rules only Windows has
    fs/fallback.rs  every platform primitive refused, so the pipeline above needs
                    no branch of its own
    web.rs          web_fetch/web_search agent contracts: names, descriptions,
                    input schemas (network execution stays in kloop-web)
    search.rs       grep/glob on the ripgrep crate family (gitignore-aware
                    walking, output modes, paging, clipping)
    subagent.rs         sub-agent spawning
    codemode.rs     the run_program tool: CoreBridge (re-enters the gate per op),
                    TypeScript API generation; engine is the codemode crate
  src/shell.rs      tree-sitter-bash word-only analysis, read-only and
                    dangerous classifiers, wrapper stripping
  src/shell/facts.rs 局部命令/重定向/正文事实与不确定上下文
  src/shell/word.rs 有引用状态的词片段与受限统一求值
  src/project.rs   machine-local ProjectId/WorkspaceId resolution
  src/git.rs       the one Git entry: -C, inherited repository env cleared, optional
                   hermetic global/system config
  src/permissions.rs 公开门面、完整权限管线、审批/升级与模式切换
  src/permissions/rule.rs 规则语言、解析与 allow/deny/ask 两个方向的匹配
  src/permissions/policy.rs 全局约束、项目策略、工作区会话状态与 epoch 发布
  src/permissions/facts.rs shell/路径事实、敏感读取、危险特征与路径豁免
  src/permissions/sensitive.rs 敏感名字的唯一名单（目录/rc/.env*）与 glob 拼写查询
  src/permissions/describe.rs 审批记忆载荷、拒绝说明与展示文案
  src/permissions/testutil.rs 策略与管线测试共用的项目存储夹具
  src/diff.rs       write/edit change previews for the approval prompt
  src/compact.rs    predictive threshold math + compaction rewrite
  src/context.rs    pure prompt assembly: system + env block + git snapshot,
                    instruction-file concatenation under a byte budget
  src/rollout.rs    JSONL 追加写入器、写租约、空会话清理与公开门面
  src/rollout/line.rs JSONL 行与信封、快照、错误的序列化表示
  src/rollout/validate.rs 完整行读取、格式/信封/provider 校验与单次解析重放
  src/rollout/sessions.rs 只读检查、恢复与配对修复、fork、摘要、目录查询与 id/path
  src/session_store.rs where transcripts and offload live: global, partitioned
                    by ProjectId, owner-only; hermetic cwd-local for --mock
  src/agent.rs      run_turn loop, retry/fallback/truncation recovery, Ui

crates/tui/         kloop-tui — the ratatui frontend; owns the terminal
  src/events.rs     AgentEvent + ChannelUi (Ui/Approver over channels)
  src/app.rs        pure state: transcript cells, interactions, completion routing
  src/composer.rs   byte/grapheme document, paste atoms, visual-row layout/history
  src/text_layout.rs shared grapheme boundaries, display columns, wrap/truncate
  src/clipboard.rs  typed OS clipboard image ingestion
  src/render.rs     pure cell→line/live-chrome layout and modal rendering
  src/lib.rs        terminal lifecycle, effective viewport, worker/event loop
                    (the worker projects SessionDriver reports onto the TUI)

crates/server/      kloop-server — native agent protocol frontend (JSON-RPC 2.0)
  src/wire.rs       envelopes + Event→notification projection (project_event)
  src/events.rs     generation-scoped event projection, recovery and snapshots
  src/lib.rs        serve/write loop、私有状态、握手、完整方法分发表与交互响应路由
  src/dto.rs        公开配置/发现 DTO 与注入回调，从 lib.rs 重导出
  src/params.rs     参数解析、会话运行时映射与错误分类
  src/methods.rs    仅声明 threads/query/turn 三个子模块
  src/methods/threads.rs 线程创建/恢复/fork、查询、事件同步与工作者启动
  src/methods/query.rs 配置/目录读取、作用域与 provider 切换入队
  src/methods/turn.rs turn 启动、条件 steering 与中断
  src/worker.rs     每线程 SessionDriver、操作串行化与 turn/命令/wake 投影
  src/thread_ui.rs  事件投影与审批/提问反向请求适配

crates/mcp/         kloop-mcp — MCP wire client, stdio + streamable HTTP + OAuth (protocol + reqwest)
  src/lib.rs        wire types, the Transport trait, and McpClient: handshake,
                    tools/list + resources pagination, tools/call validation
  src/stdio.rs      newline-delimited JSON-RPC over a child's stdio: reader
                    task, responses routed to pending requests by id, request
                    deadline shared by the write and the reply; the child is
                    spawned as a whole process tree so shutdown has no orphans,
                    with the configured PATH used to resolve a bare command
  src/http.rs       streamable HTTP transport: one POST per request,
                    Mcp-Session-Id sessions, re-handshake on 404, replay only
                    when the server cannot have run the operation
  src/sse.rs        incremental text/event-stream frame parser, resuming its
                    separator scan instead of restarting it every chunk
  src/oauth.rs      OAuth 2.1 — PKCE, discovery, registration, token refresh;
                    every request bounded, terminal vs transient rejections
  src/render.rs     MCP content array → tool_result text / ContentBlocks

crates/web/         kloop-web — web_fetch/web_search network operations (owns reqwest)
  src/lib.rs        fetch/search operation API + configured backend discovery
  src/fetch.rs      SSRF guard, redirect policy, caps, body handling
  src/html.rs       minimal HTML→text (no extra dependencies)
  src/search.rs     SearchBackend trait + Tavily/Brave implementations

crates/codemode/    kloop-codemode — the QuickJS engine for code mode (owns rquickjs)
  src/lib.rs        run_program: isolated async runtime, HostBridge seam,
                    the tools/agent/log/parallel prelude, resource limits

crates/cli/         kloop — the binary
  src/main.rs       进程/会话初始化与前端分派（TUI、plain、headless、server）；
                    保留 headless 的管道输入与单次 Ctrl+C watcher
  src/plain.rs      行式 REPL 与 --mock demo；会话级 Ctrl+C、单一 stdin 读者
                    （REPL 与审批/提问共用）、Inbox 唤醒、命令/turn 运行与退出清理
  src/ui.rs         StdoutUi、CliApprover 与 plain 交互呈现
  src/headless.rs   单 turn 输出与退出码契约
  src/args.rs       参数解析、版本串与会话选择（--continue、--resume、
                    --list-sessions [--all]）
  src/user_config.rs one global TOML read and strict root schema
  src/private_store.rs private I/O: atomic replace, directory durability,
                    reparse/symlink rejection, file locks. This file holds only
                    the four exported symbols and the checks every platform
                    shares; the OS lives entirely in the three files below
  src/private_store/unix.rs openat/NOFOLLOW below a directory descriptor
  src/private_store/windows.rs NtCreateFile + OBJ_DONT_REPARSE below a handle
  src/private_store/fallback.rs path-based walk; locking refused outright
  src/project_store.rs per-ProjectId allow-only policy schema and RMW
  src/startup.rs    typed runtime policy + frozen ShellPrograms snapshot and
                    cwd-bound Project/Session/Workspace wiring
  src/web.rs        [web] config + ToolSource adapter binding core contracts
                    to kloop-web network operations
  src/mcp.rs        MCP startup connection with degrade-to-warning and facade
  src/mcp/config.rs [mcp.servers] parsing, redacted transport Debug, namespacing
  src/mcp/lifecycle.rs readiness receipts, health monitor, process-level owner
  src/mcp/tools.rs  per-server ToolSource, runtime state, catalog and refresh
  src/mcp/resources.rs resource ToolSource: list, read, directory read
  src/mcp/testutil.rs shared duplex-server test fixture
  src/mcp_auth.rs   MCP OAuth: `kloop mcp login`, the 0600 token store,
                    connect-time OAuthSession build (plan 34b)
  src/context.rs    project-context IO: instruction-file discovery
                    (global + git root→cwd; main + .kloop/rules/*.md + local
                    override per dir; @import expansion), env, git snapshot
```
