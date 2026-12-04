# Plan 304 — 任务结束或等审批时提醒用户

> 2026-11-20 立。来源：功能缺口核对（HANDOFF「〇⁶」节；codex d582332d03 等）。
> 状态：✅ 已实现（2026-12-04）。行号是 2026-11-20 的读数。与 plan 295–297 都改 TUI，不要并行。

## 问题

kloop 的 TUI 在 turn 结束、弹出审批或提问时，既不响铃，也不发终端通知（代码里搜不到 BEL、OSC 9、OSC 777）。
kloop 碰到沙箱升级、写授权这类情形会停下来等用户批准，用户切到别的窗口后就一直干等；长任务做完了也没人知道。

- 审批与提问都经同一个面板 `tui/src/choice.rs`（plan 104）；
- turn 结束是 `CoreEvent::TurnEnded`，在 `tui/src/app.rs:877` `apply` 里处理。

参考：codex 这两个月加了 OSC 777 通知并改进了审批提醒文字；Claude Code 也有任务完成和等待输入的提醒。

常见的三种方式：
- BEL（`\x07`）：几乎所有终端都认，效果由终端决定（响铃、Dock 跳动、标签页标记）；
- OSC 9（`ESC ] 9 ; 文本 BEL`）：iTerm2、WezTerm 等弹系统通知；
- OSC 777（`ESC ] 777 ; notify ; 标题 ; 正文 BEL`）：foot、urxvt、Ghostty 等。

在 tmux 里要包一层 passthrough 才能传到外层终端。

## 开工先问用户（一次问一个）

1. 默认开不开（推荐默认开，只在终端失焦时提醒）。
2. 用哪种方式（推荐：按终端选择——认得出支持 OSC 9 或 777 的终端就发系统通知，否则只发 BEL；配置可以强制指定或关闭）。

## 做法

1. 启用 crossterm 的焦点事件，记录终端是否在前台；终端不报告焦点时按"失焦"处理（宁可多提醒）。
2. 提醒时机：审批或提问面板打开时；turn 结束时（正常完成、出错、达到轮数上限都提醒，用户主动中断的不提醒）。
   文本里写清是哪一类（"等你批准：…"、"任务完成"），不带命令原文或文件内容。
3. 终端识别：看 `TERM_PROGRAM`、`TERM` 等环境变量；在 tmux 里包 passthrough。
4. 配置：`[tui]` 下加一个通知开关（auto/bell/osc9/osc777/off，名字开工定），配置文件注释用英文。
5. DESIGN「TUI」节补一段。

## 开工结论

- 通知默认开，只在终端失焦时发；配置可关。
- 方法按终端自动选择，也可强制指定：`auto`、`bell`、`osc9`、`osc99`、`osc777`、`off`。
- 同时做 iTerm2 tab 状态（OSC 21337）与跨终端 OSC 7501，兼容其他终端；tab 状态默认开。

## 实现结果

- `tui/src/notify.rs`：终端识别（`TERM_PROGRAM`、`LC_TERMINAL`、`TERM`、tmux/screen、VTE 版本）、
  BEL/OSC 9/OSC 99/OSC 777 编码与 tmux DCS passthrough、OSC 7501 与 iTerm2 OSC 21337 状态编码及去重缓存。
- `tui/src/app.rs`：按发送时的焦点决定是否提醒（未报告焦点按失焦处理）；提醒文本只带类别
  （审批标题、问题、完成、失败、轮数上限），不带命令原文或文件内容；用户主动中断或按 No 不提醒。
  tab 状态按“等待面板 > 运行中 > 上一轮结果”推导，完成/失败保留到下一轮。
- `tui/src/lib.rs`：启用/关闭焦点上报；事件循环写出提醒并刷新 tab 状态，退出前清除 tab 状态；
  `run` 接收 `TuiSettings`。
- `cli/src/startup.rs`：解析 `[tui] notification` 与 `[tui] tab_status`，`tui.notification` 取值非法时启动报错。
- 与其他参考实现对齐：kitty 用 OSC 99（标题块、正文块、focus 收尾），Ghostty/foot/urxvt 用 OSC 777，
  iTerm2/WezTerm/Warp 用 OSC 9，其余回退 BEL；tmux 里 OSC 需要 `allow-passthrough all`（`on` 只覆盖可见 pane）。
- `DESIGN.md` 的 TUI 节补了这一段。

## 复审修正

- 输入线程单独发布最新焦点，UI 在 agent 事件批处理后、发送提醒前读取。等待提醒取当前队首的有效面板，
  一批只发一次。回复通道关闭的请求在入队时和发送前都检查。
- 普通 slash 命令、rewind 和空 autowake 用 `OperationFinished` 清除忙碌状态。真实模型轮次仍用
  `TurnEnded`，覆盖运行了模型的 autowake 和 slash skill。
- tmux 把 `TERM_PROGRAM` 设为自己的名字时，识别回退到 `LC_TERMINAL` 再到 `TERM`。
  `auto` 在启动时查询当前 pane 的有效设置，查到 `allow-passthrough all` 才自动选 OSC，其他情况响铃。
  显式指定的 OSC 仍由 DCS passthrough 转发。
- kitty OSC 99 的分组 id 改用进程 id，避免同机多个 kloop 会话互相覆盖通知。
- CLI 全局配置入口接受 `[tui]`，PTY 回归从配置文件启用并检查 OSC 通知。

## 验收

- 单测：终端识别到序列的映射；tmux 包装；终端在前台时不发；主动中断不发；提醒文本不含命令原文。
- 真实终端人工验收一次（iTerm2 或你常用的终端）：切走后等审批能收到系统通知。
  实现时验证了 `kloop-tui --lib` 400 项、CLI `startup::tests` 26 项与 fmt/clippy；
  真实终端人工验收未做。
- 第二轮复审修正通过 `kloop-tui --lib` 404 项和两条 CLI PTY 回归，覆盖失焦后的 slash skill
  完成提醒、普通 slash 命令及计划任务真正唤醒后的完成状态。tmux 回退由单测覆盖，真实 tmux 和桌面通知待验收。
