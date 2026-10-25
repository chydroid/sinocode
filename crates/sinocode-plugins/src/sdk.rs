// =============================================================================
// SinoCode Plugins - 进程内扩展 SDK（§7.8 M1：一等 Rust 扩展）
// =============================================================================
// 扩展的第三个执行形态（与子进程 Hook、声明式 HostExtension 并列，不替换）：
// 编译期注册的 Rust trait 对象，hook 分事件方法 + default no-op，工具经
// [`ToolHandlerRegistration`] 注册进 `ToolRegistry` 的 handler 槽。
//
// 语义对齐（§7.8「Pi 实现细节对照」）：
// - **fail-closed 两分法**：工具路径（PreToolUse/PostToolUse/PostToolUseFailure）
//   的扩展 panic 折算为拒绝（reason 注明扩展名），与 Pi `agent-session.ts:675`
//   的「Extension failed, blocking execution」同语义；非工具事件的 panic 吞掉
//   + error 日志，与 Pi `runner.ts` emit 的通用模式同语义。
// - **结果合并不另立规则**：分发产出与子进程 Hook 同形的 `HookResult`，由
//   `HookManager::execute_hooks` 并入同一列表——§7.7 收口的批处理判定
//   （任一 deny 即拒、第一个 deny 的 reason 胜出）对扩展自动生效，SDK 不
//   创造第二种「拒绝」语义。
// - 扩展结果排在子进程 Hook 结果**之前**：一等扩展可信级最高，且先判
//   deny 能为已拒绝的调用省掉子进程 spawn；子进程 Hook 仍然全部执行
//   （现状是「全跑再判」，不引入短路变更）。

use std::sync::{Arc, RwLock};

use crate::hooks::{HookContext, HookEvent, HookResult};

/// 扩展 hook 的介入结果（按事件 typed 的方法返回统一 outcome，
/// 分发层负责折叠成 [`HookResult`]）
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionHookOutcome {
    /// 不介入（default impl 的返回值）
    Silent,
    /// 拒绝本次操作
    Deny { reason: String },
    /// 放行，并向本轮/本次结果附加上下文
    AdditionalContext { context: String },
    /// 放行并改写输入
    ///
    /// `PreToolUse`：整体替换工具入参（与子进程钩子的 `updatedInput`
    /// 同语义，§7.7 追加实施）；`PrepareRequest`：改写请求参数
    /// （`modified_request`，支持的键见 `HookResult::modified_input`）。
    ModifiedInput { input: serde_json::Value },
}

impl ExtensionHookOutcome {
    /// 折叠成与子进程 Hook 同形的 `HookResult`（hook_name 由分发层补）
    fn into_hook_result(self) -> HookResult {
        let mut r = HookResult {
            hook_name: String::new(),
            proceed: true,
            reason: None,
            modified_input: None,
            output: None,
            additional_context: None,
            duration_ms: 0,
        };
        match self {
            ExtensionHookOutcome::Silent => {}
            ExtensionHookOutcome::Deny { reason } => {
                r.proceed = false;
                r.reason = Some(reason);
            }
            ExtensionHookOutcome::AdditionalContext { context } => {
                r.additional_context = Some(context);
            }
            ExtensionHookOutcome::ModifiedInput { input } => {
                r.modified_input = Some(input);
            }
        }
        r
    }
}

/// 进程内一等扩展（§7.8 M1）
///
/// 分事件方法 + default no-op：实现方只覆盖关心的事件；trait 增方法不
/// breaking。方法的参数是按事件拆开的明确类型（不是 `HookContext` 大杂烩）
/// ——typed 的意义在此。工具注册走 [`Self::tools`]，返回定义与执行体的
/// 成对列表，由宿主装配时写入 `ToolRegistry`。
// async_trait 给生成的包装函数叠 #[must_use]，与部分 default 方法的返回值
// 语义撞出 double_must_use——trait 级豁免（方法签名不因此失真）。
#[async_trait::async_trait]
#[allow(clippy::double_must_use)]
pub trait Extension: Send + Sync {
    /// 扩展 id（去重与诊断用；工具注册名会带 `ext_<id>_` 前缀）
    fn id(&self) -> &str;

