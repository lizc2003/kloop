# Plan 293 — 中断 MCP 工具调用时通知服务器取消

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 2dbe6bfa44）。
> 状态：✅ 已实现（2026-12-01）。行号是 2026-11-20 的读数。与 plan 294 都改 `mcp/src/lib.rs`，不要并行。

## 问题

kloop 的 MCP 客户端从不发 `notifications/cancelled`（`mcp` crate 里 grep 不到 cancel）。工具调用被用户中断
或超时后：

- stdio：请求的 guard 在 drop 时只把 id 从 pending 表里移除（`mcp/src/stdio.rs:61`）；
- HTTP：`mcp/src/http.rs:450` 的请求 future 被丢弃，连接断开，没有别的动作。

服务器那头继续执行（长搜索、浏览器自动化、写操作），结果最后被丢掉。MCP 规范要求发起方在放弃请求时
SHOULD 发送 `notifications/cancelled { requestId, reason }`；`initialize` 请求不得取消。

## 开工先问用户

无。

## 做法

1. stdio：guard drop 时，如果还没收到响应，经 writer 以非阻塞方式发送取消通知（writer 已关闭或队列满就跳过，
   不在 drop 里等待）。
2. HTTP：起一个独立 task POST 取消通知，带同一个会话头，超时有上限，失败只记 debug，不影响调用方。
3. `initialize` 不发；已经正常完成的调用不发。
4. 核对 stdio reader 收到已经不在 pending 表里的 id 时是静默忽略，而不是当协议错误处理（取消之后服务器仍可能回响应）。
5. 取消原因区分用户中断与超时（`reason` 文本），DESIGN「MCP client」节补一段。

## 验收

- stdio：假服务器记录收到的通知，中断后收到带正确 `requestId` 的 `notifications/cancelled`；正常完成的调用不发；
  取消之后迟到的响应不报错。
- HTTP：wiremock 断言收到取消 POST；服务器不可达时调用方不被拖住。
- `kloop-mcp` 局部用例。
