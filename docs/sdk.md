# 作为库嵌入 / SDK 现状

> 本文如实说明**当前能力边界**，避免集成方误以为存在已发布的稳定 SDK。

## 1. 现状（先说清楚）

- **没有**独立 SDK 包、没有 crates.io / npm 发布、没有 TS/Python 客户端库。
- 6 个 crate 导出 `lib.rs`，可做**源码级 Rust 集成**（workspace 内或 git 依赖）；
  `sinocode-cli` / `sinocode-server` / `sinocode-watchdog` 是 binary-only，无 lib。
- 内部 crate 版本固定 `1.0.0`，与产品版本（`Cargo.toml` 的 `1.0.x`）不是同一套，
  **API 不承诺 SemVer 稳定性**。若要跨语言/跨进程集成，优先用
  [rpc.md](rpc.md) 的 `--mode rpc` 或 HTTP 控制面，它们有明确的行协议与版本协商。

## 2. 公开的库 crate

| crate | 可复用的入口 |
|---|---|
| `sinocode-core` | `build_engine(EngineSpec)`、`AgentLoop`、上下文/会话/任务图、`Trajectory`；`AcceptanceSpec` / `set_acceptance_spec`（确定性验收判据：命令退出码 + 文件断言，在 Goal Gate 收尾前执行。不进入 `create_goal` 的模型可见 schema，也不随目标历史恢复，宿主需每轮显式注入） |
| `sinocode-models` | `ModelRouter`、`ModelProvider` trait、模型目录/定价/失败切换 |
| `sinocode-tools` | `ToolRegistry`、`ToolExecutor`、`ToolHandler`、`ToolContext`、`Tool` |
| `sinocode-sandbox` | `SandboxGuard`、权限与审计 |
| `sinocode-plugins` | `PluginRuntime`、`HookManager`、Skills/Hooks/Commands、一等扩展 SDK |
| `sinocode-evals` | `run_case` / `run_suite` / `EvalReport` / `offline_suite()` / `HarnessVariant`（离线评测框架；`EvalCase.harness` 给同一用例叠加插件包与进程内工具拒绝，做开/关 harness 的离线 A/B） |

## 3. 最小嵌入骨架（示意，非可直接编译的示例）

```rust
// 1) 工具层：建 registry，装配插件与扩展工具
let registry = Arc::new(ToolRegistry::default());
let media = sinocode_core::media_tools::MediaToolConfig::from_config(&config);
sinocode_core::media_tools::register_media_tools(
    &registry,
    media,
    PathBuf::from(project_root),
)?;
let plugin_runtime = PluginRuntime::new(project_root, true).await?;
let _ = plugin_runtime.register_sdk_extension_tools(&registry);
let executor = Arc::new(ToolExecutor::new(registry, tool_context));

// 2) 模型层：按配置建 router（内部含 provider map / failover）
let router = config.create_router(model, false)?;

// 3) 引擎层：唯一装配口，强制注入 router 与 hook_manager
let spec = EngineSpec::new(agent_config, provider, executor, router, hook_manager)
    .with_project_root(project_root)
    .with_session_id("embed-1");
let (mut agent, _mirror) = sinocode_core::build_engine(spec);
let result = agent.run(user_message).await?;
```

关键点：`EngineSpec::new` 的 `router` 与 `hook_manager` 是**必填参数**，
就是为了避免引擎归一前「忘记注入导致能力静默失效」的一类问题。

## 4. 一等扩展（进程内 Rust / WASM）

`sinocode-plugins::sdk::Extension` trait 支持：

- 分事件 typed hook（`pre_tool_use` / `post_tool_use` / `session_start` /
  `prepare_next_turn` 等），panic 按「工具路径 fail-closed、其它路径吞掉」处理；
- `tools()` 返回 `Vec<ToolHandlerRegistration>`（定义 + 执行体成对）。

工具**必须**经装配方接线才会进入模型可见清单：

