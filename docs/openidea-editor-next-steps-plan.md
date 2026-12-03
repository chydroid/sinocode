# OpenIDEA 借鉴：SinoCode 简易编辑器进一步提升方案（暂不执行）

## 结论先行

本轮重新阅读 OpenIDEA 的 `src/editor` 与 `src/features/agents` 后，判断下一步**不应继续做大型文本模型/后端 RPC 迁移**，而应围绕「轻量、纯函数、能接进现有 Monaco/React 事件桥」做一组小而确定的 IDE 体验增强。

关于 5 MB 约束，按维护者更正后的口径理解为：**从 OpenIDEA 借鉴进 SinoCode 的代码总量必须少于 5 MB**，不是单次读取量或 IPC 大小。实测参考目录 `src/` 下 2044 个非测试 TS/TSX 文件约 19.2 MB，其中 `src/editor` 303 个文件约 2.80 MB、`src/features/agents` 95 个文件约 1.26 MB；第一轮聚焦的 editor+agents 合计约 4.06 MB，第二轮新增的 16 个候选文件约 51.7 KB，合计仍低于 5 MB。这里的「借鉴」按重新实现的 SinoCode 源码体积计，且只取契约/算法，不复制 UI、CSS、CodeMirror 实现或第三方素材；即使参考阅读量较大，也不会把超过 5 MB 的第三方代码搬入项目。

已完成阶段 0–4 分别覆盖：计划与调用点基线、编辑器→Agent 上下文、显示配置与 Ln/Col、轻量贡献点注册、外部改写冲突保护。现有 `gui/src/editor/editorFeatures.ts`、`editorActions.ts`、`editorContextSources.ts` 已提供可注册/可测试的贡献点骨架，因此下面新增项应优先复用这套骨架，而不是再造一层生命周期容器。下一阶段建议从下面 P1→P5 顺序推进，每一项都必须是「真实生产接线 + 测试 + grep 文件:行号」，不造孤岛模块。

第二轮补充发现见 P6–P9：P6 重复标签消歧风险最低；P7 导航历史收益高但接线面较大；P8 关联文件跳转采用可注册 provider；P9 仅保留为纯函数候选。原 P5 的流式绘制项因没有用户可观测问题证据，建议降级为条件触发，不作为近期必做项。下方引用 OpenIDEA 源码行号时均指 `D:/develop/sinocode-ref/openidea/src/` 下的相对路径。

## 筛选原则

1. **借鉴代码而非移植引擎**：OpenIDEA 是 CodeMirror 6，SinoCode 是 Monaco；只取行为语义和纯算法，不复制 `@codemirror/*`、grammar、主题、CSS、dialog 组件。
2. **小文件优先**：优先参考 < 5 KB 的模块；单个功能重写后控制在约 50–200 行 TS。
3. **优先已有数据**：复用 `Editor.tsx` 的 tab/model/selection、现有 `codegraph_find_definition` / `codegraph_find_references` / `search_symbols` / `git_*` / chat 输入桥，不新增重量级依赖。
4. **行为不变优先**：先不改变保存/回滚语义；新动作以复制、导航、提示、防覆盖为主，编辑动作只在可验证后再启用。
5. **生产接线硬门**：每个新 `gui/src/utils/*` 模块必须在 `Editor.tsx` / `ChatPanel.tsx` / `GitPanel.tsx` 中有真实调用点，并有 vitest 证明调用发生。

## 推荐路线

### P1：`@file` 行号引用（最高收益，低风险）

