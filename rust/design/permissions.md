# kloop 设计：工作区信任与权限

> 2026-12-08 从 `rust/DESIGN.md` 原样拆出，没有删改；索引与拆分说明见 `../DESIGN.md`。文中「above」「below」
> 指向的一节可能在另一个文件里，按索引里的节名找。

## Workspace trust

Before any front-end reads the working directory, an interactive launch asks
once per project whether this directory is trusted (`crates/cli/src/trust.rs`,
plan 193): a raw-mode two-option list — `No, exit` / `Yes, I trust this
directory` — with the exit preselected, so a stray Enter is the safe answer.
Arrow keys move, Enter settles, and Esc / Ctrl+C / an unreadable terminal all
mean exit. A terminal that will not go raw falls back to a one-line read with
the same default. Answering no exits with status 0.

**The answer is the project's own directory** under the private state root,
`~/.kloop/projects/v1/<ProjectId>/`: nothing but kloop creates it, so its
existence means this machine's owner has already run here — whether it holds a
grant record, transcripts, or durable approvals. That is what keeps the
question a one-time event instead of something every project predating it would
meet, and it is why answering yes writes the partition's own label
(`project.json`) with `granted_at` in it: creating the directory is the point,
and the record is what a human finds later when they wonder where the grant
came from. No reader acts on that record — the anchor beside it is read back
(for cross-project listings), the grant is not — and the label is written once,
so an ordinary start leaves a file that already names its project alone, while a
repair of a damaged one carries the grant forward (plan 196). That is what lets
the grant and the anchor share one file with no lock between them. A label without `granted_at` is a project nobody was ever asked
about: a `--headless` or `--serve` run created it, and those are trusted by
whoever launched them. Revoking is deleting the directory. Trust is not a rule,
which is why it does not live in the rule table beside it.

The question exists because kloop's *policy* surface is closed to the
repository but its *instruction* surface is not. Permissions, hooks, MCP
servers and the sandbox come only from the one private `~/.kloop/config.toml`
(plan 46 deleted cwd config), so a hostile checkout cannot move the gate. It
can still steer the model: `AGENTS.md`, `.kloop/rules/*.md` and
`AGENTS.local.md` ride into the system prompt (those three names and no others
— there is no `CLAUDE.md` fallback in the discovery layer), the project's own
skills are model-activatable, and a skill body's `` !`cmd` `` inline really
executes. Since the contained-writes layer
below, an in-cwd file write does not stop for a human either.

Each interactive launch also prints a full-width rule before anything else, so
several kloop runs in one scrollback are told apart at a glance.

The answer is keyed by `ProjectId`, so a Git project is trusted once for every
subdirectory and linked worktree, and a plain directory is trusted as itself
(`WorkspaceIdentity::resolve` gives a directory-domain id when there is no Git
repository). A record that is missing, unreadable, unparseable, version-bumped
or stamped with another project reads as untrusted and the question comes back.
When the identity itself is unavailable (a broken Git probe), the question is
asked every time and the prompt says the answer cannot be remembered.

`--headless` and `--serve` never ask: they are started by something that
already made that call, and whoever launches them owns it. `--mock` is
hermetic and never touches the durable store, and a non-TTY stdin has nobody
behind it. Switching cwd mid-session through the worktree tool does not re-ask
— that call is a `[existing worktree]` hazard and is approved on its own.

## Permissions (Phase 2, third slice)

Every tool call passes a layered gate before executing
(`crates/core/src/permissions.rs`), shaped after claude-code's permission
pipeline, with the bash analysis ported from codex's `shell-command` crate:

```
global deny → sensitive-read/write hard block → plan-mode read-only gate → bypass →
safety checks → global ask → session scheduler controls → sandbox auto-allow →
read-only self-verdict → contained writes → project allow → WorkspaceId-scoped session
cache → ask the user
```

`permissions.rs` 保留公开类型、门面和完整 `impl Permissions`；管线与审批、升级、
模式切换的顺序集中在同一处。`permissions/rule.rs` 负责规则语法与 allow/deny/ask
的匹配，`policy.rs` 持有全局约束、项目策略与工作区会话状态，`facts.rs` 采集调用的
shell、路径和危险特征，`argv_roles.rs` 持有各命令的参数角色表，`describe.rs`
构造审批记忆载荷与展示文案，`verdict.rs` 定义门交出的执行约定。规则匹配读取
调用事实，项目策略复用规则匹配；事实模块不依赖 `Permissions`。所有原有公开路径
由父模块保留，内部状态与帮助项仅向实际调用者开放。

**只读判定的第二个来源**（plan 303）：外部 source 工具默认不因自己的声明免问。MCP
目录把服务器声明的 `readOnlyHint`/`destructiveHint`/`openWorldHint` 作为
`SourceApproval` 交给门：标注只用于审批卡提示；只有服务器配置了
`trust_readonly_hint = true`、工具声明 `readOnlyHint: true` 且没有声明
`destructiveHint: true` 时，`CallFacts::trusted_readonly` 才让第 9 层只读自判回答这次
调用。deny 规则、敏感路径、hazard、显式 ask 与 plan 模式仍在它之前判定：plan 模式只认
kloop 自己判定的只读集合；标注冲突时继续按普通外部工具的权限规则判定。
审批读取的是分发时冻结的来源槽位与版本，不按名称重新解析来源；标准化的全名可能被多台
服务器拼成同一个，重新解析会把别家的标注借给这次调用。取标注时若发现版本过期，
调用在进入权限门前报错，避免为已失效的调用询问或保存授权。执行在审批等待之后仍复核同一个版本。

**门判定一次，执行照单执行**（plan 266）。分发入口把一条 bash 命令解析一次
（`BashFacts`，随调用下传），并发分批、权限门和执行读同一份事实；门对每一次放行
同时产出一份 `Verdict`：进不进沙箱（`Contained`/`Escalated`/`None`）、是否依赖沙箱
保护字面正文（`Required`/`Clear`/`Unchecked`），以及审批带回的提示。执行层不再自己
判断升级记忆或保护要求：`Escalated` 就是跳过沙箱内的尝试，`Contained` 就是用
workspace 策略，`Protection::Required` 在第一次不带沙箱的启动前拒绝。后台 bash 没有
拒绝后重跑的循环，门的 `Verdict` 对它是 `Contained`。

