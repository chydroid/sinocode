// =============================================================================
// SinoCode Core - Swarm 多智能体协调系统基础
// =============================================================================
// + `server/comm_control.rs`：
// 实现多智能体协调基础，支持角色管理、生命周期、通道通信。
//
// 核心概念：
// - SwarmRole：智能体角色（Agent / Coordinator）
// - SwarmLifecycleStatus：生命周期状态（Spawned/Ready/Running/...）
// - SwarmMember：成员记录
// - Channel：通信通道（基于 tokio broadcast）
// - SwarmState：swarm 全局状态
//
// 注意：本模块实现基础设施，不涉及实际进程派生。
// 实际派生可结合 sinocode 现有 subagent/ 实现。
//
// =============================================================================
// ⚠️ 状态：已实现但未接入业务路径（孤岛模块）
// =============================================================================
// R9-IMPROVE-029: 本模块已在 lib.rs 注册为 pub mod，但 agent/ 和其他业务路径
// 均未调用任何 swarm:: API。核心协调功能（角色管理、通道通信、生命周期）未启用。
//
// 当前仅作为基础设施储备，供未来多智能体协调场景接入。
// 接入前不应在 UI 或文档中宣称"支持多智能体协调"。
// 参考：subagent/ 已提供单层子代理能力，swarm 是其多智能体扩展。
//
// 明确边界：本模块**不是** task graph 的底座。task graph 需要持久化的任务
// 记录、归属不变式与重启恢复，而本模块是进程内内存态。相关设计与阶段计划见
// `docs/plan-task-graph-conversation-mapping.md` §4.4（不得复用本模块为底座）。
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tracing::{debug, info, warn};

/// 智能体角色
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum SwarmRole {
    /// 普通智能体（执行具体任务）
    #[default]
    Agent,
    /// 协调者（分配任务、整合结果）
    Coordinator,
}

/// 生命周期状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum SwarmLifecycleStatus {
    /// 已创建（等待初始化）
    #[default]
    Spawned,
    /// 就绪（已初始化，等待任务）
    Ready,
    /// 运行中
    Running,
    /// 已暂停
    Paused,
    /// 已完成
    Completed,
    /// 已失败
    Failed,
    /// 已终止
    Terminated,
}

/// 通道索引
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ChannelIndex {
    /// 主通道（Coordinator <-> Agent）
    Main,
    /// 广播通道（Coordinator -> 所有 Agent）
    Broadcast,
    /// 错误通道
    Error,
    /// 自定义通道（按索引）
    Custom(u32),
}

/// 智能体成员记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMember {
    /// 成员 ID
    pub member_id: String,
    /// 关联的会话 ID
    pub session_id: String,
    /// 角色
    pub role: SwarmRole,
    /// 生命周期状态
    pub status: SwarmLifecycleStatus,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后心跳时间
    pub last_heartbeat: Option<DateTime<Utc>>,
    /// 分配的任务描述
    pub assigned_task: Option<String>,
    /// 自定义元数据
    pub metadata: HashMap<String, String>,
}

impl SwarmMember {
    pub fn new(
        member_id: impl Into<String>,
        session_id: impl Into<String>,
        role: SwarmRole,
    ) -> Self {
        Self {
            member_id: member_id.into(),
            session_id: session_id.into(),
            role,
            status: SwarmLifecycleStatus::Spawned,
            created_at: Utc::now(),
            last_heartbeat: None,
            assigned_task: None,
            metadata: HashMap::new(),
        }
    }

    /// 是否活跃
    pub fn is_active(&self) -> bool {
        matches!(
            self.status,
            SwarmLifecycleStatus::Ready
                | SwarmLifecycleStatus::Running
                | SwarmLifecycleStatus::Paused
        )
    }

    /// 是否可分配任务
    pub fn is_assignable(&self) -> bool {
        self.status == SwarmLifecycleStatus::Ready
    }

