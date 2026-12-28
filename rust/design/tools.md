# kloop 设计：文件、搜索、web 与图片工具

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
  the block's height ±1, banded edit distance) for the nearest block at ≥ 60%
  similarity. A non-blank verbatim line of the block seeds the search; with
  none, a non-blank line that matches once leading whitespace is ignored seeds
  it instead, so tab-vs-spaces drift still aims the scan without the match
  itself forgiving indentation. Blank lines never take priority over a
  non-blank seed in either pass — they are only a fallback after both
  non-blank passes for a block too long for the unseeded scan — so a stray
  empty line cannot hide the trimmed seed or replace a short block's
  exhaustive scan, while a long drifted block with a blank line still gets an
  anchor. With neither seed only a short block is scanned, across every
  window. Candidate windows are ranked by length closeness to the block before
  the distance budget, so a deep match is as reachable as one near the top. Up to three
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
the total-call cap, the live slot, cancellation/stop re-checks and recording a
finished result; each keeps only its option mapping and error wording. `send_message` and the mailbox share one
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

### Cancelled calls (Plan 332)

When the turn is cancelled, each unfinished call's result says how far it got.
All three are `is_error`:

| how far | result |
|---|---|
| never reached its executor: later in the batch, in a pre-tool hook, waiting for approval | `Not run: the turn was interrupted before this call ran.` |
| executing, `may_have_effects` false | `interrupted` |
| executing or in its post-tool hook, `may_have_effects` true | `interrupted: the turn was interrupted while this call was running. It may have taken effect, fully or partly. If you continue this work, check the current state first and finish only what remains.` |

"Executing" begins where `CallState::start` succeeds, right after `tool_started`
is journaled and with the same `may_have_effects` answer; a Program's inner
calls, which have no `tool_started`, go through it too. It is conservative: a
memory write still waiting for its lock and a shell cancelled just before its
spawn both read "may have taken effect".
A tool that notices the cancellation itself returns the typed `Interrupted`
error (foreground shells, a foreground sub-agent), which dispatch maps to the
same three texts. `run_program` writes the third text itself so its resume hint,
with the durable run id, can follow it. A timeout's text still wins over all of
these. In two small real-model rounds (plan 332, five resumes per text each) a
half-done command was rerun whole in 1 and 0 of 5 under the third text, and in 3
and 5 of 5 under the bare `interrupted`. One model, with confounds the plan
lists: evidence for the wording, not a controlled result.

Two orders are fixed when a cancellation lands together with something else.
`run_one` polls the call before the token, so a call that already finished keeps
its real result. Because of that, `CallState::start` checks both tokens once
more after the last gate: neither a cancellation nor another call's No (plan
333) that lands after the approval lets the call start. That check follows the
`tool_started` line, so the line can exist for a call that never ran; the call
has its own result, so pairing repair does not read it. A call cancelled or
stopped before `run_one` begins runs no hook and shows no row.

### How one call ends (Plan 333)

`tools/call_state.rs` makes these decisions in one place, with no IO and no
waiting; `dispatch.rs` reports what happened and does what it is told.

| question | answer |
|---|---|
| may it start? (`Signals::check`, before `run_one` begins and again in `start`) | no if cancelled, no if stopped; cancelled wins when both are set |
| cancelled: drop the future or wait? (`on_cancel`) | wait if its own budget ran out, a foreground shell is executing, a local message was sent, a shell was handed to the background, or a memory commit won its race; otherwise drop |
| which result? (`verdict`) | a success that came back is kept; else the timeout text if the budget ran out; else the call's own failure; else, for a dropped or `Interrupted` call, one of the three texts above |

A stop does not reach a call that has started, except where the tool itself asks
the user or starts something new after asking: `exit_plan_mode`, a sandbox
escalation's re-run, a skill's `` !`cmd` ``. Those, and the permission gate, wait
through `unless_stopped` and look again with `turn_stopped`. Both go through
`Signals::check`, so the cancellation wins everywhere; there is no second copy of
the rule to keep in step.

Where a check is needed: after every wait that comes before something new starts,
a hook included. Not between two steps of the same synchronous code. A signal
landing there comes out as if it had arrived just after the start, which is a
legal order, and one more check would only move the gap.

