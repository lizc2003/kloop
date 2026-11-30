# Plan 308 — 修复 Plan 模式的 Bash 误拦与 Glob 诊断

> 2026-11-30 立；首版已实现（见「完成记录」），同日审查后的修订待实现（见「修订」一节）。来源为 11 月 23 日的 kloop 会话反馈。

## 现场与原因

- `go env GOROOT` 和 `git grep` 只用于定位源码，却都在 Plan 模式下被拒。`Permissions::decide` 在制定执行策略前就调用
  `CallFacts::is_readonly`，Bash 的静态分类器认不出这两个命令。写临时 Go 文件再运行的验证命令应继续被拦。
- Glob 用 `Path::is_dir` 判断搜索根。不存在、路径上的某一级是文件以及元数据无法读取时，都可能被报成 `not a directory`。
- 从安装根用 `**/src/net/http/client.go` 找源码时，根目录的 `.gitignore` 可以提前剪掉整个子树。Glob 给出的 `No files found`
  缺少这个信息，调用者容易把被过滤的结果当成文件不存在。

## 1. 给 Plan 模式的前台 Bash 增加只读沙箱

1. 在 `permissions.rs` 的 Plan 门内，给静态分类器未认出、但解析事实完整的前台 Bash 增加执行路径。已有 deny、凭据和私有状态硬拦截继续优先。
   明确的写重定向、危险命令、命中显式 ask、解析事实不完整和后台调用都直接拒绝。沿用 `BashFacts`，静态只读分类继续供工具调度使用。
2. 首先用真实 macOS Seatbelt 验证候选策略。复用 `sandbox/mod.rs` 的策略生成及路径保护，从实际生效的工作区策略保留读保护，清空所有可写根。
   Plan 专用策略需要显式关闭本机连接。通用策略的 `allow_network = false` 仍许可回环网络。现有内部 Git 只读策略特许 `$TMPDIR` 和 Git LFS
   临时写。复用这些策略的生成逻辑时，给 Plan 选择无临时写入、无网络的规则，并限制可修改用户偏好等持久状态的 IPC。子进程继承这些限制。
   先用一次性夹具验证直接写、临时目录写、回环连接和系统服务写入被拦，且能完成两个现场查询。满足条件后再接入工具派发。
3. 门把该只读执行方式记入 `Verdict`，`tools/bash.rs` 按判决启动进程。这个判决优先于项目和会话已经记住的写入、网络及脱沙箱授权。
   应用策略失败就返回错误。命令被沙箱拒绝时直接返回结果和 Plan 模式提示，跳过授权、扩权及重跑。沿用前台超时、取消和输出限制。
4. 工作区未启用沙箱、平台缺少只读沙箱或 Seatbelt 无法应用时，静态分类器未认出的调用继续被拒绝。错误说明当前调用无法在只读沙箱中执行，
   并提示使用 `grep`、`glob` 或 `read_file` 等探索工具。在顶层和继承 Plan 模式的子代理上验证派发结果，同时覆盖批准 `exit_plan_mode` 后的常规执行。

## 2. 区分 Glob 搜索根错误

在 `tools/search.rs` 用 `metadata` 的结果验证搜索根，保留现有目录符号链接语义。`NotFound` 报路径不存在。目标本身是文件或系统返回
`NotADirectory` 时，报搜索路径或其中一级目录的类型错误。拒绝访问等其他 I/O 错误保留原始原因。用临时夹具覆盖缺失根、普通文件、文件下的路径，
以及可访问的目录符号链接。

## 3. 在空结果中说明忽略规则的影响

1. 保留 `build_walk` 作为正式搜索入口。仅当正常遍历完成、没有可见匹配且没有遍历错误时，使用同一根和模式做一次限量的诊断遍历。
   复用 `ignore` 库，在诊断遍历中关闭 `.ignore`、`.gitignore`、Git 全局忽略规则和 `info/exclude`，保留 VCS 目录排除及 deny 和敏感路径过滤。
   第一条可见候选足以提供证据，停止诊断，只在面向模型的文本中加一句提示。候选路径和内容不进入结果，代码模式仍收到正式遍历的数组。
2. 诊断复用原搜索的 20 秒总预算，并设遍历条目上限。计数覆盖遍历检查的条目，包括不匹配模式的条目，避免在大型忽略目录里扫描很久。
   到达任一上限、遍历出错或始终没有候选时，保留原空结果。权限过滤和搜索超时沿用各自的提示。
3. 用测试仓库中的根级忽略规则剪掉一棵含目标的子树，检查 `No files found` 带忽略规则提示，且程序结果是空数组。
   再覆盖真正无匹配、忽略规则存在但与模式无关、仅有受保护候选、VCS 目录、预算耗尽和正常有结果的情况。

