# Changelog

本文件记录 CnCoder 的版本变更历史。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

## [0.1.20] - 2026-07-07

### Added — GUI 最后一公里集成（Round 4：@ 引用补全 + 会话分支 UI）

对照 Claude Code、Cursor、Aider、Cline 等主流 code agent，将已实现的后端能力暴露到 GUI，补齐用户体验最后一公里。

#### @ 引用补全（ChatPanel textarea）

- **`@file:` / `@symbol:` / `@docs:` / `@url:` 四种引用类型的 GUI 补全弹窗**
  - 输入 `@` 触发类型选择；输入 `@file:` 触发文件候选；输入 `@symbol:` 触发符号候选
  - 键盘导航（ArrowUp/Down/Tab/Enter/Escape），与斜杠命令互斥
  - 文件候选项调用新 Tauri 命令 `list_project_files`（首次加载后缓存到 `projectFilesRef`），按路径过滤前 50 项
  - 符号候选项调用新 Tauri 命令 `search_symbols`（依赖 CodeGraph，未初始化时静默降级返回空数组）
  - ARIA 无障碍属性：`role="listbox"` / `role="option"` / `aria-selected`
- **`refAutocomplete.ts` 工具模块**：`detectAtReference()` 检测光标处引用上下文（含邮箱 @ 排除、行中 @ 前必须空白等边界规则），`getTypeCandidates()` 返回类型前缀过滤候选
- 后端 `expand_references_in_text` 自动展开 `@file:`/`@symbol:` 等（`agent.rs:2775`），前端仅需插入文本

#### 会话分支 UI（SessionHistory）

- **从现有会话创建分支**：按钮行新增"分支"按钮 + 右键菜单"从此点分支"
  - 调用 `branchSession(id)` → Tauri 命令 `branch_session` → 复用源会话消息历史，重置状态为 New，设置 `parent_session_id`
  - 运行中的会话无法分支（`branchError` 提示，3 秒自动清除）
  - 分支创建后自动加载新分支详情
- **分支会话视觉标识**：列表项标题旁显示 `FiGitBranch` 图标 + `title="分支自 {parentSessionId前8位}"`
- **`branch_session_data` 纯函数**：从 `branch_session` 命令提取可测试的数据变换函数，便于单元测试

#### Tauri 命令

- `list_project_files`：递归扫描项目根目录（跳过 target/node_modules/.git/dist 等），返回 `{path, name}[]`，上限 1000 项
- `search_symbols`：调用 `cncoder_codegraph::CodeGraph::open` + `search`，返回 `SymbolInfo[]`（name/qualifiedName/filePath/kind/startLine）
- `branch_session`：加载源会话 → `branch_session_data` 生成新数据 → `save_data` 持久化

### Tests

- 新增 16 个测试用例：
  - `refAutocomplete.test.ts`：15 个 vitest 用例（detectAtReference 11 个 + getTypeCandidates 4 个）
  - `useSessions.test.ts`：新增 `branchSession` 成功 + 失败 2 个用例
  - `lib.rs session_field_tests`：新增 `test_branch_session_data_preserves_messages` Rust 测试
- TypeScript `tsc --noEmit` 零错误
- `cargo clippy --workspace --all-targets -- -D warnings` 零警告

### Changed

- 版本号统一升级 0.1.19 → 0.1.20（12 个文件：11 个 Cargo.toml + package.json + tauri.conf.json）
- `refAutocomplete.ts` `getTypeCandidates` 返回类型修正：`insertText` → `prefix`（与实际返回对象一致）
- ChatPanel textarea placeholder 增加"@ 触发引用补全"提示
- `SessionMetadata` 前端类型新增 `parentSessionId?: string` 字段

## [0.1.19] - 2026-07-07

### Added — 对照主流 Code Agent 多轮提升（Round 1-3，共 10 个新工具）

对照 Claude Code、Cursor、Aider、Cline 等主流 code agent，分 3 轮补全工具面与工作流自动化缺口。

#### Round 1: 工具面扩展（7 个新工具）

- **4 个 CodeGraph 高级分析工具**（`codegraph_tools.rs`）：
  - `codegraph_references`：查找符号所有引用位置（find-all-references），复用 `CodeGraph::find_usages()`
  - `codegraph_hierarchy`：类型层次结构（继承/实现链），复用 `CodeGraph::get_type_hierarchy()`
  - `codegraph_dead_code`：死代码检测（未被调用的函数/方法/类），复用 `CodeGraph::find_dead_code()`
  - `codegraph_circular`：循环依赖检测，复用 `CodeGraph::find_circular_dependencies()`