`CommitGate` stays outside: memory commits on a blocking thread, truly
concurrent with a cancellation, so an atomic exchange picks the winner and `on_cancel` is told who won.

The module's test walks every order of events for each kind of tool against this
same code and checks the outcomes against separately kept facts. It covers the
decisions only. That the events are reported at the right moment, which side
`select!` polls first and what `Drop` does are covered by the latch-driven
dispatch tests.

### Dropped tool futures (Plan 249)

Dispatch can drop a tool future at any await, not only at the two explicit
"timed out / interrupted" results. Once the turn is cancelled, only the calls
`on_cancel` says to wait for (the table above) are kept; every other call has
its future dropped, and a tool that ignores cancellation may still be running. So a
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

Session forks take the opposite approach: the fresh branch is staged under a
temporary name with the new writer's lease already held and is published under
its session id only after recovery and, for a thread, its config build succeed.
A failure before publication drops the staged file instead of leaving a
newer-mtime file for `--continue` or `thread/list` to pick up.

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
  paths actually shown after the character cap. The pattern is one pattern:
  unlike grep's `glob` filter it is not split on whitespace or commas, so those
  stay path characters. Code-mode callers receive the
  count-capped array. 搜索根用 `metadata` 校验并跟随目录符号链接。路径不存在、目标或
  中间分量类型错误、其他 I/O 错误分别报告，后者带原始错误原因。正式遍历正常结束且无
  可见匹配时，诊断遍历关闭 `.ignore`、Git 忽略文件、全局规则与 `info/exclude`，沿用同一
  模式、VCS 目录排除和读权限过滤。两次遍历共用 20 秒预算，诊断最多检查 4096 个条目，
  含模式不匹配及被排除的条目。首个可见匹配只给模型文本追加忽略规则提示，候选路径
  和内容不进入结果。达到预算、出现遍历错误或没有可见候选时不追加忽略规则提示。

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
claim nothing was hidden. 遍历中读不了的路径（多为没有权限的目录）下面有什么无从得知，
所以两个工具都保留已找到的结果，并在末尾注明
`[results are incomplete: could not read N paths during the walk]`，空结果也一样；
被忽略规则排除的目录本来就不搜，不计入。上级目录的忽略文件写错也会让遍历器报错，但没有漏掉
路径，不算不完整。glob 给 code-mode 程序的数组不带这些提示。The counted skips are output
filters, not an approval prompt (a tree walk touches too many paths for the
gate's one-path ask); it applies in every mode but `--mock`, `--permission-mode
bypass` included.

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
  的真实声明一起丢掉。注释跳过、标签起点判断（`<` 后跟字母、`/`、`!`、`?` 才算
  标签，其余 `<` 原样保留为正文）与引号感知的标签尾定位只有一份基于字节的实现，
  meta 预扫描与 HTML→text 共用。两处扫描都只在真正的标签起点调用标签尾定位，且标签
  不闭合就结束，以保持线性扫描。带引号的值可以包含 `>`，无引号的值按浏览器容错规则
  接受 `='`，例如 `href=/search?q='term`。XHTML 处理指令以 `?>` 结束，里面的 `<meta>`
  字样不会当作编码声明。正文按原文顺序跳过注释、处理指令和 script/style，避免把注释或
  指令里的 `<script>` 当成起始标签（plan 314）。
  已知编码（GBK、Shift_JIS 等）按声明解码；未声明
  编码仍按 UTF-8 有损解码。声明了无法识别的编码、或字节不符合声明编码时，退回
  有损解码并在正文尾部注明——旧的无条件 `from_utf8_lossy` 会把 GBK 页面变成
  满屏 U+FFFD 却仍像一次成功抓取（plan 261）。下载在上限处截断时，解码器以固定 8 KiB
  缓冲区分批输出，并保持流未结束。尾部不完整的字符留在解码器里被丢掉，更早的畸形字节
  仍照常提示。它的 BOM 嗅探与正常解码相同，所以声明 `windows-1252`
  而正文带 UTF-8 BOM 时两者用同一个编码（plan 314）。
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
