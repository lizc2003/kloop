# Plan 319 — provider：Chat 轨未知字段、截断 helper 与签名注释

> 2026-12-08 立；✅ 2026-12-14 完成。2026-12-14 第 1 条定为按 pi 宽松解析；推理回放拆到 plan 324。
> 2026-12-14 复审：用户要求参照 pi 让方案更合理，第 1 条的宽松范围扩到帧、choice、tool call 三层，见第 4 条。
> 开工复核：三处白名单、两处截断、`thinking_signature` 的 None 语义都成立；来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。

## 1. Chat 轨的字段白名单 ✅

- `provider/src/openai.rs` 对 delta（以及非流式 `message`）和 tool_call 条目的键做严格白名单。出现任何额外的键，即使值是 null，
  都是不可重试的协议错误，报错文案也不点名是哪个字段。Responses 轨已经改成点名了。
- 厂商扩展字段可能命中这条，例如 OpenRouter 的 `reasoning_details`、Gemini 兼容端点 tool_call 里的 `extra_content`、
  网关回传的 `"function_call": null`。这些都基于公开资料的记忆，开工时核实。
- 做法（2026-12-14 用户定：按 pi 的宽松解析）：
  - 删掉三处未知键拒绝：delta/message 负载、tool call 条目、tool function。未知键一律忽略，
    值为 null 的键等同缺失；已知语义字段仍做类型校验。
  - 补 `reasoning_text` 别名，与 `reasoning_content` / `reasoning` 一起做冲突校验（复审改为按优先级取值，见第 4 条）。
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
- 复审补漏：`rollout/sessions.rs` 的 `user_snippet` 也是“超长才加 …”，先截断再把换行换成空格与原
  输出一致，改用 `clip_chars`，补 `user_snippet_flattens_newlines_and_marks_truncation`；provider 里三处
  `clip_chars(…, 80, "…")` 收成 `wire_value_excerpt`，引用线上值的长度上限只写一处。

## 3. `thinking_signature` 的注释与旧语义 ✅

- `protocol/src/lib.rs` 的 `ProviderRouteReceipt::thinking_signature` 注释说"缺席即旧 receipt"。可是 Chat / Responses / Mock
  三条轨每次写入的都是 None，因为它们没有签名契约。
- core 里另有按"旧 receipt"处理的分支，参见 history 测试 `thinking_signature_legacy_receipts_adopt_the_configured_policy`。
- 初版决定（2026-12-14）：保留旧 receipt 行为，只修正注释。复审时发现理由不成立：会话打开先走
  `adopt_or_initialize_provider_route`，整对象比较 receipt，缺策略与配置不同就按普通路由差异补
  `reopened` revision，之后 `from_timeline` 恢复的是这条新 receipt；两处 `is_some() &&` 守卫只在
  rewind 回退恢复与请求投影里给缺策略的 Messages receipt 开口子，是兼容分支。
- 决定（2026-12-14 用户定）：按“不考虑兼容性”删除兼容分支。
- 实现：`provider_route.rs` 的 `restore_route` 与 `history.rs` 的 `provider_request_view` 改为策略
  直接相等比较；`protocol/src/lib.rs` 字段注释改为“只有 Messages 记录策略，缺策略的 Messages receipt
  与任何配置都不相符”；history 测试 `thinking_signature_legacy_receipts_adopt_the_configured_policy`
  换成 `messages_receipt_without_signature_policy_matches_no_route`（恢复报 `RouteDrift`、请求投影报错）；
  `foundations.md` 删去旧 receipt 的特殊说明。验证见第 4 条之后的复审验证。

## 4. 复审：参照 pi 再对齐 Chat 解析 ✅

- 起因：第 1 条只删了键白名单，没有承诺的“null 等同缺失”在 tool call 内不成立（`type`、`function`、
  `arguments` 为 null 仍报错）；对照 pi（`refs/pi/packages/ai/src/api/openai-completions.ts`）还有几处
  无语义结构上的硬失败。
