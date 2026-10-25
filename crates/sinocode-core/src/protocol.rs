// =============================================================================
// SinoCode Core - Protocol 通信协议层
// =============================================================================

// - 定义客户端-服务端通信协议（JSON-over-socket）
// - 支持请求/响应/事件三种消息类型
// - 消息路由、订阅管理、流式传输
// - 支持多会话、Swarm 通信、Agent 间通信
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 协议层类型已完整实现，但尚未接入 sinocode-server 或任何通信路径
//    - 接入前不应在 UI 或文档中宣称支持
//    - 接入计划：将 ProtocolServer 接入 sinocode-server 的 WebSocket/TCP 层
//
// 协议层是 CLI/GUI 前端与 Agent 后端通信的基础设施，
// 确保前后端解耦、消息格式统一、可扩展。
// =============================================================================

use serde::{Deserialize, Serialize};

// =============================================================================
// 消息标识
// =============================================================================

/// 消息 ID（单调递增的 u64）
pub type MessageId = u64;

/// 会话 ID
pub type SessionId = String;

/// Agent ID
pub type AgentId = String;

// =============================================================================
// 请求类型
// =============================================================================

/// 客户端-服务端请求
///
/// 枚举，定义所有客户端可以发送给服务端的请求类型。
/// 使用 serde 内部标签 `type` 进行序列化/反序列化。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProtocolRequest {
    /// 发送消息给 Agent
    Message {
        id: MessageId,
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system_reminder: Option<String>,
    },

    /// 取消当前生成
    Cancel { id: MessageId },

    /// 将当前工具移到后台执行
    BackgroundTool { id: MessageId },

    /// 软中断：在下一个安全点注入消息
    SoftInterrupt {
        id: MessageId,
        content: String,
        #[serde(default)]
        urgent: bool,
    },

    /// 取消所有待处理的软中断
    CancelSoftInterrupts { id: MessageId },

    /// 清除对话历史
    Clear { id: MessageId },

    /// 回退到指定消息索引
    Rewind { id: MessageId, message_index: usize },

    /// 撤销最近的回退
    RewindUndo { id: MessageId },

    /// 心跳检测
    Ping { id: MessageId },

    /// 获取当前状态
    GetState { id: MessageId },

    /// 获取对话历史
    GetHistory { id: MessageId },

    /// 获取模型目录
    GetModelCatalog { id: MessageId },

    /// 获取压缩后的历史
    GetCompactedHistory {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },

    /// 重载配置
    Reload {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_path: Option<String>,
    },

    /// 恢复会话
    ResumeSession {
        id: MessageId,
        session_id: SessionId,
    },

    /// 恢复所有会话
    ResumeAllSessions { id: MessageId },

    /// 通知会话
    NotifySession {
        id: MessageId,
        session_id: SessionId,
        content: String,
    },

    /// 转录模式
    Transcript {
        id: MessageId,
        mode: TranscriptMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    },

    /// 输入 Shell
    InputShell {
        id: MessageId,
        result: InputShellResult,
    },

    /// 切换模型
    CycleModel {
        id: MessageId,
        #[serde(default = "default_model_direction")]
        direction: i8,
    },

    /// 刷新模型列表
    RefreshModels { id: MessageId },

    /// 设置模型
    SetModel { id: MessageId, model: String },

    /// 设置路由
    SetRoute {
        id: MessageId,
        selection: ModelSelection,
    },

    /// 设置子代理模型
    SetSubagentModel { id: MessageId, model: String },

    /// 运行子代理
    RunSubagent {
        id: MessageId,
        config: SubagentProtocolConfig,
        task: String,
    },

    /// 设置推理强度
    SetReasoningEffort { id: MessageId, effort: String },

    /// 设置服务层级
    SetServiceTier { id: MessageId, tier: String },

    /// 设置传输方式
    SetTransport { id: MessageId, transport: String },

    /// 设置高级模式
    SetPremiumMode { id: MessageId, enabled: bool },

    /// 设置功能开关
    SetFeature {
        id: MessageId,
        feature: String,
        enabled: bool,
    },

    /// 设置压缩模式
    SetCompactionMode { id: MessageId, mode: String },

    /// 重命名会话
    RenameSession {
        id: MessageId,
        session_id: SessionId,
        name: String,
    },

    /// 拆分会话
    Split { id: MessageId },

    /// 转移会话
    Transfer { id: MessageId },

    /// 压缩上下文
    Compact { id: MessageId },

    /// 触发记忆提取
    TriggerMemoryExtraction { id: MessageId },

    /// 通知认证变更
    NotifyAuthChanged {
        id: MessageId,
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_source: Option<String>,
    },

    /// 订阅事件
    Subscribe { id: MessageId, events: Vec<String> },

    // ── Swarm / Agent 间通信 ──
    /// Agent 注册
    AgentRegister {
        id: MessageId,
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        friendly_name: Option<String>,
    },

    /// Agent 任务分发
    AgentTask {
        id: MessageId,
        session_id: SessionId,
        task: String,
    },

    /// 查询 Agent 能力
    AgentCapabilities { id: MessageId },

    /// 获取 Agent 上下文
    AgentContext { id: MessageId },

    /// 共享上下文
    CommShare {
        id: MessageId,
        key: String,
        value: String,
    },

    /// 读取共享上下文
    CommRead {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },

    /// 发送群组消息
    CommMessage {
        id: MessageId,
        channel: String,
        content: String,
    },

    /// 列出成员
    CommList {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
    },

    /// 列出频道
    CommListChannels { id: MessageId },

    /// 频道成员
    CommChannelMembers { id: MessageId, channel: String },

    /// 提议计划
    CommProposePlan { id: MessageId, plan: String },

    /// 批准计划
    CommApprovePlan { id: MessageId, plan_id: String },

    /// 拒绝计划
    CommRejectPlan {
        id: MessageId,
        plan_id: String,
        reason: String,
    },

    // ---------------------------------------------------------------------
    // ⚠️ DAG 任务图协议族：仅定义，无任何处理端（收到即无响应）
    //
    // 本族的 `depends_on` 模型与 task graph 能力的 `waiting.on + JoinPolicy`
    // 是两套不同语义，**不得**作为 task graph 的落地形态。
    // 落地设计、契约与阶段计划见 `docs/plan-task-graph-conversation-mapping.md`；
    // 其 M0 裁决：保留本族为协议储备，但 M3 之前不得对外宣称可用。
    // ---------------------------------------------------------------------
    /// 播种 DAG 图（未接线，见上方说明）
    CommSeedGraph {
        id: MessageId,
        nodes: Vec<TaskGraphNodeSpec>,
    },

    /// 展开节点
    CommExpandNode { id: MessageId, node_id: String },

    /// 完成节点
    CommCompleteNode {
        id: MessageId,
        node_id: String,
        result: String,
    },

    /// 注入间隙
    CommInjectGap {
        id: MessageId,
        after_node_id: String,
        nodes: Vec<TaskGraphNodeSpec>,
    },

    /// 派生 Agent
    CommSpawn {
        id: MessageId,
        role: String,
        task: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },

    /// 列出可用模型
    CommListModels { id: MessageId },

    /// 停止成员
    CommStop {
        id: MessageId,
        session_id: SessionId,
    },

    /// 分配角色
    CommAssignRole {
        id: MessageId,
        session_id: SessionId,
        role: String,
    },

    /// 获取摘要
    CommSummary {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },

    /// 获取状态
    CommStatus {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },

    /// 提交完成报告
    CommReport { id: MessageId, report: String },

    /// 读取上下文
    CommReadContext {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },

    /// 重新同步计划
    CommResyncPlan { id: MessageId },

    /// 计划状态
    CommPlanStatus { id: MessageId },

    /// 分配任务
    CommAssignTask {
        id: MessageId,
        session_id: SessionId,
        task: String,
    },

    /// 分配下一个
    CommAssignNext {
        id: MessageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },

    /// 任务控制
    CommTaskControl {
        id: MessageId,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },

    /// 订阅频道
    CommSubscribeChannel { id: MessageId, channel: String },

    /// 取消订阅频道
    CommUnsubscribeChannel { id: MessageId, channel: String },

    /// 等待成员
    CommAwaitMembers {
        id: MessageId,
        session_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_status: Option<Vec<String>>,
    },
}