**OpenIDEA 参考**
- `src/editor/core/selectedLines.ts`（约 0.8 KB）：把选区折算为 1-based 首末行；选区结束在行首时不包括该行。
- 关键函数：`selectedLines.ts:4` 的 `selectedLines`、`selectedLines.ts:13` 的 `selectedLineContext`。
- `src/features/agents/copyReference.ts`（约 4.4 KB）：生成 `@src/app.ts` / `@src/app.ts:12-18`；`copyReference.test.ts` 覆盖相对路径、行范围、文件夹、工作区外路径。
- 关键函数：`copyReference.ts:19` 的 `agentReferences`、`copyReference.ts:50` 的 `contextTargets`。
- `src/features/agents/references.ts`（约 2.2 KB）：`sendSelection()` 把当前文件+选区加入 composer；`trackEditorCopies()` 记录复制来源供粘贴引用。
- 关键函数：`references.ts:9` 的 `sendSelection`、`references.ts:22` 的 `trackEditorCopies`。
- `src/features/agents/composerModel.ts` 中 `mentionOf` / `referenceOf` / `withIdeContext`：引用格式与去重规则。
- 关键函数：`composerModel.ts:310` 的 `referenceOf`、`composerModel.ts:504` 的 `mentionOf`、`composerModel.ts:529` 的 `withIdeContext`。

**SinoCode 现状**
- 已有 `@file:path` 补全/解析（`gui/src/utils/refAutocomplete.ts`、`crates/sinocode-core/src/context_reference.rs`），但没有行号语法；`Alt+Shift+C` 目前把整块 Markdown 选区文本写入输入框。
- 现有 `formatSelectionContext` 输出人类可读块，不等于可执行的 `@file` 引用；后端 `parse_references` 目前只认 `@file:target`，`target` 为 `[^\s]+`，因此 `@file:src/main.rs:10-20` 会被当成普通字符串，需决定是否让后端支持行范围。

**建议实现**
- 新增 `gui/src/utils/editorFileReferences.ts`：`relativeToProject(path, root)`、`selectionLineRange(startLine, endLine, endColumnOrOffset)`、`formatFileMention(path, root, lines?)`、`formatAgentReference(targets)`。输出优先兼容现有 `@file:`：`@file:src/main.rs:10-20`；若担心后端误展开整文件，则第一阶段只写入输入框、不请求 Agent 展开。
- 在 `Editor.tsx` 的 `Alt+Shift+C` 动作中改为插入 compact mention，或新增 `Alt+Shift+R`（复制/发送引用）并保留旧行为；复制路径菜单增加「复制 Agent 引用（含行号）」。
- 在 `ChatPanel.tsx` 的 `@file:` 补全处接受带 `:line` / `:start-end` 的输入；后端若扩展，必须同步 `docs/rpc.md`/事件快照与 `context_reference.rs` 单测。

**验收**
- 选区结束在下一行行首时不包含末行；单行选择输出 `@file:path:12`，多行输出 `@file:path:12-18`。
- 工作区外路径保留原样；重复 mention 不重复插入；代码块中的 mention 不解析（后端扩展时）。
- 接线点 grep 到 `Editor.tsx`、`ChatPanel.tsx`（或 `GitPanel.tsx` 若做提交引用）。

### P2：导航条/面包屑符号链（中收益，中风险）

**OpenIDEA 参考**
- `src/editor/core/view/outline.ts`（约 1.1 KB）：`symbolChain` / `declarationChain`，按 1-based `(line,col)` 找出包含光标的最外层到最内层符号。
- 关键函数：`outline.ts:6` 的 `symbolChain`、`outline.ts:19` 的 `declarationChain`。
- `src/editor/core/view/navBar.ts`（约 4.2 KB）：`navSegments` 生成 `project › dirs › file › symbols`，`filterNavChildren` 做 speed search，`stepSegment` 处理左右键。
- 关键函数：`navBar.ts:28` 的 `navSegments`、`navBar.ts:74` 的 `filterNavChildren`、`navBar.ts:111` 的 `stepSegment`。
- `src/editor/core/breadcrumbs.ts`（约 1.2 KB）：按 tab 记录面包屑显隐覆盖。

**SinoCode 现状**
- `Editor.tsx` 已有路径面包屑 `: line : column`，但没有符号链；`SymbolSearch.tsx` 依赖 `search_symbols` 后端命令，能拿定义式符号。

