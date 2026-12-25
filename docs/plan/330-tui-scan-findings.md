# Plan 330 — TUI：补扫第 6 批的发现

> 2026-12-17 立；✅ 2026-12-23 完成。来源：plan 323 第 6 批补扫（tui 的 `app.rs`、`render.rs`、`composer.rs`、`session_picker.rs`、`menu.rs`、
> `choice.rs`）。读代码确认，未运行。行号是 2026-12-17 的读数，开工先按函数定位。

`composer.rs`、`session_picker.rs` 没有发现问题。composer 的每一次原始拼接最后都经过 `repair_boundaries`，图片标签和相邻
字素粘在一起时补空格隔开；粘贴原子与图片原子的区间在每次编辑后都由 `assert_invariants` 核对。session picker 的 raw mode
由 guard 在 `Drop` 里释放，绘制失败走 `?` 返回时也会恢复终端。`ProviderPicker::model()` 里的 `len() - 1` 不会下溢，因为
`ProviderCatalog::new` 拒绝没有模型的 provider。

plan 323 附带的流式帧耗时测量这次没做：要实际运行程序，用户同意本批只读代码。读代码能确认的部分记在第 3 节，测量本身
移到 plan 331。

## 1. 错漏

### 1.1 问答面板从来不显示选项的 preview（中低；把握高）

- 位置：`app.rs` 的 `PendingQuestion::selected_preview`（约 375 行）读的是 `selected.first()`；`render.rs` 的 `question_panel`
  （约 1596 行）只在它返回 `Some` 时才把 preview 放进面板 body。
- 单选题浏览时 `selected` 一直是空的：只在按 Enter 的那一刻填进光标所在项，随即被 `finish_question` 取走。多选题按 core 的
  校验（`interaction.rs` 约 97–106 行）不允许带 preview。所以在 TUI 里，preview 一次也显示不出来，问答阶段的 PgUp/PgDn 也
  没有内容可翻。
- 来历：plan 53 时，单选题选中带 preview 的选项后进入 Notes 阶段，preview 就在那一步显示。plan 214 删掉 Notes 阶段，这条
  显示路径也随之消失。没有测试渲染过带 preview 的问答面板。plain 前端（cli `ui.rs` 约 169 行）照常逐项打印 preview。
- 后果：工具描述让模型在「visual/code comparison」有帮助时才给 preview。模型准备的对比内容用户看不到，只能凭标签选。
  答完之后，选中项的 preview 作为「selected preview」回到模型那里。
- 建议：单选题的 body 跟随光标；光标落在选项行（`cursor < options.len()`）时，显示该项的 preview。光标换到另一项、或者
  进入下一题时，把 `panel_scroll` 归零（现在 `finish_question` 推进到下一题时不归零）。DESIGN `tui.md` 里「单选进入自由输入时
  没有已选预览」那段跟着改写。
- 回归：带 preview 的单选题，光标停在第 2 项时，面板 body 是第 2 项的 preview；移到第 1 项后换成第 1 项的；移到
  「Type something else」时 body 为空。

### 1.2 「命令等回合结束再执行」的提示在空闲时也出现（低；把握高）

- 位置：`render.rs` 的 `has_held_command_line`（约 1152 行）只判断 `!interaction_active() && held_command().is_some()`，没有看
  `app.running`。`held_command_line` 和 `live_chrome_layout_with` 都依赖它。
- 触发：空闲时输入 `/compact`，或者用 Tab 补全出 `/compact `，输入框上方就出现「/compact runs when this turn ends — press
  Enter again then」，还占掉一行。回合结束时输入框里留着一条已知命令，也是这样。
- 函数文档、DESIGN `tui.md` 和测试 `a_held_command_gets_a_hint_row_and_reserves_it` 的说明（「gone once the line is edited
  away (or the turn ends)」）都说这一行只在回合进行中出现。测试只在 `running = true` 时做了断言。
