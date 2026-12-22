# Plan 328 — 文件、项目与会话：补扫第 4 批的发现

> 2026-12-17 立；✅ 2026-12-21 完成。来源：plan 323 第 4 批补扫（`tools/notebook.rs`、`tools/search.rs`、`file_state.rs`、`text_edit.rs` 与
> `text_edit/closest.rs`、`skills.rs`、`git.rs`、`project.rs`、`rollout/sessions.rs`、`rollout/validate.rs`，server 的 `thread_ui.rs`、
> `params.rs`、`dto.rs`）。读代码确认，未运行。行号是 2026-12-17 的读数，开工先按函数定位。

`file_state.rs`、`text_edit.rs`、`git.rs`、`project.rs`、`rollout/validate.rs`、`thread_ui.rs`、`dto.rs` 没有发现问题。
`file_state` 的淘汰是 O(n)，但条目数有上限；`changed_since_read` 的 IO 在锁外，并用 NONBLOCK 打开。`project` 用
`git_marker_root` 与 `--show-toplevel` 互相核对，指向别处的 `core.worktree` 骗不过它。`validate` 遇到一行完整但不是合法 JSON
的行时，会把它和之后的内容都当成残尾，恢复时截掉。写入端出错就进入 poison 状态，不会在半行后面再追加；由此看，
这是有意的取舍，不算问题。

**更正 plan 327**：plan 327 第 1.4 节说 `ProviderCatalog::from_provider` 只有测试在用，这是错的。CLI 的 `--mock` 路径
（`cli/src/startup.rs` 的 `config_from_settings`、`cli/src/provider_config.rs` 的 `ResolvedProviderSettings::mock`）和 server 的
`ServerConfig::new` 都在生产代码里调用它。plan 327 的这条已同步改掉，只保留删除 `SessionProviderState::restore` 一项。

## 1. 错漏

### 1.1 glob 工具把模式按空白和逗号拆开，路径带空格就找不到（低中；把握高）

- 位置：`tools/search.rs` 的 `run_glob`（约 501 行）把整个 `pattern` 交给 `glob_overrides`（约 601 行）。后者经
  `expand_glob_filters`（约 614–624 行）先按空白拆开，不含花括号的部分再按逗号拆开。
- 这套拆分是为 grep 的 `glob` 过滤参数准备的，那里允许一次写多个过滤条件。glob 工具的 `pattern` 在工具描述里是
  「一个」glob 模式，不该拆。
- 触发：`pattern: "docs/My Notes/*.md"` 被拆成 `docs/My` 和 `Notes/*.md` 两条 override，前者什么也匹配不到，后者去根下
  找 `Notes/`，结果为空或者不对。macOS 上的 `Library/Application Support/**`、文件名里带逗号的情况同理。模型只会看到
  「没有匹配」，而不是一个错误。测试里没有带空格的 glob 模式。
- 建议：glob 工具把整个模式当成一条 override 加进去，不经 `expand_glob_filters`；grep 的 `glob` 参数保留拆分。
- 回归：在临时目录里建 `My Notes/a.md`，用 `My Notes/*.md` 能找到它。

### 1.2 `edit_file` 找最近匹配时，无种子的扫描按文件顺序花预算，文件后半段的近似匹配找不到（低；把握高）

- 位置：`text_edit/closest.rs` 的 `candidate_windows`（约 191–240 行）与 `closest_match` 的测量循环（约 124–144 行）。
- 有种子时（`old_string` 的某一行在文件里原样出现），窗口超过 256 个就先按长度接近程度排序再截断，注释写明这是为了
  「不悄悄偏向文件开头」。没有种子、而 `old_string` 不超过 256 字符时，所有起点按文件顺序排列，不排序也不截断；循环
  对每个通过长度过滤的窗口累计 `old_len × (2·bound + 1)` 个单元，超过 `MAX_DISTANCE_CELLS`（3000 万）就 `break`。
