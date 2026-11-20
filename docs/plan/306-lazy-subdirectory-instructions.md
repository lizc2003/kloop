# Plan 306 — 子目录的 AGENTS.md 按需加载

> 2026-11-20 立。来源：功能缺口核对（HANDOFF「〇⁶」节）；接 plan 32 片 3 的挂账。
> 状态：待实现。行号是 2026-11-20 的读数。

## 问题

kloop 只加载从 git 根到 cwd 这一条链上的 `AGENTS.md`、`.kloop/rules/*.md`、`AGENTS.local.md`
（DESIGN「Project context」节；`cli/src/context.rs:92` `discover_instruction_files`、`:311` `project_dirs`）。
cwd 以下各子目录的说明永远不会加载：在 monorepo 根目录开会话，模型去改 `crates/tui/` 下的文件时，
`crates/tui/AGENTS.md` 里的局部约定它看不到。

本机就有项目这样组织：coda 有 2 个子目录 `AGENTS.md`，opencode 系的几个仓库各有 5–6 个。
Claude Code 的做法是：读到哪个子目录的文件，就把那里的说明附进上下文。

plan 32 当年把这一片挂账，原因是 kloop 的指令放在"每次请求刷新的合成 user 消息"里，懒加载要在工具执行时
动态往里加内容，会改动缓存前缀。plan 203 的文件补回给了一个更合适的做法：内容写进历史并持久化，
不放进每次请求的前缀。

## 开工先问用户（一次问一个）

1. 子目录里加载哪些（推荐与启动时相同的三层：`AGENTS.md`、`.kloop/rules/*.md`、`AGENTS.local.md`）。
2. 范围（推荐：git 根以内、不在启动链上的任何目录。cwd 是子目录时，兄弟目录也算）。
3. 预算（启动时总共 32 KiB；按需加载另设单次上限和会话总上限）。

## 做法

1. `read_file`、`edit_file`、`write_file`、`notebook_edit` 访问某个路径时，找出该文件所在目录到启动链之间、
   还没加载过的目录里的说明文件。
2. 把它们附在**这次工具结果的末尾**，标明来源目录，随历史持久化；不进系统提示，也不进每次请求的合成消息，
   缓存前缀因此不变。
3. "已加载"集合从历史里推导（扫描附加标记），不另存状态：压缩把附件折叠掉之后，下次访问自然会重新加载；
   resume 与 fork 也不需要额外处理。
4. 安全规则与启动加载完全一致，复用同一套读取代码：不跟随出界的符号链接、只读普通文件、有界读、`@import`
   规则相同（plan 246）；不受信任的工作区不加载（与启动时的行为一致，开工核对）。
5. DESIGN「Project context」节改写；`docs/capability-report.md` 第 10 节那一行销账。

## 验收

- 单测：读子目录文件时附上该目录的说明，且只附一次；启动链上已加载的不重复；压缩后再次访问会重新附上；
  出界符号链接与 FIFO 被拒；预算截断有标记；连续两轮请求的前缀字节不变。
- cli context、core 文件工具局部用例。
