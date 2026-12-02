# Plan 295 — 粘贴图片路径不再卡住回车

> 2026-11-20 立。来源：参考库近期提交复查（HANDOFF「〇⁶」节；codex 1cc3cf8060、opencode ae88eb6a7a）。
> 状态：✅ 已完成（2026-12-02）。行号是 2026-11-20 的读数。与 plan 296、297 都改 `tui/src/lib.rs`，不要并行。

## 问题

TUI 粘贴一段文字时，`tui/src/lib.rs:1066` `image_paste_path` 只看扩展名（png/jpg/jpeg/gif/webp）就当成
图片路径；`load_image_paste`（`:1078`）在 blocking pool 上直接 `std::fs::read`，不看文件类型，也不限大小。
而回车要等所有进行中的粘贴读完（`enter_waits_for_paste`，`:1514`）。

- 粘贴一个名为 `x.png` 的 FIFO：`read` 永远阻塞，回车一直没反应；
- 网络盘上的大文件，或者体积巨大的同名文件：长时间阻塞，并把整个文件读进内存后才发现不是能用的图片。

两个参考库都修过同一处（只接受普通文件、不阻塞地拒绝 FIFO）。

## 开工先问用户

- 路径不是普通文件或超过上限时怎么呈现（推荐：照普通文本粘贴保留这段路径，并给一条 note 说明为什么没当图片）。

## 做法

1. Unix：以 `O_NONBLOCK` 打开后 `fstat`，确认是普通文件、大小不超过上限，再有界读取；Windows：打开前先看
   metadata。上限与图片输入现有的大小上限一致（开工在 `cli/src/image.rs` 与 TUI clipboard 路径里找现有常量，
   没有就定一个并写进 DESIGN）。
2. 不合规时按开工结论回退，并让等待中的回车立即放行。
3. DESIGN「Image input」节补一句。

## 验收

- 单测：FIFO 在超时断言内返回"非普通文件"；超限文件被拒且不整读（读取字节数有上限）；普通 PNG 照常载入。
- TUI 库局部用例。

## 完成（2026-12-02）

用户确认呈现方式：不合规的路径照普通文本留在输入框，并给一条 note；**内容不是图片的普通文件仍静默当文本**。

- 上限沿用 `kloop_core::image::MAX_IMAGE_BYTES`（5 MiB），不另立常量。
- Unix 用 `O_NONBLOCK` 打开后对同一描述符 `fstat`，再检查普通文件与大小；Windows 先看 metadata 再打开。
  读取本身也 `take(limit + 1)` 有界，文件在检查后长大也不会被整读。
- `load_image_paste` 改为 `Result<ImageSource, ImagePasteError>`；`NotAnImage` 静默回退，`NotRegularFile`
  与 `TooLarge` 各带一条 note 说明没当图片的原因。粘贴落地逻辑不变：文本仍替换原先预留的 `[Image #N]`，
  任务返回后 `settle_paste` 让等待中的回车立即继续。
- DESIGN「Image input」节补了这段约束。

验证：`cargo test -p kloop-tui --lib paste`（21 项）、`oversized_image`、`regular_png` 三组局部用例通过；
`cargo clippy -p kloop-tui --lib --tests -- -D warnings` 通过；`cargo fmt --package kloop-tui`。
未跑 `make check`、parity、真实 API。
