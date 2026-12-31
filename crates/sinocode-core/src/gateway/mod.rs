// =============================================================================
// SinoCode Core - Gateway 网关模式
// =============================================================================

// - 多终端/多客户端接入管理
// - 请求路由和负载均衡
// - 会话共享和状态同步
// - 连接管理和心跳检测
// - 统一的认证和权限控制
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tracing::{debug, info, warn};

// =============================================================================
// Gateway 客户端
// =============================================================================

/// Gateway 客户端连接
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayClient {
    /// 客户端 ID
    pub client_id: String,
    /// 客户端类型
    pub client_type: ClientType,
    /// 客户端名称（用户可读）
    pub client_name: String,
    /// 连接时间
    pub connected_at: String,
    /// 最后心跳时间
    pub last_heartbeat: String,
    /// 关联的会话列表
    pub sessions: Vec<String>,
    /// 客户端元数据
    pub metadata: HashMap<String, String>,
    /// 连接状态
    pub status: ClientStatus,
}

/// 客户端类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ClientType {
    /// CLI 客户端
    Cli,
    /// GUI 桌面客户端
    Gui,
    /// Web 客户端
    Web,
    /// IDE 插件
    IdePlugin,
    /// API 客户端
    Api,
    /// 移动端
    Mobile,
    /// 其他
    Other,
}

impl ClientType {
    /// 返回客户端类型的字符串表示
    pub fn as_str(&self) -> &'static str {
        match self {
            ClientType::Cli => "cli",
            ClientType::Gui => "gui",
            ClientType::Web => "web",
            ClientType::IdePlugin => "ide_plugin",
            ClientType::Api => "api",
            ClientType::Mobile => "mobile",
            ClientType::Other => "other",
        }
    }
}

impl std::fmt::Display for ClientType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// 客户端状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ClientStatus {
    Connected,
    Disconnected,
    Idle,
    Busy,
    Error,
}

impl ClientStatus {
    /// 是否为活跃状态
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            ClientStatus::Connected | ClientStatus::Idle | ClientStatus::Busy
        )
    }
}

impl GatewayClient {
    /// 创建新的 Gateway 客户端
    pub fn new(client_type: ClientType, client_name: String) -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            client_id: uuid::Uuid::new_v4().to_string(),
            client_type,
            client_name,
            connected_at: now.clone(),
            last_heartbeat: now,
            sessions: Vec::new(),
            metadata: HashMap::new(),
            status: ClientStatus::Connected,
        }
    }

    /// 更新心跳时间
    pub fn heartbeat(&mut self) {
        self.last_heartbeat = Utc::now().to_rfc3339();
        if self.status == ClientStatus::Disconnected || self.status == ClientStatus::Error {
            self.status = ClientStatus::Connected;
        }
    }

    /// 设置客户端状态
    pub fn set_status(&mut self, status: ClientStatus) {
        self.status = status;
    }
}

// =============================================================================
// Gateway 会话
// =============================================================================

/// Gateway 会话（跨客户端共享）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewaySession {
    /// 会话 ID
    pub session_id: String,
    /// 会话名称
    pub name: String,
    /// 拥有的客户端 ID
    pub owner_client_id: String,
    /// 参与的客户端 ID 列表
    pub participant_client_ids: Vec<String>,
    /// 会话状态
    pub status: GatewaySessionStatus,
    /// 创建时间
    pub created_at: String,
    /// 最后活动时间
    pub last_activity: String,
    /// 消息计数
    pub message_count: u64,
    /// 工作目录
    pub working_dir: Option<String>,
    /// 会话元数据
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum GatewaySessionStatus {
    Active,
    Idle,
    Archived,
    Shared,
}

impl GatewaySessionStatus {
    /// 是否为活跃状态
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            GatewaySessionStatus::Active | GatewaySessionStatus::Shared
        )
    }
}

