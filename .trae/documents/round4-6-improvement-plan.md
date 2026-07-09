# Round 4-6 提升计划：对照主流 Code Agent 补齐 GUI 体验与工作流

## Context（背景与动机）

项目经过 Round 1-3（v0.1.19）已具备 87+ 工具、21 斜杠命令、37 核心模块、Headless 模式、@file 引用后端、CNCODER.md 记忆、Persistent Memory FTS5、Skills 系统、Outcomes 评分、会话分支后端、Hooks（25 事件）、MCP（客户端+服务端）、Subagent（inline+fork）、多 provider、Architect 模式、auto_commit/lint/test、edit_transaction、25 GUI 组件。

**差距分析结论**：后端能力已非常完善，但存在"最后一公里"问题——多个后端已实现的核心能力未在 GUI 暴露。对照 Claude Code / Cursor / Aider，最影响用户体验的差距集中在 GUI 集成层。

本次 Round 4-6 聚焦"接入已有后端能力 + 补齐主流 agent 标配工作流"，避免重复造轮子。

---

## Round 4：@引用补全 UI + 会话分支 UI（接入已实现后端）

### 4.1 @file/@symbol 引用补全（对标 Cursor 的 @ 引用 UX）

**现状**：`crates/cncoder-core/src/context_reference.rs` 已完整实现 `@file:`/`@symbol:`/`@docs:`/`@url:` 解析与展开，`agent.rs:2775` 在 `Agent::run()` 中自动调用 `expand_references_in_text`。但 `gui/src/components/ChatPanel.tsx` 的 textarea（line 227）只有斜杠命令补全（line 491），无 `@` 触发弹窗。

**实现**：
- 新增 `gui/src/utils/refAutocomplete.ts`：导出 `detectAtReference(value, cursorPos)` 纯函数，识别 `@`/`@file:q`/`@symbol:q`/`@docs:q`/`@url:q` 上下文（纯函数便于单元测试）
- ChatPanel.tsx 新增状态机：`refOpen`/`refMode`/`refIndex`/`refCandidates`/`refStartIndexRef`/`projectFilesRef`（文件列表缓存）/`refDebounceRef`（符号搜索 200ms 防抖）
- `handleInputChange`（line 484）：在斜杠补全逻辑后新增 @ 检测分支
- `handleKeyDown`（line 408）：在斜杠导航后新增 @ 导航（ArrowUp/Down/Tab/Enter/Escape）
- 新增弹窗 JSX（斜杠弹窗 line 771 之后）：`role="listbox"` + `role="option"` + `aria-selected`，复用斜杠弹窗样式
- 插入行为：替换 `@` 起始位置到光标的文本为 `@{insertText} `，光标移到末尾

