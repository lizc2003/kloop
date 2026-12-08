# Plan 312 — 调度器读盘失败后继续运转；文件锁收成标准库一份

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。第 1 节读代码推出，第 2、3 节重复已核对。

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
