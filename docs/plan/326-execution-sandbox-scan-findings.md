# Plan 326 — 执行与沙箱：补扫第 2 批的发现

> 2026-12-16 立；✅ 2026-12-18 完成。来源：plan 323 第 2 批补扫（`sandbox/mod.rs`、`sandbox/denials.rs`、`tools/bash.rs`、
> `tools/bash/background.rs`、`execution_provenance.rs`、process-spawn 的 `process_tree/windows.rs`）。读代码确认，未运行。
> 行号是 2026-12-16 的读数，开工先按函数定位。

## 1. 错漏

### 1.1 沙箱把整个用户缓存目录设为可写，里面有沙箱外会执行的东西（中高；需用户定）

- 位置：`sandbox/mod.rs` 构造策略处（约 235–250 行，`WritableRootOrigin::ToolchainCache`）与 `user_cache_dir`（约 494 行）；
  DESIGN `sandbox.md` 开头的写入白名单段。
- 授权的理由是「缓存目录下的东西按定义都能重建」。这只说明删掉不丢数据，没说明改掉无害。macOS 的 `~/Library/Caches`
  里常见的有：bazelisk 下载的 bazel 可执行文件（`bazelisk/`）、Playwright 的浏览器（`ms-playwright/`）、Go 的编译产物
  （`go-build/`，之后的构建按 action ID 直接取用）、pip 本地构建过的 wheel（`pip/`）。这些东西之后会在沙箱外被执行，
  或者被链接进沙箱外的构建。
- 触发：macOS 默认配置（`auto_allow = true`）下，一条判为 Contained 的命令不经审批就能改写
  `~/Library/Caches/ms-playwright/` 下的浏览器二进制。下次 kloop 启动 Playwright 的 MCP 服务器（MCP 服务器与 hook
  都不进沙箱），或者用户在自己的终端里跑 Playwright 测试，被改写的程序就在沙箱外执行了。bazelisk 同理。沙箱内的写入
  由此变成沙箱外的代码执行，而且能持久化。
- 同一份设计把 `.git/hooks`、`.git/config` 设为只读，理由是「它们会运行代码」。缓存里的可执行文件和编译产物属于
  同一类，两处判据不一致。
- 建议（**开工时问用户**选哪种）：
  - (a) 收窄到具体的编译缓存子目录（如 `go-build`），其余不给。go-build 本身仍可能被投毒，只是范围小了。
  - (b) 沙箱内把 `GOCACHE` 这类变量指向 kloop 自己的缓存目录，沙箱外的构建不读它。第一次构建是冷缓存，但不会被拦。
  - (c) 维持现状，在 DESIGN 里写明这是接受的风险，并给一个关掉这项授权的开关（现在没有）。
- 回归：策略的 writable roots 断言随选项调整，`the_user_cache_dir_is_writable_and_survives_a_workspace_switch` 跟着改写。

### 1.2 Windows 上整棵进程树都在调试器下运行：调试堆与异常往返（中；机制把握高，影响未测）

- 位置：`process-spawn/src/process_tree/windows.rs` 的 `create_suspended_root`（约 563–566 行加 `DEBUG_PROCESS`）、
  `debug_descendants`（约 713 行）、`environment_block`（约 1209 行）。调用方 `tools/bash.rs`（约 210 行）和
  `tools/powershell.rs`（约 54 行）都调了 `require_windows_descendant_debugging`。
- 以 `DEBUG_PROCESS` 创建的进程及其所有子孙，在初始化时 `PEB.BeingDebugged` 已经置位。ntdll 会因此打开调试堆
  （`NtGlobalFlag` 里的 heap tail check、free check 与参数校验，也就是反调试检测常查的 0x70），除非环境里有
  `_NO_DEBUG_HEAP=1`。调试堆下低碎片堆（LFH）不启用，分配密集的程序（rustc、cargo、msbuild、node）会变慢；
  释放后的填充模式也不同，读未初始化内存的程序在 kloop 里和在终端里可能表现不一样。Visual Studio 从 2015 起
  默认设 `_NO_DEBUG_HEAP=1`，就是为了这个。仓库里没有任何地方设它，plan 62 引入调试门时也没讨论这项开销。
- 另一项开销：每个 first-chance 异常（包括 .NET 异常，PowerShell 本身就是 .NET 程序）、每次 DLL 加载和线程创建都会产生
  一个调试事件。在事件处理完之前，整个进程处于冻结状态，所有事件都要经单个 `kloop-job-debugger` 线程往返一次。
- 建议：调试路径的环境里补 `_NO_DEBUG_HEAP=1`，用户已经显式设置的不覆盖。开工前先在 Windows 实机上量同一个构建
  （如中等规模的 `cargo build`）在 kloop 的 PowerShell 工具里和在终端里各花多久，有差距再改，数字写进 DESIGN。
  异常往返去不掉，因为准入依赖调试事件，所以只量不改。
