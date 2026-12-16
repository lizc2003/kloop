# Plan 320 — 会话落盘失败经 Ui 提示；回合终止行与 history 小整理

> 2026-12-08 立；✅ 2026-12-15 完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。读代码确认，未运行。

## 1. 落盘失败不再直接写 stderr

- `core/src/history.rs` 的 `persist_into` 在 rollout 写失败时 `eprintln!` 一行，然后放弃落盘。这是 core 生产代码里唯一一处直接写
  stderr（其余 print 都在测试工具里）。
- CLI 刻意在 TUI 运行期间把警告转成 note（`cli/src/main.rs` 里有说明：stderr 会和画面抢终端），这里绕过了它。
  磁盘满或权限变化时，TUI 画面被一行裸 stderr 打乱，而这恰好是用户唯一一次得知"之后不再落盘"的机会。
- 做法：
  - History 记一个待发警告，`persist_into` 只负责置位；
  - agent 循环在回合边界、回合结束时取出，经 `Ui` 发 `warning_note`；
  - server / headless 走同一个事件；
  - 每个会话只提示一次。
  `request_view` 里的 `SessionStubStore` 也经 `persist_into`，同样受益。

## 2. 结构化回合 schema 无效时也写终止行（待复核）

- `core/src/agent.rs` 的 `run_structured_turn_in_context` 在 `validate_schema` 失败时直接返回，绕过了 `run_turn_with_options`。
  后者的注释承诺"每个出口都记录终止状态"。
- 开工先确认：workflow 调用方在这之前是否已经记录了子回合的输入。记录了就补 `record_turn_terminal`，或把校验挪进
  `run_turn_with_options` 的前置检查；没记录就在注释里写明这个出口不算回合。

## 3. history 小整理

- 大输出落盘时，对同一字符串做 4–5 次全量字符遍历：`offload_text` 计数，`spill_to_disk` 计数并数行，
  `preview` 的 take、rev、count 再各一遍。改为算一次传下去，`preview` 用 `char_indices` 定位头尾切片。
- `record_committed` 与 `record_provider_assistant` 都重复"取 boundary → persist → push → boundary+1"，
  `projected_continuity` 又抄一次取 boundary。抽 `next_boundary()` 与 `push_persisted()`。

## 验收

- 用 `inject_append_failure` 让一次写失败：Ui 收到一次 warning note，stderr 没有输出，后续回合不重复提示。
- 第 2 条按复核结果补测试。
- spill 前后的 pointer 文本逐字节一致。

## 完成记录（2026-12-15）

1. `History` 新增 `persistence_warning`：`persist_into` 失败时只置位（不再 `eprintln!`），
   `request_view` 的 `SessionStubStore` 也接同一个槽位。`agent.rs` 的
   `report_persistence_warning` 在每轮边界、`run_turn_with_options` 的各个出口（含结构化作废、
   路由初始化失败、hook 阻止、静默中止）取出并经 `Ui` 发 `warning_note`；server/headless 由既有
   `Event::Note` 投影拿到，每个会话只提示一次。core 生产代码已无直接写 stderr 的路径。
2. 复核结果：workflow 的真实入口在 `structured_agent_admitted` 就校验 schema，早于创建子代理、
   写 prompt，所以那条路径根本不会产生子会话，也不需要终止行（错误作为被拒的 `agent()` 调用回到
   workflow）。`run_structured_turn_in_context` 里原来的校验挪进 `run_turn_with_options` 前置检查，
   保留为绕过准入的调用方的兜底：这类回合可能已经有落盘的 prompt，因此出口仍写 `turn_terminal`；
   测试直接驱动这一层，文档不把它说成 workflow 的实际行为。
3. `next_boundary()` / `push_persisted()` 收拢三处重复；`offload_text` 只数一次字符数并传给
   `spill`/`spill_to_disk`/`preview`，`preview` 改用 `char_indices` 定位头尾切片（不再收集
   `Vec<char>`、不再重复计数；尾部起点按 `rev().nth` 从末尾数，工作量与输出长度无关）。
   新增等价性测试钉住预览逐字节不变。

### 复核补修（2026-12-15）

- `/compact` 在回合循环之外改 History，原先写盘失败只留下警告，成功文案照旧。现在命令自己取出
  警告并附在 `SlashResult` 文案后（“继续不落盘”），不依赖后续回合补发。
- `/rewind` 在 `history.flush_approval_backlog()` 之后就把旧 History 换成分支，失败的警告会永久
  丢掉。现在旧会话的失败进 `Rewound.notes`。
- 同一处也补上了新分支自己的失败：复制缓存占位记录、采纳路由或写回退摘要失败都会留在分支的
  History 里，而 TUI 切到分支后用户可能直接退出。现在回退返回前一并取出，写入 notes。
- 待发警告只存原始错误，由各调用方按文件措辞：旧会话那条说“previous session file could not be
  updated; the new branch is a different file”，不会让用户误以为新分支也停了落盘。
- 直接写 `Rollout` 而带返回值的路径（`append_initial_route`、`append_provider_route_changed`、
  `append_runtime`）原先失败时只返回错误，poisoned writer 仍挂在 History 上、也不记待发状态。
  现在统一走 `persist_direct`：确认 writer 被 poison 才丢弃并记下原始错误，纯校验拒绝不动 writer。
  于是回退在路由采纳失败并回落到分支旧路由时，仍会在 notes 里带“branch file could not be updated
  … this session is running in memory only”，而不是等下一次写入。
- 回退在切换前的错误出口（例如摘要已写入旧会话的诊断后，`replace_session` 的调度器存储读失败）
  现在经 `Ui` 报出旧会话已停止落盘，因为用户仍留在旧会话；取消的回退也走同一出口。`/compact`
  的路由初始化失败出口同样带出这条警告。
- 丢弃 writer 时把 `next_memory_boundary` 接续到文件已到的 `next_seq`（`persist_into` 返回它，
  `persist`/审批积压/请求占位与 `persist_direct` 都采用），`push_persisted` 只增不减：否则内存
  里的推理消息会拿到早于最后一条路由记录的 boundary，下一次请求会按 provenance 区间拒掉整段历史。
- `/provider`、`/model`、`/effort` 的切换错误与 server 的同步切换回包现在都带出待发失败，不依赖
  下一回合；同时修掉新测试里在断言失败路径上二次锁同一把 mutex 的写法。

验证：`cargo test -p kloop-core --lib` 1655 项通过（含新增的落盘警告、schema 终止行、预览等价性、
/compact、/rewind 两个文件写失败、直接写失败、回退错误/取消出口、路由命令写失败与内存 boundary
回归用例），`cargo clippy -p kloop-core --lib`（仅既有告警）、`cargo fmt -p kloop-core
-- --check`、`cargo check -p kloop-server`、`git diff --check` 通过；未跑 workspace 全量、
parity、server 测试、真实 API。

### 审批积压与消息序号（2026-12-16）

写消息时先刷一次审批积压，再取实际落盘序号并构造消息。助手消息用这个序号填写来源，写入时直接追加。
新到的审批记录下次写入时再刷。回归用例预置一条审批记录，验证它先于助手消息落盘，随后重新打开会话并比较消息。

验证：回归用例在旧实现上复现来源序号校验失败，修复后 `kloop-core` 的 `history::` 44 项和 `rewind::`
13 项通过，core fmt 与差异检查通过。未跑 workspace 全量、parity、真实 API。
