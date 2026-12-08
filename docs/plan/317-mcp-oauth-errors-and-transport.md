# Plan 317 — MCP：OAuth 回调、错误体、传输一致性与重复

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。均来自分领域审查报告，**待复核**：开工第一步读代码确认，不成立就在本文件划掉并写明原因。
> 同文件提醒：plan 291 / 292 改 `mcp/src/oauth.rs`，plan 293 / 294 改 `mcp/src/lib.rs`，plan 299 改两份 SSE 解析器，不要并行。

## 1. OAuth 回调被一条杂散连接打断（bug，把握中高）

- `mcp/src/oauth.rs` 的 `await_callback` / `handle_callback_connection`：回调端口上任何一条连接的读错误（RST、半开），
  或一次 accept 错误，都会让整个登录失败。这与注释写的"忽略无关连接"相反。
- 做法：
  - 只有"state 匹配的 `error=` 重定向"返回 Err；
  - 读错误映射成"忽略这条连接"；
  - accept 的瞬时错误（ConnectionAborted / ConnectionReset 等）继续等。

## 2. 上游错误体原样进错误消息（risk）

- `mcp/src/http.rs` 的非 2xx 分支（体最大 8 MiB），`oauth.rs` 的 token exchange 与 refresh 失败分支，都把响应体不限长、
  不脱敏地写进错误。错误随后进入模型上下文与界面。provider 侧对同类文本有上限，也做脱敏。
- 做法：一个小 helper，读取设上限（几十 KiB），按字符截断，把已知的 bearer token 与静态头值替换为 `[redacted]`，三处共用。

## 3. HTTP 与 stdio 对服务器→客户端消息处理不一致（risk）

- stdio（`stdio.rs`）会发布通知，并对服务器请求回 -32601。HTTP（`http.rs` 的 `read_sse_message` / `pick_message`）
  跳过 SSE 流里一切带 method 的消息。所以远程服务器的 `tools/list_changed` 不会触发目录刷新。
- **开工时定**：补齐（HTTP 也发布通知；服务器请求单独 POST 回 -32601），还是写明"HTTP 不支持服务器通知"。

## 4. 两个 Authorization 头（risk）

- `cli/src/mcp/config.rs` 只拦了 `bearer_token` 与 `oauth_*` 的组合，没拦 `http_headers` 里自带的 Authorization（任意大小写）。
  `mcp/src/http.rs` 先 `.headers(base)` 再 `.header(AUTHORIZATION, …)`，而 reqwest 的 `header()` 是追加，请求会带两个
  Authorization 头。
- 做法：解析配置时拒绝 `http_headers` 中任何大小写的 Authorization，提示改用 `bearer_token` 或 OAuth。
  按"不考虑兼容性"走解析错误路径。

## 5. 优化

- 同一张图片的 base64 被完整解码三次：`lib.rs` 的 `validate_call_tool_result` 一次，`render.rs` 的 `usable_image` 两次。
  解码长度可以由 base64 长度直接算，合法性只校验一次。
- 已受线上限约束的消息又整体重序列化一遍测长。改成在传输层顺手记下原始字节数。

## 6. 重复

- 不可见字符与双向控制字符的过滤有三份，字符集互不一致：`mcp/src/lib.rs`、`cli/src/mcp/tools.rs`、`cli/src/mcp/resources.rs`。
  kloop-mcp 导出一个取并集的 `is_invisible_or_bidi(char)`（含 FEFF），CLI 复用。图片 MIME 白名单同样只留一份。
- `McpRpcError` 从 JSON 构造、通知体构造在 http / stdio 各写一遍，抽两个小函数。
- SSE 分帧器：`mcp/src/sse.rs` 与 `provider/src/sse.rs` 的字节层几乎逐行相同，对孤立 CR 的处理已经分叉。
  把找帧边界、行切分、前导空行跳过、内容长度下沉到 kloop-protocol，"帧 → 业务值"的解释各自保留。
  **与 plan 299（SSE 单独 CR）一起做，或先做本条**。

## 验收

- OAuth：连上即断开的连接、一次 accept 错误之后，正常回调仍完成登录。
- 错误体超长、含 token 时，错误消息有界且已脱敏。
- 配置里写 `http_headers.authorization` 时报解析错误。
- 第 3 条按决定补测试，或补 DESIGN 说明。
- SSE 两侧现有测试通过，新增孤立 CR 用例两边结果一致。
