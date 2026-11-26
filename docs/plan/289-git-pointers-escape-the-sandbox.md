# Plan 289 — 沙箱里改得动的 git 指针，会让沙箱外的 git 执行代码 ✅

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；grok-build 2026-09 的按命令沙箱、
> codex a92ccbde53）。
> 状态：已实现（2026-11-20）。行号是 2026-11-20 的读数，开工按函数定位。

## 问题

kloop 的沙箱把 `.git/hooks`、`.git/config`、`.kloop` 设为只读并固定不可改名
（`core/src/sandbox/mod.rs:530` `protected_subpaths`，DESIGN「OS sandbox」节），`.git` 里其余位置
可写。与此同时，kloop 自己在**沙箱外**、带着完整仓库配置跑 git：

- `cli/src/context.rs:326` `git_info`：每次开会话跑 `git status --short` 与 `git log`；
- `core/src/worktree.rs:864` `inspect_changes`：worktree 检查跑 `git status --porcelain=v1 … --ignored=matching`；
- 两者都经 `core/src/git.rs` 的 `command()`，按设计继承用户与仓库配置。

于是沙箱里的命令只要改写一个 git 会读的**指针或子仓库配置**，就能让下一次沙箱外的 git 执行任意命令：

1. **`.git/commondir`**（已实测）：git 读到 `$GIT_DIR/commondir` 就改从它指向的目录取 config、hooks、
   refs。写一个指向攻击者目录的 `commondir`，那份目录里的 config 带 `core.fsmonitor = <命令>`，
   `git status` 就执行它；原来那份只读的 `.git/config` 不再被读。
2. **子模块的 `.git/modules/<sub>/config`**（已实测）：父仓库 `git status` 会进子模块刷新索引，读子模块
   自己的 config，其中的 `core.fsmonitor` 被执行。`.git/modules/<sub>/hooks` 同样可写，用户在终端里的
   `git submodule update`、子模块内提交会跑它们。
3. **linked worktree 的 `.git` 文件**（读代码推断，待实测）：linked worktree 的 `.git` 是一个写着
   `gitdir: …` 的文件。kloop 托管的 worktree 在 `<repo>/.kloop/worktrees/<name>`
   （`core/src/worktree.rs:43`），子 agent 在其中运行时这个文件位于可写根内；现有保护只防改名和删除，
   **原地改写内容**不在其中。改写后，`inspect_changes` 在沙箱外跑 `git status` 时会改用攻击者指定的
   gitdir 和 config。
4. **主仓库 `.git/worktrees/<name>/{commondir,gitdir}`**（待实测）：与第 1 条同理，影响在对应 worktree
   里运行的 git。

实测环境：本机 git 2.50.1，一次性仓库，fsmonitor 命令只 `touch` 一个标记文件；两条（第 1、2 条）都成立。
kloop 这一侧（沙箱确实允许这些写入、之后确实在沙箱外触发）是读代码得出的，**没有起 kloop 端到端跑过**。

后果：被提示注入的沙箱命令可以埋下代码，在下次开会话、worktree 检查，或用户自己在终端跑 git 时于沙箱外执行。
这些文件都不在 `git status`/`git diff` 的显示范围里，用户看不见。

上游对照：grok-build 2026-09 的按命令沙箱把 `.git` 文件本身、`gitdir`/`commondir` 指针、子模块的 git 目录、
`core.hooksPath` 指向的目录和全局 gitconfig 的各种拼写都列入不可写清单，并按解析后的物理路径判断；
codex a92ccbde53 把经 `.git` 指针解析出的 git 目录加入只读排除。

## 开工先问用户

1. **修法**（推荐 A+B）：
   - **A 沙箱侧补清单**：可写根里的 `.git` 是文件时保护这个文件本身；`.git/commondir`；
     `.git/modules/**` 下的 `config`、`hooks/`、`commondir`；`.git/worktrees/*/` 下的 `commondir`、`gitdir`、
     `config.worktree`；`.git/config.worktree`。这是根本修法，同时保护用户在终端里的 git。代价：沙箱里
     `git submodule add/init` 写子模块 config 会被拒、走升级。
   - **B kloop 自己的 git 读操作纵深**：有 seatbelt 时把 `git_info`、`inspect_changes` 这类只读 git 调用
     放进只读沙箱；没有沙箱的平台加 `-c core.fsmonitor=false`、`--ignore-submodules=all` 等。只能挡住
     kloop 自己触发的那一次，挡不住用户的终端，也挡不住经 `commondir` 换掉整份 config 后的 filter
     驱动之类，所以单独用不够。
