// =============================================================================
// SinoCode Plugins - 进程内 WASM 扩展运行时（§7.8 M2，feature `extension-wasm`）
// =============================================================================
// 第三方扩展的运行时沙箱：wasmtime Component model + WIT（`wit/` 目录，
// `sinocode:extension@0.1.0`）。`WasmExtension` 实现 M1 的 [`crate::sdk::Extension`]
// trait，从而自动进入 `HookManager` 的第三 hook 源——沙箱扩展与一等扩展、
// 子进程钩子在同一个分发/判定管线里，拒绝语义不分裂。
//
// 沙箱语义（默认零能力，§7.8 设计稿）：
// - **不开 WASI**：guest 想读写文件/网络，链接期即失败（能力不存在，
//   而不是存在但被拒——更小的 TCB）；
// - 宿主能力经显式 host function 注入，第一版仅 `log`（转发 tracing，
//   带扩展 id 前缀）；
// - **epoch 限时**：共享 Engine 开 `epoch_interruption`，后台线程每 10ms
//   `increment_epoch`，每次 dispatch 设 deadline（默认 5 秒），超限 trap；
// - **trap 不传染**：dispatch 返回 `Err` 时按 M1 的 panic 两分法同语义处理——
//   工具路径 fail-closed（拒绝并注明扩展名），非工具路径吞掉 + error 日志；
// - **无状态**：每次 dispatch 新建 `Store` 并实例化——guest 无法用静态/
//   全局变量跨调用携带状态，沙箱边界干净；代价是每次调用一次实例化
//   （毫秒级，hook 调用频率下可接受，见报告已知边界）。
//
// 版本：WIT package 固定 0.1.0；component 的 import/export 面与 bindgen
// 类型不匹配时在实例化/链接期报可读错误（宿主拒绝加载），显式的
// metadata 版本协商列 M3。

use std::sync::OnceLock;
use std::time::Duration;

use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};

use crate::hooks::{HookContext, HookEvent};
use crate::sdk::{Extension, ExtensionHookOutcome};

mod bindings {
    // bindgen 生成的 world 类型叫 `Extension`，与本 crate 的 `sdk::Extension`
    // trait 撞名——包进私有模块，由上层 use 时改名（WasmWorld）。
    wasmtime::component::bindgen!({
        path: "wit",
        world: "extension",
        // wasmtime 50：async 是按函数粒度的配置（`<filter>: <flags>`）——
        // default 匹配全部导出/导入函数，dispatch 与 host log 都走 async
        exports: {
            default: async,
        },
        imports: {
            default: async,
        },
    });
}

use bindings::exports::sinocode::extension::hooks::{
    HookContext as WasmHookContext, HookEvent as WasmHookEvent, HookOutcome as WasmHookOutcome,
};
use bindings::sinocode::extension::host;
use bindings::Extension as WasmWorld;

/// 每次 dispatch 的 epoch deadline（10ms/tick × 500 = 5 秒）
///
/// 对齐子进程 Hook 的「超时即终止」语义；WASM hook 是进程内计算，
/// 5 秒是宽限上限而非默认开销。
const WASM_DISPATCH_EPOCH_TICKS: u64 = 500;
const EPOCH_TICK_MS: u64 = 10;

/// 宿主侧兜底超时：与 epoch deadline 等长（500 tick × 10ms = 5 秒）。
///
/// epoch 只在 guest 指令执行时检查——guest 经 wasip2 clocks/poll 挂起的
/// 长计时器不消耗指令，宿主 `await` 会一直等下去。因此在宿主侧对
/// instantiate/dispatch 的 await 再套一层 `tokio::time::timeout`，超时按
/// trap 折算（工具路径 fail-closed，非工具路径吞掉），epoch 机制保持不变。
const WASM_DISPATCH_TIMEOUT: Duration =
    Duration::from_millis(WASM_DISPATCH_EPOCH_TICKS * EPOCH_TICK_MS);

/// 单个 Store 的线性内存上限：256 MiB。
///
/// hook 是短小的判定/改写计算，正常扩展远低于此值；上限防 guest 用
/// memory.grow 无限吃宿主内存（epoch 只限时间不限空间）。注意 wasmtime
/// 语义：该限额对**每条**线性内存分别生效（component 通常单内存）。
const WASM_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;

