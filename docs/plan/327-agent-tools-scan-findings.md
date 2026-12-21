# Plan 327 — agent 类工具：补扫第 3 批的发现

> 2026-12-17 立；✅ 2026-12-18 完成。来源：plan 323 第 3 批补扫（`tools/subagent.rs`、`tools/codemode.rs` 与 `codemode/journal.rs`、
> `tools/workflow.rs`、`tools/catalog.rs`、`tools/tool_search.rs`、`tools/run_store.rs`、`agent_mailbox.rs`、`provider_route.rs`）。
> 读代码确认，未运行。行号是 2026-12-17 的读数，开工先按函数定位。

`catalog.rs`、`tool_search.rs`、`agent_mailbox.rs` 没有发现问题。mailbox 的待投递计数在 send、commit、abandon、
shutdown 各条路径上加减一致；单条消息的上限（8KB）小于一批的上限（32KB），队首的消息不会卡住整个批次。

## 1. 错漏

### 1.1 后台 workflow 沿用发起它的那个回合的 stop（中高；机制把握高，语义需用户定）

- 位置：`tools/workflow.rs` 的 `launch_workflow`（约 296–298 行）只替换了 `cancel` 和 `enclosing_execution`，`stop` 仍是
  发起回合的那一个。对照：后台 program（`tools/codemode.rs` 约 428–431 行）和后台 `run_agent`（`tools/subagent.rs`
  约 877–879 行）都换了一个新的 stop。`ToolCtx::stop` 的文档（`tools/mod.rs` 约 568–575 行）写的是「后台 agent 或
  program 带自己的 stop」。
- DESIGN `permissions.md`（约 527–533 行）把「workflow 的子 agent」和前台子 agent、前台 program 列在一起，说它们共享
  调用方的 stop。可是 workflow 总在后台跑（模块文档：always-background）：发起它的回合拿到 workflow-* id 就继续往下走了。
- 触发一：模型在回合 T1 里启动 workflow W，然后在同一回合继续调用别的工具。用户对其中一个与 W 无关的审批答了 No，
  T1 的 stop 被取消。W 之后发起的每个 `agent()`，子回合在第一次检查循环条件时就以 Stopped 结束。正在跑的子 agent
  会在下一轮开头停下。
- 触发二：W 的某个子 agent 里，用户答了 No。如果 T1 还在跑，T1 在当前批次结束后停止；如果 T1 早已结束，这次取消
  只会让 W 剩下的子 agent 全部停掉。
- 建议：`workflow_ctx.stop = CancellationToken::new()`，让 workflow 自己的子 agent 共享一个新的 stop。这样子 agent 里的 No
  只停这个 workflow，和后台 program 一致；父回合里的 No 不再波及它。同步改写 DESIGN 那一句。**开工时问用户**：
  workflow 子 agent 里的 No，是只停这个 workflow，还是也应该结束发起它的回合（现在是后者，前提是那个回合还没结束）。
- 回归：启动 workflow 后取消发起回合 ctx 的 stop，断言 workflow 的 `agent()` 仍然真正运行。

### 1.2 被 No 停掉的普通子 agent 被当成成功结果写进 journal，恢复时直接重放（中；把握高）

- 位置：`tools/subagent.rs` 的 `finish_plain`（约 555 行）对 `EndReason::Stopped` 返回 `Ok`，内容是
  「[the user declined an approval …]」加上子 agent 已经写出的文本。`CoreBridge::call_agent`（`tools/codemode.rs` 约
  666–672 行）和 `WorkflowBridge::call_agent`（`tools/workflow.rs` 约 484–495 行）对所有 `Ok` 都调 `gate.record`，
  `AgentCallGate::record` 不做过滤。
- 触发：前台 program 里，用户在某个 `agent()` 子 agent 里答了 No。父回合的 stop 被取消，这次调用和 program 之后发起的
  `agent()` 都以 Stopped 结束，每一条「用户拒绝了」的文本都作为命中项写进 journal。program 失败后，模型照提示用
  `resume_from_run_id` 恢复，这些调用全部命中缓存，重放的是一份从来没做完的「结果」。1.1 修好之前，workflow 也是这样。
- 建议：Stopped 的结果仍然照常返回给 program，但不写 journal。`Admitted` 现在只带文本，需要把结束原因带出来
  （例如加一个 `memoizable: bool`）。round limit 的部分结果按 DESIGN 属于「子 agent 产出的东西」，继续记录。
- 回归：前台 program 的子 agent 以 Stopped 结束后，journal 里没有这一条；恢复时这次调用走 Miss。