**建议实现**
- 新增 `gui/src/utils/editorSymbolChain.ts`：`symbolChain(items, line, column)`、`declarationChain(...)`、`breadcrumbSegments(path, root, chain, line, column)`；类型使用现有 `SymbolSearch` 结果或定义最小 `OutlineItemLike`。
- 在 `Editor.tsx` 的 `editor-cursor-changed`/面包屑渲染处调用 `search_symbols` 或复用已有 `symbol-search` 结果，展示 `文件 › 符号 › 子符号` 点击跳转。
- 若每次光标移动都请求后端过重，先只做纯函数与「打开 Symbol Search 时显示当前链」；避免触发全量索引。

**验收**
- 光标在符号范围内时链从外到内；在符号名 range 内才进入 declaration chain；离开符号为空。
- 路径分段与当前 `Editor.tsx` 的路径面包屑兼容，不改变 `Ln/Col`。
- 有真实生产调用点；失败时不崩、不闪烁。

### P3：窗口聚焦时的磁盘同步调度（中收益，低风险）

**OpenIDEA 参考**
- `src/editor/core/diskSync.ts`（约 1.7 KB）：窗口 focus 后 debounce 200ms；同一 project/lightEdit 才同步；running/pending 合并慢检查期间的新 focus；项目替换后丢弃旧检查结果；可设置关闭。
- 关键函数：`diskSync.ts:4` 的 `installDiskSync`、`core/sync/diff.ts:8` 的 `minimalChanges`。
- `src/editor/core/sync/diff.ts`（约 0.6 KB）：`minimalChanges(a,b)` 用 diff 生成多个小变更，避免单个大跨度变更拖走光标/视图。

**SinoCode 现状**
- 阶段 4 已加外部改写冲突判定，但目前只在 AI 工具回读、会话变更还原路径生效；用户切回窗口后不会主动检测磁盘变化。
- Monaco 自带 `applyEdits`，无需引入 `ropey`；最小 diff 可用现有 `similar` 或前端 LCS 思路，但不要新建 Tauri 命令。

**建议实现**
- 新增 `gui/src/utils/focusSync.ts`：`createFocusSync({delay, canSync, sync, onError})`，返回 listener + dispose；只做调度器，不动内容。
- `Editor.tsx` 监听 `window.focus`/`visibilitychange`，对当前活动 tab 调 `read_file`，走阶段 4 的 `decideExternalSync`；产生最小编辑时用 Monaco `executeEdits`，保留 undo 栈；冲突时 toast 提示，不静默覆盖。
- 测试用 fake timers 断言 debounce、running/pending、项目/活动 tab 切换后丢弃旧结果、dispose 移除监听。

**验收**
- 无本地未保存编辑时，磁盘变化可同步到编辑器且光标不跳；有冲突时不覆盖并提示。
- 不新增 Rust 代码；不触发 `cargo` 全量验证。

### P4：复制路径/引用选择器（中收益，低风险）

**OpenIDEA 参考**
- `src/editor/core/copyPathChooser.ts`（约 1.8 KB）：选择器的纯数据构造，每项有 `preview`/`shortcut`/`run`。
- 关键函数：`copyPathChooser.ts:10` 的 `copyPathPopup`、`editor/actions.ts:692` 的 `pathWithLines`、`editor/actions.ts:697` 的 `copyPathPopup`。
- `src/editor/core/actions.ts` 中 `pathWithLines` / `copyPathPopup` / `editor.copyPathWithLineNumber`：提供绝对路径、文件名、content root 相对路径、带行号路径、复制引用。
- `src/editor/core/copyReference.ts`（约 4.7 KB）：`qualifiedReference` 按语言生成 FQN；只借鉴 Rust/Python/Go 的轻量规则。
- 关键函数：`copyReference.ts:71` 的 `qualifiedReference`。