```rust
let hook_manager = HookManager::new();
hook_manager.register_extension(Arc::new(MyExtension));
// 方式 A：直接在 HookManager 上接线
let _ = hook_manager.register_extension_tools(&registry);
// 方式 B：走 PluginRuntime 的同步入口（CLI / server / GUI 当前使用此方式）
let _ = plugin_runtime.register_sdk_extension_tools(&registry);
```

注册名统一为 `ext_<id>_<裸名>`，重复装配幂等并替换旧 handler；撞 builtin 名
由 registry 拒绝并记入 `ExtensionToolWiring::failures`（绝不覆盖内建工具）。

### 工具结果链式改写（`HookEvent::ToolResult`）

对标 Pi `tool_result` middleware：`PostToolUse` 是**只读** Observer（结果已落地），
`ToolResult` 则在结果写入会话消息、token 审计、事件总线与会话日志**之前**触发，
因此改写后的内容对模型、UI 与审计完全一致。

| 项 | 约定 |
|---|---|
| 触发点 | `finalize_tool_call`（GUI 主循环）、`process_tool_calls`（CLI 主循环）、`apply_async_completion`（后台回填），三处共用 `HookManager::fold_tool_result` |
| 顺序 | 一等扩展按注册序 → 同步 command/prompt/agent hook 按注册序；**后一个看到前一个改写后的结果** |
| 载荷 | `HookContext.tool_result` 是 `ToolExecutionResult` 的 JSON 视图，另附派生键 `is_error = !success` |
| 返回 | Command hook 输出 JSON `{"modified_result": {...}}`（别名 `result_patch` / `partialResult`）；一等扩展返回 `ExtensionHookOutcome::ModifiedInput`。两者都映射到 `HookResult::modified_input`，即「本事件的可改写载荷」 |
| 白名单 | 唯一权威源是 `hooks::TOOL_RESULT_PATCH_KEYS`，当前仅 `content` / `error` / `is_error`（同步改 `success`）/ `details`；工具身份、耗时、`structured_content`、图片、`terminate` 等一律不可改。实现与文档不得再维护第二份清单 |
| 拒绝语义 | `proceed=false` 只记日志不丢弃结果——工具副作用已经发生，Observer 事件无可拒绝的操作 |
| 开销 | `HookManager::tool_result_configured()` 预检，无 handler 时不做结果序列化 |

`HookEvent::ToolResult` 在一等扩展侧复用 `post_tool_use` typed 方法（同为「工具执行后
看到结果」）；扩展 panic 只记日志并跳过，不抹掉已产生的结果。异步后台任务没有原始
入参，`args` 传空对象，`matcher` 仍按 `tool_name` 生效。

**异步路径边界**：`apply_async_completion` 只对 `content` 生效。`success` / `error`
是后台任务的运行时事实，驱动 `complete_batch` 批次收口、完成提醒文案与连续失败
判断；异步结果也没有 `details` 落点（`ToolExecuted.details` 恒为 `None`），因此
`is_error` / `error` / `details` 的改写在这条路径不落地。这是**刻意收窄**而非漏接：
插件不得把失败的后台任务改写成「成功」而误导模型的重派决策与审计记录。同步两条
主循环仍按完整白名单回写 `exec_result`。若将来要让异步路径也支持状态改写，需先
定义「运行时事实 vs 可改写视图」的边界并独立立项。

**WASM 边界**：`WasmExtension::post_tool_use` 内部固定以 `HookEvent::PostToolUse`
调用 WIT，因此 WASM 扩展目前无法区分 `ToolResult` 与 `PostToolUse`，其返回的
`ModifiedInput` 也只会在 `ToolResult` 链上被解释为结果 patch。要精确区分需扩
WIT 接口并独立立项；`extension-wasm` 默认关闭，进程内 Rust 扩展不受此限制。

