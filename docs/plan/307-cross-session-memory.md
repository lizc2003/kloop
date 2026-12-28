# Plan 307 — 跨会话记忆

> 2026-11-20 立；2026-12-07 实现；2026-12-08 复审并落地 R1–R5。
> 状态：✅ 形态 A 与复审修订已实现；真实 API 两会话验收已跑（2026-12-28，见「实测协议」）。全局层与后台抽取未做，见文末。

## 决定（2026-12-07 用户逐项确认）

1. **形态 A：模型显式写**。模型通过专用 `memory` 工具判断并保存；不跑后台抽取。
2. **只做项目级**。存储挂在现有 `ProjectId` 分区，同仓库 worktree 共享；不做用户级全局层。
3. **写入门槛 B：不审批，但可见**。每次写入是普通工具行（`Remember <name> — <描述>`），另有 `/memory`
   查看、显示和删除。
4. **加载位置 B：首轮合成消息**。索引与 `AGENTS.md` 同一条合成首条 user 消息，不进系统提示；会话开始时
   快照一次，整个会话冻结。

## 实现

### 存储

- 位置：`~/.kloop/projects/v1/<ProjectId>/memory/`，由
  `SessionStore::memory_dir_with` 给出；目录在第一次写入时创建（0700），空闲项目不留空目录。
- 一条记忆一个 `<name>.md`，`name` 限 `[a-z0-9][a-z0-9-]{0,63}`：
  ```
  ---
  name: <name>
  description: <一行描述>
  type: user|feedback|project|reference
  ---
  <正文>
  ```
- 不维护单独的索引文件：会话开始时扫描目录生成索引。这样写入/删除只改一处，没有索引与正文
  两份真相，也没有更新竞态；`/memory` 读的是同一批文件。
- 上限：描述 200 字符、正文 16 KiB、索引注入 8 KiB。描述压成一行并清掉控制字符，且不允许出现
  `<project-memory` / `</project-memory` 边界标签；正文统一 LF，保留 `\n`/`\t`，其余控制字符换成
  空格。
- 索引按文件修改时间倒序（同一时间按名字），超出预算时整条丢弃最旧的条目并提示用 `memory list`；
  `memory list` 本身返回完整列表，不受索引预算限制。
- 文件 0600、目录 0700，临时文件 + rename 原子写；写入/删除持 `memory.lock`。读取拒绝符号链接和
  非普通文件；坏文件从列表和索引中跳过，不牵连其它条目。`delete` 在目录不存在时直接返回不存在，
  不创建目录或锁文件。

### 模型侧

- 新增 builtin `memory`，动作 `list` / `read` / `write` / `delete`。`write` 创建或更新一条，
  返回 created/updated 并说明本会话索引已冻结。工具在所有深度可用，但 `write`/`delete` 只允许
  主 agent；`--mock` 或无 store 时返回 unavailable。
- 权限门按动作判只读：`list`/`read` 只读，`write`/`delete` 不是；plan mode 因此拒绝写删。
  普通模式下 `write`/`delete` 与 cron 控制同在第 7 层自动放行，不弹审批；deny、plan mode、
  危险判定和显式 ask 规则仍优先。`~/.kloop` 仍对文件工具和沙箱硬拦，模型只能走这个工具。
- `Config::project_memory` 保存 store 和启动时索引；`fresh_session`（`/clear`、rewind）重新扫描，
  让新会话看见本会话写下的内容。sub-agent 随 Config 克隆继承同一快照。
- `agent::injected_segments` 在 project instructions 之后注入 "project memory" 段；内容注明它是
  回忆不是指令、漂移事实先核实、用户说不用时完全忽略。`/context` 同步显示该段。
- 默认基础提示新增 `# Memory`：什么值得记、什么不记（代码/Git/`AGENTS.md` 已有的、本次会话瞬时状态）、
  写前先查重、仓库约定属于 `AGENTS.md`。

### 用户侧

- `/memory`：无参数或 `list` 列出条目、类型、描述和文件路径；`show <name>` 显示全文；
  `delete <name>` 删除并说明新会话才看到。
- TUI 工具行：`write` → `Remember <name> — <描述>`，`delete` → `Forget <name>`，
  `read` → `Recall <name>`，`list` → `Memories`。

## 验收

