# Plan 302 — Responses 丢弃回放的 reasoning 时留下诊断

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 64b8d019c8，pi 03de604b8）。
> 状态：待实现。只影响 OpenAI Responses 轨。行号是 2026-11-20 的读数。

## 问题

OpenAI Responses API（GPT-6.2 起）在两类情况下会丢弃请求里回放的 reasoning，并在响应对象的
`input_transformations` 里说明：

- 回放的 reasoning 前面的输入被改过（`prefix_mismatch`）；
- reasoning 来自别的组织、终端用户或模型。

条目形如 `{type: "reasoning", action: "removed", reason: …}`。kloop 以 `Value` 解析 `response.completed`
（`provider/src/responses.rs:796`），这个字段被静默忽略，不报错也不留记录。

而 kloop 的请求级裁剪恰好会改写前面的输入，reasoning 被丢弃、推理连续性与缓存受损却看不出来。

codex 把它记成指标，pi 记成诊断并在 transcript 里提示。pi 排除了 `turn_boundary` 原因：较早的模型对之前的每一轮
都会报这个原因，没有信息量。

## 开工先问用户

- 呈现到哪里（推荐只记入用量或诊断记录，不打扰对话）；或者也在 transcript 里给一条提示，像 Anthropic thinking
  被丢弃时那样。

## 做法

1. 解析 `response.completed`、`response.incomplete` 里的 `input_transformations`，按原因统计 reasoning 被移除的条数，
   排除 `turn_boundary`。字段缺失或形状不对一律忽略：诊断字段绝不能让一个有效响应失败。
2. 按开工结论记录。如果记入 provider usage ledger（plan 81），要核对 ledger 的格式能否加字段（不考虑兼容旧格式）。
3. DESIGN 里 Responses reasoning 连续性那一段补一句。

## 验收

- 单测：各种 reason 的计数；`turn_boundary` 被排除；字段缺失与形状不对时照常完成。
- mock SSE 端到端：带 `input_transformations` 的 completed 事件产生预期的诊断记录。