**SinoCode 现状**
- `Editor.tsx` 的 tab 右键只有「复制路径」（`copyTabPath`），FileTree 也有复制路径；没有「带行号」「相对路径」「Agent 引用」「FQN」的选择器。

**建议实现**
- 新增 `gui/src/utils/editorPathCopy.ts`：返回 `{ id, label, preview, value }[]`，包括 `Absolute`、`Workspace-relative`、`File name`、`Path:line`、`@file:path:line`。
- 在 `Editor.tsx` 的 tab 右键新增「复制路径/引用…」菜单，复用现有 `ConfirmDialog`/轻量弹层或简单 dropdown；点击项写入剪贴板并 toast。
- 对 Rust/Python 可追加 `qualifiedReference` 的纯函数版本，但只有拿到 symbol chain 时才展示 FQN（依赖 P2，不阻塞 P4 主体）。

**验收**
- 选区行号规则与 P1 一致；复制项 preview 与最终值一致；无活动文件时给出空列表或禁用。

### P5：Agent 消息回复的流式绘制与引用解析（低到中收益，需谨慎）

**OpenIDEA 参考**
- `src/features/agents/reveal.ts`（约 4.2 KB）：`revealStep`、`revealBoundary`、`withoutBrokenTail`，按 grapheme 分批显示流式文本，避免半个 emoji/组合字/_flag_ 被画出；隐藏 tab 不绘制，显示后一次性补齐。
- 关键函数：`reveal.ts:22` 的 `revealStep`、`reveal.ts:37` 的 `revealBoundary`、`reveal.ts:49` 的 `withoutBrokenTail`。
- `src/features/agents/symbolLinks.ts`（约 3.3 KB）：按 folder+name 批量查符号并缓存，优先回复中提到的文件和任务 cwd。
- 关键函数：`symbolLinks.ts:14` 的 `lookupSymbols`、`symbolLinks.ts:58` 的 `symbolTargets`。

**SinoCode 现状**
- `ChatPanel.tsx`/`chatTransformers.ts` 已有完整 streaming 累积与 flush，但 `MessageItem` 直接渲染完整内容；没有 grapheme 安全截断。
- `SymbolSearch.tsx` 调 `search_symbols`；ChatPanel 未把模型回复中的符号名转成可点击链接。

**建议实现**
- 先在 `gui/src/utils/streamReveal.ts` 只做纯函数 `revealStep` / `revealBoundary` / `withoutBrokenTail` 与单测；不做 hook，不改变现有渲染。
- 如有明确用户反馈流式跳跃/半个 emoji 问题，再接 `MessageItem` 的 `isStreaming` 分支；否则保留为候选，不强行接线（避免违反“必须真实装配”原则）。
- 符号链接建议只做「回复中出现的 `@symbol:name` / 反引号符号名 → 搜索结果可点击」；需要后端批量查询时先评估现有 `search_symbols` 是否够用。

**验收**
- 纯函数必须覆盖 emoji、组合字、flag、半 surrogate；未接线前不宣称已具备能力。
- 接线后需证明 streaming 文本最终与原始内容一致，且不增加每 token 全量 rerender。

## 暂不建议移植的能力

| 能力 | OpenIDEA 参考 | 不做的理由 |
|---|---|---|
| 剪贴板历史 / 行复制模式 | `core/clipboardHistory.ts`（8.1 KB）及 `cm/clipboard` | 与 Monaco 原生 clipboard/column selection 语义差异大，且涉及系统剪贴板权限/安全，收益不足以覆盖回归成本。 |
| 完整 Quick Open / FindBar / split / column mode | `core/actions.ts` 大量 CodeMirror 命令 | 多数 Monaco 已内置；重写会重复造轮子并扩大 bundle。 |
| 完整 `ide-text` Rope / 版本化文档迁移 | 阶段 4 已做轻量冲突保护 | 用户目标是“简易编辑器进一步提升”，引入第二套文档真源风险过高。 |
| 大段 commit message agent 工作流 | `commitMessage.ts`（14.2 KB） | 依赖 OpenIDEA 的 task/agent/settings/store 体系；SinoCode 已有 GitPanel/聊天桥，若做需独立产品需求。 |
| 导航栏弹层 UI、复制路径弹层 CSS | `navBar.ts` / `copyPathChooser.ts` / 相关 CSS | 只借鉴数据模型和纯函数；UI 用现有 React 组件风格重写。 |

