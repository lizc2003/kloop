# Plan 308 — 修复 Plan 模式的 Bash 误拦与 Glob 诊断

> 2026-11-30 立，✅ 已实现（含首版与同日审查后的修订及真实 Seatbelt 实测）。来源为 11 月 23 日的 kloop 会话反馈。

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

## 修订（2026-11-30 审查后）

首版把 Plan 的“只读”定义在沙箱操作层面（文件写全禁、Mach lookup 全禁），而本计划要消除的是只读命令的误拦。
审查确认新路径会挡住两类无害的只读操作，启动失败判定的方式与 Plan 提示的范围也需要改清楚。本节只补判据、例外和
判定精度，不改沙箱与判决的架构；DESIGN 与全部实测均已同步收尾。

### 1. 判据

- Plan 的只读 = 不产生持久状态、不出本机、不跨进程改变状态。沙箱按此判据拒绝；无害副作用显式列为白名单，
  不按“禁得越全越好”扩张。
- DESIGN 的 Plan mode 与 Bash 沙箱两段据此改口径：“写重定向”改为“会落盘的输出重定向（不含 `/dev/null` 丢弃
  与 fd 复制）”；“可修改持久状态的 Mach 服务查询”改为“全部 Mach lookup／register；白名单只在真实拒绝实测后考虑”，
  并写明已接受的损失（依赖 `cfprefsd` 的偏好读取在 Plan 模式不可用）。

### 2. 重定向判定的唯一 owner

- owner 是严格分析实际使用的**最终分类**，不是单看 `redirect_is_stream_only`：后者只认 `>`、`>>`、`&>`、`&>>`
  的字面 `/dev/null`，`>|/dev/null` 和 `>"/dev/null"` 是后面的 `output_redirect_paths` 才接受的；照搬前者会让门与
  静态分类分叉。
- 在 shell 分析层提供一个共享判定（按 AST 节点给出“无写效果 / 丢弃到 `/dev/null` / 写固定路径 / 未知”），
  `output_redirect_paths` 与 `facts::analyze` 都用它；`RedirectFact` 存这份结果，名字用 `may_open_for_write` 或
  `write_effect`，不要叫 `discards`（它同时覆盖 `2>&1` 这类 fd 复制）。
- 判定范围：固定 fd 复制（`2>&1`、`>&2`）无写效果；`>`、`>>`、`>|`、`&>`、`&>>` 指向固定字面 `/dev/null`（含引号）
  无写效果；读重定向（`<`、heredoc、herestring）不属于写判定；`>&-`/`<&-` 维持严格分析现有的“不可信”结论。
- 门只用这个事实决定是否拒绝；`permissions/facts.rs` 的 `write_targets` 已经排除字面 `/dev/null`，两者同口径。
- 表驱动测试用 `cat` 把重定向与 argv 分离：`cat < file` 只断言“不是写”（严格分析对它本来就是 Opaque）；其余输出
  重定向（`>file`、`>/dev/null`、`2>/dev/null`、`>|/dev/null`、`>"/dev/null"`、`2>&1`、`>&2`、`>&$fd`）断言
  `may_open_for_write` 与 `analysis.is_readonly()` 互补。`>&-`/`<&-` 的现有 Opaque 结论由既有严格测试锁定。
- `<>` 不需要单列：tree-sitter-bash 0.25.1 的 `file_redirect` 操作符不含 `<>`，`<>1` 是解析错误，
  `facts_complete = false`，门会直接拒绝。

### 3. `/dev/null` 两层放行

- 门：`Direction::Write` 且目标解析为字面 `/dev/null` 时不算落盘写；未解析目标仍算写。
- `seatbelt_plan.sbpl`：在 `(deny file-write*)` 之后照 base 写法放行 `/dev/null` 的 `file-write-data`
  （`(require-all (path "/dev/null") (vnode-type CHARACTER-DEVICE))`）。写 `/dev/null` 不产生持久状态。
- 生成 profile 的字符串单测（参照现有 loopback/network 断言），防止 carve-out 被后续重构丢掉。

### 4. Mach lookup 白名单（以实际拒绝为依据）

- 先在真实 Seatbelt 下实测 Plan 模式的 `whoami` / `id`，同时读该次运行的 DenialWatch/系统日志事件：只有确认阻塞它
  的是 `mach-lookup` 且 global-name 为 `com.apple.system.opendirectoryd.libinfo`（而不是 `/etc/passwd` 之类的读
  拒绝），才把它加入白名单；证据不同就修对应的问题。
- 不得放 `cfprefsd.*`（教训 431：保留 base 的 Mach 服务查询会留下偏好写入口）。放行后重跑偏好写与读取断言。
- 实测结论：在真实 Plan Seatbelt（全禁 `mach-lookup mach-register`）下，`/usr/bin/whoami`、`/usr/bin/id` 与
  `/usr/bin/id -un` 均正常返回，内核日志仅常规启动噪声，确认不加 Mach 白名单。

