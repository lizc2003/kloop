# Plan 302 — Responses 丢弃回放的 reasoning 时留下诊断

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 64b8d019c8，pi 03de604b8）。
> 状态：✅ 已实现（2026-12-04）。只影响 OpenAI Responses 轨。问题一节的行号是立项时的读数。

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

## 呈现位置

采用推荐项，仅在会话 JSONL 写入 `responses_reasoning_removals` 诊断。每条包含实际 provider、模型、路由版本、
请求用途和按原因计数。摘要请求写在发起请求的会话，回退分支的摘要同样如此。

## 做法

1. 解析 `response.completed`、`response.incomplete` 里的 `input_transformations`，按原因统计 reasoning 被移除的条数，
   排除 `turn_boundary`。字段缺失或形状不对一律忽略：诊断字段绝不能让一个有效响应失败。
2. 只在有计数时落盘。已知原因保留原名，未知字符串计入 `other`。格式错误的条目跳过，条目 ID 丢弃。
   记录随经过验证的终态交付，响应缺少用量时照样有诊断。
3. DESIGN 里 Responses reasoning 连续性那一段补一句。

## 验收

- 单测：各种 reason 的计数；`turn_boundary` 被排除；字段缺失与形状不对时照常完成。
- mock SSE 端到端：带 `input_transformations` 的 completed 事件产生预期的诊断记录。
- 已验证 provider 单测和三轨 mock SSE（198 项）、core 采样／压缩／会话记录相关回归（309 项）、格式和差异检查。
  端到端覆盖无用量时落盘、incomplete 压缩、会话读取及 fork。未运行真实 API、parity 或 `make check`。
