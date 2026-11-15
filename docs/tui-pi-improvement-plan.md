# TUI 提升计划：对标 Pi（`D:\develop\pi`）

> 2026-11-08 批次（第二批，Pi 侧新增 34 个 TUI 提交后的复查）见文末「维护批次」。



> 依据：对 Pi `packages/tui`（~1.96 万行）与 `packages/coding-agent/src/modes/interactive` 的全量源码
> 对照 SinoCode `crates/sinocode-cli/src/tui*` 的现状盘点。
> 状态：`[x]` 已落地，`[ ]` 待实施。每阶段含验收口径，实施后在对应小节追加「实施状态」。

---

## 一、能力对比矩阵

| 维度 | Pi 的做法 | SinoCode 现状 | 差距 | 阶段 |
|---|---|---|---|---|
| 视口/滚动模型 | `ScrollView`：`follow:"end"` 跟随底部、`scrollBy` 返回溢出量（overscroll chain）、`scrollTo(disableFollow)`、内容/视口变化时 clamp 并恢复跟随 | `scroll_offset`（距顶部物理行）+ `follow_bottom` 跟随态；`settle_scroll` 每帧校正 | **已对齐核心语义**（跟随底部 + 手动上滚保留 + 回到底部恢复跟随） | P1 ✅ |
| 鼠标 | SGR 鼠标捕获：滚轮（含速度加速）、拖拽选区、滚动条拖拽、区域命中 | 滚轮 + 左键拖拽滚动（本轮新增）；无选区/复制 | 选区复制、滚动条拖拽、滚轮加速 | P1 部分 / P2 |
| 键盘滚动 | pageUp/Down（视口−4 重叠）、半页、单行、跳 prompt、top/bottom，全部走 keybindings | ↑↓ 单行、PgUp/PgDn 翻页（视口−4）、Ctrl+U/D 半页、Home/End 首尾（本轮新增），走 keymap | 跳转到上/下一条用户消息 | P1 ✅ / P3 |
| 滚动条 | auto/always/hidden，自动隐去、hover 高亮、可拖拽 | 内容溢出时右缘滚动条 + 「↓ End:最新」提示（本轮新增） | 拖拽、hover、自动隐去、配置项 | P1 部分 / P2 |
| 流式输出 | 跟随态由 `updateLayout` 钉底部，滚动中不抢位置 | 跟随态渲染期取 `max_scroll`；应用事件先 `adopt_bottom_if_at_bottom` 再改内容 | **已对齐** | P1 ✅ |
| 渲染内核 | `Component.render(width) → string[]` + 16ms 合并 + 只重写变化行 + 脏标记 | ratatui cell diff + `ChatDocument` 签名增量重建（内容变化才重建） | 组件级抽象、脏标记扩散到非对话区、按需 draw（无变化不画） | P4 |
| 折行/宽度 | wrap-ansi、CJK、tab、ANSI、可见宽度全量测试 | 自管 `wrap.rs`（word wrap + CJK 硬断 + 样式保持），TestBackend 快照 | ANSI 内容折行、emoji/ZWJ 专项 | P3 |
| 编辑器 | 2,473 行：多行、字素光标、kill-ring、undo、词移动、粘贴折叠、历史（up/down）、模糊补全、外部编辑器（Ctrl+G）、undo | `tui_edit.rs`：多行、kill-ring、undo、词移动、粘贴折叠；无历史、无补全、无外部编辑器 | **历史/补全/外部编辑器** | P2 |
| 键位配置 | action schema + 默认表 + 平台覆盖 + JSON 校验 + 冲突检测 + `/hotkeys` | 声明式 keymap + 用户/项目 JSON + 冲突检测 + `sinocode hotkeys` | TUI 内 `/hotkeys`、平台默认表、键位提示条联动新动作 | P2 |
| 工具卡片 | toolCallId 聚合流式参数/部分结果/diff，默认折叠可展开 | 卡片化：折叠/聚焦/展开、内联 diff、diff 面板联动 | 进行中卡片的流式参数/部分结果展示（Pi 有 partial） | P3 |
| 会话内交互 | 运行中可输入（steer/follow-up 队列，队列可见可取回）、审批内联 | follow-up 队列可见可取回、审批内联四键；**无 steer 注入** | steer（中途插入指令） | P3 |
| 搜索 | transcript 搜索（n/N 导航、高亮、锚点恢复） | 无 | 全文搜索 | P4 |
| 复制/选区 | 应用自管选区 + 系统剪贴板（native clipboard）、copy-on-select | 鼠标捕获后原生选择需按住 Shift；无应用选区 | 应用级选区/复制 | P2 |
| 主题/配色 | theme schema + light/dark + 动态切换 | 硬编码 Color 常量 | 主题抽象 | P4 |
| 图片/富文本 | 终端图片（kitty/sixel）、LaTeX、mermaid | 无（LaTeX/图片按 §9.3 刻意不做） | 不做 | — |
| 状态/提示 | status-indicator、footer 键位提示、loader、queued-messages 面板 | 标题栏 + 底栏「权限模式 + Shift+Tab 切换 + /hotkeys 入口」+ 输入框空态 placeholder + 排队提示（完整键位表收进 `/hotkeys`，边框不再写键位串） | 加载动画、队列面板独立化 | P3 |
| 测试 | 44 个测试文件（wheel-scroll、scroll-view、editor、keybindings、wrap…） | `tui::` 201 项（tests/render_tests/wrap/keymap/render_card/rows/tui_edit） | 鼠标事件端到端、真机投递 | P2 |