2. `core.hooksPath` 指向工作区里被跟踪的目录（husky 的 `.husky/` 等）时要不要保护？那些文件在 diff 里
   看得见，保护会让沙箱里 `npx husky` 一类安装走升级。推荐不保护，在 DESIGN 里写明理由。

## 做法

1. **先写复现用例，确认是红的**：真实 seatbelt 用例在沙箱内分别写 `.git/commondir`、
   `.git/modules/<sub>/config`、linked worktree 的 `.git` 文件，断言写入成功（当前行为），再在沙箱外跑
   `git status` 断言 fsmonitor 标记文件出现。第 3、4 条若复现不出来，在本文件里划掉并写明原因。
2. **A**：在 `protected_subpaths` 与 `rename_guards` 一侧按开工结论扩充清单。子模块与 worktree 条目的
   个数不固定，用 SBPL regex 或按策略构建时枚举（枚举会漏掉之后才新建的子模块，倾向 regex）。路径按物理
   落点写（沿用 plan 287 的 `OsStr` 精确比对与 `/private` 别名处理）。
3. **B**：给 `core/src/git.rs` 加一个只读调用入口（沙箱可用时经只读 profile 启动，否则加硬化参数），
   `git_info` 与 `inspect_changes` 改用它；其余会改仓库的 git 调用不变。
4. DESIGN「OS sandbox」节重写受保护清单那一段，写明 kloop 自己的 git 读操作如何执行、哪些情形不保护及理由。

## 验收

- 第 1 步的复现用例转绿：沙箱内写这些文件被拒；沙箱内普通 git 操作（`commit`、`branch`、`fetch`
  写 `.git/objects` 与 refs）照常。
- B 的回归：在子模块 config 里埋 fsmonitor 后调用 `git_info`，标记文件不出现。
- 真实 seatbelt 用例要在外部执行器沙箱之外跑（AGENTS.md「测试运行环境」）；其余用 kloop-core 的
  sandbox、worktree 局部测试。

## 实现（2026-11-20）

开工问题按「尽量不打扰用户」定：A+B 都做（A 是根因，用户终端里的 git 也受保护；B 不新增询问），
`core.hooksPath` 指向工作区里被跟踪的目录**不**保护（保护会让每次 `npx husky` 走升级，且那些文件
在 diff 里看得见）。

- **复现**：四个向量都用一次性仓库实测过（本机 git 2.50.1）：`.git/commondir`、子模块
  `.git/modules/<sub>/config`、linked worktree 的 `.git` 文件原地改写、主仓库
  `.git/worktrees/<name>/commondir`；沙箱外 `git status` 都执行了 fsmonitor 的 `touch`。第 3、4 条
  成立，未划掉。
- **A**：`protected_subpaths` 增加 `.git/commondir`、`.git/config.worktree`；`.git` 是文件时把文件
  本身加入（literal + subpath 都会拦住内容改写）。子模块与 worktree 的动态位置按 SBPL regex 匹配
  （`protected_git_patterns`）：`config`/`config.worktree`/`commondir`/`hooks` 子树，worktree 的
  `commondir`/`gitdir`/`config.worktree`；modules 目录本身及它们的直接子项另有一条 create/unlink
  守卫，防止把模块目录换成符号链接后匹配落到别处（seatbelt 按物理落点匹配）。已有模块目录内的
  index/objects 仍可写，所以子模块里 `git add`/`git commit` 照常；`git submodule add/init`、
  `git worktree add/remove` 在沙箱里走升级。SBPL 不支持给分组加 `*`（`unsupported syntax: kleene
  star`），嵌套深度用 `(.*/)?`。
- **B**：`git::read_command` 固定 `--no-optional-locks`、`-c core.fsmonitor=false`、
  `-c log.showSignature=false`，能用 seatbelt 时整条放进只读 profile（无可写根）；外层已有沙箱时
  探测会失败，退回硬化参数。`git_info`、`inspect_changes`（status/rev-list/check-ignore）与
  `branch` 改用它。可写根为空时 profile 不再生成 `(allow file-write*)`——空过滤器会放行一切。
- 未做：`.git` 是符号链接、或 `--separate-git-dir` 指到工作区另一个目录时，目标目录不按 git 目录
  识别（用户自己的布局；指针文件本身已受保护）。

