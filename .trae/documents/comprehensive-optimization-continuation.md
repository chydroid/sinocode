# 综合优化续接计划（0.1.13 → 0.1.14）

## Context

上一轮会话因上下文丢失中断，已批准的综合优化计划（`comprehensive-optimization-round.md`）中 18 项改进仅完成 2 项（1.1、1.2）。本计划续接剩余 16 项，按"安全 → UX → 功能 → 健壮性"顺序实施，最后统一版本 bump 与验证提交。

**当前版本**：0.1.13-alpha（已确认 `gui/src-tauri/Cargo.toml`）
**目标版本**：0.1.14-alpha

***

## 已完成项（无需重做）

| # | 任务 | 验证位置 |
|---|------|----------|
| 1.1 | `is_dangerous_command` 加固 | `executor.rs:3462` 已为 `pub fn`，含正则 + 空白归一化 |
| 1.2 | `install_mcp_skill` 命令校验 | `lib.rs:3150-3162` 已有字符白名单 + 危险命令检测 |

***

## 阶段一：安全加固（剩余 3 项）

### 1.3 `resolve_path` 符号链接防护

**文件**：`crates/cncoder-tools/src/executor.rs:1748-1758`

**当前问题**：`full_path.starts_with(&root_normalized)` 仅做 lexical 校验，工作目录内指向外部的符号链接可绕过。

**修改**：在现有 `starts_with` 校验通过后（第 1758 行之后），追加 canonicalize 二次校验：

```rust
// 二次校验：解析符号链接后确认路径仍在工作目录内
match std::fs::canonicalize(&full_path) {
    Ok(canonical_full) => {
        match std::fs::canonicalize(&root_normalized) {
            Ok(canonical_root) => {
                if !canonical_full.starts_with(&canonical_root) {
                    return Err(ToolError::PermissionDenied(format!(
                        "路径（经符号链接解析后）超出项目范围: {}", file_path
                    )));
                }
            }
            Err(e) => {
                warn!("无法 canonicalize 工作目录 '{}': {}", root_normalized.display(), e);
            }
        }
    }
    Err(e) => {
        // 文件尚不存在（新建场景），保留 lexical 校验
        warn!("无法 canonicalize '{}'（可能尚不存在）: {}", full_path.display(), e);
    }
}
```

**注意**：Windows 上 canonicalize 返回 `\\?\` 前缀，root 与 full 都用同一函数处理，前缀一致无需额外处理。

### 1.4 CLI `permission_rules` 中毒容错

**文件**：`crates/cncoder-cli/src/main.rs:2658-2771`

**当前问题**：9 处 `.read().unwrap()` / `.write().unwrap()`，若 RwLock 中毒（panic）会传播。

**修改**：将 9 处 `.unwrap()` 替换为 `.unwrap_or_else(|e| e.into_inner())`：

涉及行号：2658、2684、2696、2718、2729、2744、2749、2763、2771

```rust
// 替换前
let rules = session.permission_rules.read().unwrap().clone();
// 替换后
let rules = session.permission_rules.read().unwrap_or_else(|e| e.into_inner()).clone();

// 替换前
let mut rules = session.permission_rules.write().unwrap();
// 替换后
let mut rules = session.permission_rules.write().unwrap_or_else(|e| e.into_inner());
```

### 1.5 `install_skill_from_marketplace` 路径校验

**文件**：`gui/src-tauri/src/lib.rs:2700-2730`

**当前问题**：`scope` 参数（安装范围/路径）无校验，可注入 `..` 或绝对路径。

**修改**：在函数开头（第 2706 行 `get_project_root` 之前）追加：

```rust
// 校验 scope：禁止路径遍历、绝对路径、空字节
if scope.contains('\0') {
    return Err("scope 包含非法空字节".to_string());
}
let scope_path = std::path::Path::new(&scope);
if scope_path.is_absolute() {
    return Err(format!("scope 不允许使用绝对路径: {}", scope));
}
if scope_path.components().any(|c| c == std::path::Component::ParentDir) {
    return Err(format!("scope 不允许路径遍历 (..): {}", scope));
}
#[cfg(target_os = "windows")]
{
    let bytes = scope.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(format!("scope 不允许 Windows 盘符绝对路径: {}", scope));
    }
    if scope.contains("..\\") || scope.contains("\\..") {
        return Err(format!("scope 不允许路径遍历 (..): {}", scope));
    }
}
```

**验证**：`cargo clippy --workspace --all-targets -- -D warnings` + `cargo test -p cncoder-tools`

***

## 阶段二：UX 改进（6 项）

### 2.1 Error Boundary

**新建**：`gui/src/components/ErrorBoundary.tsx`

```tsx
import { Component, ReactNode } from "react";

