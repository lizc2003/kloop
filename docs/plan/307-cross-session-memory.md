# Plan 307 — 跨会话记忆

> 2026-11-20 立；2026-12-07 实现；2026-12-08 复审。
> 状态：✅ 形态 A 已实现；复审修订（R1–R5）待实现，见「复审修订」。全局层与后台抽取未做，见文末。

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
- 上限：描述 200 字符、正文 16 KiB、索引注入 8 KiB。描述压成一行并清掉控制字符；正文统一 LF，
  保留 `\n`/`\t`，其余控制字符换成空格。
- 文件 0600、目录 0700，临时文件 + rename 原子写；写入/删除持 `memory.lock`。读取拒绝符号链接和
  非普通文件；坏文件从列表和索引中跳过，不牵连其它条目。

### 模型侧

- 新增 builtin `memory`，动作 `list` / `read` / `write` / `delete`。`write` 创建或更新一条，
  返回 created/updated 并说明本会话索引已冻结。工具在所有深度可用，`--mock` 或无 store 时返回
  unavailable。
- 权限门把它当作只读（私有状态内、无用户文件副作用），因此不弹审批；`~/.kloop` 仍对文件工具和
  沙箱硬拦，模型只能走这个工具。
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

## 复审修订（2026-12-08，待实现）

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
  一行」。主 agent 的 `run_program` 内层调用是独立行，不受影响。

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

### 修订验收

- 单测：plan mode 拒绝 `write`/`delete`、放行 `list`/`read`；depth 1 写删报错、读可用；manual
  模式写入不弹审批；带边界标签的描述被拒、磁盘上的同类文件被跳过；`list` 超过索引预算仍完整；
  索引按修改时间排序并从最旧处截断；超预算时 `write` 结果带提示；`delete` 不建目录；打开失败后
  工具仍可用；`fresh_session` 看见本会话写入。
- 真实 API（原计划有、首版验收删掉了，补回；代理和 key 开工时问用户）：连续两个会话，第一个会话里
  用户说出一个偏好并由模型写入；第二个会话里模型不读正文、只凭索引就按该偏好行事。

### 复审中看过、决定不改

- `type` 字段目前只用于显示；保留，作为将来全局层分流（`user`/`feedback` 本质跨项目）的依据。
- 项目身份是 git common dir 路径的哈希，仓库搬家或重新 clone 后旧记忆留在旧分区、不再可见；
  与权限文件一致，按「不考虑兼容性」接受。
- 基础正文 `# Memory` 段在无 store 时仍在；R5 之后只剩 `--mock` 这一种情况，不值得为它拆正文。

## 未做（后续可另立计划）

- 用户级全局记忆层（跨项目偏好）。当前 `user` 类型仍存在项目目录里，对齐 Claude Code 的项目级
  自动记忆；换仓库需要重新积累。
- codex 式后台抽取与合并。当前只有模型显式写，不额外消耗启动请求。
