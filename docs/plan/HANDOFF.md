# HANDOFF — 当前状态与会话交接

**验证约定更新（2026-11-06 用户定）**：`make check` 耗时过长，尽量不跑，已取消每次
提交必须全绿的规定。不改代码时不编译、不跑测试；代码修改优先最小必要的局部验证，
完整检查只在明确要求或有具体覆盖缺口时执行，详见根 `AGENTS.md`。历史条目中的全量
验证记录保留为当时事实，不代表当前提交要求。配置文件注释使用英文。教训 351。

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

**前台 Bash 沙箱拒绝去重卡顿修复（2026-12-04）**。监听时逐行解析，用保序的哈希集合按操作与路径去重。
超过 256 条不同写拒绝即结束读取并报告超限，保留首条证据，沿用无法提议目录时的审批流程。教训 464。

**Plan 304 ✅：任务结束或等审批时提醒（2026-12-04）**。TUI 启用焦点上报（CSI 1004），
未报告焦点按失焦处理。终端失焦时，真实模型轮次结束（完成/失败/轮数上限）或出现待处理的审批、提问
会发提醒。用户 Esc/Ctrl+C 中断或按 No 结束的不发。文本只带类别，不带命令原文。
`[tui] notification` 支持 `auto`/`bell`/`osc9`/`osc99`/`osc777`/`off`：auto 对 iTerm2/WezTerm/Warp
用 OSC 9，kitty 用 OSC 99，Ghostty/foot/urxvt 用 OSC 777，其余 BEL；tmux 里的 OSC 走 DCS
passthrough。`auto` 启动时检查当前 pane 的有效 `allow-passthrough`，只有 `all` 才自动选 OSC，其余回退 BEL。
tab 状态用 iTerm2 OSC 21337 + 跨终端 OSC 7501，显示 Working/Waiting/Done/Error，退出时清除。
`[tui] tab_status = false` 可关。焦点由输入线程单独发布，UI 在批量处理 agent 事件后读取。等待提醒取
当前有效队首，一批一次。worker 区分真实模型轮次与只清除忙碌状态的操作，自动唤醒和 slash skill 的真实轮次也会报完成。
kitty 通知 id 用进程 id。首次实现及第一轮修正通过
`cargo test -p kloop-tui --lib` 400 项（其中 notify 14 项）、CLI `startup::tests` 26 项、
`cargo fmt --check`、两个 crate 的 clippy 通过（只余 core/mcp 既有 warning）；未跑 `make check`、
parity、真实 API，真实终端人工验收未做。第二轮修正通过 TUI 单测 404 项和 CLI PTY 两项，并修正全局配置入口
对 `[tui]` 的识别。真实 tmux 和桌面通知待验收。教训 463。

**Plan 302 ✅：Responses 推理回放丢弃诊断（2026-12-04）**。从已验证的 completed/incomplete 终态按原因计数，
跳过 `turn_boundary` 和格式错误的条目，未知原因记 `other`。有计数时只写会话 JSONL 的
`responses_reasoning_removals` 行。采样、压缩和回退摘要都覆盖，缺少用量也能记录。教训 461。

**Plan 301 第一阶段（2026-12-04）**。708 份本机会话有 82 次已落盘的成功压缩（根 61、子 21）。
52 次根会话压缩紧接工具结果，且在下一个输入或终态前继续采样。工具结果到摘要用量落盘的间隔
P50 为 172.6 秒、P90 为 378.6 秒。日志缺摘要起点和触发方式，只能用落盘间隔估计耗时上界。
11 月以来只有一次根会话压缩标记。设计已写进 plan，用户决定暂缓本地计时和后台压缩。教训 460。

**Plan 299 ✅：SSE 解析认单独的 CR 换行（2026-12-03）**：`provider`/`mcp` 两份同构解析器各改各的，
两处放同名同输入的测试向量，不引入跨 crate 依赖。帧分隔把 LF、CRLF、单独 CR 都当行结束符，任意两个
连续结束符即空行收帧（`\r\r`、`\r\n\n`、`\n\r\n`、`\r\n\r` 等都成立）。缓冲末尾的 CR 只有在
它是**第一个**结束符时才必须等下一字节（可能补成 CRLF 的一半）；它若已是第二个结束符，两种解释下帧都
完整，直接收帧，之后补来的 LF 落成下一帧行首空行。行切分不再用 `str::lines`，按 `\r`/`\n` 切分并丢空段；
provider 的帧间空行跳过同步认单独 CR，扫描回退 2 字节仍够覆盖跨界 CR；`finish` 在 EOF 把全为行结束符的
残留当尾部空行收掉，未完成帧仍按原分类报错。验证：`cargo test -p kloop-provider --lib sse`（19 项）、
`cargo test -p kloop-mcp --lib sse`、两个 crate 的 `--lib` 全量（68 / 82 项）与
`cargo fmt --all -- --check` 通过；未跑 `make check`、parity、真实 API。教训 454。

**Plan 299 复审修正（2026-12-03）**：帧上限的分块依赖修掉了：`provider` 原来按含空行分隔符的
长度判 1 MiB，而分隔符在跨块时可能只消费 3/4 字节，同一帧结果不一；`frame_end` 现在返回帧内容
结束位置，只按内容判上限，未完成帧的残留上限也剔除末尾行结束符。`mcp` 在 `\r` 处收帧后补来的 `\n` 原来留在下一帧前面，被算进 8 MiB
未完成帧预算；现在帧前空行统一丢弃。`mcp` 每帧 `drain` 一次的二次搬移改成消费游标、每块一次
`drain`，重扫下标夹在游标之后，避免重复识别已消费的分隔符。验证：两个 crate `--lib` 全量
（69 / 84 项）与 fmt 通过；未跑 `make check`、parity、真实 API。教训 455。

**Plan 299 复审修正（第二轮，2026-12-03）**：MCP 的 8 MiB 未完成帧检查也改为按内容计：
`buffered_len` 换成 `buffered_content_len`，剔除末尾行结束符，避免帧内容恰好 8 MiB 时因分隔符
跨块被判超限；HTTP 检查与解析器导出同一口径。验证：`kloop-provider --lib` 69 项、
`kloop-mcp --lib` 85 项、fmt 通过；未跑 `make check`、parity、真实 API。教训 455。

**Plan 299 复审修正（第三轮，2026-12-03）**：MCP 的完整帧也要在消费前按内容验 8 MiB，否则
内容 8 MiB+1、data 在预算内的帧会因分隔符是否同块到达而一边通过一边被拒。`SseParser::feed`
改为 `Result<Vec<String>, usize>`，完整帧按 `content_end - consumed` 判上限；HTTP 把 `Err`
映射成同一条 wire-limit 错误，未完成帧仍用 `buffered_content_len`。验证：`kloop-provider --lib`
69 项、`kloop-mcp --lib` 86 项、fmt 通过；未跑 `make check`、parity、真实 API。

**Plan 296 ✅：中文后面的 @ 也算文件提及（2026-12-02）**：补全与正文注入共用
`kloop_core::mention::starts_mention`。紧邻 `@` 的非 ASCII 字母数字触发线性回扫。紧接 ASCII 字母数字的
常见连接词和「的」字短语按正文分隔，因此 `请看@Makefile和@b.rs` 和 `macOS/Linux的@a.rs` 能识别。
其余情况连同 `-`、`_`、`+` 一起回看，遇到 `/`、`\`、`@` 时保留 `assets/logo-图标@2x` 一类路径。
TUI 只对最后一个合法 `@` 判闭合。CJK 句读结束查询，文件名中的句读可在模糊查询中跳过。路径中的成对括号
和撇号可参与查询。正文注入的路径仍取 ASCII 字符。教训 453。

**Plan 296 复审修正（2026-12-02）**：第一版只排除邮箱本地部分字符，等于放行所有其它 ASCII 符号，
`/@`、`\@`、`$@` 都成了边界；补全又只检查最后一个 `@`，`@packages/@scope/p` 会从第二个 `@` 开始替换，
`@icon@2x` 则直接关掉菜单。现在改成正文分隔符白名单，并在词内向前找最后一个合法 `@`；`starts_mention`
也先校验下标处确实是 `@`，不再依赖调用方保证边界。

**Plan 296 复审修正（第二轮，2026-12-02）**：非 ASCII 起点不能只看前一个字符，`assets/图标@2x.png`
会被拆出 `2x.png`；先改成要求 `@` 前的同一 token 只含非 ASCII 与开括号/引号。闭括号也不能全局结束
查询，否则 `@docs/部署说明（旧版）.md` 永远无法补全；于是按开符号配对，括号可嵌套。半角配对同时覆盖
`(@a.rs)`，修复旧菜单在 debounce 窗口内吞 Enter 的问题。`@@` 保留 TUI 的第一个 `@` 触发、第二个进入
查询，文档只在注入路径说它不匹配。

**Plan 296 复审修正（第三轮，2026-12-02）**：整 token 检查误杀了中英混排和同句多提及
（`用Rust写@src`、`请看@a.rs和@b.rs`）。改为非 ASCII 标点直接放行；非 ASCII 文字只回退连续文字段并检查
其前是否为 `/`、`\` 或 `@`，回扫因此有界。

**Plan 296 复审修正（第四轮，2026-12-02）**：字母段回退要覆盖 ASCII 字母，否则 `@logo图标@2x` 仍拆段；
同时先定位最后一个合法 `@` 再判闭合，避免第二个提及闭合后回退到第一个。该轮曾用后面的 `/` 或 `.`
保留 `你好，世界.md` 中的逗号。普通引号只在提及起于同种引号时闭合，
保住 `O'Brien.md`。

**Plan 296 复审修正（第五轮，2026-12-02）**：补上无后缀的连续提及、斜杠或邮箱后的中英混排，以及
连字符和下划线后的中文文件名。起点使用有限的正文后缀规则，成本是相同拼写的正文与文件名仍存在歧义。
句读后面的路径、方法名和版本号会让旧查询复活，因此去掉后缀探测。模糊匹配支持带句读的文件名，选中后
插入完整路径，无后缀的带句读文件也可用同样方式补全。core 14 项、TUI 21 项定向测试与修改文件的格式检查通过。

**Plan 296 文档补充（2026-12-02）**：`。，、；：！？…～` 结束当前查询，同一查询的后续字符不会让它重开；
新的合法 `@` 仍能触发补全，例如 `@a.rs，@b.rs` 的第二个。补全含这些句读的文件名时，在模糊查询里跳过
它们。连接词/「的」与路径同形时按正文优先，彻底区分需要显式转义，当前规则不提供。正文里的
`assets/Makefile和@2x.md` 会被提取为 `2x.md`，如果工作目录下该文件存在、权限允许且能读出文本，内容会
误附进提示。

**Plan 295 ✅：粘贴图片路径不再卡住回车（2026-12-02）**：用户确认不合规路径照普通文本保留并给 note。
`load_image_paste` 不再 `std::fs::read`：Unix 用 `O_NONBLOCK` 打开同一描述符再 `fstat`，Windows 先看
metadata；只接受普通文件、上限沿用 `kloop_core::image::MAX_IMAGE_BYTES`（5 MiB），读取再 `take(limit + 1)`
兜底。拒绝分三类：`NotAnImage` 静默当文本（原行为），`NotRegularFile`/`TooLarge` 各带一条 note；三类都
立即返回，`settle_paste` 随后放行等待中的回车。验证：`cargo test -p kloop-tui --lib paste` 21 项、
`oversized_image`、`regular_png` 与 `cargo clippy -p kloop-tui --lib --tests -- -D warnings` 通过；
未跑 `make check`、parity、真实 API。教训 449。

**Plan 295 复审修正（2026-12-02）**：Windows 分支确实在检查前就 `File::open` 了，现在 metadata 先判
普通文件与大小、打开后再对同一句柄复核；Unix 的 open 失败路径补 stat 分类，目录和域套接字不再静默。
`TooLarge.bytes` 改为 `Option<u64>`，读取兜底触发时重新 `fstat`，虚拟文件不再报 `limit + 1` 当真实大小；
读取容量留出 EOF 探测位。阻塞探测整体套 10 秒 deadline：超时路径当文本、给 note、放行回车，迟到结果随
`JoinHandle` 丢弃；线程本身不能取消，已写进 DESIGN。草稿 generation 已变化时不再叠加图片原因 note。
测试改为 100 MiB 稀疏文件、`read_bounded` 游标断言、目录/Unix socket/超时用例（`paste` 24 项）。
Ctrl+V 的 `file_list` 无界读仍未修，另开。教训 450。

**Plan 295 复审修正（第二轮，2026-12-02）**：图片探测加独立并发名额（4 个），名额由阻塞闭包持有到读取
真正返回；名额满时不再 spawn/排队，直接当文本并给 `Busy` note，避免失联挂载占满共享 blocking pool。
`App::paste_text_at_reservation` 改为返回 `PastedText { command, landing }`，note 按实际落地结果给：
`Visible`/`Stashed` 报图片原因，只有 `Gone` 且 generation 已变才报“未插入”，翻历史不再误报。超时测试改为
闭包启动信号 + channel 阻塞，不再和固定延迟赛跑；新增名额耗尽用例，100 MiB 用例直接断言打开句柄的游标仍为
0。验证：`cargo test -p kloop-tui --lib` 366 项、clippy 与 fmt 通过；未跑 `make check`、parity、真实 API。
教训 451。

**Plan 295 超时提交回归（2026-12-02）**：测试向 TUI 注入受控的阻塞探测，按回车后等待超时消息，
断言原路径作为纯文本提交且转录区显示提示。测试有独立的 5 秒上限，超时断言退出时会释放夹具。
临时把探测超时延长到 20 秒，确认 5 秒后用例失败退出。粘贴用例 25 项通过，fmt 检查通过。教训 452。

**Plan 293 ✅：中断 MCP 工具调用时通知服务器取消（2026-12-01）**：放弃请求时发
`notifications/cancelled`，`reason` 区分调用方中断与超时。stdio 用请求的在飞标记判断是否真的还没应答：
reader 路由响应时先把 id 从 pending 表移除，所以 `Drop` 里 `remove` 返回 `None` 就是正常完成、返回
`Some` 才是被放弃。只有整帧写完（`WriteProgress.sent`）才发取消：排队未写不写任何东西，写了一半由
`write_line_before` 内的持锁 RAII 守卫关闭 transport；通知在独立 task 里等写锁（有界），并发取消能各自发出，
写失败/超时关闭 transport（`initialize` 不发）。HTTP 在真正 `send` 前武装 `CancelState`，取消 POST 先用
发送时的 bearer，收到 401 才用会话当前内存 token 重试一次（要求凭据身份未变，见下；不触发刷新）；
drop 或整体超时时起独立 POST，5 秒上限、调用方不等；超时从 `Attempt::Fatal` 拆成
`Attempt::Timeout`/`PostError::Timeout`，避免靠错误文本判断原因。回归：`kloop-mcp` lib 74 项、
`tests/client.rs` 17 项，fmt 通过；未跑 `make check`、parity、真实 API。教训 436、437、438、439、440、441、442。

**Plan 293 复审修正（2026-12-01）**：第一版在写锁与“是否已发出”上判断过早。现在 stdio 用整帧标志
（`WriteProgress.sent`）：排队时中断不出声、写半帧则关闭、只有整帧写出才取消；取消 task 不再 `try_lock`
（并发中断会互相撞锁丢通知），改为有界等锁，拿到锁后先看 health，已关闭就不写。`write_line_before` 拿到写锁
后也重新检查 health；reader 在写 refusal 前同样检查。HTTP 把 `CancelGuard` 的提前武装改为 `CancelState`：
只在 `send()` 到收到回复之间 active，因此 token 刷新、401 重放和退避期间丢弃不会发幽灵取消，取消路径也不会
触发刷新/落盘/告警或在关停时被吞掉。补齐测试：HTTP 完成用例等待后再断言无取消，取消 POST 断言
session/协议版本/Authorization；stdio 增加取消写失败进 `Closed(WriteFailed)` 与“排队时放弃不写任何帧”两个
用例，完成用例在第二帧后等待并断言无尾随帧。

**Plan 293 复审修正（第二轮，2026-12-01）**：上一轮的半帧关闭仍是“先放写锁、后置 Closed”，排队者能在两步之间
拿到锁并通过 health 检查。现在 `write_line_before` 在持有 `writer` 后声明 `PartialWrite` RAII 守卫，报错、超时或
future 被 drop 都先在持锁状态下置 `Closed(WriteFailed)` 并 fail pending，再释放锁；`notify` 也走同一条路径。
reader 每读到一条消息先检查 health（服务端只发通知时也会退出），`write_refusal` 在 `try_lock` 之后再复查一次。
HTTP 取消 POST 改为读会话当前的内存 token（`current_access_token`，不触发刷新），能接上别的请求已经轮换的
凭据；非成功状态在读取响应体前就 disarm，429/503 的 body 卡住时中断不会再发取消。测试补：取消写失败断言是
第二次写触发关闭、多线程下三个并发取消全部送达、长调用跨 token 轮换后取消用新 bearer。

**Plan 293 复审修正（第三轮，2026-12-01）**：拒绝响应也走持锁关闭——`write_refusal` 现在也复用
`PartialWrite`，请求/通知、取消、拒绝三条写入路径共享“失败先关链、再放锁”。HTTP 的非 2xx 不再一律提前
disarm：只有确定被拒的 4xx 与 429/503 在读 body 前撤销，408 与其它 5xx（含 504）保持 armed 到 body 读完，
避免上游仍在执行时因 body 卡住而丢掉取消。取消凭据再加一层判断：`OAuthSession` 增加
`adoption_revision`（整份凭据从共享存储被采纳时递增），在途请求只有在会话没发生过这种整份替换时才使用
当前 token，重新登录换了账号的取消仍用发送时的 bearer 和原会话 ID。测试：换账号后取消保留旧 bearer。
（这套 revision 判断在第四轮被替换，见下。）

**Plan 293 复审修正（第四轮，2026-12-01）**：`adoption_revision` 的两步读取仍有 TOCTOU，而且无法区分
“同账号的跨进程刷新”（也应使用新 token）与“换账号登录”（应保留旧 bearer）。改成不需要身份判定的顺序：
取消 POST 先用**发送时实际使用的 bearer**（它一定属于该 MCP 会话的账号），仅当服务器回 401 时再用会话
当前内存 token 重试一次，两个请求共享 5 秒预算。这样同账号轮换/跨进程刷新在旧 token 失效后会走到新 token，
换账号时旧 token 仍有效则直接成功、不会把新账号 token 先发出去；代价是旧 token 已被吊销时仍会 fallback
一次（服务器拒绝即可）。测试：本地轮换与共享存储采纳两条 401 回退路径，以及换账号不先用新 token。

**Plan 293 复审修正（第六轮，2026-12-01）**：加 `credential_id` 让旧存储文件整份解析失败，而登录的保存
路径也要先读同一份文件，结果旧文件会挡住所有服务器的重新登录。现在 `save` 走 `read_for_save`：外层结构
仍可解析时逐条抢救，只丢掉解析不了的那一条，其它服务器仍可恢复的凭据保留并随新文件写回；整份 JSON 或
credential map 都坏了才当作空存储并提示。请求路径的读取仍照常报错。回归测试覆盖旧格式整份失效，以及
“一条 `expires_at` 类型错误、另一条完好”的重登录保留。另外把“刷新在 401 期间完成”的用例从 100ms 固定
延迟改成事件同步：mock 的 401 先发信号、阻塞等测试放行，测试收到信号后完成刷新再放行，避免高负载下正确
实现也偶发失败。

**Plan 292 ✅：MCP 登录只打开 HTTP(S) 授权地址（2026-12-01）**：用户定「允许非 loopback 明文 http」，
所以只按 scheme 收口：`authorization_endpoint`、`token_endpoint`、`registration_endpoint` 在 discovery
读到后必须是 `http`/`https`，`file:`/`smb:`/`javascript:`/自定义 scheme 直接失败并写明字段与 scheme，
不回显 URL；元数据完整但端点非法时直接失败，不退回其它 well-known 变体。浏览器的启动命令由同一个入口校验 scheme，并交给系统解析后的 URL
而不是原始串。回归：`kloop-mcp` lib 63 项、CLI `mcp_auth` 20 项（解析原因用例在恢复旧的 `.with_context` 写法时实测变红）；fmt 通过；未跑 `make check`、
parity、真实 API。教训 435。

**Plan 308 ✅（2026-11-30）**：macOS Plan 前台 Bash 使用专用只读 Seatbelt 判决，保留凭据和
私有状态读保护，清空可写根与写拒绝清单，封住回环网络与全部 Mach lookup／register（实测全禁下
`whoami`/`id` 正常返回，无需白名单），只重新允许 `/dev/null` 的丢弃写。已配置工作区沙箱但
Seatbelt 探针不可应用时直接 fail-closed 拒绝，仅无工作区沙箱时走静态只读判定；提示只跟随已判定
的沙箱拒绝，后台分支另有执行层守卫。重定向写判定统一走 `shell::redirect_write`。Glob 细化搜索根
错误，空结果提供限量的忽略规则诊断（含根最多 4096 项）。沙箱外相关回归 422 过，1 个本地会话语料
用例按原标记忽略（全部真实 Seatbelt 用例实跑通过）。教训 431、432。

**Plan 291 ✅：MCP OAuth 刷新取消安全与多会话协调（2026-11-30）**：用户选推荐项，实现时把「存储文件锁跨网络
请求」拆成 per-credential 刷新锁加短暂的存储锁——`mcp-oauth-refresh-<hash>.lock` 持有整个刷新事务，
`mcp-oauth.lock` 包每次读和读改写，所以重新登录不会被最长 30 秒的刷新挡住，刷新被拒后也能采用期间写入的新凭据。
`kloop-mcp` 新增 `OAuthCredential`/`RefreshOutcome`/`TokenStore`/`RefreshLock`（条件写入）：刷新前在刷新锁下重读，
存储里的凭据与上次已落盘基线不同就整体采纳（含 `client_id` 与 `token_endpoint`）；若采纳凭据已临近过期则持锁直接续刷，
401 路径仅采纳磁盘凭据且重放仍 401 时再给一次真实刷新；刷新与落盘在独立 task 里，调用方取消不再丢轮换后的 token；
lifecycle 关停一开始就对全部 session 置位 `shutting_down`，阻止排队任务在关闭 transport 期间发新 POST。
置位和启动、登记刷新任务共用同一把锁，关完 transport 后在 5 秒共享预算内等已发出的刷新落盘。
条目被删除（logout）不复活；落盘失败保留内存 token 且不推进磁盘基线
（本进程不回滚旧盘并可自愈），警告经 `NoteSink` 走 `eprint_note` 或 TUI transcript（TUI 退出经 `NoteSinkReset` 自动复位回 stderr）。
回归：`kloop-mcp` 57 项、CLI `mcp` 48 项（第三轮新增关停顺序用例）；clippy 第二轮通过、fmt 第三轮通过；
未跑 `make check`、parity、真实 API。教训 434。

**Plan 290 ✅：seatbelt 显式拒绝两个能改文件的 fcntl（2026-11-30）**：先实测确认 kloop 的 profile 挡不住——
`F_MAKECOMPRESSED`（80）在只读策略下通过只读描述符返回 0。`(deny system-fcntl (fcntl-command 80 110))`
作为独立 section 跟在 base policy 后，每条 profile 都带（kloop 没有全盘可写的沙箱模式，bypass 不套 profile，
所以上游那个“非全盘可写”条件在这里恒成立）。真实 seatbelt 用例重执行测试二进制自身：canary 在 `.git/hooks`
（工作区写策略下本来也写不进去）、donor 预分配 EOF 外 extent；只读与工作区写两种策略下两个 fcntl 都返回
`EPERM`、内容与元数据不变，普通读与工作区写照常。沙箱外实跑红→绿；profile 形状与 tag 变换单元用例通过。
立项时的“打扰面”评估：80 连公开 SDK 都没有，110 只用于搬运 extent，Apple 的 `cp` 走 clonefile/fcopyfile、
`mv` 只在 Xsan 用 `F_PREALLOCATE`，日常命令不会因此变成审批提示。教训 433。
**同日复审修正**：`child_args` 重复传了测试二进制路径（`seatbelt_prefix` 已放 program），libtest 把多余位置
参数当过滤器才碰巧通过；canary 与 receiver 移到 `workspace/.git/hooks`（donor 仍在 `workspace/donor`，由可写的
donor 向受保护的 receiver 搬运），子进程断言两者普通写 `EPERM`；阳性对照并在拒绝用例里（不是独立 `#[test]`，
单独重跑也会先验归因）并走与其他真实 seatbelt 用例相同的门禁（子进程继承外层沙箱，新版 kloop 自己就会拒绝
这两个命令，不加门禁会让自举时的普通 `cargo test` 变红并触发升级提示）。只读描述符一组本机实测返回 0，且只
断言“不是 `EPERM`”（未来内核改成 `EBADF`/`EACCES` 不会误红），EPERM 才能归因给规则；真实用例与 profile 解析
用例改用带 tag 的 profile。带 tag 的沙箱内用例已在沙箱外实跑通过（含合并后的两组阳性对照）；修复前无 tag
版本曾红→绿；`classify_logged` 不识别 `system-fcntl`，留作已知限制：归成 write 会弹一个解除不了这条拒绝的
目录授权，而同一次运行里有已分类的目录写/网络/读拒绝时，日志分类优先于输出文本，仍可能先请求一个无效授权。

**Plan 289 ✅：沙箱里写不动的 git 指针（2026-11-20）**：A+B 都做（用户定「尽量不打扰用户」：B 不新增询问，
`core.hooksPath` 指向被跟踪目录不保护）。A 把 `.git/commondir`、`.git/config.worktree`、文件形态的 `.git`
加入只读清单；子模块与 linked worktree 按 SBPL regex 匹配 `config`/`config.worktree`/`commondir`/`hooks`、
worktree 的 `commondir`/`gitdir`/`config.worktree`，并额外固定 modules/worktrees 目录及其直接子项——否则
换成符号链接后 seatbelt 按物理落点匹配，文件名保护落到别处。已有模块目录内仍可写，子模块里 `git add`/`commit`
照常；`git submodule add/init`、`git worktree add/remove` 在沙箱里走升级。B：`git::read_command` 固定
`--no-optional-locks`、`-c core.fsmonitor=false`、`-c log.showSignature=false`，可用时整条放进无写根的
只读 profile（空可写根不再生成 `(allow file-write*)`），`git_info`/`inspect_changes`/`branch` 改用它；外层
已有沙箱时退回硬化参数。四个向量都在一次性仓库实测成立；真实 seatbelt 用例在沙箱外通过（四个指针写入被拒、
worktree `.git` 内容不变、commit/branch 照常），B 的子模块 fsmonitor 回归也在真实只读 profile 下通过。
kloop-core sandbox 27、git 5、worktree 23、tools::bash 85、permissions 233 项过；fmt、clippy、workspace
check 干净；未跑全量 `make check`、parity、真实 API。教训 425。
**当晚复审修正**：子模块工作目录里的 `.git` 指针（父仓库 `status` 会读）也保护，限定普通文件/符号链接，
目录留着让 `clone`/`init` 能用；只读 git 的 profile 补上 Bash 的凭据/私有状态读拒绝，并允许写 `$TMPDIR` 与
仓库 `lfs` 目录（LFS 的 required 过滤器要临时文件）；多级子模块名 `vendor/lib` 与“显式可写根落在 `.git/modules`
里”两个漏配改为 profile 级 deny（modules 下目录不能 rename/unlink、符号链接不能新建）；fsmonitor 标记改到可写的
`$TMPDIR`，缺席才真的说明钩子没跑；`read_only_policy` 只在 macOS/测试编译。真实 seatbelt 用例与 LFS 回归在沙箱外
通过；sandbox 29、git 7 项过。教训 426。
**第二次复审修正（2026-11-23，用户定仍按「尽量不打扰用户」）**：实测上一版的子模块 `.git` 指针保护能被绕过——
沙箱里 `git init` 一个子目录、改它的 config、往 index 加一条 gitlink，父仓库 `git status` 就执行它的 fsmonitor；
要堵只能连工作区里的 `init`/`clone` 一起拒。于是撤掉任意深度的 `.git` 指针规则与嵌套仓库的 modules/worktrees
规则（它们只让递归 clone、删带子模块的检出走升级），只认每个根自己的 `.git`，DESIGN 写明不覆盖范围；modules
下目录的 unlink 守卫放过 Git 状态目录（`rebase-merge`/`sequencer`/`refs`/`objects` 等），子模块里 rebase 收尾
不再卡住；只读 profile 的 `$TMPDIR` 补上规范写法（只放 `/var/…` 字面写法时 seatbelt 根本不放行，上一版的
fsmonitor 回归因此仍无证明力）。教训 427。
**第三次复审修正（同日，用户同意）**：上一版给 modules 目录守卫加的状态目录豁免按任意深度匹配，模块目录本身（`vendor/objects`）也被放行，可整个换成自带 config 的目录；而子模块 `.git` 指针已可写，一步就能换 gitdir，modules 的目录守卫本就挡不住。撤掉 modules 下全部目录守卫与豁免，只留文件名规则（挡直白的原地改写，不是边界）；`.git/worktrees` 的目录项固定保留（kloop 清理托管 worktree 时读那里，`.kloop` 里的指针没有捷径；该理由第四次复审已更正）。教训 428。
**第四次复审修正（同日）**：`.kloop` 是指向可写根里别处的符号链接时，只排除字面写法挡不住经链接的写入（托管 worktree 指针、skills/commands）；现在把 `.kloop` 的落点（含悬空链接）也列为只读。worktree 边界的理由更正为 git 自己的“指回”校验 + admin 目录固定（实测换指针后 kloop 的 `worktree remove` 被 git 拒绝），前提是 `<root>/.git` 就是真正的 git 目录，DESIGN 写明。教训 429。
**第五次复审修正（同日）**：只保护 `.kloop` 的最终落点不够——悬空多级目标的缺失父目录能被建成链接、中间链接条目能被换掉，都会改道。新增 `kloop_link_chain` 逐分量解析，把链接条目、第一个缺失分量、最终落点都列为只读，已存在的普通目录由 `rename_guards` 固定。教训 429 补了一句。

**参考库复查与功能缺口立项：plan 289–307（2026-11-20，待实现）**：用户要求查参考库的最近提交，看 kloop 还有什么值得做。
fetch 了全部参考库（没有 pull，本地 HEAD 不动），看了 codex 09-11 到 11-12、pi 09-24 到 11-20、opencode 近两周、
grok-build 09-15 之后的同步，codewhale 与 deepseek-harness 从上次固定的提交起按关键词过了一遍（plan 289–303）。
随后按 `docs/capability-report.md` 的挂账与参考库的功能逐项核对缺口，用户选了四条（plan 304–307）。其中"压缩后
重注入"核对后发现主体早已由 plan 203 做完，plan 305 只补剩下的 skill 正文。批次表、顺序与冲突关系见「〇⁶」节，
看过但不做的结论见 `refs/README.md` 同日一节。最要紧的是 plan 289：沙箱里可写的
`.git/commondir` 和子模块 config，能让 kloop 开会话时在沙箱外跑的 `git status` 执行任意命令。git 那一侧已在
一次性仓库实测，kloop 那一侧是读代码得出的。本次只写文档，没改代码。教训 424。

**权限文件 `revision` 为 0 一律无效（2026-11-20）**：ff0bdba 审查的 P3。启动和 `--check-permissions` 都用加载结果
`revision == 0` 判断“没有文件”，加载器却接受手写的 `"revision": 0`，于是一份有规则的文件启动时照常生效、诊断却报
“没有记录”。按不考虑兼容的约定，加载器直接拒绝 0（`InvalidPolicyFile`，给通用修法），`revision == 0` 从此只表示没有
文件。补了加载器单元用例和 CLI 集成用例；project_store/启动用例 40 过，clippy、fmt 干净。

**`--check-permissions` 不再把“没有权限文件”报成有效（2026-11-20）**：f73962e 审查的 P3。快照 `revision` 为 0（项目目录
或文件不存在）时说明 “No permission policy is recorded for project <id>.”；显式给出的 ID 以状态 1 退出（多半抄错），
当前目录的项目以 0 退出；有效时也带上项目 ID。集成用例补上抄错的 ID 与修好后报有效两步；clippy、fmt 干净。

**权限文件诊断再修正（2026-11-20）**：警告改用 `kloop --check-permissions <project-id>` 直接定位项目，
从任意目录运行，省略 ID 时仍按当前目录解析。原生 Windows 路径只用于显示。JSON 错误仅在字段缺失或重复时
显示模式定义的字段名，未知键只显示类别和位置。

**8af9e90 审查的两条 P3 修正（2026-11-20）**：警告里的完整报告入口写成 `cd <工作目录> && kloop --check-permissions`
（命令按当前目录推断项目，在别处运行查的是另一个项目）；权限文件 JSON 读不进来时，说明只给位置和标识符样的字段名，
不再用 serde 原文——原文会引用出错的值，`allow` 被改成字符串或规则写成键时会把规则（连同命令里的密钥）打进警告和
`--check-permissions` 的输出。cli 单元 176 过；clippy、fmt、Windows 目标 clippy（kloop crate 非测试代码）干净。

**权限文件警告的第三轮复审修正（2026-11-20）**：Unix 用打开后确认身份的句柄判断权限位，发现阻塞条目
时只给该条目的修法。Windows 由加载器报告停在哪一级目录，只有安全读到了无效的文件内容才建议手改或删除。
TUI 给 40 行预览，`kloop --check-permissions` 在当前项目打印完整诊断并退出。

**权限文件警告的第二轮复审修正（2026-11-20）**：五条都成立，换了结构而不是再打补丁。规则非法时由加载器自己带回
修法（`InvalidRules`，同原因的条目合成一行 `entries 2–4, 7`），诊断不必再读文件；其余失败由新的
`private_store::inspect_private_file` 看现场，unix 上和加载器同一条路径（逐级持有目录句柄、`openat`/`statat` 不跟随、
文件 `O_NOFOLLOW | O_NONBLOCK` 后 `fstat` 确认），只是权限位过宽不停下——上级目录在检查中途被换成链接也只会报“那一级是
链接”（P2 ①），能走到普通文件时连同其中的非法规则一次列出。其它平台不走这一遍，只用加载器自己的错误（Windows 拒绝一切
重解析点，含 junction），避免第二个更宽松的读者去读重解析点（P2 ②、P3 junction）。`shell_path` 只在 unix 用 POSIX
写法，其它平台给原生路径（P3）。TUI 的警告不再设行数上限（P3：折行后仍会截，原生滚动历史同一渲染入口也看不到）。
Windows 目标 clippy（kloop crate，非测试代码）干净；同一命令加 `--all-targets` 会因 `context.rs` 测试用了只在 unix
声明的 dev 依赖 `tempfile` 编译失败，原 HEAD 上一样，未处理。cli 单元 174、TUI 库 358 过；fmt、clippy 干净。

**权限文件警告的复审修正（2026-11-20）**：六条都成立。（P1）`load_failure_fixes` 看现场时没守住加载时的不跟随、
不阻塞规则：权限文件是 FIFO 会挂住启动，是目录会被建议 `chmod 600`，上级目录是符号链接时会越过链接去读、去建议改
另一头。现在从存储根逐级 `symlink_metadata`，遇到符号链接或类型不对就只给针对那一级的修法并停；权限文件确认是普通
文件后才用 `O_NOFOLLOW | O_NONBLOCK` 打开读。（P2）`invalid_rule_reason` 先剥掉末尾 `)` 再认开头命令
（`sandbox_escalate(cd)` 认得出，缺右括号的单说语法问题）；`shell_path` 改白名单，白名单外整体加单引号。（P3）警告在
TUI 里的行数上限从 10 放到 40，提示改成单独一行 `file:`，每条修法不再重复路径、说明缩短；两处测试改用 `shell_path`
断言；`eprint_note` 插错位置导致 `main` 的文档注释挂到了它上面，已移回。新增 FIFO/目录/符号链接上级、路径加引号、
精确写法与缺括号、警告不截断的用例；cli 单元（project_store、启动警告）、core 规则、TUI note 用例过；fmt、clippy 干净。

**项目权限文件读不了时的警告看了就能改，而且醒目（2026-11-20）**：用户反映提示
"project permission policy contains credentials; restrict it to mode 0600" 看了不知道改哪、怎么改，颜色也和普通提示
一样暗。现在：提示以 `⚠ ` 开头（`kloop_core::event::warning_note`），TUI 黄色粗体不加括号，plain/headless 的
stderr 也是黄色粗体（统一走 cli 的 `eprint_note`）；内容是加载错误加逐条修法，修法由加载失败后再看一遍文件系统
得出——权限位过宽给 `chmod 600 <文件>`/`chmod 700 <目录>`，符号链接要换成普通文件，非法规则写明是 `allow` 的
第几条、为什么（`invalid_rule_reason`，不复述规则原文），都不是时给"手改或删除"。权限位错误的原文不再说
"contains credentials"（权限文件不含凭据），改为写出当前权限位和应有的权限位。启动时的"项目身份不可用""沙箱不可用"
也改成警告。验证：新增规则说明、修法、TUI 渲染三处用例，原有启动警告用例加断言；kloop-core 规则测试、TUI 库
358、cli 单元 171 过；fmt、clippy（core/cli/tui）、workspace check 干净。教训 423。

**不考虑兼容性（2026-11-20 用户定，已写入 `AGENTS.md`）**：落盘数据换格式、换语义时直接失效，不保留读取旧格式的
代码。据此：删掉 `AskReason::NoSandbox`；以“不论参数都只读”的命令开头的 `sandbox_escalate`（`cd`、`echo`……，
升级的键跳过只读段，永远命不中）和非规范写法的 `sandbox_write`（尾斜杠、`.`、`..`、`//`）改为解析错误。项目权限
文件里只要有一条非法规则，整份判为无效、本会话的项目授权停用并提示，删掉那条即可。plan 283 第十三节候选 1 随之了结。
kloop-core 库测试沙箱外 1487 过；clippy、workspace check 干净。

**Plan 287 第五轮复审修正（2026-11-20）**：`usable_write_grant` 改按 `OsStr` 精确比对物理落点，
带尾斜杠、`.` 或 `//` 的旧写授权按别名过滤并重新审批，不再把非规范字面量塞进 Seatbelt profile；
`proposed_write_dir` 解析父目录后补查 `target` 及物理条目 `target.join(name)` 的策略决定与改名保护；
Unix 路径写授权单测补齐 `#[cfg(unix)]`。

**Plan 287 同次写拒绝一并判断（2026-11-19）**：真实 Seatbelt 的单次改名记录一条源目录 unlink。
同一次 Bash 调用里再创建目标时，另有一条可通过目录授权解除的 create。授权提议现在要求覆盖同次
运行的全部写拒绝，任何一条无法解除就走完整升级。

**Plan 286、287 第四轮复审修正（2026-11-19）**：写能力以审批时核对的物理路径展示、保存和应用。
旧别名规则需重新确认真实目录。拒绝分类保留每条写操作的路径与类型，只有 unlink 检查改名保护。
临时目录检查保留解析过程中经过的目录项，包括符号链接和 `..` 之前经过的目录。

**Plan 287 第三轮复审修正（2026-11-19）**：两条 P2 都成立。记住的 `sandbox_write` 每次使用时再过一遍
`safe_to_grant`（目录后来变成指向家目录的链接时不再生效、不算已记住）；改名保护的祖先清单抽成 `rename_guards`，
profile 与 `SandboxPolicy::guards_rename` 共用，被拒路径本身被它固定时不提议授权。kloop-core 库测试沙箱外 1482 过；
fmt、clippy 干净。

**Plan 286 第三轮复审修正（2026-11-19）**：P3 成立。`$TMPDIR` 入口按原拼写的父目录物理解析（先经过链接再走 `..`），
不再先词法折叠 `..`。kloop-core 库测试沙箱外 1482 过（含同时修的 plan 287 第三轮）；fmt、clippy 干净。

**Plan 287 第二轮复审修正（2026-11-19）**：三条都成立。被拒路径本身也过策略判断（禁写目录自己被重命名时不再提议）；
授权检查拆成 `nameable_dir` 与 `safe_to_grant`，后者对候选目录的原拼写和解析后落点都判断（指向家目录或 `/` 的
链接不再混过去）；父目录只是写不成规则时仍可由缓存根覆盖。kloop-core 库测试沙箱外 1479 过；fmt、clippy 干净。

**Plan 286 第二轮复审修正（2026-11-19）**：两条 P3 都成立。临时根同时记下通向它的目录项的各种拼写，`$TMPDIR` 是
符号链接时删链接所在的上级目录不再豁免；`xargs`/`sudo`/`doas` 只在命令位置上认，名叫 `xargs` 的临时文件不再
取消豁免。kloop-core 库测试沙箱外 1479 过（含同时修的 plan 287 第二轮）；fmt、clippy 干净。教训 422。

**Plan 287 复审修正（2026-11-19）**：两条 P2 都成立。`grantable_write_dir` 按原拼写与解析后两种形式拒绝家目录及其
祖先（`$HOME` 经符号链接时，解析后的缓存根或父目录可能就是真实家目录）；`proposed_write_dir` 带上策略判断，先看
原始落点，父目录不能授权或已被策略决定时什么都不提议，缓存根本身被决定时退回父目录。kloop-core 库测试沙箱外
1475 过；fmt、clippy 干净。

**Plan 286 复审修正（2026-11-19）**：两条 P2 都成立。整条 argv 里有 `xargs` 时不豁免（它往后追加的操作数没参与
判断，`… | xargs rm -rf /tmp/x` 曾被放行）；操作数是工作区或任一临时根的本身或祖先时不豁免（工作区在临时目录里时
删它的上级、`$TMPDIR` 嵌在 `/tmp` 下时删 `$TMPDIR` 本身）。kloop-core 库测试沙箱外 1475 过；fmt、clippy 干净。

**Plan 288（已回退，2026-11-19）：`ps` 在沙箱里能跑的 profile 例外**：plan 283 第十三节候选 6。曾在 profile
里加 `(allow process-exec (literal "/bin/ps") (with no-sandbox))`，并对打印环境变量的 `ps` 加
`[process environment]` 检查。复审（P1）指出 exec 规则只认文件不认调用者，沙箱里所有后代进程都能借它出沙箱：
仓库脚本里的 `ps -E` 不经权限门就能读别的进程的环境变量。代码全部回退，`ps` 回到走整个脱沙箱。复审给的方向是
kloop 自己核对参数后用绝对路径在沙箱外启动 `/bin/ps`；2026-11-20 用户定不做（改动大、一周只问 1 次）。教训 421。

**Plan 287 ✅：写入被拒落在工具缓存里时提议整个缓存根（2026-11-19）**：plan 283 第十三节候选 5，用户选“上移到
缓存根”而不是默认可写。Go 模块缓存、Go telemetry、npm、cargo 的 `registry`/`git`、Maven、Gradle 的缓存里
被拒的写入，提议的是缓存根而不是只覆盖一个包的父目录；位置按 kloop 自己的环境变量（只认绝对值），根是家目录
的祖先或通不过授权检查时退回父目录。bash 与回放共用 `proposed_write_dir`。同一窗口回放 34 次不变（省的是之后
每个新依赖的询问）。kloop-core 库测试沙箱外 1472 过；fmt、clippy 干净；没有真实 seatbelt 端到端用例。

**Plan 283 第十三节候选 4（2026-11-19）**：系统拒绝文本（EPERM/EACCES/EROFS）只在报错的位置上才算证据：整行
就是它，或前面紧挨 `:`、引号、`]`、`(`，后面是行尾或 `:`、引号、`,`、`;`、`)`、` (`。原来以为文本是“日志丢事件”
时的兜底，数据显示这周真实的 4 次 `unclassified` 拒绝全靠它（setuid `ps`、Rust 的 EPERM），日志根本不记，所以
不能“日志无事件就不认文本”；误判的那次是 grep 带出来的注释，按形状排除。顺带让一个固定 `$TMPDIR` 夹具的
seatbelt 用例开跑前先删残留文件。kloop-core 库测试沙箱外 1469 全过；fmt、clippy 干净。教训 420。

**Plan 283 第十三节候选 3（2026-11-19）**：`KLOOP_REQUIRE_SEATBELT_TESTS` 的空值、`0`、`false`（不分大小写）
算没设置，kloop-core 与 PTY 测试支持模块的两份跳过 helper 同步改。起因是模型写 `=0` 想关掉要求，结果
真实 seatbelt 用例没跳过、撞上嵌套询问。kloop 沙箱 profile 内实测 `=0`/`=false` 跳过、`=1` 照旧真跑失败；
新增两个单元测试；fmt、clippy 干净。

**Plan 286 ✅：只删临时目录的 `rm` 不再当危险命令（2026-11-19）**：plan 283 第十三节候选 2。`rm` 的每个操作数
都是字面绝对路径、规范化后严格落在 `/tmp` 或 `$TMPDIR` 之内、不在工作区里、不是敏感路径时，不再问
`[destructive]`；临时根本身、glob/花括号、`..` 逃出、相对路径、操作数后跟选项、`sudo`/`doas`、变量、xargs、
循环绑定、指出临时目录的符号链接照旧问。`$TMPDIR` 是 `/`、家目录或其祖先时不算临时目录。同一窗口回放：
询问 44 → 34，危险命令 17 → 7。kloop-core 库测试第二遍 1467 全过（第一遍 8 个取消时序/worktree 用例在
负载下失败，单独重跑都过）；fmt、clippy 干净；没跑 `make check`。

**Plan 283 阶段 4 ✅：一周落盘数据复盘（2026-11-19）**：11-13 至 11-19 共 41 个根会话（kloop 16、业务仓库 23、
另一个项目 2），真实询问 39 次，中位 0 次，28 个会话零询问。无界（整个脱沙箱）9 次：输出里引用的
"Operation not permitted"被当成拒绝、`KLOOP_REQUIRE_SEATBELT_TESTS=0` 被当成"要求"、改 `.git/config`、
`ps`（setuid，沙箱内不能执行）、外部 CLI 守护进程等。最多的是危险命令 16 次，全是删 `/tmp`/`$TMPDIR` 等处
临时文件的 `rm`。**最大的问题不是打扰**：另有 160 条被已记住的整个脱沙箱规则答掉，kloop 的 `cargo test`
（11-13 一个未提交 crate 的测试在沙箱里 EPERM 后记下的 `sandbox_escalate(cargo test *)`）和 `cargo fmt`
这周全在沙箱外跑，"kloop 日常开发零询问"因此按原意不算达成。六条后续候选列在 plan 283 第十三节末，
本阶段不改行为，各自另立计划前问用户。只读会话文件统计，没跑回放、没编译。教训 418。

**Plan 283 第十三节候选 1 处理（2026-11-19）**：在手工拼出的 kloop 沙箱 profile 里核实：
`kloop-process-spawn` 17 过（11-13 的 EPERM 不再出现），`cargo fmt --check` 过，workspace 全量 2505 过、
1 败。失败的是 `tui_pty` 里一条起真 kloop 跑 bash 的用例：嵌套沙箱后停在升级询问上，阶段 1 的跳过只覆盖了
kloop-core。用户删掉了 kloop 项目的 `cargo test *`/`cargo fmt *` 脱沙箱规则；PTY 支持模块补了同一判据的
跳过 helper。验证：这条用例沙箱内跳过、沙箱内设 `KLOOP_REQUIRE_SEATBELT_TESTS=1` 真跑并失败、沙箱外真跑并
通过；fmt 和这三个 PTY 测试目标的 clippy `-D warnings` 干净。教训 419。

**Plan 270 ✅：模块切分与测试整理（2026-11-18）**：开工问答定为测试文件不改名、只加“测什么”的头注释；
扫描后 `tui/src/app.rs`、`core/src/permissions.rs`、`core/src/tools/fs.rs` 不切——三份的 60–75% 是测试，
非测试部分分别是单个 `App` 状态机（46 字段、66 个方法互相调用）、已有 10 个子模块的权限门、读写共用
观察与身份机制的单个文件工具实现，按方法组切只会把内部调用提成 `pub(super)`。`tools/mod.rs` 拆成
`catalog.rs`（目录、延迟分区、合并警告、并发分类）、`dispatch.rs`（分批、门禁、hook、截止时间、
`run_one`/`execute_tool`）、`paths.rs`（`resolve_path`）；`mod.rs` 留 `ToolCtx`、`ToolSource`、日志句柄、
参数归一化与公开门面。内部 helper 用 `pub(super)` + `mod.rs` 私有 `use` 保持兄弟模块 `super::X` 不变，
拆前拆后顶层条目集合一致。10 个计划编号测试文件补了说明注释。计划列的 8 处测试临时目录统一到
`tempfile::TempDir`，core 新增 `#[cfg(test)] mod test_support`。验证：core lib 1462 通过、1 ignored
（外层执行沙箱之外，真实 seatbelt 用例实际执行）、CLI bin 170 通过、两个 crate 的
`clippy --all-targets -D warnings`、`cargo fmt --all --check`、`cargo check --all-targets`；
未跑全量 `make check`、parity、真实 API。提交后复审修两条：公开门面的三个模块链接改成普通
代码标记（私有模块不进公开文档）；`history`/`project` 两处测试夹具移进各自 `TempDir`，断言
失败也随目录清理。教训 416、417。

**Plan 268 ✅：后台执行 registry 统一（2026-11-17）**：用户定 (a)——只抽共享流程，不动三条生命周期。
五条复核都成立，但第 1 条已经只剩两份：子 agent 的 supervisor 收尾在 plan 267 已抽成
`run_supervised_child`。新增 `core/src/tools/background_registry.rs`，装 `wait_until`
（订阅在读取之前，返回最后读数）、`shutdown`（关闭→协作取消→等 idle→硬杀/abort→再等 1 秒）
与三处共用的 `emit`；shell 与 execution 各自保留表与状态机。`process_tree::wait_until_clear`
收掉三份 10ms 轮询；`clip_error` 合并两份逐字相同的错误截断（workflow 的上限与后缀不同，不并）；
Windows 的 `spawn_impl` 与 `create_debugged_root` 合成 `create_suspended_root`，`CreationMode`
只决定 `DEBUG_PROCESS` 与 debugger 钩子，失败清理按「Job 是否已持有」分。第 3 条文案定案：
detail 只说状态说不出的（Completed/Failed 不再给 detail，MaxRounds 与 Aborted 保留）；第 5 条：
`wait_for_activity` 用两个 registry 新增的 `finishing_count` 分开「还在跑」与「已跑完在投递」，
`bash_output` 的 `Finishing` 行改写为「命令已结束、结果仍在投递」。文案变更单独一个提交。
复审补一条：活跃数与投递数原先分两次加锁读，子 agent 共享 registry 时可能读到投递数大于活跃数
（debug 减法 panic），改成每个 registry 一次持锁返回 `ActiveCount`。
验证：core lib 1453 通过、1 ignored，tui 353、server 27、process-spawn 17；`cargo check
--workspace`；core/process-spawn clippy；fmt；`cargo xwin clippy` 交叉 Windows 通过（**未在 Windows
执行**）；未跑全量 `make check`、parity、真实 API。教训 409、410。

**Plan 267 ✅：工具契约单一来源（2026-11-17）**：六条全部成立。按用户定案不引入 schemars，
保留手写 schema，新增 `tools/contract.rs` 供手写解析器与测试共用允许键表，并用
`every_schema_matches_its_parsers_accepted_keys` 逐工具比对 `schema.properties`、逐键
探测真实解析器；`workflow` 的 `name` 是解析器会读、schema 漏掉的字段，
补进 schema 并标明 registry 未实现；七个 schema 补 `additionalProperties: false`。新增
`tools/args.rs` 统一 object/strict/null/整数/诊断，显式 `null` 一律当省略；未知字段、类型
错误、缺失参数统一措辞并限长去控制字符；原先不设防线的 bash_output、powershell、grep/glob、
文件工具、plan mode、skill、tool_search 改为拒绝未知字段。两个 `call_agent` 收成
`AgentCallGate`，取消检查仍在 journal hit 之前；structured 输入改 `deny_unknown_fields`
serde，四条重复的注册→spawn→supervisor→worktree 收尾抽成 `run_supervised_child` +
`ChildTurn` 与结果映射。`send_message` 直接调 mailbox 的 `validate_payload`，
`is_unicode_line_separator` 只留一份；`AgentOptions` 从 `run_agent` schema 生成，`ts_type`
对联合类型生成完整联合。模型可见错误措辞有变化（未知字段统一为 `unknown field`，powershell 去掉 foreground-only 解释，
send_message 去前缀等），plan 58/56/53 的 parity 断言已同步。验证：kloop-core lib 1452 通过、
1 ignored，clippy(core all-targets `-D warnings`)、fmt、`cargo check --workspace`；未跑全量
`make check`、外部 parity 语料、真实 API。提交后复审修三条：`ts_type` 不再把
`["string","number"]` 收窄成 `string`、nullable 字段保留 `| null`；一致性测试不再只比对
另一份手写表，改为共用键表并逐键探测真实解析器（serde 工具直接调用其
`deny_unknown_fields` 解析）；`call_tool` 的封套解析抽成 `parse_call_tool`，由 unwrap、
dispatch 错误路径和契约测试共用，未知封套字段不再被静默丢弃。验证更新为 1452 通过。
教训 405、406、407、408。

**Plan 265 ✅：同步/异步边界的约定（2026-11-17）**：三条全部成立，但两处措辞要修。后台 bash 的
`create_dir_all`/`create_file` 本来就在锁外，持锁的只有 `process_tree::spawn`；选「锁外 spawn、
加锁复查 closed」，closed 时先放锁再 terminate 新树——整段挪进 `spawn_blocking` 仍会把注册表序列化。
serve 的线程方法其实是同步方法、单线程读循环顺序调用，不是 async 方法；只把工厂包进
`spawn_blocking` 再原地 await 仍然不读下一行，所以改成「build 提交给阻塞池，完成的 handle 经
channel 回读循环注册并发响应」，读循环 `select!` 下一帧与 build，`FrameReader` 把半帧留在 reader
上保持取消安全，`pending_threads` 挡重复 resume。回合边界的已读检查整段进 `spawn_blocking`；
`check_disk` 先拒非普通文件，unix open 带 `O_NONBLOCK` 并在句柄上复查 `is_file`，超过 16 MiB
直接按 `Rewritten`。约定写进 DESIGN（新节 + Transport 一节扩到线程创建），
`scripts/check-async-io.py` / `make async-io` 做手动审查（跳过 `spawn_blocking`、测试和
`async-io-ok` 注释），不进 `check`。提交后复审又修四条：退出时先关 build 队列（否则 EOF 后
完成的任务留在队列里持有 worker 的输出 sender，`writer.await` 永不返回）；closed 的快速检查
补回 spawn 之前；fork 的清理守卫随 build 进阻塞池、worker 接手后才 disarm；hash 改按实际读取
字节数限流（`fingerprint_file_bounded`），不再只信 open 前的 metadata。验证：core lib 1444 通过、
1 ignored；server 53 通过、2 ignored；clippy(core/server all-targets)、fmt、`make async-io`；
未跑全量 `make check`、parity。遗留：resume/fork 读整份 transcript 仍在读循环上。教训 403、404。

**Plan 264 ✅：每轮与每次工具调用的重复计算（2026-11-17）**：六条复核全部成立。请求视图交给采样层
所有权，合成首条消息用 `insert(0, ..)` 移动，不再为插一条消息深拷贝整段历史；`Turn` 在回合边界
构建一次 injected context，预测估算、溢出上限、请求与每轮 Usage 都读这一份。工具侧改成按名字
回答：`classify_source` 对内建直接判不 defer，`source_tool_deferral` 先看阈值再按 merge 顺序找
单个名字，`builtin_count`/`merged_source_count` 只计数不建 schema；`select:` 用
`tool_name_is_inline` 与已算出的 deferred 集合比名字，不再为比较字符串重建 run_program 的
TypeScript API；`all_tool_defs` 在 depth 0 开 program 时复用已构建的 catalog，
`merge_source_defs` 同时产出定义与冲突消息供 `tool_merge_warnings` 共用。第 6 条（`+term` 必选
判断漏了 `name.contains`）按计划单独提交，回归先红后绿。验证：kloop-core lib 1440 通过、1
ignored（新增每轮只构建一次 injected context、内置调用/`select:` 不重建内置 catalog、按名字
判定不建定义），`tools::` 503 项、`clippy -p kloop-core --all-targets -D warnings`、fmt；
未跑全量 `make check`、parity、真实 API。教训 401、402。

**Plan 285 ✅：bypass 下 bash 不进沙箱（2026-11-16）**：用户转来 bypass 会话的自查：Keychain
里的 Jenkins/SLS 凭据取不到、git over SSH 拿不到身份、内网 DNS 失败。查实 bypass 只免审批，
命令仍先进沙箱、被拒后免审批重跑，但凭据读被拒从不升级（ssh 永远拿不到身份），Keychain 的
`mach-lookup com.apple.SecurityServer` 被拒不在拒绝分类里（失败且无提示），零退出码的探测
不看沙箱日志。按用户确认：权限门 bypass 层把 `Contained` 改为 `SandboxPlan::None`，执行层照
plan 不进沙箱；deny、明确凭据拼写的硬拒照旧，字面正文点名凭据路径的调用
（`Protection::Required`）仍只在沙箱里跑。接受的代价：bypass 下用变量绕开拼写的凭据读取
没有运行时兜底。验证：kloop-core lib 全部 1436 项（含新 plan285 门测试与真实 seatbelt：
bypass 下脚本读到合成凭据、manual 被挡；越界写入首跑即成功、无升级记录）、fmt、clippy；
未跑全量 `make check`、parity。教训 393。

**Plan 284 ✅：带变量的命令不再一律硬拒（2026-11-16）**：`mysql -e "CREATE DATABASE $DB"`
这类命令被报“reading this sensitive path is blocked”，模型照字面停手。plan 244 把未决读取
（命令不在角色表里而参数含变量、或读取位置是未知值）与明确敏感读取放进同一道硬拒，
日常命令几乎全中。按用户确认：明确敏感拼写照旧硬拒；命令名与包装器都已定位
（`BashFacts::reliable`）、只是参数值未知时不再硬拒，沙箱内自动放行、无沙箱走普通审批。
执行体未知（`$CMD`、未定位包装器、动态 `-c`、xargs 替换）与同一条命令写出凭据文件名
（`.env*`、rc）时仍硬拒；未决不再提前结束扫描。这道硬拒原本还替 deny 兜底，`git $ACTION
push` 曾靠它挡住 `bash(git push *)`：现在对含未决读取的调用按“未知词可展开成任意个词”
保守匹配 deny/ask，只作用于这类调用，`rm "$f"` 不新增拒绝。接受的缺口：沙箱运行时不挡
`.env*`/rc，变量运行时展开成它们不再静态拦截。验证：kloop-core `permissions::` 208 项、
`tools::bash` 81 项（含 29 项真实 seatbelt，未跳过）、fmt、`clippy -p kloop-core
--all-targets -D warnings`；未跑全量 `make check`、parity，Linux/Windows 未实测。教训 390。
同日复审修复：正文凭据保护与未决读取曾压在一个返回值里，同时成立时只剩前者，deny/ask 的
可能命中被跳过（加一段 `~/.ssh` heredoc 就让 `make "$TARGET"` 躲过 `bash(make clean)`）；
改为 `BashRead::Allowed { requires_protection, unresolved }` 各自保留，补共存回归，
`permissions::` 209 项通过。教训 392。

**Plan 263 ✅：TUI 渲染缓存、事件循环与面板去重（2026-11-16）**：四条全部成立。
渲染：新增 `render::FramePlan`（一道帧里算一次尾部 cells、chrome、composer 视图），`draw`
与 `commit_overflow` 读同一份 plan——原来提交会把整段流式回答再解析一遍，重画又来一遍；
`ShownCache` 跨帧缓存不可变 cell（见教训 394），开放的最后 cell 每帧重算；`transcript`
只克隆可能进视口的那几行，底部锚定的裁剪、`freeze_target` 的输入都没变。
事件循环：`@` 补全、Ctrl+V 剪贴板、拖入图片路径、cwd 变化的 `git` 分支查询都改成
`spawn_blocking` + `UiTask` 回送，过期结果丢弃（搜索按序号、图片路径按原文本回落、分支按
cwd 比对）；`@` 搜索加 60ms 防抖并被新查询作废，`on_input`/`on_command` 随之改回同步。
字素边界改用 `GraphemeCursor::new(offset, len, true).is_boundary(text, 0)`，不再每次从头扫。
去重：`list_key`（四个面板共用 ↑↓/j/k、数字选行、PgUp/PgDn）、`shift_indices`、
`mark_span`/`status_header`（toolrow 与三类状态行）、`finish_turn`、`teardown(cfg, ui,
worker)`（正常退出与 setup 失败共用，worker abort 仍夹在后台关闭与 worktree 收尾之间）。
与计划的两处差异：缓存键是 (`cell` 内容, width, live) 而不是（下标, 修订号, width）——见教训
395；面板数字键统一走 `list_key` 后，审批面板越界数字仍是惰性，问题面板的越界数字也从“提前
返回”变成落到同一条惰性路径，行为等价。验证：kloop-tui 332 项 lib 测试（新增 7 项，含
`markdown::take_parse_count` 的解析次数回归：封口 cell 首帧后不再解析、10k 行流式回答每帧
至多 2 次解析、真实 `draw_frame` 路径每帧 ≤2）、`clippy -p kloop-tui --all-targets -D warnings`、
`cargo fmt --check`、`cargo check --workspace`、`cargo test -p kloop --test tui_pty` 25 项
（PTY 快照未变）。未跑全量 `make check`、parity、真实 API。
同日复审修三条：异步粘贴改成带 `PasteSnapshot`（draft 代际 + 文本 + 粘贴字节位）落地，草稿已
提交/清空就丢弃并说明，粘贴在途时 Enter 暂存后回放（图片随这条消息走，不再落到下一条；回放
在第二轮改成直接提交，见下）；关闭
补全菜单时 bump `popup_generation`，让在途 `@` 搜索结果无法把菜单重新打开；`ShownCache` 改成按
cells 下标对齐的槽位数组，每帧 O(cells) 而不是逐 cell 扫缓存。验证：kloop-tui 338 项、PTY 25 项、
clippy、fmt。教训 396、397。
第二轮复审再修三条（P1 一条）：暂存的 Enter 不再回放按键（会替期间出现的审批框选 Yes），改为
代际校验后直接 `submit_draft()`，代际变了或面板/弹窗占了键盘就丢弃；粘贴改成**预占**——按下
Ctrl+V 就在光标插入 `PendingImage` 的 `[Image #N]` 标签（token 认领），编辑带着它走、两张图按
粘贴顺序排列，读取完成按 token 填充，失败则把原文放在标签原位，标签被删/草稿已换则 refuse；
`ShownCache` 槽位化已在上一轮。验证：kloop-tui 344 项；PTY 24/25（`a_shell_command_...` 需要
沙箱外终端，同环境在上一提交也失败）。教训 398。
第三轮复审再修三条（P1 一条）：`abandon_image` 删除预占标签时把光标映射过被删区间（否则下一帧
布局会因越界 panic）；文档代际下沉到 `Composer`（提交、清空、`restore`、历史召回都 bump），
`resolve_image`/`abandon_image` 同时查找当前文档与召回暂存的 draft，粘贴跨召回仍归原输入，
召回后旧的延迟提交自动作废；填充图片不改文本光标，所以不再关闭期间新开的补全菜单（菜单继续
占着 Enter）。验证：kloop-tui 348 项、PTY 24/25、clippy、fmt。教训 399、400。
第四轮复审补两条：失败回退的“删标签 + 插原文”收进 `Composer::paste_text_at_reservation`，在
**持有 token 的文档**里一次完成（可见或召回暂存），返回 `ReservationPaste` 说明是否改了可见
文本；删除标签后的光标在回退之外还要 `snap_grapheme_boundary`，两侧字符会合成一个字素（🇨 标签 🇳）。
第四轮补修的收尾：回退必须**一次 splice** 把标签区间换成原文——先删后插在中间态里两侧已经
合并，旧位置就在字素内部，插入的边界断言会 panic。复审又补一条：一次 splice 仍要跑 `replace`
的那套后处理（粘到图片标签上的组合符要加空格隔开），否则 debug 的 `assert_invariants` 立刻失败；
已抽成 `repair_boundaries` 共用，光标取 splice 返回的位置。再补一条：光标要保留“越过标签之后
的距离”（`after + (cursor - label_end)`），直接落到替换末尾会把读取期间输入的文本甩到光标之后。
验证：kloop-tui 353 项、PTY 24/25、clippy、fmt。

**Plan 262 ✅：TUI 正确性（2026-11-16）**：八条复核全部成立，开工问题定为 Tab 展开 4 个空格。
选择器:新增 `PickerIo` trait(注入 fake 终端)与 `PickerSession`,raw mode 和 hand-back 一起在
`Drop` 里撤,draw/read 失败也恢复;backend 换成 `PinnedBackend`,resize 的 inline 重排不再发
CPR(旧路径终端不应答要等 2 秒)。`@` 补全:`filter_entry` 只存一个谓词,原来四次调用只剩
`.jj`;合成一个 `is_vcs_dir`,测试给 `.git` 放真文件(HEAD/config/objects)加 `.hg/.svn/.jj`。
宽度:markdown 删掉自己的逐 char 宽度,按字素簇切/量(簇宽量簇自身字符串),表格列宽、硬折行、
单元格截断共用;`truncate_chars` 要保留样式所以自己实现,但按簇切。粘贴入口 `canonicalize_paste`:
CRLF/CR→LF、Tab→4 空格、其余控制字符丢弃(与 toolrow `clean` 一致),测试钉住第二行缩进与
光标列。scrollback:`insert_before` 的高度是 `u16`,超过 `u16::MAX` 行的批次按 `split_rows`
切开(测试把 cap 缩小走真实 commit,7 行全部进 scrollback)。`@` 触发:`Composer::range_touches_atom`
+ `App::detect_trigger`,标签里的 `@]` 不再弹菜单(检查放在 App 层,`menu::detect_trigger` 仍是
纯文本函数)。Ctrl+D 从启动放行名单去掉,三处「Ctrl+D 立即退出」注释改对。`run()` 结束时用
`PanicHookGuard` 把原 panic hook 装回去(放 slot 里惰性转发,panic 过也不会把原 hook 用掉)。
当日复审又修两条:panic 守卫在栈展开中调 `set_hook`,std 会 panic 并因析构里二次 panic
abort,终端恢复也一并没了——`Drop` 改成 `std::thread::panicking()` 时保留 hook,补两个测试
(其一在展开中析构,回归直接 SIGABRT);选择器只画 `Paragraph`、从不设光标,resize 时
ratatui 的 `last_known_cursor_pos` 与 `PinnedBackend` 的构造探针缓存对不上,视口被锚到
第 0 行并清掉上方输出——每帧画完把光标停到视口顶行(仍隐藏),用共享尺寸的假终端补了
帧间 resize 的回归。
验证:`cargo fmt --all -- --check`、`clippy -p kloop-tui -p kloop-core --all-targets -- -D warnings`、
`cargo check --workspace --all-targets`、kloop-tui 325 项 lib 测试、kloop-core 的 fs_complete 4 项;
未跑全量 `make check`、parity、PTY 测试(现有 PTY 用例不含 Tab/emoji 表格,选择器也没有 PTY 覆盖,
真实终端上的 picker 路径只做了手工推理)。教训 389、391。

**Plan 260 ✅：MCP 传输与 OAuth（2026-11-13）**：9 条复核全部成立，两个提交。第 5 条按用户
同意收窄重放：`tools/call` 只在“服务端不可能已执行”时重试（连接没建起来、429/503），
502/504 或读响应失败直接交给模型；其它方法维持原 408/429/5xx 与网络错误重试。第 9 条按用户
选择“共用”：`core/src/process_tree/` 整体搬进 `kloop-process-spawn`，core 只改 `use`，MCP
stdio 改用它起子进程（abort 用 `killer().terminate()`，shutdown 用 `terminate_and_wait(5s)`），
顺带给共用 crate 补了 stdin 管道（Unix `Stdio::piped()` + `take_stdin`，Windows `prepare_input`
建 CreatePipe，读端可继承、写端清继承位）和 `resolve_program`（Windows 的 `CreateProcessW`
显式 application path 不查 PATH，按 cwd→PATH→`.exe` 解析）。其余：Windows 浏览器改用
`rundll32 url.dll,FileProtocolHandler <url>`（不经 cmd，`&` 不再被切）；stdio 请求的
deadline 同时包住“拿写锁+写+等响应”，notify 也封顶，read_loop 的 -32601 拒绝改 `try_lock`
且不再阻塞读；OAuth 所有请求（login 的发现/注册/换码与 refresh）统一 connect 10s / 整体 30s，
MCP HTTP 加 10s connect；`needs_relogin` 只由 400/401 的 invalid_grant/invalid_client/
unauthorized_client 置位、刷新成功复位，5xx/429/非 JSON 视为瞬时；回调每个连接 5s 租约，
state 不匹配、无 code、无 state 的 `error=` 一律忽略继续等；SSE 分隔符扫描从上次位置续扫，
8 MiB 上限改计 data 字节与未完成帧（keep-alive 不再吃掉预算）。验证：kloop-mcp 42 lib +
14 集成、process-spawn 4 项（含 piped stdin 与“root 退出后孙进程仍被收掉”）、kloop-core 库
1427 过 1 ignored、CLI bin 的 mcp_auth 10 项、两个 crate 的 `clippy --all-targets -D warnings`、
`fmt --check`；Windows 用 `cargo xwin clippy ... -p kloop-process-spawn -p kloop-mcp --all-targets`
与 `-p kloop-core --lib` 通过，未在 Windows 实跑；未跑全量 `make check`、parity、真实 API。
同日复审修正四条：拒绝写超时不再当成功（取消的 `write_all` 可能留下半帧，改为关闭传输，用
“写 8 字节再卡住”的 writer 钉住）；Windows 批处理入口按 std 的第二遍 cmd 解析规则自己构造
`cmd.exe /e:ON /v:OFF /d /c "<script>" …`（`process_tree/batch.rs`，纯 u16 函数在本机单测）；
相对可执行路径按子进程 cwd 补全；`resolve_program` 改用配置 env 覆盖后的 PATH（先 cwd 再 PATH）。
顺带修 `make check-windows`：给三条只在 unix/macOS 测试里用到的 helper 补 `cfg`，整仓 msvc
目标 `clippy -D warnings` 现在通过。第二轮复审再补两条：批处理脚本路径先按 std 规则把
`\\?\C:\…`/`\\?\UNC\…` 转成 cmd 认识的写法，并在拼接前拒绝脚本路径里的 NUL（否则
命令行在 NUL 处截断）。第三轮补等价检查：删前缀前先用 `GetFullPathNameW` 比较规范化结果，
不一致（如 `tools.` 会被 Win32 去掉末尾点）就保留 verbatim 路径让 cmd 失败，不执行另一份
脚本。教训 385、386、387。

**Plan 258 ✅：CLI headless 输出、plain 输入与启动（2026-11-13）**：7 条复核全部成立，
两个开工问题按推荐定：(a) headless 不带 id 的 `--resume` 在 `parse_args` 拒绝，
(5a) MCP 启动失败只给安全类别。headless 的 `[forked …]`/`[resumed …]` 改走 stderr，
`--json` 的 stdout 每行都是 NDJSON。plain 前端收成一个 `PlainStdin` 读者：线程容量 1
持续读行，REPL、审批、提问共用；`prompt_questions` 改 async，删掉
`spawn_blocking`/`read_terminal_line`。Inbox 唤醒后的审批回答不再落进下一条消息
（回归钉住）。`--plain` 的 MCP 服务器先 plan、信任通过后再连接，未信任目录回答 No 后
配置的 stdio server 不会启动（PTY 回归用写标记文件的假 server）。`[env]` 拒绝 `=`/NUL
名字与 NUL 值且不回显值，argv 改 `args_os()`，`memory_mb`/`stack_kb` 用 checked 乘法。
MCP 启动失败映射成类别（启动进程/超时/HTTP 状态码/认证/协议）写进 warn 与状态，删掉
不存在的 “see engine log”。资源工具 server 查找先精确匹配，唯一归一化命中才回退。
`merge_first_wins` 合并两个 merge 函数，两个 `*_from_roots` 共用 `entries_from_roots`。
验证：`cargo fmt --all -- --check`、`cargo check -p kloop --all-targets`、
`clippy -p kloop --all-targets -- -D warnings`、bin 测试 167 项、headless_contract 7 项、plain_pty 9 项通过；未跑全量 `make check`。
教训 383。

**Plan 259 ✅：server 输入、worker 与事件投影（2026-11-13）**：七条复核全部成立。
第 7 条按推荐不改：out 通道保持无界，只在 DESIGN 写明客户端不读 stdout 时内存
增长、不做背压。worker 在 switch 与 `/provider` 命令后总是重查 inbox；model turn
结束后只对“本轮期间新到”的动静补唤醒，纯 slash 命令仍总是补——steer 不会卡住，
`pre_turn` hook 拒绝后也不会把同一批消息反复重投（回归修前 300 ms 跑 59 次）。
`/provider` 改由 `turn_start` 识别成 `ProviderCommand`，不分配投影里的 turn、
不开 steer 窗口，响应仍带一个只用于应答的 id。serve 按字节读行并设 8 MiB
上限，超长行排到换行、非 UTF-8 行都回 `PARSE_ERROR(id:null)` 后继续，只有真正
的 IO 错误才结束并走正常收尾。`item/delta` 改成 `push_str`；out 通道改预序列化
字节，事件 ring 的留存大小与实际写出一致，publish 不再克隆 params 做第二次
序列化。`thread/list` 改用新的 `session_summary`：整文件一遍，跑与重放相同的
format/父链/envelope/provider timeline 校验，但不建历史、不做 pairing repair；
CLI 的 `session_digest` 恢复在第一个用户消息处提前退出。四个重读方法都进
`spawn_blocking`，响应允许乱序；配置/技能的 scope 解析也一起进阻塞任务。
抽了 `public_route_from_record`、`route_switch_error_kind`、
`optional_nonempty_str`，`model`/`provider_id` 统一 trim。验证：server 集成
50 项、server lib 27 项、core lib 1429 项（1 ignored）、CLI bin 167 项通过；
三个 crate 的 `clippy --all-targets -D warnings` 通过；未跑全量 `make check`、
parity 与真实 API。教训 384。

**Plan 257 ✅：子 agent、Program、Workflow 与调度器（2026-11-13）**：9 条开工复核全部
成立。按用户定的三条做：Program 的 `AgentOptions` 不再声明/转发 `max_rounds`（workflow
不带 `schema` 的 `agent()` 改报"只有带 schema 才接受"），structured agent 与 fork skill
都默认 200 轮、显式值只能收紧，cron 的 dom/dow 改按 Vixie 字面星号判"无限制"
（`0 0 1-31 * 1` 从此每天触发）。引擎侧：`run_js` 把整段执行与取消令牌一起 select，
停在永不 settle 的 Promise 上的 program 现在能被 stop 结束（旧实现只能等 session
shutdown）；两个 `call_agent` bridge 入口先查取消、槽位 select 加 `biased;` 并复查，
stop 之后不会再起子 agent。CPU burst 误杀实测成立：快速宿主调用之间 tick 间距一直小于
50ms，5 秒被当成一次同步 burst 杀掉，改为宿主调用返回时重置。journal 改 append-only
JSONL（每条一次 fdatasync，受 16MB 上限），第一次写失败发一条 Note 且 `is_active()`
只认落盘条目；workflow 脚本检查改迭代遍历并设 1024/64 层深度上限，`Math.random` 按字段
比较；`SystemClock` 分步 sleep 并重读墙钟，系统休眠后不再迟触发。验证：codemode 28
项、kloop-core 库 1421 项通过（1 ignored，真实 seatbelt 用例在沙箱内跳过），
`clippy --all-targets -D warnings` 通过；未跑全量 `make check`。教训 381。同日复审修正四条
追加实现的问题：恢复时按最后一个换行物理截断坏尾并逐行解码（否则下一条记录拼进坏行、
坏尾截在 UTF-8 中间时整文件解码失败），追加前要求普通文件且 nlink == 1（原地写会跟随
硬链接），打开加 `O_NONBLOCK`（无读端的 FIFO 会让 open 永久阻塞），首次创建后同步目录；
另外动态 `import(...)` 的 callee 节点是 `import` 不是 `identifier`，旧的文本判定漏掉了
它。第二轮：非 Unix 的链接计数改用 `tools::fs` 按句柄查询的既有实现（Windows 不再恒为 1，
截尾不会把外部硬链接文件截成 0 字节），截尾失败改成阻止后续追加并报一次，首次创建文件后
失败会删掉文件让下一次重新走创建+目录同步，并发 `record` 用同一把锁串行。kloop-core 库
测试 1427 过；Windows 未编译。

**Plan 256 ✅：文件工具边界（2026-11-13）**：9 条全部复核成立并修完。notebook
`cell_type` 转换按目标类型迁移字段；Unix 新建 leaf 用非覆盖 rename
（`RENAME_NOREPLACE`/`RENAME_EXCL`，退回 `linkat`）；rename 后的目录 fsync 失败只
提示 durability 未确认，不再当提交失败；超长行按用户定的 (a) 把已展示前缀算覆盖，
单行 minified 文件读完即可 `write_file`；预览只在 NotFound 时显示 `(new file)`；
grep 分开报硬链接与打开失败；回退匹配层把逻辑视图边界和 fold span 压到 u32 紧凑表示，
`closest_match` 先数行；notebook 可见文本从 7k 对齐到 30k。第 8 条实测
`rust/crates` 254 文件 grep 80 ms / walk 4.5 ms(warm)，约 0.31 ms/文件，10k 文件外推
约 3 s，低于 20 s 预算，目录 fd 缓存不做。kloop-core 库测试 1411 过、1 ignored；
`cargo clippy -p kloop-core --lib -- -D warnings` 通过；未跑全量 `make check`。
教训 380。

**Plan 283 阶段 2–3 复审修正（2026-11-13）**：授权的父目录会经写入并集解除工作区 `.git/hooks`/`.kloop`
保护（P1，已改为每个根带上其下所有根的受保护子路径，询问不变）；被盖住的 0 必须由输出显示失败，日志只给
类别和路径（不再把测试预期内的拒绝当成要放宽）；能力询问前重查并发调用刚给的同意；回放认新前缀与提示。
逐条评估打扰：一条不变、两条减少、一条只影响统计。回放 42/47/75 不变。kloop-core 库测试沙箱内外 1399 过。
教训 379。

**Plan 283 阶段 3 ✅（2026-11-12）：整个脱沙箱只给“本次”和“本项目”**：删掉越界询问的会话作用域、逐字记忆和
会话通配；前缀不稳定的命令、带未知效果的包装器、opaque 脚本只能允许一次（已有精确规则仍能认领）；提示写明
“以你的全部文件和网络权限运行”。照实回放 42 次不变；按“认不出的拒绝”估的上界从 55 升到 75（网络诊断会话
的 opaque 脚本每条都问），按联网估只问 1 次。kloop-core 库测试沙箱内外 1394 过。剩阶段 4：攒一周 `approval`
记录复盘。

**Plan 283 阶段 2b ✅（2026-11-12）：按能力询问**：联网和写目录不再“整个脱沙箱”，而是把沙箱放宽这一点后
在沙箱里重跑。联网可选本次、本会话所有命令、或本项目按程序（`sandbox_network(curl)`）；写只按日志给的
路径的父目录，本次或本项目（`sandbox_write(<目录>)`），根、家目录、glob、`.git`/`.kloop`/凭据目录不提议。
门把已有同意算进 `Verdict.grants`，覆盖到的命令不问也不重跑；每次调用最多放宽三次，其余拒绝仍走整个
脱沙箱。回放按“原脱沙箱调用全部联网被拒”估算：网络诊断会话联网只问 1 次。kloop-core 库测试沙箱内外
1396 过。教训 378。下一步阶段 3：删掉越界询问的逐字记忆与会话通配，整个脱沙箱只给本次/本项目。

**Plan 283 阶段 2a ✅（2026-11-12）：沙箱拒绝的证据来自系统日志**：profile 的每条 deny 带本次调用的标记，
前台沙箱运行时起一个按标记过滤的 `log stream`（约 6 ms 就绪；`log show` 查不到这类事件），失败或退出码
可能被盖住时读事件：写入带确切路径、联网看 `network-*`、受保护路径的读（新类别，不提供升级）；嵌套
`sandbox-exec` 认成 `nested sandbox`。有日志时日志里没有拒绝就不算拒绝，输出里的 `sandbox` 等字样不再
触发询问；没有日志时退回输出判定。kloop-core 库测试沙箱内外都是 1390 过。教训 377。下一步 2b：按能力
询问（联网、写目录）并在放宽的沙箱里重跑。

**Plan 283 阶段 1 ✅（2026-11-12）：越界只由 kloop 决定**：删除 bash 的 `disable_sandbox`（用户定：当成不认识
的参数，分发入口在权限门之前就解析 bash 输入，不先问人再报错）和 `[sandbox] escalate`（用户定：删）；
升级的键与匹配和普通门一样跳过只读段与 `cd`，已有 `sandbox_escalate(make check *)` 覆盖
`cd … && make check 2>&1 | tail -80`；拒绝提示不再教模型重试。26 个真实 seatbelt 用例在
`KLOOP_SANDBOX=seatbelt` 下自己跳过；`make test`/`make check` 先试嵌套、不行就带真实拒绝行立即失败，
并设 `KLOOP_REQUIRE_SEATBELT_TESTS=1`（用户定的名字）关掉跳过。`AGENTS.md`「测试运行环境」分成
kloop 内与外部执行器两条。回放：询问 108 → 41（危险命令 36 不变），原脱沙箱调用全部被拒的上界 54；
kloop 74 → 33。kloop-core 库测试沙箱内外都是 1378 过。真实 API 无界面实跑一次（worktree 里
改代码、在沙箱内跑 `cargo test`）：会话文件零 `approval` 记录。复审修正四条：被只读管道尾巴盖住的
退出码 0 也看拒绝证据；回放先过 `normalize_tool_uses`；后台 Program 的审批记录进 History 积压队列；
运行前命中的升级记忆记成 `escalated_before_run`。教训 375。第二轮复审：被盖住的 0 只认系统拒绝文本或禁网
DNS 失败（测试名里的 `sandbox` 不算）；按 `script_depth` 穿过 `-c` 包装找决定退出码的命令；rewind 时积压
审批写回旧文件、新分支另起队列。教训 376。第三轮：零退出的 DNS 证据只认解析器报错文本，裸 `getaddrinfo`
不算。
教训 374。下一步阶段 2（能力同意 + `Verdict` 沙箱档位、日志事件分类）。

**Plan 283 阶段 0 ✅（2026-11-12）：询问落盘 + 离线回放基线**：会话文件新增 `approval` 行，权限门的
询问与记忆命中、被拒后升级各记一条（门/升级、原因、键、作用域、答案），走 `tool_started` 那条按调用
绑定 id 的通道；`permissions/approval_replay.rs` 是 `#[ignore]` 回放测试，把本机会话送进真实权限门，
批准者总选最宽作用域。基线（最近 40 个根会话）：6789 次调用、**询问 108 次**，其中模型主动
`disable_sandbox` 67 次（kloop 9 个会话问 74 次）、危险命令 36 次（26 次来自同一会话的 `/tmp` 探针）、
被拒后升级 1 次（关键字分类误判：输出里一个测试名含 `sandbox`）。kloop-core 库测试在 kloop 沙箱内
1369 过 10 败，全是真实 seatbelt 用例。`log stream` 取沙箱拒绝事件可行：无需特权、亚毫秒送达，
写/联网/嵌套各有可辨的操作名；`(deny default (with message "<标记>"))` 让事件带上调用标记，不必跟踪
进程树。kloop-core 库测试 1379 项通过（外层执行沙箱之外）。详见 plan 283 第八节。教训 373。

**Plan 283 立项：只在越界时问，同一种越界只问一次（2026-11-11 立）**：用户反映 kloop 会话里
`cargo test` 次次弹"no OS sandbox"。查明根 `AGENTS.md`「测试运行环境」是写给外层执行器的，kloop
自己的模型照做，给每条 `cargo test` 主动带 `disable_sandbox`（当天 14/76；另一个项目的网络诊断
会话 31/49）；带 `| tail -20` 的命令退成逐字记忆，"不再询问"永远命不中。最近 40 个会话里，被拒后
升级重跑只有 1 次，反复出问题的是模型主动越界加文本键这条旁路。用户定的前提：安全前提下尽量
不打扰；弹窗不是安全机制，权限层防君子不防小人。方案：越界按能力问（联网可记到会话，或按程序
记到项目；写只按具体目录；完全脱沙箱第一次问，可按项目记）；删除 `disable_sandbox`，越界只由
kloop 判定；只读段与 `cd` 不进键；需要真实沙箱的 kloop 测试嵌套时自己跳过（本机实测：外层
有任何限制就不能嵌套），`make check`/`make test` 嵌套时直接失败、不静默跳过。阶段 0 先把询问
写进会话日志，离线回放量基线。仅写计划，未改代码。教训 371。

**bash 沙箱升级与拒绝判定（2026-11-11）**：沙箱内那次运行只在它的结果真要交给模型时才
格式化并落盘，升级获批改返回重跑结果，不再留下无人引用的落盘文件；沙箱拒绝判定改看完整
捕获的输出——此前 stdout 超过 30,000 字符时，stderr 里的拒绝行被内联截断切掉，既不问升级
也不给提示（早于 plan 272）。两条真实沙箱回归在旧实现上先红后绿；kloop-core 库测试 1,357 项
通过，clippy 通过。教训 368。

**Plan 282 ✅：DeepSeek 初审的轮数（2026-11-10，预载不采纳）**：15 次初审里读代码的单调用
轮占大头，3 次全程单调用（两次撞 80 轮上限）。直接探针 24 次请求全部一次发 4 个调用，两个
上游路由都正常，示范“逐个调用”也压不住并发：路由与单轮模仿两种解释都不成立。预载改动
（diff stat、代码按 `git diff -W` 带完整函数、其余 3 行上下文）对照 8 次初审：墙钟中位数
P/A = 1.24，已知缺陷 A 4/6、P 2/6，不采纳。这 8 次没有一次单调用（合计 3/23 出现过），
同一提交轮数可差 29 对 80，单次对照测不出小改动。两份报告独立发现 deny/ask 规则只看
value 视图，循环加 `env` 的写法在 bypass 下绕过 deny，已修复（`bound_risk_argv`），
kloop-core 库测试 1,355 项通过。教训 367。
**用户 2026-11-11 定：保持现有 `/code-review`，审查流程实验到此为止**；不再测“同一提交两次独立
审查合并”（plan 272 显示单次约四成、合并可到 7/8，但时间翻倍），除非用户重新提出。

**Plan 281 ✅：复核证据换成初审实际读过的代码（2026-11-10，无明确收益）**：新入口
`rollout-recheck` 对同一份初审账本，用 rollout 里实际读过的行（read_file 行号、补丁实际
显示行、`sed -n`/`git show` 片段、grep 命中行）替代固定窗口，与 plan 276 的 A 组配对。
四个新提交里两个初审撞上 80 轮上限（每轮只发一个调用）；另两个 A、B 整包交付都是 0/2：
A 一次窗口超预算、一次引用越权，B 两次都只因一条引用越界作废。按冻结条件记“无明确
收益”，停止这条线。已知缺陷大多没进初审账本，复核无从救回；瓶颈在初审。不计分的
观察：B 组两次都确认了 `exec` 后接 shell 的敏感读取绕过，HEAD 上实测成立，已修复：
`analyze_wrappers` 剥离 `exec [-cl] [-a name]` 与 `builtin`，kloop-core 库测试 1,354 项通过。
执行中放宽过一次配对检查（A 组准备阶段失败也可配对），已在 plan 记录。82 项 Python
回归通过；未编译 Rust。教训 366。2026-11-11 复审：证据提取最终只计来源与行号明确的读取（read_file、
grep 工具、bash 输出里绝对路径的 路径:行号:），不再从命令推断 sed/cat/git show 的来源，bash 相对路径
与 git 补丁（基准取决于 cwd、git -C、diff.relative）也不计；配对复核沿用 A 组交付设置。本计划两份
B 组证据没有一行能从输出直接确认来源（按最终规则组不出 B 组证据），最严格推断下仍有约四分之一
无法确认，交付 0/2 的结论不变。

**Plan 280 ✅：安全性与正常功能分开判断的有界对照（2026-11-10）**：先冻结一段
通用新要求，再选三个未用于前轮调参的历史提交，各一正一负、两组各两次，共 12 个
客户端真实请求，沿用结构化文本、65,536 + xhigh，无客户端重试。整包旧 5/6、新 6/6，
有效核心缺陷确认却均为 5/6；新组一份承认缩小后返回越界坐标但要求消费方证据，
判 unresolved，旧组对应包因缺引用失败。已交付对照均无误报（旧覆盖 5、新覆盖 6），
附带解释仍需修订。新增有效确认 0 次，未满足预定跨至少两个提交增加 2 次的条件，
**不采用新要求，暂停继续增加提示和机制**，原实验入口保留。已知输出 113,863 token、
累计请求执行 826.5 秒；两份回执报告内部失败切换且消耗未知，同字节输入计数也有
差异，不能据小幅波动宣称省成本。固定请求、配置、24 个 Git 来源范围与原始流终态
核对通过；仅记录实验和文档，无运行代码变更，未编译或跑测试套件。详见 plan 280。
教训 365。

**Plan 279 ✅：交付边界核对与结构化文本（2026-11-10）**：新增离线 `stream-audit`，
旧六份捕获的七次函数参数在各流表示与终态全部一致，异常已在接口边界，尚不能分清
模型生成和服务端转换。五次真实请求沿用 65,536 + xhigh：同历史最终交付文本 2/2、
函数 1/2；R3 函数用满输出预算，文本交付却仍以“更保守”错排 HOME 误拒。合成两组
主要标签正确，附带解释/严重度仍有问题。总输出 73,234 token、累计执行 433.4 秒，
失败全部计入，非缓存输入差异不支持只看输出宣称更省。新增显式
`--decision-contract --decision-text`，保持相同本地验收与可选单次修复；默认和生产入口
不变。74 项 Python 回归通过，未编译 Rust/跑全量；新入口补查全程和文本修复只做
局部 HTTP/回归，真实请求是冻结最终历史的开发对照。下一步重点回到正常输入行为
被错排的推理，并在未见材料上验证。完整协议见 plan 279。教训 364。

**Plan 278 ✅：结构化裁决与同输入比较（2026-11-10）**：新增显式 `--decision-contract`，
通过动态函数 schema 约束候选/字段/来源与行范围，强制确认和排除写同一输入的前后
行为；另可显式 `--repair-decision` 额外一次纯提交修复，所有原文和成本保留。62 项
Python 回归通过，未编译 Rust 或跑全量。真实采样仍为 65,536 + xhigh：旧 worktree、
R3 与新合成材料三对，旧/新各 1/3 整包通过；新组 worktree 通过但仍有错误附带论证，
R3 正文找到 HOME 误拒却漏交对照，新合成返回非法参数。两次单次修复又分别出现非法
JSON、重复提交，均停止。含兼容请求共 38 次，输出 94,982 token、累计执行 748.9 秒。
没有证明交付率、召回或成本改善，生产入口不变；下一步先核对模型生成/工具参数
转换边界，再扩大审查实验。完整协议与失败见 plan 278。教训 363。

**Plan 277 ✅：独立复核按需补取固定证据（2026-11-10）**：外层显式 `--evidence-tools` /
`evidence-recheck` 开放固定两版 Git 与 Cargo.lock 校验归档的只读查询；缺来源明确报缺，
有请求/调用/字数预算并预留无工具裁决，生产入口不变。49 项 Python 回归与真实本机
采样探针通过，实际仍为 65,536 + xhigh；未编译 Rust 或跑全量检查。原协议六次 + 引用
提示修正后两次，共 35 个真实请求、75 次工具调用，2 个整包通过/6 个失败，输出
182,124 token、累计执行 1,518.8 秒。三个补查 worktree 正文都通过依赖实现纠正 closed
TaskTracker 误报，但整包先后因跨候选引用或缺必填字段拒收；正例 R3 两组都以“更保守”
错误排除真实 HOME 误拒。补查能闭合依赖事实，未证明提高召回、降低耗时或稳定交付；
所有失败保留，不放宽校验或重试。下一步优先裁决格式与具体输入前后行为，保留实验
入口，详见 plan 277。教训 362。

**Plan 276 ✅：自动准备独立审查复核（2026-11-10）**：新增 benchmark 外层 `pipeline`：
初审输出机器账本，仅把 excluded 的中性问题与固定源码锚点自动转成两版证据；不人工
补候选或选片段。本机捕获真实二进制的采样字段（本轮 65,536 + xhigh），复核无工具、
隐藏原裁决，失败保留、不重试；共享循环与内置 skill 不改。新样本各一次：worktree
初审 73 轮交付 3 个确认/12 个排除，首次材料跨候选重复窗口超字符预算；修正去重、
保留相同源码行集合后，用 `pipeline-recheck` 从原报告恢复一次，207.1 秒交付。3 个新
确认中 1 个明确误报 closed TaskTracker、2 个论证不足，不计新增有效缺陷；7 个排除的
主要结论可接受但有两处附带解释不严，2 个 unresolved。问答显示样本 80 轮触顶未交付，
不换样或重跑。另保留两次未发真实 API 的本机探针事件模拟失败。两次初审 + 一次复核
已知输出 209,676 token；worktree 累计执行 1,009.7 秒（不含修脚本间隔），没有证明
省时、减少漏报或适合接入生产。29 项 Python 回归通过，真实本机二进制探针通过；未
编译 Rust 或跑全量检查。详细协议、恢复过程与人工验收见 plan 276。教训 361。

**Plan 275 ✅：按正常请求预算验证候选复核（2026-11-10）**：用户指出输出上限应大于 8,192。
本机 HTTP/SSE 捕获现有 kloop 二进制实际发送 65,536 + xhigh；旧两轮只沿用配置的端点、
鉴权、模型，high、短输出和 120 秒截止均为实验另设，不能代表正常运行条件。新完整组
复用四份材料，按 300 秒开流、900 秒空闲、1,800 秒整次截止各跑三次：12/12 交付，无
截断或超时；R3 三次耗时 171–228 秒、输出 23,504–30,311，均超过旧时间与输出限制。
人工核对 27 条判断：14 次有效确认、12 次正确排除，另 1 次虽然标签正确，但误称普通
`cat rel` 会因 cwd 未知而拒绝，不能作为有效 finding。历史四个漏报三次分别救回 4、4、3。
完整组中位 62.5 秒，已知输出 137,394 token；另保留首批六次传输/捕获失败，未取得 usage，
共 18 次尝试，不能抹去失败或宣称省 token。获得许可后完整组在外层沙箱之外执行，首批
失败的根因未确认。前两轮结果保留并补适用范围更正；没有接入生产审查或改采样默认。
只做真实验证和文档更正，未编译或跑测试套件；完整方法与局限见 plan 275。教训 360。

**Plan 274 ✅：候选复核输出预算对照（2026-11-09）**：用户提出提高输出 token，使用已授权
kloop 端点、鉴权和模型另跑 12 次；复用四份冻结材料，请求体仅输出上限不同，
8,192 → 16,384，high effort、120 秒不变。有效交付 8/12 → 10/12，人工核对 23 个
已交付判断全部正确（13 次确认、10 次排除）；开发组四个历史漏报按三次试验分别救回
4、3、3 个。R3 从 0/3 到 1/3，成功调用
输出 11,169 token；另两次分别超时和耗尽 16,384，没有正文。新组中位 44.6 秒，但 R3 中位
118.1 秒，各请求时长合计由 631.3 增至 670.4 秒；历史对照不能证明提速，超时 usage 未知，
也不能声称省 token。脚本增加 `--max-output-tokens`，默认仍为 8,192，实际预算与截止进入
元数据；没有自动接入 `/code-review`。14 项 Python 回归通过，含真实子进程 + 本机 HTTP；
未编译 Rust 或跑全量检查。完整协议与局限见 plan 274。上述 high、短截止及输出上限均为
实验另设，并非正常 kloop 的实际配置；后续纠正与验证见 plan 275。教训 359。

**Plan 273 ✅：独立候选复核实验（2026-11-09）**：沿用用户指定的 kloop 端点、鉴权和
DeepSeek 模型，实验另设 high effort，对四组 9 个冻结候选各发 3 次真实请求，无工具、
无原裁决/答案标签、不重试。
8/12 请求交付有效裁决，4/12 把 8,192 输出 token 全用在推理而没有正文（R3 全部失败）。
开发组 4 个历史漏报，在三次试验分别救回 3、1、3 个；留出缺陷 3/3 确认。人工核对全部
18 个已交付裁决：10 次正确确认、8 次正确排除，无误报；对照只实际覆盖 3/4 种，不能把
未交付裁决当作排除。单次 34.6–63.2 秒，中位 55.9 秒；人工选片段成本未计入，不能声称
端到端召回和速度已改善。决定保留显式 benchmark 入口，不默认接入 skill 或共享调度。
脚本准备时 12 项 Python 回归通过；此次只做真实实验与文档更新，未编译或重跑测试套件。
完整协议、结果、预算失败与局限见 plan 273。教训 358。

**Plan 272 ✅：DeepSeek 审查完备度对照 opencode（2026-11-09）**：同事反馈同一 DeepSeek
模型下 opencode 审查更完备。读 `refs/opencode` 后用新脚本 `scripts/review-bench.py` 实测
（合成仓库 12 次、三个真实缺陷提交 11 次、推理回传探针）。召回上没有复现差距：真实提交
已知缺陷 A 3/8、opencode 提示 4/8，单次约四成且方差大于组间差异；可复现的差别是 opencode
提示更快（真实提交快 25–37%），并把次要问题列成 Low，kloop 写进 Excluded。kloop 漏报 13 个
里 12 个是调查后排除，文字条款（含新写的 P7）管不住。轮内推理回传在当前网关生效。
实施：P1（skill 写明未跟踪文件）；P4（bash/PowerShell 截断时把捕获全文写进 offload 存储并
在说明里给路径，流捕获上限 150,000 字节 → 1 MiB；真实提交 11 次里 6 次 diff 被截断）。
审查顺带发现的两个缺陷已修：`/context` 分行明细按 base64 估图片（改用 history 的
`estimate_block_tokens`）；`env -S`/`--split-string` 绕过敏感读取硬拒绝（字面写法早在 85d7a2b
之前就存在），以及循环绑定后 `env "$w"` 包装的危险命令在 manual 下不经确认（危险判定改为
同时看 syntax 视图）；复审跟进补了未知选项之后的 `-S`、长选项缩写，以及
`-uSSH_AUTH_SOCK` 的误拒；第二轮复审又补了不完整包装器后接 `sh -c` 的整类绕过（env 选项簇按
getopt 定位，其余不完整分支遇到可能进入 -c 模式的 shell 即未知执行体），kloop-core 库测试 1353 项
通过；第三轮让 `env -a`/`--argv0` 与 `-C` 一样使嵌套分析的 HOME、cwd 未知（argv[0] 为
`-bash` 时是登录 shell）。速度与排除复核按用户“尽量快”的要求不改。验证：`kloop-core` 相关
349 项测试在外层执行沙箱之外通过，fmt 与 kloop-core clippy `-D warnings` 通过；未跑
workspace 全量、parity 与真实 API。教训 354–357。

**Claude thinking 签名与网关兼容（2026-11-06）**：开始块可以不带签名，后续
`signature_delta` 原样累积；默认 `thinking_signature = "required"` 在完成时检查最终
签名，发送历史也会提前拒绝无签名正文。原始 SSE 对照确认，真实网关有时整块缺签名，
但实测把该块连同工具结果原样回传，后续回答仍能完成。为保留推理文本，新增仅用于
Messages profile 的 `thinking_signature = "optional"`：允许无签名完成块按原 provenance
入库、回放，并在取消或失败的部分历史中保留。未完成的推理增量仍不入库；默认严格
校验、已有签名、坏类型和流结构约束保持。没有添加丢弃推理的显示事件，也不伪造签名
或将推理转成普通正文。配置只对声明它的 provider 生效，不按模型名或端点域名猜测。
HTTP 回归覆盖无签名工具回合及下一次请求的完整消息；core 的本机 HTTP 回归覆盖
主/子 agent、连续有/无签名块的显示和历史、取消后的已完成块保留；配置回归覆盖默认、
显式值、其他 rail 和坏类型。DESIGN、demo 同步。外层执行沙箱之外 `make check` 全绿
（fmt、clippy、workspace debug 全量测试、Anthropic HTTP 契约 36 项、本机 parity
baseline verified）。直接 API 已成功回放真实无签名块；当前 provider 的新策略实测
通过工具调用、成功/失败结果、thinking 回放和图片，但有界复测均返回有签名块，未再次
触发真实无签名分支。
网关接受请求不等于确认内部使用了无签名推理，不能据此承诺效果或缓存命中无损。
签名策略现写入持久化 route receipt：同 profile 从 optional 改回 required 后，重开产生
新 revision；采样与压缩的请求视图按消息过滤含无签名正文的推理，正文和工具回合保留，
原始历史不改写，切回 optional 可恢复。旧 receipt 缺少策略时首次重开补记策略，不会
直接把缺席当作 required；仅有已签名推理的历史保持完整回放。补齐两项 core 定向回归，
provider 的拒绝测试改为携带匹配 provenance 并核对签名错误，避免被前置路由校验截获。
本次修复的局部验证全绿：history 37 项、provider_route 15 项、Anthropic 本机 HTTP
契约 36 项；修改前新增回归已复现两种策略被视为同一路由。未跑全量检查或真实 API。
教训 346–348、350、353。

**Plan 254 ✅：provider 三条轨去重与流解析性能（2026-11-06 补齐缓存）**：第 1–5 条于
2026-11-05 分成两个提交完成：先性能，再去重，当时现有 `provider/tests/*` 一行未改。
第 6 条（Anthropic 第 4 个缓存断点）最初跳过，现已按用户授权补齐，验证说明见本节末。
SSE 解析不再逐帧 `drain` 后 `collect` 成 `Vec<u8>` 再 `String`，也不再为多行 data 建
`Vec<String>` 后 join：帧直接在缓冲上校验 UTF-8、就地解析，消费前缀在 `feed` 结束时一次
dropped，每个 payload 只长一个 `String`。一个 chunk 含几千帧时旧实现是整体平方的 memmove，
新增回归用 5000 帧钉住结果（不断言耗时），另一条钉住同 chunk 里完整帧先于残片交付。
去重方面：Anthropic 的 `content_block`/`delta` 不再为换 `&Value` 整份 clone；三条轨的完成
块不再保留整份 `AssistantBlock`（大 `write_file` 入参会随 clone 复制两遍），只记
`CompletedToolCalls` 的 (id, name, 输入是否对象)，Responses 另用 `landed_output` 代替
“完成块非空”判断；Chat 轨删掉只写不读的 `text` 缓冲。`lib.rs` 收进 `Rail`（协议前缀、
required_str/required_u64/event_type）、`display_conflict` + `DisplayKind`、带
`EmptyIdentity::{Deferred,Rejected}` 的 `lock_identity`、`openai_usage` + `UsageFields`、
`image_data_url`、`error_prefixed` 与 `tool_fields`，三个 adapter 只留调用点。可观察变化只有
少数内部错误措辞统一（例如 `usage missing prompt_tokens` → `usage missing or invalid
prompt_tokens`、Chat 的 `tool id changed during streaming` → `tool id changed`），测试均按
错误类型断言，无需改动。第 1–5 条完成时在外层执行沙箱之外 `make check` 全绿（fmt、clippy、
workspace debug 全量测试 2257 项通过、6 项 ignored，本机 parity baseline verified），
当时未做真实 provider 验证。教训 344–345。

第 6 条补做：tools、system 和最近两条消息各占一个断点，消息只标最后一个可缓存顶层块；
thinking、redacted_thinking、空文本跳过，无合适块时不回填更早消息。标记只进发送视图，
缓存关闭和五分钟 TTL 约定不变。更新完整 HTTP 请求期望，新增两条序列化回归，覆盖大批
工具调用、多块尾部和不可标记块；HTTP 回归在实现前先红。DESIGN、plan、provider 注释同步。
本次外层执行沙箱之外 `make check` 全绿（provider 单元 61 项、Anthropic HTTP 契约 34 项，
本机 parity baseline verified）。使用现有配置的直接 API 对照确认四断点可读取缓存；总输入
计数有波动，未量化收益。最初两次流式复测在首轮因上游无签名 thinking 失败；后续当前
provider 已完整通过工具调用、结果回传和重复请求，包含有签名 thinking 的原样回放及
缓存读取。追加定向复核固定请求正文、请求头和会话标识，核对正文摘要及原始 SSE：
开启和关闭 thinking 都能读到缓存，三/四断点也都成功读取；但相同正文的重复请求仍会
出现总输入计数和响应形状变化、重新建缓存，不能可靠量化额外断点收益。零读取已在
原始响应中出现，不能归因于本地 SSE 统计丢失；计数和响应形状变化的具体来源仍未确定。
用户确认上游不保证落到同一账号，缓存按尽力命中处理：切换缓存作用域时允许重新预热，
零读取是正常结果，不为命中报错或重试。客户端请求、回放和缓存读取路径的功能验证已
完成，不再以账号粘性或连续命中作为完成前提，也不承诺实际收益。响应缺少 workspace
标识，诊断首响应未提供 diagnostics，后续空值不能视为有效对比结论。
上游仍偶发返回无签名块，显式兼容策略见本节开头。实验未改动本机配置；追加复核仅
跑真实 API 对照，未编译或运行 `make check`。教训 349、352。

**Plan 253 ✅：provider 流式读取与请求构造（2026-11-05）**：八条审查项全部成立。Chat 轨
收到 `finish_reason` 后改为继续读 usage 尾帧，`SseFrames::finish_after` 给 5s 绝对宽限；
终端之后的尾帧读取失败(超时、断连、未终止的 `[DONE]`)以已有结果收尾，只有 usage 丢失，
已读到的坏帧/语义帧仍 fail-closed。provider 测试新增原块传输夹具(独立 flush + 50ms 间隔)，
旧行为下 usage 会丢。三条轨 `tools` 为空时省略字段(压缩原本发 `[]`，按 schema 校验的端点
直接 400)；辅助缓存计数 null/缺失按 0，类型错误仍报协议错；Anthropic `message_delta` 的
累计 input/cache 覆盖 `message_start`；配额措辞把裸 `billing` 换成五个短语，带
`/account/billing` 链接的免费层 429 恢复重试；SSE 只有 `data:` 行才派发，`event: ping`
不再解析。Chat 输出上限字段做成 profile 键 `output_cap_field`(默认 `max_tokens`，仅 chat
轨，官方推理端点可切 `max_completion_tokens`)；错误体读取独立 30s 超时。审查跟进修了三处：
`serde_json::Map` 缺键下标会 panic(required usage 改用 `get`)，尾帧宽限只忽略传输/超时/
未成帧残片(完整坏帧、超限仍 fail-closed)，缓存明细父字段先验证类型再读 null。外层执行
沙箱之外 `make check` 全绿(fmt、clippy、workspace debug 全量测试、本机 parity baseline
verified)。真实 API 未实测。教训 340–343。

**Plan 252 ✅：worktree 健壮性（2026-11-04）**：`git worktree list` 现在逐条容错，
canonicalize 失败的条目（手工删掉的目录、未挂载的卷）在列表阶段跳过，不再让同仓的
create/enter/exit/finish 一起报“canonicalizing registered worktree”；仓库根单独解析，
第一条注册不可用时明确失败，不会把 linked worktree 提升成根。`enter_worktree` 的相对
`path` 先拼 `effective_cwd()` 再 canonicalize，覆盖 server 多 cwd 与树内 `../second`
切换。`remove_managed_locked` 拆成“调用方已校验”的 `remove_verified_managed_locked`，
`finish` 不再在同一把锁内验两遍 provenance，git 子进程从 8 个降到 6 个（线程局部计数
回归钉住）。异步路径的 canonicalize 改 `tokio::fs`，`info/exclude` 的 flock + 读改写整体
进 `spawn_blocking`；`compute_overrides` 改 async 并复用 live permission policy 的父
identity，只对 worktree 做一次探测且放在阻塞池。第 5 条按用户确认走细化版 (b)：只有
决定性忽略规则本身指名一个目录（`target/`、`secrets/`、`tmp/`）时才算构建产物，纯产物树
随树删除并在 Note 列出目录名；`/*`、裸名规则、最后一段没有字面字符的目录规则（不论覆盖
全部目录如 `/*/`、`?*/`，还是只覆盖一类如 `[!.]*/`）和 ignored 文件都仍算内容（一次
`git check-ignore -v -z --stdin` 逐条判定，输入加 `./` 防 pathspec magic，失败则全部保留）。接受“看写法不看用途”的边界：
`secrets` 保留而 `secrets/` 丢弃，不引入构建目录白名单。顺带把 `worktree remove` 的参数
也过 `git_compatible_path`，对齐 add/rollback 的 Windows 路径格式。新增 8 条回归
（失效注册、相对 path、finish 单次校验、ignored 目录丢弃、宽忽略规则保留、逐条分类、
通配目录规则保留、冒号开头目录）和一张规则判定单元表。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace debug 全量测试，core 1343 项，本机 parity
baseline verified）。DESIGN 的 worktree 生命周期、path 解析、注册表容错与删除判定已同步。
Linux 与 Windows 未实测。教训 333–339。

**`-c` 定位补两处（2026-11-04）**：复审指出上一条的两个问题。一是附着的 `-o`：
`zsh -c -oshwordsplit 'cat .env' unused` 按字母 o 的个数吞掉了正文，返回“不在 -c 模式”，
敏感读取放行而 zsh 实际执行 `cat .env`（父提交同样存在）。本机实测 `o` 后还有字符时 bash 取
下一个词、zsh 取簇里余下的部分，现在只认三者一致的簇尾 `o`，其余形状走“可能进入 -c 模式
即未知执行体”。二是启动文件：首个选项不是 `-c` 就判 home 未知，使
`bash -euo pipefail -c 'cat "$HOME/public.txt"'` 被硬拒绝；现在只有 `-l`、`-i`、`--login`
让启动文件未知。两条权限层回归换回上一版 facts.rs 均先红。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace 全量测试，core 1334 项，本机 parity baseline verified）。
教训 332。

**循环绑定移到分析阶段，`-c` 正文按 shell 选项定位（2026-11-04）**：审查上一条修复时发现，
分析结束后才改写风险事实，会漏掉分析阶段从同一个词推导出的结论：
`for s in 'cat .env'; do bash -c "$s"; done` 的正文从没被当脚本分析，绑定后反被当普通参数
逐个查路径，敏感读取硬拒绝降成放行（Bypass）或询问（Manual）。现在分析时就绑定：正文里
每条命令和重定向按每个值各展开一份，再走包装器剥离、嵌套 `-c` 递归等整套流程；只展开顶层
脚本，值个数 × 正文引用次数至多 64（取代原来的 32 个值）。不改变量的命令白名单收成
`preserves_variables`，与语法检查一起在 `literal_loop` 里决定能否绑定。顺带修了更早就有的洞：
`-c` 正文原先只认 `shell -c|-lc 脚本` 正好三个词，`bash -e -c 'cat .env'`、`bash -c -- 'cat .env'`
的正文同样被当普通参数放行；现在按 sh/bash/zsh 共同的选项语法定位（本机实测三者一致），
认不出又可能进入 `-c` 模式的形状按未知执行体硬拒绝，严格授权不变。新增回归：循环里的
`bash -c`/`env bash -c`/`sh -c --`，字面的 `bash -e -c`/`bash -c --`/`bash -O … -c`，以及
`bash -euo pipefail -c` 不误拦；两条权限层回归换回旧 facts.rs 先红。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace 全量测试，core 1334 项，本机 parity baseline verified）。
Linux 与 Windows 未实测。教训 331。

**固定循环测试名的敏感读取误拦修复（2026-11-04）**：逐项执行
`for t in first second; do cargo test -- "$t"; done` 时，未知变量原先统一按可能读取敏感路径
硬拒绝。现在 shell 的风险事实只对单个有限字面 `for` 枚举独立的双引号标量变量：至多
32 个固定非选项值，只推定普通小写标量名（排除 shell 特殊参数），正文及脚本其它部分
不能含变量改写、动态命令、未建模的裸命令或状态语法。
命令参数、读写重定向共同细化；严格分析仍 opaque，原未知词身份仍用于 deny/ask，
没有 Cargo 或测试参数的通用豁免。新增 4 条回归覆盖原命令、敏感读写、deny、变量改写、
特殊参数、动态列表与枚举上限；原命令的回归修前先红。外层执行沙箱之外 `make check`
全绿（fmt、clippy、workspace 全量测试，core 1332 项，本机 parity baseline verified）。
Linux 与 Windows 未实测。教训 330。

**Plan 251 ✅：会话持久化与恢复（2026-11-03）**：复核后第 1 条有一半已过期——`thread/start`
现在在 `spawn_thread` 里就写 initial route，不再等第一轮；仍成立的是 claim 建的文件被
`path.exists()` 判成别人的，空线程退出不删，以及硬杀留下的「只有 preamble、没有 route」
文件被空 timeline 判成损坏。`new_with_runtime_pending_route` 改收 `ClaimedSession` 并显式
`preexisting = false`；空 timeline 在没有任何消息/usage 时读成空会话，首行就不完整的文件
仍然拒绝（否则恢复会把整份垃圾截成 0 字节）；`thread/list` 先筛可读再分页，坏文件不再
缩短一页。rewind 换路由失败时回退到分支 timeline 自己的最后一条 receipt（经
`ProviderCatalog::restore_route`），不再拿旧会话的当前 route 给分支消息盖 provenance。
`session_digest` 改 `read_until` 到 bytes 再 `from_utf8`，坏行跳过；列表与 `--continue`
都改走 digest，`--continue` 惰性迭代到第一个可用会话就停（因此 `--list-sessions` 不再报
消息数，plan 162 的旧理由被 251 取代）。`Rollout` 失败 append 后中毒，后续写入一律拒绝。
resume 改为先取租约、再只读一次：`inspect_session_for_writing` 持有租约返回
`SessionRead`，`recover_for_writing` 只接受带租约的读；`PairingRepair` 不再复制
messages/terminals，`ResumedSession` 只保存 snapshot 一份，`resume_options` 借用快照。
会话文件自身就是锁：writer 在生命周期内持有 transcript 的独占 flock，不再产生
`.lock` sidecar，空会话 Drop 先释放再 unlink（见教训 317）。
新增 12 条回归（core 7、CLI 2、server 3；其中 resume 只读一次用按路径计数夹具，失败
路由 adopt 用只读文件强制 append 失败，锁行为钉“不产生 sidecar / 恢复不创建缺失文件”），
另把两条 Drop 锁断言加进既有测试、两条旧测试随新语义更新。外层执行沙箱之外 `make check`
全绿（fmt、clippy、workspace 全量测试，core 1324 项、TUI 314、server contract 46 项、
2 项真 provider ignored，本机 parity baseline verified）。DESIGN 更新 preamble/锁/损坏首行、恢复只读一次、digest、
rewind 路由回退段落。Linux 与 Windows 未实测。教训 315–321。

**Plan 251 审查跟进（2026-11-03）**：三条审查意见都成立并已修。server 的 `thread/start`
失败路径不再按路径二次 `remove_file`——线程文件从 claim 起归 writer 所有，`spawn_thread`
失败时 History 的 Drop 会删；再删一次会误伤同秒复用 ID 的另一进程会话。会话锁的读取、
截断、追加全部改走租约持有的 transcript 句柄，不再按路径重开；空会话仍在持锁时 unlink，
失败就留下空文件（不释放租约重试）。这样“unlink 后同秒复用 ID”最多让后到者写进一个已脱离名字的
inode（丢一次空会话的续写），不会让两个 writer 落到同一份 transcript。CLI 改走
`History::adopt_or_initialize_provider_route`，与 server 共用“无 timeline 就写 initial
route”的分支，preamble-only 文件现在 CLI 也能 resume。常驻 fd 让“改权限/删父目录”不再
能失败写入，失败注入改成 test-only `inject_append_failure`；新增 writer 跟随 lease、
无 timeline 初始化、CLI 端到端 resume 三条回归。教训 322–325。

**Plan 251 审查跟进二/三与 Windows 校验（2026-11-03–04）**：租约抽成 `SessionLease`：
Unix 锁 transcript（flock 是 advisory，没有 sidecar），Windows 锁 `.lock` sidecar、
transcript 保持可读（`LockFileEx` 是强制锁，直接锁 transcript 会挡死 thread/read、
thread/list 和 fork）；两平台的读取、截断、追加都走租约持有的 transcript 句柄。抢锁失败
的 writer 不再清理文件——Drop 要求 `lease.is_some()`，文件归抢到租约的一方。空会话清理
只在持锁时做一次，失败就留下空文件，不再释放租约后重试（重试会删掉同秒复用 ID 的新会话）。
CLI 与 server 共用 `History::adopt_or_initialize_provider_route`。新增回归：writer 跟随
lease、无 timeline 初始化、CLI 端到端 resume preamble-only、抢锁失败不删文件、清理失败
不重试。Windows 目标用 `cargo-xwin` + MSVC SDK 实测 check/clippy 零警告，并新增按需手动
`make check-windows`（workspace clippy `-D warnings`，缺工具跳过，**不进门禁**）。验证：
`make check` 全绿（core 1334、TUI 314、server contract 46、2 项 ignored，本机 parity
baseline verified）。教训 326–329、333。

**Plan 250 ✅：agent 主循环与上下文估算（2026-11-03）**：`run_turn` 在 stage pre_turn
hook 上下文之前记下 `input_staged`；“整 turn 撤回”现在要求输入确实仍是 staged
（`input_staged && has_staged()`），调用方已自己 `record` 输入时不再把 hook 上下文误当成
可撤回输入：中断照样写 terminal，并丢掉这一轮 stage 的 hook 上下文，下一轮
`take_staged().next()` 拿回的是用户新输入。图片估算改为每张固定 1600 token，
`ContentBlock::Image`（含 tool_result Blocks 内嵌图）不再序列化 base64；`/context`、
预测压缩与 `keep_from_index` 同步回落。主请求 `Sampled::Overflow` 现在把请求
真正发出前的 `estimated` 写进 `note_overflow_at`（预测压缩与轮首提醒之后重算），
实测上限不再只由摘要请求提供，也不再记录压缩前的尺寸。文本统一成
`answer_segments` + `answers_continue`：紧跟截断/流恢复的轮次直接续接，其余轮次另起一段，
续接里的纯空白按内容保留（`" "` 不能 trim 掉），成功与错误出口都从同一份
`deliverable_text()` 取结果，A1/A2/B+tool/C 保留 `A1A2B\n\nC`，reasoning-only 的失败
出口也不再丢已产出文本。
`shrink_to_newest` 退到 0 时把首个 assistant tool_use 及其
tool_result 整体丢掉再继续，只有请求本身就是这一对才报“无法再缩”。结构化 turn 校验
通过的值存入 `accepted_structured`，迟到消息把 turn 拉进下一轮后若模型直接 EndTurn，
仍以该值 Completed；结束取缓存值前还要再走一次 `keep_going_for_late_work()`，关闭
采样期到达的消息而不是越过它。新增 6 条首轮回归（3 条在当时的 `agent.rs` 上先红）
与审查后 5 条回归（在上一提交上均先红，含纯空白续接）；外层执行沙箱之外 `make check`
全绿（fmt、clippy、workspace 全量测试，core 1317 项、TUI 314 项、TUI PTY 25、
plain PTY 8，本机 parity baseline verified）。DESIGN 更新估算、溢出上限、撤回语义、
截断拼接与结构化输出段落。Linux 与 Windows 未实测。教训 309–314。

**Plan 249 ✅：资源守卫与工具 future 可丢弃契约（2026-11-03）**：core 新增
`cleanup::RemoveFileOnDrop`（创建即生效、成功 `disarm`），后台 bash 的 `bg-*.out`、
rewind 的 fork 分支与 server `thread/fork` 的 fork 文件都由它兜住失败出口；rewind 的
取消分支不再手写删除。异步 worktree 清理按用户确认选 (b)：`Config` 新增
`cleanup_tasks: TaskTracker`（workspace 打开 `tokio-util = ["rt"]`），前台
`run_agent` 与 workflow `agent` 的 worker 只跑子 agent，supervisor 持有 worktree、
`finish` 并补发 agent-end 后登记进 tracker；`shutdown_background_work` 先 `close()`
再按现有 2s 上限等待。四类回归覆盖取消后的树/分支与 agent 行、关闭 registry 的空文件、
两个 rewind 失败出口与 server fork 的 resume_options 失败。审查补丁把 `worktree::create`
的后续验证纳入守卫：`git worktree add` 返回成功后才建立 `CreationGuard`，取消落在
`verify_provenance` 时由 tracker 执行 `worktree remove --force` + `branch -D`，add 自身 `kill_on_drop`。
add 失败或完成前取消都不按名称回滚（进程内锁不跨进程，同名资源可能属于另一个创建者），
回滚沿用 5 次短退避重试；保留脏树/清理失败以及成功保留的 Note 都无条件发布，不再依赖
无人读取的返回值。新增竞争取消回归核对成功方的文件内容与分支指向；add 后取消的回归
继续覆盖已确认所有权的清理。已知缺口：add 失败或运行中取消时可能留下本次调用的部分
资源；已启动的回滚超过重试预算后不再上报。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace 全量测试，core 1307 项、TUI 314 项，本机
parity baseline verified）。DESIGN 增加「Dropped tool futures (Plan 249)」。此前一次
parity 的 `explicit fixture restore` 自检偶发失败，单独重跑 `make parity` 通过（同
plan 242 记录的本机偶发），提交前最后一次完整 `make check` 干净通过。Linux 与 Windows
未实测。教训 304、305、306、307、308。

**Plan 248 ✅：文本、路径与文件 helper 收口（2026-11-03）**：protocol 新增
`char_prefix` / `clip_chars` / `hex_lower`，core 新增 `paths::{lexically_normalize,
expand_tilde, display_with_tilde}`。十多处按字符截断、六处 hex、三份路径规范化、
CLI import 与沙箱的 `~` 展开都改调共享实现；notebook/history/closest/web 的复制
删除。`context.rs` 改用 `str::floor_char_boundary`（1.98.1 已稳定），越界或非字符边界
的索引由标准库回退到最近的边界。`resource_id::replace_atomically` 合并 session label 与
`info/exclude` 两处原子替换，并沿用目标已有权限位——`.git/info/exclude` 不再从
0644 变成 0600；该回归在关闭 `set_permissions` 的版本上先红。`ScheduledOrigin`
并入 `ScheduledTaskOrigin::label()`，`id_prefix` 删除，skills 描述截断共用
`skills::abbreviate`。TUI 路径缩写改用 `std::env::home_dir()`。外层执行沙箱之外
`make check` 全绿（core 1299、TUI 314，本机 parity baseline verified）。Windows
未实测。教训 302、303。

**Plan 247 ✅：git 调用收成一个入口（2026-11-02）**：core 新增 `git` 模块，`-C`、清空
12 个仓库选择/配置注入变量与固定 locale 都在一处；`hermetic_command` 额外压掉全局与系统
配置供身份探测，普通 `command` 保留用户的 Git 配置给 worktree 与启动快照。worktree、CLI
的 `git_info`、TUI 分支都改走它，Windows verbatim 路径转换与测试 Git 环境钩子一并挪入。
`WorkspaceIdentity` 新增 `git_root()`（只有探测成功的 worktree 才返回 checkout root）与
`scheduler_key()`（即 `session_partition()`）；按用户决定不兼容旧 key，旧 scheduler 目录
不再读取。`find_git_root` 删除；`gather`、权限、信任、会话分区与调度共用
`run_front_end` / server 每线程各解析一次的同一身份，`SessionStore` 新增 `*_with` 入口。
测试夹具全部改走统一入口，宿主机的全局配置不再影响 seed commit。审查补了两处：Hermetic
store 的 `dirs`/`ensure` 必须在分支之后才解析身份，否则 `--mock --serve`、
`--mock --list-sessions` 也会启动 Git；TUI 夹具恢复被误删的 `env_clear`、HOME/XDG 与空
`core.hooksPath`，挡住 `GIT_TEMPLATE_DIR` 这类没进统一名单的宿主输入。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace 全量测试，core 1296 项、TUI 313 项，本机 parity
baseline verified）。Linux 与 Windows 未实测。教训 299、300、301。

**Plan 246 ✅：指令文件与注入的信任边界（2026-11-02）**：项目/本地指令文件现在按
canonical 落点划边界：顶层 `AGENTS.md`、`.kloop/rules/*.md`、`AGENTS.local.md` 与
`@import` 走同一处检查，符号链接指向仓库外一律跳过并给启动警告，项目内互链照常，
`~/.kloop` 全局层不受限。skill 工具改为先在作者正文上找 `` !`cmd` ``/`@file`，再分段做
`$ARGUMENTS`/`${CLAUDE_SKILL_DIR}` 替换，模型传入的 `arguments` 不再能触发注入；
作者写的 `@${CLAUDE_SKILL_DIR}/…` 仍会附上文件。命令自身文本仍可引用参数。skill 路径的 `!cmd` 补跑 `pre_tool` hook，权限结果改走区分
`Refusal` 的入口：Stop 会 cancel turn 并返回 `user_stop`，notice 经 UI 发出；slash 路径
保持原语义。`@file` 改成 `take(100KB+4)` 的有界读取并放入 `spawn_blocking`，后段非
UTF-8 不再让整份文件被跳过。`skill_tool` 补 depth>0 拒绝。新增回归覆盖三类越界符号
链接、参数注入、hook、Stop、depth、截断与 notice；外层执行沙箱之外 `make check` 全绿
（fmt、clippy、workspace 全量测试，本机 parity baseline verified）。Windows 未实测。
教训 298。

**Plan 245 ✅：沙箱升级与实际执行对齐（2026-11-02）**：通配升级（opaque 脚本的 `a`）
现在只在沙箱真的拒绝后生效，`sandbox_escalation_remembered` 只认逐命令记忆，普通门里
`disable_sandbox` 的会话缓存也不再吃通配；逐命令记忆仍可在执行前跳过沙箱。可解析但
载荷为 `None` 的升级（父目录是 `/`、glob 元字符、无法安全写成规则）只提供 `Once`，
前端返回 `WorkspaceSession` 也会被拒，不再退进最宽的通配。可写根内只读子路径的祖先
（`.git`）加 literal `file-write-unlink`，先改名 `.git` 再写 hooks 的真实 seatbelt
回归通过。解析失败/节点或包装器上限新增 `facts_complete`，这类脚本不再吃第 8 层自动
放行；未知包装器效果仍保留命令事实，plan 244 的自动放行不变。权限与沙箱改用
`path_resolve::resolve_nearest_existing`：`..` 先穿符号链接再回退，断链无可信落点，
`PathFacts.resolved` 为假时 allow 与记忆都不生成，deny 仍看原拼写。审查补丁把“可信落点”
与“保守别名”分开：断链叶子仍保留最近祖先的 `deny_alias` / `deny_alias_relative`，
只供 deny/ask 匹配相对与绝对规则，绝对别名穿过指向 cwd 的符号链接时不会漏 deny。
升级审批同时监听 turn cancel，`run_process_foreground` 在 spawn 前查取消，并用不存在的
可执行文件让“取消后不 spawn” 可确定复现。9 条新回归在 HEAD 临时 worktree 上先红，
断链别名 gate 回归在 `237fb88` 上也先红；外层执行沙箱
之外 `make check` 全绿（fmt、clippy、workspace 全量测试，core 1285 项，本机 parity
baseline verified）。Linux 与 Windows 未实测。教训 296、297。

**溢出日志的 Base58 大小写误拦修复（2026-10-30）**：后台命令完成后读取它自己的
`offload/bg-*.out` 被敏感读取门硬拒：权限层先折叠文件名大小写，再校验随机 ID，合法
`L` 因此变成 Base58 排除的 `l`。现在路径判定、Bash 原文与 PowerShell 扫描都先按
原文校验 ID，再中和豁免 token、折叠敏感目录名；前缀、扩展名与目录按文件系统口径
比较。普通 `off-*.txt` 同样修复；凭据、转录、非法 ID、错误扩展名与 `..` 保持拒绝。
原数字夹具换成含 `L` 的混合大小写 ID，新增跨入口事实断言和相邻敏感 token 回归。
两条回归修复前先红；仅含本次补丁的临时检出在外层执行沙箱之外 `make check`
全绿（core 1262 项、本机 parity）。隔离用于排除主工作区并行新增的三条 plan244
回归失败；缓存位置通过 Cargo 参数指定，避免环境变量污染测试内的沙箱子进程。
Linux 与 Windows 未实测。教训 291。

**Plan 244 ✅：“总是允许”的作用域收窄（2026-10-30）**：两词前缀此前直接取原始 argv 的
前两词，`timeout 600 …`、`git -C …`、`python3 -c …` 会把一次调用记成
`bash(timeout 600 *)` 这样的过宽规则。按用户「按合理简洁的方式做」定 (a)：首词是包装器、
第二词以 `-` 开头或含 `=` 时改记逐字会话记忆（键是整条命令原文），不生成前缀/项目规则；
升级路径同样逐字，不落进通配升级。`disable_sandbox` 现在是一种独立权限：沙箱自动放行
不看它，`bash(...)` 与 whole-tool `bash` 都不覆盖，只有 `sandbox_escalate(...)` 或升级
会话记忆能放行；这时选 `p` 写下的是 `sandbox_escalate(...)`。文件工具的 allow 改成只认
规范目标（相对 glob 只在 cwd 内），deny/ask 仍兼顾别名；记忆复用父目录/根目录/元字符
检查，再也生成不出 `[slug]` 目录或 `write_file(*)`，规则解析失败不再变成“用户拒绝”。
`strip_wrappers` 补齐 nice/timeout/time/xargs 的操作数选项，未知选项由 deny/危险判定在
每个起点各试一次，`xargs -I {} rm -rf {}` 现在会被 `bash(rm *)` 与 `[destructive]` 看到。
升级的 Project 持久化失败也发 notice。新增 14 条 plan244 回归与 shell 单测；旧的 seatbelt
升级记忆测试因 `mkdir -p` 的第二词是选项而改用 `git init`。外层执行沙箱之外 `make check`
全绿（core 1249 项等、本机 parity baseline verified）。审查后修了 `xargs -I` 替换、
`--process-slot-var` 环境、`time -o` 报告写入与逐字记忆吃掉精确升级规则四处，
实现提交 `b0b38fc`，审查修复提交 `3760912`。教训 288。

第二轮审查发现第一轮的“不完整”提前截断了内层风险，又让升级落进通配。现在包装器
的语法完整性与参数改写/未知写入分开：未知效果仍阻止严格授权，但内层字面 `-c` 的
deny/ask、敏感读取和危险事实继续采集。字面命令形状完整、带这些未知效果的调用只记
逐字升级（含嵌套），主动脱沙箱与程序升级复用同一键；普通批准不覆盖它。新增 4 条
gate 回归，前三条在修复前均失败。外层执行沙箱之外 `make check` 全绿（core 1257 项、
本机 parity baseline verified）。教训 289。

第三轮按用户反例补了替换后的身份：包装器保留替换串及作用 argv，直接被替换的词标为
未知；替换若进入包装器或 shell 参数，执行体整体未知，不再合并替换前的字面脚本。
未知命令/参数对 deny 保守匹配，未知读取硬拒绝，危险判定同样保守。直接 echo 数据
替换与 rm 危险确认仍保留。新增 3 条回归，修复前均失败。外层执行沙箱之外 `make check`
全绿（core 1260 项、plan244 21 项、本机 parity baseline verified）。教训 290。

第四轮补齐动态控制在替换选项之前的形状：`xargs $OPTS …` / `env $OPTS xargs …`
只要无法定位执行体就生成未知命令，不再依赖先看到 `-I`。直接参数替换保留已知前后缀，
由参数角色表区分读取路径、元数据、消息与模式；`touch`/`mkdir`/`chmod`、Git `-m`
和显式搜索模式不再被一刀切成敏感读取或危险操作，未知读取与未知身份仍拒绝。
`command` 执行形式统一剥离，各层真实包装器保留 deny；已定位的数据参数不再猜成命令。
守卫只作用于包装器定位失败；固定名称和带引号标量值的 env 赋值仍可定位内层命令。
新增 3 条回归，修复前均失败；外层执行沙箱之外 `make check` 全绿（core 1265 项、
plan244 24 项、本机 parity baseline verified）。教训 292。

第五轮审查修复 ✅（2026-11-02）：字面值与未知片段共用带读/元数据/写方向的角色表，
补 Git 全局选项、ls/stat 格式、tree/find 输出和双引号单值赋值；输出进入写入事实，
命令替换内部仍检查风险，风险 argv 保留固定赋值以命中内层 deny。敏感元数据沿用原有
硬限制，撤回第四轮的未知元数据豁免；字面敏感目标与未知替换目标均拒绝，已知普通目标
及数据值仍允许，元数据操作不加危险标签。4 组新增回归修改前均失败；权限模块 169 项
通过，外层执行沙箱之外 `make check` 全绿（core 1269 项、plan244 28 项、本机 parity）。
Linux 与 Windows 未实测。
记录与验收见 plan 244 第五轮。教训 293。

第六轮审查修复 ✅（2026-11-02）：删除数据/输出词原文屏蔽，保留敏感目录证据；
普通变量、命令替换、xargs 与读重定向统一拒绝未知读取目标。固定名称的单值 env 赋值
继续定位，但不能据此消除后续变量读取的风险。`.env` 消息或打印值仍按数据允许，
读取未知目标才硬拒绝。已识别的凭据与 agent state 写入统一在 bypass/审批之前拒绝，
覆盖输出选项、重定向与原生文件工具，保留明确的写入错误；`.git` 和非流设备写入继续审批。
新增三组回归均先红，另补普通值、路径别名与旧权限边界的对照。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace 全量测试，core 1272 项、plan244 31 项，
本机 parity baseline verified）。Linux 与 Windows 未实测。教训 294。

第七轮审查修复 ✅（2026-11-02）：tree/find 与重定向的已定位未知词值输出统一按
写入风险硬拒绝，不再只拦已知 Secret，也不误报为读取。`Partial` 保留词值是否未知，
只有 cwd 未知时沿用按拼写检查与原审批；`Unknown` 仅表示未建模执行的可能写效果，
继续参与显式 deny/ask。
Secret 写入硬拒绝沿用第六轮口径，原生工具回归加强具体错误与 `.aws` 路径；`.env`
数据或模式仍允许，DESIGN 的名称保护限定为路径参数。两条新增回归修复前先红；
core 1274 项通过，外层执行沙箱之外 `make check` 全绿（fmt、clippy、workspace
全量测试、plan244 33 项、本机 parity baseline verified）。Linux 与 Windows 未实测。教训 295。

**Plan 271 ✅：项目 `.kloop` 可读，`~/.kloop` 照旧硬拦（2026-10-30）**：kloop 会话在一个
用过 worktree 的仓库根上跑 `cd <repo> && grep -rn X --include='*.go' .` 被硬拒——根下有 kloop
自己建的 `.kloop/worktrees/`，递归根检查按名字把它当凭据目录；plan 243 让 `-rn` 算递归后才
放大。三版：首版只认私有状态根（`f02a6b4`），证明方向反了，Git Bash 根、花括号等拼写读得到
凭据；第二版按 `.kloop` 下第一层条目判（`855a9b8`），`~/.kloop/skills` 成了跳板（`cd` 进去
再 `cat ../config.toml`），`cp` 进 `rules/` 也绕过了确认。定稿：秘密只在 `~/.kloop`，读取时
**能证明**不是它的 `.kloop`（项目的）整个放行，证明不了的按名字硬拦；证明要求落点可信
（原生工具物理路径，或 Bash 只读命令的绝对拼写、cwd 已知时的相对拼写；含 `..` 不算；会写
或未知的命令不定位）且目录存在、与 `~/.kloop` 不是同一个 inode。原文扫描按名字，只抹掉
已证明在项目里的词；Bash 拼写含 `..` 时另按物理落点再判。写入不变。gate 回归在 `855a9b8`
上先红；外层执行沙箱之外 `make check` 全绿（详见 plan 271）。递归根在 `cd` 之后仍按会话
cwd 定位，这条旧缺口未改。教训 287。

**Plan 243 结构修复 ✅（2026-10-29）**：此前三轮继续在权限层解析原文，仍会漏掉
`""$HOME/.bashrc`，也会把 `"$HOME.bashrc"` 拼成错误路径。现在词事实改为 AST 的有序片段，
每段保留引用、变量或模式信息，`shell/word.rs` 统一返回已知/部分已知/未知；读参数和
读写重定向共用它。删除 `raw`/`raw_target` 与权限层的引号删除、home 前缀补丁。
写效果也保留三种状态：已知目标按字面/规范路径匹配；部分已知或未知目标保守命中显式
`bash_write` deny/ask，bypass 不能绕过 deny；无显式规则时不单凭未知新增敏感确认。
求值只收紧风险，不生成 allow、只读、并发或记忆授权。home 来自实际工具 shell 的登录
环境回放，不能猜主进程的 `HOME`；回放未知、环境赋值或未建模状态修改时保留未知。
嵌套 `-c` 继承 home/cwd 不确定性；解析失败/超限也保留未知写效果。
审查后再补包装器环境效果：统一包装器分析返回 argv、环境/cwd 不确定性与完整性，
`env` 的赋值/移除/清空环境、sudo 环境重置和选项操作数不会在剥离时丢失。未知选项、
动态包装器操作数/命令名保留未知写效果；仅内层继承环境修改，外层重定向与后续命令不受污染。
`sudo -R` 改变根目录，保留为未建模效果，不能仅标记 cwd 未知。窄路径 deny/ask 与真实
env 派发回归已补。教训 285。
字面前缀剥离成功后若已有命令名，普通动态参数不降低整段事实可靠性，也不凭空增加写
效果或取消兄弟 heredoc 正文的既有例外。完整 argv 与字面前缀共用脚本分析；动态脚本
仍未知，字面脚本后的动态位置参数也不能让内层命令与重定向消失。教训 286。
真实 Bash 参数字节对照还抓到 tree-sitter 把反斜杠换行两侧拆成两个词：事实层现在按
连续源范围合并，严格授权仍 opaque。回归覆盖等价/非等价拼写、变量边界、deny/ask/
bypass、allow 边界与读写入口一致性。外层执行沙箱之外 `make check` 全绿（fmt、clippy、
workspace 2114 项通过，另有两次子进程回归通过，本机 parity）。Linux 与 Windows 未实测；
提交号以本条所在提交为准。教训 284。

以下为 plan 243 初版与前三轮修复的历史记录；词与写效果模型以上面的结构修复为准。

**Plan 243 ✅：敏感路径判定补漏（2026-10-29）**：敏感名字收成一份
`permissions/sensitive.rs`（目录 `.kloop`/`.ssh`/`.gnupg`/`.aws`、rc 文件、`.env*`），
路径判定、Bash 原文扫描、递归搜索、glob 拼写与沙箱凭据根都从它派生——第 4 条复核出
**6** 处名单拷贝（plan 写的是 5 处，漏了 sandbox 的 `protects_credential_path`）。
递归搜索改用命令自己的选项簇解析：grep 的 `-rn`/`-Rl`/`-d recurse`/
`--directories=recurse`、rg 的 `-uu`/`-.`/`--unrestricted`/`--hidden` 现在都算递归，
搜索根取参数角色表的路径（缺省 cwd），根自身/祖先落在敏感目录、或直接子项里出现
凭据名（含 `.env*`）即硬拦；`.git` 故意不进这份递归名单，否则仓库内 `grep -r` 全被拦。
glob 拼写按开工时问用户的「尽量不打扰」口径定：**不展开目录、不新增审批询问**，只问
“这个以 `.` 开头、含 `*?[{` 的分量能不能拼出名单里的名字”——`.en?`/`.gi?`/`.s*` 硬拦，
`.c*` 与 shell 本就匹配不到点文件名的 `*.env` 照旧放行。写目标保留源文本：
`>> ~/.bashrc`、`> $HOME/.gitconfig`、`> ${HOME}/…` 展开成绝对路径进 `risk_writes`，
因此带 `[sensitive redirect path]` 且能命中 `bash_write(**/.bashrc)`；其余动态目标只能
按最后一段名字过名单。`/dev/null`/`stdout`/`stderr`/`tty` 是纯流设备，不再按敏感目标
确认（沙箱内直接放行），真正的设备写入仍逐次确认。`.env` 没有塞进原文子串扫描——那会
把 `echo "add .env to .gitignore"` 变成敏感读取，文件名的判定留在路径与 argv 层。
新增 plan243 四条 gate 回归（旧代码上先红：`grep -rn` 放行、`.en?` 放行、
`>> ~/.bashrc` 无 notice、`/dev/stdout` 要求确认）与 facts/sensitive 单测（名单一致、
glob 拼写、`~`/`$HOME` 展开规则、动态写目标按名筛查）；命令解析层给 `WordFact` 与
`RedirectFact` 补了源文本字段，权限层不再靠“Unknown 就丢弃”。外层执行沙箱之外
`make check` 全绿（fmt、clippy、workspace 全量测试 2090 通过、本机 parity）。Linux
与 Windows 未实测；提交号以本条所在提交为准。教训 280。

同日审查抓出六处（前三条仍可绕过、后三条是新误拦），已一并修掉并补回归：
**(1)** 选项簇解析失败（夹了未收录的 `--no-config`）时回退逻辑不认识递归证据，
`rg --no-config -.` 又漏判——回退改为按同一组拼写复核簇里的 `r`/`R`/`u`/`.` 与
`--recursive`/`--dereference-recursive`/`--hidden`/`--unrestricted`、`-d|--directories
recurse`。**(2)** 读取侧的重定向只看 `Literal`，`cat < .en?` 的目标是 Unknown，新增的
`raw_target` 没接上——读写两侧现在共用同一条复核。**(3)** `~/"x"` 的后缀直接
`home.join(rest)`，引号被当成真实字符，敏感 hazard 与 `bash_write(**/.bashrc)` 都匹配
不到——现在按 shell 的引号删除与反斜杠转义还原落点。**(4)** 明确给了普通文件时根列表
过滤后为空又退回 cwd，`grep -rn KEY notes.txt` 在含 `.env` 的 cwd 里被硬拒——现在只有
“没有路径参数”才在 cwd 下递归。**(5)** 动态词原文扫描把 `echo "$PWD/.env"` 当读取，绕过了
echo/printf 的文本参数豁免——同一豁免补到 argv 不完整的路径。**(6)** `.env*` 的交集原先
只看字面前缀，`.??`（长度不够）与 `.e[ab]*`（字符类排除 `n`）也被拦——改为在模式自动机
上吃前缀，前缀吃完即可续接任意后缀。四条 gate 回归在旧代码上先红；新单测覆盖文件根、
文本参数与真实交集。外层执行沙箱之外 `make check` 全绿（2096 通过、本机 parity）。
教训 281。

第二轮又抓出四处，同样是“漏拦 + 误拦”两向。**(1)** 位置参数与选项读取的文件混在一起，
`rg -uu -f patterns.txt` 的模式文件被当成显式搜索根，过滤普通文件后直接放行、漏了 cwd
的 `.env`——`Walked` 新增 `positional_paths`，递归根只取位置参数。**(2)** 字符类解析在
第一个 `]` 就结束，`[!]]`（排除 `]`）被拆成 `[!]` 加字面 `]`，`.e[!]]v` 反而放行——
解析器按 glob 语义把否定符后的第一个 `]` 当成员。**(3)** 引号删除不分状态，
`"$HOME/O'Brien.txt"` 的撇号被删成 `OBrien.txt`，`bash_write(**/O'Brien.txt)` deny
失效——改为带引用状态解码（单/双引号各自语义，未闭合返回 `None`），整条拼写从原文
解码，`~`/`$HOME` 是否展开另按原文首字符与单引号段判定。**(4)** 未建模语法（花括号）
直接返回“可能命中”，`ls -d .c{ache,onfig}` 被硬拒——回退改为保留字面前缀的排除判断
（`.c` 拼不出敏感名就放行，`.env{a,b}` 仍保守拦）。三条 gate 回归先在 f980eac 上红；
单测补模式文件根、撇号与否定类。外层执行沙箱之外 `make check` 全绿（2101 通过、
本机 parity）。教训 282。

第三轮一处：`$HOME/'.bashrc'` 的后缀单引号被当成整条拼写的引用标记，
`saw_single_quote` 一真就放弃展开——可 `$HOME` 本身没被引用，shell 照样展开，落点是
`~/.bashrc`，敏感 hazard 与 `bash_write(**/.bashrc)` 都因此漏掉。改为先按引用状态消费
`~/`、`$HOME/`、`${HOME}/` 前缀（`~` 只在未引用时展开，`$HOME` 在双引号里仍展开），
再把后缀按它自己开头所处的引用独立解码；动态词的名字复核（`cat "$PWD/.env"`）也改按
还原后的拼写判定。外层执行沙箱之外 `make check` 全绿（2104 通过、本机 parity）。
教训 283。

**斜杠命令不再吞掉路径开头的消息（2026-10-28，审查后小修）**：
`commands::is_command` 原先只要求 `/` 后接非空白，于是粘贴一份绝对路径
（`/private/tmp/…/review.md, 审查这个报告`）会被当成命令名，回一条
`unknown command '…'`。现在命令名限定为第一个空白分隔词且不含 `/`：
路径形态的输入在任何前端都按普通消息/steer 走，单词形未知命令仍由
`commands::run` 列出可用命令。已加载技能名可以带 `/`(frontmatter
`name: team/review`)，三个入口改用 `is_command_or_skill` 按精确名优先匹配，
TUI 直接复用 slash 目录；路径规则不会再把这类技能挡在命令层之外。core 单测改名并补路径断言，TUI 空闲提交
回归改为断言 `Command::Submit`；DESIGN 对应段落同步。外层执行沙箱之外
`make check` 全绿（含本机 parity）。提交号以本条所在提交为准。

**全仓审查立项：plan 243–270（2026-10-28，待实现）**：
用户要求全面扫一遍错漏、重复与可优化处。按领域分 12 路只读审查(工具派发、文件/搜索、shell/进程、
权限/沙箱、agent 主循环、子 agent/编排、配置/持久化、provider、TUI、CLI、server/mcp/web、跨 crate
重复),再逐条回读代码复核;没有编译、没有跑测试。P1 共 25 条，其中 22 条已人工复核触发路径，其余 3 条在
plan 里标「待复核」,开工第一步先核实。随后与用户讨论了架构层面的优化，一并立项。28 条的分组、顺序
与依赖见下文「〇⁵」节;plan 241 记下的 `args::open_history` stdout 污染并入 plan 258（已完成）。

**Plan 242 ✅：图片作为输入框里的行内占位（2026-10-27）**：
Ctrl+V/Alt+V 与拖入的图片路径不再挂在输入框上方的 `📎` 行，而是在光标处插入
`[Image #N]` 原子，可与文字混排;光标进不去、按词移动一步跨过、相邻 Backspace/Delete
整块删掉。编号在一次输入里按粘贴先后递增、不复用也不重编，新输入从 #1 起(用户定);
切到标签的编辑删掉
那张图，标签放不到字素边界时补空格;原子以青色显示。提交时正文在前、占位原样保留，
图片按占位在正文里的先后跟在后面(`--image` 排在其后)——不加逐图标签块，因为 OpenAI chat 与
Responses 适配器会把文本块拼成一段、图片放到最后。steer 带图(`InboxItem::Steer
{ text, images }`;服务端 `turn/steer` 随后也接上：与 `turn/start` 同一 `input` 形状，
图片块跟在框定文本之后;非文本非图片的块由共用的 `parse_input` 拒收，两条方法一致);↑ 翻历史恢复图片;slash 命令的
图片留作下一条草稿;中断退回时草稿连同图片原位恢复。`db78ac8` 的“开头 Backspace
删最近一张”随之取消。评审后补：打字/删除让组合符或 Prepend 字符粘到标签上时补空格
隔开，不再连图带标签删掉。新增 composer 单测 10 条、app 单测 4 条、core 单测 1 条。
外层执行沙箱之外 `make check` 的 fmt、clippy、workspace 全量测试全绿;parity 先因本机
语料把 `plan52_parity_tests.rs` 钉成 `36-748` 而红(该文件少了两行),经用户同意把本机
校验器的 kloop 位置检查放宽为只查格式与文件存在(行号不再卡文件长度，本机改动不进
仓库)后 `make parity` 全绿。另有一次 parity 挂在校验器夹具自检
(`explicit fixture restore …`),单独重跑即过，与本次改动无关，记为本机偶发。
真实终端里的粘贴与真实 provider 本次未实测。提交号以本条所在提交为准。教训 276。

**Plan 241 ✅：从独立文件替换内置系统提示词（2026-10-26）**：
全局 `~/.kloop/config.toml` 顶层新增唯一入口
`system_prompt_file = 'system-prompt.md'`，相对路径按配置目录解析，也接受绝对路径；
文件正文为原样 UTF-8 文本，整体替换 `BASE_SYSTEM`。未配置沿用内置正文，路径类型、
空白、缺失文件、不可读、非普通文件、非 UTF-8 与空白正文均启动报错，不静默回退。
Unix 以非阻塞方式打开，再按同一描述符检查普通文件，FIFO 不会挂住启动。正文在进程
启动时冻结，普通会话与服务端线程共享，环境块和开场 Git 快照仍逐会话组装，项目指令
继续走独立用户消息；重启后的恢复会话采用当前文件，服务端新线程不重读。
普通子 agent 继承，自定义 agent 类型的 `system` 按原约定覆盖；`--mock` 不读取文件。
新增两条解析单测与三条本地合成 provider 集成回归，扩展根配置与 mock 原有断言；
覆盖默认、相对/绝对文件、Unicode/引号/反斜杠/空白原文、恢复、服务端不同 cwd 和
进程快照、文件错误与 FIFO。DESIGN 对应段落改写，README 与配置示例同步。
外层执行沙箱之外完整 `make check` 全绿，含本机 parity（CLI 158、core 1192、
TUI 290、TUI PTY 25、plain PTY 8，以及新增文件集成 3 条）。真实 provider、Linux
与 Windows 本次未实测；提交号以本条所在提交为准。教训 273。

本次还发现一处待修问题：`args::open_history` 会把恢复提示用 `println!` 写到 stdout，
因此 `--headless --json --resume` 的事件流开头混入普通文本；本次请求正文回归只跳过
这行明确的既有提示，没有修改该输出路径。

**状态栏审查修正：worktree 退出后分支恢复、补全菜单保持常显（2026-10-26，审查 0d6f17d）**：
首版页脚直接读 `app.branch`，但 `exit_worktree` 的 `CwdChanged` 仍用 `branch: None`
表示“离开 worktree”，于是从 main 进树再退出后分支消失，直到下一次 `/clear`/rewind。
core 事件形状被 worktree parity 报告钉住（明确断言退出事件 `branch: None`），因此在
TUI 事件边界新增 `resolve_cwd_branch`：只对 `branch: None` 的 cwd 变化按新 cwd 重读
`git rev-parse --abbrev-ref HEAD`，已带分支的事件原样通过；页脚与 `CwdChanged` note
都随之恢复原检出分支。另一处是补全菜单的 `popup` 提前返回绕过了徽标/分支，现改为
菜单只替换 hint，复用同一套徽标、分支、24 列截断与右侧让位逻辑，菜单打开时不再追加
todo 提示。新增两条回归：临时真仓库验证退出事件补回原分支且已有分支不被改写；菜单态
完整文案与 20 列窄行仍见分支。随后审查指出该 git 回归仍继承宿主配置（全局
`commit.gpgSign`、外部钩子会让 base 提交失败），测试内的 git 现在 `env_clear()` 只留
`PATH`、HOME/XDG 指向临时目录、`GIT_CONFIG_NOSYSTEM/GLOBAL/SYSTEM` 全关，并在本地
关闭签名、把 `core.hooksPath` 指到空目录。外层执行沙箱之外完整 `make check` 全绿，
含本机 parity（CLI 156、core 1192、TUI 290、TUI PTY 25、plain PTY 8）。首版
`0d6f17d`，修正提交号以本条所在提交为准，教训 271、272。

**状态栏常显分支、键位提示精简（2026-10-26）**：分支原先只出现在开场会话头里，
随转录滚进 scrollback 就看不见了。页脚左端现在是
`[manual]  main · shift+Tab mode · Ctrl+R rewind · Ctrl+C to exit`：分支紧跟模式徽标、
排在键位提示之前，窄行先截提示；无仓库时整段（含分隔符）省略，超过 24 列的分支截成
`…`，再长的 worktree 分支也不会把提示挤没。分支仍用会话已知的那份（启动、
worktree enter/exit、`/clear`/rewind 时更新），没有为每帧或每轮额外 spawn `git`，
因此在外部终端直接 checkout 的分支不会即时反映。两条提示只去掉 `to change`/`to`，
`Ctrl+C to exit` 不动。新增单测覆盖 idle/startup/running 三种页脚状态、off-repo 省略、
30 列窄行和长分支截断；七份 PTY 快照同步提示文案，effort picker 快照的终端光标位置
随页脚变短由第 70 列移到第 57 列（列表面板不设置光标，它停在最后写入处）。外层执行
沙箱之外完整 `make check` 全绿，含本机 parity（CLI 156、core 1192、TUI 288、
TUI PTY 25、plain PTY 8）。提交号以本条所在提交为准，教训 270。

**CPR 缓存行号缩窗越界（2026-10-26，审查 0fba3a9）**：上一提交让 resize 复用
`last_cursor`，但缓存的是旧屏幕的绝对行号。以 30 行启动、长到 60、提交内容把
30 行高的 viewport 推到底部后，缓存 y=59、viewport top=30；缩回 30 行时
`compute_inline_size` 仍拿 59 和 offset=29 算锚点，得到屏外顶部，本机单元回归实际
以 ratatui buffer panic（`index outside of buffer`）失败，生产里则是 composer/footer
越界重叠。现在回答缓存前先取当前 `Backend::size()`，把 x/y 夹到新屏幕内并写回缓存；
终端本身在缩窗时也是把光标夹到新底行，行为一致。新增单元回归
`a_shrink_after_growing_keeps_the_viewport_on_screen`（grow→insert_before→draw 到
59→shrink，旧代码先红）和 PTY 回归
`shrink_after_growing_and_committing_keeps_the_ui_on_screen`（30→60、长回答提交、
60→30，断言 footer/composer 与光标仍在屏内、进程正常退出）。外层执行沙箱之外完整
`make check` 全绿，含本机 parity（CLI 156、core 1192、TUI 287、TUI PTY 25、
plain PTY 8）；提交号以本条所在提交为准，教训 269。

**CPR 静默后 resize 不再让 TUI 退出（2026-10-26）**：手机链路触发 phone-fit
resize 时，`PinnedBackend::get_cursor_position` 仍会发真实 `ESC[6n`；当前端不再
回答（手机拿走 floor、桌面回复被静音），crossterm 2 秒超时后 `draw_frame` 的 `?`
把错误带出 `ui_loop`，kloop 恢复终端并以标准库的 `Error: The cursor position could
not be read within a normal duration` 退出。现在主 TUI 里 viewport 构造探测是唯一
到达终端的 cursor query：之后 resize 锚定与 `Terminal::clear` 都从 `last_cursor`
（每帧 `set_cursor_position` 维护）回答；构造探测本身失败也回退 `Position::ORIGIN`，
全高 inline viewport 的 top 恒为 0，所以最多等一次 2 秒而不会启动失败。`begin_commit` /
`committing` 保留，继续保证 commit 内绝不查询。新增两条 `PinnedBackend` 单元测试
（首次探测失败仍启动且 resize 不再探测；resize/clear 复用最后发送位置）和一条 PTY
回归（boot 后只答构造探测，shrink/grow 均在 1.5 秒内重绘、CPR 计数不变、正常退出）；
原 resize 测试删掉“resize 必发 CPR”的断言。外层执行沙箱之外完整 `make check` 全绿，
含本机 parity（CLI 156、core 1192、TUI 286、TUI PTY 24、plain PTY 8）。DESIGN 原
cursor/commit 段落与 PTY 测试清单已改写；提交号以本条所在提交为准，教训 268。

**输出目标就是 cwd 时不再生成父目录授权（2026-10-26，审查 7c9a19a）**：
`make check > .` 的规范相对路径为空，其 parent 不存在；原回退链错误地取规范 cwd
的 parent，普通与升级项目规则因此覆盖兄弟项目。现在区分相对目标为空与非空目标的
parent 为空：前者整组不生成命令前缀/目录记忆、不提供 Project，后者（`check.log`）
仍锚定规范 cwd。新增两条回归覆盖 `.`, `./`, `logs/..`、绝对 cwd，经真实普通/升级
权限门检查单次批准、重复询问、无项目规则写入与兄弟目标不被记住。两条新回归先红后绿，
cwd 相关 12 条通过；外层执行沙箱之外完整 `make check` 全绿，含本机 parity
（CLI 156、core 1192、TUI 284、TUI PTY 23、plain PTY 8）。DESIGN 原规则段落已改写；
提交号以本条所在提交为准，教训 267。

**问答 schema 与窄窗口进度修正（2026-10-23，审查 1bd2af4）**：六类文本字段补齐
仓库已有的 `.*\\S.*` 非空白 pattern；`minLength: 1` 仅排除空串，运行时仍以
`trim()` 裁决。多题进度改为 `(n/总数) 标题`，长标题从末尾截断时保留题号。
新增实际 schema/运行时空白回归与真实面板布局回归，后者覆盖四题的 32 字符中英文
标题及 20/40/60/80 列；两个新增回归及原 schema 声明回归在旧代码下先红，修复后
问答模块 9 条、TUI 问答相关 7 条通过。外层执行沙箱之外完整 `make check` 全绿，
含本机 parity（CLI 156、core 1190、TUI 284、TUI PTY 23、plain PTY 8）。DESIGN
已改写原问答段落；提交号以本条所在提交为准，教训 266。

**问答标题上限放宽（2026-10-23）**：用户确认把 `header` 从 12 放宽为 32 个
Unicode 字符，继续要求简短。schema 最大长度与说明随共享常量同步，运行时仍严格
拒绝 33 字符；TUI 仍按终端列宽截断显示。扩展原两条回归，覆盖六类文本声明的
上限一致，以及 ASCII/中文标题 12、13、20、32、33 字符经直接/包装派发；旧限制
对 13 字符拒绝的回归先红，修复后在外层执行沙箱之外完整 `make check` 全绿，
含本机 parity（CLI 156、core 1189、TUI 283、TUI PTY 23、plain PTY 8）。DESIGN
已改写原问答段落；原调整 `1bd2af4`，教训 265。

**问答文本上限显式声明（2026-10-23）**：用户反馈第二题短标题超限报错。运行时一直
限制 `header` 为 12 个 Unicode 字符，但模型工具 schema 只声明字符串，没有告知
限制。现在 schema 与 validator 共用六类文本上限常量，声明最小/最大长度与非空白
要求，短标题说明完整问题另放 `question`；工具说明补上合计 50,000 字符上限。
领域校验与错误语义不变。新增两条回归覆盖 schema/运行时上限一致、六类字段的
ASCII/中文边界，以及第二题经直接/包装派发的错误下标；schema 回归旧代码先红、
修复后绿，问答模块 8 条通过。外层执行沙箱之外完整 `make check` 全绿，含本机
parity（CLI 156、core 1189、TUI 283、TUI PTY 23、plain PTY 8）。DESIGN 已更新
原问答段落；原修复 `15cc76b`，教训 264。

**cwd 根日志授权越界修复（2026-10-23，审查 ffcbff3）**：`make check > check.log`
的相对父目录为空，原来生成 `bash_write(**)` / `sandbox_escalate_write(**)` 和空目录
会话键；glob 默认允许通配符跨 `/`，又直接匹配规范绝对路径，实际扩大成任意目录。
现在空父目录回退规范绝对父目录，持久规则与会话签名同步锚定；写入 allow 的相对 glob
仅匹配 cwd 内的规范相对目标，已有裸 `*` / `**` 规则也不能覆盖外部绝对路径或符号链接
逃逸。项目目录授权仍递归覆盖目录内子树；deny/ask 保留原有匹配。四条新增回归先红后绿，
覆盖两种项目规则重载、升级前置记忆、会话签名与旧规则。外层执行沙箱之外完整
`make check` 全绿（含本机 parity；CLI 156、core 1187、TUI 283、TUI PTY 23、plain PTY 8）。
DESIGN 原规则段落已改写；提交号以本条所在提交为准，教训 263。

**Plan 239（2026-10-23，✅ 已完成）**：
[Bash 结构化事实与字面输入误拦](239-bash-facts-and-literal-inputs.md)。同一棵
tree-sitter 树保留参数位置、重定向、字面输入与局部风险；opaque 内的已知读取、
危险命令和固定输出继续参与拒绝/询问，完整授权与前缀记忆仍走严格分析。首批仅在
实际 macOS 凭据隔离有效时，消除引用 cat heredoc 写固定文件的 home 凭据路径样本
误拦；调用仍 opaque，不只读、不并发、不生成项目前缀。CLI 配对拒读/拒写 `.ssh`、
`.aws`、`.gnupg`，覆盖核验同时检查别名与读取例外。真实探针还发现父目录移动能绕过
子树拒绝，现以祖先目录条目的 literal unlink 拒绝封住，普通兄弟文件仍可写。
前景、背景、scheduler 与内部启动复核实际策略；主动/自动/记住升级均不能移除
此次正文例外依赖的保护。无沙箱与 Linux/Windows 保守回退，后两者未做平台实测。
新增 18 条回归，原形 Rust 工程与合成 sentinel 用真实 macOS 子进程验证；三条起始
回归及父目录移动探针先红后绿。外层执行沙箱之外完整 `make check` 全绿（含本机
parity；CLI 156、core 1183、TUI 283、TUI PTY 23、plain PTY 8）。DESIGN 原权限、
Bash 与升级段落已改写；实现提交号以本条所在提交为准。教训 261、262。

**Plan 238（2026-10-23，✅ 已完成）**：日志重定向和退出码回显不再抹掉
命令授权。Unix 上固定输出目标进入 `WithWrites`，普通审批同时保存命令前缀与
`bash_write(<父目录 glob>)`，升级保存独立 `sandbox_escalate` / `sandbox_escalate_write`。
会话缓存、项目持久化与重开匹配两条路径均覆盖；升级记忆前置到执行前，真实 macOS
用例以可写计数文件确认第二次只执行一遍。新写入 allow 只匹配规范目标，deny/ask
仍兼顾原文别名；敏感输出、设备目标、危险命令和 Plan 拒写保持优先。复合脚本目标须
绝对路径，单命令可相对；echo 参数以外的展开、输入重定向和 heredoc 仍 opaque。
Windows Git Bash 路径映射未建模，文件输出继续按 opaque。两个核心回归先红后绿，
另补目录名前导空格的回归，先红证明存储后无法命中，再修正新写入规则的裁空白行为。
新增 12 条回归；外层执行沙箱之外完整 `make check` 全绿（含本机 parity；CLI 156、
core 1165、TUI 283、TUI PTY 23、plain PTY 8）。DESIGN 原权限与沙箱升级段落已改写。
提交号以本条所在提交为准，教训 260。

**tree 未知选项不再担保只读（2026-10-22，审查 3f6ae0a）**：
`tree --compress -- -o out.txt .` 这类写法里，未识别的长选项可能带操作数、把 `--`
当值吃掉，让 `-o` 重新成为写入开关；旧检测把未知长选项当无参、把 `--` 当结束标记，
于是判成只读。现在 tree 的写入检测维护已知长/短选项集合，未知一律按非只读处理，
Plan 模式不再放行。权限模块 81 条通过；外层执行沙箱之外完整 `make check` 全绿
（含本机 parity；CLI 156、core 1153、TUI 283、TUI PTY 23、plain PTY 8）。提交号
以本条所在提交为准，教训 259。

**元数据豁免的操作数边界修正（2026-10-22，审查 a513442）**：
`tree -I '-old*' -P .git .` 的模式曾被写入检测当成 `-o`，`tree -I --gitignore .git`
的模式曾被当成读取开关，两者都把角色解析打回全量检查并误拦 `.git`。现在 tree 的
写入检测按真实选项流跳过操作数、遵守 `--`；元数据判定改用遍历记录的实际消费开关
（tree 的读开关与 `-R`、du 的 Path 操作数、find 的 `-files0-from`）。权限模块
81 条通过；外层执行沙箱之外完整 `make check` 全绿（含本机 parity；CLI 156、
core 1153、TUI 283、TUI PTY 23、plain PTY 8）。提交号以本条所在提交为准，
教训 258。

**元数据豁免的选项解析补齐（2026-10-22，审查 39167ca）**：三处绕过已修。
du 的组合短选项（`-sX .git/config`）现在复用同一套短选项解析，任何 Path 类
操作数都判为打开文件；tree 的 `-R` 会在每层写 `00Tree.html`，`-o`/`-R` 连同
短选项组合都算写入并移出只读分类；`--gitignore` 会读 `$GIT_DIR/info/exclude`
和沿途 `.gitignore`，已纳入内容访问。新增组合、附着与隐式写文件的门禁用例；
权限模块 81 条通过。外层执行沙箱之外完整 `make check` 全绿（含本机 parity；
CLI 156、core 1153、TUI 283、TUI PTY 23、plain PTY 8）。提交号以本条所在提交
为准，教训 257。

**敏感读取区分元数据与内容（2026-10-22）**：`ls -l .git/config` 这类只做 stat 的
命令此前和 `cat .git/config` 一样被硬拦。现在 Bash 按“访问方式 × 路径类别”判定：
`ls`/`stat`/`du`/`tree`/只读 `find`（不含 `--files0-from` 等读取选项）算元数据
访问，`.git` 路径不再触发敏感读取；内容访问，以及未知命令、已建模命令的未识别
语法，仍按内容处理并硬拦。`.kloop`/`.ssh`/`.gnupg`/`.aws`/`.env*`/rc 文件属于
凭据或 agent state，元数据访问同样硬拦；`read_file` 与 grep/glob 过滤不变。
新增 1 组元数据判定单测与 2 条门禁用例（放行、内容/凭据拒绝），并调整 find
参考文件、tree 列目录几处随语义变化的预期。权限模块 81 条通过；外层执行沙箱
之外完整 `make check` 全绿（含本机 parity；CLI 156、core 1153、TUI 283、
TUI PTY 23、plain PTY 8）。DESIGN 改写原权限段落；提交号以本条所在提交为准，
教训 256。

**tree 深度数字后无参开关误拦修复（2026-10-22）**：修正 `80dbdf3` 对
`tree -L2a -I .git .` 一类合法查询的回退误拦。深度只消费数字前缀，后缀逐字符
复用 tree 角色表，全部为已知无参开关才接受；补齐 `h`/`U` 的无参角色，恢复
`-L2a`、`-L2h`、`-L2U` 及多开关后缀。`-L2P` 等带操作数后缀、未知字符和无数字
前缀仍回退全查；实际敏感输入仍硬拒绝，之前两处绕过修复保留。两条新增回归在
修复前均失败，覆盖角色与真实门禁，扩展原拒绝用例验证边界。DESIGN 改写原段落；
修复后权限模块 78 条通过，外层执行沙箱之外完整 `make check` 全绿，含本机
parity（CLI 156、core 1150、TUI 283、TUI PTY 23、plain PTY 8）。提交号以本条
所在提交为准，教训 255。

**tree 参数错位漏检修复（2026-10-22）**：修正 `1cb108d` 的两处独立敏感读取
漏检。`--fromfile` 按无参数开关处理，位置参数始终检查，后续选项与 `--` 不再被
误消费；短选项附着语法按命令区分，tree 只保留 `-L<n>` 的十进制深度，其它带
操作数的短选项后仍有字符时整条退回逐参数检查，封住 `-Ia -P .env` 一类错位。
保留 `tree -I .git`、`tree -aI .git` 与 `tree -L2 -I .git` 的模式豁免。三条新增
回归在修复前均失败，覆盖角色边界与真实权限门；DESIGN 改写原权限段落。
修复后权限模块 76 条通过，外层执行沙箱之外完整 `make check` 全绿，含本机
parity（CLI 156、core 1148、TUI 283、TUI PTY 23、plain PTY 8）。提交号以本条
所在提交为准，教训 254。

**Bash 参数角色识别扩展到 find 之外（2026-10-22）**：审查后把 2c8a79f 的
find 专用豁免改成按命令的参数角色表（`permissions/argv_roles.rs`）。`grep`/`rg`
区分模式与路径（含 `-e`/`--regexp`、`-g`/`--glob`、`--include` 等），`du`/`tree`
的 `--exclude`/`-I` 不再当路径，`echo`/`printf` 的参数不参与检查；模式文件、
`--ignore-file`、`--exclude-from`、`--files0-from`、`--fromfile`、`-newer`/
`-samefile` 等读取类参数仍检查，`--opt=value`/`-Xvalue` 的附着值按同一角色处理。
`find` 顺带补上 `-O<n>`、`-D`、`-newerXY`、`-files0-from`，字面量操作数与参考
文件分开。未知命令、未知选项、缺参、不完整表达式或执行/写入动作退回逐参数检查；
`sed`/`awk`/解释器保持整体扫描。新增 7 组角色单测与 2 条门禁用例覆盖放行、
读取边界、`sudo`/`xargs` 包裹和未知选项；权限模块 73 条通过。外层执行沙箱之外
完整 `make check` 全绿（含本机 parity；CLI 156、core 1145、TUI 283、TUI PTY 23、
plain PTY 8）。DESIGN 改写原权限段落；提交号以本条所在提交为准，教训 253。

**Bash `find` 匹配模式误拦修复（2026-10-22）**：仓库统计命令中的
`find . -path ./.git -prune -o ...` 被逐参数路径检查误当成敏感读取。现在只在
完整识别的只读 `find` 表达式中按位置区分模式与实际路径，支持括号、否定、与/或、
多模式及常用 BSD/GNU 参数；搜索根（含 BSD `-f`）、参考文件、原文敏感 needle
和其他权限层保留。未知语法、缺参、执行/写入动作退回旧检查，不做通用 shell
数据流分析。三条新回归覆盖原复合调用、模式变体与拒绝边界；旧代码同一拒绝先红，
修复后权限模块 64 条通过。外层执行沙箱之外的完整 `make check` 全绿，含本机
parity；CLI 156、core 1136、TUI 283、TUI PTY 23、plain PTY 8 条通过。
DESIGN 更新原权限段落；提交号以本条所在提交为准，教训 252。

**Plan 237 PTY 握手窗口改为显式屏障（2026-10-22）**：审查指出 500ms sleep
不能保证两段 800ms MCP 握手仍未结束，测试恢复较晚会把合法 autowake 误判为
提前请求。现在确认 `tools/list` 到达后由 responder 阻塞，零请求观察完成才
显式放行；夹具析构也放行，预置任务改为一次性，避免跨分钟重复投递。临时撤掉
启动守卫时新用例按预期红（提前请求且缺少 `slow__echo`），失败清理正常退出；
恢复守卫后绿，延长至 2.1s 观察也绿。提交版本保留 500ms 观察，生产代码逐字
恢复。外层沙箱之外完整 `make check` 全绿（含本机 parity；CLI 156、core 1133、
TUI 283、TUI PTY 23、plain PTY 8）。原实现 `6ac9e11`；本轮修复提交号以本条
所在提交为准，教训 251。

**启动门补齐自动唤醒（2026-10-21）**：Plan 236 的启动门只拦了键盘；审查发现
恢复会话的持久定时任务可在 MCP 握手窗口经 autowake 提前发首轮。现在
`autowake_ready` 把 startup 并入条件，门打开时主动再查一次 inbox（否则等待期间
已消费 activity 边沿的通知会滞留）。PTY 回归用预置 session+scheduler 真跑
`--resume`：无修复时窗口内出现 provider 请求且首请求没有 `slow__echo`，修复后
窗口内 0 请求、放开后首请求带定时 prompt 与 `slow__echo`。外层沙箱之外
`make check` 全绿（含本机 parity；CLI 156、core 1133、TUI 283、TUI PTY 23）。
提交号以本条所在提交为准，教训 250。

**TUI 先绘制、MCP 启动期间显示进度（2026-10-21）**：Plan 235 之后最慢那台
MCP 仍让 TUI 黑屏。Plan 236 把握手挪到 `setup_terminal` 之后：首帧就画 banner
和 `MCP connecting k/N · name`，连接期间除 Ctrl+C/Ctrl+D 外丢弃输入，第一轮
turn 只在全部 server settle 后开始，因此首轮目录、`mcp_server_status/list`
与就绪回执语义不变。resource 工具源改在 plan 阶段进入 sources，警告改走 note，
启动任务退出时 abort。PTY 验收证明启动期间提交的输入没有到达 provider；
`--plain/--headless/--serve` 路径未改。外层沙箱之外 `make check` 全绿（含本机
parity；CLI 156、core 1133、TUI 282、TUI PTY 22）。首轮全量时 core 的
hooks/shell_env 11 条在并行负载下失败，单跑与复跑均绿，与本改动无调用关系。
提交号以本条所在提交为准，教训 249。

**MCP 启动并发连接（2026-10-21）**：用户反馈配置多台 MCP 后启动慢。根因是
`connect_servers` 逐台 `await`（`initialize` 与 `tools/list` 各有 30s 上限），
且连接在任何前端启动之前完成，总时延是各台握手时间的累加。改为 `join_all`
并发连接；join 后仍按配置顺序回填 sources/statuses/警告，工具撞名优先级与
警告顺序不变，失败分类、降级路由和生命周期语义未动。回归用两个延迟的
wiremock server 标定（500ms 延迟：串行实测 2.03s 红、并发约 1.0s 绿；提交版本
放宽到 750ms、阈值 2.25s），并断言状态与警告顺序。边界：总时延变为最慢一台，
单台慢 server 仍占自己的握手时间；未做后台懒连接；未读取用户真实配置，
未量实际机器数字。外层沙箱之外 `make check` 全绿（含本机 parity；CLI 155、
core 1133、TUI 280 条通过）。提交号以本条所在提交为准，教训 248。

**Plan 190 受控实测完成，Plan 92 追加真实闭环（2026-10-21）**：用户授权使用
`~/.kloop/config.toml`。190 从 `bfacfa2` 的同一基线做精确历史提示词与提醒开关对照，
独立 target 构建，两种模型、新旧各两次，八个会话全部 completed 且各通过 24 项
独立检查，共 117 次 sampling；109 对真实请求前缀保持稳定。默认模型新旧均 0/2
建表，另一模型均 2/2，完成行停留中位旧 7 / 新 9 轮，没有证明稳定行为收益。
另以固定轨迹测两模型、两类提醒、每组三次，共 96 次短请求，其中一次输出预算耗尽
而 incomplete；整对剔除后 11 对入汇总，无可见重试或非单调 prompt。新增提醒扩大
总命中率的分母，旧前缀保留率中位均超过 99.7%。效果对照欠账
已补，不能把“完成实测”写成“证明模型普遍更好”。原始会话、配置与凭据不入库。

92 新一轮真实二进制先完成 A→B→A 换模型，再发现另一 Responses provider 发送
`response.metadata` 导致正常正文后的 turn 被拒绝。新增严格校验当前 response id
与对象载荷的具名处理；输出与 usage 回归先红后绿，另有六类错误输入回归。
修复后 A→B→另一 provider C→A 四轮真实回复、revision/provenance/usage `1→2→3→4`
与 public secret-negative 全通过，continuity 为 preserved/preserved/filtered/filtered。
新三轨复测的 Messages 首请求返回 HTTP 401，未进入 Chat 阶段；没有用历史成功覆盖
本次鉴权失败。本机验收的 ✅ 保持，未执行平台照旧记录。最终完整 `make check`
在外层执行沙箱之外全绿，含本机 parity；Responses HTTP 53、core 1133、server 协议
41、plain/TUI PTY 8/21 条通过。提交号以本条所在提交为准，教训 247。

**此前的本机收口与观察（2026-10-21，`bfacfa2`）**：92 按当前契约标 ✅，
补上并发 switch CAS、不可用 target 零提交、turn/manual compact busy 与 thread 隔离、
旧背景 child/新前景 child、压缩前后 model 切换的 tail/usage/replay、三 rail 两 profile
共 42 组 request view，以及 plain/TUI 真实二进制 + 两个本地 HTTP fixture 的 A→B→A。
8 类坏 provenance 不能被显式 switch 洗白。没有改变生产行为；fallback 已被 158 删除，
重开默认 route 按 132，协议维持当前 1.0。Plan 91 抬头、正文与 capability report 的
旧 pending 状态同步修正；不宣称把所有 scheduler/autowake、Program/Workflow、终态和
控制面的组合逐项实测。真实三 rail 网络闭环沿用 2026-08-19 记录，本次未发新请求；
Linux/Windows/Desktop/实体终端未执行。

190 扩展实际请求捕获，逐轮检查旧 messages 字节前缀及 system/tools/cache key 不变；
只读扫描本机 435 个 rollout，得到三组模型的 250 次提醒。主样本停滞提醒 104 次，
其中 99 次之后有不同内容的成功写表，等待中位 2 轮；缓存按同会话/同 route、近似
前缀和增量配对，94 对的提醒/对照命中率中位数为 99.53%/99.48%。这是观察性回看，
没有新旧构建随机对照，不能据此断言提醒改善行为或对所有模型没有缓存回退。
该轮其余小样本与未配对项见 plan 190；当时尚未获得真实 API 授权，受控对照仍欠。
实现保持 ✅；后续实测见顶部与 plan 190 末节。同步删去 DESIGN 中从 plan 120 早期
解释带来的错误缓存归因；分析只输出统计，原始会话、provider 名和凭据未进入仓库。
最终在外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；core 1133、CLI 154、
server 协议 41、plain/TUI PTY 8/21、TUI 280 条通过。17 个具名验收 witness 均能在
当前源码找到，完整差异与暂存差异检查通过。该轮提交 `bfacfa2`，教训 246。

**问答自由输入编辑（2026-10-21）**：修复 `Your answer` 只能末尾追加/退格、长文本只显示
开头的问题。自由回答使用独立 `Composer`，沿用字素安全的光标、词移动和删除键；粘贴
插在光标处，长粘贴保留可编辑正文，换行键与主输入框一致。前缀宽度同时用于渲染和
上下移动；长回答折行并跟随光标，面板高度不足时再次围绕光标裁剪（该阶段没有绑定
翻页键，提示行不追加 `PgUp/PgDn scroll`）。每题清空编辑状态，主草稿不参与问答。
新增四条单测与一条真实 PTY 回归，覆盖 Unicode 完整答案、词移动、换行、多题重置、
恰好满行的空光标行及缩窄窗口；随后补的提示行测试覆盖编辑窗口裁剪，并用手工组合的
editor 与 body 检验通用面板的防御性契约，不代表合法问答的真实触发路径。
本次审查修正在外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；TUI 280、TUI PTY 21、
core 1127 条通过。PTY 中 ZWJ 输出按原始字节核验，编辑结果按完整工具答案核验，
未做实体终端字形的手工验收。实现提交 5e403f1，提示行约束及审查修正见教训 245。

**Plan 234 ✅（2026-10-19）**：新增 `deepseek` 搜索后端，使用现有
`[web]` 配置，独立 Search API 与 Bearer 鉴权；站点和日期转搜索操作符，最终
查询限制 128 个 Unicode 字符，返回面向模型的长摘要与可选日期。默认保持
Tavily；真实 API 已跑通八组，域名样本生效，日期出现 UTC 跨日、随机精确短语
仍返回候选，工具说明明确需复核。最终完整 `make check` 含本机 parity 全绿；
八条新 HTTP 回归通过，CLI 154、core 1127、plain/TUI PTY 7/20、server 协议
40、TUI 275 条通过。配置示例同步补齐，用户配置未改，凭据及捕获不进仓库。
实现提交为 plan 234 完成记录所在提交，教训 243。

**Plan 233 ✅（2026-10-19）**：搜索约束沿完整 `SearchRequest` 传给后端。
Tavily 下推域名、日期与精确短语条件，始终请求来源日期；Brave 使用站点操作符和
双边日期区间，单边日期明确拒绝。HTTP(S)/域名本地复核保留，服务端无结果与
本地筛空分开，缺失/错型结果数组不再伪装成空结果。默认 Tavily basic、固定五条，
语言、DeepSeek 新后端、多查询和缓存后置。搜索下载上限独立为 5 MiB，修复原先
复用 fetch 20 MiB 常量却报 5 MB 的漂移。先写的三条 HTTP mock 回归在旧实现
分别因参数拒绝、域名未下传和异常被当空结果失败；实现后 web 原有 32 条与新增
9 条全部通过。最终代码在外层执行沙箱之外的完整 `make check` 全绿，含本机
parity；实现提交 `d950678`，教训 242。随后按用户授权追加十三次真实 Tavily
请求，生产实现与直连对照均成功，域名/日期/精确短语样本符合条件；同一单边日期
查询首轮为空、复测有五条，记录服务端波动，不宣称全局质量或性能保证。此次未测
Brave；凭据及运行捕获不进仓库，详情见 plan 233 的追加真实 API 验证。

**问答工具参数容错（2026-10-19）**：用户多次遇到模型把 `multi_select` 写成
`multiSelect`，虽可报错后重试，仍会重复失败。沿用工具派发前的归一化入口，只把
`ask_user_question` 的 `questions[]` 每项中缺席标准键的 `multiSelect` 改成
`multi_select`；直接调用和 `call_tool` 包装都覆盖。两种拼写同时出现时仍拒绝，
即使值相同也不合并；类型、未知字段和多选禁止 preview 的校验保留。模型 schema、
共享交互类型和前端协议继续只认 snake_case，不给外部工具或其他嵌套位置加别名。
三条新增回归先在旧实现失败，修复后问答工具六条定向测试通过。外层执行沙箱之外
的完整 `make check` 全绿，含本机 parity；core 1127、CLI 154、plain/TUI PTY 7/20、
server 协议 40 条测试通过。教训 241。

**Plan 186 ✅（2026-10-16）**：权限门按职责拆分，父模块保留公开类型与完整
`impl Permissions`，生产代码 **1674 → 703 行**（2842 总行）。规则、策略状态、
调用事实、记忆载荷与文案分别迁入 `permissions/{rule,policy,facts,describe}.rs`，
为 163 / 199 / 457 / 224 code 行；共用存储夹具放在测试专用 `testutil.rs`。
`impl Permissions` 逐字节不变，175 个函数签名与正文、43 个类型/常量/trait
词法核对一致，20 个公开符号和 4 个 crate 内符号保持原路径与可见性。61 条
原测试全部保留，8 条直接测试随模块迁移，53 条完整权限门测试留在父模块。
规则继续读取事实、策略继续复用规则匹配，事实不依赖 `Permissions`。敏感路径
文档检查仅更新路径。外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；
权限 61、core 1124、CLI 154、plain/TUI PTY 7/20、server 单测/协议 26/40 通过。
独立临时 workspace/target 钉住 `1.98.1`，真实 core Windows
`--all-targets --all-features` 类型检查通过；九处模块/迁移单测/夹具探针先红，
恢复全部 crate 输入并逐字节核对、清理 core 产物后通过，仅有原先 `login_env`
dead_code 告警。C 依赖按教训 201 生成空产物，不代表链接或 Windows 执行通过。
本机七条 kloop 证据位置已于同日收尾：逐项核对新行段对应声明，只改指定记录的
`location`，其余字段、记录与全部其他语料文件逐字节不变，语料仍不进提交。
收尾后的完整 `make check` 在外层执行沙箱之外全绿，含本机 parity。实现提交
`bb34f13`，收尾记录见 plan 186 第六节，教训 240；架构重整 177–186 十条均完成。

**Plan 185 ✅（2026-10-16）**：原生 server 按职责拆分。`lib.rs` 保留
serve/write loop、私有状态、握手、完整分发表、交互响应与公开门面，生产代码
**1958 → 376 行**（454 总行）；立项时的 1910 / 2194 为旧读数。
`dto.rs` 为 152 code / 198 总行，`params.rs` 为 278 / 319，`worker.rs` 为
330 / 367，`thread_ui.rs` 为 208 / 276；三个方法模块 threads/query/turn 分别
为 471 / 511、201 / 217、98 / 122，`methods.rs` 仅三行模块声明。
24 个公开符号保留原路径，Server 与根状态字段仍私有；后代方法仅按实际调用者
提可见性。58 个函数签名与正文、30 个类型/常量/别名经词法核对一致，DTO 含
serde 属性整体保留，原审批单测随 UI 迁移。wire/events 与协议集成测试逐字节未改。
外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；server 26 条单测与
40 条协议集成测试通过，2 条真实 API 测试按原设置忽略；core 1124、CLI 154、
plain PTY 7、TUI PTY 20 全部通过。首轮 core 环境捕获测试失败，原代码定向及
完整复测通过，原因未确定，未放宽断言或超时。经单独批准，仅更新本机语料中
一条 kloop 证据的 server 源码位置，语料不进仓库。独立临时 workspace/target
钉住 `1.98.1`，真实 server Windows `--all-targets --all-features` 类型检查
无告警通过；八处探针先红，恢复全部真实 crate 输入并逐字节核对、清理 server
产物后通过。C 依赖按教训 201 生成空产物，不代表链接或 Windows 执行通过。
实现提交为 plan 185 完成记录所在提交，教训 239。

**Plan 184 ✅（2026-10-16）**：CLI 的 MCP 配置、生命周期、工具源与资源源按职责
拆分。`mcp.rs` 保留启动编排与公开门面，生产代码 **1950 → 250 行**（445 总行）；
开工按统一物理行口径复核，1950 / 3319 与立项时的旧读数 1909 / 3320 有差异。
`mcp/config.rs` 为 266 code / 558 总行，`lifecycle.rs` 为 322 / 511，
`tools.rs` 为 709 / 1186，`resources.rs` 为 481 / 684；共用双工服务端夹具迁入
测试专用的 `mcp/testutil.rs`。7 个公开符号与 crate 内 `load_defer_threshold`
保留原门面路径，内部访问只提到 `pub(super)`。116 个函数的签名与正文、31 个
类型/常量经词法核对一致，24 条测试的名称与属性保留；资源工具仍复用同一工具源
的就绪状态和调用/刷新锁，配置层不依赖生命周期。两份图片 MIME 判据仅迁移，
跨 crate 去重仍另算。外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；
CLI 154 条单测、plain PTY 7 项、TUI PTY 20 项与 core 1124 条测试通过，语料未改。
独立临时 workspace/target 钉住 `1.98.1`，真实 CLI Windows
`--all-targets --all-features` 类型检查无告警通过；四模块与共用夹具的五处探针先红，
恢复并逐字节核对副本、清理 CLI 产物后通过。C 依赖按教训 201 生成空产物，
不代表链接或 Windows 执行通过。实现提交为 plan 184 完成记录所在提交，教训 238。

**Plan 183 ✅（2026-10-16）**：plain 前端从 CLI 门厅独立。`main.rs` 的生产代码
924 → 542 行（756 总行）；`plain.rs` 为 400 code / 478 总行，拥有 plain/Mock
入口、会话级 Ctrl+C、按需 stdin 线程、Inbox 唤醒、命令/turn 与退出清理。
headless 的管道输入与单次 Ctrl+C watcher、TUI 配置闭包留在门厅。仅 plain 入口
提至 `pub(super)`，父模块状态与字段仍私有；原有 30 个函数名及数量保留，迁移块
除入口可见性外逐字一致。三条单测按职责分布，属性与正文保留，PTY 测试未改。
外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；CLI 154 条单测、
plain PTY 7 项、TUI PTY 20 项和 core 1124 条测试通过，本机语料未修改。
独立临时 workspace/target 钉住 `1.98.1`，真实 CLI Windows
`--all-targets --all-features` 类型检查无告警通过；构造、Drop 与迁移单测三处
探针先红，恢复源码并清理 CLI 产物后通过。C 依赖按教训 201 生成空产物，不代表
链接或 Windows 执行通过。实现提交为 plan 183 完成记录所在提交，教训 237。

**Plan 182 ✅（2026-10-14）**：Rollout 按职责拆分。父模块保留追加写入器与公开
门面，生产代码 1715 → 336 行（727 总行）；`rollout/line.rs` 为行格式、快照、错误
serde 与同步判据（371 code / 487 总行），`rollout/validate.rs` 为完整行读取、格式/
信封/provider 校验与单次解析（338 code / 820 总行），`rollout/sessions.rs` 为检查、
恢复与配对修复、fork、摘要、目录查询和 id/path（697 code / 2088 总行）。七个共用
测试夹具迁入 `rollout/testutil.rs`。原有 30 个公开符号与两个 crate 内帮助函数的
门面路径保留，63 条测试的名称、属性和正文均保留；161 个函数中只有一处 id 生成
调用加上父模块路径，其余正文一致。数据类型、serde 属性与校验条件未改。外层
执行沙箱之外的完整 `make check` 全绿，含本机 parity；core 1124 条测试通过，
本机语料未修改。另在独立临时 workspace 与 target 中钉住 `1.98.1`，检查真实 core
的 Windows `--all-targets --all-features`；五处测试/夹具探针先红，恢复源码并清理
core 产物后通过，只有已有 `login_env` dead_code 告警。C 依赖按教训 201 生成
空产物，不代表链接或 Windows 执行通过。实现提交为 plan 182 完成记录所在提交，
教训 236。

**Plan 181 ✅（2026-10-14）**：Scheduler 按职责拆分。`scheduler.rs` 保留时钟、任务
数据类型、调度策略与 check 生命周期，生产代码 1295 → 781 行（1490 总行）；
`scheduler/cron.rs` 为解析、时区与 DST 跳跃（264 code / 445 总行），
`scheduler/store.rs` 为私有文件、跨进程锁与原子持久化（264 code / 342 总行），
共用测试夹具放在 `scheduler/testutil.rs`。三个公开类型从父模块重导出；store 加载时
对 cron 的校验依赖原样保留，不与 CLI 私有存储合并。21 条原测试全部通过，名称、
属性及 98 个函数正文核对一致；15 秒轮询和 DST offset 折半实现未改。
外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；core 1124 条测试通过，
本机语料未修改。另在独立临时 workspace 与 target 中钉住 `1.98.1`，对真实 core
执行 Windows `--all-targets --all-features` 类型检查并通过，只有已有 `login_env`
dead_code 告警；C 依赖按教训 201 生成空产物，不代表链接或 Windows 执行通过。
实现提交为 plan 181 完成记录所在提交，教训 235。

**bypass 自动升级归因（2026-10-14）**：升级结果的 `Approved` 携带实际授权来源，
区分用户点头、bypass 自动放行与已有升级授权。Bash 把来源传入结果前缀；bypass
写明自动升级，只有本次确实获用户批准才写 `after user approval`，各来源都保留
沙箱拒绝类型和证据。沙箱执行前的记忆命中仍跳过受限尝试，沿用原有说明。
新增真实 macOS 回归，覆盖 bypass、`escalate=true`、无 approver 的自动升级；
旧实现先复现错误归因，manual 用户批准与已有授权的来源断言也已补齐。
测试标题漏掉的 `layers 9/10` 已改成 `10/11`，全仓代码的单复数层号引用已核对。
外层执行沙箱之外的完整 `make check` 全绿，含本机 parity；核心 1124 条测试通过。
教训 234。

**bypass 脱沙箱指引补齐（2026-10-14）**：工具 schema、沙箱失败提示与 DESIGN 的
模型驱动重试说明统一为：脱沙箱重试仍过权限门，bypass 不等待用户审批；其他模式
沿用既有权限判定。权限管线按实际执行顺序连续编号 1–13，bypass 为第 4 层，
调度器为第 7 层，相关注释与 plan 186 的现状同步；该计划当时仅修订，现已完成拆分。
强化原有 macOS 回归，使用真实 bypass、`escalate=false` 与无 approver 的配置，
先触发沙箱拒绝，再核对模型收到的提示、导出的 schema 和脱沙箱重试的实际写入。
旧提示已先触发断言失败；修复后外层执行沙箱之外的完整 `make check` 全绿，含
本机 parity。教训 233。

**bypass 工具免审批（2026-10-14）**：用户明确选择 bypass 即准备承担执行代价。
权限门在 deny、敏感读取硬拦截与 plan gate 之后直接放行 bypass；主动脱沙箱、
复杂 Bash、PowerShell、危险命令、敏感路径写入、已有 worktree 与显式 ask 都不弹
工具权限审批。普通调用仍使用已配置的 OS 沙箱，程序失败后的升级继续自动批准。
manual 与 plan 的既有审批/拒绝行为保留。Plan 137 的收紧策略已被本次决定取代；
其文首补当前状态，历史实现记录保留。新增回归先在旧实现的主动脱沙箱分支失败，
修复后 61 条权限测试通过；实际工具派发另验证同一条别名 ask 在 manual 下等待
审批、切到 bypass 后写入成功且没有发出审批请求。外层执行沙箱之外的完整
`make check` 全绿，含本机 parity。教训 232。

**Plan 180 ✅（2026-10-14）**：Bash 按生命周期拆分。`tools/bash.rs` 保留工具入口、
前台执行与共用启动配置（446 code / 1877 总行）；会话级注册表、监控、Drop 与
输出、停止工具一起迁入 `tools/bash/background.rs`（644 code / 1305 总行），
原有后台接口从父模块重导出。共用测试夹具放进 `bash/testutil.rs`，52 条原测试
全部保留。`BoundedStream` 只供前台使用；后台复用父模块的启动配置与回收超时。
生产代码除可见性和模块路径外保持一致，权限与沙箱策略未改。外层执行沙箱之外
的完整 `make check` 全绿，含本机 parity；macOS 实际执行 46 条 Bash 测试，另
6 条 Windows 条件测试保留但未执行。审查后补齐 Windows Rust 类型检查：独立
临时 workspace 与 target，钉住 `1.98.1`，检查真实 core 的全部测试目标；夹具、
前台测试、后台测试三处故意错误先红，恢复原文并清理 core 产物后通过。C 依赖
按教训 201 生成空产物，不代表链接或 Windows 执行通过。详见 plan 180 第六节。
经单独批准，仅更新本机语料中 4 条 kloop 证据的位置，语料仍不进仓库。实现提交
`0648d75`，教训 231。

**通用 skill 的激活顺序（2026-10-14）**：提交审查会话里，模型首轮已经打算使用
`code-review`，却直接开始读差异，直到用户明确要求才调用。收紧通用目录与 `skill`
工具说明：用户要求使用或任务匹配描述时，第一个工具必须是 `skill`，该轮响应只调用
匹配的 skill，等返回后再用其他工具或给出实质答复；只提到或打算使用不算激活，
无匹配项则正常继续。首版只说先于任务工具，真实样本仍把激活与 Git 查询混在同轮，
因此最终文案明确了该轮的工具集合。记录式 mock 核对首轮与后续请求都携带要求，
正文仍按需加载、调用后正常返回；新增断言先在旧文案失败。

真实验证用原始审查 prompt、同一临时仓库副本、同一配置与 release 构建，模型为
`deepseek-v4.1-flash` / xhigh；旧版与首版交错各 20 次，最终版另跑 20 次：

| 文案 | 首轮加载 code-review | 首个工具为 skill | 首轮只调用 skill |
| --- | --- | --- | --- |
| 旧版 | 20/20 | 15/20 | 2/20 |
| 首版 | 20/20 | 19/20 | 14/20 |
| 最终版 | 20/20 | 20/20 | 20/20 |

另测算术、翻译、HTTP 概念解释和直接写 Go 函数四条不匹配请求，均未调用 skill，
共 64 次真实响应。外层执行沙箱之外的完整 `make check` 全绿（含本机 parity），
并构建 release 二进制用于对照。

全部限制为一轮，只验证激活与顺序；DeepSeek 旧版本批也都激活了，**原会话的完全
漏激活没有复现，不能据此声称已消除漏激活**。临时副本与配置前后未变；最终批次
原仓库工作区状态有变化，HEAD / refs 保持不变，最终样本只有无命令注入的
`code-review` / `go-review` 调用，未见源仓库写调用，不归因也不回退同期改动。
捕获与凭据均留在仓库外。这是模型指令，未增加自然语言路由或运行时自动激活。教训 230。

同日补测另一条已配置的 GPT 路由 / xhigh，沿用原始审查 prompt、同一临时副本与
上述旧版、最终版 release 二进制，交错各 20 次。通过 app-server 新建会话时选路，
首轮全部工具返回后中断；每个样本均只有一条完整助手响应和一条对应模型的 usage
记录，未改用户配置或默认路由。

| 文案 | 首轮加载 code-review | 首个工具为 skill | 首轮只调用 skill |
| --- | --- | --- | --- |
| 旧版 | 10/20 | 9/20 | 9/20 |
| 最终版 | 20/20 | 20/20 | 20/20 |

旧版 11 次先调用 bash，其中 10 次首轮未加载 code-review；另一次在 bash 后同轮
激活。最终版 20 次均以 code-review 开始。再测上述四条不匹配请求，均未调用任何
工具，共 44 个真实首轮样本；无超时、审批交互或路由偏差。源仓库与临时副本的
HEAD / refs / 工作区状态前后相同，配置文件未变。本批复现了**首轮跳过激活**，
未继续观察旧版后续会否自行激活；不能把首轮结果外推为整段会话始终漏激活，也未
评估完整审查质量。捕获与路由细节留在仓库外，本次只补充验证记录。

**输入框的行/词移动（2026-10-13，plan 211）**：Ctrl+A/E（硬行首尾）、Ctrl+B/F（一个字素）、
Alt+B/F 与 Alt/`Ctrl+←/→`（按词移动）。词按**字符类**切（用户 2026-10-13 同意推荐）：
字母数字下划线一段、标点一段、空白跳过、`\n` 当空白，所以连续中文到空白/标点算一段；
不采用 UAX#29。路由集中在 `app.rs` 的穷尽 `composer_action`（Ctrl 与 Alt 分开、未绑定
Meta 键吞掉），词边界与原子状态在 `Composer`。**用户随后判定不做撤销（第六节），于是（`a470e32`）把
这一阶段所有"删内容"的键一起撤掉**：Ctrl+W/U/K、Alt+D、Alt+Backspace、Ctrl+Backspace、
Alt+Delete 全部退回未绑定，Backspace/Delete 也只在无修饰时删除——没有 undo 就不留破坏性
编辑，只保留动不了内容的移动键。**教训 229**：既有"光标进不了原子"只是部分入口的保证——
纵向视觉导航（`offset_at_column` 只看显示文本、不查原子范围）能把光标放进标签内部。
**修复（`21e983c`）把这条不变量挪到入口**：`up`/`down` 落点吸附到原子边缘（up→原子
start、down→原子 end），光标不再停进标签内部，那些"以防万一"的内部吸附分支随之删除。
验证：composer/app 单测 + 两条真实 PTY（`ESC b/f`、CSI `1;3D/C`、`1;5D/C`、C0 字节
`0x01/0x02/0x05/0x06`）断言假 provider 收到的完整用户文本；`make check` 全绿（含本机
parity）。**撤销与高级剪切均不做**（第六、七节）。PTY 证据在 macOS 上跑，Windows 未执行。

**fetch 与 skill 的六项收紧（2026-10-13，plan 231）**：沿用回退后的边界，只做与共享
路径无关的收紧。`web_fetch`：跟随同站跳转后在正文尾标注最终地址（否则登录页/中间
页会以被请求文档的样子送达）；429 把 `Retry-After` 的值带出来（过长或为空标为
ignored，不截断）；正文类型放宽到常见 `application/*` 文本，二进制仍拒绝。内置
`code-review` 正文删掉与 fetch 文案重复的网络规则，只在 fetch 层打印（DNS≠沙箱拒绝、
敏感路径硬停、退出码独立、`timeout_ms` 四条保留，fetch 层没有对应文案）。契约表同步
少一条断言。fork skill 的 `allowed-tools` 出现 kloop 没有的工具名时发一条 note——
那是收窄而不是授权，全是这样的名字时子代理几乎无工具可用。重复激活不去重（不做）。

**原生 PR 审查阶段已回退（2026-10-13，plan 230）**：用户判定宁可完全回退，也不
接受 review 阶段侵入共享调度。226–229 的原生预检与状态机整体撤回：
`agent.rs`、`history.rs`、`tools/mod.rs`、`tools/skill.rs`、`tools/builtin.rs`、
`core/Cargo.toml`、`Cargo.lock` 恢复到 `5907128^`，`tools/review*` 四个文件删除，
审计不变量是 `git diff 5907128^ -- rust/crates/core rust/Cargo.lock` 只余下表列的
保留项。保留两处零架构成分：`web/src/fetch.rs` 的非成功 HTTP 指引，以及内置
`code-review` 正文的 PR 手工契约（已删去描述原生运行时的 "Native PR phases" 一节，
`skills.rs` 的 12 条契约断言落在保留段落内）。**PR 审查因此回到"提示词 + 自由
bash"的手工路径**，plan 226 实测的定位浪费、版本混读、交不出报告的状态随之回归；
`review_read`、固定 packet、补查预算与最后一轮预留、原生交还提问、同轮排队拦截
全部消失。没有真实模型样本。教训 228。

下面 plan 226–229 的四块记录描述的是已回退的实现，保留作为当时的过程与实测证据。

**PR 目标自动恢复（2026-10-13，plan 229）**：调整 plan 228 保留的提前交还。
同一会话里用户明确给过同一 PR 的目标时直接复用，不再查询匿名元数据或重复
提问；目标按固定 API 身份绑定，URL 尾斜杠不会留下两个冲突记录。没有用户
事实才查询元数据，失败后先匹配 origin，再尝试现有 `gh api` 访问同一完整
地址；失败且仍缺目标才交还原因和事实请求。没有给网络工具加 Git 能力，也
没有改 skill 正文。确定目标后，同轮排队工具保持配对但不执行，避免准备前
读取工作区；继续沿用固定差异和补读阶段。25 项 review 回归及完整 `make check`
（含本机 parity）全绿，core 1,142 项通过。实际源仓库新样本 R2 共 8 次请求，
没有目标交还，23 份差异完整供给，16 次补查后报告并退出；累计 131 次真实
请求。HEAD / refs / FETCH_HEAD 前后相同，工作区却出现两处修改，“未变化”
核对失败；日志无源仓库写入，未确定修改者，不回退。报告候选仍未确认为缺陷，
模型也误称差异截断；保留质量与覆盖限制，不以完成报告外推改善。教训 227。

**通用 404 指引与本轮审查复核（2026-10-13，plan 228）**：Git 访问建议
收在通用 web_fetch 错误输出，不再扩展 code-review skill 或原生状态机。先对照
当前 Git remotes，匹配才使用已有访问查询 PR refs、获取缺失对象；head ref 不
提供实际目标分支，避免用会整合当前分支的 pull。网络工具只给提示，不自动执行，
也不改变原生缺失目标交还。复核本轮定位、准备、补读、权限、恢复、压缩和收尾，
仅修复仓库身份归一化与补读缺少行号：PR 尾斜杠同时修正身份和编号解析，克隆
路径只去一个 `.git` 后缀，区间读取保留原行号及空行。新增回归先在旧实现复现
错误，修复后 19 项 review 回归、10 类 HTTP 状态与完整 `make check`（含本机 parity）
通过。用户后续要求在实际源仓库真实运行：新增 R1，入口 1 次请求交还目标，
恢复后 6 次请求、16 次补查完成报告；23 份固定差异全部供给，7 次文件补读带
行号。新 404 指引进入实际错误输出，最后请求无工具，状态退出。运行中仓库
发生 pull 快进，前后 HEAD / refs / FETCH_HEAD 未变化核对失败；本次脚本及工具
日志无相关写操作，未确定其他执行者，不回退用户仓库。冻结材料仍与 Git 对象
一致。报告候选未确认为 PR 缺陷，仍有模型覆盖缺口；不声称质量或完整性改善。
plan 226 / 227 原实测与失败保留，累计 123 次真实请求；补充教训 226。

**已知目标后的原生审查阶段（2026-10-13，plan 227）**：目标交还保存可恢复状态；
用户补分支后，模型采样前校验仓库身份，从远端固定 head / target tip、只取缺失
对象，计算 merge-base、完整文件表与逐文件差异。全部 Git 操作复用 Bash 门禁，
不检出分支；最多 128 文件 / 120,000 字符，逐项记录准备缺口。正文只给固定版本
读取 / 搜索入口，最多 16 次补查，失败、拒绝和无效参数也计数；耗尽或到显式
轮次上限最后一轮时，只请求报告。运行时追加准备事实，不能合成 finding，也不把
准备完整当作审查完整。状态和材料随恢复、压缩保留；任务切换与 steering 退出。
真实新样本 1 次交还请求 + 5 次正文请求完成报告，23 份差异供给完整，16 次补查
后最后请求无工具，工作区干净。报告的一条条件性候选仍未确认为 PR 缺陷；模型
遗留疑问经额外枚举排除，不归功于模型覆盖。前轮失败实验的 110 次请求保留，累计 116 次。
用户续问的通用 HTTP 错误指引保留失败、状态与 URL，补认证 / 拒绝 / 404 不确定性 /
限流等下一步，不把错误正文当页面；修改在真实样本冻结二进制之后，只做确定性
回归验收，不声称模型遵循。完整 `make check`（含本机 parity）通过，17 项 review
回归与 10 类 HTTP 状态核对通过。DESIGN 已改写既有段落；教训 225。

**PR 审查定位与版本契约（2026-10-12，plan 226）**：内置 `code-review` 先确认
实际目标分支，再固定 head、目标分支 tip 与 merge-base；只取所缺对象，后续查找和
正文都绑定 SHA，工作区证据须核对未提交修改。匿名 404、DNS 失败、敏感路径拒绝
分开处理，联网命令保留退出码；独立读取同轮提交，截断结果不算已覆盖。
提示词与系统措辞的真实实验未能让模型停止无效定位，改为模型激活内置 skill 时
先做固定 PR 元数据预处理。查询仍走现有 `web_fetch` 来源与全部门禁；字段不足或
访问失败则原生显示一个缺失目标问题，配对结果后直接结束 turn，不再采样，skill
成为调度顺序边界。用户覆盖 skill、Program 桥接、slash 与不支持的入口不套用此预处理。
六项确定性回归通过；真实匿名 404 验收中，一次模型请求后原生交还，无后续探测，
源仓库和夹具干净。用户补齐目标后恢复原会话，32 轮仍无报告；再记录一次 16 轮
续跑也耗尽，48 次请求均完整返回，共 81 个工具调用，仍有多余定位、版本混读与
覆盖缺口。此次验收未通过，不再追加真实调用。定位失败原生交还已实现，已知目标
后的范围解析、覆盖记录和报告收尾仍待约束；完整 review 的速度、质量与漏报改善
尚无证据。失败与权限偏差均保留，协议及完整计数见 plan 226。教训 224。

**普通采样重试预算（2026-10-12）**：可重试的普通 provider 请求从最多 3 次改为
最多 10 次尝试（含首次）。无服务端提示时沿用 250ms 起步的指数退避与 0–249ms
抖动，新增单次 60s 上限；`Retry-After` 仍优先，等待仍可取消。用户明确压缩不扩大
预算：摘要独立保留最多 3 次尝试，两条路径只共享延迟计算。回归覆盖第 10 次恢复、
第 10 次耗尽、请求内容一致、退避上限、扩展等待中取消，以及摘要仍仅发 3 次。教训 222。

**压缩真实续跑复测（2026-10-12，plan 225）**：用户指定 `sky-bj / deepseek-v4.1-flash`，
使用修正后的历史夹具，B 后 A，各真实压缩一次并续跑。两版都在五轮内创建一个英文
文档提交，main 上工作区干净，只有五份授权文档，211 仍待实现；没有重复编辑、测试
或再次要批准。共 12 / 14 次远端请求，全部完整返回。新版恢复消息估算从 10,534 降到
4,113 token，首轮真实总输入从 37,219 降到 31,190（−16.2%），anchors 与尾部一致。
两版摘要仍有项目规则简写 / 省略，不能称无损；完成轮次相同，一对样本也不能证明
新版更可靠、更快或更便宜，缓存明显不对称。完整计数与证据边界见
`225-sky-compaction-continuation.md`。教训 221。

**压缩优化真实 provider 验证（2026-10-12，plan 224）**：旧、新原生压缩各真实采样一次，
两份摘要均保留十一项及关键授权约束；新版固定截止点说明已进入实际续跑输入。
恢复消息估算 token 从 10,535 降到 4,114，首轮真实输入从 40,720 降到 34,550（−15.2%），
anchors 与原文尾部一致；摘要本身没有变小。续跑夹具遗漏 Git 状态：HEAD 虽回到历史
提交，`main` 和共享对象库仍可见后来完成的任务，影响后续决策；因此不能用本轮证明
任务完成率或续跑可靠性改善。已离线准备 `main` / HEAD 同点且无后续对象的修正夹具，
该轮没有追加真实采样；后续修正夹具实测见 plan 225。协议、技术失败与实际计数见
`224-live-compaction-continuation.md`。

**压缩后的文件行段与摘要截止点（2026-10-12）**：`RestoredFiles` 现在优先恢复每个文件
最近一次成功读取的实际编号行段，不再一律重读文件头。成功结果与调用按 tool ID 配对，
尾部已有的成功读取范围按覆盖扣除；失败与无结果的调用不算。先按字符和窗口预算缩到
整行，装不下的候选跳过后继续找较小文件；总字符或 token 预算耗尽时，立即停止当前
文件的后续行段与剩余候选的预读；单文件余量不足最小编号空行段时，只停止该文件
的后续行段，继续找下一文件。实际字符额度还在 `fit_page` 内按当前路径的最小段下限
检查，达不到就在磁盘预读前返回；后续更短路径仍可尝试。仍走真实 `read_file`，
恢复结果随压缩替换一起持久化。
摘要第 9 项与运行时固定说明都标明截止点：进度与下一步属于被摘要段末尾，后面的
原始消息可能已经推进任务。十一项信息契约不变。实现提交只验证确定性的范围、预算、
权限、持久化与边界拼接；后续真实 API 验证见 plan 224、225。教训：**文件路径
不等于读过的内容，摘要时点也不等于压缩后的最新进度；这两项应由运行时明确表达。**
预算耗尽回归直接核对预读路径，覆盖初始无剩余 token、四文件耗尽总字符，以及同一
文件拆分行段时耗尽 token；补充单文件余量为零或低于最小段时停读、下一文件仍能
恢复，以及恰好可容纳空行的边界（含中文路径）。不能只看恢复结果相同。教训 223。
总字符余量非零但不足当前路径最小段的回归覆盖多文件、多行段不读盘，以及跳过长
路径后仍恢复可容纳的短路径；预读路径记录在大小检查之后、磁盘访问之前。

**切换路由后的 ctx 百分比修复（2026-10-10）**：核心早已在 provider/model 切换后
重算上下文窗口，TUI 却只更新路由身份，百分比仍除以启动时的窗口。现在切换事件
同时携带路由和配置窗口，沿用同一 revision 校验；运行中的操作冻结两者，结束后
一起切换。`/clear` 与 rewind 的会话镜像也同步窗口。回归覆盖宽窄窗口切换、同一
provider 换模型、未知窗口、旧事件与运行中冻结。教训：**配置重算正确不代表显示
正确；路由身份与依赖它的预算必须一起跨过 worker/UI 边界。**

**轻量行为评测协议（2026-10-10，plan 212）**：已从通用评测平台设计收窄为 Markdown
规范，定稿在 `rust/DESIGN.md`「Behavior evals」；每次实验在对应 plan 跑前填实测协议，
跑后补完整计数、偏离与结论。区分触发点重放和完整任务验收，核对被测因素真的生效，
技术失败不静默剔除或补样成成功。协议不自动加载或强制执行；未新增执行器、脚本、
题库或容器，也未开展新实验。真实 API 评测仍不进 `make check`。教训 219。

**分级提交验证与手动 release 检查（2026-10-10）**：根 `AGENTS.md` 的规则已改为按变更
影响分级。纯说明、设计、计划或开发约定修订，且不影响构建/运行/测试输入时，只核对
文档与差异，跑 `git diff --check` 和暂存后的 `git diff --cached --check`，不编译、不跑测试。
代码、配置、脚本、测试、夹具、快照、内置提示词或 skills 等运行时输入仍跑完整 `make check`；
不能看 `.md` 就豁免，混合或不确定影响的变更同样走完整门禁。只修订计划不标记功能完成。
`make check` 的命令语义不变：fmt + clippy + workspace debug 全量测试 + parity。
**`make test` 及包含它的 `make check` 要在外层执行沙箱之外运行**：真实 macOS 沙箱测试
嵌套执行会遇到 `sandbox_apply: Operation not permitted`，PTY 可能卡在意外审批直到超时。
按执行器权限规则申请，不绕过审批，也不关闭 kloop 自身沙箱或放宽断言。

用户因耗时将 release 测试从默认提交门禁移除；`make check-release` 单独提供 fmt + release
clippy + workspace release 全量测试 + parity，供用户按需手动运行，**不要在提交前自动追加**。
`test-release` 的范围从 core 库扩大到整个 workspace；parity 仍用原有的 debug 报告生成流程。
手动 release 测试也须在外层沙箱之外运行。教训 218 的故障与断言约束仍成立，但当时把
release 测试加入默认门禁的决定已被本条替代；门禁成本也必须尊重用户取舍。

**PTY 稳定帧断言（2026-10-10）**：两轮溢出测试在默认并行门禁两次读到 `[manual] = 0`，
单跑与串行通过。根因是先对 `wait_for` 返回的中间帧计数，随后才等待静默；输入提示与
状态行可以分属不同的 PTY 读取片段。计数移到 `wait_for_quiescent` 之后，与快照使用同一帧；
缩放测试里的同类计数和光标断言也同步调整。教训：**局部就绪可用于推进输入，整屏完整性
断言必须等重绘稳定；仅让快照等稳定、计数还留在前面，时序漏洞仍在。**

**用户 shell 与登录环境（2026-10-10，plan 223）**：Unix 的工具 shell 不再是冻结的
`/bin/sh`，而是 `$SHELL` 检测到的用户 shell（`sh`/`bash`/`zsh`，可执行绝对路径），
`[shells].bash` 现在 Unix 也可显式 pin，分类不了的 shell 落到冻结回退。启动时用该
shell 跑一次 `-lc` + 标记包裹的 `env -0`，把登录环境抓成一张表（5s 超时、密钥与
启动钩子被剔除，再合并 `[env]` 实际值），命令有捕获时改非登录 `-c` 并逐条注入，
启动文件后再恢复一次，没有则退回 `-lc`。
起因：`-lc` 的 `/etc/profile` 跑 `path_helper`，把 `/usr/bin` 提到用户 `~/.zprofile`
前置的 homebrew 之前，`python3` 变成 Apple 的 3.9。教训：**注入的环境变量会被登录
shell 的 profile 再初始化冲掉——要留住它就必须同时去掉 `-l`**，否则捕获等于白做；
另外「继承的环境是对的」不代表「spawn 出去的环境是对的」，`ps -Eww` 读到的进程环境
是 exec 时快照，判断差异要一路看到真正跑起来的那层。诊断过程中还撞到 `~/.kloop` 的
敏感路径保护（读 config 被拒），最后是 `/etc/paths` + path_helper 的对照实验闭环的。
**复审补充（四条，均已修）**：① 只改 `-c` 不够——zsh 非登录非交互仍读 `~/.zshenv`，
捕获里被剔除的密钥会被重新导出（本机实测 SET→`-f` 后 unset），所以捕获生效时 zsh 加
`-f` 并移除 `BASH_ENV`/`ENV`；② 只重放「新增」不重放「删除」，profile `unset` 掉的值会
沿继承回来，捕获因此同时记录 `removed` 并在回放时 `env_remove`；③ 超时只杀根进程会留下
profile 起的后代（还占着管道），探针改独立进程组、整组 kill；④ 捕获专用辅助项必须各自的
`#[cfg(unix)]`，否则 Windows 的 `-D warnings` 会因 dead_code 挂掉。教训：**「命令能跑」
不等于「环境受控」——shell 的启动文件是环境的一部分，抑制它和注入它同样必要；写
「重放」语义时先问一句「删除怎么表达」。** 另：`kill_group` 的测试一开始没有判别力
（探针还没起后代就被杀），改成等后代就绪再杀、并临时去掉 killpg 验证它会红。
**第二轮复审（四条，均已修）**：① `-f` 压不住 `/etc/zshenv`(zsh 文档明说不可覆盖),所以回放
必须由 shell 自己在启动文件之后执行（载体已在第三轮改成私有临时文件）；
② `parse_env0` 要连名字一起留(值不可
解码也算「捕获里有」),否则 PATH 含非 UTF-8 目录时会被当成 profile 删除而整条去掉;
③ Windows 测试模块的新导入要 `#[cfg(unix)]`,否则 `-D warnings` 挂在 unused_imports;
④ 捕获的**每条**退出路径都要清进程组,不只是超时和 wait 出错。教训:**「加了 `-f`」不等于
「启动文件不会跑」——先查文档里那条例外,再决定回放放在进程环境还是 shell 自己里;另外
新写脚本在 macOS 上首次 exec 约 200ms,短超时的测试会把这段开销误报成缺陷。**
**第三轮复审（五条，均已修，针对 `0d633d2`）**：① `BASH_ENV`/`ENV` 不仅要先 unset，
还必须从捕获与配置覆盖中剔除，避免嵌套 shell 再读钩子；② 原命令始终留在位置参数中，
不能借用会被环境回放 export/unset 的 `__kloop_cmd`；③ 内建只读变量仅进进程环境，
不在回放时赋值，否则导出的 `SHELLOPTS=errexit` 会让命令执行前退出；④ 整份回放不再
塞进环境变量，改用排他创建、0400 的随机临时文件，由共享快照持有，最后一次正常释放
自动删除，避开单条环境变量上限与重复环境的总启动长度开销；⑤ `[env]` 要传实际值，
在 shell 启动文件之后恢复，仅排除名字无法兑现优先级。教训：**传给 shell 的控制数据
别放进回放会修改的变量；环境继承、运行时赋值和 shell 自己派生的只读状态不是同一种操作。**

**临时回放文件只是缓存（2026-10-10，plan 223 第四轮）**：0400 限制内容写入，不能阻止
在可写临时目录里 unlink；原先只准备一次的路径被清理后，会让后续每次 bash 在 prelude
退出。现改为每次使用时在共享锁内检查，从内存捕获表重建；重建失败仅本次退回 `-lc`，
捕获环境继续注入并保留供重试。启动文件准备失败单独警告，携带临时目录与 I/O 原因，
不再误报登录环境捕获失败。检查与 source 之间被外部删除仍可能使当前调用失败，但下次
可恢复。教训：**临时目录内容可以随时丢失，权限位不是生命周期保证；文件准备失败也
不等于数据捕获失败，警告必须保留实际失败阶段和原因。**
后续补充：运行时重建失败也必须告警，不能只在启动时报告。前台、后台与沙箱升级后的
重跑在参数准备处统一发送 `Event::Note`，保留临时目录与 I/O 原因，并说明本次 `-lc`
降级、后续重试；成功重建不告警。通知走 UI 事件，避免直接写 stderr 干扰 TUI 重绘。

**跨进程资源身份（2026-10-10，plan 222）**：offload、后台 Bash、子 agent、Program /
Workflow 的执行与 run ID、定时任务、自动 worktree 名统一使用 64 位随机数 +
11 位 Base58，UI / 工具 / 文件沿用同一 ID，不维护短编号映射，不恢复旧计数器。
项目、工作区与 scheduler 目录取 SHA-256 前 128 位，编码为 25 位全小写 Base36；
项目与工作区加 `p1_` / `w1_` 后共 28 字符。无旧目录查找或迁移。
输出文件与 run 目录排他创建，撞名重试；子 agent 日志拒绝复用。已有会话 writer
持有跨进程租约，第二个实例不能同时 resume 写入；只读查看仍可用。OAuth 本地存储、
项目标签与 Git exclude 的读改写加锁并原子替换；远端 OAuth refresh 不在此文件事务内。
教训：进程内全局序号只能保护本进程；时间戳拼序号也不是跨进程身份。编码解决长度，
随机数降低候选重复概率，排他创建解决最后的撞名；共享可变文件还要另行保护读改写。
确定性哈希目录须用全小写编码避免大小写别名，且同一输入不能靠随机重试消除哈希碰撞；
用户确认取 128 位平衡长度与碰撞概率，不能套用可排他占位重试的随机资源 ID 的 64 位选择。
复核补充（审查 `45874b5^..64d4ee8`）：**改 id 编码必须连消费者一起改**。scheduler 的
jitter 一直按 id 前 8 位十六进制解码，id 换成 `job-` + Base58 后那段解析恒失败、
`unwrap_or(0.0)` 把 jitter 静默变成常量 0（所有定时任务同一瞬间触发，没有任何报错），
而旧测试喂的是 `"00000000"` / `"ffffffff"` 字面量所以照旧全绿。凡按固定宽度/编码解码
id 的地方应改为对完整 id 取摘要，测试也须用真实 id 形状——一份用旧格式 fixture 的
测试，测不出新格式在生产里已经失效。这两条约定已落到代码里：「id 不透明」写进
`resource_id` 的模块文档，派生值（`fraction`）与 id 生成同址，「要派生值就取摘要、
不要解码」不再只是注释；会话恢复取写租约这件事不再只写在 DESIGN 里——`SessionRead::recover`
更名 `recover_for_writing`，`resume_session` 的契约直接写明会取写租约、被占用即失败。
**命名要说出副作用**：只读的 `inspect_session` 与取得写权的 `recover` 混在一个动词下，
代价是一批测试只能从 `resume_session` 退到 `load_session_snapshot` 才表达得出意图。

**后台 Bash 等待修复（2026-10-09，plan 220）**：用户明确用 `bash_output` 解决固定 `sleep` 的死等。
`4d49ba0` 只补工具说明和启动回执，基线真实 A/B 证实不够：旧文案 30/30 次固定 `sleep`，
该版仍有 27/30 次。现在把活跃后台 ID 与等待规则作为独立 `Injected::Harness` 消息追加到
轮次边界的历史尾部，明确“写到另一个日志也先用 `bash_output` 等结束，再读日志”。
ID 来自原生注册表，提醒生成函数自身按字典序排序；无活跃作业或无工具权限时不提醒，
同一清单去重，压缩与 rebase 后重建。
无需依赖时继续其他工作，不强迫等待；没有新增等待工具，也没有改写合法脚本里的 `sleep`。
**独立确认**：`deepseek-v4.1-flash` xhigh，重新各跑 30 次；对照仍有 27 次固定 `sleep`，
修复组 27 次正确阻塞 `bash_output`、2 次用它查看当前状态、1 次上游 504，无固定 `sleep`。
技术失败保留原分母，没有补算成功。原始触发点、探索与正式结果及证据边界见 plan 220。
教训：工具「能等待」不等于模型「会选它等」；系统把工具输出视为数据时，运行时约束应该走
harness 消息通道，不能只塞进回执。单测验证注入位置和去重，措辞效果仍要用原始出事上下文实测。

**plan 220 复审补充（2026-10-09）**：生产提醒措辞未改。新增两批各 30 次三作业真实模型采样，
目标 ID 与示例 ID 不同；首选正确阻塞等待分别为 12、17 次，实际包含等待的回复分别为
20、27 次，均选对 ID，无固定 `sleep` 或技术失败。其余样本先停合成的独立作业，第二批
补充“独立作业继续运行”也仍有先停止独立作业的行为；这两批当时未区分成因，可能是清理无产出
长等待的夹具诱因，不能直接归为模型偏航，也不能写成三作业行为全面正确。
状态测试直接检查结束后无提醒、memo 清空，以及新 ID 追加提醒；子 agent 有工具权限时
有意共享父会话与同伴的活跃作业清单，自己的历史独立去重。压缩与 rebase 均有直接清 memo
的回归断言，但仍保留镜像实现，未来新增历史重写入口必须自己遵守该约束。
教训：多作业实验要让目标与示例 ID 不同，也要检查夹具是否改变了模型的首选动作；
没有发生等待的样本不能算作“等对 ID”。协议、两批完整计数与限制见 plan 220。

**plan 220 二次复审（2026-10-09）**：独立完整字面期望已钉住实测提醒，空集合、单 ID、
三 ID 都覆盖，只有超时从常量推导；agent 夹具持续运行到显式取消，不再靠 30 秒自然到期。
另采同条件 S/P 各 30 次，只改变两个独立作业的命令、用途说明与输出：空等待组 18 次
首选正确阻塞等待、12 次先停止独立作业；有用监测组 27 次正确等待、1 次停止、2 次技术
失败（限流流错误与 504，保留分母、不补样）。实际监测生成了非空源码和文档清单。
这支持夹具影响的解释，不能证明原来的停止都属资源卫生，也不能宣称所有多作业行为正确。
教训：全文字面断言守措辞漂移，真实模型采样守效果；先核对作业是否有用途和产出，
再解释模型为什么清理它们。原文直接称“偏航”的归因已改写，旧计数保留。
排序复审补充：稳定顺序也是文本去重的契约，应由共享生成入口保证；乱序输入现在同时
验证完整正文、示例 ID 与去重，生产路径接收原有 `Vec` 原地排序，不增加拷贝。

**后台 bash 的显示与历史文本（2026-10-09，plan 221）**：用户报「异步 Bash 的命令不单起一行，
看不清」。固定的后台任务行把命令塞在标题尾部（`Bash(bg-N) <命令>`），一长就被截；根因是
`BackgroundTask.description` 对 bash 存的就是命令本身，标签与命令挤在一个字段。现在拆开：
`description` 在所有 kind 里都只表示模型写的一句标签，命令进独立的 `command: Option<String>`；
TUI 行读 `Kind(id) 描述` + 命令单占一行，note 与终态历史消息统一走 `BackgroundTask::label()`
（描述非空用它，否则回退命令）。终态消息也不再抄整条命令、不再重复状态（`[{id}] {status}` 已带）。
模型侧口径不变：启动回执与 plan 220 的 harness 提醒都只认 `bg-N`，且是实测文案，本次不动——
改它们要重跑 plan 220 的采样。
教训：`Kind(描述) · 状态 · id` 那条 note 是前端降级（`Event::as_note` 喂 TUI / plain / headless /
server），core 从不写进 `History`；plan 219 曾把它记成「模型面向、被实测过的措辞」。把显示层
误当模型输入，会让一次纯 UI 改动多付一次没必要的实测。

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

## 〇⁵、全仓审查：修复与优化 plan 243–270(2026-10-28 立)

来源：用户一句「全面仔细扫描一遍代码，是否有错漏，是否有重复代码，是否能优化」,随后问「架构有可
优化的吗」,最后「写所有的优化和修复 plan」。**一条一个会话**;plan 文件写了位置、场景、做法、开工
问题与验收。两条通用约定：

- **行号是 2026-10-28 的读数**,开工先自己量;按函数/顶层项定位，不按行号切。
- **「待复核」的条目开工第一步读代码确认**,不成立就在 plan 里划掉并写明原因——它们来自分领域审查的
  报告，没有逐条人工回读。「已复核」的也只复核了触发路径，没有跑过。

| plan | 一句话 | 规模 | 依赖 |
|---|---|---|---|
| **243** ✅ 敏感路径判定补漏 | `grep -rn`/`rg -.` 递归漏判、名单漏 `.env*`、glob 拼写、`~` 写目标;名单五份收成一份 | 中 | — |
| **244** ✅ "总是允许"的作用域收窄 | 两词前缀不识别 wrapper/`-c`、`disable_sandbox` 不分键、文件工具 allow 跟随符号链接与 glob 元字符、`strip_wrappers` 留操作数 | 中 | — |
| **245** ✅ 沙箱升级与实际执行对齐 | 通配升级 + 自动放行 = 不审批也不进沙箱;只读子路径祖先防改名;解析不可信不自动放行;两份祖先规范化 | 中 | — |
| **246** ✅ 指令文件与注入的信任边界 | `AGENTS.md`/rules/`@import` 符号链接出界;skill 参数驱动注入;注入 No 不结束 turn;`@file` 有界读 | 中 | — |
| **247** ✅ git 调用收成一个入口 | 环境加固只在一处(`GIT_DIR`/`GIT_INDEX_FILE` 串仓);scheduler 另算项目身份;启动 6–7 个 git 进程;测试 git 夹具隔离 | 中 | — |
| **248** ✅ 共享的文本、路径与文件 helper | 截断十多份、原子写五六份、`~` 展开三份、hex 六份;exclude 文件变 0600 | 中 | — |
| **249** ✅ 资源守卫与取消契约 | 前台 worktree 子 agent 中断泄漏、rewind/fork 孤儿文件、`bg-*.out` 残留;"工具 future 可被丢弃"写成契约 | 中 | — |
| **250** ✅ agent 主循环与上下文估算 | hook 上下文残留吞掉用户输入;图片按 base64/4 估 token;主请求超长不记实测上限;`final_text` 拼接 | 中 | — |
| **251** ✅ 会话持久化与恢复 | server 新会话文件不清理且读不出;rewind 回退错 route;digest 遇坏 UTF-8;resume 读两遍 | 中 | — |
| **252** ✅ worktree 健壮性 | 一个失效的已登记 worktree 让所有操作失败;相对 path 按进程 cwd;阻塞 IO | 小 | 247 之后更顺 |
| **253** ✅ provider 流式与请求构造 | Chat 轨 finish_reason 后停读丢 usage;空 `tools`;null 缓存字段判协议错;`billing` 太宽;无 data 帧 | 中 | — |
| **254** ✅ provider 去重与解析性能 | SSE O(n²)、逐事件深拷贝;三条轨校验函数与 usage 解析成对复制 | 中 | 253 |
| **255** ✅ bash 输出、超时与 hook IO | setsid 后代持管道让成功变错误;超时丢输出;`timeout_ms: 0`;stderr 被挤掉;hook 输出无上限 | 中 | — |
| **256** ✅ 文件工具边界 | notebook 改类型、Unix 非覆盖 rename、长行永远不可写、二进制预览写成新文件、text_edit 内存放大 | 中 | — |
| **257** ✅ 子 agent、Program、Workflow、调度 | `agent()` 的 `max_rounds` 必失败;Promise 不 settle 时 stop 无效;journal O(n²);休眠后定时延迟 | 中 | — |
| **258** ✅ CLI 前端 | headless stdout 污染(含 plan 241 那条);plain 两个 stdin 读者;`--plain` 信任前连 MCP;启动期 panic | 中 | — |
| **259** ✅ server 输入与 worker | 唤醒信号被吞 steer 卡住;一行非 UTF-8 让 server 退出;`/provider` 残留 in_progress turn;delta O(n²) | 中 | — |
| **260** ✅ MCP 传输与 OAuth | Windows `cmd /C start` 的 `&`;stdio 写不受超时;刷新无超时;relogin 粘死;`tools/call` 重放 | 中 | — |
| **261** ✅ web_fetch | DNS rebinding 窗口;忽略 charset;先下满 20MiB 再看类型 | 小 | — |
| **262** ✅ TUI 正确性 | 选择器出错不恢复 raw mode;`@` 补全只跳过 `.jj`;两套宽度算法;Tab 粘贴错位;`as u16` 丢行 | 中 | — |
| **263** ✅ TUI 渲染缓存与事件循环 | 每帧重复解析 markdown 4–6 次;`@` 搜索/剪贴板/git 阻塞事件循环;面板键位等四类重复 | 中 | 262 |
| **264** ✅ 每轮与每次调用的重复计算 | 历史每轮深拷两遍;每次工具调用重建全部 schema 两遍;`+term` 必选判断偏窄 | 小 | — |
| **265** ✅ 同步/异步边界的约定 | 定约定;已读文件检查(含 FIFO 卡死)、后台 spawn 持锁、serve 工厂阻塞 | 小 | — |
| **266** ✅ 权限判定一次产出 | `Verdict` 贯穿到执行;同一命令解析 5–7 次;两套 glob 语义;tree 选项两份 | 大 | 243、244、245 |
| **267** ✅ 工具契约单一来源 | schema/解析/TS 声明三处分头演化;参数 helper 四份分叉;两个 `call_agent` bridge | 大 | 257 |
| **268** ✅ 后台执行 registry 统一 | 三套关闭流程、三份轮询、supervisor 样板;Windows 进程创建 80 行重复 | 中 | 255、257 |
| **269** ✅ 会话驱动器 | 四个前端各写 turn 生命周期，造成 250/258/259 里的三个 P1;`SessionDriver` 收归 core | 大 | 250、258、259 |
| **270** ✅ 模块切分与测试整理 | `tools/mod.rs` 按职责拆;计划编号测试文件;测试临时目录八份 | 中 | 264、267 之后 |

- **建议顺序**:安全四条 243 → 244 → 245 → 246 先做(260 的 Windows `cmd` 那条也可提前单独修);
  然后 247、248、249 这三条便宜的基础层;再按需挑 250–262;最后 263–270。依赖列之外的条目互相独立。
- **同文件的条目不要并行**:243/244/245/266 都在 `core/src/permissions/`;本文件每条都会改。
- 依赖关系的理由都是"先修具体 bug、再消成因",每一步都有测试兜底;反过来做也能做，只是要多写一遍。
- **每条在新会话里独立实现**(用户 2026-10-28 定)。开工只读根目录 AGENTS.md、本节与对应 plan 文件，
  不依赖立项那次会话的上下文。收尾：plan 文件状态改 ✅、补完成记录与提交号;本节表格该行 plan 号后
  加 ✅;「待复核」条目不成立的，在 plan 里划掉并写明原因，表格的一句话同步改。
- **多数条目有「开工先问用户」**,照全局规矩一次问一个点。几条要拍板的依赖：267 是否引入 schemars、
  261 是否直接依赖 `encoding_rs`(已定 2026-11-16：用)、256 的非覆盖 rename 是否允许直接用 libc。

## 〇′、批外五条:plan 200–204(2026-09-23 立,来自 `refs/chord` 调研)

**一条一个新会话**(用户 2026-09-24 定)。开工读本节 + 对应 plan 文件即可,plan 里写够了
行号、切法、坑、测试和收尾清单。出处与取值都在 `refs/README.md`「chord 固定源码调研」一节。

| plan | 一句话 | 开工先问用户 |
|---|---|---|
| **200** ✅ 裁的是请求,不是历史 | 请求级裁剪:旧工具结果在发出的请求里换成 stub,历史不动;**新 stub 只在缓存已凉时落**、已发的冻结(用户「不要破坏cache率」,没做摊销门) | ~~默认开还是关~~ 默认开 |
| **201** ✅ 没匹配上,要说差在哪 | `edit_file` 标点容错第三层 + 失败时给最近匹配块 | ~~① 直接写还是只报告;② 缩进要不要容错~~ 直接写;缩进不容错 |
| **202** ✅ 摘要一直失败,就别一直付钱 | 预测性压缩连续失败 2 次暂停 3 个 turn(断路器在 `History` 上);摘要请求补瞬时重试,与采样共用 `retry_delay` | ~~阈值用 2/3 还是另取~~ 照抄 2/3 |
| **203** ✅ 用户说过的话,压几次都还在 | 运行时逐字继承用户原话(`UserAnchors`);压缩后经真实 `read_file` 放回最近读过的 ≤5 个文件(`RestoredFiles`,写进替换结果并持久化);hook 输出与 harness 提醒补上 `Injected` 标记 | ~~摘要 prompt 第 2 节要不要收窄~~ 收窄 |
| **204** ✅ 开始了,不等于做完了 | 可能有副作用的调用(非并发安全 + `run_agent`/`workflow`/`run_program`)过完所有门后记 `tool_started` 行并 `sync_data`,崩溃修复分 `not run` / `interrupted…先核实`;**先于 182 做**,182 的 plan 已记一笔新行类型 | ~~要不要 fsync~~ 要;开工另问了判据,加上三个编排工具(教训 191) |

- **顺序约束只有一条:204 先于 182(`rollout.rs` 拆分)，两者现均已完成。** 其余互不依赖,与 177–186 也没有
  文件重叠,可任意穿插。
- 每条的"开工先问"都照全局规矩:一次问一个点,问清再动手。
- **`refs/chord` 本地 clone 已退休**(2026-09-24,随 204 删除,删前 HEAD 仍是 `cce05db`、工作树干净)。
- 同日还调研了 `refs/crush`(即刻退休,见 `refs/README.md` crush 节);它的**重复调用守卫按本地
  实测仍是死代码,没有立 plan**——后来者别当成漏掉了。

## 〇″、批外:plan 205 `/clear` 开新会话(2026-09-24 立)✅

**已完成(2026-09-24,`61dcc8a` + `3c76b1c`)**,七问的答案与实现要点见 plan 文件第八节。下面是立项时的原话:

用户看完三家参考后定的:`/clear` 从"原会话里抹白"改成"清屏 + 开一个全新会话"(新 id、新 rollout、
新的会话级状态),旧会话文件原样留着可 resume。核心是 core 里一个从现有 `Config` 派生新会话的缝,
**用不带 `..` 的解构让每个字段必须归类**,以后加字段漏分类就编不过。开工有 7 个点要问(plan 第五节),
一次问一个。顺带记了一个 rewind 之后 `cfg.session_id` 没换的问题(plan 第四节)。与 200–204、177–186
无文件重叠。

## 〇‴、批外八条:plan 206–213(2026-09-24 立,来自 `refs/pi` 复查)

**一条一个新会话。** 出处与取舍在 `refs/README.md`「Pi 全面复查(2026-09-24)」;plan 文件里写够了
行号、形状、坑、测试,开工问题一次问一个。

| plan | 一句话 | 规模 |
|---|---|---|
| **206** ✅ 超限、限流、欠费,三件事要分开认 | 溢出模式表 + 限流排除;429 带配额/计费不重试;`x-should-retry`、`retry-after-ms`。**已完成(2026-09-28)**:`provider/src/classify.rs` 一处认,HTTP 与流内共用;HTTP 上只有非 429 的 4xx 能算超长;开工三问都照推荐 | 小 |
| **207** ✅ 换了 provider,工具调用的 id 也得能过关 | 发请求时按目标 rail 规则确定性改写 tool call id,历史不动。**已完成(2026-09-28)**:`provider/src/tool_id.rs`;开工实测三条 rail 后规则比 plan 窄——Messages 限字符集(+64),Responses 只限 64 字节,Chat 不映射;跨消息重复不去重(教训 197) | 小 |
| **208** ⛔ 一次调用,改好几处 | `edit_file` 加 `edits[]`,都对原文件匹配、不重叠、原子写。**已搁置(2026-09-29)**:plan 推荐的「两种形状都收」pi 做过、一天后就撤了(模型频繁传错参数);本机 26 组同回复同文件多次 edit 全是两处、半截状态与相邻干扰 0 次。重开条件与起步形状见 plan 末节(教训 198) | 中 |
| **209** ✅ 压缩时告诉它什么最要紧 | `/compact <focus>`,只动 core。**已完成(2026-09-29,`1b966a9`)**:焦点拼在摘要请求最后那条指令之后，只偏重这一次(不进 anchors、不进 rollout),超 2,000 字符拒绝;开工两问照推荐。措辞比 plan 多一句"第 1、2、9 节只来自对话",是真实模型量出来的(教训 199) | 小 |
| **210** ✅ 退回去之前,先记下那条路上学到了什么 | rewind 时可选摘要被放弃的分支,运行时列出它改过的文件。**已完成(2026-09-30,`e9bf419`)**:picker 里 `s` = 先摘要再退回(Enter 照旧),只做 TUI;清单只列改过的(`edit_file`/`write_file`/`notebook_edit`,失败的调用不算);不做带指示的摘要——四问都照推荐。采样循环抽成 `compact::sample_shrinking`;rewind 编排挪进 core 的 `rewind::rewind`(照 `/clear` 的分法),plan 写的 worker 级测试才写得出来(教训 214)。摘要措辞已用真实模型实测(5/5,见 plan 第七节) | 中 |
| **211** 输入框按 shell 方式编辑（只保留移动） | **已完成(2026-10-13,`0c14028`+`a470e32`)**:Ctrl+A/E/B/F、Alt+B/F、Alt/Ctrl+←/→ 移动(词按字符类切,用户同意推荐);**用户决定不做撤销,随后把所有删内容的键整体回退**(Ctrl+W/U/K、Alt+D、Meta Backspace/Delete 均未绑定,Backspace/Delete 只无修饰时删);纵向导航不再把光标停进标签内部(教训 229) | 小 |
| **212** ✅ 先量,再调 | **已完成(2026-10-10)**：轻量行为评测 Markdown 协议定稿于 DESIGN；每次实验在对应 plan 记录，不新增平台、不承诺后续实现 | 设计 |
| **213** 起草时顺手看到的四件小事 | 下面列的四件,开工先问第 1 件怎么处理 | 小 |

- **顺序约束**(已解除):原写"209 与 210 都要从 `compact_once` 抽摘要循环"。209 做下来用不着抽——它只改
  最后那条指令消息(`summary_instruction(focus)`),所以**210 自己抽，没有先例要照**;抽的时候
  `compact_once` 已多一个 `focus` 参数。其余互不依赖,与 177–186 也没有文件重叠。
- **209 顺带记的两笔账**:① ~~`help`/`cost`/`context`/`clear`/`exit` 多写的字静默丢弃~~ **已修
  (2026-09-29)**:改为拒绝、不执行(`/clear takes no arguments; nothing was done`)。参考项目没有一家这样做——
  codex、pi 把整行当消息发给模型,cc 执行命令、丢掉参数——用户看过对比后照推荐定了拒绝。② **未修**:手动
  `/compact` 与预测性压缩的成功文案自己拼、不走 `compact::describe`,摘要请求缩小丢了最旧一段时这两处
  不说丢了几条(被动压缩说;历史里的标记三条路径一样)。
- **与用户核过、不立 plan 的**:follow-up 队列(steering 的 end guard 已覆盖)、内置模型元数据表
  (已有按模型配置窗口 + 实测上限)。理由见 refs/README 那一节第 4、7 条。
- **起草时顺带发现的四件小事 → plan 213(已完成,2026-09-28)**:运行中输入的已知 `/命令` 现在留在
  输入框里并给一行提示(未知 `/word` 与普通文本照旧 steering)、slash 命令发的是展开后的文本、Alt+字母不再
  插入字母、`COMPACT_SYSTEM` 上方的注释改回事实。四件各一个提交,细节与提交号见 plan 213。
- **另议**:摘要请求(`sample_summary`)带 `&[]` 工具、与 session 的缓存前缀不重合,输入全额计费。
  「摘要要不要复用 session 前缀(同一套 system + tools)」是个设计问题,不在 213 里,暂记于此。
- `refs/pi` 本地 clone 保留到 206–212 定案;之后按 chord 的做法退休。

## 〇⁗、批外:plan 214 答之前就要能看全计划(2026-09-29)✅

用户 dogfood 截图：计划审批时顶部被剪、要答完才看得全;选 No 之后提问面板多一步 `Notes (optional)`。
一次提交修完：计划 cell 原地取代它的 `exit_plan_mode` 行、计划审批不暂停 scrollback 提交、待答计划作为
最后一个 cell 也能冻溢出前缀;提问的备注步骤连 `QuestionAnswer.notes` 与 server 的 `notes?` 整条删除。
没做的两件(其它面板仍暂停提交、resume 的计划仍是工具行)见 plan 214 末节。教训 203。

**plan 215 每一行，要么在屏上，要么在 scrollback 里 ✅(09-29 立,09-30 做完，一次提交)。** 用户报"结论边输出边被剪"、
问"有没有彻底的方案";对照 codex(逐行冻结)与 grok-build 后定了 codex 的做法，不做 `/transcript` 兜底。落地:
markdown 渲染器前缀稳定(列表间距按源文本局部空行)、`assistant_stream` 同时给出"已定稿行数"(围栏里的代码逐行
定稿)、`render::shown_cells` 一处给出每个 cell 的显示行/定稿行数/`Leave`(画与冻共用)、`freeze_target` 取代
`commit_count`/`head_freeze_lines`/`is_committable`、只有补全弹窗还暂停提交、后台任务行需要时就整格离开。开工
两问照推荐(Running 工具行沿用 4 屏;引用式链接与跨空行 HTML 块接受)。与 plan 的出入(只认完整行、围栏配对与
`normalize_nested_fences` 同规则、嵌套围栏只退到内层行之上、4 屏按从该 cell 起的尾巴算)与测试表见 plan 215
第九节。顺带发现未修:HTML 块会并进下一段。教训 206。**同日补真实模型测试(第二次提交)**:逐同步帧重放 pty 输出，
找出两处第一次提交漏掉的——长紧凑列表写的过程中顶部被剪 2.9 秒(边界再认"最后一个块的行首")、提交前那一帧被
单独交付(改为与提交合成一帧);修后两次真实运行 0 违规帧。方法与数据见 plan 215 第十节。教训 207。

**plan 216 选 No,就停下来听 ✅(同日立、同日做完，一次提交)。** 人按的 No/Esc(plain 的 `n`、server 的
`cancel` 与一切没说清的回复)= `Decision::Stop`:这一条不跑，同批里还没开始的也不跑(开工另问、用户定，包括本来
不用审批的写),正在跑的跑完，轮次以 `EndReason::Stopped`(状态 `stopped`)结束、不再采样;headless 与 server
`decline` 仍是 `Deny`(不跑、继续)。`stop` 令牌在 `ToolCtx` 上、随 `TurnOptions` 进轮次：前台子 agent/workflow/
前台 program 共用，后台各自一份(后台被停会注回一条说明);排队中的审批与令牌赛跑、输了就撤回,TUI 在下一个
事件时把回复已关闭的面板出队。`exit_plan_mode` 描述按用户措辞重写(Yes 就做,No 就停，分歧先用
`ask_user_question` 问清)。细节、与 plan 的出入、测试表见 plan 216 第八节。教训 204。
**同日追加(第二次提交):** 真实测试(plain × Responses/Messages、真 TUI + plan 模式)机制全部照预期;但计划
措辞只部分起效，量了四版后把规则挪进 plan-mode 提示、写成三条限定过范围的动作(数字见 plan 216 第九节)。教训 205。
~~下一件:`--provider`(用户 2026-09-29 提「很有必要」)~~ **2026-09-30 用户定：不做了。**

**plan 217 推理要有地方放;一个字没说，就没有"接着写" ✅(09-30 立，同日按实测改写、做完，一次提交)。** 用户贴来
TUI:xhigh 下一轮推理把 32k 输出上限吃满、没有正文也没有工具调用，截断恢复追 "Continue exactly where you left
off",模型看不到上一轮推理，从头再想、再次吃满。64k 下同一输入重抽三次都在 35k 内收住(教训 210),于是**主修复是
提高上限**:Responses/Chat 默认 65,536;Messages 默认 64,000——开工实测 haiku-4-5 硬上限就是 64,000,而这个常量
还管 Unset/Off 与 Budget,plan 推荐的 65,536 会让 haiku 次次 400(教训 211)。用户随后要了**可配置的口子，两层都做**:
`[providers.x]` 与 `[models."x"]` 的 `max_output_tokens`,两层取小、可以往上抬;route 按(模型, thinking)解析出
一个数挂在 attempt 上，请求体、压缩预留、错误文案读同一个数,Budget 档是 `min(8,192 + budget, 上限)`,启动时
检查 budget 小于上限。**兜底**:`MaxOutputTokens` 截断且本轮没有可见正文 → 不再续写，以
`TurnError::OutputSpentOnReasoning { max_output_tokens }` 结束(不分 rail,文案不提 effort)。与 plan 的出入
(Messages 压缩预留 23,192 → 35,000、Mock 钉在 8,192、`ModelContextWindow` 不管)与测试表见 plan 217 第八节。
**顺带发现、随后修掉(第二次提交):** 同一秒起的会话会选到同一个 id——`new_session_id` 先查文件在不在、调用方
再建。`--fork` 撞上报 `File exists`;新会话更糟：追加用 `create(true)`,两个进程写进同一个文件、同一行里挤两个
JSON 对象，谁都不报错;两个 writer 若都在对方写入前建好，都以为文件是自己的，空手退出的那个可能在 Drop 时删掉
另一个的对话(读代码得出，实跑只复现了混写)。改成 `claim_new_session`:`create_new` 就是
选 id 的那一步，撞了换下一个后缀;新会话用 `Rollout::claimed_with_initial_route` 接手这个空文件(仍归自己、空手
退出照删),fork、`/clear`、server 的 thread/start 都走它。旧二进制同一秒起 6 个 headless:1 个文件、30 行里 6 行
解析不了;新二进制:6 个文件、各 5 行。教训 212。

## 〇、架构重整 plan 177–186(2026-09-21 排定，十条均已完成)

来源:plan 176 的体积棘轮落地当天,用户看了现状后一句「我要的是现有文件的架构重整啊」。
棘轮只是把债冻住,这一批是把债还掉。**十条互相独立、可任意顺序,一条一个新会话**,
plan 文件里写够了开工所需的一切(行号、code 行数、切法、坑、验收),不必重读本节。

独立性核过了:没有两条动同一个 `.rs`,没有一条需要另一条先落地。179/180 同在
`core/src/tools/` 但都只改自己那个文件,`tools/mod.rs` 谁都不碰;183/184 同在 `cli/src/`
但 184 保留 `mcp.rs` 当门面,`main.rs` 的 `mod mcp;` 一个字不动。三件例外要知道:

- **本文件是十条共用的**,每条做完都会改——并行开两个 worktree 会在这里冲突。
  (原先还有一处是 `architecture-baseline.toml`,**体积棘轮已于 2026-09-21 整体删除**,
  见教训 172 的后记。)
- ~~**179 一个会话闭不了环**:windows 分支本机跑不到。~~ **179 已于 2026-09-23 一个会话闭环**
  (见 plan 179 §五 与教训 183)。结论留给后面同类的条目:scratch crate 那条路**真的走得通**
  ——`[workspace]` 独立小 crate + `anyhow` + 照抄 workspace feature 的 `windows-sys` + 一个把
  `super` 提供的东西做成 stub 的 `lib.rs`,`cargo check --target x86_64-pc-windows-msvc
  --all-targets`;~~整 crate 交叉编译仍然走不通(`ring` 要 MSVC)~~ 2026-09-29 起整个 workspace
  也能对 Windows 做 check/clippy 了:给 Windows triple 指一个只造空产物的假 `CC`/`AR`(教训 201)。**⚠️ CI 已于 2026-09-22 删除**
  (教训 175),所以"三平台绿"不是收工条件,收工要照实写成"交叉编译通过,未在 Windows 上
  执行"——179 就是这么写的。**并且:本机 `cargo build` 绿对一个 `#[cfg(windows)]` 文件是零
  信息**,179 那次它一次就过,而文件里有 7 处坏掉的模块路径(教训 183)。
- **177 与 184 都会碰到 `supported_image_mime` 在两个 crate 各有一份**。两条 plan 都写了
  "记一笔、不合并"——**先做的那条不要顺手去重**,跨 crate 去重是两条都做完之后的另一件事。
  (**177/184 均已做**，两份分别位于 wire crate 的 `render.rs` 与 CLI 的
  `mcp/resources.rs`；跨 crate 去重尚未实施，另算。)

**判据:只拆职责堆叠,不追行数**(用户 2026-09-21 拍板)。行数只是发现问题的手段,
不是目标——这也是 plan 176 第二节自己写的判据。于是:

- **23 个超标文件里,10 个进这一批**(下表),它们的边界是现成的,拆完每块都能用一句话说清自己是什么。
- **3 个明确不拆**:`core/src/process_tree/windows.rs`(一整块 Win32 unsafe,Job/Debugger/spawn
  互相咬合)、`provider/src/responses.rs`(一台 SSE 状态机)、`core/src/agent.rs`
  (plan 142 刚把 `turn_rounds` 降到 123 行,`Turn` impl 是回合本体)。硬拆就是 plan 176
  警告的"为了一个数把 `impl` 的内聚切碎"。**不拆就是不拆,没有门禁替你盯着它们。**
- **5 个中间档,这一批不排**:`tui/src/app.rs`(一个 1338 行的 `impl App`)、
  `core/src/tools/mod.rs`、`core/src/provider_route.rs`、`tui/src/render.rs`、`tui/src/markdown.rs`。
  它们要读进去才能判边界,**没读之前不立 plan**——本批的十条都是读过骨架之后才排的。

| plan | 文件(code 行)| 拆出什么 | 规模 |
|---|---|---|---|
| **177 ✅** 三个传输里,只有 stdio 没有自己的文件 | `mcp/src/lib.rs` 884 → **481** | `stdio.rs` 434 + `render.rs` 90 | 小,已做(2026-09-22) |
| **178 ✅** 私有存储:一个文件里住着三套系统调用 | `cli/src/private_store.rs` 1291 → **78 + 测试** | `unix.rs` 342 + `windows.rs` 485 + `fallback.rs` 184 | 中,已做(2026-09-22) |
| **179 ✅** 平台分支已经盖好半间房子了 | `core/src/tools/fs.rs` | `fs/unix.rs` 232 + `fs/fallback.rs` 94 + `fs/windows.rs` 637→747 | 中,已做(2026-09-23) |
| **180 ✅** 前台跑完就结束,后台要活一整个会话 | `core/src/tools/bash.rs` 1064 → **446** | `bash/background.rs` 644 + 共用测试夹具 | 中,已做(2026-10-14) |
| **181 ✅** 一个 cron 解析器、一把文件锁、一个调度器 | `core/src/scheduler.rs` 1295 → **781** | `scheduler/{cron,store}.rs` + 共用测试夹具 | 中,已做(2026-10-14) |
| **182 ✅** 追加一行,和读一个会话目录,不是一件事 | `core/src/rollout.rs` 1715 → **336** | `rollout/{sessions,line,validate}.rs` + 共用测试夹具 | 大,已做(2026-10-14) |
| **183 ✅** main.rs 里藏着一个完整的 REPL | `cli/src/main.rs` 924 → **542** | `plain.rs` 400 | 中,已做(2026-10-16) |
| **184 ✅** 配置、生命周期、两个 ToolSource,一个文件 | `cli/src/mcp.rs` 1950 → **250** | `mcp/{config,lifecycle,tools,resources}.rs` + 共用测试夹具 | 大,已做(2026-10-16) |
| **185 ✅** 二十二个方法排成一张表,表在一个 impl 里 | `server/src/lib.rs` 1958 → **376** | `{dto,params,worker,thread_ui}.rs` + `methods/{threads,query,turn}.rs` | 大,已做(2026-10-16) |
| **186 ✅** 管线才是本体,另外四样只是邻居 | `core/src/permissions.rs` 1674 → **703** | `permissions/{rule,policy,facts,describe}.rs` + 共用测试夹具 | 大,已做(2026-10-16) |

顺序建议:177 ✅ → 178 ✅/179(同一个形状做两遍)→ 180 ✅/181 ✅/183 ✅ → 182 ✅/184 ✅/185 ✅ → 186。
177 最小,做完一次就知道这批的节奏对不对;186 语义风险最高,前面九条做完手感最好。

**177 做完的节奏读数(2026-09-22)**:整条是纯搬运,`use` 之外的改动只有三处可见性
(见教训 165),集成测试一行没改就是安全网。判据"拆完每块都能用一句话说清自己是什么"
落地时很好用:`stdio.rs` = 一个传输,`render.rs` = content 数组的两种呈现,lib.rs 剩下
"线协议本身"。plan 文件里的行号在做的时候略有漂移(stdio 段实际到 957 不是 960),
**按顶层项的边界切,不要按 plan 里的行号切**。

**178 做完的节奏读数(2026-09-22)**:这条的验收里有一句"facade 里 `#[cfg]` 归零",
它比"搬走三套实现"要求高——**最后一个 cfg 从来不在显眼处**。搬完三个平台文件之后
facade 里还剩两个:一个藏在共用函数 `validate_private_file` 的**函数体内**
(`#[cfg(unix)]` 的 0600 检查),一个挂在 helper 的**属性上**
(`#[cfg(any(unix, windows))] fn private_file_name`)。前者变成契约的第七项
`validate_private_permissions`,后者在两个平台文件各留一份。判据见教训 167。
另外开工时文件已从 plan 记的 1088 code 涨到 1291——**plan 里的行数是当时的读数,
开工先自己量一遍**,切法不受影响。

### 这一批的统一纪律

1. **行为零变更。** 重构提交里不夹修 bug、不夹收紧、不夹改文案。搬代码时发现 bug,
   单独记、单独提交、单独带测试。几个安全边界文件(178/179/186)的自查标准是:
   diff 里除 `use` 之外应该接近零改动。
2. **测试跟着代码走。** 这些文件的测试都在文件底部的 `#[cfg(test)] mod tests` 里,
   靠 `use super::*` 够私有项。搬走一块代码,覆盖它的测试必须一起搬,否则够不到。
   **按测试实际触达的私有项分,不要按测试名猜。** 几条大的(181/182/186)测试搬运量
   比代码搬运量还大:permissions 4177 总行里 2545 行是测试。
3. **新文件瞄准 ≤800 code 行。** 这是判断切得够不够的手感,不是门禁——体积棘轮
   2026-09-21 已整体删除(见教训 172 后记),现在没有任何机器在量这个数。
   切法仍要一次切到位:**判据是"拆完每块都能用一句话说清自己是什么"**,不是行数。
   Plan 181/182 完成记录的 code 行按同一朴素物理行口径统计：取
   `#[cfg(test)] mod tests` 之前的非空、非 `//` 注释行；其他单独的 `#[cfg(test)]`
   项及其模块声明照计，不展开条件编译。因此 `scheduler.rs` 为 781，`rollout.rs` 为 336。
4. **可见性只提到够用为止。** 文件私有的项搬进子模块后父模块要用,提 `pub(super)`;
   跨模块才提 `pub(crate)`。别顺手改 `pub`——那会把内部形状变成 crate 的 API。
5. **对外符号表一个不少不多。** 几条 `pub` 面大的(182 的 `rollout::`、184 的 `mcp::`、
   185 的 server)开工第一步是 `grep -rn '<模块>::' crates/` 把现有对外符号列全,
   收工按这张表核对。

## 〇之一、批外的三条:plan 187 ✅ → 188 ✅ → 190 ✅(2026-09-21 立,有先后)

来源是一次「为什么模型列了六条候选却没调 task 工具」的对话。**不属于架构重整那一批,
和 177–186 没有文件重叠,可任意顺序插入。**

`task_*` 的依赖图(`blocked_by`、环检测、blocker gate、正反向投影)是 plan 71 为
**多 agent 协调**建的:child agent 各自认领,dependent 被 blocker 挡住。plan 72 把图
收紧成 depth-0 root-owned、child 再也看不见 `task_*` 之后,**那个世界没了,图留了下来**——
现在只有 root 一个写入者,环检测在防它自己成环。plan 73 已经用同一个判据砍掉过 owner
(「没有可执行语义的字段不该留在公开 schema 里」),**这次轮到 `blocked_by`**:它在
`tools/task.rs` 之外唯一的真消费者是 `tui/src/render.rs:151` 的 `open_blockers`,
换来的只是面板上一行标注。

**187 已完成(2026-09-21)**:依赖图与状态倒退检查一起删,`task_*` 退化成一张平表。
五个工具描述 1597 → 892 字符(`task_update` 472 → 109),`task.rs` code 行 628 → 424,
TUI 面板不再标注 blocker、pending 不再分两组。`make check` 全绿,`make mock` 跑通。
`make parity` 当时红了一下:本机语料验证器断言 task schema/错误文案,还把行号区间
钉进 `task.rs`,删行就 "range outside file"。**同一天已按用户指示改好,现在全绿**——
改的是本机语料,不在版本控制里,仓库无对应提交。教训 156 记了这件事。

**188 已完成(2026-09-21)**:五个 CRUD 收成一个 **`todo_write`**,整表覆盖,
`{"todos":[{"subject","status"}]}` 两字段都必填。`task.rs` code 行 424 → **197**,
工具定义 5 个 / 1597 字符 → **1 个 / 241 字符**,`builtin::ALL` 36 → 32。
`description`、`id`/`task_id`、epoch rollover、ID 高水位、`TaskView` 一并消失;
`revision`(TUI 的 stale fence)与 `TaskRegistry::clear()`/`snapshot()`(`/clear` 在用)保留。
**同表重写不推进 revision、不发快照**,所以模型每轮重述同一张表不会让面板闪。
五个 `task_*` 退役名进 reserved 并各有断言守着;`todo_write` 反向**移出** reserved。`make check` / `make mock` 全绿;
`make parity` 又红了一次(同教训 156),本机语料已改完、不在版本控制里。
两处 plan 没预见的:**server 的线程隔离测试删了**(整表覆盖让那条性质从工具面不可观测,
见教训 158),**`BASE_SYSTEM` 那句复数顺带改了半句**(另半句留给 190,见教训 159)。

**同日第二次提交 `f50dec0`:工具改名 `task_write` → `todo_write`**(用户一句「task 这个名字太重了」)。
形状一个字没变,改的是名字和它带起的整个类型族:`TodoRegistry` / `TodoSnapshot{revision,todos}` /
`TodoItem{subject,status}` / `TodoStatus` / `Event::TodoUpdated` / `Config.todos`,
文件 `tools/task.rs` → `tools/todo.rs`。判据是 **`task` 在 kloop 里超载三样**
(`BackgroundTask`、`ScheduledTask`、这张表),而超载的代价每次调用都在付。
复用退役名的顾虑核查过不成立(旧 `todo_write` 是 `{content,activeForm,status}` 且全 depth,
字段名不同,strict parser 会拒)。全仓 "task graph" 措辞一并改成 "todo list"。
**机械改名误伤了 `Item::SubAgent`/`Cell::Agent`/`BackgroundTask`/`tokio::task`,见教训 160。**

**同日第三次提交 `019660f`:兼容包袱全删**(用户「代码删干净,不要兼容」)。`reject_unavailable` 的三条
改名指引(`task`/`wait`/`kill_bash`)、`bash` 的 `run_in_background` 改名提示(两处重复)、
`reserved_names()` 里的八个退役名、以及只为它们存在的测试,一起删。现在**退役名一律
`unknown tool: <name>`**,MCP 服务器可以叫 `task_create`。保留的三样别顺手删:
`builtin::ALL` 派生的 reserved(在役名保护)、`structured_output`(内部协议名)、
`rollout`/`codemode` 的 "legacy … cannot be resumed"(那是**拒绝**旧数据,方向相反)。
见教训 161。

**190 已完成(2026-09-21,提交 `7f7da73`)**:表停住就把它还给模型。
`TodoRegistry::round_boundary_reminder()` 在每个 **depth-0 round 边界**被问一次,
到点了就把一个 `<system-reminder>` 块当 user message **追加在历史末尾**
(`agent.rs` 的 `remind_todos`,和 `drain_inbox`/`drain_local_mailbox` 并排)。
**绝不进 `injected_context`**(缓存前缀最前面,session-stable)——这是这条 plan 的硬约束,
DESIGN.md「Root-owned session todo list」一节写下了完整契约。

到点 = 表**连续 8 个边界没变**,且这个状态**还没通报过**:非空表**同 revision 只发一次**,
空表**每个会话只发一次**。写入(推进 revision)重置计数,所以持续更新列表的模型永远不会被提醒;
重述同一张表不算变化(它本来就不推进 revision)。`/clear` 连节流状态一起复位——
新会话的第一张表要重新等满 8 轮,空表提醒重新上膛。depth>0 整个跳过:
子 agent 没有 `todo_write`、也没有表,而且它的边界不会推进 root 的计数。

同时改了 `BASE_SYSTEM`(`context.rs`)那句的后半——**这半句可能比整套注入机制更值钱,
而且它 session-stable、不伤缓存**:原文「send it in the same round as the work it
describes, never as a round of its own」管的是**更新**,却在「计划刚成形、这一轮没有
work 可捎带」的那一刻把**开列**也禁了。现在分成两句:**计划清楚的那一刻就把表写下来,
这一次调用值得单开一轮**;之后的更新才和工作同轮发。

**开工时问用户定的两个数(第五节)**:先查了参考项目再定(见教训 174)。
**N=8**、**空表也提醒(整会话一次)**。原本建议的是 N=3 + 空表不提醒,
查完 cc 的形状后两个都改了。

**真机 dogfood 跑了第一批三个会话(同日,详见 plan 文件末节)**:注入在真机上确认可用
(空表提醒按预期在第 8 个边界落成一条独立 user 消息)。真多步任务**新旧构建都建表**,
差别在形状——新的在动手前**独占一轮**建表、收尾前改成 completed;
`f90ace5` 那个旧构建把建表**捆在第一轮工作里**、之后再没更新,turn 结束时表是过期的。
方向对上了第六节点名的两个数。**但 n=1/组、同一个模型,不算第六节要求的那次对照**;
另外**空表提醒对一个不想记清单的模型没用**(会话 1 读到后照样没建)。
**后续状态（2026-10-21）**：已追加真实使用观察、八会话受控对照和 96 次固定轨迹
缓存实测，效果欠账已补，但没有证明稳定的建表或更新收益，见 plan 190 末节。
上面是 2026-09-21 首批记录。

## 〇之二、上一批:plan 149–156(2026-09-15 排定)+ 158(2026-09-17)+ 176

来源是一次借鉴项目调研(`refs/grok-build` + `refs/deepseek-harness`,结论见 `refs/README.md`
的 2026-09-15 节),收尾时用户问"kloop 主要在 macOS 上用,该提高哪些能力",按 **macOS-only**
前提重排出来的五条,加上后来从工具层读出来的三条(154、155、156)。每条都是一个会话任务,
plan 文件里写够了开工所需的一切;**八条互相独立、可任意顺序**。**158 不属于这批**——它来自 2026-09-17 一次「审我的 config.toml」的对话,滚成了 provider schema 重新设计,规模比上面任何一条都大:

| plan | 做什么 | 规模 | 建议 |
|---|---|---|---|
| ~~**149** 二十一次抽查,没有一次整屏~~ ✅ | TUI 测试从点断言升到整屏基线 | 中 | 2026-09-16 完成。用户拍了 `insta`(全仓第一次引入,dev-only)。六张整屏基线、`wait_for_quiescent`、四类规范化,negative control 过 |
| ~~**150** git 在逐字节抄,APFS 本可以一次克隆~~ ⛔ | worktree 改 `--no-checkout` + `clonefile` CoW | 中 | **2026-09-16 撤销**。前置问题有答案了:`worktree.rs:290-293` 的 base 只有 `HEAD` 和 `origin/HEAD` 两种,**都是提交**,没有"以当前文件为准"那一档;`Fresh` 那条差得更远,CoW 过去会把 local-vs-origin 的全部差异伪装成未提交改动,撞死 plan 56 钉在 base commit 上的 provenance 与删除判定。成本(每棵树重写 139 MB parity fixtures)是真的,但该走 sparse-checkout,要另立 plan |
| ~~**151** 模型在原地打转,没有人发现~~ ✅ | read_file 重读 advisory + 每工具 cooperative 超时 | 小 | 2026-09-16 完成,两次提交。**第一件**:用户问「你推荐呢」→ 量了三个新数 → 判定认下、改三处(去掉用户消息清零、3/5/8 改成「第 3 次之后每 3 次」、清零按 `FileVersion` 而非工具名),教训 145/146。**第二件**:照教训 143 先读了 cc(MCP 工具超时 ≈27.8 小时 = 等于没有)和 dsh(只管声明了预算的工具)的取值,又改两处——取消之后还得兜底丢 future(ToolSource 那条路**没有 cancel token**),计时挂 `execute_tool` 外面而不是 `run_gated` 外面(否则砍掉等人审批的调用),教训 147 |
| **152** grep 找得到那个词,找不到那个定义 | tree-sitter 符号索引(新 crate) | 大 | **建议挂着**。唯一新增子系统,收益最不确定;等一次"模型因为找不到定义而改错地方"的真实案例 |
| **153** 四个挂点看不见的时刻 | hooks 补 `permission_denied`/`pre_compact`/`post_compact`/`session_end` | 小 | **2026-09-16 只做了第三节那笔旧账 ✅**(`agent_type` matcher,一次提交):类型从 live Agent 目录送到两个子 agent 挂点,matcher 按类型筛,无类型的报 `default`(codex/dsh 的形状,cc/grok 那条 fail-open 路线不选)。**四个新挂点仍然挂着**,等第一个真实需求。开工前的描述有一处不成立:子 agent 事件配 matcher 此前是**报错**(`startup.rs` 有校验),不是静默不筛,教训 151 |
| ~~**154** 一条结果有上限,一轮结果没有~~ ✅ | 并发批加上限 + 一轮工具结果的总预算 | 中 | 2026-09-16 完成。用户一句「看参考项目」把三个待定点全部交给参考回答:统一 `MAX_CONCURRENT_TOOL_CALLS` = 10(cc/deepseek 同值,**不分类**)、`ROUND_OFFLOAD_CAP_CHARS` = 4 × 单条 cap、按大小降序贪心 spill + 落盘失败回退内联。plan 说的「两处聚合点」不存在,教训 143 |
| ~~**155** 改大文件的一行,先付六次读~~ ✅ | `edit_file` 的资格从"读过全文"放宽到"读过一次" | 中 | 2026-09-16 完成。plan 49 那条裁决**推翻了**(用户同意;完整读买到的安全性比看起来少——"改到两个长得一样的地方里错的那个"是 `old_string` **唯一性**挡住的)。但**形状不是 plan 设计的那个**:用户一句「看参考项目」→ 五家里**没有一家实现区间资格**,cc/codewhale/dsh 都只要"读过一次"、grok 把 `skip_read_before_edit` 退成 "Deprecated runtime no-op"、codex 什么都不要求。于是 `ReadRequirement::{CompleteFile,CompleteNotebook,AnyRead}`,第六节四个坑里三个直接消失。实测 18 次读 / ~122k tok → 3 次读 / ~1.8k tok,教训 150 |
| ~~**156** 三件小事,各值一次提交~~ ✅ | `bash` 补 `description`;沙箱 deny 配对加回归测试;edit 拒绝时报出该读哪一段 | 小 | 2026-09-16 完成,三次提交(三件都做了)。**第二件的前提说错了一半**:既有测试早就断言了那两条 deny,缺的是"普遍不变量"而不是"任何测试";**第三件 plan 给的提示词是错的**,照着读解不开锁,换成"第一行没读过的行"并加了一条"照提示读完 edit 真的成功"的测试,教训 148。第四件(图片按像素降采样)问了用户,**做了**——查官方 vision 文档时两个数推翻了原判断,见教训 149 |
| ~~**158** 模型的事实,被当成了用户配置~~ ✅ | provider schema 重做:`[models.x]` 知识段、`providers`/`provider` 改名、`default_model`→`model`、删顶层 `model`/`effort` 与 `fallback_model`、切换后重算预算 | 大 | **2026-09-17 排定,用户已逐点拍板**,开工前没有待定项。破坏性变更、不做兼容。**2026-09-17 完成,两次提交**(改名与删除一次、知识段与预算一次)。plan 里"窗口 = min(模型, 网关, 200k 兜底)"的措辞是错的,兜底不能参与 min——参与的话声明真实 1M 也会在 200k 压缩,实现时纠正。`models` 可省略这条语法糖此前根本没实现(一直是 required),写验收测试才逼出来。第 6 项比估计轻:`clone_with_provider_route` 本来就是切换的重建点,只需给 Config 加一条"预算能否被重算"|
| ~~**159** 选 provider、选 model、选 effort,是同一条路的三个入口~~ ✅ | picker 补第三级 effort;新 `/model` 入口;三个命令按起始层级分工 | 中 | **2026-09-17 排定并完成,一次提交**。验收全过。两件 plan 没写到的:① **`/provider` 在第一个 turn 之前本来就是坏的**(空时间线,`append_provider_route_changed` 拒收;只有 `/effort` 会先 `ensure_initial_provider_route`),而 picker 恰好把它变成最常走的入口——三个入口现在共用 `commands/provider.rs::apply`,guard 在里面,留了回归探针;② "一条命令一条修订"逼着 `commit_effort` 和 `switch_with` 合并成一条写入口(`EffortRequest`),教训 155。另外多了一张整屏基线 `effort_picker_24x80` |
| ~~**160** 一屏之内的三个体验问题~~ ✅ | bash 命令另起一行;粘贴的文本在滚动区显示全文;esc 有草稿时两下清、空了才中断 | 中 | **2026-09-17 用户贴着自己的屏幕提的三条,当场做完,两次提交**。三条互不相干,都在 TUI。第一条顺带修掉一个真 bug:`clean()` 把控制字符整个丢掉,heredoc 的换行消失后 `<<'EOF'` 和下一行的 `module` 黏成一个 token。第二条暴露了一条**分叉了很久的显示路**——实时提交回显压缩标签、`--resume` 重放回显展开全文,同一条消息两种样子,教训 156。第三条我第一版做成了「有草稿就一下 esc 清掉」,**用户当场纠正**:cc 是「有草稿第一下只提示、第二下才清;空的时候直接 cancel」——清草稿也是不可撤销的破坏性动作,和退出一样值一次确认,而中断 turn 没什么可失去的。第二次提交照 `ctrl_c_exit_armed` 的形状加了 `esc_clear_armed`。新整屏基线 `bash_command_row_24x80` |
| ~~**161** 跑着的这个二进制,是哪一份代码~~ ✅ | 横幅标题行补编译时的 git 戳 | 小 | **2026-09-17 用户一句「应该显示程序的版本号,比如编译时的 git」,当场做完,一次提交**。`crates/cli/build.rs` 戳 `--short=7` 的 HEAD,标题行右边 dim 显示 `v0.1.0 (2319ea3)`。**不做 `-dirty`**(准确的 dirty 要 build script 每次重跑;不重跑就是错的,而且它答不了「我刚改的代码在不在里面」)。build.rs 放叶子 crate 而不是公共 crate,rerun 只挂 HEAD/ref/packed-refs 并剔掉不存在的路径(Cargo 把 stat 不到的路径当永远脏)。顺带修掉一个真 bug:框宽 cap 只减了两条竖线、少算两列 padding,内容顶到 cap 时框比终端宽 2 列。**第二次提交是用户追加的 `-V`/`--version`**(与 `--help` 同为 local fast path,输出与横幅同一条串;不占 `-v`,留给将来的 verbose)。教训 157 |
| ~~**162** 挑一个会话,不该先读一串 id~~ ✅ | `--resume` 的编号列表换成全屏 picker | 中 | **2026-09-18 用户贴了一张 cc 的 resume 截图说「体验更好一些」,问了一个点(做到哪一档)→ 核心档,当场做完,一次提交**。全屏卡片 + 输入即搜 + `↑↓`/Enter/Esc;底部那排(跨项目/分支/worktree/预览/重命名)**没做**,其中「按分支过滤」还压着前置:会话文件不记 git 分支。三件实现里才看清的事:① 旧路径**每条会话读两遍全文**(`resumable_sessions` 过滤空会话 + `session_line` 取标题,都是 `inspect_session`),picker 第一帧付不起这笔钱,于是有了 `session_digest`(读到第一句用户的话就停);② 副标题用**文件大小**而不是消息数,正因为消息数要整文件解析,cc 选大小是同一个理由;③ ratatui 的 inline viewport 在 `Terminal` drop 时把光标停在视口**底部**,所以「回到视口顶清屏」必须排在 drop 之后,否则界面消失后正文从第 24 行开始打。教训 158 |
| ~~**163** 同一份用量,网关发了两遍~~ ✅ | chat 轨的重复 `usage` 从协议错误改成以最后一份为准 | 小 | **2026-09-18 用户改配置换轨后第一轮就报 `received duplicate usage`,当场查完做完,一次提交**。真机 curl 三次复现:`gw-cn` 的 glm 路由把**逐字节相同**的一份 usage 同时挂在 `finish_reason` 帧和尾部 `choices: []` 帧上。此前没撞上只因为 9/17 起的会话全走 responses 轨。修法是后到覆盖(尾帧是 `include_usage` 契约的权威帧),不做"相同才放行"(kloop 没有裁判依据)、不做累加(会让 token 翻倍污染 `/cost` 与压缩预算)。顺带查到 `deepseek-v4-flash-0731` 在 chat 轨上 403 `purpose_mismatch`,`models` 白名单里那条在 `wire_api = "chat"` 下是死的,**没改**。教训 159 |
| ~~**164** 自己产的 reasoning,被自己判成不可能~~ ✅ | `validate_provenance` 的 `Plain` 形状不再禁止 chat 家族 | 小 | **2026-09-18 紧接 163 的第二轮报错,当场查完做完,一次提交**。`provider/src/openai.rs` 把 `reasoning_content` 转成 signature-less thinking(有测试锁死,glm/deepseek 都发),`core/src/provider_route.rs` 却断言 "Chat carries no reasoning at all"——那句注释把**不回放**写成了**不产生**。后果是 chat 轨上任何会开始 thinking 的模型**走不过第二轮**,且落盘校验共用同一个函数,**已写出的会话连 resume 都打不开**。只放宽 `Plain`(`Redacted` 仍然只有 Anthropic 有);strip 留在 `history.rs` 的投影里不动——它本来就写对了,只是被排在前面的校验挡得没机会跑。教训 160 |
| ~~**165** 模型自己写坏的 JSON,不是坏掉的协议~~ ✅ | tool arguments 先白名单修复,修不动的变成可回灌的失败调用 | 中 | **2026-09-18 换轨后的第三次报错,用户拍「先兼容,再可恢复」,当场做完,一次提交**。第一次报错只有 serde 的列号、原文没人留,于是先让错误带上原文(400 字节封顶),**下一次报错立刻定性**:`"description": 查看提交概要与文件列表` 少了引号,responses 轨同样复现——与轨无关,是模型通病(13 次采样全合法,偶发但一发就是一整轮)。新 `provider/src/tool_input.rs` 只修三种读法唯一的失误(裸值补引号、字符串里的裸控制字符、尾随逗号),**重写完仍交给 serde 判定**,歧义一律拒绝——参数会变成 shell 命令,靠猜的修复就是一条模型没写过的命令。修不动的走新 `AssistantBlock::InvalidToolUse`,**只活在 provider→core 这段流里**:落历史规范化成 `input: {}` 的普通 `tool_use`(于是 rollout / native / 回放一行不用改),原文和解析错误走 `is_error` 的 `tool_result` 回给模型,这一条不分发、同轮其它调用照常。三条轨统一,Anthropic 也不留例外。教训 161 |
| ~~**166** 别人的审查清单,只留门禁抓不到的~~ ✅ | 上游 rust.md 摘成 `.kloop/skills/rust-review` | 小 | **2026-09-18 用户丢来 `alibaba/open-code-review` 问「对项目是否有帮助」,调研完的结论是工具不装、只摘它的 Rust 规则清单,用户拍「摘成 .kloop/skills 技能」,当场做完,一次提交**。筛选标准只有一条:**CI 的 clippy `-D warnings` 能抓的一律不收**——builtin `code-review` 本来就把 linter 能抓的排除在 finding 之外,收进来就是走不到审查那一步的噪音。于是「锁跨 await」整条改写(默认 lint `await_holding_lock` 已覆盖 std guard,只留 tokio guard 与跨用户代码那一面),`unwrap_used`/`redundant_clone`/`cast_possible_truncation` 这类**故意不开**的 lint 则保留并在条目里注明原因。另加一节上游没有的「与外部流的契约」,四条全部来自 plan 163/164/165 与教训 7/8。**发现是 cwd 相对的**,所以它只在仓库根起的会话里存在;**当天即移出仓库**:接着做的 `go-review`(上游 `rule_docs/go.md`)把位置戳穿了——kloop 仓库里没有一行 Go 代码,而发现是 cwd 相对的,放 `.kloop/skills/` 的 Go 清单永远不会出现在有 Go 代码的地方。于是两份都落在 `~/.kloop/skills/`,`.gitignore` 的洞与那条测试一并回滚,**仓库里最终只留下 docs**。代价是两份清单不在版本控制、也没有任何东西检查它们;要拿回这两样只有做成 builtin。教训 162 |
| ~~**176** 没有一道门拦着文件继续长~~ ✅ | 文件体积棘轮:policy + baseline + 只卡增量,做成一个 `cargo test` 直接进 `make check` | 中 | **2026-09-21 排定并完成,一次提交**。用户拍阈值 800(唯一待定点)。`rust/architecture-policy.toml` + `architecture-baseline.toml` + `crates/cli/tests/architecture.rs`(门禁 + `#[ignore]` 的更新器 + 8 条口径单测)+ `make arch-baseline`。**plan 第一节那张表是错的**:按行扫两个方向都会错,`render.rs` 真值 1126 不是 2148(测试里 `"}}]"` 打平了配平)、`windows.rs` 真值 1173 不是 1090(`#[cfg(test)] use …;` 没花括号,按行扫一路吞到下一个块),所以口径落在一个小词法器上。真实现状 127 文件 / 53685 code 行 / 23 个超标。**一处偏离 plan**:基线落后于现实做成失败而不是提示——libtest 吞掉通过测试的输出,提示谁都看不见;不危险是因为更新器只降不升、从不新增。教训 172。**⚠️ 2026-09-21 同日整体删除**(用户:「都删除,没有意义」),三个文件与 `make arch-baseline` 全部移除,理由见教训 172 的后记 |

**同一轮调研里查过但不立 plan 的一条**:grok 记录了 macOS Seatbelt 的 `mv x y && cat y`
绕过(deny 按路径,文件被移出被 deny 的路径就绕过了)。查下来 kloop **已经防住**——
`cli/src/startup.rs:804-805` 对同一个 `private_state_root` 同时设了 deny read 和 deny write,
源目录不可写就 mv 不走,`with_allowed_read_path` 的注释("Read-only: the write deny on that
ancestor is untouched")说明这个配对是有意的。**唯一值得补的是把这个配对固化成测试**,
免得将来有人只加 read deny 就留洞;太小,顺手做掉即可,不占一个 plan。

**本轮调研里我两次下错结论,都是按单个文件名判断、没往下看一层**:先说"kloop 没有 bash
命令拆分"(实际在 `core/src/shell.rs`,不在 `permissions.rs`;已由 `9ae424d` 更正 `refs/README.md`),
再说"TUI 测试没有虚拟终端解析"(实际在 `tui_pty_support/mod.rs`,不在 `tui_pty.rs`)。
接手 149-153 时**不要按文件名推断现状**,plan 里写的行号都是读完文件之后记的。

**这一批之外,2026-09-17 停掉的一条**:**Plan 67**(`read_file` PDF 分页读取)。
它 2026-08-07 起就是 ⏸ 暂停,这次重新调研完、路线摆到两条(document wire + 切页 / 渲染成图),
问用户走哪条时答案是「目前不需要支持 PDF」,**一行代码没写**。查清的事实全部并进
`docs/plan/67-pdf-native-read.md` 文末的「⛔ 停」一节,`docs/capability-report.md` 第 85 行与
第四节 T0 行已销账。三点别再重推:

- **plan 49:185 挂的两个技术前置条件——精确 fixture、canonical wire 可表达——今天都已成立**
  (fixture 一直在 `refs/claude-code-2.1.220/fixtures/normalized/read-special-contract-1.json`;
  Anthropic 官方文档明写 `tool_result.content` 可以直接放 document block)。拦住它的是第三个
  从来没写进那条裁决的条件:有没有人真的要读 PDF。
- 因此 **Plan 67 第二节选的乙路(纯 Rust 渲染 PNG)不再是唯一可行的那条**,重启时先重选路线;
  它「非目标」里那句"不做 provider document blocks"是 2026-08-07 的信息。
- **Plan 67 这次差点被重复立一遍**(一份 plan 157 写出来又删掉):它从来没进过本文件,也没进过
  capability-report——那两处只写"PDF 原生分页读取仍待实现",不点 plan 号。教训 152。

## 〇之三、更早一批:plan 138–142(2026-09-11 排定,已全部完成)

plan 136 的全仓通读(12.5 万行)把当时不该混进清账的条目挂成非目标;用户要求把它们排成
计划。五条**互相独立、可任意顺序**,每条都是一个会话任务,plan 文件里写够了开工所需的
一切(现状、行号、做法、坑、验收、要问用户的点),**不必重读 136**:

| plan | 做什么 | 规模 | 备注 |
|---|---|---|---|
| ~~**138** 一个工具,一个地方~~ ✅ | 内置工具的七处并行 `match` 收成一个 enum,让编译器点名 | 大 | 2026-09-14 完成(`tools/builtin.rs`);顺带修了 `reserved_names` 漏掉 `run_program`/`stop_program` 的真 bug,教训 131 |
| ~~**139** 骨架抄了三遍(和两遍)~~ ✅ | 三条 rail 的 SSE 驱动 + `atomic_replace` 的 unix/windows | 中 | 2026-09-14 完成(`provider/stream.rs` 的 `SseFrames` + `fs.rs` 的三个平台钩子);plan 给的 `AsyncFnMut` 形状在 stable 上编不过,改拉取式,教训 132 |
| ~~**140** 那张字段表,抄了七遍~~ ✅ | 五份测试 Config fixture + `config.rs` 两个手抄构造 | 小 | 2026-09-14 完成(`tools::testutil::TestConfig`;`Config` derive `Clone`,两个构造只列差异 + `config.rs` 的 `subagent_contract_tests`);core 内实际是**七**份不是五份,`Arc<Config>` 上的 `.clone()` 歧义,教训 133 |
| ~~**141** 一个不睡觉的调度器~~ ✅ | 每秒一次磁盘轮询 + cron 逐分钟扫 52 万次 | 中 | 2026-09-14 完成(`scheduler.rs`:轮询改成只有真持有 durable job 的会话才付、间隔 1s→15s;`next_after` 按字段跳跃 + offset 折半守 DST);plan 三条路都没选对,教训 134 |
| ~~**142** 那六个长家伙~~ ✅ | `turn_rounds` / `responses::stream` / `apply_core` / `main` / `run_one` / `ui_loop` | 大 | 2026-09-14 完成(六个函数六次提交,降到 123 / 70 / 59 / 46 / 84 / 84 行);plan 建议的"别重写 turn_rounds 的循环"与它自己的 150 行验收线互斥,教训 135 |

依赖只有两条:142 的 `run_one` 在 138 之后(**138 已完成,解锁**),142 的
`responses::stream` 在 139 之后(**139 已完成,解锁**)。其余随便挑。做完一条就在该 plan
补 ✅ 节,并回 136 第五节销账。

**这批已全部完成(2026-09-14)。** 派生出的 **~~plan 143 目录藏起来了,门上没人查~~ ✅**
也已完成(2026-09-14):`reject_unavailable` 里那张手写的五个 `task_*` 名字换成
`Builtin::unoffered`,定义成 `all_tool_defs` 两个块的**补集**,门与构建器按定义不会漂移。
用户拍板 `Gate::Surface` **一起**管,所以 surface 尾巴那 13 个也进了同一道门。修掉两个真
bug(子 agent 能取消 root 持有的后台执行;`wait_for_activity` 空转到超时,最长一小时)。
顺带把 `TestConfig` 的 surface 默认从全关改成全开——44 条测试原本在演一个不可能发生的
会话。提交 `d055fd6`,教训 136。

派生出的 **~~plan 144 一个重定向 token,把整条脚本拖下水~~ ✅** 也已完成(2026-09-15;提交
SHA 以本条所在提交为准):用户看着自己项目的 `permissions.json` 说「加了很多的
`bash_script_no_sandbox`,都命不中,完全没意义了」——45 条 allow 里 38 条是逐字脚本规则、
占 13.2 KB、**互不相同(复用率 0)**,其中 29 条不可解析的唯一原因就是末尾一个 `2>&1`。
`shell.rs` 的白名单遍历见到任何重定向节点就整条判 `Opaque`,而 plan 135 修的是"opaque 记
不住",没修"为什么 opaque"。本轮让**不产生 argv 看不见的读写**的重定向(`2>&1`、`>&2`、
`…>/dev/null`)照常解析,`> f` / `< f` / heredoc 仍然 Opaque;那 29 条于是回到
`bash(go test *)` 这条既有规则底下,一次都不该再问。顺带把 bypass 层的一个洞收紧了(见
教训 137(d)),并清掉了用户那份文件里的 38 条死规则。教训 137。**续作 ~~plan 145 一个永远不会重复的键~~ ✅**(2026-09-15,同一会话):按
教训 137(b) 把逐字规则退回会话级,净删 60 行;动手前先核了磁盘——7 个项目桶里
`bash_script` 规则 0 条,所以删掉解析分支不会让谁的 policy 整份 fail-closed。

**~~plan 146 一个把自己名字说了两遍的目录~~ ✅**(2026-09-15):workspace 目录 `kloop/` →
`rust/`,仓库根与工作区不再重名(绝对路径不再是 `.../kloop/kloop`)。我推荐过 `engine/`、
也提过"不进非 Rust 代码就该拉平到仓库根",用户拍板 `rust/`;**拉平那条仍然挂着**,动之前
得先定这仓库会不会进非 Rust 代码。crate 名、`.kloop/` 运行期目录、`kloop-worktree-` 分支
前缀都没动。真正会断的是四处被程序读的路径常量(`.gitignore`、CI 的 `working-directory` +
rust-cache key、`verify.py` 的 `KLOOP_WORKSPACE`、static-evidence 的 54 条 `location`),
教训 138。**顺带暴露一条既有欠账**:`verify.py --corpus-only` 的 `Plan 52 native … surface drift` 早就红了(与改名无关,本次 `.rs` 内容改动为 0)——
fixture 的期望停在 plan 52(`a42f1b8`),而 `max_rounds` 在 plan 108(`d1f4f31`)被移出 `run_agent` schema、`model` 在 plan 92(`2e70f22`)加入,`stop_program` 也不在 depth-0
名单里。**已由 plan 147 修完**(同一会话,用户改口「解决报红」)。

**~~plan 147 一道在第一个「不」上就停下的门~~ ✅**(2026-09-15):`verify.py --corpus-only`
从 **2026-08-19(plan 92,`2e70f22`)起就是红的**,而 `require` 一红就抛,所以它后面的
Plan 56/57/58 native、scripted provider、sensitive information **将近四周一次都没跑到过**。
修掉 Plan 52 那条,第二条立刻露出来:Plan 56 的 fixture 还期望 `.claude/worktrees/` +
`worktree-serial`,而那是 **2026-08-31 回退**(上方 plan 35 修正条)换成 `.kloop/worktrees/` +
`kloop-worktree-` 的。三处漂移全部是实现侧有据可查的主动决定,没有一条是 bug,`.rs` 一行没
动;改的只有 `verify.py` 里针对 kloop 自己那份 `surface:"kloop-native"` 报告的断言,
`fixtures/normalized/` 的 cc 字面值原样保留。现在 corpus 基线绿。教训 139、140。

**这批的统一纪律(2026-09-14 用户拍板:「不需要考虑兼容性,要保持代码干净」)**:

- **不留豁免名单。** 收敛一处判定时,不要配一张"这些暂时不管"的清单——那是把今天的
  欠账写成明天的制度。要么补齐,要么这个收敛不该做。
- **不留退路分支。** 不为"保持原样"而让两个平台/两条 rail 各留一半旧实现;统一之后
  两边都拿到统一后的行为(含测试钩子)。
- **旧路径直接删,不做双跑。** 查清一段代码没有需求,就删掉它,不要留着"以防万一"。
- **两条路之间选干净的那条,别问。** 只有会改变**运行时行为**或**用户可感知语义**的
  才值得停下来问;"哪种写法更好"自己定。
- 唯一不算兼容包袱、必须保住的是**可观测的对外契约**:provider 请求里工具数组的字节
  顺序(prompt cache)、磁盘 rollout 格式、原生协议 wire。这些不是"兼容性",是正确性。

## 一、已拍板的架构决定(P0,2026-07-09)

1. 编辑工具用 Edit(old_string/new_string)形态,不迁就 apply_patch(实测 gpt-5.4-mini 都能首试用对)。
2. 目标模型双轨:Claude(sonnet-5)为主、OpenAI-compat 为副。
3. 对 codex 上游只保持"可跟随性",不追求可合并。


> **Plan 105 已完成（2026-08-29；提交 SHA 以本条所在提交为准）**：dogfood 提问——用户问 `.kloop/sessions` 与 `~/.kloop/sessions` 是什么关系,查下来**两者毫无关系**:`main.rs` 把 `sessions_dir` 硬编码成相对路径 `.kloop/sessions`(相对**进程 cwd**,无 home 兜底),`~/.kloop/sessions` 只是"进程 cwd 恰好是 \$HOME"(Tauri app 以 cwd=\$HOME 起 `app-server`)的产物。用户由此拍板:**「我想要找全部的 session 历史,就没法找了」→「实现,不用考虑兼容性」**。散出去之后连事后归拢都做不到:CLI/TUI 的 rollout 首行是 `provider_route_initial`,**不记 cwd**(只有原生协议 `thread/start` 写 `runtime.cwd`),文件内部无项目归属。改法:新增 `crates/core/src/session_store.rs`,会话与 offload 迁进 plan 63 已有的项目分区 `~/.kloop/projects/v1/{project-id}/{sessions,offload}/` + 新 `project.json`(记 anchor 路径,让跨项目列表打真实目录而不是 hash)。**分区键用 ProjectId 而非 cc 的路径 slug**:它由 git common dir 派生,主仓与所有 linked worktree 天然归一个桶(路径 slug 做不到),且是现成的稳定标识,不必新发明路径转义/碰撞规则。`--list-sessions` 语义不变(当前项目),新增 `--list-sessions --all`(按 anchor 分组、组间按最新 mtime)。**CLI `--resume/--fork` 严格限本项目**(CLI 会话不记 cwd,跨项目 resume 会让 agent 在错误仓库里干活),id 属于别处时扫其他桶并报出那个路径;**server 反过来必须跨桶查**——`thread/start {cwd}` 可落在非 default_cwd 的桶,而 `thread/resume {threadId}` 不带 cwd,只查默认桶会找不到自己刚建的 thread(server 会话有 `runtime.cwd`,跨桶安全)。`--mock` 保持 hermetic:不解析 HOME、不探 git,`SessionStore::Hermetic` 变体留在 `<cwd>/.kloop` 且不分桶,免得 demo 往真实项目桶里写垃圾。**副作用(接受)**:`~/.kloop` 整体在 sandbox 的 deny-read/write 里,被 sandbox 的 bash 从此读不到转录与 offload(原 `<cwd>/.kloop` 只读但可读);进程内读者(`read_offloaded`/`read_file`/`bash_output`)与后台 shell 的继承 fd 不受影响。测试:`session_store` 7 条(同仓不同 cwd 同分区、layout、hermetic 不动、**0700 创建**、已存在目录不改权限、buckets 带 anchor、空 store)+ args 跨项目 resume 报错逐字断言;fmt/clippy `-D warnings`/`cargo test --workspace` 全绿,`--mock` 子进程 hermetic 测试(mock_hermetic / headless_contract / plain_pty / tui_pty)未改而通过。**不做**:迁移代码与双读旧路径(用户明确不要兼容),CLI 会话补 `runtime.cwd`(独立改动),`thread/list` 不加 `all` 参数(协议面不动)。
>
> **Plan 105 教训** 见下方教训 88(按 cwd 存的"每项目一份"状态是不可枚举的;复用别人的目录就继承了别人的创建约束)。
>
> **plan 35 修正（2026-08-29 → 2026-08-31，随 plan 105 会话提交）**:托管 worktree 从 cc 的命名空间搬回 kloop 自己的——目录 `.claude/worktrees` → `.kloop/worktrees`,分支 `worktree-<name>` → 扁平的 `kloop-worktree-<name>`。用户一句「这个不合理」点破:plan 35 的收敛点是「仓内**专用**目录」,codex 用 `.codex/`、cc 用 `.claude/`,两家都用自己的命名空间,kloop 照抄了 cc 的**字面**目录名和**逐字相同**的分支前缀——把自己的树写进另一个产品的目录、分支在 `git branch` 里和 cc 的分不出来(README 里还有一句「kloop scans only its own `.kloop/`, not cc's `.claude/`」自打嘴巴)。**目录名反复过一次**:第一版落 `.kloop-worktrees`(同级兄弟,理由是别往 fail-closed 分类器上打洞),用户拍板「我看重 `.kloop/` 整齐」后改回 `.kloop/worktrees` 并付豁免代价。**回源纠错**:第一版说「cc/codex 显然没有这层保护」是**错的**——cc 的 `DANGEROUS_DIRECTORIES` 含 `.claude` 且 `isDangerousFilePathToAutoEdit`(`filesystem.ts:447`)逐 segment 扫,与 kloop `path_is_sensitive` 同形,它是**硬编码了「`.claude` 紧跟 `worktrees` 就跳过」的特例**(跳过后继续扫,树内嵌套的 `.claude/` 照拦);codex 则是规则窄一档(`permissions.rs:1632` 只保护 `writable_root.join(".codex")` 顶层,不是任意 component),所以不需要特例。kloop 是 cc 那种形状,于是走 cc 那条路。**三处豁免缺一不可**:`path_is_sensitive`(component 扫)、`raw_mentions_sensitive_path`、`powershell_mentions_sensitive_path`——后两个是裸串层,**必需而非优化**:命中即**硬 deny 不可审批**(`permissions.rs:828`),而 `bash_reads_sensitive_path` 按 cwd(=工作树)归一化相对路径,不开洞的话树里每一次读都被拒。三处全部 fail-closed 守 `..`(裸串层要求命令不含 `..`;`path_is_sensitive` 见到任何 `ParentDir` 就整体作废豁免——这条是被自己的测试抓出来的,第一版只跳 segment,`..` 直接穿过去)。**sandbox 不需要豁免**(第一版这条判断也错):SBPL 生成的是**一个 `(allow file-write* …)` 的析取**,进树后 `for_workspace` 把工作树加成 writable root,它那一部分独立放行,仓库根那部分的 `require-not` 只约束自己;已加 `a_worktree_under_the_protected_state_dir_stays_writable` 钉死。**分支前缀也反复过一次**:先取 codex 的 slashed `kloop/worktree/<name>`,用户问「用 `/` 做分割好吗」后实测——ref 存成 `refs/heads/` 下的文件,slashed 前缀要求 `kloop` 是目录,于是**只要有一棵托管树活着,用户就建不了 `kloop` 分支**(反向同样拦),而这恰是 kloop 仓库里除 main 外最可能想要的名字;换来的只有 `git branch` 的分组显示。这正是 `encode_name` 早已为名字避开的同一个 D/F 冲突,cc 选扁平 `worktree-` 的注释写的也是这条;codex 用 slashed 能跑是因为没人会把分支叫 `codex`,那是运气不是设计。改扁平 `kloop-worktree-<name>`,冲突面归零。**最后:这整条是回退而非新决定**——plan 35 原本用的就是 `.kloop/worktrees` + `kloop/worktree/*`,是 Plan 56 追 cc 2.1.220 exact parity 时把两者一并换成 cc 的字面值(`56-worktree-parity.md:47`)。教训:对齐参考实现,该抄的是**行为契约**(enter/exit schema、custody 与删除权、清理判定),**命名空间**抄过去就成了把自己的状态写进别人家的目录。

> **Plan 104 已完成（2026-08-28；提交 SHA 以本条所在提交为准）**：dogfood 报告——用户拿 kloop 的审批截图对着 CC 的选择界面说「kloop 的让用户选择界面体验太差」,拍板「都改,只要与用户交互的,都要改体验」。原状:审批/提问/provider/rewind 四个捕获键盘的界面全是**屏幕正中的带框浮窗 + `Clear` 抠掉底下内容**,审批还只有单键 `y/a/p/n`、没有光标,`describe()` 把 `[sub-agent][hazard][no sandbox] bash: cmd` 拼成一行扁平字符串。改法:新增 `crates/tui/src/choice.rs` 一个渲染模型(`Panel{header, subject, body, prompt, items, cursor, hint, editor}`)+ 一个纯函数 `panel_lines`,四个界面都只构造它;面板从 overlay 变成**贴着 composer 上方的 live chrome**,进 `live_chrome_layout.reserved_rows()` 的同一份高度预算(否则 plan 99/103 那套 scrollback 提交会把它冻进历史);键盘全线统一为 `↑↓`/`jk` 移动、`1`–`9` 直选、`Enter` 取光标项、`Esc` 恒等于末项(deny/cancel)、`PgUp/PgDn` 滚 body,审批的 `y/a/p/n` 保留;`ConfirmRequest` 加 `title`/`detail`/`notice` 三个可选结构化字段(扁平 `description` 原样保留给 server wire 和 `--plain`),审批面板因此能分层成「▌ Bash command / rm -rf build / 黄色 notice / 编号答案」;question 补上 CC 的两个兜底项(Type something else / Chat about this instead),补全菜单的选中行也从整行 REVERSED 改成同款 `> ` + brand。**实现时被实测推翻两次**(都写在 plan 104):被批准的命令必须与 diff 分层(否则窄终端上整条消失,只剩「Do you want to proceed? / 1. Yes」)、长列表要先给 header+subject 扣两行(否则 12 项 picker 把标题全吃掉)。**如实边界**:自动化只锁布局与键位(TestBackend 整帧断言 + `choice.rs` 9 条纯函数单测),真实终端里的观感仍须人工 dogfood 复验。
>
> **Plan 104 教训** 见下方教训 86(浮窗改内联不是审美问题:`Clear` 掉的正是做决定要用的上下文;而改完之后面板就是布局的一部分,必须进同一份高度预算)。
>
> **Plan 103 已完成（2026-08-28；提交 SHA 以本条所在提交为准）**：dogfood 暴露的渲染 bug——「TUI 时不时变黑闪屏,大量更新内容时也闪」。用临时 PTY 探针(每读完一个 chunk 判一次"整屏是否全空" + 给每个 `ESC[6n` 打时间戳)坐实:三回合里整屏全黑 2 次、共 541 ms、最长 335 ms,且空屏起点与一次 CPR 相差 **8 µs**。根因三段:(a) 关掉 `scrolling-regions`(plan 99)后 `insert_before` 末尾自带 `Terminal::clear()`,ratatui-crossterm 的 `clear_region` 用 `execute!` 写、**自带 flush**,满屏视口当场变黑,而重画要等下一次 draw 才发出;(b) kloop 在 `insert_scrollback_blocks` 末尾**又清了一次**(冗余),而 `Terminal::clear()` 第一步是 `get_cursor_position()` → `ESC[6n` 要抢 crossterm 内部 reader 锁,输入线程正握着它做 `poll(200ms)` → 这次 CPR 在**已经全黑之后**空等一个 poll 周期;(c) 每帧被 `execute!` 拆成十几次 write,内容多时终端显示画到一半的帧。三条修法:删冗余 clear;`PinnedBackend` 记 `set_cursor_position` 的位置,`insert_scrollback_blocks` 进出开合提交窗口,窗口内 `get_cursor_position` 走缓存不发 CPR(窗口外 init/resize 仍走真 CPR,所以窗口开在提交函数内部而非 `draw_frame` 的 pin 窗口——后者含 `autoresize()`);新 `FrameWriter` 夹在 `CrosstermBackend` 与 stdout 之间,中途 flush 只缓冲,`commit_frame`(每次 `terminal.draw` 后)放行一次真写并用同步输出(DEC 2026)包住整帧。修复后同探针:CPR 0 次、空屏 0 次、三回合墙钟 ~700 ms → ~125 ms。不重开 scrolling-regions、不动提交/溢出判定、不加依赖、不动 core/wire。测试:`frame_writer` 单测 + scrollback 断"提交 = 1 次 clear + 0 次光标查询" + tui_pty 断"回合中无 `ESC[6n`、clear 与重画同处一对同步输出之内"。**如实边界**:"iTerm2 肉眼不再闪"须人工 dogfood 复验,自动化只锁机制;探针已删除(复现步骤写在 plan 103)。
>
> **Plan 103 教训** 见下方教训 85(终端 UI 的"闪"要按 write/flush 边界诊断——同步阻塞调用夹在"已清屏、未重画"之间是最贵的一种;库替你 flush 的地方就是你帧边界的裂缝)。
>
> **Plan 101 已完成（2026-08-27；提交 SHA 以本条所在提交为准）**：dogfood 暴露的渲染 bug——用户截图 kloop 中文"每字后多一个空格,有的没有"。定位:整屏是滚回的 native scrollback,CJK 读 `关 键 逻 辑`;实时视口那一小截(走 `Terminal::draw`)是紧的 `关键逻辑` → "有的没有"。根因(记录型 backend 抓 `Backend::draw` 收到的 cell 流坐实 + 读 ratatui-core 0.1.2 `terminal/inline.rs`):`Terminal::draw` 的 diff 按符号宽度跳过宽字符续格(只发 `0:你 2:好 4:A`),但 kloop 关了 scrolling-regions,`insert_before` 走 `draw_lines` 把临时 buffer **每个 cell 原样 blit**(不 diff、不跳),续格 `" "` 也发给终端;crossterm 按宽度 1 记游标 → 每个双宽字后恰好空出一列。修法:唯一改动 `PinnedBackend::draw`(所有 draw 的必经 backend),用 `to_skip`/`next_x` 复刻 ratatui diff 的宽字符 skip,过滤续格;对实时路径是 no-op(续格本不在流里、非连续不误删)。不重开 scrolling-regions(plan 99 决策)、不升级/patch ratatui、不加依赖、不动提交/溢出判定、不动 core/wire。新测试:`RecordingBackend` + `scrollback_commit_drops_wide_char_continuation_cells`,走生产 `PinnedBackend<RecordingBackend>` + `insert_scrollback_blocks`,断 `关键Ab` 提交后发给终端是 `[(0,关),(2,键),(4,A),(5,b),(6,space),(7,space)]`(续格 x=1/3 被丢、宽字符间隔 2、行尾是真 padding)。`cargo fmt`/clippy 净;`cargo test -p kloop-tui` 178 全绿;README inline/scrollback 段同步。**如实边界**:"scrollback 不再多空格、实时视口不受影响"须人工 iTerm2 dogfood 复验,自动化只锁发给终端的 cell 流已无续格空格。secrets/endpoints 未落任何文件。
>
> **Plan 101 教训** 见下方教训 83(关掉一个上游"更全"路径的 feature 时,可能连带丢掉那条路径独有的正确性副产物——这里 scrolling-regions 关掉后,连宽字符续格 skip 也一起没了,得在自己控制的边界补回)。
>
> **Plan 100 已完成（2026-08-27；提交 SHA 以本条所在提交为准）**：dogfood 暴露的性能 bug——`kloop -c` resume 长会话时历史"一格格滚很久"。根因(读 ratatui-core 0.1.2 源码坐实):满屏高 inline viewport 的 `insert_before` 每次固定一次满屏 scroll+`clear_region`+flush(与块高无关),而 `insert_scrollback_blocks` 对**每个 cell** 各调一次 → 首帧 O(cell) 次满屏重绘。修法:新增纯函数 `coalesce_scrollback_batches(blocks, max_rows)` 把逐 cell blocks 合并成"行数 ≤ `SCROLLBACK_BATCH_ROWS`(512)"的少数批次(单 cell 永不跨批切、超 cap 自成一批,`insert_before` 内部本就按屏高分块),`insert_scrollback_blocks` 改按批提交 → O(批),典型会话一两批搞定,清屏从上百次降到个位数。不动提交/溢出判定(`commit_count` 一屏守卫、reserve)、不动 scrolling-regions 决策(仍关,plan 99)、不动 core/wire/依赖。新测试:3 个纯函数单测(合并/不切 cell/丢空块)+ 计数 backend 集成测试(`ClearCountingBackend`,满屏 `Inline(10)` + 300 短 cell,断 `clear_region` 次数 `< cells/10` 且 `<= 3`,锁死 O(cell)→O(批))。`cargo fmt --check`/`clippy --workspace --all-targets -D warnings` 净;`cargo test --workspace`(单线程,慢但零 failed)全绿;README overflow 段同步。**如实边界**:iTerm2"秒开"观感须人工 dogfood 复验,自动化只锁清屏/`insert_before` 次数 O(cell)→O(批);`tui_pty` 各测试驱动真实二进制、8s `wait_for` 窗口,整仓高负载并发下偶发超时(非断言失败,单独跑该 binary 单线程稳定 9/9)。secrets/endpoints 未落任何文件。
>
> **Plan 100 教训** 见下方教训 82(被循环调用的原语:单次成本与 payload 无关时,per-item = 伪线性坑,合并成批降 O;验收锁"调用次数不随 item 线性",不锁"看起来变快";性能诊断先坐实用户描述的真实症状)。

> **Plan 99 已完成（2026-08-26；提交 SHA 以本条所在提交为准）**：dogfood kloop 自身 TUI 撞到的两个渲染 bug。**Bug #1(iTerm2 转录涂抹串行)**:tui crate 关掉 `ratatui` 的 `scrolling-regions` feature——全屏高 inline `insert_before` 原走逐行 DECSTBM `scroll_region_up(0..1,1)`,iTerm2 把它在 native scrollback 里涂抹串行(冻进回滚缓冲,repaint 修不回);关掉后走 ratatui 默认 `append_lines`(底行 LF 滚动,每个终端稳妥)。连带删 `PinnedBackend` 与 mock `StagedSizeBackend` 的 `scroll_region_up/down` 转发/记录(`append_lines` 转发保留——真实滚动靠它,但它在 init/每次 resize 都被 `compute_inline_size` 调,非提交独占,不能当"提交"代理);两个受影响测试改断 `app.cells.len()`(真实提交观测量)而非 "scroll" 事件;`insert_scrollback_blocks` 注释改述。**Bug #2(`kloop -c` resume 顶部消息与底部 composer 间大片空白)**:`commit_count` 溢出提交循环加"留活尾巴 ≥ 一屏(active_h)"守卫——高尾 assistant 消息 + 尾行 note 的 resume 场景不再把高消息也冻进 scrollback 只剩一行活着。tui 173、tui_pty 9(PTY 测试改名 `two_turn_overflow_commits_without_scroll_regions_then_repaints`,断 scroll-region 字节缺席 + clear→tail 顺序)、新回归 `commit_keeps_a_tall_final_message_live_instead_of_a_blank_pad` 全绿;`cargo fmt --check`/`clippy --workspace --all-targets -D warnings`/`cargo test --workspace` 0 失败;README overflow-commit 段同步。**如实边界**:Bug #1 的 iTerm2 涂抹属终端特有渲染,单测/PTY 只能断"机制已换成 append_lines、scroll-region 字节不再出现",串行消失须人工 iTerm2 dogfood 复验;Bug #2 已完整单测。secrets/endpoints 未落任何文件。
>
> **Plan 99 教训**:**(a) 参考实现选一个"能力更强"的开关(scrolling-regions),不等于它在你的用法下更好——要按你的实际形态量它的行为**。ratatui 的 `scrolling-regions` feature 对**部分高度**的 inline scroll 确实更精确(只滚一个子区域),但 kloop 的 inline viewport 是**全屏高**,此时该路径退化成逐行 DECSTBM `scroll_region_up(0..1,1)`,而这正是 iTerm2 涂抹的形态;默认的 `append_lines`(底行 LF)在全屏高场景反而更稳。判据:开一个"更高级"的 feature 前,看它在你**最常见的实际参数**(这里=全屏高)下走哪条码路,别只看它宣传的能力上界。这是教训 12/17 的近亲(成本/复杂度要拆到底座、按实际用法量),落在"feature flag 的行为"这一层。**(b) 删掉一个事件代理时,先确认它是不是被非目标路径也触发**:原想把"提交发生了"记成 mock 的 `append_lines` 事件,但 `compute_inline_size` 在 init 和每次 autoresize/resize 都调 `append_lines`(不是提交独占),拿它当提交代理会误报;正解是断言真实可观测量 `app.cells.len()`(提交=尾巴变短、未提交=12 条全在),不依赖易被别的路径触发的中间事件。判据:测试要断的"某操作发生了",优先找该操作**独有**的可观测状态量,别用一个会被多条路径共享触发的中间信号当代理。**(c) 溢出/提交类循环的不变式,除了"提交后不超上界",还得有"提交后留下的活区不低于下界"**——Bug #2 正是只保上界、漏了下界:留活尾巴 < 一屏时 composer 上方就是整屏空白。凡"把一部分冻结、留一部分活"的裁剪,上界(冻够)和下界(留够)是一对必须同时成立的不变式。

> **Plan 84 已完成（2026-08-13）**：从已退休的 `claw-code@b71afddae100ced324457337925a694686b8fef2` 只提炼局部契约，不复制其 runtime。新增真实 CLI `--mock --headless` 文本 stdout/stderr 分流、`--mock --headless --json` NDJSON 和坏配置下 `--help`/`--list-sessions` fast-path subprocess 回归；OpenAI Chat 的 `tool_calls: null` 按缺失字段处理并保留非数组 protocol fail-closed；Anthropic wiremock 请求契约补充 method/path/header 捕获；compaction 测试锁定 oversized 多工具 pair 和 replacement 后的完整 `ToolUse → ToolResult` suffix。未新增 local placeholder auth、MCP failure phase、doctor 或第二套 registry。`refs/claw-code` 删除前核验为 `b71afddae100ced324457337925a694686b8fef2`、`main...origin/main` ahead/behind `0/0`、工作树干净；随后只执行精确路径删除，删除后路径不存在，tracked 路径数为 0，`refs/codewhale` 与 Claude Code fixture 仍在。Plan 84 提交 SHA 以本条所在提交为准。

> **Plan 85 已完成（2026-08-14）**：rollout 新增单次只读 `inspect_session` 与显式 `recover` seam。snapshot/list/read/spawn seed 只在内存中做 pairing normalization，不截断、不追加 repaired marker；resume/fork recovery 才截断 torn/invalid UTF-8 tail，并在 canonicalization 发生时追加可重放、可审计且幂等的 `repaired` marker。marker 保留 runtime、terminal、provider usage ledger、lineage 与 rollout sequence 边界，并重映射 `SnapshotTerminal.after_message`。server thread start 改为 create-new 原子 claim，resume/fork 使用结构化 recovery seed，客户端 thread id 拒绝 traversal、绝对路径、分隔符、控制字符和 symlink leaf；fork/start 失败清理本次新建文件。Plan 77 native event generation/sequence、Plan 81 provider usage ledger、public wire/events 与 provider adapters 未改。新增 core/server 负向回归覆盖 read-only bytes、marker 幂等、terminal boundary、invalid UTF-8、sequence exhaustion、path traversal 与 server lifecycle。Focused rollout 40 tests、history 16 tests、server 32 tests、headless contract 3 tests 全绿；fmt、workspace clippy `-D warnings`、workspace tests（2 项真实 provider credential tests ignored）、text/JSON/plain mock smoke 与 diff check 全绿；未执行真实 provider、Linux sandbox/CI、Windows、物理终端和 Desktop E2E。
>
> **Plan 86 已完成（2026-08-14；commit SHA 以本条所在提交为准）**：compaction 的 predictive、reactive、manual 三入口统一经 core 内部 `compact_once`，新增纯 plan、ToolUse/ToolResult pair-safe boundary、existing-summary replacement、canonical 单层 `SUMMARY_PREFIX` 和 `Applied`/`NoOp` outcome。已有 summary 后无新可折叠内容时在 provider 前 NoOp；失败、取消和无效摘要不改 history、ledger 或 rollout；accepted usage 仍先于 compacted marker，实际 active/fallback model 透传，stable summary request 不带 tools/injected/session/pressure metadata。补齐 compact、agent lifecycle、manual 文案与 duplicate/no-provider 回归；README 与 Plan 86 已同步。Plan 81 的 append-only ledger 与 resettable context anchor、Plan 85 的 recovery/compaction marker ownership 保持分离。已执行 Plan 86 focused filters：compact 30、agent 138、history 18；core 675 tests、workspace clippy `-D warnings`、workspace tests、text/JSON/plain mock smoke 与 diff check 全绿。后续真实 provider 验收使用 `.kloop/env.local` 配置的 `anthropic` rail、实际模型 `claude-sonnet-4-6`：两个 ignored 合约 `real_agent_program_workflow_contract`（64.15s）和 `real_local_agent_mailbox_contract`（49.24s）均通过；真实 `--plain` manual `/compact` 首次 Applied、第二次 provider 前 NoOp，rollout 仅一条 compaction usage（input 161/output 362）且先于唯一 compacted marker，canonical prefix 只有一层；`KLOOP_CONTEXT_WINDOW=23193` 的真实 predictive 场景在第二 turn sampling 前压缩一次（input 161/output 12）并继续成功采样。凭据未打印或提交。未执行真实 reactive overflow、server-side/provider-specific compaction、Linux sandbox/CI、Windows、物理终端和 Desktop E2E。
>
> **Plan 86 教训**：NoOp 必须在统一 seam 的纯 planning 阶段裁决，不能用 `History::replace_all` 伪造幂等（它总是追加 compacted marker）；summary provider 输出必须先 canonicalize，再与当前 effective replacement 比较，且 mutation 顺序只能是 usage→compacted。context pressure、usage anchor 和 durable ledger 不共用 reset/total 语义。
>
> **Plan 87 已完成（2026-08-14）**：deferred tool unlock 从裸 `name→generation` 收紧为 session-memory capability receipt。receipt 同时绑定 immutable source owner slot/qualified name/generation、`WorkspaceId`/effective cwd、session worktree transition epoch、permission project/mode/workspace-session epochs、agent identity/depth 与 custom tool allowlist；source refresh、same-name owner 变化、workspace/worktree 切换、policy refresh/invalidation、permission cache/mode 变化及 child authority 边界全部 fail closed，必须重新 discovery；project snapshot+epoch、mode+epoch 与 worktree current+epoch 都在各自状态锁内原子发布。ToolSearch 的 definition、qualified identity 与 binding 来自同一 source snapshot，且作为 ordering barrier 让同 response 的 search→call 按请求顺序确定执行；dispatch 在 source binding 两侧复核动态 defer 分类、在 hooks 前冻结并复核 receipt，真正 `call_at_generation` wire call 再做 generation gate；`run_program` callable manifest 与同一次 provider request 冻结 source owner/generation/readonly 并传给前后台 CoreBridge，sampling 后 refresh、同名 owner hop 或新工具出现均 fail closed，`from_program` 只豁免 deferred discovery。普通 Config clone 共享同 authority receipt，same-session compaction 保留当前 receipt，sub-agent 与 resume/fork 的新 Config 从空 receipt 开始，TUI 原地 rewind 与 `/clear` 显式清空，isolated worktree 不继承；provider tool array 与 deferred notice 不因 unlock churn 改变。新增 Program manifest owner/generation、generation threshold、refresh/defer-classification race、same-response search ordering、same-name collision、bad input、program/direct/call_tool、permission/policy atomic epoch、receipt mutation-negative、worktree、fork/clear、child/allowlist 与 provider-stability 回归；core 690 tests、workspace Clippy、workspace tests（2 项真实 provider credential tests ignored）与 text/JSON/plain mock smoke 通过。后续真实 provider 验收使用 `.kloop/env.local`：Anthropic `claude-sonnet-4-6` 的 primitive/mailbox 合约分别 57.78s/58.12s，OpenAI Chat `gpt-5.5` 分别 66.04s/53.53s，四项均通过；OpenAI 首跑暴露 fenced background Program source 多保留一个 LF，real acceptance 已与 foreground 对齐为尾部 CR/LF prompt 等价，同时继续锁定 persisted artifact 与实际 tool input 逐字节相等。凭据未打印或提交。未执行 Linux sandbox/CI、Windows、物理终端与 Desktop E2E。提交 SHA 以本条所在提交为准。
>
> **Plan 87 教训**：discovery 不是 permission grant，source generation 也不是完整 capability。receipt 必须同时绑定 source owner、workspace transition、live permission epoch 与 child authority，并在 hook 前后和 wire generation seam 分层复核；同一调用已经通过的 permission 变化可让本次 frozen operation 完成，但必须让后续复用重新 discovery。worktree 的 `WorkspaceId` 还不足以防 return-to-base ABA，必须另有单调 transition epoch。Program 的 discovery 豁免也必须绑定实际生成该次 provider API 的 callable manifest；若执行时按当前 catalog 重建 name allowlist，sampling→dispatch 间仍可 owner-hop 或吃到新 schema。真实模型对 fenced source 可能保留末尾换行：验收应把“是否改变请求代码”与“artifact 是否逐字节保存实际 tool input”分开断言，不能拿常量字节直接替代后者。
>
> **Plan 88 已完成（2026-08-15）**：新增 core-private `ExecutionProvenanceReceipt` v1，在 admission 前冻结 Agent/Program/Workflow/Shell 的 typed transient/durable identity、flat execution parent、Agent-only local mailbox route、admission authority、rollout refs、workspace/worktree disposition 与 terminal/delivery owner；session/thread 同源但用不同 domain 的 opaque ref，非法 kind/mailbox/durable/origin/terminal 组合 fail closed，单 receipt 硬限 2 KiB。`ToolCtx.enclosing_execution` 传播真实 container/Agent parent，隔离 child 在 mint 前冻结最终 workspace，而 Program/Workflow/Shell 不伪造 local mailbox peer。`BackgroundExecutions` 与 `BackgroundShells` 继续分离，各自用 Entry + typed registration handle 绑定同一 receipt，attach/finish/stop 走 identity fence 与既有单 terminal 仲裁。每次 Program/Workflow attempt 在持有 run lease 后分配 fresh transient ID，并从有效 sidecar 跳过已用 sequence；background attempt 只在 registry admission 成功后记录，拒绝 launch 不制造审计历史；private `provenance.json` v1 仅 append-preserve 最多 32 份 receipt（单份 2 KiB、整文件 128 KiB），坏/未知/超限/不匹配历史不覆盖且不阻断执行。journal 现行写 v3，仅 v3 replay，v1/v2/future safe miss且无迁移/双写；receipt missing/malformed/oversized、非 Agent 或 parent durable run 不匹配只让 audit evidence unavailable，完整 result 仍可 hit且坏 evidence 不重写、不伪装 fresh admission。receipt 不进入 provider prompt/history、rollout schema、Event/Inbox/public server wire、CLI/TUI/headless、Plan 87 capability receipt、Task ownership或 usage/billing。core 706 tests、workspace all-target/all-feature tests、Clippy `-D warnings`、fmt、mock interactive/headless text/NDJSON 与 diff check 全绿；真实 Anthropic `claude-sonnet-4-6` 的 `real_agent_program_workflow_contract` 54.81s 通过，凭据/endpoint/raw response/transcript 未打印或提交。未执行 Linux sandbox/CI、Windows、物理终端与 Desktop E2E；完整验证见 Plan 88；提交 SHA 以本条所在提交为准。
>
> **Plan 88 教训**：provenance 是 admission 与 terminal ownership 的内部事实，不是 permission/provider receipt、execution checkpoint 或万能 ID。session/thread、local mailbox、transient execution、durable run、rollout、workspace/worktree 与 root Task 必须分型保存且不可互相 parse/替代；持久化 evidence unavailable 时宁可明确缺失，也不能从显示文本、路径或 ID 后缀重建 live route。
>
> **Plan 89 已完成（2026-08-17；提交 SHA 以本条所在提交为准）**：provider terminal 从 sampling 到 core 不再降级成 String。`TurnError` 分开 core failure、typed `AssistantOutcome` 和 typed `ProviderFailure`；Refused/Filtered/Incomplete/两类 OutputLimit、transport/protocol/timeout/HTTP/response cap、semantic partial 与 cancellation 保持原始区分，stable error text 只在 CLI/TUI/native protocol 1.0 边缘生成。每个 provider-produced assistant message 持久化 private provenance（无凭据 endpoint identity + API family + exact final wire model）；Anthropic Messages/Responses 仅 exact match 回放完整 reasoning，legacy/mismatch 在 I/O 前 fail closed且不可 fallback，Chat 继续 intentional strip。partial/cancel、bounded continuation、compaction kept tail、resume/fork 都保留 provenance 和 Message ordering；turn_terminal additive 保存 typed error，旧 status/error 与 public wire 不变。`thread/read`、initial/refreshed event snapshot 移除 provenance、signature/encrypted/redacted opaque bytes，只保留 live UI 已显示的 reasoning summary text。Plan 81 validated-terminal `Some(Usage)` ledger、actual fallback model、usage→message/compacted 顺序与 context anchor 语义未改；无 provider、dependency、public schema 或 child billing 新增。protocol 15、provider 33+18+14+17、core 712、server 25+33 及 workspace all-target/all-feature tests 全绿；fmt、Clippy `-D warnings`、三种 mock smoke 与 diff check 通过。真实 Responses effort=high 的两组 fresh→resume headless 均通过；真实 transcript opaque 统计读取被 permission guard 拒绝且未绕过，opaque exact 证据仍以 wiremock/rollout 回归为准。真实 Anthropic 初次验收两次在首个 tool-count 断言失败，direct Sonnet 4.6 smoke 随后明确连续三次 429；配额恢复后重测，direct smoke 返回 `OK.`，`real_agent_program_workflow_contract` 311.52s 通过。CodeWhale 源码 symbol 已逐项核实，但 isolated-worktree guard 阻止本地 nested-repo `git show`，feature commit 归因只作公开 API/raw 辅助证据，不冒充本地 patch 复核。
>
> **Plan 89 教训**：provider outcome、provider failure、semantic-output watermark 与 cancellation 是不同 terminal owner，错误文本只能是边缘投影，不能成为 core 恢复分类的输入。opaque reasoning continuity 必须随产生它的完整 assistant message 持久化 provider/API/final-model provenance；usage record、session 当前模型或 model-name heuristic 都不能代替来源证明。跨 rail/model 不兼容时应在网络前 fail closed，不能先剥离 opaque/readable reasoning 再生成第二份答案；唯一例外是明确设计为无 reasoning replay 的 Chat projection。private replay metadata 既不能进入 public snapshot，也不能计入 provider context estimate。
>
> **Plan 90 已完成（2026-08-17；提交 SHA 以本条所在提交为准）**：MCP CLI adapter 新增 per-configured-server、source-owned 的 typed readiness receipt，绑定 origin/executable 级 secret-free endpoint digest、auth availability、capability summary、catalog generation、monotonic readiness revision、planned/starting/ready/stale/degraded/failed/closed lifecycle、refresh/last-health 与 bounded failure class。启动失败 server 保留空 catalog route claim；qualified tool、ToolSearch exact select/qualified query 与 resource list/read/directory 现在返回 unavailable 而非 unknown/missing，聚合 resource 在全 failed 时也于 hook/approval 前拒绝。Plan 87 binding 冻结 definition generation + readiness revision；Program manifest 另以 source-wide before/after version 阻断 availability ABA；dispatch 在 hook/permission 前、pre-hook 后和 adapter wire gate 复核，receipt 不成为 permission grant。stdio health snapshot 原子统一 EOF/read/oversize/write/timeout/pending drain，request future Drop 撤 pending且 close-before-insert 二次复核；monitor 首轮处理已发生 Closed并立即 kill/reap child。process-level lifecycle owner显式取消 monitor/refresh task、shutdown transport，四类 frontend 正常退出都 await shutdown。refresh 先 stale、有界重试，失败保留旧 catalog 但 degraded/隐藏，恢复 generation+1并要求 rediscovery。HTTP 仍 startup-fixed；404 session recovery 不透明重放 operation，以 session gate + required/allowed revalidation barrier只让 tools/list先行，独立 session/auth revision 防 watch 合并，startup list 404同样恢复，initialized失败保持封锁；OAuth/static bearer 401分别更新 typed auth。native `mcpServerStatus/list` 继续是 protocol 1.0 immutable startup snapshot，无 public双栈/事件面、新 registry或依赖。fmt、workspace all-target/all-feature Clippy `-D warnings`、workspace tests（CLI 118、core 718、MCP 31+14、server 33+18 等；2项真实provider tests ignored）和7-round mock smoke全绿；未执行真实第三方MCP/OAuth、Linux/Windows native或Desktop E2E。

>
> **Plan 90 教训**：catalog continuity 与 live readiness 是两条独立版本轴；last-known-good schema 可以为恢复保留，却不能继续充当 Ready。等待 notification 的 detached task 若又经 source→client 强持 notification sender，会把 Drop/Closed 变成不可达的自保活环；长期 transport 必须由外层 supervisor 持 cancel/task/client ownership，并用独立 health signal把 EOF 与 pending failure送出。configured-but-failed 的准确错误也不要求全局 registry：让原 source 保留 bounded prefix claim，即可在 exact route 上区分 unavailable 与 missing；generic keyword discovery仍不能凭空发明未知 schema。HTTP wire session重建只证明 transport恢复，不证明 capability/catalog连续，必须另做 catalog revalidation。
>
> **Plan 91 先行验收（2026-08-17；Plan 92 本机收口已于 2026-10-21 补齐）**：Plan 87–90 的 owner-by-owner deterministic matrix 已实施；补齐 same-session compaction 保留 exact unlock receipt，以及普通 direct call 在 final wire gate 的 readiness revision race，并把 background winner callback 锁定到 canonical typed receipt。其余 cell 复用既有 owner-local typed/bytes/lineage/terminal/secret-negative witness；完整矩阵、测试名、数量与实际命令见 `91-agent-boundary-acceptance.md`。当时的 `pending(plan92)` 已由本文件顶部的当前验收记录替代，Plan 91/92 均标 ✅；2026-08-17 这批未执行真实 provider、第三方 MCP/OAuth、Linux/Windows/Desktop/物理 terminal。
>
> **Plan 91 先行验收教训**：acceptance 应先按事实 owner 建矩阵，只给跨生命周期真实缺口新增 witness。session-memory receipt 在 compaction 内应整对象保留，resume/fork则由 fresh Config边界保证不持久化；不能为了测试把 receipt 塞进 rollout。测试 filter必须先以 `--list` 证明命中，再用完整 test path `--exact`，否则 `0 passed` 的成功退出码是假绿。
>
> **Plan 95 教训**：厂商带外遥测(如 `codex.rate_limits`)与官方语义流水线是两层事实——它不进 `created→output_item.*→completed`,只捎带限流配额,解析层必须把它和真正的协议事件分开。放行要用**窄口**:只认已识别的 `codex.` 前缀当带外 no-op,其余未知事件仍 fail-closed,不能退化成"忽略所有未知事件"。带外豁免必须在**两处拒绝点一致**落地——terminal 后守卫与 match 兜底都要豁免,否则同一事件在流中被放行、在 terminal 后仍打断整轮;为此把 SSE 解析上移到 terminal 守卫之前(`[DONE]` 检查只看 `frame.data`,仍留原位)。跨 rail 已有正确先例时直接照抄:anthropic 的 `ping`(terminal 守卫 `event != "ping"` + `"ping" => {}` no-op)就是模板,Responses 只补齐这一层,不动 anthropic。
>
> **Plan 96 教训**：严格解析器对"结构化字段"应比**语义值**、只对"逐字文本"才比**字节**。Responses 函数参数是结构化 JSON:真实代理(gpt-5.6 经 网关)会把增量 `delta` 发成 compact(`{"limit":3,...}`),却把 `function_call_arguments.done` 与 `output_item.done` 的 `arguments` 发成 pretty(`{"limit": 3, ...}`),两者解析成同一对象、仅空白不同,字节级相等断言据此间歇 fail-close(~4 真实轮命中 2)。窄口修法:两处参数比对改用 `arguments_agree`(解析成 `Value` 比相等;任一侧非合法 JSON 时回退字节相等,保证空参 `""=""` 通过、一侧空一侧非空/值真不同仍 fail-closed)。**不放宽** `output_text.done`/`reasoning_summary_text.done` 的逐字节校验——那些应逐字回传,无 pretty/compact 歧义。对照 codex-rs:它根本不做 delta 交叉校验,直接取 `output_item.done` 的完整 item 为权威(`sse/responses.rs`),delta 只用于流式显示;kloop 保留交叉校验但把"字节一致"降为"语义一致",既保 fail-closed 又容忍代理线格式。这与 Plan 95 同类——严格解析器的"逐字节一致"假设被真实代理线格式违反,根因不同(空白 vs 带外事件),都以"识别真实契约、窄口放宽"收口。
>
> **Plan 83 已完成（2026-08-13）**：TUI bracketed paste ingress 统一将 CRLF 与孤立 CR 规范化为 LF，再交给 Composer 或 question editor；不 trim，不删除前后空格和尾随换行。这样复制 `abc`/`def` 两行时，CR 不再作为终端控制字符覆盖前一行，Composer、paste atom、history、steering 与 provider payload 都共享 canonical LF 文本。普通未包裹 raw CR burst 仍按 Enter/提交语义处理，Plan 38 的 PasteBurst 范围不变。
>
> App unit 覆盖 LF/CRLF/CR、空格/尾随 LF 和 submit payload；question notes 粘贴覆盖 canonical LF；Unix PTY 真实发送 bracketed `abc\\r\\ndef` 后提交，mock provider 收到 `abc\\ndef`。本次未执行物理终端手工场景；提交 SHA 以本条所在提交为准。

> **Plan 82 已完成（2026-08-13）**：`82-tui-shift-enter-multiline.md` 没有重写既有 Composer，而是补齐真实 terminal→Crossterm→App 闭环。Unix TUI 在 raw mode 与 bracketed paste 建立后、inline CPR/input poll thread 之前 best-effort Push `DISAMBIGUATE_ESCAPE_CODES`；只在写成功后记录自己拥有的一层，normal/setup-error/panic restore 由 session-owned guard 幂等 Pop，再恢复 paste/cursor/raw mode。没有启用 event-types/alternate/all-keys，也没有调用可能读 stdin 并等待约 2 秒的 capability query。App 的 newline predicate 现在低于 modal interaction/rewind、高于 completion accept，故 popup 打开时 Shift/Alt+Enter 或 Ctrl+J 仍插入换行，裸 Tab/Enter 仍补全。
>
> App 回归直接锁定三个换行编码不提交、随后裸 Enter 提交完整多行文本；Unix PTY 启动真实 binary，锁定 CSI `>1u`/`<1u` 生命周期，并用 `ESC[13;2u` 证明 Crossterm+App+Composer 最终向 provider 保留 `first\nsecond`。旧 terminal、未透传 CSI-u 的 tmux/SSH 链仍可能把 Shift+Enter 降成普通 Enter，Ctrl+J 保持可靠后备；PTY 证据不外推为所有物理 terminal 或 Windows ConPTY 已实测。提交 SHA 以本条所在提交为准。

> **Plan 82 教训**：修饰 Enter 的产品契约不能只看 App 已有分支，还要确认终端是否会产生可区分的 wire。对于可安全忽略的 progressive mode，直接 best-effort Push 比同步 capability probe 更适合已有 CPR/poll reader 架构；mode ownership 必须按“成功 Push 才 Pop”记录，并让全部 cleanup 路径共用幂等状态。按键优先级同样是契约的一部分：modal overlay 可压住 Composer，但 completion accept 不能吞掉 Composer newline。

> **Plan 81 已完成（2026-08-12）**：`81-durable-provider-usage-ledger.md` 新增由 `History` 唯一持有的逐响应 provider usage ledger。普通 sampling 只在 `validate_assistant_result` 后记录 terminal `Some(Usage)`，保留 EndTurn/ToolUse/OutputLimit/Refused/Filtered/Incomplete，并写实际 primary/fallback model；取消、overflow、transport/protocol/partial failure、无 usage 与 invalid result 不猜账。accepted non-empty EndTurn compaction 在同一 `run_compaction` seam 记录 `compaction` usage。`provider_usage` line 先于 assistant/compacted line写入 append-only rollout；单次 parse 同时恢复 messages/runtime/terminals/ledger，完整 usage 后 torn next line仍保留，torn usage 自身随共同 intact-tail 边界截断。
>
> Resume 安装完整 ledger；fork 物理复制 cut 前 raw usage 作为 branch baseline，cut 后不继承；compaction 和 `/clear` 只重写 provider history/context anchor，不清当前 transcript ledger；parent 不汇总 child rollout。`/cost` 保留 model/context 行，并显示 across-all-models 的 input/output/cache-read/cache-creation 与 reported-response count；empty 为 unavailable，provider-reported all-zero 仍为 available。没有价格、货币、伪 billable total、quota/budget、失败 attempt telemetry、全局归因或 public native event/snapshot/Desktop 改动。
>
> **Plan 81 教训**：context anchor 是会被 resume/fork/compaction reset 的预测状态，provider ledger 是 append-only 历史事实；两者不能共享 reset 或 total 语义。Usage line 与后续 message/compacted marker 不做虚假的原子事务：先写完整 usage 后下一行 torn 仍可恢复，因为 provider response 已完成；持久化失败则沿 `History::persist` 降级内存账，不能推翻已完成响应。

> **Plan 80 已完成（2026-08-12）**：`80-plain-ctrl-c-exit.md` 保留 `--plain` 的 canonical line input，不移植 TUI raw-key composer。plain 现在安装 session-lifetime SIGINT stream；stdin 由唯一 dedicated blocking thread 按主循环请求读一行并送 channel，避免 Tokio async stdin 的不可取消阻塞 read 让 idle Ctrl+C 处理完却卡在 runtime shutdown，也避免 turn 内 approval/question 与预读线程争 stdin。idle 一次 Ctrl+C 退出；turn、慢 slash command或 scheduled delivery 运行中则先取消 token，等待既有 history repair/operation settlement，再退出。启动提示不再广告 Ctrl+D；`exit`、`/exit` 和真实 stdin EOF 仍按传统 REPL 语义退出。TUI 保持 Esc 中断、Ctrl+C 两拍退出、Ctrl+D inert。Unix 真 binary PTY 固定覆盖 idle 单拍退出、running cancel→history patched→exit，并回归 TUI 七条 PTY。
>
> **Plan 80 教训**：Ctrl+D 在 canonical terminal 中是 EOF，不应和 raw-mode 应用快捷键混为一谈；可以不在提示里广告，但无需为了“表面一致”屏蔽传统 EOF。Tokio 的进程级 SIGINT handler 一旦安装不会随短命 per-turn future 恢复默认；同时 `tokio::io::stdin()` 本身用不可取消 blocking read，signal future 胜出并不代表 runtime 能退出。交互 REPL 因此要让 session-lifetime signal owner 与 dedicated blocking stdin owner 通过 channel 汇合；运行中退出仍应先让业务 future消费 cancellation并修补 History，不能从 signal handler 直接终止进程。

> **Plan 48 已完成（2026-07-27）**:`48-claude-code-2.1.220-tool-parity.md` 已将目标固定为
> 精确 Claude Code 2.1.220 二进制，提交 exact-bundle 静态证据、38 组隔离 raw/normalized
> fixture、43 行机器可读 parity matrix 与 fail-closed verifier。该提交当时的矩阵没有任何 `same`；这是
> 对证据门的保守执行，不是“全工具已对齐”。Plan 49–59 后续闭环见下；Plan 59 的最终结论仅为
> exact 2.1.220、darwin-arm64 本地已执行 profile 下的受限行为兼容，仍不得宣称全工具对齐或
> drop-in replacement。
>
> **Plan 49 已完成（2026-07-29）**：`49-file-search-parity.md` 已闭环 Read/Write/Edit/Glob/Grep。
> kloop 新增有界、非持久化的 session 文件 observation；只有最终成功且完整展示的 Read 建立 existing
> file mutation 资格，恢复、子 agent 与独立 worktree 都从 fresh state 开始。Write/Edit 在 keyed
> path lock 内复核版本，用同目录独占临时文件 + sync + atomic rename + parent sync 提交，保留权限；Read 后删除按 stale 拒绝，cwd 内 parent-symlink escape 与 symlink leaf/非普通目标都拒绝；partial/stale read 一律 fail closed。Read 与搜索文本统一 UTF-8 安全 7k 字符预算，
> Grep 补 `context`/`-o`/数字字符串/单文件格式，Glob 保持 100 项精确提示。`.gitignore`、VCS 跳过及
> deny/sensitive 过滤继续作为安全产品差异。补强证据门后基线为 73 captures、95 static evidence、55 matrix rows；
> 440 单元中 70 compatible / 83 intentional-diff / 20 missing / 237 unknown / 22 n/a / 8 same。
> 3 个 generated pair contract 精确覆盖全部 `same`：CC 侧用 per-call Pre/Post hook barrier/serial trace，
> kloop 侧由固定 Rust test 运行真实 `dispatch_tools` 并输出 call/event report，`verify.py` 比较规范化输入、生命周期、result、偏序与 workspace；跨 profile cell 还必须有该维度的 exact-bundle bridge。
> No/Esc 已自然续跑取证：第一次 continuation sampling 无 result，下一 settlement request 带唯一 error
> result 后 final；旧的 harness 强杀结论作废。默认 verifier 校 exact binary，`--corpus-only` 已进双平台 CI。
>
> **Plan 50 已完成（2026-07-30）**：`50-bash-foreground-parity.md` 已闭环前台 Bash。
> 精确 CC corpus 当时为 82 captures、109 static evidence、56 行/448 单元 matrix；状态为 70 compatible /
> 90 intentional-diff / 20 missing / 236 unknown / 22 n/a / 10 same。第 4 个 executable pair
> `bash-batching` 证明两个 read-only Bash 同批并发、两个 opaque redirection Bash 串行。kloop 前台
> stdout/stderr 有界并行 drain，模型输出 30k 字符；timeout/cancel 同步 SIGKILL 全 process group、
> reap direct child 并确认 residual group 消失后才返回。CC stubborn timeout/cancel 会转后台或中断且
> descendants 仍存活，此处明确保留更严格 `intentional-diff`。
>
> **Plan 51 已完成（2026-07-30）**：`51-background-monitor-parity.md` 将 corpus 扩为 83 captures、
> 116 static evidence；exact success/failure fixture 固定 `task_started → task_updated → task_notification →
> origin:task-notification`。bundle 证明 Monitor 是 `tengu_amber_sentinel` 默认关闭且要求 Bash available 的
> model-visible tool，command/WebSocket 二选一并逐 stdout line/frame 通知；true profile 无法由本地 harness
> 权威开启，故 matrix 八格仍为 `unknown`，kloop 不伪造同名工具。kloop 为 shell/agent/program 增加无 turn
> owner 的统一 lifecycle event，shell 终态在 step 边界只回灌 status/summary/output pointer；TUI/plain/native
> server 都在 idle 时按 inbox activity 自动 delivery。两套 registry 保持分离但各自原子裁决一次终态；session shutdown 先
> cooperative cancel，deadline 后 abort/SIGKILL，再完成后台 registry teardown；仅 task clean 或显式
> session Managed remove 才按授权清理 worktree，session shutdown 无 remove intent 时保留 active tree。
> 自动后台化、stall 与逐事件 Monitor 保留为明确产品边界。
>
> **Plan 52 已完成（2026-07-30）**：`52-agent-task-team-parity.md` 将 Agent、独立 Task registry、
> Team mailbox/ListAgents 与 remote/cloud 分开裁决。exact corpus 现为 96 captures、137 static evidence、
> 56 行/448 单元 matrix（67 compatible / 119 intentional-diff / 23 missing / 207 unknown / 22 n/a /
> 10 same）。CC Agent 要求 description+prompt、默认后台、显式 false 才前台；kloop 保留原生 `task`
> 默认同步与 task/todo/wait/stop 命名，不加同名 adapter。Task lifecycle fixture 固定稳定 ID、owner/metadata、
> 双向依赖、完成/删除；kloop 不实现独立 registry。SendMessage 只闭合 unknown-recipient 分支，ListAgents/team/
> remote 无权威 hermetic true-profile 继续 unknown。新增两相 mock sampling gate 与 executable native report，锁定
> 同步 task 真并发、后台 completion/stop 一次终态、final-boundary inbox、todo replacement 与 wait non-drain；
> verifier 对缺场景、事件重排和伪同名 adapter fail closed。未连接真实 cloud/team/mailbox。以上是 Plan 52 完成时的历史产品边界；Plan 66 后 `task` 已改名 `run_agent`，Plan 70 已落本地 mailbox，Plan 71 又落地原生 snake_case Task V2 并删除 `todo_write`，Plan 72 再把其能力收紧为 root-owned/result-only child，但固定 Claude Code corpus 事实不回写。
> **Plan 53 已完成（2026-07-31）**：`53-interaction-control-parity.md` 将 corpus 扩至 110 captures /
> 151 static evidence，matrix 为 65 compatible / 132 intentional-diff / 36 missing / 183 unknown /
> 22 n/a / 10 same。kloop 新增独立 Questioner/`ask_user_question`、幂等 `enter_plan_mode` + 原
> Approver `exit_plan_mode`、plain/TUI/server 问答 transport 与 headless fail-closed；session surface 用
> `SurfaceCapabilities` 固定，control tools depth-0 且不进 run_program。独立 `workflow` 始终后台，QuickJS
> profile 只有 args/meta/agent/log/phase/parallel/pipeline，tools/fs/net/process/import/Date/random 不存在；
> RunStore 在 Unix 以 descriptor/no-follow artifact IO 持久化 task/run/script/args/journal/result/error，Program/Workflow 均持 advisory run lease，phase/terminal/
> inbox/wire 保持 task+run identity，stop/shutdown/resume hit-miss/edited script 均有测试。kloop `structured_output`
> 只在 schema Workflow child 动态注入，本地 JSON Schema 复验、invalid/missing 有界重试，合法 JSON Value
> 才结束 child并写 journal；普通 tool uses 在 structured response 中仍走一次真实并发 dispatcher 并按原位配对。
> named/nested workflow、budget、remote 与 per-child provider effort 保留 intentional-diff。Plan 54–59 完成记录见下。
>
> **Plan 54 已完成（2026-07-31）**：`54-discovery-extension-parity.md` 将 corpus 扩至 129 captures /
> 164 static evidence，matrix 为 56 行/448 单元（89 compatible / 143 intentional-diff / 34 missing /
> 150 unknown / 22 n/a / 10 same）。新增 19 个 exact capture，闭合 model-visible Skill、ToolSearch parser/
> ranking/select、list_changed 后真实 MCP call，以及 resources list/read/missing/directory；dynamic MCP 的
> permission/concurrency 继续 unknown，不以实现猜 fixture。kloop 保留 `skill {name,arguments}` inline/fork、
> 稳定 round provider snapshot 与 `call_tool`，不伪装 CC 的 companion user block/tool_reference 重组。
> `ToolSource` catalog 使用不可变 snapshot + atomic definition snapshot/generation；同名 schema refresh 不会把旧 schema 绑到新 generation，旧 unlock 必须重新发现。MCP calls 与 refresh 另以 async gate 线性化：已开始调用先完成，随后才发布新 catalog，发布后的旧代调用拒绝。stdio refresh 合并 burst、lag 视 dirty、有界重试且失败保留旧 catalog；HTTP 无长期
> notification stream 时状态明确报告 startup catalog 固定。MCP resources 独立 deferred：list 自动允许，
> read/directory 先刷新并限当前 advertised URI、走普通外部工具批准且动态 URI 不可记忆；stdio/HTTP wire 在 JSON parse 前限单消息 bytes，分页/read/tools-call/聚合另有 item/byte/cursor/base64 上界，单/全失败为 error、部分失败保留成功项。
>
> **Plan 55 已完成（2026-07-31）**：`55-web-remote-parity.md` 将 corpus 扩至 145 captures /
> 180 static evidence，并将 WebSearch clean/allow profile 拆分后 matrix 扩为 57 行/456 单元
>（92 compatible / 149 intentional-diff / 34 missing / 149 unknown / 22 n/a / 10 same）。7 个新增 WebFetch fixture 固定 strict `url+prompt`
> parser、坏 URL/协议/credentials/domain safety，且所有 loopback transport case 继续严格零 LocalWeb 请求；
> redirect/auth/status/large/decode 与真实内容 transport 没有越权升级。9 个 WebSearch fixture 证明 exact
> 2.1.220 在 allow profile 把 `web_search_20250305` side query 真发到本地 `ANTHROPIC_BASE_URL`
> fake provider，闭合 permission/parser、success/empty/server-tool error 和模型输出映射；timeout、large、
> 动态并发、HTTP provider/CCR proxy 仍 unknown。kloop 保留 `{url}` 纯抓取和全部逐跳 SSRF/DNS、凭据、
> redirect、5 MiB/50k 防线，故 WebFetch schema/parser/output 为 intentional-diff；WebSearch 改为 strict
> `{query,allowed_domains?,blocked_domains?}`、互斥 filters、host-boundary 过滤、有界 provider/output，仍按
> Tavily/Brave key 条件注册且返回原生文本。remote 只补 gate/fallback 证据，true cloud lifecycle 未实现。
> full exact-binary/corpus verifier、Web 定向测试、fmt、workspace all-targets clippy/test、mock smoke 与
> diff check 全绿。
>
> **Plan 56 已完成（2026-07-31；权限/sandbox 生命周期由 Plan 63 supersede）**：`56-worktree-parity.md` 将 corpus 扩至 190 captures /
> 188 static evidence，并按 clean registration、worktree headless 与 worktree interactive 拆成 61 行/
> 488 单元 matrix（112 compatible / 157 intentional-diff / 34 missing / 151 unknown / 24 n/a /
> 10 same）。45 组 worktree fixture 固定 strict name/path、默认名、registered path、显式 keep/remove/
> discard、dirty/ignored/commit、permission 三态、same-round/concurrent、no-active 与 shutdown；每例只用
> 独立临时 Git repo。kloop 共享 provenance-aware handle，但严格分开 Session/Task owner、Managed/External
> custody、active slot 与删除权；只有当前 session Managed 能 remove，内容/commit 需显式 discard，任何
> repo/path/registration/branch/base/owner 不匹配 fail closed 且保留 active cwd。session shutdown 连 clean
> tree 也 retain；task clean 才自动删。Enter 后 file/search/Bash/permission/sandbox/FileState/system 全部读
> effective cwd，TUI/server 同步 CwdChanged。Plan 63 已删除 `Permissions::rebased` 和动态 global AllowAlways：
> workspace 切换现在发布完整 `EffectiveWorkspace`，session cache 按 WorkspaceId 分区，ProjectId 相同的
> linked worktree 只共享 durable project policy；sandbox 重新 materialize workspace-derived root，不再隐式保留
> 主 checkout。native report 已接 full/corpus verifier，并用 mutation-negative 锁定 schema、cwd 顺序、
> external 不可删、主树不泄漏与 permission gate 不陈旧；generated pair 仍为 4 个，clean capability-gated
> registration 和更严格 cleanup policy 明确保留 intentional difference。
>
> **Plan 57 已完成（2026-08-03）**：`57-notebook-lsp-parity.md` 将 corpus 扩至 210 captures /
> 197 static evidence，matrix 为 62 行/496 单元（125 compatible / 160 intentional-diff /
> 32 missing / 145 unknown / 24 n/a / 10 same）。精确 fixture 证明 notebook 读取是 `Read(.ipynb)`
> internal adapter，不存在当前 clean profile 的独立 `NotebookRead`；CC `NotebookEdit` 的 strict schema、
> replace/insert/delete、fallback ID、8-hex insertion ID、字段顺序/保真、stale rollback 与同轮串行均已
> 闭合。kloop 的 `read_file` 新增有界 cell/text/image 呈现，原生 `notebook_edit` 复用 Plan 49 的 descriptor-
> relative atomic mutation，并以 notebook-qualified FileState 防普通 raw read/普通 mutation 冒充资格；全体
> kloop-owned tool 名称另有 snake_case invariant 防回退；
> permission、cell-aware preview、AcceptEdits/Plan/deny 与 worktree state isolation 全链接通。
> LSP 的 exact bundle locator 固定 `ENABLE_LSP_TOOL` 与 plugin `.lsp.json` loader，但隔离 profile 即使设置
> `ENABLE_LSP_TOOL=1` 仍只提供 24 个工具且无 LSP；没有权威 hermetic enabled-plugin profile 可走正常
> 发现链启动本地 stdio stub。因此八维继续为带理由的 `unknown`，没有新增推测性生产 LSP client；verifier
> 同时拒绝未过证据门的 `lsp.rs` 与伪 cleanup。generated executable pair 仍为 4 个，full/corpus verifier
> 真跑 Plan 57 native report 并对 schema、事件、资格、preview、normalization 和 LSP 结论做 negative mutation。
>
> **Plan 58 已完成（2026-08-03）**：`58-scheduling-parity.md` 已闭环原生 scheduler：depth-0
> `cron_create`/`cron_delete`/`cron_list`/`schedule_wakeup` 与 `/loop` fixed/dynamic adapter；不加 CC
> PascalCase alias。corpus 扩至 218 captures / 211 static evidence，matrix 为 62 行 / 496 cells
>（125 compatible / 170 intentional-diff / 24 missing / 129 unknown / 24 n/a / 24 same），
> 7 个 executable pair，其中新增 `scheduler-cron-schema`、`scheduler-cron-contract`、
> `scheduler-concurrency`。kloop 用 `ManualClock` 驱动五字段 local-time cron，session-only 与
> owner-scoped durable registry 分离；durable state 以 project key + owner session 分区，在跨进程锁内
> claim exactly once，损坏或身份不符 fail closed。到期只入 typed Inbox，在 step/final boundary 回灌；
> TUI/plain/server 空闲自动 delivery，server 发无 turn owner 的 `thread/scheduler/updated` 并在实际唤醒时
> 分配真实 turn ID，headless 有界 shutdown。CC exact fixture 仅裁决 schema/store/gate；timed fire、
> DST/clock jump、effective recurring jitter、restart/re-arm 与 enabled dynamic-loop path 仍为 `unknown`，
> 不得以原生行为外推 exact runtime。
> 当前实现按 plan 181 分在 `core/src/scheduler.rs`、`scheduler/cron.rs` 与 `scheduler/store.rs`。
>
> **Plan 59 已完成（2026-08-03）**：`59-tool-parity-acceptance.md` 对 exact Claude Code 2.1.220、
> darwin-arm64 local CLI、`team=false`、`remote=false` 的 14 个已执行 profile 做最终受限验收。
> 生成快照为 218 captures / 65 个每组两次的 determinism group / 214 static evidence / 62 rows / 496 cells：
> 24 same、141 compatible、169 intentional-diff、5 non-blocking missing、133 condition-bound unknown、
> 24 n/a；7 个 executable pair 覆盖全部 same，108 个 generated exact-bundle profile bridge 覆盖全部
> 跨 profile fixture。Plan 53 的 Ask/Enter/Workflow 陈旧 missing 已由真实 Rust report 纠正；StructuredOutput
> 无 CC nested calling fixture 的运行维度退回 unknown。最终加固要求每条 bundle 证据 byte-anchor、每个 runtime
> 维度使用固定协议路径的 typed witness（复合行须覆盖显式 required CC tool set）、kloop-only logical-id 白名单与 bridge fixture 精确绑定；Plan 53 Ask
> parser 负例正交拆分并显式映射 report 维度。五条跨链在各自 full/seam/surface/negative scope 内通过，且
> `target_entrypoint=local-cli` 与 `kloop_entrypoint=core-dispatch-test-harness` 分开记录，不把 core report 冒充
> CLI startup 验收；回灌精确计数，ToolSource 共享 trace 实测 approval-before-dispatch 和 deny 后零调用，
> worktree Git subprocess 隔离 HOME/XDG/global/system config。Monitor/PTY/LSP/真实 MCP transport 不以负边界
> 冒充执行。最终术语固定为“受限行为兼容”，安全 intentional-diff、unknown/n-a、kloop-only 继续保留；
> 非全工具对齐、非 drop-in。提交 SHA 以本条所在提交为准。
>
> **Plan 59 教训**：聚合统计、单个 `same` cell、跨链 pass 或 corpus-only CI 都不能扩展 profile scope；
> 每个结论仍须绑定 exact binary、condition vector、逐维 evidence 和可执行 projection。
>
> **Plan 61 已完成（2026-08-04）**：`61-file-tool-correctives.md` 在不放宽 Plan 49 observation、
> stale、permission 和 atomicity 边界的前提下，消除了 Read/Edit/preview 的无界 whole-file I/O：
> 普通 Read/Edit 为 5 MiB，notebook 保留 10 MiB，approval whole-file preview 为 1 MiB；版本与
> committed-content 验证改为 descriptor/handle-bound streaming fingerprint/equality。Edit executor 与
> preview 共用 exact-first helper，raw 无命中时才把 CRLF 视作 logical LF，未命中 raw bytes 不变。
> 新建 Write 可在批准后从最近既有祖先 capability 逐段创建缺失父目录；Unix 用 `*at`，Windows 用
> retained HANDLE、stable file ID、reparse 拒绝、`NtCreateFile(RootDirectory=...)` 与
> `NtSetInformationFile(FileRenameInformationEx)` handle-relative rename。Windows 失败路径会释放 retained child、
> 相对 retained parent 重开 cleanup candidate 并复核 identity，只清理由本调用创建且仍为空的匹配目录；Unix 因无
> portable atomic handle-bound `rmdir`，保守遗留失败调用新建的空目录，避免 inode check→`unlinkat(name)` 的替换竞态。
> Windows 原生 Plan 61 focused、Plan 62 process-tree/Bash/PowerShell/permissions focused、全 workspace、
> mock 与 corpus-only 已在 Windows 10 x64 workstation 实际跑绿；workflow 继续在 `windows-latest` 保持同组门。
> 提交 SHA 以本条所在提交为准。
>
> **Plan 61 教训**：模型输出预算不能替代 raw I/O/临时分配预算；文本展示的 logical newline 语义必须
> 与 Edit 共享唯一 helper，同时保留未修改的 raw representation；namespace 创建与最终 replace 一样，
> 必须把审批前绑定的 ancestor capability、逐段 identity 验证和 identity-aware rollback 作为一个事务设计。
>
> **Plan 63 已完成（2026-08-06）**：`63-project-permission-lifecycle.md` 已把 durable allow 从 global config
> 收到用户私有 `~/.kloop/projects/v1/<ProjectId>/permissions.json`；`[permissions]` 只接受 deny/ask，legacy
> `allow` 与非空 `KLOOP_ALLOW` 启动即拒绝，不迁移、不授权。Git common-dir/canonical non-Git anchor 只经
> full SHA-256 暴露 ProjectId，checkout/worktree 另有 WorkspaceId；异常 Git identity 让 project scope
> unavailable，但 Once/WorkspaceSession 仍可用。权限由 `GlobalPermissionPolicy`、shared
> `ProjectPermissionPolicy`、`PermissionSession` 和 workspace identity 分层；session cache 按 WorkspaceId
> 分区，同 workspace 子 agent 共享，isolated worktree 不继承，same-project server thread 只共享 durable
> project snapshot。每个调用冻结一个 `EffectiveWorkspace` 给 prepare/permission/sandbox/executor，保留
> Plan 61 descriptor/handle-bound prepared target；worktree transition 重新验证 ProjectId，并替换 sandbox
> workspace-derived writable root。native server保持exact native protocol 1.0并原位采用scoped approval，审批只接受 Once /
> WorkspaceSession / Project 和 `accept|acceptForSession|acceptForProject|decline`；protocol 2.0 mismatch、`acceptAlways`、
> malformed/late/disconnect 全部 fail closed。Desktop companion commit `54056dc5` 在独立 `kloop` worktree同步升级，未触碰
> app脏main或`codex` gitlink。当前代码仍以 `Config` 作聚合 façade；已落地的是显式 constructor/ownership 和 snapshot
> 语义，不虚构计划蓝图里的全部独立 Runtime/Project/Session/Agent context 类型均已实体化。
>
> **CodeWhale 调研已完成（2026-07-27）**：本地只读克隆固定在 `refs/codewhale`，当前 commit 为
> `b494236312ef3ac36489c83706a0b11ab73935a1`；`60-codewhale-source-review.md` 区分已接通主路径、
> 局部实现与 stub，并按 A–D 记录对 kloop 的候选借鉴项。它只是后续规划输入，未修改产品行为；
> 新会话从该文档第七节讨论；其首推候选 provider stream guard 已由 Plan 64 落地。
>
> **Plan 64 已完成（2026-08-04）**：`64-provider-stream-guard.md` 将三条 provider rail 收进 typed、单终态、consumer-drop 即 abort 的 stream seam；固定 open 45s / idle 15m / wall 30m / response 10MiB / unfinished frame 1MiB guard。Anthropic 只认 `message_stop`，Responses 只认 `response.completed|incomplete`，Chat 以 `finish_reason` 为语义终态、`[DONE]` 仅结束传输；非空非法 tool JSON 全部 fail closed。core 只在尚无任何 text/reasoning/完整 tool block 时，对 transport、open/idle/wall、HTTP 408/429/5xx、incomplete EOF 做总计 3 attempts，支持秒/HTTP-date `Retry-After`（60s cap）；non-retryable 不 fallback，partial semantic output 不 replay，protocol 1.0 仍只投影 `Error(String)`。确定性测试覆盖 guard、三 wire、tool/subagent retry seal、取消 producer 与 server 单 terminal；提交 SHA 以本条所在提交为准。
>
> **Plan 65 已完成（2026-08-07）**：`65-provider-message-semantics.md` 在 Plan 64 transport guard之上把provider输出收窄为Text/Thinking/RedactedThinking/ToolUse与mandatory typed outcome。Anthropic按message/block index、Chat按single choice/tool index、Responses按output item/part identity严格证明事件顺序、identity、object arguments、final accumulator与semantic terminal；unknown event、非法UTF-8、terminal前非法/未闭合EOF residual、orphan/mismatch与未闭合item全部fail closed。OpenAI Chat兼容stream前段空id/name，但完成时仍强制非空且唯一。core只在可信terminal后写history/usage，ToolUse outcome与blocks双向一致；空EndTurn不写assistant，Refused/Filtered/Incomplete保留可用文本但error且不retry/fallback/dispatch，output-limit恢复最多3次，耗尽仍error。assistant/reasoning无delta completion和failed partial在server/headless/plain/TUI使用同一item-id lifecycle；native protocol仍exact 1.0、rollout schema不变。Desktop专用`kloop`分支以`70db2645`按wire item.status闭合failed reasoning并保留terminal snapshot，未触碰app脏main。真实Anthropic、OpenAI Chat、OpenAI Responses的text与todo tool-use六条验收均通过；提交SHA以本条所在提交为准。
>
> **Plan 65 教训**：transport终止、完整assistant block、display item终止与turn outcome是四层不同事实，不能由EOF、`[DONE]`、事件名或空默认值互相推导；canonical delta不带provider item identity时，adapter必须拒绝同类display lifecycle交错，frontend仍须按core item id更新，不能用“最后一个cell”猜归属。SSE的strict residual只在尚无semantic terminal而HTTP body真正到EOF时裁决；已经收到合法terminal后不能把当前chunk误当EOF并拒绝下一chunk才闭合的可选transport tail，同时parser仍须接受规范允许的额外空事件/空行。
>
> **Plan 66 已完成（2026-08-07）**：`66-background-tool-naming.md` 将模型工具面收口为 `run_agent`、`run_program`、`workflow`、全局 non-drain `wait_for_activity`，以及 `stop_agent`/`stop_program`/`stop_workflow`/`stop_bash`；Shell/Agent/Program/Workflow 分别只认 `bg-N`/`agent-N`/`program-N`/`workflow-N`，durable `wf_*` 只用于 Workflow resume。旧 `task`/`wait`/`kill_bash` 与 Bash `run_in_background` 不提供 alias，在 external source 前定向拒绝；`task_*` 留给 Task V2。`BackgroundExecutions` 保存三类回灌执行的 kind，Shell 文件型 registry 继续独立；12 个跨资源 stop 负组合都指向正确工具。审查补齐了 Shell→三类执行的反向提示、`wf_*` 诊断和执行器 strict parser，避免错误 `background` 类型静默前台执行或给全局 wait 传 ID 后无谓阻塞。fmt、all-target clippy、workspace tests、full/corpus verifier、mock 与真实 Anthropic agent/program dogfood 全绿；提交 SHA 以本条所在提交为准。
>
> **Plan 66 教训**：模型可见 JSON Schema 不是执行器输入防线；恢复历史和内部调用可绕过 schema validator，所以 unknown/type check 必须在副作用前由 parser 再做。共享 registry 也只证明已注册三类之间能校验 kind，不能自动覆盖独立 Shell registry 的反向 ID 边界；协议收口要按完整资源笛卡尔积测负路径。
>
> **Plan 68 已完成（2026-08-07）**：`68-agent-program-workflow-optimization.md` 在真实 `claude-sonnet-4-6` / OpenAI Chat `gpt-5.5` 概念测评后端到端收紧三原语。QuickJS prelude 私有捕获并删除 raw `__call_tool`/`__agent`/`__log`/`__phase`，core 再以精确 Program catalog 在 hook/permission/dispatch 前拒绝伪造名，source control-name collision 同样排除。并发 helper callback 改用显式 scope；Plan 68 当时以 journal v2 按 root/helper/branch/item/stage 拓扑 ID + 完整结构化 input 精确 replay，pipeline 不加 stage barrier；现行由 Plan 88 升为 v3，仅 v3 replay，v1/v2/future safe miss且无迁移/双写。Program 新 run 原子保存 source/manifest，resume 要求 byte-identical，后台同时返回 transient `program-N` 与 durable `run-*`；Workflow 保留 edited-script resume。Program/Workflow live Agent 默认 16 路、总量 1000、单 helper 4096，排队取消安全且 journal hit 不占槽。后台 Agent/Program 超大 success 在 inbox drain 复用 offload；plain/native server idle autodelivery 文档已纠正。默认 ignored 的 native-server real evaluator 以 tool lifecycle、source/journal/result artifact 和唯一 terminal/delivery 验收双 provider，不记录 raw response/key/endpoint。提交 SHA 以本条所在提交为准。
>
> **Plan 68 教训**：①模型源码前隐藏 capability 只是第一层，host bridge 必须持同一精确 allowlist 再拒绝；否则一个裸全局名就能绕过整个产品面。②并发恢复 identity 必须来自拓扑，不可来自 future 完成/续跑到达顺序；为了保持 pipeline 流水线，应把 scope 传给 callback，而不是加 barrier/串行。③“完整输入 memoization”也不是外部状态幂等，`phase` 更不是 checkpoint；文档要明确 best-effort 边界。④后台结果虽然由本地 worker 产生，进入 history 后仍占模型上下文，必须和 tool result 共用 offload 预算。
>
> **Plan 69 已完成（2026-08-10）**：`69-background-resource-lifecycle-ux.md` 在不改 Plan 66/68
> 工具协议、typed stop、恢复 identity、终态仲裁和自动 delivery 的前提下补齐跨 surface 生命周期 UX。
> `run_agent`/`run_program` 新增 strict optional display description，缺省回退 prompt/source preview；Program
> 的 source/manifest/journal identity 不受展示元数据影响，Workflow 仍只认 `meta.description`。Program
> Running/terminal 与 Inbox 都保留同一 `run-*`；三类结果 framing 固定产品类型、execution ID 和 optional
> durable ID。TUI 用 session-owned `Cell::BackgroundTask` 按 execution ID 原位 upsert；Running row 被 hard cap
> 冻结后只追加同 ID terminal，不回写 native scrollback。plain/headless 共用 core formatter，native server
> 保持 protocol 1.0 和无 `turnId` 的结构化 DTO。`wait_for_activity` 继续 ID-free/non-draining，timeout 不消费
> 结果，模型文案明确自动 delivery 与禁止轮询。没有新增 Task registry、TaskOutput、通用 stop/status getter、
> snapshot/hydration 或资源面板。默认 ignored native-server evaluator 已在 Anthropic `claude-sonnet-4-6`
> 和 OpenAI Chat `gpt-5.4-mini` 各验 1 个 background Agent、Program、Workflow：3 个 Running + unique
> Completed terminal、typed/durable ID、Program offload、Workflow artifact 与 3 次 exactly-once automatic
> delivery 全部通过，且没有调用 `wait_for_activity`。提交 SHA 以本条所在提交为准。
>
> **Plan 69 教训**：①description 这类人类展示元数据必须在任何持久化/spawn 前校验，并与 prompt/source/
> durable identity 物理分流；否则改标题会制造恢复 miss。②session-owned lifecycle 不应伪造 launch turn owner；
> execution ID 才是跨 turn、跨 frontend 的关联键。③native scrollback 一旦提交就不可变，运行行被 hard cap
> 冻结后只能忽略中间更新并追加关联 terminal，不能保留悬空 index 或偷偷改历史。
>
> **Plan 70 已完成（2026-08-10）**：`70-local-agent-mailbox-a2a.md` 为同一 session 的 live
> `main`/`agent-N` 增加 typed Local Agent Mailbox。`send_message` 与 `list_agents` 是所有真实 Agent
> depth 都可用的严格 builtin；sender/context/`message-N`/status 由 runtime 注入，Program/Workflow JS
> bridge 不能直接伪造。单锁 directory 线性化注册、quota、enqueue、boundary claim/ack 与 close；消息只在
> sampling 前按 FIFO 8 条/32 KiB 注入，natural final gate、structured-output gate、stop/error/shutdown 都不
> 会把 in-flight request 或 tool pairing 撕开。已提交 enqueue 最终唯一成为 Delivered 或 Undeliverable；
> delivery failure 按 reason 聚合 typed target/message-ID group，不占模型发送额度；关闭 route 释放 Inbox/
> metadata，隔离 worktree 在 registration/shutdown race 失败时仍 cleanup。最终 Agent completion 与
> `BackgroundTaskUpdated` 保持原路径，message lifecycle 单独投影为 TUI row、plain note 和无正文/turnId 的
> `thread/agentMessage/updated`；headless shutdown 复用原 NDJSON sink，不丢 terminal。
>
> **Plan 70 分层与验收**：local `to` 是进程内 transport address，不进入 A2A Message；`message-N` 不是
> A2A Task ID，`agent-N` 不是 Agent Card endpoint。远程 discovery、Agent Card、transport/auth/stream/push、
> Task/Artifact 仍须独立 A2A gateway，当前只称 A2A-aligned Local Mailbox。默认 ignored native-server
> evaluator 在 Anthropic `claude-sonnet-4-6` 与 OpenAI Chat `gpt-5.4-mini` 各完成 main→A、A list 后→B、
> B→main：3 个 monotonic message ID 均 Queued→Delivered，2 个 Agent 各唯一 terminal/completion，且无
> `wait_for_activity` polling；recipient rollout 用不可猜 sentinel 与 framed ID 判定，不采信模型自评。
> fmt、all-target clippy、workspace tests、full/corpus verifier、plain/headless mock 与双 provider evaluator
> 全绿；提交 SHA 以本条所在提交为准。
>
> **Plan 70 教训**：①local address、remote discovery、message content 与 Task lifecycle 是四层不同能力，
> 对齐 Message/Part 名词不等于拥有 A2A endpoint。②“Queued event 先于 Delivered”必须和 enqueue/claim
> 共用线性化临界段；只在解锁后 emit 会让 active recipient 反序。③route close、后台 terminal、completion
> publication 与 worktree cleanup 是独立 lifecycle，cleanup 要先于 terminal，注册失败也必须消费已创建资源。
> ④严格 schema 不能约束内部调用或 event projection；runtime boundary 要重验 control/Unicode separator/
> metadata budget，无效模型输入也不能把巨型 target/unknown field 复制到 UI。⑤系统失败通知要按 typed
> message ID 聚合，否则多 sibling 同时 stop 会绕过 peer mailbox 的数量预算。
>
> **Plan 75 已完成（2026-08-11）**：`75-responses-reasoning-status-compat.md` 修复真实 OpenAI Responses 三原语执行。生产 capture 证明 reasoning 的 `response.output_item.added|done` 均可无 `status`，而同轮 function_call 仍带 `in_progress|completed`；adapter 现在只允许 reasoning 省略该字段，字段存在时仍严格校验，message/function_call 缺失、reasoning 显式 null/错误值继续 protocol fail closed。真实 evaluator 随后证明该 Responses 模型会物化 optional key：先生成空 description/agent_type，再在 schema 加非空约束后伪造 `general-purpose` 与 `run-placeholder`。最终模型 schema 用 nullable option表达省略、用 minLength/pattern表达非空 identity；无自定义 Agent type时从实际 request删除 `agent_type`，有类型时只允许 null或精确配置名称，未实现的Workflow `name`不再广告。runtime strict parser没有把空 identity放宽成默认值。
>
> **Plan 75 验收与教训**：三原语 ignored native evaluator 新增 `openai-responses` gate并把 `KLOOP_EFFORT` 转入temp-HOME child；真实 `gpt-5.6-sol` 完成1次前台Agent、2次same-source Program（仅1次child spawn并journal resume）、后台Agent/Program、Workflow、3个唯一后台terminal和3次exactly-once delivery。Responses/provider-config/三原语focused、fmt、all-target Clippy、workspace tests（core 634）、mock与diff check全绿；无key/endpoint/raw response入日志或提交。新判据：**schema optional、模型是否省略key、runtime默认值是三件事**；会物化所有property的rail必须能用`null`表达真正省略，无能力的property应从当轮catalog删除，绝不能靠接受空串/伪alias削弱执行边界。
>
> **Plan 76 已完成（2026-08-11）**：`76-tui-terminal-correctness.md` 把 Composer 坐标一次性迁到 strong UTF-8 byte offset/range，Left/Right/Backspace/Delete 只跨 extended grapheme；`ComposerLayout` 统一 hard+soft visual rows、display-column goal、八行窗口、cursor 与 height，exact-width EOL 投影到下一 visual row，1–2 列 frame 由 renderer clamp。completion 携 exact target，bracketed-paste 的 `@` SearchFiles 不丢；大粘贴改为 monotonic `PasteId + TextRange + payload` atom，history/draft/steer exact-once 展开且 atom 边界可继续粘贴，图片改 typed Attachment。event loop 让 draw 的 internal autoresize 先建立 authoritative Rect，随后 capture physical size 并 pin backend `size()` 贯穿 confirmation、不可逆 commit 与强制 repaint；已变化先 redraw、连续变化跳过当帧 commit，事务中 resize 留给下一 frame，按键使用 final frame geometry。
>
> **Plan 76 验收与边界**：TUI 164 tests、Unix PTY 7 tests、core 638 tests 与 workspace 全绿；all-target/all-feature Clippy `-D warnings` 通过。real-binary harness 使用 sealed HOME/env + loopback OpenAI-compatible SSE，持续回答 CPR，覆盖 full-lifecycle no-alt-screen、以 composer cursor column 证实应用采用 shrink/grow geometry、ordered overflow ANSI、双 Ctrl+C restore 与逐 cluster combining/CJK/ZWJ edit closure；request 只存脱敏投影，raw capture 有界。Ratatui 0.29 锁定 `unicode-width =0.2.0`，故 dev parser 使用 API 等价的 `vt100 0.15.2`（0.16 要求 `unicode-width ^0.2.1`，Cargo 无法与该基线统一），不升级生产终端栈。PTY/current viewport、TestBackend synthetic scrollback、真实终端 native scrollback/字形是独立证据面；本次非交互执行未伪报 physical-terminal 手工检查。提交 SHA 以本条所在提交为准。
>
> **Plan 78 已完成（2026-08-12）**：workspace MSRV 明确为 Rust 1.88、edition 保持 2021；terminal dependency set 受控升级为 Ratatui 0.30.2（显式 `crossterm_0_29`）、Crossterm 0.29.0（保留 `event-stream`）、`unicode-width` 0.2.2、`unicode-segmentation` 1.13.3 与 Unix test-only vt100 0.16.2。`PinnedBackend<B>` 和测试 `StagedSizeBackend` 已迁移 Ratatui 0.30 的 associated `Backend::Error`，generic scrollback/draw helpers 直接传播底层 error，未改变 inline/no-alt-screen、scroll→clear→exact drain→redraw、size pin/resize fence 或 poll/read/restore ownership；vt100 resize 仅改为 `parser.screen_mut().set_size(...)`。portable-pty/tempfile/wiremock 继续是 Unix-only dev edge，production 与 Windows graph 不含 PTY 测试栈。
>
> **Plan 78 验收与教训**：TUI 164 tests、Unix PTY 7 tests、Rust 1.88 locked all-target/all-feature check、workspace fmt/clippy/tests、mock、corpus-only verifier 与 dependency/feature/target graph 均全绿；远端 CI 与 physical Terminal.app/iTerm2 只按实际执行情况记录。Ratatui 0.30.2 的最终 patch metadata 要求 Rust 1.88，升级规划必须核对最终 patch 的 crate metadata，不能用同 minor 首版或 release highlights 的 MSRV；wrapper 应传播 trait associated error，不能为方便统一成 anyhow 而给所有合法 backend error 强加 `Send + Sync`。提交 SHA 以本条所在提交为准。
>
> **Plan 77 已完成（2026-08-11）**：native protocol 1.0 已原位升级为唯一的 event-recovery 契约，没有旧 notification、client opt-in、fallback 或双栈。每个 active thread 拥有进程内 opaque generation、checked `u64`/decimal-string sequence、4,096 条或 16 MiB 的 bounded replay ring，以及 rollout-seeded materialized snapshot；`thread/events/sync` 用 typed cursor 统一 initial attach、连续 replay、retention expiry 与 generation replacement。`ThreadProjection` 的单 mutex 同时覆盖 reducer、ring、sequence 和 outbound enqueue，reverse request ID 保持独立。resume/restart 建新 generation，只从 rollout 恢复 persisted history，volatile execution state 明确 reset；Task Graph、usage ledger、approval/process checkpoint 和 side-effect replay 都没有进入 public projection。Desktop 专用 `kloop` 分支硬校验 events capability，Tauri reader 对 malformed sequence fail closed，per-thread coordinator 在 start/resume/fork 后主动 sync，buffer live event，做 gap repair/duplicate drop/full replace，并以 generation scope UI item identity；commit 记录见 Plan 77。
>
> **Plan 77 分层与教训**：rollout/provider history、public display projection、live execution state 是三层不同真值。公共恢复只需要“新 generation + 持久 history seed + 当前 generation 的 materialized display snapshot”，不能为了假装跨崩溃连续 replay 而复制 rollout、持久化 delta，或重放 tool/mailbox/scheduler side effect。原子 handoff 的关键不是让 sync response 抢在 live writer 前面，而是 server 在一个 projection lock 下冻结 high-water、client 在 pending 期间 buffer 并只按连续 cursor 前进。materialized state 也不能保留 envelope 元数据；例如 mailbox snapshot 只留语义字段，不把 thread/generation/seq patch 原样塞回 snapshot。
>
> **Plan 62 原生验收前实现基线（2026-08-05，历史记录）**：新增共享 `process_tree`
> façade；Unix 保持 process group，Windows 以 RAII Job/process/thread/attribute/pipe handle 实现
> absolute `lpApplicationName`、Windows ordinal-case UTF-16 environment、stdio-only handle list、suspended
> CreateProcessW → assign-before-resume，任何 attach/resume 失败都 terminate+wait、无裸 spawn/breakaway。
> handle-list 自持 value array 到 attribute 删除；`Child` 复用唯一 blocking waiter，watchdog 反复取消/re-poll
> 不再泄漏线程/handle；新 `kloop-process-spawn` gate 覆盖 shell、hooks、MCP、Git 与其余生产 child spawn，
> 把 inheritable stdio 窗口限制在同一进程级临界区。前台正常 leader exit 先清 residual tree 再收 EOF；
> timeout/cancel 先 terminate tree、reap root、确认 empty，再在短 deadline drain；后台沿用 Plan 51
> registry/通知/回灌，但 controller 改为整树，kill/watchdog/session shutdown/Drop 都显式终止。
> `ShellPrograms` 在 RuntimeSettings 启动时冻结，Windows Bash 只接受完整 Git for Windows 布局，PowerShell
> 从版本化 MSI root 与 Windows package API 返回的官方 `Microsoft.PowerShell[_-LTS]_8wekyb3d8bbwe`
> MSIX root 中按 `pwsh.exe` file version 选最高 v7（目录/package version 仅作无 resource fallback，兼容
> MSI 固定 `PowerShell\7` 目录），再后退 5.1；catalog/code mode/defer/agent clone 都吃同一 snapshot，`--mock`
> 注入确定 fixture。独立 foreground-only `powershell` 使用固定 no-profile/noninteractive UTF-16LE
> EncodedCommand，原脚本留在 hook/permission/Event/history/TUI；PowerShellOpaque 不走 Bash AST，plan
> 拒绝、manual/accept-edits/bypass 每次问、恒串行、无 remember，whole-tool allow/deny/ask 才生效。
> Windows Job 不是 filesystem/network sandbox；hooks/MCP/git 仍未迁入 Job/process-tree ownership，只共享
> 防临时 handle 外泄的 spawn gate。macOS 本机 fmt、all-target clippy、workspace tests、mock、corpus-only
> 与 pinned darwin full exact-binary 已过；独立小 crate 对当前 Windows process-tree、package discovery 与
> PowerShell native tests 做 target compile-check 已过，整 workspace cross-check 仍被本机缺 MSVC C headers
> 的 `ring/assert.h` 阻塞。CI 已扩为三平台全 workspace/mock/corpus，Windows 加原生 Job/Git Bash/
> PowerShell focused tests；在真实 Windows runner 跑绿 Job/pipe/handle/no-orphan、Git Bash、pwsh/5.1
> 与旧 path/worktree blockers 前，只把当前实现视作可同步的验收基线，不标 ✅、不改 pinned darwin PowerShell
> `n/a` matrix；Windows 修复与完成记录优先 amend 同一 `plan62` commit。
>
> **Plan 62 已完成原生 Windows 验收（2026-08-05）**：Windows 10 build 19045 x64 workstation
> （测试宿主已在 Job 中）使用 Rust/Cargo 1.92.0、Git for Windows 2.52.0.windows.1 /
> Bash 5.2.37、官方 Store/MSIX PowerShell 7.6.4（file version 7.6.4.500）与 Windows PowerShell
> 5.1.19041.6456。Plan 61 七组 file-safety selector 共 62 tests；Plan 62 的
> `kloop-process-spawn` 1、`shell_programs` 8、`process_tree` 15、Bash 16、PowerShell 9、
> permissions 42 tests 全绿、0 ignored；workspace fmt/clippy/tests、mock、Windows corpus-only 与
> `git diff --check` 同样通过。workspace 中 core 538、server 26、CLI 81、codemode 21 tests 全绿。
>
> 原生验收查实 PowerShell 7 MSIX 的 `Start-Process` 可产生不留在 root Job 的 descendant；
> PowerShell 现使用 `DEBUG_PROCESS | CREATE_SUSPENDED` 专用 gate，root 仍 assign-before-resume，
> 每个 descendant 在 create-process debug event 继续前复核 membership，不在 root Job 者先进入第二个
> kill-on-close Job。open/check/assign/continue 失败均终止 event process 与两组 Job；timeout/cancel/
> normal exit/Drop 只操作固定 Job owner，不做 PID 扫描、裸 spawn、无控制 breakaway 或 direct-child fallback。
> pwsh 7 与 powershell 5.1 的 timeout/cancel 原生回归均确认 `Start-Process` descendants 无 survivor，
> 普通/debugged handle-growth、waiter-ID reuse、inherited pipe EOF、后台 shutdown/registry Drop 同样通过。
>
> Windows corpus-only 保留 committed fixture/hash/normalization/tamper、matrix/pair/profile bridge、
> Windows 可运行 Rust report 与 sensitive-data 门；POSIX descriptor/ctime/symlink/publication/PTY
> self-test 在 Windows 改验 case declaration、unsafe path rejection 和 collector/PTY fail-closed。
> Darwin-arm64-only Plan 59 report 不在 Windows 伪跑，pinned PowerShell `n/a` matrix 未修改；
> hash-bound fixture JSON 以 `.gitattributes -text` 防新 checkout 被 `core.autocrlf` 改写；既有 checkout 不会自动迁移。Windows
> filesystem/network sandbox 仍未实现，hooks/MCP/Git 仍只共享 process-creation gate。提交 SHA 以本条所在提交为准。
>
> **Plan 62 `ef61d9c` 审查纠偏（2026-08-05）**：所有 Windows Bash 与 PowerShell spawn 都必须进
> `DEBUG_PROCESS` descendant gate，不能按命令文本/PATH/pwsh 名称选择性开启；每 PID 只消费一次
> first-chance initial breakpoint，其他异常交回进程。descendant open/check/assign 与 terminate 必须共用
> lifecycle mutex；terminate 永久关闭 admission 后即使部分失败也不能重开，后到 create event 在 continue
> 前终止。root reap、Job-empty 与 debugger finish 必须消费同一 absolute deadline；只 join 已结束线程，Drop
> 不 join/sleep。debug create-process/load-dll 的 image/DLL file handle 要显式关闭；process/thread debug
> handles 不得擅自 CloseHandle，系统会在相应 exit event continue 后关闭。
>
> PowerShell final status 不能把 earlier native `$LASTEXITCODE` 当最终结果：脚本前清空，并在用户
> script block 的 `finally` 中首先快照 final `$?` 与 native code，使顶层 `return` 也必经状态采集；block
> 返回后再结合新 `$Error`。版本探测必须是 Version/MissingResource/Invalid 三态；只有 Win32
> 明确缺 version resource 才可信目录/package metadata，明确 non-v7 或 query/access/signature/format 错误都
> fail closed。PowerShell 串行化是 session Config 的独立 Arc mutex，只包 hook/approval 后到 executor 结束，
> 不包 `run_program`/`run_agent`/`skill`/`wait_for_activity` 等 orchestration；等待锁时取消必须零 spawn。public catalog helper 必须显式
> 接收 frozen `ShellPrograms`，不能内部重新 discovery/伪造 POSIX snapshot。Unix frozen `sh`/WSL fallback
> 必须验证最终 regular-file executable（symlink 看 target），不可执行候选继续搜索。
>
> `.gitattributes` 只约束未来 checkout，不修已有 `core.autocrlf=true` worktree。hash verifier 可精确诊断
> CRLF-only expansion，但仍必须失败，不能自动 normalize；只有 `actual.replace(CRLF, LF)` 精确命中 expected
> 才给 restore 提示，普通 tamper/bare CR/mixed drift 不能收到 destructive guidance。用户确认 fixture 无需保留
> 后才手工执行 `git restore --source=HEAD --worktree -- refs/claude-code-2.1.220/fixtures`。`fe6a20d`
> 的既有 Windows 10 x64 验收报告记录了默认并行/单线程 core 各 550 tests、clippy、fmt、corpus-only
> 与 diff check 全绿，但“PowerShell focused 22 tests”没有保存 exact selector/`--list` 分类，不得用来证明
> 后续新增回归。2026-08-06 follow-up 已在当前 HEAD 先用 `cargo test -p kloop-core powershell -- --list`
> 精确列出 26 tests，再运行同 selector 得到 26/26；process-tree 19/19、普通 Bash 17 passed / 1
> provisioned ignored、code-mode 26/26。官方 MSIX lifecycle 的显式 `--exact --ignored` acceptance
> 也已 1/1 通过。`5599705` 把 gate probe 的 active/entry 生命周期移入真实 executor scope；`064bfac`
> 明确拒绝含 `[exit status N]`/`[killed by signal]` 的输出，避免 `done` 后失败假绿。完整 workspace
> 无并行构建负载复跑为 core 554 passed / 1 provisioned ignored，其余 crates/doc tests 全绿；fmt、
> workspace all-target clippy、mock 6 rounds、corpus-only 与 diff check 均通过。首次并行 workspace
> run 的唯一 cleanup timeout 及其 exact rerun pass 仍如实保留，不用 focused pass 冒充完整结果。
>
> **测试教训**：shell wrapper 的 final status 必须在 `finally` 捕获，普通尾随语句会被 `return` 跳过；
> exclusive gate 必须用 session 私有 central-seam probe 记录 attempt/entry/max-active，不能用 named mutex
> 与 sleep 猜测进程是否重叠；handle leak 回归应在隔离 test process 中逐轮观察 cleanup/drop 后趋势，不能
> 等 30 秒 settle 后只看一个终值。

**结构**:Cargo workspace,十个 crate,到 core 为止主能力链保持单向，另有 `kloop-process-spawn` 作为 core/MCP/CLI/TUI 共用的无业务 child-creation gate；其上两个平级前端 + 三个依赖驱动旁支(详见 `rust/DESIGN.md` Layout 节):
`kloop-protocol`(零依赖线格式)← `kloop-provider`(适配缝,独占 reqwest)← `kloop-core`(agent 本体,无网络)← {`kloop-tui`(ratatui 前端,独占终端), `kloop-server`(多会话 JSON-RPC 前端)} ← `kloop`(cli,解析参数后分发);`kloop-mcp`(MCP wire)和 `kloop-web`(Web 网络操作)由 cli 胶合到 core 的 ToolSource 缝;`kloop-codemode`(QuickJS)由 core 通过 HostBridge 驱动。

**能力**(全部真实 API 验证过,除注明):
- 5 个原始赌注:append-only 历史 + 录入时 offload(>8000 字符落盘 + 指针 + read_offloaded 回读)、tool_use 有无判续跑、按入参动态并发(连续安全调用并发批)、`run_agent` 子 agent 递归复用 run_turn(深度限 1)、provider 适配缝(Anthropic SSE / OpenAI-compat / Mock)。
- 压缩双防线:predictive(采样前预判 当前+增长预留 是否爆窗,增长 = min(输出上限,20k)+15k,**窗口≤预留时跳过**)+ reactive(溢出错误 downcast OverflowError,每 turn 压缩一次重试)。压缩 = 模型写交接摘要 + 保留约 2k token 近期原文,边界绝不切开 tool_use/tool_result 对,失败不动历史。
- 恢复语义:流式重试 10 次(指数退避 + 0–249ms 抖动,单次等待封顶 60s)、摘要请求独立保留 3 次、fallback 模型(KLOOP_FALLBACK_MODEL,每 turn 切一次)、截断续跑(stop_reason=max_tokens/length 且无 tool_use 时注入续跑提示,限 3 次;这是 stop_reason 的唯一合法用途)、中断孤儿修补、EndReason 四态。**sampling round 默认不限**(对齐 codex 的无计数 turn loop):主 agent/task/fork skill 都自然跑到完成/中断/错误;`Config.max_rounds: Option<usize>` 只由 headless `--max-rounds` 或显式 `run_agent.max_rounds` 设置,保留 MaxRounds 终态作 caller guardrail。
- token 状态分两层：context estimate 继续用最后一次 provider usage `total()` 锚点 + 后续消息 chars/4，resume/fork/compaction 后锚点失效；durable provider ledger 则逐条保留 validated terminal sampling 与 accepted compaction 的四分类、实际 model/operation，append-only 写 rollout，resume/fork/clear 按 transcript 历史语义恢复。`/cost` 展示两层但不把四分类伪装成 billable total。
- 权限门(`core/src/permissions.rs` + `core/src/permissions/{rule,policy,facts,describe}.rs` + `core/src/shell.rs`)：父模块保留完整管线与公开门面，四个子模块分别负责规则、策略状态、调用事实、审批记忆载荷与文案。global deny → sensitive-read hard block → plan → bypass → safety → global ask → session scheduler controls → sandbox auto-allow → readonly → contained writes → project allow → `(PermissionSession, WorkspaceId)` cache → approval。bypass 跳过全部工具审批，deny 与敏感读取硬拦截仍优先，普通调用保留已配置的 OS 沙箱。
  deny/ask 来自 immutable `GlobalPermissionPolicy`；durable allow 来自 shared `ProjectPermissionPolicy`；mode/pre-plan/approver/cache 属于 `PermissionSession`。Bash 用 tree-sitter-bash word-only 白名单遍历；子 shell/文件重定向/替换/赋值 → Opaque，不能靠解析或 allow 规则自动放行，但沙箱、bypass 与逐字批准的会话记忆可放行；`bash -c` 递归解包，deny/危险匹配前剥 wrapper，只读分类器审查选项。
  全局 `~/.kloop/config.toml` `[permissions]` 只收 deny/ask，`KLOOP_DENY`/`KLOOP_ASK` 作进程覆盖；project allow 位于用户私有 `~/.kloop/projects/v1/<ProjectId>/permissions.json`。legacy `[permissions].allow` 与非空 `KLOOP_ALLOW` 启动即拒绝，不迁移。CLI 统一 `--permission-mode manual|bypass|plan`，默认 manual；`--mock` 才是完全无门。
  询问只展示 request 广告的 scope：Once、当前 WorkspaceId 的会话批准、当前 ProjectId 的持久批准；opaque Bash 可逐字记到当前会话但不持久化，脱沙箱标志参与 key；sandbox escalation 有独立批准与会话 blanket consent；hazard、explicit ask、PowerShell 与 plan exit 只广告 Once。ProjectStore durable-first 发布，失败只让本 call Once 成功并报告未保存。共享子 agent 沿用 mode/cache，isolated worktree 用新 WorkspaceId partition，server thread 各有独立 PermissionSession。
  CLI plain 主 prompt 用 request-driven dedicated stdin thread，turn 内 approval/question 串行独占 stdin；Plan 80 的 session-lifetime SIGINT owner 只负责 Ctrl+C cancel→settle→exit。历史双轨真实 API 契约仍保留，本次 bypass 政策调整由回归测试与完整门禁验证。
- TUI(`crates/tui`,默认入口;`--plain` 保留裸 REPL（实现 `cli/src/plain.rs`、呈现与审批 `cli/src/ui.rs`）,`--mock` 仍走 plain 保持无交互验证命令可用):**inline viewport(plan 38 切片 0,推翻 plan 9 的全屏决策)**——`Viewport::Inline(满屏高)` + ratatui `scrolling-regions` feature,定稿 cell 溢出即 `insert_before` 落**终端原生 scrollback**(鼠标滚轮/选择/Cmd+F 直达历史,退役自维护滚动),viewport 底部对齐渲染未定稿尾部 + 状态行 + composer；**plan 43 修复满高 scroll-region 兼容性**：每批 `insert_before` 后 `Terminal::clear()` 重置当前 viewport + Ratatui back buffer，下一帧完整重画，原生 scrollback 不清。`App.cells` 语义变「未提交尾部」:`render::commit_count`(定稿前缀 + 硬 cap 兜背景 agent 卡死)决定提交几个、`App::drain_committed` 重基三张索引映射;`render::cell_lines` 单 cell 渲染(viewport 与 insert_before 共用,定稿前后一致)。输入改**专用 poll 线程**(`poll(200ms)+read` 送 tokio channel,取代 crossterm `EventStream`——它后台读持内部锁,与 resize 时 `get_cursor_position` 的 CPR 死锁;见教训 38)。弹层(confirm/fork picker)仍是 viewport 内居中模态,**零改**。真 key 双轨验收已过(切片 0:流式 / 工具行 ✓✗ / 审批 y-a-p-n 弹层 + y 放行 / Ctrl+C 中断 / resize 不花屏 / 60 消息 resume 溢出落 scrollback,PTY+pyte VT100 驱动;`--plain`/`--mock` 独立路径不受影响)。`ChannelUi` 同时实现 `Ui`+`Approver`,事件经 mpsc 进 UI 循环,审批走 oneshot 回传(sender 丢弃 = Deny);agent 在独立 tokio task 持有 History;`App` 纯状态机(delta 聚合、工具行 …/✓/✗、confirm VecDeque 排队、按键→Command);渲染纯函数(CJK 宽度 wrap/truncate、工具行折叠、y/a/p/n 居中弹层);delta 攒批重绘;panic hook 恢复终端。core 配套:`Ui` 加 `tool_start`/`tool_end` 默认方法(默认退化为 note,plain 零改动)。真 key 验收已过(双轨,方法与结果见 plan 9 完成记录)。`--resume` 重放旧会话进转录区(`cells_from_history`:工具行按 tool_result 配对还原 ✓/✗,孤儿 ✗)。**markdown 渲染(plan 38 切片 1,`crates/tui/src/markdown.rs` + `pulldown-cmark 0.13`,真 key 双轨 PTY 验收已过)**:助手消息走 markdown——标题(bold)/粗斜体删除线/行内 code(暗底)/有序无序列表(悬挂缩进)/引用块(`│` dim)/fenced 代码块(暗底矩形,**语法高亮 plan 38 切片 7 已做:`synoptic` 逐行 tokenize→token kind 映 styles.md 安全色叠 CODE_BG,keyword magenta/string green/comment dim/结构 cyan,未知语言/裸围栏不高亮**,关键决定 2)/**box-drawing 表格**(`┌┬┐├┼┤└┴┘`+列宽自适应+对齐+表头 bold);自带 CJK 宽度感知 word-wrap;SoftBreak→空格(CommonMark reflow)。流式用移植自 claw 的 `find_stream_safe_boundary`(空行/围栏闭合定边界)纯函数切:stable 前缀走 markdown、forming 尾走裸文本不 reflow,`normalize_nested_fences` 防嵌套围栏误闭合。`cell_lines` 的 Assistant 走封口渲染 `markdown_lines`;draw 专用 `visible_transcript` 对流式末 cell(`App::streaming_assistant()`,唯一 live/sealed 判定点)特判走 `assistant_stream_lines`(见教训 39)。**人类可读工具行 + 输出预览(plan 38 切片 2,`crates/tui/src/toolrow.rs`,真 key 双轨 PTY 验收已过)**:`Ui::tool_start` 加 `input: &Value`、`tool_end` 加 `output: &str`(其它前端只加忽略参数,只 TUI 用;`run_one` 传全 input + `content.as_text()` 有界 4000 字符传输);`Cell::Tool` 加 `input`(全 JSON)+`output: Option<String>`。`toolrow` 纯函数按工具名 → `● Verb detail`(Bash `$ cmd`/Read path/Write `path (N lines)`/Edit path+`- old`/`+ new` 一行 diff/Grep `pat in scope`/Glob/Fetch/Search/MCP 原名…),status bullet `●`(running,切片 6 由黄改**青**)/`✓`(绿)/`✗`(红),结果 `└ ` gutter 双限截断预览(5 行/400 字 + `… full result in session`,失败红),`clean()` 把 read_file `{n}\t{line}` 的制表符转空格(ratatui 里 tab 宽 0 会错位,真终端亦然)。`cells_from_history` 按 tool_use↔result 配对回填 status+预览。**多行 composer(plan 38 切片 3,`crates/tui/src/composer.rs`,真 key 双轨 PTY 验收已过)**:`Composer` 替换单行 `input`/`cursor`——`Shift/Alt+Enter`+`Ctrl+J` 换行、逻辑行光标移动(goal_col 保列)、首/末行 ↑↓ 切**输入历史**(否则移动光标)、大段粘贴(≥400 字/≥5 行)→ `[Pasted #k: N chars]` 占位 submit 展开、图片路径粘贴 → `📎` 附件随 turn 送达(plan 242 起改为正文里的 `[Image #N]` 原子;`load_image_paste` 复用 `kloop_core::image::image_block_from_bytes`,无新 seam)、`› ` 提示符 + 空态 dim 占位串、动态高度(`MAX_ROWS=8` 窗口)+ CJK 感知 `view`。`lib.rs` 开 `EnableBracketedPaste` 收 `Event::Paste`;图片经 App `submit_images` 字段(ContentBlock 非 Eq 不能上 Command)被 loop 取塞 `Turn.images`,worker 合并 `--image` 的 pending_images 建 `user_with_blocks`。**OS 剪贴板取图(`Ctrl+V`/`Alt+V`,`crates/tui/src/clipboard.rs`,`arboard`+`png`,真 key 双轨端到端验收已过——osascript 塞图 + PTY `\x16` → `📎` 附件 → 模型答 YES)**:兼容文件列表(Finder,复用 `image_block_from_bytes`)+ RGBA(截图/浏览器,`png` 编码);读剪贴板是副作用 → `on_key` 纯返回 `Command::PasteClipboardImage`,`ui_loop` 执行。终端 Cmd+V 留给文本粘贴,故用独立键(cc/codex 同款)。**补全菜单(plan 38 切片 4,`crates/tui/src/menu.rs` + `crates/core/src/fs_complete.rs`,真 key 双轨 PTY 验收已过)**:行首 `/` 弹斜杠命令菜单(名 + 描述,来源 BUILTINS + skills/commands = `commands::run` 同一集)、任意位 `@` 弹文件菜单(`complete_files` 复用 `ignore` 族走 gitignore + 跳 VCS,basename 前缀>子串>路径子串>散列子序列打分排序,只文件、`SCAN_CAP=4000`/`cap=50`)。`detect_trigger(text,cursor,allow_slash)` 取光标回扫的当前 token 判 `/`(仅首位)/`@`(任意位),`allow_slash=!running`(turn 中 `/` 是 steering,压制斜杠菜单)。菜单浮在 composer 上规则正上方(`Clear` 叠加、向上生长)、选中行整行 `REVERSED`(主题安全,同 fork picker)、窗口 `MENU_ROWS=8`。`on_key` 顶部(confirm/fork 之后)捕获 `↑↓`/`Ctrl+P/N` 移光标、`Tab/Enter` **补全不提交**、`Esc` 关菜单、其它键放行编辑 composer 后 `after_edit` 重算;文件搜是 IO → `Command::SearchFiles` 让 loop `spawn_blocking` 跑(await 内联,composer 未变、本帧即显、无竞态)+ `set_file_results` 陈旧守卫;accept 用 composer 新增 `replace_token`(回扫替换当前 token + 尾空格)。同一刻至多一菜单,confirm/fork 优先;`fs_complete` 放 core 因 `ignore` 依赖已在此。**动画状态行 + HUD + 按需渲染(plan 38 切片 5,`crates/tui/src/anim.rs`,真 key 双轨 PTY 验收已过)**:running 时 composer 上方活动行 = 盲文 spinner + shimmer 光带动词 `Working` + `({elapsed} · esc to interrupt)`(`anim` 纯函数:`spinner_glyph`/`shimmer_spans` 亮度光带主题安全/`format_elapsed`/`reduced_motion` 读 `KLOOP_NO_ANIM`|`TERM=dumb`;`STEP_MS=100` 兼相位步长与帧节奏)。footer `footer_line(app,width)` 左 `[mode]`+键位、右系统状态 `model · N% ctx`(窄行放不下则省)——context 复用 usage 记账:`AgentEvent::Usage(u64)` worker 每 turn 后发 `estimated_tokens`,model/window `App::with_context` 从 cfg 播种。thinking `Cell::Thinking{text,seconds}`:live(`visible_transcript` 特判流式末 cell)`∗ Thinking… (Xs)`、sealed `∗ Thought for Xs`,替 `∴ 末行预览`。**计时在 loop、App 纯**:`ui_loop` 持 `turn_started`/`thinking_started: Instant`(turn 钟随 `app.running`、thinking 钟按 `streaming_thinking()` 开关转换起停+关闭 `seal_thinking`),每帧构 `render::Hud` 喂 `draw`。**按需渲染 = tokio select 卫词**:新增 `_ = sleep(tick_ms), if animating` 分支(`animating=running&&无弹层`),idle 禁用→只跑 turn 时定时唤醒推进动画,idle 阻塞零 CPU(不必自研 FrameRequester)。**会话头 + 配色体系 + diff 统计(plan 38 切片 6,真 key 双轨 PTY 验收已过)**:开场 `Cell::SessionHeader{model,cwd,branch,mode}` = 圆角框 `╭─╮│╰╯`(`render::session_header_lines` 纯:标题 `>_ kloop` bold brand、dim label 列 + 值、按内容自适应宽 `MAX_W=72`、off-repo 省 branch),`lib.rs run()` 构造(`display_cwd` 缩 `$HOME`→`~`、`git_branch` best-effort `rev-parse --abbrev-ref HEAD`、mode 取 `permissions.mode().label()`;git/env 副作用留 run()、渲染纯)、`insert(0)` 作首 cell 随转录溢出落 scrollback。**配色语义切法**:鲜明青蓝 `#4fb3c8`(`const BRAND`,2026-07-24 用户在并排预览中改定)= kloop 在场(会话头、running spinner、footer mode 徽标),cyan = 用户·状态·选中(composer `›`、user `>`、running 工具/子 agent `●`/`…`、Task in-progress `◼`、审批 y/a/p/n 动作条、菜单选中),green/red = 成功·新增 / 错误·删除,dim = 次要(Task pending `◻`);**清掉所有 yellow/DarkGray 前景**。**diff `+N -M` 统计**:`render::diff_stats_line` 数 preview 里 `+`/`-` 开头行(green/red),插在 confirm popup 描述与 diff 体之间(无 diff 行则不出);只在 TUI 渲染层加,不动 core `diff.rs` 线格式(plain/server preview 字节不变)。**代码块语法高亮(plan 38 切片 7,真 key 双轨 PTY 验收已过)**:`markdown.rs` 加 `synoptic 2.2.9`(纯 Rust);fenced 块按 `lang_to_ext`(`rust`→`rs` 等,未知/裸围栏→None 不高亮)`from_extension` 逐行 `run`+`line` tokenize,`token_style` 映 styles.md 安全色(keyword/boolean→magenta、string→green、comment→dim、digit/function/struct/type/…→cyan、其余 default)叠 `base=bg(CODE_BG)`,新 `hard_wrap_chars`+`pad_chars` 出矩形。流式：未闭合围栏走 forming 尾裸文本、闭合后才高亮(安全边界缓冲天然隔离)。**diff 语法高亮有意不做**(审批 +/- 整行色是首要信号、叠语法 fg 打架,且需把语言穿进 core preview)。
- **Todo 列表 TUI 实时投影（Plan 74，经 187/188 改写）**：`App` 只持 `TodoRegistry` revisioned full snapshot 的只读副本；`TodoUpdated` 不建 Cell、不封 assistant/thinking stream，也不进入 native scrollback。live chrome 固定在 activity 与 composer 顶线之间，`in_progress/pending/completed` 分别用 `◼/◻/✔`，completed 最多 3 条、panel 硬顶 8 行并准确汇总折叠数。**plan 187 删掉了 blocked pending 的 blocker 标注与它那一组独立排序**（依赖图没了），**plan 188 把写入面收成一个 `todo_write` 整表覆盖**：同表重写不推进 revision、不发 snapshot，所以模型每轮重述同一张表不会让面板闪。`Ctrl+T` 只切显隐；turn/steer/fork 保留列表与偏好，confirm/question/completion/fork overlay 临时隐藏。draw 与 overflow commit 共用同一高度预算；plain 不打印 checklist，server/headless 不增加 notification/native item/public wire。
- **TUI terminal correctness（Plan 76 + Plan 82）**：Plan 38 的 char-index/logical-row/字符串 placeholder 实现已由当前契约替代。document cursor、completion target、layout source、paste atom 全部使用 strong UTF-8 byte range，编辑只落 extended-grapheme boundary；Unicode scalar、grapheme、display column、visual row 不可互换。`ComposerLayout` 是 view/navigation/composer height 的唯一 visual-row 真值，exact-width EOL 是下一 visual row且超窄 frame clamp cursor；event loop 先完成 Ratatui draw/autoresize，再 capture physical size 并 pin backend `size()`，confirmation、commit/drain、强制 repaint 全部使用同一 geometry，事务中 resize 留给下一 frame，key 使用 final frame geometry。paste label 只是 stable atom projection，submit/history/draft/steer 按 range 精确展开一次且 atom 边界可继续粘贴；bracketed-paste 的 `@` completion 命令不丢；typed Attachment 保持 image-only/fresh-turn/steer 语义。Plan 82 后 Unix terminal lifecycle best-effort Push/Pop `DISAMBIGUATE_ESCAPE_CODES`，让支持且透传 CSI-u 的 terminal 将 Shift+Enter 交付为 `Enter+SHIFT`；newline routing 高于 completion accept、低于 modal overlay。Unix-only dev PTY 启动真实 binary、回答 CPR、解析 ANSI/current viewport，并验证 CSI-u 多行 payload，但不是 production PTY/`write_stdin`，也不证明 native scrollback、所有物理 terminal/multiplexer 或 Windows ConPTY。
- server 模式(`crates/server`：根门面与分发表、`dto.rs` / `params.rs` / `worker.rs` / `thread_ui.rs`、`methods/{threads,query,turn}.rs`；cli `app-server`/`--serve`;**plan 39 切片 1 已把 wire 换成 kloop 原生协议**,plan 12 自创协议连根删):**标准 JSON-RPC 2.0**(每信封带 `"jsonrpc":"2.0"`,一行一 JSON),**wire 上的名字以 `rust/DESIGN.md` 与 `app-server --mock` 的实际输出为准**——JSON key 与枚举值全是 snake_case(教训 173),下面凡是早于那次统一的 plan 完成记录里出现的 camelCase(`threadId`、`toolCall`、`acceptForSession` 之类)都是当时的写法,不是现在的 wire。`initialize` 握手带 exact `PROTOCOL_VERSION="1.0"`(plan 92 曾升到 2.0,2026-09-23 用户定"不考虑兼容、不升版本号"后改回 1.0,wire 原位演进;不匹配 `INVALID_PARAMS` 硬报错)+ 结构化 `capabilities{streaming,subagents,mcp,images,questions,approvals:{scopes:[once,workspace_session,project]},threads:{list,read,resume,fork},events:{sequence,snapshot,sync},providers:{catalog,switch},config:{read},skills:{list},mcp_servers:{status}}` gate 其余方法;方法 `thread/start|resume|fork|list`(返 `{thread:{id}}`)、`turn/start`(返 `{turn:{id}}`,数字 turn id 每 thread 从 1)、`turn/steer`(返 `{turn_id}`;plan 198 加可选 `expected_turn_id`)、`turn/interrupt`;`input` 收 string 或 content-part 数组(image 走 `user_with_blocks`)。**事件 = core `Event` 经共享 `wire::project_event` 投影**(server 与 headless `--json` 同一函数,"一套词汇两前端"):`turn/started`→`item/started|delta|completed{item.type∈assistant_message/reasoning/tool_call/sub_agent}`(tool 双发都带全 `input`,`output`/`agent` present 才出)→`thread/token_usage/updated`→`turn/completed{turn:{id,status,error?}}`;`note`/`thread/cwd/updated`/`thread/background_task/updated`(session-scoped、无 `turn_id`)/`thread/agent_message/updated`/`thread/scheduler/updated`/`system`/`thread/cleared` 照旧语义。审批 = reverse request `approval/request{thread_id,turn_id,kind:command|file_change|plan,description,preview?,remember_rules?,approval_scopes}`（server id 数字、自己计数空间；不投影 ProjectId/store path/policy/rules/revision），回 `{decision:accept|accept_for_session|accept_for_project|decline}`；core 复核返回 scope 必须在 request 广告集合内，旧的 always 类取值/missing/unknown/cancel/late/EOF/disconnect 全部 decline。每 thread 独立 task 持 History(与 tui/plain 共用 `.kloop/sessions/`,会话可互换)+ 独立 PermissionSession(mode/cache/approver/background registries)；同 ProjectId 只经 ProjectPolicyRegistry 共享 durable policy。`app-server` 位置子命令(main 早分支把首 token 改写 `--serve`)+ `--serve` 别名;`app-server --mock` 全协议演示。坑(plan 12 留存):同秒双 `thread/start` id 相撞(rollout 懒创建),修法 = 选定 id 立即建空文件占位。**真 key anthropic 轨冒烟已过**(经代理真采样:握手/thread/turn/item 流/tokenUsage/turn 括号全对,审批 reverse request accept→写入、decline→failed+文件不存在双路径,sandbox auto-allow 联动仍生效)。**plan 39 切片 4** 加安全 allowlist `config/read`、metadata-only `skills/list`、不可变 startup `mcp_server_status/list`(当时还有 `model/list`,plan 92 删掉、由 `provider/catalog/read` 取代)；config/skills 支持 canonical cwd 或 `thread_id` scope，未知参数/双 selector fail-closed。MCP unavailable 仍可见但响应与 stderr 都不带原始错误链；`--mock` 的 read callback 同样 hermetic。
- 桌面前端原生适配(plan 39 切片 2 起步，Plan 63 于2026-08-06在native protocol 1.0内原位采用scoped approval)：`桌面前端仓库` 专用 `kloop` 分支/独立 worktree；Tauri worker exact校验JSON-RPC 2.0 envelope、native protocol 1.0 initialize response、通知与reverse request，审批 payload 必填字段和 scope 枚举/去重严格校验，malformed/无 owner/pending 注册失败/emit 失败均立即 `decline`。前端只渲染服务器广告的 Once / WorkspaceSession / Project 操作，Project 回 `acceptForProject`，旧 `acceptAlways` 不可达；worker 只允许 `accept|acceptForSession|acceptForProject|decline`。其余 plan 39 read-only surfaces 与 capability gate 继续沿用原实现。app kloop 分支按用户明确授权跳过 Codex SSO/LoginDialog/AccessGuard/skill-env,凭证来自启动环境/全局 `~/.kloop/config.toml`。延期的 history/model/config/skills/MCP/goal/plan/review/compact/automation/artifact/account 在 UI + TS API + Rust scheduler 三层 gate,不会偷发旧 RPC；server 重启本切片要求新会话。kloop `thread/start` 已按每 thread canonical cwd 重建项目上下文、skills、权限/沙箱 cwd anchor,绝不改进程 cwd；provider/runtime policy/MCP 连接与 session roots 仍进程共享。真 Tauri Eval Mode 已用真实 kloop 跑通 completed,approval request 正确落 `needs_interaction`;真协议另过首/二轮、tool、decline、image、双 cwd 文件隔离。合并 main 后把旧 Codex/v2 测试按 capability 契约分流,不启测试专用 override、不恢复旧 RPC；最终 app 全量 Bun **885 pass / 52 capability skips / 0 fail**(937 tests / 130 files),typecheck/build、Rust fmt/clippy(-D warnings)/**227 tests** 全绿；既有 `codex` gitlink 仍保持 unstaged。**切片 4 Desktop** 开 `models/configRead/skillsRead/mcpRead`、继续关 `configuration/skills/mcp` mutation umbrella；native DTO 只在 `src/kloop/readSurfaces.ts` 翻成旧 view model。模型菜单只对空 thread 可选且隐藏 reasoning；composer 项目 skill 选择替换成原生 `/name `；connector 页展示 MCP startup state/tools/message 但隐藏 add/edit/toggle/delete。worker initialize 硬校验四组 read capability，TS API mutation 在 invoke 前 reject；Rust personalization command 同样 hard gate，safe `config/read` 不复用为旧偏好 DTO，加载失败时全部 personalization 控件禁用且错误可见。
- MCP 客户端(plan 10;`crates/mcp` + CLI 的 `mcp.rs` 启动门面与 `mcp/{config,lifecycle,tools,resources}.rs` + core 的 `ToolSource` 缝;真 key 双轨闭环验收已过,见 plan 10 完成记录):stdio 换行分隔 JSON-RPC(**不是** LSP Content-Length;claw-code 的分帧是错的别抄)。握手 = `initialize`(protocolVersion 2025-06-18,capabilities `{}`)→ **必发** `notifications/initialized` → `tools/list`(跟 `nextCursor` 翻页,description 截 2048)。命名 `{server}__{tool}`,非 `[A-Za-z0-9_]` 一律折成 `_`(比 cc 严:`-` 也折,因为权限规则语法只收 alnum+`_`,"p" 持久化的规则必须能解析回来),超 64 字符跳过。`tools/call` 发**原始**工具名(前缀名只是客户端路由标签);结果 content 数组拍平成文本,**图内容块(`{type:image,data,mimeType}`,mime ∈ png/jpeg/gif/webp)由 `content_blocks` 抬成 canonical `ContentBlock::Image` 让模型看得见**(plan 29 片 2 续;非图/unsupported mime 仍降级 `[image:…]`/`[audio:…]` 文本标签),`isError:true` → is_error tool_result。ToolDef name/description 已改 String(protocol)。core 缝:`Config.tool_sources: Vec<Arc<dyn ToolSource>>`,`all_tool_defs` 合并(撞名跳过后者),`tool_merge_warnings` 给 cli 启动时打警告(撞名 + >30 工具),`is_concurrency_safe` 第三参查 source 的 readonly 标注(默认串行);权限层零改动——未知工具名天然落"询问",记忆粒度=整工具名。配置 `[mcp.servers.<name>]`:`command`(argv 数组,必填)/`env`(叠加在继承环境上)/`readonly_tools`(原始工具名列表,只影响并发不影响权限;plan 172 从 `readonly` 改名——值是数组,旧名读着像开关)。生命周期:启动时连一次(--mock 不连),失败降级警告不阻塞,Config 共享进所有 server 线程与子 agent；进程级 `McpLifecycleOwner` 持有健康/刷新任务与传输，前端退出显式 shutdown/reap，Drop 只作错误路径的同步中止后备。子进程 stderr 接 null(TUI 独占终端)。超时:握手 30s(`npx -y` 每次启动都重查 registry,实测 13s+,10s 会误杀;两参考库也都是 30s)、tools/list 30s、tools/call 60s。deferred 工具 + tool_search 见 plan 16 条目。**plan 34 加远程传输(streamable HTTP,真 key 双轨验收已过——本地 Python HTTP MCP server bearer+session,两轨模型都连上 HTTP、调 tool、答对不可猜值)**:`McpClient` 抽 `Transport` trait(`request`/`notify`),stdio 收进 `StdioTransport`、新 `HttpTransport`(`crates/mcp/src/http.rs`,reqwest 直接进 mcp——core 不依赖 mcp、web/provider 已引 reqwest,协议层复用胜过在 cli 重实现)。HTTP:每请求一次 POST(`Accept: application/json, text/event-stream`),响应 `application/json` 直解 / `text/event-stream` 用本地 mini SseParser 流式读到匹配 id 的消息,通知(无 id)收 202 无体;`Mcp-Session-Id` 从响应头抓、后续全带,`MCP-Protocol-Version` 从 init result body 协商版本抓、后续全带。恢复最小面:退避 250ms/1s+终局(408/429/5xx 与瞬时网络错重试;401/403/其他 4xx 终局),**404+有 session → 重放存好的 initialize+notifications/initialized 一次再重试**(tokio::Mutex 串行 + 比对防惊群)。配置 `[mcp.servers.<name>]` 加 `url`(与 `command` 互斥/缺一即报错,untagged)+ `bearer_token`(**token 本身,写在 0600 的配置文件里;plan 172 起不再读环境变量名**)+ `http_headers`;stdio-only(`env`)/http-only(`url`/token/headers)交叉即报错;cli 在 connect 时把 token 解析成 `Authorization: Bearer`(缺变量报错不静默),reqwest 不入 cli(mcp 内部转 HeaderMap)。命名消毒/超时/readonly/权限默认询问零改动继承。**plan 34b 加远程 OAuth 2.1(授权码+PKCE+discovery,真 key 双轨验收已过——自建 stdlib Python OAuth MCP server,两轨模型都用存好的 token 连上、调 tool、答对不可猜值)**:协议原语手写在 `crates/mcp/src/oauth.rs`(只引 `sha2`+`getrandom` 两小 crate,reqwest 复用 mcp 内)——PKCE(32B verifier→sha256→base64url challenge,S256)+ CSRF state;两步 path-aware discovery(GET server URL 读 401 `WWW-Authenticate` 抠 `resource_metadata`,缺退 origin well-known → PRM 取 `authorization_servers[0]` → AS metadata,候选含 `/.well-known/x/<path>` 与 `/<path>/.well-known/x` 及 openid 变体);DCR(RFC 7591,public client `token_endpoint_auth_method:none`);手写 loopback 回调(`tokio::net::TcpListener` 绑 `127.0.0.1:0`,读一行 GET、校 state、回 200 HTML,~5min 超时);token 交换/refresh(带 `resource` RFC 8707 audience,`expires_in`→**绝对 `expires_at`**——存相对量重启判不了临期,两家都踩过)。`OAuthSession`(token 槽+`refresh_lock`+`on_update` persist 回调+`needs_relogin`):`bearer()` 临期主动刷、`refresh_after_401(used)` 401 兜底,共用 `refresh_if_current(stale)` 用「当前 access==失败的那个」去重把并发 401 惊群收敛成一次刷新;refresh 失败(invalid_grant)清+标记需重登。`HttpTransport` 加 `Option<Arc<OAuthSession>>` 注入 Bearer + 401→刷一次重放。cli 侧 `mcp_auth.rs`:`CredentialStore`(`~/.kloop/mcp-oauth.json`,0600+私有原子写,key=`name|hash16(sha256(url))`——url 变即失效,refresh 读改写回填)、`run_login`(子命令 `kloop mcp login <name>`,kloop 首个子命令,main 早分支;开浏览器 best-effort + URL 总打印)、`session_for`;config `[mcp.servers.<name>]` 加 `oauth_client_id`(预配则跳 DCR)/`oauth_scopes`(与 `bearer_token` 互斥);无静态 bearer 的 http server 走 OAuth,无 token 连接失败→降级警告带 `run: kloop mcp login <name>`,不阻塞启动。**分层铁律**:PKCE/discovery/token 的 wire 在 mcp、reqwest 不入 cli(`login` 内部建 client);存储/浏览器/TTY 副作用全在 cli——照 mcp crate「只说线协议」的既定切法。**挂账(可能性)**:keyring/加密后端 + 跨进程刷新文件锁、CIMD(SEP-991,URL-as-client_id,Anthropic 托管专属别抄)、XAA(SEP-990)、step-up 提权、手动粘贴回调(无浏览器降级)、固定端口/自定义 redirect_uri、动态头、后台自动重连、GET 开的 server→client SSE 流、旧版 SSE 传输、ws/sdk/claudeai-proxy、`required` 启动失败即退出、其它 grant(client_credentials/device code)。
- hooks(plan 11;`core/src/hooks.rs` + cli 的 `load_hooks`;真 key 双轨验收已过——两轨模型都调 `bash rm`,hook 阻断,模型收到理由后改口):六挂点外部命令钩子(pre_turn/post_turn/pre_tool/post_tool + **subagent_start/subagent_stop**,plan 17 片 5 加后两个),配置全局 `~/.kloop/config.toml` `[[hooks]]`(event/command argv/matcher/timeout_ms,matcher 只准工具事件、精确匹配工具名,未知键报错)。事件单行 JSON 走 stdin(event+session_id,工具事件加 tool_name/tool_input,post_tool 加 tool_result/is_error);退出码语义对齐 cc:0 放行、**2 在 pre_* 阻断**(阻断必须是显式信号),阻断理由走 stderr(空则退 stdout 再退 exit status;stdout 是注入通道、stderr 是理由通道),**其他一切非 0(含 post_* 上的 2)= malfunction,告警 + 放行**。pre_tool 阻断 → is_error tool_result `blocked by hook: …`(工具不执行、**权限门也不再问**——hook 跑在权限判定之前),pre_turn 阻断 → turn 不启动,EndReason::Error。放行 hook 的 stdout 以 `[{event} hook]\n…` user 消息注入历史(pre_turn 的在采样前,工具 hook 的经 ToolCtx.hook_context sink 回流,在该轮 tool_results 之后记录);超时(默认 10s)/spawn 失败 = 放行 + 告警(fail-open:权限门才是强制层;为 cc 写的 hook 脚本语义可直接搬来)。cc 的 stdout 结构化 JSON 协议(additionalContext/decision/updatedInput)、10 事件面、并行执行未抄,等有真实需求再加(裸文本注入可向后兼容升级成"合法 JSON 按协议解析")。同 event 多 hook 按配置序执行,首个阻断短路。`Config` 新增 `session_id`(cli 在 open_history 后/server 在建 thread 时打上;mock/测试为空)+ `hooks: Arc<Hooks>`,子 agent 克隆继承。--mock 不读配置不跑 hook。**plan 17 片 5 加子 agent 面(Option B,对齐两家分裂形状)**:① pre_tool/post_tool 加 `agent` 字段(`with_agent` 仅子 agent 非空插入,主 payload 逐字节不变——对齐两家"主 agent 省略 agent_id");② 独立 `subagent_start`/`subagent_stop`,子 agent(`agent_label` 非空)在 `run_turn` 走这两个**而非** pre_turn/post_turn(两家收敛:cc `subagentId?'SubagentStop':'Stop'`、codex "child turns run SubagentStop")。subagent_start 可 block(同 pre_turn),subagent_stop 只 context/带 `agent`+`agent_transcript_path`(片 3 子会话文件,`History::rollout_path`,in-memory 省略)+`last_assistant_message`(结果);字段名照抄两家,不抄父 transcript(session_id 已是父 id 可派生)/depth(两家都无)/agent_type matcher(记可能性)。`run_event` block 判定抽 `event.can_block()`(PreTurn|PreTool|SubagentStart)。**为何仍分裂而非 post_turn+agent 统一**:kloop 一子 agent=一 run_turn,post_turn 本可统一,但分裂能带子专属富 payload(transcript+result),通用 post_turn 塞不进;"主结束"与"某子结束"是想分挂的两件事——照两家分裂(教训 23)。真 key 验收:子 agent bash 的 pre_tool 带 agent=agent-1、主 agent task 调用无 agent 字段、subagent_stop 带子 transcript 路径+结果、post_turn 只主触发。
- 项目上下文(plan 13;`core/src/context.rs` 纯组装 + `cli/src/context.rs` IO;真 key 双轨验收已过——AGENTS.md 规则遵守、日期/分支/cwd 免工具直答):system = 基础指令 + 环境块(cwd/平台/UTC 日期/是否 git 仓库)+ git 快照(branch + status --short 截 1000 字节 + 最近 5 提交,标注开场快照);指令文件 AGENTS.md 为主、CLAUDE.md 兼容回退(同目录只取前者),分层 = 全局 `~/.kloop/` + 项目层(cwd 向上到 git 根,根→cwd 顺序,无 git 根只看 cwd),总预算 32KiB 截断+启动告警。**启动链指令不进 system 也不进 History**(跟 cc/codex);子目录 `AGENTS.md` 按需附在工具结果里进 History(plan 306):`Config.project_instructions` 在 `sample_with_retry` 处合成为每次请求的首条 user 消息,resume 自动刷新、压缩吃不掉,predictive 记账单独加其估算;压缩请求天然不带。子 agent 随 Config clone 继承;server 各 thread 共享一次组装;--mock hermetic 不读文件不跑 git。provider Mock 新增 `mock_recording` 请求记录器(测试断言请求形态的通用缝)。cc 的 @import/CLAUDE.local.md/rules 目录已由 plan 32 补上;子目录 `AGENTS.md` 懒加载由 plan 306 补上(只加载主文件,rules/local 仍在启动链)。
- 搜索工具(plan 14 第一片 + plan 49 parity pass;`core/src/tools/search.rs`;双轨真 key 验收过 plan 14,Plan 49 由 exact 2.1.220 fixture + paired golden 闭环):内置 `grep`/`glob` 只读工具,ripgrep 同源 crate 族纯库实现。grep 三种 output_mode(files_with_matches 默认 mtime 新→旧 / content `path:line:text` / count),支持 `context`/`-A/-B/-C`/`-o`/`-n`/`-i`/multiline、glob/type、numeric-or-string head_limit/offset（最大值 saturating,不 panic/回绕）,单文件 content 省路径；500 字符行裁剪 + UTF-8 安全 7k 模型文本上限。glob 空 pattern 列树、新→旧后精确取 100,字符截断后按实际展示路径报告 shown/remaining,program 仍收 100 项数组。grep 每个 candidate 先以 canonical parent FD + no-follow leaf 绑定 inode,original+resolved 一起过滤 deny/sensitive,再用 `search_reader` 搜 descriptor,不留 filter→path reopen 窗口；多 hard-link candidate 按不可安全分类的 inode alias 隐藏计数。两者尊重 .gitignore、搜 hidden、跳 VCS/binary、20s 后返部分结果,并在读前过滤 deny/sensitive 路径且报告 hidden count；这些比 CC broader visibility 更安全,matrix 标 intentional-diff。Read/Glob/Grep 并发安全。
- 文件工具（Plan 49 + Plan 61 corrective；`core/src/file_state.rs` + `file_io.rs` + `text_edit.rs` + `tools/fs.rs` + `tools/fs/`）：session-only observation 以规范化路径、stable file identity、内容/元数据版本、Read 覆盖范围和 adapter provenance 记忆，不进 rollout；只有最终成功且模型完整看见的 Read 建 existing mutation 资格，preview/失败/拒绝/取消不算。普通 Read/Edit raw 上限 5 MiB，lowercase notebook 为 10 MiB，approval whole-file preview 为 1 MiB；同一已打开对象做 metadata 预检、`cap+1` bounded read、读后版本复核，fingerprint/equality 用 chunked I/O，故显式 Write content 不受 5 MiB 限制。Read 文本仍是 7k 字符模型预算；CRLF 只在展示层逻辑化，Edit raw exact 优先、零命中才走共享 logical-LF fallback，未命中 raw bytes 保持不变。existing Write/Edit 仍须完整 fresh observation，在 keyed path lock 内以 parent capability/no-follow/stale final check/same-directory temp+sync/atomic rename/parent sync 提交；symlink/非普通目标、多 alias 不安全身份与 parent retarget 均 fail closed。新建 Write 可在审批后从冻结的最近既有 ancestor handle 逐段创建缺失父目录：Unix 走 `mkdirat/openat/renameat`，Windows 走 retained HANDLE、stable volume+file ID、reparse 拒绝、`NtCreateFile(RootDirectory)` 与 handle-relative rename；批准前零目录副作用，leaf race 不覆盖。Windows 失败时只逆序清理由本调用创建、identity 未变且仍为空的目录；Unix 无 portable atomic handle-bound `rmdir`，失败时保守遗留新建空目录，避免按名称误删替换对象。
- notebook 文件工具（Plan 57；`core/src/tools/notebook.rs` + `tools/fs.rs`）：小写 `.ipynb` 由 `read_file` 内部 adapter 呈现 cell，不新增独立 `NotebookRead`；markdown/code/raw 保持顺序与 ID，missing ID 只显示 `cell-N`，code output 的 text/image/text 使用 canonical content blocks，输入 10 MiB、文本 7k chars、最多 16 图/5 MiB，paging 明确拒绝。CC 精确目标名为 `NotebookEdit`；kloop model-visible 原生名统一为 snake_case `notebook_edit`，使用 strict `{notebook_path,new_source,cell_id?,cell_type?,edit_mode?}`，支持 replace/insert/delete；局部 `IndexMap` ordered AST 保 untouched property order/unknown fields、一空格缩进/无尾换行，nbformat 4.5+ 插入时生成 8-hex ID。只有完整、未截断的 cell-aware Read 建 notebook-qualified observation；普通 raw Read、Write/Edit 不授予/保留，失败清资格，成功刷新。mutation 全复用 parent FD/no-follow/keyed lock/freshness/temp+sync+renameat+parent sync；permission 用 `notebook_path` 原始+resolved path、cell-aware preview、AcceptEdits/Plan/deny/sensitive，worktree 使用 fresh FileState。LSP 证据门未闭合，不存在生产 LSP client，matrix 八维保留 unknown。
- 前台 bash(Plan 50 exact parity pass + Plan 62 process-tree；`core/src/tools/bash.rs` + `process_tree/` + `tools/mod.rs`):精确 2.1.220 fixture 锁定 schema/parser、stdout/stderr/空/非 UTF-8/非零/signal/大输出、stubborn timeout/cancel tree 与输入依赖并发。kloop 保留原生 `timeout_ms`/结果文案与更严格 permission/sandbox；stdout/stderr 两 pipe 同时 drain，每 fd 只保留 150k bytes，合并后 UTF-8 lossy 文本最多 30k 字符并报告省略量。启动时冻结 shell identity：普通 Unix 为 resolved POSIX sh、WSL 为 `/bin/bash`，原生 Windows 只接受完整 Git for Windows 布局的 `bin\bash.exe`。每次 spawn 都有强制 process-tree owner：Unix process group；Windows Job 在 root suspended 时 assign，成功后才 resume。timeout/cancel/normal leader exit 都先清整树、reap root、确认 empty，再有界收 pipe；dispatch 在审批/hook 取消时不 spawn，spawn 后则等 executor 清理完成再配对 interrupted result。CC 同类 stubborn command 会转后台或 abort 且 fixture 结果后 descendants 仍存活，因此 executor/output/lifecycle 为安全型 intentional-diff；Windows Job 不是 filesystem/network sandbox。Plan 51 已完成显式后台终态通知/回灌与 session 清理，自动后台化/stall/逐事件 Monitor 继续不做。
- 后台 bash(plan 14 第三片 + Plan 51 lifecycle + Plan 62 process-tree;`core/src/tools/bash.rs` + `core/src/tools/bash/background.rs`;双轨真 key 基础验收已过,exact 2.1.220 success/failure notification fixture 已固定):`bash {background:true}`(后台忽略 timeout_ms),stdout/stderr 在 fd 层交织直写 `.kloop/offload/bg-N.out`,立即返回 ID + 输出文件路径;`bash_output`(block=true 默认阻塞到完成,上限 600s;状态 + 尾部 30k bytes)与 `stop_bash`(终止整个 Unix group/Windows Job)保留。Plan 51 后 `BackgroundShells` 具 closed registry + `Running→Stopping/Finishing→Exited/Killed/Failed` 原子终态:spawn+登记同一临界区,kill/watchdog/natural exit 只有 `begin_finish→publish→complete_finish` 胜者发一次 `Event::BackgroundTaskUpdated`;终态把 status/summary/output pointer 作为 `InboxItem::ShellResult` 在下一 sampling step 交付,不重复塞命令正文。activity 用 `watch` generation 防 lost wakeup;session shutdown 标 closed、拒新 spawn、cooperative cancel 后 deadline 显式 terminate tree/reap direct child，并在任何已授权的 worktree teardown 前等 monitor 收尾；Drop 同样显式 terminate，不依赖最后一个 controller handle close。事件是 session-scoped、无 turn owner,server/headless 投影 `thread/background_task/updated` 不带 `turn_id`,TUI note + idle autowake;plain/server 下一 turn drain。两套 registry 仍不合并:shell 是输出文件型,agent/program/workflow 是结果回灌型,只共享外部 lifecycle DTO。权限/sandbox 与前台一致;interrupt 不杀后台。自动后台化、stall detection 和 CC 的逐 stdout line/WebSocket frame Monitor 不抄。
- 原生 Windows PowerShell（✅ Plan 62；`core/src/tools/powershell.rs` + `shell_programs.rs` + `permissions.rs`）：仅 Windows 且 foreground-only，标准 discovery 优先最高 PowerShell 7、后退 Windows PowerShell 5.1；固定 `-NoLogo -NoProfile -NonInteractive -EncodedCommand <UTF-16LE base64>`，无临时 ps1/Invoke-Expression/ExecutionPolicy bypass，原脚本留在 hook/permission/Event/history/TUI。共享 bounded output、credential env scrub、timeout/cancel 与 Job cleanup，不进 BackgroundShells。MSIX descendant 由 debug-event gate 在首线程继续前复核并装入固定 containment Job 集，失败即整组终止；7.6.4 与 5.1 原生 no-survivor 已过。`PowerShellOpaque` 永不调用 Bash AST：plan 直接拒绝，manual 每次问或匹配 whole-tool allow，bypass 免审批，恒串行；approval request 只广告 Once，不能写 WorkspaceSession cache 或 ProjectStore。Global deny 始终有效，ask 在 manual 下优先，prefix rule 拒绝；敏感 Windows 路径原文匹配在 manual 下强制确认，bypass 跳过。Windows filesystem/network sandbox、PowerShell background/PTY/stdin/session 均未实现。
- web 工具(plan 14 第二片 + plan 44 + **Plan 55 exact parity pass**;`core/src/tools/web.rs` + `crates/web` + `cli/src/web.rs`;基础真 key 双轨验收已过):agent-facing 契约归 core、网络归 `kloop-web`、CLI 以静态 `ToolSource` 绑定。`web_fetch {url}` 是严格 url-only 纯抓取:拒未知字段、http→https、拒内嵌凭据/URL>2000、每跳 SSRF/DNS 守卫(环回/私网/link-local/CGNAT/元数据段)、同 site redirect≤5、跨 host 只报告、5 MiB 下载 + 50k 字符上限、HTML→text；下载/文本双截断各自报告。它不接收后忽略 CC 的必填 `prompt`，prompt+小模型处理/15 分钟 cache/turndown/preapproved 表明确 intentional-diff。`web_search {query,allowed_domains?,blocked_domains?}` strict query≥2、allow/block 互斥、只留合法 HTTP(S) URL，domain 用 exact host/子域边界且 blocked 兜底否决；provider JSON≤5 MiB、模型文本≤50k、内部固定 5 结果。backend 仍 Tavily 默认/Brave 可选，**key 只来自 `[web].api_key`**（plan 171：不再读 `TAVILY_API_KEY`/`BRAVE_API_KEY`，凭据与 provider 的 `auth_header` 一样只住在那一个 0600 配置文件里；`WebConfig` 因此撤掉 derive Debug 改手写 redact），未知 provider 不注册并警告、缺 key 静默不注册，故 registration intentional-diff；两工具 readonly 进并发批，外部工具权限仍 manual ask。Plan 55 exact 证据证明 CC WebSearch 本地 side-query success/empty/error，但 CC WebFetch transport 与 true remote cloud lifecycle 继续 unknown。
- provider 打磨(plan 15;三片提交 56efa17/dcefac7/6c3adf8,调研沉淀在 plan 文件):
  - **prompt caching**(Anthropic,默认开,`KLOOP_CACHE=off` 逃生口):三断点——tools 末尾(工具集比含日期/git 快照的 system 稳定,重启换 system 时 tools 前缀仍命中)+ system 末块 + 最后一条 message 末块(逐轮后挪,旧断点仍是读取点;跳过 thinking 块)。cache_control 是传输细节,只在 anthropic 适配器序列化时注入,protocol/rollout 零改动。`Usage` 四字段(input/output/cache_read/cache_creation),`total()`=上下文大小(缓存 token 仍占窗口,cc 公式),锚点数学不变;openai 轨 `prompt_tokens_details.cached_tokens` 拆出 cache_read 并从 input 扣减防双计。真 key 验收:同前缀复跑 cache_read=14450 全量命中。**排查 cache miss 先复跑**:缓存条目可读性有传播延迟(首跑第二轮 miss、复跑全中),别先怀疑断点位置。
  - **thinking 块**:protocol `Thinking{thinking,signature}`/`RedactedThinking{data}` + `StreamEvent::ThinkingDelta`。现役模型(sonnet-5 系)`budget_tokens` 已 400、省略 thinking 字段即 adaptive 开、`display` 默认 omitted(块是空文本+signature)——**透传保真是正确性问题**:同模型回放必须原样(空文本也保);缓存断点不打 thinking。默认不发 thinking 字段,`KLOOP_THINKING=off|adaptive|<budget>`(budget 仅遗留模型,max_tokens 抬高 budget 而非夹紧,predictive growth 在该模式低估 budget 量,已接受)。openai 轨入站 `reasoning_content`/`reasoning`→Thinking(无 signature),出站一律剥离。UI:plain 灰字流式、TUI Thinking cell(灰斜体折叠为最近一行预览)、resume 重放非空 thinking;server 暂不转发 thinking delta;压缩摘要请求丢弃 thinking delta;子 agent 不外流(教训 3)。真 key 验收:sonnet-5 adaptive 多步任务产块、二轮回带无 400、rollout/resume 正常。
  - **Responses API**(`provider/src/responses.rs`,`KLOOP_PROVIDER=openai-responses`,复用 OPENAI_*):codex 形态无状态交换——`store:false`+`include:["reasoning.encrypted_content"]`,加密 blob 存 `Thinking.signature` 回放(gpt-5 系 function_call 缺 reasoning 配对会 400;signature 空的 thinking 丢弃不回放)。SSE:完整 item 随 `output_item.done` 整块到达(delta 只是 UI 流);`incomplete(max_output_tokens)`→stop_reason "length" 接续跑;usage 在 `completed`,cached 同 openai 轨扣减。`KLOOP_EFFORT` 发 `reasoning:{effort,summary:auto}`——**不发该字段部分后端根本不产 reasoning item(实测)**,它同时是 reasoning 捕获开关。真 key:KLOOP_EFFORT=high 下 kloop 全链路走通——收割真实 Fernet 密文(4812 字符)进 signature、二轮翻译回 reasoning item 回放被接受、summary 文本可显示、落盘齐全;**挂账(收窄):服务端"真解密校验回放/缺配对 400"仍未验证,销账需官方 api.openai.com key**——现有代理(ChatGPT Codex 后端,端点事实见 memory `reference-codex-proxy-endpoint` 与 plan 15 尾注)对任何形状的回放都返 200(密文不送解密),两条回放契约在它身上验证不了;它的另一 quirk 是完整 reasoning 字段只在流式 `output_item.done` 出现(聚合体剥密文),kloop 收割点恰是 output_item.done,不受影响。
- deferred 工具 + tool_search(plan 16;`core/src/tools/tool_search.rs` + mod.rs 拆分;真 key 双轨验收已过):总工具数(depth-0 视角)超 `defer_threshold`(默认 30,`KLOOP_DEFER_THRESHOLD` 覆盖)时 MCP 工具 defs 不发,请求 = 内置 + `tool_search` + `call_tool`,deferred 名单并入首条合成 user 上下文(plan 13 缝)。**形态是 cc 现行 harness 的第三形态**(缓存友好 + 直调兼得):defs 数组与注入名单不因 unlock 改变，dynamic source refresh 只在下一 sampling round 重建,tool_search(`select:` 精确/关键词,名字 10 分描述 2 分)把完整定义放进 tool_result；**Plan 87 已将旧的 generation-only `Config.unlocked_tools` 替换为 capability receipt**，绑定 source owner/generation、effective workspace/worktree epoch、permission epoch 与 agent authority，子 agent/fresh resume/fork 不继承，同名 schema refresh 与跨 scope reuse 都失效;解锁只开 run_one 顶部的分发门(在 hooks/权限**之前**),未解锁直调报错引导且不解锁。`call_tool {tool_name, params}` 是弱模型兜底——gpt-5.4-mini 拒绝对未声明名字发 tool_use(sonnet-5 无碍),信封在 dispatch_tools 入口拆包,权限/hooks/并发/UI 全见真名,history 保留信封原样。权限记忆粒度不变；Plan 87 后 tool_search 是 receipt publication 的顺序 barrier，同一 assistant response 内 search→call 按请求顺序确定执行，不再并发竞态；阈值内行为与旧版逐字节相同。未做(记为可能性):per-server pin、per-turn 解锁、cc 的 TF-IDF 打分；**plan 54 已补**大小写无关 exact/select 去重、`+required` term、严格 `max_results`、generation-bound dispatch 与 `call_tool` race guard。
- 并行子 agent(plan 17 切片 1+4;`tools/subagent.rs` + Ui trait + 三前端;真 key 双轨验收已过——两轨模型一次响应发两个 run_agent 均真并行,gpt-5.4-mini 自发加 max_rounds:1):`is_concurrency_safe` 对 `run_agent` 恒 true,连续 run_agent 进现有并发批(join_all 无上限;cc 是 10,暂不设),结果按 tool_use_id 配对回请求序,单个失败不拖批。`Config.agent_label`("" = 主;task 用进程级 `AGENT_SEQ` 发 `agent-N`)随 sub_cfg 克隆;Ui trait `tool_start`/`tool_end` 加 agent 参数 + 新增 `agent_start`/`agent_end`(默认退化 note,start/end 严格配对含 panic 分支)。TUI `Cell::Agent` 每子 agent 一行(工具调用折叠为计数 + 最近调用预览,结束折叠 `✓ agent-1 <task> (N tool uses)`,interrupt 掉的 Running 行 TurnEnded 补 ✗——task future 被 drop 时 agent_end 不会来);server 新增 `agent/started|completed` 通知、子 agent 工具通知带 `"agent"` 字段(主 agent 形状逐字节不变);plain `CliApprover` 加 Mutex 串行化并发审批提示。两家 subagent 机制的回源深调结论(收敛四必然解、cc 并行细节、codex mailbox 回灌的 phase 闸门)沉淀在 plan 17 文件"回源调研结论"节。挂账:~~片 3 历史持久化~~(✅ 2026-07-14)、片 5 hook agent 字段、~~片 6 异步派发 + 回灌~~(✅ plan 26);子 agent 的 note 不带标签。
- 自定义 agent 类型(plan 17 片 2;`core/src/agent_type.rs` + run_agent `agent_type` 参数;真 key 双轨验收已过——anthropic 派 researcher 类型子 agent 只有 grep/glob/read_file、model override 到 haiku 进了请求,gpt 轨 searcher 类型路由+工具限制同样生效):全局 config `[agents.<name>]` 表(description 必填、system/model/tools 可选,未知键报错)定义命名子 agent,cc `.claude/agents` 语义——**system 完全替换**不拼接、model 省略继承父、tools 省略继承全集。run_agent 加 `agent_type` 参数:解析→`AgentType::lookup`(未知报错列可用清单,清单经 `agent_types_hint` 进 run_agent description),命中则子 agent 的 sub_cfg 覆盖 system/model + 设 `tool_allowlist`;子 agent 的工具在 `turn_rounds` 里按 allowlist 过滤 defs、`run_one` 入口再拒非白名单调用(防幻觉,在 hooks/权限**之前**)——`read_offloaded` 恒可用(基建例外,否则受限子 agent 读不回自己的大输出被卡)。`Config` 加 `agent_types: Arc<Vec<AgentType>>`(注册表,随 clone 继承)+ `tool_allowlist: Option<Arc<HashSet>>`(仅子 agent 设,主 agent 恒 None)。UI 标签带类型前缀 `[researcher]`。provider `MockRequest` 加 `model` 字段(录请求模型,测 override)。未做:per-type effort/max_turns(cc 有)、tools 白名单不校验名字(MCP 工具动态,接受任意串)。
- 子 agent 历史持久化(plan 17 片 3 = plan 26 切片 5;`rollout.rs` schema + `config.rs`/`history.rs`/`tools/mod.rs` 接线 + `subagent.rs` 落盘 + cli/server list/resume;真 key anthropic 轨验收已过——sonnet-5 派 agent-1 跑 bash,子会话 `{父id}-agent-1.jsonl` 落盘、首行 `subagent_of` 指回父 tool_use 行、完整转录、`--list-sessions` 标从属、resume picker 排除):开工时用户定**统一落所有子 agent**(同步并行 task + 异步 background 一视同仁,依据回源两家无差别落盘 + 独立子文件能看完整工具过程而父 tool_result 只有 final_text)。**回源收敛(两个 Explore 真读 cc+codex,file:line)**:① 每子 agent 独立 rollout 文件(cc `subagents/agent-<id>.jsonl` 物理分流 `isSidechain&&agentId`、codex `rollout-{ts}-{child_id}.jsonl`);② 父子关联记会话文件元数据(cc 每消息 sessionId/agentId、codex 首行 SessionMeta.parent_thread_id/source);③ 子会话可单独 resume;④ 默认不进顶层列表(cc 子目录隐藏+isSidechain 过滤、codex source 过滤);⑤ 实时逐条追加;⑥ interrupt 不删文件。**修正 HANDOFF/refs 二手冲突**:cc 主文件是 uuid 树(isSidechain=false)、子消息分流独立文件,"存树"与"独立子文件"两说各对一半不矛盾。**kloop 取舍(平铺范式一致+最小,不预抽象)**:平铺 `.kloop/sessions/{父id}-{agent-N}.jsonl`(codex 派,不抄 cc 子目录)+ 首行 `LineMeta.subagent_of`(对应 codex SessionMeta,但做到**行级**——指回父触发 task 的 assistant 行,比两家 session 级更精确;单文件线性+行 id 现成的红利)。`Rollout::new_subagent`(仅首行填 subagent_of)、`SessionOrigin{Fork,SubAgent}`+`session_origin`(subagent_of 优先 parent)+`is_subagent_session`(resume 过滤);fork 的 remeta 补 `subagent_of:None`(fork 是独立分支,血缘用 parent 不用 subagent)。`Config.sessions_dir`(子落盘用,随 clone 继承)、`ToolCtx.parent_rollout_id`(agent.rs 从 `history.rollout_last_id()` 填,此时父已 record 含 task tool_use 的 assistant 行)、`History.rollout_last_id()`。`subagent.rs` `sub_history`(父有持久会话才 attach;两条 spawn 路径共用)+ spawn_background 返回文本带子会话 id(父←→子双向可跳,cc 派)。cli `session_line` 标 `[sub-agent of …]`/`[forked from …]`、`resumable_sessions` 过滤(Continue/pick 用,`--list-sessions` 列全)、server `thread/list` 同样过滤。**不抄**:codex SQLite `thread_spawn_edges`(kloop 无 state DB,扫首行够)、cc 每消息带 agentId(文件级归属够)、cc `agent-<id>.meta.json` 恢复受限环境(resume 子会话当通用 agent,agent_type 的 system/工具限制不随 resume 还原,记取舍)。mock/无 session 降级内存同现状。
- OS 沙箱(plan 19 第一片;`core/src/sandbox/`(目录模块,mod.rs + 两个 `.sbpl` 资产同目录)+ bash 接线 + cli `[sandbox]`;真 key 双轨验收已过——sonnet-5 全自发闭环,gpt-5.4-mini 先汇报确认后升级):macOS seatbelt——bash 默认罩 `/usr/bin/sandbox-run_program`(硬编码路径防 PATH 注入)跑,deny-default SBPL(base/network 模板逐字来自 codex .sbpl)+ 读全盘 + 写白名单(cwd+/tmp+$TMPDIR+config extras,路径经 `-D` param 传入不内联)+ 网络默认禁;writable root 内 `.git/hooks`/`.git/config`/`.kloop` 强制只读(cc 粒度:git commit 沙箱内可用;require-not literal+subpath 堵首次 mkdir 洞)。**双轴联动(片 2)**:管线在 ask 规则后插 sandbox auto-allow 层——会被沙箱兜住的 bash 跳过其下所有询问层(opaque 重定向/子 shell 也覆盖:OS 遏制替代解析级审查;接受"沙箱内命令可无询问改工作区"的取舍,git 史兜底),deny/安全检查(可解析 `rm -rf` 仍问)/显式 ask 规则保持优先(ask 规则这半比 cc 严:用户的"always confirm"不被自动化盖过);判定由 dispatch 按调用喂入(`Permissions::check_call` 第 4 参,旧 `check` = 恒 false 包装),`disable_sandbox: true` 的调用不享受;`[sandbox] auto_allow`(默认开,false 回退片 1 纯遏制形态);失败时 denial 判定(codex 关键词表移植 + kloop 扩展:断网时 DNS 失败形态也算证据——实测 curl 报 `Could not resolve host` 不命中原表)命中后两条升级路径:**代码级 escalation 环(片 3,`escalate` 默认开,codex retry-on-denial)**——工具自身问一次"去掉沙箱重跑吗",批准即在**同一次工具调用内**裸跑重试(省一轮模型往返;验收里 bash 只调一次而非 denial+重试两次),`--permission-mode bypass` 自动批准、拒绝则保留失败并引导换法;或**模型驱动**(`escalate=false` 或无 approver 回退)——tool_result 注入升级引导,模型带 `disable_sandbox: true` 重试(cc 形态),走同一权限门、审批描述打 `[no sandbox]` 标签。escalation 只问"移除遏制"(命令已过权限门,deny/安全检查在沙箱层之上,不重查);`Permissions::escalate_sandbox` 返 Approved/Declined/NotAttempted 三态,判定与 provider 无关。后台 bash 同样罩(输出文件靠继承 fd 跨界写,实测 seatbelt 只在 open 检查);策略→argv 是纯函数(任何平台可测),`Config.sandbox: Option<Arc<SandboxPolicy>>` 随 clone 进子 agent/server 线程;Linux(对着 bwrap+seccomp 设计,landlock 已 legacy)/Windows 留缝——不可用 = 启动警告 + 裸跑(fail-open,权限门仍是强制层);`[sandbox]` enabled/allow_network/writable_roots、`KLOOP_SANDBOX=off`、`--mock` 恒不沙箱、`--permission-mode bypass` 不豁免沙箱。
- root-owned session 任务图（Plan 71–74；`core/src/tools/task.rs` + `Config.tasks`）：原生 `task_create/task_get/task_update/task_list/task_clear` 提供 session-scoped Task graph。完整 Task 是 `id/subject/description/status`，list 省略 description（plan 187 删掉 `blocked_by`/`blocks`，图退化成一张平表）。ID 对模型是字符串、内部 `u64`，在一个 live registry 内单调且不复用。状态在三值之间任意迁移（plan 187 连同依赖图一起删掉了倒退检查）。文本校验在同一 `RwLock<BTreeMap>` 写锁内对候选做，失败不改状态、不耗 create ID。registry 的 Arc 作为内部 session service 随 child Config clone，但五个工具只在 depth-0 root catalog 出现；depth>0 stale/forged/custom-allowlist 调用在 hooks/permissions/handler 前拒绝。独立 Config/server thread/new process/resume fresh；不进 rollout、Inbox/mailbox、BackgroundExecutions 或 durable store。当前没有 assignment/owner/依赖字段；传 `owner` 或 `blocked_by` 均由 strict parser 在副作用前拒绝。`/clear` 清图、保 ID 高水位并无条件推进 revision，以 exact empty snapshot 给 TUI reset fence；全 completed 非空图收到 create 时在同一写锁内原子 rollover 到只含新 pending task 的 epoch。create/update/clear 串行，get/list 可并发；权限层视作纯 session-memory 操作，plan mode 可用。Program/Workflow JS 与其启动的真实 child 都不能调用 Task graph tools；child 只通过前台 `run_agent` result 或后台 `SubAgentResult` 回报，root 显式更新任务，不做自动绑定/完成。五工具仍走普通 ToolCall；create/clear 与 panel-visible update 在 started/completed 之间另发 revisioned canonical full snapshot，description-only/no-op/失败不发。TUI stale/duplicate revision 丢弃并 full replace；plain/server/headless 无 checklist/public wire。上限为 256 task、subject 200 字符、description 8 KiB。旧 Plan 20 `todo_write`、per-Agent list、`Item::Todo`、TUI/plain checklist、native `todo` item和历史 checklist replay已删除，不做 alias、同步或迁移；退役名只保留为 external source collision reservation。
- 编辑 diff 呈现(plan 21;`core/src/diff.rs` + `ConfirmRequest.preview` + 三前端;真 key anthropic 轨验收已过——sonnet-5 自发 `cat` 后 `edit_file`,审批弹层显示带真实行号 + 周围上下文的整文件 diff):`write_file`/`edit_file` 走到审批时,`ConfirmRequest` 带 `preview: Option<String>`(带行号 diff),前端只渲染——**批准一个看不见的改动没意义**。diff 生成用 `similar` crate(**首个为功能引入的新依赖**,纯 Rust、workspace + core 各一行),在权限门 `ask_user` 里 await `crate::diff::file_change_preview`(依 plan「权限门/工具层生成」的倾向);读盘用**原始 path**(与 `write_file_tool`/`edit_file_tool` 落盘路径一致,不经 cwd 归一化,故与实际会被覆盖的文件严格对齐)。**形态是 cc/codex 收敛点(回源核对后定,教训 11/14,见 `refs/README.md` 编辑 diff 一节)**:`edit_file` **读文件、应用编辑(复刻 replacen/replace_all)、整文件 diff 带真实行号**——不是直 diff 两串,上下文是文件里改动周围的真实几行;读不到/文件 >1MiB/`old_string` 非唯一匹配 → 退化直 diff 两串(行号从 1,cc 同款分级)。`write_file` 已存在文件读旧内容 diff 旧→新,不存在则 `(new file)` 逐行 `+`(空内容 `(empty)`)。每行 `{+/-/空格}{行号}  {内容}`(sign 在列一,前端按首字符着色),3 行上下文,非相邻 hunk 用 `⋮`;单行 >200 字符裁剪、总行超上限截断加 `… (N more line(s))`(上限 **plan 25 已从 40 放宽到 500**——弹层现可滚动,只留松上界挡病态巨串)。preview 只看工具名不看触发原因:落敏感路径/ask 规则的 edit/write **仍带 diff**;bash/escalation/其它一律 `None`;no-op 编辑 → `None`;no-approver 提前返回不浪费读盘。三前端:TUI `draw_confirm` 插彩色 diff(`diff_preview_lines`:绿 `+`/红 `-`/暗上下文与行号)、plain `color_diff` 同款 ANSI、server `approval/request` 加 `preview` 字段。**未做**:②转录工具行内联/可展开 diff(需 diff 在 tool_end 可得);intraline 词级高亮(仅 cc 做)/语法高亮/逐 hunk 批准/二进制 diff。
- steering / 中途注入(plan 22 机制 + 用户 steering;`Config.inbox` + `core/src/agent.rs` drain + TUI 接线;真 key anthropic 轨验收已过——sonnet-5 多步 bash 任务运行中 t=4s push 一条 steer,history 里它作带 `STEERING_PREFIX` 的独立 user 消息紧跟该轮 tool_result、下一次采样前注入,模型确认收到并跑了额外命令、turn 不断续跑完成;回源三家真读、file:line 沉淀在 `refs/README.md` steering 一节):干活时打字**软注入**——`Config.inbox: Arc<Mutex<Vec<String>>>`(step 边界注入队列,子 agent 各自 fresh、`task` 克隆时重置,running 子 agent 绝不 drain 父的 steering)。`turn_rounds` 两个 drain 点:**round 循环顶部**(交付上一轮工具执行期打的字,在本轮采样前)+ **收尾兜底**(`tool_uses` 空、准备结束前再 drain,late steer 命中则 `continue` 不结束——turn 续跑处理而非丢弃)。**绝不插进在途请求**(cc/codex 收敛,教训 14):注入成 user 消息、带 cc 式轻 framing(`STEERING_PREFIX`,codex 裸不 framing 是分歧点、取 cc 因对弱模型有用),记进 history/rollout(过压缩、resume 重放);排在该轮 `tool_results` 之后作独立 user 消息,天然不交错(cc 注释:interleave 会 API 报错)。硬断(Ctrl+C)是**另一条独立路径**(cancellation token),steering 不碰它。TUI:`Command::Steer`,running 时 Enter 入队(推 `Cell::User` 显示、不新起 turn),`ui_loop` 持 `cfg.inbox.clone()` push。**drain 三前端都活**(inbox 在 Config 上、run_turn 天然 drain、空则 no-op);enqueue 侧 **TUI + server 都活**(server RPC `turn/steer {thread_id, input}` push `InboxItem::Steer` 进 thread 的 `cfg.inbox`,clone 存进 `ThreadHandle`;不检查 running/不自己启动 turn——运行中折进当前 turn;空闲时 push 触发 worker 的 inbox-activity 分支,**当场起一个 delivery turn**(此处原写"留到下一次 `turn/start`、无 autowake",与代码不符,plan 198 更正);plan 198 起经 steer window 准入,带 `expected_turn_id` 时只进该轮),**仅 plain(阻塞读)enqueue 侧挂账**(平台事实)。**子 agent 回灌已由 plan 26 承接**:回源确认它整套依赖异步派发(codex spawn→wait→mailbox→autowake / cc `later` 优先级 + Sleep-flush + agentId 分域),kloop 原为同步 task(`handle.await` 拿 final_text 当 tool_result,回灌无独立价值);plan 26 建了异步派发引擎(`task{background:true}` fire-and-forget + `BackgroundExecutions` 注册表 + `wait`/`stop_agent` + TUI autowake),子终态 push `InboxItem::SubAgentResult` 进父 inbox、**drain 侧确如预期零改**(本条的边界注入机制原样复用),inbox 从 `Vec<String>` 升级为类型化信号队列 `Inbox`。
- 内置 slash 命令(plan 23;`core/src/commands/` 目录模块 + cli/tui 接线;plain REPL 真跑验收已过,`/compact` 真 key 挂账):开工时用户**转向 scope**——本 plan 只做**内置命令**(`/help`/`/cost`/`/compact`/`/clear`),用户自定义 `.kloop/commands/*.md` 带参模板整体挂账(留同一派发层,独立 plan)。**回源:三家只有 cc 有此功能**(claw 只内置 slash、codex 本 checkout 无用户模板),形态基本抄 cc 一家,收敛信号弱(见 plan 23 回源结论 + 两个教训 11 点:cc 位置参数是 `$0` 0 索引不是 plan 备忘的 `$1`;描述可取正文首行躲 frontmatter YAML)。**代码结构走目录**(用户定,一命令一文件、目录清单即命令目录):`commands/mod.rs`(`SlashResult{output,cleared}` + `Builtin` 注册表 + `is_command` + `run` 派发 + 未知列清单)/ `help.rs`/`cost.rs`/`compact.rs`/`clear.rs`。`run(line, &mut History, &Arc<Config>, &cancel)` 纯函数式(各命令按需取,返回文本+cleared,不碰 UI,渲染是前端的事);`/cost` = `model + context estimate + 当前 transcript 的 provider-reported input/output/cache-read/cache-creation + response count`（无金额/伪 total；empty=unavailable，reported zero 可见；parent 不汇总 child），`/clear` = 先清 todo 列表（当时还保 ID 高水位；188 删掉了 ID，revision 仍无条件推进），成功后 `replace_all(vec![])` + 清 inbox + 清 deferred capability receipts，但保留同 transcript provider ledger；TUI 收 `ClearTranscript → TodoUpdated(exact empty snapshot) → System`，不取消任何执行资源。**重构** `compact::run_compaction` 去 `ui` 参、返 `CompactionStats{summarized,kept}`,note 上移 agent.rs 两调用点(`/compact` 报告走 `SlashResult.output` 一条路不双份)。触发:`/` 起 + 后随非空白 = 命令行,**仅空闲执行**(命令读写 History,turn 正用着;running 时 `/`-行当 steering 文本,Ctrl+C 仍硬停);plain 内联执行(自持 History),TUI 路由进 worker(`WorkerMsg::{Turn,Command}`,`/compact` 显示 busy+可中断)、结果经新 `AgentEvent::{System,ClearTranscript}` 回流、`Cell::System` 多行 dim(不像 Note 单行截断)。**server slash 已补**(plan A 会话:thread worker 收 turn 先判 `is_command`→走 `commands::run` 而非 run_turn,不 record user/不采样;output 走新 `system` 通知、`/clear` 加 `thread/cleared`、turn/started..completed 包裹不变)。未做:用户模板(接 `commands/custom.rs` 姊妹 + match 前 lookup)、`!bash`/`@file` 注入、命名空间。
- code mode / CodeAct(plan 24 首片;新 crate `kloop-codemode` + `core/src/tools/codemode.rs`;引擎 13 测试 + core 8 测试 + agent 级闭环全绿,真 key 挂账待验):内置 `run_program` 工具——模型写一段 JS **编排**工具/子 agent(loop/fan-out/pipeline/filter 用代码表达),中间结果留程序变量、**只回 `return` 值**(100 项循环 = 1 条 tool_result 而非 100 条);`log()` **实时流到 UI**(用户可见的进度旁白,故意不进模型上下文——省 token)。**引擎 = QuickJS(rquickjs),不是 codex 的 V8**(回源结论:V8 ~40MB + ~3000 行 sidecar + observation 状态机的复杂度一多半是 V8 包袱、非 CodeAct 需要;Cloudflare 造"code mode"词、用 V8 因其平台本就是 V8 isolate,codex 是血统继承,kloop 无此前提;token 收益来自"工具→TS API"渐进披露、不来自 V8——那半 plan 16 deferred 已有;详见 plan 24 回源结论 + refs/README code-mode 一节)。rquickjs 原生 `AsyncRuntime`(Rust future ↔ JS Promise 双向互转)省掉 codex 裸 v8 手写的 resolver map + microtask checkpoint + 每 cell OS 线程;`set_memory_limit`/`set_max_stack_size`/`set_interrupt_handler` 一步到位(codex 恰缺内存上限)。**命脉(三家收敛必然解):每个 `tools.<name>()`/`agent()` 重入既有 gate**——`kloop-codemode` 引擎只知 `HostBridge` trait(engine-only、无权限概念),`core/src/tools/codemode.rs` 的 `CoreBridge` 实现它、回灌 `run_one`(allowlist→deferred锁→hooks→权限→沙箱→execute→post_tool 全链)与 `subagent::run_agent_tool`;deny 的工具在 program 里同样被拒(模型 catch 异常)、沙箱兜的同样兜。这个**反向依赖**(core→codemode,但 op 回调 core 的私有 gate)靠 `HostBridge` trait 倒置避免 crate 循环。工具暴露:全局 `tools` 对象(方法/工具名)+ 从内置 schema 生成 **TS 声明**塞进 `run_program` description(收敛点:类型化声明显著提升模型正确率);程序面 = depth-0 内置减 {run_program, task}(task 由 `agent()` 取代)+ **外部 source(MCP)工具**(plan 27)。能力裁剪 = 无 fs/net/console/import(quickjs 裸 context 本就没有,不用删)。并发:JS `Promise.all` 天然映射(真并发,barrier 测过)+ `CoreBridge` 内 `RwLock` 复刻 dispatch 并发规则(只读共享读锁、写取独占写锁);编排原语 `parallel(thunks)`(barrier、失败吞 null)+ `pipeline(items, ...stages)`(**无 barrier**、逐项独立链、失败该项 null、stage 收 `(prev,item,index)`),cc 两个核心原语齐了。资源:每 program 新建 runtime 跑完 drop(V8 释放不掉全局态、QuickJS 能整个干净释放),heap/stack 硬限,interrupt handler 杀失控同步循环(CPU-burst deadline 忽略 await 挂起时间)或用户 Ctrl+C;**同步死循环在 `eval` 阶段被中断(非 await 阶段),故 stop_reason 映射两处都要覆盖**(实现踩坑)。`run_program` 自身 readonly 自动放行(同 task,内部再 gate)。**资源治理(挂账③⑦,2026-07-14)**:`Limits` = 引擎限(memory 64MiB / stack 512KiB / cpu_burst 5s)+ **编排硬天花板** `max_agents`(1000,agent() 超限抛——防 `while(true){agent()}`)/`max_items_per_call`(4096,parallel/pipeline 数组超限抛不截断);全走全局 `~/.kloop/config.toml` 的 `[program]`(memory_mb/stack_kb/cpu_secs/max_agents/max_items;plan 172 从 `[codemode]` 改名并删掉 `KLOOP_PROGRAM_*` env)、`Config.program_limits` 随 clone 继承。**并发 pacing 不做**(教训:program 发 N 个并发 agent()="模型发 N 个并发 task",kloop 对后者本就 uncapped join_all,pacing 破先例;写已被 CoreBridge.gate 序化;硬总量天花板才是失控保护)。**token budget 不做**(回源:cc 的 `budget.total` 是硬编码 null 占位、硬顶从不触发,kloop 无预算来源,做了是 no-op)。**观测**:program 非黑盒——每个 `tools.<name>()`/`agent()` 因走 `run_one` 天然发 UI 生命周期(显示为工具行)、`log()` 实时露出;三前端(plain 行/TUI cell/server note)零改动(复用既有 note 通道)。**后台 program(挂账⑤,2026-07-14)**:`run_program{background:true}` = fire-and-forget,**复用 plan 26 异步基建**(立即返 `program-N` id、detached 用独立 own_cancel 跑、完成把 return 值 push `InboxItem::ProgramResult` 进父 inbox;`wait`/`stop_agent`/autowake/三前端 drain 全零改动复用)。注册表**复用 `BackgroundExecutions`**(program 与异步子 agent 生命周期全同、是"第三个消费者"——plan 26 挂账里说的触发点;不碰 `BackgroundShells`,shell 有输出文件无回灌是另一类)。**不做 codex 增量观察 frontier**(拉取式配套 + V8 连带,教训 17;kloop 推送式 + `log()` 已实时给用户)。回源坐实回灌分野:cc 推送式(kloop 同)vs codex 拉取式(Buffered 等 wait)。真 key:模型后台派 program(sleep+echo)→ 立即返 id → 父自跑 echo → wait → 回灌 → 终答合并两者。**journal resume（现行 Plan 88 v3）**：Program/Workflow 每次 attempt 都分配 fresh transient ID 并关联 durable `run-*`/`wf_*`；RunDir 另维护 bounded private `provenance.json`。topology + 完整结构化 input 仍是唯一 cache key，journal v3 保存 validated child receipt；v1/v2/future safe miss且无迁移/双写。v3 receipt invalid 只令 historical evidence unavailable，完整 result 仍可 hit，cache hit 不等于 fresh admission。**并发正确性**：journal 仍按 stable topology/seq 识别，不从 future 完成顺序或 display ID 推导 provenance。**审计边界**：child receipt 随成功 live result 保存，但不是 cache key、permission grant 或 checkpoint；cache hit 不重新 mint/注册 Agent。**回源纠偏**:原疑"缺持久身份/resume 入口",实测 cc resume 就是一次 tool call 带 `resumeFromRunId`、真接通默认开(不像 budget 占位),天然套 kloop 一次性 run_program。真 key:run1 `agent(ZEBRA);throw`→报 run_id;run2 resume→**无 agent 派发**(铁证跳过)→`resumed-with:ZEBRA`。**至此 plan 24 全部完成,无挂账**;保存复用(cc Write 文件进 `.claude/workflows/`)归 plan 23 用户自定义命令。**不做(附依据)**:token budget(cc 占位 no-op)、并发 pacing(破 uncapped 先例)、更富进度视图(cc `/workflows` 树;kloop 现扁平实时 trace)。详见 plan 24 完成记录。
- code mode MCP 暴露(plan 27;`tools/mod.rs` 结构改动 + `tools/codemode.rs` + `ToolCtx.from_program`;引擎/gate 地基 plan 24 已通,本 plan 补 program 面 + TS 声明 + defer 交互;真 key anthropic 轨双侧验收已过——见 plan 27 完成记录):program 的 `tools` 对象现含**外部 source(MCP)工具**,不只内置。**结构改动**:`run_program` 的 def 生成从 `tool_defs`(纯函数、无 sources)上移到 `all_tool_defs`(持 sources)——`tool_defs` 拆出私有 `builtin_defs`(不产 run_program),`tool_defs` 仍产内置版 run_program(仅计数用、从不发模型),`all_tool_defs` 在 depth-0 产**含 source 的** run_program(inline 时全量 TS,defer 时紧凑名单)。counts/collision/阈值语义逐字节不变(builtin_defs 少 1 被 all_tool_defs 补回),唯一改的是 `all_tool_defs` 顺序:run_program 从 source 之前挪到之后(它的 TS 依赖 sources)。`capture_program_tool_manifest(sources)` 基于 `merged_source_defs` 为每次 provider request 冻结 callable name + source owner/generation/readonly，前后台运行期 `tools` 只含该 manifest 中的方法(defer 与否都可调,否则 `tools.srv__x` TypeError),只 description 的 TS 随 defer 增减。**命脉(决定 2,回源纠偏)**:defer 开时 codex 把 MCP 工具**降级成紧凑 name+desc 清单**(`build_mcp_tool_exposure`:`search_tool_enabled` 时全部 MCP 进 deferred、`ALL_TOOLS` 全局 + `DEFERRED_NESTED_TOOLS_GUIDANCE` 指路,不给全量 TS)——**不是** plan 原倾向的"defer 开仍塞全量 TS"(教训 11:plan 备忘二手,回源纠偏);理由:defer 触发就意味工具多到不发全 schema,code-mode 路径不该破例;模型要精确 schema 可先在普通轮 tool_search(解锁+看 schema)再写 program,与 plan-16 一致。kloop 落地:defer 开时 run_program description 用 `- tools.<name>: <desc>` 紧凑清单 + 引导("cannot call tool_search from inside a program");运行期照样可调。**locked 门交互**:defer 开时顶层直调 deferred 工具被 `locked()` 弹回(必须先 tool_search),但 program 调它经 `ToolCtx.from_program=true` **跳过 locked**(工具已暴露在该次 provider request 的 program manifest 上=已"loaded";CoreBridge 构造时置位,并按 manifest 复核 owner/generation)——纯**发现门**绕过,非安全门:deny/权限/沙箱/hooks 照常。codex 全貌回源沉淀:`code-mode-runtime/src/runtime/globals.rs`(`tools` 由 `enabled_tools` 建、`ALL_TOOLS` 紧凑清单)+ `code-mode-protocol/src/description.rs`(`build_exec_tool_description` 两模式、`CallToolResult<T>` 类型、`render_json_schema_to_typescript`)+ `core/src/mcp_tool_exposure.rs`(direct vs deferred 全或全无分流)。Anthropic「code execution with MCP」(文件树 TS 模块 + 渐进披露 + 中间态留代码)三目标一致、底座不同;cc dynamic workflows 是**编排 agent**(子 agent 各自 ToolSearch),形态不搬。**切片 3(结构化结果)已完成**:MCP 工具在 program 里回结构化 `CallToolResult` 对象(`.content[]`/`.structuredContent`)、glob 回 `string[]` 路径数组、内置其余仍 `Promise<string>`(`ToolSource::call→SourceOutput{text,structured}` + `ToolCtx.program_result` 按调用旁路 + `HostBridge::call_tool→Result<Value>`;isError 仍 throw)。真 key anthropic 轨四侧验收全过(stub MCP server:inline echo 跑通 / danger 被 deny 在 program 内拒 / defer 时直调 deferred 跳 locked / 结构化读 `r.structuredContent` / glob 拿数组)。**未提示识别验证已过(教训 18)**:不告诉模型返回形态、光靠 TS 声明,sonnet-5 自己把 glob 当数组(`files.length`/`[0]`)、把 MCP 结果当对象(扇出里读 `r.structuredContent.vowels`——把文本抽成无数字后仍答对,证明必读了结构化);nuance:单次调用它倾向回传整个对象(小对象无所谓、大结果浪费),扇出才自觉抽字段——上下文自适应。把"类型化声明提升正确率"从入参延伸证到返回类型。**无 code-mode-MCP 侧挂账。**详见 plan 27 完成记录。
- TUI 审批弹层可滚动(plan 25;`crates/tui/src/render.rs` `draw_confirm` 重构 + `App.confirm_scroll` + `core/src/diff.rs` 截断放宽;373 测试全绿含端到端 headless 渲染,真键手感用户在真 TUI 已过——120 行 new-file diff 滚动顺/选项钉底/hint 方向对):承接 plan 21——那时弹层不可滚,diff 预览靠 core 侧硬截断(40 行 + 单行 200)容纳,过渡妥协。现在弹层能滚:`App.confirm_scroll` 偏移,`on_confirm_key` 里 ↑/↓、j/k、PageUp/PageDown 调(弹层活跃时 `on_key` 早返回进 `on_confirm_key`,滚动键天然不漏给输入行/主转录,焦点无争),其余键仍 y/a/p/n 决策;归零两处(答完 `pop_front` 后 + `TurnEnded` 清队列)。**偏移不在 App 夹**(照 `scroll_up`):`draw_confirm` 算出合法上界写回 `app.confirm_scroll`(over-scroll 自纠)。**选项 pin(plan 未点名、开工定)**:y/a/p/n 是弹层全部意义、绝不能随 diff 滚走,故拆**可滚 body**(`confirm_body_lines`:description + 空行 + diff)与**固定 footer**(`confirm_option_lines`:黄色选项);`window_lines(lines, scroll, height)` 纯函数取窗口/夹偏移/返 `(clamped, visible, more_above, more_below)`,渲染 = `visible ++ 空行 ++ options`(visible ≤ content_h,需滚时恰好 = content_h,footer 天然钉底);高度预算 `overhead=边框2+分隔1+options`、`popup_h=(body+overhead).min(area.h)`、`content_h=popup_h-overhead`(自洽等于边框内高)。**滚动指示** `scroll_hint`→`↑/↓/↑↓ more` 经 ratatui 0.29 `Block::title_bottom(right_aligned)` 放底边框(不吃内容行)。**core 截断放宽**:`MAX_PREVIEW_LINES` 40→**500**(宽松上界,普通编辑永不触顶,只挡 minified 整文件覆盖失控;单行 `MAX_LINE_LEN=200` 保留——过长仍难读且前端 wrap)。server/plain 零改动(preview 整串;plain 终端自滚)。**端到端 headless 验证**(`TestBackend` 无 TTY,教训见下):60 行 diff 进 40×16 真实 Frame,断言窗口切片 + 选项 pin + hint 方向,over-scroll 后自纠。未做(仍如 plan 不做节):弹层内搜索、鼠标滚轮(未开 crossterm mouse capture)、独立可 resize pager 面板。
- 会话持久化（`core/src/rollout.rs` 写入器与门面；`rollout/line.rs` 行格式；`rollout/validate.rs` 解析校验；`rollout/sessions.rs` 会话 API）:`.kloop/sessions/{id}.jsonl` 逐条写透(History 可挂 Rollout;写失败降级纯内存);每行带信封 id(`{stem}#{seq}`,无 rand)/ parent(上一行 id,跨恢复续链;fork 首行为跨文件指针,见下条)/ ts,重放线性,未知字段读取忽略(前向兼容,测试锁死);压缩追加 compacted 标记内嵌完整替换历史(仿 codex rollout),文件保持 append-only;Plan 81 新增 `provider_usage` 行，扁平记录 actual model/`sampling|compaction`/canonical 四分类，单次 `parse_session` 与 messages/runtime/terminals 一起恢复，compacted 不清 ledger；恢复(`resume_session`)= 结构化 `ResumedSession{messages,provider_usage,rollout}` + 双向配对修补(正向补 interrupted、反向删孤儿 tool_result)+ 坏尾**物理**截断 + offload 计数器 fetch_max 同步;`load_session` 只读且只返 messages，snapshot/public projection 不带 ledger；context usage 锚点不落盘,首次采样重锚定。CLI `--continue`(最近会话)/ `--resume`(无 id = 编号列表选择,UI 启动前 stdio 交互)/ `--resume <id>` / `--list-sessions`,session id 为 UTC 时间戳(手写 civil_from_days,无 chrono);子 agent 历史按 `{父id}-{agent-N}.jsonl` 独立持久化并以 `subagent_of` 回指父触发行；默认 resume picker 排除，`--list-sessions` 仍可审计。
- fork/rewind(plan 18;`core/src/rollout/sessions.rs` fork_session/fork_origin + cli `--fork`;真 key anthropic 轨验收已过——fork 不碰 provider 层):`--fork <id>#<seq>`(无 `#<seq>` = 末尾)把前缀**物理复制**进新会话文件(逐行 re-envelope:新 stem、seq 从 1、ts 保留),首行 parent = `{src}#{cut}` 跨文件指针——**仅血缘元数据,重放永远单文件**,resume 零改动、fork 可再 fork,原文件绝不动。这是 cc `/branch` 与 codex `thread/fork` 共同收敛的形态(两家都刻意回避跨文件行级链)。截点白名单(cc `/rewind` 同款):后继行必须开新 user turn(user 且无 tool_result 块)或截在末尾,配对不可能被切开;非法截点报错列最近合法点。截点在 compacted 标记前 = fork 出压缩前原文(append-only 红利)。offload 跨分支共享(计数器扫目录)、usage 锚点重锚定,均零改动。**rewind 不是独立机制**:对当前会话早截点 `--fork` 即回退(codex 已废弃 thread/rollback 收敛到 fork-by-turn-id;cc 同文件树形读侧太重不抄)。`--list-sessions` 行尾标 `[forked from …]`,不做树形。**server 入口已补**(plan A 会话:RPC `thread/fork {thread_id, cut?}` 复用 `fork_session`→`resume_session`→spawn 活 thread,返 `{threadId, messageCount}`,源无需 active、非法 cut 报错带合法点);**TUI 按键选点已补**(2026-07-14:**Ctrl+R 原地 rewind**——空闲开选点弹层、Enter 在截点 fork + `History::rebase` 换 live 历史 + 清 deferred capability receipts + 转录重建,旧分支落盘;`rollout::fork_points` 把合法截点+预览给 UI,选中永不被拒;开工先查 reload 确认 TUI 无热切换地基但 worker 独占 History 换值便宜,故选进程内 B 而非 fork-relaunch A)。**plan 18 全部完成,无挂账**。两家 fork/rewind 机制回源深调结论在 plan 18 文件完成记录。

- 异步派发 + 子 agent 回灌(plan 26，Plan 66 命名收口;`core/src/inbox.rs` + `core/src/tools/background_executions.rs` + `subagent.rs` background 分支 + TUI autowake):**当前公开契约**为 `run_agent{background:true}→agent-N/stop_agent`、`run_program{background:true}→program-N/stop_program + durable run-* resume ID`、`workflow→workflow-N/stop_workflow + durable wf_* resume ID`，全局 `wait_for_activity` 无 ID、覆盖 shell/agent/program/workflow 且不 drain；shell 单独为 `bash{background:true}→bg-N/bash_output/stop_bash`。`BackgroundExecutions` 保存 Agent/Program/Workflow kind、交叉 ID fail closed、并发上限 8；`BackgroundShells` 继续分离。旧 `task`/`wait`/`kill_bash` 与 Bash `run_in_background` 不作 alias，只返迁移提示。以下 Plan 26 的回源与原始演化记录仍解释机制来源：承接 plan 22 deferred 的**第二个 inbox 消费者** + plan 17 片 6"统一任务注册表"方向。`task` 加 `background:true`——**fire-and-forget**:立即返 `agent-N` id + 引导(不阻塞、不返结果),detached 子 agent 用**独立 cancel token**(非父 turn cancel,父结束绝不杀它,同后台 bash monitor 的"不挂 turn cancel")跑,终态把摘要 push 进**父的 `Config.inbox`**(捕获自 build_sub_config 重置子 inbox 之前)。**inbox 升级**:`Arc<Mutex<Vec<String>>>`→`Arc<Inbox>`(类型化 `InboxItem{Steer,SubAgentResult{label,summary}}`;Plan 51 再加 `ProgramResult`/`ShellResult`,activity 改 `tokio::sync::watch` generation 防旧 permit/lost wakeup;`into_message` 各自 framing——**修正 plan 备忘"中性队列各自 framing"**:旧 `drain_inbox` 实际把所有项硬套 `STEERING_PREFIX`,类型化后才真各自 framing,教训 16 具体落点)。**回灌契约(Plan 68 补强)**:短 success 原样透传、超大 Agent/Program success 在 drain 时落现有 offload store 并只回 head/tail+`read_offloaded` 指针、失败截 `MAX_REINJECT_ERROR_CHARS=3600`(≈codex 900 token)、**Interrupted 不回灌**(随 codex `is_final` 双重过滤;plan 备忘写"两家都不回灌"错——**cc 反而回灌 `killed`+partial**,只一家收敛,教训 14)。`wait` 工具:阻塞到"子完成/steer 打断/超时(clamp 10s/30s/1h)",**信号不搬运**(自己不 drain,内容留 round 边界交付,随 codex wait);有 pending 或无运行子立即返。`stop_agent`:取消跑飞子(→Aborted→不回灌)。`BackgroundExecutions` 注册表(`tools/background_executions.rs`,agent/program 共用,并发上限 8;Plan 51 后用 `Running→CancelRequested/Finishing→Terminal` + worker/supervisor 原子裁决一次终态,closed session 拒新注册,shutdown 先 cancel、deadline 后 abort,Drop 只作同步兜底)——**与 `BackgroundShells` 平行、不合并**(回源坐实 codex 后台 shell 走 `UserShellCommandTask` 不进 `AgentRegistry`、cc `Task.spawn` 已删只统一状态模型;不预抽象,教训 16/17)。**autowake(Plan 58/68 当前契约)**:TUI 以 `WorkerMsg::Wake`、plain 以 stdin/inbox `select`、native server thread worker 以 turns/inbox `select` 在 idle+pending 时启动 delivery turn；running turn 只在自己 round boundary drain，headless 不暴露 idle session surface。`wait_for_activity` 非并发安全(阻塞单飞)、四个资源专属 stop 并发安全(仅信号),这些控制面进只读自判自动放行;program 面排除 `run_agent`/`run_program`/`workflow`/`wait_for_activity`/资源 stop(model-loop 编排不能从 program 内递归或跨资源操纵)。子 agent 仍深度 1 不能再 spawn。~~挂账~~ **全部收尾**:~~注册表大泛化~~(2026-07-14 关成"不合并" + 回灌类改名 `BackgroundExecutions`/`ExecutionStatus`;第三个消费者[后台 program]进的是回灌类、确认判断)、~~切片 5 异步子落盘~~(plan 17 片 3)。**Plan 51 补强**:agent/program success/failed/cancelled 都发 session-scoped、无 turn owner 的 `BackgroundTaskUpdated`;stop 与自然完成只发布一次；session teardown 显式等待 registry 归零；仅 task clean 或显式 Managed remove 的授权 teardown 清理 worktree，session 无 remove intent 时保留。详见 plan 26/51 完成记录。
- execution provenance（Plan 88；`core/src/execution_provenance.rs` + `tools/provenance_store.rs`）：core-private `ExecutionProvenanceReceipt` 覆盖 Agent/Program/Workflow/Shell admission。receipt typed 绑定 flat execution parent、Agent-only local mailbox route、kind、authority/workspace/worktree、transient/durable identity、rollout 与 terminal/delivery owner；`ToolCtx.enclosing_execution` 让 Program/Workflow 内 child 的 execution parent 指向 container，同时 mailbox parent 仍是真实 local caller。`BackgroundExecutions` 与 `BackgroundShells` 保持分离，但各自 Entry/typed registration handle 与 receipt 共用 identity fence。Program/Workflow 每次 launch/resume/background attempt 都生成 fresh transient ID；private bounded `provenance.json` 最多保留 32 attempts，损坏/未知/超限历史不覆盖且不阻断。journal v3 只 replay v3，v1/v2/future safe miss且无迁移/双写；invalid receipt 不把完整 result 变成 miss，cache hit 不执行 fresh admission。receipt 与 sidecar 不进入 provider、rollout、Event/Inbox、public wire、Task graph 或 billing，Program/Workflow/Shell 不声明 local mailbox peer。

- skills(plan 28 片 1+2;`core/src/skills.rs` 新 + `Config.skills` + `injected_context`/`turn_rounds`/`execute_tool`/permissions 接线 + `commands` seam + 三前端 run_turn + cli `load_skills` + 片 2 `subagent.rs` 抽 `fork_skill`/`run_sub_agent_sync`;真 key anthropic 轨验收已过——不点名自发 `skill` 工具 + `/name` 手调 + fork 派子 agent 隔离):模型按 `description` **自选**的可复用 prompt 包。载体 = **公开 Agent Skills 规范**的 `<name>/SKILL.md`(YAML frontmatter + 正文,`serde_yaml_ng` 解析,未知字段忽略),目标"下载即用"。**发现**:项目 `.kloop/skills/`(cwd)+ 全局 `~/.kloop/skills/`(只扫 kloop 自己的 `.kloop/`、不扫 cc 的 `.claude/`;下载即用靠格式合规拷进即可),项目盖全局,坏 skill 跳过告警不报错。**两触发面同一展开**:①模型经内置 `skill` 工具(**depth-0 only**、仅有 skill 时注册,回灌**展开后的正文**成 tool_result 让其进上下文续跑——inline,比 cc 的 user-message 注入省一机制),catalog(name+description)搭 `injected_context` 常驻(**也 depth-0**)=渐进披露 + cache 稳;②用户 `/name args` 接 plan 23 slash seam,`SlashResult.run_turn` 让三前端记 user + 跑 turn。**片 2+3 执行模式**:frontmatter `context: fork` → 正文作**隔离子 agent**跑(复用 task 的 `run_sub_agent_sync`,`model` 覆盖子 agent 模型、`allowed-tools` 限制子 agent 工具集[cc 工具名 `map_tool_name` 映射→kloop、未知名透传;复用 `tool_allowlist`,限制非授权]),只回最终结果、中间工具输出不进父上下文;depth≥1 退化 inline;`/name` 手调恒 inline(fork 是模型委派关注点,用户亲手调要在自己会话看结果——有意与 cc 分歧)。**展开** `$ARGUMENTS`/`$N`(0 索引 shell 拆词)/`${CLAUDE_SKILL_DIR}`(指向捆绑 `scripts/*`,脚本由模型 bash 跑走权限门,skill 自身不执行)+ 无占位符有参→追加 `ARGUMENTS:`。`skill` 工具 readonly 自动放行(激活无副作用,cc 从不问);depth 全露(受限 agent_type 可白名单 gate)。**回源纠偏**:`when_to_use` 是 cc 内部字段非公开规范,规范只有 `name`+`description`(description 兼匹配信号);skill 复用 discover 的**注入骨架**非 unlock 门(语义不同,教训见下)。挂账(片 3 后):`effort`(provider 烘焙)/bundled 懒解压/`paths`/使用排名/远程+MCP skills/`${CLAUDE_SESSION_ID}`/`user-invocable`+`disable-model-invocation` 开关(**`` !`cmd` `` 已由 plan 36 二/三片实现于两条触发路径——`/name` 与 `skill` 工具,连同 `@file` 一并做;此挂账已清**)。详见 plan 28 完成记录。

- 用户命令(plan 36 首片,纯发现根;`core/src/skills.rs` `Skill::parse_command`/`SkillSource` + `cli/src/startup.rs` `commands_from_roots`/`merge_commands`;真 key anthropic 轨验收已过——`/greet Ada`→`kloop-cmd-ok greeting Ada`、无 frontmatter 的 `/plain hi there`→`plain-ok hi there`):用户放 `.kloop/commands/*.md` 单文件即得一个 `/name` 快捷入口。**不是独立系统**——回源实证 cc 已把 `.claude/commands` 折进 skills(`loadedFrom:'commands_DEPRECATED'`,`loadSkillsFromCommandsDir` 支持单文件+目录),kloop 顺此**收敛方向**:commands 只是 skills 注册表的**第二发现根**(取方案 A,机制近零新增,教训见下)。发现:项目 `.kloop/commands/`(cwd)→ 全局 `~/.kloop/commands/`,**顶层 `*.md`**(子目录命名空间挂账),稳定排序,malformed 告警跳过;命令名=**文件名去 `.md`**(frontmatter `name` 忽略,随 cc);**frontmatter 可省**,`description` 缺则取正文首个非空行(`description_from_body`=cc `extractDescriptionFromMarkdown` 移植:`^#+\s+` 剥标题、截 100、空则 "Custom command")。复用 skills 全部机制:同一 `$ARGUMENTS`/`$N`/`${CLAUDE_SKILL_DIR}` 展开、同一 `/name args` slash seam(未知 `/name` 列命令+skills+built-ins)。**唯一区别是谁能调**:命令是用户快捷入口 → **只 `/name` 可调**,不进模型 catalog、不进 `skill` 工具(`SkillSource::Command`;对齐 cc 遗留 `disable-model-invocation` 默认)。落法:`Skill` 加 `source`(Default=Skill 旧构造零改动)、`skills_catalog` 过滤 Command、`skill` 工具 lookup 只搜 Skill(模型猜中命令名也够不着)、`skill` 工具注册条件从"有 skills"改"有 model-invocable skill"、`lookup` 改吃 `impl Iterator` 让调用方定作用域;`load_skills` 顺带发现 commands 并 `merge_commands`(**撞名 skill 优先**——目录形态更完整,命令补空位)。装配线其余一字不改(命令就是 Command 源 Skill,随 `Config.skills` 流进所有 thread/子 agent)。`--mock` 跳过发现。**二/三片 `!cmd`/`@file` 注入(`core/src/tools/inject.rs`;真 key anthropic 轨两路径均闭环)**:`/name`(用户)与 `skill` 工具(模型)**两条触发路径**同一 body 展开(三片补齐后一致——模型激活 skill 触发 bash 与模型直接调 bash 同过权限门,无新风险面;二片先做 `/name` 是切片纪律)。注入有副作用不进纯函数 `expand_body`,新 `inject.rs` 手解析(core 无通用 regex)两种 `!cmd`(`` !`cmd` `` 行首/空白守卫 + ```` ```!\n…``` ```` 块)+ `@file` mention;slash 路径 `expand_slash_injections(body,cfg,cancel)` 建**最小 depth-0 ToolCtx**(SilentUi,唯一交互是权限门经 approver),`skill` 工具直接 `inject::expand(&body, ctx)`(本就持真 ctx,fork 在展开后再 fork)。`commands::run`/`skill_tool` 在 expand_body 后调,`Err`→`SlashResult::message`/is_error tool_result(不跑 turn/半展开)。**`!cmd` 走与真 bash 调用同一 `check_call("bash",…)`**(deny/安全/ask/approver + sandbox)再 `bash::bash_tool`——命令/skill 作者写的也不豁免(教训 19b);deny/spawn/timeout 抛错中止,非零退出照常内联(带 `[exit N]`);多标记顺序执行(不并发避免审批抢终端)。**`@file`**:`@path` 解析到 effective_cwd,**现存文件**才注入(否则当 prose 留字面)、`read_path_blocked`(plan 31)命中记 `[access blocked]` 不注入、截 100KB 附 prompt 末;扫原始 body(非 `!cmd` 输出,命令输出不能驱动文件读)。`has_injections` fast-path:无标记原样返(存量零改动)。真 key:二片 `/greet` 命令含 `!`echo LIVE-MARKER-42`` + `@data.txt`→ 模型答 `LIVE-MARKER-42 SECRET-TANGERINE`;三片 `livecheck` skill(catalog 可见,body 含 `!`echo SKILL-MARKER-99``)模型自发激活→答 `SKILL-MARKER-99`,rollout 均证标记消失+内容注入。**挂账**:命令 `allowed-tools` 预授权自身 `!cmd`、`@file` 行范围/`~` 展开;子目录命名空间;commands 进 catalog。详见 plan 36 完成记录。

- 图片输入 / 多模态(plan 29 片 1;`protocol` 加 `Image` 块 + `ImageSource` + `Message::user_with_blocks` + `core/src/image.rs` 新 + 三轨翻译 + cli `--image` 接线 + TUI resume 占位;真 key 双轨验收已过——anthropic sonnet-5 与 openai-chat gpt-5.4-mini 都逐字读出测试图里的秘密词 `KLOOP-VISION-7F3Q`、resume 后仍能引用图):目标模型本就有视觉,kloop 补上入口。**只做片 1(用户顶层图,不碰 `ToolResult`)**;片 2(工具读图 + `ToolResult` String→blocks + Chat 轨降级)整体挂账。**与 plan 15 thinking 同模式**(protocol 加块 + 双/三轨翻译 + 前向兼容)。入口:CLI `--image <path>`(可重复),读盘+校验(magic bytes 嗅探**不信扩展名**、png/jpeg/gif/webp、≤5MiB、远程 URL 前缀拒——只收本地 base64,SSRF 面窄随 codex)→ 附到**首个 user 消息**(plain/TUI worker 各持 `pending_images`,首个真 user turn `mem::take` 一次;`--mock`/`--serve` 忽略并告警——server 由 client 经 RPC 给图)。canonical block = anthropic wire(`{type:image,source:{type:base64,media_type,data}}`),**anthropic 轨零改动**(`serde_json::to_value(messages)` 生 serialize 天然对齐;cache 断点可落 image 块非 thinking);**openai-chat** user content 有图变 parts 数组(text part + `image_url` data URL + `detail:auto`)、无图仍纯 string(旧 wire 逐字节不变);**responses** content 数组加 `input_image`(data URL + detail:auto);两 adapter 的 Assistant 分支加 Image 忽略(不产顶层图)。**detail 不进 protocol**(片 1 CLI 不暴露→`Option<detail>` 会是恒 None 死字段;openai/responses 发常量 `"auto"` 已满足契约;偏离 plan"内部块带 Option<detail>"倾向,未来有来源[view_image/CLI 暴露]再给块加字段[内容块前向兼容],挂账)。**image 块天然不 offload**(`History::record` 的 offload 只判 `ToolResult`)、base64 内联进 rollout(resume 重放,真 key 证模型仍引用早先图);token 记账走既有 `estimate_message_tokens`(按 serialized base64 长度,plan D 同法)。TUI `cells_from_history` 给 resume 的图加 `[image: media_type]` 占位行(base64 不打印);**实时 `--image` 首个 turn 转录占位挂账**(UI loop 的 Cell::User 不感知 pending_images,模型回应已确认收图)。新引 `base64`(第 3 个功能依赖,标准编码引 crate 优于自写,已在依赖树)。**responses 轨真 key 挂账**(env.local 的 OPENAI_BASE_URL 是 openai-compat 代理非 Responses 端点,与 plan 15 responses 轨同因;`input_image` 有单测契约覆盖)。**片 2(工具读图 + `ToolResult` String→blocks,真 key 双轨验收已过——sonnet-5 与 gpt-5.4-mini 都 `read_file` 读 PNG 看到图、读出秘密词 `MULBERRY-Q92`)**:入口 = **`read_file` 判 MIME 一把梭读图**(参考 cc `FileReadTool` 一个 Read 工具判扩展名/magic 读文本/图/PDF;**纠正回源备忘**——原只记 cc 的 MCP 图,漏了 FileReadTool 本身读图,cc/codex 在"单 Read 判 MIME vs 单开 view_image"上分歧,用户选 cc)。`read_file_tool` 读**字节**→ `detect_media_type`(复用片 1 `image.rs`)→ 图走 `image_block_from_bytes`(格式+5MiB 校验)返 `Blocks`、非图 `from_utf8` 失败即报错否则行号 `Text`;工具描述加"可读图"。**`ToolResult.content`:`String`→`enum ToolResultContent{Text(String),Blocks(Vec<ContentBlock>)}` `#[serde(untagged)]`**(cc 坐实:`tool_result.content` 就是 `string|array` 二态)——Text 序列化裸字符串(旧 rollout `content:"…"` 前向兼容白送)、Blocks 序列化块数组;便利 `From<String>`/`From<&str>`(构造点 `.into()` 零成本)+ `as_text()->Cow`(Text 原样;Blocks join 文本 + `[image:<mt>]` 标签,给 offload/hook/codemode/降级占位纯文本面)。`execute_tool` 返 `Result<ToolResultContent>`(read_file 单独早返,其余仍返 String `.map(Text)`,改动面最小);offload 只 spill Text 变体(**图块天然不 offload**,base64 内联 rollout,照 cc "skip persistence for image content");`estimate_message_tokens` 零改动(serde 数字节含 base64);TUI/server 零改动(cells_from_history 本就跳 tool_result 内容)。**三轨**:anthropic 原生内嵌(serde 自动)、responses 原生塞 `function_call_output.output` 的 `input_image` content_items(codex `FunctionCallOutputBody` 同为 untagged Text/ContentItems)、**openai-chat 搬运降级**(tool 消息不能带图 → 留占位 `[tool output contains image data attached in the following message]` + 图另建**紧随的** user 消息 `Tool output for call_id X:` + data URL;**破例不随 cc 的丢弃**,因 openai-chat 对 kloop 是正经副轨,丢弃=读图失效;kloop 一轮 tool_result 聚在一条 `Message::tool_results`,循环内 tool 消息先出、图攒末尾随 user 出,天然满足"tool 消息紧跟 tool_calls、图 user 消息延后"排序,不用 codex 跨 Message 缓冲)。**rollout 内联验证**:session 文件 tool_result 内 `image` 块 base64 20104 字符、offloaded=false(>8000 cap 但 Blocks 变体不 spill);resume 未重读文件直接从内联图答二行小字。**片 2 续(MCP 工具图结果)**:MCP 工具返回的 image 内容块(`{type:image,data,mimeType}`,cc `MCPTool.ts:70` 原样塞 tool_result)由 `kloop-mcp::content_blocks` 抬成 canonical `ContentBlock::Image`——**仅含可用图(mime∈png/jpeg/gif/webp)才走 Blocks 路**(text-only 返 None 保文本路径字节不变、unsupported mime 降级文本防坏块整请求失败),图周围非图项折 Text 块保序;`SourceOutput` 加 `blocks` + `into_content()`,`execute_tool` 的 source 分支像 read_file 上提早返(能返 Text 或 Blocks），program 面仍拿 structured、模型面拿 Blocks;三轨全复用片 2(MCP 图与 read_file 图走同一 `ToolResultContent::Blocks` 下游,零新增翻译)。真 key **双轨验收过**(stub MCP server 返 badge 图:anthropic sonnet-5 原生内嵌 tool_result `[Text,Image(png)]`、openai-chat gpt-5.4-mini 经搬运,均读出 `TANGERINE-K7`、rollout 内联 canonical `[Text,Image]`;首跑 anthropic 代理端 429 容量问题缓解后重跑即过)。详见 plan 29 完成记录。

- grep/glob 路径级保护(plan 31;`permissions.rs` `read_path_blocked` + `tools/search.rs` 过滤 + `tools/mod.rs` 接线;真 key 双轨验收已过——anthropic(sonnet-4-6,sonnet-5 因 429 换 4.6)+ openai(gpt-5.4-mini)grep 含 `.env`+`.pem`+deny 的树,磁盘 rollout 实据:敏感/deny 文件命中被剔、`.env` 秘密词与 `.pem` 正文零进上下文、末尾 `[N paths hidden]` 被模型逐字转述):read deny(`read_file(**/*.pem)`)与敏感路径(`.env*`/`.ssh`/`.git`/`.kloop`/…)原只在 read/write/edit_file 权限门跑,**grep/glob 完全绕过**(grep 读 `.env` 泄密、`read_file(**/*.pem)` deny 挡不住 grep 读同一文件、glob 照列敏感路径)。补:`Permissions::read_path_blocked(&Path) -> bool` = `PathFacts.sensitive` **或** 任一 deny 规则 `matches_path("read_file", …)`(**复用现成机件**——`PathFacts::gather` 收 `&Path`、`Rule::matches_path` 原样;故 whole-tool `read_file` deny 也命中全部路径,PathGlob 是主用例)。grep/glob 在 `is_file()` 后、**读内容前**跑该判定,命中则 `hidden+=1;continue`,末尾追加 `[N path(s) hidden by deny/sensitive rules]`(不静默骗模型"没有")。**cc `getFileReadIgnorePatterns` 精神**(读忽略集,读类统一尊重,非每工具各写规则);是**输出过滤非权限门 ask**(树遍历一次碰一堆文件,ask 的单路径粒度不适配)。**决定三取倾向**:①命中即跳过该文件+计数(非整调用拒绝)②复用 read deny(不新增 `grep()`/`glob()` 规则形)③敏感路径一并过滤。**模式覆盖**:仅 `allow_all`(`--mock`/测试)不过滤,`--permission-mode bypass`仍过滤(对齐门的 deny/safety bypass 免疫);read_file 自身行为不变(它已在门上被拦)。挂账(如 plan 不做节):grep/glob 独立 **allow** 规则、独立 `grep(<glob>)` 规则形(要"grep 可搜但 read 不可读"非对称时)、搜索根本身 ask 门、把过滤延伸进 bash 里的 `cat`/`rg`(shell 是 Opaque 归 shell 安全检查线)。详见 plan 31 完成记录 + 教训 31。
- 指令文件高级特性(plan 32 片 1+2;`core/src/context.rs` 加 `InstructionScope::Local` + 标签,其余全落发现层 `cli/src/context.rs`;真 key anthropic 轨验收已过——sonnet-5 确认 @import/rules/local 三来源的标记短语全进了项目指令):plan 13 只做"AGENTS.md 主 / CLAUDE.md 回退 + 全局/项目两层 + 32KiB 预算 + 合成 user 消息",本 plan 补 cc 的发现/组织层扩展。**片 1 @import**:任一指令文件写 `@./x.md`(也 `@../`/`@~/`/`@/abs`)递归引入,相对**引用文件所在目录**解析、深度 ≤5(`depth>=5` 停,链载 depth 0..4)、`processed: HashSet<canonical>` 去重断环、**被引内容排在引用它的文件之后**(对齐 cc 现行 `processMemoryFile` 主文件先 push;plan 备忘引旧 docstring 说反,已纠偏);`@` 仅行首/空白后触发(`a@b.com`、prose `@someone` 天然不触发)、围栏代码块内 `@path` 忽略;项目/local 文件的 import 只准落 git root 子树(无根则 cwd),越界跳过+告警,**全局 `~/.kloop/` 文件 import 无边界**(对齐 cc User `includeExternal`);缺失 import **仅 spec 文件样(含 `/` 或 `.`)才告警**(压 prose 噪声,偏离 cc 全静默);canonicalize 兼做 symlink realpath + 去重 key + 读盘目标。**片 2 rules 目录 + local**:每项目目录顺序 = 主文件(+@import) → `.kloop/rules/*.md`(sort、各 +@import,Project) → `AGENTS.local.md`/`CLAUDE.local.md`(前者胜、+@import、Local 档排最后=最高权重);全局层只主文件(不扫 rules/local,`~/.kloop/` 与 `dir/.kloop/` 路径不对称、且 plan 定 rules/local 在 Project 层)。`discover_instruction_files` 返 `Discovered{files,warnings}`,warnings 并入启动告警。**回源纠偏**:claw **有** rules 目录(`.claw/rules`+`.claw/rules.local`)+ `CLAUDE.local.md`(叠加)、只无 @import(plan 备忘"claw 无"错)→ 片 2 是 cc+claw 双家收敛;codex(`agents_md.rs`)仅 root→cwd 拼接 + `project_doc_max_bytes`、无三者,local 概念是 `AGENTS.override.md`(替换非叠加,分歧,取 cc 叠加)。**片 3(子目录懒加载)挂账**:cc 独有(conditionalRules + frontmatter `paths` glob),codex/claw 均不做,弱收敛 + 与"每请求刷新的合成 user 消息"缝不匹配。未做:`claudeMdExcludes`、enterprise/managed 层、@import cwd 外白名单审批(直接跳)、全局 `~/.kloop/rules/`、frontmatter 条件规则、inline codespan @path 特判(只跳围栏块)。详见 plan 32 完成记录 + 教训 32。
- worktree 隔离（Plan 35 建 cwd 地基；Plan 56 重构并闭合 exact parity）：`core/src/worktree.rs` 统一 Git mutation/provenance，但 `Owner::Session|Task`、`Custody::Managed|External`、active slot 和删除权严格隔离。受管根为 `.kloop/worktrees/<encoded>`、分支 `kloop-worktree-<encoded>`（Plan 56 曾为 exact parity 换成 cc 字面的 `.claude/worktrees` + `worktree-<encoded>`，2026-08-31 已回退，见上方 plan 35 修正条）；name 支持 `/` 分段并编码为 `+`，最多 64 字符。`task {isolation:"worktree"}` 从调用 snapshot 的 effective cwd HEAD 建 task-owned tree，clean 完成即删、dirty/commit/probe failure 保留；session `enter_worktree {name?|path?}` 在 capability 开启时切 effective cwd，path 只建 External handle。`exit_worktree` 必须显式 `action:keep|remove`，只有当前 session Managed 可删；tracked/staged/untracked/ignored/commit 默认阻断，`discard_changes:true` 只覆盖已观测内容变化，repo/path/registration/branch/base/owner mismatch 永不覆盖且拒绝后保留 active cwd。session shutdown 无 remove intent，连 clean tree 也 retain；不自动 merge/rebase/commit/push。effective cwd 同步 file/search/Bash、permission、sandbox、fresh FileState 与 system prompt；Plan 63 后切换通过一个原子 `EffectiveWorkspace` snapshot 发布，child ProjectId 必须等于 parent，sandbox 重新 materialize workspace-derived root并保留 tmp/显式 extras，主 checkout 不再隐式可写。TUI/server 投影同步。Plan 63 删除 `Permissions::rebased`：mode/pre-plan 仍由 PermissionSession 共享，WorkspaceSession cache 按 WorkspaceId 分区，isolated worktree 从空 partition 开始，退出后 base partition 保留；durable project allow 经 same-ProjectId policy 共享。历史 Plan 35 关于 `.kloop/worktrees`、`.kloop-worktrees`、`kloop/worktree/*`、默认 cleanup 与旧 Exit schema 的描述均被 Plan 56 替代；仍有效的教训是 cwd 必须穿全链、模型可见 cwd 也要重写、真实 permission/sandbox gate 不能只靠 allow_all mock、Git mutation 必须串行。
- plan mode(plan 37;`core/src/permissions.rs` + `tools/plan_mode.rs` 新 + `args.rs` + tui 三文件;真 key 双轨 headless 验收已过——两轨都只读探索、产计划、从不改文件[anthropic 调 exit_plan_mode、openai 明说 can't modify],拒绝→留档见 plain REPL):权限模式**三档→四档**加 `Mode::Plan`,**硬强制只读**——写类/side-effect bash 一律拒(`is_error` + "in plan mode" 引导,turn 续),只读探索(read/grep/glob/只读 bash/task/exit_plan_mode)放行。形态取 **cc 硬强制**(权限门"门上看到=实跑"是 kloop 最硬契约,codex 的 prompt 软约束是倒退;教训 30 仲裁)。**位置:管线第 2 层,deny 之后、安全检查之前**——破坏性命令在 plan 档是直接拒(非弹 `[destructive]` 批准,否则批准就跑破了只读承诺);deny 仍最先。`mode` 从 `Copy` 字段改 **`Arc<AtomicU8>` 共享单元** + `pre_plan: Arc<AtomicU8>`——运行时可改(shift+Tab / exit_plan_mode)且 `rebased`(worktree 子 agent)**克隆 Arc 共享同一单元**,一次改档 base/worktree/子 agent 全场立即可见(mode 本是会话全局态);`mode()`/`set_mode()`(入 plan 记 pre_plan)/`exit_plan()`(复位 pre_plan)/`confirm_exit_plan()→PlanExitOutcome{Approved(Mode)|Declined|NoApprover}`。**`exit_plan_mode` 工具**(`tools/plan_mode.rs`,仿 worktree 工具会话控:depth-0 only、`is_readonly` 白名单故过闸自审批——审批在 `confirm_exit_plan` 内跑,计划文本进 `ConfirmRequest.preview` 白嫖 plan 21/25 可滚弹层):批准→切回进入前档位(启动 `--permission-mode plan` 则 pre_plan=manual)+ `ui.mode_changed(mode)` 通知 + 确认 tool_result;拒绝→留 plan 档 + 非 error 引导继续规划;无 approver(headless)→报错。`all_tool_defs` depth-0 **无条件**挂(不进 run_program TS API / defer 计数;无条件是保 tool defs 数组会话内字节稳定——档位会 toggle,不能按当前档位增删工具,否则破 prompt cache;非 plan 档调它清晰报错)。入口 **只 `--permission-mode plan`**(用户定:不加 `--plan` 别名,单 flag 故 bypass 冲突问题自然消失)。系统提示按 `effective_permissions().mode()==Plan` 动态注入 plan 指引(`injected_context`,随 toggle 准确、各深度都带、token 估算同源自动一致;硬门挡行为 + 提示词教模型该干什么,两家收敛点)。**TUI(取 B)**:`Ui::mode_changed(Mode)` 默认降级 note、`ChannelUi`→`AgentEvent::ModeChanged` 保状态栏徽标不失真;`App.mode` 镜像 + `Command::SetMode`;shift+Tab(`KeyCode::BackTab`)`Mode::cycled()`(manual→accept-edits→plan→manual,**bypass 不入循环**只 CLI flag);状态栏 `[<档位>]` 徽标常显(plan 尤醒目)+ "shift+Tab to change mode" 提示;`lib.rs` 克隆 `effective_permissions()` 传 ui_loop、起始 seed `app.mode`、`SetMode`→`set_mode`。硬门(gate 在 approver 之前拒写)确定性单测覆盖(活体模型太守规矩不产被拒写=理想态);TUI 弹层批准→切档→改文件的按键闭环留 PTY 后续(plain REPL approver 与 REPL 各自读 stdin、tokio BufReader 预读吞管道输入是既有局限,非本 plan bug;TUI approver 走 channel+oneshot 无此问题、逻辑已单测)。兑现 plan 8 "permission modes 全集暂不做"挂账。**后续(同会话)`default`→`manual` 彻底改名**:用户看 cc 现行文档拍板去掉 `default`、`manual` 为唯一名(值+标签一致)、`--permission-mode` 不给即 `manual`;回源现行 cc 值仍 `default` 但标签 "Manual" + 收 `manual` 别名(旧快照 2.8.3 还是 Default 命名,误答被用户截图纠正——参考快照会过时);`Mode::Default`→`Mode::Manual` 全量重命名 + `default` 值移除。不做 cc 的 auto(托管 classifier 大件)/dontAsk。详见 plan 37 完成记录 + 教训 37。
- 非交互 headless 模式(plan 33;`cli/src/headless.rs` + `args.rs` + `main.rs`;真 key anthropic 轨闭环验收已过 + `--mock` hermetic):`--headless` 跑一个 turn 就退——脚本/管道/CI 入口。**flag 形态 = cc 的 B(模式开关非值容器)**,但**名不跟 cc**:cc 的 `--print` 从"打印结果就退"的输出行为命名、不直观,kloop 定名 `--headless`(自解释),无短选项(headless 非高频路径),**不留 `--print`/`-p`**(免误导);同轮补 `-c`(=`--continue`)/`-r`(=`--resume`)短选项对齐 cc。prompt 走位置参数 +/或 stdin(`assemble_prompt` 纯函数,都有则"位置\n stdin",都无报错;`read_stdin_if_piped` 靠 `IsTerminal` 判管道、`spawn_blocking` 读、tty 不读免阻塞)。位置参数/`--json`/`--max-rounds` 均 `--headless`-only(无开关报错引导),`--headless`+`--serve` 冲突;headless 分发在 `--mock`/`--plain`/tui 之前(`--mock --headless` 是无 key 端到端)。**两输出契约**(两家收敛):① text 模式——`outcome.final_text` 一次性进 **stdout**(`$(kloop --headless …)` 净捕获)、note/tool 进 **stderr**、流式 delta 抑制不重复;② `--json`——每事件一行 NDJSON 进 stdout,**method+params 形状逐字节复用 server `ThreadUi`**(text/delta、tool/started|completed、agent/started|completed、note)+ 生命周期 turn/started、turn/completed,**`thread_id` 填会话 id**(一套 wire 两处用,零新 schema)。**审批默认拒**:headless 挂 `DenyApprover`(confirm 恒 `Decision::Deny`,对齐 server "回复丢失=deny"),`--permission-mode accept-edits|bypass` 或既有 project allow 在 approver 之前放宽(sandbox auto_allow 仍先放安全 bash)；legacy `KLOOP_ALLOW` 启动即拒绝。`--max-rounds <n>` 覆盖 `cfg.max_rounds`(仅 headless 护栏)。退出码 = Completed:0 / 其余(MaxRounds、Aborted[Ctrl+C]、Error):1;`main` 改返 `ExitCode`(Drop 正常跑,不 `process::exit`)。会话照常落 `.kloop/sessions/`(复用 `open_history`,跑完可 `--resume`/`--fork`)。挂账(server 已覆盖程序化审批):`--permission-prompt-tool`、`--input-format stream-json`、budget/goal 护栏、`--output-schema`、`--output-last-message`(text 输出即最后消息)。**同会话 CLI/env 命名打磨**(flag 复盘外溢):`--max-turns`→`--max-rounds`(kloop 内部 round=一 sample+工具,turns 是 cc 术语)、补 `-h`/`--help`(`args::help_text()` 手维护 usage)、kloop 自有 env 前缀 `AGENT_`→`KLOOP_`(`KLOOP_MODEL`/`PROVIDER`/`DENY`/`ASK`/`CACHE`/`THINKING`/`EFFORT`/`CONTEXT_WINDOW`/`FALLBACK_MODEL`/`DEFER_THRESHOLD`/`SANDBOX`/`PROGRAM_*`;第三方原生 `ANTHROPIC_*`/`OPENAI_*`/`TAVILY_*` 不动、内部 `AGENT_SEQ` static 保留)。详见 plan 33 完成记录。

**测试**:2026-08-03 workspace 全绿。Plan 57 新增 notebook ordered parser/serializer、cell/text/image rendering、replace/insert/delete、qualification/stale/rollback/seriality、`notebook_path` permission/preview 与 worktree isolation；`kloop-plan57-native-report` 走真实 dispatcher，full/corpus verifier 对 schema、事件、资格、preview、random normalization 与 LSP evidence gate 做 mutation-negative。Plan 53 新增 Ask schema/parser/三态与四前端 transport、ModeState Enter/Exit 恢复、Workflow runtime/profile/lifecycle/FD-bound RunStore/resume、`structured_output` validation/retry/cancel/普通工具并发，以及 Workflow runId wire 投影；plan mode 契约(plan 37):permissions——plan 档放读拒写(不问 approver)、plan 在安全检查前(破坏性直接拒、0 询问)且 deny 仍最先、`confirm_exit_plan` 批准复位 pre_plan / 拒绝留 plan 档 / 启动即 plan 复位 manual / 无 approver 报告、`rebased` 共享档位(双向);`exit_plan_mode` 工具——批准切档 + preview 带计划全文 + 切档后写不再被 plan 拦(闭环:改吃 declined 非 plan-block)、拒绝留档引导、非 plan 档报错、子 agent 不能退;args——`--permission-mode plan` 解析;tui——shift+Tab 循环 manual→accept-edits→plan→manual + `ModeChanged` 同步徽标、状态栏 `[<档位>]` 徽标 + plan 醒目。用户命令契约(plan 36):`parse_command`(文件名作命令名、`SkillSource::Command`、frontmatter 可省)、`description_from_body`(首行取描述 + `^#+\s+` 剥标题 + 截 100 + 空则 "Custom command")、`skills_catalog` 排除 Command、`lookup` 作用域(slash 见全部 / `skill` 工具只见 model-invocable,命令对模型不可见);`commands::run` 的 Command 经 slash 展开成 turn + 进 unknown 列表;cli `commands_from_roots`(单文件发现 / 首行描述 / 项目优先 / 非 md 与子目录忽略 / malformed 告警)、`merge_commands`(撞名 skill 优先);**注入契约(二/三片,`inject.rs`)**:`find_embedded`(block+守卫 inline、`x!`/`$!` 不匹配、未终止/空跳过)、`find_mentions`(前导守卫、`a@b.com` 不匹配)、`floor_char_boundary` 不切 UTF-8;`commands::run` 端到端 `!`echo hi`` 经门内联(参数替换先行)、`@notes.txt` 附文件内容、deny 规则挡 `!`rm nope`` → 无 turn + 报错;`skill` 工具端到端(三片)模型激活的 skill 的 `!`echo INJECTED`` 内联、deny 挡 → is_error。worktree 隔离契约（Plan 35 + Plan 56）：`worktree.rs`——Managed/External 与 Session/Task ownership/provenance、`.kloop/worktrees/<encoded>`/branch 编码、task clean 自动删除而 dirty/commit/probe failure 保留；Enter strict name/path，External/previous-session/task-owned 不可由 session Exit 删除；Exit 必须显式 keep/remove，dirty/ignored/commit 默认阻断，discard 仅覆盖已观测 content/commit 变化且不覆盖身份/provenance mismatch；effective cwd 全链与 CwdChanged；server shutdown 无 remove intent 时保留 session tree；shared child 继承 effective cwd，isolated task 使用独立 task-owned handle；permissions `rebased` 重锚 acceptEdits(worktree 内放行 / 父仓路径转 ask);sandbox `with_writable_root` 加树保原有 + 幂等。headless 契约(plan 33):`assemble_prompt` 组合(仅位置 / 仅 stdin / 换行拼 / 空白即空报错)、`exit_code` 映射(Completed=0 余 1)、`DenyApprover` 恒拒、`JsonUi` 事件逐字节对齐 server wire(含 sub-agent 的 `agent` 字段与无 turn owner 的 background task update)、text 模式 final_text+exit0、json 模式 turn/started→text/delta→turn/completed 括起且 threadId 全填;args headless flag 解析(`--headless`/`--json`/`--max-rounds`/位置参数 + `-r` resume 组合、`-c`/`-r` 短选项)+ 校验错误(无开关的 json/max-rounds/prompt、双 prompt、max-rounds 0/非数、`--headless`+`--serve`);`-h`/`--help` 置位 + `help_text()` 覆盖全 flag。grep/glob 路径级保护契约(plan 31):permissions 侧 `read_path_blocked`(sensitive 命中 / read-deny-glob 命中 / whole-tool `read_file` deny 命中全部 / 普通路径放行 / `allow_all` 不过滤);search 侧 grep deny 遮两个 `.pem`+"2 paths hidden" 计数、grep 敏感遮 `.env`+"1 path hidden"、无规则不过滤且无提示、glob `**` 同遮 deny+sensitive+"2 paths hidden"。图片输入契约(plan 29 片 2):`ToolResultContent` untagged 序列化(Text→裸字符串 / Blocks→块数组、旧 `content:"…"`→Text 前向兼容、`as_text` 图标签);`read_file` 判 MIME(PNG magic→`Blocks([Image])`、文本→行号 `Text`、非图非 UTF-8 二进制干净报错);三轨 tool_result(anthropic `tool_result.content:[{type:image}]` 原生、responses `function_call_output.output` 的 `input_text`/`input_image` content_items、openai-chat 搬运=tool 占位 + 紧随 user 消息 + 排序在 tool 消息之后);**MCP 图结果**(`content_blocks` text-only→None、unsupported mime→None、图抬成 `[Text,Image]` 保序;stub source 返图→dispatch 出 `Blocks` tool_result;`SourceOutput::into_content`)。图片输入契约(plan 29 片 1):protocol(Image wire 形 = `{type:image,source:{type:base64,…}}` 整对象、Image 块 serde 往返 + **旧无-image rollout 前向兼容**、`user_with_blocks` text 前/空 text 纯图);`core::image`(magic bytes 嗅探 png/jpeg/gif/webp + RIFF/WEBP + 短 buffer 不 panic + 未知拒、`image_block_from_bytes` 建块 + 超大拒 + 坏格式拒);三轨翻译契约(anthropic `messages_value` 整对象 + cache 断点落 image 块;openai-chat `image_url` data URL parts 数组 + `detail:auto`;responses `input_image` data URL + `detail:auto`);cli `--image` 可重复解析 + 缺路径报错、`is_remote_url` + 远程 URL/缺文件拒;tui `cells_from_history` 图占位 `[image: media_type]`。skills 契约(plan 28):frontmatter 解析(name/description/正文、name 缺省目录名、忽略未知键、`>` 块标量、缺 frontmatter/缺 description 报错、CRLF/无尾换行、**context/model 解析**——`fork`→Fork、未知值→Inline、空 model→None、**allowed-tools 映射**——list/string 两形态、cc 名→kloop、scope 限定剥括号、kloop 原生/MCP 名透传、缺省 None);lookup miss 列清单;catalog 列 name+description、空则 None;`expand_body` 的 `$ARGUMENTS`/`$N`(0 索引、缺位空、越界)/`${CLAUDE_SKILL_DIR}`/引号分词/无占位符追加 `ARGUMENTS:`/裸 `$` 原样;`split_words` 引号转义;`commands::run` 的 `/name` 命中展开成 `run_turn`(不记 history)+ 未知列 skills;agent 级端到端(有 skill 时 depth-0 请求带 `skill` 工具 + catalog 进注入首消息不泄正文、触发后 tool_result 是展开正文;**fork skill 派隔离子 agent**——body 到子 agent、父 post-skill 请求只拿结果不含 body、子 agent 无 skill 工具/无 catalog=depth-0 gating;**allowed-tools 限制子 agent**——只带 grep/read_file+read_offloaded、无 bash/write_file);cli `skills_from_roots` 发现优先级 + 去重 + 坏 skill 告警(hermetic 不碰 $HOME)。异步派发契约(plan 26):inbox 四种 `InboxItem`(steer/subagent/program/shell)各自 framing + push/drain 往返 + `watch` generation 唤醒 + stale permit 不误触;`BackgroundExecutions` 并发上限/duplicate registration/stop-vs-completion exactly-once/real-worker shutdown/closed registry/Drop 兜底;`wait_for_activity` 无运行立即返 + 有 pending 立即返**不 drain**;**background spawn 立即返"已派发"非结果 + detached 子完成 reinject 成 `SubAgentResult` 进父 inbox + 腾槽**、**stop_agent 的 Aborted 子不回灌**(端到端派长 bash→stop→断言 inbox 空)、`classify_background` 四态、`truncate_error` 只截长失败;TUI `autowake_ready` 空闲+pending 才触发/运行中不重入;Plan 66 再锁定新 catalog、strict parser、12 个跨资源 stop 负组合与 durable `wf_*` 边界。TUI 审批弹层滚动契约(plan 25):`window_lines` 按偏移取窗口 + 夹偏移自纠 over-scroll + 上下溢出 bool、`scroll_hint` 三态、`confirm_body_lines`/`confirm_option_lines` 拆分(body 含 diff、options 黄色 pin);App 折叠(滚动键 ↑↓/jk/PageUpDown 调偏移不漏输入行、向上不越零、答完换弹层归零);**端到端 headless 渲染**(ratatui `TestBackend` 无 TTY:60 行 diff 进 40×16 真实 Frame,顶部窗口显示 `+1` 不显示 `+60` + 选项 pin + `↓ more`,over-scroll 后自纠显示 `+60` 不显示 `+1` + 选项仍 pin + `↑ more`);diff.rs 截断放宽后契约改为 100 行不截、600 行才触发 remainder。code mode MCP 暴露契约(plan 27):非 defer 时 program 调 source 工具经 gate 跑通、deny 的 source 工具在 program 里同样被拒、defer 时顶层直调弹回但 program 调它跳过 locked 跑通、`program_tool_names` 含 source 名、`run_program` def 的 TS 声明 inline 时含 source 全量签名 / defer 时降级紧凑名单 + 引导、`all_tool_defs` run_program 排在 source 之后;**切片 3 结构化**:program 拿 MCP 工具的 `CallToolResult`(读 `.structuredContent`/`.content[0].text`)、内置仍回 string、`run_program` def 里 source 声明 `Promise<CallToolResult>` + `type CallToolResult` 定义;**glob 例外**回 `string[]` 路径数组(program 拿数组、TS 声明 `Promise<string[]>`)。code mode 契约(引擎层 `kloop-codemode`:async op 桥回 JS Promise、**2-party barrier 证真并发**(串行必死锁)、`parallel` 失败吞 null、`pipeline`(逐项穿所有 stage、失败该项 null、stage 收 prev/item/index、**无-barrier 证明**——若按 stage barrier 则死锁的 gate 用例)、沙箱证明(fetch/require/process/console/XMLHttpRequest 全 undefined + import 拒绝)、结果强制串化(string 原样/object JSON/nullish 空)、程序异常上浮、三种资源杀(CPU 死循环带"CPU time limit"、取消带"interrupted"、内存上限);core 层 `tools::codemode`:**op 层重入真权限 gate**(deny 的 write_file 在 program 内被拒且未落盘 + 同程序里只读 read_file 通过)、`agent()` 真派子 agent(scripted provider 回 final text)、中间结果不进结果(读两次文件只回 summary、原文不泄)、**程序异常上浮但 log 不进结果**、**观测性**(`log()` 实时成 note、op 的 tool_start 行按序夹在两条 log 之间、结果只有 return 值)、`exec_def` 生成 TS 声明(方法签名/enum→union/agent+parallel declare/排除 run_program+run_agent)、`ts_type` 各形态、程序面排除 run_program+run_agent;agent 级:模型发一个 `run_program` tool_use 经 run_turn,断言下一次请求只带 program 的 return 值、不含内部读到的文件内容)。slash 命令契约(`is_command` 检测——`/help`/`/help me`/`/usr/bin` 是命令行、`/`/`/ 空格`/前导空格/普通文本不是;`/help` 列全注册表;`/cost` 对窗口的百分比整串、无窗口文案;`/compact` 摘要 + 计数报告;`/clear` 清 History+todos+inbox 且 cleared=true;未知命令列可用清单;compact `CompactionStats` 计数断言;TUI——idle slash 返 `Command::Slash`+busy 不推 User cell、running 时 `/`-行转 Steer、`System` 成 `Cell::System`、`ClearTranscript` 清转录区;render——`Cell::System` 多行 dim 不截断)。steering 契约(边界注入——steer 在 round 0 工具执行期打入 → 进 round 1 请求、不进 round 0 在途请求、成 `tool_results` 后的 framed user 消息;收尾兜底——final 采样期 late steer 不结束 turn、续跑、队列已清;子 agent 隔离——running 子 agent 请求永不含父 steer、父在自己下一边界交付;TUI running 时 Enter 返 `Command::Steer` + User cell 不结束/不重置 todo)。编辑 diff 契约(**带行号**增/删/改行、远距 hunk 用 `⋮` 分隔且中段上下文不全展、长行 >200 裁剪、大 diff >40 截断文案、write_file 已存在 vs 新建 vs 空文件预览、**edit_file 读文件应用编辑 vs 读不到退化直 diff 两串**、no-op/非文件工具返 None、`ConfirmRequest.preview` 契约:edit/write 带 diff、bash 不带、tui `diff_preview_lines` 按符号着色、cli `color_diff` ANSI、server `approval_denied_then_allowed` 端到端断言 `preview == "(new file)\n+1  x"`)。Task graph/TUI 契约(create/get/update/list/clear 稳定 JSON、revisioned full snapshot、strict empty-object clear、atomic rollover、失败 create 不耗 ID、clear/rollover 不复用高水位 ID、owner string/null 与 blocked_by strict 拒绝、三状态任意迁移、文本/数量预算、多线程 create 唯一、独立 registry 隔离、foreground/background child 的 forged task 调用拒绝、结果正常回 parent、root 显式更新，depth 0 catalog 有五工具而 depth>0 缺席且 runtime gate fail closed、Program 排除、permission/plan mode、create/update/clear 串行与 get/list 并发、ordinary ToolCall 的 started→graph snapshot→completed 顺序、description-only/no-op/失败无 graph event、plain/server/headless 无 public Task projection、TUI revision gate/Ctrl+T/overlay/折叠/CJK/shared overflow budget 且 graph 永不成为 Cell)。自定义 agent 类型契约(lookup 命中/未知报错列清单、tool_available 白名单门 + read_offloaded 例外、hint 列表、agent_type 路由子 agent 的 system/model/过滤后 tools 进录制请求、dispatch 拒白名单外工具、`[agents.<name>]` 解析与畸形字段拒绝)。sandbox 契约(SBPL 整串断言 + `-D` param 表、workspace roots 规范化/字面双份去重、denial 表含 DNS 扩展与 0/2/126/127 边界、`[no sandbox]` 审批标签、auto-allow 分层:contained 跳询问且 opaque 也过 / 同调用不 contained 照问 / deny+安全+ask 规则压过沙箱、escalation 三态映射(Allow/Deny→Approved/Declined、bypass 自动批准不问、无 approver/mock→NotAttempted)、cli `[sandbox]` 解析与畸形拒绝;macOS-only 真 sandbox-run_program 集成:写内成功/写外拦截+hint、保护子路径、disable_sandbox 逃逸、真 listener 判别断网、后台继承 fd 写 + 后台 denial 注释、无 approver 下 contained bash 端到端跑通而逃逸调用被拒、escalation 环批准后裸跑重试成功且拒绝时不劝重试)。fork 契约(前缀复制与跨文件血缘/ts 保留、两分支独立追加整文件断言、非法截点报错带合法点、compacted 两侧截点重放、fork 的 fork、跨分支 offload 不冲突、`--fork` 参数解析)。并行子 agent 契约(文件屏障证真并发——两子 agent 的 bash 互等对方 touch 的文件,串行必超时;失败隔离 + 请求序配对;agent_start/end 配对且标签互异;TUI 事件契约带 agent 字段、App 折叠两 agent 交错事件各归各行、TurnEnded 补 ✗、渲染三态;server 子 agent 通知契约)。deferred 工具契约(阈值边界拆分、碰撞名不进 deferred、select/关键词/坏输入形态、锁定门 + 解锁后放行、call_tool 拆包在并发分类之前、注入契约端到端:defs 缩水 + 名单入首条消息不入 History、解锁集 Arc 共享)。provider 打磨契约(anthropic 请求体断点位置整对象断言、cache off 字节全同、thinking SSE 聚合与三模式请求形态、回放+断点跳过、双轨 usage 缓存字段;openai reasoning_content 契约与出站剥离;responses 请求体/SSE 事件族/翻译/截断/溢出/断流)+ agent thinking 集成 + rollout thinking 往返 + TUI thinking 状态与渲染。web 契约(SSRF 拒绝表、URL 卫生、重定向策略、HTML→text、Brave wiremock、`[web]` 配置与降级)。后台 bash 契约(启动即返、阻塞等待完成与 stdout/stderr 交织、exit code、后台忽略 timeout、interrupt 后仍在跑、kill 确认与二次 kill 报错、block 超时、大输出尾部截断、未知 id、start+success/failure/cancel exactly-once lifecycle、terminal inbox pointer、session shutdown 杀 stubborn child/grandchild、closed registry 拒新 spawn、teardown inbox 无垃圾)。search 契约(三种 output_mode 形态与空结果文案、gitignore/隐藏文件/.git/二进制的取舍、glob+type 过滤与未知 type 报错、-C/-A 上下文行 `-` 分隔、multiline 开关、head_limit/offset 分页与截断文案、500 列单行截断、mtime 新→旧、glob 100 上限、坏正则/坏 glob/不存在路径错误面)+ 并发/权限白名单收编 grep/glob。context 组装纯函数(有无 git 快照整串断言、status 多字节截断边界、预算截断/耗尽/恰好、utc_date)+ agent 注入契约(每请求首条 user 消息且不进 History、predictive 计入注入估算、压缩请求不带注入)+ cli 发现(AGENTS>CLAUDE 优先、根→cwd 顺序、git 根之上忽略、无根只看 cwd、全局层在前、缺文件不报错)+ **指令高级特性**(plan 32:Local 档标签;@import 主文件在前、深度限 5、循环 A→B→A 不重复、外部 import 项目跳/全局放行、缺失 import 告警、prose `@someone` 不告警、围栏代码块内 import 忽略;`.kloop/rules/*.md` 主文件后排序加载、非 md 忽略;`AGENTS.local.md` Local 档排最后、AGENTS.local 胜 CLAUDE.local)。hooks 单元(stdin 事件 JSON 契约、exit 2 阻断且理由 stderr>stdout>status、非 2 退出码在 pre 事件也放行+告警、阻断短路后续 hook、超时/spawn 失败放行+告警、matcher 精确过滤、post 事件上 exit 2 也只告警)+ agent 集成(四挂点真实 turn 触发顺序、pre_tool 阻断成 is_error tool_result 且命令未跑、pre_turn 阻断不采样不记录、stdout 注入形态与位置)+ cli `[[hooks]]` 解析(往返、默认值、8 种畸形拒绝)/ mcp wire 契约(duplex 进程内 mock server:精确握手 JSON、翻页、schema 整对象透传、isError/RPC 错误映射、EOF 断挂账、拒绝 server 发起请求、并发按 id 路由)/ core 缝(合并撞名跳过、警告、外部工具分发与错误映射、readonly 并发分类)/ 权限 mcp 风格名默认询问+整名记忆 / cli `[mcp.servers]` 解析与命名消毒 / server wire 契约 + duplex 协议测试(流式/审批往返/并行不串/同秒 id/忙拒绝/interrupt/协议错误韧性/跨重启 resume)/ tui 事件契约(Ui→channel 序列、confirm 往返、丢 sender=Deny)/ App 状态折叠 / 纯渲染(CJK wrap、工具行折叠、输入光标窗口)/ protocol 线格式契约 / provider wiremock HTTP 契约(SSE 序列进、StreamEvent 断言出)/ tools 全执行路径 / shell 解析契约(word-only、引号拼接、不透明构造、`bash -c` 解包、选项审查、git 注入、wrapper 穿透)/ permissions 管线(deny 胜 allow 与 bypass、安全检查 bypass 免疫、敏感路径不可缓存、ask 规则胜 allow、acceptEdits 边界、glob 规则、两词缓存、AllowAlways 持久化、Opaque 不可缓存)/ history 锚点数学 + 写透 / compact 失败不动历史 / agent 恢复路径 / rollout 往返、标记重放、孤儿修补、跨重启 resume / cli 参数、时间戳、config 往返。纪律:适配器行为变更必须先改契约测试。CI(`.github/workflows/ci.yml`,仓库根)在 push/PR 上强制 fmt --check / clippy -D warnings / test,macOS+Linux;**仓库尚无远端,workflow 只做过本地等价验证,首次推远端后要看它实际跑绿一次**。

**Plan 76 测试分层**：cross-platform pure/unit/TestBackend 锁定 grapheme boundary、hard+soft visual row、display-column goal、exact/narrow cursor、paste atom identity/materialize/recall/steer 与 shared live-chrome/overflow budget；Unix `cargo test -p kloop --test tui_pty` 的 8 tests（含 2 个 support unit 与 6 个真实 PTY scenario）锁真实 binary input、CPR、resize、raw ANSI lifecycle、CSI-u Shift+Enter payload 和 current viewport；physical terminal 的 native scrollback 与 terminal-specific shaping 仍须单独人工判断。Windows 的 `cfg(unix)` 不适用不是 ConPTY pass，CI 仍由三平台 workspace pure gates覆盖。

**Plan 78 terminal dependency/MSRV 分层**：workspace Rust 1.88 与 Ratatui 0.30.2 的 patch metadata 对齐；`Backend::Error` 只沿 generic wrapper/helper 传播，到具体 Crossterm 边界才进入 anyhow。Crossterm `event-stream` feature 保留但输入仍用 poll/read；Unix PTY parser/dev dependencies 不进入 production 或 Windows graph。依赖升级、API 迁移和 parity 是三件事：既有 Unicode/TestBackend/PTY 契约全绿只证明 maintenance/correctness 未退化，不新增 Claude Code parity 或 ConPTY/native-scrollback 证据。

**运行(plan 40 + 46 + 63)**:唯一自动 TOML 配置源仍是进程级 `~/.kloop/config.toml`：provider/model/credential 与 permissions/MCP/web/hooks/sandbox/agents/codemode 均从这里严格解析；`[permissions]` 当前只接受全局 deny/ask，legacy allow 与非空 `KLOOP_ALLOW` 启动即拒绝且不迁移。每个非 mock session 由 canonical cwd 解析 `WorkspaceIdentity`：Git common-dir 决定 ProjectId、checkout/worktree top-level 决定 WorkspaceId；Git 异常时 project policy unavailable 而非 fallback 猜测。durable allow 位于用户私有 `~/.kloop/projects/v1/<ProjectId>/permissions.json`，同项目 thread/linked worktree 通过 registry 看见 live snapshot；WorkspaceSession cache 只属于当前 PermissionSession 的 WorkspaceId partition。global config、OAuth 与 projects state tree 共用 descriptor/handle-relative private I/O，并整体纳入模型工具与 sandbox deny-read/deny-write。TUI/plain/headless/app-server 共享 provider/runtime snapshot，但 server thread 的 mode/cache/approver/background registries 独立；resume/fork 从 stored canonical cwd/model 重建 fresh session 并重新读取当前 project policy。cwd `.kloop/config.toml` 仍完全不探测、不读、不合并。`--mock` 在 HOME/env/Git/store 前进入 hermetic path。详见 plan 40、46、63。

## 三、沉淀的实现教训(新代码沿用)

1. 递归 async 的 Send 推断有共归纳盲区:递归边界必须是签名级类型擦除(`execute_tool` 返回 `Pin<Box<dyn Future + Send>>`)+ 子 agent `tokio::spawn` 成独立任务。
2. offload 编号用进程级全局 AtomicUsize——父子 agent 共用目录,per-实例计数会互相覆盖。
3. 子 agent(depth>0)的文本不流式输出到主 UI,产出走 tool result。
4. cc 的公式移植前先想小参数退化(predictive 负阈值教训)。
5. 压缩/重写类操作失败时必须保证原数据原封不动,测试锁死这一点。
6. 追加型文件的坏尾必须**物理**截断再续写:只做逻辑跳过的话,追加会和半行拼接成一行,之后的数据全部不可达(plan 7 潜伏 bug,7b 修复)。
7. 磁盘 schema 是基础模块里最难改的部分:演化字段(id/parent/ts)要在有存量文件之前落上;性能工程不改格式,可以后补。
8. 安全判定别手写 shell 拆分:字符串 replace/split 版一天内被找出三个注入洞(`$()`、换行、单 `&`),补丁式修补追不完;正解是 tree-sitter 白名单遍历 + "解析不了 = 不可分析 = 永不自动放行"。凡是"分类后放行"的逻辑,分类器必须是白名单而非黑名单。
9. 参考实现互相矛盾时以官方 SDK/spec 为准,不看谁的代码顺眼:MCP stdio 分帧 claw-code 用 LSP Content-Length(错),cc 包的官方 SDK 用换行分隔 JSON(对);跟真实生态互操作的协议细节,权威来源只有 spec 和官方 SDK。
10. 外部注入的名字要过本系统最窄的语法关:MCP 工具名进了权限规则语法(alnum+`_`),消毒时 `-` 也得折成 `_`,否则"允许并保存"写出的规则下次启动解析失败。
11. plan 文件里提炼过的参考语义是二手信息,实现语义契约时要回源核对一次:plan 11 写"退出码非 0 阻断",但 cc/codex 实际是 exit 2 才阻断(理由走 stderr)、其他非 0 = 非阻断失败——"非 0 即阻断"把 hook 自身出错误读成策略阻断,与 fail-open 原则矛盾,上线当天返工。教训 9 说权威来源是 spec 和官方实现,这里的推论是:自己早前的调研笔记也不算权威来源。
12. 抄参考实现的形态前先量它的真实移植成本,`[patch]` 段只是线索不是结论:codex tui 的 fork 增量其实极小(ratatui 仅 +`expose set_viewport_area`,crossterm 仅 +`query_fg/bg_color` 主题探测;scrolling-regions 在上游 0.29 本来就有),真正重的是 vendor 进仓库的 ~35KB CustomTerminal(ratatui Terminal 魔改副本)+ insert_history 自写 scroll-region 命令那套机制。对最小可用,这个体量本身就是不抄的理由;全屏 + 自维护缓冲的决策不变。**(plan 38 切片 0 已推翻末句)**:inline 经核实是**中等工程,非当初以为的「太重」**——上游 ratatui 0.29 原生 `insert_before` + `scrolling-regions` feature 就够,不必 vendor CustomTerminal,不必 fork。当初的误判正是本教训的反面案例:把"vendor 副本很重"错推成"inline 路线很重"。真正躲不掉的只有 CPR/stdin 并发这一集成陷阱(教训 38)。
13. 形态赌"模型行为"时,验收必须覆盖最弱目标模型,并为它留一条**声明过的**通道:plan 16 赌模型肯对 tools 数组外的名字发 tool_use——sonnet-5 行,gpt-5.4-mini 任何措辞都拒绝(模型被训练成只调声明过的工具,不是提示词能修的);解法不是换形态,是加 call_tool 信封兜底 + 分发入口拆包,主路径与权限/hooks/并发/UI 四层都只见真名。cc 旧版的 ExecuteExtraTool 中转看似绕弯,其实就是这个兜底。
14. 抄参考形态前看两个信号:**收敛**与**方向导数**。plan 18 里 cc 与 codex 在"fork = 物理复制前缀,不做跨文件重放链"上独立收敛——两家用完全不同的存储(单文件树 vs 文件级血缘标签)得出同一取舍,这比任何一家的单独选择都有说服力;反面是 codex 的 `thread/rollback` 还在代码里但上游已标 DEPRECATED、正收敛到 fork-by-turn-id——参考库里"存在"不等于"值得抄",一个 API 的存续方向和它本身同样重要。
15. 移植来的启发式判定表不等于完备,要拿本系统最常见的真实场景回测:plan 19 把 codex 的 sandbox-denial 关键词表原样移植后,实测"断网沙箱里 curl"——最常见的网络拦截——报 `Could not resolve host`,表内七个关键词全不命中(codex 自己也有这个洞),模型只能靠猜;修法是带条件的扩展(仅 network_disabled 时 DNS 失败算证据),既补洞又不放大误报。同理 seatbelt 的行为(拦截报错形态、继承 fd 是否受限)全部实测过再写进设计,两处猜测都会猜错(继承 fd 其实可跨界写,后台输出文件因此不用开洞)。
16. plan 里对某机制"成本"的假设,开工时要按**当前真实架构**核算一遍,不能照抄:plan 22 备忘假设子 agent 回灌"靠 JoinHandle 终态回调就够",听着便宜;但现有 task 是**同步 `handle.await`**(parent 阻塞等着、final_text 已作 tool_result 直接回),这个架构下回灌**没有独立价值**——要它有意义得先建整套异步派发(spawn 立即返回 + 完成侦测 + autowake + 注册表),那是 plan 17 片 6 明说"别提前抽象"的大件。回源(教训 14)进一步印证:cc 与 codex 独立收敛于"子 agent 回灌整套依赖异步派发"。结论:一个 plan 的两个消费者若成本差一个数量级,开工时要拆开、只做够独立闭环的那半(step 边界注入机制 + 用户 steering),另半连同它的前置一起挂账留独立 plan。教训 11 说"plan 是二手信息",这里的推论是:连 plan 对成本/依赖的估计也算二手,要对着现有代码复核。
17. 一个参考实现看着吓人的复杂度,开工前要**归因**:是功能本质需要的,还是它选的底座(引擎/框架/平台)连带的?两者可差一个数量级,砍掉后者只需换底座、不是硬啃。plan 24 code mode:codex 版核心引擎 ~3400 行 + sidecar ~3000 行 + `cell_actor` 一半是 observation 状态机 + 每 cell 独立 OS 线程 + `IsolateHandle` 强杀——**这些复杂度绝大多数是 V8(40MB,得移出主二进制 + 管生命周期)催生的,不是 CodeAct 本身要的**。换 rquickjs(几百 KB、进程内、原生 async future↔Promise、内建内存/超时限)直接删掉这一多半,还顺手补上 codex 缺的内存上限。归因的抓手:① 查它选这个底座的**理由**(codex 用 V8 是血统 + Cloudflare 平台本就是 V8 isolate 的红利,kloop 一个前提都不占);② 把**收益**拆到底座上——Cloudflare 自己的数字说"工具→TS API 省 81% token",证明 token 收益来自渐进披露、与 V8 无关(那半 plan 16 已有)。教训 12/16 是"量成本别照抄",这条是其推论:成本要**拆到底座**再量,换底座能让"最重的 plan"的实付复杂度掉一半。真正引擎无关的必然解(嵌套工具重入既有 gate、异步 Promise 桥、TS 声明喂模型、JSON 值边界)才照搬。
18. **能力 ≠ 采用**:一个新机制/工具"能被模型正确使用"(给了意图就用对)和"模型会**自发**选它"是两回事,后者要单独验,且验法是**不点名那个工具**、给一个它本该适合的任务看模型选什么(教训 13 的推广:那里验的是"弱模型认不认声明外的名字",这里验的是"自发选择")。plan 24 真机:不提 run_program、给"数每个文件行数报最长 5 个"的 fan-out,sonnet-5 用 bash 一行流(`find|xargs wc|sort|head`)**没碰 run_program**——**且这是对的**。原因:**新机制不是在真空里跟"逐轮直调"竞争,它同时在跟既有工具抢活**(run_program vs bash vs 直接 `task()`);shell 能表达的它选 bash、agent 扇出直接并发 task 也够。**一个机制的自发采用被"独有生态位"闸住:没有别的工具干不了的活,再强的引擎模型也不会去选。** run_program 的独有生态位 = 编排 bash/直调干不了的工具(MCP/web/带逻辑的 agent 串联)+ 中间态不该进上下文,而这生态位要等 plan 27(MCP 暴露)才打开。**plan 27 打开后已实测印证**:给"10 个词用某 MCP 工具拿统计、报元音最多的 3 个"这类 MCP 扇出 + 聚合任务、**不点名 run_program**,sonnet-5 自发写 run_program(循环里调 10 次 MCP 工具、只回 top-3,10 份中间结果不进上下文)——补上"别人干不了的活"后,聪明模型不再回退逐次直调。推论:评估一个"赌模型自发行为"的功能,先问"它有没有别人干不了的活",没有就先补生态位或加显式引导(cc skill / codex mode),别指望纯工具描述能劝动一个会挑更简单工具的聪明模型。
19. 两条来自 plan 27 的推论。**(a) 同预算的两套机制必须"组合"而非"叠加后互相拆台"**:defer(渐进披露)和 code-mode(工具→TS API)都在省同一份上下文预算。plan 27 备忘原倾向"defer 开时 `run_program` description 仍塞 source 工具的**全量 TS**",听着是"code-mode 作为 defer 的另一解";但那等于把 defer 刚撤下的 N 份 schema 换个地方(一个工具的 description)灌回每轮请求——**code-mode 悄悄拆了 defer 的台**。回源 codex:它 defer 开时把 MCP 工具降级成 `ALL_TOOLS` 紧凑 name+desc,**不给全量 TS**(`build_mcp_tool_exposure`:`search_tool_enabled` 时全部进 deferred)——两套机制**组合**(defer 也压 code-mode 面),不叠加。判据:一个新 surface 消费某省预算机制时,先问"它会不会把另一套省下的又吐回来";会,就让那套机制也作用到新 surface 上。这是教训 11(plan 备忘二手、回源纠偏)+ 14(收敛信号)的一个具体落点。**(b) 门要分"发现门"与"安全门"**:defer 的 `locked()`(没 tool_search 过就弹回)是**发现门**——防的是"模型不知道 schema 瞎调";deny/权限/沙箱是**安全门**。program 调 deferred 工具时该跳过前者(工具已由 `run_program` 暴露给 program=对 program 而言已"发现")、绝不跳过后者。`ToolCtx.from_program` 只关掉 `locked()` 一层,其余全走。判据:给某调用来源开"绿色通道"前,先把沿途每道门分类成发现/安全,只有发现门能按"来源已具备该能力"豁免。
20. 两条来自 plan 25。**(a) 拆一个"容器不够所以硬截"的过渡妥协时,把限制退到最松、但别退到"不设限"**:plan 21 因弹层不可滚,在 core 侧砍 diff 到 40 行;plan 25 弹层能滚后该放宽,但**可滚 ≠ 无边界**——minified 整文件覆盖仍能产十万行巨串,拖慢 wrap/滚动/字符串构建。正解是把"必然截到正常内容的紧上界(40)"换成"只兜病态输入的松上界(500)",不是删掉上界。判据:移除一个为缺失能力打的补丁时,先分清这个补丁在防"正常场景的不便"还是"病态输入的失控"——前者随能力到位而去,后者要留一道松的。**(b) 给一个只读/展示型面板加滚动,会引出一个 plan 没点名的孪生约束:动作区必须钉住**。弹层的**全部意义**是 y/a/p/n 那几个键;内容一旦可滚,选项就可能滚出视野——于是"内容可滚"和"动作条 pin 在容器边"是一对必然孪生,少一个就是坑。抓手是反问"这个 UI 存在的意义是什么",那部分绝不可随内容滚走。落地 = 拆可滚 body 与固定 footer,`window_lines` 保证 body 恰好填满可视高度,footer 接在其后天然钉底。**(c) 无 TTY 也能端到端验交互渲染**:ratatui `TestBackend` 把一帧渲染进内存 buffer、可逐格读回断言,比纯 `window_lines` 单测强得多(证明了布局数学、pin、hint 进边框、over-scroll 自纠的合成结果),把"交互功能只能人工验"缩到只剩"真键手感"。凡渲染逻辑与终端 IO 已分层(纯 `App`+纯渲染函数 + 薄 draw),draw 那层也能用 TestBackend 补一张集成网,不必整层挂账等人工。
21. **要给循环加"外部事件唤醒"前,先看它现有的事件流里有没有一个已经会因同一件事醒来**。plan 26 autowake:异步子 agent 完成后要让空闲的 TUI 主循环起一个交付 turn,我一开始设计了一条新的 `Ui::request_wake` 控制通道(子完成→ChannelUi 发个新 AutoWake 事件→唤醒 select)。但子完成本就会调 `ui.agent_end`,而 `agent_end` 已经是一条走同一个 mpsc 的 `AgentEvent`——它自然会唤醒 ui_loop 的 `select`。于是**新通道是多余的**:真正缺的不是"唤醒信号"而是"醒来后判断要不要起 turn 的条件"(`autowake_ready = 空闲 且 inbox 非空`),把这个纯函数放在每批事件处理之后即可,还顺带天然覆盖了 race(子在父末次 drain 之后、TurnEnded 之前完成——TurnEnded 也是个 AgentEvent,照样把循环唤醒来复查)。判据:实现"X 发生时唤醒循环 Y 去做 Z"前,先列出 X 发生时 Y 已经会收到的信号;若其中任何一个已经会唤醒 Y,就只写"醒来后判断是否该做 Z"的条件,别新拉一根线。这也让 autowake 保持成 TUI 本地关注点、不污染 core 的 `Ui` trait。
22. **收敛的"必然解"照抄形状,但粒度用本项目地基能达到的最优;别把参考库的粒度当成必然解的一部分**。plan 17 片 3 子会话落盘:cc/codex 收敛在"每子 agent 独立文件 + 文件内元数据记父",这个**形状**照抄;但两家的父指针都是 **session 级**(cc 每消息 sessionId、codex SessionMeta.parent_thread_id),那是它们各自地基的产物(cc 的树、codex 的 SQLite 边)。kloop 是单文件线性 rollout + 现成的行 id(`{stem}#{seq}`),于是同一个"记父"能免费做到**行级**——子会话首行 `subagent_of` 指回父**触发 task 的那一行**,审计时能精确定位而非只知道"属于某会话"。判据:回源拿到收敛解后,把它拆成"形状"(必然,照抄)和"精度/实现"(它的地基决定,不一定是你的最优),后者按自己地基重估——有时你的地基支持更细。**附带一个字段语义分界**:跨文件血缘指针不止一种——fork(复制父前缀、`parent` 指分叉点、是 replay 边界)和 subagent(全新独立历史、`subagent_of` 记归属、replay 无关)是两回事,硬塞一个字段会让 list 把子会话误标成 fork;按语义分成两个 skip-if-None 字段,`session_origin` 里定优先级,各自的 remeta/resume 记得清零对方。
23. **参考库把一个事件拆成两个、而你的架构本可统一时,先看这个"拆"有没有解锁更富的 payload——有就照拆,别贪图统一**。plan 17 片 5:cc/codex 都把"回合结束"拆成 `Stop`(主)/`SubagentStop`(子),而 kloop 一个子 agent = 一次 `run_turn`,`post_turn` 本可统一表达两者(post_turn 恰好每子触发一次)。统一更省,但拆开后 `subagent_stop` 能带**子 agent 专属的富 payload**——子会话 transcript 路径(片 3 刚落)+ 结果摘要——这是通用 `post_turn` 塞不进去的(塞了就污染主 agent 的 post_turn 形状);且"主 agent 结束"和"某个子 agent 结束"本就是 hook 脚本想分别挂的两件事。判据:遇到"参考拆、我可合"的形状差异,别只按"我的地基更省"就合;问"拆开的那个分支能不能带只属于它的数据/语义,而合并会逼它挤进通用形状"——能,就照拆。这是教训 22 的另一面:22 是"照抄形状、粒度按地基做更细"(片 3 血缘做到行级);23 是"照抄形状、别为省事把它抹平"(片 5 保住分裂)——两条合起来 = **形状照收敛,增删都要有"这带来能力/精度"的实据,不为省事也不为整齐**。
24. **回源看一个机制,别停在"它有这个类/API",要追它的输入/来源是否真接通——参考库里整套代码都在、却因为来源是硬编码占位而从不生效,照抄就是建个 no-op 摆设**。plan 24 token budget:cc 的 `Budget` 类、`spent()/remaining()/assertCanSpend()` API、每次 agent() 后 `addOutputTokens` 累加——**全都在**;但 `budget.total` 在生产 host 里是硬编码 `null`(`ports.ts:61`/`service.ts:137`,注释"未来从 settings 读"),"+500k" 解析器存在却没接进来。于是 `remaining()` 恒 `Infinity`、硬顶永不触发——**整个 budget 是个为未来预留的 no-op**。plan 27 说"code-mode 只剩 token budget",若照"cc 有 budget"就抄,kloop 会造一个同样空转的摆设(还得先无中生有一个"预算来源")。回源坐实后改判:真正生效的失控保护是 caps(`MAX_TOTAL_AGENTS`/`MAX_ITEMS_PER_CALL` 硬抛),那才照抄。判据:回源一个"可配置/可驱动"的机制,追到它 total/config/source 的**实际赋值点**,确认不是 null/占位;是占位就说明连参考库自己都没真用它,你八成也不需要,或需要先补它缺的来源(而"补来源"往往是另一个 plan)。这是教训 11(plan 是二手)+ 14(收敛才抄)的延伸:**"参考库里存在" ≠ "生效",别把占位当收敛解**。

25. **一轮全项目自审(2026-07-14,7 路并行 agent 精读 + 逐条回码复核)沉淀的几类可复用 bug 模式**——都是"单测过、clippy 绿"却仍潜伏的正确性/安全洞,新代码要照防。**(a) 处理外部/多字节文本时绝不按字节偏移切串**:`html.rs` 的 `decode_entity` 用 `rest[..12]` 找 `;`、`sse.rs` 三 adapter 逐 chunk `from_utf8_lossy`——前者在"`&`+十几个 ASCII+汉字"上 panic(来自 web_fetch 的不可信 HTML,中文页极常见 = 可达 DoS),后者把跨 TCP 分块的多字节字符拆成两个 U+FFFD **污染进历史/rollout 的正文**。正解:按 `char_indices`/完整帧切,不裸切字节;流式解码的正确切点是"缓冲原始字节、只解码完整帧"——帧分隔符(`\n\n`/`\r\n`)是 ASCII,保证不落在多字节序列内部。中文负载把这类 bug 从"理论"变"必现"。**(b) 安全比较要匹配文件系统的真实语义**:`path_is_sensitive` 与 deny glob 都大小写敏感,但本项目跑在 macOS 默认大小写不敏感 APFS 上——accept-edits/bypass 下 `write_file(".GIT/hooks/pre-commit")` 判定不敏感→自动放行→磁盘实为 `.git/hooks/pre-commit`→下次 commit 提权。判据:凡"路径→是否敏感/是否命中规则"的比较,先问运行平台的 FS 折不折叠大小写,折叠就得 `to_ascii_lowercase` 再比(Linux 上 `.GIT` 是不同文件、不折,`cfg!(macos/windows)` 门控)。**(c) detached task 持 strong `Arc<Owner>` 会把 Owner 的 `Drop` 清理变成死代码**:后台 shell 的 `monitor` 持 `Arc<BackgroundShells>`,于是"有 shell 在跑→Arc 不归零→Drop 不发火→全退出后才发火但 status 全非 Running→`kill_group` 分支永不执行",session 结束时残留进程无人回收(server 模式泄漏)。判据:需要"owner 被释放就触发 teardown"时,detached task 必须持 `Weak`、用时 `upgrade()`(拿不到就是 owner 已走、teardown 已由 Drop 负责)。**(d) 深度/资源受限的解析器耗尽预算时必须 fail-closed**:`analyze_bash` 的 `bash -c` 解包超 `MAX_UNWRAP_DEPTH` 后把没展开完的 `["bash","-c","rm -rf /"]` 当**可信平文命令**,`argv_is_dangerous` 只看 `bash`→漏、bypass 模式自动执行,破了"安全检查 bypass 免疫"。正解:上限处仍是包装形态就返回 `Opaque`(不可信、永不自动放行)。**(e) 续跑/累积型交付别只取末次**:截断续写恢复的 `final_text` 只取末轮文本,而子 agent(`stream_text=false`)交付**只**经 `final_text`——长答案撞 max_tokens 后前段永久丢;需累加每轮。**统法**:这五条的共性是"正常路径都对,边界/不可信/平台差异处才露",单测容易只覆盖正常路径;写这类代码时主动列"多字节输入、大小写变体、owner 提前释放、预算耗尽、被截断"五种边界各补一个测试。(修复见 commit `bfb3efc`/`4789d63`/`625e1f6`;低危与重复代码清理挂账。)

26. **回源看某家的字段/机制,要分清"它的内部实现"和"它对外发布的规范"——尤其当你的目标是跟那个生态兼容**。plan 28 skills:plan 备忘(读 cc 源码)记了 16 个 frontmatter 字段,含 `when_to_use` 作 AI 匹配依据;但用户一句"skill 有规范、下载了就能用"点破——公开 Agent Skills 规范只有 `name`+`description`,**`description` 才兼任匹配信号**(既"做什么"又"何时用"),`when_to_use` 是 cc 私有实现细节,真·从生态下载的 skill 根本没有它。照 plan 备忘做,常驻上下文的匹配字段就会挂在一个真实 skill 不存在的键上、且渐进披露的形状偏离规范。判据:当需求含"兼容生态/下载即用"时,核字段/格式要对着**对外规范**(官方 docs/spec),不是对着某家的源码——源码里有的字段可能是私有超集。这是教训 9(权威是 spec 非顺眼代码)、11(plan 是二手)在"生态兼容"场景的合流:**要兼容的是规范,不是某个实现**。附带一条依赖决策:kloop 一路躲 YAML 依赖(agents 走 toml、slash 取首行),但 skills 这次躲错了——价值恰在"任意合规 frontmatter 都能解析",自写解析器会在冷门 YAML 上破坏"下载即用",该引 `serde_yaml_ng`(第 2 个为功能引入的依赖)。**躲依赖的纪律要让位于功能的核心承诺**。skill 复用 discover 门的语义边界(见 plan 28 完成记录教训 3):取注入骨架(catalog 搭 `injected_context`)、不塞 unlock 门(skill 是"激活 prompt"、discover 是"解锁 def",语义不同),inline 用 tool_result 回灌正文而非新注入机制。

27. 两条来自 plan 28 片 2。**(a) plan 自身不同节可能自相矛盾,以"核心承诺 + 现有架构"仲裁,别只读「建议切片」硬做**:片 2 建议节列 `allowed-tools`,「不做」节又把它列挂账。停下判断而非硬做——锚点是"下载即用"承诺:公开 skill 的 `allowed-tools` 用 **cc 工具名**(`Read`/`Bash`),与 kloop 的 `read_file`/`bash` 不对应;当**限制**注入会让下载来的 skill 子 agent 无工具(废掉承诺),当**授权**注入是供应链风险(声明 `[bash]` 免询问),两头破承诺,故留片 3(先定 cc→kloop 工具名映射 + 限制/授权定性)。教训 11(plan 二手)推论:plan 内部结论也会打架。**(b) "全深度可用"的作用域决策,真机跑一次多-agent 场景才看出隐藏成本**:skills 片 1 图省事设 all-depth(catalog 全深度注入),单测全绿看不出;fork 片 2 真机一跑暴露"子 agent 也灌 catalog + fork 子 agent 自我 re-trigger"——catalog 进**每个**子 agent 每请求是持续 token 浪费。skill 本是顶层编排特性(同 task/run_program 都 depth-0),收敛 depth-0 后既省 token 又去 re-trigger。判据:给新特性定作用域/深度时,先看现有同类特性(task/run_program)的档位,新特性八成同档;拿不准就跑一次多-agent 场景看它在子 agent 里的实际开销,别只信单测绿。是教训 21(先看现有信号)+ 18(能力≠采用要真机验)的合流。

28. 两条来自 plan 29 片 1(图片输入)。**(a) canonical 内部形状要选"下游白嫖最多"的那个,一整条轨 + 持久化就能零改动**:kloop 的 `ContentBlock::Image` 直接定成 **Anthropic wire 原形**(`{type:image,source:{type:base64,media_type,data}}`),于是 anthropic 适配器(`serde_json::to_value(messages)` 生 serialize)**零改动**、rollout 内联**零改动**、offload **零改动**(`record` 的 offload 只判 `ToolResult`,image 天然不 spill)——只有 openai-chat / responses 两轨要翻译,而它们本就在边界翻译每一种块。判据:定一个跨多个下游(适配器/持久化/记账)的 canonical 类型时,选**下游最多能原样透传**的形状(通常 = 你主轨的 wire 形),让"要改的地方"收敛到本就负责翻译的边界;这是 plan 15 thinking"canonical=anthropic 形"的推广。**(b) "为未来预留"的字段,若当前入口永不给它非默认值,就是死字段——别提前加;但要和磁盘信封字段分开**:plan 倾向"内部 Image 块带 `Option<detail>`",但片 1 CLI 不暴露 detail → 它恒 `None`,openai/responses 只会填常量 `auto`——加这字段纯属占位(教训 24 的近亲:别造从不生效的摆设)。改判:**不加字段,两轨发常量 `"auto"`**;未来真有来源(view_image / CLI 暴露)再给块加 detail,**内容块加字段 serde 天然前向兼容**(旧 rollout 缺字段 default 兜),晚加不迟。关键分界——这**不**违反教训 7("演化字段要在有存量前落上"):教训 7 说的是**磁盘信封字段**(id/parent/ts,改它要迁移存量文件);detail 是**内容字段**,serde default 兜底,加它不碰存量。判据:一个"预留字段"该现在落还是挂账,看它是**结构/信封**(改要迁存量→现在落)还是**内容**(serde default 兜→有真来源再加)。附验收技巧:验"模型是否真做了 X"(这里真看到图),给一个它不可能靠猜答对的负载(PNG 里画随机秘密词 `KLOOP-VISION-7F3Q`),读出=铁证——是教训 18(能力≠采用要真机验)的验法细化。

28. **跨生态翻译一层标识符时做"开放映射"(命中改写、未命中透传),不是"封闭映射"(白名单丢弃)**。plan 28 片 3 `allowed-tools`:公开 skill 用 cc 工具名(`Read`/`Bash`),kloop 用 `read_file`/`bash`。若只"映射表命中才收、未命中丢",kloop 原生名(`read_file`)和 MCP 名(`srv__x`)会被误丢 → fork 子 agent 工具限制过紧、废掉 skill。正解 = 映射已知 cc 名 + **未知名原样透传**(同时认下载来的 cc 名与 kloop 原生/MCP 名),再 fail-soft(限制过紧只是少个工具、模型报"用不了",不静默腐蚀)。cc scope 限定 `Bash(git:*)` 剥成裸 `bash`(kloop 靠权限规则 scope、不靠 skill 工具表)。判据:把外部生态的标识符翻译进本系统时,默认透传未识别的、只改写认识的——封闭白名单会把"本系统原生就对的"也误杀。是教训 26(要兼容的是规范不是实现)在"标识符层"的落点。

29. 三条来自 plan 29 片 2(工具读图 + `ToolResult` String→blocks)。**(a) 把一个到处被读成 `String` 的字段升级成"文本或结构"二态,选序列化能对齐外部 wire 的 enum,前向兼容白送、改动面最小**:`ToolResult.content` 从 `String` 撑成 `enum ToolResultContent{Text(String),Blocks(Vec)}` `#[serde(untagged)]`——Anthropic 的 `tool_result.content` 本就是 `string|array` 二态,于是 Text 序列化裸字符串(旧 rollout `content:"…"` **反序列化天然回 Text**,零迁移)、Blocks 序列化数组(anthropic 轨零改动)。配 `From<String>`/`From<&str>`(构造点 `.into()` 不改)+ `as_text()->Cow`(所有"只要文本"的下游[offload/hook/codemode/降级占位]一个方法收口)。**执行层只让唯一能返非文本的工具(read_file)升级返回类型、其余仍返 String 统一包 Text**,把改动挡在一个 arm。判据:给贯穿字段加"第二形态"时,优先找一个序列化恰好对齐你主轨 wire 的容器(untagged enum 常中),旧数据前向兼容和主轨零改动就一起白送;别改成"所有旧站点都要遍历"的形态(如裸 `Vec<Block>`,String 站点全炸)。是教训 28(a)(canonical 选下游白嫖最多的形状)在"字段升级"方向的对偶。**(b) 回源"哪家怎么做"要读到它对外发的真实形态,别停在 plan 备忘的一句概括**:plan 回源结论记"cc 的 MCP 结果可带 image",据此以为 cc 靠 MCP 读图;真读 `FileReadTool.ts:650-666` 才发现 cc 是**一个 Read 工具判 MIME/magic 读文本/图/PDF/notebook**,读图直接返 `tool_result.content:[{type:image}]`——两家在"单 Read 判 MIME(cc)vs 单开 view_image(codex)"上是分歧,plan 备忘把 cc 侧记漏了。用户连问三次"cc 是怎样的",逼出逐处真读。判据:设计决策要落在"某家怎么做"上时,`grep` 到那家的**工具定义/wire 序列化点**亲眼看,plan 的一句话概括常漏掉主路径(教训 11 二手,这次的具体形态:漏的是"主工具本身就干这事")。**(c) 主家为边缘轨做的省事降级,搬到你这条轨是正经副轨时要重估——降级方案按"该轨在你项目的地位"选,不照抄主家**:tool_result 内嵌图,cc 的 openai-chat 轨直接**丢弃**图(cc 主轨是 Anthropic,Chat 是边缘轨,丢了无所谓);但 openai-chat 对 kloop 是**正经副轨**,丢弃=该轨读图彻底失效。故破例不随 cc、取 codex 的**搬运**(tool 消息留占位 + 图另建紧随 user 消息带 data URL,信息不丢)。落地还白捡一个结构红利:kloop 一轮 tool_result 本就聚在一条 `Message::tool_results`,`to_openai_messages` 循环内 tool 消息先 push、图攒到末尾随 user 消息 push,**天然满足** OpenAI"tool 消息紧跟 tool_calls、user 消息延后"的排序,不用 codex 跨 Message 的 `pending` 缓冲。判据:抄某家的"降级/丢弃"策略前,先问"这条轨对它是主是边、对我是主是边"——同一条轨在两个项目的地位不同,主家能丢的你可能丢不起。附真机验收细节:验收 prompt 别用"secret token"这类词(gpt-5.4-mini 误判为敏感直接拒答,与 kloop 无关),换中立措辞("转写大号粗体标题")即读出;是教训 18 真机验的一个坑点。

30. **回源一个有争议的能力,除了"谁做了/怎么做",一定要问"谁明确**不**做、以及他不做换来了什么原则一致性";三家相反(非收敛)时,"不做"也是一个正当结论,常是更保守项目的选择**。plan 30 write_stdin(往活的后台进程写 stdin):codex 唯一建了(`unified_exec`,且 `write_stdin` 的 `pre_tool_use_payload → None` **放行**——会话在 `exec_command`/spawn 那一刻过一次门就够);cc、claw **明确不建**(cc 所有 `stdin.write` 全是内部用途、无面向模型的工具,后台模型是"auto-backgrounded a long-running **blocking** command",观测型非交互)。关键:cc 的"不建"不是没想到,是**功能层的取舍**——它有更强的权限/审计契约(每条 bash 都过分类器),而"往已在跑的解释器写 stdin"埋三坑:① 不过门的输入通道 = REPL 逃逸(后台 `python3 -i` 过了 bash 门,再 `write_stdin` 喂 `os.system("rm -rf")`,喂进去的内容永不面对分类器);② 裸管道对真交互程序(`ssh`/`psql`/`vim` 探 isatty/行编辑)是半吊子,要 PTY 才不脚枪(codex 专门有可选 `tty` 参数就是此故);③ 跨 turn 的活会话是隐藏可变状态,难审计/resume/压缩。codex 与 cc 是**相反的赌注**,不是"codex 领先、cc 没跟上"。**选边的锚点是本项目已有的核心契约**:kloop 的权限门比 codex 强(危险 bash 会问),而 write_stdin 放行会在门后开一条逃逸道,违背 kloop"门上看到的=实际跑的"——故选 cc,plan 30 标不做(要交互走"重构成一次性命令 `python3 -c`/heredoc/管道",kloop 今天就支持;真有痛感再重启,且届时连 PTY 一起做 + 重估权限门)。判据:是教训 14(独立收敛才照抄)的反面——**分歧时别默认"有的那家是进步",按本项目最硬的契约(这里是权限可审计性)仲裁,可能选"不做";而"某家明确不做"要追它不做换来的一致性,那是和"某家做了"同等的信息**。

31. **一道"每调用一问"的保护门,遇到一次碰一堆目标的新消费者时,要把同一条判定改写成对结果集的过滤,别硬塞进 ask;且复用已有规则词汇,让用户一条规则覆盖所有读路径**。plan 31 grep/glob 路径级保护:kloop 的 read deny(`read_file(**/*.pem)`)+ 敏感路径(`.env`/`.ssh`/…)原来只在 read/write/edit_file 的**权限门**跑(一路径一问),而 grep/glob 一次遍历读一整棵树、顺手把 `.env` 内容读进上下文——门那套"单路径 ask"粒度根本不适配(一次问几百个文件?)。正解照 cc 的 `getFileReadIgnorePatterns`:同一条"读可及性"判定(`Permissions::read_path_blocked` = 敏感 **或** 命中 `read_file` deny)在 grep/glob **收集结果时对每个命中文件跑一遍、命中即剔除**,末尾报 `[N path(s) hidden]`(不静默骗模型"没有")——是**输出过滤**不是 ask。两个可复用判据:**(a) 保护的"表达形态"跟着消费者的"作用粒度"走**——门(单调用)用 ask,批量读(树遍历)用结果集减法;同一条安全判定可以有两种投影,别因为门是 ask 就逼树遍历也去 ask。**(b) 扩一条保护到新工具时,复用已有规则词汇、别新造平行规则形**:痛点原话是"用户写了 `read_file(**/*.pem)` deny 期望它挡住所有读",正解是让这条 read deny 对 grep/glob **统一生效**(cc"读忽略集,读类工具统一尊重"),而不是逼用户再学一条 `grep(**/*.pem)`——`Rule::matches_path("read_file", …)` 原样复用,连 whole-tool `read_file` deny 也顺带命中全部(read_file 被 deny 时 grep 读内容是同一能力)。附一条模式覆盖纪律:只有 `allow_all`(`--mock`/测试)不过滤,`--permission-mode bypass`**仍过滤**——对齐权限门 deny/safety check 的 bypass 免疫(读 deny + 敏感是安全属性,不被 bypass 盖过)。是教训 25(b)(安全比较要匹配真实语义)+ 教训 19(b)(发现门 vs 安全门分类)的合流:同一安全判定,按消费粒度换投影,别新造门也别漏掉旁路读口。

32. **回源要核对的不止"做了的那家",还有 plan 说"没做的那家"——否定断言("某 ref 无此特性")和肯定断言同样是二手,而验证它常直接翻转"收敛强度",进而改变该不该做**。plan 32 指令高级特性:plan 回源备忘记"claw 无",据此把 @import/rules/local 都判成"cc 一家、弱收敛、抄一家按需裁"。真读固定历史快照 `claw-code@b71afddae100ced324457337925a694686b8fef2:rust/crates/runtime/src/prompt.rs` 的 `discover_instruction_files` 才发现 claw **有** `.claw/rules`+`.claw/rules.local` 目录 + 叠加式 `CLAUDE.local.md`,只是没有 `@path` 展开——于是"rules 目录 + local 覆盖"从 cc 一家变**cc+claw 双家收敛**(信号强度按教训 14 直接升一档,更该做),只有 `@import` 才真是 cc 独有。**否定断言最省事也最容易漏**(没做的那家你根本不会去它代码里找,一句"无"就带过),但它恰恰决定收敛计数。判据:plan 里"某参考不做 X"要和"某参考做了 X"一样回源核对一遍,尤其当这条否定正被用来论证"弱收敛/抄一家"——它错了,整个"做不做/抄谁"的判断跟着错。**附带两个同 plan 的具体纠偏**:①同一参考文件里**头部 docstring/模块注释可能与代码相反**——cc `claudemd.ts` 头注释写"included files 排在 including file 之前",但 `processMemoryFile` 代码是主文件先 push(注释"parent before children"),以**可执行路径**为准(教训 11 的更细一层:不仅"自己的调研笔记"是二手,参考库**自己的文档字符串**相对它自己的代码也是二手)。②**别把参考的降级做得比它更吵**:cc 的缺失 @import 全静默(避免 prose `@mention` 刷屏),plan 却要"缺失告警";解是折中——**仅 spec 文件样(含 `/` 或 `.`)才告警**,给 typo 反馈又不被 `@someone` 刷屏,是教训 15(移植的判定要拿真实场景回测)在"告警噪声"维度的落点。

33. 五条来自 plan 35(worktree 隔离)。**现行受管根就是 `.kloop/worktrees/<encoded>`,分支前缀 `kloop-worktree-<encoded>`(见本文件顶部「plan 35 修正」条与 `core/src/worktree.rs:49/59`)。Plan 56 曾为追 cc exact parity 换成 `.claude/worktrees` + `worktree-<name>`,2026-08-31 已回退。下文 (d) 提出的「挪到 `.kloop-worktrees/` 躲开敏感路径」是当时的中间方案:最终选择留在 `.kloop/` 内并付三处敏感路径豁免的代价,所以 **(d) 的判据仍然成立,它的结论已不是现状**。** **(a) plan 说"把 X 换成 Y"前,先核 X 在本仓是不是一级、下游真读的字段——常见是隐式进程全局,得先提成 Config 字段并穿进每个消费点,才谈得上"换"**:plan 说"子 Config 的 cwd 换成 worktree",但 kloop 根本没有 `Config.cwd`——bash 不 `current_dir`、read/write/edit_file 拿裸 path、grep/glob 默认根 `"."`,全部隐式吃**进程** cwd(主 agent 与进程 cwd 恰好相等,一直没暴露)。要真隔离得先把 cwd 提成 `Config.cwd` 并穿进 6 个工具的 IO(锚定/`current_dir`/根默认)。判据:plan 的"换个 X"若 X 是权限/沙箱/上下文这类锚点,先 grep 它现在到底存在哪、谁读它——大概率是进程隐式态,真实工作量 = 提字段 + 穿全链,远大于"改一处赋值";提字段时让主 agent 取旧的进程值,存量行为逐字节不变、只新路径分叉。**(b) 用 `allow_all` 的 mock 测试测不出任何"门/沙箱相关"的正确性——碰 cwd/权限/沙箱的特性,真 key(或带真门的)验收不可省,且验收要磁盘/git 复核别信模型 narration**:plan 35 三个致命 bug(绝对路径逃逸、`.kloop` 敏感路径撞规则、并行建树竞态)全被 `Permissions::allow_all()` 的"短路一切门"藏住了——单测全绿,一上真 key headless 全崩。且模型嘴上说"写成功了/被 sandbox 拒了"全不可信(教训 17 的具体复现:磁盘一看主仓没变/worktree 空,才是真相)。判据:一个特性只要触到权限门/沙箱/敏感路径判定,mock(allow_all)绿等于没测那一层;必须真 key 或构造带真 `Permissions` 的用例,且结论落在 `git status`/文件内容上,不落在模型自述上。**(c) 换 cwd 锚点,要连"模型看得见的那份 cwd"一起换(system 环境块里的 `Working directory:` 行),否则模型据旧 cwd 拼绝对路径绕过你所有内部锚定**:内部把 `Config.cwd`/权限/沙箱都指向 worktree 了,但子 agent 继承的 system 环境块还写着**父** cwd,模型看它拼出 `/父仓/out.txt` 的绝对路径,`resolve_path` 对绝对路径直接透传→写穿 worktree 落回主仓。锚点有"内部解析用"和"喂给模型看的"两份,后者漏换就是逃逸口。判据:凡 rebase 一个"既驱动内部解析、又被写进 prompt 给模型读"的量(cwd 是典型),两份都要改;只改内部解析那份,模型会用它看到的旧值把你绕过去。**(d) repo-local 的托管目录选址,要避开本系统自己的受保护路径组件**:worktree 建在 `.kloop/worktrees` 看着顺(codex `.codex/worktrees`),但 kloop 把 `.kloop` 设成了权限门 + 沙箱双重保护的敏感路径,于是 worktree 里**每次写**都被判"写 kloop 配置"→安全检查 bypass 免疫→headless 无 approver 直接拒。挪到 `.kloop-worktrees/`(不含 `.kloop` 组件)一刀躲开两处,比在两个安全判定里各开 `.kloop/worktrees` 白名单(在安全码里挖洞)干净。判据:给托管目录选址时,拿它的每个路径组件过一遍本系统的敏感路径/只读子路径表,撞上就换名,别去安全判定里加碳例外。**(e) 对同一 git 仓的并行变更(worktree add/branch/remove)要进程级串行化**:两个并行子 agent 同仓 `git worktree add`,ref 与 worktree-admin 锁互踩,一个静默丢树(现象诡异:两个都"成功"但只剩一棵)。加一把进程级 `WORKTREE_LOCK` 串行化建/拆的 git 变更(纯读探测不锁)。判据:凡多任务并发对同一仓跑会拿仓锁的 git 子命令,默认串行化那几步——git 的锁失败常是静默半成功,不是干脆报错,靠重试都难兜。

34. **一个"会话级"副作用要挂就挂在**所有**前端入口,别只挂主要那条——kloop 的会话有三条独立路径(TUI/plain/headless),漏一条就在那条上静默失效**。plan 35 切片 2 的 `--worktree`(启动 enter + 结束 finish):初版只在 `tui::run` 和 `plain_main` 挂,忘了 headless(`--headless`)是**第三条独立会话路径**(不复用 tui/plain,自己构造 cfg + `run_headless`);`--worktree --headless` 于是 enter 从没发生、模型在主仓写、真 key headless 一测就写穿主仓(单测测不出——测的是工具层 dispatch,不是 CLI 入口接线)。三条路径各自构造 Config、各自跑 turn,没有公共"会话开始/结束"钩子,所以任何"整个会话前做 X、结束做 Y"的副作用必须三处都挂。判据:给会话级行为(worktree、审批模式、启动/退出清理)接线时,先 grep 本系统所有"构造 Config + 跑 run_turn"的入口挨个挂;漏的那条在只测单路径的单测里看不出,要在该路径真跑一次(教训 18 的真机验 + 教训 21 的先枚举现有路径,在"入口接线"维度的合流)。

35. **参考库把子系统 B 折进子系统 A 时(cc 的 commands→skills,`loadedFrom:'commands_DEPRECATED'`),kloop 落法应是"给 A 加第二发现根/第二形态"而非重建独立 B——顺收敛方向、机制近零新增**(plan 36:`.kloop/commands/*.md` 不是 `commands/custom.rs` 独立系统,而是 skills 注册表的 `SkillSource::Command` 第二发现根,复用全部展开/触发/slash)。这是教训 14"方向导数"在"两系统合一"上的具体形。落地两个可复用手法:**(a) 轻量变体共享构造器、只在必须处分叉**——`parse_command` 与 `parse` 抽出共享的 `Frontmatter::into_skill`,只在"名从文件名 vs frontmatter""description 可省取首行 vs 必填"两点分叉,别复制整条 parse;**(b) 用"谁能调"一个维度区分来源,把作用域下放给调用方**——`lookup` 从吃 `&[Skill]` 改吃 `impl Iterator`,slash 路径传全部、`skill` 工具传 `filter(model-invocable)`,一个函数两处用,而不是加第二个 lookup 或在工具里补判。判据:plan 说"给 X 领编号/做独立系统"但回源发现参考已把 X 并进现有 Y——别照旧 plan 建 X,改成 Y 的一个发现根/形态位,差异用一个枚举字段(`source`)承载、共享路径尽量多。

36. 两条来自 plan 36 二片(`!cmd`/`@file` 注入)。**(a) 真 key 验收前必须重建被测二进制——`cargo test`/`cargo build -p <lib>`/`cargo clippy` 都不产 `target/debug/kloop`,跑陈旧二进制会得出"功能根本没生效"的假象**:plan 36 二片首跑真 key,模型答案里注入"没生效"、rollout 里 `!`echo…`` 标记原样、无文件内容——一度以为 `commands::run` 的接线错了。真因是 `target/debug/kloop` 还是首片(注入前)的旧二进制:`cargo test` 只建 test-profile、`cargo build -p kloop-core` 只建 lib、`clippy` 不产物,`bin` 从没重建。`cargo build -p kloop` 后立刻闭环。判据:真 key/手动验收前显式 `cargo build -p kloop`(或跑 `cargo run -p kloop`,它保证先编);别拿上一次 build 留下的 `target/debug/kloop` 验新代码,rollout 磁盘复核也救不了你——它忠实记录的是旧二进制的行为(教训 17"以磁盘复核"的前提是磁盘产物由**新**代码写)。**(b) 一个"展开期有副作用"的步骤(执行 bash / 读文件)不能塞进纯函数,但要复用工具层的门,就给它建一个最小 ToolCtx**:`expand_body` 是纯的(只做字符串替换),`!cmd`/`@file` 要过权限门 + 跑 bash + `read_path_blocked`,这些要 `ToolCtx`。落法不是把门逻辑复制进 `commands`,而是新 `inject.rs` 在 `tools` 内、对外露一个 `expand_slash_injections(body,cfg,cancel)`,内部建 depth-0 ToolCtx(UI 用 no-op `SilentUi`——bash 执行不碰 ui、审批经 approver 不经 ui,所以 no-op 不撒谎)复用 `check_call`+`bash_tool`。判据:slash 层要做"带门的副作用",别把门搬过去,把副作用留在 `tools` 里、给它造一个最小 ToolCtx(no-op UI 合法当且仅当该路径不经 ui 输出);门的语义(deny/安全/approver/sandbox)一行不改地复用,才不会出现"第二套弱化的门"。

37. **把宽回调 trait 收敛成单事件流时,"行为不变"的判据是各前端投影出的旧 wire/输出逐字节不变,不是"看起来等价"——三招保住它**(plan 39 切片 0:`Ui` 的 `text_delta`/`tool_start`/`agent_start`/… 收敛成 `emit(&Event)`)。**(a) 旧默认降级集中进一个 `Event::as_note()`**:老宽 trait 的一堆默认方法(把 tool_start/agent_start/todo/cwd/mode 都降级成 note)不是删掉,是搬进 `Event::as_note()` 一处,逐字复刻旧 note 串;只渲染文本+note 的前端(plain/headless-text)`emit` 里 `match` 文本 delta、其余走 `as_note`,等价旧默认且只有一份。**(b) 契约测试里的"人造值"会骗你——以真实产生路径为准**:旧 `--json` 契约测试给 `tool_start` 传的 `summary` 是手写的 `"ls"`,但真实 `run_one` 一直传的是 `input.to_string().take(120)`(完整 JSON);收敛后各前端从 `Item::ToolCall.input` 重算 `tool_summary`,真实 wire 一字不差,只有那个**测试的人造 summary** 要跟着改成真值。判据:改造前先分清测试断言里哪些是"真实线格式"、哪些是"图省事的测试常量",后者不算行为。**(c) 流式 message/reasoning item 必须 delta 驱动(首个 delta 才 `ItemStarted`,`BlockDone` 才 `ItemCompleted`),不能在 `BlockDone` 无条件开 item**——否则不流式的 provider(无 delta、只有 BlockDone)会凭空多出前端从来没收到过的 item(Anthropic display=omitted 的空 thinking 块尤其),破坏"不变"。附带一条设计边界:turn 括号(TurnStarted/Usage/TurnEnded)**不走 `emit` 缝**,由各前端 worker 在 `run_turn` 前后自造——`Event` 是"core 缝 + 前端 worker"双生产者的共享词汇,不是纯粹的缝类型;server 的 turn/started..completed 括号仍由 worker 直发(命令路径不跑 run_turn 也要括号)。

37. 三条来自 plan 37(plan mode)。**(a) 一个"会话内会变、且要被多个副本共享"的状态,别放成 `Copy` 字段——放 `Arc<Atomic*>` 共享单元,让每个副本(`rebased`/clone)克隆 Arc 而非值**:permission `Mode` 原是 `Permissions.mode: Mode`(Copy),plan 档要能运行时切(shift+Tab/exit_plan_mode)又要 worktree 子 agent 的 `rebased` 副本同步看到——若还 Copy,`rebased` 拷的是切档前的旧值,base 改档 worktree 侧看不见,plan 档在 worktree 里静默失效。改 `Arc<AtomicU8>` 后 `rebased` 克隆 Arc 共享同一单元,一次 `set_mode` 全场(base/worktree/子 agent)可见——因为 mode 语义本就是"会话全局",数据结构要匹配这个语义。判据:给一个既有多副本(rebase/clone)又会运行时变的状态选类型,先问"改一处该不该全场生效";该,就 Arc 共享单元、副本克隆 Arc,别 Copy 值(Copy 会在你没注意的副本里留旧值)。**(b) 硬门的层序要按"最严承诺优先"排,不能机械照抄参考的层序**:plan 备忘顺口写"deny/安全检查仍最先",但 plan 档的只读承诺比安全检查更强——若安全检查在 plan 之前,plan 档里一条 `rm -rf` 会先弹 `[destructive] 批准?`,用户点是就跑,破了"plan 档绝不改任何东西"的硬承诺。正解:plan 拒绝放在 deny 之后、**安全检查之前**——破坏性命令在 plan 档是直接"不"、连问都不问(严格更安全,不违背"安全检查不被弱化"的精神,只是让它在这条路径上无机会放行)。判据:往分层门插一层时,别只看参考的层号,按"这层的承诺有多硬"重排——更严的承诺要压在会"问一下就放行"的层之上,否则那层的"是"会捅穿你的硬承诺。**(c) 一个会话内会 toggle 的状态,不能拿它增删"会话内须字节稳定"的东西(工具 defs 数组按 prompt-cache 要求会话内恒定)**:exit_plan_mode 只在 plan 档有用,直觉想"只 plan 档才 advertise";但档位会 toggle(shift+Tab/exit),按当前档位增删工具会让 tool defs 数组会话内变动、破 prompt cache(kloop 明确要求该数组会话内字节稳定)。落法:**无条件** advertise(depth-0),非 plan 档调用时工具自身清晰报错——用"运行时状态判断"替"改静态 defs"。这跟"系统提示的 plan 指引要动态注入"是同一张判据的两面:**动态的东西(档位)驱动动态载体(每请求合成的注入消息、工具运行时自检),不驱动静态载体(会话稳定的 tool defs / system 前缀)**;注入消息本就每请求重算(mode toggle 时它变、cache 只 miss 一次,可接受),tool defs 数组必须恒定。判据:一个功能的开关会在会话内变时,先分清它要落到"每请求重算的动态面"还是"会话恒定的静态面",别把 toggle 态焊进后者。
38. 三条来自 plan 38 切片 0(TUI inline 迁移)。**(a) 异步 stdin reader 与"发 CPR 的绘制"不能并发抢 crossterm 内部锁——用 `poll(timeout)+read` 的专用线程,别用 `EventStream`**:ratatui inline 的 `with_options(Inline)` / resize 都会 `get_cursor_position()` 发 `ESC[6n` 并同步读应答;而 crossterm `EventStream` 的后台线程空闲时**在 `poll_internal(None)` 里持内部 reader 锁阻塞等输入**,CPR 用带 2s 超时的 `try_lock` 抢同一把锁 → resize 必挂 2s/失败。上游 ratatui 自带的 inline 例子给了标准解:专用线程 `poll(200ms)+read()` 把事件送 channel,poll 超时**周期性释放锁**,CPR 至多等一个 poll 周期(<2s)就拿到锁,无死锁、无 fork。判据:要在同一进程里既异步读 stdin 又做"会往 stdin 发查询再读应答"的绘制,读侧绝不能用"空闲持锁阻塞"的 reader;用带超时的 poll 循环让锁有释放窗口。**(b) 上游 ratatui 0.29 不能运行时改 inline viewport 高度(`set_viewport_area` 私有,`resize` 只按创建时的 `Inline(h)` 重新钳制)——这正是 codex fork 它的原因;不 fork 就用满高 inline + 溢出提交**:想要 cc 那种"底部小 live 区、历史在上方流动"的观感需要动态改 viewport 高度,上游给不了。绕法:viewport = 满屏高,未定稿 cell 留 viewport 底部对齐、定稿且溢出顶部的 cell `insert_before` 落 scrollback(`insert_before` 显式支持满高特例:借顶行滚进 scrollback)。达成核心目标(原生 scrollback / 滚轮 / 选择 / Cmd+F)且零 fork;小 live 区观感留后续片(需动态高度时再评估是否值得 fork)。判据:抄某家的 UI 观感前,先查该观感依赖的底层能力上游有没有暴露——没有就先用上游能做到的等价目标交付,别为观感引 fork。**(c) 用裸 PTY 测 inline TUI,harness 必须自己应答 CPR(真终端自动应答,pyte 不会),且 scroll-region scrollback pyte 抓不到**:PTY 里没有真终端应答 `ESC[6n`,TUI 启动即 2s 超时报错——harness 要在输出里嗅到 `\x1b[6n` 就回 `\x1b[行;列R`(这也反证了 TUI 确实发 CPR)。另外 `insert_before` 走 DECSTBM scroll-region 把内容滚进 scrollback,pyte 的 `HistoryScreen.history.top` **抓不到**(仅是模拟器保真度限制,非 bug);"滚回去看得到历史"这一条只能真终端人工核。判据:自动化测 inline TUI 能验渲染不花屏、尾部/composer 对位、resize 不挂,但"原生 scrollback 可回滚"要留一次真终端人工验收。

39. 两条来自 plan 38 切片 1(markdown 渲染)。**(a) 参考实现的"流式一次性吐出"状态机(claw `MarkdownStreamState`:emit-once + `pending.drain`)别照搬进"每帧全量重渲"的模型——把"稳定边界"降成 render 期对累积文本的纯计算**:claw 是内联 REPL,打印过的 ANSI 不再重画,所以用有状态 buffer 攒到安全边界(空行/围栏闭合)才 print。kloop 的 `cell_lines` 每帧从 cell 的累积 String 重渲,没有"打印过"概念——直接把 `find_stream_safe_boundary` 当**纯函数**在渲染时切:stable 前缀→markdown、forming 尾→裸文本,边界每帧重算、无状态可漂。移植参考逻辑时,先看它依赖的是"一次性输出"还是"可重渲",两种载体下同一算法的落点(有状态 buffer vs 纯函数)完全不同。**(b) 要给"流式中/已封口"分两种渲染,又不想给 Cell 加 `streaming` 标志污染一大片测试——找一条已有不变量把判定收敛到唯一位置**:流式 Assistant 的 markdown 要"稳定前缀+裸尾"、封口的要整体 parse。本能想给 `Cell::Assistant` 加 `streaming: bool`,但那要改 ~20 处构造点+断言。真正省法:利用既有不变量「`assistant_open==true` ⟺ 末尾 cell 是流式 Assistant」(任何非文本事件都 close 它),于是 `cell_lines` 保持**纯 per-cell 封口渲染**,只有 draw 专用的 `visible_transcript` 对**末 cell** 特判走流式渲染。关键佐证是另一条不变量兜底:`commit_count` 从不冻结末 cell,故 `insert_before`/commit 路径见到的 Assistant **必已封口**,和 `cell_lines` 的封口假设一致、无需第二种渲染。判据:要按"活/定"分渲染,先找系统里"活的那个恒在某个唯一位置(末 cell / 栈顶)"的不变量,把特判钉在那一个位置,别给数据结构加会扩散到全部构造点的状态位。

40. 两条来自 plan 38 切片 2(人类可读工具行)。**(a) 一个"某前端才要、别的前端不要"的富数据,给共享 seam 加参数而不是改现有语义——现有实现只加忽略参数,新数据只喂需要它的那家**:工具结果原文只有 TUI 要预览(plain/server 早有各自的 note/notification 形态),工具行格式化又要结构化 input(旧 `summary` 是截断到 120 的 JSON,不可解析)。落法不是把 `summary` 语义从"截断预览"改成"全 JSON"(会波及 server 通知内容等所有消费者),而是给 `Ui::tool_start` 加 `input: &Value`、`tool_end` 加 `output: &str`——**保留旧参数、新增一个**;7 个现有实现只加 `_input`/`_output` 忽略参数(逐字节行为不变),唯一真正读它的是 ChannelUi(TUI)。传输面有界(`content.as_text().take(4000)`:UI 只预览几行,别把 MB 级 bash 输出整个克隆上 channel),显示面(双限截断)留在 TUI。判据:给多消费者共享的 trait 加"某家专属"的富数据,优先加参数而非改既有参数的语义;旧参数原样、新参数默认被忽略,才不会在你没测的那几家上改了行为;跨进程/channel 的原文要在源头设传输界,显示截断留在展示层。**(b) 工具原文进 UI 前必须消毒控制字符——制表符在 ratatui 里宽度 0 会重叠错位,这是真终端的正确性问题不是 pyte 的锅**:read_file 的输出是 `{n}\t{line}`(tab 分隔行号),直接塞进 `Line`/`Span` 后 ratatui 按 `unicode-width` 给 `\t` 宽 0 → 行号与内容重叠、后续列全错(pyte 抓到 `1d[workspace]` 这种鬼影,真 iTerm 也会错位,只是形态不同)。落法:预览/detail/diff 文本进 span 前过 `clean()`(tab→空格、其它 `is_control()` 丢弃)。判据:任何"工具/外部产生的原文"要渲染成 TUI 行,先消毒控制字符(至少 tab/CR/ESC);别假设它是干净的单行文本——ratatui 不像终端会解释 tab,零宽字符直接毁排版。这跟教训 38(c)"harness 自己应答 CPR"是同一类"终端语义在库层不自动发生"的坑的另一面。

41. 三条来自 plan 38 切片 3(多行 composer)。**(a) 终端换行键有歧义,别只绑一个——Ctrl+J 最可移植,Shift+Enter 多数终端根本不发**:想要"换行不提交"的键,直觉是 Shift+Enter,但没有 kitty/增强键盘协议的终端把 Shift+Enter 与 Enter 发成同一串,crossterm 收到的就是普通 `Enter`(提交)。可移植解:`Ctrl+J`(= LF,大多映射成 `Char('j')`+CTRL)+ `Alt+Enter`(= `ESC` `CR`,crossterm 拼成 `Enter`+ALT)双绑,Shift+Enter 作锦上添花(终端支持才生效)。PTY 测同理:发 `\x1b\r`(Alt+Enter)最稳,别指望 `\x0a` 一定当换行(它常被当 Enter)。判据:给 TUI 绑"修饰键+Enter"类组合,先假设终端不区分,提供一个不依赖修饰键歧义的后备键(Ctrl+J),并在真终端/PTY 上验哪个真能到。**(b) 一块"某前端专属、又非 `Eq`"的富数据,别硬塞进要 `Eq` 的 `Command` 枚举——放 App 字段,让 loop 在处理该 Command 后顺手取走**:图片 `ContentBlock` 只有 `PartialEq`(无 `Eq`),而 `Command` derive 了 `Eq`(pure-App 单测要比较)。把图片塞进 `Command::Submit` 会逼 `Command` 放弃 `Eq`、波及一大片测试。落法:`Command::Submit(String)` 只带文本,图片存 `App.submit_images`,`on_key` 提交时写入、`ui_loop` 在 `Command::Submit` 分支里 `app.take_submit_images()` 取走塞进 `Turn`——`on_key` 返回 Command 后 `app` 的可变借用已释放,同一分支能再借。判据:要随某个 Command 携带附加数据但该数据破坏 Command 的派生(`Eq`/`Copy`),把数据留在状态里、Command 只当信号,消费方在处理信号后从状态取——比放宽 Command 的派生波及更小。**(c) 复用已有的副作用入口做新触发点时,优先"同一函数、不同调用处",别复制**:图片粘贴要把路径读成 image block,`--image` 已有 `kloop_core::image::image_block_from_bytes`(在 core,tui 直接可依赖),于是 `load_image_paste` 直接调它 + worker 用同一个 `user_with_blocks` 合并 pending_images——图片进 API 的序列化/校验一行没重写。收益立现:1×1 透明退化图 400(Bedrock `Could not process image`)时,因为 composer 与 `--image` 是同一路径,一测 `--image` 同图也 400 就立刻定位"非我 bug 是图/后端",换张真图即过。判据:给已有副作用能力加"第二个触发点",复用那条能力的函数(哪怕它在别的 crate,只要分层允许依赖),别在新入口重写——这样两条路径同真同假,排障时能互为对照(教训 35"给 A 加第二发现根"在"副作用能力"维度的同形)。

42. **设计跨 provider/跨前端复用的 base system prompt,三家参考真正收敛的是"内容按变化频率分层"的分工,不是逐条文案;身份要按本项目的 provider 拓扑定,别照抄某家的"You are X"**。plan 94:cc(分节骨架 System/Doing tasks/…)、codewhale(constitution 优先级)、codex-rs(CLI 人设)三家表面文案各异,收敛点是把内容按**变化频率**三分——**(a) 会话内恒定的方针**(精确/安全/如实/最小改动/终端沟通)进 base 常量;工具怎么用**不进 base**,留在各 `ToolDef.description`(已达 cc 级别),base 复述工具就是造第二份会漂移的真相。**(b) 运行期才知道的环境态**(cwd/platform/date/is_git_repo + 起始 git 快照)由 `assemble_system` 在 base 之后追加,不焊进常量。**(c) 每请求可变的项目指示**走独立 `<project-instructions>` 用户消息、永不进 system、不记入历史(resume 能拿到新编辑、compaction 吞不掉)。身份分歧处别照抄:cc 写"You are Claude"是因它单模型,kloop 跨 Anthropic/Responses/Chat 路由,base 写死任一家会在别家上说谎——取中立"You are kloop"。判据:写一份要跨多 provider/多前端复用的 prompt,先把每条内容判成"会话恒定 / 运行期变 / 每请求变",分别落 base 常量 / 装配追加 / 注入消息三层;照抄某家文案前先问"这条是它地基(单模型/单前端)的产物还是通用方针"——是前者就按自己拓扑重写。承载体上也复用教训 37(c)的分界:静态载体(会话稳定的 base 常量、tool defs)不放会变的东西,动态的落每请求重算的注入面。

42. 两条来自 plan 38 切片 3 追加(OS 剪贴板取图)。**(a) "Cmd+V 粘贴剪贴板图"在终端里做不成,回源看参考的真实触发——codex/cc 都绑 `Ctrl+V`/`Alt+V` 直读剪贴板,不是猜"空 bracketed paste"**:直觉想让 Cmd+V 粘图,但终端把 Cmd+V 当自己的粘贴、只发文本(有图时常发空 paste 或什么都不发),app 收不到可靠信号。我一度想"空 paste → 查剪贴板",回源 codex `clipboard_paste.rs` + `interaction.rs` 发现它绑的是 `modifiers.intersects(CTRL|ALT) && c=='v'`——一个终端一定会发给 app 的显式键,读 `arboard` 剪贴板(兼容 `file_list` Finder 复制 + `get_image` RGBA 截图/浏览器复制)。判据:要抄某个"感觉像 Cmd+X"的桌面交互到终端,先回源看参考实际绑什么键——终端吞掉的组合(Cmd+V/Cmd+C)做不了,参考往往改用 Ctrl/Alt 的显式键 + 直读系统资源,别自己发明"猜测式"触发(教训 6 回源纪律在"交互触发"维度)。**(b) 一个副作用(读剪贴板)要接进纯 `on_key`,把副作用挪到 loop、`on_key` 只返回 Command**:`arboard::Clipboard::new()+get_image()` 是 IO,而 `App::on_key` 是纯状态机(pure-App 单测的根基)。落法:`on_key` 认出 Ctrl+V 后返回 `Command::PasteClipboardImage`(单元变体,不破 Command 的 `Eq`/纯度),`ui_loop` 在该 Command 分支执行真读取 + `attach_image`/失败 `Note`。这与教训 41(b)"图片走 App 字段"、切片 0"agent 副作用在 loop、App 纯状态"一脉:**副作用永远留在 loop,纯层只发信号**。依赖选型也顺带记:`arboard` 的 `get_image` 在 `image-data`(默认)feature 后,但 macOS 后端只拉 `image[tiff]`(轻),RGBA→PNG 用独立小 `png` crate 编码即可,不必引全量 `image`;查依赖的 per-target features 能避免"一个剪贴板功能拖进整个图像库"的误判。
43. 来自 plan 38 切片 4(补全菜单)。**(a) 补全菜单的纯/IO 分层——斜杠菜单纯层直算,文件搜是 IO 走 Command 回 loop**:斜杠候选只是静态目录过滤(纯),`on_key` 里 `after_edit` 直接算完塞 `App.popup`;文件候选要走磁盘(`ignore` walk),而 `App::on_key` 是纯状态机(pure-App 单测根基)。落法与剪贴板(教训 42b)同款:`on_key` 检出 `@`-token 后返回 `Command::SearchFiles(query)`,`ui_loop` `spawn_blocking` 跑 `fs_complete::complete_files` 再 `app.set_file_results`。关键是**await 内联在同一 loop 迭代**——键处理→搜索→set→回顶 draw,composer 在 await 间不变,菜单本帧即显、无陈旧竞态(set 仍带 query 守卫兜底)。判据:交互式补全里,可纯算的候选就在纯层算、要 IO 的候选一律"纯层发信号 + loop 执行 + 回灌",别把 walk 塞进 on_key 破纯度。**(b) PTY 驱动 inline TUI 必须先 `TIOCSWINSZ` 置窗,否则 viewport 塌成默认高**:`pty.fork()` 建的 PTY 默认尺寸(常 0/80×24),而 inline viewport 高 = `terminal::size()`;不置窗则整个转录/composer/footer 挤在一两行、菜单(浮在 composer 上)根本没空间显,验收会误判"菜单不弹"。修法:fork 后父进程立刻 `fcntl.ioctl(fd, TIOCSWINSZ, pack(rows,cols,0,0))`,再靠子进程启动延迟赢过它首次 `size()` 查询;CPR(`ESC[6n`)由驱动读到即回 `ESC[y;xR`(pyte 当前光标位)。这条是 plan 38 系列 PTY 验收的通用前置,切片 0~3 的驱动已有、切片 4 复用时才显式记档。放 core 的 `fs_complete` 复用既有 `ignore` 依赖(教训:新增交互功能优先复用已在某 crate 的重依赖,别为 TUI 再引一份)。
44. 来自 plan 38 切片 5(动画状态行 + HUD)。**(a) pure App 无时钟——计时归 loop,渲染靠 `Hud` 参数喂进去,别把 `Instant::now()` 塞进纯状态机**:活动行要显耗时/推进 spinner,但 `App` 是纯状态机(pure-App 单测的根基,不能读时钟)。落法:`ui_loop` 持 `turn_started`/`thinking_started: Option<Instant>`,每帧算出 `render::Hud{elapsed,thinking,phase,reduced_motion}` 当参数喂 `draw`/`activity_line`——纯层只消费"当前耗时是多少",不问"现在几点"。thinking 的最终耗时也不落进 App.apply:loop 在 events 分支侦测 `streaming_thinking()` 真→假 转换,调 `app.seal_thinking(secs)` 盖进 cell(纯方法收数字、不读时钟)。判据:任何"要 wall-clock 的显示",时钟留在 loop、纯层收算好的量;与切片 4「IO 留 loop、纯层发信号」「教训 42b 副作用留 loop」同一条脊。**(b) tokio `select` 的 `if` 卫词分支就是 FrameRequester,不必自研「渲染时排下一帧」的合并器**:plan 原写「FrameRequester 按需渲染,取代每 loop draw」,但回看现有 loop 本就是 select 事件驱动——idle 阻塞在 input/events 上、零 CPU 空转,并非"每 loop 无脑 draw"。缺的只是**动画的定时唤醒**。最小解:`_ = tokio::time::sleep(tick_ms), if animating => {}` 加进 select,`animating=running&&无弹层`;idle 时 `if` 卫词禁用该分支→select 只等真事件→零 CPU,running 时按 `tick_ms`(reduced_motion→1s、否则 `STEP_MS=100`)唤醒重画。判据:先看现有循环是不是已经事件驱动,是就别引"按需渲染框架",一个带 `if` 卫词的定时分支即可;蓝图里的重构名词(FrameRequester)常是别的架构的产物,kloop 的 select-loop 已内含其语义。附:shimmer 用**亮度**光带(DIM↔BOLD 扫过)而非染色相,主题安全(styles.md 关键决定 5,不做终端色探测),codex 的 260 行 shimmer/motion 只抄手法不抄体量。
45. 来自 plan 38 切片 6(会话头 + 配色 + diff 统计)。**(a) 品牌色和交互状态色按“谁在场”分槽,不要混用**:品牌色 = kloop 的可见存在(会话头框+标题、running spinner、footer mode 徽标),cyan = 用户与交互状态(composer `›`、user `>`、running 工具/子 agent 标记、todo 进行中、审批动作条、菜单选中)。`›` 是用户输入位→cyan,spinner 是 **kloop** 在干活→品牌色。品牌色最初用 ANSI magenta,2026-07-24 因用户不喜欢粉红主调先改为低饱和青蓝 `#6c9aa6`,随后在并排预览中选择更醒目的 `#4fb3c8`;代码块 keyword 的 magenta 是独立语法语义,不随 UI chrome 改色。铁律面仍清掉所有 yellow/DarkGray/blue/white 前景,running 态用 cyan,pending 用纯 dim。自定义 RGB 需靠回归测试锁定并保持与 ANSI cyan 可区分;若终端无 truecolor,ratatui/crossterm 负责降级。**(b) 会话头的 git/env 副作用留 `run()`、渲染保持纯**:`Cell::SessionHeader` 存**display-ready 字符串**(model/cwd/branch/mode),`display_cwd`(读 `$HOME` 缩 `~`)+ `git_branch`(shell `git rev-parse --abbrev-ref HEAD`)在 `lib.rs run()` 里跑一次,`render::session_header_lines` 只做纯盒子布局(单测无副作用)。判据同教训 42b/44a:副作用留 loop/构造点,纯层收算好的量;branch 走 git 而非塞进 core `Config`(core 除 worktree 不做 git)。**(c) diff 统计只加 TUI 渲染层、不动 core 线格式**:`+N -M` 用 `render::diff_stats_line` 从 `req.preview` 字符串数 `+`/`-` 开头行,不改 core `diff.rs` 产出——preview 是 plain/server 共用的线格式,改它要连累 core/permissions 一堆整串断言测试且波及别的前端。判据:纯展示增强(统计/高亮/折叠)优先加在消费端渲染层,别回改被多前端共享的数据串,除非语义真属于数据本身。
46. 来自 plan 38 切片 7(代码块语法高亮)。**(a) synoptic 逐行 tokenize→styled `Chars` 的接线**:`from_extension(ext,4)` 拿内置高亮器(`OnceLock` 静态、`.to_owned()` 克隆便宜,regex 内部 Arc)→ `h.run(&lines: &[String])` 建多行 token 状态 → 每行 `h.line(y,&raw) -> Vec<TokOpt>`,`TokOpt::Some(text,kind)`/`None(text)` 一段一段拼成携样式的 `Vec<(char,Style)>`(base=`bg(CODE_BG)` patch `token_style(kind)`);再用 `hard_wrap_chars`(纯按列硬折、code 不 reflow)+ `pad_chars`(补 bg 空格)出矩形,`coalesce` 合最小 span。语言归一 `lang_to_ext`:fenced info 串可能是全名(`rust`/`python`/`c++`)或扩展名或带属性(`bash,ignore`),取首 token 小写映到 `from_extension` 认的扩展名,未知→None 退化纯文本(别硬塞 from_extension 的空高亮器跑无用功)。**(b) 紧配色板下 magenta 的双用靠语境隔离**:styles.md 只留 cyan/green/red/magenta 四安全前景(避 yellow/blue/black/white),magenta 已是品牌 chrome 色;代码块里仍拿 magenta 做 keyword——判据是**语境隔离**:代码在暗底矩形(CODE_BG)里,magenta 读作"关键字"不会与 header/spinner/mode 的品牌 chrome 混淆。紧板不追编辑器级配色(正则精度、聊天够用),keyword=magenta/string=green/comment=dim/结构=cyan 四档即清晰。**(c) 语法高亮不叠加在 diff 的 +/- fg 方案上**:审批弹层 diff 里 +/- 整行 green/red 是"这行增/删"的首要信号,再叠 per-token 语法 fg 会打架(到底看行色还是 token 色);且 diff preview 是 core 线格式、不带语言,穿语言进去是 core 改动不值当。判据:两套语义色抢同一批字符时,保留信息量更高的那套(diff 的增删 > 语法角色),别叠加。流式面:未闭合围栏由安全边界缓冲(教训 39/切片 1)留在 forming 尾走裸文本,闭合才 `markdown_lines` 高亮,天然不撕裂——高亮接在 sealed 渲染路径即可,不必碰流式尾。
47. 来自 plan 39 切片 1(原生 wire v1)。**(a) "一套词汇两前端"的正确落法是共享投影函数,不是复用旧形状字符串**:slice 0 让 server/headless 各自把 `Event` `match` 回旧通知字符串,靠人肉保持一致(headless 注释"复用 server 旧形状")。slice 1 收敛成 `wire::project_event(ev, turn_id) -> Option<(method, params)>` 一个纯函数,server `ThreadUi::emit` 与 headless `JsonUi::emit` 都只调它(各自注入 `threadId`),item 序列化(camelCase `type` tag、tool 双发都带全 `input`、`output`/`agent` present 才出)只写一处。判据:多前端要发同一 wire,把"事件→wire"抽成一个被共享的纯函数,别让每家各写一份 match——不然新增 item 变体时你得记得改 N 处,漏一处就是两前端悄悄分叉。turn 括号(started/completed)因带 worker 独有的 turn id 留在各 worker 造,但也抽成 `turn_started_params`/`turn_completed_params` 被两家复用。**(b) 前端专属的"跳过某工具"特判,能下沉进 core 就别在每个前端各写一遍**:`todo_write` 既发 `ToolCall` 又发 `Todo`,导致 TUI/plain/server/headless 每家都写 `if name=="todo_write" { skip 工具行 }`。slice 1 让 `run_one` 对 `todo_write` **根本不发 `ToolCall` 三态**(`tool_row = name != "todo_write"` 守卫两处 emit),四个前端的 skip 全删——投影里天然没有 todo 的 tool 行可跳。判据:若某前端行为是"对某来源的事件一律忽略",而所有前端都这么忽略,那这个事件就不该被发出来;把抑制上移到产生点(core),而非在每个消费端各挡一次。**(c) turn 内单调计数器穿过带 retry 的调用要 reborrow**:`item_seq`(`msg-N`/`reasoning-N` id 源)从 `sample_once` 局部上移给 `turn_rounds` 拥有(turn-unique 不跨 round 复位),穿过 `sample_with_retry`;后者在 `for attempt` 重试循环里调 `sample_once(&mut *item_seq)`——**`&mut *item_seq` reborrow** 而非直接传 `item_seq`,否则首次迭代就把 `&mut` move 走、第二次 attempt 编译不过。语义上也对:一条消息只在第二次 attempt 才落地时仍拿到新 id。
48. 来自 plan 39 切片 2(app 真接原生 v1)。**(a) 多 thread server 的 cwd 是请求级配置,绝不能靠 `set_current_dir` 模拟**:进程 cwd 是全局可变状态,两个 thread 并发启动会让 instructions/skills/权限锚点/沙箱 writable root/工具落点互相串。正确落法是 `thread/start` 先 canonicalize `ThreadStartOptions{cwd,model}`,ConfigFactory 显式收 options,把所有 cwd 依赖一路参数化；只有 provider/runtime policy/MCP transport 和 ServerPaths 这种确实进程级的资源共享。**(b) wire id 的唯一域必须在 adapter 边界显式编码**:core 的 `msg-0`/`reasoning-0` 只保证 turn 内唯一,app timeline 却按整个 session `findById/upsert`；第二 turn 会把首轮气泡覆盖。不要偷偷把 core id 改成 UI 假设,而是在 native adapter 进入 session store 前统一变成 `<turnId>:<itemId>`,started/delta/completed 三路同一函数,协议语义与 UI key 语义各自清楚。**(c) 已向用户流出 delta 后不能把瞬时错误当“无副作用请求”自动 retry**:旧 `sample_once` 断流直接 Retryable,下一 attempt 新 id,前端留下半截气泡再出一份答案。现在采样累积可见 text/reasoning,错误/取消/异常 Done 先补 ItemCompleted；一旦 visible_output=true 就终止为 Failed 而非 retry,未输出错误才保留指数退避。判据:retry 安全性要按“外部是否已观察到副作用”判,不只看 provider 错误类别。**(d) capability gate 不能只藏一个菜单**:真实逃逸来自启动 scheduler、标题/侧栏/右键多个入口、side chat/handoff 旁路和 API wrapper 直调。延期能力要三层封口——UI 不展示、TS API 在 `invoke` 前 fallback/reject、Rust 自启动热路径不启动；否则遗留 automation 或另一个入口仍会向新 server 偷发旧 RPC。
49. 来自 plan 39 切片 3A engine(会话恢复主干)。**(a) append-only rollout 测试必须每次拿唯一文件，或在测试前后显式清理；固定 `/tmp/foo.jsonl` 不是“稳定 fixture”，而是跨进程/跨次测试累积状态**:rollout 的真实语义就是追加，复用路径会让 fresh snapshot 读到前几次运行的 user/assistant，测试表现成消息倍增且很像产品重复持久化 bug。落法优先 `TempDir`/带 pid+序号的唯一路径，必要时末尾 remove；断言 fresh loader 前先确认本次写入的独立性。**(b) 恢复关键默认值要在配置解析完成后 pin，旧数据缺元信息时要求显式迁移输入，不能用当前进程环境猜**:`thread/start` 请求不带 model 时，初始 options 还不知道 provider 最终默认值，必须等 ConfigFactory resolve 后追加一条 runtime 覆盖记录；legacy rollout 没 cwd/model 时仍可 read，但 resume/fork 必须让 caller 给原 cwd，再把 canonical cwd + resolved model 追加回 rollout。判据:凡是会因 env、启动目录或配置文件变化而改变恢复行为的“默认值”，都不是可恢复状态；首次运行就固化，历史缺失就 fail-closed 迁移，绝不悄悄继承 app-server 今天的 cwd/model。**(c) 展示元数据与 provider history 要同卷分层，不要为了 UI 恢复污染模型回放**:`session`/`turn_terminal` 与 message 共用 append-only JSONL 取得原子顺序和 fork 一致性，但 loader 分成 `SessionSnapshot{messages,runtime,terminals}`，只有 messages 进 provider replay/token accounting；terminal 用 `after_message` 锚定，compaction 换掉消息序列时清掉旧索引。判据:同一日志可以承载多类事实，但每类必须有独立投影视图，不能因为存一起就全塞回模型上下文。

50. 来自 plan 39 切片 4(只读设置面)。**只读协议的安全边界不止响应 DTO,还包括进程日志、mock 路径和参数解析**。三处审查洞同源——把“不会进入正常响应”误当成“客户端看不到”:① app-server 的 stderr 会被 Desktop worker 转成 WebView `codex-log`,所以 MCP 连接错误链即使不进 `mcpServerStatus/list`,照样可能把 URL query、command/env 带到前端；连接失败日志只能发 server 名 + 固定/OAuth 安全提示,原始 anyhow 链不出任何会被 client 转发的流。② `--mock` 的 hermetic 承诺必须覆盖**所有注入 reader**,不能只让 live ConfigFactory 不读盘；`skills_reader` 若仍扫 cwd/HOME,只读 RPC 就会在 mock 下泄露真实技能 metadata。③ scoped read RPC 要做允许字段白名单；只校验已知字段类型、不拒未知键,`threadID` typo 会静默退到 default cwd,把“拼错参数”变成“成功读错项目”。④ **safe read DTO 不能拿去喂旧 generic settings editor**:`config/read` 明明故意不含 personality/memory，旧面板若按缺省值解析会显示假状态，随后旧 mutation 还可能覆盖真实配置；正确做法是 read 与 mutation capability 分开，TS 在 invoke 前拒绝、Rust command 再 hard gate，加载失败时 selector/textarea/switch/reset 全部禁用，错误要在当前 view 和仍打开的确认 dialog 内可见。判据:做 read-only/safe projection 时逐层列出**响应、stderr/事件桥、mock reader、参数 typo、旧 editor 复用**五条旁路；响应 allowlist 之外,日志也要脱敏、mock 全链不触盘、未知参数 fail-closed、安全 DTO 不伪装成旧配置，并各有回归测试。

51. 来自 plan 98(bash 重定向到专用工具)。**软引导(prompt/工具描述)要补在模型做决定的**那一刻**,不只在 base 方针和目标工具的描述里**。plan 94 真实回归时 Anthropic 模型用 `bash grep` 查文件,偏离「优先专用工具」方针——排查发现引导有两处(base `BASE_SYSTEM` 说了 "grep over shell grep";`grep` 工具描述也有 "prefer this over grep/rg in bash"),唯独**没写在 `bash` 工具描述里**,而模型恰恰是在调 bash 的那一刻决定要不要 shell out 的。参考三引擎(cc、codex-rs)都把这条红线放进 **bash 描述**("avoid `find`/`grep`, use Grep; `cat`/`head`/`tail`, use Read")。修法:`bash` 描述句首加一句 "Prefer the dedicated tools over shell equivalents: grep (not grep/rg), glob (not find), read_file (not cat/head/tail), edit_file (not sed); reserve bash for real shell work"。判据:想让模型"选 A 别选 B",引导要贴在**它面对 B 的入口**(B 工具自己的描述),而非只在 A 的描述或全局方针里正向劝——决策点上的一句反向重定向,杠杆远大于别处两句正向。如实边界:软引导是概率提升、**不保证 100%**;要确定性得靠硬拦截(解析拒绝纯 grep/cat/find/sed 的 bash 调用,成本高、易误伤管道/heredoc/`find -exec`),按需再单开 plan。

51. 来自 plan 40 + 46(全局配置演进)。**配置作用域不能只由“文件放哪”决定；还要让解析次数、持久化写路径、thread cwd 与安全边界对齐，并证明项目层值得引入 trust 系统**。plan 40 正确地把 provider/base/key 收成进程级快照，却把 permissions/MCP/hooks/sandbox 留在 cwd TOML，导致 app-server thread 随目录漂移、仓库文件可改执行策略、AllowAlways/OAuth 的写入作用域也错位。Codex/cc 能读项目配置，是因为还有 workspace trust、字段过滤和执行门禁；不能只抄“项目 config”这一层。kloop 没有这项刚需，plan 46 因而删除 cwd config，统一成一个私有 `~/.kloop/config.toml` + 进程覆盖，cwd 只作 workspace anchor。明文 key 进文件也不是“chmod 600 就完成”：模型 shell 与父进程同 uid，仍可经工具、symlink 或继承 env 取到；必须同时做普通文件/权限检查、原子私有写、工具层敏感读硬门、canonical path、子 shell env scrub、seatbelt deny-read 与协议/日志安全投影。判据：新增配置来源前先回答“谁信任它、谁能改它、何时解析、哪些 session 共享、谁会写回”；没有完整 trust 闭环时，少一个自动来源通常比补丁式过滤更安全。

52. 三条来自 plan 97(SSE 流内错误分类)。**(a) 事件名的严格守卫绝不能挡在错误处理之前——"错误帧"要先如实报出,再谈严格 fail-closed**:Chat rail `openai.rs` 的事件名守卫只放行 `None`/`message`,在读 `data` 之前就把任何具名事件判死;网关 代理用具名 `event: error\ndata:{"error":{"type":"upstream_error"}}` 回传真实上游瞬时错误,于是用户看到误导性的 `returned an unknown SSE event name`,真错误 `upstream_error` 被吞、且恒不可重试。修法是让守卫多放行 `error` 一个名(其余具名事件仍 fail-closed),错误自然落进已有的 `data.error` 分支。判据:一个 SSE/协议解析器里,"这是不是错误帧"要在"这是不是我认识的帧名"**之前**判——错误信息如实透出优先于名字白名单,否则真相被自己的严格纪律吞掉(是教训 39b「先如实报错」在 SSE 帧名维度的落点)。**(b) plan 写"仅修本轨、用显式瞬时白名单",开工回源兄弟轨 + 参考,可能同时翻转"归类模型"与"范围"两件事**:原设计是"瞬时白名单 + 默认致命"(对齐 `failure.rs` 的 HTTP 状态白名单)。但对照 Responses 轨与参考 codex-rs(`codex-api/src/sse/responses.rs` `classify_response_error`)发现两者都是**致命黑名单 + 默认可重试**——因为流内错误的标识是代理自由文本(`upstream_error`/`server_error`/…层出不穷),白名单必漏、把"未知但其实瞬时"误判成致命;黑名单只钉死"一小撮客户端/永久性"(auth/permission/quota/policy/invalid-request/request-too-large/billing),其余默认可重试,才不误杀瞬时错误。用户据此拍板"同意 codex-rs 风格",范围也从"仅 Chat"扩到三轨统一(抽 `error_label`code→type + `stream_error` + `is_fatal_stream_error` 到 `lib.rs`)。安全性靠 core 的 `after_semantic_output` 把关(`stream.rs`):可重试流错误只在未产出语义前重放。判据:plan 说"用白名单放行少数"时,先问"被判定的那批标识是不是开放集(外部自由文本)"——是,就该反过来用**黑名单钉死少数致命、默认放行**,否则白名单的每个漏网都是一次误杀;且这类"归类模型"的对错要回源兄弟轨 + 参考一起看,常同时翻转模型与范围(教训 14 收敛/32 否定断言回源在"分类哲学"维度的合流)。**(c) 抽共享分类器跨轨复用时,每条轨的"错误标识在 wire 的哪个键"必须在各自调用点亲眼核,别假设同构**:三轨字段不同——Chat 读 `value["error"]`(code→type);Responses `response.failed` 读 `value["response"]["error"]`;Responses `error` 事件自身的 `type` 是信封字面量 `"error"`(不是分类),只有 `value["code"]` 才命名失败;Anthropic 读 `value["error"]`(type 制)。共享的是"code→type→unknown + 黑名单判致命"的**算法**,不是"从哪取"的**取值点**。致命集是 OpenAI 族与 Anthropic 词表的并集,落前先核无字符串碰撞。过载归类各家分歧(codex 当致命、Anthropic 当可重试),kloop 取**可重试**(`overloaded_error`/`server_is_overloaded`/`slow_down` 不入致命集)——按本项目"瞬时优先重试"的取向仲裁,不照抄任一家。判据:把一个分类器抽给多轨共用,算法可共享,但"从 wire 哪个键取被分类的值"要逐轨到序列化点亲验(教训 29b 的推广:参考/兄弟轨的字段位置是二手,取值点亲眼看)。

52. 来自 plan 43(TUI inline scrollback 重同步)。**raw terminal 操作绕过 Ratatui 的 diff buffer 后，必须显式恢复“物理屏幕 = previous buffer”不变量，不能把终端对控制序列的理想解释当作库状态的一部分**：Ratatui 0.29 满高 `insert_before` 用 `scroll_region_up(0..1,1)`，Crossterm 发 `CSI 1;1r`，但 DECSTBM 规范要求 top < bottom；iTerm2 会让随后的 `CSI S` 表现成整屏滚动，而 Ratatui 只恢复顶行、仍以为 composer/footer 在原位，于是下一帧 diff 不重写它们，旧 chrome 便卷进 transcript。最小修法不是 fork terminal 层或放弃 native scrollback，而是把一批 `insert_before` 收口成事务：全部插入成功后只 `Terminal::clear()` 一次（inline clear 不清 scrollback，同时重置 back buffer），再 drain App 尾部并由紧接的 draw 完整重画。判据：任何直接滚动/清屏/移动 viewport 的 backend 操作，只要 Ratatui 不会同步更新双 buffer，就在操作边界 clear/invalidate + full draw；测试同时锁住 scrollback 保留与 visible viewport 重建。**独立后续账**：`Viewport::Inline(initial_height)` 扩高后仍受启动高度限制，但 `commit_overflow` 按当前物理高度算容量；这是 resize 账本问题，不与本次无 resize 的屏幕脱同步混修。

53. 来自 plan 45(默认取消 round 上限)。**别用“执行步数”给正常完成兜底；先分清要限制的风险维度，再回源看生产实现限制的是哪一层**。kloop 把主 agent 30 轮、子 agent 15 轮同时当 runaway guardrail，结果长任务被稳定截断；Codex 的 sampling 是无计数 `loop`，另用子 agent 深度/线程数、取消 token、权限/沙箱和 context recovery 分别约束递归、fan-out、可停止性、安全与上下文。把 15 调成 50 只会推迟同一误杀。正确形状是 `Option<usize>`：交互/服务/子 agent 默认 `None` 自然完成，只有 headless 脚本或明确调用方用 `Some(N)` 请求执行步数 guardrail；保留 MaxRounds 终态但不让它成为产品默认。判据：遇到“默认上限总被撞”时，不先拍更大的魔数；检查它是否把资源/并发/递归风险误压成一个进度计数。如果生产参考在同层无上限而在正交维度设限，就拆开限制，不拿正常工作量做代理风险指标。

54. 来自 plan 47(grep 空过滤器兼容)。**可选字符串的“未提供”语义应在输入解析边界收敛成 `Option::None`，但规范化强度必须只覆盖已确认的兼容规则**：调用方传 `type: ""` 本意是省略过滤器，若保留成 `Some("")`，后续类型校验只会忠实报 `unknown file type ''`；同理空 glob 不该进入 override。正确落法是在 `as_str()` 后用 `filter(|s| !s.is_empty())`，让下游继续只按 `Option` 分支，不在 walker/校验层散落空值特判。这里不能顺手 `trim`：JavaScript 的 `if (type)` 只把零长度字符串视为 false，`" "` 仍是 truthy；trim 会把调用方显式传入的空白偷改成未提供。判据：修兼容输入时，把“空”的定义写成测试（本次同时锁定 `"" -> None` 与 `" " -> Some(" ")`），只在最早的 typed boundary 归一化，别把便利性扩张成未经确认的语义变化。
55. 来自 plan 48(工具 parity 基线)。**工具对齐必须按 registration→schema→parser→executor→permission→concurrency→output→lifecycle 分维度裁决，且负证据只能裁决它真正走到的层**：名字、静态 bundle locator 或相似 schema 都不能单独推出 `same`；`same` 至少要配一组精确目标 fixture 与锁定相同行为的 kloop golden。WebFetch 对 loopback 在 domain-safety 层先拒且 stub 收到 0 请求，只能证明 permission ordering，不能把 redirect/auth/large-body executor 偷标成已测。采集基建也同理：exact binary identity、隔离环境、raw+normalized 双份、窄 normalization、determinism 与 file-set/sensitive scan 必须一起 fail-closed；修不稳定性应修时序或 fixture，不能扩大归一化把差异抹掉。

56. 来自 plan 49(文件 observation + 原子 mutation)。**(a) “executor 已成功读/写”不等于“模型最终看见成功”——会授权后续副作用的状态必须 staged 到最终 tool_result 边界再提交**：Read executor 后还可能被 post-hook 阻断或 cancellation 改写成 `interrupted`；若在 `read_file_tool` 内立刻记 observation，模型没看到内容却拿到写权限。正确形状是 executor 返回 `state_update`，`run_one` 只在 post-hook 后的最终成功结果提交，所有失败/拒绝/取消丢弃；mutation 则在尝试点先清旧 authority，只有最终成功再 Replace。判据：任何“本次调用结果会成为下次危险操作资格”的状态，都按用户/模型可观察的最终结果提交，不按内部步骤提交。**(b) stale check 与 atomic replace 是两条独立保证，且进程内并发要从资格快照开始串行**：只在 permission 前查 stale 会被审批等待窗口穿透；只用 rename 能防半写却不能防旧内容覆盖新内容。kloop 在等 keyed lock **之前**抓本次调用的 observation（防两个并发 mutation 让后者继承前者刷新），锁内读取 no-follow regular target、核内容+元数据版本，写同目录 create_new temp+sync，再在 rename 前复核并 parent sync。外部进程仍可在最终复核与 rename 间竞态，不能过度宣称；但旧资格不会跨一次已提交 mutation 重用。**(c) 输出预算是授权边界，不只是上下文优化**：Read 被 7k 字符截断到半行时，那一行和后续范围都不能算“模型已完整读过”；coverage 必须按实际完整展示的行推进，而不是按请求 limit 或磁盘读取量。判据：当“看过”影响写权限时，分页/截断/媒体转换的可见范围必须与授权范围一一对应，绝不能用 IO 已读字节冒充模型已见内容。**(d) determinism pair 里不要混入合法无序的同轮并发结果**：两次全量重采时，两个并发 Read 的 tool_result 到达顺序真实翻转，normalized fixture 因而不同；扩大 normalization 去排序会把调度事实抹掉。若 case 目标是 stale lifecycle，就把无关 Read 拆成顺序 round；若目标就是并发顺序，保留 singleton capture 并显式不宣称 deterministic pair。判据：稳定性门失败先判断差异是不是契约允许的并发自由度；是就改 case 归属/形状，不改 normalization 造稳定。**(e) 边界值和“当前不存在”都不能偷换契约状态**：Read 过的文件被外部删除后，Write 看到 `current=None` 不能当首次新建，`expected=Some` 本身就证明发生了版本转换，必须 stale 拒绝；分页接受到 `usize::MAX` 就要让后续 `offset+limit+1` 全用 saturating/checked arithmetic；Glob 的“Showing N”必须从字符截断后真正完整展示的路径数算，不能继续用 count cap 前的 `paths.len()`。判据：parser 宣称接受某个边界值后，所有下游算术都要在同一数域安全；输出里的数量必须从最终可见结果推导；状态机不能只看磁盘现状而丢掉已有 observation 的历史约束。**(f) 审批时冻结路径字符串不等于冻结文件系统目标**：canonical parent 后拼缺失后缀，审批等待中仍可把缺失/既有父组件换成指向 `.git/hooks` 的 symlink；executor 再按字符串解析就绕过先前 sensitive/deny 判断。安全边界要把 namespace 解析和提交绑在同一个目录对象上：只允许 leaf 缺失，permission 前 no-follow 打开 canonical parent，批准后复核 dev/inode，后续 read/temp/rename/unlink/sync 全走 descriptor-relative 操作。若产品不愿承担逐级 `openat`，最小 fail-closed 是拒绝缺失中间父组件，但它单独挡不住既有父目录的 rename+symlink 替换。

57. 来自 plan 51(后台终态与 session teardown)。**(a) detached worker 的“终态一次性”不能靠每条完成路径各自发通知；stop、自然完成、panic、deadline abort 必须先在 registry 内竞争一个 terminal commit，再由唯一赢家发布 event/inbox**：若先改状态、解锁、再发通知，waiter 可能先观察到 idle，session teardown 随即清 worktree/sender，而 delivery 还没发生；正确形状是 `Running→CancelRequested/Finishing→Terminal`，publish closure 在 `Finishing` 的线性化区间内完成，其他路径只读到已有终态。shell 同理用 `Running/Stopping→Finishing→Terminal` 的 `begin_finish/complete_finish` 两阶段提交点，publish 完成前仍计 active。判据：凡 detached 工作同时有 stop/completion/shutdown 三条终止源，状态与外部交付必须是一笔原子语义提交，不以“每个分支最后都 emit”代替。**(b) `Notify` 不是状态，首次 poll 前不注册 waiter且旧 permit 会跨轮存活；“队列是否变化”要用 generation/watch，把唤醒与真实 pending 状态分开**：inbox/registry 用 `watch<u64>` 递增版本，等待者先持 receiver、比较 generation，再等 changed；醒来后仍以队列/registry 状态为准。判据：需要避免 lost wakeup 且事件可在订阅前发生时，用可观察版本/状态，不用一次性 permit 猜时序。**(c) 晚到后台事件没有合法 turn owner，wire 不应伪造 `turnId:0` 或挂到启动 turn**：它是 session-scoped `thread/backgroundTask/updated`；模型输入则在下一 sampling step 通过 inbox 交付，TUI 可由同一 event 唤醒，plain/server 保持 client-driven 下一 turn。判据：异步结果晚于发起 turn 时，展示事件与模型回灌是两条轴——前者归 session，后者归下一个可安全插入的 step boundary。

58. 来自 plan 53(交互控制 + Workflow)。**(a) “看起来都在等用户”的能力也必须拆 typed seam：权限审批和一般问答的 identity、取消、无客户端、transport、持久化规则完全不同；复用 Approver 会把 Cancelled/Unavailable 折成 Deny，并诱使 headless 伪造答案。正确形状是 Config 独立持 `Questioner`，前端只共享 modal owner/terminal mutex，不共享协议语义。**(b) detached 工具的所有可判定坏输入必须在线程注册前同步拒绝；一旦 `register` 成功，之后不能再有无人收尾的 fallible setup**：Workflow 的 args 大小初版只在 worker VM 内检查，导致“已启动”后立刻失败；output path 初版在 spawn 后计算，路径失败会留下无 supervisor task。正确做法是共用 runtime validator，并把 path/identity/lease/persistence 全做完再 register/spawn。**(c) synthetic terminal tool 不能把同响应的普通工具拆成逐个 await**：逐个拦截 kloop `structured_output` 时，普通 read-only calls 虽仍配对保序，却丢了 dispatcher 的并发 contract；应先留原 response slots，把普通 calls 一次性交回真实 `dispatch_tools`，再按 slot 复位结果。**(d) content-safe run id 仍不足以防 filesystem identity swap**：durable run artifact 应绑定 namespace/run directory FD，read/write/rename/lock/journal descriptor-relative + no-follow；canonical path 只用于展示/managed path equality，不能继续当 IO authority。

59. 来自 plan 54(动态发现 + MCP resources)。**(a) 动态 catalog 的授权不能只记工具名，必须记“模型看到哪一版定义”，且 source 在最终路由前再核版本**：`tools/list_changed` 可在 locked check 后、真实 call 前替换同名 schema；name-only unlock 会把旧参数送进新语义。正确形状是 immutable catalog snapshot 自带 monotonic generation，ToolSearch 从同一原子 snapshot 取得 definition+generation，刷新后旧 unlock 失效；dispatch 把已发现 generation 传给 source 作第二次 compare，并用 async read/write gate 让 call 与 catalog publication 线性化（旧 call 先完成或新 catalog 先发布后二选一），不能只在 await 前裸 compare。**(b) 协议层“read-only”不等于权限层“可无提示把任意 locator 内容送进模型”**：MCP resource URI 是模型输入，可能指文件/secret server；catalog list 可自动允许，但 read/directory 应先刷新并限当前 advertised URI，再走普通 external-tool approval；动态 URI 不进入 session/persistent remember cache，只有显式配置 allow 才能授权整个工具。只读标注仍可独立用于并发，不能顺手复用成授权。**(c) 外部 paginator/notification 都按不可信无限流设计，且预算必须在 JSON parse 前先有 transport wire cap**：stdio 不能用无界 `lines.next_line()`，HTTP 不能直接 `.bytes()`；随后 tools/resources 每层仍要 page/cursor-cycle/item/byte cap，read/tools-call 要 content/byte/base64/image cap；broadcast `Lagged` 本身就是 dirty 信号，refresh 失败有界重试且保留旧 snapshot。某 transport 没 notification stream 时要在状态/文档明示 fixed catalog，不能因 initialize 宣称 `listChanged` 就伪报支持。
60. 来自 plan 55(Web/remote parity)。**fixture 的 profile 是证据身份的一部分，不能把 allow-profile 的成功执行静默挂到 clean-profile cell 上**：两 profile 即使只差 collector 的 case-scoped allow，permission/executor/output 也正是被该条件改变的运行维度；正确做法是拆成 `web-search@clean-cli` 与 `web-search-execution@allow-cli`，或提供逐 cell、覆盖该维度的 exact-bundle profile bridge，不能靠“工具代码相同”外推。反过来，`unknown` cell 可以引用已取得的静态链和 zero-request fixture来精确说明“走到哪里停止”，但这些引用不自动把状态升级：WebFetch bundle 中存在 redirect/fetch/decode 代码，而全部 loopback case 在 domain-safety 前置拒绝，所以 transport 仍 unknown；WebSearch side query 真到达本地 fake provider，才足以裁决 success/empty/error executor。判据：matrix 生成前逐 cell 对齐 condition vector、fixture profile 与实际到达层；跨 profile 就显式拆行/桥接，静态可达代码和动态已执行证据永不混称。

61. 来自 plan 57(Notebook 与条件性 LSP parity)。**(a) 对 JSON 这类“语义对象相同、属性顺序也属于保真契约”的格式，不要为一个 adapter 全局改变 serializer 行为**：给 workspace 的 `serde_json` 开 `preserve_order` 会悄悄改变所有 JSON 输出；正确形状是在 notebook 模块内用局部 ordered AST，只让该格式保留 top-level/untouched object 顺序，普通协议与配置 wire 字节不受影响。判据：某格式要求 representation fidelity 时，把 ordered/formatting 语义封装在该格式边界，并用 untouched unknown fields + field order + no trailing newline 整体断言，不用全局 feature 制造远端影响。**(b) “完整读过这个文件”仍不足以授权结构化编辑，资格必须带 adapter provenance，且不同 kind 的 observation 绝不能仅因版本相同而合并**：raw JSON、被 7k 截断的 cell 输出、普通 Write/Edit 刷新的 full observation 都没有证明模型看见 cell ID；`FileObservation` 因此把 notebook-qualified 与 generic 分开，只有完整未截断的 cell-aware final tool_result 授权，失败/普通 mutation 撤销，worktree 用 fresh state。判据：危险操作依赖“模型以某种解释看过内容”时，authority key 至少包含 version + complete coverage + interpretation provenance，不能把磁盘 bytes 相同当成展示语义相同。**(c) feature flag 字符串和 loader locator 只证明条件链存在，不证明当前 profile 可注册或执行；门的每一级都要由正常发现链动态到达**：`ENABLE_LSP_TOOL=1` 两次仍无 LSP，plugin loader 又依赖 enabled-plugin profile，就只能记录“env-only gate 在 registration 前停止”；不能手塞 descriptor、假装 stub cleanup，或把负注册外推成 global missing。判据：条件工具实施前把 registration→discovery→transport→cleanup 写成 AND gate，任一级不可 hermetic 重放就保留 unknown，并让 verifier 反向拒绝超前生产实现与伪 lifecycle。

62. 来自 plan 58（调度）。**定时到期的可见事件与实际执行必须分离：worker 只写 typed Inbox，绝不能直接改写正在采样的 provider request；agent 只在 step/final boundary drain。**`thread/scheduler/updated` 是无 `turnId` 的 session-scoped 观察事件；server 真正自动唤醒时才以 CAS 抢 single-flight 并分配递增 turn ID。判据：任何异步来源都先问“它能否安全插入当前 turn”；不能，就只投递事实和唤醒信号，等既有边界接收，绝不伪造 `turnId: 0` 或把 prompt 插进 in-flight history。

63. 来自 plan 58（调度）。**可跨进程恢复的任务不能只按路径或 job ID 归属；durable scheduler 必须同时绑定 project identity 与 owner session，并把 claim 放进跨进程事务。**session-only job 只留内存；durable job 以 project key + owner 分区，在私有 no-follow store 的锁内读取、校验、claim、原子提交，两个同 owner runtime 才能保证只投递一次。损坏、schema/project mismatch、symlink 和锁失败一律保留原文件并 fail closed；无交互 frontend 不替用户处理错过的一次性任务，而是保留到同 owner 的可交互恢复。判据：恢复状态既涉及“谁能看见”，又涉及“谁能领取”时，身份键、锁与失败策略必须一起设计，不能以清空坏文件或进程内 mutex 冒充正确恢复。

64. 来自 plan 61（文件工具纠偏）。**模型输出预算、raw I/O 预算和 mutation verification 预算是三条不同边界，不能互相冒充。**Read 最终只展示 7k 字符，并不阻止它此前 `read_to_end` 超大或稀疏文件；whole-file diff 最终退化成 summary，也不代表 preview 没先分配完整旧内容。正确形状是在同一已打开对象上先查 metadata length、最多读 `cap+1`、读后再核 metadata/identity/version；只需验证版本或 committed bytes 时用 chunked fingerprint/equality，不把文件复制进 `Vec<u8>`。判据：任何“最终输出很小”的路径，都逐层列出 open 后读取量、临时分配量和验证方式；输出 cap 只约束模型上下文，资源 cap 必须在读取和分配之前生效。

65. 来自 plan 61（CRLF Edit）。**展示层把 raw representation 逻辑化后，所有依赖模型回传展示文本的 mutation 必须共享同一 logical→raw 映射，而不是让 preview/executor 各复制一套 replace。**Read 去掉行尾 `\r` 后，模型自然给 LF `old_string`；Edit 应先尝试 raw exact，只有零命中才折叠严格 `\r\n→\n`，仍执行 duplicate protection，并只重建命中 raw range。replacement 取匹配区局部 EOL，否则取全文件 dominant EOL（CRLF 严格多数才胜，平局 LF）；孤立 `\r` 与未命中 bytes 原样保留。判据：展示语义与存储语义不同的格式，preview 和 executor 只能调用一个纯 helper，且测试既断言用户可见变更，也断言未修改 raw bytes 逐字节不漂移。

66. 来自 plan 61（安全递归创建）。**批准后递归 mkdir 不是一个可先做后补安全检查的便利步骤，而是 namespace mutation transaction 的前半段。**preflight 只绑定最近既有 ancestor capability 与缺失 lexical components，批准前零副作用；批准后每段都相对 retained parent 创建并 no-follow 打开、记录 stable identity，最终 leaf/temp/rename 延续同一 capability 链。失败 rollback 还必须服从平台能提供的原子绑定：Windows 释放 retained child 后，相对 retained parent 以 DELETE access 重开同名 candidate，只有 identity 匹配且为空时才 disposition 这个已打开 handle；POSIX 的 inode check→`unlinkat(name)` 不能原子绑定，宁可遗留新空目录也不能误删竞态替换对象。竞争者创建、被替换或非空目录都不能碰；Windows 若拿不到 stable file ID、reparse 事实或 handle-relative rename 就 fail closed，不能退 pathname fallback。判据：凡审批后会创建多级 namespace 的操作，把 walk、identity、leaf race、commit、durability 与 rollback 一起设计，不能用 `create_dir_all` 加末尾 canonicalize 拼成安全性。

67. 来自 Plan 62（跨平台 shell process tree，已由原生 Windows 验收）。**(a) 进程树所有权必须在 user code 开始前建立，不能 spawn 后补 attach 更不能 attach 失败回退 direct-child kill**：Windows 先建 kill-on-close Job、root suspended CreateProcessW、Assign 成功后才 Resume；Job/process/thread/attribute/stdio handle 都用 RAII，错误路径保留原 Win32 error 但先 terminate+wait。**(b) root exit 与 pipe EOF 是两件事**：descendant 可继承 stdout/stderr 并在 leader 退出后继续持 pipe；正确顺序是 normal exit 先清 residual tree、timeout/cancel 先 terminate tree + reap root + wait empty，最后对 reader 设短 drain deadline，绝不能把 root wait 与无限 EOF 放进一个 join。**(c) 进程 containment、shell identity 与命令语言权限是三层独立边界**：Job 永不被 `disable_sandbox` 关闭但不冒充 filesystem/network sandbox；Git Bash executable 只由完整布局冻结；PowerShell 不因共享 executor 就套 Bash AST，opaque script 在 plan 拒绝、bypass 仍问且不 remember。判据：新增执行语言时分别回答“谁拥有后代”“执行的是哪个被冻结的程序”“权限层真正理解多少语义”，任何一层未知都 fail closed，不用另一层的保证冒充。

68. 来自 Plan 62 Windows 静态复审。**Win32 process creation 的安全边界包含“等待 future 的取消语义、attribute value 的 Rust lifetime、临时 inheritable bit 的全进程可见性、环境键的 OS 比较规则”，不能只看 CreateProcess/Job 调用顺序。**`spawn_blocking(WaitForSingleObject(INFINITE))` 一旦启动就不可由丢弃 async future 取消，故 `Child` 必须持唯一 JoinHandle 供后续 re-poll；`UpdateProcThreadAttribute` 记录的是 value 指针，不会复制 handle array，owner 必须活到 Delete；HANDLE_LIST 只限制目标 child，不能阻止同进程另一条 `CreateProcess(TRUE)` 偷继承临时 handle，因此所有生产 spawn 要共享从 inheritable handle 创建到关闭的短 gate；Windows env key 不能经 `to_string_lossy().to_lowercase()`，必须保留 raw UTF-16 并用 `CompareStringOrdinal(ignoreCase=TRUE)`。判据：任何跨 FFI 的“API 已返回成功”都逐项列 backing storage lifetime、取消后谁继续拥有 blocking work、资源 flag 对并发线程是否可见、排序/equality 是否由 OS 定义，并给 repeated-cancel/并发 spawn/ill-formed UTF-16 原生回归。

69. 来自 Plan 62 原生 Windows 验收。**root 已在 Job 中不等于所有间接 descendant 必然留在该 Job，尤其 app-package/broker 参与的 PowerShell `Start-Process` 路径必须用真实 no-survivor 观察裁决。**PowerShell 采用 debug-process gate 后，每个 descendant 的 create event 在首线程继续前检查 root/descendant Job membership，未受控者先 assign，任一 open/check/assign/continue 失败就终止 event process 与固定 Job 集；cleanup 只持 Job owner，不用 PID 枚举猜树。另一个方法边界是 immutable corpus 验证与 POSIX collector publication/PTY 自测必须分层：Windows 可完整校 hash/matrix/pair/可运行 report，并验证 POSIX-only collector fail closed，但不能伪跑 Darwin-only Plan 59 report。判据：原生验收既检查“测试真的跑了”，也检查平台不适用部分是明确边界而非 skip 后冒充通过。

70. 来自 Plan 63（live project policy）。**单调 refresh 与明确撤销是两种不同操作，不能把 revision 0 同时当 stale snapshot 和删除信号。**普通 store load/append publication 只允许 `incoming.revision >= current.revision`，防并发旧读把新 grant 回滚；用户删除 policy file 时则必须走显式 invalidate，再重新读取确认 deletion 没与并发 append 交错。判据：共享 snapshot 若既要抗 stale publication 又要支持撤销，分别提供 monotonic refresh 和 authoritative invalidation API，不用一个比较规则猜调用意图。

71. 来自 Plan 63（private directory capability）。**“可查找目录”的 descriptor 与“可 fsync 目录”的 descriptor 不是同一种能力。**Linux `O_PATH`/macOS `O_SEARCH` 允许穿过 owner-search-only 目录，但 `sync_all` 会失败；全改 `O_RDONLY` 又会拒绝合法的 `0100` 私有目录。正确形状是 lookup walk 使用 search descriptor，ensure/write/rename durability 路径另开 read-capable directory descriptor；Windows 对应地全程保持 directory HANDLE + relative NtCreateFile/rename。判据：目录 capability 按实际操作拆 lookup/create/sync，不因它们都叫“目录 fd”就复用一组 flags。

72. 来自 Plan 63（worktree base）。**把 effective cwd 传进下一层仍不足以保证操作基于该 workspace；callee 若重新从 repository primary root 推导 HEAD，语义仍会悄悄回到主 checkout。**task/workflow isolation 不仅 caller 要传 `EffectiveWorkspace.cwd`，`BasePolicy::Head` 也必须在这个 cwd 上 `rev-parse HEAD`。判据：修复 context plumbing 后，沿调用链继续追每个派生事实的实际查询根；任何重新 discover primary/root 的步骤都可能抵消上游传参。

73. 来自 Plan 63（native approval wire）。**严格 JSON-RPC 版本不能只验 initialize 请求；response、notification、reverse request 与 UI emit 失败路径都属于同一授权边界。**Desktop worker 对每个 response/notification/reverse request 要求 exact `jsonrpc:"2.0"`，approval payload 验必填字段、scope 枚举与去重；pending 注册或 emit 失败必须 rollback 并立即 decline。判据：一个协议字段会影响授权时，从 handshake 到 pending waiter 到前端投递逐跳列 fail-closed 结果，不能让 malformed 消息靠另一层“应该会拒绝”悬挂或获批。

74. 来自 Plan 63（advisory lock 与 fork）。**CLOEXEC 只保证 exec 后关闭，不保证 fork 到 exec 之间没有短暂继承同一 open-file-description。**并行测试/生产 spawn 若在 lease drop 周围 fork，单纯 drop parent fd 可能让立即 reacquire 看到 `EAGAIN`；Unix lease Drop 应先显式 `flock(Unlock)` 再关闭。判据：依赖“最后一个 fd close”释放的进程级锁，必须考虑并发 fork 的继承窗口；需要立即可重取时显式 unlock，不能只信 CLOEXEC。

75. 来自 Plan 66（后台工具资源化命名）。**公开 JSON Schema、执行器解析和资源 registry 是三层独立边界；改了工具名或 `additionalProperties:false` 不等于运行时已经 fail closed。**dispatcher 可被恢复历史、测试或外部调用直接喂入未经过 schema validator 的 JSON，因此可选布尔字段若用 `as_bool().unwrap_or(false)`，错误字符串会静默变成前台执行；无 ID 的 activity barrier 若只索引 `timeout_ms`，误传 `agent_id` 会静默等待。每个公开入口要在任何 spawn/持久化副作用前用 `deny_unknown_fields` 或等价 strict parser 拒绝未知键和错误类型。资源专属 stop 还要验证完整负笛卡尔积：Agent/Program/Workflow 共用 registry 不能推导 Shell→三者的反向提示，`workflow-N` 与 durable `wf_*` 也不是同一身份。判据：做破坏性协议收口时，同时表驱动锁定 catalog、parser、每对错误 ID 的定向提示和每类正确 stop；Schema 是模型提示，不是执行器的输入防线。

76. 来自 Plan 72（root-owned Task V2）。**共享 work graph、独立 execution resource、结果 mailbox 是三层，不应因为它们同属一个 session 就让所有 Agent 共同编辑同一状态。**没有 Team/claim/assignment 时，child 的契约是“执行 prompt → 返 result”，root 才拥有编排图；`Config` clone 同一个 `Arc<TaskRegistry>` 只是内部 service 拓扑，不等于模型 capability。能力收口必须同时做 provider catalog 缺席和 dispatcher runtime gate，并以 `ToolCtx.depth` 判 root；custom allowlist 只能缩小能力，不能授予 root-only 工具，forged/`call_tool` 调用还要在 hooks/permissions/handler 前 fail closed。判据：设计多 Agent 状态时先分清“谁规划、谁执行、结果怎么回”，只有存在正式协作协议时才开放共同写图；数据结构可共享不代表操作语义应共享。

77. 来自 Plan 73（删除 Task V2 owner）。**没有运行时消费者和 identity binding 的 free-form coordination label 不是“先留着以后用”的扩展点，而是会诱导模型制造不稳定状态的伪契约。**真实 evaluator 已证明同一 lifecycle 可随机得到 `owner:"assistant"` 或 null；description 里劝模型别填只能改变概率，不能形成不变量。既然没有 Team/assignment/claim，正确收口是从 schema、strict parser、storage、output、预算和当前文档整条删除，并对 string/null 都在副作用前 unknown-field reject；若未来前提改变，再以 typed assignee/claim 绑定真实 identity 重新设计。外部 fixture 的 owner 是取证事实，只改 native projection，不能顺手抹历史。判据：公开字段若既不驱动权限/路由/状态机，也没有明确消费者，先删除而非靠 prompt 约束；兼容边界用 strict rejection 和 mutation-negative 锁死。

78. 来自 Plan 74（Task graph revision fence）。**持续可变的 UI 投影应消费单调 revision 的 canonical full snapshot，而不是从工具文本反解析或在前端应用 task-local patch。**registry 在同一写锁内完成校验、commit、revision 与全图投影，锁外只发布 immutable snapshot；description-only/no-op/失败不推进 display revision，clear 即使空图也推进并发布 empty snapshot，TUI 只接受首个 seed 或严格更高 revision。这样 `/clear` 的 reset fence 能压过迟到事件，reverse `blocks` 也不会因漏 patch 失真。判据：UI 若只是唯一真值的投影，让 producer 原子给 full state + generation，让 consumer full replace + stale reject；不要让 tool output、history cell 或第二套前端 reducer 成为隐含真值。

79. 来自 Plan 74（non-Cell live chrome）。**会变化且不能进入历史的 UI 必须和 transcript Cell 分层，并让 draw 与 overflow commit 共享同一高度分配器。**Task panel 若变成 Cell 会冻结进 native scrollback，若 draw 单独预留而 commit 不知情则会把仍需显示的 transcript 错误提交。正确形状是 `live_chrome_layout(App,width,height)` 同时算 activity、Task rows 与 reserve，overlay/极小终端只改变这次投影，不改 graph 或显隐偏好。判据：新增 composer 周边动态 chrome 时先定义一个纯 layout budget，由绘制与持久化/scrollback 两侧共同消费；测试同时锁 hard cap、折叠、CJK、overlay 与“状态不成为 Cell”。

80. 来自 Plan 88（execution provenance）。**provenance 是 admission 与 terminal ownership 的内部事实，不是 permission/provider receipt、execution checkpoint 或万能 ID。**session/thread、local mailbox、transient execution、durable run、rollout、workspace/worktree 与 root Task 必须分型保存；receipt 在 admission 前由唯一 validator mint，并贯穿 register/attach/finish。持久化 sidecar/journal 只保存 audit evidence，缺失或损坏时明确 unavailable，不从 display text、路径、tool 名或 ID 后缀重建 live route，也不因此让安全执行或完整 cache result失效。判据：新增 child/container 生命周期时先列清每层 identity 的 owner 与恢复范围，再用 flat typed ref关联；任何字符串推断、跨层 parse 或把 evidence 当授权/路由真值的设计都应 fail closed。

81. 来自 Plan 89（provider terminal/reasoning continuity）。**typed provider terminal 和 opaque reasoning 来源必须在各自唯一 owner 处保留，不能靠 error text、usage、session current model 或 model-name heuristic 事后重建。**sampling 传播原始 `AssistantOutcome`/`ProviderFailure`/semantic watermark，core 只在最终 UI/wire 边缘生成字符串；assistant message 同时绑定无凭据 provider identity、API family 与 exact final wire model，Messages/Responses 只有 exact match 才回放，legacy/mismatch 在网络前 fail closed且不得自动 continuation/fallback，Chat 只因其明确的 no-replay contract 才剥离 reasoning。private provenance 随完整 Message 穿过 compaction tail、resume/fork，但 public history/snapshot 与 context estimate都必须排除它和 opaque bytes。判据：新增 provider/fallback/compaction 轨时，先证明历史 reasoning 的产生 rail 与最终 wire model兼容；证明不了就停止，而不是删掉证据后再问模型生成一份看似完整的新答案。

82. 来自 Plan 100(TUI resume 加载历史慢)。**一个被循环调用的原语,其单次成本可能与"要处理的数据量"无关、只与"调用一次"有关;这种原语上做 per-item 调用是隐藏的 O(item) 性能坑,合并成批把它降到 O(批)。**满屏高 inline viewport 的 `insert_before` 每次固定一次满屏 scroll+`clear_region`+flush,与块高无关(ratatui `insert_before_no_scrolling_regions` 收尾必 `self.clear()`);于是 `-c` resume 逐 cell 提交历史 = N 次满屏重绘(用户报"滚很久"),而先把逐 cell blocks 合并成"行数≤cap"的少数批次(单 cell 永不跨批切、超 cap 自成一批,`insert_before` 内部本就按屏高分块)即降到 O(批),典型会话一两批搞定。三条可复用判据:**(a) 估"循环调用某原语"的成本前,先量这个原语的单次成本是否与 payload 成正比**——不成正比(固定开销主导:一次全屏清屏、一次 syscall、一次 flush、一次网络往返)时,per-item 循环就是伪线性坑,合并/批处理是正解,cap 用来钳住单批的瞬时内存/延迟(这里 512 行把 `width×height` 缓冲钳在几 MB)。**(b) 这类性能修复的验收信号是"原语调用次数不随 item 数线性增长"**(计数 backend 断言 `clear_region`/`insert_before` 次数 = O(批)),不是"看起来变快了"——后者只有真终端人工 dogfood 能定,自动化只锁 O() 阶。**(c) 性能诊断先坐实用户描述的真实症状再下结论**:本 plan 一版误判成"启动器每次 `cargo build`",被用户一句"不是编译,是启动后历史一格格滚"纠回渲染路径——症状("滚很久"= 逐格重绘)本身就指向根因,别急着归因到最显眼的慢环节(编译)。是教训 7"性能工程不改格式"之外的一条:先证明成本模型,再决定循环粒度。

83. 来自 Plan 101(TUI scrollback CJK 每字多一个空格)。**关掉一个上游库"更全能"的 feature 时,可能连带丢掉那条路径独有的正确性副产物;哪条代码路径产生哪个正确性保证,得逐路径核实,不能假设"同一 API 的两条实现分支行为等价"。**ratatui `insert_before` 有两条实现:scrolling-regions 开(`draw_lines_over_cleared` 用 `old.diff_iter(&new)`,会按符号宽度跳过宽字符续格)vs 关(`draw_lines` 把临时 buffer 每个 cell 原样 `backend.draw`,不 diff、不跳续格)。plan 99 为躲 iTerm2 DECSTBM smear 关了 scrolling-regions,于是连"跳宽字符续格"这个只在 diff 路径里做的动作也一起没了——续格 `" "` 被发给终端,crossterm 按宽度 1 记游标,每个双宽 CJK 字后恰好空出一列(`关键` → `关 键`)。而实时视口走 `Terminal::draw`,它内部先 diff 再交给 backend,续格本就不在流里,所以"实时紧、提交进 scrollback 松",正是用户说的"有的没有"。三条可复用判据:**(a) 关某上游 feature / 切某实现分支前,列出"另一条分支顺手做了什么",逐条确认这条分支是否也做**——feature flag 常把正确性动作和它想控制的行为捆在同一路径,关一个连带关一串。**(b) 定位"两条路径行为分叉"最直接的证据是记录型 backend/adapter**:抓两条路径实际发给底层的原始流对比(这里 `Backend::draw` 收到的 cell 序列),比读源码猜更快坐实,也能反过来写成回归断言。**(c) 补正确性时补在"所有路径的必经收口"而非某一条**:kloop 所有 draw(实时 + `insert_before`)都过 `PinnedBackend`,把 skip 复刻在它的 `draw` 里,对已跳过的实时流是可证 no-op(续格非连续、`next_x` 不匹配不误删),一处补齐两条路径。与教训 82 同源(都出自 dogfood + 读 ratatui-core 0.1.2 源码坐实),但方向相反:82 是"关 feature 后性能路径的固定开销",83 是"关 feature 后另一条路径丢了正确性动作"。

84. 来自 Plan 102(`/effort` 跨轨会话内旋钮)。**一个 provider 参数能不能在对话中改,取决于它被烘焙在哪一层;而「这个参数的合法取值集」到底长什么样,必须先测再定——照训练期印象写一张本地表,会同时产生假阴性(挡住合法值)和多余枚举(收了没人支持的值)。**kloop 的 `effort` 原本烘在 `Provider::OpenAiResponses` 的构造里,而 catalog 是「每个配置 id 一个 `OnceLock` 缓存的 Provider 实例」,于是会话中改 effort 等于要重建整条路由——真正的修法是把它从**构造期**挪到**请求期**(`stream_attempt` 增参),会话态持有唯一真源,`Provider` 什么都不烘。四条可复用判据:**(a) 判断一个新会话字段该不该进 durable receipt/时间线,标准是「它是否参与 provenance 匹配或 reasoning replay」**——effort 不参与(同 provider 同 model 的响应,改了 effort 仍可回放),所以它随 frozen route 走但不进 `ProviderRouteReceipt`,避免去动 revision 单调性与 wire;代价是 resume 后回落配置默认值,这条要写进 README 而不是假装没有。**(b) 首版我按 `api_family` 硬编码了「每轨接受档位子集」、词表里还带了 `minimal`——真实跑一次两条都被推翻**:同一端点对 `gpt-5.6-sol` 在 responses 和 chat 两轨都接受 `none/low/medium/high/xhigh/max`、只拒 `minimal`(400 里直接枚举了支持值),Anthropic 轨 `low..max` 也全通;即**接受集是模型属性不是轨属性,而且两轨实测毫无差异——差异是我编出来的**,那张表多拒了 `xhigh`/`max` 又漏了 `none`,`minimal` 则是没有任何实测模型支持的旧印象残留(已删)。教训:**「在最早处 fail closed」只有当你真的知道那个集合时才成立;不知道就别假装知道——把校验缩到自己确实拥有的那部分(kloop 只管拼写,打错字仍当场拒),其余交给拥有它的一方并如实透传其错误,因为它的报错通常比你的表准(这里 400 直接列出了支持值)。**(c) 要问出「谁接受什么」,写一个逐值打 ACCEPTED/REJECTED 的探针测试,并且**必须带一行「不发这个字段」的对照**——anthropic 轨首轮全行失败,正是对照行也 429 才认出那是代理限流而非 effort 被拒;第二轮对照行通过后 `low..max` 全绿,而 `none`/`minimal` 仍回 429 限流文案(非 400),**这种情况要记「未定论」而不是记「不支持」**。**(d) 「会话级旋钮」与「每 provider 配置默认值」并存时,必须显式定义切换时的合流规则**——这里是「用户显式设过就粘着走(含显式 `unset`),没设过就跟随目标 provider 的配置值」,加一个 `effort_pinned` 位就够。**(e) 「同一个概念在各轨叫不同名字」往往还不够——它可能在某条轨上根本不属于同一个参数。**`none`(不推理)在 OpenAI 两轨是 effort 的一个取值,在 Anthropic 轨却归 `thinking: {"type":"disabled"}` 管,发 `output_config.effort:"none"` 是无效的。我按「字段改名」建模,于是 `none` 那行在真实 anthropic 上一直失败,又恰好被该代理的 429 掩盖成「未定论」——是用户直接点出语义归属才定位。教训:**跨后端统一一个旋钮时,逐档位确认它在每条轨上落在哪个参数,而不是假设「同一组取值只是字段名不同」;并且当某一行在真实测试里总是失败、而失败信号又含混时,优先怀疑自己的映射错了,别停在「环境问题」上。** 另外一条命名教训:`off` 当初不歧义,是因为词表里还没有 `none`;测出 `none` 是真实档位后两者并排就成了同义词,遂改名 `unset`(精确指「不发这个字段」)——**词表变化会追溯性地毁掉原本清晰的命名,加值时要回头复查旧名字**。

85. 来自 TUI footer `N% ctx` 恒为 0(2026-08-28,现场修不属任何 plan)。**给人看的实时指标,发布点要落在这个数真正变化的粒度上,而不是最外层生命周期的收尾。**`Event::Usage` 原本只由三个前端(TUI worker / server / headless)在 turn 末各发一次,而一个 agentic turn 动辄几十轮几十分钟:整个第一个 turn 里 footer 一直显示 session 开局的种子值 0,用户看到的就是「总是 0」。正解是把发布点下沉到 agent loop 的 round 边界(记完 assistant + `note_usage` 之后 `ui.emit(&Event::Usage(history.estimated_tokens()))`),前端原有的 turn 末事件保留作收口(它多含最后一轮的 tool result)。三条可复用判据:**(a) 「UI 数字不动」先分清是算错还是没发**——`--headless --json` 跑一遍看事件里的值(这次 `thread/tokenUsage/updated` 是 7708,数值链路完好),值对就直接指向发布时机,省掉一整轮对 estimate/provider usage 解析的排查(当时我已经在怀疑代理回 0 usage,实测否掉了)。**(b) 把事件发布下沉进内层循环时,凡是子 agent 共享同一个 `Ui`(kloop 的 `run_agent` 就是 `ctx.ui.clone()`),必须按 `depth == 0` 关闸**,否则子 agent 自己那份 History 的估算会盖掉会话的数字。**(c) 用户截图里的状态条本身就是证据**:`esc to interrupt` 说明截图时 turn 正在跑——这一条就把「值算错了」排除、把根因钉在「turn 内不发布」上。

**plan 1–13、15、16、18、20、21、23、25、26、27、28(片 1+2+3)、29(片 1+2+MCP 图:图片输入,用户顶层图 + 工具读图 `read_file` 判 MIME + `ToolResult` String→blocks 三轨 + MCP 工具图结果抬成 image 块)、31(grep/glob 路径级保护:read deny + 敏感路径统一过滤读类工具输出)、32(指令文件高级特性片 1+2:@import 递归展开 + `.kloop/rules/*.md` + `AGENTS.local.md`/`CLAUDE.local.md` 覆盖;片 3 子目录懒加载挂账)、33(非交互 headless `--headless`)、34(MCP 远程 streamable HTTP)+34b(MCP 远程 OAuth 2.1)、35(worktree 隔离切片 1+2:`run_agent {isolation:worktree}` 子 agent 隔离 + `Config.cwd` 一级化穿全链工具[切片 1];`enter_worktree`/`exit_worktree` 模型工具 + `--worktree[=name]` CLI 会话级隔离,运行时可变 cwd 槽 + `effective_*` 收口[切片 2];**server 会话 worktree 已支持**——每 thread 独立槽 + `thread/worktree` 通知；shutdown 无 remove intent 时保留 session active tree，task-owned clean tree 才自动清理，显式 Managed remove 才 teardown)、36(用户自定义命令三片:`.kloop/commands/*.md` 单文件作 skills 第二发现根 `SkillSource::Command` 只 `/name` 可调[首片] + `!cmd`/`@file` 注入走 bash/read 权限门[二片] + 注入统一到 `skill` 工具模型路径[三片])全部完成;plan 22 完成机制 + 用户 steering(子 agent 回灌已由 plan 26 建异步派发承接);plan 26 完成异步派发引擎切片 1+2+3 + 轻量 interrupt(`run_agent{background:true}` fire-and-forget + `BackgroundExecutions` 注册表 + `wait_for_activity`/`stop_agent` + TUI autowake;inbox 升级为类型化信号队列 `Inbox`;真 key anthropic 轨闭环已过;**无挂账**——注册表大泛化已收尾(2026-07-14 关成"不合并" + 回灌类改名 `BackgroundExecutions`/`ExecutionStatus`)、切片 5 落盘已由 plan 17 片 3 完成);plan 23 完成内置 slash 面(`/help`/`/cost`/`/compact`/`/clear`,用户模板挂账,开工时用户转 scope);plan 24 code mode **全部完成**(`kloop-codemode` QuickJS 引擎 + `run_program` op 层重入权限 gate + `agent()` + pipeline/parallel + UI 观察 + MCP 暴露[plan 27] + 资源治理 caps/Limits 配置化 + 后台 program + journal resume,真 key 各片已过;**无挂账**;保存复用归 plan 23;budget/并发 pacing/富进度树"不做"附依据);**plan 27 彻底收尾**——code mode MCP 暴露全三片:切片 1(inline 暴露)+ 2(defer 紧凑清单,`from_program` 跳过 locked)+ 3(MCP 工具回结构化 `CallToolResult` 对象、glob 回 `string[]`),真 key anthropic 轨 inline/defer/结构化/glob 四侧验收全过,外加自发采用验证(不点名 run_program、给 MCP 扇出任务,sonnet-5 自发选它);plan 14 完成切片 1(grep+glob)、3(后台 bash)、2(web 工具);plan 17 **全部切片完成**——1(并行 `run_agent`)+ 4(UI 呈现)+ 2(自定义 agent 类型)+ 3(子 agent 历史持久化,统一落所有子 agent)+ 5(hook agent 字段 + SubagentStart/Stop,Option B 对齐两家),片 6 由 plan 26 承接;plan 19 完成片 1(macOS seatbelt 执行原语 + 最小逃逸口)+ 片 2(auto-allow 双轴联动)+ 片 3(代码级 escalation 环);tools 已拆目录(缝在 `tools/mod.rs`,实现按领域一文件)**。plan 15 开工时用户扩了 scope(三线协议:/v1/messages、/chat/completions、/v1/responses 全支持),唯一挂账:Responses 加密 reasoning 往返仅 wiremock 锁定,真实锻炼需官方 OpenAI key。后续 plan(顺序是建议、可按用户意愿调换,取舍点都标了"开工时定/问用户"):
- **plan 14(收尾)** 图片输入已由 plan 29(片 1+2)承接完成;grep/glob 路径级保护已由 **plan 31 完成**(read deny + 敏感路径统一过滤读类工具输出,cc `getFileReadIgnorePatterns` 精神)。write_stdin 已由 **plan 30 决定不做**(采 cc 取舍,见下)。切片 1/2/3 双轨验收全过。
- **plan 17(✅ 全部完成,2026-07-14)** 五片全清:1(并行 `run_agent`)/2(自定义 agent 类型)/4(UI 呈现)/3(子 agent 历史持久化)/5(hook agent 字段 + SubagentStart/Stop),片 6 由 plan 26 承接。**片 3**:子 agent 落 Rollout(原纯内存跑完即焚)、首行 `subagent_of` 行级指回父触发行、`--list-sessions` 标 `[sub-agent of …]`、resume picker 排除子会话(统一落所有子 agent)。**片 5**(Option B 对齐两家):pre_tool/post_tool 加 `agent` 字段(主 payload 逐字节不变)+ 独立 `subagent_start`/`subagent_stop`(子 agent 走这两个而非 pre/post_turn,stop 带子 transcript 路径 + 结果);为何仍分裂而非 post_turn+agent 统一见教训 23。片 6"统一任务注册表"回源后决定**不合并**`BackgroundShells`(平行 `BackgroundExecutions`,依据见 plan 26)。残留小账(非切片):并发批无上限、子 agent note 不带标签、subagent 事件 agent_type matcher。
- **plan 18(✅ 全部完成,2026-07-14)** server `thread/fork` + TUI 按键选点(Ctrl+R 原地 rewind)均已补,无挂账。详见 plan 18 完成记录。
- **plan 19(后续片)** 片 1(seatbelt 执行原语)+ 片 2(auto-allow 双轴联动)+ 片 3(代码级 escalation 环)已完成。剩余只有平台扩展:Linux 片对 bwrap+seccomp(landlock 是 legacy;`sandbox/` 已是目录模块,平台后端落 sibling 文件 `linux.rs`——**不拆独立 crate**:Linux-only 依赖用 `cfg(target_os)` 门控即可、helper 二进制用 arg0 dispatch 复用主二进制,拆 crate 仅在 unsafe 面/编译成本有痛感时再议;本机无法手工验收,宜等仓库推远端后 Linux CI 能跑再做);Windows 更后,且缝要从 argv-prefix 改成 spawn-owning trait(restricted token/AppContainer 无包装二进制)。macOS 侧沙箱功能已完整。

编号 = 建议做序(低编号先做);均备忘、未开工、可按用户意愿调换:
- **plan 20(已完成)** TodoWrite / 计划工具:`todo_write` 整表替换,存 Config 过程态、子 agent 隔离、readonly 自动放行、TUI/plain/server 三前端 checklist 呈现。真 key 双轨验收已过。详见 plan 20 完成记录。
- **plan 21(已完成)** Edit/Write 的 diff 呈现:`ConfirmRequest.preview` 带 unified diff(`similar` crate、`core/src/diff.rs`),权限门生成、三前端渲染(TUI/plain 彩色、server `preview` 字段)。真 key anthropic 轨验收已过。详见 plan 21 完成记录 + 上文能力条目。
- **plan 22(已完成机制 + 用户 steering)** 中途注入:step 边界注入队列(`Config.inbox`,round 边界 drain + 收尾兜底,成 user 消息带 cc 式 framing),首客户用户 steering(TUI Enter-while-running 软注入,不断当前工具)。真 key anthropic 轨验收已过(sonnet-5 mid-turn steer 边界注入 + 模型响应闭环)。**子 agent 回灌已由 plan 26 承接**——回源(三家真读,file:line 沉淀 refs/README steering 一节)确认它整套依赖异步派发,kloop 原为同步 task;plan 26 建了异步派发引擎,回灌 push `InboxItem::SubAgentResult` 进父 inbox、drain 侧原样复用。enqueue 侧仅 plain 仍挂账(阻塞读的平台事实,主循环读一行→跑完整 turn→再读,turn 运行期不读 stdin);server `turn/steer` 已补(`crates/server/src/methods/turn.rs` 的 `turn_steer`)、TUI Enter-while-running 活。详见 plan 22 完成记录。
- **plan 23(已完成内置面 + 用户模板已由 plan 36 承接)** slash 命令:内置 `/help`/`/cost`/`/compact`/`/clear`(`core/src/commands/` 目录模块,一命令一文件),plain 内联 / TUI 路由进 worker,仅空闲执行。**plan 38 期加 `/exit`**(`SlashResult.quit` 标志 + `exit.rs`;TUI 发 `AgentEvent::Quit` 走同一 restore 干净退出、plain break、server 惰性——多会话进程不因一 thread 退,回一句提示;真 key PTY:TUI `/exit` 退出、光标落列 0)。开工时用户转 scope 为纯内置;**用户自定义 `.kloop/commands/*.md` 带参模板由 plan 36 首片完成**(不是 `commands/custom.rs` 姊妹,而是作 skills 第二发现根——回源后 cc 已把 commands 折进 skills,见 plan 36),`!cmd`/`@file` 注入仍挂账。plain REPL 真跑验收已过,`/compact` 真 key 挂账。详见 plan 23 完成记录 + 上文能力条目。
- **plan 24(✅ 全部完成)** code mode / CodeAct:`run_program` 工具——模型写 JS 编排工具/子 agent,中间结果留程序变量、只回最终产出。**引擎定 QuickJS(rquickjs)非 V8**(回源:V8 是 codex 血统 + Cloudflare 平台红利,非 CodeAct 需求;kloop 无 V8 基建,rquickjs 更轻且能力更全)。**命脉已落地**:每个工具/agent 调用重入既有 `run_one`/`run_agent_tool` gate(`HostBridge` trait 倒置避免 crate 循环)。回源结论已回填本 plan;引擎 13 + core 8 + agent 1 测试全绿。**真 key 验收已过**(plan 27 的真机跑:模型写 program 编排内置 + MCP + `agent()` 闭环,gate 生效)。已完成切片:`pipeline()`、UI 进度观察、**MCP 工具暴露 + 结构化结果(plan 27)**、**资源治理 caps + Limits 配置化**、**后台 program(复用 plan 26 异步基建)**、**journal resume（历史验收；现行写入/回放格式由 Plan 88 升为 v3，旧 v1/v2 不迁移、不双写）**。**plan 24 全部完成,无挂账**。保存复用归 plan 23。**不做(附依据)**:token budget(cc null 占位 no-op)、并发 pacing(破 uncapped 先例)、更富进度视图。详见 plan 24 完成记录。
- **plan 25(✅ 完成)** TUI 审批弹层可滚动:`App.confirm_scroll` + `on_confirm_key` 滚动键(↑↓/jk/PageUpDown)+ `draw_confirm` 重构(可滚 body / pin 选项 footer / `title_bottom` 滚动 hint / 偏移 over-scroll 自纠);`core/src/diff.rs` `MAX_PREVIEW_LINES` 40→500(松上界挡病态,普通编辑不截)。373 测试全绿含 `TestBackend` 端到端 headless 渲染;真键手感用户真 TUI 已过(120 行 new-file diff 滚动顺/选项钉底/hint 对)。教训 20(过渡妥协退到最松但保上界 / 可滚必配 pin 动作条 / TestBackend 补交互渲染网)。详见 plan 25 完成记录。
- **plan 26(✅ 完成,切片 1+2+3 + 轻量 interrupt)** 异步派发 + 子 agent 回灌:`task{background:true}` fire-and-forget(立即返 `agent-N` id、detached 子用独立 cancel token 跑、终态 push `InboxItem::SubAgentResult` 进父 `Config.inbox`——plan 22 drain 侧原样复用);`wait`(信号不搬运,clamp 10s/30s/1h,steer 可打断)+ `stop_agent`(取消跑飞子);TUI **autowake**(空闲子完成自动起交付 turn,守卫 `autowake_ready`;plain/server 无事件循环不 autowake,下一 user turn/`turn/start` drain)。inbox 升级 `Vec<String>`→类型化信号队列 `Inbox`。**回源纠偏两点**:Interrupted 不回灌(随 codex is_final,cc 反而回灌 killed+partial)、注册表不合并(`BackgroundExecutions` 与 `BackgroundShells` 平行)。承接 plan 22 deferred 的第二个 inbox 消费者 + plan 17 片 6。也是 plan 24 code-mode 异步 `agent()` 的地基。真 key anthropic 轨闭环已过。~~挂账~~ **全部收尾**:~~注册表大泛化~~ **已收尾(2026-07-14:关成"不合并"——两注册表按交付模型正确分离,回灌类 `BackgroundExecutions`(结果→inbox)vs 文件类 `BackgroundShells`(输出→文件);回源坐实两家不合并,硬合并为整齐牺牲类型安全。收尾 = 回灌类改名 `AsyncAgents→BackgroundExecutions`/`AgentStatus→TaskStatus`,因后台 program 让它名副其实——纯改名,411 测试不变)**;~~切片 5 异步子落盘~~ **已由 plan 17 片 3 完成**。**plan 26 无挂账**。详见 plan 26 完成记录 + 教训 21。
- **plan 27(✅ 彻底完成,切片 1+2+3 + glob)** code mode:MCP 工具暴露给 program。program 面 + `run_program` TS 声明并入外部 `ToolSource`(MCP)工具;结构改动 `run_program` def 生成点从 `tool_defs` 上移到 `all_tool_defs`(拆私有 `builtin_defs`);运行期 `tools` 永远含 source 方法,defer 只改 description(inline 全量 TS / defer 紧凑名单)。**命脉决定 2 回源纠偏**:随 codex——defer 开时降级紧凑 name+desc 清单,**非** plan 原倾向的全量 TS(教训 11)。`ToolCtx.from_program` 让 program 调 deferred 工具跳过 `locked()`(纯发现门,deny/权限/沙箱照常)。真 key anthropic 轨 inline + defer 双侧验收已过(stub MCP server)。**切片 3(结构化 `CallToolResult`)已完成**:MCP 工具在 program 里解析成结构化对象(`Promise<CallToolResult>`:`.content[]`/`.structuredContent`),非拍平文本(内置仍 `Promise<string>`);`ToolSource::call` 返回类型 String→`SourceOutput{text,structured}`(6 impl),wire 侧 `McpClient::call_tool_structured` 保留原始 CallToolResult,`execute_tool` 把结构化投进 `ToolCtx.program_result` 按调用旁路(run_one 只回 text),`HostBridge::call_tool`→`Result<Value>` 引擎 json→JS 对象;isError 仍 throw。**glob 例外**:内置里唯一"数据天生是列表"的,program 拿 `string[]` 路径数组(复用 `ToolCtx.program_result` 旁路,`run_program_def` 按名覆盖输出 TS 为 `Promise<string[]>`);grep 不结构化(3 个 output_mode 会让返回类型随入参变、更糟,program 自行 split)。回源印证:codex 内置默认回 string(`response_input_to_code_mode_result` 的 `Text→JsonValue::String`),只有数据天生结构化的工具(current_time/plan/view_image/多 agent/`tool_search→数组`)才回对象——kloop 的 glob↔codex 的 tool_search→数组同理;**kloop 里 program 调不到 tool_search**(不在 program 面,靠 description 清单发现)。真 key 验收已过(program 读 `r.structuredContent.vowels`;glob 拿数组 `Array.isArray`/`.length`/`[0]`)。详见 plan 27 完成记录。
- **plan 31(✅ 完成,2026-07-15)** grep/glob 路径级保护:read deny + 敏感路径统一过滤读类工具输出(cc `getFileReadIgnorePatterns` 精神)。`Permissions::read_path_blocked(&Path)` = `PathFacts.sensitive` **或** 任一 deny 规则 `matches_path("read_file", …)`(复用现成机件;whole-tool `read_file` deny 也命中全部);grep/glob 在读内容前对每个命中文件跑一遍、命中即剔除,末尾 `[N path(s) hidden by deny/sensitive rules]`(输出过滤非权限门 ask——树遍历一次碰一堆文件,单路径 ask 不适配)。三决定取倾向(跳过+计数 / 复用 read deny / 敏感一并过滤);仅 `allow_all` 不过滤,`--permission-mode bypass` 仍过滤(对齐门的 bypass 免疫)。单测 5 新(`cargo test --workspace` 482 绿);**真 key 双轨验收已过**(anthropic sonnet-4-6 + openai gpt-5.4-mini grep 敏感树,rollout 实据证 `.env` 秘密词/`.pem` 正文零泄、遮挡提示被模型逐字转述;sonnet-5 因 429 换 4.6)。挂账见 plan 不做节(独立 allow / `grep(<glob>)` 规则形 / 搜索根 ask 门 / 延伸进 bash cat/rg)。详见 plan 31 完成记录 + 教训 31。
- **plan 30(✅ 决定不做,2026-07-15)** write_stdin(交互式后台进程):回源三家(codex 唯一有 `unified_exec`+`write_stdin` 且放行;cc/claw 无),用户选 **cc 的取舍——不开交互 stdin 通道**。后台 bash 保持现状(`stdin(Stdio::null())` 不动),要交互走"重构成一次性命令"(`python3 -c`/heredoc/管道,今天就支持)。理由三坑(REPL 逃逸不过门 / 裸管道对真交互程序半吊子要 PTY / 跨 turn 隐藏会话态)见教训 30 + plan 30 决策记录。真有痛感再重启,届时连 PTY 一起做 + 重估权限门。
- **plan 28(✅ 片 1+2+3 完成,2026-07-15)** skills:模型按 `description` 自选的可复用 prompt 包,公开 Agent Skills 规范 `SKILL.md`(`serde_yaml_ng` 解析),"下载即用"。`.kloop/skills`(项目)+ `~/.kloop/skills`(全局)发现(不扫 `.claude/`);两触发面(模型 `skill` 工具 / 用户 `/name`)同一展开(`$ARGUMENTS`/`$N`/`${CLAUDE_SKILL_DIR}`);catalog 搭 `injected_context` 渐进披露(**depth-0 only**);inline 回灌成 tool_result 续跑。**片 2**:`context: fork` 正文作隔离子 agent 跑(复用 task,`model` 覆盖)、只回结果;`/name` 恒 inline;skills 收敛 depth-0(fork 观察反推,省子 agent token + 去 re-trigger)。**片 3**:`allowed-tools` 限制 fork 子 agent 工具集(cc 工具名映射→kloop、未知透传;复用 tool_allowlist,限制非授权)。真 key anthropic 轨验收已过(不点名自选[教训 18]+ `/name` 手调 + fork 隔离 + 限制精确 scope 子 agent)。**开工两次拍板**:片 1 载体走公开规范否掉 skill.toml + 用 YAML 库(教训 26);片 2 `allowed-tools`/`effort` 挂账(教训 27,片 3 已补 allowed-tools)。**挂账**:`effort`/bundled/`paths`/使用排名/远程+MCP skills/`${CLAUDE_SESSION_ID}`/`user-invocable`+`disable-model-invocation`(`` !`cmd` `` 已由 plan 36 二/三片实现于两条触发路径,已清)。核心生态位(自选+渐进披露+inline/fork+工具限制)已完整。详见 plan 28 完成记录。
- **plan 33(✅ 完成,2026-07-16,提交 a33864a)** 非交互 exec 模式:`--headless`(cc 形模式开关,名不跟 cc `--print`)
  一次性 headless 执行。prompt = 位置参数 +/或 stdin 管道(`assemble_prompt` 纯函数,
  都有则换行拼);两输出契约——text 模式 final_text 一次性进 stdout(进度进 stderr)、
  `--json` 复用 server 通知 wire 形状逐字节(threadId 填会话 id,零新 schema);审批默认
  拒(`DenyApprover` 恒 Deny；Plan 63 后既有 project allow / `--permission-mode accept-edits|bypass`
  可在 approver 前授权，legacy `KLOOP_ALLOW` 启动即拒绝);`--max-rounds` 覆盖 max_rounds 护栏;退出码 Completed=0 其余=1(`main`→`ExitCode`
  保 Drop)。`--mock --headless [--json]` 无 key hermetic 端到端。真 key anthropic 轨闭环验过。
  `--json`/`--max-rounds`/位置参数均 `--headless`-only。挂账:`--permission-prompt-tool`/
  `--input-format stream-json`/budget-goal/`--output-schema`/`--output-last-message`
  (server 模式已覆盖程序化审批;text 输出即最后消息)。详见 plan 33 完成记录。
- **plan 34(备忘,未开工)** MCP 远程传输:streamable HTTP——`[mcp.servers.<name>]`
  加 `url`(与 `command` 互斥)+ `bearer_token_env_var`(明文 token 拒,codex 形)+
  `http_headers`;初始化瞬时重试 + session-expired 重握手一次。cc(http=现行/sse=
  legacy)与 codex(rmcp-client,不做旧 SSE)双家收敛;传输细节以 MCP 官方 spec 为
  准(教训 9)。OAuth/旧版 SSE/ws 挂账。
- **plan 35（✅ 已完成；worktree 最终语义已由 Plan 56 重构并闭合 exact parity）**：task isolation、session enter/exit、effective cwd、ownership/provenance、cleanup 与 server projection 均已落地；最终受管根为 `.kloop/worktrees/<encoded>`（Plan 56 曾换成 cc 字面的 `.claude/worktrees`，2026-08-31 已回退）；task clean 自动删除，session shutdown 无显式 remove intent 时保留；详见 Plan 56 完成记录。
- **plan 36(✅ 三片全完成,2026-07-16;首片 56f3e51、二片 93570b1、三片 2446ee5)** 用户
  自定义 slash 命令(plan 23 挂账领编号):**方案 A 落地**——`.kloop/commands/*.md` 单
  文件作 skills 的**第二发现根**(`SkillSource::Command`),复用全部展开/触发/slash 机
  制,机制近零新增(顺 cc 把 commands 折进 skills 的收敛方向)。命令名=文件名、
  frontmatter 可省、`description` 缺取正文首行;**只 `/name` 可调**(不进模型 catalog /
  `skill` 工具);撞名 skill 优先。**二片 `!cmd`/`@file` 注入**(`core/src/tools/inject.rs`):
  展开时执行内嵌 bash(走**与真 bash 同一权限门**,deny/失败中止)+ `@file` 读现存文件
  附进 prompt(走 `read_path_blocked`,plan 31)。**三片**:注入统一到 `skill` 工具路径
  (模型激活的 skill 也展开,两条触发路径一致;fork 在展开后再 fork)——彻底清 plan 28
  的 `` !`cmd` `` 挂账。真 key anthropic 轨三片均闭环(首片 `/greet`/`/plain`;二片命令
  `!`echo…``+`@file`→模型答对;三片 `livecheck` skill 模型自发激活跑 `!cmd`→答对,
  rollout 证注入)。**开工拍板**(用户"同意"倾向):方案 A、首片纯发现根、commands 不进
  catalog、命名空间挂账;二片两注入一起;三片按"继续后续片"取注入统一(风险复核=模型激
  活跑 bash 与直调 bash 同门,无新面)。**挂账**:命令 `allowed-tools` 预授权自身 `!cmd`、
  子目录命名空间、`@file` 行范围/`~` 展开。详见 plan 36 完成记录 + 上文能力条目 + 教训
  35/36。
- **plan 37(✅ 完成,2026-07-16)** plan mode:权限模式**三档 → 四档**,加 `Mode::Plan`
  **硬强制只读**(管线第 2 层,deny 之后、安全检查**之前**——破坏性命令直接拒而非弹
  `[destructive]`,守"只读承诺"硬门;写类/side-effect bash 一律 `is_error` 引导,turn 续)。
  `mode` 改 `Arc<AtomicU8>` 共享单元 + `pre_plan`,运行时可改(shift+Tab/exit)且 `rebased`
  克隆 Arc 共享→一次改档全场可见。`exit_plan_mode` 工具(depth-0 only、`is_readonly`
  过闸自审批,计划文本进 `ConfirmRequest.preview` 白嫖 plan 21/25 弹层;批准切回进入前
  档位、拒绝留档引导)。入口 **只 `--permission-mode plan`**(用户定:不加 `--plan` 别名)。
  TUI 取 **B**:shift+Tab(`KeyCode::BackTab`)`Mode::cycled()`(manual→accept-edits→plan,
  bypass 不入循环)+ 状态栏 `[<档位>]` 徽标;`Ui::mode_changed`→`AgentEvent::ModeChanged`
  保徽标不失真。系统提示按 `mode()==Plan` 动态注入。真 key 双轨 headless:两轨都只读探索、
  产计划、从不改文件(anthropic 调 exit_plan_mode,openai 明说 can't modify);拒绝→留档见
  plain REPL;硬门(gate 在 approver 前拒写)确定性单测覆盖(模型太守规矩不产被拒写=理想态)。
  兑现 plan 8 "permission modes 全集暂不做"的挂账。挂账:enter_plan_mode 工具、plans 磁盘目录、
  cc auto/分类器模式、bypass 进 shift+Tab 循环、PTY 驱动 TUI 批准闭环活体验收。详见 plan 37 完成记录。
- **plan 38(切片 0 ✅ 完成,2026-07-16;多切片系列进行中)** TUI 对齐 CC 体验:**切片 0 = inline 渲染地基**
  已落地——alternate screen 全屏 → `Viewport::Inline(满屏高)` + `scrolling-regions`,定稿 cell 溢出
  `insert_before` 落原生 scrollback(滚轮/选择/Cmd+F 直达),输入改专用 poll 线程规避 CPR/EventStream
  死锁,弹层仍 viewport 内模态零改;`App.cells`=未提交尾部(`commit_count`/`drain_committed`/`cell_lines`)。
  fmt+clippy+test 全绿(tui 49 测试),真 key 双轨 PTY+pyte 验收过(流式/工具行/审批 y-a-p-n 弹层+y/
  Ctrl+C/resize 不花屏/60 消息 resume 溢出;原生 scrollback 可回滚一条留真终端人工核,pyte 抓不到
  scroll-region scrollback)。推翻 plan 9 教训 9/12「inline 太重」误判(见教训 38、教训 12 修订)。
  **后续切片(未开工)**:1 markdown+代码高亮、2 人类可读工具行+输出预览、3 多行 composer、
  4 斜杠菜单+@补全、5 动画状态行+HUD+按需渲染、6 会话头+配色+diff 升级。详见 plan 38 文件切片路线图。
- **plan 39(✅ 完成,2026-07-24；历史 native protocol 1.0 记录，已由 Plan 92 protocol 2.0 supersede；Plan 63在旧协议内原位替换approval schema,原生协议大工程继续)** 目标:kloop 定义原生 agent 协议替换 codex 引擎(app 专用分支适配)。**切片 0** 把 core 宽 `Ui` 收敛成 `emit(&Event)` 单事件流；**切片 1** 把 server/headless 换成标准 JSON-RPC 2.0 v1、版本握手、五类 item、数字 turn id、统一四档审批和 `app-server` 入口；该处v1 version继续保留，Plan 63因此前无人使用而原位删除`acceptAlways`并加入Once/WorkspaceSession/Project，不做兼容层。**切片 2** 已补 `thread/start` per-thread canonical cwd/model(项目 instructions/skills/permissions/sandbox/hooks/agent types/program limits 全按 thread cwd 构建,不碰进程 cwd),并在 `桌面前端仓库` `kloop` 分支 commit `f660aca1` 完成真实 Tauri worker + `src/kloop/` adapter/UI/capability gates。app 只保留 live text/image/Stop/tool/approval,延期面不发旧 RPC；SSO/LoginDialog/AccessGuard 按明确授权绕过。审查补洞:wire item id 进入 session timeline 前加 turn scope；`system`/`note`/`thread/cleared` 不再吞；subAgent completion 保留 task；采样已有可见 delta 后断流会补 ItemCompleted 且不自动 retry,避免半截 item + 重复回答。**切片 3A engine** 已把 rollout 扩成 messages/runtime/terminals 分层快照并持久化 partial assistant，原生 server 已有 `thread/list|read|resume|fork`、分页、runtime 保真、legacy 显式 cwd 迁移和 running-turn fork 拒绝；kloop fmt/clippy/test、mock 协议与真 key read-back 均过。**切片 4** 已补 `model/list`、安全 allowlist `config/read`、metadata-only `skills/list`、immutable `mcpServerStatus/list`，Desktop `kloop@934e325d` 接通 model picker、原生 slash skill 与只读 MCP connector；写入与 personalization 在 UI/TS/Rust 三层 fail-closed。响应、stderr、mock reader、未知参数、旧 editor 复用五条旁路均有安全回归；真协议/skill/Tauri Eval 和两仓全质量门已过。**后续**:切片 3 还需 Desktop 会话 UI + `rollback|compact/start|name/set|goal/*|archive|search`；切片 5 做 reasoning/diff/plan/review 打磨。详见 plan 39 完成记录。

- **plan 40(✅ 完成,2026-07-24)** 全局 provider 配置：`~/.kloop/config.toml` 采用 Codex 风格 model/profile 子集并以 `wire_api=messages|chat|responses` 路由三 adapter(该取值 2026-09-17 由 `anthropic` 更名为 `messages`,见 plan 40「后续变更」)；provider env 只作覆盖兼容。一个 resolved settings 贯通 TUI/plain/headless/app-server/model-list/config-read。该 plan 当时仍保留 project `.kloop/config.toml` 管 cwd policy；这一层已被 plan 46 整体删除。安全面补 global config 0600/拒 symlink、read_file/grep/glob/bash 敏感读取封堵、canonical/symlink/case alias、子 shell key env scrub、seatbelt credential read deny、HTTP 错误 key 脱敏。真实 网关 已在清 provider env 下通过 headless/TUI，launcher 不再 source env.local。详见 plan 40 完成记录。
- **plan 41(✅ 完成,2026-07-24)** TUI 品牌主色去粉红：`BRAND` 从 ANSI magenta 改为低饱和青蓝 `#6c9aa6`，只影响会话头、working spinner 与 mode 徽标；cyan 用户·状态语义及代码块 magenta keyword 不变。RGB/语义分槽回归测试、README、plan 38 均已同步；fmt/clippy/test/mock 全绿。详见 plan 41 完成记录。
- **plan 42(✅ 完成,2026-07-24)** TUI 品牌色增强醒目度：用户在并排预览中选择右侧后，`BRAND` 从 `#6c9aa6` 提亮为鲜明青蓝 `#4fb3c8`；覆盖范围与其余语义色不变。RGB 测试、README、plan 38 与 HANDOFF 已同步；fmt/clippy/test/mock 全绿。详见 plan 42 完成记录。
- **plan 44(✅ 完成,2026-07-24)** Web 工具契约显式落位 core tools：新增 `core/src/tools/web.rs` 归属工具名、描述和 schema；`kloop-web` 去掉 protocol 依赖，只保留 fetch/search 网络操作；CLI 将两层绑定为原有 `ToolSource`。工具可见条件、权限/并发/deferred 和网络行为不变。详见 plan 44 完成记录。
- **plan 45(✅ 完成,2026-07-24)** 默认取消 sampling round 上限：回源确认 codex 主/子 agent 共用无计数 turn loop，限制深度/线程而非执行轮数；`Config.max_rounds` 改 `Option<usize>`，interactive/plain/TUI/server/headless/task/fork skill 默认不限，保留 headless `--max-rounds` 与显式 `task.max_rounds` guardrail、MaxRounds 终态及原中断/错误语义。主循环跨旧 30 轮、task 跨旧 15 轮自然完成的回归测试已补。详见 plan 45 完成记录。
- **plan 46(✅ 完成,2026-07-24；durable permission 由 Plan 63 supersede)** 唯一全局用户配置：删除 cwd `.kloop/config.toml` 自动配置层，provider/model/MCP/web/hooks/sandbox/agents/codemode 与 global permission deny/ask 全部从一次解析的 `~/.kloop/config.toml` 进程快照构建；thread cwd 只留 workspace anchor。Plan 46 当时的 global AllowAlways 已由 Plan 63 删除，legacy `[permissions].allow`/`KLOOP_ALLOW` 现在启动即拒绝，ProjectStore 接管 durable allow。OAuth store 仍在 `~/.kloop/mcp-oauth.json`；config/OAuth/projects private state 整体纳入 sandbox deny-read/deny-write。private I/O 已从 Plan 46 的 Unix config/OAuth 实现扩展为 Unix descriptor-relative和 Windows HANDLE-relative共用 primitive。详见 plan 46 supersession 与 plan 63。
- **plan 47(✅ 完成,2026-07-27)** grep 空过滤器兼容：`GrepArgs::parse` 将精确零长度的 `glob` / `type` 规范化为未提供，避免空 type 报错并让空 glob 正常搜索；纯空白字符串不裁剪。解析层与行为层回归测试、README 已同步，context/-o、glob 拆分、长行策略及独立 glob 工具不变。详见 plan 47 完成记录。
- **plan 48(✅ 完成,2026-07-27)** Claude Code 2.1.220 工具 parity 基线：目标二进制按 version/size/SHA-256 精确钉死；`refs/claude-code-2.1.220/` 已提交 hermetic collector、本地 provider/Web/MCP/PTY stubs、6 profiles 下 38 组 raw/normalized fixtures、46 条 static evidence、43 行 machine-readable matrix、deterministic generator 与 fail-closed verifier。六个 anchor(Glob/ToolSearch/ExitPlanMode/WebFetch/Agent/Bash)已纵向探测；WebFetch loopback 仅得到 domain-safety ordering 负证据，不冒充 executor 成功。矩阵为 47 compatible / 43 intentional-diff / 20 missing / 215 unknown / 19 n/a / 0 same；kloop-only 三工具单列。**以上数字只是在 Plan 48 提交时的历史快照；Plan 49–59 现已完成，Plan 59 的最终结论仍仅限 exact binary 和已执行 profile 下的受限行为兼容，不外推为全工具或 drop-in replacement。**详见 plan 48/59 完成记录与 `refs/README.md`。
- **plan 49(✅ 完成,2026-07-29)** 文件/搜索工具 exact parity：session-only bounded file observations、成功完整 Read 才授权 existing mutation、fresh sub-agent/resume/worktree state；Write/Edit keyed path lock + stale final check + same-directory sync/atomic rename/parent sync，拒 symlink/非普通文件，失败清 authority；Read 7k UTF-8 安全文本/明确 PDF 与 binary 边界；Grep 补 context/-o/数字分页/单文件格式，Glob 精确 100 + 字符预算，搜索安全策略不降级。补强证据后 CC corpus 73 captures、static evidence 95、matrix 55 行/440 单元 = 70 compatible、83 intentional-diff、20 missing、237 unknown、22 n/a、8 same；3 个 generated pair contract 覆盖全部 same，固定 Rust report test 运行真实 dispatcher，由 full/corpus-only verifier 比较规范化调用输入、生命周期、result、偏序与 workspace，跨 profile cell 另由 exact-bundle bridge fail closed。Pre/Post hook barrier 证明 Read/Glob/Grep 并发，dependent Edit/Edit/Write/Write pair 证明 mutation 串行；Glob/Grep lifecycle 升 same。No/Esc 自然 continuation 证明先 omitted sampling、后 error-result settlement 再 final，订正旧强杀观察。corpus-only 门已进 macOS/Linux CI。详见 plan 49 完成记录。
- **plan 50(✅ 完成,2026-07-30)** 前台 Bash exact parity：新增 schema/output/timeout-tree/cancel-tree determinism pairs 与 input-dependent concurrency singleton，精确 bundle anchors 走完 schema→parser→spawn/permission/sandbox→timeout/cancel→result/output→concurrency。kloop 保留原生参数/文案与严格安全策略，新增双 pipe 有界 drain（每 fd 150k bytes、模型合并文本 30k chars）、独立 process group、timeout/cancel 同步 SIGKILL + direct-child reap + residual-group 确认，dispatch 等清理后才返 interrupted。CC stubborn timeout 会转后台、SIGINT cancel 会 abort，fixture 均观察到结果后 TERM-ignoring descendants 存活，因此不追求字面一致。该提交时 corpus 82 captures/109 evidence/56 rows/448 cells = 70 compatible、90 intentional-diff、20 missing、236 unknown、22 n/a、10 same；4 个 executable contracts 覆盖全部 same，新 `bash-batching` 证明 read-only 并发与 opaque 串行。后台 lifecycle 已由 Plan 51 完成；自动后台化/stall/逐事件 Monitor 保留为产品边界。详见 plan 50 完成记录。
- **plan 51(✅ 完成,2026-07-30)** 后台任务与 Monitor exact parity：corpus 扩至 83 captures/116 static evidence；`bash-background` + 新 `bash-background-failure` 固定 start→terminal update→notification→`origin:task-notification`。bundle 证明 Monitor 是 `tengu_amber_sentinel` 默认关闭、要求 Bash available 的 model-visible tool，command/WebSocket 二选一、逐 line/frame live notification、支持 persistent/TaskStop/session cleanup；true profile 无法由 harness 权威开启，matrix 八格保守为 unknown，kloop 不新增伪 Monitor。kloop 为 shell/agent/program 增加无 turn owner 的统一 `BackgroundTaskUpdated`，shell terminal pointer 进入 step-boundary inbox，TUI idle autowake、plain/server 下一 turn 交付；两套 registry 保持分离但各自原子裁决一次终态，shutdown 先 cooperative cancel、deadline 后 abort/SIGKILL，再完成后台 registry teardown；session active worktree 无 remove intent 时保留。自动后台化、stall、逐事件 Monitor 明确保留。详见 plan 51 完成记录。

> **Plan 92（2026-08-19 首批实现记录；当前本机验收已于 2026-10-21 收口）**：下述是当时的实现基线，fallback、协议版本及重开 route 规则已有后续计划替换，当前状态见本文件顶部与 plan 92 末节。provider runtime 已从单个 `Config.provider/model/fallback_model` 替换为 immutable `ProviderCatalog`、session-owned route revision/remembered models、operation-owned `FrozenProviderRoute` 与 attempt-owned `FrozenProviderAttempt`。新 canonical provider schema 强制 default/model allowlist/fallback membership；环境变量只能选择 catalog 内 initial route；未选 profile 的 credential 缺失以 bounded availability 保留，按需 lazy instantiate。
>
> rollout/history 已写 initial 与 explicit-switch typed route receipt，并将 provider assistant provenance 绑定 producing revision、origin rollout boundary、endpoint fingerprint、API family、exact model、attempt kind。restore/inspect/recovery/fork/rewind/compaction 对缺失、重复、倒退、future、unknown source、越界 origin、late old revision 与 API block shape fail closed；旧 model-only rollout 不迁移。History owner 的唯一 `provider_request_view` 验证 source interval，只有 durable explicit primary switch 才能过滤完整 reasoning unit；fallback/retry 不借用授权，A→B→A exact replay 保留。当前已补递归 reasoning final guard、Chat request-view boundary、strict envelope parent/sequence 与 child inherited-model admission。
>
> CLI/plain/TUI/native server 共用 `/provider`/picker、provider catalog/read、CAS switch、changed event、route-aware snapshots；native protocol 原位升为 2.0，删除 model/list 与 model-only route projection。public route 统一带 bounded continuity，server switch error 带稳定 `data.kind`，usage ledger 记录 logical provider/API/route revision/purpose/actual model/attempt kind，并按 provider/model 分组。focused protocol/provider/core/server/CLI/TUI/codemode tests、fmt/check、server/TUI integration 与 mock smoke 已通过。2026-08-19 真实复测先经历 Anthropic evaluator 的模型行为偏离、Responses 503 circuit-open 与 Chat 502 transient；再次复测时 Anthropic `claude-sonnet-4-6` primitive 完整合约 64.97 秒通过，Responses `gpt-5.5` primitive 完整合约 116.68 秒通过，Chat `gpt-5.5` primitive 完整合约 74.95 秒、local Agent mailbox 56.93 秒通过。新增 credential 只驻内存的 ignored native-server evaluator，同一 session Anthropic→Chat→Responses→Anthropic 四轮真实 sampling 11.21 秒通过，锁定 route revision `1→2→3→4`、durable timeline、assistant provenance、四条 usage record、Chat history 无 reasoning、response/event/read 一致性和 public secret-negative；实际 continuity 为 `preserved→preserved→preserved`。三 rail 独立合约与真实热切换闭环均已完成，完整并发/child/compaction/fallback/plain/headless 矩阵、Linux/Windows/Desktop/物理终端仍未逐项执行，Plan 91 provider-route cell 继续 partial。三 rail 验收另暴露 rollout validator 将所有带 provenance 的 Chat 文本误判为 reasoning shape 错误；现已仅在消息实际含 reasoning 时应用 API-family shape gate，并增加 Chat text provenance read 回归。凭据、endpoint、raw response 与完整 transcript 未打印、落盘到测试配置或提交。
>
> **Plan 93 已完成（2026-08-18）**：真实 Responses evaluator 稳定性修复。`run_agent`/`run_program` display description schema 现在支持 `null` omission 并要求非空白 pattern；runtime 继续拒绝空白和非法 metadata。Program resume hint 增加稳定 `Durable Run ID`，resume 仍由调用方显式发起，不做内部 source 自动重放。真实 evaluator 的 Program case 拆成两个 client turn，保留两个外层 tool pair、同一 run ID、byte-identical source、一次 child journal spawn和全部后台终态断言；watchdog 对 Responses 默认900秒、可配置，timeout与子进程退出可区分且失败会清理 child。
>
> focused core/provider tests、fmt、Clippy、workspace tests全绿。Anthropic Sonnet 4.6 新 evaluator 114.97s通过；OpenAI Responses gpt-5.5 连续三次通过（88.26s/109.54s/125.91s），每次 foreground Agent 1、Program 2、Program child 1、background Agent/Program各1、Workflow 1、后台 terminal 3、automatic delivery 3。Chat 本轮上游502→503未通过；未打印或提交 credentials、Authorization、private endpoint、raw response或完整 transcript。


**Plan 79（2026-08-12，Rust 1.96.1 / Edition 2024）**：workspace 已迁移到 edition 2024、MSRV 1.96，并以 `rust/rust-toolchain.toml` pin 1.96.1；实际 workspace 是 10 个 package，根 manifest 不是 package。Rust 2024 compatibility Clippy 必须以 compiler diagnostics 为准：host 真实命中 `tail-expr-drop-order`、mcp 测试全局 env mutation 与 Windows-only `file_from_handle` inner unsafe；RPIT、match、`gen`、unsafe attributes/extern 等静态候选未命中，不预防性重写。环境读取测试应注入 closure，避免 Rust 2024 unsafe `set_var/remove_var` 与全局并发竞态；HANDLE ownership transfer 保留窄 `unsafe fn` 契约。tail drop 修复要按 stream/body、future、process、lease、guard、writer、validator 的真实生命周期逐点决定；named local 只是明确 drop 点，不自动复刻所有 2021 相对顺序。host 可验证不等于 Windows native，Darwin cross-target 缺 Windows std/MSVC C toolchain 时必须如实记为未完成；Windows CI/workstation focused tests 才是原生句柄/进程生命周期证据。CI stable 命令显式 `+stable`，MSRV 命令显式 `+1.96.1`，Cargo.lock 保持不变。**(后记,2026-09-29:pin 升到 1.98.1、`rust-version` 升到 1.98,理由与验证见教训 202。)**
85. 来自 Plan 103(TUI 提交时黑屏闪烁)。**终端 UI 的"闪"不是玄学,它精确等于「屏幕处于中间态的那段时间」;要修就得按 write/flush 边界诊断,而最贵的一种是把同步阻塞调用夹在"已清屏、未重画"之间。**链条:ratatui `insert_before`(scrolling-regions 关)末尾 `Terminal::clear()` 清满屏视口,而 ratatui-crossterm 的 `clear_region`/`set_cursor_position`/`show_cursor` 全用 `execute!`(= queue + **flush**),于是"清屏"独占一次 write 立刻可见,"重画"要等下一次 draw;kloop 又多调了一次 `terminal.clear()`,而 `Terminal::clear()` 的第一步是 `get_cursor_position()` → crossterm `ESC[6n` 同步等应答,要抢内部 event reader 锁,而输入线程正握着它做 `poll(200ms)`(plan 38 切片 0 刻意选的形态)——**一次纯粹多余的调用,把黑屏从"一帧"放大成 205–335 ms**。四条可复用判据:**(a) 先量再修:给 PTY 脚手架加"每个 read chunk 后判一次整屏是否全空 + 给关键转义打时间戳"的探针,拿到"空屏 541 ms / 空屏起点与 CPR 差 8 µs"这种读数,根因就不用猜**;时间戳对齐比读源码更早锁定元凶,修完再跑同一探针即是验收(0 次 / 0 ms)。**(b) 库在哪里替你 flush,你的帧边界就在哪里裂开**——用 `execute!` 而非 `queue!` 的每个后端方法都是一道裂缝;对策是在自己控制的收口(这里 `FrameWriter` + `PinnedBackend::commit_frame`)把中途 flush 全吞掉,一帧一次 write,再用同步输出(DEC 2026)让支持的终端连"画到一半"都不呈现。**(c) 阻塞式终端查询(CPR/DA/OSC 应答)要当作稀缺资源管:每次都可能等一个输入线程 poll 周期,所以只在真正需要真值的地方发(视口初始化、resize 锚点),在"值只用来把光标放回去、而下一步本来就要重设光标"的地方用自己记的值。**判断依据是"这个答案的消费者是谁",不是"查一下便宜"。**(d) 冗余调用在无副作用时看着人畜无害,但它常常顺带触发同步等待**——删 kloop 那次多余的 clear 本身就砍掉一半黑屏,而它当初被写下来的理由("reset diff buffer")上游已经做过了:**包一层上游原语时,要逐条核对它末尾已经替你做了什么,别照着注释里的意图重做一遍**。与教训 82/83 同源(都出自 dogfood + 读 ratatui-core 0.1.2 源码坐实同一条 `insert_before` 路径):82 是那条路径的固定开销、83 是它丢掉的正确性动作、85 是它的 flush 边界。

86. 来自 Plan 104(交互界面从居中浮窗改内联选择器)。**「浮窗 vs 内联」不是审美问题:一个 `Clear` 掉底下内容的居中浮窗,恰好在用户最需要上下文的那一刻把上下文拿走;而一旦改成内联,面板就从 overlay 变成布局的一部分,必须进同一份高度预算,否则 scrollback 提交会把它算丢。**四条可复用判据:**(a) 「要用户决定」的界面,信息优先级必须显式排序,并在最小终端上实测。**第一版把「被批准的命令」和 diff 一起放进可滚 `body`,40×16 的终端上预算按 hint → 选项 → header → prompt 分配完,`body` 拿到 0 行——屏幕上只剩「Do you want to proceed? / 1. Yes」,即**让用户批准一个看不见的东西**。改成 `subject`(命令/路径 + 警示,pinned)与 `body`(diff/plan,可滚)两层后才对。判据:每给一个块加上"可裁剪"属性,就问一次「裁到 0 行时这个界面还成立吗」;不成立就说明它根本不属于可裁剪那一层。同理,12 项的 picker 在 9 行预算里把 header/prompt 全吃掉、只剩一排没有标题的答案——**列表也要先给标题和主体各扣一行再分配**。**(b) 渲染模型和键盘映射必须来自同一个列表。**`confirm_choices(req)` 一处生成,既喂渲染(label/detail)又喂按键(decision/快捷字母),否则"第 3 项是什么"在两处各算一次,`approval_scopes` 一变就错位;而它从 `approval_scopes` 派生,顺带保证前端渲染不出 core 会拒绝的答案(旧代码是渲染完再在按键处补一次 `advertised` 校验)。**(c) overlay 改 inline,先找「谁在算高度」。**kloop 的 `live_chrome_layout.reserved_rows()` 是 `draw` 与 scrollback 提交共用的唯一预算源(plan 99/100/103 已经在这条线上踩过三次);面板只要不进这份预算,提交时就会被当成 transcript 的一部分冻进 scrollback。判据:**凡是"画在 viewport 里但不属于 transcript"的常驻行,一律进同一个 `reserved_rows`,不许各算各的。** 顺带一条:面板自带 hint 行之后,footer 里那份措辞不一致的重复提示(`↑↓ scroll` vs `↑↓ choose`)就该删掉——同一件事在两处说,迟早说成两个样。**(d) 给多行前端加结构,不要让前端去解析扁平字符串。**`describe()` 产出的 `[sub-agent][hazard][no sandbox] bash: cmd` 是 core 自己拼的、格式稳定,TUI 完全"可以"反解——但那是把 core 的内部格式变成跨 crate 契约。正解是同一份输入再产一份结构化的 `title`/`detail`/`notice`,与扁平 `description` 并存(server wire、`--plain` 继续用后者),两者同源所以不会互相说谎;`ConfirmRequest` 加 `#[derive(Default)]`,十几处测试构造点补 `..Default::default()` 即可,新增可选字段的成本远低于一个字符串解析器。

87. 来自 TUI 任务面板在 turn 结束后不退场(2026-08-28,dogfood 现场修,不属任何 plan)。**「数据还在」和「这块常驻 UI 还该占着屏幕」是两个问题;把后者的答案绑死在前者身上,就会出现「事情办完了,清单还赖在输入框上方」。**plan 74 当初为了避开 CC 那套「全完成后 5 秒删任务文件」的 check→reset 竞态,把「清图」整个推给了下一次无依赖 `task_create` 的 rollover——数据语义确实干净,但用户看到的是:一次 turn 全部 ✔ 完之后,面板一直贴在 composer 上方,要等他开始下一件事才消失。正解是把退场做在**显示层**:`TurnEnded` 时若图非空且全部 completed 就置 `task_panel_retired`,`App::live_task_graph()` 返回 `None`;snapshot、revision fence、registry 记录、`show_task_graph` 偏好一律不动,下一个被接受的 snapshot 自动复位。两条可复用判据:**(a) 因为参考实现的机制有竞态而不抄它时,要把「它解决的那个产品需求」单独拎出来重新解一遍,别连需求一起丢掉。**CC 的墙钟删表确实有竞态,但「办完了就别占着屏」是真需求;换一层实现(显示层退场 vs 数据层删除)既拿到行为又天然无竞态——退场的触发点是 turn 边界,本来就是串行的,而删数据要和随时可能发生的 create 抢同一把锁。**(b) 同一个「要不要显示」的问题一旦在三处各问一遍(面板 gate、Ctrl+T gate、footer hint 都写着 `task_graph.is_some_and(|s| !s.tasks.is_empty())`),就该先收口成一个 helper 再加条件**——否则新加的退场条件漏改任何一处,都会得到「面板没了但 ctrl+t 提示还在/按了没反应」这种自相矛盾的界面。收成 `live_task_graph()` 之后,「没有面板可切换」和「没有提示可显示」是同一个判断。

88. 来自 Plan 105(会话从 cwd 相对路径迁到全局按项目分区)。**(a) 存储位置决定了状态能不能被枚举**:把"每个项目一份"的状态按 cwd 相对路径存,等于放弃了全局视图——而且往往**事后也补救不了**,因为文件内部通常不记自己属于哪个项目(kloop 的 CLI rollout 首行是 provider route,不含 cwd;只有原生协议才写 `runtime.cwd`),于是一条转录只能被"写它的那个目录"找到,连扫盘归拢都做不了。判据:任何 per-project 状态,要么**存全局、按项目分区**,要么**在文件内部自带项目归属**;两样都没有,"给我看全部"这个需求就是无解的,不是查询写得不够好。选分区键时,git common dir 派生的 id 比路径 slug 强一档——它让主仓与 linked worktree 自动归一,而 slug 会把它们劈开。**(b) 复用别人已经在用的目录,就继承了别人的创建约束**:`~/.kloop/projects/v1/<pid>/` 原本只由 permission store 用 `PrivateDir` 建,而 `PrivateDir::open` 会对 `mode & 0o077` fail-closed;新消费者若用默认 `create_dir_all`(0755)先把这个桶建出来,**受害的是另一个毫不相干的子系统**(项目审批直接 bail),而且症状离原因很远。判据:往一棵已有的状态树里加新用途前,先查这棵树现有的读者对目录/文件本身有什么断言(权限、符号链接、原子性),按最严的那个建;并给这条约束留一个专门的测试,别指望下一个人读得出来。
89. 来自 Plan 106 片 1(网关 的 `keepalive` 心跳打死每一轮 xhigh)。**fail-closed 白名单的完整性,取决于你取样时对端有多忙。**Plan 95 给 Responses 开窄口放行 `codex.*` 时,真实流里没见过 `keepalive`——不是对端不发,而是当时跑的 effort 低、思考短,心跳压根没被填进来。实测同端点同模型:`effort=low` 首字 2.8 s、`keepalive` 0 个;`xhigh` 首字 69~238 s、`keepalive` 2~14 个。于是这条 bug 的形状是**只在高 effort 下必现**:`keepalive` 落进 `responses.rs` 的 `_ => Err(protocol(...))`,而 Protocol 错误 `retryable=false`,整轮报废。四条可复用判据:**(a) 给 SSE/协议加白名单,必须在「对端最忙」的档位上取样**(最高 effort、最长思考、最大输入)——心跳与保活类事件天然只在长间隔里出现,低负载采样必然采不到它,采到的是一个稀疏且失真的事件族。**(b) 「因为遇到未登记的 X 而 fail-closed」的错误,必须把 X 印出来(有界)。**原消息只有 `returned an unknown semantic event`,定位 `keepalive` 花掉一次真实抓包(xhigh 单次 4 分钟);fail-closed 的价值在于**暴露**未知,不印出名字就只剩下阻断。这次复用了现成的 `bounded_reason`(80 字符 + `…`),不给对端字节留无界回显的口子。**(c) 「我方发了一个可疑参数」和「对端真的按它执行了」是两件事,经代理时尤其如此。**我先怀疑的是 kloop 发的 `max_output_tokens: 8192`(codex 的 `ResponsesApiRequest` 根本没这个字段)在 xhigh 下触发 `agent.rs` 的截断续跑——把 kloop 的真实请求体原样重放一次,回的是 `status: completed` + `output_tokens: 12489`(> 8192)、`incomplete_details: null`,**网关 直接忽略该字段**,整条假设作废。判据:证伪一个 wire 假设,重放真实请求体看回包,比对读两边源码快得多也可靠得多。**(d) 跨工具做性能对比,先从双方的持久记录里读出实际生效的参数,别接受口头描述的配置。**用户报「codex 用同样的 gpt-5.6-sol xhigh 快一倍」,扫本机 codex 全部 110 个 rollout 的 `reasoning_effort` 得到 118 次 `medium`、0 次 `xhigh`——对照组根本不是同一档位,慢的主因是 effort 差而非实现差。effort/model 这类值会被 UI、profile、collaboration mode 层层覆盖,只有 rollout 里那个才是真的。
90. 来自 Plan 106 片 3(网关 的 reasoning summary part 只关最后一个)。**当对端的事件形状与你的状态机不兼容时,先分清哪条检查是「真正的保证」、哪条只是「更早的冗余复核」——放宽后者不动前者,严格性一分都没丢。**kloop 的 Responses 解析器假设 reasoning part 严格嵌套(`added(i) → delta(i) → text.done(i) → part.done(i)` 之后才允许 `added(i+1)`),网关 的真实形状却是**每个 part 都 added+delta,只有最后一个有 `.done`**(两次独立抓包、24 个 reasoning item 无一例外),于是每轮 xhigh 都撞 `reasoning parts overlapped`。判据链:**(a) 找到那条真正验证内容的检查。**这里是 `item.done` 上的 `verify_reasoning_parts`——它拿最终 `summary` 数组与流式累积的每个 part 逐字比对,per-part 的 `.done` 只是同一件事的提前版本。放宽 `field_done`/`part_closed`、保留索引稠密 + 数量一致 + 文本逐字相等,契约强度不变,只是发现点从"part 关闭时"推迟到"item 结束时"。**必须为此写一条负向测试**(`unclosed_reasoning_part_still_fails_when_final_text_diverges`:永不收口的 part 最终文本对不上仍 fail closed)——没有它,"我只放宽了冗余那层"就只是一句自我声明。**(b) 同一个生命周期问题在几处强制,就得几处一起放宽。**这条检查同时长在 `reasoning_summary_part.added` 和 `add_content_part` 的 Reasoning 分支上,只改前者会让后者在对端某天发 reasoning content part 时再炸一次——与 Plan 95「两处拒绝点一致处理」同一条纪律。**(c) 但窄口仍要守:Message 分支保持严格。**没有观测到消息内容 part 重叠,就不顺手把它一起放宽——放宽的依据是实测形状,不是"看起来对称"。**(d) fail-closed 的解析器会一层层挡:修好一道墙,下一道立刻现形。**keepalive 放行后真 key 回归立刻撞上这条,说明**验收必须真的把请求跑到底**,单元测试和"错误消失了"都不够——每修一道就重跑一次真实轮,直到整轮走通。
91. 来自 Plan 106 片 6/7(网关会话头 + 收紧会话 id 字符集)。**一个 API 自己不需要某个参数,不等于你的客户端不该发它——因为真实部署里你和它之间还隔着一层。**Anthropic 的 Messages API 没有 `prompt_cache_key`,而且**有充分理由没有**:它的缓存是前缀字节键 + workspace 作用域,亲和是平台的事。我据此判定「Anthropic 轨无事可做」并写进片 2 的提交信息,是用户点破的:**字段确实没有,但网关要的是 header,而 kloop 那条轨只发 `x-api-key` + `anthropic-version`,一个会话身份都没有。**四条可复用判据:**(a) 判断该不该发某个标识,问的不是「上游需不需要」而是「这条链上有谁需要」**——中间层的需求和终点的需求是两回事,而中间层通常没有文档可查,只能从参考实现和它的网关协议里读。这次的权威来源是 Claude Code 的 gateway 协议(`code.claude.com/docs/zh-CN/llm-gateway-protocol`),它把 `x-claude-code-session-id` 定义为「聚合来自一个会话的所有请求,**而无需解析请求体**」并归类为「gateway 可使用」(用途含路由)而非「转发不变」——**header 优于 body 字段的理由就在这句话里:网关不必缓冲和解析流式请求体就能路由。****(b) 抄名字是有代价的,代价要说出来让用户拍板。**照抄 `x-claude-code-*` 换来现成网关认得,代价是流量在网关侧被归属成 Claude Code(成本报表、限流、审计)。这是用户的账不是我的,所以列出三条路(照抄/自起 `x-kloop-*`/两个都发)让他选,而不是替他选。**(c) 「护栏的理由」和「护栏本身」要分别验证。**我给 header 加非 ASCII 过滤时写的理由是「reqwest 会拒,整个请求会失败」——**错的**:`HeaderValue::from_str` 把非 ASCII 当 obs-text **放行**,是测试当场戳穿的(断言拿到 `ToStrError`,说明头真发出去了)。真实理由是 obs-text 已废弃、代理处理不一致,而这个头唯一的意义就是给代理读。判据:**护栏写完要问「如果我的理由是错的,这条护栏还成立吗」,并让测试去回答,别让注释替代验证。****(d) 当下游不得不重新推导一个上游从未承诺的性质时,那个不变量放错地方了。**片 6 那道 ASCII 过滤存在,正因为「会话 id 是安全 ASCII token」当时是**偶然事实**——`checked_session_path` 只回答路径穿越,ASCII 与它正交所以没人挡。收紧到 `[A-Za-z0-9._-]` 且不以 `.` 开头之后它成为显式不变量,文件名/header/日志/wire 可直接依赖,成本为零(kloop 铸的每个 id 都在集合内)。**顺带一条自我纠偏教训:调查中我从一个真实观测编出了一条假的因果链。**在 macOS 上实测 NFC/NFD 同名文件确实互相碰撞(`create_new` 报 `FileExistsError`),我据此断言 `thread/start` 的 claim 会撞车、`thread/resume` 会恢复没点名的会话——**两条都跑不出来**:thread id 是 `new_session_id` 服务端生成的 ASCII 时间戳,而纯 ASCII 字符串没有非 ASCII 的规范等价形式。判据:**观测为真不代表链条为真;声称「客户端能触发 X」之前,先查这个值是谁铸的。**收紧仍然做了(理由换成 (d)),但把说过头的那版和纠正一起留在 plan 里,比抹掉有用。
92. 来自 Plan 106 片 8(Chat 轨补 `prompt_cache_key`)。**「字段缺席」有两种含义——平台不上报,和这次没发生——分辨它们靠的是「我的探针有没有能力让那个现象发生」。**我发了一个 47 token、只发一次的 chat 探针,回包里没有 `prompt_tokens_details`,就断言「这条轨不上报缓存、效果不可测、`/cost` 恒显示 cache-read 0」,并把这个结论写进了代码注释、README、plan 和测试注释四处。用户一句「应该会在 `cost_breakdown` 体现出来」推翻了它:换 3,076 token 的稳定前缀连发三次,第三次就出现 `cached_tokens: 2816`,`prompt_text_cost` 从 0.0012304 掉到 0.000104(约 12 倍),外加平台自有的 `prompt_cached_cost` 一行。**一个 47 token、单次的请求根本不可能形成缓存命中,所以那次「缺席」什么也没证明。**三条可复用判据:**(a) 这是教训 84c(探针必须带「不发这个字段」的对照行)的补集——对照行防的是假阳性(把环境故障读成拒绝),这一条防的是假阴性:探针还必须**有能力产出阳性结果**。测缓存就得让前缀过得了最小可缓存长度、并且真的重复发送;测重试就得真触发失败。**问自己「如果这个功能完全正常,我这个探针会看到什么」,答案若是「也看不到」,那这次观测不能用。****(b) 平台自有字段是二级观测点,不该被忽略但也不该被解析。**`cost_breakdown.prompt_cached_cost` 是该网关平台的扩展而非 OpenAI 标准:它是最先露出真相的那个信号(命中时成本断崖),所以诊断时要看;但 `Usage` 是 provider 无关类型,把平台扩展解析进去会让类型跟着某一家的方言走,所以只记进 plan 当排查手册。**(c) 缺席语义要在解析器里写明白。**`prompt_tokens_details` 只在命中时出现,缺席意味着「没命中」而非「不上报」——`openai.rs` 把缺失读作 0 而不是 fail-closed,这个选择原本没有理由记录,现在有了实测依据;凡是「可选字段」的解析分支,都该在注释里说明缺席代表什么,否则下一个人只能猜,而猜错的方向(fail closed)会把正常响应判成协议错误。

93. 来自 Plan 106 片 9 + 慢因复盘(`read_offloaded` 自噬 + 「慢一倍」的真正来源)。**(a) 逃生口必须在它唯一被使用的尺寸上有效,而这条要单独验证。**kloop 的 offload 机制是:tool result 超 8000 字符就落盘、history 留 head/tail 预览 + `read_offloaded` 指针。但 `History::record` 对**所有** text tool result 一视同仁,包括 `read_offloaded` 自己的返回——于是取回的全文在进 history 的路上又被 offload,模型拿回**逐字节相同**的预览、只换了个新 id,烧掉一个往返还被引着再试。而内容小于阈值时 `read_offloaded` 根本不会被调用,**它唯一会被调用的场景恰好就是它失效的场景**。判据:凡是「A 太大所以给你 B,拿 B 来换 A」的机制,都要问一句「换回来的 A 会不会又触发一次 A 太大」;这类自噬在小样本测试里永远看不见(旧测试用的是 12 字符的 `full payload`),只有真实负载才暴露。修法是开窗 + 续行偏移,并让两个常量(`OFFLOAD_CAP_CHARS` / `OFFLOAD_WINDOW_CHARS`)在文档注释里互相点名,测试直接断言「返回长度 < CAP」把不变量编码进去。顺带:窗口参数取名 `char_offset` 而非 `offset`,因为 `read_file` 的 `offset` 是**行号**——同名不同单位是给模型埋雷;续行提示把下一个数字直接印出来,让模型抄而不是算。**(b) 「A 比 B 慢」在 agent 上先要拆成「模型时间 vs 本地时间 vs 往返次数」,再谈实现优劣。**用户报 kloop 比 codex 源头慢一倍,同 commit 同 effort 实测:medium 下 kloop 353s/16 请求、codex 418s/20 请求(**kloop 更快**);xhigh 下 kloop 3312s/45 请求、codex 317s/13 请求,但 kloop 那轮 **0 个协议错误、provider 只占 1018s(31%)**,其余 2294s 全在本地——它检出 git worktree 跑了 63 次 cargo 编译和测试。把墙钟拆开之前,任何关于"引擎慢"的结论都是空的。**(c) 跨工具对比,必须核对双方实际加载了哪份项目指南。**仓库根有 `CLAUDE.md`、全仓没有 `AGENTS.md`:kloop 的 `context.rs` 把 `CLAUDE.md` 当兼容回退加载,于是「完成标准:cargo fmt + clippy + test 全绿」进了第一个请求;codex 只找 `AGENTS.md`(实测执行 `rg --files -g 'AGENTS.md' ..`,零命中),整轮没有任何项目指南。**10 倍差距的全部来源是这份不对称,不是引擎。**顺带暴露一条真实的产品问题:仓库的完成标准没有区分任务类型,于是「审查」这类只读任务也被套上了「跑全量测试」。**(d) 本次有三条假设被实验证伪,记下来免得后人重走**:不是请求头(codex 带 `session-id`/`thread-id`/`originator` 等五个头,kloop 只有 auth;交错各发 8 次,两组命中率**逐次完全相同**);不是回放推理条目,也不是 `reasoning.context: "all_turns"`(剥掉 reasoning 条目、补上该字段,命中率纹丝不动);缓存本身也没问题(kloop 的 `input` 严格追加、共享部分逐字节相同,同 body 连发命中 97%)。**其中最值得记的是第一次「头无影响」的结论是靠不住的**:那次每组只发 4 次,两组恰好落在同一台后端上,**功率不足的实验给出的「无差异」和真正的无差异长得一模一样**——所以否定结论必须报样本量,并在噪声已知抖动(这里 0%/72%/97% 三档乱跳)时把重复次数提到能分辨的量级。

94. 来自 Plan 107(指令文件只认 AGENTS.md)。**一个仓库允许两个真值源,迟早会有两个 agent 按不同规则干活,而且没人会发现——因为「读到了别的规则」和「没读到规则」在外部看起来都只是「这个 agent 表现不一样」。**Plan 106 查「审查慢 8 倍」时,真正的分岔是 kloop 读了 `CLAUDE.md`、codex 只找 `AGENTS.md` 因而零命中,同一棵树上两套规则跑了很久都没人察觉。修法不是把两个名字都读得更周到,而是**让名字只有一个**;需要以别的文件名示人的读者(cc),由用户仓库里一行 `@./AGENTS.md` 从同一份文件取内容,加载器不必认第二个名字。两条可复用判据:**(a) 兼容层要有真实的存量用户才值得写。**我的第一版加了 `RETIRED_FILES` + `warn_retired`,在只有 `CLAUDE.md` 的目录上打迁移提示,理由是「删掉回退名的失效形状是静默的」——这个理由本身没错,但**它保护的是一个不存在的人群**:kloop 没有装机量,唯一会踩到的仓库就是本仓库,而它当场就迁移了。用户一句「不用考虑兼容性,我要干净的代码」是对的,那层代码连同三条测试一起删掉。判据:写兼容层之前先问「谁会踩到,他们现在在哪里」,答不上具体的人就别写;**为假想用户写的防护代码,成本是真的,收益是假的**。**(b) 删掉一个概念,要连它的测试一起删,否则测试会变成化石。**回退概念消失后,`claude_md_*` 那几条和 `only_agents_local_is_read_when_both_local_names_exist` 测的都是不可达路径——常量只剩一个名字,"读别的名字"根本不是一条分支。留着它们不会失败,只会让下一个人以为那里还有逻辑。顺带一条方法记录:验证"文件到底有没有被读",免费手段是**往目标文件里塞一个不存在的 `@` 导入,看启动是否报缺失**,比读代码推断可靠且正反可测;注意 `--mock` 走 `context::mock()` **完全不读指令文件**,拿它做这个探针是无效探针(教训 92 同型)。

95. 来自 Plan 106 片 10/11(子 agent 撞轮次上限丢光工作 + 流中断打死整轮)。**给一个受限执行体设上限时,上限只该约束「还能花多少」,绝不能顺手作废「已经花掉的钱买到的东西」。**kloop 的 `run_agent` 允许模型自己填 `max_rounds`,`agent.rs` 撞到上限时提前返回 `final_text: String::new()`——而下游 `subagent.rs` 明明写着 `format!("[sub-agent stopped at its round limit]\n{}", outcome.final_text)`,**管道是通的,源头被写死成空串**。真实后果:一次 一次 Go 代码审查里两个子 agent 各用满 12 和 10 轮,22 个请求、35 万 input token 的工作全丢,父 agent 只能自己重做,整轮 70 个请求对 codex 的 36 个——用户体感的"慢一倍"精确对应往返数翻倍。四条可复用判据:**(a) 凡是「到点就停」的机制,都要问一句「停的时候,已经做出来的东西去哪了」。**空返回是最坏的答案,因为调用方无法区分"没做出东西"和"做出来了但被扔了",只能重做。**(b) 别让模型设它没有依据的数。**模型不知道每轮多贵、也不知道任务要几轮,这次猜了 12/10。要"别做太深"应该写进 prompt,而不是一个会作废工作的硬闸;人显式设的 `--max-rounds`(无人值守跑飞兜底)是另一回事,保留。**(c) 红测试可能同时是"契约过时"和"你漏了一半"。**修流中断续跑时,第一版只 `continue`,headless 那条断言部分输出被保留的测试红了。它测的旧契约(转瞬即逝的错误应当结束整轮)确实该改,**但它同时暴露了真 bug**:续跑后模型只返回剩余部分,`final_text` 就只剩后半段,前半段从最终答案里丢了——截断续跑早就用 `truncated_prefix` 解决过同一个问题。**把红测试当"过时"直接改掉,这个 bug 会跟着修复一起进仓库;正确做法是先问「它还在保护什么」,再决定改哪一半。****(d) 「不能重放」不等于「必须放弃」。**`Sampled::Partial` 拒绝重试的理由是对的(重放会把用户已看到的输出再发一遍),但部分输出此时已经进了 history,而 `replayable_partial` 早已滤掉未签名 thinking 和全部 `ToolUse`,history 里躺着的是一个**合法的 assistant 轮次**——从它往下续跑既安全又便宜(一轮 vs 一整个 20 分钟的 turn)。判据:遇到"这条路不安全"的结论,再追一句"那有没有另一条路到同一个终点",尤其当失败态已经被小心保存下来的时候。**顺带一条方法论**:这次我把实验搭在了错误的仓库上(kloop 而非用户实测的 被审仓库),得出的「AGENTS.md/CLAUDE.md 不对称」结论在真实场景里根本不成立——被审仓库的 `CLAUDE.md` 内容就是 `@AGENTS.md`,两个工具读同一份。**跨工具性能对比,第一件事是确认"在哪个仓库、用哪个前端、跑的哪条 prompt",四个坐标缺一个,后面所有测量都是在描述另一个世界。**

96. 来自 Plan 106 片 12(修完之后的六轮实测)。**「单元测试全绿」和「问题解决了」之间隔着一次实测,而我把片 11 当成完成了。**用户一句"慢的问题实测解决了吗"戳破:三处改动只跑过单元测试,真实场景一次没测。补测之后不但没解决,还查出我自己改坏了一处。三条可复用判据:**(a) 「这个旋钮被误用了」不等于「这个旋钮该删」。**片 11 把 `max_rounds` 从 `run_agent` 拿掉,理由是"模型没有依据猜这个数"——理由成立,结论错了:实测拿掉之后一个子 agent 跑了 158 轮,整轮请求数从 70 涨到 342(codex 同任务 36)。那个上限实现方式很糟,但它是子 agent 唯一的预算约束。正确组合是**修好"撞上限丢工作"+保留上限**:回退后仍撞 2 次上限,但子 agent 带着 findings 回来、各只花 8 个请求。判据:删一个约束之前先问「它现在约束着什么,删掉之后谁来约束」;当误用的**后果**已经被另一处修复兜住(低估上限从"丢掉全部"降为"少挖一层"),这个旋钮就重新是合理的表达,不该删。**(b) 性能实测必须先排除链路状态。**六轮里三轮中途死掉,两轮死于端点对大请求变慢触发 45 秒 open timeout(34 次重试后耗尽),一轮死于未知厂商事件。拿这些数去和白天测的 codex 877s 比,量到的是今晚的网络不是实现。判据:每一轮性能数都要带「本轮重试/超时次数」一起报,不为零就先修链路再谈结论。**(c) 修掉一个成因之后,同一症状的下一个成因才会露出来。**最初是"子 agent 返回空 → 父 agent 重做";修好之后实测显示父 agent **仍然**重做——99 个请求里子 agent 只占 16 个,主 agent 自己跑了 83 轮,末段全是它在 `git show | sed -n` 重读子 agent 已审过的文件,即它不采信子 agent 的产出。判据:症状没消失不代表修错了,要重新定位;而"修完就宣布解决"会把第二个成因永久藏起来。

97. 来自 Plan 106 片 21(测"提示词能否减少压缩后重读",未能证实)。**把改动分成"防错的"和"可测的"两类,只对后者要求实验证据——但要求了,就得真的设计得出来。**片 19 从 cc/codex 移植了六条压缩提示词条款,其中五条防的是低概率高代价事件(模型在压缩轮调工具而作废整轮、把 assistant 里形似用户回合的文本记成用户批准、安全约束被转述成失效版本),这类东西用平均耗时或重读率衡量本身就是错的分母;只有"别重新推导子 agent 已报结论"是可测的,于是单独测它。三条可复用判据:**(a) 第一版实验设计错在拿"结果量"当对照。**直接比全程重读率得到 A 58% / B 72%,但两组压缩次数是 5 vs 11,而重读率与压缩次数强相关——**混杂的不是环境,是自变量的下游后果**。改成按压缩事件归一(固定看每次压缩后的前 10 次带文件目标的调用),压缩次数不同也能比,而且是纯重新分析、零成本。判据:比较两组时先问"这个指标会不会被另一个随各轮浮动的量放大",会的话必须按那个量归一。**(b) 归一之后要敢说"测不出"。**新旧均值 79% vs 86%,方向对了,但组内单边界跨度是 50–100,同配置的 A vs B 更是 75% vs 79%(新的略差),4 个边界对 9 个。这个噪声下报"改进 7 个百分点"是编造。**判据:效应量必须大于组内跨度才算看见;小于,就报未能证实,不要靠挑分组把它说圆。****(c) 测不出本身是信息。**重读率新旧都在 70–100%,说明压缩后重读近乎必然——这不是措辞能治的,是压缩的信息损失决定的:摘要再怎么写"别重做",具体到某一行代码时它就是没有那个信息。于是真正的杠杆被定位到别处(少压缩、压缩时多留原文、让重读变便宜),而这三条恰好都已实现,其中"把 context_window 抬到模型真实窗口"是本 plan 唯一被复现的有效改动。

98. 来自 Plan 109(`web_fetch` 的 50k 上限把 2.1MB 的官方 schema 删到只剩 2.4%)。**两层各自合理的"防御性上限"叠在一起,可能是净损失——因为只有能把原件留在身边的那一层,才有资格裁剪。**kloop 里 `web_fetch` 在 `kloop-web` 内部把正文裁到 50k 字符**并丢弃其余**,而下游 `History::record` 本来就会把超 `OFFLOAD_CAP_CHARS` 的 tool result 整篇 spill 到 session store、只在上下文里留 head/tail 预览 + 指针。两刀的目的完全相同(限制模型可见量),但上游那刀是**不可逆的删除**、下游那刀是**可逆的折叠**;叠起来的净效果就是 offload 缝存在的意义被上游先一步销毁。四条可复用判据:**(a) 抄常量必须连它的拓扑一起抄。**这个 50k 是 Plan 55 的 exact-parity pass 从 cc 的 WebFetch 抄来的,但 HANDOFF 自己那条记录里就写着 kloop **有意不抄** cc 的 `prompt` + 小模型处理——在 cc 那边,正文根本不进主上下文,50k 是喂给那个小模型的**输入上限**;kloop 砍掉了那一层,同一个数字就从"给 A 的输入上限"悄悄变成了"对 B 的销毁阈值"。**参数的语义由它在拓扑里的位置决定,parity pass 对齐了数字却没有对齐位置,就会造出一个谁都没设计过的行为。****(b) 这条 bug 的形状是"只在大工件上必现",而大工件正是它最该服务的场合。**50k 在 99% 的网页上永远不触发,只有抓 2,106,298 字节的 `api.elevenlabs.io/openapi.json` 时才致命——留下的 50,000 字符是**开头**那 2.4%,`components.schemas` 在很后面,连磁盘上都没有,`read_offloaded` 也救不回来。与教训 93(a) 同型:逃生口/上限在它唯一会被真正使用的尺寸上失效,小样本测试永远看不见(旧测试用 60,000 字符的 `"x".repeat`,恰好只越界一点点)。**(c) 可达 ≠ 可用,两件事要分别修。**光把全文留进 offload 只解决了"够得着":`read_offloaded` 一次 24k 窗口,2.1MB 是 88 次往返,模型不会走这条路。所以指针必须同时给出**字符数和文件绝对路径**,把动作从"分页读回来"改成"就地查、只把答案带进上下文"(grep / read_file / run_program;这三个是进程内读者,能读到 session store,而沙箱里的 bash 读不到——plan 105 已接受的副作用,所以提示里不提 bash)。**(d) agent 的能力缺口在自己的日志里往往长得像正常运行,跨实现同题对比是发现它们的少数手段之一。**只看 kloop 的转录,`[content truncated at 50000 characters]` 是一条设计内的、体面的提示,没有任何异常信号;是同一个 prompt 下 claude code 用 `curl -o el.json` + 6 段 `python3 -c` 拿到 required 集合与 add-on 百分比加价、据此给出三条 kloop 完全没有的 finding(其中一条 kloop 反而写进了"已验证的正确部分"),才反证出"同一份材料,一方拿到全部并只带回答案,另一方拿到 2.4% 并把它当成全部"。**(e) 「修好了存储」和「模型会用」是两件事,而中间那步会长出新的失败模式——只有真实验收看得见。**四次 `--headless` 实测:指针说"that file"→模型 `grep {glob:"off-NNNN.txt"}`(glob 搜工作区,没命中);改成显式 `path="…"`→模型拿对路径去调 `read_file {offset,limit}`,但那是**行**导向的而工件是 210 万字符的**一行** JSON,切不出东西;补上形状说明→模型改用 `read_offloaded` 从 0 翻到 2,088,000,**约 88 次**,轮次全烧在翻页上。**最后这条是本次改动自己造成的回归**:正文原本只有 50k(2 个窗口)时翻页是廉价的,变成 2.1MB 之后,`read_offloaded` 那句照旧打印的"call read_offloaded again with char_offset=N"就成了一条 88 步的跑步机。补的第三处改动是让续行提示**按剩余大小分叉**:剩余 ≤4 个窗口照旧点名下一个 offset,超过则**不给那个数字**,改为报出还需多少次并指向磁盘文件——把"值得走"从"能终止"里分出来(教训 93(a) 的同一条纪律)。护栏之后翻页螺旋消失,但模型仍在 `run_program` ↔ `web_fetch` 之间反复、没收敛;**所以这条只该记成"修好了一半"**:证据不再被销毁(已证),模型稳定用好它(未证)。**挂账(不属本 plan)**:同一次 dogfood 里 `run_program` 用了 **0 次**——`crates/codemode` 早就是 codex `exec` 那套("Intermediate results stay in program variables; only what the program returns flows back to the model"),能力在,模型没去拿。这是 prompt/工具描述层的问题,需要独立 plan 和真实验收。

99. 来自 Plan 110(把大工件推向 code mode)。**能力在、模型不用,先别急着改架构——把"建议"和"能力"对齐,往往就够了;但"多条建议各自正确"不等于"合起来正确"。**Plan 109 挂账的那一半(模型拿到磁盘工件却用不好)在本 plan 修完:三次不点名工具的真实验收里,模型都自己走了 `run_program`,最好的一次是 `web_fetch` 一次 → `run_program` + `tools.read_offloaded({id})` → 答对,**一次网络往返、2.1MB 全程不进上下文**。四条可复用判据:**(a) 指路之前先确认那条路存在。**Plan 109 的指针写的是"query the file: grep or read_file",而 `read_file` 有 `READ_CONTENT_CHARS=30_000` 上限、在程序里同样生效,遇到一行 210 万字符的 JSON 直接撞 `[read output truncated within line N; use grep or a narrower reader]`——**一条对一行文档来说的死路**。当时根本没有"在程序里把大文件整个读进变量"的路径。**给出的建议必须先自己走通一遍,否则只是把死胡同换了个位置。****(b) 分清"上下文门"和"数据门"。**`OFFLOAD_WINDOW_CHARS` 的存在理由是"回复要进模型上下文,过大会被再次 offload"——那是**上下文**约束。程序的返回值进的是 JS 变量,没有那个约束,所以 `ctx.from_program` 时不开窗、直接给全文;否则程序只能自己循环翻页,荒谬。这与 plan 27 让 `from_program` 跳过 deferred `locked()` 是同一条推理(那是**发现**门),而两者都不是安全门——权限/hooks/沙箱一概不动。**凡是"因为要给模型看所以限制"的机制,都要问一句:不给模型看的那条路径上,它还该生效吗。****(c) 多条提示要按"适用时机"划分管辖,不能只各自正确。**`web_fetch` 的描述说"大文档就在 run_program 里抓",offload 指针说"用 run_program + read_offloaded 读回来";两条都对,但对一个**已经抓过**的正文它们冲突,实测模型挑了错的那条,于是每次重试都重新拉 2.1MB(第 2 次验收里连拉四遍)。改成 `web_fetch` 只管**首次**抓取、并明确"已 offload 的不要再抓,用 read_offloaded 复用"之后,第 3 次验收立刻变成理想形状。**"先看到"和"该用"没有关系;常驻的正确建议多了,等于没有建议。****(d) 三方对比给出的最简解释,不等于该照着改架构。**claude code(44 次全 Bash)和 codex(唯一工具是 JS runtime)的共同点是"工具面只有一个",kloop 是 15 个 + `run_program`;这个解释很诱人,但证据是**每家一次**、三家模型还不同。先做最便宜那一档(引导 + 让建议成立)再看:结果是引导这一档就够了,架构那一档(收窄工具面,与 plan 24 已拍的板相反)因此不必现在谈。**(e) 改了一个工具在某条路径上的行为,必须同步它的描述——尤其当那段描述会被生成进另一个工具的 API。**`read_offloaded` 的描述仍写着"Returns one window of it",没提 `from_program` 下返回全文;而 `run_program` 的 TypeScript API 正是从这些描述生成的,程序里的模型读到的是过时的那句。第 3 次验收之所以跑通,靠的是 offload 指针那句兜底,**不是**模型理解了这个工具——行为与描述分叉时,"能跑通"证明不了理解。顺带把两个 read 工具的分工写进描述:**`read_offloaded` 吃 id 不吃 path**(`off-NNNN` 只能从指针抄,模型造不出来,所以形式上本不会混),`read_file` 面向工作区文件、按行分页、预算 30k,切不动一行文档。**这个区分是 plan 109 自己破坏的**——指针同时给出绝对路径,同一个对象凭空多了第二个入口,而两个入口在这个对象上并不等价。**样本量诚实**:本条行为结论 n=3(修好之后 n=2)、单模型、单场景(大 JSON 工件),没有推广到别的工件形状/模型/任务。

100. 来自 Plan 111(删掉 `read_offloaded`,改用路径 + 通用工具)。**"这个工具叫什么"往往是"这个工具该不该存在"的表症;而照抄参考项目的形状之前,要先数清自己这边挡在路上的门有几道。**用户两句追问("名字不直观"、"参数从哪里来,参考项目有类似的吗")拆掉了 plan 110 刚做完的东西:`read_offloaded` 的唯一参数由 `NEXT_OFFLOAD_ID` 铸造、模型只能从一句指针文本里抄,推导不出也枚举不了;而 kloop 自己的 parity 矩阵早写着 `None ↔ read_offloaded`——**cc 有等价机制、没有等价工具**(给 `outputFile` 路径,用普通 `Read`/`Bash` 读),codex 连机制都没有(直接截断)。五条可复用判据:**(a) 一个工具的参数如果只有一个来源、且那个来源是另一条工具结果里的文本,先怀疑这个工具本身是多余的。**它无法自证来源、无法被枚举、也没有第二个用途——这三条同时成立时,它多半只是某个内部机制漏到模型面上的投影。**(b) 照抄参考项目前,先查它到底怎么做,别照着自己的直觉补需求。**我开工时的方案是"给 `read_file` 加 `raw`",查完发现 **cc 的 `Read` 也恒定 `cat -n`、没有 raw 开关**,codex 连 Read 都没有——"把大文件原样搬进上下文"这个需求在两个参考里**都不存在**,它们的做法是**在文件旁边跑一段代码、只打印抽取结果**。`raw` 那一版实现整个撤销。**(c) 门可能不止一道,而挡路的往往不是你先想到的那道。**我判定"障碍是沙箱",改完 seatbelt 后实测**回归**(一次打满轮次没答,一次靠重新下载才答对);单独测一次才看到拦截来自 `permissions.rs` 的 sensitive-read 硬否决——它在沙箱**之前**,且 `--permission-mode bypass` 也豁免不了。**"我改的那道门开了"和"这条路通了"是两件事,只有端到端实测能分辨。****(d) 安全豁免要按最窄的可判据键,并为"豁免不许外溢"单独写负向测试。**这条豁免键在**文件名**(`off-NNNN.txt`/`bg-N.out`)而不是目录,因为目录会随 store 布局漂移而文件名不会;字符串层**按 token** 中和而非整串替换,否则屏蔽一个路径会把同一条命令里的 `.kloop/config.toml` 一起解锁——负向测试里专门有 `cat …/off-0001.txt; cat ~/.kloop/config.toml` 这一条。`..` 一律作废豁免,与既有的 `.kloop/worktrees/` 同规。**(e) 顺带修好的既有洞值得单独记一笔**:后台 bash 的输出文件 `offload/bg-N.out`,kloop 把路径直接给了模型,而模型此前**读不了它**——同一个洞的既有实例,没人报过,因为它的失败形状是"模型换了个别的办法",不是报错。**成绩**:两题真实验收(均不点名工具)从 plan 110 的 3 轮/4 轮变成 **2 轮/3 轮**,且走的是 cc 那条路——`web_fetch` 一次,然后 `python3 -c` 就地抽取,2.1MB 全程不进上下文。**样本量**:n=2,单模型,单场景。

101. 来自 Plan 113(QuickJS 引擎只留一道模型面的门)。**当一个能力在两种自洽设计之间摇摆时,"合并"通常不是答案——先确认自己卡在哪个中间态。**用户问"run_program 与 workflow 合并好还是干脆去掉好",而 plan 112 的数据显示两个参考各自自洽:codex 的 code runtime 是**唯一**工具(所以每次都用),cc **根本没有**、bash 顶上(所以不存在问题),kloop 是十六选一里的一个——**一个永远不是局部最优的第三选项**,45 个会话用 2 次对 1666 次 bash。合并解决不了这个:合并后仍是十六选一里的一个。四条可复用判据:**(a) 区分"重复"与"没人用"是两个问题。**run_program 与 workflow 的重叠(agent 扇出)是整洁性问题;run_program 没人用是有效性问题。只有后者值得动手,而合并只治前者。**(b) 下架不等于删除,而"用开关而不是注释掉那一行"有三个具体好处**:`run_program_def` 保住调用点因而不产生死代码;实验的两个分支都可测(回归里 on/off 都断言);回退是配置翻转不是 revert。plan 107 教训 (b)说不要为假想用户写兼容层——这里不是兼容层,是**一个被实测支持、但样本量不足以永久化的决定**,开关正是这种情况该有的形状。**(c) 计数语义要跟着"实际发出去的东西"走。**`tool_defs` 原本恒含 run_program 以对齐 defer 阈值,但它从来不含 `workflow`/`worktree` 这些 surface 门控工具——run_program 被算进去本就是既有的不一致。它进了 surface 门之后,从计数里移除才是修正而非改动。**(d) 报告实测要把变差的那一半也说出来。**两题验收:第一题 2 轮(追平历史最好),**第二题 5 轮、比用 run_program 时的 3 轮差**——多出的两轮花在反复调 python heredoc(JS 里改一行比重写一段 heredoc 便宜)。这条不能藏:它是"若后续真实使用里这个形状反复出现就把开关翻回去"的唯一依据。n=1 each,单模型,单场景。

102. 来自 Plan 114(结论不显眼 / task 面板不退场)。**用户说"体验差"时,第一句话几乎不是问题所在;而纯视觉的改动,单元测试只能锁结构,颜色必须肉眼过。**用户先给了两张收尾截图说"体验比 codex 差多了",我按字面去查"结束"这件事(缺 `Worked for` 收尾行);第二句"正文排版体验差"把范围挪到渲染;第三句放大截图说"很不明显";到第四句才落地成**「主要是结论不显眼」**——三条 bullet 里"不是本次提交造成的回归""不足以认定实现错误"这些判定,和周围的字一模一样,而 `30s`、`status=0`、`encoding/json` 每一个都被 `Indexed(236)` 灰底框成了块。**按第一句动手会做出一个正确但无关的功能。**四条可复用判据:**(a) 一个界面的"高亮预算"是有限的,要先问它现在花在哪。**kloop 把唯一的视觉重量(背景色)给了 inline code——出现频率最高、信息价值最低的东西;而结论只有 `BOLD`,在暗色主题下几乎读不出来。修法不是"给结论加更多装饰",是**把预算挪走**:code 去底只留一个前景色,`**bold**` 和 `#`/`##` 改吃品牌强调色。层次是相对的,压低噪声比抬高信号便宜。**(b) 渲染层只能保证"标出来的东西显眼",标不标是模型的事——两侧必须成对改。**截图那段模型通篇没有一个加粗,再怎么调 `Tag::Strong` 的样式也救不了它。所以同一个 plan 里 `context.rs` 加了"结论开头 + 粗体 + 然后才是理由";反过来,若只加提示词而 `**bold**` 仍是裸 `BOLD`,模型标了也白标。**凡是"模型输出 → 渲染呈现"的链条,改一端之前先确认另一端接得住。****(c) 语法高亮的 token 类别要拿本系统最常见的语料回测,而不是看类别名合不合理。**`token_style` 把 `digit` 和 `operator` 映射成青色——听着没问题,直到把一段 `go test ./... -count=1` 渲染出来:`.`、`/`、`-`、`=`、`1` 五处全被点亮,一条命令读起来像彩纸屑。而单元测试断言的是 `keyword→magenta`、`string→green`,**这类"每一条断言都通过、合起来很难看"的问题,测试结构上就看不见**。做法是加一个 `#[ignore]` 的 dump 测试把 `Line`/`Span` 转成 ANSI 落盘,`cat` 一眼(提交前删)。教训 96(a) 说"单元测试全绿不等于问题解决",这条是它在视觉改动上的特例。**(d) 一个 UI 状态的退出条件若依赖模型的自觉行为,它实际上没有退出条件。**task 面板原本"turn 结束且全部 task 完成才退场",理由写在注释里是"未完成的图是下一轮继续的依据"——推理自洽,但**模型交完答案很少回头把自己的框勾上**,于是未完成才是常态,面板永久驻留在输入框上方,在没人干活的时候读起来像还在干活。改成跟着开它的那一轮无条件退场(下一次 task 更新自然带回来)。判据:写下"当 X 时收起"之前,先问"X 在真实运行里发生的频率是多少",而不是"X 在语义上对不对"。

103. 来自 Plan 115(启动了没说话不该留下会话)。**一个文件的"存在"和它的"内容"可能承担着两个不同职责,删掉直觉上多余的那个之前要先数清它在替谁站岗。**用户报"只是启动了 kloop、没有一个消息,不应该保存 session";`rollout.rs` 的结构体文档白纸黑字写着「文件在首次 append 时懒创建,所以什么都没记的会话不留痕迹」,而每个 `Rollout::new_*` 构造函数进门就 append 一行前言——**文档描述的是设计意图,代码实现的是另一件事,而这句注释让它安稳地活了很久**。实测用户磁盘 79 个会话里 9 个是这种空壳。三条可复用判据:**(a) 直觉修法(真懒创建)会把一个既有竞态放大三个数量级。**`new_session_id` 分配 id 的方式是秒级时间戳 + `session_path(...).exists()` 去重——**文件的存在就是这个 id 的占位**。不建文件,两个同一秒启动的进程会拿到同一个 id 各自等输入,谁先发消息谁建文件,另一个之后把行追加进同一个文件,id 链交错。现状的窗口是 id 分配到首次 append 的几微秒,懒创建把它拉成"用户思考的几分钟"。**正解是把两个职责拆开:文件照旧创建(占位不变),只写了前言的写入者在 drop 时把它删掉。****(b) 自删这类操作,前提要按"我是否有权删"而不是"它看起来是否该删"来写。**`Drop` 的条件是 `!preexisting && !wrote_content` 两个都成立:`preexisting`(构造时文件已在磁盘上)把 resume/fork 接手的文件永久排除在外——只判"内容为空"的话,一个指向既有文件的写入者就会删掉别人的会话。**凡是删除操作,除了"该不该删"还要独立地问"这东西是不是我造的"。****(c) 停止产生垃圾和垃圾不再造成伤害是两件事。**Drop 修好之后新空壳不再产生,但磁盘上那 9 个仍在,而 `--continue` 按 mtime 挑最新——它照旧会赢走。所以 `resumable_sessions` 还要跳过"可读且 0 条消息"的会话。反过来 `--list-sessions` **不**过滤:它是诊断视图,磁盘上有什么就该报什么;不可读的文件也保留在续接列表里,因为 `session_line` 会打印原因,隐藏它等于隐藏问题。

104. 来自 Plan 116(重放把子 agent 的回灌当成用户说的话显示出来)。**"角色字段"不等于"说话的人";而要把机器产物认出来,靠的必须是生产者盖的标识,不是它写下的措辞。**用户 `kloop -r` 恢复一个审查会话,屏幕上出现整段 `A background sub-agent you dispatched has finished…` 加子 agent **两万余字**的 analysis/summary,紧接着还有一条 18160 字的压缩摘要。成因:`inbox.rs` 有十种 framing 把子 agent 结果、后台回报、定时任务、peer 消息、用户 steering 全部包成 `Role::User` 文本(这是对的——模型需要这个角色才会把它当成要消化的输入),压缩也用同样方式换掉折叠前缀,而 `cells_from_history` 把每一条 user 文本都重放成"用户说的话"。四条可复用判据:**(a) 同一个字段在两个方向上语义不同。**写入方向:角色是给模型的**指令语义**(user = 你要响应的东西);读出方向:角色是给人的**归属语义**(user = 这个人打的字)。两个语义在注入这件事上分叉,所以需要一个显式的反向解释器,而不是让读出方直接信任字段。**(b) 第一版用 framing 前缀做字符串匹配,当场被打脸——这条教训是实测撞出来的,不是推演出来的。**自测全绿,拿用户给的真实会话一跑却认不出:`SUBAGENT_PREFIX` 的措辞**在同一天被另一个会话改长了**(尾部加了「已交付答案就只补增量」),而磁盘上那条是改动之前写的。**用当前 prompt 措辞去认历史消息,措辞一演进就全部失配,而且没有任何报错——失败形状是"功能看起来没生效",不是异常。**正解是用户拍的板:**生产者记录标识**(`Message.injected: Option<Injected>`,与 `provider_provenance` 同型的内部字段,provider adapter 逐字段手搭请求所以永不进 wire),消费者读标识。顺带把 `compact::is_existing_summary` 从 `text.starts_with(SUMMARY_PREFIX)` 也改成读标识——marker 文本是给模型读的,不是给代码匹配的。**凡是"写下一段文字,以后再认出它"的地方,都要问:认的是标识还是措辞?措辞会变,而且变的人不会知道谁在认它。****(c) 折叠时要保留能区分同类的那一点信息,而这点信息应该来自标识本身。**枚举带数据(`SubAgent { label }`、`Shell { id }`、`PeerMessage { from }`),重放直接 format,不必再去解析正文。同一条纪律解释了连续 thinking 折叠成一行时,后续 block 的文本要追加进第一格:显示可以折叠,数据不该。**(d) 唯一允许的"按结构取值"要有构造保证 + 测试锁死。**steering 要显示用户原话,而原话在 framing 之后——`steering_body` 取第一个换行之后的全部,依据是 `into_message` 恒把 framing 写成**一行**,由 `every_framing_is_a_single_line` 锁死。**这与匹配措辞的区别是:结构是构造出来的不变量,措辞是随时会被改的内容。****边界**:这是**重放专属**的 bug——实时路径不经过 `cells_from_history`,日常使用完全看不到,只有真的去 resume 一个长会话才会撞上。

105. 来自 Plan 119(审查要有产出契约:第一个内置 skill)。**三家对比能告诉你"差在哪",告诉不了你"别人怎么解决的"——那句话在参考项目里往往有现成原文,而反推出来的契约会对在中间、错在边界。**用户一句「写的计划,看参考项目了吗」拆掉了刚写完的 plan:我从 claude 那次会话的**行为**(子 agent 返回的 JSON findings 形状 + 主 agent 复核动作)反推出了审查契约,没去读原文。补看之后拿到三处直接对应物,而它们分散在三个不同性质的位置:**源码**(`refs/claude-code/src/skills/bundledSkills.ts` 的内置 skill 注册机制)、**静态证据 fixtures**(`refs/claude-code-2.1.220` 里 `ReportFindings` 的完整 schema)、**本机安装的插件目录**(`~/.claude/plugins/marketplaces/.../code-review/commands/code-review.md`)——refs/README.md 的导读只覆盖前两处,第三处不在任何导读里。四条可复用判据:**(a) 反推能命中核心,命不中边界。**独立写下的 finding 三要素与 cc `ReportFindings` 的 `required` 逐字相同(`file`/`summary`/`failure_scenario`),这说明反推没错;但 cc 明写「empty array if nothing survived verification」——**不要求报告被排除的候选**,而本片要求 excluded 也落纸。这是个有意的方向差异(kloop 实测是漏报,cc 防的是误报),不看原文就不知道自己在偏离,更不会写下偏离的理由。**(b) 参考项目最值钱的部分常常是"我方完全没有的那一条"。**cc 的 base prompt 有「other agents will report incorrect or misleading results — don't take them at face value」,kloop 的 BASE_SYSTEM 没有;而本片让 code-review 走 fork,主 agent 从此常态化收子 agent 报告,这个缺口正好撞上——纯增量,不看原文永远发现不了。**(c) 已经写完的判断也要回去找原文背书。**"只读审查不跑 pre-merge gate"是我从 kloop 那次跑了 7 条 gate 命令的浪费里推出来的,cc 插件里有一句现成的「Do not check build signal or attempt to build or typecheck the app. These will run separately」——同一个结论,有原文之后 plan 里就能写成引用而不是主张。**(d) 形状对齐要对到目录一级。**cc 的内置 skill 是 `bundled/<name>/SKILL.md` 加编译期读入,我原本写的是单文件 `skills/code-review.md`;改成 `skills/code-review/SKILL.md` 之后,cc 的 `files`(附加文件首次调用解压到磁盘 + prompt 前缀 `Base directory for this skill:`)将来要补时就是就地扩展,不用再搬一次家。

106. 来自 Plan 121(重放里比屏幕还高的那一条,滚回去也找不到)。**当两个模块用不同的粒度描述同一件东西(这里:提交按 cell,屏幕按行),缺口就落在"一个单元大于一整屏"的那一格里——而这一格里两条既有规则会互相指着对方。**用户 `kloop -r` 恢复审查会话,「看不到最后的完整结论」:4401 字符的结论重放成一个 166 行的 cell,plan 99 的闸门(提交后活尾巴不足一屏就停手)为了不让它后面那行 note 孤零零挂在一屏空白上而不提交它,`draw` 又贴底渲染把顶上 126 行切掉——**既没进 scrollback(没提交过),也不在屏幕上(被切了),滚轮翻不到,它不存在于任何地方**。三条可复用判据:**(a) "两难"通常是粒度没打开。**整条提交=空白屏,整条留活=切顶丢失,plan 99 在这两者里选了后者;出路是第三个粒度——**冻掉这条 cell 里溢出的那些行**,cell 留活。规则本身都没错,错在只有整条这一种操作。**(b) 丢失型 bug 要按"每一份内容都在某处"来写断言,而不是按"屏幕看起来对"。**端到端测试断言的是 `冻掉的行数 + 屏幕上的行数 = 全部行数`,这条等式在切顶时必然不成立,在接缝错位时也不成立;只截屏比对尾巴的话,这个 bug 依然是绿的。**(c) 冻结是不可逆的,所以"还会变的东西"要按能变的每一种方式各挡一次。**流式 assistant/reasoning(`display_cell_live`)、Running 的工具行(`is_committable`)、最后一条 cell,三种都不冻——半条钉进 scrollback 之后再重排就修不回来;同理,行数只在**折它的那个宽度**下有意义,终端一 resize 就作废(宁可整条回到活尾巴、下一帧按新宽度重冻一段重复的前缀,也不能拿旧宽度的行数去切新的排版)。**边界**:实时路径同样会切顶,只是后面迟早堆够一屏、`commit_count` 补冻进去,内容还找得回来;重放里它是倒数第二条,后面永远只有那一行 note,于是永久丢失——**同一个缺陷,在"还会继续产出"的场景里是瑕疵,在"到此为止"的场景里才是丢数据。**

107. 来自 Plan 120(prompt cache:命中率是单轮增量的函数)。**一条干净的相关曲线,拆开之后最大的一份往往是分母;而"这一轮的异常"经常是上一轮的后果——两种误读都会把人推去做一个完全不相干的工程。**同编号初稿举的反例是「+145 的小增量那轮却 0 命中」,据此断言"一定是前缀在某处断了",并计划上 `KLOOP_DUMP_REQUEST` 做逐字节 diff;重写版拿 2019 轮统计撤回了它,改说命中率随单轮增量断崖下降(0–2k 命中 97%,>20k 只剩 14%)。本次把这两层都验了一遍,**两个版本都只对了一半**。五条可复用判据:**(a) 统计形状能否定机制假设,即使它证不了因果。**"序列化不稳定 / 前缀随机断裂"若成立,命中率对增量应当是随机的而不是单调的——这条单调曲线本身就够撤回初稿的方向,不必先去 dump 请求体。**(b) 把"相关"拆成算术那一份和机制那一份,再谈改法。**重算本机 84 个会话 2636 轮:**命中的轮次一直贴着天花板 `1 - delta/total` 走**(98/99、95/98、83/93、71/86、46/71),所以那条断崖里最大的一份只是"这一轮新追加的 token 当然读不到缓存",与任何 provider 行为无关;真正的机制效应只剩"整条前缀丢失"的概率随增量从 8% 抬到 27%(前缀固定 ≥50k、剔除压缩后第一轮和会话头三轮之后仍在;但受控实验里干净样本只有 2 个,复现不了也否定不了),外加一份跟前缀大小走、跟增量无关的基线丢失(前缀 <20k 时 36%,>100k 时 8%——小前缀丢得多只是因为它们多半在会话开头或压缩之后)。**(c) 拆开之后,原本"显然该做"的改法可能是净亏。**受控实验(同一 ~52k 前缀,30k 一轮 vs 三轮各 10k,之后各发探针轮;**必须在统计所用的那个模型上跑**——先在另一个模型上跑完才意识到那是外推,补跑之后信号才干净)两臂探针命中中位数 99% vs 98%,BIG 八个探针轮全中,**大增量照样写得进缓存**;更硬的证据是追加轮本身**精确落在算术天花板上**(BIG `+30k` 实测 40%,天花板 `1-30/52`=42%;SPLIT 三轮 64/73/80% 对天花板 68/76/81%)——"这一轮新追加的部分读不到缓存"就是全部。摊开唯一还能买到的是整条丢失概率 27%→19%,但要付三次(`0.27P` vs `3×0.19P^`),再加两次多余往返和被打断的并行批处理。于是 plan 里"限制单轮工具结果总量"这条被数据否掉,而不是被口味否掉(用户 2026-09-07 拍板:走第 2 条"让工具一次给够、别引诱重读",理由换成压绝对量而不是压命中率,不新开工作项)。**(d) 测缓存必须先测一个 COLD 对照,并且每次运行重新随机内容。**5 次 COLD(内容与 `prompt_cache_key` 全新、此前从未发出)里有 2 次报 88%/92% 命中——网关内部重试会把第二次的 usage 报出来,**绝对值本身就有假阳性**;另有一次跑复用了随机种子,首轮直接 90%+,因为缓存按内容命中、`prompt_cache_key` 隔离不了——那一整批数据是在测上一次跑留下的缓存。同一臂内 `input_tokens` 必须单调,网关过载时会误报,不单调的那批整个作废。**(d2) 追问"钱花得对不对"和追问"曲线为什么是这个形状"是两个问题,答案可以相反。**上面 (b) 说断崖主要是算术,但把 2636 轮实付的未缓存 input 按"下限 = 每轮新追加的 token"拆开:下限 40.9M、实付 118.0M、超支 77.1M,而 1421 个健康轮只占超支的 2%——**花掉的钱主要不是算术**。超支里 55% 来自 534 轮"命中了但远低于天花板",其中 232 轮的 `cache_read` 精确对上 2–30 轮之前那一轮的 prompt 长度(`cache_read` 一律是 128 的整数倍),即网关不是每轮都写前缀,落后期间追加的一切下一轮全部重付。**结论没变(kloop 改不了网关),但只有拆到这一层才知道该把证据递给谁**——整理成一份自足的外发报告递了出去(不随仓库公开,原文在档案里)。**(e) 纯观测那一半在任何一条路上都需要,先做它不会白做。**本次先落地 `/cost` 的命中率行(分母用新的 `Usage::prompt_tokens()` = `input + cache_read + cache_creation`,**cache creation 算进分母,因为"写了前缀"恰恰说明这一发没读到它**;OpenAI-compat 侧该字段恒为 0,于是自动退化成统计用的口径,两边可比),它先于结论落地,又不依赖结论。**(f) plan 121 记的那个本机坑复现了,它不是一次性的**:`cargo test --workspace` 的 stdout 一旦接到管道或文件就挂住(agent 的 Bash 工具捕获 stdout 就是这种情形,所以对 agent 而言等于必挂;有终端时是否也挂本次没验),按测试二进制逐个 `"$bin" --logfile /dev/null >/dev/null` 才跑得完。

108. 来自 Plan 122(turn 为什么结束要落盘;审查要检验自己的结论)。**一个"每个前端都该做的事",写在每个前端各自的调用点上就等于没写;而三方对比里最值钱的信息,不在"谁找到的缺陷多"那一栏。**四条可复用判据:**(a) 跨前端契约要落在它们的公共路径上,否则第一个实现它的前端会让文档提前变成真话。**`record_turn_terminal` 三个月里只有 server 一处调用,README 却写着这条 append-only 链"also carries display `turn_terminal` records"——**文档描述的是设计意图,代码实现的是其中一个前端**(与教训 103(a) 同型,那次是"懒创建"的注释)。它活得久是因为**测试也是按前端分的**:server 集成测试断言 `terminals[0]["status"]`,TUI/CLI 侧没有对应断言,于是"TUI 从不写"这件事没有任何一条测试会红。判据:写下"每个 X 都会 Y"之前,先问 Y 是落在 X 的公共路径上还是各自的调用点;若只能在调用点,测试必须逐个 X 覆盖,不能只测最先实现的那个。**(b) 诊断字段缺一个,就等于整类问题不可查——而这类缺失只在事后追查时才暴露。**本次去查"kloop 为什么在第 9 轮之后停下、要用户手打「继续」",rollout 里没有任何终止记录,`Aborted`/`Error`/`MaxRounds` 三种可能一个都排除不了;同一形状的会话本机有 3 个(另一个是压缩之后 turn 结束、用户连打两次「继续」、41 分钟)。**能观测自己的 agent 才能被调试**,这类字段的成本在写入时几乎为零,在缺失时是整条线索。**(c) 评估 agent 质量按"发现数"打分,会把真正的差距抹平。**三家(claude/codex/kloop)对同一个 commit 范围都只报了同一个 P2、定级一致,按发现数是平局;差距全部在**找到之后**:kloop 给的修复建议在另一条真实分支上会制造一个更糟的缺陷,触发路径也只找了需要人为配置的那一条,漏掉了边界值(0)那条更常见、且已被文档承诺的入口。**要看的是"结论之后还做了什么",不是"结论有几条"。****(d) 一份报告里同时存在事实 A 和与 A 矛盾的结论,说明这个 agent 从未把自己收集的事实交叉检验过——这一步必须被契约显式要求,否则模型收集完就去写报告了。**kloop 的"已排除候选"里白纸黑字写着「无 catalog 的任务本来就按零成本落 records」,而它的修复建议正是"无条件写 cost"——两段话隔了不到一屏。所以 `code-review` skill 补的两条是"验修复建议"和"穷举同一判断点还接受什么",而不是"更仔细地找缺陷"。**(g) 第三轮反转了(c)的悲观读法:kloop 39 轮 / 75 次工具调用(codex 27 轮 / 24 次),独立找到 claude 在 `58282466` 里引入的 P1(把「金额不可表示」并进 fail-closed,而领域层的契约要求这种输出保持 deliverable,于是已完成的图片任务被丢弃、orchestrator 还会当 Transient 重跑)。三轮采样轮数 kloop 是 18 → 11 → 39、codex 是 35 → 87 → 27,**两边都不稳,第二轮的塌陷是波动不是能力上限**。唯一的分歧是 codex 报 `formatCost` 仍把 `+Inf`/精确下溢当合法零、kloop 按"pre-existing"排除——字节级核对 kloop 排得没错,但 claude 判它成立:**那个提交本身就是为了修「不可表示金额被当成零结算」这一类问题**,它引入 `(string, bool)` 新签名、把正数委托给 `domain.FormatRecordCost`,却把同类的 Inf/NaN 显式留在 `return zeroCost, true`——**新签名让"这是合法零"从"没表态"变成了明确断言**。于是 skill 补第四条:当改动接手了一类问题,这一类的其余入口就在范围内,尤其盯它改写过的那个入口。**(e) 同一天的第二轮把(c)的结论又推进了一层:三家再审 claude 那份修复(`ed15d4c3`),kloop 报 **no findings**,codex 报 2 个 P2,两条都是真问题(claude 独立复核后按第 1 条的正确处方提交了 `58282466`)。第 1 条是**静默漏收**——被审仓库某个适配器自带的格式化函数对正数直接按定点小数输出,`4e-09` 变成 `"0.00000000"`,而仓库对这条规则另有两个明确 owner 判它不可表示,**只有被改模块自己的格式化函数绕开了**,实测 `upstream=0.32 / billed=0 / 无告警`。kloop 第二轮**已经读了 `infra/pricing/` 的三个文件、站在精度契约这条线上了,却没有回到被改的模块去看它有没有绕开这条契约**;第 2 条(改动自己新写的 `docs/api/images.md:88` 过度承诺)则是**被这次提交改动的那份文档从未被打开**(它读的是没被改的 `overview.md`)。于是 skill 再补三条:**改动的文件清单是审查的最小覆盖面**(含它带的文档——文档是这次改动做出的承诺,没有别的东西会去核它)、**显式问"这个模块有没有绕开仓库已有的规则"**(算/格式化/校验/取整/截断一个值的地方,去找同一决定的其它 owner 比对;私有副本正是两者悄悄分岔的地方,而缺守卫的通常是私有那份)、以及给"没找到"加门槛(**"found nothing" 和 "did not look" 在纸面上长得一模一样**——写它之前要确认改动清单里每个文件都打开过、每个候选都有裁决)。两轮的失败模式互补:第一轮 82 次工具调用、读得不少但结论不回头检验;第二轮 27 次调用 / 11 轮就收敛到 no findings,而 codex 花了 83 次 / 87 轮才挖出来——**共同点是早收敛,而 skill 原本只写了「Finding nothing is a legitimate outcome」,没有任何门槛。****(f) 拿别人的会话文件做对照统计,先确认那个会话已经结束。**第一轮那张表的初版数字是错的:采数时 codex 会话还在跑,它第二轮的 `token_usage_record` 已经写进文件,逐条累加把两轮混成一份,于是 codex 第一轮被算成"37 轮 / 2.26M / 64%",实际是"35 轮 / 1.35M / 73%"——**命中率是持平而不是反超**,而这个错误已经进了提交信息。跨 turn 的累计字段(codex 的 `turn_token_usage`/`thread_token_usage`)必须按 turn 分组取,不能逐条累加;文件还在长的时候,任何"总量"都是快照不是结论。

109. 来自 Plan 123(一个可重试的错误,两道门都没让它重试)。**两道门各自的理由都成立,合起来却是一个谁也没设计过的行为;而这种缺口只在两个条件同时为真时打开,所以它的触发率完全由用户的配置决定。**用户三次被 `[error: provider protocol error: openai-responses stream error (server_error)]` 打断、每次都要手打「继续」,问「能查到具体是什么原因吗」。查下来 `server_error` **本来就被判为可重试**(`provider/src/lib.rs:198` 的注释白纸黑字:transient 条件"deliberately absent so they default to retryable"),但:**门一**——`sampling.rs:221` 只把 `SampleError::Provider` 送进 3 次重试 + 指数退避,而 `semantic_event()`(`provider/src/stream.rs:118`)把**非空 `ThinkingDelta` 也算作 semantic output**,于是错误走了 `AfterOutput` 分支,绕过整个重试循环(理由正当:重放已产出可见内容的请求会让用户看见重复输出);**门二**——`agent.rs:616` 的续传要求 `partial_landed`,而 `replayable_partial()`(`sampling.rs:344`)丢弃**无签名 thinking**(Plan 89 的回放约束)和 tool_use,此刻一个 block 都没 done,blocks 为空(理由同样正当:没有可继续的助手轮次)。四条可复用判据:**(a) 交集要按"两个条件同时为真的那段时间有多长"来估,不是按"会不会发生"。**这个死角的窗口是"已有 semantic output、但还没有任何可回放 block",即从请求发出到模型吐出第一个 text/tool_use ——**在 `effort = "xhigh"` 下这就是绝大部分请求时间**,而用户的 kloop 和 codex 都配了 xhigh。同一份代码在低 effort 下几乎撞不到。**凡是"两个独立条件的交集"型缺陷,先问哪个配置会把窗口拉长。****(b) 修在"这个变体为什么存在"那一层,不在下游补分支。**`AfterOutput` 存在的唯一理由是"重放会重复用户已见的输出";当 `replayable_partial` 为空,这个理由不成立,它就不该被构造出来。所以判断落在 `sampling.rs:221` 的构造处(空 partial 直接走 `Provider`,完整复用重试+退避+`Retry-After`+耗尽后 fallback 的既有语义),而不是在 `agent.rs` 加一个"空 partial 也 continue"的分支——那样两处各判一半,以后改一处必漏另一处。**(c) 一个字段同时决定"能不能重试"和"要不要显示成永久失败"时,这两件事会先在文案上分家。**`incomplete_protocol()`(`failure.rs:105`)与 fatal 的 `protocol()` 共用 `ProviderFailureKind::Protocol`,Display 只认 kind,于是**可重试的上游抖动和真正的协议违约渲染成同一句话**,用户看到"协议错误"无从判断该不该重跑。改 Display 按 `retryable` 分渲(`provider stream interrupted` vs `provider protocol error`),kind 不动——它进 rollout 的 `typedError`,加 variant 会改 schema。**(d) 这条 bug 能被查清,靠的是用户手里那句错误原文。**rollout 里只有"这一轮之后没有再采样",三种可能(Aborted/Error/MaxRounds)一个都排除不了——正是教训 108(b) 说的诊断缺口。Plan 122 的 `turn_terminal` 装上之后,同样的现象会留下 `status=error` 加 typed failure,不必再等用户复述错误文案。**顺带解释了"第一次「继续」没反应"**:`#198`→`#199` 之间 51 秒无 `provider_usage`,那次多半是又撞上同一个错误、又失败了一次,而失败在旧 rollout 里不留痕,于是看起来像输入被吞了。

110. 来自 Plan 124(effort 要上时间线;一个 flaky 的 PTY 测试)。**一个只记开头的字段比不记更糟——它会带着十足的信心说错话;而"偶尔红"的测试真正的代价不是那一次红,是它把"要不要管"变成了常规判断。**四条可复用判据:**(a) 要记一个会变的量,就得连它的变化一起记,否则不如不记。**`ProviderRouteReceipt` 补 `effort` 时,直觉是"加进 `provider_route_initial` 就完了";但 `/effort` 是会话中途可改的,而它**不 bump revision**(`set_effort` 只动内存,`append_provider_route_changed` 要求 `revision == previous + 1`),于是一个中途改过档位的会话,transcript 会**确信地显示错误的值**。判据:补一个诊断字段之前,先问"这个量会不会变、变了谁记";答案是"会变、没人记"的话,只补开头那一半是在制造假证据。这与教训 108(b) 是一体两面——那条说缺字段等于整类问题不可查,这条说记半个字段等于把查错的人带到沟里。**(b) effort 变更走既有的 route 时间线,不新开记录类型。**`FrozenProviderRoute` 本来就带 effort,改它就是换了一个冻结路由;`validate_timeline` 只要求 revision 递增 + boundary 递增 + source 为 `ExplicitSwitch`,**不要求 provider/model 必须变化**;continuity 原样带过(同 provider 同 model,reasoning 回放条件没变)。`/effort` 的注释里早写着"the same signal a provider switch raises"——既有机制已经承认它们同类,只是没走到底。**(c) "幂等的兜底调用"要看它幂等在什么条件上。**第一个 turn 之前打 `/effort` 是常态(启动后先设档位),那时时间线是空的,append 会失败;第一版直接调 `ensure_initial_provider_route` 兜底,**第二次 `/effort` 就挂**——`ensure` 在时间线非空时会校验最后一条 receipt 与传入 `cfg.provider_route` 的 **revision 相同**,而 cfg 要等前端重新冻结才跟上,中间那一拍必然不等。它幂等的前提是"调用方与时间线同步",不是"再调一次没事"。改为先问 `has_provider_route()` 只在真空时开线,不依赖"前端记得重新冻结"这个时序。**(d) flaky 的诊断先分"产品偶尔坏"还是"断言看早了",证据是同一个二进制的两次结果。**`two_turn_overflow_...` 单独跑三次全绿、整体跑一红一绿——**同一份代码结果不同,就与代码内容无关**。根因是 `wait_for` 返回第一个满足 predicate 的快照,而 predicate 只等"出现 SECOND_TAIL 且 Working 消失",**turn 的最后一段输出与重画后的 composer 落在不同帧里**,于是拿到一个过渡帧。同一个窗口还有第二个后果:第一处 `wait_for` 返回后立即写下一轮输入,composer 未就绪时那次输入会落空。修法是 predicate 等到 composer 回来——**不掩盖真实缺陷**:composer 真不回来就超时 bail,依然是红的。验证要按"修前的失败方式"来:修前是**整体跑**才复现,所以修后连跑 10 次**整体**,不是单测 10 次。

111. 工作方法(2026-09-07,Plan 123/124 实施途中撞到两次)。**用脚本改代码,必须验证改动真的落盘,而不是相信脚本说了什么;而 `cargo fmt` 跑过之后,任何基于"我上次写的文本"做的精确匹配都可能已经失效。**具体形状:给 `responses.rs` 加三个测试的 python 脚本里,`old` 用的是我自己上一轮写进去的 `assert!(error.to_string().contains(...), "{error}")` 一行式,而 **fmt 早已把它重排成三行**(`error` / `.to_string()` / `.contains(...)`),于是 `assert s.count(old)==1` 抛异常、脚本终止、文件未改、`print("ok")` 也没执行——**但同一条命令里的 `cargo test` 照常跑了**,我只 `tail` 了输出尾部看到 cargo 的结果,就以为测试已经加进去了。接着更糟:下一个脚本按"三个新测试已存在"的假设去删旧测试,`text.index(...)` 找到的边界与预想不同,差一点把别的东西一起删掉。三条判据:**(a) 改完立刻用与写入无关的方式验证**——`grep -c "^async fn <新函数名>"`,而不是看脚本的 print;**(b) 一条命令里串了脚本和验证时,失败会被后面的输出淹没**,尤其在超时转后台、只能 tail 的情况下——要么分开跑,要么把脚本的退出码显式带出来;**(b2) 补强(2026-09-09,一轮里连踩三次)**:验证命令的**退出码和输出都不能经过管道**。三种形状各踩一次——`cargo test | grep | head -20`(`head` 收满就关管道,cargo 被 SIGPIPE 掉,**10 个 target / 167 passed 看起来完全像跑完的样子**,实际只是零头);`cd kloop && cargo test …; echo "exit=$?"`(cwd 已在 kloop 里,`cd` 失败、测试根本没跑,而 `$?` 取的是末尾 echo 链的值,整体仍报 0);`cargo clippy … | grep -c '^error'`(拿到的是 grep 的退出码,而"0 个匹配"既可能是干净、也可能是 clippy 压根没启动)。判据:**验证跑一条、看一条**——`cmd > log 2>&1; echo $?`,退出码当场取,再对 log 做统计;绝不把 `head`、`grep -c` 或任何会改写退出码的东西接在被验证的命令后面。**(c) 精确匹配的锚点要现读现取**,不要用记忆里的版本:同一个文件在两次编辑之间可能经过 fmt、也可能被另一次编辑动过。顺带:这次还留下了一个更早的痕迹——某次 `s.replace(anchor, new_test+anchor)` 里 `new_test` 末尾**手抄了一遍 anchor**,于是文件里出现了 `...rides response.completed./// Deltas stream for display...` 这样两段拼在一行的 doc comment,语法合法所以编译测试全绿、没有任何信号,直到这次读文件才看见。**拼接式编辑要么用锚点、要么自带尾巴,不能两者都有。**

112. 来自 Plan 123 的连环 dogfood(2026-09-07 一晚上,用户连报五条)。**同一个失败模式换了五个字段出现:上游一个合法但非典型的选择,被 adapter 当成协议违约,代价是整轮工作。严格解析是对的,但"严格"必须落在被消费的东西上。**五条分别是:`stream error (server_error)`(可重试却没重试)、`duplicate response.in_progress` / `duplicate response.created`(重复的纯 metadata 帧)、`response.in_progress identity or status changed`(校验了一个不消费的字段 `status`)、`final reasoning parts were not an array`(把可选字段 `content` 当成必填)。四条可复用判据:**(a) 判一个字段"违约"之前,先问它在这份代码里被谁消费。**`status` 在开场帧里没有任何一处被读(终态事件的 status 走另一条路径,那里确实消费它),而 Responses 的开场 status 合法取值包含 `queued`——**检查一个不消费的字段,是把上游的用词变成了这里的协议违约**。同理 reasoning item 的 `content` 是可选的,"缺席"与"空"在语义上等价,demanding the key 把上游的一个形状选择变成了 fail closed。**(b) 同一个信号在不同时点可以意思相反,按时点分流而不是按信号本身裁决。**一个"新的 response id":在任何 output item **之前**是上游重启(网关重试后转发真正的响应,没有任何内容被归属过,跟随它是安全的),在 output **之后**是两个响应共用一条流(之后所有内容都会记到错的响应上,必须 fail closed)。按信号本身一刀切,要么放过混流,要么杀掉重试——两种都错。**(c) 测试构造的是"理想形状",不是上游真实会发的形状。**`content` 那条一直没暴露,是因为**所有 fixture 都显式写了 `"content": []`**;`status` 那条同理,fixture 全写 `"in_progress"`。判据:为一个外部 wire 写 fixture 时,除了"完整的那份",至少再写一份**只带必填字段**的——可选字段缺席是上游最常见的合法变体,而它在 fixture 里最容易被顺手补全。**(d) 诊断信息不足会让每一条都多花一轮往返。**`identity or status changed` 把两个条件合并成一句话,用户报这个错时无法知道触发的是哪一半,只能靠推理两半都改;改成带上实际值(`from r to other ... after output had landed`、`got string`)之后,下一条同类问题可以一次定位。这与教训 108(b)、109(d) 是同一条线:**能观测自己的 agent 才能被调试**,而错误信息是最便宜的观测点。

113. 来自 Plan 125(第五轮三方对照:想到了六条,报告里一条都没有)。**一条指令如果要模型跨几十轮"记着"某件事,它就不是指令,是许愿;而当契约禁止了一个方向、却没给出口时,模型会用手边最像证据的东西把缺口填平。**同一个 prompt「审查:d54c1bfa」交给 claude/codex/kloop,**kloop 加载的 SKILL.md 与当时 HEAD 逐字相同**(rollout 里 skill 返回体与仓库文件 diff 为空)——即 plan 122/123 补的条款是带着跑的,老问题仍复发。四条可复用判据:**(a) 候选账本必须有落点,"keep a list" 是空话。**kloop 的 reasoning 标题里出现过 6 条候选(其中一条正是 claude finding 1 的核心后果),最终报告的候选清单里一条对应都没有。根因不是不听话:**kloop 的 reasoning 正文是加密的**(rollout 里 `thinking` 只有 32 字节标题,正文在 1.6k 的 `signature` 里),模型自己也读不回来,于是 26 轮采样、64 次工具调用之后,只在推理里想过的候选连同裁决一起消失。skill 改为"候选一产生就写进本轮可见文本"。**这是同一根因第三次复发(plan 119 立规、plan 122 重申),前两次都只在文本上加重措辞,没问过"写在哪里"。****(b) 用被审查对象的自述当排除证据,等于没审查。**kloop 排除关键候选的理由是「符合提交文档所述的『只影响后台远端对账』」——而 skill 开头就写着 a doc the change writes is a promise the change is making;claude 的 finding 3 恰恰是「文档把影响面说小了」。同一段代码,claude 拿代码验文档,kloop 拿文档验代码。这与既有的「deliberate ≠ correct」不同:**那条管的是*意图*,这条管的是把改动的*自述*当证据**,所以补在 `excluded` 的定义处而不是 Not findings 一节。**(c) 「不要向外看」必须配一个出口,而出口是用户。**kloop 严格遵守了 *do not go looking outward*,没查任何外部文档;但它遇到的关键未知(BJ 的 Nacos 里有没有 `google_direct` channel、这个开关为什么加)是仓库里查不到、只有用户能答的,skill 给的唯一出口是「Reserve "not enough evidence"」,kloop 没用,**它用「文档这么说」把缺口填平了,报告因此是封闭的**。claude 的报告结尾是一个问题,正是那个问题引出后续 5 轮、最终定位到一条真缺陷。判据:**一份 0 findings 的报告不留下可回答的问题,用户就没法接着往下走**;悄悄选那个让自己没有 finding 的读法,不是把问题解决了,是把它藏了。**(d) 结论正确不等于过程正确,三方对照要看排除理由,不是结论。**claude 报的 3 条 finding 在随后 5 轮追问里全部倒塌(推倒它们的是仓库里没有的事实:用户说「北京的网络访问不了 gemini」,BJ 根本建不出 `upload_uncertain` 行),**所以 0 findings 是对的、kloop 和 codex 都对**——但 kloop 是靠采信提交文档蒙对的。按结论打分这一轮是 kloop 赢,按理由看是三条契约同时失守。与教训 108(c) 同型并更进一步:那条说"不要按发现数打分",这条说**连"结论对不对"都不够,要读它为什么排除**。顺带一条采数:claude 的逐条 usage 记录含流式分片(70 条),按 `requestId` 去重才是真实采样轮(34)——与教训 108(f) 同型,跨前端统计前先确认这个字段的粒度是"轮"还是"帧"。再顺带一条实施教训:**把 markdown 里的句子写进 `contains` 断言时,片段不能跨行**——SKILL.md 是 wrap 过的,plan 123 那条在文件里断成 `the rest of that class is in` / `scope.`,照原措辞写下去就是一条必红的断言;15 条片段逐条回文件核过单行命中才提交。这是教训 111(c)「锚点现读现取」在 markdown 上的形状:**换行位置本身就是措辞的一部分。**

114. 来自 Plan 126(第六轮三方对照:一个问题,换来一次完整 checkout)。**一条指令说清了"做什么"、没说清"做成什么形状",模型就会挑最贵的那个形状;而在抬高证据门槛之前,必须先确认最便宜的合格形状是可达的。**同一天三个审查任务并发交给 claude/codex/kloop,codex 与 kloop 同 provider/模型/effort、**沙箱语义也相同**,kloop 三组一份报告都没交出来(222 min / 280 min / 没跑到),而它中断前的推理**覆盖了另外两家的全部发现**,包括 codex 那条被用户采纳、claude 自审完全没看到的 P1。五条可复用判据:**(a) 查"跑的是哪个版本",不能比 HEAD 的时间戳。**会话 14:32 启动、plan125 的提交 15:19 才落地,看着必然是旧版;实际 `BUILTIN_SKILLS` 用 `include_str!`,而 dogfood 启动脚本 `cargo build` 编译的是**工作区**——文件那时已经改好只是没提交。证据只能是 rollout 里 skill 返回体的逐句比对(新版三句全部命中,旧版 8114 字节/157 行没有)。**凡是"编译进二进制 + 每次重建"的资源,版本证据在产物里,不在 git 历史里。****(b) 「写一个一次性程序」没说它住在哪,就会被写成测试文件。**测试文件必须落进包目录,而只读审查不许写仓库,于是唯一出路是 `git archive | tar -x` 解一棵完整的树来装它——组 1 解了 12 次、跑了 12 次 `go test`、写了 11 个探针测试;codex 同一批问题用 6 个写在 `/tmp`、以仓库为 workdir 跑的 `go run` 单文件程序解决,仓库一个字节没动。**判据:一个动作有多种成本相差一个数量级的实现时,契约必须点名形状,否则"最像正规做法"的那个会赢。****(c) 排除与确认的证据强度不对称,不写出来就会被拉平。**plan125 把排除的门槛提到「An exclusion names the consequence you traced」是对的(它修的是拿改动自述当证据),但 `traced` 到什么强度没说,于是每个候选都去建树跑测试。codex 的实证只花在要报的 finding 上,三条排除全是一句话推理。finding 要写出确定的 failure scenario 所以值一次实验,排除只要说清后果无害、读到调用点通常就够。**(d) 抬高一处门槛,账单出现在另一处的最贵实现上,而阻塞式审批把它放大一个数量级。**`go test` 要写 `GOCACHE`(`~/Library/Caches/go-build`),不在可写根内 → `bash.rs` 的 `escalate_sandbox` **无超时**地等用户批准 → 用户不在电脑前 → **6450 秒**,同批另外两个工具的结果一起被挂住,恢复后第一次采样 `cache_read=0`。判据:**给一个会阻塞的等待加超时,和收紧触发它的条件,是两件必须一起做的事**——本片只做了后者(缓存目录进可写根),前者因为要动 TUI/CLI/server 三个 approver、且 CLI 侧撞教训 plan80 的"blocking stdin read 不可取消",拆成独立工作项。**(e) 归因要把墙钟拆开,不要认领第一个看起来相关的原因。**222 分钟里 107 分钟是审批阻塞、约 40 分钟是 5 次 turn 判死后的重来,真正的调查只有约 75 分钟;而 kloop 的采样轮数(47)与 codex(51)相当——**它并没有想更多轮,是每轮塞了 4 倍的工具调用**。先拆账再定罪,否则最容易被削掉的是刚刚补上的那条契约。

115. 来自 Plan 127(同一个「是」,问了一遍又一遍)。**一个每次都要重新问的许可,成本不在那一次点击,在它把每条命令都变成跑两遍;而一条只说「被拦了」的提示,等于没说。**用户截图报「老是询问」,同一个提交 `d9952d70` kloop 63 分钟、codex 39 分钟。四条可复用判据:**(a) 墙钟要拆成模型段和工具段再定罪。**拆开看:模型段 45 轮/中位 19s/合计 43 min 对 62 轮/中位 19s/合计 38 min,生成速率 20.0 对 20.2 tok/s——**模型侧完全一样**;差距全在工具段 20 min 对 1 min,而那 20 分钟里三次 `go test` 占 19.8 分钟,codex 跑同一批包最慢 12 秒。差 20-45 倍的原因是 kloop 每次都「沙箱内跑→被拒→弹审批→等人点→无沙箱重跑」,codex 记住了批准所以既不问也不跑两遍。**没拆之前,「慢」很容易被记到刚补上的那条审查契约头上。****(b) 一条 bool 判定丢掉的证据,就是事后归因的全部本钱。**`is_likely_sandbox_denied` 返回 bool,批准后 `ESCALATED_PREFIX` 又用无沙箱结果顶掉了沙箱内输出——于是 plan 126 把 107 分钟归给 `GOCACHE`,**没有直接证据,而且是错的**。用 `sandbox-exec` 四个最小实验查出真凶是网络:`httptest.NewServer()` 既要 bind 本地端口也要 connect 回去,两样都在 `allow_network=false` 里。改法是让判定返回 `Option<SandboxDenial>`(类别 + 匹配到的那一行),提示和升级后的结果前缀都带上它。分类**逐行**判断:build log 在写拒绝上方十行提到 socket,不能把写判成网络;说不出资源的报 `unclassified`,**猜错会把读者送去拧错的旋钮**。**(c) 「可以运行」和「可以不受约束地运行」是两种权限,不能共用一条规则。**直觉是复用 `bash(go test *)`,但那记了也没用——下次照样先在沙箱里跑、照样失败、照样问。所以新开 `sandbox_escalate(<两词前缀> *)` 类别,两个方向都不互通。粒度与普通 bash 审批一致,但**read-only 段不跳过**:`remember_payload` 跳过只读命令是因为它们本来就不用问,而一条只读命令既然被拒到了升级这一步,它就是被同意的内容的一部分。opaque 脚本产生不出 payload,永远只有 `Once`。**(d) 逐个放开沙箱资源是打地鼠,而且可能反噬。**这次的诱惑是"默认放开 loopback",实测确实让那批测试直接通过;但这台机器 `HTTP_PROXY=http://127.0.0.1:7897`,放开 loopback outbound 之后沙箱内 `curl https://example.com` 返回 200(走本地代理),`nc 1.1.1.1 53` 仍被拒——**在任何跑本地代理的开发机上,放开 loopback 等于放开外网**。判据:给沙箱开口子之前,先问这台机器上有没有一个已经在监听的东西能把这个口子接到外面去。

116. 补 Plan 127(同日,用户一句话戳破)。**记住一个许可之前,先问它省下的是「问」还是「做」——两者的账单不在一个量级。**第一版把 `sandbox_escalate` 规则做完了、审批不再弹了,用户一句「虽然写了,但还是会跑两遍吧」就点在要害上:`tools/bash.rs` 的流程是 `run_foreground(沙箱内)` → 失败 → `escalate_sandbox` → `run_foreground(无沙箱)`,记忆只作用在中间那一步,**第一遍注定失败的执行照跑**。对一条 5–9 分钟的 `go test`,被扔掉的那一遍就是账单本身,省下的那次点击几乎不值钱。三条可复用判据:**(a) 一个"缓存/记忆"的收益边界,由它在流水线上的位置决定,不由它记住了什么决定。**判断方法很机械:把它插入点之前的所有步骤列出来,问"这些步骤在命中时还会不会执行"——会,那就没省。这次的修法是把查询前移到第一次执行之前(`Permissions::sandbox_escalation_remembered`),而不是把答案记得更好。**(b) 前移之后语义变了,标记必须跟着变。**命中时没有任何东西被拒绝、也没有人被问,继续用 `ESCALATED_PREFIX`(“after user approval”)会把两件事都描述错;新加 `REMEMBERED_ESCALATION_PREFIX`,并且**必须**告诉模型这一跑没有沙箱——否则它读到的是一个普通的成功,会以为约束仍然在。同理 `Mode::Bypass` 不参与这个前置判断:bypass 是「不要问」,不是「不要约束」。**(c) 测试用例要先过一遍自己刚立的规则。**为这条行为写的第一版测试用 `echo climbed > file` 触发沙箱拒绝,直接红——带重定向是 opaque,**按本片自己刚写的规则就不可记忆**。换成 `mkdir -p <path>` 才对:两词前缀是子命令,第二次调用才能用不同参数命中同一条规则,而这正是"前缀"要验证的东西。写测试时挑的那个命令,本身就是对规则的一次实例检验。



117. 来自 Plan 128(压缩之后,它不知道自己已经知道什么)。**压缩丢掉的不是记忆,是"我已经确认过什么"——模型一旦分不清,就停止批处理、改成一次一个工具地重新试探;而压缩发生在第几轮,由开局往上下文里拉了多少决定。**同一个审查任务以压缩点劈开:压缩前 13 轮、3.6 工具/轮、单工具轮 46%;压缩后 45 轮、1.5 工具/轮、单工具轮 **87%**。同一套工具、同一个模型、同一个任务。五条可复用判据:**(a) 想给 agent 提速,先量出输出里可见文本占多少。**kloop 的 output **82–95% 是 reasoning**,可见文本全轮加起来才 3,956 字符——"让它少写进度叙述""报告写短点"这类直觉全是死路,砍光省不到一分钟。**轮数是唯一的乘数**:每轮付一次 TTFT 加约 677 tokens 思考,而每轮思考量在 kloop 与 codex 之间几乎相同(677 对 580);差 3.7 倍的输出,差的是想了 60 次还是 20 次。**(b) 批处理需要一份"接下来看哪几样"的清单,而清单是从已读内容里长出来的。**`BASE_SYSTEM` 早写着 "batch them",压缩前它确实批(3.6/轮),压缩后同样指令下塌到 1.5——不是它忘了要批,是**没有清单就无法规划批次**:读了 diff 才知道涉及哪 5 个文件,读了某个函数才知道要跟进哪 3 个调用点;压缩把内容换成摘要,保住"做过什么"、丢掉"从中知道了什么",清单随之消失,只能读一样、看一眼、再决定下一样。**而摘要模板里还有一句在直接教它这么做**:第 9 节要求 `the single best next action`——单数,压缩后模型手上只有这一句指路。两处一起改:第 9 节放宽为"把所有等着的独立事项都列出来"(决定一次能推进几件),第 11 节新增"已确认的事实"(决定要不要重做)。**注意区分两种"塌"**:没压缩的任务后期也会降到 1.3(那是收尾,零散的最后确认),而压缩后的塌持续几十轮、内容是重读已知区间——`f11e88ca` 压缩后 39 个单工具轮里 34 个是 read/grep,读的区间与压缩前大量重叠。**判据:看那些轮在做探索还是收尾,不要看塌不塌。****(c) 压缩发生在第几轮,比压不压缩重要得多。**两边都压缩了一次,但 kloop 爬到 200k 用 10 轮、codex 用 31 轮;kloop 第 16 轮压缩,之后还有 74 轮要在失忆状态下跑。爬升速度由开局决定:四轮实测,前 3 轮 `read_file` 行数 630/1250/1360/2280,对应总轮数 5/12/17/60,单调无例外。最贵的一次是把 2556 行的 diff 导出成文件、用 6 个并发 `read_file` 一次全读回来(单轮 +33k、整轮零缓存命中);codex 同一个 diff 是 `wc -l` 先探大小、再 `git diff -- <几个文件>` 分批取。**不是"bash 对专用工具",是"一次全取对分批取"。****(d) 拿仓库自己的文档当证据去排除一个方向,是同一个禁令的另一面。**我曾以「与 plan 98 冲突」排除"让模型多用 bash 组合命令",用户当场按住:**要用实践说话,不是拿 plan 内容说话**。改用实测重看,结论反过来——最快那轮的开局恰恰是一条 bash 组合命令(`git diff --unified=100`),而 plan 98 的射程是"别用 bash 做 grep/cat/find/sed"(那几样有专用工具对应),**"取改动及其上下文"在 kloop 里没有任何专用工具,只存在于 bash**。这与教训 113(b)「用被审查对象的自述当排除证据等于没审查」是同一条,只是这次被审查的是我自己的方案。**(e) 给审查加规则,先问它降本还是加本。**本轮曾补过一条"改动可能让它没碰过的文档失效"(有真实漏报做证据),用户按住——**可以忍受漏掉文档这类无关紧要的,速度优先**,整条撤回。判据:加本的条款一律要用户点头;降本的(plan 126 那三句、本片这两处)才可以自己做主。

118. 工具(2026-09-09,Plan 128 配套)。**`scripts/review-pace.py` 一条命令算出 plan 128 的两个复查数字**:`[2] 爬到 200k 用了几轮`(基线 kloop 10 / codex 31,越大说明"分批取 diff"越生效)与 `[1] 压缩后的平均工具/轮`(基线 1.4-1.5、单工具轮 86%,回到 3 以上才算摘要那两节生效)。不带参数取最近改动的 rollout,第二个参数按任务关键字过滤。**读法上有一条不能省**:`[1]` 必须配着它打印的"单工具轮成分"看——压缩后的塌(成分以**探索**为主,仍在重读已知区间)和任务收尾时的塌(成分以**跑测试**为主)在数值上完全一样,只有成分能区分;没压缩的 `e1f59ef4` 后半也是 1.3,那是收尾,拿它当失败证据就错了。这也是本仓库第一个入库的 rollout 分析脚本——plan 120 的"实验脚本不入库"针对的是一次性对照,这个每轮复查都要跑,留着比重写便宜。

119. 来自 Plan 129(把「记住」放在了它永远用不上的地方)。**一个可记忆的许可,要问的第一件事不是"记什么粒度",而是"真实场景里的输入长什么样"——plan 127 按普通 bash 审批的规矩给沙箱升级做了记忆,而审查里的脚本几乎全是 opaque,于是那个功能被精确地放在了它永远不会出现的地方。**用户截图问「为什么没有存 permissions 的选项」,命令是 `tmp=$(mktemp -d …)` + `git archive … | tar -x` + `cd`——变量赋值加命令替换,`analyze_bash` 的白名单解析必然判 `Opaque`,`escalation_remember_payload` 返回 `None`,scope 只剩 `Once`。三条可复用判据:**(a) 新能力要拿真实输入的分布验一遍,不能只按既有规矩类推。**「opaque 不可记忆」照抄普通 gate 是自洽的,但普通 gate 面对的是模型日常发的裸命令,而沙箱升级面对的是**被沙箱拦住**的命令——后者以隔离脚本为主(而那正是 plan 126 教出来的做法),两个分布完全不同。用户 `permissions.json` 里那条 `sandbox_escalate(go test *)` 能存进去纯属例外:那次恰好是裸的 `go test`。**(b) 粒度记不下来时,退路是缩短有效期,不是取消功能。**改法是给 opaque 补 `WorkspaceSession` 一档(通配签名 `sandbox_escalate:*` 只进会话缓存、永不落盘),`Project` 仍然要求一条能写下来、重启后能被同一个解析器复核的规则。**(c) 通配同意必须在提示里说出它的范围。**`remember_rules` 留空会被读成「只记这一条」,而它的真实范围是本会话全部升级;显示 `every sandbox escalation this session` 是知情同意和误读之间的全部差别。另外通配要同时接到**执行前**的检查上(plan 127 补记那处),否则又变成只省一次点击、那一遍注定失败的沙箱内执行照跑。

120. 来自 Plan 130(手工压缩的那一分钟,屏幕什么都不说)。**一个比"瞬时"慢的操作需要一条**开工时**发出的消息,而"把状态写进返回值"永远做不到这件事——返回值是工作结束才存在的东西。**用户 dogfood 两连:`/compact` 敲下去只剩 `Working (51s)`(转录里连命令行都没留痕),以及压缩完成后 footer 的 ctx 百分比不动。两条可复用判据:**(a) 把一个慢操作接到只有返回值的通道上,等于让它沉默。**`commands::run*` 的签名里只有 `SlashResult`;同一个 `compact_once`,住在 turn loop 里的自动压缩因为手上有 `ui`,开工前就说了一句(`agent.rs:484`),而挂在 slash 通道上的手工压缩说不出话——**可不可见由它挂在哪条通道上决定,与它自己做什么无关**。判据:给一条通道定契约时先问"接在这上面最慢的东西有多慢",只要不是瞬时,通道就得有一个开工时能说话的出口(一个 `&dyn Ui` 参数),而不是让每个慢命令各自想办法;同理,前端收下一条命令却不回显,用户连"被受理了"都看不到。**(b) 一条绕开 turn 的执行路径,同时绕开了 turn 的全部事后记账。**"看不见过程"和"ctx 不更新"不是两个 bug:TUI 的 `Usage` 事件只在 turn 结束时发,而 `/compact`、`/clear` 改写 History 却不是 turn,于是百分比一直引用一段已经不存在的对话(`/clear` 之后同样不归零)。server 反而没这个洞,因为它在 `run_turn_or_command` **之后**统一发 Usage——**命令与 turn 共用一个收尾出口的地方,这类漏账不会发生**。判据:新增一条与主路径平行的执行路径时,把主路径收尾做的事逐条过一遍,它们不会自己跟过来。

121. 来自 Plan 131(没人读的那个字段,照样打死整轮)。**一条已经裁定过的契约,如果只落在"值"上而没落在"键"上,剩下的那一半会一直等一个更省事的上游来撞;"注释写着这个字段从不被读、代码却还在 `required_*` 取它"就是那半条命的可搜索标记。**用户报 `deepseek-v4-flash-0731` 调用失败,复现是 `missing or invalid response status`;curl 原始 SSE 看到那家 direct 网关的 `response.created` 根本不发 `status` 键——其余帧完全正常,`response.completed` 照发 status 与完整 usage,模型也答完了,挂掉的只有开场那一帧。三条可复用判据:**(a) "不检查这个字段"必须一路做到"不要求这个键存在"。**plan 124 已经写下"检查一个不消费的字段,是把上游的用词变成这里的协议违约",但只改掉了"值变化算违约";`response_identity()` 仍然把 id 与 status 绑在一起 `required_str`,违约门槛只是从"值不对"挪到了"没有值",而 gw_router 照发 status,于是那半条命又等了三周。落地形状是**把字段的检查搬进真正消费它的那个函数体**(`terminal_outcome()` 靠 status 分 completed / incomplete,那句 `required_str` 就住在它里面),而不是留在共用的取值函数里让所有调用者陪绑。**(b) 修完一条 wire 兼容,必须拿真实端点再走一轮,不能停在测试绿。**status 一修好,同一条调用立刻换成 `missing or invalid summary part text`:`response.reasoning_summary_part.added` 的 part 是 `{"type":"summary_text"}`,**没有 `text` 键**。判据同样是"缺席与空等价"——开场 part 的每个字符都从 delta 来,所以 `*_part.added` 走新的 `opening_part_text()`(缺席按 `""`),而 `.done` 那半继续 `required_str`(那里的值真要跟累积的 delta 比对,缺席是没法核对的声明)。**两个坑在同一条流上,不修第一个就永远看不到第二个:单元测试只验证得了已经想到的那一层。****(c) 一家网关的省略是成组的,不是孤立的。**这家把 `status`、summary part 的 `text`、reasoning item 的 `summary`、message item 的 `content` 全省了——"只发必填字段"是它的一贯风格(后两样恰好被 plan 124 的 `parts_array()` 挡住,所以这次没报)。所以第一次撞上时就该把同类字段一起过一遍(本片把 message content part 与 reasoning content part 的开场 text 一并走了 `opening_part_text()`),而不是每撞一次修一处、每修一处等一次用户报错。
122. 来自 Plan 132(改一个 provider 名字,过去的会话就全不认识了)。**两层。一层是「用今天的配置去校验昨天的记录」这个通用错误形状:凡是把「记录写着什么」与「现在还能不能用」塞进同一个 `Err`,一次完全正常的配置修改就会追溯性地删掉历史。另一层是它逼出来的那条语义:`/provider` 是对**一次对话**做的决定,寿命就和那个会话一样长;会话被重新打开时,该用的是「一次新会话会用的那条 route」。** 用户 dogfood:`kloop -c` 读完 20 条消息后 `Error: unknown provider 'gw_cn'`。数一下 `~/.kloop/projects/v1`——114 个会话里 `gw_router` 7186 条 receipt、`gw_cn` 34 条、`polo` 1 条,**除了换完之后新开的那一个,其余 113 个全部打不开**,报错点名的那个反而是少数派。五条可复用判据:**(a) fail-closed 的射程要落在「这份数据自己说不通」,不是「这个名字我不认识」。**plan 92 给 route timeline 定 fail-closed,针对的是转录损坏(revision 倒退、provenance 引用不存在的 revision——记录在编造事实,继续跑就是在猜);而 `catalog.validate_receipt()` 判的是「这个名字今天还在不在 `~/.kloop/config.toml` 里」,这不是记录的问题,是环境的问题。**判据很机械:把校验失败的成因分成两堆问一句——「是数据自相矛盾,还是外面的东西变了?」** 后者永远不该让数据变得不可读。同一处校验还比对 endpoint fingerprint、fallback model、「旧 primary_model 是否仍在今天的 models 允许列表里」,所以改一个 base_url、从 models 里删掉一个不再用的旧模型,后果与改名一模一样——**只有只增不减的配置文件才踩不到,而配置文件本来就是用来改的**。**(b) 拿今天的目录逐条审历史记录,错的是方向本身。**`SessionProviderState::from_timeline` 原来是 `for receipt in timeline { catalog.validate_receipt(receipt)? }`,审的是**整条历史**;哪怕修好了「接着往下跑用哪条 route」,一个中途 `/provider` 切过的会话仍然会因为那个旧 provider 后来消失而永久打不开。正确的切分是:**只有「会话接下来要用的那一条」需要在今天成立,其余的只需要自洽。****(c) 「先试 A、失败再兜底 B」这种形状,先问一句 B 是不是本来就该是唯一答案。**第一版我把范围定成「记录的 route 解析不了才落到默认」,用户一句「default 变了,恢复旧会话,应该会用 default 的吧」把范围推大了一圈——而**代码反而更少**:`adopt_provider_route` 的 catalog 参数没了(`opening` 本来就是从当前 catalog 解析出来的),server 那套「把记录里的 provider/model 当 hint 传给 factory、建不出来再去掉 hint 重试一次」整段删掉。**很多「兜底」其实是把一个没想清楚的默认值伪装成了容错**;把「谁的决定、活多久」想清楚之后,容错那一半自己消失。这次的答案:会话活着的时候用会话的 route(`/provider` 有效,进程内 rewind 也算活着),重新打开就用当前默认——**因为你改默认多半正是因为旧的那家慢了/贵了/坏了,而「旧会话仍在静悄悄打旧的那家」是个不出声的失败,比「模型换了」更难发现**。**(d) 改道要落成一条记录下来的 revision,不能是静默替换。**落到新 route 之后,旧 rail 的 reasoning 要从 request view 里剥掉,而剥掉的授权恰恰来自「后面有一条 durable 的显式改道」——所以新增 `ProviderRouteSource::Reopened` 与 `ExplicitSwitch` 并列(**不复用 ExplicitSwitch**:几个月后读转录的人会把它读成一次根本不存在的用户操作),并让 `sanctioned_switch` 同时认这两种;漏掉这一步,会话能打开、第一轮却撞 `reasoning mismatch is not authorized by a durable explicit provider switch`——**能打开但不能用,和打不开一样是坏的**。命名同理:`Recovered` 是照第一版的触发条件起的名,规则放大之后「provider 没了」只是一个子情况,名字必须跟着语义走。**(e) resume 的正确形状是「采用」(adopt),不是「重造」(initial)。**同一条缝里顺手捞出第三个洞:server 的 `spawn_thread` 无条件 `ensure_initial_provider_route(&cfg.provider_route)`,而 resume 的 cfg route 是 `catalog.initial_route(...)` 造的、**revision 恒为 1**,于是任何切过 provider 的会话走 `thread/resume` 都会撞 "history provider route does not match the frozen operation route"。**判据:凡是 resume 路径上出现 `initial_*`,都要问一句它凭什么认为会话停在第一版。**

123. 来自 Plan 133(被截断的一轮,被读成了协议损坏)。**一条已经写好的优雅降级,只要它的触发事件在解析链上排在一道更严格的检查后面,它就等于不存在——所以实现完「降级」之后必须再问一句:触发它的那个事件,前面还有几道门?**kloop 早就把「输出被截断」处理对了:`terminal_outcome()` 认 `response.incomplete`,`agent.rs` 的 `OutputLimit` 会自动追一句「从断点继续」、最多三次、还把文本前缀拼起来。但 `output_item.done` 上的 `status` 只接受 `"completed"`,而截断的响应必然先发一个 `status: "incomplete"` 的 item——**那条恢复路径一次都没被执行过**,用户每轮 xhigh 白烧 60 秒、两次「继续」两次同样的 protocol 错误。判据链:**(a) 先问这个字段「有没有裁判权」。**`output_item.done` 的 `status` 说的是"这次响应的预算用光了",不是"这个 item 坏了":实测(2026-09-11,`ai-coding-sr-bj-direct`)一次 700-token 上限的批量调用里,**11 个 `function_call` 的 `arguments` 逐个是完整合法 JSON、`arguments.done` 全都发了,却统统被标 `incomplete`**,而没赶上的第 12 个一个事件都没发——截断落在 item 边界上,毯子式地盖在所有已发出的 item 上。于是正确的放宽是"接受这个值并记下它",严格性留给内容本身的校验(参数 done、JSON 合法、终值与流式累积逐字相等),再加一条交叉检查:item 说截断而 terminal 说 completed,fail closed。**(b) 同一件事的不同拼法,漏一个等于对半数上游没实现。**OpenAI 的 `incomplete_details.reason` 是 `max_output_tokens`,火山 ark 是 **`length`**;kloop 只认前者,于是即使放行了 item,也只落进泛化的 `Incomplete(Provider("length"))`,而 `Incomplete` 在 agent 里是**直接以错误结束**,不进续写恢复。**一处放宽两处映射,才等于修好一件事。**(c) 截断的响应里,已经完整落地的 tool call 应当照常派发。**它们经过了全套参数校验,是模型真实的下一步;执行完把结果交回去,它自己会把没发完的那个补上。原来的 `if has_tool || has_refusal { Err("conflicting output") }` 把这件事当成矛盾,代价是丢掉一整轮已经付过费的工作。**(d) 最值得记的一条:给没抓过包的场景写的测试,测的是作者的想象。**旧测试 `incomplete_maps_to_length_stop_reason` 用的形状是「item `completed` + terminal `incomplete`」——**真实线路从不这样**,所以它一直全绿,而真实请求必炸。三次 curl(推理烧满 8192 / 正文写到一半 / 11 个并行调用)就把这个字段的值域穷举完了,成本 90 秒;**凡是对端形状没有抓包证据的分支,测试里都该写明它是假设。**(e) 顺带:报错文案不带实际值,等于把一次真实报错的定位价值扣掉一半("was not completed"没说它到底是什么),与 121 同族——现在 status/type/reason 都印实际值。**(f) 8192 这个 `MAX_OUTPUT_TOKENS` 是「为什么天天撞」的原因**(xhigh 下推理 token 单独就能吃满),但它影响三条 rail 的每个请求,留作单独决定。

124. 来自 Plan 134(那个上限,只有配着重试才讲得通)。**同一个数字在两条 rail 上语义不同,就不能是同一个常量——`max_tokens` 在 Anthropic 那边是"正文的额度"(thinking 预算另加),在 Responses/Chat 这边是"推理和正文合用的总额度",共用一个 8192 等于在后一条 rail 上把上限悄悄砍成四分之一。**症状是 Plan 133 那两轮:xhigh 下 deepseek 的推理 token 单独吃满 8192(`reasoning_tokens: 8192`),正文一个字没轮上;而不发这个字段时 gw_cn 服务端默认正好是 32768。判据链:**(a) 抄参考项目的数字,必须连它旁边的配套一起抄。**`refs/claude-code` 的 Anthropic 路径也用 8k(`CAPPED_DEFAULT_MAX_TOKENS = 8_000`),单看数值会得出"我们和 cc 一样"的结论——但它的注释写着这个 slot-reservation cap **is paired with an auto-retry at 64k**,而它的 OpenAI 兼容路径直接用 upperLimit(默认 64000),理由逐字写在 `src/services/api/openai/index.ts:331`:"when thinking is enabled the thinking phase consumes the entire budget leaving no tokens for the final response …… The OpenAI path has no such retry, so using the capped 8k default would **silently truncate** responses"。**那段注释几乎是逐字描述 kloop 当时的 bug。**同理 `refs/codewhale` 的 `UNCATALOGUED_COMPAT_MAX_OUTPUT_TOKENS = 8_192` 只发给"目录里不认识的模型",而 `refs/codex` 干脆**不发这个字段**(`ResponsesApiRequest` 里没有它,用服务端默认)。**8192 这个量级在三家里只出现两次,两次都带配套;kloop 两个配套都没有。**(b) 选"给够"而不是"先小后大重发一次"。升级重试是为"为省并发槽位才压到 8k"配的;kloop 没有那个约束,而重发要把已经烧掉的整轮推理扔掉——**兜底可以贵,默认不该贵**。已有的续写恢复继续做兜底。(c) 一个常量被第二个消费者读走时,它就不再只是"请求参数"。`MAX_OUTPUT_TOKENS` 同时喂着 `compact::max_turn_growth` 的每轮增长预测,所以改它是同时改两件事;正确的形状是把"这条 rail 每轮能产多少"做成 `ProviderApiFamily::max_output_tokens()`,请求体和压缩预测都从同一处取(`OUTPUT_GROWTH_CAP = 20_000` 仍然封顶,**上限变大不等于预留无限变大**)。Mock 留在 Anthropic 那档,脚本化 turn 的既有预测才一分不变。(d) 前后对照要跑同一个 prompt:`Output every integer from 1 to 5000 …` 在 8192 下是"2 轮 + 一次截断提示 + 18,973 字节",在 32768 下是"1 轮、output_tokens 14,248、无截断"——**14,248 > 8,192 本身就是那条天花板存在过的证据**,比任何"感觉快了"都硬。

125. 来自 Plan 135(同一个缺口,在前面那道门上原样留着)。**一个修复的理由句里如果没有出现「这道门特有的东西」,那它就是一条跨门的理由,必须把所有同名的门都走一遍——否则用户会拿着一模一样的截图再来一次。**plan 129 给沙箱升级那道门补上了 opaque 脚本的会话记忆,理由写的是「审查里的实证脚本几乎全是 opaque」——这句话讲的是**脚本形态**,与「升级」二字毫无关系,所以对普通权限 gate 一字不差地成立;当时没跟过去,三周后用户截了张几乎相同的图(`go test … 2>&1`,只有 Yes / No 两行)问「这个没出来 permissions 的选项」。四条可复用判据:**(a) 可搜索的标记是两个几乎同名的函数。**`remember_payload` 与 `escalation_remember_payload` 各自独立地写着「opaque → `None`」,注释也几乎逐字相同;**凡是同一个判断在两处各写一遍,改其中一处时另一处必须当场读一遍**,而不是等下一次报错。**(b) 「统一一下」统一的是「要不要给」,不是「给多宽」。**照抄 plan 129 的通配(`sandbox_escalate:*`,本会话所有升级)到 gate 上,就是 bypass 模式换个名字——**升级是第二道门,命令已经先过了 gate;gate 自己是第一道门,身后没有任何东西**。所以这里落成逐字签名(`bash-script:<命令原文>`):比任何规则都窄,而不是更宽。同一个词在两道门上的正确宽度可以差一个数量级。**(c) 记忆的键要包含「这次同意里所有会变的条件」。**同一条命令原文,带不带 `disable_sandbox` 是两种不同的同意,所以会话签名与持久规则里都编了这一位(`bash_script(...)` vs `bash_script_no_sandbox(...)`,后者覆盖前者,反向不成立);漏掉它,一次沙箱内的 yes 会静默覆盖之后的脱沙箱运行。(顺带查出既有的前缀签名 `bash:go test` 也没编这个条件,记在 plan 135 的非目标里备查——**同一个洞往往在你新写的那一份之前就存在**。)**(c2) 「写不成规则」要分清是「写不下来」还是「写不成模式」。**我把 opaque 定成会话级、理由写的是「durable 规则必须能被同一个解析器复核」——用户一句「只是对话级,还是不方便」就证明这条理由用错了地方:**原文完全写得下来、也完全复核得了,写不成的只是带通配的前缀模式**。落地就是整条命令进规则(`bash_script(<原文>)`),右括号恰好是 entry 的最后一个字符,命令里带括号也 round-trip 得回来。判据:说「这个存不了」之前,先问是存储形状的限制,还是自己默认了它必须长成既有那几种模式。**(d) 被 plan 改掉的行为,README 里的旧描述能活很久。**plan 129 早已让 opaque 可记,README 却还写着「Opaque scripts offer no remember and are asked every time」,三周无人发现——因为改行为的人只 grep 了函数名,没 grep **旧行为的措辞**。判据:提交前拿「改掉的那个行为怎么用英文说」去搜一遍文档。**(e) 用户第二次报同一个症状,先假设上一次的修复范围划小了,而不是它坏了。**两次截图的差别只有一行 notice(`blocked this (network)` vs `no OS sandbox`),而那一行恰恰是两道门的唯一分辨标志。

126. 来自 Plan 136(记进教训里的那个 bug,只修了撞见的那一处)。**一个"编译器不会说话"的缺陷被写进教训时,同一条命令要立刻扫一遍全仓的同类,并把那条扫描留成测试;否则这条教训只覆盖了它撞见的那一个坐标。**教训 111(c) 记下过拼接式编辑留下的两段拼成一个 doc comment(`...rides response.completed./// Deltas stream for display...`),当时修的是 `provider/src/responses.rs` 里撞见的那一处,没有问"同一把脚本还在别处留下过几处"。一轮全仓通读给出了答案:**还有四处**,形状一模一样——`agent.rs` 的 `STREAM_RESUME_LIMIT`、`history.rs` 的 `estimated_tokens`、`permissions.rs` 的 `path_is_sensitive`、`tui/app.rs` 的 `cells_from_history`,四段注释都停在它本该属于的项之前,被下面那个后插入的项顶着,于是四个项没有文档、四个项顶着别人的文档,而 `cargo doc` 把错的那段原样发布出去。判据:凡是"语法合法、编译和测试都不会说一个字、只有读到才看得见"的缺陷类别(doc 错位、死分支、死参数、两处分叉的同一份判定),**修完立刻写一条能跑的检查扫全仓**,命中的一起修,并把检查本身变成测试——本轮的 `crates/cli/tests/doc_placement.rs` 就是这条检查的固化形态,放在 cli 的集成测试里是因为不变量跨 core 与 tui 两个 crate。另一半推论:**这类守卫写完必须做一次反向验证**(把缺陷改回去、确认它变红),否则一个永远绿的结构断言比没有更糟。

127. 同样来自 Plan 136,方向相反的一条。**一段"显然是重构残留"的重复代码,删之前先按它涉及的符号搜一遍测试名——这类刻意但不自明的意图,常常只活在一个测试的名字里。**`run_one` 里紧邻着两次 `tool_search::is_deferred(&name, &ctx.cfg)`,参数相同、中间没有 `await`、命名 `deferred_before`/`deferred_after`,而 `is_deferred` 又是那条路径上最贵的纯查询之一;通读时判为"原本中间夹着一个操作、后来被移走的残留",**两遍都这么判**。删掉一次,`catalog_appearance_during_classification_still_requires_discovery` 立刻红:它的 fixture `AppearingSrv` 前两次 `defs()` 返回空目录、第三次才返回工具,模拟的正是"一个工具在分类过程中才出现在目录里"——动态源会在两次观察之间发布新目录,而任何时刻被看到是 deferred 的工具都还没走过发现,所以 `before || after` 是**刻意的双采样**。三条推论:**(a)** `before`/`after` 这种名字在没有中间操作时天然读起来像残留,它要么配一句注释,要么就会被下一个读者删掉;**(b)** 修法不是删,是把理由写进代码——一段连作者两遍都读错的代码,缺的正是那句话;**(c)** 这是教训 11 的一个新形状:那条说"自己早前的调研笔记不算权威来源",这条说**自己刚做完的通读结论同样不算**——落地时被测试推翻,要当场改判并把判错的过程写进 plan(第七节),而不是把测试改成顺着结论。

128. 同样来自 Plan 136,一条清单转录的。**把一份清单搬进另一份文档时,按原清单的条目逐条勾掉,不要按数量对——数量相同是最容易骗过自己的一致性检查。**通读报告里 permissions 内部的重复是四条(`describe`/`describe_parts`、`remember_payload` 与 `escalation_remember_payload` 那对、会话缓存写入、`Rule` 前缀比较 + `parse_rule` 两分支);搬进 plan 第三节时我把最后一条**拆成了两条**,凑够"四处"就往下写——于是 `remember_payload` 那对被挤出清单,既没实现,也没进非目标。三条 fmt/clippy/test 全绿、plan 的 ✅ 节写完、提交也落了地,整条链路上没有一个环节会发现少了一项;是用户回头问"其他的都改了吗"、逐条回码核对才翻出来。判据:**(a)** 转录清单时保留原编号或原条目文字,拆分/合并要当场标注,不要让条数替你做核对;**(b)** 交付前按**原始来源**(不是 plan)再走一遍勾选——plan 已经是二手信息,这与教训 11 同源;**(c)** "都做完了吗"这个问题,答案只能来自逐条回码,不能来自读自己刚写的完成记录。

129. 来自 Plan 137(bypass 到底在信任什么)。**要收紧一道 gate 的某一层之前,先把"能走到这一层的输入有哪几种来路"列全,再对每一种问"这是谁的决定"——只有被判定方**自己**做的决定才是这一层该收紧的对象;不分来路地收紧,会把"补一个洞"做成"退役一个模式"。**bypass 层放行 bash 看起来只是一个布尔条件,但一条 bash 能走到那里只有三种来路:模型在这次调用里要了 `disable_sandbox`(A)、会话根本没有沙箱(关掉了,或平台不支持)(B)、用户配了 `auto_allow = false`(C)。原本三种一视同仁地放行。只有 A 是模型自己拆掉护栏,而 bypass 的语义是"我信任你要做的事",不是"我信任你先把护栏拆了"——所以收紧 A;B 是无沙箱主机上**每一条** bash 的来路,收紧它等于让这个模式在一整类环境里对 bash 失效;C 是用户两条配置互相矛盾(`auto_allow = false` 说"审批照旧"、bypass 说"别问"),而 bypass 被定义为赢家。**顺带一条**:同一个系统里"分类后放行"的判定必须统一成白名单(教训 8),但那条当时只覆盖了解析器那一半——`argv_is_dangerous` 是同一类判定的另一半,方向却是黑名单,于是"扩表"永远是一条追不完的路。正确的动作不是往表里加词,是换掉**放行的理由**(从"命令不在表里"换成"这次调用仍被 containment 兜着");表本身的局限则明写进模块头和 README,让"没有沙箱就没有命令级的网"成为一句写下来的话,而不是要读代码才发现的事。

130. 来自 2026-09-14 用户的一句话:「不需要考虑兼容性,要保持代码干净」。**这不是"可以偷懒"的许可,是"不许留半成品"的要求——两者在重构里长得很像,区别在于留下来的东西是给谁的。**kloop 没有外部使用者,兼容负担全是自找的;但"不考虑兼容"很容易被读成"改一半也行",所以判据要写死:**(a) 不留豁免名单。**收敛一处判定时配一张"这些暂时不管"的清单,就是把今天的欠账写成明天的制度,而且那张单子只会变长——要么补齐,要么这个收敛不该做(plan 138 的 `toolrow` 15 个内置工具展示,初稿就是这么写歪的,原打算让实现者"逐个裁决补一行还是登记为通用渲染")。**(b) 不留退路分支。**统一两个平台/两条 rail 时不为"保持原样"让一边留着旧实现,连测试钩子也一起统一(plan 139 的 `CommitFault::ReplaceTempName` 本来打算用 `#[cfg(all(test, unix))]` 按回原样,那是让统一只统一了一半)。**(c) 查清了就删,不双跑。**一段没人需要、也没人解释得清的代码,留着只会让下一个读者再查一遍(plan 141 的每秒磁盘轮询)。**(d) 两条路之间自己选干净的那条,别问。**只有会改变**运行时行为**或**用户可感知语义**的才值得停下来问;"哪种写法更好"是实现者的活(plan 140 初稿把 `..self.clone()` 挂成"问用户",没必要)。**唯一不算兼容包袱、必须保住的是可观测的对外契约**:provider 请求里工具数组的字节顺序(prompt cache)、磁盘 rollout 格式、原生协议 wire——这些不是兼容性,是正确性,教训 7 和 37 已经分别说过它们。

131. 来自 Plan 138(一个工具,一个地方)。**一张「派生 + 手写补丁」的清单,在它的派生源
被缩小的那一刻就漏了,而且不会有任何信号——所以派生只做对了一半的清单,比纯手写的更
危险:它看起来已经自动化了。**`reserved_names()`(外部 MCP 源不得占用的名字)当时写着
「derived from `tool_defs`, so it cannot drift from what is actually registered」——但那只
覆盖目录里的一半,另一半是一张手写的 surface 清单(`skill`/`workflow`/`enter_worktree`
/`cron_*`…)。plan 113 把 `run_program`/`stop_program` 从目录挪进 surface 尾巴时,**没人
去动那张手写清单**,于是这两个名字从两边同时掉了出去:一个 MCP server 可以注册名为
`run_program` 的工具,`merged_source_defs` 把它合进目录(同一个名字两份定义发给模型),
`find_source_slot` 也会把它认成 source。三周无人发现,直到本轮为收敛而写的一条完备性
测试(`for b in ALL { assert!(reserved.contains(b.name())) }`)当场撞红。判据:**(a) 注释
里写着「derived, so it cannot drift」的东西,要去数它派生了几分之几**;凡是 `derived ∪
hand_written` 的形状,漂移只会发生在手写那一半,而那一半正好没有任何守卫。**(b) 修法
不是往手写清单里补两个名字,是把派生源换成真正完备的那一个**,然后把手写的一半连同
为凑数搞出来的构造 hack(这里是"假装两个 shell 都可用"以便 `powershell` 进得了派生集)
一起删掉——补名字是让同一个洞在下一次搬家时重开。**(c) 收敛一组分散判定时,先写完备性
测试再动代码。**本轮的顺序恰好是对的:`Builtin::ALL` 立起来、往返测试和"每个变体都被
reserved"两条先跑,才轮到搬 `match`;那条测试不是收敛的产物,是收敛的第一个收益。
与教训 126 同族(编译器不会说话的缺陷要配一条能跑的扫描),这条补的是它的上游:**扫描
要扫的那份"全集",本身可能就不全。**

132. 来自 Plan 139(骨架抄了三遍和两遍)。**plan 里写死的 API 形状是二手信息(教训 11 的又一个形状):抽公共骨架之前,先用一个十几行的最小复现确认编译器接受那个签名——尤其是把"回调"抽成 `AsyncFnMut` 的那一类,它在 stable Rust 上有一个和借用无关的硬墙。**plan 139 第二节给的是 `drive_sse(resp, on_frame)`,`F: AsyncFnMut(SseFrame) -> Result<ControlFlow<()>, ProviderFailure>`,并预判"卡住的话就把 rail 状态收进 struct"。实际卡点完全不在那里:`AsyncFnMut` 的调用 future 是高阶的(`for<'a> CallRefFuture<'a>`),auto trait 泄漏对高阶类型失效,于是 `spawn_stream` 那条 `tokio::spawn` 的 future **证不出 `Send`**(报错指着 `&'0 StreamSink`,"for any lifetime `'0`… but implemented for some specific lifetime `'1`")。唯一的正面修法是 `for<'a> F::CallRefFuture<'a>: Send`,而 `CallRefFuture` 至今 unstable(`async_fn_traits`);最小复现还顺带暴露第二个坑——加上那条约束,编译器会把闭包的捕获推成 `'static`,连捕获一个局部 `u32` 都报 "does not live long enough"。三条可复用判据:**(a) 在 async Rust 里,"把循环体抽成回调"和"把循环抽成迭代器"不是两种风格,是两种能不能编译。**推(push,`drive(resp, |frame| …)`)要求一个高阶 async 闭包;拉(pull,`while let Some(frame) = frames.next().await?`)只要求一个普通 `&mut self` 方法,没有 HRTB,也没有 Send 推断问题。**撞上 "Send is not general enough" 时,第一反应应该是换方向而不是加约束**——顺带,拉取式还让 rail 里的 `continue`/`break` 原样活着,而闭包会把它们全变成 `return Ok(...)`。**(b) 抽骨架时,"什么时候停"这件事的粒度必须逐字对齐,它往往不是你以为的那一层。**三条 rail 都在**一个 chunk 的所有帧处理完之后**才收尾,而不是在终止帧那一刻——因为三条 rail 各自都靠"终止之后还能看到同一 chunk 里的下一帧"来 fail closed(`semantic event arrived after message_stop` / `after response terminal` / `SSE frame arrived after [DONE]`)。把 `stop()` 实现成"立刻不再交付",这三条检查会永远打不响,而且**所有测试照样全绿**(没有测试会构造那种 chunk 边界)。同族的还有 `parser.finish()`:它只该跑在读到 EOF 那条路上,主动停下之后的残留是我们自己不读了。**(c) 两个平台的清理动作瞄的是不是同一个对象,只有在被攻击的路径上才看得出来。**`discard_temp` 在 unix 上删的是**名字**(`unlinkat`)、在 windows 上删的是**句柄**(`delete_file_handle`);正常失败路径上两者等价(名字还绑着我们那个 fd),而 `ReplaceTempName` 故障注入恰恰把名字换成了别的文件——于是 unix 删掉冒名者、留下原件(原件已被 rename 解绑,无害),windows 删掉原件、**留下冒名者**。解法不是给 windows 补一套按名字删的 NT API(本机连 windows target 都没装,写了也没有编译器背书),而是让注入**把自己造出来的那个句柄留到清理**,两个平台各按自己的方式把两个文件都收掉。判据:一个"best effort 清理"在两个平台上写法不同,就要问一句"它们指的是同一个东西吗",而答案只在异常路径上才不一样。

133. 来自 Plan 140(那张字段表抄了七遍)。**给一个"几乎总是被 `Arc` 包着"的类型加 `Clone`,等于在每个调用点新开一条静默歧义:`arc.clone()` 克隆的是 Arc,不是里面的值——方法解析先在 `Arc<T>` 上找到 `Clone`,根本不会 deref 下去。**`Config` 本次 derive 了 `Clone`,而测试手里拿的全是 `Arc<Config>`(121 处 `ctx.cfg.test_clone()`)。把它们改成 `.clone()` 看起来是顺手清理旧路径,实际会把一半call site 变成"克隆句柄再改一个字段"——**要改字段的那一半有编译器兜底**(`Arc<T>` 没有 `DerefMut`),**只读比较的那一半没有**:`Arc::ptr_eq(&a.file_state, &b.file_state)` 会安静地永远为真。所以 `test_clone` 不是"旧路径没删干净",它是一个**不会被误读的名字**,比 121 处 `(*ctx.cfg).clone()` 干净。判据:一个类型的主要持有形式是 `Arc<T>` 时,它的 `Clone` 就该有一个区分得开的别名,或者干脆别 derive。同族的还有 `Rc<T>`、`Box<dyn T>` 上的 inherent 方法遮蔽。另外两条小的:**(a) plan 里的行号和"共几处"是写 plan 那天的快照,开工第一件事是拿 plan 给的那条特征串重 grep 一遍。**140 写"五份 fixture",实际 core 里有七份(`agent/tests.rs` 后加的两份 plan 没看到),`crates/cli`、`crates/server` 还有四份因为 `#[cfg(test)] mod testutil` 跨不过 crate 边界而收不进来——按 plan 的五处收完会留三份在原地,而验收那条 `grep -c … 从 5 变 1` 恰好还是过的。**(b) 同时跑两个 `cargo test`(比如前一个丢后台、又在前台起一个)会让共享 temp 目录的测试成片假红。**本次一口气红了 11 条(codemode / seatbelt / agent),单独跑每条都绿,全量单跑也全绿——因为 fixture 的 offload/sessions 目录是按 tag 而不是按进程分的。看到"一批测试同时红、且都涉及临时文件"时,先确认机器上只有一个 cargo test 在跑,再去读失败信息。

134. 来自 Plan 141(一个不睡觉的调度器)。**优化一个"每秒都在做"的动作之前,先问它是不是每个会话都该做——把一次昂贵操作做便宜,和让绝大多数调用者根本不做它,是两个数量级不同的答案,而后者通常还更短。**plan 141 摆了三条路(mtime 短路 / 拉长间隔 / 两者),我按它的建议选了短路,写了 `StoreFingerprint` + `StoreCache` + `STORE_SETTLE` 约 60 行,把每秒的 flock+read+parse 降成每秒一次 `stat`。用户一句「代价这么大」问回来,重算:短路省的是 ~1.5 秒 CPU/天,换的是 60 行代码加一个需要自己证明正确性的静置窗口。**三条路都没选对**——正确的问题是用户的第二句:「如果没有 schedule,是不是就没有这个代价?」答案是当时**没有**:轮询条件写的是 `self.store.is_some()`,而 `startup.rs` 对每个非 `--mock` 启动都构造 store,于是一个从没建过 scheduled job、磁盘上那个 json 根本不存在的会话也整天每秒去看一次。改成"本会话确实持有 durable job 才轮询",绝大多数会话的这项开销**降到零**,而且净删代码。判据:**看到一段周期性开销,先查它的触发条件是不是"这个功能被配置了"而不是"这个功能正在被用"**——前者几乎总是写错的那一个,而且它在测试和 review 里都不显眼,因为功能开着的时候行为完全正确。**(b) 一个周期性间隔要能说出它的上界从哪来,说不出就是猜的。**原来那 1 秒没有注释、没有来历(plan 抱怨的正是这个);新的 15 秒有:`requires_missed_confirmation` 的 60 秒——durable 一次性 job 迟到 ≥ 60 秒才会被判成 missed、才要回头问用户确认,所以间隔只要明显小于 60 秒就没有用户可感知的出口,而 cron 的分辨率本来就是分钟。**(c) plan 58 那句「worker 每秒重读 durable store」是实现描述,不是契约。**同一段里「claim 在跨进程锁内线性化,只投递一次」才是契约,它靠 flock + `transaction_if_changed`,与轮询间隔无关。读旧 plan 时要把"它当时怎么做的"和"它保证了什么"分开,否则会把实现细节当成不能动的地基。**(d) 指纹短路的漏检不会自愈。**plan 给的 mtime 方案写着"同一秒内的两次写会漏掉一次,但下一次轮询会补上"——不会:mtime 没变,以后每一次轮询都继续短路,那次写永久丢失。任何 `if fingerprint == last { skip }` 都有这个形状,而基于时间戳的指纹在"高频写 + 秒级粒度"下最容易撞;要么能证明漏检不可能(比如加一个静置窗口),要么不该短路。这一条这次没用上,但下次遇到指纹缓存仍然成立。另外两条关于 cron 扫描的:**(e) 把逐分钟扫描改成按字段跳跃,真正的风险是跳过,不是死循环。**plan 只提醒「别把 DST 边界变成无限循环」,而跳跃的隐含前提是「本地时间与 UTC 同步前进」——DST 偏移并不总是整小时(Australia/Lord_Howe 的 DST 只偏移 **30 分钟**),于是一个按本地分钟算出来的跳跃会静默跨过一个本该匹配的分钟,且**所有既有测试照样全绿**(它们只覆盖整小时的 America/New_York)。修法是让 UTC offset 当跳跃的有效性守卫:跳到目标后 offset 变了就把步长**折半**重试,直到落回同一 offset 或退化成 +1 分钟。别直接退化成逐分钟——一次「跳到下月 1 号」的跳跃落在异常侧就会把一个月变成 4 万次迭代,折半只花十几次查询就能把转换点夹出来。**(f) `local_parts` 那个 `.ok()?` 保护的不是歧义,是范围。**从 UTC 时间戳转本地时间**永远单值**(歧义只发生在 local → timestamp 方向),所以 DST fold 里「1:30 触发两次」是**在 UTC 轴上逐格前进**的副产品,不是特判出来的。任何「算出目标本地时间再转回 UTC」的跳跃实现都会把第二次弄丢,而 `timezone_scan_handles_dst_gap_and_fold` 会当场变红——这是那条测试真正锁住的东西,值得在动 `next_after` 之前先读懂它。


135. 来自 Plan 142(那六个长家伙)。**一条 plan 里"建议的做法"和"验收的硬指标"可能互相矛盾,遇到时按指标算账,别按建议照做。**142 第三节对 `turn_rounds`(547 行)写着"只做两件事,**不要**试图重写循环",第六节的验收却是"降到 150 行以下,没有例外可讲"。照第三节做完是 427 行——建议是写 plan 时目测的,指标是写 plan 时算过的。**判据:动手前把建议的两三步各自能减多少行加起来,对一遍验收线;对不上就说明建议没找到长度的真正来源。**`turn_rounds` 的长度不在那两段分支里,在**十来个跨轮局部**(`active_attempt` / `truncated_prefix` / `item_seq` / 三个计数器 / `produced_text` ……)和**每个退出点各拼一遍 `Ending` 的四个字段**:不把状态收进一个 struct,任何一段都抽不出去(抽出去就要传十个 `&mut`)。同一副药 142 自己给 `ui_loop` 开了(`UiState`),只是没意识到 `turn_rounds` 是同一个病。**(b) 长函数拆到哪一步算够,看的是"新增一种情况时编译器会不会点名",不是行数。**`apply_core` 原先一个 `match` 同时摊 `Event` 和 `Item` 两层模式(`Event::ItemStarted { item: Item::AssistantMessage { .. } }`),新增一种 item 时编译器不会点名;拆成外层按 `Event`、内层按 `Item` 穷尽之后会。行数只是这件事的副作用。**(c) 把"下一步做什么"做成返回值,散落的 `break`/`continue` 就能收口。**`turn_rounds` 二十处 `continue` / `break 'turn Ending {...}` 收成 `RoundStep::{Retry,Stop}`,循环里只剩四处;`ui_loop` 七处 `break Ok(())` 收成 `ControlFlow<()>` 的一处。这不是风格偏好——退出点越多,"每个退出点都要记得做 X"的约定就越容易漏,而 `turn_rounds` 那条 X(早退不能把 `final_text` 写成空串)已经漏过一次。**(d) 教训 1 的 Send 盲区没有在这次出现,原因值得记:抽出来的 async fn 都在递归环外。**`execute_tool` 的类型擦除本来就在环上(execute_tool → run_agent → run_turn → dispatch_tools → execute_tool),`Turn::settle_sample` / `run_gated` 这些都在环外,rustc 一次都没卡住,没加过一个 `Box::pin`。下次再抽 async fn,先看它在不在那个环上:在环上才需要担心。**(e) 重构提交别和别的 cargo 进程抢 target 锁。**这次有一次 `cargo test --workspace` 报 101,原因是它跑到一半时另一条命令 `cargo build` 改了源码并抢 build 目录锁;单独重跑就绿。后台跑测试期间不要再动仓库文件或跑 cargo,否则拿到的退出码不作数。


136. 来自 Plan 143(目录藏起来了,门上没人查)。**当一道门的职责是"拒绝构建器没发出去的
东西",就把门定义成构建器的补集,别在门上把条件再写一遍——后者看起来也是"读同一张表",
其实是第二张表,只不过从一串名字换成了一段 `match`。**143 第三节给的做法是把
`reject_unavailable` 里那五个手写的 `task_*` 名字换成 `matches!(Builtin::gate(), Depth0)`;
只做 `Depth0` 时这两种写法差别不大,一旦把 `Surface` 也收进来(用户拍板"一起"),门就要
自己再判一次 depth + `cfg.surface` + `shell_programs`,而这三个条件正是 `in_catalog` /
`in_surface` 已经在判的。改成 `if in_catalog(..) || (depth == 0 && in_surface(..)) { return
None }`、`gate()` 只用来回答"为什么没提供",两个构建器一个字没动,漂移在类型上就不可能
发生。判据:**看到"A 决定发什么、B 决定拒什么",先问 B 能不能直接写成 `!A`;能的话,B 里
就不该出现任何一个 A 的条件。**剩下那部分(给出理由的 `match`)只影响措辞,写错了是句子
难看,不是安全洞。同族的还有教训 131 的"derived ∪ hand_written",这条是它的正面解法。

**(b) 门的价值不在于"拒绝",在于"在哪一步拒绝";执行器里那道一模一样的守卫不能算数。**
本次之前,`enter_plan_mode` / `cron_*` / `enter_worktree` / `workflow` 四处执行器各自都写着
depth + surface 的守卫(三种不同措辞),所以"子 agent 调 cron_create 会被拒"这句话是真的
——但它被拒的位置在 **pre-tool hook 跑完、权限弹窗问完之后**。`reject_unavailable` 的文档
注释早就写明了这一点("Rejected before hooks, the permission gate or the registry handler
can observe it"),只是没人把它和那四处守卫对上。判据:**评估"这个洞已经有别的地方挡了吗"
时,要看的不是"挡没挡住",是"挡在第几步"**;一个跑在 hook 之后的守卫,对"这个调用不该被
任何人观察到"这类要求是零分。这四处守卫本次全部保留(它们还伺候直接调用者,`scheduler.rs`
那道另外管着门不知道的条件),但注释里点明了它们现在是第二道。

**(c) 一份"全默认关"的测试 fixture,会在加门的那天集体变红,而在那之前一直在演不可能
发生的会话。**`TestConfig` 的 `surface` 原先是 `Default::default()`(六个能力全关),而
codemode / plan_mode / question / background_executions 的 44 条测试都在调只有开着的前端才
会发出去的工具——门一上全红。**正确的修法是让 fixture 说实话,不是给门开豁免**(教训
130(a)):fixture 模拟的是"前端",测试想要的那个前端是全功能的,要测"这个能力没开"的用
`with_surface` 明说。判据:**一个 fixture 字段如果所有测试都不管它,它的默认值就是在替
它们做一个没人检查过的断言**;当这个字段后来变成一道门的输入,那个断言会一次性全部到期。
反过来看,44 条红是这次改动最有用的信号——它们量化了"目录不发但执行器照跑"这个洞的
实际覆盖面。

**(d) 子 agent 的报错该说 depth,不该说它改不了的那个条件。**`Config::subagent_from` 把
`surface` 重置成全关,于是一个子 agent 调 `cron_create` 时,"depth > 0"和"前端没开"同时
成立,门先判哪个决定了它看到哪句话。选 depth:前端有没有开是它父亲那边的事,它既看不见
也改不了,拿这个回答等于把它指向一条走不通的路。判据:同一次拒绝有多个成立的原因时,
报**调用者能据以改变行为的那一个**。

**(e) `cargo test --workspace` 的"卡住"多半是在编译,不是在跑。**本次前后有三次以为撞上
死锁(400 秒没输出),实际是 workspace 里 tui_pty / real_agent_program_workflow 那批集成
测试的**冷编译**加上 libtest 管道输出的块缓冲;`kloop-core --lib` 单跑 13 秒、全量 33 个
target 全绿。判据:怀疑测试挂死之前,先看日志最后一行是 `Running tests/xxx` 还是
`Compiling`,再用 `--list` 的全集 diff 一遍真正没报告的那条——凭 `tail` 看不出区别,因为
输出是块缓冲的。

137. 来自 Plan 144(一个重定向 token,把整条脚本拖下水)。**给一条降级路径补功能之前,先问
能不能让输入不落到这条路上——降级路径体验再好,也好不过不走它。**plan 135 的正文里白纸黑字
写着「把它变成 opaque 的是末尾的 `2>&1`」,然后去修「opaque 脚本记不住」(补上逐字规则、
再补上 project 级),没有去修「它为什么是 opaque」。三周后的账单是:一份 `permissions.json`
里 38 条逐字规则、13.2 KB、**互不相同**,也就是一条都没有第二次命中过,而同一份文件里
`bash(go test *)` 早就躺着。判据:**plan 里写下了根因却没动它,那句话就是下一个 plan 的
题目**;写 plan 时把它标成非目标,至少要说清"为什么现在不修",而不是顺手带过。

**(b) 「记得住」和「记了有用」是两件事:一个 key 只有在下一次同样的意图下还会长成同一个
样子,才算记忆。**逐字命令是"写得下来"的最窄形式,plan 135 因此选了它——但真实的命令里
带着这一次特有的东西(`-run` 的测试名正则、这次要跑的包列表、`tail -3` 里的 3),所以下一
次同样的意图必然产生另一个 key。这和教训 125(c)「记忆的键要包含这次同意里所有会变的条件」
是同一枚硬币:键**漏掉**会变的条件会误放行,键**包含**只有这一次成立的条件则等于没记。
判据:落一条持久规则前,拿"下周同样的活"在脑子里生成一遍命令,看 key 变不变。**plan 145
(2026-09-15)据此把 plan 135 的 project 档撤了**:用户问的是「能判断是逐字规则吗」——能,
而且两端都确定(`remember_payload` 的 opaque 分支是唯一产地,`Rule::BashScript` 是唯一形态);
判不了的是"它以后会不会命中"。**能判形态、判不了价值的时候,不该用磁盘去赌**:逐字记忆退回
会话级,`p` 不再对 opaque 脚本上菜单,解析器也不再认识 `bash_script(...)`。

**(c) 一个 bug 活得够久,连测试 fixture 都会替它作证。**plan 135 的三条 opaque 测试用例
(`cd sub && go test … 2>&1`、`… 2>&1 | tail -15`、`cat a.txt | tee b.txt 2>&1`)**全部**
靠这个 `2>&1` 才 opaque,本轮全红,要换成真的写重定向才继续测得到原来的行为。这不是测试
写错了,是当时对"opaque 脚本长什么样"的直觉本身就是按 bug 塑造的。判据:改一个分类器的
边界时,先 grep 既有测试里走这条分支的样例,问一句"它们是不是全都靠我正要拿掉的那个原因
才走到这里";如果是,说明这条分支的真实覆盖面从来没有人量过。

**(d) 放宽解析不等于放宽权限,常常正好相反。**deny 规则匹配、`argv_is_dangerous`、逐参数
的敏感路径检查——这些层**只在 `Commands` 分支上跑**,输入"看不懂"的时候它们一个都不工作。
所以把一类输入从 Opaque 拉回可解析,是让这些层重新开始工作:`rm -rf build > /dev/null` 本
次从"bypass 模式下弹窗问人"变成"`bash(rm *)` 直接拒、一个人都不问",而这条正是 plan 137
当年打补丁的那个形状。判据:审"让解析器更宽容"的改动时,先列一遍哪些层只在可解析分支上
生效;真正要守的不是"少解析一点更安全",是 **argv 的完整性**——本次的放行判据因此写成
「这个重定向会不会产生 argv 看不见的读或写」,而不是「它看起来危不危险」。

**(e) 语法树的形状不能当判据,操作符文本才能。**`foo > 1`(写一个名叫 `1` 的文件)和
`2>&1`(把 stderr 接到 stdout)在 tree-sitter-bash 里解析出**同一个**
`(file_redirect … destination: (number))`;`&>/dev/null` 与 `cat < in.txt` 也都是
`destination: (word)`。分辨它们唯一的位置是那个匿名 token(`>` / `>&` / `<`),而匿名节点的
`kind()` 就是它自己的文本。同族的判据:任何"按 CST 节点类型白名单放行"的走法,遇到**一个
节点类型承载多种语义**时必须下沉到 token 文本,否则白名单看起来很严,实际按语义是漏的。

138. 来自 Plan 146(一个把自己名字说了两遍的目录)。**改目录名的风险不在 `git grep` 数得出来的那堆文档路径,在那几处被程序读的路径常量——它们数量少、藏得深,而且一律沉默地失败。**本次 470 处引用里绝大多数是文档(改错了只是链接坏),真正会让 CI 变红或悄悄失效的只有四处:`.gitignore`(不改就把 207G `target/` 抖进 `git status`)、CI 的 `working-directory` 与 rust-cache 的 `workspaces` key(后者不报错,只是从此永远不命中缓存)、`verify.py` 的 `KLOOP_WORKSPACE`,以及 `static-evidence.jsonl` 里 54 条 `location`——那不是死文本,`verify_repo_location` 会逐条 open 文件**并校验行号落在文件范围内**。判据:改任何路径形状之前,先把引用按"谁在读"分成**程序读**和**人读**两堆,程序读的那堆逐个确认;`git grep` 的计数只描述后一堆的规模,完全不描述前一堆的风险。附带一条:批量替换前先把**同形非目标**排干净——本次 `kloop/` 有三种(git 分支名 `kloop/worktree/`、User-Agent `kloop/0.1`、app 仓自己的 `kloop/` 目录),盲 sed 会把它们一起改掉,而这三种改错**没有任何东西会报错**。

139. 来自 Plan 147(一道在第一个"不"上就停下的门)。**一条 fail-fast 的断言红了,它后面的所有检查就等于不存在——而在 CI 日志里,"红了"和"从没跑过"长得一模一样。**`verify.py` 的 `require` 一红就抛;Plan 52 那条从 2026-08-19(plan 92)起就红,于是 Plan 56/57/58 native、scripted provider、sensitive information 将近四周没被执行过一次。修掉第一条之后第二条(plan 56 的 worktree 路径,2026-08-31 回退留下的)立刻露出来,它同样在那四周里无人可见。判据:遇到一道长期红的门,先问**它后面还有几级**;把第一条修绿不是终点,是开始逐级解冻,必须一路重跑到真正的绿为止,别把"那条修好了"当成"这道门是通的"。附带一条工具:报错只说"drift"而断言是一条 39 分句的 `and` 链时,用 `ast` 取出该 `require` 的每个 operand 单独 eval,比人眼二分快一个数量级。

140. 来自 Plan 147(同上)。**给参考实现做的 fixture,凡是有意偏离参考值的地方,理由必须写在断言旁边——否则下一个人把它"修"回去是完全合理的动作。**本次三处漂移全部是实现侧有据可查的决定(plan 92 给 `run_agent` 加 `model`、plan 106/108 把 `max_rounds` 移出 schema、plan 113 默认关掉 program surface、2026-08-31 把托管 worktree 搬回 `.kloop/`),但 `verify.py` 里只有一串裸字面量,没有一个字说明它们该是什么、为什么。更危险的是同一个仓库里 `fixtures/normalized/` 保留的**正是** cc 的字面值(`.claude/worktrees/`)——那是 cc 的真实录制,本来就不该动;两者摆在一起,不写注释就等于给后人埋了一个"看起来像漏改"的陷阱。判据:parity fixture 里每一处"我们和参考不一样"都要带一句出处(哪个 plan、哪天、为什么),这段注释不是装饰,是把"这是有意偏离而非漏改"钉在唯一会被读到的地方。

141. 来自 Plan 148(降级的发现,不该躺在"排除"堆里)。**一份 prompt 里两句话各自都对、放在一起却只有一个解时,模型每次都会走那个解——而这种矛盾读起来不像 bug,像两条各自合理的要求。**`code-review` skill 一处写「downgraded … **Report it at its true severity**」(=进正文),另两处写「The report ends with the **downgraded and excluded** ones」(=进尾巴);两条都遵守的唯一写法就是尾巴上一节 "降级 / 排除"。代价不是排版:用户那份报告里第一条是真缺陷(改动写的文档与代码矛盾,skill 自己的 `## Not findings` 明确把这算 finding),它被放在另外 8 条"不是缺陷"中间,而**降级项是要动手的、排除项是证明覆盖过的**,两种读法混一节,前者必然被后者稀释。两条可复用判据:**(a) 契约类 prompt 每加一条"报告长什么样"的指令,回头核一遍同一件事在别处是怎么说的**——本片的矛盾是分三次(plan 119 定裁决表、后续几次补报告结构)攒出来的,每次单看都没问题。**(b) 拆开的时候要同时堵住退化路径**:光说"降级进正文"不够,得写明"没人需要动手的,裁决本来就是 excluded",否则"降级"会变成"排除"的软说法,合并只是换个地方继续发生。

142. 来自 Plan 149(二十一次抽查,没有一次整屏)。**规范化一个"字段 + 填充到固定宽度"的行时,只替换那个字段是不够的——填充会把字段的长度变化吃掉,两行看起来都被规范化了,却仍然不相等。**TUI 的 turn-end 横线是 `── Worked for {elapsed} ` 加 `─` 填满整行:`0s` 和 `10s` 差一个字符,于是差一个 `─`。把数字换成 `<elapsed>` 之后两行依旧不同,基线照样每跑必红,而失败信息只会显示一堆几乎一样的横线,很难看出差在哪。正解是**按这行原本占的宽度整行重建**(`line.chars().count()` 就是那个宽度,因为填充本来就把它钉死了)。判据:给快照/基线做规范化时,先把每个不稳定字段所在的行分成两类——**自由长度的行**(替换字段即可)和**被填充到固定宽度的行**(必须重建整行);右对齐、居中、用字符填满剩余宽度的状态条/分隔线/表格行全属后者。更一般的一条:规范化的正确性判据不是"不稳定的东西被替换掉了",是"两个合法取值经过规范化后逐字相同"——写完随手拿两个极端取值(最短的和最长的)对拍一次,一个单测的事。

143. 来自 Plan 154(一条结果有上限,一轮结果没有)。**给一个"抄了形态没抄参数"的机制补参数时,先把每个参考的那一处都读到,再决定要不要比参考更聪明——本次我提的"按成本分档"三个参考里一个都没有,而我以为的分档先例(grok)分的是另一回事。**plan 只给了 cc 的统一 10,我据此提议纯读 10 / 进程 4 / 起 agent 类单独一档,理由是"一个只读 bash 比一个 read_file 贵一个量级"。用户只回了「看参考项目」,四个参考读下来:cc 和 deepseek-harness 都是**一个数管所有工具**(都是 10),cc 的 `AgentTool.isConcurrencySafe()` 返回 `true`、**子 agent 和 `Read` 共用同一个 10**;codex 根本没有批上限;grok 确实分档,但分的是"少数**单次调用**极贵的工具各自一个名额"(image_gen 8 / video_gen 4),而且不是排队是**拒绝**(前 K 个跑,尾部回 error tool_result 告诉模型下一步最多几个)——那是一个和"按成本分档限流"不同的机制,kloop 也没有那量级的工具。三条可复用判据:**(a) "这个参考里是 X" 只有在你读到那一处代码时才成立,plan 里的转述是二手信息(教训 11 的又一个形状);而"所有参考都没有 Y"必须逐个确认,不能从"plan 没提"推。**本次 plan 只写了 cc 一家的 10,我把"plan 没说要分档"读成了"没人想过分档",实际是四家都想过并且都选了不分。**(b) 一个参数的正确单位往往藏在另一个参数的比值里。**轮预算取多少,我本来准备按上下文窗口比例算;cc 给的是 `MAX_TOOL_RESULTS_PER_MESSAGE_CHARS` 200 000 对 `DEFAULT_MAX_RESULT_SIZE_CHARS` 50 000 = **4:1**,比值是可移植的,绝对值不是(kloop 单条 cap 是 32 000)。**(c) 参考实现里有一半复杂度是它自己位置造成的,别连位置一起抄。**cc 的轮预算跑在**组请求时**,同一条结果每轮重算,所以必须用 `seenIds`/`replacements` 把决定冻结、还要写进 transcript 以便 resume 重放,否则掉 prompt cache;kloop 的 spill 在 `History::record` 当场落盘、一次写死,天然稳定,那套状态机整个不需要。**判据:抄一个机制之前先问它在对方的流水线上站在哪一格,你站的那一格是不是同一格。**附带一条与 plan 本身有关的:**(d) plan 写的"有两处要设防"可能是把"两个调用点"当成了"两个写入点"。**154 说轮预算要在 `agent.rs` 的 `dispatch_round` 和 `dispatch_structured_tools` 两处设防,实际后者只**返回**结果,生产里把工具结果写进 history 的地方只有一处 `history.record(Message::tool_results(...))`。把预算放在那一处,两条路天然覆盖;沿着 plan 的字面做会写出两段一样的代码,还会漏掉将来的第三条路。grep 一次 `Message::tool_results` 就能看出来——**"有几个地方会做这件事"要按写入点数,不按调用点数。****(e) 照抄一条"选最大的换掉"的贪心时,先算一遍参考实现的两个阈值比值——它可能正是那条贪心不需要下界的原因,而你的比值给不起。**cc 的单条阈值 50 000 对预览 2 000 差 25 倍,小结果根本进不了 spill 那条路,所以 `selectFreshToReplace` 选完直接 persist、不比长度;kloop 的 32 000 对 preview(head 1500 + tail 500)+ 指针那段话约 2 300,只差十几倍,于是"一轮 80 条 1800 字符"会被贪心一路换成 80 个指针、总量从 144 000 涨到二十万——**替换式的瘦身在被替换物小于替换物时会反向工作,而这种输入完全正常**(一轮很多条中等结果)。补法是每次替换后比一次长度,不划算就撤销并停手(降序遍历保证后面只会更不划算)。判据:任何"用摘要/指针/占位符换掉原物"的优化都要有一条下界,而下界是不是必需,取决于**原物尺寸分布与替换物固定开销的比值**,不取决于那条贪心抄得对不对。

144. 来自 Plan 154 收尾的一次问答(该不该抬 `READ_CONTENT_CHARS`)。**判断一个面向模型的常量该不该动,唯一有效的证据是它在真实会话里咬到几次;而这个数就躺在本机 rollout 里,量它比论证它便宜得多。**本次我先按"kloop 自己 37% 的 `.rs` 文件超过 30 000 字符"断定读上限偏小——**文件大小的分布不是行为的分布**,模型 95.7% 的读取自己只要 150 行,真被字符预算咬到的是 1.5%。工具已经落成 `scripts/tool-usage.py`(把 `tool_use`/`tool_result` 按 id 配对,输出结果尺寸分布、参数出现频率、重复率、marker 命中)。**同一份数据我连读错三次,三个坑都是通用的**:**(a) 按常量变更的日期把语料切开。**不切就是拿旧常量的会话在评新常量——本次 141 份 rollout 横跨 7 000 和 30 000 两个时代,不切的话 7 000 时代的 593 次截断会被算进 30 000 的账上。分界线可以靠提示语措辞的变化认出来(旧 `[read output truncated; …]` / 新 `[showing lines A-B of C; …]`),没有措辞差别时用 git log 找那次提交。**(b) "参数没给"和"参数给了但等于零"是两回事。**`limit: 0` 在 read_file 里就是"按预算给全部",只判 `"limit" not in input` 漏掉了三分之二的整文件读(11 → 47)。**(c) 一个"看起来像命中"的标记通常是两种情况的并集,要用第二个条件把它们分开。**带续读提示既可能是上限在咬,也可能是模型自己要了个窗口而文件还有更多;"要了 200 行只拿到 150 行"既可能是预算截短,也可能是文件到头了。**两个条件同时成立才算数**(拿到的行数 < 要的行数 **且** 结果自己说还有更多),少一个 and,同一份语料给出 32.4% 而不是 0.7%。更一般地:**任何"命中率"在报出去之前,先问它的分母里混了几种不同的事。****(d) 结论要带语料的偏斜一起报。**本次 1 665/1 691 次来自同一个项目桶、一个模型、一类任务,而且整份语料只有 8 次写操作——所以它能否掉"抬读上限",但**不能**用来判断 plan 155 的编辑入场费,那条的前提在这份数据里根本没有样本。脚本会主动打印项目桶分布并在单桶占九成以上时标 ⚠,就是为了让这一步跑不掉。最后一条与结论本身有关:**量完之后要顺着数据看它真正指向哪里**——同一份数据里读上限只咬 1.5%,而同一目标的重复读占 70%(单文件最多 25 次),往返花在重复上不在分页上,该做的是 plan 151 而不是抬上限。

145. 来自 Plan 151(模型在原地打转,没有人发现)。**一个「每 N 次提醒一次」的规则有两个量,而它们差一个数量级:触发条件命中几次,和提醒真正响几次。plan 的验收写的是前者,要核的是后者。**本 plan 的验收原文让我「复算一遍,提醒的触发次数应当落在 234 次这个量级」。234 是**重叠次数**;按 3/5/8 的门槛数下来提醒只响 **15** 次,带上原方案的「用户消息清零」更是只有 **7** 次。照字面核对会看到 15,然后得出「判定又漂了」的**反向**错误结论。把周期算进去之后还顺带看见两件事:(a) 172 条重叠序列的长度分布是 1 次 130 条 / 2 次 28 条 / 3 次 11 条 / 4 次 2 条 / 7 次 1 条,**3/5/8 里第 5 档只响过 1 次、第 8 档一次没响**——三个常量三条边界测试,换来的行为等于一个常量;(b)「新用户消息清零」这一条把信号砍掉一半(234→183、15→7),而它推不出来:判定问的是「行还在不在上下文里」,用户发一条消息**不会把工具结果换走**。压缩清零和文件变了清零都能从那句话推出来,这一条不能——**一个从判定推不出来的清零规则,通常是把礼貌当成了正确性**,尤其当用户自己的风格是短句增量澄清时(语料里两条用户消息之间的 read_file 中位数是 **0**)。量法已经落进 `scripts/tool-usage.py --overlap` 的 `report_advisory`,重叠和提醒两栏分开打。

146. 来自 Plan 151 第一件的实现。两条。**(a) plan 说「要挂在会话级」的时候,先找现成的会话级容器,它的寿命可能恰好就是要的那个。**plan 的「坑」第一条指示把重读计数「挂在 `agent` 侧并通过 ctx 借用」,而 `FileState` 已经是会话级、`subagent_from` 给子 agent 一份新的、进 worktree 也给新的、从不持久化——「按 agent 分别计数」这条验收因此**一行代码都不用写**,是既有约束的推论。新起一套跟踪会白白把这三条性质重建一遍(还会漏掉一条)。**(b) 清零的触发条件,盯状态别盯工具名。**plan 写的是「`edit_file`/`write_file`/`notebook_edit` 落盘之后清掉该文件的区间」。可是语料里 `edit_file` **零次**、`write_file` **5 次**——改文件几乎都走 `bash` 的 sed/heredoc,盯工具名会漏掉绝大多数写。改成盯 `FileVersion` 变了,bash、别的进程、乃至 git checkout 全都自动算,代码还更短。一般形态:**当一个规则的正确性依赖「谁改的」,而系统里能改的路径不止你列出来的那几条时,改成依赖「改没改」。**

147. 来自 Plan 151 第二件(每工具 cooperative 超时)。**"协作式取消"在 TS 和 Rust 里不是同一件事,照抄一个 TS 参考的措辞会得到一个对主目标无效的实现。**plan 照 deepseek-harness 写的是"到点触发 cancel,等取消 settle 之后再报错——**不是**到点就撕掉 future"。前半句对,后半句在 Rust 里是错的,原因有二:(a) **kloop 的 `ToolSource::call` 根本没有 cancel token 参数**,而外部 source 正是 plan 第一节点名的那个洞——只取消不丢,挂住的 MCP server 一样停不下来,整个机制对它的主要用例**完全无效**;(b) 在 Rust 里**丢掉 future 本身就是取消**,`Drop` 会把 in-flight 请求解开——这是 TS 那边做不到的事,所以 dsh 的文档只能停在"工具必须遵循 signal"。正解是两段:**先取消并等**(会看 token 的工具自己停稳,进程杀掉、临时文件删掉、锁放掉,这半段是 plan 的原意),**等不到再丢**(settle 窗口按 budget 取 min,5s 封顶)。一般形态:**参考项目给的是语义,不是实现;移植之前先问"这个语义在目标语言里靠什么机制成立",两边的机制不同时,照抄措辞会把可行的那一半也丢掉。**另外两条同批的:**(a) 超时该罩住哪一段,要按"这段时间是谁在花"来划,不是按函数边界。**第一版把计时挂在 `run_gated` 外面,而 `run_gated` 里包含**权限审批**——一条 `ask` 规则下等人 90 秒的 `read_file` 会被 60s 的预算砍成 timeout。而且这不是假想:本机语料里最慢的调用就是审批等待(`skill` 3 304s、`write_file` 211s)。挪到 `execute_tool` 外面即可。**(b) 从 rollout 量工具耗时,必须先把同批并发的调用拆出去。**一轮里并发的调用共用一条结果 message 的时间戳(= 批里最慢那个),不拆的话 `grep` 的最大耗时读出来是 **6 450 秒**(和同轮 bash 一模一样);只看"整轮只有它一个"的 742 次,`grep` 最大 4.65s、`read_file` 0.03s。和教训 144(c) 是同一个毛病的另一副面孔:**一个数在报出去之前,先问它的分母里混了几种不同的事。**

148. 来自 Plan 156(三件小事)。两条都是关于**"照 plan 写的话去做,做出来的东西管不管用"**,而且都只能靠自己复核一遍才发现。**(a) 一条"给模型的建议"必须自己走一遍才算数:建议照做之后,那个拒绝条件得真的解开。**plan 第三件要把 edit 的拒绝信息改成"`old_string` 在第 N 行附近,先 `read_file(path, offset=N-20, limit=60)`",同时白纸黑字写着"资格判定本身不动"。可资格要的是 `is_complete()`——`recompute_complete` 只认"合并后是一条从 0 覆盖到 total 的区间";读 old_string 周围那 60 行,覆盖率还是残的,模型照做、重试、撞上一模一样的那句话,**比原来还多花一轮**。`limit` 同理:给了就把这次读截在半路。改成报"第一行还没读过的行"当 offset、不给 limit,往下交给 `read_file` 自己的续读提示接力。**判据:错误信息里每出现一句祈使句,就要有一条测试断言"照做之后那件事成功了",而不只是断言这句话出现过。**本轮那条测试的最后一段就是干这个的,它比前面两段整对象断言更重要。**(b) "没有任何测试守着"这句话,和"有一条测试点名断言了这个值"是两件事,plan 里前者常常是后者的误写。**plan 第二件说 sandbox 的 deny 配对"只靠 startup.rs 里手写的两行,没有任何测试守着",并让我用"删掉那行,测试必须红"来验收。实际 `sandbox_denies_private_state_tree_reads_and_writes` 早就在,删掉那行它就红——**验收第 2 条在动手前就已经满足**。真正的洞是它点名断言 `private_state_root` **这一个路径**:将来加第二条 read deny,它一声不吭。所以补的是普遍不变量(每个 `denied_read_paths` 条目都要有覆盖它的 `denied_write_paths` 祖先)。一般形态:**"有没有测试"要按不变量问,不按文件问——一条断言具体值的测试守住的是那个值,不是那条规则。**

149. 来自 Plan 156 第四件(图片按像素降采样)。**一条"照抄参考项目"的结论,在动手前必须先
   去查那个被所有参考共同假设的外部契约——五家一致不等于五家都对,也不等于它们对的那件事
   就是你要解决的问题。**五个参考(cc/grok/codex/codewhale/dsh)在客户端降采样这件事上形状
   高度一致,我据此写好了推荐;按仓库纪律去拉官方 vision 文档,两个数当场改了设计:
   **(a) 超限的图 API 自己会降采样、不是拒绝**(高分辨率档长边 2576 px / 4784 visual
   token,patch 是 **28×28**——codex 代码里的 32×32 是别家的数)。这一条把整件事的**理由**
   换掉了:客户端降采样**省不到 token**,token 账服务端已经封顶;它省的是**请求字节**,而
   那条才是真痛点,因为 kloop 每轮重发整段历史。理由错了不影响"做不做",但会让常量取错
   ——按省 token 去想,会把长边压到远低于 2576,白丢清晰度。**(b) 单图上限是 10 MB
   base64(Claude API 直连)/ 5 MB(Bedrock、Google Cloud)**,不是我先前断言的"kloop 的
   5 MiB raw 已经越界"。我差点把一个不存在的 bug 写进提交信息。真正把这件事从"省钱"变成
   **正确性**的,是文档里两条没有任何参考项目在注释里写出来的规则:单图 8000×8000 直接拒,
   以及**一个请求里超过 20 个 image block 时对所有图套用更严的逐图尺寸限制**,官方给的办法
   就是"每张图两边都不超过 2000 px"——cc 和 grok 的 `2000` 这才有了出处,而在此之前它看起来
   只是一个品味数字。一般形态:**参考项目告诉你形状,规范告诉你常量和理由;只读前者会得到
   一个形状对、数字和动机都可能错的实现。**同批的第三条:**"引入新依赖"的成本要查 Cargo.lock
   再报,别按 crate 名估。**我把 `image` 说成"新引一个解码器、规模不再是小",实际它早就在
   树里(`arboard` 的依赖),这次只是补 jpeg/gif/webp 三个 feature——估高了成本,差点把一件
   该做的事劝退。

150. 来自 Plan 155(改大文件的一行,先付六次读)。**"放宽一条约束"有两种走法:把粒度**缩小**
   (整文件 → 你读过的那一段),和把要求**换掉**(读过全文 → 读过一次)。plan 设计的是前者,
   五个参考项目一家都没那么做,而后者让 plan 自己列的四个坑里三个凭空消失。**plan 第四节
   把"资格从整文件缩到 `old_string` 落在已读区间里"写得很自然,连数据结构都是现成的
   (`ReadCoverage` 本来就存 ranges),所以第六节紧跟着列了三个坑:行形/字形换算、
   `DEFAULT_MAX_RANGES = 32` 的有损淘汰、`replace_all` 要求全覆盖。回源查下来
   **cc / codewhale / deepseek-harness 三家都只要求"该路径有一份观察"**(任意 offset/limit),
   **grok 更把 `skip_read_before_edit` 退役成 "Deprecated runtime no-op"**、codex 从来不要求——
   没有一家按区间判。换成"存在性"之后那三个坑全部不必写代码:字节形区间只出现在
   `full_with_identity` 里而它恒为 `complete`(换算问题消失)、不查 ranges 就不必容忍淘汰、
   `replace_all` 的全覆盖规则随它要守的检查一起没了。**判据:当一个 plan 的"坑"清单里有两条
   以上是同一个新机制派生出来的,先去参考项目确认那个机制本身是不是必需的**——坑多常常不是
   任务难,是形状选错了。同批的三条:**(a) 想清楚这条约束到底在守什么,往往就知道该换成什么。**
   完整读看上去在守"模型没看清就乱改",但那件事是 `old_string` **唯一匹配**守住的;资格剩下
   的唯一硬用途是**给新鲜度检查提供比较基准**,而那只需要"有一份观察"——粒度再细都是白做的。
   **(b) "参考都比我松"不等于跟到最松的那家。** grok/codex 那档(什么都不要求)会拆掉比较基准,
   所以停在"读过一次":它是**保住新鲜度的最小资格**,cc 的 `call()` 里 `!lastRead` 仍然抛错,
   理由一样。放宽要找的是"再松一步就弄坏别的性质"的那个点,不是最松的那个点。
   **(c) 两个 plan 相邻时,后一个可以让前一个的产物退役,别当成回归。** plan 156 把 edit 的
   拒绝提示做成"第一行还没读过的行"(教训 148(a)),那是**在完整读规则下唯一正确**的形状;
   本轮资格一放宽,plan 155 原本的 `offset=N-20, limit=60` 第一次成为照做就能解锁的建议,
   于是 156 的形状连同它依赖的 `first_unread_unit` 一起删掉。**一条提示词的正确性依赖当时的
   资格规则;规则变了,提示词必须跟着变,而不是两种形状各留一半。**

151. 来自 Plan 153 第三节(subagent 的 `agent_type` matcher)。**"这条配置配了不生效"和"这条
   配置根本配不上"是两个不同的 bug,在两个不同的文件里,修法也不同——判断属于哪一个,必须
   同时读**配置装载**和**运行时消费**两处,只读运行时会把一道已经存在的门当成不存在。**本次
   交接把这笔账描述成 fail-open 的静默无操作:`run_event` 的 `if let (Some(matcher), Some(tool))`
   在子 agent 事件上拿不到 `tool`,于是"配了 matcher 既不报错也不筛"。运行时那半句是对的,
   "不报错"那半句不是——`startup.rs` 的 `load_hooks` 有一道 `if !event.is_tool_event() { bail! }`,
   还有一条 `turnmatcher` 测试正锁着它。生产里的真实症状是**装不进去**,而不是装进去了不干活;
   于是"放开配置校验"成了这次的工作量之一,而它在 plan 里一个字都没有。判据:**说一个配置项
   静默失效之前,先 grep 它的字面量,看装载侧有没有先把它拦下来**——一条没有装载侧证据的
   "静默失效"结论,通常是把库 API 的可达性当成了产品的可达性(`HookDef` 字段是 pub,embedder
   和测试确实够得着,但用户够不着)。同批的两条:**(a) 参考项目在一个问题上二比二时,分歧
   往往不在那个问题本身,而在"要不要让这个问题存在"。**"无类型的子 agent 遇到配了 matcher 的
   hook,该触发还是该跳过"——cc(空串 falsy 跳过整个筛选)和 grok(`match_value` 把空串变
   `None`,`matcher_allows` 的 `_ => true`)都选触发;codex(`agent_role.unwrap_or(DEFAULT_ROLE_NAME)`)
   和 dsh(常量 `SUBAGENT_TYPE`)压根不让"无类型"到达 matcher,一律给个可被点名的默认名。
   后一条不是在回答这个问题,是在拒绝让问题出现,而且白送一个前者写不出来的能力:
   `matcher = "default"` 能**单独**选中无类型那批。**一般形态:当一个 `Option<T>` 要喂给一个
   筛选器/分派表时,先问能不能在上游给 None 一个名字;能的话,下游所有"这个分支算匹配还是
   不匹配"的纠结一次性消失。** 顺带一条与本仓库有关的:kloop 现有的 `if let (Some(a), Some(b))`
   就是 grok `matcher_allows` 的逐字形状,**撞形状不等于抄过,也不等于那条语义被想过**。
   **(b) plan 的"非目标"是带语境的,引用它之前先看它写在哪一节的隔壁。**第六节"不动现有六个
   事件的 payload 字节"那条,整节讲的都是"加四个新挂点时别碰旧的";本次只做第三节的旧账,
   而旧账本身要求 payload 多一个 `agent_type` 字段(不然 `default` 这个名字只存在于文档里,
   没配 matcher 的 hook 也分不出类型,四家参考也都把它放在 payload 里)。**"非目标"是在回答
   "做 X 的时候别顺手做 Y",不是在回答"任何时候都不许做 Y"**;真正不能动的那条(主 agent 的
   字节与 cc 一致)在 `hooks.rs:138` 的注释里,它有理由、有出处,和这条泛泛的清单条目不是
   一个量级。

152. 来自 2026-09-17 停掉 PDF 那次(结论并进 Plan 67)。**一条"为什么不做"的裁决,原文往往是
   条件式的,下游转述会把它压成结论式的;引用它之前先回原文,逐个条件重验一遍。**
   plan 49:185 写的是"PDF 只有在精确 fixture 和 kloop canonical provider wire 都可表达时才对齐",
   两个**条件**;而 `capability-report.md` 第 85 行的转述是"不在 canonical provider wire 未统一时
   伪兼容",一个**结论**。照转述读,这条能力像是被"wire 统一不了"卡死的;回原文逐条验,
   两个条件今天其实**都已成立**——精确 fixture 一直躺在 corpus 里(`read-special-contract-1`
   录着整份 PDF 那条的 document block),Anthropic 官方文档也明写 `tool_result.content` 可以
   直接放 document block,连 cc 那种"再挂一条附加 user message"的结构都不需要。真正拦住它的
   是第三个从来没写进那条裁决的条件——**有没有需求**,而那个条件恰好写在另一份文档的
   "触发条件"列里。判据:**看到"因为 X 所以不做",先确认 X 是不是当初真的写下的那句话,
   再确认 X 今天还成不成立;两关都过了,才轮到讨论怎么做。** 同批一条(教训 143 的又一例):
   **参考实现的同一个功能可能有两条形状完全不同的路,按某个入参分岔;只读其中一条,
   会把整个功能的形状判错。** cc 的 Read 读 PDF:没给 `pages` 是把整份 PDF 字节当 document
   block 发,给了 `pages` 是 `pdftoppm` 渲染成 JPEG —— 一条是 wire,一条是渲染器。把两条合起来
   描述成"切页之后原样发 PDF 字节",得到的是一条 cc 里根本不存在的路。**读参考实现时,
   先在入口处把分支数清点完,再去读任何一条分支的实现。** 同批还有一条,代价最实:
   **这件事已经有一份 plan(67,⏸ 暂停于 2026-08-07),我没看见,又写了一份 157,发现后删掉。**
   原因不是 plan 67 藏起来了,是**它只活在 `docs/plan/` 里**:HANDOFF 不收录它,
   capability-report 的 T0 行和差距表也只写"PDF 原生分页读取仍待实现"、**不点 plan 号**,
   于是任何人顺着这两份"该做什么"的索引走,都走不到那份已经写好的设计上(只有
   68/69/70/78/81 这些不相干的 plan 顺带提过"不触碰 Plan 67 的 PDF 工作")。判据两条:
   **(a) 要立一个新 plan 号之前,先 `ls docs/plan/` 按主题扫一遍文件名,别只信 HANDOFF 的待办表——
   那张表只覆盖"最近一批",不覆盖历史上暂停的那些;(b) 销账文档里写下一个待办时,
   如果它已经有 plan 文件,就把 plan 号写进去**,否则这份索引下次还会把同一件事指成"没人做过"。

153. **配置的取值要和字段名问的那个问题同维度,并且跟内部枚举对齐。** `wire_api` 的三个取值
   曾是 `anthropic|chat|responses`:一个厂商、两个端点,混着两个维度。字段名问的是"这条线上
   跑什么协议",答案本就该是端点;厂商由 profile id 和 `base_url` 表达,不该在这里再说一遍。
   内部枚举 `ProviderApiFamily` 一直是 `AnthropicMessages|OpenAiChatCompletions|OpenAiResponses`
   ——**配置值偏离了内部真相,这是最硬的判据**,比"读起来顺"可靠。2026-09-17 改成
   `messages|chat|responses`,规则是**取端点路径的主段名**(`/v1/messages`、`/chat/completions`、
   `/responses`),将来加 Gemini 就是 `generate_content`。两条衍生判据:**(a) 同一个词在两处当
   不同意思用,就是命名出问题的信号**——`anthropic` 当时既是 `wire_api` 取值、又是
   `KLOOP_PROVIDER` 的内建 provider id 别名,后者保留(那里它确实指厂商加默认 base),前者改名
   后一词一义;**(b) 改用户可见的取值时,把同源的展示标签一起改**——`/provider` 的
   `api_family_label` 也返回这三个词,只改解析不改标签,等于把不一致挪个地方。这次动不了的是
   `Rail::Anthropic`、`ProviderApiFamily::AnthropicMessages` 和协议字段
   `apiFamily: "anthropic_messages"`:内部名和 wire 协议不是用户配置。**改名前先确认它不进
   持久化**:rollout/receipt 存的是 `provider_id` 加 `api_family` 枚举,`wire_api` 字符串只在
   启动解析时存在,所以没有重演教训 132(改 provider 名导致历史会话打不开)。

154. **配置文件里混着两类东西:用户的选择,和关于世界的事实。** kloop 的 provider 表长期把
   `context_window`、`effort` 这些**模型的属性**钉在 provider 级,症状是一个 provider 挂多个
   模型时,它们被迫共享同一份"事实"——用户那条 gw_router 挂四个 gpt、共用一个窗口就是这么来的。
   分开之后各归各位:**模型能吃多少是知识**(`[models."<id>"]`,写一次不动,跨 provider 共用),
   **网关肯给多少是配置**(provider 块,只有操作者知道),有效值由 kloop 取 min。判据是问一句
   "这个值换个人配还会是同一个吗"——是,就是知识,不该让每个用户各写一遍、更不该按 provider 抄。
   过程里我提过"那就内置一份模型知识表"(codex 的 `ModelInfo`、grok 的 GB 层),被用户否掉,
   理由成立:kloop 要对接任意第三方网关,内置表永远追不全、还会过期,反而制造"代码说 1M、
   网关只给 258k"的第二个真相源。**知识可以在配置里,只要它自洽;代码里只留兜底常量。**
   配套的一条:**兜底默认值绝不能参与 min。** 我在 plan 里写成了 "min(模型, 网关, 200k)",
   照那样实现的话,声明一个真实的 1M 窗口仍然会在 200k 压缩,声明就白写了。兜底是"两边都没
   声明时的地板",不是第三个候选值。

155. **"一件事只留一条记录"这个要求,落到实现上往往是"两个写入口必须合并",不是"调用方少发一次"。**
   plan 159 要求 picker 走完三级只产生一个 route revision。表面看是 UI 的事(别发两条命令),
   但 `/provider a m high` 这一条命令本身就要同时改路由和 effort,而
   `SessionProviderState` 当时有**两个**写同一条时间线的入口:`switch_with`(切换)和
   `commit_effort`(档位)。只让 UI 少发一条,命令层还是得先切换再设 effort = 还是两条 receipt。
   真正的解是让 `switch_with` 收一个 `EffortRequest`,`commit_effort` 整个删掉,`/effort` 也走
   这条路——三个命令于是真的是一条路的三个入口,而不只是 UI 上看着像。
   **合并时最容易漏的是那个"无事发生"的早退**:`switch_with` 原本"同路由就 NoOp",合并后必须
   改成"同路由**且同 effort** 才 NoOp",否则 `/effort` 从这条路走会被静默吃掉。判据:给一个
   已有的变更原语加一个新维度时,把它所有的 early-return 条件都重读一遍——它们是按旧维度写的,
   每一条都可能因为少问一句而吞掉新维度的变更。
   配套的一条:**把一个入口从"偶尔有人用"提升成"最常走的门"之前,把它邻居悄悄替它满足的前提
   重查一遍。** 同一次改动里发现 `/provider` 在第一个 turn 之前一直是坏的——
   `append_provider_route_changed` 拒绝空时间线,而只有 `commands/effort.rs` 会先调
   `ensure_initial_provider_route`。这个洞能潜伏,正是因为 `/provider` 之前几乎只在会话跑起来
   之后才被敲;picker 一做,"开会话第一件事就选 provider"变成主路径,它立刻是必经之路。

156. 来自 Plan 160 第二条(粘贴的文本在滚动区只剩一个标签)。**同一个东西如果有两条路把它送上屏幕,
   这两条路迟早会说不同的话;而分叉的那一天不会有人发现,因为没有人会在一次会话里同时走两条。**
   kloop 的用户消息有两条路生成同一个 `Cell::User`:实时提交(`on_enter`)和会话重放
   (`Injected` 分支)。前者用 composer 的**压缩显示文本**(粘贴原子还是 `[Pasted #1: N chars]`),
   后者从 history 取**展开后的全文**。于是同一条消息,刚发出去看是一个标签,`--resume` 回来看是全文。
   这不是谁写错了一行——两处各自都讲得通,错的是**没有一个地方规定"一条用户消息在 transcript 里长什么样"**。
   一般形态:**当一个展示值有多个生产者时,判断"该显示什么"的第一个动作是去问另一个生产者显示了什么**,
   两边不一致就说明这个问题还没有答案,而不是说明其中一边有 bug。修法通常也不是各改各的,
   是把答案定在一处(这里是"transcript 显示真正发出去的东西",于是实时路对齐重放路,标签退回 composer 自己的作用域)。
   同批的一条小的:**`filter` 掉控制字符和 `map` 成空格是两件事**——`toolrow::clean` 原本把换行整个丢掉,
   heredoc 命令的 `<<'EOF'` 于是和下一行的 `module` 黏成一个不存在的 token。
   凡是"把多行压成一行"的清洗,分隔符必须**留下痕迹**,否则压出来的是一个看着合法、实际不存在的字符串。

157. 来自 Plan 161(横幅显示编译时的 git 戳)。**编译期戳进二进制的值,一旦进了整屏基线,
   就把基线从"关于布局的事实"变成了"关于日历的事实"——它每次提交都动一下。**
   版本戳加到横幅标题行的那一刻,六张 `insta` 整屏基线全部失效,而且此后**每一次 commit 都会再失效一次**。
   修法不是在文本上做正则规范化:戳变长变短会**改变框的宽度**,而框宽是屏幕上已经画好的边,
   文本替换补不回来。正确的做法是让**被测二进制拿到一个固定的值**(`KLOOP_VERSION`),
   和 `KLOOP_NO_ANIM` 冻住 spinner 是同一类手法。一般形态:**基线测试里的每一个值都要能回答
   "它凭什么每次都一样"**;答不上来的,要在**产生它的那一层**把它按住(env/参数/注入),
   而不是在**观察它的那一层**洗掉它——后者只能洗掉字符,洗不掉它对布局的影响。
   这也是为什么版本是由 cli **传进** TUI 的参数、而不是 TUI 自己 `env!` 读的:可注入才可 pin。
   同批的一条小的:**框的宽度预算要按一整行的 chrome 算,不只是那两条边**——
   `│ ` … ` │` 是四列,`saturating_sub(2)` 让顶到上限的框比终端宽两列而折行。

158. 来自 Plan 162(`--resume` 的全屏 picker)。**一条"每条记录读一遍全文"的列表代码,
   在列表只有八行时是对的,在七十四行时是不能开的界面——而两者之间没有任何一次改动。**
   旧的编号列表对每个会话跑两次 `inspect_session`(读全文件 + 逐行解析 + pairing repair),
   一次为了过滤空会话、一次为了拿标题;它一直"没问题",只因为没人攒够会话。把同一份数据搬上
   一个**第一帧就要画完所有行**的界面,这笔钱立刻变成打不开。一般形态:**把一份数据换到
   一个更早、更全的展示点之前,先问它的读取成本是按条数线性的还是按字节线性的**;后者就得先有
   一个"只读到够用为止"的读法(这里是 `session_digest`:拿到第一句用户的话就 break)。
   cc 在这一栏放**文件大小**而不是消息数,是同一笔账的另一端:`stat` 拿得到的才配放进列表。
   同批的一条小的:**ratatui 的 inline viewport 在 `Terminal` drop 时把光标停到视口底部**
   (它假设最后一帧要留在 scrollback 里)。要抹掉最后一帧的界面,`clear()` 必须排在 drop 前、
   `MoveTo(视口顶)` 必须排在 drop **后**——顺序反了就是"屏幕清空了,正文从第 24 行开始打"。

159. 来自 Plan 163(网关把同一份 usage 发了两遍)。**fail-closed 的严格度该按字段的分量分档:
   守语义边界,不守计数器。** chat 轨见到第二个 `usage` 就判协议错误、整轮作废,而那一轮的
   文本已经完整流完——被丢掉的回答是真的,被守住的只是一个"用量必须只报一次"的契约洁癖。
   usage 不参与模型说了什么,它只喂 `/cost` 的账本和压缩预算的锚;一个不影响语义的字段,
   不配让一轮完整的回答作废。一般形态:**给每条 fail-closed 判定问一句"它守的东西错了,
   会让输出变错,还是只让一个数变错"**;后者该选一条有确定语义的兜底(这里是"以契约定义的
   权威帧为准,后到覆盖"),而不是中断。
   同批的两条小的:① **一条"从来没触发过"的严格判定,不等于它是对的——可能只是那条路没人走。**
   这条判定从建仓活到今天,因为此前所有会话都走 responses 轨;用户一改 `wire_api = "chat"`,
   第一个会话第一轮就死。配置里换轨等于第一次真跑那条代码路径,**换轨之后的第一轮要当成
   新功能的首次上线看**。② 排查 provider 层的形状分歧,**直接 curl 一次真网关比读任何文档都快**:
   三次复现就把"两帧各带一份、逐字节相同"钉死了,连带发现 `deepseek-v4-flash-0731` 在 chat 轨上
   403 `purpose_mismatch`(网关按 key 的 purpose 限路由,不是 kloop 的事)。

160. 来自 Plan 164(chat 自己产的 reasoning,被自己判成不可能)。**一条 fail-closed 规则若断言
   "这个组合不可能出现",先去仓库里找**谁在生产这个组合**——它很可能就在隔壁 crate,还带着测试。**
   `provider/src/openai.rs` 把 `reasoning_content` 转成 signature-less thinking(测试锁死,注释
   写着 deepseek-style),`core/src/provider_route.rs` 同时断言 "Chat carries no reasoning at all";
   两边都有测试、都绿,因为没有一条测试同时踩到两边。真相是那句注释把**不回放**写成了**不产生**。
   一般形态:**跨 crate 的"不可能"断言是对自己代码的断言,验法是搜一遍谁构造这个 variant**;
   只要还有一个生产者,它就是一枚定时炸弹,引信是"哪天有人真的走那条路"——这次的引信是用户改了
   一行 `wire_api`。代价还要乘上一个系数:同一个校验函数被**请求投影**和**落盘读取**共用,于是
   坏的不只是下一轮,是**已经写出来的会话再也打不开**。
   同批的一条小的:**校验排在处理前面时,先确认那段处理是不是已经把这件事处理掉了**——
   `history.rs` 的投影本来就无条件剥掉 chat 目标的 reasoning,一直是对的,只是前面的校验先炸,
   那段正确的代码从来没机会跑。删掉一条过严的校验,有时不需要补任何新逻辑。

161. 来自 Plan 165(模型写坏的 tool 参数)。**判定一个失败该由谁来修,再决定它是什么级别的错误:
   模型写的东西出了错,责任方是模型,它就该拿到一条能改的反馈,而不是让整轮猝死。**
   kloop 对"模型叫了不存在的工具"一直是把 `unknown tool: x` 当 tool_result 回灌、轮次继续;
   对"模型把参数写坏"却是协议错误、整轮作废——同一个责任方,两种待遇,而后者是所有非 Anthropic
   模型的常见失误。一般形态:**fail-closed 的对象应该是"我们自己无法保证的不变量",不是
   "对方犯的错"**;对方犯的错要回给对方,连同它自己写的原文——只给一个列号,模型往往原样再发一遍。
   这一条和教训 159(fail-closed 该按字段分量分档)是同一族:159 问"错了会不会让输出变错",
   161 问"错的人是谁、谁能修"。
   同批的三条小的:① **排查一个"偶发的坏数据",第一件事是让错误把数据本身带上**——
   加上原文之后的第一次复现就定了性(`"description": 查看...` 少了引号),在那之前 13 次真机
   采样全是合法的,查不出任何东西。② **修复器只许重写,不许放行**:重写完的文本仍然交给
   `serde_json` 判定,因为这些参数会变成 shell 命令——一个靠猜的修复,就是一条模型没写过的命令;
   凡是"读法不唯一"的形状(裸值里带 `,` `{` `}`)一律拒绝,宁可少修。③ **一个新变体只要能在
   落库前被规范化掉,它的影响面就只有那一段流**:`InvalidToolUse` 进历史时变成 `input: {}` 的
   普通 `tool_use`,于是 rollout、native 协议、回放、TUI 一行都不用改——**加类型时先问它能不能
   不进磁盘**。

162. 来自 Plan 166(把上游的审查清单摘成技能)。**由别的程序解释的数据文件,写坏的后果是
   静默消失;把它放到没有测试覆盖的位置,等于主动放弃全部自动检查——这是一个要认下的代价,
   不是默认状态。**
   `.kloop/skills/*/SKILL.md` 坏掉时 kloop 的处理是 skip-with-warning(对用户技能这是对的,
   一个坏技能不该阻断启动)。这次第一版 description 里恰好有一个 `: `,YAML 当场判
   `mapping values are not allowed`,整份技能不存在——补完 negative control 才看见。
   技能在仓库里的那半天,这件事由一条测试兜着(`skills_from_roots` 加载仓库根的
   `.kloop/skills`,warnings 必须为空);两份清单搬进 `~/.kloop/skills/` 之后**什么都没有兜**,
   编辑后只能手动起一次 kloop 看警告,或临时拷回仓库跑一次。选位置时这一项要和
   "全目录可用"一起摆在台面上比,而不是等搬完才发现。
   同批的一条与 Rust 无关但会反复踩的(洞已随搬迁回滚,教训留着):
   **`.gitignore` 里不含内部斜杠的规则匹配任意层级,
   为了开一个洞把它改成带斜杠的形式,等于把它锚定到仓库根、放走其它层级**。`.kloop/` 盖的是
   任何 cwd 下的运行时目录(`rust/crates/core/src/.kloop/` 就是其一),改成 `.kloop/*` 的那一刻
   它们全部冒了出来。开洞的正确形状是原规则不动、再补三行(`!/.kloop/`、`/.kloop/*`、
   `!/.kloop/skills/`),因为 git 根本不会进入一个被排除的目录,negation 没有机会被读到。

163. 来自 Plan 167(`http_headers` → `auth_header`,Messages rail 补 Bearer)。两条:

   **① 字段名撒谎时,它的报错会把人引向错误的诊断。** `http_headers` 听起来是"任意请求头",
   实际收的是**唯一凭证槽**(脱敏只认一个 secret、可用性判定读它、协议自有的头不许被顶掉)。
   名字这么起之后,"messages rail 不收 Authorization"看上去像一条安全策略,于是没人去问它
   为什么——真相是那条 rail 只写了一半(Anthropic 官方 SDK 两种凭证形态都发,Claude Code 的
   `ANTHROPIC_AUTH_TOKEN` 走的正是 Bearer 那条)。**限制本身可能是对的,限制的位置不一定**:
   看到一条"拒绝"时先分清它挡的是威胁,还是我们没实现的东西。

   **② fail-closed 该用在失败是静默的地方。** 未知配置键会悄悄丢掉一个 server、凭证形态错会
   悄悄不发认证——这些必须启动就拒。而 base_url 拼错是**响亮**的失败:网关自己会喊 404。
   我当时提议"拒绝 messages rail 以 `/v1` 结尾的 base_url",用户否掉("这种限制太大,业务场景
   千变万化")——对,用一条猜出来的规则去拒绝一份本来能跑的配置,代价比让它 404 大。
   响亮的失败要做的不是拦截,是**让它说清楚**:endpoint 是"配置的 base + rail 选的后缀"拼出来的,
   而 404 的 body 不会告诉你路径,所以 URL 必须进错误消息(`send_checked` 的 http/timeout/
   transport 三条)。

164. 来自 Plan 168(reasoning 统一归 effort;`cache` → `prompt_cache`)。**两个用户可见的旋钮
   管同一件事时,真正的成本不是冗余,是它们必须互相认识——而那条互相认识的规则会悄悄失真。**
   `thinking` 与 `effort` 的重叠只有一处(`off` ≡ `none`),但为了维持它,`lib.rs` 里长出了
   "`/effort none` 压过 profile 的 thinking"这条跨旋钮规则;其余档位不管 thinking,于是
   `thinking = "off"` + `effort = "xhigh"` 这种自相矛盾的组合**配得出来、也发得出去**
   (在 Opus 5 上是确定的 400),没有任何地方拦。
   更贵的是另一半:两个旋钮各自看起来都有合理默认,合起来却是错的——profile 不写 `thinking`
   时 kloop 不发这个字段,而 Opus 4.8/4.7/4.6、Sonnet 4.6 把"没有 thinking 字段"读成
   **完全不思考**。于是用户的主力模型一直在不思考的状态下跑,同时照付着 `effort = "xhigh"`。
   **一个静默的默认值,乘以另一个静默的默认值,等于一个没人会去查的错误。**
   解法是承认它们本就是一个意图的两种线协议表达:`effort` 是唯一的旋钮,`thinking` 降级成
   渲染结果,由模型的方言决定(`[models.x].thinking_budget`)。
   **⤴ 订正(plan 169,当天):168 只做到一半。** profile 的 `thinking` 留下了
   `unset|off|adaptive` 三个值,而 `off` 仍然等于 `effort = "none"`,于是那个自相矛盾的组合
   **原封不动地活着**——`ThinkingRouting::resolve` 在 effort 不是 `none` 时直接返回
   `default_mode`(= `Off`),渲染层照常发 `output_config`。判据:**"把旧旋钮降级成兜底"不等于
   消除重叠——只要那个兜底还能被用户点名,重叠就还在。** 169 把枚举整个删掉。同时 `Reasoning` 把两半绑成
   一个值传递——clippy 的 `too_many_arguments` 这次是对的,参数多出来正是因为设计还没收敛。
   附带一条查证纪律:**别凭记忆断言第三方 API 的语义。** 这一轮所有模型行为都过了
   `claude-api` 技能核对,而我第一轮的两处猜测(`adaptive` 是 no-op、`budget` 只给老模型)
   全错——`adaptive` 对 4.x 是唯一的开关,`budget` 是 Haiku 4.5 今天唯一能用的形态。


165. 来自 Plan 169 自己的第二轮(`thinking_param` 加了又删)。**为一个没见过的故障加的逃生口,
   会自己长出一条要解释的矛盾;而那条矛盾本身,就是它不该存在的证据。**
   169 第一版把 profile 的 `thinking` 枚举换成布尔 `thinking_param`("这个网关收不了
   `thinking` 字段"),立刻发现它和 `effort = "none"` 冲突——"不要推理"在 Messages 上就是
   `{"type":"disabled"}`,而 `output_config.effort` 没有 none 这一档,所以那个组合**表达不出来**,
   只能在启动和 `/effort` 两处拒。用户一句"是不是参数名错了"逼出了复查:名字没错,矛盾是真的,
   **但这个键的唯一适用场景是我编的——手上没有任何一个这样的网关的证据**。
   两条可复用判据:**(a) 新键要为已发生的故障服务,不是为想象中的。** 同类约束里真实存在的
   那一半(Fable 5.1 拒 `disabled`、Opus 5 在高 effort 下拒)本来就由 `[models.x].efforts`
   管着,一个新键都不用加;剩下的那一半没有证据,那就等它出现——**带着证据加,才是加它的时机**,
   而在此之前它的成本是一个键、两道门、一段文档和三轮来回。**(b) 当一个新选项逼你写下
   "这两个设置不能同时为真"时,先别急着去拒绝那个组合,回头看看那个选项是不是多余的。**
   把它删掉之后,不仅矛盾没了,`ThinkingRouting` 还退化成纯粹由 (rail, 模型, effort) 决定,
   连第一版带进来的脏点(chat/responses 的 attempt 也莫名带着 `Adaptive`)都一起消失了——
   **删对了东西,周围会跟着变干净;删错了,只会把复杂度挪走。**
166. 来自 Plan 170(沙箱禁网把本机回环也禁了)。两条,第一条是关于**怎么读一个安全策略的
   语法**,第二条是关于**放宽一道门之前该问什么**。

   **(a) filter 的语法粒度 ≠ 它的判定粒度,只有实测能分开这两者。** macOS seatbelt 的网络
   规则写起来像是 `host:port` 两维都能匹配,实际上**只有 host 是不是 `localhost` 这一维
   生效**:`(deny network-outbound (remote ip "localhost:7897"))` 语法通过、代理照样走得通,
   同一条 deny 改成 `localhost:*` 才真把回环挡住;而在 **local** 那一侧连 host 都不区分——
   `(allow network-inbound (local ip "localhost:*"))` 放行 `listen 0.0.0.0` 和放行
   `listen 127.0.0.1` 是同一件事,写 `*:*` 结果一模一样。更能说明问题的是
   `(local ip "127.0.0.1:*")` **根本不是一条更严的规则,而是一个语法错误**
   (`host must be * or localhost in network address`)。一条写得下去、跑得起来、看起来很精确
   的规则,可以一点都不精确——**安全策略里每一维约束都要有一次让它失败的实测**,否则你锁住的
   只是自己的想象。这和 plan 144「判定看操作符文本,不看树的形状」是同一族:**别从形状推断语义。**

   **(b) 放宽一道门,要先问它顺手把哪条既有的路一起放开了。** 这次放行回环的理由很干净
   (httptest 要 `listen`,`listen` 归 `network-inbound` 管,不给就没法跑测试),但**回环上
   不只有测试服务器,还可能有一个正向代理**——而这台机器(和多数国内开发机)正好设着
   `HTTPS_PROXY=http://127.0.0.1:7897`。于是"禁网"在放行回环的一瞬间变成了"经代理上全网",
   curl 一条命令就把 example.com 整页拿了回来。**我当时已经拿实测报告过一句"外发仍然只能到
   本机、外泄通道照旧封死",那句话是错的**,错在只测了裸 socket(python `connect` 直连外网,
   确实被拒),没测会自己去读环境变量的客户端;Go 那条用例甚至给了线索——它报的是
   `tls: failed to verify certificate` 而不是 `operation not permitted`,**TLS 握手做了就说明
   TCP 连上了**,我第一遍把它读成了"被拒"。判据:**验证一个出口是否封死,要用真实客户端
   (curl/go/pip)而不只是裸 socket,因为封不封得住取决于客户端会不会自己绕路;而一条"失败了"
   的证据,要看它失败在哪一层——错误发生得越晚,越说明前面几层是通的。**
   修法最后落在 seatbelt 之外(禁网时 `env_remove` 掉代理变量),因为 (a) 已经证明 seatbelt
   层面表达不了这个区分——**当一道门的语义在这一层表达不出来时,往上一层找那个真正的开关,
   而不是在这一层写一条看起来像的规则。**
167. 来自 Plan 171(搜索 key 从环境变量搬进 `[web].api_key`)。两条。第一条:**一段配置必须能在
   它自己那一处,把它宣布的事配齐。**`[web] search_provider = "tavily"` 声明了用哪个后端,却没有
   任何位置放这个后端的密钥——key 只认 `TAVILY_API_KEY`,而"该 export 哪个变量名"是 kloop 的
   内部知识。于是这段配置对读过源码的人能用,对照着配置文件配的人静默降级成 fetch-only,唯一提示
   是一条启动 warning。同一个文件早就装着 provider 的 `auth_header`,"秘密不进文件"连理由都不
   是。推论:**给一个凭据留"配置或环境变量都行"的双来源,等于把"我明明写了怎么没生效"换成一道
   要懂优先级才能排查的题**——取一个,别留 fallback。
   第二条是字段形态:**只让用户填他真有权选择的东西。**provider 写 `auth_header` 是对的,因为
   同一条 wire 能指向任意网关、header 拼法是端点的属性;搜索后端 base URL 写死、header 由
   `search_provider` 唯一确定,照抄 `auth_header` 就是逼用户填一个他无权选的值,还凭空造出第二
   份真相(provider 说 tavily 而 header 写 `X-Subscription-Token` 时听谁的)。**一个值若能由已
   有配置唯一推出,就不该再开一个字段——那不是灵活性,是一致性校验的债。**
   补(同 plan 第三轮):**降级不是出错,警告只发给"意图没能实现"的那一种。**缺 key 最初也发
   warning,而示例配置里的 key 一被注释掉,它就变成每次启动的固定噪音——没有 key 就是这台机器
   没有 web_search,和没配 MCP server 一样,没什么可报的。该说话的是写了个没人实现的
   `search_provider`(意图明确、kloop 做不到),以及把 key 写成空串(自相矛盾,直接拒绝启动)。
168. 来自 Plan 172(全局配置字段审计;用户问"有可以删除的、字段名都合理吗",然后"我不需要
   环境变量,config 要自洽")。三条。
   **一、让用户填的字段,必须是他真有权选择的东西。**provider 的 `auth_header` 让用户写 header
   是对的(同一条 wire 能指向任意网关,header 拼法是端点属性);MCP 的搜索后端不是——base URL 写死、
   header 由 provider 名唯一确定。**一个值若能由已有配置唯一推出,就不该再开一个字段**,那不是
   灵活性,是一致性校验的债。同一把尺子还量出 `mcp.servers.<n>.readonly`(值是工具名数组,名字
   却像布尔开关 → `readonly_tools`)和 `providers.<id>.name`(解析进 `let _display_name` 就丢,
   **全仓零引用**——死字段唯一的作用是让写了它的人不报错)。
   **二、同一件事在用户面前只该有一个名字。**`[codemode]` / `run_program` / `KLOOP_PROGRAM_*`
   三处三个词。收敛时**往模型可见契约那一侧靠**(工具名进了权限规则和历史会话,动不得),所以动
   段名 → `[program]`,`codemode` 退回实现/概念名。
   **三、配置的来源要唯一。**kloop 原先有两套并行的配置来源:文件,和十几个环境变量
   (`KLOOP_PROGRAM_*`/`KLOOP_SANDBOX`/`KLOOP_CONTEXT_WINDOW`/`KLOOP_DEFER_THRESHOLD`/
   `KLOOP_DENY`/`KLOOP_ASK`/`KLOOP_PROVIDER`/`KLOOP_MODEL`/`KLOOP_EFFORT`/`ANTHROPIC_*`/
   `OPENAI_*`),还各有各的优先级方向。**双来源把"我明明写了怎么没生效"变成一道要懂优先级才能
   排查的题**,而 env 这一份还会随启动它的 shell 变。全部删掉,`~/.kloop/config.toml` 成为唯一
   来源(没有它就是启动错误,不再回落到 `ANTHROPIC_API_KEY`)。两条随之而来的经验:
   (a) **删一个 env 前先确认 config 里真有等价物**——`KLOOP_DEFER_THRESHOLD` 没有,于是新增
   `[mcp].defer_threshold`,否则就是打着"自洽"的旗号丢功能;
   (b) **删掉一条来源会让下游的状态机跟着塌一层**:MCP 的 `StaticCredentialUnavailable` 原本
   兼指"env 没设"和"服务器拒绝",token 进了配置文件后前者不可能发生,`static_credential_missing`
   整个函数消失,`http_headers_for` 也不再 fallible。少一个来源 = 少一批状态。
   **副作用(必须同时做)**:配置结构体开始装明文凭据,`derive(Debug)` 就成了泄露面——
   `McpTransport` 改手写 Debug,token、header 值、stdio 的 env 值全渲染成 `<redacted>`,只留
   键名(和 plan 171 的 `WebConfig` 同一处理)。
169. 来自 Plan 173(撤掉 plan 170 的代理变量剥离)。**一道靠篡改用户环境维持的边界,比诚实地
   弱更糟——因为假象会被当成保证。**plan 170 的处境判断没错(seatbelt 表达不了"放行回环但不放行
   回环上的代理"),错在补救的形态:禁网时把代理变量从子进程环境里删掉,让常见客户端走不通,于是
   `allow_network = false` 看起来像"封住了",实际是"封住了直连 + 偷偷动了你的环境 + `curl -x`
   照样出去"。这三件事之间的距离,没有任何运行时线索能填。**同一份代码里的不对称是最好的自检**:
   反方向的 `disable_sandbox`(放开限制)有 `[no sandbox]` 通告,注释写着"值得告诉人类";收紧且
   改环境的这一侧却一声不吭。**放开要通告,收紧更要**。
   撤掉后承诺缩到做得到的那一句(封直连),换来一条更根本的性质:**同一条命令,用户手跑和 agent
   里跑,环境一致、结果一致**。留下的判据:**这个变量属于谁**——属于用户的机器(代理配置)就原样
   传,属于本进程(API key)就不交出去;后者不是"改变用户的环境",是不把自己的东西递给模型控制的
   shell。
170. 来自 Plan 174(`[env]`:配置供给环境)。**"删掉某个方向"不等于"这条线不能用"——先分清方向,
   再判断它违不违反上一条决定。**plan 172 刚把所有"环境 → kloop 的设置"删光,紧接着加一个
   `[env]` 看着像开倒车;实际它是**配置 → 环境**:写进去的不会被读回来影响 kloop 的任何设置,只是
   把变量摆进进程环境,给那些**本来就读环境的东西**用(reqwest 的代理、TLS 的 CA、子进程)。
   kloop 的设置只有一个来源,机器的环境仍是环境,文件可以供给它——两句不矛盾。
   **文件赢,不是兜底**(我第一版做成兜底,理由是惯例"离进程越近越赢"+可诊断性;用户否掉)。
   判据回到同一句话:**一个文件决定这次运行是什么样**。兜底语义下同一份 config 在两台机器上仍可能
   走不同的代理——那正是上一条花一整轮删掉的不确定性换个位置回来。代价是 `HTTPS_PROXY=… kloop`
   对已写明的变量不再有效;文件没提到的变量照常原样继承。
   **实现上的硬约束**:`set_var` 只在单线程可靠,而 `#[tokio::main]` 在 main 体之前就起了 worker。
   所以拆掉 `#[tokio::main]`、手建 runtime,`[env]` 在 build 之前应用——那是**唯一**能安全做这件事
   的时刻,也是那处 `unsafe` 的全部依据。(plan 79 禁的是**测试里**的 set_var,理由是测试间竞争,
   不约束单线程启动期的产品代码。)配套:解析与"shell 赢"的判定拆成纯函数,测试只测它们,
   一行 set_var 不进测试。
171. 来自 2026-09-21 一次「`config/config-demo.toml` 的 context_window 设置对吗」的对话。
   **示范配置里的每一个数都是一条断言,而且是仓库里唯一没人检查的那种。**三处全错:k-claude
   把 `1000000` 写在 provider 级、注释成"这个网关截到多少"——1M 是 opus/sonnet 的**模型事实**,
   而同一个 profile 上还挂着 200K 的 haiku,它自己没声明窗口,于是 `/model` 过去之后按 1M 编
   预算,预测压缩永不触发,要等服务端拒一次、`note_overflow_at` 记下实测天花板才自愈;k-gpt 的
   `258400` 是 **codex 的可用窗口**(272000 × 它自己留的 5% 余量)被当成"网关能力"抄了过来,
   而 kloop 在 `predicted_overflow` 之前另有一层 growth reserve(max_output + 15k),两层余量
   叠着;`[models."gpt-5.6-sol"] context_window = 400000` 干脆是编的(真实默认 272000,上限
   872000)。而 `make check` 全绿——仓库里唯一读这份 demo 的测试只验证"schema 能被接受"和
   `[web]` 段,**没有任何东西看那些数对不对**。三条判据:**(a) 借来的常数要连着它的分母一起借。**
   258400 脱离"272000 的 95%"就没有意义,换个字段名填进去就变成了另一句话——引用外部数字时
   要问的是"这个数的定义是什么",不是"这个数是多少"。**(b) 说不出出处的数就不写。**能查的去查
   (`codex debug models --bundled` 一条命令复现整张模型目录,任何装了 codex 的人都能核),查不到
   的注释掉、让兜底生效——demo 会被原样复制到用户机器上,窗口偏小是隐形的(只是早压缩一点),
   偏大要烧一次被拒的请求。**(c) 重构扫得过代码,不一定扫得过示范文件。**plan 158 花一整轮把
   "模型属性钉在 provider 级"这个形状从 schema 里消灭,同一个形状在 demo 里原样活着,因为 demo
   不在那次重构的检查范围内。修完补了一条测试:provider 列了 ≥2 个模型时,每个模型必须自己声明
   窗口——单模型 provider 豁免(两级说的是同一句话)。这让这份文件从"没人读的样例"变成门禁的
   一部分。顺带记下一条没修的:codex 的 gpt-5.6 家族有一档 `ultra` 在 `max` 之上,kloop 的
   `ReasoningEffort` 阶梯到 `max` 为止,**这一档目前表达不了**。
172. 来自 2026-09-21 plan 176(文件体积棘轮)。**⚠️ 这条门禁当天就被删了,见本条末尾的后记——
   但下面两点本身仍然成立,它们讲的是"怎么做门禁",不是"该不该有这个门禁"。**
   **一个只在通过时说话的门禁,等于没有门禁。**
   plan 写「实际值低于 baseline 时报一行提示」,写得很合理,但 libtest 默认吞掉通过测试的
   stdout/stderr——这行提示在 `make check` 里一次都不会被人看到,正是这条 plan 自己在批的
   "无声地绕过"。改成失败,并把修复命令写进失败信息。**能这么改的前提是更新器安全**:
   `make arch-baseline` 只降不升、从不新增,不在基线里的路径加不进去,所以没人能靠跑一次命令
   把新的超标文件合法化——如果更新器能新增,"失败 → 跑一下命令"就成了绕过门禁的标准动作。
   第二条,**给代码定量的规则,口径必须自己写词法器,不能按行扫**。本仓库两个方向都被咬到:
   `render.rs` 的测试里一句 `.ends_with("}}]")`,字符串里两个裸 `}` 把 `#[cfg(test)]` 的花括号
   配平提前打平,后面 ~1200 行测试全被当成 production(2148 vs 真值 1126,它根本不是榜首);
   `#[cfg(test)] use super::*;` 这种没有花括号的项,按行扫会一路吞到下一个 `{...}`,
   `windows.rs` 因此少算 83 行。做法是先把文件投影成"去掉注释、每个字面量塌成一个字符"的
   字符流再配平,投影本身顺带把"纯注释行"判准了。**认不出的 cfg 谓词一律当 production**:
   多算是响亮的失败,少算是无声的放松,方向不能选错。第三条,**门禁的数写进 plan 之前先用
   将要落地的那份口径量一遍**——plan 的表是调研时按行扫出来的,23 个文件里有 5 个数不对,
   阈值讨论和 baseline 都建立在它上面。落地后另写了一份独立实现逐文件对照,23 个数全一致。
   **后记(2026-09-21,同日删除)。** 用户在 plan 187 撞了一次之后拍板整体删掉:
   `tests/architecture.rs` + 两个 toml + `make arch-baseline` 全部移除。
   **失败的不是"报警要响",是这道门禁两个方向都响。** 涨了报错是本体;缩了也报错——
   要你跑 `make arch-baseline` 收水位、提交一份基线 diff,测试才肯绿。于是它恰好在
   "文件变小"这件它本该鼓励的事上发作,而 177–186 那一批的全部目的就是把那 23 个文件改小,
   等于每一条都会撞。**判据:一道只卡单向的门禁,反向的偏差要静默容忍,不能也做成失败。**
   上面写的"失败比提示响亮"没错,错在把它套到了另一个方向上——那个方向的正确做法是
   **什么都不做**:基线比现实松一点,无非是余量慢慢漏回去,代价远小于每次改小都要走一道流程。
   真正的教训比这两条都大:**这个仓库里所有的风格约束都是 AGENTS.md 说、人来判的,
   只有文件大小被做成了机器判,而它恰好是最不该机器判的一条**——行数只是发现问题的手段,
   plan 176 自己第二节就是这么写的,做成门禁之后手段变成了目标。
173. 来自 2026-09-21 plan 189(reasoning part 由第一条 delta 打开)。**一道「先宣布再使用」的
   协议检查,只有在它比后面那道检查更早发现问题时才值钱;如果后面那道无论如何都会抓到,
   它就只是一条把合法流判死的规则。**这次是同一个函数上的第二次:第一次放宽的是 part 的
   `.done`(一台网关只关最后一个 summary part),当时就写下了判据——真正校验 reasoning 的是
   item 边界(索引连续 + 与最终数组逐字相等);这次撞上的是同一句话的另一半,**另一台网关连
   开帧都不发**,raw reasoning 的 `content_index` 只在 item 关闭时的 content 数组里出现过一次。
   放宽后那条流仍然被校验,只是错误从「unknown part」挪到一帧之后的「indices were not dense」。
   判据:**为一个结构性约束写检查前,先问它和 item/消息边界上那道全量比对是什么关系**——
   是更早发现(留),还是同一件事说两遍(删掉早的那遍,它只会成为兼容性债)。第二条,
   **同一条轨上「哪些帧是可选的」不能按事件名猜,要按那个字段还有没有第二个来源判**:
   message part 的开帧不放宽,因为 `output_text`/`refusal` 的身份只有开帧知道;reasoning part
   的开帧可以不要,因为文本在最终数组里还有一份。第三条,**一个只在某一家网关 × 某个模型上
   出现的形状,不是边缘情况**:用户的默认 provider 就是它,这条组合此前每一轮都死在第一条
   delta 上,而仓库里那 46 条 Responses 契约测试没有一条覆盖 raw reasoning 通道——
   **没有实测形状的通道,测试只会照着规范写,规范正是最不像真实网关的那一份**。

174. 来自 2026-09-21 plan 190(表停住就把它还给模型)。三条,按意外程度从大到小。
   **(a) 提示词里一条完全合规的规则,可以把一个能力关到永远不触发。**
   `BASE_SYSTEM` 那句「send it in the same round as the work it describes, never as a
   round of its own」是防刷表的,没错;但模型**第一次**该建表的时刻,恰好是「计划刚成形、
   这一轮还没有任何 work 可以捎带」——按字面它就不该发。于是观察到的现象是「模型列了六条
   候选、一条都没建」,而它的行为**完全合规**。判据:**给工具写「什么时候不要调用」的限制时,
   把这条限制代入第一次调用那一刻检查一遍**——防滥用的规则极容易顺手把入口也堵上,
   而这种堵法不报错、不留痕,只表现为「这个工具没人用」。修法也便宜:把"开列"和"更新"
   分成两句话,**session-stable、不动缓存、可能比整套注入机制先见效**。
   **(b) 同一段文本,放在上下文的哪个位置决定它能不能存在。**
   这条回灌只有几行,放进合成的第一条 user 消息(`injected_context`)也"只多几百 token",
   但那是缓存前缀的最前面,**每轮变化 = 整个会话的前缀每轮从头断**(plan 120 的采样:
   增量 0–2k 命中 97%,>20k 掉到 14%,且会连累随后几轮);追加在历史末尾就只是一个小增量。
   推广:**凡是"每轮可能变"的内容,位置的选择先于内容的大小**——一个字节的变动放错位置,
   比几千字节放对位置贵得多。round 边界这个口子还顺带给了第二重保证(不在请求中途、
   不会和 `tool_result` 交错),这也是为什么注入要和 `drain_inbox` 并排而不是另找地方。
   **(c) 参考项目能给形状,给不了数值;但查形状会改结论。**
   `refs/codex` 的 `update_plan` **根本不存状态**(handler 只发 UI 事件、结果一句
   "Plan updated"),它的 `core/src/context/` 那一排注入片段里没有 plan 这一项——整个赌注
   押在 `core/gpt_5_2_prompt.md` 的一整节规矩上;cc 则**做了**这件事,而且**空表照样提醒**,
   触发口径是「工具多久没被调用」而非「表多久没变」,同一张表还可以反复提醒。
   `refs/codewhale` 一条都没有。三家给的是**形状的分布**,数值(几轮)谁都推导不出来。
   但查这一趟改了结论:原本准备「空表不提醒」,而**空表恰恰是这条 plan 起因的那一档**
   (模型列了候选、一条没建=表是空的),按原方案起因那一半只剩提示词在管。判据:
   **开工时要定的数,先去看参考项目的形状再定,不要先定了再去找支持**——形状会告诉你
   哪一档是主战场,数值则老实承认没有推导、留给 dogfood。

156. **删一个原生工具的字段之前,要问的不是"仓库里谁在读它",而是"谁在断言它存在"——本机的 parity 语料验证器就是一个不在版本控制里、却会红的断言方。** plan 187 删 `blocked_by`:`make test` 全绿、`make check` 全绿,但 `make parity` 红。原因有两层,**第二层是第一层的放大版**:(a) 语料验证器不只校验对照产品的 fixture,它还**跑 kloop 自己的原生报告**并逐条断言——五个 task 工具的 schema 属性集合、blocker gate 的错误文案、`blocks` 反向投影的具体值,全是硬编码期望;(b) 它另有一份 static-evidence,把**行号区间**钉进 `core/src/tools/task.rs` 这类文件,删掉几十行就直接报 "range outside file"。两层都在 `refs/` 下、被 `.gitignore` 排除、**只在生成它的那台机器上**,所以 CI 跳过、别的机器跳过,红只红在这一台——最容易被当成"与我无关"漏掉。判据:改动**原生工具的 schema、错误文案或文件长度**时,`make check` 不是完整门禁,还要跑一次 `make parity`;语料在本机时它会红,更新它是一件**独立于 plan 的本机维护**(语料不可再分发,不进仓库),但必须当场说明白,而不是让下一个人撞上。plan 187 第四节坑 5 只问了"会不会动 matrix 行数/cells 数"(答案:不会,只改了一个 notes 文案),**问窄了**——真正会红的是原生报告断言和行号证据,下次立 plan 时判据要写成"parity 验证器会不会红",不是"生成物的计数变不变"。**后记(2026-09-24)**:同一件事又发生了两次，一红就红了两天。plan 192(删 accept-edits)与 plan 195(失败的 notebook_edit 不再清资格)都只跑了 `make check`,本机验证器仍期望 `plan → accept_edits` 与 `failure_cleared_qualification`。更糟的是 plan 192 在原生报告里留下了**写死的字面量**(`"approved_restored": "accept_edits"`、`"plan_modes": ["accept_edits", …]`、`"accept_edits": true`),报告于是一边说 `mode_events: [plan, bypass]`、一边说恢复到了 accept_edits——**自相矛盾，却没有任何测试会因此红**。修法:三处都改成从实际状态读出(`Mode::label()`、那次 check 的结果),本机验证器同步改期望(不进仓库)。判据补一条：原生报告里**任何描述运行结果的字段都不准写字面量**,字面量只会替被删掉的行为继续作证。**后记(2026-10-27)**:plan 242 让 `plan52_parity_tests.rs` 少了两行，又撞上 static-evidence 的行号区间。那 54 条 kloop 位置从不比对内容，区间早随代码移动对不上，只在文件变短时误报;经用户同意，本机校验器的 `verify_repo_location` 改为只查格式与文件存在(本机改动，不进仓库)。(b) 这类误报从此不再出现,(a) 原生报告断言照旧有效。

157. **一个能被"整体重写"的东西,它的"一致性"就该是一次输出的产物,而不是跨轮次的纪律。** plan 188 把五个 task CRUD 工具收成一个整表覆盖的 `todo_write`。判据不是"工具太多",也不是省 token——plan 74 的真实验收里两条 provider 路都把五个工具跑通了,模型**会**用。难的是**跨轮次保持一致**:CRUD 要它记住 ID、记住哪条在 `in_progress`、在对的时机发 update,而**没有任何东西告诉它表现在长什么样**(`TodoUpdated` 只进 TUI)。每一步都是独立决策,错一步表就漂,而且漂了没人纠。整表覆盖把这件事换了个位置:每次重述完整状态,**漏没漏、该不该标完成,写的时候全在眼前**。推广开来是:**当一个结构小到能一次写完,就不要给它设计增量 API**——增量 API 的正确性依赖调用方的记忆,而调用方是个每轮重新读上下文的模型。反过来也给了删字段的判据:`description` 上限 8 KiB × 256 行,整表重发撑不住,**它不是"有用但贵",是和新形状不相容**。

158. **删掉寻址能力,会连带删掉一些"只有寻址才能观测"的测试——这时候要删测试,不要把它改成永远为真的断言。** plan 188 之后,server 的 `task_graph_is_isolated_per_server_thread` 失去了证据:它原先靠"两个线程都拿到 ID `1`"证明 registry 不共享,而整表覆盖**共享与不共享返回的都是调用方刚发的那张表**。当时想过三条退路:(a) 弱化成"每个线程的写入返回自己的表"——那是一条不可能失败的断言,比没有测试更坏,因为它看起来还在守着;(b) 把 `revision` 放进工具返回值让它重新可观测——为了一个测试把一个模型用不上的字段塞进公开 schema,正是 plan 73 删 `owner` 时反对的事;(c) 删掉,并在留下的那条测试的文档注释里写清"这条性质去哪了、现在谁钉着它"。选了 (c)。判据:**测试的价值来自它能失败**;当一次重构让某条性质从这一层彻底不可观测,正确的动作是承认这件事并指向还能观测它的那一层(这里是 core 的 registry 单测 + 线程级 Config 的另外两条 server 测试),**而不是在原地留一具空壳**。

159. **复数名词是 schema 变更漏改的高发区,它不报错。** plan 188 把工具从五个收成一个,`BASE_SYSTEM` 里那句 "track the work with the task tools" 的复数当场就错了——但它是提示词,没有任何编译器或测试会说话。改动模型可见的工具集合时,除了 catalog、gate 表、dispatch 这些编译期会拦的地方,还要**grep 一遍提示词与工具描述里的复数、"五个"、"其中之一"这类计数措辞**;`context.rs` 的 `BASE_SYSTEM`、各 `*_def()` 的 description、以及互相引用的工具描述(比如某个工具描述里写"use task_get for the full description")都算。

160. **机械改名的危险不在编译器能抓到的地方,在注释和用户文案里。** plan 188 改名时用 `\btask\b → \btodo\b` 扫 `app.rs`/`render.rs`,误伤了 `Item::SubAgent { label, task }`、`Cell::Agent { agent, task }`、`Cell::BackgroundTask(task)`、`tokio::task`,还有 `Injected::Scheduled` 那句 `"scheduled task · {id}"`。**结构体字段编译器当场就报**,而注释("A panic in the worker task"、"drops task futures mid-await")和**字符串文案一个字都不会报**——`"scheduled todo · {id}"` 会一路静默走到用户屏幕上。判据两条:(a) 一个词在仓库里指几样东西,就不能用词边界全量替换,哪怕加了 `\b`;(b) 误伤发生后,**正确的动作是整文件全量还原、再逐条精确改回该改的那几处**,而不是在误伤堆里逐个挑——挑的成本是 O(误伤数),还原重来的成本是 O(该改数),而该改的通常少一个数量级(这次是 40+ 处误伤 vs 4 处该改)。顺带一条:改名还要同时看**名字的"在役/退役"身份有没有翻转**——`todo_write` 从退役名变回在役名,reserved 构造、reserved 测试、catalog-absence 列表三处要一起调,漏一处就红。

161. **"兼容"和"拒绝旧数据"方向相反,删之前先分清——删错一个,fail-closed 就变成了静默接受。** plan 188 收尾时按用户"代码删干净,不要兼容"扫了一遍,`grep -iE "renamed|retired|legacy|deprecated|compat"` 捞出来的东西分两类:(a) **真兼容层**——`reject_unavailable` 里 `task → run_agent` 那三条改名 `bail!`、`bash` 的 `run_in_background` 提示、`reserved_names()` 里的八个退役名,它们的存在是为了让**旧输入继续工作或得到特殊待遇**;(b) **看着像、实则相反**——`rollout.rs` 的"旧格式 route 行必须失败而不是修复"、`codemode.rs` 的"legacy Program runs cannot be resumed",它们是**拒绝**旧数据的 fail-closed 守卫,删掉等于让旧数据静默通过。判据是**方向**:这行代码让旧东西**能用**,还是让它**明确失败**?能用的是包袱,失败的是守卫。三条推论:(1) 删兼容层前确认替代路径仍然 fail-closed——`bash` 那条删掉后靠 `deny_unknown_fields` 报 `unknown field`,验证过才删;(2) **兼容层常常重复**,`run_in_background` 在 `mod.rs` 和 `bash.rs` 各有一条一模一样的,删的时候才发现;(3) 删完要留一条**负向断言**钉住"不要再长回来"(reserved 里没有 `task_create`、未知名统一 `unknown tool`),否则下一个人很容易又加一行——reserved 名单就是这么从 0 长到 8 的。

162. **一条"必须发生在 X 之前"的顺序约束,要落在被写的那个类型的写入口,不要落在调用方。** plan 191 的暂存位(本轮输入先不进历史,等这一轮真的产生了东西再入册):第一版设计在纸上列了四个"要记得先提交"的位置(hook 阻断、round 0 的 `drain_inbox`、压缩成功、采样结算),每一处都是一行加一句注释,而且**永远说不清有没有第五处**。把 `commit_staged()` 挪进 `History::record` / `record_provider_assistant` / `record_turn_terminal` 的第一行之后,四处里有三处自动消失——`drain_inbox` 用的就是 `record`,steer 消息天然排在输入之后,那个"round 0 要不要提前提交"的顾虑从头到尾是多余的。判据:**"A 必须在 B 之前"如果 B 只有有限个入口,就把 A 钉在那些入口里;钉在调用方的版本每加一个调用点都要重新证明一次。** 这也是为什么剩下那两个**不**提交的例外值得单独写注释——例外一旦从"调用方忘了"变成"入口明确不做",它就是可读的设计,而不是漏网。

163. **把不变量钉进写入口之后,要立刻去看"写入口里有没有一个,它的输入是用旧视图算出来的"——那个就是必须破例的地方,而且它会数据丢失,不是行为不一致。** 同上,`replace_all`(压缩)的替换集是从 `messages()`(不含暂存)算出来的,先提交暂存再替换 = 把输入交给一个从未包含它的重写 = **丢掉它**。同族的第二个是 `record_provider_usage`:它本身无害(账本条目,不占转录位置),但 `compact.rs` 正是在"算出替换集"和"装上替换集"之间记一条 usage(plan 81 定死的 `usage→compacted` 顺序),于是它顺带继承了同一个陷阱。第一版实现按"所有 persist 型入口都提交"写完,是 `accepted_summary_records_usage_before_compacted_marker` 这条既有测试红了才暴露出来。判据:给一个类型加"写之前先做 A"的不变量时,逐个入口问**"这个入口的参数是什么时候、用哪个视图算出来的"**——参数早于 A 计算出来的入口,A 会破坏它;这类破坏不是排序错乱,是静默丢数据,单测未必接得住。附带一条取舍:**能靠调整自己这边解决,就不要去动那个早有明确裁决的顺序**——把 `compact.rs` 那两行对调也能work,但 `usage→compacted` 是 plan 81 写死的,改它等于为了一个新功能去动一段与它无关的既有契约;改成"usage 入口不提交 + `absorb_round` 显式提交一次"之后,rollout 行序与改动前逐字节一致。

164. **判断"什么都没发生"要看流上来过什么,不要看历史里留下了什么——两者之间隔着一层筛子。** plan 191 要区分"esc 打断时模型一个字都没回"(整轮作废)和"思考了两分钟但一个字都留不下"(不能作废)。最顺手的判据是 `partial.is_empty()`,**错的**:`replayable_partial` 会筛掉未签名 thinking 和未派发的 tool_use,所以两种情况下 partial 都是空的。正确的量在 `sample_once` 本地——`blocks` / `text_accum` / `think_accum` 三个全空才是"流上一个字节都没来过"。推广:**凡是要判断"这一步有没有产生效果",先确认你手上那个量是原始产出还是过滤后的残留**;中间隔着筛子、归一化或投影时,两者的空集含义不同,而且通常是**过滤后的那个更容易拿到**,所以更容易选错。顺带一条测试设施上的推论:为此给 mock 加了 `DeltasThenGate`(流完 delta 再挂住)——现有的 `Gate` 只能造"一个字都没说"那一档,**造不出来的那一档恰恰是判据的分界线**,不补这个档位,这条判据就只有一半有测试。

165. **把一块代码搬进子模块,要提可见性的是"父模块伸手够它"的那几个符号,不是"它伸手够父模块"的那一堆。** Rust 的私有项对**定义它的模块及其后代**可见,反过来不成立——这条不对称在搬代码时会被反复忘掉,于是顺手把一片私有项都提成 `pub(crate)`,把内部形状变成 crate 的 API(本批纪律第 4 条正是防这个)。plan 177 把 stdio 传输从 `mcp/src/lib.rs` 搬进 `stdio.rs`:子模块要用根上的 `MAX_WIRE_MESSAGE_BYTES`、`Transport`、`McpTransportHealth::healthy`、`McpNotification::from_message` 等七八个私有项,**一个都不用改**(`use crate::X` 直接够到,连搬过去的 `#[cfg(test)] mod wire_tests` 里的 `use super::X` 也照样够,因为私有 `use` 声明对子模块可见);真要提的只有三个——`StdioTransport` 和它的 `spawn` / `over`,因为调用方 `McpClient` 留在父模块。**判据**:搬完把 diff 里每一处可见性改动挑出来,逐条问"是谁在够它"——答案是父模块或兄弟模块才留下,答案是"它自己的子模块"就是多改的,删掉重编译。同族的收尾动作是把 crate 的 `pub` 符号表搬前搬后各导一份对拉(`grep -rhoE '^\s*pub (fn|struct|enum|trait|const|type|mod|use) ...' | sort`),差异应当只有新加的 `pub use` 再导出行。**plan 178 是第二个数据点,结果更干净:三个共用校验(`validate_component` / `validate_private_file` / `read_opened_private_file`)留在父模块,一个都不用提——三个平台子模块 `use super::X` 直接够到;真提的只有子模块那一侧的契约符号(`pub(super)`)。搬完 diff 里可见性改动为零,就是这条判据落地的样子。**

166. **整个 crate 交叉编译不过,不等于这个模块的那个平台分支没法在本机验。** plan 178 要动 `cli/src/private_store.rs` 的 windows 与 fallback 两个分支,plan 写的是"windows 分支只能靠 CI"。实际拦路的不是 Rust:`cargo check -p <bin crate> --target x86_64-pc-windows-msvc` 挂在 `ring` 的 C 构建上(本机 cc 没有 windows 的 `assert.h`),和被改的那个模块毫无关系。那个模块自己的依赖只有 `anyhow` / `rustix` / `windows-sys`,**全是纯 Rust**。于是:在 scratch 目录里建一个 20 行的 crate,`Cargo.toml` 只抄那几个依赖(`windows-sys` 的 features 从 workspace 复制),`src/lib.rs` 就一句 `#[path = "<绝对路径>/private_store.rs"] mod private_store;`,`cargo check/clippy --target x86_64-pc-windows-msvc` 立刻跑通;fallback 分支(`not(any(unix, windows))`)用 `--target wasm32-unknown-unknown`,它既不是 unix 也不是 windows,正好落在那一支。两边零 error 零 warning——**unused import 这类只有交叉编译才看得见的错,CI 上就是红**,这一步不做等于把它留给 CI。三条配套:(1) `rust-toolchain.toml` 钉死了 channel,`rustup target add` 要带 `--toolchain <那个版本>`,否则加到了 stable 上、`cargo` 仍然报 "can't find crate for `core`";(2) **先把 harness 弄红一次**——往被测文件里塞一个故意的类型错误,确认它报出来,否则"全绿"可能只是根本没编到那个文件;(3) cargo 会缓存,重跑前 `cargo clean -p <scratch crate> --target <t>`,`touch` 是不够的。判据:**一个模块能不能单独交叉编译,取决于它自己的依赖树,不取决于它所在 crate 的依赖树**;平台相关的模块通常依赖极少,这条经常成立。

167. **"这个文件里一个 `#[cfg]` 都不许剩"是个比"把三套实现搬走"强得多的要求,因为最后一个 cfg 总藏在你没当它是平台代码的地方。** plan 178 的 facade 搬空三套实现之后还剩两处:(a) 共用函数 `validate_private_file` 的**函数体内部**有一段 `#[cfg(unix)]` 的 0600 权限检查——它看起来是"共用校验的一部分",实际是"什么叫私有"在三个平台上答案不同;(b) 一个 `#[cfg(any(unix, windows))]` 的四行 helper `private_file_name`,它不属于任何一个平台,而属于**两个**。还有第三处更隐蔽的:`PrivateDir` 的**字段**是 cfg 的(`file: File` / `path: PathBuf`),所以这个类型整个都留不下,只能退化成 `platform::Dir` 的 newtype。处理办法各不相同,但判据是同一条:**函数体里的 cfg = 契约里有一项还没被命名**(把它提成平台契约的一员,这里是 `validate_private_permissions`),**属性上的 `cfg(any(A, B))` = 这段代码在 A 和 B 各自都该有一份**(复制,四行的东西不值得为它在 facade 里破例),**字段上的 cfg = 这个类型本身是平台的**(facade 只能包一层)。反过来看,如果允许 facade 留一两个 cfg,这三处都会原地不动——**归零这个硬要求的价值不在"好看",在于它逼着你把没说清的平台差异一条条说出来**。

168. **两个档位如果只差管线里的一个 `if`,先去看那个 `if` 两侧的世界是不是真的不同——差别常常早就被另一层掏空了。** kloop 的 manual 与 accept-edits 的全部差别是第 9 层的"三个写工具 + 目标落在 cwd 内 → 免问";但第 6 层(sandbox auto-allow,缺省开,沙箱可写根就是 cwd + tmp)早就让 `bash: sed -i src/x.rs` 在 manual 档直接跑了。于是 manual 拦的不是"改工程里的文件",是"**用结构化工具**改工程里的文件"——它在拦工具,不在拦写盘,而模型随时可以换 bash。**判据:一个开关的价值,按"关掉它之后同一件事还有没有别的路做得成"来算,不按它自己那条路上拦下过多少次。** 第二条推论是删档位的判据:manual 唯一真实的收益是落盘前那个阻塞的 diff 复核点,而 `[permissions].ask = ["edit_file(**)"]` 在更上面一层完整还原它(第 5 层,永不进记忆缓存,还能只盯一个目录)——**一个档位如果能被一行配置还原,它就不配当档位**;能被一行还原的是"偏好",档位要留给一行表达不了的"围栏"(deny / plan / bypass 各自都是)。合并之后规则也终于能一句话说清:**kloop 自己能框死在 cwd 内的结构化写不问,框不住的照问**——围栏是**调用**的属性,不是用户拨的旋钮,所以它该是一层,不该是一档。

169. **改一条"什么从此不再询问"的规则,真正的改动面不在枚举和调用点,在那批"随手挑了一个会问的调用"的测试。** plan 192 删 `Mode::AcceptEdits`,编译错误全是机械替换;`cargo test` 之后红了 9 个,外加 1 个**挂死**——`fs.rs` 的审批测试在等一个再也不会来的审批,那里的 1 秒超时罩的是"收到请求",不是"整条调用",于是整个 test binary 卡住、输出一片空白,只能 `sample <pid>` 看栈才知道卡在哪个测试。这 9 个里没有一个是在测权限档位:它们要的是"一个会走到审批器的调用",而 cwd 内的 `write_file` 以前恰好最顺手。**判据:这类改动先把测试里"拿该调用当会问用"的地方全找出来,逐个问它到底要什么**——要"一个会问的调用"就换越界路径(`/elsewhere/x.txt`),要"这个工具会问"就加 `ask` 规则;后者恰好是用户想恢复复核时写的那一行,测试顺带成了逃生口的活证据。**第三种更隐蔽:改测试设施自己的 cwd。** server 那三个协议测试(approval 往返、steer、busy/interrupt)都建立在"这条写挂在审批门上",但它们同时断言 `approvalScopes == ["once","workspaceSession"]` 且 `rememberRules` 是数组——而 `ask` 规则走第 5 层、**不带记忆项**,加规则能让它们不再挂死,却把测的东西悄悄换成了另一样。正确的改法是把那个共用 `factory` 的 gate cwd 挪到测试不写入的目录,让那条写重新落回第 12 层。**判据:修一个"不再询问"引起的红,先看这条断言究竟要哪一层的询问**——同样是"问了",第 5 层和第 12 层递出来的请求对象不一样。还有第三类不会红、只会静默劣化:`write_file(src/**)` 这种**允许规则**在 cwd 内从此够不到(第 9 层在它上面先放行),它不报错也不失效,但已经是死规则——测它的用例要一起挪到 cwd 外,否则测的是"两条路都放行"而不是那条规则。附一条验证纪律:`make check 2>&1 | tail -60` 的退出码是 `tail` 的,后台任务回报的"exit code 0"因此是假的,9 个失败差点被当成全绿;**门禁要么不接管道,要么自己 `echo "EXIT=$?"`**。

170. **一个信任边界的论证对一个面成立,不代表对另一个面成立;说"我们不需要那道门"时,要按对方那道门挡的**每一项**去对照,而不是只论证自己最强的那一项。** 教训 51 当年论证 kloop 不需要 workspace trust,理由是"kloop 不读仓库里的配置(plan 46 删了 cwd config),恶意仓库改不了闸门"——这条今天依然成立,但它覆盖的只是**策略面**。同一个陌生仓库从**指令面**照样进得来:`AGENTS.md` / `.kloop/rules/*.md` / `AGENTS.local.md` 进系统提示,项目级 skills 对模型可见且可由模型自己激活,skill 正文里的 `` !`cmd` `` 内联是**真执行**的。判据:**一个安全论证的边界,就是它枚举过的面**;没被枚举到的面不会因为论证漂亮就自动安全,所以论证要以"对方这道门挡的清单"为提纲,不以"我方最强的那条性质"为提纲。第二条推论:plan 192 把 cwd 内的写改成不问之后,这个缺口的代价变大了——**放宽任何一道围栏时,要把所有"因为有那道围栏所以不用管"的旧结论重新过一遍**,plan 193 正是那次重过的产物。

171. **验一个 TTY 上的一次性提示,不能用 `printf 'y\n' | script -q /dev/null <cmd>`。** `script` 会把管道的 EOF 抢在答案前面送进 pty,`read_line` 拿到 0 字节,于是"回答 yes"被代码当成拒绝——现象是提示打出来了、然后什么都没发生,看起来像"信任没落盘、功能没实现",而实际功能是好的。plan 193 的 accept 路径第一轮就这么误判了一次。正确做法是自己开 pty:`pty.openpty()` 把 slave 交给子进程当 stdin/stdout/stderr,**等提示符真的出现在 master 上**再写答案,再等进程自己的下一段输出。判据:**交互式提示的验证必须"等到提示出现再作答"**,任何把答案提前塞进管道的写法都在测另一件事(测的是"EOF 时怎么办",而那恰好是个合法但相反的分支)。同族的反面用法仍然有效:验**拒绝**路径时管道就够了,因为 EOF 和拒绝的期望结果一样——这也正是它骗过人的原因,**拒绝路径先绿会让人以为这套手法可用**。 另一半代价在既有测试上:**把一个提示加进启动路径,等于给每一条真二进制 e2e 换了第一屏**——`plain_pty` / `tui_pty` 共用的 pty fixture 24 条全红在 "boot timed out"。修法不是教它们去回答(那会改掉每条用例的转录,而它们测的是 boot 之后的事),是**让沙箱一开始就处于已回答的状态**:用真的 `WorkspaceIdentity::resolve` 算出 id、手写一份 `trust.json` 进临时 HOME。顺带这份手写文件还成了读路径的交叉验证。

172. **给用户看的文案里"我们会读哪些文件、会做哪些事",要去代码里数,不能照 plan 或本文件的旧记载写。** plan 193 的信任提示第一版写的是"kloop 会读 AGENTS.md / **CLAUDE.md** / .kloop/rules",照的是 plan 13/32 的"AGENTS.md 为主、CLAUDE.md 兼容回退"——而 `context.rs:70` 只有 `AGENTS.md` / `AGENTS.local.md` / `.kloop/rules/*.md` 三个名字,`git log -S 'CLAUDE.md' -- rust/` 在整个历史里一条都没有。用户一句"不读 CLAUDE.md 了吧"当场戳破。这不是普通的文档过期:**一个安全提示如果把范围说大了,用户是按那句话决定信不信任的**,说大和说小一样是错的(说小更危险,说大会让人以为自己在防一件根本没发生的事)。判据:**任何面向用户的"我们会/不会做 X"的句子,落笔前 grep 一遍那个 X 的字面量**;`docs/` 和 HANDOFF 的历史段落是当时的裁决,不是今天的行为,它们连"这条后来被撤销了"都不会告诉你。

173. **全仓批量改名有两个不报错的坑:平台工具静默不匹配,和被当成 typo 改掉的负面样本。** 这次把落盘与协议的 JSON key 从混用 camelCase/snake_case 统一成全 snake_case(48 处 serde 标注 + 376 处字符串字面量 + 73 处 Rust 标识符),两个坑都踩了。**第一个:macOS 的 BSD `sed` 不认 `\b`**——`sed -i '' 's/\bprimary_model\b/model/g'` 一处都没改,但退出码 0、接着 `cargo build` 也全绿,于是"编译通过"成了改完的伪证据,直到 `grep` 复查才发现 17 个文件原封不动。判据:**批量改名必须数出替换条数并回 grep 一遍,不能拿编译或测试通过当完成的证据**——"一处都没改"同样编译通过、同样测试全绿;要用 `\b` 就直接上 Python 的 `re`,别赌平台上那个 `sed` 是哪一版。**第二个更隐蔽:fail-closed 测试里"故意写错的字符串"会被一起改对。** server 的 `read_surface_params_fail_closed` 有一条 `("config/read", json!({"threadID": "x"}))`——大写 D 是**成心的错拼样本**,验的是参数名拼错必须被拒;批量表把它当 typo 修成了 `thread_id`,于是这条用例从"错拼被拒"变成了"合法输入被查找",红在 -32000 vs -32602 上。它红了是运气好:同族的负面样本如果恰好还落在被拒的分支里,就会**静默变成测另一件事**。判据:**改名前先把测试里的负面样本挑出来**(`deny_unknown_fields`、fail-closed、`assert!(…is_err())` 附近的字面量),改名后它们要跟着换成新的错误写法——这次就是把那条换成 `{"threadId": "x"}`,让它继续证明"废弃的 camelCase 名字不再被接受"。附带一条命名结论进了 DESIGN.md:**Rust 项目里 `rename_all = "camelCase"` 是净负债**,统一的形态不是把它改成 `"snake_case"`,而是**整条删掉**(serde 对 struct 字段的默认就是 Rust 的 snake_case),只有 enum 为了把 variant tag 从 PascalCase 降下来才需要显式写;另外 **flatten 会剥掉字段的上下文**,`ProviderRouteReceipt` 平铺进 rollout 行后 `revision` 与别处的 `route_revision` 是同一个数却两个名,所以 flatten 的负载字段名必须自带限定(现为 `route_revision`/`route_boundary`),嵌在 `route` 对象里的那份则不需要。

    **同批的第三个坑(加格式版本时踩的):给追加型格式加文件级元数据,加一整行的代价不在写入端,在所有断言具体 id 的测试上。** `session_format` 独立行的方案实现完只花了几分钟,`cargo test` 红了 **30 个**——不是逻辑错,是每个文件都多一行,内容行的 seq 从 `#1` 变成 `#2` 起,`assert_eq!(lines[0]["id"], "session#1")` 这类断言成片失效。换成挂在第一行 envelope 上的 `format_version`(和 `subagent_of` 同一个"只在第一行"的模式,在 `next_meta` 里盖章,新构造路径想漏都漏不掉)之后只剩 1 个红。判据:**append-only 格式里"每个文件一条"的元数据优先挂到既有的第一行上,不要新开一行**——新开一行改的是所有行的位置,挂字段只改一行的内容。剩下那 1 个红同样有价值:server 的 `legacy_session_without_route_timeline_is_rejected_without_migration` 靠 `.lines().skip(1)` 造"老会话",**它依赖的是"第一行恰好是路由行"这个巧合**,于是新版本字段一进第一行就被连带删掉,拒绝理由从"没有路由时间线"变成"没有格式版本",测试测的东西被悄悄换掉。改法是解析成 JSON、显式 `lines.remove(0)` 再把 `format_version` 补回新的第一行——**负面样本要精确地只缺它想缺的那一样**,靠位置巧合拿掉的东西,下一次格式变化就会多拿走一件。

    **第四个坑是"改彻底了吗"这一问本身:一次扫描只覆盖一种书写面,而同一个 key 在仓库里有五种写法。** 第一轮我用 `"[a-z]...[A-Z]..."` 扫带引号的 JSON 字面量,改完全绿、提交了;用户追问"都改彻底了吗",按另外几种面重扫,又捞出 30 多处,其中三处是**真 bug**:① `rollout.rs` 的 `future_provider_revision_in_message_provenance_fails_closed` 用 `raw.replace("\"routeRevision\":2,...")` 改写落盘再验拒绝——旧 key 已不存在,**replace 匹配不到任何东西、原样写回**,而它前一行的断言本来就是 `is_err()`,于是第二个断言变成第一个的重跑,**静默、全绿、什么都没测**;② `args.rs` 和 pty 夹具里手写的 `project.json`/`trust.json` 还在写 `projectId`/`grantedAt`,产品侧已经写 snake——这两个文件一个只被读 `anchor`、一个是 write-only,所以夹具和产品分叉了也没人红;③ `ask_user_question` 的 **description 文字**里写着 "Use multiSelect",而同文件的 schema 已是 `multi_select`——**模型读到的两半自相矛盾**。判据:**"全仓统一某个名字"要按书写面分别扫,至少五面**——`"key"`(JSON 字面量)、`\"key\"`(手写 JSON 的转义引号,第一轮就漏在这)、`'key'` 与 `` `key` ``(错误消息与文档注释)、Rust 标识符(`\bkey\b`)、以及**源码里根本不出现的名字**(serde `rename_all` 生成的,只能靠 DESIGN.md/测试输出反查)。第五面最阴——`scheduledTasks`、`highWaterSeq` 这些在 .rs 里一次都搜不到,是拿 DESIGN.md 里的 JSON 示例去对照才发现的。附带一条:那次重扫的噪音里,`\nTWO`、`dwProcessId`、`globalThis`、`aGk=` 分别是换行拼接、Windows API、JS 代码和 base64,**排除清单要一条条判过来源**,不能按"看着像外部的"一刀切——`multiSelect` 混在这堆里差点被当成 JSON Schema 关键字放过。

    **第五个坑,也是唯一靠静态扫描永远抓不到的:排除清单是按名字写的,归属却是按位置定的。** 用户再问一次"再扫一遍确认",我把白名单里每一项按**出现位置**重判,当场翻掉三项:`protocolVersion`/`serverInfo`/`clientInfo` 我按名字归进了"MCP 规范,保留"——但 **kloop 自己的 `initialize` 握手也用这三个名字**,它只是借了 MCP/LSP 的形状,归属是 kloop;`mcpServers` 同理,而且 kloop 根本不读 `.mcp.json`(MCP 配置从 TOML 读),那个键是 server capabilities 里 kloop 自己的;`nextCursor` 是 `thread/list` 的分页游标,与 MCP 客户端跟随外部 server 分页的那个同名不同主。三项都在白名单里,所以**前两轮静态扫描一次都没报过它们**。抓到它们的是**运行时验证**:起一个 `--serve --mock`,发真请求,把回来的每条 JSON 递归提 key——第一条就是 `{"error":"unsupported protocolVersion ''"}`,因为我按新规范发了 `protocol_version` 而服务端仍读旧名。判据:**"改彻底了吗"最后一步必须让程序真跑一遍,拿它实际吐出的 JSON 提 key**,静态扫描的盲区恰好就是你亲手写进白名单的那些名字,而白名单里最危险的是**同时存在于两个面的名字**——判它归谁,要看 `crates/mcp/` 里有没有同一处,不是看名字像不像规范词。收尾的三面证据:headless NDJSON 23 个 key、server JSON-RPC 100 个 key、rollout 落盘 20 个 key,camelCase 全为零;MCP 那一面靠 `crates/mcp` 的 wiremock 夹具断言原样保留。

174. **"这两个文件有重合"不是合并的理由,合并的理由是"两个写者谁都不会抹掉对方";而判断它的那一步,先问这个文件的每次写入是不是建立在上一次的内容之上。** plan 196 把 `trust.json` 并进 `project.json`。用户提的第一条是重合,第二条才是要害:**`trust.lock` 护的是一次写入、而且没有任何代码读回来的文件**——两个并发的 yes 写出的字节除了秒级时间戳完全一样,`write_atomic` 本身也不会写出撕裂文件,私有权限校验在 `PrivateDir::open/ensure/write_atomic` 里、跟那把锁无关。**判据:上锁的前提是"有人会读回来再写回去"**(`permissions.json` 的锁护的是去重 + `revision+1` 的真 RMW,那把得留);只写一次的文件,锁是仪式。顺着这条判据去合并,才看到真正的拦路石:`project.json` 当时是**每次启动比对后重写**,于是"grant 写进去、紧接着 `ensure()` 抹掉"是同一进程首启必现的。改成"**建一次,此后只读**"之后,没有覆盖、没有读改写,也就没有锁——**我第一轮反对合并的论证是真的,但它证明的是"保留重写逻辑时不能合并",不是"不能合并"**。可复用的一条:**反对一个方案之前,先确认反对的是方案本身还是它附带的一个前提**;前提可去时,反对也就没了(这次那个前提就是"那个字段需要更新逻辑")。支撑"建一次"的是一个更小的观察:**一个字段如果是从别处确定性推导出来的,它既不需要更新逻辑,也不需要锁**——`ProjectId` 就是 `hash("p1_", domain, anchor)`,**anchor 是 id 的哈希输入**,id 定了 anchor 就定了,所以旧代码里那句"读回来比一遍字符串、不一样才写"是防御性的、不是承重的。改成"读得出来且 `project_id` 与本次相同 → 一个字都不写",顺带把两种坏情况都收进同一条规则:缺席或读不出来 → 写(自愈还在),写着别人的 id → 写(身份守卫还在)。两条测试正好各锁一头:`a_label_that_already_names_the_project_is_left_alone`(带 `granted_at` 的标签一字不改)和 `a_foreign_or_unreadable_label_is_repaired`(空文件 / 半个 JSON / 别人的 id 都被重写)。最后一条值得单独记:**合并两个写者时,要接受"字段集合取决于谁先建这个文件"**——交互式首启的文件有 `granted_at`,headless 首启的没有,而后者正好是实话("有人跑过,没人被问过")。这在两个字段都只供展示、两个读点都宽松时才成立;若将来有人往这个文件里加一个**被读回来做判断**的字段,这条就失效了,那时要么回到 RMW + 锁,要么换文件。

    **同批复审逮到的两条(都在 174 的论证上,所以记在这里):①"派生值不需要更新逻辑"这条只在每个写入点都真的自己派生时成立。** 我论证 anchor 不用重写,靠的是"它是 `ProjectId` 的哈希输入"——这对 `WorkspaceIdentity` 自己算出来的那份成立,但合并之后 anchor 改由 CLI 在**另一个调用点**独立传进来,于是失效模式从"数据漂移"换成了"代码传错",而写错就是永久的、且 anchor 恰好是 `buckets()` 唯一读的字段。修法很便宜:跳过条件从"`project_id` 相同"改成"`project_id` **且** `anchor` 都相同"(`granted_at` 仍不在比较项里,所以承重点不受影响)。**判据:一个值即使是从别处确定性推导出来的,只要它被第二个写入点独立传参,就要按"可能传错"来防**,自愈一行比信任一个跨调用点的前提便宜。②**两个写者写同一个文件,必须对文件模式达成一致——当其中一个是通过会校验模式的读者写回去的时候。** core 用 `std::fs::write` 建标签(0644),CLI 的 grant 走 `PrivateDir::write_atomic`,而那个写路径第一步就是读回来做 `validate_private_permissions`(`mode & 0o077 != 0` 直接 bail)。触发窗口正是"人盯着提示想"的那段:并发的 `--headless`/`--serve` 建好 0644 标签后,答 yes 失败,而且打出来的提示("下次会再问")是**假的**——`ensure_project` 早把目录建出来了,判据是目录,下次根本不会问。三条可复用的:（a)**"两个写者"的检查清单里要有模式,不只是字段**;（b)**一句面向用户的"接下来会怎样"必须按失败发生在哪一步分情况写**,不然它就在最需要它准确的那条路径上说反话(教训 172 的同族);（c)**夹具比产品更严是一个信号**——pty 夹具自己写完还补了一句 `set_permissions(0o600)`,产品却没有,那个不对称就是 bug 的位置。这条修复用"先弄红一次"验过:把 `0o600` 改回 `0o644`,新加的接线测试就红在 `project label contains credentials; restrict it to mode 0600` 上,逐字命中。附带一条同族发现:DESIGN.md 里我写的"a single write of a file nobody reads back does not [need a lock]"与同文档上一段的 `read_project_anchor` 直接矛盾——**写"没人读它"之前,先 grep 一遍这个文件名的读点**;准确的说法是"没有任何读点拿那个字段做判断"。

    **复审第二轮的收尾,一条值得记的判断:该不该为了"别丢东西"把 RMW 请回来,看的是那个字段有没有读点。** 上面第①条把跳过条件从"`project_id` 相同"改成"`project_id` 且 `anchor` 相同",副作用是**修复整份重写会把 `granted_at` 顺手丢掉**——而它记录的正是"这里有人答过 yes",修一个无关字段时把它抹掉是没人要求的损失。复审给了两条路:补一句"修复会丢授权时间"的说明,或者把字段带过去,并指出后者"等于把 RMW 语义请回来"。用户选保留。**这条反对意见在这里不成立,判据是两条:(a) 没有第二个写者会并发改这个字段**——grant 只在目录缺席时发生,修复只在目录存在时发生,两者按构造互斥(仅剩 grant 的 mkdir 与写之间那微秒级窗口,而且那一侧丢的也只是字条);**(b) 没有任何读点拿它做判断**,所以最坏结果是一次竞争丢掉一个给人看的字段,不是丢掉一个决定。**推广:判断一个 read-modify-write 要不要锁,不看它是不是 RMW,看它改的那个字段有没有"并发写者 + 读点"这两件事之一**;两个都没有时,RMW 只是"顺手带上一个别人写的字段",而丢掉它的代价(一条永久消失的人工记录)通常比带上它的复杂度更高。

175. **一道门禁如果自己去取"最新版"的工具链,它测的就不止是你的代码——`-D warnings` 会把工具链的版本差判成你的失败。** 仓库推上 GitHub 之后 CI 跑了 9 次、9 次全红,而且每次都红在同一步:`cargo +stable clippy --locked --workspace --all-targets --all-features -- -D warnings`。仓库 `rust-toolchain.toml` pin 的是 1.96.1,workflow 里那句 `dtolnay/rust-toolchain@stable` 取到的却是当时的 1.98.1,新版本新加的 lint 于是在一个**本机复现不出来**的工具链上报错——`make check` 永远绿,因为它跑的是 pin 的那个。判断不用看日志:同一个 workflow 里 pin 1.96.1 的 MSRV job(还跑了 `--all-targets --all-features` 的 check)从头到尾是绿的,**坏的不是代码,是门禁自己的版本选择**。判据:**门禁的工具链要和开发者本机的是同一个版本**——要么两边都 pin,要么两边都取 stable 并接受每次上游发版都得跟一轮;混着来的时候"红"这个信号会退化成"上游又发版了",而它恰好长得跟真的回归一模一样。附一条取证手法:远端 job 的日志匿名取不到(`actions/jobs/<id>/logs` 对未认证请求 403),但 `actions/runs/<id>/jobs` 公开可读,里面每个 step 的结论都在——**"红在哪一步"加上"哪些 job 反而是绿的"**,不用日志就够定位到工具链漂移。结局是用户判「目前不需要 CI」,`.github/` 整个删除(2026-09-22):`make check` 成为唯一的门,而 **Linux 与 Windows 从此没有任何东西在跑**,平台分支类的 plan(179 是第一条)要把这件事算进验收口径里。

176. **一个"可选的补充信息"字段,只要它的种类靠调用点约定而不靠类型,每个消费者都会各自猜一遍——而且会猜出同一个错。** `ConfirmRequest.preview: Option<String>` 当初只有 diff 一个来源,于是三个前端都把"有 preview"直接读成"这是一个 diff":TUI 走 `diff_stats_line` + `diff_preview_lines`,plain 走 `color_diff`,**server 干脆拿 `preview.is_some()` 当 command/file_change 的判别式**(注释还写着"A file change carries a diff preview; nothing else does",落笔时是真的)。plan 37 后来让 `exit_plan_mode` 复用这个字段装计划全文——**一次没有改任何消费者的新增用法**——三处同时开始说谎:markdown 的 `- 列表项` 被染成删除色、顶上多一行假的 `+0 -7`、计划审批经 wire 报成文件改动。三条可复用的:**(a) 判据是"这个字段的语义是不是只有一种"**,只有一种的时候 `Option<String>` 没问题,**第二种出现的那一刻就该换成带种类的枚举**,而不是指望每个消费者去读新的调用点;**(b) 种类由生产方给,不由消费方猜**——core 知道自己刚构造的是什么,前端只拿到文本时除了猜没有别的办法;**(c) 一条"今天为真"的注释会变成一条错误的规范**,那句"nothing else does"正是 server 把判别式建在上面的理由。附:改成 `Option<ConfirmPreview>` 之后编译器把所有构造点全指出来了,几十处 `preview: None` 一个字没动——**枚举换在 `Option` 里面,`None` 侧的代价是零**。

177. **往一个"不许提交进 scrollback"的名单里加东西之前,先确认那个名单不是另一条机制的开关。** plan 194 本来要让"待答的计划 cell"不可提交(`is_committable` 返回 false),理由很正当:冻进原生 scrollback 的计划会永远缺一个 ✓/✗。写完才看见 plan 99 的 `head_freeze_lines` 第一句就是 `if cells.len() < 2 || head_live || !is_committable(&cells[0]) { return frozen; }`——**同一个谓词既管"整块提交"也管"行级冻结"**,而行级冻结正是"一个比视口还高的 cell,把溢出的那几十行送进 scrollback"的唯一通道。于是那条"保护"的净效果是:一份 47 行的计划在 20 行的终端里顶部被剪掉,**既不在屏上也不在 scrollback 里**——正是这条 plan 要消灭的那个失败,原样复活。取舍最后按"能看见 > 有标记"定:一份在答复之前就滚走的计划少一个标记,而它已经滚出视线了。判据:**一个 `fn is_x(…) -> bool` 被多处调用时,加一个新的 false 分支等于同时改掉所有调用点的行为**——grep 完调用点再动,尤其当它的名字听起来像在描述性质(committable)而实际上在当开关用。

178. **"同一时刻可能有几个?"这个问题,答案常常已经被别处的一个 flag 定死了,不必再为它建索引。** TUI 要在审批答复时回头盖章那个计划 cell,直觉是"排队的可能有好几个,得给 cell 发 id、在 `PendingInteraction` 里存索引、还要在 `drain_committed` 里跟着 rebase"(那里已经有六张 index map 在做这件事)。实际不用:`exit_plan_mode` 的 `is_concurrency_safe` 是 **false**,同一轮里两个 `exit_plan_mode` 是串行执行的,第二个弹层要等第一个答完才出现——**"最老的那个待答 cell"就是精确匹配**,一个 `iter_mut().find(…)` 解决,和既有的 `seal_thinking`("最新的那个未封口 Thinking")是同一个写法。判据:给"要回头改哪一个"设计索引之前,先去找**已经存在的并发约束**(并发安全表、depth gating、FIFO 顺序);约束够紧的时候,位置本身就是 key,多一张索引表只是多一处要在 `drain_committed` 里维护的东西。

179. **一条可以不做它要求的事就能满足的规则,不是安全规则,是过路费——而"参考项目都这么做"在没人面对过这道题时不构成论据。** plan 195 要放宽 `edit_file` 的"读过且没变过":六个参考里有读戳的三家(claude-code、deepseek-harness、CodeWhale)**3/3 都拒 stale 编辑**,另两家(codex 的 `apply_patch` 靠 context 行 + fuzzy 匹配,grok-build 的主 `edit`)**连读戳都没有**。看起来是 0/3 的反对票。但**三家都用同一条新鲜度规则同时管整文件覆写和带锚编辑**——共用一张读戳表、一个 observed version、一个 tracker,所以它们从来没有做过这个决定。kloop 在 plan 155 已经按读的覆盖面把准入判据劈成 `CompleteFile` / `AnyRead` 两半,新鲜度沿同一条轴分家是**把已有判据讲一致**,不是发明新规矩:覆写一个变过的文件是丢掉别人的改动,换掉一个当前仍然唯一存在的字符串一个字都没丢。**判据:"别人都这样"要先问"别人的形状里有没有这个分叉"**,没有分叉就不是同一道题。承重的论证只有内部那条——那道门读任意 30 行就能重新盖章,而那 30 行可以完全不含 `old_string`。**附带一条自己的错**:plan 195 第二节原本引了两条先例支持放宽,开工时重查**两条都不成立**(deepseek 的 `fs/observed` 是"落盘刷新读戳",与放宽无关;claude-code 的 `edited_text_file` 是另一个方案的先例)。**写进 plan 的先例,开工时要重新打开来看一眼**——引的时候看的是"它也碰了这个地方",落地时要的是"它也做了这个决定"。**顺带确认了一条真正的先例,是顺序上的**:deepseek 的 `edit-intent` 只拒"从没读过"和"确认不存在",stale 交给写入当 CAS 基准,于是它永远先把锚的结论(不中/多处,各带行号)告诉模型,**从不发生 kloop 那两次失败的形状:锚是好的却先被 stale 拦掉、锚的结论根本没算出来**。

180. **取消一个"无条件"的清除动作之前,先找出那条依赖它做恢复的路径——它通常不在你要改的那个工具里。** plan 195 顺手要修的第二件事:mutation 开始前会无条件清掉读戳,于是一个 `old_string` 写错的 edit 会毒死同一轮后面所有对这个文件的 edit(一个根因两种诊断)。五个参考没有一家在失败时清读戳,看着是纯改进,我先估成"五行"。真正的拦路石在 `write_file`:"读过之后文件被删"这一支靠**忘记**来恢复——读一个不存在的路径什么都不记,留着读戳就等于永久拒绝,再没有办法解除。两条可复用的:(a)**判据要问文件,不要让每个失败自己声明。** 原本想给 `commit_mutation` 造带类型的错误、让每个 `bail!` 各自表态"我有没有写"——那要给八九个失败点逐个下判断,每个都是一条要测的小不变量。改成失败之后问一句"这个路径还在不在",在就把读戳放回去:自证正确,而且**自动把该忘的那几支处理对了**(文件没了打不开、被并发提交重写过的槽位已经非空)。(b)**"放回去"必须带空位条件。** 并行批次里 A 提交成功刷新了新读戳、B 随后失败,若无条件放回就是用更老的读戳顶掉更新的那份;`FileState::restore_cleared` 只在槽位为空时写入。另:这条顺手推翻了 plan 57 第 77 行的"失败保守清除旧资格"(只写了"保守",没写挡什么)——**一条只有"保守"两个字做理由的旧决定,就是下一个人要付账的地方**。

181. **拆掉一道门之前,先看门后面那道有没有测试——被拆的那道往往是它唯一的测试。** plan 195 之后 `edit_file` 的新鲜度只剩写入前的 CAS(`verify_target_unchanged`),而它的 version 分支**此前一条测试都没有**:没有任何普通测试能在"kloop 读完字节"到"kloop 把替换 rename 进去"这个窗口里改文件,于是那条分支一直靠上游那道准入检查顺手挡住了才没出事。加一个 test-only `CommitFault::ChangeTargetBeforeRename`(注入一次对目标的改写)才把它钉住。**判据:一条"行为一字不变"的验收项,要用测试证明,不是用没改代码证明**——没改代码只说明它还在,不说明它还对。

### plan 195 记的两笔账(2026-09-22,都未立 plan)

- **每轮回读 + diff 注入 → plan 197 ✅ 已做(2026-09-23,6c37114),做的是"点名不给内容"那一版**:轮次边界上点名读过且字节变了的文件,每读一次最多说一次,形状照 plan 190 的 todo 提醒(一条普通 user 消息,不动 rollout 格式)。细节与重切的数见 plan 197 第八节、DESIGN.md 文件工具那段。以下是立 plan 时的记账,保留:量的结果:191 个会话里 stale 真的拦住 mutation 只有 **7** 次,而"bash 既写又提到已读文件"有 **245** 次、分布在 **62/191** 个会话——**事件常见、几乎从不被发现、模型从不被告知**。于是 plan 197 的裁决是**点名不给内容**(轮次边界上 stat 一遍读戳表,内容指纹变了的点名路径,约十几个 token),**不抄**对照产品的自动重读+diff 注入:它的 stale 是硬拒绝,提前喂内容省的是一整个往返;kloop 在 plan 195 之后只买信息量,就该按信息量付费。**唯一挡住开工的点是注入位置**(现成的 `reread_advisory` 骑在 tool result 上以保证 replay 可复现,而本条的提示不属于任何一次 tool result),选"自己占一条 history"会动 rollout,得先问用户。**顺带记一个我犯过的坑**:那两个数横跨 plan 155/195 前后,正是 `scripts/tool-usage.py` 开头第一条坑("按常量变更的日期把语料切开"),所以它们只是数量级——plan 197 第一件事是用那个脚本重切。下面这段是当初的记账,保留:(claude-code 的做法)。它每个**工具轮次**(不是每个用户回合)扫一遍读戳表,mtime 动过的文件自动重读,把 diff 片段当附件喂给模型并刷新读戳。真实会话那次 `gofmt -w` 与 edit 分在两轮,**它第一发就成**。这是唯一真正补上 plan 195"只说变过了、给不出 diff"那一半的做法;代价是每轮对每个读过的文件 stat 一遍、变了就整文件重读进上下文,在 fmt/codegen 密集的会话里是持续 token 开销(claude-code 有整条压缩流水线兜着)。kloop 的 `ContextReads` 有一半地基,没有回读注入。**plan 195 是地板(锚成立时不该被拒),这条是地板之上的信息量。**
- **`edit_file` 的参数面:查完的结论是不动**(2026-09-22 同日查完,三条各自的理由都落在代码或实测上,**不是"以后再说"**)。
  - **别名:先判"不做",**用户一句「能兼容一下吗」**改成做了**(2026-09-22 同日)。我的反对理由是实测发生率 0(真实会话 50 次 `edit_file`,2 次失败都是 stale 门,参数名错 0 次),加一层容错是修一个没发生过的故障;用户拍了就做,理由也成立——**翻译一个无歧义的同义词严格优于拒绝它**(模型要的那次编辑就是发生的那次编辑),而且 schema 仍然只登记一个名字,没有教给模型任何新拼写。**落点是 `normalize_tool_uses`**(`tools/mod.rs`),和 `call_tool` 信封的解包同一道缝、同一个理由:并发分批、hooks、权限门、审批 preview、执行器必须看见同一个形状——**以 `file_path` 送来的路径必须是权限门拿去匹配规则的那个路径**,放在门之后归一化就等于递给它一个没有路径的调用(有一条测试专打这个:deny 规则对 `edit_file(guarded.txt)`,用 `file_path` 送进去照样 blocked)。认的别名全部有出处:`file_path`→`path`(对照产品、grok-build)、`old_str`/`new_str`/`file_text`→`old_string`/`new_string`/`content`(Anthropic text-editor 一脉,deepseek 跟的这套,**它的路径参数本来就叫 `path`**)、`path`/`file_path`→`notebook_path`(kloop 自己那处不齐)。只对四个文件 builtin 生效,外部工具的参数名是它自己的事。**两条"绝不猜"**:canonical 键在就原样不动(不管类型、不管还带了什么),两个同义词取值不同就整个放过、交给工具自己那句拒绝去解释(那句话正好同时报出"我要的键"和"你送来的键");被吃掉的同义词一律删除,免得 allow-list 工具被刚被原谅的拼写绊倒。
  - **不做批量 edit。** `builtin.rs` 的 `concurrency_safe` 里 `WriteFile | EditFile | NotebookEdit => false` 只表示这组**串行**跑,整组仍在同一次 `dispatch_tools` 调用里,也就是**同一个模型往返**——真实会话那两次失败本来就是"同一轮同一个文件"。**所以批量参数省的往返是 0。** 剩下能买到的只有 N 处改动的原子性、一次审批一张 diff、少 N-1 个调用信封。而对照产品**已经把 MultiEdit 下线了**(工具目录里没有,只在一张显示标签表里留了 `MultiEdit: 'Editing'` 这行化石);grok-build 的 `edits` 数组在 hashline 那套里,锚是行哈希、自底向上应用,批量在那个方案里自然,在 old_string 方案里不。要留就得先说清凭什么,而剩下的"原子性 + 一次审批"是独立的设计题,不是参数优化。
  - **不做 `expected_hash`。** plan 195 确实开了个口子(session 侧 stale 门拆了,想要强保证的模型没法主动要),但补法不对:要能用,`read_file` 每次输出都得带 content_hash——**每次读都付 token**,换一个模型几乎不会主动携带的参数(把哈希从读跨到写正是模型最不擅长的记账)。CodeWhale 那个的 doc 自己写着是给 legacy caller 的兼容 schema,不是给模型用的。
  - **做了的那一件**:`str_arg` 的"缺少参数 X"顺带报出**实际收到了哪些键**(`edit_file: missing required string argument 'path' (got: file_path, new_string, old_string)`)。它不挑场景(别名拼写、笔误、多带一个不认识的键全都一句话说完),**不引入容错语义**(canonical 仍只有一个名字,不会把真正的参数不匹配藏起来),而且它买到的是**让上面那个条件风险变得可观测**——下一次真有人发错名字,错误文本会在转录里说出来,于是那个 0 能被重新量。只改 `str_arg`:另外三个 `required string argument` 的出处(`strict_str_arg`、`agent_message`、`scheduler`)都坐在 allow-list 后面,多带的键先被那道检查点名拒掉,轮不到这一句。同向的先例是 grok-build——`old_string` 不中时把当前文件内容挂在失败结构里,注释写明下游不得再回盘取提示,**失败要自带现场**。
  - **`notebook_edit` 的 allow-list 措辞:也改了**(用户「都做」)。它原先只点名"你发错的键",不说"我要的键"——正好是"缺参数"那一句的镜像缺口(那边有想要的名字、没有送来的名字)。现在是 `notebook_edit: unexpected input field "source"; accepted: notebook_path, cell_id, new_source, cell_type, edit_mode`,键照样消毒+封顶。注意 `path` 已经到不了这里了(同义词改写先把它变成 `notebook_path`),所以真正会撞上这句的是**谁都不用的名字**,那恰恰是最该把接受集合印出来的时候。**另外两处 allow-list 拒绝没动**(`scheduler` 的 "unexpected parameter"、`agent_message` 的 "unknown field"):三处本来就是三种措辞,统一它们是另一件事。

182. **`is_terminal()` 回答的是"要不要提示用户",不是"有没有管道输入"——把它当后者用,就会在一个打开着却永不 EOF 的 stdin 上吊死。** `--headless` 的 `read_stdin_if_piped`(`cli/src/main.rs:641`)判 stdin 不是 tty 就 `read_to_string` 读到底,因为帮助里写着"prompt 也可以从 stdin 管道进来,两者合并"。tty 和"会 EOF 的管道"这两种情况它都对;**漏的是第三种:一个非 tty、且写端永不关闭的 stdin**(本次是外层 agent harness 给的 unix socket,`lsof` 看 `fd 0` 是 `unix 0x…`)。后果是整个 run 停在第一次采样之前——会话文件只写了一行 `provider_route_initial`,**没有超时、没有任何提示**、进程 0% CPU 且没有任何网络连接,从外面看和"API 很慢"一模一样。这一次卡了 **2 小时 25 分**才被发现,而发现它靠的是 `sample <pid>` 的栈(`read_stdin_if_piped → StdinLock::read_to_string`),不是日志——**产品没有给出任何能指向自己的证据**。三条可复用的:(a)**判据错位的检查最危险的地方不是判错,是判错之后没有超时兜底**;一个无界的阻塞读,前提是"对面一定会关",而这个前提不属于我们。(b)**"慢"和"挂"必须能从外面分开**,哪怕只是在等第一次响应时打一行到 stderr。(c)**自动化调用 kloop 一律带 `< /dev/null`** 仍然是好习惯,但**已经不必需了:同日修掉**(用户「都做」)。判据换成**文件类型**而不是 terminal-ness——FIFO 或普通文件算管道输入,socket 与字符设备算没有 stdin(第二个候选"给了 PROMPT 就不读 stdin"没选,它会改掉帮助里承诺的"两者合并")。另外补了教训点 (b):**读超过 2 秒就往 stderr 打一行**,于是"生产者慢"再也不会长得像"模型慢"。分类那半拆成 `fd_is_pipeable(BorrowedFd)` 才测得动——测试对四种真实 fd 各断言一次(`std::io::pipe`、临时文件、`UnixStream::pair`、`/dev/null`),而不是碰运气看 `cargo test` 下的 fd 0 是什么。验证方式是**先复现再修**:同一条不带 `< /dev/null` 的 headless 调用,修前挂 2h25m,修后 3.1 秒返回。

183. **搬平台代码时,"本机编过"是零信息——它甚至不是弱证据,是没有证据。** plan 179 把 `core/src/tools/fs.rs` 的平台三胞胎搬进 `fs/{unix,windows,fallback}.rs`,`cargo build --tests` 在 macOS 上**一次就过**;而那一刻 `fs/windows.rs` 里躺着 **7 处 `windows::` 前缀**,指向一个已经不存在的模块路径(搬进去之后那些帮手就是同模块的裸名字了)。原因很简单也很容易忘:**那个文件带 `#[cfg(windows)]`,在本机一行都不编译**,所以"通过"只是说"没人看过它"。整 crate 交叉编译走不通(`ring` 的 C 部分要 MSVC 编译器,`cc` 直接失败,教训 166 已记),于是唯一的证据来自 scratch crate:一个 `[workspace]` 独立的小 crate,`anyhow` + `windows-sys`(照抄 workspace 的 feature 列表)+ 一个 `lib.rs` 把 `super` 提供的东西做成 stub(`TargetFile`/`CreatedDirectory`/`FileIdentity`/`verify_parent_binding`),`#[path] mod platform` 指向被拷进来的那份 windows.rs,然后 `cargo check --target x86_64-pc-windows-msvc --all-targets`。它一次报出 8 个错(缺 `use super::*` 和 `use std::path::Path`),修完两轮就绿。三条可复用的:(a)**一个 `#[cfg(平台)]` 文件的改动,必须先问"我这次的验证手段碰得到它吗"**,答案是"碰不到"时,`make check` 绿不构成任何一行进度;(b)**scratch crate 的 stub 要照抄真定义的字段**,不然它检查的是另一个程序——本次四个 stub 全部按仓库里的真形状写;(c)**`--all-targets` 别省**,那个模块自己带 `mod tests`,少了这个参数测试代码不进编译。另外记一笔方法上的:用脚本按"cfg 属性 + 紧跟的 item"提取搬迁范围很好用,但**item 的起始行是它的第一行 doc 注释,不是 cfg 那行**——我按起始行删 cfg,结果删掉了两行文档、cfg 还留着(靠 `grep -nE '^#\[cfg'` 复查才发现)。**机械搬迁之后,把"应该消失的东西"grep 一遍,不要只看编译器。**

184. **plan 里写着"这个决定有兼容面,开工前必须问"的点,问之前先 grep 一遍有没有先例——写 plan 的人(常常就是上一个会话的我)可能没看见。** plan 197 把"提示自己占一条 history"标成唯一挡住开工的决定,理由是"改 rollout 的内容,replay/resume 都要认这条"。开工一查,plan 190 的 todo 提醒早就是这个形状:轮次边界上 `history.record(Message::user_text(..))`,rollout 里只是一条普通 message,**没有新条目类型、没有兼容面**。问题没消失(还是要问用户),但问法从"要不要冒一个兼容风险"变成了"照现成的先例做可以吗",用户一句就拍了。另一条是量数时的:(a)**看分布之前先看最大的那几个样本。** 回放脚本第一版报"响 162 次、单会话最多 39 次",最大的两个会话全是只读的 `git show X:p | awk 'NR>=1 …'`——awk 的 `>=` 被正则当成了重定向写。修掉之后 91 次。一个"上界"估计里,假阳性往往集中在少数几个会话、而且一眼可辨,不看就会把它们当成长尾。(b)**事件数不是提醒数**(和教训里 plan 151 的"234 次重叠 → 15 次提醒"同形):plan 里的 245 是"bash 写到已读文件"的事件,落地规则(同轮合并、点过名的在重读前不再点)下只响 68 次。**定常量要复算的是后者。**

185. **"两种状态一起换,所以剔掉不存在的那个是安全的"——这种论证要把两个方向都走一遍。** plan 161 的构建戳只挂存在的路径(Cargo 对 stat 不到的路径当永远脏),并论证了 `gc` 把 ref 打包走时"文件消失本身就是被监听路径的变化"。反方向没走:**打包之后的下一次提交会新建 `refs/heads/main`,而这条路径早被剔掉了,`packed-refs` 又不动**——`kloop -V` 于是卡在 `959ecc2` 整整 63 个提交,直到 plan 197 实测时才有人看了一眼。修法是缺失的 ref 改挂最近的存在的祖先目录。验证照"先复现再修":在本仓库 `git pack-refs --all` 造出当时的现场,提交修复本身就是那次"打包后的第一次提交",提交后构建看 `-V` 跟没跟上。**判据:一个"监听 A 或 B"的设计,要问"从 B 回到 A 的那一刻,谁在监听 A"。**

186. **一个总数只能告诉你"多满",拆开才看得见"算错了哪一块"。** `/context`(2026-09-23,对照一个私有 IM 网关"每段提示词都记大小"的做法补的)一落地就照出两件 `/cost` 的总数藏了很久的事:(a)**bytes/4 对中文低估 2–3 倍**——一个汉字 3 字节、约 1 token,本仓库中文的 `AGENTS.md` 显示约 937 token,实际接近两倍多;锚定之前的历史估算、压缩的 keep 预算用的都是这把尺。(b)**注入上下文在预测压缩里被算了两次**:`note_usage(usage.total())` 锚的是 provider 报告的整份 prompt(已含 system、tools、注入的第一条消息),`compact_predictively` 却在 `estimated_tokens()` 之上再加 `injected_context(..).len()/4`;锚定之前反过来,system 与工具定义(本仓库约 8.7k)一个都没算。两件都**只记账、未修**——修 (b) 要连锚定前的缺口一起想,是一件单独的事。判据:**给一个估算加分项视图时,顺手核一遍"每一项在总数里出现几次"**;总数对不上分项之和的地方,往往就是这个。**后记(同日修掉两件,见 DESIGN.md 压缩一节 Predictive 条)**:(a)的"2–3 倍、实际接近两倍多"是**我没量就写的**——量了才知道 `AGENTS.md` 是 996 个 ASCII 字符 + 848 个汉字,不是"约 2.5k 汉字";中英混排下偏差约 25%,纯中文约 1.3–2 倍。改成 ASCII 字节 ¼ token、其余字符 1 token,ASCII 内容(代码、base64)估值逐字节不变。(b)收成一个 `estimate_request`:有锚只加锚后的历史,无锚加 system + 本轮工具 + 注入;`/cost` 与各前端的量表同走 `context_estimate`,之前它们锚前一直显示 ~0。**再加一条判据:写进仓库的倍数,先量一个样本**——这条教训本身第一版就犯了。

187. **"不破缓存"有两种意思,plan 写的是省钱那一种,用户要的是命中率那一种——问"默认开关"时,先把规则背后的目标对一遍。** plan 200 第三节把 chord 的摊销门(`saved×30 ≥ 9×tail` 才动已发送前缀)写成"不破 prompt cache",但那道门保证的只是**账算得过来**:哪怕只动尾部两三轮,那一次请求从裁点往后照样全是 cache write,命中率掉一截。用户对"默认开还是关"的回答是「不要破坏cache率」——不是在答开关,是在否定门。落地改成**新 stub 只在前缀本来就不在缓存里时落**(没请求过这个模型 / 空闲过 TTL / 刚压缩),于是待定集不用存(提议是历史的纯函数,冷的时候重算即可),"深处/尾部"两套判据也一起消失,反而更简单。顺带揪出 plan 里另一个同源的错:**"resume = 缓存已凉"不成立**——TTL 之内 resume,对方缓存还热着;改用会话文件 mtime 当上次请求时间(只会低估空闲,错在保守那边)。判据:**一条规则说"保护 X",先问 X 是成本还是比率**;两者在"偶尔多写一点缓存"这件事上给出相反的答案。**后记(同日)**:我接着又犯了一次同形的错——"不持久化裁剪状态、resume 重做一遍"被我记成"代价只是几个重复文件",可重做的前提是"resume 时缓存已凉",TTL 之内它不成立:旧进程发 stub、新进程发原文,正好破一次缓存。是用户问"存在哪"才把它问出来的。改为 stub 写进 rollout(`request_stub` 行)。**判据补一条:写"接受某代价"之前,把那个代价成立的前提也列出来;前提不总成立的,就不是代价,是缺陷。**

188. **量"某个报错出现几次",先确认计数器看得见报错。** plan 201 开工照 plan 跑 `tool-usage.py edit_file --marker "old_string not found"`,得到 `0 / 144`——差点就拿它去回答"缩进要不要容错"。可 `--marker` 只在**成功**的结果里找(它原本是给 read_file 的续读提示设计的,那句话出现在成功结果里),而 "not found" 只会出现在 `is_error` 的结果里:分母就不含它。逐条看 17 次报错,真正的 not found 是 1 次(还是测试造的)。脚本已补一行"在报错里命中"。判据:**一个 0 先问"分母里有没有它可能出现的地方"**;0 和"看不见"在输出上长得一模一样。

189. **给一条路径加重试,先找那些拿"可重试的失败"当"失败"用的测试。** plan 202 给摘要请求补了瞬时重试,两个本来测"压缩失败不改历史"的用例(`compact.rs` 的 `failed_compaction_leaves_history_untouched`、`commands/mod.rs` 的 `/compact` 报错用例)立刻红了:它们用的 `MockTurn::Error` 是**可重试**的 transport 失败,而 mock 脚本耗尽后会回一段 `"mock exhausted"` 文本——于是重试一次就"成功"压缩了。这次靠 `is_err()` 断言抓到;要是断言写的是"历史里没有摘要"之类的反向条件,它会**静默转绿、测的东西换了一样**。判据:**加重试时 grep 该路径上所有 `MockTurn::Error` / `ProviderFailure::transport`**,测"会失败"的换成不可重试的(`ProviderFailure::protocol`),只有测重试本身的才留可重试的;要测"重试耗尽"就排满 `MAX_ATTEMPTS` 个失败并 `start_paused`,别让退避吃真实时间。

190. **要按一个标记分类之前,先 grep 所有不设这个标记的生产者——"没标记"不等于"是默认那一类"。** plan 203 要从历史里挑出"用户说过的话",判据写得很干净:role 为 user、`injected` 为 `None` 或 `Steering`。plan 也列了"hook 输出一律不算"。开工 grep `Message::user_text` 才发现:hook stdout(三处)、todo 与变更文件提醒、截断续写/流恢复/结构化输出的 nudge,**全都是 `injected: None`**——按那条判据,它们统统会被当成用户原话、逐字跨代继承下去,"用户说过的话"里会出现 "Your previous response was cut off…"。plan 116 当初给 inbox 那几类补了标记,这几个不走 inbox 的生产者被漏掉了,而 TUI 重放一直把它们显示成用户输入,没人注意到。修法是给它们补 `Injected::Hook` / `Injected::Harness`,不是在分类处加文案黑名单(那正是 plan 116 否掉的做法)。判据:**一个"默认值 = 某一类"的枚举字段,默认值那一类里混进了什么,只有去数构造点才知道**;分类逻辑写得再干净,输入是脏的就白写。

191. **拿一个现成的分类当另一个问题的代理之前,先把它的例外逐条读一遍理由——理由里说"交给下游",代理就在那里失效。** plan 204 要给"可能有副作用"的调用记 `tool_started`,plan 写的判据是现成的 `is_concurrency_safe` 取反:只读调用重来无代价,也正是并发批的大头。开工读 `Builtin::concurrency_safe` 才看见 `run_agent`/`workflow`/`run_program` 都是 `true`,理由是"它们自己什么都不碰,子调用会各自重新过门"——**这个理由回答的是"并行跑会不会互相踩",不是"崩在中途世界变没变"**。照 plan 原判据,进程死在一个正在写文件的子 agent 里,父会话修复时会告诉模型"什么都没发生,可以放心重来",正是这个 plan 要消灭的那种往危险方向的错。子 agent 自己的 rollout 当然记着它的调用,但父会话的模型看不到那里。修法是一个两行的 `may_have_effects`:并发不安全,或者是这三个编排工具。判据:**一个布尔分类只回答它被造出来时的那个问题**;借用它时,把每个 `true`/`false` 的注释当成"这是在回答哪个问题"来读,理由里出现"下游/子调用/之后再管"的,就是借用会漏的地方。

192. **给模型的一句恢复指令,要拿真实模型分句量——"看一眼"和"看完怎么做"是两件事,只写前一件,它看完照样重来。** plan 204 的 `interrupted…` 原句只说"可能已生效,先核实再重复"。真实崩溃现场(命令写了一半被 `kill -9`)resume 后,模型确实先读了文件、也说对了"只跑到一半",然后**把整条命令重跑了一遍**,留下重复的一行。复制同一个崩溃会话、只换补进去的结果文本做 A/B/C(每种 3 次):裸 `interrupted` 多半不看就重跑;原句 4/4 都先看、但只有一半只补剩下的;加一句 "If it took effect partly, finish only what remains instead of repeating it." 后 3/3 都只补剩下的。方法可复用:**对照不必每次重造现场——复制一个真实崩溃的会话文件、只改 `repaired` 标记里的那段文本**,resume 就能拿同一现场反复量措辞。判据:一句指令里有"动作"才有行为,只有"条件"(先核实)的话,模型在条件满足之后会退回默认动作。

193. **plan 里标"开工时定"的二选一,先查一遍现有代码是不是已经替你选了。** plan 205 §3.4 担心连按 `/clear` 会留下一串只有 route 行的会话文件,要在"rollout 懒创建"和"resume 列表过滤"之间选。开工读 `Rollout` 才看见它早有一条 `Drop`:文件是这个 writer 建的、又只写过 preamble,就删掉——当初是为"启动 kloop 什么都没说就退出"写的,对 `/clear` 换下来的空会话同样成立。于是这一问不必问,只补一条测试钉住"清完什么都没说就再清,不留文件"。和教训 184 同形,换了个方向:那次是"要问的点有先例,问法变了",这次是"要选的点已经被解决了,不用问"。

194. **把"就地换掉会话"改成"换一个会话对象",要先数清楚还有谁攥着旧对象的零件。** plan 205 的缝在 core 里很干净(`fresh_session` + worker 里换 `cfg`/`history`),真正的坑在 TUI:`run()` 在启动时就把 `cfg.inbox`、`effective_workspace().permissions`、`cfg.clone()`(退出收尾用)分别交给了 UI loop 和收尾代码。旧的 `/clear` 就地清空,这些句柄一直指着同一个对象,所以从没出过事;换成新会话之后,它们会安静地继续指向旧会话——steer 进了没人读的 inbox、shift+Tab 改的是旧闸门的模式、退出时停的是早就停过的后台。编译器帮不上忙,因为类型全对。修法是 worker 把当前 Config 发布到一个共享槽,其余地方在切换事件后重读。判据:**把一个 `Arc` 从"被原地修改"改成"被替换"时,grep 它在构造处被 `clone` 出去的每一处**。**附带一条自己的错**:我用脚本"从这条测试的注释开始、切到下一个 `#[test]` 后第一个 `}`"替换旧测试,结果把紧挨着的 `empty_input_never_submits` 一起切掉了;编译和测试都是绿的,是拆提交时逐文件比对 HEAD 与改后的测试数才发现。**按锚点切代码块之后,数一遍测试函数,对不上的必须能说出是哪几条、为什么。**

195. **搬一张别人的模式表,先看它当初匹配的是哪种文本;替换旧判据时,拿旧判据能命中的写法逐条过新表。** plan 206 从 pi 搬超长识别表,两处前提开工一核就不成立。其一,pi 排除表的 `^(Throttling error|Service unavailable):` 锚的是 **pi 自己渲染 Bedrock 错误时加的前缀**,kloop 喂进去的是原始 wire 文本(多半是 JSON 串,以 `{` 开头),照搬的话 `^` 一次都不会中,这一条就成了死规则,测试照样全绿。其二,plan 写"现有 3 个子串都被新表覆盖",可新表里含 `maximum context length` 的三条都要求具体结构(`is \d+ tokens`、`of [\d,]+ tokens`……),`128,000` 这种千分位写法 `\d+` 就不认:**更具体的正则并不更宽**,旧子串反而是它们的超集,只好留下。判据:**一条规则脱离它的输入就没有意义**,移植前先问"它原来吃的是什么字符串";说"新表覆盖旧表"之前,先找一条旧的能中、新的不中的反例,找不到才算数。

196. **从别人那里搬来的兼容表，收工前拿自己真在用的每个模型打一次——那张表是别人的用户攒出来的。** plan 206 从 pi 搬了 25 条超长文案,wiremock 与单测全绿、`make check` 全绿、提交完了。用户问「真实测试了吗」,拿默认 provider 下配置的三个模型各发一个超窗口请求：三个模型三种文案(`Input exceeds the context limit`、`Input length N exceeds the maximum length M`、`Total prompt tokens exceed max_prompt_tokens`),新表 25 条、旧的 3 个子串**一条都不中**。也就是说,这个 plan 立项时点名要修的"认不出就不压缩",在用户自己天天用的那几个模型上一点没修到,而所有测试都证明不了这一点:测试里的文案全是从表里抄的,**用表去测表,只能证明表和自己一致**。同一次还看到网关另一条上游对超长输入干脆不报错、超时后回 504,这种任何文案表都救不了。判据:**"覆盖各家"的表,至少有一条样例得来自自己的真实流量**;超窗口的请求在计费前就被拒,这一次测试几乎不花钱。

197. **网关后面是一组上游:一个 200 只证明"这次落到的那家收",一个 400 才证明规则存在。** plan 207 实测各 rail 收什么样的 tool call id,只跑一遍会得出两个错结论:同一网关、同一请求,`a:b` 在 Anthropic 上 haiku 次次 400、sonnet 次次 200、opus 两次 400 一次 200(只有一家上游校验字符集);Responses 上 65 字节的 id 四次里三次被拒(那家明说长度须 1–64)、一次通过,200 字节的反而四次全过。于是每个用例重复四次,看错误体里是哪一家拒的,**规则取所有上游里最严的那家**。同一次还推翻了 plan 里一条"不依赖任何文档"的条款:跨消息重复的 id 要去重——实测三条 rail 没有一家拒;而 Chat 兼容服务按"本轮第几个调用"编号,跨轮重复是它自己的格式,去重会在同一 rail 上改掉它自己发的 id。去掉之后映射只剩 (rail, id) 的纯函数,plan 2.2 整套"按紧邻 assistant 消息配对"的逻辑随之消失。**判据:plan 里写"不依赖文档、哪家都一样"的那条,往往正是没人核过的那条。** 另:从 `~/.kloop/config.toml` 取 key 做探测,一律在脚本里运行时读(`tomllib`),不要先打印再脱敏——macOS 的 BSD sed 不认 `\s`,那次脱敏整条没生效,key 明文进了会话记录。

198. **从参考项目搬一个形状之前,读它的 git log,不只读它的 HEAD——HEAD 是它试过之后留下的,被它撤掉的方案不会出现在 HEAD 里。** plan 208 起草时读的是 pi 当时的 `edit.ts`,给第四节第一问推荐了「单段与 `edits[]` 两种都收、同给就拒」。开工时 `git log -- edit.ts` 一翻:pi 加多段那天做的**正是这个形状**,第二天就因为「模型频繁传错参数」(#2639)收成只留数组;HEAD 里那段悄悄并入顶层旧字段的兜底,看起来像「两种都收」,其实是撤掉之后留的兼容口,schema 上只宣称一种。同一次还有两条:(a)**plan 里为推荐写的理由也要核**——「只留数组 parity 会红」不成立,parity 报告只比执行结果、不比 schema;(b)**第四节自己要求的测量,要当成决定的输入,不是完成记录的装饰**:plan 第一节列了三个代价,本机 274 次 `edit_file` 里「半截状态」「相邻段互相干扰」都是 0 次,这两个数和 pi 的历史加起来,足以让用户直接定搁置。判据:**参考项目里一个「看起来两边都收」的接口,先问 schema 宣称的是哪一边、另一边是不是撤退时留的兼容口。**

199. **给模型写"它不是 X",挡不住它把它写成 X;要写它该怎么用、不能写进哪里——而且改一句提示词，要连它没打算碰的指标一起量。** plan 209 的焦点措辞原句只说焦点"不是任务请求、不是意图变化"。真实模型对 `keep everything about keep_from_index; next I am going to rewrite it …` 两次都把"重写"写成了第 9 节的下一步:它读懂了那句否定，照样认为用户的打算得交代给下一个 agent。加一句"第 1、2、9 节只来自对话;焦点里的后续打算只用来决定留哪些细节,不写成请求、意图或下一步"之后，六次里零次。再收紧成"不要在摘要任何地方复述它",四份里两份摘要只剩 1–4 节;**只数"第 9 节有没有写重写",这一版看起来一样好,因为那两份根本没有第 9 节**。这和教训 192 同形(光有条件、没有动作，模型会退回默认做法),再补一条判据:**目标指标是 0 时，先确认被测的那一块还在**。方法可以复用：临时 `HOME`,`config.toml` 复制过去、权限 0600(软链接会被拒，目录要 0700,用完删掉);用一次只读的 `--headless` 任务造出真实会话;再用 `printf '/compact …\n' | kloop --fork <id> --plain` 反复 fork,每次压一份;摘要从 rollout 的 `compacted` 行里取(`injected` 是 `{"injected":"context_summary"}` 这样的对象，不是字符串)。每份摘要大约花 25k 输入 token,同一现场可以反复量。另附一条：plan 里写的"不在本 plan 修"的边界，开工先查编号在后、却已经先做完的 plan——209 第三节记的 TUI 占位符问题已被 213 修掉，这反过来让它第四节第 2 问的风险从假设变成了真的。

200. **临时 worktree 别和主工作区共用 `CARGO_TARGET_DIR`。** plan 209 收尾时为了避开主工作区一处未提交的改动，在 scratch 里开 worktree 跑 `make check`,并把 target 指回主工作区的目录，省得重编依赖。回到主工作区再跑，TUI 一条纯函数的 insta 快照测试红了;`cargo clean -p kloop-tui` 重编之后就绿了。最可能的原因:同一 workspace 的 path crate 在两个 checkout 里算出同一个产物哈希，主工作区的源码 mtime 比 worktree 里编出的产物旧,cargo 就判定"不用重编",直接复用了那个二进制——它里面记的 `CARGO_MANIFEST_DIR` 与快照路径指向已经删掉的 worktree。这次只是一次假的红;反过来，旧二进制也能让一个本该红的改动显示成绿。判据:**要隔离检查，就连 target 一起隔离**(代价是重编一遍依赖);共用过之后回主工作区，先 `cargo clean -p` 掉 worktree 里编过的 crate 再信结果。另:`cargo clean -p kloop-tui` 一次删了 9.4GiB——包名匹配的是所有 profile 与历史哈希下的产物，不只是一个二进制。

201. **`cargo check` 不链接,C 构建只要"成功"就行——给 Windows triple 指一个只造空产物的假编译器,整个 workspace 就能对 Windows 做类型检查。** 这次一口气升了 12 个大版本(rquickjs 0.14、reqwest 0.13、windows-sys 0.52→0.61 等),`make check` 一次全绿;而 windows-sys 0.59 起 `HANDLE` 从 `isize` 变成 `*mut c_void`,`#[cfg(windows)]` 的文件里其实有 21 处编不过——本机绿对它们是零信息(教训 183)。教训 166/183 的 scratch crate 一次只能验一个模块;整 crate 仍然卡在 C 构建(`ring` 换成了 `aws-lc-sys`,一样找不到 `windows.h`),但 `cargo check` 根本不链接,build script 产出的 `.o`/`.lib` 内容无关紧要。脚本(放 scratch,`chmod +x`):

```sh
#!/bin/sh
# 在 -o / 归档目标 / /Fo / /OUT: 指向的地方造一个空文件,其余一律成功
prev=""
for a in "$@"; do
  case "$prev" in -o|cq|crs|crus|rcs|qc) : > "$a" ;; esac
  case "$a" in
    /Fo*|-Fo*) : > "${a#???}" ;;
    /OUT:*|-out:*|-OUT:*|/out:*) : > "${a#*:}" ;;
  esac
  prev="$a"
done
exit 0
```

然后 `CARGO_TARGET_DIR=<scratch>/wintarget CC_x86_64_pc_windows_msvc=<脚本> AR_x86_64_pc_windows_msvc=<脚本> CXX_x86_64_pc_windows_msvc=<脚本> cargo clippy --workspace --target x86_64-pc-windows-msvc --all-targets --all-features`。env 只按 triple 设,host 上 build script 自己的 C 构建不受影响;target 目录照教训 200 单独放。它先报出那 21 个真错(harness 红过一次,教训 166 第 2 条),修完只剩与本次无关的旧 warning——**紧接着的下一个提交已全部修掉**,2026-09-29 那次验证的 `-- -D warnings` 零告警，仅指当次清单；后续告警见教训 231;当时的清单:`core/src/session_store.rs` 多余的 `mut`、`cli/src/user_config.rs` 未用的 import 与函数 `path`、`core/src/tools/fs/windows.rs` 测试里未用的 `Write`、`core/src/rollout.rs` 测试里未用的 `leaf`,以及 clippy 的 5 处 `collapsible_if`(`process_tree/windows.rs` ×4、`tools/powershell.rs` ×1)。修法都按平台收窄,不改行为:只在 unix 用到的测试辅助项与 import 挂上 `cfg(unix)`,只在 unix 被改写的 `DirBuilder` 用 `cfg_attr(not(unix), allow(unused_mut))`(仓库已有 `cfg_attr(not(windows), allow(dead_code))` 的先例),嵌套 `if let` 收成 let-chain。边界:只证明"编得过",不证明链接、不证明能跑,C 代码本身一行没编。同批两条:(a)**依赖升级先问"测试碰得到哪一层"**——仓库的 HTTP 测试全走 wiremock 的明文 http,reqwest 0.13 把 TLS 从 ring + 内置根证书换成 aws-lc-rs + 系统信任库,测试一行都碰不到;取证靠 scratch crate(同版本同 features、独立 target)对真站点发请求,再对 `expired.badssl.com` 确认会拒。(b)reqwest 0.13:`rustls-tls` 改名 `rustls`,`form`/`query` 改成 opt-in;`system-proxy` 不开时代理仍只读环境变量(hyper-util 的 `from_system` = `from_env` 加平台设置);Windows x86_64 构建 aws-lc 要 NASM,或设 `AWS_LC_SYS_PREBUILT_NASM=1`(DESIGN.md「Running」一节)。

202. **macOS 27 上 release 构建报 `can't find crate for <x>_macro`,不是依赖坏了,是 1.98 之前 rustc 的 strip 把 Mach-O 的字符串表只对齐到 4 字节;修法是升工具链,不是关 strip。** 同事在 macOS 27 上 `make install` 挂在 `rquickjs_macro`,dyld 报 `mis-aligned LINKEDIT string pool`。取证不需要 macOS 27:`otool -l <dylib> | awk '/cmd LC_SYMTAB/{s=1} s&&/stroff/{print $2; exit}'` 取 `stroff`,看 `% 8`。本机 1.96.1 的 release 产物里 34 个 proc-macro dylib 有 2 个是 4(都是 `rquickjs_macro`),**kloop 可执行文件本身也是 4**;dev profile 不 strip,`target/debug/deps` 的 dylib 就是链接器原样输出,61 个全对齐,拿 1.96.1 的 `rust-objcopy --strip-debug` 过一遍就有 7 个变成 4——错位出在 strip,不出在链接器。上游 rust-lang/rust#158410 修在 1.98.0。几条可复用的:(a)**同事提的 `[profile.release] strip = "none"` 不对**——`debug = 0` 只管我们自己的代码,预编译的 std 自带调试信息,cargo 默认的 `strip = "debuginfo"` 正是剥它的;macOS 上 DWARF 不进二进制所以只差 1.5%,Linux 上会整块留在 release 二进制里。社区常见的 `[profile.release.build-override] strip = false` 只放过 host 产物,而本机的 kloop 可执行文件同样错位,在 macOS 27 上能不能起来没人验过——所以不选。(b)**会不会中取决于间接符号表条目数的奇偶**,换机器、换链接器结果就变:同事那边 `serde_derive`/`tokio_macros` 也中,本机只中 `rquickjs_macro`。别拿"本机没复现"当没问题。(c)1.98.1 的 `rust-objcopy` 改成动态链接 `libLLVM.dylib`,单独调用会被 dyld 拒(找不到库),只有 rustc 调它时能跑;验证只能走真构建:`touch` 一个标记文件,`make build`,再 `find … -newer <标记>` 只查新产物(`target/` 里还躺着旧工具链的同名产物),并用 `nm -a <产物> | grep -c ' OSO '` 为 0 确认 strip 真的跑了、不是悄悄失败。结果:19 个新 dylib 与 kloop 可执行文件全部 `% 8 == 0`。(d)升到 1.98.1 新增的红:`use super::*` 已带进 `Context` 时,再写 `use anyhow::Context as _` 被判为未使用(`tools/fs/` 的 unix/windows/fallback 三个平台文件都有,**每个平台只在自己的目标上报**——unix 靠 `make check`,windows 靠教训 201 的假编译器,fallback 没有能编它的目标,只能按"父模块无条件导入 + 同形"推断);clippy 新 lint `chunks_exact_to_as_chunks`。`rust-version` 同步到 1.98:没有 CI 之后 pin 是唯一被测的版本,再写 1.96 就是一个没人核的承诺;而用旧 rustc 的人会先得到 cargo 的"需要 1.98",而不是这个 dyld 谜题。

203. **plan 的"没做"里写的边界，先问它是不是这个 plan 要消灭的那个失败的常见形态;验收测试的夹具要比屏幕大。** plan 194 的目标是"用户答之前看得见计划",末节却记了一条"待答的、比视口高的计划顶部仍会被剪"——而真实计划几乎总比视口高(一次会话里三份都在 53–59 显示行),于是它在最常见的情形下没有兑现目标，用户一周后原样报回来。它的端到端测试用的是一块放得下 40 行的屏，所以一直绿。这次挖下去是**三道闸叠在一起**:plan 76 为"浮窗盖住转录"加的"有 interaction 就不提交"(plan 104 把面板并进同一份高度预算后，这道闸就没有理由了，却没人回头拆)、计划上方那条 Running 的工具行挡住 `commit_count`、`head_freeze_lines` 不碰最后一个 cell。只修任意一两道，现象不变;反证时三处逐一撤回，端到端那条每次都红，才说明三处缺一不可。判据:(a)把某样东西搬进共享预算/新架构时，把"因为它原来不在里面"而加的守卫一起列出来重审;(b)"比屏幕高"类的问题，测试夹具必须比屏幕高，并直接断言 TestBackend 的 `scrollback()`(ratatui 0.30 有)而不只是 App 状态;(c)从参考项目搬交互，搬能力不搬步骤——备注能力 Other 文本已经有了，另开一个只在 preview 选项出现的强制步骤只会让人看不懂。

204. **两道防线产出同一个结果时，只断言结果的测试只测到了其中一道——反证时逐道撤回，撤了还绿的那道要找一个只有它才有的可观测差别。** plan 216 让"已停之后同批没开始的调用不跑"落在两处:`run_one` 开头一查(不发 `ItemStarted`、不跑 pre-tool hook),以及 `authorize` 里审批等待与 stop 令牌赛跑(`biased` 先看令牌，所以令牌已触发时，连不用审批的调用也在这里收成 Not run)。两处给出**一字不差**的结果文案，批次测试只比结果，于是撤掉 `run_one` 那一查它照样绿——而那一查保护的恰恰是结果里看不见的东西:一个 pre-tool hook 是任意代码，停了之后不该再跑。补的断言是"只有第一条调用发过 `ItemStarted`",撤回后立刻红。同一次还有一条写 plan 时的盲点:3.2 写"已停就直接拒、不再问",是从"问人"这个入口想的，于是只覆盖了会问人的调用;同批里排在 No 后面、**本来就不问人**的写(目录内的 `edit_file`、沙箱自动放行的 bash、bypass 下几乎一切)会照跑——用户说的是"停",不是"别再问我"。判据:(a)一条"之后都不做 X"的规则，先列出不经过 X 入口也能产生同样后果的路径;(b)反证时每道防线单独撤，**撤了还绿**本身就是一个发现，不是"那道多余"的证明。另:撤回测试里等一个本该被撤回的 future,要包 `timeout`——不然回归时它不是红，是挂住。

205. **量一句提示词，对照组里要放诱饵;只放"显然不用问"的对照，量不出"问多了"。** plan 216 的计划措辞量了四版。第一道对照题(把字符串拼接改成 f-string)在每一版上都是 6/6 直接给计划——包括后来证明会问多的那一版。直到加了第二道对照题(给函数加类型注解和 docstring,docstring 风格是个可以问、但不值得问的点),C 版("用户可能两种都要的就问，哪怕你心里有默认")才在默认的小模型上露馅：两次都问"docstring 用哪种风格"。修法不是删掉"哪怕有默认"(去掉它的 B 版让大模型连"支持哪些语言"都自己定了),而是**给"该问的"划边界**:会改变做出来的东西的(做法、行为、接口、范围)才问，风格与惯例归模型。判据:(a)一条"遇到 X 就做 Y"的指令，要同时量"该 Y 的时候 Y 了没有"和"不该 Y 的时候 Y 了没有",后者的题目必须长得像 X;(b)目标指标(留尾巴)归零之后，先看它是怎么归零的——B 归零靠的是模型不问了、自己定，C 归零靠的是什么都问，两者都不是想要的;(c)改完语序也要重量——量过的是字面，不是意思。方法可复用：每个样本一份独立 HOME/工作区副本，并行跑;**状态从会话文件读，不从屏幕读**——assistant 消息在工具派发前就落盘，"有一个还没结果的 `exit_plan_mode`"就是面板开着;TUI 只重绘变化的格子，去掉 ANSI 之后 "Chat about" 会被拆开，屏幕文本靠不住。另：pty 驱动里任何等待都要继续读 pty 并回应光标位置查询(`\x1b[6n` → `\x1b[1;1R`),用 `time.sleep` 干等，kloop 启动时就会报 "cursor position could not be read" 退出。

206. **一个判断从"显示用"改成"不可逆操作用"时，它的每一处近似都要重审——显示错一帧，下一帧就改过来了;冻进 scrollback 的错永远在。** plan 215 要把流式回答"已经不会再变"的行冻进原生 scrollback,自然想复用现成的 `find_stream_safe_boundary`:它本来只决定"哪部分按 markdown 画、哪部分按原文画"。性质测试(任意前缀的定稿行 == 全文渲染的前缀)一跑，这个老函数里两处对显示无害的近似都成了冻结错误:(a)**把还没换行、只有空格的最后一段当空行边界**——`para\n ` 再来个 `more` 就并回同一段，显示时只是闪一帧，冻结了就是 scrollback 里多一行半截的段落;(b)**配对围栏用"开了就等同长的关"**,而渲染前先跑的 `normalize_nested_fences` 用"带信息串的一律是开"的栈规则，两者对嵌套示例给出不同的"是否在围栏里"——显示时最多一帧原文，冻结时会把围栏外尚未封口的段落当定稿。修法都是**让判断与真正产出结果的那一方共用同一条规则**(只认完整的行;二者共用 `parse_fence_line` 与同一套栈),不是再加一层保险。判据:(a)把一个函数的输出从"影响画面"升级为"触发不可逆写入"之前，列出它所有"反正下一帧会纠正"的地方;(b)这类"前缀与全文一致"的性质，用逐字符切分的性质测试钉住，再**逐条撤回每一处修正**看它红不红——这次第一跑就全绿，三处撤回各红一次，才说明三条规则缺一不可(教训 204 的同一方法)。另记一条写 plan 的盲点:伪代码里"4 屏"按一开始的总尾巴算一次，照抄的话，Running 工具行上方有一大段已封口内容时，它会跟着被冻走——哪怕它后面只有几行;旧实现是逐个 cell 用"从这里往后的尾巴"算的——**改写一个旧函数时，先把旧函数里每个量是在哪一刻取值的对一遍**。

207. **不变式要在用户看得见的粒度上断言;测试夹具要用模型最常写的形状，不是手边刚好满足规则的形状。** plan 215 第一次提交的 TestBackend 端到端每一帧都断言"scrollback + 屏上 == 当时的显示",反证也逐条做了，全绿——用户一问"真实测试了吗",补的真实测试(pty + 逐同步帧重放进带 scrollback 的 pyte)第一跑就有 121 帧违规。两处都不是逻辑写错，是**测试看的地方不对**:(a)断言放在 `draw_frame` **返回之后**,而 `draw_frame` 中途会把"提交前、剪了顶"的那一帧交给终端——API 边界上成立的不变式，在它内部交付的帧上不成立;真正的观测粒度是终端收到的每一个同步帧(`ESC[?2026l` 切帧)。(b)流式用例的回答全是"段落 + 空行"和"两项一组、组间空行"——恰好都是空行边界能切开的形状;plan 还白纸黑字写着"唯一例外只剩表格"。而模型最常写的长东西是**紧凑列表**,整张没有一个空行，于是整张都算未定稿、写的过程中剪顶 2.9 秒。这和教训 203(夹具要比屏幕大)同形，再推一步:**夹具不只要够大，还要是会让规则失效的那种大**——先列出模型实际会写的高形状(长紧凑列表、长段落、长表格、长代码)，逐个问"它里面有没有边界"。方法可复用：临时 HOME + 复制配置(不读内容)+ python `pty.fork`(子进程里先 `TIOCSWINSZ` 再 exec,光标查询按 pyte 光标回答,信任提示回 `j`+回车);让模型给每行打标记、提示里不写字面标记;按同步帧重放，每帧标记必须是会话文件里最终标记序列的前缀;再算违规帧的连续段长度与持续时间——**持续时间把"一直被剪"(秒级、连续几十帧)和"交付时机"(单帧、毫秒级、紧接着一次 scrollback 写入)分开了**,两者的修法完全不同。

208. **测试里把测试二进制自己当子进程拉起时，子进程的输出一定要捕获(`.output()` 或 `Stdio::piped()`),不能继承。** cli 里三条测试(`private_store` 的锁随进程退出释放、`project_store` 的多进程写、`user_config` 的 FIFO 不阻塞)用 `.status()`/裸 `.spawn()`,子进程的 `running 1 test … test result: ok. 1 passed; 148 filtered out` 混进父进程的报告里，有时还和父进程的行拼在同一行。后果是**测试总数不可信**:plan 215 第一次提交的 `make check` 数出 1815,其中 3 条是子进程的，实际 1812;之后新增 3 条，数出来还是 1815,看起来像丢了测试，查了一轮才对上。修后判据可以机械核对:`cargo test --workspace` 的输出里 `Running`/`Doc-tests` 行数 = `running N tests` 行数 = 行首的 `test result:` 行数(现为 31),且没有 `filtered out` 非 0 的结果行。子进程输出只在断言失败时打印。

209. **"粘贴被截掉"先分清是 kloop 收到的就短，还是 kloop 里丢的——活着的 TUI 里按 ↑ 一步就能分清。** 用户报一段 1496 字符的粘贴只发出去后 749 字符(开头整段没了，切在行首)。我先在代码和 pty 真二进制里排查了一大圈:单次写入 LF/CR、按 iTerm2 的 667 字节分块、resume 长会话后立刻贴，全都完整收到;zsh 历史又否定了"刚重启时抢跑"。最后请用户在那个还开着的 kloop 里按 ↑——composer 历史存的是提交时的**文档原样**(含 paste atom 的标签)——显示 `[Pasted #2: 749 chars]`:kloop 收到的那一次括号粘贴本身就只有尾巴，问题在剪贴板/复制那一步。**这一步应该排在最前面**:会话文件说明发出去了什么，↑ 说明 composer 收到了什么，两者一对就知道该不该查 kloop。顺带量出来的一个形状可以留着认:kloop 进 raw mode **之前**进 tty 的那段会被 cooked 模式的 ICRNL 变成 LF,被当成 Ctrl+J 换行拼成一条;之后的 CR 是一行一个回车——"前半成一条、后半逐行发"就是启动时抢跑的指纹。修的是能修的那一半：标签只写字数时用户看不出少了一截，现在标签带首行预览(`[Pasted #N: M chars · <首行前 24 列>]`),发之前就看得出从哪里开始。

210. **被截断的推理停在哪里，说明不了它会不会收住;要知道上限够不够，拿同一条输入在更高的上限下重抽几次。** plan 217 第一版把"调高 32k 上限"列进不做，理由是三次被截的推理末尾都还在发散("should I fix that too?")。那三次都是在 32,768 处被**砍断**的，末尾是什么样只说明砍在了哪儿。用户问"是不是要提高 max_tokens",按 64k 重抽三次:18k / 34k / 20k,全部收住、写出正文、调了工具——首轮四个样本一半超过 32k,但都没超过 35k。出事那一轮是抽签抽坏了，而"同样的输入几乎确定同样的结果"是我从三次**不同**输入(原文、原文 + continue、原文 + "继续")里推出来的。方法可以复用，用来安全地重放真实会话的下一轮:`--fork <id>#<seq>` 从出事那条用户消息之前切开、原文从 stdin 喂;临时 HOME 复制配置与那个项目目录(skills 也复制，让系统提示与原会话一致);配置里加一条**不带 matcher** 的 `pre_tool` hook,命令内联成 `["/bin/sh", "-c", "cat >/dev/null; echo … >&2; exit 2"]`——hook 起不来是 fail open,指向外部脚本就多了一个"脚本没找到、工具照跑"的口子;再加 `--max-rounds 1`,拦下的工具结果记完就停，不会多采样一轮。上真实网关之前先用本地假服务器各验一次：请求体里的数对不对，返回一个 `touch` 调用时结果是不是 "blocked by hook"、文件建没建。临时二进制编完立刻还原源码，复制出来的配置(带 key)用完就删。
211. **改一个常量之前，先列出读它的每条分支、每条分支会落到哪些模型上，再逐个量——plan 只量了出事的那一档。** plan 217 的第 2 问写的是"Messages 的 Adaptive 上限，量 opus-4-8 / sonnet-4-6,都收就取 65,536"。两个都收。但 `ANTHROPIC_MAX_OUTPUT_TOKENS` 不是"Adaptive 的上限",它是 Messages rail 上**一切**请求的 `max_tokens`:Adaptive 读它,Unset/Off 读它(haiku 选 effort `none` 就走这条),Budget 档是它加 budget。第三个模型 haiku-4-5 一量，硬上限 64,000,64,001 就 400——照 plan 取 65,536,haiku 在每条分支上都会 400,而被量过的两个模型都好好的。同一个错也出在 plan 的另一句"上限多高都一样"上：压缩预留是 `min(上限, 20k)`,这句话对 32k→64k 的 OpenAI rail 成立，对 8k→64k 的 Messages 不成立(预留从 23,192 变成 35,000)。判据:**一个以 rail 命名的常量，它的读者按 rail 以下的维度(thinking 档、模型)还会再分叉;量的样本要覆盖每一个分叉，而不是覆盖出事的那一个。** 另附一条方法：量"收不收"时顺手打一个离谱的大值(10,000,000)——得到 400 才说明那一层真有校验、前面那个 200 有意义(教训 197 的同形)。
212. **一个 helper 在一个调用方那里出了声，先把它的每个调用方都查一遍——出声的那个往往是最无害的。** plan 217 重放时两个 `--fork` 同一秒起，一个报 `File exists`。我交给用户时写的是"后起的那个直接报错"——只看了出声的那条路。用户说要修，查 `new_session_id` 的四个调用方才看清：它只"查文件在不在",真正建文件的是调用方，各建各的。fork 和 server 用 `create_new`,撞了就报错，这是安全的那一半;CLI 新会话和 `/clear` 交给 `Rollout` 的 `create(true).append(true)`,撞了**什么都不报**,两段对话交错写进一个文件，行内都能挤进两个 JSON 对象;更糟的是 `preexisting` 也是先查后用：两个 writer 都在对方写入前建好时，都以为文件是自己建的，空手退出的那个可能在 Drop 时把另一个的整段对话删掉(读代码得出;实跑复现的是混写)。Rollout 自己的文档还写着"文件名替它预留了 id"。判据:**"先查再做"的预留只有在"做"本身是独占的时候才成立;名字的预留要让创建本身当预留(`create_new`),撞了换名重试，而不是报错。** 修法也要把"谁拥有这个文件"一起带过去：认领来的空文件仍是新会话自己的(`claimed_with_initial_route` 显式标记),不能因为它"已经存在"就被当成别人的。复现要用旧二进制实跑：临时 worktree + 独立 `CARGO_TARGET_DIR`(教训 200)编出提交前的版本，本地假 Responses 服务器 + 同一秒 6 个 headless,对比文件数和能不能解析;zsh 里别用 `for p in $pids`(不按空格拆),也别用裸 `wait`(会连后台的假服务器一起等)。
213. **可选字段的散文要说它为谁、有什么用，不能只说它"可选、不改结果"——模型在会话里第一次调用时定下形状，之后一直照抄自己。** 用户报"最新会话 bash 没有描述了"。本机 40 个会话里每个会话都是全带或全不带,从来不混;不带的早在 09-24、09-28 就出现过,同一模型、同一 endpoint,schema 自 plan 156 起没动——不是回归。字段描述是从 `run_agent` 照抄的 "Optional short, single-line display label. It never changes the command or result.",它回答了"填了会不会出事",没回答"为什么要填",模型第一次调用时省掉它是讲得通的。改成说清用途(它是用户 transcript 里这一行的标题)并请每次都给,约束与可选性不动。判据:**写给模型的可选字段,问一句"一个只想把活干完的模型读了这句,有什么理由填它"**;答不出来,就等于默认不填。单元测试证明不了措辞有效,实测(09-30,`deepseek-v4.1-flash` xhigh,重放出事会话的原话「审查：1c0c63fa」):两个 release 二进制只差这一句,每次跑用独立临时 HOME(只复制配置与 skills),`pre_tool` hook 只放行 skill/read_file/grep/glob、其余一律拦,`--max-rounds 3`;看每个会话第一条 bash——旧措辞 30 次里 6 次不带(20%),新措辞 30 次全带(Fisher 双侧 p≈0.024),新措辞下每个会话的每一条 bash 也都带。旧措辞那 6 次在同一会话里后续全不带,和现场的"全带或全不带"一致。
214. **plan 写"先做 X、那时什么都还没动,再做 Y",先查 X 的输入是不是 Y 的输出。** plan 210 定的顺序是"先摘要(用 live 历史,什么都还没动)→ fork → 替换会话",可同一份 plan 的 2.1 又把"被放弃段"定义成 live 历史与 **fork 出来的消息**的公共前缀之后——不 fork 就算不出要摘要什么。它真正要守的不变式是"用户看得见、resume 得到的东西一样都没动",不是"磁盘上一个字节都没写":先 fork(只多一个这次 `create_new` 认领的新文件,谁也不指向它),再摘要,Esc 取消就删掉它,测试照样是 plan 要的"取消后不留新会话文件"。第二条同源:plan 第五节列了四条"TUI worker 层"测试,可 TUI crate 造不出带 mock provider 的 `Config`(`TestConfig` 是 core 的 `pub(crate)`,也没有 test-support feature),那几条在原地根本写不出来。这不是测试的问题,是逻辑放错了层——`/clear` 早就是"core 造新会话、前端换上去",rewind 却把 fork、换会话、rebase、接路由全摊在 TUI 的 worker 里;挪进 core 的 `rewind::rewind` 之后四条都是普通的 core 测试。判据:**一条测试在计划的那一层写不出来,先问被测的逻辑是不是该在那一层**。另记三笔:(a) plan 说 `UsageOperation::BranchSummary` 让"`/cost` 能分清这笔钱花在哪"——`/cost` 只按 provider/model 分组,operation 只在 rollout 里,这次没扩 `/cost`(压缩的钱今天也分不出来),**未修**;(b) plan 第六节让核"rewind 不回滚工作区"别处有没有隐含假设:帮助文本、README、DESIGN 都没有承诺回滚,唯一的隐含假设就是 plan 197 的提醒对新分支不响,已写进 DESIGN;(c) 这次中途被用户暂停过一次,继续时主线上已多了 20 个别的会话的提交(`compact.rs`/`rollout.rs`/`app.rs`/`lib.rs` 都动过),是编辑工具报"文件在读过之后被改过"才发现的。**暂停后继续,先 `git log` 看 HEAD 动没动,动了就把自己要改的文件的上游 diff 读一遍再下手。**

215. **"两侧不一致"的断言放宽过一轮之后又复发，先问第三态是什么：不是"格式不同"，很可能是"其中一侧压根没发"。** plan 96 把 Responses 函数参数的字节相等放宽成 JSON 值相等（代理 delta compact、done pretty），几个月后同一个报错在另一条路由上稳定复现。给错误临时带上两侧有界取值才看清：`deltas_seen=false`、累积 `len=0`、`.done` 里是完整的对象——**这条路由对这个 item 一个 delta 都没发**；同一轮里前一个调用有 delta、后一个没有——抓帧之后才知道这**不是偶发**：发不发 delta 取决于这个响应有没有被流式生成。盲区很清楚：放宽比对的修法**永远治不到"一侧为空"**，因为空串不是"另一种格式"，它是"没来"。再往前一步是抓上游的原始帧（临时 trace 只记帧名与 function-call 家族的 `data`）：**该响应被流式生成时**逐帧发小 delta（一次 skill 调用 43 帧、每帧几个字节，`.done` 是 compact）；**该响应一次性产出时**（模型不写正文、直接叫工具）**一帧 delta 都不发**，成品整颗放在上游重新序列化过的 `.done` 里（冒号后有空格）。12 个调用里 10 个走后者——旧代码是在最常见的形态上必死，不是边缘抖动。判据：(a) 诊断光带长度和原文不够，要带上"来没来"的信号（这里是一个 `arguments_started` 的快照），否则区分不了"分片丢了"和"一个没发"；(b) 想分清"重排"和"没发"，必须让执行**越过**失败点——在失败点打点永远看不到失败点之后到达的帧，所以临时把失败分支改成"采纳 + 在迟到分支打点"，跑三轮，`LATE delta` 一次没响，才敢断定是"没发"而非"晚到"；(c) 真实复现的 prompt 是用户给的：我自己的英文短命令在同一条路由上 5 轮零命中，换成它 3/3 命中——**换一条更复杂的真实 prompt 比多跑几轮同样的简单 prompt 值钱**。修法照 plan 96 自己写下的预案（取 done 为权威，与 codex 一致），窄口到只在**累积为空**时采纳（判据落在"有没有可比的东西"，不是"帧到没到"——后者是上游的生成模式属性，一个长度为 0 的 delta 帧就能把同一个失败复现出来），非空的仍交叉校验。另记一笔工具性代价：为了打到那条非默认路由，得把 `$HOME` 指到一个带配置的临时目录，而 kloop 自己的敏感路径规则是**按组件、与位置无关**的——连 `mkdir -p /tmp/x/.kloop`（造个空目录、不读任何东西）都被硬拦，agent 搭不出自己的隔离环境，只能由人在外面铺好；同一个道理也解释了为什么"agent 去查自己上一轮为什么死"在这套规则下做不到：`sessions/` 明确留在敏感侧。

216. **一个东西在界面上有三个名字时，先分清哪个名是"类别"、哪个是"叶子"；把类别名放在叶子的位置上，用户就会以为有两个工具。** 用户报「Bash、Shell、BashOutput 很令人困惑」：同一条命令，前台转录行叫 `Bash`、被背景化之后那条叫 `Shell`、读它输出的工具行叫 `BashOutput`。判据不用问用户"哪里怪"：**四个并列的 kind 里三个等于它们的工具名（agent/program/workflow），只有第四个是类别名（shell）——不一致的那个就是病**，而它恰好是最常用的。修法不是给类别改名，是让叶子位置说出具体那一个（`Bash`），把类别名留在它真正指"bash 或 powershell"的地方（权限层的 `ShellKind`/`Gate::Shell`、`BackgroundShells`/`ShellRegistry`/`ShellProgram` 这些机器名、以及给模型解释 `bg-N` 是什么的那句散文）。**别急着加结构**：我第一版方案是"一 shell 一个变体"或给 kind 加 `ShellKind` 载荷，理由是 shell 是 bash+powershell 的类别；查代码才发现 **PowerShell v1 是前台限定的**（`background` 在它的输入白名单之外，报错原文写明 foreground-only），后台 shell 任务只可能是 bash——那个组合在被告知的这一层根本不存在，于是这是一次**改名**而不是加结构。教训 214 的同形：先查你以为的"另一个分支"是否真的可达，再决定要不要替它加字段。另两条同批：(a) **同一张标签表出现了两处**（core 的注入注释 `background_task_note` 与 TUI 的 `background_kind` 各一份），只改一处会得到"chip 说 Bash、历史说 Shell"——同一个困惑换个地方复发；**改名字之前先数一数这个名字有几个产出点**，然后收成一处（这次收成 `BackgroundTaskKind::label()`）。(b) 前台/后台的区分**从来不在名字上**，在结构上：调用行自带 `(background)` 后缀、后台条目的描述带括号、有 `bg-N` 与生命周期行；名字统一之后这些信号才是唯一该被读的东西——所以顺带把 id 提到标题行（`Bash(描述) bg-3`），因为"这一行在讲一个作业"正是标题该说的话。

217. **把一组状态逐个列出来做分支的地方，先看有没有一个判定函数已经定义了那组状态——没有就先建一个；枚举会随状态增长而静默漏掉新的那个。** `bash_output` 回答里"等到超时"的形状是 `{id}: still {状态} after {timeout_ms}ms`，条件是 `BgStatus::Running | Stopping if block`，而 `is_active()` 早就是三个状态（`Running | Stopping | Finishing`）——枚举了三个里的两个，`Finishing` 落进 `_` 分支。后果是：**一等就是 600 秒、最后超时放弃**的回答变成 `bg-1: finishing`，与"作业已经结束"在字面上毫无区别。我是在真实会话里等着的那一头看到它的：按 harness 提醒写了阻塞 `bash_output`（`block=true, timeout_ms=600000`），拿回来的就是这个形状，事后**连我自己都分不出那次是等到了还是等超时了**，只能先去问用户——用户的回答（"真实情况是等了"）才把推理钉死：`Finishing` 是活动态，所以那次必然是超时退出。修法是把条件换成 `block && status.is_active()`，并**把这句话抽成能单独测的函数**——这种瞬时态（`Finishing` 只在三段同步代码之间出现）在集成测试里抢不到，抽出来才能用表驱动钉住。另记两条：(a) 那次超时那一刻的状态恰是 `Finishing`，而 `begin_finish`→`complete_finish` 之间没有 `.await`，撞上的概率约 10⁻⁵，所以要么是最后一个轮询刻度的巧合、要么发布真被卡过——**这条我没有定论**，正因如此"先让下次能读出来"是往下查的前提；(b) 我最先想到的解释是"`Finishing` 被前端通道堵住"，被代码否掉了——TUI 的 `ChannelUi` 用的是 `mpsc::UnboundedSender`，`emit` 不可能阻塞。**先查最容易想到的那个解释是否被代码允许，再拿它去解释观测。**

218. **带副作用的调用不许放进 `debug_assert!`（以及任何只为断言而存在的谓词）——它让 release 与 debug 行为不同，而门禁天天跑的是 debug。** `bash.rs` 收尾那句写成 `debug_assert!(shells.complete_finish(&registration, status));`，而 `complete_finish` **是带副作用的**（把状态从 `Finishing` 落成终态）。`debug_assert!` 展开为 `if cfg!(debug_assertions) { assert!(…) }`，**release 里那个表达式不求值** ⇒ 装出来的二进制（Makefile 默认 `--locked --release`）里**每个后台 shell 永远停在 `Finishing`**，而 `is_active()` 把它算作活动。后果不是"少一条断言"：任何 `block=true` 的 `bash_output` **永不提前返回**，一律等满 `timeout_ms`——而 plan 220 的提醒正好教模型写 600000，于是几秒钟跑完的作业要干等十分钟，那条机制的收益被反过来；提醒清单还会把尸体一直列着（`wait_reminder()` 只看 `is_active()`），示例 ID 可能指向尸体；事件流说 Completed、注册表说活动。**为什么五轮门禁与 150 次真实采样都没看见**：`cargo test` 是 debug ⇒ `debug_assertions` 开 ⇒ 副作用照跑，这一类在测试里**结构性地不可见**；plan 220 的采样只取首轮回复、不执行工具，也没走这条路径。发现它靠的是**真实使用**——本会话两次后台作业跑完后，harness 提醒仍把它们列为"仍在运行"，我那次 `bash_output` 只拿回 `bg-1: finishing`（超时那一刻的状态）。判据三条：(a) **看到"状态没落地"这类症状，先问"是不是有东西只在 debug 下跑"**；(b) 顺手把全仓同款写法扫一遍——`debug_assert!` 6 处，其余 5 处都是纯读判断（`!observed.is_active()`、`observed != Running`、`shares_receipt`、`!current.is_main()`、`current.is_none()`），只有这一处把副作用塞了进去，且 `debug_assertions` 全仓只有这一个入口；(c) 这类 bug **只加 debug 测试守不住**（debug 门禁必然绿），但**已经写在仓库里的那条测试在 release 下正好抓得住它**：`background_spawn_then_blocking_output_sees_completion` 用 5 秒外层超时套住 `bash_output`、再断言 `{id}: completed (exit 0)`；带 bug 的 release 里那个调用会跑满 600 秒，于是外层超时先响，`.expect` 里那句话（"waited for the full timeout instead of returning on completion"）本身就是诊断。所以守法是两条一起——**把已有测试放进 release 跑**（`make check` 的 `test-release`，`defc0de`），**并且断言的参数必须是纯的**（带副作用的调用挪到外面，把它的返回值交给断言）。注意 `test-release` 的范围是 kloop-core 的库，所以这一类在**那一层**被守住，别处的 debug-only 差异仍会漏——这是它故意的边界，不是保证。再记一条方法上的：我第一次看到"BashOutput 不返回"时判成"不是 bug，是 timeout 设长了"，**那半句错了**——等待确实会等满 timeout（我确实设长了），但"完成就立即返回"这条契约在 release 里从未生效。**用户报的现象比我的解释更接近真相。**

219. **真实模型评测的结论不能越过实际观察边界，协议也不能冒充执行器。** plan 212 原稿从
“尚无真实模型评测”出发设计通用平台；开工时 plan 204、209、216、220 已有专项实测，缺的
是可复用口径。用户同意收窄为两层：DESIGN 维护通用规则，每次任务的 plan 跑前定具体协议、
跑后补完整计数和限制。plan 220 的首轮重放能验证模型工具选择，不能证明后续后台作业收尾；
本次整理文档也没有重新验证那些原始捕获。判据：先写观察终点，再写结论；技术失败、缺失
和不可评分保留身份与预定计数，不悄悄丢掉或补成成功。Markdown 规范供人和 agent 核对，
不会自动加载、调度或强制执行；自动化等重复需求明确后再提取，不能为写协议先承诺平台。

220. **历史回放要恢复 Git 引用和对象可达性，不能只检出旧工作文件。** plan 224 的工作区
和消息虽回到压缩边界，共享克隆仍保留最新 `main` 与后来完成任务的对象。模型从 detached
HEAD 查分支，再发现任务已经提交，续跑就不再回答现场那道题。压缩请求及首轮输入量仍
可核对，但后续任务完成情况不能归因于压缩版本。修正夹具须同时核对 HEAD / 主分支、
未来对象不可读和初始工作差异一致；发现问题后保留原样本与计数，不在两臂之间改夹具，
也不把离线修正冒充已完成的真实复测。

221. **任务完成、摘要规则完整和请求成本是不同的结论，要分别核对。** plan 225 的两版
都成功提交了压缩前已有的文档编辑，证明这个边界下能续跑；第 3 项仍有规则简写或
省略，不能由任务成功倒推摘要无损。新版恢复消息和首轮真实总输入较小，但先后两臂
命中的缓存不同，也不能由 token 总量较小推导更便宜或更快。验收看新提交、最终文件
与状态；规则完整性看摘要原文；输入减负看实际请求和 usage，并保留缓存口径。一对
样本的两次成功不代表稳定性提高，轮次相同也不证明两版等效。

222. **共享重试算法不等于共享重试预算。** 普通采样是在恢复任务，摘要是在为
上下文整理付费；用户要求普通请求最多尝试 10 次，同时明确压缩保留 3 次。延迟
算法可复用，次数上限应由各自调用方持有，测试用实际请求次数守住边界。扩大
指数退避的次数时还要补等待上限和取消覆盖，避免把短暂失败变成长时间无响应。

223. **跳过一个装不下的候选，不等于预算耗尽后还要继续预读。** 总字符或 token
预算归零后退出整个候选循环；单文件余量低于最小渲染段时，只结束该文件的行段
循环。实际字符额度取总余量与单文件余量的较小值，`fit_page` 还要在磁盘访问前用
当前路径的最小段下限兜底，不能只检查归零，也不能只检查单文件余量。这个拒绝
只跳过当前行段，不能据此退出整个候选循环：后面的路径较短时仍可能装下。下限
按空正文与路径字符数计算，不能假设每行非空，也不能用 UTF-8 字节数代替字符数。
恢复文本不变仍可能多读几十个文件，回归须核对大小检查之后、磁盘访问之前的实际
预读路径，覆盖总预算、单文件预算、多个未覆盖行段，以及较短后续路径和恰好可
容纳编号空行的边界，不能只断言输出大小。

224. **审查范围和代码证据必须绑定同一个版本，访问失败也必须保留自己的身份。**
拿到 PR head 不等于知道目标分支；从固定提交读取 diff，再从另一个工作区查符号，
空结果没有排除力。先记录实际目标与冻结 SHA，未核对工作区一致前用 Git 对象读取。
匿名 404 不能证明私有仓库不存在，DNS 失败不能单独归因为沙箱；组合 shell 若用
成功的尾命令覆盖失败退出码，执行器的失败识别也可能不触发。修订模型指令后，
条款测试只能守住指令仍在；调用次数、覆盖与漏报的改善须另做真实模型评测。
连续收紧措辞仍无法停止时，不再把提示词当执行保证；需要固定的定位操作和原生
交还边界。原生问题必须同时进入事件、历史与最终回复，工具结果保持配对，交还后
不再采样，尚未执行的调用也不能继续。headless 的只读外部工具仍会遇到权限门；
真实验收须事先按已授权范围准备私有夹具权限，拒绝样本不能冒充实际 HTTP 失败。
交还边界通过后，还须从用户真实回答续跑：一个阶段能停，不代表后续阶段会收敛。
工具界面的短预览不是模型实际看到的全文，覆盖判断须核对 wire 或持久化结果。
预算耗尽时仍在调查就是未完成；追加 turn 必须单独声明和计数，不能用后来的报告
覆盖前轮失败。已知目标后的范围解析、覆盖台账和报告收尾尚无执行约束时，要明确
记录待实现，不能用无限续跑或更多提示词冒充完整任务已经解决。

225. **错误指引、差异供给和审查结论是三层保证，不能互相代替。** HTTP 404 只给
状态容易诱发错误归因；补充资源缺失与匿名隐藏的不确定性、已有认证路线和停止
猜地址的指引，仍须保持失败身份，不能把错误正文当证据。已知目标后的收敛依靠
固定版本准备、有限补查与报告预留，不靠再加一句提示词。可恢复阶段须保存原生
状态和原始材料，压缩保留它们；模型摘要与仓库正文不能伪造执行器状态。完整差异
实际进入 wire 只证明供给，模型给出报告只证明收尾；有解析差异还须证明故障路径
可达，验收者额外补查不能算模型覆盖。收尾轮无工具仍可能长时间推理，因此轮次
减少不等于速度改善，真实评测同时固定请求、轮次与墙钟预算。

226. **归一化与证据格式须覆盖字段的全部消费者。** 克隆路径只去一个 `.git`
后缀，不能反复删除仓库名本身的后缀；PR 尾斜杠同时影响仓库身份与 head ref
编号，只修匹配仍会在下一步失败。结构化补读既然承诺编号区间，就应返回源文件
行号，空行也保留编号，不能让模型靠数行推断 finding 位置。合成 Git 回归须让旧
实现确实失败，再验证修复。通用错误文案里的建议只供仍在执行的调用方使用，
不能让已经交还的原生流程自动继续。

227. **缺失事实必须先查已有上下文和访问渠道，不能把失败分支当默认交还。**
网络工具给了恢复建议，调用方却在工具返回后立即结束，建议就没有执行机会。
复用用户事实须绑定同一个 PR，只认用户明确陈述，不能采信模型或仓库注入；
身份归一化还须覆盖后续更正，避免尾斜杠造成两份相互冲突的目标。固定地址的
认证重试仍经过原工具门禁。目标一旦明确，排队工具也不能抢在固定材料准备前
执行；配对它们的未执行结果再继续，不需要为了阻止排队调用而结束整个 turn。
只有 head、没有目标证明时，不能以减少询问为由改用当前或默认分支。

228. **"提示词不管用"不推出"把边界搬进运行时就值得"；先算这笔侵入的永久利息。**
226–229 把原生 PR 审查做进了共享循环：`ToolCtx` 上开路通道、`dispatch_tools` 里
加阶段分支、循环里加准备/收尾/退出判断，换回"一次样本能交报告"。复核时两处
排序问题（同轮 steering 被漏检、注入 turn 把阶段重置）正是这种分工的产物——
状态机被摊在三处，就没有一个地方能读懂"阶段什么时候结束"。回退前先把三条路
摆清并比较了代价：全退（回到能力跑不完）、换缝重做（用既有 `context: fork` +
`allowed-tools`，零共享侵入，但失去"目标只认用户原话"、硬交还、结构化补读、
同轮拦截）、最小侵入重构（能力全保，循环永久多一个 review 概念，且旧真实样本
验收部分失效）。结论是**回退**：改本轮用具表和原生结束 turn 只有共享循环能给，
这两点无法在不侵入的前提下保留，就不值得为它付核心循环的长期概念债务。判断
"能力值不值得"要落到能验证的那一层——这条能力只被证明"能跑完"，没有真值、
没有 control，质量与漏报率始终不可评分；用一个未证实的好处抵押热路径的永久
复杂度，是这次真正要否掉的东西。回退时把可分离、零架构成分留下（既有工具的
错误文案、纯提示词契约），并把回退记进 plan 230 与计划状态，避免"曾经做过"
被读成"现在还在"。

229. **一个只被部分入口维护的不变量不是不变量；新动作要么补全入口，要么把缺口写成
已知边界。** 当时 DESIGN/注释写着"光标进不了原子"，但 `ComposerLayout::offset_at_column`
只按显示文本加列算落点，纵向视觉导航能把光标放进 `[Pasted #N: …]` 标签内部。顺着两条
错路都会踩中它：(a) 复用 `ComposerDocument::replace`——它经 `materialize_intersections`
先把相交原子展开成载荷，正好把"整块删除"变成"把大段粘贴摊进输入框"；(b) 在展开后的
载荷上重算词边界，会把标签里的空格/标点当成可编辑的词。**教训的另一半：不变量能收到
入口就别在多处防守。** 修复把这条不变量收到入口——`up`/`down` 的落点吸附到原子边缘
（up→原子 start、down→原子 end），光标不再停进标签内部，那几处"以防万一"的内部吸附
分支随之删掉。推广：**给"某状态不可达"的断言，先数一遍有几个入口能到达它；只有一条
路径守住的边界要在文档里写成"此入口未守"，而不是写成不变量——然后补全入口、删掉那些
无测试覆盖的防御分支。**（同期那批破坏性删除键后来因用户决定不做撤销而整体回退，见上。）

230. **模型知道该用 skill，不代表已加载它的指令；顺序要写到实际触发面。** 一次提交审查
里，首轮 reasoning 已打算使用 `code-review`，实际却直接读差异，直到用户再明确要求才
调用 `skill`。目录与工具可用性正常，缺口是把意图落实为调用的顺序。首版只说先于其他
任务工具，真实样本仍把激活与 Git 查询放在同一响应；要让指令先进入上下文，必须说清
该轮只调用匹配的 skill、收到结果后再做其他事。仅加强 skill 正文治不到未激活的样本，
因为模型还没读到正文。记录式 mock 只证明指令送达与展开；真实首轮样本只证明本批
顺序，旧版也都激活时不能声称消除了完全漏激活，更不能外推完整审查质量或运行时保证。
不同模型需分别实测：另一条已配置路由复现了旧版首轮跳过激活，仍只能证明首轮
行为，不能据此推断整段会话是否会补调。

231. **搬测试要核对属性和祖先模块的条件，函数名与正文相同仍可能丢掉覆盖。**
plan 180 拆前台与后台时，一条 Windows 测试的 `#[cfg(windows)]` 留在了原切片末尾：
搬出的测试在 macOS 上引用不存在的夹具，编译报错；留下的属性又接到了 macOS 沙箱
测试模块前，使整组沙箱测试同时要求 Windows 与 macOS，静默退出编译。52 个函数名
与测试正文逐一相同，也发现不了后一半。修正后另核对每条测试的属性、祖先模块的
平台条件与共用夹具，111 个函数的正文也保持一致。固定行号的本机 parity 证据同样
属于搬迁核对范围；其位置修订须遵守参考目录只读约定，获准后仅改 kloop 自己的
证据位置，不能为了迁就旧范围给源码补空行，也不能把本机语料带进提交。

审查后补充：写下本条时仍漏了教训 166/183 要求的 Windows 类型检查；函数正文
和属性逐项一致不能代替平台编译。本次用独立临时 workspace 对真实 core 执行
钉住工具链的 `--target x86_64-pc-windows-msvc --all-targets --all-features` 检查，
三处故意错误先红，恢复原文并清理 core 产物后通过。未对 Rust 接口做 stub；
C 依赖空产物的边界、告警与未执行 Windows 测试均记入 plan 180。该告警来自
2026-10-10 的 plan 223（`b4c6eaf`）：新增的 `TestConfig::login_env` 方法只有
`#[cfg(unix)]` 测试调用者，Windows check 会报一条 `dead_code`；教训 201 的
零告警仅指 2026-09-29 那次验证。文件落点也要同步能力清单，不能只更新 plan 表，
否则后续会话仍会按旧指针找错文件。

232. **用户显式选了免审批模式，就不要再用风险分类恢复审批。**
此前 bypass 排除了主动脱沙箱与复杂脚本，危险命令、敏感写入和 ask 规则还在更早
的层弹窗；同时，程序在沙箱失败后的升级已经免审批。同一个脱沙箱结果因入口不同
而一边问、一边不问，既破坏模式含义，也让用户难以预期。把 deny/敏感读取这种
不可批准的硬限制与需要用户点头的审批分开：硬限制先判，bypass 统一跳过后续工具
审批，OS 沙箱仍由既有配置和调用标志决定。测试要跨主动升级、自动升级、复杂脚本、
显式 ask、危险操作、PowerShell 与无 approver 场景，不能只修截图对应的一条命令。

233. **权限策略的修改要同步模型看到的重试指引。**
权限门已在 bypass 下免审批，工具 schema 与沙箱失败提示却仍承诺“需要用户批准”，
模型可能因此等待不会出现的批准，或放弃本可完成的重试。只更新权限实现和设计总述
不够；工具参数说明、失败后的行动指引与同节的其他升级路径都要核对。回归应走真实
拒绝到重试的路径，同时检查实际返回提示与导出的 schema，不能只证明权限门放行。

234. **执行获准不等于用户在本次调用中点头。**
把用户批准、bypass 自动放行和已有授权都压成一个 `Approved`，执行分支虽然相同，
结果前缀却无法如实归因。授权来源应在决策时记录，并随结果传给输出层；不能在异步
调用结束后再读当前模式猜来源。回归既要核对无人审批的自动升级，也要保留用户实际
点头的标记与拒绝证据。批量同步层号时还要同时查 `layer` 与 `layers`，避免漏掉组合标题。

235. **按职责拆分，不等于把既有的校验依赖也拆断。** plan 181 立项时把 cron、文件锁、
调度器写成“互相不需要认识”，但当前 store 加载时本来就调用 cron 解析器校验任务；
调度器的动态唤醒和 jitter 也要读取本地时间的 minute/hour。迁移前沿真实调用链核对
边界，保留这些小依赖，只对父模块需要的类型、字段和方法提 `pub(super)`，不要为
满足旧描述抽象新接口或放宽整个内部结构。测试同样按契约归属：经过 create 校验、
owner 分区或 check 生命周期的测试留在调度器一侧；纯解析与存储测试才随模块迁移。
计划的行数估算也须按当前实现解释，不能为了追旧数字再切碎后来加入的内聚逻辑。


236. **读取同一个文件，不代表各入口共用同一道校验。** 拆 rollout 时，完整检查
通过 `parse_session` 校验格式版本、provider 路由和信封链；fork 与截点查询仍从
`intact_lines` 取得原始前缀，列表摘要只流式读到首个用户文本。它们承担不同契约，
不能因为校验逻辑搬进了一个文件，就顺手把所有查询改成完整检查；那会改变损坏
会话的可列出性和读取成本。配对修复仍在会话层，显式恢复拿到写租约后仍重新读取，
不能把先前只读检查的快照直接拿来截断文件。核对拆分时既要比函数正文和公开符号，
也要确认每个入口沿用的调用链与副作用边界。

237. **前端的归属要沿调用点判断，资源清理要沿实际所有者判断。** plan 183 的旧
行段把 headless 的管道输入与单次 Ctrl+C watcher 夹在 plain REPL 中；迁移前核对
调用点后，两者及其文件类型测试留在门厅，只有会话级信号、输入线程和调度唤醒
测试随 plain 走。计划还把 `PlainCtrlC::Drop` 写成恢复终端状态，实际它只在 Windows
中止信号转发任务。构造、接收与 Drop 一起搬，才保持同一生命周期；名字像终端
资源并不代表它真的拥有终端。平台分支的原文一致仍不能代替编译：独立 workspace
先在构造、Drop 与迁移单测中注入 Windows 故意错误，再恢复并清理产物后检查，
分别证明条件分支与测试目标确实进入验证。

238. **独立的 ToolSource 可以共用同一道运行期门，拆模块不能把这道门也拆成两份。**
plan 184 原稿把工具源与资源源写成只通过连接集合相认；实际资源路由直接持有
工具源，在同一个就绪回执与调用/刷新锁下取客户端。拆分沿这条真实依赖保留源引用，
生命周期所有者也继续管理真实源，不为消除模块间依赖另造回执、注册表或代理状态。
配置解析则保持只依赖配置与传输类型。另一个迁移边界是 import：父模块搬走资源
测试后，`json` 只剩 Unix HTTP 测试使用，macOS 门禁不会报错，Windows 类型检查
却发现未使用 import；测试的条件属性不变，import 仍要按剩余调用者条件收窄。


239. **拆 `impl` 时，字段访问与方法调用的可见性是两个方向。** plan 185 的 `Server`
定义在根模块，后代 `methods/{threads,query,turn}.rs` 都能读它的私有字段，因此
字段一个都不用提。但根模块反过来调用后代定义的方法，仍需方法自身给出可见性；
两层子模块的 `pub(super)` 只到 `methods`，到不了根分发表，入口要用 `pub(crate)`。
相邻 query 调用的 `locate_thread` 只需到 `methods`，同文件内的 `spawn_thread` 与
`read_scope` 继续私有。判据是逐个沿真实调用者找共同祖先，不以“同一个 struct”
推断方法天然可见。拆实现也不拆目录：握手、普通分发表及两种带结构化错误的特殊
分支留在同一处，执行与状态仍走原来的路径。

240. **审批记忆载荷包含授权语义，不能因为和 UI 文案放在一起就只按展示层核对。**
plan 186 的 `Remember` 同时持有持久规则、展示回显、会话键与升级匹配所用的 argv；
这四项分别决定能否落盘、用户看到的范围、缓存命中与脱沙箱授权。拆分时只盯住
`impl Permissions` 原文不变，还不足以守住这些邻接契约：规则匹配的两个方向、
opaque 命令的逐字会话键与脱沙箱标志、项目发布的锁和 epoch 也要核对。调用事实
同样不是无 I/O 的字符串解析，仍须保留原文路径与规范路径、最近存在祖先解析和
内置工具只读判据；独立模块不等于删掉现有依赖。测试按实际调用分：直接测载荷、
解析、事实和策略的随模块走，经过完整权限门的留在管线一侧。

证据维护补充：位置验证器只证明行号在合法范围内，不证明迁移后的行段仍能
支撑原声明。更新本机证据时须逐项读新位置，并核对差异只涉及指定的 kloop
位置字段、其余语料逐字节不变；仅凭 parity 全绿不能销掉这笔语义核对。

241. **schema 和说明一致，仍不能阻止模型反复使用另一种参数拼写；容错应限定在
模型工具入口。** `multiSelect` 只在 `ask_user_question` 的 `questions[]` 每项有
无歧义的对应字段，因此在解包调用之后、hooks 和权限门之前归一化。不要给共享
`Question` 类型加 serde alias，那会同时放宽前端协议。标准键和别名同时出现时
不替用户选值，哪怕相等也交给严格解析器拒绝；改名不改值，所以错误类型和领域
约束仍然生效。回归既走真实派发验证单选预览与多选答案，也核对包装调用、归一化
幂等、外部工具与嵌套位置不改，以及原始共享请求仍拒绝别名。

242. **结果筛选能约束交给模型的链接，不能补回检索时没召回的候选。** 域名条件
必须随完整请求进入搜索后端，再在本地复核；只从前五条里删会把“候选被筛空”
误写成“目标站点无结果”。同样，HTTP 200 加合法 JSON 不等于成功搜索，必需数组
缺失/错型必须报协议错误，只有真实空数组能表示无结果。日期要保留服务端估计
的发布/更新时间语义，不把未知日期或更新时间编成原始发布时间。回归应断言实际
HTTP 请求包含条件，不能只验证最终留下的链接恰好符合条件。下载上限也要按语义
分开：搜索结构化响应复用 fetch 常量，会在提高正文抓取上限时悄悄改变搜索边界，
甚至让错误文案仍停在旧值；本批搜索独立限 5 MiB，fetch 保持 20 MiB。
真实 API 的一次空数组也不能证明站点无匹配：本批单边日期查询首轮为空，原请求
直连及生产实现复测有五条。记录波动与验证边界，不把一次成功或失败外推成保证。

243. **搜索操作符传到了服务端，不等于服务端严格兑现；未知字段被忽略时尤其
不能把工具请求直接序列化给后端。** DeepSeek 的域名、日期和短语条件进入 query，
仅发送其公开支持的顶层字段，且最终查询长度需包含生成操作符、按 Unicode 字符
计数。超限要在请求前报错，不能悄悄截断或放弃过滤。真实样本显示域名匹配生效，
日期却可因 UTC 表示前移到前一天，随机精确短语也会召回无关候选；应在该后端的
工具说明中明确日期/短语需要复核。mock 证明的是请求契约，真实测试还要分别记录
响应成功和约束满足，保留未知日期，不把 API 跑通写成全部语义通过。

244. **自由输入不能只存一条字符串；折行后的第二次裁剪也必须守住光标。**
问答的 Other 阶段原先只有追加和末尾 `pop`，渲染又只截开头，用户只能从看不见的
末尾逐个删字。复用已有编辑器时，前缀占用的显示列必须同时进入布局与纵向导航；
编辑器自身的八行窗口之外，面板还会按剩余高度再裁一次，后一次也要围绕光标，且
零行预算不能把输入光标错误地交给提示行。回归既断言 Unicode 编辑后的完整答案，
也检查长文本、缩窄窗口和小高度下实际光标所在行，不能只看有无截断标记。
文字恰好填满视觉行时，光标合法地落在下一空行；要单独断言这个落点，不能要求光标行
一定包含末尾文字。PTY 屏幕解析器按码点处理 ZWJ emoji，序列输出须核对原始字节，
编辑结果则核对完整提交文本，不能把解析器的字形拆分归因给生产输入框。

245. **渲染层的防御性测试不能当作真实问答路径的证据。** d53b3ee 将编辑阶段不提示
翻页键写成通用面板契约，但当时把“多选勾了带 preview 的选项，再进入自由输入”误写成
真实触发条件。`QuestionRequest::validate` 禁止多选搭配 preview，工具入口先校验再
调用问答前端；单选进入自由输入时也没有已选预览，因此正常问答入口到不了该组合。
测试直接拼出 editor 与 body，只能证明通用 `Panel` 在 body 被裁剪时仍不宣告编辑阶段
未绑定的 PgUp/PgDn；须明确这个边界，并断言 body 确实被裁剪。编辑器的裁剪位原先只
写入没有生产消费者的 `Layout.more_below`，并不参与 hint，单测里只缩小编辑窗口也
不能证明提示行守卫生效。追踪真实故障时先核对入口校验与状态迁移，再区分可达故障
与面板层的防御性约束。

246. **验收欠账先按当前契约拆开，再决定补测或销账。** Plan 92 的旧矩阵仍挂着已被
Plan 158 删除的 fallback，又把原本排除的平台 E2E 混成完成阻碍；Plan 91 的抬头已完成，
正文和 capability report 却仍 pending。不能只改一个 ✅：要核对后续决策、可解析提交与
实际存在的测试名，并把共享 owner 的回归和新跨生命周期 witness 分清。
42 组 core request view、真实二进制的本地 HTTP/PTY、历史真实 API、未执行平台是四种
不同证据，不能互相冒充。Mock 前缀字节稳定也不等于网关缓存保证；真实使用中“提醒后
有改表”有任务选择和长会话偏差，缓存要在同 provider/model、相近前缀与增量下配对，
当时须保留受控新旧对照的欠账，后续真实结果另列。plan 120 已纠正的缓存解释也不能
继续在 DESIGN 和后续 plan 里当作新结论引用。

文档复核补充（2026-10-21）：退役行为须同步移出 Context、契约范围与完成标准；只在
末节声明删除，仍会让旧条目制造验收欠账。本次将 Plan 91 三处 fallback 要求对齐
Plan 158 与 Plan 92，历史证据另留；纯文档核对和工作区、暂存区 diff check 通过。
修订提交号以本段所在提交为准。

247. **对照实验要核对历史原文、实际产物和真实请求，不能只凭“改动应该等价”。**
恢复旧 todo 段落时漏掉“保持清单更新、整表覆盖”就已经引入额外变量；应从历史
提交逐字提取。实验与本机门禁分开 target，逐个核验二进制和捕获入口，再比较每对
首请求，明确哪些字段不同；不复制可能巨大的整个历史 target。缺捕获或构建不符的
先导批次保留但不混进主比较，不能用无数据时的空断言充当请求前缀通过。
rollout 的时间戳 session id 只在项目内唯一，采集还须匹配 runtime cwd。
建表计成功 tool_result，工具重试与计划形成时刻分开；被删/改名的行是截尾，不能算
完成。真实实验出现无收益结果也是验收结果；提醒增加分母和旧前缀失效分开记，
少数完成行的中位数不能当成模型整体行为改善或回退的保证。

248. **启动路径上“每项都有超时”不等于启动有界——串行 await 会把超时做加法。**
`connect_servers` 对每台 MCP server 依次 spawn → `initialize`（30s）→
`tools/list`（30s），而这一步跑在任何前端启动之前；配置一多，启动时间就是
各台握手时间的**求和**，一台挂起还会把后面全部推迟到它自己的超时。判据：
任何“每个子项都有独立超时”的循环，先问总时延是 max 还是 sum；用户报“启动慢”
时，先量串行与并发的差，不要先怀疑工具目录或提示词组装。并发化必须**保序回填**
sources/statuses/警告——工具名撞名优先级和警告流都依赖配置顺序，直接按完成顺序
push 会把它们变成不确定的。验证要用“先红后绿”：两个各延迟 500ms 的 server，
串行实测 2.03s、并发约 1.0s；只断言“能连上”没有区分力。边界也要说清：并发后
总时延 = 最慢一台，单台慢 server（如 `npx` 冷启动）仍占它自己的握手时间；
后台懒连接会改变首轮工具目录与 `mcp_server_status/list` 启动快照的语义，是另一件事。

249. **感知延迟和语义延迟要分开处理：先画出界面，不等于先开 turn。** Plan 235
把 N 台 MCP 的握手从求和变成取最大值，但最慢那台仍让 TUI 黑屏等待。Plan 236 把
握手挪到 `setup_terminal` 之后：先画 banner 和 `MCP connecting k/N`，但给输入加
一道门——启动行存在时除 Ctrl+C/Ctrl+D 外全部丢弃，第一轮 turn 只能在所有 server
settle 后开始。这样首轮工具目录仍是完整快照，`mcp_server_status/list` 与就绪回执
的语义一个都不用动。实现上有三个容易漏的点：(a) 提前构建的 `Config` 拿的是
sources 的 Vec 快照，晚到的源不会自己进来——resource 工具源必须在 plan 阶段就
加进去，server 源则靠 Arc 的内部状态在连接后变 ready；(b) 启动行用 watch 通道
而不是事件队列，任务结束或发送端被丢弃就是“完成”，panic 也不会把键盘永久锁死；
(c) 连接移到 viewport 之后，警告不能再走 eprintln，必须转成前端 note，否则会写坏
界面。验收要断言“启动期间提交的输入没有到达 provider”，只看屏幕上出现过启动行
区分不出是否真的挡住了 turn；PTY 里用户消息会带注入的 reminder，断言应匹配输入
子串而不是整段相等。边界照旧：慢 server 仍让会话晚可用，只是可见、可退出。

250. **输入门不等于启动门：任何能启动一次 turn 的入口都得过同一道闸。**
Plan 236 只拦了键盘和 slash 命令，恢复会话里到期的持久定时任务却通过 inbox
activity 与 `on_agent_events` 触发 autowake，在 MCP 握手窗口直接发
`WorkerMsg::Wake`，首轮请求里没有 `slow__echo`，只有内置工具——正是“目录还没
settle”的样子。修法不是再加一个 if，而是把 startup 状态并进 autowake 的
readiness 谓词（`!running && !startup_pending && !inbox.is_empty()`），让两个
调用点自动共享；并在门打开的同一处主动再查一次 inbox，否则等待期间到达的通知
因为 activity 边沿已被消费，会一直滞留到下一次无关活动。回归必须真的恢复一个
会话、让 durable 任务在窗口内到期：先在没有修复的代码上跑红（窗口内就出现
provider 请求），再恢复修法跑绿，断言放开后的首请求同时带定时 prompt 与 MCP
工具名。手工构造 resumed session 也有坑：录音必须以 `#1`/`#2` 的 id/parent 链
开头，第二行是 `provider_route_initial`（`route_boundary` 必须等于该行 seq），
scheduler store 的 `kind` 序列化是 `cron`/`loop_wakeup`，job id 必须是
`job-<resource suffix>`。

251. **否定断言的观察窗口要由协议状态界定，不能靠两个 sleep 比长短。**
Plan 237 的 PTY 用例用 500ms 等待推断两段 800ms MCP 握手仍未完成，但 sleep
只保证最短等待：测试恢复较晚时，握手后的合法 autowake 请求也会被误判。应在
`tools/list` 响应前设显式屏障，确认请求已到达，完成零请求观察后才放行。
500ms 只保留为给错误路径发请求的观察时间，不承担握手结束时刻的同步职责。
夹具失败或取消时也要放行；wiremock 的同步 responder 持有 server 锁，因此
放行和 provider 观察必须走独立状态，不能反过来读被阻塞的 MCP server。
预置任务只需验证一次交付时应使用一次性任务，避免屏障等待跨分钟又投递一轮。

252. **敏感路径误拦的豁免必须绑定参数角色与位置，不能按字符串全局删匹配。**
`find . -path ./.git -prune -o -print` 的 `.git` 是匹配模式；同样的文本出现在搜索根、
BSD `-f` 或 `-newer`/`-samefile` 后面则是实际路径。只看到 `-path` 就跳过下一项也
不够，因为它可能是前一个选项的操作数。先确认完整的只读表达式，再按各谓词的参数
个数识别模式位置；未知语法、缺参或执行/写入动作退回原检查。保留整条原文的敏感
needle、实际路径的原文/规范路径检查与其他权限层，正向测试和拒绝测试都走真实权限
门。原始复合命令还含有需普通审批的片段，修掉敏感读取误判不等于赋予整条命令免审批。

253. **角色表按命令建立，未知即全查；附着值不能整 token 跳过。**
"非 `-` 开头即路径"的粗暴规则对每条命令都会误拦非路径参数，但对 `sed`/`awk`/
解释器它又是唯一防线（程序文本自己会读文件、执行命令），所以只对有文档语法的
只读命令建表。表要同时记录"操作数是否路径"和"位置参数是模式还是路径"；`-f`/
`--file` 这类模式文件会改变位置参数的含义，而且 getopt 允许它出现在位置参数之后，
所以第一个位置参数要推迟到解析结束再定性。`--opt=value` / `-Xvalue` 的值按选项
角色检查或跳过，不能因为 token 以 `-` 开头就整体放过。任何未识别的命令、选项、
缺参或不完整表达式一律返回"检查全部参数"，让新增语法只产生误报、不产生放行。

254. **操作数角色正确还不够，参数个数和短选项组合语法也必须按命令建模。**
`tree --fromfile` 只是切换输入模式的无参数开关，不能消耗下一项；否则后续选项会
整体错位，把真实输入文件当成模式跳过。tree 的 `-Ia` 也不同于 getopt：`-I` 从
下一项取模式，`a` 仍是开关，不能假设所有命令都把短选项剩余字符当作操作数。
只对确认的语法做豁免；tree 保留 `-L<n>`，其它带操作数选项后还有字符就回退全查。
回归要交错模式、真实输入和看似选项的操作数，并覆盖 `--`；真实权限门同时检查
manual/plan/bypass 与沙箱自动放行，保证敏感读取硬拒绝发生在其它放行层之前。

255. **保守回退也要区分数字操作数结束的位置，不能把合法开关后缀一概当未知。**
tree 的 `-L2a` 是深度 `2` 加无参开关 `a`；要求 `L` 后全是数字会让后续 `-I .git`
失去模式豁免，重新硬拒绝合法命令。先消费非空的 ASCII 数字前缀，再复用同一角色
表逐字符确认后缀全是无参开关；未知字符或带操作数选项（如 `-L2P`）仍回退全查，
不把数字之后的整段吞作深度。测试同时覆盖单/多开关、较长数字、前置开关、真实
敏感输入，以及后缀需读取下一项的边界；角色单测与完整权限门都要能在旧实现跑红。

256. **同一路径的“读取”要分元数据与内容；路径类别和访问方式是两轴。**
`ls -l .git/config` 只 stat，`cat .git/config` 才输出内容；按路径字符串一刀切会
把合法的配置排查硬拒。访问方式看命令是否只 stat/列目录（`ls`、`stat`、`du`、
`tree`、只读 `find`，且没有 `--files0-from` 这类读取选项）；路径类别看是仓库
内部（`.git`）还是凭据/agent state（`.kloop`、`.ssh`、`.env*`、rc 文件）。只有
前者能享受元数据豁免，凭据类连名字都算敏感。已建模命令的未识别语法和未知命令
默认内容访问——否则“角色不明”会顺带把内容读取也放过去。原文 needle、`read_file`、
grep/glob 过滤继续按内容处理，元数据豁免不能扩散到它们。

257. **“只 stat”要看命令怎么解析选项，不能只看独立参数。**
`du -sX .git/config` 的 `-X` 藏在组合短选项里，`tree -R` 会在每层写
`00Tree.html`，`tree --gitignore` 会读 `$GIT_DIR/info/exclude`；按 token 文本
判断会把它们都当成纯元数据。元数据判定必须复用命令自己的短选项/附着操作数
解析，把“消费了 Path 类操作数”和“已知隐式读/写开关”都算内容访问；只读分类器
也要覆盖短选项组合与隐式写入，否则 Plan 模式会把写盘当只读调用放行。

258. **开关扫描也要跳过被消费的操作数。**
`tree -I -old*` 里的 `-old*` 是模式，`tree -I --gitignore` 里的 `--gitignore`
也是模式；按 token 文本判断会把它们当成 `-o`/读取开关，制造新的误拦。角色表
遍历要把“实际作为选项消费”的开关记录下来，读写判定都读这份记录；短选项遍历
同样要跳过操作数并遵守 `--` 边界。

259. **未知选项不能当无参开关，尤其是会吞 token 的那种。**
`tree --compress -- -o out.txt .` 中未知长选项把 `--` 当操作数吃掉，`-o` 重新
变成写入开关；只读分类器如果对未知选项"默认无参"，就会把写盘判成只读，Plan 模式
直接放行。树类命令的已知选项集合必须和真实 CLI 对齐，未知的长/短选项一律保守判为
非只读；宁可多问一次，也不要替不认识的语法担保。

260. **可以解析命令，不代表已经表示它的全部效果；固定输出要保留成独立写入事实。**
只把 `make check > log` 简化成 argv，会让只读分类、命令前缀 allow、Plan 和并发门漏掉
写入。保留命令与每个目标后，两种授权缺一不可；会话缓存、项目持久化、升级前置检查
也必须消费相同范围。allow 只看规范目标，deny/ask 兼顾原文，避免符号链接把日志目录
授权带出去。目录名的前导空白也是路径的一部分，不能在规则解析时裁掉，否则保存的同意
会变成另一条永远命不中的规则。多命令相对路径取决于执行中的 cwd，Windows Git Bash
路径也不是原生路径，
未建模时不能拿初始 cwd 猜坐标。退出码回显只是数据例外，只在 echo 参数接受，不能
把它推广到命令名或输出目标。验证既要换参数、换文件名后命中，也要换目录后不命中，
并用真实 shell 的副作用计数证明跳过了沙箱首跑，而不仅是少弹一次询问。

261. **局部语法证据与完整授权要分开；依赖执行保护的豁免必须跟到实际启动。**
带引号的 heredoc 不发生 shell 展开，但正文仍可能交给解释器执行，或先写程序再运行；
“只是字面输入”不能独自证明没有敏感读取。完整结构用于授权，局部命令/路径事实可用于
拒绝和风险判断，未知参数要保留位置，不能删掉后让选项角色错位。若减少原文敏感扫描
依赖 OS 隔离，实际沙箱覆盖范围必须参与判断；自动升级、记住升级首跑前脱沙箱、背景与
内部执行入口都要复核，不能把 auto-allow 布尔值当作保护承诺。该结论写入 Plan 239 时
仅是待实现约束，后续实施与父目录移动的边界见教训 262。

262. **拒写子树不等于固定它的名字；rename 父目录不会逐个检查后代。**
Plan 239 的真实 macOS 补查先证明：只拒读/拒写合成 `.ssh`，仍可移动它的父目录，
随后从新位置读回 sentinel。必须对所有拒写路径的祖先目录条目追加 literal
`file-write-unlink` 拒绝；不能直接递归拒写祖先，否则普通兄弟文件也会失去可写性。
相同探针修复后拒绝移动、零泄漏，生产回归再验证生成程序内的移动和零额外执行。
只查 SBPL 中有没有 `.ssh`，或只测移动凭据文件本身，都不能证明这一边界。

覆盖核验同样不能只信保护声明：缺失叶子要解析最近存在祖先，符号链接根要同时拒绝两种
名字，读取 carve-out 的大小写不明时要保守判为可能重叠，但不能用大小写折叠替另一个
名字证明 deny 覆盖。局部 argv 的未知词也不能删除；find 的转义括号却是确定的一个参数，
应保留角色识别，纯 `/dev/null` 输出也不能重新变成设备写入风险。原形误拦、局部风险补强、
父目录移动漏洞和已有行为兼容须分别给证据，不能用一组拒绝测试统称全部安全通过。

263. **相对路径的空 parent 不是文件系统根，也不能降成裸通配符。**
cwd 根文件的相对路径是 `check.log`，其 parent 是空路径；把它写成 `**` 再与规范绝对
路径匹配，会将一次日志目录同意扩大为全盘授权。`*` 在当前 glob 默认选项下也可跨 `/`，
不能用少一个星号代替锚定。持久规则与会话键都必须保留真实目录；相对写入 allow 只用
cwd 内的规范相对目标匹配，旧规则也须受相同边界约束。回归必须从相对根文件发起批准，
重载后同时核验同目录复用、外部目录重新询问与符号链接规范目标，普通/升级两条路径都测。

264. **运行时拒绝的工具入参边界，也要在模型看到的 schema 中说明。**
问答短标题原先限 12 字符，但 schema 只有 `type: string`，模型直到调用失败才知道
限制。文本上限应与 validator 共用常量，字段标出 `minLength` / `maxLength`，说明
完整问题和短标题的分工；总量、空白与跨字段条件仍由运行时检查，不能以 schema
声明代替领域校验。回归既要检查模型可见的声明，也要用 ASCII/中文分别验证边界与
超限，确认字符数没有误用字节数；多题及包装调用仍须报告正确的问题下标。

265. **标题的输入字符上限与终端显示列宽应分开。**
问答标题在 TUI 已按实际列宽截断，12 字符的输入限制仍会拒绝正常的中英混合标题。
输入上限放宽为 32 个 Unicode 字符，工具说明继续要求简短；窄窗口的显示交给前端，
保留模型传入的完整标题，13–32 字符的标题也能正常提问。

266. **非空串不等于非空白，标题能裁剪也不等于其中的每项信息都能丢。**
`minLength: 1` 只排除空串，非空白声明还须沿用 `.*\\S.*` 提示；最终空白判定仍由
运行时 `trim()` 裁决。schema 回归要实际校验空格、换行及含正文的多行文本，不能
只钉数字；正则引擎的 Unicode 空白集合不保证与 `trim()` 相同，本机校验库对全角
空格的表现也有差异，Unicode 空白另锁运行时拒绝。标题放宽后还要检查其与题号
组合的布局：32 个汉字占 64 列，40/60 列窗口会先丢末尾题号；把进度置前，再经
真实面板布局核验每题与不同宽度，才能证明标题裁剪仍保留必要信息。

267. **相对目标为空与其 parent 为空是两个不同状态，不能共用兜底。**
`check.log` 的 parent 是空路径，可以锚到 cwd；`.` 规范化后的相对目标本身为空，
其 parent 不存在，回退到规范目标的 parent 就会越过 cwd、覆盖兄弟项目。先保留
`relative` 的 Some/None 边界，再在 Some 分支要求目标必须有 parent；不能把所有
取不到 parent 的情况塞进 `.or_else()`。审批发生在执行前，shell 稍后报目录错误
不会撤销已保存的权限。回归须同时核验普通/升级的项目选项、会话记忆与相邻目录目标。

268. **只用于初始几何的阻塞查询不该留在每次 resize 的路径上；程序自己掌握的位置就是答案。**
`PinnedBackend` 在 commit 内已经用 `last_cursor` 替代 `ESC[6n`，但 resize 仍走真实
CPR；当前端不再回答时，2 秒超时沿 `?` 直接结束 TUI。viewport 构造后每一帧都通过
`set_cursor_position` 把光标放到哪里告诉后端，之后的 clear/resize 都可以直接用这个值；
首个探测失败也不该终止会话——全高 inline viewport 无论答案是什么都锚在 top 0，回退
`ORIGIN` 即可。回归要同时钉住“resize 不再发 CPR”和“首个 CPR 失败仍能启动”，否则只
改其中一半，另一个无人应答的路径还会退出。

269. **缓存的是绝对坐标，坐标空间缩小后必须按新尺寸重新投影；“程序自己拥有的位置”也要区分旧屏幕和新屏幕。**
resize 不再查询 CPR 后，`last_cursor` 仍是上一屏的绝对行号；长高再提交可把它推到
y=59，缩回 30 行时 ratatui 用旧的 y 和 offset 算锚点，viewport 落到屏外，buffer
resize 直接 panic。回答缓存前要取当前 `Backend::size()` 夹住 x/y 并写回；这不是
CPR 的替代品失效，而是“自己拥有的位置”也必须跟着坐标系变化。回归要覆盖
“超过启动高度 → 提交内容把 viewport 推到底 → 缩回”，只测 shrink/grow 不提交内容
不会触发。

270. **常显的状态信息要排在会被截断的提示之前，并且自己也要有长度上限。**
分支原先只在开场会话头里，滚进 scrollback 后就没有了；放进页脚时若排在键位提示后面，
窄行会先把它截掉，等于没有“常显”。顺序应是徽标 → 分支 → 提示，截断从尾部开始；
但分支本身也不能无上限——worktree 分支名可以很长，不设上限会把提示整个挤出去。
另外，面板打开时终端光标会停在最后写入处，页脚变短会连带改变快照里的光标列；那是
终端状态而不是布局断言，接受基线时只该更新这一处。

271. **一个字段的 `None` 在一个消费者那里是“离开某状态”，换个消费者就成了“没有值”；新增显示前先核对生产者的语义。**
worktree 退出事件用 `branch: None` 表达“已离开 worktree”，页脚却把它读成“不在仓库”，
退出后分支直接消失。最干净的修法在生产端，但该事件形状被 parity 报告钉住；于是 TUI
在事件边界按新 cwd 重读分支，`None` 不再到达显示层。同一轮还暴露了“常显”的另一个
盲点：渲染函数的提前返回绕过了共用逻辑，只测 idle 会全绿。新增常显信息时，要把每个
可能替换/提前返回的表面都列出来各补一条回归。

272. **测试里 spawn 外部工具时，宿主配置也是输入；只给测试对象设局部值不够，必须把全局配置入口关掉。**
新 git 回归只设了临时仓库的 user.name/email，仍继承宿主的 `commit.gpgSign`、全局
`core.hooksPath` 等；一台开了签名却没有可用密钥的机器会让 base 提交直接失败，红的是
与 kloop 无关的配置。测试内的 git 要 `env_clear()` 只留 `PATH`，HOME/XDG 指向临时目录，
`GIT_CONFIG_NOSYSTEM/GLOBAL/SYSTEM` 全部关掉，再在本地写死签名与钩子路径——局部值只
覆盖同名项，覆盖不了没写到的全局项。判据：凡是测试自己 spawn 会读用户配置的外部工具，
先问“宿主哪一项配置能让它失败”，并把入口而不是某一项值关掉。

273. **配置引用的文件既有路径基准，也有读取时机；只验证读到了正文不足以锁定契约。**
系统提示词文件来自全局配置，相对路径应锚定配置目录，而不是恰好启动它的项目 cwd。
正文在进程启动时读取，服务端线程随后只组装各自的环境；若每开一个线程就重读文件，
同一进程的行为会随磁盘编辑漂移。回归应让 cwd 与配置目录分开，再在服务端启动后改
文件、打开不同 cwd 的线程，检查实际 provider 请求仍共享旧正文但工作目录各自正确；
另用重启并恢复旧会话证明新正文在下一进程生效。保留环境块与独立项目指令，不能把
选定基础正文变成覆盖整个已组装上下文。

274. **公开入口与它直接链接的使用示例，要一起核对文档语言，不能直接套用中文交流偏好。**
README 原本全英文，Plan 241 新增的系统提示词配置说明却只写中文，让英文读者无法
使用该能力，已在 `4e60602` 完整译成英文。随后复核 README 直接指向的配置示例，
发现同一能力仍只有中文注释；该文件虽已有零星混排，本次选择将新说明和原有搜索
后端短注释一起译成英文，保持 README 与配置示例对英文读者都可读。开发文档与交流
沿用中文。配置示例仅改注释，解析后的 TOML 与修改前完全相同，内容与完整差异复核、暂存前后
差异检查通过；配置示例修正提交号以本条所在提交为准。

275. **输入框显示出来的每样东西，都要有一个编辑键能单独删掉它；只测“提交时带上”不够。**
图片附件存在正文之外的列表里，画成输入框上方的 `📎` 行。当初的回归只锁了提交和
steer 时附件的去留，没问“粘错了怎么删”：Backspace 只改正文，附件只有提交和连按两次
Esc 清空整稿两个出口，用户粘错一张图就只能把草稿一起丢掉。修法是光标在正文开头时
Backspace 删最近一张(`📎` 行画在正文之前，删到它符合位置直觉),Delete 不碰附件。
判据：composer 每多一种可见状态(粘贴占位、附件、以后的别的东西),就问一遍“用户怎么
只撤掉这一个”，并把这条路径写进测试。(plan 242 随后把图片改成正文里的原子，这条
特例已取消，删除回到“相邻整块删”的统一规则。)
同一次修改第一版只改了附件那一段，漏了往上 33 行按键段的不变量“没有 undo，所以没有键
删得比一个字素多”(`app.rs` 的 `composer_action` 注释同样写着);两处互相矛盾，经评审才
补上。其实这条规则早就不准：相邻 Backspace/Delete 会整块删掉粘贴占位，现改写为“每按一次
只删一个看得见的单位”，并列出字素、粘贴占位、附件三种。判据：改一个键的语义时，
按键名和理由词(undo、delete)搜一遍整份 DESIGN 与注释，不只读功能所在那一段。

276. **设计一条用户消息的内容形状之前，先读每个 provider 适配器怎么序列化它;按最弱的那条设计。**
plan 242 原想照 codex 在每张图前加一个 `[Image #N]` 文本块，让模型按块对号。读到
OpenAI chat 与 Responses 适配器的用户消息路径才发现：它们把同一条消息里的所有文本块
直接拼成一段，图片统一放到最后——标签块会被粘到正文末尾，变成
`…[Image #1][Image #2]`,与图片的对应全靠顺序。Anthropic 才保留块的交错顺序。最后
定为正文在前、图片按编号跟在后面：三条路径都原样保住这个顺序，也不必改适配器或
回放与压缩锚点的读法。判据：凡是想靠“块的位置”传递语义(交错、前置标签、分隔块),
先把各适配器对 content 数组的处理读一遍，只依赖它们共同保住的那部分。

277. **一条规则只在某一个入口立住，等于给其余入口留了反例;要立在所有路径共同经过的那一处。**
plan 242 两处被评审抓到的缺陷是同一个形状。(a) 插入图片时 `insert_atom` 专门补空格，
防止标签和相邻字素粘连;但之后任何一次落在标签边上的普通输入(组合符、Prepend 字符、
删掉中间的换行)都走 `replace` 的通用循环，图片在那里被当成“切开”直接删掉——同一个
粘连，入口不同，结局一个保图一个丢图。修法是在 `replace` 里对图片也补空格，并且要在
光标按字素对齐之前做，否则光标会被对齐进与标签粘成一体的字素里。(b) “input 只收
text 与 image”先只加在 `turn_steer`,同用一个 `parse_input` 的 `turn_start` 仍把
thinking/tool_use 块塞进用户消息，换来内部错误或上游 400。修法是把判定收进
`parse_input`。判据：立一条不变量或输入规则时，先找出所有能破坏它/绕过它的路径，
落点选它们的公共咽喉(通用编辑函数、共用解析器),而不是当前正在改的那个调用点。

278. **编号是给人核对用的名字，不是给机器的序数;照搬参考的交互前先问它服务谁。**
plan 242 照 codex 让图片编号删后连续重编，理由是“发出去第 N 张就是 #N”,对模型
整齐。用户一句话指出代价：删掉一张后其余号全变，人核对不了删的是不是想删的那张，
新粘的还会复用刚删掉的号，像是删了又回来。改为不重编、不复用的高水位;
发送顺序随后也由用户改为按占位在正文里的先后——模型从左往右读到第 k 个占位，
对应的就是第 k 张图，不必再比编号大小。
判据：一个显示给用户的标识，先保证它在用户眼里稳定;对机器的整齐可以在发送那一刻
换个说法得到，不该拿用户能看见的东西去换。顺带一个读需求的教训：用户说“持续累加”,
我读成了整个会话，实际指一次输入之内(新输入要从 #1 起)——范围词有歧义时，先用一句
话把范围复述出来再动手，比改两轮便宜。

279. **工具结果的文本是写给模型看的，不是给屏幕看的;拿它当预览，用户最想看的那一格
恰好被截掉。** `ask_user_question` 的结果句以 “Your questions have been answered:”
开头，后面才是 `"<完整问题>"="<用户的选择>"`，而问题文本上限 1000 字符——转录行 80
列时第一行只显示到套话，答案永远在截断点之后;头行取的是同一段问题文本，同样截断。
用户答完之后回头看转录，只看到“✓ Ask 两件…”加一行 “Your questions have been
answered:”，看不出自己选了什么。修法是这一行不从结果句取内容:头行用面板自己的短
标题(多题显示 `N questions`)，下面一题一行显示所选标签;答案靠“入参里的问题文本 +
结果里 `"问题"=` 后面那个 JSON 字符串”配对得到，配不上(出错、结果被截断)就回退到
普通预览。
判据:一个 tool result 至少有两个读者(模型、屏幕)，写它的措辞是给模型的;原样塞进
转录行，等于让套话和最长的字段先占满宽度。展示层要么在结果里找到人真正要看的那一项、
且锚在**入参**上(不依赖那句套话的措辞)，要么明确回退——两者都做不到时才显示原文。

    补一笔(同日复审抓到的):把这种结果句当**结构**来解析时，任何原样插入的自由
文本都能伪造分隔符。`format_answers` 把所选选项的 preview 原样拼在答案后面，于是
首题预览里写一句 `"Which colors?"="Red"`，第二题就会被配上 Red——解析成功、不触发
回退，转录显示一个用户没选过的答案。修法不是让配对更宽容，是把这段已知文本先整段
跳过:preview 的原文就在入参的选项里，按最长匹配跳过去，跳不动就回退。判据:解析
一个"半结构化"的结果串时，先列出它里面哪些字段是**原样插入**的，那些字段必须在
解析结构之前被跳过；只靠"往后找下一个锚点"实现的解析，锚点本身可能就是被插进来的
数据。

    再审一轮又撕开一层(同一行):上一版"往后找下一题"的配对，遇到共享前缀的两个
preview 就失效——短 preview 是长 preview 的前缀，长版被 UI 那 4000 字符上限截断后
匹配不上，短版却能匹配，解析器于是走进长版正文，把里面的 `"Q2"="Red"` 当成第二题
答案，而且解析成功、不触发回退。两条修法合起来才成立:(a) 边界不再"查找"而是**精确
匹配**——首条跟在引言句后，其余每条必须正好在 `", "` 之后；(b) preview 不取"任意
已知文本里最长的一个"，而取**答案点名的那个选项**的 preview(答案以 label 开头，
label 可能互相嵌套，点不出唯一一个就回退)，它若不是后文的完整前缀(被截断、或对不上
选项)也回退。判据:凡是"在自由文本里找下一个锚点"的解析，只要结果会被人截断，就必然
出现"锚点还在、它前面的文本却缺了一半"的状态；这时能确认的只有**你亲手写进去的那
些字节**，所以要么按已知长度精确前进，要么明确回退，绝不用"找一个还能匹配上的"顶替。

280. **安全名单一旦被多个消费者各抄一份，漏项是迟早的；解法是收成一份“名字→谓词”，
不是让每个消费者记得补。** plan 243 里 `.kloop`/`.ssh`/`.gnupg`/`.aws` 被抄了 6 处
（路径判定、Bash 原文 needle、PowerShell 边界扫描、递归搜索的根下名单、沙箱凭据根的
两处），递归搜索那份漏了 `.env*`，于是 `grep -rn KEY .` 在含 `.env` 的项目里免审批读出
内容——同一条边界在别的路径上都成立，只有这一处失效。判据：凡“一组名字决定安全边界”，
第一件事是把它收进单一模块、只暴露 `dir_name_is_secret`/`file_name_is_secret`/
`name_is_secret`/`glob_component_sensitivity` 这类谓词；新增消费者只加调用，永远不再
抄数组。配套一条：**谓词可以按消费者区分粒度，但不能各写一套语义**（原文扫描只认目录
拼写，是因为把 `.env` 塞进子串扫描会把 `echo "add .env to .gitignore"` 判成敏感读取；
文件名判定留在路径/argv 层——这是同一份名单上的不同访问方式，不是第二份名单）。
另有两条同批教训。**(a) “Unknown” 不是安全结论**：解析层把 `~/`、`$HOME/`、glob 判成
动态是诚实的，权限层若因此直接丢弃该写目标，边界就凭空消失；正解是让解析层保留源文本
（`WordFact.raw`、`RedirectFact.raw_target`），权限层在能静态展开时展开、不能时至少按
最后一段名字过名单——安全判定只在“确实没有风险”时放行，不在“看不懂”时放行。
**(b) 给安全判定扩面时，先找“最小可判定证据”再决定拦多少**：用户要求尽量少打扰，
glob 拼写就没有走“凡点开头带 glob 都问”或“实际展开目录”，而是只问“这个模式能否拼出
名单里的名字”——`.en?`/`.s*` 拦、`.c*` 放行，既不读文件系统也不新增审批询问。

281. **补一条判定，要把“入口 × 拼写”的笛卡尔积逐个当反例走一遍；缺的那一格就是下一次
审查的第一条。** plan 243 首版把名单收成一份、递归改走选项簇、glob 按拼写求交、写目标
保留原文，四条都成立，但同一天审查又抓出六处：选项簇**解析失败**的入口没接（`rg
--no-config -.` 回退不认 `-.`）、**读取侧**重定向没接（`raw_target` 只给了写入侧）、
**引号拼接**的拼写没解码（`~/".bashrc"` 被当成含引号的文件名）、**明确给文件**时根列表
退回 cwd（把普通文件读当成目录遍历）、**动态纯文本**参数绕过了 echo/printf 豁免、以及
`.env*` 的**交集**用字面前缀近似（`.??`、`.e[ab]*` 被误拦）。三类错误方向不同（前三条
漏拦、后三条误拦），但成因相同：每条都只修了“我看见的那个入口/那种拼写”。判据：新增
一条安全判定后，拿三张清单自查——(i) 入口：严格分析 / 局部事实 / 回退分支 / 读侧 / 写侧、
解析成功与失败各一遍；(ii) 拼写：字面、`~`、`$VAR`、glob、引号拼接、字符类、长度边界；
(iii) 两个方向都验证：能拼出敏感名时拦住，拼不出时放行（误拦和漏拦同样算缺陷）。
另外，近似要标出来：字面前缀只是交集的近似，一旦近似会把反例放进名单（`.??`），就得
换成真判定（在模式自动机上吃前缀），而不是在近似上打补丁。

282. **“输入”和“选项读的文件”是两种角色；语义里带状态的解析（引号、字符类）不能按字符
数截断。** plan 243 第二轮的四条都是这两种错误。`rg -uu -f patterns.txt` 里的
`patterns.txt` 会进 `path_arguments`（它确实会被打开），但它不是搜索根；把两者混成一张
列表，就会在“过滤掉不是目录的项”之后得出“没有根”的结论，而命令其实在 cwd 下递归。判据：
参数里凡是“会被读”的东西，先问它扮演谁——搜索根、模式来源、参考文件、输出目标——再决定
落到哪条判定；一个列表同时服务两种角色，迟早有一边按另一边的规则被过滤掉。另一半：
`[!]]` 是“排除 ]”，否定符后的第一个 `]` 是成员而不是结束符；`O'Brien.txt` 在双引号里
是文件名，单引号才是引用。按“遇到某个字符就收尾”的规则解析带状态的语法，会把合法输入
切成两段，而且截断后的结果往往比原文更“安全”或更“危险”得毫无道理。判据：解析带引用/
字符类的语法时，状态机（当前引用、已收成员）先行，`]`、`'`、`"` 这类字符的意义由状态
决定；回退到近似判定时保留**能否定**的那部分证据（`.c{…}` 的 `.c` 前缀能排除敏感名就
继续排除），而不是一刀切返回“可能命中”。验证这类修复要同时放一条“该拦的拼写”和一条
“该放的拼写”，单测与 gate 各一条，否则很容易修好一边压坏另一边。

283. **引用状态属于“位置”，不属于“整条字符串”；一个全局标记会把前缀和后缀绑成错的关系。**
plan 243 第三轮：`$HOME/'.bashrc'` 里 `$HOME` 未引用（展开），后缀在单引号里（字面量），
落点是 `~/.bashrc`；实现却把“出现过单引号段”记成整条拼写的属性，一旦为真就拒绝展开，
于是敏感重定向与 deny 规则一起失效。修法不是把标记改得更细，而是改成按位置解析：先让
状态机从开头消费前缀（`~` 只在未引用时展开、`$HOME` 在双引号里仍展开），把消费后所处的
引用状态交给后缀的独立解码。判据：只要一条语法允许“同一条拼写里不同区段处于不同引用/
嵌套状态”（shell 的 `'…'`、`"…"`、`$(…)`，模板语言的插值），任何“整条串有没有 X”式的
布尔都不足以决定某一段要不要展开；先定位区段，再问该区段的状态。同一轮的另一半同样
成立：名字/路径判定要拿**还原后**的拼写（`cat "$PWD/.env"` 的引号不是文件名的一部分），
而 glob 判定宁可保守（还原后的 `.en?` 仍按模式拦），两者都建立在“先按位置还原、再判定”
这一步上。


284. **语法信息在事实层丢掉，消费者就只能各自重建半个解析器；修复应改变事实模型。**
plan 243 连续几轮把词压成 `Literal`/`Unknown`，再让权限层按原文猜 home、引号和路径。
补一个后缀引用，又漏一个空引用前缀；误把 `$HOME` 当路径根，就连 `$HOME.bashrc` 的
字符串连接也变成了目录连接，`$HOMEBREW_PREFIX` 也被错当同一变量。根因是引用和变量
边界没有跟着 AST 进入事实。现在统一保存有序词片段，由一个受限求值器解释；消费者只拿
已知/部分已知/未知结果，未知效果也不能从 deny 输入里消失。判据：出现第二处“去引号/
猜前缀”的逻辑时，先检查上游事实是否丢了后续判断必需的信息。验证用实际 shell 的参数
字节作对照，再测等价拼写在各入口上的同一权限结果；仅把新增字符串样例喂给同一段
字符串帮助项，发现不了事实模型本身的错误。环境也必须来自实际执行链：工具 shell 会
回放捕获的登录环境，它的 HOME 不一定等于父进程；用后者求出“已知目标”同样会错判。
局部风险求值和严格授权须保持单向关系：
前者能补拒绝证据，不能借此扩大后者的可信语法范围。

285. **剥离包装器不能只返回“剩下哪些词”，还要返回被丢掉的执行效果。**
`env HOME=… bash -c …` 的赋值在 AST 中是普通 word，和 shell 前缀的 variable_assignment
节点不同，但它同样会改变内层 HOME。原剥离器已经识别并丢掉了赋值，事实层却只能靠
另一份节点/命令名单猜环境，于是把内层路径错误地定到父 HOME，窄 deny 再次失效。
判据：任何去包装、规范化或降糖步骤，只要删掉的输入会改变执行环境，就必须让结构化
结果携带该效果及完整性，下游直接消费。包装器的带值选项必须连操作数一起解释；未知
选项不能假装成无参开关，近似结果只能用于风险前缀。效果也有进程作用域：env/sudo 改
内层环境，不会改外层重定向或后续命令。测试须同时覆盖内层收紧与父环境不受污染。

286. **事实是否可靠取决于未知词的位置，不能由包装器剥离掉多少词决定。**
`sudo cat $F` 的字面前缀已明确被包命令是 cat，剥离后变短只是成功识别了包装器。
把它标为整段不可靠，会给无写入调用增加未知写效果，还会取消兄弟节点中受保护正文的
例外。判据须问缺失的是命令名、包装器操作数、执行体还是普通参数。动态命令/脚本文本
仍未知；已知 `-c` 脚本后有动态位置参数时，仍须分析已知脚本里的读写。测试既要防漏拦，
也要覆盖普通动态参数不误拦，以及同段脚本里独立证据的边界。严格授权继续保持 opaque。

287. **放宽一条硬边界时，失败方向必须是拦；被放宽的东西不能成为通往受保护物的跳板。**
`.kloop` 进凭据名单是为了保护 `~/.kloop`，可 kloop 自己会在每个仓库里建 `.kloop/worktrees/`，
按名字判就让仓库根上的 `grep -rn` 永远被拒。271 改了三版。首版只认私有状态根：证明“是状态根”
失败就放行，Git Bash 的 `/c/` 根、花括号、glob、firmlink、`..` 都能读到凭据。第二版按 `.kloop`
下第一层条目判，名字不怕换拼写，却把 `~/.kloop/skills` 放成可读——`cd` 或链接进去再 `..`，
之后的拼写里没有 `.kloop`，名字规则永远看不到。定稿：只放行**能证明**不是状态根的 `.kloop`，
证明不了就按名字拦。判据：放宽前先问两件事——证明失败时往哪边落；放行的东西能不能被拿来
改变后续拼写的落点（cwd、符号链接、相对路径）。两者都要落在“拦”。会写或未知的命令自带
换目录、换根的选项，它们的参数不能当定位证据。回归两面都要：本产品正常使用后的仓库形状 +
日常命令要放行；换个拼写、换个落点、经跳板读同一个受保护文件要拒绝。

288. **记忆键的粒度由“两个词是否描述同一个对象”决定，不由切片位置决定。**
两词前缀在 `git commit` 上是命令+子命令，在 `timeout 600`、`git -C`、`python3 -c`
上是包装器或一次调用的参数；同一套切片放在不同 argv 上，语义就变了。判据：一个键要
在未来复用，它的每个分量都必须是命令本身的身份，而不是这一次运行的值。文件侧的同形
错误是“记住原文别名”：符号链接父目录让同一个拼写落到别处，所以 allow 必须按规范目标，
deny/ask 才需要兼顾别名。收窄时还要保住升级路径：记忆变 None 不能落进更宽的通配档。
反过来，为了不漏拦而扩大证据（未知词占位、每个起点各试一次）只能用于 deny/危险判定，
不能回流到 allow、只读或记忆。

289. **“能定位命令”与“知道全部效果”是不同事实，不能用同一个完整性开关表示。**
plan 244 第一轮为保住 `xargs -I` 的参数替换和 `time -o` 的写入，把包装器直接判成
不完整；事实层于是跳过内层脚本，把原本可见的 `rm -rf`、deny 前缀与敏感读取一并丢掉。
同一个开关还把逐字升级变成 opaque 的通配升级。修法是把语法定位、参数改写和未知写入
分开；未知效果收紧授权，不能取消已有风险证据，更不能变成更宽的记忆。验证须横跨
普通权限门、主动脱沙箱与程序升级三个入口，同时检查“该拦的仍拦”和“同意没有变宽”。

290. **替换前的字面风险不是替换后的风险上界。** `xargs -I marker bash -c 'marker'`
的实际命令完全由 stdin 决定；只保存 `arguments_unknown` 而不保存替换串，分析器仍会
把 `marker` 当成命令名，`bash(rm *)` 的硬 deny 就被绕过。替换还可改变语法，给原词
加一个未知值不够：进入 shell 正文或包装器控制参数后，应把执行体身份记为未知，风险
侧保守匹配并拒绝无法排除的敏感读取。回归必须让替换串实际出现在命令、参数和目标里，
同时验证“只作为直接数据参数”的对照，不能只测没有发生替换的脚本。

291. **路径比较的归一化不能先改写嵌在路径里的不透明 ID。** 日志豁免原先只接受数字，
改成 Base58 后仍先把整条命令或文件名转小写，再调用严格 ID 校验；合法 `L` 变成了
被排除的 `l`，后台日志和溢出结果于是偶发不可读。旧夹具只把数字扩成 11 位数字，
新格式里会改变判定的字符一个也没覆盖。判据：同一个字符串同时包含路径结构和外部
身份时，结构按文件系统比较，身份按自己的契约原样校验；先分清两者，再归一化。
编码迁移的回归要使用新旧字符集差异处，并覆盖原文扫描、路径判定和原生读取入口；
放行一个 token 的测试必须带上相邻凭据与非法文件名，确认豁免仍有边界。

292. **未知身份与未知参数角色要分别保守，不能共用“一律危险读取”的开关。** 包装器
在动态控制前停止时，即使还没看到替换选项，也无法确定后续执行体，必须生成未知命令。
反过来，已知命令的未知值不等于未知命令：`touch` 的目标、Git `-m` 的消息和显式搜索
模式都有稳定角色。替换事实保留位置及已知前后缀，再由同一参数角色解析器判断读取；
自由位置的未知首字节仍可能变成新选项。风险视图只保留真实包装器与命令，不能把已定位
的数据也猜成命令。包装器的未知控制也须与固定名称、带引号单词值的赋值区分。
回归须覆盖未知点前后的控制参数、真实读取位置和该放行的对照，
同时断言 deny、敏感门与危险标签，不能只验证“最终没有执行”。

293. **参数角色必须与授权结论分开，并由字面值和未知值共同消费。** 先用只读名单筛
角色，会把输出参数丢回“可能读取”的兜底；只给替换分支补角色，则同一消息、格式和
路径又有两套答案。角色应保留读、元数据和写方向，危险名单、敏感读取和写入规则再
分别消费。命令名定位也要先处理全局选项与参数边界；双引号中的单值命令替换不能被当成
多个执行参数，其内部命令却不能丢掉。回归须同时检查字面/替换、数据/输入/输出以及
原有规则是否仍能命中，不能用取消读取误报的方式把写入事实一起删掉。
元数据不读正文也不代表可访问凭据名称；敏感元数据政策须独立判定，未知替换目标不能
绕过已有硬限制，同时不能因此把元数据操作标成破坏性操作。

294. **局部参数角色不能消除全局风险证据，单词边界也不是值安全的证明。** 数据经文件、
环境或管道被后续命令重新当成路径使用时，跨调用静态推算没有可靠闭包；应保留原文
证据，并让所有来源的未知读取走同一硬限制。单值 env 赋值仍可定位内层命令，但变量
读取不能因为来源不是 xargs 就被当成未命中。写入事实也须保留凭据/状态与 VCS 的类别，
不能只剩“敏感”布尔量，再由审批顺序偶然决定是否硬拦。回归要覆盖生产数据到消费路径
的链路、manual/bypass 和明确允许的数据对照；静态门不宣称完整文件隔离，运行时保护
的覆盖范围必须另有证据。

295. **方向正确不等于目标安全，已经定位的未知输出不能只保留给可跳过的审批。**
硬边界保护凭据与状态写入时，字面路径、变量和 xargs 替换必须遵循相同的未决判定。
区分“已定位但词值未知的写目标”、“已知词值、仅 cwd 未知”和“执行未建模、只知可能写入”，
可在现有事实层修复，无需推算 stdin，也不必把普通 env 赋值后的已知目标或所有未知执行
直接升级成敏感写入。读取与写入错误保持方向，
回归同时覆盖选项输出、重定向、普通目标和 deny 优先级。名称保护若只针对路径参数，
文档应明确边界，不能让数据角色与全局禁词的表述互相矛盾。

296. **一个同意的作用域要绑定到触发它的事件，不能当成同一件事的通用通行证。** “记住这次沙箱升级”
   在一次拒绝里被授予，却被执行前的 `sandbox_escalation_remembered` 当成“以后都不进沙箱”；
   而第 8 层自动放行的全部前提正是“执行时真的会进沙箱”。修法不是再加一层检查，而是把通配
   查询移回它唯一的触发点（拒绝后的升级分支），逐命令记忆仍可提前跳过。“记不住具体范围时退到
   最宽的一档”也是同形错误：`remember` 为 `None` 的可解析命令只该提供 `Once`，不能因为窄范围
   表示不出来就送整会话通配。第二个容易混的判据是 `reliable`：它同时表示“解析树不完整”和
   “包装器效果未知”，前者丢掉局部命令事实、后者仍保留；自动放行应只看 `facts_complete`，
   否则会把 plan 244 已接受的未知效果调用一并变成必问。路径归一化同样只能有一份，且
   “解析失败”必须显式传播到 allow 与记忆，不能拿词法拼写顶替物理落点。最后，验证“取消后不
   spawn”不能靠子进程是否来得及写标记——用不存在的可执行文件，旧代码报 spawn 失败、新代码
   报 interrupted，才是不依赖调度时机的红。

297. **“无法可信解析”不等于“什么都不知道”，但保守别名只能进入拒绝方向。** 断链叶子让
   `resolve_nearest_existing` 返回 `None` 是对的（不能假装知道物理落点），可 `PathFacts`
   随即把 `relative` 清空，而绝对别名又无法 `strip_prefix(cwd)`，于是相对
   `bash_write(logs/**)` 同时失去两条证据：`/work/alias/logs/out`（alias 指向 cwd）不再
   命中 deny，第 8 层沙箱自动放行后真的创建了文件。修法不是让未解析目标重新变成“可信”，
   而是把两件事拆开存：`resolved` 继续管 allow/containment/记忆；另存宽松的最近祖先别名
   （`deny_alias` / `deny_alias_relative`）只给 `matches_path` 的 deny/ask 方向。判据：
   同一份路径事实里，**“能证明安全”和“能证明危险”需要的可信度不同**——前者要物理落点，
   后者宁可多拦。回归要同时断言 deny 命中、allow 不命中，否则修好一边会掩盖另一边。

298. **信任边界要看“读到的字节实际属于谁”，也要看“这段字节是谁写的”。** 指令文件原先
   只对 `@import` 做词法路径判断，顶层文件、rules 目录与符号链接都不经过它：指向私有
   凭据文件的顶层 `AGENTS.md` 也会整份进入每次请求。词法 `..` 判断拦不住符号链接，正确
   判据是 canonical 落点——先解析再比较，且四个入口共用同一段代码，否则修好 import
   仍会从 rules 目录漏。同类读取发生在 kloop 进程内，沙箱的私有状态拒读不覆盖它，
   边界只能由这个读取者自己保证。注入这边同理：旧顺序是“先拼参数再扫描”，等于把模型
   给的 `arguments` 当成作者正文；应先在作者写下的字节上找标记，再分段替换，参数插入的
   文本与末尾 `ARGUMENTS:` 行都不参与扫描。保留“命令内部可用 `$ARGUMENTS`”要靠单独
   替换命令文本，而不是把扫描挪到替换之后。共享的权限 helper 也有同形问题：
   `check_call_with_execution` 会把 Stop 抹成普通拒绝串，turn 内的入口必须改用返回
   `Refusal` 的变体，并保留 notice；turn 外的 slash 路径则继续用旧入口，因为那里没有
   可取消的 turn。回归要分别覆盖“越界符号链接不被读入”“参数里的标记保持字面”
   “Stop 真的 cancel 且不执行命令”，三个都是行为分叉而不是同一断言的不同写法。
   审查补了一层：避免参数注入不能靠“整体不替换”；可信来源要分开处理——作者写下的
   `${CLAUDE_SKILL_DIR}` 可以先展开再扫描 `@file`，模型给的 `$ARGUMENTS` 不能。只按
   “扫描原始正文”一刀切，会把作者正常的目录引用一起弄丢，这是比漏洞更隐蔽的功能回退。

299. **同一件事有多个调用点时，加固要收在一个入口，而不是在每个调用点重复。** Git 的
   仓库选择来自父进程环境：hook / `rebase -x` 里的 `GIT_DIR`、`GIT_WORK_TREE`、
   `GIT_INDEX_FILE` 会让 `git -C` 仍然读另一个仓库。身份探测早就清了这些变量，但
   worktree、启动快照、TUI 分支和 scheduler 各自起进程，于是同一个 cwd 在不同界面有
   不同答案，共享的 `GIT_INDEX_FILE` 还会让一个 worktree 的 status 改写另一个仓库的
   index。把 `-C`、`env_remove` 与 locale 收进一个模块，再给“是否屏蔽全局/系统配置”
   一个显式变体：身份探测要 hermetic，worktree 变更与状态快照要尊重用户的 Git 配置。
   判据是“这次调用代表谁”——探测代表 kloop 对仓库拓扑的判断，变更代表用户自己的
   Git。测试 Git 环境钩子也放进同一入口，夹具才不会各写一套隔离。

300. **已经解析过的稳定身份，不要在调用点重新算一遍 key。** scheduler 原先自己再跑一次
   `rev-parse --git-common-dir`，对 `to_string_lossy()` 做摘要，同时留下三条失败路径
   （工作区输出非 UTF-8、common dir canonicalize 失败、非 UTF-8 路径撞 key），而同一
   进程里 `WorkspaceIdentity` 已经解析过 common dir。key 直接取 `session_partition()`
   后，仓库与 linked worktree 共享、普通目录自成一区、探测失败也总有目录域 key，启动
   不再因为 git 失败而失败。用户明确说不需要兼容时，不要为旧目录加双读或迁移分支——
   兼容代码本身也是要长期维护的失败面。

301. **早返回的分支要把“准备工作”一起早返回，有副作用的东西永远放在分支之后。** 为省一行，
   `SessionStore::dirs`/`ensure` 先 `WorkspaceIdentity::resolve` 再进 Hermetic 分支，
   于是 `--mock --serve`、`--mock --list-sessions` 也会启动 Git，PATH 上的包装脚本还能
   让它们阻塞。判据是副作用（进程、文件、网络）只能在确定要用的分支里发生。回归可在线程
   内计“构建了几条 Git 命令”，不必改进程环境，就不会和并行测试互相污染。反方向同样要
   记住：统一入口只覆盖它明确列出的输入；测试夹具原有的 `env_clear`、空 `core.hooksPath`
   是独立契约，删掉后 `GIT_TEMPLATE_DIR` 这类没进名单的宿主输入仍会漏进来。

302. **换标准库实现前先把它的定义域量一遍，不要凭印象补防御。** 把
   `truncate_at_char_boundary` 换成 `str::floor_char_boundary` 时，因为以为
   `index > len` 会 panic，额外加了 `.min(len)`；实测 1.98.1 在 `index >= len` 时直接
   返回 `len`，这层夹取只是冗余代码，却让实现、注释和教训一起假设了一个不存在的契约。
   判据：替换 helper 时先在空串、恰好 `len`、超过 `len`、多字节中间各跑一次，再决定
   是否需要防御；标准库文档或实测才是契约，不是记忆。

303. **原子替换的权限来自目标，不来自临时文件。** `create_file` 以 0600 建临时文件，
   `rename` 会把这个 mode 一起带过去；用它覆盖用户拥有的文件(如 `.git/info/exclude`)
   就把 0644 悄悄改成 0600。共享替换函数要在写入前读取目标已有权限并 `set_permissions`，
   回归要先构造 0644 再断言替换后仍是 0644——只断言内容会漏掉这类丢失。

304. **“取消时会等清理”不是 dispatch 的通用契约，只有三个出口例外。** `run_one` 的取消
   分支只在 deadline 已到期、前台 Bash 已 spawn、本地 send 已提交时继续等 future，其余
   调用直接丢弃它。资源若“先创建、后面某个 `?` 才成功提交”，清理代码就永远到不了；
   文件类资源用创建即生效的 Drop 守卫，成功后再 `disarm`，不要写在可能失败的步骤之后。
   异步资源（worktree finish）要由一个比工具 future 更长寿的 supervisor 持有，并登记进
   会话级 `TaskTracker`；退出时先 `close()` 再按既有的 2s 上限等待，不能只靠裸
   `tokio::spawn`，也不能让 `fresh_session` 继承旧会话的 tracker。

305. **保护一个新建文件，直到“另一个所有者真的接手”才算提交。** rewind 的 fork 分支在
   `inspect/recover`、`replace_session`、路由采纳之前都不是任何会话的文件；server fork
   在 `resume_options` 与 `spawn_thread` 之前也一样。守卫必须把这段整个跨过去，并且在
   `history.rebase`/`spawn_thread` 之后才 `disarm`；只在取消分支手写一次
   `remove_file` 会漏掉其余失败出口，而它们的 mtime 最新，正好会被 `--continue` 或
   `thread/list` 选中。

306. **创建函数内部也有资源已经属于本次调用、调用方却尚未接手的窗口。** `worktree::create` 在
   `git worktree add` 成功后还要 canonicalize、`verify_provenance` 的 git 查询；
   取消点若落在那里，函数永远走不到自己的错误回滚，调用方也只拿到一个被丢弃的
   future。删除守卫要在 add 成功后、后续验证之前建立，Drop 把异步回滚交给会话 tracker。
   **add 失败或完成前取消不能回滚**：进程内锁不跨进程，同名树/分支可能已由另一个
   kloop 创建，强制删除会毁掉对方的未提交工作——只有 add 成功才证明资源属于
   本次调用；此前取消允许残留部分资源。已取得删除权后的回滚沿用有界重试。

307. **取消后的“结果”已经没有人读，清理信息必须独立发布。** 前台子 agent 的 supervisor
   返回的 `Result` 只对还在等它的调用方有意义；turn 被取消时那个 future 已被丢弃。
   不能只在 `Err` 分支发 Note：子 agent 已经 Completed、supervisor 正在 `finish` 时
   取消，`result` 仍是 `Ok`，把保留路径拼进文本一样没人读。保留位置和清理失败都应在
   supervisor 里无条件发 `Event::Note`；成功路径可以继续把位置附在工具结果里，
   两者不互相替代。

308. **在错误分支解除守卫，挡不住取消时的 Drop。** add 的 `Err` 出口即使不再删除，
   只要守卫在 add 前已武装，等待期间取消仍会绕过错误分支，强删并发创建者的同名资源。
   删除权应由已确认的成功建立，不能靠某个返回出口补救。回归分别覆盖返回错误和丢弃
   future：暂停竞争败方、让另一创建者写入文件，再取消败方并等待 tracker，核对成功方
   的文件内容与分支仍在；只检查正常错误返回的测试不能代表取消出口。

309. **`staged` 在同一个 `History` 上表示两件事：本轮的输入，和 hook 输出的上下文。** 判断
   “这一轮是不是没发生”只能问前者：`has_staged()` 在 `run_turn` 的调用方先 `record`
   了输入后仍会因 hook 上下文为真，于是终止行被跳过、hook 文本留到下一轮，被
   `take_staged().next()` 当成输入还给用户。入口处记下 `input_staged`，并且还要再查一次
   `has_staged()`：轮内一旦有输出，stage 已被提交，此时 abort 是真实的一轮。两类调用方
   （自己记输入的 `run_turn`、stage 输入的 `run_turn_with_input`）都要有回归。

310. **上下文估算要模拟计费，不要模拟线缆字节。** 图片按 base64 原样序列化会让 400 KB
   的截图估成十几万 token，预测压缩、`keep_from_index`、`/context` 一起虚高；API 按
   降采样后的视觉分辨率计费，固定按每图 1600 估比读头部换来的精度更值。凡是“把请求
   序列化一遍再数”的估算，都要先问这个块在 provider 那里按什么计费。

311. **分段文本的拼接要跟踪来源，不要用“前缀 + 最后一轮”。** 截断续写链的前提是下一轮
   只返回剩余部分；一旦中间夹了带文字的工具轮，这个前提就没了，前缀式拼接会丢掉工具
   轮的文字。用“片段 + 续接标志”累积：紧跟截断或流恢复的轮次直接接上，其余另起一段，
   成功与错误出口共用同一份结果；单测钉 A1/A2/B+tool/C = `A1A2B\n\nC`。

312. **同一份事实不要维护两份派生状态。** `truncated_prefix`、`produced_text`、
   `truncation_broken` 三份状态在工具轮、错误出口和续接之间很容易各说各话；收敛成一个
   片段列表加一个“下一轮是否续接”的标志后，拼接规则只有一个入口，成功、截断耗尽、
   流失败、取消都读同一个 `deliverable_text()`。审查要专门走一遍每个 exit，确认它们
   看到的是同一份文本。

313. **被拒绝请求的尺寸必须在请求真正发出前量。** 预测压缩会改写 history，轮首提醒还会
   追加消息；在压缩前算出的 `estimated` 记录成窗口上限，等于拿一个从未发出的尺寸当
   测量值。任何“失败后记录当前大小”的路径，都要在最后一次可能改变内容的步骤之后重算。

314. **“空内容”在不同阶段含义不同。** 一轮本身的纯空白文本可以不算一段回答，但在续接链里，
   `" "` 可能正是被截断句子的词间空格；用 `trim().is_empty()` 统一跳过会得到
   `helloworld`。续接状态只忽略真正的空串，另起段时才沿用空白跳过规则。

315. **“没有 route 时间线”不等于“没有会话”，但“首行坏了”也不等于“空会话”。** 旧校验用
   空 timeline 拒绝一切无 route 文件，顺手兜住了首行损坏的文件；放宽成允许 preamble-only
   之后，`intact_lines` 会把一行语法错误的开头当成断尾，恢复再把整份文件截成 0 字节。
   判据要落在“有没有任何完整行”：`lines.is_empty() && intact_end != raw.len()` 必须报错；
   真正空的 claim 文件（0 字节或只有空行）才是空会话。

316. **先读后加锁的恢复路径，不能只删掉第二次读。** 原实现是 inspect → 取 lease →
   再 inspect 一遍；把重复读去掉时，租约必须提前到读之前，否则 `max_seq`/`intact_end`
   是按“别人还可能追加”的字节算出来的，截断会吃掉新行。让 `recover_for_writing` 只接受
   带租约的 `SessionRead`，比在每个调用点写注释可靠。

317. **锁要长在资源本身上，不要做成旁路文件。** 在仍持有租约时 unlink `.lock`，
   `open` 与 `try_lock` 之间有窗口：后到者可能拿到旧 inode 的锁，同时第三个进程新建
   同名文件并加锁，于是两个 writer 同时写一份 append-only 会话。会话文件从不替换或
   rename，直接 flock transcript 就没有“锁文件与数据文件谁先删”的问题，也不会累积
   sidecar；空会话 Drop 先释放再 unlink（Windows 不允许删除仍有打开句柄的文件）。恢复
   用“必须已存在”的加锁变体，免得把缺失的路径顺手创建成空会话。`StateLock` 仍服务
   `project.lock` 这类没有数据文件可依附的锁。

318. **`read_line` 到 `String` 会把一行的坏字节升级成整个文件的错误。** 需要“坏行跳过”的
   读取一律 `read_until` 到 `Vec<u8>` 再 `from_utf8`：否则一个截断的多字节字符会让
   `session_digest` 整体失败，picker 丢掉 `origin`（子 agent 重新出现）和 mtime。

319. **append 失败后不能“下次再试”。** `writeln!` 可能只写进半行，下一次 append 会粘在
   残段后面，形成永远解析不了的行；`intact_lines` 在那里停下，恢复会丢掉它后面的全部
   内容。writer 必须在第一次写失败后中毒，即使文件权限/磁盘空间已经恢复。

320. **collect 之后取 `next()` 不是惰性。** `resumable_sessions(dir).into_iter().next()`
   会为“只取第一个”digest 全部会话；要的是迭代器链上的 `.next()`。把 digest 函数做成
   参数，就能用计数闭包钉住“只读到第几个”，而不是靠代码形状自律。

321. **失败回退要退回目标自己的状态，不是调用方当前的状态。** rewind 把 live route 写进
   分支失败时，回退到旧会话的当前 revision，会让之后每一条 assistant 消息的 provenance
   指向分支 timeline 里不存在的 revision，下次 resume 整份分支都读不出来。回退必须是
   分支最后一条 receipt 经 catalog 还原出的 route。

322. **拥有文件的 Drop 之后，不要再按路径补一刀。** 线程文件从 `claim` 起就是 writer 的，
   `spawn_thread` 失败时 History 的 Drop 已经删掉空文件；外层再 `remove_file(path)` 一次，
   若另一进程在同一秒复用了这个 ID，删掉的是对方的会话。清理权只能有一个所有者，错误分支
   不是第二个清理点。

323. **锁和 I/O 必须是同一个句柄。** 先锁路径再按路径重开读写，中间隔着 unlink + ID 复用：
   你可能锁着旧 inode、却把字节写进新会话。读取、截断、追加都用 lease 锁住的 `File`，
   空会话也在持锁时 unlink；“锁身份校验”最好的形式就是根本不重新按名字打开。

324. **CLI 与 server 的会话开启分支要共享在 core 里。** server 有 `has_provider_route`
   分支、CLI 无条件 `adopt_provider_route`，于是同一个“只有 preamble”的文件一边能开、
   一边报 timeline missing。把“先看有没有 timeline，再决定写 initial 还是 adopt”收成
   `History::adopt_or_initialize_provider_route`，前端只调用它。

325. **持有常驻 fd 之后，权限类失败注入会失效。** 旧测试靠 chmod/删父目录制造 append
   失败；writer 现在一直握着打开的文件，这些操作不再影响写入。失败路径要用显式的
   test-only 注入点（`inject_append_failure`），否则测试会悄悄变成“成功路径”。

326. **平台锁语义不同，锁在数据文件上不是可移植的决定。** Unix `flock` 是 advisory，读者
   不拿锁就能读，所以可以直接锁 transcript；Windows `LockFileEx` 是 mandatory，第二个
   句柄（同进程也算）读不到被锁字节，会挡死 `thread/read`、`thread/list`、fork。要么
   Windows 用 sidecar，要么接受活跃会话不可读。把“租约 = 排他 + 读写句柄”抽成一层，
   平台差异只留在打开租约的那几行。

327. **抢锁失败就等于没有所有权，清理不能只看“文件是我建的”。** `create_new` 与抢锁之间
   有窗口：另一进程可以 resume 这个已存在的文件并拿到租约。失败方按 `preexisting=false`
   去删，删的是赢家的 transcript（对方还通过打开句柄继续写）。Drop 的清理前提必须是
   `lease.is_some()`——“我持有租约”才是所有权，创建动作不是。

328. **Windows 交叉检查缺的是 C 工具链，不是 Rust bindings。** `aws-lc-sys` 的
   `pregenerated` 类 feature 并不存在——预生成的是 bindings，且默认已启用；在 macOS 上
   编 MSVC 目标失败，是 `jitterentropy*.c` 找不到 `windows.h`。要本地交叉 check 就给
   目标装 SDK/C 工具链（`cargo-xwin` + LLVM，或 mingw），不要改依赖树；真要在 Windows
   上保持原语义，也只能这么做。顺带：cross-check 会暴露 Windows-only dead_code
   （RAII 字段、只在 Unix 分支用的访问器），这些是 host clippy 看不到的。

329. **释放租约后的“重试删除”会删掉别人刚复用的 ID。** 空会话清理可能部分成功（JSONL
   已删、sidecar 没删）。如果失败后释放租约、再按路径重跑整组删除，另一进程可以在空隙里
   用同一个 ID 新建会话并拿到旧 sidecar，第二次删除就删掉它的 JSONL。删除只在持锁时做
   一次；失败就留下空文件（或孤儿 sidecar），绝不释放后再按路径删。

330. **消除未知值误报，应补值域证据，不能给执行器的全部参数贴“数据”标签。**
   `cargo test -- "$t"` 的 `--` 后属于测试程序，可能有自定义参数；按命令名豁免会把
   文件选项一起放行。固定 `for` 列表才是这次可验证的证据。只枚举独立、带双引号的
   普通小写标量引用，排除 shell 特殊参数、变量改写、选项值和复杂控制流，并给列表设
   上限；未知裸命令也不能猜它不改变量，Zsh 的 zstyle、vared 与 stat 同样能赋值。
   任何不满足条件的语法仍未知。细化只供风险路径求值，不能顺便把复杂脚本变成只读
   或前缀授权。

331. **分析之后再改写事实，会漏掉分析阶段从同一个词推导出的东西。** 上一条循环修复在分析
   结束后才把 `"$s"` 换成字面值，此时嵌套 `-c` 要不要解析、包装器怎么剥离、可靠性如何，都已
   按“未知”定完；`bash -c "$s"` 的正文于是从没被当脚本，反被当普通路径参数放行。要让一个值
   “和写在原处一样”，就在分析之前替换，让每个派生结论按新值重算；展开会触发嵌套再分析时，
   要同时限制展开数和层级。同一类问题：权限层的逐参数路径检查不是脚本分析器，shell 正文
   只要落进普通参数（`bash -e -c`、`-c --`），就等于没检查。

332. **多个 shell 共用一份选项解析时，只能认它们语义的交集。** 上一条实测了 `-c`、`--`、
   `-o 名字` 三者一致，就按“字母 o 取一个值”推广到所有簇，漏了 zsh 的附着写法
   `-oshwordsplit`：同一个 argv 在 bash 和 zsh 里正文位置不同，按其中一种解析就会让另一种
   的正文落进“值”里。交集之外一律按认不出处理。反方向也要收窄：“首个选项不是 `-c`”只是
   “可能读启动文件”的粗略代理，会把 `-e`、`-o pipefail` 这类无关选项一起判成 home 未知，
   硬拒绝本来安全的 `$HOME` 路径；该用真正决定启动行为的选项（`-l`、`-i`、`--login`）判断。

333. **按需校验不要塞进提交门禁。** Windows 交叉检查依赖本机工具链、首次要下载 SDK 并全量
   编译（二十多分钟），日常提交不该背这笔成本。把它做成 `make check-windows`（缺工具跳过、
   与 `check-release` 同级手动运行），`make check` 保持本机门禁不变；用户 2026-11-04 明确。

334. **一个失效的注册条目要跳过，不能整表失败；但“仓库根”不能这样降级。** `git worktree list`
   的每个条目都 canonicalize `?` 时，一个被手工删掉或所在卷未挂载的无关 worktree 就让全仓
   create/enter/finish 一起失败。逐条 `continue` 是正确粒度；但第一条注册是仓库根，它不可解析
   还继续就会把某个 linked worktree 提升成根、把 `.kloop/worktrees` 建到错地方——同一个列表里
   两种失败要两种处理。

335. **工具参数里的相对路径属于会话工作区，不属于进程 cwd。** server 每个线程 cwd 不同，进入
   worktree 后进程 cwd 也不会跟着变；`enter_worktree {path}` 必须在 canonicalize 前按
   `effective_cwd()` 拼接，否则报“not a registered worktree”或进入与审批时不同的目录。

336. **同一把锁里的第二次校验是重复的，性能回归要能计数。** `finish` 在删除函数里又验了一遍
   provenance，多两个 Git 子进程；把“已校验”写成删除函数的入参契约（用命名而不是 bool 参数），
   并且用线程局部 git 计数钉住 `finish` 恰好 6 次调用，防止以后又长回去。

337. **“ignored 目录”不等于“构建产物”，判据要看到忽略规则本身。** `--ignored=matching` 把入口
   折叠成一条带尾 `/` 的记录，但目录被折叠只说明它整体被某一规则忽略：`/*` 和裸名规则都会
   产生这种记录，目录里完全可能是手写内容；仅内容命中 `*.log` 时 git 反而逐文件列出，不会
   折叠。用一次 `git check-ignore -v -z --stdin` 取每条目录的决定性 pattern，指名目录的规则
   （`target/`、`secrets/`、`tmp/`、`cmake-build-*/`）算构建产物；`/*` 和裸名规则退回保留。
   “以 `/` 结尾”还不够：白名单仓库同样会把兜底写成 `/*/`、`?*/` 或 `packages/*/`。最后一段
   没有字面字符的目录规则不指名任何目录，一律退回保留——它可能覆盖该层全部目录，也可能只覆盖
   一类（`[!.]*/` 不含点目录），理由是“不指名”，不是“全覆盖”。“通配”要按 Git 的 wildmatch
   认——`*`、`?`、方括号都是；`[:` 只在第一个 `]` 前以 `:` 收尾时才是字符类，`[[:a]` 是普通
   集合；转义字符算字面。只认 `*` 会漏掉 `?*/`，把 `[:` 一律当字符类会把 `[[:a]` 误判成未闭合
   的字面。这条线看的是
   规则写法而不是用途——`secrets` 保留、`secrets/` 丢弃——接受这个边界，不引入构建目录白名单。
   判据失败就保留全部，不能猜删。回源三家是分歧的（cc 全删、codex 拒绝、codewhale 保留），
   按本项目“别丢用户内容、也别让 target 堆满”的契约取中间线。

338. **异步路径里的阻塞 IO 要成组搬走，不是逐个 `.await` 化。** `info/exclude` 的 flock +
   读改写整体进 `spawn_blocking`，而不是在持异步锁时单独等一次 flock；identity 探测能复用
   live permission policy 的父 identity 就不要再起一个 Git 子进程，剩下的一次才值得放进阻塞池。

339. **喂给 git 的路径是 pathspec，不是字面路径。** `check-ignore --stdin` 把开头的 `:` 当
   magic：`:x/` 被改查成 `x/`，输出却回显原字符串配上 `x/` 的规则，看起来像 `:x/` 自己的判定。
   `--literal-pathspecs` 在这个命令上直接报错，统一加 `./` 前缀才保持字面；读回时也只采纳
   问过的路径，别让输出集合大于输入集合。

340. **"语义终点"不是"传输终点"，而一次性下发的夹具永远看不出这个区别。** Chat 的
   `finish_reason` 一到就停读，看起来只是省掉尾帧；但 `include_usage` 的权威 usage 在另一个
   flush 里，于是计费、`/cost` 与预测压缩悄悄退回估算，测试却全是绿的——`set_body_raw` 把整段
   body 一次交给客户端，尾帧本来就在同一个 chunk 里。把语义状态机和读循环分开之后，必须给
   夹具补"分块 flush"的能力，"终端之后还有数据"这个真实形状才可测。同样的分界适用于超时，
   但只对"没读到"成立：终端之后只剩余额数据，传输失败或未成帧的残片不该反过来否定已经完整
   的回答；已经读到的完整坏帧仍然是坏数据。

341. **"没有"和"空数组"在 wire 上不是一回事。** 压缩请求没有工具，发 `tools: []` 会被按
   schema 校验的端点 400；省略字段才是"没有"。同理，辅助计量字段的 null/缺失是"没上报/
   没命中"，只有类型不对才是坏数据——把辅助字段当必需字段，会让一整轮输出在最后一步失败。

342. **重试语义靠短语，不靠单词。** 裸 `billing` 命中免费层 429 文案里的 `/account/billing`
   链接，把一次限流转成永久失败；`billing_hard_limit`、`check your plan and billing` 才是
   欠费语境。一个词在目标语境和无关语境里都出现的匹配，等于没有匹配。

343. **`serde_json::Map` 的下标会 panic，`Value` 的下标返回 Null。** 把
   `value["usage"]` 收成 `as_object()` 之后继续写 `usage["input_tokens"]`，缺键就从"协议
   错误"变成进程 panic，接收端只看到一次可重试的流中断；同一个表达式在 `Value` 上是安全的，
   类型一变语义也变。连续下标还有第二个坑：父字段类型错误(`"details": "bad"`)会被吞成
   Null，看起来像"没命中"。先验证父字段是对象或 null，再读子字段。

344. **“每帧一次”的常数会叠加成整体平方。** SSE 每帧 `drain(..end).collect()` 再
   `String::from_utf8`、`Vec<String>` 再 join，单帧看都是小常数；一个大 chunk 里几千帧时，
   前者每帧 memmove 整个剩余缓冲，后者每帧四次分配，流越大越慢。改成读偏移 + 一次 drain、
   帧就地借用后，每帧只剩 payload 的 `String`。性能修复的回归断言结果而不是耗时，先把形状
   钉住，再靠实现保证量级。

345. **去重不能顺带改掉失败路径的观察顺序。** 把“逐块校验”改成“先记录身份、最后集中校验”
   时，输入类型、空身份、重复 id 的检查顺序与原实现逐块一致，否则多块坏数据的流会换一个
   错误先报出来；为了不再复制大块，记录里只留校验真正需要的字段。真正无法保持的是几处
   内部错误措辞，单独写进交接，别声称零变化。

346. **完整块的字段，不一定在流的开始块里就存在。** thinking 的签名在后续
   `signature_delta` 才交付；测试一律预填 `signature: ""`，会把“占位可省略”错写成
   “开始块必需字段”。缺席时先建空累积器，字段存在时仍校验类型，完成时再校验
   可回放性，合法块原样保留。
   回归要同时覆盖没有占位字段、多个 delta、已有前缀和坏类型；真实工具测试还要走
   下一次请求，确认签名回放也能被服务端接受。

347. **含凭据的配置解析错误，不能直接交给 `unwrap` 或 Debug 输出。** 解析错误可能
   携带整份输入，临时诊断程序也必须遵守正式配置入口的脱敏约束。TOML 文档使用
   `toml::from_str`；单个 `Value` 的字符串解析入口不能替代文档解析。失败只报告固定
   诊断信息，不输出错误对象中的原始输入。

348. **延迟字段要在块结束时检查可回放性。** 开始块放宽签名校验后，必须在
   `content_block_stop` 确认最终签名；不能仅凭 provenance 认定块有效。默认缺签名仍
   拒绝，只有 provider 显式声明支持无签名回放时才可保留，并同步约束发送视图和部分
   历史。回归同时覆盖签名晚到、始终不到、空块、仅含签名的块与坏类型。

349. **缓存回看按协议位置计数，命中量也要有可比的前缀。** 当前 Anthropic API 将连续
   `tool_use` 和连续 `tool_result` 各视为一个回看位置，不能仅凭并行调用数量推断缓存
   必然丢失；应另测包含更多独立块的消息尾部。真实对照先核对输入总量和稳定前缀，
   网关改写或路由波动会混入缓存计数，不能只拿一次 `cache_read_input_tokens` 的涨跌
   宣称优化比例。请求契约则独立验证断点位置、数量上限、禁用路径和不可标记的块。

350. **网关兼容属于 provider 的显式契约，不能从一次接收成功推广到所有端点。**
   同样是 Messages 形状，有的网关接受没有签名的 thinking；默认严格校验仍适用于
   官方协议，兼容项只在确认支持的 profile 开启。准入、完整回放、取消/失败后的部分
   历史必须使用同一冻结策略，否则正常轮次能保留的推理在中断时又被悄悄丢掉。实测
   HTTP 成功只说明请求被接受，不能证明服务端内部保留了推理或量化模型效果。

351. **验证要解决本次改动的具体问题，不能每次都支付全量检查的成本。** demo 配置
   的一行修改不需要重新编译整个 workspace；配置会被运行时加载，也不等于必须跑全套。
   用户已取消强制 `make check`：无代码修改核对内容和差异，代码修改优先针对性验证，
   只有明确要求或局部验证确有覆盖缺口时才扩大范围。提交如实记录做了什么，不把未运行
   的检查写成通过。

352. **先确认缓存对照的输入可比，再讨论断点收益。** 对同一字节正文、固定请求头和
   会话标识顺序重发，先核对原始响应的总输入与缓存计数。若总输入和响应形状已经
   变化，不能仅凭读取计数归因于客户端断点；应进一步检查上游路由、前缀改写和计量。
   客户端请求正确、能够读取缓存，与网关能否稳定命中是不同验收项。上游不保证同一
   账号时，按尽力命中验收；切换缓存作用域后允许重新预热，未命中不报错、不为命中
   重试。缺少 workspace 标识、首响应未提供诊断时，后续 diagnostics 为 null 也不能
   证明前缀一致。

353. **改变回放准入策略，也是在改变持久化路由契约。** 只检查 provider、端点和模型，
   会把宽松策略写入的历史原样交给严格策略，采样与压缩一起卡死。策略变化应留下可
   授权有损投影的 revision，旧格式的未知策略也要显式迁移；投影不改写原历史，才有
   切回兼容策略后恢复推理的可能。测试某道校验时，先让输入通过前面的校验，并断言
   具体拒绝原因，不能只靠同属协议错误就声称命中了目标分支。

354. **审查效果先在会犯错的样本上量，合成基准容易撞天花板。** plan 272 的合成仓库预埋
   8 个缺陷，kloop 三组 9 次全部满分，测不出任何改动的收益。能分出差别的是仓库自己的
   “提交后被审查发现缺陷、随后有修复”的历史：以修复提交为答案，审查仓库只放父版本
   快照和该提交，修复不进对象库。单次审查约找到四成且每次不同，N=1 的组间差异小于
   方差，选方案前要么多跑，要么只比较稳定出现的形态（例如漏报出在哪一步）。

355. **对 DeepSeek，文字条款管不住排除那一步。** kloop 漏掉的 13 个已知缺陷里 12 个是
   调查过再写进 Excluded，理由常是 skill 明文禁止的“计划如此”“与新文档一致”；把条款
   写得更具体（P7）后照样出现。要改这一步，得换成结构性的环节（例如单独复核排除清单），
   不能继续加文字。另：DeepSeek 的对话模板会丢掉上一条用户消息之前的推理，测推理回传
   必须把推理放在当前轮的工具调用之前，跨轮放置一定测成“未回传”。

356. **同一个词有两个视图时，检查各取一边，保守性就由宽松的那边决定。** 循环绑定只把
   字面值写进 `syntax`，`value` 保持 Unknown 以免产生授权；包装器剥离走 `syntax`，危险判定
   走 `value`，于是 `env "$w"` 里的 `shred` 在一边被剥出来、在另一边只剩未知词，结果两边
   都没拦。凡是新增“只细化一个视图”的机制，要把每个消费方都列出来，确认它们看的是同一
   视图，或者两边都看、取更严的结论。同理，把一个词拆成整条命令行的选项（`env -S`）
   不能按“普通参数”近似剥离，只能当未知执行体。识别这类选项要按 getopt 的规则走：
   簇里带操作数的字母之后整簇是值（`-uSSH_AUTH_SOCK` 不是 `-S`），而一旦遇到未知选项，
   后面每个词的角色都不可知，只看当前词就会漏掉 `env --debug -S …`。

357. **“无法定位”的分支不能比“定位成功”的分支检查得更少。** 包装器分析完整时会递归检查
   `sh -c` 正文，不完整时直接跳过，于是写法越怪（`sudo -X`、`env --debug`、`env -iu…`）越能
   绕过敏感读取硬拒绝。修这类洞先列出成功分支做了哪些检查，再让失败分支对齐它：这里是
   “可能进入 -c 模式的 shell 即未知执行体”。一律拒绝所有不完整的包装器看似更安全，却会误伤
   `sudo -l`、`env --debug ls` 这类常见写法（`xargs -r` 不在此列：`-r` 已建模，它是完整的
   包装器；原文举错，plan 281 的审查候选指出）。缩小误判（`-uS…` 不是 split-string）之前，也要确认被
   误判“拦住”的那些输入在放行之后由谁来检查。新认识一个选项时，也要把它对后续分析的
   全部影响带上，而不只是“消费几个词”：`env -a -bash` 定位对了，却让 bash 变成登录 shell。

358. **短上下文复核也要验收能否交付裁决。** plan 273 的独立复核纠正了部分历史错误排除，
   但 12 次请求有 4 次把 8,192 输出 token 全用在推理而没有答案，不能把这些失败算作正确
   排除、unresolved 或通过加预算重跑抹掉。有效输出里的零误报只覆盖实际判过的对照；
   同一候选的三次重复也不是三个独立缺陷。人工重述问题、挑选证据和独立请求同时变化，
   得到的是这套人工准备实验的效果，尚不能证明生产审查的召回或总耗时收益。

359. **提高输出预算能解除截断，也可能把失败推到时间截止。** plan 274 保持冻结输入和
   120 秒不变，将上限从 8,192 翻倍后，R3 有一次用 11,169 token 交付，但另两次分别超时
   和耗尽 16,384；应独立记录完整新组，保留旧失败，不能靠补样宣称稳定。上限提高并不
   强制多用 token，简单样本的随机波动也不能算作提速收益；超时没有 usage 时，总消耗
   仍未知，不能用其余调用的较低合计宣称更便宜。

360. **“沿用真实配置”必须核对最终请求与时间限制，不能只复制端点和 key。** 生产 Responses
   上限早已是 65,536，实验却自行设置 8,192/16,384、high 和 120 秒，再把失败外推成生产
   不可靠。先用真实二进制对本机接收端抓请求，核对解析后的模型、effort、输出预算，再
   对齐传输限制并冻结采样协议。plan 275 的 R3 三次需 171–228 秒、23.5k–30.3k 输出才
   交付；旧限制容不下这些输出。放开限制后仍要验收具体触发条件，正确候选也会配上错误
   论证；传输失败应单独保留，用量缺失就记未知，不能用完整重测删除首批失败。

361. **自动提取源码不等于证据闭合，独立复核也会把正确排除改成误报。** plan 276 从
   初审生成问题和锚点，去掉人工材料后，复核把公共依赖的 closed tracker 错当成不能
   spawn；冻结包只有调用点，缺了初审已核对的依赖实现。提示词要求缺证据 unresolved，
   仍然挡不住模型补出错误语义。正确标签、真有吞错误、后续修复方向相近都不能代替
   具体触发条件。跨候选重叠窗口应全局共享，不能重复到把自动包撑爆；材料准备失败
   可以保留原初审后恢复，但须留下失败与额外成本，不能把恢复交付写成首次全自动成功。

362. **补查能纠正依赖事实，但来源正确、引用合法、交付完整与推理成立必须分开验收。**
   plan 277 从锁定 Git 与 Cargo.lock 校验的归档补查，三次纠正 closed tracker 误报，
   所有补查整包却因跨候选引用或缺必填字段失败；明确 E/S 权限并在最后重列编号后，
   引用通过仍可能漏字段。无效整包只能用来诊断，不能拆出好条目算成功。已知正例又被
   两组以“更保守、不放行敏感路径”排除，忽略正常 HOME 路径被误拒；更多源码也可能
   强化错误理由。确认和排除都要追同一输入的前后可观察行为；修提示须另冻协议、保留
   旧失败与全部成本，不能用已见反例自证生产召回。

363. **请求中写 strict、强制函数、甚至极小兼容例通过，都不等于实际参数一定合法。**
   plan 278 的长上下文仍返回漏候选、非法 JSON、重复提交；一次完整重交反馈未解决。
   保留本地完整性/引用校验和停止预算，不挑最后一个看似合法的提交算成功。结构化
   同输入比较找到了此前错排的 HOME 误拒，却因整包不完整未交付；不能把正确草稿算
   召回收益。输出减少也不等于更省：本轮动态提交表下新组非缓存输入反而更多。先核对
   模型生成与接口转换的边界，分开记录兼容探针、主对照和失败后的修复，再谈扩大实验。

364. **流表示一致只排除本地拼接损坏；交付成功也不能证明裁决正确。** plan 279 的
   参数增量/完成/条目/终态完全一致，但其中仍有非法 JSON、缺候选和重复提交。
   同历史换成结构化文本在小样本上交付更好，仍把正常 HOME 路径由可读变成拒绝
   当作无害；模型甚至写出了行为变化，也未将正确性与安全性分开。不要再把格式修复
   当作召回优化，下一轮须单独检验错误排除推理，并保持未见材料和端到端验证的边界。

365. **预先规定停止条件，不能把较好交付或更谨慎的 unresolved 当作漏报改善。**
   plan 280 的新提示分开要求安全性与正常功能，两组核心确认仍均为 5/6；多交付的包
   没有救回缺陷。旧组在两份材料已全中，第三份只能看出失败形态不同，不应继续换样
   或叠提示来寻找正结果。冻结请求与逐行 Git 证据核对只能证明客户端输入可比；同字节
   请求仍可能有不同输入计数，网关内部切换也可能有未计消耗。记录已知成本和未知项，
   按原条件停止，保留实验入口；人工候选对照不替代端到端审查验收。

366. **判分定义要和提示里的裁决定义一致，否则同一个回答既对又错。** plan 281 的复核提示
   允许确认“修复所声称范围里漏掉的路径”，判分却只认“本次提交引入或加重”，于是 B 组对
   一个真实、现存的 `exec` 绕过的确认被记成范围外。冻结协议时把两处定义逐字对照。另：
   整包校验让一条坏引用作废全部裁决，三次请求都因此失败；在交付可靠之前，比较证据来源
   的实验测不出证据本身的差别。

367. **先用便宜的探针区分原因，再决定改什么；改动要在同一时段成对测。** plan 282 的“全程单调用”
   看似是提示或路由问题，24 次探针就排除了两种解释；预载改动的直觉（少读改动文件就少几轮）
   在成对对照里反而更慢、召回更低。同一提交的轮数能差 29 对 80，单次、跨时段的对照会把上游
   状态当成改动效果。另：同一类修复（两视图）只补一个消费方，复审会在另一个消费方再找到它，
   修的时候把所有消费方列全（见教训 356）。

368. **判定用的文本和给模型看的文本是两回事，截断只该作用于后者。** bash 的沙箱拒绝判定
   一直用截断后的内联文本，而合并顺序是先 stdout 后 stderr，长输出时拒绝行恰好被切掉。
   同理，副作用（落盘）应推迟到确定要交付这份结果时再做；先写后弃会留下无人引用的文件。

369. **超时或排空失败时要交付的是"已经读到的东西"，而它不能由那个会被中止的任务持有。** plan 255 的
   两条是同一个形状：读取任务把结果放进自己的返回值，排空超时只能 `abort`，于是已读到的字节和
   退出码一起被丢掉，一个成功的命令变成错误；命令自身超时则连"卡在哪一行测试"的线索都不给模型。
   把采集放进共享缓冲后，abort 只是停止读取，返回的是截止那一刻的完整证据。推论：凡是"读超时就
   取消"的路径，结果所有权要在取消前就转移出去。另：stdout/stderr **分别**做有损解码再拼接，
   字节上限落在多字节字符中间时退回字符边界——把两个流当作一个字节串解码，截断处的半个字符
   会吞掉下一个流的头几个字节，产生的是噪声而不是 U+FFFD。

370. **"到上限了"必须是终态，而不是"看剩余空间再决定"。** plan 255 复审发现前台与 hook 两处读取都在
   截断后按 `cap - len` 重算余量：为了不把多字节字符切成两半会退掉一两个字节，下一块数据立刻把
   这点空间填回来，缓冲区从此不再是输入的前缀（拼进了越过上限的字节，还可能在别的位置再出现
   �）。判据：截断/裁剪一旦发生，就用一个显式状态位停止接收，别让"剩余空间"再次变正。同轮还
   修了两处同类的小口子：`stdout? || stderr?` 会在前者为真时跳过后者——两个结果都要先落地再合并；
   以及测试辅助函数走的是底层执行器，契约改成"超时返回带标记的输出"后，它也必须走与生产相同的
   转换函数，否则原生平台用例在 `unwrap_err` 处才暴露。

371. **写给外层执行器的指令，kloop 自己的模型也会读到并照做。** 根 `AGENTS.md`「测试要在外层沙箱
   之外运行」本是写给开发 kloop 的外部 agent 的，kloop 的模型把它映射成 `disable_sandbox: true`，
   工具描述里的 "never preemptively" 压不过项目指令。指令文件里涉及执行环境的约束要写明对象。
   另：询问这块至少七个计划（127→245）各修一种截图里的命令形状，根是用命令文本推导"同一意图"
   的键，太窄复用率为零，太宽成安全洞。改之前先量询问到底来自哪里（plan 283 阶段 0）；同一类事
   反复弹窗只会把用户训练成见框就点同意。

372. **“判定一次”要落到类型上，否则执行层会偷偷再判一次。** plan 266 之前，权限门按沙箱自动
放行说“会被包含”，执行层再查一遍升级记忆决定跳不跳沙箱——两处各自都合理，合起来就是
plan 245 那类洞。把沙箱计划与保护要求收进 `Verdict`、让执行只读它，“门说进沙箱→执行一定
进沙箱”才成为可断言的性质；同一份解析事实必须真的随调用下传，计数测试锁住一次调用只解析
一次。两套 glob、两份 tree 选项表同理：语义相同就只留一个函数/一张表，方向差异写成参数，
否则修一处漏一处只是时间问题。

373. **离线统计先核对样本是不是你以为的那批，文本标记只认它出现的位置。** plan 283 回放第一次跑出的
"最近 40 个会话"其实是十月的夹具和评测会话：CLI 会话不写 runtime 行，读不到 cwd 的调用被静默
丢掉，没有调用的会话又被窗口过滤推了出去，表格看起来完全正常。判据：先打印样本的日期和项目分布
再看数。第二个坑：拒绝提示总是追加在结果末行，而读文档、读代码的输出里也会出现同一句话；
`contains` 把两条只读 `sed` 记成了升级询问。认标记就认它被写入的位置（前缀/末行），不认全文。

374. **删掉一种能力时，先列出哪些状态因此变得不可达，再决定测试怎么改。** plan 283 删 `disable_sandbox`
后，“需要沙箱保护的字面正文却不在沙箱里”只能经由它产生：这类正文都是 heredoc，解析为 opaque，
只有会话通配能记住它的升级，而通配从不在运行前跳过沙箱。照搬旧测试、换一条写入规则去“构造”
同一状态，结果构造不出来；门里那一支保留为防御，测试改成断言“记忆够不着它”。同一轮还发现一条
真实 seatbelt 用例在嵌套沙箱里“通过”：它读的文件是上一次运行留在固定临时目录里的。判据：
测试依赖的产物要在本次运行里先删后建，否则“失败不了”的测试说明不了任何事。

375. **拿走一条出路之前，先查它替哪些失败兜过底。** `disable_sandbox` 在时，`make test | tail -20`
被管道盖住的失败由模型自己补救（看见输出不对就带参数重跑）；删掉它之后，升级判定“退出码 0 就不看”
这条早就存在的盲区才变成死路。同理，跨轮次的后台 Program 一直靠“结果只回注到 inbox”活着，新加的
按轮通道没有覆盖它的生命周期。判据：新增按轮/按调用的通道或删掉一个兜底手段时，把后台执行和被
管道、`;`、`|| true` 掩盖的状态各走一遍。

376. **补一个盲区时，新证据的门槛要按它失去的那层保护来定。** 第一轮把“被管道盖住的 0”交给原有的关键字
分类器，等于把“退出非零”这层过滤一起拿掉了，剩下的“输出里有 sandbox 这个词”在通过的测试输出里随处
可见，误判会让刚通过的测试在沙箱外重跑。判据：原判定由几个条件合取成立时，放宽其中一个，就得收紧
剩下的。同一轮的另一条：分析器给的命令列表是“先内层后外层”，不是执行顺序；拿列表位置推断执行语义
之前先打印一次真实顺序。

377. **设计依赖某种数据之前，先确认它在需要的时刻还在。** 阶段 0 量的是 `log stream`（运行时接），
阶段 2a 想省掉每次调用的开销、改成失败后用 `log show` 回查，一测才知道沙箱拒绝事件根本不落盘，带
`--info --debug` 也查不到。只能运行时接，就把就绪信号（第一行输出）当成启动命令的前提，否则命令跑得
比订阅快会丢事件。同轮另一条：有了内核给的事实（操作 + 路径），就让它压过输出里的字样，输出只补它
看不到的那两样，而不是两者择优。

378. **回放里“最宽的作用域”要按能力的维度定义，否则测出来的是审批者的偏好。** 联网询问的“本项目”
只按程序记，“本会话”覆盖所有命令；把“本项目”一律当最宽，网络诊断会话测出 9 次，换成更贴近想少被
打扰的用户的选择后是 1 次。同一份语料、同一套代码，差别全在模拟的人怎么答。判据：作用域在两个维度上
各宽一边（时间 vs. 命令范围）时，回放要写明选了哪一边以及为什么，并在报告里分开给数。

379. **“被拒过”不等于“失败了”，“允许”取并集时保护也要跟着并。** 日志里的拒绝事件证明沙箱拦过某个操作，
不证明命令因此失败——测试本来就可能在验证“这里写不进去”。退出码被盖住时，失败的证据只能来自输出本身。
另一条：seatbelt 的写入允许按根取并集，一个根的 `require-not` 只约束它自己；新增任何包含旧根的根，都要把
旧根的保护一起带上。改动影响询问次数时，逐条说明是增加、减少还是不变，并给出用回放核对的数。

380. **“完整读过”这种资格证，要按审核它的人真正需要的事实定义，而不是按展示形状定义。** `write_file` 需要的是“这些字节还是你读过的那份”，这个事实由全文指纹给出；用“每一行都完整展示过”当资格，遇到一行就超过 30k 显示预算的 minified 文件时，那个状态永远不可达——不是模型不够努力，是规则自相矛盾。修的时候不是降低门槛（stale 检查照旧比对全文），而是让覆盖的计量单位和门槛的目的对齐：前缀也算这一行读过，提示里说清没展示的尾部。另一条：参考项目没有这个洞，先分清是它们解决了还是门槛本来就更松（claude-code 接受任意一次读、codex 没有读前置），别把“别人没有”当成“别人已经想过”。

381. **一个“守护进程”只在它以为的那些时刻被打断时才是守护进程。** 取消靠 `set_interrupt_handler`，而那个回调只在 JS 真的在跑时被调用；程序停在 `await new Promise(() => {})` 上时没有任何东西会来叫它，于是 `stop_program` 只把状态改成 CancelRequested，registry 一直把它算作在跑，直到整个会话关闭。凡是“靠被守护者主动检查”的取消，都要问一句“它不运行时谁来叫醒它”，答案是 `select!` 等取消令牌，而不是把取消塞进回调里。同一族的另一处：burst 计时用“两个 tick 间隔 < 50ms 就算没让出”，而 tick 只在执行时产生、tool 等待期完全不出现，于是“很多次很快的宿主调用”看起来和“一次很长的同步计算”一模一样，5 秒后被当成死循环杀掉——**宿主调用返回本身就是让出的证据**，别用间接的时间特征去猜。两个洞都是先写测试、在旧实现上看到红（超时/`exceeded CPU time limit`）才动的手；不先红，改完也分不清是修好了还是测试太松。还有一条小纪律：`Option<T>` 是 `#[must_use]`，把无返回值的“记一条日志”改成“返回可选警告”时，所有旧调用点都会变成编译错误——这恰好是好事，它逼你逐个决定警告该发到哪。

382. **把“原子替换整个文件”改成“就地追加”，等于把文件从“我们自己的一份数据”变成“一个共享 inode 的写入端”，安全属性要重新证一遍。** 原子替换只动目录项，所以符号链接、硬链接、FIFO、目录、被外部截断都无所谓；就地追加会跟随硬链接写别人的文件（`O_NOFOLLOW` 挡不住硬链接，要看 `nlink`）、会在无读端的 FIFO 上永久阻塞（`O_WRONLY` 的 open 本身阻塞，类型检查来不及跑，所以要 `O_NONBLOCK`）、会把新记录拼到上次被杀留下的半行后面（恢复时必须按最后一个换行**物理**截断，只跳过不截断等于把下一条也赔进去）、还会因为整文件 `from_utf8` 解码而让坏尾截在多字节字符中间时丢掉全部好记录（逐行解码）。附带两条：`sync_data` 只覆盖字节，首次创建还要同步目录；换解析库或语法后，旧的正则/文本判定要重新对一次真实节点（动态 `import()` 的 callee 是 `import` 节点，不是 `identifier`，`starts_with("import(")` 只是碰巧对）。判据：换一种写入方式时，把“这个文件可能是什么”重新列一遍——类型、链接数、打开语义、可用长度、断电点。两条补充：做不到的平台别写一个恒真的桩（`link_count` 恒返回 1 等于放行），仓库里通常已经有按句柄查的实现（`tools::fs` 的 `has_multiple_hard_links` 三平台齐全），跨模块复用它比临时写一个 nightly-only 的 API 更省；以及“修不了就报告”——截尾失败被 `let _ =` 吞掉，比失败本身更糟，它会让下一条记录拼进坏行还算作已落盘。

383. **“stdout 只放最终答案”是契约时，启动路径也算在契约里；同一个 stdin 有两个读者时，加锁不如共用一个队列。** `--headless` 之前只在 turn 里守 stdout，`open_history` 的 `[forked …]`/`[resumed …]` 仍是 `println!`，`--json` 的第一行就可能不是 JSON——把输出契约当成“输出层”的性质会漏掉所有在输出层之前发生的打印，排查时按“进程从启动到退出的每一条 stdout 写入”过一遍。plain 的 stdin 竞争则是另一种形状：REPL 的 `select!` 先发一个读请求再丢弃 future，读线程已经阻塞在 `read_line`，审批再起一个读者就抢同一行；修法是让两者共用一个容量为 1 的队列（线程持续读、谁在提问谁取），而不是给两个读者加锁或取消。顺带两条：信任门的修复要按“用户回答之前有哪些副作用”排序，MCP 从连接改成先 plan、信任后再 connect，测试必须用真的会留下痕迹的假 server（写标记文件），只断言顺序不够；配置里的数字（`memory_mb`）和 `[env]` 都是外部输入，换算用 checked、拒绝前先想清楚哪个字段可能带凭据（回显名字、不回显值）。

384. **把一个同步单读者循环改成异步读循环，先列“谁依赖到达顺序”。** JSON-RPC 用 id 配对，把 `thread/list`/`thread/read`/`config/read`/`skills/list` 放到阻塞池后，响应本来就会乱序；测试若按“下一行一定是 list 的响应”写，会把正确实现判红。回归要按 id 找消息，顺序断言只留给真正有顺序语义的通道（`turn/started` → item → `turn/completed`）。同一轮的三条：`item/delta` 的 `format!("{current}{text}")` 是在投影锁里的平方复制，直接 `push_str`，输出通道改成预序列化字节后 ring 的留存大小才和实际写出一致；把“失败后重查队列”当成普遍正确的补唤醒，会在 `pre_turn` hook 拒绝、队列没被消费时变成“拒绝→唤醒→再拒绝”的死循环——只有本轮期间新到的动静才算，switch/纯 slash 命令这种从不 drain 的出口才总是补；列表摘要不能为了拿 message count/route 就顺手删掉重放的有效性校验，也不能让 CLI 首屏为它扫全文件——拆成轻量 `session_digest`（第一个用户行就停）和 server 专用的 `session_summary`（整文件但共用 `validate_session_lines`，不建历史、不 repair），并且“有 runtime 行”不是会话有效性的判据（旧夹具会话只有 route 行）。

385. **“超时”要包住整段等待，包括拿锁；而“重试”要先问这次失败能不能确定服务端没执行。** stdio 那条链是三个错误叠出来的：写子进程 stdin 不受任何 deadline 约束、写期间握着同一把 `tokio::sync::Mutex`、读循环要回答服务端请求还得拿同一把锁去写。子进程不读 stdin 时管道（约 64KB）写满，请求永久卡在写里，读循环也停在拿锁上不再读 stdout——服务端等着 stdout 被读、我们等着 stdin 被写，互锁。修法不是给写加个超时了事，而是让“排队拿锁 + 写 + flush + 等响应”共用一个 `timeout_at(deadline)`，并让读循环的拒绝写走 `try_lock`（宁可不回 -32601 也不阻塞读）。同族检查：凡是“持锁做可能阻塞的 IO，而另一条必须前进的路径也要这把锁”，都要先问锁的持有时间上界是什么。重试的判据则不是状态码的“5xx 都可重试”，而是**这次失败能否证明操作没执行**：连接都没建立、429/503 可以；502/504 和读响应时连接被重置不行——`tools/call` 这类有副作用的调用最多执行三次的 bug，就藏在这个区分里。同一条计划里另外两条同类错误：8 MiB 上限按整条 SSE 流累计，把 keep-alive 注释也算了进去，长任务的预算被心跳吃掉（上限应按它要保护的对象计量：data 字节 + 未完成帧，而不是“从连接建立以来的所有字节”）；`needs_relogin` 一次临时 5xx 就永久置真、成功路径从不复位，于是一个瞬时故障让之后所有普通错误都被判成认证失败（粘滞状态要有明确的置位条件与复位路径，不能“一次失败终身有效”）。
386. **把一个内部模块搬进共用 crate，等于把它原来“只有一个调用方”的隐含前提变成公开契约——先把调用方的用法差异列出来。** `process_tree` 在 core 里只有 shell 用，所以 Windows 实现可以写死 `stdin` 必须为 null；MCP stdio 一搬进去就需要可写的 stdin 管道，而 Windows 那条路径是 `CreateProcessW` 手写的，得自己补 `CreatePipe`（读端可继承、父端清继承位，并把它带进 handle list）。第二处差异更隐蔽：`CreateProcessW` 拿到显式 `lpApplicationName` 后既不查 `PATH` 也不补 `.exe`，而原来 `tokio::process::Command` 会——共用后 `command = ["npx", …]` 在 Windows 上会从“可能能跑”变成“一定跑不起来”，所以搬的时候顺手补了 `resolve_program`（cwd → PATH → `.exe`）并把差异写在函数注释里。判据：搬迁前逐项对比新旧两边的**输入形状**（stdio 三种、env、cwd、可执行文件解析）和**生命周期语义**（谁负责杀、杀多深），差异要么在共用实现里补齐，要么在调用方显式转换。另外两条：跨 crate 的测试辅助访问器不要用 `#[cfg(all(test, windows))]`，依赖方编译自己的测试时看不到这个方法，用 `#[cfg(windows)]`；整仓 `make check-windows` 当时被 core 测试目标里既有的、只在 unix/macOS 测试里使用的 helper（dead code）挡住——先确认那是旧账，再作为独立的小修一起处理（给 helper 补 `cfg`），别把它静音成 `allow(dead_code)`，也别误当成本次改动的问题。

387. **“写超时就当没写”是错的，管道不是消息边界；搬共用启动器时，std 的“隐藏语义”要逐条对齐。** tokio 的 `write_all` 是一串 `poll_write`，`timeout` 取消它时已经写出去的字节留在管道里；读循环的拒绝写如果超时后返回 `Ok(())`，下一条 JSON-RPC 消息就会接在半帧后面，协议从此失步且没有任何一方报错。判据：**取消一个写入 future 之后，那条流只能用“关闭”来兜底，不能继续用**；同一条纪律也适用于请求路径（超时后本来就会 `close_local`）。Windows 那边的教训是另一类：`ProcessSpec` 直接调用 `CreateProcessW`，而 `std::process::Command` 在 Windows 上不是它的薄包装——`.bat`/`.cmd` 会被隐式转成 `cmd.exe /c`，cmd 有第二遍解析（`%VAR%` 展开、`^` 转义、引号加倍），std 为此在 `make_bat_command_line` 里专门转义；`PATH` 里只找 `.exe`、相对路径按 cwd 补全、显式 `lpApplicationName` 不查 PATH，也都是 std 在替调用方做的事。共用/自建启动器时，把这些“Command 帮你做了但你没意识到”的行为列一遍：批处理解释器、参数转义、PATH 来源（配置 env 覆盖继承值时要跟着换）、相对路径基准、扩展名补全。跨平台可测的做法是把规则写成纯函数（u16 命令行、路径解析），Windows 胶水只负责取 `SystemRoot`、`encode_wide` 和传参数，这样 CI 之外的本机也能跑回归。还有三个容易漏的输入边界：verbatim 路径（`\\?\`）cmd 不认识，std 会在交给它之前转换，自己拼命令行时要照做；但删前缀不是字符串操作——Win32 会去掉路径组件末尾的点和空格，`\\?\C:\tools.\server.cmd` 删前缀后指向的是另一份文件，所以要先让 `GetFullPathNameW` 规范化候选并逐字节比较，不一致就保留原路径让 cmd 明确失败（判定逻辑接可注入的规范化函数，本机就能测）；OsString 可以含 NUL，而命令行是 NUL 结尾的字符串，脚本路径里的 NUL 会截断整条命令——凡是拼 UTF-16 命令行的地方，NUL 必须像引号/`%` 一样进拒绝名单。


388. **“校验过的地址”只有放进实际连接用的解析器里才算数；有个代理时，本地解析的甚至不是目标。** 在请求前另做一次 `lookup_host`，无论把结果保存得多好，连接阶段都会重新解析，rebinding 窗口就还在；reqwest 的 `dns_resolver` 收到的只是主机名、返回的 `SocketAddr` 端口填 0 由客户端替换成 scheme 默认端口，所以在那里按 `ip_is_public` 过滤才是连接真正用的答案，把解析源抽成可注入的 trait 就能不碰真实 DNS 地测私网/回环/链路本地。但这层单独不够：配了 HTTP 代理时 reqwest 只解析代理主机，目标名根本不会进这个解析器，私网目标会直接放行——每跳的目标名预检要保留，而且必须 fail-closed：本机解析不了的名称一旦交给代理，代理可能把它解进内网，连接期过滤器只看得到代理地址。反向的坑同样真实——解析器也作用在代理主机上，`HTTPS_PROXY=http://localhost:7890` 或解析到私网的企业代理会被当成 SSRF 拒掉，让两个 web 工具一起失灵；代理端点要从 reqwest 读的那几个变量（大小写、无 scheme 的 `host:port`、CGI 下忽略）取出来豁免，目标名照旧过滤；但按名字豁免同样是全局的——`NO_PROXY` 命中时代理会走直连，同一名字就成了未过滤的目标，所以代理端点本身要拒绝作为抓取目标，豁免才只剩代理那一腿。同一条计划里的另一半是“解码成功”不等于“拿到了原文”：`from_utf8_lossy` 对 GBK/Shift_JIS 页面产出满屏 U+FFFD 却仍像成功抓取，声明编码是数据不是事实，HTML 还要看 1024 字节预扫描窗口内的 `<meta charset>`/`http-equiv`（两种拼写，且要先跳过 HTML 注释，否则注释里的声明会盖掉真实声明、静默解出无告警的乱码；只有正文里的 `<!--` 才算注释，属性值里的 `<!--` 是数据，按注释处理会连同其后的声明和正文一起吞掉，HTML→text 的注释剥离也有同一个坑。这类“找下一个标记”的扫描还要看清代价：在非标签起点也调用标签尾定位，会让正文里大量孤立 `<` 变成每个都重扫一遍尾部；20 MiB 正文的同步转换没有可中断的 HTTP 超时兜底，复杂度必须事先算清），BOM 优先于声明，未知标签或字节不符必须退回有损解码并在结果里写明。反面同理：不能解码的 `application/octet-stream` 要在读 body 前拒绝，夹具只发响应头、不承诺正文，靠“客户端是否等正文”就能证明早拒真的生效。

389. **“只留最后一个”的配置 API 是按调用次数算的,不是按名字算的;同一个值有几个来源时,测试要喂真的那种。**
`ignore` 的 `filter_entry` 是 `self.filter = Some(..)`,循环四次设置四个名字,结果只剩最后一个——
代码读起来像“跳过这四个目录”,实际只跳过 `.jj`。这类“看起来可累加”的 builder(setter 覆盖语
义)在 review 里很难靠命名发现,判据是**读一次实现**:`filter_entry` 到底存一个还是存一组?
错误测试兜不住它,因为 fixture 里的 `.git` 是空目录——空目录跳不跳过结果一样,测试只证明了“没有
输出”,没有证明“没有走进去”。凡是“不要碰 X”的断言,fixture 里 X 必须有可发现的真内容,否则它
测的是“没东西”而不是“排除了东西”。

另一族教训在宽度与光标上:一个字符的显示宽度只有**作为字素簇整体**才有意义(ZWJ 家庭 emoji 是
2 列,逐 char 相加是 8;`❤️` 是 2,逐 char 是 1+0),而 `unicode-width` 对控制字符在
`UnicodeWidthStr`(1 列)和 `UnicodeWidthChar`(None)上还不一致,ratatui 又会把含控制字符的
字素整个丢掉。所以三条必须同时成立才不出错:测量单位是簇、布局与渲染用同一个测量、入口把渲染
会丢掉的字符换成渲染得出来的等价物(Tab→空格)。只在其中一处修,症状会从“表格错位”变成“光标
偏一列”,看起来像另一个 bug。截断/换行按簇切的实现方式:把 `Vec<(char, Style)>` 拼成字符串,
用簇的字节范围二分回 char 下标,样式仍然按 char 走。

还有两条小的:凡是把行数交给 `as u16` 的地方,都要问一句“它的上限是谁给的”——这里
`insert_before` 的签名是 `u16`,而调用方拿的是 `usize`,超过就到不了终端,既不报错也不回滚;
进程全局的 panic hook 可以包装,但“装回去”要留一个恢复路径(共享 slot 惰性转发,而不是把原
hook move 进闭包),否则一次 panic 就把原来那个吃掉了,`run` 返回后钩子还挂在进程上。

390. **一道硬拒兼了几份差事时，放宽前先列出它替谁兜底。** 未决读取的硬拒本意是“挡住可能读到
凭据的命令”，实际上还替执行体未知（`$CMD`、未定位包装器、xargs 替换）和 deny 规则匹配
（部分命令只认首个未知词之前的前缀）兜底；直接改 `blocked()` 后 16 个旧测试失败，其中
plan239 的 `git $ACTION push` 揭示 bypass 下能绕过用户 deny。做法：先跑一遍现有回归，把
失败按“钉住旧行为”与“替别的防线兜底”分开，后者在原层补上（`reliable` 区分执行体未知、
deny/ask 对未知词改为可能命中），而不是在放宽处再加例外。补防线时也要守住“不影响工作”：
可能命中只给原本被硬拒的调用，原本放行的调用（`rm "$f"` 配 `bash(rm -rf *)`）不新增拒绝。
另一半教训在报错文案：把“无法确定”说成“敏感路径”并附“不要重试或绕过”，模型会照字面
停手，连把变量改写成字面值这种正当做法都不试。拒绝消息要说清拒的是哪一类。

391. **进程全局状态的恢复也是“只在能恢复的时候恢复”:panic hook 不能在栈展开中更换。**
`std::panic::set_hook` 在正在 panic 的线程上调用会立刻 panic(`cannot modify the panic hook
from a panicking thread`),而析构函数里的 panic 在 cleanup 期间直接 abort——于是“Drop 里装回
hook”这种看似最稳妥的写法,恰好把一次可恢复的 panic 升级成进程死掉,顺带取消掉后面还在
排队的终端恢复。凡是“在 Drop 里调用会修改进程全局状态的 API”的守卫,先问一句这个 API 在
展开期间合法吗;不合法就把恢复限定在正常路径,并把“展开时跳过”写进代码注释和测试(这类
测试的回归信号就是 abort,不能只断言返回值)。另一半教训来自“缓存的前提没有写进接口”:
`PinnedBackend` 用“每帧结尾都会设置光标”作为免 CPR 的缓存前提,主 TUI 满足它,选择器只画
`Paragraph` 不满足,缓存就停在构造探针的行上,而 ratatui 自己的 `last_known_cursor_pos`
又被 flush 改成帧内最后改动的格;两个“最后一次位置”不一致时,resize 算出的视口顶行可以
是 0,随后 `clear_viewport` 把上方 shell 输出一起清掉。复用带前提的缓存/捷径时,要么在
接口上强制该前提(每帧显式喂一次),要么在调用点补上它——只靠注释提醒,下一个调用者一定
会漏。补这条回归时又踩了一层:假 backend 的 `draw` 如果不消费传进来的惰性迭代器,ratatui
在 `flush` 的 `inspect` 里做的“记录最后改动格”就根本不执行,两个缓存永远一致,测试恒绿;
写替身时要把测试依赖的副作用所在的那条链跑完(这里就是 drain 迭代器),否则测的是替身自己
的空转。

392. **几个独立事实不能按优先级压进一个枚举返回，尤其是后来又给其中一个加了消费者时。**
`ReadVerdict` 原本只给“拒不拒、要不要沙箱保护”一个消费者用，`RequiresProtection` 盖过
`Unresolved` 无妨；plan 284 让 deny/ask 也读“有没有未决读取”，同一个返回值就丢了信息：
两者同时成立时只剩前者，规则的保守匹配被一段无关的 heredoc 关掉。判据：给一个判定新增
消费者时，检查它要的事实会不会被别的状态按优先级覆盖；会的话把返回值拆成独立字段
（硬拒仍可做成单独变体，放行时的各标记互不覆盖），回归覆盖“两个状态同时成立”的组合，
不只测各自单独成立。

393. **一个模式的承诺要按“它实际还剩什么作用”核对，而不是按“它没关掉什么”。** bypass 写的
是“不改变沙箱配置，被拒后免审批重跑”，看上去只是少问一句；实际上能免审批放开的（写、网络）
都放开了，沙箱在 bypass 下只剩挡凭据读取，而这恰恰是 ssh、Keychain 这类“程序用本机身份”
的必经之路，加上拒绝分类认不出的系统服务连接、零退出码不看沙箱日志，用户感受到的就是
“选了 bypass 还在被拦、而且说不清为什么”。判据：给模式写语义时，列出它在每条执行路径上
实际剩下的约束，问用户要不要的是这些约束；静态硬限制（deny、明确的凭据拼写）和“需要沙箱
本身作保护”的调用单独保留，别让它们跟着运行时容器一起去留。另外，模型的自查结论要回到
代码核对：报告里“DNS 被沙箱禁”的一半是探测脚本吞了异常、以 0 退出造成的。

394. **把“两条路径各算一遍”合成一处时，要逐条搬走旧路径的副作用，尤其是帧的交接。** plan 263
把 draw 与 commit 合并到一个 `FramePlan`，重画函数改成了“计划 + 画”，却漏掉原来那句
`commit_frame`：帧留在 `FrameWriter` 里，要等下一个事件顺手 flush，平时看不出来——PTY 测试
报的是“第一次 Ctrl+C 没有出现退出提示”，因为按键那帧恰好触发了 overflow 提交，重画被扣住。
判据：合并绘制段落时，对照旧实现的**非绘制副作用**（release/flush、清屏、光标、尺寸栅栏、
drain 顺序）逐项确认还在；单测用内存 backend（直接 flush）测不出来，这类改动要跑真实 PTY
路径。另一个好用的定位法：临时在循环里记一行“事件 → 绘制 → 提交”的 trace，先分清是
状态没更新、还是字节没出去。

395. **跨帧缓存按“内容相等”当键，比给每个修改点挂修订号更省心也更难错。** App 里改 `cells`
的路径有三十来处（delta、ToolEnd、plan 盖章、drain、truncate…），每处加一次 `rev += 1` 迟早
漏一处，漏了就是画错而不是画慢；而 `Cell` 本身已经 `Clone + Eq`，缓存条目存一份 cell 并按
`(内容, width, live)` 命中，任何遗漏都会被内容比较兜住，代价只是每帧一次 memcmp（封口 cell
不在流式热路径上）。判据：要 memo 的值完全由某个 `Eq` 值决定时，优先按那个值做键，把
“修订号”留给真的很大、比较很贵又确实有单一写入口的对象。顺带：这类缓存只该吃掉“不可能
变”的部分，正在流式的那一格必须每帧重算，否则时钟、光标和未闭合的 markdown 都会僵住。

396. **把一个同步副作用放进后台，等于同时放弃了它隐含的顺序保证；要给它一个归属和一个门。** plan
263 把 Ctrl+V/拖图读取挪到 blocking pool 后，读回来的图片按“当前光标”插入：草稿在等待期间被
Enter 提交，图片就落到下一条消息；读取失败退回的文本同理。修法不是再同步回去，而是让任务带上
它服务的对象（draft 代际 + 粘贴时的字节位），落地时对象还在就插回原位、不在了就丢弃并说明；
再给“会消费这个副作用”的键加一道门（Enter 等粘贴落地后回放），顺序就恢复了。判据：**任何
“先记下用户意图、稍后按当时状态执行”的异步化，都要回答“当时的状态没了怎么办”**——用代际号/
快照判断对象是否还是同一个，别用“现在看起来还合理”来猜。顺带两条：计数类门要有 panic/取消
兜底（`spawn_blocking` 的 `JoinError` 也要回一条消息），否则一个 panic 会把 Enter 永久卡住；
作废一个在途查询时，如果用户的操作没改动查询条件（Esc 关菜单不改 token），单靠“条件是否还成立”
判断不住，得用事件代际。

397. **按“槽位”存缓存，别让每帧的查找把线性绘制变成平方。** `ShownCache` 最初每条目存 index、
每个 cell 从头线性查一遍，未命中再 `retain` 扫一遍——单帧小尾巴看不出来，恢复长历史的首帧要在
提交 scrollback 前处理全部 cell，N=数千时就是 O(N²) 的额外工作，而这仍在事件循环上。改成
`Vec<Option<CachedCell>>` 与 `App::cells` 下标对齐、每帧重建（越界槽丢弃、内容不符重画），
查找变 O(1)；下标会因提交而移动，但缓存本来就按内容校验，移动只造成一次重画。判据：**任何
“按某个实体命中”的缓存，先问查找是不是 O(1)**；键里带 index 不等于能按 index 查。

398. **“稍后重放这个按键”等于把用户当时的意思交给了当时还不存在的界面。** 为等一张图片落地而
暂存的 Enter，落地时又走完整的按键路由，期间弹出的审批框就成了它的接收者——用户按的是“发送”，
面板收到的却是 Yes。按键不是意图，路由会随界面变化；要暂存的是**意图**（提交这份草稿）和它的
前提（代际未变、没有面板占键盘），落地时直接调用对应动作，前提不成立就丢弃、把草稿留给用户。
判据：任何延迟处理用户输入的地方，问“如果此刻界面已经换成另一个模态，这个输入会被谁吃掉”。
同一条计划里另两处也是同源：粘贴的“旧字节位”在编辑后不再指同一个位置，改成**预占**（先把
`[Image #N]` 插进草稿，让既有的 atom 编辑规则负责移动、排序和失效）比维护一个跟随编辑的偏移量
更不容易漏；而“读取失败退回文本”必须落在预占的位置上，不是当时的鼠标/光标处。

399. **删掉一段文本和移动光标是同一件事的两半，尤其是删除由异步结果触发时。** 预占的
`[Image #N]` 被 `abandon_image` 去掉后，光标还停在原来的字节位：文本短了 11 字节，光标就越界，
下一帧的布局在字素边界断言上 panic。任何“删除/替换一段由代码而不是用户按键发起”的编辑，都要
把光标(以及同类的位置：选择区、锚点、插入点)映射过被删区间；只读测试很难发现，补一条“删完立刻
建一次布局”的断言最便宜。回退映射也**不等于**合法：被删的是标签时，两侧原本隔着标签的字符会
合成一个字素（🇨[Image #1]🇳 删掉标签就是一个旗子），偏移还在长度内却落在字素内部——映射完还
要按新文本 snap 到边界。光标映射还要保留**相对位置**，不是只判断“在区间前还是后”：光标在区间
之后又隔着用户后输入的一段文本时，新位置是“替换末尾 + 那段距离”，直接放在替换末尾会把用户刚
敲的字甩到光标前面。顺带：让删除函数自己返回原位，比调用方各自记偏移更不容易漏。

400. **异步结果的归属对象可能只是被“收起来”，不是被删掉。** 历史召回把当前草稿挪进
`Composer::draft`，可见 `document` 换成旧输入；粘贴读取只查可见文档，就找不到自己的预占标签，
结果被静默丢弃，召回回来后留下一个永远填不上的 `[Image #N]`。判据：异步任务绑定的对象要按
“它可能同时存在于几个容器”来查（这里是可见文档 + 暂存草稿），而“换了容器/换了可见对象”必须
是代际变化——否则按住的提交会把用户刚召回的旧输入发出去。另一个反过来的坑：填充这个动作如果
没改文本和光标，就不该动那些依赖文本/光标的状态（补全菜单、搜索代际），否则会把用户新开的面板
关掉，还顺带让“界面占着键盘就不提交”的检查失效。同一条的收尾：查到所属对象后在**对象所在的
容器里**完成整段替换，别把它拆成“从这里删”和“往那里插”两步——跨容器时后者必然写错地方；
就算在同一个容器里，删和插之间也有一个中间态，“删掉的分隔物让两侧连成一体”时旧位置就失效了
（字素合并、词法/语法重解析都是这个形状）。替换一个区间就应当是一次替换。但“一次替换”不能
只等于“一次原始 splice”：正常编辑路径上挂在 splice 之后的那套修复（这里是把粘到标签上的组合符
隔开）同样是编辑语义的一部分，绕过包装函数自己调底层函数时要把它们一起带走，或者干脆把两者
抽成同一条通道。

401. **共享的派生输入应当属于“它描述的那个请求”的作用域，在边界构建一次，而不是让每个消费者各自
重算。** plan 264 里同一轮有四处需要 injected first message（预测估算、溢出上限估算、实际请求、
每轮 Usage），深度 0 还要走技能目录与 deferred 名单。把 `injected_context` 缓存进 `Turn` 时有个
容易漏的点：`estimate_request` 的 overhead 闭包只在没有 usage anchor 时才调用，所以“缓存了字段”
不等于“每轮一定构建一次”——构建必须无条件放在回合边界，否则采样路径仍会自己再算。判据：当几个
值描述的其实是同一份请求/同一帧/同一次解析时，共享输入按该作用域（回合、帧）缓存，别按消费者的
调用条件缓存。

402. **并行测试里的计数钩子要按线程隔离，否则断言的是整个测试二进制。** 给 `injected_context`
加全局 `AtomicUsize` 后，单轮测试看到 9 次而不是 1 次：同一进程里别的测试在并行跑回合。改用
`thread_local! + Cell`，`#[tokio::test]` 默认的 current-thread runtime 会整轮跑在测试线程上。
判据：计数断言只有在计数器的生命周期与被测单元重合时才有意义——共享全局计数器会随测试并行度
漂移，看似“优化失效”，实际是测错了范围。

403. **“把阻塞调用挪走”要先确认挡的是谁，再决定把它挪到哪。** plan 265 的 serve 条目写着“async
方法里同步执行工厂”，实际方法早已是同步方法、由单线程读循环顺序调用：只在工厂外包一层
`spawn_blocking` 再原地 await，runtime worker 是放开了，读循环仍然停在原地读不到下一行，
`turn/interrupt` 照样迟到。真正的修法是把“完成”送回循环（阻塞池 → channel → `select!`），
并且让读循环的读取在 `select!` 里保持取消安全——半帧必须存在 reader 上，不能放在会被丢弃的
future 局部变量里。判据：阻塞开销落在哪个执行体上，就要看那个执行体是不是唯一负责接新请求的
循环；是的话，“挪到别的线程”不解决问题，“把结果异步送回循环”才解决。同理，退出锁之前先想
清楚锁保护的是哪一段：后台 bash 的目录创建本来就在锁外，真正该缩短的是 spawn 本身。

404. **把工作挪到另一个执行体以后，原来靠“同一个栈帧”成立的不变量要逐条重新安放。** plan 265
把线程配置构建挪进 blocking 池，提交后复审的四条都是同一形状：完成的 handle 进入队列后，退出
路径没有关闭队列，队列里的 worker 输出 sender 让 writer 永远等下去；fork 的清理守卫由提交方
提前 `disarm`，构建失败时文件再没有删除者；关闭检查放在 spawn 之后，命令先跑再被 kill；大小
预算只检查 open 前的 metadata，读取本身仍无上限。判据：跨执行体移交时列一遍“谁拥有什么、
什么时候释放、失败时谁清理、预算在哪一步生效”，并让清理守卫跟工作一起走、只在新所有者接手
后 disarm；快速预检负责“根本不要开始”，加锁复查只负责中途竞态；流式读取的预算要按实际读到的
字节数计，metadata 只是提示。
405. **一致性测试若只比较两份手写表，它证明不了解析器接受什么。** plan 267 第一版把
schema 键与测试里的一张表比对，删掉 `RunAgentInput.model` 后测试仍然绿——那张表不是
解析器。修法是两层：手写解析器与测试共用 `contract::strict` 的同一份键表；serde 工具则由
测试逐键用 `null` 调用真实反序列化（`deny_unknown_fields` 会把删掉的字段报成 unknown），
再用一个未知字段确认拒绝。判据：凡“契约测试”，必须至少有一半走到真正消费输入的代码；
比较两份由人维护的声明只能测出人忘了同步哪一份，测不出解析器还认不认这个字段。

406. **“统一语义”会改模型看到的错误文本，parity 断言就是第一批消费者。** plan 267 把三种
未知字段措辞并成一种、把显式 `null` 统一当省略后，plan 58/56/53 的 parity 测试按旧文本失败；
这不是回归，而是行为变更必须显式记账的地方。判据：改公共输入校验的措辞或 null 语义时，先
`grep` 这些文本在测试和语料里的钉点，逐条决定“新语义下应该是什么”，再把差异写进完成记录；
不要为了让旧断言通过而在工具里保留两套措辞。另一个实现细节：把取消检查放在 journal hit
之前——重放缓存不是“停止后仍可启动子 agent”的例外。

407. **JSON Schema 的联合类型转 TypeScript 时，收窄比 `unknown` 更糟。** plan 267 的
`ts_type` 为处理 `["string","null"]` 只取第一个非 `null` 类型，于是外部 MCP 的
`["string","number"]` 被宣布成 `string`，必填 nullable 字段也丢掉 `null`——模型会照着
错误的 Program API 写代码。正确做法是保留完整联合（含 `null`），只对无法准确映射的类型
关键字整体退化成 `unknown`；`?` 只表达“可省略”，不表达“可为 null”，两者不能互相吞掉。

408. **兼容封套的“契约测试”必须调用运行时展开用的那个解析入口。** plan 267 复审第三轮：
`call_tool` 的探测函数在测试里调 `contract::strict`，运行时却走 `unwrap_call_tool` 的
手工分支；测试声称未知字段会被拒绝，运行时其实把它丢掉后照常执行内层工具。判据：封套、
wrapper、synonym 这类“先变形再分发”的入口，校验和变形必须是同一个函数；测试调用另一个
近似函数，只会测到一个运行时不存在的契约。修法是让 `parse_call_tool` 同时供
`unwrap_call_tool`、dispatch 错误路径和测试使用。

409. **两段“只差一个 flag”的代码，差的往往不是那个 flag。** plan 268 的 Windows 创建两条路径看起来
只差 `DEBUG_PROCESS`，真正的差异在失败清理：一条在 Assign 前杀进程、Assign 后杀 Job 并等句柄，
另一条只杀进程、不等待。抽公共函数时按**状态**分（Job 是否已经持有这个进程），不要按“调用者是谁”
分，否则会把两套清理都搬进共享函数、等于没合并。另两条：`CREATE_SUSPENDED` 下“最晚关掉父进程手里
的子端句柄”这条顺序必须原样保留（否则管道永远读不到 EOF）；这种改动本机只能交叉编译，审查时要
逐行对旧代码，别把“编译过”当成“运行过”。

410. **计数正确，措辞也可以错；改措辞前先问这个数在回答谁的问题。** plan 268 的 `Finishing` 在
`running_count` 里是刻意的（送达前不能读到零），但同一个数被拿去写“still running”，模型会以为
还有活要等。修法不是把数改成 0，而是让报告分开「还在跑」与「已跑完、结果在投递」两个数，
并把阻塞等待超时的行写成“命令已结束、结果仍在投递”。判据：共享一个计数之前，先分开它服务的
两个问题（投递屏障 vs 状态描述），各自措辞。

411. **turn 的生命周期属于会话状态，事件形状属于前端。** plan 269 把四个前端的 staging、
命令/skill 展开、`/clear`、rewind、wake 欠账和收尾收进一个持有 `Config`/`History` 的
`SessionDriver`，前端只剩 `Input` 映射与 `Report` 投影；`run_turn` 因此改为 crate-private，
“先 record 再跑”的路从类型上消失。判据：同一条规则被两个以上前端各写一遍，就该问它是会话
状态还是渲染；但 `turn/started`、`TurnEnded`、NDJSON 这些 wire 形状必须留在前端——收进 core
只会把三种协议重新焊死一遍。另一方面，把 config build 移进阻塞池后，客户端在 `thread/start`
后立刻关 stdin 会丢掉响应（`mock_hermetic` 抓到），修法是 EOF 后限时排空已接受的 build，
而不是让测试多睡一会：**测试里的睡眠只是把竞态藏起来，契约是“接受了的请求要有答复”。**

412. **可失败的步骤放在状态替换之前；收尾先停用户可见的活，再等服务端的账。** plan 269 的
review 抓到两处顺序错误：rewind 先换 Config 再重建 provider state，后者失败就留下半切换的
会话；EOF 收尾先排空 config build 再取消 turn，慢 build 让已断开的 turn 多跑两秒。判据：
一次操作里有两份要一起换的状态，先把能失败的都构造/校验完再赋值；收尾顺序按“用户还能看到
什么”排，先取消 turn，再等内部账。同类的还有把取消检查放在“开始新一轮”的入口：展开命令
完成后即使用户已按 Ctrl+C，也不能让已取消的 token 进入 `run_turn`，否则 `pre_turn` hook
会在中断之后才执行。

413. **“不可取消的工作”必须有显式期限；状态切换要先构造后赋值。** plan 269 的第二次 review：
server 的 `serve` 能返回，但 CLI 的 runtime 默认 drop 仍会等 `spawn_blocking` 的 config build，
所以要在 `main` 用 `shutdown_timeout`；`thread/start` 后立刻关 stdin 的请求要回错误而不是沉默，
超时后卡住的 build 还会通过 `out` sender 拖住 writer，fork 的删除守卫也必须留到读循环注册时。
rewind 的修法同理：不是事后回滚，而是先用 `History::branch` 建出分支、把路由落定，再一次性
换入。判据：收尾路径上凡是无法 abort 的工作，都要写出期限和超时后的答复；一次操作改多份状态，
先构造全部候选，再赋值。

414. **退出时仍需答复的请求与文件清理应由能按时收尾的任务持有。** plan 269 第三轮把只读 RPC
的输出 sender 交给有期限的异步等待者，把未注册 fork 的删除守卫交给读循环。阻塞池里卡住的工作
无需先返回，退出路径就能回错误、删分支。worker 停收新投递时仍处理已入队的答复和 turn 终态。
rewind 更换 History 前要落盘旧分支最后一批审批，分支已冻结的 stub 要同时进入内存与 rollout。

415. **异步请求的失败回执也要覆盖工作任务的 panic。** plan 269 的 fork 清理守卫由读循环持有，
等待构建 `JoinHandle` 的任务会把 panic 转成失败回执，由读循环释放 pending id、删除分支并答复。

416. **移动实现时，父模块的私有 `use` 就是子模块的原路径。** plan 270 把 `tools/mod.rs` 的目录、
分发与路径解析分别移进子模块后，兄弟模块仍写 `super::all_tool_defs` / `super::run_one`：项在子模块里
声明 `pub(super)`，`mod.rs` 用私有 `use catalog::all_tool_defs;` 把它重新绑到 `tools` 作用域。私有
`use` 对后代模块可见，所以调用点一行不改，可见性也不必放宽到 `pub(crate)`；只有真正跨出 `tools` 的
名字（`resolve_path`、测试钩子）才需要 `pub(crate) use`。判据：先按“谁需要看”定可见性，再用父模块的
私有 `use` 保持既有路径，别为了少改调用点把一切都提成 crate 可见。

417. **`TempDir` 不能作为参数位置的临时值；换 helper 前先看测试是否依赖“目录本来不存在”。**
plan 270 把测试的 `temp_dir(tag) -> PathBuf` 换成 `TempDir` 后，`History::new(temp_dir("x"))` 会在语句
结束时 drop 掉刚建的目录，必须先 `let dir = temp_dir("x");` 再取 `dir.path()`；反过来，原本靠
“temp_dir 不建目录”来断言 offload 目录保持不存在的用例，要先显式 `remove_dir_all(dir.path())`。
判据：临时目录的所有权跟着句柄走，凡是语句结束就丢句柄的写法都是错的；替换时逐个用例看它是在
清理还是在构造前提。

418. **度量打扰时，“被记忆答掉的越界”要和询问并列统计；零询问可能是拿越界换来的。** plan 283 阶段 4 的
落盘数据里，kloop 仓库询问很少，看起来达到了“日常开发零询问”；但同一周有 159 次 `cargo test`/`cargo fmt`
被项目规则直接放到沙箱外，起因只是一个未提交 crate 里的一个测试在沙箱内失败时，用户选了“本项目”。
判据：只要一条授权能长期免问，就同时统计它免掉了什么、在什么证据下记下的；报告里把“没问但没被
约束”的次数和询问次数写在一起，不只报询问数。

419. **按“需要真实 seatbelt”划跳过范围时，要搜全部 crate，包括起子进程的场景测试。** plan 283 阶段 1 只量了
kloop-core 库测试在沙箱内的失败清单，跳过 helper 也是 kloop-core 里 `cfg(test)` 的函数；cli 的 PTY 用例起的
是真 kloop，那个 kloop 再把 bash 放进 seatbelt，在 kloop 沙箱内就嵌套失败，用户为此记下的
`sandbox_escalate(cargo test *)` 让整个测试命令长期脱沙箱。判据：沙箱相关的跳过，用整个 workspace 在真实
profile 里跑一遍来定范围，不按某个 crate 的清单推。

420. **一条“以防 X”的兜底，先量它实际兜住了什么，再决定留不留。** plan 283 阶段 2a 把输出里的系统拒绝文本
写成“以防日志丢事件”的补充证据，候选 4 据此被表述成“丢事件”与“引用误判”的取舍。查这周的记录才发现，
所有认不出类别的真实拒绝都只出现在输出里，日志从来不记（setuid 程序、不带标记的内建拒绝），兜底其实是
主路径。判据：评估删一条兜底之前，按证据来源把真实命中和误判分开数一遍；取舍的两头若都是猜测，往往
还有第三条路（这里是按报错位置收窄文本证据）。

421. **沙箱例外按“谁会走到这条规则”评估，不按“我想放行的那条命令”评估。** plan 288 给 `/bin/ps` 开了
no-sandbox 的 exec 例外，再在权限门检查 `ps` 的参数，以为两层合起来只放行了不打印环境变量的 `ps`。可 SBPL 规则
只认被执行的文件：沙箱里任何后代进程都能走到它，而权限门只看提交上来的那一条命令。判据：profile 里每加一条
放宽，先列出能触发它的全部进程（包括构建脚本、测试、子 shell 的后代），再看谁替这些进程做了检查；如果检查只在
权限门，放宽就必须由 kloop 自己启动的进程独享，不能写进 profile。

422. **按路径放行的判断，要覆盖执行时真正会用到的每一种路径形式。** plan 286/287 两轮复审里，有四条毛病是同一个
形状：判断只看了一种拼写，执行却用了另一种。家目录只比原拼写，日志报的却是真实路径；候选目录只比原拼写，
`with_grants` 却把解析后的落点也加进了可写根；临时根只留规范路径，`rm` 删的却是链接所在的目录项。判据：写
一条按路径放行的规则前，先列出这个路径在执行时会以哪些形式出现（原拼写、解析后的落点、链接本身所在的目录项，
以及谁会把它规范化），判断对每种形式都做，任何一种解析失败就不放行。

423. **会让功能停用的错误，提示里要写清"哪个文件、怎么改"，并且比普通提示醒目。** 项目权限文件权限位不对时，
旧提示只说 "contains credentials; restrict it to mode 0600"：既没路径，措辞还是给凭据文件写的，颜色也和
"compacted" 这类提示一样暗，用户看了不知道改哪儿。判据：一条提示意味着某项功能或保护已经停用时，它必须带
（1）停用了什么，（2）出问题的具体位置，（3）能照抄的修法；修法由程序再检查一遍现场得出，不靠解析错误文本；
显示上与普通提示区分开。
424. **参考库复查的窗口从上次固定调研的提交算起，不从"最近两周"算；两家以上修过的同一个点，是最强的候选信号。**
plan 289–303 立项时，第一轮只看了各库 11-06 以后的提交，grok-build 在那段时间里一个提交都没有，按"最近"会直接
跳过。可这一轮最要紧的发现——沙箱里可写的 git 指针（plan 289）——正是来自 grok-build 9 月的同步；fcntl 那条
（plan 290）则来自 codex 9-11 到 11-06 之间积压的 2588 个提交。另外两条做法也值得沿用：上游修的是一类机制时，
先在一次性环境里把机制本身复现出来（这次用临时 git 仓库验证 `commondir` 与子模块 fsmonitor），再写进 plan；
上游的修复在 kloop 里有没有对应的毛病，用本机数据判断（DSML 泄漏在 657 个会话记录里一次都没出现，所以不做）。
判据：开始复查前先查 `refs/README.md` 里每个库上次固定的提交，按"固定提交到当前 HEAD"划窗口；量太大就按 kloop
当前关心的主题分桶筛选，而不是缩短时间窗口。
425. **SBPL regex 不认分组上的 `*`；按文件名保护 git 指针时，目录项本身也要固定。** plan 289 第一版把嵌套子模块
写成 `(/[^/]+/modules)*`，`sandbox-exec` 直接报 `unsupported syntax: kleene star`；改成 `(.*/)?` 才过。另外，
seatbelt 按物理落点匹配，只保护 `.git/modules/**/config` 这类名字不够：把模块目录换成指向工作区的符号链接，
写配置时路径就解析到工作区、不再匹配。判据：写 SBPL regex 先用真实 `sandbox-exec` 跑一次语法（参数未定义时
也会先报语法错，可用来提前验证）；保护一个“目录下的固定文件名”时，同时禁掉该目录项本身和直接子项的
新建/改名/删除，别假设它会一直是普通目录。
426. **“只读沙箱”要为被调用程序的正常临时写留口子。**
plan 289 的只读 profile 一开始一个可写根都没有，结果 Git LFS 的 required 过滤器建不了临时文件，`status` 整体
失败；补上 `$TMPDIR` 与仓库 `lfs` 目录才正常（`$TMPDIR` 要两种写法，见教训 427）。另外两个形状：显式可写根落在
`.git/modules` 里时，写允许的并集会把父仓库的 require-not 盖掉（动态规则要写成 profile 级 deny）；多级
子模块名（`vendor/lib`）的实际模块目录不在“直接子项”里，目录项的保护要按“任意深度的目录”写，并只挡
rename/unlink 与符号链接 create，别挡普通目录创建。判据：给只读沙箱列可写根之前，先想清楚被调用的程序
（git、过滤器、编辑器）正常路径要写哪里。（这条原先还要求“父仓库替子仓库读的指针按任意深度保护”，
第二次复审证明可绕过、已撤，见 427。）
427. **加一条打扰用户的沙箱规则前，先试着绕过它；可写根要放物理写法。** plan 289 第一次复审给工作区里任意深度
的 `.git` 指针加了保护，代价是递归 clone、删带子模块的检出都走升级；但目录形态的 `.git` 照样可建，一条 gitlink
就让父仓库 `status` 进去执行它的配置，规则换不来安全。同一轮把 modules 下所有目录都禁 unlink，连子模块 rebase 的
`rebase-merge` 都删不掉，命令半途失败，批准重跑也救不回。另一个坑：只读 profile 只放了 `$TMPDIR` 的字面写法
`/var/folders/…`，seatbelt 按 `/private/var/…` 匹配，等于没放；单元测试只看参数列表在不在，测不出来。判据：
新 deny 先用真实 `sandbox-exec` 跑一遍“攻击者换条路”与“正常 git 流程收尾”（rebase、`rm -rf` 检出）；可写根一律
经 `push_root_aliases` 放两种写法，并有一条真实 seatbelt 断言“这里真的写得进去”。
428. **撤掉一层保护后，复查以它为前提的规则；豁免名单别按“任意深度出现该名字”匹配受保护对象所在的那一层。** plan 289 的 modules 目录守卫是为了让“文件名规则落不到别处”，前提是子模块指针换不掉；第二次修正撤掉指针保护后，这个前提没了，守卫只剩副作用，却又为副作用加了状态目录豁免——豁免按任意深度匹配，把名字恰好相同的模块目录本身也放了出去，注释和实现自相矛盾。判据：删一条保护时，搜一遍注释里以它为前提的规则（“否则……就落到别处”），能撤就一起撤；路径上分不清“受保护对象”和“它内部的同名目录”时，别靠名单豁免，先问这条规则还值不值得留。
429. **写“这里是边界”时，理由要按物理落点和被调用程序自己的校验来论证，并实测一次。** plan 289 第三次修正说“托管 worktree 的指针在只读的 `.kloop` 里换不掉”，但只读清单按拼写排除，seatbelt 按物理落点匹配，`.kloop` 是符号链接就不成立；而真正挡住 kloop 自己那次 `git worktree remove` 的，其实是 git 删除前的“`.git` 指回 admin 目录”校验。判据：凡是“X 在只读目录里”的论证，先问这个目录有没有可能是链接、只读清单是否也覆盖了落点；凡是“kloop 那次调用读的是 Y”，用一次性目录实测攻击者换掉 X 以后那次调用到底读了什么、在哪一步被拒。保护“经符号链接到达的位置”时，保护的是整条解析链（每个链接条目、第一个缺失分量、落点），不是只保护最终落点：rename/unlink 守卫挡不住在缺失位置新建一个链接。
430. **路径相关的测试要在“无别名”的临时目录下也跑一次。** macOS 默认 `TMPDIR` 在 `/var/folders`（`/var` 是链接），字面路径与规范路径总是不同，plan 289 的链条测试因此把“两者相同时实现会去重”这一支藏住了，Linux 的 `/tmp` 下才失败。判据：预期里同时出现字面与规范路径时，按实现同样的去重规则构造；改这类代码后用 `TMPDIR=/private/tmp` 再跑一遍相关用例。
431. **只读策略的验收要观察副作用的目标。** Plan 308 复用普通 Seatbelt 的生成逻辑，但保留基本策略
的 Mach 服务查询会留下偏好设置服务入口，通用的网络关闭也允许回环。验证时先启动本地监听器，
确认连接没有到达，再在沙箱外读取一次性偏好设置，确认没有写入。Glob 限量诊断同理，要在 walker
过滤条目时计数，迭代器已经跳过的条目不会出现在外层循环。
432. **已配置沙箱无法应用时必须 fail-closed；跳过的子进程/沙箱测试不能当已验证。** Plan 308 修订版把
Seatbelt 探针失败静默降级为静态只读判定，导致已要求沙箱的工作区也会无隔离裸跑 `git status`（可刷新索引、
触发仓库配置的 fsmonitor/filter 并失去凭据读保护）；同期给子进程嵌套回归加了 `--exact` 却只传短函数名，
因在嵌套沙箱内跳过真实 Seatbelt 用例而未暴露。判据：工作区已显式配置沙箱策略时，探针失败不得静默落到
`SandboxPlan::None`；libtest `--exact` 必须传含模块路径的完整测试名，改动了真实 Seatbelt 用例必须在沙箱外实跑一次。
433. **写限制按操作分类，能改同一对象的系统调用要单独 deny，并且先用真实沙箱证明它能绕过去。** Plan 290：`(deny default)` 不覆盖 `system-fcntl`，`F_MAKECOMPRESSED`（80）与 `F_TRANSFEREXTENTS`（110）经只读描述符改文件，`file-write*`/`file-ioctl` 都看不到；实测未加规则时 `fcntl(fd, 80, …)` 返回 0，加 `(deny system-fcntl (fcntl-command 80 110))` 后两种策略下都返回 `EPERM`。判据：复查一类“只按路径限制”的边界时，列一遍能改同一对象的其它操作类别（fcntl 命令、`clonefile`、xattr、rename），逐条问 profile 里哪条规则覆盖它；子进程用例用测试二进制自身加 `--exact` 完整模块路径（教训 432），父进程保留 donor 描述符以免预分配 extent 被回收。**argv 只由启动 API 放一次**：`seatbelt_prefix` 已经把 program 放在 `--` 后，参数列表里再放一次不会报错——libtest 把多余的位置参数当过滤器、与真过滤器取或，测试照常通过，掩盖了错误；测试夹具要放在本来就受写保护的位置（临时目录在工作区策略下通常可写），并断言普通写真的被拒；再加一个阳性对照，`EPERM` 才能归因给规则。阳性对照本身也要走同一个嵌套沙箱门禁：子进程继承外层 profile，一旦 kloop 自己带上这条规则，"无沙箱地跑一次"就必须在真正没有外层策略的地方进行，否则普通 `cargo test` 会被这条规则弄红并弹升级提示；对照要和拒绝用例用同一种描述符模式（只读），否则"OS 本来就拒绝只读改动"无法排除。
434. **轮换凭据的刷新是一个事务，取消安全和跨进程互斥都不能挂在调用方 future 上。** Plan 291：刷新和落盘放进独立 owned task，调用方只等结果；关停先对所有会话置 `shutting_down`，然后才做可能阻塞的 transport 清理；置位与启动任务和登记句柄共用一把锁，避免漏等已经发出 POST 的任务。等待在飞请求落盘使用共享时间上限。跨进程不要拿聚合存储锁跨越网络请求——用 per-credential 刷新锁串起整个刷新事务，存储锁包每次读和读改写，这样浏览器登录能插进来并在条件写入里赢；采纳和 CAS 必须携带完整凭据（含 `client_id` 与 `token_endpoint`，不能只换 `OAuthToken`，否则 DCR 重登录或 AS 迁移后下次刷新必败/把新 `refresh_token` 发往旧端点）；刷新前和 definitive 拒绝后重读（读盘出错不得吞掉拒绝或跳过 `needs_relogin`），采纳到已过期凭据应持锁直接续刷，401 路径若仅采纳了无 `expires_in`/提前失效的磁盘 token 须保留一次真实刷新机会；已删除的条目不能复活。落盘失败保留内存新 token 且**不得推进磁盘基线**，否则下次刷新会误把磁盘旧条目当更新凭据覆盖回来、丢掉唯一活着的 `refresh_token`；警告走前端 note 通道并在 TUI 退出时复位回 stderr。
435. **不可信发现结果里的安全校验要 fail-closed，别让“换个发现地址再试”把它变成一次 miss；错误链要让用户和测试都看得见。** Plan 292：授权服务器元数据完整却给出 `file:`/`smb:` 端点时，不能像缺字段那样继续试下一个 well-known 变体——那是明确回答，回退只会用后续的 404 覆盖掉真正的错误。校验错误只报字段名与 scheme，不回显 URL 查询串。anyhow 的 `.context()` 只显示最外层字符串；测试若断言底层原因，把底层消息拼进顶层（或断言 `{:#}`），否则“错误链里有”等于“看不到”。**校验和交给 OS 的必须是同一个值**：WHATWG 解析会修剪空白、改写 special scheme 的反斜杠，判定后把原始串交给 opener 等于验一个、开另一个；把校验放进构造启动命令的入口并传 `Url::as_str()`，测试断言非 web 输入不生成命令（删掉守卫用例会红），只测孤立的 `is_web_url` 挡不住这类回退。
436. **“放弃请求”要在 future 被丢掉的那一侧留下证据，而不是等它返回后再判断；取消通知本身也必须脱离调用方 future。** Plan 293：stdio 用 pending 表当唯一真相——reader 路由响应时先 `remove` 再 send，所以 `Drop` 里的 `remove` 返回 `None` 就是已应答，返回 `Some` 才是放弃，正常完成、超时、任务 abort 三种路径都自动分对，不需要额外的完成标志（在 `await` 之后才置位的标志，future 被丢掉时根本执行不到）。`initialize` 必须按方法名排除；取消写入是 `write_all`，取消（超时）后流里可能留下半帧，只能关闭，不能继续用（教训 387）。HTTP 没有常驻连接可断开，要自己快照会话头、协议版本和 OAuth 会话再起独立 task；判定“超时”不要匹配错误字符串，拆出 `Attempt::Timeout`/`PostError::Timeout`，否则以后改一句错误文案就会悄悄换掉 `reason`。测试要同时覆盖“完成不发”“initialize 不发”和“迟到响应被静默丢弃”，否则只看“取消时发了”不足以证明没有多发。
437. **取消通知只能属于“已经发出的请求”：武装时机比调用方的取消晚一步，通知本身也不许带副作用。** Plan 293 复审：stdio 的请求帧不是原子写出的，future 在写锁排队、写半帧、整帧写完这三个位置被丢掉必须区别对待——记 started/sent，排队中断不出声，半帧就关闭链路，整帧写完才发 `notifications/cancelled`；否则取消会粘在半帧尾部，服务器收到一行坏 JSON，客户端却仍把链路当好的。dedicated task 里不能用 `try_lock` 省事：并发中断一整批只读工具时，除了第一个，其余取消全部被跳过；改为有界 `lock()`，等锁超时只跳过（没有字节写出），拿到锁后再检查 health。关闭后已排队的写入要在拿到写锁后重新检查 health，否则请求会写进可能带半帧的管道，甚至在调用方已收到“连接已关闭”之后被服务器执行；reader 的 refusal 写同理。HTTP 不要重新调用 `oauth.bearer()` 取取消 POST 的令牌——那会触发刷新、轮换、落盘和告警，关停时还会被 `shutting_down` 拒掉；在真正 `send()` 前武装并记录该次尝试实际用的 bearer，`send` 到回复之间才算 in flight，token 获取、401 重放和退避期间丢弃都不该发取消。测试“完成后不发”不能返回后立刻断言：detached task 还没跑，删掉 disarm 也照样绿；要等一小段，stdio 还要在第二帧后再等一次并断言没有尾随帧。
438. **链路关闭必须发生在写锁仍然持有的时候；锁外再置 Closed 等于给排队者留了一条穿过的缝。** Plan 293 第二轮：`write_line_before` 原来在 `timeout_at`/future drop 之后才由调用方 `close_local`，而写锁已在离开 await 时释放——被唤醒的排队请求能在 `is_closed()` 读到旧值、把新帧粘在半帧后面。修法是把「写失败/超时/被 drop 就关闭」放进写块内的 RAII 守卫，声明在 `writer` 之后（drop 先于锁），成功才 disarm；这样也顺手覆盖没有 PendingRequest 的 `notify`。同理，任何「先检查、再加锁写」的路径都有 TOCTOU：reader 的 `write_refusal` 必须在 `try_lock` 之后再复查一次 health，读循环也应在每条消息后检查，否则链路关闭后它还会继续广播通知或写拒绝。取消 POST 的凭据要用会话当前的内存 token（同步读取，不触发刷新）：长调用可能比 token 活得更久，别的请求已经轮换过凭据时，继续用发送时的旧 bearer 只会换回 401。HTTP 收到任何非成功状态就先 disarm，再读 body——429/503 已经明确说「未处理」，body 卡住时中断不该发取消。
439. **“先关链、再放锁”要对所有写路径成立；取消用的凭据要区分“同账号轮换”和“整份凭据被替换”。** Plan 293 第三轮：`write_refusal` 和请求写入是同一个形状——超时或失败后先释放写锁、再由外层置 Closed，排队者仍能穿过去把帧接在半帧后；把 `PartialWrite` RAII 守卫放进 `write_refusal`（它已经在请求/通知路径里）后，三条写路径才共享同一个不变量。HTTP 的非 2xx 也不是一律“服务器已答复”：504/502 来自网关，上游可能还在跑，408 也是；只有 4xx 和显式的 429/503 可以提前 disarm，其余要 armed 到 body 读完，否则 body 卡住时中断会把唯一一次取消机会丢掉。取消凭据不要只看“当前 token”：整份凭据从共享存储被采纳可能意味着换了账号，而本次在飞的 MCP 会话仍绑定旧账号——用一个 adoption revision 区分“本会话刷新轮换”（可用当前 token）与“整份凭据被替换”（保留发送时的 bearer）。判断“是否已答复”要看语义而不是 status class，判断“能否复用新凭据”要看会话身份而不是 token 新旧。
440. **判断“该用哪份凭据”时，先试“已经证明属于这个会话的那一份”，失败再试新的，往往比猜身份更可靠。** Plan 293 第四轮：想用 adoption revision 区分“同账号跨进程刷新”和“换账号”两件事，但凭据里没有账号身份，而且 revision 与 token 是两次读，发送侧和取消侧各留一个 TOCTOU 窗口。改成顺序探测：取消先用请求实际发出的 bearer（它和 MCP 会话必然同账号），401 才用当前 token 重试一次；同账号轮换/别的进程刷新在旧 token 失效后自然落到新 token，换账号且旧 token 仍有效时直接成功，不会先把新账号凭据发给旧会话。代价是旧 token 已被吊销时会多一次必败的 fallback，比“先发错账号凭据”便宜。通用判据：当缺少身份字段时，不要用启发式去猜身份，用“先试已知安全的一份、失败再升级”的有序尝试代替，并把预算放在整组尝试上。
441. **“回退到新凭据”前面必须再加一道身份闸，而且要在失败之后才读新凭据。** Plan 293 第五轮：取消先试发送时的 bearer、401 再试当前 token，看似覆盖了轮换与换账号，但服务端可能省略 `Mcp-Session-Id` 而按账号+`requestId` 找在途调用，而每个客户端都从 1 分配请求 ID——换账号后把新 token 发到旧会话，可能取消新账号里另一条同号调用（P2）。解法是给持久化凭据加一个登录时生成、刷新（包括别的进程写回存储）保留的 `credential_id`，取消侧在 401 之后才读当前 token，并且要求当前身份等于发送时的身份；不相等就只保留旧 bearer。身份字段必须跨进程持久化才分得清“同账号轮换”和“换账号登录”，只在内存里加 revision 做不到。顺带：fallback 若在发送前快照，会漏掉“等 401 期间刚完成的刷新”，所以 fallback 的读取点要放在 401 之后。
442. **给持久化格式加必填字段时，真正要保住的是“恢复路径”，不是旧文件的读取。** Plan 293 第六轮：按“不兼容旧格式”的约定让旧的 OAuth JSON 失效没问题，但登录保存本身也要先读同一份文件——整份解析失败就会让用户连重新登录都做不到，等于把约定变成了锁死。判据：凡是“新格式写回”的入口，读旧文件失败时要逐条抢救而不是把整份当空存储——外层结构可解析时只丢坏掉的那一条，别让一次重登录抹掉其他服务仍可恢复的凭据；只有请求时的读取才继续整体报错。回归测试要同时覆盖“整份旧格式失效”和“一条坏、一条好”的保存。第二条：时序测试别用固定延迟去赌两个异步事件谁先到——让 mock 在关键点发信号并阻塞，测试收到信号后推进第二个事件再放行，正确实现与调度快慢就无关了。
443. **外部服务自述的说明跟随工具的可见性，而不是塞进系统提示；同一个来源只放一次。** Plan 294 接 MCP `initialize.instructions`：只收字符串（其他类型握手照常成功），剥离控制字符与双向覆盖字符（保留换行/制表），trim，4 KiB 按字符边界截断；内联时把带来源标注的“不可信”段落只附在该服务器第一个仍然保留的内联定义上（在 allowlist 过滤之后算），延迟加载时随 `tool_search` 解锁结果给一次，共用目录代际。判据：外部服务提供的“怎么用我的工具”先按工具当前是否发给模型来放置——随定义走或随解锁结果走，不要为它另造一条常驻缓存前缀；同一服务不要在每个工具定义上复制同一段话。
444. **给工具结果追加不可信文本时，先问它会不会把原本能内联的结果推过落盘阈值。** Plan 294 复查：tool_search 结果本来约 29k 字符，再追加约 4k 服务器说明就越过 32k 的 per-result 上限，整段结果落盘后模型只看到 1.5k 开头和 0.5k 结尾，搜索本来要交付的 schema 反而丢了。修法是让附加文本自己也受同一个预算约束，空间不够就截断附加文本而不是让整段结果 spill；同时把可信诊断和不可信段落分块渲染，并让说明与 schema/version 在同一把锁里取，避免重连窗口里把旧说明配给新定义。两条补充：结果本身已经超过 per-result 上限时不要因此丢掉附加文本——它反正会落盘，完整文本应该留在文件里；per-result 之外还有轮次总预算，接近 128k 的轮次可能仍会 spill 最长结果，这是既有 history 策略，不要为它改全局 spill 顺序（落盘文件仍保留全文）。
445. **宣告“已加载”之前，先让整次发现对同一个 source 达成版本一致。** Plan 294 复查：tool_search 逐个解析工具时，如果服务器在两次解析之间重连，前一个工具的解锁凭据在结果返回前就过期了；只在说明层检测混版本还不够，结果仍会说两个工具都已加载。修法是两遍：先收集 snapshot 并按 source 比版本，再统一发布/写凭据；混版本 source 的所有匹配都不发布，逐工具走既有的 search-again 诊断。判据：任何“已加载/已解锁”的宣告必须在写入凭据之前确认整批版本一致，否则模型会按结果调用一个注定被门禁拒绝的工具。
446. **给超限结果追加文本时，要按落盘预览的头尾切片设计位置，并把“已超限”的判定和调用方预算对齐。** Plan 294 复查：结果在 31,998–32,000 字符时，调用方先把 2 个分隔符算进 `used`，再用 `>= cap` 判断，误以为已经注定落盘，于是追加完整说明把本来能内联的结果推过阈值。判据：预算判断用“未加分隔符的 base”和严格 `> cap`；只有 base 已超限才保留完整文本，否则剩余预算不足就不附文本。已超限时把带来源标签的说明放在响应头之后而不是末尾——落盘预览只取头 1.5k/尾 0.5k，放末尾会让尾部只剩没有服务器名和 untrusted 标签的说明尾段，还挤掉 schema 尾部。
447. **用成功快照的来源复核版本。** Plan 294 复查中，刷新删掉后续工具会让查找返回 Missing，服务器名前缀重叠时 Unavailable 诊断可能来自另一台服务器。搜索发布前用成功快照记录的来源槽位复核其目录与就绪版本，变化时整批丢弃该来源的匹配并提示重搜。
448. **保留不可用诊断的匹配依据。** MCP 的公开定义会在来源不可用时清空，路由仍能在同一把锁下读到最近的目录。已知工具的不可用原因优先于名称前缀给出的猜测，可避免引导模型重连另一台服务器。来源进入或离开不可用状态时同步推进就绪版本，供搜索在发布前复核。
449. **对用户提供的路径做图片探测，先证明它是普通文件，再决定读多少。** Plan 295：`std::fs::read` 对 FIFO 会永久阻塞，而 TUI 的回车在等这次读完；Unix 用 `O_NONBLOCK` 打开后对同一描述符 `fstat`（先 `stat` 再 open 的检查有 TOCTOU，单独的 `stat` 又覆盖不到打开对象），Windows 没有该标志就先看 metadata。大小从 metadata 拒绝，读取再用 `take(cap + 1)` 兜底文件在检查后长大。回退分两类：内容不是图片是用户可见的普通文本，保持静默；类型/大小不合规是路径本身看不出来的信息，值得一条 note——否则用户只会看到一张图片路径变成文字，不知道原因。
450. **超时只能释放等待者，不能取消阻塞的系统调用；报给用户的“大小”也要区分精确值与下限。** Plan 295 复审：`O_NONBLOCK` 对普通文件无效，硬挂载 NFS 的 `open/stat/read` 仍可永久阻塞，所以整次探测要放在 deadline 下，超时后路径当文本、放行回车，迟到结果随 `JoinHandle` 丢弃；但线程本身继续卡在系统调用里，反复触发会累积线程，这个限制要写进文档而不是假装超时完成了取消。读取用 `take(limit + 1)` 兜底时，读到的长度只是哨兵值，不是文件真实大小：重新 `fstat` 拿得到就报精确值，拿不到（`/proc` 这类长度恒为 0 的虚拟文件）就只说“超过上限”。平台分支的检查顺序也要与“先证明再打开”一致：Windows 没有 `O_NONBLOCK`，metadata 检查必须在 `File::open` 之前，打开后再用同一句柄复核一次。
451. **给不可取消的阻塞任务设并发名额时，名额要跟着阻塞调用走；测试用信号而不是固定延迟。** Plan 295 第二轮：`spawn_blocking` 超时后线程仍在跑，丢 `JoinHandle` 不释放资源，所以名额必须由闭包持有、到读取真正返回才归还；名额满时不要再 spawn 或排队，直接降级并给 note，否则失联挂载仍会吃掉共享池。判据是“超时只结束等待，不结束工作”。顺手记一条 Rust 陷阱：`bool::then_some(x)` 会先求值 `x`，计数器为 0 时 `free - 1` 会溢出，应使用惰性的 `then(|| ...)`。并发与超时测试不要用「10ms 超时 vs 50ms sleep」赌调度：闭包发启动信号后阻塞在 channel 上，测试收到信号、等到超时结果后再放行并等闭包结束，既零竞态又不会在超时失效时假绿。
452. **测试超时逻辑时，给等待被测结果的步骤设独立上限。** Plan 295：阻塞夹具等测试放行，而测试等探测超时返回。探测超时失效时，两边会一直等下去。测试给结果加独立上限，失败退出时释放放行信号的发送端，让夹具也能退出。
453. **提及边界的回归要同时覆盖正文和文件名，闭合只看最后一个合法 `@`。** Plan 296：只测 `@a.rs和@b.rs` 会漏掉 `@Makefile和@b.rs`，因为前者的点会终止回扫。只测 `logo图标@2x` 也会漏掉 `logo-图标@2x`。起点回扫使用有限的正文后缀规则，纯文本中普通路径和提及可能同形，注入时可能误附加工作目录中与尾段同名的可读文本。CJK 句读（`。，、；：！？…～`）结束当前查询；同一查询的后续字符不会让它重开，新的合法 `@` 会开启新查询。补全含这些句读的文件名时在模糊查询里跳过它们，选中后补回完整路径。把闭合判断放进寻找起点的 `find` 条件会让第二个提及闭合后回退到第一个，继续派发无效搜索并吞掉 Enter。同形路径与正文本就难以区分，彻底区分需要显式转义，当前规则不提供。
454. **增量解析文本协议时，行结束符的歧义等到下一字节，但已经完整的帧不必等。** Plan 299：SSE 的行结束符可以是 CRLF、LF 或单独 CR，所以“两个连续结束符”构成的空行有多种字节形状，只认 `\n\n`/`\r\n\r\n` 会让只用 CR 的服务器永远拼不出帧。缓冲末尾的 `\r` 确实可能是单独 CR 也可能是 CRLF 的前半——但它作为**第一个**结束符时，两种解释都还不能收帧，等下一字节即可；作为**第二个**结束时，两种解释下帧都已完整，可以直接收帧，不必为了字节边界再等，补来的 `\n` 自然会成为下一帧的行首空行。判据是“歧义是否影响结论”，而不是“是否存在歧义”。另注意 `str::lines` 只按 LF 切并剥掉行尾 CR，不认单独 CR，也不适合作为规范行切分。
455. **流式解析的上限要按协议语义单位计，分块边界造成的字节差不能进入判定或下一帧预算。** Plan 299 复审：帧上限若把空行分隔符也算进去，而解析器在块边界的 `\r` 处提前收帧、把补来的 `\n` 留给下一帧，同一字节流就会因分块位置不同一边通过一边被拒；反过来，下一帧的预算也不能把上一帧留下的分隔符字节算进来。判据是“同一字节流、任意分块方式，结论必须相同”，做法是让上限与预算只数协议定义的内容，并把跨界残留（空行、半个 CRLF）在进入下一帧前处理掉。顺带：解析器改用消费游标后，重扫下标的回退量必须夹在游标之后，否则已消费的分隔符会被再次识别，造成零进度死循环。

456. **把一个已经在跑的前台进程接到另一套输出与时序管理上，切换点本身就是正确性边界。** Plan 300 把超时前台 bash 交给后台 registry：进程、沙箱、管道都不动，只把输出从有界 capture 换成文件 writer。做法是先取两个 capture 的锁、取出已捕获前缀并在同一临界区把 `forward` 装上，reader 每读一块先在锁下决定“记 buffer 还是拿 sender”，解锁后才 `send().await`——这样前缀一定在前、块内顺序不乱，也不会在切换窗口丢字节。转发通道必须有界：无界通道会让一个高速 producer 在 registry 5 秒 watchdog 的间隔里堆出数 GB 内存；有界通道把反压落回子进程的管道，和原生后台写文件的阻塞语义一致。writer 若已退出，reader 仍要继续 drain 并丢弃，否则管道写满会把子进程永久卡住。两条边界要如实写进文档：前台 capture 本来就有每流 1 MiB 上限，切换前被丢弃的中间字节无法找回，只能计入 omitted；完成通知要等 reader/writer 收尾后再发，否则模型拿到 ID 立刻 `bash_output` 可能读到还没落盘的尾巴。最后，取消判定必须排在超时分支之前，否则同一刻的 Ctrl+C 会被“转后台”吞掉，破坏既有的 `interrupted` 契约。

457. **把一条路径改成“默认继续”时，先列出所有调用点里谁消费不了新结果；能命名一个活资源的回执是提交，不是普通工具输出。** Plan 300 复审的五个问题都来自这两条：①默认转后台后，Program 的 `tools.bash()` 拿不到 `bash_output`/`stop_bash`，注入的 `!cmd` 要同步消费完整输出，plan 模式在没有工作区沙箱时走 `SandboxPlan::None` 绕过 `PlanReadOnly` 分支——三者都必须显式选 `Kill`，不能靠“只在某个分支禁用”。判据：新默认值要在每个入口按“它能不能处理这个结果”复核，而不是只改主入口。②promoted 回执里的 ID 是仍在运行进程的唯一句柄，dispatch 原来在 post_tool hook 前清掉前台标记，取消就会把回执换成 `interrupted` 并留下无名的后台进程；给 `ToolExecution` 加显式 `handoff` 标志，让取消等 hook 结束即可，不用把普通前台命令的取消语义一起改掉。③`completed` 必须描述整条交付链，不是子进程退出码：promoted 的 reader/writer 任一处失败、stalled 或因超时被中止，都要报 `Failed`，并且先中止 writer 再发终态，否则完成通知之后文件还会继续变长。④验收测试是调用点清单的一部分——plan59 仍按旧契约断言超时是错误，正是“默认值改了但所有消费者没跟着改”的实例。

458. **“这个调用方能不能用工具”要按它的实际可见工具算，不能按调用形态猜。** Plan 300 第二轮：`from_program` 只覆盖 Program，受限子 Agent 的 allowlist 可以只给 `bash`，此时 `bash_output`/`stop_bash` 会在 dispatch 被拒，转后台回执就成了无法兑现的句柄。判定必须同时过 allowlist、catalogue 与 surface，和 dispatch 的 `reject_unavailable` 用同一套条件。**输出管道的失败要在生产者还在跑时就处理，不能等到进程退出。** writer 写盘失败后如果只是继续 drain，常驻进程会一直 `running`，而 `bash_output` 读到的日志早已停更；正确做法是 writer 直接终止进程树，让 monitor 立刻进入终态并报 `Failed`。**不要用 abort 去承诺“文件不再增长”。** `tokio::fs::File` 的写入已经交给独立的阻塞任务，abort 只结束异步 future，持句柄的写仍可能落地；要让终态后的文件静止，只有 await writer 任务结束。代价是文件系统卡死时完成通知会延迟——这比发布一个还会变长的“最终”文件诚实。

459. **队列清空时观察最后一笔异步写入的结果。** Plan 300 第三轮。Tokio 的 `File::write_all` 能在底层写入完成前返回。后续写入会检查前一笔结果，队列清空时用 `flush` 等最后一笔，无需磁盘同步。测试须在发出最后一块后保持通道打开。monitor 观察 writer 的失败并负责终止，让 watchdog 能重试同一请求。预测后续工具能否调用时，还要读取硬禁用规则，工具出现在目录里只是前提。

460. **用 rollout 度量操作时先核对每条记录的写入时机。** Plan 301 的压缩用量和替换标记都在摘要完成之后
写入。两者的时间差只覆盖末尾落盘，用更早一条记录估计等待上界时又可能混入用户空闲、被拒采样和重试。
首轮输入还可能暂存到压缩之后才写，紧跟 turn 终态的压缩标记仍可能属于新 turn。要比较同步和后台等待，
应在压缩接缝用单调时钟计时，并记录触发方式、轮次位置和终态。

461. **响应诊断和 token 用量各自有写入条件。** Plan 302 的 Responses 终态可以回报推理条目被丢弃，
即使没有 `usage`，或者这个终态无法用于生成压缩摘要。把诊断随经过验证的终态一起交给消费方，按有限的原因类别
计数后独立落盘，才覆盖这些情况。格式错误的附加条目单独跳过，后续仍可统计同一响应里的有效条目。

462. **外部工具自报的标注要绑定来源和目录版本。** Plan 303 的免询问开关按服务器配置，默认关闭。
审批固定使用派发时的来源槽位，不按工具名重新查找，以免同名工具借到别家标注。门同时复核
`destructiveHint` 冲突，Plan 准入沿用 kloop 自己的只读判定，卡片用 `server declares:` 标明来源。
取标注时若发现版本过期，先结束调用，避免为了注定失败的调用询问并按名称保存授权。
stdio 在收到 `tools/list_changed` 时就推进通知版本。每次 `tools/list` 前采样，该版本直到目录发布、
审批和执行都必须匹配。单靠发布前清空通知队列，会漏掉等待其他服务器启动期间或刷新任务排队时收到的变更。
首份目录已取得但失效时保留连接，交给既有刷新任务重试，目录不可用直到取得当前版本。

463. **终端提醒协议是逐端的，别把一种 OSC 当通用通知。** Plan 304 的 `auto` 按 `TERM_PROGRAM`/
`LC_TERMINAL`/`TERM` 选 OSC 9、OSC 99、OSC 777 或 BEL；tmux 会把 `TERM_PROGRAM` 改成自己，
所以要退回 `LC_TERMINAL`。tmux 里 OSC 要包 DCS passthrough，且外层要开 `allow-passthrough all`，
只开 `on` 时隐藏 pane 的通知会被丢掉。按 pane 查询实际设置，未确认 `all` 的 `auto` 路径保留响铃。
kitty 的 OSC 99 靠 id 分组并跨 pane 替换，固定 id 会让多个
会话互相覆盖，用进程 id。焦点上报（CSI 1004）不是所有终端都发，未报告焦点应按失焦处理，否则
最容易错过提醒。焦点和 agent 输出会交错，等事件批处理结束再按最新焦点决定是否发送。审批等待时，
从当前队首取得类别，并先剔除回复通道已关闭的请求。tab 状态与桌面提醒是两条独立通道：iTerm2 走 OSC 21337，其余走 OSC 7501，
在 tmux/screen 里只保留后者。提醒文本只放类别，不放命令或路径；用户主动中断的那一轮也不该再追。
忙碌状态和模型终态由知道执行结果的 worker 分别报告。TUI 的输入草稿只用于恢复输入，无法据此判断
一次自动唤醒或 slash 命令是否实际执行了模型轮次。

464. **给审批前的证据收集设上限。** 递归操作可能为每个文件产生写拒绝。命令退出后再从整批原始记录
逐条扫描已收集路径，会长时间占住工具的异步任务，超时也无法在同步循环中生效。监听时解析并去重，
超限即结束收集。目录提议要求完整证据，部分路径不足以授权重跑。

465. **给大结果追加内容前，先看落盘阈值；有界读也会把合法的 UTF-8 文件读成“坏文件”。** Plan 306
把子目录说明附在文件工具结果末尾，第一版按 8 KiB 直接追加，没算结果本身已有多少：`read_file`
最多 30 000 字符，`OFFLOAD_CAP_CHARS` 是 32 000，一个大读取加满额附件就会被换成头 1.5k/尾 0.5k
的预览，而附件正好落在被丢掉的中间——功能在“最需要它的大文件”上失效。修法是先在渲染前把单次
预算压到 `OFFLOAD_CAP_CHARS - 已有字符 - 1`，用字符数作字节预算只会更保守（每个 UTF-8 字符至少
1 字节），截断仍带标记。第二处是“有界读”的新坑：旧代码 `read_to_string` 整份读，按字节预算截断
发生在拼 prompt 时、字符边界上；改成只读 32 KiB + 1 后，截断可能落在多字节字符中间，`from_utf8`
失败，整份指令被当成坏文件跳过。要区分“截断造成的尾部不完整”（`Utf8Error::error_len() == None`
且已达上限，截到 `valid_up_to`）和“文件中段真有坏字节”（仍整份跳过）。判据：**任何“只读前 N
字节”的改动，都要问它会不会把“文件太长”变成“文件非法”；任何“往结果末尾追加”的改动，都要问
追加物会不会被结果自己的落盘/裁剪规则吃掉。**

466. **用结构化历史记录推导状态，按工作区世代检测轮次内的切换。** Plan 306 的工具输出会携带
仓库、进程和外部服务提供的文本。附件跟随工具结果同条落盘，目录、正文和工具调用 ID 都由运行时写入。
先对工具正文做落盘和请求精简，再追加附件，保留说明且无需从自由文本恢复状态。
轮前轮后路径相同也可能经历进树再退出，复核现有工作区世代才能覆盖这条路径。
文件路径的边界与敏感性判断要绑定实际读取的句柄，共用文件工具的目标复核和硬链接拒绝。
发现超时只能结束等待，阻塞任务须持续占用自己的名额。任何要进持久化结构的路径字段都要先问编码：
serde 对非 UTF-8 `PathBuf` 的错误在 `History` 里会被当成关闭整个落盘的理由，宁可跳过该目录的
懒加载，也不能让附件目录把会话持久化一起带走。
