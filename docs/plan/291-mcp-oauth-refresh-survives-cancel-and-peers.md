# Plan 291 — MCP OAuth 刷新：取消或退出不丢 token，多个会话不互踩 ✅

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 6bfdc75f0d、392ced7d3a、
> 35757adb72、4ae6016a93，pi bde882c74、b2cb62923）。
> 状态：已实现（2026-11-30）。行号是 2026-11-20 的读数。与 plan 292 改同一组文件，不要并行。

## 问题

1. **取消时丢 token**（读代码确认）。`mcp/src/oauth.rs:759` `do_refresh` 在发起请求的那个 future 里
   await。token 端点已经轮换了 refresh token，而响应还没解析完、`on_update` 还没落盘时，用户按 Esc
   中断工具调用，future 被丢弃：新 refresh token 丢失，旧的已经作废，下次刷新得到 `invalid_grant`，
   被判为必须重新登录。
2. **退出时丢 token**（同上）。进程退出时不等待进行中的刷新。
3. **多个会话互踩**（读代码确认）。`cli/src/mcp_auth.rs:129` `session_for` 只在建立会话时读一次存储；
   `update_token`（`:116`）加锁后不比对就覆盖。两个 kloop 会话共用同一个 MCP 登录时：
   - A 刷新、轮换后写盘；B 手里还是旧 refresh token，刷新被拒，提示重新登录。开了 refresh token 复用
     检测的授权服务器还会吊销整个 token 家族，连 A 也失效；
   - B 若刷新成功（不轮换的服务器），会覆盖 A 写入的、或用户刚重新登录写入的更新凭据。
   logout 后不会复活（`get_mut` 找不到条目就不写），这一点现在是对的，要保持。
4. **警告打乱 TUI**（待复核）。落盘失败时 `on_update` 用 `eprintln!` 打警告（`mcp_auth.rs:141`），
   TUI 运行时会直接写进 raw mode 的画面。

上游：codex 这段时间连修了取消安全与过期写入，并把多进程刷新协调改为默认开启、作废被拒的 refresh token；
pi 修了刷新被取消时、以及进程退出前刷新未完成时的落盘。

## 开工先问用户

- 跨进程的刷新要不要**持锁进行**（推荐）：拿着存储文件锁去请求 token 端点，同一凭据同一时刻只有一个进程在刷新，
  其余进程等锁后重读、直接采用。代价是锁的持有时间包含一次网络请求（有超时上限）。另一种是不持锁、写入时做
  比较交换，刷新冲突时多一次被拒再重读。

**开工结论：持锁，但按凭据拆锁**（用户选推荐项，实现时为满足第 2 条把「存储文件锁」换成独立的 per-credential
刷新锁）：网络请求期间持有 `mcp-oauth-refresh-<hash>.lock`，`mcp-oauth.lock` 只包住每次文件读改写。这样同一凭据
同一时刻只有一个进程刷新，而用户重新登录不会被最长 30 秒的刷新挡住，刷新被拒后也能重读并采用期间写入的新凭据。

## 做法

1. 刷新前在存储锁下重读：存储里的 token 与本会话手里的不同（别的会话已刷新，或用户重新登录过），就采用存储
   里的，不发请求。
2. 否则按开工结论刷新并写盘；写盘前确认存储仍是刷新前那一份，不是就放弃本次结果、采用存储里的。刷新被拒
   （definitive）时再重读一次，存储里有更新的就用它，不置 `needs_relogin`。
3. 刷新与落盘放进独立的 tokio task，调用方只等它的结果；调用方被取消不影响刷新与落盘完成。
   同一会话内的并发 401 仍按现有的"只刷新失败的那个 token"去重（`refresh_if_current`）。
4. 会话关闭与进程退出路径等待进行中的刷新，设上限（开工定，倾向几秒）。
5. 落盘失败的警告改走 cli 的 note 通道（`eprint_note` / TUI note），不直接写 stderr。

## 验收

- 单测（mock token 端点计数请求）：
  - 刷新期间取消调用方，轮换后的 token 仍写入存储；
  - 两个 `OAuthSession` 共用一个存储：A 刷新后，B 的下一次刷新直接采用 A 的结果，token 端点只收到一次请求；
  - 用户重新登录后，旧会话的刷新不覆盖新凭据；logout 后刷新不让条目复活；
  - 刷新被拒但存储里已有更新 token 时，不置 `needs_relogin`。
