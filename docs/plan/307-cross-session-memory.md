# Plan 307 — 跨会话记忆

> 2026-11-20 立；2026-12-07 实现。
> 状态：✅ 形态 A 已完成。全局层与后台抽取未做，见文末。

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

## 未做（后续可另立计划）

- 用户级全局记忆层（跨项目偏好）。当前 `user` 类型仍存在项目目录里，对齐 Claude Code 的项目级
  自动记忆；换仓库需要重新积累。
- codex 式后台抽取与合并。当前只有模型显式写，不额外消耗启动请求。
