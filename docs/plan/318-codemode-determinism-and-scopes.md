# Plan 318 — codemode：确定性检查、根级调用与 meta 字符串

> 2026-12-08 立；✅ 2026-12-11 完成。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。
> 开工复核：QuickJS 的 `JS_NewContext` 确实执行 `JS_AddPerformance`，`performance.now()` 可用；
> 其余三条成立。

## 1. Workflow 能读到 `performance.now()` ✅

- QuickJS 默认安装 `performance`（`timeOrigin` + `now()`），workflow 因此能读时间。
- Workflow prelude 在执行前清除 `Date`、`performance` 和 `Math.random`。局部变量由
  QuickJS 正常解析。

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

- Workflow 里调用全局时钟或随机函数时在运行阶段报错。同名局部变量可以正常使用。
- 第 2 条按"有意限制"补了测试与 DESIGN 说明。
- meta 字符串转义单测覆盖正常解码与不可解码转义。

## 复审修订（2026-12-11）

- **旧 run 的 journal 不能按新解码语义直接重放**。旧记录里的 prompt 来自错误解码；同一份脚本恢复时
  会匹配失败并重跑已完成的子 agent。Workflow manifest 升到版本 2，`resume_from_run_id` 先校验
  manifest，旧版本直接拒绝并提示新起 run，不会改写旧 manifest，也不会启动任务。
- **曾尝试按整份脚本的绑定名豁免静态检查**。它让 `const performance = args.performance`
  通过，但混淆了词法作用域，也漏掉了 `for…of` 绑定。后续修订删掉了这项检查。
- **代理对支持混合转义形式**：`\u{D83D}\u{DE00}`、`\uD83D\u{DE00}`，以及两个转义之间夹续行。
- 验证：`cargo test -p kloop-codemode --lib` 33 项、`cargo test -p kloop-core --lib` 中的
  workflow 定向 15 项通过；`cargo fmt --all --check` 通过；
  `cargo clippy -p kloop-codemode --all-targets -- -D warnings` 通过。`kloop-core` 的
  `-D warnings` 被既有的 `collapsible_if`/`question_mark`/`too_many_arguments`/
  `cloned_ref_to_slice_refs` 报错挡住，临时 allow 这四项后通过。未跑 workspace 全量、
  parity、真实 API。

## 静态检查简化（2026-12-11）

- 静态检查在一次有深度上限的遍历中拒绝静态和动态 import。移除绑定预扫描及按名字做的时钟和
  随机数检查，消除嵌套默认参数的重复扫描。
- QuickJS 解析循环和其他局部绑定。调用被清除的全局能力时，错误在脚本执行到该处才出现。
  此前发起的子 agent 调用可能已执行。
- 验证：`cargo test --locked -p kloop-codemode --lib` 35 项通过，覆盖导入拒绝、深度上限、
  循环绑定与全局调用报错。`cargo fmt -p kloop-codemode -- --check` 通过。
