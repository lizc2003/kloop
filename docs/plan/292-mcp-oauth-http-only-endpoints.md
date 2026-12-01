# Plan 292 — MCP 登录只打开 HTTP(S) 授权地址

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 2c2a42e65d、pi 9ffd27cfa）。
> 状态：✅ 已实现（2026-12-01）。行号是 2026-11-20 的读数。与 plan 291 改同一组文件，不要并行。

## 问题

`kloop mcp login` 从授权服务器元数据里取 `authorization_endpoint`（`mcp/src/oauth.rs:272`），
`build_authorize_url`（`:345`）只做 `Url::parse`，随后 `cli/src/mcp_auth.rs:217` `open_browser`
交给系统打开（macOS `open`、Linux `xdg-open`、Windows `start`）。scheme 不受限制：恶意或被篡改的 MCP
服务器（或它指向的授权服务器）可以给出 `file:`、`smb:` 或任意已注册的 app scheme，系统就会打开本地程序、
挂载 SMB 共享（可能泄露 NTLM 凭据），或调起别的应用。

token 端点和注册端点由 reqwest 请求，只支持 http/https，但明文 `http` 会把授权码和 refresh token
以明文发出。

两个参考库都在这段时间修了同一件事（只接受 http/https 的 OAuth 地址）。

## 开工先问用户

- 非 loopback 的明文 `http:` 拒不拒（推荐拒）：授权、token、注册三个端点只许 `https`，`http` 只许 loopback 主机
  （`127.0.0.1`、`[::1]`、`localhost`，本地开发用的授权服务器）。OAuth 2.1 要求这些端点走 TLS。
  2026-12-01 用户定：**允许非 loopback 的明文 `http`**，三个端点只限 scheme 为 `http`/`https`。

## 做法

1. 在发现阶段（读取授权服务器元数据之后、使用之前）统一校验三个端点的 scheme（只许 `http`/`https`），
   不合规时报错并写明是哪个字段、给出的是什么 scheme，不在错误里回显完整 URL 的查询串；元数据本身完整却给出
   非 web 端点时直接失败，不退回其它 discovery 变体。
2. 构造浏览器启动命令的入口再校验一次 scheme（纵深：将来别的地方也调用它时同样受限），交给系统 opener 的是
   解析后的 URL，不是原始串（WHATWG 解析会修剪空白、改写 special scheme 的反斜杠）。
3. DESIGN「MCP client」节的登录段补一句约束。

## 验收

- 单测：`file:`、`smb:`、`javascript:`、自定义 scheme 被拒；`https` 与明文 `http`（含 loopback 与非 loopback）
  通过；token、注册端点同样校验；`discover` 不会因后续 discovery 变体而掩盖坏端点；不可解析的端点走 `discover`
  时报错保留 `url::ParseError` 的原因且不回显查询串。
- cli 单测：构造浏览器命令的入口对上述非 web scheme 返回 `None`；交给 opener 的是解析后的 URL。
- `kloop-mcp` 与 cli 的 `mcp_auth` 相关用例。