impl GatewaySession {
    /// 创建新的 Gateway 会话
    pub fn new(name: String, owner_client_id: String) -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            session_id: uuid::Uuid::new_v4().to_string(),
            name,
            owner_client_id,
            participant_client_ids: Vec::new(),
            status: GatewaySessionStatus::Active,
            created_at: now.clone(),
            last_activity: now,
            message_count: 0,
            working_dir: None,
            metadata: HashMap::new(),
        }
    }

    /// 添加参与者
    pub fn add_participant(&mut self, client_id: &str) {
        if !self.participant_client_ids.contains(&client_id.to_string())
            && client_id != self.owner_client_id
        {
            self.participant_client_ids.push(client_id.to_string());
            self.status = GatewaySessionStatus::Shared;
        }
    }

    /// 移除参与者
    pub fn remove_participant(&mut self, client_id: &str) -> bool {
        if let Some(pos) = self
            .participant_client_ids
            .iter()
            .position(|id| id == client_id)
        {
            self.participant_client_ids.remove(pos);
            if self.participant_client_ids.is_empty() {
                self.status = GatewaySessionStatus::Active;
            }
            true
        } else {
            false
        }
    }

    /// 更新最后活动时间
    pub fn touch(&mut self) {
        self.last_activity = Utc::now().to_rfc3339();
    }

    /// 获取所有关联的客户端 ID（owner + participants）
    pub fn all_client_ids(&self) -> Vec<String> {
        let mut ids = vec![self.owner_client_id.clone()];
        ids.extend(self.participant_client_ids.clone());
        ids
    }
}

// =============================================================================
// Gateway 消息
// =============================================================================

/// Gateway 消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayMessage {
    /// 消息 ID
    pub message_id: String,
    /// 源客户端 ID
    pub source_client_id: String,
    /// 目标客户端 ID（None 表示广播）
    pub target_client_id: Option<String>,
    /// 会话 ID
    pub session_id: Option<String>,
    /// 消息类型
    pub message_type: GatewayMessageType,
    /// 消息内容
    pub payload: serde_json::Value,
    /// 时间戳
    pub timestamp: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum GatewayMessageType {
    /// 会话状态变更
    SessionStateChange,
    /// 新消息通知
    NewMessage,
    /// 工具调用结果
    ToolResult,
    /// 客户端状态变更
    ClientStatusChange,
    /// 心跳
    Heartbeat,
    /// 系统通知
    SystemNotification,
    /// 错误
    Error,
}

impl GatewayMessage {
    /// 创建新的 Gateway 消息
    pub fn new(
        source_client_id: String,
        message_type: GatewayMessageType,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            message_id: uuid::Uuid::new_v4().to_string(),
            source_client_id,
            target_client_id: None,
            session_id: None,
            message_type,
            payload,
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    /// 设置目标客户端
    pub fn with_target(mut self, target_client_id: String) -> Self {
        self.target_client_id = Some(target_client_id);
        self
    }

    /// 设置会话 ID
    pub fn with_session(mut self, session_id: String) -> Self {
        self.session_id = Some(session_id);
        self
    }
}

// =============================================================================
// Gateway 配置
// =============================================================================

/// Gateway 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    /// 最大客户端连接数
    pub max_clients: usize,
    /// 客户端心跳超时（秒）
    pub heartbeat_timeout_secs: u64,
    /// 最大会话数
    pub max_sessions: usize,
    /// 会话闲置超时（秒）
    pub session_idle_timeout_secs: u64,
    /// 消息队列最大容量
    pub max_pending_messages: usize,
    /// 是否允许跨客户端会话共享
    pub allow_cross_client_sessions: bool,
    /// 是否启用消息广播
    pub enable_broadcast: bool,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            max_clients: 10,
            heartbeat_timeout_secs: 30,
            max_sessions: 50,
            session_idle_timeout_secs: 3600,
            max_pending_messages: 1000,
            allow_cross_client_sessions: true,
            enable_broadcast: true,
        }
    }
}

// =============================================================================
// Gateway 统计
// =============================================================================

/// Gateway 统计信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayStats {
    pub connected_clients: usize,
    pub active_sessions: usize,
    pub pending_messages: usize,
    pub total_messages_routed: u64,
    pub uptime_secs: u64,
    pub clients_by_type: HashMap<String, usize>,
}

// =============================================================================
// Gateway 管理器
// =============================================================================

