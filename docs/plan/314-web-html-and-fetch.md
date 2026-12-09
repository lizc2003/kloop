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
   原样输出。标签扫描跟踪属性赋值与值的边界，带引号的值可以包含 `>`，无引号的值里即使
   出现 `='` 也会扫描到真正的标签尾。XHTML 处理指令单独找 `?>`，正文转换和编码预扫描共用。
   正文按原文顺序跳过注释、处理指令与 script/style，指令数据里的伪标签不会影响正文。
2. 第 2 条经代码复核成立，只影响声明了可识别编码的页面：`decode_body` 增加
   `download_truncated`，截断时以 `new_decoder` 和 `decode_to_utf8(..., last=false)`
   分批解码到固定 8 KiB 缓冲区，逐块追加正文。尾部不完整字符留在解码器里被丢掉，
   更早的畸形字节照旧计入并提示。
   解码器自己的 BOM 嗅探与 `Encoding::decode` 一致，所以声明 `windows-1252` 而正文带
   UTF-8 BOM 时，检查与最终解码用同一个编码。未声明编码的分支本来就不加"非法字节"注记，未改。
3. `tag_end`、`is_tag_start`、`skip_comment` 收进 `html.rs` 一份基于 `&[u8]` 的实现，
   `html_to_text` 用 `as_bytes()` 调，`fetch.rs` 的 `html_meta_charset`
   改用同一组函数；`fetch.rs` 里的 `tag_end` 与仅剩注释跳过使用的 `find_bytes` 删除。
4. `search.rs` 的截断标记改为 `format!` 引用 `limits::MAX_TEXT_CHARS`。

复审修正通过 `cargo test --locked -p kloop-web --lib -- --include-ignored` 共 58 项，含
两条 20 MiB UTF-8 截断用例、跨缓冲区保留错误注记、无引号属性和 XHTML 抓取回归。
`cargo clippy --locked -p kloop-web --all-targets -- -D warnings` 与 `cargo fmt -p kloop-web --check`
通过。未跑 workspace 全量、parity、真实网络或内存基准。
