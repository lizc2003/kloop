# Plan 290 — seatbelt 补上两个能绕过写限制的 fcntl

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 04e4d2b40f）。
> 状态：待实现。行号是 2026-11-20 的读数。与 plan 289 改同一组文件，不要并行。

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
