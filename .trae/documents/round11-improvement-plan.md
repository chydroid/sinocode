# Round 11 提升计划：IDE 级编辑器体验

## 概述

对照 Claude Code / Codex / MiMo Code / OpenCode / Qwen Code 等主流 code-agent 进行第三轮深度对比分析后，发现本项目的**后端能力已非常完善**（88+ 工具、OS 级沙箱、持久化记忆、子代理并行、CodeGraph 代码图谱、任务树、20+ 斜杠命令、apply_patch、检查点回滚等），但**编辑器体验仍是最大短板**——缺少 AI 代码编辑器的标志性功能。

### 已确认存在的功能（无需重复实现）

| 领域 | 已有功能 |
|------|---------|
| 工具系统 | 88+ 工具（archive/symlink/file_permissions/http_request/notebook_edit 等） |
| 安全 | OS 级沙箱（bubblewrap/sandbox-exec）、审计日志、路径遍历防护 |
| 记忆 | 持久化记忆面板（5 类分类）、CLAUDE.md/AGENTS.md 支持 |
| 子代理 | 并行执行（execute_parallel）、Fork 模式、共享黑板 |
| 代码图谱 | CodeGraph 14 个 MCP 工具、引用解析、调用链分析 |
| 斜杠命令 | 20+ 命令（/compose /goal /verify /diagnostics /compact 等） |
| 任务管理 | 任务树视图（借鉴 MiMo-Code） |
| 编辑器 | Monaco、面包屑、字号缩放、minimap、内联补全、diff 模式、检查点 diff |
| 搜索 | 文件搜索 + 内容搜索（Ctrl+P / Ctrl+Shift+F） |
| 会话 | 历史搜索/筛选/分支/导出(JSON+Markdown) |
| 状态栏 | Token 计数、上下文使用率、费用、迭代进度、Plan/Act 切换 |

### 确认缺失的核心功能（本轮目标）

| # | 缺失功能 | 对标产品 | 影响 |
|---|---------|---------|------|
| 1 | **内联 AI 编辑 (Ctrl+K)** | Claude Code / Cursor / Codex | 极高 — AI 编辑器的标志性功能 |
| 2 | **编辑器诊断 + 问题面板** | OpenCode (LSP) / VS Code | 高 — 无错误提示/波浪线 |
| 3 | **跳转定义 (F12) + 查找引用 (Shift+F12)** | 所有 IDE / OpenCode | 高 — CodeGraph 已有数据但未接入编辑器 |
| 4 | **项目级查找替换** | VS Code / Claude Code | 中 — SearchPanel 仅搜索无替换 |
| 5 | **工作区符号搜索 (Ctrl+T)** | VS Code / OpenCode | 中 — search_symbols 命令已有但无 UI 入口 |
| 6 | **保存时自动格式化** | VS Code / 所有 IDE | 中 — format 工具已有但未接入保存流程 |

---

## 变更 1：内联 AI 编辑 (Ctrl+K)

### 目标
在编辑器中选中文本后按 Ctrl+K，弹出浮动输入框，输入自然语言指令，AI 修改选中代码，以 inline diff 形式预览，Accept/Reject 后应用。

### 实现方案

**新增文件：** `gui/src/components/InlineEditInput.tsx`
- 浮动输入框组件，定位在编辑器选区上方
- Props: `position: {top, left}`, `onSubmit: (instruction: string) => void`, `onCancel: () => void`
- 包含：文本输入框、提交按钮、取消按钮、加载状态 spinner
- Esc 取消，Enter 提交

**新增 Tauri 命令：** `inline_edit` in `gui/src-tauri/src/lib.rs`
```rust
#[tauri::command]
async fn inline_edit(
    file_path: String,
    selected_text: String,
    instruction: String,
    language: String,
    state: State<'_, AppState>,
) -> Result<String, String>
```
- 构建一次性的 prompt：`"根据以下指令修改选中的代码。只返回修改后的完整代码，不要解释。\n\n指令：{instruction}\n\n代码：\n{selected_text}"`
- 调用 `state.model_router.chat()` 进行单次推理（不走完整 agent loop）
- 返回修改后的文本

**修改文件：** `gui/src/components/Editor.tsx`
- 添加 `inlineEditState` 状态：`{ active: boolean, instruction: string, loading: boolean, originalText: string, modifiedText: string, range: IRange }`
- 注册 Ctrl+K 快捷键（`editor.addCommand`）：
  - 检测是否有选中文本（`editor.getSelection()`），无则 toast 提示
  - 获取选区位置（`editor.getTopForLineNumber` + `editor.getLayoutInfo`）计算浮动框坐标
  - 显示 `InlineEditInput` 组件
