# Plan 309 — 运行中输入先暂存，送达模型时才进对话记录

> 2026-12-07 立。来源：用户贴了 codex TUI 的截图（运行中输入的消息先显示在输入框上方，
> 标题是「Messages to be submitted after next tool call」），问 kloop 能不能这样做。用户定：第一版不做撤回或编辑
> 排队消息；在新会话实现。
> 状态：✅ 已实现（2026-12-07）。

## 实现记录

- core 新增 `Event::SteerDelivered { text }`，把 `InboxItem::Steer` 记进历史后按队列顺序逐条发出。
  Server `project_event` 与 `Event::as_note` 都不投影它。
  本轮顶部的 inbox drain 移到预测性压缩之后：压缩期间按 Esc 会留下 inbox 条目，交给空闲投递轮次，
  不会出现「历史里已记录、但没有任何请求看过」的 steer。收尾 guard 只判断、不 drain，同样保留队列。
  压缩返回后再检查一次取消，覆盖摘要尾部恢复文件时被 Esc 缩短、压缩仍返回 Applied 的路径。
  预测性检查用 `Inbox::pending_token_estimate()` 将长文本、图片和后台结果计入触发阈值，
  会被 offload 的结果按预览估算。
- TUI 将 steer 暂存为请求输入。混合批次中的后台结果和定时提示在 drain 时落盘，放在暂存的
  steer 前面。两组消息各自按 FIFO 排列。收到首个模型输出或正常终态时，core 提交暂存的 steer，
  在展示输出前发出送达事件。若 Esc 先到，暂存的 steer 连同图片退回队首，自动投递轮次接手。
  请求失败时沿用原有的落盘和错误恢复流程，响应式压缩仍能使用这些输入。
- TUI `App::pending_steers` 保存待发文字。运行中提交不再推 `Cell::User`；收到送达事件时弹出队首
  并推入 User cell，队列意外为空也照样推入。`switch_session` 取走剩余队列，`/clear` 与 rewind
  重建 transcript 后追加 System 行说明这些消息没有发送（rewind 期间 `submit_draft` 直接返回，
  新输入留在输入框，不会新增队列）。
- 待发区放在 todo 列表之后、输入框上方：标题固定，Esc 提示只在运行中且输入框为空时追加；
  每条最多 3 行加一行 `…`，整个区域（含标题）最多 8 行，放不下的条目合并为 `+N more`；
  有审批/提问面板、rewind/provider picker、补全菜单时让位，行数计入 `LiveChromeLayout::reserved_rows`。

实现前的现状与设计见下。

## 现状

- 运行中按 Enter，`App::submit_draft`（`tui/src/app.rs`）立刻往 `cells` 推一个 `Cell::User`，`on_command` 的
  `Command::Steer`（`tui/src/lib.rs`）再把 `InboxItem::Steer` 推进 inbox。模型要到下一个 round 边界才读到它，
  在这之前本轮的工具调用和助手文字都排在这条 User cell 后面。对话记录里的顺序和模型实际看到的顺序不一致，
  恢复会话时 `cells_from_history` 按历史回放，位置又和实时显示的不同。
- 实现前，core 在 round 顶和收尾 guard 将 inbox 条目记入历史，没有向前端报告送达。
- Esc 现在的效果已经是「打断并立即发送」。输入框为空时 Esc 会打断本轮，steer 仍留在 inbox。
  `SessionDriver::reannounce_if_owed` 看到这是本轮期间新到的条目，重新发出通知，`autowake_ready` 随即成立，
  投递 turn 在 round 顶把它送出。`/compact` 等命令运行期间输入的也是这样处理。本计划不改按键行为，只让提示如实说明。

## 1. core：送达事件

1. `Event` 加 `SteerDelivered { text: String }`。Core 在 `InboxItem::Steer` 记入历史后 emit 一次。
   `text` 取条目里的原文，与 `into_user_message` 使用的是同一份，不带 framing。同一批有多条时，按队列顺序各发一次。
2. TUI 等下一次采样的首个模型输出或正常终态，在展示输出之前收到送达事件。前端按事件到达
   顺序放 User cell，顺序就与历史以及恢复会话时的回放一致。
