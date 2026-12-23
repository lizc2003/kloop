# Plan 329 — CLI：补扫第 5 批的发现

> 2026-12-17 立；✅ 2026-12-22 完成。来源：plan 323 第 5 批补扫（cli 的 `main.rs`、`args.rs`、`provider_config.rs`、`user_config.rs`、
> `headless.rs`、`plain.rs`、`ui.rs`、`web.rs`、`mcp.rs`、`mcp/lifecycle.rs`、`mcp/tools.rs`、`mcp/resources.rs`）。读代码确认，未运行。
> 行号是 2026-12-17 的读数，开工先按函数定位。

`user_config.rs`、`plain.rs`、`ui.rs`、`web.rs`、`mcp/resources.rs` 没有发现问题。plain 前端里，Ctrl+C 打断审批提示时，
被丢弃的是整个 gated future；已经排队的那一行留给 REPL，注释里写明了。resource 读出的图片在 `McpResourceContent::parse`
里校验过 base64，总量受 `MAX_READ_BYTES` 限制。TUI 在 MCP 启动任务结束前不接受输入，所以慢服务器拖住快服务器的
就绪时间，不会另外造成问题。

**更正 plan 328**：plan 328 第 2 节说「rewind 改用暂存路径以后，`fork_session` 只剩测试在用」。这不对：CLI 的 `--fork`
（`args.rs` 的 `open_history`）也调用它。plan 328 那一段已经改过来了，见下面的 1.1。

## 1. 错漏

### 1.1 `--fork` 不校验来源会话，还给副本盖上当前格式版本（中低；把握高；✅ 2026-12-21 随 plan 328 完成）

- 位置：`args.rs` 的 `open_history`，`SessionChoice::Fork` 分支（约 626–640 行），调用 core `rollout/sessions.rs` 的
  `fork_session`（约 258–271 行）。后者只做 `intact_lines` 和 `checked_fork_cut`，不调用 `validate_session_lines`；
  `fork_lines`（约 389 行）把副本的第一行标成当前的 `SESSION_FORMAT_VERSION`。server 的 `stage_fork_for_writing`
  （约 317 行）在复制之前就做了校验。
- 触发一：来源会话是旧格式写的，行的形状还能反序列化，变的只是语义（版本号正是为这种情况设的）。`resume`、
  `thread/read` 都会拒绝它（「unsupported session format version」），`kloop --fork <id>` 却会复制出一份标着当前版本的
  文件，然后正常恢复。版本门被绕过去了，这也和「不考虑兼容性：旧数据按原有失败路径失效」的约定相反。
- 触发二：来源会话的路由时间线或信封校验不通过。`fork_session` 照样写出新文件，接着 `resume_session` 失败，
  `open_history` 带着错误返回，却不删这个文件。它成了最新的、有内容的会话，下一次 `kloop -c` 会选中它，再失败一次。
- 建议：CLI 的 `--fork` 改用 `stage_fork_for_writing(src, cut, dir, /*source_is_live*/ false)`，接着
  `recover_for_writing`，确认一切就绪后再 `publish`，和 server 走同一条路。**和 plan 328 第 2、3 节（rewind 改走
  暂存路径）放在一个会话里做**；两处都改完后，`fork_session` 只剩测试在用，删掉或改成 `#[cfg(test)]`。
- 回归：来源会话第一行标着不受支持的版本号，`--fork` 报错，会话目录里不出现新文件（已实现：CLI
  `args::tests::forking_an_unsupported_format_fails_and_leaves_no_file`，见 plan 328 完成记录）。

### 1.2 `app-server --mock` 的每个回合都只回「mock exhausted」（低；把握高；意图开工时确认）

- 位置：`main.rs` 的 `serve_config_factory`（约 494–555 行）用 server 的 catalog 覆盖了每个线程 Config 里的
  `provider_catalog` 和 `provider_route`。mock 模式下，这个 catalog 来自 `ResolvedProviderSettings::mock()`
  （`provider_config.rs` 约 66–80 行），里面是 `Provider::mock(Vec::new())`，脚本是空的。`config_from_settings` 在 mock
  分支（`startup.rs` 约 1235 行）为每个线程建了一个带 `mock_demo_turns()` 的 provider，随即被丢弃。
- DESIGN `running.md` 写的是「`app-server --mock` # keyless: scripted provider behind the protocol」。实际上
  `thread/start` 之后发的任何 `turn/start`，助手都只回一句「mock exhausted」。唯一的集成测试
  （`cli/tests/mock_hermetic.rs`）只发到 `thread/start`，所以没发现。plan 92 让 catalog/read 与线程 Config 共用同一个
  catalog，这是那次改动的副作用。