验证：`sandbox_blocks_git_pointer_writes_but_keeps_ordinary_git_writes` 在沙箱外通过（沙箱内写四个
指针位置被拒、worktree `.git` 文件内容不变，`git commit`/`git branch` 照常）；
`read_command_does_not_run_a_submodule_fsmonitor` 在沙箱外通过（真实只读 profile 下），
`git_info_does_not_run_the_repository_fsmonitor`（CLI）通过；profile 语法由
`the_generated_profile_is_accepted_by_sandbox_exec` 钉住；kloop-core 的 sandbox 27 项、git 5 项、
worktree 23 项、tools::bash 85 项、permissions 233 项通过，fmt、clippy（core all-targets）、
`cargo check --workspace --all-targets` 干净。未跑全量 `make check`、parity、真实 API。

## 复审修正（2026-11-20）

1. **子模块工作目录的 `.git` 指针**（P1）：父仓库 `git status` 会进子模块、读它自己的工作目录
   `.git` 文件；只保护 `<root>/.git` 漏了这里。工作区与显式 extra 根里**任意深度**的 `.git`
   现在也拒绝写入，限定 `(vnode-type REGULAR-FILE SYMLINK)`：目录不挡，`git clone`/`git init`
   照常；目录形态的 `.git`（clone 出来的仓库、旧式子模块）不按 git 目录识别，已写进 DESIGN。
2. **只读 git 的凭据读取**（P1）：`read_only_policy` 沿用 Bash 沙箱对 `SECRET_DIRS` 与
   `~/.kloop` 的读拒绝。`status` 会运行 `.gitattributes` 选中的 clean/process 过滤器，进程
   现在读不到凭据。没有 Seatbelt 的平台仍会运行过滤器，但那里 Bash 本来就没有 OS 沙箱
   （模型命令已有用户全部权限），不额外提权；DESIGN 写明。
3. **多级子模块名与可写根合并**（P2）：`.git/modules/vendor/lib` 的模块目录不再漏配——
   modules 下任何深度的目录不能 rename/unlink、符号链接不能新建；动态 Git 规则改成
   **profile 级 deny**（排在所有写允许之后），显式可写根落在 `.git/modules` 里也盖不住。
4. **Git LFS**（P2）：只读 profile 允许写 `$TMPDIR` 和仓库的 `lfs` 目录（按 `.git` /
   `commondir` 解析，链接 worktree 用主仓库的 `lfs`）。`required` 过滤器能建临时文件，
   `status`、启动快照与 worktree 清理不再因写拒绝失败。
5. **fsmonitor 回归的有效性**（P3）：标记文件在 `$TMPDIR`（现在可写），钩子若执行就能写出；
   “标记不存在”从此是“没执行”的证据，而不是被写拒绝盖住。
6. **非 macOS 的 dead_code**（P3）：`read_only_policy` 只在 macOS 或测试目标编译。

验证：扩展后的真实 seatbelt 用例在沙箱外通过（子模块 `.git` 指针、`.git/modules/vendor/lib/config`、
模块目录改名被拒，`git init` 子目录照常）；`read_command_allows_a_required_filter_to_use_lfs_scratch`
在真实只读 profile 下通过（probe 文件写出），子模块 fsmonitor 回归在真实 profile 下通过；
kloop-core sandbox 29、git 7、worktree 23、tools::bash 85、permissions 233、CLI context 17 项过；
fmt、clippy（core all-targets）、`cargo check --workspace --all-targets` 干净。未跑全量
`make check`、parity、真实 API。

## 第二次复审修正（2026-11-23）

用户定：仍按「尽量不打扰用户」取舍。

1. **撤掉任意深度的 `.git` 指针规则与嵌套前缀**（上一节第 1 项作废）：实测（git 2.54）在沙箱允许的操作内可以绕过——
   `git init` 一个子目录、改它的 `.git/config`（嵌套仓库的 config 不受保护）、往可写的 index 加一条 gitlink，
   父仓库 `git status` 就进去执行它的 `core.fsmonitor`。要堵住只能连工作区里的 `git init`/`clone` 一起拒。
   原规则换不来安全，却让 `git clone --recurse-submodules`、嵌套 clone 里的 `submodule update --init`、
   `git rm <子模块>`、`rm -rf` 带子模块的检出都走升级。现在动态 Git 规则只认每个可写根自己的 `<root>/.git`；
   DESIGN 写明这一不覆盖范围。kloop 自己的读不受影响：`-c core.fsmonitor=false` 会传给子模块（同一实测里
   加上它就不再执行），另有只读 profile。