- 改动（`provider/src/openai.rs`）：
  - null 一律等同缺失，含 tool call 内的 `index`/`type`/`function`/`arguments`。
  - tool call 改为按到达顺序累积：有 wire index 时按 index 归并（标准线路不变）；没有 index 时按 id
    归并，二者都没有就开新调用，与 pi 一致。非流式 `message.tool_calls` 本来就不带 index，因此一起修好。
  - 推理三个别名按 `reasoning_content` > `reasoning` > `reasoning_text` 取第一个非空，去掉冲突报错：
    这条轨的推理不回放，两字段不一致只影响展示，不值得让整轮以不可重试错误失败；plan 324 需要的
    “来自哪个字段”也由这个优先级给出。三个字段仍做类型校验。
  - `finish_reason`：补 `end`；`error`/`network_error` 按流内错误处理，可重试（已输出内容后仍由
    `after_semantic_output` 拦住重采样），报错带 OpenRouter 的 `native_finish_reason`；尾帧重复同一
    原因时接受（pi 有 OpenRouter 的对应测试），原因不同仍失败。
  - 帧级：没有 choice 的帧（`choices` 缺失、为 null 或为空数组，如 Azure 内容过滤的首帧）直接跳过；
    choice 可缺 `index`、可只带 `finish_reason` 不带 delta；choice 上的 `usage`（Moonshot）在帧上没有
    usage 时读取。类型不对（`choices` 非数组、帧非对象、delta 非对象）仍是协议错误。
  - 未采纳：pi 的 `detectCompat` 兼容表、`supportsFinishReason` 开关、grammar/custom tool call，以及
    缺最终 id/name 时放行（kloop 仍按“缺最终工具身份即失败”）。
- 验证：`cargo test -p kloop-provider --test openai` 43 项（新增 null 字段、无 index 归并（流式与
  `message` 两种）、别名优先级、帧/choice 宽松、`end`/`error`/`network_error` 五组，重复 finish 用例改为
  同值放行、异值失败）、`cargo test -p kloop-provider --lib` 71 项、`cargo clippy -p kloop-provider
  --all-targets -D warnings`、`cargo fmt -p kloop-provider --check`。

## 验收

- Chat 轨单测：未知字段（含非 null 值与 `null`）被忽略且不影响结果；`reasoning_text` 正常入库；
  未知 `finish_reason` 的报错带原因。
- 截断改动前后输出逐字节一致。
- 第 3 条按决定改注释或删分支，同步 DESIGN。

## 复审验证（第 2、3 条补改）

- `cargo test -p kloop-core --lib -- history:: provider_route rewind rollout::sessions` 115 项（含新
  `messages_receipt_without_signature_policy_matches_no_route`）、`rollout::sessions::tests::user_snippet` 1 项；
  `cargo test -p kloop-provider` 全部通过（lib 71、openai 43、responses 57 等）；`cargo test -p kloop-protocol --lib`；
  三个 crate 的 fmt。`cargo clippy -p kloop-core … -D warnings` 只报未改文件里的既有问题，改动文件无告警。

## 5. 复审修订：错误面与工具顺序（2026-12-14）

- `finish_label` 把上游 `finish_reason` / `native_finish_reason` 直接拼进错误，绕过了本仓“上游文本
  必须先脱敏”的规则。现在先 `redact_secret` 再 `wire_value_excerpt`；secret 短到无法安全做子串
  匹配时整段替换，避免前缀泄漏。
- `error` / `network_error` 从固定 `incomplete_protocol` 改为走 `classify::stream_failure`：
  `insufficient_quota` 仍然致命，`model_context_window_exceeded` 映射到上下文溢出触发压缩，其余
  保持可重试；`native_finish_reason` 作为 message 参与分类和脱敏。（已被第 6、7 条修订：以 native
  为分类标签；z.ai 直接发的该值另行映射。）
- 工具调用收尾按首次 wire index 稳定排序，恢复有索引调用的原有执行顺序（core 按到达顺序切并发
  批次）；未索引调用保持到达顺序排在后面。（**已被取代**，现行规则见第 7 条：有索引调用原位排序。）
