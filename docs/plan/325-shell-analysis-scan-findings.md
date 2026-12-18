# Plan 325 — shell 分析与只读判定：补扫第 1 批的发现

> 2026-12-16 立；✅ 2026-12-17 完成。来源：plan 323 第 1 批补扫（`shell.rs`、`shell/facts.rs`、`shell/word.rs`、
> `permissions/facts.rs`、`permissions/argv_roles.rs`、`shell_programs.rs`）。读代码确认，未运行。
> 行号是 2026-12-16 的读数，开工先按函数定位。

## 影响面

`BashAnalysis::is_readonly` 的只读结论在这几处直接放行：

- manual 第 9 层（`permissions.rs` 的 `decide`）。无沙箱策略时（Linux、Windows，或关掉沙箱）直接放行，不经过任何隔离。
  macOS 配了 `[sandbox] auto_allow = false` 时也放行，命令跑在 seatbelt 里，工作区仍然可写。
- plan 模式下的 Bash，没有沙箱策略时放行。
- 并发批处理（`Builtin::concurrency_safe`）。

macOS 默认配置（`auto_allow = true`）下，第 8 层本来就按沙箱放行，只读误判不改变结果。但 deny 规则与
敏感读写硬拦在所有模式下都只靠静态分析，下面 1.4–1.7 不受这一点缓解。

## 1. 错漏

### 1.1 严格分析把源码拼写当 argv（高；把握高）

- 位置：`shell.rs` `plain_word`（约 371 行）。`word` 直接返回原文，`string` 返回去掉引号的原文切片。
  bash 执行前会去掉反斜杠转义、展开花括号。tree-sitter-bash 的 word token 吞下 `\x`，
  `{`、`}` 被 alias 成 word，所以这些形状都能通过白名单。
- 触发：`find . \-delete`、`find . -{delete,true}`（展开成 `-delete -true`）、`rg \--pre=./x pat`、
  `git log \--output=PATH`、`find . -exe\c sh -c '…' \;` 都被判为只读。DESIGN `permissions.md` 里
  「只读分类器同时检查命令选项：`find -delete`、`rg --pre`、… `log --output`」的说法因此不成立。
- 事实层的处理是对的：`word.rs` 的 `text()` 会去转义，并把裸 `* ? [ {` 标成 Pattern；
  `shell/facts.rs` 的 `literal()` 也拒收含 `\ ~ $ {` 等字符的词。问题只在于严格分析没有用这份求值。
- 旁证：上游 codex 后来补了这一处。`refs/codex/codex-rs/shell-command/src/bash.rs` 的
  `is_literal_word_or_number` 拒绝含 `{ } * ? [ ] \ ~ ^ # $` 和反引号、或以 `=` 开头的 word；
  `parse_double_quoted_string` 拒绝含 `\$`、`` \` ``、`\"`、`\\`、`\<换行>` 的双引号串。kloop 移植的是修之前的形态。
- 建议：严格分析的 argv 改由 `ShellWord::evaluate(None)` 派生，并要求结果是 `Resolved`；Pattern、Home、变量
  一律退回 opaque，这样两份求值合成一份。另一种做法是照搬 codex 的拒绝表。`echo $?` 的占位符例外保留。
  **开工时问用户**：裸 `*` 和 `~` 还接不接受？现在 `find . -name *.rs`、`ls ~` 判为只读，改后会变成 opaque；codex 选择拒绝。
- 回归：覆盖上面五条触发命令和双引号内的 `\$`；`rg -n "foo" -g"*.py"`、`git commit -m "line1\nline2"`
  这类现有用例的结果不变。

### 1.2 `sed -n Np X` 不检查 X 是否为选项（高；把握高）

- 位置：`argv_is_readonly` 的 `"sed"` 分支（约 497 行），只限制 `argv.len() <= 4`。
- GNU sed 用 getopt_long 重排选项。第 4 个词是 `-e…`、`--expression=…` 或 `-f…` 时，脚本来自这个词，`Np` 反而成了输入
  文件名。脚本里的 `w FILE` 在编译阶段就会打开并截断文件，不需要任何输入行。`sed -n 1p '--expression=w /home/u/.bashrc'`
  被判为只读，一执行就清空 `.bashrc`。用 `-f` 读脚本文件同理。
