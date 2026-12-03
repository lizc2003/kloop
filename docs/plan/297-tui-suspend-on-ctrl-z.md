# Plan 297 — TUI 支持 Ctrl+Z 挂起与外部 SIGTSTP

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；pi e4f50d76d、f8ab362cc）。
> 状态：不做（2026-12-03 用户定，理由见文末）。仅 Unix。行号是 2026-11-20 的读数。

## 问题

1. TUI 在 raw mode 下，Ctrl+Z 只是一个普通按键，kloop 没有处理（`tui` 里 grep 不到挂起相关代码），
   用户无法挂起回 shell，只能退出或另开终端。
2. 外部发来的 `kill -TSTP` 会直接停住进程，终端留在 raw mode，键盘增强与 bracketed paste 都没恢复，
   shell 那头无法正常输入。

pi 两条相关修复：外部 SIGTSTP 与 Ctrl+Z 走同一条路径；剪贴板助手等子进程如果和自己在同一个进程组，会被一起停住，
所以要把它们移出进程组。

## 开工先问用户

- turn 正在进行时按 Ctrl+Z 怎么办（推荐：照常挂起，整个进程冻结；恢复后流式请求若已超时，按现有的流中断重试处理）。
  另一种是只允许空闲时挂起，忙时提示先中断。

## 做法

1. Ctrl+Z：调用 `restore_terminal`（`tui/src/lib.rs:839`）恢复终端，再把 SIGTSTP 恢复为默认处理并 `raise`；
   收到 SIGCONT 后重新进入 raw mode、恢复键盘增强与 bracketed paste，并整屏重绘（inline viewport 要重新定位，
   见教训 38 关于 CPR 的约束）。
2. 外部 SIGTSTP：安装处理器，转到同一条路径。
3. 核对子进程：前台与后台 bash 是否各自 `setsid`（不受挂起影响，后台任务继续跑）；剪贴板、浏览器打开等辅助
   进程若在 kloop 的进程组里，改为独立进程组。
4. DESIGN「TUI」节补一段。

## 验收

- PTY harness（沿用教训 38 的做法，harness 自己应答 CPR）：发 `^Z` 后断言输出了恢复终端的序列、进程处于 stopped；
  发 SIGCONT 后断言重新进入 raw mode 并重绘；外部 `kill -TSTP` 同样。
- 真实终端人工验收一次：挂起、`fg` 回来后输入框与滚动历史正常。

## 结论（2026-12-03 用户定：不做）

读当前代码核对后，前半条成立、后半条要收窄：

- Ctrl+Z 确实被吞：raw mode 关掉 `ISIG`，`^Z` 只是 `Char('z')`+CONTROL；`app.rs:1602` 的
  `on_key` 没有这个分支，未识别键静默消费，用户无法从 TUI 挂起。
- 但「外部 SIGTSTP 让 shell 无法输入」不成立：带作业控制的 shell 在 job 停下时恢复自己的
  termios，`fg` 时再把 job 的 raw 设置还回来。真正的问题是恢复后 kloop 不重绘、也不重新探测
  inline viewport 的 CPR，屏幕上残留 shell 的 suspended/continued 文本并局部错位；另外
  bracketed paste 与 keyboard enhancement 这两个 DEC 模式在挂起期间仍然开着。
- 做法第 3 条基本已满足：工具子进程已各自成组（`process-spawn/src/process_tree/unix.rs:50`、
  `core/src/shell_env.rs:406`），挂起 kloop 不会停后台 bash。

判为不做的理由：能挂起 TUI 只算终端礼仪，收益低频；实现却要把信号处理 defer 到主循环、恢复时
重建 terminal / 重探 CPR / 恢复 DEC 模式并整屏重绘，验收还要在 PTY 里探测 stopped 状态，风险
恰好落在 TUI 最脆的 inline viewport 定位上。用户 2026-12-03 定：不做。
