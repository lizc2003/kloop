# Plan 310 — `/provider` 收成一份实现 ✅

> 2026-12-08 立，同日完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。主问题已读代码复核，未运行。

## 问题

- `/provider` 有两份实现：
  - TUI 与 plain 经 `commands::run_with_provider_state` 走 `core/src/commands/provider.rs` 的 `run` + `apply`；
  - server 的 `ThreadWorkerMsg::ProviderCommand`（`server/src/worker.rs`）走 `core/src/driver.rs` 的
    `SessionDriver::provider_command`。
- `apply` 切换前检查目标模型声明的 effort 列表（`catalog().effort_supported`），不支持就当场拒绝。注释写明了原因：
  放过去要到回合中途才收到 400。driver 版直接调 `history.switch_provider`，没有这一步。
- 场景：某模型声明 `efforts = ["low", "medium"]`，server 客户端发 `/provider p m high`。切换成功并落一条路由修订，
  下一回合请求被 provider 拒绝。同样的输入在 TUI 里会被当场拒绝。
- 其余重复：driver 的 `parse_effort_level` 与 `commands::provider::parse_level` 逐字相同；USAGE 与
  "provider unchanged / switched / switch failed" 三种输出文案各写一遍。

## 做法

1. `commands::provider` 的 `parse_level` 与 `apply` 放宽到 `pub(crate)`。再抽一个把 `SwitchOutcome` 渲染成那三种文案的函数，
   两边共用。
2. `SessionDriver::provider_command` 只保留 driver 自己的职责：
   - 解析参数个数；
   - 调 `apply`；
   - 成功时 `clone_with_provider_route`，并返回 public route。
   删除 `parse_effort_level`。
3. `apply` 在时间线为空时先补初始路由。server 建线程时已经调过 `adopt_or_initialize_provider_route`，这一步对它是
   no-op，不改变行为。

## 开工时定

- `server/src/methods/turn.rs` 对 `/provider` 形式的 `turn/start` 仍分配并返回一个 turn id，注释说明这是有意的：
  没有事件会携带它。但按"等 `turn/completed`"约定等待的客户端会挂住。是否改响应形状（例如 `turn: null` 或
  `"command": "provider"`），属于协议变化，**问用户**。不改就在 DESIGN 的 server 协议段写明。

## 验收

- server 集成测试：目标模型声明的 efforts 不含所选级别时，`/provider` 返回拒绝文案，且不追加路由修订。
  现有的"先发路由再发成功行"测试仍通过。
- core 单测：driver 与 commands 两条入口对同一组输入给出相同文案。
- DESIGN 中 `/provider` 段改为"单一实现，两种前端共用"。

## 完成（2026-12-08）

- `SessionDriver::provider_command` 直接调 `commands::provider::run`（`commands` 里以 `run_provider` 重导出），删除 driver 中
  逐字重复的 `parse_effort_level`、USAGE 和三种结果文案。没有按原计划放宽 `apply`/`parse_level` 可见性：整个命令只有一份，
  比把内部函数拆给 driver 更少重复。server 因此也做目标模型的 effort 校验；bare `/provider` 在 server 上同样打印 provider 列表，
  与本地一致。
- 用户定：不考虑兼容性，`/provider` 形式的 `turn/start` 返回 `{"turn": null}`，不再分配一个无人使用的 turn id。
- 测试：core driver 定向 10 项（含新用例 effort 拒绝、两条入口同文案）；server `provider_command` 定向 4 项（含新用例 effort 拒绝），
  "先发路由再发成功行"仍通过。
- DESIGN：`rust/design/tui.md` 的协议段、`rust/design/skills-commands-hooks.md` 的 `/provider` 段已同步。

### 复审修订（2026-12-08）

- `turn/start` 的 `/provider` 响应改由 worker 发出：`turn_start` 返回 `Ok(None)`，worker 在
  `running.store(false)` 之后发送 `{"turn": null}`，与 `thread/provider/switch` 同一模式。客户端按请求 ID
  匹配回包来判断命令完成。先发的 `system` 通知承载输出，排队的投递仍可能先于客户端的下一条请求占用线程。
  这两点已同步到协议说明和代码注释。教训 467。
- 方法表补上 `turn/start → {turn:null}`，不必读到后面的命令段才知道。
- 入口一致性测试的本地一侧改走 `commands::run_with_provider_state` 完整派发，覆盖命令识别与参数拆分。
- 测试：core driver 10 项、server 集成 60 项通过（含响应排在 system 结果之后的新断言）。
