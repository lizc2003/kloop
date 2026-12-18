# kloop 设计：子 agent、code mode、workflow、调度与 todo

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
deliver only once. The lock is `std::fs::File::lock` on the opened lock file, released
when that handle closes. A late durable one-shot remains pending in a headless run or a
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
never touches the disk. A store read that fails does not park the worker:
session jobs still arm the timer from the in-memory registry, the durable half
stays fail-closed (nothing is claimed while the store cannot be read), and the
store is retried on the poll interval, so durable jobs resume by themselves once
it is readable again instead of waiting for the next create or delete. When it
does poll, the interval is fifteen seconds, which bounds only how soon a job
written by a second runtime of the same session is noticed — single delivery is
the store lock's job, not the interval's — and stays well under the one minute
past which a claim would count as missed and need the user's confirmation.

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
callback fails closed because it has no topology-stable resume identity. The
check is a count of live helper callbacks, so it also rejects a top-level call
made while a helper was started but not awaited: across an `await`, JS cannot
tell a root continuation from a callback continuation. Await the helper
(`await parallel(...)`, `await pipeline(...)`) before returning to top-level
calls. Global `agent()` remains available before/after helpers and for top-level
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
Program or Workflow cannot start one more child. Foreground Program passes its
turn's approval stop to the engine. Background Program and Workflow pass their
own. When the root promise settles, the engine stops accepting host calls and
drives dispatched calls through completion before publishing the outcome. This
includes calls the script invoked without awaiting. An approval No during this
interval stops the run. Calls attempted after approval stop suspend at the next
await, and the engine ends a suspended script when the in-flight calls are done.
JavaScript that keeps running after a stop gets one bounded interval using the
existing CPU-burst limit. Orchestration limits are:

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
later message, so a long fan-out/migration does not hold up the turn. If a No
inside the program cancels its own stop, the host ends it cancelled (even when
the script returned normally after parallel/pipeline swallowed the child error)
and reinjects a stop reason instead of the script's value. Oversized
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

**Journal resume v4**: every new Program run atomically persists the original
`source.js` and a versioned manifest before any worker starts. Resume first
validates the Program namespace/run ID and requires byte-identical source; a
changed source or a run without the source contract fails before opening the
journal or spawning an agent. Each completed live `agent()` is stored as a
structured record containing its topology call ID, complete prompt/options JSON,
result, and its validated private child-execution receipt in
`.kloop/program-runs/<run-id>/journal-v4.jsonl`. Top-level calls use a root ordinal;
scoped helper calls include helper/branch/item/stage and local ordinal. A hit
requires both identity and complete input, so opposite future completion orders
and repeated prompts cannot cross-wire results. Journal v1/v2/v3 and future-version
entries are safe cache misses; there is no migration or dual-write path. Each
journal version owns a separate file (`journal.jsonl` held v3), so superseded
entries never consume the current version's 16 MiB write budget. A
missing or invalid receipt on an otherwise valid v4 result remains unavailable
audit evidence rather than becoming a cache key or execution checkpoint. Each
record is appended as one JSONL line and fsynced, so the file grows linearly
with completed calls instead of being rewritten (and fsynced twice) every time,
and a later line for the same topology ID wins on reopen. Only finished
`agent()` calls are journaled: a child the user stopped with a No still returns
its framed text to the script, but it is not recorded, so a resume runs it live
instead of replaying an unfinished child. A round-limit partial result is
journaled because it is what the child produced. Appends share the run-file byte cap: the first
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
process, module import, `Date.now()`, `performance.now()`, or randomness in this
runtime profile. The raw agent/log/phase functions are captured privately and
removed before script execution. Workflow code controls deterministic topology;
each child `agent()`
still re-enters the ordinary sub-agent runner and every child tool call still
passes the normal catalog → hook → permission → sandbox → executor chain.
Concurrent callbacks use `scope.agent` and propagate nested helpers through that
scope, exactly as in Program. `parallel` is a barrier and `pipeline` is
per-item/no-stage-barrier. `phase()` updates display-only background detail and
`log()` emits live notes; neither is a checkpoint, transaction, idempotency, or
exactly-once boundary, and neither changes the return value.

Preparation walks the script parse tree iteratively, rejects static and dynamic
imports, and enforces a 1024-level nesting limit. Meta decoding has a separate
64-level limit. The Workflow prelude clears global `Date`, `performance`, and
`Math.random` before the body runs. QuickJS resolves local bindings normally.
Calling a disabled clock or random function raises a runtime error at that point,
after any preceding agent calls.

Meta strings are decoded as JavaScript string literals, including `\xHH`,
`\uXXXX`, `\u{...}`, line continuations, and surrogate pairs split across escape
forms. A lone surrogate is rejected because Rust strings cannot represent it.
`max_rounds` belongs to a structured `agent()` only (see the `schema` paragraph
below). A plain Workflow agent carries the same fixed 200-round cap as `run_agent`
and rejects the option.

Each run is stored under `.kloop/workflow-runs/<run-id>/`; a versioned
manifest governs its managed script, args, journal, terminal result/error, and
private bounded `provenance.json` attempt history. The manifest is version 2:
a run created before meta strings used JavaScript escape decoding is refused on
resume instead of replaying a journal whose recorded prompts came from the old
lossy decode (which could silently re-run a completed agent). Every
launch/resume receives a fresh `workflow-*` while retaining the same durable
`wf_*`; the Workflow itself
is explicitly not a local mailbox peer. A later call with `resume_from_run_id`
may use an edited managed script: journal v4 reuses only `agent()` results whose
topology ID and complete structured input still match, including native JSON
objects/arrays; moved or changed calls run live, and v1, v2, v3, and future-version
entries are safe cache misses with no migration or dual write. A missing or
invalid receipt in an otherwise complete v4 result means only that historical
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
`stop_workflow {workflow_id}` with `workflow-*`, never durable `wf_*`. A script
that returns normally after its own stop was cancelled also ends cancelled: it
writes `error.txt` with the stop reason instead of `result.json` and delivers
that reason, never a completed result. The run lease is held by the supervisor
through terminal file publication and delivery, so another attempt on the same
`wf_*` cannot race those writes. The terminal file and lifecycle event follow
the registry's single atomic finish decision: a cancellation that wins before
that decision writes no result/error file and reports Aborted. Once publication
starts, later stop requests report that the execution is finishing until its
final status is available.

Passing `schema` in a Workflow `agent()` call activates the internal
**`structured_output`** protocol for that child. The requested JSON Schema is
installed as a one-turn synthetic tool definition, then the host validates the
returned object/array/scalar again. This is the only `agent()` form that accepts
`max_rounds`, and the value may only tighten the fixed 200-round cap. Invalid
values receive a paired error result
and bounded retry; a missing call receives a nudge; exhaustion rejects the
Workflow promise rather than falling back to unvalidated text. A schema that
fails validation is refused when the workflow admits the child, before the
sub-agent or its transcript exists, so the failure returns to the workflow as
a rejected `agent()` call. The agent loop keeps the same check as a guard for a
structured turn that reaches it another way; such a turn may already have its
prompt recorded, and its exit still writes a `turn_terminal` so the file says
why no answer followed. The synthetic tool's receipt confirms schema validation.
A stop observed before writing the receipt produces an error receipt. After
writing the batch and hook context, the turn checks cancellation and approval
stop before delivering a value or retrying. The `turn_terminal` records how the
turn actually ended, and a completed child delivers its value to JavaScript as
the native JSON type. A value validated just before late work pulls the child
into another round is kept with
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
