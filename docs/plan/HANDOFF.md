# HANDOFF — 当前状态与会话交接

**本文件只放开工要看的入口**（2026-12-08 起；之前的完整版按原文拆进下面三个文件，没有删改）：

- 最近完成的几项、仍有未完成项的批次表（〇⁷、〇⁶）、已拍板的架构决定，都在本文件。
- `docs/plan/LESSONS.md`：实现教训，编号不变，旧文档里的「教训 N」都指这里；**新教训追加到它的末尾**。
- `docs/plan/CAPABILITIES.md`：结构、能力清单、测试与运行说明（写入时的读数，行为以 `rust/DESIGN.md` 为准）。
- `docs/plan/archive/HANDOFF-history.md`：更早的进度记录、已收尾的批次表（〇⁵ 及更早）、各 plan 的完成记录。
- 已收尾批次里还挂着的：plan 213（〇‴，四件小事，开工先问第 1 件）、plan 152（〇之二，建议挂着）、plan 208（已搁置）。

**验证约定更新（2026-11-06 用户定）**：`make check` 耗时过长，尽量不跑，已取消每次
提交必须全绿的规定。不改代码时不编译、不跑测试；代码修改优先最小必要的局部验证，
完整检查只在明确要求或有具体覆盖缺口时执行，详见根 `AGENTS.md`。历史条目中的全量
验证记录保留为当时事实，不代表当前提交要求。配置文件注释使用英文。教训 351。

## 最近完成

**Plan 309 ✅：TUI 运行中输入先进入待发区（2026-12-07）**。core 把 steer 记进历史后按队列顺序逐条发
`Event::SteerDelivered { text }`。Server 与 `as_note` 不投影。
TUI 用 `App::pending_steers` 保存运行中提交的文字，收到送达事件才推入 `Cell::User`，所以实时顺序、
模型看到的顺序和恢复会话的回放一致。待发区在 todo 之后、输入框上方，标题
`Queued — sent when the current step finishes`，输入框为空且运行中时追加 Esc 提示；每条最多 3 行
加 `…`，整区最多 8 行，其余合并为 `+N more`，有面板或选择器时让位，行数计入
`LiveChromeLayout::reserved_rows`。切换会话时取走剩余队列，`/clear` 与 rewind 重建 transcript
后追加 System 行说明未发送；rewind 摘要期间 `submit_draft` 直接返回，输入留在输入框，不会新增
队列。复审修正：本轮顶部的 steering drain 移到预测性压缩之后，收尾 guard 只判断、不 drain，
压缩期间按 Esc 时 steer 仍留在 inbox，交给空闲投递轮次，而不是写进没有请求看过的历史；压缩返回后
再检查一次取消，覆盖文件恢复尾部被缩短但仍返回 Applied 的路径。预测性检查加上待发队列的估算
（长文本、图片、offload 预览），避免漏掉本应触发的压缩。被中断且仍留下 inbox 的 turn 会重新
发出活动信号，server 的空闲投递轮次不会搁浅。
Esc 竞态修正后，TUI 在收到首个模型输出或正常终态时才提交暂存的 steer。首个输出前取消会把
这些 steer 连同图片退回队首，排在采样期间新到的 steer 之前。后台结果和定时提示在 drain 时落盘，
同批里放在 steer 前面。这样会话关闭时也能从 rollout 恢复已经取出的后台条目。两组各自按 FIFO 排列。
验证：`cargo test -p kloop-core --lib` 1559 项、`cargo test -p kloop-tui --lib` 409 项、
`cargo test -p kloop-server --lib` 29 项、`cargo fmt --all`；`cargo check` 三个 crate 通过；
本机 PTY 验收使用本地模型与 MCP 夹具。长工具期间连续排队两条，工具返回后按顺序投递，
恢复顺序一致。工具挂起时按 Esc，两条自动投递，第二条的 PNG 字节一致。`/compact` 期间排队
的消息在压缩结束后自动投递一次。未跑 `make check`、parity、真实 API。
Esc 竞态修正后重跑上述 PTY 场景，并在首个带 steer 的请求等待响应时打断，确认两条连同图片
自动补发。Core 的 steer、轮次中断、溢出与 offload 定向测试通过。
混合批次修正补测普通轮次和空闲投递轮次。定时提示和 offload 结果在请求前落盘，
两条路径的中断后补发和回放均通过定向测试。