- **开工时问用户**：有没有 Windows 实机可以测。

### 1.3 拒绝分类按整行找网络词，路径里的 `socket`、`listen` 会把写入拒绝标成网络（低；把握高）

- 位置：`sandbox/mod.rs` 的 `classify_lines`（约 1373 行）与 `NETWORK_HINTS`（约 1255 行）。
- 网络词先于写入词判断，而且对整行（包括路径）做子串匹配。`mkdir: …/node_modules/socket.io/dist: Operation not permitted`、
  `touch: src/listener.ts: …`、`cp: …/tcp_server.go: …` 都会被标成 Network；`bind` 还会命中 `binding.gyp`。
- 后果：网络关着时，`capability_request` 会提议放开网络，这是个错的开关；提示文案也会说是网络被拦。这只发生在
  文本兜底路径上，也就是没有日志观察、或者日志给不出事件的时候。有日志事件时，分类取自事件本身。
- 建议：匹配前先去掉行里的路径（引号内的部分、以 `/` 开头的 token），或者网络词按词边界匹配。写入词和网络词同时
  命中时归为 Unclassified，不去猜。
- 回归：上面三条样例行。

### 1.4 前台输出拼接时，stderr 开头被截掉却没有就地标记（低；把握高）

- 位置：`tools/bash.rs` 的 `inline_excerpt`（约 1272 行）、`format_output`（约 1306 行）。
- 当 stdout 放得下而 stderr 超出时（比如 stdout 100 字符、stderr 5 万字符），`stdout_keep == stdout_chars`，不会插入
  `[... output omitted ...]`。stderr 的尾部直接接在 stdout 后面，从某一行的中间开始；被丢掉的两万字只在末尾的
  `[output truncated: …]` 里给了个总数。另外两个流之间没有分隔，stdout 末尾没有换行时，stderr 的第一行会粘在它后面。
- 建议：只要 stderr 被截掉了开头就插标记；stdout 非空且不以换行结尾时，先补一个换行再接 stderr。spill 文件里的全文
  要不要同样处理，开工时顺手定。
- 回归：在 `inline_excerpt` 旁加一条「stdout 短、stderr 长」的整串断言。

### 1.5 `is_likely_sandbox_denied` 的注释过期（nit）

- 位置：`sandbox/mod.rs` 约 1140 行。注释说「关键词命中优先，然后把退出码 2/126/127 当作命令自己的错快速排除」，
  但 `classify_sandbox_denial` 只对退出码 0 返回 None，没有 2/126/127 这个分支。改注释即可；如果那个分支是有意去掉的，
  就在注释里写明原因。

## 2. 可合并的重复与小的低效

- `background.rs` 的 `spawn_background` 里残留一行 `let _ = facts;`（约 428 行），而 `facts` 在后面构造 `BgSandbox` 时
  还在用。删掉这一行。
- `format_output` 又写了一遍 `format!("{stdout}{stderr}")`，与 `captured_text` 同义。同一份大文本的 `chars().count()`
  在 `format_output`、`inline_excerpt`、`take_tail` 里各数了一次，改成算一次再往下传。
- `execution_provenance.rs` 的 `from_persisted_value`（约 520 行）先用 `to_vec` 量大小，再 `from_value(value.clone())`。
  改成 `from_slice(&bytes)`，省一次整棵树的拷贝。

## 3. 风险（推不出具体触发场景）

- **进程创建在 async worker 上同步执行。** `spawn_background` 是同步函数，从 async 路径直接调用，里面有 `create_dir_all`、
  `create_file`、`try_clone` 和 `spawn_process_tree`；前台的 `run_process_foreground_inner` 在 async fn 里直接调 `spawn_process_tree`
  （约 958 行）。Unix 上 fork/exec 很快。Windows 上 `CreateProcessW` 受杀毒扫描影响可能要上百毫秒，期间还持有 std `Mutex`
  做的进程创建闸（`process-spawn/src/lib.rs`）；调试路径还要在 `startup_rx.recv()` 上等调试线程报告启动结果
  （`windows.rs` 约 444 行）。并发的 bash、hook、MCP 启动会在这道闸上排队，每个都占住一个 worker。plan 265 当时只把
  spawn 挪出了注册表锁。另外，`make async-io` 的脚本只扫 async fn 体内的 `std::fs` 和 `std::process`，既看不到被 async
  调用的同步辅助函数，也不认 `spawn_process_tree`。建议在 Windows 上把进程树的创建包进 `spawn_blocking`；脚本要不要
  扩展，开工时再看。
- **`ExecutionContext::sandboxed` 在非 macOS 上保留了 `auto_allow`**（`sandbox/mod.rs` 约 440 行）。策略被丢掉了
  （`sandbox: None`），`auto_allow` 却照抄。`execution_plan`（`permissions.rs` 约 1135 行）对没有策略的调用按 `auto_allow`
  判为 Contained，第 8 层随之放行。目前 CLI 只在 `availability()` 成功时才构造策略，挡住了这条路；`check_call(…, true)`
  也只在测试里出现。建议把不变式落在构造处：`sandbox` 为 None 时，`auto_allow` 一并置为 false。
