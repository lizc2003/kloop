# kloop 设计：前台与后台 bash、PowerShell

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

## Foreground bash lifecycle (Plan 50 parity pass)

Foreground `bash` runs the user's shell (the Unix `$SHELL` when kloop can
classify it, else a frozen executable POSIX `sh`; WSL validates `/bin/bash`;
native Windows uses only a validated Git for Windows `bin\bash.exe`). With a
captured login environment the command runs non-login (`-c`) carrying it; without
one it runs `-lc`, whose `/etc/profile` re-initialization is then the login
behavior the user's own profile expects. `--mock` is the non-login exception
without a capture: its runtime supplies an isolated login environment so the
scripted round runs `-c` and strips `BASH_ENV`/`ENV` instead of depending on the
machine's shell configuration. Unix discovery skips non-executable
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
seam marker separates the two parts whenever either stream is cut and is
inserted wherever stderr's head is cut, and inside that excerpt one newline
separates a non-empty stdout that does not end in a newline from stderr. Short
outputs keep the raw stdout-then-stderr concatenation without an added newline.
A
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
interruption deliberately drops the partial capture and fails with the typed
`Interrupted` error: dispatch recognizes the type, never the text, and answers
by how far the call got ("Cancelled calls" in `tools.md`), while callers outside
dispatch (scheduled checks, injected `!cmd`) still read plain `interrupted`;
cancellation is checked before the timeout branch, so an interrupt at the same
instant never promotes. A successful hand-off is different: dispatch treats the
receipt as an irreversible commit, so a turn cancellation that lands during the
post-tool hook waits for the hook and keeps the result instead of replacing it
with an interrupted one and stranding a shell the model can no longer name.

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
both Jobs and a late event process cannot escape. Unix has no such admission: a
child being forked while the group is signalled joins it without receiving the
signal. Cleanup therefore repeats SIGKILL until the group is empty, and only that
decides whether it worked; the signal's own result does not, since macOS answers
EPERM for a group whose members have all exited but are not reaped yet. Debug image/DLL file handles are
closed explicitly; process/thread debug handles remain owned by the debugger
contract and are closed by the system after their exit events are continued.
Processes created under `DEBUG_PROCESS` would otherwise get ntdll's debug heap
(`PEB.BeingDebugged`), which disables the low-fragmentation heap and adds
fill/check overhead; the debug environment sets `_NO_DEBUG_HEAP=1` unless the
user already configured that variable (plan 326, matching Visual Studio's
default since 2015). Process-tree creation for foreground runs uses a blocking task on Windows so a
stalled `CreateProcessW` or debugger startup wait does not hold a Tokio worker;
background creation stays synchronous so turn cancellation cannot detach a
task that later starts a child. The blocking spawn gets the caller's cancel
token plus an abandon-on-drop flag, and process creation checks them after
taking the process-creation gate, again before resuming the root, and the
debugger event loop checks them before continuing an event, so a future dropped
by skill injections or an aborted scheduled check cannot launch a shell
afterwards. A normal spawn disarms that check when the child is handed back, so
a promoted background shell is not killed by the original turn's cancellation
token. While cancelling, the debugger terminates both Jobs and continues
exceptions as unhandled rather than forwarding an initial breakpoint; failure
paths in the debugger thread never wait for a process exit whose debug events
that same thread has not drained. The debug-event round trips remain the price
of admission and are unmeasured on Windows hardware.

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
reports an interrupted call and reaps the tree, where cc reports a user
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