- 建议：`has_held_command_line` 加上 `app.running`。
- 回归：在同一条测试里补 `running = false` 的情形：不出现这一行，`reserved_rows` 也不算它。

### 1.3 `@` 补全插入的路径，core 的提及注入认不出来（低中；把握高；方向开工时定）

- 位置：`menu.rs` 的 `file_items`（约 205 行）把文件搜索的结果原样插成 `@{path}`。core `tools/inject.rs` 的 `find_mentions`
  和 `is_path_char`（约 414–439 行）只收 ASCII 字母数字和 `._/-`。
- 两边的规则各自写在 DESIGN 里，都成立，但接不上。`tui.md` 有意让菜单能补全 `app/(auth)/login.tsx`、`O'Brien.md`、带中文的
  文件名；`skills-commands-hooks.md` 写的是「正文仍按 ASCII 路径字符提取」。于是菜单补全出 `@docs/设计.md`，提交后 core 只
  取到 `docs/`，文件没有附上，也没有任何提示。`@app/(auth)/login.tsx` 只取到 `app/`，`@src/c++/a.cc` 只取到 `src/c`，
  `@My Notes/a.md` 只取到 `My`。
- 后果：用户以为文件内容随消息一起发出去了。模型只看到正文里的路径，可能自己再读一次，也可能不读。
- 建议（开工时定方向）：让 core 的提取规则与 TUI 的提及结束规则保持一致。比如把 `mention_closed` 这类结束判定挪进
  `kloop_core::mention`，和 `starts_mention` 放在一起，两边共用。含空白的路径要么不进菜单，要么定一种两边都认的引号写法。
- 回归：core 侧，`find_mentions` 对 `看@docs/设计.md`、`(@app/(auth)/login.tsx)` 按约定的规则取出完整路径；TUI 侧，菜单
  不提供 core 取不全的条目。

### 1.4 rewind 之后 footer 的上下文占用不刷新（低；把握高）

- 位置：tui `lib.rs` 的 worker 处理 `WorkerMsg::Fork`（约 660–700 行）。成功时只发 `Forked`，不发 `Usage`；`app.rs` 的
  `Forked` 分支（约 1003 行）也不动 `context_used`。对照：`/clear` 与 `/compact` 走 `send_command_result_events`，会补发一次
  `Usage`，那段注释描述的正是这个问题。
- 触发：在长会话里 rewind 到很早的位置。footer 仍显示 rewind 之前的「NN% ctx」，要等下一个回合结束才更新。
- 建议：rewind 成功后补发 `Usage(context_estimate(cfg, history))`。也可以让 `SessionSwitch` 直接带上占用，这样 `Cleared`
  不必再硬写 0。DESIGN `tui.md` 讲 footer 刷新时机的那句（「`/compact` and `/clear` move it without any turn」）把 rewind
  加进去。
- 回归：worker 测试里，rewind 之后的事件序列包含新的 `Usage`。

### 1.5 小问题（nit）

- `app.rs` 约 522 行：`Command` 的文档只剩后半句「counterpart to the pure state change already applied.」。前一行「What the
  event loop must do after a key was handled; the side-effectful」是 2026-08-18 在它上方插入 provider 切换结构体时丢的，补回。
- `choice.rs` 的 `Layout::more_above` 和 `more_below`（约 84–85 行）只有测试在读。选项列表被窗口裁掉时，屏幕上没有任何
  提示，因为 hint 行只在 body 被裁剪时才追加 PgUp/PgDn。测试里那句「the panel says the list is clipped」说的只是这个字段。
  要么给裁掉的选项一个看得见的提示，要么删掉这两个字段，测试改为断言行内容。
- `app.rs` 的 `App::model`（约 692 行），文档写着「Compatibility mirror for legacy callers」。生产启动时一定会 `with_route`，
  `selected_route` 之后也不会变回 `None`，所以 `render.rs` 的 `system_status` 里读 `app.model` 的回退分支（约 1314–1317 行）
  只有测试走得到。按「不考虑兼容性」的约定，删掉这个镜像字段和回退分支，测试改为设置 route。
