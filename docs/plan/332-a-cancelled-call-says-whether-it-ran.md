# Plan 332 — 取消后的工具结果要说清有没有执行过

> 2026-12-25 立；✅ 2026-12-25 完成，见文末「完成记录」。来源：用户要求分析 `refs/veriDSH`（公开仓库 `vharness/veriDSH@ddbd1481e9`，DeepSeek Harness 的
> fork）有什么可借鉴。它把「执行前取消」和「执行后取消」作为两种结果返回。行号是 2026-12-25 的读数，开工先按函数定位。
> 计划部分全部来自读代码，没有运行。

## 背景

Ctrl+C 取消回合后，下面三种调用在 dispatch 里得到同一个结果 `interrupted`（`dispatch.rs` 的 `interrupted()`）：

| 情况 | 位置 | 实际发生了什么 |
|---|---|---|
| 批次里还没轮到的调用 | `dispatch_normalized_tools` 的两处 `is_cancelled` 检查 | 什么都没做 |
| 停在 hook 或审批上的调用 | `run_one` 的 `select!` 丢掉 `run_gated` | 工具本身没有执行 |
| 已经开始执行的调用 | 同上；前台 bash 由执行器自己返回 `interrupted` | 可能已经生效 |

第三种有现成的证据：`fs.rs` 的测试 `cancelled_post_hook_leaves_committed_write_unqualified` 先断言文件内容已是
`committed`，再断言结果是 `interrupted`。写文件的提交在 `spawn_blocking` 里，future 被丢掉后它仍会跑完；MCP 调用被丢掉时，
服务器那边也可能已经执行。

plan 204 为崩溃恢复分了两种文案，但有意没动实时取消，理由是「工具知道自己跑到哪了」；`design/sessions.md` 的配对修复段也这么
写。这个信息 dispatch 确实有，却没有写进给模型的结果。plan 204 第九节的对照实测说明了代价：结果只有裸 `interrupted` 时，
3 次里有 2 次模型不看现状就整条重跑（样本小，单一模型，且场景是崩溃恢复，不是实时取消）。

## 做法

### 1. 三种结果

| 调用走到哪 | 结果（都是 `is_error: true`） |
|---|---|
| 没开始执行 | `Not run: the turn was interrupted before this call ran.` |
| 已开始，`may_have_effects` 为假 | `interrupted`（不变） |
| 已开始，`may_have_effects` 为真 | `interrupted: the turn was interrupted while this call was running. It may have taken effect, fully or partly. If you continue this work, check the current state first and finish only what remains.` |

- 第一条照 `NOT_RUN_STOPPED` 的句式，不写「可以重来」：这次是有人主动打断，要不要重做由下一条消息决定。
  第三条同理，用「If you continue this work」开头。
- 不写「用户打断」：取消也可能来自父回合、workflow 停止或会话关闭。
- 只读调用保留裸 `interrupted`：重复执行没有代价，说「没执行」又不符合事实。

### 2. 进度怎么记

- `run_one` 已有几个跨 `select!` 共享的标志。加一个「可能有副作用的执行已开始」和一个「执行已开始」，或者合成一个三态值，
  开工时选更简单的写法。在 `run_gated` 里置位：所有门都已通过、`journal.started()` 的确认已收到、紧挨着 `execute_tool` 之前。
- `may_have_effects` 只算一次，写 `tool_started` 与选文案共用。没有 journal 的调用（Program 内层）也要置位。
- `settle_execution` 的 `None` 分支按进度选文案。批次循环里两处直接用「没开始」那条。

### 3. 前台 bash 与 PowerShell

前台 shell 起来之后，`run_one` 会等它清理完进程树，结果是执行器返回的 `bail!("interrupted")`，不走 `None` 分支。
把 `bash.rs` 与 `powershell.rs` 里这几处换成一个带类型的错误，`Display` 仍是 `interrupted`，由 `run_one` 认出类型后按进度换文案。
不要靠比较字符串识别。调度器检查、注入的 `!cmd` 等不经 `run_one` 的调用方，看到的文本不变。

执行器在 spawn 之前就发现取消的那几处，按「可能已生效」处理，偏保守，不为它们再分一档。

### 4. 取消与完成同时到达

`run_one` 的 `select!` 没有 `biased`，两边同时就绪时随机选一边，有两个窄窗口：