**deny 始终优先于 allow 与 bypass**。`bypass` 是用户显式选择的免审批模式：
危险命令、仓库内部写入的确认、显式 ask 规则、复杂 shell 脚本和主动脱沙箱都不再弹权限审批。
普通调用仍使用已配置的 OS 沙箱；只有调用主动脱沙箱或失败后升级才脱离沙箱。
Credential-bearing/read-sensitive
paths are an even earlier hard boundary: `read_file` refuses them, grep/glob filter
them before reading, and Bash checks literal plus canonical paths before
sandbox/read-only/bypass. 名字只有一份（`permissions/sensitive.rs`）：凭据目录
（`.ssh`、`.gnupg`、`.aws`）、kloop 目录名 `.kloop`、rc 文件与 `.env*` 的判定同时供路径检查、
Bash 原文扫描、递归搜索、glob 拼写与沙箱凭据根使用。
已识别的凭据与 agent state 写入同样在审批之前硬拒绝，覆盖原生文件工具、重定向和
角色表中的输出；保留字面、规范路径及未知词中的已知敏感分量。已定位但词值未知的
写目标也硬拒绝；仅因执行未建模而保留的未知写效果仍用于显式 deny/ask，
不据此宣称完整文件隔离；实际沙箱的保护范围另行核验。
`.kloop` 的读取分两种（plan 271）。凭据、OAuth token 与所有项目的转录只在私有状态根
`~/.kloop`；项目里的 `.kloop/` 只放 worktree 与 rules、skills、commands，没有秘密。读取时
**能证明**不是私有状态根的 `.kloop` 整个放行（里面的凭据名、嵌套的 `.kloop` 照旧再判）；
`~/.kloop` 和证明不了的一律按名字硬拦，只豁免溢出文件与 worktree。证明的条件：拼写的落点
可信——原生工具解析出的物理路径；或 Bash 只读命令里的绝对拼写，cwd 已知时也包括相对
拼写（会写或未知的命令、`git` 可能自带 `-C`、`bwrap --bind` 一类换目录换根的选项，不算）；
拼写里没有 `..`（词法归一化会先消掉它，可能跨过符号链接；Bash 拼写另按物理落点再判一次，
只会多拦）；Windows 上有根无盘符的 Git Bash `/c/…` 不算——并且目录真实存在、与
`~/.kloop` 不是同一个文件（按 dev+inode 比，firmlink、bind mount 也认得出）。glob 分量能
拼出 `.kloop` 时看父目录下的 `.kloop`。`~/.kloop` 里不开放任何条目：任何能读的目录都会
变成跳板——`cd ~/.kloop/skills && cat ../config.toml`、`ln -s` 再走 `..`——之后的拼写里
不再出现 `.kloop`，按名字永远拦不住。写入不分位置，只豁免 worktree；Bash 里会写的命令
本就不定位，`cp x .kloop/rules/` 在读取门就按名字硬拦。原文扫描按名字认 `~/.kloop` 与
`/.kloop/`，逐 token 中和 worktree；只读命令里已证明落在项目 `.kloop` 的词（含读重定向）
按字节范围抹掉后再扫；数据与输出角色不能删除敏感目录的原文证据。
迭代记录：首版只认私有状态根、证明的方向反了（证明不了就放行）；第二版按 `.kloop` 下
第一层条目判，留下了 `~/.kloop` 里的跳板。两版都在审查中被具体输入推翻，见 plan 271。
Bash 的判定按“访问方式 × 路径类别”两轴：`.git` 是仓库
内部，元数据访问（`ls`、`stat`、`du`、`tree`、`find` 的 stat/列目录）不算
读取，只有内容访问（`cat`、`grep`、`sed`、解释器等；未识别命令默认按内容访问）
才硬拦；`~/.kloop`（及证明不了不是它的 `.kloop`）、`.ssh`、`.gnupg`、`.aws`、`.env*`
和 rc 文件是凭据或 agent state，元数据访问也硬拦。元数据判定按命令的真实选项解析：du 的 `-X`/
`--exclude-from`/`--files0-from` 无论独立、组合（`-sX`）还是附着（`-XFILE`）
都算打开文件；tree 的 `-o`/`--outfile` 和 find 的 `-fprint*`/`-fprintf`/`-fls`
是输出文件，进入写入规则；凭据和 agent state 输出硬拒绝，仓库内部输出逐次确认，
不算内容读取。tree 的 `-R` 会在每层生成
`00Tree.html`，仍作为未建模执行形状保守检查。tree 的
`--fromfile`/`--fromtabfile`/`--gitignore`/`--gitfile`/`--infofile`/`--hintro`/
`--houtro` 读文件，find 的 `-files0-from` 读文件，按内容访问处理。这些
开关只按实际作为选项消费的位置计算：被 `-I`/`-P` 等操作数吃掉的 token
（`-I -old*`、`-I --gitignore`）是模式，`--` 之后同样不再当选项。tree 的未知
选项（长或短）一律不计为只读调用：未知长选项可能带操作数并吞掉后面的 `--`，
把 `-o` 重新暴露成写入开关。
`find`/`grep`/`rg`/`du`/`tree` 参数按角色检查：完整识别参数语法和访问方向时，
匹配谓词与字面量参数（`-name`/`-path`、`-g`/`--glob`、`--exclude`、`-I` 等）
才免于被当作读取目标；支持 find 的括号、否定、与/或、隐式与和多个模式，以及
grep/rg 的 `-e`/`--regexp` 与 `-f`/`--file` 两种模式来源。搜索根（含 BSD `-f`）、
模式文件（`-f`/`--file`）、`--ignore-file`、`--exclude-from`、`--files0-from`、
`-newer`/`-samefile` 的参考文件等仍走原文与规范路径检查。`tree --fromfile` 是
无参数开关，启用后所有位置参数仍作为输入路径检查，不消耗其后的选项或 `--`。
附着在 `--opt=value` 或 `-Xvalue` 里的值按命令支持的语法与角色处理；tree 的
`-L<n>` 只消费开头的十进制数字，其后只认可已知无参开关（如 `-L2a`、`-L2h`、
`-L2U`）；后缀含带操作数的选项或未知字符时，整条调用退回逐参数检查。其它带
操作数的短选项若后面仍有字符也退回全查，避免把 `-Ia` 误当成附着模式。
`echo`/`printf` 的参数只是文本，
不参与路径检查。未知命令、缺参、不完整表达式或未建模的执行/写入动作退回逐参数检查；
元数据命令的未知选项逐值按元数据路径检查，其他未知选项按内容访问保守处理；
未知命令的选项词里 `--name=value` 同时检查整词与 `=` 后的值（`--` 可能是前一个选项
的值，不当作选项终止符），`-Xvalue` 与 `-X=value` 分不清选项名与附着值，维持跳过；
普通词里的 `=` 和转义后的 `\=` 都是文件名的一部分，只按整词检查。
`grep`/`rg` 带执行效果的形式不消费角色豁免；`sed`/`awk`/解释器的程序文本继续整体扫描。
Bash 原文的敏感目录 needle 仍优先，数据与输出词也保留；对边界明确、带引用
分隔符的 `cat` heredoc 写固定文件，可只跳过
正文中已确认由实际 macOS 策略保护的 home 凭据路径。每处命中都要落在当前 home 的
`.ssh`、`.aws` 或 `.gnupg` 根内，并核对原文与规范路径的读写拒绝、根自身的符号链接
和读取 carve-out；`..`、相对路径、其它用户路径、保护外 needle 与覆盖不明都保留拒绝。
不解析 Rust/Python 字符串、不推算生成程序的文件访问；后续代码的边界由相同 OS 策略承担。
无沙箱和未支持平台保持原文保守扫描，`.kloop`、`.git`、rc 文件与 `.env*` 不属于该例外。
递归搜索（`grep -r`/`rg --hidden` 一类）按命令自己的选项簇判定是否真的递归：grep 的
`-rn`/`-Rl`/`-d recurse`/`--directories=recurse` 与 rg 的 `-uu`/`-.`/`--unrestricted`/
`--hidden` 都算；夹了未收录选项、选项簇解析失败时，仍按同一组拼写复核（`rg --no-config
-.` 不会因为多一个选项丢掉递归证据）。搜索根只取位置参数：`-f patterns.txt` 是模式来源
而不是根（`rg -uu -f patterns.txt` 仍然搜 cwd）；没有路径参数才在 cwd 下递归，明确给了
普通文件就只读那个文件，不能拿 cwd 顶替。根自身或祖先落在敏感目录下、根把私有状态根
`~/.kloop` 包在里面（子项只看一层，`grep -r … /Users` 靠这一条），或根的直接子项里出现
凭据名字（含 `.env*`）就硬拦。直接子项是 `.kloop` 时按上面的证明判：项目的（用过
worktree 的仓库根上的 `grep -rn`）放行，证明不了的拦。`.git` 不在这份递归名单里：否则
任何仓库内的 `grep -r` 都要被拦，而 `.git` 的内容访问由路径参数判定覆盖。根按会话 cwd
解析，`cd` 之后的相对或隐式根不重新定位：这类调用不再按只读放行，manual 下降为询问；
整条分析降为 opaque，混合脚本里也不能借 allow 规则跳过这一段；绝对根不受影响。
未展开的 glob 拼写不访问文件系统：以 `.` 开头且含 `*`/`?`/`[`/`{` 的分量，与名单里的
名字（含 `.env*` 这一族）**真的存在交集**才按敏感处理——`.en?`、`.gi?`、`.s*`、`.e*`
拦，长度不够的 `.??`、字符类排除 `n` 的 `.e[ab]*`、拼不出名字的 `.c*`，以及 shell 的
glob 本就不匹配点开头名字的 `*.env` 照旧放行；交集按模式自动机吃前缀判定，不再只看
字面前缀。字符类按 glob 语义解析（否定类 `[!]]` 的第一个 `]` 是成员），花括号/转义这类
未建模语法仍保留字面前缀的排除判断（`.c{ache,onfig}` 放行）。引用不会让模式变成字面量：
还原后的拼写仍按 glob 判定（`cat ".en?"` 也拦），宁可多拦一次也不放过拼写上的交集。
读取侧与写入侧共用词求值：`cat < .en?` 和 `cat .en?` 一样被拦；`echo`/`printf` 的参数
即使含动态词（`echo "$PWD/.env"`）仍是文本。`shell/word.rs` 从语法树保留有序词片段：
字面文本、home、完整变量名、模式与未知展开，各自带未引用/单引号/双引号状态。
权限层只消费统一求值的 `Resolved` / `Partial` / `Unknown`，不再解析源文本或猜前缀。
`~` 只在词首未引用时展开；`$HOME`/`${HOME}` 按变量节点展开，与前后空引用或后缀引用无关
（`""$HOME/.bashrc`、`$HOME/'.bashrc'` 同为 home 内 rc 文件）。拼接按字符串语义：
`"$HOME.bashrc"` 是 home 名字后接 `.bashrc` 的兄弟文件；`$HOMEBREW_PREFIX` 是另一变量。
双引号里的 `'` 保留在文件名中；单引号、转义后的 `$` 和被引用的 `~` 不展开。
求值不执行 shell、不展开目录、不模拟参数运算或命令替换，也不猜 `~user` 的账户目录。
只有回放到实际工具 shell 的 `HOME` 参与 home 展开；登录环境无法回放、缺少 `HOME` 或
使用未知分词规则时保留未知，不猜 kloop 主进程的 home。脚本含变量赋值、函数、算术或
未建模的环境修改时同样不推算；嵌套 `-c` 继承不确定性，登录或交互 shell（`-l`、`-i`、
`--login`）读的启动文件也不可当成已知环境，`-e`、`-u`、`-o pipefail` 等选项不影响这一点。
未引用变量可能分词/glob 时同样保留为 `Partial`。未知片段带不可成为真实文件名的占位，不用它查询规范落点；已知敏感分量仍参与风险判断。