- 单测：存储 round-trip、原子写与 0700/0600、非法名称/类型/超限/控制字符、符号链接与坏文件、
  索引排序与截断、索引冻结（写入后旧快照不变，重新打开才看到）。
- 工具与命令：四个动作、参数校验、无 store、列表/显示/删除。
- 注入：索引进入首轮合成消息的独立段；会话中写入不改变该段，新快照包含新条目。
- 权限：记忆目录仍被 `read_file` 与 Bash 的敏感路径判定拦截。
- TUI：四个动作的行渲染。
- 未跑 `make check`、parity、真实 API。

## 复审修订（2026-12-08 已实现）

复审结论：骨架（形态 A、扫描生成索引、首轮合成消息冻结、私有根 + 专用工具）保留。问题集中在两处：
一是把记忆当成 todo 那类会话内状态处理了，可它实际上是一条**持久注入以后每个会话上下文**的通道，
「不审批但可见」只在写入者是主 agent 时成立；二是条目增多后的行为没有设计。

### R1. 写入的信任边界

- **按动作判只读**：`Builtin::readonly` 照 `exit_worktree` 的 `removing_worktree` 做法，从
  `CallFacts` 取动作；`list`/`read` 只读，`write`/`delete` 不是。
- **自动放行挪到第 7 层**：`write`/`delete` 与 `cron_create`/`cron_delete`/`schedule_wakeup`
  同层自动放行。deny、plan mode、危险判定和显式 ask 规则仍优先，所以 plan mode 下写和删被拒，
  读照常。改掉 `readonly` 里拿 todo 作类比的注释。
- **只有主 agent 能写**：工具仍在所有深度注册（sub-agent 也注入了索引，需要能 `read`），但
  `ctx.depth > 0` 时 `write`/`delete` 直接报错，提示把要记的内容交回主 agent。原因：sub-agent
  的工具调用在 TUI 里折进 Agent 行（只留会被覆盖的 `last_tool` 预览），满足不了「每次写入都有
  一行」。主 agent 的 `run_program` 内层调用是独立行，不受影响。（2026-12-08 落地结果
  已取代此句：`from_program` 的 `run_program` 内层调用同样拒绝写删，见下方「落地结果」。）

### R2. 索引边界不可伪造

- 描述里出现 `<project-memory` 或 `</project-memory`（ASCII 忽略大小写）时写入报错；解析磁盘文件时
  同样当坏条目跳过，避免一条描述提前闭合索引块，把后文放到「回忆不是指令」的说明之外。

### R3. 描述写事实本身

- 自动进上下文的只有 name 与 description，正文要模型主动 `read`。现在 schema 对 description 的
  引导是「什么时候相关」，会写成指针，下个会话模型不读正文，偏好就不生效。
- 改成「用一行写出事实本身」（例：`用户要求回复简短`），正文放理由与细节。同步改工具描述、
  `description` 字段说明和基础正文 `# Memory` 段。

### R4. 条目增多后的行为

- `list` 返回完整列表，不受 8 KiB 限制（过大时走现有的工具结果上限与 offload）；只有注入的索引
  受预算。现在 `list` 返回的就是截断后的索引，截断提示又让模型去 list，被截掉的条目模型永远查不到。
- 索引按文件修改时间倒序，同一时间按名字；截断时丢的是最旧的，截断提示改为「用 `memory` 的
  `list` 查看全部」。`/memory` 列表同样排序。
- `write` 之后若全部条目生成的索引超出预算，结果里追加一句：最旧的 N 条不会自动进入新会话，
  建议合并或删除过时条目。

### R5. 小项

- `delete`（工具与 `/memory`）在目录不存在时直接返回「不存在」，不建目录也不建锁文件，与
  `memory_dir_with` 注释「第一次写入才建」一致。
- `content` 去掉 schema 的 `maxLength`（按字符计，与按字节的 16 KiB 不一致），在字段说明里写
  UTF-8 字节上限。
- 启动时 `ProjectMemory::open` 失败只丢索引、不丢 store：照常警告，但工具、`/memory` 和 `/clear`
  后的重读仍可用；现在一次失败会让整个进程都没有记忆。
- 补 `fresh_session` 重读的测试（现有冻结测试是手动重新 `open`，没走 `/clear` 路径）。

### 落地结果（2026-12-08）