/// 共享 Engine（进程一份：epoch tick 线程一份、编译缓存随 Engine）
static ENGINE: OnceLock<Engine> = OnceLock::new();

fn engine() -> &'static Engine {
    ENGINE.get_or_init(|| {
        let mut cfg = Config::new();
        cfg.epoch_interruption(true);
        let engine = Engine::new(&cfg).expect("wasmtime Engine 初始化失败");
        let ticker = engine.clone();
        // 进程生命周期后台线程：驱动 epoch 前进。10ms 粒度即限时的分辨率。
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
            ticker.increment_epoch();
        });
        engine
    })
}

/// 宿主状态：随 Store 存活，log host function 的数据面 + WASI 上下文
///
/// `HasData` 的自指实现：Store data 就是 host trait 的实现方本身。
/// WASI 用 **空配置** `WasiCtx`（`WasiCtxBuilder::new().build()`：无预开
/// 目录、无 socket、无 env/args/stdin）——接口面存在但**每个实体能力
/// 调用都拿不到资源**，这是 wasmtime 生态的标准沙箱语义；wasip2 guest
/// 的 std 注入的 io/poll 与 clocks 也由它承载。宿主能力仍以 host
/// function 显式注入（当前仅 log）。
struct HostState {
    extension_id: String,
    table: wasmtime::component::ResourceTable,
    wasi: wasmtime_wasi::WasiCtx,
    /// Store 资源限额（内存上限，经 `Store::limiter` 接入）
    limits: StoreLimits,
}

impl wasmtime::component::HasData for HostState {
    type Data<'a> = &'a mut HostState;
}

impl wasmtime_wasi::WasiView for HostState {
    fn ctx(&mut self) -> wasmtime_wasi::WasiCtxView<'_> {
        wasmtime_wasi::WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl host::Host for HostState {
    async fn log(&mut self, level: host::LogLevel, message: String) {
        let prefix = format!("[ext:{}] ", self.extension_id);
        match level {
            host::LogLevel::Error => tracing::error!("{}{}", prefix, message),
            host::LogLevel::Warn => tracing::warn!("{}{}", prefix, message),
            host::LogLevel::Info => tracing::info!("{}{}", prefix, message),
            host::LogLevel::Debug => tracing::debug!("{}{}", prefix, message),
            host::LogLevel::Trace => tracing::trace!("{}{}", prefix, message),
        }
    }
}

/// 从 .wasm 文件加载的 WASM 扩展（实现 [`Extension`]，进 HookManager 第三源）
pub struct WasmExtension {
    id: String,
    component: Component,
}

impl WasmExtension {
    /// 从 .wasm 文件加载 component
    pub fn from_path(id: impl Into<String>, path: &std::path::Path) -> wasmtime::Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(id, &bytes)
    }

    /// 从内存字节加载（测试与未来 manifest 内嵌用）
    pub fn from_bytes(id: impl Into<String>, bytes: &[u8]) -> wasmtime::Result<Self> {
        let component = Component::from_binary(engine(), bytes)?;
        Ok(Self {
            id: id.into(),
            component,
        })
    }

