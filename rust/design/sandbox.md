# kloop 设计：OS 沙箱

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

## OS sandbox (Phase 2, thirteenth slice)

On macOS, bash commands run inside a seatbelt sandbox by default
(`crates/core/src/sandbox/`, executed via `/usr/bin/sandbox-exec` with a
deny-by-default SBPL profile — the shape cc and codex converged on):

- **Writes** are allow-listed: the current workspace-derived root + `/tmp` +
  `$TMPDIR` + the platform user cache directory (`~/Library/Caches` on macOS,
  else `$XDG_CACHE_HOME` or `~/.cache`) + configured explicit extras. The cache
  root is granted because compiling anything writes an object cache there
  (Go's `GOCACHE` defaults under it) and everything below it is rebuildable by
  definition; denying it does not contain a review, it turns every build into an
  approval prompt. Only the conventional location is granted — a toolchain
  pointed elsewhere by an environment variable is user configuration, and an
  explicit extra root covers it. The cache root also holds programs that run
  outside the sandbox (`ms-playwright` browsers, `bazelisk` downloads, Go
  build-cache entries read by outside builds), so a sandboxed write there can
  become outside code execution (plan 326). That residual risk is accepted by
  default to keep builds working without approval prompts;
  `[sandbox] writable_cache = false` drops the cache root from the policy (it
  stays writable if it is also the workspace or an explicit extra). Entering or creating a worktree
  **replaces** the derived root rather than appending to the old policy; tmp and
  cache roots and explicit extras survive, and the old main checkout remains
  writable only when the user explicitly listed it as an extra. Inside a
  writable root, `.git/hooks`, `.git/config`, `.git/commondir`,
  `.git/config.worktree` and `.kloop` stay read-only (they are
  privilege-escalation surfaces — hooks and git config run code, `commondir`
  swaps the whole config directory, and project `.kloop` contains agent
  instructions/state; the rest of `.git` stays writable so `git commit` works
  sandboxed). `.kloop` 是符号链接时，它的整条解析链也只读：每个符号链接条目（换个
  目标就改道）、第一个缺失分量（悬空链接——建成链接改道，建成目录写进内容下次会话
  就会加载）和最终落点，都按物理路径列入；链上已存在的普通目录作为它们的祖先，由
  下面的 rename/unlink 固定挡住替换。seatbelt 按物理落点匹配，只排除字面写法时，
  经链接就能写进 skills/commands 与托管 worktree 的 `.git` 指针；落点在另一个可写根
  里时，由“外层根带上内层根的只读子路径”那一步带过去。
  这些只读子路径在可写根内的祖先（关键是
  `<root>/.git`）同时被固定为不可 rename/unlink：否则先把 `.git` 改名，再往
  新名字下写 hooks，`require-not subpath .git/hooks` 就不再生效。权限门和沙箱
  共用同一个“最近存在的祖先 + 缺失后缀”解析函数：`..` 先经过符号链接再回退，
  断链或解析失败返回无可信落点，不能退到父目录；没有落点时 allow 规则不生成
  也不匹配，deny/ask 仍按原拼写和最近祖先的保守别名命中。
  `.git/modules/**` 与 `.git/worktrees/**` 的个数不固定、还可能在会话里新建，
  所以按 SBPL regex 匹配而不是建策略时枚举（SBPL 不支持给分组加 `*`，嵌套深度
  用 `.*` 表示）：子模块的 `config`、`config.worktree`、`commondir` 与 `hooks`
  子树，linked worktree 的 `commondir`、`gitdir`、`config.worktree` 都只读。
  这些是 **profile 级 deny**，不受“另一个可写根盖住这里”的影响（一个显式可写根
  落在 `.git/modules` 里也一样）。两组的分量不同。**linked worktree 的 admin
  目录是边界**：`.git/worktrees` 及其直接子项也不能新建、改名或删除——seatbelt
  按物理落点匹配、改名目录又不检查后代，否则把 admin 目录挪出去改完再挪回来，
  文件名的保护就落空。kloop 清理托管 worktree 时那次不带 `--force` 的
  `git worktree remove` 先核对 worktree 的 `.git` 指回 admin 目录（指针被换掉时
  git 拒绝删除，实测），再在 worktree 里跑 `status`、读 admin 目录的 `commondir`
  与 `config.worktree`（后者 `verify_provenance` 发现不了），所以对 kloop 自己
  要挡的只有 admin 目录。这条边界的前提是 `<root>/.git` 本身就是真正的 git 目录：
  `.git` 是符号链接或 `--separate-git-dir` 指到可写根里别处时，admin 目录不在
  `<root>/.git/worktrees` 下，这些规则落不到那里（见下）。用户在终端里对托管
  worktree 跑 git 时读的是它的 `.git` 指针，那个文件在只读的 `.kloop` 里
  （`.kloop` 是符号链接时连落点一起只读，见上）。**子模块的 gitdir 不是边界**：
  子模块工作目录的 `.git` 指针可写（见下），一个命令能把整个 gitdir 换成自带
  config 的目录；modules 下的规则只让
  “原地改 config/hooks”这种直白写法失败，所以不固定 modules 的目录项——固定了
  也只多出副作用（子模块里 rebase 收尾删不掉 `rebase-merge`），挡不住换条路。
  已有模块目录内的 index/objects 仍可写，所以在子模块里 `git add`、`git commit`、
  rebase 照常；`git submodule add/init`（写 `.git/config`）、`git worktree
  add/remove` 在沙箱里会走升级。
  `<root>/.git` 是文件时（linked worktree、`--separate-git-dir`）连文件本身也只读：
  它的 `gitdir:` 行一改，整份 git 目录就换了。
  保护**只认每个可写根自己的 `<root>/.git`**。`.git` 是符号链接、
  `--separate-git-dir` 指到工作区另一个目录、以及工作区里更深的仓库（clone 出来
  的、子模块工作目录的 `.git` 指针、旧式子模块）都不按 git 目录识别。这一点
  **挡不住**父仓库替它们执行代码：沙箱里可以 `git init` 一个子目录、改它的
  `.git/config`，再往（可写的）index 里加一条指向它的 gitlink，用户在终端里对
  父仓库跑 `git status` 就会进去执行它的 `core.fsmonitor`。要堵住只能连工作区里的
  `git init`/`clone` 一起拒，每次都走升级；按“尽量不打扰用户”取舍，不挡，也就
  不再给更深的 `.git` 指针或嵌套仓库的 modules 单独加规则——那只会让递归 clone、
  删除带子模块的检出走升级，换不来安全。kloop 自己触发的 git 读仍然安全（见下：
  `-c core.fsmonitor=false` 会随 `GIT_CONFIG_PARAMETERS` 传给子模块，外加只读
  profile）。
  `core.hooksPath` 指向工作区里被跟踪的目录（husky 的 `.husky/`）**不**保护：
  那些文件在 diff 里看得见，保护只会让每次 `npx husky` 走升级。
  kloop 自己的只读 git（开会话的 `git status`/`git log`、worktree 检查的
  `status`/`rev-list`/`check-ignore`、分支显示）走 `git::read_command`：固定加
  `--no-optional-locks`、`-c core.fsmonitor=false`、`-c log.showSignature=false`，
  能用 seatbelt 时整条放进只读 profile。这个 profile 沿用 Bash 沙箱对凭据目录
  （`.ssh` 等）与 kloop 私有状态的读拒绝：`status` 比较内容时会运行仓库属性选中的
  过滤器（clean/process），进程本身不能读凭据；写只开 `$TMPDIR`（字面与规范两种
  写法都放进去：它在 `/var` 下，seatbelt 按 `/private/var/…` 匹配）与仓库
  `lfs` 目录——Git LFS 这类 `required` 过滤器要建临时文件，全禁写会让 `status`
  失败、启动快照消失并中断 worktree 清理。外层已有沙箱（kloop 里的 kloop、执行器
  沙箱）时 seatbelt 不能嵌套，只保留硬化参数。没有 Seatbelt 的平台也仍会运行
  过滤器，但那里 Bash 本来就没有 OS 沙箱：模型命令已经拥有用户的全部权限，过滤器
  不额外提权。这只挡 kloop 自己触发的那一次，用户终端里的 git 仍靠上面的只读清单
  （及其写明的不覆盖范围）。
  The user-private
  `~/.kloop` state tree is a
  separate recursive deny-read/deny-write boundary. 当前 home 下 `.ssh`、`.aws`、`.gnupg`
  同样递归拒读与拒写；它们不享受 offload 的读取例外。
- **两个能绕过写限制的 fcntl 在每条 profile 里都显式拒绝**：`F_MAKECOMPRESSED`（80）与
  `F_TRANSFEREXTENTS`（110）通过只读描述符改动文件，`file-write*` 与 `file-ioctl` 都看不到它们；
  seatbelt 的 `(deny default)` 又不管 `system-fcntl`。所以 profile 里固定带
  `(deny system-fcntl (fcntl-command 80 110))`，文件本身可写时也一样。真实 seatbelt 实测：只读与
  工作区写两种策略下两个命令都返回 `EPERM`、夹具文件的内容与元数据不变，普通读与工作区写照常（plan 290）。
- **Reads** are full-disk apart from explicit credential/state denies; **network** is off unless configured — with one
  deliberate exception for the workspace-write policy: **loopback**. Its default admits `bind`,
  `listen` and `connect` on this machine, because that is where the project's
  own test servers listen (Go's `httptest` takes a loopback port for nearly
  every HTTP test, and refusing it drove one real session to escalate out of
  the sandbox and stay out for 15 commands). Two limits ride along, both
  measured rather than assumed. Seatbelt's network filter matches only on the
  host being `localhost`: the port it appears to match is never consulted, and
  on the *local* address it does not discriminate at all — so a sandboxed
  process can listen on **every interface**, not only loopback, and no rule can
  tell a test server's random port from a proxy's. So **what a denied network
  actually denies is the direct route off the machine**: on a host running a
  loopback proxy, a client that reads `HTTPS_PROXY` still gets out. kloop does
  not close that by editing the command's environment (plan 170 stripped the
  proxy variables; plan 173 stopped): a command has to behave the same run by
  hand as run here, and a boundary maintained by quietly removing the user's
  own configuration reads as a guarantee it cannot keep. Credentials are the
  one exception — see below — because those belong to this process, not to the
  command.