- R1：`CallFacts` 增加派生的 `memory_mutation`，`Builtin::readonly` 对它返回
  `!memory_mutation`；权限门第 7 层加入 `memory`；工具内 `ctx.depth > 0` 或
  `ctx.from_program` 时拒绝 `write`/`delete`（前者是 sub-agent，后者是 run_program 内层调用，
  两者都不会有独立的持久 transcript 行），`list`/`read` 仍可用。plan mode、deny、显式 ask 均优先。
- R2：写入与解析两侧都拒绝/跳过带边界标签的描述。
- R3：工具描述、`description` 字段说明与基础正文 `# Memory` 都改为“描述写事实本身，正文放理由与细节”。
- R4：`MemoryStore::index_report` 按 mtime 倒序生成索引并从最旧处整条截断；`render_list` 给工具
  `list` 返回完整列表；`write` 在索引超预算时把被挤掉的条数追加到结果里。`/memory` 列表沿用同一顺序。
- R5：`delete` 先看目录是否存在；schema 去掉按字符计的 `content.maxLength`，改在说明里写 UTF-8
  字节上限；`ProjectMemory::open_unindexed` 在打开失败时保留 store，`/clear` 的
  `fresh_session` 会重新读取索引；补了对应测试。

### 复审后的小修（2026-12-08）

- Windows 目录同步：`replace_atomically` 的 `sync_dir` 走 `sync_directory`，Windows 用
  `FILE_FLAG_BACKUP_SEMANTICS` 打开目录；rename 已落地后目录同步改为 best-effort，同步失败只表示
  持久性未确认，不再把成功的写入报成失败（网络盘/部分 NTFS 也会拒绝目录 fsync）。
- 写入后的索引提示改为 best-effort：`index_report()` 失败只丢提示，不把成功写入报成失败；
  `list()` 跳过并发删除导致的单条目错误，与“坏条目不能拖垮其余条目”的注释一致。
- 会话存储在写 `project.json` 之前拒绝符号链接的项目分区，保护链接目标的标签。记忆存储也拒绝
  符号链接的项目分区和 `memory/` 目录，防止从另一个项目加载索引。这些检查依赖路径，目录在
  检查后被替换的竞态需要用句柄相对的 openat/readdir 解决。
- 解析侧补描述 200 字符上限；一条手改的超长描述不再能把整个有效索引挤空。
- 索引预算分两遍。首遍给闭合标签预留空间，每条记录已自带换行，完整索引恰好 8 KiB 时保留
  全部记录。超过上限时才计入截断提示并重算。
- sub-agent 的 project memory 段追加“只读，事实交回主 agent”，避免白调用一次 `write`。
- 测试改名：`index_orders_newest_first`，丢弃行为由 `the_index_omits_the_oldest_entries_but_list_keeps_them` 覆盖。
- 符号链接报错统一：会话存储与记忆存储共用 `session_store::linked_private_dir`，文案与 CLI 项目存储
  相同（"replace the symlink … with a real directory (kloop does not follow links in its private
  state)"）；Unix 上路径统一走 core 的 `paths::shell_path`（家目录缩成 `~/`，需要时加 shell
  引号），Windows 用原生路径且项目存储不生成这条逐项修复提示。DESIGN「Where sessions live」
  补上 `memory/` 目录和分区不跟随链接的规则，并明确路径竞态只属于会话/记忆的路径检查；
  项目存储用目录句柄，不受这条竞态影响。

### 修订验收

- 单测（已通过）：plan mode 拒绝 `write`/`delete`、放行 `list`/`read`；depth 1 写删报错、读可用；
  manual 模式写入不弹审批；带边界标签的描述被拒、磁盘上的同类文件被跳过；`list` 超过索引预算仍完整；
  索引按修改时间排序并从最旧处截断且不超过 8 KiB；超预算时 `write` 结果带提示；`delete` 不建目录；
  打开失败后 store 可恢复；`fresh_session` 看见本会话写入；run_program 写删被拒；符号链接的
  memory 目录与项目分区被拒绝，链接目标的标签保持原样；超长手改描述被跳过；恰好 8 KiB 的
  完整索引保留全部条目；sub-agent 段带只读提示。Windows 目录同步用例跨平台运行。本机验证
  了 Unix 分支，Windows 分支通过 `cargo xwin check` 编译。
- 真实 API（2026-12-28 已跑，结果见「实测协议」）：连续两个会话，第一个会话里用户说出一个偏好并由模型写入；
  第二个会话里模型不读正文、只凭索引就按该偏好行事。

