# kloop 设计：skills、slash 命令与 hooks

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
  entirely; `/effort unset` sends no effort field at all. The command has one
  implementation: the server's idle `/provider` transaction runs the same
  parser, target-model effort check, and wording as the local REPL.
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
- `/goal [--check "<command>"] [--max-turns N] <goal>` — keep starting turns until
  the goal is met (plan 334). The model doing the work has no way to declare that.
  By default a separate request to the session's model decides after every turn
  from what the session shows, so a limit can be part of the text ("or stop after
  20 turns"). `--check` is for a goal that is exactly "this command passes": the
  exit status decides and no request is made, so the text sets no limit there and
  `--max-turns` does. It counts every turn that completes while the goal is active,
  the ones the user starts included, and none after the goal paused. Options come first; the rest is the goal as typed, sent as
  the user's message of the first turn. The value of `--check` may be quoted: only
  `\"` and `\\` are escapes inside double quotes, single quotes are literal, and
  `--` ends the options. A check runs once before the goal is set, and a command
  that already passes, cannot run (exit 126/127) or is refused sets nothing and
  leaves an existing goal alone: it would call any first turn a success. `/goal`
  shows the goal, its state, turn count and last result; `/goal resume` restarts
  the limits and, for a check, runs it first, so work finished by hand is noticed;
  `/goal clear` drops it, and so do `stop`, `off` and `cancel`, which as a whole
  goal would only be a mistake. A goal's turns run back to back, so in the TUI
  interrupt first, then type `/goal clear`. A session that is reopened has its goal
  paused until `/goal resume`. The loop and the judge are described in
  `sessions.md`, "Session driver".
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
warning, never an error. Discovery stats each file before opening it, so an
existing link to a device or FIFO is normally rejected without an open. A
regular file is then opened with `O_NONBLOCK | O_NOCTTY` on Unix and `fstat`ed
again; a target swapped in between the stat and the open can still be opened,
but it is not read, and `O_NOCTTY` keeps it from acquiring the controlling
terminal. Reads are bounded to 256 KiB. A FIFO, a link to a device, an oversized
file, or non-UTF-8 content warns and is skipped; a skill directory without a
`SKILL.md` stays silently absent. This matters for `--headless` / `--serve`,
which read project files before any interactive trust question.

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
  `allowed-tools` restricts its tool set (a YAML list or space/comma string whose
  scope qualifiers such as `Bash(git log:*)` stay whole; matched quotes in a
  Bash/PowerShell scope (case-insensitive, so native `bash` too) protect literal
  parentheses, while apostrophes in path scopes like `Read(./O'Reilly.md)` stay
  path characters; cc tool names like
  `Read`/`Bash` are mapped to kloop's, kloop-native and MCP names pass through)
  — a capability limit, not a permission grant, so the tools still face the gate. 名字没有对应工具时（cc 独有的工具、拼写错误）启动 fork 会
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
skips discovery entirely. Command files go through the same guarded read as
`SKILL.md`: a non-regular or over-256-KiB `*.md` warns and is skipped.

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
- **`@file`** — 解析到可读文件后，将内容附在提示末尾，原文保留。与 TUI 共用
  `kloop_core::mention::mention_ranges` 识别起止位置，所以 `请看@docs/README和@b.rs` 能扫描到两个路径，
  `assets/logo-图标@2x.png`、`assets/logo.图标@2x.png`、`a@b.com`、`https://x/@docs`、`\@`、`@@`、`$@`
  保留为普通文本。单独的数字编号后接点号时可引出提及，例如 `1.请看@src/main.rs`。
  连接词/「的」规则与路径同形时按正文优先。例如 `assets/Makefile和@2x.md` 会被提取为 `2x.md`，并在
  工作目录下查找。若该文件存在、权限允许且能读出文本，内容会误附进提示。路径包含 Unicode 字母数字与
  `._-/+\@`，成对括号保留，未配对
  闭合符、空白与 CJK 句读结束；`(@app/(auth)/login.tsx)`、`@docs/设计.md`、`@src/c++/a.cc` 取完整路径。
  同一个词里，中文正文引出下一个提及（`@a.rs并参考@b.rs`）时在正文前结束前一个提及。空白结束路径，
  后续内容不能改变前一个提及，例如 `@docs/README中文 @b.rs` 取两个完整路径。要在路径后接正文时，可以写
  `@a.rs 并参考 @b.rs` 或 `(@a.rs)并参考 @b.rs`。路径内部点号后的 CJK 扩展名（`@assets/logo.图标@2x.png`）保持完整。
  `read_path_blocked` 执行拒绝规则和敏感路径检查（plan 31）。被阻止的文件只附提示，找不到对应文件的
  提及保持原样。读取在线程池中进行，最多读取 100 KB 加几个字节用于检查 UTF-8 边界，附加内容最多
  100 KB。上限以后的二进制字节不会使前面的文本失效。

Both trigger paths expand injections on the same body: the user's `/name` and a
model-activated skill (the `skill` tool). Because a `!cmd` always faces the bash
gate, "the model picked a skill that runs a command" is gated exactly like the
model calling bash directly — a `fork` skill expands before forking, so its
sub-agent sees the resolved output. (kloop has no remote/MCP skills, so cc's
"never run an MCP skill's `!cmd`" carve-out has no analogue.)

`context: fork` 在正文展开完成后、创建子 agent 前复查停止和取消。最后一条 `!cmd` 的沙箱升级收到 No 时，
Bash 返回沙箱内的命令结果并停止回合。skill 此时报告子 agent 没有启动，`subagent_start` hook 也不运行。

**Not done** (deferred): `allowed-tools` frontmatter pre-authorizing a command's
own `!cmd`; `@file#Lstart-end` line ranges and `@~/…` home expansion;
subdirectory `namespace:command`; commands entering the model catalog. See
`docs/plan/36-custom-commands.md`.
