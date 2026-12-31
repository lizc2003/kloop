# HANDOFF — 当前状态与会话交接

**本文件只放开工要看的入口**（2026-12-08 起；之前的完整版已按原文拆进下面三个文件）。全局约束（定位、工作方式、
风格、偏好）在根目录 `AGENTS.md`；行为规格在 `rust/design/`（索引 `rust/DESIGN.md`）；参考库知识在 `refs/README.md`；与 cc/codex 的能力差距在
`docs/capability-report.md`。

- 本文件：最近完成的几项、未完成的批次表（〇⁷、〇⁸、〇⁹）、挂着的零散条目、已拍板的架构决定。
- `docs/plan/LESSONS.md`：实现教训，编号不变，旧文档里的「教训 N」都指这里；开头有逐条目录；**新教训追加到末尾**。
- `docs/plan/CAPABILITIES.md`：结构、能力清单、测试与运行说明（写入时的读数，行为以 `rust/DESIGN.md` 为准）。
- `docs/plan/archive/HANDOFF-history.md`：更早的进度记录、已收尾的批次表（〇⁶ 及更早）、各 plan 的完成记录。

**挂着的零散条目**（所在批次已收尾，开工前先问用户）：

- plan 213（〇‴）：起草时顺手看到的四件小事，开工先问第 1 件怎么处理。
- plan 152（〇之二）：tree-sitter 符号索引，建议挂着，等一次因找不到定义而改错的真实案例。
- plan 298、301、305（〇⁶）：已度量，用户决定暂缓。
- plan 208（〇‴）已搁置、plan 297（〇⁶）定不做，理由见各自 plan 文件。

**验证约定更新（2026-11-06 用户定）**：`make check` 耗时过长，尽量不跑，已取消每次
提交必须全绿的规定。不改代码时不编译、不跑测试；代码修改优先最小必要的局部验证，
完整检查只在明确要求或有具体覆盖缺口时执行，详见根 `AGENTS.md`。历史条目中的全量
验证记录保留为当时事实，不代表当前提交要求。配置文件注释使用英文。教训 351。

## 最近完成

**Plan 335 ✅：能连上取消了握手的新版 MCP 服务器；OAuth 校验 issuer（2026-12-30）**。照旧先发 `initialize`，
被 JSON-RPC 错误或 HTTP 400、404 拒绝才发 `server/discover`，旧版服务器收到的请求不变。新版请求自带 `_meta`，HTTP 把方法、名称和
`x-mcp-header` 参数重复到请求头；`-32020` 让目录过期并重新列出，不重放；`input_required` 不再可能被当成空的成功结果。OAuth 要求
元数据的 `issuer` 与回调的 `iss` 都对得上，查过的 21 台公开服务器都符合。同步 DESIGN `mcp.md`、`running.md`，教训 531。验证：kloop-mcp
全部测试、CLI MCP 用例、两个 crate 的 clippy、fmt；用官方 TypeScript SDK 在本机起四台服务器实测，并连过一台公开的旧版服务器，对 Linear 完成一次真实 OAuth 登录。四轮复审修了十九条，第五轮恢复 Basic 头的敏感标记并脱敏 issuer 报错。第三轮后逐条核对过登录规范，规则和取舍见 `mcp.md`。未跑 workspace 全量、parity、Windows。详见 plan 335 完成记录。

**Plan 334 第 1、2 片 ✅：`/goal <目标>` 没达成就自动再跑一轮（2026-12-30）**。每轮正常结束后，另发一次请求让当前会话的模型判断
达成没有，没达成就把目标和理由带进下一轮；`--check "<命令>"` 可选，改看退出码。干活的模型不能宣布完成。中断、答 No、出错、到 `--max-turns`、连续两轮不用工具都会暂停，
`/goal resume` 继续。默认不设轮数上限，要限制就写进目标里（用户定）。TUI、plain、server 可用。第 3 片已做状态行与通知：TUI 常驻一行写目标、第几轮、是否暂停；「任务完成」只在目标停下时发，中间各轮不发。恢复会话也已做：重新打开后目标还在，总是暂停，`/goal resume` 才继续，检查命令重新问一次。四次审查共提出 18 条，修了 14 条，另四条不改行为，理由在 plan 里。还剩 headless、token 上限。同步 DESIGN `sessions.md`、`skills-commands-hooks.md`、`permissions.md`、`tui.md`，教训 529、530。真实模型小规模验收（sky-bj）：重放 48/48 判对，完整任务
10/10 按预期收尾；会话都很短，长任务和有无 `/goal` 的对比没测。未跑语料 parity、Windows。**下一步**：先用起来；有脚本要用再做 headless，token 上限可以等。详见 plan 334 完成记录。

**Plan 333 ✅：单个工具调用怎么收场，收成一份判定并穷举事件顺序（2026-12-28）**。能否开始、取消时丢弃还是等待、用哪种
结果，都由 `tools/call_state.rs` 的 `CallState` 决定，`dispatch.rs` 里四个分散标志随之删掉。普通测试对六类工具走遍所有顺序
（1318 个状态，0.02 秒），只对照另记的事实。行为变化一处：审批已通过、还没开始执行时，别处答了 No，
这个调用不再执行（去掉检查可复现它真的执行）。同步 DESIGN `tools.md`、`permissions.md`，教训 526。验证：core `tools::`
580 项、`agent`/`rollout`/`hooks`/`memory` 262 项、改动文件无 clippy 告警、fmt、`git diff --check`；未跑 workspace 全量、
server/CLI 契约、parity、Windows、真实 API。详见 plan 333。
复审修订：答 No 的调用（含 bash 沙箱升级的询问）先传播停止、再等审批记录落盘，否则先拿到回执的已批准调用仍会执行；穷举规则
补上「被丢弃的调用没有自己的结果」等三条，改坏判定的 39 种方式都能抓到。
二次复审：沙箱升级获批后、重跑之前再查一次停止，已停止就保留沙箱内那次的结果；用例里等消息都加了超时。
三次复审：等用户答复和启动前复查收成 `unless_stopped` / `turn_stopped` 两个共用函数，都走 `Signals::check`，取消一律优先于停止；
skill 的 `!cmd` 原来完全不看停止，一并接上。教训 528。四次复审：停止后不再跑下一条 `!cmd` 的 pre-tool hook；另两处只差同一次
轮询内的先后，定为不修，判断标准写进 DESIGN `tools.md`。五次复审：`context: fork` 在正文展开后复查，已停止就不创建子 agent。