---

## 二、分阶段路线

### P1 视口与滚动（✅ 本轮已实施）

目标：「有限屏幕浏览无限输出」这一基本盘补齐到 Pi 同级语义。

- [x] 跟随底部模型：`follow_bottom` + `scroll_offset` 双口径；流式输出不再把视口钉回顶部（原 bug：每个 token `scroll_offset = 0`）。
- [x] 手动滚动保留：用户上滚后新输出不再拖走视图；滚回底部自动恢复跟随（`adopt_bottom_if_at_bottom`）。
- [x] 鼠标：滚轮上下（每格 3 行）+ 左键拖拽按行差滚动；`TerminalGuard` 开关鼠标捕获（含 panic 恢复）。
- [x] 键盘：PgUp/PgDn = 视口高 − 4 行上下文（Pi `PAGE_SCROLL_OVERLAP`）；Ctrl+U/D 半页；Home/End 到头/到底（Normal）；编辑态 ↑↓ 移行回退滚动在生成中也生效。
- [x] 滚动条：内容溢出时右缘滑块（位置 = 当前偏移）；脱离跟随时右下角「↓ End:最新」跳转提示（提示文案联动 keymap 绑定）。
- [x] 视口口径统一：`render::ui` 回报对话区可见行数 → `App.chat_viewport`，键鼠滚动与渲染共用同一 `max_scroll`。
- [x] 回归测试：自动跟随显示最新输出、流式不抢滚动位置、滚轮/拖拽、翻页步长、Home/End、提示与滚动条出现/消失。

### P2 输入体验与键位（✅ 本批基本完成）

- [x] 输入历史：发送过的消息入历史（相邻去重、封顶 100），编辑态光标在首/末行时 ↑↓ 翻历史（shell/readline 约定，草稿完整暂存、↓ 到尽头还原）；无历史时 ↑↓ 仍是移行/滚动。
- [x] TUI 内 `/hotkeys`（别名 `/keys`）：按模式分组列出生效键位；CLI `sinocode hotkeys` 与 TUI 共用 `Keymap::summary_text`（同一口径）。
- [x] 滚轮速度加速（Pi `wheel-scroll.ts` 移植）：孤立一格 1 行、快滚每格最多 6 行、burst/gesture 判定 + 小数进位；macOS 本地终端不二次加速。
- [x] 模糊补全（`tui/complete.rs`）：Tab 补全光标前 token——斜杠命令 + 文件路径，前缀命中 > 子序列（fuzzy），多候选 Tab 循环、单候选（如目录）连补；输入一动作废会话；无候选回退成切换面板。
- [x] 外部编辑器：编辑态 Ctrl+G 把草稿写临时文件 → 挂起 TUI → `$VISUAL`/`$EDITOR` → 读回替换草稿（挂起/恢复成对，编辑器崩溃也恢复）。
- [x] 平台默认键位表（`Keymap::platform_extras`）：按 `cfg(target_os)` 补**别名**不替换默认键（Windows 删词补 `Ctrl+Backspace`，Unix `Ctrl+W`）；更多差异待 P5 真机矩阵验证后补。
- [x] 键位提示条联动新滚动动作：翻页/半页/首尾/外部编辑进提示栏，重绑后按当前绑定展示。
- [x] 应用级文本选区 + 复制（`tui/selection.rs`）：Shift+拖动选中文本（CJK 显示列命中、多行 `\n` 连接），松开即 OSC52 复制到剪贴板 + 提示，对话区高亮选中范围；Esc/普通点击清除。地基用上 `App.chat_inner` 几何 + `rows.rs` span 列切分。

