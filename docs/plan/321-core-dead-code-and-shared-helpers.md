# Plan 321 — core 整理：死代码与重复的 helper

> 2026-12-08 立；✅ 已实现（2026-12-16）。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。调用点用脚本列出后逐个 grep 核对过；本 plan 不改行为。

## 1. 没人调用、或只为测试存在的公开函数

- 全仓零调用，直接删：
  - `Config::effective_permissions`、`Config::effective_sandbox`；
  - `protocol` 的 `requires_exact_reasoning_replay`、`matches_attempt`。
- `compact::run_compaction` 与 `CompactionStats`：注释自称"兼容旧的只返回统计的公开 API"，生产路径全走 `compact_once`，
  与"不考虑兼容性"相违。测试改调 `compact_once` 后删掉。
- 只被测试调用、未标 `#[cfg(test)]`，逐个改 `#[cfg(test)]` 或删（开工时重新跑一遍调用点核对，行号会漂）：
  - `Config::effective_system`、`Config::base_workspace`；
  - `diff::file_change_preview`、`History::rebase`、`Permissions::sandbox_escalation_remembered`；
  - `WorkspaceIdentity::project_available`、`SessionProviderState::set_effort`；
  - `Rollout::new_with_runtime`、`new_with_runtime_and_route`、`new_subagent`；
  - `sessions` 的 `repair_stats`、`shell::strip_wrappers`、`sandbox::seatbelt_profile`、`Scheduler::with_clock`。
  集成测试 crate 需要的公开函数（web `with_base`、provider `mock_recording` 等）不动。

## 2. 重复的 helper

- `create_private_dir_all`：`memory.rs` 与 `session_store.rs` 逐字相同。保留 `session_store` 那份（它有"只限制新建层级"的注释），
  改成 `pub(crate)`。
- "replace the symlink … with a real directory" 文案：`session_store::linked_private_dir` 与 `cli/src/project_store.rs` 各写一遍，
  测试里还有三处字面量。core 导出 `linked_private_dir_fix(path) -> String`，CLI 与测试都调用它。
- 单复数拼接：`tools/search.rs` 有私有的 `plural`；`memory.rs`、`commands/memory.rs`、`worktree.rs`（两个函数里 file / commit
  各写两遍）、`cli/src/project_store.rs`、`cli/src/mcp_auth.rs`、`tui/src/session_picker.rs` 都是手写。
  放到 kloop-protocol 的展示 helper 旁（与 `clip_chars` 同处），各处复用。
  `worktree.rs` 的 `remove_for_session` 与 `format_remove_message` 共用一个 `describe_changes`。
- 有界读取（保留前缀、统计总量、截掉半个 UTF-8、capped 标志）：`hooks.rs` 的 `read_capped` 与 `tools/bash.rs` 的
  `BoundedStream::push` 逻辑和注释几乎逐句相同。抽 `CappedPrefix`。
- 后台执行收尾（`finish_registration`、投递或 notify、`background_registry::emit`）：`tools/codemode.rs`、`tools/subagent.rs`、
  `tools/workflow.rs` 各一遍。`BackgroundExecutions` 提供 `finish_and_deliver`，各处只构造自己的 `InboxItem`。
- `agent.rs` 里"未开始就结束"的 `TurnOutcome` 字面量重复（driver 里也有一份），十余处 `Ending { text: None, structured: None, … }`。
  加 `TurnOutcome::not_started(reason)` 与 `Ending::stop(reason, rounds)`。
- `agent/sampling.rs`：`finish_open_items(…, Failed)` 三处相同调用；`open_item` 的空 AssistantMessage / Reasoning 构造各两处。
- 日期：`context::utc_timestamp` 与 `rollout/sessions::timestamp_id` 各自从秒数拆时分秒；`civil_from_days` 放在 `rollout/sessions.rs`
  却被 `context` 用。收到一个小模块。

## 3. 零碎

- `agent.rs` 的 `dispatch_round` 对同一批 blocks 两次 filter_map ToolUse 加 normalize；`dispatch_structured_tools` 与
  `dispatch_tools` 又各 normalize 一次。改成先收集一次。
- `remind_todos`、`remind_changed_reads`、`remind_background_shells`、`drain_local_mailbox` 返回 bool，调用方全部忽略。
  若测试也不用，就改成 `()`。
