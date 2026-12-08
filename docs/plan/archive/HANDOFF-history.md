# HANDOFF 历史记录

> 2026-12-08 从 `HANDOFF.md` 原样搬来，没有删改。按 plan 号或日期 grep。文中「下方教训 N」「见教训 N」指
> `docs/plan/LESSONS.md` 的第 N 条。依次是：
>
> 1. 2026-12-04 及更早的进度记录（原文件顶部）；
> 2. 已收尾的批次表：〇⁶、〇⁵、〇′、〇″、〇‴、〇⁗、〇、〇之一、〇之二、〇之三；
> 3. 原「一、已拍板的架构决定」节里夹着的各 plan 完成记录；
> 4. 原「三、沉淀的实现教训」节里夹着的早期 plan 清单。

---

**1. 进度记录（原 HANDOFF 顶部）**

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


---

**2. 已收尾的批次表**

## 〇⁶、参考库复查与功能缺口：plan 289–307(2026-11-20 立)

> 2026-12-08 归档时按各 plan 文件的状态补了 289、291、293、294、299、303、307 的 ✅（原表漏标）；298、301、305 度量后暂缓，297 定不做。

来源：用户一句「查一下参考项目的最近提交，kloop 还有什么值得做的」，随后「grok-build 呢？以及是否再看更长的
时间」，「写所有的计划」，最后问「还有值得做，而 kloop 没做的功能吗」并选了 304–307。289–303 各库看到哪个提交、
看了哪段、哪些看过但不做，见 `refs/README.md` 的「参考库近期提交复查(2026-11-20)」一节；304–307 来自
`docs/capability-report.md` 的挂账与参考库功能的逐项核对。**一条一个会话**（307 可能拆成多个）；每份 plan 写了
来源、kloop 现状的位置、做法、开工问题与验收。

| plan | 一句话 | 规模 | 确认程度 |
|---|---|---|---|
| **289** ✅ 沙箱里可写的 git 指针 | `.git/commondir`、子模块 config、linked worktree 的 `.git` 文件，让沙箱外的 `git status` 执行任意命令 | 中 | git 侧实测；kloop 侧读代码，worktree 两条待实测 |
| **290** ✅ seatbelt 拒绝两个 fcntl | `F_MAKECOMPRESSED`/`F_TRANSFEREXTENTS` 经只读描述符改文件，profile 里没有对应规则 | 小 | 已实现（2026-11-30，真实 seatbelt 红→绿） |
| **291** ✅ MCP OAuth 刷新 | 取消或退出时丢掉轮换后的 token；多个会话互相覆盖、拿旧 token 刷新被拒 | 中 | 读代码确认 |
| **292** ✅ MCP 授权地址只许 HTTP(S) | `authorization_endpoint` 不限 scheme 就交给系统打开 | 小 | 读代码确认 |
| **293** ✅ MCP 取消通知 | 中断或超时后不发 `notifications/cancelled`，服务器继续跑 | 小 | 读代码确认 |
| **294** ✅ MCP `instructions` | `initialize` 结果里的使用说明被丢弃 | 小 | 读代码确认 |
| **295** ✅ 粘贴图片路径卡住回车 | FIFO、大文件按扩展名当图片整读，回车等它读完 | 小 | 已实现（2026-12-02） |
| **296** ✅ 中文后的 `@` 提及 | TUI 补全与 skill 注入都只认空白后的 `@` | 小 | 已实现（2026-12-02） |
| ~~**297** Ctrl+Z 挂起~~ | TUI 不处理 Ctrl+Z；外部 SIGTSTP 让终端留在 raw mode | 小中 | **用户 2026-12-03 定不做**，理由见 plan 文件；实际后果是恢复后不重绘，不是 shell 不能用 |
| **298** 工具参数的非法转义 | `\d`、`C:\Users`、`\usepackage` 导致参数 JSON 解析失败 | 小 | 已度量，暂缓实现（2026-12-03）。701 份会话记录里有 30 次参数 JSON 解析失败，0 次报非法转义 |
| **299** ✅ SSE 单独 CR 换行 | 两份 SSE 解析器都不认只用 CR 的帧 | 小 | 读代码确认，低优先 |
| **300** ✅ bash 超时转后台 | 超时杀进程，长测试只能从头跑 | 中 | 已实现（2026-12-03 两轮审查修正）：默认转后台、不设总时长上限；plan/调度/PowerShell/Program/注入/缺后台工具的受限 agent 仍杀 |
| **301** 后台压缩 | 先量用户等压缩的时间，再定做不做 | 大 | 已度量并写设计，用户决定暂缓（2026-12-04） |
| **302** ✅ Responses reasoning 丢弃诊断 | 从 `input_transformations` 按原因计数并写入会话诊断 | 小 | 已实现（2026-12-04） |
| **303** ✅ MCP `readOnlyHint` | annotations 全部丢弃；只读工具要不要免审批 | 小中 | 先由用户定信任边界 |
| **304** ✅ 结束或等审批时提醒 | turn 结束、弹审批或提问时既不响铃也不发终端通知 | 小 | 已实现（2026-12-04） |
| **305** 压缩后补回 skill 正文 | 文件已由 plan 203 补回；inline skill 的正文随工具结果被折叠 | 小中 | 已度量，用户决定暂缓实现（2026-12-04）。61 次根会话压缩中，19 次折叠了成功的 `skill` 结果，11 月以来命中 1 次 |
| **306** ✅ 子目录 `AGENTS.md` 按需加载 | 只加载 git 根到 cwd 的链；接 plan 32 片 3 挂账 | 中 | 已实现（2026-12-07）：只加载 `AGENTS.md`；单次 8 KiB / 会话 32 KiB；压缩后重载 |
| **307** ✅ 跨会话记忆 | 完全没有；先定形态（模型显式写 / 后台抽取） | 大 | 新功能，开工先问 |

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

---

**3. 原「一、已拍板的架构决定」节里的完成记录**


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

---

**4. 原「三、沉淀的实现教训」节里的早期 plan 清单**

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