**Plan 307 ✅：项目级跨会话记忆（2026-12-07，含 2026-12-08 复审修订）**。用户定形态 A（模型显式写）、只做项目级、
写入不审批但 transcript 可见 + `/memory`、索引走首轮合成消息。记忆在
`~/.kloop/projects/v1/<ProjectId>/memory/`，一条记忆一个 `<name>.md`（frontmatter 记
name/description/type），启动扫描生成索引，Config 构建时冻结；`/clear` 与新会话重读。
新增 `memory` 工具 list/read/write/delete 与 `/memory` 列表/显示/删除；写入显示为
`Remember <name> — <描述>`。复审后按动作判只读：plan mode 拒绝写删，普通模式第 7 层自动放行，
sub-agent 只读；索引按 mtime 倒序、超预算整条丢最旧，`list` 返回完整列表。`~/.kloop` 仍硬拦
文件工具与沙箱（补了记忆目录回归）。上限：描述 200 字符、正文 16 KiB、索引 8 KiB；目录 0700、
文件 0600、原子写、锁、拒绝符号链接。未做用户级全局层与后台抽取。
验证：`cargo test -p kloop-core --lib` 1628 项（含存储/工具/命令/注入/权限）、
`cargo test -p kloop-tui --lib` 409 项、`cargo test -p kloop --bin kloop` 183 项、
`cargo check --workspace --all-targets`、`cargo fmt --all`、`cargo xwin check -p kloop-core
--target x86_64-pc-windows-msvc --lib`；未跑 `make check`、parity、真实 API。
`make check-windows` 被 `kloop-mcp` 已有的 clippy 错误挡住，不是本次改动。
2026-12-08 复审修订 R1–R5 已落地（plan mode 拦写、只有主 agent 的**直接调用**能写、索引边界
不可伪造、描述写事实本身、`list` 不截断、索引按 mtime 排序并从最旧处截断），详见 plan 307
「复审修订」。随后的小修也已完成：Windows 目录同步用 `FILE_FLAG_BACKUP_SEMANTICS`，且 rename
落地后的目录同步改成 best-effort；写后索引提示失败不再误报写入失败；`list` 跳过并发删除的单条目
错误；会话存储在写项目标签前拒绝符号链接的项目分区，记忆存储也拒绝这类项目分区和
`memory/` 目录；符号链接报错共用 `linked_private_dir`，Unix 上路径统一走 `paths::shell_path`
（家目录缩成 `~/`，需要时加 shell 引号），Windows 用原生路径；解析侧补描述上限；索引预算
分两遍，恰好 8 KiB 的完整索引也保留全部条目；sub-agent 的内存段带只读提示。DESIGN 把检查与
打开之间的路径竞态只归到会话/记忆的路径检查；项目存储用目录句柄逐级打开，不受这条竞态影响。
分区链接和索引边界修正通过 paths、memory 与 session_store 定向测试共 38 项。Windows 同步用例
跨平台运行，本机验证了 Unix 分支，Windows 分支只做了 `cargo xwin check` 编译。
真实 API 两会话验收仍未运行，需要用户提供代理和 key。教训：会跨会话注入上下文的私有状态不能
按 todo 那样归为只读，应照 cron 归为「非只读、第 7 层自动放行」；「可见」只对有独立 transcript
行的调用者成立，sub-agent 的调用会折进 Agent 行。运行时有一行不等于历史里有一行：判断「用户
看得见」要看恢复会话之后还在不在，run_program 内层调用就是反例。判断两处做法是否一致，
先找这条规矩的出处：私有状态不跟随符号链接，出处是项目存储（`cli/src/project_store.rs`），
只拿会话存储和记忆存储互相比较，会把例外当成规矩。

