# kloop — design and behaviour

This is the authority on what kloop does today and why each trade-off is what it
is. It is a specification, not an introduction: the repository's README is the
way in. Keep it current by **rewriting** the section a change affects — a doc
that is only ever appended to is how yesterday's behaviour survives as today's
claim.

k is for keel. The engine started as a ~1200-line single crate built to validate
the five architectural bets below; it is now ten crates, and every bet held.

## 索引（2026-12-08 起按领域拆分）

正文已按领域拆到 `rust/design/` 下，各节原样搬移，没有删改。改行为时改对应文件里的那一节，规则不变：
**改写受影响的那一段，不要只往后追加**。旧文档里「DESIGN「某节」」「DESIGN.md 的某段」这类引用，按下表的节名找文件。

- **`design/foundations.md`**（基础：五个赌注、异步边界、平台 shell）
  - The five bets
  - Blocking IO and the async runtime (plan 265)
  - One door onto the code engine
  - Claude Code 2.1.220 parity baseline
  - Platform shell support
- **`design/context-and-compaction.md`**（上下文、压缩与中途注入）
  - Compaction (Phase 2, first slice)：Request-time reduction (plan 200)
  - Project context (Phase 2, eighth slice)
  - Steering — mid-turn injection (Phase 2, fifteenth slice)
- **`design/sessions.md`**（会话持久化与会话驱动）
  - Session persistence (Phase 2, second slice)：Where sessions live；A turn that never happened；Fork (and rewind)；Sub-agent sessions
  - Session driver (plan 269)
- **`design/permissions.md`**（工作区信任与权限）
  - Workspace trust
  - Permissions (Phase 2, third slice)
- **`design/sandbox.md`**（OS 沙箱）
  - OS sandbox (Phase 2, thirteenth slice)
- **`design/tui.md`**（TUI）
  - TUI (Phase 2, fourth slice)
- **`design/tools.md`**（文件、搜索、web 与图片工具）
  - File tools (Plans 49, 57, and 61)：Reread advisory (Plan 151)；Tool argument contracts (Plan 267)；Per-call tool budgets (Plan 151)；Dropped tool futures (Plan 249)；Notebook cells (Plan 57)
  - Search tools (Phase 2, ninth slice; Plan 49 parity pass)
  - Web tools (Phase 2, eleventh slice)
  - Image input (Phase 2, twentieth slice)：Tool-read images (slice 2)
- **`design/shell.md`**（前台与后台 bash、PowerShell）
  - Foreground bash lifecycle (Plan 50 parity pass)
  - Background bash (Phase 2, tenth slice)
  - Native Windows PowerShell (Plan 62)
- **`design/agents.md`**（子 agent、code mode、workflow、调度与 todo）
  - Scheduler (Plan 58)
  - Parallel sub-agents (Phase 2, twelfth slice)：Custom agent types；Worktree isolation
  - Root-owned session todo list (Plans 71–74, 187, 188, 190)
  - Code mode (Phase 2, seventeenth slice)
  - Workflow orchestration (Plan 53)
  - Async sub-agents (Phase 2, eighteenth slice)：Local Agent Mailbox (Plan 70)
- **`design/mcp.md`**（MCP 客户端）
  - MCP client (Phase 2, sixth slice)：MCP resources；Deferred tools + tool_search
- **`design/skills-commands-hooks.md`**（skills、slash 命令与 hooks）
  - Hooks (Phase 2, seventh slice)
  - Slash commands (Phase 2, sixteenth slice)
  - Skills (Phase 2, nineteenth slice)：User commands (Phase 2, plan 36)
- **`design/running.md`**（运行、headless、行为评测、验证与目录布局）
  - Headless mode (Phase 2, twenty-first slice)
  - Running
  - Behavior evals：观察范围与控制变量；跑前固定口径；结果与证据边界；每次实验的记录模板
  - Verification
  - Layout