- 另外，catalog 里的 mock provider 是进程内共享的一个实例；就算给它填上脚本，多个线程也会共同消耗同一个队列。
- 建议：先确认意图。如果 server 的 mock 应该跑演示脚本，就让 mock catalog 的工厂在每次解析路由时新建一个带演示脚本
  的 provider；否则把 DESIGN 那一行改成实际行为。
- 回归：如果选前者，在 `mock_hermetic` 里补一个 `turn/start`，断言回合跑完了演示脚本。

### 1.3 启动时只检查初始 provider 的 effort 是否与模型声明矛盾（低；把握高）

- 位置：`provider_config.rs` 的 `resolve_table`（约 233–251 行）。注释给出的理由是：声明过的 effort 集合是用户测试过的
  结论，与之矛盾就是配置写错了，启动时发现好过第一个回合里收到 400。这个理由对每个 profile 都成立，代码却只检查了
  `provider` 指向的那一个。
- 触发：`providers.b.effort = "max"`，而 `b` 的默认模型在 `[models."<id>"]` 里只声明了 `["low", "high"]`。启动通过；
  `/provider b` 之后的第一个回合才收到 provider 的 400（`switch_with` 的注释写明切换时不替模型做判断）。
- 建议：对每个 profile 检查它的 `effort` 和默认模型；要不要连 `models` 白名单里每个声明过 efforts 的模型一起查，
  开工时定。
- 回归：非初始 profile 的 effort 与其默认模型的声明矛盾时，`resolve_table` 报错并点出 profile 名。

### 1.4 plan 172 的遗留：注释和一个只剩测试在构造的枚举值还在讲环境变量（低；把握高）

plan 172 规定 provider 相关的设置只能来自 `~/.kloop/config.toml`，不能来自环境变量。下面这些地方还按旧规则写：

- `provider_config.rs` 的模块文档（约 3–5 行）说「Environment variables may select a new session's initial route」，
  和同一文件 `resolve_table` 的文档（约 155–158 行）「No environment variable names a provider…」矛盾。
- `Profile::auth` 的文档（约 107–110 行）：「`None` is a profile whose secret can only come from the environment」。
  现在 `None` 就是没写凭据，这个 profile 会一直处于不可用状态。
- `optional_integer` 的文档（约 663–665 行）：「`KLOOP_CONTEXT_WINDOW=0` means off」。
- `main.rs` 约 254 行：「`model_provider`/`model` (and their env overrides)」。
- core `config.rs` 的 `ContextBudgetSource`（约 268–276 行）：文档说 `Pinned` 是「`KLOOP_CONTEXT_WINDOW` named it」。在整个
  workspace 里查过，生产代码从不构造 `Pinned`，启动时总是 `Catalog`；构造它的只有 core `config.rs` 的测试、
  `tools::testutil` 和 cli `headless.rs` 的测试。
- 建议：改写这几段注释；`Pinned` 在文档里写明是「固定窗口的测试夹具」，或者直接标 `#[cfg(test)]`（`match` 里对应的
  分支一起加）。

### 1.5 代码注释里有闭源参考的文件路径与行号（规范；把握高）

- `cli/src/headless.rs` 约 44 行（`main.tsx:1030-1061`）和 `core/src/hooks.rs` 约 86 行（`hooks.ts:1779`）。按 AGENTS.md，
  读者打不开的项目不写坐标，改成中性描述（「对照产品的非交互入口」之类）。
- `docs/` 下用 `git grep -nE "[A-Za-z0-9_]+\.tsx?:[0-9]+" -- docs` 能找到约 127 处、分布在约 30 个文件里，多数在较早的
  plan（17、24、29、34b、206…），里面混着公开项目（如 pi）和闭源项目的坐标。要不要清理历史文档，**开工时问用户**。

### 1.6 小问题（nit）

- `args.rs` 约 229 行：未知参数的报错列出了全部标志，唯独漏了 `--worktree`，而 help 里有它。
- 模式标志的冲突处理不一致：`--headless --serve` 会报错，`--serve --plain`、`--headless --plain` 却静默选一个
  （serve 和 headless 优先）。要么都报错，要么在 help 里写明优先级。

## 2. 可合并的重复

- `args.rs` 里有两套会话行渲染：`session_line`（约 334–354 行，`--list-sessions` 用）和 `session_title`/`session_badge`
  （约 508–522 行，选择器用）。空标题的文案一个是「(no messages yet)」、一个是「(no prompt yet)」，来源标记的格式
  也各写一份。合成一套。
- `mcp/tools.rs` 的 `retry_tool_refresh_with_delays`（约 806–822 行，`#[cfg(test)]`）把 `refresh_with_delays` 的重试循环
  抄了一份，测试 `tool_refresh_retries_transient_failures_with_a_bound` 测的是这份拷贝。生产循环已经由约 1376 行那条
  测试覆盖（一次重试后进入 `RetryExhausted`）。删掉辅助函数和这条测试；如果要保留「第三次成功」这个场景，就让它
  直接驱动 `refresh_with_delays`。

