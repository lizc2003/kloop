# kloop 设计：TUI

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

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
with PgUp/PgDn, while the header, subject, options and key hint stay put. A
preview core capped at 500 lines carries its `… (N more line(s))` marker, and
both counts are shown as lower bounds (`≥+N ≥-M`) instead of silently
understating the change. The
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

单选问答的 body 跟着光标：光标停在选项行时显示该项的 `preview`（没有就为空），移到
`Type something else` / `Chat about this` 行时 body 为空。换到另一项、进入自由输入或推进到下一题时
把 body 滚动归零。带预览的普通单选面板至少有五行时，为标题、题干、光标项、预览和按键提示各留一行，
再分配选项说明与空白分隔行。选项列表最多占面板一半。有可见预览且还可翻页时显示 `PgUp/PgDn scroll`，
按预览实际可见行数翻页。
多选按 core 校验禁止搭配 preview。问答面板进入 `Type something else` 后，用独立的
`Composer` 维护自由回答与字素光标。
左右、Home/End、Ctrl+A/E/B/F 和按词移动沿用主输入框键位，Backspace/Delete 在光标处
按完整字素删除；普通 Enter 提交，Shift+Enter、Alt+Enter、Ctrl+J 换行，Esc 取消。
渲染和上下移动共用扣除 `Your answer > ` 前缀后的视觉行宽；长回答软折行，先按八行
窗口跟随光标，再按面板剩余高度围绕光标裁剪，不能只截取开头或把光标落到提示行。
该阶段没有绑定翻页键，编辑窗口的裁剪不追加 `PgUp/PgDn scroll`。合法问答禁止
多选搭配 preview，单选进入自由输入时光标不在选项行、没有已选预览，因此正常入口不会组合编辑器与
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
`Stopped: max rounds reached`, `Goal met`, `Goal paused`,
`Goal dropped: it cannot be met`). The TUI enables focus reporting (CSI 1004) and
treats a terminal that never reports it as unfocused. The input thread publishes
the latest focus independently of key events. The UI reads it just before
delivering alerts, after processing the agent event batch. A turn ending
(completed, failed, max rounds) or a live approval/question at the front of a
batch triggers one alert while unfocused. A turn the user ended with Esc,
Ctrl+C, or a No stays silent. If the user leaves while a batch still needs its
first alert, the notification describes the panel currently waiting for input.
The worker reports a turn outcome for model turns, including an autowake or a
slash skill that ran the model. Ordinary slash commands, rewinds, and empty
autowakes clear the busy state with `OperationFinished`.

While a `/goal` is active (plan 334) its turns run back to back, so a completed
one that leads to another stays silent, and the alert comes when the goal stops:
met, dropped as impossible, or paused by kloop. It takes the place of
`Turn completed`. A failed turn or one that hit the round limit also pauses the
goal and keeps its own, more specific alert. What the user just did themselves is
silent: `/goal clear`, or a pause from an interrupt, a No or a rewind.
`/goal resume` can settle a goal without a turn, so its `OperationFinished`
alerts too.