### 1.3 Windows 上运行锁在进程崩溃后不会释放（低；把握高；仅 Windows）

- 位置：`tools/run_store.rs` 的 `acquire`（约 203–237 行）和两个 `Drop`（约 616–630 行）。Unix 用 `flock`，进程退出时
  由内核释放。Windows 用 `create_new` 建 `run.lock`，只在 `Drop` 里删掉；锁文件里写了 PID，但没有任何地方去读它。
- 触发：program 或 workflow 运行时 kloop 崩溃或被杀掉，`run.lock` 留在磁盘上。之后每次 `resume_from_run_id` 都报
  「run … is already active」，只能手动删文件。恢复正是为失败准备的路径。
- 建议：两个平台都改用标准库的 `File::try_lock`。plan 312 已经把另外四处文件锁收成这一种，run_store 是漏掉的那一处。
  Unix 侧保留 `openat` + `NOFOLLOW` 的打开方式，只换加锁调用；Windows 侧锁随句柄关闭释放，`Drop` 不再需要删文件。

### 1.4 小问题（nit）

- `tools/subagent.rs` 约 967–978 行：`sub_history` 的文档段落（「Build the sub-agent's History…」）落在了 `child_history`
  上方，和 `child_history` 自己的文档叠在一起。挪回 `sub_history`。
- `provider_route.rs` 的 `SessionProviderState::restore`（约 955 行）在生产代码和测试里都没有调用方，按 plan 321 的口径
  删掉。（2026-12-17 第 4 批补扫时更正：原先这里还说 `ProviderCatalog::from_provider` 只有测试在用，要改成
  `#[cfg(test)]`。这不对：CLI 的 `--mock` 路径和 server 的 `ServerConfig::new` 都在生产代码里调用它，保持原样。）
- `tools/codemode.rs` 的 `ts_type_kind`/`ts_object`（约 919–965 行）：枚举值用 `format!("\"{v}\"")` 拼接，没有转义；
  属性名也没加引号。MCP schema 里如果有带 `"` 的枚举值或者 `foo-bar` 这样的属性名，`run_program` 描述里的 TypeScript
  声明就是非法的。只影响模型读到的文本，顺手改用 `serde_json::to_string` 转义，并在需要时给属性名加引号。

## 2. 可合并的重复

- `run_agent_admitted`（`subagent.rs` 约 123–257 行）和 `structured_agent_admitted`（约 259–353 行）里，agent_type 查找、
  isolation 解析、model 解析加 `child_route`、worktree 创建与绑定、receipt 的 workspace 捕获逐段相同，只差错误前缀
  （`run_agent` / `workflow agent`），约 60 行。抽成一个 `prepare_child(…, who)`。
- `subagent.rs` 的 `spawn_background`（约 812–829 行）自己又写了一遍「注册失败就收掉 worktree」，`register_child_with_cleanup`
  （约 397–429 行）做的正是这件事。
- `CoreBridge::call_agent` 和 `WorkflowBridge::call_agent` 共用 begin → admit → 调子 agent → record 的骨架，只差错误文案和
  所选的子 agent 入口。1.2 要在 record 前加判断，抽出来以后只改一处。
- 「是不是同一条路由」有两份定义：`SessionProviderState::switch_with`（`provider_route.rs` 约 885–888 行）现场比 4 个字段，
  `FrozenProviderRoute::same_route`（约 1037 行）比 5 个字段（多一个 thinking signature 策略）。同一个 catalog 里两者等价，
  但一份改了另一份不会跟着变。统一用后者。
- `workflow.rs` 新建 run 时把 `prepare_workflow(&source)` 调了两次（约 182、189 行），同一段脚本解析两遍。

## 3. 风险（推不出具体触发场景）

- **worktree 建好之后 receipt 才铸造。** `run_agent_admitted` 和 `structured_agent_admitted` 先创建并绑定 worktree，再
  `mint_agent_receipt(…)?`；`Worktree` 没有 `Drop` 清理，所以铸造失败会留下 worktree 目录和分支。目前推不出铸造失败
  的现实场景。建议在 `?` 前补 `worktree::finish`，或者和 2 的抽取一起处理。
- **切换路由时持有 std `Mutex` 做 IO。** `switch_with`（约 878–934 行）在 session state 锁内调用 `commit`。history 一侧的
  commit（`history.rs` 约 600–625 行）在锁内做请求视图投影，并往 rollout 追加记录，这与 plan 265「持有 std Mutex 时
  不做 IO」的约定相冲突；`freeze()` 每次请求都要拿这把锁。切换多发生在两个回合之间，竞争不大。如果保持现状，就在注释里
  写明原因：需要把 revision 检查和落盘做成一次原子比较交换。
