# Plan 324 — Chat 轨推理回放（按 pi 模式）

> 2026-12-14 立；✅ 2026-12-14 完成。由 plan 319 的第 1 条拆分而来：319 只做宽松解析，本 plan 处理
> “Chat 推理从只进 transcript 变成同路由可回放”。
> 2026-12-14 用户定：回放判定用 `exact_replay_compatible`（不比较 revision），与 Messages / Responses
> 两条轨及 pi 一致；plan 319 第 5 条曾改为 `matches_attempt`，已撤回。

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

按 pi 的模式实现：**同一 provider / API 类型 / endpoint / 模型产生的推理原样回放，换到别的
provider、endpoint 或模型时剥掉**。不比较 revision：会话内改 effort、A → B → A 切回 A，revision
都会变，但发回去的是同一个模型自己的推理，与另外两条轨的规则一致。（重开会话不一定推进 revision：
`adopt_provider_route` 用上一条 receipt 的 effort 比较，只改配置里的默认 effort 时沿用原 revision。）签名随消息走，不给 Chat 增加 provider 级签名策略；`ProviderRouteReceipt::thinking_signature`
继续保持 Chat 为 `None`。

## 设计

1. **记录来源**
   - Chat 流解析时，把 Thinking 的来源写进 `ContentBlock::Thinking.signature`：
     - 原始推理字段：存字段名（`reasoning_content` / `reasoning` / `reasoning_text`）。plan 319 复审后
       解析按这个顺序取第一个非空字段，记录的就是被选中的那个；
     - `reasoning_details`：存原始 JSON（至少保留 OpenRouter 的 `reasoning.text` /
       `reasoning.summary` / `reasoning.encrypted` 和 Kimi 的 `summary` / `encrypted` 形状）；
     - GitHub Copilot 的 `reasoning_opaque`：pi 同样存进签名并回放（`openai-completions-reasoning.ts`
       的 `opaque` 形状）。2026-12-14 开工时用户定：纳入，存 `{field?, opaque}`，同一条消息取最后一个
       opaque 值，回放时和推理文本一起写回；
     - 没有来源（旧 transcript、无法识别的形状）：保持空签名，表示不可回放。
   - 签名格式必须是可判别的，不能把字段名和 JSON 混在一个字符串里靠猜；实现时用带
     tag 的序列化（例如 `{"kind":"field","name":…}` / `{"kind":"details","details":…}`），
     测试整对象断言。

2. **投影**
   - `provider_request_view` 去掉 `chat_target` 的无条件剥离。Chat 消息在
     `exact_replay_compatible(attempt.identity())` 时原样保留，与 Messages / Responses 同一判定；
     不用 `matches_attempt`：它要求 revision 相等，会话内改 effort 或 A → B → A 切回后就会丢掉之前全部推理。
     provider / endpoint / 模型变化继续走现有 `sanctioned_switch` 投影路径，把 reasoning 剥掉并把
     provenance 清空。
   - `Provider::validate_reasoning_replay`（`provider/src/lib.rs`）目前在任何 Chat reasoning
     到达序列化之前直接拒绝；这条入口校验必须同步改成：Chat 目标允许 provenance 满足
     `exact_replay_compatible` 的 reasoning（与其后对 Messages / Responses 的同一检查合并），其余
     Chat reasoning 仍拒绝。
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
  - 换 provider / endpoint / 模型后 reasoning 被剥掉，transcript 不被改写。
  - 只改 effort（revision 变化、模型不变）后推理照常回放；A → B → A 切回 A 时，A 自己产生的推理
    照常回放，B 期间的消息不带推理。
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

## 完成记录（2026-12-14）

- **签名**：新模块 `provider/src/chat_reasoning.rs`。`ChatReasoningSignature` 以 `kind` 为 tag 序列化成 JSON，
  有 `field` / `details` / `opaque` 三种形状；`decode` 对空串、裸字段名、别的轨的签名、空 details、
  不合法的条目、空 opaque 一律返回 `None`。字段优先级、details 的合并规则（同 index 相邻的 text/summary
  拼接，补齐晚到的 signature/format/id/index，只带签名的 text 补空串）、写回时的取舍（details 优先，其次最后一个
  opaque，最后取第一个有正文的块的字段）都照 pi。`kloop-provider` 新增 `serde` 依赖。
- **解析**：`reasoning_details` 不是数组、`reasoning_opaque` 不是字符串时报协议错；details 里不认识的条目
  跳过。两者算语义内容，终止之后才到同样失败。只收到 encrypted details 或 opaque 时，留下正文为空、带签名的
  Thinking 块。
- **出站**：`to_openai_messages` 按签名写回；签名解不开的 Thinking、redacted 块拒绝。只有推理、没有正文和工具调用的
  assistant 消息不发（pi 同样跳过）：回放之前，投影剥掉推理后也会丢掉这种消息，行为不变。user 分支与
  `split_blocks_for_chat` 的拒绝保持不变。