- **Plan 模式 Bash** 从有效工作区策略保留凭据和私有状态读保护，清空可写根和写拒绝清单。
  专用策略关闭回环和其他网络连接、文件写入（只保留 base 的 `/dev/null` 丢弃写）、设备控制，
  以及全部 Mach lookup／register（实测全禁下 `whoami`/`id` 仍正常返回，无需放行目录服务
  白名单；依赖 `cfprefsd` 的偏好读取不可用）。后代进程继承约束。是否可应用由缓存的 Seatbelt
  探针决定：已配置工作区策略但探针失败（包括嵌套在别的沙箱里）时直接拒绝 Plan Bash 并提示
  改用探索工具，不静默降级为无隔离执行。执行层按只读判决启动一次，沿用前台超时、取消和输出
  限制。沙箱拒绝时返回命令结果与 Plan 提示，普通非零退出不附提示。已记住的项目和会话写入、
  网络与脱沙箱授权只适用于常规执行。批准 `exit_plan_mode` 后恢复进入前的权限模式。
- **`/bin/ps` does not run inside the sandbox.** It is setuid root, and a
  sandboxed process may not exec a setuid binary, so `ps` fails with
  `operation not permitted` and goes to the full escalation, allowed once
  (`ps -axo …` has no stable prefix to remember); `pgrep` fails too (it asks a
  system service the profile does not reach). Plan 288 tried a profile
  exception, `(allow process-exec (literal "/bin/ps") (with no-sandbox))`, and
  reverted it: an exec rule names a binary, not a caller, so every descendant of
  a contained command — a build script an ordinary `cargo test` runs — could
  start `ps -E` uncontained and print other processes' environments without the
  gate ever seeing that `ps`. An approval-free process listing has to be one
  kloop launches itself, with arguments it has checked.