- BSD sed（macOS 自带）在第一个非选项处停止解析，不受影响。Linux 受影响；PATH 里排着 GNU sed 的 macOS 也受影响。
  DESIGN 写的「超出 `sed -n Np` 查询形式的调用都不算只读」不成立。
- 建议：如果有第 4 个词，它不得以 `-` 开头。

### 1.3 「任何参数都只读」名单里有两个命令会写文件（中；把握高）

- 位置：`readonly_whatever_the_arguments`（约 424 行）。
- `uniq IN OUT` 会覆盖 OUT，GNU 与 BSD 都如此。`file -C -m x` 会在 cwd 写出 `x.mgc`。
- `uniq /dev/null ~/.zshrc` 被判为只读。`argv_roles::path_arguments` 不认识 `uniq`，写目标收集不到这次写入，
  `bash_write` deny 规则也就看不到。
- 建议：把 uniq 移出这份名单，只有不超过 1 个操作数时才判只读，并在 `path_arguments` 里给第二个操作数 Write 角色。
  file 排除 `-C`/`--compile`。这份名单还决定 sandbox_escalate 的键跳过哪些段，改动时一并核对。

### 1.4 `>&FILE` 的写入没有进入写目标（中；把握高）

- bash 规定：`>&word` 的 word 既不是数字也不是 `-` 时，等同于 `&>word`，把 stdout 和 stderr 一起写进文件。
  tree-sitter 给出的操作符是 `>&`。
- 位置：`shell/facts.rs` `analyze_depth` 的重定向分支（约 437 行）只把 `> >> >| &> &>>` 归为 `Direction::Write`，
  `>&` 一律归为 `Descriptor`。`permissions/facts.rs` 的 `write_targets` 只收 `Write`（约 1180 行）。
  `may_open_for_write` 已经按 `redirect_write` 判为 true，所以 plan 模式会拒绝，严格分析给出 opaque，manual 仍会询问。
- 漏掉的是三处只看写目标的判定：
  - 敏感写入硬拦 `sensitive_write`。注释写明它不受审批和 bypass 覆盖；
  - `bash_write` 路径 deny 规则；
  - `sensitive redirect path` hazard。
- 后果：bypass 模式下 `echo x >&~/.zshrc` 被放行，而 `>> ~/.zshrc` 会被硬拦。auto 模式下 `printf … >&.env` 由沙箱放行，
  沙箱不挡工作区里的 `.env`。
- 建议：`>&` 的目标是固定的非数字、非 `-` 词时，归为 `Direction::Write`。`<&word` 遇到非数字目标时 bash 直接报错，不必改。
  **开工时问用户**：动态目标（`>&$fd`）怎么算？按 Write 处理会落到 `value_unknown` 而被硬拒，会误伤 `2>&$fd`。

### 1.5 zsh 的前缀与展开不在分析范围里；`doas` 也没被剥离（中；把握高）

- 工具 shell 跟随 `$SHELL`（`shell_programs::resolve_unix_shell`），macOS 默认就是 zsh。分析始终按 bash 语法和
  bash 的包装器表进行。DESIGN `foundations.md` 却写着 command analysis 已经理解 `sh`/`bash`/`zsh`。
- 预命令修饰符 `noglob`、`nocorrect`、`-` 不在 `analyze_wrappers` 里。`noglob rm -rf build` 的风险视图首词是 `noglob`，
  既不命中 `bash(rm *)` deny 规则，也不进危险判定。
- EQUALS 展开（zsh 默认开启）：词首的 `=rm` 展开成 rm 的绝对路径，`=rm -rf build` 同样漏过 deny 与危险判定。
- `doas` 出现在 `argv_is_hazardous` 的不豁免名单里，却不在 `analyze_wrappers` 里。`doas rm -rf /` 的视图首词是 `doas`，
  这条命令从来不会被看成 rm。
