# 综合优化轮次计划

## Context

经 3 个并行 Explore Agent 全面审计，发现 30+ 改进点覆盖安全、UX、功能、健壮性四个方向。用户选择全部四个方向一并处理。本计划按"安全优先 → UX → 功能 → 健壮性"顺序实施，共 18 项改进。

**目标**：将项目从"功能可用"提升到"安全可靠、体验流畅、功能完整"。

***

## 阶段一：安全加固（5 项）

先做 `is_dangerous_command` 加固，因为 `install_mcp_skill` 要复用它。

### 1.1 `is_dangerous_command` 加固

**文件**：`crates/cncoder-tools/src/executor.rs:3462`

* 匹配前归一化空白：`cmd_trimmed.split_whitespace().collect::<Vec<_>>().join(" ")`，堵住 `|  sh`/`|sh` 绕过

* 用 `std::sync::LazyLock<Regex>`（regex crate 已在用）增加模式检测：`\beval\b`、`\bexec\b`、`\bsource\b`、`\$\(`、反引号、`\$IFS`、`base64.*\|\s*sh`、`curl.*\|\s*(sh|bash)`、`\|\s*(sh|bash|zsh)\b`

* 补单元测试：`|sh`、`|  sh`、`eval foo`、`$(rm -rf /)`、`` `rm -rf /` ``、`$IFS`、`curl ... | sh`

### 1.2 `install_mcp_skill` 命令校验

**文件**：`gui/src-tauri/src/lib.rs:3142`

* 构造 `McpServerConfig` 前调用 `is_dangerous_command(&command)`，命中返回 `Err`

* 加白名单正则：`command` 必须匹配 `^[a-zA-Z0-9_.\-/]+$`（允许 `npx`/`node`/`python`/`/usr/local/bin/xxx`），拒绝含 `;`/`&`/`|`/`$`/反引号/空格的值（参数走 `args` 数组）

### 1.3 `resolve_path` 符号链接防护

**文件**：`crates/cncoder-tools/src/executor.rs:1709`

* `starts_with` 校验后，对 `full_path` 调 `std::fs::canonicalize`；成功则用 canonical 路径重新 `starts_with` 校验（root 也 canonicalize 保持前缀一致）

* canonicalize 失败（文件不存在）时保留现有 lexical 校验并 `warn!`

