# Plan 316 — server：协议边角与读循环负载

> 2026-12-08 立；2026-12-10 完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。第 1 条已读代码复核；其余待复核。

## 1. 对未匹配的客户端响应回了带 id 的错误

- `server/src/lib.rs` 的 `handle_interaction_response` 在找不到对应的 pending interaction 时，发送
  `Outgoing::Error { id: Some(id), … }`。
- server 发出的请求与客户端发出的请求 id 都是从 1 递增的整数，客户端会把这个错误误配到自己同号的请求上，让一个正常请求失败。
- 做法：未匹配的响应静默丢弃，最多发一条不带 id 的 note。JSON-RPC 本来就不对响应作答。

## 2. resume / fork 在唯一的读循环上做整份 transcript 的同步读写（待复核）

- `server/src/methods/threads.rs` 的 resume（`inspect_session_for_writing` + `recover_for_writing`）、fork（`inspect_session`
  + `fork_session` + 再次 recover），以及找不到线程时扫描所有分区的 `locate_thread_in`，都在 server 的读循环上同步执行。
  大 transcript 会拖住其它线程的审批回复和 interrupt。
- `lib.rs` 里已有"这些读取整份 transcript，放到别处做"的说明，与现状不符。
- 做法：把 locate、inspect、fork、recover 放进已有的线程构建任务（spawn_blocking）。读循环只做参数校验与"已激活 / 构建中"检查。

## 3. 事件投影（待复核）

- `server/src/events.rs` 的 `apply_item_delta` / `ensure_turn` 每个 delta 都从头线性扫描全部 turn。改成从尾部 `rposition`，无争议。
- 快照 tail 无上限增长，16 MiB 的 ring 上限对它不起作用。DESIGN 写明快照要保持完整，所以要不要在 turn 落盘后把它从 tail
  折叠进 history，**开工时问用户**。

## 4. 小的整理与优化

- `wire.rs` 的 `Outgoing::into_bytes` 先 `to_json()` 深拷贝整个 result 再序列化。`thread/read` 返回整份 transcript 时多一份
  完整拷贝。改为借用的 `#[derive(Serialize)]` 信封，直接 `to_vec`。
- `Outgoing::Error { id: Some(id), code, message, data: None }` 在 `lib.rs`、`methods/query.rs`、`methods/threads.rs`
  共出现十余次，收成 `send_error(id, (code, message))`。
- `FrameReader::next_frame` 与 mcp 的 `read_bounded_line` 是同一件事。protocol 不依赖 tokio，合并要么加依赖、要么接受重复，
  默认接受，不做。

## 验收

- server 集成测试：
  - 客户端发一个无人等待的响应，之后同号的客户端请求仍拿到正确结果；
  - resume 一份大 transcript 时，另一个线程的 interrupt 照常生效（构造方式开工时定）。
- events 单测不变；`into_bytes` 输出逐字节与原实现一致。

## 完成记录（2026-12-10）

1. **未匹配的交互响应静默丢弃**。`handle_interaction_response` 不再回 `id: Some(id)` 的错误；JSON-RPC
   不对响应作答，回带同号的错误会撞上客户端自己的请求。DESIGN 的交互段补了这句。
2. **resume / fork 的整份 transcript 工作移出读循环**。新增两段式构建消息：`spawn_blocking` 先做
   locate / inspect / copy / recover（`prepare_resume` / `prepare_fork`），结果以 `BuildEvent::Prepared`
   回到读循环；读循环只在校验后占住 `pending_threads`，收到准备结果时接管 fork 的清理 guard，再启动原有的
   配置构建（`BuildEvent::Finished`）。fork 的新 id 要等复制完成，pending 项先用 `fork:<seq>` 作 key；
   shutdown 排空时丢弃迟到的准备结果，由现有错误路径回答请求并删除分支。
3. **事件投影**。`ensure_turn` 与 `apply_item_delta` 改成从尾部查找（turn 按顺序追加，live turn 在末尾）。
   快照 tail 的无限增长**保持现状**：完整快照本来就与 transcript 同量级，折叠进 history 不会减小体积却要
   新增 wire item → `Message` 的转换；DESIGN 写明 16 MiB / 4096 条是重放预算、不是快照预算，tail 随本
   generation 增长。
4. **小整理**。`Outgoing::into_bytes` 改为借用字段的 `#[derive(Serialize)]` 信封（字段顺序与 serde_json
   对 `Value` 的排序一致），`thread/read` 不再深拷贝整份 transcript；`send_error` / `error_line` 收拢
   `id: Some(id), data: None` 的错误构造。`FrameReader` 与 MCP 的有界行读取维持两份，按计划不做。

验证：`cargo test -p kloop-server` 全绿（lib 29 项；集成 61 项通过，2 项需要真实凭据的用例忽略），
`cargo clippy -p kloop-server --all-targets --no-deps -- -D warnings` 通过，`cargo fmt -p kloop-server`。
新增用例覆盖：无人等待的响应与同号客户端请求不串号；resume 41 MB transcript 期间另一线程的
`turn/interrupt` 在 250 ms 内得到响应（旧实现同步读盘会超过该界）。既有 fork panic/清理用例改为轮询等待
异步出现的 fork 文件。未跑 workspace 全量、parity、真实 API。