- **`run_program` 在 async fn 里直接做文件 IO。** 建 run 目录、写 source 与 manifest、加锁、`record_attempt`、打开 journal，
  都经同步辅助函数调用，`make async-io` 脚本看不到（与 plan 326 第 3 节同一个缺口）。workflow 同理。量都很小，记录在案。

## 验收

- 1.1、1.2、1.3 在现有测试旁补回归，只跑相关的过滤用例。1.3 的 Windows 侧无法在本机验证，提交信息里如实写。
- 1.1 同步 DESIGN `permissions.md` 中 stop 跟随前台回合树的那段；1.2 同步 DESIGN `agents.md` 中 journal 记录哪些结果的
  说明；1.3 若 DESIGN 里有 run 锁的描述，一并改写（目前没有）。
- 开工时先问用户 1.1 的语义。

## 完成记录

- 1.1 用户同意 workflow 用自己的 stop，与参考项目一致。`launch_workflow` 给 `workflow_ctx.stop` 新建 token，父回合的 stop
  不再波及 workflow，workflow 子 agent 里的 No 也只停这个 workflow；同步 DESIGN `permissions.md`、`tools/mod.rs` 的
  `ToolCtx::stop` 注释。回归：`workflow_children_ignore_the_launching_turn_stop` 用 UI 的 `phase('ready')` 钩子在 workflow
  启动后取消发起回合的 stop，断言子 agent 仍真正采样。
- 1.2 `Admitted` 增加 `memoizable`：`Stopped` 仍返回带说明的 `Ok` 文本，但标为不可记录；`AgentCallGate::invoke`
  统一 begin → admit → 调子 agent → record，并在 record 前判断 `memoizable`。CoreBridge/WorkflowBridge 的
  `call_agent` 改用它并透传该标记；round limit 部分结果仍记录。同步 DESIGN `agents.md`、`tools.md`。回归：
  `stopped_agent_call_is_not_journaled_and_resume_misses` 验证 Stopped 子 agent 不写 journal、恢复时必须重新采样。
- 1.3 `RunDir::acquire` 改用标准库 `File::try_lock`；Unix 仍走 `openat` + `NOFOLLOW`，Windows 打开既有 `run.lock`
  后加锁，`RunLease` 不再删除锁文件（锁随句柄/进程退出释放）。回归：`run_lock_is_released_when_a_child_process_dies`
  起子进程持锁后被杀死，父进程仍能重新拿到锁；Windows 分支未在本机验证。
- 1.4 把 `sub_history` 的文档段落挪回其上方；删掉无调用方的 `SessionProviderState::restore`；TypeScript 声明里枚举值改由
  `serde_json` 转义，非裸标识符的属性名加引号，并补 `ts_type_covers_common_shapes` 断言。
- 第 2 节：`run_agent_admitted` 与 `structured_agent_admitted` 共用的 agent_type/isolation/model/worktree/receipt 准备抽成
  `prepare_child`；`spawn_background` 复用 `register_child_with_cleanup`；`switch_with` 复用
  `FrozenProviderRoute::same_route`；workflow 新建 run 只调用一次 `prepare_workflow`。
- 第 3 节：`prepare_child` 在 receipt 铸造失败时收掉已建好的 worktree；`switch_with` 注释说明持 std Mutex 做 IO 是为了
  revision 检查与落盘成为一次原子比较交换；`run_program`/workflow 经同步辅助函数做的小量文件 IO 仍不被 `make async-io`
  脚本覆盖，记录在案、本次不改。
- 验证：core lib 定向测试 `tools::subagent::` 43 项、`tools::codemode::` 55 项、`tools::workflow::` 16 项、
  `tools::run_store::` 8 项、`provider_route::` 15 项、`agent::stop_tests::` 3 项全部通过；
  `cargo check --workspace --all-targets`、`cargo fmt -p kloop-core`、`git diff --check` 通过；未跑 clippy、parity、
  真实 API 与 Windows 实机/交叉编译。

## 复审修订

- `RunDir::acquire` 的锁文件只用于加锁，不再截断或写入 PID；打开后经
  `fs::validate_private_file` 按句柄拒绝非普通文件、多硬链接，Windows 打开时加
  `FILE_FLAG_OPEN_REPARSE_POINT` 并拒绝重解析点，Unix 补 `NONBLOCK`。补硬链接锁回归
  （拒绝且外部文件内容不变）；Windows lib 交叉编译通过，Windows 测试目标仍被既有 `bash.rs`
  测试参数不匹配挡住。