### 5. 把“Seatbelt 能否应用”变成门前置事实

- 运行期靠 `stderr` 文本判断启动失败区分不了三件事：外层策略没应用、命令自己启动 `sandbox-exec` 失败、命令打印了
  同形日志。`contained_attempt` 里的那个判断删掉，不再用文本推断“外层策略应用失败”。
- 抽一个缓存的 `sandbox::seatbelt_applicable()`：`KLOOP_SANDBOX=seatbelt` 直接 false；否则跑一次
  `sandbox-exec -p '(version 1)(allow default)' /usr/bin/true`（与 `read_only_git_prefix` 现有探针同一形状，后者改用它）。
- Plan 门在 `execution.policy().is_some()` 时按 `seatbelt_applicable()` 决策：可应用走 `PlanReadOnly`；
  不可应用直接以 `PLAN_SANDBOX_UNAVAILABLE` fail-closed 拒绝，不把已配置沙箱的 `git status` 等命令静默降级为
  无隔离执行。仅当工作区本身未配置沙箱（`execution.policy().is_none()`）时走静态只读判定。
- 探针成功后仍出现 `sandbox_apply:`，只能来自命令自己嵌套调用（按普通失败返回）或我们的 profile/`-D` 参数错误
  （应由 profile 单测兜住），不再改写成“沙箱不可用”。
- 若仍要运行期兜底，必须用独立启动信号（给 shell 传一个只写管道 fd，由 replay prelude 在 `exec` 用户命令前写一字节；
  策略没应用时没有字节），且先 `fail_if_timed_out`；文本匹配只能当推断，不能写进验收。
- 验收替换首版的启动失败用例：嵌套环境下已配置沙箱时 `ls`、`git status`、`go env GOROOT` 均直接拒绝并提示探索工具，
  且不出现 `sandbox_apply` 工具错误；无工作区沙箱时 `ls 2>/dev/null` 静态放行；正常环境 `go env GOROOT` 仍走
  `PlanReadOnly`；超时仍报超时。

### 6. Plan 提示只跟随沙箱拒绝

- `tools/bash.rs` 的 `if !success` 改为 `attempt.denial.is_some()`；普通非零退出（`git grep` 无匹配、`test`/`diff`
  为假等）不出现提示。
- 现有 `plan_tests.rs` 的循环要求包括 `defaults write` 在内每条拒绝都带提示，必须拆开：所有命令统一断言非零退出与
  “设置/文件未变”，提示只断言在 `denial` 能被分类的命令上（file-write、file-read、network）。
- `defaults write` 这类 Plan 专属拒绝：若要做提示，只能加 Plan 专用分类（`user-preference-write`、`ipc-posix-*`、
  `iokit-open`、`pseudo-tty`、`sysctl-write`，mach 只按具体 global-name），不能扩大 `classify_logged`——它刻意忽略
  `mach-lookup`/`sysctl-read` 启动噪声。`cfprefsd` 尤其危险：很多 CoreFoundation 工具启动就会查它，把
  `com.apple.cfprefsd.*` 算成 denial 会误报。
- 回归用例必须用非零退出：`classify_logged` 只在失败或可能被掩盖的零退出时调用，成功命令证明不了“启动噪声不会误判”。
  至少加：Plan 模式下 `git grep nonexistent`（exit 1）无提示；普通只读命令在 Plan 沙箱里 exit 1 不被判成 denial。
- 若走“无提示”退路，§9 与 `plan_tests.rs` 只断言 `defaults write` 非零退出且偏好未写入。
- DenialWatch 在任何失败命令上都会等待结果，这是首版已有行为，本次不改。

### 7. 后台分支的纵深防御

- `bash_tool` 的 `if parsed.background` 分支在 `verdict.sandbox == PlanReadOnly` 时直接报错；现在只靠门拦
  `background: true`，不要把它当唯一防线。

### 8. Glob 诊断的条目上限

- `glob_has_ignored_match` 里 filter 与外层循环的两处 `>=` 都改为 `>`（root 仍预置为 1），让“最多检查 4096 个条目”
  与文档一致。预算测试的小上限从 4 改为 3：改为 `>` 后，limit=4 时是否在第 4 个条目上放行并检查取决于 `.git` 与
  `sdk/` 的枚举顺序，会偶发；3 在两种顺序下都稳定为 false。
- 其余 Glob 行为不改。

### 9. 验收补充

- 真实 Seatbelt、正式工具派发：`ls 2>/dev/null`、`git status >/dev/null`、`cat >|/dev/null` 正常返回；
  `go env GOROOT`、`git grep` 仍零审批；`touch`、临时目录写、回环连接、`defaults write` 仍被拒（`defaults write`
  只断言非零退出与偏好未写入，除非第 6 节实现了 Plan 专用分类）。
