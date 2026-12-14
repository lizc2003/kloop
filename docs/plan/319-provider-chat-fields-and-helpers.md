# Plan 319 — provider：Chat 轨未知字段、截断 helper 与签名注释

> 2026-12-08 立；✅ 2026-12-14 完成。2026-12-14 第 1 条定为按 pi 宽松解析；推理回放拆到 plan 324。
> 开工复核：三处白名单、两处截断、`thinking_signature` 的 None 语义都成立；来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。

## 1. Chat 轨的字段白名单 ✅

- `provider/src/openai.rs` 对 delta（以及非流式 `message`）和 tool_call 条目的键做严格白名单。出现任何额外的键，即使值是 null，
  都是不可重试的协议错误，报错文案也不点名是哪个字段。Responses 轨已经改成点名了。
- 厂商扩展字段可能命中这条，例如 OpenRouter 的 `reasoning_details`、Gemini 兼容端点 tool_call 里的 `extra_content`、
  网关回传的 `"function_call": null`。这些都基于公开资料的记忆，开工时核实。
- 做法（2026-12-14 用户定：按 pi 的宽松解析）：
  - 删掉三处未知键拒绝：delta/message 负载、tool call 条目、tool function。未知键一律忽略，
    值为 null 的键等同缺失；已知语义字段仍做类型校验。
  - 补 `reasoning_text` 别名，与 `reasoning_content` / `reasoning` 一起做冲突校验。
  - `finish_reason` 未知时像 pi 一样把原因带进报错（有界）。
  - `reasoning_details` 的消费与回放不在本条内，另见 plan 324。
- 实现：未知键校验从三处删除；`reasoning_text` 加入别名冲突校验；未知 `finish_reason` 用
  `clip_chars` 有界点名。验证：`cargo test -p kloop-provider --test openai` 39 项（新增
  未知 delta/tool_call 字段放行、`reasoning_text`、别名冲突、未知 finish_reason 四组）、
  `cargo test -p kloop-provider --lib` 71 项。

## 2. 手写的字符截断 ✅

- `provider/src/responses.rs` 的 `bounded_reason`、`provider/src/stream.rs` 的 4096 字符截断，都与
  `kloop_protocol::clip_chars` 等价。core 里也有几处，开工时 grep `chars().take(` 一起收拢。
- 实现：`bounded_reason` 删除，两处调用改用 `clip_chars(…, 80, "…")`；`sanitized_http_error`
  改用 `clip_chars(…, 4096, "… [truncated]")`；core 收拢 `agent_preview`、`program_preview`、
  `summary_line`、`approval_replay::clip`。其余 `chars().take(` 是无条件截断或始终追加后缀，
  输出不等价，未改。验证：provider 上述 110 项、core `agent_preview` 1 项与 codemode 54 项通过。

## 3. `thinking_signature` 的注释与旧语义 ✅

- `protocol/src/lib.rs` 的 `ProviderRouteReceipt::thinking_signature` 注释说"缺席即旧 receipt"。可是 Chat / Responses / Mock
  三条轨每次写入的都是 None，因为它们没有签名契约。
- core 里另有按"旧 receipt"处理的分支，参见 history 测试 `thinking_signature_legacy_receipts_adopt_the_configured_policy`。
- 决定（2026-12-14）：保留旧 receipt 行为，只修正注释。`None` 同时表示“该轨无签名契约”
  （Chat / Responses / Mock 的正常值）和“旧 Messages receipt 未记录策略”；重开时按当前配置
  补 revision。删掉守卫会让旧 Anthropic 会话在打开前就 `RouteDrift`，而这段处理本身就是
  这个含义的实现，不是另一套格式。
- 实现：`protocol/src/lib.rs` 的字段注释写明两种含义；`provider_route.rs`、`history.rs`
  两处守卫各加一句约束说明。`rust/design/foundations.md` 与 `running.md` 的现有表述已经正确，
  未改。验证：纯注释改动，未编译/跑测试。

## 验收

- Chat 轨单测：未知字段（含非 null 值与 `null`）被忽略且不影响结果；`reasoning_text` 正常入库；
  未知 `finish_reason` 的报错带原因。
- 截断改动前后输出逐字节一致。
- 第 3 条按决定改注释或删分支，同步 DESIGN。
