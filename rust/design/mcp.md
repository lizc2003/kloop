# kloop 设计：MCP 客户端

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

## MCP client (Phase 2, sixth slice)

kloop connects to external MCP tool servers over one of two transports: a
local child process over **stdio** (JSON-RPC 2.0, newline-delimited JSON — one
object per line) or a remote endpoint over **streamable HTTP** (plan 34).
Declare servers in global `~/.kloop/config.toml`; `command`
selects stdio, `url` selects HTTP (exactly one, or it's a config error):

```toml
[mcp.servers.fs]                                   # stdio: local child process
command = ["npx", "-y", "@modelcontextprotocol/server-filesystem", "sandbox"]
env = { }                                          # merged onto the process env
readonly_tools = ["read_text_file", "list_directory"]   # concurrent-dispatch eligible
trust_readonly_hint = true                         # opt in: server-declared readOnlyHint may skip approval

[mcp.servers.remote]                               # streamable HTTP: static bearer
url = "https://mcp.example.com/mcp"
bearer_token = "sk-..."                            # the token itself; this file is 0600
http_headers = { X-Tenant = "acme" }               # static extra request headers
readonly_tools = ["search"]

[mcp.servers.github]                               # streamable HTTP: OAuth (plan 34b)
url = "https://api.githubcopilot.com/mcp/"
# oauth_client_id = "..."                          # optional: skip dynamic registration
# oauth_scopes = ["repo", "read:user"]             # optional: override discovered scopes
```

Annotations from `tools/list` are advisory (plan 303). kloop parses
`readOnlyHint`, `destructiveHint` and `openWorldHint`, and the approval card
attributes the hints a server explicitly set to `true` to the server
(`server declares: …`); by default they do not change who gets asked.
`trust_readonly_hint = true` opts one server into the only relaxation: a tool
that declares `readOnlyHint: true` and does **not** declare
`destructiveHint: true` reaches the gate's read-only self-verdict, so it runs
without a question unless a deny/ask rule, hazard or sensitive path already
decided otherwise. Plan mode admits only kloop's own read-only verdict. A
contradictory pair (`readOnlyHint` and `destructiveHint` both true) follows the
ordinary external-tool approval rules. The
metadata is rebuilt with every catalog generation; approval reads it from the
source and version frozen before hooks and permission, never by re-resolving
the qualified name, and execution still checks that same version after any
approval wait. For a server with dynamic stdio discovery, the reader advances
the notification revision on every `tools/list_changed`. A tool catalog is
current only while the revision sampled before its `tools/list` still matches.
This also applies while startup waits for other servers and while the refresh
worker waits to run. Startup retains the connection if the first list succeeds
with a pending catalog change. The existing refresh worker retries transient
list errors, and a current list makes the tools available again.

`bearer_token` is spelled into `Authorization: Bearer <token>` at connect
time. It is written in the config like every other credential kloop uses — no
environment variable is read for it (plan 172) — and written-but-empty is
refused. Over HTTP, one POST carries each request, the reply comes back as
`application/json` or a short-lived `text/event-stream`, and the server's
`Mcp-Session-Id` header rides every subsequent request; a `404` for a
session-bearing request re-runs the handshake once but does **not** transparently
replay the original operation. A `400` for a session-bearing request is treated the
same way only when its error body mentions the session (plain text, or a string value
in JSON; key names do not count because they may just echo arguments), since some
servers reject a stale session that way; every other `400` stays terminal and keeps
its message. The adapter first revalidates capabilities and the
tool catalog under its lifecycle gate; only a later freshly discovered call may
retry. Idempotent methods (`initialize`, `tools/list`, `resources/read`, …)
retry 408/429/5xx and transient network errors (250ms, 1s, then a final try),
while 401/403 are terminal. A non-idempotent `tools/call` replays only when the
server cannot have run it — a connect failure, or a 429/503 that says "not
processed" — because a gateway 502/504 or a reset while reading the reply may
follow a completed side effect. Every HTTP request carries its own deadline and
connection setup has a separate connect budget, so a host that accepts and then
stalls cannot pin the transport.

**没有握手的服务器（plan 335）。** MCP 2026-07-28 版取消了 `initialize` 和会话，每个请求在 `_meta` 里自带版本、
客户端信息和能力。连接时照旧先发 `initialize`；只有对方返回 JSON-RPC 错误，或 HTTP 400、404，才再发一次
`server/discover`，应答里列有 2026-07-28 就在这条连接内按新版通信。两次都失败时报告握手的错误。401、403、5xx 和超时说明
不了版本，不触发第二次。规范建议 stdio 先发 `server/discover`，这里不照做：有的旧服务器对不认识的请求不回应，和 `npx`
启动慢分不开。两版都支持的服务器因此继续走旧版，旧版服务器收到的请求序列不变。

新版连接与上一段的不同：

- 不发 `notifications/initialized`，不带会话 id。HTTP 400、404 的正文若是 JSON-RPC 错误，就按这次请求的错误返回，
  不影响服务器状态；404 不会触发重新握手。
- HTTP 请求另带 `MCP-Protocol-Version`、`Mcp-Method`，`tools/call` 和 `resources/read` 带 `Mcp-Name`。它们从同一份请求
  正文取值，并覆盖配置里的同名头。非 ASCII、首尾空白、控制字符、空串和形似编码标记的值用规范的 Base64 形式。
- 工具 schema 的 `x-mcp-header` 把参数重复到 `Mcp-Param-*` 头；缺失或 `null` 的参数不带。标注只能在一路 `properties` 能到达的
  string/integer/boolean 参数上，不合法或超过 100 个时整个工具不进目录并告警。值没有头的形式（对象、非整数、超出 ±(2^53−1)）时不发请求，
  直接告诉模型。stdio 没有头，忽略这些标注。
- `tools/call` 收到 `-32020` 表示服务器的工具定义已经变了：不重放，立即把目录标为过期并重新列一次，模型查到新定义后再调用。
  若被拒的是带 `requestState` 的续传，错误会说明这次调用可能已经生效。
- 放弃 HTTP 请求就是断开响应流，不另发 `notifications/cancelled`；stdio 仍发。
- 结果的 `resultType` 是 `complete` 或缺失才算答案。`input_required` 只带 `requestState` 时原样带回重试，最多三次；要求客户端
  提供输入，或类型不认识，都作为这次调用的失败返回，不影响服务器状态。kloop 不声明任何能力，规范上服务器不该提问。
- 不订阅变更，目录在启动时固定，stdio 也一样。

没有声明 `tools` 的服务器（新旧两版）对 `tools/list` 回 `-32601` 时，按没有工具处理，它的资源照常可用；声明了却不支持仍算失败。
HTTP 会话恢复后，以新会话声明的能力为准。

MCP HTTP 请求和 OAuth token 交换、刷新共用错误体处理。最多读取 64 KiB，展示详情最多
4096 个字符加截断标记。完整 JSON 和完整的普通文本在展示前都会脱敏并过滤控制字符。
请求带有待脱敏值时，超限截断的错误体，以及跳过开头空白和 BOM 后以 `{`、`[` 或 `"`
开头却无法解析的错误体，只保留 HTTP 状态及客户端自己的提示。

Abandoning a request also tells the server to stop: `notifications/cancelled`
carries that request's id and a reason that distinguishes a client-side
interruption from the request's own timeout. Both transports only cancel a
request that was actually sent: stdio records how far its frame got, so one
abandoned while still queued writes nothing and one abandoned mid-write closes
the link while the writer lock is still held (its prefix may be in the pipe;
releasing the lock first would let a queued writer pass its health check and
glue a frame to it). The same close-before-unlock rule covers request,
notification and refusal writes. A sent one has the notice written by the
marker's `Drop` on a detached task that waits a bounded time for the writer and
closes the link if the notice itself stalls. Over HTTP the notice is a separate
bounded POST carrying the session, protocol-version and bearer. It first uses
the bearer that attempt actually sent, because the MCP session belongs to that
account; if the server rejects it with a 401 it retries once with the session's
current in-memory token, which covers a same-account rotation (including one
another process performed) without ever starting a refresh. The retry is
guarded by a login identity minted at login and preserved by every refresh
(and by a peer's write to the shared store): a re-login that replaced the
credential never sends its token — and a possibly same-numbered request of its
own — against the old session. The fallback is read only after the 401, so a
refresh that finished during the wait is picked up. The active state arms only
around `send()`-through-reply, so a drop during token acquisition, an OAuth
refresh or a retry backoff cancels nothing.
A status that is a definite rejection (4xx, and 429/503) disarms before its
body is read, while a 408 or other 5xx keeps the notice armed until the body
finishes because the upstream may still be running. A closed transport refuses
queued writes and the reader stops, `initialize` is never cancelled (the spec
forbids it), a request that was answered sends nothing, and a late response to
a cancelled id is still dropped silently instead of being treated as a
protocol error.

**OAuth (plan 34b).** A remote server with no `bearer_token` takes the
OAuth 2.1 authorization-code path — the way the hosted MCP servers (GitHub,
Linear, Notion) authenticate a user. Log in once:

```
kloop mcp login github
```

This runs two-step discovery (RFC 9728 → RFC 8414), registers a client if none is preconfigured
(RFC 7591 dynamic client registration), opens your browser to authorize with
PKCE (S256) + a CSRF `state`, catches the redirect on a loopback listener, and
saves the token to `~/.kloop/mcp-oauth.json` (mode `0600`, keyed by
`name|hash(url)`, with an **absolute** expiry and a per-login
`credential_id` that refreshes preserve). A file that no longer parses
(including one written before that field existed) is reported when read, and a
fresh login replaces it instead of failing, so an upgrade cannot lock the user
out of re-login; when only one entry is unreadable, the other entries are
salvaged and kept in the rewritten file. The endpoints discovery
returns are checked before use: `authorization_endpoint`, `token_endpoint`, and
`registration_endpoint` must be `http` or `https` (plain `http` is allowed on
any host; only the scheme is judged); any other scheme (`file:`, `smb:`, a
registered app scheme) is rejected naming the field and scheme, so server
metadata cannot steer the hand-off into a local handler or share mount. The CLI
builds the opener command through the same check and hands the OS the parsed
URL, not the raw string, so parsing quirks cannot make it open a different
address than the one that was validated.

登录按 MCP 2026-07-28 的授权规范和它引用的 RFC 逐条对过（plan 335）。每一步拿到不可用的答复都换下一个来源，全都不行才报错，
报错列出每个地址和原因。资源元数据与 issuer 的诊断共用 URL 脱敏，只展示源站、路径和查询省略标记；
issuer 只差写法时两边显示会相同，报错另行说明。

| 步骤 | 规则 |
|---|---|
| 要质询 | 先发不带凭据的 `tools/list` POST，再发 GET：很多服务器对 GET 只回 405，`server/discover` 又可能公开。一个 401 可以有多个 `WWW-Authenticate` 字段，每个都看 |
| 找资源元数据 | 依次试质询给的地址、端点自己路径和查询参数的 well-known 地址、源站的 well-known 地址 |
| 核对资源 | `resource` 必须是这个端点或它的源站（只容忍末尾 `/` 的差别），否则别的资源的文档会替我们选授权服务器 |
| 选授权服务器 | 按文档列出的顺序，前一个没有可用的元数据就试下一个；一份文档列出的全都不可用，就接着找下一份文档。只有没有任何文档指明授权服务器时才猜源站，指明了但都不可用就报错 |
| 找授权服务器元数据 | OAuth 名称插入路径、OIDC 名称插入路径、OIDC 名称接在路径后，最后是规范里没有的旧写法：OAuth 名称接在路径后 |
| 核对授权服务器 | `issuer` 与查询时用的值逐字相同（猜的源站末尾带不带 `/` 都行）；必须声明支持 PKCE `S256`，没声明就拒绝登录 |
| 注册 | `application_type` 是 `native`，因为回调在本机。服务器接受公开客户端就不要密钥；不接受才申请密钥，和凭据一起保存，换取和刷新 token 都带上。元数据没列认证方式时按 RFC 8414 的默认值 `client_secret_basic` 申请。失败时显示服务器给的原因 |
| token 请求 | 换取和刷新都不跟随重定向，表单里的授权码、刷新令牌和密钥只发给选定的 token 端点。Basic 认证头保留敏感标记，调试格式会遮住头值。报错里的服务端正文先去掉这些值，原文、表单编码和 Basic 头里的写法都去掉 |
| scope | `oauth_scopes` 配置，其次质询里的 `scope`，再次资源元数据的 `scopes_supported`，都没有就不带。质询的 `scope` 只和它自己给出的文档一起用；文档来自 well-known 地址时，用第一条带 `scope` 的 Bearer 质询。不用授权服务器的列表，它包括别的资源的权限 |
| `resource` 参数 | 用资源元数据里的 `resource`，没有元数据才用配置的地址。授权、换取、刷新都带。凭据仍按配置的地址查找 |
| 回调 | `state` 对上之后、使用任何内容之前先看 `iss`：带了就必须与 `issuer` 逐字相同，声明会带却没带也算不符；参数重复同样拒绝。不符就结束登录，不请求 token 端点，也不显示回调里的错误文字 |

有意没有照做，或还没有做的：

- `resource` 与查询地址一一对应（RFC 9728 §3.3）：公开服务器常在源站地址发布端点的文档，官方 SDK 也在任何地址都接受源站。
- 授权服务器必须用 HTTPS：允许 `http`，本机和内网的服务器需要。
- 只在调用具体工具时才用 401 给出元数据地址、别处都查不到的服务器：登录不能为此去调用工具。
- 配置里的 `http_headers` 不会带到登录的请求里。
- 普通 MCP 请求仍跟随重定向：跨源时 `Authorization` 会被去掉，但 `http_headers` 和请求正文会照发。
- 客户端 ID 元数据文档（规范建议）：需要长期托管一个公开的 HTTPS 文件。
- 预先注册的客户端密钥：没有配置项，所以不支持动态注册又要求密钥的服务器登录不了，只能用 `bearer_token`。
- 运行中收到 403 `insufficient_scope` 时追加权限（规范建议）：只作为这次调用的失败返回，需要用户改 `oauth_scopes` 再登录。
- 选授权服务器时不看它能不能动态注册：排在前面的有可用元数据就用它，即使它没有注册端点、后面的才有。这时要配置 `oauth_client_id`。
- 质询的 `scope` 不分授权服务器：文档里排在前面的授权服务器失效、换用后面的时，仍用同一个 `scope`。
- 不会自动加 `offline_access`（规范允许）：需要时写进 `oauth_scopes`。

The browser hand-off never goes
through a shell: on Windows it is `rundll32 url.dll,FileProtocolHandler <url>`,
so the `&`-joined authorization query stays one argument instead of being split
by `cmd`. The loopback listener gives each connection a short lease and ignores
requests it did not ask for (another path, a mismatched `state`, an `error=`
redirect without this flow's `state`, a pre-connect that never sends a request
line), so nothing else on the machine can cancel the login; only the matching
redirect ends it. Thereafter kloop injects the bearer per request and refreshes
it proactively before expiry (and once more on a 401). A refresh never runs on
the caller's future: it is spawned as an owned task, so Esc or a request
deadline that cancels the caller cannot drop a token the provider has already
rotated. Refreshes of one credential are serialized across processes by a
per-credential lock (`mcp-oauth-refresh-<hash>.lock`, held until the new
credential is written), so another process waits, re-reads and adopts the
winner instead of replaying the old refresh token. Adoption and
compare-and-swap move the whole refreshable credential (`token_endpoint`,
`client_id`, and token), so a fresh `kloop mcp login` that rotates the DCR
`client_id` or authorization-server endpoint never leaves an older session
sending the new refresh token to the old endpoint or client. If an adopted
stored credential is itself near expiry, the session refreshes from it right
away under the lock; on the 401 path, adopting a stored credential that also
401s (e.g. no `expires_in` or revoked early) still gets one real refresh before
demanding a fresh login. The token file's own `mcp-oauth.lock` wraps each
read and read-modify-write, so a `kloop mcp login` that lands during a refresh
still wins: a refreshed credential is written only while the stored entry still
matches the session's last confirmed on-disk baseline, and otherwise the
session adopts the newer credential (a definitive rejection re-reads for the
same reason, without letting a store read error mask the rejection). A removed
entry (logout) is never recreated. Every OAuth request — discovery,
registration, exchange, refresh — carries its own deadline, so a stalled token
endpoint cannot hold a request or the per-credential refresh lock for longer
than that.

刷新收到 400/401 时，只有完整且可解析的 JSON 对象的顶层 `error` 为 `invalid_grant`、
`invalid_client` 或 `unauthorized_client`，且期间没有存入更新的凭据，才标记为需要重登。
截断体、畸形响应、5xx/429 或网络故障都按暂时失败处理，下次请求会重试。刷新成功后清除重登标记。

A refreshed token that cannot be written stays in memory without advancing the
on-disk baseline (so this process keeps using the rotated refresh token and can
persist once the store recovers,
though an unwritable store cannot inform peer processes), and is reported on the
front-end's note channel (the TUI transcript while the TUI runs, reverting to
`eprint_note` as soon as the TUI exits).

关停开始时先禁止所有 OAuth 会话启动新的刷新请求，再关闭 transport。
启动任务和登记句柄与关停置位共用一把会话内的锁，
确保关停等待能看到每个已启动且仍在运行的刷新。transport 关闭后，各会话共用
五秒等待预算，让已经发出的请求完成落盘。

Startup never blocks: a server that needs OAuth but has no stored token degrades
to a warning pointing at `kloop mcp login <name>`. Keyring storage, the legacy
SSE transport, and the manual-paste (no-browser) fallback are out of scope (see
the plan).

Servers are planned and connected once at startup, and they connect
concurrently: each one's spawn → `initialize` → `notifications/initialized` →
`tools/list` (with bounded `nextCursor` pagination) runs alongside every other
server's, so startup waits for the slowest server rather than the sum, and a
per-server hang costs only that server's own timeout. Sources, statuses and
warnings are folded back in configuration order, because tool-name collision
precedence and the startup warning stream depend on it. A process-owned
lifecycle supervisor then owns every
stdio child, transport-health monitor, and refresh worker, performs explicit
shutdown/reap on every frontend exit, and uses Drop only as an error-path abort
fallback. Stdio EOF/read/write failure and request timeout publish a bounded
health transition, fail all pending requests, and close the matching refresh
worker; dropping a cancelled request also removes its pending route immediately.
A stdio write shares the request's deadline (queueing for the write lock
included), so a child that stops draining stdin cannot park a request and the
lock forever; the reader task answers unsupported server requests on a
best-effort basis and never waits for that lock, so it keeps reading stdout
instead of deadlocking against a full stdin pipe. A refusal write that stalls
is treated as failure rather than success: a cancelled `write_all` may have
left a partial frame, and the transport closes instead of gluing the next
message to it.