**Plan 332 ✅：取消后的工具结果说清有没有执行过（2026-12-25）**。Ctrl+C 后的结果分三种：没开始执行、只读调用
（仍是裸 `interrupted`）、可能已生效。shell 与前台子 agent 改用类型化的 `Interrupted`，dispatch 按类型而不是文本识别；
`run_one` 先看调用再看取消，已完成的结果不再被随机丢掉，执行前再查一次取消，审批刚通过就被取消的 MCP 调用不会发出。
`run_program` 被取消时稳定带上续跑用的 Run ID。同步 DESIGN `tools.md`、`shell.md`、`sessions.md`，教训 524。
验证：core `tools::` 578 项、`agent`/`rollout`/`hooks`/`memory` 262 项、server 95 项（2 忽略）、CLI 四个契约套件 26 项，
fmt、`git diff --check`；clippy 与 `make parity` 各有与本次无关的旧失败，未跑 workspace 全量、Windows 实机。
第三条文案事后用真实模型量过两轮（每组各 5 次）：整条重跑旧文案 3/5、5/5，新文案 1/5、0/5；样本小、单一模型，两轮各有干扰因素。详见 plan 332。

**Plan 331 ✅：TUI 流式回答的帧耗时（2026-12-25）**。先测后改：release 下 20k 字符、停在未闭合代码块时单帧 p99 28.8ms，
超过 10ms 触发线；加 `markdown::StreamCache`（单槽，键为宽度与被解析的文本，挂在 `ShownCache` 上），数已定行数那一遍不再
高亮，降到 8.9ms，100k 由约 130ms 降到 p99 41ms。未闭合代码块里每批新文本仍要对全文高亮一遍，随长度增长；接着上次位置
往下解析需先证明等价，未做。同步 DESIGN `tui.md`，教训 523。验证：tui lib 422 项、CLI `tui_pty` 27 项、
`cargo check -p kloop-tui --all-targets`、fmt、`git diff --check`；未跑 workspace 全量、clippy、parity、真实 API。
数字与测量方式见 plan 331。复审修订：没有回答在流式输出、或回答还没有稳定部分时释放这一槽；真实重画路径的测试收紧为首帧解析
一次、文本不变时零次（tui lib 424 项）。

**Plan 330 ✅：TUI：补扫第 6 批的发现（2026-12-23，含复审修订）**。单选问答面板的 body 跟随光标显示选项 preview，
换项、进入自由输入或推进到下一题时滚动归零；「命令等回合结束再执行」提示只在 `running` 时出现；
正文注入与 TUI 菜单共用 `kloop_core::mention::mention_ranges`（Unicode 路径、
成对括号、内部 `@` 取完整，空白/句读/未配对闭合符结束），菜单用 `path_is_mentionable` 过滤 core 取不全的
路径；rewind 成功后补发 `Usage` 刷新 footer 占用。顺带补回 `Command` 文档首句，删除 `choice::Layout` 未用
的溢出字段与 `App::model` 镜像（`with_context` 不再带 model），diff 统计在预览截断时标 `≥` 下限；provider
记模型逻辑、路由冻结、后台/排队状态行（`TrackedRows`）、note 追加与面板覆盖层判定各收成一份。同步 DESIGN
`tui.md` 和 `skills-commands-hooks.md`。验证：core `mention` 8 项、`inject::tests` 5 项、tui lib 417 项、
`cargo check -p kloop-core -p kloop-tui --all-targets`、fmt、`git diff --check`；未跑 workspace 全量、clippy、
parity、真实 API。流式帧耗时测量留给 plan 331。复审修订：`@` 候选按 `@` 前引号上下文校验，中文正文夹在
两个提及间按 `starts_mention` 截断（`@a.rs并参考@b.rs` 取两个），`complete_files` 在截断名额前过滤不可插入
路径。PgUp/PgDn 按预览可见行数翻页。后续复审把起止范围收进一次共享扫描，保留裸路径点号后的 CJK 段，
单独的数字编号可引出提及。空白后的内容无法改变已经结束的提及。Unix 文件名中的字面反斜杠保持原样。问答面板有五行时为标题、
题干、光标项、预览与提示各留一行。详见 plan 330。

**Plan 328 ✅：文件、项目与会话：补扫第 4 批（2026-12-21）**。glob 工具把完整 `pattern` 当作一条 override，grep 的
`glob` 过滤仍按空白/逗号拆分；`edit_file` 最近匹配在无原样种子时先按去行首空白找种子（缩进不一致也能命中），彻底
无种子时的全量扫描也按长度接近程度排序再截断；skill `allowed-tools` 补齐 TodoWrite/ToolSearch/计划模式/worktree/定时
任务/`Agent` 的映射，字符串形式只在括号外拆分；`thread/start`、`thread/resume`、`thread/fork` 拒绝未知参数，
`resume_options` 去掉两个未用参数，文档注释归位。rewind 与 CLI `--fork` 都改走 `stage_fork_for_writing`（CLI 先校验
来源格式、`recover_for_writing` 后再 publish，顺带补完 plan 329 第 1.1 节；`fork_session` 改为测试专用），
`session_digest`/`session_summary` 共用 `DigestFold`。用户经对照参考项目确认 notebook 写回保持现状（与对照产品的
stringify 输出一致：无结尾换行、source 单字符串、键保持写入顺序）。验证：core `text_edit::` 30、`tools::fs::tests::`
58、`skills::tests` 27、`tools::search::tests::glob` 11、`rewind::tests` 12、`rollout::sessions::tests` 49，
CLI `args::tests` 11，server 契约 66（2 忽略），`cargo check --workspace --all-targets`、fmt、`git diff --check`；
未跑 clippy、parity、真实 API、Windows 实机/交叉编译。复审后 rewind 先发布分支再退休旧会话，`edit_file` 去掉候选
窗口截断并预计算去缩进切片，`allowed-tools` 括号内引号里的括号不再影响拆分；见 plan 328「复审修订」。
二次复审让 scheduler worker 改持弱引用并在发布失败时显式 shutdown、分支失去租约后不发布、发布失败回归检查全部目录
条目、引号只在词边界开启、空白行不作种子；见 plan 328「复审修订（二）」。三次复审让纯内存 rewind 分支的 scheduler
不接 durable store、只读发布失败时清空残留 `.tmp`、`allowed-tools` 引号按配对闭合判断、空白行只作非空白种子都找不到
时的后备；见 plan 328「复审修订（三）」。四次复审改为经暂存时保留的句柄清理且不删被替换的临时路径、纯内存分支保留
store 但禁用 durable 且 `/clear` 后恢复、引号语法只在 Bash/PowerShell 作用域启用、短块跳过空白种子直接全扫描；见
plan 328「复审修订（四）」。五次复审在发布前校验暂存路径与保留句柄身份、丢弃暂存 fork 也按身份决定是否删路径，且
Bash/PowerShell 作用域大小写不敏感；见 plan 328「复审修订（五）」。Windows core lib 交叉编译通过。

