# Plan 290 — seatbelt 补上两个能绕过写限制的 fcntl ✅

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 04e4d2b40f）。
> 状态：已实现（2026-11-30）。行号是 2026-11-20 的读数。与 plan 289 改同一组文件，不要并行。

## 问题

macOS 的 `F_MAKECOMPRESSED`（fcntl 命令 80）和 `F_TRANSFEREXTENTS`（110）能通过**只读**文件描述符改动
文件，绕过 `file-write*` 与 `file-ioctl` 限制。codex 的结论是 `(deny default)` 的 profile 也管不到它们，
必须显式拒绝；他们在文件系统策略没有全盘写权限时加了 `(deny system-fcntl (fcntl-command 80 110))`，并有
macOS 实测用例：只读与工作区写两种策略下两个操作都返回 `EPERM`、文件内容与元数据不变，无限制的对照组则成功。

kloop 的 `core/src/sandbox/seatbelt_base.sbpl` 里没有任何 fcntl 规则（grep 无结果）。`.git/hooks`、
`.git/config`、`.kloop`、凭据目录的只读保护都依赖写限制，这两个 fcntl 正好绕过去。

**待复核**：没有在 kloop 的 profile 下实测；第 1 步就是确认。

## 开工先问用户

无。规则只在应用 seatbelt 时生效，不改变不进沙箱的路径。

## 做法

1. 先写真实 seatbelt 用例：在 kloop 的 profile 下，子进程以只读方式打开一个受保护的文件，分别调用这两个
   fcntl，断言当前 profile 下**能**改动（红）。子进程的写法参照 codex 的公开用例（它用测试二进制自身作子进程），
   不引入 C 编译或 Python 依赖。
2. 在 base profile 加 `(deny system-fcntl (fcntl-command 80 110))`。立项时没看到 kloop 有"沙箱内全盘
   可写"的模式，因此打算无条件加；开工先核对，若有这种模式，照 codex 的条件只在非全盘可写时加。
3. DESIGN「OS sandbox」节在 profile 组成处补一句，写明这条规则存在的原因。

## 验收

- 第 1 步的用例转绿：两个 fcntl 返回 `EPERM`，文件内容与元数据不变；同一用例里普通读与工作区写照常。
- 真实 seatbelt 用例在外部执行器沙箱之外运行。

## 完成（2026-11-30）

- **实测先红**：新用例 `sandbox::mutating_fcntl_tests::restricted_profiles_deny_mutating_fcntls_through_read_only_descriptors`
  在未加规则的 profile 下失败——只读描述符调用 `fcntl(fd, 80, generation)` 返回 0（`F_TRANSFEREXTENTS`
  的结果被前一个断言挡住，未单独看到）。
- **规则**：`SEATBELT_MUTATING_FCNTL_DENY` 作为独立 section 紧跟 base policy，所有 profile（含 plan 只读与
  kloop 自己的只读 git）都带上。kloop 没有“沙箱内全盘可写”模式（bypass 不套 profile），所以无条件加就是
  codex 那个“非全盘可写”的条件。
- **用例**：canary 放在 `workspace/.git/hooks/canary`（工作区写策略下本来也写不进去的地方），donor 预分配
  64 KiB EOF 之外 extent；父进程用 `seatbelt_command` 分别套只读策略与工作区写策略，重执行测试二进制自身
  （`--exact …::fcntl_child --ignored`）做子进程。子进程断言两个 fcntl 都返回 `EPERM`、普通读正常、工作区
  写策略下普通写正常（只读策略下写被拒）。父进程断言三个夹具文件的内容、blocks、flags、mtime、ctime 全不变。
  `(with message)` 的 tag 变换由现有 `a_tagged_profile_marks_every_deny_rule` 锁定；真实用例按仓库惯例用无 tag
  profile。
- **验证**：真实 seatbelt 用例在 kloop 沙箱外（`KLOOP_REQUIRE_SEATBELT_TESTS=1`）实跑通过；profile 形状与
  tag 变换两个单元用例在沙箱内通过。未跑全量 `make check`、parity、真实 API。