## 验收

- 在真实 Seatbelt 下从 Plan 工具入口运行 `go env GOROOT` 和 `git grep`。前者使用已安装的本地 Go，后者在临时 Git 仓库中查找已知文本。
  两条命令都返回预期结果，审批次数为零。`go env GOROOT` 的结果可直接作为 Glob 的搜索根。
- 权限和执行回归覆盖原来的临时 Go 写入、工作区和临时目录写入、网络、用户偏好写入、子进程、全局 deny、敏感路径、
  已缓存授权、沙箱启动失败和无沙箱环境。断言受控文件及设置未变化，能力扩展和脱沙箱重跑均未发生。
- 运行 `kloop-core` 相关权限、Bash、沙箱及搜索用例。真实 Seatbelt 用例按照仓库约定在执行器沙箱外运行。
  实现时修订 `rust/DESIGN.md` 的 Plan mode、Bash 沙箱和 Grep/Glob 段落，完成后回填本计划的验证结果。

## 完成记录

- 接入前先在真实 Seatbelt 下一次性验证候选策略。Go 和 Git 查询正常返回，直接写、临时目录写、
  子进程写、回环连接和偏好设置修改均被阻止。
- 启用 Seatbelt 的 Plan 前台 Bash 统一使用只读判决，避免静态白名单命令使用普通 Bash 的授权。
  无沙箱时静态只读判定继续生效。通过正式工具派发验证顶层与继承 Plan 的子代理、零审批的
  `go env GOROOT` 和 `git grep`、启动失败、缓存授权无效及批准退出 Plan 后恢复常规执行。
  实测将 `go env GOROOT` 的输出直接交给 Glob，找到 `src/net/http/client.go`。
- Glob 区分搜索根缺失、目录类型错误及其他 I/O 错误。空结果诊断共用 20 秒预算，最多检查
  4096 个条目。回归覆盖目录符号链接、被忽略的子树、保护路径、VCS、预算耗尽和代码模式空数组。
- 在执行器沙箱外运行
  `KLOOP_REQUIRE_SEATBELT_TESTS=1 cargo test --locked -p kloop-core --lib -- plan308 tools::search:: permissions:: sandbox:: tools::bash:: shell::`，
  417 过，1 个依赖本地会话语料的手动用例按原标记忽略。覆盖范围为上述模块及真实 macOS Seatbelt。
  全工作区检查、parity、Windows 和真实 API 未纳入本次验证。

## 修订（2026-11-30 审查后，待实现）

首版把 Plan 的“只读”定义在沙箱操作层面（文件写全禁、Mach lookup 全禁），而本计划要消除的是只读命令的误拦。
审查确认新路径会挡住两类无害的只读操作，启动失败判定与 Plan 提示的范围也需要收紧。本节只补判据、例外和判定精度，
不改沙箱与判决的架构；DESIGN 现在仍描述首版行为，实现时同步。

### 1. 判据

- Plan 的只读 = 不产生持久状态、不出本机、不跨进程改变状态。沙箱按此判据拒绝；无害副作用显式列为白名单，
  不按“禁得越全越好”扩张。
- DESIGN 的 Plan mode 与 Bash 沙箱两段据此改口径：“写重定向”改为“会落盘的输出重定向（不含 `/dev/null` 丢弃
  与 fd 复制）”；“可修改持久状态的 Mach 服务查询”改为“全部 Mach lookup／register，按需白名单放行只读目录服务”，
  并写明已接受的损失（依赖 `cfprefsd` 的偏好读取在 Plan 模式不可用）。

### 2. 写重定向判定的唯一 owner

- 定为 shell 分析层的 `redirect_is_stream_only` 语义；权限门只消费事实，不另立规则。`permissions/facts.rs` 的
  `write_targets` 已经把字面 `/dev/null` 排除在写效果之外，门应与它同口径。
- 实现：`RedirectFact` 增加 `discards`（解析时按同一套操作符与目标算好），`CallFacts::bash_has_write_redirect`
  改读它；保留 `may_open_for_write` 时必须与它同一实现。
- 表驱动一致性测试：`2>&1`、`>&2`、`>/dev/null`、`2>/dev/null`、`>file`、`>|/dev/null`、`>&-`、`>&$fd`
  上，静态只读判定与门的判定一致。
- `<>` 不需要单列：tree-sitter-bash 0.25.1 的 `file_redirect` 操作符不含 `<>`，`<>1` 是解析错误，
  `facts_complete = false`，门会直接拒绝。