/// Gateway 管理器
///
/// 管理所有客户端连接、会话共享和消息路由。
pub struct GatewayManager {
    /// 已连接的客户端
    clients: HashMap<String, GatewayClient>,
    /// 活跃的会话
    sessions: HashMap<String, GatewaySession>,
    /// 消息路由表（session_id -> Vec<client_id>）
    routes: HashMap<String, Vec<String>>,
    /// 待处理的消息队列
    pending_messages: VecDeque<GatewayMessage>,
    /// 消息接收追踪（message_id -> 已接收的 client_id 集合）
    /// 用于会话/广播消息的多客户端投递
    message_receipts: HashMap<String, HashSet<String>>,
    /// 配置
    config: GatewayConfig,
    /// 启动时间
    started_at: Instant,
    /// 已路由消息总数
    total_messages_routed: u64,
}

impl GatewayManager {
    // =========================================================================
    // 构造
    // =========================================================================

    /// 创建新的 Gateway 管理器
    pub fn new(config: GatewayConfig) -> Self {
        info!(
            "Gateway 管理器已创建: max_clients={}, max_sessions={}, heartbeat_timeout={}s",
            config.max_clients, config.max_sessions, config.heartbeat_timeout_secs
        );
        Self {
            clients: HashMap::new(),
            sessions: HashMap::new(),
            routes: HashMap::new(),
            pending_messages: VecDeque::new(),
            message_receipts: HashMap::new(),
            config,
            started_at: Instant::now(),
            total_messages_routed: 0,
        }
    }

    /// 获取配置引用
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    // =========================================================================
    // 客户端管理
    // =========================================================================

    /// 注册新客户端
    ///
    /// 返回客户端 ID。如果已达到最大连接数，返回错误。
    pub fn register_client(&mut self, client: GatewayClient) -> CoreResult<String> {
        // 检查连接数上限
        if self.clients.len() >= self.config.max_clients {
            return Err(CoreError::SessionError(format!(
                "已达到最大客户端连接数: {}",
                self.config.max_clients
            )));
        }

        // 检查重复 ID
        if self.clients.contains_key(&client.client_id) {
            warn!("客户端 {} 已存在，更新连接信息", client.client_id);
        }

        let client_id = client.client_id.clone();
        let client_type = client.client_type;
        info!(
            "客户端已注册: id={}, type={}, name={}",
            client_id, client_type, client.client_name
        );
        self.clients.insert(client_id.clone(), client);
        Ok(client_id)
    }

    /// 注销客户端
    ///
    /// 移除客户端及其在所有会话中的参与记录。
    pub fn unregister_client(&mut self, client_id: &str) -> CoreResult<()> {
        if self.clients.remove(client_id).is_none() {
            return Err(CoreError::SessionError(format!(
                "客户端不存在: {}",
                client_id
            )));
        }

        info!("客户端已注销: {}", client_id);

        // 从所有会话中移除该客户端
        for session in self.sessions.values_mut() {
            session.remove_participant(client_id);
        }

        // 清理路由表
        self.routes.retain(|_, client_ids| {
            client_ids.retain(|id| id != client_id);
            !client_ids.is_empty()
        });

        // 清理该客户端的待处理消息
        self.pending_messages.retain(|msg| {
            msg.source_client_id != client_id && msg.target_client_id.as_deref() != Some(client_id)
        });

        // 清理消息接收追踪
        for receipts in self.message_receipts.values_mut() {
            receipts.remove(client_id);
        }

        Ok(())
    }

    /// 更新客户端心跳
    pub fn update_client_heartbeat(&mut self, client_id: &str) -> CoreResult<()> {
        let client = self
            .clients
            .get_mut(client_id)
            .ok_or_else(|| CoreError::SessionError(format!("客户端不存在: {}", client_id)))?;
        client.heartbeat();
        debug!("客户端心跳更新: {}", client_id);
        Ok(())
    }

    /// 获取客户端信息
    pub fn get_client(&self, client_id: &str) -> Option<&GatewayClient> {
        self.clients.get(client_id)
    }

    /// 获取客户端信息（可变引用）
    pub fn get_client_mut(&mut self, client_id: &str) -> Option<&mut GatewayClient> {
        self.clients.get_mut(client_id)
    }

    /// 列出所有客户端
    pub fn list_clients(&self) -> Vec<&GatewayClient> {
        self.clients.values().collect()
    }

