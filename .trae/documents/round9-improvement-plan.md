# Round 9 提升计划 (v0.1.23 → v0.1.24)

## 概述

对照 Claude Code / Codex / MiMo Code / OpenCode / QCode 等主流 code-agent，
经过 Phase 1 代码库探索，识别出以下真实差距并制定本轮提升计划。

---

## 差距分析（基于实际代码探索）

### 已验证为「非差距」（无需修改）

| 项目 | 探索结论 |
|------|----------|
| `execute_task` 子代理 | **实际可用**。`agent.rs:3957` 拦截 `task` 工具调用，委托给 `execute_task_tool`（agent.rs:4606），支持 explore/plan/general 三种子代理类型 + Fork 模式（subagent.rs:695 `run_agent_loop_fork`）。executor.rs:4325 的占位实现仅作为 `subagent_manager=None` 时的回退，正常运行路径不会命中。 |

### 确认的真实差距

| # | 差距 | 对标产品 | 探索证据 |
|---|------|----------|----------|
| 1 | 无通用 HTTP 请求工具（仅有 GET-only `web_fetch`） | Claude Code `http_request` | executor.rs 无 `http_request` 分支；`web_fetch` 仅支持 GET 且无自定义 headers/body |
| 2 | 无 Jupyter Notebook 编辑工具 | Claude Code `NotebookEdit` | grep `notebook` 在 cncoder-tools 中无匹配 |
| 3 | 无命令面板（Ctrl+Shift+P） | VS Code / Cursor / OpenCode | Layout.tsx:190-206 仅有 Ctrl+P 和 Ctrl+Shift+F；grep `CommandPalette` 无匹配 |
| 4 | DiffViewer 仅支持检查点回滚，不支持 Git Diff / 文件对比 | Claude Code / Codex 侧边栏 diff | DiffViewer.tsx:1-50 全部基于 `CheckpointMetaDto`，无 git diff 模式 |
| 5 | 全局快捷键过少（仅 2 个） | VS Code / Cursor 丰富快捷键 | Layout.tsx:190-206 仅 Ctrl+P / Ctrl+Shift+F |

### 本轮明确不实现（复杂度过高 / 依赖过重，留待后续轮次）

| 项目 | 原因 |
|------|------|
| 浏览器自动化（Playwright） | 需引入 Playwright 外部依赖（~200MB 浏览器二进制），跨平台打包复杂，风险高 |
| 语义代码搜索（Embeddings） | 需集成 Embedding 模型 + 向量数据库，架构改动大，应单独成轮 |

---

## 实施计划

### 改动 1：新增 `http_request` 工具

**文件**: `crates/cncoder-tools/src/executor.rs` + `crates/cncoder-tools/src/registry.rs`

**为什么**: 主流 code-agent 都支持在开发过程中测试 REST API。当前 `web_fetch` 仅 GET 且无 headers/body，无法满足 POST/PUT/DELETE API 测试需求。

**怎么做**:
1. 在 `registry.rs::register_builtin_tools` 末尾注册 `http_request` 工具：
   - 分类 `ToolCategory::Network`，风险等级 `RiskLevel::Medium`
   - 参数：`url`(必填), `method`(GET/POST/PUT/DELETE/PATCH/HEAD, 默认 GET), `headers`(object), `body`(string), `timeout_secs`(默认 30), `follow_redirects`(默认 true)
   - `.with_parallelizable(true)` + `.with_timeout(60)`
2. 在 `executor.rs` 添加 `async fn execute_http_request(args, context)`：
   - 复用 `get_web_fetch_client()` 单例客户端（连接池复用）
   - 复用 `is_internal_address(host, true)` SSRF 保护（DNS 解析校验）
   - 复用 `get_web_fetch_client` 的 reqwest 客户端构建模式
   - method 映射到 `reqwest::Method`，body 作为 bytes，headers 逐项插入
   - 响应：截断到 50000 字符（避免 token 爆炸），返回 status + headers + body
   - 错误：网络错误、SSRF 拦截、超时分别返回友好错误信息
3. 在 `executor.rs::match_tool_and_execute` 添加 `"http_request" => execute_http_request(args, context).await` 分支
4. 添加 3 个单元测试：SSRF 拦截（localhost 拒绝）、参数解析、method 映射