- **3 个独立质量检查工具**（`registry.rs` + `executor.rs`）：
  - `lint`：自动检测项目类型并运行对应 linter（clippy/eslint/ruff/go vet）
  - `format`：自动检测项目类型并运行 formatter（rustfmt/prettier/black/gofmt）
  - `check_dependencies`：检查过期依赖和漏洞（cargo outdated/audit、npm outdated/audit、pip list）
  - 因循环依赖约束，在 `executor.rs` 内实现轻量版 `detect_project_type_tool()` 和 `run_tool_command()`

#### Round 2: 工作流自动化（2 项）

- **自动提交（`auto_commit_after_task`）**：`AgentLoopConfig` 新增配置字段（默认 false），任务完成后自动 `git add` → `git diff --cached --quiet` → `git commit`，借鉴 Aider 的自动提交机制；Windows `CREATE_NO_WINDOW` 支持
- **增量测试运行器（`test_affected` 工具）**：基于 CodeGraph 分析编辑文件的影响范围，沿调用链反向追溯找到调用该文件中函数的测试函数，按项目类型运行受影响的测试（cargo test/pytest/vitest/go test），避免全量测试；`is_test_function()` 启发式判定支持 Rust/Go/JS/TS 测试命名风格

#### Round 3: 高级重构工具（2 个新工具）

- **跨文件重命名（`rename_symbol`）**：基于 CodeGraph `find_usages()` 查找符号定义与所有引用位置，按文件分组后用正则全词匹配（`\b`）批量替换为新名称；`is_valid_identifier()` 标识符验证；返回修改文件列表和替换数量
- **提取函数（`extract_function`）**：将选中代码行范围提取为独立函数，自动分析变量作用域——`analyze_variable_scope()` 使用正则提取标识符，输入=范围前定义+范围内使用（→参数），输出=范围内定义+范围后使用（→返回值）；`generate_function()` 生成 Rust 风格函数定义（含 TODO 返回类型占位）；`is_keyword()` 多语言关键字过滤（Rust/Python/JS/Go）

### Tests

- 新增 25 个单元测试（Round 1: 3 个、Round 2: 6 个、Round 3: 16 个）
- 全工作区 1370 测试通过（1369 passed + 1 ignored）
- `cargo clippy --workspace --all-targets -- -D warnings` 零警告

### Changed

- `detect_project_type_tool` 和 `run_tool_command` 改为 `pub(crate)` 以供 `codegraph_tools` 模块复用
- 版本号 0.1.18 → 0.1.19（13 个文件）

## [0.1.18] - 2026-07-06

### Added — Bundle 优化 + 测试覆盖 + E2E 基建 + 文档

- **Bundle 体积优化 85.6%**：`gui/vite.config.ts` 新增 `build.rollupOptions.output.manualChunks` 函数式分块（monaco/syntax/markdown/icons/virtuoso/react-vendor），主包从 1,165.90 KB 降至 167.33 KB，`chunkSizeWarningLimit: 700`
- **前端测试覆盖 58 → 94 用例**：新增 6 个测试文件
  - `gui/src/components/ConfirmDialog.test.tsx`（7 用例：open 状态/确认取消/背景点击/danger 变体/自定义标签）
  - `gui/src/components/ErrorBoundary.test.tsx`（3 用例：正常透传/错误 fallback/重新加载）
  - `gui/src/components/StatusBar.test.tsx`（6 用例：模型名/token/连接状态/plan 模式）
  - `gui/src/components/Dashboard.test.tsx`（8 用例：formatTokens/formatCost 纯函数 + loading/data/error 状态）
  - `gui/src/hooks/useTheme.test.tsx`（6 用例：系统主题/toggle 循环/localStorage 持久化/Provider 缺失报错）
  - `gui/src/hooks/useSessions.test.ts`（6 用例：加载/删除/搜索防抖/空查询）
- **E2E 测试基建**：Playwright + Vite dev server + Tauri API mock 方案
  - 新增 `@playwright/test` 依赖与 `test:e2e`/`test:e2e:ui` 脚本
  - `gui/playwright.config.ts`：Chromium only，webServer 自动启动 Vite dev server
  - `gui/e2e/mock-tauri.ts`：通过 `page.addInitScript` 注入 `window.__TAURI_INTERNALS__.invoke` mock
  - `gui/e2e/smoke.spec.ts`（4 用例：应用启动/工具栏/Dashboard/Settings 面板切换）
- **文档与开发者体验**：
  - 5 个 crate `lib.rs` 的 `//` 注释转为 `//!` 模块级 rustdoc（cncoder-core/models/tools/sandbox/plugins）
  - 新建 `ARCHITECTURE.md`：crates 依赖关系图、各 crate 职责表、GUI 前端组件树、状态流、5 项关键设计决策（Fork 进程隔离/上下文压缩管线/插件兼容层/Job Object 回收/Tauri build 重试）