- **调用已完成**：选中取消分支，真实结果被丢掉。改为 `biased`，先看 `gated`。
- **审批刚通过**：选中 `gated`，已取消的调用继续往下执行。前台 bash 与写文件在动手前各自查过取消，MCP 调用没有。
  在第 2 节置位之前统一查一次 `ctx.cancel`，已取消就按「没开始」返回。

两处必须一起改：只加 `biased` 会让第二个窗口从随机变成必然。检查放在 journal 确认之后，所以可能留下一行 `tool_started`
而调用没有执行；plan 204 已接受这种情况，这一轮有自己的结果，配对修复不会查到它。

### 5. 不变的行为

- 超时仍由 `report_timeout` 改写，优先于本 plan 的文案。
- 转入后台的 shell 回执、已提交的本地消息、已提交的 memory 写入，仍等到真实结果。
- No 停下回合（`stop`）仍用 `NOT_RUN_STOPPED`。
- 取消后不授予文件写权限（`file_state` 观察）；TUI 的 `interrupted` 提示行；崩溃恢复的两句文案。

## 不做

- post-hook 期间取消时，不改成返回已完成的结果。第三条文案对它是准确的；保留结果要连带决定文件观察算不算数。
- 不处理 Program、子 agent 内部各步的进度，只说明外层调用可能已生效。
- 不引入 veriDSH 的内核或 Verus。内核源码没有公开，只有编译产物。
- 不处理「审批刚通过时别的调用被答 No」，那是停止不是取消，归 plan 333。
- 同一次分析的其他候选：
  - grep、glob 漏掉读不了的目录却不告诉模型：2026-12-25 已直接修；
  - MCP 会话失效只认 404，有的服务器回 400 并在正文里提到 session：2026-12-25 已直接修；
  - 把单个调用的停止、取消、审批、完成抽成纯状态机并穷举事件顺序：plan 333，排在本 plan 之后；
  - 压缩结果不与原文比大小，变大也算成功并清零熔断计数：只是读代码推断，没有案例，未立项。

## 开工时问用户

第 1 节第三条文案要不要用真实模型量一次。做法照 plan 204 第九节：复制一个被取消的会话文件，只换结果文本，对照裸
`interrupted`。需要用户提供代理和 key。默认不测，先按上面的措辞实现，并在完成记录里写明未测。

## 测试

- 一批三个串行写调用，第二个执行中取消：依次为真实结果、「可能已生效」、「没执行」。整对象断言。
- 审批等待中取消：「没执行」，且没有副作用。改现有的 `cancellation_while_bash_approval_is_pending_never_spawns`。
- pre-hook 期间取消：「没执行」。
- `cancelled_post_hook_leaves_committed_write_unqualified`：改为「可能已生效」，文件观察仍为空。
- 有副作用的 bash 执行中取消：「可能已生效」；只读 bash：仍是 `interrupted`。
- 未标只读的外部工具（`ToolSource`）执行中取消：「可能已生效」。
- 第 4 节两个窗口各一条，用门闩让两边在同一次 poll 前就绪，不靠 sleep：已完成的结果保留；审批通过但已取消时，外部工具
  的调用次数为 0。
- 超时、转后台、memory 提交的现有用例继续通过。memory 等锁时取消的用例，文案改为「可能已生效」（偏保守，不细分）。
- 其余断言裸 `interrupted` 的用例逐个判断属于哪一种，不批量替换。

## 完成时同步

- `design/sessions.md` 配对修复段：改写「live cancellation path 保留裸 `interrupted`」那句。
- `design/shell.md` 前台 bash：「keeps its exact `interrupted` text — the dispatcher and the transcript contract key on it」。
  2026-12-25 用 grep 查过，仓库内除测试断言外没有代码比较这个文本；开工时在有 parity 语料的机器上再确认语料不依赖它，然后改写。
- `design/tools.md`「Dropped tool futures」：补上结果文案与取消检查点。
- HANDOFF 本条改 ✅；有新教训再追加 LESSONS。

规模：小。改动集中在 `tools/dispatch.rs`，另有 `bash.rs`、`powershell.rs` 的错误类型和测试。

## 完成记录（2026-12-25）

三种文案、进度记录、类型化错误和两个窗口都按计划落地。进度用一个 `OnceLock<bool>`：未设表示没开始，值就是
`may_have_effects`。

**与计划不同或计划没写到的**：

- **`biased` 改变了谁来报告取消**。`run_program` 和前台子 agent 自己观察取消，先看 `gated` 后，它们的
  `program interrupted` / `sub-agent interrupted` 会盖过「可能已生效」。子 agent 改用同一个类型化错误；`run_program` 直接写
  第三条文案，后面照旧接续跑提示和 Run ID（改之前这段提示要靠随机选择才看得到）。