**Plan 327 ✅：agent 类工具：补扫第 3 批（2026-12-18）**。用户同意参考项目做法：workflow 使用自己的 `stop`，
父回合与 workflow 互不取消；`Admitted` 增加 `memoizable`，被 No 停掉的子 agent 仍把说明文本返回脚本，但不写 journal
（恢复时重新执行），`AgentCallGate::invoke` 收拢两座桥的 begin → admit → 调子 agent → record；`run_store` 锁改用
`File::try_lock`，崩溃进程退出后自动释放；抽取 `prepare_child`、复用 `register_child_with_cleanup`、统一
`same_route`、workflow 只解析脚本一次；顺带修文档注释、删 `SessionProviderState::restore`、转义 TypeScript 声明，
并在 receipt 铸造失败时清理 worktree。同步 DESIGN `permissions.md` / `agents.md` / `tools.md`。验证：core lib 六个
过滤集共 140 项通过、`cargo check --workspace --all-targets`、fmt 与 `git diff --check`；未跑 clippy、parity、真实 API
与 Windows 实机/交叉编译。复审修订：锁文件只加锁并按句柄拒绝坏文件、AgentCallGate 观察 stop、同批 structured_output
先让位 stop、journal 版本升到 v4 使旧停止结果未命中、锁测试先回收子进程；详见 plan 327「复审修订」。二次复审：
workflow/后台 program 按自身 stop 判终态并保留原因、journal v4 独立文件不占旧额度、结构化回执与停止判定一致、
排队子代理用例改查 SubAgent ItemStarted；详见 plan 327「复审修订（二）」。三次复审：JS 引擎感知 stop（等在途调用收尾后
结束挂起脚本）、workflow 锁覆盖终态文件与投递、终态裁决统一到注册表占位后落盘、结构化回执在异步发现后与终态同判；
详见 plan 327「复审修订（三）」。四次复审覆盖脚本提前返回和继续执行时的停止、工具结果写入期间的取消，以及后台终态
发布期间的提示。五次复审补齐结构化批次落盘期间的取消/停止，以及根 Promise 已结算、宿主调用稍后触发审批 No 的顺序。
引擎 41 项和 core 定向 98 项通过，见 plan 327「复审修订（五）」。六次复审把 stop/cancel 判定提到采样终态分类入口，
覆盖普通回合最终采样期间的停止；见 plan 327「复审修订（六）」。七次复审把 stop 加入采样重试/退避、失败收尾和两条压缩
入口。八次复审覆盖摘要请求的退避与重发，响应式压缩返回后也按 stop 判终态。定向 82 项通过，见 plan 327「复审修订（八）」。

**Plan 325 ✅：shell 分析与只读判定（2026-12-17）**。用户定：裸 glob 拒绝、裸 `~` 保留；动态 `>&` 目标按写入硬拦；
`--name=value` 只查 `=` 后值、`-Xvalue` 跳过；`cd` 后的相对/隐式递归搜索根降为询问；`find` 不进危险名单。
严格分析改由 `ShellWord::strict_literal` 解码引号与转义并拒 Pattern/Variable/裸 `=cmd`，`echo $?` 例外保留；`=cmd`
在风险视图补去 `=` 视图。`sed -n Np` 第四词不得以 `-` 开头；`uniq` 第二操作数为写目标、`file` 排除 `-C`/`--compile`；
`>&` 非数字目标与动态目标归写；包装器加入 `noglob`/`nocorrect`/`-`/`doas`；xargs 补 `-L`/`-l`；未知命令 `=` 后缀检查。
`cd` 降级同时落到分析 Opaque，避免 `allow_rules_match` 按只读段放行；并发判定共用 helper。收拢 `executable_name`、
`is_wrapper`、`is_duration`、单次 `extract_wrapped_script`，修 `rewrites_wrapper` 下溢与 `$SHELL` 软链接 flavor。
同步 DESIGN `permissions.md` / `foundations.md`；教训 514。验证：core lib `shell::` 37、`permissions::` 248（另 1 忽略）、
`shell_programs::` 18、`concurrency` 5 项通过，fmt 与 `git diff --check`；未跑 workspace 全量、clippy、parity、真实 API。
复审后读写共用裸 `=cmd` 路径检查。顶层 Bash/POSIX sh 用字面路径，可能发生 EQUALS 展开的文件访问按未决落点硬拒，
引用和转义按 argv 下标保留。详见 plan 325 完成记录。
后续复审区分了 xargs 改写和嵌套 shell，并将 shell flavor 接入审批回放。`==cmd` 按 zsh 的实际行为只消费一个 `=`。

