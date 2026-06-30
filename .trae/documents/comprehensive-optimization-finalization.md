# 综合优化收尾执行计划（0.1.13 → 0.1.14）

## Context

延续 `comprehensive-optimization-continuation.md` 的 4 阶段 18 项计划。阶段一（1.3-1.5 安全加固）、阶段二（2.1-2.6 UX）、阶段三（3.1-3.4 功能补齐）的代码实施均已完成，但**阶段三验证尚未执行**。本计划续接剩余工作：阶段三验证 → 阶段四后端健壮性（4.1-4.3）→ 收尾（版本 bump + CHANGELOG + 验证 + 提交 + Tauri 构建）。

**当前版本**：0.1.13-alpha（11 个配置文件 + README 3 处 + tauri.conf.json 带 `-alpha` 不一致）
**目标版本**：0.1.14-alpha

***

## 基于探索的关键事实与计划调整

### 4.1 调整：`compact_pipeline` 不会返回 Err
- 原计划：「`compact_pipeline` 失败时执行硬截断」
- **事实**：`compact_pipeline` 返回 `PipelineCompactionResult`（结构体，非 Result 类型），本身无 Err 通道
- **调整**：`force_compact_context` 改为返回 `CoreResult<()>`，在 `compact_pipeline` 执行后检查 token 是否仍超限，超限则硬截断保留最近 20 条；硬截断后仍超限则返回 `Err(CoreError::ContextError(...))`

### 4.2 路径确认：通过 `builder().budget()` 访问
- **事实**：`ContextManager::budget()` 不存在，但 `ContextManager::builder()` 存在（返回 `&PromptBuilder`），`PromptBuilder::budget()` 存在（返回 `&TokenBudget`），`TokenBudget.total_capacity` 为 `pub` 字段
- **实现**：在循环开头用 `self.context.token_usage()` 和 `self.context.builder().budget().total_capacity` 比较
- **可选优化**：在 `ContextManager` 新增 `pub fn budget(&self) -> &TokenBudget { self.builder.budget() }` 委派访问器（更简洁，但非必需）

### 4.3 方案调整：`Vec<Arc<Mutex<McpClient>>>`
- 原计划：「`state.mcp_clients` 类型改为 `Vec<Arc<McpClient>>`」
- **事实**：`McpClient` 几乎所有方法（`list_tools`/`call_tool`/`start`/`stop`/`set_server_name` 等）都是 `&mut self`，`Arc<McpClient>` 无法直接调用 `&mut self` 方法
- **调整**：类型改为 `Vec<Arc<Mutex<McpClient>>>`，全局 Vec 锁只短暂持有用于 push/remove/iterate 名称，每个 client 的锁单独持有用于调用 `&mut self` 方法
- **改动面**：3 个持有点（`AppState`、`ToolExecutor`、`AgentLoop`）+ CLI `load_mcp_clients` + GUI 4 个命令（`get_mcp_server_status`、`install_mcp_skill`、`reload_mcp_servers`、`uninstall_mcp_server`）

***

## 执行步骤

### 步骤 0：阶段三验证（先做）

**目的**：确认阶段三 7 个 Tauri 命令 + GitPanel.tsx 实施无误。

**命令**：
```powershell
# 前端类型检查
cd e:\develop\cncoder\gui; npx tsc --noEmit
# Rust 后端检查
cd e:\develop\cncoder; cargo clippy --workspace --all-targets -- -D warnings
```

**通过标准**：tsc 0 错误，clippy 0 警告。若有错误则修复后再进入步骤 1。

***

### 步骤 1：4.1 `force_compact_context` 错误处理

**文件**：`e:\develop\cncoder\crates\cncoder-core\src\agent.rs`

**1.1 修改函数签名与逻辑**（第 4015-4035 行）：

将 `async fn force_compact_context(&mut self)` 改为 `async fn force_compact_context(&mut self) -> CoreResult<()>`，函数末尾返回 `Ok(())`。

在 `compact_pipeline` 执行后（第 4020 行之后），追加超限兜底检查：