- `render.rs` 的 `diff_stats_line`（约 1753 行）统计的是已经截断的预览。core 的预览最多 500 行（`diff.rs` 的
  `MAX_PREVIEW_LINES`），超过的改动，`+N -M` 会偏小，也没有任何提示。可以在预览带有「… (N more line(s))」标记时把统计标成
  下限，或者由 core 随预览给出真实的增删行数。

## 2. 可合并的重复

- 「记住的模型，否则用默认模型」写了两份：`App::remembered_or_default_model`（约 848 行；`picker_model` 只是它的公开包装）和
  `ProviderPicker::remembered_model_row`（约 469 行）。后者改为在 `models` 里查找前者的结果。`on_provider_key`（约 2398 行）
  每按一次键都克隆一整张 `remembered_models`，只是为了传给 `advance`；`provider_picker` 和 `remembered_models` 是两个互不相交
  的字段，直接借用即可，不用克隆。
- `freeze_selected_route`（约 812 行）只是转调 `freeze_selected_route_inner`，两者合成一个。
- `apply_background_task`（约 1336 行）和 `apply_agent_message`（约 1371 行）逐行对应：活着时原地替换，到终态后释放，被冻进
  scrollback 以后只追加终态行。两者只差类型和终态的判定；`drain_committed` 里登记冻结集合的两个分支也一样。可以抽一个按 id
  管理状态行的小结构。
- `apply_core` 里 `ScheduledTaskUpdated`、`Note`、`CwdChanged` 三个分支都写了一遍「关掉流式输出、记 `last_note`、追加 Note」，
  抽一个 `push_note`。
- `render.rs` 的 `todo_panel_allowed`（约 114 行）和 `queued_panel_allowed`（约 125 行）各写了一遍同一组覆盖层条件，注释里也说
  「yields to exactly the overlays the todo panel does」。抽一个 `no_overlay(app)`。

## 3. 风险（未测量）

- **流式回答每帧都重新解析整段文本。** 从代码上能确认的是：plan 263 之后，一帧只算一次 `assistant_stream`，但每次都是对
  这条回答的全文计算。`Split` 分支解析稳定前缀；如果回答停在一个还没闭合的代码块里，`OpenFence` 分支（`markdown.rs` 约
  174 行）会解析两遍，一遍是全文，一遍是 `text[..complete]`，两遍都要做代码高亮。已经冻进 scrollback 的开头部分
  （`head_frozen`）也在这次解析的范围内。所以最坏的情况是一条很长、并且以未闭合代码块结尾的回答。测量时先测这种情况，
  再决定要不要按 split 的位置做缓存（plan 331）。

## 验收

- 1.1–1.4 各补一条回归，只跑相关的过滤用例。
- 1.1 同步 DESIGN `tui.md` 里问答面板那段；1.3 同步 DESIGN `tui.md` 与 `skills-commands-hooks.md` 里讲 `@` 提及的段落；1.4
  同步 DESIGN `tui.md` 里 footer 刷新时机那句。1.2 不用改 DESIGN，它现在的描述就是对的。
- 开工时先定 1.3 的方向。

## 完成记录（2026-12-23）

- 1.1：`PendingQuestion::selected_preview` 改为读光标所在选项（多选返回 None），光标换项、进入自由输入或
  推进到下一题时 `panel_scroll` 归零。渲染回归 `question_panel_preview_follows_the_cursor`，滚动回归
  `question_panel_scroll_resets_when_moving_or_advancing`。同步 DESIGN `tui.md`。
- 1.2：`has_held_command_line` 加上 `app.running`；`a_held_command_gets_a_hint_row_and_reserves_it` 补空闲
  场景，断言不显示也不占行。
