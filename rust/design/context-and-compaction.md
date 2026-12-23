# kloop 设计：上下文、压缩与中途注入

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
provider still gets to refuse. At startup, each profile's configured `effort`
is checked against its default model's list. Other models in the allowlist can
declare their own levels. When a route needs a configured effort, it takes
that level if the target model allows it and uses `unset` otherwise. `/effort`
checks the model selected for the session.
An empty array is rejected rather than read as "supports nothing" — write
`["none"]` for that. **A declared list means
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
**superseded** (a later successful read whose displayed lines cover its own) —
a still-valid read is never stubbed. Both spans come from each result's line
numbering, never from the call's arguments: `read_file` accepts string and
float numbers, treats `limit: 0` as the whole file, and the arguments say
nothing about character-budget truncation, so they cannot stand in for what
was shown. A result that carries no numbering (a notebook's cells, a line cut
inside itself) can still be stubbed once an edit makes it stale — only the
path matters there — but its stub omits the line range, and it neither
supersedes nor is superseded by another read. Ranges are computed once while
the view is indexed, so comparing every pair of reads never rescans their
text. 请求瘦身按历史中 `enter_worktree` 和 `exit_worktree` 的调用顺序划界，包括 `call_tool` 包装的调用。
同轮工具也可能跨界，失败或中断的调用同样划界。跨界且任一路径为相对路径时保留原读取，两个绝对路径仍可比较。
`grep`/`glob` and `bash`/`powershell`/`bash_output`
over 3000 chars at age ≥ 2; anything not built in (MCP, web) and `call_tool`
over 1500 chars at age ≥ 3; a failed call of any of these at age ≥ 4. Age is
the number of assistant messages after the result, so parallel calls share it.
Everything else — `skill`, sub-agent results, answers, edits' own results,
image-bearing results, offload previews — is never touched. Validity is judged
**from history alone**, never the disk, so resume re-derives the same answer;
external changes are `remind_changed_reads`' job. Each stub keeps what lets the
model continue without the original (read: path, its displayed line range when
it has one, size, why; search: up to 20 file names and the line count; shell:
the last 20
lines ≤ 1500 chars; external: the first 500 chars) and points at the original,
written through the offload store's `off-*.txt` naming so the
permission/sandbox exemption above covers it. A stub is a pure function of the
result and the call — nothing time-relative in it. If the original cannot be
written the result goes out whole, as with the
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