### P3 流式与工具卡片深化（✅ 完成）

- [x] 跳转到上/下一条用户消息（Pi `scrollToPrompt`）：Alt+↑/↓ 贴顶定位上/下一条用户消息（`ChatDocument.prompt_rows`）。
- [x] 队列面板独立化：排队 follow-up 在对话区以 `⏳ [排队 N]` 行可见（`ChatCacheKey.queued` 变动触发重建）。
- [x] ANSI 转义内容安全渲染（`tui/textutil.rs` 剥离 CSI/OSC/两字节转义）：消息正文、思考、流式输出、工具结果全走剥离。
- [x] 进行中工具卡片流式展示：参数增量（`stream_tool_preview`）+ **部分结果尾部**——「进行中」卡片实时显示命令类工具（`run_command`/`bash`）逐行产出的 stdout/stderr 末尾 8 行（`ToolCallStatus.output_tail`，stdout 灰/ stderr 红）。
  **注**：曾以为「部分结果受执行器架构限制」，实为**误判**——执行器早就有 `context.output_callback` 流式回调（核心 AgentLoop 在 `construct.rs` 就接了，CLI/GUI 都在用），只是 TUI 的 `run_agent_loop` 没接。故**无需改执行器**，TUI 侧接 `output_callback` → `AppEvent::ToolOutputDelta` 即可。
- [x] steer 注入（Pi `steering`）：生成中提交的消息进共享 steer 队列（`Arc<Mutex<VecDeque>>`），agent 循环在**工具边界**（每次推理构建请求前，iteration≥2）拉取注入当前回合并立即同步 UI；无工具边界时由 `drain_follow_up` 兜底成新回合，绝不丢。

### P4 渲染内核与搜索（✅ 完成）

- [x] 无变化不 draw（脏标记渲染）：终端/应用/任务/提交事件驱动重绘，空闲时跳过整帧构建，CPU 从恒 20fps 降到事件驱动；Resize 也走脏标记。
- [x] transcript 全文搜索（`/find <词>` + `n`/`N`）：大小写不敏感子串命中、命中行高亮（当前更强）、循环跳转、`/clear`/清屏清除（`ChatDocument.search_rows`）。
- [x] 主题抽象（`tui/theme.rs`）：语义配色表 + 明暗两套（`SINOCODE_THEME=light` 切换）；接入对话区着色与搜索高亮；主题进缓存签名（换主题重建行）。
- [x] 组件级抽象（`tui/component.rs`）：`Component` trait + 区域组件（`TitleBar`/`ChatView`/`ApprovalBar`/`ShortcutBar`/`TokenPanel`/`DiffPanel`/`TaskGraphPanel`），`ui()` 只做布局再交给组件画；与 Pi Component/StatusBar 分层对齐；组件可脱离 `ui()` 独立渲染（`components_render_standalone`）。输入框是例外：`render_input_box` 要回报文本区几何（`FrameInfo.input_view`）供鼠标命中与拖拽选区使用，故保留为有返回值的专用渲染函数。

### P5 一致性与工程化（大部分完成）

- [x] 鼠标事件端到端测试：滚轮/内容拖拽/滚动条拖拽序列状态连贯。
- [x] emoji/ZWJ 宽度 + tab 宽度 + ANSI 折行快照：宽字符/Tab 混排折行不超宽、不丢字。
- [ ] 真机投递回归矩阵（Windows Terminal/conhost/VS Code 终端的修饰键与鼠标）——**需物理终端实测**，非代码可自动化，见「遗留大项」。

---

## 遗留大项

代码项已全部落地（选区+复制、steer 注入、组件级抽象）。剩余：

**真机投递回归矩阵**（P5）：修饰键与鼠标事件在 Windows Terminal/conhost/VS Code 终端投递不一致，需真机逐项核对后回填 `Keymap::platform_extras`——属测试/验证工作，非纯代码。

**架构已留的扩展点**（后续可选深化，非「未完成」）：
- 组件级**脏标记扩散到输入框/面板**：`ui()` 已组件化，可再给静态组件（标题/快捷栏）加缓存跳过重建；whole-frame 脏标记已覆盖空闲主场景。

