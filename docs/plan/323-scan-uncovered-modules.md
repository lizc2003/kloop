# Plan 323 — 补扫：2026-12-08 扫描没有逐行读到的模块（只读）

> 2026-12-08 立；✅ 2026-12-17 完成（六批都已扫完；附带的流式测量移到 plan 331）。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）的覆盖缺口。**只读任务**：不改代码、不编译、不跑测试；产出是发现清单与新的 plan。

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

## 分批与进度（2026-12-16 定）

行数是生产代码（不含内联测试模块）的读数，全部约 3.9 万行。

| 批 | 范围 | 约 | 状态 |
|---|---|---|---|
| 1 | shell 解析与权限事实：`shell.rs`、`shell/`、`permissions/facts.rs`、`argv_roles.rs`、`shell_programs.rs` | 6.1k | ✅ 2026-12-16 → plan 325 |
| 2 | 执行与沙箱：`sandbox/`、`tools/bash.rs`、`bash/background.rs`、`execution_provenance.rs`、`process_tree/windows.rs` | 6.4k | ✅ 2026-12-16 → plan 326 |
| 3 | agent 类工具：`subagent`、`codemode`、`workflow`、`catalog`、`tool_search`、`run_store`、`agent_mailbox`、`provider_route` | 6.7k | ✅ 2026-12-17 → plan 327 |
| 4 | 文件、项目与会话：`notebook`、`search`、`file_state`、`text_edit/`、`skills`、`git`、`project`、`rollout/sessions`、`rollout/validate`，server 的 `thread_ui`、`params`、`dto` | 6.7k | ✅ 2026-12-17 → plan 328 |
| 5 | CLI：上面列出的 12 个文件 | 5.9k | ✅ 2026-12-17 → plan 329 |
| 6 | TUI：`app`、`render`、`composer`、`session_picker`、`menu`、`choice`（附带下面的流式测量） | 7.0k | ✅ 2026-12-17 → plan 330（测量移到 plan 331） |

第 1 批要点：严格分析把源码拼写当作 argv，导致 `find . \-delete` 被判为只读（上游 codex 已修同一处）；`sed -n 1p -e…`
与 `uniq IN OUT` 也被误判为只读；`>&FILE` 的写入不进写目标；zsh 的 `noglob`、`=cmd` 以及 `doas` 能漏过 deny 规则。
详见 plan 325。

第 2 批要点：macOS 沙箱把整个 `~/Library/Caches` 设为可写，而里面有沙箱外会执行的程序（Playwright 浏览器、bazelisk 下载的
bazel 等），沙箱内的写入可以变成沙箱外的执行；Windows 的 Bash/PowerShell 整棵树跑在 `DEBUG_PROCESS` 下，没设
`_NO_DEBUG_HEAP`，会开调试堆；拒绝分类会把路径里带 `socket` 的写入拒绝标成网络。详见 plan 326。

第 3 批要点：后台 workflow 沿用发起回合的 stop，父回合里一个无关的 No 会让它之后的子 agent 一起停掉；被 No 停掉的
普通子 agent 返回 Ok，被写进 journal 后在恢复时重放；Windows 的运行锁在崩溃后不释放。详见 plan 327。

第 4 批要点：glob 工具把模式按空白和逗号拆开，路径带空格就找不到；`edit_file` 的最近匹配在没有原样种子时（最常见的是
缩进不一致）按文件顺序花预算，文件后半段的近似匹配给不出提示；skill 的 `allowed-tools` 映射表有缺项；rewind 的 fork
在拿到租约前就出现在会话目录里。另外更正了 plan 327 里 `from_provider` 只被测试使用的说法。详见 plan 328。

第 5 批要点：CLI 的 `--fork` 不校验来源会话，还给副本盖上当前格式版本，旧格式的会话借此绕过版本门；恢复失败时
副本留在目录里，成了 `-c` 的首选。`app-server --mock` 的每个回合都只回「mock exhausted」；启动时只检查初始 provider 的
effort；两处代码注释写了闭源参考的坐标。另外更正了 plan 328 里 `fork_session` 只剩 rewind 一个生产调用方的说法。
详见 plan 329。

第 6 批要点：问答面板从来不显示选项的 preview（plan 214 删掉 Notes 阶段时，唯一的显示路径也没了）；「命令等回合结束再执行」
的提示在空闲时也出现；`@` 补全插入的中文、括号、空格路径，core 的提及注入只取到前半截，文件附不上；rewind 之后 footer 的
上下文占用不刷新。流式测量按用户的意见没做，读代码确认的部分记在 plan 330 第 3 节，测量本身移到 plan 331。详见 plan 330。

## 附带：先测量再决定的优化

- TUI 流式输出时，每帧都把已稳定的前缀重新解析 markdown 并重做代码高亮（`tui/src/markdown.rs` 的 `assistant_stream`，
  `render.rs` 里 live cell 不进缓存）。先量长回答时的帧耗时，再决定要不要按 split 位置缓存。
- 2026-12-17 第 6 批只读了代码，没有测量。回答停在未闭合的代码块里时，每帧要做两遍全文解析，这是最坏的情况，测量时先测它
  （见 plan 330 第 3 节）。
- 2026-12-17 移到 plan 331 单独立项：先测量，再决定要不要缓存。本 plan 随之收尾。