> `extension-wasm` feature 默认关闭是**有意决策**（wasmtime 编译增量约 20MB）。
> 发布二进制默认不含 WASM 扩展；编译期 Rust 扩展不受此限制。

### provider 级只读观测（`HookEvent::ProviderRequest` / `ProviderResponse`）

对标 Pi `before_provider_headers` / `before_provider_request` / `after_provider_response`
（`packages/coding-agent/docs/extensions.md:846-897`）的**观测面**，但刻意**不照搬其
改写能力**：Pi 允许 handler 原地改 `event.headers`、替换 payload；本项目
`ModelProvider::chat_stream` 在 core 层只返回 `ModelResult<Box<dyn Stream<...>>>`
（`crates/sinocode-models/src/provider/transport.rs:780`），不暴露 HTTP headers / status，
而下放 header 改写会让插件删改鉴权头、绕过沙箱与审计。因此本事件**只读**，
载荷只含元数据，不含消息正文、工具参数与任何凭据。

| 项 | 约定 |
|---|---|
| 事件 | `ProviderRequest`（请求发出前）、`ProviderResponse`（响应到达、流被消费前；失败分支同样触发，`ok=false`）。默认 `HookMode::Observer` |
| 触发点 | **两条**独立推理路径：`stream_inference.rs` 的 `try_stream_inference`（`chat_stream` + 非流式回退 `chat`）、`try_route_stream_inference`（`route_and_chat_stream`）、`try_route_non_stream_inference`（`route_and_chat`）；以及 `run_single.rs::infer_stream`（子代理单轮，含 mid-stream retry）。每处请求/响应成对，接线门禁 24 条中有 4 条专属契约 |
| 载荷 | `HookContext.provider_observation`（None 时不出现在 command hook stdin JSON 里）：`phase` / `transport` / `model` / `stream` / `message_count` / `tool_count` / `max_tokens` / `temperature` / `has_extended_thinking` / `attempt` / `turn_iteration` / `session_id`；响应另带 `ok` / `elapsed_ms`，并按路径附加 `status`（`stream_started` / `completed` / `error`）、`error` / `content_len` / `tool_call_count` / `finish_reason` |
| 一等扩展 | typed 方法 `provider_request(observation, session_id)` / `provider_response(observation, session_id)`，默认 `Silent` |
| 只读保证 | ① `HookManager::observe` 返回 `()`（宿主无从消费 `proceed` / `modified_input` / `additional_context`）；② `ExtensionRegistry::dispatch` 对只读事件的非 `Silent` outcome 直接净化丢弃。Gate 事件误用 `observe` 会 **fail-closed 拒绝派发**，避免「调用后丢结果」让审批静默失效 |
| 开销 | 无配置且无扩展时，`observe` 热路径预检直接返回，零载荷序列化 |
| 配置 | 事件名 `ProviderRequest` / `ProviderResponse` 可在 `hooks.json` 与 `.claude`/`.sinocode` settings.json 中使用；兼容层与 `HookManager` 共用**唯一**事件名解析源 |
| WASM 边界 | WIT 未定义这两个事件，`to_wit_event` 返回 `None` 并**不派发**给 WASM 扩展。刻意不折叠到 `PrepareRequest`（会让 guest 把只读观测误认成可改写请求）。要支持需扩 WIT 并独立立项；进程内 Rust 扩展不受此限制 |

**PrepareRequest 路径覆盖（2026-12-26 起）**：`PrepareRequest` Gate 覆盖**三条**推理
路径——路由主分支（`step_infer`，GUI/TUI 生产）、直连分支（`step_infer_with_provider`）、
子代理单轮（`run_single`）。此前路由主分支整体旁路（拒绝/改写全部不生效）。钩子改写
`model` 时走定向链路 `chat_stream_for_model` / `chat_for_model`（观测方法名同名，
与路由路径可区分），只作用于本轮请求，不改 `router.user_override` / 粘性路由。
详见 [pi-dsh-loop-gap-2026-12-26.md](pi-dsh-loop-gap-2026-12-26.md)。