    /// 获取客户端数量
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// 清理过期客户端
    ///
    /// 移除心跳超时的客户端，返回清理数量。
    pub fn cleanup_stale_clients(&mut self) -> usize {
        let timeout = self.config.heartbeat_timeout_secs as i64;
        let now = Utc::now();
        let mut stale_ids: Vec<String> = Vec::new();

        for (id, client) in &self.clients {
            if let Ok(last_hb) = chrono::DateTime::parse_from_rfc3339(&client.last_heartbeat) {
                let elapsed = (now - last_hb.with_timezone(&Utc)).num_seconds();
                if elapsed > timeout {
                    stale_ids.push(id.clone());
                }
            }
        }

        let count = stale_ids.len();
        for id in &stale_ids {
            warn!("客户端心跳超时，已清理: {}", id);
            // 静默清理，忽略错误
            let _ = self.unregister_client(id);
        }

        if count > 0 {
            info!("已清理 {} 个过期客户端", count);
        }
        count
    }

    /// 更新客户端状态
    pub fn update_client_status(
        &mut self,
        client_id: &str,
        status: ClientStatus,
    ) -> CoreResult<()> {
        let client = self
            .clients
            .get_mut(client_id)
            .ok_or_else(|| CoreError::SessionError(format!("客户端不存在: {}", client_id)))?;
        client.set_status(status);
        debug!("客户端状态更新: {} -> {:?}", client_id, status);
        Ok(())
    }

    /// 获取指定客户端关联的会话
    pub fn get_client_sessions(&self, client_id: &str) -> Vec<&GatewaySession> {
        self.sessions
            .values()
            .filter(|s| {
                s.owner_client_id == client_id
                    || s.participant_client_ids.contains(&client_id.to_string())
            })
            .collect()
    }

    // =========================================================================
    // 会话管理
    // =========================================================================

    /// 创建新会话
    ///
    /// 返回会话 ID。如果已达到最大会话数，返回错误。
    pub fn create_session(&mut self, session: GatewaySession) -> CoreResult<String> {
        // 检查会话数上限
        if self.sessions.len() >= self.config.max_sessions {
            return Err(CoreError::SessionError(format!(
                "已达到最大会话数: {}",
                self.config.max_sessions
            )));
        }

        let session_id = session.session_id.clone();
        let owner_id = session.owner_client_id.clone();

        // R13-GW-002 修复：owner 必须已注册。否则 poll_messages 的 all_received
        // 不可能满足（routes 里的 owner 从未 poll），会话消息永久滞留并挤占队列。
        if !self.clients.contains_key(&owner_id) {
            return Err(CoreError::SessionError(format!(
                "会话拥有者客户端未注册: {}",
                owner_id
            )));
        }

        info!(
            "Gateway 会话已创建: id={}, name={}, owner={}",
            session_id, session.name, owner_id
        );

        // 更新路由表
        self.routes
            .entry(session_id.clone())
            .or_default()
            .push(owner_id.clone());

        // 将客户端关联到会话
        if let Some(client) = self.clients.get_mut(&owner_id) {
            if !client.sessions.contains(&session_id) {
                client.sessions.push(session_id.clone());
            }
        }

        self.sessions.insert(session_id.clone(), session);
        Ok(session_id)
    }

    /// 关闭会话
    pub fn close_session(&mut self, session_id: &str) -> CoreResult<()> {
        if self.sessions.remove(session_id).is_none() {
            return Err(CoreError::SessionError(format!(
                "会话不存在: {}",
                session_id
            )));
        }

        info!("Gateway 会话已关闭: {}", session_id);

        // 清理路由表
        self.routes.remove(session_id);

        // 从客户端关联中移除
        for client in self.clients.values_mut() {
            client.sessions.retain(|sid| sid != session_id);
        }

        // 收集该会话关联的消息 ID 并清理
        let session_msg_ids: Vec<String> = self
            .pending_messages
            .iter()
            .filter(|msg| msg.session_id.as_deref() == Some(session_id))
            .map(|msg| msg.message_id.clone())
            .collect();
        for msg_id in &session_msg_ids {
            self.message_receipts.remove(msg_id);
        }

        // 清理该会话的待处理消息
        self.pending_messages
            .retain(|msg| msg.session_id.as_deref() != Some(session_id));

        Ok(())
    }

