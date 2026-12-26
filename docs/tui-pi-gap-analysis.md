# TUI 对标 Pi 的差距分析与本轮落地（2026-12-18）

> 依据：逐项复查 Pi `D:\develop\pi\packages\tui`（约 2.0 万行）与
> `packages/coding-agent/src/modes/interactive`（约 2.4 万行），对照本项目
> `crates/sinocode-cli/src/tui*`。历史批次记录见 `docs/tui-pi-improvement-plan.md`
> （该文件在 v1.0.599 后从工作树移除，可从 `git show d1a9d25a:docs/tui-pi-improvement-plan.md` 取回）。
>
> 口径：**只补日常高频且真实缺失的能力**。Pi 的富内容项（LaTeX、终端图片
> kitty/sixel、Mermaid、完整主题 schema、扩展 UI 体系）维持既有「刻意不做」
> 定案——本项目 GUI 主界面已覆盖这些场景，终端侧投入产出比低。

## 一、本轮已落地（8 项）

| 能力 | Pi 参考 | 本项目落地 | 证据 |
|---|---|---|---|
| 会话选择器搜索 | `session-selector-search.ts`（token/phrase/regex 分层打分） | type-to-search 按标题/ID/模型过滤 + 命中计数；`Esc` 分层退出 | `tui.rs` `SessionPicker::rebuild_visible` |
| 会话重命名 | `session-selector.ts` `ctrl+r` | 内联输入 + 回车落盘（当前会话同步窗口标题） | `tui.rs` `SessionPickerPrompt::Rename`、`rename_session` |
| 会话删除 | `session-selector.ts` `ctrl+d` + 确认 | 内联确认（y/回车确认、n/Esc 取消），删完留在选择器 | `tui.rs` `SessionPickerPrompt::ConfirmDelete`、`delete_session` |
| 模型选择器搜索 | `model-selector.ts` 模糊搜索 + scope | 子序列匹配模型名/提供商，标题显示 `搜索「x」n/m` | `tui.rs` `ModelPicker::rebuild_visible` |
| 思考块开关 | `app.thinking.toggle` `ctrl+t` | `Ctrl+T` 隐藏/显示思考正文，保留「思考中」状态行 | `keymap.rs` `ToggleThinking`、`chat_doc.rs` |
| 前向删除 / yank-pop | `tui.editor.deleteCharForward`、`yankPop` | `Delete`/`Shift+Delete`/`Ctrl+D` 删字符，`Alt+D` 删词，`Alt+Y` 轮换粘贴 | `keymap.rs`、`tui.rs` `delete_char_forward`/`yank_pop` |
| `/import` | `interactive-mode.ts` `/import` | TUI 内读 JSONL 落盘（兼容 Pi v1–v3），不再只给 CLI 指引 | `tui/commands.rs` `cmd_import` |
| 主题持久化 | `theme-controller.ts` + settings | `/theme` 写 `[general].theme`，启动与 `/reload` 按配置选主题 | `theme.rs` `from_config_and_env`、`commands.rs` |

同时把 `/reload` 从「只重载键位」扩到「键位 + 配置」，与 REPL/GUI 对齐。

## 二、已对齐、无需改动（防回退清单）

| 维度 | 本项目现状 |
|---|---|
| 视口/滚动 | follow-bottom + 手动滚动保留 + 滚轮加速 + 滚动条拖拽 + 跳 prompt |
| 搜索 | `/find` 即时 + 交互 overlay（i/N、n/N 循环、当前命中更强） |
| 选区/复制 | 鼠标拖选 + Ctrl+C/Ctrl+Insert + OSC52 + 输入框内选区 |
| 工具卡片 | 折叠/聚焦/展开 + 内联着色 diff + diff 面板 + Ctrl+O 全量 |
| 语法高亮/表格 | `syntax_highlight.rs` 20+ 语言 + 管道表格整块排版 |
| 编辑内核 | 多行、kill-ring、undo、词移动、粘贴折叠、历史、外部编辑器、Tab 补全 |
| 键位 | JSON 覆盖 + 冲突检测 + `/hotkeys` + 平台别名 |
| 会话生命周期 | new/save/export/sessions/resume/fork/tree/checkpoints/rewind/compact |
| 审批 | 四档放行 + specifier 级 `[c]` + 路径粒度 `[p]`（Pi 无逐工具审批 UI） |
| 本机命令 | `!` / `!!` / `!@name` PTY 会话 |
| 插话/排队 | Ctrl+Enter 主键 + 排队可见可取回 + steer 工具边界注入 |

## 三、P1/P2 补齐（第二轮，本轮已落地）

| 能力 | Pi 参考 | 本项目落地 |
|---|---|---|
| 历史搜索 `Ctrl+R` | `tui.editor.historyPrevious/Next` + 独立搜索键位 | 编辑态内联浮层：实时过滤（最新优先）、↑↓ 切换、Enter 填入、Esc 还原草稿；纯函数 `history_matches` |
| `/export` HTML | `core/export-html/`（主题内嵌 HTML） | `SessionStore::export_html`：独立文档 + 内嵌 CSS（深/浅自适应）、正文 HTML 转义、思考与工具调用折进 `<details>`；TUI/REPL/CLI 三入口支持 `.html` |
| 会话树消息正文索引 | `tree-selector.ts` 按正文搜索 | `/tree` 打开后异步建「会话 id → 小写正文」索引（最近 100 个），type-to-search 命中正文并标注「· 正文命中」；`SessionTreeMessagesReady` 回填 |
| fork-at-message | `user-message-selector.ts` + `fork(position:"before")` | `/fork` 无参打开用户消息选择器：↑↓/数字/Home/End 选、Enter 从该消息**之前**派生新会话并把正文回填输入框；`/fork <标题>` 保留整段派生 |