## 每阶段统一接线与验证模板

- 新模块：`gui/src/utils/<name>.ts` + `<name>.test.ts`，优先纯函数；若含 hook/组件，必须有对应 render 测试。
- 生产接线：`Editor.tsx` / `ChatPanel.tsx` / `GitPanel.tsx` 的真实事件或菜单回调；提交前 `rg -n "<function>" <production files>` 给出文件:行号。
- 贡献点复用：动作新增到 `createEditorActionFeatures` 并返回 `EditorActionFeature[]`；上下文源新增到 `createEditorContextSourceFeatures`；导航 provider 若采用 P8，必须注册到生产装配文件并在 `Editor.tsx` 的真实快捷键/菜单回调中消费，禁止只保留 `register*` 定义。
- 前端验证：`cd gui && npm run typecheck` → `cd gui && npm run test -- <相关测试>` → `cd gui && npm run test` → `pwsh ./scripts/check-wiring.ps1` → `git diff --cached --check`。
- 不改 Rust：不触发全量 cargo 验证；如 P1 要扩展 `@file` 行号解析，则作为单独 Rust 小步，按 AGENTS.md §2 分层验证。
- 提交纪律：只 `git add` 本阶段文件；禁止 `git add -A`；提交前 `git status`/`git diff --cached --name-only` 复核。

## 建议下一步选择

原计划优先做 **P1：`@file` 行号引用**。它最贴近 OpenIDEA 的 Agent 协作设计，参考代码小、测试边界清晰，且 SinoCode 已有 `@file:` 引用与 `Alt+Shift+C` 基础，接线成本低。P3 可作为独立第二项；P2/P4 依赖更多 UI 取舍；P5 先保留纯函数候选，除非有明确的流式体验问题证据。

**P6 重复标签消歧已作为「用户一眼可见、前端单步可验证」的快赢先行实施**，见下方实施记录。后续仍建议按 P1 → P3 → P7/P8 推进；P2/P4 依赖更多 UI 取舍；P5 与 P9 不建议在没有明确问题证据时接线。

## 第二轮补充发现（未执行）

本轮重新检查了第一轮未重点覆盖的 `editor/core/model`、`editor/navigation`、`src/ui` 与 `features/agents` 小文件。筛选标准是：可重写为纯函数或小注册表、能与 Monaco/React 现有状态对接、无需复制 CodeMirror 或第三方 UI、接线点明确。补充候选参考源码共约 51.7 KB（P6 1.9 KB；P7 8.0 KB；P8 12.5 KB；P9 1.6 KB；暂缓项约 27.7 KB），低于 5 MB 总预算；实际落地仍应只重写必要逻辑。

### P6：重名标签页消歧（已实施，接线见下）

**OpenIDEA 参考**
- `src/editor/core/model/tabTitles.ts:18` 的 `disambiguateTitles(paths, titleOf?)`：仅对 basename 重复的标签追加最短的区分性父目录，唯一目录优先，其次用最短唯一路径后缀，最后回退到最后一段目录。
- 参考文件约 1.9 KB；没有依赖 UI 框架或 CodeMirror，是第二轮最轻的候选。

**SinoCode 现状与缺口**
- `Editor.tsx:493` 打开文件时用 `path.split(/[\\/]/).pop()` 作为 `tab.name`；`Editor.tsx:1636` 直接渲染 `tab.name`；多个 `mod.rs`、`lib.rs`、`index.ts`、`__init__.py` 会显示成同名标签。
- `gui/src/utils/editorTabs.ts:10` 已有 `sortTabsForDisplay`，但只处理工具 Tab/固定 Tab 排序，没有标题消歧。