- 估算：200 字符的块，初始 bound 是 80，每个窗口约 3.2 万单元，预算大约够 930 个窗口。代码里 5 行一窗的字符数大多
  落在 200±80 之内，几乎每个窗口都要测；在出现一个相似度 ≥60% 的窗口把 bound 压下去之前，扫描到文件第 900 行
  左右就停了。高度 ±1 的窗口排在后面，根本轮不到。
- 触发：没有种子最常见的原因正是缩进不一致。比如 Go 文件用 tab，模型写的 `old_string` 用了 4 个空格，函数体内的
  5 行里没有一行能原样对上（`fold` 不处理缩进，DESIGN 也明确说缩进是内容）。同样的错误，在文件第 300 行能拿到
  「最接近的是第 N 行，差在这几处」的提示，在第 2000 行就只剩「not found」。这条提示本来就是为了省掉一次凭记忆重打。
- 建议：没有原样种子时，先按「去掉行首空白后相等」找一次种子，缩进不一致就走有种子的路径；这一步也找不到时，再做
  全量扫描，并且和有种子的路径一样，先按长度接近程度排序再花预算。
- 回归：3000 行、tab 缩进的文件，在第 2500 行附近放目标块；`old_string` 用空格缩进，`closest_match` 应指到那里。

### 1.3 skill 的 `allowed-tools` 映射表有缺项，字符串形式还会把带空格的作用域拆坏（低；把握高）

- 位置：`skills.rs` 的 `map_tool_name`（约 307–329 行）和 `into_skill` 里的拆分（约 151 行）。
- 函数的文档和测试 `every_cc_tool_with_a_kloop_counterpart_is_mapped` 都说「凡是 kloop 有对应工具的 cc 名称都要列出」，
  否则 allowlist 会把那个工具扣下。现在缺的有：`TodoWrite`→`todo_write`、`ToolSearch`→`tool_search`，以及计划模式、
  worktree、定时任务这几类工具（`EnterPlanMode`、`EnterWorktree`/`ExitWorktree`、`CronCreate`/`CronDelete`/`CronList`、
  `ScheduleWakeup`）。cc 现在的子 agent 工具叫 `Agent`（早先叫 `Task`），表里只有 `Task`。`send_message`、
  `list_agents` 不受 allowlist 限制（`agent_type::tool_available`），不用补。
- 后果：fork 型 skill 写了 `allowed-tools: Read, Grep, TodoWrite` 时，子 agent 拿不到 `todo_write`。`fork_skill`
  （`tools/subagent.rs` 约 730–747 行）会发一条 Note，说「allowed-tools names no kloop tool: TodoWrite」，所以不是
  完全静默，但用户要自己去对照这个名字。
- 字符串形式按 `[',', ' ']` 拆分：`allowed-tools: Bash(git log:*), Read` 会拆出 `Bash(git`、`log:*)`、`Read`。前者映射成
  `bash`，结果没错，但多出来的 `log:*)` 进了 allowlist，还会触发一条假的「names no kloop tool: log:*)」。列表形式不受影响
  （现有测试只覆盖了列表形式）。
- 建议：按 kloop 现有工具名把表补齐，测试改为逐项列出；字符串形式只在括号外按逗号或空白拆。
- 回归：字符串形式的 `Bash(git log:*), Read` 解析成 `["bash", "read_file"]`；补上的每个名字各断言一次。

### 1.4 小问题（nit）

- `tools/search.rs` 约 612–613 行：「Match rg's path presentation: an explicitly absolute search path yields absolute results…」
  这段文档落在 `expand_glob_filters` 上，说的却是紧跟其后的 `output_path`。挪过去。
- `server/src/params.rs` 的 `resume_options(snapshot, _params, _default_cwd)`（约 227–242 行）有两个参数没用到，
  `prepare_resume` 和 `prepare_fork`（`methods/threads.rs` 约 389、412 行）把 `params` 和 `default_cwd` 一路传下来，
  只是为了喂给它。删掉这两个参数，调用链跟着收窄。
- `thread/start`、`thread/resume`、`thread/fork` 不检查未知参数，`config/read`、`skills/list` 等查询方法却用
  `ensure_known_params` 拒绝。客户端给 `thread/resume` 传 `cwd` 或 `model`，期望它生效，结果被静默忽略。
  建议这三个方法也用 `ensure_known_params`，各自写明接受的参数。