- 版本号 0.1.17 → 0.1.18（11 个文件）

### Fixed

- `Dashboard.test.tsx` 的 `getByText("1.5K")` 因 4 个匹配报错，改为 `getAllByText` + `length > 0` 断言
- `gui/src/test/setup.ts` 的 `mockInvoke` 用顶层 `import` 替换 `require()`，修复 vitest ESM 兼容

## [0.1.17] - 2026-07-02

### Added — Fork 进程隔离 + 前端测试覆盖 + SessionHistory 字段补齐

- **Subagent Fork 模式真实进程隔离**：新增 `cncoder subagent-worker <config.json> <task>` 隐藏 CLI 子命令；父进程 `run_agent_loop_fork` 序列化 `SubagentConfig` 到临时文件后 `spawn_with_process_tree` 派生子进程，通过 Job Object（Windows）/ kill_on_drop（Unix）保证超时或取消时整个进程树被回收；IPC 协议为 config 文件 + 命令行 task / stdout 末行 JSON `SubagentResult`；新增 5 个集成测试覆盖 serde round-trip、worker 不存在、Inline 回归、取消传播
- **前端测试基建强化**：`gui/src/test/setup.ts` 从 1 行扩展为完整 mock 基建——`vi.mock("@tauri-apps/api/core")` 默认 invoke 返回 undefined、`vi.mock("@tauri-apps/api/event")` listen 返回 unlisten 函数；导出 `mockInvoke` 辅助函数支持测试内重置实现
- **4 个新前端测试文件**：`chatTransformers.test.ts`（23 用例）、`settingsParsers.test.ts`（8 用例）、`SessionHistory.test.tsx`（13 用例）、扩展 `Toast.test.tsx`（5 新增共 8 用例）；前端测试总数 8 → 58
- **SessionHistory 字段补齐**：`get_session` 返回的 messages 新增 `timestamp`（来自 `SessionData.updated_at.to_rfc3339()`）、`model`（来自 `SessionData.model`）、`tokensUsed`（null，无 per-message 统计）三字段；6 个 Rust 单元测试验证字段存在性、类型正确性、多消息共享时间戳

### Changed

- 抽取 ChatPanel.tsx 的 `ChatDisplayItem` 类型 + `getItemId`/`displayItemsFromMessages`/`rebuildDisplayItemsFromEvents`/`appendEvents` 4 个纯函数到 `gui/src/utils/chatTransformers.ts`
- 抽取 Settings.tsx 的 `parseOutputStyle` 到 `gui/src/utils/settingsParsers.ts`
- 抽取 `get_session` 内联 messages 映射为独立函数 `map_session_messages(data: &SessionData) -> Vec<serde_json::Value>`，位于 `gui/src-tauri/src/lib.rs`
- `SessionHistory.tsx` 的 `formatDate`/`extractUsedModel`/`SessionPreview` 加 `export` 便于测试
- 版本号 0.1.16 → 0.1.17（11 个文件）

### Fixed

- **Fork 模式静默降级**：`SubagentExecutionMode::Fork` 此前仅打日志后调 `run_agent_loop_inline`，无真实进程隔离（自首次实现起即为已知缺陷）；本次完成真实子进程派生与进程树回收

## [0.1.16] - 2026-07-01

### Added — 阶段五 Dashboard 真实数据 + UX 无障碍 + 统一斜杠命令

- **Dashboard 真实数据**：`get_dashboard_stats` 改为从 `SessionData.events` 的 `InferenceComplete` 事件累计真实 Token 用量，覆盖 today/week/month 三段时间窗口，按模型聚合；新增 `estimate_dashboard_cost()` 固定近似单价估算（输入 0.015 CNY/1K、输出 0.06 CNY/1K）
- **SlashCommand 扩展**：新增 `Clear`/`Save`/`Export` 三个枚举变体（category = `utility`），别名 `clear|cls|reset`、`save|persist`、`export|dump`；GUI 补全下拉显示"实用"灰色色标
- **CLI /help 动态生成**：命令列表改为遍历 `list_commands()` 动态渲染，避免与核心枚举不同步
- **CLI 复用核心解析**：`handle_slash_command` 顶部调用 `SlashCommand::parse(cmd)` 统一入口，提取 `handle_save_session`/`handle_export_session` 函数

### Fixed — UX 错误反馈与无障碍

