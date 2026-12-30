# kloop 设计：会话持久化与会话驱动

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
`session`, `provider_route_*` and `goal` lines — **removes the file again when it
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
to, and no reader can recover past that. Persistence never takes the live
session down with it: the writer is dropped and the conversation continues in
memory only, while the agent loop hands the front end one warning note at the
next round or turn boundary — through the same `Ui` event stream as every other
note, because a bare stderr line would land in the middle of a repainted TUI.
The writes that return a value rather than a conversation line — route
receipts, runtime pins, request stubs — go through the same rule: a failed
append poisons the writer, so it is dropped and the error kept even when the
caller carries on (a rewind falling back to the branch's last recorded route, a
`/provider` switch that reports and returns). A refusal that touched nothing
(a route revision out of order) leaves the writer alone. Dropping the writer
also carries the file's next sequence into the in-memory counter: the
conversation continues *after* every line that did land, route receipts
included, because a message stamped inside an earlier route's interval is
refused on the next request and would strand the memory-only session too.
A command that rewrites the session outside the loop takes the warning itself,
since no boundary is guaranteed to follow: `/compact` folds it into its result,
the route commands (`/provider`, `/model`, `/effort`) fold it into their switch
error, a server-initiated switch emits it as a note beside its error response,
and `/rewind` reports both files among that rewind's notes — the old session
being left and the branch becoming live — each worded for the file that failed,
because one file failing says nothing about the other. A rewind that fails or is
cancelled after the old session already lost a write emits it through the `Ui`
before returning: the user stays on that session. One failed session says so
once, not once per later write. A
`provider_usage` line preserves
the actual model, operation (`sampling`, `compaction`, `branch_summary` or `goal_judgement`), and all four canonical
provider-reported categories (input, output, cache-read input, cache-creation
input). It is historical transcript data, separate from the resettable context
estimate and never enters provider replay, public display events, or snapshots.
Responses 的 `responses_reasoning_removals` 行记录终态回报的推理条目丢弃原因和计数，
以及实际 provider、模型、路由版本和请求用途。普通采样、压缩、回退摘要和目标判断都写在发起请求的会话，
即使没有用量报告也可记录。恢复对话时只读取该行的链式元数据，fork 保留其复制范围内的诊断。
The same append-only chain also carries recovery-only `session`
records (the canonical cwd and resolved model) and display `turn_terminal`
records (completed/max_rounds/aborted/stopped/error, positioned after a message index).
Every turn that happened writes exactly one, from the agent loop's own exits
rather than from a front end — including the exits that end a turn before its
first sampling request (a failed route initialization, a blocking pre-turn
hook, an unenforceable structured schema) — so a transcript always says why the
turn stopped; a slash-command line is not a model turn and records none. Neither does a turn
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
ignored test that replays the local corpus through the real gate). Replay
uses the current machine's shell discovery rules. Set `KLOOP_REPLAY_BASH`
to the recorded shell's absolute executable path when it differs. Prompts
withdrawn by a stop or cancel leave no line, and harness commands (`!cmd`, a
scheduled check) have no session channel and record nothing.

写消息时，History 先刷一次审批积压，再读取下一行序号。助手消息的来源序号与落盘行号因此一致。
在这次刷盘取走队列之后到达的审批记录留到下次写入。

A `goal` line (plan 334) carries the session's whole `/goal` after each change, or
`null` once it has none, so the last one in the file is the goal. It is not part
of the conversation. See **The goal loop** for what a reopened session does with it.