**Plan 306 ✅：子目录 `AGENTS.md` 按需加载（2026-12-07）**。文件工具成功访问 git 根内路径时，
把该文件目录到启动链之间未加载目录的 `AGENTS.md` 附在工具结果末尾。子目录加载只认
`AGENTS.md`，兄弟目录也算。结构化附件随原工具结果同条落历史，按工具调用 ID 关联。
单次 8 KiB、会话 32 KiB。历史附件字段提供目录与预算，恢复和分叉沿用，压缩折掉后可重载。
请求在落盘与精简之后渲染附件，预览和占位文本后仍保留说明。发现共用 `core/src/instructions.rs`，
项目文件同时检查原路径、规范路径与已打开的句柄，拒绝敏感路径、硬链接、目标变更和非普通文件。
整轮前后比较工作树世代，切换发生时跳过本轮附件。四个阻塞名额持有到任务退出，满额直接跳过。
超时或取消释放轮次等待，已完成的结果照常记入历史。非 UTF-8 目录在懒加载发现时跳过：
附件目录要进持久化结构，serde 拒绝非 UTF-8 `PathBuf`，不能让它关掉整个会话落盘。
本地 TUI 重放只读 `content`，不渲染结构化附件；服务端快照会渲染，记为展示差异。
`run_program` 内层调用暂缓，见 plan 306。教训 465、466。

> 全局约束(定位、工作方式、风格、偏好)在根目录 CLAUDE.md(自动加载)。本文件是细节:读完即可开工,无需重新调研。参考库知识在 `refs/README.md`;与 cc/codex 的能力差距与补齐路线在 `docs/capability-report.md`(补能力前对着挑项,完成后销账)。

## 〇⁷、代码扫描：修复与整理 plan 310–323(2026-12-08 立)

来源：用户要求「仔细扫描一遍代码，是否有错漏，是否有重复代码，是否能优化」，后改为按模块全仓扫描，允许一个 subagent。
主会话读 core，subagent 读其余 crate；另跑了几项机械扫描：重复代码块、只被测试调用的公开函数、字符串字节切片、生产代码
`unwrap`、async 里的同步 IO。扫描脚本没有进仓库。**一条一个会话**；两条通用约定与 〇⁵ 相同：

- **行号是 2026-12-08 的读数**，开工先自己量，按函数定位。
- 标「待复核」的条目来自 subagent 的分领域报告，主会话没有回读。开工第一步读代码确认，不成立就在 plan 里划掉并写明原因。
  标「已复核」的只核对了触发路径，没有运行。

| plan | 一句话 | 规模 | 确认程度 |
|---|---|---|---|
| **310** `/provider` 收成一份 | server 走的 driver 版漏了"目标模型声明的 effort"校验；解析与文案两份 | 小 | 已复核；turn id 形状待用户定 |
| **311** 请求瘦身的 ReadSpan | 参数解析与 `read_file` 不一致，局部重读被判成"已被取代"；大 limit 溢出 | 小中 | 已复核 |
| **312** 调度器停摆 + 文件锁 | store 读失败一次后 worker 不再醒来；四份文件锁收成 std `File::lock`；CLI 私有存储整理 | 中 | 停摆为读代码推断；锁重复已核对 |
| **313** Windows 命令名解析 | 不找 `.cmd`/`.bat`（`npx` 起不来）；先查 cwd 再查 PATH | 小 | 已复核；Windows 实机待测 |
| **314** web HTML 转文本 | 任何 `<` 都当标签吞正文；截断误报非法字节；标签扫描两份 | 小 | 第 1 条已复核 |
| **315** 不受信文件读取防护 | 剪贴板文件无界读取；拖入路径转义；项目 SKILL.md/命令文件 FIFO 与超大文件 | 小中 | 1、3 已复核；拖入路径待实测 |
| **316** server 协议与读循环 | 未匹配响应回了带 id 的错误；resume/fork 阻塞读循环；投影线性扫描；拷贝与重复 | 中 | 第 1 条已复核，其余待复核 |
| **317** MCP | OAuth 回调被杂散连接打断；错误体无界未脱敏；HTTP 丢通知；双 Authorization；SSE 分帧器共享 | 中大 | 待复核 |
| **318** codemode | `performance.now()` 漏拦；根级调用被全局计数器误拒；meta 转义 | 小 | 待复核 |
| **319** provider | Chat 轨未知字段报错不点名（放宽与否待定）；截断 helper；`thinking_signature` 旧语义 | 小 | 待复核 |
| **320** 落盘失败提示 | `persist_into` 直接 `eprintln!` 打乱 TUI，改经 Ui；结构化回合终止行；spill 多次遍历 | 小中 | 已复核（终止行待复核） |
| **321** core 死代码与 helper | 零调用 / 仅测试用的公开函数（含 `run_compaction` 兼容包装）；私有目录、文案、plural、有界读取、后台收尾等重复 | 中 | 调用点已脚本 + grep 核对 |
| **322** memory 收尾与过期注释 | 正文 `\r\r` 丢空行；工具阻塞 worker；重复检查与格式；七处过期注释 | 小 | 已复核 |
| **323** 补扫未覆盖模块（只读） | shell/sandbox/bash 后台/子代理/codemode、CLI 与 TUI 主体等未逐行读的部分 | 大，分批 | — |