- **Sandboxed = fewer questions** (`trust_sandboxed`, default on): a bash call
  the sandbox will contain skips the asking layers of the permission gate when
  its parse tree and local facts are complete — including opaque control flow
  that the strict whitelist cannot authorize but can still analyze. A script
  whose parse failed, or that hit the node/wrapper limit, keeps the asking
  layers: bash still executes the lines it did parse, and missing facts must not
  be read as safety. Deny rules, safety checks (a visible
  `rm -rf` outside the temp directories still confirms) and explicit ask rules stay in force above it.
  The accepted trade-off: a contained command can still modify the workspace
  without a prompt — protected `.git` internals aside, git history is the
  recovery path. `trust_sandboxed = false` reverts to pure containment (approve
  first, then run sandboxed). `--permission-mode bypass` 跳过全部工具权限审批，
  包括复杂脚本和危险命令，bash 也不进 OS 沙箱（plan 285）：ssh、git over SSH、
  `security` 读 Keychain、DNS 与非 HTTP 网络照本机身份工作。此前 bypass 仍先在沙箱内跑、
  被拒后免审批脱沙箱重跑，留在沙箱里只剩运行时挡凭据读取：凭据读被拒从不升级，ssh 永远
  拿不到身份；系统服务连接（Keychain 的 `com.apple.SecurityServer`）被拒不在拒绝分类里，
  命令带着误导性的输出失败；能升级的也要跑两遍。依赖字面正文例外的调用
  （`Protection::Required`）仍只在沙箱内跑，任何模式都不能升级移除它。deny 与敏感读写
  硬拦截仍优先；用户选择该模式即接受代价：用变量绕开拼写的凭据读取不再有运行时兜底。