三条派生/导出路径都收敛到单一实现：`spawn_fork_at(&ForkSnapshot)` 供「整段」与
「消息之前」共用；`export_html` 供 TUI、REPL、CLI 三入口共用。

## 四、仍存在的差距（未实施）

### P2 — 需要真机或较大改动

- **真机投递矩阵**：修饰键与鼠标事件在 Windows Terminal/conhost/VS Code 终端
  投递不一致，需逐项实测后回填 `Keymap::platform_extras`（历史遗留项，属测试
  工作而非纯代码）。
- **终端图片 / LaTeX / Mermaid**：维持不做；若要接，先做能力探测再按需降级。

### 明确不做（维持定案）

- 扩展 UI 体系（`setWidget`/`setFooter`/`setHeader`/自定义编辑器组件）：本项目
  的扩展面是 SDK 工具 + hooks，不走 Pi 的组件注入模型。
- 六像素图 / 3D 彩蛋 / 系统主题自适应（OKLab 终端取色）：投入产出比低。
- 分支 rename/delete 与预览面板：会话树当前是「按会话成树 + 正文搜索 + 载入」，
  分支标签需要 core 侧 `SessionEntryLog` 的 label 写入入口，单独立项。

## 五、验证

- `cargo test -p sinocode-cli --bin sinocode`：772 passed / 1 ignored
- `cargo clippy -p sinocode-cli --all-targets -- -D warnings`：通过
- `cargo clippy -p sinocode-core --all-targets -- -D warnings`：通过
- `cargo fmt --all -- --check`：通过
- `cargo test -p sinocode-core --lib`：2801 passed（含 `session_store` 94 项）
- `cargo test -p sinocode-gui --lib`：176 passed；`gui && npm run typecheck` 通过
- `pwsh ./scripts/check-wiring.ps1`：197 条契约 0 失败，零引用模块 28/28
- `cargo metadata --locked`、`pwsh ./scripts/check-docs.ps1`：通过

## 六、第三轮（2026-12-26）：编辑内核语义对齐 + 同步输出

| 能力 | Pi 参考 | 本项目落地 | 证据 |
|---|---|---|---|
| 同步输出 CSI 2026 | `terminal.ts` 每帧 `?2026h/l` 包裹防撕裂 | 事件循环唯一生产 `terminal.draw` 由 `draw_synchronized` 包裹（crossterm `Begin/EndSynchronizedUpdate`，全平台 ANSI；best-effort，失败路径也收尾） | `tui.rs` `draw_synchronized` |
| 词边界识别标点 | `word-navigation.ts`（空白/标点/词三类） | `char_class` 三分类：词段与 ASCII 标点段分别成词（`foo(bar)` 逐段删）、CJK 连段仍整段一个词、`\n` 硬边界不跨行 | `tui_edit.rs` `word_start`/`word_end` |
| kill-ring 连续剪切合并 | `kill-ring.ts`（prepend/append 累积） | `push_directed(text, prepend, accumulate)`：连续 Ctrl+W/Ctrl+U 片段拼前面、Alt+D/Ctrl+K 拼后面，Ctrl+Y 一次贴回按原文顺序的整段；任何非剪切编辑（打字/粘贴/撤销/历史回填/草稿恢复）打断合并链 | `tui_edit.rs` `KillRing::push_directed`、`tui.rs` `last_kill`/`note_non_kill_edit` |

设计要点：`last_kill` 只在四个剪切动作置位；`note_non_kill_edit` 收口全部
非剪切编辑路径（含粘贴、历史搜索还原、草稿恢复、项目切换清空）。
**不能**把打断收口进 `record_undo`——剪切动作同样压撤销帧，会把合并链掐断
（本轮实测踩过，已回退为逐路径挂接）。

同轮修复 GUI：隐藏 AI 面板再展开内容丢失——`Layout.tsx` 折叠走条件渲染把
ChatPanel 整棵卸载，默认标签 `default` 的会话不在 `OPEN_SESSIONS_KEY`
持久化名单里，重挂载即丢。改为与仪表盘一致的 CSS `hidden`（常驻挂载），
回归测试断言折叠/展开全程同一实例（`LayoutViewSwitch.test.tsx`）。

### 第三轮验证

- `cargo check -p sinocode-cli`、`cargo test -p sinocode-cli`：831 passed
- `cargo clippy -p sinocode-cli --all-targets -- -D warnings`：通过
- `cargo fmt --all -- --check`：通过
- `pwsh ./scripts/check-wiring.ps1`：207 条契约 0 失败，零引用模块 28/28
- `gui && npm run typecheck && npm run test`：942 passed / 1 skipped
- `gui && npm run test:e2e`：15 passed