写效果区分已知路径、已定位但落点未决的目标、以及仅知执行可能写入的未建模效果；
cwd 会变化的相对目标也保留，不能因解析失败从 deny/ask 输入中消失。
`>&word` 的 word 不是纯数字描述符也不是 `-` 时写文件（与 `&>word` 相同），计入写目标；
写重定向的目标是动态词时按未决写入硬拒绝。裸 `=cmd` 的读写重定向和文件参数共用同一份
落点判定（见下文）；字面路径照常检查敏感分量。
`>&2`、`<&2` 仍是描述符复制，`>&-` 保持保守的未知效果。
已定位的重定向或命令输出目标词值未知时，不能排除凭据或 agent state，按写入风险
硬拒绝；不把输出伪装成敏感读取。目标词值已知、仅 cwd 未知时继续按拼写检查敏感分量，
沿用原审批，不扩大成硬拒绝。解析错误或达到界限时仍保留未建模的未知写效果，
不单凭执行不透明新增硬拒绝。已知目标按字面与规范路径匹配；未决目标与未建模效果
无法证明与显式 `bash_write` deny/ask 不相交，保守命中这些规则，deny 仍优先于硬拒绝。
局部求值结果只用于风险收紧，不能授予文件范围 allow、只读、并发或前缀记忆。
`/dev/null`、`/dev/stdout`、`/dev/stderr`、`/dev/tty` 是纯流设备，不当作敏感目标。

The macOS sandbox denies model-shell reads and writes across the private `~/.kloop`
state tree, including `config.toml`, `mcp-oauth.json`, and
`projects/v1/<ProjectId>/permissions.json` plus its lock, even through symlinks.
CLI 同时为当前 home 的 `.ssh`、`.aws`、`.gnupg` 添加递归读写拒绝（名单与权限判定同源），保留字面与
规范名字；不存在的叶子也解析最近存在祖先，不读取凭据内容。配对的拒写阻止移动凭据文件或
根本身；Seatbelt 还对拒写路径的祖先目录条目添加 literal `file-write-unlink` 拒绝，防止把
整个父目录改名后再读取。它不把祖先子树变为只读，普通兄弟文件仍可编辑。
Private-store directory and leaf checks also reject open permissions, symlinks,
and non-regular entries. Provider/search key env vars are removed from model
shell children.
The direct file tools bind canonical descriptors to their permission facts; this
is stronger than a pathname-only check. Unsandboxed Bash remains a policy check,
not a filesystem transaction: a hostile same-UID process can race a checked
pathname before the child opens it. Use the OS sandbox for adversarial process
containment.

The sandbox auto-allow layer is the sandbox/approval coupling — see OS sandbox
below: a bash call the OS sandbox will contain skips everything beneath this
layer, while deny rules, sensitive reads, safety checks and explicit ask rules
keep their say (the ask-rule half is deliberately stricter than cc's
autoAllowBashIfSandboxed). The model has no way to opt a call out of the sandbox
(plan 283 removed `disable_sandbox`); only a remembered escalation runs a call
uncontained, and the layer credits it the same way.

