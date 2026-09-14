# 命令权限审批机制：权限不足时不再硬失败，改为用户三选一

## Context（为什么做）

用户在执行 `run_command` 时，一旦命令"权限不足"，目前会**直接硬失败**并回传错误给模型，例如：

- `命令 'xxx' 不在白名单中...`（`allowed_commands` 白名单拦截）
- `危险命令被阻止: ...`（`is_dangerous_command` 拦截）

用户要求：任何"权限不足"的命令工具调用都必须走**用户审批对话框**，提供三选一：**拒绝 / 本次允许 / 始终允许**；选"始终允许"则把命令加入白名单并可后续管理。绝不能再出现"权限不足就直接执行失败"的情况。同时必须与 **设置 → 安全与沙箱** 各项设置深度绑定，把执行权限真正交给用户。

### 用户已拍板的决策
1. **真·破坏性命令**（`rm -rf /`、`format C:\`、删系统关键目录等）**保持硬性拦截、绝不弹窗**；只有"普通权限不足"的命令才走三选一对话框。
2. **始终允许** → 持久化到审批规则文件 `~/.cncoder/approval_rules.json`（复用现有 `add_persistent_rule`），并在设置页新增"已信任命令"列表可供查看/删除。
3. **本次允许** → 作用范围 = 当前会话内（复用现有 `trusted_tools` / `ApprovalDecision` 会话语义）。

## 现状根因（已勘察确认）

审批机制**大部分已存在且成熟**，只是有两条门禁在走到审批前就把命令硬拦了：

- **Agent 侧**：`cncoder-core/src/agent.rs` 有 `pending_permission_denied: Vec<(ToolCall,String)>`（L2614）+ `WaitingApproval` 状态 + `PermissionRequired` 事件（L14599）+ `ApprovedAll` 持久化逻辑（L8638-8660）。前端 `ChatPanel.tsx`（L1481-1550）已有"拒绝/允许/始终允许"三键对话框，经 `useAgent.submitApproval` → `invoke("submit_approval")`（`gui/src-tauri/src/lib.rs` L7545）。
- **执行器侧**：`cncoder-tools/src/executor.rs` **已对** `PermissionDecision::Ask` 和相关工具返回 `Err(ToolError::RequiresApproval)`（L840/L851），Agent 会把它收进 `pending_permission_denied` 弹窗。 **缺口**：`execute_run_command` 的**白名单**门（L8105-8132）和 `is_dangerous_command`（L8135）返回的是 `Ok(ToolExecutionResult::failure(...))`（普通失败，不含审批意图），所以直接硬失败、不弹窗。
- **沙箱侧**：`cncoder-sandbox/src/guard.rs` `guard_operation` 的硬检查 `check_operation` 一旦 `Denied` 就返回 `PermissionDenied`（L87-92），不走审批。

> 注：之前 9:26 那次 `$pdo->exec('USE csip_exam')` 被 `is_dangerous_command` 误杀的问题，上一轮已通过 `has_bare_call` 修复（见执行器 L7752-7898），真实危险命令仍需拦截。本轮**不改动**该逻辑，只解决"权限不足应弹窗"的问题。

## 方案

保留 `guard_operation` / `check_permission` 作为命令硬性裁决点，但把"命令级被拒"拆成两类：
- **破坏性命令** → 硬拦截（`SandboxError::PermissionDenied` / 执行器 `Ok(failure)`），绝不弹窗。
- **权限不足命令**（白名单外、strict 模式未知命令、`Ask` 规则）→ 汇入已有审批通道（`ToolError::RequiresApproval` → `pending_permission_denied` → `PermissionRequired` 对话框）。三键语义复用现有 `ApprovalDecision`（Approved / ApprovedAll / Rejected）。

### 1. `crates/cncoder-sandbox/src/error.rs`
在 `enum SandboxError`（L8）新增变体 `ApprovalRequired(String)`，与 `PermissionDenied(String)` 区分"可询问"与"硬拒"。两变体均携带原因字符串。

### 2. `crates/cncoder-sandbox/src/permission.rs`
- 新增 `pub fn is_destructive_command(&self, command:&str)->bool`：复用现有 `command_contains_pattern`，依次匹配 `DANGEROUS_PATTERNS`、`WINDOWS_DANGEROUS_COMMANDS`、`config.forbidden_commands`（L197/211/663 的现有列表）。这是"永久硬拒"的唯一分类器（不触碰 `has_bare_call`，避免回归）。
- 新增 `pub fn remove_persistent_rule(&mut self, pattern:&str)->bool` 与 `pub fn list_persistent_rules(&self)->Vec<PersistentApprovalRule>`（基于现有持久化 L511-583），供 GUI 管理列表使用。
- 保持 `check_command`（L624）顺序不变：危险/持久化规则/黑名单在前，白名单与 strict 在后，确保破坏性优先。

### 3. `crates/cncoder-sandbox/src/guard.rs` `guard_operation`（L66-190）
在步骤 2 的 `!check_result.is_allowed()` 拒绝分支（L71-94）内追加：
- 若 `is_destructive_command(request.target)` → 保持 `Err(SandboxError::PermissionDenied)`（硬拒）。
- 否则（权限不足）→ 返回 `Err(SandboxError::ApprovalRequired(reason))` 并提前 return。
- 非命令类操作（文件/网络等）行为完全不变，防回归。

### 4. `crates/cncoder-tools/src/executor.rs`
- `execute_run_command` 白名单门（L8105-8132）：**不再**返回 `Ok(ToolExecutionResult::failure(...))`，改为：
  - 若命令在 `allowed_commands` 或**会话级命令放行集**（新增）或持久化规则中 → 放行；
  - 否则返回 `Err(ToolError::RequiresApproval("命令不在白名单，请选择 拒绝/本次允许/始终允许"))`，使其进入既有弹窗流。
- `is_dangerous_command`（L8135）：**保持原样**（破坏性硬拒、防御性兜底），不做逻辑改动。
- `check_permission`（L521-614）：保持危险命令硬拒；白名单类改为返回可"Ask"的标记，供 Agent 分支处理。
- 新增 `session_allowed_commands: Arc<RwLock<HashSet<String>>>` 到 ToolContext：`本次允许`写这里（本会话放行），`始终允许`写回 `config.general.allowed_commands`（跨会话）。

### 5. `crates/cncoder-core/src/agent.rs`
- `check_sandbox_guard`（L3591）分支处理 `SandboxError::PermissionDenied`（硬拒，照旧）与 `SandboxError::ApprovalRequired`（加入 `pending_permission_denied`，触发 `PermissionRequired` 弹窗）。
- `ApprovedAll`（始终允许）分支（L8638-8660，及可选 doom 路径 L8440-8447）：在已有 `trusted_tools.insert` + `save_trusted_tools` 基础上，追加：调用 `guard.permissions_mut().add_persistent_rule(命令, "CommandExecute", 项目路径)`，并把命令同步写入 `config.general.allowed_commands` 并持久化（让执行器白名单门与沙箱都放行）。
- `Approved`（本次允许）分支：把**命令**写入 `session_allowed_commands`（而非仅工具名），使 Agent 审批后重执行命令时白名单门放行。
- 三处调用点 L13634 / L14106 / L16797：`ApprovalRequired` 一律走弹窗而非硬失败。

### 6. `crates/cncoder-server/src/main.rs`
在 `SandboxGuard::new` / 热重载重建处（L206、L564 / L280 附近）构造后补 `guard.permissions_mut().load_persistent_rules(project_root)`，确保重启后"始终允许"的规则生效。若 GUI 主流程在 `gui/src-tauri/src/lib.rs` 同样构造 guard，一并处理。

### 7. `gui/src-tauri/src/lib.rs`
- 新增 Tauri 命令 `get_approval_rules()`：经守卫读取持久化规则列表并返回前端；新增 `remove_approval_rule(pattern)`：调用 `guard.permissions_mut().remove_persistent_rule(pattern)` 并保存，同时从 `config.general.allowed_commands` 移除该项并持久化。
- `execute_tool`（L7504-7510）：硬性破坏性维持 `Err`；权限不足维持 `Err` 并提示改用 Agent 会话（独立执行路径无审批通道，主流程走 Agent，接受该限制）。

### 8. `gui/src/components/Settings.tsx`
在"安全与沙箱"`permission_mode` 区（约 L2870 之后）新增卡片"已信任命令（始终允许）"：
- 挂载/聚焦时 `invoke("get_approval_rules")` 列出 pattern+operation+时间；
- 每行"删除"按钮 `invoke("remove_approval_rule", {pattern})`，删除后刷新。
- 复用该文件既有 invoke/state 模式，无新依赖；文案进 `i18n/locales/zh-CN.ts` / `en.ts`。

### 9. 前端审批对话框（`ChatPanel.tsx`）
三键映射已正确（拒绝→`onApproval(false)`、本次允许→`onApproval(true)`、始终允许→`onApproval(true,true)`）。确认 `PermissionRequired` 事件同样进入该对话框组件（复用 `ApprovalRequired` 分支），无需改逻辑；若白名单弹窗缺少工具/命令展示字段，补充 `command` 展示。

## 关键复用点（不新建平行系统）
- 审批对话框与三键：`ChatPanel.tsx` L1481-1550；`useAgent.submitApproval` L624-631。
- 审批回传：Tauri `submit_approval` L7545 → `state.approval_tx` → Agent `WaitingApproval`。
- 会话放行：`runtime_overrides` + `trusted_tools`（`save_trusted_tools` L4456）。
- 持久化：`add_persistent_rule`/`save_persistent_rules`（permission.rs L511-583，写 `~/.cncoder/approval_rules.json`）。
- 错误路由：`ToolError::RequiresApproval`（executor.rs L839-844 已有使用先例）+ `pending_permission_denied`（agent.rs L2614，捕获点 L13903/L14442）。

## 依赖/顺序
先做 1-3（sandbox：错误变体 + 分类器 + guard 分支），再做 4-6（executor + agent + config 消费 + server 加载），随后 7-9（GUI 命令 + 设置列表 + 对话框确认）。测试贯穿每一步。

## 验证
1. **单元测试**：
   - `permission.rs`：`is_destructive_command` 命中/未命中；`remove/list_persistent_rule` 增删；危险命令优先于白名单。
   - `guard.rs`：`rm -rf /`/`format C:\` → `PermissionDenied`；白名单外普通命令 → `ApprovalRequired`。
   - `executor.rs`：白名单外命令返回 `RequiresApproval` 而非普通 failure；已授权命令放行。
   - `agent.rs`：`ApprovalRequired` 汇入 `pending_permission_denied` 触发 `PermissionRequired`；`ApprovedAll` 后 approval_rules.json 落盘 + `allowed_commands` 同步。
2. **手动冒烟（GUI）**：
   - 把某命令从未授权命令（配置 `allowed_commands`）触发三次选择：拒绝 → 命令不执行且有清晰提示；本次允许 → 同一会话再次执行自动放行；始终允许 → 重启后仍放行且"已信任命令"列表可见，可删除。
   - 发一条安全命令（如 `ls`）验证不被误弹窗；发一条破坏性命令（`rm -rf /`）验证仍硬拦截且不弹窗。
3. **回归**：`cargo test -p cncoder-tools --lib executor::`（290 例）全绿；`cncoder-sandbox`、`cncoder-core` 相关测试全绿；`gui` 前端 `pnpm test`（若存在）通过。