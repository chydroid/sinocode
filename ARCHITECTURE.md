# SinoCode 架构文档

> AI 编码框架 — Rust Workspace + Tauri GUI

## 项目概览

SinoCode 是一个基于 Rust 的 AI 编码框架，采用 Workspace 多 crate 架构 + Tauri 桌面 GUI。核心设计借鉴 Claude Code 与 Codex CLI，提供 Agent Loop、上下文压缩、插件兼容、进程隔离等能力。

## Crates 依赖关系图

```
                         ┌─> sinocode-models
                         │
sinocode-cli ─┐           │
sinocode-server ─┼─> sinocode-core ─┼─> sinocode-tools ─> sinocode-sandbox
gui/src-tauri ─┘           │
                           └─> sinocode-plugins
```

## 各 Crate 职责

| Crate | 职责 | 关键模块 |
|-------|------|----------|
| `sinocode-core` | 核心引擎：Agent Loop、上下文管理、会话管理 | `agent`, `context`, `session`, `checkpoint`, `subagent`, `memory` |
| `sinocode-models` | 模型抽象层：多模型统一接口与适配器 | `provider`, `router`, `effort`, `types` |
| `sinocode-tools` | 工具系统：内置工具 + MCP 客户端 | `registry`, `executor`, `mcp`, `mcp_server`, `partition`, `process_tree`, `tool_result_store` |
| `sinocode-sandbox` | 安全沙箱：权限控制、沙箱隔离、审计日志 | `guard`, `permission`, `audit`, `os_sandbox` |
| `sinocode-plugins` | 插件系统：Skills/Hooks/Subagents/Commands | `skills`, `hooks`, `subagents`, `marketplace`, `compat` |
| `sinocode-cli` | CLI 终端交互界面 | — |
| `sinocode-server` | 本地 HTTP 服务：供 GUI 调用的后端 | — |
| `gui/src-tauri` | Tauri GUI 桌面应用（Rust 后端 + React 前端） | — |

## GUI 前端架构

### 组件树

```
App
├── ErrorBoundary
├── Layout
│   ├── TitleBar          (顶部工具栏：面板切换/主题/设置)
│   ├── FileTree          (左侧文件树)
│   ├── Editor / Dashboard / DiffViewer  (中间主视图，三选一)
│   ├── Terminal          (底部终端，可折叠)
│   └── RightPanel        (右侧面板，六选一)
│       ├── ChatPanel     (AI 对话)
│       ├── SessionHistory(会话历史)
│       ├── PluginManager (插件管理)
│       ├── MemoryPanel   (持久化记忆)
│       ├── TaskTreeView  (任务树)
│       └── GitPanel      (Git 操作)
├── StatusBar             (底部状态栏)
├── SearchPanel           (Ctrl+P 文件搜索)
├── Settings              (设置面板)
└── ToastContainer        (全局通知)
```

### 状态流

```
用户操作 → React 事件 → invoke("@tauri-apps/api/core")
         → Tauri 后端 (src-tauri/src/commands.rs)
         → sinocode-core / sinocode-tools / sinocode-plugins
         → 返回 Result → React state 更新 → UI 重新渲染
```

- **Tauri invoke**：前端通过 `invoke<T>("command_name", { args })` 调用 Rust 后端
- **事件监听**：`listen("@tauri-apps/api/event")` 接收后端推送（如 Agent 流式输出）
- **状态共享**：`useAgent` hook 在 Layout 与 ChatPanel 间共享单一 Agent 实例

## 关键设计决策

### 1. Subagent Fork 进程隔离

Subagent 采用真实进程隔离而非线程隔离，通过 `sinocode subagent-worker <config.json> <task>` 隐藏子命令启动子进程。父进程通过 Job Object `terminate_tree` 回收整个进程树（超时/取消时）。IPC 协议：config 文件 + 命令行 task / stdout 末行 JSON `SubagentResult`。

### 2. 上下文压缩管线

4 层渐进式压缩 + 检查点回退：
1. 事件去重与增量更新（避免 O(n²) 重建）
2. 历史消息摘要
3. 工具调用结果截断
4. 强制硬截断（保留最后 20 条）

Token 预算有硬上限，超限触发 `force_compact_context`；若压缩后仍超限则返回 `Err`。

### 3. 插件兼容层

完全兼容 Claude Code 插件格式（`SKILL.md` / `hooks.json` / `subagents/` / `commands/`）。`compat` 模块提供 `ClaudeCodePlugin` / `PluginCompatLayer` 加载与转换。插件市场支持命令行安装 + GUI 可视化安装。

### 4. Windows Job Object 进程树回收

`process_tree.rs` 使用 Windows Job Object 实现进程树隔离，`SendHandle` Send 包装确保跨线程传递。`BackgroundProcessHandle::Drop` 实现回收入收逻辑，避免僵尸进程。

### 5. Tauri build 重试机制

`build.rs` 通过 `catch_unwind` 包裹 `tauri_build::build()`，处理 `embed-resource` v3.0.9 在 Windows 上的竞态条件（`Command::output()` 偶发 panic）。

## 构建与测试

```bash
# 后端构建
cargo build --workspace
cargo test --workspace
cargo clippy --workspace -- -D warnings

# 前端构建与测试
cd gui && npm run build
cd gui && npx tsc --noEmit
cd gui && npx vitest run          # 单元测试
cd gui && npx playwright test     # E2E 测试

# 文档生成
cargo doc --workspace --no-deps

# Tauri 打包（生成 MSI + NSIS）
cd gui && npm run tauri build
```

## 版本规范

版本号统一在 11 个文件中维护：`Cargo.toml`（workspace 根 + 7 个 crate）+ `gui/src-tauri/Cargo.toml` + `gui/src-tauri/tauri.conf.json` + `gui/package.json`。所有文件版本号必须保持一致。