- `Event::as_note` 末尾是 `TodoUpdated(_) => None, _ => None`，通配符违背"match 尽量穷尽"，新增事件会默认静默。改成穷尽列举。
- `tools/fs.rs` 的文本读取上限、edit 读取上限借用的是 `image::MAX_IMAGE_BYTES`。独立出 `MAX_TEXT_READ_BYTES`，值不变。
- `shell.rs` 的 `tree_writes` 与 `permissions/argv_roles.rs` 的通用遍历器 + TREE spec，是同一份选项表上的两个遍历器，
  目前都偏保守、没发现分歧。可选：让 `tree_writes` 复用通用遍历器。

## 实施记录（2026-12-16）

- **零调用**：删除 `Config::effective_permissions`、`Config::effective_sandbox`、`kloop-protocol` 的
  `requires_exact_reasoning_replay` 与 `matches_attempt`。`compact::run_compaction` 不再是生产 API，只留
  `#[cfg(test)]` 的 route 包装给现有用例；`CompactionStats` 删除，用例改断言 `CompactionReceipt` 字段。
- **只被测试调用**：`Config::effective_system`/`base_workspace`、`diff::file_change_preview`、
  `History::rebase`、`Permissions::sandbox_escalation_remembered`、`WorkspaceIdentity::project_available`、
  `SessionProviderState::set_effort`、`Rollout::new_subagent`、`sessions::repair_stats`、`shell::strip_wrappers`
  改为 `#[cfg(test)]`。`Rollout::new_with_runtime`/`new_with_runtime_and_route`、`sandbox::seatbelt_profile`、
  `Scheduler::with_clock` 被 server/cli 的测试当依赖使用，`#[cfg(test)]` 管不到别的 crate，保留公开。
- **重复 helper**：`create_private_dir_all` 收进 `session_store`（`pub(crate)`）；`linked_private_dir_fix`
  公开给 CLI 与测试共用；`kloop_protocol::plural`/`plural_noun` 放到 `clip_chars` 旁；`worktree` 的
  两处丢弃文案共用 `describe_changes`；`CappedPrefix` 收拢 hooks 与 bash 的有界前缀（`truncate_incomplete_utf8`
  一并搬到新模块）；`BackgroundExecutions::finish_and_deliver` 收拢三种后台执行收尾；
  `TurnOutcome::not_started`/`Ending::stop` 收拢字面量；sampling 的失败收尾与空 item 构造收成小 helper；
  `utc` 小模块收拢 `civil_from_days` 与三种时间格式。
- **零碎**：`dispatch_round` 每轮只收集、归一化一次 tool_use；`remind_changed_reads`、`drain_local_mailbox`
  丢掉没人看的 bool（`remind_todos`/`remind_background_shells` 的返回值测试在用，保留）；
  `Event::as_note` 穷尽列举；`fs` 独立 `MAX_TEXT_READ_BYTES`。`tree_writes` 复用通用遍历器是可选条目，未做。
- 验证：`cargo test -p kloop-core --lib` 1656 项通过（2 ignored）；`cargo test -p kloop-tui --lib session_picker`
  14 项、`cargo test -p kloop --bin kloop project_store` 15 项、`mcp_auth` 22 项通过；
  `cargo check --workspace --all-targets`、`cargo clippy -p kloop-core --lib`（仅既有 3 条告警）、
  `cargo clippy -p kloop-protocol -p kloop-tui -p kloop --bins`、`cargo fmt --all` 通过。
  未跑 workspace 全量测试、`make check`、parity、真实 API。

## 复审修订（2026-12-16）

- `dispatch_round` 归一化一次后仍把结果交给会再次归一化的 `dispatch_tools`，双层 `call_tool` 因此被
  解开两层并执行内层工具；子目录指令发现只看一层，执行与 `AGENTS.md` 加载也随之分叉。拆出
  `dispatch_normalized_tools`：普通与结构化回合把已归一化的调用直接交给它，`dispatch_tools` 只作为
  “先归一化再执行”的外部入口。普通与结构化回合各补一条回合级回归用例：双层包裹的 `call_tool` 必须报
  `envelope reached execution without being unwrapped`，且不能返回内层工具的结果。两条用例都曾在临时换回
  旧入口时变红。`rust/design/mcp.md` 写明每轮只解一层、嵌套信封停在执行入口。
- 验证：`cargo test -p kloop-core --lib` 1658 项通过（2 ignored）；`cargo fmt --all -- --check`、
  `git diff --check` 通过。

## 验收

- 只做整理：编译加相关模块的现有测试；不新增行为测试，被删除的测试 helper 的调用点改到新位置。
- 提交信息写明删除了哪些公开函数。
