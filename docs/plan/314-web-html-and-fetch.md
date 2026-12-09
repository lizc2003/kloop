# Plan 314 — web：HTML 转文本与截断注记 ✅

> 2026-12-08 立；2026-12-09 完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。第 1 条已读代码复核；第 2 条实现时复核成立。

## 问题

1. **html_to_text 吞正文**：`web/src/html.rs` 的 `html_to_text` 把任何 `<` 都当标签起点，跳标签时也不认引号。
   - 正文 `a < b and c > d` 会丢掉 `b and c`；
   - 属性值里的 `>`（`<a title="x>y">`）会提前结束标签。
   同模块的 `strip_comments` / `tag_end` 用的是正确的引号感知规则。
2. **截断时误报非法字节**（待复核）：`web/src/fetch.rs` 下载到 20 MiB 处按字节截断。截断点落在多字节字符中间时，
   声明了 charset 的页面在 `decode_body` 里多出一条"含非法字节"的注记，与截断注记自相矛盾。影响面只限超限页面。
3. **重复**：引号感知的 `tag_end` 与注释跳过，在 `html.rs`（按 str）和 `fetch.rs` 的 `html_meta_charset`（按 bytes）各一份。
4. **小问题**：`search.rs` 的截断标记写死 `50000`。`fetch.rs` 的截断标记刻意由常量派生，注释还说明了原因。

## 做法

1. 只有在 `<` 后紧跟字母、`/`、`!` 或 `?` 时才当标签起点，否则原样输出 `<`。标签结束改用引号感知的 `tag_end`。
2. 截断后把字节回退到完整字符边界再解码；或者在 `download_truncated` 时忽略末尾那个解码错误。
3. 保留一份基于 `&[u8]` 的 `tag_end` 与 `skip_comment`，`html.rs` 用 `as_bytes()` 调。分隔符都是 ASCII，下标可以直接切 str。
4. 标记改为 `format!` 引用 `limits::MAX_TEXT_CHARS`。

## 验收

- `html_to_text` 单测：正文里的 `<`、`a < b > c`、属性值含 `>`、注释、`<!DOCTYPE>`。
- `fetch` 单测：UTF-8 页面在多字节字符中间截断，只有截断注记。
- 现有 web 测试通过。

## 完成记录（2026-12-09）

1. `html_to_text` 改成按字节下标推进：`<` 后跟字母、`/`、`!`、`?` 才算标签起点，其余 `<`
   原样输出；标签尾用引号感知的 `tag_end`，属性值里的 `>` 不再提前结束标签。只有紧跟 `=`
   的引号才开启属性值：无引号的值和 `<?…?>` 里的撇号是正文，否则扫描会一路跑到文末。
   标签不闭合仍结束扫描（正文后面没有可保留的内容）。
2. 第 2 条经代码复核成立，只影响声明了可识别编码的页面：`decode_body` 增加
   `download_truncated`，截断时改用不宣告输入结束的解码器（`new_decoder` +
   `decode_to_string(..., last=false)`，容量取 `max_utf8_buffer_length`）：尾部不完整的
   字符留在解码器里被丢掉，不算错误，更早的畸形字节照旧计入并提示。
   解码器自己的 BOM 嗅探与 `Encoding::decode` 一致，所以声明 `windows-1252` 而正文带
   UTF-8 BOM 时，检查与最终解码用同一个编码。未声明编码的分支本来就不加"非法字节"注记，未改。
3. `tag_end`、`is_tag_start`、`skip_comment` 收进 `html.rs` 一份基于 `&[u8]` 的实现，
   `html_to_text`/`strip_comments` 用 `as_bytes()` 调，`fetch.rs` 的 `html_meta_charset`
   改用同一组函数；`fetch.rs` 里的 `tag_end` 与仅剩注释跳过使用的 `find_bytes` 删除。
4. `search.rs` 的截断标记改为 `format!` 引用 `limits::MAX_TEXT_CHARS`。

验证：`cargo test -p kloop-web --lib` 55 项通过、2 项 ignored；`--ignored` 单独跑 2 项
（原有 20 MiB ASCII 截断 + 新增切点落在 `中` 中间的 20 MiB 用例）通过；
`cargo clippy -p kloop-web --all-targets -- -D warnings`、`cargo fmt -p kloop-web --check`
通过。未跑 workspace 全量、parity、真实网络。