impl ProtocolRequest {
    /// 获取请求 ID
    pub fn id(&self) -> MessageId {
        match self {
            ProtocolRequest::Message { id, .. } => *id,
            ProtocolRequest::Cancel { id } => *id,
            ProtocolRequest::BackgroundTool { id } => *id,
            ProtocolRequest::SoftInterrupt { id, .. } => *id,
            ProtocolRequest::CancelSoftInterrupts { id } => *id,
            ProtocolRequest::Clear { id } => *id,
            ProtocolRequest::Rewind { id, .. } => *id,
            ProtocolRequest::RewindUndo { id } => *id,
            ProtocolRequest::Ping { id } => *id,
            ProtocolRequest::GetState { id } => *id,
            ProtocolRequest::GetHistory { id } => *id,
            ProtocolRequest::GetModelCatalog { id } => *id,
            ProtocolRequest::GetCompactedHistory { id, .. } => *id,
            ProtocolRequest::Reload { id, .. } => *id,
            ProtocolRequest::ResumeSession { id, .. } => *id,
            ProtocolRequest::ResumeAllSessions { id } => *id,
            ProtocolRequest::NotifySession { id, .. } => *id,
            ProtocolRequest::Transcript { id, .. } => *id,
            ProtocolRequest::InputShell { id, .. } => *id,
            ProtocolRequest::CycleModel { id, .. } => *id,
            ProtocolRequest::RefreshModels { id } => *id,
            ProtocolRequest::SetModel { id, .. } => *id,
            ProtocolRequest::SetRoute { id, .. } => *id,
            ProtocolRequest::SetSubagentModel { id, .. } => *id,
            ProtocolRequest::RunSubagent { id, .. } => *id,
            ProtocolRequest::SetReasoningEffort { id, .. } => *id,
            ProtocolRequest::SetServiceTier { id, .. } => *id,
            ProtocolRequest::SetTransport { id, .. } => *id,
            ProtocolRequest::SetPremiumMode { id, .. } => *id,
            ProtocolRequest::SetFeature { id, .. } => *id,
            ProtocolRequest::SetCompactionMode { id, .. } => *id,
            ProtocolRequest::RenameSession { id, .. } => *id,
            ProtocolRequest::Split { id } => *id,
            ProtocolRequest::Transfer { id } => *id,
            ProtocolRequest::Compact { id } => *id,
            ProtocolRequest::TriggerMemoryExtraction { id } => *id,
            ProtocolRequest::NotifyAuthChanged { id, .. } => *id,
            ProtocolRequest::Subscribe { id, .. } => *id,
            ProtocolRequest::AgentRegister { id, .. } => *id,
            ProtocolRequest::AgentTask { id, .. } => *id,
            ProtocolRequest::AgentCapabilities { id } => *id,
            ProtocolRequest::AgentContext { id } => *id,
            ProtocolRequest::CommShare { id, .. } => *id,
            ProtocolRequest::CommRead { id, .. } => *id,
            ProtocolRequest::CommMessage { id, .. } => *id,
            ProtocolRequest::CommList { id, .. } => *id,
            ProtocolRequest::CommListChannels { id } => *id,
            ProtocolRequest::CommChannelMembers { id, .. } => *id,
            ProtocolRequest::CommProposePlan { id, .. } => *id,
            ProtocolRequest::CommApprovePlan { id, .. } => *id,
            ProtocolRequest::CommRejectPlan { id, .. } => *id,
            ProtocolRequest::CommSeedGraph { id, .. } => *id,
            ProtocolRequest::CommExpandNode { id, .. } => *id,
            ProtocolRequest::CommCompleteNode { id, .. } => *id,
            ProtocolRequest::CommInjectGap { id, .. } => *id,
            ProtocolRequest::CommSpawn { id, .. } => *id,
            ProtocolRequest::CommListModels { id } => *id,
            ProtocolRequest::CommStop { id, .. } => *id,
            ProtocolRequest::CommAssignRole { id, .. } => *id,
            ProtocolRequest::CommSummary { id, .. } => *id,
            ProtocolRequest::CommStatus { id, .. } => *id,
            ProtocolRequest::CommReport { id, .. } => *id,
            ProtocolRequest::CommReadContext { id, .. } => *id,
            ProtocolRequest::CommResyncPlan { id } => *id,
            ProtocolRequest::CommPlanStatus { id } => *id,
            ProtocolRequest::CommAssignTask { id, .. } => *id,
            ProtocolRequest::CommAssignNext { id, .. } => *id,
            ProtocolRequest::CommTaskControl { id, .. } => *id,
            ProtocolRequest::CommSubscribeChannel { id, .. } => *id,
            ProtocolRequest::CommUnsubscribeChannel { id, .. } => *id,
            ProtocolRequest::CommAwaitMembers { id, .. } => *id,
        }
    }
}