- 提交指令后：
  - 调用 `invoke("inline_edit", { file_path, selected_text, instruction, language })`
  - 获取返回的修改后文本
  - 使用 Monaco `deltaDecorations` 创建 inline diff：
    - 原文本：红色背景 + 删除线
    - 新文本：绿色背景（插入在原文本下方）
  - 显示 Accept (Ctrl+Enter) / Reject (Esc) 浮动按钮
- Accept：用 `editor.executeEdits` 替换选区内容，清除 decorations，保存文件
- Reject：清除 decorations，恢复原状

### 验证
- 选中文本 → Ctrl+K → 输入 "添加错误处理" → 显示 diff → Accept → 代码已修改
- 无选中文本 → Ctrl+K → toast 提示 "请先选中要编辑的代码"
- Esc 关闭输入框/diff

---

## 变更 2：编辑器诊断 + 问题面板

### 目标
在编辑器中显示 lint 诊断（错误/警告波浪线），底部添加 "问题" 面板汇总所有诊断。

### 实现方案

**新增 Tauri 命令：** `lint_file` in `gui/src-tauri/src/lib.rs`
```rust
#[derive(Serialize)]
struct Diagnostic {
    severity: String,   // "error" | "warning" | "info" | "hint"
    message: String,
    line: u32,          // 1-based
    column: u32,        // 1-based
    end_line: u32,
    end_column: u32,
    code: Option<String>,
}

#[tauri::command]
async fn lint_file(path: String, state: State<'_, AppState>) -> Result<Vec<Diagnostic>, String>
```
- 根据 `working_dir` 和文件扩展名检测项目类型（复用 `detect_project_type_tool` 逻辑）
- 运行对应 linter：
  - Rust: `cargo clippy --message-format=json` 解析 warning/error
  - TypeScript/JavaScript: `npx tsc --noEmit` 或 `npx eslint --format=json`
  - Python: `python -m py_compile` 或 `ruff check --format=json`
  - Go: `go vet`
  - 其他：返回空数组
- 使用 `CREATE_NO_WINDOW` flag 隐藏控制台
- 解析输出为 `Vec<Diagnostic>`

**新增组件：** `gui/src/components/ProblemsPanel.tsx`
- 底部面板（类似终端，可折叠），显示所有文件的诊断列表
- 每条诊断：图标(error/warning) + 消息 + 文件:行:列
- 点击诊断 → 打开文件并跳转到对应行
- 顶部显示统计：`X errors, Y warnings`
- 支持按严重程度筛选

**修改文件：** `gui/src/components/Editor.tsx`
- 添加 `diagnostics` 状态：`Map<filePath, Diagnostic[]>`
- 文件保存后（`handleSave` 成功后）自动调用 `invoke("lint_file", { path })`
- 使用 `monaco.editor.setModelMarkers(model, "cncoder", markers)` 设置标记
  - severity 映射：error→MarkerSeverity.Error, warning→MarkerSeverity.Warning
- 鼠标悬停自动显示（Monaco 内置）

**修改文件：** `gui/src/components/Layout.tsx`
- 在底部面板区域（终端旁）添加 "问题" 标签页
- 新增 `bottomPanel` 状态：`"terminal" | "problems" | null`
- 状态栏添加 "问题" 按钮显示错误计数

### 验证
- 打开有错误的 Rust 文件 → 保存 → 编辑器显示红色波浪线
- 底部 "问题" 面板显示错误列表
- 点击问题条目 → 跳转到对应位置
- 无 linter 可用时静默返回空数组（不报错）

---

## 变更 3：跳转定义 (F12) + 查找引用 (Shift+F12)

### 目标
利用 CodeGraph 已有的符号数据库，在编辑器中实现 F12 跳转定义、Shift+F12 查找引用。

### 实现方案

**新增 Tauri 命令（2 个）：** in `gui/src-tauri/src/lib.rs`
```rust
#[tauri::command]
async fn codegraph_find_definition(
    symbol: String,
    file_path: String,
    line: u32,
    working_dir: String,
) -> Result<Option<SymbolLocation>, String>

#[tauri::command]
async fn codegraph_find_references(
    symbol: String,
    file_path: String,
    line: u32,
    working_dir: String,
) -> Result<Vec<SymbolLocation>, String>
```
- `SymbolLocation { name, file_path, line, column, kind }`
- find_definition: 调用 `CodeGraph::open(working_dir)` + `search(symbol)` → 返回 kind 为 definition 的结果
- find_references: 调用 `CodeGraph::open` + `find_usages(symbol)` → 返回所有引用位置
- CodeGraph 未初始化时返回友好错误：`"CodeGraph 未初始化，请先运行 codegraph_init"`