- index 未命中时回查 id，把新 index 绑定到已有调用；同一调用的 index 变化直接报错，不再拆成两条
  后在终态报重复 id。
- `event: error` 直接携带错误对象（没有 `error` 包装）时也按错误帧处理，不再被“无 choice 跳过”
  分支吞掉。
- plan 324 的投影从 `exact_replay_compatible`（忽略 revision）改为 `matches_attempt`，补上
  A → B → A 不回放旧 A 推理的验收，并把 `Provider::validate_reasoning_replay` 的 Chat 拒绝列入
  必改项。（2026-12-14 用户定撤回 `matches_attempt` 与这条验收：plan 324 仍用 `exact_replay_compatible`，
  理由见该 plan 的“决定”；`validate_reasoning_replay` 一项保留。）
- 验证：`cargo test -p kloop-provider --test openai` 47 项（新增脱敏、配额/溢出分类、直传错误帧、
  index 顺序、id→index 归并五组）、`cargo test -p kloop-provider --lib` 71 项、
  `cargo fmt -p kloop-provider -- --check`。未跑 workspace 全量、parity、真实 API。

## 6. 第三轮复审：脱敏出口、z.ai 终止原因、混合顺序（2026-12-14）

- 来源：对 d0c4d071 的审查与 viewer 审查合并，用户同意一并修。
- 脱敏收到共享出口：
  - `wire_value_excerpt(value, secret)` 先脱敏再截断。secret 短到 `redact_secret` 无法替换时，
    值里根本不含它就照常显示（与长 secret 子串替换的保证相同），含它才整段丢弃；否则短 key 的
    本地服务每次出错都会丢掉 `server_error` 这类标签。
  - `classify::stream_failure` 用原始标签分类，渲染用 `wire_value_excerpt`：Chat 包装/裸错误帧、
    Anthropic `error`、Responses `response.failed`/`error` 四个入口一起覆盖（viewer 第 1 条；原先
    只有 message 脱敏，标签既不脱敏也不截断，这是共享函数的既有缺口，不只裸帧入口）。
  - Responses 的 `IncompleteReason::Provider` 与未知事件名同样走它（第 5 条只修了 Chat）。
- `finish_reason`：
  - 第 5 条的溢出用例造的是 `error` + native 的形状，z.ai 实际直接发
    `finish_reason: "model_context_window_exceeded"`（classify 表与 pi 的 overflow.ts 都注明），原先
    落进未知分支成为不可重试协议错误。现映射为 `OutputLimit(ModelContextWindow)`，与 Messages 轨
    同名 stop_reason 一致并保留已输出内容；同一份智谱文档的 `sensitive` 映射为 `Filtered`。
    第 5 条“`model_context_window_exceeded` 映射到上下文溢出”只对 native 形状成立。
  - `error`/`network_error` 以 native 为分类标签（无 native 时用 reason），message 写
    `finish_reason {reason}`：native 的 `authentication_error` 等致命标签不再被重试（viewer 第 3 条），
    报错也看得出来自 finish_reason。
- 工具顺序：全部调用都带 index 才按 index 排序，否则保留到达顺序；混合时没有统一的 index 空间，
  第 5 条的“有 index 的排前面”会让先到的无 index 写操作被后到的有 index 读操作超车（viewer 第 2 条）。
  （**已被取代**，现行规则见第 7 条。）
- 未改：Responses `on_lifecycle` 的 “response identity changed from {seen} to {id}” 仍原样引用上游 id。
- 验证：`cargo test -p kloop-provider` 全部通过（lib 72 含 `wire_value_excerpt_redacts_before_clipping`、
  openai 51 新增 z.ai 终止原因、错误帧标签脱敏、混合顺序、index 变化四组并给上游错误补
  `authentication_error`、anthropic 36、responses 57）；`cargo clippy -p kloop-provider --all-targets
  -- -D warnings`；`cargo fmt -p kloop-provider -- --check`。未跑 workspace 全量、parity、真实 API。

## 7. 第四轮复审：z.ai 输入超窗、混合排序、文档覆盖面（2026-12-14）