## 2. 可合并的重复

- `rollout/sessions.rs` 有两条写 fork 的路径：`fork_session`（约 258–271 行）先在会话目录里占好 id、写入，再由调用方
  去拿租约；`stage_fork_for_writing`（约 298–343 行）在临时文件里写好、拿到租约，最后 `publish`。server 用后者；rewind
  （`rewind.rs` 的 `fork_here`，约 170–183 行）和 CLI 的 `--fork`（`cli/src/args.rs` 的 `open_history`）用前者。两处都改用
  `stage_fork_for_writing` 以后（rewind 传 `source_is_live = true`），`fork_session` 才只剩测试在用（见第 3 节第一条和
  plan 329 第 1.1 节）。（第 5 批补扫时更正：这里原先只写了 rewind，漏了 CLI 的 `--fork`。）
- `session_digest`（约 656–710 行）和 `session_summary`（约 725–776 行）各写了一遍 digest 的组装：起源取第一行，标题取
  第一条用户文本（`user_snippet(…, 200)`），遇到 Message/Compacted/Repaired 时置 `has_content`。可以抽一个逐行累积的
  小结构，前者遇到标题就停，后者扫完整个文件。

## 3. 风险（推不出具体触发场景，或者需要用户定）

- **rewind 的 fork 在拿到租约之前就已经出现在会话目录里。** `fork_session` 用 `claim_new_session` 建好文件，用
  `std::fs::write` 写入内容，然后 `open_fork` 才去拿租约，失败时由 `RemoveFileOnDrop` 删掉文件。在这两步之间，另一个
  kloop 进程如果按最近修改时间 `--continue`，会选中这个刚写好的 fork，先拿到租约。于是本进程的 `open_fork` 失败，
  guard 删掉的是对方正在写的会话；在 Unix 上，对方此后的写入落在一个已经 unlink 的 inode 上，退出后全部丢失。
  窗口很窄。server 的 fork 正是为了这个原因改成先在临时文件里拿租约、最后再 publish（`StagedFork` 的文档）。
  建议 rewind 也走同一条路径，和第 2 节第一条一起做。CLI 的 `--fork` 也走 `fork_session`，而且来源会话不经校验，
  恢复失败时也不删副本，见 plan 329 第 1.1 节。这几处改动放在同一个会话里做。
- **notebook 写回的格式和 Jupyter 不一样，编辑后 git diff 有噪声（需用户定）。** `serialize_notebook`（`tools/notebook.rs`
  约 591–599 行）不写结尾换行；替换和插入都把 `source` 写成一个字符串（约 296–299、323–326 行），而 nbformat 写的是
  行数组；新插入的 cell 按 cell_type/id/source/metadata/… 的顺序写键，nbformat 则按键名排序。用 Jupyter 保存过的
  notebook 被改一个 cell 之后，diff 里会出现整段 source 从数组变成字符串，以及「No newline at end of file」；下次在
  Jupyter 里保存，又全部变回去。DESIGN `tools.md` 明确写了「emits no trailing newline」，测试也断言了这一点，所以这是
  有意与对照产品保持一致，不算错漏。要不要改成跟 nbformat 一致（结尾补换行、按行拆分 source、新 cell 的键排序），
  **开工时问用户**。

## 验收

- 1.1、1.2、1.3 各补一条回归，只跑相关的过滤用例。
- 1.2 若改了种子策略，同步 DESIGN `tools.md` 中 `edit_file` 最近匹配那一段。
- rewind 改用暂存路径时，同步 DESIGN `sessions.md` 里 rewind 与 fork 的那一段；notebook 格式如果改，同步 DESIGN
  `tools.md` 的 notebook 段落。
- 开工时先问用户 notebook 格式的取舍。

## 完成记录