**未覆盖范围（不宣称完整）**：`goal_gate.rs` / `review.rs` / `context/digest.rs` /
`subagent/impl_loop.rs` / `builder.rs` 的连通性探测等辅助 provider 调用是独立组件、
不属于每轮推理主循环，本轮未接观测。想全覆盖需逐一评估是否携带 `hook_manager`
并独立立项。

**wire 未变**：本轮只加插件侧 hook 事件，未新增 `AgentStreamEvent` /
`HeadlessEvent` / `RpcOutbound` 变体，故 [rpc.md](rpc.md) 与 [json.md](json.md)
的 stdout 契约无变更（`HookContext` 是 command hook 的 stdin 契约，不是 RPC/JSONL
行协议）。这也是 §6「刻意保持 wire 稳定」的延续。

## 5. 与 Pi SDK 的差距（留档）

Pi 提供 `createAgentSession()` / `AgentSession` / `RpcClient` 的 TS SDK、
`session.subscribe()`、可注入的 `SessionManager` / `ResourceLoader`，并有
`docs/sdk.md` 与 Python RPC 客户端示例。SinoCode 目前对应能力分散在
`build_engine` / `AgentCore` / `--mode rpc` 三处，尚未收敛成一层带版本契约的 SDK。

若要做，建议顺序：① 先把 `EngineSpec` + `HeadlessEvent` 固化成公开 API 并有快照测试
（本轮已补文档与快照）；② 抽 `sinocode-sdk` crate 包装装配；③ 再谈跨语言绑定。
不建议在 API 尚未稳定前发布 SDK 包。

---

## 6. timed ask_user 的会话投影（库嵌入）

`AgentLoop` 暴露两个只读/恢复 API，供宿主按 DSH `userQuestions` 的口径重建
跨进程待回答问题：

- `AgentLoop::pending_questions() -> Vec<PendingQuestion>`：从当前 `messages`
  纯函数折叠出仍可回答的 timed `ask_user` 调用（call_id / 问题 / 选项 /
  `timeout_secs` / `open|continued`）。
- `AgentLoop::restore_pending_questions(&[PendingQuestion])`：会话恢复后把最后
  一个 `continued` 问题挂回迟到回答通道；`Session::from_data` 已自动调用它。

等待状态与 deadline 不进入 `AgentLoopState` / `SessionData` 的序列化字节，
因此该能力的跨进程恢复只依赖已有的消息历史，旧会话文件零迁移。契约与
GUI `get_session.pendingQuestions` 字段见 [rpc.md](rpc.md) §3。

---

## 7. GoalUpdated：目标条件快照事件（v1.0.693）

`AgentStreamEvent::GoalUpdated { condition: Option<GoalCondition>,
criteria_evaluations: Vec<JudgeCriterionEval> }` 是「当前自动创建/注册的目标」
的唯一展示数据源，低频（每轮至常数条）、默认持久化进会话事件流。

**生产发布点**（`emit_goal_updated`，`agent/construct.rs`）：

- 目标工具 `create_goal` / `update_goal`（含 clear）成功后（`goal_tools.rs`）；
- `run_turn` 开头：`ensure_goal_state_restored` 恢复上一轮注册的目标后发布——
  GUI/TUI 每轮重建 `AgentLoop`，展示位据此立即恢复显示。
  恢复口径（2026-12-28 生命周期批）：宿主注入的持久化快照
  （`set_restored_goal_snapshot`，携带真实 id/revision/rounds_started）优先；
  否则按时间序折叠历史里**成功**的目标工具调用——create 置值、update 按
  action 折叠（edit 合并 / pause / resume / complete / blocked / clear），
  取折叠终态；live 执行与历史重放共用 `agent/goal_lifecycle.rs` 的同一套
  纯函数（`apply_goal_operation`），revision 由确定性重放得出。参数先经
  `normalize_goal_tool_args` 归一（stringified criteria、goal/task/name/title
  别名），与执行路径同一套规则。失败的调用不参与折叠，clear 后无新 create/update
  时不复活旧目标；