// =============================================================================
// 服务端事件
// =============================================================================

/// 服务端-客户端事件
///
/// 定义服务端推送的所有事件类型。
/// 使用 serde 内部标签 `type` 进行序列化。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProtocolEvent {
    /// 文本增量（流式输出）
    TextDelta {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },

    /// 工具调用开始
    ToolCall {
        id: String,
        name: String,
        arguments: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<String>,
    },

    /// 工具调用结果
    ToolResult {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default)]
        is_error: bool,
    },

    /// 工具调用进度
    ToolProgress {
        id: String,
        current: u64,
        total: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
    },

    /// 推理完成
    TurnComplete {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
    },

    /// Token 使用统计
    TokenUsage {
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_write_tokens: Option<u64>,
    },

    /// 错误
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
    },

    /// 状态变更
    StateChanged {
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },

    /// 会话活动
    SessionActivity {
        session_id: SessionId,
        is_processing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_tool_name: Option<String>,
    },

    /// 通知
    Notification {
        notification_type: NotificationType,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },

    /// 认证变更
    AuthChanged {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_source: Option<String>,
    },

    /// 心跳响应
    Pong {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp: Option<u64>,
    },

    /// 系统提醒
    SystemReminder { content: String },

    /// 批量进度
    BatchProgress {
        session_id: SessionId,
        tool_call_id: String,
        total: usize,
        completed: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_completed: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        running: Vec<String>,
    },

    /// Swarm 成员状态
    SwarmMemberStatus {
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        friendly_name: Option<String>,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },

    /// 计划图状态
    PlanGraphStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        swarm_id: Option<String>,
        version: u64,
        item_count: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ready_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        active_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        completed_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        failed_ids: Vec<String>,
    },

    /// 对话历史
    History { messages: Vec<HistoryMessage> },

    /// 模型目录
    ModelCatalog { models: Vec<ModelInfo> },

    /// 压缩历史
    CompactedHistory { messages: Vec<HistoryMessage> },

    /// 子代理结果
    SubagentResult {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        success: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    /// Agent 信息
    AgentInfo {
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        friendly_name: Option<String>,
        files_touched: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },

    /// 共享上下文条目
    ContextEntry {
        key: String,
        value: String,
        from_session: SessionId,
    },
}

