# Plan 303 — MCP 工具的 readOnlyHint 要不要免审批

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 057d9140a8、4bc746c94f）。
> 状态：✅ 已实现（2026-12-04）。信任边界取 (c)：每服务器 `trust_readonly_hint`，默认关。

## 问题

MCP 服务器可以给工具标注 annotations：`readOnlyHint`、`destructiveHint`、`openWorldHint`、`title` 等。
kloop 列工具时只取 `description` 与 `inputSchema`（`mcp/src/lib.rs:452` 一带），annotations 全部丢弃，
审批卡上也看不到。

codex 这段时间的做法：审批元数据里带上工具名和 annotations；自动审批模式下 `readOnlyHint: true` 优先于
`destructiveHint`、`openWorldHint`，即只读工具不再询问；显式询问模式与严格审查模式仍然要问。

MCP 规范的立场：annotations 只是提示，来自不受信任的服务器时，客户端不应据此做安全决策。kloop 的 MCP 服务器
都是用户自己配置的，这正是"少问"（plan 283 的方向）与信任边界之间的取舍。

## 开工先问用户

- 信到什么程度（一次只问这一个）：
  - (a) 不信：维持现在的审批，只把 annotations 显示在审批卡上，帮用户判断；
  - (b) 用户配置的服务器，其 `readOnlyHint: true` 的工具免审批；
  - (c) 按服务器配置开关，默认关。

> 结论：(c)。配置键 `trust_readonly_hint`，默认 `false`。开关打开后，`readOnlyHint: true`
> 且未声明 `destructiveHint: true` 的工具才免问；标注冲突时按 destructive 保守处理。
> annotations 始终显示在审批卡上。

## 做法

1. 开工先核对现状：MCP 工具首次调用怎样审批，"总是允许"记成什么规则（plan 266 的 `Verdict` 路径）。
2. 解析 annotations 进工具定义的元数据（只收布尔值与短字符串，其余忽略）。
3. 审批卡显示只读、破坏性、开放世界的标记。
4. 按开工结论接入审批：免审批时仍经过 hooks 与权限门的其余检查，只是不弹询问；annotations 变化随工具目录 revision 生效。
5. DESIGN「MCP client」与「Permissions」两节同步。

## 验收

- 单测：annotations 解析（缺失、类型不对）；审批卡文本；按结论的审批行为（只读免问、破坏性照问、
  标注冲突时按结论处理）。
- core 权限与 MCP 局部用例。

## 复审修正

- stdio 接收 `tools/list_changed` 时推进通知版本。每次列目录前采样，目录、审批和执行只使用版本仍匹配的结果。
- 启动取得首份目录后若有待处理的变更，保留连接，交给已有刷新任务重试。目录刷新成功前不可用。
- 审批读取冻结的来源与版本。发现来源不可用或版本过期时直接结束调用，避免给已失效的调用保存授权。