    /// 执行一次 guest dispatch：实例化 → 限时调用 → trap 折算
    ///
    /// 这是 WASM 沙箱语义的收口点（模块注释的四条都在这条路径上）。
    async fn run(&self, event: HookEvent, context: HookContext) -> ExtensionHookOutcome {
        let mut store = Store::new(
            engine(),
            HostState {
                extension_id: self.id.clone(),
                table: wasmtime::component::ResourceTable::new(),
                wasi: wasmtime_wasi::WasiCtxBuilder::new().build(),
                limits: StoreLimitsBuilder::new()
                    .memory_size(WASM_MEMORY_LIMIT_BYTES)
                    .build(),
            },
        );
        store.limiter(|s| &mut s.limits);
        store.set_epoch_deadline(WASM_DISPATCH_EPOCH_TICKS);

        let mut linker: Linker<HostState> = Linker::new(engine());
        if let Err(e) = wasmtime_wasi::p2::add_to_linker_async(&mut linker) {
            tracing::error!("扩展 '{}' wasi-io 接线失败: {}", self.id, e);
            return self.outcome_for_trap(event, format!("wasi-io 接线失败: {e}"));
        }
        if let Err(e) = WasmWorld::add_to_linker::<HostState, HostState>(&mut linker, |s| s) {
            tracing::error!("扩展 '{}' host 接线失败: {}", self.id, e);
            return self.outcome_for_trap(event, format!("host 接线失败: {e}"));
        }

        // 宿主侧兜底超时（见 WASM_DISPATCH_TIMEOUT 注释）：实例化含 guest
        // 初始化代码，同样可能经 clocks/poll 挂起，与 dispatch 一并覆盖。
        let bindings = match tokio::time::timeout(
            WASM_DISPATCH_TIMEOUT,
            WasmWorld::instantiate_async(&mut store, &self.component, &linker),
        )
        .await
        {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                // import/export 面与 WIT 契约不符（版本漂移/伪扩展）在链接期暴露
                tracing::error!("扩展 '{}' 实例化失败: {}", self.id, e);
                return self.outcome_for_trap(event, format!("实例化失败: {e}"));
            }
            Err(_elapsed) => {
                return self.outcome_for_trap(
                    event,
                    format!(
                        "实例化超时（>{}ms，宿主兜底）",
                        WASM_DISPATCH_TIMEOUT.as_millis()
                    ),
                );
            }
        };

        // WIT 未定义 provider 观测事件。折叠到任何现有变体都会让 guest 把
        // 只读观测误认成可改写的 PrepareRequest / FinishTurn，因此直接不派发
        //（边界见 docs/sdk.md §4）；进程内 Rust 扩展不受此限制。
        let Some(wit_event) = to_wit_event(event.clone()) else {
            return ExtensionHookOutcome::Silent;
        };
        let wit_ctx = to_wit_context(&context);
        match tokio::time::timeout(
            WASM_DISPATCH_TIMEOUT,
            bindings
                .sinocode_extension_hooks()
                .call_dispatch(&mut store, wit_event, &wit_ctx),
        )
        .await
        {
            Ok(Ok(outcome)) => from_wit_outcome(outcome),
            Ok(Err(trap)) => self.outcome_for_trap(event, format!("{trap}")),
            Err(_elapsed) => self.outcome_for_trap(
                event,
                format!(
                    "dispatch 超时（>{}ms，宿主兜底）",
                    WASM_DISPATCH_TIMEOUT.as_millis()
                ),
            ),
        }
    }

    /// trap 折算：工具路径 fail-closed（拒绝并注明扩展名），非工具路径吞掉
    fn outcome_for_trap(&self, event: HookEvent, message: String) -> ExtensionHookOutcome {
        if matches!(
            event,
            HookEvent::PreToolUse
                | HookEvent::PostToolUse
                | HookEvent::PostToolUseFailure
                | HookEvent::ToolResult
        ) {
            tracing::error!(
                "WASM 扩展 '{}' 在 {:?} 中 trap，按拒绝处理: {}",
                self.id,
                event,
                message
            );
            ExtensionHookOutcome::Deny {
                reason: format!("WASM 扩展 '{}' trap，已按拒绝处理: {}", self.id, message),
            }
        } else {
            tracing::error!(
                "WASM 扩展 '{}' 在 {:?} 中 trap，已跳过: {}",
                self.id,
                event,
                message
            );
            ExtensionHookOutcome::Silent
        }
    }
}

#[async_trait::async_trait]
impl Extension for WasmExtension {
    fn id(&self) -> &str {
        &self.id
    }