- **建议顺序**：先做错漏 310、311、313、315、320，再做 312、314、316、317、318；319 和 323 先问用户；321、322 是整理，
  可穿插。
- **同文件的条目不要并行**：
  - 317 与 plan 291–294、299 同改 `mcp/`；317 的 SSE 分帧器与 299 一起做；
  - 312 改 `cli/src/private_store/`，321 的文案收拢改调用它的 `cli/src/project_store.rs`，相邻，串行更稳；
  - 320、321、322 都碰 `core/src/agent.rs`、`history.rs`、`memory.rs`，串行做。
- 收尾：plan 文件状态改 ✅，本表该行 plan 号后加 ✅。

## 〇⁶、参考库复查与功能缺口：plan 289–307(2026-11-20 立)

来源：用户一句「查一下参考项目的最近提交，kloop 还有什么值得做的」，随后「grok-build 呢？以及是否再看更长的
时间」，「写所有的计划」，最后问「还有值得做，而 kloop 没做的功能吗」并选了 304–307。289–303 各库看到哪个提交、
看了哪段、哪些看过但不做，见 `refs/README.md` 的「参考库近期提交复查(2026-11-20)」一节；304–307 来自
`docs/capability-report.md` 的挂账与参考库功能的逐项核对。**一条一个会话**（307 可能拆成多个）；每份 plan 写了
来源、kloop 现状的位置、做法、开工问题与验收。