**Bash 严格授权与局部风险共用真实语法树**（`crates/core/src/shell.rs`、`shell/facts.rs`、`shell/word.rs`，
tree-sitter-bash）。一次解析保留命令的严格字面/未知参数、词结构与位置、重定向方向/fd/词目标、
heredoc 正文范围/引用状态/消费命令、管道/替换/复合结构与 cwd 是否未知，以及不完整证据。
反斜杠换行导致的相邻 AST 词按连续源范围合并，严格授权保持 opaque。
严格 argv 按词求值解码引号与转义，只接受固定字面与裸 `~`；裸 glob（`* ? [ {`）、变量、
命令替换、`~user` 和 zsh 的 `=cmd` 一律 opaque。风险事实按 syntax 只在命令位置（含包装器
之后）取第一个裸 `=` 后的命令名用于包装器/解释器识别。`==cmd` 也只消费一个 `=`，查找名为
`=cmd` 的命令。文件参数按 argv 下标关联词结构，彼此独立
保留引用和转义。实际启动的是 POSIX sh/Bash 或 Git Bash 时，顶层的 `=cmd` 文件路径按字面检查。
zsh、未声明 shell 的权限入口及嵌套 `-c` 脚本按可能进行 EQUALS 展开处理。xargs 直接改写 argv
时沿用原词所在脚本的 shell 上下文。若裸 `=cmd` 位于读写文件
参数或重定向目标，PATH 落点未决，按对应的敏感读写判定硬拒。引用或转义的 `=` 及已识别的文本
参数按原有规则处理。deny 和危险判定同时看展开视图与按原拼写的视图，保留字面命令名与参数。
动态参数不能删除后重新对齐角色。遇到 `cd` 不推算新 cwd，相对输出不生成路径授权；
`cd` 之后的相对或隐式递归搜索根不判只读（降为询问），绝对根不受影响；
已知敏感类别仍参与风险判断。支持的 `-c` 包裹有界递归，未知 wrapper 选项保持 opaque。
解析错误、缺失节点、超过 1 MiB、20,000 个节点或 128 层语法树、递归超限时不给正文例外或完整授权。
普通字面命令可由 `&&` / `||` / `;` / `|` / 换行连接，`bash -c "…"` 递归解包。
固定输出重定向（`>` / `>>` / `>|` / `&>` / `&>>`，以及目标为固定非数字、非 `-` 词的 `>&`）
进入 `WithWrites`，同时保留全部 argv 和每个输出目标，不把写入藏进命令参数或丢掉。
复合脚本的目标要求绝对路径；
单命令可用相对目标，多命令相对目标仍 opaque，避免把运行中变化的 cwd 当成工具初始 cwd。
文件范围授权目前限 Unix；Windows Git Bash 的 POSIX/原生路径映射未建模，权限层仍把文件输出
视为 opaque，不用原生 cwd 猜它的目标。
只有 `echo` 参数中的 `$?` / `${?}` 作为纯数据展开，以稳定占位符参与分析，执行仍使用原文。
命令名、重定向目标和其它命令参数不获此例外。输入重定向、heredoc、动态目标、子 shell、
命令/进程替换、其它展开、变量赋值与控制流仍 opaque：manual 下不能靠解析或 allow 规则
放行，只能由沙箱、逐字会话同意或本次审批决定；bypass 跳过审批，前置硬限制仍生效。
局部命令、输入和固定输出即使在 opaque 脚本内也继续参与 deny、ask、敏感读取和危险判断。
部分命令的 deny 前缀只看第一个未知词之前的连续字面词；完整命令才可匹配无通配的精确规则。
含未决读取的调用（plan 284 起不再整条硬拒）另按可能命中判定：未知词可能展开成任意个词
（含零个），已知前缀（按 syntax 视图求值，每层包装器视图各算一次）与规则在公共长度上一致
即算命中——`git $X push` 命中 `bash(git push *)`，`git status "$X"` 不命中；无通配的精确
规则还要求已知前缀不长于规则。原本就放行的调用（`rm "$f"`）不走这条，不新增拒绝。
未决读取与字面正文的凭据保护是两个独立事实，同一条命令可以同时带着两者：前者决定
deny/ask 是否按可能命中，后者决定能否离开沙箱，任一个都不能被另一个覆盖。
这些证据始终不能进入 allow、只读、并发、项目持久化或前缀记忆。
正文例外首批只认无文件参数的 `cat`（或 `/bin/cat`、`/usr/bin/cat`），一个默认 stdin
heredoc 加一个默认 stdout 的 `>` 固定文件输出；支持完整单/双引号、反斜杠分隔符和 `<<-`。
直接给解释器、管道/替换/未知复合结构、多 heredoc、非标准 fd 或附加重定向均不获例外。
同一行藏在 heredoc 节点内的可执行兄弟也不获例外。只屏蔽认可的正文范围，执行原文完整保留。
heredoc 调用仍 opaque：不只读、不并发，普通批准最多逐字记住工作区会话，不生成项目或升级前缀。
`2>&1` / `>&2` / `…>/dev/null` 等纯流重定向继续不增加文件效果。
`WithWrites` 永远不是只读调用，也不能并发批处理；已识别 argv 继续经过 deny、危险命令
和敏感读写检查；已识别的凭据与 agent state 输出硬拒绝，仓库内部与非流 `/dev` 目标
在 manual 下强制逐次确认
（`/dev/null`、`/dev/stdout`、`/dev/stderr`、`/dev/tty` 是纯流设备，不在此列）。
只读分类器同时检查命令选项：`find -delete`、`rg --pre`、`git -C` / `--git-dir` /
`log --output`、`base64 -o`、`file -C`/`--compile`（含 getopt_long 无歧义缩写）都不算只读；`uniq` 只在不超过一个
操作数时只读（第二个操作数是输出；第一个操作数之后的 `-x` 按 POSIXLY_CORRECT 也算文件名，默认模式仍按选项消费其值并保留
后面的字面输出路径，未知选项或选项缺值时保留保守写目标；长选项按无歧义缩写解析），`sed` 只认 `sed -n Np [FILE]` 且第四词不得以 `-`
开头（GNU sed 会重排选项，`-e`/`-f` 会把脚本挪到那里）。
独立的危险分类器在 manual 下强制确认，即使命中了 allow 规则；bypass 跳过这层。
包装器（`sudo`、`doas`、`env`、`timeout`、`nice`、`xargs`、zsh 的 `noglob`/`nocorrect`/`-` 等）的统一分析同时返回剥离后的
argv、每层已定位包装器、环境/cwd 不确定性、参数替换串及其作用的 argv、包装器自带
未知写入与选项语法是否完整。完整只表示能定位被包命令，不保证没有未知效果。
`doas` 与 `sudo` 一样重置环境，`-u`/`-C` 取操作数，`-s` 让 cwd 未知；
zsh 预命令修饰符没有选项，只剥一层，不参与 allow 与只读判定。
`env -S` / `--split-string` 把一个词拆成整条命令行，被包命令不在任何单个参数里，按未知
执行体处理：`env -S 'cat .env'` 此前绕过敏感读取硬拒绝（plan 272）。附着值（`-S'…'`）、
GNU 接受的无歧义长选项缩写（`--s=…`）与短选项簇都算；簇里带操作数的字母（`u`、`C`、`P`、
`a`）之后整簇是它的值，所以 `-uSSH_AUTH_SOCK` 仍是普通的取消变量。遇到未知选项时分不清
后面哪个词是选项，其后任何位置出现 split-string 都按未知执行体处理（`env --debug -S …`），
被包命令自己的 `-S` 也会被算进去。代价是 `env -S 'ls -la'` 这类良性写法也被拒。`env` 的
短选项按 getopt 读簇（`-iuNAME`、`-iu NAME`、`-iv`、BSD 的 `-P altpath`），能定位被包命令；
`-a` / `--argv0` 改写 argv[0]，`-bash` 这样的值让 shell 按登录 shell 读启动文件，所以与 `-C`
一样让嵌套分析的 HOME 和 cwd 未知。`exec [-cl] [-a name]` 与 `builtin` 同样按包装器剥离：
`exec sh -c 'cat .env'` 执行的正文与直接写 `sh -c` 相同，此前因 `exec` 未建模而无人分析，
敏感读取与危险命令审批都会漏（plan 281）；`-l`、`-a` 让 HOME 与 cwd 未知，`-c` 让环境未知。
bash 的 `builtin` 接受一个 `--` 结束选项，`builtin -- exec sh -c …` 照常执行，剥离时一并去掉。其余未知选项仍做近似剥离。包装器无法定位时（未知选项、`sudo -R` 这类未建模的带值选项），
近似剩余部分里只要有可能进入 `-c` 模式的 `sh`/`bash`/`zsh`，就按未知执行体处理：完整路径
会递归分析的正文，不完整路径此前直接跳过，`sudo -X sh -c 'cat .env'` 因而在 bypass 下放行
（plan 272）。不进入 `-c` 模式的写法（`env --debug ls`、`env --debug sh script.sh`）不受影响。
`command` 的执行形式同样剥离，`-v`/`-V` 查询形式不当作执行。包装器参数按词事实求值，
使用去除 shell 转义后的真实字节；单独的 `{}` 作为字面默认替换串处理。
`env NAME="$VALUE"` 中名称固定、值保持单个参数的赋值仍可继续定位；双引号中的命令
替换与 `$*` 同样是单值，其内部命令继续独立采集风险。未知名称、未引用的分词和 `$@`
这类多值展开不获此例外，赋值占位也不能用于推断 shell 正文。
每个包装器的带操作数选项按自己的语法消费（`xargs -I marker`、`timeout -s KILL`、
`time -o FILE`）；`xargs -I` 改写参数、`time -o` 自己写报告文件，都保留未知写效果。
替换串没有进入执行体时，仍采集内层字面 `-c` 脚本的命令和重定向；直接交给子命令的
替换词保留位置和已知前后缀，替换片段标为未知。若替换会改变中间包装器的命令/选项、
shell 的参数或 `-c` 正文，或后续动态参数无法排除替换，则整段执行体未知：替换还可能
注入引号、命令分隔符和重定向，不能把原脚本的词当成实际执行事实。动态词让包装器
控制或其内层命令定位失败时，即使尚未看到 `-I`，也生成未知执行体；
`xargs $OPTS …` 和 `env $OPTS xargs …` 不能靠字面前缀漏掉替换。未知执行体保守命中
`bash(...)` deny/ask，已知命令的未知参数按可能匹配判定；这套事实只进入风险判定。
字面值与替换后的未知片段共用参数角色表，角色保留内容读取、元数据访问、元数据写入
与输出文件的方向，独立于只读授权。Git commit 先消费全局选项再定位子命令；ls/stat
的格式值不是路径，tree 的 `-o`/`--outfile` 与 find 的 `-fprint*`/`-fprintf`/`-fls`
是输出，与重定向共用写入 deny/ask、凭据或 agent state 的硬拒绝以及仓库内部写确认。
目标被变量、命令替换或 xargs 改写成未知时，同样先于 bypass 与审批按写入风险拒绝。
角色不再屏蔽原文；未知语法继续逐参数保守检查。读取判定区分明确敏感、未决和未命中。
明确敏感（拼写或规范路径落在凭据/agent state，含未知片段里的已知敏感名）一律硬拒绝。
未决指未知值占据读取位置，或命令不在角色表里而参数含未知值；变量、命令替换、xargs 与
读重定向同等对待，一条未决不会让后面的明确敏感读取漏检。未决只在两种情况下硬拒绝
（plan 284）：执行体本身未知——命令名未知、包装器无法定位、动态 `-c` 正文或 xargs 替换
（`BashFacts::reliable` 为假）；或同一条命令原文里写出了凭据文件名（`.env*`、rc 文件，
按 shell 分隔符与 `/` 切词），未知目标很可能就是它。其余未决读取（`mysql -e "CREATE
DATABASE $DB"`、`gofmt -l "$f"`、`cat "$FOO"`）照普通命令走：沙箱内自动放行，由 OS 沙箱挡
凭据目录与 `~/.kloop`；无沙箱时未知参数证明不了只读，进入普通审批；bypass 直接执行，
plan 285 起也不进沙箱，没有运行时兜底。
接受的缺口：沙箱运行时不挡 `.env*` 与 rc 文件，跨调用把这些名字送进变量（上一条命令写进
文件、下一条读出来当路径）不再静态拦截。此前未决一律硬拒绝，报错说成“敏感路径”，
日常带变量的命令全被拦，模型连把变量改写成字面值都不试。
有限的字面 `for` 是一条例外：顶层脚本只有一个普通 `for`、列表是固定非选项值，
变量是普通小写标量名（允许数字与下划线，排除 shell 内建特殊参数），且语法和命令能排除
变量改写时，分析正文时把独立的 `"$var"` / `"${var}"` 按每个值各展开一份，再走与字面
写法相同的整套分析：包装器剥离、xargs 改写与嵌套 `-c` 正文递归照常进行，所以
`for s in 'cat .env'; do bash -c "$s"; done` 与 `bash -c 'cat .env'` 同样拒绝。
值个数 × 正文引用次数至多 64；嵌套脚本里的循环不展开，免得绑定值再作为脚本时逐层相乘。
裸命令只认已建模的不改父 shell 变量的命令，其它命令须为绝对可执行路径；未知命令不猜。
命令参数和读写重定向共用这些值，任一值命中敏感路径仍拒绝。赋值、read、eval、source、
printf 的变量输出、动态命令、嵌套循环与其它未建模语法都取消这项细化；未引用变量、
拼接词、动态列表和可能生成选项的值仍未知。因此逐项 `cargo test -- "$t"` 不再把固定
测试名误当未知路径，也不把测试程序的全部参数视为数据。严格分析仍为 opaque，原来的
未知词身份不产生只读、前缀或路径授权。危险判断与 deny/ask 规则都同时看展开后的字面
视图（`CommandFact::bound_risk_argv`）：包装器按字面剥离后，被包命令名或参数在未知词
视图里只是占位，`for w in shred; do env "$w" x; done` 曾在 manual 下不经确认放行（plan 272），
`for w in rm; do env "$w" -rf build; done` 曾在 bypass 下绕过 `bash(rm *)` deny（plan 282）；
任一视图命中即生效。allow 不消费这个视图。
双引号单值赋值只证明参数边界，不证明值安全：同一条命令里
`echo .env > list; env FOO="$(cat list)" sh -c 'cat "$FOO"'` 按凭据文件名硬拒绝；拆成两次
调用时第二条只是未决读取，按上文放行（plan 284 接受的缺口）。
单值赋值后只操作已知普通目标（如 touch notes.txt）仍允许。
路径参数中的凭据与 agent state 名称和元数据同样受保护：`touch`/`mkdir`/`chmod`、ls/stat 等
命令的已知敏感元数据目标硬拒绝，xargs 替换后的未知元数据目标因执行体未知仍硬拒绝，
变量给出的未知元数据目标（`ls -l "$DIR"`）按上文的未决读取处理；
已知普通目标照常允许。元数据操作不因此成为危险命令，元数据写入仍保留写入方向。
名称限制按路径角色生效：`echo .env`、`find . -name .env`、`git commit -m .env`、
`rg -e .env` 中的 `.env` 是明确的数据或模式，继续允许；敏感目录的原文保守检查仍保留。
`git commit -m` 的消息、`rg -e` 的模式、格式和权限值按数据处理。
整词未知的自由参数可能生成新选项，不能猜它只是模式；
已知 `--message=`/`-m` 等前缀与显式选项的值仍保留固定角色。已知 `rm` 不读取文件正文，
保持危险确认；直接 `echo`/`printf` 的替换参数仍是数据。参数可能被替换时，内层
home/cwd 也按未知处理；`xargs --process-slot-var=` 则向内层传播环境不确定性。
未知效果不能生成 allow、只读、并发或前缀授权。deny/危险前缀保留每层已定位的包装器
与实际命令，只有未知选项导致定位失败时才对剩余 argv 的每个起点各试一次；
参数替换由未知词事实承载，不能把
`echo command` 的数据当成包装器。allow 与只读判定不消费这套近似。
`env` 的赋值、`-u`/`--unset`、`-i`/`--ignore-environment` 以及 sudo 的
环境重置都会使内层 home 未知；带操作数的选项按包装器语法消费，嵌套链累积这些效果。
未知选项、缺失/动态的包装器操作数、动态命令名保留未知写效果，不能因剥离停在操作数上
就假装没有写入。字面前缀已包含被包命令名时，普通动态参数不会降低整段事实的可靠性，
也不会凭空增加未知写效果；调用仍 opaque，不据此扩大 allow、只读或正文豁免的范围。
完整 argv 与字面前缀共用后续脚本分析：动态 `-c` 脚本文本保留未知效果，字面脚本文本后
即使带动态位置参数，脚本里的命令与重定向仍须分析。
风险事实按 shell 自己的选项语法定位 `-c` 正文：sh/bash/zsh 都取选项结束后的第一个操作数，
越过无值短选项簇、簇尾 `o` 加下一个词（`-o 名字`、`-eo pipefail`）、`--` 与
`--login`/`--noprofile`/`--norc`/`--posix`，所以 `bash -e -c`、`bash -c -- …`、
`bash -euo pipefail -c` 的正文照样递归分析。三者语义不一致的形状不猜：`o` 后还有字符时
bash 取下一个词、zsh 取簇里余下的部分（`-oshwordsplit`），`-O` 只在 bash 取值。
这些与其它长选项等认不出的形状若可能进入 `-c` 模式，执行体按未知处理，硬拒绝无法排除的
敏感读取；不能把正文当普通参数逐个查路径。严格授权仍只认 `shell -c|-lc 脚本`。
这些环境修改只作用于被启动的命令，外层重定向与后续兄弟命令仍使用父环境。
规则匹配和上下文采集共用这份包装器知识，权限层不另列一份环境修改名单。
The danger classifier is a blocklist, so what it holds is chosen
by one rule rather than by how alarming a command looks: **the damage is
irreversible and git is not the way back** — `rm -rf`, `dd of=…`, `mkfs*`,
`shred`, and any of them behind `sudo`. `git clean -fdx` and `git reset --hard`
are deliberately absent: inside a repository those are the recovery path.
设备输出（`… > /dev/sda`）由固定输出路径检查强制确认；动态目标仍 opaque。
同一条标准也划出了一个例外（plan 286）：`rm` 的每个操作数都是不含变量、glob、花括号的字面
绝对路径，解析到真实落点后严格在 `/tmp` 或 `$TMPDIR` 之内，既不在工作区里，也不是工作区或某个临时根
的本身或祖先（工作区在临时目录里、`$TMPDIR` 嵌在 `/tmp` 下时，递归删上级目录会把它们一起删掉），也不是
敏感路径时，删的只是一次性的探针和日志，不算危险命令。临时根的祖先检查覆盖解析过程经过的目录项，
包括中间的符号链接、链接目标及 `..` 回退前的目录。删除其中任何一项都会中断该临时路径。
`$TMPDIR` 是 `/`、家目录或其祖先时不算临时目录；操作数后面再跟选项（BSD 与 GNU 语义不同）、
命令位置上出现 `sudo`/`doas`（提权）或 `xargs`（从 stdin 往后追加操作数，固定参数里的临时路径替追加的那些
作不了保；只看原命令和各包装器视图的第一个词，名叫 `xargs` 的临时文件不算）、循环绑定这些带未知值的视图，
都照旧确认。只在 Unix 上生效。

