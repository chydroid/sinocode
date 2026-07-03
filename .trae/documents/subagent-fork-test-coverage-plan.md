# Subagent Fork 真实进程隔离 + 前端测试覆盖 + SessionHistory 字段补齐

## Context

当前项目 v0.1.16 三项已知缺口影响生产可用性：
1. `SubagentExecutionMode::Fork` 自首次实现起即静默降级为 Inline（`subagent.rs:667-678` 仅打日志后调 `run_agent_loop_inline`），无真正进程隔离
2. 前端测试仅 9 个（覆盖 a11y + Toast），1343 个模块中关键组件 ChatPanel/Settings/SessionHistory 零覆盖；mock 基础设施薄弱（`setup.ts` 仅 1 行）
3. `get_session` 返回的 messages 缺 `timestamp`/`model`/`tokensUsed` 字段（lib.rs:2247-2255），与前端 `SessionMessage` 类型声明不一致

目标：完整实现 Fork 进程隔离、前端测试覆盖提升至 ≥30 个用例、补齐字段映射，并完成版本 bump/README/CHANGELOG/记忆更新/打包/Gitee 推送。

## 阶段 0：共享逻辑抽取（三项并行起点）

### 0A Fork 前置 — provider 工厂
- 新建 `crates/cncoder-cli/src/provider_factory.rs`，导出 `pub fn build_provider_and_executor(cfg: &CnCoderConfig) -> anyhow::Result<(Arc<dyn ModelProvider>, Arc<ToolExecutor>)>`
- `crates/cncoder-cli/src/main.rs` 改为调用该工厂，保证现有行为不变

### 0B 前端测试前置 — 纯函数抽取
- 新建 `gui/src/utils/chatTransformers.ts`：迁移 ChatPanel.tsx 的 `ChatDisplayItem` 类型 + `getItemId`/`displayItemsFromMessages`/`rebuildDisplayItemsFromEvents`/`appendEvents` 四个纯函数并 `export`
- 新建 `gui/src/utils/settingsParsers.ts`：迁移 `parseOutputStyle`
- `SessionHistory.tsx` 的 `formatDate`/`extractUsedModel` 加 `export`
- ChatPanel/Settings/SessionHistory 改为 import，行为不变

### 0C SessionHistory 前置 — 抽出映射函数
- `gui/src-tauri/src/lib.rs` 把 `get_session` 内的 messages 映射抽成 `fn map_session_messages(data: &SessionData) -> Vec<serde_json::Value>`

## 阶段 1A：Fork 模式真实进程隔离（P0）

### 步骤 1 扩展 process_tree
- `crates/cncoder-tools/src/process_tree.rs` 的 `ProcessTreeChild` 增加：
  - `pub fn stdin(&mut self) -> Option<tokio::process::ChildStdin>`
  - `pub fn terminate_tree(&mut self)`：Windows 调 `self._job.terminate(1)` + `self.child.start_kill()`；Unix 调 `self.child.start_kill()`
- `spawn_with_process_tree` 保持不变（调用者仍可配置 stdin）

### 步骤 2 worker 子命令
- `crates/cncoder-cli/src/main.rs` 的 `Commands` 枚举（L153）增加 `SubagentWorker { config: PathBuf, task: String }`（隐藏子命令，help 标注内部使用）
- 新建 `crates/cncoder-cli/src/subagent_worker.rs`：
  - `pub async fn run_worker(config_path: PathBuf, task: String) -> anyhow::Result<()>`
  - 从 config_path 读取 `SubagentConfig` JSON（避免 stdin 传 cancellation_token 等 `#[serde(skip)]` 字段）
  - 用 `provider_factory::build_provider_and_executor` 从 `~/.cncoder/config.toml` 构建 provider/executor
  - `let mut cfg = config; cfg.execution_mode = SubagentExecutionMode::Inline;`（强制 Inline 防递归）
  - `SubagentManager::new(provider, executor).execute(cfg, task).await`
  - 把 `SubagentResult` 序列化为 JSON 写 stdout 末行；过程日志走 stderr
  - Err → 写 stderr 后 `std::process::exit(1)`

### 步骤 3 父进程 fork 实现
- `crates/cncoder-core/src/subagent.rs`：
  - `SubagentManager` 增加 `worker_command: Option<PathBuf>` 字段；`new` 留 None，新增 `pub fn with_worker_command(mut self, path: PathBuf) -> Self`
  - `run_agent_loop` Fork 分支改为调 `self.run_agent_loop_fork(id, config, task).await`
  - 新增 `async fn run_agent_loop_fork(&self, id, config, task) -> CoreResult<(String, usize, usize)>`：
    - 临时文件写 `SubagentConfig` JSON（含 cancellation_token 用 `#[serde(skip)]` 不会序列化，worker 端 default 新建）
    - `let worker_path = self.worker_command.clone().unwrap_or_else(|| std::env::current_exe().unwrap());`
    - `let mut cmd = tokio::process::Command::new(worker_path); cmd.arg("subagent-worker").arg(config_path).arg(&task).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());`
    - `let mut child = spawn_with_process_tree(&mut cmd)?;`
    - `tokio::select! { r = child.wait_with_output() => 解析 stdout 末行为 SubagentResult, _ = config.cancellation_token.cancelled() => { child.terminate_tree(); return Err(取消) } }`
    - 超时：外层 `tokio::time::timeout(config.timeout_secs, ...)`，超时调 `child.terminate_tree()`
    - 非 zero 退出 → Err(stderr 文本)
    - 清理临时文件

### 步骤 4 测试
- 新建 `crates/cncoder-core/tests/subagent_fork_test.rs`：
  - 成功用例：Fork 模式执行简单 task，断言 `success && output 非空`
  - 超时用例：`timeout_secs=1` + 长任务，断言 ~1.5s 返回 error
  - 取消用例：启动即 `cancel_token.cancel()`，断言返回 error 且无孤儿进程