- `git grep nonexistent`（exit 1）不带 Plan 提示；`touch`、`nc`、`cat private-state` 按分类结果带提示。
- 权限单测：有策略时 `ls 2>/dev/null` 得到 `PlanReadOnly`；无沙箱时静态放行。
- 嵌套环境：已配置沙箱时 `ls`、`git status`、`go env GOROOT` 均直接 fail-closed 拒绝并提示探索工具，不发生 `sandbox_apply`
  工具错误；显式无沙箱时 `ls 2>/dev/null` 静态放行。
- 后台：伪造 `PlanReadOnly` + `background: true` 直接得到错误，不发生无沙箱启动。
- Glob 部分保持首版验收，另按第 8 节调整上限用例。

### 10. 整洁与收尾

- `plan_seatbelt_command` 清空 `denied_write_paths` 并把 `allow_network` 设为 false（否则 `untagged_profile` 仍会
  生成被全局 deny 覆盖的规则和 `-D` 参数）；`untagged_profile` 的位置布尔参数在两处调用点加 `/*plan_read_only*/`
  注释；嵌套子进程测试的过滤参数补 `--exact`。
- 实现后同步 DESIGN，在本节回填验证方式并恢复文件头部的 ✅；首版「完成记录」保留为当时事实。

## 修订完成记录（2026-11-30）

- 重定向：`shell::redirect_write` 成为唯一判定，合并删除冗余的 `redirect_is_stream_only`，`output_redirect_paths` 与
  `RedirectFact::may_open_for_write` 共用同一判定；`>|/dev/null`、`>"/dev/null"`、`2>&1` 不算写，`cat < file` 仍是
  Opaque；删掉 `DUP_OPS` 中的 `target == "-"`，使 `>& -` / `>& "-"` 与既有 `3>&-` 同口径保守判为 `Unknown`
  （两者实际仅关闭 fd、不写文件，为避免无空格与带空格写法口径分裂而统一保守拒绝）。
  表驱动测试同时断言 `may_open_for_write` 与 `analysis.is_readonly()`，并覆盖 `3>&-`、`>& -`、`>& "-"`。
- `/dev/null`：Plan profile 在 `(deny file-write*)` 之后重新放行 `/dev/null` 的 `file-write-data`，profile 单测同时
  断言清空 `writable_roots`、`denied_write_paths` 与 `allow_network`；真实 Seatbelt 派发覆盖 `ls 2>/dev/null`、
  `git status >/dev/null`、`cat source >|/dev/null`、`cat >|/dev/null`。
- Mach 白名单实测（第 4 节）：在执行器沙箱外以真实 Plan Seatbelt profile 实测 `/usr/bin/whoami`、`/usr/bin/id`、
  `/usr/bin/id -un`，三者均以 exit 0 返回预期用户名与组信息，内核日志仅有常规启动噪声、无目录服务拒绝，按第 4 节定论
  保持全部 `mach-lookup mach-register` 拒绝、不加白名单，并将 `whoami`/`id` 断言写入 `plan_tests.rs`。
- 可用性与 fail-closed：`sandbox::seatbelt_applicable()` 缓存探针，`read_only_git_prefix` 与 Plan 门共用；删除
  `contained_attempt` 的 `sandbox-exec:` 文本嗅探。已配置工作区沙箱但探针失败（含嵌套沙箱）时直接 fail-closed 拒绝
  Plan Bash，避免把 `git status` 等可能改写索引或触发仓库配置的命令静默降级为无隔离；仅工作区未配置沙箱时走静态只读。
  嵌套子进程测试补齐 `--exact` 完整模块路径并验证上述两条分支。
- 提示：只在 `attempt.denial.is_some()` 时附带；`git grep` 无匹配（exit 1）不带提示，`defaults write` 走第 6 节退路，
  断言非零退出与偏好未写入。
- 后台：`bash_tool` 对 `PlanReadOnly + background` 直接报错，并有单测。
- Glob：诊断遍历两处 `>=` 改为 `>`，预算测试小上限改为 3；其余 Glob 行为不变。
- 验证：沙箱内 `cargo fmt --manifest-path rust/Cargo.toml -p kloop-core --check`、`git diff --check` 通过；沙箱外运行
  `cargo test --locked --manifest-path rust/Cargo.toml -p kloop-core --lib -- plan308 tools::search:: permissions:: sandbox:: tools::bash:: shell::`
  422 过，0 失败，1 个依赖本地会话语料的手动用例按原标记忽略（全部真实 macOS Seatbelt 用例实跑通过）。全工作区检查、
  parity、Windows 与真实 API 未纳入本次验证。