- 1.1 `tools/search.rs` 新增 `GlobFilter::{Filters, Pattern}`：grep 的 `glob` 参数仍按空白/逗号拆成多条过滤，glob 工具的
  `pattern` 整条作为一条 override；`glob_has_ignored_match` 与 `build_walk` 跟着收窄类型。回归
  `glob_keeps_spaces_and_commas_in_the_pattern` 覆盖带空格的目录和带逗号的文件名；同时把 `output_path` 的文档注释挪回
  其上方（1.4 第一条）。
- 1.2 `text_edit/closest.rs` 抽出 `find_seed`：先找原样（fold 后）种子，没有时再找忽略行首空白的种子（空行不作种子），
  缩进不一致走有种子的窗口路径；没有任何种子时全量扫描也先按长度接近程度排序再截断（`MAX_CANDIDATE_WINDOWS` 现对两条
  路径都生效）。回归 `a_deep_block_is_found_despite_leading_whitespace_drift` 与
  `an_unseeded_scan_ranks_windows_by_length_before_budget`；同步 DESIGN `tools.md` 的最近匹配段落。
- 1.3 `skills.rs` 补齐 `TodoWrite`、`ToolSearch`、`EnterPlanMode`、`EnterWorktree`/`ExitWorktree`、`CronCreate`/
  `CronDelete`/`CronList`、`ScheduleWakeup` 与 `Agent`（与 `Task` 同为 `run_agent`）；字符串形式改由
  `split_allowed_tools` 只在括号外按逗号/空白拆，`Bash(git log:*), Read` 解析成 `["bash", "read_file"]`。映射测试改为
  逐项列出全部 cc 对应工具；同步 DESIGN `skills-commands-hooks.md`。
- 1.4 `search.rs` 文档注释归位；`resume_options` 删掉两个未用参数，`prepare_resume`/`prepare_fork` 及其调用链同步收窄；
  `thread/start`、`thread/resume`、`thread/fork` 加 `ensure_known_params`（分别接受 `cwd`/`model`/`provider_id`、
  `thread_id`、`thread_id`/`cut`）。回归 `thread_methods_reject_unknown_parameters`；既有
  `legacy_session_without_route_timeline_is_rejected_without_migration` 不再发送会被拒绝的 `cwd`，DESIGN `sessions.md`
  同步旧会话说明与三个方法的参数表。
- 第 2 节：`rewind` 的 `fork_here` 改用 `stage_fork_for_writing(..., source_is_live = true)`，在分支提交前才
  `publish`；CLI `--fork` 同样先暂存、`recover_for_writing`，成功后再 `publish` 并打印，和 server 走同一条路径（即
  plan 329 第 1.1 节，见该处）。`fork_session` 因此只剩测试在用，改为 `#[cfg(test)] pub(crate)` 并只在测试构建中重导出。
  `session_digest` 与 `session_summary` 共用 `DigestFold` 累积 origin/title/has_content/messages；同步 DESIGN
  `sessions.md` 的 fork/rewind 与 DESIGN `tools.md` 的 fork 暂存段落。
- 第 3 节 notebook：用户要求参考项目怎么做后再定；对照产品的 NotebookEdit 用缩进 1 的 `JSON.stringify` 写回（无结尾换行、
  `source` 是单字符串、新 cell 键保持插入顺序），与 kloop 现有输出一致，因此保持现状，不改代码与 DESIGN。
- 验证：core lib `text_edit::` 30 项（含 closest 12）、`tools::fs::tests::` 58 项、`skills::tests` 27 项、
  `tools::search::tests::glob` 11 项、`rewind::tests` 12 项、`rollout::sessions::tests` 49 项、
  `tools::subagent::tests::fork_skill` 1 项；CLI `args::tests` 11 项；server 契约测试 66 项通过（2 项需真实凭据忽略）；
  `cargo check --workspace --all-targets`、`cargo fmt --all`、`git diff --check` 通过。未跑 clippy、parity、真实 API、
  Windows 实机/交叉编译；notebook 格式未改。

## 复审修订