- 用 `env!("CARGO_BIN_EXE_cncoder")` 定位 worker 可执行文件

### 风险与回退
- worker 找不到 cncoder.exe → `worker_command` 可显式注入
- Windows Job Object 嵌套限制 → 测试用独立进程验证
- provider_config 无法序列化 → worker 自行从 `~/.cncoder/config.toml` 加载

## 阶段 1B：前端测试覆盖提升（P1）

### 步骤 1 强化 setup
- `gui/src/test/setup.ts` 增加：
  - `vi.mock("@tauri-apps/api/core")`：`invoke: vi.fn().mockResolvedValue(undefined)`
  - `vi.mock("@tauri-apps/api/event")`：`listen: vi.fn().mockResolvedValue(() => Promise.resolve())`
  - 导出 `renderWithProviders(ui, { theme, config })` 工具

### 步骤 2 新增测试
- `gui/src/utils/chatTransformers.test.ts`：≥10 用例（空 messages/单 user/单 assistant/tool_call 配对/approval/error/token 累积/appendEvents 增量/call_id 缺失回退/index 稳定性）
- `gui/src/utils/settingsParsers.test.ts`：覆盖 Default/Explanatory/Learning/Custom 正则/Custom fallback/空串
- `gui/src/components/SessionHistory.test.tsx`：SessionPreview 四状态（null/loading/error/正常）+ formatDate + extractUsedModel
- 扩展 `gui/src/components/Toast.test.tsx` 至 ≥5：auto-dismiss/manual close/多 toast 堆叠/不同 variant
- 目标：测试总数 9 → ≥30

### 风险与回退
- Provider 上下文未公开 → renderWithProviders 内部构建最小 Provider 值
- Virtuoso 在 jsdom 需 mock → `vi.mock("react-virtuoso")` 替换为 div

## 阶段 1C：SessionHistory 字段补齐（P2）

- `gui/src-tauri/src/lib.rs` 的 `map_session_messages`：
  ```rust
  serde_json::json!({
      "role": msg.role,
      "content": msg.content,
      "toolCalls": msg.tool_calls,
      "toolCallId": msg.tool_call_id,
      "name": msg.name,
      "timestamp": data.updated_at.to_rfc3339(),
      "model": data.model.clone(),
      "tokensUsed": null,
  })
  ```
- 新增 `#[cfg(test)] mod tests` 验证三字段存在且类型正确

## 阶段 2：质量门禁（收尾前置）

并行执行：
- `cargo test --workspace`
- `cargo clippy --workspace -- -D warnings`
- `cd gui && npx tsc --noEmit && npm run test`

任一失败回到对应阶段修复。

## 阶段 3：版本与发布

### 版本 bump 0.1.16 → 0.1.17（11 文件）
- `Cargo.toml`（根）
- `crates/{cncoder-core,cncoder-models,cncoder-tools,cncoder-sandbox,cncoder-plugins,cncoder-cli,cncoder-server}/Cargo.toml`
- `gui/package.json`
- `gui/src-tauri/Cargo.toml`
- `gui/src-tauri/tauri.conf.json`

### 文档更新
- `README.md`：标注 Fork 模式真实实现、前端测试覆盖提升
- `CHANGELOG.md`：本次变更

### 项目记忆更新
- `c:\Users\CHY\.trae-cn\memory\projects\-e-develop-cncoder\project_memory.md`：
  - 移除 "Fork process isolation mode in subagent.rs is currently degraded to Inline mode"
  - 移除 "Session preview in SessionHistory.tsx shows 'preview unavailable'"
  - 新增：worker 子命令路径 `cncoder subagent-worker`、IPC 协议（config 文件 + 命令行 task / stdout 末行 JSON）

### 打包
- `cd gui && npm run tauri build` 生成 MSI + NSIS

### Git
- 提交（多文件分阶段提交或单次大提交）
- 推送 Gitee

## 验证清单

- [ ] `cargo test --workspace` 全绿，含 3 个 fork 测试
- [ ] `cargo clippy --workspace -- -D warnings` 无警告
- [ ] `npx tsc --noEmit` 无错误
- [ ] `npm run test` ≥30 测试全过
- [ ] Fork 模式真实产生子进程，超时/取消后无孤儿 cncoder.exe
- [ ] 11 文件版本号一致为 0.1.17
- [ ] MSI + NSIS 产物生成
- [ ] Gitee 推送成功

## 依赖关系

```
0A ──> 1A ──┐
0B ──> 1B ──┼──> 阶段2 ──> 阶段3
0C ──> 1C ──┘
```

## 关键文件

- `e:\develop\cncoder\crates\cncoder-core\src\subagent.rs`（Fork 实现）
- `e:\develop\cncoder\crates\cncoder-tools\src\process_tree.rs`（扩展 stdin/terminate_tree）
- `e:\develop\cncoder\crates\cncoder-cli\src\main.rs`（worker 子命令）
- `e:\develop\cncoder\crates\cncoder-cli\src\subagent_worker.rs`（新建）
- `e:\develop\cncoder\crates\cncoder-cli\src\provider_factory.rs`（新建）
- `e:\develop\cncoder\gui\src\test\setup.ts`（mock 强化）
- `e:\develop\cncoder\gui\src\utils\chatTransformers.ts`（新建）
- `e:\develop\cncoder\gui\src\utils\settingsParsers.ts`（新建）
- `e:\develop\cncoder\gui\src-tauri\src\lib.rs`（map_session_messages）
- `e:\develop\cncoder\crates\cncoder-core\tests\subagent_fork_test.rs`（新建）
