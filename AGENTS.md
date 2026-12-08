# kloop — 全局记忆

从零做一个新的 Rust agent。详细交接读 `docs/plan/HANDOFF.md`(入口:最近状态、未完成的批次表、架构决定);实现教训在 `docs/plan/LESSONS.md`,能力清单在 `docs/plan/CAPABILITIES.md`,更早的进度与已收尾批次在 `docs/plan/archive/HANDOFF-history.md`(后三者按需 grep,不必通读)。

- **kloop 是主开发对象**。参考项目都在 `refs/` 下、只读:`refs/codex`(上游 openai/codex,引擎 codex-rs)、`refs/claude-code`(TS 版)、`refs/codewhale`,仅供参考,绝不在其上开发或推送(`refs/*` 全部被根 `.gitignore` 排除,包括 `refs/claude-code-2.1.220/` 这份 parity 语料——它的 capture 里嵌着对照产品自己的 system prompt 与工具定义,不是我们能再分发的东西,只留在生成它的那台机器上);`refs/claw-code` 已退休为固定 commit 的历史调研来源,结论见 `refs/README.md`,不要假设本地克隆仍存在。kloop 自身开发直接在 main 分支,不开 feature 分支。
- **工作方式**:`docs/plan/` 一个编号文件 = 一个会话任务(✅ 为已完成历史)。开工前读 `docs/plan/HANDOFF.md` + 对应 plan 文件,plan 里标"开工时定/问用户"的点先问清。
- **完成标准(修改任务)**:按下述分级规则完成验证,一次 commit(写清实际验证方式);行为变更同步 `rust/design/` 下对应的文件(按领域拆分,索引在 `rust/DESIGN.md`)——**先读那一段现在还成不成立,再决定改写还是追加**(合起来七千多行,只追加正是过期的来路);有 plan 的实现任务在 plan 文件补 ✅,**不写提交号**(提交历史看 `git log`,也不为此再补一个只记提交号的 docs 提交);仅修订未实施的计划时保持待实现,不因文档提交标记功能完成;新教训追加到 `docs/plan/LESSONS.md` 末尾。**只读任务**(审查、调研、解释代码、回答问题)不适用:不检出 worktree、不编译、不跑测试,除非用户明确要求验证;结论的证据来自读代码,不要用跑一遍全量测试来代替判断。
- **提交信息用英文**(2026-09-22 定,仓库已公开在 GitHub 上):commit message 的标题与正文全用英文,验证方式也写英文。有 plan 的任务照旧写 `type(planNNN): ...`,**简单提交(文档、小修、零碎杂活)不必为它造一个 plan 文件**,scope 省掉直接写 `docs: ...`/`fix: ...`。历史提交不回改。其余照旧用中文——与用户交流、`docs/`、plan 文件、代码注释、DESIGN.md;**配置文件中的注释用英文**(2026-11-06 用户定)。
- **不考虑兼容性**(2026-11-20 用户定):改格式、改语义时,直接让旧的规则、会话记录等落盘数据失效,不写读取旧格式或迁移的代码,也不为“读得动旧文件”保留已废弃的枚举值或规则写法;失效的方式按原有的失败路径走(解析错误、按无效处理并提示),不另做兼容分支。
- **验证**(2026-11-06 用户定):`make check` 太耗时,**尽量不跑,不再作为提交前的强制门禁**。默认只做与本次修改直接相关的最小必要验证,提交信息如实写实际验证方式和未覆盖范围(GitHub Actions 已于 2026-09-22 去掉,用户判「目前不需要 CI」):
  - **不改代码**:文档、注释、开发约定或配置等修改,核对内容、语义、引用和完整差异,运行 `git diff --check`,暂存后再运行 `git diff --cached --check`;不编译、不跑测试或 `make check`,除非用户明确要求。不因配置或 Markdown 会被运行时加载而自动升级到全量检查。
  - **代码修改**:按影响范围选择必要的局部验证或针对性测试;不固定串行跑 fmt、clippy、workspace 全量测试和 parity,也不在局部验证通过后例行追加全量检查。新增或修复行为仍应补相应回归,优先只运行相关用例。
  - **完整检查**:仅在用户明确要求,或有具体证据表明局部验证无法覆盖重要影响时才运行 `make check`,运行前说明原因。混合变更、文件数量多或尚不确定影响范围,本身都不是自动全量检查的理由。
  - **命令语义**:显式运行 `make check` 时仍跑 fmt + clippy + workspace debug 全量测试 + parity,不改变 Makefile 的命令实现;parity 只在有本机语料时真跑,否则跳过。`make test` = 先试一次沙箱嵌套(不行就失败,见下条),再 `cd rust && KLOOP_REQUIRE_SEATBELT_TESTS=1 cargo test --locked --workspace`(无真实 API 无 key),`make mock` 可单独运行。`make check-release` 是按需手动运行的 release 检查(fmt + release clippy + release 全量测试 + parity),不自动追加运行(2026-10-10 用户定)。`make check-windows` 同样按需手动运行(msvc 目标的 workspace clippy `-D warnings`,需要 cargo-xwin + LLVM),缺工具时像 parity 一样跳过(2026-11-04 用户定);日常提交不要求 Windows 校验。
  - **测试运行环境**(2026-11-12 按 plan 283 改写,分清对谁成立):测试包含真实 macOS 沙箱(seatbelt)用例,而 macOS 的沙箱不能嵌套,外层只要有限制,内层就报 `sandbox_apply: Operation not permitted`。
    - **在 kloop 里开发**(kloop 自己的模型读到这里):测试照常在 kloop 的沙箱里跑,不需要也没有办法自己脱沙箱。真实 seatbelt 用例在沙箱内(`KLOOP_SANDBOX=seatbelt`)会自动跳过,所以改动涉及沙箱或进程集成时覆盖面会变小;这类改动用 `make test` / `make check` 做完整检查。它们开跑前先试一次嵌套,在沙箱里会立即失败,由 kloop 询问用户是否在沙箱外重跑(可按项目记住)。
    - **在外部 agent 执行器里**(执行器自带执行沙箱):`make test`、包含它的 `make check`、手动运行的 release 测试,以及涉及真实 seatbelt 的针对性测试,都要在本机终端或经批准的**执行器沙箱之外**运行。按执行器权限规则申请,不得绕过审批;这不是关闭 kloop 自身沙箱,也不是放宽测试断言。
  - 真实 API 的代理和 key 问用户要,勿写进任何提交文件。
- **引用外部代码只写结论,不写坐标**(2026-09-21 定,之前为公开清过一次):私有/闭源项目的文件路径与行号、符号名、二进制指纹(SHA、大小、byte 偏移)、内部服务名及其实测数字(延迟、用量)、对方的提示词与工具描述原文、以及运行捕获,**一律不进仓库**——docs、代码注释、提交信息同等适用。判据是**读者能不能自己打开它**:公开 OSS(`refs/codex` 等 Apache/MIT)照常写 `file:line`,因为任何人都能去核;打不开的一律换成中性描述("被改的那个适配器"、"领域层的契约"),**论证靠形状不靠坐标**——一条脱离那个仓库就没有意义的引用,本来也不是论据。个人路径写 `~` 或 `<repo>`,不写 `/Users/<name>`。
- **风格**:format! 内联变量;match 尽量穷尽;避免 bool 位置参数(必要时 /*param*/ 注释);测试整对象断言优先;新增行为必须带测试;注释只写代码看不出来的约束。
- **用户偏好**:中文交流,短句增量澄清,别用多选项问卷,一次问一个点。