The TUI splits "the screen is up" from "the first turn may run". Its `Config` is
built over planned sources (each server source plus the shared resource helpers,
which read `Starting` until their handshake settles), the first frame carries a
`MCP connecting k/N` footer line, and the handshakes run against the live
terminal so a slow server is visible instead of a blank start. Input is ignored
while that line is present — except the quit chords — so no turn or slash
command can run against a half-known catalog: the first turn still sees the
complete snapshot, and `mcp_server_status/list` keeps its startup-snapshot
contract. Autowake obeys the same gate, because a scheduler fire or a finished
sub-agent can otherwise start that first turn without a keypress; when the gate
opens the loop re-checks the inbox once, so work queued during the wait is
delivered immediately instead of stranded until unrelated activity. Warnings
from the deferred connect go to the transcript as notes
(stderr would fight the viewport), and the tool-merge pass runs once the
catalogs exist. Headless and server mode still connect before they start,
because they have nothing to show until the catalog settles. Plain also has
nothing to show, but it asks the trust question first; its servers stay planned
until that answer is in, so declining trust never leaves a configured stdio
server running in the checkout.

启动门的 PTY 回归用显式屏障阻塞 MCP `tools/list` 响应：先确认请求已到达，
在屏障关闭期间观察 provider 零请求，再由测试放行并核对首请求含定时 prompt
与 MCP 工具。观察时长不决定握手何时完成；预置一次性任务避免跨分钟重投递，
夹具析构也会放行屏障，防止失败路径等待 server 锁。

