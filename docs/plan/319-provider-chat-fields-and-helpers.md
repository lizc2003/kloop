# Plan 319 — provider：Chat 轨未知字段、截断 helper 与签名注释

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。均来自分领域审查报告，**待复核**。

## 1. Chat 轨的字段白名单

- `provider/src/openai.rs` 对 delta（以及非流式 `message`）和 tool_call 条目的键做严格白名单。出现任何额外的键，即使值是 null，
  都是不可重试的协议错误，报错文案也不点名是哪个字段。Responses 轨已经改成点名了。
- 厂商扩展字段可能命中这条，例如 OpenRouter 的 `reasoning_details`、Gemini 兼容端点 tool_call 里的 `extra_content`、
  网关回传的 `"function_call": null`。这些都基于公开资料的记忆，开工时核实。
- 做法：
  - **必做**：报错里点名字段（有界），与 Responses 轨一致。
  - **开工时问用户**：要不要放宽，例如值为 null 的未知键放行，或未知键一律忽略、只对已知语义字段做类型校验。
    放宽属于设计取舍。

## 2. 手写的字符截断

- `provider/src/responses.rs` 的 `bounded_reason`、`provider/src/stream.rs` 的 4096 字符截断，都与
  `kloop_protocol::clip_chars` 等价。core 里也有几处，开工时 grep `chars().take(` 一起收拢。

## 3. `thinking_signature` 的注释与旧语义

- `protocol/src/lib.rs` 的 `ProviderRouteReceipt::thinking_signature` 注释说"缺席即旧 receipt"。可是 Chat / Responses / Mock
  三条轨每次写入的都是 None，因为它们没有签名契约。
- core 里另有按"旧 receipt"处理的分支，参见 history 测试 `thinking_signature_legacy_receipts_adopt_the_configured_policy`。
- 按 AGENTS.md"不考虑兼容性"，**开工时问用户**：是删掉旧 receipt 分支（让旧会话按失败路径走），还是只把注释改成
  "None = 该轨无签名契约"。

## 验收

- Chat 轨单测：未知字段报错里带字段名。第 1 条若放宽，补放行用例。
- 截断改动前后输出逐字节一致。
- 第 3 条按决定改注释或删分支，同步 DESIGN。