// =============================================================================
// 辅助类型
// =============================================================================

/// 图片附件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub mime_type: String,
    pub data: String,
}

/// 转录模式
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptMode {
    Insert,
    Append,
    Replace,
    #[default]
    Send,
}

/// Shell 输入结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputShellResult {
    pub request_id: String,
    pub content: String,
}

/// 模型选择
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSelection {
    pub provider: Option<String>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

/// 模型信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
}

/// 通知类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotificationType {
    Info,
    Warning,
    Error,
    Success,
    /// 功能开关变更
    FeatureToggle,
    /// 更新可用
    UpdateAvailable,
    /// 会话备份完成
    BackupComplete,
    /// Overnight 任务完成
    OvernightComplete,
}

/// 对话历史消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_data: Option<ToolCallData>,
}

/// 工具调用数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallData {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// 子代理协议配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentProtocolConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
}

/// DAG 任务图节点规格
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskGraphNodeSpec {
    pub id: String,
    pub content: String,
    /// "explore" | "implement" | "verify" | "fix" | "synthesize"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub priority: u8,
}

// =============================================================================
// 工具调用摘要
// =============================================================================

/// 工具调用摘要（用于 Agent 间通信）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallSummary {
    pub tool_name: String,
    pub brief_output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_secs: Option<u64>,
}