- 1.3（用户定「按最合理的原则」）：结束判定从 `tui/src/menu.rs` 挪到 `kloop_core::mention::mention_path_end`，
  注入与菜单共用；路径字符扩为 Unicode 字母数字加 `._-/+\@`，成对括号、方向引号按栈配对，空白/CJK 句读/
  未配对闭合符/ASCII 词后的连接词与「的」/路径开头第二个 `@` 结束，内部 `@` 保留。菜单 `file_items` 用
  `path_is_mentionable` 过滤 core 取不全的路径（含空白、句读、`@@` 开头等）；`@@src` 不再开启菜单。core 回归
  `find_mentions` 覆盖 `看@docs/设计.md`、`(@app/(auth)/login.tsx)`、`@src/c++/a.cc`、`@docs/O'Brien.md`、
  `@图标@2x.png`；TUI 回归 `file_items_drop_paths_the_injector_cannot_read_back`。同步 DESIGN `tui.md` 与
  `skills-commands-hooks.md`。
- 1.4：worker 的 rewind 成功分支抽出 `send_rewound_events`，在 `Forked` 与 notes 之后补发
  `Usage(context_estimate(cfg, history))`；回归 `rewind_events_refresh_the_context_gauge_after_the_fork` 断言
  事件顺序。同步 DESIGN `tui.md` 的 footer 刷新与窗口说明。
- 1.5：补回 `Command` 文档首句；删除 `choice::Layout` 只被测试读取的 `more_above`/`more_below`（选项窗口
  跟光标走、没有翻页键，测试改断言行内容）；删除 `App::model` 镜像与 `system_status` 回退，`with_context`
  不再接收 model，测试改用 `with_route`；`diff_stats_line` 遇到 core 的 `… (N more line(s))` 截断标记时把
  `+N -M` 标成 `≥+N ≥-M`，补截断用例。
- 2：provider 的「记住的模型否则默认」抽成自由函数 `remembered_or_default_model`，`on_provider_key` 直接
  借用 `remembered_models` 不再克隆；`freeze_selected_route` 去掉内层转发；后台任务行与排队消息行的
  活跃/冻结状态收成 `TrackedRows`；`ScheduledTaskUpdated`/`Note`/`CwdChanged` 共用 `push_note`；
  `todo_panel_allowed`/`queued_panel_allowed` 共用 `no_overlay`。
- 验证：`cargo check -p kloop-core -p kloop-tui --all-targets`、`cargo test -p kloop-core --lib mention`
  （8 项）、`cargo test -p kloop-core --lib inject::tests`（5 项）、`cargo test -p kloop-tui --lib`（417 项）、
  `cargo fmt -p kloop-core -p kloop-tui`、`git diff --check` 通过；未跑 workspace 全量、clippy、parity、
  真实 API 与流式帧耗时测量（移到 plan 331）。

## 复审修订（2026-12-23）

- 单引号里的 `@`：`path_is_mentionable` 增加 `opening: Option<char>`，按 `@` 前字符校验；TUI 在搜索前
  把它交给 `complete_files`，在 `set_file_results` 重新过滤，并在接受补全时再校验一次，`'@docs/O` 不再
  提供 `docs/O'Brien.md`。
- 中文正文夹在两个提及之间：路径扫描遇到非 ASCII 字母数字段后紧跟一个 `starts_mention` 为真的 `@` 时，
  在正文前截断，内部 `@` 若自身是新的提及起点也截断；`请看@a.rs并参考@b.rs` 两边都取出 `a.rs` 与 `b.rs`，
  core 注入与 TUI 菜单回归均补齐。
- 问答预览被挤到 0 行：面板有 body 且有空余预算时优先省掉空白分隔行，至少留一行预览；body 没有可见行
  时不追加 `PgUp/PgDn scroll`。渲染回归 `question_panel_preview_survives_a_full_panel` 断言布局后的行与翻页。
- 搜索名额：`complete_files` 在计分和截断到 `cap` 前用 `path_is_mentionable` 过滤，含空格/句读/引号冲突
  的文件不再挤掉可插入候选；`sentence_mark_paths_are_not_offered` 与 `uninsertable_paths_are_filtered_before_the_cap`
  覆盖。