Each configured server has one source-owned, in-memory readiness receipt. It
binds the server identity and a secret-free endpoint digest to auth availability,
capability summary, catalog generation, monotonic readiness revision, refresh
state, last health result, and a fixed failure class. The HTTP binding hashes
only scheme/host/port (not userinfo, path, query, headers, or credentials); the
stdio binding hashes only executable identity and environment names (not argv or
environment values). Its lifecycle distinguishes planned / starting / ready /
stale / degraded / failed / closed. It never stores or projects raw
command/URL/header/token/error-body data and is neither a permission grant nor a
second registry. A startup-failed server retains an empty source route, so an
exact `{server}__{tool}` request and all three resource helpers report that the
configured server is unavailable—not `unknown tool`, `no deferred tool`, or
`Server not found`—before hooks or approval.

Each advertised tool joins the model catalog as `{server}__{tool}` with its
inputSchema passed through verbatim. A stdio server advertising
`tools.listChanged` drives an atomic catalog refresh: burst notifications
coalesce, receiver lag still marks the catalog dirty, and list failures retry
within a fixed bound. Refresh first marks the source stale; success publishes the
complete replacement catalog and increments both catalog generation and
readiness revision. Exhausted retries retain the last-known catalog internally
but mark it degraded and hide it from discovery/call until a later successful
refresh; recovery therefore requires fresh tool discovery even when a tool name
is unchanged. Streamable HTTP still has no long-lived server-notification stream,
so its catalog is explicitly startup-fixed; server-initiated messages that
appear inside a request's own JSON/SSE reply are dropped too, without publishing
a notification or POSTing a `-32601` refusal. A recovered HTTP session emits a
lifecycle event and revalidates the catalog once rather than treating a new wire
session as proof that the old catalog is current; OAuth refresh/relogin state is
likewise reflected in readiness. MCP startup failure never blocks kloop. The
warning and the server status name one safe category — could not start the
process, no response before the deadline, `HTTP <status>`, authentication
rejected, or protocol/transport error — because the raw chain can quote URL
credentials, commands, or env and Desktop forwards statuses into its WebView.
Name sanitization folds everything outside `[A-Za-z0-9_]` to `_` (so persisted
allow rules round-trip through the permission-rule grammar); collisions warn at
startup and the colliding later definitions are skipped.

