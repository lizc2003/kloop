# Plan 315 — 不受信文件读取的防护补齐（剪贴板、拖入路径、技能与命令文件）

> 2026-12-08 立；✅ 已完成（2026-12-09）。来源：2026-12-08 代码扫描（HANDOFF 〇⁷）。
> 前例：plan 295 已给"粘贴图片路径"补了 NONBLOCK、`is_file` 与有界读取，这里补的是当时没走那条路径的入口。

## 1. Ctrl+V 粘贴剪贴板里的文件

- `tui/src/clipboard.rs` 的 `clipboard_image` 对 `file_list()` 里的每个文件直接 `std::fs::read`：
  不限大小、不查文件类型，调用处（`tui/src/lib.rs` 里的 spawn_blocking）也没有超时、不占读取槽。
- 场景：
  - 复制一个几 GB 的文件再按 Ctrl+V，整个文件读进内存；
  - 文件在挂死的网络卷上，读取永远不返回；
  - FIFO 会卡住。
- 做法：逐个文件走 `tui/src/lib.rs` 的 `read_image_bytes`（NONBLOCK 打开、`is_file`、按 `MAX_IMAGE_BYTES` 有界读取），
  外面包 `paste_read_with_timeout`，与拖放粘贴共用同一套。

## 2. 拖入的路径含转义空格或 `file://`（待复核）

- `tui/src/lib.rs` 的 `image_paste_path` 只去首尾引号。很多终端拖入文件时把空格转义成 `\ `，或给出 `file://` URL。
  macOS 截图默认文件名带空格，所以拖入截图这条主路径识别不了。
- 开工第一步：在 Terminal.app、iTerm2 和 Ghostty 各拖一次带空格的截图，记下实际粘贴进来的文本。确认后再改：
  - 没加引号时把 `\<char>` 反转义；
  - 识别 `file://` 并做百分号解码。
  不成立就在本文件划掉。

## 3. 项目内的 SKILL.md 与命令文件

- `cli/src/startup.rs` 的 `skills_from_roots` 与 `commands_from_roots` 用 `std::fs::read_to_string` 读取。
  只判断技能目录 `is_dir()`，文件本身跟随链接、不查类型、不限大小。
- 场景：
  - 项目 `.kloop/skills/x/SKILL.md` 是 FIFO，启动卡死；
  - 链接指向 `/dev/zero`，内存耗尽。
  `--headless` / `--serve` 不经过交互式 trust 询问，打开就会读。
- 做法：抽一个与 `system_prompt_file` 同样打开方式的 helper（NONBLOCK 打开、fstat 是普通文件），再加读取上限。
  技能正文会进 prompt，几百 KiB 足够，具体值开工时定。技能与命令都走它。超限或非普通文件进现有的 warnings。

## 验收

- TUI 单测：剪贴板文件列表里有超限文件、FIFO、目录时都跳过；不会无界读取。
- CLI 单测：SKILL.md 是 FIFO、超限文件、指向目录的链接时产生 warning 并跳过，其它技能照常加载。
- 第 2 条按复核结果补单测。

## 完成（2026-12-09）

- **Ctrl+V**：`clipboard_image` 的 `file_list()` 逐个走 `read_image_bytes`（NONBLOCK、普通文件、
  5 MiB 有界读取），坏条目跳过，后面的图片照常载入。整个剪贴板读取与拖放路径共用同一组
  4 个读取名额和 10 秒 deadline；超时、名额耗尽或阻塞线程 panic 都只留一条 note，不再
  永久占住 Enter。为此把 guard 抽成 `paste_read_guarded`，路径粘贴与剪贴板各自映射错误文案。
- **技能与命令文件**：新增 `read_discovery_file`，先在 metadata 上筛普通文件与 256 KiB 上限，
  再以 `O_NONBLOCK | O_NOCTTY` 打开并对同一描述符复核，最后有界读取并校验 UTF-8。上限定
  256 KiB（技能正文会进 prompt，几百 KiB 足够）。FIFO、设备/目录链接、超限、非 UTF-8 进现有
  warnings；缺失的 `SKILL.md` 仍静默跳过。命令文件不再用 `is_file()` 预过滤，非普通文件由同一
  helper 报 warning。
- **拖入路径**：`image_paste_path` 在扩展名判断前归一化三种拼写：引号包裹、未加引号的 Unix
  终端 `\<char>` 反转义（含 `Screen\ Shot.png`），以及 `file://` URL 的百分号解码；引号内反斜杠
  按字面保留。非本机 authority 的 URL 拒绝；Windows 只接受盘符绝对路径，UNC 形状拒绝。真实
  Terminal.app / iTerm2 / Ghostty 拖拽未在本机实测，只有单测覆盖；如实际拼写不同再按实测修正。

验证：`cargo test --locked -p kloop-tui --lib`（413 项，含剪贴板坏文件列表与超时）、
`cargo test --locked -p kloop --bin kloop startup::tests`（27 项）；两个 crate 的
`cargo clippy --no-deps --tests -- -D warnings` 通过（不带 `--no-deps` 的全量 clippy 仍被
core/mcp 既有告警挡住）；`cargo fmt --all`。未跑全量、parity、真实剪贴板或真实终端拖拽。

## 复审修正（2026-12-09）

- **引号内反斜杠**：原实现先剥引号再无条件反转义，`'/tmp/a\b.png'` 会变成 `/tmp/ab.png`；
  如果后者存在，用户会附上另一张图。现在先记录是否带外层引号，只有未加引号的路径才做
  `\<char>` 反转义。
- **Windows UNC**：原 `file_url_path` 在解码后没有盘符时回退到原路径，`file:////server/share/x.png`
  或 `file://localhost//server/share/x.png` 会得到 `//server/share/...`，后续 metadata 访问网络
  共享。现在百分号解码后只接受 `C:/...` 形式的盘符绝对路径，前置分隔符一律拒绝。
- **特殊文件 open**：原 `read_discovery_file` 先打开再 `fstat`，指向 `/dev/null` 等设备的
  `.md` 链接会先进入 `open`，设备可能在 open 时产生副作用。现在先在 metadata 上判普通文件与
  大小，再以 `O_NONBLOCK | O_NOCTTY` 打开并对句柄复核，兼顾 FIFO 不挂起与不取得控制终端；
  命令发现测试增加 `/dev/null` 链接用例。metadata 与 open 是两次路径解析，目标在中间变化时
  仍可能被打开；句柄复核只保证不读取，O_NOCTTY 只限制取得控制终端，不声称完全杜绝 open。

验证：`cargo test --locked -p kloop-tui --lib`（413 项）、
`cargo test --locked -p kloop --bin kloop startup::tests`（27 项）；两个 crate 的
`cargo clippy --no-deps --tests -- -D warnings`；`cargo fmt --all`。Windows 分支只有
`#[cfg(windows)]` 单测，未在 Windows 实机运行；完整的 Windows 目标检查被 aws-lc-sys 缺少
`windows.h` 挡住，盘符校验用单文件 `rustc --emit=metadata --target x86_64-pc-windows-msvc`
过了类型检查。
