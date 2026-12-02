# Plan 296 — 中文后面的 @ 也算文件提及

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codewhale 0f00f50a6）。
> 状态：✅ 已完成（2026-12-02）。行号是 2026-11-20 的读数。与 plan 295、297 都改 TUI，不要并行。

## 问题

1. **TUI 补全**：`tui/src/menu.rs:64` `detect_trigger` 以空白为界取光标前的词，词以 `@` 开头才弹文件补全。
   中文、日文词间不加空格，`请看@src/ma` 取到的词是 `请看@src/ma`，按 Tab 没反应。
2. **skill/命令正文注入**：`core/src/tools/inject.rs:402` `find_mentions` 要求 `@` 前是 ASCII 空白，
   中文正文里的 `@file` 不会被注入。

两处要排除的是同一种情形：`a@b.com` 这类邮箱。

## 开工先问用户

无。

## 做法

1. 定一条共用规则：`@` 在开头，或者前一个字符**不是**邮箱本地部分会用到的字符（ASCII 字母数字及 `.` `_` `-` `+`），
   就算提及的开始。中文、日文、全角标点、括号、引号都在其内。
2. 把规则放在一个两边都能调用的位置（开工核对 tui 对 core 的依赖方向），`detect_trigger` 与 `find_mentions`
   共用；替换范围仍只覆盖从 `@` 开始的那一段，不吞掉前面的中文。
3. DESIGN 里 `@` 补全和 skill 注入两处的说明同步。

## 验收

- 单测：`请看@src/main.rs`、`（@a.rs）`、`「@a.rs」` 算提及；`a@b.com`、`x_y@host` 不算；`中文@` 后输入时弹出补全，
  选中后只替换 `@…` 一段。
- `find_mentions` 原有用例不变。

## 完成（2026-12-02）

- 共用规则放在 `kloop_core::mention::starts_mention`：`@` 在文本开头，或前一个字符不在邮箱本地部分
  字符集（ASCII 字母数字及 `.` `_` `-` `+`）内，就算提及开始。两边都调用它，范围仍从 `@` 起算。
- `menu::detect_trigger` 先在光标前的非空白词里找最后一个 `@`，规则成立才弹文件补全；`a@b.com`、
  `x_y@host` 不再触发。补全替换的范围从 `@` 开始，前面的中文原样保留。
- `find_mentions` 用同一规则替代原来的“ASCII 空白”判断；`请看@src/main.rs`、`（@a.rs）`、
  `「@a.rs」` 都能注入，路径字符扫描仍只取 `a.rs` 这一段。

验证：`cargo test -p kloop-core --lib mention::tests` 与 `tools::inject::tests::find_mentions` 通过；
`cargo test -p kloop-tui --lib menu::tests`（9 项）与 `at_token`（3 项）通过；
`cargo clippy -p kloop-tui --lib --tests -- -D warnings`、`cargo clippy -p kloop-core --lib -- -D warnings`
与 `cargo fmt --all -- --check` 通过（`kloop-core --lib --tests` 的 clippy 在无关的
`tools/tool_search.rs` 测试里另有 3 个既有告警）。未跑 `make check`、parity、真实 API。