`[tui] notification` picks the transport —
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
turn. An active goal keeps it at `Working` between turns. Direct iTerm2 3.7+ sessions get OSC 21337 (`status`, `indicator`,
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
frame it enters the cache and never again. The open last cell — the one whose
text is arriving — keeps its last markdown parse in `markdown::StreamCache`
(plan 331), keyed by width and the parsed text: the part above the stream cut is
parsed again only when the cut moves, and the repaint after a commit reuses the
parse of the draw before it. The slot is released on the first frame with no
answer streaming (finished, sealed, `/clear`) or with nothing stable in it yet,
since the cache itself lives as long as the event loop. Inside an open code fence the parsed text is the
whole answer, so new text does parse again, once with highlighting and, when it
ends mid-line, once more without it, only to count the settled lines. The
**number** of parses per frame is therefore bounded, whatever the length of the
answer or the number of consumers (a test counts parser runs through the real
draw path), but the **length** of each still grows with the answer, frozen part
included; finding the cut outside a fence also runs the bare parser over the
whole text every frame. Plan 331 has the measured cost; the ignored test
`streaming_frame_cost` takes it again. The transcript builder also clones only the lines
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
A dropped path may arrive quoted, unquoted but shell-escaped
(`Screen\ Shot.png`), or as a `file://` URL; the cheap pre-read check normalizes
those spellings (percent-decoding the URL) without touching the disk. Backslashes
inside quotes are literal, so only an unquoted path is unescaped. A `file://`
URL must have no authority or `localhost` (case-insensitive); on Windows it must
also name a drive-absolute path, because a leading separator is a UNC share and
would reach the network. A Finder-copied file list is tried entry by entry through the same
guarded read as a pasted path, so a directory, FIFO, device, or oversized entry
is skipped rather than hiding a later image.
A pasted path is opened with `O_NONBLOCK` before `fstat` on Unix (Windows checks
metadata first) and must be a regular file within the same 5 MiB cap; otherwise
the path stays a text paste and a note says why — a FIFO must never park the
blocking pool, and an oversized file is refused from metadata before any bytes
are read (the read itself is bounded as well). The blocking read runs under a
10-second deadline because a hard-mounted network file can stall `open`, `stat`,
or `read` indefinitely. The deadline releases the loop and a held Enter, but it
cannot cancel the thread: a timed-out read finishes on its own and its result is
dropped. At most four pasted-image probes may occupy blocking threads at once;
when all four are held by reads that have not returned, a new path or clipboard
read is not started or queued — it falls back with a note, so a dead mount cannot
consume the pool shared by file search and clipboard work.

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
正文注入与 TUI 补全共用 `kloop_core::mention::mention_ranges` 从左到右识别提及，两边使用同一个起点和终点。
文本开头、空白、ASCII 开括号或引号（`( [ { < " '`）和非 ASCII 非字母数字字符直接提供边界。
紧邻 `@` 的是非 ASCII 字母数字时才回扫。紧接 ASCII 字母数字的「和」「与」「與」「及」「或」「と」「や」
和以「的」结尾的文字段按正文分隔，例如 `请看@Makefile和@b.rs` 和 `macOS/Linux的@a.rs`。
同一个词里，中文正文可引出下一处提及，例如 `请看@a.rs并参考@b.rs`。紧跟点号的 CJK 段按文件名处理，
所以 `assets/logo.图标@2x.png` 中的 `@` 留在原文，`@assets/logo.图标@2x.png` 则取完整路径。
单独的 ASCII 数字编号后接点号时按正文处理，例如 `1.请看@src/main.rs`。其余字母数字段连同 `-`、`_`、`+`
一起回看，段前遇到 `/`、`\` 或 `@` 时保留为原路径，例如 `assets/logo-图标@2x` 和 `@logo图标@2x`。
路径由 Unicode 字母数字和 `._-/+\@` 组成；括号和方向引号按栈配对，`(@app/(auth)/login.tsx)` 到最外层
`)` 才闭合。普通引号只闭合同种引号开头的提及，`@docs/O'Brien.md` 的撇号参与路径。空白、CJK 句读
（`。，、；：！？…～`）、未配对的闭合括号或引号，以及位于 ASCII 词后的连接词/「的」段落结束提及。
空格或换行后的内容不能改变前面的路径。`@docs/README中文 @b.rs` 保留完整文件名，手写正文可用
`请看@a.rs 并参考 @b.rs` 或 `请看(@a.rs)并参考 @b.rs` 明确文件名边界。
`@docs/设计.md`、`@app/(auth)/login.tsx`、`@src/c++/a.cc` 两边都能取出完整路径；路径开头的第二个 `@`
（`@@src`）和邮箱 `a@b.com` 不开启提及，路径内部的 `@`（`@docs/a@b`）保留。
光标位于提及范围内时，TUI 从范围起点替换到光标。闭合后直接结束查询。例如 `请看@a.rs。详见v1.2` 会保持菜单关闭。
新的合法 `@` 仍能开启补全，例如 `@a.rs，@b.rs` 的第二个。连接词/「的」规则与路径同形时按正文优先，例如
`assets/Makefile和@2x.md`、`@logo和@2x` 可能被拆成提及；彻底区分需要显式转义，当前规则不提供。
`@` 菜单的条目还要过 `kloop_core::mention::path_is_mentionable(path, opening)`，`opening` 是 `@` 前的字符：
含空白、句读、`@@` 开头或其他 core 无法完整取回的字符的路径不列出；`'@docs/O` 里的 `O'Brien.md` 会因
同形引号提前闭合而不列出。文件搜索在截断到菜单上限前就应用这一过滤，不能插入的候选不会挤掉有效补全；
含空格的路径当前没有引用写法。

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
`/compact` and `/clear` move it without any turn at all — a rewind also
refreshes it once the branch is rebuilt) — flush right (dropped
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
旧 revision 的切换事件不能覆盖新窗口。`/clear` 与 rewind 也同步新会话的窗口并刷新上下文占用。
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

While the session has a `/goal` (plan 334), one dim row stays above the composer,
below the status line when there is one: `goal · turn 3 of at most 10 · <goal>`, or
`goal · paused after 2 turns · /goal resume continues · <goal>`. Where it stands
comes first because the goal's text is what a narrow terminal cuts. The row is
live chrome with its height reserved like the todo rows; it yields to a panel, a
picker or a popup, and to the transcript on a very short terminal. A resumed
session shows it from the first frame; that is set directly, not sent as an event,
which the first turn's end would take for something that turn did.

`--resume` replays the saved session into the tail (user/assistant text plus
tool status rows re-derived from the recorded tool_use/tool_result pairs); a
long history scrolls straight into native scrollback, so a resumed session
starts with its recent conversation visible instead of a blank screen. What it
replays is the conversation, not the plumbing (plan 116): a user-role message is
not necessarily the user talking — the inbox reinjects sub-agent results,
background program/workflow/shell reports, scheduled prompts, goal continuations
and peer messages as user text so the model folds them in, hook stdout and harness reminders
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
order, and clients match them by id. `thread/start` claims its session id on
the read loop and builds its Config on the blocking pool. For `thread/resume`
and `thread/fork` the pool also locates, validates, copies, and recovers
transcripts. The read loop validates resume id characters in memory before
claiming a pending entry. It holds a live fork source busy while the pool
copies from that thread's own storage partition, then re-announces the inbox
when releasing the gate. For a dormant source the pool reads through its
writer lease. It validates the source envelopes before rewriting them.

A fork is copied to a temporary file in the source's session directory.
Recovery and Config construction use the leased temporary transcript. The
read loop takes ownership of its temporary name when preparation returns.
After a successful build it publishes the file without overwriting any
existing session, registers the handle, and starts the worker. A failed or
timed-out build drops the temporary name. If the process exits while the
blocking preparation is still running, any remaining temporary file sits
outside the session listing and resume paths.

When input ends, a shutdown token cancels running turns, stops idle
deliveries and releases pending interactions. Workers answer queued provider
operations and emit `turn/completed` with `aborted` for accepted turns that have
yet to start. Accepted builds and reads have a bounded grace for their
responses, and a preparation that lands during the drain still starts its build
so the request keeps its specific answer.
The asynchronous read task owns the output sender and can answer with an error
while its blocking work is still running. The async task awaiting the build
sends a completion to the read loop even if the factory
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
input}` → `{turn:{id}}` (`{turn:null}` for a `/provider` input, which opens no
turn), `turn/steer {thread_id, input, expected_turn_id?}` →
`{turn_id}` (see **Steering** for the window it is admitted against),
`turn/interrupt {thread_id}`. Old rollouts without route timelines are rejected,
not migrated. A `thread_id` the client supplies must be ASCII letters, digits,
`.`, `-` or `_` and cannot start with `.` — server-minted ids
use `YYYYMMDD-HHMMSS-<token>` for new threads and `YYYYMMDD-HHMMSS-fork-<token>`
for forks. The character constraint keeps ids usable as filenames, HTTP header
values, and log fields.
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
error?}}`. A `turn/start` whose input is a slash command (`/help`, `/cost`, `/context`, `/compact`, `/clear`, and an inert `/exit`) runs the command instead of the model: its output comes back as a `system` notification, `/clear` is refused with a `system` note pointing at `thread/start` (a thread is one session addressed by its id; switching the session under that id is what `thread/start` exists to avoid), `/compact` emits a `note` before it starts (its result exists only once the summary request is over, which is the whole wait), and the turn bracket is unchanged. `/effort` and `/model` run on the ordinary command path but likewise re-freeze the session route, so a new `effort` or model reaches the next turn and the published route.