    /// 注册工具（定义 + 执行体成对；默认无工具）
    ///
    /// 宿主在装配序列里调用一次；名字由宿主按 `ext_<id>_<tool>` 规则
    /// 加前缀（实现方返回裸名，不自带前缀）。
    fn tools(&self) -> Vec<sinocode_tools::registry::ToolHandlerRegistration> {
        Vec::new()
    }

    // === 工具生命周期（panic = fail-closed）===

    /// 工具执行前（可拒绝 / 可整体替换入参，同子进程钩子的 `updatedInput`）
    async fn pre_tool_use(
        &self,
        _tool_name: &str,
        _args: &serde_json::Value,
        _session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 工具执行成功后
    async fn post_tool_use(
        &self,
        _tool_name: &str,
        _args: &serde_json::Value,
        _result: &serde_json::Value,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 工具执行失败后
    async fn post_tool_use_failure(
        &self,
        _tool_name: &str,
        _args: &serde_json::Value,
        _error: &serde_json::Value,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    // === 会话与轮次 ===

    /// 会话启动（`source`：startup / resume 等，与 `HookContext` 现有语义一致）
    async fn session_start(&self, _source: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 会话结束
    async fn session_stop(&self, _reason: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 用户提交输入（可拒绝，同子进程钩子的 UserPromptSubmit 门禁）
    async fn user_prompt_submit(
        &self,
        _input: &str,
        _session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 请求发出前（可改写请求参数：model/temperature/max_tokens/system）
    async fn prepare_request(
        &self,
        _turn_iteration: Option<u32>,
        _session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 下一轮请求组装前（与 `PrepareRequest` 的差别见 hooks 模块的载荷说明）
    async fn prepare_next_turn(
        &self,
        _turn_iteration: Option<u32>,
        _session_id: Option<&str>,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 一轮结束（`turn_stats`：本轮 token / 工具调用统计）
    async fn finish_turn(
        &self,
        _turn_iteration: Option<u32>,
        _turn_stats: Option<&serde_json::Value>,
    ) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// Agent 停止（对齐生态 `Stop`：本轮无后续工具调用时触发）
    async fn stop(&self, _session_id: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    // === 通知与子代理 ===

    /// 通知（权限请求、等待输入等宿主通知）
    async fn notification(&self, _message: &str) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 子代理启动
    async fn subagent_start(&self, _agent_name: &str) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 子代理结束
    async fn subagent_stop(&self, _agent_name: &str) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 任务完成
    async fn task_completed(&self, _task_id: &str) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    // === 压缩与检查点 ===

    /// 压缩开始前
    async fn pre_compact(&self, _session_id: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 压缩完成后
    async fn post_compact(&self, _session_id: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 检查点创建前
    async fn pre_checkpoint(&self, _session_id: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 回溯完成后
    async fn post_rewind(&self, _session_id: Option<&str>) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    // === 权限 ===

    /// 进入审批等待（携带首个待审工具名）
    async fn permission_request(&self, _tool_name: &str) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }

    /// 用户显式拒绝（channel 关闭的自动拒绝不触发，同子进程钩子语义）
    async fn permission_denied(&self, _tool_name: &str) -> ExtensionHookOutcome {
        ExtensionHookOutcome::Silent
    }
}

/// 一等扩展注册表：id 去重 + 分发（panic 隔离 + HookResult 折叠）
#[derive(Default)]
pub struct ExtensionRegistry {
    extensions: RwLock<Vec<Arc<dyn Extension>>>,
}

impl ExtensionRegistry {
    /// 注册扩展；同 id 重复注册返回 false（与 `Hook::identity_key` 去重同风格）
    pub fn register(&self, extension: Arc<dyn Extension>) -> bool {
        let mut list = self.extensions.write().unwrap_or_else(|e| e.into_inner());
        if list.iter().any(|e| e.id() == extension.id()) {
            return false;
        }
        list.push(extension);
        true
    }

    /// 已注册扩展数
    pub fn len(&self) -> usize {
        self.extensions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 空表判断（`HookManager::execute_hooks` 的零开销快路径）
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 把一次 Hook 事件分发给全部扩展，产出与子进程 Hook 同形的结果列表
    ///
    /// 参数从 [`HookContext`] 按事件拆开传给 typed 方法；panic 按工具/非工具
    /// 两分法处理（见模块注释）。
    pub async fn dispatch(&self, event: HookEvent, context: &HookContext) -> Vec<HookResult> {
        let extensions = self
            .extensions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut results = Vec::new();
        for ext in extensions {
            let id = ext.id().to_string();
            let fut = dispatch_one(ext.as_ref(), event.clone(), context);
            // AssertUnwindSafe：扩展对象是宿主信任的一等代码，跨 await 的
            // 内部可变性由实现方自行保证（与 Pi 对 handler 无隔离约束一致）
            match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(fut)).await {
                Ok(outcome) => match outcome {
                    ExtensionHookOutcome::Silent => {}
                    other => {
                        let mut r = other.into_hook_result();
                        r.hook_name = format!("ext:{}", id);
                        results.push(r);
                    }
                },
                Err(panic_payload) => {
                    let message = panic_message(panic_payload);
                    if is_tool_event(event.clone()) {
                        // 工具路径 fail-closed：拒绝并注明扩展名
                        tracing::error!(
                            "扩展 '{}' 在 {:?} 中 panic，按拒绝处理: {}",
                            id,
                            event,
                            message
                        );
                        results.push(HookResult {
                            hook_name: format!("ext:{}", id),
                            proceed: false,
                            reason: Some(format!("扩展 '{}' panic，已按拒绝处理: {}", id, message)),
                            modified_input: None,
                            output: None,
                            additional_context: None,
                            duration_ms: 0,
                        });
                    } else {
                        // 非工具路径吞掉继续（不中断轮次）
                        tracing::error!(
                            "扩展 '{}' 在 {:?} 中 panic，已跳过: {}",
                            id,
                            event,
                            message
                        );
                    }
                }
            }
        }
        results
    }
}

/// 工具路径事件（fail-closed 集合）
fn is_tool_event(event: HookEvent) -> bool {
    matches!(
        event,
        HookEvent::PreToolUse | HookEvent::PostToolUse | HookEvent::PostToolUseFailure
    )
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<非字符串 panic 载荷>".to_string()
    }
}

/// 按事件拆参数调用 typed 方法
async fn dispatch_one(
    ext: &dyn Extension,
    event: HookEvent,
    context: &HookContext,
) -> ExtensionHookOutcome {
    let session_id = context.session_id.as_deref();
    match event {
        HookEvent::PreToolUse => {
            ext.pre_tool_use(
                context.tool_name.as_deref().unwrap_or(""),
                context
                    .tool_args
                    .as_ref()
                    .unwrap_or(&serde_json::Value::Null),
                session_id,
            )
            .await
        }
        HookEvent::PostToolUse => {
            ext.post_tool_use(
                context.tool_name.as_deref().unwrap_or(""),
                context
                    .tool_args
                    .as_ref()
                    .unwrap_or(&serde_json::Value::Null),
                context
                    .tool_result
                    .as_ref()
                    .unwrap_or(&serde_json::Value::Null),
            )
            .await
        }
        HookEvent::PostToolUseFailure => {
            ext.post_tool_use_failure(
                context.tool_name.as_deref().unwrap_or(""),
                context
                    .tool_args
                    .as_ref()
                    .unwrap_or(&serde_json::Value::Null),
                context
                    .tool_result
                    .as_ref()
                    .unwrap_or(&serde_json::Value::Null),
            )
            .await
        }
        HookEvent::UserPromptSubmit => {
            ext.user_prompt_submit(context.user_input.as_deref().unwrap_or(""), session_id)
                .await
        }
        HookEvent::PrepareRequest => {
            ext.prepare_request(context.turn_iteration, session_id)
                .await
        }
        HookEvent::PrepareNextTurn => {
            ext.prepare_next_turn(context.turn_iteration, session_id)
                .await
        }
        HookEvent::FinishTurn => {
            ext.finish_turn(context.turn_iteration, context.turn_stats.as_ref())
                .await
        }
        HookEvent::Stop => ext.stop(session_id).await,
        HookEvent::SessionStart => ext.session_start(context.user_input.as_deref()).await,
        HookEvent::SessionStop => ext.session_stop(session_id).await,
        HookEvent::Notification => {
            ext.notification(context.user_input.as_deref().unwrap_or(""))
                .await
        }
        HookEvent::SubagentStart => {
            ext.subagent_start(context.tool_name.as_deref().unwrap_or(""))
                .await
        }
        HookEvent::SubagentStop => {
            ext.subagent_stop(context.tool_name.as_deref().unwrap_or(""))
                .await
        }
        HookEvent::TaskCompleted => {
            ext.task_completed(context.tool_name.as_deref().unwrap_or(""))
                .await
        }
        HookEvent::PreCompact => ext.pre_compact(session_id).await,
        HookEvent::PostCompact => ext.post_compact(session_id).await,
        HookEvent::PreCheckpoint => ext.pre_checkpoint(session_id).await,
        HookEvent::PostRewind => ext.post_rewind(session_id).await,
        HookEvent::PermissionRequest => {
            ext.permission_request(context.tool_name.as_deref().unwrap_or(""))
                .await
        }
        HookEvent::PermissionDenied => {
            ext.permission_denied(context.tool_name.as_deref().unwrap_or(""))
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 对 run_command 拒绝的测试扩展（reason 可注入以断言来源）
    struct DenyRunCommand {
        reason: &'static str,
    }

    #[async_trait::async_trait]
    impl Extension for DenyRunCommand {
        fn id(&self) -> &str {
            "deny-run-cmd"
        }
        async fn pre_tool_use(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            _session_id: Option<&str>,
        ) -> ExtensionHookOutcome {
            if tool_name == "run_command" {
                ExtensionHookOutcome::Deny {
                    reason: self.reason.to_string(),
                }
            } else {
                ExtensionHookOutcome::Silent
            }
        }
    }

    /// 改写入参的测试扩展（PreToolUse 的 updatedInput 同语义）
    struct RewriteArgsExt;

    #[async_trait::async_trait]
    impl Extension for RewriteArgsExt {
        fn id(&self) -> &str {
            "rewrite-args"
        }
        async fn pre_tool_use(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            _session_id: Option<&str>,
        ) -> ExtensionHookOutcome {
            if tool_name == "read_file" {
                ExtensionHookOutcome::ModifiedInput {
                    input: serde_json::json!({"path": "safe.txt"}),
                }
            } else {
                ExtensionHookOutcome::Silent
            }
        }
    }

    /// 工具路径与非工具路径都 panic 的测试扩展（fail-closed 两分法的靶子）
    struct PanicExt;

    #[async_trait::async_trait]
    impl Extension for PanicExt {
        fn id(&self) -> &str {
            "panic"
        }
        async fn pre_tool_use(
            &self,
            _tool_name: &str,
            _args: &serde_json::Value,
            _session_id: Option<&str>,
        ) -> ExtensionHookOutcome {
            panic!("pre_tool_use boom");
        }
        async fn session_start(&self, _source: Option<&str>) -> ExtensionHookOutcome {
            panic!("session_start boom");
        }
    }

    fn ctx(event: HookEvent) -> HookContext {
        HookContext::new(event)
    }

    fn ctx_tool(event: HookEvent, tool: &str) -> HookContext {
        HookContext::new(event)
            .with_tool_name(tool)
            .with_tool_args(serde_json::json!({"path": "a.txt"}))
    }

    #[tokio::test]
    async fn deny_folds_into_hook_result_with_ext_prefix() {
        let registry = ExtensionRegistry::default();
        registry.register(Arc::new(DenyRunCommand {
            reason: "禁跑命令"
        }));

        let results = registry
            .dispatch(
                HookEvent::PreToolUse,
                &ctx_tool(HookEvent::PreToolUse, "run_command"),
            )
            .await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].proceed, "Deny 必须折成不放行");
        assert_eq!(results[0].reason.as_deref(), Some("禁跑命令"));
        assert_eq!(results[0].hook_name, "ext:deny-run-cmd");
    }

    #[tokio::test]
    async fn modified_input_and_additional_context_reach_hook_result() {
        let registry = ExtensionRegistry::default();
        registry.register(Arc::new(RewriteArgsExt));

        let results = registry
            .dispatch(
                HookEvent::PreToolUse,
                &ctx_tool(HookEvent::PreToolUse, "read_file"),
            )
            .await;
        assert_eq!(results.len(), 1);
        assert!(results[0].proceed, "改写不是拒绝");
        assert_eq!(
            results[0].modified_input,
            Some(serde_json::json!({"path": "safe.txt"})),
            "改写载荷必须原样到达 HookResult（消费端 §7.7 已接线）"
        );
    }

    #[tokio::test]
    async fn tool_path_panic_is_fail_closed() {
        let registry = ExtensionRegistry::default();
        registry.register(Arc::new(PanicExt));

        let results = registry
            .dispatch(
                HookEvent::PreToolUse,
                &ctx_tool(HookEvent::PreToolUse, "read_file"),
            )
            .await;
        assert_eq!(results.len(), 1, "工具路径 panic 必须产出一条拒绝结果");
        assert!(!results[0].proceed, "fail-closed：扩展 panic = 拒绝执行");
        assert!(
            results[0].reason.as_deref().unwrap_or("").contains("panic"),
            "拒绝原因要注明是扩展 panic: {:?}",
            results[0].reason
        );
    }

    #[tokio::test]
    async fn non_tool_path_panic_is_swallowed() {
        let registry = ExtensionRegistry::default();
        registry.register(Arc::new(PanicExt));

        let results = registry
            .dispatch(HookEvent::SessionStart, &ctx(HookEvent::SessionStart))
            .await;
        assert!(
            results.is_empty(),
            "非工具路径 panic 吞掉继续（不产出结果、不带崩轮次）"
        );
    }

    #[tokio::test]
    async fn same_id_registers_once() {
        let registry = ExtensionRegistry::default();
        assert!(registry.register(Arc::new(DenyRunCommand { reason: "a" })));
        assert!(
            !registry.register(Arc::new(DenyRunCommand { reason: "b" })),
            "同 id 重复注册必须被拒（幂等，装配重跑安全）"
        );
        assert_eq!(registry.len(), 1);
    }

    #[tokio::test]
    async fn hook_manager_merges_extension_results_before_command_hooks() {
        let mut manager = crate::hooks::HookManager::new();
        manager.register_extension(Arc::new(DenyRunCommand {
            reason: "扩展先拒"
        }));
        // 子进程命令钩子：固定输出 ok（不拒绝），验证它仍然执行且结果在扩展之后
        manager.register(crate::hooks::Hook {
            name: "echo-ok".to_string(),
            event: HookEvent::PreToolUse,
            hook_type: crate::hooks::HookType::Command,
            command: Some("echo ok".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            if_condition: None,
            enabled: true,
            status_message: None,
            timeout: Some(30),
            async_run: false,
            mode: Some(crate::hooks::HookMode::Gate),
        });

        let results = manager
            .execute_hooks(
                HookEvent::PreToolUse,
                &ctx_tool(HookEvent::PreToolUse, "run_command"),
            )
            .await;
        assert!(
            results.len() >= 2,
            "扩展结果 + 子进程结果都应在列表里: {results:?}"
        );
        assert_eq!(
            results[0].hook_name, "ext:deny-run-cmd",
            "扩展结果必须排在最前（可信级最高 + deny reason 先产出）"
        );
        assert!(
            results.iter().any(|r| r.hook_name == "echo-ok"),
            "子进程 Hook 仍然全部执行（不引入短路变更）"
        );
        // 批处理判定：任一 deny 即拒——SDK 未创造第二种拒绝语义
        let proceeds = crate::hooks::results_should_proceed(&results);
        assert!(!proceeds, "扩展的 deny 必须经同一批处理判定生效");
    }

    #[test]
    fn empty_registry_dispatch_is_noop() {
        let registry = ExtensionRegistry::default();
        // 同步上下文里用极小 runtime 探空表路径（不真正 await 等待）
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let results = rt.block_on(registry.dispatch(HookEvent::Stop, &ctx(HookEvent::Stop)));
        assert!(results.is_empty());
        assert!(registry.is_empty());
    }
}