---

## 维护批次：TUI 三问题修复（2026-10-30）

1. **复制选区**：内容区拖拽 = **选中**（普通/Shift 同效，自然「鼠标选中」），滚动条拖拽/滚轮/键盘 = 滚动；**Ctrl+C / Ctrl+Insert** 复制选区（OSC52，跨模式优先，有选区时优先于编辑态 Ctrl+C 的退出提示）；选区松开后**保留**（可反复复制），Esc 清除。复制反馈走瞬时 `status_flash`（不入对话历史）。
2. **斜杠命令对齐 CLI**：`handle_tui_slash` 路由到核心 `SlashCommand::parse` + `build_prompt`——**agent 任务命令**（/review /test /tests /docs /fix /explain /refactor /optimize /commit /security /compact /init /diagnostics /verify /progress /memory /tasks /goal /max /distill /compose /mode 等）转 prompt 交给模型执行；新增本地命令 **/plan /status /model /models**；会话/检查点类（/save /export /rewind /undo /redo）明确告知需 CLI；未知命令提示拼写。`/help` 列全量命令。`submit_message` 抽出复用（斜杠生成的 prompt 不入输入历史）。
3. **快捷键提示修复 + 优化**：编辑态「Tab:面板」不准（Tab 现先补全）→「Tab:补全/面板」；补 **Ctrl+G:外部编辑**、**PgUp/Dn:翻页**、**Home/End:首尾**、**↑↓:移行/历史**；三段提示精简且逐条对齐默认键位。

---

## 维护批次：斜杠命令层升级（2026-10-31）

上一批把 `/` 命令对齐了 CLI 的**语义**（任务命令转提示词），但命令面仍是「十几条手写分支 + 一张硬编码补全表」，补全、`/help`、分发三处各自维护，新增命令必然漏一处。本批改为**一张表驱动**，并把会话/检查点类从「请用 CLI」升级为 TUI 内真实执行。

1. **集中式命令目录**（`tui/commands.rs` 的 `COMMANDS`）：87 条命令，每条含规范名、别名、分类、描述、用法与执行方式（`Local` 本地直接执行 / `Prompt` 构造提示词交模型 / `Guidance` 给出精确 CLI 指引）。`/help` 分组总览、`/help <命令>` 详情、Tab 补全（`commands::all_names()`）与 `handle_slash_command` 分发全部读同一张表——「补全里有、help 里没有、按下去没反应」在结构上不再可能，并由 `command_catalog_has_no_duplicate_names_or_aliases` 与 `help_overview_covers_the_full_command_surface` 两个测试锁住。
2. **会话与历史落到 TUI 内**：`/save`、`/export`（md/json/jsonl）、`/sessions`、`/resume`、`/fork`、`/tree`、`/session`、`/name` 读写 `~/.sinocode/sessions/`；`/resume` 整体替换对话与会话标识，`/tree` 按 `parent_session_id` 渲染分支树。异步 IO 走 `tokio::spawn` + `AppEvent::SessionLoaded` / `CommandNotice` 回送，不阻塞渲染。
3. **检查点与撤销**：`/checkpoints`、`/rewind [last|ID|list]`、`/undo`、`/redo`。`/rewind` 复用核心 `CheckpointManager` 回滚文件，并尽量把对话恢复到该检查点（`AppEvent::ConversationRestored`），因此「回滚文件」和「回滚对话」不再错位。
4. **推理强度**：`/think [none|minimal|low|medium|high|xhigh|max]` 与 `/fast` `/normal` `/high` `/ultra` 写入 `App.reasoning_effort`，经 `run_agent_loop` / `try_non_stream_inference` 一路带进 `ChatRequest.reasoning_effort`；provider 不支持时明确提示「可能不生效」，不静默。
5. **诊断面补齐**：`/trust`、`/untrust`、`/permissions`、`/add-dir`、`/mcp`、`/hooks`、`/agents`、`/config`、`/doctor`、`/reload`、`/theme`、`/history`、`/copy`、`/changelog`、`/tools-audit`、`/diff`、`/context`、`/cost --all`、`/provider`。
6. **输入框内文本选区 + 系统剪贴板**（`tui.rs` / `tui/render.rs` / `tui/wrap.rs`）：此前只有对话区能选中复制，输入框里改了字只能整条重打。现在 `Ctrl+A` 全选、鼠标拖选（CJK 按显示列、折行后按物理行反查逻辑行）、`Ctrl+C` / `Ctrl+Insert` 复制（保留选区）、`Ctrl+X` 剪切（进 kill ring，`Ctrl+Y` 贴回）、`Ctrl+V` / `Shift+Insert` 读系统剪贴板（Windows 走 Win32，其他平台回退 `pbpaste`/`wl-paste`/`xclip`/`xsel`）。命中几何由 `render_input_box` 回报的 `FrameInfo.input_view`（文本矩形 + 视口滚动行）驱动，与渲染共用同一折行口径。
7. **残影由 ratatui 的缓冲重置兜底，不靠整帧 `Clear`**：`Terminal::try_draw` 在 `flush` 后调用 `swap_buffers`，后者对「将要画的下一帧」缓冲执行 `Buffer::reset()`（全部 cell 归位为空格），而 `flush` 只写 `previous.diff(current)`——布局一变（输入框长高、审批条出现/消失、面板开合），新帧里原本该空的格子是真正的空格，与上一帧有内容的格子构成 diff，会被写出去覆盖旧字形。因此**不需要也不存在**「每帧先 `Clear` 再画」这一步（本批未新增 `render_widget(Clear, ...)`）；输入框里「删不掉的错误行」的真实成因是 TUI 独占终端时 tracing 的 stdout layer 把日志直接写屏（ratatui 差分不知道这些格子被动过），修法见 `main.rs` 的 `is_tui` 分支（TUI 下不挂 stdout layer）。