    /// 共享会话给其他客户端
    ///
    /// 将指定客户端添加为会话的参与者。
    pub fn share_session(&mut self, session_id: &str, client_id: &str) -> CoreResult<()> {
        if !self.config.allow_cross_client_sessions {
            return Err(CoreError::SessionError(
                "跨客户端会话共享未启用".to_string(),
            ));
        }

        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| CoreError::SessionError(format!("会话不存在: {}", session_id)))?;

        if !self.clients.contains_key(client_id) {
            return Err(CoreError::SessionError(format!(
                "客户端不存在: {}",
                client_id
            )));
        }

        // owner 不是参与者（add_participant 会静默拒绝），不得写入路由表，
        // 否则会话消息会被投递给源客户端自己。
        if client_id == session.owner_client_id {
            return Err(CoreError::SessionError("不能共享会话给拥有者".to_string()));
        }

        session.add_participant(client_id);

        // 更新路由表（去重）：重复 share 同一 client 不得重复入表，否则
        // route_message 会把同一条消息投递给同一接收者多次。
        let routes = self.routes.entry(session_id.to_string()).or_default();
        if !routes.iter().any(|id| id == client_id) {
            routes.push(client_id.to_string());
        }

        // 更新客户端关联
        if let Some(client) = self.clients.get_mut(client_id) {
            if !client.sessions.contains(&session_id.to_string()) {
                client.sessions.push(session_id.to_string());
            }
        }