## 验收

- 1.1、1.3 各补一条回归，只跑相关的过滤用例；1.1 和 plan 328 第 2、3 节一起实现，同步 DESIGN `sessions.md` 里 fork
  的那一段。
- 1.2 按确认的意图改代码或改 DESIGN `running.md`。
- 1.4、1.5 只改注释，不改行为；1.5 的文档清理范围先问用户。
- 开工时先确认 1.2 的意图和 1.5 的范围。

## 完成记录（2026-12-22）

- 1.2：server `--mock` 确认应跑演示脚本。`serve_config_factory` 的 mock 分支保留 `config_from_settings` 为每个线程新建的
  带 `mock_demo_turns()` 的 catalog/provider，不再被进程级空脚本 catalog 覆盖；`mock_hermetic` 补 `turn/start`，断言
  回合完成、跑出演示脚本输出且没有「mock exhausted」。同步 DESIGN `running.md` 注明每线程独立脚本。
- 1.3：`resolve_table` 对每个 profile 的 `effort` 校验其白名单里所有声明过 `efforts` 的模型（含默认模型），错误点出
  `providers.<id>.effort` 与模型；只读本地 `[models]` 声明，不连 API。补
  `declared_efforts_gate_every_profile_and_allowlisted_model`，同步 `running.md` 的启动校验说明。
- 1.4：改写 `provider_config.rs` 模块、`Profile::auth`、`optional_integer` 注释、`main.rs` 路由注释；`core/config.rs` 的
  `ContextBudgetSource`/`Pinned` 改为固定窗口测试夹具的说明并更新测试名/注释；顺带修正 `startup.rs` 的 budget 注释。
- 1.5：`headless.rs`、`hooks.rs` 两处闭源坐标改为中性描述；历史 `docs/` 坐标按用户决定保留。
- 1.6：未知参数提示补 `--worktree[=<name>]`；`--serve --plain`、`--headless --plain` 与 `--headless --serve` 一样报错，补
  解析测试与未知参数提示断言。
- 2：`args.rs` 的 `session_title`/`session_badge` 收成一套，`--list-sessions` 与选择器共用，空标题统一为
  `(no prompt yet)`；删除 `mcp/tools.rs` 的测试专用 `retry_tool_refresh_with_delays` 及对应测试，改由生产
  `refresh_with_delays` 覆盖「两次瞬时失败后第三次成功」。
- 验证：`cargo test --locked -p kloop --bin kloop`（186 项）、
  `cargo test --locked -p kloop --test mock_hermetic`、
  `cargo test --locked -p kloop-core --lib switching_provider_re_derives_the_budget_unless_it_was_pinned` 通过；
  `cargo fmt --all -- --check`、`git diff --check` 通过；未跑 clippy、parity、真实 API 与 Windows。

## 复审修订（2026-12-22）

- `--mock` 的演示脚本会调真实 bash，原先 `ShellLoginEnv::none()` 让它走 `-lc` 并读本机登录配置。新增
  `ShellLoginEnv::isolated()`：非登录 `-c`（zsh 加 `-f`）、无回放、移除 `BASH_ENV`/`ENV`；mock 运行时使用它。
  `mock_hermetic` 写入带哨兵的 `~/.profile` 并设 `BASH_ENV`，断言它们不出现在输出。同步 DESIGN `shell.md`。
- `mock_hermetic` 在同一 server 进程里开两个线程，各自跑完演示脚本，防回退到进程级共享脚本。
- MCP 重试测试给每条 `tools/list` 与 refresh 任务等待加 5 秒超时，少一次重试会失败而不是挂起。
- 更正 DESIGN `running.md`：`efforts` 与 `thinking_budget` 互斥，后者接受预算键加 `none` 作为允许集合。

## 收窄启动校验（2026-12-23）

实际配置中同一 profile 可以列出接受不同推理档位的模型。第 1.3 节的启动校验收回到每个 profile 的默认模型，已有的显式档位
选择仍按目标模型校验。回归覆盖默认模型接受 `xhigh`、备用模型档位集不含 `xhigh` 时启动成功，以及未选中 profile 的默认模型
确实不接受其配置档位时仍报错。

打开指定模型、切换路由时自动带入 profile 档位，以及从回执重建路由，都按实际模型的声明筛选配置档位。声明冲突时用 `unset`，
采样省略 effort 字段。server 读取落盘路由也按该规则投影。回归通过 `/model m3` 切到备用模型，核对路由重建和随后采样的档位。