`initialize` (or `server/discover`) may also carry a server-authored
`instructions` string, and kloop hands it to the model as untrusted text. Only a string is accepted (any other
JSON type is ignored and the handshake still succeeds); control and
bidirectional-override characters are stripped (newlines and tabs survive), the
result is trimmed, and it is capped at 4 KiB on a character boundary with a
truncation marker. It never enters the system prompt, and it is labeled as
server-authored rather than as kloop or project instructions. Placement follows
the tools and the request's final allowlist: when the server's definitions are
inline, the paragraph is attached at request-build time to that server's first
definition that survived the agent-type allowlist — so a restricted sub-agent
still receives it with a tool it can call, and a server with many tools does not
repeat it. When its catalog is deferred, the `tool_search` result that publishes
the server's definitions carries the paragraph, read atomically with that
definition's schema and version. The Program API is generated from the clean
catalog, so the paragraph is not duplicated into `run_program`'s TypeScript
summary. Deferred search output keeps trusted diagnostics and untrusted server
paragraphs in separate blocks, and truncates a paragraph rather than letting the
extra text push the whole result over the per-result offload cap (which would
hide the schemas the search exists to deliver). A result that is at or just
below the cap is left inline without a paragraph when no meaningful block fits;
only a result already strictly over the cap is offloaded. In that case the full
paragraph is kept because the file should contain it, and it is placed after the
response header so the head preview still shows the server name and untrusted
label while the tail preview keeps the schema tail. The added text also counts
toward the round budget; a round already near 128 000 chars may still offload
the longest result, which is the existing history policy rather than a
tool_search decision. Request assembly and route checks read definitions without
building the paragraph; only the final inline attachment and the selected search
results format it. A reconnect that changes the text is picked up through the
ordinary catalog refresh and invalidates old unlocks; a deferred server's
instructions never touch the request prefix until the model searches.

