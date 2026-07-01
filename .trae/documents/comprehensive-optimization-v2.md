# 综合优化 v2 计划（0.1.14 → 0.1.15-alpha）

## Context

通过三个并行 Explore agent 对后端 Rust、前端 React/TS、功能完整性三个维度进行审查，识别出 30+ 个优化点。用户选择"高+中严重度全覆盖"，Fork 子代理隔离本轮不做（独立大改动）。

本计划聚焦：后端健壮性（防数据损坏/panic/资源泄漏）、前端质量（UX/类型安全/性能）、功能补齐（对齐 Claude Code）。

---

## 阶段一：后端健壮性修复（8 项）

### 1.1 文件读取错误吞掉修复
**问题**：`unwrap_or_default()` 把读取失败当空文件，可能导致 checkpoint diff 错误、insert_at_line 破坏文件、repo_map 丢失信息。
**文件**：
- `crates/cncoder-core/src/checkpoint.rs:541` — 区分"文件不存在"与"读取失败"，后者返回 `Err`
- `crates/cncoder-tools/src/executor.rs:2355`（insert_at_line）— 读取失败返回 `ToolError`
- `crates/cncoder-tools/src/executor.rs:5144`（repo_map）— 读取失败跳过该文件并 warn

### 1.2 std::sync::Mutex 中毒风险
**问题**：`lock().unwrap()` 在线程 panic 后连锁 panic，无恢复路径。
**文件**：
- `crates/cncoder-core/src/dev_data.rs:389,401,406,411,417,470,491` — 改用 `lock().unwrap_or_else(|e| e.into_inner())`
- `crates/cncoder-core/src/scheduler.rs:500`（check_due_tasks 生产路径）— 同上

### 1.3 SSE 客户端断连取消推理任务
**问题**：`tokio::spawn` 后台任务在客户端断连后继续消耗 token、执行工具。
**文件**：`crates/cncoder-server/src/handlers/chat.rs:83-278`
**方案**：用 `tokio::select!` 监听客户端断连信号（通过 `tx.closed()` 或 axum 的连接感知），主动 `handle.abort()`。在 spawn 的任务中，将主逻辑包装在 `select!` 中，另一分支等待 `tx.closed()`（receiver drop），触发时 abort 工具执行并 return。

### 1.4 持久化记忆 Markdown 同步数据丢失
**问题**：`read_markdown_sections().unwrap_or_default()` 读取失败时 existing 为空，后续写入覆盖丢失其他条目。
**文件**：`crates/cncoder-core/src/persistent_memory.rs:654`
**方案**：读取失败时返回 `Result`，上层决定是否跳过写入（而非静默覆盖）。

### 1.5 Hook 上下文序列化失败
**问题**：`serde_json::to_string(&context_json).unwrap_or_default()` 失败时 hook 命令收到空字符串，可能导致 deny 规则误判。
**文件**：`crates/cncoder-plugins/src/hooks.rs:501,571,715`
**方案**：序列化失败时跳过该 hook 并 `warn!` 日志，不传空字符串给子进程。

### 1.6 dev_data 记录无上限增长
**问题**：`record()` 仅每 1000 条落盘，从不裁剪，内存无界增长。
**文件**：`crates/cncoder-core/src/dev_data.rs:388-397`
**方案**：Vec 达到 10000 条时保留最近 5000 条（`drain(0..5000)`），并在 `save_to_disk` 后清空已持久化部分（或保留双倍缓冲）。

### 1.7 clipboard_write 非 Windows 静默降级
**问题**：返回 success 但实际未写入剪贴板，误导用户。
**文件**：`crates/cncoder-tools/src/executor.rs:7019-7026`
**方案**：非 Windows 平台返回 `ToolExecutionResult::failure("当前平台不支持 clipboard_write")`。

### 1.8 内置工具注册错误被忽略
**问题**：`let _ = registry.register_builtin_tools();` 掩盖注册失败。
**文件**：`crates/cncoder-tools/src/registry.rs:1537`
**方案**：改为 `if let Err(e) = registry.register_builtin_tools() { warn!("工具注册失败: {}", e); }`。

