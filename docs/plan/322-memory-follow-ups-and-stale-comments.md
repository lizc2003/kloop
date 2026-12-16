# Plan 322 — memory 模块收尾与过期注释 ✅

> 2026-12-08 立；2026-12-16 实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。读代码确认，未运行。

## 1. memory（plan 307 的后续）

- **正文换行规范化丢空行**：`memory.rs` 的 `sanitize_content` 把单独的 `\r` 换成 `\n` 时，若结果已以 `\n` 结尾就丢弃它。
  `"a\r\rb"` 变成 `"a\nb"`，`"a\n\rb"` 同理。改成先 `replace("\r\n", "\n")` 再 `replace('\r', "\n")`，条件分支删掉。
- **在 runtime worker 上阻塞**：`tools/dispatch.rs` 直接同步调用 `memory_tool`，而 write / delete 会
  `StateLock::acquire`（阻塞 flock）并 fsync 两次。plan 265 的原则是同步磁盘 IO 放 blocking pool。
  另一个会话正持锁写同一项目记忆时，会阻塞 tokio worker。用 spawn_blocking 包一层。
- **重复检查**：`list()` 对每条都调 `read()`，而 `read()` 每次都重做 `validate_name` 和 `check_dir`（两次 symlink_metadata）。
  抽不重复校验的内部读取。索引只需要 frontmatter，可以不读正文。
- **三份相同的 match**：`check_dir`、`check_parent`、`ensure_dir` 是三个几乎相同的 match，`delete` 又自己 `symlink_metadata` 一次。
  收成一个"存在 / 不存在 / 错误"的检查。
- **渲染格式散落**：
  - 条目行 `"- {} — {} ({})\n"` 在 `render_list` 与 `render_index` 各一份；
  - 全文格式在 `tools/memory.rs` 与 `commands/memory.rs` 各一份；
  - 类型列表 join 在 `tools/memory.rs` 两处。
  加 `MemoryEntry::index_line()`、`MemoryEntry::render_full()`、`MemoryType::names()`。
- **write 结果里的单复数**："omits the oldest 1 entries"。改用 plan 321 的 plural helper；321 未做就先就地处理。
- **schema 写死上限**：schema 的 name pattern 写死 `{0,63}`，改成从 `MAX_NAME_BYTES` 派生。
- **重复的慢测试**：`the_index_omits_the_oldest_entries_but_list_keeps_them` 与
  `index_truncates_to_the_byte_budget_and_stays_closed` 重叠，且各写 80 个带 fsync 的文件。合并；截断逻辑直接用
  `index_for` 在内存条目上测。

## 2. 过期或放错位置的注释

- `agent.rs`：`merge_invalid_results` 的文档注释挂到了 `journal_tool_calls` 上，rustdoc 把两段拼在一起。挪回去。
- `tools/builtin.rs`：`Builtin::Memory` 的 Gate 注释写"所有深度都能经自己的工具写"。R1 之后 depth > 0 与 run_program 内层都拒绝写删。
- `config.rs`：`Config::project_memory` 注释写"读取失败时为 None"。R5 之后打开失败走 `open_unindexed`，store 保留。
- `config.rs`：`fresh_session` 的解构把 `project_memory` 放在"Process-level: shared as they are"组，实际它在下面被 reload。
  这个解构存在的意义就是让人判断每个字段归哪边，挪到会话级那组。
- `agent/sampling.rs`：`sample_with_retry` 的注释列举注入内容，漏了 plan-mode 提示与 project memory。
  改成"内容见 `agent::injected_segments`"，不再重复列举。
- `state_lock.rs`：`StateLock::file` 上叠了两段文档注释，合并。
- plan 307：R1 正文写"主 agent 的 run_program 内层调用是独立行，不受影响"，落地结果却拒绝 `from_program` 写删。
  在 R1 处注明已被落地结果取代。

## 验收

- memory 单测：`\r\r` 保留空行；合并后的截断测试仍覆盖"最旧的被丢、list 完整、索引不超过 8 KiB、以闭合标签结尾"。
- 工具测试：write / delete 走 spawn_blocking 后，四个动作的现有测试通过。
- 注释类改动按"不改代码"的规则核对差异。

## 验证（2026-12-16）

- `cargo fmt -p kloop-core`；`cargo test -p kloop-core --lib memory::` 24 项通过（含 memory、`/memory`、memory 工具四动作与截断、`\r\r` 回归）；`cargo test -p kloop-core --lib project_memory` 3 项通过。
- `git diff --check` 通过；未跑 workspace 全量、clippy、parity、真实 API。

## 复审追加修复（2026-12-16）

- 索引读取：`read_frontmatter` 读取套回 `MAX_FILE_BYTES` 上限；frontmatter 闭合后校验剩余正文是合法 UTF-8（不保留内容），正文损坏的条目与 `list` 一样从索引跳过。
- 取消与写删：`write_cancellable` / `delete_cancellable` 在拿到 `memory.lock` 后检查取消 token，工具传入 `ctx.cancel`；派发层在等锁期间取消时不再修改磁盘。补取锁后取消检查与派发层 write / delete 取消回归测试。
- 验证：`cargo fmt -p kloop-core`；`cargo test -p kloop-core --lib memory::` 27 项通过；`git diff --check`。未跑 workspace 全量、clippy、parity、真实 API。

## 复审追加修复二（2026-12-16）

- 取消与提交竞争：新增 `CommitGate` 原子状态（`Pending / Cancelled / Started`），派发取消与 `write`/`delete` 提交前检查二选一胜出；提交已开始时派发器继续等待并回报真实结果（含写后索引扫描），取消胜出时磁盘不变。状态经 `PreparedExecution` 传入 `memory` 阻塞任务。
- 确定性测试：等锁取消测试改用 `LockGate` 探针同步“进入取锁路径”和“离开 store 调用”，取消后先释放 OS 锁、等任务退出再检查磁盘；新增 `ScanGate` 在写后索引扫描前暂停，覆盖提交已开始后取消仍返回 saved 的路径。
- 验证：`cargo fmt -p kloop-core`；`cargo test -p kloop-core --lib memory::` 29 项通过；`cargo test -p kloop-core --lib cancellation_` 8 项通过；`git diff --check`。未跑 workspace 全量、clippy、parity、真实 API。

## 复审追加修复三

- 写后暂停测试收到扫描到位信号后，在放行前直接轮询派发。测试持有的放行通道在断言失败时也会关闭。等锁取消测试有界等待派发结果，超时也先释放文件锁。
- `memory_tool` 包装只在测试构建中编译。`cargo test --locked -p kloop-core --lib memory::` 29 项通过，`cargo check --locked -p kloop-core --lib` 通过。