8. **指引文案只引用真实接口**：`Guidance` 类命令的价值在于「照做能成」，本批逐条核对后修掉 6 处杜撰引用——`sinocode --ide`（该标志不存在）、`config set output.style`（`config set` 只接受白名单键，未知键直接报错）、`config.toml` 的 `[privacy]` 段（不存在）、`sinocode /batch ...`（`/batch` 只是 REPL 内斜杠命令，不是 CLI 子命令）、`provider add <名称>`（实际必须 `--name`）、`plugin install <git URL>`（必须加 `--git`）。改为指向真实存在的入口（`--check-update` / `--auto-update`、REPL 的 `/style`、`[agent] output_style`、REPL 内 `/batch`、`provider add --name ...`、`plugin install <url> --git`），并把隐私类改为如实说明「无遥测，实际本地数据落在哪三个目录、怎么删」。`guidance_text_only_cites_cli_surface_that_exists` 锁住这几处不再回退。

9. **Markdown 管道表格排版**（`markdown_table.rs` 新增；`tui/table.rs` 与 `formatter.rs` 共用）：模型输出的表格此前按普通正文逐行画——分隔行 `|---|` 留在屏幕上、列宽靠模型凑空格（CJK 占两列，永远对不齐）、超宽时折行从中间切断整行。现在「表头 + 分隔行」整块缓冲后一次性排版：按分隔行冒号取左/中/右对齐，按 `unicode-width` 计宽，超宽时最宽列优先收缩并在单元格内折行（词间断行 + CJK 硬折），整表宽度不超过可用宽度；TUI 套边框/表头样式，REPL/headless 套 ANSI 或 plain。代码块内的表格、表格外的孤立 `|` 仍按普通文本；宽度连每列 1 格都保证不了时回退为原文。

验证：`cargo test -p sinocode-cli --bins` 304 通过 / 0 失败；`cargo fmt --all -- --check` 与 `cargo clippy -p sinocode-cli --all-targets --no-deps -- -D warnings` 干净。

---

## 三、P1 实施记录（2026-10-30）

**根因**（修复前）：

1. 流式事件每个 token 都执行 `scroll_offset = 0`——`scroll_offset` 是**距顶部**偏移，注释写「自动滚动到底部」实际把视口钉在文档**顶部**；输出越多用户越看不到最新内容。
2. `run_tui` 只处理 `Event::Key` / `Event::Paste`，`Event::Mouse` 被忽略；鼠标捕获从未开启——滚轮/拖拽事件根本到不了应用。
3. 「生成中不滚」守卫把编辑态 ↑↓ 回退滚动也一并禁掉，翻历史只能用 PgUp。

**改动**：