Every line carries an envelope — `id` (`{session}#{seq}`, no rand
dependency), `parent` (previous line's id, linked across resumed runs), `ts`
(unix ms). Within one file the chain is purely sequential; a forked file's
first line carries a cross-file parent (see Fork below). Unknown fields are
ignored on read (locked by test), so the format grows additively without a
version bump. A new line *type* is not additive in that sense: a binary older
than it refuses the whole file (`intact_lines` treats an unknown `type` as a
corrupt complete line), as happened with `tool_started`, `approval` and `goal`.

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
  as safe to act on. The live cancellation path (Ctrl+C) is not this: dispatch
  knows how far each call got and words its own results (plan 332, "Cancelled
  calls" in `tools.md`), and repair never sees a call that has one. A file written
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
claims its JSONL with that same create-new step, so it can neither truncate nor
share an existing transcript. The claim only covers one project's directory,
while the server looks a thread id up in every project; the random token in the
id is what keeps it unique across projects and processes. An existing session
must be named exactly as its file is: on a case-insensitive filesystem another
casing would open the same transcript, but scheduled jobs match their session id
as a string and would silently stay behind, so that spelling is refused.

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

Session ids are a UTC timestamp plus a random token
(`YYYYMMDD-HHMMSS-<token>`, no chrono dependency);
`--resume` picks the most recently modified session, `--resume
<id>` a specific one, `--list-sessions` shows this project's sessions and
`--list-sessions --all` every project's. Every fork — CLI `--fork`, rewind, and the
server's `thread/fork` — derives its id from the temporary staged file so it
stays out of listings until publication; those ids are
`YYYYMMDD-HHMMSS-fork-<token>` with a random token.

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
were pinned at `thread/start`; a rollout without this metadata is refused on
`thread/resume` rather than migrated. The lifecycle methods accept only the
parameters they read — `thread/start`: `cwd`, `model`, `provider_id`;
`thread/resume`: `thread_id`; `thread/fork`: `thread_id`, `cut` — and refuse an
unknown key like the query methods do.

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
  independently. Context anchors still reset and re-anchor after the fork;
- a `goal` line is copied empty, not dropped, because lines name each other by
  position: a fork has no goal. A rewind stays in the user's session, so the
  driver writes its goal into the branch's file.

Every fork copies through one staged path: the source's format version,
envelope chain and provider timeline are validated before rewriting envelopes;
the copy is written under a temporary name with the new writer's lease already
held, recovered there, and only then published under its session id. A dormant
source is read under its own lease during the copy; a live source is read
through the lease its caller already holds (rewind) or gated so its turn cannot
interleave (server). A failure anywhere before publication leaves no file in
the sessions directory for `--continue` or `thread/list` to pick up, and no
other process can claim the fork in the gap between writing and opening it. The staged inode's handle is kept from staging: publication verifies the temp
path still names that same regular file before renaming, and a mismatch fails
instead of publishing whatever now sits at the path. If publication fails, or
an unpublised fork is dropped (cancel or a memory-only branch), cleanup goes
through that handle and never unlinks a temp path that may now name another
file; in a read-only directory where the `.tmp` cannot be unlinked, its
contents are cleared instead so no complete staged transcript remains.
`--fork` is refused for a source in an unsupported format version rather than
copying it under the current version.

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
picker's points are exactly the cuts a fork accepts, so a selection can
never be rejected. The branch and its successor Config are prepared before the
old session is touched; the staged branch is published before the old session
is retired, so a cancelled rewind or a failed prepare/publish leaves the old
session running and nothing published (a failed publish also shuts down the
prepared successor's scheduler). A branch whose write failed has lost its
writer and lease and is kept in memory only rather than published, so no other
process can claim its session id while this one continues under it; its
successor scheduler keeps the durable store but disables durable jobs, so it
cannot create jobs that would be unreachable without a transcript; a later
`/clear` starts a real session and re-enables the same store. Rewind is idle-only — a running turn owns History (Ctrl+C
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
the whole rewind (the staged branch is dropped, nothing else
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

**The goal loop** (plan 334) lives here too, so no front-end has a
loop of its own. The driver holds at most one `Goal`; `/goal` only parses, and
the driver carries the action out. After a turn, still inside `dispatch`, so the
front-end is busy and the same key interrupts it:

- a turn that ended any way but `Completed` pauses the goal without judging it. An ordinary message to a paused goal runs that one turn and nothing more;
- while a background agent, program or workflow is still going to deliver,
  judging waits: that delivery starts a turn, and that turn is judged. One that was
  asked to stop never delivers, so it does not count. Neither does a background
  shell, since a dev server may never exit; the continuation lists their ids. A
  goal at its `--max-turns` limit does not wait: it is judged at once and pauses
  if it is not met, or results that arrive one by one would carry it past the limit.
  An interrupt while a post_turn hook ran pauses it as well;
- a goal with a check command runs it (`tools::run_goal_check`, the same gate and
  foreground run as a `bash` call, 600s limit, timeout counts as failing). Exit 0
  is met, and no model is asked. A check that was refused, blocked by the sandbox
  or interrupted says nothing about the goal, so it pauses. An interrupt that comes
  once the command has exited starts no turn either, but a goal found met is met;
- any other goal is judged by a separate request (`goal/judge.rs`, below);
- met drops the goal. Not met pushes one `InboxItem::Goal`, and the existing
  idle-inbox path starts the next turn;
- two judged turns in a row without a tool call pause it, and so does the
  `--max-turns` limit. There is no default limit. Both limits, and any pause, stop
  only the turns the goal starts: a background result that arrives later still gets
  the ordinary turn it gets without a goal, and the goal neither judges
  that turn nor continues it.

**The judge** is the session's own provider, model and effort, asked beside the
conversation: its own system prompt, no tools, and nothing recorded as a message.
It shares the summary request's path (`compact::sample_side_request`: transient
retry, shrink on overflow) and its cost goes on the ledger as
`UsageOperation::GoalJudgement`. It reads the messages since the last judgement
(`History::since`; after a compaction, the whole rewritten conversation), at most
their newest ~30,000 estimated tokens, plus the reason that judgement gave. That
reason is why the older messages are not needed: a judge has to name everything
still missing, and the next one takes what was not named as done. The verdicts are
`met`, `not_met`, `impossible` (the goal is dropped, with the reason) and
`limit_reached`: a limit written into the goal, such as "or stop after 20 turns",
is used up, which pauses it. The judge is told the turn count but not the time, so
a limit in hours does not work. An answer that is no verdict is asked for once
more; that, a failed request or an interrupt pauses the goal and never counts as
met. `/goal resume` asks no judge first, because the conversation says no more than
when the goal paused.

The continuation repeats the whole goal (at most 4,000 characters), the turn
number and what was found: the last 8,000 characters of the check's output, or the
judge's reason. A run captures the first 1 MiB of each stream, so past that the end is
the end of what was captured, and the message says how much was not. So compaction cannot lose the goal. It is persisted as `Injected::Goal { turn }`, not as the user's
words. Pausing, clearing or replacing a goal withdraws the one still queued.
Words the user queued meanwhile are ahead of it. `/clear` starts a session without
the goal; the one it left keeps it. Rewind pauses the goal and forgets what was
allowed and what was judged. Headless does not parse `/goal` yet.

**A reopened session has its goal paused**, whatever it was doing when the file
ended, and runs nothing until `/goal resume`: opening an old session must not
start commands or requests. A note says so in every interactive front-end. The
turn count, the reason for the pause and the last result come back. A `goal` line
that could not be written is reported at once, as there may be no later turn to do it. What the user
allowed for the check does not, so it is asked again. The judge goes on from the
messages after its last judgement: a `goal` line says whether everything above it
had been judged, and replay counts messages from there. A compaction or a pairing
repair after it moves those counts, and the next judgement then reads the whole
conversation, within its usual limit.

The driver reports the state as `Event::GoalUpdated` whenever it changes: set,
going on to the next turn (or waiting for background work), paused, ended. A pause
says who caused it, the user or kloop, because only the second is news to them. The TUI
draws its goal row and picks its alerts from this (`tui.md`); the words still
arrive as notes, which is all plain and the server show.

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
