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
| `sinocode-core` | `build_engine(EngineSpec)`、`AgentLoop`、上下文/会话/任务图、`Trajectory` |
| `sinocode-models` | `ModelRouter`、`ModelProvider` trait、模型目录/定价/失败切换 |
| `sinocode-tools` | `ToolRegistry`、`ToolExecutor`、`ToolHandler`、`ToolContext`、`Tool` |
| `sinocode-sandbox` | `SandboxGuard`、权限与审计 |
| `sinocode-plugins` | `PluginRuntime`、`HookManager`、Skills/Hooks/Commands、一等扩展 SDK |
| `sinocode-evals` | `run_case` / `run_suite` / `EvalReport` / `offline_suite()`（离线评测框架） |

## 3. 最小嵌入骨架（示意，非可直接编译的示例）

```rust
// 1) 工具层：建 registry，装配插件与扩展工具
let registry = Arc::new(ToolRegistry::default());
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

> `extension-wasm` feature 默认关闭是**有意决策**（wasmtime 编译增量约 20MB）。
> 发布二进制默认不含 WASM 扩展；编译期 Rust 扩展不受此限制。

## 5. 与 Pi SDK 的差距（留档）

Pi 提供 `createAgentSession()` / `AgentSession` / `RpcClient` 的 TS SDK、
`session.subscribe()`、可注入的 `SessionManager` / `ResourceLoader`，并有
`docs/sdk.md` 与 Python RPC 客户端示例。SinoCode 目前对应能力分散在
`build_engine` / `AgentCore` / `--mode rpc` 三处，尚未收敛成一层带版本契约的 SDK。

若要做，建议顺序：① 先把 `EngineSpec` + `HeadlessEvent` 固化成公开 API 并有快照测试
（本轮已补文档与快照）；② 抽 `sinocode-sdk` crate 包装装配；③ 再谈跨语言绑定。
不建议在 API 尚未稳定前发布 SDK 包。
