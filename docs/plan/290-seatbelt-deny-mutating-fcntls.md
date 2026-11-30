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
  `(with message)` 的 tag 变换由现有 `a_tagged_profile_marks_every_deny_rule` 锁定；初版真实用例用无 tag
  profile（复审后改为带 tag，见下节）。
- **验证**：真实 seatbelt 用例在 kloop 沙箱外（`KLOOP_REQUIRE_SEATBELT_TESTS=1`）实跑通过；profile 形状与
  tag 变换两个单元用例在沙箱内通过。未跑全量 `make check`、parity、真实 API。

## 复审修正（2026-11-30）

审查先后指出六处问题，均成立：argv 重复、夹具不在写保护里、阳性对照缺门禁、只读描述符归因不足、
日志分类的影响写窄、donor 位置写错。修正如下，唯一仍未闭环的是带 tag 的真实用例沙箱外复跑：

- **重复的 argv**：`child_args` 又放了一次测试二进制路径，而 `seatbelt_prefix` 已经把 program 放在 `--` 后，
  实际 argv 是 `<exe> <exe> --exact …`。libtest 把多余的位置参数当作过滤器（与另一个过滤器取或），碰巧
  命中 `fcntl_child` 才没有报错。已删掉重复路径，`child_args` 只保留 libtest 参数。
- **夹具不在写保护里**：`tempfile::tempdir()` 建在 `$TMPDIR`，而工作区策略默认允许写 `$TMPDIR` 与 `/tmp`，
  所以 receiver 在 workspace 那轮其实可写；canary 虽在 `.git/hooks`，也没有断言普通写会被拒。现在 canary 与
  receiver 两个写目标都在 `workspace/.git/hooks`（donor 仍在 `workspace/donor`，由可写的 donor 向受保护的
  receiver 搬运 extent），子进程先断言 canary 与 receiver 的 `write(true).open` 返回 `EPERM`，再跑 fcntl。
- **EPERM 归因**：拒绝用例开头先做两组阳性对照：读写描述符（即使 OS 日后自己禁掉只读描述符上的改动也仍
  可用）与**只读描述符**（和拒绝用例完全一致的打开方式）。对照放在同一个用例里而不是独立 `#[test]`，这样
  按完整测试名单独重跑拒绝用例时也会先验证归因。只读一组断言的是“不得返回 `EPERM`”，不限定成功或某个具体
  errno：未来内核若改成 `EBADF`/`EACCES` 也不会误红，而 seatbelt 的 `EPERM` 仍然只可能来自规则。本机实测
  两组都返回 0（含 110）。阳性对照的子进程继承外层沙箱，新版 kloop 的 profile 本身就拒绝这两个命令，因此
  整条用例走与其他真实 seatbelt 用例相同的 `skip_nested_seatbelt_test` 门禁（复审前一版曾漏掉，会在自举开发
  时把普通 `cargo test` 弄红并触发升级提示）。
- **tag**：真实用例与 `the_generated_profile_is_accepted_by_sandbox_exec` 都改成带 tag 的 profile（生产
  Bash 的形态，`(with message …)` 会重写每条 deny）。tag 形态的 `sandbox-exec` 解析此前已核对过；行为复跑
  见下。
- **已知限制，未改**：`classify_logged` 只认 `file-write*`/`network-*`/`file-read`，`system-fcntl` 拒绝不会
  进入日志分类。它没有可授权的对象，归成 write 会弹一个解除不了这条拒绝的目录授权。反过来说，同一次运行里
  只要有别的目录写/网络/读拒绝被日志分类，`classify_logged` 就优先于输出文本（`judge_denial`），即使命令把
  `Operation not permitted` 打出来，kloop 也可能先请求一个对 system-fcntl 无效的授权；只有既没有已分类的
  日志拒绝、输出里也看不出拒绝时，才完全看不到。

验证（复审修正）：两组阳性对照在并入拒绝用例之前，用 `KLOOP_SANDBOX=` 临时绕过测试门禁、在尚未带新规则的
kloop 沙箱内实测，均返回 0；`sandbox::` 单元用例通过，`cargo clippy -p kloop-core --all-targets -D warnings`
干净。合并后，带 tag 的完整用例（含两组阳性对照与两种策略）已在 kloop 沙箱外实跑通过：
`cd rust && KLOOP_REQUIRE_SEATBELT_TESTS=1 cargo test -p kloop-core --lib mutating_fcntl`。修复前的无 tag
版本也曾红→绿。