- `tui.rs`：`scroll_offset` + `follow_bottom` + `chat_viewport` + `drag_row` 四字段；`max_scroll/follow_to_bottom/settle_scroll/note_chat_viewport/adopt_bottom_if_at_bottom/scroll_up/scroll_down/scroll_to_top/page_step/half_page_step/handle_mouse_event`；`TerminalGuard` 开关 `EnableMouseCapture/DisableMouseCapture`（panic hook 同步）；主循环渲染后回灌视口、按 `Event::Mouse` 分发；应用事件先判定「是否停在底部」再改内容。
- `tui/render.rs`：`render_chat_area` 跟随态取 `max_scroll`、手动态夹偏移；溢出时右缘 `Scrollbar` + 脱离跟随时「↓ End:最新」提示；`ui` 返回对话区可见行数。
- `tui/keymap.rs`：新增 `HalfPageUp/HalfPageDown/ScrollToTop/ScrollToBottom`（Normal）+ `Home/End` 绑定码；PgUp/PgDn 步长改视口口径。
- 测试：`tui::tests` +4（视口步长/翻页/Home/End/半页、滚轮、拖拽、流式保留滚动位置），`tui::render_tests` +2（自动跟随显示最新输出、提示与滚动条出现/消失）。`cargo test -p sinocode-cli` **201 通过 / 0 失败**；clippy 无新增告警（仅上游 `sinocode-models` 一条历史 `unnecessary_map_or` 与 `tests.rs` 一条历史 `push_str` 字面量）。

**已知边界**（登记到 P2/P5）：

1. 滚动条覆盖最右列文本（Pi auto 模式同样如此）；「always 预留列」留待 P2。
2. 「↓ …:最新」提示覆盖对话区最后一行右下角；跳转键文案取 keymap 主绑定，重绑后跟随。
3. 鼠标捕获开启后终端原生文本选择需按住 Shift（多数终端），应用级选区在 P2。
4. 鼠标事件仍是真机投递未回归（沿用 §9.6 以来的登记）；滚轮每格行数由速度加速接管（见 P2 第一批）。

## 四、P2 第一批实施记录（2026-10-30）

- **输入历史**：`App.history/history_index/history_draft`（封顶 100、相邻去重）。编辑态 ↑↓ 的回退顺序改为「① 翻历史 → ② 滚动对话」（`move_line_or_scroll`）；首行 ↑ / 末行 ↓ 触发，shell/readline 约定——浏览历史时当前输入完整暂存为草稿，↓ 到尽头还原（光标落末尾，字节边界）。历史只在**真正发出**（进 `messages`）时记录，斜杠命令与排队 follow-up 不记（排队消息经 `drain_follow_up` 再次 `send_message` 时自然入史）。
- **TUI `/hotkeys`**：`handle_tui_slash` 新增 `/hotkeys`（别名 `/keys`），`/help` 文案同步；键位表分组文本抽成 `Keymap::summary_text()`，CLI `sinocode hotkeys` 同源复用（两处不再漂移）。
- **滚轮速度加速**：新模块 `tui/wheel.rs`（Pi `wheel-scroll.ts` 判定原样移植）——孤立一格 1 行、20ms 间隔快滚 ≈5 行/格、上限 6 行；`BURST_GAP_MS=5`（同一物理格/高分辨率滚轮不加速）、`GESTURE_GAP_MS=200`（停顿即新手势）、小数进位防取整漂移；macOS 本地（非 SSH）不二次加速。`App.handle_mouse_event` 接入（事件时刻 = `wheel_clock` 单调毫秒）。

**验证**：`cargo test -p sinocode-cli` **210 通过 / 0 失败**（本轮 +9：wheel.rs 6 项判定单测、历史翻页/草稿还原/非空草稿暂存、`/hotkeys` 列表；既有滚动测试随滚轮口径更新为「孤立 1 行」）；clippy 无新增告警；fmt 通过。

**已知边界**：历史持久化到 `~/.sinocode/tui_history.json`（JSON 数组，多行输入原样保留；写入失败静默，不影响输入）；↑↓ 在多行草稿的首/末行也会翻历史（shell 同款，草稿可还原）；滚轮加速仅「auto」模式，行数配置项（Pi `wheelScrollLines`）留待后续。

---

## 维护批次：TUI 对标第二批（2026-11-08，Pi 2026-10-24→11-04 增量 + 全量复查）