### 改动 2：新增 `notebook_edit` 工具

**文件**: `crates/cncoder-tools/src/executor.rs` + `crates/cncoder-tools/src/registry.rs`

**为什么**: Claude Code 有 `NotebookEdit` 工具支持 Jupyter notebook 编辑。数据科学/ML 场景下 .ipynb 是主流格式。

**怎么做**:
1. 在 `registry.rs::register_builtin_tools` 注册 `notebook_edit` 工具：
   - 分类 `ToolCategory::FileSystem`，风险等级 `RiskLevel::Medium`
   - 参数：`notebook_path`(必填), `cell_index`(integer, 必填), `cell_type`(code/markdown/raw), `source`(string, 新内容), `edit_mode`(replace/insert_after/insert_before, 默认 replace)
   - `.with_parallelizable(false)` + `.with_timeout(10)`
2. 在 `executor.rs` 添加 `async fn execute_notebook_edit(args, context)`：
   - 读取 .ipynb 文件（JSON 格式），解析 `cells` 数组
   - 按 `edit_mode` 执行：
     - `replace`：替换 `cells[cell_index]` 的 `source`（按行分割为字符串数组）+ 更新 `cell_type`
     - `insert_after`：在 `cell_index` 后插入新 cell
     - `insert_before`：在 `cell_index` 前插入新 cell
   - 写回文件（pretty-print JSON，2 空格缩进，保持 `nbformat` 字段）
   - 返回成功消息 + 受影响 cell 数量
3. 在 `executor.rs::match_tool_and_execute` 添加 `"notebook_edit" => execute_notebook_edit(args, context).await` 分支
4. 添加 2 个单元测试：replace 模式、insert_after 模式（用临时 .ipynb 文件）

### 改动 3：GUI 命令面板（Ctrl+Shift+P）

**文件**: 新建 `gui/src/components/CommandPalette.tsx` + 修改 `gui/src/components/Layout.tsx` + `gui/src/i18n/locales/zh-CN.ts` + `gui/src/i18n/locales/en.ts`

**为什么**: VS Code / Cursor / OpenCode 都有命令面板，用户可快速执行任意命令。当前仅 Ctrl+P 文件搜索。

