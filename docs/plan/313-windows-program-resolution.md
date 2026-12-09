# Plan 313 — Windows 命令名解析：PATHEXT 与搜索顺序 ✅

> 2026-12-08 立；2026-12-09 已实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。解析逻辑已读代码复核；Node 安装目录的内容是常识判断，未在 Windows 实机看过。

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

## 完成记录（2026-12-09）

- `resolve_relative` 删除 cwd 搜索，裸名按 `PROGRAM_EXTENSIONS = ["com", "exe", "bat", "cmd"]` 在 PATH 每个目录内
  依次尝试，未命中就原样返回让 `CreateProcessW` 报错；带分隔符仍相对 cwd，显式扩展名仍只查原名。扩展名清单只收
  这四个，因为 spawner 只执行得了它们（`.exe`/`.com` 直接，`.bat`/`.cmd` 经 `cmd.exe`）；PATHEXT 里的 `.vbs`/`.js`
  等交给 `CreateProcessW` 会得到 `ERROR_BAD_EXE_FORMAT`。初版没有读取环境变量里的 PATHEXT，复审后改为读取但保留
  这一过滤，见下。
- 第 3 条确认无需改动：std 的 Windows 实现在 `resolve_exe` 之后检测 `.bat`/`.cmd` 并改用 `cmd.exe` 加
  `make_bat_command_line`；kloop 自己的 `process_tree/windows.rs` 不经过 std spawn，早已在
  `application_and_command_line` 里对 batch 脚本走 `cmd.exe` 和 `batch.rs` 的转义。
- 附带两项按低把握、与本任务无关且本机无法验证，暂缓：Unix pgid 复用窗口与 Windows `wait()` 常驻阻塞线程。
- 验证：新增/改写 4 项解析单测后 `cargo test -p kloop-process-spawn --lib resolve` 6 项通过；
  `cargo fmt -p kloop-process-spawn --check`、`cargo clippy -p kloop-process-spawn --all-targets -- -D warnings`、
  `cargo xwin check -p kloop-process-spawn --target x86_64-pc-windows-msvc --all-targets` 通过。Node 的 `npx.cmd`
  与 MCP stdio 的实机启动仍未在 Windows 上跑过。

## 复审修订（2026-12-09）

三条都是真的，按复审意见修：

- **`.cmd` 经 cmd.exe 启动后仍会回落到项目目录搜索。** MCP 子进程的 cwd 是项目目录，cmd.exe 默认在 PATH
  之前搜 cwd，所以即使 kloop 从可信 PATH 找到 `npx.cmd`，脚本里的裸名 `node` 仍可能命中仓库里的
  `node.exe`。batch 子进程的环境块现在强制加 `NoDefaultCurrentDirectoryInExePath=1`，且在 `env_remove`
  之后写入，配置里删掉或改成别的值都关不掉。
- **扩展名顺序改为读子进程的 `PATHEXT`。** `resolve_program` 多收一个 `path_ext_env`，MCP 从配置 env 里的
  `PATHEXT` 取值，缺省继承；解析时只保留 spawner 执行得了的四种并按子进程顺序去重。`PATHEXT` 只列
  `.EXE` 时，同目录的 `.cmd` 不再抢在后面的 `.exe` 前；列出的扩展名全都不受支持时裸名直接不解析，不回落到
  默认清单。
- **相对 `PATH` 项解析出的相对路径会让 spawner 拒绝。** `resolve_relative` 现在先用 child cwd 把相对
  `PATH` 项绝对化再查找，既保持 Windows 的语义，也让后续候选不会因为前一项返回相对路径而全部走不到。

验证：解析单测 8 项（新增 `the_child_pathext_decides_order_and_membership`、
`a_relative_path_entry_is_resolved_against_the_child_cwd`）通过；Windows 侧新增
`batch_children_disable_the_cwd_command_search`，本机只做 `cargo xwin check --all-targets` 编译，未运行。
`cargo clippy -p kloop-process-spawn --all-targets -- -D warnings`、`cargo check -p kloop-mcp` 通过；
`kloop-mcp` 的 `-D warnings` 仍被 `lib.rs` 既有的 `if_same_then_else` 挡住。

## 复审修订二（2026-12-09）

- **空 `PATH` 项等于 cwd。** Rust 的 Windows `split_paths` 会保留空项（包括末尾分隔符产生的空项），
  旧循环把空项与 child cwd 拼接后就在项目目录里查找裸命令；现在显式跳过空项。Windows 的语义确实是
  空项搜索 cwd，但这正是本解析器要避免的搜索，按安全目标偏离。
- **大小写不同的重复 env 键。** 配置 env 是大小写敏感的 `BTreeMap`，子进程环境块却是大小写不敏感的
  后写覆盖；`PATHEXT` 与 `Pathext` 同时存在时，解析器和子进程会拿到不同的值。新增
  `configured_env`，按子进程环境块的规则取升序迭代中的最后一个匹配键，`PATH` 也走同一规则。
- **盘符相对项仍可能挡住后续候选。** `cwd.join("D:bin")` 在 Windows 上仍是 `D:bin`，命中后 spawner
  会以相对路径拒绝。现在拼接后再检查一次绝对性，仍相对（盘符相对）的项直接跳过，继续查后面的项。

验证：解析单测 9 项（新增 `an_empty_path_entry_does_not_reopen_the_cwd`）、MCP
`configured_env_matches_the_value_the_child_keeps` 通过；`cargo fmt --check`、process-spawn
clippy `-D warnings`、`cargo xwin check --all-targets` 通过。盘符相对项没有能在本机运行的分支测试，
只有交叉编译；Windows 实机仍未跑。

## 复审修订三（2026-12-09）