**Rules** are split by lifetime. Global `~/.kloop/config.toml` provides only
process-wide constraints:

```toml
[permissions]
deny = ["bash(git push *)", "read_file(**/*.pem)"]
ask = ["bash(cargo publish *)"]   # manual 下始终确认，即使项目已批准
```

Durable allow rules live instead in the user-private, per-project
`~/.kloop/projects/v1/<ProjectId>/permissions.json` store. Legacy
`[permissions].allow` fails startup with a secret-safe migration error: kloop
neither applies, silently ignores, rewrites, nor automatically migrates it.
Remove the legacy entry and approve again in each project.

项目权限文件加载失败时，本会话停用项目持久授权。加载失败包括权限位超过文件 0600 或
目录 0700、符号链接或其他非普通条目、JSON 无效、`revision` 为 0 和规则无效。警告以 `⚠ ` 开头
（`kloop_core::event::warning_note`），TUI 用黄色粗体预览 40 行，plain 和 headless
在 stderr 打印完整警告。直接复制警告中的 `kloop --check-permissions <project-id>`，
从任意工作目录读取该项目的完整报告。省略 ID 时按当前目录确定项目。没有记录过权限文件（项目目录或文件不存在；加载结果的 `revision` 为 0 只表示这一种情况，kloop 写下的文件从 1 起，手写的 0 按无效处理）时不报“有效”，而是说明没有记录：显式给出的 ID 以非零状态退出（多半是抄错了），当前目录的项目正常退出（只是还没记过授权）。两种调用都以只读方式
检查权限文件，无需启动会话或连接提供商。报告包含加载错误、文件路径和逐条修法。Unix 路径将家
目录缩成 `~/`，余下部分有白名单外的字符时用单引号包起来。其他平台显示原生路径。
JSON 诊断给出类别和行列。缺失或重复字段可显示模式定义的字段名，未知字段一律只显示
错误类别和行列。文件中的键和值可能包含密钥。