```rust
// 压缩后仍超限 → 硬截断保留最近 20 条
let total_capacity = self.context.builder().budget().total_capacity;
let after_tokens = self.context.token_usage();
if after_tokens > total_capacity {
    warn!(
        "压缩后 token {} 仍超硬上限 {}，执行硬截断保留最近 20 条",
        after_tokens, total_capacity
    );
    let cutoff = self.messages.len().saturating_sub(20);
    if cutoff > 0 {
        self.messages.drain(0..cutoff);
        self.context.rebuild_usage_from_messages(&self.messages);
    }
    let final_tokens = self.context.token_usage();
    if final_tokens > total_capacity {
        return Err(CoreError::ContextError(format!(
            "强制压缩后 token {} 仍超过硬上限 {}，无法继续",
            final_tokens, total_capacity
        )));
    }
}
Ok(())
```

**注意**：`warn!` 日志块中的 `after_tokens` 变量名与原日志（第 4023 行）冲突，需重命名其中一个，或将原日志块调整到新逻辑之前。

**1.2 修改调用方**（第 1762 行）：

```rust
// 替换前
self.force_compact_context().await;
// 替换后
if let Err(e) = self.force_compact_context().await {
    warn!("force_compact_context 失败: {}，终止推理循环", e);
    break;
}
```

**验证**：`cargo clippy -p cncoder-core -- -D warnings` + `cargo test -p cncoder-core`

***

### 步骤 2：4.2 Token 预算硬上限

**文件**：`e:\develop\cncoder\crates\cncoder-core\src\agent.rs`

**2.1 新增 `ContextManager::budget()` 委派访问器**（可选但推荐）：

文件：`e:\develop\cncoder\crates\cncoder-core\src\context.rs`，在 `impl ContextManager` 块内（`token_usage` 方法附近，第 1232 行之后）追加：

```rust
/// 获取 Token 预算引用
pub fn budget(&self) -> &TokenBudget {
    self.builder.budget()
}
```

**2.2 在 Agent 主循环开头追加预算检查**（第 1696-1697 行之间）：

```rust
for i in 0..self.config.max_iterations {
    // Token 预算硬上限检查
    let current_tokens = self.context.token_usage();
    let total_capacity = self.context.budget().total_capacity;
    if current_tokens > total_capacity {
        warn!(
            "Token 使用量 {} 超过硬上限 {}，尝试强制压缩",
            current_tokens, total_capacity
        );
        if let Err(e) = self.force_compact_context().await {
            warn!("force_compact_context 失败: {}，终止循环", e);
            break;
        }
        let after_tokens = self.context.token_usage();
        if after_tokens > total_capacity {
            warn!(
                "压缩后仍超限 {} > {}，终止循环",
                after_tokens, total_capacity
            );
            break;
        }
    }

    self.state.iteration = i + 1;
    // ... 原有循环体
```

**验证**：`cargo clippy -p cncoder-core -- -D warnings` + `cargo test -p cncoder-core`

***

### 步骤 3：4.3 MCP 锁释放（`Vec<Arc<Mutex<McpClient>>>` 改造）

**改动面最大，按文件顺序执行**。

#### 3.1 `crates/cncoder-tools/src/executor.rs`（ToolExecutor）

**字段定义**（第 96 行）：
```rust
// 替换前
mcp_clients: Option<Arc<Mutex<Vec<McpClient>>>>,
// 替换后
mcp_clients: Option<Arc<Mutex<Vec<Arc<Mutex<McpClient>>>>>>,
```

**初始化**（第 139 行）：保持 `mcp_clients: None,` 不变。

**`set_mcp_clients` 签名**（第 211 行）：
```rust
// 替换前
pub fn set_mcp_clients(&mut self, clients: Arc<Mutex<Vec<McpClient>>>) {
// 替换后
pub fn set_mcp_clients(&mut self, clients: Arc<Mutex<Vec<Arc<Mutex<McpClient>>>>>) {
```

**`mcp_clients()` 访问器**（第 216 行）：
```rust
// 替换前
pub fn mcp_clients(&self) -> Option<&Arc<Mutex<Vec<McpClient>>>> {
// 替换后
pub fn mcp_clients(&self) -> Option<&Arc<Mutex<Vec<Arc<Mutex<McpClient>>>>>> {
```