3. 其他前端都不处理这个事件：
   - `kloop_server::project_event` 返回 `None`。server 受理 `turn/steer` 时已经调用了 `record_input`，本计划不改 server 投影。
     headless JSON 也走 `project_event`，同样不输出。
   - `Event::as_note` 返回 `None`。
   - plain 前端的 `StdoutUi` 忽略它。

## 2. TUI：待发区

1. `App` 增加 `pending_steers: VecDeque<String>`。运行中提交时不再推 `Cell::User`，改为把原来要回显的文字
   （`sub.text.trim()`）放到队尾。`Command::Steer` 和推入 inbox 的逻辑不变。两步都在 UI 线程里同步完成，
   所以事件不会先于队列条目到达。
2. 收到 `Event::SteerDelivered { text }` 时，弹出队首，推入 `Cell::User(text.trim())`。如果队列意外为空，
   照样推入 cell，不要 panic。TUI 是它这个 inbox 唯一的 steer 来源，队列和 inbox 都是 FIFO，正常情况下不会为空。
3. 渲染。待发区属于 live chrome，放在 todo 列表之后，紧贴输入框上方：
   - 标题行是 `Queued — sent when the current step finishes`，dim。只有 Esc 此时会打断本轮时，才在后面追加
     ` (esc to interrupt and send now)`。判断条件与 `esc_action` 一致：正在运行、输入框为空、没有面板。
   - 每条消息加 `  ↳ ` 前缀，dim，按宽度折行，每条最多 3 行，超出时补一行 `    …`。整个区域连标题最多 8 行，
     放不下的条目合并成一行 `    +N more`。
   - 让位条件与 todo 面板相同。有审批或提问面板、rewind 或 provider picker、补全菜单时不显示。行数预算先给待发区，
     剩下的再给 todo 列表。
   - 行数计入 `LiveChromeLayout::reserved_rows`。`live_chrome_layout_with` 和 `draw` 用同一份布局，保证提交到
     scrollback 时不会把待发区卷走，这是 plan 99、103、263 的约束。
4. 换会话时，`switch_session` 清空队列。`/clear` 运行期间输入的普通文本会进入旧会话的 inbox
   （命令不 drain inbox），而新会话的 inbox 是新建的（`Config::fresh_session`），所以这些条目会随
   旧会话一起丢失。rewind 的摘要阶段 `rewinding` 为 true，`submit_draft` 提前返回，输入留在输入框，
   不会排进旧会话；但切换前可能已有遗留队列。`Cleared` 和 `Forked` 重建 `cells` 之后，追加一条
   System，说明遗留队列里的消息没有发送并附上原文，避免静默丢失。这个问题在 `/clear` 场景现在
   就存在，只是以前被清屏盖住了。
5. 以下行为保持不变：held command（运行中输入的已知 `/命令` 留在输入框）、steer 携带图片、粘贴内容展开、
   恢复会话时的回放。

## 3. 文档

- `rust/DESIGN.md` 有三段要更新，改之前先确认每段现在是否仍然成立：
  - Steering 一节写着 TUI 的 steer 会立即显示成 User cell，改为先进待发区、送达时才进入对话记录。
  - 按键一节（Enter steers）补充待发区。
  - live chrome 那段说面板和 activity、todo 共用同一份预算，补上待发区。
- 完成后本文件标 ✅，HANDOFF 顶部的待实现记录改成完成记录。

## 不做

- 撤回或编辑排队消息（codex 用 Shift+← 实现）。这需要给 `Inbox` 加撤回接口，还要和 round 边界的 drain
  在同一把锁里决定先后。用户 2026-12-07 定第一版不做。
- server `turn/steer` 的投影时机，以及 plain 前端的运行中输入。

## 验收