* Windows 注意：canonicalize 返回 `\\?\` 前缀，root 与 full 都用同一函数

### 1.4 CLI `permission_rules` 中毒容错

**文件**：`crates/cncoder-cli/src/main.rs:2658-2771`

* 9 处 `.read().unwrap()`/`.write().unwrap()` 替换为 `.unwrap_or_else(|e| e.into_inner())`

### 1.5 `install_skill_from_marketplace` 路径校验

**文件**：`gui/src-tauri/src/lib.rs:2699`

* 校验 `scope` 不含 `..`、不以 `/` 或盘符开头、不含 `\0`

* 用 `Path::new(&scope).components()` 确认无 `ParentDir`

**验证**：`cargo clippy --workspace --all-targets -- -D warnings` + 新增单元测试

***

## 阶段二：UX 改进（6 项）

### 2.1 Error Boundary（独立可并行）

**新建**：`gui/src/components/ErrorBoundary.tsx`

* class 组件 `componentDidCatch`，降级 UI + "重新加载"按钮（`location.reload()`）
  **修改**：`gui/src/App.tsx` 用 ErrorBoundary 包裹 `<Layout/>`

### 2.2 会话状态同步修复

**文件**：`gui/src/components/ChatPanel.tsx`

* `handleNewSession` 改为 `async`：先 `await invoke<string>("new_session")` 拿后端 session\_id，替换 `Date.now().toString()`

* 会话恢复 `loadSession` 末尾追加 `await invoke("resume_session", { sessionId: session.id })`

* 确保 `runningSessionIdRef` 使用后端返回的 id

### 2.3 斜杠命令自动补全

**文件**：`gui/src/components/ChatPanel.tsx`

* textarea 值以 `/` 开头且光标在该词内时，调 `invoke<[string,string][]>("slash_commands_list")`（已存在 lib.rs:3688）过滤

* 渲染下拉列表，Enter/Tab 选中插入，Esc 关闭

* 新增 state：`slashSuggestions: {name, desc}[]`、`slashOpen: boolean`

### 2.4 智能自动滚动

**文件**：`gui/src/components/ChatPanel.tsx:437`

* 新增 `isNearBottomRef = useRef(true)`

* 消息容器 `onScroll`：`scrollHeight - scrollTop - clientHeight < 100` 时设 true

* useEffect 内仅当 `isNearBottomRef.current` 为真时 `scrollIntoView`

### 2.5 Editor 语言检测修复（独立可并行）

**文件**：`gui/src/components/Editor.tsx:22-46`

* `tsx` → `"typescriptreact"`，`jsx` → `"javascriptreact"`

### 2.6 错误反馈 toast

**文件**：`Settings.tsx`（saveConfig/saveApiKey/addMcpServer）、`Layout.tsx`（loadConfig）、`useAgent.ts`（stopInference/submitApproval）

* 在 `console.error` 处追加 `toast("error", "操作描述失败: ${e}")`

**验证**：`npx tsc --noEmit` + 手测白屏恢复、新建会话后端 id 一致、`/` 补全、上滑不抢滚动

***

## 阶段三：功能补齐（4 项）

### 3.1 Git 面板（独立大项）

**新建**：`gui/src/components/GitPanel.tsx` — 显示 status/diff/commit/branch
**修改**：`gui/src-tauri/src/lib.rs` 新增 4 个 Tauri 命令：

* `git_status` → `tokio::process::Command::new("git").args(["status","--porcelain=v1"])` 在 project\_root 执行，解析输出

* `git_diff` → `git diff --no-color <file>`，返回文本

* `git_commit` → 接收 `files: Vec<String>` + `message`，先 `git add` 再 `git commit -m`

* `git_branch` → `git branch --show-current`
  **修改**：`gui/src/components/Layout.tsx` 侧栏注册 Git 面板入口

### 3.2 Hooks 管理 UI（独立可并行）

**修改**：`gui/src/components/Settings.tsx` 新增 Hooks 标签页

* 渲染 13 个 `HookEvent`（参考 `crates/cncoder-plugins/src/hooks.rs:42`）的事件→命令列表编辑器
  **新增**：`gui/src-tauri/src/lib.rs` 命令 `list_hooks`/`save_hooks`，复用 `cncoder_plugins` 既有加载/持久化

### 3.3 MCP 真实状态显示

**文件**：`gui/src/components/Settings.tsx:330`

* `loadMcpServers` 改为调 `invoke("get_mcp_server_status")`（lib.rs:3098 返回 connected/tool\_count/latency）

* 填入真实 `toolCount` 与连接状态

### 3.4 模型列表动态加载

**文件**：`gui/src/components/ChatPanel.tsx:673`

* 从 `get_config` 返回的 provider 配置动态生成 `<option>`

* ChatPanel 挂载时 `invoke("get_config")` 拉取，存 state

**验证**：`tsc --noEmit` + clippy + 手测 git 提交流程、hooks 保存、MCP 真实 toolCount、模型列表随配置变化

***

## 阶段四：后端健壮性（3 项）

### 4.1 `force_compact_context` 错误处理

**文件**：`crates/cncoder-core/src/agent.rs:4015`

* 签名改为 `async fn force_compact_context(&mut self) -> CoreResult<()>`

* `compact_pipeline` 失败时执行硬截断：保留最近 20 条消息，其余移除，`warn!` 记录

* 调用方处理 `Err`

### 4.2 Token 预算硬上限

**文件**：`crates/cncoder-core/src/agent.rs:1696`

* 循环体开头检查 `self.context.token_usage()` 是否超过 `budget.total_capacity`

* 超限时先尝试 `step_compact()`，仍超限则 `break`

* 注意：用 `context.token_usage()` 对比 `budget.total_capacity`，不用 `total_tokens` 累计值

### 4.3 `get_mcp_server_status` 锁释放

**文件**：`gui/src-tauri/src/lib.rs:3098` + `crates/cncoder-tools/src/mcp.rs`

* `McpClient` 不 derive Clone（mcp.rs:1119 确认）。将 `state.mcp_clients` 类型改为 `Vec<Arc<McpClient>>`

* 函数内 `let clients = state.mcp_clients.lock().await.clone()`（clone Arc，廉价）后立即释放锁

* 再迭代 `list_tools()` 做 health check

* 同步修改 `install_mcp_skill` push 处用 `Arc::new`

* **风险点**：需确认 `list_tools(&self)` 签名，若为 `&mut self` 需调整为 `&self` 或用内部可变性

**验证**：`cargo clippy --workspace --all-targets -- -D warnings` + 构造超大上下文压测 + 并发 MCP 操作验证不阻塞

***

## 收尾

* 版本号：11 个文件统一 bump（0.1.13-alpha → 0.1.14-alpha）

* 最终双绿：`cargo clippy --workspace --all-targets -- -D warnings` + `npx tsc --noEmit`

* CHANGELOG.md 追加本轮变更

* Git 提交 + 推送 Gitee

## 风险与难点

1. **4.3 McpClient Arc 改造**：涉及类型变更传播，需确认 `list_tools` 借用语义——本方案最大改动面
2. **1.3 canonicalize 语义**：不存在路径会失败，Windows `\\?\` 前缀需双向处理
3. **2.2 会话 id 一致性**：前端原用 `Date.now()`，改后需保证所有 `activeSessionId`/`runningSessionIdRef` 引用使用后端 id
4. **1.1 正则性能**：热路径每次执行命令都跑正则，用 `LazyLock<Regex>` 避免重复编译