**`execute_mcp_tool` 使用点**（第 729 行附近）：
```rust
// 替换前（持锁调用 call_tool）
if let Some(clients) = &self.mcp_clients {
    let mut clients = clients.lock().await;
    for client in clients.iter_mut() {
        if client.server_name() == server_name {
            return client.call_tool(tool_name, arguments).await.map(...);
        }
    }
}

// 替换后（短暂持锁找到目标 Arc，释放锁后单独 lock 目标 client）
if let Some(clients_arc) = &self.mcp_clients {
    let target_client_arc = {
        let clients = clients_arc.lock().await;
        clients.iter().find(|c| c.try_lock().map(|_| true).unwrap_or(false))
            .cloned()
    };
    // 注意：上面的 try_lock 逻辑不正确，应改为先匹配名称
};
```

**正确的 `execute_mcp_tool` 改法**（先匹配 server_name 再 clone Arc）：
```rust
if let Some(clients_arc) = &self.mcp_clients {
    // 短暂持锁：找到目标 client 的 Arc 副本
    let target_arc = {
        let clients = clients_arc.lock().await;
        clients.iter()
            .find(|c| {
                // 用 try_lock 读取 server_name（不阻塞）
                c.try_lock().map(|g| g.server_name() == server_name).unwrap_or(false)
            })
            .cloned()
    };
    if let Some(client_arc) = target_arc {
        let mut client = client_arc.lock().await;
        return client.call_tool(tool_name, arguments).await.map(...);
    }
}
```

**注意**：`server_name()` 是 `&self` 方法，但 `Arc<Mutex<McpClient>>` 需要先 lock 才能 `&self`。`try_lock` 用于快速匹配不阻塞，匹配失败（锁被占用）时跳过该 client。但更稳妥的写法是先 lock 所有 client 读取名称（短暂），找到目标后再单独 lock 调用方法。考虑到 MCP 客户端数量通常很少（<10），可以接受：

```rust
if let Some(clients_arc) = &self.mcp_clients {
    let target_arc = {
        let clients = clients_arc.lock().await;
        // 逐个 lock 读取 server_name（短暂，避免长持有）
        clients.iter()
            .find_map(|c| {
                let guard = c.try_lock().ok()?;
                if guard.server_name() == server_name {
                    drop(guard);
                    Some(c.clone())
                } else {
                    None
                }
            })
    };
    if let Some(client_arc) = target_arc {
        let mut client = client_arc.lock().await;
        return client.call_tool(tool_name, arguments).await.map(...);
    }
}
```

**`execute_list_mcp_servers` 使用点**（第 1202 行附近）：类似改造，短暂持锁 clone Arc 列表后释放锁，再逐个 lock 调用 `list_tools()`。

#### 3.2 `crates/cncoder-core/src/agent.rs`（AgentLoop）

**字段定义**（第 1036 行）：
```rust
// 替换前
mcp_clients: Option<Arc<tokio::sync::Mutex<Vec<McpClient>>>>,
// 替换后
mcp_clients: Option<Arc<tokio::sync::Mutex<Vec<Arc<tokio::sync::Mutex<McpClient>>>>>>,
```

**初始化**（第 1177 行）：保持 `mcp_clients: None,` 不变。

**`set_mcp_clients` 方法**（第 1472 行）：接受 `Vec<McpClient>` 的版本，需要把每个 `McpClient` 包成 `Arc<Mutex<McpClient>>`：
```rust
pub async fn set_mcp_clients(&mut self, clients: Vec<McpClient>) {
    let wrapped: Vec<Arc<tokio::sync::Mutex<McpClient>>> = clients
        .into_iter()
        .map(|c| Arc::new(tokio::sync::Mutex::new(c)))
        .collect();
    let shared = Arc::new(tokio::sync::Mutex::new(wrapped));
    self.mcp_clients = Some(shared.clone());
    if let Some(exec) = &mut self.executor {
        exec.set_mcp_clients(shared);
    }
}
```

