# Plan 306 — 子目录的 AGENTS.md 按需加载

> 2026-11-20 立。来源：功能缺口核对（HANDOFF「〇⁶」节）；接 plan 32 片 3 的挂账。
> 状态：✅ 2026-12-07。完成记录见文末；行号是 2026-11-20 的读数。

## 问题

kloop 只加载从 git 根到 cwd 这一条链上的 `AGENTS.md`、`.kloop/rules/*.md`、`AGENTS.local.md`
（DESIGN「Project context」节；`cli/src/context.rs:92` `discover_instruction_files`、`:311` `project_dirs`）。
cwd 以下各子目录的说明永远不会加载：在 monorepo 根目录开会话，模型去改 `crates/tui/` 下的文件时，
`crates/tui/AGENTS.md` 里的局部约定它看不到。

本机就有项目这样组织：coda 有 2 个子目录 `AGENTS.md`，opencode 系的几个仓库各有 5–6 个。
Claude Code 的做法是：读到哪个子目录的文件，就把那里的说明附进上下文。

plan 32 当年把这一片挂账，原因是 kloop 的指令放在"每次请求刷新的合成 user 消息"里，懒加载要在工具执行时
动态往里加内容，会改动缓存前缀。plan 203 的文件补回给了一个更合适的做法：内容写进历史并持久化，
不放进每次请求的前缀。

## 开工先问用户（一次问一个）

1. 子目录里加载哪些（推荐与启动时相同的三层：`AGENTS.md`、`.kloop/rules/*.md`、`AGENTS.local.md`）。
2. 范围（推荐：git 根以内、不在启动链上的任何目录。cwd 是子目录时，兄弟目录也算）。
3. 预算（启动时总共 32 KiB；按需加载另设单次上限和会话总上限）。

## 做法

1. `read_file`、`edit_file`、`write_file`、`notebook_edit` 访问某个路径时，找出该文件所在目录到启动链之间、
   还没加载过的目录里的说明文件。
2. 把它们附在**这次工具结果的末尾**，标明来源目录，随历史持久化；不进系统提示，也不进每次请求的合成消息，
   缓存前缀因此不变。
3. "已加载"集合从历史的结构化附件里推导，不另存状态：压缩把附件折叠掉之后，下次访问自然会重新加载；
   resume 与 fork 也不需要额外处理。
4. 安全规则与启动加载完全一致，复用同一套读取代码：不跟随出界的符号链接、只读普通文件、有界读、`@import`
   规则相同（plan 246）；不受信任的工作区不加载（与启动时的行为一致，开工核对）。
5. DESIGN「Project context」节改写；`docs/capability-report.md` 第 10 节那一行销账。

## 验收

- 单测：读子目录文件时附上该目录的说明，且只附一次；启动链上已加载的不重复；压缩后再次访问会重新附上；
  出界符号链接与 FIFO 被拒；预算截断有标记；连续两轮请求的前缀字节不变。
- cli context、core 文件工具局部用例。

## 实施记录（2026-12-07）

开工时三个问题按用户决定收敛：

1. **只加载 `AGENTS.md`**。`.kloop/rules/*.md` 与 `AGENTS.local.md` 仍只在启动链上生效。
2. **范围**：git 根以内（无 git 根则 cwd）；启动链上的目录跳过；cwd 是子目录时兄弟目录也算。
   出界路径（含符号链接解析后的目标）不读。
3. **预算**：单次 8 KiB、会话 32 KiB，按历史里当前仍存在的附件字节计；压缩折掉后额度
   自动释放。

实现：

- 指令发现从 `cli/src/context.rs` 移到 `core/src/instructions.rs`，启动链与按需加载共用
  同一套代码；`discover_instruction_files` 仍按原顺序和警告输出。读取改为普通文件检查 +
  有界读 + Unix 非阻塞打开，FIFO、目录、非 UTF-8 一律跳过；有界读在字符中间截断时只接受
  尾部不完整序列（这是截断造成的），中间坏字节仍整份跳过。`cli/src/context.rs` 只保留
  环境、Git 快照与 `gather`。
- 懒加载在 `agent::Turn::dispatch_round` 里、工具结果落历史之前执行。只认成功的
  `read_file`/`edit_file`/`write_file`/`notebook_edit`，路径经 `normalize_tool_uses` 取
  `path`/`notebook_path`。每个目录的 `AGENTS.md`（展开 `@import`）渲染成
  `<subdirectory-instructions dir="…">…</subdirectory-instructions>`，附在该工具结果末尾。
  同一目录只附一次；已加载集合与已用字节都从历史里的标记扫描得到，不另存状态。
- 附件预算先按单次 8 KiB/会话 32 KiB 取，再按
  `OFFLOAD_CAP_CHARS - 结果已有字符数 - 1` 收紧，避免附件把大读取推过落盘阈值、
  使模型只看到头尾预览。截断落在字符边界，带 `…[truncated to fit the
  subdirectory-instructions budget]` 标记。