    /// 更新心跳
    pub fn heartbeat(&mut self) {
        self.last_heartbeat = Some(Utc::now());
    }
}

/// 通道消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMessage {
    /// 发送者 ID
    pub from: String,
    /// 接收者 ID（None 表示广播）
    pub to: Option<String>,
    /// 通道
    pub channel: ChannelIndex,
    /// 消息内容
    pub content: String,
    /// 时间戳
    pub timestamp: DateTime<Utc>,
    /// R7-BUG-002 修复：广播消息已投递成员集合（仅 to=None 时使用）。
    /// 当所有活跃成员都接收后，从队列移除，防止广播消息无界累积导致 OOM。
    /// 序列化为默认空集合，向后兼容旧数据。
    #[serde(default)]
    pub delivered_to: std::collections::HashSet<String>,
}

impl ChannelMessage {
    pub fn new(from: impl Into<String>, channel: ChannelIndex, content: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: None,
            channel,
            content: content.into(),
            timestamp: Utc::now(),
            delivered_to: std::collections::HashSet::new(),
        }
    }

    pub fn direct(
        from: impl Into<String>,
        to: impl Into<String>,
        channel: ChannelIndex,
        content: impl Into<String>,
    ) -> Self {
        Self {
            from: from.into(),
            to: Some(to.into()),
            channel,
            content: content.into(),
            timestamp: Utc::now(),
            delivered_to: std::collections::HashSet::new(),
        }
    }
}

/// Swarm 状态（单个 swarm 协调组）
#[derive(Debug, Default)]
pub struct SwarmState {
    /// 成员列表：member_id -> SwarmMember
    pub members: HashMap<String, SwarmMember>,
    /// 消息队列：channel -> Vec<ChannelMessage>
    pub messages: HashMap<ChannelIndex, Vec<ChannelMessage>>,
    /// 创建时间
    pub created_at: Option<DateTime<Utc>>,
}

impl SwarmState {
    pub fn new() -> Self {
        Self {
            created_at: Some(Utc::now()),
            ..Default::default()
        }
    }

    /// 添加成员
    pub fn add_member(&mut self, member: SwarmMember) -> bool {
        let member_id = member.member_id.clone();
        let is_coordinator = member.role == SwarmRole::Coordinator;
        if self.members.contains_key(&member_id) {
            warn!("Swarm 成员已存在: {}", member_id);
            return false;
        }
        self.members.insert(member_id.clone(), member);
        if is_coordinator && self.created_at.is_none() {
            self.created_at = Some(Utc::now());
        }
        debug!("添加 Swarm 成员: {}", member_id);
        true
    }

    /// 移除成员
    pub fn remove_member(&mut self, member_id: &str) -> bool {
        if self.members.remove(member_id).is_some() {
            debug!("移除 Swarm 成员: {}", member_id);
            true
        } else {
            false
        }
    }

    /// 获取成员
    pub fn get_member(&self, member_id: &str) -> Option<&SwarmMember> {
        self.members.get(member_id)
    }

    /// 获取可变成员
    pub fn get_member_mut(&mut self, member_id: &str) -> Option<&mut SwarmMember> {
        self.members.get_mut(member_id)
    }

    /// 获取所有 Coordinator
    pub fn coordinators(&self) -> Vec<&SwarmMember> {
        self.members
            .values()
            .filter(|m| m.role == SwarmRole::Coordinator)
            .collect()
    }

    /// 获取所有 Agent
    pub fn agents(&self) -> Vec<&SwarmMember> {
        self.members
            .values()
            .filter(|m| m.role == SwarmRole::Agent)
            .collect()
    }

    /// 获取可分配任务的 Agent
    pub fn assignable_agents(&self) -> Vec<&SwarmMember> {
        self.members
            .values()
            .filter(|m| m.is_assignable())
            .collect()
    }