---

## 阶段二：前端质量提升（8 项）

### 2.1 替换 window.confirm() 为 ConfirmDialog
**问题**：阻塞主线程，风格不统一。
**文件**：
- `gui/src/components/MemoryPanel.tsx:124`
- `gui/src/components/DiffViewer.tsx:95,118`
- `gui/src/components/Editor.tsx:320`
**方案**：复用已有的 `ConfirmDialog` 组件，改为受控状态 `confirmState: { open, title, onConfirm }`。

### 2.2 ChatPanel FileReader abort + useEffect 依赖修复
**问题**：`reader.onload` 异步 `setState` 但组件可能已卸载；`useEffect` 依赖不完整（`onSessionLoaded` 内联函数）。
**文件**：`gui/src/components/ChatPanel.tsx:640-657, 471-520`
**方案**：
- 用 `useRef` 跟踪 `isMounted`，`reader.onload` 中检查后再 `setState`
- `onSessionLoaded` 在 `Layout.tsx:243` 用 `useCallback` 包裹，稳定引用

### 2.3 AgentEvent 类型安全
**问题**：`data: any` 导致运行时 undefined 访问无类型保护。
**文件**：
- `gui/src/hooks/useAgent.ts:11` — `data: any`
- `gui/src/types/index.ts:182` — `tool_args?: any`
- `gui/src/components/ChatPanel.tsx:43` — `tool_args: any`
- `gui/src/components/Editor.tsx:111,206` — `model: any`、`data: any`
**方案**：为 `AgentEvent.data` 定义 discriminated union（按 `event_type` 区分），工具调用用 `Record<string, unknown>` 替代 `any`，关键访问点加类型 narrowing。

### 2.4 大列表虚拟化
**问题**：长会话/大会话列表全量渲染，首屏卡顿。
**文件**：
- `gui/src/components/SessionHistory.tsx:624` — 会话列表
- `gui/src/components/ChatPanel.tsx:858` — 消息列表（风险较高，保留自动滚动逻辑）
**方案**：引入 `react-virtuoso`（轻量、支持动态高度、自动滚动友好）。SessionHistory 优先虚拟化；ChatPanel 消息列表用 `Virtuoso` 的 `followOutput` 模式保持自动滚动。

### 2.5 disabled 按钮 tooltip
**问题**：用户无法得知按钮为何不可点。
**文件**：
- `gui/src/components/ChatPanel.tsx:363-376`（审批按钮）
- `gui/src/components/ChatPanel.tsx:954`（发送按钮）
- `gui/src/components/GitPanel.tsx:228`
- `gui/src/components/Settings.tsx:1206`
**方案**：为 disabled 按钮添加 `title` 属性或用 `Tooltip` 组件（若已有）说明原因。

### 2.6 useMemo 优化 + 子组件 memo
**问题**：每次渲染 O(n) 派生计算，子组件无 memo 全量重渲染。
**文件**：
- `gui/src/components/TaskTreeView.tsx:202-226` — stats/allTaskIds 用 `useMemo`
- `gui/src/components/MemoryPanel.tsx:142` — filteredEntries 用 `useMemo`
- `gui/src/components/SessionHistory.tsx:283,317,320` — modelOptions/filteredSessions/sortedSessions 用 `useMemo`
- `gui/src/components/SessionHistory.tsx:56` — SessionPreview 用 `React.memo`
- `gui/src/components/DiffViewer.tsx:266` — DiffPatchView 用 `React.memo`
- `gui/src/components/FileTree.tsx:241` — renderNode 用 `React.memo`

### 2.7 SessionHistory highlightText 正则预编译
**问题**：每次 map 内 `new RegExp(...)` 逐节点创建。
**文件**：`gui/src/components/SessionHistory.tsx:394-415`
**方案**：在 map 外用 `useMemo` 预编译正则一次。

### 2.8 useAgent switch 添加 default 分支
**问题**：未知 event_type 被静默丢弃。
**文件**：`gui/src/hooks/useAgent.ts:110-181`
**方案**：添加 `default: console.warn("未知事件类型:", event.event_type)` 分支。同时 `ChatPanel.tsx:71-164` 的 `rebuildDisplayItemsFromEvents` 也加 default。

