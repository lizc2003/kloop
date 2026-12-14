# Plan 324 — Chat 轨推理回放（按 pi 模式）

> 2026-12-14 立；待实现。由 plan 319 的第 1 条拆分而来：319 只做宽松解析，本 plan 处理
> “Chat 推理从只进 transcript 变成同路由可回放”。

## 背景

- kloop 现在把 Chat 轨推理当作只读 transcript 数据：`provider_request_view` 对 Chat 目标
  无条件剥掉 reasoning（`core/src/history.rs` `provider_request_view` 里的 `chat_target`），出站翻译
  遇到 Thinking 直接拒绝（`provider/src/openai.rs` `to_openai_messages` 的 assistant 分支；user 分支与
  `split_blocks_for_chat` 的同类拒绝不涉及回放），设计注释写明 “what Chat must not do is replay it”
  （`core/src/provider_route.rs`，搜这句原文）。
- pi 的 Chat 轨相反：推理文本来自哪个字段、或 OpenRouter/Kimi 的 `reasoning_details` 原始
  JSON，都存进 thinking signature；同一模型下一轮原样写回，换模型时剥掉
  （`packages/ai/src/api/openai-completions.ts:1254-1418`、
  `packages/ai/src/api/transform-messages.ts:130-155`）。DeepSeek/GLM 一类推理模型在
  tool-call 轮次要求回放 `reasoning_content`，不回放会被上游拒绝。
- 参考项目里 opencode、codewhale 也做同类回放；extra_content（Gemini 工具签名）pi 在 Chat
  轨不处理，本 plan 同样不做。

## 决定

按 pi 的模式实现：**同路由（provider/model/endpoint/revision 完全一致）回放，路由或模型变化
时剥掉**。签名随消息走，不给 Chat 增加 provider 级签名策略；`ProviderRouteReceipt::thinking_signature`
继续保持 Chat 为 `None`。

## 设计

1. **记录来源**
   - Chat 流解析时，把 Thinking 的来源写进 `ContentBlock::Thinking.signature`：
     - 原始推理字段：存字段名（`reasoning_content` / `reasoning` / `reasoning_text`）。plan 319 复审后
       解析按这个顺序取第一个非空字段，记录的就是被选中的那个；
     - `reasoning_details`：存原始 JSON（至少保留 OpenRouter 的 `reasoning.text` /
       `reasoning.summary` / `reasoning.encrypted` 和 Kimi 的 `summary` / `encrypted` 形状）；
     - GitHub Copilot 的 `reasoning_opaque`：pi 同样存进签名并回放（`openai-completions-reasoning.ts`
       的 `opaque` 形状），开工时定是否纳入；
     - 没有来源（旧 transcript、无法识别的形状）：保持空签名，表示不可回放。
   - 签名格式必须是可判别的，不能把字段名和 JSON 混在一个字符串里靠猜；实现时用带
     tag 的序列化（例如 `{"kind":"field","name":…}` / `{"kind":"details","details":…}`），
     测试整对象断言。

2. **投影**
   - `provider_request_view` 去掉 `chat_target` 的无条件剥离。Chat 消息只在
     `matches_attempt(attempt.identity())` 时原样保留——它要求 `route_revision` 也相等，
     不能用 `exact_replay_compatible`（后者故意忽略 revision，A → B → A 会把旧 A 的推理
     重新发给 A）。路由变化继续走现有 `sanctioned_switch` 投影路径，把 reasoning 剥掉并把
     provenance 清空。
   - `Provider::validate_reasoning_replay`（`provider/src/lib.rs`）目前在任何 Chat reasoning
     到达序列化之前直接拒绝；这条入口校验必须同步改成：Chat 目标允许带有
     `matches_attempt` provenance 的 reasoning，其余 Chat reasoning 仍拒绝。
   - 空签名或不可识别签名的 Chat Thinking 不参与回放，投影时剥掉；不能把“无法证明来源”的
     推理发给上游。
   - `ReasoningShape` 的 block-shape 校验保持：Chat 出现 redacted thinking 仍视为不合法。

3. **出站**
   - `to_openai_messages` 接受 Thinking 块：
     - `kind=field` 时把同一消息的 Thinking 文本合并后写回该字段；
     - `kind=details` 时写回 `reasoning_details` 原始 JSON，不再写原始字段；
     - 文本为空但签名在（例如只收到 encrypted details）时仍要写回 details，供上游恢复连续性。
   - 不再对“授权请求视图里残留推理”报错；只对不可识别/不可回放的签名拒绝或剥掉（按第 2 条，
     投影阶段已处理，出站只做防御）。

4. **跨轨**
   - Chat → Messages / Responses 的推理仍按原规则处理：没有对应签名契约就剥掉，不搬运。
   - Messages / Responses → Chat 同样不把 Anthropic/Responses 的签名当 Chat 签名回放。

5. **兼容矩阵**
   - 不复制 pi 的 `detectCompat` 整表。先按 pi 的默认档实现；若某个网关要求
     `requiresReasoningContentOnAssistantMessages` 之类的开关，按现有 provider 配置面加显式项，
     不内置按 URL 猜 provider 的表。

## 验收

- Chat 单测/集成测试：
  - 同一路由：`reasoning_content` / `reasoning` / `reasoning_text` 原字段回放；`reasoning_details`
    原始 JSON 回放；空签名不回放。
  - 换 provider/model/endpoint/revision 后 reasoning 被剥掉，transcript 不被改写；
    A → B → A 的第三个 A 不能回放旧 A 的推理（revision 不等）。
  - 只收到 encrypted details、没有可读推理时仍回放 details。
  - Chat 出站不再因 Thinking 块报 “not removed by the authorized request view”，
    `Provider::validate_reasoning_replay` 也不再在最前面拒绝 Chat reasoning。
- core history 定向测试覆盖投影与恢复；同步 `rust/design/running.md` 与
  `rust/design/foundations.md` 中关于 Chat 推理/`thinking_signature` 的段落。
- 不跑 workspace 全量、parity、真实 API；需要真实网关验证时单列。

## 非目标

- grammar / `custom` tool call：kloop 没有该抽象，按未知键忽略。
- Gemini `extra_content.google.thought_signature`：pi 的 Chat 轨也不处理。
- pi 的 provider 兼容矩阵、模型元数据表、成本/缓存字段。