**`set_mcp_clients_shared` 方法**（第 1497 行）：签名同步改为 `Arc<Mutex<Vec<Arc<Mutex<McpClient>>>>>`。

**工具定义收集使用点**（第 1534 行附近）：短暂持锁 clone Arc 列表，释放锁后逐个 lock 调用 `list_tools()`：
```rust
if let Some(ref mcp_clients) = self.mcp_clients {
    let client_arcs: Vec<Arc<tokio::sync::Mutex<McpClient>>> = {
        let clients = mcp_clients.lock().await;
        clients.iter().cloned().collect()
    };
    for client_arc in client_arcs {
        let mut client = client_arc.lock().await;
        match client.list_tools().await {
            Ok(tools) => { ... }
            Err(e) => { ... }
        }
    }
}
```

**MCP 工具调用使用点**（第 4788 行附近）：同 `execute_mcp_tool` 改法，先匹配 server_name 再单独 lock 调用 `call_tool`。

#### 3.3 `crates/cncoder-cli/src/main.rs`（CLI）

**`load_mcp_clients`**（第 539 行）：构造 `Vec<McpClient>` 后调用 `set_mcp_clients`，**无需修改**（`set_mcp_clients` 内部会包装 Arc）。

**第 3043 行**：`let mcp_clients = session.executor.mcp_clients();` —— 访问器返回类型已变，但调用方若只是传递或 `Option` 判断则无需修改。需 grep 确认 `mcp_clients` 变量的后续使用，若直接 `lock().await` 后 `iter_mut()` 则需改造。

#### 3.4 `gui/src-tauri/src/lib.rs`（GUI 4 个命令）

**AppState 字段**（第 376 行）：
```rust
// 替换前
pub mcp_clients: Arc<Mutex<Vec<McpClient>>>,
// 替换后
pub mcp_clients: Arc<Mutex<Vec<Arc<Mutex<McpClient>>>>>,
```

**初始化**（第 473 行）：
```rust
// 替换前
let mcp_clients: Arc<Mutex<Vec<McpClient>>> = Arc::new(Mutex::new(Vec::new()));
// 替换后
let mcp_clients: Arc<Mutex<Vec<Arc<Mutex<McpClient>>>>> = Arc::new(Mutex::new(Vec::new()));
```

**`get_mcp_server_status`**（第 3310-3346 行）：核心改造，短暂持锁 clone Arc 列表后释放锁：
```rust
async fn get_mcp_server_status(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<McpServerStatus>, String> {
    // 短暂持锁：clone 所有 client 的 Arc 副本
    let client_arcs: Vec<Arc<Mutex<McpClient>>> = {
        let clients = state.mcp_clients.lock().await;
        clients.iter().cloned().collect()
    };
    // 锁已释放，逐个 lock 调用 list_tools（不阻塞其他 MCP 操作）

    let mut statuses = Vec::new();
    for client_arc in client_arcs {
        let transport = {
            let client = client_arc.lock().await;
            client.transport_type().to_string()
        };
        let name = {
            let client = client_arc.lock().await;
            client.server_name().to_string()
        };
        // 注意：上面两次 lock 可合并为一次

        let start = std::time::Instant::now();
        let mut client = client_arc.lock().await;
        match client.list_tools().await {
            Ok(tools) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                statuses.push(McpServerStatus {
                    name,
                    connected: true,
                    tool_count: tools.len(),
                    transport,
                    latency_ms: Some(latency_ms),
                });
            }
            Err(e) => {
                statuses.push(McpServerStatus {
                    name,
                    connected: false,
                    tool_count: 0,
                    transport,
                    latency_ms: None,
                });
                tracing::warn!("MCP 服务器 '{}' 健康检查失败: {}", name, e);
            }
        }
    }

    Ok(statuses)
}
```

**`install_mcp_skill` push 点**（第 3422-3426 行）：
```rust
// 替换前
{
    let mut clients = state.mcp_clients.lock().await;
    clients.push(client);
}
// 替换后
{
    let mut clients = state.mcp_clients.lock().await;
    clients.push(Arc::new(Mutex::new(client)));
}
```