**Plan 322 ✅：memory 模块收尾与过期注释（2026-12-16）**。`sanitize_content` 先把 `\r\n` 归一为 `\n` 再单独替换 `\r`，`\r\r` 不再丢空行；`memory` 工具调用改走 `spawn_blocking`，避免持锁写删阻塞 runtime worker；列表与索引共用的读取不再重复校验，索引只读 frontmatter；目录存在/缺失/错误检查收拢成一处，`delete` 不再重复 `symlink_metadata`。条目索引行、完整渲染和类型名列表各收成一份，write 省略提示按单复数措辞，schema 的 name pattern 从 `MAX_NAME_BYTES` 派生；两个各写 80 份带 fsync 文件的截断测试合并，截断边界改用 `index_for` 在内存条目上测。修正七处过期注释与 plan 307 的 R1 注记。验证：core lib 过滤 `memory::` 24 项通过、`cargo fmt -p kloop-core`、`git diff --check`；未跑 workspace 全量、clippy、parity、真实 API。复审追加修复索引读取的字节上限与正文 UTF-8 校验、取消与 memory 提交的 `CommitGate` 原子竞争处理，以及同步信号驱动的等锁/提交后取消测试（`memory::` 29 项通过）。

**Plan 321 ✅：core 死代码与共用 helper（2026-12-16）**。删掉零调用的 `Config::effective_permissions` /
`effective_sandbox`、protocol 的两个 replay 判定，以及 `compact::run_compaction` 的生产形态（只留
`#[cfg(test)]` route 包装，`CompactionStats` 删除）；十项只被测试调用的公开函数改 `#[cfg(test)]`，被
server/cli 测试跨 crate 使用的 `Rollout::new_with_runtime*`、`seatbelt_profile`、`Scheduler::with_clock`
保留公开。私有目录创建、链接提示文案、单复数、`worktree` 丢弃文案、有界前缀、三种后台执行收尾、
`TurnOutcome` 未开始字面量、sampling 收尾和 UTC 时间格式各收成一份；`dispatch_round` 每轮只归一化一次
tool_use，`as_note` 穷尽列举，`fs` 独立文本读取上限。可选条目 `tree_writes` 未做。复审修掉普通回合
把已归一化的调用又交给会二次归一化的入口、导致双层 `call_tool` 执行内层工具的问题，并补了回合级回归
用例。验证见 plan 321。

**Plan 320 ✅：会话落盘失败经 Ui 提示；回合终止行与 history 小整理（2026-12-15）**。
`persist_into` 失败不再直接写 stderr，只在 `History` 里置一个待发警告；agent 循环在每轮边界和回合结束
（含结构化 schema 无效、路由初始化失败、hook 阻止、静默中止这几个出口）取出，经 `Ui` 发
`warning_note`，server/headless 走既有 `Event::Note` 投影，每个会话只提示一次；`/compact` 与
`/rewind` 这两个绕过回合循环的入口自己取出警告（前者写进命令文案，后者把旧会话与新分支两条失败
分别措辞后写进回退 notes）。直接写 Rollout 的路由/运行时写入失败也会 poison writer，现在统一经
`persist_direct` 丢弃 writer 并记下错误；丢弃时把内存 boundary 接续到文件已到的序号，避免推理
消息落进旧路由区间。路由命令与 server 切换失败、失败/取消的回退出口都会把“已停止落盘”带给用户。
写消息统一在刷一次审批积压后取序号，助手消息的来源序号因此与实际行号一致。回归用例通过重新打开会话验收。
workflow 的真实入口在 `structured_agent_admitted` 就拒绝无法执行的 schema，早于创建子代理；agent
循环里的校验只作兜底，这类已写入 prompt 的回合出口照常写 `turn_terminal`。history 抽出
`next_boundary()`/`push_persisted()`；落盘字符数只数一次，`preview` 用 `char_indices` 切片（尾部
从末尾数），等价性测试钉住逐字节不变。验证：core lib 1655 项、core clippy（仅既有告警）、fmt、
`cargo check -p kloop-server`、`git diff --check`；未跑 workspace 全量、parity、server 测试、真实 API。

**Plan 324 ✅：Chat 轨推理回放（2026-12-14）**。按 pi 的做法，Chat 推理从只进 transcript 改成同路由回放。
来源记在 Thinking 块的 signature 里，是带 `kind` tag 的 JSON，三种形状：原始字段名、OpenRouter 的
`reasoning_details`（流式 delta 照 pi 合并）、Copilot 的 `reasoning_opaque`（用户定纳入，取最后一个值）。
出站按来源写回：details 原样写回，不再写原字段；opaque 和正文一起写回；其余情况正文写回原字段。只收到
encrypted details 或 opaque 时，留下正文为空的块，照样回放。投影用 `exact_replay_compatible`，不比较 revision。
空签名或解不开的 Chat 推理投影时剥掉；只有推理的 assistant 消息不发。`validate_reasoning_replay` 不再提前拒绝
Chat。新模块 `provider/src/chat_reasoning.rs`，provider 加了 `serde` 依赖。验证：provider 全部测试、core lib
1646 项、provider clippy、fmt；未跑全量、parity、真实网关。
同日复审修订：完整 message 里的 details 不再合并；增量合并加 opencode 的冲突判定；补上 Kimi 方言
（`summary` / `encrypted`，回放时写回 `reasoning_content`，并去掉 index）。估算重复计数只记进 DESIGN。
详见 plan 324「复审修订」。
二次复审：Kimi 只有加密条目时也写回空串 `reasoning_content`（opencode 同样如此）；冲突判定和 id 补齐都把
空串当作没给，空 format 不再把正文和签名拆开。上一轮“估算高估量不变”的说法只在同路由成立：换路由后高估约为回放之前
的两倍，与 Anthropic 签名、Responses 加密推理同类，改正了 DESIGN 的说法，代码不改。详见 plan 324「二次复审」。
真实网关先测了一种：经一个 OpenAI 兼容网关的 chat 路由，Claude 的 `reasoning_content` 同路由回放通过（代理确认第二次
请求带着推理，返回 200）。2026-12-28 补测 DeepSeek 两个版本和一个 GLM，逐字回放与恢复会话都通过；
三个模型各有一个工具轮次的请求省略 `reasoning_content` 后仍被接受，没有测其他轮次；
OpenRouter details、Copilot opaque、Kimi 仍没测，现有凭据不覆盖，
见 plan 324「真实网关验证」。

