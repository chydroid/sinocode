# OpenIDEA 编辑器能力借鉴与分阶段提升计划

## 背景与范围

`D:\develop\sinocode-ref\openidea` 是一个 Rust + Tauri 2 的开源 IDE，前端使用 CodeMirror 6，后端按领域拆分为大量 `ide-*` crate。其 `src/editor` 模块约 5.3 MB（含测试），其中生产源码约 3.0 MB；`src/features/agents` 约 2.2 MB。用户要求借鉴其中关键代码与功能，提升 SinoCode 自带编辑器，并控制迁移代码总量不超过 5 MB。

SinoCode 当前 GUI 使用 React + Monaco，`gui/src/components/Editor.tsx` 已集成：

- 多标签、固定、批量关闭、预览/图片/Markdown/HTML 预览；
- Monaco 主题、语言检测、括号着色、内联补全、保存时格式化与 lint/diagnostic markers；
- CodeGraph 跳转定义（F12）与查找引用（Shift+F12）；
- AI 内联编辑（Ctrl+K）与会话文件 diff 接受/拒绝。

因此本计划不做 CodeMirror/Monaco 引擎替换，也不整块搬移 openidea UI。借鉴重点是：稳定的扩展点契约、IDE 常见编辑动作、编辑器到 Agent 的上下文供给，以及可独立验证的文本/分析算法。所有参照代码均来自 Apache-2.0 项目；SinoCode 同为 Apache-2.0。按「借鉴设计、重写实现、保留来源说明」执行，不复制第三方许可清单中归属其它权利人的素材。

## 差距判断

| 能力 | OpenIDEA | SinoCode 当前状态 | 结论 |
|---|---|---|---|
| 编辑器扩展体系 | `EditorContribution` / `registerEditorContribution`、动作与上下文键、`AgentContextSource` | 编辑器能力集中在 `Editor.tsx`，AI 引用仅文件树右键 `@file:path` | 借鉴契约分层，不迁移 CodeMirror 实现 |
| 基础编辑体验 | 查找/替换、折叠、粘性标题、缩进线、选区匹配、智能键、注释、文档注释、列选择等 | Monaco 原生部分能力已启用，但未系统化暴露/统一配置 | 优先以 Monaco 原生 API 实现可感知的 IDE 动作 |
| 代码洞察 | LSP + `Problems` + `Usages` + Code Vision + 结构导航 | lint 保存时运行，ProblemsPanel/F12/Shift+F12 已有 | 打通「诊断 → Agent 上下文」收益最高 |
| AI 协作 | Composer `@problems` / `@changes` / `@terminal`，`AgentContextSource` 抽象 | `@file:path` 单一路径引用 | 增加 `@problems` / `@selection` / `@open-files` 等上下文 |
| 文本模型 | Rope 文档、版本化变更集、UTF-16/字节坐标、磁盘重载最小 diff | 前端字符串状态 + Tauri `read_file`/`write_file` | 后端算法可选择性借鉴；涉及大改，放后期 |
| 项目分析 | 重复代码检测、结构化搜索替换（依赖 tree-sitter/ast-grep） | 项目级搜索/替换已有，结构搜索无 | 依赖较重，需先评估复用成本，不纳入前期 |

## 总体原则

1. **不换引擎**：保留 Monaco；openidea 的 CodeMirror 文件只作为语义与算法参考。
2. **生产接线优先**：每个新模块必须有真实生产调用点，并补可证明调用发生的测试；遵守 `scripts/check-wiring.ps1` 的零引用棘轮。
3. **分层验证**：前端改动先 `npm run typecheck`、vitest 定向测试，再做完整 GUI 验证；Rust 改动按 `cargo check -p` → 定向测试 → 全量序列递进。
4. **预算控制**：单阶段新增/改写源码以 KB 记录，累计远低于 5 MB；不引入大规模第三方依赖，不复制语言语法/主题素材。
5. **AI 友好**：编辑器动作输出结构化上下文（路径、行号、选中文本、诊断），并复用既有 `add-file-to-conversation` / chat 输入桥，不另造协议。

## 阶段计划

### 阶段 0：契约固化与基线（已完成本轮）

- 输出本计划，明确「借鉴设计而非替换引擎」。
- 记录当前调用点：`gui/src/components/Editor.tsx` 的 Ctrl+K、F12、Shift+F12、保存诊断；`gui/src/components/ChatPanel.tsx` 的 `add-file-to-conversation` 监听；`gui/src/components/FileTree.tsx` 的右键发送文件。
- 验收：文档通过 `pwsh ./scripts/check-docs.ps1`；不修改 Rust/crate 依赖。

### 阶段 1：编辑器上下文 → AI Agent（低风险，优先）