An invalid rule is reported by the loader itself, which has already read the
file safely: `InvalidRules` carries one fix per distinct reason, the entries
grouped (`remove entries 2–4, 7 of "allow": <why>`). The reasons name a known
tool and, for an escalation rule headed by a read-only command, that command's
name. The rule text can contain secrets from a command line. Any
other failure is looked at again by `private_store::inspect_private_file`,
which walks the loader's own path on unix — one directory handle per level,
`openat`/`statat` without following links, the file opened
`O_NOFOLLOW | O_NONBLOCK` and confirmed regular with `fstat`. It records modes
from opened handles and compares their identities with the initial observations.
A changed entry, symlink, unexpected type or inaccessible entry stops the walk.
The report identifies that entry and suppresses the collected mode fixes. Its fixes
are `run: chmod 700 <dir>` / `run: chmod 600 <file>` for each loose mode, the
entry to replace, and — when it reaches a regular file — the grouped rule
fixes too, so a loose mode and bad rules are reported in one go. Other
platforms use the loader's error. On Windows the error identifies the directory
where traversal failed, including a rejected junction. The generic edit-or-delete
suggestion is a fallback on Unix. On Windows it requires the loader to have read
invalid policy contents from a regular file. Deleting the policy forgets the
project's remembered approvals.

`tool_name` covers the whole tool; `bash(<tokens>)` matches one command's
leading argv tokens (trailing `*` = any remainder, no `*` = exact), applied
per segment — in a chain every segment must be read-only or allowed, while a
single denied segment poisons the whole chain; an *unparseable* script has no
rule form at all (see **Asking** below); `write_file(<glob>)` /
`edit_file(<glob>)` / `read_file(<glob>)` decide **allow** on the canonical
target only — an absolute glob against the canonical absolute path, a relative
glob against the canonical cwd-relative path, so a relative glob never reaches
outside the cwd — and `notebook_edit(<glob>)` likewise on `notebook_path`;
deny/ask still match the original spelling as well, so an alias cannot dodge a
rule. `**` globs are supported.

固定 Bash 输出还要求每个目标匹配 `bash_write(<glob>)`，单独的命令前缀或 whole-tool
`bash` 不覆盖重定向写入。普通审批同时记命令前缀与规范目标的父目录（如
`bash(make check *)` + `bash_write(/tmp/**)`；本机规范路径可能显示 `/private/tmp`）。
新写入 allow 只按规范路径或其 cwd 相对形式匹配，原路径别名不能带着日志目录授权越界；
相对 glob 只匹配 cwd 内的规范相对目标，绝对 glob 只匹配规范绝对目标。旧版保存的
`bash_write(**)` / `sandbox_escalate_write(**)` 因此也只覆盖 cwd 内，不再匹配外部绝对路径。
目标等于 cwd 本身（规范相对路径为空，如 `>` 后接 `.` / `./` / `logs/..`）时，
整组不生成命令前缀/目录记忆，也不提供 Project。只有非空相对目标的父目录为空
（如 `check.log`）时，才将新规则和会话键锚到规范 cwd，不生成裸通配范围或空目录键；
相对目标不能因缺少 parent 回退到 cwd 外。项目目录授权仍递归覆盖其子目录。
deny / ask 仍同时匹配原文与规范路径。
新写入 glob 保留目录名的前导空白。
目录含 glob 元字符或位于文件系统根时不自动生成
持久模式。会话缓存也同时包含命令与目录，换日志名、测试参数仍可复用，换目录或追加未批准
写入则重新询问；重启后由同一项目规则复核。

**File writes** get path safety：`.kloop`/`.ssh`/`.gnupg`/`.aws`、shell/git rc 文件与
`.env*` 的已识别写入硬拒绝，bypass、allow 与审批都不能覆盖。`.git` 写入在 manual 下
每次确认，allow 规则和目录内自动放行不能覆盖，bypass 下免审批。`.kloop` 下只有
`worktrees/` 豁免；项目 `.kloop` 读取放行，但写进 `rules/`、`skills/`、`commands/`
会引导以后的会话，仍按 agent state 硬拒绝。
目录外写入不享有 contained-writes 自动放行，仍可由 bypass 或对应批准放行。