**建议实现**
- 新增 `gui/src/utils/editorTabTitles.ts`：`normalizeTabPath(path)`、`disambiguateTabTitles(tabs)`、`tabTitleFor(tab, disambiguated)`；兼容 Windows `\` 与 POSIX `/`，工具 Tab 保持原显示名，图片 Tab 可继续用文件名。
- 在 `Editor.tsx:1560` 的 `sortedTabs` 之后计算 `tabTitles`，把 `Editor.tsx:1636` 的显示文本和 `aria-label`/`title` 分别改为「短消歧标题」和「完整路径」；不改变 `tab.path`、排序和关闭逻辑。
- 测试覆盖同名不同父目录、同名同父目录不同后缀、三段路径重复、工具 Tab 不参与、Windows 路径分隔符。

**验收**
- 接线点至少 grep 到 `Editor.tsx` 中 `disambiguateTabTitles`/`tabTitleFor` 的真实调用；测试断言渲染出的短标题包含区分目录。
- 不改变 `Ctrl+K`、F12、Shift+F12、Alt+Shift+C、`@problems`/`@selection`/`@open-files`、保存诊断与 Ln/Col。

**实施记录（本轮）**
- 已新增 `gui/src/utils/editorTabTitles.ts` 与 `gui/src/utils/editorTabTitles.test.ts`，以纯函数实现 basename 分组、唯一父目录/路径后缀消歧、Windows/POSIX 路径兼容。
- 生产接线：`gui/src/components/Editor.tsx:31` 导入、`gui/src/components/Editor.tsx:1562` 计算 map、`gui/src/components/Editor.tsx:1613` 逐 tab 解析显示名、`gui/src/components/Editor.tsx:1639` 渲染、`gui/src/components/Editor.tsx:1651` 同步到关闭按钮无障碍名；`title` 仍保留完整路径。
- 接线测试：`gui/src/components/EditorTabTitles.test.tsx` 通过 `open-file` 事件打开两个同名 `lib.rs`，断言 tab 文本与关闭按钮 aria-label 都包含父目录后缀。
- 验证：`npm run typecheck`；定向 vitest 17/17；全量 vitest 695 passed / 1 skipped；`pwsh ./scripts/check-wiring.ps1` 152 条契约通过。

### P7：前进/后退导航与最近编辑位置（中高收益，中风险）

**OpenIDEA 参考**
- `src/editor/core/model/navHistory.ts:32` 的 `NavigationHistory`：`update` 区分普通光标移动与真正导航，同目标/近行合并，删除路径时清理条目，`back`/`forward` 跳过失效项，`snapshot` 供 Recent Locations 使用。
- `src/editor/core/model/navHistory.ts:55` 的 `update`、`:80` 的 `back`、`:98` 的 `forward`、`:116` 的 `removePath`、`:147` 的 `snapshot`。
- `src/editor/core/model/editHistory.ts:14` 的 `EditHistory`：记录最近编辑位置，`record`/`back`/`forward`/`removePath` 都在 60 条以内；编辑会重置回退游标。
- 参考文件约 5.7 KB + 2.2 KB；模型本身无 CodeMirror 依赖，`NavigationHistory.isNavigation` 那段可改成 Monaco 事件判断。

**SinoCode 现状与缺口**
- 已有文件打开、诊断跳转、符号跳转与 `goto-line` 事件（`Editor.tsx:1543`、`Layout.tsx:770`、`Layout.tsx:1255`），但跳转后无法像 IDE 一样返回原位置。
- `Editor.tsx:1520` 已监听 `onDidChangeCursorPosition`；`saveTab` 在 `Editor.tsx:1049`，可从成功写入/编辑事件中记录位置。

**建议实现**
- 新增 `gui/src/utils/editorNavigationHistory.ts`：定义 `NavigationLocation { path, line, column, navigationKind }`，实现 `NavigationHistory`/`EditHistory` 的纯逻辑；不复制 `Transaction`/`NavigationLocation` 类型。
- 在 `Editor.tsx` 中通过 `EditorActionFeature` 注册 Alt+Left / Alt+Right 动作，并把 `goto-line`、F12、Shift+F12 解析成功、符号/诊断跳转标记为 navigation；普通光标移动只更新当前条目。
- 在成功保存或 Monaco `onDidChangeModelContent` 的节流路径记录编辑位置；关闭/删除 tab 时调用 `removePath`。
- 第一阶段不做 Recent Locations UI，只做前进/后退和「最近编辑位置」动作，避免把弹层 UI 混进本阶段。

**验收**
- 纯模型测试覆盖 tab 切换、goto-line、近行合并、前进栈截断、删除路径、编辑重置回退游标。
- 生产测试通过 mock 的 `EditorActionHost` 断言 Alt+Left/Alt+Right 调用了 `back`/`forward`，并在 `Editor.tsx` grep 到装配点。
- 快捷键不能覆盖 Monaco 默认 Alt+Left/Alt+Right 词移动语义之外的现有行为；若与 HotkeysPanel 冲突，先只提供菜单项。

### P8：关联文件与 Go-to-Test 导航（可注册 provider，中收益）

**OpenIDEA 参考**
- `src/editor/relatedProviders.ts:29` 的 `registerRelatedProvider`：可注册 provider 返回 `RelatedItem[]`，`relatedItems` 合并结果、按 `path:line` 去重、忽略失败 provider。
- `src/editor/navigation/testNaming.ts:26` 的 `isTestName`、`:39` 的 `testNamesFor`、`:53` 的 `subjectNamesFor`、`:90` 的 `rankCandidates`、`:106` 的 `rustTestModuleOffset`：按文件名约定在源码/测试间互查，并按相对根路径+共同前缀排序。
- `src/editor/navigation/headerSource.ts:17` 的 `counterpartNames`、`:37` 的 `rankCounterparts`：C/C++ 头文件与源文件互查。
- `src/editor/navigation/componentFiles.ts:47` 的 `componentUrls`、`:60` 的 `componentFileItems`：React/Vue/Angular 同 stem 的 tsx/css/spec/stories 文件与 templateUrl 引用。
- 参考文件约 1.5 KB + 5.2 KB + 2.8 KB + 3.9 KB；逻辑以文件路径和文本正则为主，可用现有 `list_project_files`/`search_files` 驱动。

**SinoCode 现状与缺口**
- `ChatPanel.tsx:3020` 已有 `list_project_files`，`SymbolSearch.tsx:79` 已有 `search_symbols`，`Editor.tsx:1486` 已有 `goto-line` 跳转；没有「相关文件」动作或 provider 注册表。
- SinoCode 是 Rust+React 项目，优先落地 Rust 测试模块、Rust/JS/TS/Python/Go 测试文件互查；C/C++ 与组件文件作为 provider 示例，不必一次做全。

**建议实现**
- 新增 `gui/src/utils/editorRelatedProviders.ts`：`RelatedFileItem`、`registerRelatedProvider`、`relatedItems`；复用 `EditorFeatureRegistry` 的注册/注销风格，但不要塞进 action/context-source 联合类型，避免语义混乱。
- 新增 `gui/src/utils/editorTestNaming.ts`：只重写 `isTestName`、`testNamesFor`、`subjectNamesFor`、`rankCandidates`、`rustTestModuleOffset`，全部输入为规范化 `/` 路径；不创建测试文件，只做导航与候选排序。
- 新增 `gui/src/utils/editorCounterpartFiles.ts`：实现 `counterpartNames`/`rankCounterparts`，用于 C/C++ header/source；`componentFileItems` 可延后到确有 React/Vue 用户反馈时再做。
- 生产装配：`Editor.tsx` 中注册内置 provider 并在 `EditorActionFeatures` 中新增「相关文件…」动作；点击候选时复用 `open-file`/`goto-line` 事件。若动作需要新快捷键，优先使用命令面板而非占用 Ctrl/K/F12 现有键位。

**验收**
- provider 测试必须证明重复注册可注销、失败 provider 不影响其它结果、同一 `path:line` 去重。
- `editorTestNaming.test.ts` 覆盖 `foo.rs` ↔ `#[cfg(test)] mod`、`foo.rs` ↔ `foo_test.rs`、`foo.test.ts` ↔ `foo.ts/foo.tsx`、`test_foo.py` ↔ `foo.py`、`foo.go` ↔ `foo_test.go`。
- grep 给出 `registerRelatedProvider` 的生产调用点、`relatedItems` 在 `Editor.tsx` 或 `editorActions.ts` 的生产调用点；仅有 provider 定义不算完成。