// =============================================================================
// Swarm 频道信息
// =============================================================================

/// Swarm 频道信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmChannelInfo {
    pub channel: String,
    pub member_count: usize,
}

// =============================================================================
// 上下文条目
// =============================================================================

/// 共享上下文条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextEntry {
    pub key: String,
    pub value: String,
    pub from_session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
}

// =============================================================================
// 编码/解码
// =============================================================================

/// 编码事件为 newline-delimited JSON
pub fn encode_event(event: &ProtocolEvent) -> String {
    let mut json = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    json.push('\n');
    json
}

/// 解码请求
pub fn decode_request(line: &str) -> Result<ProtocolRequest, serde_json::Error> {
    serde_json::from_str::<ProtocolRequest>(line)
}

/// 编码请求
pub fn encode_request(request: &ProtocolRequest) -> String {
    let mut json = serde_json::to_string(request).unwrap_or_else(|_| "{}".to_string());
    json.push('\n');
    json
}

// =============================================================================
// 辅助函数
// =============================================================================

fn default_model_direction() -> i8 {
    1
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_decode_request_message() {
        let req = ProtocolRequest::Message {
            id: 1,
            content: "Hello, world!".to_string(),
            images: vec![],
            system_reminder: None,
        };
        let encoded = encode_request(&req);
        let decoded: ProtocolRequest = decode_request(encoded.trim()).unwrap();
        assert_eq!(decoded.id(), 1);
    }

    #[test]
    fn test_encode_decode_event() {
        let event = ProtocolEvent::TextDelta {
            content: "Hello".to_string(),
            message_id: Some("msg_1".to_string()),
        };
        let encoded = encode_event(&event);
        assert!(encoded.ends_with('\n'));
        let decoded: ProtocolEvent = serde_json::from_str(encoded.trim()).unwrap();
        match decoded {
            ProtocolEvent::TextDelta {
                content,
                message_id,
            } => {
                assert_eq!(content, "Hello");
                assert_eq!(message_id, Some("msg_1".to_string()));
            }
            _ => panic!("期望 TextDelta"),
        }
    }

    #[test]
    fn test_request_message_serialization() {
        let req = ProtocolRequest::Message {
            id: 42,
            content: "test".to_string(),
            images: vec![],
            system_reminder: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"type\":\"message\""));
        assert!(json.contains("\"id\":42"));
        assert!(json.contains("\"test\""));
    }

    #[test]
    fn test_request_cancel_serialization() {
        let req = ProtocolRequest::Cancel { id: 99 };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"type\":\"cancel\""));
        assert!(json.contains("\"id\":99"));
    }

    #[test]
    fn test_event_tool_call_serialization() {
        let event = ProtocolEvent::ToolCall {
            id: "tool_1".to_string(),
            name: "read_file".to_string(),
            arguments: "{\"path\":\"/tmp/test\"}".to_string(),
            intent: Some("读取测试文件".to_string()),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"tool_call\""));
        assert!(json.contains("\"read_file\""));
        assert!(json.contains("intent"));
    }

    #[test]
    fn test_event_error_serialization() {
        let event = ProtocolEvent::Error {
            message: "Something went wrong".to_string(),
            code: Some("E001".to_string()),
            details: None,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"error\""));
        assert!(json.contains("\"E001\""));
    }

    #[test]
    fn test_notification_type_serialization() {
        let types = vec![
            (NotificationType::Info, "info"),
            (NotificationType::Warning, "warning"),
            (NotificationType::Error, "error"),
            (NotificationType::Success, "success"),
            (NotificationType::UpdateAvailable, "update_available"),
        ];
        for (nt, expected) in types {
            let json = serde_json::to_string(&nt).unwrap();
            assert!(json.contains(expected), "期望 {} 包含 {}", json, expected);
        }
    }

    #[test]
    fn test_transcript_mode_serialization() {
        let modes = vec![
            (TranscriptMode::Insert, "insert"),
            (TranscriptMode::Append, "append"),
            (TranscriptMode::Replace, "replace"),
            (TranscriptMode::Send, "send"),
        ];
        for (mode, expected) in modes {
            let json = serde_json::to_string(&mode).unwrap();
            assert!(json.contains(expected), "期望 {} 包含 {}", json, expected);
        }
    }

    #[test]
    fn test_task_graph_node_spec() {
        let node = TaskGraphNodeSpec {
            id: "node_1".to_string(),
            content: "实现用户认证".to_string(),
            kind: Some("implement".to_string()),
            depends_on: vec!["node_0".to_string()],
            priority: 5,
        };
        let json = serde_json::to_string(&node).unwrap();
        let decoded: TaskGraphNodeSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.id, "node_1");
        assert_eq!(decoded.content, "实现用户认证");
        assert_eq!(decoded.kind, Some("implement".to_string()));
        assert_eq!(decoded.depends_on, vec!["node_0".to_string()]);
        assert_eq!(decoded.priority, 5);
    }

    #[test]
    fn test_subagent_protocol_config() {
        let config = SubagentProtocolConfig {
            name: "explore".to_string(),
            agent_type: Some("explore".to_string()),
            permission: Some("read_only".to_string()),
            max_iterations: Some(10),
            max_tokens: Some(50000),
            model: None,
            allowed_tools: None,
        };
        let json = serde_json::to_string(&config).unwrap();
        let decoded: SubagentProtocolConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.name, "explore");
        assert_eq!(decoded.agent_type, Some("explore".to_string()));
    }

    #[test]
    fn test_model_info_serialization() {
        let info = ModelInfo {
            id: "gpt-5".to_string(),
            name: "GPT-5".to_string(),
            provider: "openai".to_string(),
            description: Some("最新 GPT 模型".to_string()),
            max_tokens: Some(128000),
            supports_tools: Some(true),
            supports_images: Some(true),
        };
        let json = serde_json::to_string(&info).unwrap();
        let decoded: ModelInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.id, "gpt-5");
        assert_eq!(decoded.provider, "openai");
    }

    #[test]
    fn test_history_message_serialization() {
        let msg = HistoryMessage {
            role: "assistant".to_string(),
            content: "我来帮你完成这个任务。".to_string(),
            tool_calls: Some(vec!["read_file".to_string()]),
            tool_data: Some(ToolCallData {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                arguments: "{\"path\":\"/tmp/test\"}".to_string(),
            }),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let decoded: HistoryMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.role, "assistant");
        assert!(decoded.tool_calls.is_some());
    }

    #[test]
    fn test_event_batch_progress() {
        let event = ProtocolEvent::BatchProgress {
            session_id: "sess_1".to_string(),
            tool_call_id: "batch_1".to_string(),
            total: 10,
            completed: 5,
            last_completed: Some("sub_5".to_string()),
            running: vec!["sub_6".to_string(), "sub_7".to_string()],
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"batch_progress\""));
        assert!(json.contains("\"total\":10"));
        assert!(json.contains("\"completed\":5"));
    }
}
