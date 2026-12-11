# Plan 318 — codemode：确定性检查、根级调用与 meta 字符串

> 2026-12-08 立；✅ 2026-12-11 完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。
> 开工复核：QuickJS 的 `JS_NewContext` 确实执行 `JS_AddPerformance`，`performance.now()` 可用；
> 其余三条成立。

## 1. Workflow 的确定性检查漏了 `performance.now()` ✅

- QuickJS 默认安装 `performance`（`timeOrigin` + `now()`），workflow 因此能读时间。
- 已做：静态检查把未局部绑定的 `Date` 和 `performance` 标识符拒绝；workflow prelude 另外把
  `globalThis.performance` 置 `undefined`（与 `Date` 一样），间接写法也拿不到时钟。
  错误文案补上 performance。

## 2. 有 helper 回调在跑时，根级的 `agent()` / `parallel()` / `pipeline()` 被拒 ✅

- **决定：有意的限制**。QuickJS 没有 async context，`await` 之后无法区分回调续体与根级续体；
  去掉全局计数器就会让 helper 内漏用的全局调用拿到依赖完成顺序的 id，破坏确定性恢复。
  因此保留 fail-closed，只在 DESIGN 写明：根级调用要先 `await` 完 helper；未 await 的
  helper 在跑时根级调用同样被拒。新增测试覆盖"被拒 + helper 完成后恢复"。

## 3. meta 字符串的转义解错 ✅

- `decode_js_string` 改为按 JS 字面量语义解码：`\n \r \t \b \f \v`、`\0`（后跟数字则报
  八进制不支持）、`\1`–`\9` 拒绝、`\xHH`、`\uXXXX`（代理对合并）、`\u{...}`、续行
  （`\` + LF/CRLF/U+2028/U+2029）；其他转义按 NonEscapeCharacter 原样保留。
  孤立代理、越界码点、截断或非法十六进制都报错，不再静默解成 `u00e9`。

## 4. 风格 ✅

- `run_js` 的 `tools_enabled` / `phase_enabled` 两个 bool 换成 `enum JsSurface { Program, Workflow }`；
  `install_host_functions` 按 surface 决定装 `__call_tool` 还是 `__phase`。

## 验收 ✅

- workflow 里 `performance.now()` 在静态检查阶段被拒，`globalThis.performance` 运行时为 undefined。
- 第 2 条按"有意限制"补了测试与 DESIGN 说明。
- meta 字符串转义单测覆盖正常解码与不可解码转义。

## 复审修订（2026-12-11）

- **旧 run 的 journal 不能按新解码语义直接重放**。旧记录里的 prompt 来自错误解码；同一份脚本恢复时
  会匹配失败并重跑已完成的子 agent。Workflow manifest 升到版本 2，`resume_from_run_id` 先校验
  manifest，旧版本直接拒绝并提示新起 run，不会改写旧 manifest，也不会启动任务。
- **静态检查豁免局部绑定**。先收集脚本里声明/参数绑定的名字；`Date`/`performance` 标识符与
  `Math.random` 只在对应名字未被局部绑定时拒绝，`const performance = args.performance` 不再误拒。
  运行时清除全局仍是最终保证。
- **代理对支持混合转义形式**：`\u{D83D}\u{DE00}`、`\uD83D\u{DE00}`，以及两个转义之间夹续行。
- 验证：`cargo test -p kloop-codemode --lib` 33 项、`cargo test -p kloop-core --lib` 中的
  workflow 定向 15 项通过；`cargo fmt --all --check` 通过；
  `cargo clippy -p kloop-codemode --all-targets -- -D warnings` 通过。`kloop-core` 的
  `-D warnings` 被既有的 `collapsible_if`/`question_mark`/`too_many_arguments`/
  `cloned_ref_to_slice_refs` 报错挡住，临时 allow 这四项后通过。未跑 workspace 全量、
  parity、真实 API。