### P9：选区扩展/收缩栈（候选，不建议近期接线）

**OpenIDEA 参考**
- `src/editor/core/model/selectionStack.ts:19` 的 `emptyStack`、`:23` 的 `extendSelection`、`:36` 的 `shrinkSelection`（约 1.6 KB）：保存选区栈，扩展时推入当前范围，收缩时恢复栈顶。
- `src/editor/core/wordCompletion.ts` 的 `prefixStart`/`expandCandidates`/`cyclicExpandWord` 与 `src/editor/core/model/camelHumps.ts` 的驼峰边界也可用于「按标识符/驼峰扩展选区」。

**SinoCode 现状与取舍**
- Monaco 已自带 bracket/word 级别的 `editor.action.smartSelect.*`，再引入一套选区栈会与内置语义冲突；且 OpenIDEA 的候选 range 由 CodeMirror 语法树提供，本仓库要复现需要额外解析，收益不足以覆盖风险。
- 若未来要做，只建议先重写 `identifierCase.ts`/`camelHumps.ts` 为 `gui/src/utils/editorIdentifierText.ts` 纯函数，并接到「转换选中标识符大小写」这一独立动作；在那之前不注册任何选区扩展动作。

### 暂缓项补充理由

| 能力 | OpenIDEA 参考 | 暂缓理由 |
|---|---|---|
| 文件只读切换 / 行尾符切换 | `src/editor/core/fileAttributes.ts:16` 的 `readOnlyQuestion`、`:38` 的 `toggleReadOnly`、`:55` 的 `offerMakeWritable`、`:68` 的 `setLineSeparators` | SinoCode 前端的 `FiLock` 目前表示 tab 固定而非文件只读；后端尚未确认可写位/换行符写入命令，且 Monaco `readOnly` 不能替代磁盘权限。需先定义 Tauri 契约，不能在计划里默认具备。 |
| Code Vision 开关 | `src/editor/core/codeVision.ts:25` 的 `codeVisionShown`、`:28` 的 `toggleCodeVision`、`:31` 的 `codeVisionMenuItems` | SinoCode 目前主要使用 Monaco suggest 与诊断，没有稳定 CodeLens/inlay hints 数据源；先做开关会出现「菜单有、效果无」的孤岛。 |
| 测试失败一键发给 Agent | `src/features/agents/testFailure.ts:27` 的 `failureDraft`、`:48` 的 `diagnoseTestFailure` | 设计值得借鉴：截断日志、保留 expected/actual、附 `@path:line`、以可编辑草稿进入输入框。但 SinoCode 当前没有从测试运行树拿到结构化 `TestFailure` 的前端链路，需先有 run/test 面板契约；可并入 P1 完成后的 agent 上下文扩展，不单独立项。 |
| 通用速度搜索匹配 | `src/ui/match.ts:6` 的 `fuzzyMatch`、`:16` 的 `wordMatch`、`src/features/search/common/rank.ts:23` 的 `matchText` | 适合作为 P2/P4/P8 的公共排序工具，但单独引入时没有真实消费者；应按需提取 `matchText`/`byScore`，不要先造工具库再找用途。 |