- rewind 改为先构建 successor Config、写完分支摘要，再 `publish`，最后才调用从 `replace_session` 拆出的
  `retire_session` 停旧会话；发布失败时旧会话仍在运行，准备好的新 Config 与暂存分支随作用域丢弃。新增
  `a_failed_branch_publish_leaves_the_old_session_running`（Unix 下摘要期间把会话目录设为只读，断言发布失败、旧
  scheduler 仍可用、目录里没有新文件）。同步 DESIGN `sessions.md`。
- `closest.rs` 去掉候选窗口的 256 条截断，仍按长度接近程度排序，由距离预算限制实际测量数量；补
  `a_match_after_many_equal_length_windows_is_still_found`（300 条等长无关行后的第 301 行近似匹配）。DESIGN
  `tools.md` 同步。
- `find_seed` 先把文件行按需要去缩进成切片只算一次，避免每个 old 行重扫长空白前缀。
- `split_allowed_tools` 在作用域括号内跟踪单双引号与反斜杠转义，引号里的括号不改变深度；补
  `Bash(echo '('), Read` 与双引号版本的解析用例。

## 复审修订（二）

- 原 scheduler 的 worker 持有 `Arc<Self>`，丢弃未 shutdown 的 Config 会留下 worker 直到运行时退出；`run_worker`
  改为只持 `Weak<Self>`，每轮循环/等待前升级，最后一个强引用消失后经 watch sender 关闭退出（`shutdown` 仍立即中止）。
  新增 `dropping_the_last_handle_stops_the_worker_cycle`；rewind 发布失败时仍显式 `shutdown` 准备好的 successor，
  失败路径不再留下 worker。
- rewind 仅在分支仍持有 writer/lease（`rollout_path().is_some()`）时调用发布闭包；分支写入失败后丢掉暂存 fork 而
  不发布，保留「running in memory only」的提示与切换。新增发布闭包注入点 `rewind_with_publish` 与
  `publish_branch` 回归 `a_branch_that_lost_its_lease_is_not_published`。
- 发布失败回归改为注入失败且目录可写，断言会话目录中的全部条目（含 `.tmp`，只过滤 Windows `.lock`）与失败前一致，
  不再只枚举 `.jsonl`；同时验证旧 scheduler 仍可用。
- `allowed-tools` 的引号只在词边界（开头、空白或 `(` 之后）开启，`Read(./O'Reilly.md), Grep` 不再被当引号吞掉；
  补路径引号回归，保留 `Bash(echo '(')` 与双引号版本。
- `find_seed` 在两种模式下都跳过空白行做种子，避免 `old_string` 中间的空行被文件别处的原样空行选为种子而遮住去缩进
  搜索；补 `a_stray_blank_line_does_not_hide_the_trimmed_seed`，同步 DESIGN `tools.md` 与 `sessions.md`。
- 验证：core lib `scheduler::tests` 22、`rewind::tests` 14、`text_edit::closest` 14、`skills::tests` 27、
  `commands::clear::tests` 5 通过；`cargo fmt --all -- --check`、`git diff --check` 通过；未跑 clippy、parity、
  真实 API 与 Windows 实机/交叉编译。

## 复审修订（三）

- 纯内存 rewind 分支的 scheduler 不再保留 durable store：`Scheduler::memory_only_successor` 与
  `Config::fresh_memory_only_session` 在分支丢失 writer 时使用，`cron_create(durable=true)` 被拒，会话内定时任务仍可用；
  rewind 先把摘要写入分支再决定 successor 类型。用内部 `rewind_with_publish` 的 tamper 闭包端到端回归
  `a_memory_only_rewind_branch_cannot_create_durable_jobs`。
- `StagedFork::publish` 失败时若目录只读、`TempPath` 删不掉，就先通过新打开的句柄把暂存文件截为 0，避免留下完整分支；
  恢复 Unix 只读目录回归 `a_read_only_publish_failure_leaves_no_complete_staged_branch`，断言旧会话仍活、无新 `.jsonl`、
  唯一残留 `.tmp` 长度为 0。
- `allowed-tools` 的引号改为「后面存在配对的闭合引号才开启引用」，既支持 `Bash(echo prefix'('), Read` 这类引号片段
  接在词中的合法 Bash 作用域，又让 `Read(./O'Reilly.md)` 的未配对撇号保持路径字符；补对应解析用例。