**Plan 319 ✅：Chat 轨按 pi 放宽字段、截断 helper 收拢（2026-12-14）**。Chat 轨删除 delta/message、
tool call、tool function 三处未知键白名单：未知键忽略、`null` 等同缺失，已知语义字段仍做类型校验；
补 `reasoning_text` 别名；未知 `finish_reason` 用 `clip_chars` 有界点名。
`bounded_reason`、`sanitized_http_error` 以及 core 的 `agent_preview`、`program_preview`、
`summary_line`、`approval_replay::clip` 改走 `kloop_protocol::clip_chars`，输出逐字节一致。
`thinking_signature` 的旧 receipt 兼容分支复审后删除（用户定）：`restore_route` 与请求投影直接比较策略，
缺策略的 Messages receipt 恢复报 `RouteDrift`，正常打开仍按路由差异补 `reopened` revision。推理回放
（`reasoning_details` / 原始字段同路由回写）拆到 plan 324。验证：`cargo test -p kloop-provider
--test openai` 39 项、`-p kloop-provider --lib` 71 项、core `agent_preview` 1 项与 codemode 54 项
通过，`cargo fmt -p kloop-provider -p kloop-core -- --check`、`git diff --check` 通过；未跑
workspace 全量、parity、真实 API。
同日复审参照 pi 再对齐（plan 319 第 4 条）：tool call 内 null 等同缺失、无 index 时按 id 归并（顺带修好
`message.tool_calls`）；推理别名改按优先级取第一个非空、去掉冲突报错；`finish_reason` 补 `end`，
`error`/`network_error` 可重试并带 `native_finish_reason`，尾帧重复同值接受；无 choice 的帧跳过，
choice 可缺 index/delta，choice 上的 usage 作后备。验证：provider openai 43 项、lib 71 项、provider
clippy 与 fmt。截断收拢补上 `rollout/sessions.rs` 的 `user_snippet`，provider 的 80 字符线上值截断收成
`wire_value_excerpt`。
同日第二轮复审修错误面与工具顺序：`finish_reason` 拼进错误前先脱敏，`error`/`network_error` 走统一
分类（配额致命、上下文溢出触发压缩），有索引的工具调用按 index 稳定排序，index 未命中回查 id 归并，
`event: error` 直传错误对象不再被无 choice 分支吞掉；plan 324 曾改用含 revision 的 `matches_attempt`，后经用户定撤回，仍用 `exact_replay_compatible`。
验证：provider openai 47 项、lib 71 项、fmt；未跑全量。
第三轮复审（plan 319 第 6 条）：三条轨的错误帧标签、未知事件名与终止原因、Responses incomplete reason
走先脱敏后截断的 `wire_value_excerpt`（Responses 的 response id 变更与 item 类型/状态报错仍原样拼接，
见第 7 条）；z.ai 的 `model_context_window_exceeded`/`sensitive` 映射为上下文窗口输出上限与 Filtered；
`error`/`network_error` 以 native 为分类标签。验证：`cargo test -p kloop-provider` 全部、provider clippy 与 fmt。
第四轮（第 7 条）：无正文无调用的 `model_context_window_exceeded` 改报上下文溢出走压缩；有索引的工具调用
原位按 index 排序、无索引调用保留到达位置。验证：provider openai 51 项、lib 72 项、clippy、fmt。
第五轮（第 8 条）：纯空白正文的超窗停止仍按输出上限（core 回放已流出的空白，provider 单改 trim 会让整轮失败
而不压缩），注释与用例钉住；混合排序措辞收窄为无索引调用占绝对槽位、后到的小 index 仍可排到它前面；
plan 324 不再说重开会话必然推进 revision。验证同上。

**Plan 316 ✅：server 协议边角与读循环负载（2026-12-10）**。无人等待的交互响应改为静默丢弃，不再回
带同号 id 的错误（会撞上客户端自己的请求）；resume/fork 的 locate、inspect、copy、recover 移到阻塞池，
读循环只校验并占住 pending 项，准备结果回来后接管 fork 的清理 guard 再启动配置构建，fork 的新 id 出现前
用 `fork:<seq>` 作 pending key；事件投影的 turn 查找改从尾部开始。快照 tail 保持完整、不折叠（16 MiB /
4096 条只是重放预算），DESIGN 已写明。`into_bytes` 改为借用的序列化信封，`thread/read` 不再深拷贝整份
transcript；错误构造收进 `send_error`/`error_line`。随后的复审修订（同页 plan 文件）修掉了异步化引入的
竞态：fork 复制期间用 `running` 门占住在线的源线程（释放后重新通知被吞掉的 inbox），休眠源与新建的 fork
文件都改为先持写租约再读写，resume id 先校验再入 pending，关闭输入后的排空不再丢弃成功的准备，时延测试
改为同时收两个回包。验证：core lib 1641 项、server lib 29 + 集成 64 项通过（另 2 项需真实凭据忽略）、
server crate clippy 与两 crate fmt；新增门控、key 冲突、排空与租约用例。未跑 workspace 全量、parity、
真实 API。

二次复审改为在临时文件中复制、恢复并构建 fork，成功才发布正式会话并启动 worker。在线源使用
handle 绑定的分区，休眠源用持租约的句柄读取，重写前校验源记录。resume 读循环只做字符校验。
并发测试由门闩控制准备时机。验证范围见 plan 316。