2. **modules 下目录的 unlink 守卫放过 Git 状态目录**（`objects`、`refs`、`logs`、`lfs`、`rr-cache`、
   `rebase-merge`、`rebase-apply`、`sequencer`、`NOTES_MERGE_WORKTREE`）：原先子模块里 rebase/cherry-pick/am
   收尾删不掉状态目录，命令失败并残留“进行中”状态，批准脱沙箱重跑也会因残留目录失败。剩余缺口：模块名里恰好
   有一段叫这些名字（`vendor/refs/lib`）时那个模块目录可被挪走，DESIGN 写明。
3. **只读 profile 的 `$TMPDIR` 补上规范写法**：只放字面写法 `/var/folders/…` 时 seatbelt 按 `/private/var/…`
   匹配，写入照样被拒（`sandbox-exec` 实测）；上一节第 4 项的 `$TMPDIR` 部分与第 5 项因此都没生效。改用
   `push_root_aliases`，新增真实 seatbelt 用例 `a_read_only_profile_can_write_its_temporary_dir`。

验证：上述绕过与两处拒绝（`rebase-merge` 删不掉、嵌套检出的 `.git/modules`/`.git` 文件建不了）先用一次性目录
和真实 `sandbox-exec` 复现；修改后 kloop-core 的 `sandbox::`、`git::tests` 共 36 项在沙箱外（
`KLOOP_REQUIRE_SEATBELT_TESTS=1`）通过，真实 seatbelt 用例新增断言：子模块 `rebase-merge` 可删、带子模块的
嵌套检出可 `rm -rf`、只读 profile 能写 `$TMPDIR`；fmt、`cargo clippy -p kloop-core --all-targets -D warnings`
干净。未跑全量 `make check`、parity、真实 API。

## 第三次复审修正（2026-11-23）

复审指出（P3）：第二次修正给 modules 目录守卫加的状态目录豁免按“任意深度出现该名字”匹配，模块目录自身
（子模块 `vendor/objects` 的 `.git/modules/vendor/objects`）也被放行——挪走后换成自带 config 的目录，config 随
目录搬入，`modules/**/config` 的 deny 看不到，与注释“挡住挪出去改完再挪回来”矛盾；复审方用真实 `sandbox-exec`
复现了替换。更短的路其实已经存在：第二次修正撤掉了子模块工作目录 `.git` 指针的保护，沙箱里直接把 `sub/.git`
改成 `gitdir: ../crafted` 即可，不需要特定模块名。所以 modules 下的目录守卫已挡不住任何换条路能做到的事。

用户同意：撤掉 `.git/modules` 下全部目录守卫（`modules` 本身、直接子项、嵌套 `modules` 及其直接子项、任意深度
目录 unlink、符号链接 create）连同 `GIT_STATE_DIRS` 豁免，只留文件名规则（`config`/`config.worktree`/
`commondir`/`hooks`），DESIGN 定位为“挡直白的原地改写，不是边界”。`.git/worktrees` 的目录项固定保留：kloop 托管
worktree 的指针在只读 `.kloop` 里没有捷径，kloop 清理时不带 `--force` 的 `git worktree remove` 会跑 `status`、读
admin 目录里的 `commondir`/`config.worktree`（实测改向后会执行；`config.worktree` 改动 `verify_provenance` 发现不了）。

验证：`git_pointer_denies_escape_the_root_spelling` 改为整份规则断言；真实 seatbelt 用例去掉模块目录被固定的断言，
新增 `.git/worktrees/wt` 改名被拒，子模块 `rebase-merge` 可删、嵌套检出可 `rm -rf` 仍过；kloop-core `sandbox::`、
`git::tests` 36 项在沙箱外（`KLOOP_REQUIRE_SEATBELT_TESTS=1`）通过，fmt、`cargo clippy -p kloop-core --all-targets
-D warnings` 干净。未跑全量 `make check`、parity、真实 API。

## 第四次复审修正（2026-11-23）

复审指出（P3）：第三次修正把 `.git/worktrees` 定为边界的理由是“托管 worktree 的指针在只读的 `.kloop` 里换不掉”，
但 `protected_subpaths` 只排除 `<root>/.kloop` 这个拼写，seatbelt 按物理落点匹配——`.kloop` 是指向可写根里别处的
符号链接时，经链接（或直接经落点）就能改写托管 worktree 的 `.git` 指针；`--separate-git-dir`/`.git` 符号链接时
admin 目录也不在 `<root>/.git/worktrees` 下。