- **DiffViewer / MemoryPanel**：原生 `window.confirm()` 替换为 `ConfirmDialog` 组件，采用 discriminated union `confirmAction` 类型安全模式
- **SearchPanel**：静默 catch 改为 `toast("error", ...)` 并展示"搜索失败，请重试"空状态
- **GitPanel**：移除 `git_branch_list` 的 `.catch(() => [])` 静默吞错
- **TaskTreeView / MemoryPanel**：加载失败增加 `toast("warning", ...)` 提示
- **ChatPanel 思考态**：纯文本"思考中..."替换为带 `role="status"` `aria-live="polite"` 的 spinner + 文本组合
- **无障碍**：为 Editor、ChatPanel、GitPanel、MemoryPanel、SearchPanel、TaskTreeView 等组件 20+ 处可点击按钮补充 `aria-label`/`aria-pressed`

### Changed

- 版本号统一从 `0.1.15-alpha` 升级到 `0.1.16`（11 个文件，去掉 `-alpha` 后缀以支持 MSI 打包）
- `slash_commands.rs` 测试断言 `builtin_commands()` 数量从 16 → 19

## [0.1.15-alpha] - 2026-07-01

### Added — 阶段三功能补齐

- **斜杠命令分类**：`list_commands_with_category()` 返回分类信息（prompt/workflow/mode），GUI 补全下拉显示分类色标
- **4 个新内置工具**：
  - `note` — 快速记录笔记到项目 `.cncoder/notes.md`
  - `output_style` — 读取/设置 Agent 输出风格（default/explanatory/learning/concise）
  - `release_notes` — 查看 CHANGELOG.md 中的发布说明
  - `version` — 返回当前 CnCoder 版本号
- **CLI 会话搜索**：`SessionStore::search()` 方法 + `/sessions search <关键词>` 子命令
- **GitPanel 功能补齐**：新增 6 个 Tauri 命令（`git_branch_list`/`git_push`/`git_pull`/`git_checkout`/`git_stash`/`git_log`），UI 增加推送/拉取/分支切换/stash 管理/提交历史
- **/export JSON 格式**：`/export --json [file]` 支持 JSON 导出，复用 `SessionStore::export_json`/`export_markdown`

### Fixed — 阶段一后端健壮性 + 阶段二前端质量

- checkpoint 文件读取区分"不存在"与"读取失败"，后者返回 `Err`
- `std::sync::Mutex` 中毒风险用 `unwrap_or_else(|e| e.into_inner())` 恢复
- SSE 客户端断连时取消推理任务（`tx.is_closed()` 检测）
- 持久化记忆 Markdown 同步读取失败时跳过而非覆盖
- Hook 上下文序列化失败时跳过该 hook 并 warn
- dev_data 记录超过 10000 条时裁剪保留最近 5000 条
- clipboard_write 非 Windows 平台返回 failure
- 内置工具注册失败时记录 warn 日志
- ChatPanel FileReader 卸载保护（`isMountedRef`）
- ConfirmDialog 替换 window.confirm
- AgentEvent 类型安全（`Record<string, unknown>` 替代 `any`）
- SessionHistory 虚拟化（react-virtuoso）
- disabled 按钮动态 tooltip
- useMemo/memo 优化多个组件
- 正则预编译避免重复创建
- switch 添加 default 分支捕获未知事件

### Changed

- 版本号统一从 `0.1.14-alpha` 升级到 `0.1.15-alpha`
- `tauri.conf.json` 版本号修复缺失的 `-alpha` 后缀
- `/export` Markdown 导出改用 `SessionStore::export_markdown`（含工具调用详情）
- `slash_commands_list` Tauri 命令返回 `CommandInfo` 结构（含分类字段）

## [0.1.14-alpha] - 2026-06-30

### Added
- baseUrl 配置支持（GUI Settings + Tauri AppConfig）
- Token 预算硬上限与强制上下文压缩
- MCP `get_mcp_server_status` 不持有锁调用 `list_tools`
- Tauri 构建脚本 retry 逻辑（`embed-resource` v3.0.9 竞态修复）

### Fixed
- 长对话性能：`events` 数组无限增长和 O(n) `rebuildDisplayItemsFromEvents` 改为增量更新
- `koa-connect` wrapper 导致 ctx 泄露，改用原生 Koa 重写

## [0.1.13-alpha] - 2026-06-29

### Added
- 插件市场安装/搜索/启用/禁用完整流程
- Claude Code 兼容插件包（`.claude-plugin/plugin.json`）支持
- compat.rs 双目录扫描（`~/.cncoder/plugins/` 和 `~/.claude/plugins/`）

## [0.1.12-alpha] - 2026-06-28

### Added
- 4 个交互式斜杠命令（/permissions, /memory, /hooks, /mcp）
- .gitignore 自动解析（GitignoreMatcher）
- PermissionRules 共享句柄热更新