    /// 分配任务给成员
    pub fn assign_task(&mut self, member_id: &str, task: String) -> bool {
        if let Some(member) = self.members.get_mut(member_id) {
            if member.is_assignable() {
                member.assigned_task = Some(task);
                member.status = SwarmLifecycleStatus::Running;
                return true;
            }
        }
        false
    }

    /// 标记成员就绪
    pub fn mark_ready(&mut self, member_id: &str) -> bool {
        if let Some(member) = self.members.get_mut(member_id) {
            if member.status == SwarmLifecycleStatus::Spawned {
                member.status = SwarmLifecycleStatus::Ready;
                member.heartbeat();
                return true;
            }
        }
        false
    }

    /// 标记成员完成
    pub fn mark_completed(&mut self, member_id: &str, result: Option<String>) -> bool {
        if let Some(member) = self.members.get_mut(member_id) {
            if member.status == SwarmLifecycleStatus::Running {
                member.status = SwarmLifecycleStatus::Completed;
                member.heartbeat();
                if let Some(r) = result {
                    member.metadata.insert("result".to_string(), r);
                }
                return true;
            }
        }
        false
    }

    /// 标记成员失败
    pub fn mark_failed(&mut self, member_id: &str, reason: Option<String>) -> bool {
        if let Some(member) = self.members.get_mut(member_id) {
            if member.status == SwarmLifecycleStatus::Running {
                member.status = SwarmLifecycleStatus::Failed;
                member.heartbeat();
                if let Some(r) = reason {
                    member.metadata.insert("error".to_string(), r);
                }
                return true;
            }
        }
        false
    }

    /// 发送消息
    ///
    /// R16-DEEP-044: 添加每通道消息上限，防止成员退出或从不调用 recv_messages
    /// 导致直接/广播消息无界累积引发 OOM。超限时丢弃最旧的消息。
    pub fn send_message(&mut self, msg: ChannelMessage) {
        const MAX_MESSAGES_PER_CHANNEL: usize = 500;
        let msgs = self.messages.entry(msg.channel).or_default();
        if msgs.len() >= MAX_MESSAGES_PER_CHANNEL {
            let drop_count = msgs.len() - MAX_MESSAGES_PER_CHANNEL + 1;
            msgs.drain(0..drop_count);
            tracing::warn!(
                "swarm 通道消息队列已达上限 {}，丢弃 {} 条最旧消息",
                MAX_MESSAGES_PER_CHANNEL,
                drop_count
            );
        }
        msgs.push(msg);
    }