实测（一次性目录，`.kloop -> state`，伪造 admin 目录、`commondir` 指回真仓库、`config.worktree` 带 fsmonitor、
改写 worktree 的 `.git` 指针）：common dir 不变，`verify_provenance` 会放行；但 kloop 那次不带 `--force` 的
`git worktree remove` 被 git 自己的校验拒绝（`.git` “does not point back”），没有执行；用户终端在该 worktree 里
`git status` 会执行。所以对 kloop 自己，admin 目录固定仍是边界，只是理由写错了；暴露的是用户终端，以及更大的
一块——`.kloop` 是符号链接时 skills/commands 同样可经链接写入，下次会话加载。

修正：
1. `protected_subpaths`：`<root>/.kloop` 是符号链接时把落点（`read_link` 后按“最近存在的祖先 + 缺失后缀”解析，
   悬空链接按将来的落点算）也列为只读；落点在另一个可写根里时由 `protected_subpaths_by_root` 带过去。不新增询问。
2. DESIGN 与注释：worktree 边界的理由改为 git 的指回校验 + admin 目录固定，写明前提是 `<root>/.git` 本身就是
   真正的 git 目录（符号链接、`--separate-git-dir` 指到可写根里别处时规则落不到 admin 目录），并补上 `.kloop`
   落点。`.git` 符号链接/`--separate-git-dir` 仍按已写明的“不按 git 目录识别”处理，未改代码。

验证：新增 `a_symlinked_project_state_dir_is_protected_at_its_target`（真实文件系统，含悬空链接）与真实 seatbelt
用例 `a_symlinked_project_state_dir_stays_read_only`（经链接、经落点改写指针与建 skills 都被拒，工作区其余位置
可写）；临时去掉修复时两者都失败（经 `.kloop/…` 的写入也被放行），恢复后 kloop-core `sandbox::`、`git::tests`
38 项在沙箱外（`KLOOP_REQUIRE_SEATBELT_TESTS=1`）通过；fmt、`cargo clippy -p kloop-core --all-targets -D warnings`
干净。未跑全量 `make check`、parity、真实 API。

## 第五次复审修正（2026-11-23）

复审指出（P3）：第四次修正只把 `.kloop` 解析后的**最终落点**列为只读，解析链上可改道的分量没管——`.kloop -> state/wt`
而 `state` 缺失时，沙箱里 `ln -s evil state` 是一次创建，`rename_guards` 只挡祖先的 rename/unlink，挡不住，之后
`.kloop/...` 解析到 `evil/wt/...`；`.kloop -> state-link -> state` 时，中间链接条目 `state-link` 不在清单里，
`ln -sfn evil state-link` 直接改道。原测试只覆盖落点存在和只缺一层，都不经过可写的中间分量。

修正：新增 `kloop_link_chain`，从规范化后的根开始逐分量解析 `.kloop`（自己展开每个链接，`..` 按物理父目录，
最多 40 跳），记下一改就会改道的位置——每个符号链接条目、第一个缺失或打不开的分量（整棵保护）、最终落点——
全部是物理路径；链上已存在的普通目录是它们的祖先，由 `rename_guards` 固定。和根相同或是根祖先的位置去掉，
免得整个根变成只读。经过 `/tmp` 这类系统链接时那个条目也会被记下，但它只在字面写法上生效，seatbelt 从不按
字面匹配，无副作用。

验证：`a_symlinked_project_state_dir_is_protected_along_its_link_chain` 整对象断言四种布局（落点存在、悬空一层、
悬空多级、中间链接）；真实 seatbelt 用例补两种复审场景（悬空多级时 `ln -s evil state`、`mkdir -p state/wt/skills`、
经 `.kloop` 建 skills 被拒；中间链接时 `ln -sfn evil state-link` 被拒）。换回上一版实现时两者都失败（`ln -s evil
state` 被放行），恢复后 kloop-core `sandbox::`、`git::tests` 38 项与 permissions 237 项在沙箱外
（`KLOOP_REQUIRE_SEATBELT_TESTS=1`）通过；fmt、`cargo clippy -p kloop-core --all-targets -D warnings` 干净。未跑全量
`make check`、parity、真实 API。

补（2026-11-26，复审 P3）：上面的单元测试在根没有符号链接别名时失败（Linux 的 `/tmp`、`TMPDIR=/private/tmp`）——
链上的 `.kloop` 与静态列表里的是同一路径，实现去重，预期没去重。预期改为按实现同样的规则构造；默认 `TMPDIR`
与 `TMPDIR=/private/tmp` 下 `sandbox::`、`git::tests` 38 项都通过，修前在后者下复现失败。
