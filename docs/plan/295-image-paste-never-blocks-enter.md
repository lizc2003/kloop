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

## 复审修正（2026-12-02）

- **打开顺序**：Windows 分支改成先 metadata 判普通文件与大小，再打开，打开后对同一句柄再 `fstat`
  复核；Unix 的 `open` 失败时（域套接字、目录）再 stat 一次，能判定非普通文件就照常给 note。
- **真实大小**：`TooLarge.bytes` 改为 `Option<u64>`；metadata 路径给精确值，读取兜底触发时重新
  `fstat`，虚拟文件拿不到真实长度就只说“超过上限”。读取容量预留 `len + 1` 的 EOF 探测空间。
- **测试**：超限稀疏文件改为 100 MiB，能区分 metadata 拒绝与“读到上限才发现”；新增
  `read_bounded` 用小上限断言读取后游标只前进 `limit + 1`；新增目录、Unix 域套接字与超时用例。
- **超时**：整个阻塞探测放在 10 秒 deadline 下。超时后路径当文本、给 note、`settle_paste` 放行回车；
  迟到结果随 `JoinHandle` 丢弃。阻塞线程本身不能取消，DESIGN 已写明。
- **NFS 之外的相邻缺口**：Ctrl+V 的 `file_list` 读取仍是 `std::fs::read`，另开后续处理。
- **note 去重**：草稿 generation 已变化时只保留“未插入”的 note，不再叠加图片原因。

验证：`cargo test -p kloop-tui --lib paste`（24 项）与 `oversized_image`、`read_bounded`、`regular_png`
通过；clippy 与 fmt 见提交记录。未跑 `make check`、parity、真实 API。

## 复审修正（第二轮，2026-12-02）

- **并发上限**：图片探测最多同时占 4 个阻塞线程；名额由阻塞闭包持有，只有读取真正返回才释放。
  名额满时不 spawn、不排队，路径立即当文本并给 `Busy` note。这样失联挂载最多占 4 个线程，不再
  拖垮共享 blocking pool；已卡住的线程仍无法取消。
- **落地结果**：`App::paste_text_at_reservation` 返回 `PastedText { command, landing }`，外层按
  `ReservationPaste` 判断 note：`Visible`/`Stashed` 才报图片原因，只有 `Gone` 且 generation 变了才报
  “未插入”。翻历史再回来不再误报。
- **测试**：超时用例改为闭包发启动信号并阻塞在 channel 上，测试收到信号后等 `TimedOut`，再放行并等闭包
  结束；新增名额耗尽用例；超限用例直接对已打开句柄调用 `read_image_bytes_from`，断言游标仍为 0。

验证：`cargo test -p kloop-tui --lib` 366 项、`cargo clippy -p kloop-tui --lib --tests -- -D warnings`
与 fmt 通过。未跑 `make check`、parity、真实 API。

## 超时提交回归（2026-12-02）

超时用例在探测阻塞时按回车，经 TUI 的任务结果处理确认提交内容是原路径文本、附件为空，且转录区有超时提示。
测试用独立的 5 秒上限等结果。测试退出时，放行信号的发送端会随之释放，阻塞夹具也能退出。

验证：`cargo test --locked -p kloop-tui --lib paste`（25 项）、`cargo fmt --check --package kloop-tui`。
临时把夹具的探测超时延长到 20 秒，确认用例在 5 秒时报错退出，随后恢复夹具。