**Asking**: `y` allows once. `a` allows for this session in the current
workspace; its cache is partitioned by `WorkspaceId`. Bash remembers a two-word
command prefix — approving `git commit` never covers `git rebase` — but only
when both words describe the command itself: a wrapper as the first word
(`timeout`/`env`/`nice`/`xargs`/`sudo`/…) or an option or assignment as the
second word makes the prefix describe one call's parameters, so those commands
are remembered **verbatim** instead (`timeout 600 cargo test` never covers
`timeout 600 git push`), for this session only and with `p` not offered. File
writes remember the canonical parent directory; a file at the cwd root anchors
to the canonical cwd, and a parent that is `/` or contains glob metacharacters
yields no memory at all. A bash script the parser cannot vouch for (a
dynamic/input redirect, a substitution, an assignment — `cat > probe.go <<'EOF'`
is the usual shape) has no prefix to key on and is instead remembered
**verbatim**, for this session only: that exact command text, and only that one.
`p` is not offered for it — the key is the whole command, so a stored copy could
only ever match a byte-identical re-run, and a real command carries this run's
own test filter and package list (measured on one project: 38 such rules on
disk, 0 hits between them). The prompt echoes `only this exact command text`
rather than reprinting the command already on screen. Running a command and
running it outside the sandbox are separate consents: neither `bash(...)` nor
the whole-tool `bash` rule covers an escalation, which needs a
`sandbox_escalate(...)` rule or a remembered escalation (OS sandbox below); and
a whole-tool `bash` allow vouches for no opaque script at all, since it was
written without anyone having read this one. Bash 的原文或规范路径
命中敏感读取时直接硬拦截，bypass 与会话批准都不能覆盖。Opaque *PowerShell* 不进入会话记忆：
manual 下每次询问或匹配 whole-tool allow；bypass 下直接放行。`p`
allows for the current `ProjectId` across sessions and linked
worktrees, persisting the suggested rule (for example `bash(cargo build *)`) to
`~/.kloop/projects/v1/<ProjectId>/permissions.json`. If persistence fails — or a
suggested rule cannot be parsed, in which case `p` is not offered — only the
current call runs and the UI says the grant was not saved. A
shared child in the same workspace sees its parent's cache; an isolated
worktree starts with an empty WorkspaceId partition, while the base partition
survives the transition. Sub-agents share the session mode/approver and project
policy.

**No stops the turn** (plan 216). `n` (Esc in the TUI) is "No, and tell kloop
what to do differently", and only an ended turn keeps that promise — it is
codex's `ReviewDecision::Abort`, whose row reads the same. The refused call gets
an `is_error` result saying the user stopped the turn to say what to do instead;
calls in the same batch that have not started do not run (`Not run: …`) —
including a contained write that would never have asked, since "stop" was said
about the batch and not about asking; calls already running finish; no further
round is sampled, and the turn ends `stopped`. A call has started once
`CallState::start` lets it through, after every gate and right before its
executor (plan 333): an approval already answered Yes does not count, so a No
elsewhere in the turn still keeps that call from running. For the same reason
the refused call, or a refused sandbox escalation, sets the stop before it waits
for its approval record to be written, not after. A sandbox escalation's re-run
is checked the same way ("Stopped elsewhere" in `sandbox.md`). Core keeps two refusals,
`Decision::Deny` (not this call, carry on) and `Decision::Stop`, because not
every refusal comes from a person who will speak next:

| source | answer |
|---|---|
| TUI No / Esc; plain `n`, any answer naming an unoffered scope, EOF | Stop |
| server `cancel`; unknown, missing or malformed reply; client gone | Stop |
| server `decline` | Deny |
| headless | Deny — nobody would speak next, so stopping would only fail the task |

The stop is a `CancellationToken` on `ToolCtx` next to `cancel`, meaning
something else: `cancel` interrupts now, `stop` lets the batch finish. It follows
the foreground turn tree — a foreground sub-agent and a foreground program's
calls share their caller's, so a No inside them ends the caller's turn too
(`run_agent` says the user stopped it) — while a background agent, a background
program and a workflow (always background) each carry their own: a No inside one
ends that execution alone, never the turn that started it. An approval still waiting in the
stopped tree, a skill's `` !`cmd` `` included, is withdrawn rather than asked: the wait races the token, the loser
is dropped, the reply channel closes, and the TUI drops closed prompts from its
queue on the next event. A sampled ending is classified only after the same
stop/cancel check, so a turn whose final response lands after a stop or interrupt
ends stopped/aborted rather than completed (a tool-use response still dispatches
to pair every call with its not-run result). Sampling and automatic compaction
check the stop token before sending each request, including summary retries and
resends with less history, and wake from retry backoff when it fires. An active
summary request can settle. The turn checks stop again after compaction and
before selecting its outcome or starting another round. A `!cmd` injection, a scheduled
check and a `/goal` check run outside any turn and read a Stop as a plain denial.

**A `/goal` check asks once per goal** (plan 334). It passes the same gate and
sandbox as a `bash` call, but it runs after every turn, so an answer has to
outlive one run. `Permissions::with_approver` wraps the session's approver for
that run only, and the wrapper answers a question the user already allowed for
this goal; the prompt says so. A goal's command never changes, so the answer
covers that exact text and nothing else. It is matched on the question and on what
it grants (`ConfirmRequest.grant`), not on the notice, which carries evidence from
one run: another directory is a new question, the same directories in any order are not. It holds
in the directory it was given in, so a goal that moves to another worktree, or
from a subdirectory to its root, asks again. The prompt offers no wider scope than
once, a wider answer is refused, and only an Allow is kept. Nothing reaches the session cache or the project rules, the answers
go with the goal, and rewind or reopening the session drops them. Deny rules and sensitive paths sit above
the prompt and are judged on every run. An explicit ask rule is never answered from
memory here either, also when the card is about a hazard in the same command (`ConfirmRequest.always_ask`),
so such a check asks after every turn. After an allowed sandbox escalation each
later check still tries inside the sandbox first, so a command may run twice.

