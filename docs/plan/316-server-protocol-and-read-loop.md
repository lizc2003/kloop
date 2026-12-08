# Plan 316 — server：协议边角与读循环负载

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。第 1 条已读代码复核；其余待复核。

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
