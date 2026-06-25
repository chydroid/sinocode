# 变更日志

本项目遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 格式。

## [0.1.4-alpha] - 2026-06-25

### 与 OpenCode 对标的 5 轮深化改进（第二轮）

本轮重点从更深维度补齐短板：兼容性、架构、存储、体验、稳定性。所有改进均保持与 Claude Code 的 Skill 和 MCP 协议兼容。

#### 第 7 轮：Claude Code 兼容性深度对齐 - Skill/MCP/AGENTS.md

- **新增** `.claude/skills/<name>/SKILL.md` 加载器：YAML frontmatter 解析（name/description/triggers），自动注入系统提示，兼容 Claude Code skill 目录结构
- **新增** `.claude/commands/*.md` 自定义斜杠命令加载：文件名即命令名，支持 frontmatter 描述
- **新增** `.claude/hooks/hooks.json` 钩子配置加载：PreToolUse/PostToolUse 等事件钩子
- **新增** AGENTS.md 项目上下文文件支持：自动读取并注入项目级指令
- **改进** MCP 配置搜索路径：`mcp/servers.json` → `.mcp.json`（Claude Code 标准）→ `.cncoder/mcp.json`，三种格式自动识别
- **改进** `.mcp.json` 使用 `mcpServers`（camelCase）字段名，与 Claude Code 完全兼容

#### 第 8 轮：架构深化 - SSE 事件 ID + 断线重连 + 任务句柄

- **新增** SSE 事件 ID：`AtomicU64` 全局计数器为每个事件分配唯一递增 ID，响应头携带 `Last-Event-ID`，支持客户端断线后从断点续传
- **新增** 任务句柄管理：`AppState` 持有 `HashMap<String, JoinHandle<()>>`，`register_task` 自动取消同 session 旧任务，`cancel_task` 按 session ID 中止推理
- **改进** 长推理任务可被中途取消，避免占用资源
- **改进** GUI 重连后可基于 `Last-Event-ID` 恢复事件流

#### 第 9 轮：存储深化 - SQLite 会话存储后端

- **新增** `session_store_sqlite.rs`：SQLite 元数据索引，WAL 模式，`upsert/delete/list_all/clear/count` 接口
- **改进** 混合存储策略：JSON 文件保持为"权威源"（保证可移植性），SQLite 仅缓存元数据加速 `list()` 查询
- **改进** 自动重建机制：索引缺失或为空时回退到 JSON 扫描并重建索引；查询失败优雅降级
- **新增** 7 个 SQLite 单元测试（含跨连接持久化、清空、替换、索引一致性）
- **改进** `SessionStore::list()` 性能从 O(N) 文件扫描降至 O(1) 单文件查询

#### 第 10 轮：体验深化 - CLI Tab 补全 + 会话预览

- **新增** `completer.rs`：rustyline Helper 实现，Tab 键补全 35 个内置斜杠命令 + 自定义命令
- **新增** `/sessions` CLI 命令：列出所有保存的会话（ID 前缀、标题、消息数、状态、更新时间）
- **新增** `/preview <id>` CLI 命令：ID 前缀匹配，预览会话前 3 条消息
- **改进** 命令补全去重：内置命令与自定义命令自动合并去重
- **新增** 9 个补全器单元测试（前缀匹配、精确匹配、非斜杠、空格后、无匹配、自定义命令、去重）

#### 第 11 轮：稳定性深化 - Agent 状态恢复 + 工具重试

- **新增** `AgentLoopState` 持久化：`consecutive_timeouts` 字段移至可序列化状态结构，会话恢复后保持超时计数连续性
- **新增** `loop_state()` / `restore_loop_state()` 方法：提取/恢复 Agent 运行时状态，circuit_breaker 和 hook_manager 保持运行时实例不序列化
- **新增** `SessionData.agent_loop_state` 字段：`#[serde(default, skip_serializing_if = "Option::is_none")]` 确保向后兼容，旧会话文件加载无错误
- **新增** `execute_tool_with_retry()` 方法：工具执行失败自动重试，最多 3 次，指数退避（500ms → 1s → 2s）
- **新增** `ToolErrorClass` 错误分类：`Transient/NetworkError/RateLimited/Timeout` 触发重试，`InvalidInput/PermissionDenied/NotFound` 不重试
- **改进** `Session::to_data()` / `from_data()` 自动保存/恢复 Agent 状态
- **新增** 3 个单元测试（序列化、往返、向后兼容）

### 质量指标

- **测试总数**：537 lib tests passed / 0 failed / 1 ignored（cncoder-core 271 + cncoder-tools 111 + 其他 155）
- **Clippy 警告**：0（`-D warnings` 严格模式，含 `--tests`）
- **版本一致性**：所有 9 个 Cargo.toml + package.json + tauri.conf.json 统一为 0.1.4-alpha
- **向后兼容**：所有新字段使用 `#[serde(default)]` 或 `Option<T>`，旧会话文件可正常加载

## [0.1.3-alpha] - 2026-06-25

### 与 OpenCode 对标的 6 轮深度改进