- 建议：
  - 包装器表加入 `noglob`、`nocorrect`、`-`（都没有选项）和 `doas`（`-L -n -s`，`-u user`，`-C config`）。
  - 词首带 `=` 的命令名，在风险视图里补一个去掉 `=` 的视图；严格分析遇到它直接给 opaque，codex 同样拒绝。
  - 这些改动只扩大 deny 与危险判定一侧，不进 allow。改完同步 `foundations.md` 的说法。

### 1.6 未知命令的逐参数兜底跳过 `--opt=value`（中；把握中）

- 位置：`argv_sensitive_access` 的 `None` 分支（约 583 行），`arg.starts_with('-') && !arg.contains('/')` 直接跳过。
- `node --env-file=.env -p process.env` 里的 `.env` 不会被检查，分开写成 `--env-file .env` 则会被拦。沙箱不挡 `.env`，
  auto 模式下文件内容会进入上下文。DESIGN 写的却是「其他未知选项按内容访问保守处理」。
- 建议：`--name=value` 形式检查 `value`。`-Xvalue` 分不清选项和附着值。**开工时问用户**：这种形式维持跳过，还是只在含 `.` 时检查？
- 把握中的原因：解释器正文里的 `.env`（`node -e 'readFileSync(".env")'`）本来就是 DESIGN 承认的边界，
  这条只是其中容易修的一种形状。

### 1.7 `cd` 之后的递归搜索仍按会话 cwd 判断根（中；DESIGN 已记为缺口）

- `argv_sensitive_access` 调 `recursive_search_covers_sensitive_path(argv, root.cwd)` 时不看 `context.cwd_unknown`。
  DESIGN 已写明：「根按会话 cwd 解析，`cd` 之后的相对根不重新定位——这是 plan 243 之前就有的缺口」。
- 补充具体后果：`cd ~ && grep -r 'password' .` 两段都判为只读。无沙箱时第 9 层自动放行，home 下的凭据进入上下文；
  直接写 `grep -r password ~` 则会被硬拦。有 seatbelt 时沙箱只挡 `.ssh`、`.aws`、`.gnupg`，其余凭据名照样读得到，
  而且 macOS 默认 auto 模式由第 8 层放行。
- 建议：**开工时问用户**口径：
  - cwd 未知时，相对根和隐式 cwd 根不给只读放行，降为询问；
  - 或者直接硬拦；
  - 或者只对字面 `cd DIR` 推算新 cwd。

### 1.8 xargs 的 `-L N` 被当成未知选项（低；把握高）

- `wrapper_option_takes_value` 的 xargs 表（约 829 行）漏了 `-L`（GNU 与 BSD 都要求带操作数），`-l` 也不在无参表里。
  `xargs -L 1 cat` 因此被判为包装器不完整，`reliable = false`，丢掉只读结论与升级授权。后果只是多问一次，不会漏拦。

### 1.9 危险名单和它自己的判据不一致（低；需用户定）

- `argv_is_dangerous` 注释给的判据是「损失不可逆，git 也不是退路」。`find … -delete` 和 `rm -rf` 属于同一类，却不在名单里。
  `find -exec rm` 里的 rm 不在 argv 首位，同样漏掉。
- 建议：`find` 带 `-delete` 时算危险；`-exec`、`-execdir`、`-ok` 后面的子命令再按危险名单判一次。是否纳入，开工时问用户。

## 2. 可合并的重复

- 取命令 basename 的 `rsplit('/').next()` 在 `permissions/facts.rs` 与 `argv_roles.rs` 各手写了 4 处；
  `shell::executable_name` 已经存在，改成 `pub(crate)` 共用即可。
- `argv_prefix_is_unstable` 里的 `WRAPPERS` 和 `analyze_wrappers` 的分支是同一份名单，1.5 加名字时得改两处。收成一个 `is_wrapper(name)`。
- `risk_wrapper_command` 的时长判定和 `transparent_wrapper_command` 的 `timeout` 分支逐字相同，抽出 `is_duration`。
- `strict_analysis` 对同一个 argv 调了两次 `extract_wrapped_script`，顺手改掉。