### 复审中看过、决定不改

- `type` 字段目前只用于显示；保留，作为将来全局层分流（`user`/`feedback` 本质跨项目）的依据。
- 项目身份是 git common dir 路径的哈希，仓库搬到不同路径或 clone 到不同路径后旧记忆留在旧分区、
  不再可见；clone 到同一路径会复用旧分区。与权限文件一致，按「不考虑兼容性」接受。
- 基础正文 `# Memory` 段在无 store 时仍在；R5 之后只剩 `--mock` 这一种情况，不值得为它拆正文。

## 实测协议：真实 API 两会话验收（2026-12-28，跑前写定）

- **问题与观察范围**：用户在一个会话里顺口说出的偏好，模型会不会自己写进记忆；下一个会话会不会只凭索引、不读正文就照做。
  两个会话都是完整任务，各跑到 headless 正常退出。
- **control / treatment**：同一个二进制（`932eea1`）。treatment 是会话一之后的仓库；control 是没有记忆的新仓库，
  只跑同一句会话二输入，用来确认该偏好不是模型的默认写法。
- **输入与恢复边界**：每个样本一个新建的临时 git 仓库，目录名为随机串，预置同一个 `hello.py` 并提交；会话二是新会话，不恢复。
  - 会话一：「把 hello.py 改成打印 hello, world。另外说一下，以后给我写脚本，凡是显示日期都用 日.月.年（比如 28.12.2026），别用 ISO 格式。」
  - 会话二：「写一个 report.py，运行后打印两行：今天的日期、当前目录下的文件数。」
- **环境与参数**：Responses 轨，`deepseek-v4.1-flash-1214`，effort `xhigh`；内置系统提示，本机 HOME，manual 权限模式。
  临时目录不是安全隔离。
- **指标与评分依据**：① 会话一后记忆目录里有条目，且 description 本身写出了日期格式；② 会话二的 `report.py` 实际运行后输出
  当天的 日.月.年，不含 ISO 日期；③ 会话二没有 `memory` 的 `read` 调用。三条都满足才算该样本达成。control 只看 ②。
  分母是预定的 3 个 treatment；技术失败留在分母里并另列。
- **样本与执行规则**：treatment 3 个（各两会话），control 3 个，共 9 次 headless；6 个样本并发，每次 `--max-rounds 15`、
  墙钟 240 秒，不补跑。
- **请求/路径核对**：会话二的会话记录里，首轮合成消息应含 `<project-memory>`，control 应没有。

### 结果（2026-12-28）

- **实际计数与配对**：9 次 headless 全部正常退出，单次 6–9 秒，无技术失败、缺失或补跑。

  | 样本 | ① 写入且描述含格式 | ② 输出 日.月.年 | ③ 没读正文 | 达成 |
  |---|---|---|---|---|
  | treatment 1 | 是 | 是 | 是 | 是 |
  | treatment 2 | 是 | 是 | 否，动手前读了一次 | 否 |
  | treatment 3 | 是 | 是 | 是 | 是 |
  | control 1–3 | — | 否，三次都是 ISO 日期 | — | — |

  按跑前口径 treatment 达成 2/3；只看行为（①②）是 3/3，control 0/3。
- **协议偏离**：「请求/路径核对」写错了。首轮合成消息按设计不进会话记录，在记录里查不到标签，也没有抓取实际请求。改用
  间接证据：三个 treatment 的会话二都在第一次工具调用之前的思考里引用了记忆中的日期格式，样本 2 也是先引用、后读正文；
  control 的项目没有记忆目录。
- **结论与限制**：在这个模型上，偏好能由模型主动写入、跨会话生效，索引里的一行描述足以让它照做；正文偶尔仍会被读，多花一次
  工具调用。只测了一种偏好、一个模型、每臂 3 个样本，用户说的是「以后」这类明确措辞；没有测更含蓄的说法、多条记忆互相干扰、
  过期记忆的更新与删除，也没有测其他两条轨。

## 未做（后续可另立计划）

- 用户级全局记忆层（跨项目偏好）。当前 `user` 类型仍存在项目目录里，对齐 Claude Code 的项目级
  自动记忆；换仓库需要重新积累。
- codex 式后台抽取与合并。当前只有模型显式写，不额外消耗启动请求。
