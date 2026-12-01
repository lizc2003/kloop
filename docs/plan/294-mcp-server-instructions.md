# Plan 294 — 把 MCP 服务器的 instructions 交给模型

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codewhale ac9ce1fe8）。
> 状态：✅ 已实现（2026-12-01）。行号是 2026-11-20 的读数。与 plan 293 都改 `mcp/src/lib.rs`，不要并行。
> 开工结论：选 (b)，说明跟着工具的可见性走；内联时附在该服务器第一个内联定义上（每服务器一次），延迟加载时随
> `tool_search` 解锁结果给出。

## 问题

MCP `initialize` 的结果可以带一个 `instructions` 字符串，这是规范里服务器写使用说明的地方（"这个服务器
的工具怎么配合用"）。kloop 读 `initialize` 结果时只取 capabilities（`mcp/src/lib.rs:75`
`McpServerCapabilities::from_initialize`），`instructions` 被丢弃。Claude Code 会把它交给模型；
codewhale 两个客户端原来也丢，9 月补上并做了清洗。

## 开工先问用户

- **放在哪**。kloop 的 MCP 工具超过阈值（默认共 30 个工具）就延迟加载，定义不发给模型，要经 `tool_search`
  解锁（DESIGN「MCP client」节 Deferred tools 一段）。两种放法：
  - (a) 上下文前缀里每个已连接服务器一段：始终可见，但服务器多时占地方，服务器重连、说明变化时会改动缓存前缀；
  - (b) 跟着该服务器的工具走：工具定义直接发送时附在一起；延迟加载时随 `tool_search` 解锁结果一起给出（推荐，
    与延迟加载的省 token 目标一致，不动缓存前缀）。

## 做法

1. 捕获：只收字符串（其他类型忽略并记 debug，握手照常成功）；去掉控制字符与双向覆盖字符（保留换行、制表）；
   trim；上限 4 KiB，按字符边界截断并加截断标记。
2. 当作不可信文本：放在标明来源的段落里（"MCP 服务器 X 自述的使用说明"），不进系统提示里有约束力的部分。
3. 与工具目录共用 revision：服务器重连后说明变了，按目录变化的现有路径更新，不另起一套。
4. DESIGN「MCP client」节补一段。

## 验收

- 单测：非字符串、控制字符、双向覆盖字符、超长截断。
- 按开工结论的放法写上下文快照用例：说明出现在预期位置；没有变化时连续两轮请求前缀字节不变。
- `kloop-mcp`、core 工具目录相关用例。

## 完成记录（2026-12-01）

- `McpServerCapabilities::from_initialize` 现在捕获 `instructions`：只收字符串（其他类型静默忽略；该 crate 没有
  日志设施，没有额外加 debug 输出），去掉控制字符和双向覆盖字符（保留换行、制表），trim，4 KiB 按字符边界截断并
  加 `…[instructions truncated]`。
- `ToolSource::instructions()` 暴露来源级段落。MCP source 负责加服务器名和 "untrusted" 标注；core 的目录分区把它
  只附在 source 的第一个内联定义上，`tool_search` 对延迟 source 的解锁结果附一次。段落不进入 system prompt。
- 用例：`kloop-mcp` 的 `instructions_*` / `initialize_captures_sanitized_instructions`；CLI
  `ready_source_labels_server_instructions_as_untrusted`；core `inline_source_instructions_*`、
  `deferred_search_returns_source_instructions_once_per_server`；agent 请求快照
  `inline_source_instructions_ride_tool_defs_and_are_stable`（连续两轮 tools/messages 前缀相等，system 不含说明）。
- 验证：`cargo test -p kloop-mcp --locked`；`cargo test -p kloop-core --lib source_instructions`；
  `cargo test -p kloop --bin kloop mcp::tools::tests::ready_source_labels_server_instructions_as_untrusted`；
  `cargo fmt --all -- --check`。未跑全量 `make check`。