`tool_search` 在解析匹配项前读取来源的目录与就绪版本，发布前按已解析定义记录的实际来源复核。
同一来源的匹配版本不一致，或来源版本在两次读取间变化时，搜索丢弃该来源的匹配与说明，并提示重搜。
动态来源发布新目录或改变就绪状态时同步推进对应版本。工具不可用时，诊断优先采用其所属目录的状态，
目录里找不到该工具时再用名称前缀。其他来源仍可正常发布。调用门禁负责拒绝发布后失效的凭据。

Calls go out with the raw server-side tool name only after core has frozen both
the source's catalog generation and readiness revision. Deferred discovery and a
Program manifest bind the same pair; core checks availability before hooks and
permission, checks the binding again after a pre-tool hook, and the adapter
rechecks under its call/refresh gate immediately before wire I/O. Availability
therefore never authorizes a call: ordinary permission, hooks, sandbox and
concurrency rules remain unchanged once the server is ready. Text content is
flattened; supported image blocks are lifted into canonical model image blocks,
while unsupported binary/audio content degrades to explicit text tags.
`isError: true` surfaces as an is_error tool_result — the same shape as a failing
built-in. MCP tools run serially unless listed in `readonly`, and always ask for
permission unless covered by the current project's durable whole-tool rule or
the WorkspaceId-scoped session cache — the `a`/`p` answers remember ordinary MCP
tools at workspace-session/project granularity. Resource reads are the exception
below.