- core（`agent/tests.rs`，沿用 `steering_delivered_at_next_boundary_not_mid_request` 和
  `late_steering_keeps_the_turn_going` 的夹具）：
  - 第一轮工具执行期间推入 steer，事件序列中 `SteerDelivered` 排在该轮工具的 `ItemCompleted` 之后、
    下一条助手消息之前。
  - 收尾 guard 保留的 steer 在下一轮 drain 时也会发事件。
  - 两条 steer 按顺序各发一次。
  - 预测性压缩期间 steer 仍留在 inbox；压缩被 Esc 打断时不发 `SteerDelivered`、不写历史，
    留给空闲投递轮次。
  - 压缩返回后才发现取消时同样在 drain 前结束，steer 留在 inbox。
  - 请求发出后暂停首个模型输出。此时按 Esc，暂存批次退回队首，排在采样期间新到的 steer 之前，
    带图消息一并补发。中断时两条早先的 steer 都还没有写入历史，续投成功后各落盘一次。
  - 以带暂存用户输入的普通轮次和空闲投递轮次分别发出混合批次。后台结果与定时提示在采样前
    已写入历史，Esc 后保留，后台结果的 offload 文件和定时任务的发出事件各出现一次。
  - 待发文本计入预测性检查；超限的后台结果按 offload 预览计，不按原始大小。
  - 空闲投递轮次被中断时 driver 重新发出 inbox 活动信号，server 会再启动投递轮次。
- TUI `app.rs`：
  - 运行中按 Enter 后 `cells` 不变，队列里有这条消息。
  - 收到 `SteerDelivered` 后队列为空，`cells` 末尾是对应的 User cell。
  - 两条消息按 FIFO 送达。
  - `Cleared` 和 `Forked` 清空队列，并留下说明；rewind 摘要期间按 Enter 不提交，草稿留在输入框。
  - 改写现有的 `steering_while_running_queues_without_a_new_turn`，以及粘贴展开和带图 steer 的回显断言。
- TUI `render.rs`：
  - 有待发消息时，`reserved_rows` 与实际画出的行数一致。
  - Esc 提示只在输入框为空且正在运行时出现。
  - 面板出现时待发区让位。
  - 长文本截断为 `…`，条目过多时显示 `+N more`。
- server：`project_event(&Event::SteerDelivered { .. })` 返回 `None`。
- 只运行相关用例：core 的 steering 相关测试、`cargo test -p kloop-tui --lib`、server 那一条。
  在真实终端人工走一遍三个场景：长工具调用期间输入两条、Esc 打断后立即发出、`/compact` 期间输入。

## 验证（2026-12-07）

- `cargo check -p kloop-core -p kloop-tui -p kloop-server` 通过。
- `cargo test -p kloop-core --lib`：1559 项通过（含送达顺序、压缩中断、待发估算与 driver 重发信号）。
- `cargo test -p kloop-tui --lib`：409 项通过。
- `cargo test -p kloop-server --lib`：29 项通过（含新增的 projection 用例）。
- `cargo fmt --all`、`git diff --check` 通过。
- `cargo build --locked -p kloop` 通过。用本机 PTY 驱动 CLI，由本地 HTTP 模型和
  MCP 夹具控制响应时机。验收同时核对终端画面与实际请求。
  - MCP 工具挂起期间连续提交两条，待发区按提交顺序显示。放行工具后，两条消息紧跟工具结果，
    进入同一次模型请求，恢复会话时回放顺序一致。
  - 工具仍挂起时，排队两条且第二条带约 3.5 MB 的 PNG。按一次 Esc 后自动投递两条，
    请求中的 PNG 与文件字节一致。
  - `/compact` 等摘要期间提交一条，待发区持续显示。摘要响应后自动发出一次，摘要请求里无此条。
- Esc 竞态修正后重跑上述三个 PTY 场景，再增加一条。放行工具并等首个含 steer 的 HTTP 请求到达，
  暂停响应，确认待发区仍有两条，再按 Esc。下一轮自动收到两条，第二条 PNG 字节一致。
  修复前在同一时机按键会缺少自动投递请求。Core 定向测试覆盖批次 FIFO、图片和历史回放，
  并复核中断、溢出与后台结果 offload。构建、格式检查和 `git diff --check` 通过。
- 混合批次修正通过 `cargo test --locked -p kloop-core --lib steer`（17 项）及
  `cargo test --locked -p kloop-core --lib drain_inbox`（1 项）。两条新增用例先在修正前
  复现 rollout 缺失，再验证请求开始前落盘和中断后的补发。
- 未跑 `make check`、parity、真实 API。