    /// 接收消息（取出发给指定成员的直接消息，复制广播消息）
    ///
    /// - 直接消息（to = Some(id)）：取出并返回
    /// - 广播消息（to = None）：复制返回；记录已投递成员到 `delivered_to`，
    ///   当所有活跃成员都接收后从队列移除，防止无界累积导致 OOM（R7-BUG-002 修复）。
    ///   发送者不会收到自己的广播
    pub fn recv_messages(&mut self, member_id: &str) -> Vec<ChannelMessage> {
        let mut received = Vec::new();
        // 收集当前所有成员 ID（用于判断广播消息是否已全部投递）
        // 用所有成员而非仅活跃成员，因为任何状态的成员都可能来接收消息；
        // 已退出成员（Failed/Terminated）的清理由其他机制处理。
        // R7-BUG-002 修复：广播消息在所有成员都接收后从队列移除，防止无界累积。
        let all_members: std::collections::HashSet<String> = self.members.keys().cloned().collect();

        for msgs in self.messages.values_mut() {
            let mut i = 0;
            while i < msgs.len() {
                let msg = &mut msgs[i];
                if msg.to.as_deref() == Some(member_id) {
                    // 直接消息：取出
                    received.push(msgs.remove(i));
                } else if msg.to.is_none() && msg.from != member_id {
                    // 广播消息：记录投递，复制返回
                    msg.delivered_to.insert(member_id.to_string());
                    received.push(msg.clone());
                    // 若所有成员都已接收（含发送者本身视为已"接收"），
                    // 从队列移除，防止无界累积
                    let sender = msg.from.clone();
                    let delivered = msg.delivered_to.clone();
                    let all_delivered = all_members
                        .iter()
                        .all(|m| m == &sender || delivered.contains(m));
                    if all_delivered {
                        msgs.remove(i);
                    } else {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
        }
        received
    }

    /// 获取通道中所有消息（不取出）
    pub fn peek_messages(&self, channel: &ChannelIndex) -> &[ChannelMessage] {
        self.messages
            .get(channel)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// 检查超时成员（无心跳超过 timeout_secs 秒）
    pub fn stale_members(&self, timeout_secs: i64) -> Vec<String> {
        let now = Utc::now();
        self.members
            .iter()
            .filter_map(|(id, m)| {
                if m.is_active() {
                    if let Some(hb) = m.last_heartbeat {
                        let age = (now - hb).num_seconds();
                        if age > timeout_secs {
                            return Some(id.clone());
                        }
                    } else {
                        // 无心跳且活跃，检查创建时间
                        let age = (now - m.created_at).num_seconds();
                        if age > timeout_secs {
                            return Some(id.clone());
                        }
                    }
                }
                None
            })
            .collect()
    }

    /// 清理已完成/失败/终止的成员
    pub fn cleanup_finished(&mut self) -> usize {
        let to_remove: Vec<String> = self
            .members
            .iter()
            .filter(|(_, m)| {
                matches!(
                    m.status,
                    SwarmLifecycleStatus::Completed
                        | SwarmLifecycleStatus::Failed
                        | SwarmLifecycleStatus::Terminated
                )
            })
            .map(|(id, _)| id.clone())
            .collect();
        let count = to_remove.len();
        for id in to_remove {
            self.members.remove(&id);
        }
        count
    }

    /// 成员数
    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }
}

// -------------------- 全局注册表 --------------------

/// 进程级全局注册表：swarm_id -> SwarmState
static REGISTRY: OnceLock<Mutex<HashMap<String, SwarmState>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, SwarmState>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 创建 swarm
pub fn create_swarm(swarm_id: &str) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if reg.contains_key(swarm_id) {
        return false;
    }
    reg.insert(swarm_id.to_string(), SwarmState::new());
    info!("创建 Swarm: {}", swarm_id);
    true
}

/// 添加成员
pub fn add_member(swarm_id: &str, member: SwarmMember) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.add_member(member)
    } else {
        false
    }
}

/// 移除成员
pub fn remove_member(swarm_id: &str, member_id: &str) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.remove_member(member_id)
    } else {
        false
    }
}

/// 标记就绪
pub fn mark_ready(swarm_id: &str, member_id: &str) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.mark_ready(member_id)
    } else {
        false
    }
}

/// 分配任务
pub fn assign_task(swarm_id: &str, member_id: &str, task: String) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.assign_task(member_id, task)
    } else {
        false
    }
}

/// 标记完成
pub fn mark_completed(swarm_id: &str, member_id: &str, result: Option<String>) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.mark_completed(member_id, result)
    } else {
        false
    }
}

/// 标记失败
pub fn mark_failed(swarm_id: &str, member_id: &str, reason: Option<String>) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.mark_failed(member_id, reason)
    } else {
        false
    }
}

/// 发送消息
pub fn send_message(swarm_id: &str, msg: ChannelMessage) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.send_message(msg);
        true
    } else {
        false
    }
}

/// 接收消息
pub fn recv_messages(swarm_id: &str, member_id: &str) -> Vec<ChannelMessage> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = reg.get_mut(swarm_id) {
        state.recv_messages(member_id)
    } else {
        Vec::new()
    }
}