- 请求前缀不变：附件只改工具结果，不进系统提示或每次请求的合成首条消息；resume/fork
  直接读历史里的附件，压缩后下次访问会重新加载。
- 未做 cc 的 conditional rules 与 frontmatter `paths` glob（不在本 plan 范围）。

验证：

- `cargo test -p kloop-core --lib instructions::` 24 项：启动链发现（含 `@import`、边界、
  符号链接、rules/local 顺序）、懒加载只附一次、启动链不重复、兄弟/子目录范围、压缩后
  重载、出界符号链接与 FIFO、单次预算截断、大结果仍内联、历史标记回读、失败调用不附。
- 新增 agent 端到端测试：两轮请求的 `messages[..2]` 字节相同，懒加载内容只出现在
  tool_result 里，不进请求前缀。
- `cargo test -p kloop-core --lib` 1587 项、`cargo test -p kloop-server --lib` 29 项、
  `cargo test -p kloop-tui --lib` 409 项、CLI `context::tests` 2 项、`cargo fmt --all`
  通过；三个 crate 的 `cargo check` 通过。未跑 `make check`、parity、真实 API。

## 复审修正（2026-12-07，第二轮）

已修（便宜且直接）：

- **敏感路径**：项目/本地说明及其 `@import` 在 canonicalize 之后、读取之前复用权限门的
  `path_sensitivity(Read)`；命中 `.env*`、凭据目录、rc 文件或 VCS 内部就跳过并告警。
  全局层仍是用户自己的配置，保留原规则。这样仓库不能借 `@import` 绕过 `read_file`
  的硬拒绝。
- **历史扫描**：只扫工具结果，不扫用户/模型正文或摘要；并且先找到结束标记才登记目录。
  没有结束标记的预览或引文既不标记已加载，也不占会话额度。
- **工作区快照**：附件发现改用派发前的 workspace。若这一轮真的切换了 worktree
  （派发前后 cwd/git 根不同），整轮跳过懒加载——无法判断哪个调用属于哪棵树时，
  宁可不附，也不把一棵树的说明挂到另一棵树的文件结果上。
- **预算登记**：渲染器返回实际写进附件的目录，只有这些目录登记为已加载。被预算整个
  截掉的子目录留给同轮下一次访问，不再被父目录的附件冒充。
- **发现阻塞**：会话额度耗尽时在进入 `spawn_blocking` 前直接返回；发现任务最多等
  2 秒，超时就放弃本轮附件，已完成的工具结果照常入历史。取消的轮次不再启动发现。

暂缓：

- **`run_program` 内层文件调用**：脚本里的 `read_file` 结果不直接进历史，附件要么
  被脚本看到、要么得从程序输出里回传。需要先定“program 内层说明是否属于模型上下文”
  这个语义，再动工具桥接；当前只在模型直接发起文件工具时附。

本轮验证：`cargo test -p kloop-core --lib instructions::` 29 项、
`cargo test -p kloop-core --lib` 1592 项、CLI `context::tests` 2 项、`cargo fmt --all`
与 `cargo check -p kloop-core` 通过。

## 复审修正（第三轮）

说明以结构化附件同批保存在工具结果的历史消息里，字段记录工具调用 ID、目录和正文。
目录去重和会话额度从附件字段推导。构造采样、压缩和服务端历史快照时，将说明渲染到对应结果
末尾。落盘与请求精简只处理工具正文，所以预览与占位文本后仍有完整的预算内说明。
恢复和分叉保留同一批附件，压缩折掉消息时释放目录与额度。旧文本标记按普通正文处理。

启动与按需加载共用文件工具的句柄校验，项目说明同时检查原路径和规范路径的敏感性，
拒绝硬链接及解析后发生的目标变更。整轮前后比较工作树世代，覆盖进树后又返回的情况。
按需发现共用四个阻塞名额，满额时直接跳过。等待最多两秒，取消可提前返回，
已开始的阻塞任务持有名额直到退出。

验证通过：core 的 `instructions` 过滤用例 45 项，文件读取用例 12 项，protocol、
provider、server 的库测试分别 20、71、29 项，CLI `context::tests` 2 项与 fmt 检查。
覆盖结果落盘、请求精简、恢复、分叉、压缩清理、工作树往返与取消后保留发现名额。


## 复审修正（第四轮，2026-12-07）

- **非 UTF-8 目录**：附件目录要进持久化结构，而 serde 拒绝非 UTF-8 的 `PathBuf`，
  `History::persist` 会把这类错误当成关闭整个会话落盘的理由。懒加载发现遇到
  `to_str()` 为 `None` 的目录直接跳过；启动链说明不受影响。回归用
  `non_utf8_directories_are_not_persistable` 固定谓词，另有集成用例在沙箱允许创建
  非 UTF-8 名称时走完整路径。
- **本地 TUI 重放**：`cells_from_history` 只读 `Message::content`，不渲染结构化附件；
  服务端快照经 `into_public_projection` 会渲染。这是展示差异，不在本 plan 修。
验证：`cargo test -p kloop-core --lib instructions::` 32 项、`cargo fmt --all` 通过。