- `>&-`/`<&-` 在严格分析里也不算 stream-only（尾随操作符），门与它保持一致即可；要让 close 通过，
  先改共享规则，不要只改门。

### 3. `/dev/null` 两层放行

- 门：`Direction::Write` 且目标解析为字面 `/dev/null` 时不算落盘写；未解析目标仍算写。
- `seatbelt_plan.sbpl`：在 `(deny file-write*)` 之后照 base 写法放行 `/dev/null` 的 `file-write-data`
  （`(require-all (path "/dev/null") (vnode-type CHARACTER-DEVICE))`）。写 `/dev/null` 不产生持久状态。
- 生成 profile 的字符串单测（参照现有 loopback/network 断言），防止 carve-out 被后续重构丢掉。

### 4. Mach lookup 白名单

- 先在真实 Seatbelt 下实测 Plan 模式的 `whoami` / `id`。能返回：不放行任何服务，只修 DESIGN 措辞。
- 失败：只放 `com.apple.system.opendirectoryd.libinfo`；不得放 `cfprefsd.*`（教训 431：保留 base 的 Mach
  服务查询会留下偏好写入口）。放行后重跑偏好写与读取断言。

### 5. 启动失败判定收紧

- `contained_attempt` 的 Plan 分支先 `fail_if_timed_out`，再判策略应用失败；超时不能被改写成“沙箱不可用”。
- 只在 `output.timed_out.is_none()`、`output.stdout` 为空且 `stderr` 首行以 `sandbox-exec:` 开头时判为应用失败。
  被包命令正常输出里出现同前缀、或命令自己嵌套 `sandbox-exec` 失败，都不得改写。
- 错误文本改传 `format_output(&output, Some(&ctx.cfg.offload_dir))`，大输出仍落盘。
- 用例：超时且 stderr 含同名行仍报超时；命令打印同名日志并 exit 1 仍是普通失败；真嵌套启动失败仍报策略错误。

### 6. Plan 提示只跟随沙箱拒绝

- `tools/bash.rs` 的 `if !success` 改为 `attempt.denial.is_some()`；普通非零退出（`git grep` 无匹配、`test`/`diff`
  为假等）不出现提示。
- 不要直接把 Plan 新增的拒绝项加进 `classify_logged`：它刻意忽略 `mach-lookup`、`sysctl-read` 等启动噪声
  （`sandbox/denials.rs` 的注释），把所有 mach 拒绝都算进去会让每个命令都像被拒。
- 若要识别 `defaults write`、IPC 类拒绝，增加只用于 Plan 路径的分类（`user-preference-write`、`ipc-posix-*`、
  `iokit-open`、`pseudo-tty`、`sysctl-write`，mach 只按 `com.apple.cfprefsd.*` 等具体 global-name），并补一条
  “普通只读命令的启动噪声不会被判成 denial”的回归。做不到就接受这些拒绝没有 Plan 提示。
- DenialWatch 在任何失败命令上都会等待结果，这是首版已有行为，本次不改。

### 7. 后台分支的纵深防御

- `bash_tool` 的 `if parsed.background` 分支在 `verdict.sandbox == PlanReadOnly` 时直接报错；现在只靠门拦
  `background: true`，不要把它当唯一防线。

### 8. Glob 诊断的条目上限

- `glob_has_ignored_match` 里 filter 与外层循环的两处 `>=` 都改为 `>`（或不再把 root 预置进计数），让
  “最多检查 4096 个条目”与文档一致；同步预算测试的期望。其余 Glob 行为不改。

### 9. 验收补充

- 真实 Seatbelt、正式工具派发：`ls 2>/dev/null`、`git status >/dev/null` 正常返回；`go env GOROOT`、`git grep`
  仍零审批；`touch`、临时目录写、回环连接、`defaults write` 仍被拒；`whoami` 的结果按第 4 节定论。
- 权限单测：有策略时 `ls 2>/dev/null` 得到 `PlanReadOnly`；无沙箱时静态放行。
- 后台：伪造 `PlanReadOnly` + `background: true` 直接得到错误，不发生无沙箱启动。
- Glob 部分保持首版验收，另按第 8 节调整上限用例。

### 10. 整洁与收尾

- `plan_seatbelt_command` 清空 `denied_write_paths`（否则 `untagged_profile` 仍会生成被全局 deny 覆盖的规则和
  `-D` 参数）；`untagged_profile` 的位置布尔参数在两处调用点加 `/*plan_read_only*/` 注释；嵌套子进程测试的过滤
  参数补 `--exact`。
- 实现后同步 DESIGN，在本节回填验证方式并恢复文件头部的 ✅；首版「完成记录」保留为当时事实。
