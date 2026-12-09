# Plan 312 — 调度器读盘失败后继续运转；文件锁收成标准库一份 ✅

> 2026-12-08 立；2026-12-09 已实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。第 1 节读代码推出，第 2、3 节重复已核对。

## 1. 调度 worker 不能因一次读盘失败停摆

- `core/src/scheduler.rs` 的 `run_worker` 每轮调 `horizon()`，后者经 `self.list()` 同时读会话任务和 durable store。
- store 读失败时取 `Horizon::default()`，即 deadline 为 None、`durable_jobs` 为 false。worker 于是进入
  "只等 `notify_change`"分支，之后只有再 create/delete 任务才会醒来。失败经 `last_failure` 去重，只在 inbox 报一次。
- 场景：durable store 暂时不可读一次（并发替换、权限抖动），本会话所有 cron 与 loop wakeup 都停止触发，
  包括 session-only 的任务。
- 做法：失败时仍用内存里的 `session_jobs` 算 deadline，durable 部分按 `STORE_POLL_MS` 重试。store 恢复后照常 claim。
  durable 任务在 store 不可读期间不触发，即保留 fail closed。

## 2. 文件锁

- `core/src/state_lock.rs` 已经在用标准库的 `File::lock` / `try_lock` / `unlock`，跨平台，没有 unsafe。另外三处是手写的：
  - `core/src/scheduler/store.rs`：`lock_store_file` / `unlock_store_file`，用 rustix flock、Windows unsafe `LockFileEx`，
    其它平台另有分支；
  - `cli/src/private_store/unix.rs`、`windows.rs`、`fallback.rs`：`lock_file` / `unlock_file`，Windows 那段与 scheduler
    逐字相同。
- 做法：都改成 `File::lock`，或直接复用 `StateLock`。锁随 guard drop 释放，省掉显式 unlock 的错误路径。
  rustix 若只剩其它用途就保留。

## 3. CLI 私有存储里同一处的整理（与第 2 节同文件）

- `unix.rs` 的 `open_private_dir_with_flags` 与 `open_private_dir_at_with_flags` 错误映射逐行相同。
  `inspect_private_file` 的根目录处理与组件循环也是一段的两份。
  根目录改用 `openat(CWD, …)` 后，路径版可以删掉。
- 三个平台文件各自重复 `Dir` 包装和"打开父目录 + `*_at`"的路径版包装。模块注释说平台无关的逻辑都在 `private_store.rs`，
  现状正相反。平台层只导出 `*_at` 原语，包装写一次。
- 原子写把旧文件完整读两遍只为校验：路径版先 `read_private_string`，`write_private_atomic_at` 再读一次。
  改成只做一次 fstat 校验。

## 验收

- 调度器测试：注入一次 store 读失败。会话任务照常按时触发；store 恢复后 durable 任务触发；失败提示只出现一次。
- private_store 与 scheduler store 的现有测试通过。Windows 分支用 `make check-windows` 或 `cargo xwin check` 编译，
  缺工具就在提交信息里写明。

## 完成记录（2026-12-09）

- **调度器**：`Horizon` 的 `durable_jobs` 改为 `poll_store`；`horizon()` 读 store 失败时不再返回
  `Horizon::default()`，而是用内存里的 `session_jobs` 算 deadline 并置 `poll_store`，worker 按
  `STORE_POLL_MS` 重试。durable 部分仍 fail closed，恢复后下一次事务照常 claim。失败提示仍按
  `last_failure` 去重。
- **文件锁**：`core/src/scheduler/store.rs` 与 CLI 三份平台实现都改用 `std::fs::File::lock`；锁随
  文件关闭释放，删掉显式 unlock 及 Windows unsafe `LockFileEx`/`UnlockFileEx`。
- **private_store**：平台文件只导出 `Dir` 类型与 `open_dir_path`/`ensure_dir_path`/`*_at` 原语；
  逐级遍历、路径包装、`PrivateDir` 与 `ExclusiveFileLock` 统一放在 `private_store.rs`。unix 的
  路径版目录打开改用 `openat(CWD, ...)`，与 `_at` 版共用一个打开函数；`inspect_private_file`
  的根目录与组件循环共用 `inspect_dir_entry`。原子写只在打开既有文件后做一次 `validate_private_file`，
  不再先整份读取。
- **验证**：`cargo test -p kloop-core --lib scheduler::`（28 项，含新增
  `a_store_read_failure_keeps_session_jobs_firing_and_retries_until_recovery`）、
  `cargo test -p kloop --bin kloop private_store::`（5 项）、`project_store::`（15 项）、
  `mcp_auth::`（22 项）、`cargo fmt --all`；`cargo xwin check -p kloop --bin kloop
  --target x86_64-pc-windows-msvc` 通过。`make check-windows` 仍被 `kloop-mcp` 既有 clippy 错误
  与 `core/tools/bash.rs` 测试里既有的 `run_foreground` 参数不匹配挡住，不是本次改动。

## 复审修订（2026-12-09）

- **Windows `ensure_dir_path` 返回了父目录。** 通用包装把要确保的目标目录传进来，Windows 实现却
  打开祖父目录、确保并返回父目录，于是项目权限与 OAuth 存储被写到 `~` 下。改为打开
  `path.parent()`、按 `path.file_name()` 创建并返回目标目录；现有目录往返测试重新打开
  `PrivateDir::open(root, ...)` 时能发现位置错误。本机只做了交叉编译，未在 Windows 实机运行。
- **fallback 补回末级目录复查。** `Dir` 只是路径，读写和打开锁文件前重新 `inspect_private_dir`，
  保持末级目录被换成符号链接时拒绝访问；本机用临时桩 crate 对 fallback 文件做了类型检查。
- **调度器回归测试改为能区分两个 deadline。** 先推进到会话任务截止前 10 秒，让失败轮算出下一个
  deadline，再推进这 10 秒；只靠 15 秒轮询的实现不会在第二次推进时醒来。测试改用已有的
  `ManualClock`，删除多余的替身时钟，并改正教训 470。把 fallback horizon 临时改成忽略会话任务
  后，该用例确实在第二次推进超时失败，随后已还原。