- 来源：两份审查合并，按必要性与代价取舍。
- z.ai `model_context_window_exceeded` 无正文时（输入本身占满窗口）：第 6 条映射成
  `OutputLimit(ModelContextWindow)`，而 core 对这种输出上限不检查正文是否为空（只有 `MaxOutputTokens`
  检查），会插入续写提示重采样到 `TRUNCATION_RECOVERY_LIMIT`，每次只让 prompt 更长，永远走不到压缩。
  现在收尾时既无正文也无工具调用就报 `context_overflow`，进入现有压缩路径；有正文时仍是输出上限
  （与 Messages 轨、opencode 一致）。只有推理时 Chat 推理不可回放，sampling 同样按溢出处理。
- 混合排序：第 6 条“全部带 index 才排序”会让一个无 index 调用打乱其他调用的 index 顺序（index 1 读、
  index 0 写、无 index 调用依次到达 → 先读后写）。改为有索引调用在它们占的位置上按 index 原地排序，
  无索引调用保留到达位置，两种混合情况都对。用例 `mixed_index_tool_calls_sort_indexed_calls_in_place`
  覆盖两种排列。（“都对”说过了头，见第 8 条。）
- 文档覆盖面：DESIGN 与 HANDOFF 写成“所有引用线上值的地方都已脱敏”，实际 Responses 的 response id
  变更、item 类型/状态报错仍原样拼接。按实际覆盖范围改写措辞，不改代码：要覆盖就得把 secret 穿过 item
  解析的各层，代价明显更高，而网关把凭据回显进 response id 或 item 类型/状态的可能性很低。第 5、6 条
  里被取代的排序规则已标注。
- 验证：`cargo test -p kloop-provider --test openai` 51 项（z.ai 用例补无正文溢出、混合排序用例改写为
  两种排列）、`--lib` 72 项、`cargo clippy -p kloop-provider --all-targets -- -D warnings`、
  `cargo fmt -p kloop-provider -- --check`。未跑 workspace 全量、parity、真实 API。

## 8. 第五轮复审：纯空白超窗、混合排序措辞、plan 324 的 revision 说法（2026-12-14）

- 来源：两份审查合并，按必要性与代价取舍。
- 纯空白正文 + `model_context_window_exceeded`：**不修，钉住现状**。只把 provider 的判定改成
  `trim().is_empty()` 会更糟：空白已作为 `TextDelta` 发出，core 的 `replayable_partial` 不 trim，
  报溢出会归为 `AfterOutput`，而 `context_overflow` 不可重试，整轮直接失败、不压缩。要做对还得改
  core 的“算不算已输出”判定，但 core 刻意把续写里的空白当内容（`absorb_answer_text`），动它会波及
  所有轨的流中断续写。现状下纯空白走一次续写，下一轮 prompt 更长、无正文超窗后压缩，多花一次请求
  能自愈。provider 判定旁补注释说明为何是 empty 不是 blank，z.ai 用例补一个 `"\n"` 的输出上限。
- 混合排序措辞：第 7 条与 DESIGN 写的“先到的无 index 写不会被超车”代码并不保证。实现是无索引调用
  占住绝对到达槽位，有索引调用按 index 填其余槽位：index 1 读、无 index 写、index 0 读依次到达，
  执行为 index 0 读、写、index 1 读。改成按连续 indexed run 分段排序能避免这种超车，但放弃全局 index
  顺序，代价更大；只收窄措辞（代码注释、foundations.md、running.md），用例补夹在中间的排列。
- plan 324：重开会话不一定推进 revision（`adopt_provider_route` 用上一条 receipt 的 effort 比较），
  改用会话内改 effort 与 A → B → A 作例子。
- 验证：`cargo test -p kloop-provider --test openai` 51 项（z.ai 用例补纯空白、混合排序用例补夹在中间的
  排列）、`--lib` 72 项、`cargo clippy -p kloop-provider --all-targets -- -D warnings`、
  `cargo fmt -p kloop-provider -- --check`。core 未改，未跑 core 测试；未跑 workspace 全量、parity、真实 API。