    async fn pre_tool_use(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PreToolUse,
            HookContext::new(HookEvent::PreToolUse)
                .with_tool_name(tool_name)
                .with_tool_args(args.clone())
                .with_session_id_opt(session_id),
        )
        .await
    }

    async fn post_tool_use(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        result: &serde_json::Value,
    ) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PostToolUse,
            HookContext::new(HookEvent::PostToolUse)
                .with_tool_name(tool_name)
                .with_tool_args(args.clone())
                .with_tool_result(result.clone()),
        )
        .await
    }

    async fn post_tool_use_failure(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        error: &serde_json::Value,
    ) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PostToolUseFailure,
            HookContext::new(HookEvent::PostToolUseFailure)
                .with_tool_name(tool_name)
                .with_tool_args(args.clone())
                .with_tool_result(error.clone()),
        )
        .await
    }

    async fn user_prompt_submit(
        &self,
        input: &str,
        session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        self.run(
            HookEvent::UserPromptSubmit,
            HookContext::new(HookEvent::UserPromptSubmit)
                .with_user_input(input)
                .with_session_id_opt(session_id),
        )
        .await
    }

    async fn prepare_request(
        &self,
        turn_iteration: Option<u32>,
        session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PrepareRequest,
            ctx_turn(HookEvent::PrepareRequest, turn_iteration, session_id),
        )
        .await
    }

    async fn prepare_next_turn(
        &self,
        turn_iteration: Option<u32>,
        session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PrepareNextTurn,
            ctx_turn(HookEvent::PrepareNextTurn, turn_iteration, session_id),
        )
        .await
    }

    async fn finish_turn(
        &self,
        turn_iteration: Option<u32>,
        turn_stats: Option<&serde_json::Value>,
    ) -> ExtensionHookOutcome {
        let mut context =
            HookContext::new(HookEvent::FinishTurn).with_turn_iteration_opt(turn_iteration);
        if let Some(stats) = turn_stats {
            context = context.with_turn_stats(stats.clone());
        }
        self.run(HookEvent::FinishTurn, context).await
    }

    async fn stop(&self, session_id: Option<&str>) -> ExtensionHookOutcome {
        self.run(
            HookEvent::Stop,
            HookContext::new(HookEvent::Stop).with_session_id_opt(session_id),
        )
        .await
    }

    async fn session_start(&self, source: Option<&str>) -> ExtensionHookOutcome {
        let mut context = HookContext::new(HookEvent::SessionStart);
        if let Some(source) = source {
            context = context.with_user_input(source);
        }
        self.run(HookEvent::SessionStart, context).await
    }

    async fn session_stop(&self, reason: Option<&str>) -> ExtensionHookOutcome {
        self.run(
            HookEvent::SessionStop,
            HookContext::new(HookEvent::SessionStop).with_user_input_opt(reason),
        )
        .await
    }

    async fn notification(&self, message: &str) -> ExtensionHookOutcome {
        self.run(
            HookEvent::Notification,
            HookContext::new(HookEvent::Notification).with_user_input(message),
        )
        .await
    }

    async fn subagent_start(&self, agent_name: &str) -> ExtensionHookOutcome {
        self.run(
            HookEvent::SubagentStart,
            HookContext::new(HookEvent::SubagentStart).with_tool_name(agent_name),
        )
        .await
    }

    async fn subagent_stop(&self, agent_name: &str) -> ExtensionHookOutcome {
        self.run(
            HookEvent::SubagentStop,
            HookContext::new(HookEvent::SubagentStop).with_tool_name(agent_name),
        )
        .await
    }

    async fn task_completed(&self, task_id: &str) -> ExtensionHookOutcome {
        self.run(
            HookEvent::TaskCompleted,
            HookContext::new(HookEvent::TaskCompleted).with_tool_name(task_id),
        )
        .await
    }

    async fn pre_compact(&self, session_id: Option<&str>) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PreCompact,
            HookContext::new(HookEvent::PreCompact).with_session_id_opt(session_id),
        )
        .await
    }

    async fn post_compact(&self, session_id: Option<&str>) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PostCompact,
            HookContext::new(HookEvent::PostCompact).with_session_id_opt(session_id),
        )
        .await
    }

    async fn pre_checkpoint(&self, session_id: Option<&str>) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PreCheckpoint,
            HookContext::new(HookEvent::PreCheckpoint).with_session_id_opt(session_id),
        )
        .await
    }

    async fn post_rewind(&self, session_id: Option<&str>) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PostRewind,
            HookContext::new(HookEvent::PostRewind).with_session_id_opt(session_id),
        )
        .await
    }

    async fn permission_request(&self, tool_name: &str) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PermissionRequest,
            HookContext::new(HookEvent::PermissionRequest).with_tool_name(tool_name),
        )
        .await
    }

    async fn permission_denied(&self, tool_name: &str) -> ExtensionHookOutcome {
        self.run(
            HookEvent::PermissionDenied,
            HookContext::new(HookEvent::PermissionDenied).with_tool_name(tool_name),
        )
        .await
    }
}

