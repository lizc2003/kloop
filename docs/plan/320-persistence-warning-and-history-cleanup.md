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
2. 复核结果：workflow 子回合在 `child_history` 里先 `record` 了 prompt，所以 schema 无效不是
   “没发生过的回合”。校验挪进 `run_turn_with_options` 前置检查，该出口经同一个
   `record_turn_terminal` 写终止行；`run_structured_turn_in_context` 只剩转发。
3. `next_boundary()` / `push_persisted()` 收拢三处重复；`offload_text` 只数一次字符数并传给
   `spill`/`spill_to_disk`/`preview`，`preview` 改用 `char_indices` 定位头尾切片（不再收集
   `Vec<char>`、不再重复计数）。新增等价性测试钉住预览逐字节不变。

验证：`cargo test -p kloop-core --lib` 1649 项通过（含新增的落盘警告、schema 终止行与预览等价性用例），
`cargo clippy -p kloop-core --lib`（仅既有告警）、`cargo fmt -p kloop-core -- --check`、
`git diff --check` 通过；未跑 workspace 全量、parity、真实 API。