- `AgentCallGate::admit` 同时观察 `ctx.cancel` 与 `ctx.stop`：命中 journal 前、槽位等待
  的 `select` 与拿到槽位后都检查，停止的 workflow/program 不再启动排队或后续的 `agent()`；
  已启动的子 agent 仍在自己的回合里按既有语义收尾。补 workflow 排队子代理与 program
  stop 回归。
- `dispatch_round` 接受结构化结果前先处理同批已收到的 `stop`，避免有效的
  `structured_output` 把审批 No 覆盖成 `Completed`；补结构化批次回归。
- journal 版本升到 v4，旧 v3 条目（含升级前写入的停止结果）沿既有路径视为缓存未命中，
  不写迁移；同步 code tool 描述、DESIGN `agents.md`、CAPABILITIES 与测试。
- 锁崩溃回归测试先收集结果、回收子进程，再做断言，避免断言失败留下持锁子进程。
- 验证：新增与相关过滤集通过（`tools::run_store::` 9、`tools::workflow::` 17、
  `tools::codemode::` 56、`tools::subagent::` 43、`agent::tests::` 与 `agent::stop_tests::`
  等定向集、`provider_route::` 15），`cargo check --workspace --all-targets`、
  `cargo xwin check -p kloop-core --target x86_64-pc-windows-msvc --lib`、fmt、
  `git diff --check`；未跑 clippy、parity、真实 API 与 Windows 实机。

## 复审修订（二）

- 编排脚本正常返回时，宿主仍按执行自己的 stop 判定终态：workflow 与后台 program 若 stop 已被子代理里的 No
  取消，终态为 Aborted/Cancelled，不写 `result.json`、不投递成功结果；原因保留在 `error.txt` 与回灌摘要里。
  `parallel`/`pipeline` 吞错不影响该判定。补 workflow 与后台 program 的停止终态回归。
- journal 每个版本使用独立文件（当前 `journal-v4.jsonl`），旧 `journal.jsonl` 不再被读取或追加，也不占新版本的
  16 MiB 写入额度；`Journal::open_run` 自己决定文件名。补旧文件忽略与新文件写入回归，同步 DESIGN/CAPABILITIES。
- 结构化批次里普通调用触发 stop/cancel 时，`structured_output` 回执改成未交付的错误结果，与批次最终 Stopped/Aborted
  一致；扩展同批停止回归检查历史回执。
- workflow 排队子代理回归改用 `ItemStarted::SubAgent` 计数断言，修复前第二个子代理已登记并启动时也能失败。
- 验证：`tools::workflow::` 18 项、`tools::codemode::` 58 项、`tools::subagent::` 43 项、含 agent/stop、
  provider_route 与 run_store 的过滤集 201 项通过；`cargo check --workspace --all-targets`、
  `cargo xwin check -p kloop-core --target x86_64-pc-windows-msvc --lib`、fmt、`git diff --check` 通过；未跑
  clippy、parity、真实 API 与 Windows 实机。

## 复审修订（三）

- JS 引擎接收执行自己的 stop：`run_program_with_stop` / `run_workflow_with_stop` 记录在途宿主调用数，stop 先等待这些已启动
  调用收尾，再结束仍挂起的脚本（不再依赖 worker 返回后才发现审批 No）。前台 program 传回合 stop，后台 program/workflow
  传各自的 stop；补引擎、workflow、后台 program 的挂起停止回归（同时验证 workflow 释放运行锁）。
- workflow 的运行锁移入 supervisor，覆盖终态文件写入与投递；`BackgroundExecutions::finish_and_deliver` 先原子占住终态
  裁决，再在 `prepare` 闭包里按同一次裁决落盘并构造投递/生命周期路径，取消先到时不再写出成功文件。补背景执行终态
  准备回调观测取消裁决的回归。
- 结构化回执的接受/拒绝与回合终态统一在异步子目录指令发现之后用同一次 stop/cancel 判定生成；扩展回归检查历史回执不再
  出现 `Structured output accepted.`。
- 验证：`kloop-codemode` 37 项；core `tools::workflow::` 19、`tools::codemode::` 59、
  `tools::background_executions::`/`tools::subagent::` 62、相关 agent 过滤集通过；`cargo check --workspace --all-targets`、
  `cargo xwin check -p kloop-core --target x86_64-pc-windows-msvc --lib`、fmt、`git diff --check`；未跑 clippy、parity、
  真实 API 与 Windows 实机。

