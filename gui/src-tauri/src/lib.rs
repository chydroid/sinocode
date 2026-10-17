// =============================================================================
// SinoCode GUI - Tauri 库入口
// =============================================================================
// Tauri 2.x 要求将命令定义在 lib.rs 中，main.rs 仅调用 lib::run()
// 本模块负责：
// 1. 定义 Tauri Commands（前端可调用的后端接口）
// 2. 管理应用状态（AppState）
// 3. 连接核心引擎（sinocode-core, sinocode-models, sinocode-tools 等）
// =============================================================================

use chrono::Datelike;
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tauri::{Emitter, Manager};
use tokio::sync::{mpsc, Mutex, RwLock};
use tracing_subscriber::prelude::*;

// 自动更新模块（单一状态源 + 原子 rename 下载落盘 + PowerShell 外部安装脚本）
mod feishu;
mod fs_watch;
mod instance;
mod plugin_catalog;
mod update;
mod window_registry;
pub use update::*;

// 核心引擎导入
use sinocode_core::agent::{
    AgentLoop, AgentOutput, AgentStreamEvent, ApprovalDecision, ToolErrorClass,
};
use sinocode_core::agent_mode::{AgentMode, ModeStateMachine, ModeTransition};
use sinocode_core::checkpoint::CheckpointManager;
use sinocode_core::config::{SinoCodeConfig, ProviderEntry};
use sinocode_core::config_watcher::ConfigWatcher;
use sinocode_core::persistent_memory::{MemoryCategory, MemoryEntry, PersistentMemoryStore};
use sinocode_core::session_store::{SessionData, SessionStore, SessionStoreSearcher};
use sinocode_core::slash_commands::{build_prompt as build_slash_prompt, SlashCommand};
use sinocode_core::subagent::SubagentManager;
use sinocode_models::provider::{create_provider, ModelProvider, ProviderConfig};
use sinocode_models::router::{ModelRouter, RouterConfig, AUTO_MODEL_SELECT};
use sinocode_models::types::{ChatMessage as ModelChatMessage, ChatRequest, EffortLevel};
use sinocode_plugins::runtime::{PluginRuntime, PluginRuntimeSkillLoader};
use sinocode_sandbox::config::SandboxConfig;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_sandbox::permission::{OperationRequest, OperationType, RiskLevel};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::mcp::{McpClient, McpServerConfig};
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;

// =============================================================================
// 前端数据结构
// =============================================================================

/// Agent 事件（推送到前端）
#[derive(Debug, Clone, Serialize)]
pub struct AgentEventData {
    /// 事件类型
    pub event_type: String,
    /// 所属会话 ID
    pub session_id: String,
    /// 事件数据
    pub data: serde_json::Value,
}

/// 构造推送给前端的 Agent 事件数据（AgentStreamEvent → AgentEventData）。
/// 主事件循环与任务完成后的排空模式共用同一构造，确保任何阶段转发的事件
/// 都携带完整字段——尤其 InferenceComplete.content（任务完成总结的权威完整
/// 正文）。v1.0.202 修复：此前排空模式对 Done/Error/SessionStats 之外的
/// 事件退化为空 data 转发，InferenceComplete 一旦落入排空窗口（任务收尾
/// 竞态），前端因 content 为空丢弃该事件，只能用丢片的 token 累积渲染，
/// 导致实时总结缺行且未格式化（重开会话从持久化事件重建才正常）。
/// R-v1.0.308：事件序列化的**唯一权威出口**。
///
/// 把 `AgentStreamEvent` 转成前端扁平事件对象 `{type, ...全字段}`。
/// 实时转发（`build_agent_event_data`）与会话重放（`get_session` / `restore_session`）
/// 全部共用本函数，保证同一事件在任何路径下字段全集完全一致——
/// 从机制上杜绝"同一事件两条序列化路径字段不一致"类问题反复出现
/// （此前实时路径漏发 error_message/created_at/source 等字段，重放路径缺失
/// 结构化字段，导致同一会话实时与重开显示不一致）。
fn agent_stream_event_json(event: &AgentStreamEvent) -> serde_json::Value {
    match event {
        AgentStreamEvent::User {
            content,
            images,
            created_at,
        } => serde_json::json!({
            "type": "user",
            "content": content,
            "images": images
                .iter()
                .map(|(media_type, data)| {
                    serde_json::json!({ "media_type": media_type, "data": data })
                })
                .collect::<Vec<_>>(),
            "created_at": created_at.map(|d| d.to_rfc3339()),
        }),
        AgentStreamEvent::Token(token) => serde_json::json!({
            "type": "token",
            "content": token,
        }),
        AgentStreamEvent::Thinking { content } => serde_json::json!({
            "type": "thinking",
            "content": content,
        }),
        AgentStreamEvent::StateChanged { from, to } => serde_json::json!({
            "type": "state_changed",
            "from": format!("{:?}", from),
            "to": format!("{:?}", to),
        }),
        AgentStreamEvent::InferenceComplete {
            content,
            has_tool_calls,
            prompt_tokens,
            completion_tokens,
            cost_usd,
            context_usage_ratio,
            context_capacity,
            model_name,
            created_at,
            ..
        } => serde_json::json!({
            "type": "inference_complete",
            "content": content,
            "has_tool_calls": has_tool_calls,
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "cost_usd": cost_usd,
            "context_usage_ratio": context_usage_ratio,
            "context_capacity": context_capacity,
            "model_name": model_name,
            "created_at": created_at.map(|d| d.to_rfc3339()),
        }),
        AgentStreamEvent::ToolCallStarted {
            call_id,
            tool_name,
            arguments,
        } => serde_json::json!({
            "type": "tool_call_started",
            "call_id": call_id,
            "tool_name": tool_name,
            "arguments": arguments,
            "tool_args": arguments,
        }),
        AgentStreamEvent::ToolCallFinished {
            call_id,
            tool_name,
            success,
            duration_ms,
            error_message,
            recoverable,
        } => {
            // R-v1.0.307/308：优先透传事件自带的 recoverable 分类（断路器/工具不存在/
            // ask_user 取消等精确值）；旧会话反序列化缺该字段（default=false）时，
            // 按 error_message 用 ToolErrorClass 分类兜底，保证可恢复错误中性展示。
            // 同一逻辑实时与重放共用（此前实时路径漏发 error_message 导致失败原因
            // 无法展示，只能显示路径兜底文案，是本次修复的根因）。
            let effective_recoverable = *recoverable
                || (!success
                    && error_message
                        .as_deref()
                        .map(ToolErrorClass::from_error_message)
                        .is_some_and(|c| c.is_recoverable()));
            serde_json::json!({
                "type": "tool_call_finished",
                "call_id": call_id,
                "tool_name": tool_name,
                "success": success,
                "duration_ms": duration_ms,
                "error_message": error_message,
                "recoverable": effective_recoverable,
            })
        }
        AgentStreamEvent::ToolExecuted {
            tool_name,
            result,
            is_error,
            async_pending,
        } => serde_json::json!({
            "type": "tool_executed",
            "tool_name": tool_name,
            "result": result,
            "is_error": is_error,
            "async_pending": async_pending,
        }),
        AgentStreamEvent::ApprovalRequired { tools } => serde_json::json!({
            "type": "approval_required",
            "tools": tools.iter().map(|(name, risk, args)| serde_json::json!({
                "tool_name": name,
                "risk_level": risk,
                "args": args,
            })).collect::<Vec<_>>(),
        }),
        AgentStreamEvent::PermissionRequired { tools } => serde_json::json!({
            "type": "permission_required",
            "tools": tools.iter().map(|(name, reason, args)| serde_json::json!({
                "tool_name": name,
                "reason": reason,
                "args": args,
            })).collect::<Vec<_>>(),
        }),
        AgentStreamEvent::CompactionPerformed {
            messages_before,
            messages_after,
            summary,
            source,
            ..
        } => serde_json::json!({
            "type": "compaction",
            "content": format!("上下文已自动压缩（{} 条消息 → {} 条消息），继续执行中...", messages_before, messages_after),
            "summary": summary.clone().unwrap_or_default(),
            "messages_before": messages_before,
            "messages_after": messages_after,
            // R23(#7): 透传被压缩的原始消息快照，供前端"查看被压缩的原始消息"懒加载展示
            "source": source,
        }),
        AgentStreamEvent::IterationProgress { current, max } => serde_json::json!({
            "type": "iteration_progress",
            "content": format!("迭代 {}/{}", current, max),
            "current": current,
            "max": max,
        }),
        AgentStreamEvent::TaskSteps { steps, current } => serde_json::json!({
            "type": "task_steps",
            "steps": steps,
            "current": current,
        }),
        AgentStreamEvent::Done { output } => {
            let content = match output {
                AgentOutput::Text(t) => t.clone(),
                AgentOutput::Error(e) => format!("[错误] {}", e),
                AgentOutput::ToolCalls(_) => "[工具调用]".to_string(),
                AgentOutput::ToolResult { tool_name, .. } => format!("[工具结果: {}]", tool_name),
            };
            serde_json::json!({
                "type": "done",
                "content": content,
            })
        }
        AgentStreamEvent::Error(msg) => serde_json::json!({
            "type": "error",
            "content": msg,
        }),
        AgentStreamEvent::Warning(msg) => serde_json::json!({
            "type": "warning",
            "content": msg,
        }),
        AgentStreamEvent::System(msg) => serde_json::json!({
            "type": "system",
            "content": msg,
        }),
        AgentStreamEvent::PlanGenerated { plan_path, content } => serde_json::json!({
            "type": "plan_generated",
            "plan_path": plan_path,
            "content": content,
        }),
        AgentStreamEvent::PlanApproved { steps } => serde_json::json!({
            "type": "plan_approved",
            "content": format!("计划已批准，{} 个步骤", steps),
            "steps": steps,
        }),
        AgentStreamEvent::PlanRejected => serde_json::json!({
            "type": "plan_rejected",
            "content": "计划已拒绝",
        }),
        AgentStreamEvent::ReviewStarted { dimension } => serde_json::json!({
            "type": "review_started",
            "content": format!("审查开始: {}", dimension),
            "dimension": dimension,
        }),
        AgentStreamEvent::ReviewCompleted {
            dimension,
            score,
            issue_count,
        } => serde_json::json!({
            "type": "review_completed",
            "content": format!("审查完成: {} (评分: {}, 问题: {})", dimension, score, issue_count),
            "dimension": dimension,
            "score": score,
            "issue_count": issue_count,
        }),
        AgentStreamEvent::ReviewSummary { markdown } => serde_json::json!({
            "type": "review_summary",
            "markdown": markdown,
        }),
        AgentStreamEvent::SimplifyStarted { file_path } => serde_json::json!({
            "type": "simplify_started",
            "content": format!("简化分析开始: {}", file_path),
            "file_path": file_path,
        }),
        AgentStreamEvent::SimplifyCompleted {
            file_path,
            suggestion_count,
            lines_savable,
        } => serde_json::json!({
            "type": "simplify_completed",
            "content": format!("简化分析完成: {} (建议: {}, 可节省: {} 行)", file_path, suggestion_count, lines_savable),
            "file_path": file_path,
            "suggestion_count": suggestion_count,
            "lines_savable": lines_savable,
        }),
        AgentStreamEvent::CommandOutput { stream_type, line } => serde_json::json!({
            "type": "command_output",
            "content": line,
            "stream_type": stream_type,
            "line": line,
        }),
        AgentStreamEvent::RuleTriggered {
            rule_name,
            matched_text,
            reminder,
            trigger_count,
        } => serde_json::json!({
            "type": "rule_triggered",
            "content": format!("规则 '{}' 触发（第{}次）: {}", rule_name, trigger_count, reminder),
            "rule_name": rule_name,
            "matched_text": matched_text,
            "reminder": reminder,
            "trigger_count": trigger_count,
        }),
        AgentStreamEvent::SessionStats {
            total_input_tokens,
            total_output_tokens,
            total_cost_usd,
            tool_call_count,
            per_tool_token_stats: _,
            iteration_count,
            elapsed_duration_ms,
        } => {
            let elapsed_str = if *elapsed_duration_ms > 0 {
                let total_secs = elapsed_duration_ms / 1000;
                let mins = total_secs / 60;
                let secs = total_secs % 60;
                format!("，任务耗时：{}分{}秒", mins, secs)
            } else {
                String::new()
            };
            serde_json::json!({
                "type": "session_stats",
                "content": format!("📊 本轮对话：输入{} / 输出{} tokens，估费¥{:.4}，{} 次工具调用、{} 轮迭代{}", fmt_num(total_input_tokens), fmt_num(total_output_tokens), total_cost_usd, tool_call_count, iteration_count, elapsed_str),
                "total_input_tokens": total_input_tokens,
                "total_output_tokens": total_output_tokens,
                "total_cost_usd": total_cost_usd,
                "tool_call_count": tool_call_count,
                "iteration_count": iteration_count,
                "elapsed_duration_ms": elapsed_duration_ms,
            })
        }
        AgentStreamEvent::InferenceStart {
            model_name,
            iteration,
            ..
        } => serde_json::json!({
            "type": "inference_start",
            "model_name": model_name,
            "iteration": iteration,
        }),
        AgentStreamEvent::StreamKeepalive { timestamp } => serde_json::json!({
            "type": "stream_keepalive",
            "timestamp": timestamp,
        }),
        // v1.0.433：并行子代理运行期进度。整批 run_subagents_parallel 结束前不发
        // tool_call_finished，前端那张卡片会一直停在「运行中...」；这两个事件
        // 把「谁跑完了 / 谁在干什么」实时推给前端（挂载到工具卡片内部，不新增消息）。
        AgentStreamEvent::SubagentProgress { name, completed, total, success, detail } => serde_json::json!({
            "type": "subagent_progress",
            "name": name,
            "completed": completed,
            "total": total,
            "success": success,
            "detail": detail,
        }),
        AgentStreamEvent::SubagentStep { name, completed, total, action } => serde_json::json!({
            "type": "subagent_step",
            "name": name,
            "completed": completed,
            "total": total,
            "action": action,
        }),
    }
}

/// 构造推送给前端的 Agent 事件数据（AgentStreamEvent → AgentEventData）。
/// 主事件循环与任务完成后的排空模式共用同一构造，确保任何阶段转发的事件
/// 都携带完整字段——尤其 InferenceComplete.content（任务完成总结的权威完整
/// 正文）。v1.0.202 修复：此前排空模式对 Done/Error/SessionStats 之外的
/// 事件退化为空 data 转发，InferenceComplete 一旦落入排空窗口（任务收尾
/// 竞态），前端因 content 为空丢弃该事件，只能用丢片的 token 累积渲染，
/// 导致实时总结缺行且未格式化（重开会话从持久化事件重建才正常）。
/// R-v1.0.308：字段全集统一取自 agent_stream_event_json，实时与重放不再漂移。
fn build_agent_event_data(session_id: &str, event: &AgentStreamEvent) -> AgentEventData {
    let mut value = agent_stream_event_json(event);
    let event_type = value
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("event")
        .to_string();
    if let serde_json::Value::Object(map) = &mut value {
        map.remove("type");
    }
    AgentEventData {
        session_id: session_id.to_string(),
        event_type,
        data: value,
    }
}

/// v1.0.410：在 GUI 层异步触发 Observer 类生命周期 hook（fire-and-forget）。
///
/// 用于 SessionStart/SessionStop 等发生在「两个 AgentLoop 之间」、core agent
/// 无法自行感知的事件（如新建/切换/加载会话）。hook 命令执行不阻塞会话操作，
/// 失败仅记录日志。
fn spawn_lifecycle_hook(
    app_state: &Arc<AppState>,
    event: sinocode_plugins::hooks::HookEvent,
    session_id: Option<String>,
) {
    let runtime = app_state.plugin_runtime.clone();
    tauri::async_runtime::spawn(async move {
        let manager = {
            let rt = runtime.read().await;
            rt.hook_manager().clone()
        };
        let mut context = sinocode_plugins::hooks::HookContext::new(event.clone());
        context.session_id = session_id;
        let results = {
            let hm = manager.read().await;
            hm.execute_hooks(event.clone(), &context).await
        };
        for r in &results {
            if !r.proceed {
                tracing::warn!(
                    "{:?} hook proceed=false（Observer，不阻断）: {}",
                    event,
                    r.reason.as_deref().unwrap_or("")
                );
            }
        }
    });
}

/// 聊天消息数据（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessageData {
    /// 角色：user / assistant / system / tool
    pub role: String,
    /// 消息内容
    pub content: String,
    /// 工具调用列表
    pub tool_calls: Option<Vec<ToolCallData>>,
}

/// 图像输入（前端粘贴的图像，Base64 编码）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ImageInput {
    /// MIME 类型，如 "image/png"、"image/jpeg"
    pub media_type: String,
    /// Base64 编码的图像数据（不含 data: 前缀）
    pub data: String,
}

/// E4: 排队的待处理消息
///
/// 当用户在 Agent 推理期间发送新消息时，消息会被入队，
/// 推理完成后自动处理队列中的下一条消息。
#[derive(Debug, Clone)]
pub struct QueuedMessage {
    /// 消息文本
    pub message: String,
    /// 附带图像（可选）
    pub images: Option<Vec<ImageInput>>,
    /// 指定模型（可选）
    pub model: Option<String>,
}

/// 工具调用数据（前端格式）
#[derive(Debug, Clone, Serialize)]
pub struct ToolCallData {
    /// 工具调用 ID
    pub id: String,
    /// 工具名称
    pub name: String,
    /// 工具参数（JSON 字符串）
    pub arguments: String,
}

/// 文件条目（前端格式）
#[derive(Serialize)]
struct FileEntry {
    /// 文件/目录名
    name: String,
    /// 完整路径
    path: String,
    /// 是否为目录
    is_dir: bool,
    /// 子条目（延迟加载）
    children: Option<Vec<FileEntry>>,
    /// 文件大小（字节），仅文件有
    size: Option<u64>,
}

// R11-F13: 删除未使用的 SessionInfo 死代码（会话元数据由 SessionMetadataFront 提供，后者已配置 camelCase）

/// 配置信息（前端格式）
#[derive(Serialize, Deserialize)]
struct AppConfig {
    model: String,
    #[serde(default)]
    default_model: String,
    default_provider: String,
    #[serde(default)]
    api_keys: HashMap<String, String>,
    theme: String,
    language: String,
    #[serde(default)]
    tool_permissions: HashMap<String, String>,
    #[serde(default)]
    allowed_commands: Vec<String>,
    #[serde(default)]
    trusted_tools: Vec<String>,
    #[serde(default)]
    network_enabled: bool,
    #[serde(default)]
    strict_mode: bool,
    #[serde(default)]
    plan_mode: bool,
    #[serde(default)]
    auto_approve_low_risk: bool,
    #[serde(default)]
    permission_mode: String,
    #[serde(default)]
    show_international_models: bool,
    #[serde(default)]
    max_iterations: usize,
    #[serde(default)]
    auto_review: bool,
    #[serde(default)]
    output_style: String,
    #[serde(default)]
    agent_effort_level: String,
    #[serde(default)]
    custom_instructions: String,
    #[serde(default)]
    server_host: String,
    #[serde(default)]
    server_port: u16,
    #[serde(default)]
    project_root: String,
    is_second_instance: bool,
    recent_projects: Vec<String>,
    #[serde(default)]
    context_window: usize,
    #[serde(default)]
    inference_timeout_secs: u64,
    #[serde(default)]
    agent_timeout_secs: u64,
    #[serde(default)]
    compaction_threshold: usize,
    #[serde(default)]
    stream_idle_timeout_secs: u64,
    #[serde(default)]
    thinking_only_timeout_secs: u64,
    #[serde(default)]
    no_content_wall_clock_timeout_secs: u64,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    extended_thinking_enabled: bool,
    #[serde(default)]
    thinking_effort_level: String,
    #[serde(default)]
    auto_lint_after_edit: bool,
    #[serde(default)]
    auto_test_after_edit: bool,
    #[serde(default)]
    auto_commit_after_task: bool,
    #[serde(default)]
    auto_fix_after_edit: bool,
    #[serde(default)]
    simple_model: String,
    #[serde(default)]
    complex_model: String,
    #[serde(default)]
    reasoning_preview_len: usize,
    #[serde(default)]
    collapse_completed_process: bool,
}

/// 聊天请求（前端格式）
#[derive(Deserialize)]
struct FrontendChatRequest {
    message: String,
    model: Option<String>,
}

/// 聊天响应
#[derive(Serialize)]
struct ChatResponse {
    reply: String,
    model: String,
    tokens_used: u32,
}

/// 工具信息
#[derive(Serialize)]
struct ToolInfo {
    name: String,
    description: String,
    parameters: serde_json::Value,
    risk_level: String,
    category: String,
    permission_policy: String,
}

/// 执行工具请求
#[derive(Deserialize)]
struct ExecuteToolRequest {
    tool_name: String,
    arguments: serde_json::Value,
}

/// 执行工具响应
#[derive(Serialize)]
struct ExecuteToolResponse {
    result: serde_json::Value,
    success: bool,
}

/// 内联补全请求（前端格式）
#[derive(Deserialize)]
struct InlineCompletionRequest {
    file_path: String,
    content: String,
    cursor_line: usize,
    cursor_column: usize,
    language: Option<String>,
    context_lines: Option<usize>,
}

/// 内联补全响应（前端格式）
#[derive(Serialize)]
struct InlineCompletionResponse {
    completion: String,
    confidence: f64,
    model: String,
    latency_ms: u64,
}

/// 会话元数据（前端格式）
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionMetadataFront {
    id: String,
    title: Option<String>,
    created_at: String,
    updated_at: String,
    status: String,
    message_count: usize,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_session_id: Option<String>,
    /// v1.0.442：所属项目文件夹名（如 `novel_reader`）。
    ///
    /// 跨项目的「会话历史」面板用它给每条会话加前缀，避免同一个列表里
    /// 分不清哪几条属于当前项目、哪几条来自别的项目。
    #[serde(skip_serializing_if = "Option::is_none")]
    project_folder: Option<String>,
}

/// 项目文件信息（用于 @file 引用补全）
#[derive(Serialize)]
struct ProjectFile {
    /// 相对路径（使用 / 分隔符）
    path: String,
    /// 文件名
    name: String,
}

#[derive(Deserialize)]
struct InlineEditRequest {
    file_path: String,
    selected_text: String,
    instruction: String,
    language: Option<String>,
}

/// 诊断信息（编辑器波浪线 + 问题面板）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticInfo {
    severity: String,
    message: String,
    line: u32,
    column: u32,
    end_line: u32,
    end_column: u32,
    code: Option<String>,
    /// R9-F13: 文件路径（前端 DiagnosticItem 接口要求此字段）
    file_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplacePreview {
    file_path: String,
    line: u32,
    old_text: String,
    new_text: String,
}

/// 插件信息（前端格式）
#[derive(Serialize)]
struct PluginInfo {
    name: String,
    description: String,
    enabled: bool,
    /// 分类：command / subagent / skill / hook
    category: String,
    /// 来源：local / registry / git
    source: String,
    /// 版本
    version: String,
}

/// 已安装技能简报（供输入框 @技能 引用补全，R-FIX-2026-10-12）
#[derive(Serialize)]
struct SkillBrief {
    name: String,
    description: String,
}

/// 仪表盘统计
#[derive(Serialize)]
struct DashboardStats {
    token_usage: TokenUsageStats,
    tasks: Vec<TaskInfo>,
    cost: CostEstimate,
    recent_activities: Vec<ActivityRecord>,
    /// 工具使用统计（来自会话事件中的真实工具调用记录）
    #[serde(default)]
    tool_usage: Vec<ToolUsageEntry>,
    /// 平均推理响应时间（毫秒），来自事件时间戳；无数据时为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avg_response_ms: Option<f64>,
    /// 输出速度（TPS，tok/s）：仅统计有完整推理时长的输入/输出；
    /// 口径 = 推理输出 token 合计 / 推理总时长(秒)，与 avg_response_ms 同源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tps: Option<f64>,
}

/// 工具使用统计条目
#[derive(Serialize, Clone)]
struct ToolUsageEntry {
    name: String,
    count: u64,
}

/// Token 使用统计。
///
/// `today/week/month` 为各区间输入+输出总 Token；另带每个区间的
/// 输入/输出/缓存命中与按模型拆分，供仪表盘"今日/本周/本月"卡片点击切换后，
/// 下方"输入/输出分配 / 输入命中 / 按模型分类"随所选区间联动。
///
/// **区间归属以 Token 实际消耗时刻（每条 InferenceComplete 的 created_at）为准**，
/// 而非会话创建时间——否则跨天续用的会话会让"今日"长期为 0。
#[derive(Serialize)]
struct TokenUsageStats {
    today: u64,
    week: u64,
    month: u64,
    today_input: u64,
    today_output: u64,
    #[serde(default)]
    today_cache_read: u64,
    week_input: u64,
    week_output: u64,
    #[serde(default)]
    week_cache_read: u64,
    month_input: u64,
    month_output: u64,
    #[serde(default)]
    month_cache_read: u64,
    today_models: HashMap<String, u64>,
    week_models: HashMap<String, u64>,
    month_models: HashMap<String, u64>,
}

/// 任务信息
#[derive(Serialize)]
struct TaskInfo {
    id: String,
    description: String,
    status: String,
    tokens_used: u64,
    created_at: String,
}

/// 用量核算统计（来自持久账本 `usage_accounting`，权威每日 JSONL + SQLite 投影）
#[derive(Serialize)]
struct UsageAccountingStats {
    today_input: u64,
    today_output: u64,
    today_cost: f64,
    month_date: String,
    month_input: u64,
    month_output: u64,
    month_cost: f64,
    all_input: u64,
    all_output: u64,
    all_cost: f64,
    /// 缓存命中的输入 Token（总计）
    cache_hit: u64,
    /// 缓存未命中的输入 Token（总计）
    cache_miss: u64,
    /// 按模型聚合（含 provider 与成本）
    by_model: Vec<ModelUsageEntry>,
}

/// 单模型用量条目
#[derive(Serialize)]
struct ModelUsageEntry {
    model: String,
    provider: String,
    prompt: u64,
    completion: u64,
    cost_usd: f64,
}

/// 成本估算
#[derive(Serialize)]
struct CostEstimate {
    today: f64,
    week: f64,
    month: f64,
    budget: Option<f64>,
    currency: String,
}

/// 活动记录
#[derive(Serialize)]
struct ActivityRecord {
    id: String,
    action: String,
    target: String,
    timestamp: String,
    tokens_used: u64,
}

/// 文件内容搜索结果
#[derive(Serialize)]
struct GrepResult {
    path: String,
    line: usize,
    preview: String,
}

/// Skill 搜索缓存类型
pub(crate) type SkillSearchCache =
    Arc<RwLock<HashMap<String, (std::time::Instant, Vec<SkillSearchResult>)>>>;

/// Skill 搜索结果
#[derive(Serialize, Clone, Debug)]
pub(crate) struct SkillSearchResult {
    /// Skill 名称
    name: String,
    /// Skill 描述
    description: String,
    /// 分类标签
    tags: Vec<String>,
    /// 触发条件
    triggers: Vec<String>,
    /// 匹配类型（name/tag/trigger/description）
    match_type: String,
}

/// MCP 服务器状态
#[derive(Serialize)]
struct McpServerStatus {
    /// 服务器名称
    name: String,
    /// 是否已连接
    connected: bool,
    /// 工具数量
    tool_count: usize,
    /// 传输类型 ("stdio" or "http")
    transport: String,
    /// 响应延迟（毫秒），仅连接成功时有值
    latency_ms: Option<u64>,
    /// 健康状态（watchdog 标记，false 表示最近健康检查失败）
    healthy: bool,
    /// 是否为用户按需 MCP（启用但空闲时 connected=false）
    on_demand: bool,
}

// =============================================================================
// 应用状态
// =============================================================================

/// 应用全局状态
///
/// 持有所有核心引擎组件的引用，通过 Tauri 的 State 管理共享给 Commands。
#[derive(Clone)]
pub struct AppState {
    /// 全局配置
    pub config: Arc<RwLock<SinoCodeConfig>>,
    /// 会话存储
    pub session_store: Arc<SessionStore>,
    /// 模型路由器
    pub router: Arc<RwLock<ModelRouter>>,
    /// 工具执行器
    pub executor: Arc<ToolExecutor>,
    /// 沙箱守卫
    pub sandbox_guard: Arc<RwLock<SandboxGuard>>,
    /// 插件运行时
    pub plugin_runtime: Arc<RwLock<PluginRuntime>>,

    // ── Agent 集成字段 ──
    /// 当前会话的消息历史
    pub current_messages: Arc<RwLock<Vec<ModelChatMessage>>>,
    /// 当前会话 ID
    pub current_session_id: Arc<RwLock<Option<String>>>,
    /// 当前 Agent 运行期间收集的事件（供周期/停止时保存会话快照）
    /// 由 send_message 写入，stop_inference 读取用于中断前保存进度
    pub current_events: Arc<RwLock<Vec<AgentStreamEvent>>>,
    /// R9-F11: 当前会话元数据（resume_session 时从 SessionData 同步）
    pub current_session_meta: Arc<RwLock<Option<sinocode_core::session::SessionMeta>>>,
    /// 当前运行的 Agent 任务句柄（用于取消）
    pub agent_handle: Arc<RwLock<Option<tauri::async_runtime::JoinHandle<()>>>>,
    /// 审批决定发送端
    pub approval_tx: Arc<RwLock<Option<mpsc::Sender<ApprovalDecision>>>>,
    /// ask_user 用户输入发送端（前端提交用户回答用）
    pub user_input_tx: Arc<RwLock<Option<mpsc::Sender<String>>>>,
    /// Agent 取消令牌（与 AgentLoop.cancellation_token 共享同一状态）
    /// 在 send_message 中创建 agent 后 clone 存入此处，
    /// cancel_chat 调用 token.cancel() 触发 WaitingApproval 优雅退出
    pub cancel_token: Arc<RwLock<Option<tokio_util::sync::CancellationToken>>>,
    /// 当前思考级别
    pub effort_level: Arc<RwLock<EffortLevel>>,
    /// MCP 客户端列表（共享，与 ToolExecutor/AgentLoop 共用同一 Arc）
    /// 每个 McpClient 独立包装在 Arc<Mutex<>> 中，支持细粒度并发
    pub mcp_clients: sinocode_tools::mcp::SharedMcpClients,
    /// 用户 MCP 按需连接中枢：启用的 MCP 启动不拉起，首次工具调用冷启动，
    /// 空闲超时（默认 300s，SINOCODE_MCP_IDLE_TIMEOUT_SECS 可覆盖）自动停用
    pub lazy_mcp: Arc<sinocode_tools::lazy_user_mcp::LazyUserMcpHub>,
    /// 子代理管理器（用于 task 工具、Review/Simplify 等子代理功能）
    pub subagent_manager: Arc<RwLock<Option<Arc<SubagentManager>>>>,
    /// Skill 搜索缓存（query → (timestamp, results)），TTL 5 分钟
    pub(crate) skill_search_cache: SkillSearchCache,
    /// 发送消息锁（防止并发 send_message 导致竞态条件）
    pub send_lock: Arc<tokio::sync::Mutex<()>>,
    /// E4: 待处理消息队列（FIFO）— 推理期间用户发送的消息会被排队，推理完成后自动处理
    pub pending_messages: Arc<tokio::sync::Mutex<VecDeque<QueuedMessage>>>,
    /// 检查点回调（跨会话共享，用于 DiffViewer 和回滚）
    pub checkpoint_callback:
        Arc<RwLock<Option<Arc<sinocode_core::checkpoint::CheckpointCallbackWrapper>>>>,
    /// 项目根目录（用于检查点管理器初始化）
    pub project_root: Arc<RwLock<String>>,
    /// v1.0.370: 启动时命令行 --project-root 参数的值（如果有）
    /// setup emit 和前端 useEffect 存在 race condition；
    /// 前端 mount 后可主动 query 此字段作为兜底
    /// 在 setup 钩子中由 run() 里解析到的 cli_project_root 写入
    pub cli_pending_project_root: Arc<RwLock<Option<String>>>,
    is_second_instance: bool,
    // ── 借鉴 MiMo-Code 的新增模块 ──
    /// 仪表盘 session 级增量缓存（用 metadata.updated_at 校验）
    pub dashboard_session_cache: Arc<tokio::sync::Mutex<HashMap<String, DashboardSessionCache>>>,
    /// 持久化记忆存储（SQLite FTS5 + Markdown 双层存储）
    pub memory_store: Arc<RwLock<PersistentMemoryStore>>,
    /// Agent 模式状态机（Build/Plan/Compose/Review/Debug）
    pub mode_state: Arc<RwLock<ModeStateMachine>>,
    /// R21-FIX-004: 当前会话 Agent 运行时迭代计数（用于保存到 session 以恢复状态栏 Iter）
    pub current_iteration_count: Arc<RwLock<usize>>,
    /// R21-FIX-001: 当前会话工具调用决策状态（call_id → "accepted"/"rejected"）
    pub current_tool_call_decisions: Arc<RwLock<std::collections::HashMap<String, String>>>,
    /// M14: 配置文件热重载监听器（持有 notify watcher，drop 即停止监听）
    /// 通过 `Arc<Mutex<Option<ConfigWatcher>>>` 包装，便于在运行时替换或停止
    pub config_watcher: Arc<std::sync::Mutex<Option<ConfigWatcher>>>,
    /// G6: AppHandle 延迟注入槽位
    /// AppState::new 在 tauri::Builder 构建之前执行（block_on），此时无法获取
    /// AppHandle。通过此槽位在 tauri setup 钩子中延迟注入，使配置热重载任务
    /// 可以 emit 事件到前端。
    pub app_handle: Arc<std::sync::RwLock<Option<tauri::AppHandle>>>,

    /// 配置保存串行化互斥锁
    ///
    /// 前端「保存模型」时通过 Promise.allSettled 并发发出多个 set_config 命令，
    /// 每个命令都会写入同一个临时文件 config.toml.tmp 再改名。Windows 下并发
    /// 写同一临时文件会导致后续 rename 找不到源文件而保存失败。此锁串行化
    /// 「读-改-写-保存」流程，保证配置文件不被并发写坏。
    pub config_save_mutex: Arc<tokio::sync::Mutex<()>>,
    /// R21: HTML 文件预览临时 http 服务器句柄（关闭预览时 abort，切换/关 tab 时清理）
    pub(crate) preview_server: Arc<tokio::sync::Mutex<Option<PreviewServerHandle>>>,
    /// 当前会话的上下文快照（用于持久化）
    ///
    /// 在 AgentLoop 运行期间创建并保存，用于在关闭软件时保存上下文状态，
    /// 当软件重新打开时读取并恢复上下文状态，确保上下文压缩信息不会丢失。
    pub context_snapshot: Arc<RwLock<Option<sinocode_core::context::ContextSnapshot>>>,
    pub feishu_bridge: Arc<feishu::FeishuBridge>,

    /// 当前会话的插件按需 MCP 连接中枢（切换会话时旧 Hub 被 deactivate）
    pub on_demand_session: plugin_catalog::OnDemandSession,
    /// 最近一次调和得到的按需 MCP 表（包名 → 服务器）
    pub on_demand_table: Arc<RwLock<plugin_catalog::OnDemandTable>>,
}

// =============================================================================
// Dashboard session 级增量缓存（v1.0.310）
// =============================================================================

/// 单个 session 的仪表盘派生数据缓存
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DashboardSessionCache {
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub tokens: (u64, u64),
    pub tool_usage: HashMap<String, u64>,
    pub tool_activities: Vec<(String, String, chrono::DateTime<chrono::Utc>)>,
    pub response_total_ms: f64,
    pub response_count: u64,
    /// 推理时段的输出 token 合计（仅统计有 start/complete 完整时长的推理），
    /// 用于计算输出速度 TPS = output_tokens / (推理总时长秒)。
    #[serde(default)]
    pub response_output_tokens: u64,
}

/// R21: HTML 预览临时 http 服务器句柄
///
/// 仅绑定 127.0.0.1 随机端口，服务该 HTML 文件所在目录（使相对引用的 CSS/JS/图片
/// 可再生），并在关闭预览时 abort 底层的 tokio 任务以释放端口。
struct PreviewServerHandle {
    /// 服务器运行任务（abort 即停止）
    task: tauri::async_runtime::JoinHandle<()>,
}

/// 根据沙箱网络/严格模式配置与项目根目录构建沙箱配置
///
/// 打开或恢复项目目录后，将项目根目录加入 `allowed_paths`，使项目内文件操作自动放行
/// （类似 VS Code 信任当前文件夹）。未设置项目根目录时回退到默认的 `.`。
/// 格式化数字为千分位字符串（如 1234567 -> "1,234,567"）
fn fmt_num(n: &u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut result = String::with_capacity(len + len / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(*b as char);
    }
    result
}
fn build_sandbox_config(
    network_enabled: bool,
    strict_mode: bool,
    project_root: &str,
) -> SandboxConfig {
    let mut base = SandboxConfig {
        network_enabled,
        strict_mode,
        allowed_paths: vec![std::path::PathBuf::from(".")],
        ..Default::default()
    };
    if !project_root.is_empty() && project_root != "." {
        base.allowed_paths = vec![std::path::PathBuf::from(project_root)];
    }
    base
}

impl AppState {
    /// 初始化应用状态
    ///
    /// 加载配置、创建各核心组件。如果部分组件初始化失败，
    /// 使用降级方案（空实例）确保应用可以启动。
    pub async fn new(is_second_instance: bool) -> Result<Self, String> {
        // 加载配置
        let mut config = SinoCodeConfig::load();
        // 第二个窗口实例：不恢复上一个窗口正在使用的项目，显示空项目状态
        // v1.0.368 加固：不用 "."（可能是 C:\ 或含巨型 target 目录的项目根），
        // 用系统临时目录确保 PluginRuntime::new 不会递归扫描大目录导致栈溢出 / OOM
        let working_dir: String = if is_second_instance {
            config.general.project_root = None;
            let temp = std::env::temp_dir().join("sinocode_second_instance");
            // 确保目录存在——PluginRuntime::new 需要它（虽内部会 gracefully fallback，
            // 但提前创建能避免多余的 "目录不存在" warn 日志）
            let _ = std::fs::create_dir_all(&temp);
            temp.to_string_lossy().to_string()
        } else {
            config
                .general
                .project_root
                .clone()
                .unwrap_or_else(|| ".".to_string())
        };

        // 创建模型路由器（空，后续通过 rebuild_router 填充）
        // 遗留代码仅注册 openai/custom 类型，已移除；rebuild_router 支持全量提供商类型
        let router = ModelRouter::new();

        // 创建插件运行时（需在 ToolContext 之前创建，以便注入 skill_loader）
        let project_root = std::path::PathBuf::from(&working_dir);
        // 项目内旧版 .cncoder/ 目录（含 CNCODER.md）一次性改名
        sinocode_core::legacy_compat::migrate_legacy_project_dir(&project_root);
        let plugin_runtime = PluginRuntime::new(project_root).await.unwrap_or_else(|e| {
            tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
            PluginRuntime::empty(std::path::PathBuf::from(&working_dir))
        });
        let plugin_runtime: Arc<RwLock<PluginRuntime>> = Arc::new(RwLock::new(plugin_runtime));

        // 创建工具执行器（注入 skill_loader，使 read_file 的 skill:// URI 与
        // Skill 元数据提示可用）
        let registry = Arc::new(ToolRegistry::default());

        // v1.0.405：按需注册会话历史工具。GUI 入口下方会注入
        // SessionStoreSearcher（session_history_searcher: Some），
        // list_sessions / read_session_history 在 GUI 中真实可用，故在此注册；
        // CLI/server/headless 入口未接线（searcher=None，调用必败），不注册。
        if let Err(e) = registry.register_session_tools() {
            tracing::warn!("会话历史工具注册失败: {}", e);
        }

        // 注册运行时宿主扩展声明的自定义工具（差距 F：registerTool 落地）
        let extension_tools = plugin_runtime.read().await.extension_tools();
        if !extension_tools.is_empty() {
            if let Err(e) = registry.register_custom_tools(&extension_tools) {
                tracing::warn!("注册宿主扩展自定义工具失败: {}", e);
            } else {
                tracing::info!("已注册 {} 个宿主扩展自定义工具", extension_tools.len());
            }
        }

        // 提前创建 SessionStore：ToolContext 需注入 SessionStoreSearcher
        let session_store_raw = SessionStore::default_path().unwrap_or_else(|e| {
            tracing::error!("默认会话存储初始化失败，降级到系统临时目录: {}", e);
            let fallback_dir = std::env::temp_dir().join("sinocode_sessions_fallback");
            SessionStore::new(fallback_dir)
        });
        let session_store = Arc::new(session_store_raw);

        // 创建会话历史检索器，注入 ToolContext
        let history_searcher = Arc::new(SessionStoreSearcher::new(session_store.clone()));

        let tool_context = ToolContext {
            working_dir: working_dir.clone(),
            plan_mode: Arc::new(std::sync::RwLock::new(false)),
            skip_approval: false,
            permission_mode: Arc::new(std::sync::RwLock::new(config.agent.permission_mode.clone())),
            timeout_ms: 30_000,
            max_file_read_size: 10 * 1024 * 1024,
            command_timeout_secs: 120,
            command_idle_timeout_secs: Arc::new(std::sync::RwLock::new(
                config.agent.command_idle_timeout_secs,
            )),
            os_sandbox_config: None,
            checkpoint_callback: Arc::new(std::sync::RwLock::new(None)),
            session_history_searcher: Some(history_searcher),
            skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(
                plugin_runtime.clone(),
            ))),
            output_callback: Arc::new(std::sync::RwLock::new(None)),
            allowed_commands: if config.general.allowed_commands.is_empty() {
                None
            } else {
                Some(config.general.allowed_commands.clone())
            },
            allowed_commands_override: Arc::new(std::sync::RwLock::new(None)),
            session_allowed_commands: Arc::new(std::sync::RwLock::new(
                std::collections::HashSet::new(),
            )),
            tool_timeouts: Default::default(),
            permission_rules: Default::default(),
            protected_files: Default::default(),
            runtime_overrides: Default::default(),
            // v1.0.437：路径白名单（用户逐条确认，默认空）
            path_allowlist: Default::default(),
            // v1.0.437：调用方工具白名单（子代理隔离用，默认不限制）
            caller_tool_allowlist: Default::default(),
            current_tool_name: Default::default(),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            stdin_request_tx: None,
            file_fingerprints: Default::default(),
        };

        // 创建共享的 MCP 客户端列表（与 ToolExecutor/AgentLoop 共用同一 Arc）
        let mcp_clients: sinocode_tools::mcp::SharedMcpClients = Arc::new(Mutex::new(Vec::new()));

        let mut executor = ToolExecutor::new_with_policy(
            registry,
            tool_context,
            if config.agent.strict_tool_param_validation {
                sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
            } else {
                sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
            },
        );
        // R13-DEP-009：应用入口显式开启 script store 的跨进程持久化。
        // 库层 `ToolExecutor::new` 有 100+ 调用点（含全部单元测试），
        // 默认落盘会污染开发者真实数据，故必须由应用层决定。
        executor.enable_script_store_persistence();
        let executor = Arc::new(executor);
        // set_mcp_clients 使用 &self（内部可变性），无需 Arc::get_mut
        executor.set_mcp_clients(mcp_clients.clone());

        // 用户 MCP 按需中枢：启动不连接，首次调用冷启动，空闲自动停用。
        // 超时默认 300s，可用环境变量 SINOCODE_MCP_IDLE_TIMEOUT_SECS 覆盖（60..=3600）。
        let idle_timeout = std::env::var("SINOCODE_MCP_IDLE_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(std::time::Duration::from_secs)
            .unwrap_or_else(|| std::time::Duration::from_secs(300));
        let idle_timeout = idle_timeout.clamp(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(3600),
        );
        let lazy_mcp = sinocode_tools::lazy_user_mcp::LazyUserMcpHub::new(idle_timeout);
        executor.set_lazy_user_mcp_hub(lazy_mcp.clone());

        // 创建子代理管理器（需要 provider 和 executor）
        // 如果没有配置 provider，则 subagent_manager 为 None，task 工具将不可用
        let subagent_manager: Option<Arc<SubagentManager>> = {
            let default_provider_name = router.default_provider_name();
            if let Some(name) = default_provider_name {
                if let Some(provider) = router.get_provider(name) {
                    let manager = SubagentManager::new(provider.clone(), executor.clone());
                    tracing::info!("子代理管理器已初始化（provider: {}）", name);
                    Some(Arc::new(manager))
                } else {
                    None
                }
            } else {
                None
            }
        };

        // v1.0.405：run_subagents_parallel 按需注册——仅在 SubagentManager
        // 已创建（默认 provider 已配置）时注册。未接线时 tools crate 内只有
        // "子代理管理器未初始化"的失败存根，注册即必败，故不注册。
        // registry 已移入 executor，经 executor.registry() 共享访问。
        if subagent_manager.is_some() {
            if let Err(e) = executor.registry().register_subagent_tools() {
                tracing::warn!("子代理工具注册失败: {}", e);
            }
        }

        // 创建会话存储
        //
        // 创建沙箱守卫
        // 启动时若已配置项目根目录，将其加入 allowed_paths，授予默认沙箱权限
        let startup_root = config.general.project_root.clone().unwrap_or_default();
        let sandbox_config = build_sandbox_config(
            config.sandbox.network_enabled,
            config.sandbox.strict_mode,
            &startup_root,
        );
        let mut sandbox_guard = SandboxGuard::new(sandbox_config);
        // 加载持久化审批规则（`~/.sinocode/approval_rules.json`），使"始终允许"的命令重启后仍生效
        sandbox_guard
            .permissions_mut()
            .load_persistent_rules(&startup_root);

        // 初始化持久化记忆存储（SQLite FTS5 + Markdown 双层存储）
        // 存储路径：<project_root>/.sinocode/memory/
        //
        // Bug Critical 修复：原先降级失败时使用 `.expect()` 直接 panic，
        // 会让 GUI 启动崩溃。改为继续降级到完全内存的空存储。
        let memory_store = {
            let memory_dir = std::path::PathBuf::from(&working_dir)
                .join(".sinocode")
                .join("memory");
            PersistentMemoryStore::open(&memory_dir).unwrap_or_else(|e| {
                tracing::warn!("持久化记忆存储初始化失败，使用降级方案（临时目录）: {}", e);
                let fallback_dir = std::env::temp_dir().join("sinocode_memory");
                PersistentMemoryStore::open(&fallback_dir).unwrap_or_else(|e2| {
                    tracing::error!("降级记忆存储初始化也失败，使用空存储: {}", e2);
                    // 兜底：使用一个保证存在的临时目录（每次启动新建）
                    let last_resort =
                        std::env::temp_dir().join(format!("sinocode_memory_{}", std::process::id()));
                    PersistentMemoryStore::open(&last_resort).unwrap_or_else(|e3| {
                        tracing::error!("记忆存储完全初始化失败，最终降级为内存空实例: {}", e3);
                        // R15-F3: open_in_memory 返回 Result。
                        // 若内存 SQLite 也失败，说明 SQLite 库本身损坏，整个应用无法运行。
                        PersistentMemoryStore::open_in_memory().unwrap_or_else(|e4| {
                            panic!(
                                "SQLite 内存数据库初始化失败，应用无法继续运行: {} | 原始错误: {}",
                                e4, e3
                            )
                        })
                    })
                })
            })
        };

        // 初始化 Agent 模式状态机（默认 Build 模式）
        let mode_state = ModeStateMachine::new();

        // R21-FIX-004/001: 初始化运行时迭代计数和工具决策状态
        let current_iteration_count = Arc::new(RwLock::new(0usize));
        let current_tool_call_decisions = Arc::new(RwLock::new(std::collections::HashMap::<
            String,
            String,
        >::new()));

        // 借鉴 jcode `prune_old_backups`：启动时后台清理过期 .bak 备份（保留 30 天）
        session_store.spawn_backup_prune_task(30);

        // v1.0.410 修复：状态栏思考级别必须从配置初始化。
        // 旧实现硬编码 Medium，且每次发消息无条件 set_effort_level 覆盖 agent，
        // 导致设置页关闭扩展思考/修改深度后下一轮被重置为 enabled+Medium。
        let initial_effort = if config.agent.extended_thinking.enabled {
            config.agent.extended_thinking.effort_level.clone()
        } else {
            EffortLevel::None
        };

        let app_state = Self {
            config: Arc::new(RwLock::new(config)),
            session_store,
            router: Arc::new(RwLock::new(router)),
            executor,
            sandbox_guard: Arc::new(RwLock::new(sandbox_guard)),
            plugin_runtime,
            // Agent 集成字段
            current_messages: Arc::new(RwLock::new(Vec::new())),
            current_session_id: Arc::new(RwLock::new(None)),
            current_events: Arc::new(RwLock::new(Vec::new())),
            current_session_meta: Arc::new(RwLock::new(None)),
            agent_handle: Arc::new(RwLock::new(None)),
            approval_tx: Arc::new(RwLock::new(None)),
            user_input_tx: Arc::new(RwLock::new(None)),
            cancel_token: Arc::new(RwLock::new(None)),
            effort_level: Arc::new(RwLock::new(initial_effort)),
            mcp_clients,
            lazy_mcp,
            subagent_manager: Arc::new(RwLock::new(subagent_manager)),
            skill_search_cache: Arc::new(RwLock::new(HashMap::new())),
            send_lock: Arc::new(tokio::sync::Mutex::new(())),
            pending_messages: Arc::new(tokio::sync::Mutex::new(VecDeque::new())),
            checkpoint_callback: Arc::new(RwLock::new(None)),
            project_root: Arc::new(RwLock::new(".".to_string())),
            cli_pending_project_root: Arc::new(RwLock::new(None)),
            is_second_instance,
            // 借鉴 MiMo-Code 的新增模块
            memory_store: Arc::new(RwLock::new(memory_store)),
            mode_state: Arc::new(RwLock::new(mode_state)),
            current_iteration_count,
            current_tool_call_decisions,
            config_watcher: Arc::new(std::sync::Mutex::new(None)),
            config_save_mutex: Arc::new(tokio::sync::Mutex::new(())),
            app_handle: Arc::new(std::sync::RwLock::new(None)),

            preview_server: Arc::new(tokio::sync::Mutex::new(None)),
            context_snapshot: Arc::new(RwLock::new(None)),
            feishu_bridge: Arc::new(feishu::FeishuBridge::new()),
            on_demand_session: Arc::new(RwLock::new(None)),
            on_demand_table: Arc::new(RwLock::new(HashMap::new())),
            dashboard_session_cache: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        };

        // 启动时重建路由器，注册所有已配置的提供商（支持全量提供商类型）
        // 此前遗留代码仅注册 openai/custom，导致重启后 deepseek/anthropic 等提供商丢失
        app_state.rebuild_router().await;

        // ── M14: 启动配置文件热重载监听 ──
        // 监听 config.toml 变更，自动重载 config 并调用 rebuild_router 重建派生组件
        app_state.start_config_watcher();

        Ok(app_state)
    }

    /// M14: 启动配置文件热重载监听
    ///
    /// 监听 config.toml 变更，自动重载并调用 `rebuild_router()` 重建派生组件。
    /// 如果找不到配置文件，跳过监听（不影响应用启动）。
    fn start_config_watcher(&self) {
        let config_path = match SinoCodeConfig::find_config_file() {
            Some(path) => path,
            None => {
                tracing::info!("未找到配置文件，GUI 配置热重载未启用");
                return;
            }
        };

        let initial_config = self
            .config
            .try_read()
            .map(|c| c.clone())
            .unwrap_or_default();
        let (watcher, mut rx) = ConfigWatcher::start(config_path.clone(), initial_config);

        // 将 watcher 存入 AppState 字段，确保存活到应用退出
        {
            // poisoning 恢复：若另一线程 panic 毒化 Mutex，仍取出 guard 继续执行
            // （GUI 启动期间不应因单点 panic 级联崩溃整个进程）
            let mut slot = self
                .config_watcher
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(watcher);
        }

        let app_state = self.clone();
        // R16-DEEP-035: 统一使用 tauri::async_runtime::spawn
        tauri::async_runtime::spawn(async move {
            tracing::debug!("GUI 配置热重载任务已启动，监听: {:?}", config_path);
            while rx.changed().await.is_ok() {
                let new_config = rx.borrow().clone();
                tracing::info!("GUI 收到配置热重载通知");

                // 1. 更新 config
                {
                    let mut cfg = app_state.config.write().await;
                    *cfg = new_config.clone();
                }

                // 2. 重建 router（rebuild_router 内部会重建 SubagentManager）
                app_state.rebuild_router().await;
                tracing::info!("GUI 配置热重载：router 已重建");

                // 3. M14 加固：重建 sandbox_guard
                // 此前遗漏此步骤，导致用户修改 sandbox.network_enabled / sandbox.strict_mode
                // 后 GUI 的 sandbox_guard 仍是旧配置，热重载对沙箱行为无效。
                // 与 server main.rs 的 reload 逻辑对齐。
                // 同时将项目根目录纳入 allowed_paths，授予默认沙箱权限。
                let reload_root = new_config.general.project_root.clone().unwrap_or_default();
                let new_sandbox_config = build_sandbox_config(
                    new_config.sandbox.network_enabled,
                    new_config.sandbox.strict_mode,
                    &reload_root,
                );
                {
                    let mut guard = app_state.sandbox_guard.write().await;
                    // 审计日志：替换守卫会连同旧 logger 的待写队列一起丢弃，先落盘。
                    if let Err(e) = guard.flush_audit().await {
                        tracing::warn!("GUI 配置热重载：旧沙箱审计日志落盘失败: {}", e);
                    }
                    *guard = SandboxGuard::new(new_sandbox_config);
                    guard.permissions_mut().load_persistent_rules(&reload_root);
                    tracing::info!("GUI 配置热重载：sandbox_guard 已重建");
                }

                // 4. G5 加固：同步 ToolContext.permission_mode 到 executor
                // start_config_watcher 此前完全不更新 executor.context，导致
                // 用户外部编辑 config.toml 修改 agent.permission_mode 后，
                // 热重载虽重建了 config/router/sandbox_guard，但 executor 仍使用旧
                // permission_mode，工具调用权限判定与配置不一致。
                // 与 set_config 命令（lib.rs:4383）的同步逻辑保持一致。
                {
                    let new_mode = new_config.agent.permission_mode.clone();
                    let mut mode_guard = app_state
                        .executor
                        .context()
                        .permission_mode
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    if *mode_guard != new_mode {
                        *mode_guard = new_mode;
                        tracing::info!("GUI 配置热重载：executor.permission_mode 已同步");
                    }
                }

                // 4.1 v1.0.410：同步 allowed_commands 白名单到执行器热更句柄
                // （外部编辑 config.toml 场景；空列表与 None 均表示不限制）
                {
                    let cmds = if new_config.general.allowed_commands.is_empty() {
                        None
                    } else {
                        Some(new_config.general.allowed_commands.clone())
                    };
                    match app_state
                        .executor
                        .allowed_commands_override_handle()
                        .write()
                    {
                        Ok(mut g) => *g = cmds,
                        Err(e) => *e.into_inner() = cmds,
                    }
                    tracing::info!("GUI 配置热重载：executor.allowed_commands 已同步");
                }

                // 5. 飞书桥热重载：reload_config 此前仅在应用启动时被调
                //     （L11303 auto-init on app start），用户改完 feishu_enabled /
                //     app_id / app_secret 后保存到 config.toml → ConfigWatcher 触发
                //     热重载，但 router/sandbox 都重载了，唯独 feishu bridge 没重载，
                //     导致必须重启应用才能让新配置生效。补上这步后，用户改完启用
                //     开关或凭证即可实时生效（停旧 WS、重建 client、启新 WS）。
                {
                    let fc = feishu::FeishuConfig {
                        enabled: new_config.general.feishu_enabled,
                        app_id: new_config.general.feishu_app_id.clone(),
                        app_secret: new_config.general.feishu_app_secret.clone(),
                        target_open_id: new_config.general.feishu_target_open_id.clone(),
                        timeout_minutes: new_config.general.feishu_timeout_minutes,
                    };
                    let bridge = app_state.feishu_bridge.clone();
                    tokio::spawn(async move {
                        bridge.reload_config(fc).await;
                    });
                    tracing::info!("GUI 配置热重载：feishu_bridge 已 reload_config");
                }

                // 6. G6 加固：通知前端配置已重载
                // 此前前端仅靠 Settings.tsx 派发的 DOM CustomEvent "config-changed"
                // 感知设置面板内的修改，无法感知外部编辑 config.toml 触发的热重载。
                // 通过 tauri 事件桥接：前端 useConfigReload hook 监听此事件，
                // 派发与 Settings.tsx 相同的 "config-changed" DOM CustomEvent，
                // 使所有监听该事件的组件（如 ChatPanel）统一刷新状态。
                if let Ok(handle_guard) = app_state.app_handle.read() {
                    if let Some(handle) = handle_guard.as_ref() {
                        let _ = handle.emit("config-reloaded", ());
                        tracing::debug!("GUI 配置热重载：已通知前端（config-reloaded）");
                    }
                }
            }
            tracing::debug!("GUI 配置热重载任务退出");
        });
    }

    /// G4: 停止配置文件热重载监听
    ///
    /// 将 ConfigWatcher slot 置为 None，触发级联 Drop：
    /// - ConfigWatcher 内部 notify watcher 被释放，停止监听文件变更
    /// - watcher 持有的 event_tx 被释放，rx.changed() 返回 Err 退出循环
    /// - reload 任务持有的 app_state Arc 引用计数减 1，避免"任务保留循环"
    ///
    /// 必须在窗口关闭时调用，否则 reload 任务会一直持有 Arc<AppState>，
    /// 导致 AppState 无法被释放（虽非经典 Arc 循环，但无法主动释放）。
    pub fn stop_config_watcher(&self) {
        // poisoning 恢复：即使先前某线程 panic 毒化 Mutex，仍允许取出 guard 停止 watcher
        let mut slot = self
            .config_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            *slot = None;
            tracing::info!("GUI 配置文件热重载监听已停止");
        }
    }

    /// G6: 注入 AppHandle
    ///
    /// 在 tauri setup 钩子中调用，使配置热重载任务可以 emit 事件到前端。
    pub fn set_app_handle(&self, handle: tauri::AppHandle) {
        // poisoning 恢复：RwLock 写锁毒化时仍允许注入 AppHandle
        let mut guard = self.app_handle.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(handle);
        tracing::debug!("GUI AppHandle 已注入 AppState");
    }

    /// 从路由器获取默认提供商
    async fn get_default_provider(&self) -> Option<Arc<dyn ModelProvider>> {
        let router = self.router.read().await;
        let provider_name = router.default_provider_name()?;
        router.get_provider(provider_name).cloned()
    }

    /// 根据名称推断提供商类型
    ///
    /// 将 UI 中的下拉值（如 custom_openai / lmstudio）映射到内部 provider_type。
    fn provider_type_for_name(name: &str) -> String {
        match name.to_lowercase().as_str() {
            "openai" | "anthropic" | "deepseek" | "qwen" | "zhipu" | "wenxin" | "ollama"
            | "openrouter" | "groq" | "mistral" | "together" | "fireworks" | "cohere"
            | "moonshot" | "minimax" | "baichuan" | "stepfun" | "mimo" | "vllm" => {
                name.to_lowercase()
            }
            "lmstudio" | "custom_openai" | "custom" => "openai".to_string(),
            "custom_anthropic" => "anthropic".to_string(),
            other => other.to_lowercase(),
        }
    }

    /// 根据提供商类型与模型创建 ProviderConfig
    ///
    /// 返回 None 表示暂不支持的类型。api_key / secret_key 缺失时使用空字符串兜底，
    /// 由具体提供商在请求时返回认证错误，避免配置阶段直接失败。
    ///
    /// `custom_models` 为用户自定义的模型列表。只要非空就覆盖提供商默认模型列表，
    /// 用于自定义 OpenAI 格式提供商场景。
    fn build_provider_config(
        provider_type: &str,
        model: &str,
        api_key: Option<String>,
        secret_key: Option<String>,
        custom_models: &[String],
    ) -> Option<ProviderConfig> {
        let api_key = api_key.unwrap_or_default();
        let secret_key = secret_key.unwrap_or_default();
        let mut config = match provider_type.to_lowercase().as_str() {
            // v1.0.284 修复：自定义 OpenAI 兼容提供商（provider_type 为 custom/custom_openai/lmstudio）
            // 在编辑保存后仍能按 OpenAI 兼容协议路由，避免此前"编辑后提供商失效"的问题。
            "openai" | "mimo" | "custom" | "custom_openai" | "lmstudio" => {
                ProviderConfig::openai(api_key)
            }
            "anthropic" => ProviderConfig::anthropic(api_key),
            "deepseek" => ProviderConfig::deepseek(api_key),
            "qwen" => ProviderConfig::qwen(api_key),
            "zhipu" => ProviderConfig::zhipu(api_key),
            "wenxin" => ProviderConfig::wenxin(api_key, secret_key),
            "ollama" => ProviderConfig::ollama(model),
            "openrouter" => ProviderConfig::openrouter(api_key),
            "groq" => ProviderConfig::groq(api_key),
            "mistral" => ProviderConfig::mistral(api_key),
            "together" => ProviderConfig::together(api_key),
            "fireworks" => ProviderConfig::fireworks(api_key),
            "cohere" => ProviderConfig::cohere(api_key),
            "moonshot" => ProviderConfig::moonshot(api_key),
            "minimax" => ProviderConfig::minimax(api_key),
            "baichuan" => ProviderConfig::baichuan(api_key),
            "stepfun" => ProviderConfig::stepfun(api_key),
            "vllm" => ProviderConfig::vllm(model),
            _ => return None,
        };
        // 用户自定义模型列表：只要非空就覆盖默认模型列表。
        // 这样可以确保 OpenAI 兼容提供商（如 mimo、Ecloud 等自定义 OpenAI 提供商）
        // 不会显示 GPT 等国际模型。只有当用户没有配置 available_models 时，
        // 才使用提供商类型的默认模型列表。
        if !custom_models.is_empty() {
            config.available_models = custom_models.to_vec();
        }
        config.default_model = model.to_string();
        Some(config)
    }

    /// 根据当前配置重建模型路由器和子代理管理器
    ///
    /// 在 default_provider / api_key / base_url 等模型相关配置变更后调用，
    /// 使新配置无需重启应用即可生效。
    async fn rebuild_router(&self) {
        let config = self.config.read().await;
        let mut router = ModelRouter::new();

        // 收集所有需要注册的提供商条目（来自 providers 列表 + default_provider 兜底）
        struct ProviderEntryInfo {
            name: String,
            provider_type: String,
            model: String,
            base_url: Option<String>,
            available_models: Vec<String>,
        }
        let mut entries: Vec<ProviderEntryInfo> = config
            .general
            .providers
            .iter()
            .map(|e| {
                // 清洗可能被污染的模型字段（历史版本曾把 __sinocode_auto__ 误写入 model/available_models）：
                // - model 若为 __sinocode_auto__ 或为空，回退到第一个可用模型
                // - available_models 中过滤掉 __sinocode_auto__ 内部标记
                let available_models: Vec<String> = e
                    .available_models
                    .iter()
                    .filter(|m| m.as_str() != AUTO_MODEL_SELECT)
                    .cloned()
                    .collect();
                let model = if e.model == AUTO_MODEL_SELECT || e.model.is_empty() {
                    available_models.first().cloned().unwrap_or_default()
                } else {
                    e.model.clone()
                };
                ProviderEntryInfo {
                    name: e.name.clone(),
                    provider_type: e.provider_type.clone(),
                    model,
                    base_url: e.base_url.clone(),
                    available_models,
                }
            })
            .collect();
        let default_provider = config.general.default_provider.clone();
        if !default_provider.is_empty()
            && !entries
                .iter()
                .any(|e| e.name.to_lowercase() == default_provider.to_lowercase())
        {
            // 兜底条目同样要避免使用 __sinocode_auto__ 内部标记作为模型名
            let fallback_model = if config.general.default_model == AUTO_MODEL_SELECT {
                String::new()
            } else {
                config.general.default_model.clone()
            };
            entries.push(ProviderEntryInfo {
                name: default_provider.clone(),
                provider_type: Self::provider_type_for_name(&default_provider),
                model: fallback_model,
                base_url: None,
                available_models: Vec::new(),
            });
        }

        // 默认提供商的 model 若为空（被 __sinocode_auto__ 污染且无可用模型列表），
        // 回退到用户配置的简单/复杂任务模型，避免路由器中的默认模型为空字符串导致请求失败。
        if let Some(entry) = entries.iter_mut().find(|e| e.name == default_provider) {
            if entry.model.is_empty() {
                if !config.general.simple_model.is_empty()
                    && config.general.simple_model != AUTO_MODEL_SELECT
                {
                    entry.model = config.general.simple_model.clone();
                } else if !config.general.complex_model.is_empty()
                    && config.general.complex_model != AUTO_MODEL_SELECT
                {
                    entry.model = config.general.complex_model.clone();
                }
            }
        }

        for entry in entries {
            let ProviderEntryInfo {
                name,
                provider_type,
                model,
                base_url,
                available_models,
            } = entry;
            let api_key = config.get_api_key(&name);
            let secret_key = config.api_keys.get(&format!("{}_secret", name)).cloned();
            let Some(mut provider_config) = Self::build_provider_config(
                &provider_type,
                &model,
                api_key,
                secret_key,
                &available_models,
            ) else {
                continue;
            };
            if let Some(url) = base_url {
                provider_config.base_url = url;
            }

            match create_provider(provider_config) {
                Ok(provider) => {
                    let route_config = match provider_type.as_str() {
                        "anthropic" => Some(RouterConfig::anthropic()),
                        _ => None,
                    };
                    router.add_provider(&name, provider, route_config);
                    tracing::info!(
                        "已注册提供商: {} (类型: {}, 模型: {})",
                        name,
                        provider_type,
                        model
                    );
                }
                Err(e) => {
                    tracing::warn!("重建路由器时注册提供商 {} 失败: {}", name, e);
                }
            }
        }

        // 根据已注册提供商的实际模型设置 RouterConfig
        // 避免使用 RouterConfig::default() 中硬编码的 gpt-5-mini 等模型
        // （这些模型在 deepseek/qwen 等国内提供商中不存在，会导致自动路由失败）
        {
            // 用户配置的 simple_model / complex_model 始终生效（即使默认提供商模型列表为空），
            // 避免因 available_models 为空而跳过整段逻辑、回退到空的默认 RouterConfig。
            let mut auto_simple = config.general.simple_model.clone();
            let mut auto_complex = config.general.complex_model.clone();

            let default_name = router.default_provider_name().map(|s| s.to_string());
            if let Some(ref name) = default_name {
                if let Some(p) = router.get_provider(name) {
                    let models = &p.config().available_models;
                    if !models.is_empty() {
                        let primary = models[0].clone();
                        // 仅当用户未显式配置时才自动检测：
                        // - simple 优先选择带有 "flash" / "mini" / "turbo" / "haiku" 的轻量模型
                        if auto_simple.is_empty() {
                            auto_simple = models
                                .iter()
                                .find(|m| {
                                    let ml = m.to_lowercase();
                                    ml.contains("flash")
                                        || ml.contains("mini")
                                        || ml.contains("turbo")
                                        || ml.contains("haiku")
                                        || ml.contains("speed")
                                        || ml.contains("air")
                                })
                                .or_else(|| models.iter().find(|m| m.as_str() != primary.as_str()))
                                .cloned()
                                .unwrap_or_else(|| primary.clone());
                        }
                        // - complex 用第一个（通常是旗舰模型）
                        if auto_complex.is_empty() {
                            auto_complex = primary.clone();
                        }
                    }
                }
            }

            // exploration 与 simple 相同；若 simple 为空则回退到 complex
            let exploration = if auto_simple.is_empty() {
                auto_complex.clone()
            } else {
                auto_simple.clone()
            };

            let route_cfg = RouterConfig {
                simple_model: auto_simple,
                medium_model: auto_complex.clone(),
                complex_model: auto_complex,
                exploration_model: exploration,
                user_override: None,
            };
            tracing::info!(
                "已为路由器设置 RouterConfig: simple={}, medium={}, complex={}",
                route_cfg.simple_model,
                route_cfg.medium_model,
                route_cfg.complex_model
            );
            router.set_router_config(route_cfg);
        }

        if router.provider_count() == 0 {
            tracing::warn!("重建路由器后未配置任何模型提供商，AI 聊天功能将不可用");
        }
        // 设置默认提供商为当前配置项
        if !config.general.default_provider.is_empty() {
            router.set_default_provider(config.general.default_provider.clone());
        }
        if !config.general.fallback_models.is_empty() {
            router.set_fallback_models(config.general.fallback_models.clone());
        }
        drop(config);

        // 更新路由器
        {
            let mut router_guard = self.router.write().await;
            *router_guard = router;
        }

        // 重建子代理管理器（依赖默认 provider）
        let new_manager: Option<Arc<SubagentManager>> = {
            let router = self.router.read().await;
            let default_provider_name = router.default_provider_name();
            if let Some(name) = default_provider_name {
                if let Some(provider) = router.get_provider(name) {
                    let manager = SubagentManager::new(provider.clone(), self.executor.clone());
                    tracing::info!("子代理管理器已重建（provider: {}）", name);
                    Some(Arc::new(manager))
                } else {
                    None
                }
            } else {
                None
            }
        };
        // 与启动路径保持一致：provider 可用后补注册 run_subagents_parallel
        // （幂等，已注册时跳过），下一个会话的 AgentLoop 工具快照即包含它。
        // 须在 new_manager 移入 AppState 之前判定。
        if new_manager.is_some() {
            if let Err(e) = self.executor.registry().register_subagent_tools() {
                tracing::warn!("子代理工具注册失败: {}", e);
            }
        }
        {
            let mut mgr_guard = self.subagent_manager.write().await;
            *mgr_guard = new_manager;
        }
    }
}

// =============================================================================
// Tauri Commands - 工具定义
// =============================================================================
// 注：get_tool_definitions 命令已移除（功能不完整且与 list_tools 冗余）。
// 前端工具浏览器统一使用 list_tools（返回完整 risk_level/category/permission_policy）。

// =============================================================================
// Tauri Commands - 基础
// =============================================================================

// =============================================================================
// Tauri Commands - 对话相关
// =============================================================================

/// 构建并保存当前会话的增量快照（周期保存 / 停止推理 / 最终保存复用）
///
/// 从共享状态读取当前消息与已收集事件，合并已有会话元数据（title/created_at/config）
/// 后写入持久化存储。这样在 Agent 长时间运行期间发生断电或进程被杀时，
/// 已产生的消息与工具调用事件不会丢失，重启后可恢复。
///
/// 事件持久化策略：剔除仅用于流式/账本、对「重开应用后重建对话」无独立价值的
/// 高频事件（`StateChanged` 状态变更、`Token` 流式增量、`CommandOutput` 命令输出、
/// `RuleTriggered` 规则日志、`StreamKeepalive` 心跳），其余事件（用户消息、
/// InferenceComplete 完整正文、Thinking 推理、工具调用、任务总结、计划/审查/简化、
/// 会话统计、任务步骤等）原样保留，保证重开应用后对话仍结构完整、可读。
///
/// Token 的最终文本已由 `InferenceComplete.content` 完整承载，剔除 Token 不影响正文；
/// 状态变更、命令输出、规则日志、心跳对 UI 重建均无关。若全部落盘会使单个会话 JSON 膨胀
/// 到数百 MB，导致启动 `get_session` 全量反序列化耗时数分钟、UI 假死。
/// 过滤规则与 core 的 `AgentStreamEvent::should_persist()` 一致，二者共用保证一致。
fn clean_persist_events(events: Vec<AgentStreamEvent>) -> Vec<AgentStreamEvent> {
    events
        .into_iter()
        .filter(|ev| ev.should_persist())
        .collect()
}

/// 过滤掉不应作为聊天历史展示/持久化的消息（v1.0.326）。
///
/// - session-context 信封：host 注入模型的临时运行态上下文（role=user 仅用于
///   前缀缓存对齐），不是用户发言；旧版本曾把它落盘，重开会话会显示成一条
///   "用户消息"并打乱顺序，加载历史时必须剔除。
fn clean_chat_messages(messages: Vec<ModelChatMessage>) -> Vec<ModelChatMessage> {
    messages
        .into_iter()
        .filter(|m| {
            // few-shot 教学消息由 step_build_prompt 每轮重新注入，绝不能落盘进会话历史：
            // 否则恢复会话后会出现「历史里一份 + 每轮新注入一份」的重复传输，
            // 且教学示例的工具名可能已过时（如已删除的 grep_search），会误导模型。
            if m.name.as_deref() == Some("fewshot") {
                return false;
            }
            match &m.content {
                sinocode_models::types::MessageContent::Text(s) => {
                    !sinocode_core::session_context::is_content(s)
                }
                _ => true,
            }
        })
        .collect()
}

/// 后台压缩超大历史会话文件
///
/// 历史版本曾将海量 `StateChanged` 事件无上限持久化，导致某些会话 JSON 膨胀到数百 MB，
/// 使 `get_session`/`get_dashboard_stats` 启动时全量反序列化耗时数分钟、UI 假死。
/// 该函数在启动后台异步执行，复用 core 的 `compact_oversized` 对超过阈值大小的文件
/// 剔除 `StateChanged` 后重写，从而把存量超大文件压缩回合理体积。运行在 tokio 线程而非
/// UI 线程，不阻塞窗口交互。
const COMPACT_SESSION_SIZE_THRESHOLD: u64 = 5 * 1024 * 1024; // 5MB 以上的会话文件疑似事件账本膨胀，需要压缩
async fn compact_large_session_files(store: Arc<SessionStore>, _sessions_dir: &std::path::Path) {
    match store
        .compact_oversized(COMPACT_SESSION_SIZE_THRESHOLD)
        .await
    {
        Ok(compacted) => {
            if !compacted.is_empty() {
                tracing::info!("已后台压缩超大历史会话: {}", compacted.join(", "));
            }
        }
        Err(e) => tracing::warn!("后台压缩超大历史会话失败: {}", e),
    }
}

#[allow(clippy::too_many_arguments)]
/// 单次 Agent 运行的持久化防覆盖守卫（v1.0.326）。
///
/// 真实事故（2026-09-17 22:14 会话）：event_consume task 每 2 秒的周期快照与
/// agent_run task 的「最终保存」并发——周期快照先 clone 了「仅 4 条历史 user」的
/// 旧消息，最终保存写入完整 116 条后，周期快照才执行完 save_data，用旧数据覆盖了
/// 新文件，导致任务完成后会话里只剩 user 消息（1 分多钟后的另一次保存才恢复）。
///
/// 防护：本轮运行的所有保存点共用一把锁串行化，且周期快照在锁内确认运行未结束；
/// 运行一旦结束（finished=true），残留的 Running 快照直接放弃，最终保存必为最后写入。
#[derive(Default)]
struct RunSaveGuard {
    finished: std::sync::atomic::AtomicBool,
    lock: tokio::sync::Mutex<()>,
}

impl RunSaveGuard {
    /// 标记本轮运行已结束（最终/失败保存前置位）
    fn mark_finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)] // 快照落盘需要会话/消息/事件/状态等多方只读视图，逐个拆包会割裂调用点
async fn persist_session_snapshot(
    session_store: Arc<SessionStore>,
    session_id: &str,
    current_messages: Arc<RwLock<Vec<ModelChatMessage>>>,
    events: Arc<RwLock<Vec<AgentStreamEvent>>>,
    status: sinocode_core::session::SessionStatus,
    interrupt_reason: Option<String>,
    context_snapshot: Option<Arc<RwLock<Option<sinocode_core::context::ContextSnapshot>>>>,
    iteration_count: usize,
    tool_call_decisions: std::collections::HashMap<String, String>,
    save_guard: Option<&RunSaveGuard>,
    // v1.0.438：当前项目根（规范化后），写入 SessionData 供对话历史按项目隔离。
    // 由调用方从 state 读取后传入 —— 本函数刻意不持有 state 以免扩大依赖面。
    project_root: Option<String>,
) {
    // 与本轮运行的其它保存点互斥；无守卫的外部保存点（中断/切会话）不参与互斥
    let _guard_lock = if let Some(g) = save_guard {
        Some(g.lock.lock().await)
    } else {
        None
    };
    // 运行已结束后的残留 Running 快照必须放弃，避免覆盖最终保存
    if save_guard.is_some_and(|g| {
        status == sinocode_core::session::SessionStatus::Running
            && g.finished.load(std::sync::atomic::Ordering::Acquire)
    }) {
        tracing::debug!(
            "会话 {} 的运行已结束，放弃过期的周期快照保存（status=Running）",
            session_id
        );
        return;
    }
    let now = chrono::Utc::now();
    // 锁内读取消息/事件快照，确保「检查 finished → clone → 写盘」之间不被最终保存插入
    let messages_snapshot = current_messages.read().await.clone();
    let events_snapshot = events.read().await.clone();

    // v1.0.326：剔除 host 临时注入、不属于聊天历史的消息（session-context 信封等）
    let messages_snapshot: Vec<ModelChatMessage> = clean_chat_messages(messages_snapshot);
    // R11-F12: load 失败时记录日志而非静默吞没
    let existing = match session_store.load(session_id).await {
        Ok(d) => Some(d),
        Err(e) => {
            tracing::warn!("加载会话数据失败（将使用空元数据）: {}", e);
            None
        }
    };

    // 读取上下文快照：优先从参数中获取，否则使用已存在的快照
    let ctx_snapshot = if let Some(ctx_lock) = context_snapshot {
        let ctx = ctx_lock.read().await;
        ctx.clone()
    } else {
        existing.as_ref().and_then(|d| d.context_snapshot.clone())
    };

    let session_data = sinocode_core::session_store::SessionData {
        id: session_id.to_string(),
        title: existing.as_ref().and_then(|d| d.title.clone()),
        created_at: existing.as_ref().map(|d| d.created_at).unwrap_or(now),
        updated_at: now,
        status,
        config: existing
            .as_ref()
            .map(|d| d.config.clone())
            .unwrap_or_default(),
        messages: messages_snapshot,
        snapshots: existing
            .as_ref()
            .map(|d| d.snapshots.clone())
            .unwrap_or_default(),
        snapshot_index: existing.as_ref().map(|d| d.snapshot_index).unwrap_or(0),
        events: if events_snapshot.is_empty() {
            None
        } else {
            Some(clean_persist_events(events_snapshot))
        },
        parent_session_id: existing.as_ref().and_then(|d| d.parent_session_id.clone()),
        agent_loop_state: None,
        model: existing.as_ref().and_then(|d| d.model.clone()),
        interrupt_reason,
        context_snapshot: ctx_snapshot,
        iteration_count,
        tool_call_decisions,
        // P1-2：增量保存时保留 rewind undo 快照，避免保存动作清空可撤销状态
        rewind_undo_snapshot: existing
            .as_ref()
            .and_then(|d| d.rewind_undo_snapshot.clone()),
        // v1.0.438：已有会话沿用其原项目（会话不应因切换项目而「搬家」）；
        // 新会话写入当前项目。
        project_root: existing
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .or(project_root),
    };
    if let Err(e) = session_store.save_data(&session_data).await {
        tracing::warn!("保存会话快照失败: {}", e);
    }
}

/// 发送消息并获取流式响应
///
/// 通过 AgentLoop 驱动完整的 Agent 循环：
/// 推理 → 工具调用 → 审批 → 响应。
/// 事件通过 Tauri 的 emit 推送到前端。
/// 发送系统消息事件到前端（R-FIX-2026-10-12）
///
/// 斜杠系统命令（/clear /save /export /rewind /undo /redo /compact）的执行结果
/// 经 `agent-event` 通道以 `System` 事件推送到对话界面，渲染为灰色信息框。
fn emit_system_event(app_handle: &tauri::AppHandle, session_id: &str, text: String) {
    let event = sinocode_core::agent::AgentStreamEvent::System(text);
    let data = build_agent_event_data(session_id, &event);
    let _ = app_handle.emit("agent-event", &data);
}

/// 把当前 current_messages 全量持久化到会话存储（load-merge-save，保留元数据）
///
/// 与 send_message 开头的增量持久化同构；供 /clear /save 等系统命令强制落盘。
async fn persist_messages_now(state: tauri::State<'_, Arc<AppState>>, session_id: &str) {
    let messages_snapshot = state.current_messages.read().await.clone();
    let now = chrono::Utc::now();
    let existing_data = state.session_store.load(session_id).await.ok();
    let created_at = existing_data
        .as_ref()
        .map(|d| d.created_at)
        .unwrap_or(now);
    let mut session_config = existing_data
        .as_ref()
        .map(|d| d.config.clone())
        .unwrap_or_default();
    session_config.root_path = state.config.read().await.general.project_root.clone();
    let session_data = sinocode_core::session_store::SessionData {
        id: session_id.to_string(),
        title: existing_data.as_ref().and_then(|d| d.title.clone()),
        created_at,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::Completed,
        config: session_config,
        messages: messages_snapshot,
        snapshots: existing_data
            .as_ref()
            .map(|d| d.snapshots.clone())
            .unwrap_or_default(),
        snapshot_index: existing_data
            .as_ref()
            .map(|d| d.snapshot_index)
            .unwrap_or(0),
        events: existing_data.as_ref().and_then(|d| d.events.clone()),
        parent_session_id: existing_data
            .as_ref()
            .and_then(|d| d.parent_session_id.clone()),
        agent_loop_state: existing_data
            .as_ref()
            .and_then(|d| d.agent_loop_state.clone()),
        model: existing_data.as_ref().and_then(|d| d.model.clone()),
        interrupt_reason: None,
        context_snapshot: state.context_snapshot.read().await.clone(),
        iteration_count: *state.current_iteration_count.read().await,
        tool_call_decisions: state.current_tool_call_decisions.read().await.clone(),
        rewind_undo_snapshot: existing_data
            .as_ref()
            .and_then(|d| d.rewind_undo_snapshot.clone()),
        project_root: existing_data.as_ref().and_then(|d| d.project_root.clone()),
    };
    if let Err(e) = state.session_store.save_data(&session_data).await {
        tracing::warn!("持久化会话失败: {}", e);
    }
}

/// 导出当前会话到 `~/.sinocode/exports/`（R-FIX-2026-10-12，/export 命令）
///
/// 默认 Markdown；参数含 `--json` / `json` 时导出 JSON。返回导出文件路径。
async fn export_session_to_file(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: &str,
    args: &str,
) -> Result<String, String> {
    let as_json = args
        .split_whitespace()
        .any(|a| a == "--json" || a.eq_ignore_ascii_case("json"));
    let messages = state.current_messages.read().await.clone();
    let home = dirs::home_dir().ok_or("无法获取用户主目录")?;
    let dir = home.join(".sinocode").join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建导出目录失败: {}", e))?;
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let (content, ext) = if as_json {
        (
            serde_json::to_string_pretty(&messages).map_err(|e| e.to_string())?,
            "json",
        )
    } else {
        let mut md = format!(
            "# 会话导出\n\n- 会话 ID: {}\n- 导出时间: {}\n\n---\n\n",
            session_id,
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        for m in &messages {
            let role = m.role.as_str();
            if role == "tool" {
                continue; // 工具消息噪音大，导出时跳过
            }
            let label = match role {
                "user" => "用户",
                "assistant" => "助手",
                other => other,
            };
            md.push_str(&format!("## {}\n\n{}\n\n---\n\n", label, m.content.as_text()));
        }
        (md, "md")
    };
    let path = dir.join(format!("{}_{}.{}", session_id, ts, ext));
    std::fs::write(&path, content).map_err(|e| format!("写入导出文件失败: {}", e))?;
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
async fn send_message(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    message: String,
    images: Option<Vec<ImageInput>>,
    model: Option<String>,
) -> Result<String, String> {
    // 获取发送锁，防止并发 send_message 导致竞态条件
    // （两个请求同时进入 setup 阶段会导致两个 Agent 并发运行）
    // E4: Queued Prompts — 推理期间发送的新消息入队等待，推理完成后自动处理
    let _send_guard = match state.send_lock.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            // 推理进行中，将消息入队
            let mut queue = state.pending_messages.lock().await;
            let queue_position = queue.len() + 1;
            queue.push_back(QueuedMessage {
                message: message.clone(),
                images: images.clone(),
                model: model.clone(),
            });
            tracing::info!("推理中，消息已入队（位置 {}）：{}", queue_position, message);
            let _ = app_handle.emit(
                "message-queued",
                serde_json::json!({
                    "message": message,
                    "queue_position": queue_position
                }),
            );
            return Ok(format!("queued:{}", queue_position));
        }
    };

    // 如果有正在运行的 Agent，先取消
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("取消之前运行的 Agent");
        }
    }

    // 添加用户消息到历史（支持多模态：有图像时使用 user_multimodal）
    {
        let mut messages = state.current_messages.write().await;
        let has_images = images.as_ref().is_some_and(|v| !v.is_empty());
        if has_images {
            // R4.3e: 用 if let 替代裸 unwrap，消除 panic 风险
            if let Some(imgs) = &images {
                let img_tuples: Vec<(String, String)> = imgs
                    .iter()
                    .map(|i| (i.media_type.clone(), i.data.clone()))
                    .collect();
                messages.push(ModelChatMessage::user_multimodal(&message, img_tuples));
            } else {
                messages.push(ModelChatMessage::user(&message));
            }
        } else {
            messages.push(ModelChatMessage::user(&message));
        }
    }

    // 生成或获取会话 ID
    let session_id = {
        let mut sid = state.current_session_id.write().await;
        if sid.is_none() {
            *sid = Some(sinocode_core::generate_session_id(None));
        }
        // R4.3e: 用 expect 带说明替代裸 unwrap，panic 时有清晰定位
        sid.clone().expect("current_session_id 已在上文初始化")
    };

    // 增量持久化：在推理开始前立即保存用户消息，防止进程崩溃导致数据丢失
    {
        let messages_snapshot = state.current_messages.read().await.clone();
        let now = chrono::Utc::now();
        // R9-F4: 若会话已存在，保留所有元数据（title/config/snapshots/parent/model 等），
        // 仅更新 messages、updated_at、status，避免每次发消息清空元数据
        // R11-F12: load 失败时记录日志而非静默吞没，便于排查存储层问题
        let existing_data = match state.session_store.load(&session_id).await {
            Ok(d) => Some(d),
            Err(e) => {
                tracing::warn!("加载已有会话数据失败（将使用空元数据）: {}", e);
                None
            }
        };
        let created_at = existing_data.as_ref().map(|d| d.created_at).unwrap_or(now);
        let mut session_config = existing_data
            .as_ref()
            .map(|d| d.config.clone())
            .unwrap_or_default();
        // 关键修复：同步 config.root_path 为当前全局 project_root
        // 之前的代码完全保留旧会话的 config，导致项目切换后会话仍指向旧项目目录
        let global_root = state.config.read().await.general.project_root.clone();
        session_config.root_path = global_root;
        // v1.0.438：当前项目（规范化后），供下方 SessionData 记录归属。
        // 必须在闭包外算好 —— `or_else` 闭包里不能 await。
        let current_project_root = {
            let norm = sinocode_core::session_store::normalize_project_root(
                &get_project_root(state.as_ref()).await,
            );
            if norm.is_empty() {
                None
            } else {
                Some(norm)
            }
        };
        let session_data = sinocode_core::session_store::SessionData {
            id: session_id.clone(),
            title: existing_data
                .as_ref()
                .and_then(|d| d.title.clone())
                .or_else(|| Some(message.chars().take(50).collect())),
            created_at,
            updated_at: now,
            status: sinocode_core::session::SessionStatus::Running,
            config: session_config,
            messages: messages_snapshot,
            snapshots: existing_data
                .as_ref()
                .map(|d| d.snapshots.clone())
                .unwrap_or_default(),
            snapshot_index: existing_data
                .as_ref()
                .map(|d| d.snapshot_index)
                .unwrap_or(0),
            events: existing_data.as_ref().and_then(|d| d.events.clone()),
            parent_session_id: existing_data
                .as_ref()
                .and_then(|d| d.parent_session_id.clone()),
            agent_loop_state: existing_data
                .as_ref()
                .and_then(|d| d.agent_loop_state.clone()),
            model: existing_data.as_ref().and_then(|d| d.model.clone()),
            interrupt_reason: existing_data
                .as_ref()
                .and_then(|d| d.interrupt_reason.clone()),
            context_snapshot: existing_data
                .as_ref()
                .and_then(|d| d.context_snapshot.clone()),
            iteration_count: *state.current_iteration_count.read().await,
            tool_call_decisions: state.current_tool_call_decisions.read().await.clone(),
            // P1-2：增量保存时保留 rewind undo 快照
            rewind_undo_snapshot: existing_data
                .as_ref()
                .and_then(|d| d.rewind_undo_snapshot.clone()),
            // v1.0.438：已有会话沿用原项目，新会话记录当前项目。
            // 注意：`or_else` 闭包里不能 `await`，故先在闭包外算好。
            project_root: existing_data
                .as_ref()
                .and_then(|d| d.project_root.clone())
                .or(current_project_root),
        };
        if let Err(e) = state.session_store.save_data(&session_data).await {
            tracing::warn!("增量保存会话失败（用户消息阶段）: {}", e);
        }
    }

    // 记录用户事件到会话事件流，并立即推送到前端
    // 复用 state.current_events 的共享 Arc：event_consume 与 stop_inference
    // 读写同一份数据，保证中断时能保存到最新进度
    // M7: 保留历史事件——从已保存的会话文件加载历史事件，追加到 current_events 中，
    // 避免只保存最新一轮事件导致重新打开 App 时只显示最新一轮对话。
    let collected_events: Arc<RwLock<Vec<AgentStreamEvent>>> = state.current_events.clone();
    let loaded_events = state
        .session_store
        .load(&session_id)
        .await
        .ok()
        .and_then(|d| d.events)
        .unwrap_or_default();
    collected_events.write().await.clear();
    // 先追加历史事件（来自之前轮次的 user/token/tool_call 等），再追加新消息
    for evt in &loaded_events {
        if matches!(evt, AgentStreamEvent::StateChanged { .. }) {
            continue;
        }
        collected_events.write().await.push(evt.clone());
    }
    let user_images: Vec<(String, String)> = images
        .as_ref()
        .into_iter()
        .flat_map(|ims| ims.iter())
        .map(|i| (i.media_type.clone(), i.data.clone()))
        .collect();
    collected_events.write().await.push(AgentStreamEvent::User {
        content: message.clone(),
        images: user_images.clone(),
        created_at: Some(chrono::Utc::now()),
    });
    let user_event_data = AgentEventData {
        event_type: "user".to_string(),
        session_id: session_id.clone(),
        data: serde_json::json!({
            "content": message,
            "images": user_images
                .iter()
                .map(|(media_type, data)| {
                    serde_json::json!({ "media_type": media_type, "data": data })
                })
                .collect::<Vec<_>>(),
        }),
    };
    let _ = app_handle.emit("agent-event", &user_event_data);

    // 获取提供商（支持前端指定模型/提供商）
    // 前端传入的 model 参数是模型名（如 "deepseek-chat"），不是提供商名
    // 需要在所有已注册提供商中查找支持该模型的提供商
    let provider = if let Some(model_name) = &model {
        let router = state.router.read().await;
        // 遍历所有已注册提供商，找到支持该模型的提供商
        let mut found_provider: Option<Arc<dyn ModelProvider>> = None;
        for name in router.list_providers() {
            if let Some(p) = router.get_provider(name) {
                if p.config().available_models.iter().any(|m| m == model_name) {
                    found_provider = Some(p.clone());
                    tracing::info!("前端指定模型 '{}' 匹配到提供商 '{}'", model_name, name);
                    break;
                }
            }
        }
        // 如果没找到支持该模型的提供商，使用默认提供商
        if found_provider.is_none() {
            tracing::warn!(
                "前端指定的模型 '{}' 未匹配到任何提供商的可用模型列表，使用默认提供商",
                model_name
            );
        }
        found_provider.or_else(|| {
            router
                .default_provider_name()
                .and_then(|n| router.get_provider(n).cloned())
        })
    } else {
        state.get_default_provider().await
    };

    let provider = match provider {
        Some(p) => p,
        None => return Err("未配置任何模型提供商，请在设置中配置并测试通过一个提供商".to_string()),
    };

    // 诊断日志：验证 provider 和 API key 状态
    {
        let cfg = provider.config();
        tracing::info!(
            "send_message 诊断: provider_type={:?}, model={:?}, base_url={:?}, api_key_set={}, available_models={:?}",
            cfg.provider_type,
            cfg.default_model,
            cfg.base_url,
            cfg.api_key.as_ref().map(|k| !k.is_empty()).unwrap_or(false),
            cfg.available_models
        );
    }

    // 读取当前消息历史和 Agent 配置
    let config = state.config.read().await;
    let mut agent_config = config.agent.clone();
    // v1.0.381：把设置中的「上下文窗口」(general.context_window) 传给 Agent，
    // v1.0.412：派发子代理时每个子代理的 token 预算 = 该值的 90%（原 80%）。
    agent_config.context_window_override = Some(config.general.context_window);
    // 整个 agent.run() 的外层兜底总超时（绝对墙钟，仅防灾难性挂死）。
    // agent_timeout_secs（默认 1800s）语义已改为内部「产出感知」滚动超时：
    // 持续推进的长任务会自动重置，不再被固定墙钟误停。因此外层兜底需放得更宽，
    // 以容纳 max_iterations * 单次推理 + 长工具预留，同时保证内部优雅路径先于
    // 外层触发（外层只在真正的灾难性挂死时才兜底）。
    let agent_timeout_secs = agent_config.agent_timeout_secs;
    let agent_outer_timeout_secs = {
        let per_iter_budget = agent_config.inference_timeout_secs.max(60);
        let iterations = (agent_config.max_iterations.max(1)) as u64;
        let tool_margin: u64 = 3 * 60 * 60; // 长工具（打包/编译/安装）预留 3h
        per_iter_budget
            .saturating_mul(iterations)
            .saturating_add(tool_margin)
            .max(agent_timeout_secs)
            .min(24 * 60 * 60) // 上限 24h
    };
    let project_root_str = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    // 创建 AgentLoop
    // R20-BUG-001: 使用 clone_shared_with_fresh_token 创建含全新 cancellation_token 的执行器，
    // 避免上次"取消推理"导致 token 永久 cancelled、后续推理全部立即失败。
    let mut fresh_executor = state.executor.clone_shared_with_fresh_token();
    // 项目根目录切换后，新会话执行器的工具工作目录必须跟随当前 project_root。
    // 否则 executor 的 working_dir 仍是从旧项目快照克隆来的，工具相对路径解析、
    // Repository Map、项目扫描等都会落在旧目录（如"开心打气球"），agent 无法感知新项目。
    fresh_executor.context_mut().working_dir = project_root_str.clone();
    let fresh_executor = Arc::new(fresh_executor);
    let mut agent = AgentLoop::new(agent_config, provider, fresh_executor);

    // R-插话-001（根因1）：把真实 session_id 交给 AgentLoop。
    // 此前生产路径从未调用 set_session_id，导致 agent.session_id 恒为 None，
    // 三个软中断消费点（迭代边界 drain_steering_queue / G14 工具后 / 收尾兜底）
    // 与 handle_manual_compact 全部静默 return —— 运行中插话与 /compact 从未被注入。
    agent.set_session_id(session_id.clone());

    // 多模态：将本次发送的图片传入 agent，使图片进入 LLM 上下文。
    // 此前图片仅被组装进 state.current_messages，但 agent 以 effective_message(纯文本)
    // 驱动 run()，图片从未进入 agent 上下文导致模型收不到图。
    if let Some(imgs) = &images {
        if !imgs.is_empty() {
            let img_tuples: Vec<(String, String)> = imgs
                .iter()
                .map(|i| (i.media_type.clone(), i.data.clone()))
                .collect();
            agent.set_initial_images(img_tuples);
            tracing::info!("已将 {} 张图片注入 Agent Loop", imgs.len());
        }
    }

    // 注入沙箱守卫到 Agent Loop：使 strict_mode / network_enabled / 危险命令 / 路径越界
    // 等「安全与沙箱」设置在 agent 主流程（check_sandbox_guard → guard_operation）中真正生效。
    // 未注入前 agent.rs 的 check_sandbox_guard 因 sandbox_guard=None 恒返回 Ok(())，
    // 导致 network_enabled=false / strict_mode 在 agent 对话流程中形同虚设。
    // 关键：直接共享 AppState.sandbox_guard 的同一个 Arc（而非克隆快照），
    // 这样 set_config/热重载重建守卫后，正在运行的任务也会即时读到最新
    // network_enabled / strict_mode，而不是一直停留在会话开始时的旧沙箱策略。
    {
        agent.set_sandbox_guard(state.sandbox_guard.clone());
    }

    // 设置上下文快照存储引用，使 agent 能在运行期间保存 context_snapshot
    agent.set_context_snapshot_store(state.context_snapshot.clone());

    // 保存取消令牌到 AppState，供 cancel_chat 优雅取消 WaitingApproval
    *state.cancel_token.write().await = Some(agent.cancellation_token().clone());

    // 设置模型覆盖：前端传入的模型名优先于 provider.default_model
    // 这样用户在输入框切换模型后立即生效
    // 注意：当用户选择"让AI自动选择"时，不设置 override_model，
    // 否则 __sinocode_auto__ 会被传递给 API 调用导致错误
    if let Some(ref model_name) = model {
        if model_name != AUTO_MODEL_SELECT {
            agent.set_override_model(Some(model_name.clone()));
        } else {
            // 清除可能存在的旧 override，让 agent 使用 provider.default_model
            agent.set_override_model(None);
        }
    }

    // 设置项目根目录（加载 AGENTS.md 项目指令 + 任务树 + 技术栈检测）
    agent.set_project_root(std::path::PathBuf::from(&project_root_str));

    // 加载信任工具白名单（从 .sinocode/trusted_tools.json）
    // 使执行器 check_permission 跳过已信任工具，避免每次会话都弹出权限对话框
    agent.load_trusted_tools().await;

    // 设置路由器
    {
        let router = state.router.read().await;
        tracing::info!(
            "路由器状态: provider_count={}, providers={:?}, default={:?}",
            router.provider_count(),
            router.list_providers(),
            router.default_provider_name()
        );
        if router.provider_count() > 0 {
            // 克隆路由器供 AgentLoop 使用
            let mut cloned_router = ModelRouter::new();
            for name in router.list_providers() {
                if let Some(p) = router.get_provider(name) {
                    cloned_router.add_provider(name.to_string(), p.clone(), None);
                }
            }
            // 设置默认提供商
            if let Some(default_name) = router.default_provider_name() {
                cloned_router.set_default_provider(default_name.to_string());
            }
            // 复制 state router 的 RouterConfig（避免使用默认的 GPT 模型名，
            // 否则当 user_override 未设置时自动路由会因找不到 gpt-5-mini 等模型而失败）
            let state_config = router.router_config().clone();
            cloned_router.set_router_config(state_config);
            // 设置模型回退链（从配置中读取）
            let config = state.config.read().await;
            if !config.general.fallback_models.is_empty() {
                cloned_router.set_fallback_models(config.general.fallback_models.clone());
            }
            drop(config);
            // 如果前端指定了模型，设置 user_override 让路由器优先使用该模型
            if let Some(ref model_name) = model {
                cloned_router.set_user_override(Some(model_name.clone()));
                tracing::info!(
                    "已设置路由器 user_override 为用户选择的模型: {}",
                    model_name
                );
            }
            agent.set_router(cloned_router);
        }
    }

    // 设置思考级别
    {
        let level = state.effort_level.read().await;
        agent.set_effort_level(level.clone());
    }

    // R15-F4: 同步当前 AgentMode 到 agent.state，使工具白名单在执行层生效
    {
        let ms = state.mode_state.read().await;
        agent.set_agent_mode(ms.current);
    }

    // 设置子代理管理器（使 task/Review/Simplify 工具可用）
    {
        // v1.0.410：努力级别真实接线——按 agent_effort_level 调整子代理并发
        // （Fast=1 串行，Normal=3，High/Ultra=4 硬上限），随后 clone 给本轮 agent。
        let effort_concurrency = {
            let cfg = state.config.read().await;
            match &cfg.agent.agent_effort_level {
                sinocode_models::effort::EffortLevel::Fast => 1,
                sinocode_models::effort::EffortLevel::Normal => 3,
                sinocode_models::effort::EffortLevel::High
                | sinocode_models::effort::EffortLevel::Ultra => 4,
            }
        };
        // set_max_concurrent 取 &self（内部 AtomicUsize），读锁即可；
        // 与后续 execute_parallel 共享同一原子，热改即时可见。
        let subagent_mgr_guard = state.subagent_manager.read().await;
        if let Some(manager) = subagent_mgr_guard.as_ref() {
            manager.set_max_concurrent(effort_concurrency);
            agent.set_subagent_manager(manager.clone());
        }
    }

    // 设置持久化记忆存储（使 agent 自动注入相关记忆到上下文）
    agent.set_persistent_memory(state.memory_store.clone());
    {
        let cfg = state.config.read().await;
        agent.set_memory_settings(cfg.memory.auto_capture, cfg.memory.recall_budget_chars);
    }

    // 设置检查点管理器（使回滚功能可用）
    // 使用项目根目录创建 CheckpointManager，检查点持久化到磁盘
    // 共享 Arc<CheckpointCallbackWrapper> 到 AppState，使 GUI 能访问检查点列表和 diff
    {
        // 更新 AppState 中的项目根目录
        {
            let mut root = state.project_root.write().await;
            *root = project_root_str.clone();
        }

        let project_root = std::path::PathBuf::from(&project_root_str);
        match CheckpointManager::default_path(project_root) {
            Ok(cp_manager) => {
                let callback = Arc::new(sinocode_core::checkpoint::CheckpointCallbackWrapper::new(
                    cp_manager,
                ));
                // 存入 AppState 供 DiffViewer 等功能访问
                {
                    let mut cp = state.checkpoint_callback.write().await;
                    *cp = Some(callback.clone());
                }
                agent.set_checkpoint_callback(callback);
            }
            Err(e) => {
                tracing::warn!("检查点管理器初始化失败，回滚功能不可用: {}", e);
            }
        }

        // 设置上下文记忆 Checkpoint 管理器（对标 MiMo-Code 的 checkpoint 记忆系统）
        // 在上下文压缩时将 LLM 摘要保存到 .sinocode/checkpoint.md，
        // 在上下文重建时注入到系统提示，实现跨压缩周期的信息保留
        let memory_cp =
            sinocode_core::context::CheckpointManager::new(std::path::Path::new(&project_root_str));
        agent.set_memory_checkpoint(memory_cp);
    }

    // 设置 MCP 客户端（共享，使 MCP 工具可用）
    agent
        .set_mcp_clients_shared(state.mcp_clients.clone())
        .await;

    // 插件按需 MCP：同一会话复用 Hub（只 initialize 一次）；切换会话时
    // 断开上一会话的懒连接并从全局注册表注销，再为新会话建空 Hub。
    {
        let mut guard = state.on_demand_session.write().await;
        let hub = match guard.as_ref() {
            Some((sid, hub)) if sid == &session_id => hub.clone(),
            other => {
                if let Some((_, old_hub)) = other {
                    old_hub.deactivate_all(state.executor.registry()).await;
                }
                let hub = sinocode_core::on_demand_mcp::OnDemandMcpHub::new();
                hub.set_table(state.on_demand_table.read().await.clone())
                    .await;
                *guard = Some((session_id.clone(), hub.clone()));
                hub
            }
        };
        agent.set_on_demand_hub(hub);
    }

    // 设置 Hook 管理器（使 Agent Loop 在关键生命周期点触发 Hooks）
    {
        let plugin_runtime = state.plugin_runtime.read().await;
        agent.set_hook_manager(plugin_runtime.hook_manager().clone());

        // 注入 Skills 元数据到系统提示（让模型知道有哪些可用 Skill，以及**怎么用**）。
        //
        // v1.0.450 修复：改用运行时规范的 `skill_metadata_summary()`。它带标题、标签、
        // 触发词，以及**最关键的一句**：「如需查看某个 Skill 的完整内容……请用
        // read_file 读取 `skill://<技能名>` 按需加载」。
        // 此前 GUI 自己拼了一版只有 `- 名字: 描述` 的裸列表，**漏掉了「怎么加载」这一步**：
        // 模型只知道存在若干 Skill，却不知道 `skill://` 机制，于是面板里再多的 Skill
        // 也从不被加载使用（这正是「装了一堆插件却一次没用过」的直接原因）。
        if !plugin_runtime.list_skill_metadata().is_empty() {
            agent.set_skills_metadata(plugin_runtime.skill_metadata_summary());
        }
    }

    // 加载已有对话历史到 Agent（解决"上下文没有记忆"问题）
    // 每次 send_message 创建新 AgentLoop，必须将 current_messages 传入
    // 排除最后一条用户消息（run() 会推入展开后的用户消息，含 @ 引用和模式提示）
    {
        let msgs = state.current_messages.read().await;
        let history: Vec<ModelChatMessage> = if msgs.is_empty() {
            Vec::new()
        } else if msgs.last().is_some_and(|m| m.role == "user") {
            msgs[..msgs.len() - 1].to_vec()
        } else {
            msgs.clone()
        };
        if !history.is_empty() {
            tracing::info!("加载 {} 条历史消息到 Agent", history.len());
            agent.set_messages(history);
        }
        drop(msgs);

        // 从会话存储加载 context_snapshot 并恢复到 Agent
        if !session_id.is_empty() {
            if let Ok(existing_data) = state.session_store.load(&session_id).await {
                if let Some(ref ctx_snapshot) = existing_data.context_snapshot {
                    tracing::info!("从会话存储恢复 context_snapshot: compaction_count={}, summary_hierarchy_len={}",
                        ctx_snapshot.compaction_count, ctx_snapshot.summary_hierarchy.len());
                    agent.restore_from_context_snapshot(ctx_snapshot);
                    // 同时保存到 AppState，供后续保存时使用
                    {
                        let mut ctx_guard = state.context_snapshot.write().await;
                        *ctx_guard = Some(ctx_snapshot.clone());
                    }
                }
            }
        }
    }

    // 差距一：工具意图日志（按会话隔离目录）。崩溃/续跑时对上次未完成的
    // 写工具注入"中断标记"。须在 set_messages(history) 之后、subscribe 之前，
    // 使注入的中断 tool_result 进入发送给模型的序列。
    if !session_id.is_empty() {
        if let Some(home) = dirs::home_dir() {
            let safe = session_id.replace(['/', '\\', ':'], "_");
            agent.set_tool_intent_log_dir(home.join(".sinocode").join("intents").join(safe));
            let injected = agent.recover_interrupted_tool_calls();
            if !injected.is_empty() {
                tracing::info!(
                    "崩溃恢复：注入 {} 个工具中断标记: {:?}",
                    injected.len(),
                    injected
                );
            }
        }
    }

    // 订阅事件流
    let event_rx = agent.subscribe();

    // 获取审批发送端
    let approval_sender = agent.approval_sender();
    {
        let mut tx = state.approval_tx.write().await;
        *tx = approval_sender;
    }

    // 获取 ask_user 用户输入发送端
    let user_input_sender = agent.user_input_sender();
    {
        let mut tx = state.user_input_tx.write().await;
        *tx = user_input_sender.clone();
    }
    state
        .feishu_bridge
        .set_user_input_tx(user_input_sender)
        .await;

    // 在后台运行 Agent
    let app_handle_clone = app_handle.clone();
    let current_messages = state.current_messages.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();

    // ── Slash 命令解析 & 模式/记忆集成（借鉴 MiMo-Code）──
    // 1. 如果用户输入以 / 开头，解析为 slash command 并构建增强提示词
    // 2. /mode <target> 特殊处理：先切换 ModeStateMachine 状态
    // 3. 非 Build 模式下，在消息前注入模式系统提示段
    // 4. 基于消息内容检索持久化记忆，注入相关上下文
    let effective_message = {
        let mut prompt = message.clone();

        // Slash 命令解析
        if let Some((cmd, args)) = SlashCommand::parse(&message) {
            // /mode 特殊处理：先切换模式状态
            if matches!(cmd, SlashCommand::Mode) && !args.is_empty() {
                if let Some(target_mode) = AgentMode::parse_str(args.trim()) {
                    let mut ms = state.mode_state.write().await;
                    if let Err(e) = ms.transition(target_mode) {
                        tracing::warn!("模式切换失败: {}", e);
                    } else {
                        tracing::info!("通过 /mode 命令切换到 {} 模式", target_mode.display_name());
                    }
                }
            }
            // v1.0.460：系统类命令在 GUI 真实执行，不再把「请LLM代为执行」的假提示词
            // 发给模型。旧实现里 /clear 只发一句"上下文已清空"（历史仍在）、/save
            // /export /rewind /undo /redo /compact 同样是指示模型做它做不到的事——
            // 这些命令在菜单里看似有效，实际全是假动作（CLI 侧本就真实现，GUI 缺失）。
            // 此处直接调用对应基础设施，结果以 system 事件回显到对话。
            match cmd {
                SlashCommand::Clear => {
                    state.current_messages.write().await.clear();
                    *state.context_snapshot.write().await = None;
                    state.current_events.write().await.clear();
                    persist_messages_now(state.clone(), &session_id).await;
                    emit_system_event(
                        &app_handle,
                        &session_id,
                        "✅ 已清空当前会话上下文：后续回复不再引用之前的任何内容。\n\
                         （界面中的历史消息保留供回看；如需视觉上全新的对话，请用「新对话」按钮。）"
                            .to_string(),
                    );
                    return Ok(session_id);
                }
                SlashCommand::Save => {
                    persist_messages_now(state.clone(), &session_id).await;
                    emit_system_event(&app_handle, &session_id, "✅ 会话已保存。".to_string());
                    return Ok(session_id);
                }
                SlashCommand::Export => match export_session_to_file(state.clone(), &session_id, &args).await
                {
                    Ok(path) => emit_system_event(
                        &app_handle,
                        &session_id,
                        format!("✅ 会话已导出：{}", path),
                    ),
                    Err(e) => emit_system_event(
                        &app_handle,
                        &session_id,
                        format!("❌ 导出失败：{}", e),
                    ),
                },
                SlashCommand::Rewind => {
                    let arg = args.trim().to_lowercase();
                    if arg == "list" || arg == "ls" {
                        // 列出检查点（描述承诺的「无参列出」由 /rewind list 承担；
                        // 无参默认回滚到最近检查点，与 CLI 和界面回退按钮一致）
                        let cb = {
                            let g = state.checkpoint_callback.read().await;
                            g.clone()
                        };
                        let text = match cb {
                            Some(cb) => {
                                let cps = cb.manager().list_checkpoints();
                                if cps.is_empty() {
                                    "📜 暂无检查点。".to_string()
                                } else {
                                    let mut t = String::from("📜 可用检查点（最新在前）：\n");
                                    for (i, cp) in cps.iter().take(10).enumerate() {
                                        t.push_str(&format!(
                                            "{}. [{}] {}（{}）\n",
                                            i + 1,
                                            cp.id,
                                            cp.description,
                                            cp.created_at.format("%m-%d %H:%M")
                                        ));
                                    }
                                    t.push_str("\n输入 /rewind 回滚到最近一个检查点。");
                                    t
                                }
                            }
                            None => "检查点管理器未初始化。".to_string(),
                        };
                        emit_system_event(&app_handle, &session_id, text);
                    } else {
                        match rewind_last_checkpoint(state.clone()).await {
                            Ok(r) => {
                                emit_system_event(
                                    &app_handle,
                                    &session_id,
                                    format!("⏪ {}（对话视图将自动刷新）", r.message),
                                );
                                let _ = app_handle.emit("reload-active-session", ());
                            }
                            Err(e) => emit_system_event(
                                &app_handle,
                                &session_id,
                                format!("❌ 回滚失败：{}", e),
                            ),
                        }
                    }
                    return Ok(session_id);
                }
                SlashCommand::Undo => {
                    let text = match state.executor.undo_last().await {
                        Ok(msg) => format!("↩️ {}", msg),
                        Err(e) => format!("❌ 撤销失败：{}", e),
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(session_id);
                }
                SlashCommand::Redo => {
                    let text = match state.executor.redo_last().await {
                        Ok(msg) => format!("↪️ {}", msg),
                        Err(e) => format!("❌ 重做失败：{}", e),
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(session_id);
                }
                SlashCommand::Compact => {
                    // 复用 compress_context 同一路径：运行中入队软中断，空闲直接压缩
                    let text = match compress_context(
                        state.clone(),
                        app_handle.clone(),
                        Some(args.clone()),
                        Some(session_id.clone()),
                    )
                    .await
                    {
                        Ok(mode) => {
                            if mode == "queued" {
                                "🧹 已请求压缩上下文：将在当前任务的安全点执行。".to_string()
                            } else {
                                "🧹 上下文已压缩。".to_string()
                            }
                        }
                        Err(e) => format!("❌ 压缩失败：{}", e),
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(session_id);
                }
                _ => {}
            }
            // 其余命令（提示词类 / 工作流类）：构建增强提示词
            let result = build_slash_prompt(&cmd, &args, None);
            prompt = result.prompt;
            tracing::info!(
                "Slash 命令 /{} 已展开为提示词（{} 字符）",
                cmd.name(),
                prompt.len()
            );
        }

        // 模式系统提示段注入（非 Build 模式）
        {
            let ms = state.mode_state.read().await;
            if ms.current != AgentMode::Build {
                let segment = ms.current.system_prompt_segment();
                if !segment.is_empty() {
                    prompt = format!("{}\n\n{}", segment, prompt);
                }
            }
        }

        // 持久化记忆上下文注入（基于消息内容检索相关记忆）
        {
            let store = state.memory_store.read().await;
            match store.inject_context(&message, 3) {
                Ok(memory_ctx) if !memory_ctx.is_empty() => {
                    prompt = format!("{}\n\n---\n用户请求：{}", memory_ctx, prompt);
                    tracing::info!("已注入 {} 字符的持久化记忆上下文", memory_ctx.len());
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("记忆上下文注入失败: {}", e);
                }
            }
        }

        prompt
    };

    // E4: clone pending_messages 供 spawn 任务完成后检查队列
    let pending_messages_clone = state.pending_messages.clone();
    let app_handle_for_queue = app_handle.clone();
    // Bug M3 修复：clone cancel_token 的 Arc 供 spawn 任务完成后清理
    let cancel_token_state = state.cancel_token.clone();
    // 克隆 context_snapshot 的 Arc，供 spawn 内访问最新值
    let context_snapshot_arc = state.context_snapshot.clone();
    // R21-FIX-004/001: 克隆运行时状态 Arc，供 async move 内部访问（避免 move state）
    let spawn_iteration_count = state.current_iteration_count.clone();
    let spawn_tool_call_decisions = state.current_tool_call_decisions.clone();
    // 审计日志：agent.run() 按值消费 AgentLoop，无法在运行结束后再调用其方法，
    // 因此单独持有共享 guard 的 Arc，用于本轮结束时把待写审计条目落盘。
    let audit_guard_for_run = state.sandbox_guard.clone();
    // v1.0.438：闭包外先取好项目根（async move 内部已不能再借用 state），
    // 供三处保存会话时记录项目归属，实现对话历史按项目隔离。
    // 直接存规范化结果 —— 同一 async 块内多处使用同一个 String 会被反复 move，
    // 预先算好只算一次，各处 clone 即可。
    let spawn_project_root = {
        let n = sinocode_core::session_store::normalize_project_root(
            &get_project_root(&state).await,
        );
        if n.is_empty() { None } else { Some(n) }
    };

    let handle = tauri::async_runtime::spawn(async move {
        let session_id = session_id_clone.clone();

        // 将 agent.run() 和事件消费放在两个并发 task 中，
        // 确保事件在 Agent 运行期间实时推送到前端，而非运行完成后才消费。
        //
        // agent_run_task: 运行 Agent，产生事件到 event_tx
        // event_consume_task: 消费 event_rx，将事件 emit 到前端
        // 两个 task 并发执行，通过 oneshot channel 传递运行结果

        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        // done 信号：agent_run 完成后通知 event_consume 进入排空模式
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        // v1.0.326：本轮运行的保存防覆盖守卫（周期快照 vs 最终/失败保存互斥）
        let save_guard = Arc::new(RunSaveGuard::default());
        let tick_save_guard = save_guard.clone();

        // Task 1: 运行 Agent（使用经 slash 命令展开、模式/记忆增强后的 effective_message）
        // 使用 catch_unwind 捕获 panic，防止 Agent 静默崩溃导致前端无响应
        // 添加超时检测：如果 Agent 运行超过 agent_timeout_secs 秒仍未完成，
        // 主动发送 error 事件，防止前端无限等待。
        // 注意：agent_timeout_secs 与 inference_timeout_secs 解耦——
        // 后者保护单次 LLM 调用（默认 120s），前者保护整个 agent.run()（默认 1800s）。
        let agent_run = async move {
            tracing::info!(
                "Agent 任务开始执行，消息长度: {} 字符，静止超时: {}s，外层兜底: {}s",
                effective_message.len(),
                agent_timeout_secs,
                agent_outer_timeout_secs
            );
            let timeout = tokio::time::Duration::from_secs(agent_outer_timeout_secs);
            let result = tokio::time::timeout(
                timeout,
                AssertUnwindSafe(agent.run(effective_message.clone())).catch_unwind(),
            )
            .await;
            // 审计日志：本轮 run（成功/失败/超时/panic）结束后立刻把待写队列落盘，
            // 否则用户关闭窗口或进程退出时，尚未写盘的审计证据会随内存一起丢失。
            if let Err(e) = audit_guard_for_run.read().await.flush_audit().await {
                tracing::warn!("Agent 运行结束：审计日志落盘失败: {}", e);
            }
            // 通知 event_consume：agent 已完成，进入排空模式
            let _ = done_tx.send(());
            match result {
                Ok(Ok(r)) => {
                    tracing::info!(
                        "Agent 运行完成，结果: {}",
                        if r.is_ok() { "成功" } else { "失败" }
                    );
                    let _ = result_tx.send(r);
                }
                Ok(Err(panic)) => {
                    let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                        s.to_string()
                    } else if let Some(s) = panic.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "未知 panic 类型".to_string()
                    };
                    tracing::error!("Agent 运行 panic: {}", msg);
                    let _ = result_tx.send(Err(sinocode_core::error::CoreError::Internal(format!(
                        "Agent 运行时发生 panic: {}",
                        msg
                    ))));
                }
                Err(_) => {
                    tracing::error!(
                        "Agent 运行异常挂死（外层兜底 {}s 触发）",
                        agent_outer_timeout_secs
                    );
                    let _ = result_tx.send(Err(sinocode_core::error::CoreError::Internal(
                        format!("Agent 运行异常挂死（超过外层兜底 {} 秒），任务已终止。若任务确实还在推进，请增加 agent_timeout_secs 配置或拆分任务。", agent_outer_timeout_secs),
                    )));
                }
            }
        };

        // Task 2: 实时消费事件流并推送到前端
        // 注意：event_tx 在 ToolExecutor 中有 clone，导致 event_rx 永远不会收到 None。
        // 解决方案：使用 done 信号，agent 完成后切换到超时排空模式（2秒），
        // 确保所有残余事件被消费后退出，避免 event_consume 永久挂起。
        let event_app_handle = app_handle_clone.clone();
        let consume_events = collected_events.clone();
        // 周期增量保存：克隆所需引用供事件消费任务内使用
        let save_session_store = session_store.clone();
        let save_current_messages = current_messages.clone();
        let save_events = collected_events.clone();
        let save_context_snapshot = context_snapshot_arc.clone();
        // 每 2 秒保存一次会话快照，防止 Agent 长时间运行期间断电/进程被杀丢失历史
        let mut save_interval = tokio::time::interval(tokio::time::Duration::from_secs(2));
        save_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // R21-FIX-004/001: 为 event_consume 闭包 clone 一份（避免 move 原始变量供后续代码使用）
        let ec_iteration_count = spawn_iteration_count.clone();
        let ec_tool_call_decisions = spawn_tool_call_decisions.clone();
        // v1.0.438：`event_consume` 是 async move 闭包，会把捕获的变量 move 走。
        // 闭包内（周期快照保存）用这一份克隆，闭包外的完成/错误保存仍用原变量。
        let ec_project_root = spawn_project_root.clone();
        let event_consume = async move {
            if let Some(mut rx) = event_rx {
                let mut done_rx = done_rx;
                // 思考事件前端推送限流：agent.rs 已按 50ms 合并小块，此处再做第二层
                // 降频（100ms 内最多推送一条 thinking），防止快速模型 thinking 洪泛
                // 冲击 IPC 与前端渲染主线程（冻结根因）。被限流的 thinking 仍会持久化，
                // 保证会话回放内容完整。
                let mut last_thinking_emit: Option<std::time::Instant> = None;
                const THINKING_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);
                // 命令输出事件限流：run_command 可能瞬间产出海量行（目录递归/大文件/长日志），
                // 逐条 emit 会洪泛 IPC 与前端渲染主线程（冻结根因）。100ms 内最多推送一条，
                // 其余仅持久化，保证 UI 始终可响应。
                let mut last_command_output_emit: Option<std::time::Instant> = None;
                const COMMAND_OUTPUT_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);
                // 工具调用事件限流：模型陷入"思考+工具调用循环"时（冻结场景），
                // 数百次 tool_call_started/finished 在短时间内连续 emit，逐条推送会
                // 洪泛 IPC 与前端渲染主线程。100ms 内最多推送一条，其余仅持久化。
                //
                // 注意：ToolCallStarted 与 ToolCallFinished 必须使用独立计时器，
                // 且 ToolCallFinished 永不限流。此前两者共用一个计时器，导致
                // read_file 等快速工具调用（<100ms 完成）的 finished 事件被限流
                // 丢弃，前端永远收不到完成通知，工具卡片一直显示"运行中"。
                let mut last_tool_call_started_emit: Option<std::time::Instant> = None;
                const TOOL_CALL_STARTED_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);
                loop {
                    tokio::select! {
                        // 周期增量保存
                        _ = save_interval.tick() => {
                            let iter = *ec_iteration_count.read().await;
                            let decisions = ec_tool_call_decisions.read().await.clone();
                            persist_session_snapshot(
                                save_session_store.clone(),
                                &session_id,
                                save_current_messages.clone(),
                                save_events.clone(),
                                sinocode_core::session::SessionStatus::Running,
                                None,
                                Some(save_context_snapshot.clone()),
                                iter,
                                decisions,
                                Some(&tick_save_guard),
                                // v1.0.438：记录项目归属，供对话历史隔离
                                ec_project_root.clone(),
                            ).await;
                        }
                        // 正常接收事件
                        event = rx.recv() => {
                            match event {
                                Some(event) => {
                                    // v1.0.202：事件数据构造提取为 build_agent_event_data，
                                    // 与排空模式共用，避免两处构造逻辑漂移（排空模式曾因此
                                    // 丢失 InferenceComplete 完整正文）。
                                    let event_data = build_agent_event_data(&session_id, &event);

                                    // 实时推送事件到前端（thinking/command_output/tool_call_started 事件限流：
                                    // 100ms 内最多推送一条，其余仅持久化，避免高频事件洪泛
                                    // 拖垮前端渲染主线程。tool_call_finished 永不限流，确保前端
                                    // 始终能收到工具调用完成通知，避免工具卡片永久显示"运行中"）
                                    let is_thinking = matches!(event, AgentStreamEvent::Thinking { .. });
                                    let is_command_output =
                                        matches!(event, AgentStreamEvent::CommandOutput { .. });
                                    let is_tool_call_started = matches!(
                                        event,
                                        AgentStreamEvent::ToolCallStarted { .. }
                                    );
                                    // tool_call_finished 永不限流（见上方注释），无需标记变量
                                    let throttled = if is_thinking {
                                        last_thinking_emit
                                            .map(|t| t.elapsed() < THINKING_EMIT_MIN_INTERVAL)
                                            .unwrap_or(false)
                                    } else if is_command_output {
                                        last_command_output_emit
                                            .map(|t| t.elapsed() < COMMAND_OUTPUT_EMIT_MIN_INTERVAL)
                                            .unwrap_or(false)
                                    } else if is_tool_call_started {
                                        last_tool_call_started_emit
                                            .map(|t| t.elapsed() < TOOL_CALL_STARTED_EMIT_MIN_INTERVAL)
                                            .unwrap_or(false)
                                    } else {
                                        // tool_call_finished 及其它事件永不限流
                                        false
                                    };
                                    if !throttled {
                                        if let Err(e) = event_app_handle.emit("agent-event", &event_data) {
                                            tracing::warn!("推送 Agent 事件到前端失败: {}", e);
                                        }
                                        if is_thinking {
                                            last_thinking_emit = Some(std::time::Instant::now());
                                        } else if is_command_output {
                                            last_command_output_emit = Some(std::time::Instant::now());
                                        } else if is_tool_call_started {
                                            last_tool_call_started_emit = Some(std::time::Instant::now());
                                        }
                                    }

                                    // 收集事件用于会话恢复（剔除无展示价值的状态变更事件）
                                    if !matches!(event, AgentStreamEvent::StateChanged { .. }) {
                                        consume_events.write().await.push(event.clone());
                                    }

                                    // R21-FIX-004: 实时更新当前迭代计数，用于保存到 session 恢复状态栏 Iter
                                    if let AgentStreamEvent::InferenceStart { iteration, .. } = &event {
                                        *ec_iteration_count.write().await = *iteration;
                                    } else if let AgentStreamEvent::SessionStats { iteration_count, .. } = &event {
                                        *ec_iteration_count.write().await = *iteration_count;
                                    }
                                }
                                None => break, // channel 已关闭
                            }
                        }
                        // agent_run 完成，进入排空模式：继续消费残余事件，但 2 秒后强制退出
                        _ = &mut done_rx => {
                            tracing::info!("Agent 已完成，事件消费进入排空模式（2秒超时）");
                            loop {
                                match tokio::time::timeout(
                                    tokio::time::Duration::from_secs(2),
                                    rx.recv(),
                                ).await {
                                    Ok(Some(event)) => {
                                        // v1.0.202 修复：排空模式与主循环共用 build_agent_event_data，
                                        // 携带完整事件数据。此前仅 Done/Error/SessionStats 有完整数据，
                                        // 其余事件（含 InferenceComplete）退化为空 data——任务收尾竞态下
                                        // 总结正文为空被前端丢弃，实时渲染只能用丢片的 token 累积，
                                        // 导致完成总结缺行且未格式化（重开软件才正常）。
                                        let event_data = build_agent_event_data(&session_id, &event);
                                        if let Err(e) = event_app_handle.emit("agent-event", &event_data) {
                                            tracing::warn!("排空模式推送事件失败: {}", e);
                                        }
                                        if !matches!(event, AgentStreamEvent::StateChanged { .. }) {
                                            consume_events.write().await.push(event);
                                        }
                                    }
                                    Ok(None) => break, // channel 已关闭
                                    Err(_) => {
                                        tracing::info!("事件排空超时退出（2秒）");
                                        break;
                                    }
                                }
                            }
                            break; // 退出外层循环
                        }
                    }
                }
            }
        };

        // 并发运行 Agent 和事件消费，当外层任务被 abort 时两者同时被取消
        // P7.3g: event_consume 同样用 catch_unwind 包裹，与 agent_run 对称。
        // 若 event_consume panic（如 emit 或序列化异常），panic 会通过 join! 传播，
        // 导致整个 spawn 任务 panic，JoinHandle 错误被静默丢弃，前端无响应。
        let event_consume_safe = AssertUnwindSafe(event_consume).catch_unwind();
        let (_agent_outcome, event_consume_outcome) = tokio::join!(agent_run, event_consume_safe);
        if let Err(panic_payload) = event_consume_outcome {
            tracing::error!("event_consume 发生 panic: {:?}", panic_payload);
        }

        // 获取运行结果
        let result = result_rx.await.unwrap_or_else(|_| {
            Err(sinocode_core::error::CoreError::Internal(
                "Agent 运行结果获取失败".to_string(),
            ))
        });

        // 处理 Agent 运行结果
        match result {
            Ok((output, agent_messages)) => {
                // 竞态窗口残留 steer 接管：Agent 运行期间用户发送的补充消息
                // （queue_user_steer → soft_interrupt 队列）若在最后一次迭代边界之后
                // 才到达（Agent 已不会再进入新迭代边界消费），会残留队列无人处理，
                // 导致"消息排队了但没真正发给 LLM"。此处将残留的用户消息转交 E4
                // pending_messages 队列，由下方 E4 逻辑 emit `process-queued-message`
                // 让前端重新发送，形成闭环（Agent 运行中的常规消息仍走迭代边界注入）。
                {
                    let leftover = sinocode_core::soft_interrupt::take_source_soft_interrupt(
                        &session_id_clone,
                        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
                    );
                    if !leftover.is_empty() {
                        tracing::info!(
                            "QueuedMessages: Agent 完成，转交 {} 条残留补充消息到 E4 队列",
                            leftover.len()
                        );
                        let mut queue = pending_messages_clone.lock().await;
                        for i in leftover {
                            queue.push_back(QueuedMessage {
                                message: i.content,
                                images: None,
                                model: None,
                            });
                        }
                    }
                }

                // v1.0.326：先标记运行结束，再替换消息并最终保存——残留的周期快照
                // 持锁后会看到 finished=true 而放弃，杜绝旧消息覆盖最终结果。
                save_guard.mark_finished();

                // 用 Agent 返回的完整消息历史替换 current_messages
                // 这解决了"上下文没有记忆"问题：agent_messages 包含完整的对话历史
                // （之前的历史 + 本次用户消息 + 工具调用 + 工具结果 + 最终回复）
                // 过滤 system 角色消息（系统提示词每次由 step_build_prompt 重新生成，
                // 避免加载会话时显示系统提示词）
                {
                    let mut msgs = current_messages.write().await;
                    msgs.clear();
                    for m in agent_messages {
                        // 过滤 system 消息（每轮重建）与 few-shot 教学消息（每轮重新注入，
                        // 不能作为聊天历史累积，否则恢复/续聊时重复发送并误导模型）
                        if m.role != "system" && m.name.as_deref() != Some("fewshot") {
                            msgs.push(m);
                        }
                    }
                    // Error 输出时 agent 未将错误消息推入 self.messages，需手动追加
                    if let AgentOutput::Error(err) = &output {
                        msgs.push(ModelChatMessage::assistant(format!("[错误] {}", err)));
                    }
                }

                // 最终保存（Completed）：与周期快照共用守卫锁，内部会再次过滤
                // system 消息与 session-context 信封
                let iter = *spawn_iteration_count.read().await;
                let decisions = spawn_tool_call_decisions.read().await.clone();
                persist_session_snapshot(
                    session_store.clone(),
                    &session_id_clone,
                    current_messages.clone(),
                    collected_events.clone(),
                    sinocode_core::session::SessionStatus::Completed,
                    None,
                    Some(context_snapshot_arc.clone()),
                    iter,
                    decisions,
                    Some(&save_guard),
                    // v1.0.438：记录项目归属，供对话历史隔离
                    spawn_project_root.clone(),
                )
                .await;
            }
            Err(e) => {
                tracing::error!("Agent 运行失败: {}", e);
                let event_data = AgentEventData {
                    event_type: "error".to_string(),
                    session_id: session_id_clone.clone(),
                    data: serde_json::json!({ "message": format!("Agent 运行失败: {}", e) }),
                };
                let _ = app_handle_clone.emit("agent-event", &event_data);

                // v1.0.326：失败路径同样先置位 finished，防止周期快照覆盖错误态保存
                save_guard.mark_finished();
                let iter = *spawn_iteration_count.read().await;
                let decisions = spawn_tool_call_decisions.read().await.clone();
                persist_session_snapshot(
                    session_store.clone(),
                    &session_id_clone,
                    current_messages.clone(),
                    collected_events.clone(),
                    sinocode_core::session::SessionStatus::Error,
                    None,
                    Some(context_snapshot_arc.clone()),
                    iter,
                    decisions,
                    Some(&save_guard),
                    // v1.0.438：记录项目归属，供对话历史隔离
                    spawn_project_root.clone(),
                )
                .await;
            }
        }
        // Agent 句柄由下一次 send_message 或 stop_inference 清理

        // Bug M3 修复：推理正常完成（Ok 或 Err）后清理 cancel_token，
        // 避免下一次推理前残留的旧 token 被误触发；
        // 下一次 send_message 时会重新写入新 token（见 1112 行）
        *cancel_token_state.write().await = None;

        // E4: Queued Prompts — 推理完成后检查队列，自动处理下一条排队消息
        {
            let mut queue = pending_messages_clone.lock().await;
            if let Some(next_msg) = queue.pop_front() {
                let remaining = queue.len();
                drop(queue); // 释放队列锁
                tracing::info!(
                    "推理完成，自动处理队列中的下一条消息（剩余 {} 条）：{}",
                    remaining,
                    next_msg.message
                );
                let _ = app_handle_for_queue.emit(
                    "process-queued-message",
                    serde_json::json!({
                        "message": next_msg.message,
                        "images": next_msg.images,
                        "model": next_msg.model,
                        "queue_remaining": remaining
                    }),
                );
            }
        }
    });

    // 保存 Agent 句柄
    {
        let mut handle_guard = state.agent_handle.write().await;
        *handle_guard = Some(handle);
    }

    Ok(session_id)
}

/// E4: 获取待处理消息队列
#[tauri::command]
async fn get_pending_messages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<serde_json::Value>, String> {
    let queue = state.pending_messages.lock().await;
    Ok(queue
        .iter()
        .map(|msg| {
            serde_json::json!({
                "message": msg.message,
                "has_images": msg.images.is_some(),
                "model": msg.model,
            })
        })
        .collect())
}

/// E4: 清空待处理消息队列
#[tauri::command]
async fn clear_pending_messages(state: tauri::State<'_, Arc<AppState>>) -> Result<usize, String> {
    let mut queue = state.pending_messages.lock().await;
    let count = queue.len();
    queue.clear();
    Ok(count)
}

/// 获取对话历史
#[tauri::command]
async fn get_messages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ChatMessageData>, String> {
    let messages = state.current_messages.read().await;
    Ok(messages
        .iter()
        .map(|m| ChatMessageData {
            role: m.role.clone(),
            content: m.content.as_text(),
            tool_calls: m.tool_calls.as_ref().map(|tcs| {
                tcs.iter()
                    .map(|tc| ToolCallData {
                        id: tc.id.clone(),
                        name: tc.function.name.clone(),
                        arguments: tc.function.arguments.clone(),
                    })
                    .collect()
            }),
        })
        .collect())
}

/// 停止当前推理
#[tauri::command]
async fn stop_inference(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "收到停止推理请求，会话: {}",
        state
            .current_session_id
            .read()
            .await
            .clone()
            .unwrap_or_default()
    );
    // 先取出句柄并释放锁，避免嵌套锁获取导致死锁
    let handle_to_abort = {
        let mut handle_guard = state.agent_handle.write().await;
        handle_guard.take()
    };

    if let Some(handle) = handle_to_abort {
        // 读取当前 session_id，用于发送 done 事件
        let session_id = state
            .current_session_id
            .read()
            .await
            .clone()
            .unwrap_or_default();

        // 先触发取消令牌：让 WaitingApproval 的 tokio::select! 优雅退出
        // 若 agent 正阻塞在 approval_rx.recv().await，token.cancel() 会立即唤醒
        let cancel_token = { state.cancel_token.write().await.take() };
        if let Some(token) = &cancel_token {
            token.cancel();
        }

        // 再 abort tokio task，取消整个 agent_run + event_consume
        // abort 作为兜底：若 agent 不在 WaitingApproval（如推理中），仍需 abort 强制取消
        handle.abort();

        // 清除审批通道（避免泄漏；此时 Agent task 已被取消，不会再使用）
        *state.approval_tx.write().await = None;
        // 清除 ask_user 用户输入通道（避免泄漏）
        *state.user_input_tx.write().await = None;
        state.feishu_bridge.set_user_input_tx(None).await;

        // v1.0.434：中断提示精简为**一行**。
        //
        // 此前这里会拼一段结构化「进度报告」：任务步骤 ✅/⬜ 列表、工具调用次数、
        // 「中断原因」「执行情况」「您可以在新对话中继续执行剩余任务」……
        // 这些都是**编造出来的收尾文案**：
        // - 步骤进度在任务步骤条里已经实时展示过，中断后再复述一遍纯属重复；
        // - 工具调用次数对「接下来做什么」没有决策价值；
        // - 「请在新对话继续」是未经请求的指导 —— 主流 harness
        //   （Claude Code / Codex / Aider）中断时只做一件事：停下 + 一行提示。
        //
        // 仍需保留 `<interrupt-start>` 标记（不能整段删掉）：前端
        // chatTransformers 靠它把本轮判定为「中断」而非「正常完成」——
        // 否则 done 事件会补一个 `<summary-start>` 标记，把中断轮误判为已完成，
        // 并且已流式输出的正文会被覆盖。进度信息由 interrupt_reason + 前端横幅承担。
        let summary = "<interrupt-start>\n⚠ 任务已被您主动中断\n</interrupt-end>".to_string();

        // 追加到事件流，确保会话持久化后重载仍能看到中断总结
        state
            .current_events
            .write()
            .await
            .push(AgentStreamEvent::InferenceComplete {
                content: summary.clone(),
                has_tool_calls: false,
                prompt_tokens: None,
                completion_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            });

        // 保存已产生的会话快照：abort 后最终保存逻辑不会执行，
        // 这里主动保存一次，避免用户中断时已产生的消息/工具事件丢失
        if !session_id.is_empty() {
            let iter = *state.current_iteration_count.read().await;
            let decisions = state.current_tool_call_decisions.read().await.clone();
            persist_session_snapshot(
                state.session_store.clone(),
                &session_id,
                state.current_messages.clone(),
                state.current_events.clone(),
                sinocode_core::session::SessionStatus::Running,
                Some("用户手工中断".to_string()),
                Some(state.context_snapshot.clone()),
                iter,
                decisions,
                None,
                // v1.0.438：记录项目归属，供对话历史隔离
                Some(sinocode_core::session_store::normalize_project_root(
                    &get_project_root(&state).await,
                ))
            )
            .await;
        }

        // 向前端发送中断总结事件（前端渲染为结构化总结）
        let summary_event = AgentEventData {
            event_type: "inference_complete".to_string(),
            session_id: session_id.clone(),
            data: serde_json::json!({ "content": summary, "has_tool_calls": false }),
        };
        if let Err(e) = app_handle.emit("agent-event", &summary_event) {
            tracing::warn!("发送中断总结事件到前端失败: {}", e);
        }

        // 向前端发送 done 事件，让 UI 停止转圈
        // 关键：abort 后 tokio::join! 之后的代码（result_rx.await、会话保存、done/error 事件）
        // 全部不会执行，event_consume 也不会发送残余事件。
        // 因此必须显式发送 done 事件到前端，否则前端永远收不到 done/error 事件。
        // 使用 done 而非 error：取消是用户主动行为，不应显示为错误消息。
        // done 事件在 useAgent 中会 setIsRunning(false)，在 appendEvents 中仅 flushStreaming 不生成显示项。
        let event_data = AgentEventData {
            event_type: "done".to_string(),
            session_id,
            data: serde_json::json!({ "message": "任务已取消" }),
        };
        if let Err(e) = app_handle.emit("agent-event", &event_data) {
            tracing::warn!("发送取消事件到前端失败: {}", e);
        }

        tracing::info!("用户中断 Agent 推理，已发送 done 事件到前端");
        Ok(())
    } else {
        Err("当前没有正在运行的推理任务".to_string())
    }
}

/// 记录当前会话被中断的原因（前端在检测到本轮任务超时/无响应时调用，
/// 以便重开应用后仍能恢复显示中断提示）。用户主动停止已由 stop_inference 直接持久化。
#[tauri::command]
async fn set_session_interrupt(
    state: tauri::State<'_, Arc<AppState>>,
    reason: String,
) -> Result<(), String> {
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_default();
    if session_id.is_empty() {
        return Ok(());
    }
    let session_store = state.session_store.clone();
    match session_store.load(&session_id).await {
        Ok(mut data) => {
            data.interrupt_reason = Some(reason);
            if let Err(e) = session_store.save_data(&data).await {
                tracing::warn!("保存中断原因失败: {}", e);
            }
            Ok(())
        }
        Err(e) => Err(format!("加载会话失败: {}", e)),
    }
}

/// 子代理信息（前端展示用）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SubagentInfoDto {
    id: String,
    name: String,
    agent_type: String,
    status: String,
    started_at: String,
    elapsed_secs: u64,
}

/// 列出当前活跃的子代理
#[tauri::command]
async fn list_subagents(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SubagentInfoDto>, String> {
    // 先 clone Arc 释放读锁，避免跨 list_active().await 持有外层锁
    let mgr = {
        let mgr_guard = state.subagent_manager.read().await;
        mgr_guard.as_ref().map(|m| m.clone())
    };
    if let Some(mgr) = mgr {
        let infos = mgr.list_active().await;
        let now = chrono::Utc::now();
        Ok(infos
            .into_iter()
            .map(|info| SubagentInfoDto {
                id: info.id,
                name: info.name,
                agent_type: format!("{:?}", info.agent_type).to_lowercase(),
                status: format!("{:?}", info.status).to_lowercase(),
                started_at: info.started_at.to_rfc3339(),
                elapsed_secs: (now - info.started_at).num_seconds().max(0) as u64,
            })
            .collect())
    } else {
        Ok(vec![])
    }
}

/// 取消指定子代理
#[tauri::command]
async fn cancel_subagent(id: String, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    // 先 clone Arc 释放读锁，避免跨 cancel().await 持有外层锁（cancel 内部获取 active_agents 写锁）
    let mgr = {
        let mgr_guard = state.subagent_manager.read().await;
        mgr_guard
            .as_ref()
            .map(|m| m.clone())
            .ok_or_else(|| "子代理管理器未初始化".to_string())?
    };
    mgr.cancel(&id).await.map_err(|e| e.to_string())
}

/// 健康检查返回结构
#[derive(Debug, Clone, serde::Serialize)]
struct HealthCheckResult {
    connected: bool,
    /// 失败时的错误信息（连接成功时为 None）
    error: Option<String>,
    /// 使用的 provider 名称
    provider: Option<String>,
    /// 使用的模型名称
    model: Option<String>,
}

/// 连接健康检查
///
/// 尝试使用 provider 发送一个最小请求，验证 API 连接是否可用。
/// 当传入 model 参数时，遍历所有已注册提供商找到支持该模型的提供商进行检测；
/// 否则使用当前默认 provider 检测。
/// 注意：健康检查会消耗少量 API token。
#[tauri::command]
async fn health_check(
    state: tauri::State<'_, Arc<AppState>>,
    model: Option<String>,
) -> Result<HealthCheckResult, String> {
    let config = state.config.read().await;
    let provider_name = config.general.default_provider.clone();
    drop(config);

    if provider_name.is_empty() {
        return Ok(HealthCheckResult {
            connected: false,
            error: Some("未配置默认模型提供商".to_string()),
            provider: None,
            model: None,
        });
    }

    // 根据模型名查找正确的提供商（类似 send_message 的查找逻辑）
    let provider = if let Some(model_name) = &model {
        let router = state.router.read().await;
        let mut found_provider: Option<Arc<dyn ModelProvider>> = None;
        for name in router.list_providers() {
            if let Some(p) = router.get_provider(name) {
                let cfg = p.config();
                // 优先按 available_models 匹配；若不匹配，再按 provider 的默认 model 字段匹配
                // （某些 provider 的 default_model 与 available_models 不一致，按此也能锁定归属）。
                if cfg.available_models.iter().any(|m| m == model_name)
                    || cfg.default_model == *model_name
                {
                    found_provider = Some(p.clone());
                    tracing::info!("健康检查: 模型 '{}' 匹配到提供商 '{}'", model_name, name);
                    break;
                }
            }
        }
        if found_provider.is_none() {
            tracing::warn!(
                "健康检查: 模型 '{}' 未匹配到任何提供商，使用默认提供商",
                model_name
            );
        }
        found_provider.or_else(|| {
            router
                .default_provider_name()
                .and_then(|n| router.get_provider(n).cloned())
        })
    } else {
        state.get_default_provider().await
    };

    match provider {
        Some(provider) => {
            let cfg = provider.config();
            let default_model = cfg.default_model.clone();
            let available_models = cfg.available_models.clone();

            // R20-BUG-002: 健康检查使用的模型：
            // 1. 优先使用前端传入的 model（用户在 ChatPanel 切换的模型）
            // 2. 其次 default_model，但如果它不在 available_models 中
            //    （且 available_models 非空），则使用 available_models 的第一个模型
            let model = if let Some(m) = model {
                m
            } else if !available_models.is_empty() && !available_models.contains(&default_model) {
                tracing::warn!(
                    "健康检查: default_model '{}' 不在 available_models {:?} 中，改用 '{}'",
                    default_model,
                    available_models,
                    available_models[0]
                );
                available_models[0].clone()
            } else {
                default_model
            };

            let request = ChatRequest::new(&model, vec![ModelChatMessage::user("ping")])
                // R21-FIX-003: health_check 使用 max_tokens=1 可能导致某些 OpenAI 兼容提供商
                // （如 minimax-m2.5、GLM-5-Base 等）拒绝请求或返回异常，
                // 因为它们对极小 max_tokens 有限制或存在 bug。
                // 改为 10，与 provider_doctor.rs 中的测试一致，确保兼容性。
                .with_max_tokens(10);
            match provider.chat(request).await {
                Ok(resp) => {
                    // R21-FIX-003: 判断"连接是否可用"应以是否成功拿到合法的模型响应为准，
                    // 而不是要求返回的正文非空。推理类模型在 max_tokens 较小（如 ping）
                    // 时会优先把预算用于思考、正文可能为空；
                    // 只要 API 正常返回且至少含一个 choice，就说明连接是通的，
                    // 否则会出现"模型连接正常却显示未连接"的误报。
                    let has_choice = !resp.choices.is_empty();
                    if has_choice {
                        Ok(HealthCheckResult {
                            connected: true,
                            error: None,
                            provider: Some(provider_name),
                            model: Some(model),
                        })
                    } else {
                        tracing::warn!(
                            "健康检查返回了空 choices (provider={}, model={})",
                            provider_name,
                            model
                        );
                        Ok(HealthCheckResult {
                            connected: false,
                            error: Some("提供商未返回任何候选响应".to_string()),
                            provider: Some(provider_name),
                            model: Some(model),
                        })
                    }
                }
                Err(e) => {
                    let err_str = e.to_string();
                    tracing::warn!(
                        "健康检查失败 (provider={}, model={}): {}",
                        provider_name,
                        model,
                        err_str
                    );
                    Ok(HealthCheckResult {
                        connected: false,
                        error: Some(err_str),
                        provider: Some(provider_name),
                        model: Some(model),
                    })
                }
            }
        }
        None => {
            tracing::warn!("健康检查无法获取默认 provider: {}", provider_name);
            Ok(HealthCheckResult {
                connected: false,
                error: Some(format!("无法获取提供商 '{}'，请检查配置", provider_name)),
                provider: Some(provider_name),
                model: None,
            })
        }
    }
}

/// 优化用户输入的提示词：调用默认 provider，让 LLM 重写为更清晰、具体、有效的提示词
#[tauri::command]
async fn optimize_prompt(
    state: tauri::State<'_, Arc<AppState>>,
    input: String,
) -> Result<String, String> {
    if input.trim().is_empty() {
        return Err("输入为空，无法优化".to_string());
    }

    let provider = state
        .get_default_provider()
        .await
        .ok_or_else(|| "无法获取默认模型提供商，请检查配置".to_string())?;

    let cfg = provider.config();
    let model =
        if !cfg.available_models.is_empty() && !cfg.available_models.contains(&cfg.default_model) {
            cfg.available_models[0].clone()
        } else {
            cfg.default_model.clone()
        };

    let system_prompt =
        "你是一位提示词工程专家。请将用户提供的原始提示词优化为更清晰、更具体、更有效的版本。\
要求：\n\
1. 保留用户原始意图，不改变核心诉求，不擅自扩大或缩小范围\n\
2. 补充必要的上下文、约束条件、角色定义和输出格式要求，让模型明确该做什么、不该做什么\n\
3. 使用结构化表达（分点、步骤、Markdown 标题等）提升可执行性；复杂任务拆解为有序步骤\n\
4. 明确成功标准与边界情况处理，使产出可验证\n\
5. 去除冗余措辞和客套话，保持简洁但信息完整\n\
6. 仅输出优化后的提示词本身，不要任何解释、前后缀或包裹符号（如代码块标记）\n\
7. 使用与原始提示词相同的语言";

    let request = ChatRequest::new(
        &model,
        vec![
            ModelChatMessage::system(system_prompt),
            ModelChatMessage::user(&input),
        ],
    );

    match provider.chat(request).await {
        Ok(response) => {
            let optimized = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            if optimized.trim().is_empty() {
                Err("模型返回空结果".to_string())
            } else {
                Ok(optimized)
            }
        }
        Err(e) => Err(format!("优化提示词失败: {}", e)),
    }
}

// =============================================================================
// Tauri Commands - 聊天（兼容旧接口）
// =============================================================================

/// 发送消息给 AI - 使用实际模型路由（兼容旧前端接口）
#[tauri::command]
async fn chat(
    state: tauri::State<'_, Arc<AppState>>,
    request: FrontendChatRequest,
) -> Result<ChatResponse, String> {
    let router = state.router.read().await;

    if router.provider_count() == 0 {
        return Ok(ChatResponse {
            reply: "[提示] 未配置任何模型提供商，请在配置文件中添加 API Key。".to_string(),
            model: "none".to_string(),
            tokens_used: 0,
        });
    }

    let model = request.model.unwrap_or_else(|| "default".to_string());
    let chat_request = ChatRequest::new(&model, vec![ModelChatMessage::user(&request.message)]);

    match router.route_and_chat(&request.message, chat_request).await {
        Ok(response) => {
            let reply = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            Ok(ChatResponse {
                reply,
                model: response.model,
                tokens_used: response.usage.total_tokens,
            })
        }
        Err(e) => Ok(ChatResponse {
            reply: format!("[模型调用失败] {}", e),
            model,
            tokens_used: 0,
        }),
    }
}

/// 内联代码补全
#[tauri::command]
async fn inline_completion(
    state: tauri::State<'_, Arc<AppState>>,
    request: InlineCompletionRequest,
) -> Result<InlineCompletionResponse, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置模型提供商".to_string());
    }

    let context_lines = request.context_lines.unwrap_or(20);
    let language = request.language.as_deref().unwrap_or("代码");

    // 根据光标位置截取上下文
    let lines: Vec<&str> = request.content.lines().collect();
    let cursor_line = request.cursor_line.min(lines.len().saturating_sub(1));
    let start_line = cursor_line.saturating_sub(context_lines / 2);
    let end_line = (cursor_line + context_lines / 2).min(lines.len());
    let context = lines[start_line..end_line].join("\n");

    let prompt = format!(
        "你是一名 {} 编程助手。请根据以下光标位置的上下文，只给出接下来要补全的代码片段，不要解释，不要重复已有内容。\n\n文件: {}\n上下文:\n{}{}\n\n光标位于第 {} 行第 {} 列。请只输出补全代码:",
        language,
        request.file_path,
        context,
        "",
        request.cursor_line + 1,
        request.cursor_column + 1
    );

    let chat_request = ChatRequest::new("default", vec![ModelChatMessage::user(&prompt)])
        .with_max_tokens(256)
        .with_temperature(0.2);

    let start = std::time::Instant::now();

    // P2-盲区六：优先使用快速模型（Groq > DeepSeek > Ollama），降低补全延迟
    // Groq 推理延迟 ~200ms，DeepSeek ~500ms，Ollama 本地 ~100ms
    let fast_priority = [
        sinocode_models::ProviderType::Groq,
        sinocode_models::ProviderType::DeepSeek,
        sinocode_models::ProviderType::Ollama,
    ];

    for ptype in &fast_priority {
        for name in router.list_providers() {
            if let Some(provider) = router.get_provider(name) {
                if provider.provider_type() == *ptype {
                    if let Some(models) = router.list_models(name) {
                        if let Some(first_model) = models.first() {
                            let mut req = chat_request.clone();
                            req.model = first_model.clone();
                            tracing::info!("内联补全使用快速模型: {} / {}", name, first_model);
                            match provider.chat(req).await {
                                Ok(response) => {
                                    let completion = response
                                        .choices
                                        .first()
                                        .map(|c| c.message.content.as_text())
                                        .unwrap_or_default();
                                    let completion = clean_completion(&completion, language);
                                    return Ok(InlineCompletionResponse {
                                        completion,
                                        confidence: 0.85,
                                        model: response.model,
                                        latency_ms: start.elapsed().as_millis() as u64,
                                    });
                                }
                                Err(e) => {
                                    tracing::warn!("快速补全模型 {} 失败，尝试下一个: {}", name, e);
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 回退到默认路由（使用主模型）
    tracing::info!("内联补全回退到默认路由");
    match router.route_and_chat(&prompt, chat_request).await {
        Ok(response) => {
            let completion = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            let completion = clean_completion(&completion, language);
            Ok(InlineCompletionResponse {
                completion,
                confidence: 0.85,
                model: response.model,
                latency_ms: start.elapsed().as_millis() as u64,
            })
        }
        Err(e) => Err(format!("补全失败: {}", e)),
    }
}

/// 清理模型返回的补全文本：去除代码块标记和语言前缀
fn clean_completion(completion: &str, language: &str) -> String {
    completion
        .trim_start_matches("```")
        .trim_start_matches(&format!("{}\n", language))
        .trim_start_matches("plaintext\n")
        .trim_end_matches("```")
        .trim()
        .to_string()
}

/// 内联 AI 编辑（Ctrl+K）
///
/// 根据自然语言指令修改选中的代码片段，返回修改后的完整代码。
/// 使用单次模型调用，不走完整 agent loop，避免副作用。
#[tauri::command]
async fn inline_edit(
    state: tauri::State<'_, Arc<AppState>>,
    request: InlineEditRequest,
) -> Result<String, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置模型提供商".to_string());
    }

    let language = request
        .language
        .as_deref()
        .map(|l| l.to_string())
        .unwrap_or_else(|| {
            std::path::Path::new(&request.file_path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("代码")
                .to_string()
        });
    let prompt = format!(
        "你是一名 {} 编程专家。请根据以下指令修改选中的代码。只返回修改后的完整代码，不要解释，不要使用 markdown 代码块标记。\n\n指令：{}\n\n代码：\n{}",
        language, request.instruction, request.selected_text
    );

    let chat_request = ChatRequest::new("default", vec![ModelChatMessage::user(&prompt)])
        .with_max_tokens(2048)
        .with_temperature(0.3);

    match router.route_and_chat(&prompt, chat_request).await {
        Ok(response) => {
            let edited = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            // 去除可能的代码块标记
            let edited = edited
                .trim_start_matches("```")
                .trim_start_matches(&format!("{}\n", language))
                .trim_start_matches("plaintext\n")
                .trim_end_matches("```")
                .trim()
                .to_string();
            Ok(edited)
        }
        Err(e) => Err(format!("内联编辑失败: {}", e)),
    }
}

/// 检查文件诊断信息（lint）
///
/// 根据文件类型运行对应的 linter，返回诊断列表。
/// Rust: cargo clippy; TypeScript: tsc; Python: ruff; Go: go vet
#[tauri::command]
async fn lint_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Vec<DiagnosticInfo>, String> {
    let working_dir = get_project_root(&state).await;
    let ext = std::path::Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();

    let (linter, args): (String, Vec<String>) = match ext.as_str() {
        "rs" => (
            "cargo".to_string(),
            vec!["clippy".to_string(), "--message-format=json".to_string()],
        ),
        // R3b-13: 此前 tsc 未传文件路径，会检查整个项目所有 TS 文件，
        // 与 lint_file 单文件语义不符且耗时过长。改为只检查目标文件。
        "ts" | "tsx" => (
            "npx".to_string(),
            vec!["tsc".to_string(), "--noEmit".to_string(), path.clone()],
        ),
        "py" => (
            "ruff".to_string(),
            vec![
                "check".to_string(),
                "--format=json".to_string(),
                path.clone(),
            ],
        ),
        "go" => ("go".to_string(), vec!["vet".to_string(), path.clone()]),
        _ => return Ok(Vec::new()),
    };

    let mut result = tokio::task::spawn_blocking(move || -> Result<Vec<DiagnosticInfo>, String> {
        let mut cmd = std::process::Command::new(linter);
        cmd.args(&args).current_dir(&working_dir);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let output = cmd
            .output()
            .map_err(|e| format!("运行 linter 失败: {}", e))?;

        let stdout = decode_terminal_output(&output.stdout);
        let stderr = decode_terminal_output(&output.stderr);
        let combined = format!("{}\n{}", stdout, stderr);

        let diagnostics = match ext.as_str() {
            "rs" => parse_cargo_clippy(&combined),
            "ts" | "tsx" => parse_tsc(&combined),
            "py" => parse_ruff(&stdout),
            "go" => parse_go_vet(&combined),
            _ => Vec::new(),
        };
        Ok(diagnostics)
    })
    .await
    .map_err(|e| format!("lint 任务失败: {}", e))??;

    // R9-F13: 为所有诊断补充 file_path，使前端 DiagnosticItem 类型完整
    for d in &mut result {
        d.file_path = path.clone();
    }

    Ok(result)
}

/// 解析 cargo clippy JSON 输出
fn parse_cargo_clippy(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(line) {
            if json.get("reason").and_then(|r| r.as_str()) == Some("compiler-message") {
                if let Some(msg) = json.get("message") {
                    let level = msg
                        .get("level")
                        .and_then(|l| l.as_str())
                        .unwrap_or("warning");
                    let message = msg.get("message").and_then(|m| m.as_str()).unwrap_or("");
                    let code = msg
                        .get("code")
                        .and_then(|c| c.get("code"))
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string());
                    if let Some(spans) = msg.get("spans").and_then(|s| s.as_array()) {
                        for span in spans {
                            if span.get("is_primary").and_then(|p| p.as_bool()) == Some(true) {
                                let line =
                                    span.get("line_start").and_then(|l| l.as_u64()).unwrap_or(1)
                                        as u32;
                                let column =
                                    span.get("column_start")
                                        .and_then(|c| c.as_u64())
                                        .unwrap_or(1) as u32;
                                let end_line = span
                                    .get("line_end")
                                    .and_then(|l| l.as_u64())
                                    .unwrap_or(line as u64)
                                    as u32;
                                let end_column = span
                                    .get("column_end")
                                    .and_then(|c| c.as_u64())
                                    .unwrap_or(column as u64)
                                    as u32;
                                let severity = match level {
                                    "error" => "error",
                                    "warning" => "warning",
                                    _ => "info",
                                };
                                diagnostics.push(DiagnosticInfo {
                                    severity: severity.to_string(),
                                    message: message.to_string(),
                                    line,
                                    column,
                                    end_line,
                                    end_column,
                                    code: code.clone(),
                                    file_path: String::new(),
                                });
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    diagnostics
}

/// 解析 tsc 输出
fn parse_tsc(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        // tsc 输出格式: file.ts(line,col): error TS1234: message
        if let Some(rest) = line.find("(") {
            let (_file, rest) = line.split_at(rest);
            if let Some(end) = rest.find("): ") {
                let coords = &rest[1..end];
                let parts: Vec<&str> = coords.split(',').collect();
                if parts.len() >= 2 {
                    let line_num = parts[0].trim().parse::<u32>().unwrap_or(1);
                    let col = parts[1].trim().parse::<u32>().unwrap_or(1);
                    let msg_part = &rest[end + 3..];
                    let (severity, message) = if msg_part.starts_with("error") {
                        ("error", msg_part.to_string())
                    } else if msg_part.starts_with("warning") {
                        ("warning", msg_part.to_string())
                    } else {
                        ("info", msg_part.to_string())
                    };
                    diagnostics.push(DiagnosticInfo {
                        severity: severity.to_string(),
                        message,
                        line: line_num,
                        column: col,
                        end_line: line_num,
                        end_column: col + 1,
                        code: None,
                        file_path: String::new(),
                    });
                }
            }
        }
    }
    diagnostics
}

/// 解析 ruff JSON 输出
fn parse_ruff(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(output) {
        if let Some(arr) = json.as_array() {
            for item in arr {
                let location = item.get("location").unwrap_or(&serde_json::Value::Null);
                let line = location.get("row").and_then(|l| l.as_u64()).unwrap_or(1) as u32;
                let column = location.get("column").and_then(|c| c.as_u64()).unwrap_or(1) as u32;
                let end_location = item.get("end_location").unwrap_or(&serde_json::Value::Null);
                let end_line = end_location
                    .get("row")
                    .and_then(|l| l.as_u64())
                    .unwrap_or(line as u64) as u32;
                let end_column = end_location
                    .get("column")
                    .and_then(|c| c.as_u64())
                    .unwrap_or(column as u64) as u32;
                let message = item.get("message").and_then(|m| m.as_str()).unwrap_or("");
                let code = item
                    .get("code")
                    .and_then(|c| c.as_str())
                    .map(|s| s.to_string());
                let severity = match item.get("severity").and_then(|s| s.as_str()) {
                    Some("E") | Some("error") => "error",
                    _ => "warning",
                };
                diagnostics.push(DiagnosticInfo {
                    severity: severity.to_string(),
                    message: message.to_string(),
                    line,
                    column,
                    end_line,
                    end_column,
                    code,
                    file_path: String::new(),
                });
            }
        }
    }
    diagnostics
}

/// 解析 go vet 输出
fn parse_go_vet(output: &str) -> Vec<DiagnosticInfo> {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        // go vet 输出格式: file.go:line:col: message
        let parts: Vec<&str> = line.splitn(4, ':').collect();
        if parts.len() >= 4 {
            let line_num = parts[1].trim().parse::<u32>().unwrap_or(1);
            let col = parts[2].trim().parse::<u32>().unwrap_or(1);
            let message = parts[3].trim();
            let severity = if message.contains("error") {
                "error"
            } else {
                "warning"
            };
            diagnostics.push(DiagnosticInfo {
                severity: severity.to_string(),
                message: message.to_string(),
                line: line_num,
                column: col,
                end_line: line_num,
                end_column: col + 1,
                code: None,
                file_path: String::new(),
            });
        }
    }
    diagnostics
}

#[tauri::command]
async fn replace_in_files(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    pattern: String,
    replacement: String,
    use_regex: bool,
    file_pattern: Option<String>,
) -> Result<Vec<ReplacePreview>, String> {
    let project_root = if path.is_empty() {
        get_project_root(&state).await
    } else {
        path
    };

    // 先用 grep_content 逻辑找到所有匹配
    let matches = grep_content(state, project_root, pattern.clone()).await?;

    let regex_pattern = if use_regex {
        Some(regex::Regex::new(&pattern).map_err(|e| format!("无效正则: {}", e))?)
    } else {
        None
    };

    let mut previews = Vec::new();
    for m in &matches {
        let old_text = m.preview.clone();
        let new_text = if let Some(ref re) = regex_pattern {
            re.replace_all(&old_text, replacement.as_str()).to_string()
        } else {
            old_text.replace(&pattern, &replacement)
        };
        if old_text != new_text {
            previews.push(ReplacePreview {
                file_path: m.path.clone(),
                line: m.line as u32,
                old_text,
                new_text,
            });
        }
    }

    // 文件过滤
    if let Some(fp) = file_pattern {
        let glob_pattern =
            glob::Pattern::new(&fp).map_err(|e| format!("无效文件过滤模式: {}", e))?;
        previews.retain(|p| {
            let name = std::path::Path::new(&p.file_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            glob_pattern.matches(name)
        });
    }

    Ok(previews)
}

/// 项目级查找替换 - 应用
#[tauri::command]
async fn apply_replacements(
    state: tauri::State<'_, Arc<AppState>>,
    replacements: Vec<ReplacePreview>,
) -> Result<u32, String> {
    let project_root = get_project_root(&state).await;
    let mut by_file: HashMap<String, Vec<ReplacePreview>> = HashMap::new();
    for r in replacements {
        by_file.entry(r.file_path.clone()).or_default().push(r);
    }

    let mut count = 0u32;
    for (file_path, items) in by_file {
        let validated = validate_path_within_root(&file_path, &project_root, true).await?;
        let content_bytes = tokio::fs::read(&validated)
            .await
            .map_err(|e| format!("读取文件失败 {}: {}", file_path, e))?;
        let content = decode_file_content(&content_bytes);

        // R3b-11: 按行号精准替换，而非全量字符串替换
        // 此前 new_content.replace(old_text, new_text) 会替换文件中所有匹配行，
        // 即使只有一行被预览。现改为按 line 号定位，仅替换对应行。
        let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let mut changed = false;
        for item in &items {
            // line 是 1-based，转为 0-based 索引
            let idx = item.line as usize;
            if idx == 0 || idx > lines.len() {
                continue; // 行号越界，跳过
            }
            let line_idx = idx - 1;
            // 安全检查：仅当行内容匹配 old_text 时才替换
            // （防止文件在预览后被修改导致替换错误行）
            if lines[line_idx] == item.old_text {
                lines[line_idx] = item.new_text.clone();
                changed = true;
            }
        }

        if changed {
            // 重建文件内容，保留末尾换行符
            let mut new_content = lines.join("\n");
            if content.ends_with('\n') {
                new_content.push('\n');
            }
            tokio::fs::write(&validated, &new_content)
                .await
                .map_err(|e| format!("写入文件失败 {}: {}", file_path, e))?;
            count += 1;
        }
    }
    Ok(count)
}

/// 格式化文件
#[tauri::command]
async fn format_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Option<String>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let ext = validated
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();

    let validated_str = validated.to_string_lossy().to_string();
    let (formatter, args): (String, Vec<String>) = match ext.as_str() {
        "rs" => (
            "rustfmt".to_string(),
            vec![
                "--emit".to_string(),
                "stdout".to_string(),
                validated_str.clone(),
            ],
        ),
        "ts" | "tsx" | "js" | "jsx" => (
            "npx".to_string(),
            vec![
                "--yes".to_string(),
                "prettier".to_string(),
                "--parser".to_string(),
                ext_to_prettier_parser(&ext),
                validated_str.clone(),
            ],
        ),
        "py" => (
            "python".to_string(),
            vec!["-m".to_string(), "black".to_string(), "-".to_string()],
        ),
        "go" => ("gofmt".to_string(), vec![validated_str.clone()]),
        _ => return Ok(None),
    };

    let content = decode_file_content(
        &tokio::fs::read(&validated)
            .await
            .map_err(|e| format!("读取文件失败: {}", e))?,
    );

    let ext_clone = ext.clone();
    // 解析 formatter 完整路径（Windows 下 npx → npx.cmd 等），避免 Command::new 找不到程序
    // 而误报 program not found；formatter 未安装时优雅跳过本次格式化（文件已保存成功）
    let resolved_formatter = match resolve_command_path(&formatter).await {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        let mut cmd = std::process::Command::new(&resolved_formatter);
        cmd.args(&args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // 对于 Python black，通过 stdin 传入内容
        if ext_clone == "py" {
            cmd.stdin(std::process::Stdio::piped());
            cmd.stdout(std::process::Stdio::piped());
            cmd.stderr(std::process::Stdio::piped());
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                // P7.3b: formatter 程序未安装（program not found）属"格式化工具不可用"，
                // 文件已保存成功，不应按失败弹黄色警告，优雅跳过本次格式化即可
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(format!("启动 formatter 失败: {}", e)),
            };
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                // P7.3a: write_all 失败时（如 formatter 崩溃导致 broken pipe）必须显式 kill 子进程，
                // 否则 std::process::Child::drop 既不 kill 也不 wait，子进程变为僵尸/孤儿
                if let Err(e) = stdin.write_all(content.as_bytes()) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("写入 stdin 失败: {}", e));
                }
            }
            let output = child
                .wait_with_output()
                .map_err(|e| format!("等待 formatter 失败: {}", e))?;
            if output.status.success() {
                let formatted = decode_terminal_output(&output.stdout).to_string();
                if formatted != content {
                    return Ok(Some(formatted));
                }
            }
            return Ok(None);
        }

        let output = match cmd.output() {
            Ok(o) => o,
            // P7.3b: formatter 程序未安装（program not found）属"格式化工具不可用"，
            // 文件已保存成功，不应按失败弹黄色警告，优雅跳过本次格式化即可
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("运行 formatter 失败: {}", e)),
        };
        if output.status.success() {
            let formatted = decode_terminal_output(&output.stdout).to_string();
            if formatted != content {
                return Ok(Some(formatted));
            }
        }
        Ok(None)
    })
    .await
    .map_err(|e| format!("格式化任务失败: {}", e))?;

    result
}

/// 将文件扩展名映射为 prettier parser 名称
fn ext_to_prettier_parser(ext: &str) -> String {
    match ext {
        "ts" | "tsx" => "typescript".to_string(),
        "js" | "jsx" => "babel".to_string(),
        _ => "babel".to_string(),
    }
}

// =============================================================================
// Tauri Commands - 文件系统
// =============================================================================

/// 列出目录内容
#[tauri::command]
async fn list_directory(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Vec<FileEntry>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let mut entries = Vec::new();
    let ignore_dirs = [
        ".git",
        "node_modules",
        "target",
        "__pycache__",
        ".vs",
        "dist",
    ];

    let mut read_dir = tokio::fs::read_dir(&validated)
        .await
        .map_err(|e| format!("读取目录失败: {}", e))?;

    while let Some(entry) = read_dir.next_entry().await.map_err(|e| e.to_string())? {
        let name = entry.file_name().to_string_lossy().to_string();
        if ignore_dirs.contains(&name.as_str()) {
            continue;
        }

        let entry_path = entry.path().to_string_lossy().to_string();
        let metadata = entry.metadata().await.map_err(|e| e.to_string())?;
        let is_dir = metadata.is_dir();
        let size = if is_dir { None } else { Some(metadata.len()) };

        entries.push(FileEntry {
            name,
            path: entry_path,
            is_dir,
            children: None,
            size,
        });
    }

    // 目录优先，然后按名称排序
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

/// 列出文件（兼容旧前端接口）
#[tauri::command]
async fn list_files(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<Vec<FileEntry>, String> {
    // 复用 list_directory 实现
    list_directory(state, path).await
}

/// 列出项目所有文件（相对路径），用于 @file 引用补全
///
/// 递归扫描项目根目录，跳过构建产物和依赖目录，
/// 返回相对路径列表（使用 / 分隔符），最多 1000 个文件。
#[tauri::command]
async fn list_project_files(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ProjectFile>, String> {
    let root_str = get_project_root(&state).await;
    let root = std::path::PathBuf::from(&root_str);

    let files = tokio::task::spawn_blocking(move || -> Vec<ProjectFile> {
        let mut results = Vec::new();
        walk_project_files(&root, &root, &mut results, 1000);
        results
    })
    .await
    .map_err(|e| format!("列出项目文件失败: {}", e))?;

    Ok(files)
}

/// 递归收集项目文件，跳过忽略目录
fn walk_project_files(
    base: &std::path::Path,
    dir: &std::path::Path,
    results: &mut Vec<ProjectFile>,
    max: usize,
) {
    if results.len() >= max {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let ignored = [
        "target",
        "node_modules",
        ".git",
        "dist",
        "__pycache__",
        ".venv",
        "venv",
        "env",
        ".tox",
        ".cache",
        "coverage",
        ".next",
        ".nuxt",
        "out",
        "vendor",
        ".idea",
        ".vscode",
        ".sinocode",
    ];
    for entry in entries.flatten() {
        if results.len() >= max {
            return;
        }
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || ignored.contains(&name) {
            continue;
        }
        if path.is_dir() {
            walk_project_files(base, &path, results, max);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(base) {
                results.push(ProjectFile {
                    path: rel.to_string_lossy().replace('\\', "/"),
                    name: name.to_string(),
                });
            }
        }
    }
}

#[tauri::command]
async fn read_file_content(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    // M16 修复：IPC 消息大小限制，避免大文件传输导致前端 OOM 或 Tauri IPC 失败
    // Tauri IPC 默认对大消息有传输限制，超过 5MB 的文件应通过分片或外部编辑器打开
    const MAX_IPC_FILE_SIZE: u64 = 5 * 1024 * 1024; // 5 MB
    let metadata = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("读取文件元数据失败: {}", e))?;
    if metadata.len() > MAX_IPC_FILE_SIZE {
        return Err(format!(
            "文件过大（{} MB），超过 IPC 传输上限 5 MB。请使用外部编辑器打开，或通过 offset/limit 参数分片读取。",
            metadata.len() / 1024 / 1024
        ));
    }

    tokio::fs::read(&validated)
        .await
        .map(|bytes| decode_file_content(&bytes))
        .map_err(|e| format!("读取文件失败: {}", e))
}

/// 读取文件（兼容旧前端接口）
#[tauri::command]
async fn read_file(state: tauri::State<'_, Arc<AppState>>, path: String) -> Result<String, String> {
    read_file_content(state, path).await
}

/// R21: 启动 HTML 文件预览临时 http 服务器，返回服务根地址
///
/// 绑定 127.0.0.1 随机端口，服务该 HTML 文件所在目录，使 iframe 内相对引用的
/// CSS/JS/图片 可正常加载（直接渲染 file:// 或 srcDoc 时这些 JS 无法工作）。
/// 前端用返回地址拼接 `/{encodeURIComponent(文件名)}` 作为 iframe 的 src。
#[tauri::command]
async fn start_preview_server(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    // 先停止旧预览服务器，避免重复启动占用端口
    stop_preview_server_inner(&state).await;

    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let metadata = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("预览文件不存在或不可读: {}", e))?;
    if !metadata.is_file() {
        return Err(format!(
            "仅支持预览文件，给定路径不是文件: {}",
            validated.display()
        ));
    }
    let fext = validated
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if fext != "html" && fext != "htm" {
        return Err(format!("仅支持预览 .html/.htm 文件，实际为 .{}", fext));
    }

    let file_name = validated
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "无法解析预览文件名".to_string())?;
    let server_root = validated
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("绑定预览服务器端口失败: {}", e))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("获取预览端口失败: {}", e))?
        .port();

    // 仅服务该 html 所在目录；fallback 到该目录，相对资源可正确加载
    let serve_dir =
        tower_http::services::ServeDir::new(&server_root).append_index_html_on_directories(true);
    let app = axum::Router::new().fallback_service(serve_dir);
    let task = tauri::async_runtime::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("HTML 预览服务器退出异常: {}", e);
        }
    });

    let mut guard = state.preview_server.lock().await;
    if let Some(prev) = guard.take() {
        prev.task.abort();
    }
    *guard = Some(PreviewServerHandle { task });

    tracing::info!(
        "已启动 HTML 预览服务器: http://127.0.0.1:{}/{} (root={})",
        port,
        file_name,
        server_root.display()
    );
    Ok(format!("http://127.0.0.1:{}", port))
}

/// R21: 停止 HTML 文件预览临时 http 服务器（关闭预览/切换标签时调用）
#[tauri::command]
async fn stop_preview_server(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    stop_preview_server_inner(&state).await;
    Ok(())
}

async fn stop_preview_server_inner(state: &AppState) {
    if let Some(handle) = state.preview_server.lock().await.take() {
        handle.task.abort();
    }
}

/// 写入文件
#[tauri::command]
async fn write_file_content(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    content: String,
) -> Result<(), String> {
    // M16 修复：IPC 写入大小限制，避免前端误传超大内容
    const MAX_IPC_WRITE_SIZE: usize = 10 * 1024 * 1024; // 10 MB
    if content.len() > MAX_IPC_WRITE_SIZE {
        return Err(format!(
            "写入内容过大（{} MB），超过 IPC 写入上限 10 MB。请使用外部编辑器或分片写入。",
            content.len() / 1024 / 1024
        ));
    }

    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, false).await?;
    if let Some(parent) = validated.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建目录失败: {}", e))?;
    }
    tokio::fs::write(&validated, &content)
        .await
        .map_err(|e| format!("写入文件失败: {}", e))
}

/// 写入文件（兼容旧前端接口）
#[tauri::command]
async fn write_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    content: String,
) -> Result<(), String> {
    write_file_content(state, path, content).await
}

/// 创建目录（兼容旧前端接口）
///
/// 前端 FileTree 组件使用此命令创建新文件夹。
#[tauri::command]
async fn create_dir(state: tauri::State<'_, Arc<AppState>>, path: String) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, false).await?;
    tokio::fs::create_dir_all(&validated)
        .await
        .map_err(|e| format!("创建目录失败: {}", e))
}

/// 删除文件或目录
///
/// 前端 FileTree 组件使用此命令删除文件或文件夹。
#[tauri::command]
async fn delete_file(state: tauri::State<'_, Arc<AppState>>, path: String) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let meta = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("获取文件信息失败: {}", e))?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(&validated)
            .await
            .map_err(|e| format!("删除目录失败: {}", e))
    } else {
        tokio::fs::remove_file(&validated)
            .await
            .map_err(|e| format!("删除文件失败: {}", e))
    }
}

/// 重命名/移动文件或目录
///
/// R16-DEEP-037: 前端 FileTree 右键菜单使用此命令重命名文件或文件夹。
#[tauri::command]
async fn rename_file(
    state: tauri::State<'_, Arc<AppState>>,
    old_path: String,
    new_path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated_old = validate_path_within_root(&old_path, &project_root, true).await?;
    let validated_new = validate_path_within_root(&new_path, &project_root, false).await?;
    tokio::fs::rename(&validated_old, &validated_new)
        .await
        .map_err(|e| format!("重命名失败: {}", e))
}

/// 复制文件或目录（递归复制目录）
///
/// R16-DEEP-037: 前端 FileTree 右键菜单使用此命令复制文件或文件夹。
#[tauri::command]
async fn copy_entry(
    state: tauri::State<'_, Arc<AppState>>,
    src_path: String,
    dest_path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated_src = validate_path_within_root(&src_path, &project_root, true).await?;
    let validated_dest = validate_path_within_root(&dest_path, &project_root, false).await?;

    let meta = tokio::fs::metadata(&validated_src)
        .await
        .map_err(|e| format!("获取源文件信息失败: {}", e))?;

    if meta.is_dir() {
        // 递归复制目录
        tokio::task::spawn_blocking(move || {
            copy_dir_recursive(
                std::path::Path::new(&validated_src),
                std::path::Path::new(&validated_dest),
            )
        })
        .await
        .map_err(|e| format!("复制任务失败: {}", e))?
        .map_err(|e| format!("复制目录失败: {}", e))
    } else {
        tokio::fs::copy(&validated_src, &validated_dest)
            .await
            .map_err(|e| format!("复制文件失败: {}", e))?;
        Ok(())
    }
}

/// 递归复制目录的辅助函数
fn copy_dir_recursive(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dest_path = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src_path, &dest_path)?;
        } else {
            std::fs::copy(&src_path, &dest_path)?;
        }
    }
    Ok(())
}

/// 在系统文件资源管理器中打开目录或选中文件
///
/// R16-DEEP-037: 前端 FileTree 右键菜单使用此命令在 Windows 资源管理器中打开。
#[tauri::command]
async fn open_in_explorer(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(&validated).creation_flags(CREATE_NO_WINDOW);
        cmd.spawn()
            .map_err(|e| format!("打开资源管理器失败: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&validated)
            .spawn()
            .map_err(|e| format!("打开 Finder 失败: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&validated)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败: {}", e))?;
        Ok(())
    }
}

/// 使用系统默认关联应用打开文件（Word/Excel/PPT/PDF/图片/压缩包等二进制文档）
///
/// 与 open_in_explorer（在资源管理器中定位文件）不同，本命令把文件交给
/// 系统默认应用打开；若系统无关联应用则返回错误，前端据此提示用户，
/// 避免将二进制内容读入编辑器显示为乱码。
#[tauri::command]
async fn open_path_external(path: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = std::process::Command::new("cmd");
        // start "" "path"：交给系统默认关联应用打开；引号包裹路径避免空格/特殊字符问题
        cmd.args(["/c", "start", "", &path])
            .creation_flags(CREATE_NO_WINDOW);
        cmd.spawn()
            .map_err(|e| format!("调用系统默认应用打开失败（可能没有关联的应用程序）: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("打开失败（可能没有关联的应用程序）: {}", e))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("打开失败（可能没有关联的应用程序）: {}", e))?;
        Ok(())
    }
}

/// 按扩展名推断图片 MIME 类型（用于图片预览 data URL）
fn image_mime_for_path(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

/// 读取图片文件为 data URL（资源管理器中双击图片在 GUI 内正确预览，而非二进制乱码）
#[tauri::command]
async fn read_image_data(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    // 图片预览上限：base64 后约膨胀 1.33 倍，避免 IPC 传输过大
    const MAX_IMAGE_SIZE: u64 = 10 * 1024 * 1024; // 10 MB
    let metadata = tokio::fs::metadata(&validated)
        .await
        .map_err(|e| format!("读取图片元数据失败: {}", e))?;
    if metadata.len() > MAX_IMAGE_SIZE {
        return Err(format!(
            "图片过大（{} MB），超过预览上限 10 MB，请使用系统默认应用打开。",
            metadata.len() / 1024 / 1024
        ));
    }

    let bytes = tokio::fs::read(&validated)
        .await
        .map_err(|e| format!("读取图片失败: {}", e))?;
    let mime = image_mime_for_path(&validated).unwrap_or("image/png");
    Ok(format!(
        "data:{};base64,{}",
        mime,
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes)
    ))
}

/// 搜索文件名
///
/// 递归遍历目录树，返回文件名包含指定模式的文件路径列表。
/// 跳过隐藏目录和常见忽略目录（node_modules、target 等）。
#[tauri::command]
async fn search_files(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    pattern: String,
) -> Result<Vec<String>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let root = validated;
    let pattern_lower = pattern.to_lowercase();

    // 使用 spawn_blocking 将同步 I/O 移到专用线程池，避免阻塞 tokio 运行时
    let results = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        fn walk_dir(dir: &std::path::Path, pattern: &str, results: &mut Vec<String>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.starts_with('.')
                            || name == "node_modules"
                            || name == "target"
                            || name == "__pycache__"
                            || name == "dist"
                            || name == ".git"
                        {
                            continue;
                        }
                        walk_dir(&path, pattern, results);
                    } else if path.is_file() {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.to_lowercase().contains(pattern) {
                            results.push(path.to_string_lossy().to_string());
                        }
                    }
                }
            }
        }
        walk_dir(&root, &pattern_lower, &mut results);
        results.truncate(200);
        results
    })
    .await
    .map_err(|e| format!("搜索任务失败: {}", e))?;

    Ok(results)
}

/// 搜索文件内容
///
/// 递归遍历目录树，在文件内容中搜索包含指定模式的行。
/// 返回匹配的文件路径、行号和预览。
#[tauri::command]
async fn grep_content(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
    pattern: String,
) -> Result<Vec<GrepResult>, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;
    let root = validated;

    // 使用 spawn_blocking 将同步 I/O 移到专用线程池，避免阻塞 tokio 运行时
    let results = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        fn walk_dir(dir: &std::path::Path, pattern: &str, results: &mut Vec<GrepResult>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.starts_with('.')
                            || name == "node_modules"
                            || name == "target"
                            || name == "__pycache__"
                            || name == "dist"
                            || name == ".git"
                        {
                            continue;
                        }
                        walk_dir(&path, pattern, results);
                    } else if path.is_file() {
                        if let Ok(content) = std::fs::read(&path).map(|b| decode_file_content(&b)) {
                            for (line_num, line) in content.lines().enumerate() {
                                if line.contains(pattern) {
                                    let preview: String = line.trim().chars().take(200).collect();
                                    results.push(GrepResult {
                                        path: path.to_string_lossy().to_string(),
                                        line: line_num + 1,
                                        preview,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        walk_dir(&root, &pattern, &mut results);
        results.truncate(100);
        results
    })
    .await
    .map_err(|e| format!("搜索任务失败: {}", e))?;

    Ok(results)
}

// =============================================================================
// Tauri Commands - 配置
// =============================================================================

/// 获取应用版本号
///
/// 返回 Cargo.toml 中定义的版本号（与 tauri.conf.json 保持一致）。
/// 前端通过此命令动态获取版本号，避免硬编码。
#[tauri::command]
fn get_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// 获取配置
#[tauri::command]
async fn get_config(state: tauri::State<'_, Arc<AppState>>) -> Result<AppConfig, String> {
    let config = state.config.read().await;
    let tool_permissions: HashMap<String, String> = config
        .agent
        .tool_permissions
        .iter()
        .map(|(k, v)| (k.clone(), format!("{:?}", v).to_lowercase()))
        .collect();
    // 直接返回原始密钥值（前端用 type="password" 默认隐藏，点击"显示"后可见）。
    // 之前用 mask_secret(v) 全 mask 成 "***" 导致密钥管理无法工作——
    // 用户看不到自己配过什么密钥、也无法编辑已有密钥。
    // 前端本身就能通过 save_config 提交明文密钥，read 回明文不是新安全漏洞。
    let api_keys: HashMap<String, String> = config
        .api_keys
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Ok(AppConfig {
        model: config.general.default_model.clone(),
        default_model: config.general.default_model.clone(),
        default_provider: config.general.default_provider.clone(),
        api_keys,
        theme: config.general.theme.clone(),
        language: config.general.language.clone(),
        tool_permissions,
        allowed_commands: config.general.allowed_commands.clone(),
        trusted_tools: config.agent.trusted_tools.iter().cloned().collect(),
        network_enabled: config.sandbox.network_enabled,
        strict_mode: config.sandbox.strict_mode,
        plan_mode: config.agent.plan_mode,
        auto_approve_low_risk: config.agent.auto_approve_low_risk,
        permission_mode: config.agent.permission_mode.clone(),
        show_international_models: config.agent.show_international_models,
        max_iterations: config.agent.max_iterations,
        auto_review: config.agent.auto_review,
        output_style: format!("{:?}", config.agent.output_style),
        agent_effort_level: format!("{:?}", config.agent.agent_effort_level).to_lowercase(),
        custom_instructions: String::new(),
        server_host: config.server.host.clone(),
        is_second_instance: state.is_second_instance,
        server_port: config.server.port,
        project_root: config.general.project_root.clone().unwrap_or_default(),
        recent_projects: config.general.recent_projects.clone(),
        context_window: config.general.context_window,
        inference_timeout_secs: config.agent.inference_timeout_secs,
        agent_timeout_secs: config.agent.agent_timeout_secs,
        compaction_threshold: config.agent.compaction_threshold,
        stream_idle_timeout_secs: config.agent.stream_idle_timeout_secs,
        thinking_only_timeout_secs: config.agent.thinking_only_timeout_secs,
        no_content_wall_clock_timeout_secs: config.agent.no_content_wall_clock_timeout_secs,
        base_url: config
            .general
            .providers
            .iter()
            .find(|p| p.name == config.general.default_provider)
            .and_then(|p| p.base_url.clone())
            .unwrap_or_default(),
        extended_thinking_enabled: config.agent.extended_thinking.enabled,
        thinking_effort_level: format!("{:?}", config.agent.extended_thinking.effort_level)
            .to_lowercase(),
        auto_lint_after_edit: config.agent.auto_lint_after_edit,
        auto_test_after_edit: config.agent.auto_test_after_edit,
        auto_commit_after_task: config.agent.auto_commit_after_task,
        auto_fix_after_edit: config.agent.auto_fix_after_edit,
        simple_model: config.general.simple_model.clone(),
        complex_model: config.general.complex_model.clone(),
        reasoning_preview_len: config.general.reasoning_preview_len,
        collapse_completed_process: config.general.collapse_completed_process,
    })
}

/// 获取所有已注册（已配置且成功创建）提供商支持的模型列表
///
/// 遍历路由器中所有已注册的提供商，收集它们的 available_models。
/// 只有在 rebuild_router 中成功创建的提供商才会出现在路由器中，
/// 因此返回的模型列表均为已验证可用的模型。
#[tauri::command]
async fn list_available_models(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    let router = state.router.read().await;
    let mut all_models: Vec<String> = Vec::new();
    for provider_name in router.list_providers() {
        if let Some(models) = router.list_models(provider_name) {
            for model in models {
                // 过滤掉内部使用的自动选择模型标识符，不在前端显示
                if model == AUTO_MODEL_SELECT {
                    continue;
                }
                if !all_models.contains(model) {
                    all_models.push(model.clone());
                }
            }
        }
    }
    Ok(all_models)
}

/// P1-1：动态模型目录条目（刷新端点返回给前端的结构）
#[derive(Debug, Clone, serde::Serialize)]
struct ModelCatalogEntry {
    /// 提供商名称
    name: String,
    /// 提供商类型标识（openai/anthropic/...）
    provider_type: String,
    /// 刷新后的模型列表（动态 ∪ 静态，已过滤内部自动选择标记）
    available_models: Vec<String>,
}

/// P1-1：刷新动态模型目录
///
/// 调用各 provider 的 `/models` 端点（OpenAI 兼容协议）拉取最新模型列表，
/// 结果写入 router 的 TTL 缓存（克隆体与主 router 共享 Arc 缓存）。
/// - `provider` 为 None 时刷新全部已注册提供商；
/// - `force` 为 true 时绕过 TTL 强制拉取；
/// - 单个 provider 不支持动态目录或网络失败时静默回退其静态配置列表。
#[tauri::command]
async fn refresh_model_catalog(
    state: tauri::State<'_, Arc<AppState>>,
    provider: Option<String>,
    force: Option<bool>,
) -> Result<Vec<ModelCatalogEntry>, String> {
    // 在 router 快照上执行可能跨网络的刷新，避免持有读锁跨 .await；
    // 快照与主 router 共享目录缓存（Arc<Mutex>），刷新结果对后续命令立即可见。
    let snapshot = state.router.read().await.clone();
    if let Some(ref name) = provider {
        if snapshot.get_provider(name).is_none() {
            return Err(format!("提供商 '{}' 未注册", name));
        }
    }

    let catalog = snapshot
        .refresh_catalog(provider.as_deref(), force.unwrap_or(false))
        .await;

    let mut entries: Vec<ModelCatalogEntry> = catalog
        .into_iter()
        .filter_map(|(name, models)| {
            let provider = snapshot.get_provider(&name)?;
            let available_models = models
                .into_iter()
                .filter(|m| m != AUTO_MODEL_SELECT)
                .collect();
            Some(ModelCatalogEntry {
                name,
                provider_type: provider.provider_type().as_str().to_string(),
                available_models,
            })
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// 判断指定模型是否支持图像输入（前端在发送图片前调用，用于给用户提示）
#[tauri::command]
async fn model_supports_images(
    state: tauri::State<'_, Arc<AppState>>,
    model: String,
) -> Result<bool, String> {
    let router = state.router.read().await;
    // 找不到提供该模型的提供商时，乐观返回 true，避免误阻塞用户发送图片
    Ok(router.supports_images(&model).unwrap_or(true))
}

/// 已配置的提供商信息（用于 Settings 页面显示已验证提供商列表）
#[derive(Debug, Clone, serde::Serialize)]
struct ConfiguredProviderInfo {
    /// 提供商名称
    name: String,
    /// 提供商类型
    provider_type: String,
    /// 默认模型
    model: String,
    /// 该提供商支持的模型列表
    available_models: Vec<String>,
    /// 是否已成功注册到路由器（即验证可用）
    is_active: bool,
    /// API 端点 URL
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
}

/// 列出所有已配置的提供商及其模型
///
/// 返回配置文件中的所有提供商条目，以及每个提供商是否已成功注册到路由器。
/// 已成功注册（is_active=true）的提供商表示在 rebuild_router 中成功创建了 provider 实例。
#[tauri::command]
async fn list_configured_providers(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ConfiguredProviderInfo>, String> {
    let config = state.config.read().await;
    let router = state.router.read().await;
    let active_providers: Vec<&str> = router.list_providers();

    // 过滤掉内部使用的自动选择模型标识符
    let filter_auto_model = |models: &[String]| -> Vec<String> {
        models
            .iter()
            .filter(|m| *m != AUTO_MODEL_SELECT)
            .cloned()
            .collect()
    };

    // 清洗默认模型：内部标记或空值回退到可用模型列表第一个，
    // 避免把 __sinocode_auto__ 内部标记作为真实模型显示在设置界面。
    let sanitize_model = |model: &str, available: &[String]| -> String {
        if model == AUTO_MODEL_SELECT || model.is_empty() {
            available.first().cloned().unwrap_or_default()
        } else {
            model.to_string()
        }
    };

    let mut result: Vec<ConfiguredProviderInfo> = Vec::new();

    // 从配置的 providers 列表中收集
    for entry in &config.general.providers {
        let is_active = active_providers.iter().any(|p| *p == entry.name);
        let available_models = router
            .list_models(&entry.name)
            .map(filter_auto_model)
            .unwrap_or_default();
        result.push(ConfiguredProviderInfo {
            name: entry.name.clone(),
            provider_type: entry.provider_type.clone(),
            model: sanitize_model(&entry.model, &available_models),
            available_models,
            is_active,
            base_url: entry.base_url.clone(),
        });
    }

    // 兜底：如果 default_provider 不在 providers 列表中，也添加
    let default_provider = config.general.default_provider.clone();
    if !default_provider.is_empty() && !result.iter().any(|p| p.name == default_provider) {
        let is_active = active_providers.iter().any(|p| *p == default_provider);
        let available_models = router
            .list_models(&default_provider)
            .map(filter_auto_model)
            .unwrap_or_default();
        result.push(ConfiguredProviderInfo {
            name: default_provider.clone(),
            provider_type: AppState::provider_type_for_name(&default_provider),
            model: sanitize_model(&config.general.default_model, &available_models),
            available_models,
            is_active,
            base_url: None,
        });
    }

    drop(config);
    drop(router);
    Ok(result)
}

/// 调整提供商顺序（排在前面的优先使用）
///
/// 将配置文件中的 providers 列表重新排序，并设置 default_provider 为第一个。
#[tauri::command]
async fn reorder_providers(
    state: tauri::State<'_, Arc<AppState>>,
    ordered_names: Vec<String>,
) -> Result<(), String> {
    let mut config = state.config.write().await;

    // 按 ordered_names 的顺序重排 providers 列表
    let mut new_providers: Vec<ProviderEntry> = Vec::new();
    for name in &ordered_names {
        if let Some(pos) = config
            .general
            .providers
            .iter()
            .position(|p| &p.name == name)
        {
            new_providers.push(config.general.providers[pos].clone());
        }
    }
    // 追加未在 ordered_names 中的条目
    for entry in &config.general.providers {
        if !ordered_names.contains(&entry.name) {
            new_providers.push(entry.clone());
        }
    }
    config.general.providers = new_providers;

    // 第一个提供商设为 default_provider
    if let Some(first) = ordered_names.first() {
        config.general.default_provider = first.clone();
    }

    // 设置 fallback_models 为后续提供商的模型
    let fallback: Vec<String> = ordered_names
        .iter()
        .skip(1)
        .filter_map(|name| {
            config
                .general
                .providers
                .iter()
                .find(|p| &p.name == name)
                .map(|p| p.model.clone())
        })
        .collect();
    config.general.fallback_models = fallback;

    // 保存配置
    config.save().map_err(|e| format!("保存配置失败: {}", e))?;
    drop(config);

    // 重建路由器使新顺序生效
    state.rebuild_router().await;
    Ok(())
}

/// 添加自定义 OpenAI 格式提供商
///
/// 用户可添加多个自定义 OpenAI 兼容的提供商，每个提供商有自己的名称、baseUrl 和模型列表。
/// 模型列表由用户自行输入，不预置任何模型。
#[tauri::command]
async fn add_custom_provider(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    base_url: String,
    models: Vec<String>,
    api_key: Option<String>,
) -> Result<(), String> {
    // 验证名称非空且不含特殊字符
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("提供商名称不能为空".to_string());
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err("提供商名称包含非法字符".to_string());
    }

    let mut config = state.config.write().await;

    // 检查是否已存在同名提供商
    if config.general.providers.iter().any(|p| p.name == name) {
        return Err(format!("提供商 '{}' 已存在", name));
    }

    // 确定默认模型（第一个模型或空字符串）
    let default_model = models.first().cloned().unwrap_or_default();

    // 添加到 providers 列表
    config.general.providers.push(ProviderEntry {
        name: name.clone(),
        provider_type: "openai".to_string(),
        model: default_model,
        available_models: models,
        api_key_env: None,
        base_url: Some(base_url),
        secret_key_env: None,
        send_stream_options: false,
    });

    // 保存 API Key（如果提供）
    if let Some(key) = api_key {
        if !key.is_empty() {
            config.api_keys.insert(name.clone(), key);
        }
    }

    // 保存配置
    config.save().map_err(|e| format!("保存配置失败: {}", e))?;
    drop(config);

    // 重建路由器使新提供商生效
    state.rebuild_router().await;
    Ok(())
}

/// 保存提供商配置（新增或更新），支持一次保存多个模型。
///
/// `model` 为默认模型，`available_models` 为该提供商的全部可用模型列表。
/// 这解决了"一个提供商只能配置一种模型"的问题：添加提供商时可以勾选多个模型，
/// 并指定其中一个为默认模型。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 参数与前端 invoke 载荷字段一一对应，合并结构体会破坏 IPC 契约
async fn save_provider(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    original_name: Option<String>,
    provider_type: String,
    base_url: String,
    model: String,
    available_models: Vec<String>,
    api_key: Option<String>,
    api_key_env: Option<String>,
) -> Result<(), String> {
    let mut config = state.config.write().await;

    // v1.0.442：编排逻辑已抽到 `sinocode_core::provider_config`，与 CLI 的
    // `sinocode provider add/remove/reorder` 共用**同一份**实现。
    //
    // 【为什么抽】GUI 这 160 行编码了 6 处历史修复（模型列表清洗、AUTO_MODEL_SELECT
    // 过滤、api_keys 键小写化、重命名时迁移 key、设 env 时清明文、三段式定位）。
    // CLI 侧要独立完成同样的配置，若各写一份必然漂移 —— 典型症状就是
    // 「GUI 能用、CLI 说没配密钥」。共用一份后修一次两边都生效。
    //
    // 行为等价性由 core 的 24 个单元测试钉死（含重命名迁移、大小写兜底、
    // 空模型拒绝、env 清明文等分支）。名称校验也已包含在 core 内
    // （validate_provider_name），故此处不再重复。
    // 先解引用 guard 再按字段拆分借用。
    //
    // 【为什么不能直接内联】`config` 是 RwLockWriteGuard，经 Deref 访问字段时
    // 编译器无法判定 `config.general.providers` 与 `config.api_keys` 不重叠，
    // 直接传 `&mut config.a, &mut config.b` 会报 E0499。写成 `&mut *config`
    // 先拿到内层 `&mut SinoCodeConfig`，之后的字段拆分就合法了。
    let cfg = &mut *config;
    let providers = &mut cfg.general.providers;
    let api_keys = &mut cfg.api_keys;
    let default_provider = &mut cfg.general.default_provider;
    let default_model = &mut cfg.general.default_model;

    sinocode_core::provider_config::upsert_provider(
        providers,
        api_keys,
        default_provider,
        default_model,
        sinocode_core::provider_config::ProviderUpsertRequest {
            name,
            original_name,
            provider_type,
            model,
            available_models,
            base_url,
            api_key,
            // GUI 侧前端不传该字段时表示「用户没改这一项」，故 None 保持原值；
            // 传 Some("") 表示显式清空 —— 与原行为一致。
            api_key_env,
            // GUI 保存提供商时恒设为默认（与原实现一致）
            set_as_default: true,
        },
    )?;
    config.save().map_err(|e| format!("保存配置失败: {}", e))?;
    drop(config);

    state.rebuild_router().await;
    Ok(())
}

/// 删除自定义提供商
#[tauri::command]
async fn remove_custom_provider(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    let mut config = state.config.write().await;

    // 从 providers 列表中移除
    let before = config.general.providers.len();
    config.general.providers.retain(|p| p.name != name);
    if config.general.providers.len() == before {
        return Err(format!("提供商 '{}' 不存在", name));
    }

    // 从 api_keys 中移除（v1.0.375: api_keys 键统一用小写，兼容历史数据先查小写再查原始）
    config.api_keys.remove(&name.to_lowercase());
    config.api_keys.remove(&name);

    // 如果删除的是 default_provider，则重置为第一个
    if config.general.default_provider == name {
        config.general.default_provider = config
            .general
            .providers
            .first()
            .map(|p| p.name.clone())
            .unwrap_or_default();
    }

    // 保存配置
    config.save().map_err(|e| format!("保存配置失败: {}", e))?;
    drop(config);

    // 重建路由器
    state.rebuild_router().await;
    Ok(())
}

/// 读取指定环境变量的值（v1.0.318 新增，供前端 UI 检测 env var 是否配置）
/// v1.0.325：进程环境未命中时回退读取 Windows 注册表（用户级/系统级），
/// 用户刚在系统设置中新增的环境变量无需重启应用即可被检测到。
#[tauri::command]
async fn get_env_var(key: String) -> Option<String> {
    sinocode_core::config::SinoCodeConfig::env_var_current(key.trim())
}

/// 测试 LLM 提供商连接
///
/// 使用提供的配置创建临时 provider，发送一个最小化测试请求。
/// 成功返回 Ok(模型回复文本)，失败返回 Err(错误信息)。
///
/// v1.0.375：加 State 参数做兜底——当前端没传 api_key 也没传 api_key_env 时，
/// 从当前运行时 config.general.providers 里按 provider_type 匹配读取已保存的
/// api_key_env / api_keys，避免因前端漏传字段导致连接测试无认证 → 401。
/// env_var_current 自带注册表兜底，刚保存的系统环境变量不重启也能读到。
#[tauri::command]
async fn test_connection(
    state: tauri::State<'_, Arc<AppState>>,
    provider_type: String,
    api_key: String,
    base_url: String,
    model: String,
    secret_key: Option<String>,
    api_key_env: Option<String>,
) -> Result<String, String> {
    // v1.0.324 / v1.0.375：支持「环境变量」方式 + 运行时 config 兜底。
    // 解析优先级：
    //   1. 前端显式传了明文 api_key
    //   2. 前端显式传了 api_key_env → env_var_current (进程+注册表)
    //   3. 前端漏传（向导 saveModelConfig 等路径）→ 从 config.providers 按 provider_type 匹配
    //      读取已保存的 api_key_env 或 api_keys[provider.name.to_lowercase()]
    //   4. 标准格式 {PROVIDER}_API_KEY → env_var_current
    //   5. 无 key
    let resolved_api_key: Option<String> = if !api_key.trim().is_empty() {
        Some(api_key.trim().to_string())
    } else if let Some(env_name) = api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // 与 get_env_var 相同的安全校验：只允许字母/数字/下划线
        if !env_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Err(format!(
                "环境变量名非法（仅允许字母、数字、下划线）: {}",
                env_name
            ));
        }
        // env_var_current 含注册表兜底：刚配置的系统环境变量不重启也能读到
        match sinocode_core::config::SinoCodeConfig::env_var_current(env_name) {
            Some(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
            _ => {
                return Err(format!(
                    "未检测到环境变量 {}（已检查进程环境与系统注册表）。请确认已在系统环境变量中配置并保存；若仍失败，重启一次 SinoCode 即可",
                    env_name
                ));
            }
        }
    } else {
        // v1.0.375 兜底：从运行时 config 读取已保存的凭据
        let config = state.config.read().await;
        let type_lower = provider_type.to_lowercase();

        // 3) 从 config.providers 匹配 api_key_env（用户可能用了环境变量配置）
        if let Some(entry) = config.general.providers.iter().find(|p| {
            p.provider_type.eq_ignore_ascii_case(&type_lower)
                || p.name.eq_ignore_ascii_case(&type_lower)
        }) {
            if let Some(env_name) = entry
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(key) = sinocode_core::config::SinoCodeConfig::env_var_current(env_name) {
                    tracing::debug!(
                        "test_connection：从 config.providers[{}.api_key_env] 兜底读到 key",
                        entry.name
                    );
                    Some(key.trim().to_string())
                } else {
                    // env 没读到 → 尝试明文 api_keys（后端统一用小写存）
                    config
                        .api_keys
                        .get(&entry.name.to_lowercase())
                        .cloned()
                        .or_else(|| config.api_keys.get(&entry.name).cloned())
                }
            } else {
                // 没指定 api_key_env → 读明文 api_keys
                config
                    .api_keys
                    .get(&entry.name.to_lowercase())
                    .cloned()
                    .or_else(|| config.api_keys.get(&entry.name).cloned())
            }
        } else {
            // 4) 通用格式 {PROVIDER}_API_KEY
            let env_key = format!("{}_API_KEY", type_lower.to_uppercase());
            sinocode_core::config::SinoCodeConfig::env_var_current(&env_key)
        }
    };

    // 构建 ProviderConfig
    let provider_type_str = AppState::provider_type_for_name(&provider_type);
    let mut config = AppState::build_provider_config(
        &provider_type_str,
        &model,
        resolved_api_key,
        secret_key,
        &[],
    )
    .ok_or_else(|| format!("不支持的提供商类型: {}", provider_type))?;

    // 覆盖 base_url（如果用户提供了自定义值）
    if !base_url.is_empty() {
        config.base_url = base_url;
    }

    // 确保有模型名称
    if config.default_model.is_empty() {
        return Err("未指定模型名称".to_string());
    }

    // 创建临时 provider
    let provider = create_provider(config).map_err(|e| format!("创建提供商失败: {}", e))?;

    // 构建最小化测试请求
    let request = ChatRequest {
        model: provider.default_model().to_string(),
        messages: vec![ModelChatMessage::user(
            "Say 'OK' if you can hear me. Respond with only the word OK.",
        )],
        tools: None,
        tool_choice: None,
        max_tokens: Some(16),
        temperature: Some(0.0),
        stream: Some(false),
        stop: None,
        extended_thinking: None,
        cancel_token: None,
    };

    // 使用 tokio::time::timeout 限制测试请求时间（15 秒）
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(15), provider.chat(request)).await;

    match result {
        Ok(Ok(response)) => {
            let reply = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default()
                .trim()
                .to_string();
            if reply.is_empty() {
                Ok("连接成功（空响应）".to_string())
            } else {
                Ok(format!("连接成功: {}", reply))
            }
        }
        Ok(Err(e)) => Err(format!("连接测试失败: {}", e)),
        Err(_) => Err("连接测试超时（15秒），请检查网络或 API 端点".to_string()),
    }
}

/// 获取提供商的可用模型列表
///
/// 通过 HTTP GET 请求提供商的 /models 端点获取实时模型列表。
/// 对于不支持 /models 端点的提供商，返回内置的默认模型列表。
///
/// v1.0.375：加 State 参数做兜底——编辑模式前端可能没传 api_key/api_key_env 字段，
/// 从运行时 config.providers 按 provider_type 匹配读取已保存的 api_key_env 或 api_keys。
/// env_var_current 自带注册表兜底，刚配置的系统环境变量不重启也能读到。
#[tauri::command]
async fn fetch_provider_models(
    state: tauri::State<'_, Arc<AppState>>,
    provider_type: String,
    api_key: String,
    base_url: String,
    api_key_env: Option<String>,
) -> Result<Vec<String>, String> {
    let provider_type_lower = provider_type.to_lowercase();

    // v1.0.324 / v1.0.375：key 解析与 test_connection 同构——明文 > 显式 env 名 > config 兜底
    let resolved_api_key: Option<String> = if !api_key.trim().is_empty() {
        Some(api_key.trim().to_string())
    } else if let Some(env_name) = api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if env_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            sinocode_core::config::SinoCodeConfig::env_var_current(env_name)
        } else {
            None
        }
    } else {
        // v1.0.375 兜底：从运行时 config 读取已保存的凭据
        let config = state.config.read().await;
        if let Some(entry) = config.general.providers.iter().find(|p| {
            p.provider_type.eq_ignore_ascii_case(&provider_type_lower)
                || p.name.eq_ignore_ascii_case(&provider_type_lower)
        }) {
            if let Some(env_name) = entry
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                sinocode_core::config::SinoCodeConfig::env_var_current(env_name)
                    .or_else(|| config.api_keys.get(&entry.name.to_lowercase()).cloned())
                    .or_else(|| config.api_keys.get(&entry.name).cloned())
            } else {
                config
                    .api_keys
                    .get(&entry.name.to_lowercase())
                    .cloned()
                    .or_else(|| config.api_keys.get(&entry.name).cloned())
            }
        } else {
            // 通用格式 {PROVIDER}_API_KEY
            let env_key = format!("{}_API_KEY", provider_type_lower.to_uppercase());
            sinocode_core::config::SinoCodeConfig::env_var_current(&env_key)
        }
    };

    // 获取内置默认模型列表
    let builtin_models = || -> Vec<String> {
        let config = AppState::build_provider_config(
            &AppState::provider_type_for_name(&provider_type_lower),
            "",
            resolved_api_key.clone(),
            None,
            &[],
        );
        config.map(|c| c.available_models).unwrap_or_default()
    };

    // 确定请求 URL
    let url = if base_url.is_empty() {
        // 从 build_provider_config 获取默认 base_url
        let config = AppState::build_provider_config(
            &AppState::provider_type_for_name(&provider_type_lower),
            "",
            resolved_api_key.clone(),
            None,
            &[],
        );
        match config {
            Some(c) if !c.base_url.is_empty() => c.base_url,
            _ => return Ok(builtin_models()),
        }
    } else {
        base_url
    };

    // 构建请求 URL：{base_url}/models
    let models_url = if url.ends_with('/') {
        format!("{}models", url)
    } else {
        format!("{}/models", url)
    };

    // 构建 HTTP 请求
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?;

    let mut req = client.get(&models_url);
    if let Some(ref key) = resolved_api_key {
        req = req.header("Authorization", format!("Bearer {}", key));
    }

    // 发送请求（10 秒超时）
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), req.send()).await;

    match result {
        Ok(Ok(response)) => {
            if !response.status().is_success() {
                // 请求失败，返回内置模型列表
                return Ok(builtin_models());
            }
            let body: serde_json::Value = response
                .json()
                .await
                .map_err(|e| format!("解析模型列表失败: {}", e))?;

            // OpenAI 兼容格式：{ "data": [{ "id": "model-name" }, ...] }
            let models: Vec<String> = body["data"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            if models.is_empty() {
                Ok(builtin_models())
            } else {
                Ok(models)
            }
        }
        Ok(Err(e)) => {
            // 网络错误，返回内置模型列表作为兜底
            tracing::warn!("获取模型列表失败 ({}): {}", provider_type, e);
            Ok(builtin_models())
        }
        Err(_) => {
            // 超时，返回内置模型列表
            tracing::warn!("获取模型列表超时 ({})", provider_type);
            Ok(builtin_models())
        }
    }
}

/// 列出所有已注册的 Hooks
#[tauri::command]
async fn list_hooks(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<sinocode_plugins::Hook>, String> {
    let runtime = state.plugin_runtime.read().await;
    let manager = runtime.hook_manager().read().await;
    Ok(manager.list_hooks().to_vec())
}

/// 保存 Hooks 到 ~/.sinocode/hooks/hooks.json 并更新内存
#[tauri::command]
async fn save_hooks(
    state: tauri::State<'_, Arc<AppState>>,
    hooks: Vec<sinocode_plugins::Hook>,
) -> Result<(), String> {
    // 1. 写入 hooks.json（HookEntry 格式，兼容 compat 层加载）
    let home_dir = dirs::home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    let hooks_dir = home_dir.join(".sinocode").join("hooks");
    tokio::fs::create_dir_all(&hooks_dir)
        .await
        .map_err(|e| format!("创建 hooks 目录失败: {}", e))?;
    let entries: Vec<serde_json::Value> = hooks
        .iter()
        .map(|h| {
            // R11-F2: 完整序列化 Hook 全部字段（之前仅保留 4 个字段，丢失 name/hook_type/prompt/agent_config/enabled/timeout/async_run）
            serde_json::to_value(h).unwrap_or_else(|e| {
                tracing::error!("序列化 Hook 失败，使用部分字段: {} (hook: {})", e, h.name);
                serde_json::json!({
                    "name": h.name,
                    "event": format!("{:?}", h.event),
                    "hook_type": format!("{:?}", h.hook_type),
                    "command": h.command,
                    "matcher": h.matcher,
                    "status_message": h.status_message,
                })
            })
        })
        .collect();
    let json = serde_json::json!({ "hooks": entries });
    let json_str =
        serde_json::to_string_pretty(&json).map_err(|e| format!("序列化 hooks 失败: {}", e))?;
    let hooks_path = hooks_dir.join("hooks.json");
    tokio::fs::write(&hooks_path, json_str)
        .await
        .map_err(|e| format!("写入 hooks.json 失败: {}", e))?;
    tracing::info!("已保存 {} 个 Hooks 到 {:?}", hooks.len(), hooks_path);

    // 2. 更新内存中的 hook_manager（清空后重新注册）
    let runtime = state.plugin_runtime.read().await;
    let mut manager = runtime.hook_manager().write().await;
    manager.clear();
    for hook in hooks {
        manager.register(hook);
    }

    Ok(())
}

/// Git 操作结果
#[derive(Debug, serde::Serialize)]
struct GitStatusEntry {
    status: String,
    file: String,
}

/// Windows 创建进程标志：不创建控制台窗口。
/// 仅用 CREATE_NO_WINDOW，勿叠加 DETACHED_PROCESS（会与管道 stdio 组合令
/// cmd/git 等进程挂起，导致命令超时）。
#[cfg(windows)]
const NO_CONSOLE_FLAGS: u32 = 0x08000000;

/// 创建 Git 子进程，Windows 下附加 NO_CONSOLE_FLAGS 标志，避免弹窗
fn git_command() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    #[cfg(windows)]
    {
        cmd.creation_flags(NO_CONSOLE_FLAGS);
    }
    // P7.3d: 设置 kill_on_drop，避免前端取消/超时/窗口关闭时 git 子进程泄漏
    cmd.kill_on_drop(true);
    cmd
}

/// 校验 Git 用户参数不以 `-` 开头，防止选项注入（如 `--exec`、`-c`）
fn validate_git_arg(arg: &str, kind: &str) -> Result<(), String> {
    if arg.starts_with('-') {
        return Err(format!("{} 不能以 '-' 开头: {}", kind, arg));
    }
    if arg.is_empty() {
        return Err(format!("{} 不能为空", kind));
    }
    Ok(())
}

/// 获取 Git 状态（git status --porcelain=v1）
#[tauri::command]
async fn git_status(state: tauri::State<'_, Arc<AppState>>) -> Result<Vec<GitStatusEntry>, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["status", "--porcelain=v1"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git status 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git status 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let text = decode_terminal_output(&output.stdout);
    let entries = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let status = l.chars().take(2).collect::<String>();
            let file = l.get(3..).unwrap_or("").trim().to_string();
            GitStatusEntry { status, file }
        })
        .collect();
    Ok(entries)
}

/// 获取文件 diff（git diff --no-color <file>）
#[tauri::command]
async fn git_diff(state: tauri::State<'_, Arc<AppState>>, file: String) -> Result<String, String> {
    validate_git_arg(&file, "diff 文件路径")?;
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["diff", "--no-color", "--", &file])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff 失败: {}", e))?;
    Ok(decode_terminal_output(&output.stdout).to_string())
}

/// 获取工作区所有变更的 diff（git diff --no-color，不含参数）
#[tauri::command]
async fn git_diff_all(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["diff", "--no-color"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff 失败: {}", e))?;
    Ok(decode_terminal_output(&output.stdout).to_string())
}

/// 变更文件信息（用于 DiffViewer Git 模式文件列表）
#[derive(serde::Serialize)]
struct FileChangeInfo {
    path: String,
    status: String,
}

/// 获取工作区变更文件列表（git diff --name-status）
#[tauri::command]
async fn git_diff_files(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<FileChangeInfo>, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["diff", "--name-status"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff --name-status 失败: {}", e))?;

    let stdout = decode_terminal_output(&output.stdout);
    let files: Vec<FileChangeInfo> = stdout
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let parts: Vec<&str> = line.splitn(2, '\t').collect();
            if parts.len() == 2 {
                Some(FileChangeInfo {
                    status: parts[0].to_string(),
                    path: parts[1].to_string(),
                })
            } else {
                None
            }
        })
        .collect();
    Ok(files)
}

/// 对比两个文件（使用 git diff --no-index，无需文件在 git 仓库内）
#[tauri::command]
async fn compare_files(
    state: tauri::State<'_, Arc<AppState>>,
    file_a: String,
    file_b: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;

    // 拒绝绝对路径，强制基于项目根目录
    if std::path::Path::new(&file_a).is_absolute() {
        return Err("文件 A 不能使用绝对路径".to_string());
    }
    if std::path::Path::new(&file_b).is_absolute() {
        return Err("文件 B 不能使用绝对路径".to_string());
    }

    let abs_a = validate_path_within_root(&file_a, &project_root, true).await?;
    let abs_b = validate_path_within_root(&file_b, &project_root, true).await?;

    // 验证文件存在
    if !abs_a.exists() {
        return Err(format!("文件 A 不存在: {}", abs_a.display()));
    }
    if !abs_b.exists() {
        return Err(format!("文件 B 不存在: {}", abs_b.display()));
    }

    // git diff --no-index 返回码：0=相同，1=有差异，>1=错误
    let output = git_command()
        .args([
            "diff",
            "--no-index",
            "--no-color",
            &abs_a.to_string_lossy(),
            &abs_b.to_string_lossy(),
        ])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff --no-index 失败: {}", e))?;

    let stdout = decode_terminal_output(&output.stdout).to_string();
    if stdout.is_empty() {
        Ok("（两个文件内容相同）".to_string())
    } else {
        Ok(stdout)
    }
}

/// 提交文件（git add + git commit）
#[tauri::command]
async fn git_commit(
    state: tauri::State<'_, Arc<AppState>>,
    files: Vec<String>,
    message: String,
) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("提交信息不能为空".to_string());
    }
    for f in &files {
        validate_git_arg(f, "提交文件路径")?;
    }

    let project_root = get_project_root(&state).await;

    // git add
    let mut add_cmd = git_command();
    add_cmd
        .arg("add")
        .arg("--")
        .args(&files)
        .current_dir(&project_root);
    let add_output = add_cmd
        .output()
        .await
        .map_err(|e| format!("执行 git add 失败: {}", e))?;
    if !add_output.status.success() {
        return Err(format!(
            "git add 失败: {}",
            String::from_utf8_lossy(&add_output.stderr)
        ));
    }

    // git commit
    let commit_output = git_command()
        .args(["commit", "-m", &message])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git commit 失败: {}", e))?;
    if !commit_output.status.success() {
        return Err(format!(
            "git commit 失败: {}",
            String::from_utf8_lossy(&commit_output.stderr)
        ));
    }
    Ok(())
}

/// 获取当前分支名（git branch --show-current）
#[tauri::command]
async fn git_branch(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["branch", "--show-current"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git branch 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git branch 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    Ok(decode_terminal_output(&output.stdout).trim().to_string())
}

/// 列出所有本地分支
#[tauri::command]
async fn git_branch_list(state: tauri::State<'_, Arc<AppState>>) -> Result<Vec<String>, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["branch", "--format=%(refname:short)"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git branch 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git branch 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let branches = decode_terminal_output(&output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.trim().to_string())
        .collect();
    Ok(branches)
}

/// Git push（推送到远程仓库）
#[tauri::command]
async fn git_push(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["push"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git push 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git push 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let stdout = decode_terminal_output(&output.stdout).to_string();
    let stderr = decode_terminal_output(&output.stderr).to_string();
    Ok(if stdout.is_empty() { stderr } else { stdout })
}

/// Git pull（从远程仓库拉取）
#[tauri::command]
async fn git_pull(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["pull"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git pull 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git pull 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let stdout = decode_terminal_output(&output.stdout).to_string();
    let stderr = decode_terminal_output(&output.stderr).to_string();
    Ok(if stdout.is_empty() { stderr } else { stdout })
}

/// Git checkout（切换分支）
#[tauri::command]
async fn git_checkout(
    state: tauri::State<'_, Arc<AppState>>,
    branch: String,
) -> Result<(), String> {
    validate_git_arg(&branch, "分支名")?;
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["checkout", &branch])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git checkout 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git checkout 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    Ok(())
}

/// Git stash 操作
#[tauri::command]
async fn git_stash(
    state: tauri::State<'_, Arc<AppState>>,
    action: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let args: Vec<&str> = match action.as_str() {
        "list" => vec!["stash", "list"],
        "push" => vec!["stash", "push", "-m", "auto-stash"],
        "pop" => vec!["stash", "pop"],
        "drop" => vec!["stash", "drop"],
        other => {
            return Err(format!(
                "未知 stash 操作 '{}'，支持: list / push / pop / drop",
                other
            ))
        }
    };
    let output = git_command()
        .args(&args)
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git stash {} 失败: {}", action, e))?;
    if !output.status.success() {
        return Err(format!(
            "git stash {} 失败: {}",
            action,
            decode_terminal_output(&output.stderr)
        ));
    }
    let stdout = decode_terminal_output(&output.stdout).to_string();
    let stderr = decode_terminal_output(&output.stderr).to_string();
    Ok(if stdout.is_empty() {
        if stderr.is_empty() {
            "完成".to_string()
        } else {
            stderr
        }
    } else {
        stdout
    })
}

/// Git 提交历史条目
#[derive(Debug, serde::Serialize)]
struct GitLogEntry {
    hash: String,
    author: String,
    date: String,
    message: String,
}

/// Git log（提交历史）
#[tauri::command]
async fn git_log(
    state: tauri::State<'_, Arc<AppState>>,
    max_count: Option<usize>,
) -> Result<Vec<GitLogEntry>, String> {
    let project_root = get_project_root(&state).await;
    // R1.3j: max(1) 防止 max_count=0 生成 "git log -0" 导致 git 报错
    let count = max_count.unwrap_or(50).max(1).to_string();
    let output = git_command()
        .args([
            "log",
            &format!("-{}", count),
            "--pretty=format:%H|%an|%ad|%s",
            "--date=short",
        ])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git log 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git log 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let text = decode_terminal_output(&output.stdout);
    let entries = text
        .lines()
        .filter(|l| !l.is_empty())
        .filter_map(|l| {
            let parts: Vec<&str> = l.splitn(4, '|').collect();
            if parts.len() == 4 {
                Some(GitLogEntry {
                    hash: parts[0].to_string(),
                    author: parts[1].to_string(),
                    date: parts[2].to_string(),
                    message: parts[3].to_string(),
                })
            } else {
                None
            }
        })
        .collect();
    Ok(entries)
}

/// 检查当前项目目录是否为 Git 仓库
#[tauri::command]
async fn git_is_repo(state: tauri::State<'_, Arc<AppState>>) -> Result<bool, String> {
    let project_root = get_project_root(&state).await;
    let dot_git = std::path::Path::new(&project_root).join(".git");
    Ok(dot_git.exists())
}

/// 在当前项目目录初始化 Git 仓库
#[tauri::command]
async fn git_init(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["init"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git init 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git init 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    Ok(())
}

/// 设置配置项
#[tauri::command]
async fn set_config(
    state: tauri::State<'_, Arc<AppState>>,
    key: String,
    value: String,
) -> Result<(), String> {
    // 串行化「读-改-写-保存」，避免前端并发 set_config 写同一临时文件导致保存失败
    let save_result = {
        let _save_guard = state.config_save_mutex.lock().await;
        let config_to_save = {
            let mut config = state.config.write().await;
            match key.as_str() {
                "default_model" => {
                    config.general.default_model = value.clone();
                    // 同步更新 providers 列表中对应提供商的 model 字段和 available_models
                    // 避免 ProviderEntry.model 与 default_model 不一致导致 rebuild_router 使用过期模型
                    // （default_model 自身已独立持久化，list_available_models 会从内置/自定义模型列表返回）
                    //
                    // 关键修复：AUTO_MODEL_SELECT（__sinocode_auto__）是"让AI自行选择"的内部路由标记，
                    // 绝不是真实模型名。当聊天框选择"让AI自行选择"时前端会以 default_model 持久化该标记
                    // 用于重启后恢复选择状态，但绝不能把它写进提供商的 model / available_models，
                    // 否则 rebuild_router 会把它当成真实模型，导致 API 请求 model 字段变成 __sinocode_auto__。
                    //
                    // 跨提供商污染修复：若所选模型属于其他提供商（如 minimax-m2.5 属于 Ecloud），
                    // 绝不能把它写入当前默认提供商（如 mimo）的 model/available_models——
                    // 否则路由会随机把该模型发给不支持它的 API（HashMap 遍历顺序不定），
                    // 触发 HTTP 400 "Unsupported model"。此时应切换默认提供商到模型归属方。
                    let provider_name = config.general.default_provider.clone();
                    if !provider_name.is_empty() && value != AUTO_MODEL_SELECT {
                        // 当前默认提供商是否声明支持该模型（model 字段或 available_models）
                        let current_claims = config.general.providers.iter().any(|p| {
                            p.name == provider_name
                                && (p.model == value || p.available_models.contains(&value))
                        });
                        if current_claims {
                            if let Some(entry) = config
                                .general
                                .providers
                                .iter_mut()
                                .find(|p| p.name == provider_name)
                            {
                                entry.model = value.clone();
                                // 仅当 available_models 非空时才追加默认模型。
                                // 内置提供商（deepseek/qwen 等）的 available_models 初始为空，
                                // 依赖 build_provider_config 的内置默认模型列表；若在此往空列表压入单个模型，
                                // 会把它变成单元素列表，历史版本会误当作自定义模型覆盖掉完整内置列表，
                                // 导致聊天框只显示一个模型（如只剩 deepseek-v4-pro）。
                                // 自定义提供商创建时已显式写入模型列表（非空），此处追加仍能保证选中模型在列表中。
                                if !entry.available_models.is_empty()
                                    && !entry.available_models.contains(&value)
                                {
                                    entry.available_models.push(value);
                                }
                            }
                        } else {
                            // 当前默认提供商不支持该模型：查找模型归属的其他提供商
                            let owner = config
                                .general
                                .providers
                                .iter()
                                .find(|p| {
                                    p.name != provider_name
                                        && (p.model == value || p.available_models.contains(&value))
                                })
                                .map(|p| p.name.clone());
                            if let Some(owner_name) = owner {
                                // 模型属于其他提供商：切换默认提供商到归属方，
                                // 保证请求路由到真正支持该模型的 API
                                config.general.default_provider = owner_name.clone();
                            } else if let Some(entry) = config
                                .general
                                .providers
                                .iter_mut()
                                .find(|p| p.name == provider_name)
                            {
                                // 无人声明该模型：视为默认提供商的自定义模型（保持原有行为）
                                entry.model = value.clone();
                                if !entry.available_models.is_empty()
                                    && !entry.available_models.contains(&value)
                                {
                                    entry.available_models.push(value);
                                }
                            }
                        }
                    }
                }
                "default_provider" => {
                    config.general.default_provider = value;
                }
                "context_window" => {
                    config.general.context_window = value
                        .parse()
                        .map_err(|e| format!("无效的上下文窗口大小: {}", e))?;
                }
                "inference_timeout_secs" => {
                    config.agent.inference_timeout_secs = value
                        .parse()
                        .map_err(|e| format!("无效的超时时间: {}", e))?;
                }
                "agent_timeout_secs" => {
                    config.agent.agent_timeout_secs = value
                        .parse()
                        .map_err(|e| format!("无效的 Agent 总超时时间: {}", e))?;
                }
                "compaction_threshold" => {
                    config.agent.compaction_threshold = value
                        .parse()
                        .map_err(|e| format!("无效的压缩阈值: {}", e))?;
                }
                "stream_idle_timeout_secs" => {
                    config.agent.stream_idle_timeout_secs = value
                        .parse()
                        .map_err(|e| format!("无效的流式空闲超时: {}", e))?;
                }
                "thinking_only_timeout_secs" => {
                    config.agent.thinking_only_timeout_secs = value
                        .parse()
                        .map_err(|e| format!("无效的思考超时: {}", e))?;
                }
                "no_content_wall_clock_timeout_secs" => {
                    config.agent.no_content_wall_clock_timeout_secs = value
                        .parse()
                        .map_err(|e| format!("无效的全程无正文超时: {}", e))?;
                }
                "project_root" => {
                    let root_path = std::path::Path::new(&value);
                    if !root_path.is_absolute() {
                        return Err("project_root 必须为绝对路径".to_string());
                    }
                    let canonical = tokio::fs::canonicalize(root_path)
                        .await
                        .map_err(|e| format!("project_root 无法解析: {}", e))?;
                    if !canonical.is_dir() {
                        return Err("project_root 必须是目录".to_string());
                    }
                    // 去除 Windows canonicalize 产生的 \\?\ 前缀，避免路径比较时与
                    // 模型提供的普通绝对路径不匹配，导致所有文件操作都返回 PermissionDenied
                    let canonical_str = canonical.to_string_lossy().to_string();
                    let canonical_str = canonical_str
                        .strip_prefix(r"\\?\")
                        .unwrap_or(&canonical_str)
                        .to_string();
                    config.general.project_root = Some(canonical_str.clone());
                    // 记录到最近打开项目列表（用于「从历史项目中打开」下拉菜单）
                    {
                        let mut recent = config.general.recent_projects.clone();
                        // 去重：移除同路径项后前置，保持最近打开在前
                        recent.retain(|p| p != &canonical_str);
                        recent.insert(0, canonical_str.clone());
                        // 最多保留 20 条，避免配置文件无限膨胀
                        if recent.len() > 20 {
                            recent.truncate(20);
                        }
                        config.general.recent_projects = recent;
                    }

                    // 打开目录后立即授予该文件夹的默认沙箱权限（类似 VS Code 信任当前文件夹）
                    // 将项目根目录加入 sandbox_guard 的 allowed_paths，使项目内文件操作自动放行，
                    // 并加载该项目已有的持久化审批规则，避免每次会话重复审批。
                    {
                        let root = canonical_str.clone();
                        let new_sandbox_config = build_sandbox_config(
                            config.sandbox.network_enabled,
                            config.sandbox.strict_mode,
                            &root,
                        );
                        let mut guard = state.sandbox_guard.write().await;
                        // 审计日志：替换守卫前先把旧 logger 的待写条目落盘。
                        if let Err(e) = guard.flush_audit().await {
                            tracing::warn!("GUI 打开目录：旧沙箱审计日志落盘失败: {}", e);
                        }
                        *guard = SandboxGuard::new(new_sandbox_config);
                        guard.permissions_mut().load_persistent_rules(&root);
                        tracing::info!("GUI 打开目录后已授予默认沙箱权限: {}", root);
                    }

                    // 关键修复：项目根目录变更后，立即重置会话状态
                    // 防止旧会话的消息历史/session_id 在新项目中被错误沿用
                    {
                        // 清空消息历史
                        let mut messages = state.current_messages.write().await;
                        messages.clear();
                        drop(messages);

                        // 清空当前事件缓存
                        state.current_events.write().await.clear();

                        // 生成新的会话 ID
                        let new_session_id = sinocode_core::generate_session_id(None);
                        {
                            let mut sid = state.current_session_id.write().await;
                            *sid = Some(new_session_id.clone());
                        }
                        save_last_session_id(&new_session_id).await;

                        // 清空会话元数据
                        {
                            let mut meta = state.current_session_meta.write().await;
                            *meta = None;
                        }

                        // 清空审批通道
                        {
                            let mut tx = state.approval_tx.write().await;
                            *tx = None;
                        }

                        // 清空 checkpoing 回调的会话变更记录
                        if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
                            callback.clear_session_changes();
                            callback.clear_round_checkpoints();
                        }

                        // 清空取消令牌
                        *state.cancel_token.write().await = None;

                        // 同步更新 AppState.project_root 供工具和 executor 使用
                        {
                            let mut root = state.project_root.write().await;
                            *root = canonical_str.clone();
                        }

                        // 关键：项目根目录变更后，立即重建 PluginRuntime。
                        // 此前遗漏此步骤，导致用户在第二窗口选择新项目后，PluginRuntime 仍指向
                        // 初始临时目录（%TEMP%\sinocode_second_instance），项目级插件/Skills/
                        // Subagents 全部丢失。reload_plugin_runtime 内部会从 state 读取新的
                        // project_root 并重新 PluginRuntime::new()。
                        // 显式传入新根目录：此时 state.config 写锁仍在持有，
                        // 绝不能让 reload 内部再去读 state.config（tokio RwLock 自锁）。
                        if let Err(e) = reload_plugin_runtime(&state, &canonical_str).await {
                            tracing::warn!("项目根目录变更后重建 PluginRuntime 失败: {}", e);
                        }

                        tracing::info!("项目根目录变更，已重置会话状态: {}", canonical_str);

                        // v1.0.371: 同步更新跨进程窗口注册表
                        window_registry::update_project_root(canonical_str.clone());

                        // v1.0.371: 动态更新窗口标题 → 项目文件夹名-SinoCode
                        let folder_name = std::path::Path::new(&canonical_str)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("项目")
                            .to_string();
                        let new_title = format!("{}-SinoCode", folder_name);
                        if let Some(handle) = state.app_handle.read().unwrap().clone() {
                            if let Some(win) = handle.get_webview_window("main") {
                                let _ = win.set_title(&new_title);
                                tracing::info!("窗口标题已更新: {}", new_title);
                            }
                        }
                    }
                }
                "plan_mode" => {
                    config.agent.plan_mode =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "auto_approve_low_risk" => {
                    config.agent.auto_approve_low_risk =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "auto_review" => {
                    config.agent.auto_review =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "permission_mode" => {
                    config.agent.permission_mode = value.clone();
                    // 同步更新执行器上下文中的权限模式，使正在运行/后续的工具调用立即感知
                    {
                        let mut mode_guard = state
                            .executor
                            .context()
                            .permission_mode
                            .write()
                            .unwrap_or_else(|e| e.into_inner());
                        *mode_guard = value;
                    }
                }
                "show_international_models" => {
                    config.agent.show_international_models = value == "true";
                }
                "max_iterations" => {
                    config.agent.max_iterations = value
                        .parse()
                        .map_err(|e| format!("无效的迭代次数: {}", e))?;
                }
                "output_style" => {
                    config.agent.output_style = match value.to_lowercase().as_str() {
                        "default" => sinocode_core::config::OutputStyle::Default,
                        "explanatory" => sinocode_core::config::OutputStyle::Explanatory,
                        "learning" => sinocode_core::config::OutputStyle::Learning,
                        _ => sinocode_core::config::OutputStyle::Custom {
                            instructions: value.to_string(),
                        },
                    };
                }
                "agent_effort_level" => {
                    config.agent.agent_effort_level = match value.to_lowercase().as_str() {
                        "fast" => sinocode_models::effort::EffortLevel::Fast,
                        "normal" => sinocode_models::effort::EffortLevel::Normal,
                        "high" => sinocode_models::effort::EffortLevel::High,
                        "ultra" => sinocode_models::effort::EffortLevel::Ultra,
                        _ => return Err(format!("无效努力级别: {}", value)),
                    };
                }
                "trusted_tools" => {
                    config.agent.trusted_tools = value
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "tool_permissions" => {
                    let map: HashMap<String, String> = serde_json::from_str(&value)
                        .map_err(|e| format!("无效的工具权限策略: {}", e))?;
                    config.agent.tool_permissions = map
                        .into_iter()
                        .filter_map(|(k, v)| {
                            let policy = match v.to_lowercase().as_str() {
                                "auto" => sinocode_tools::types::PermissionPolicy::Auto,
                                "confirm" => sinocode_tools::types::PermissionPolicy::Confirm,
                                "deny" => sinocode_tools::types::PermissionPolicy::Deny,
                                _ => return None,
                            };
                            Some((k, policy))
                        })
                        .collect();
                }
                "allowed_commands" => {
                    let commands: Vec<String> = serde_json::from_str(&value)
                        .map_err(|e| format!("无效的命令白名单: {}", e))?;
                    config.general.allowed_commands = commands.clone();
                    // v1.0.410：白名单热同步到执行器（旧实现仅启动时读取，需重启才生效）
                    let effective = if commands.is_empty() { None } else { Some(commands) };
                    match state
                        .executor
                        .allowed_commands_override_handle()
                        .write()
                    {
                        Ok(mut g) => *g = effective,
                        Err(e) => *e.into_inner() = effective,
                    }
                }
                "network_enabled" => {
                    config.sandbox.network_enabled =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                    // M14 加固：网络开关必须即时重建并共享 sandbox_guard，
                    // 使正在运行/后续的任务都能立刻读到最新值。此前仅写 config 并依赖
                    // 配置文件 watcher 重建，局部不稳定且运行中的 agent 读不到新值，
                    // 导致用户在「安全与沙箱」勾选"网络访问"后任务仍报"沙箱无外网访问权限"。
                    let root = config.general.project_root.clone().unwrap_or_default();
                    let new_sandbox_config = build_sandbox_config(
                        config.sandbox.network_enabled,
                        config.sandbox.strict_mode,
                        &root,
                    );
                    let mut guard = state.sandbox_guard.write().await;
                    // 审计日志：替换守卫前先把旧 logger 的待写条目落盘。
                    if let Err(e) = guard.flush_audit().await {
                        tracing::warn!("GUI set_config：旧沙箱审计日志落盘失败: {}", e);
                    }
                    *guard = SandboxGuard::new(new_sandbox_config);
                    guard.permissions_mut().load_persistent_rules(&root);
                    tracing::info!(
                        "GUI set_config：network_enabled={} 已即时重建 sandbox_guard",
                        config.sandbox.network_enabled
                    );
                }
                "strict_mode" => {
                    config.sandbox.strict_mode =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                    // M14 加固：严格模式开关同样即时重建共享 sandbox_guard（理由同上）。
                    let root = config.general.project_root.clone().unwrap_or_default();
                    let new_sandbox_config = build_sandbox_config(
                        config.sandbox.network_enabled,
                        config.sandbox.strict_mode,
                        &root,
                    );
                    let mut guard = state.sandbox_guard.write().await;
                    // 审计日志：替换守卫前先把旧 logger 的待写条目落盘。
                    if let Err(e) = guard.flush_audit().await {
                        tracing::warn!("GUI set_config：旧沙箱审计日志落盘失败: {}", e);
                    }
                    *guard = SandboxGuard::new(new_sandbox_config);
                    guard.permissions_mut().load_persistent_rules(&root);
                    tracing::info!(
                        "GUI set_config：strict_mode={} 已即时重建 sandbox_guard",
                        config.sandbox.strict_mode
                    );
                }
                "command_idle_timeout_secs" => {
                    let n: u64 = value.parse().map_err(|e| format!("无效的数字: {}", e))?;
                    // 钳制到合法区间 60..=900
                    let clamped = n.clamp(60, 900);
                    config.agent.command_idle_timeout_secs = clamped;
                    // 热更新：立即写入 executor 的 ToolContext，使运行中/后续命令即时生效，无需重启
                    if let Ok(mut lock) = state.executor.context().command_idle_timeout_secs.write()
                    {
                        *lock = clamped;
                    }
                    tracing::info!(
                        "GUI set_config：command_idle_timeout_secs={} 已热更新",
                        clamped
                    );
                }
                "server_host" => {
                    config.server.host = value;
                }
                "server_port" => {
                    config.server.port =
                        value.parse().map_err(|e| format!("无效的端口号: {}", e))?;
                }
                "theme" => {
                    config.general.theme = value;
                }
                "language" => {
                    config.general.language = value;
                }
                "custom_instructions" => {
                    // 前端展示字段，后端暂不持久化
                }
                "extended_thinking_enabled" => {
                    config.agent.extended_thinking.enabled =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                    // 启用时自动设置默认 budget
                    if config.agent.extended_thinking.enabled
                        && config.agent.extended_thinking.budget_tokens.is_none()
                    {
                        config.agent.extended_thinking.budget_tokens = Some(
                            sinocode_models::types::ExtendedThinkingConfig::default_budget_for_level(
                                &config.agent.extended_thinking.effort_level,
                            ),
                        );
                    }
                    // v1.0.410：同步状态栏运行时级别，避免下一轮发消息被旧值覆盖
                    let synced = if config.agent.extended_thinking.enabled {
                        config.agent.extended_thinking.effort_level.clone()
                    } else {
                        sinocode_models::types::EffortLevel::None
                    };
                    *state.effort_level.write().await = synced;
                }
                "thinking_effort_level" => {
                    config.agent.extended_thinking.effort_level =
                        match value.to_lowercase().as_str() {
                            "none" => sinocode_models::types::EffortLevel::None,
                            "low" => sinocode_models::types::EffortLevel::Low,
                            "medium" => sinocode_models::types::EffortLevel::Medium,
                            "high" => sinocode_models::types::EffortLevel::High,
                            "xhigh" => sinocode_models::types::EffortLevel::XHigh,
                            _ => return Err(format!("无效的思考级别: {}", value)),
                        };
                    // 同步更新 budget_tokens 为该级别的默认值
                    config.agent.extended_thinking.budget_tokens = Some(
                        sinocode_models::types::ExtendedThinkingConfig::default_budget_for_level(
                            &config.agent.extended_thinking.effort_level,
                        ),
                    );
                    // v1.0.410：显式选择具体深度即视为开启思考（None 关闭）
                    config.agent.extended_thinking.enabled =
                        config.agent.extended_thinking.effort_level
                            != sinocode_models::types::EffortLevel::None;
                    *state.effort_level.write().await =
                        config.agent.extended_thinking.effort_level.clone();
                }
                "auto_lint_after_edit" => {
                    config.agent.auto_lint_after_edit =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "auto_test_after_edit" => {
                    config.agent.auto_test_after_edit =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "auto_commit_after_task" => {
                    config.agent.auto_commit_after_task =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "auto_fix_after_edit" => {
                    config.agent.auto_fix_after_edit =
                        value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                }
                "base_url" => {
                    // 查找或创建 default_provider 对应的 ProviderEntry，写入 base_url
                    // 这样 create_router 会走 providers 列表路径，正确应用自定义端点
                    let provider_name = config.general.default_provider.clone();
                    let provider_type = match provider_name.as_str() {
                        "custom_openai" => "openai".to_string(),
                        "custom_anthropic" => "anthropic".to_string(),
                        "lmstudio" => "openai".to_string(),
                        other => other.to_string(),
                    };
                    let entry = config
                        .general
                        .providers
                        .iter_mut()
                        .find(|p| p.name == provider_name);
                    if let Some(entry) = entry {
                        entry.base_url = if value.is_empty() { None } else { Some(value) };
                    } else {
                        // 避免把 __sinocode_auto__ 内部标记当作真实模型写入提供商条目
                        let model = if config.general.default_model == AUTO_MODEL_SELECT {
                            String::new()
                        } else {
                            config.general.default_model.clone()
                        };
                        config.general.providers.push(ProviderEntry {
                            name: provider_name,
                            provider_type,
                            model,
                            available_models: Vec::new(),
                            api_key_env: None,
                            base_url: if value.is_empty() { None } else { Some(value) },
                            secret_key_env: None,
                            send_stream_options: false,
                        });
                    }
                }
                _ if key.starts_with("api_key.") => {
                    let provider_name = key.strip_prefix("api_key.").unwrap();
                    if value.is_empty() {
                        config.api_keys.remove(&provider_name.to_lowercase());
                    } else {
                        config.api_keys.insert(provider_name.to_lowercase(), value);
                    }
                }
                "simple_model" => {
                    config.general.simple_model = value;
                }
                "complex_model" => {
                    config.general.complex_model = value;
                }
                "reasoning_preview_len" => {
                    let len: usize = value
                        .parse()
                        .map_err(|e| format!("无效的思考预览字符数: {}", e))?;
                    if len > 1000 {
                        return Err("思考预览字符数最大为 1000".to_string());
                    }
                    config.general.reasoning_preview_len = len;
                }
                "collapse_completed_process" => {
                    let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                    config.general.collapse_completed_process = v;
                }
                // ── R-v1.0.334: 飞书双向通知配置项 ──
                // 这些 key 自 v1.0.309 飞书功能上线起就在 GeneralConfig 中存在，
                // 但 set_config 的 match 此前遗漏了处理，所有 feishu_* 修改被静默拒绝（前端
                // void invoke() 吞掉 Err，用户看不到错误），导致配置从未真正持久化，
                // ConfigWatcher 热重载也读不到 feishu_enabled=true，WS 长连接永远不会启动。
                // 补上后，前端设置页的飞书配置修改才能真正生效。
                "feishu_enabled" => {
                    let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                    config.general.feishu_enabled = v;
                }
                "feishu_app_id" => {
                    config.general.feishu_app_id = value;
                }
                "feishu_app_secret" => {
                    config.general.feishu_app_secret = value;
                }
                "feishu_target_open_id" => {
                    config.general.feishu_target_open_id = value;
                }
                "feishu_timeout_minutes" => {
                    let n: u64 = value.parse().map_err(|e| format!("无效的分钟数: {}", e))?;
                    let clamped = n.clamp(5, 1440);
                    config.general.feishu_timeout_minutes = clamped;
                }
                // ── [memory] 持久记忆配置 ──
                "memory.auto_capture" => {
                    let v: bool = value.parse().map_err(|e| format!("无效的布尔值: {}", e))?;
                    config.memory.auto_capture = v;
                }
                "memory.recall_budget_chars" => {
                    let n: usize = value
                        .parse()
                        .map_err(|e| format!("无效的字符预算: {}", e))?;
                    config.memory.recall_budget_chars = n.clamp(100, 20_000);
                }
                _ => {
                    return Err(format!("未知的配置项: {}", key));
                }
            }
            config.clone()
        }; // 释放写锁
           // 保存仍在配置保存互斥锁内执行，确保并发 set_config 不会同时写同一临时文件
        config_to_save.save()
    };
    if let Err(e) = save_result {
        return Err(format!("保存配置到文件失败: {}", e));
    }

    // 模型相关配置变更后，无需重启即可重建路由器使新配置生效
    let needs_router_rebuild = matches!(
        key.as_str(),
        "default_model"
            | "default_provider"
            | "base_url"
            | "context_window"
            | "inference_timeout_secs"
            | "simple_model"
            | "complex_model"
    ) || key.starts_with("api_key.");
    if needs_router_rebuild {
        state.rebuild_router().await;
    }

    Ok(())
}

/// v1.0.371: 跨窗口打开历史项目 — 三分支决策：
/// 1) 本窗口已打开 → 返回 SAME_PROCESS，前端 toast "本项目已经在当前窗口打开"
/// 2) 其他窗口已打开 → SetForegroundWindow 拉到前台，返回 FOCUSED
/// 3) 没任何窗口打开 → spawn 新进程 --project-root PATH
#[tauri::command]
async fn launch_new_window(
    _state: tauri::State<'_, Arc<AppState>>,
    project_path: String,
) -> Result<String, String> {
    let canonical = tokio::fs::canonicalize(&project_path)
        .await
        .map_err(|e| format!("无法解析路径 {}: {}", project_path, e))?;
    if !canonical.is_dir() {
        return Err(format!("路径不是目录: {}", canonical.display()));
    }
    let canonical_str = canonical.to_string_lossy().to_string();
    let canonical_str = canonical_str
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical_str)
        .to_string();

    // 跨进程查找：是否已有窗口打开该项目
    match window_registry::find_window_with_project(&canonical_str) {
        (true, Some(_)) => {
            // 分支 1：本进程（本窗口）已打开 → 前端 toast 提示，不 reload 不开新窗口
            tracing::info!("launch_new_window: 本窗口已打开项目 {}", canonical_str);
            return Ok("SAME_PROCESS".to_string());
        }
        (false, Some(entry)) => {
            // 分支 2：其他进程（其他窗口）已打开 → SetForegroundWindow 拉到前台
            tracing::info!(
                "launch_new_window: 其他窗口已打开项目 {} (hwnd={}, pid={})，拉到前台",
                canonical_str,
                entry.hwnd,
                entry.pid
            );
            window_registry::focus_window(entry.hwnd);
            return Ok("FOCUSED".to_string());
        }
        (_, None) => {
            // 分支 3：没有任何窗口打开 → 继续 spawn 新进程
        }
    }

    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {}", e))?;
    let path_str = canonical_str;

    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--project-root").arg(&path_str);
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
        cmd.spawn().map_err(|e| format!("启动新进程失败: {}", e))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new(&exe)
            .arg("--project-root")
            .arg(&path_str)
            .spawn()
            .map_err(|e| format!("启动新进程失败: {}", e))?;
    }

    tracing::info!("launch_new_window: 已启动新进程加载 {}", path_str);
    Ok("LAUNCHED".to_string())
}

/// v1.0.370: 前端 mount 后主动查询启动时是否有 --project-root 参数（兜底）。
/// setup emit 和 React useEffect 存在 race condition，这个 command 确保即使事件丢了也能加载。
#[tauri::command]
async fn get_pending_project_root(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    let mut pending = state.cli_pending_project_root.write().await;
    let val = pending.clone();
    // 读后清空，防止下次轮询重复触发
    *pending = None;
    Ok(val)
}

// =============================================================================
// Tauri Commands - feishu notifications (R-v1.0.309)
// =============================================================================

#[tauri::command]
async fn feishu_test_connection(app_id: String, app_secret: String) -> Result<String, String> {
    feishu::test_connection(&app_id, &app_secret).await
}

#[tauri::command]
async fn feishu_last_sender_open_id(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    Ok(state.feishu_bridge.last_sender_open_id().await)
}

#[tauri::command]
async fn feishu_send_test_message(
    state: tauri::State<'_, Arc<AppState>>,
    probe_text: Option<String>,
) -> Result<String, String> {
    let cfg = state.config.read().await;
    let fc = feishu::FeishuConfig {
        enabled: cfg.general.feishu_enabled,
        app_id: cfg.general.feishu_app_id.clone(),
        app_secret: cfg.general.feishu_app_secret.clone(),
        target_open_id: cfg.general.feishu_target_open_id.clone(),
        timeout_minutes: cfg.general.feishu_timeout_minutes,
    };
    drop(cfg);
    if !fc.enabled {
        return Err("feishu disabled".to_string());
    }
    if fc.app_id.is_empty() || fc.app_secret.is_empty() {
        return Err("app_id/app_secret missing".to_string());
    }
    if fc.target_open_id.is_empty() {
        return Err("target open_id/chat_id missing".to_string());
    }
    if state.feishu_bridge.client.read().await.is_none() {
        state
            .feishu_bridge
            .rebuild_client(&fc.app_id, &fc.app_secret)
            .await;
    }
    state
        .feishu_bridge
        .test_send(&probe_text.unwrap_or_else(|| "test from SinoCode".to_string()))
        .await
}

// Helper: feishu ask_user timeout card JSON
#[allow(dead_code)]
fn feishu_timeout_card_json(call_id: &str, prompt: &str) -> String {
    let prompt_short = if prompt.chars().count() > 500 {
        format!("{}...", prompt.chars().take(500).collect::<String>())
    } else {
        prompt.to_string()
    };
    serde_json::json!({
        "config": { "wide_screen_mode": true },
        "header": {
            "title": { "tag": "plain_text", "content": "⏰ SinoCode 等待你的回复" },
            "template": "orange"
        },
        "elements": [
            { "tag": "div", "text": { "tag": "lark_md", "content": "**ask_user 等待超时，请直接回复本消息以继续 Agent 执行**" } },
            { "tag": "div", "text": { "tag": "lark_md", "content": format!("> {}", prompt_short) } },
            { "tag": "note", "elements": [ { "tag": "plain_text", "content": format!("call_id: {} | reply below to resume", call_id) } ] }
        ]
    }).to_string()
}

// =============================================================================
// Tauri Commands - 会话
// =============================================================================

/// 从会话元数据中提取项目文件夹名（`e:/develop/novel_reader` → `novel_reader`）
///
/// 无法判定归属时返回 `None`，前端会退化为不带前缀显示 —— 不猜项目，
/// 免得给历史会话贴上错误的标签。
fn project_folder_of(meta: &sinocode_core::session_store::SessionMetadata) -> Option<String> {
    let raw = meta.project_root.as_deref()?;
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 列出历史会话
#[tauri::command]
async fn list_sessions(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SessionMetadataFront>, String> {
    // v1.0.438：**按项目隔离**的对话历史。
    //
    // 用户诉求：打开 A 项目时，右上角回放按钮下方的「对话历史」下拉
    // 只应显示**在 A 项目内工作**时产生的会话；新窗口 / 未打开项目 /
    // 该项目下从未产生过对话 → 列表为空。
    //
    // 此前用 `list()` 返回**全部**项目下的会话 —— 在 A 项目里能看到 B 项目的
    // 对话，既违反直觉，也可能误开别的项目的会话。
    let project_root = {
        let guard = state.project_root.read().await;
        sinocode_core::session_store::normalize_project_root(&guard)
    };
    let metadata_list = if project_root.is_empty() {
        // 未打开项目（或项目根未确定）→ 不返回任何会话
        Vec::new()
    } else {
        state
            .session_store
            .list_by_project(&project_root)
            .await
            .map_err(|e| e.to_string())?
    };

    Ok(metadata_list
        .iter()
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
            parent_session_id: m.parent_session_id.clone(),
            project_folder: project_folder_of(m),
        })
        .collect())
}

/// 列出**全部**项目的历史会话（v1.0.442）
///
/// 与 [`list_sessions`] 的分工：
/// - `list_sessions` → 聊天面板第二行的「对话历史」下拉，**只列当前项目**
/// - `list_all_sessions` → 顶部工具栏的「会话历史」面板，**跨项目全量**
///
/// 用户诉求：工具栏那个入口要能看到所有会话，且每条前面标出项目文件夹名 ——
/// 否则在 A 项目里翻不到之前在 B 项目做过的对话，等于历史丢了。
#[tauri::command]
async fn list_all_sessions(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    Ok(metadata_list
        .iter()
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
            parent_session_id: m.parent_session_id.clone(),
            project_folder: project_folder_of(m),
        })
        .collect())
}

/// 将 SessionData 的 messages 映射为前端 SessionMessage JSON 数组。
///
/// 补齐前端 `SessionMessage` 类型声明的 timestamp/model/tokensUsed 字段。
/// ChatMessage 无原生 timestamp/model/tokens_used，故从 SessionData 派生：
// R30 严重修复：消息 timestamp 必须每条独立
///
/// 旧实现用 `data.updated_at` 覆盖所有消息，导致 GUI 恢复会话时
/// 每条消息时间都是"打开时间"。现在优先用 ChatMessage.timestamp_secs
/// （每条消息创建时自动写入，cargo-messages 构造器中 Utc::now().timestamp()）。
/// 旧会话无 timestamp_secs 时兜底：用 data.created_at 作为起点，
/// 每条消息按序加 5 秒偏移，保证消息间有合理先后顺序。
fn map_session_messages(data: &SessionData) -> Vec<serde_json::Value> {
    let model = data.model.clone();
    // 旧会话兜底基准：优先用会话创建时间 created_at（解析 RFC3339），
    // 解析失败才用当前时间。避免无 timestamp_secs 的消息被兜底成"打开时刻"，
    // 导致恢复会话时消息时间显示为今天。新会话每条 ChatMessage 都有 timestamp_secs。
    let base_ts_secs: i64 = data.created_at.timestamp();
    data.messages
        .iter()
        // v1.0.326：剔除旧版本落盘的 session-context 信封（role=user 的 host 临时消息）
        .filter(|msg| match &msg.content {
            sinocode_models::types::MessageContent::Text(s) => {
                !sinocode_core::session_context::is_content(s)
            }
            _ => true,
        })
        .enumerate()
        .map(|(idx, msg)| {
            // 优先使用消息自身的 timestamp_secs；旧会话无该字段时兜底
            let ts_secs = msg
                .timestamp_secs
                .map(|s| s as i64)
                .unwrap_or_else(|| base_ts_secs + (idx as i64) * 5);
            let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(ts_secs, 0)
                .unwrap_or_else(chrono::Utc::now);
            let timestamp_rfc = dt.to_rfc3339();
            serde_json::json!({
                "role": msg.role,
                "content": msg.content.as_text(),
                "toolCalls": msg.tool_calls,
                "toolCallId": msg.tool_call_id,
                "name": msg.name,
                "timestamp": timestamp_rfc,
                "model": model,
                "tokensUsed": serde_json::Value::Null,
            })
        })
        .collect()
}

/// 获取会话详情
#[tauri::command]
async fn get_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    max_rounds: Option<usize>,
) -> Result<serde_json::Value, String> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|e| e.to_string())?;

    // 转换为前端友好的 camelCase 格式（含 timestamp/model/tokensUsed 补齐）
    let messages = map_session_messages(&data);

    // 转换事件为前端格式。token/state 级高频事件在持久化时已被剔除
    // （见 clean_persist_events），会话文件保持在合理体积，因此这里始终回放全量事件，
    // 前端用它们重建出结构完整、可读的对话（推理、工具调用卡片、任务总结分隔线等）。
    // 支持 max_rounds 参数：只返回最后 N 轮（每个用户消息算一轮），用于懒加载
    let events = data.events.as_ref().map(|evs| {
        use sinocode_core::agent::AgentStreamEvent;
        // 如果指定了 max_rounds，只保留最后 N 轮
        let filtered_evs: Vec<&AgentStreamEvent> = if let Some(max_r) = max_rounds {
            // 找到最后 max_r 个 User 事件的位置
            let user_positions: Vec<usize> = evs
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    if matches!(e, AgentStreamEvent::User { .. }) {
                        Some(i)
                    } else {
                        None
                    }
                })
                .collect();
            if user_positions.len() > max_r {
                let start_idx = user_positions[user_positions.len() - max_r];
                evs.iter().skip(start_idx).collect()
            } else {
                evs.iter().collect()
            }
        } else {
            evs.iter().collect()
        };
        filtered_evs
            .into_iter()
            .map(agent_stream_event_json)
            .collect::<Vec<_>>()
    });

    // 估算会话已有消息的 Token 占用：正文 + 工具调用参数/结果 + 推理内容。
    // 用于打开软件时初始化 Ctx 进度（否则尚无推理前恒为 0%）；第一次真实推理后
    // 会被 API 返回的 prompt_tokens 覆盖。
    let mut token_count = 0usize;
    for msg in &data.messages {
        token_count +=
            sinocode_core::token_counter::TokenCounter::count_tokens(&msg.content.as_text());
        if let Some(rc) = &msg.reasoning_content {
            token_count += sinocode_core::token_counter::TokenCounter::count_tokens(rc);
        }
        if let Some(calls) = &msg.tool_calls {
            for tc in calls {
                token_count +=
                    sinocode_core::token_counter::TokenCounter::count_tokens(&tc.function.name);
                token_count +=
                    sinocode_core::token_counter::TokenCounter::count_tokens(&tc.function.arguments);
            }
        }
    }

    // 计算总轮数（用户消息数）用于前端懒加载判断
    let total_rounds = data
        .events
        .as_ref()
        .map(|evs| {
            evs.iter()
                .filter(|e| matches!(e, sinocode_core::agent::AgentStreamEvent::User { .. }))
                .count()
        })
        .unwrap_or(0);
    let has_more_rounds = max_rounds.map(|mr| total_rounds > mr).unwrap_or(false);

    Ok(serde_json::json!({
        "id": data.id,
        "title": data.title,
        "createdAt": data.created_at,
        "updatedAt": data.updated_at,
        "status": data.status,
        "messages": messages,
        "events": events,
        "interruptReason": data.interrupt_reason,
        "tokenCount": token_count,
        "totalRounds": total_rounds,
        "hasMoreRounds": has_more_rounds,
    }))
}

/// 删除会话
#[tauri::command]
async fn delete_session(state: tauri::State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    tracing::debug!("删除会话: {}", id);
    // 检查是否为当前活跃会话且 Agent 正在运行
    {
        let current_sid = state.current_session_id.read().await.clone();
        if current_sid.as_deref() == Some(&id) {
            let handle_guard = state.agent_handle.read().await;
            if handle_guard.is_some() {
                return Err("无法删除正在运行推理的会话，请先停止任务".to_string());
            }
            // 清除当前会话 ID
            drop(handle_guard);
            *state.current_session_id.write().await = None;
        }
    }

    // 若被删会话持有按需 MCP 懒连接，断开并注销其工具
    if let Some((sid, hub)) = state.on_demand_session.read().await.as_ref() {
        if sid == &id {
            hub.deactivate_all(state.executor.registry()).await;
        }
    }
    {
        let mut guard = state.on_demand_session.write().await;
        if guard.as_ref().map(|(sid, _)| sid == &id).unwrap_or(false) {
            *guard = None;
        }
    }

    state
        .session_store
        .delete(&id)
        .await
        .map_err(|e| e.to_string())
}

/// 搜索会话
#[tauri::command]
async fn search_sessions(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let query_lower = query.to_lowercase();
    let filtered: Vec<SessionMetadataFront> = metadata_list
        .iter()
        .filter(|m| {
            m.title
                .as_ref()
                .map(|t| t.to_lowercase().contains(&query_lower))
                .unwrap_or(false)
                || m.id.to_lowercase().contains(&query_lower)
        })
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
            parent_session_id: m.parent_session_id.clone(),
            project_folder: project_folder_of(m),
        })
        .collect();

    Ok(filtered)
}

/// 导出会话
#[tauri::command]
async fn export_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    format: String,
) -> Result<String, String> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|e| e.to_string())?;

    match format.as_str() {
        "markdown" | "md" => Ok(SessionStore::export_markdown(&data)),
        "json" => SessionStore::export_json(&data).map_err(|e| e.to_string()),
        _ => Err(format!("不支持的导出格式: {}", format)),
    }
}

/// 获取 last_session_id 文件路径
fn last_session_file_path() -> std::path::PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".sinocode")
        .join("last_session.json")
}

/// 保存 last_session_id 到文件（用于应用启动时恢复上次会话）
async fn save_last_session_id(session_id: &str) {
    let path = last_session_file_path();
    let data = serde_json::json!({ "session_id": session_id });
    if let Err(e) = tokio::fs::write(&path, data.to_string()).await {
        tracing::warn!("保存 last_session_id 失败: {}", e);
    }
}

/// 获取上次活跃会话 ID（用于应用启动时恢复）
#[tauri::command]
async fn get_last_session_id() -> Result<Option<String>, String> {
    let path = last_session_file_path();
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => {
            let data: serde_json::Value = serde_json::from_str(&content)
                .map_err(|e| format!("解析 last_session.json 失败: {}", e))?;
            Ok(data
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()))
        }
        Err(_) => Ok(None),
    }
}

/// 恢复会话
///
/// 从 SessionStore 加载会话数据，恢复消息历史到当前会话。
/// 返回恢复后的会话数据（含 tokenCount），供前端直接更新 UI 显示。
#[tauri::command]
async fn resume_session(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<serde_json::Value, String> {
    // 获取发送锁，防止与 send_message 并发导致竞态
    // R10-F10: tokio::sync::Mutex 不会 poison，try_lock 失败仅表示锁被占用
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    // v1.0.410：离开当前会话 → SessionStop hook（携带旧 sid）
    {
        let old_sid = state.current_session_id.read().await.clone();
        if old_sid.is_some() && old_sid.as_deref() != Some(session_id.as_str()) {
            spawn_lifecycle_hook(
                &state,
                sinocode_plugins::hooks::HookEvent::SessionStop,
                old_sid,
            );
        }
    }

    // 取消正在运行的 Agent，防止消息历史被覆盖
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("恢复会话前取消正在运行的 Agent");
        }
    }

    // 清除审批通道（与 stop_inference/new_session 保持一致）
    *state.approval_tx.write().await = None;
    // 清除 ask_user 用户输入通道
    *state.user_input_tx.write().await = None;

    // 切换到目标会话：清空会话文件变更记录与共享事件缓存
    if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
        callback.clear_session_changes();
        callback.clear_round_checkpoints();
        state.current_events.write().await.clear();
    }

    // R13-F14: 清理 cancel_token，避免切换会话后 stop_inference 读到陈旧 token
    *state.cancel_token.write().await = None;

    // 从存储加载会话数据
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    // 恢复消息历史（v1.0.326：剔除旧版本落盘的 session-context 信封等非聊天消息）
    let msg_count = {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        for msg in clean_chat_messages(data.messages.clone()) {
            messages.push(msg);
        }
        messages.len()
    };

    // 恢复事件历史到 current_events（用于后续对话继续时保持完整上下文）
    if let Some(ref events) = data.events {
        let mut current_events = state.current_events.write().await;
        current_events.clear();
        for evt in events {
            // 跳过 StateChanged（减少噪音），保留其他所有事件
            if !matches!(evt, AgentStreamEvent::StateChanged { .. }) {
                current_events.push(evt.clone());
            }
        }
        tracing::info!("已恢复事件历史，事件数: {}", current_events.len());
    }

    // 设置当前会话 ID 并持久化（用于应用启动时恢复）
    {
        let mut sid = state.current_session_id.write().await;
        *sid = Some(session_id.clone());
    }
    save_last_session_id(&session_id).await;

    // v1.0.410：会话恢复完成 → SessionStart hook（enum 语义含"恢复"）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::SessionStart,
        Some(session_id.clone()),
    );

    // R9-F11: 同步会话元数据到 AppState，供前端查询模型/checkpoint/分支关系
    {
        let mut meta = state.current_session_meta.write().await;
        *meta = Some(sinocode_core::session::SessionMeta {
            title: data.title.clone(),
            model: data.model.clone(),
            parent_session_id: data.parent_session_id.clone(),
            snapshot_count: data.snapshots.len(),
            snapshot_index: data.snapshot_index,
        });
    }

    // R21-FIX-004/001: 恢复 iteration_count 和 tool_call_decisions 到 AppState
    {
        *state.current_iteration_count.write().await = data.iteration_count;
        *state.current_tool_call_decisions.write().await = data.tool_call_decisions.clone();
    }

    // 计算 token 数量，用于前端恢复 Ctx 显示
    let token_count: usize = data
        .messages
        .iter()
        .map(|msg| {
            let text = msg.content.as_text();
            let mut t = sinocode_core::token_counter::TokenCounter::count_tokens(&text);
            if let Some(rc) = &msg.reasoning_content {
                t += sinocode_core::token_counter::TokenCounter::count_tokens(rc);
            }
            if let Some(calls) = &msg.tool_calls {
                for tc in calls {
                    t += sinocode_core::token_counter::TokenCounter::count_tokens(&tc.function.name);
                    t += sinocode_core::token_counter::TokenCounter::count_tokens(
                        &tc.function.arguments,
                    );
                }
            }
            t
        })
        .sum();

    tracing::info!(
        "已恢复会话，消息数: {}, token 数: {}",
        msg_count,
        token_count
    );

    // 返回完整的会话数据供前端更新 UI
    let messages = map_session_messages(&data);
    let events = data
        .events
        .as_ref()
        .map(|evs| evs.iter().map(agent_stream_event_json).collect::<Vec<_>>());

    Ok(serde_json::json!({
        "id": data.id,
        "title": data.title,
        "createdAt": data.created_at,
        "updatedAt": data.updated_at,
        "status": data.status,
        "messages": messages,
        "events": events,
        "interruptReason": data.interrupt_reason,
        "tokenCount": token_count,
        "iterationCount": data.iteration_count,
        "toolCallDecisions": data.tool_call_decisions,
    }))
}

/// R21-FIX-001/004: 保存工具调用决策状态（accept/reject）和迭代计数到当前会话
/// 前端在用户点击"接受"或"拒绝"后调用，确保持久化到 session 文件
#[tauri::command]
async fn save_tool_call_decisions(
    state: tauri::State<'_, Arc<AppState>>,
    tool_call_decisions: std::collections::HashMap<String, String>,
    iteration_count: Option<usize>,
) -> Result<(), String> {
    // 更新运行时状态
    {
        let mut decisions = state.current_tool_call_decisions.write().await;
        *decisions = tool_call_decisions.clone();
    }
    if let Some(iter) = iteration_count {
        *state.current_iteration_count.write().await = iter;
    }

    // 持久化到会话文件
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .ok_or_else(|| "无当前会话".to_string())?;

    let mut data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    data.tool_call_decisions = tool_call_decisions;
    if let Some(iter) = iteration_count {
        data.iteration_count = iter;
    }

    state
        .session_store
        .save_data(&data)
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    Ok(())
}

/// 创建新会话
#[tauri::command]
async fn new_session(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    tracing::debug!("创建新会话");
    // 获取发送锁，防止与 send_message 并发导致竞态
    // R10-F10: tokio::sync::Mutex 不会 poison，try_lock 失败仅表示锁被占用
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    // v1.0.410：旧会话结束 → SessionStop hook（在 abort 前触发，携带旧 sid）
    {
        let old_sid = state.current_session_id.read().await.clone();
        if old_sid.is_some() {
            spawn_lifecycle_hook(
                &state,
                sinocode_plugins::hooks::HookEvent::SessionStop,
                old_sid,
            );
        }
    }

    // 取消正在运行的 Agent，防止消息历史被覆盖
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("创建新会话前取消正在运行的 Agent");
        }
    }

    // 清空当前消息
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
    }

    // 生成新会话 ID
    let session_id = sinocode_core::generate_session_id(None);
    {
        let mut sid = state.current_session_id.write().await;
        *sid = Some(session_id.clone());
    }

    // 清除审批通道
    {
        let mut tx = state.approval_tx.write().await;
        *tx = None;
    }
    // 清除 ask_user 用户输入通道
    {
        let mut tx = state.user_input_tx.write().await;
        *tx = None;
    }

    // 清空本次会话的文件变更记录（新会话开始）
    if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
        callback.clear_session_changes();
        callback.clear_round_checkpoints();
        // 同时清空共享事件缓存，避免串到新会话
        state.current_events.write().await.clear();
    }

    // R13-F14: 清理 cancel_token，与 load_session 保持一致
    *state.cancel_token.write().await = None;

    // 保存为新会话 ID，确保应用重启后能恢复到此会话
    save_last_session_id(&session_id).await;

    // v1.0.410：新会话已创建 → SessionStart hook
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::SessionStart,
        Some(session_id.clone()),
    );

    tracing::info!("创建新会话: {}", session_id);
    Ok(session_id)
}

/// 从源会话数据生成分支数据（纯数据变换，便于单元测试）
///
/// 创建一个新的 SessionData，保留源会话的标题/配置/消息历史，
/// 但重置 ID、时间戳、状态、快照、事件，并设置 parent_session_id 指向源会话。
pub(crate) fn branch_session_data(
    source: &sinocode_core::session_store::SessionData,
    source_id: &str,
) -> sinocode_core::session_store::SessionData {
    let new_id = sinocode_core::generate_session_id(None);
    let now = chrono::Utc::now();
    sinocode_core::session_store::SessionData {
        id: new_id,
        title: source.title.clone(),
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::New,
        config: source.config.clone(),
        messages: source.messages.clone(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: Some(source_id.to_string()),
        agent_loop_state: None,
        model: source.model.clone(),
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: source.iteration_count,
        tool_call_decisions: source.tool_call_decisions.clone(),
        rewind_undo_snapshot: source.rewind_undo_snapshot.clone(),
        // v1.0.438：分支会话继承源会话的项目归属（分支必在同一项目下产生）
        project_root: source.project_root.clone(),
    }
}

/// 从现有会话创建分支
///
/// 加载源会话数据，创建一个新的会话副本（新 ID + parent_session_id 指向源会话），
/// 保留完整的消息历史但重置状态为 New。原会话不受影响。
#[tauri::command]
async fn branch_session(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<String, String> {
    tracing::debug!("分支会话: {}", session_id);
    // 获取发送锁，防止与 send_message 并发导致竞态
    // R10-F10: tokio::sync::Mutex 不会 poison，try_lock 失败仅表示锁被占用
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    // 取消正在运行的 Agent，防止消息历史被覆盖
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("分支会话前取消正在运行的 Agent");
        }
    }

    // 加载源会话数据
    let source_data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载源会话失败: {}", e))?;

    // 创建分支会话数据
    let branched_data = branch_session_data(&source_data, &session_id);
    let new_id = branched_data.id.clone();

    // 保存分支会话
    state
        .session_store
        .save_data(&branched_data)
        .await
        .map_err(|e| format!("保存分支会话失败: {}", e))?;

    tracing::info!("创建会话分支: {} -> {}", session_id, new_id);
    Ok(new_id)
}

// =============================================================================
// Tauri Commands - 工具
// =============================================================================

/// 列出工具
#[tauri::command]
fn list_tools(state: tauri::State<'_, Arc<AppState>>) -> Vec<ToolInfo> {
    state
        .executor
        .registry()
        .all()
        .iter()
        .map(|tool| ToolInfo {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.parameters.clone(),
            risk_level: format!("{:?}", tool.risk_level),
            category: format!("{:?}", tool.category),
            permission_policy: format!("{:?}", tool.permission_policy),
        })
        .collect()
}

/// 列出可用工具（带权限策略信息）
#[tauri::command]
async fn list_available_tools(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ToolInfo>, String> {
    let registry = state.executor.registry();
    let tools: Vec<ToolInfo> = registry
        .all()
        .iter()
        .map(|t| ToolInfo {
            name: t.name.clone(),
            description: t.description.clone(),
            parameters: t.parameters.clone(),
            risk_level: format!("{:?}", t.risk_level),
            category: format!("{:?}", t.category),
            permission_policy: format!("{:?}", t.permission_policy),
        })
        .collect();
    Ok(tools)
}

/// 将工具调用映射为沙箱操作请求（用于审计日志和权限检查）
///
/// 根据工具名和参数推断操作类型和风险等级：
/// - 读类工具（read_file/search_files/list_files 等）→ FileRead, Low
/// - 写类工具（write_file/edit_file/notebook_edit 等）→ FileWrite, Medium
/// - 删除类工具（delete_file）→ FileDelete, High
/// - 命令类工具（run_command/bash/shell）→ CommandExecute, High
/// - MCP 工具 → CommandExecute, Medium（无法预知副作用）
/// - 其他 → CommandExecute, Medium
fn map_tool_to_operation(tool_name: &str, args: &serde_json::Value) -> OperationRequest {
    let target = args
        .get("file_path")
        .or_else(|| args.get("path"))
        .or_else(|| args.get("command"))
        .or_else(|| args.get("pattern"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (operation, risk_level) = match tool_name {
        // 读类工具
        "read_file" | "search_files" | "search_content" | "list_files" | "list_directory"
        | "glob" | "grep" | "find" | "view_file" | "cat" | "head" | "tail" => {
            (OperationType::FileRead, RiskLevel::Low)
        }
        // 写类工具
        "write_file" | "edit_file" | "notebook_edit" | "create_file" | "append_file"
        | "move_file" | "copy_file" | "rename_file" | "mkdir" | "mkdir_p" => {
            (OperationType::FileWrite, RiskLevel::Medium)
        }
        // 删除类工具
        "delete_file" | "remove" | "rmdir" => (OperationType::FileDelete, RiskLevel::High),
        // 命令类工具
        "run_command" | "bash" | "shell" | "execute" | "exec" => {
            (OperationType::CommandExecute, RiskLevel::High)
        }
        // MCP 工具：无法预知副作用，默认 Medium
        _ if tool_name.starts_with("mcp__") => (OperationType::CommandExecute, RiskLevel::Medium),
        // 其他工具
        _ => (OperationType::CommandExecute, RiskLevel::Medium),
    };

    OperationRequest::new(operation, target, risk_level)
}

/// 执行工具
#[tauri::command]
async fn execute_tool(
    state: tauri::State<'_, Arc<AppState>>,
    request: ExecuteToolRequest,
) -> Result<ExecuteToolResponse, String> {
    // R15-F4: AgentMode 工具白名单强制检查
    // Plan/Review/Compose 模式下，只允许白名单内的工具执行
    {
        let mode_state = state.mode_state.read().await;
        let current_mode = mode_state.current;
        if !current_mode.is_tool_allowed(&request.tool_name) {
            return Err(format!(
                "当前模式 {:?} 不允许执行工具 '{}'（仅允许: {:?}）",
                current_mode,
                request.tool_name,
                current_mode.tool_whitelist()
            ));
        }
    }

    // A2/A6: 执行前权限预检查 + 审计日志
    // 1. 执行器层面的权限预检查（危险命令、路径安全、受保护文件、Plan Mode 等）
    //    与 AgentLoop 保持一致（agent.rs:5742），避免 GUI 直接执行绕过安全检查
    if let Some(reason) = state
        .executor
        .check_permission(&request.tool_name, &request.arguments)
    {
        // 记录被拒绝的审计日志
        let op_request = map_tool_to_operation(&request.tool_name, &request.arguments);
        let mut guard = state.sandbox_guard.write().await;
        let _ = guard.guard_operation(op_request).await; // 审计日志记录（即使被拒绝也记录）
        return Err(format!("权限拒绝: {}", reason));
    }

    // 2. 沙箱守卫审计日志（记录允许的操作）
    {
        let op_request = map_tool_to_operation(&request.tool_name, &request.arguments);
        let mut guard = state.sandbox_guard.write().await;
        if let Err(e) = guard.guard_operation(op_request).await {
            return Err(format!("沙箱安全检查失败: {}", e));
        }
    }

    // 审计日志：GUI 直接执行工具不经过 agent run 结束时的统一 flush，
    // 这里立即落盘，避免用户随后关闭窗口时低风险条目随内存一起丢失。
    if let Err(e) = state.sandbox_guard.read().await.flush_audit().await {
        tracing::warn!("GUI 直接执行工具：审计日志落盘失败: {}", e);
    }

    let result = state
        .executor
        .execute(&request.tool_name, &request.arguments)
        .await
        .map_err(|e| e.to_string())?;

    let content = result.content.unwrap_or_default();
    let result_value = serde_json::from_str::<serde_json::Value>(&content)
        .unwrap_or(serde_json::Value::String(content));

    Ok(ExecuteToolResponse {
        result: result_value,
        success: result.success,
    })
}

// =============================================================================
// Tauri Commands - 审批
// =============================================================================

/// 提交审批决定
///
/// 当 Agent 遇到需要审批的操作时，前端通过此命令提交审批结果。
#[tauri::command]
async fn submit_approval(
    state: tauri::State<'_, Arc<AppState>>,
    approved: bool,
    reason: Option<String>,
    approve_all: Option<bool>,
    path_pattern: Option<String>,
) -> Result<(), String> {
    // 用读锁 clone Sender，立即释放锁，避免持锁跨 await 阻塞 stop_inference/send_message
    // clone 而非 take：保留 Sender 在 state 中，使同一会话内的后续审批仍可使用
    let tx = {
        let tx_guard = state.approval_tx.read().await;
        tx_guard.as_ref().cloned()
    };
    if let Some(tx) = tx {
        let decision = if approved {
            // v1.0.437：优先使用用户确认的路径模式（粒度更准）。
            // 用户在弹窗里输入了具体路径 → 只放行该路径，而非整个工具。
            if let Some(p) = path_pattern
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                ApprovalDecision::ApprovedWithPath { path_pattern: p }
            } else if approve_all.unwrap_or(false) {
                ApprovalDecision::ApprovedAll
            } else {
                ApprovalDecision::Approved
            }
        } else {
            ApprovalDecision::Rejected {
                reason: reason.unwrap_or_else(|| "用户拒绝操作".to_string()),
            }
        };
        tx.send(decision)
            .await
            .map_err(|e| format!("发送审批决定失败: {}", e))?;
        Ok(())
    } else {
        Err("当前没有等待审批的操作".to_string())
    }
}

/// 获取全量"始终允许"信任命令（跨所有项目）
///
/// 供安全/沙箱设置页的"已信任命令列表"展示。直接读取
/// `~/.sinocode/approval_rules.json`，涵盖设置页入口所在项目之外的历史信任项。
#[tauri::command]
async fn get_approval_rules(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<sinocode_sandbox::permission::PersistentApprovalRule>, String> {
    let rules = state
        .sandbox_guard
        .read()
        .await
        .permissions()
        .list_all_persistent_rules();
    Ok(rules)
}

/// 移除一条"始终允许"信任命令（跨所有项目），供设置页管理
#[tauri::command]
async fn remove_approval_rule(
    state: tauri::State<'_, Arc<AppState>>,
    pattern: String,
) -> Result<bool, String> {
    let mut guard = state.sandbox_guard.write().await;
    Ok(guard.permissions_mut().remove_persistent_rule_all(&pattern))
}

/// 提交 ask_user 用户回答
///
/// 当 Agent 调用 ask_user 工具暂停等待输入时，前端通过此命令提交用户回答，
/// Agent 收到后注入 user 消息并继续执行。
///
/// `answer` 支持标量字符串或结构化对象（携带 `submission_schema` 的提问，
/// 前端回填字段化对象，Agent 拿到结构化答案）。底层用户输入通道保持 `String`，
/// 对象以紧凑 JSON 序列化后注入，供模型解析。
#[tauri::command]
async fn submit_user_input(
    state: tauri::State<'_, Arc<AppState>>,
    answer: serde_json::Value,
) -> Result<(), String> {
    // 标量字符串直接用；对象/数组序列化为紧凑 JSON，实现结构化回填
    let answer_text = match &answer {
        serde_json::Value::String(s) => s.trim().to_string(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
    };
    if answer_text.is_empty() {
        return Err("回答内容为空".to_string());
    }
    // 用读锁 clone Sender，立即释放锁，避免持锁跨 await 阻塞 stop_inference/send_message
    // clone 而非 take：保留 Sender 在 state 中，使同一会话内的后续 ask_user 仍可使用
    let tx = {
        let tx_guard = state.user_input_tx.read().await;
        tx_guard.as_ref().cloned()
    };
    if let Some(tx) = tx {
        tx.send(answer_text)
            .await
            .map_err(|e| format!("发送用户回答失败: {}", e))?;
        Ok(())
    } else {
        Err("当前没有等待用户输入的操作".to_string())
    }
}

// =============================================================================
// QueuedMessages: Agent 运行中发送补充消息（steering）
// =============================================================================

/// 将用户补充消息排入 Agent 运行时消息队列（QueuedMessages steering）。
///
/// 与 `send_message`（立即打断并新起一轮）不同，本命令把消息写入
/// `soft_interrupt` 队列，Agent 会在迭代边界 / 工具后安全点消费并注入，
/// 使模型在下一轮推理中看到并回应——支持 Agent 运行中连续发送多条消息。
///
/// # 参数
/// - `session_id`: 目标会话 ID；为空时回退到当前全局会话。
/// - `content`: 补充消息文本。
/// - `urgent`: 是否紧急（紧急会跳过剩余待执行工具并提前注入），默认 false。
///
/// # 返回
/// 入队后该会话当前待处理的补充消息条数。
#[tauri::command]
async fn queue_user_steer(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    session_id: String,
    content: String,
    urgent: Option<bool>,
) -> Result<usize, String> {
    let content = content.trim().to_string();
    if content.is_empty() {
        return Err("补充消息内容为空".to_string());
    }
    // R-插话-002（根因2）：key 归一化。
    // 前端 activeSessionId 初始占位值为 "default"，插话曾以 "default" 入队并持久化为
    // soft-interrupts/default.json，而 Agent 用真实 session_id 取队列 → 永远取不到。
    // 现将占位/空 sid 一律归一到 AppState.current_session_id（真实 id）。
    let current = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_default();
    let sid = if session_id.is_empty() || session_id == "default" {
        current
    } else {
        session_id
    };
    if sid.is_empty() {
        return Err("当前没有运行中的会话".to_string());
    }

    sinocode_core::soft_interrupt::queue_soft_interrupt(
        &sid,
        content,
        urgent.unwrap_or(false),
        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
    );
    let count = sinocode_core::soft_interrupt::pending_count(&sid);

    let _ = app_handle.emit(
        "steer-queued",
        serde_json::json!({ "session_id": sid, "count": count }),
    );
    tracing::info!(
        "QueuedMessages: 补充消息已入队 queue_user_steer session={} count={}",
        sid,
        count
    );
    Ok(count)
}

// =============================================================================
// Tauri Commands - 手动上下文压缩
// =============================================================================

/// 手动上下文压缩（/compact 命令 + 前端压缩按钮）
///
/// 统一走 `step_compact` 同一压缩路径：
/// - 若 Agent 正在运行：入队一个 `ManualCompact` 软中断（urgent），由运行中的 Agent
///   在下一个安全点（工具执行后/迭代边界）取出并调用 `step_compact_with`；
/// - 若 Agent 空闲：直接调用 `ContextManager::compact_conversation_direct`
///   （复用 `compact_with_llm` 压缩引擎）压缩当前会话消息。
///
/// `directives` 为可选的用户自定义压缩指令（如 `/compact 专注于保留 todo 列表`）。
#[tauri::command]
async fn compress_context(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    directives: Option<String>,
    session_id: Option<String>,
) -> Result<String, String> {
    let directives = directives.unwrap_or_default().trim().to_string();
    let provided = session_id.unwrap_or_default();
    let current = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_default();
    // R-插话-002：占位 "default" 与空值一律归一到真实会话 id（与 queue_user_steer 同规则），
    // 否则运行中 /compact 入队的 ManualCompact 会写到 default.json、运行中的 Agent 取不到。
    let sid = if provided.is_empty() || provided == "default" {
        current
    } else {
        provided
    };
    if sid.is_empty() {
        return Err("当前没有活跃会话，无法执行压缩".to_string());
    }

    // 运行中的 Agent：入队 ManualCompact 软中断，交由 step_compact 处理
    let running = {
        let h = state.agent_handle.read().await;
        h.as_ref()
            .map(|h| !h.inner().is_finished())
            .unwrap_or(false)
    };
    if running {
        sinocode_core::soft_interrupt::queue_manual_compact(&sid, &directives);
        let _ = app_handle.emit(
            "compact-requested",
            serde_json::json!({ "session_id": sid, "mode": "queued" }),
        );
        tracing::info!(
            "compress_context: 已入队手动压缩 (session={}, directives={}字)",
            sid,
            directives.chars().count()
        );
        return Ok("queued".to_string());
    }

    // 空闲态：直接压缩当前会话消息
    let provider = state
        .get_default_provider()
        .await
        .ok_or_else(|| "未配置任何模型提供商，请在设置中配置并测试通过一个提供商".to_string())?;
    let before;
    let after;
    let summary = {
        let mut msgs = state.current_messages.write().await;
        before = msgs.len();
        let result = sinocode_core::context::ContextManager::compact_conversation_direct(
            &mut msgs,
            provider.as_ref(),
            &directives,
        )
        .await
        .map_err(|e| format!("手动压缩失败: {}", e))?;
        after = msgs.len();
        result
    };

    // 更新合并后快照并持久化会话
    {
        let mut ctx_guard = state.context_snapshot.write().await;
        if let Some(ref mut cs) = *ctx_guard {
            cs.compacted_summary = summary.clone();
            cs.compaction_count = cs.compaction_count.saturating_add(1);
        } else {
            *ctx_guard = Some(sinocode_core::context::ContextSnapshot {
                compacted_summary: summary.clone(),
                compaction_count: 1,
                ..Default::default()
            });
        }
    }
    persist_session_snapshot(
        state.session_store.clone(),
        &sid,
        state.current_messages.clone(),
        state.current_events.clone(),
        sinocode_core::session::SessionStatus::Completed,
        None,
        Some(state.context_snapshot.clone()),
        *state.current_iteration_count.read().await,
        state.current_tool_call_decisions.read().await.clone(),
        None,
        // v1.0.438：记录项目归属，供对话历史隔离
        Some(sinocode_core::session_store::normalize_project_root(
            &get_project_root(&state).await,
        )),
    )
    .await;

    let _ = app_handle.emit(
        "agent-event",
        serde_json::json!({
            "session_id": sid,
            "event_type": "compaction",
            "data": {
                "messages_before": before,
                "messages_after": after,
                "summary": summary,
                "content": summary,
            }
        }),
    );
    tracing::info!(
        "compress_context: 空闲态直接压缩完成 {} -> {} (session={})",
        before,
        after,
        sid
    );
    Ok("compacted".to_string())
}

// =============================================================================
// Tauri Commands - 扩展思考
// =============================================================================

/// 设置思考级别
#[tauri::command]
async fn set_effort_level(
    state: tauri::State<'_, Arc<AppState>>,
    level: String,
) -> Result<String, String> {
    let effort = match level.to_lowercase().as_str() {
        "none" | "off" | "no" => EffortLevel::None,
        "low" => EffortLevel::Low,
        "medium" | "med" => EffortLevel::Medium,
        "high" => EffortLevel::High,
        "xhigh" | "x-high" | "x_high" | "extreme" => EffortLevel::XHigh,
        _ => {
            return Err(format!(
                "未知思考级别: {}。可选: none, low, medium, high, xhigh",
                level
            ))
        }
    };

    let mut current = state.effort_level.write().await;
    *current = effort.clone();
    drop(current);

    // v1.0.410：状态栏切换同步落盘到设置，避免重启丢失、与设置页分叉。
    // 锁顺序 config → effort 在 set_config 中存在，故此处先释放 effort 锁再取 config。
    {
        let mut config = state.config.write().await;
        config.agent.extended_thinking.effort_level = effort.clone();
        config.agent.extended_thinking.enabled = effort != EffortLevel::None;
        config.agent.extended_thinking.budget_tokens = Some(
            sinocode_models::types::ExtendedThinkingConfig::default_budget_for_level(&effort),
        );
        if let Err(e) = config.save() {
            tracing::warn!("状态栏思考级别持久化失败: {}", e);
        }
    }

    Ok(format!("{:?}", effort))
}

/// R15-F5: 获取当前思考级别（配套 set_effort_level，支持前端回显）
#[tauri::command]
async fn get_effort_level(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let current = state.effort_level.read().await;
    Ok(format!("{:?}", *current))
}

// =============================================================================
// 插件管理辅助函数
// =============================================================================

/// 获取当前项目根目录（**项目切换的权威来源**）
///
/// # 为什么读 `state.project_root` 而不是 `config.general.project_root`
///
/// 此前本函数读 `config.general.project_root`，但那**不是**权威值：
///
/// - `state.project_root` 在 `set_config("project_root")`（切项目）与
///   `init_second_instance`（启动）两处写入，是 executor / agent 实际使用的工作目录；
/// - `config.general.project_root` 只在 `set_config("project_root")` 里写，
///   且是**持久化**字段 —— 它记着「上一次成功打开的项目」。
///
/// 二者会分叉的典型场景（v1.0.426 实测）：
/// 用户切到 `E:\develop\csip-php` 干活，会话正常；但 `config.general.project_root`
/// 仍停留在 `E:\develop\daka`。此时 Editor 收到工具的
/// `tool_call_finished` 事件后调 `read_file` 回读改动内容做diff 预览，
/// 却拿 `daka` 当根去校验 `csip-php` 下的文件 → 必然报
/// 「路径逃逸了项目根目录（安全限制）」。
///
/// 该报错**与权限无关**（用户即便把权限设为「全权」也照样出现），
/// 因为它压根不是权限判定，而是「用错了根目录」的安全校验。
///
/// 现在统一以 `state.project_root` 为准：它才是工具真正能访问的根。
async fn get_project_root(state: &AppState) -> String {
    let root = state.project_root.read().await.clone();
    // 空/占位值（未打开项目）时退回 config，最后兜底 "." 保持既有语义
    if !root.is_empty() && root != "." && root != "./" {
        return root;
    }
    state
        .config
        .read()
        .await
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string())
}

/// 将前端传入的文件路径规范化为相对 project_root 的正斜杠路径，
/// 与 session_changes 记录（extract_affected_files 规范化）的 key 对齐。
/// 兼容绝对路径 / 反斜杠，避免 remove/find 因路径格式不一致而失败。
fn normalize_session_change_path(file_path: &str, project_root: &str) -> String {
    let p = std::path::Path::new(file_path);
    if p.is_absolute() {
        p.strip_prefix(project_root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    } else {
        file_path.replace('\\', "/")
    }
}

/// 校验路径在项目根目录内，防止路径遍历和符号链接逃逸
///
/// 返回 canonicalized 后的绝对路径。若路径不在项目根目录内则返回 Err。
/// `must_exist`: true=路径必须存在（读/删除），false=允许不存在（写入/创建）
async fn validate_path_within_root(
    path: &str,
    project_root: &str,
    must_exist: bool,
) -> Result<std::path::PathBuf, String> {
    let root_canonical = tokio::fs::canonicalize(project_root)
        .await
        .map_err(|e| format!("无法解析项目根目录: {}", e))?;

    let target = std::path::Path::new(path);

    // 拒绝包含 .. 组件的路径（防路径遍历）
    for component in target.components() {
        if let std::path::Component::ParentDir = component {
            return Err(format!("路径包含 '..' 组件，疑似路径遍历: {}", path));
        }
    }

    // 绝对路径：canonicalize 后检查是否在项目根目录内
    if target.is_absolute() {
        if must_exist {
            let target_canonical = tokio::fs::canonicalize(target)
                .await
                .map_err(|e| format!("路径不存在或无法访问: {}", e))?;
            if !target_canonical.starts_with(&root_canonical) {
                return Err(format!("路径 '{}' 逃逸了项目根目录（安全限制）", path));
            }
            Ok(target_canonical)
        } else {
            // 写入操作：canonicalize 父目录
            let parent = target.parent().unwrap_or(&root_canonical);
            let parent_canonical = tokio::fs::canonicalize(parent)
                .await
                .map_err(|e| format!("父目录不存在或无法访问: {}", e))?;
            if !parent_canonical.starts_with(&root_canonical) {
                return Err(format!(
                    "路径 '{}' 的父目录逃逸了项目根目录（安全限制）",
                    path
                ));
            }
            Ok(parent_canonical.join(
                target
                    .file_name()
                    .ok_or_else(|| format!("无效的文件名: {}", path))?,
            ))
        }
    } else {
        // 相对路径：基于 project_root 解析
        let target_abs = root_canonical.join(target);

        if must_exist {
            let target_canonical = tokio::fs::canonicalize(&target_abs)
                .await
                .map_err(|e| format!("路径不存在或无法访问: {}", e))?;
            if !target_canonical.starts_with(&root_canonical) {
                return Err(format!("路径 '{}' 逃逸了项目根目录（安全限制）", path));
            }
            Ok(target_canonical)
        } else {
            let parent = target_abs.parent().unwrap_or(&root_canonical);
            let parent_canonical = tokio::fs::canonicalize(parent)
                .await
                .map_err(|e| format!("父目录不存在或无法访问: {}", e))?;
            if !parent_canonical.starts_with(&root_canonical) {
                return Err(format!(
                    "路径 '{}' 的父目录逃逸了项目根目录（安全限制）",
                    path
                ));
            }
            Ok(parent_canonical.join(
                target_abs
                    .file_name()
                    .ok_or_else(|| format!("无效的文件名: {}", path))?,
            ))
        }
    }
}

/// 插件配置目录
fn plugin_configs_dir(project_root: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(project_root)
        .join(".sinocode")
        .join("plugin_configs")
}

/// 插件配置文件路径
fn plugin_config_path(project_root: &str, name: &str) -> std::path::PathBuf {
    let safe_name = name.replace(['/', '\\'], "_");
    plugin_configs_dir(project_root).join(format!("{safe_name}.json"))
}

/// 重新加载插件运行时，重建 PluginRuntime。
///
/// R-v1.0.385 致命修复：`project_root` 必须由调用方显式传入，不能在本函数内
/// `get_project_root(&*state).await` 去读 `state.config`——本函数会在
/// `set_config("project_root")` 持有 `state.config` **写锁期间**被调用
/// （见 set_config 的 project_root 分支），tokio::RwLock 不可重入，
/// 同任务持写再读会永久自锁：表现为打开任何项目都卡死，随后 list_files
/// 等待配置读锁被无限阻塞，资源管理器永远显示"空目录"。
async fn reload_plugin_runtime(state: &AppState, project_root: &str) -> Result<(), String> {
    let project_root = std::path::PathBuf::from(project_root);
    let new_runtime = PluginRuntime::new(project_root.clone())
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("插件运行时重新加载失败，使用空实例: {}", e);
            PluginRuntime::empty(project_root.clone())
        });
    *state.plugin_runtime.write().await = new_runtime;

    // 插件内容变更后调和其声明的 MCP 服务器（非按需连接 / 按需表更新）
    reconcile_plugin_mcp(state, &project_root.to_string_lossy()).await;
    Ok(())
}

/// 调和已安装插件包声明的 MCP 服务器：
/// - 非按需：自动连接新增、断开移除（用户 MCP Tab 同名配置优先）；
/// - 按需：更新会话 Hub 的懒连接表，并注销从表中消失的已激活服务器。
///
/// 失败只 warn 不阻断（插件 MCP 永远不应阻塞宿主主流程）。
async fn reconcile_plugin_mcp(state: &AppState, project_root: &str) {
    let user_names: std::collections::HashSet<String> = load_mcp_configs()
        .await
        .iter()
        .map(|c| c.name.clone())
        .collect();

    let new_table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
        std::path::Path::new(project_root),
        &user_names,
        state.executor.registry(),
        &state.mcp_clients,
    )
    .await;

    let old_names: std::collections::HashSet<String> = state
        .on_demand_table
        .read()
        .await
        .values()
        .flatten()
        .map(|(n, _)| n.clone())
        .collect();
    let new_names: std::collections::HashSet<String> = new_table
        .values()
        .flatten()
        .map(|(n, _)| n.clone())
        .collect();
    let removed: Vec<String> = old_names.difference(&new_names).cloned().collect();

    if let Some((_, hub)) = state.on_demand_session.read().await.as_ref() {
        for name in &removed {
            hub.deactivate_server(name, state.executor.registry()).await;
        }
        hub.set_table(new_table.clone()).await;
    }
    *state.on_demand_table.write().await = new_table;
}

/// 查找插件目录
async fn find_plugin_dir(project_root: &str, name: &str) -> Option<std::path::PathBuf> {
    // 防止路径遍历攻击：拒绝包含路径分隔符或 ".." 的名称
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        tracing::warn!("拒绝查找包含路径分隔符或 '..' 的插件名: {}", name);
        return None;
    }
    let search_name = name.strip_prefix('/').unwrap_or(name);

    // 先搜索项目级目录
    for base in [".sinocode", ".claude"] {
        let base_dir = std::path::PathBuf::from(project_root).join(base);
        if !base_dir.exists() {
            continue;
        }
        let plugins_dir = base_dir.join("plugins");
        if plugins_dir.join(search_name).is_dir() {
            return Some(plugins_dir.join(search_name));
        }
        // 也搜索 Skills/Commands/Subagents 目录
        for sub in ["skills", "commands", "subagents"] {
            let candidate = base_dir.join(sub).join(search_name);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }

    // 再搜索用户级目录（~/.sinocode/{plugins,skills}/ 和 ~/.claude/{plugins,skills}/）
    if let Some(home) = dirs::home_dir() {
        for base in [".sinocode", ".claude"] {
            for sub in ["plugins", "skills"] {
                let candidate = home.join(base).join(sub).join(search_name);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

// =============================================================================
// Tauri Commands - 插件
// =============================================================================

/// 列出插件
#[tauri::command]
async fn list_plugins(state: tauri::State<'_, Arc<AppState>>) -> Result<Vec<PluginInfo>, String> {
    let disabled = sinocode_plugins::compat::load_disabled_plugins().await;
    let disabled_set: std::collections::HashSet<String> = disabled.into_iter().collect();

    let runtime = state.plugin_runtime.read().await;
    let plugins_info: Vec<PluginInfo> = runtime
        .list_commands()
        .iter()
        .map(|(name, desc)| {
            let plugin_name = format!("/{}", name);
            let enabled = !disabled_set.contains(&plugin_name);
            PluginInfo {
                name: plugin_name,
                description: desc.to_string(),
                enabled,
                category: "command".to_string(),
                source: "local".to_string(),
                version: "1.0.0".to_string(),
            }
        })
        .chain(runtime.list_subagents().iter().map(|(name, desc)| {
            let enabled = !disabled_set.contains(*name);
            PluginInfo {
                name: name.to_string(),
                description: desc.to_string(),
                enabled,
                category: "subagent".to_string(),
                source: "local".to_string(),
                version: "1.0.0".to_string(),
            }
        }))
        .chain(runtime.list_skill_metadata().into_iter().map(|skill| {
            let plugin_name = skill.name.clone();
            let enabled = !disabled_set.contains(&plugin_name);
            PluginInfo {
                name: plugin_name,
                description: skill.description.clone(),
                enabled,
                category: "skill".to_string(),
                source: "local".to_string(),
                version: "1.0.0".to_string(),
            }
        }))
        .collect();

    Ok(plugins_info)
}

/// 列出已安装技能（R-FIX-2026-10-12：供输入框 @技能 引用补全）
///
/// 返回插件运行时加载的全部技能元数据（用户级/项目级 skills/ 与已安装插件包内
/// skills/），按名称排序（`list_skill_metadata` 已排序，保证提示确定性）。
#[tauri::command]
async fn list_installed_skills(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SkillBrief>, String> {
    let runtime = state.plugin_runtime.read().await;
    Ok(runtime
        .list_skill_metadata()
        .into_iter()
        .map(|s| SkillBrief {
            name: s.name.clone(),
            description: s.description.clone(),
        })
        .collect())
}

/// 搜索 Skills（带 5 分钟缓存）
///
/// 搜索策略：名称匹配 > 触发词匹配 > 标签匹配 > 描述关键词匹配。
/// 结果按匹配优先级排序，缓存 5 分钟。
#[tauri::command]
async fn search_skills(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<SkillSearchResult>, String> {
    let query_lower = query.to_lowercase();
    if query_lower.is_empty() {
        return Ok(Vec::new());
    }

    // 1. 检查缓存（TTL 5 分钟）
    {
        let cache = state.skill_search_cache.read().await;
        if let Some((timestamp, results)) = cache.get(&query_lower) {
            if timestamp.elapsed() < std::time::Duration::from_secs(300) {
                return Ok(results.clone());
            }
        }
    }

    // 2. 搜索 Skills
    let runtime = state.plugin_runtime.read().await;
    let metadata_list = runtime.list_skill_metadata();

    let mut results: Vec<SkillSearchResult> = Vec::new();
    let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 名称匹配（最高优先级）
    for meta in &metadata_list {
        if meta.name.to_lowercase().contains(&query_lower) && seen_names.insert(meta.name.clone()) {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "name".to_string(),
            });
        }
    }

    // 触发词匹配
    for meta in &metadata_list {
        if meta
            .triggers
            .iter()
            .any(|t| t.to_lowercase().contains(&query_lower))
            && seen_names.insert(meta.name.clone())
        {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "trigger".to_string(),
            });
        }
    }

    // 标签匹配
    for meta in &metadata_list {
        if meta
            .tags
            .iter()
            .any(|t| t.to_lowercase().contains(&query_lower))
            && seen_names.insert(meta.name.clone())
        {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "tag".to_string(),
            });
        }
    }

    // 描述关键词匹配
    for meta in &metadata_list {
        let desc_lower = meta.description.to_lowercase();
        if query_lower
            .split_whitespace()
            .all(|kw| desc_lower.contains(kw))
            && seen_names.insert(meta.name.clone())
        {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "description".to_string(),
            });
        }
    }

    // 3. 写入缓存（R8.3f: 添加容量限制，超过 256 条时淘汰最旧条目）
    {
        let mut cache = state.skill_search_cache.write().await;
        // 惰性淘汰：先移除已过期条目
        let now = std::time::Instant::now();
        cache.retain(|_, (ts, _)| now.duration_since(*ts).as_secs() < 300);
        // 容量限制：超过 256 条时淘汰最旧的条目
        if cache.len() >= 256 {
            let mut entries: Vec<_> = cache.iter().map(|(k, (ts, _))| (k.clone(), *ts)).collect();
            entries.sort_by_key(|(_, ts)| *ts);
            let to_remove = entries.len().saturating_sub(255);
            for (k, _) in entries.into_iter().take(to_remove) {
                cache.remove(&k);
            }
        }
        cache.insert(query_lower, (now, results.clone()));
    }

    Ok(results)
}

/// 切换插件启用状态
///
/// 将插件名称加入或移出 `~/.sinocode/disabled_plugins.json` 的 disabled 列表，
/// 并重新加载插件运行时使变更生效。与 CLI 的 enable/disable 共享同一持久化。
#[tauri::command]
async fn toggle_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    enabled: bool,
) -> Result<(), String> {
    let mut disabled = sinocode_plugins::compat::load_disabled_plugins().await;

    if enabled {
        disabled.retain(|n| n != &name);
    } else if !disabled.contains(&name) {
        disabled.push(name.clone());
    }

    sinocode_plugins::compat::save_disabled_plugins(&disabled)
        .await
        .map_err(|e| format!("保存禁用状态失败: {e}"))?;
    let reload_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &reload_root).await?;
    tracing::info!("插件 {} 已 {}", name, if enabled { "启用" } else { "禁用" });
    Ok(())
}

/// 安装插件/技能
///
/// 支持三种安装方式：
/// 1. 本地目录路径：直接复制到 `.sinocode/skills/<name>/`
/// 2. Git URL（https:// 或 git@）：git clone 后复制 SKILL.md 所在目录
/// 3. 市场引用（<skill>@<marketplace>）：从市场拉取并安装
#[tauri::command]
async fn install_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    source: String,
    scope: Option<String>,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let scope = scope.unwrap_or_else(|| "user".to_string());
    let source_trimmed = source.trim();
    let project_path = std::path::Path::new(&project_root);

    let entry = if source_trimmed.starts_with("https://") || source_trimmed.starts_with("git@") {
        // Git URL 安装
        let client = sinocode_plugins::MarketplaceClient::new();
        if !sinocode_plugins::MarketplaceClient::check_git_available() {
            return Err("系统未安装 git，无法从 Git URL 安装".to_string());
        }
        client
            .install_from_git(source_trimmed, &scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?
    } else if source_trimmed.contains('@') && !source_trimmed.contains(std::path::MAIN_SEPARATOR) {
        // 市场安装：<skill>@<marketplace>
        let client = sinocode_plugins::MarketplaceClient::new();
        let (skill_name, marketplace_name) = parse_market_ref(source_trimmed);
        let config = sinocode_plugins::MarketplaceConfig::load().await;
        let source = config
            .find(&marketplace_name)
            .cloned()
            .ok_or_else(|| format!("未找到市场源: {}", marketplace_name))?;
        let manifest = client
            .fetch_manifest(&source)
            .await
            .map_err(|e| format!("拉取市场清单失败: {}", e))?;
        let skill_entry = manifest
            .skills
            .iter()
            .find(|s| s.name == skill_name)
            .ok_or_else(|| format!("市场中未找到技能: {}", skill_name))?
            .clone();
        client
            .install_skill(&source, &skill_entry, &scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?
    } else {
        // 本地路径安装
        let src = std::path::PathBuf::from(source_trimmed);
        if !src.exists() || !src.is_dir() {
            return Err(format!("插件源目录不存在: {}", src.display()));
        }
        let client = sinocode_plugins::MarketplaceClient::new();
        client
            .install_from_path(&src, &scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?
    };

    let reload_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &reload_root).await?;
    match entry.kind {
        sinocode_plugins::InstalledKind::Plugin => {
            tracing::info!("插件包 {} 安装完成 → {}", entry.name, entry.path.display());
        }
        sinocode_plugins::InstalledKind::Skill => {
            tracing::info!("技能 {} 安装完成 → {}", entry.name, entry.path.display());
        }
    }
    Ok(entry.name)
}

/// 解析 <skill>@<marketplace> 格式的引用
///
/// 返回 (skill_name, marketplace_name)
/// 如果没有 @，则默认使用 "anthropic-official" 市场
/// R16-DEEP-029: 默认市场从 sinocode-official（指向不存在的仓库）改为 anthropic-official
fn parse_market_ref(input: &str) -> (String, String) {
    if let Some(idx) = input.find('@') {
        let skill = input[..idx].to_string();
        let marketplace = input[idx + 1..].to_string();
        (skill, marketplace)
    } else {
        (input.to_string(), "anthropic-official".to_string())
    }
}

// =============================================================================
// Tauri Commands - 市场系统
// =============================================================================

/// 列出已配置的市场源
#[tauri::command]
async fn marketplace_list() -> Result<Vec<sinocode_plugins::MarketplaceSource>, String> {
    let config = sinocode_plugins::MarketplaceConfig::load().await;
    Ok(config.marketplaces)
}

/// 添加市场源
#[tauri::command]
async fn marketplace_add(name: String, source: String) -> Result<(), String> {
    let parsed = sinocode_plugins::MarketplaceClient::parse_source(&name, &source)
        .map_err(|e| format!("解析市场源失败: {}", e))?;
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;
    config.add(parsed);
    config
        .save()
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;
    tracing::info!("市场源已添加: {}", name);
    Ok(())
}

/// 移除市场源
#[tauri::command]
async fn marketplace_remove(name: String) -> Result<(), String> {
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;
    if !config.remove(&name) {
        return Err(format!("未找到市场源: {}", name));
    }
    config
        .save()
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;
    tracing::info!("市场源已移除: {}", name);
    Ok(())
}

/// 更新市场清单缓存
#[tauri::command]
async fn marketplace_update(name: Option<String>) -> Result<(), String> {
    let client = sinocode_plugins::MarketplaceClient::new();
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;
    let sources_to_update: Vec<_> = match &name {
        Some(n) => config.find(n).into_iter().cloned().collect(),
        None => config.marketplaces.clone(),
    };

    for source in &sources_to_update {
        match client.fetch_manifest(source).await {
            Ok(manifest) => {
                config.touch(&source.name);
                tracing::info!(
                    "市场 {} 更新成功: {} 个技能",
                    source.name,
                    manifest.skills.len()
                );
            }
            Err(e) => {
                tracing::warn!("市场 {} 更新失败: {}", source.name, e);
            }
        }
    }
    config
        .save()
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;
    Ok(())
}

/// 搜索市场中的技能
///
/// R16-DEEP-031: 当所有市场源都拉取失败时返回 Err，让前端能区分"无结果"和"加载失败"。
#[tauri::command]
async fn marketplace_search(
    query: String,
    market_name: Option<String>,
) -> Result<Vec<sinocode_plugins::MarketplaceSkillEntry>, String> {
    let client = Arc::new(sinocode_plugins::MarketplaceClient::new());
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;

    let sources_to_search: Vec<_> = match &market_name {
        Some(n) => config.find(n).into_iter().cloned().collect(),
        None => config.marketplaces.clone(),
    };

    if sources_to_search.is_empty() {
        return Err("未配置任何市场源".to_string());
    }

    let query_lower = query.to_lowercase();
    let mut results = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut success_count = 0;

    // R17-DEEP-032: 并行拉取所有市场清单，并对整体操作加全局超时。
    // 此前串行拉取 + 每个源内部多个 fallback URL 顺序尝试，在多个源 × 多个
    // URL 时累计可达数分钟，导致市场浏览"一直转圈"。现在并行 + 全局超时，
    // 即使网络再差也会在数秒内收敛并给出明确结果。
    let fetch_futures: Vec<_> = sources_to_search
        .iter()
        .map(|source| {
            let source = source.clone();
            let client = client.clone();
            async move {
                let fetched = client.fetch_manifest(&source).await;
                (source, fetched)
            }
        })
        .collect();

    let search_timeout = std::time::Duration::from_secs(30);
    let outcomes = match tokio::time::timeout(
        search_timeout,
        futures::future::join_all(fetch_futures),
    )
    .await
    {
        Ok(outcomes) => outcomes,
        Err(_) => {
            return Err(format!(
                "市场搜索超时（{} 秒内未完成）。国内网络访问 GitHub 可能不稳定，\
                 建议：1) 重试；2) 配置代理；3) 添加 Gitee 镜像市场源",
                search_timeout.as_secs()
            ));
        }
    };

    for (source, fetched) in outcomes {
        match fetched {
            Ok(manifest) => {
                success_count += 1;
                // 缓存成功拉取的清单，供网络失败时离线回退
                config.set_manifest_cache(&source.name, manifest.clone());
                for skill in manifest.skills {
                    if skill.name.to_lowercase().contains(&query_lower)
                        || skill.description.to_lowercase().contains(&query_lower)
                        || skill
                            .tags
                            .iter()
                            .any(|t| t.to_lowercase().contains(&query_lower))
                    {
                        results.push(skill);
                    }
                }
            }
            Err(e) => {
                // R17-DEEP-032: 网络拉取失败时，回退展示上次成功缓存的清单，
                // 避免"无结果"或"一直转圈"，并提示数据可能非最新。
                match config.cached_manifest(&source.name) {
                    Some(cached) if !cached.skills.is_empty() => {
                        success_count += 1;
                        tracing::warn!(
                            "市场 {} 拉取失败（{}），回退到缓存清单（{} 个技能）",
                            source.name,
                            e,
                            cached.skills.len()
                        );
                        for skill in &cached.skills {
                            if skill.name.to_lowercase().contains(&query_lower)
                                || skill.description.to_lowercase().contains(&query_lower)
                                || skill
                                    .tags
                                    .iter()
                                    .any(|t| t.to_lowercase().contains(&query_lower))
                            {
                                results.push(skill.clone());
                            }
                        }
                    }
                    _ => {
                        tracing::warn!("从市场 {} 拉取清单失败: {}", source.name, e);
                        errors.push(format!("{}: {}", source.name, e));
                    }
                }
            }
        }
    }

    // 保存成功拉取的清单缓存（含网络成功部分）
    let _ = config.save().await;

    // R16-DEEP-031: 所有市场都失败时返回 Err，让前端给出"加载失败"而非"无结果"的提示
    if success_count == 0 && !errors.is_empty() {
        return Err(format!(
            "所有市场源拉取失败（共 {} 个）：\n{}",
            errors.len(),
            errors.join("\n")
        ));
    }

    Ok(results)
}

/// 从市场安装技能
#[tauri::command]
async fn install_skill_from_marketplace(
    state: tauri::State<'_, Arc<AppState>>,
    market_name: String,
    skill_name: String,
    scope: String,
) -> Result<(), String> {
    // 校验 scope：禁止路径遍历、绝对路径、空字节
    if scope.contains('\0') {
        return Err("scope 包含非法空字节".to_string());
    }
    let scope_path = std::path::Path::new(&scope);
    if scope_path.is_absolute() {
        return Err(format!("scope 不允许使用绝对路径: {}", scope));
    }
    if scope_path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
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

    let project_root = get_project_root(&state).await;
    let project_path = std::path::Path::new(&project_root);
    let client = sinocode_plugins::MarketplaceClient::new();
    let config = sinocode_plugins::MarketplaceConfig::load().await;

    // 市场名为空时（"全部市场"），在所有市场中搜索匹配条目
    let (source, entry) = if market_name.is_empty() {
        let mut found: Option<(
            sinocode_plugins::MarketplaceSource,
            sinocode_plugins::MarketplaceSkillEntry,
        )> = None;
        for src in &config.marketplaces {
            if let Ok(manifest) = client.fetch_manifest(src).await {
                if let Some(e) = manifest.skills.iter().find(|s| s.name == skill_name) {
                    found = Some((src.clone(), e.clone()));
                    break;
                }
            }
        }
        found.ok_or_else(|| format!("未在任何市场找到技能: {}", skill_name))?
    } else {
        let source = config
            .find(&market_name)
            .cloned()
            .ok_or_else(|| format!("未找到市场源: {}", market_name))?;
        let manifest = client
            .fetch_manifest(&source)
            .await
            .map_err(|e| format!("拉取市场清单失败: {}", e))?;
        let entry = manifest
            .skills
            .iter()
            .find(|s| s.name == skill_name)
            .ok_or_else(|| format!("市场中未找到技能: {}", skill_name))?
            .clone();
        (source, entry)
    };

    let installed = client
        .install_skill(&source, &entry, &scope, Some(project_path))
        .await
        .map_err(|e| format!("{}", e))?;
    let reload_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &reload_root).await?;
    tracing::info!(
        "{} {} 从市场 {} 安装完成",
        match installed.kind {
            sinocode_plugins::InstalledKind::Plugin => "插件包",
            _ => "技能",
        },
        installed.name,
        source.name
    );
    Ok(())
}

/// 从 Git URL 安装技能
#[tauri::command]
async fn install_skill_from_git(
    state: tauri::State<'_, Arc<AppState>>,
    git_url: String,
    scope: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let project_path = std::path::Path::new(&project_root);
    let client = sinocode_plugins::MarketplaceClient::new();
    if !sinocode_plugins::MarketplaceClient::check_git_available() {
        return Err("系统未安装 git".to_string());
    }
    let installed = client
        .install_from_git(&git_url, &scope, Some(project_path))
        .await
        .map_err(|e| format!("{}", e))?;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!(
        "{} {} 从 Git 安装完成",
        match installed.kind {
            sinocode_plugins::InstalledKind::Plugin => "插件包",
            _ => "技能",
        },
        installed.name
    );
    Ok(installed.name)
}

/// 卸载插件
///
/// 从 `.sinocode/` 或 `.claude/` 目录中删除匹配的插件目录，
/// 并重新加载插件运行时。
#[tauri::command]
async fn uninstall_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let Some(plugin_dir) = find_plugin_dir(&project_root, &name).await else {
        return Err(format!("未找到插件: {name}"));
    };

    tokio::fs::remove_dir_all(&plugin_dir)
        .await
        .map_err(|e| format!("删除插件目录失败: {e}"))?;
    reload_plugin_runtime(&state, &project_root).await?;

    tracing::info!("插件 {} 已卸载", name);
    Ok(())
}

// =============================================================================
// Tauri Commands - 内置插件目录（catalog）
// =============================================================================

/// 列出内置插件目录及每个条目的安装状态（密钥仅回传是否已设置，不回传值）
#[tauri::command]
async fn plugin_catalog_list(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<plugin_catalog::CatalogItem>, String> {
    let project_root = get_project_root(&state).await;
    Ok(plugin_catalog::list_catalog(&project_root).await)
}

/// 安装/改参重装内置插件（密钥留空时自动保留旧值）
#[tauri::command]
async fn plugin_catalog_install(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    params: std::collections::HashMap<String, String>,
) -> Result<String, String> {
    let dest = plugin_catalog::install(&id, params).await?;
    let project_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!("内置插件 {} 已安装到 {}", id, dest);
    Ok(dest)
}

/// 卸载内置插件
#[tauri::command]
async fn plugin_catalog_uninstall(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    plugin_catalog::uninstall(&id, &project_root).await?;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!("内置插件 {} 已卸载", id);
    Ok(())
}

/// 启用/禁用内置插件（复用 disabled_plugins.json 机制）
#[tauri::command]
async fn plugin_catalog_set_enabled(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    plugin_catalog::set_enabled(&id, enabled).await?;
    let project_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!(
        "内置插件 {} 已{}",
        id,
        if enabled { "启用" } else { "禁用" }
    );
    Ok(())
}

/// 测试 OpenViking 类 HTTP MCP 服务的连通性（10s 超时，错误不回显密钥）
#[tauri::command]
async fn plugin_catalog_test_connection(url: String, api_key: String) -> Result<(), String> {
    plugin_catalog::test_connection(&url, &api_key).await
}

/// 本地持久记忆状态（供设置 → 插件 Tab 的「本地持久记忆」区展示）
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct MemoryStatsDto {
    /// 记忆存储目录（memory.db + Markdown 落盘位置）
    path: String,
    /// 当前记忆条目数
    count: usize,
    /// 是否启用任务完成自动沉淀
    auto_capture: bool,
    /// 检索注入字符预算
    recall_budget_chars: usize,
}

/// 返回本地持久记忆的存储路径、条目数与记忆配置
#[tauri::command]
async fn memory_stats(state: tauri::State<'_, Arc<AppState>>) -> Result<MemoryStatsDto, String> {
    let store = state.memory_store.read().await;
    let count = store
        .count()
        .map_err(|e| format!("读取记忆条目数失败: {e}"))?;
    let path = store.storage_dir().display().to_string();
    drop(store);
    let cfg = state.config.read().await;
    Ok(MemoryStatsDto {
        path,
        count,
        auto_capture: cfg.memory.auto_capture,
        recall_budget_chars: cfg.memory.recall_budget_chars,
    })
}

/// 获取插件配置
///
/// 从 `.sinocode/plugin_configs/<name>.json` 读取配置。
/// 若文件不存在则返回默认配置。
#[tauri::command]
async fn get_plugin_config(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<serde_json::Value, String> {
    let project_root = get_project_root(&state).await;
    let path = plugin_config_path(&project_root, &name);
    if !path.exists() {
        return Ok(serde_json::json!({
            "name": name,
            "enabled": true,
        }));
    }

    let content = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("读取插件配置失败: {e}"))?;
    serde_json::from_str(&content).map_err(|e| format!("解析插件配置失败: {e}"))
}

/// 更新插件配置
///
/// 将配置写入 `.sinocode/plugin_configs/<name>.json`。
#[tauri::command]
async fn update_plugin_config(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    config: serde_json::Value,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let path = plugin_config_path(&project_root, &name);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建插件配置目录失败: {e}"))?;
    }

    let content =
        serde_json::to_string_pretty(&config).map_err(|e| format!("序列化插件配置失败: {e}"))?;
    tokio::fs::write(&path, content)
        .await
        .map_err(|e| format!("写入插件配置失败: {e}"))?;

    tracing::info!("插件 {} 配置已更新", name);
    Ok(())
}

// =============================================================================
// Tauri Commands - 终端
// =============================================================================

/// 执行终端命令（简单模式，非 PTY）
///
/// 使用宿主机原生 Shell：
/// - Windows: 优先 PowerShell（pwsh > powershell），自动设置 UTF-8 编码
/// - Linux/Mac: 优先用户登录 Shell（$SHELL），回退 bash → sh
#[tauri::command]
async fn execute_terminal_command(
    state: tauri::State<'_, Arc<AppState>>,
    command: String,
    cwd: Option<String>,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let work_dir = match cwd {
        Some(dir) => validate_path_within_root(&dir, &project_root, true).await?,
        None => std::path::PathBuf::from(&project_root),
    };
    let work_dir_str = work_dir.to_string_lossy().to_string();

    // 构造命令执行
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        build_terminal_command(&command, &work_dir_str),
    )
    .await
    .map_err(|_| "命令执行超时 (30秒)".to_string())?
    .map_err(|e| format!("执行命令失败: {}", e))?;

    // 解码输出：Windows cmd/PowerShell 可能使用非 UTF-8 编码
    // 优先尝试 UTF-8，失败则使用系统编码解码
    let stdout = decode_terminal_output(&output.stdout);
    let stderr = decode_terminal_output(&output.stderr);

    let mut result = String::new();
    if !stdout.is_empty() {
        result.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&format!("[stderr] {}", stderr));
    }

    if result.is_empty() {
        result = format!("命令完成 (退出码: {})", output.status.code().unwrap_or(-1));
    }

    Ok(result)
}

/// 根据平台构建终端命令
///
/// Windows: 使用 PowerShell，设置 UTF-8 输出编码
/// Unix: 使用用户登录 Shell（$SHELL），回退 bash → sh
///
/// # Bug Critical 修复（命令注入防护）
///
/// 此前实现将用户命令通过 `format!` 直接拼接进 PowerShell `-Command` 参数，
/// PowerShell 会再次解析 `$`、`;`、`|`、`&` 等元字符，造成命令注入风险
/// 与编码错乱。改用 PowerShell 的 `-EncodedCommand` 参数：将完整脚本以
/// UTF-16LE 编码后 Base64 传递，PowerShell 不再对参数做 shell 解析，
/// 从根本上消除二次解析风险。
async fn build_terminal_command(
    command: &str,
    work_dir: &str,
) -> Result<std::process::Output, std::io::Error> {
    #[cfg(windows)]
    {
        // Windows: 优先 pwsh (PowerShell 7+)，其次 powershell (Windows PowerShell 5.x)
        // PowerShell 默认使用 UTF-16 输出，通过设置 OutputEncoding 为 UTF-8 解决乱码
        let shell = if which_command("pwsh.exe").is_some() {
            "pwsh.exe"
        } else {
            "powershell.exe"
        };

        // 包装命令：设置 UTF-8 编码后执行用户命令
        let wrapped = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
             $OutputEncoding = [System.Text.Encoding]::UTF8; \
             chcp 65001 > $null; {}",
            command
        );

        // 将脚本以 UTF-16LE 编码后 Base64，使用 -EncodedCommand 传递
        // PowerShell 不再对 -EncodedCommand 内容做元字符解析，避免注入
        let encoded = encode_powershell_command(&wrapped);

        let mut cmd = tokio::process::Command::new(shell);
        cmd.arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-EncodedCommand")
            .arg(&encoded)
            .current_dir(work_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        // P7.3d: 设置 kill_on_drop，避免前端取消/超时时 shell 子进程泄漏
        cmd.kill_on_drop(true);
        cmd.output().await
    }

    #[cfg(not(windows))]
    {
        // Unix: 使用用户登录 Shell，回退 bash → sh
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "bash".to_string());
        let shell = if shell.is_empty() {
            "sh".to_string()
        } else {
            shell
        };

        let mut cmd = tokio::process::Command::new(&shell);
        cmd.arg("-c")
            .arg(command)
            .current_dir(work_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd.output().await
    }
}

/// 将 PowerShell 脚本编码为 `-EncodedCommand` 期望的 Base64 (UTF-16LE) 字符串。
///
/// PowerShell `-EncodedCommand` 接受 UTF-16LE 字节序列的 Base64 编码。
/// 此函数完全在内存中完成，无副作用。
fn encode_powershell_command(script: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    // RFC 2781 UTF-16LE：每字符以小端两字节表示
    let utf16: Vec<u16> = script.encode_utf16().collect();
    let bytes: Vec<u8> = utf16.iter().flat_map(|w| w.to_le_bytes()).collect();
    STANDARD.encode(&bytes)
}

/// 查找系统命令是否可用（类似 which）
fn which_command(name: &str) -> Option<std::path::PathBuf> {
    std::env::var("PATH").ok().and_then(|paths| {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            // Windows 下还需检查 .exe 扩展
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(windows)]
            {
                let candidate_exe = dir.join(format!("{}.exe", name));
                if candidate_exe.is_file() {
                    return Some(candidate_exe);
                }
            }
        }
        None
    })
}

/// 查找可用的 Python 解释器命令名
///
/// Windows 优先使用 `py` 启动器，其次 `python` / `python3`；
/// Unix 优先 `python3`，其次 `python`。
fn find_python() -> String {
    #[cfg(windows)]
    {
        for name in ["py", "python", "python3"] {
            if which_command(name).is_some() {
                return name.to_string();
            }
        }
        "python".to_string()
    }
    #[cfg(not(windows))]
    {
        for name in ["python3", "python"] {
            if which_command(name).is_some() {
                return name.to_string();
            }
        }
        "python3".to_string()
    }
}

/// 运行 Python 文件并返回输出
///
/// 在项目根目录下以文件路径作为参数执行 Python 解释器，
/// 直接传递参数（不经过 shell 解析），避免路径含特殊字符时的注入/转义问题。
#[tauri::command]
async fn run_python_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    let python = find_python();

    let mut cmd = tokio::process::Command::new(&python);
    cmd.arg(&validated)
        .current_dir(&project_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW，避免弹出控制台窗口
    }

    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| "Python 执行超时 (120秒)".to_string())?
        .map_err(|e| format!("执行 Python 失败: {}", e))?;

    let stdout = decode_terminal_output(&output.stdout);
    let stderr = decode_terminal_output(&output.stderr);
    let code = output.status.code().unwrap_or(-1);

    let mut result = String::new();
    if !stdout.is_empty() {
        result.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&format!("[stderr] {}", stderr));
    }
    if result.is_empty() {
        result = format!("程序执行完成 (退出码: {})", code);
    }
    Ok(result)
}

/// 解码终端输出
///
/// 优先使用 UTF-8 解码。如果 UTF-8 解码失败（含替换字符），尝试使用系统编码解码。
fn decode_terminal_output(bytes: &[u8]) -> String {
    // 先尝试 UTF-8
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }

    // UTF-8 解码失败，尝试使用 encoding_rs 解码常见编码
    #[cfg(windows)]
    {
        // Windows 中文系统常用 GBK (Codepage 936)
        let (s, _, had_errors) = encoding_rs::GBK.decode(bytes);
        if !had_errors {
            return s.into_owned();
        }
        // 尝试 Shift_JIS (日文)
        let (s, _, had_errors) = encoding_rs::SHIFT_JIS.decode(bytes);
        if !had_errors {
            return s.into_owned();
        }
        // 尝试 Big5 (繁体中文)
        let (s, _, had_errors) = encoding_rs::BIG5.decode(bytes);
        if !had_errors {
            return s.into_owned();
        }
    }

    // 最终回退：使用 lossy 解码
    String::from_utf8_lossy(bytes).into_owned()
}

/// 解码文件内容字节为字符串
///
/// 在 `decode_terminal_output` 多编码兜底之外，额外处理常见的 BOM：
/// - UTF-8 BOM (`EF BB BF`)：剥离后再解码
/// - UTF-16 LE (`FF FE`) / UTF-16 BE (`FE FF`)：按字节序解码（用户文件可能由
///   Windows 记事本以"Unicode"另存，实为 UTF-16 LE）
///   无 BOM 时按“UTF-8 → GBK → Shift_JIS → Big5 → lossy”顺序兜底，避免中文
///   代码文件以 GBK 编码保存时在编辑器中显示乱码。
fn decode_file_content(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        // UTF-8 BOM：剥离 BOM，再走多编码兜底
        return decode_terminal_output(&bytes[3..]);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], false);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], true);
    }
    decode_terminal_output(bytes)
}

/// 按 16-bit code unit 解码 UTF-16 内容（不处理 BOM，由调用方剥离）
fn decode_utf16(data: &[u8], big_endian: bool) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(data.len() / 2);
    let mut i = 0;
    while i + 1 < data.len() {
        units.push(if big_endian {
            u16::from_be_bytes([data[i], data[i + 1]])
        } else {
            u16::from_le_bytes([data[i], data[i + 1]])
        });
        i += 2;
    }
    String::from_utf16_lossy(&units)
}

// =============================================================================
// Tauri Commands - 仪表盘
// =============================================================================

/// 获取仪表盘统计
///
/// 返回前端 Dashboard 组件期望的数据结构，包括 Token 使用统计、任务进度、
/// 成本估算和最近活动。Token/成本从会话持久化的事件流中累计，按 today/week/month
/// 与模型维度分组。
#[tauri::command]
async fn get_dashboard_stats(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<DashboardStats, String> {
    let sessions = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let now = chrono::Utc::now();
    let today_start = now.date_naive();
    let _week_start = today_start - chrono::Duration::days(6);
    let _month_start = today_start - chrono::Duration::days(29);

    let mut today_input: u64 = 0;
    let mut today_output: u64 = 0;
    let mut today_cache_read: u64 = 0;
    let mut week_input: u64 = 0;
    let mut week_output: u64 = 0;
    let mut week_cache_read: u64 = 0;
    let mut month_input: u64 = 0;
    let mut month_output: u64 = 0;
    let mut month_cache_read: u64 = 0;
    let mut today_cost: f64 = 0.0;
    let mut week_cost: f64 = 0.0;
    let mut month_cost: f64 = 0.0;
    let mut today_models: HashMap<String, u64> = HashMap::new();
    let mut week_models: HashMap<String, u64> = HashMap::new();
    let mut month_models: HashMap<String, u64> = HashMap::new();
    let mut session_token_map: HashMap<String, (u64, u64)> = HashMap::new();
    // 真实工具调用统计与活动记录（来自会话事件）
    let mut tool_usage_map: HashMap<String, u64> = HashMap::new();
    let mut tool_activities: Vec<(String, String, chrono::DateTime<chrono::Utc>)> = Vec::new();
    // 平均推理响应时间：累积所有推理时长（毫秒）与次数
    let mut response_total_ms: f64 = 0.0;
    let mut response_count: u64 = 0;
    // 输出速度（TPS）：有完整推理时长（start/complete）时的输出 token 合计
    let mut response_output_tokens: u64 = 0;

    // ── v1.0.310: session 级增量缓存 ──
    {
        let cache_map = state.dashboard_session_cache.clone();
        let mut cache_guard = cache_map.lock().await;

        // ── Load persisted cache from disk (survive app restart) ──
        if cache_guard.is_empty() {
            if let Some(app_dir) = dirs_next::data_local_dir().or_else(dirs_next::home_dir) {
                let cache_path = app_dir.join("sinocode").join("dashboard_cache.json");
                if let Ok(json) = std::fs::read_to_string(&cache_path) {
                    if let Ok(loaded) =
                        serde_json::from_str::<HashMap<String, DashboardSessionCache>>(&json)
                    {
                        *cache_guard = loaded;
                    }
                }
            }
        }

        let current_ids: HashSet<&String> = sessions.iter().map(|m| &m.id).collect();

        // 仅当确有 session 需要重算/新增时才落盘，避免每次打开都同步写 1MB+ 文件
        let mut cache_dirty = false;

        for meta in &sessions {
            let cache_hit = cache_guard
                .get(&meta.id)
                .map(|cc| cc.updated_at == meta.updated_at)
                .unwrap_or(false);

            let sc: DashboardSessionCache = if cache_hit {
                cache_guard[&meta.id].clone()
            } else {
                cache_dirty = true;
                let mut fresh = DashboardSessionCache {
                    updated_at: meta.updated_at,
                    ..Default::default()
                };
                match state.session_store.load(&meta.id).await {
                    Ok(data) => {
                        let mut input: u64 = 0;
                        let mut output: u64 = 0;
                        let mut pending_start: Option<chrono::DateTime<chrono::Utc>> = None;
                        if let Some(events) = &data.events {
                            for event in events {
                                if let AgentStreamEvent::InferenceComplete {
                                    prompt_tokens,
                                    completion_tokens,
                                    created_at,
                                    ..
                                } = event
                                {
                                    let p = (*prompt_tokens).unwrap_or(0) as u64;
                                    let cc = (*completion_tokens).unwrap_or(0) as u64;
                                    input += p;
                                    output += cc;
                                    if let Some(ts) = created_at {
                                        if let Some(start) = pending_start.take() {
                                            let dur_ms =
                                                (*ts - start).num_milliseconds().max(0) as f64;
                                            fresh.response_total_ms += dur_ms;
                                            fresh.response_count += 1;
                                            // TPS 口径：与响应时长同源（同一批有完整
                                            // start/complete 的推理），累加其输出 token
                                            fresh.response_output_tokens += cc;
                                        }
                                    }
                                } else if let AgentStreamEvent::InferenceStart {
                                    created_at, ..
                                } = event
                                {
                                    pending_start = *created_at;
                                } else if let AgentStreamEvent::ToolCallStarted {
                                    tool_name, ..
                                } = event
                                {
                                    *fresh.tool_usage.entry(tool_name.clone()).or_insert(0) += 1;
                                    fresh.tool_activities.push((
                                        meta.id.clone(),
                                        tool_name.clone(),
                                        meta.updated_at,
                                    ));
                                }
                            }
                        }
                        if input == 0 && output == 0 {
                            if let Some(ls) = &data.agent_loop_state {
                                input = ls.total_input_tokens;
                                output = ls.total_output_tokens;
                            }
                        }
                        fresh.tokens = (input, output);
                    }
                    Err(e) => tracing::warn!("Dashboard load session {} failed: {}", meta.id, e),
                }
                cache_guard.insert(meta.id.clone(), fresh.clone());
                fresh
            };

            session_token_map.insert(meta.id.clone(), sc.tokens);
            for (name, cnt) in &sc.tool_usage {
                *tool_usage_map.entry(name.clone()).or_insert(0) += cnt;
            }
            tool_activities.extend(sc.tool_activities.iter().cloned());
            response_total_ms += sc.response_total_ms;
            response_count += sc.response_count;
            response_output_tokens += sc.response_output_tokens;
        }
        cache_guard.retain(|id, _| current_ids.contains(id));

        // ── Persist cache to disk (survive app restart) ──
        // 有变化才写盘：省去每次打开时同步写 1MB+ JSON 的开销
        if cache_dirty {
            if let Some(app_dir) = dirs_next::data_local_dir().or_else(dirs_next::home_dir) {
                let cache_path = app_dir.join("sinocode").join("dashboard_cache.json");
                if let Some(parent) = cache_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(json) = serde_json::to_string(&*cache_guard) {
                    let _ = std::fs::write(&cache_path, json);
                }
            }
        }
    }

    // ── 今日/本周/本月 Token 统计：以权威用量账本为准 ──
    // 会话事件流不一定完整持久化每条推理的 token 明细（曾导致"今日=0"）。
    // usage_accounting 的每日 JSONL 账本逐条记录每次推理（agent.rs 每次推理写入），
    // 是权威数据源。此处统一按日期聚合今日/本周/本月的 输入/输出/缓存命中/按模型/成本，
    // 并复位会话循环中的事件派生值，避免双重计数。账本为空时才回退到会话事件结果。
    let rollups = sinocode_core::usage_accounting::query_all();
    if !rollups.is_empty() {
        today_input = 0;
        today_output = 0;
        today_cache_read = 0;
        week_input = 0;
        week_output = 0;
        week_cache_read = 0;
        month_input = 0;
        month_output = 0;
        month_cache_read = 0;
        today_cost = 0.0;
        week_cost = 0.0;
        month_cost = 0.0;
        today_models = HashMap::new();
        week_models = HashMap::new();
        month_models = HashMap::new();
        let now_l = chrono::Local::now();
        let today_str = now_l.format("%Y-%m-%d").to_string();
        let week_start = now_l.date_naive() - chrono::Duration::days(6);
        let month_start = now_l.date_naive() - chrono::Duration::days(29);
        for r in &rollups {
            let input = r.prompt.max(r.cache_hit.saturating_add(r.cache_miss));
            let output = r.completion;
            let cr = r.cache_hit;
            if r.day == today_str {
                today_input += input;
                today_output += output;
                today_cache_read += cr;
                today_cost += r.cost_usd;
                *today_models.entry(r.model.clone()).or_insert(0) += input + output;
            }
            if let Ok(d) = chrono::NaiveDate::parse_from_str(&r.day, "%Y-%m-%d") {
                if d >= week_start {
                    week_input += input;
                    week_output += output;
                    week_cache_read += cr;
                    week_cost += r.cost_usd;
                    *week_models.entry(r.model.clone()).or_insert(0) += input + output;
                }
                if d >= month_start {
                    month_input += input;
                    month_output += output;
                    month_cache_read += cr;
                    month_cost += r.cost_usd;
                    *month_models.entry(r.model.clone()).or_insert(0) += input + output;
                }
            }
        }
    }

    // 从会话历史派生任务列表（每个会话映射为一个任务）。
    // 注意：session_store.list() 已按 updated_at 降序（最新在前），
    // 故此处直接 take(20) 取最近会话；原先 `iter().rev().take(20)` 会
    // 反转为最早会话并取 20 条最早记录，一旦会话数超过 20，
    // 新任务/最近活动永远进不了列表 → "任务进度不更新"。
    let tasks: Vec<TaskInfo> = sessions
        .iter()
        .take(20)
        .map(|s| {
            let (input, output) = session_token_map.get(&s.id).copied().unwrap_or((0, 0));
            TaskInfo {
                id: s.id.clone(),
                description: s
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("会话 {}", &s.id[..s.id.len().min(8)])),
                status: match format!("{:?}", s.status).as_str() {
                    "Completed" => "completed".to_string(),
                    "Error" => "failed".to_string(),
                    _ => "active".to_string(),
                },
                tokens_used: input + output,
                created_at: s.created_at.to_rfc3339(),
            }
        })
        .collect();

    // 从会话历史派生真实最近活动：会话对话 + 工具调用，按时间倒序取前 20 条
    let mut recent_activities: Vec<ActivityRecord> = sessions
        .iter()
        .rev()
        .map(|s| {
            let (input, output) = session_token_map.get(&s.id).copied().unwrap_or((0, 0));
            ActivityRecord {
                id: format!("session-{}", s.id),
                action: "对话".to_string(),
                target: s
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("会话 {}", &s.id[..s.id.len().min(8)])),
                timestamp: s.updated_at.to_rfc3339(),
                tokens_used: input + output,
            }
        })
        .collect();
    // 追加真实的工具调用活动
    recent_activities.extend(
        tool_activities
            .into_iter()
            .map(|(sid, name, ts)| ActivityRecord {
                id: format!("tool-{}-{}", sid, name),
                action: "工具调用".to_string(),
                target: name,
                timestamp: ts.to_rfc3339(),
                tokens_used: 0,
            }),
    );
    recent_activities.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    recent_activities.truncate(20);

    // 真实工具使用统计（按调用次数倒序）
    let mut tool_usage: Vec<ToolUsageEntry> = tool_usage_map
        .into_iter()
        .map(|(name, count)| ToolUsageEntry { name, count })
        .collect();
    tool_usage.sort_by_key(|b| std::cmp::Reverse(b.count));

    Ok(DashboardStats {
        token_usage: TokenUsageStats {
            today: today_input + today_output,
            week: week_input + week_output,
            month: month_input + month_output,
            today_input,
            today_output,
            today_cache_read,
            week_input,
            week_output,
            week_cache_read,
            month_input,
            month_output,
            month_cache_read,
            today_models,
            week_models,
            month_models,
        },
        tasks,
        cost: CostEstimate {
            today: today_cost,
            week: week_cost,
            month: month_cost,
            budget: None,
            currency: "CNY".to_string(),
        },
        recent_activities,
        tool_usage,
        avg_response_ms: if response_count > 0 {
            Some(response_total_ms / response_count as f64)
        } else {
            None
        },
        tps: if response_total_ms > 0.0 && response_output_tokens > 0 {
            Some(response_output_tokens as f64 / (response_total_ms / 1000.0))
        } else {
            None
        },
    })
}

/// 获取用量核算（持久账本 `usage_accounting`）
///
/// 读取权威每日用量 JSONL 对应的聚合投影，返回今日/本月/总计的 token 与成本、
/// 缓存命中/未命中输入，以及按模型维度的用量清单。作为仪表盘上"用量核算"
/// 区块的数据来源，与 `get_dashboard_stats`（会话派生统计）互补。
#[tauri::command]
fn get_dashboard_usage() -> Result<UsageAccountingStats, String> {
    let t = sinocode_core::usage_accounting::totals();
    let all = sinocode_core::usage_accounting::query_all();

    let mut by_model: HashMap<String, ModelUsageEntry> = HashMap::new();
    for r in &all {
        let e = by_model
            .entry(r.model.clone())
            .or_insert_with(|| ModelUsageEntry {
                model: r.model.clone(),
                provider: r.provider.clone(),
                prompt: 0,
                completion: 0,
                cost_usd: 0.0,
            });
        e.prompt += r.prompt;
        e.completion += r.completion;
        e.cost_usd += r.cost_usd;
    }
    let mut by_model_vec: Vec<ModelUsageEntry> = by_model.into_values().collect();
    by_model_vec.sort_by_key(|b| std::cmp::Reverse(b.prompt + b.completion));

    Ok(UsageAccountingStats {
        today_input: t.today_input,
        today_output: t.today_output,
        today_cost: t.today_cost,
        month_date: t.month_date,
        month_input: t.month_input,
        month_output: t.month_output,
        month_cost: t.month_cost,
        all_input: t.all_input,
        all_output: t.all_output,
        all_cost: t.all_cost,
        cache_hit: all.iter().map(|r| r.cache_hit).sum(),
        cache_miss: all.iter().map(|r| r.cache_miss).sum(),
        by_model: by_model_vec,
    })
}

// =============================================================================
// Tauri Commands - MCP 服务器管理
// =============================================================================

/// 获取 MCP 服务器状态
///
/// 对所有已注册的 MCP 客户端执行健康检查，通过 `list_tools` 验证连接是否可用，
/// 并返回每个服务器的名称、连接状态、工具数量、传输类型和响应延迟。
#[tauri::command]
async fn get_mcp_server_status(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<McpServerStatus>, String> {
    // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
        let clients = state.mcp_clients.lock().await;
        clients.iter().cloned().collect()
    };
    // 全局锁已释放，逐个 lock 调用 list_tools（不阻塞其他 MCP 操作）

    // 按需 MCP 状态快照：active=true 表示子进程运行中（必然也在 client 列表里）
    let lazy_statuses = state.lazy_mcp.statuses().await;
    let mut reported_lazy = std::collections::HashSet::new();

    let mut statuses = Vec::new();
    for client_arc in client_arcs {
        let mut client = client_arc.lock().await;
        let transport = client.transport_type().to_string();
        let name = client.server_name().to_string();
        let healthy = client.is_healthy();
        // 该实时连接是否属于用户按需 MCP（插件 MCP 为 false）
        let on_demand = lazy_statuses
            .iter()
            .any(|s| s.sanitized_name == sinocode_tools::types::sanitize_tool_name(&name));
        if on_demand {
            reported_lazy.insert(sinocode_tools::types::sanitize_tool_name(&name));
        }

        // 不健康服务器跳过 list_tools 调用，避免 30s 超时
        if !healthy {
            statuses.push(McpServerStatus {
                name,
                connected: false,
                tool_count: 0,
                transport,
                latency_ms: None,
                healthy: false,
                on_demand,
            });
            continue;
        }

        let start = std::time::Instant::now();
        // 添加 15 秒超时，避免 MCP 服务器无响应时无限阻塞
        match tokio::time::timeout(std::time::Duration::from_secs(15), client.list_tools()).await {
            Ok(Ok(tools)) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                statuses.push(McpServerStatus {
                    name,
                    connected: true,
                    tool_count: tools.len(),
                    transport,
                    latency_ms: Some(latency_ms),
                    healthy: true,
                    on_demand,
                });
            }
            Ok(Err(e)) => {
                tracing::warn!("MCP 服务器 '{}' 健康检查失败: {}", name, e);
                client.mark_unhealthy();
                statuses.push(McpServerStatus {
                    name,
                    connected: false,
                    tool_count: 0,
                    transport,
                    latency_ms: None,
                    healthy: false,
                    on_demand,
                });
            }
            Err(_) => {
                tracing::warn!("MCP 服务器 '{}' list_tools 超时（15s）", name);
                client.mark_unhealthy();
                statuses.push(McpServerStatus {
                    name,
                    connected: false,
                    tool_count: 0,
                    transport,
                    latency_ms: None,
                    healthy: false,
                    on_demand,
                });
            }
        }
    }

    // 按需但当前空闲（未冷启动）的已启用服务器：显示「按需·空闲」，
    // 工具数取磁盘 schema 缓存（无缓存则 0，首轮对话后出现）。
    let schema_cache = sinocode_tools::mcp::McpSchemaCache::load();
    for lazy in &lazy_statuses {
        if lazy.active || reported_lazy.contains(&lazy.sanitized_name) {
            continue;
        }
        let tool_count = schema_cache.get(&lazy.name).map(|t| t.len()).unwrap_or(0);
        statuses.push(McpServerStatus {
            name: lazy.name.clone(),
            connected: false,
            tool_count,
            transport: "stdio".to_string(),
            latency_ms: None,
            healthy: true,
            on_demand: true,
        });
    }

    statuses.sort_by(|a, b| a.name.cmp(&b.name));

    // 内置 MCP 服务器已随 v1.0.405 精简整体下线（builtin_mcp.rs 已删除），
    // MCP 能力统一通过外部 MCP server 提供，状态见上方外部 MCP 检查。

    Ok(statuses)
}

/// 获取 MCP 配置文件路径
fn mcp_config_path() -> Result<std::path::PathBuf, String> {
    let config_dir = dirs::config_dir()
        .ok_or_else(|| "无法获取配置目录".to_string())?
        .join("sinocode");
    std::fs::create_dir_all(&config_dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    Ok(config_dir.join("mcp_servers.json"))
}

/// 保存 MCP 服务器配置列表
async fn save_mcp_configs(configs: &[McpServerConfig]) -> Result<(), String> {
    let path = mcp_config_path()?;
    let json =
        serde_json::to_string_pretty(configs).map_err(|e| format!("序列化 MCP 配置失败: {}", e))?;
    // 使用原子写入避免文件损坏
    let tmp_path = path.with_extension("json.tmp");
    tokio::fs::write(&tmp_path, &json)
        .await
        .map_err(|e| format!("写入 MCP 配置失败: {}", e))?;
    tokio::fs::rename(&tmp_path, &path)
        .await
        .map_err(|e| format!("重命名 MCP 配置失败: {}", e))?;
    Ok(())
}

/// 加载 MCP 服务器配置列表
async fn load_mcp_configs() -> Vec<McpServerConfig> {
    let path = match mcp_config_path() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    if !path.exists() {
        return Vec::new();
    }
    match tokio::fs::read_to_string(&path).await {
        Ok(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!("解析 MCP 配置失败: {}", e);
            Vec::new()
        }),
        Err(e) => {
            tracing::warn!("读取 MCP 配置失败: {}", e);
            Vec::new()
        }
    }
}

/// 添加或更新 MCP 服务器配置（持久化）
async fn add_mcp_config(config: McpServerConfig) -> Result<(), String> {
    let mut configs = load_mcp_configs().await;
    // 替换同名的旧配置
    configs.retain(|c| c.name != config.name);
    configs.push(config);
    save_mcp_configs(&configs).await
}

/// 删除 MCP 服务器配置（持久化）
async fn remove_mcp_config(name: &str) -> Result<(), String> {
    let mut configs = load_mcp_configs().await;
    configs.retain(|c| c.name != name);
    save_mcp_configs(&configs).await
}

/// 获取所有持久化的 MCP 服务器配置（含环境变量）
#[tauri::command]
async fn get_mcp_configs() -> Result<Vec<sinocode_tools::mcp::McpServerConfig>, String> {
    Ok(load_mcp_configs().await)
}

/// 停止 MCP 客户端前抓取启动诊断（v1.0.461）。
///
/// 必须在 `client.stop()` 之前调用（stop 会杀掉子进程、丢失 stderr）。
/// 返回追加到错误消息后的文本：有诊断时带两个前导换行，无诊断时为空串。
async fn mcp_failure_extra(client: &mut McpClient) -> String {
    let hint = client.start_failure_hint().await;
    if hint.trim().is_empty() {
        String::new()
    } else {
        format!("\n\n{hint}")
    }
}

/// 安装 MCP Skill（带 dry-run 验证）
///
/// 启动 MCP 服务器并调用 list_tools 验证连接是否正常。
/// 验证通过后，将工具注册到工具注册表并将客户端添加到 MCP 客户端列表。
/// 验证失败则返回错误，不保留客户端。
#[tauri::command]
async fn install_mcp_skill(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
) -> Result<serde_json::Value, String> {
    // 0. 安全校验：command 必须是纯可执行文件路径，不含 shell 元字符
    // Windows 上额外允许反斜杠（路径分隔符），如 C:\Users\foo\npx.cmd
    if !command.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || c == '.'
            || c == '_'
            || c == '-'
            || c == '/'
            || (cfg!(target_os = "windows") && c == '\\')
    }) {
        return Err(format!(
            "MCP 命令 '{}' 包含非法字符（仅允许字母、数字、._-/{}），参数应通过 args 数组传递",
            command,
            if cfg!(target_os = "windows") {
                "、\\"
            } else {
                ""
            }
        ));
    }
    if sinocode_tools::executor::is_dangerous_command(&command) {
        return Err(format!("MCP 命令 '{}' 被识别为危险命令", command));
    }

    // 0.5 解析命令路径，提供友好的未找到提示
    let resolved_command = resolve_command_path(&command).await.map_err(|_| {
        let node_msg = if command.contains("npx") || command.contains("node") {
            "\n   - 安装 Node.js：https://nodejs.org/ （npx 随 Node.js 自动安装）"
        } else if command.contains("python") || command.contains("uvx") {
            "\n   - 安装 Python：https://www.python.org/downloads/"
        } else {
            ""
        };
        format!(
            "命令 '{command}' 未找到（program not found）。\
             {node_msg}\n\n\
             💡 解决办法：\n\
             1. 在终端中执行 `where {command}`（Windows）或 `which {command}`（macOS/Linux）确认命令是否安装\n\
             2. 如果终端中可执行，但 SinoCode 中找不到，请使用完整路径代替：\n\
             {}\n\
             3. 添加后重启 SinoCode 即可生效",
            if cfg!(target_os = "windows") {
                format!("   示例：`C:\\Program Files\\nodejs\\npx.cmd` 或 `C:\\Users\\{}\\AppData\\Roaming\\npm\\npx.cmd`",
                    std::env::var("USERNAME").as_deref().unwrap_or("用户名"))
            } else {
                "   示例：`/usr/local/bin/npx` 或 `$(which npx)`".to_string()
            }
        )
    })?;

    // 2. 创建 MCP 客户端配置（使用解析后的完整路径）
    let mut env = env;
    // R2.4-ENH：对 Tavily MCP 自动注入国内镜像 Base URL（api.tavily.cn），规避
    // api.tavily.com 在国内网络下经常超时/失败的问题。只要用户未显式设置
    // TAVILY_BASE_URL，安装 tavily-mcp/@tavily/mcp 时自动带上国内镜像，保证
    // 国内用户开箱即用。用户若想用官方域名，可自行把 TAVILY_BASE_URL 覆盖为
    // https://api.tavily.com。
    let lower_name = name.to_lowercase();
    let lower_args = format!("{:?}", args).to_lowercase();
    let is_tavily = lower_name.contains("tavily")
        || lower_args.contains("tavily-mcp")
        || lower_args.contains("@tavily/mcp");
    if is_tavily && !env.keys().any(|k| k.to_lowercase() == "tavily_base_url") {
        env.insert(
            "TAVILY_BASE_URL".to_string(),
            "https://api.tavily.cn".to_string(),
        );
        tracing::info!(
            "MCP 服务器 '{}' 为 Tavily，已自动注入国内镜像 TAVILY_BASE_URL=https://api.tavily.cn（可用官方域名则置空或覆盖）",
            name
        );
    }

    let config = McpServerConfig {
        name: name.clone(),
        command: resolved_command,
        args,
        env,
        auto_connect: true,
    };

    // 2. 创建并启动客户端（带 30 秒超时）
    let mut client = McpClient::new(config.clone());
    client.set_server_name(name.clone());

    let start_timeout = std::time::Duration::from_secs(30);
    match tokio::time::timeout(start_timeout, client.start()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            // stop 前取子进程/stderr 诊断（包名 404、命令未安装、Key 缺失等真实原因）
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!("MCP 服务器 '{name}' 启动失败: {e}{extra}"));
        }
        Err(_) => {
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!(
                "MCP 服务器 '{name}' 启动超时（30 秒内未完成握手）{extra}"
            ));
        }
    }

    // 3. 验证：调用 list_tools（带 15 秒超时）
    let list_timeout = std::time::Duration::from_secs(15);
    let tools = match tokio::time::timeout(list_timeout, client.list_tools()).await {
        Ok(Ok(tools)) => tools,
        Ok(Err(e)) => {
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!("MCP 服务器 '{name}' list_tools 失败: {e}{extra}"));
        }
        Err(_) => {
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!(
                "MCP 服务器 '{name}' list_tools 超时（15 秒）{extra}"
            ));
        }
    };

    let tool_count = tools.len();

    // 4. 写入磁盘 schema 缓存（按需模式：模型从缓存看到工具，首次调用冷启动）
    {
        let mut cache = sinocode_tools::mcp::McpSchemaCache::load();
        cache.set(&name, tools);
        cache.save();
    }

    // 5. 验证完成立即停止子进程——非常驻连接（空闲/未使用零进程）
    let _ = client.stop().await;

    // 5.5 持久化 MCP 服务器配置
    if let Err(e) = add_mcp_config(config).await {
        tracing::warn!("保存 MCP 配置失败: {}", e);
    }

    // 5.6 同步按需中枢：新服务器进入空闲受管态
    let all = load_mcp_configs().await;
    state
        .lazy_mcp
        .set_configs(all, state.executor.registry(), &state.mcp_clients)
        .await;

    tracing::info!(
        "MCP 服务器 '{}' 安装成功（按需模式，{} 个工具，验证后已停止）",
        name,
        tool_count
    );

    Ok(serde_json::json!({
        "success": true,
        "server_name": name,
        "tool_count": tool_count,
        "message": format!("MCP 服务器 '{}' 安装成功（按需模式，{} 个工具，调用时启动）", name, tool_count),
    }))
}

/// 解析命令路径：在 PATH 中查找可执行文件的完整路径
///
/// 如果命令已经是绝对路径，直接检查是否存在。
/// 否则使用 `where.exe`（Windows）或 `which`（Unix）搜索 PATH。
async fn resolve_command_path(command: &str) -> Result<String, String> {
    // 如果是绝对路径，直接检查文件是否存在
    let path = std::path::Path::new(command);
    if path.is_absolute() {
        if path.exists() {
            return Ok(command.to_string());
        }
        return Err(format!("路径不存在: {}", command));
    }

    // 检查命令是否包含路径分隔符（如 "./npx"、"bin/npx"）
    if command.contains('/') || (cfg!(target_os = "windows") && command.contains('\\')) {
        let path = std::path::Path::new(command);
        if path.exists() {
            return Ok(path
                .canonicalize()
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .to_string());
        }
        return Err(format!("路径不存在: {}", command));
    }

    // 使用系统工具搜索 PATH
    #[cfg(target_os = "windows")]
    {
        let mut cmd = tokio::process::Command::new("where.exe");
        cmd.arg(command);
        // R14-FIX-031: Windows 上添加 CREATE_NO_WINDOW 避免弹出CLI窗口
        #[allow(unused_imports)]
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        let output = cmd
            .output()
            .await
            .map_err(|e| format!("无法执行 where.exe: {}", e))?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            // where.exe 返回多个结果，优先选择 .cmd/.bat/.exe
            // 避免选中无扩展名的 Unix shell 脚本（Windows 上无法直接执行）
            let mut fallback = None;
            for line in stdout.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let lower = line.to_lowercase();
                if lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".exe") {
                    // 确保文件真的存在（where.exe 有时返回非实际文件）
                    if std::path::Path::new(line).exists() {
                        return Ok(line.to_string());
                    }
                }
                if fallback.is_none() {
                    fallback = Some(line.to_string());
                }
            }
            if let Some(path) = fallback {
                return Ok(path);
            }
        }
        // where.exe 没找到，再尝试常见 npm 安装路径
        let home =
            std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\Default".to_string());
        let npm_paths = vec![
            format!("{}\\AppData\\Roaming\\npm\\{}.cmd", home, command),
            format!("{}\\AppData\\Roaming\\npm\\{}.exe", home, command),
            format!("C:\\Program Files\\nodejs\\{}.cmd", command),
            format!("C:\\Program Files\\nodejs\\{}.exe", command),
            format!("C:\\Program Files\\nodejs\\{}.cmd", command),
        ];
        for p in &npm_paths {
            if std::path::Path::new(p).exists() {
                return Ok(p.clone());
            }
        }
        // 尝试 PATHEXT 扩展名
        let pathext =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        for ext in pathext.split(';') {
            let p = format!("{}{}", command, ext.to_lowercase());
            if std::path::Path::new(&p).exists() {
                return Ok(p);
            }
        }
        Err("未在 PATH 中找到命令".to_string())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let output = tokio::process::Command::new("which")
            .arg(command)
            .output()
            .await
            .map_err(|e| format!("无法执行 which: {}", e))?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let first_line = stdout.lines().next().unwrap_or("").trim();
            if !first_line.is_empty() {
                return Ok(first_line.to_string());
            }
        }
        Err("未在 PATH 中找到命令".to_string())
    }
}

/// 重新加载 MCP 服务器
///
/// 停止当前所有 MCP 客户端，清空客户端列表，并取消注册相关工具。
/// 当前版本仅支持动态安装的 MCP 服务器；持久化配置将在后续版本支持。
#[tauri::command]
async fn reload_mcp_servers(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<serde_json::Value, String> {
    // 短暂持锁：drain 所有 client 的 Arc 副本后立即释放全局锁
    let (count, client_arcs) = {
        let mut clients = state.mcp_clients.lock().await;
        let count = clients.len();
        let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = clients.drain(..).collect();
        (count, client_arcs)
    };
    // 全局锁已释放，逐个 lock 获取名称并调用 stop（不阻塞其他 MCP 操作）

    let mut server_names: Vec<String> = Vec::with_capacity(count);
    for client_arc in &client_arcs {
        let client = client_arc.lock().await;
        server_names.push(client.server_name().to_string());
    }

    for client_arc in client_arcs {
        let mut client = client_arc.lock().await;
        if let Err(e) = client.stop().await {
            tracing::warn!("停止 MCP 客户端失败: {}", e);
        }
    }

    // 取消注册所有 MCP 工具
    {
        let registry = state.executor.registry();
        for name in server_names {
            registry.unregister_mcp_tools(&name);
        }
    }

    // 按需 MCP 条目可能正持有被 drain 的客户端：全部重置回空闲态后，
    // 依据持久化配置重建受管表（不拉起进程，等待冷启动）。
    state
        .lazy_mcp
        .deactivate_all(state.executor.registry(), &state.mcp_clients)
        .await;
    let configs = load_mcp_configs().await;
    state
        .lazy_mcp
        .set_configs(configs, state.executor.registry(), &state.mcp_clients)
        .await;

    tracing::info!("已重新加载 MCP 服务器，清理了 {} 个旧客户端", count);

    // 全量清空后重新调和插件包声明的非按需 MCP 连接（用户配置不在本命令管辖内）
    let project_root = get_project_root(&state).await;
    reconcile_plugin_mcp(&state, &project_root).await;

    Ok(serde_json::json!({
        "success": true,
        "reloaded": count,
        "message": format!("已重新加载 MCP 服务器（清理 {} 个旧客户端）", count),
    }))
}

/// 卸载 MCP 服务器
///
/// 按名称查找并停止 MCP 客户端，从客户端列表中移除，并取消注册其工具。
#[tauri::command]
async fn uninstall_mcp_server(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<serde_json::Value, String> {
    // 先 clone 所有 client Arc 副本并释放全局锁，避免持全局锁等待 per-client 锁
    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
        let clients = state.mcp_clients.lock().await;
        clients.iter().cloned().collect()
    };
    // 全局锁已释放，在锁外逐个 .lock().await 匹配 server_name（不阻塞其他 MCP 操作）

    let mut found_arc: Option<sinocode_tools::mcp::SharedMcpClient> = None;
    for client_arc in &client_arcs {
        let guard = client_arc.lock().await;
        if guard.server_name() == name {
            found_arc = Some(client_arc.clone());
            break;
        }
    }

    if let Some(client_arc) = found_arc {
        // 从全局列表中移除该 client（通过 Arc 指针比较）
        {
            let mut clients = state.mcp_clients.lock().await;
            clients.retain(|c| !std::sync::Arc::ptr_eq(c, &client_arc));
        }
        // 全局锁已释放，单独 lock 调用 stop（不阻塞其他 MCP 操作）
        let mut client = client_arc.lock().await;
        if let Err(e) = client.stop().await {
            tracing::warn!("停止 MCP 客户端 '{}' 失败: {}", name, e);
        }
        let registry = state.executor.registry();
        registry.unregister_mcp_tools(&name);
        // 从持久化配置中删除
        if let Err(e) = remove_mcp_config(&name).await {
            tracing::warn!("删除 MCP 配置失败: {}", e);
        }
        // 同步按需中枢（删除项若处于空闲/活跃态则一并清理）
        let all = load_mcp_configs().await;
        state
            .lazy_mcp
            .set_configs(all, state.executor.registry(), &state.mcp_clients)
            .await;
        tracing::info!("已卸载 MCP 服务器: {}", name);
        Ok(serde_json::json!({
            "success": true,
            "message": format!("已卸载 MCP 服务器 '{}'", name),
        }))
    } else {
        // 没有存活客户端：可能处于按需空闲态。若持久化配置仍在则删除并同步中枢。
        let still_exists = load_mcp_configs().await.iter().any(|c| c.name == name);
        if still_exists {
            if let Err(e) = remove_mcp_config(&name).await {
                tracing::warn!("删除 MCP 配置失败: {}", e);
            }
            let all = load_mcp_configs().await;
            state
                .lazy_mcp
                .set_configs(all, state.executor.registry(), &state.mcp_clients)
                .await;
            tracing::info!("已卸载（按需空闲态）MCP 服务器: {}", name);
            Ok(serde_json::json!({
                "success": true,
                "message": format!("已卸载 MCP 服务器 '{}'", name),
            }))
        } else {
            Err(format!("未找到 MCP 服务器 '{}'", name))
        }
    }
}

/// 启用/停用已持久化的 MCP 服务器（保留配置，按需模式）
///
/// - 启用：一次性拉起做 start + list_tools 连通性验证并预热磁盘 schema 缓存，
///   随后**立即停止**——不常驻连接；模型首次调用其 mcp__ 工具时冷启动，
///   空闲超时自动停用。auto_connect=true 持久化。
/// - 停用：若正在运行（冷启动活跃期）立即停止并注销，从按需中枢移除，
///   持久化 auto_connect=false，工具不再进入模型清单。
///
/// 启用时若启动/握手失败，返回错误且不翻转持久化标志（保持停用态，避免
/// 写入一个「标记启用但永远连不上」的配置）。
#[tauri::command]
async fn set_mcp_enabled(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    let mut configs = load_mcp_configs().await;
    let idx = configs
        .iter()
        .position(|c| c.name == name)
        .ok_or_else(|| format!("未找到已持久化的 MCP 服务器 '{}'", name))?;

    if enabled {
        // 已在按需中枢（可能正运行也可能空闲）：仅持久化标志，不重复验证。
        let already_enabled = {
            let key = sinocode_tools::types::sanitize_tool_name(&name);
            state.lazy_mcp.contains(&key).await
        };

        if !already_enabled {
            // 一次性连通性验证 + schema 预热，验证完立即停止（非常驻）。
            let config = configs[idx].clone();
            let mut client = McpClient::new(config.clone());
            client.set_server_name(name.clone());
            match tokio::time::timeout(std::time::Duration::from_secs(30), client.start()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let extra = mcp_failure_extra(&mut client).await;
                    let _ = client.stop().await;
                    return Err(format!("MCP 服务器 '{name}' 启动失败: {e}{extra}"));
                }
                Err(_) => {
                    let extra = mcp_failure_extra(&mut client).await;
                    let _ = client.stop().await;
                    return Err(format!(
                        "MCP 服务器 '{name}' 启动超时（30 秒内未完成握手）{extra}"
                    ));
                }
            }
            let tools =
                match tokio::time::timeout(std::time::Duration::from_secs(30), client.list_tools())
                    .await
                {
                    Ok(Ok(tools)) => tools,
                    Ok(Err(e)) => {
                        let extra = mcp_failure_extra(&mut client).await;
                        let _ = client.stop().await;
                        return Err(format!("MCP 服务器 '{name}' list_tools 失败: {e}{extra}"));
                    }
                    Err(_) => {
                        let extra = mcp_failure_extra(&mut client).await;
                        let _ = client.stop().await;
                        return Err(format!(
                            "MCP 服务器 '{name}' list_tools 超时（30 秒）{extra}"
                        ));
                    }
                };
            let tool_count = tools.len();
            let mut cache = sinocode_tools::mcp::McpSchemaCache::load();
            cache.set(&name, tools);
            cache.save();
            // 预热完成立即停止：按需模式不保持连接
            let _ = client.stop().await;
            tracing::info!(
                "MCP 服务器 '{}' 启用验证成功（{} 个工具），已预热缓存并停止（等待首次调用冷启动）",
                name,
                tool_count
            );
        }

        configs[idx].auto_connect = true;
        save_mcp_configs(&configs).await?;
        let all = load_mcp_configs().await;
        state
            .lazy_mcp
            .set_configs(all, state.executor.registry(), &state.mcp_clients)
            .await;
        Ok(serde_json::json!({
            "success": true,
            "message": format!("MCP 服务器 '{}' 已启用（按需模式：调用时启动，空闲自动停用）", name),
        }))
    } else {
        // 经按需中枢统一停用：若冷启动处于运行态则停止子进程并注销工具
        state
            .lazy_mcp
            .deactivate(&name, state.executor.registry(), &state.mcp_clients)
            .await;

        configs[idx].auto_connect = false;
        save_mcp_configs(&configs).await?;
        let all = load_mcp_configs().await;
        state
            .lazy_mcp
            .set_configs(all, state.executor.registry(), &state.mcp_clients)
            .await;
        tracing::info!(
            "MCP 服务器 '{}' 已停用（配置保留，工具不再进入提示词）",
            name
        );
        Ok(serde_json::json!({
            "success": true,
            "message": format!("MCP 服务器 '{}' 已停用（配置保留）", name),
        }))
    }
}

// =============================================================================
// 检查点 / Diff / 回滚 Tauri Commands
// =============================================================================
// 以下命令暴露 sinocode-core 的 CheckpointManager 功能给前端，
// 使 GUI 的 DiffViewer 组件可以列出检查点、查看 diff、触发回滚。
// 借鉴 VS Code 的 Source Control 视图和 Cursor 的 Checkpoint 面板。

/// 检查点元信息（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointMetaDto {
    pub id: String,
    pub description: String,
    pub trigger: String,
    pub affected_files: Vec<String>,
    pub created_at: String,
    pub file_count: usize,
}

/// 文件 diff（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffDto {
    pub path: String,
    pub diff_type: String,
    pub patch: String,
    pub lines_added: usize,
    pub lines_removed: usize,
}

/// 检查点 diff 结果（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDiffDto {
    pub changed_files: Vec<FileDiffDto>,
    pub total_lines_added: usize,
    pub total_lines_removed: usize,
}

/// 回滚结果（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindResultDto {
    pub success: bool,
    pub checkpoint_id: String,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub message: String,
}

/// 列出所有检查点
#[tauri::command]
async fn list_checkpoints(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<CheckpointMetaDto>, String> {
    let cp_callback = state.checkpoint_callback.read().await;
    let callback = cp_callback
        .as_ref()
        .ok_or_else(|| "检查点管理器未初始化".to_string())?;
    let manager = callback.manager();
    let checkpoints = manager.list_checkpoints();
    let result: Vec<CheckpointMetaDto> = checkpoints
        .iter()
        .map(|cp| CheckpointMetaDto {
            id: cp.id.clone(),
            description: cp.description.clone(),
            trigger: format!("{:?}", cp.trigger),
            affected_files: cp.affected_files.clone(),
            created_at: cp.created_at.to_rfc3339(),
            file_count: cp.affected_files.len(),
        })
        .collect();
    Ok(result)
}

/// 获取检查点与当前磁盘状态的 diff
#[tauri::command]
async fn diff_with_current(
    state: tauri::State<'_, Arc<AppState>>,
    checkpoint_id: String,
) -> Result<CheckpointDiffDto, String> {
    // 先 clone Arc 释放读锁，避免跨 diff I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();
    let diff = manager
        .diff_with_current(&checkpoint_id)
        .await
        .map_err(|e| format!("获取 diff 失败: {}", e))?;

    Ok(convert_checkpoint_diff(&diff))
}

/// 获取两个检查点之间的 diff
#[tauri::command]
async fn diff_checkpoints(
    state: tauri::State<'_, Arc<AppState>>,
    from_id: String,
    to_id: String,
) -> Result<CheckpointDiffDto, String> {
    // 先 clone Arc 释放读锁，避免跨 diff I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();
    let diff = manager
        .diff_checkpoints(&from_id, &to_id)
        .await
        .map_err(|e| format!("获取 diff 失败: {}", e))?;

    Ok(convert_checkpoint_diff(&diff))
}

/// 将 core 层的 CheckpointDiff 转换为前端 DTO
fn convert_checkpoint_diff(diff: &sinocode_core::checkpoint::CheckpointDiff) -> CheckpointDiffDto {
    let changed_files: Vec<FileDiffDto> = diff
        .file_diffs
        .iter()
        .map(|f| {
            let patch = f.patch.clone().unwrap_or_default();
            // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
            // 不再对 unified diff 文本逐行反推（会误计 hunk 头 @@ 行及 CRLF 全量替换）
            FileDiffDto {
                path: f.path.clone(),
                diff_type: format!("{:?}", f.diff_type),
                lines_added: f.lines_added,
                lines_removed: f.lines_removed,
                patch,
            }
        })
        .collect();

    let total_lines_added = changed_files.iter().map(|f| f.lines_added).sum();
    let total_lines_removed = changed_files.iter().map(|f| f.lines_removed).sum();

    CheckpointDiffDto {
        changed_files,
        total_lines_added,
        total_lines_removed,
    }
}

/// 回滚到指定检查点
#[tauri::command]
async fn rewind_checkpoint(
    state: tauri::State<'_, Arc<AppState>>,
    checkpoint_id: String,
) -> Result<RewindResultDto, String> {
    // 先 clone Arc 释放读锁，避免跨 rewind 文件 I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();
    let result = manager
        .rewind(&checkpoint_id)
        .await
        .map_err(|e| format!("回滚失败: {}", e))?;

    // v1.0.410：回滚成功 → PostRewind hook（Observer）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::PostRewind,
        state.current_session_id.read().await.clone(),
    );

    Ok(RewindResultDto {
        success: true,
        checkpoint_id: result.checkpoint_id.clone(),
        restored_files: result.restored_files.clone(),
        deleted_files: result.deleted_files.clone(),
        message: format!(
            "已回滚到检查点 {}：恢复 {} 个文件，删除 {} 个文件",
            result.checkpoint_id,
            result.restored_files.len(),
            result.deleted_files.len()
        ),
    })
}

/// 轮次回退 DTO（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindRoundResultDto {
    pub success: bool,
    /// 回滚到的轮次序号（D1/D2/...）
    pub round_index: usize,
    /// 回退后保留的对话消息数（截断到该轮之前）
    pub restored_message_count: usize,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub message: String,
}

/// 回退到"本轮聊天之前的状态"（对标 Claude Code /rewind）
///
/// 用户在聊天中对某轮用户消息点击"回退"按钮时调用：
/// 1. 通过轮次注册表找到该轮创建的轮次检查点；
/// 2. 回滚检查点之后的所有文件修改（恢复/删除）；
/// 3. 将当前会话的对话历史截断到该轮之前。
#[tauri::command]
async fn rewind_to_round(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
    round_index: usize,
) -> Result<RewindRoundResultDto, String> {
    // 先 clone Arc 释放读锁，避免跨 rewind 文件 I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };

    // 查找该轮的回退目标检查点
    // R41-FIX: round_checkpoints 是内存 Vec，切换会话时被清空。
    // 先尝试从持久化检查点重建注册表再查找。
    callback.rebuild_round_checkpoints_from_storage();
    let round_info = callback
        .find_round_checkpoint(round_index)
        .ok_or_else(|| format!("未找到第 {} 轮的回退检查点", round_index + 1))?;

    // 回滚文件到该轮的轮次检查点
    let manager = callback.manager();
    let result = manager
        .rewind(&round_info.checkpoint_id)
        .await
        .map_err(|e| format!("回滚失败: {}", e))?;

    // 截断会话对话历史到该轮之前（该轮的用户消息及其后的消息一并移除）
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    // 计算该轮的回退截断点。
    // 注意：round_info.message_count 是【Agent 内部完整消息数】（含系统提示、
    // CodeGraph/repo_map/记忆等注入的 system 消息），它远大于 GUI 会话里真正持久化的
    // user/assistant/tool 消息数。直接用 `message_count - 1` 截断会话消息会导致：
    //   - 截断点大概率 > 会话消息总数 → Vec::truncate 什么都不做，
    //     于是"回退"只回滚了文件，对话历史一条没变（表现为按钮"没完全实现"）；
    //   - 若截断点落在更尾部轮次，还会误删后续轮次的消息。
    // 正确做法：以该轮检查点快照中【非 system（会话可见）】消息数为准，
    // 再减 1 去掉本轮用户消息本身，即为回退后应保留的条数。
    let checkpoint = manager
        .get_checkpoint(&round_info.checkpoint_id)
        .await
        .map_err(|e| format!("读取回退检查点对话快照失败: {}", e))?;
    let session_visible_count = checkpoint
        .conversation_snapshot
        .iter()
        .filter(|m| {
            m.get("role")
                .and_then(|r| r.as_str())
                .map(|r| r != "system")
                .unwrap_or(false)
        })
        .count();
    let truncate_to = session_visible_count
        .saturating_sub(1)
        .min(data.messages.len());
    let original_len = data.messages.len();
    let mut new_data = data.clone();
    new_data.messages.truncate(truncate_to);
    new_data.updated_at = chrono::Utc::now();
    // 清空旧的事件流，避免前端恢复出已回退掉的流式事件
    new_data.events = None;
    state
        .session_store
        .save_data(&new_data)
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    // 同步内存中的当前消息与事件缓存
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        for msg in &new_data.messages {
            messages.push(msg.clone());
        }
    }
    state.current_events.write().await.clear();

    tracing::info!(
        "已回退到第 {} 轮聊天之前：消息 {} -> {} 条，恢复 {} 个文件，删除 {} 个文件",
        round_index + 1,
        original_len,
        truncate_to,
        result.restored_files.len(),
        result.deleted_files.len()
    );

    // v1.0.410：轮次回退成功 → PostRewind hook（Observer）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::PostRewind,
        Some(session_id.clone()),
    );

    Ok(RewindRoundResultDto {
        success: true,
        round_index,
        restored_message_count: truncate_to,
        restored_files: result.restored_files.clone(),
        deleted_files: result.deleted_files.clone(),
        message: format!(
            "已回退到第 {} 轮聊天之前：对话回退到 {} 条，恢复 {} 个文件，删除 {} 个文件",
            round_index + 1,
            truncate_to,
            result.restored_files.len(),
            result.deleted_files.len()
        ),
    })
}

// =============================================================================
// 会话文件变更（任务完成总结）Tauri Commands
// =============================================================================
// 这些命令服务"任务完成总结"卡片：列出本次会话中被修改的文件，
// 支持逐一查看 diff、一键确认所有修改、一键撤销所有修改或单独撤销某个文件。
// 借鉴 Cursor/Claude Code 的 "Accept/Reject all changes" 交互。

/// 会话内文件变更项（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileChangeDto {
    pub file_path: String,
    pub baseline_checkpoint_id: String,
    /// 变更类型：Added / Modified / Deleted（与基线检查点对比）
    pub diff_type: String,
    /// 本次会话中该文件新增的行数
    pub lines_added: usize,
    /// 本次会话中该文件删除的行数
    pub lines_removed: usize,
}

/// 会话文件 diff（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileDiffDto {
    pub file_path: String,
    pub diff_type: String,
    pub patch: String,
    pub lines_added: usize,
    pub lines_removed: usize,
}

/// 会话文件变更汇总（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChangesDto {
    pub files: Vec<SessionFileChangeDto>,
    pub modified_count: usize,
    pub added_count: usize,
    pub deleted_count: usize,
}

/// 判断某文件是否为"为完成任务临时生成的脚本文件"，应从文件变动列表中过滤。
///
/// 规则（按推荐的通用启发式）：
/// - 路径中含临时目录段（`temp` / `tmp` / `scratch` 等），如 `temp/verify_*.php`；
/// - 文件名带临时/校验性关键字：`temp_` / `tmp_` / `verify_` / `tst_` 前缀，
///   `_temp` / `_tmp` 后缀，或 `.tmp` 扩展名。
fn is_temp_script_file(rel_path: &str) -> bool {
    const TEMP_DIRS: [&str; 3] = ["temp", "tmp", "scratch"];
    const TEMP_PREFIXES: [&str; 4] = ["temp_", "tmp_", "verify_", "tst_"];
    const TEMP_SUFFIXES: [&str; 2] = ["_temp", "_tmp"];

    let norm = rel_path.replace('\\', "/");
    let segments: Vec<&str> = norm.split('/').collect();
    let (dirs, file_name) = segments.split_at(segments.len().saturating_sub(1));
    let file_name = file_name.first().copied().unwrap_or("");
    // 目录段命中临时目录名
    if dirs.iter().any(|d| TEMP_DIRS.contains(d)) {
        return true;
    }
    // 文件名（忽略扩展名）命中临时关键字
    let stem = file_name.split('.').next().unwrap_or(file_name);
    TEMP_PREFIXES.iter().any(|p| stem.starts_with(p))
        || TEMP_SUFFIXES.iter().any(|s| stem.ends_with(s))
        || file_name.ends_with(".tmp")
}

/// 获取本次会话中被修改的文件列表（含基线检查点 ID）
#[tauri::command]
async fn get_session_changes(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<SessionChangesDto, String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let changes = callback.session_changes();

    let mut files = Vec::with_capacity(changes.len());
    let (mut modified_count, mut added_count, mut deleted_count) = (0, 0, 0);

    // 项目根目录：新增文件的行数统计需基于根目录解析相对路径后读磁盘，
    // 不能直接 read(ch.file_path)（ch.file_path 是相对 project_root 的路径，
    // 而 Tauri 进程的工作目录是安装目录，直接读会失败返回 0）
    let project_root = get_project_root(&state).await;

    // 逐个文件判断变更类型（基于基线检查点 vs 当前磁盘），并统计增删行数
    let manager = callback.manager();
    for ch in &changes {
        // 过滤掉为完成任务临时生成的脚本文件（temp/tmp/verify_ 等），不列入变动列表
        if is_temp_script_file(&ch.file_path) {
            tracing::debug!("文件变动列表跳过临时脚本: {}", ch.file_path);
            continue;
        }
        // 优先使用"会话写前基线"（写操作执行前主线程同步捕获，非 git 也可靠）：
        // 对当前磁盘内容做精确 diff，得到增删行数，完全绕开 git/后台快照竞态。
        if let Some(base) = callback.session_baseline(&ch.file_path) {
            if let Ok(Some(diff)) = manager
                .diff_with_session_baseline(&ch.file_path, base.existed, base.content)
                .await
            {
                let diff_type = match diff.diff_type {
                    sinocode_core::checkpoint::FileDiffType::Added => {
                        added_count += 1;
                        "Added".to_string()
                    }
                    sinocode_core::checkpoint::FileDiffType::Deleted => {
                        deleted_count += 1;
                        "Deleted".to_string()
                    }
                    _ => {
                        modified_count += 1;
                        "Modified".to_string()
                    }
                };
                // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
                // 不再对 unified diff 文本逐行反推（会误计 hunk 头 @@ 行及 CRLF 全量替换）
                let (lines_added, lines_removed) = (diff.lines_added, diff.lines_removed);
                files.push(SessionFileChangeDto {
                    file_path: ch.file_path.clone(),
                    baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
                    diff_type,
                    lines_added,
                    lines_removed,
                });
                continue;
            }
        }
        // 本轮"新增"的文件（首次写操作时磁盘上尚不存在）：即使后续又被多次
        // 修改/覆盖，仍应统计为"新增"而非"修改"。
        if ch.was_new {
            added_count += 1;
            // 新增文件：全部行视为新增（行数为当前磁盘内容行数）
            let full_path = if std::path::Path::new(&ch.file_path).is_absolute() {
                ch.file_path.clone()
            } else {
                std::path::Path::new(&project_root)
                    .join(&ch.file_path)
                    .to_string_lossy()
                    .to_string()
            };
            // 若文件已被删除（如验证后清理的临时文件），磁盘读不到行数，
            // 回退到基线检查点快照统计"删除前创建的行数"，避免显示 0
            let mut lines_added = count_physical_file_lines(&full_path);
            if lines_added == 0 {
                if let Ok(cp) = manager.get_checkpoint(&ch.baseline_checkpoint_id).await {
                    lines_added = cp
                        .file_snapshots
                        .iter()
                        .find(|s| s.path == ch.file_path)
                        .and_then(|s| s.content.as_deref())
                        .map(|c| c.lines().count())
                        .unwrap_or(0);
                }
            }
            // 快照也缺失（历史检查点未保存 per-file 快照）时，无法恢复新增文件
            // 的"删除前行数"（新增文件在基线检查点时刻尚不存在，git 树/HEAD 也不含它），
            // 保持 0，避免编译失败的无效引用。
            files.push(SessionFileChangeDto {
                file_path: ch.file_path.clone(),
                baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
                diff_type: "Added".to_string(),
                lines_added,
                lines_removed: 0,
            });
            continue;
        }
        let diff = match manager
            .diff_checkpoint_file_with_current(&ch.baseline_checkpoint_id, &ch.file_path)
            .await
        {
            Ok(d) => d,
            Err(e) => {
                // 基线检查点可能已被清理，跳过该文件但记录日志
                tracing::warn!("获取文件变更类型失败 {}: {}", ch.file_path, e);
                files.push(SessionFileChangeDto {
                    file_path: ch.file_path.clone(),
                    baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
                    diff_type: "Modified".to_string(),
                    lines_added: 0,
                    lines_removed: 0,
                });
                continue;
            }
        };
        let diff_type = match diff.diff_type {
            sinocode_core::checkpoint::FileDiffType::Added => {
                added_count += 1;
                "Added".to_string()
            }
            sinocode_core::checkpoint::FileDiffType::Deleted => {
                deleted_count += 1;
                "Deleted".to_string()
            }
            _ => {
                modified_count += 1;
                "Modified".to_string()
            }
        };
        // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
        // 不再对 unified diff 文本逐行反推（会误计 hunk 头 @@ 行及 CRLF 全量替换）
        let (lines_added, lines_removed) = (diff.lines_added, diff.lines_removed);
        files.push(SessionFileChangeDto {
            file_path: ch.file_path.clone(),
            baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
            diff_type,
            lines_added,
            lines_removed,
        });
    }

    Ok(SessionChangesDto {
        files,
        modified_count,
        added_count,
        deleted_count,
    })
}

/// 获取指定会话文件的 diff（基线检查点 vs 当前磁盘）
#[tauri::command]
async fn diff_session_file(
    state: tauri::State<'_, Arc<AppState>>,
    file_path: String,
) -> Result<SessionFileDiffDto, String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    // 通过会话变更记录找到该文件的基线检查点
    let baseline = callback
        .session_changes()
        .into_iter()
        .find(|c| c.file_path == file_path)
        .ok_or_else(|| format!("文件 {} 不在本次会话的变更记录中", file_path))?
        .baseline_checkpoint_id;

    let manager = callback.manager();
    // 优先使用"会话写前基线"（非 git 也可靠）计算单文件 diff
    let diff = if let Some(base) = callback.session_baseline(&file_path) {
        match manager
            .diff_with_session_baseline(&file_path, base.existed, base.content)
            .await
        {
            Ok(Some(d)) => d,
            _ => manager
                .diff_checkpoint_file_with_current(&baseline, &file_path)
                .await
                .map_err(|e| format!("获取文件 diff 失败: {}", e))?,
        }
    } else {
        manager
            .diff_checkpoint_file_with_current(&baseline, &file_path)
            .await
            .map_err(|e| format!("获取文件 diff 失败: {}", e))?
    };

    let patch = diff.patch.clone().unwrap_or_default();
    // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
    // 不再对 unified diff 文本逐行反推（会误计 hunk 头 @@ 行及 CRLF 全量替换）
    let (lines_added, lines_removed) = (diff.lines_added, diff.lines_removed);

    Ok(SessionFileDiffDto {
        file_path: diff.path.clone(),
        diff_type: format!("{:?}", diff.diff_type),
        patch,
        lines_added,
        lines_removed,
    })
}

/// 撤销本次会话中单个文件的修改（恢复到基线检查点状态）
#[tauri::command]
async fn revert_session_file(
    state: tauri::State<'_, Arc<AppState>>,
    file_path: String,
) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    // 前端可能传入绝对路径/反斜杠，规范化为相对 project_root 的正斜杠路径以匹配记录 key
    let project_root = get_project_root(&state).await;
    let normalized = normalize_session_change_path(&file_path, &project_root);
    let baseline = callback
        .session_changes()
        .into_iter()
        .find(|c| c.file_path == normalized)
        .ok_or_else(|| format!("文件 {} 不在本次会话的变更记录中", normalized))?
        .baseline_checkpoint_id;

    let manager = callback.manager();
    manager
        .revert_checkpoint_file(&baseline, &normalized)
        .await
        .map_err(|e| format!("还原文件失败: {}", e))?;

    // 撤销后移除此文件的变更记录（已回到基线，无需再展示）
    callback.remove_session_change(&normalized);

    tracing::info!("已还原会话文件: {}", file_path);

    // 广播：会话文件变更已更新
    if let Some(handle) = state
        .app_handle
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        let _ = handle.emit(
            "session-changes-updated",
            serde_json::json!({ "action": "revert_file", "file_path": file_path }),
        );
    }

    Ok(())
}

/// 一键撤销本次会话所有文件的修改
#[tauri::command]
async fn revert_all_session_changes(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let changes = callback.session_changes();
    let manager = callback.manager();
    let mut reverted = Vec::new();

    for ch in &changes {
        match manager
            .revert_checkpoint_file(&ch.baseline_checkpoint_id, &ch.file_path)
            .await
        {
            Ok(()) => {
                reverted.push(ch.file_path.clone());
                callback.remove_session_change(&ch.file_path);
            }
            Err(e) => {
                tracing::warn!("撤销文件失败 {}: {}", ch.file_path, e);
            }
        }
    }

    tracing::info!("一键撤销会话文件修改，共 {} 个", reverted.len());

    // 广播：会话文件变更已更新
    if !reverted.is_empty() {
        if let Some(handle) = state
            .app_handle
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let _ = handle.emit(
                "session-changes-updated",
                serde_json::json!({ "action": "revert_all", "files": reverted }),
            );
        }
    }

    Ok(reverted)
}

/// 确认（接受）单个会话文件的修改：从变更记录中移除。
/// 文件内容已保留在磁盘，仅清除跟踪状态。
#[tauri::command]
async fn accept_session_file(
    state: tauri::State<'_, Arc<AppState>>,
    file_path: String,
) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    // 前端可能传入绝对路径/反斜杠，规范化为相对 project_root 的正斜杠路径以匹配记录 key
    let project_root = get_project_root(&state).await;
    let normalized = normalize_session_change_path(&file_path, &project_root);
    callback.remove_session_change(&normalized);
    tracing::info!("已接受会话文件修改: {}", file_path);

    // 广播：会话文件变更已更新（使用原始路径，前端 tab.path 与之匹配）
    if let Some(handle) = state
        .app_handle
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        let _ = handle.emit(
            "session-changes-updated",
            serde_json::json!({ "action": "accept_file", "file_path": file_path }),
        );
    }

    Ok(())
}

/// 确认（接受）本次会话的所有文件修改：清空变更记录。
/// 文件内容已保留在磁盘，仅清除跟踪状态，避免下次总结重复展示。
#[tauri::command]
async fn accept_all_session_changes(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    callback.clear_session_changes();
    tracing::info!("已接受本次会话的所有文件修改（清空变更记录）");

    // 广播：会话文件变更已更新，前端聊天卡片与编辑器 diff 模式同步刷新
    if let Some(handle) = state
        .app_handle
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        let _ = handle.emit(
            "session-changes-updated",
            serde_json::json!({ "action": "accept_all" }),
        );
    }

    Ok(())
}

/// 清除本次会话的文件变更记录（切换会话 / 新会话开始时调用）
#[tauri::command]
async fn clear_session_changes(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    callback.clear_session_changes();
    Ok(())
}

/// 回滚到上一个检查点（同时截断对话历史）
///
/// 回滚最近一次文件修改产生的检查点，恢复文件内容到检查点状态，
/// 并将当前会话的对话历史截断到该检查点对应的轮次之前。
/// 前端"回退到本轮会话之前状态"按钮调用此命令。
#[tauri::command]
async fn rewind_last_checkpoint(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<RewindRoundResultDto, String> {
    // 从当前会话状态读取 session_id（前端无需传递，避免按钮因缺参必崩）
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .ok_or_else(|| "当前没有活动会话，无法回退".to_string())?;
    // 先 clone Arc 释放读锁，避免跨 rewind 文件 I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();

    // 1. 回滚文件到最近一个检查点
    let file_result = manager
        .rewind_last()
        .await
        .map_err(|e| format!("文件回滚失败: {}", e))?;

    // 2. 加载回滚到的检查点，计算对话截断点
    let checkpoint = manager
        .get_checkpoint(&file_result.checkpoint_id)
        .await
        .map_err(|e| format!("读取检查点快照失败: {}", e))?;

    // 截断逻辑同 rewind_to_round：用快照中非 system 消息数 - 1
    let session_visible_count = checkpoint
        .conversation_snapshot
        .iter()
        .filter(|m| {
            m.get("role")
                .and_then(|r| r.as_str())
                .map(|r| r != "system")
                .unwrap_or(false)
        })
        .count();
    let truncate_to = session_visible_count.saturating_sub(1);

    // 3. 加载当前会话并截断
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    let original_len = data.messages.len();
    let effective_truncate = truncate_to.min(original_len);
    let mut new_data = data.clone();
    new_data.messages.truncate(effective_truncate);
    new_data.updated_at = chrono::Utc::now();
    // 清空旧的事件流，避免前端恢复出已回退掉的流式事件
    new_data.events = None;
    state
        .session_store
        .save_data(&new_data)
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    // 4. 同步内存中的当前消息与事件缓存
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        for msg in &new_data.messages {
            messages.push(msg.clone());
        }
    }
    state.current_events.write().await.clear();

    tracing::info!(
        "已回退到上一个检查点：消息 {} -> {} 条，恢复 {} 个文件，删除 {} 个文件",
        original_len,
        effective_truncate,
        file_result.restored_files.len(),
        file_result.deleted_files.len()
    );

    // v1.0.410：回退成功 → PostRewind hook（Observer）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::PostRewind,
        Some(session_id.clone()),
    );

    Ok(RewindRoundResultDto {
        success: true,
        round_index: checkpoint.meta.round_index.unwrap_or(0),
        restored_message_count: effective_truncate,
        restored_files: file_result.restored_files.clone(),
        deleted_files: file_result.deleted_files.clone(),
        message: format!(
            "已回退：对话 {}→{} 条，恢复 {} 个文件，删除 {} 个文件",
            original_len,
            effective_truncate,
            file_result.restored_files.len(),
            file_result.deleted_files.len()
        ),
    })
}

// =============================================================================
// Tauri Commands - 持久化记忆 & 任务树 & 模式状态（借鉴 MiMo-Code）
// =============================================================================
// 这些命令连接前端 GUI 面板（MemoryPanel、TaskTreeView）与核心引擎模块，
// 使新增的 8 个核心模块真正融入产品工作流。

/// 列出持久化记忆条目
///
/// `category` 为 None 时列出所有类别，否则仅列出指定类别。
#[tauri::command]
async fn memory_list(
    state: tauri::State<'_, Arc<AppState>>,
    category: Option<String>,
) -> Result<Vec<MemoryEntry>, String> {
    let store = state.memory_store.read().await;
    let entries = if let Some(cat_str) = category {
        let cat = MemoryCategory::parse_str(&cat_str)
            .ok_or_else(|| format!("无效的记忆类别: {}", cat_str))?;
        store.list_by_category(cat, 500)
    } else {
        // 列出所有类别（合并）
        let mut all = Vec::new();
        for cat in MemoryCategory::all() {
            if let Ok(entries) = store.list_by_category(*cat, 500) {
                all.extend(entries);
            }
        }
        Ok(all)
    }
    .map_err(|e| format!("列出记忆失败: {}", e))?;
    Ok(entries)
}

/// 全文检索持久化记忆（FTS5 + CJK 兜底）
#[tauri::command]
async fn memory_search(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<MemoryEntry>, String> {
    let store = state.memory_store.read().await;
    let results = store
        .search(&query, 50)
        .map_err(|e| format!("搜索记忆失败: {}", e))?;
    Ok(results.into_iter().map(|r| r.entry).collect())
}

/// 添加新的记忆条目
#[tauri::command]
async fn memory_add(
    state: tauri::State<'_, Arc<AppState>>,
    category: String,
    title: String,
    content: String,
    tags: Vec<String>,
) -> Result<MemoryEntry, String> {
    let store = state.memory_store.read().await;
    let cat = MemoryCategory::parse_str(&category)
        .ok_or_else(|| format!("无效的记忆类别: {}", category))?;
    let entry = MemoryEntry {
        id: String::new(),
        category: cat,
        title,
        content,
        task_id: None,
        tags,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        reference_count: 0,
    };
    store.add(entry).map_err(|e| format!("添加记忆失败: {}", e))
}

/// 删除记忆条目
#[tauri::command]
async fn memory_delete(state: tauri::State<'_, Arc<AppState>>, id: String) -> Result<bool, String> {
    let store = state.memory_store.read().await;
    store
        .delete(&id)
        .map_err(|e| format!("删除记忆失败: {}", e))
}

/// 获取当前 Agent 模式（Build/Plan/Compose/Review/Debug）
#[tauri::command]
async fn mode_get(state: tauri::State<'_, Arc<AppState>>) -> Result<AgentMode, String> {
    let ms = state.mode_state.read().await;
    Ok(ms.current)
}

/// 切换 Agent 模式
///
/// 遵循模式状态机的转换规则（如 Build 可转到任意模式，Plan 只能转回 Build 等）。
#[tauri::command]
async fn mode_set(
    state: tauri::State<'_, Arc<AppState>>,
    target: String,
) -> Result<ModeTransition, String> {
    let target_mode =
        AgentMode::parse_str(&target).ok_or_else(|| format!("无效的 Agent 模式: {}", target))?;
    let mut ms = state.mode_state.write().await;
    ms.transition(target_mode)?;
    // 返回最后一条切换记录（transition 在同模式时可能不记录，构造一个返回）
    Ok(ms
        .last_transition()
        .cloned()
        .unwrap_or_else(|| ModeTransition::new(target_mode, target_mode)))
}

/// 获取模式切换历史
#[tauri::command]
async fn mode_history(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ModeTransition>, String> {
    let ms = state.mode_state.read().await;
    Ok(ms.history.clone())
}

/// 列出所有可用的斜杠命令（供前端自动补全，含分类）
#[tauri::command]
async fn slash_commands_list() -> Result<Vec<sinocode_core::slash_commands::CommandInfo>, String> {
    Ok(sinocode_core::slash_commands::list_commands_with_category())
}

/// 临时脚本过滤判定测试
#[cfg(test)]
mod is_temp_script_file_tests {
    use super::is_temp_script_file;

    #[test]
    fn filters_by_temp_directory() {
        assert!(is_temp_script_file("temp/verify_1.php"));
        assert!(is_temp_script_file("scripts/tmp/probe.py"));
        assert!(is_temp_script_file("scratch/helper.sh"));
    }

    #[test]
    fn filters_by_temp_filename_keywords() {
        assert!(is_temp_script_file("temp_check.sh"));
        assert!(is_temp_script_file("tmp_import.py"));
        assert!(is_temp_script_file("verify_counter.ts"));
        assert!(is_temp_script_file("probe_tmp.py"));
        assert!(is_temp_script_file("data.tmp"));
    }

    #[test]
    fn keeps_real_source_files() {
        assert!(!is_temp_script_file("src/main.rs"));
        assert!(!is_temp_script_file("src/utils/helpers.rs"));
        assert!(!is_temp_script_file("src/auth/verify.rs")); // 文件名"verify"带 verify_ 前缀才命中
        assert!(!is_temp_script_file("tests/test_auth.rs"));
        assert!(!is_temp_script_file("webpack.config.js"));
        assert!(!is_temp_script_file("README.md"));
    }
}

/// 统计磁盘上真实文件的行数（用于"新增文件"的增行统计）；读取失败按 0 计。
fn count_physical_file_lines(path: &str) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

// =============================================================================
// Tauri 应用入口
// =============================================================================

/// 格式化当前 ISO 周为 "YYYY-Www" 字符串（如 "2026-W28"）
fn format_current_week() -> String {
    let now = chrono::Utc::now();
    let iso_week = now.iso_week();
    format!("{}-W{:02}", iso_week.year(), iso_week.week())
}

/// 清理超过指定周数的旧日志文件
///
/// 扫描日志目录，解析文件名中的 ISO 周份信息（app_YYYY-Www.log），
/// 删除超过 `max_weeks` 周的日志文件。
/// 同时也清理旧的 app.log 文件（无周份信息的旧格式日志）。
fn clean_old_logs(log_dir: &std::path::Path, max_weeks: u32) {
    let now = chrono::Utc::now();
    let current_iso = now.iso_week();
    let current_year = current_iso.year();
    let current_week = current_iso.week() as i32;

    let mut cleaned = 0;
    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // 匹配 app_YYYY-Www.log 格式
            if let Some(week_part) = name
                .strip_prefix("app_")
                .and_then(|s| s.strip_suffix(".log"))
            {
                // 解析 YYYY-Www
                let parts: Vec<&str> = week_part.split('-').collect();
                if parts.len() == 2 {
                    if let (Ok(year), Ok(week)) = (
                        parts[0].parse::<i32>(),
                        parts[1].trim_start_matches('W').parse::<i32>(),
                    ) {
                        // 计算与当前周的差值
                        let week_diff = (current_year - year) * 52 + (current_week - week);
                        if week_diff > max_weeks as i32 {
                            if let Err(e) = std::fs::remove_file(entry.path()) {
                                eprintln!("清理旧日志失败 {:?}: {}", entry.path(), e);
                            } else {
                                cleaned += 1;
                            }
                        }
                    }
                }
            }
            // 清理旧格式日志文件（app.log，无周份前缀）
            else if name == "app.log" {
                // 检查文件修改时间，超过 max_weeks 周的删除
                if let Ok(metadata) = entry.metadata() {
                    if let Ok(modified) = metadata.modified() {
                        let modified_chrono: chrono::DateTime<chrono::Utc> = modified.into();
                        let age = now.signed_duration_since(modified_chrono);
                        if age.num_seconds() > (max_weeks as i64) * 7 * 24 * 3600 {
                            let _ = std::fs::remove_file(entry.path());
                            cleaned += 1;
                        }
                    }
                }
            }
        }
    }
    if cleaned > 0 {
        eprintln!("已清理 {} 个超过 {} 周的旧日志文件", cleaned, max_weeks);
    }
}

pub fn run() {
    // CnCoder→SinoCode 更名迁移（env 回落 + 目录改名），必须最先执行
    sinocode_core::legacy_compat::run_startup_migrations();

    // v1.0.369: 解析命令行参数 --project-root PATH，用于"在新窗口中打开历史项目"。
    // 新进程启动时带此参数，跳过"second_instance 不恢复项目"的空态，直接加载目标项目。
    let cli_project_root: Option<String> = std::env::args()
        .collect::<Vec<_>>()
        .windows(2)
        .find(|w| w[0] == "--project-root")
        .map(|w| w[1].clone());
    if let Some(p) = &cli_project_root {
        tracing::info!("命令行 --project-root: {}", p);
    }

    // 修正代理环境变量：系统代理环境变量可能存在格式错误（如 http://http://127.0.0.1:port），
    // reqwest 会读取这些变量并失败，需要在应用启动时修正
    for key in &["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        if let Ok(val) = std::env::var(key) {
            let fixed = val
                .replace("http://http://", "http://")
                .replace("https://https://", "https://");
            if fixed != val {
                std::env::set_var(key, &fixed);
                tracing::warn!("修正代理环境变量 {}: {} -> {}", key, val, fixed);
            }
        }
    }

    // ── Windows 错误模式设置 ──
    // 设置 SEM_NOGPFAULTERRORBOX 防止 Windows 显示"程序已停止工作"对话框。
    // 这不会阻止进程崩溃，但会阻止用户看到错误对话框。
    // 必须在任何可能崩溃的代码之前设置。
    // 使用直接 FFI 而非 windows crate，因为不同版本的 windows crate 中 API 位置不同。
    #[cfg(target_os = "windows")]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetErrorMode(uMode: u32) -> u32;
        }
        const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
        // SAFETY: SetErrorMode 是线程安全的 Windows API 调用
        unsafe {
            SetErrorMode(SEM_NOGPFAULTERRORBOX);
        }
    }

    // ── WebView2 稳定化配置（v4 精简方案） ──
    //
    // v1.0.19~v1.0.24 反复验证：无论是否安装 VEH、无论参数如何组合，
    // 程序仍会在约 50 秒发生 0xE0000008 (EXCEPTION_ABORT) 崩溃。
    // 崩溃日志始终是固定模式：0x8001010D (RPC_E_SERVERCALL_RETRYLATER)
    // → 0xE0000008，即 WebView2 渲染进程无响应 → COM RPC 超时 → abort。
    //
    // 根因：渲染进程不稳定。v3 方案中 --disable-features=VizDisplayCompositor
    // 在较新 WebView2 中会破坏显示合成（该特性已是 Chromium 核心，不可禁用），
    // 配合 --num-raster-threads=1、--renderer-process-limit=1、Crashpad/
    // RendererCodeIntegrity 禁用等激进参数，进一步削弱渲染/崩溃处理，导致
    // 渲染进程卡死、RPC 超时、最后 abort。
    //
    // 修复策略（v4）：
    // 1. 移除 --disable-features=VizDisplayCompositor（Chromium 核心，禁用会崩塌）
    // 2. 移除 --disable-features=Crashpad / RendererCodeIntegrity（崩溃处理必须保留）
    // 3. 移除 --num-raster-threads=1 / --renderer-process-limit=1（过度限制渲染能力）
    // 4. 移除 --disable-backgrounding-occluded-windows / --disable-renderer-backgrounding
    //    / --disable-background-networking（不必要的限制）
    // 5. 移除 --no-experiments / --disable-field-trial-config（不影响稳定性）
    // 6. 保留 --disable-gpu + --disable-accelerated-2d-canvas +
    //    --disable-accelerated-video-decode（防 GPU 驱动崩溃）
    // 7. 保留 --disable-sync / --disable-extensions / --disable-component-update
    //    （降低后台网络与扩展风险）
    //
    // 使用 WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS 环境变量。
    {
        let additional_flags = "--disable-gpu --disable-accelerated-2d-canvas --disable-accelerated-video-decode --disable-sync --disable-extensions --disable-component-update --disable-background-networking";
        let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        if !existing.contains("--disable-gpu") {
            let new_val = if existing.is_empty() {
                additional_flags.to_string()
            } else {
                format!("{} {}", existing, additional_flags)
            };
            std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", new_val);
            eprintln!(
                "[sinocode] WebView2 稳定化配置 v4 已启用: {}",
                additional_flags
            );
        }
    }

    // 初始化日志系统：按周轮转日志文件，保留最近 30 周
    // 日志文件命名：app_YYYY-Www.log（如 app_2026-W28.log）
    // 启动时自动清理超过 30 周的旧日志文件
    //
    // 日志级别说明：
    // - 使用 "error" 级别：只记录 ERROR 和更高级别的日志
    // - 普通 DEBUG/INFO/WARN 日志不记录，避免日志文件膨胀
    // - 程序崩溃等关键问题通过 panic hook 和 VEH 直接写入 crash.log
    {
        let log_dir = dirs::data_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("sinocode")
            .join("logs");
        let _ = std::fs::create_dir_all(&log_dir);

        // 清理超过 30 周的旧日志文件
        clean_old_logs(&log_dir, 30);

        // 当前周的日志文件名
        let week_str = format_current_week();
        let log_path = log_dir.join(format!("app_{}.log", week_str));

        let log_path_for_writer = log_path.clone();
        let file_appender = tracing_subscriber::fmt::layer()
            .with_writer(move || -> Box<dyn std::io::Write + Send + 'static> {
                match std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path_for_writer)
                {
                    Ok(file) => Box::new(file),
                    Err(e) => {
                        eprintln!(
                            "无法打开日志文件 {:?}: {}，回退到 stderr",
                            log_path_for_writer, e
                        );
                        Box::new(std::io::stderr())
                    }
                }
            })
            .with_ansi(false)
            .with_target(true);

        // 使用环境变量 RUST_LOG 控制日志级别，默认为 ERROR 级别
        // - ERROR: 记录错误日志
        // - WARN: 记录警告
        // - INFO: 记录关键运行信息
        // - DEBUG/TRACE: 通过 RUST_LOG=debug 或 trace 开启
        let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("error"));

        // 使用 per-layer filtering 确保每个 layer 都按环境变量过滤
        tracing_subscriber::registry()
            .with(file_appender.with_filter(env_filter.clone()))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_target(false)
                    .with_filter(env_filter),
            )
            .init();
        tracing::info!("日志系统已初始化，当前日志文件: {:?}", log_path);

        // ── 全局 panic hook ──
        // 设置自定义 panic hook，将 panic 信息写入日志文件。
        // 默认情况下，release 模式（windows_subsystem = "windows"）的 panic 信息
        // 只输出到 stderr，而 stderr 在无控制台窗口时丢失，导致闪退无任何记录。
        //
        // 关键：即使 panic = "unwind"，主线程 panic 仍会终止进程。
        // 且 tracing 缓冲可能来不及刷盘，因此额外用同步 I/O 写入 crash.log。
        //
        // 重要：panic hook 中必须避免任何可能导致二次 panic 的操作：
        // - 使用 catch_unwind 包裹所有可能 panic 的代码
        // - 不使用 Backtrace::capture()（堆分配可能在已损坏的堆上 panic）
        // - 在 catch_unwind 外部不使用任何堆分配操作（如 format!）
        // - 双重 panic 的回退路径使用栈上固定缓冲区
        {
            let default_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                // 使用 catch_unwind 包裹可能 panic 的代码（如 format!、to_string() 等堆分配操作）
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let loc = info.location();
                    let payload = info
                        .payload()
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| info.payload().downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "(non-string panic payload)".to_string());

                    if let Some(loc) = loc {
                        eprintln!(
                            "PANIC: {}:{}:{} {}",
                            loc.file(),
                            loc.line(),
                            loc.column(),
                            payload
                        );
                        tracing::error!(
                            "PANIC: {}:{}:{} {}",
                            loc.file(),
                            loc.line(),
                            loc.column(),
                            payload
                        );
                    } else {
                        eprintln!("PANIC: {}", payload);
                        tracing::error!("PANIC: {}", payload);
                    }

                    // v1.0.323：强制捕获 backtrace 写入日志。release 构建默认无 RUST_BACKTRACE，
                    // 此前时间类 panic（如 "overflow when subtracting duration from instant"）
                    // 只能看到 std 库帧、无法定位用户代码调用点，排查极困难。
                    // force_capture 不依赖环境变量；整体已在 catch_unwind 内，截断长度防日志爆炸。
                    let bt = std::backtrace::Backtrace::force_capture().to_string();
                    const MAX_BT_CHARS: usize = 6000;
                    let bt: String = bt.chars().take(MAX_BT_CHARS).collect();
                    eprintln!("PANIC backtrace:\n{}", bt);
                    tracing::error!("PANIC backtrace:\n{}", bt);
                }));

                // 如果 panic hook 内部发生了 panic（双重 panic），使用 eprintln 输出回退消息
                if result.is_err() {
                    eprintln!("DOUBLE_PANIC: panic hook crashed");
                }

                // 安全地调用默认 hook（如果失败则忽略）
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    default_hook(info);
                }));
            }));
            tracing::debug!("全局 panic hook 已安装");
        }
    }

    // ── 运行时前置初始化（G17 权限加固 + G18 启动打点 + G20 配置重载回调） ──
    // 借鉴 jcode 启动流程：在日志系统就绪后、业务逻辑前执行一键加固和打点
    sinocode_core::init_runtime_prerequisites("gui");

    // ── 启动后台会话备份清理任务（G19） ──
    // 每小时清理一次 ~/.sinocode/sessions/ 下的过期 .bak 备份
    // 注意：必须在 Tauri setup 钩子内通过 tauri::async_runtime::spawn 启动，
    // 因为 setup 钩子是同步闭包，不在 Tokio runtime guard 上下文中，
    // 直接调用 tokio::spawn 会 panic（"there is no reactor running"）。
    let sessions_dir_for_setup = dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".sinocode")
        .join("sessions");

    // 在阻塞上下文中初始化 AppState
    //
    // Bug Critical 修复：原先 `AppState::new()` 失败时调用 `std::process::exit(1)`
    // 会让 GUI 直接崩溃。`AppState::new()` 内部所有可失败点都已添加降级兜底
    // （SessionStore 降级到 temp_dir、PersistentMemoryStore 降级到内存模式等），
    // 理论上不再返回 Err。
    //
    // R11-F6: 若未来代码改动引入新的失败路径导致 Err 返回，此处 panic 会让进程崩溃。
    // 这是故意的开发期诊断手段：比静默 exit 更易定位（panic 带完整 backtrace）。
    // 生产环境若触发此路径，用户需查看日志文件排查根因。
    // 检测是否为第二个窗口实例：若已有窗口在运行，本次启动不恢复其项目，
    // 直接显示空项目状态（仅第一个窗口恢复上一次关闭时的项目）
    let is_second_instance = instance::is_second_instance();
    let app_state = tauri::async_runtime::block_on(async {
        AppState::new(is_second_instance).await.unwrap_or_else(|e| {
            tracing::error!("AppState::new() 返回错误（理论上不应发生）: {}", e);
            panic!("AppState::new() 返回错误且未走降级路径: {}", e);
        })
    });

    // R-v1.0.309: 启动时自动初始化飞书（配置已启用则连接 WS）
    {
        let bridge = app_state.feishu_bridge.clone();
        let cfg = tauri::async_runtime::block_on(async { app_state.config.read().await.clone() });
        let fc = feishu::FeishuConfig {
            enabled: cfg.general.feishu_enabled,
            app_id: cfg.general.feishu_app_id.clone(),
            app_secret: cfg.general.feishu_app_secret.clone(),
            target_open_id: cfg.general.feishu_target_open_id.clone(),
            timeout_minutes: cfg.general.feishu_timeout_minutes,
        };
        if fc.enabled && !fc.app_id.is_empty() && !fc.app_secret.is_empty() {
            // v1.0.410：此处仍在 Tauri setup 同步闭包内，裸 tokio::spawn 没有
            // reactor guard 会 panic（与 1.0.409 闪退同根；飞书启用用户必现）。
            tauri::async_runtime::spawn(async move {
                bridge.reload_config(fc).await;
                tracing::info!("[feishu] auto-init on app start");
            });
        }
    }

    // =============================================================================
    // 系统通知与声音提醒（v1.0.376：统一后端命令，绕过 tauri-plugin-notification 的静默失败）
    // =============================================================================

    /// 发送系统通知 + 播放声音（一个命令搞定两件事）
    ///
    /// Windows：通过 PowerShell 内联脚本调用 WinRT ToastNotificationManager 发 toast
    ///         + System.Media.SystemSounds 播系统提示音
    ///         AUMID 统一为 com.cncoder.app（与 setup 里 SetCurrentProcessExplicitAppUserModelID 一致）
    /// macOS：  osascript + afplay
    /// Linux：  notify-send + paplay
    ///
    /// 为什么绕过 tauri-plugin-notification：
    ///   实测发现 plugin:notification|notify 在 Windows 上调用时静默失败（不弹 toast，
    ///   也不报错）。根因可能是 plugin 内部对 WinRT toast 的模板选择或图标加载有兼容性问题。
    ///   直接调用 WinRT ToastNotificationManager.CreateToastNotifier(AUMID).Show(toast)
    ///   在 PowerShell 里已验证可靠工作，且可与声音播放合并为一条命令。
    #[tauri::command]
    async fn show_system_notification(
        title: String,
        body: String,
        sound_type: Option<String>,
    ) -> Result<(), String> {
        let sound = sound_type.unwrap_or_else(|| "beep".to_string());

        #[cfg(target_os = "windows")]
        {
            // 构建 PowerShell 内联命令：WinRT toast + System.Media 声音
            // 注意：title/body 里的单引号要转义，避免 PowerShell 字符串断裂
            let title_escaped = title.replace('\'', "''");
            let body_escaped = body.replace('\'', "''");
            let sound_ps = match sound.as_str() {
                "task_complete" => "[System.Media.SystemSounds]::Asterisk.Play()",
                "question" => "[System.Media.SystemSounds]::Question.Play()",
                _ => "[System.Media.SystemSounds]::Beep.Play()",
            };
            let ps = format!(
                r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument,Windows.Data.Xml.Dom,ContentType=WindowsRuntime] | Out-Null
$t = '<toast><visual><binding template="ToastText02"><text id="1">{title}</text><text id="2">{body}</text></binding></visual></toast>'
$x = [Windows.Data.Xml.Dom.XmlDocument]::new()
$x.LoadXml($t)
$toast = [Windows.UI.Notifications.ToastNotification]::new($x)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('com.cncoder.app').Show($toast)
Start-Sleep -Milliseconds 300
{sound}
"#,
                title = title_escaped,
                body = body_escaped,
                sound = sound_ps,
            );

            // spawn 子进程异步执行，不阻塞前端
            // R-v1.0.384：必须附加 CREATE_NO_WINDOW，否则每次通知都会先闪一个
            // PowerShell 控制台黑窗再弹 Toast（用户明确反馈）。
            #[cfg(target_os = "windows")]
            use std::os::windows::process::CommandExt;
            match std::process::Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    &ps,
                ])
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .spawn()
            {
                Ok(_) => {
                    tracing::info!("show_system_notification: toast + sound({}) sent OK", sound)
                }
                Err(e) => {
                    tracing::warn!("show_system_notification: spawn failed: {}", e);
                    return Err(format!("spawn PowerShell 失败: {}", e));
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            // macOS: osascript 发通知 + afplay 播声音
            let _ = std::process::Command::new("osascript")
                .args([
                    "-e",
                    &format!("display notification \"{}\" with title \"{}\"", body, title),
                ])
                .spawn();
            let sound_file = match sound.as_str() {
                "task_complete" => "/System/Library/Sounds/Glass.aiff",
                "question" => "/System/Library/Sounds/Question.aiff",
                _ => "/System/Library/Sounds/Blow.aiff",
            };
            let _ = std::process::Command::new("afplay").arg(sound_file).spawn();
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            // Linux: notify-send + paplay
            let _ = std::process::Command::new("notify-send")
                .args(["-u", "normal", &title, &body])
                .spawn();
            let sound_file = match sound.as_str() {
                "task_complete" => "/usr/share/sounds/freedesktop/stereo/complete.oga",
                "question" => "/usr/share/sounds/freedesktop/stereo/question.oga",
                _ => "/usr/share/sounds/freedesktop/stereo/bell.oga",
            };
            let _ = std::process::Command::new("paplay").arg(sound_file).spawn();
        }

        Ok(())
    }

    /// 播放系统提示音（保留兼容，内部转调 show_system_notification）
    #[tauri::command]
    async fn play_system_sound(sound_type: String) -> Result<(), String> {
        show_system_notification("".to_string(), "".to_string(), Some(sound_type)).await
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // G6: 在 setup 钩子中延迟注入 AppHandle 到 AppState，
        // 使配置热重载任务可以 emit "config-reloaded" 事件到前端
        .setup({
            let app_state_for_setup = app_state.clone();
            let sessions_dir = sessions_dir_for_setup.clone();
            let cli_open_path = cli_project_root.clone();
            move |app| {
                app_state_for_setup.set_app_handle(app.handle().clone());

                // v1.0.371: 注册本窗口到跨进程注册表
                // 初始 project_root 从 AppState 读（可能是 "." 占位），set_config("project_root") 时会 update
                {
                    let current_root = app_state_for_setup.project_root.blocking_read().clone();
                    if let Some(win) = app.get_webview_window("main") {
                        #[cfg(target_os = "windows")]
                        let hwnd = win.hwnd().map(|h| h.0 as isize).unwrap_or(0);
                        #[cfg(not(target_os = "windows"))]
                        let hwnd = 0isize;
                        window_registry::register_window(
                            current_root.clone(),
                            hwnd,
                            "main".to_string(),
                        );
                        tracing::info!(
                            "窗口已注册: pid={} project_root={} hwnd={}",
                            std::process::id(),
                            current_root,
                            hwnd
                        );

                        // v1.0.371: 启动时设置初始窗口标题
                        // 有有效项目路径 → 文件夹名-SinoCode；没有 → 请打开项目或文件夹-SinoCode
                        let initial_title = if current_root.is_empty()
                            || current_root == "."
                            || current_root == "./"
                        {
                            "请打开项目或文件夹-SinoCode".to_string()
                        } else {
                            let folder = std::path::Path::new(&current_root)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("项目");
                            format!("{}-SinoCode", folder)
                        };
                        let _ = win.set_title(&initial_title);
                    }
                }

                // v1.0.369: 如果启动时带了 --project-root 参数（由 launch_new_window command 启动的新进程），
                // emit event 让前端启动后自动调 set_config("project_root")，复用完整的项目切换逻辑。
                // 这样后端 0 代码重复，set_config 里的 reload_plugin_runtime / 清空会话 / 重置 sandbox 全部复用。
                // 注意：Tauri setup 钩子 emit 发生在 React useEffect 注册 listener 之前，会丢失事件！
                // 解决方案：① 存到 AppState 作为兜底 ② spawn 异步任务延迟发送 + 重发。
                if let Some(path) = cli_open_path.as_ref() {
                    let handle = app.handle().clone();
                    let p = path.clone();
                    let app_state = app_state_for_setup.clone();

                    // 兜底：存到 AppState，前端 mount 后可主动 query
                    // 注意：AppState::cli_pending_project_root 是 Arc<RwLock<Option<String>>>
                    {
                        let mut pending = app_state.cli_pending_project_root.blocking_write();
                        *pending = Some(p.clone());
                    }

                    tracing::info!(
                        "setup 发现 --project-root，已写入 AppState 并将延迟 emit: {}",
                        p
                    );
                    tauri::async_runtime::spawn(async move {
                        // 1.5s 后第一次 emit（给 React useEffect listen 注册时间）
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                        tracing::info!("emit app-start-open-project (1/2): {}", p);
                        let _ = handle.emit("app-start-open-project", p.clone());
                        // 2.5s 后再 emit 一次（防止第一次因初始化时序问题丢包）
                        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
                        tracing::info!("emit app-start-open-project (2/2): {}", p);
                        let _ = handle.emit("app-start-open-project", p.clone());
                    });
                }

                // #10 索引失效事件：订阅 fs 变更，repo_map 变化时 emit "repo_map_invalidated"
                fs_watch::spawn_repo_map_watcher(
                    app.handle().clone(),
                    std::sync::Arc::new(app_state_for_setup.clone()),
                );

                // 用户 MCP 空闲回收任务：每 20s 扫描，空闲超时自动停用子进程。
                // 关键：Tauri setup 闭包内没有 Tokio reactor guard，直接 tokio::spawn
                // 会 panic（"there is no reactor running"）导致 GUI 打开即闪退，
                // 必须用 tauri::async_runtime::spawn 派发到 Tauri 内部 runtime。
                let lazy_reaper = app_state_for_setup.lazy_mcp.clone();
                let lazy_registry = app_state_for_setup.executor.registry().clone();
                let lazy_clients = app_state_for_setup.mcp_clients.clone();
                tauri::async_runtime::spawn(async move {
                    lazy_reaper.reap_loop(lazy_registry, lazy_clients).await;
                });

                // 加载持久化的 MCP 服务器配置（按需模式：启动不拉起子进程）
                let app_state_mcp = app_state_for_setup.clone();
                tauri::async_runtime::spawn(async move {
                    let configs = load_mcp_configs().await;
                    tracing::info!(
                        "加载 {} 个持久化 MCP 服务器配置（按需模式：启用项不启动，首次调用冷启动）",
                        configs.len()
                    );
                    // 全量同步到按需中枢（停用项不入表；已删除项若运行中会被停止）
                    app_state_mcp
                        .lazy_mcp
                        .set_configs(
                            configs.clone(),
                            app_state_mcp.executor.registry(),
                            &app_state_mcp.mcp_clients,
                        )
                        .await;

                    // 缓存预热：启用但本地无新鲜 schema 缓存的服务器，一次性
                    // 拉起 → list_tools → 写缓存 → 立即停止，让首轮对话就能看到工具。
                    // 预热失败只 warn（服务器未运行时模型看不到其工具，不阻断启动）。
                    for config in configs.into_iter().filter(|c| c.auto_connect) {
                        let cache = sinocode_tools::mcp::McpSchemaCache::load();
                        if cache.get(&config.name).is_some() {
                            continue;
                        }
                        tracing::info!("按需 MCP '{}' 无 schema 缓存，后台预热中…", config.name);
                        let mut client = McpClient::new(config.clone());
                        client.set_server_name(config.name.clone());
                        let warmed = match tokio::time::timeout(
                            std::time::Duration::from_secs(30),
                            client.start(),
                        )
                        .await
                        {
                            Ok(Ok(())) => {
                                match tokio::time::timeout(
                                    std::time::Duration::from_secs(30),
                                    client.list_tools(),
                                )
                                .await
                                {
                                    Ok(Ok(tools)) => {
                                        let count = tools.len();
                                        let mut cache = sinocode_tools::mcp::McpSchemaCache::load();
                                        cache.set(&config.name, tools);
                                        cache.save();
                                        tracing::info!(
                                            "按需 MCP '{}' schema 预热完成（{} 个工具），已停止",
                                            config.name,
                                            count
                                        );
                                        true
                                    }
                                    Ok(Err(e)) => {
                                        tracing::warn!(
                                            "按需 MCP '{}' 预热 list_tools 失败: {}",
                                            config.name,
                                            e
                                        );
                                        false
                                    }
                                    Err(_) => {
                                        tracing::warn!(
                                            "按需 MCP '{}' 预热 list_tools 超时",
                                            config.name
                                        );
                                        false
                                    }
                                }
                            }
                            Ok(Err(e)) => {
                                tracing::warn!("按需 MCP '{}' 预热启动失败: {}", config.name, e);
                                false
                            }
                            Err(_) => {
                                tracing::warn!("按需 MCP '{}' 预热启动超时", config.name);
                                false
                            }
                        };
                        let _ = warmed;
                        let _ = client.stop().await;
                    }
                });

                // 插件包声明的 MCP 服务器调和（非按需自动连接 / 按需生成懒连接表）。
                // 在内置 MCP 配置连接任务之后执行，确保用户同名配置优先判定准确。
                let app_state_plugin_mcp = app_state_for_setup.clone();
                tauri::async_runtime::spawn(async move {
                    let project_root = app_state_plugin_mcp.project_root.read().await.clone();
                    reconcile_plugin_mcp(&app_state_plugin_mcp, &project_root).await;
                });

                // G19: 启动会话备份清理任务（每小时一次）
                //
                // 注意：Tauri setup 钩子是同步闭包，不在 Tokio runtime guard 上下文中，
                // 直接调用 tokio::spawn 会 panic（"there is no reactor running"）。
                // 必须使用 tauri::async_runtime::spawn，它通过全局 runtime handle
                // 在任意上下文中派发任务到 Tauri 内部的 Tokio runtime。
                if sessions_dir.exists() {
                    tauri::async_runtime::spawn(async move {
                        let interval_secs = 3600u64;
                        // 启动时先清理一次（强制清理，跳过速率限制）
                        let pruned =
                            sinocode_core::session_backup_pruning::force_prune(&sessions_dir);
                        if pruned > 0 {
                            tracing::info!(
                                "[session_backup_pruning] 启动清理: 删除 {} 个过期备份",
                                pruned
                            );
                        }
                        loop {
                            tokio::time::sleep(std::time::Duration::from_secs(interval_secs)).await;
                            // 周期清理使用带速率限制的版本
                            let pruned =
                                sinocode_core::session_backup_pruning::prune_old_session_backups(
                                    &sessions_dir,
                                );
                            if pruned > 0 {
                                tracing::info!(
                                    "[session_backup_pruning] 周期清理: 删除 {} 个过期备份",
                                    pruned
                                );
                            }
                        }
                    });
                    tracing::debug!("会话备份清理任务已启动（每小时一次）");
                }

                // 后台压缩超大历史会话文件（消除历史的 StateChanged 事件膨胀导致的 258MB 级文件，
                // 使启动时 get_session/get_dashboard_stats 不再全量反序列化海量事件）
                if sessions_dir_for_setup.exists() {
                    let compact_store = app_state_for_setup.session_store.clone();
                    let compact_dir = sessions_dir_for_setup.clone();
                    tauri::async_runtime::spawn(async move {
                        // 延迟 1.5s，让窗口/UI 先完成首帧渲染，避免与启动抢 CPU
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                        compact_large_session_files(compact_store, &compact_dir).await;
                    });
                    tracing::debug!("后台会话压缩任务已启动");
                }

                // 原生窗口标题：SinoCode - AI编码助手-v版本号
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_title(&format!(
                        "SinoCode - AI编码助手-v{}",
                        env!("CARGO_PKG_VERSION")
                    ));
                }

                // Windows：为 toast 通知显式设置进程 AppUserModelID（AUMID）。
                // Tauri 的通知插件在 Windows 上调用 WinRT ToastNotificationManager 时，
                // 要求进程已设置 AUMID，否则 toast 通知静默失败（不弹出右下角气泡）。
                #[cfg(target_os = "windows")]
                {
                    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
                    // 与 tauri.conf.json 中安装后注册的 AUMID 保持一致
                    let aumid = "com.cncoder.app";
                    // 编码为 UTF-16 空结尾字符串
                    let mut utf16: Vec<u16> = aumid.encode_utf16().collect();
                    utf16.push(0);
                    let hr = unsafe {
                        SetCurrentProcessExplicitAppUserModelID(windows::core::PCWSTR::from_raw(
                            utf16.as_ptr(),
                        ))
                    };
                    if hr.is_ok() {
                        tracing::info!("已设置 Windows toast 通知 AUMID: {}", aumid);
                    } else {
                        tracing::warn!("设置 Windows toast 通知 AUMID 失败: {}", hr.err().unwrap());
                    }
                }
                Ok(())
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Focused(focused) = event {
                tracing::debug!("窗口焦点变化: focused={}", focused);
            }
            // 拦截窗口关闭事件，弹出确认对话框
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let win = window.clone();
                use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
                // .dialog().message() 返回 MessageDialogBuilder，其 .show() 是回调式（非 async）
                window
                    .dialog()
                    .message("确定要关闭 SinoCode 吗？")
                    .title("确认关闭")
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "关闭".to_string(),
                        "取消".to_string(),
                    ))
                    .kind(MessageDialogKind::Warning)
                    .show(move |confirmed| {
                        if confirmed {
                            // v1.0.371: 先从跨进程注册表反注册
                            window_registry::unregister_window();
                            tracing::info!("窗口已从注册表反注册");

                            // 先 abort 推理任务，避免任务在窗口销毁后继续运行
                            // 可能导致半写入文件或未完成的 git 操作
                            // 获取 Arc 的克隆，确保在 spawn 中不会借用 win
                            let app_state: Arc<AppState> = (*win.state::<Arc<AppState>>()).clone();

                            // G4: 停止配置热重载监听，释放 ConfigWatcher 及其 reload 任务
                            // 必须在清理 agent_handle / mcp_clients 之前调用，确保
                            // reload 任务不再持有 Arc<AppState> 引用，使 AppState 可被释放
                            app_state.stop_config_watcher();

                            // 保存当前会话的 context_snapshot
                            // 在窗口关闭前保存，确保下次打开时能恢复上下文状态
                            let app_state_clone = app_state.clone();
                            let current_session_id = app_state.current_session_id.clone();
                            let current_messages = app_state.current_messages.clone();
                            let current_events = app_state.current_events.clone();
                            let session_store = app_state.session_store.clone();
                            let mcp_clients = app_state.mcp_clients.clone();
                            let agent_handle_for_close = app_state.agent_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Some(sid) = current_session_id.read().await.clone() {
                                    if !sid.is_empty() {
                                        let ctx_snapshot = {
                                            let ctx_guard =
                                                app_state_clone.context_snapshot.read().await;
                                            ctx_guard.clone()
                                        };
                                        let messages_snapshot =
                                            current_messages.read().await.clone();
                                        let events_snapshot = current_events.read().await.clone();
                                        let existing = match session_store.load(&sid).await {
                                            Ok(d) => Some(d),
                                            Err(e) => {
                                                tracing::warn!("窗口关闭时加载会话数据失败: {}", e);
                                                None
                                            }
                                        };
                                        // v1.0.438：项目根在闭包外取好（`or_else` 内不能 await）。
                                        // 用 app_state_clone —— 直接用 app_state 会把整个
                                        // Arc 移进闭包，导致后续 app_state 的使用全部报错。
                                        let close_project_root = {
                                            let n =
                                                sinocode_core::session_store::normalize_project_root(
                                                    app_state_clone.project_root.read().await.as_str(),
                                                );
                                            if n.is_empty() { None } else { Some(n) }
                                        };
                                        let session_data =
                                            sinocode_core::session_store::SessionData {
                                                id: sid,
                                                title: existing
                                                    .as_ref()
                                                    .and_then(|d| d.title.clone()),
                                                created_at: existing
                                                    .as_ref()
                                                    .map(|d| d.created_at)
                                                    .unwrap_or_else(chrono::Utc::now),
                                                updated_at: chrono::Utc::now(),
                                                status:
                                                    sinocode_core::session::SessionStatus::Completed,
                                                config: existing
                                                    .as_ref()
                                                    .map(|d| d.config.clone())
                                                    .unwrap_or_default(),
                                                messages: messages_snapshot,
                                                snapshots: existing
                                                    .as_ref()
                                                    .map(|d| d.snapshots.clone())
                                                    .unwrap_or_default(),
                                                snapshot_index: existing
                                                    .as_ref()
                                                    .map(|d| d.snapshot_index)
                                                    .unwrap_or(0),
                                                events: if events_snapshot.is_empty() {
                                                    None
                                                } else {
                                                    Some(clean_persist_events(events_snapshot))
                                                },
                                                parent_session_id: existing
                                                    .as_ref()
                                                    .and_then(|d| d.parent_session_id.clone()),
                                                agent_loop_state: None,
                                                model: existing
                                                    .as_ref()
                                                    .and_then(|d| d.model.clone()),
                                                interrupt_reason: existing
                                                    .as_ref()
                                                    .and_then(|d| d.interrupt_reason.clone()),
                                                context_snapshot: ctx_snapshot,
                                                iteration_count: existing
                                                    .as_ref()
                                                    .map(|d| d.iteration_count)
                                                    .unwrap_or(0),
                                                tool_call_decisions: existing
                                                    .as_ref()
                                                    .map(|d| d.tool_call_decisions.clone())
                                                    .unwrap_or_default(),
                                                rewind_undo_snapshot: existing
                                                    .as_ref()
                                                    .and_then(|d| d.rewind_undo_snapshot.clone()),
                                                // v1.0.438：已有会话沿用原项目；
                                                // 新会话记录当前项目（窗口关闭时保存）。
                                                // 注意 `or_else` 闭包里不能 await，
                                                // 故项目根在闭包外先取好。
                                                project_root: existing
                                                    .as_ref()
                                                    .and_then(|d| d.project_root.clone())
                                                    .or(close_project_root),
                                            };
                                        if let Err(e) = session_store.save_data(&session_data).await
                                        {
                                            tracing::warn!("窗口关闭时保存会话失败: {}", e);
                                        } else {
                                            tracing::info!("窗口关闭时已保存会话 context_snapshot");
                                        }
                                    }
                                }
                            });

                            if let Ok(mut guard) = agent_handle_for_close.try_write() {
                                if let Some(handle) = guard.take() {
                                    handle.abort();
                                    tracing::info!("窗口关闭时已中止推理任务");
                                }
                            }

                            // 清理 MCP 子进程，防止孤儿进程持续占用资源
                            // R16-DEEP-035: 用 tauri::async_runtime::spawn 代替 tokio::spawn，
                            // 窗口关闭回调不在 Tokio runtime guard 上下文中，tokio::spawn 会 panic
                            let lazy_mcp_for_close = app_state.lazy_mcp.clone();
                            let registry_for_close = app_state.executor.registry().clone();
                            tauri::async_runtime::spawn(async move {
                                // 先统一停用按需 MCP（含从共享列表摘除/注销/停止）
                                lazy_mcp_for_close
                                    .deactivate_all(&registry_for_close, &mcp_clients)
                                    .await;
                                // 再兜底停止其余客户端（插件 MCP 等非按需连接）
                                let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
                                    let clients = mcp_clients.lock().await;
                                    clients.iter().cloned().collect()
                                };
                                for client_arc in client_arcs {
                                    if let Ok(mut guard) = client_arc.try_lock() {
                                        let _ = guard.stop().await;
                                    }
                                }
                                tracing::info!("窗口关闭时已清理 MCP 子进程（含按需 MCP）");
                            });

                            // 短暂延迟让 MCP 清理任务启动，避免窗口立即销毁导致 tokio runtime 提前关闭
                            // 注意：这是尽力而为，MCP 子进程的 Drop 也有兜底清理
                            win.destroy().unwrap_or_else(|e| {
                                tracing::warn!("关闭窗口失败: {}", e);
                            });
                        }
                    });
            }
        })
        .manage(Arc::new(app_state))
        .invoke_handler(tauri::generate_handler![
            // 系统通知与声音提醒（v1.0.376：show_system_notification 统一通知+声音）
            show_system_notification,
            play_system_sound,
            // 对话（Agent 集成）
            send_message,
            get_messages,
            stop_inference,
            set_session_interrupt,
            health_check,
            optimize_prompt,
            // E4: Queued Prompts 消息队列管理
            get_pending_messages,
            clear_pending_messages,
            // 聊天（兼容旧接口）
            chat,
            inline_completion,
            // 内联 AI 编辑（Ctrl+K）
            inline_edit,
            // 编辑器诊断 + 格式化
            lint_file,
            format_file,
            // 项目级查找替换
            replace_in_files,
            apply_replacements,
            // 文件系统
            list_directory,
            list_files,
            read_file_content,
            read_file,
            start_preview_server,
            stop_preview_server,
            write_file_content,
            write_file,
            create_dir,
            delete_file,
            rename_file,
            copy_entry,
            open_in_explorer,
            open_path_external,
            read_image_data,
            search_files,
            grep_content,
            list_project_files,
            // 配置
            get_config,
            get_version,
            set_config,
            launch_new_window,
            get_pending_project_root,
            list_available_models,
            refresh_model_catalog,
            list_configured_providers,
            model_supports_images,
            reorder_providers,
            add_custom_provider,
            remove_custom_provider,
            save_provider,
            test_connection,
            fetch_provider_models,
            get_env_var,
            // Hooks
            list_hooks,
            save_hooks,
            // Git
            git_is_repo,
            git_init,
            git_status,
            git_diff,
            git_diff_all,
            git_diff_files,
            compare_files,
            git_commit,
            git_branch,
            git_branch_list,
            git_push,
            git_pull,
            git_checkout,
            git_stash,
            git_log,
            // 会话
            list_sessions,
            list_all_sessions,
            get_session,
            delete_session,
            search_sessions,
            export_session,
            resume_session,
            save_tool_call_decisions,
            new_session,
            branch_session,
            get_last_session_id,
            // 工具
            list_tools,
            list_available_tools,
            execute_tool,
            // 审批
            submit_approval,
            get_approval_rules,
            remove_approval_rule,
            // ask_user 用户输入
            submit_user_input,
            // QueuedMessages: Agent 运行中发送补充消息（steering）
            queue_user_steer,
            // 手动上下文压缩（/compact 命令 + 前端压缩按钮）
            compress_context,
            // 扩展思考
            set_effort_level,
            get_effort_level,
            // 插件
            list_plugins,
            list_installed_skills,
            toggle_plugin,
            install_plugin,
            uninstall_plugin,
            get_plugin_config,
            update_plugin_config,
            // 内置插件目录（catalog）
            plugin_catalog_list,
            plugin_catalog_install,
            plugin_catalog_uninstall,
            plugin_catalog_set_enabled,
            plugin_catalog_test_connection,
            memory_stats,
            // Skill 搜索
            search_skills,
            // 市场系统
            marketplace_list,
            marketplace_add,
            marketplace_remove,
            marketplace_update,
            marketplace_search,
            install_skill_from_marketplace,
            install_skill_from_git,
            // 终端
            execute_terminal_command,
            // Python 文件运行
            run_python_file,
            // 仪表盘
            get_dashboard_stats,
            get_dashboard_usage,
            // MCP 服务器管理
            get_mcp_server_status,
            get_mcp_configs,
            install_mcp_skill,
            reload_mcp_servers,
            uninstall_mcp_server,
            set_mcp_enabled,
            // 检查点 / Diff / 回滚
            list_checkpoints,
            diff_with_current,
            diff_checkpoints,
            rewind_checkpoint,
            rewind_last_checkpoint,
            rewind_to_round,
            // 会话文件变更（任务完成总结）
            get_session_changes,
            diff_session_file,
            revert_session_file,
            revert_all_session_changes,
            accept_all_session_changes,
            accept_session_file,
            clear_session_changes,
            // 持久化记忆（借鉴 MiMo-Code）
            memory_list,
            memory_search,
            memory_add,
            memory_delete,
            // Agent 模式状态机
            mode_get,
            mode_set,
            mode_history,
            // 斜杠命令
            slash_commands_list,
            // 子代理管理（对标 Claude Code Agent View）
            list_subagents,
            cancel_subagent,
            // 自动更新
            update_check,
            update_download,
            update_install,
            update_pending_status,
            update_clear_pending,
            update_success_status,
            update_clear_success,
            update_failed_status,
            update_clear_failed,
            feishu_test_connection,
            feishu_last_sender_open_id,
            feishu_send_test_message,
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| {
            // 注意：此处使用 eprintln! 而非 tracing::error!，因为 tracing 可能已关闭
            eprintln!("启动 Tauri 应用失败: {}", e);
            // 也尝试写入 tracing 日志（如果 tracing 还在运行）
            tracing::error!("启动 Tauri 应用失败: {}", e);
            // 写入 crash.log
            let crash_log_path = dirs::data_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("sinocode")
                .join("logs")
                .join("crash.log");
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&crash_log_path)
                .and_then(|mut file| {
                    use std::io::Write;
                    let _ = writeln!(
                        file,
                        "[{}] TAURI_RUN_ERROR: 启动 Tauri 应用失败: {}\n",
                        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S%.3f UTC"),
                        e
                    );
                    file.flush()
                });
            std::process::exit(1);
        });
    tracing::info!("Tauri 应用正常退出");
}

#[cfg(test)]
mod terminal_command_tests {
    use super::*;

    /// Bug Critical 回归测试：PowerShell -EncodedCommand 编码
    /// 验证脚本经 UTF-16LE + Base64 编码后，可被 PowerShell 直接执行。
    #[test]
    fn test_encode_powershell_command_ascii() {
        let script = "Write-Output 'hello'";
        let encoded = encode_powershell_command(script);
        // Base64 字符串只含 ASCII 可打印字符
        assert!(encoded.is_ascii(), "Base64 输出应为纯 ASCII");
        assert!(!encoded.is_empty());

        // 解码验证：先 Base64 decode，再按 UTF-16LE 解析
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD.decode(&encoded).expect("Base64 应可解码");
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let restored = String::from_utf16_lossy(&u16s);
        assert_eq!(restored, script, "解码后应与原脚本一致");
    }

    /// 验证包含 shell 元字符的脚本不会被错误处理（仅校验编码层）
    #[test]
    fn test_encode_powershell_command_with_metacharacters() {
        // 含 PowerShell 元字符的脚本：原拼接方式会被二次解析；EncodedCommand 不会
        let script = "$x = 'a'; Write-Output $x; & { Get-Date } | Select-Object -First 1";
        let encoded = encode_powershell_command(script);
        // 编码后是纯 Base64，不含任何 shell 元字符，PowerShell 不会再解析
        assert!(encoded
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='));
    }

    /// 中文字符的 UTF-16LE 编码应保持完整往返
    #[test]
    fn test_encode_powershell_command_unicode() {
        let script = "Write-Output '你好，世界'";
        let encoded = encode_powershell_command(script);
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD.decode(&encoded).expect("Base64 应可解码");
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let restored = String::from_utf16_lossy(&u16s);
        assert_eq!(restored, script, "Unicode 解码后应与原脚本一致");
    }
}

#[cfg(test)]
mod session_field_tests {
    use super::*;
    use chrono::Utc;
    use sinocode_core::session::{SessionConfig, SessionStatus};
    use sinocode_models::types::{ChatMessage, MessageContent};

    /// 构造最小可用的 SessionData 用于测试 map_session_messages
    fn make_test_data(messages: Vec<ChatMessage>, model: Option<String>) -> SessionData {
        let now = Utc::now();
        SessionData {
            id: "test-session-id".to_string(),
            title: Some("测试会话".to_string()),
            created_at: now,
            updated_at: now,
            status: SessionStatus::Completed,
            config: SessionConfig::default(),
            messages,
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model,
            // v1.0.442：SessionData 新增字段。SessionData 未实现 Default（status 等
            // 字段无默认值），故每次加字段都会在此类字面量构造处编译失败。
            // 本轮为它补齐；若后续频繁加字段，应给 SessionData 实现 Default。
            project_root: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: std::collections::HashMap::new(),
            rewind_undo_snapshot: None,
        }
    }

    fn make_user_message(content: &str) -> ChatMessage {
        ChatMessage {
            role: "user".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            timestamp_secs: None,
        }
    }

    #[test]
    fn test_map_session_messages_includes_timestamp() {
        let data = make_test_data(vec![make_user_message("hello")], None);
        let messages = map_session_messages(&data);
        assert_eq!(messages.len(), 1);
        let ts = messages[0].get("timestamp").and_then(|v| v.as_str());
        assert!(ts.is_some(), "timestamp 字段应存在");
        let ts_str = ts.unwrap();
        assert!(!ts_str.is_empty(), "timestamp 不应为空字符串: {}", ts_str);
        // 验证为合法 RFC3339 时间戳
        assert!(
            chrono::DateTime::parse_from_rfc3339(ts_str).is_ok(),
            "timestamp 应为合法 RFC3339 格式: {}",
            ts_str
        );
    }

    #[test]
    fn test_map_session_messages_includes_model() {
        // 有模型名：应出现在映射结果中
        let data_with_model =
            make_test_data(vec![make_user_message("hi")], Some("gpt-5".to_string()));
        let messages_with = map_session_messages(&data_with_model);
        let model_val = messages_with[0].get("model").and_then(|v| v.as_str());
        assert_eq!(model_val, Some("gpt-5"), "model 字段应为 gpt-5");

        // 无模型名：model 字段应为 null
        let data_no_model = make_test_data(vec![make_user_message("hi")], None);
        let messages_without = map_session_messages(&data_no_model);
        let model_null = messages_without[0].get("model");
        assert!(
            model_null.is_some() && model_null.unwrap().is_null(),
            "无 model 时字段应为 null"
        );
    }

    #[test]
    fn test_map_session_messages_tokens_used_null() {
        let data = make_test_data(vec![make_user_message("hello")], None);
        let messages = map_session_messages(&data);
        let tokens = messages[0].get("tokensUsed");
        assert!(
            tokens.is_some() && tokens.unwrap().is_null(),
            "tokensUsed 应为 null（无 per-message token 统计）"
        );
    }

    #[test]
    fn test_map_session_messages_preserves_legacy_fields() {
        // 验证原有字段仍然存在（向后兼容）
        let data = make_test_data(vec![make_user_message("hello")], None);
        let messages = map_session_messages(&data);
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].get("role").and_then(|v| v.as_str()),
            Some("user")
        );
        // content 是 MessageContent::Text，序列化后应为字符串
        assert!(messages[0].get("content").is_some(), "content 字段应存在");
        // toolCalls 和 toolCallId 应存在（即使为 null）
        assert!(
            messages[0].get("toolCalls").is_some(),
            "toolCalls 字段应存在"
        );
        assert!(
            messages[0].get("toolCallId").is_some(),
            "toolCallId 字段应存在"
        );
    }

    #[test]
    fn test_map_session_messages_independent_timestamp_per_message() {
        // R30 修复：每条消息应有独立 timestamp，而非共享会话级 updated_at
        // 1. 新会话（无 timestamp_secs 的旧消息兜底）：应递增
        let data = make_test_data(
            vec![
                make_user_message("first"),
                make_user_message("second"),
                make_user_message("third"),
            ],
            Some("claude-sonnet-4".to_string()),
        );
        let messages = map_session_messages(&data);
        assert_eq!(messages.len(), 3);
        let ts1 = messages[0]
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap();
        let ts2 = messages[1]
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap();
        let ts3 = messages[2]
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap();
        // 旧会话兜底：每条消息 idx*5 秒偏移 → 至少不同
        assert_ne!(
            ts1, ts2,
            "第 1、2 条旧会话消息 timestamp 应不同（兜底 +5s 偏移）"
        );
        assert_ne!(ts2, ts3, "第 2、3 条旧会话消息 timestamp 应不同");
        assert_eq!(
            messages[0].get("model").and_then(|v| v.as_str()),
            Some("claude-sonnet-4")
        );
        assert_eq!(
            messages[2].get("model").and_then(|v| v.as_str()),
            Some("claude-sonnet-4")
        );
    }

    #[test]
    fn test_map_session_messages_empty_messages() {
        // 空消息列表应返回空数组
        let data = make_test_data(vec![], None);
        let messages = map_session_messages(&data);
        assert!(messages.is_empty(), "空消息列表应返回空数组");
    }

    #[test]
    fn test_branch_session_data_preserves_messages() {
        // 构造源会话：3 条消息，无父会话
        let source = make_test_data(
            vec![
                make_user_message("第一条"),
                make_user_message("第二条"),
                make_user_message("第三条"),
            ],
            Some("deepseek-chat".to_string()),
        );
        let source_id = source.id.clone();

        // 生成分支
        let branched = branch_session_data(&source, &source_id);

        // 断言：新 ID 与源 ID 不同
        assert_ne!(branched.id, source_id, "分支会话 ID 必须与源会话不同");
        // 断言：parent_session_id 指向源会话
        assert_eq!(
            branched.parent_session_id,
            Some(source_id.clone()),
            "parent_session_id 应指向源会话"
        );
        // 断言：消息历史完整保留
        assert_eq!(branched.messages.len(), 3, "分支会话应保留全部 3 条消息");
        // 断言：状态重置为 New
        assert_eq!(branched.status, SessionStatus::New, "分支会话状态应为 New");
        // 断言：标题与模型保留
        assert_eq!(branched.title, source.title, "标题应保留");
        assert_eq!(branched.model, source.model, "模型应保留");
        // 断言：快照与事件重置
        assert!(branched.snapshots.is_empty(), "快照应清空");
        assert!(branched.events.is_none(), "事件应清空");
        assert!(
            branched.agent_loop_state.is_none(),
            "agent_loop_state 应清空"
        );
        // 断言：源会话未被修改
        assert!(source.parent_session_id.is_none(), "源会话不应被修改");
        assert_eq!(source.messages.len(), 3, "源会话消息不应被修改");
    }
}

#[cfg(test)]
mod agent_event_data_tests {
    use super::*;

    /// R-v1.0.308 根因回归：实时事件（build_agent_event_data）必须携带 error_message，
    /// 否则前端实时看到工具失败时 errorReason 为空，只能显示路径兜底文案。
    #[test]
    fn test_live_tool_call_finished_carries_error_message() {
        let event = AgentStreamEvent::ToolCallFinished {
            call_id: "call-1".to_string(),
            tool_name: "read_file".to_string(),
            success: false,
            duration_ms: 42,
            error_message: Some(
                "工具参数错误 [read_file]: 读取范围：end_line 需要搭配 start_line（1-based）使用"
                    .to_string(),
            ),
            recoverable: true,
        };
        let data = build_agent_event_data("s1", &event);
        assert_eq!(data.event_type, "tool_call_finished");
        let obj = data.data.as_object().expect("data 应为 JSON 对象");
        assert_eq!(
            obj.get("error_message").and_then(|v| v.as_str()),
            Some("工具参数错误 [read_file]: 读取范围：end_line 需要搭配 start_line（1-based）使用"),
            "实时事件必须透传 error_message"
        );
        assert_eq!(obj.get("success").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(obj.get("recoverable").and_then(|v| v.as_bool()), Some(true));
    }

    /// 成功路径不应携带 error_message（保持 None 语义）
    #[test]
    fn test_live_tool_call_finished_success_no_error() {
        let event = AgentStreamEvent::ToolCallFinished {
            call_id: "call-2".to_string(),
            tool_name: "run_command".to_string(),
            success: true,
            duration_ms: 10,
            error_message: None,
            recoverable: false,
        };
        let data = build_agent_event_data("s1", &event);
        let obj = data.data.as_object().unwrap();
        assert!(obj.get("error_message").and_then(|v| v.as_str()).is_none());
        assert_eq!(obj.get("success").and_then(|v| v.as_bool()), Some(true));
    }

    // ── R-v1.0.308 字段一致性回归：实时（build_agent_event_data）与重放
    //    （agent_stream_event_json 扁平输出）两条序列化路径字段全集必须一致，
    //    防止"同一事件两路径字段不一致"类问题再次出现 ──

    /// 关键事件在两路径下的字段键集合与值完全一致（重放=扁平 {type,...}；实时=data）
    #[test]
    fn test_live_and_replay_field_sets_identical() {
        let events: Vec<AgentStreamEvent> = vec![
            AgentStreamEvent::User {
                content: "你好".to_string(),
                images: vec![("image/png".to_string(), "BASE64".to_string())],
                created_at: Some(chrono::Utc::now()),
            },
            AgentStreamEvent::InferenceComplete {
                content: "总结".to_string(),
                has_tool_calls: false,
                prompt_tokens: Some(10),
                completion_tokens: Some(20),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: Some(0.001),
                context_usage_ratio: Some(0.5),
                context_capacity: Some(300000),
                model_name: Some("test-model".to_string()),
                created_at: Some(chrono::Utc::now()),
            },
            AgentStreamEvent::ToolCallFinished {
                call_id: "c1".to_string(),
                tool_name: "read_file".to_string(),
                success: false,
                duration_ms: 5,
                error_message: Some("文件不存在: xxx".to_string()),
                recoverable: true,
            },
            AgentStreamEvent::CompactionPerformed {
                messages_before: 20,
                messages_after: 8,
                summary: Some("压缩摘要".to_string()),
                source: vec![sinocode_core::agent::CompactionSourceMsg {
                    role: "user".to_string(),
                    content: "原始消息".to_string(),
                }],
            },
            AgentStreamEvent::IterationProgress {
                current: 3,
                max: 10,
            },
            AgentStreamEvent::TaskSteps {
                steps: vec!["a".to_string(), "b".to_string()],
                current: 1,
            },
            AgentStreamEvent::Error("出错了".to_string()),
            AgentStreamEvent::Warning("注意".to_string()),
            AgentStreamEvent::PlanApproved { steps: 3 },
            AgentStreamEvent::PlanRejected,
            AgentStreamEvent::ReviewCompleted {
                dimension: "安全".to_string(),
                score: 92,
                issue_count: 2,
            },
            AgentStreamEvent::RuleTriggered {
                rule_name: "rule-1".to_string(),
                matched_text: "match".to_string(),
                reminder: "提醒".to_string(),
                trigger_count: 2,
            },
            AgentStreamEvent::SessionStats {
                total_input_tokens: 100,
                total_output_tokens: 200,
                total_cost_usd: 0.01,
                tool_call_count: 3,
                per_tool_token_stats: HashMap::new(),
                iteration_count: 2,
                elapsed_duration_ms: 65000,
            },
        ];
        for ev in &events {
            let flat = agent_stream_event_json(ev);
            let flat_obj = flat.as_object().expect("重放应为 JSON 对象");
            let event_type = flat_obj
                .get("type")
                .and_then(|t| t.as_str())
                .expect("应有 type");
            let flat_keys: std::collections::BTreeSet<&str> = flat_obj
                .keys()
                .map(|s| s.as_str())
                // 重放扁平对象含 type；实时路径把 type 拆到 event_type，故比较时剔除
                .filter(|k| *k != "type")
                .collect();
            let live = build_agent_event_data("s1", ev);
            assert_eq!(live.event_type, event_type, "event_type 一致: {event_type}");
            let live_obj = live.data.as_object().expect("实时 data 应为 JSON 对象");
            let live_keys: std::collections::BTreeSet<&str> =
                live_obj.keys().map(|s| s.as_str()).collect();
            assert_eq!(
                flat_keys, live_keys,
                "字段全集实时与重放必须一致: {event_type}"
            );
            for k in &flat_keys {
                if *k == "type" {
                    continue;
                }
                assert_eq!(
                    flat_obj.get(*k),
                    live_obj.get(*k),
                    "字段值实时与重放必须一致: {event_type}.{k}"
                );
            }
        }
    }

    /// 压缩事件必须携带 source / messages_before / messages_after / summary / content，
    /// 重开会话后"查看被压缩的原始消息"才能恢复（此前重放路径丢失这些字段）
    #[test]
    fn test_compaction_carries_source_and_counts() {
        let event = AgentStreamEvent::CompactionPerformed {
            messages_before: 30,
            messages_after: 10,
            summary: Some("摘要".to_string()),
            source: vec![sinocode_core::agent::CompactionSourceMsg {
                role: "assistant".to_string(),
                content: "被压缩的原文".to_string(),
            }],
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("messages_before").and_then(|v| v.as_u64()),
            Some(30)
        );
        assert_eq!(
            flat.get("messages_after").and_then(|v| v.as_u64()),
            Some(10)
        );
        assert_eq!(flat.get("summary").and_then(|v| v.as_str()), Some("摘要"));
        assert!(
            flat.get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .contains("压缩"),
            "content 展示文案应存在"
        );
        let src = flat
            .get("source")
            .and_then(|v| v.as_array())
            .expect("source 应为数组");
        assert_eq!(src.len(), 1);
        assert_eq!(
            src[0].get("role").and_then(|v| v.as_str()),
            Some("assistant")
        );
        assert_eq!(
            src[0].get("content").and_then(|v| v.as_str()),
            Some("被压缩的原文")
        );
    }

    /// user 事件两路径均带 created_at 与 images（此前实时路径缺 created_at，重放缺 images）
    #[test]
    fn test_user_carries_created_at_and_images() {
        let event = AgentStreamEvent::User {
            content: "hi".to_string(),
            images: vec![("image/jpeg".to_string(), "DATA".to_string())],
            created_at: Some(chrono::Utc::now()),
        };
        let flat = agent_stream_event_json(&event);
        assert!(flat.get("created_at").and_then(|v| v.as_str()).is_some());
        let imgs = flat
            .get("images")
            .and_then(|v| v.as_array())
            .expect("images 数组");
        assert_eq!(imgs.len(), 1);
        assert_eq!(
            imgs[0].get("media_type").and_then(|v| v.as_str()),
            Some("image/jpeg")
        );
    }

    /// error/warning 统一使用 content 键（此前实时用 message、重放用 content 造成键名漂移）
    #[test]
    fn test_error_warning_use_content_key() {
        let e = agent_stream_event_json(&AgentStreamEvent::Error("错误正文".to_string()));
        assert_eq!(e.get("content").and_then(|v| v.as_str()), Some("错误正文"));
        assert!(e.get("message").is_none(), "不应再使用 message 键");
        let w = agent_stream_event_json(&AgentStreamEvent::Warning("警告正文".to_string()));
        assert_eq!(w.get("content").and_then(|v| v.as_str()), Some("警告正文"));
        assert!(w.get("message").is_none(), "不应再使用 message 键");
    }

    /// session_stats 必须同时携带展示文案 content 与结构化字段（前端优先 content，字段作兜底）
    #[test]
    fn test_session_stats_carries_structured_fields() {
        let event = AgentStreamEvent::SessionStats {
            total_input_tokens: 1000,
            total_output_tokens: 500,
            total_cost_usd: 0.1234,
            tool_call_count: 7,
            per_tool_token_stats: HashMap::new(),
            iteration_count: 3,
            elapsed_duration_ms: 125000,
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("total_input_tokens").and_then(|v| v.as_u64()),
            Some(1000)
        );
        assert_eq!(
            flat.get("total_output_tokens").and_then(|v| v.as_u64()),
            Some(500)
        );
        assert_eq!(
            flat.get("tool_call_count").and_then(|v| v.as_u64()),
            Some(7)
        );
        assert_eq!(
            flat.get("iteration_count").and_then(|v| v.as_u64()),
            Some(3)
        );
        assert_eq!(
            flat.get("elapsed_duration_ms").and_then(|v| v.as_u64()),
            Some(125000)
        );
        let content = flat
            .get("content")
            .and_then(|v| v.as_str())
            .expect("content 展示文案");
        assert!(
            content.contains("任务耗时：2分5秒"),
            "耗时文案应格式化: {content}"
        );
    }

    /// plan_approved 带 content 展示文案 + steps 数字；plan_rejected 带 content
    #[test]
    fn test_plan_approved_carries_steps_and_content() {
        let a = agent_stream_event_json(&AgentStreamEvent::PlanApproved { steps: 5 });
        assert_eq!(a.get("steps").and_then(|v| v.as_u64()), Some(5));
        assert!(a
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("5"));
        let r = agent_stream_event_json(&AgentStreamEvent::PlanRejected);
        assert!(r.get("content").and_then(|v| v.as_str()).is_some());
    }

    /// rule_triggered 带 reminder / trigger_count 结构化字段（此前重放只内嵌进 content 文案）
    #[test]
    fn test_rule_triggered_carries_reminder_and_count() {
        let event = AgentStreamEvent::RuleTriggered {
            rule_name: "no_emoji".to_string(),
            matched_text: "😀".to_string(),
            reminder: "请勿使用 emoji".to_string(),
            trigger_count: 3,
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("rule_name").and_then(|v| v.as_str()),
            Some("no_emoji")
        );
        assert_eq!(
            flat.get("matched_text").and_then(|v| v.as_str()),
            Some("😀")
        );
        assert_eq!(
            flat.get("reminder").and_then(|v| v.as_str()),
            Some("请勿使用 emoji")
        );
        assert_eq!(flat.get("trigger_count").and_then(|v| v.as_u64()), Some(3));
    }

    /// inference_complete 重放/实时均带 context_capacity 与 created_at（此前各缺其一）
    #[test]
    fn test_inference_complete_carries_capacity_and_created_at() {
        let event = AgentStreamEvent::InferenceComplete {
            content: "c".to_string(),
            has_tool_calls: false,
            prompt_tokens: Some(1),
            completion_tokens: Some(2),
            cache_read_tokens: None,
            cache_creation_tokens: None,
            cost_usd: Some(0.0),
            context_usage_ratio: Some(0.1),
            context_capacity: Some(200000),
            model_name: Some("m".to_string()),
            created_at: Some(chrono::Utc::now()),
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("context_capacity").and_then(|v| v.as_u64()),
            Some(200000)
        );
        assert!(flat.get("created_at").and_then(|v| v.as_str()).is_some());
    }
}
