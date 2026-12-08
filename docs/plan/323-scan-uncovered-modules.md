# Plan 323 — 补扫：2026-12-08 扫描没有逐行读到的模块（只读）

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）的覆盖缺口。**只读任务**：不改代码、不编译、不跑测试；产出是发现清单与新的 plan。

## 范围

2026-12-08 的扫描对下列模块只做了机械扫描（重复代码、只被测试调用的函数、字符串切片、生产代码里的 `unwrap`、async 里的同步 IO），
或只读了片段：

- **core**：`shell.rs` 与 `shell/`、`permissions/facts.rs` 与 `argv_roles.rs` 的主体、`sandbox/`、`tools/bash.rs` 与 `tools/bash/background.rs`、
  `tools/subagent.rs`、`tools/codemode.rs`、`tools/workflow.rs`、`tools/catalog.rs`、`tools/tool_search.rs`、`tools/run_store.rs`、
  `tools/notebook.rs`、`tools/search.rs`、`file_state.rs`、`text_edit/`、`execution_provenance.rs`、`agent_mailbox.rs`、`provider_route.rs`、
  `shell_programs.rs`、`skills.rs`、`git.rs`、`project.rs`、`rollout/sessions.rs`、`rollout/validate.rs`。
- **cli**：`main.rs`、`args.rs`、`provider_config.rs`、`user_config.rs`、`headless.rs`、`plain.rs`、`ui.rs`、`web.rs`、`mcp.rs`、
  `mcp/lifecycle.rs`、`mcp/tools.rs` 与 `mcp/resources.rs` 的主体。
- **tui**：`app.rs`、`render.rs` 主体、`composer.rs`、`session_picker.rs`、`menu.rs`、`choice.rs`。
- **server**：`thread_ui.rs`、`params.rs`、`dto.rs`。
- **process-spawn**：`process_tree/windows.rs` 的调试器子系统（只略读过）。

## 做法

- 按模块分批，一批大约 5–7 千行生产代码。测试只在怀疑某行为未覆盖时 grep。
- 找三类问题：错漏（含注释与实现不符）、可以合并的重复、明显的低效。
- 每条写位置、触发场景、建议与把握；推不出具体场景的降级为风险。
- 发现按领域整理成新 plan，在 HANDOFF 〇⁷ 的表里追加。
- 每个会话开工时先问用户这次扫哪一批。

## 附带：先测量再决定的优化

- TUI 流式输出时，每帧都把已稳定的前缀重新解析 markdown 并重做代码高亮（`tui/src/markdown.rs` 的 `assistant_stream`，
  `render.rs` 里 live cell 不进缓存）。先量长回答时的帧耗时，再决定要不要按 split 位置缓存。