借鉴 openidea `AgentContextSource` 与 `problemsReport` 的设计，在 SinoCode 现有事件桥上增加结构化上下文来源：

- 新增纯函数模块 `gui/src/utils/editorAgentContext.ts`：定义 `DiagnosticContextItem`/`SelectionContext` 与 `format*` 函数，格式化选中代码、当前文件、打开文件和诊断列表；输出带语言围栏、相对路径、`行:列`，并设长度上限。
- 在 `ChatPanel.tsx` 的输入框增加 `@problems` / `@selection` / `@open-files` 轻量补全；选择后插入到输入框，沿用现有消息发送链路。
- 在 `Editor.tsx` 暴露编辑器上下文请求/响应事件，并提供 `Alt+Shift+C` 将选中代码直接送入聊天框。
- 测试：纯函数表驱动测试 + ChatPanel 输入框桥测试；验证无诊断/无选区时空结果不插入垃圾内容。
- 接线点：ChatPanel 事件监听与输入补全、Editor 右键/快捷键（具体触发方式在实现中确定）必须真实存在。
- 本轮已落地：`gui/src/utils/editorAgentContext.ts`、`@problems`/`@selection`/`@open-files` 候选、`editor-context-request/resolved` 事件桥、编辑器 `Alt+Shift+C` 选区入对话动作；对应测试见 `gui/src/utils/editorAgentContext.test.ts`、`gui/src/utils/refAutocomplete.test.ts`。

### 阶段 2：IDE 常见编辑动作补全（中低风险）

借鉴 openidea 对 IDEA 习惯的收敛方式，用 Monaco 原生 API 做一组高价值动作，而不是移植 CodeMirror 装饰器：

- 折叠/展开当前区域、粘性滚动（`stickyScroll`）、缩进参考线、选区匹配高亮、括号颜色主题联动。
- 智能注释/反注释、复制行、上下移动行、复制相对路径、在文件管理器中显示（后两者已有右键菜单雏形）。
- 查找/替换复用 Monaco 内置 find widget，并补统一快捷键与状态展示；避免重写 `find.ts` 22 KB 逻辑。
- 测试：编辑器动作注册表与快捷键契约测试；对可纯函数化的行操作做单元测试。
- 验收：不改变保存语义；不新增大型依赖；主题切换后Indent guides/选区颜色仍可读。
- 本轮已落地：`gui/src/utils/editorDisplayOptions.ts` 收敛共享显示配置（sticky scroll、缩进线、选区/出现次数高亮、空白字符显示），`StatusBar` 增加 Ln/Col；编辑器光标通过 `editor-cursor-changed` 事件传给 Layout。

### 阶段 3：编辑器扩展点轻量重构（中风险）

借鉴 openidea `EditorContribution` 的分层思想，把 `Editor.tsx` 中「Monaco 实例注册 / 动作 / 诊断 / AI 上下文」逐步拆成局部模块：

- 建立 `gui/src/editor/` 目录（或等价模块），提供 `registerEditorFeature` 契约，按语言/文件类型启用。
- 把 F12、Shift+F12、Ctrl+K、保存诊断等已接线能力迁入贡献点；迁移过程中保持行为与热键不变。
- 为贡献点注册表增加测试，断言贡献注册、禁用、重复注册与异常隔离。
- 风险控制：只在 `Editor.tsx` 完成接线后删除旧代码；禁止出现「注册了但没装配」的孤岛模块。
- 本轮已落地：新增 `gui/src/editor/editorFeatures.ts` 贡献点注册表（order 排序、`when` 过滤、重复 id 拒绝、异常隔离），`editorActions.ts` 承载 Esc/Ctrl+K/Alt+Shift+C/F12/Shift+F12，`editorContextSources.ts` 承载 `@problems`/`@open-files`/`@selection` 解析；三者都在 `Editor.tsx` 的 `handleEditorMount` 和 `editor-context-request` 监听器里真实装配。测试见 `gui/src/editor/editorFeatures.test.ts`。
- 阶段 3 取舍：不迁移 CodeMirror 的 lazy extension 与 notebook/diff 多形态契约；当前 Monaco 只有单编辑器实例，贡献点保持函数式、无全局可变注册，避免为了「可扩展」引入运行时插件复杂度。

### 阶段 4：文本模型与可靠版本同步（高风险，需独立立项）

借鉴 openidea `ide-text` 的版本化 `Document`、换行规范化、UTF-16/字节坐标、最小 diff 重载：