On platforms without an OS shell sandbox, worktree separation still anchors
ordinary relative paths and parallel edits, but it cannot contain a model that
deliberately writes the old checkout by absolute path. Windows process Job
Objects contain process lifetime, not filesystem access.

When a sandboxed command fails — including a zero exit that may hide the
failure: bash reports only the last command's status, so `make test 2>&1 | tail
-20` or `make install; echo done` exits 0 even when the part that did the work
was denied; the zero counts when the command that sets the status is read-only
and something else had an effect or a redirect writes, and that command is not
simply the last one the analysis lists, since a `-c` wrapper's script is listed
before the wrapper, one level deeper, and the wrapper's status is its script's —
kloop asks what the sandbox refused, and **the system log is the witness**
(plan 283 stage 2a). Every deny rule in the profile carries a per-call marker
(`(with message "kloop-deny-…")`), and a `log stream` filtered on it runs
alongside the command (ready in about 6 ms; the command starts only once it
is), so the kernel's records — `file-write-create <path>`,
`network-outbound …`, `file-read-data <path>` — are processed for this call
alone, concurrent calls notwithstanding. The events are not persisted (`log
show` finds none, `--info --debug` included), so they can only be caught live.
收集任务逐行解析，忽略进程启动的噪声（`sysctl-read`、日志服务的 `mach-lookup`、
对 `/dev/dtracehelper` 和 `/dev/tty` 的写入）。`/dev` 以外的写入按操作和路径去重，
保留首次出现顺序，归为 `file write`。网络和受保护路径的读取只保留首条证据，
依次排在写入之后。受保护的读取不提供升级。收到第 257 条不同的写入拒绝时结束收集，
提示证据超限并保留首条写入证据。
A failure the log shows nothing relevant for was not the
sandbox's doing, whatever its output says (a test named `sandbox_…`, a failed
`echo ===`). A masked zero is the other way round: a run can be refused on
purpose and still succeed (a test that expects `PermissionError` and catches
it), so the log alone never says the work failed — only output showing the
OS's own refusal text does, and the log then says precisely what was refused. Two things the log does not show are read off the output: a nested
`sandbox-exec` (`sandbox_apply: Operation not permitted`, a built-in refusal the
marker does not reach — `nested sandbox`) and the OS's own refusal text. The
latter is not a fallback for dropped events but the only evidence for
refusals the log never tags: in plan 283's week of records every
`unclassified` denial came from it — a setuid `ps`, a Rust
`Operation not permitted (os error 1)`, an `Os { … message: "Operation not
permitted" }`. That text counts only where an error puts it (plan 283 section
13, candidate 4): the whole line, or right after `:`, a quote, `]` or `(`, and
followed by the line end, `:`, a quote, `,`, `;`, `)` or ` (`. A file's content
quoting the phrase — a `grep` hit on a comment, a backticked doc — is not this
run's failure. Without a watch — another platform, a `log`
that does not answer within 500 ms, a background command — the output is all
there is: the keyword classifier ported from codex (plus DNS-failure shapes when
the network is denied) for a failure, and for a masked zero only strong
evidence, the OS's own refusal text (EPERM, EACCES, EROFS) or a resolver's own
failure text (`could not resolve host`, `nodename nor servname`, `getaddrinfo
ENOTFOUND`, Go's `no such host`…), never a bare name such as `sandbox` or
`getaddrinfo` that a passing test run prints in its own test names. Hints and
DNS keywords are read from the same line with path-like tokens stripped, and
single-word keywords match as whole words: `node_modules/socket.io`,
`src/listener.ts`, `tcp_server.go` and `fixtures/getaddrinfo/result` do not
turn a write denial into a network verdict, an in-word apostrophe (`can't`) is
not treated as opening a quoted span, and a line that names both write and
network hints is `unclassified` rather than guessed at (plan 326). Network/write
hints drop quoted content, while DNS matching keeps a quoted resolver error
phrase such as `gaierror(8, 'nodename nor servname provided, or not known')`
only when it contains a strong resolver phrase; quoted filenames such as
`'getaddrinfo trace.log'` or `'name resolution notes.txt'`, quoted path-like
tokens and single-token names are still dropped. Either way
**kloop decides whether it leaves the sandbox; the model
cannot** (plan 283). The bash tool has no `disable_sandbox` parameter any more —
a call still carrying it fails as an unknown field, and dispatch checks bash
input before the gate so nobody is asked about a call that could never run —
and there is no `[sandbox] escalate` switch. The parameter was the model's own
way out, and project instructions written for an outer executor ("run tests
outside the sandbox") pushed it onto every `cargo test`; measured, it was 67 of
108 replayed questions.

- **Widening** (plan 283 stage 2b): a refused network or a refused write
  outside the writable roots is answered by widening the sandbox by exactly that
  and re-running inside it — see **Capabilities** below. Only what cannot be
  widened goes on to the escalation.
- **Escalation** (codex's retry-on-denial): 沙箱拒绝后，在同一次工具调用内决定是否
  脱沙箱重跑。非 bypass 模式下先查已有升级授权，再询问用户；用户拒绝则保留失败并告诉
  模型不要重试；`--permission-mode bypass` 自动放行（plan 285 起 bypass 的普通调用不进沙箱，
  走到这里的只剩会话中途切进 bypass 的调用）。升级结果携带实际放行来源；前缀区分
  用户批准、bypass 自动放行与已有升级授权，同时保留拒绝类型和证据。无人被询问时不写成
  “用户批准后重跑”。
- **Stopped elsewhere** (plan 333): a re-run, widened or unsandboxed, is a new
  start. If another call in the turn was answered No before this question was
  answered, or after a Yes but before its record was written, nothing is re-run:
  the contained run's result stands and says the user stopped the turn, not that
  they declined. If the turn was cancelled as well, or only cancelled, the call
  ends as interrupted instead. The check sits right before the re-run begins; from there on it
  counts as running, like any started call.
- **Nobody to ask** (headless, tests): neither is offered; the failure stands, and the result ends
  with a hint that names the boundary and points the model at the user — take a
  different approach, or say what access the command needs — never at a retry.
  A background command has no escalation loop, so its hint says to run the
  command in the foreground, where kloop asks.

The tool description says the same from the other side: the model cannot turn
the sandbox off, and a sandbox-looking failure that carries no such note was not
recognized as a denial — report it to the user rather than work around it.

The escalation ask says **what** was refused — `file write`, `network`,
`nested sandbox` or `unclassified` — plus the kernel's record of it (the
failure line when there was no log to watch). A blocked socket and a
blocked write both read as `operation not permitted` on macOS and are answered
with completely different knobs, so the class is the actionable half; the same
line is carried into the escalated result, which is otherwise the only record of
why containment was removed.

**Capabilities** (plan 283 stage 2b). The sandbox refuses only a few things,
and two of them can be granted without lifting the rest: the network, and
writes to a directory. Asking about those, not about "running without the
sandbox", is what makes a yes reusable: the consent is to a capability, so the
next command that needs it is covered whatever its text.

- **Network**: once, for every bash command this workspace session (the
  session-cache key `sandbox_network:*`), or for this project by program —
  `sandbox_network(curl)`, one rule per program with an effect, known wrappers
  stripped; a command is covered when every such program is. The program, not
  a two-word prefix: reaching the network is what `curl` or `dig` is for, and
  the second word is an option or a host. An opaque script names no programs
  and gets the session scope only. Writes stay limited — the sandbox stays on.
- **Write**: the parent directories of the refused paths the system log
  reported, once or for this project — `sandbox_write(<dir>)`, a writable root
  added to every contained bash call in the project. A refused path inside a
  known package cache offers the cache's root instead (plan 287), because those
  caches split by package and a parent covers one package only: the Go module
  cache (`$GOMODCACHE`, else `$GOPATH`'s first entry or `~/go`, plus
  `pkg/mod`), Go telemetry under the user config directory, npm
  (`$npm_config_cache` or `~/.npm`), cargo's `registry` and `git` under
  `$CARGO_HOME` or `~/.cargo`, `~/.m2/repository`, and `caches` under
  `$GRADLE_USER_HOME` or `~/.gradle`. The variables are kloop's own (bash
  inherits them), only absolute values count, and a root that fails the checks
  below falls back to the parent. 目录授权必须覆盖同一次运行中全部写入拒绝。
  日志证据超限时，沿用无法提议目录的脱沙箱审批流程。
  The command also goes to full escalation if any
  refused path or its parent — as spelled or at its resolved entry — is
  already decided by the policy, a refusal lacks a path, a logged
  `file-write-unlink` targets a guarded entry (spelled or resolved), or
  the parent would be unsafe to grant. The log keeps the operation for
  each write, so other operations on a guarded entry can still get a
  directory offer. A parent that is merely unnameable (glob
  characters in its name, so no rule can spell it) still lifts to a covering
  cache root. The offer shows the resolved directory and stores that same
  path in `sandbox_write(<dir>)`. Each use checks that the path still resolves
  verbatim to itself, and the profile gets that exact path; a directory that
  has since become a symlink stops granting anything until a fresh approval.
  A rule spelled non-canonically (a trailing slash, `.`, `..` or `//`) can
  never resolve to itself, so it is a parse error, not a rule kept and
  ignored — like any invalid rule it disables the project's durable approvals
  for the session until it is removed (no compatibility, 2026-11-20). Caches are not made
  writable by default: a sandboxed run could then plant code in an unpacked
  module that a later uncontained build executes. Only a plain directory is
  offered, judged both as spelled and as resolved. It must be absolute and
  below the filesystem root. Home and directories containing it are excluded.
  Home is also compared both ways, since the log reports real paths and `$HOME` may lead through a
  symlink. The rule permits no glob characters,
  nothing the permission layer treats as sensitive (`.git`, `.kloop`,
  credential directories), and not one the policy already decides (inside a
  writable root, where the refusal came from a protected subpath, or inside a
  denied path). The added root gets the usual protected subpaths, and every
  write deny still wins over it. Write allows are a union across roots, so a
  root containing another — a granted parent of the workspace, or a configured
  extra root above it — also carries the inner root's protected subpaths
  (`.git/hooks`, `.git/config`, `.kloop`) and their rename guards; without that
  the inner protections would be writable through the outer root. No session scope: a directory is about the
  project, and nothing is gained by asking again next session.

The gate puts remembered capabilities into the `Verdict` (`grants`), and the
executor widens the contained policy by them before the run, so a covered
command is neither asked nor re-run. The question itself checks again: a
consent given since the verdict — another sub-agent's session-wide network, a
project rule just written — answers it without asking. After a consent the command re-runs inside
the widened sandbox (`[Re-ran inside the sandbox with network access after user
approval; it had been denied (network): …]`); if that run is refused the other
capability, it is asked again, at most three widenings per call, after which a
refusal goes to the escalation. A declined or stopped widening keeps the
refusal and says the sandbox was not widened. Bypass widens without asking (since plan 285
an ordinary bypass call never runs contained in the first place).
Nested sandboxes, unclassified refusals, writes that cannot be offered and
anything left after the widenings still go to the full escalation below.

Escalation consent offers exactly two answers (plan 283): **once**, or **for this
project** — a `sandbox_escalate(<prefix> *)` rule at the granularity bash
approvals use, a two-word command prefix. There is no session scope: asking
again every session adds a question and no safety, and the session-wide
wildcard it used to offer was bypass by another name. There is no exact-text
memory either: the key was the whole command, which carries this run's own test
filter and `| tail -20`, so it never matched again. 可解析但两词前缀不描述命令本身的
调用（`timeout 600 cargo test`、`git -C ../lib status`）和带未知效果的包装器（`xargs -I`、
`time -o`，含嵌套形式）只能允许一次；前者仍能被已有的精确升级规则认领，不写新的。
普通沙箱内批准是另一种同意。固定文件输出还必须逐个匹配 `sandbox_escalate_write(<glob>)`。升级与普通
审批一样只记有效果的段：只读段（含 `cd`、`| tail -20`、`| grep`）既不进键也不参与匹配
（plan 283）——沙箱限制的是写和网络，敏感读取由解析结果硬拦截，`cd` 本身没有效果、
相对写入目标另行解析。于是 `cd <dir> && make check 2>&1 | tail -80` 由
`sandbox_escalate(make check *)` 覆盖，询问提议的也是这条，不再退成逐字记忆或写下
`sandbox_escalate(cd <dir> *)`；只剩写入的命令（`echo x > /elsewhere/f`）由写入规则单独
覆盖。以“不论参数都只读”的命令（`cd`、`echo`、`cat`……）开头的 `sandbox_escalate` 规则因此永远命不中，
解析时直接判非法；早先写下的这类规则会让整份项目权限文件判为无效，本会话的项目授权停用并提示，删掉即可
（2026-11-20 用户定：不考虑兼容，不保留读取旧规则的代码）。只读与否看参数的命令（`sed -n`、`find`）不在此列。普通 `bash_write` 与升级写入规则不能互相替代。`p` 的持久化失败仍放行这一次，并和普通权限门一样报告规则没有保存。
A remembered **per-command** rule is consulted **before** the sandboxed attempt,
not after it fails: the command runs uncontained from the start and the result
says so (`[Ran without the sandbox: a remembered sandbox_escalate rule …]`).
The gate makes that decision once, in its `Verdict`; execution reads `Escalated`
and skips the sandbox, so it cannot disagree with the layer that auto-allowed
the call.
Consulting it only at the denial would save the question but still pay for the
contained run — which is the expensive half, the one that compiles the test
binary and binds the port before finding out it may not. It is deliberately not
a `bash(...)` rule: *may run* and *may run uncontained* are different
permissions, so neither form matches the other's check.

Opaque scripts (an assignment, a substitution) cannot be keyed on at all, so
leaving the sandbox for one is allowed once at a time. They used to get a
session-wide wildcard — every escalation for the rest of the session — for a
review's probe scripts, whose real need was the network; that is now a
capability the session can grant (above), which keeps the writes contained. The
prompt says what a yes means: the command runs with full access to the user's
files and network, including any code it builds or executes. A parseable
command whose memory cannot be expressed safely — a write whose parent scope is
`/`, glob characters, an unwritable rule token — likewise offers only `Once`.
Without the per-command rule, a test suite that binds a local port re-asked on
every run — one measured review spent 20 minutes of its 63 on escalation
round-trips, against 1 minute for the same review without them.

字面正文例外使用独立的执行上下文，不能用 `trust_sandboxed` 或免审批 bool 代替实际保护。
关闭自动放行但保留沙箱时仍可通过敏感门，随后按 opaque 规则审批。保护要求由权限门在
产出 `Verdict` 时算一次；前景、背景和直接前景执行器（包括 scheduler）只读
`Protection::Required`，在第一次不带沙箱的启动前拒绝，拒绝后的分支只提示保护要求、
不提供升级。已有逐命令升级记忆若会把这条调用带出沙箱，门在判定 `Escalated` 时就直接
硬拒绝（这类正文都是 heredoc，解析为 opaque，没有任何升级记忆能记住它，所以这一支是
防御）；保护要求由拒绝后的分支优先处理。沙箱失败也不询问或自动
脱沙箱重跑。无策略、平台不支持或缺少必要读写拒绝均保持拒绝，旧升级同意不能覆盖该要求。未依赖这次正文例外的调用保持
现有升级行为。

Otherwise escalation is per call — the next command is sandboxed again —
and the command already cleared the permission gate (deny rules and safety
checks sit above the sandbox), so escalation asks only about removing
containment.

```toml
[sandbox]
enabled = true            # default; false turns the sandbox off
allow_network = false     # default; true appends the network allow rules
writable_roots = []       # extra writable directories
trust_sandboxed = true    # default; false = ask first, then run sandboxed
writable_cache = true     # default; false = do not grant the platform user cache dir
```

`enabled = false` is the whole off switch; no environment variable overrides
it. Linux currently has no OS filesystem/network sandbox and runs Bash without
that containment, while the permission gate and Unix process-group ownership
remain active. Native Windows also has no restricted-token/AppContainer
filesystem/network sandbox, but every model-controlled Bash or PowerShell
process is still assigned to a mandatory Job Object before user code runs;
`[sandbox]` never disables process-tree ownership. A missing
`sandbox-run_program` on macOS warns and falls back to the permission gate plus
process group. Sandboxed processes see `KLOOP_SANDBOX=seatbelt` (and
`KLOOP_SANDBOX_NETWORK_DISABLED=1`) as detection hints. kloop's own tests use it:
seatbelt cannot nest (an outer profile with any restriction makes the inner
`sandbox_apply` fail), so every test that really runs `sandbox-exec` skips itself
inside kloop's sandbox and everything else runs there as usual. That is
kloop-core's real-seatbelt tests and the PTY scenario whose child kloop runs a
real Bash call; the integration tests carry their own copy of the check, since
kloop-core's helper is test-only and out of their reach. A full run must not
skip them: `make test`/`make check` first try to nest `sandbox-exec` and fail at
once with the real denial line if they cannot — which is what the escalation
classifier needs to see — and set `KLOOP_REQUIRE_SEATBELT_TESTS=1`, which turns
the skip off (plan 283). An empty value, `0` or `false` counts as unset, since
that is how people and models read `=0`. `--mock` never
sandboxes.
