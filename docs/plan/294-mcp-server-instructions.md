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
- `ToolSource::instructions()` 暴露来源级段落。MCP source 负责加服务器名和 "untrusted" 标注；core 在 `build_tools`
  里等 allowlist 过滤之后，把它只附在该 source 第一个仍然保留的内联定义上，`tool_search` 对延迟 source 的解锁结果
  附一次。段落不进入 system prompt，也不进入 `run_program` 的 TypeScript 摘要。
- 复查修正（2026-12-01）：内联挂载移到请求边界，修掉 allowlist 排除首个工具时整段说明丢失；`definition_state` 在
  同一把锁里返回 `instructions`，`tool_search` 不再二次读取，并检测同一次搜索里的版本混用；可信 notes 与不可信
  段落分开渲染；说明块纳入 `OFFLOAD_CAP_CHARS` 预算，空间不足时截断说明而不是让整段结果落盘；补了真正落在多字节
  字符中间的回退用例。
- 复查修正 2（2026-12-01）：同一次发现里混版本时，不再发布该 source 的任何匹配、也不写解锁凭据，逐工具走
  search-again 诊断；program manifest、路由校验和默认 `call_at_version` 走无说明的 `definition_state_without_instructions`，
  避免逐工具格式化；结果本身已超 per-result 上限时保留完整说明，因为落盘文件应包含它；截断块补回 footer 并保证正文
  非空；轮次总预算仍可能 spill 接近上限的结果，这是既有 history 策略，已记入 DESIGN。
- 复查修正 3（2026-12-01）：预算判断改用未加分隔符的 base 和严格 `> cap`，修掉 31,998–32,000 字符时
  误判“已落盘”并追加说明；base 已超限时把带来源标签的说明插在响应头之后，让落盘预览的头部保留服务器名和
  untrusted 标签、尾部保留 schema 尾部；也处理了搜索中途来源变为不可用的情形。
- 复查修正 4（2026-12-01）：发布前按成功匹配的实际来源复核目录与就绪版本，覆盖后续工具已被移除和不可用诊断
  命中另一个重叠前缀两种情形。受影响的来源提示重搜，其他来源照常发布。两条新增回归在修复前均失败，
  修复后 `cargo test --locked -p kloop-core --lib tools::tool_search::tests` 通过 48 项，
  `cargo fmt -p kloop-core -- --check` 通过。
- 复查修正 5（2026-12-02）：MCP 在同一份状态里区分已知工具与名称前缀匹配，路由优先报告已知工具所在
  服务器的不可用原因。明确动态来源改变就绪状态时同步推进目录快照里的就绪版本。重叠前缀用例修复前报错
  服务器，修复后 core 的 `tool_search` 48 项及 CLI 的 `mcp` 32 项通过。
- 用例：`kloop-mcp` 的 `instructions_*` / `initialize_captures_sanitized_instructions`；CLI
  `ready_source_labels_server_instructions_as_untrusted`；core `inline_source_instructions_*`、
  `allowlisted_source_instructions_follow_the_surviving_tool`、
  `deferred_search_returns_source_instructions_once_per_server`、`search_uses_instructions_from_the_definition_snapshot`、
  `untrusted_instructions_render_after_trusted_notes_with_a_boundary`、
  `instructions_are_truncated_before_the_search_result_exceeds_the_offload_cap`、
  `an_already_oversized_result_keeps_full_instructions_in_the_offload_file`、
  `results_that_still_fit_do_not_take_instructions_and_spill`、
  `mixed_source_versions_publish_no_tools_and_record_no_receipts`、
  `a_source_that_goes_unavailable_invalidates_earlier_matches`、
  `a_source_refresh_removing_a_match_invalidates_earlier_matches`、
  `a_source_with_an_overlapping_prefix_invalidates_earlier_matches`；agent 请求快照
  `inline_source_instructions_ride_tool_defs_and_are_stable`（连续两轮 tools/messages 前缀相等，system 不含说明）。
- 验证：`cargo test -p kloop-mcp --locked`；`cargo test -p kloop-core --lib instructions`；
  `cargo test -p kloop-core --lib tools::tool_search::tests`；`cargo test -p kloop-core --lib deferred_tools_shrink`；
  `cargo test -p kloop --bin kloop mcp::tools::tests::ready_source_labels_server_instructions_as_untrusted`；
  `cargo fmt --all -- --check`。未跑全量 `make check`。
