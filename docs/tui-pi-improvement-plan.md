# TUI 提升计划：对标 Pi（`D:\develop\pi`）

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
| 状态/提示 | status-indicator、footer 键位提示、loader、queued-messages 面板 | 标题栏 + 快捷键栏 + 输入框标题排队提示 | 加载动画、队列面板独立化 | P3 |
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
- [x] 组件级抽象（`tui/component.rs`）：`Component` trait + 区域组件（`ChatView`/`EditorHost`/`ShortcutBar`/面板等），`ui()` 只做布局再交给组件画；与 Pi Component/EditorHost/StatusBar 分层对齐；组件可脱离 `ui()` 独立渲染（`components_render_standalone`）。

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

**已知边界**：历史仅存内存（退出即忘，跨会话持久化待议）；↑↓ 在多行草稿的首/末行也会翻历史（shell 同款，草稿可还原）；滚轮加速仅「auto」模式，行数配置项（Pi `wheelScrollLines`）留待后续。
