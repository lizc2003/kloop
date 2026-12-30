# kloop 设计：运行、headless、行为评测、验证与目录布局

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
# connect lazily when selected. No model discovery or credential editing occurs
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
# owns. Its spelling is checked at load. `efforts` and `thinking_budget` are mutually
# exclusive — declaring both is a parse error. A model with `efforts` accepts
# exactly that list; a model with `thinking_budget` accepts its budget keys
# plus `none` (which renders as disabled thinking on Messages). At startup,
# each profile's `effort` is checked against the declared levels of its default
# model. When opening, switching to, or restoring a route, kloop applies a
# profile's effort only if the selected model allows it. An incompatible
# configured level becomes `unset` and the request omits the effort field.
# Models declaring neither leave the answer to the provider's own error.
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
# fail closed. Chat parsing is the exception on structure that carries no
# semantics (aligned with pi): unknown keys are ignored (gateway extensions such
# as Gemini's `extra_content`), `null` reads as absent at every level including inside
# tool calls, frames without a choice are skipped, a choice may omit its index
# or delta, and a tool call without a wire index joins by id. An index-less call
# keeps its absolute arrival slot and the indexed calls fill the remaining slots
# in wire-index order (core batches execution in block order), so a later lower
# index may still run before an index-less call; a new index for a known id binds
# to that call. z.ai's `model_context_window_exceeded` and `sensitive` finish
# reasons map to the context-window output limit and a filtered response; the
# former with no text or tool call is a context overflow. Whitespace counts as
# text there: it has already streamed and core replays streamed text. An
# `event: error` frame may carry a bare error object without the
# `{"error": ...}` wrapper. Known semantic
# fields are still type-checked and named when they fail. The three reasoning
# spellings (`reasoning_content`, `reasoning`, `reasoning_text`) take the first
# non-empty one in that order. `reasoning_details` must be an array and
# `reasoning_opaque` a string; a details entry of an unknown type is skipped. Both
# only feed the replay signature (Chat reasoning replay, foundations.md) and,
# like text, may not arrive after finish_reason. Responses
# message/function_call item status remains required. A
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
# exact final wire model. All three rails replay only an exact match (the route
# revision is not compared); legacy, cross-provider/family/model reasoning fails
# before I/O. Chat additionally replays only thinking whose signature records a
# Chat source, and the request view strips the rest (plan 324).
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
# usage, that the Chat turn left no reasoning (the run assumes a non-reasoning
# chat model; its continuity expectations depend on it) and public redaction:
# KLOOP_EFFORT=high cargo test -p kloop-server --test server \
#   real_three_rail_route_switch_contract -- --exact --ignored --nocapture

# line-based REPL instead of the TUI
cargo run -- --plain

# attach local images to the first user turn (repeatable) — see Image input
cargo run -- --image screenshot.png

# native agent protocol server on stdio (see Native agent protocol)
cargo run -- app-server            # alias: cargo run -- --serve
cargo run -- app-server --mock     # keyless: scripted provider per thread behind the protocol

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
  Servers without a handshake (plan 335) are covered by `tests/modern.rs` over
  both transports, including that a handshake server sees the same requests as
  before.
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
                    `resolve_program` (Windows: a bare name comes only from the
                    child's PATH, PATHEXT filtered to `.com`/`.exe`/`.bat`/`.cmd`;
                    empty entries and entries that cannot be made absolute are
                    skipped, rooted entries are made explicit against the child
                    cwd, relative entries resolve against it, and a path with a
                    separator stays relative to it. Unix keeps the bare name for
                    the spawner's `execvp`, which searches the child PATH and
                    continues past EACCES or a missing interpreter) and the pure
                    resolution rule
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
                    and `NoDefaultCurrentDirectoryInExePath` to disable cmd's
                    implicit cwd search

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
                    and the configured or inherited PATH is filtered to absolute
                    entries in order for both bare command resolution and the
                    child process. Windows makes rooted entries explicit against
                    the child cwd; Unix falls back to `/usr/bin:/bin` when
                    nothing absolute remains, since an unset or empty PATH can
                    make Bash and execvp search the current directory
  src/http.rs       streamable HTTP transport: one POST per request,
                    Mcp-Session-Id sessions, re-handshake on 404, replay only
                    when the server cannot have run the operation
  src/modern.rs     the handshake-free revision (2026-07-28): per-request
                    metadata, parameter headers, results that are not final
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
  src/private_store.rs private I/O: the directory walk, path wrappers and
                    lock guard; atomic replace, directory durability,
                    reparse/symlink rejection. Platform files implement only
                    the `*_at` primitives below
  src/private_store/unix.rs openat/NOFOLLOW below a directory descriptor
  src/private_store/windows.rs NtCreateFile + OBJ_DONT_REPARSE below a handle
  src/private_store/fallback.rs path-based walk; File::lock reports unsupported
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