## 复审修订（四）

- 审批 No 后，根 Promise 即使先返回，QuickJS 仍会驱动在途宿主调用直到完成。之后提交的宿主调用留在挂起状态，脚本不能靠
  捕获并重试错误持续占用解释器。持续执行的 JS 用现有 CPU burst 上限收尾。新增引擎回归覆盖提前返回、捕获后重试和持续计算。
- 无已接受结构化值的工具批次在写完历史后再检查显式取消，回合顶部也先检查取消再判断轮次上限。回归在最后一轮工具结果写入时
  注入取消。已接受值的结构化回执与终态仍共用写入前裁决。
- 终态文件发布期间，`stop_workflow` 等入口报告正在收尾。回归在发布闭包内请求停止，再模拟文件写入失败，断言最终状态为 Failed。
- 验证：`cargo test --locked -p kloop-codemode` 40 项，core lib 定向过滤共 117 项，格式与 Git 差异检查通过。验证范围为
  本机局部测试，未跑 workspace 全量、clippy、parity、真实 API 或 Windows。

## 复审修订（五）

- 工具结果和 hook 上下文写完后再次检查 `cancel` 与 `stop`，覆盖结构化值交付和重试耗尽。结构化回执确认 schema 校验结果，
  最终是否交付由回合终态决定。回归在写入期间分别注入取消、停止，以及最后一次重试时的停止，同时检查落盘终态。
- 在 JS 发起异步宿主调用时登记，根 Promise 结算后关闭新调用入口并等已登记调用收尾。子代理在这段时间收到审批 No 时，
  workflow 按停止收尾。引擎回归在旧实现复现提前返回，并覆盖无停止和延迟停止两种结果。workflow 回归在父脚本返回后释放子代理采样。
- 验证：`cargo test --locked -p kloop-codemode` 41 项，core lib 定向过滤 98 项，格式、工作树与暂存差异检查通过。
  验证范围为本机局部测试，未跑 workspace 全量、clippy、parity、真实 API 或 Windows。

## 复审修订（六）

- 把 `stop_reason` 检查提到 `classify_outcome` 的终态分类入口（`ToolUse` 除外），普通回合最终采样期间到达的停止/取消现在也以
  `Stopped`/`Aborted` 结束，不再被 `Completed`、provider 错误或截断恢复覆盖；补普通回合 gated sampling 回归。
- 验证：core lib `agent::tests::` 与 `agent::stop_tests::` 定向集、`tools::workflow::`/`tools::codemode::` 78 项通过；
  `cargo check --workspace --all-targets`、fmt、`git diff --check` 通过；未跑 clippy、parity、真实 API 或 Windows。

## 复审修订（七）

- `sample_with_retry` 现在同时检查 `cancel` 与 `stop`：发请求前、可重试失败后的退避前和退避等待中都观察 stop，停止后不再发下一次
  采样请求；`settle_sample` 对 `Terminal`/`Failed`/`Partial`/`Overflow`/`Cancelled` 统一用 `stop_reason` 收尾，避免停止被
  provider 错误覆盖。补重试退避、不可重试失败两个回归。
- 预测性压缩入口和返回后、响应式压缩入口都检查 `stop_reason`，停止后不再发起压缩或下一轮采样；补预测性压缩中停止和
  reactive overflow 前停止两个回归。
- 验证：新增 4 个回归及 core lib `agent::tests::`/`agent::stop_tests::` 过滤集 184 项、`tools::workflow::`/`tools::codemode::`
  78 项通过；`cargo check --workspace --all-targets`、fmt、`git diff --check` 通过；未跑 clippy、parity、真实 API 或 Windows。

## 复审修订（八）

- 自动压缩在每次发送摘要请求前检查 `stop`，遇到错误后再次检查，并在退避中等待停止信号。已发出的摘要请求可以收尾。
  响应式压缩返回后按 `stop_reason` 裁定终态，覆盖摘要失败和无变更。
- 用门闩控制 provider 在无输出时失败，分别覆盖普通采样的不可重试错误、超窗，以及响应式摘要的 503 退避、超窗和不可重试失败。
  503 用例用暂停时钟确认停止无需等完退避，三个摘要用例均断言只发出一次摘要请求。
- 验证：core lib 压缩、分支摘要和相关停止路径定向 82 项通过，格式和工作树、暂存差异检查通过。验证范围为本机局部测试，
  未跑 workspace 全量、clippy、parity、真实 API 或 Windows。