- `kloop-mcp`、`kloop`（cli）相关用例；DESIGN「MCP client」节的 OAuth 段落按新行为改写。

## 实现（2026-11-30）

- `kloop-mcp` 新增 `OAuthCredential`/`RefreshOutcome`/`TokenStore`/`RefreshLock`/`StoreResult`：刷新任务先拿
  per-credential 跨进程锁，再在存储锁下读存储；存储里的凭据与本会话上次已落盘基线不同就整体采纳
  （连同 `client_id` 与 `token_endpoint` 一起替换，避免 DCR 重新登录或 AS 迁移后把新 `refresh_token` 发往旧端点/旧
  `client_id`）。区分主动到期刷新与 401 拒绝路径：主动路径只要采纳的凭据不再临近过期就直接采用（含相同
  `access_token` 但延长了有效期的情形），401 路径额外要求换掉被拒的 bearer；若采纳的凭据仍临近过期则持锁直接续刷，
  401 路径仅采纳磁盘凭据且重放再遇 401（例如服务端未返 `expires_in` 或提前吊销）时再给一次真实刷新。请求成功后按基线做比较交换，
  冲突时采纳对方完整凭据；definitive 拒绝后也重读一次（读盘错误仅告警、不掩盖拒绝也不跳过 `needs_relogin`）。条目被删除时标记重登、绝不重建。
- 刷新与落盘在独立 `tokio::spawn` task 里，调用方只等 oneshot 结果。MCP lifecycle 在 plan 时登记 session，
  `shutdown` 开始时先对全部 session 调用 `OAuthSession::begin_shutdown`，使排队任务在关闭 transport 期间就停止发新 POST。
  关停置位与刷新任务的启动、句柄登记共用一把会话内的锁。关闭 transport 后逐个 `wait_for_refreshes`，
  在共享的 5 秒预算内等已发出的刷新完成落盘。
- CLI 的 `RefreshStore` 实现上面两个 trait：`mcp-oauth.lock` 包住每次读和读改写，
  `mcp-oauth-refresh-<16 hex of sha256(name|hash(url))>.lock` 持有整个刷新事务。落盘失败保留内存新 token 且不推进磁盘基线
  （本进程继续使用轮换后的 `refresh_token`，磁盘恢复后可自愈写盘；共享文件本身不可写时无法跨进程通知其它进程），警告经
  `NoteSink` 走 `eprint_note` 或 TUI transcript；TUI 在 `make_config` 里安装 transcript 通道，退出时经 `NoteSinkReset` 自动复位回 stderr。
- 回归：`kloop-mcp` 覆盖取消调用方后关停仍等刷新落盘、两会话并发共享一次刷新、完整凭据替换（含新 `client_id` / `token_endpoint`）、
  刷新期间登录不被覆盖、拒绝后采用期间登录与读盘报错不吞错、刷新前/中删除均不复活、采纳过期凭据直接续刷、主动刷新采纳同 `access_token`
  延长有效期与 401 拒绝同 bearer、401 采纳失效 token 仍获一次真实刷新、写盘失败后保留轮换 `refresh_token` 并自愈写盘、关闭期阻断排队新 POST；
  CLI 侧覆盖真实存储的取消落盘、直接持真实刷新锁文件阻塞同伴直至释放、`save` 不被刷新锁挡住、双会话 best-effort 并发（OS 文件锁无 waiter 通知）、
  完整凭据条件写入与 `NoteSink` 复位。lifecycle 覆盖路由清理开始前关闭 OAuth 刷新入口、等待已发出的刷新落盘，
  以及前一 session 耗尽预算时后续 session 仍被门禁阻断。
  DESIGN 的 OAuth 段落已改写。
- 验证：`cargo test -p kloop-mcp --lib`（57 项）、`cargo test -p kloop --bin kloop mcp`（47 项）、
  `cargo clippy -p kloop-mcp -p kloop --all-targets -- -D warnings`、`cargo fmt --all -- --check` 干净；未跑 `make check`、
  parity、真实 API。
- 第三轮复审修正验证：新增关停顺序回归在旧实现上失败。修正后 `kloop-mcp` 库 57 项、CLI `mcp` 48 项通过，
  `cargo fmt --all -- --check` 通过。