- **投影与守卫**：`provider_request_view` 去掉 `chat_target`，Chat 目标在 `exact_replay_compatible` 时走
  `chat_replay_view`：assistant 消息里签名可解的 Thinking 保留，其余推理剥掉；剥光后清掉 provenance，空 assistant
  消息不发。来源不相容时和另外两条轨一样，要有 durable switch 授权才剥。`Provider::validate_reasoning_replay`
  删掉 Chat 的提前拒绝。
- **文档**：`rust/design/foundations.md` 的 provenance 段拆出 Chat 回放一段，`rust/design/running.md` 更新了
  未知键说明、回放字段的类型校验、回放规则，以及真实三轨测试的描述（那个测试假设 Chat 模型不产生推理，
  测试本身没改）。
- **验证**：`cargo test -p kloop-provider` 全部通过（lib 78 项、openai 56 项等），`cargo test -p kloop-core --lib`
  1646 项通过、2 项忽略。core 第一次跑时 bash/shell_env 几项起进程的用例失败，重跑全部通过，这些用例与本次改动无关。
  `cargo clippy -p kloop-provider --all-targets -- -D warnings` 通过。core 的 clippy 在 main 上原本就报错
  （lib 3 处：memory.rs、permissions；测试代码里另有 `cloned_ref_to_slice_refs`），本次改动的文件里没有新增。
  `cargo fmt` 检查通过。
  没有跑 workspace 全量、parity 和真实 API；真实网关（DeepSeek/GLM 的 `reasoning_content`、OpenRouter details、
  Copilot opaque）的回放是否被接受还没有验证。

## 复审修订（2026-12-14）

用户转来三条审查意见，要求权衡修复的必要性和代价。

1. **完整 message 里的条目被合并（P2）：修。** `choice.message` 和 `choice.delta` 原来共用同一套增量合并逻辑。
   完整消息里两条相邻、没有 index 的 `reasoning.text` 会被拼成一条。现在按 payload 分开处理：
   完整消息只收下条目、不合并（`note_complete_details`），增量仍走合并（`note_detail_deltas`）。
   增量合并前另外加上 opencode 的冲突判定：两边在 id、index、format 上各有不同的非空值，或者各带一个
   不同的签名，就不拼接。pi 只看 index，它的合并用例在新规则下照样成立。
2. **Kimi 短类型被丢掉（P2）：修，但不按审查建议直接放行。** 本 plan 要求保留 Kimi 的 `summary` / `encrypted`，
   初版没做，注释里“Kimi 经 OpenRouter 也用这三种”的说法也没有出处。出处是 opencode 的 Kimi 用例：
   Kimi 的完整推理在 `reasoning_content` 里，`reasoning_details` 是另一份摘要和加密文，回放时两者都要写回，
   并去掉流式的 `index`。如果只是放行短类型，“details 优先、不写原字段”的规则会让 `reasoning_content`
   不再写回，比只按字段回放更糟。现在的做法：
   - `Details` 签名加一个可选的 `field`；
   - 合法类型加上 `summary`（`summary` 字符串）和 `encrypted`（`encrypted` 字符串），`summary` 按增量规则合并；
   - 写回时 Kimi 条目只留类型和内容，正文同时写回记录的字段，没有记录字段时用 `reasoning_content`；
   - 没有原始字段时，用 Kimi 的 summary 作推理文本。
3. **估算重复计数（P3）：不改代码，只记进 DESIGN。** 估算一直对 `items` 里的整块序列化，和请求实际发什么无关。
   回放之前 Chat 推理计 1 次、发 0 次，现在 details 形状计约 2 次、发 1 次，高估的量没有变。field 和 opaque
   两种形状反而估准了。要修正，就得让每次预测都要走的估算去解码 provider 签名，代价不划算。下一次 usage
   报告会重新锚定估算。

验证：`cargo test -p kloop-provider` 全部通过（lib 81 项，openai 59 项，新增冲突、完整消息、两条 Kimi 往返用例）。
完整消息用例做过变异检查：把 Message 分支改回合并路径，它会失败。`cargo clippy -p kloop-provider --all-targets
-- -D warnings`、fmt 通过。core 的 history 与 rollout::validate 53 项通过。没有跑全量、parity，也没有用真实
Kimi / OpenRouter 网关验证。

## 真实网关验证（2026-12-14）

用户要求用 kloop 配置里现有的凭据测试。没有改用户的配置：先在临时 HOME 里生成一份 Chat 轨配置，用完连同会话记录一起删掉。

- **通过：`reasoning_content` 同路由回放。** 测的是一个 OpenAI 兼容网关的 chat 路由，模型是 Claude haiku 和 sonnet。
  用 `--headless` 跑“先用 `read_file` 读文件，再回答”的两轮请求，两个模型都答对了。rollout 里推理的签名都是
  `{"kind":"field","name":"reasoning_content"}`。另外在本地加了一个转发代理，只记录键和长度。它看到第二次请求的
  assistant 消息同时带着 `reasoning_content` 和 `tool_calls`，推理长度和存下来的一致，网关返回 200。