Windows stdio MCP 启动时从配置或父进程取生效的 `PATH`，保留绝对目录及其原有顺序。裸名解析和
子进程环境共用过滤后的值。全部目录被过滤时传空值，避免重新继承原来的 `PATH`。显式命令路径
仍可相对项目目录。

回归覆盖绝对目录顺序、空项和各类相对目录过滤，以及 Windows 上 batch 服务器收到的 `PATH`
和脚本内部的裸命令查找。batch 回归可在 Windows 上用
`cargo test --locked -p kloop-mcp --lib batch_server_uses_the_filtered_path_for_its_own_lookup` 运行。

验证：macOS 上 `cargo test --locked -p kloop-mcp --lib stdio::wire_tests` 通过 12 项，
`cargo fmt -p kloop-mcp --check` 和 `cargo xwin check --locked -p kloop-mcp --target
x86_64-pc-windows-msvc --all-targets` 通过。Windows batch 回归已交叉编译，实机待运行。

## 复审修订四（2026-12-09）：根相对项与 Unix 同类问题

- **Windows 只保留 `is_absolute` 会误删根相对项。** `\tools` 是当前盘符根，不是 cwd；改为
  `has_root()` 的项按 child cwd 绝对化后保留，`D:tools`、`.`、空项仍丢弃。这样既不放宽项目目录
  搜索，也不让合法的 `\tools` 配置从能启动变成启动失败。
- **Unix 有同一类问题。** `execvp` 的空 `PATH` 项和相对项都按 child cwd 解析，MCP 的 cwd 又是项目
  目录。现在 Unix 走同一份 `absolute_search_path` 过滤，`resolve_program` 在 Unix 上只从绝对
  `PATH` 项里找第一个可执行文件（跳过不可执行的候选，和 `execvp` 一致），返回绝对路径；解析不到
  绝对路径时直接返回带上下文的错误，不再把裸名交给 spawner。
- **Unix 过滤结果为空时不能写 `PATH=""`**：那在 `execvp` 里等于当前目录。改为 `env_remove("PATH")`，
  子进程退回系统默认的绝对搜索路径。配置 env 的 `PATH` 在 Unix 上按大小写精确匹配
  （`configured_path`）；Windows 保持大小写不敏感、后写覆盖的规则。
- 验证：process-spawn 24 项（resolve 11 项，含 `unix_bare_names_come_from_absolute_path_entries`
  与 `unix_skips_non_executable_candidates_like_execvp`）、mcp `stdio::wire_tests` 13 项（含更新后的
  `absolute_search_path_keeps_absolute_and_rooted_entries_in_order` 与
  `configured_path_is_case_sensitive_on_unix`）、`cargo fmt --check`、process-spawn clippy
  `-D warnings`、`cargo xwin check --all-targets` 通过。Unix 端到端没有起真实 MCP 子进程，Windows 实机
  仍未运行。

## 复审修订五（2026-12-09）：Unix 兜底 PATH 与可执行性判定

- **过滤为空时不能移除 `PATH`。** macOS 自带 Bash 在 `PATH` 未设置时会补一个可能包含 `.` 的默认值，
  以绝对路径启动的包装脚本仍会从项目目录找裸命令。Unix 现在统一给子进程写一份绝对兜底
  `FALLBACK_PATH = "/usr/bin:/bin"`；父进程没有 `PATH` 时也走这份值，裸名启动不再直接失败。
  非空时仍使用过滤后的实际目录。
- **可执行性判定改用 `access(X_OK)`。** 只看 `mode & 0o111` 会选中当前用户无权执行的候选（例如别人
  拥有的 0700 文件），而 `execvp` 遇到 `EACCES` 会继续查后面的目录；现在用 `access` 按当前用户的实际权限判断，
  仍然先要求是普通文件。
- 回归：`unix_empty_search_path_falls_back_to_absolute_directories` 覆盖空结果与保留绝对目录；
  `unix_skips_non_executable_candidates_like_execvp` 继续覆盖跳过无执行位候选。验证：
  `cargo test -p kloop-process-spawn` 24 项、`cargo test -p kloop-mcp --lib` 90 项、
  `cargo fmt --check`、process-spawn clippy `-D warnings`、`cargo xwin check --all-targets` 通过。
  Unix 端到端未起真实 MCP 子进程，Windows 实机仍未运行。

## 复审修订六（2026-12-09）：Unix 不再预解析裸名

本节取代复审修订四/五里的 Unix 预解析与 `access(X_OK)` 判定。

- **预解析会丢掉 `execvp` 的继续搜索。** `access(X_OK)` 只能确认权限：脚本的 `#!` 解释器被删掉时权限检查
  仍通过，kloop 选定该绝对路径后 execve 返回 `ENOENT`，启动立即失败；原来的 `execvp` 会继续查后面的
  `PATH` 目录。
- **做法：Unix 只保留过滤后的 `PATH`，裸名直接交给 spawner。** 去掉了 `resolve_program` 的 Unix 解析分支、
  `resolve_unix` / `is_executable_file` 及其两个用例。Unix 分支只写 `PATH`（过滤值为空或父进程没有
  `PATH` 时写绝对兜底 `/usr/bin:/bin`），由 `execvp` 按实际执行结果决定是否继续。Rust std 在 `PATH` 被
  修改后走 fork+exec，并先把子进程环境设为 `environ` 再调用 `execvp`，所以搜索用的就是我们写入的这份值。
- 验证：process-spawn 22 项、mcp `--lib` 90 项（含兜底 PATH 用例）、`cargo fmt --check`、process-spawn
  clippy `-D warnings`、`cargo xwin check --all-targets` 通过。Unix 端到端未起真实 MCP 子进程，Windows
  实机仍未运行。
