# Changelog

本文件记录 CnCoder 的版本变更历史。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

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