**修改文件：** `gui/src/components/Editor.tsx`
- F12 注册（`editor.addCommand(KeyCode.F12)`）：
  - 获取光标处单词（`editor.getModel().getWordAtPosition(position)`）
  - 调用 `invoke("codegraph_find_definition", { symbol, file_path, line })`
  - 成功 → dispatch `open-file` 事件打开目标文件 → `editor.revealLineInCenter(line)`
  - 失败 → toast 提示原因
- Shift+F12 注册（`editor.addCommand(KeyCode.F12 | KeyMod.Shift)`）：
  - 获取光标处单词
  - 调用 `invoke("codegraph_find_references", { symbol, file_path, line })`
  - 弹出 peek widget（使用 Monaco `ContentWidget` 或简单的浮动列表）
  - 列表显示：文件名:行号 + 代码预览
  - 点击条目 → 打开文件并跳转
- Alt+F12（Peek Definition）：可选，简化版 F12 在 peek 窗口中显示

**新增组件：** `gui/src/components/ReferencesWidget.tsx`
- 浮动列表组件，显示引用搜索结果
- 每条：文件名:行号 + 代码片段预览
- 键盘导航：↑↓ 选择，Enter 跳转，Esc 关闭

### 验证
- CodeGraph 已初始化 → 光标放在函数名上 → F12 → 跳转到定义
- Shift+F12 → 显示所有引用位置
- CodeGraph 未初始化 → F12 → toast "CodeGraph 未初始化"
- 光标处无符号 → F12 → toast "未找到符号"

---

## 变更 4：项目级查找替换

### 目标
增强 SearchPanel，支持项目级查找替换，带预览和确认。

### 实现方案

**新增 Tauri 命令：** `replace_in_files` in `gui/src-tauri/src/lib.rs`
```rust
#[derive(Serialize)]
struct ReplaceResult {
    file_path: String,
    line: u32,
    old_text: String,
    new_text: String,
}

#[tauri::command]
async fn replace_in_files(
    path: String,           // 项目根目录
    pattern: String,        // 搜索模式
    replacement: String,    // 替换文本
    use_regex: bool,        // 是否使用正则
    file_pattern: Option<String>,  // 文件过滤（如 "*.rs"）
) -> Result<Vec<ReplaceResult>, String>
```
- 先调用 `grep_content` 逻辑找到所有匹配
- 如果 `use_regex`，用 `Regex::new(pattern)` 替换；否则用字符串替换
- 返回预览结果（不实际写入文件）
- 单独的 `apply_replacements` 命令执行实际替换：
```rust
#[tauri::command]
async fn apply_replacements(replacements: Vec<ReplaceResult>) -> Result<u32, String>
```
  - 按文件分组，读取→替换→写入
  - 返回修改的文件数

**修改文件：** `gui/src/components/SearchPanel.tsx`
- 添加 `mode` 扩展：`"files" | "content" | "replace"`
- 替换模式 UI：
  - 搜索框 + 替换框（并排）
  - 选项：区分大小写、正则表达式、文件过滤
  - "预览" 按钮 → 调用 `replace_in_files` → 显示预览列表（原文本 vs 新文本）
  - "全部替换" 按钮 → 调用 `apply_replacements` → toast 结果
- 预览列表每条：文件名:行号 + 红色删除原文 + 绿色新文本
- 快捷键：Ctrl+H 切换到替换模式（VS Code 惯例）

**修改文件：** `gui/src/components/Layout.tsx`
- 注册 Ctrl+H 快捷键打开 SearchPanel 替换模式

### 验证
- Ctrl+Shift+F 搜索 → 切换到替换模式 → 输入替换文本 → 预览 → 确认替换
- 正则模式：搜索 `foo\(\)` 替换为 `bar()` → 正确替换
- 文件过滤：`*.rs` → 仅替换 Rust 文件
- 无匹配 → 显示 "无匹配结果"

---

## 变更 5：工作区符号搜索 (Ctrl+T)

### 目标
快速搜索工作区所有符号（函数/类/结构体等），点击跳转。

### 实现方案

**复用已有 Tauri 命令：** `search_symbols`（已存在于 lib.rs:1546）
- 已返回 `SymbolInfo { name, qualifiedName, filePath, kind, startLine }`