- Goal Judge 得出逐条结论后（`goal_gate.rs::judge_all_satisfied`）。judge prompt
  的 criteria index 从 1 起，事件里的 `index` 已归一为 **0 基**（越界项丢弃），
  与 `GoalCondition.success_criteria` 逐条对齐。

**GoalCondition 生命周期字段**（2026-12-28 起，全部 `#[serde(default)]`，旧快照兼容）：

- `phase`: `active|paused|blocked|complete`（default=active）。Paused/Blocked 下
  Goal Gate 放行收尾（显式声明的暂停/受阻不再强制 NeedsMoreWork）；Active 语义不变。
- `blocked_reason`: `{code,message}`（仅 blocked 相位）。轮上限自动转
  `blocked(round-limit)`。
- `revision`: durable 变更单调递增（default=1）。`update_goal` 可携带
  `goal_id`/`revision` 做 CAS 强校验，不匹配拒绝（陈旧轮次不得覆盖新目标）。
- `rounds_started` / `max_goal_rounds` / `auto_continue`: goal-round 自动续轮
  计数与护栏。**默认关**：模型 `create_goal` 不开自动续轮，仅宿主
  `/goal set|resume` 显式开启；`/goal resume <最大续轮数>` 可原子提高
  `max_goal_rounds` 后恢复；续轮消息带权威前缀 `【Goal Round】`，用户插话优先。
- 权威：create/edit/pause/resume 仅 DirectHuman 轮可用；complete/blocked 允许
  GoalRound（blocked 需 `rounds_started>=3`）；模型不得 resume 持久暂停，
  宿主可以（`apply_host_goal_action` / `apply_host_action_to_snapshot`）。
- 清除墓碑：`SessionData.goal_state`（`active` / `cleared`，缺省省略）与
  `AgentLoop::goal_restore_suppressed` 阻止 clear 后重建引擎/恢复会话时从旧
  `create_goal` 历史复活目标；新的 `set_goal_condition`/`create_goal` 会解除墓碑。
  旧会话没有 `goal_state` 时按事件流最后一条 `goal_updated` 回退，`None` 即
  `cleared`。

**消费口径**：

- GUI：Tauri 事件 `{"type":"goal_updated","condition":…,"criteria_evaluations":…}`
  （`events.rs` 唯一权威出口）；当前目标固定显示在任务进度卡 TODO 列表最下
  一行（分隔线隔开），criteria 达成态在鼠标悬停目标文本时展开；会话恢复取
  事件流里最后一条 `goal_updated`。`new_session` / `resume_session` /
  `switch_session` / `/clear` 同步重置或恢复后端 `state.goal_condition`
  （窗口级状态不跨会话残留；/clear 发 None 快照并落盘）。
- TUI：`/goal set|pause|resume|edit|clear|status` 本地管理；目标行 + criteria 达成态常显在
  `/tasks` 弹窗最下方（终端无 hover），状态栏另有 🎯 摘要格。
- REPL：轮末总结行追加 `🎯 目标「…」条件 m/n 达成`；`/goal status` 逐条达成态
  （含 phase/blocked_reason/rounds）。
- **wire 边界**：headless JSONL（`HeadlessEvent`）与 RPC 出站刻意不新增变体，
  `goal_updated` 只进 GUI 事件流与会话持久化；[json.md](json.md) / [rpc.md](rpc.md)
  的 stdout 契约无变更。

达成态权威 = Goal Judge：`criteria_evaluations` 为空表示**尚未评估**，前端
必须显示「未评估」，不得渲染假勾选。宿主 `set_goal_condition` /
`clear_goal_condition` 会清空旧达成态（新条件未经 judge 评估）。