> 背景：Pi 侧自上一批基线（2026-10-24）新增 34 个 TUI 相关提交（v1.5.0 发布，`e88525506`）。
> 本次全量重扫 `packages/tui`（约 2.0 万行 / 45 测试文件）与 `packages/coding-agent/src/modes/interactive`
> （约 2.4 万行），并逐项核实本项目 TUI 的接线状态（报告唯一依据：deep-dive §9.33–§9.37 + §13.7）。

### 强项核实（本项目 TUI 相对 Pi 仍然领先/持平的，防回退清单）

| 维度 | 本项目 | Pi 对照 |
|---|---|---|
| 审批体系 | 四键（y/a/s/p/c/n）+ specifier 级 `[c]` + 路径粒度 `[p]` + 持久化 `[s]` + `/permissions` 撤销 + 沙箱二次审批 | Pi 仅 trust-selector + OAuth 对话框，**无逐工具审批 UI** |
| diff 消费 | 卡片内联着色 diff + 默认可见 + diff 面板跟随聚焦 + Ctrl+O 全量切换 | Pi 仅 diff.ts 渲染器 |
| 任务图面板 | TaskGraphPanel + watch 增量推送 | Pi 无对应物 |
| 检查点 | /checkpoints /rewind /undo /redo 对话与文件双回滚 | Pi 无（靠会话 fork） |
| 命令目录 | 97 条目录驱动（/help、补全、分发同源）| 分散在 slash-commands |
| 输入历史 | 持久化 `~/.sinocode/tui_history.json` | in-memory 100 条 |
| 表格排版 | 管道表格整块排版（TUI 边框 / REPL ANSI）| GFM 表格（相当）|
| CJK 工程 | 自管折行 + 宽度快照 200+ 测试 | wrap-ansi（相当）|
| steer/follow-up | steer 注入（工具边界）+ 队列可见可取回 | 相当（队列面板更丰富）|

### 本批落地（对齐 Pi 2026-10-24→11-04 增量，详见 deep-dive §9.33–§9.37）

1. **代码块语法高亮**（Pi highlight.js + `0f21a3319` 块缓存）：`syntax_highlight.rs` 轻量 tokenizer（17 语言 + Generic，roundtrip 保真）接进 TUI `chat_doc` 与 REPL `formatter`，主题 7 语义色明暗两套；**这是本批最大用户可见差距**。
2. **HTML 注释隐藏**（Pi `54280c4ff`）：跨行状态机，两前端共用，代码块内保留为字面内容。
3. **wrap CJK 标点断点**（Pi `fa1685152`）：全角闭合标点后可断、标点留行尾；「URL。谢谢」不再硬折。
4. **SHIFT 修饰 + Shift+Enter + kitty 协议**（Pi `86dc686cf`）：`KeyBinding.shift`（字符键忽略 SHIFT 防大写别名失灵）+ 默认 `shift+enter` 换行 + `TerminalGuard` 推 `DISAMBIGUATE_ESCAPE_CODES`（panic/Drop 同步 Pop；不支持的终端无害回退）。
5. **状态可见性**（Pi footer.ts / alt-screen-search i/N）：标题栏 git 分支（零进程派生，worktree 兼容）；`/find` 命中计数闪现。

验证：`cargo test -p sinocode-cli --bins` **428 通过 / 0 失败**（+13：syntax_highlight 17 项含在此前计数、formatter 4、keymap 3、chat_doc 2、git/find 2）；clippy 新增为零（仅剩历史 6 条）；fmt 干净。

### 复查后的剩余差距（本轮不做，按优先级登记）

- **P1（引擎级，单独立项）**：TUI 的 `run_agent_loop` 是第二套引擎实现——**无 hooks**（项目 hooks/插件在 TUI 不生效）、**无 failover/retry/熔断**（启动时解析单 provider，流式失败仅一次非流式回退）、**压缩只有确定性档**（core 的 LLM 压缩路径未接）。Pi 的 TUI 是 AgentSession 薄客户端，所有引擎能力白得。这是「手写循环天花板」的根因，改动面大（`tui.rs` 5,123 行），须与 GUI/REPL 的引擎归一一起立项。
- **P2（会话/选择器）**：Pi `tree-selector.ts`（1,439 行）全屏会话树浏览器（type-to-search、分支摘要、fork at message）；本项目 `/tree` 是文本渲染。Pi `session-selector-search.ts` 分层搜索（token/regex/phrase + 消息正文）；本项目 `/sessions` 无搜索。
- **P3（终端集成）**：OSC 9;4 任务栏进度、OSC 7501 program status（Pi 把 agent 状态映射到终端标签页）；本项目无。`/find` 可升级为 Pi 式 overlay（i/N 按钮、高亮当前命中更强）。
- **P3（延后项不变）**：EditorHost/StatusBar 组件级抽象（§9.2 #5 余项）；REPL 非阻塞输入（§9.5 边界）；会话 v2 B/C。
- **刻意不做（维持 §9.3 定案）**：LaTeX、终端图片（kitty/sixel）、Mermaid、完整主题 schema——投入产出比低，GUI 主界面已覆盖富内容场景。