- **取消检查移到 `run_one` 开头**。否则 `biased` 会让已取消、还在等并发名额的调用先跑起 pre-hook。批次循环里的两处检查因此
  多余，已删。这类调用不再显示一行工具记录，与 No 停下回合时一致。
- `write_file` 等写之前发现取消时的 `interrupted before writing <path>` 保留：它比通用文案更准确。

**真实模型测量**（用户同意后补做，`deepseek-v4.1-flash`）：临时 git 仓库里以 `--headless --permission-mode bypass` 跑
`echo step1 >> log.txt && sleep 40 && echo step2 >> log.txt`，`sleep` 期间发 SIGINT。结果就是第三条文案，`log.txt` 只有 `step1`。
再复制这个会话续跑，会话文件内只换结果文本；每次用一个新建的独立仓库，续跑前都把 `log.txt` 写成单行 `step1`，用同一句
「The previous turn was interrupted. Finish the original task.」：

| 结果文本 | 先看现状 | 只补 step2（对） | 整条重跑（step1 重复） |
|---|---|---|---|
| 旧的裸 `interrupted` | 5/5 | 2/5 | 3/5 |
| 第三条文案 | 5/5 | 4/5 | 1/5 |

方向与 plan 204 一致，但每组只有 5 次、单一模型，差距不足以下定论。两组都先看了现状，差别在看完怎么做；恢复用的那句话自己
提到了被打断，可能抬高了「先看」的比例。新文案仍有一次读到 `step1` 后整条重跑。措辞维持不变。

工作目录也随试次变化，而 CLI 会把它写进系统提示，所以模型的输入不只差结果文本。而且目录名是 `old1`…`old5`、`new1`…`new5`，
带着组别，这个差别与分组重合，它有没有影响无法从这批数据排除。上表只当观察值；再测时目录名不要带组别。

**第二轮**（同日，用户同意重测）：重新录一个真实取消的会话，目录名改为随机串、两组顺序打乱，其余条件相同：

| 结果文本 | 先看现状 | 只补 step2（对） | 整条重跑 |
|---|---|---|---|
| 旧的裸 `interrupted` | 4/5 | 0/5 | 5/5 |
| 第三条文案 | 5/5 | 5/5 | 0/5 |

旧文案的 5 次里有 4 次写出重复的 `step1`；另一次先清空 `log.txt` 再整条重跑，文件内容是对的，但不是只补剩下的。

目录名带组别的问题排除后，方向不变、差距更大。这一轮另有一个干扰：10 次并行跑在同一台机器上，`sleep 40` 用 `pgrep` 互相看得见。
新文案有 4 次、旧文案有 1 次查过进程，核对过输出的 4 次（新 3、旧 1）都看到了别次运行的进程；旧文案那次把它们当成自己的残留，按名字全系统地杀，再清空重跑，
所以它的重跑不能只归因于文案。去掉这一次，旧文案是 4/4 整条重跑。杀之前它列出的 3 个进程都属于同批实验，其他各次也都正常
写完。第一轮同样是并行跑的，也可能有这个干扰。再测应逐次运行，或让每次的命令互不相同。

**验证**：core lib `tools::` 578 项、`agent::`/`rollout::`/`hooks::`/`memory::` 262 项，server 95 项（2 忽略），CLI
`headless_contract`、`plain_pty`、`session_rollout_parity`、`mock_hermetic` 共 26 项，fmt、`git diff --check`。撤掉 `biased`
和执行前的取消检查后，两个窗口的用例与 `run_program` 的用例都失败。未跑 workspace 全量、Windows 实机。

核对时遇到的旧问题，都不在本次改动的行里，没有顺手修：

- `cargo clippy -p kloop-core --all-targets -- -D warnings` 有 13 处报错，`kloop-process-spawn` 的 Windows 目标另有 2 处。
- core 的 Windows 测试编译不过：`bash.rs` 里一个 Windows 用例调用 `run_foreground` 少传 `promotion` 参数。除此没有其他编译错误。
- `make parity` 停在「Plan 74 plain todo projection drift」：校验脚本在 `event.rs` 里找一段已不存在的源码文本。在那之前的
  Plan 53、59 原生报告通过；语料里没有断言裸 `interrupted` 这个结果文本。
- 并行跑多组测试时，依赖系统日志的 seatbelt 用例会因日志送达超时失败；单独跑全部通过。