**怎么做**:
1. 新建 `CommandPalette.tsx`：
   - 模态弹窗（顶部居中，宽度 600px），模糊搜索输入框 + 命令列表
   - 命令项结构：`{ id: string, label: string, shortcut?: string, action: () => void, group: string }`
   - 键盘导航：↑↓ 选择，Enter 执行，Esc 关闭
   - 模糊匹配：简单的子串匹配（大小写不敏感），按 group 分组显示
   - 命令清单（约 20 项）：
     - **文件**: 新建文件、打开文件(Ctrl+P)、搜索内容(Ctrl+Shift+F)
     - **视图**: 切换文件树(Ctrl+B)、切换终端(Ctrl+`)、切换 Chat、切换 Git 面板、切换仪表盘、切换 Diff 查看器
     - **会话**: 新建会话、会话历史、分支会话
     - **工具**: 插件管理、记忆面板、任务树、设置
     - **Git**: Git 面板、Git Diff 模式
     - **主题**: 切换主题（如已实现）
   - 选中项高亮 + 滚动到可视区域
2. 修改 `Layout.tsx`：
   - 新增 `commandPaletteOpen` 状态
   - 在全局快捷键监听中添加 `Ctrl+Shift+P` → 打开命令面板（注意不与 Ctrl+P 冲突，需先检查 shiftKey）
   - 命令项的 action 通过回调触发现有状态切换（复用 Layout 已有的 setter）
   - 渲染 `<CommandPalette open={commandPaletteOpen} onClose={...} commands={[...]} />`
3. i18n：添加约 25 个翻译键（`cmd.palette.title`, `cmd.palette.placeholder`, 各命令标签等）

### 改动 4：增强 DiffViewer 支持 Git Diff 模式

**文件**: `gui/src/components/DiffViewer.tsx` + `gui/src-tauri/src/lib.rs`

**为什么**: 当前 DiffViewer 仅支持检查点回滚。主流 code-agent 都支持查看 Git 工作区 diff。已有 `git_diff` Tauri 命令（lib.rs:1926）可复用。

**怎么做**:
1. 在 `DiffViewer.tsx` 顶部添加模式切换 Tab：`检查点` | `Git Diff` | `文件对比`
2. **Git Diff 模式**：
   - 调用现有 `git_diff` Tauri 命令获取 patch（需扩展：支持无参数=全部文件，当前仅单文件）
   - 修改 `lib.rs::git_diff`：`file: Option<String>`，None 时执行 `git diff --no-color`（全部变更）
   - 新增 `git_diff_files` Tauri 命令：返回变更文件列表 `Vec<FileChangeInfo>`（解析 `git diff --name-status`）
   - DiffViewer 左侧显示变更文件列表，右侧显示 patch（复用 `DiffPatchView` 组件）
3. **文件对比模式**：
   - 新增 `compare_files` Tauri 命令：参数 `file_a: String, file_b: String`，返回 unified diff patch
   - 后端用 `similar` crate（已是 workspace 依赖）生成 diff
   - DiffViewer 提供 2 个文件路径输入框 + 对比按钮
4. 复用现有 `DiffPatchView` 组件渲染所有模式的 patch
5. i18n：添加约 10 个翻译键（`diff.mode.checkpoints`, `diff.mode.git`, `diff.mode.compare`, 等）

### 改动 5：扩展全局快捷键

**文件**: `gui/src/components/Layout.tsx` + `gui/src/i18n/locales/zh-CN.ts` + `gui/src/i18n/locales/en.ts`

**为什么**: 当前仅 2 个快捷键，远少于 VS Code / Cursor。

**怎么做**:
在 `Layout.tsx` 的全局快捷键监听中添加：
- `Ctrl+B` → 切换文件树折叠
- `Ctrl+\`` → 切换终端（反引号键）
- `Ctrl+Shift+G` → 切换 Git 面板
- `Ctrl+Shift+D` → 切换仪表盘
- `Ctrl+Shift+E` → 切换会话历史
- `Ctrl+Shift+P` → 打开命令面板（改动 3 已含）
- `Ctrl+,` → 打开设置

注意：快捷键需避免与 Monaco 编辑器内置快捷键冲突。仅当焦点不在编辑器内时触发（检查 `e.target` 是否为 input/textarea 或 `[contenteditable]`，若是则跳过）。但 Ctrl+Shift+P 和 Ctrl+, 在 VS Code 中即使编辑器内也生效，所以这 2 个始终触发。

### 改动 6：版本号统一升级

**文件**: 根 `Cargo.toml` + 9 个 crate `Cargo.toml` + `gui/src-tauri/tauri.conf.json` + `gui/package.json`

**怎么做**: `0.1.23` → `0.1.24`

---

## 假设与决策

1. **HTTP 工具 SSRF 保护**：复用 `web_fetch` 的 `is_internal_address` + DNS 解析校验，保持一致安全策略
2. **Notebook 工具不依赖外部 crate**：直接用 `serde_json` 操作 .ipynb JSON 结构，避免引入 `nbformat` 专用 crate
3. **命令面板不引入 fuzzy-matching 库**：用简单子串匹配（项目规模下足够），避免新增依赖
4. **Git Diff 模式复用 `DiffPatchView`**：保持渲染一致性，减少代码重复
5. **文件对比用 `similar` crate**：已是 workspace 依赖（Cargo.toml:94），无需新增
6. **快捷键冲突处理**：检查 `e.target` 是否在输入框内，避免与 Monaco 编辑器冲突（Ctrl+Shift+P / Ctrl+, 例外）

---

## 验证步骤

1. `cargo check` — 编译通过
2. `cargo clippy --workspace --all-targets -- -D warnings` — 无 warning
3. `cargo test --workspace` — 全部测试通过（含新增 5 个测试）
4. `cd gui && npx tsc --noEmit` — TypeScript 0 错误
5. `cd gui && npx vitest run` — 全部通过
6. `cd gui && npm run tauri build` — 生成 MSI + NSIS 安装包
7. 手动验证：
   - 命令面板 Ctrl+Shift+P 弹出、搜索、执行
   - DiffViewer 三种模式切换
   - 快捷键不与编辑器冲突
8. Git commit + 版本号 0.1.24