---

## 阶段三：功能补齐（5 项）

### 3.1 GUI/CLI 斜杠命令清单统一
**问题**：CLI 有 43 个命令，GUI 的 `slash_commands_list` 仅返回 16 个 prompt 命令，27 个操作命令未暴露。
**文件**：
- `crates/cncoder-core/src/slash_commands.rs` — 扩展 `list_commands()` 或新增 `list_all_commands()` 返回所有可用命令（含 CLI 操作类）
- `gui/src-tauri/src/lib.rs:3974` — `slash_commands_list` 调用新方法
- `gui/src/components/ChatPanel.tsx` — 斜杠补全下拉列表区分"prompt 命令"和"操作命令"

### 3.2 缺失工具注册
**问题**：`note`、`output_style`、`release_notes`、`version` 四个工具未注册。
**文件**：`crates/cncoder-tools/src/registry.rs`
**方案**：
- `note` — 对接 `PersistentMemoryStore::add`，快速记录笔记
- `output_style` — 读写 agent 的 output style 配置
- `release_notes` — 解析 `CHANGELOG.md` 最新版本条目
- `version` — 读取 `Cargo.toml` 的 version 字段

### 3.3 CLI 会话搜索
**问题**：Tauri 后端有 `search_sessions`，但 CLI 无 `/sessions search <kw>`。
**文件**：
- `crates/cncoder-core/src/session_store.rs` — 新增 `search(query: &str) -> Vec<SessionMeta>`
- `crates/cncoder-cli/src/main.rs` — `/sessions search <kw>` 子命令

### 3.4 GitPanel 功能补齐
**问题**：仅支持 branch/status/diff/commit，缺少常用操作。
**文件**：
- `gui/src-tauri/src/lib.rs` — 新增 `git_push`/`git_pull`/`git_checkout`/`git_stash`/`git_log` Tauri 命令
- `gui/src/components/GitPanel.tsx` — 增加操作按钮和 log 视图
**注**：push/checkout 等写操作需走权限审批流程（PermissionRules）。

### 3.5 /export JSON 格式
**问题**：CLI `/export` 仅 Markdown，未暴露 `export_json`。
**文件**：`crates/cncoder-cli/src/main.rs:3766`
**方案**：解析 `/export --json [file]`，调用 `SessionStore::export_json`。

---

## 阶段四：验证与收尾

### 4.1 三绿验证
- `cargo clippy --workspace --all-targets -- -D warnings`：0 警告
- `cargo test --workspace`：全部通过
- `cd gui && npx tsc --noEmit`：0 错误

### 4.2 版本 bump 0.1.14 → 0.1.15-alpha
统一更新 11 个文件版本号 + README 3 处 + CHANGELOG 追加条目。

### 4.3 Git 提交 + Tauri 构建
- 提交信息：`feat: 综合优化v2 - 后端健壮性/前端质量/功能补齐 (0.1.15-alpha)`
- Tauri 构建生成 MSI + NSIS 安装包

---

## 验证方法

### 后端验证
- `cargo test --workspace` 全部通过
- 手动测试 checkpoint diff（故意读取权限不足的文件，确认不再当作空文件）
- 手动测试 SSE 断连（启动 chat 后关闭客户端，确认后台任务被取消）

### 前端验证
- `npx tsc --noEmit` 0 错误
- 启动 `npm run tauri dev`，手动验证：
  - 删除记忆项时出现 ConfirmDialog 而非浏览器 confirm
  - 粘贴图片后快速切换会话，无 React 警告
  - 会话历史列表滚动流畅（100+ 会话）
  - disabled 按钮 hover 显示原因 tooltip
  - 未知事件类型控制台有 warn 日志

### 功能验证
- GUI 输入 `/` 后下拉列表显示完整命令（含操作类）
- Agent 调用 `version` 工具返回 0.1.15-alpha
- CLI `/sessions search test` 返回匹配会话
- GitPanel 出现 push/pull/checkout 按钮
- CLI `/export --json out.json` 生成 JSON 文件
