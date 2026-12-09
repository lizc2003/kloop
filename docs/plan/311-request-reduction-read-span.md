# Plan 311 — 请求瘦身按实际读到的行判断"已被取代" ✅

> 2026-12-08 立；已实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。读代码确认，未运行。

## 问题

`core/src/request_reduction.rs` 的 `ReadSpan::of` 从 `read_file` 的**输入参数**推断读了哪几行，规则与 `read_file` 自己的
参数解析（`tools/args.rs` 的 `integer_arg`）不一致：

- `read_file` 接受字符串 `"200"` 和浮点 `200.0`；`ReadSpan` 只认 `as_u64`，认不出时 offset 退回 1、limit 退回 None，
  等于"从第 1 行读到结尾"。
- `read_file` 把 `limit: 0` 当整文件；`ReadSpan` 当 0 行。`describe` 会写成 `lines N-N`。
- `covers` 里 `self.offset + limit` 是裸加法，`integer_arg` 允许到 `usize::MAX`。debug 构建（测试、本地开发）会溢出 panic，
  release 回绕后判断错误。

场景：先 `read_file {path: a, limit: 4000}`（超过 3000 字符），后 `read_file {path: a, offset: "1900", limit: "50"}` 成功。
后一次被当成整文件读取，`covers` 返回 true。缓存冷时，前一次结果被换成"superseded by a later read_file of the same
lines"的桩，而实际上只重读了 50 行。

`compact/restore.rs` 有一个同名的 `ReadSpan`，它用 `displayed_range` 从输出里的行号推出实际读到的范围，没有这个问题。

## 做法

1. 把 `displayed_range` 从 `compact/restore.rs` 移到两处都能用的位置（例如 `tools/fs.rs` 旁的读输出 helper），
   `request_reduction` 改为按前后两次读取的实际输出行号判断覆盖关系。
2. 桩文案里的 `range` 也用实际范围描述。
3. 范围运算全部用 `saturating_add`，或直接用 `Range<usize>`。

## 开工时定

- 方案 1 依赖读输出的行号格式。若开工时发现某些读输出不带行号（图片、空文件、offset 超长的提示），按"无法判定 → 不替换"处理。
  备选方案是让 `ReadSpan` 复用 `integer_arg` 的解析规则；它只修参数分歧，修不了截断造成的偏差，所以不推荐。

## 验收

- `request_reduction` 单测覆盖以下情况：
  - 字符串、浮点形式的 offset/limit，后一次只重读局部，前一次不被替换；
  - `limit: 0`；
  - 极大 limit 不 panic；
  - 真正覆盖同一范围的重读仍被替换。
- `compact/restore` 现有测试不变。

## 完成记录

- `displayed_range` 移到 `tools/fs.rs`（紧邻 `numbered_text_page`，即它解析的输出格式），
  经 `tools::displayed_range` 共用于 `compact/restore` 与 `request_reduction`。
- `request_reduction::ReadSpan` 改为 `{ path, range: Option<Range<usize>> }`，范围取自两个结果各自的
  行号；`covers` 用 `Range` 比较，`describe` 用 `saturating_add`。`Calls` 在索引时给每条成功的
  `read_file` 结果算一次行段，比较时直接查表，不再逐对重扫正文。
- 编辑过期只看路径：无行号的结果（notebook 的 cell、未读完整的超长行等）照样会在后续
  `edit_file`/`write_file`/`notebook_edit` 后成桩，只是桩里省略行段；读取之间的覆盖判定要求两边
  都有行段。
- 测试：`a_read_made_stale_by_a_later_edit_...` 与重读判定用例改用带行号的真实输出；`history`
  中验证子目录说明随桩保留的用例同步改成带行号输出。新增字符串/浮点参数、`limit: 0`、
  `u64::MAX` limit、无行号后续读取、无行号读取被编辑、notebook 读取被编辑六个用例。
  验证：`cargo test -p kloop-core --lib request_reduction`（28 项）、
  `cargo test -p kloop-core --lib compact::restore`（16 项）、`cargo test -p kloop-core --lib history::`
  （40 项）、`cargo clippy -p kloop-core --lib --all-features`（仅既有告警）、`cargo fmt --all`；
  未跑全量测试。

## 复审修订（2026-12-08）

- **行段按需解析是 O(n²) 次正文扫描 → 索引时算一次。** `Calls::index` 为每条成功的 `read_file`
  结果记录 `displayed_range`，`read_invalidated_by` 只查表；一段 200 条大读取的历史不再在一次
  冷请求里重扫近两万次正文。
- **无行号不能阻断编辑过期判定。** 初版让 `ReadSpan::of` 在 `displayed_range` 为 `None` 时返回
  `None`，导致 notebook（cell 渲染）和未读完整的超长行在后续编辑后也不再成桩。改为行段可选：
  编辑过期只比路径，覆盖判定才要求两边都有行段；桩里没有行段时省略该段文案。

## worktree 边界（2026-12-09）

用户同意做小改。请求瘦身按历史里 `enter_worktree` 和 `exit_worktree` 的调用顺序分段，包括
`call_tool` 包装的调用。同一批工具调用也能跨段。跨段比较时，只要一边是相对路径就保留读取原文。
两个绝对路径仍可比较。同段的相对路径仍按请求时的 cwd 归一化。失败或中断的调用也划界，因为退出可能
已切回原工作区，请求瘦身则可能只看到错误结果。会话格式沿用现有的工具调用记录，已冻结的桩照常重放。

修复前复现了跨界误裁。修复后 `cargo test --locked -p kloop-core --lib request_reduction`（30 项）、
`cargo test --locked -p kloop-core --lib history::`（40 项）和 `cargo fmt -p kloop-core --check` 通过。
