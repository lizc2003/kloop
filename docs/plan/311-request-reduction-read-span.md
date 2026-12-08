# Plan 311 — 请求瘦身按实际读到的行判断"已被取代"

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。读代码确认，未运行。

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