- **未测：DeepSeek / GLM（2026-12-28 已补测，见文末）。** 现有凭据都走不了它们的 chat 路由：一把 key 只允许 responses 路由，另一个地址的
  chat 路由上没有这两个模型。所以“这类模型在工具调用轮次要求回放推理”这个动机，还没在真实端点上验证。
- **未测：OpenRouter `reasoning_details`、Copilot `reasoning_opaque`、Kimi 方言。** 配置里没有这几个网关。
- 配置注意：Messages 轨的 base_url 不带 `/v1`，同一网关改走 chat 路由时要自己补上，否则 404。

## 二次复审（2026-12-14）

用户又转来三条审查意见，同样要求权衡修复的必要性和代价。

1. **Kimi 只返回加密条目时漏发 `reasoning_content`（P2）：修。** 写回时原来只在正文非空时写这个字段。
   opencode 的注释写明 Kimi 要求回放的 assistant 消息带上它，details 里有 Kimi 条目而正文为空时就写空串。
   现在照做：有 Kimi 条目就写，正文可以是空串。改动只是去掉一个条件。
2. **空 format 把同一条推理的正文和签名拆开（P2）：修。** 这条冲突判定是照 opencode 抄的，opencode 也会把
   `""` 当作一个值。我们的合并步骤本来会把空 format 补成真值，冲突判定却先把它拦下，两处自相矛盾。
   现在冲突判定和 id 的补齐都把空串当作没给，与签名一直用的非空判定一致。代价是在没有 index、没有 id 的
   边缘情况下，一条空 format 的条目会和后面带 format 的条目拼成一条，这和 pi 只看 index 的行为相同。
3. **“高估的量没有变”只在同路由成立（P3）：不改代码，改正 DESIGN 的说法。** 上一轮第 3 条的结论说宽了。
   换路由后请求投影整块剥掉推理，估算仍计正文和 details，高估约是回放之前的两倍。只在没有锚点覆盖这些推理
   时才看得到，例如恢复会话后在新路由上的第一次请求，可能提前预测溢出。Anthropic 的签名和 Responses 的
   `encrypted_content` 早就是这样。要修，就得让每次预测按当前路由的请求投影去估，三条轨一起改，超出本 plan
   的范围。

验证：`cargo test -p kloop-provider --lib chat_reasoning` 10 项、`--test openai` 60 项通过。新增空 id/format
合并、Kimi 只有加密条目的写回和端到端用例。两处修复都做过变异检查：逐一改回原样，对应用例失败。`cargo clippy
-p kloop-provider --all-targets -- -D warnings`、fmt 通过。没有跑全量、parity，也没有真实 Kimi / OpenRouter
网关可验。

## 真实网关验证（二）：DeepSeek / GLM（2026-12-28）

用户说明现有的一个网关也支持 chat 路由。临时 HOME 里的配置只放假 key，请求经本机回环代理转发，真 key 只在代理内存里；
代理比对每次响应的 `reasoning_content` 和之后请求里带回的内容。每个模型两次 `--headless`：先连续读两个文件再回答，退出后
`--resume` 再问一句。

| 模型 | 工具轮次逐字回放 | 恢复会话后逐字回放 | 工具轮次请求省略 `reasoning_content` 重发 |
|---|---|---|---|
| `deepseek-v4.1-flash-1214` | 通过 | 通过 | 200，答案相同 |
| `deepseek-v4.1-flash-1017` | 通过 | 通过 | 200，答案相同 |
| `glm-5.3-flash` | 通过 | 通过 | 200，答案相同 |
| `glm-5.3-flashx` | 未测 | 未测 | 未测 |

- 三个模型的四次请求都返回 200，两次回答都对；签名都是 `{"kind":"field","name":"reasoning_content"}`。
- `glm-5.3-flashx` 第一次请求就被网关以 403 拒绝（这把 key 的用途不允许走该路由），与回放无关。
- 最后一列每个模型只重发了一个请求：首次运行的第三次请求，历史里有两条带工具调用的 assistant 消息和两次工具结果，等模型给
  最终回答；重发时两条消息的 `reasoning_content` 都省略。结论只到「这三个请求省略后仍被接受」。没有重发第二次请求（只有一次
  工具结果）和恢复会话后的请求，不能推广到其他轮次、其他模型或整个网关。「工具调用轮次缺推理会被拒」这个动机因此没有得到
  证实，也没有被否定。
- 每个模型只跑了一遍，没有比较回放对回答质量的影响。
- OpenRouter `reasoning_details`、Copilot `reasoning_opaque`、Kimi 方言仍未测，没有对应网关。