- 验证：core `mention` 8 项、`inject::tests` 5 项、`fs_complete` 6 项、tui lib 418 项通过（跳过
  `a_pasted_unix_socket_is_rejected_as_non_regular`，该用例在沙箱内 `UnixListener::bind` 报
  `Operation not permitted`）、`cargo check -p kloop-core -p kloop-tui --all-targets`、fmt、
  `git diff --check`；未跑 clippy、parity、真实 API。

## 复审修订二（2026-12-23）

- 点号后的 CJK 扩展名：`starts_mention_prefix` 遇到 `before_prose` 以 `.` 结尾时不再把后面的 `@` 当成新提及，
  `@assets/logo.图标@2x.png` 在 core 注入、菜单和文件搜索里都保持完整。
- 正文与第二个提及之间隔空格：路径扫描在中文段后遇到空白再接另一个 `@` 且中文段紧跟 ASCII 词时，在中文段前
  截断；`请看@a.rs并参考 @b.rs` 与无空格写法一致取出 `a.rs` 和 `b.rs`，`@docs/设计 @b.rs` 不被误拆。
- 预览翻页：`choice::Layout` 记录可见 body 行数，`App::panel_page_rows` 每帧写回，PgUp/PgDn 按它翻页
  （不再固定跳 10 行）；回归 `question_preview_paging_uses_visible_rows` 通过真实按键和 TestBackend 画出
  每一页，断言 1–10 行不被跳过。
- 选项和题干挤掉预览：有 body 时选项列表最多占面板一半，题干在预算大于 1 时至少留一行给预览；
  `question_panel_preview_survives_a_full_panel` 用四行题干加四个三行选项验证 20 行满面板仍能看到预览。
- 验证：同上一条命令集（tui lib 419 项通过，跳过同一 socket 用例）。

## 复审修订三（2026-12-25）

- 空白是提及的终点。`@docs/README中文` 后接空格、制表符、换行或全角空格再接 `@b.rs` 时，两个路径均完整。
  `@a.rs并参考@b.rs` 的同词拆分保留。正文中间有空白时，写 `@a.rs 并参考 @b.rs` 或
  `(@a.rs)并参考 @b.rs` 明确路径边界。补全与正文注入共用 `mention_ranges`，点号特判只在已开始的路径内生效，
  `1.请看@src/main.rs` 可开启提及。连续补全两个路径的回归走菜单接受、提交与共享解析。
- 文件搜索只在 Windows 归一化反斜杠。Unix 上 `notes\day.md` 与 `notes/day.md` 对应两个菜单条目。
- 单选问答在分配选项说明前预留题干和预览行。布局回归覆盖 5 到 20 行，断言标题、题干、光标项、预览与按键提示都可见。
- 验证：core lib 的 `mention` 8 项、`fs_complete` 7 项、`inject::tests` 5 项与 TUI lib 420 项通过，跳过同一
  Unix socket 用例。`cargo fmt -p kloop-core -p kloop-tui` 与 `git diff --check` 通过。

## 复审修订四（2026-12-25）

- 用户确认空白结束提及。手写 `@a.rs并参考 @b.rs` 时第一处路径取到 `a.rs并参考`，可用
  `@a.rs 并参考 @b.rs` 或 `(@a.rs)并参考 @b.rs` 明确路径边界。
- 裸路径 `assets/logo.图标@2x.png` 保留为普通文本。点号前是独立 ASCII 数字编号时仍允许下一处提及，
  如 `1.请看@src/main.rs`。core 注入与 TUI 菜单分别覆盖这两个例子。
- 问答布局回归在所有可用高度断言题干，最大高度另断言选项说明可见。
- 定向验证通过，包括 core lib 的 `mention`（8 项）、`fs_complete`（7 项），TUI lib 的 `menu::tests`（17 项）、
  满面板预览与连续补全提交这两个回归，以及 `cargo fmt` 和 `git diff --check`。