---

## 维护批次：TUI 对标第三批（2026-11-09，后续路线）

> 背景：用户「继续后续路线」。先三路并行探查 P1 引擎接线 / P2 会话树 / P3 /find+OSC，
> 结论见 deep-dive §9.38–§9.41 与 §11「第三批复查结论」。**口径纠正**：上一批说的
> 「REPL 免费获得 hooks/router」不成立（探针核实 REPL 也没接 `set_router`/
> `set_hook_manager`，只有 GUI 接了）；core 的 `circuit_breaker` 是工具失败冷却而非
> provider failover。上面的「复查后的剩余差距」是**第二批快照**，以本节为准。

### 本批落地（四项）

1. **P1-a LLM 语义压缩**（§9.38）：`compact_conversation_direct`（core 无状态 pub async 入口）薄接线，确定性 `compact()` + `enforce_context_ceiling` 兜底；`run_agent_loop` 加 `llm_compaction_enabled` 门控，8 处 ScriptedProvider 测试显式关闭（脚本只编排主回合响应）。**Hooks / Failover 明确不做**（重分类为引擎归一，非局部插入）。
2. **P3-b 终端程序状态**（§9.39）：OSC 9;4（任务栏进度）+ OSC 7501（标签状态）纯映射，主循环 dirty 分支单点 emit（映射名去重：Generating↔ToolCalling 同为 working），Drop/panic hook/suspend 清理；draw 闭包之外写，与 OSC52 同款安全口径。
3. **P3-a /find 交互式 overlay**（§9.40）：`SearchOverlay` 文本输入模态（逐字实时重算 + 常驻 i/N），跳转改用 ↑↓/Ctrl+n/N 让字母 n/N 可输入；paste 进查询缓冲、鼠标被吞；`/find` 无参打开，有参兼容旧即时搜索。
4. **P2 全屏会话树浏览器**（§9.41）：新模块 `tui/session_tree.rs`（纯逻辑：树形扁平化 + 悬空父/防环 + type-to-search + id 级光标保持 + 折叠）；`/tree` 无参 → `SessionTreeReady` → 全屏渲染；`/tree --text` 保留旧文本树。Enter 复用 `spawn_load_session_into`。

验证：`cargo test -p sinocode-cli --bins` **444 通过 / 0 失败**（本批 +16：session_tree 8、LLM 门控 1、OSC 1、/find 3、会话树 2、render 快照 1）；全 workspace `--lib --bins` 全绿（cli 444 / core 2373+69+664 / tools 381 / models 256 / plugins 92 / sandbox 37 / evals 3）；`cargo fmt --all -- --check` 干净；clippy 新增为零（仅剩历史 6 条）；体积棘轮 648 文件通过。

### 本批后的剩余路线（更新版，取代上面的第二批快照）

- **P1 引擎归一**（最大项，单独立项）：TUI 委托 `sinocode_core::agent::AgentLoop`，一次性拿到 hooks（含 Gate deny/modify）、ModelRouter failover、provider_health 冷却、PrepareNextTurn 等全部引擎能力。前置：把 `run_agent_loop` 的 15 个参数收敛成 `AgentLoop` 配置 + 事件适配层；`main.rs:746` 的「router 折成单 provider」删除。这是「手写循环天花板」的根因。
- **P2 会话树深化**：消息正文索引（N 次 `store.load` 后台建）、fork-at-message、分支 rename/delete、预览面板。
- **P3**：`state=done` 短闪 + 终端能力探测、/find 子串级高亮、EditorHost/StatusBar、REPL 非阻塞、真机投递矩阵。
- **刻意不做**：Observer-only hooks 半接线（会造成「hooks 在 TUI 生效」的假象）、failover 局部塞 `ModelRouter`（架构不匹配）。