Layering: core only knows the `ToolSource` trait (`tools/mod.rs`); the wire
client is the `kloop-mcp` crate (protocol layer transport-agnostic behind a
`Transport` trait — stdio and HTTP both implement it; it pulls `reqwest` for
the HTTP transport and the OAuth wire — PKCE/discovery/token exchange/refresh in
`oauth.rs` — but core never depends on it); the CLI glues them (config parsing,
secret resolution, namespacing, the adapter, and the OAuth login command + token
store in `mcp_auth.rs`, so nothing with a terminal/config-file side-effect
leaks into the wire crate). CLI 内部由 `mcp.rs` 保留启动编排和原有公开门面；
`mcp/config.rs` 负责配置、脱敏与命名，`mcp/lifecycle.rs` 负责就绪回执、健康监控
与生命周期所有权，`mcp/tools.rs` 持有每个服务的运行期状态、目录与刷新，
`mcp/resources.rs` 实现三个资源工具。资源工具继续复用对应工具源的就绪状态和
调用/刷新锁；配置层不依赖连接或生命周期。拆分不改变回执字段、故障分类和
启动状态快照的语义。

### MCP resources

Whenever MCP is configured, kloop exposes three global resource helpers. Each
helper routes through the same per-server readiness receipt; a ready server must
also advertise `resources`, while a failed/degraded/stale server reports its
availability state before URI lookup or approval. A requested `server` matches
its exact spelling first; the normalized fallback (case and punctuation folded)
is used only when it names exactly one configured server, so `Foo` and `foo`
remain two distinct servers. The helpers are always deferred
behind `tool_search`, even when the ordinary tool count is below the threshold:

- **list_mcp_resources** `{server?}` lists one server or aggregates all
  resources-capable servers concurrently. It is catalog-only and auto-allowed.
  Single-server and all-server failures are errors; a partial aggregate keeps
  successful entries and names the failed servers.
- **read_mcp_resource** `{server, uri}` reads text or a supported image resource.
  It refreshes `resources/list` first and accepts only a URI the server currently
  advertises; the model-selected server/URI goes through normal external-tool
  approval instead of being treated as intrinsically safe because the operation
  is read-only. Dynamic URI requests advertise Once only and deliberately do not
  produce WorkspaceSession or Project grants; use bypass mode only when broad
  server/resource access is intentional.
- **read_mcp_resource_dir** `{server, uri}` lists direct children through the
  `io.modelcontextprotocol/skills` `directoryRead` extension. It has the same
  current-catalog and approval rule and fails clearly when the capability or URI
  is unsuitable.

Both stdio frames and HTTP JSON/SSE response bodies have an 8 MiB wire cap
before JSON parsing. The SSE parser accepts CRLF, LF, and lone-CR line endings
both inside a frame and as the blank-line separator, and holds an ambiguous
trailing CR until the next byte or stream end. Blank lines are dropped before
the next frame, and the unfinished-frame cap counts frame content, excluding a
trailing run of line terminators that may be the separator, so neither a split
CRLF nor a separator straddling a chunk can change the verdict. The SSE cap
counts `data` bytes, and each frame's content is capped on its own whether it is
complete or unfinished; keep-alive comments are not `data` bytes, so a
long-running call may receive separate comment frames for as long as it runs
without eating the budget its actual messages need. Tool/resource pagination then rejects repeated cursors and
adds page/item/byte budgets; resource reads also cap content count/bytes, while
tools/call validates content count and supported image base64/decoded size before
an image can enter history. Large text within those wire budgets still uses the
ordinary History offload path. Supported
image MIME types become model image blocks; other blobs never inject raw base64.
Resource templates, prompts, sampling/elicitation/roots, and HTTP server-notification
subscription remain outside this slice.