## 3. 风险（推不出具体触发场景）

- `WrapperAnalysis::rewrites_wrapper` 计算 `replacement.argv.len() - self.argv.len()`，在不完整的分析上会下溢。
  例如 `xargs -I {} --bogus rm x`，替换记录里的 argv 比近似剥离后的 argv 短。现有两个调用点（`shell/facts.rs`、`write_targets`）
  都先判断了 `complete`，但这个前置条件没有写进代码。建议改用 `checked_sub`，或者在分析不完整时清空 `replacements`。
- `shell_programs::flavor_of` 按 canonicalize 之后的文件名判断是不是 zsh，准入时校验的却是 `$SHELL` 原路径的文件名。
  如果某个发行版把 zsh 的真实文件起成别的名字、再用软链接指过去，就会丢掉 `-f`，进而读取 `~/.zshenv`。没找到具体发行版。
  建议直接用已经校验过的原名判断 flavor。
- 递归搜索的根只检查一层子项（DESIGN 已写明）：`grep -r KEY .` 会读到 `apps/web/.env`。记录在案，不建议在这里修。
- `rg -iz` 这种簇里的 `-z`（搜索压缩文件）没被认出来，因为只按整词匹配。它只会调用固定的解压程序，影响小，
  可以随 1.1、1.2 顺手补上。

## 验收

- 每条错漏都在 `shell.rs` / `permissions` 现有测试旁补回归，只跑相关的过滤用例。
- 1.1、1.2、1.4、1.6 同步 DESIGN `permissions.md` 里对应的段落（只读分类器、重定向、未知选项）；1.5 同步 `foundations.md`。
- 开工时按顺序逐个问用户：1.1 裸 `*`/`~`、1.4 动态 `>&` 目标、1.6 `-Xvalue`、1.7 口径、1.9 是否纳入。

## 完成记录

- 用户定的口径：1.1 按 claude-code，拒裸 glob（`* ? [ {` 等）、保留裸 `~` 为固定词；1.4 动态 `>&` 目标按写入处理（落到未知目标硬拦）；
  1.6 只检查 `--name=value` 的 `=` 后半段，`-Xvalue` 维持跳过；1.7 选降为询问（cwd 未知时相对根和隐式 cwd 根不判只读）；
  1.9 不纳入，维持只读分类器排除 `find -delete`/`-exec`。
- 1.1：`ShellWord::strict_literal` 解码引号与转义，拒 Pattern/Variable/未知和裸 `=cmd`；`plain_word` 改用它，双引号内的 `$?`
  例外保留；`=cmd` 在 `risk_wrapper_views` 补去掉 `=` 的视图。`find . -name *.rs`、`find . -{delete,true}` 变 opaque，
  `ls ~` 仍只读。
- 1.2/1.3/1.8：`sed` 第四词不得以 `-` 开头；`uniq` 与 `file` 移出无条件只读名单，`uniq` 第二操作数在 `path_arguments` 为写目标，
  `file` 排除 `-C`/`--compile`；xargs 补 `-L`/`-l`。
- 1.4：`redirect_write` 与 `facts` 把非数字、非 `-` 的 `>&` 目标归为写，动态目标也归为写；`>&2`/`<&2` 仍是描述符，
  `>&-` 保持保守未知效果。
- 1.5：包装器加入 `noglob`/`nocorrect`/`-`/`doas`，`doas` 环境未知、`-u`/`-C` 取操作数、`-s` 让 cwd 未知；名单收成
  `is_wrapper`；只扩大 deny/危险判定，不进 allow。
- 1.7：`bash_facts_are_readonly` 在 cwd 未知且命令是带相对/隐式根的递归搜索时返回 false；`CallFacts` 同时把这种只读分析降为
  Opaque，避免 `allow_rules_match` 继续按只读段放行；并发判定走同一 helper。plan 271 的 `cd` + 相对根与裸 glob 用例在 Plan
  无沙箱策略下改为断言拒绝，其余模式不变。