- 适用场景：大文件编辑、AI 外部改写后的增量同步、LSP/diagnostic 坐标正确性。
- 可能路径：在 GUI Tauri 侧或独立小 crate 引入 ropey + similar，提供 `apply_edits` / `diff` 命令；前端仍用 Monaco model 版本。
- 前置条件：阶段 1–3 完成；有真实 bug/性能数据证明当前全量字符串同步成为瓶颈。
- 验收：crate 级 proptest/回归；`cargo check` → `cargo test -p <crate>` → 全量验证序列。
- 预算澄清：本计划的 5 MB 指「借鉴 OpenIDEA 代码的总量上限」，用于控制 SinoCode 二进制/维护成本，不是单个文件的 IPC 读取上限。阶段 1–3 改写量约 1.2k 行，远低于该预算；阶段 4 仍只取文本模型契约与少量可验证算法，不整块复制 `ide-text`。
- 阶段 4 本轮落地：新增 `gui/src/utils/textVersionSync.ts`，借鉴 `ide-text` 的换行归一化与版本边界契约，提供 `normalizeLineEndings` / `contentVersion` / `decideExternalSync` / `positionFromUtf16Offset`。在 `Editor.tsx` 的 AI 工具回读、会话变更单文件/全部还原路径上装配冲突判定：本地有未保存编辑且磁盘内容也已变化时跳过覆盖，避免静默丢失。测试见 `gui/src/utils/textVersionSync.test.ts`。
- 阶段 4 验证结果：`npm run typecheck` 通过；定向 vitest 25/25 通过；全量 vitest 64 个测试文件通过、1 个跳过，686 个测试通过、1 个跳过。`check-wiring.ps1` 152 条接线契约通过，无新增零引用模块。
- 阶段 4 取舍：不引入 ropey 或新的 Tauri 命令；Monaco 自带 model version 与 `applyEdits` 仍是编辑真源。借鉴代码量约 2 个小型 TS 模块，远低于 5 MB 总预算；后续若要引入字节/UTF-16 双向坐标命令，需单独评估 IPC 与二进制体积。

### 阶段 5：项目级代码分析（暂缓，按需立项）

借鉴 `ide-analysis` 的重复检测与结构搜索思路，但其依赖 `ast-grep-core` + tree-sitter + rayon，且当前项目已有搜索/替换能力：

- 先评估 SinoCode 现有 codegraph 是否可提供语法树；若能，复用现有索引而不是引入第二套语法体系。
- 若立项，限定为独立工具/面板，不把 AST 依赖塞进 GUI 主二进制；需单独评审二进制体积与编译时间。

## 预算与安全边界

- 参照代码目录：`src/editor` 生产源码约 3.0 MB、`src/features/agents` 约 2.2 MB，合计已超过 5 MB，故只取契约与少量算法，整体迁移预算按「新增/改写源码 < 1 MB」控制。
- 不复制 openidea 的第三方素材（图标、主题、grammar、IntelliJ 资源、JDT 插件等）。
- 每个阶段单独提交/记录变更量；若某阶段估算超过 1 MB 或引入重型依赖，需先回到本计划重新评估。

## 当前阶段的验证清单

- 只改文档：运行 `pwsh ./scripts/check-docs.ps1`。
- 阶段 1–3 前端改动：`cd gui && npm run typecheck && npm run test`，必要时跑 `npm run test:e2e`。
- 阶段 1+2 最终全量前端测试完成：`npm run typecheck` 通过；`npm run test` 结果 62 个测试文件通过、1 个跳过，673 个测试通过、1 个跳过（既有 `timestampBackfill.repro`）。
- 阶段 3 全量前端测试完成：`npm run typecheck` 通过；`npm run test` 结果 63 个测试文件通过、1 个跳过，680 个测试通过、1 个跳过（既有 `timestampBackfill.repro`）。`check-wiring.ps1` 152 条接线契约通过，无新增零引用模块。
- `pwsh ./scripts/check-wiring.ps1` 通过：152 条接线契约，零引用模块无新增。
- 任何 Rust 改动：按 `AGENTS.md` §2 的分层验证顺序，先在目标 crate 内收敛。
- 文档或接线契约变化：运行 `pwsh ./scripts/check-wiring.ps1`。

## 门禁现状说明（2026-12-03）

- `pwsh ./scripts/check-docs.ps1` 当前失败于 `third_party/dingtalk-stream-patched/README.md` 的 4 条历史坏链，与本轮新增文档无关；新增的 `docs/openidea-editor-improvement-plan.md` 内部无坏链。
- `pwsh ./scripts/check-file-sizes.ps1` 当前失败于 `crates/sinocode-core/src/agent/tests/part2.rs`（8146 行 > 8000），属工作树既有改动；本轮只改前端与新增文档，没有触及该 Rust 文件。
- 工作树原本有 23 个已修改文件；本轮仅暂存自己修改的 12 个路径，未使用 `git add -A`/`git add .`。