**`reload_mcp_servers`**（第 3447-3478 行）：`clients.pop()` 返回 `Option<Arc<Mutex<McpClient>>>`，需 lock 后调用 `stop()`：
```rust
while let Some(client_arc) = clients.pop() {
    let mut client = client_arc.lock().await;
    if let Err(e) = client.stop().await {
        tracing::warn!("停止 MCP 客户端失败: {}", e);
    }
}
```
名称收集改为：
```rust
let server_names: Vec<String> = clients
    .iter()
    .filter_map(|c| c.try_lock().ok().map(|g| g.server_name().to_string()))
    .collect();
```

**`uninstall_mcp_server`**（第 3484-3516 行）：`clients.remove(i)` 返回 `Arc<Mutex<McpClient>>`，需 lock 后调用 `stop()`；名称匹配用 `try_lock`：
```rust
while i < clients.len() {
    let name_match = {
        let guard = clients[i].try_lock();
        guard.map(|g| g.server_name() == name).unwrap_or(false)
    };
    if name_match {
        let client_arc = clients.remove(i);
        let mut client = client_arc.lock().await;
        if let Err(e) = client.stop().await {
            tracing::warn!("停止 MCP 客户端 '{}' 失败: {}", name, e);
        }
        removed = true;
        break;
    } else {
        i += 1;
    }
}
```

**注意**：`try_lock` 在名称匹配时可能因锁被占用而误判。更稳妥的做法是用 `lock().await`（短暂等待），但这又回到持锁问题。折中：先 `lock().await` 收集所有 `(index, name)` 对（短暂持锁），找到目标 index 后 `remove` 再单独 lock 调用 `stop()`。

**3.5 验证**：
```powershell
cd e:\develop\cncoder; cargo clippy --workspace --all-targets -- -D warnings
cd e:\develop\cncoder; cargo test --workspace
```

**风险**：改动面大，需特别关注 `Arc` 与 `Mutex` 的嵌套层级，以及 `try_lock` vs `lock().await` 的选择。若编译错误过多，可先注释掉非关键路径（如 `reload_mcp_servers` 的 `stop()` 调用）逐步推进。

***

### 步骤 4：收尾

#### 4.1 版本号 bump（0.1.13-alpha → 0.1.14-alpha）

**11 个文件**：
- `Cargo.toml`（根 workspace，第 5 行注释）
- `crates/cncoder-core/Cargo.toml:3`
- `crates/cncoder-models/Cargo.toml:3`
- `crates/cncoder-tools/Cargo.toml:3`
- `crates/cncoder-sandbox/Cargo.toml:3`
- `crates/cncoder-plugins/Cargo.toml:3`
- `crates/cncoder-cli/Cargo.toml:3`
- `crates/cncoder-server/Cargo.toml:3`
- `gui/package.json:3`
- `gui/src-tauri/Cargo.toml:3`
- `gui/src-tauri/tauri.conf.json:4`（当前 `0.1.13`，改为 `0.1.14`）

**README.md 3 处**：
- `README.md:9` 版本徽章
- `README.md:130` 质量指标标题
- `README.md:136` 版本一致性描述

**注意**：taori.conf.json 历来不带 `-alpha` 后缀，保持现状只改数字部分。

#### 4.2 CHANGELOG.md

在文件顶部（第 5 行 `## [0.1.13-alpha]` 之前）追加：