**Change previews**: when a `write_file`/`edit_file`/`notebook_edit` reaches
the prompt, the request carries a line-numbered diff (`crates/core/src/diff.rs`,
`similar`) so you approve what you can see, not just a path — approving an
invisible edit is meaningless. Notebook previews identify the edit mode and cell
ID, then diff that cell's source. Following claude-code and codex (which
independently converge on it), `edit_file` **reads the target, applies the edit,
and diffs the whole file** — the change shown in its real surrounding lines with
real line numbers, not the edit strings in isolation. `write_file` diffs an
existing file old→new,
or shows a `(new file)` insert preview for a fresh path. Only a missing target is
`(new file)`: an existing binary file is labelled
`(overwriting existing binary file, N bytes)`, one over the diff limit keeps
`(overwriting existing file, N bytes)`, and any other read failure
(permissions, a directory, a file that moved) says
`(existing file could not be previewed)` — the approver is told what is being
replaced, or that kloop could not tell. When the file can't be
read, is over 1 MiB, or the `old_string` doesn't uniquely match, it falls back
to diffing the two edit strings (numbered from 1) — claude-code's same
degradation. Each line is `{+/-/space}{line-number}  {content}`; hunks carry
three lines of context separated by `⋮`, minified lines are clipped, and the
whole preview is capped only by a generous 500-line ceiling (a runaway
minified whole-file overwrite can't blow up) — ordinary edits are never cut.
The TUI colors the preview (green adds, red deletes, dim context) inside the
inline choice panel and **scrolls it** (PageUp/PageDown, with a `PgUp/PgDn
scroll` hint on the panel's key-hint row and the numbered answers pinned below
it), the plain REPL prints the same ANSI, the server adds a `preview` field to
`approval/request`. The preview carries its **kind** (`ConfirmPreview::FileChange`
/ `Plan`) rather than a bare string: a diff is the only thing that should be read
by its leading `+`/`-`, and all three frontends used to assume every preview was
one — colouring a plan's bullets as deletions, counting them into a `+0 -N`
summary, and reporting a plan approval over the wire as a file change. Alongside the flat one-line `description` every frontend can
print, the request carries `title` / `detail` / `notice` — the same facts pulled
apart for a frontend that lays a prompt out over several lines.

**Modes**: one flag `--permission-mode <mode>` picks the gate mode — `manual`
(the default when the flag is omitted — ask for anything the gate cannot vouch
for on its own), `bypass`（跳过全部工具权限审批，保留 deny 与敏感读写硬拦截，
默认仍在已配置的 OS 沙箱内执行）, or
`plan` (read-only until the plan is approved, below). `--mock` disables the gate
entirely — nobody is at the keyboard. In the TUI, **shift+Tab** cycles the mode
live (manual ⇄ plan; the status bar shows the current one), while bypass stays
opt-in via the flag. (cc calls the ask-first mode `default` internally but
labels it "Manual"; kloop drops the `default` name entirely — `manual` is the one
name, value and label alike.)

**There is no `accept-edits` mode**, and the layer that replaced it is the
file-tool counterpart of sandbox auto-allow. `write_file` / `edit_file` /
`notebook_edit` resolve and open their target *before* the gate runs, so a path
landing inside the working directory is contained by construction — the same
argument that lets a sandboxed bash call skip the human, and a property of the
call rather than a trust level the user dials. Holding that behind a mode also
left `manual` incoherent: with sandbox auto-allow on (the default), `bash: sed
-i src/x.rs` already ran unasked while `edit_file src/x.rs` stopped to ask, so
the confirmation was gating the *tool*, not the write. Merging costs the
blocking diff review, and that has an exact replacement one layer above:
`[permissions].ask = ["edit_file(**)"]` confirms every edit, is never cached or
remembered, and can be narrowed to a single directory. A mode one config line
restores is not worth a mode. Everything above the layer is untouched — deny
rules, the sensitive-path safety check (`.git`, `.kloop`, `.env*` ask even
in-cwd), plan mode, explicit ask rules — and a write that escapes the cwd still
asks, including a worktree sub-agent reaching back into the main tree.

**Plan mode** (`--permission-mode plan`, cc's `plan`) keeps exploration
read-only until the user approves a plan. 全局 deny 与敏感路径硬拦截优先。
前台 Bash 遇到会落盘的输出重定向（`/dev/null` 丢弃与纯数字 fd 复制除外）、
危险命令、显式 ask 或不完整的解析事实时直接拒绝。已配置工作区沙箱且本机
Seatbelt 可应用时（启动探针缓存），通过权限门的前台 Bash 使用 Plan 专用只读
策略，可运行静态分类器未收录的查询，例如 `go env GOROOT` 和 `git grep`。该策略
保留凭据和私有状态读保护、清空可写根，只重新允许 `/dev/null` 的丢弃写。已配置
工作区沙箱但 Seatbelt 无法应用（嵌套在别的沙箱里或探针失败）时直接拒绝并提示
用探索工具，不把 `git status` 等命令静默降级为无隔离执行；仅工作区未配置沙箱时
才走静态只读判定（只读命令放行，未收录命令拒绝并提示用探索工具）。
Bash 被沙箱拒绝时返回命令结果并附 Plan 提示，普通非零退出不附提示。后台 Bash
调用在 Plan 模式直接拒绝（权限门与执行层各有一道）。子代理的工具调用也逐条经过
同一权限门。
A plan-mode reminder rides every request. The top-level model can
call **`enter_plan_mode {}`** from manual or bypass; entering is
idempotent and remembers the exact previous mode. When ready, it calls
**`exit_plan_mode`** with the plan text. **The plan goes in the transcript, not
in the prompt**: a panel body is a handful of rows and the first thing a short
terminal takes away, while a plan routinely runs past forty — the plan that
prompted this rule got eight of its forty-seven rows, coloured as a diff, and
was twice rejected by a user who had never seen it. So the request tags the text
`ConfirmPreview::Plan`, the TUI writes it into the transcript as markdown the
moment the prompt is queued and leaves the panel one question and two answers
(twenty rows down to ten, and the conversation no longer covered), the plain
REPL prints it uncoloured, and the server sends `kind:"plan"`. In the TUI the
plan takes the place of its own `exit_plan_mode` row: left above it, that row
would sit Running and hold every scrollback commit until the answer, and would
end `✓` on a decline, which is not a tool error. With the row gone, the pending
plan flows into scrollback like any other settled text while its panel is up:
its text never changes, so all of it is settled, and it only has to stay the live
cell itself because the answer appends its mark below it (plan 214, plan 215).
A plan taller than the screen is read in full before it is answered, not after. Each plan is marked with how it ended (`✓ approved` / `✗ not approved`), because the cell is
on screen before there is an answer — so a rejected plan stays put with the one
that replaced it below it, which is the comparison a rejection invites. Approve
restores the remembered mode and the model implements; a No leaves the session
in Plan and ends the turn, so the user's next message says what to change (a
server `decline` stays in Plan and lets the model keep planning). So the plan
has to be decided before it is shown — one that closed with "choose A, B or C"
left the user nowhere to answer (plan 216) — and the **plan-mode reminder**, the
text every plan-mode request carries, says what to do about it in three actions:
a choice that changes what gets built (approach, behaviour, interface, scope)
and could go either way is asked before the plan is written, through
`ask_user_question`, even with a default in mind, which goes first as the
recommended option; style and convention are the model's to settle from the
code; and the plan carries no alternatives, optional steps or closing "confirm".
A front-end without questions (a server client that did not advertise them) is
told to ask in its reply and end the turn instead. The wording was measured with
real models across the three configured providers, on two requests with a real
fork and two without: the first version, which only said the plan must be
decided and put the rule in the tool description alone, left 5 of 16 forked
plans ending in an open choice; "ask even with a default" alone fixed that but
made the small default model ask which docstring style to use; the shipped text
had 0 of 15 open endings and 0 of 9 needless questions. The test pins it whole —
re-measure before editing it. The `exit_plan_mode` description says the same in
short, and to put the plan in the argument and not repeat it in the reply — it
is now shown in full.
Sub-agents inherit Plan mode and are read-only, but cannot enter or exit it;
their reminder says to report findings and leave the plan to the top level.
The provider tool array advertises both controls for the whole session, so mode
changes do not invalidate the prompt-cache prefix.

**General questions are not approvals.** The depth-0-only
`ask_user_question` tool uses a separate `Questioner` contract and can ask one
to four bounded single- or multi-select questions, with Other text and option
previews.
模型工具 schema 与运行时校验共用文本上限：正文 1,000、短标题 `header` 32、
选项标签 100、描述 2,000、预览 10,000、`metadata.source` 200 个 Unicode 字符。
这些字段在 schema 中声明 `minLength: 1` / `maxLength`，并以 `pattern: ".*\\S.*"`
提示至少包含一个非空白字符；运行时仍以 `trim().is_empty()` 裁决空白。工具说明
同时声明合计最多 50,000 字符。`header` 的说明明确它只是短展示标题，完整问题放在
`question`；输入超限仍由运行时拒绝，不截断或改写。标题显示由 TUI 按终端列宽
截断，不以显示宽度代替输入字符上限；多题把 `(n/总数)` 放在标题之前，让 32 字符
长标题在常见窄窗口下截断时仍保留进度。选项标签唯一、多选禁用预览、
总量与空白文本等跨字段/领域约束继续由共享 `QuestionRequest::validate` 校验。
There is no notes step after picking an option (plan 214 dropped it):
Other text already says "A, but…", and a step that appeared only for options
with a preview read as noise. An answer is recorded only as the matching tool result;
explicit cancel is a non-error result, while EOF, disconnect, a dropped reply,
or an unsupported client fails closed. Plain and TUI sessions render the
question directly (TUI questions and approvals share one FIFO modal owner), and
the native server uses a separately negotiated `question/request` reverse RPC.
Headless mode never guesses an answer.