**Plan 315 ✅：不受信文件读取的防护补齐（2026-12-09）**。Ctrl+V 的剪贴板文件列表不再 `fs::read`
整个文件：每个路径走拖放粘贴同一套 NONBLOCK、普通文件、5 MiB 有界读取，坏条目跳过；整个
剪贴板读取与路径粘贴共用 4 个读取名额和 10 秒 deadline，超时或名额耗尽只留 note，不占住 Enter。
技能与用户命令文件改用 `read_discovery_file`：先在 metadata 上筛普通文件与 256 KiB 上限，再以
`O_NONBLOCK | O_NOCTTY` 打开并对句柄复核，最后有界读取并校验 UTF-8；FIFO、设备/目录链接、超限或
非 UTF-8 进现有 warnings，缺失的 `SKILL.md` 仍静默跳过。拖入路径在扩展名判断前归一化引号、
未加引号的 Unix `\<char>` 反转义与 `file://` 百分号解码；引号内反斜杠按字面保留，Windows
`file://` 只接受盘符绝对路径，UNC 形状拒绝。真实终端拖拽未实测。

**Plan 314 ✅：web HTML 转文本与截断注记（2026-12-09）**。`html_to_text` 只在 `<` 后跟
字母、`/`、`!`、`?` 时才当标签起点，其余 `<` 原样保留（`a < b and c > d` 不再丢中段）；
标签尾按属性值状态识别，带引号的值可以包含 `>`，无引号的值可以容忍 `='`。正文转换与 meta
预扫描共用标签、注释和 XHTML 处理指令的边界。正文依原文顺序跳过它们，处理指令里的伪标签
不会影响正文。下载在上限处截断时，以固定 8 KiB 缓冲区分批解码。尾部不完整字符留在解码器里
被丢掉，真实非法字节仍照常提示。BOM 嗅探与正常解码一致。`search.rs` 的截断标记改由
`MAX_TEXT_CHARS` 派生。复审修正通过 kloop-web 局部测试 58 项（含两条 20 MiB 截断用例）、
clippy 与 fmt。未跑全量、parity、真实网络或内存基准。

**Plan 313 ✅：Windows 裸命令按 PATHEXT 解析（2026-12-09）**。`resolve_program` 不再先查 child cwd，裸名只在 PATH 的
每个目录里按子进程的 `PATHEXT` 依次尝试，只保留 spawner 真能执行的四项（`.com`/`.exe`/`.bat`/`.cmd`），缺省用
这四项。无扩展名文件不再命中，带分隔符的相对路径仍相对 child cwd。stdio MCP 在 Windows 与 Unix 上都把生效 PATH
过滤成绝对目录，裸名解析和子进程环境共用这份值；Windows 把根相对项按 child cwd 绝对化后保留，Unix 过滤为空或
父进程没有 `PATH` 时使用绝对兜底 `/usr/bin:/bin`，裸名交给 spawner 的 `execvp` 在过滤后的 PATH 里搜索
（`EACCES`、缺失 `#!` 解释器时继续查后面的目录）。配置 env 里大小写不同的同名键在 Windows 按子进程环境块的
后写规则取值，Unix 只认精确的 `PATH`。`.cmd`/`.bat` 走 `cmd.exe` 加转义已由 std 实现与
`process_tree/batch.rs` 覆盖；batch 子进程额外设置 `NoDefaultCurrentDirectoryInExePath`，关闭 cmd 对 cwd 的
隐式搜索。附带两项（Unix pgid 复用、Windows `wait()` 阻塞线程）暂缓。验证见 plan 313。Windows 实机与 Node
`npx.cmd` 启动待验证，Unix 端到端也未起真实 MCP 子进程。

**Plan 312 ✅：调度器读盘失败后继续运转；文件锁收成标准库一份（2026-12-09）**。store 读失败时
worker 不再退到 `Horizon::default()` 停摆：内存里的会话任务照旧定时，durable 部分按 `STORE_POLL_MS`
重试，恢复后自动 claim，失败提示仍只报一次。`scheduler/store.rs` 与 CLI 三份平台锁都改用
`File::lock`，锁随文件关闭释放。CLI 平台层只留 `Dir` 类型与 `*_at` 原语，遍历、路径包装和锁 guard
集中到 `private_store.rs`；unix 路径打开统一走 `openat(CWD, ...)`，根目录与组件循环共用一段检查，
原子写只做一次 fstat 校验。验证：core scheduler 28 项（含失败恢复新用例）、cli private_store 5 项、
project_store 15 项、mcp_auth 22 项、`cargo fmt --all`，Windows 目标用 `cargo xwin check -p kloop
--bin kloop` 编译通过；`make check-windows` 仍被 kloop-mcp 既有 clippy 错误和 core bash 测试既有
参数不匹配挡住。

**Plan 311 ✅：请求瘦身按实际读到的行判断"已被取代"（2026-12-08）**。`read_file` 的覆盖判断不再从调用参数
推断范围，改用输出里的行号：`displayed_range` 从 `compact/restore` 提到 `tools/fs.rs` 共用，
`request_reduction::ReadSpan` 变成 `{ path, range: Option<Range<usize>> }`，行段在索引时给每条读取算一次，
范围运算用 `Range` 不再裸加 `limit`。字符串/浮点参数、`limit: 0`、字符预算截断都不会再被误判，极大 `limit`
不再溢出。没有行号的结果（notebook 的 cell、未读完整的超长行等）不能参与读取之间的覆盖比较，但后续编辑
仍足以让它成桩，桩里省略行段。2026-12-09 复审后，按历史中的 worktree 进出调用分段，跨段比较涉及相对路径时保留原文。
本次定向测试通过，`request_reduction` 30 项、`history::` 40 项，另通过 `cargo fmt -p kloop-core --check`。
此前验证见 plan 311 完成记录。

**Plan 310 ✅：`/provider` 收成一份实现（2026-12-08）**。`SessionDriver::provider_command` 直接调
`commands::provider::run`（经 `commands::run_provider` 重导出），删掉 driver 里逐字重复的参数解析、
USAGE 和三种结果文案；server 因此也执行目标模型声明的 effort 校验，bare `/provider` 也打印完整
provider 列表。用户定不考虑兼容性，`/provider` 形式的 `turn/start` 返回 `{"turn": null}`，不再分配
无人使用的 turn id。复审后 worker 先发 `system` 通知，再释放线程并回包。客户端按请求 ID 匹配回包来判断
命令完成，排队的投递仍可能先占用线程。方法表与入口一致性测试也已补齐。验证：core driver 定向 10 项（含 effort 拒绝、
两条入口同文案）、server `provider_command` 定向 4 项（含 effort 拒绝与 `turn: null`），`cargo fmt --all`；
未跑全量测试。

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
真实 API 两会话验收 2026-12-28 已跑：3 个样本都写入并照做，其中 1 个仍读了正文，见 plan 307「实测协议」。教训：会跨会话注入上下文的私有状态不能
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