| plan | 一句话 | 规模 | 确认程度 |
|---|---|---|---|
| **289** 沙箱里可写的 git 指针 | `.git/commondir`、子模块 config、linked worktree 的 `.git` 文件，让沙箱外的 `git status` 执行任意命令 | 中 | git 侧实测；kloop 侧读代码，worktree 两条待实测 |
| **290** ✅ seatbelt 拒绝两个 fcntl | `F_MAKECOMPRESSED`/`F_TRANSFEREXTENTS` 经只读描述符改文件，profile 里没有对应规则 | 小 | 已实现（2026-11-30，真实 seatbelt 红→绿） |
| **291** MCP OAuth 刷新 | 取消或退出时丢掉轮换后的 token；多个会话互相覆盖、拿旧 token 刷新被拒 | 中 | 读代码确认 |
| **292** ✅ MCP 授权地址只许 HTTP(S) | `authorization_endpoint` 不限 scheme 就交给系统打开 | 小 | 读代码确认 |
| **293** MCP 取消通知 | 中断或超时后不发 `notifications/cancelled`，服务器继续跑 | 小 | 读代码确认 |
| **294** MCP `instructions` | `initialize` 结果里的使用说明被丢弃 | 小 | 读代码确认 |
| **295** ✅ 粘贴图片路径卡住回车 | FIFO、大文件按扩展名当图片整读，回车等它读完 | 小 | 已实现（2026-12-02） |
| **296** ✅ 中文后的 `@` 提及 | TUI 补全与 skill 注入都只认空白后的 `@` | 小 | 已实现（2026-12-02） |
| ~~**297** Ctrl+Z 挂起~~ | TUI 不处理 Ctrl+Z；外部 SIGTSTP 让终端留在 raw mode | 小中 | **用户 2026-12-03 定不做**，理由见 plan 文件；实际后果是恢复后不重绘，不是 shell 不能用 |
| **298** 工具参数的非法转义 | `\d`、`C:\Users`、`\usepackage` 导致参数 JSON 解析失败 | 小 | 已度量，暂缓实现（2026-12-03）。701 份会话记录里有 30 次参数 JSON 解析失败，0 次报非法转义 |
| **299** SSE 单独 CR 换行 | 两份 SSE 解析器都不认只用 CR 的帧 | 小 | 读代码确认，低优先 |
| **300** ✅ bash 超时转后台 | 超时杀进程，长测试只能从头跑 | 中 | 已实现（2026-12-03 两轮审查修正）：默认转后台、不设总时长上限；plan/调度/PowerShell/Program/注入/缺后台工具的受限 agent 仍杀 |
| **301** 后台压缩 | 先量用户等压缩的时间，再定做不做 | 大 | 已度量并写设计，用户决定暂缓（2026-12-04） |
| **302** ✅ Responses reasoning 丢弃诊断 | 从 `input_transformations` 按原因计数并写入会话诊断 | 小 | 已实现（2026-12-04） |
| **303** MCP `readOnlyHint` | annotations 全部丢弃；只读工具要不要免审批 | 小中 | 先由用户定信任边界 |
| **304** ✅ 结束或等审批时提醒 | turn 结束、弹审批或提问时既不响铃也不发终端通知 | 小 | 已实现（2026-12-04） |
| **305** 压缩后补回 skill 正文 | 文件已由 plan 203 补回；inline skill 的正文随工具结果被折叠 | 小中 | 已度量，用户决定暂缓实现（2026-12-04）。61 次根会话压缩中，19 次折叠了成功的 `skill` 结果，11 月以来命中 1 次 |
| **306** ✅ 子目录 `AGENTS.md` 按需加载 | 只加载 git 根到 cwd 的链；接 plan 32 片 3 挂账 | 中 | 已实现（2026-12-07）：只加载 `AGENTS.md`；单次 8 KiB / 会话 32 KiB；压缩后重载 |
| **307** 跨会话记忆 | 完全没有；先定形态（模型显式写 / 后台抽取） | 大 | 新功能，开工先问 |

- **建议顺序**：安全两条 289、290 先做（同改沙箱，串行；290 只是一条规则，可以先做）；然后 291 → 292（同改
  OAuth）；小修 293–296、299 与 304 按需挑（297 已定不做，298、301 和 305 度量后暂缓）；302–303、307 都要用户先拍板或先测量。
- **同文件的条目不要并行**：289/290 在 `core/src/sandbox/`；291/292 在 `mcp/src/oauth.rs` 与 `cli/src/mcp_auth.rs`；
  293/294 在 `mcp/src/lib.rs`；304 在 `tui/src/`（295–297 已收尾）；305 在 `core/src/compact/`；306 在 `core/src/instructions.rs`
  与 `core/src/agent.rs`。
- 开工只读根目录 AGENTS.md、本节与对应 plan 文件。plan 里标「待实测」「待复核」的点，开工第一步先确认，不成立就在
  plan 里划掉并写明原因，本表同步改。收尾：plan 文件状态改 ✅，本表该行 plan 号后加 ✅。

## 一、已拍板的架构决定(P0,2026-07-09)

1. 编辑工具用 Edit(old_string/new_string)形态,不迁就 apply_patch(实测 gpt-5.4-mini 都能首试用对)。
2. 目标模型双轨:Claude(sonnet-5)为主、OpenAI-compat 为副。
3. 对 codex 上游只保持"可跟随性",不追求可合并。

## 能力清单与实现教训

见 `docs/plan/CAPABILITIES.md` 与 `docs/plan/LESSONS.md`（原本的「一」节后半与「三」节）。
