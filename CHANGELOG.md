# 变更日志

本项目遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 格式。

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
