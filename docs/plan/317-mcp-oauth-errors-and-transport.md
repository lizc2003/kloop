# Plan 317 — MCP：OAuth 回调、错误体、传输一致性与重复

> 2026-12-08 立；2026-12-11 完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。六项均已读代码复核成立；第 3 条按“HTTP 保持现状，并在 DESIGN 写明不支持服务器通知”处理。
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

## 实现与验证（2026-12-11）

- 回调：读错误按“忽略这条连接”处理；accept 的 ConnectionAborted/ConnectionReset/Interrupted 继续等待，
  其余 accept 错误仍终止。`next_callback_connection` 的单测覆盖“一次瞬时错误后正常返回”。
- 错误体：新增 `mcp/src/error_body.rs`，读上限 64 KiB、按字符截 4096、替换已知 bearer 与静态头值（含
  `Bearer ` 前缀里的 token）；HTTP 非 2xx、token exchange、refresh 三处共用。复审后改为按原始字节
  解码静态头值（非 ASCII 的 obs-text 也能脱敏），完整 JSON 复用一次解析结果并按已知凭据脱敏。
  完整的普通文本按原文脱敏后展示。请求带有待脱敏值时，截断体和看起来像 JSON 却解析失败的错误体
  只显示 HTTP 状态及客户端自己的提示。refresh 的 definitive 判定只读完整 JSON 对象里的顶层 `error`。
- 第 3 条：HTTP 不补通知/拒绝 POST，`design/mcp.md` 写明响应流里的服务器消息也被丢弃。
- 配置：`http_headers` 中任意大小写的 `Authorization` 在解析时报错，提示改用 `bearer_token` 或 OAuth。
- 优化：base64 只做一次语法/长度检查、不再完整解码；tools/call 之后 CLI 走
  `content_blocks_validated`，不再重复扫描同一张图；分页、资源读取与 tools/call 预算改用传输层记录的
  原始线上字节数，不再整体重序列化。
- 去重：`kloop-mcp` 导出 `is_invisible_or_bidi` 与 `is_supported_image_mime`；`McpRpcError::from_value`
  与 `rpc_notification` 供两个传输共用；字节层 SSE 分帧下沉到 `kloop-protocol::sse`，event/data 与
  JSON-RPC `data` 解释仍各留一份。复审后分帧改为回调借用切片，不再逐帧复制整块。
- 验证：`cargo test -p kloop-protocol --lib`（24）、`cargo test -p kloop-provider --lib`（71）、
  `cargo test -p kloop-mcp`（110 lib + 19 client）、`cargo test -p kloop --bin kloop mcp::`（35）与
  startup 快照用例、`cargo check -p kloop`、`cargo fmt --all --check`、`git diff --check`。
  未跑 `make check`、parity、真实 API。
- 再次复审：JSON 错误体在解析后的 `Value` 上递归脱敏（含 key），避免重新序列化把引号/反斜杠转义后匹配不到；
  截断的 JSON 先解转义再匹配；OAuth 截断前缀只认顶层 `error`，嵌套诊断里的 `invalid_grant` 不再误触发重登录；
  SSE 分帧器在回调失败或帧超限后把 `scan_from` 归零，后续 `feed` 不会跳过已缓冲的帧。
- 第三次复审：序列化结果再跑一次文本脱敏，覆盖 JSON 数字/布尔回显的凭据；错误详情统一过滤控制字符与
  bidi/零宽字符（保留换行和 tab），截断 JSON 解码出的 `\u001b` 不会进终端；OAuth 前缀回退只接受以
  `{` 开头的截断体，HTML 错误页里的 JSON 片段不会误触发重登录；SSE 复用测试改为失败帧后留两个完整帧。
- 第四次复审：截断体以 `"` 开头时也按 JSON 解转义（顶层 JSON 字符串）；OAuth 前缀扫描在 `error` 冒号后
  遇到 `null`/数字/布尔/对象/数组等非字符串值时清掉待取值状态，畸形 JSON 不会把后续字符串当成 error 值。
- 收尾复审删除了截断 JSON 的手写解转义和 OAuth 前缀扫描。完整 JSON 共用一次解析，脱敏仍在
  解码后的值和序列化结果上进行。超长的合法 `invalid_grant` 也按暂时失败处理。回归覆盖引号开头
  的纯文本回显、本地测试服务器返回的超限刷新响应，以及完整和截断错误对象的判定差异。
  `cargo test --locked -p kloop-mcp` 通过 111 项单测与 19 项集成测试，另通过
  `cargo fmt -p kloop-mcp --check` 和 `git diff --check`。
- 后续复审恢复了完整纯文本的脱敏摘要。带 `X-Tenant` 的 HTTP 500 回归核对诊断正文可见，
  被回显的头值替换为 `[redacted]`。另有回归覆盖反斜杠原文匹配和带 BOM 的畸形 JSON。
  `cargo test --locked -p kloop-mcp --lib` 通过 113 项单测，另通过
  `cargo fmt -p kloop-mcp --check` 和 `git diff --check`。
