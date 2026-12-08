# Plan 318 — codemode：确定性检查、根级调用与 meta 字符串

> 2026-12-08 立；待实现。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。均来自分领域审查报告，**待复核**。

## 1. Workflow 的确定性检查漏了 `performance.now()`

- `codemode/src/lib.rs` 的 prelude 只清掉 `Date` 与 `Math.random`，静态检查也只认这两个。若引擎默认提供 `performance`，
  workflow 就能读到时间，破坏"确定性恢复"。
- 开工第一步：在 codemode 测试里求值 `typeof performance`，确认引擎是否暴露它。
- 做法：prelude 里 `globalThis.performance = undefined`，或建 context 时不加对应 intrinsic；静态检查补上 `performance` 标识符。

## 2. 有 helper 回调在跑时，根级的 `agent()` / `parallel()` / `pipeline()` 被拒

- 区分根级调用与 helper 内调用用的是全局计数器 `__activeScopes`：只要还有 helper 回调没结束，根级调用一律被拒，
  而根级调用的 call_id 本来就是确定的。
- **开工时定**：这是有意的限制，还是误伤。有意就在 DESIGN 写明；误伤就改用调用点自带的作用域标识，不再用全局计数器。

## 3. meta 字符串的转义解错

- `decode_js_string` 对 `\u` / `\x` / `\0` / 续行等转义静默解错，例如 `é` 解成 `u00e9`。
- 做法：支持 `\uXXXX`、`\u{…}`、`\xHH`、`\0`，或对未知转义直接报错并列出支持的转义。

## 4. 风格

- `run_js` 的两个 bool 位置参数（`true, false` / `false, true`）在调用点没有注释。改成 `enum JsSurface { Program, Workflow }`，
  由它决定是否安装 tools / phase。

## 验收

- workflow 里使用 `performance.now()` 在静态检查阶段被拒，运行时也拿不到。
- 第 2 条按决定补测试或补 DESIGN。
- meta 字符串转义单测。
- 现有 codemode 与 workflow 测试通过。