- 空白行种子改为非空白种子（两种模式）都找不到时的后备（先原样/去缩进非空白，再原样/去缩进空白），恢复长块靠空行定位
  的旧行为同时保留去缩进种子不被别处空行遮蔽；补 `a_long_block_uses_a_blank_line_as_a_fallback_seed`。同步 DESIGN
  `tools.md`、`sessions.md`、`skills-commands-hooks.md`。
- 验证：core lib `rewind::tests` 16、`text_edit::closest` 15、`skills::tests` 27、`scheduler::tests` 22、
  `rollout::sessions::tests` 49、`fresh_session` 过滤 6 项通过；fmt 与 `git diff --check` 通过；未跑 clippy、parity、
  真实 API 与 Windows 实机/交叉编译。

## 复审修订（四）

- `StagedFork` 在暂存时保留原文件的 `try_clone` 句柄，发布失败时经该句柄 `set_len(0)`，不按路径重新打开；同时用
  `PathPersistError` 解构禁用 TempPath 的析构删除，避免删掉被替换到同一路径的别的文件。回归
  `a_failed_publish_clears_the_original_staged_file_not_a_replacement_path` 在发布前把临时路径换成诱饵文件，断言诱饵
  内容保持、原 inode 被清零。
- 纯内存 rewind 分支的 scheduler 改为保留 store 但 `durable_enabled = false`（`Scheduler::memory_only_successor`），
  普通 `successor`（`/clear` 走 `fresh_session`）重新启用；`durable_store()` 统一门控 bind/create/list/delete/claim。
  内存分支仍拒绝 `cron_create(durable=true)`，`/clear` 后新会话可创建。端到端回归扩展现有 memory-only 测试。
- `allowed-tools` 的引号解析只在 Bash/PowerShell 作用域内启用（按 `(` 前的基础工具名判断），普通路径作用域里的撇号
  永远当字面字符，多个路径不再跨作用域配对；补
  `Read(./O'Reilly.md), Grep, Read(./D'Angelo.md), Glob` 用例。
- 短块（≤ 无种子扫描上限）不再使用空白种子后备，直接做全部窗口扫描；空白后备仅限长块。补
  `a_stray_blank_line_does_not_replace_a_short_blocks_full_scan`；同步 DESIGN `tools.md`、`sessions.md`、
  `skills-commands-hooks.md`。
- 验证：core lib `rollout::sessions::tests` 50、`rewind::tests` 16、`text_edit::closest` 16、`skills::tests` 27、
  `scheduler::tests` 22、`fresh_session` 过滤 6 项、`commands::clear::tests` 5 通过；fmt 与 `git diff --check` 通过；
  未跑 clippy、parity、真实 API 与 Windows 实机/交叉编译。

## 复审修订（五）

- `StagedFork::publish` 在改名之前先确认暂存路径仍指向暂存句柄的同一普通文件（Unix dev/ino，Windows
  `FILE_FLAG_OPEN_REPARSE_POINT` + `FILE_ID_INFO`），被替换时拒绝发布并保持替换文件不动；`StagedFork` 改为
  `Option<TempPath>` 并实现 `Drop`，取消/纯内存等直接丢弃路径也在路径身份不符时 `disable_cleanup(true)`，不再按路径删掉
  别人的文件。回归：替换路径后发布失败且未发布、丢弃时不删替换文件、取消 rewind 期间替换临时路径不删它。同步 DESIGN
  `sessions.md`。
- `allowed-tools` 的 Bash/PowerShell 引号作用域改为大小写不敏感，补 kloop 原生小写 `bash(echo '('), read_file`
  用例；同步 DESIGN `skills-commands-hooks.md`。
- 验证：core lib `rollout::sessions::tests` 52、`rewind::tests` 17、`skills::tests` 27 通过；
  `cargo xwin check -p kloop-core --lib --target x86_64-pc-windows-msvc`、fmt 与 `git diff --check` 通过；未跑
  workspace 全量检查、clippy、parity、真实 API 与 Windows 实机。