interface State { hasError: boolean; error: Error | null; }

export class ErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = { hasError: false, error: null };

  static getDerivedStateFromError(error: Error): State {
    return { hasError: true, error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo) {
    console.error("ErrorBoundary caught:", error, info);
  }

  render() {
    if (this.state.hasError) {
      return (
        <div className="flex flex-col items-center justify-center h-screen gap-4 bg-bg text-text">
          <h1 className="text-xl font-bold">应用发生错误</h1>
          <pre className="text-xs text-error max-w-[80%] overflow-auto">
            {this.state.error?.message}
          </pre>
          <button
            onClick={() => location.reload()}
            className="px-4 py-2 bg-accent text-white rounded hover:bg-accent-hover"
          >
            重新加载
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}
```

**修改**：`gui/src/App.tsx` — 用 `<ErrorBoundary>` 包裹 `<Layout/>`

### 2.2 会话状态同步修复

**文件**：`gui/src/components/ChatPanel.tsx:623-635`

**当前问题**：`handleNewSession` 用 `Date.now().toString()` 作 session id，前端 id 与后端不一致；`loadSession` 恢复时不调 `resume_session`。

**修改**：
1. `handleNewSession` 改为 `async`，先调 `invoke<string>("new_session")` 获取后端 id
2. `loadSession` 末尾追加 `await invoke("resume_session", { sessionId: session.id })`
3. 确保 `runningSessionIdRef.current` 使用后端返回的 id

需确认 `new_session` / `resume_session` Tauri 命令已注册（lib.rs 中 grep 确认）。

### 2.3 斜杠命令自动补全

**文件**：`gui/src/components/ChatPanel.tsx`

**新增 state**：`slashSuggestions: {name:string; desc:string}[]`、`slashOpen: boolean`、`slashIndex: number`

**逻辑**：
- textarea `onChange` 中检测值以 `/` 开头且当前光标所在词以 `/` 起始 → 调 `invoke<[string,string][]>("slash_commands_list")` 过滤
- 渲染下拉列表（绝对定位在 textarea 上方）
- Enter/Tab 选中插入替换当前词，Esc 关闭，↑↓ 切换

### 2.4 智能自动滚动

**文件**：`gui/src/components/ChatPanel.tsx:437-439`

**当前问题**：`scrollIntoView` 在 useEffect 内每次 displayItems 变化都触发，用户上滑查看历史时被强行拉回底部。

**修改**：
1. 新增 `const isNearBottomRef = useRef(true)`
2. 消息容器 `onScroll`：`scrollHeight - scrollTop - clientHeight < 100` 时设 `true`，否则 `false`
3. useEffect 内仅当 `isNearBottomRef.current` 为真时 `scrollIntoView`

### 2.5 Editor 语言检测修复

**文件**：`gui/src/components/Editor.tsx:27,29`

**修改**：
```ts
// 替换前
tsx: "typescript",
jsx: "javascript",
// 替换后
tsx: "typescriptreact",
jsx: "javascriptreact",
```

### 2.6 错误反馈 toast

**文件**：`gui/src/components/Settings.tsx:418,456`、`gui/src/hooks/useAgent.ts`

**修改**：在 `console.error` 处追加 `toast("error", "操作描述失败: ${err}")`

具体位置：
- `Settings.tsx:418` addMcpServer 失败 → `toast("error", "添加 MCP 服务器失败: ${err}")`
- `Settings.tsx:456` reloadMcpServers 失败 → `toast("error", "重新加载 MCP 服务器失败: ${err}")`
- `useAgent.ts` stopInference/submitApproval 失败处（grep 确认具体行）

**验证**：`npx tsc --noEmit`

***

## 阶段三：功能补齐（4 项）

### 3.1 Git 面板

**新建**：`gui/src/components/GitPanel.tsx` — 显示 status / diff / commit / branch

**修改**：`gui/src-tauri/src/lib.rs` 新增 4 个 Tauri 命令：
- `git_status` → `git status --porcelain=v1` 解析输出
- `git_diff(file)` → `git diff --no-color <file>` 返回文本
- `git_commit(files, message)` → `git add` + `git commit -m`
- `git_branch` → `git branch --show-current`

所有命令在 `project_root` 执行，用 `tokio::process::Command`。

**修改**：`gui/src/components/Layout.tsx` 侧栏注册 Git 面板入口（图标 + tab 切换）。

### 3.2 Hooks 管理 UI

**修改**：`gui/src/components/Settings.tsx` 新增 Hooks 标签页

**新增 Tauri 命令**：`gui/src-tauri/src/lib.rs`
- `list_hooks` → 复用 `cncoder_plugins::hooks` 加载
- `save_hooks(config)` → 持久化

渲染 13 个 `HookEvent` 的事件→命令列表编辑器（参考 `crates/cncoder-plugins/src/hooks.rs:42`）。

### 3.3 MCP 真实状态显示

**文件**：`gui/src/components/Settings.tsx:330-351`

**当前问题**：`loadMcpServers` 调 `list_plugins`，`toolCount` 硬编码 0。

**修改**：
- `loadMcpServers` 改为调 `invoke("get_mcp_server_status")`（lib.rs:3099 已存在）
- 填入真实 `toolCount` 与连接状态（connected/latency_ms）

### 3.4 模型列表动态加载

**文件**：`gui/src/components/ChatPanel.tsx`（模型选择区域）

**修改**：
- ChatPanel 挂载时 `invoke("get_config")` 拉取 provider 配置
- 从 provider 配置动态生成 `<option>` 列表（替换当前硬编码）
- 存入 state `availableModels: string[]`

**验证**：`npx tsc --noEmit` + clippy + 手测

***

## 阶段四：后端健壮性（3 项）

### 4.1 `force_compact_context` 错误处理

**文件**：`crates/cncoder-core/src/agent.rs:4015`

**当前问题**：签名 `async fn force_compact_context(&mut self)` 返回 `()`，压缩失败无反馈。

**修改**：
1. 签名改为 `async fn force_compact_context(&mut self) -> CoreResult<()>`
2. `compact_pipeline` 失败时执行硬截断：保留最近 20 条消息，其余移除，`warn!` 记录
3. 所有调用方处理 `Err`（grep `force_compact_context` 确认调用点）

### 4.2 Token 预算硬上限

**文件**：`crates/cncoder-core/src/agent.rs:1696`（Agent 循环开头）

**修改**：在 `for i in 0..self.config.max_iterations {` 循环体开头追加：

```rust
// Token 预算硬上限检查
let current_tokens = self.context.token_usage();
let total_capacity = self.context.budget().total_capacity;
if current_tokens > total_capacity {
    warn!("Token 使用量 {} 超过硬上限 {}，尝试压缩", current_tokens, total_capacity);
    if let Err(e) = self.force_compact_context().await {
        // 压缩失败，硬截断保留最近 20 条
        let cutoff = self.messages.len().saturating_sub(20);
        if cutoff > 0 {
            self.messages.drain(0..cutoff);
        }
        warn!("force_compact_context 失败: {}，已硬截断", e);
    }
    let after_tokens = self.context.token_usage();
    if after_tokens > total_capacity {
        warn!("压缩后仍超限 {} > {}，终止循环", after_tokens, total_capacity);
        break;
    }
}
```

需确认 `ContextManager::budget()` 访问器存在；若不存在需补充 `pub fn budget(&self) -> &TokenBudget`。

### 4.3 `get_mcp_server_status` 锁释放

**文件**：`gui/src-tauri/src/lib.rs:3099-3120` + `crates/cncoder-tools/src/mcp.rs`

**当前问题**：`state.mcp_clients.lock().await` 持有锁期间调用 `client.list_tools().await`（可能阻塞数秒），阻塞所有并发 MCP 操作。

**修改**：
1. 确认 `McpClient` 不 derive Clone（mcp.rs:1119 已确认 `pub struct McpClient` 无 Clone）
2. 将 `state.mcp_clients` 类型改为 `Vec<Arc<McpClient>>`（需 grep 所有引用点同步修改）
3. 函数内 `let clients = state.mcp_clients.lock().await.clone()`（clone Arc，廉价）后立即 drop 锁
4. 再迭代 `list_tools()` 做 health check
5. `install_mcp_skill` push 处用 `Arc::new(client)`

**风险点**：若 `list_tools` 签名为 `&mut self`，需调整为 `&self` 或用内部可变性（`Mutex`）。需先 grep 确认。

**验证**：`cargo clippy --workspace --all-targets -- -D warnings` + 并发 MCP 操作验证不阻塞

***

## 收尾

1. **版本号 bump**：11 个文件统一 0.1.13-alpha → 0.1.14-alpha
   - `Cargo.toml`（workspace root + 8 个 crate）
   - `gui/package.json`
   - `gui/src-tauri/Cargo.toml`
   - `gui/src-tauri/tauri.conf.json`

2. **最终双绿验证**：
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `npx tsc --noEmit`（gui 目录）
   - `cargo test --workspace`

3. **CHANGELOG.md** 追加 0.1.14-alpha 变更记录

4. **Git 提交 + 推送 Gitee**：
   - `git add` 相关文件
   - commit message: `feat: 综合优化 - 安全加固/UX/功能/健壮性 (0.1.14-alpha)`
   - `git push`

5. **Tauri 安装包构建**（后台）：`npm run tauri build` 完成后通知用户 MSI/NSIS 路径

***

## 执行顺序与依赖

```
1.3 resolve_path          （独立）
1.4 CLI permission_rules  （独立）
1.5 install_skill scope   （独立）
─── 安全阶段验证点 ───
2.5 Editor 语言           （独立，最小改动先做）
2.1 ErrorBoundary         （独立）
2.4 智能滚动              （独立）
2.6 错误 toast            （独立）
2.2 会话同步              （需确认 new_session/resume_session 命令）
2.3 斜杠补全              （依赖 slash_commands_list 已存在）
─── UX 阶段验证点 ───
3.3 MCP 真实状态          （独立，复用 get_mcp_server_status）
3.4 模型列表              （独立）
3.2 Hooks UI              （新增 Tauri 命令 + 前端）
3.1 Git 面板              （新增 4 Tauri 命令 + 前端组件 + Layout）
─── 功能阶段验证点 ───
4.1 force_compact_context （改签名 + 调用方）
4.2 Token 预算            （依赖 4.1）
4.3 MCP 锁释放            （类型变更传播，最大改动面）
─── 健壮性阶段验证点 ───
收尾：版本 bump + CHANGELOG + clippy/tsc/test + commit + push + tauri build
```

## 风险与注意事项

1. **4.3 McpClient Arc 改造**：涉及 `state.mcp_clients` 类型变更传播，需 grep 所有引用点；若 `list_tools` 为 `&mut self` 需调整签名。本项是最大改动面，放最后。
2. **2.2 会话 id 一致性**：前端原用 `Date.now()`，改后需保证所有 `activeSessionId`/`runningSessionIdRef` 引用使用后端 id，避免会话切换错乱。
3. **1.3 canonicalize 语义**：不存在路径会失败（新建文件场景），需 fallback 到 lexical 校验 + warn。
4. **4.1 签名变更传播**：`force_compact_context` 返回 `()` → `CoreResult<()>`，所有调用方需处理 Err。
5. **3.1 Git 命令安全**：`git_commit` 接收 `files` 和 `message`，需对 message 做基本转义防止命令注入（用 `Command::arg` 不走 shell 已安全）。