- 第 2、3 节：`executable_name` 共用、`is_wrapper`、`is_duration`、`strict_analysis` 单次 `extract_wrapped_script`；
  `analyze_wrappers` 不完整时清空 `replacements` 并给 `rewrites_wrapper` 加 `checked_sub`；`user_posix_shell_from` 按校验过的
  原文件名定 flavor，`$SHELL` 软链接指向别的名字时仍保留 zsh 的 `-f`。
- 未做：`rg -iz` 簇内 `-z` 仍只按整词识别；递归搜索根仍只检查一层子项（DESIGN 已记录）。
- 复审追加：`risk_wrapper_views` 的 `=cmd` 只展开一层（不再按前导 `=` 递归复制 argv），包装器之后与 `>&=cmd` 重定向目标同样处理；
  `--name=value` 拆分只限 `-` 开头的选项词（`.env=local` 仍是敏感文件名）；`file` 拦 getopt_long 缩写；`uniq` 接受数字短选项；
  `cd` 降级不再要求整条脚本原本只读；`$SHELL`/`[shells].bash` 的 zsh 判定看原名或规范目标任一。
- 三次复审追加：`risk_wrapper_views` 改成返回原 argv 的子切片（不再复制参数、不再设上限，每一层包装器对 deny/ask 和危险判定都可见）；
  `=cmd` 改为在 `ShellWord` 词求值处按 syntax 展开一层（`CommandFact` 的 risk/bound/evaluate_words、包装器之后、读取入口与写目标共用；
  转义或引用的 `=` 不展开）；未知命令兜底不再把 `--` 当终止符，而是对带 `=` 的词同时检查整词与后缀；`uniq` 操作数后的选项按
  默认模式消费其值，同时保留 POSIXLY_CORRECT 的保守写目标。
- 四次复审追加：裸 `=cmd` 只在命令位置（含包装器之后）展开用于识别，参数位置保留字面拼写，写目标不再错查 cwd 下的展开名；
  危险/deny 同时看展开视图与字面视图，`bash(=helper *)` 仍匹配；未知命令兜底的双重 `=` 检查只限以 `-` 开头的选项词；
  `uniq` 操作数后的未知选项保留 POSIXLY_CORRECT 写目标。
- 五次复审追加：参数位置裸 `=cmd` 的写目标按未知交给 deny/ask（读仍按字面）；`risk_argv` 只展开命令位置，普通参数保持
  未知/字面，`bash(cat report)` 不再误拦 `cat =report`；`uniq` 操作数后的选项缺值也保留 POSIXLY_CORRECT 写目标；
  未知命令兜底的双重 `=` 检查只限 `--name=value`，`-X=.env` 维持跳过。
- 六次复审中，文件参数保留 argv 下标，读写与重定向共用裸 `=cmd` 的落点判定。顶层 Bash/POSIX sh 按字面路径检查，
  zsh、未声明 shell 的入口及嵌套脚本按可能展开处理。明确的文件访问落点未决时走敏感读写硬拦；同名的引用词仍按自身语法判定。
  定向验证通过，包括 `permissions::` 250 项（另 1 项忽略）、`shell::` 37 项、`shell_programs::` 19 项、
  `concurrency` 5 项和实际 POSIX shell 派发用例 1 项。未跑 workspace 全量、clippy、parity 或真实 zsh 端到端。
- 七次复审将嵌套 `-c` 和 xargs 改写的范围标记分开。审批回放按本机规则解析 shell flavor，可用
  `KLOOP_REPLAY_BASH` 指定录制所用的 shell。实测 zsh 的 `==cmd` 查找 PATH 中名为 `=cmd` 的程序，
  命令识别与读写落点检查统一按一层展开。
  定向验证通过，包括 `permissions::` 251 项（本机会话语料回放忽略）、`shell::` 37 项、
  `concurrency` 5 项、fmt 和差异检查。
- 验证：`cargo test -p kloop-core --lib shell::` 37 项、`plan325` 5 项、`permissions::` 249 项（另 1 项忽略）、`shell_programs::` 19 项、
  `concurrency` 5 项通过；`cargo fmt -p kloop-core`、`git diff --check` 通过；未跑 workspace 全量、clippy、parity、真实 API。