/// 获取可分配的 Agent
pub fn assignable_agents(swarm_id: &str) -> Vec<String> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get(swarm_id)
        .map(|s| {
            s.assignable_agents()
                .iter()
                .map(|m| m.member_id.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// 获取 stale 成员
pub fn stale_members(swarm_id: &str, timeout_secs: i64) -> Vec<String> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get(swarm_id)
        .map(|s| s.stale_members(timeout_secs))
        .unwrap_or_default()
}

/// 清理已完成成员
pub fn cleanup_finished(swarm_id: &str) -> usize {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get_mut(swarm_id)
        .map(|s| s.cleanup_finished())
        .unwrap_or(0)
}

/// 移除 swarm
pub fn remove_swarm(swarm_id: &str) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.remove(swarm_id);
}

/// 列出所有 swarm
pub fn list_swarms() -> Vec<String> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.keys().cloned().collect()
}

/// 生成 swarm 摘要
pub fn swarm_summary(swarm_id: &str) -> Option<String> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let state = reg.get(swarm_id)?;
    let coordinators = state.coordinators().len();
    let agents = state.agents().len();
    let ready = state.assignable_agents().len();
    let total = state.member_count();
    let total_msgs: usize = state.messages.values().map(|v| v.len()).sum();
    Some(format!(
        "Swarm {}: {} 成员 ({} 协调者 / {} Agent / {} 就绪), {} 条消息",
        swarm_id, total, coordinators, agents, ready, total_msgs
    ))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_agent(id: &str) -> SwarmMember {
        SwarmMember::new(id, format!("session_{}", id), SwarmRole::Agent)
    }

    fn make_coordinator(id: &str) -> SwarmMember {
        SwarmMember::new(id, format!("session_{}", id), SwarmRole::Coordinator)
    }

    #[test]
    fn test_swarm_role_default() {
        assert_eq!(SwarmRole::default(), SwarmRole::Agent);
    }

    #[test]
    fn test_swarm_lifecycle_default() {
        assert_eq!(
            SwarmLifecycleStatus::default(),
            SwarmLifecycleStatus::Spawned
        );
    }

    #[test]
    fn test_swarm_member_new() {
        let m = make_agent("a1");
        assert_eq!(m.member_id, "a1");
        assert_eq!(m.role, SwarmRole::Agent);
        assert_eq!(m.status, SwarmLifecycleStatus::Spawned);
        assert!(!m.is_active());
        assert!(!m.is_assignable());
    }

    #[test]
    fn test_swarm_member_heartbeat() {
        let mut m = make_agent("a1");
        assert!(m.last_heartbeat.is_none());
        m.heartbeat();
        assert!(m.last_heartbeat.is_some());
    }

    #[test]
    fn test_swarm_state_add_member() {
        let mut state = SwarmState::new();
        assert!(state.add_member(make_agent("a1")));
        assert!(!state.add_member(make_agent("a1")), "重复添加应失败");
        assert_eq!(state.member_count(), 1);
    }

    #[test]
    fn test_swarm_state_remove_member() {
        let mut state = SwarmState::new();
        state.add_member(make_agent("a1"));
        assert!(state.remove_member("a1"));
        assert!(!state.remove_member("a1"));
        assert!(state.is_empty());
    }

    #[test]
    fn test_swarm_state_coordinators_and_agents() {
        let mut state = SwarmState::new();
        state.add_member(make_coordinator("c1"));
        state.add_member(make_agent("a1"));
        state.add_member(make_agent("a2"));

        assert_eq!(state.coordinators().len(), 1);
        assert_eq!(state.agents().len(), 2);
    }

    #[test]
    fn test_swarm_state_mark_ready() {
        let mut state = SwarmState::new();
        state.add_member(make_agent("a1"));

        assert!(state.mark_ready("a1"));
        assert_eq!(
            state.get_member("a1").unwrap().status,
            SwarmLifecycleStatus::Ready
        );
        assert!(state.get_member("a1").unwrap().is_assignable());
    }

    #[test]
    fn test_swarm_state_assign_task() {
        let mut state = SwarmState::new();
        state.add_member(make_agent("a1"));

        // 未就绪不能分配
        assert!(!state.assign_task("a1", "task".to_string()));

        state.mark_ready("a1");
        assert!(state.assign_task("a1", "do something".to_string()));
        assert_eq!(
            state.get_member("a1").unwrap().status,
            SwarmLifecycleStatus::Running
        );
        assert_eq!(
            state.get_member("a1").unwrap().assigned_task.as_deref(),
            Some("do something")
        );
    }

    #[test]
    fn test_swarm_state_mark_completed() {
        let mut state = SwarmState::new();
        state.add_member(make_agent("a1"));
        state.mark_ready("a1");
        state.assign_task("a1", "task".to_string());

        assert!(state.mark_completed("a1", Some("done".to_string())));
        assert_eq!(
            state.get_member("a1").unwrap().status,
            SwarmLifecycleStatus::Completed
        );
        assert_eq!(
            state.get_member("a1").unwrap().metadata.get("result"),
            Some(&"done".to_string())
        );
    }

    #[test]
    fn test_swarm_state_mark_failed() {
        let mut state = SwarmState::new();
        state.add_member(make_agent("a1"));
        state.mark_ready("a1");
        state.assign_task("a1", "task".to_string());

        assert!(state.mark_failed("a1", Some("error".to_string())));
        assert_eq!(
            state.get_member("a1").unwrap().status,
            SwarmLifecycleStatus::Failed
        );
        assert_eq!(
            state.get_member("a1").unwrap().metadata.get("error"),
            Some(&"error".to_string())
        );
    }

    #[test]
    fn test_swarm_state_send_and_recv_message() {
        let mut state = SwarmState::new();
        state.add_member(make_coordinator("c1"));
        state.add_member(make_agent("a1"));

        // c1 发送直接消息给 a1
        state.send_message(ChannelMessage::direct(
            "c1",
            "a1",
            ChannelIndex::Main,
            "hello a1",
        ));

        // a1 接收
        let msgs = state.recv_messages("a1");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "hello a1");

        // 再次接收应为空
        let msgs = state.recv_messages("a1");
        assert!(msgs.is_empty());
    }

    #[test]
    fn test_swarm_state_broadcast_message() {
        let mut state = SwarmState::new();
        state.add_member(make_coordinator("c1"));
        state.add_member(make_agent("a1"));
        state.add_member(make_agent("a2"));

        // 广播消息（to = None）
        state.send_message(ChannelMessage::new(
            "c1",
            ChannelIndex::Broadcast,
            "broadcast!",
        ));

        // 两个 agent 都应收到（不包括发送者）
        let m1 = state.recv_messages("a1");
        let m2 = state.recv_messages("a2");
        assert_eq!(m1.len(), 1);
        assert_eq!(m2.len(), 1);
        assert_eq!(m1[0].content, "broadcast!");
    }

    #[test]
    fn test_swarm_state_stale_members() {
        let mut state = SwarmState::new();
        let mut a1 = make_agent("a1");
        a1.status = SwarmLifecycleStatus::Running;
        // 模拟旧心跳
        a1.last_heartbeat = Some(Utc::now() - chrono::Duration::seconds(100));
        state.add_member(a1);

        let stale = state.stale_members(50);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0], "a1");
    }

    #[test]
    fn test_swarm_state_cleanup_finished() {
        let mut state = SwarmState::new();
        let mut a1 = make_agent("a1");
        a1.status = SwarmLifecycleStatus::Completed;
        let mut a2 = make_agent("a2");
        a2.status = SwarmLifecycleStatus::Running;
        state.add_member(a1);
        state.add_member(a2);

        let removed = state.cleanup_finished();
        assert_eq!(removed, 1);
        assert_eq!(state.member_count(), 1);
        assert!(state.get_member("a2").is_some());
    }

    #[test]
    fn test_peek_messages() {
        let mut state = SwarmState::new();
        state.send_message(ChannelMessage::new("c1", ChannelIndex::Main, "msg1"));
        state.send_message(ChannelMessage::new("c1", ChannelIndex::Main, "msg2"));

        let msgs = state.peek_messages(&ChannelIndex::Main);
        assert_eq!(msgs.len(), 2);
        // peek 不取出
        assert_eq!(state.peek_messages(&ChannelIndex::Main).len(), 2);
    }

    #[test]
    fn test_global_create_swarm() {
        remove_swarm("test_global_create");
        assert!(create_swarm("test_global_create"));
        assert!(!create_swarm("test_global_create"), "重复创建应失败");
        remove_swarm("test_global_create");
    }

    #[test]
    fn test_global_add_and_remove_member() {
        remove_swarm("test_global_member");
        create_swarm("test_global_member");
        assert!(add_member("test_global_member", make_agent("a1")));
        assert!(remove_member("test_global_member", "a1"));
        remove_swarm("test_global_member");
    }

    #[test]
    fn test_global_lifecycle() {
        remove_swarm("test_global_life");
        create_swarm("test_global_life");
        add_member("test_global_life", make_agent("a1"));

        assert!(mark_ready("test_global_life", "a1"));
        assert!(assign_task("test_global_life", "a1", "task".to_string()));
        assert!(mark_completed(
            "test_global_life",
            "a1",
            Some("done".to_string())
        ));

        remove_swarm("test_global_life");
    }

    #[test]
    fn test_global_message_passing() {
        remove_swarm("test_global_msg");
        create_swarm("test_global_msg");
        add_member("test_global_msg", make_coordinator("c1"));
        add_member("test_global_msg", make_agent("a1"));

        send_message(
            "test_global_msg",
            ChannelMessage::direct("c1", "a1", ChannelIndex::Main, "hello"),
        );

        let msgs = recv_messages("test_global_msg", "a1");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "hello");
        remove_swarm("test_global_msg");
    }

    #[test]
    fn test_global_assignable_agents() {
        remove_swarm("test_global_assignable");
        create_swarm("test_global_assignable");
        add_member("test_global_assignable", make_agent("a1"));
        add_member("test_global_assignable", make_agent("a2"));

        // 初始无就绪
        assert_eq!(assignable_agents("test_global_assignable").len(), 0);

        mark_ready("test_global_assignable", "a1");
        assert_eq!(assignable_agents("test_global_assignable").len(), 1);
        remove_swarm("test_global_assignable");
    }

    #[test]
    fn test_global_cleanup_finished() {
        remove_swarm("test_global_cleanup");
        create_swarm("test_global_cleanup");
        add_member("test_global_cleanup", make_coordinator("c1"));

        let mut a1 = make_agent("a1");
        a1.status = SwarmLifecycleStatus::Completed;
        add_member("test_global_cleanup", a1);

        let removed = cleanup_finished("test_global_cleanup");
        assert_eq!(removed, 1);
        remove_swarm("test_global_cleanup");
    }

    #[test]
    fn test_global_list_swarms() {
        remove_swarm("test_global_list1");
        remove_swarm("test_global_list2");
        create_swarm("test_global_list1");
        create_swarm("test_global_list2");

        let swarms = list_swarms();
        assert!(swarms.contains(&"test_global_list1".to_string()));
        assert!(swarms.contains(&"test_global_list2".to_string()));

        remove_swarm("test_global_list1");
        remove_swarm("test_global_list2");
    }

    #[test]
    fn test_global_swarm_summary() {
        remove_swarm("test_global_summary");
        create_swarm("test_global_summary");
        add_member("test_global_summary", make_coordinator("c1"));
        add_member("test_global_summary", make_agent("a1"));

        let summary = swarm_summary("test_global_summary").unwrap();
        assert!(summary.contains("2 成员"));
        assert!(summary.contains("1 协调者"));
        assert!(summary.contains("1 Agent"));
        remove_swarm("test_global_summary");
    }
}
