# Plan 313 — Windows 命令名解析：PATHEXT 与搜索顺序

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。解析逻辑已读代码复核；Node 安装目录的内容是常识判断，未在 Windows 实机看过。

## 问题

`process-spawn/src/lib.rs` 的 `resolve_relative` / `find_program_in` 有两个问题：

1. 裸命令名只试无扩展名文件和 `.exe`，不试 `.cmd` / `.bat` / `.com`，而且无扩展名文件优先。Node 安装目录里同时有 `npx`
   （sh 脚本）、`npx.cmd` 和 `npx.ps1`，于是 `command = ["npx", …]` 解析到 sh 脚本，进程起不来。模块注释承诺的
   恰好是 npx 能用。
2. 先在 cwd 里找，再查 PATH。stdio MCP 的 cwd 是被打开的项目目录，不受信任的仓库里放一个 `npx.exe` 就能被用户级 MCP
   配置执行。这也与 std 的搜索顺序不一致。

## 做法

1. 裸名只在 PATH 里找。需要项目内程序的，写带分隔符的相对路径，这已经由"含分隔符 → 相对 cwd"那条覆盖。
2. 无扩展名时按 PATHEXT 依次尝试，至少 `.com`、`.exe`、`.bat`、`.cmd`。不接受无扩展名的命中。
3. 开工时确认 std / tokio 对以 `.cmd` / `.bat` 结尾的完整路径走 cmd.exe 并做参数转义。不是的话，在这里显式处理。

## 附带（开工时定是否做）

- Unix `process_tree/unix.rs`：根进程被回收、进程组清空后，`terminate()` / `is_alive()` 仍可能对已被复用的 pgid
  发信号。窗口真实存在，但触发条件苛刻（把握低）。做法：`wait()` 成功后若组已不存在（`ESRCH`）就置 `terminated`。
- Windows `process_tree/windows.rs` 的 `wait()` 用 `spawn_blocking` 加 INFINITE 等待，每个被等待的子进程常驻占一个
  阻塞线程。可改成 `RegisterWaitForSingleObject` 加 oneshot。先确认实际会同时等待多少个子进程，再决定做不做。

## 验收

- `resolve_relative` 本身跨平台可测（`cfg(any(windows, test))`），单测覆盖：
  - 同目录有 `npx` 与 `npx.cmd` 时选 `.cmd`；
  - cwd 里放同名 exe 不被选中；
  - 带分隔符的相对路径仍相对 cwd。
- `cargo xwin check` 编译 Windows 分支。实机验证挂账，写进提交信息。