```markdown
## [0.1.14-alpha] - 2026-06-30

### 安全加固
- `resolve_path` 新增 canonicalize 符号链接二次校验，防止工作目录内指向外部的符号链接绕过
- CLI `permission_rules` 的 9 处 RwLock 改用 `unwrap_or_else(|e| e.into_inner())` 容错中毒锁
- `install_skill_from_marketplace` 的 `scope` 参数新增路径遍历/绝对路径/空字节校验

### UX 改进
- 新增 React ErrorBoundary 包裹 Layout，防止未捕获错误白屏
- ChatPanel 会话状态同步：`handleNewSession` 改用后端 `new_session` 返回的 id，`loadSession` 调用 `resume_session`
- 斜杠命令自动补全：输入 `/` 触发下拉列表，支持 ↑↓/Tab/Enter/Esc 键盘导航
- 智能自动滚动：用户上滑查看历史时不再被强行拉回底部
- Editor 语言检测修复：`tsx` → `typescriptreact`，`jsx` → `javascriptreact`
- Settings 与 useAgent 错误反馈补充 toast 通知

### 功能补齐
- 新增 Git 面板（`git_status`/`git_diff`/`git_commit`/`git_branch` 4 个 Tauri 命令 + GitPanel.tsx 组件）
- 新增 Hooks 管理 UI（`list_hooks`/`save_hooks` 命令 + Settings Hooks 标签页，支持 13 个 HookEvent）
- MCP 服务器状态显示改用 `get_mcp_server_status` 真实数据（tool_count/connected/latency_ms）
- ChatPanel 模型选择改为动态加载（`list_available_models` 命令）

### 后端健壮性
- `force_compact_context` 签名改为 `CoreResult<()>`，压缩后仍超限时硬截断保留最近 20 条，硬截断后仍超限返回 Err
- Agent 主循环开头新增 Token 预算硬上限检查，超限时触发强制压缩，压缩失败则终止循环
- `ContextManager` 新增 `budget()` 委派访问器
- MCP 客户端类型改为 `Vec<Arc<Mutex<McpClient>>>`，`get_mcp_server_status` 不再持锁调用 `list_tools`，消除并发阻塞
```

#### 4.3 最终双绿验证

```powershell
cd e:\develop\cncoder; cargo clippy --workspace --all-targets -- -D warnings
cd e:\develop\cncoder; cargo test --workspace
cd e:\develop\cncoder\gui; npx tsc --noEmit
```

**通过标准**：clippy 0 警告，test 全通过，tsc 0 错误。

#### 4.4 Git 提交 + 推送 Gitee

```powershell
cd e:\develop\cncoder
git status
git add -A
git commit -m "feat: 综合优化收尾 - 健壮性加固 (0.1.14-alpha)

- force_compact_context 错误处理与硬截断兜底
- Agent 循环 Token 预算硬上限检查
- MCP 客户端 Arc<Mutex> 改造消除并发阻塞
- 版本号统一 bump 至 0.1.14-alpha"
git push
```

#### 4.5 Tauri 安装包构建（后台）

```powershell
cd e:\develop\cncoder\gui; npm run tauri build
```

完成后通知用户 MSI/NSIS 安装包路径。

***

## 执行顺序与依赖

```
步骤 0  阶段三验证（tsc + clippy）─── 必须先过
   │
步骤 1  4.1 force_compact_context（改签名 + 调用方）
   │
步骤 2  4.2 Token 预算硬上限（依赖 4.1 的签名变更）
   │
步骤 3  4.3 MCP 锁释放（独立，最大改动面）
   │
步骤 4  收尾（版本 bump + CHANGELOG + 验证 + 提交 + Tauri 构建）
```

## 风险与注意事项

1. **4.3 改动面最大**：涉及 5 个文件、3 个结构体字段类型变更、6+ 处使用点改造。若编译错误过多，优先保证 `get_mcp_server_status` 改造成功（这是核心痛点），其他使用点可保留持锁调用（功能不变，仅并发性降低）。
2. **4.1 变量名冲突**：原 `warn!` 日志块已有 `after_tokens`，新增逻辑需重命名或调整顺序。
3. **4.2 循环开头检查**：需确认 `self.context` 在循环内可变借用（`force_compact_context` 需 `&mut self`），可能与循环体内已有的 `&mut self` 调用冲突。若有借用错误，需重构循环体或提前获取 `total_capacity`。
4. **版本号一致性**：tauri.conf.json 不带 `-alpha`，保持现状；README.md 的 3 处文档需同步更新。
5. **`try_lock` vs `lock().await`**：名称匹配时 `try_lock` 可能误判（锁被占用时返回 `WouldBlock`）。折中方案：用 `lock().await` 短暂等待，但仅在名称收集阶段（不调用网络 IO），可接受。