**新增 2 个 Tauri 命令**（`gui/src-tauri/src/lib.rs`）：
- `list_project_files`：`spawn_blocking` 递归扫描项目根，跳过 target/node_modules/.git/dist 等，返回 `Vec<ProjectFile{path,name}>`（上限 1000，路径 `\`→`/` 统一）。结果前端缓存。
- `search_symbols`：先检查 `cncoder_codegraph::is_initialized(&root)`（facade.rs:55），未初始化返回空 Vec；已初始化则 `CodeGraph::open`+`search(query, &SearchOptions{limit:20})`，映射 `SearchResult.node` 为 `SymbolInfo{name,qualified_name,file_path,kind,start_line}`。

**依赖变更**：`gui/src-tauri/Cargo.toml` 新增 `cncoder-codegraph = { workspace = true }`（现为间接依赖，需直接依赖以调用公共 API）。

### 4.2 会话分支 UI（对标 Claude Code/Aider 会话分叉）

**现状**：`session.rs:428` 有 `Session::branch()`，`session_store.rs` 的 `SessionData`/`SessionMetadata` 已有 `parent_session_id` 字段。但 `SessionMetadataFront`（lib.rs:229）和前端 `SessionMetadata`（types/index.ts:145）未含该字段，SessionHistory 无"分支"按钮。

**实现**：
- 新增 `branch_session` Tauri 命令（lib.rs，`resume_session` 附近）：加载源 `SessionData` → 构造新 `SessionData`（新 UUID、`status=New`、`parent_session_id=Some(source_id)`、克隆 messages/config/model）→ `session_store.save_data()` 保存。先取消正在运行的 Agent handle。
- `SessionMetadataFront` 新增 `parent_session_id: Option<String>`，`list_sessions`/`search_sessions` 的 `.map()` 闭包补充该字段
- `types/index.ts` 的 `SessionMetadata` 新增 `parentSessionId?: string`
- `useSessions.ts` 新增 `branchSession(id)` → `invoke<string>("branch_session")` → 刷新列表 → 返回新 ID
- `SessionHistory.tsx`：展开预览操作区（line 492）新增"从此点分支"按钮（`FiGitBranch` 图标）；右键菜单（line 678）新增同名选项；会话条目若有 `parentSessionId` 显示小分支图标标识

### 4.3 版本号与测试

- 版本 0.1.19 → 0.1.20（gui/package.json、gui/src-tauri/Cargo.toml、tauri.conf.json + 根 Cargo.toml 及各 crate）
- 新增 `gui/src/utils/refAutocomplete.test.ts`：7+ 用例（@ 类型选择、@file: 查询、@symbol: 查询、部分前缀、普通文本不触发、邮箱 @ 不触发、@docs: 不触发补全）
- 更新 `gui/src/hooks/useSessions.test.ts`：`branchSession` 用例
- 新增 Rust 测试（lib.rs `session_field_tests` 模块）：`test_branch_session_data_preserves_messages` 验证分支保留消息、设置 parent_session_id、状态重置为 New

### 验证

- `cd gui && npx tsc --noEmit` 零错误
- `cargo clippy --workspace --all-targets -- -D warnings` 零警告
- `cd gui && npm test` 全通过
- `cargo test --workspace` 全通过
- 手动：输入 `@` 弹出类型选择 → `@file:s` 过滤文件 → Enter 插入 → 发送后后端日志显示引用展开；SessionHistory 点"从此点分支"→ 新会话含原消息 + 分支图标

---

## Round 5：Inline Diff 接受/拒绝 + 工具调用历史回放

### 5.1 Inline Diff 接受/拒绝（对标 Cursor Composer 提案模式）

**现状**：`gui/src/components/DiffViewer.tsx` 已存在，但编辑工具（edit_file/write_file/apply_patch）的 diff 仅作为工具结果显示，无"接受/拒绝"交互。Cursor 的核心 UX 是编辑提案可逐个接受/拒绝。

**方向**：
- 在 ChatPanel 的工具调用结果区，对 edit_file/write_file/apply_patch/hash_edit 等修改类工具，渲染带"接受"/"拒绝"按钮的 inline diff 卡片
- 接受：保留变更；拒绝：触发回滚（复用 `undo_edit` 工具或 `rollback_edit_transaction`）
- 需要工具结果中包含 before/after 内容（检查现有 edit 工具结果格式，可能需要扩展返回 diff 字段）
- 关键文件：`ChatPanel.tsx`（工具结果渲染区）、`DiffViewer.tsx`（复用 diff 展示）、可能需新增 `InlineDiffCard.tsx` 组件

### 5.2 工具调用历史回放

**现状**：会话事件流（events）已记录所有工具调用，但无时间线可视化回放。

**方向**：
- 新增 `ToolTimeline.tsx` 组件：按时间顺序展示会话内所有工具调用（名称、参数摘要、耗时、结果状态）
- 支持点击某次调用查看完整参数和结果
- 关键文件：新增 `ToolTimeline.tsx`、`ChatPanel.tsx`（添加切换按钮）、复用 `SessionData.events`

### 验证

- 同 Round 4 质量门
- 手动：edit_file 后出现接受/拒绝按钮；拒绝后文件回滚；工具时间线可滚动查看历史调用

---

## Round 6：i18n 国际化 + Extended Thinking 控制 + 错误恢复可视化

### 6.1 i18n 国际化框架

**现状**：`config.rs` 有 `language` 字段（默认 zh-CN），但 GUI 全部硬编码中文。

**方向**：
- 引入 `react-i18next`（轻量、生态成熟）
- 抽取所有中文字符串到 `gui/src/locales/zh-CN.json` 和 `en.json`
- Settings 面板新增语言切换，持久化到配置
- 关键文件：所有 `.tsx` 组件（字符串替换）、`Settings.tsx`（语言选择器）、新增 `i18n.ts` 初始化

### 6.2 Extended Thinking 显式控制

**现状**：`agent.rs` 支持 `ExtendedThinkingConfig`，但 GUI 无控制入口。

**方向**：
- Settings 面板新增"深度思考"开关和预算 token 滑块
- StatusBar 显示思考状态指示器
- 关键文件：`Settings.tsx`、`StatusBar.tsx`、新增 Tauri 命令更新 `AgentLoopConfig`

### 6.3 错误恢复可视化

**现状**：`circuit_breaker.rs` 已实现断路器，但 GUI 无状态展示。

**方向**：
- StatusBar 新增断路器状态指示（闭合/半开/断开）
- 工具失败时显示重试按钮（复用断路器恢复逻辑）
- 关键文件：`StatusBar.tsx`、新增 Tauri 命令查询断路器状态

### 验证

- 同上质量门
- 手动：切换中英文 UI 全部变化；开启深度思考后推理变慢但质量提升；断路器状态可视化

---

## 关键文件清单（Round 4）

| 文件 | 变更类型 | 说明 |
|------|---------|------|
| `gui/src-tauri/Cargo.toml` | 修改 | +cncoder-codegraph 依赖、版本号 |
| `gui/src-tauri/src/lib.rs` | 修改 | +3 命令（list_project_files/search_symbols/branch_session）、SessionMetadataFront +parent_session_id、命令注册 |
| `gui/src/types/index.ts` | 修改 | +SymbolInfo/RefCandidate、SessionMetadata +parentSessionId |
| `gui/src/hooks/useSessions.ts` | 修改 | +branchSession 函数 |
| `gui/src/utils/refAutocomplete.ts` | 新增 | detectAtReference 纯函数 |
| `gui/src/utils/refAutocomplete.test.ts` | 新增 | 7+ 单元测试 |
| `gui/src/components/ChatPanel.tsx` | 修改 | @ 补全状态机、检测、弹窗、键盘导航 |
| `gui/src/components/SessionHistory.tsx` | 修改 | 分支按钮、分支图标、右键菜单 |
| `gui/src/hooks/useSessions.test.ts` | 修改 | +branchSession 测试 |
| 根 `Cargo.toml` + 各 crate `Cargo.toml` | 修改 | 版本号 0.1.19→0.1.20 |
| `gui/package.json`、`tauri.conf.json` | 修改 | 版本号 |
| `CHANGELOG.md` | 修改 | +0.1.20 条目 |

## 复用的已有能力

- `crates/cncoder-core/src/context_reference.rs`：@ 引用解析与展开（Agent::run 自动调用）
- `crates/cncoder-core/src/session.rs:428` `Session::branch()` + `session_store.rs` save_data/load
- `crates/cncoder-codegraph/src/facade.rs:55/85/206`：is_initialized/open/search
- `gui/src/components/ChatPanel.tsx` 斜杠命令补全模式（line 491-516 检测、732-771 弹窗）：@ 补全直接复用此模式
- `gui/src/components/SessionHistory.tsx` 现有按钮样式与右键菜单

## 实施顺序（Round 4）

1. 后端：`src-tauri/Cargo.toml` → `src-tauri/src/lib.rs`（3 命令 + 元数据字段 + 注册）
2. 类型：`types/index.ts`
3. Hook：`useSessions.ts`
4. 工具函数：`utils/refAutocomplete.ts` + 测试
5. 组件：`ChatPanel.tsx`（@ 补全）→ `SessionHistory.tsx`（分支）
6. 测试：`refAutocomplete.test.ts`、`useSessions.test.ts`、Rust 测试
7. 版本号 + CHANGELOG
8. 质量门：tsc + clippy + cargo test + npm test
9. Tauri 构建 + 手动验证