## 〇⁷、代码扫描：修复与整理 plan 310–323(2026-12-08 立)

来源：用户要求「仔细扫描一遍代码，是否有错漏，是否有重复代码，是否能优化」，后改为按模块全仓扫描，允许一个 subagent。
主会话读 core，subagent 读其余 crate；另跑了几项机械扫描：重复代码块、只被测试调用的公开函数、字符串字节切片、生产代码
`unwrap`、async 里的同步 IO。扫描脚本没有进仓库。**一条一个会话**；两条通用约定与 〇⁵ 相同：

- **行号是 2026-12-08 的读数**，开工先自己量，按函数定位。
- 标「待复核」的条目来自 subagent 的分领域报告，主会话没有回读。开工第一步读代码确认，不成立就在 plan 里划掉并写明原因。
  标「已复核」的只核对了触发路径，没有运行。

| plan | 一句话 | 规模 | 确认程度 |
|---|---|---|---|
| **310** ✅ `/provider` 收成一份 | server 走的 driver 版漏了"目标模型声明的 effort"校验；解析与文案两份 | 小 | 已复核；`turn/start` 已定返回 `turn: null` |
| **311** ✅ 请求瘦身的 ReadSpan | 参数解析与 `read_file` 不一致，局部重读被判成"已被取代"；大 limit 溢出 | 小中 | 已复核 |
| **312** ✅ 调度器停摆 + 文件锁 | store 读失败一次后 worker 不再醒来；四份文件锁收成 std `File::lock`；CLI 私有存储整理 | 中 | 停摆为读代码推断；锁重复已核对 |
| **313** ✅ Windows 命令名解析 | 不找 `.cmd`/`.bat`（`npx` 起不来）；先查 cwd 再查 PATH | 小 | 已复核；已实现，Windows 实机待测 |
| **314** ✅ web HTML 转文本 | 任何 `<` 都当标签吞正文；截断误报非法字节；标签扫描两份 | 小 | 第 1 条已复核；4 条都已实现 |
| **315** ✅ 不受信文件读取防护 | 剪贴板文件无界读取；拖入路径转义；项目 SKILL.md/命令文件 FIFO 与超大文件 | 小中 | 1、3 已复核；已实现，真实终端拖拽待实测 |
| **316** ✅ server 协议与读循环 | 未匹配响应回了带 id 的错误；resume/fork 阻塞读循环；投影线性扫描；拷贝与重复 | 中 | 第 1 条已复核，其余待复核 |
| **317** ✅ MCP | OAuth 回调被杂散连接打断；错误体无界未脱敏；HTTP 丢通知；双 Authorization；SSE 分帧器共享 | 中大 | 已复核；HTTP 保持不支持服务器通知 |
| **318** ✅ codemode | `performance.now()` 漏拦；根级调用被全局计数器误拒；meta 转义 | 小 | 四条都已实现；时钟由运行时禁用，根级拒绝为有意限制；复审修旧 run 失效与代理对 |
| **319** ✅ provider | Chat 轨按 pi 放宽（未知键、null、帧/choice/tool call 结构、finish_reason）；截断 helper；删 `thinking_signature` 旧 receipt 分支 | 小 | 已复核；推理回放拆到 324 |
| **320** ✅ 落盘失败提示 | `persist_into` 直接 `eprintln!` 打乱 TUI，改经 Ui；结构化回合终止行；spill 多次遍历 | 小中 | 已复核；已实现 |
| **321** ✅ core 死代码与 helper | 零调用 / 仅测试用的公开函数（含 `run_compaction` 兼容包装）；私有目录、文案、plural、有界读取、后台收尾等重复 | 中 | 调用点已脚本 + grep 核对 |
| **322** ✅ memory 收尾与过期注释 | 正文 `\r\r` 丢空行；工具阻塞 worker；重复检查与格式；七处过期注释 | 小 | 已复核 |
| **323** ✅ 补扫未覆盖模块（只读） | shell/sandbox/bash 后台/子代理/codemode、CLI 与 TUI 主体等未逐行读的部分；分 6 批，第 1 批 → 325，第 2 批 → 326，第 3 批 → 327，第 4 批 → 328，第 5 批 → 329，第 6 批 → 330；附带的流式测量移到 331 | 大，分批 | 批次表见 plan 323 |
| **324** ✅ Chat 推理回放 | 把 Chat 推理从只进 transcript 改成同路由回放（pi 模式）；319 只做宽松解析 | 中 | 已复核；由 319 拆分 |
| **325** ✅ shell 分析与只读判定 | 严格分析把源码拼写当 argv（`find . \-delete` 判只读）；`sed -n 1p -e…`、`uniq` 误判只读；`>&FILE` 不进写目标；zsh `noglob`/`=cmd` 与 `doas` 漏过 deny；`--opt=.env` 不查 | 中 | 323 第 1 批；已完成，见 plan 325 完成记录 |
| **326** ✅ 执行与沙箱 | macOS 沙箱整个 `~/Library/Caches` 可写，沙箱内写入可变成沙箱外执行（用户选保留默认 + 文档 + `writable_cache` 开关）；Windows 调试路径补 `_NO_DEBUG_HEAP=1` 并将进程树创建移入阻塞任务；拒绝分类去掉路径与词边界误判；stderr 截头补标记与换行；`auto_allow` 不变式 | 小中 | 323 第 2 批；已完成，见 plan 326 完成记录；Windows 未实测 |
| **327** ✅ agent 类工具 | 后台 workflow 沿用发起回合的 stop；被 No 停掉的子 agent 结果写进 journal、恢复时重放；Windows run 锁崩溃后不释放；两份子 agent 准备逻辑重复 | 小中 | 323 第 3 批；已完成，见 plan 327 完成记录；Windows 未实测 |
| **328** ✅ 文件、项目与会话 | glob 工具把模式按空白拆开，路径带空格找不到；`edit_file` 最近匹配无种子时偏向文件开头；skill `allowed-tools` 映射缺项；rewind 的 fork 先进会话目录再拿租约；notebook 写回格式与 nbformat 不同 | 小 | 323 第 4 批；已完成，见 plan 328 完成记录；notebook 按参考产品保持现状；顺带更正 327 第 1.4 节 |
| **329** ✅ CLI | `--fork` 不校验来源、给副本盖当前格式版本，恢复失败留下孤儿文件；`app-server --mock` 每回合只回「mock exhausted」；启动只查初始 provider 的 effort；plan 172 遗留的环境变量注释；两处代码注释写了闭源坐标 | 小 | 323 第 5 批；已完成，见 plan 329 完成记录；1.1 随 328 完成，1.2 定每线程跑演示脚本，1.5 历史 docs 保留；顺带更正 328 第 2 节 |
| **330** ✅ TUI | 问答面板从不显示选项 preview；「命令等回合结束再执行」提示空闲时也出现；`@` 补全的非 ASCII/括号/空格路径 core 附不上；rewind 后 footer 上下文占用不刷新 | 小 | 323 第 6 批；已完成，1.3 共用结束规则并过滤菜单，1.5 与第 2 节整理一并落地；流式测量见 331 |
| **331** ✅ TUI 流式帧耗时 | 流式回答每帧对全文重新解析（停在未闭合代码块时一帧最多 4 遍） | 小 | 由 323 的附带项拆出；已完成，实测越线，按被解析的文本缓存并省掉一遍高亮，数字见 plan 331 |