### Deferred tools + tool_search

Past 30 total tools (`[mcp].defer_threshold` overrides; built-ins never
defer), external source definitions stop being sent to the model. A source may
also force selected helpers to defer below that threshold (the MCP resource
helpers do this). The request carries the built-ins plus two extra tools, and
the synthetic context message lists the deferred names:

- **tool_search** `{query, max_results=5}` — `select:<name>[,<name>...]`
  fetches exact tools case-insensitively and deduplicates one selection;
  otherwise exact/prefix names and keyword terms are ranked over name,
  description and schema. Prefix a required term with `+`. `max_results` must
  be a positive integer. Matching tools' full definitions (description + JSON
  schema) come back in the result and unlock at the exact source-definition
  generation that supplied that schema.
- **call_tool** `{tool_name, params}` — the standard deferred execution path for
  providers that refuse to emit calls to names absent from the original tool
  array (some OpenAI-compat models). Ordinary and structured turns unwrap at
  most one envelope per call. Dispatch and subdirectory instruction discovery
  use the resulting call. If a `call_tool` wraps another `call_tool`, the
  innermost tool never runs. Permissions, hooks, concurrency and tool UI events
  use the resulting tool name. Direct calls remain a compatibility optimization
  for providers that permit undeclared names.

The per-call gate answers by name. A built-in is recognized from the catalog
table without building schemas; a source tool is looked up in the merged names
(after the threshold check, then its own `should_defer`), and `select:`
compares names against the already-computed deferred set. None of these
materializes the tool definitions — dispatch must not regenerate run_program's
TypeScript API or clone source schemas just to ask whether one name is
deferred.

`tool_search` is an ordering barrier rather than a read-only concurrent call: in
one assistant response, `tool_search` followed by a deferred source call
publishes the receipt before that call runs; the reverse order deterministically
bounces the still-locked call.

Searching never mutates the current provider tool array or deferred-name notice,
so the request prefix stays cache-friendly. A successful dynamic MCP refresh is
picked up when the next sampling round rebuilds its source snapshot. Unlocks are
capability receipts, not a session-wide `name -> generation` permission: each
receipt binds the immutable source owner slot and definition generation to the
current `WorkspaceId`/effective cwd, worktree transition epoch, permission
policy/session epoch, agent identity/depth, and tool allowlist. If any of those
scopes changes — including entering/leaving a session worktree, a permission
mode or cached approval change, a policy refresh/invalidation, or a child
authority boundary — the old receipt fails closed and the model must search
again. Operations sharing the same live Config and authority share receipts;
same-session compaction keeps them, while child agents and fresh resume/fork
Configs start empty. Rewind and `/clear` start a new session, whose Config
starts empty too; isolated worktrees never inherit them.

The schema and generation are taken from one atomic source snapshot. MCP calls
hold a shared generation gate through the wire request; refresh takes the write
side, so an already-started call completes before publication or a published
replacement rejects the stale call — no check→await race can route through a
new catalog. Calling a deferred tool before searching likewise bounces with
guidance and does not unlock it. Permission rules and the approval cache keep
whole-tool-name granularity; source-forced helpers remain deferred. A
`run_program` bypasses only the deferred discovery lock because its callable
manifest was already exposed in that provider request. The manifest freezes each
source owner/generation and read-only verdict for foreground and background
execution; a post-sampling refresh, same-name owner switch, or newly appearing
tool fails closed instead of changing what old JavaScript can call. Workspace,
permission, sandbox, hooks, and ordinary tool-call gates still apply. Below the
threshold ordinary source tools ship inline. A typed declaration carries a
label capped at 120 characters, elided with `…`: the tool's full description is
already in the same request's catalog, so the manifest is a signature index, not
a second copy. Deferred tools are the exception — no catalog entry backs them,
so their manifest line keeps the whole description.