**新增组件：** `gui/src/components/SymbolSearch.tsx`
- 模态对话框（类似 SearchPanel 的样式）
- 输入框 + 结果列表
- 防抖搜索：输入 → 300ms 后调用 `invoke("search_symbols", { query, workingDir })`
- 结果显示：图标(按 kind) + 符号名 + 限定名 + 文件路径:行号
- 键盘导航：↑↓ 选择，Enter 跳转，Esc 关闭
- kind 图标映射：function→ƒ, class→C, struct→S, trait/interface→T, enum→E, module→M

**修改文件：** `gui/src/components/Layout.tsx`
- 添加 `showSymbolSearch` 状态
- 注册 Ctrl+T 快捷键 → 打开 SymbolSearch
- 如果 CodeGraph 未初始化 → toast "请先初始化 CodeGraph"

### 验证
- Ctrl+T → 输入 "execute" → 显示所有匹配符号
- ↑↓ 导航 → Enter → 打开文件并跳转到符号位置
- CodeGraph 未初始化 → 显示提示
- 空查询 → 显示最近使用的符号或提示输入

---

## 变更 6：保存时自动格式化

### 目标
Ctrl+S 保存文件时自动运行 formatter，可在设置中开关。

### 实现方案

**新增 Tauri 命令：** `format_file` in `gui/src-tauri/src/lib.rs`
```rust
#[tauri::command]
async fn format_file(path: String, state: State<'_, AppState>) -> Result<Option<String>, String>
```
- 检测文件类型，运行对应 formatter：
  - Rust: `rustfmt --emit stdout {path}`
  - TypeScript/JavaScript: `npx prettier --write {path}`
  - Python: `python -m black {path}` 或 `ruff format {path}`
  - Go: `gofmt -w {path}`
  - 其他：返回 `None`（无 formatter）
- 使用 `CREATE_NO_WINDOW` flag
- 返回格式化后的内容（`Option<String>`），前端用返回内容更新编辑器

**修改文件：** `gui/src/components/Editor.tsx`
- `handleSave` 函数增强：
  1. 保存原内容到磁盘
  2. 检查 `autoFormat` 设置（从 localStorage 读取，默认 false）
  3. 如果启用 → 调用 `invoke("format_file", { path })`
  4. 如果返回格式化后内容 → 更新编辑器内容 + 再次保存
  5. toast: "已保存并格式化"

**修改文件：** `gui/src/components/Settings.tsx`
- 在 "编辑器" 设置分类下添加：
  - "保存时自动格式化" 开关
  - 持久化到 localStorage `cncoder:autoFormat`

### 验证
- 启用设置 → 编辑 Rust 文件 → 故意打乱缩进 → Ctrl+S → 文件自动格式化
- 禁用设置 → Ctrl+S → 仅保存不格式化
- 无 formatter 的文件类型 → 仅保存，不报错

---

## 版本号升级

从 `0.1.25` → `0.1.26`，需同步修改的文件：
- `Cargo.toml`（根，注释行版本号）
- 9 个 crate 的 `Cargo.toml`（cncoder-tools, cncoder-models, cncoder-sandbox, cncoder-core, cncoder-codegraph, cncoder-server, cncoder-plugins, cncoder-cli, gui/src-tauri）
- `gui/src-tauri/tauri.conf.json`
- `gui/package.json`

---

## 质量验证清单

- [ ] `cargo check --workspace` 通过
- [ ] `cargo clippy --package cncoder-tools -- -D warnings` 0 warnings
- [ ] `cargo clippy --package cncoder-gui -- -D warnings` 0 warnings
- [ ] `cargo test --package cncoder-tools --lib` 通过
- [ ] `npx tsc --noEmit` 0 errors
- [ ] `npx vitest run` 全部通过
- [ ] `npm run tauri build` 生成 MSI + NSIS
- [ ] 版本号 12 个文件统一为 0.1.26

## Git 提交

提交信息：`feat(editor): add inline AI edit (Ctrl+K), diagnostics, go-to-definition, find&replace, symbol search, auto-format (v0.1.26)`

---

## 假设与决策

1. **Inline AI Edit 使用单次模型调用**，不走完整 agent loop，避免副作用（不创建检查点、不触发工具调用）
2. **诊断功能采用轻量级 linter 方案**，不集成完整 LSP 服务器（太重），而是运行 cargo clippy/tsc/eslint 等并解析输出
3. **跳转定义/查找引用依赖 CodeGraph**，未初始化时优雅降级并提示用户
4. **查找替换采用两步操作**（预览→确认），避免误操作
5. **保存时格式化默认关闭**，避免改变用户预期行为
6. **所有新增 Tauri 命令使用 `CREATE_NO_WINDOW`** 隐藏控制台窗口（Windows）
7. **问题面板与终端共用底部区域**，通过标签页切换