#### 第 1 轮：架构对比 - 会话持久化与恢复

- **新增** GUI 增量持久化：在推理开始前立即保存用户消息到 SessionStore，防止进程崩溃导致数据丢失
- **新增** CLI 退出时自动保存会话：在 DreamingEngine 记忆提取前保存完整会话
- **新增** `--resume last` 支持：读取 `~/.config/cncoder/last_session` 文件恢复上次会话，无需记住 UUID
- **新增** `ReplSession.session_id` 字段：跟踪当前 CLI 会话 ID
- **改进** SessionStore 增量保存使用 `SessionStatus::Running` 状态标记

#### 第 2 轮：功能对比 - Diff 审查与变更管理

- **新增** `/diff` CLI 命令：执行 `git diff --stat` 概览 + 完整 `git diff`，方便审查 AI 修改
- **新增** `/changes` CLI 命令：执行 `git status --short` 并统计修改文件数，快速了解工作区状态

#### 第 3 轮：性能对比 - 上下文管理与缓存优化

- **新增** `Usage` 结构扩展 `cache_read_input_tokens` 和 `cache_creation_input_tokens` 字段，追踪 prompt 缓存命中（向后兼容，`#[serde(default)]`）
- **改进** Anthropic provider（chat + chat_stream）从 API 响应中提取缓存 token 统计
- **改进** AgentLoop 和 Session 全面切换到 `TokenBudget::for_model`，根据模型上下文窗口智能分配各部分预算（替代简单比例缩放）
- **改进** 所有 mock Usage 构造点使用 `..Default::default()` 简化测试代码

#### 第 4 轮：稳定性对比 - 错误恢复与健壮性

- **新增** `ContextManager::rebuild_usage_from_messages` 方法：会话恢复时从消息历史重建 token 使用量估算，防止 ContextManager 误判上下文为空
- **改进** `Session::from_data` 调用 `rebuild_usage_from_messages`，恢复后立即反映真实上下文占用
- **新增** `AgentLoop::force_compact_context` 方法：仅执行规则压缩（无 LLM 调用），用于紧急场景
- **改进** 推理连续超时处理：第 2 次超时时触发强制上下文压缩，减小 prompt 大小后再重试，避免直接放弃

#### 第 5 轮：体验对比 - CLI/GUI 交互优化

- **新增** GUI 聊天面板停止生成按钮：推理运行时显示停止按钮（复用已有 `stopInference` 接口），替代禁用的发送按钮
- **新增** Editor 关闭未保存文件警告：关闭有修改的标签页时弹出确认对话框，防止意外丢失修改
- **新增** CLI 命令历史跨会话持久化：保存到 `~/.config/cncoder/history`，启动时自动加载，每条命令后立即保存

#### 第 6 轮：质量保障 - 测试补全与版本发布

- **新增** 6 个单元测试：
  - `test_rebuild_usage_from_messages_empty`：空消息列表重建
  - `test_rebuild_usage_from_messages_nonempty`：多消息 token 估算（含中文 CJK）
  - `test_rebuild_usage_resets_previous`：重建重置先前使用量
  - `test_usage_default_cache_fields_zero`：Usage 默认值验证
  - `test_usage_backward_compatibility_no_cache_fields`：旧 JSON 向后兼容
  - `test_usage_with_cache_fields_roundtrip`：缓存字段序列化往返
- **改进** 统一所有 8 个 Cargo.toml 版本号到 0.1.3-alpha（原 7 个 crate 停留在 0.1.0-alpha）
- **改进** 根 Cargo.toml 注释版本号更新
- **新增** CHANGELOG.md 变更日志

### 终端修复（0.1.3 前置改进）

- **修复** Windows 终端中文乱码：切换到 PowerShell 并设置 UTF-8 编码（`chcp 65001` + `[Console]::OutputEncoding`）
- **新增** `encoding_rs` 多编码解码（GBK/Shift_JIS/Big5）作为兜底
- **改进** 终端命令输入窗口从单行 `<input>` 改为 3 行 `<textarea>`，支持 Shift+Enter 换行
- **改进** 终端支持宿主机原生 Shell：Windows 使用 PowerShell，Linux/macOS 使用 bash/zsh

### 质量指标

- **测试总数**：622 passed / 0 failed / 3 ignored
- **Clippy 警告**：0（`-D warnings` 严格模式）
- **TypeScript 类型检查**：通过
- **版本一致性**：所有 crate 统一为 0.1.3-alpha

## [0.1.0-alpha] - 初始版本

- 项目骨架搭建
- 8 个 crate 工作区结构
- 核心引擎：AgentLoop 状态机、4 层上下文压缩管线、检查点/回退系统
- 模型抽象层：OpenAI/Anthropic/Wenxin/DeepSeek provider
- 工具系统：内置工具 + MCP 客户端
- 安全沙箱：权限控制、命令白名单
- 插件系统：Skills/Hooks/Subagents/Commands
- CLI 界面：36 个斜杠命令
- Tauri GUI 桌面应用
- 本地 HTTP 服务器