`/provider` 走空闲事务，和本地 REPL 共用命令实现。命令结果经 `system` 通知发送，实际切换时先发
`thread/provider/changed`。该命令没有轮次、steering 窗口或用量事件，`thread/events/sync` 也不会为它
返回 `in_progress` 轮次。客户端以原请求 ID 对应的 `{"turn": null}` 回包判断本次命令已完成。
`system` 通知先发，worker 释放本次命令对线程的占用后才发回包。排队的 steer 或定时投递可能在
下一条请求到达前启动新轮次，使该请求收到 busy 错误。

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
materialized snapshot remains complete and therefore grows with the session
within its generation — the cap is a replay budget, not a snapshot budget. The
generation, ring, and snapshot tail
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
description, notice?, preview?, remember_rules?, approval_scopes}` (the kind comes from
core, which knows what it built — it used to be read off `preview.is_some()`,
which made every plan arrive as a file change) (server ids are integers
in the server's own counter space), answered `{"decision": "accept" |
"accept_for_session" | "accept_for_project" | "decline" | "cancel"}`. The two
refusals are codex's: `decline` refuses the call and the model carries on,
`cancel` refuses it and ends the turn once its batch is done (`turn/completed`
status `stopped`, plan 216 — what a person's No means everywhere else). The
`notice` says why the question is asked or what a Yes covers beyond this one run,
such as every later check of a `/goal`; a client should show it. The
request is authoritative: the client must offer only its advertised scopes, and
core rejects a response outside that set. `accept_always`, unknown, missing and
malformed replies, and EOF/disconnect, all fail closed the way `cancel` does — a
broken approval channel is no reason to let the model keep acting; a late reply
answers nothing and is dropped silently — answering it would put an error under
an id the client may be using for its own request. Approval payloads never
contain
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