fn ctx_turn(event: HookEvent, turn: Option<u32>, session_id: Option<&str>) -> HookContext {
    let mut context = HookContext::new(event).with_turn_iteration_opt(turn);
    if let Some(id) = session_id {
        context = context.with_session_id(id);
    }
    context
}

fn to_wit_event(event: HookEvent) -> Option<WasmHookEvent> {
    let wit = match event {
        HookEvent::PreToolUse => WasmHookEvent::PreToolUse,
        HookEvent::PostToolUse => WasmHookEvent::PostToolUse,
        // WIT 尚无 ToolResult 变体：折叠到 post_tool_use 通道，与
        // `dispatch_one` 对 WASM 扩展的实际调用一致（WasmExtension::post_tool_use
        // 内部也固定以 PostToolUse 调 run）。精确区分需扩 WIT，见 docs/sdk.md §4。
        HookEvent::ToolResult => WasmHookEvent::PostToolUse,
        HookEvent::PostToolUseFailure => WasmHookEvent::PostToolUseFailure,
        HookEvent::UserPromptSubmit => WasmHookEvent::UserPromptSubmit,
        HookEvent::PrepareRequest => WasmHookEvent::PrepareRequest,
        HookEvent::PrepareNextTurn => WasmHookEvent::PrepareNextTurn,
        HookEvent::Stop => WasmHookEvent::Stop,
        HookEvent::FinishTurn => WasmHookEvent::FinishTurn,
        HookEvent::SessionStart => WasmHookEvent::SessionStart,
        HookEvent::SessionStop => WasmHookEvent::SessionStop,
        HookEvent::Notification => WasmHookEvent::Notification,
        HookEvent::SubagentStart => WasmHookEvent::SubagentStart,
        HookEvent::SubagentStop => WasmHookEvent::SubagentStop,
        HookEvent::TaskCompleted => WasmHookEvent::TaskCompleted,
        HookEvent::PreCompact => WasmHookEvent::PreCompact,
        HookEvent::PostCompact => WasmHookEvent::PostCompact,
        HookEvent::PreCheckpoint => WasmHookEvent::PreCheckpoint,
        HookEvent::PostRewind => WasmHookEvent::PostRewind,
        HookEvent::PermissionRequest => WasmHookEvent::PermissionRequest,
        HookEvent::PermissionDenied => WasmHookEvent::PermissionDenied,
        // 只读观测事件没有 WIT 变体；不折叠、不派发（run 里提前返回 Silent）。
        HookEvent::ProviderRequest | HookEvent::ProviderResponse => return None,
    };
    Some(wit)
}

fn opt_json(v: Option<&serde_json::Value>) -> Option<String> {
    v.map(|v| v.to_string())
}

fn to_wit_context(context: &HookContext) -> WasmHookContext {
    WasmHookContext {
        tool_name: context.tool_name.clone(),
        tool_args: opt_json(context.tool_args.as_ref()),
        tool_result: opt_json(context.tool_result.as_ref()),
        user_input: context.user_input.clone(),
        session_id: context.session_id.clone(),
        file_path: context.file_path.clone(),
        turn_iteration: context.turn_iteration,
        turn_stats: opt_json(context.turn_stats.as_ref()),
    }
}

fn from_wit_outcome(outcome: WasmHookOutcome) -> ExtensionHookOutcome {
    match outcome {
        WasmHookOutcome::Silent => ExtensionHookOutcome::Silent,
        WasmHookOutcome::Deny(reason) => ExtensionHookOutcome::Deny { reason },
        WasmHookOutcome::AdditionalContext(context) => {
            ExtensionHookOutcome::AdditionalContext { context }
        }
        WasmHookOutcome::ModifiedInput(input) => ExtensionHookOutcome::ModifiedInput {
            // guest 给的是 JSON 字符串；解析失败按 Silent 处理并告警——
            // 改写载荷坏了不该升级成拒绝（与子进程钩子的宽容解析同风格）
            input: match serde_json::from_str(&input) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("WASM 扩展的 modified-input 不是合法 JSON，已忽略: {e}");
                    return ExtensionHookOutcome::Silent;
                }
            },
        },
    }
}