- **建议顺序**：先做错漏 310、311、313、315、320，再做 312、314、316、317、318；319 已定按 pi 宽松解析，
  323 六批已扫完；321、322 是整理，可穿插；324 是 319 拆出的推理回放，排在 319 之后。
  325 是 323 第 1 批的发现，1.1–1.4 会让会写文件的命令被判为只读或漏过写目标，建议先于后续补扫批次实现。
  326 是第 2 批的发现，1.1 先问用户选方案；它和 325 都碰权限与沙箱，串行做。
  327 是第 3 批的发现，1.1、1.2 都改子 agent 与 journal 路径，放在一个会话里做。
  328 是第 4 批的发现，各条互不相干，都是小改；rewind 改走暂存 fork 时和第 2 节的合并一起做。
  329 是第 5 批的发现；1.1（CLI `--fork`）和 328 第 2、3 节（rewind）都是把 fork 改走暂存路径，放在一个会话里做。
  330 是第 6 批的发现；1.1、1.2 是独立的小改，可以先做；1.3 同时改 core 的提及提取和 TUI 菜单，先定方向。
  331 是从 323 拆出的流式测量，已测量并加缓存，收尾。
- **同文件的条目不要并行**：
  - 317 与 plan 291–294、299 均已收尾；后续再改 `mcp/` 时仍串行；
  - 312 改 `cli/src/private_store/`，321 的文案收拢改调用它的 `cli/src/project_store.rs`，相邻，串行更稳；
  - 320、321、322 都碰 `core/src/agent.rs`、`history.rs`、`memory.rs`，串行做。
- 收尾：plan 文件状态改 ✅，本表该行 plan 号后加 ✅。

## 〇⁸、veriDSH 分析：plan 332、333（2026-12-25 立）

来源：用户要求分析 `refs/veriDSH` 有什么可借鉴。332、333 都已完成。grep/glob 漏报读不了的目录、
MCP 会话失效只认 404 这两条已在当天直接修完，没有 plan；其余候选写在 plan 332「不做」一节。

| plan | 一句话 | 规模 | 确认程度 |
|---|---|---|---|
| **332** ✅ 取消后的工具结果 | Ctrl+C 后，没执行的和可能已生效的调用都只回 `interrupted`，模型分不清；顺带修取消与完成同时到达时的随机选择 | 小 | 已完成；文案已用真实模型小样本量过 |
| **333** ✅ 单个调用的事件顺序穷举 | 停止、取消、审批、超时、完成的判定散在 `dispatch.rs` 几处；抽成一份生产与测试共用的判定逻辑，用普通测试走遍所有顺序 | 中 | 已完成；审批通过后、开始执行前收到停止仍会执行的窗口已复现并修掉 |

## 〇⁹、对照外部进展：plan 334、335（2026-12-29 立）

来源：对照 Claude Code 与 Codex 近期进展，用户同意先做 `/goal`；自动审批和 Linux 沙箱用户定先不做，没有立 plan。

| plan | 一句话 | 规模 | 确认程度 |
|---|---|---|---|
| **334** `/goal` | 每轮结束后由 kloop 跑检查命令（没有命令时用独立模型）判断，没达成就自动再开一轮 | 中，分三片 | 第 1 片检查命令、第 2 片模型判断 ✅；小规模真实模型验收已过；第 3 片的状态行与通知、恢复会话 ✅，headless、token 上限待实现 |
| **335** MCP 新版协议 | 只支持 2026-07-28 版的服务器取消了握手，kloop 连不上；另有 OAuth `iss` 校验 | 中，分两片 | ✅ 两片都完成；本机官方 SDK 服务器、公开的旧版服务器与真实 OAuth 登录都已验 |

## 一、已拍板的架构决定(P0,2026-07-09)

1. 编辑工具用 Edit(old_string/new_string)形态,不迁就 apply_patch(实测 gpt-5.4-mini 都能首试用对)。
2. 目标模型双轨:Claude(sonnet-5)为主、OpenAI-compat 为副。
3. 对 codex 上游只保持"可跟随性",不追求可合并。

## 能力清单与实现教训

见 `docs/plan/CAPABILITIES.md` 与 `docs/plan/LESSONS.md`（原本的「一」节后半与「三」节）。
