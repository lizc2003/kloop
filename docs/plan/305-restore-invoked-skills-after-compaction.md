# Plan 305 — 压缩后补回调用过的 skill 正文

> 2026-11-20 立。来源：功能缺口核对（HANDOFF「〇⁶」节）。
> 状态：待实现；第 1 步先量，确认真有这个痛点再做。行号是 2026-11-20 的读数。

## 问题

立项时先确认了"压缩后重注入"的现状：

- **最近读过的文件**：已经会补回。plan 203 起，压缩时经真实的 `read_file` 重读折叠段里最近读过的文件，作为
  `RestoredFiles` 写进替换结果并持久化（`core/src/compact/restore.rs`，预算见 `compact.rs:619`）。
- **任务清单**：靠轮次边界的 `<system-reminder>` 重新出现（DESIGN「Root-owned session todo」节），压缩后不会丢。
- **调用过的 skill 正文：会丢。** inline skill（默认）的展开正文就是 `skill` 工具的结果（DESIGN「Skills」节），
  压缩时和其他工具结果一起被折叠，`restore` 只补文件。压缩后模型手上只剩摘要里的转述，比如审查清单这类
  需要逐条照做的 skill，压缩之后就不再完整。

Claude Code 压缩后会把调用过的 skill 重新附上。

## 开工先问用户

- 预算怎么分（推荐：skill 与文件共用现有的"剩余窗口 1/4"，skill 优先，每个 skill 另设单项上限）。

## 做法

1. **先量**：本机会话记录里，有多少次压缩发生在 skill 调用之后、且那次调用的结果被折叠了。只统计数字。
   量出来几乎没有，就在本文件写明结论并停下。
2. 补回的是**当时展开好的正文**，直接从被折叠的工具结果里取，**不重新展开**：重新展开会再跑一遍正文里的
   `` !`cmd` ``，有副作用，而且结果可能和当时不同。
3. 同一个 skill 只补最近一次调用；`context: fork` 的 skill 在子 agent 里跑，不补。
4. 与 `RestoredFiles` 同一个位置、同样持久化（例如新增 `Injected::RestoredSkills`，或并入同一条消息，开工定），
   resume 时重放相同字节。
5. DESIGN「Compaction」与「Skills」两节同步。

## 验收

- 单测：调用 skill 后压缩，替换结果里含该 skill 正文一次；正文里的 `!cmd` 没有被重新执行；预算与单项上限生效；
  尾部已经包含该 skill 结果时不重复补；resume 后请求字节不变。
- core 的 compact、skill 局部用例。
