# Plan 300 — 前台 bash 超时后转后台，而不是杀掉

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；opencode 966168800c、b80a3891a4）。
> 状态：✅ 已实现（2026-12-03）。行为变化，三个开工问题已由用户拍板。

## 问题

前台 `bash` 的 `timeout_ms` 到点后杀掉命令，返回已经打印的输出加 `[timed out after N ms]`
（DESIGN「Foreground bash lifecycle」节；`core/src/tools/bash.rs:1066`）。长测试、长构建超时后，模型
只能加大超时从头再跑，前面跑过的那段全部浪费。

opencode 这段时间先加了"超时后转后台"，随后改为默认行为。kloop 已有后台 bash（DESIGN「Background bash」节：
独立进程树，输出在 fd 层直接写入 `offload/bg-*.out`，配合 `bash_output` 等待与读取）。

难点在启动方式不同：前台经管道由 reader task 捕获输出，后台一开始就把 fd 接到文件。超时转后台意味着把一个
已经在跑、输出走管道的进程接管过来，要有一个转运 task 把管道内容续写进后台输出文件，并在 registry 里登记。

## 开工已定（2026-12-03）

1. **默认转后台**，不加参数。`timeout_ms` 从此是转后台的阈值，不再是杀进程的期限。
2. 结果复用现有格式：超时前捕获的输出（含 30k 内联上限与 spill 规则）、一行说明、后台 ID、输出文件
   路径，以及阻塞 `bash_output` 的示例；不再报 `[timed out after N ms]`。
3. **与普通后台一致，不设总时长上限**。安全网仍是 `stop_bash`、1 GiB 输出文件 watchdog 和会话关闭。

## 做法

1. 核对结果：前后台都用 `spawn_process_tree`，已经是完整的独立进程组 / Windows Job，不需要统一启动方式。
2. 超时时不杀进程：先创建 `bg-*.out` 并登记 registry，再把两个前台 capture 的已捕获前缀写到文件开头，
   并把 reader 从有界捕获切换到有界转发通道（8 KiB chunk、16 个槽位，给子进程反压）；随后 monitor 接管
   `ProcessTreeChild` 与 reader/writer，完成时等输出写完再发后台完成通知。
3. 沙箱与审批不变：进程继续在原来的沙箱里运行，`BgSandbox` 元数据按超时那次 attempt 的策略记录。
4. PowerShell 不同步：后台 registry 只有 bash，PowerShell 没有 `background` 工具；plan 模式也不能留下
   后台工作，调度检查没有模型 turn 使用返回值。三者保持原来的 kill + `[timed out after N ms]`。
5. DESIGN「Foreground bash lifecycle」「Background bash」已改写；工具描述说明 `timeout_ms` 到期转后台。

## 完成记录（2026-12-03）

- 前台超时现在默认 `OnForegroundTimeout::MoveToBackground`；plan 模式、scheduler、PowerShell 走
  `Kill`。转后台失败（registry 已关闭、文件创建失败）时回退到 kill，并在结果里说明没能继续。
- 验收：`a_foreground_timeout_moves_the_command_to_the_background`（超时前后的输出、顺序、完成生命周期）、
  `promoted_output_keeps_forwarding_more_than_the_channel_buffer`（超过通道缓冲的输出完整落盘）、
  `a_closed_registry_keeps_a_timed_out_foreground_command_killed`（回退）与原有
  `foreground_cancellation_reaps_term_ignoring_child_and_grandchild`（Ctrl+C 仍按 `interrupted` 杀树）。
  `cargo test -p kloop-core --locked tools::bash::` 94 项通过；真实 seatbelt 用例按既有规则在 kloop 沙箱内跳过。
- 未跑 `make check`、parity、真实 API、Windows 目标检查。

## 审查修正（2026-12-03）

- **plan59 验收**：`emit_plan59_acceptance_report` 的前台超时用例改为断言转后台回执、提取 ID 并
  `stop_bash`，不再期待错误结果。
- **无沙箱计划模式**：`run_foreground_bash` 直接看 `workspace.permissions.mode()`；Plan 模式不论
  `SandboxPlan` 是 `PlanReadOnly` 还是 `None` 都禁用转后台。新增 executor 级回归。
- **Program 与注入命令**：Program 没有 `bash_output`/`stop_bash`，注入的 `!cmd` 要同步消费完整输出，
  两者都走 `Kill`。`bash_tool` 按 `ctx.from_program` 选择；新增 `bash_tool_with_timeout` 给注入路径。
- **输出丢失不得报成功**：`finish_forwarded` 返回 reader/writer 的失败或未按时收尾；monitor 以
  `Failed` 报告，并在超时后中止 writer，避免完成通知之后继续写文件。新增 writer 失败回归。
- **post_tool hook 取消**：`BashToolOutput.handoff` 经 `ToolExecution` 传给 dispatch；handoff 为真时
  不在 hook 前清 `foreground_shell_started`，取消会等 hook 结束并保留回执。新增 hook 期间取消回归。
- 验证：`tools::bash::` 94 项、`tools::tests::` 44 项、`tools::scheduler::` 4 项、`tools::builtin::`
  6 项、`emit_plan59_acceptance_report` 通过；fmt 与 clippy（豁免 tool_search 既有 lint）通过。

## 第二轮审查修正（2026-12-03）

- **按调用方实际可用的工具决定超时策略**：`bash_tool` 现在要求 `bash_output` 与 `stop_bash` 都在
  调用方的 allowlist / catalogue / surface 里才允许转后台；受限子 Agent 只有 `bash` 时回到 `Kill`。
  新增 allowlist 回归。
- **写盘失败在运行期就结束进程**：writer 写/刷失败时直接 `terminate()` 对应进程树，不再让常驻命令在
  reader 丢弃输出的情况下继续显示 `running`；随后 monitor 以 `Failed` 报告。writer 失败回归同时断言
  仍在 `sleep` 的进程树被终止。
- **writer 终态**：删掉 writer 的超时 abort。确实需要等 writer 任务结束后才发终态；abort 只能结束异步
  任务，无法收回已经提交给 `tokio::fs::File` 阻塞线程的写入。读者结束后 writer 只剩有界通道尾部要刷，
  磁盘卡死时宁可延迟完成，也不发布一个仍会增长的文件。DESIGN 同步改写。
- 验证：`tools::bash::` 96 项通过；writer 失败用例用只读文件触发写失败，并断言仍在 `sleep` 的进程树
  被终止。fmt 通过。真实 seatbelt、`make check`、parity、Windows 未跑。

## 第三轮审查修正（2026-12-04）

- 全局 `deny` 禁用 `bash_output` 或 `stop_bash` 时，前台超时继续采用终止语义。检查只读整工具规则。
- 有输出积压时连续写，通道清空时调用 `flush` 等待最后一笔写入结果。底层写入已由 Tokio 提交，
  这里无需发起磁盘同步。monitor 在进程运行期间观察 writer 的结果，写入失败时请求终止，交给已有
  watchdog 重试。回归用例保持发送端打开，并模拟第一次终止失败。
- 验证：core 定向 26 项通过，覆盖后台 Bash、权限规则、hook 中断和 Plan 59 验收。fmt 与差异检查通过。
  未跑真实 Seatbelt、Windows、`make check`、parity 或真实 API。