        info!("会话 {} 已共享给客户端 {}", session_id, client_id);
        Ok(())
    }

    /// 取消会话共享
    pub fn unshare_session(&mut self, session_id: &str, client_id: &str) -> CoreResult<()> {
        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| CoreError::SessionError(format!("会话不存在: {}", session_id)))?;

        // 不允许移除 owner
        if client_id == session.owner_client_id {
            return Err(CoreError::SessionError(
                "不能取消会话拥有者的共享".to_string(),
            ));
        }

        if session.remove_participant(client_id) {
            info!("客户端 {} 已从会话 {} 中移除", client_id, session_id);

            // 清理路由表
            if let Some(client_ids) = self.routes.get_mut(session_id) {
                client_ids.retain(|id| id != client_id);
            }

            // 清理客户端关联
            if let Some(client) = self.clients.get_mut(client_id) {
                client.sessions.retain(|sid| sid != session_id);
            }
        }

        Ok(())
    }

    /// 获取会话信息
    pub fn get_session(&self, session_id: &str) -> Option<&GatewaySession> {
        self.sessions.get(session_id)
    }

    /// 获取会话信息（可变引用）
    pub fn get_session_mut(&mut self, session_id: &str) -> Option<&mut GatewaySession> {
        self.sessions.get_mut(session_id)
    }

    /// 列出所有会话
    pub fn list_sessions(&self) -> Vec<&GatewaySession> {
        self.sessions.values().collect()
    }

    /// 获取会话数量
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    /// 清理闲置会话
    ///
    /// 移除超过闲置超时的会话，返回清理数量。
    pub fn cleanup_idle_sessions(&mut self) -> usize {
        let timeout = self.config.session_idle_timeout_secs as i64;
        let now = Utc::now();
        let mut stale_ids: Vec<String> = Vec::new();

        for (id, session) in &self.sessions {
            if let Ok(last_activity) = chrono::DateTime::parse_from_rfc3339(&session.last_activity)
            {
                let elapsed = (now - last_activity.with_timezone(&Utc)).num_seconds();
                if elapsed > timeout {
                    stale_ids.push(id.clone());
                }
            }
        }

        let count = stale_ids.len();
        for id in &stale_ids {
            warn!("会话闲置超时，已清理: {}", id);
            let _ = self.close_session(id);
        }

        if count > 0 {
            info!("已清理 {} 个闲置会话", count);
        }
        count
    }

    /// 更新会话活动时间
    pub fn touch_session(&mut self, session_id: &str) -> CoreResult<()> {
        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| CoreError::SessionError(format!("会话不存在: {}", session_id)))?;
        session.touch();
        Ok(())
    }

    // =========================================================================
    // 消息路由
    // =========================================================================

    /// 路由消息
    ///
    /// 根据消息的目标客户端和会话路由消息。
    /// 返回接收消息的客户端 ID 列表。
    pub fn route_message(&mut self, msg: GatewayMessage) -> CoreResult<Vec<String>> {
        let mut recipients: Vec<String> = Vec::new();

        // 确定接收者
        if let Some(ref target_id) = msg.target_client_id {
            // 点对点消息：目标存在才投递；目标即源时该消息永远无法被
            // poll_messages 消费（is_for_client 要求 source != client），
            // 入队只会造成永久滞留，与 R13-GW-001 口径一致——无有效接收者则不入队。
            if self.clients.contains_key(target_id) {
                if target_id != &msg.source_client_id {
                    recipients.push(target_id.clone());
                }
            } else {
                return Err(CoreError::SessionError(format!(
                    "目标客户端不存在: {}",
                    target_id
                )));
            }
        } else if let Some(ref session_id) = msg.session_id {
            // 会话内消息
            // R13-GW-001：会话不存在或已关闭时不入队，否则该消息将永远无法被
            // 消费（all_received 永不满足），成为永久污染数据并挤占有界队列。
            let Some(client_ids) = self.routes.get(session_id) else {
                return Err(CoreError::SessionError(format!(
                    "会话不存在或已关闭: {}",
                    session_id
                )));
            };
            for client_id in client_ids {
                // 不发送给源客户端
                if client_id != &msg.source_client_id {
                    recipients.push(client_id.clone());
                }
            }
        } else if self.config.enable_broadcast {
            // 广播消息
            for client_id in self.clients.keys() {
                if client_id != &msg.source_client_id {
                    recipients.push(client_id.clone());
                }
            }
        }

        // R13-GW-001 修复：无有效接收者的消息（会话内除源无其他人、广播被禁用，
        // 或在广播路径中除源外无在线客户端）不入队。若仍入队，poll_messages 里
        // all_received 永远不会满足，消息只能一直滞留，挤占有界队列并冲刷新消息。
        if recipients.is_empty() {
            debug!(
                "消息无有效接收者，跳过入队 (ent={:?} target={:?} session={:?})",
                msg.message_id, msg.target_client_id, msg.session_id
            );
            return Ok(recipients);
        }

        // 将消息入队到待处理队列
        if self.pending_messages.len() >= self.config.max_pending_messages {
            // 队列满时从头部移除旧消息；同步清理其回执，避免 message_receipts 泄漏。
            if let Some(dropped) = self.pending_messages.pop_front() {
                self.message_receipts.remove(&dropped.message_id);
            }
            debug!("消息队列已满，移除最旧消息");
        }
        self.pending_messages.push_back(msg);
        self.total_messages_routed += 1;

        debug!("消息已路由到 {} 个接收者", recipients.len());
        Ok(recipients)
    }

    /// 广播消息到所有客户端
    pub fn broadcast(
        &mut self,
        source_id: &str,
        msg_type: GatewayMessageType,
        payload: serde_json::Value,
    ) -> CoreResult<()> {
        let msg = GatewayMessage::new(source_id.to_string(), msg_type, payload);
        let _recipients = self.route_message(msg)?;
        Ok(())
    }

    /// 发送消息到指定客户端
    pub fn send_to_client(
        &mut self,
        target_id: &str,
        msg_type: GatewayMessageType,
        payload: serde_json::Value,
    ) -> CoreResult<()> {
        let msg = GatewayMessage::new("system".to_string(), msg_type, payload)
            .with_target(target_id.to_string());
        let _recipients = self.route_message(msg)?;
        Ok(())
    }

    /// 发送消息到会话的所有参与者
    pub fn send_to_session(
        &mut self,
        session_id: &str,
        msg_type: GatewayMessageType,
        payload: serde_json::Value,
    ) -> CoreResult<()> {
        let msg = GatewayMessage::new("system".to_string(), msg_type, payload)
            .with_session(session_id.to_string());
        let _recipients = self.route_message(msg)?;
        Ok(())
    }

    /// 轮询客户端消息
    ///
    /// 获取并移除指定客户端的所有待处理消息。
    /// 点对点消息在投递后被消费；会话消息和广播消息会保留在队列中，
    /// 直到所有目标客户端都已接收（通过 message_receipts 追踪）。
    pub fn poll_messages(&mut self, client_id: &str) -> Vec<GatewayMessage> {
        let mut result = Vec::new();
        let mut remaining = VecDeque::new();

        while let Some(msg) = self.pending_messages.pop_front() {
            let is_for_client = msg.target_client_id.as_deref() == Some(client_id)
                && msg.source_client_id != client_id;

            let is_broadcast = msg.target_client_id.is_none()
                && msg.session_id.is_none()
                && msg.source_client_id != client_id;

            let is_session_msg = match &msg.session_id {
                Some(sid) => {
                    self.routes
                        .get(sid)
                        .map(|ids| ids.contains(&client_id.to_string()))
                        .unwrap_or(false)
                        && msg.source_client_id != client_id
                }
                None => false,
            };

            if is_for_client {
                // 点对点消息：直接投递并消费
                result.push(msg);
            } else if is_broadcast || is_session_msg {
                // 会话/广播消息：检查是否已接收
                let receipts = self
                    .message_receipts
                    .entry(msg.message_id.clone())
                    .or_default();
                if !receipts.contains(client_id) {
                    receipts.insert(client_id.to_string());
                    result.push(msg.clone());
                }

                // 检查是否所有目标客户端都已接收
                let all_received = if is_session_msg {
                    // 会话消息：检查会话路由中的所有客户端
                    if let Some(sid) = &msg.session_id {
                        if let Some(route_clients) = self.routes.get(sid) {
                            route_clients
                                .iter()
                                .all(|cid| cid == &msg.source_client_id || receipts.contains(cid))
                        } else {
                            true
                        }
                    } else {
                        true
                    }
                } else {
                    // 广播消息：检查所有已连接客户端（除源外）
                    self.clients
                        .keys()
                        .all(|cid| cid == &msg.source_client_id || receipts.contains(cid))
                };

                if all_received {
                    self.message_receipts.remove(&msg.message_id);
                    // 消息已全部投递，不再保留
                } else {
                    remaining.push_back(msg);
                }
            } else {
                // 不是给此客户端的消息，保留
                remaining.push_back(msg);
            }
        }

        self.pending_messages = remaining;
        result
    }

    /// 获取待处理消息数量
    pub fn pending_message_count(&self) -> usize {
        self.pending_messages.len()
    }

    // =========================================================================
    // 统计
    // =========================================================================

    /// 获取 Gateway 统计信息
    pub fn get_stats(&self) -> GatewayStats {
        let mut clients_by_type: HashMap<String, usize> = HashMap::new();

        for client in self.clients.values() {
            let type_str = client.client_type.as_str().to_string();
            *clients_by_type.entry(type_str).or_default() += 1;
        }

        let connected_clients = self
            .clients
            .values()
            .filter(|c| c.status.is_active())
            .count();

        let active_sessions = self
            .sessions
            .values()
            .filter(|s| s.status.is_active())
            .count();

        GatewayStats {
            connected_clients,
            active_sessions,
            pending_messages: self.pending_messages.len(),
            total_messages_routed: self.total_messages_routed,
            uptime_secs: self.started_at.elapsed().as_secs(),
            clients_by_type,
        }
    }
}

// =============================================================================
// 全局单例
// =============================================================================

/// 全局 Gateway 管理器
static GATEWAY_MANAGER: OnceLock<Mutex<GatewayManager>> = OnceLock::new();

/// 获取全局 Gateway 管理器引用
///
/// # Panics
///
/// 如果 Gateway 尚未初始化（需先调用 `init_gateway`）。
pub fn global_gateway() -> &'static Mutex<GatewayManager> {
    GATEWAY_MANAGER
        .get()
        .expect("Gateway 管理器尚未初始化，请先调用 init_gateway()")
}

/// 初始化全局 Gateway 管理器
///
/// 如果已初始化，则不会重复初始化。
pub fn init_gateway(config: GatewayConfig) {
    GATEWAY_MANAGER.get_or_init(|| {
        info!("全局 Gateway 管理器已初始化");
        Mutex::new(GatewayManager::new(config))
    });
}

/// 检查 Gateway 是否已初始化
pub fn is_gateway_initialized() -> bool {
    GATEWAY_MANAGER.get().is_some()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod gateway_tests;