- **后台注册表不删除已结束的条目**（`background.rs`）。完成的 `BgShell` 一直留到会话结束，`running_count` 和
  `wait_reminder` 每次都要线性扫一遍全部条目。量级很小；保留也可能是为了让 `bash_output` 能查到旧 id。如果是有意的，
  在注释里写明。

## 验收

- 1.3、1.4 和第 2 节在现有测试旁补回归，只跑相关的过滤用例。
- 1.1 按用户选定的方案改策略构造，并同步 DESIGN `sandbox.md` 开头的写入白名单段。1.2 同步 DESIGN `shell.md` 里讲
  `DEBUG_PROCESS` 的那一段，写明 `_NO_DEBUG_HEAP` 和实测数字。
- 开工时按顺序逐个问用户：1.1 选哪种方案、1.2 有没有 Windows 实机。

## 完成记录

- 1.1 用户选 (c)：保留整个平台用户缓存目录的可写授权，在 DESIGN `sandbox.md` 与策略注释里写明它会改写沙箱外执行的程序，
  并新增 `[sandbox] writable_cache`（默认 true；false 时 `SandboxPolicy::without_toolchain_cache()` 去掉缓存根，
  若同一路径也是工作区或显式 extra 则保留其余 origin）。先试过方案 (b) 的重定向环境变量，按用户意见撤回。
- 1.2 调试路径的 Windows 环境块补 `_NO_DEBUG_HEAP=1`，显式配置的值不覆盖；补 Windows 单测。没有 Windows 实机，
  未测构建耗时，DESIGN 已写明未实测。
- 1.3 `classify_lines` 在提示词匹配前去掉引号内容和路径 token；单词提示按词边界匹配（`listener`/`tcp_server`/`socket.io`/`binding.gyp`
  不再命中），网络与写入同时命中归为 Unclassified；补样例回归。
- 1.4 前台拼接在 stderr 头部被截时插入同一省略标记；截断摘录里 stdout 非空且不以换行结尾时补换行（短输出仍按原规则直接拼接）；spill 文件仍写完整原文；
  `format_output` 只数一次字符数并传给 `inline_excerpt`/`take_tail`，`captured_text` 与 spill 共用 `joined_text`。
- 1.5 更正 `is_likely_sandbox_denied` 注释：只排除退出码 0，未移植 codex 的 2/126/127 快速排除。
- 第 2 节：删 `spawn_background` 的 `let _ = facts;`，`from_persisted_value` 改用 `serde_json::from_slice`。
- 第 3 节：`ExecutionContext::sandboxed` 在策略不被平台应用时连 `auto_allow` 一起置 false；后台注册表注释写明完成条目保留
  是为了 `bash_output` 查旧 id；前台 Windows 进程树创建移到 `spawn_blocking`，后台保持同步（复审确认：取消丢弃 future 时
  脱离的阻塞任务不能在调用报 interrupted 后仍启动子进程）。
- 复审追加：DNS 关键词按词边界判定，路径 token 里的 `getaddrinfo` 不再触发网络授权；词内撇号不再开启引号段；
  DNS 匹配只保留含强解析短语的引号内容（如 `gaierror(8, 'nodename nor servname provided, or not known')`），
  `'getaddrinfo trace.log'`、`'name resolution notes.txt'` 这类引号文件名、路径 token 和单 token 名仍去掉；
  进程创建新增 `ProcessSpec::cancel_if`，前台阻塞 spawn 带取消 token 与 future 丢弃标志，进程创建锁后、resume 前与
  resume 后各检查一次，成功交给调用方后解除创建期守卫（正常启动不误判放弃，转后台后也不受原回合取消影响）；
  调试事件循环在继续事件前检查同一标志，取消时终止两个 Job 并把异常按未处理继续（不放进 initial breakpoint）；
  调试线程失败路径不在未处理调试事件时等待进程退出，避免卡在全局进程创建锁；技能注入与定时检查被中止时也不会晚启动 shell；
  DESIGN 与完成记录把补换行限定在截断摘录，短输出仍是直接拼接。
- 验证：`cargo test -p kloop-core --lib sandbox::tests::` 32 项、`tools::bash::background::` 22 项、
  `execution_provenance::` 8 项、`shell_env::` 15 项，前台大输出/截断标记/掩码拒绝定向各 1 项，
  `kloop` 二进制 `sandbox_settings_parse_defaults_and_reject_unknown_keys` 1 项通过；Core lib 与 process-spawn 测试目标
  通过 `cargo xwin check --target x86_64-pc-windows-msvc` 编译；fmt 与 `git diff --check`；未跑 workspace 全量、clippy、
  parity、真实 API 与 Windows 实机。
