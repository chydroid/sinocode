// gateway 模块测试（从 gateway.rs 内嵌测试抽离，逻辑无变更）。

use super::*;

// =========================================================================
// 客户端测试
// =========================================================================

#[test]
fn test_gateway_client_new() {
    let client = GatewayClient::new(ClientType::Gui, "TestClient".to_string());
    assert!(!client.client_id.is_empty());
    assert_eq!(client.client_name, "TestClient");
    assert_eq!(client.client_type, ClientType::Gui);
    assert_eq!(client.status, ClientStatus::Connected);
    assert!(client.sessions.is_empty());
}

#[test]
fn test_gateway_client_heartbeat() {
    let mut client = GatewayClient::new(ClientType::Cli, "Test".to_string());
    let old_hb = client.last_heartbeat.clone();
    // 小延迟确保时间戳不同
    std::thread::sleep(std::time::Duration::from_millis(10));
    client.heartbeat();
    assert_ne!(client.last_heartbeat, old_hb);
}

#[test]
fn test_gateway_client_status() {
    let mut client = GatewayClient::new(ClientType::Web, "Test".to_string());
    assert_eq!(client.status, ClientStatus::Connected);

    client.set_status(ClientStatus::Idle);
    assert_eq!(client.status, ClientStatus::Idle);

    client.set_status(ClientStatus::Busy);
    assert_eq!(client.status, ClientStatus::Busy);
}

#[test]
fn test_client_type_display() {
    assert_eq!(ClientType::Cli.as_str(), "cli");
    assert_eq!(ClientType::Gui.as_str(), "gui");
    assert_eq!(ClientType::Web.as_str(), "web");
    assert_eq!(ClientType::IdePlugin.as_str(), "ide_plugin");
    assert_eq!(ClientType::Api.as_str(), "api");
    assert_eq!(ClientType::Mobile.as_str(), "mobile");
    assert_eq!(ClientType::Other.as_str(), "other");
}

#[test]
fn test_client_status_is_active() {
    assert!(ClientStatus::Connected.is_active());
    assert!(ClientStatus::Idle.is_active());
    assert!(ClientStatus::Busy.is_active());
    assert!(!ClientStatus::Disconnected.is_active());
    assert!(!ClientStatus::Error.is_active());
}

// =========================================================================
// 会话测试
// =========================================================================

#[test]
fn test_gateway_session_new() {
    let session = GatewaySession::new("TestSession".to_string(), "client-1".to_string());
    assert!(!session.session_id.is_empty());
    assert_eq!(session.name, "TestSession");
    assert_eq!(session.owner_client_id, "client-1");
    assert_eq!(session.status, GatewaySessionStatus::Active);
    assert!(session.participant_client_ids.is_empty());
}

#[test]
fn test_gateway_session_add_participant() {
    let mut session = GatewaySession::new("Test".to_string(), "owner".to_string());
    session.add_participant("participant-1");
    assert_eq!(session.participant_client_ids.len(), 1);
    assert_eq!(session.status, GatewaySessionStatus::Shared);

    // 不能重复添加
    session.add_participant("participant-1");
    assert_eq!(session.participant_client_ids.len(), 1);

    // 不能添加 owner 作为 participant
    session.add_participant("owner");
    assert_eq!(session.participant_client_ids.len(), 1);
}

#[test]
fn test_gateway_session_remove_participant() {
    let mut session = GatewaySession::new("Test".to_string(), "owner".to_string());
    session.add_participant("p1");
    session.add_participant("p2");
    assert_eq!(session.participant_client_ids.len(), 2);

    assert!(session.remove_participant("p1"));
    assert_eq!(session.participant_client_ids.len(), 1);
    assert_eq!(session.status, GatewaySessionStatus::Shared);

    // 移除最后一个 participant 后状态恢复为 Active
    assert!(session.remove_participant("p2"));
    assert_eq!(session.participant_client_ids.len(), 0);
    assert_eq!(session.status, GatewaySessionStatus::Active);

    // 移除不存在的 participant
    assert!(!session.remove_participant("nonexistent"));
}

#[test]
fn test_gateway_session_all_client_ids() {
    let mut session = GatewaySession::new("Test".to_string(), "owner".to_string());
    session.add_participant("p1");
    session.add_participant("p2");

    let ids = session.all_client_ids();
    assert_eq!(ids.len(), 3);
    assert!(ids.contains(&"owner".to_string()));
    assert!(ids.contains(&"p1".to_string()));
    assert!(ids.contains(&"p2".to_string()));
}

#[test]
fn test_gateway_session_status_is_active() {
    assert!(GatewaySessionStatus::Active.is_active());
    assert!(GatewaySessionStatus::Shared.is_active());
    assert!(!GatewaySessionStatus::Idle.is_active());
    assert!(!GatewaySessionStatus::Archived.is_active());
}

#[test]
fn test_gateway_session_touch() {
    let mut session = GatewaySession::new("Test".to_string(), "owner".to_string());
    let old_activity = session.last_activity.clone();
    std::thread::sleep(std::time::Duration::from_millis(10));
    session.touch();
    assert_ne!(session.last_activity, old_activity);
}

// =========================================================================
// 消息测试
// =========================================================================

#[test]
fn test_gateway_message_new() {
    let payload = serde_json::json!({"key": "value"});
    let msg = GatewayMessage::new(
        "client-1".to_string(),
        GatewayMessageType::NewMessage,
        payload.clone(),
    );

    assert!(!msg.message_id.is_empty());
    assert_eq!(msg.source_client_id, "client-1");
    assert!(msg.target_client_id.is_none());
    assert!(msg.session_id.is_none());
    assert_eq!(msg.message_type, GatewayMessageType::NewMessage);
    assert_eq!(msg.payload, payload);
    assert!(!msg.timestamp.is_empty());
}

#[test]
fn test_gateway_message_with_target() {
    let msg = GatewayMessage::new(
        "src".to_string(),
        GatewayMessageType::Heartbeat,
        serde_json::json!({}),
    )
    .with_target("target-1".to_string());

    assert_eq!(msg.target_client_id, Some("target-1".to_string()));
}

#[test]
fn test_gateway_message_with_session() {
    let msg = GatewayMessage::new(
        "src".to_string(),
        GatewayMessageType::SessionStateChange,
        serde_json::json!({}),
    )
    .with_session("session-1".to_string());

    assert_eq!(msg.session_id, Some("session-1".to_string()));
}

// =========================================================================
// 配置测试
// =========================================================================

#[test]
fn test_gateway_config_default() {
    let config = GatewayConfig::default();
    assert_eq!(config.max_clients, 10);
    assert_eq!(config.heartbeat_timeout_secs, 30);
    assert_eq!(config.max_sessions, 50);
    assert_eq!(config.session_idle_timeout_secs, 3600);
    assert_eq!(config.max_pending_messages, 1000);
    assert!(config.allow_cross_client_sessions);
    assert!(config.enable_broadcast);
}

// =========================================================================
// GatewayManager 测试
// =========================================================================

fn create_test_manager() -> GatewayManager {
    GatewayManager::new(GatewayConfig::default())
}

fn create_test_client(name: &str) -> GatewayClient {
    GatewayClient::new(ClientType::Gui, name.to_string())
}

fn create_test_session(owner: &str) -> GatewaySession {
    GatewaySession::new(format!("Session-{}", owner), owner.to_string())
}

// ── 客户端注册 ──

#[test]
fn test_register_client() {
    let mut manager = create_test_manager();
    let client = create_test_client("Test");
    let client_id = client.client_id.clone();

    let result = manager.register_client(client);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), client_id);
    assert_eq!(manager.client_count(), 1);
}

#[test]
fn test_register_client_max_limit() {
    let mut manager = GatewayManager::new(GatewayConfig {
        max_clients: 2,
        ..Default::default()
    });

    manager.register_client(create_test_client("C1")).unwrap();
    manager.register_client(create_test_client("C2")).unwrap();

    let result = manager.register_client(create_test_client("C3"));
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("已达到最大客户端连接数"));
}

#[test]
fn test_unregister_client() {
    let mut manager = create_test_manager();
    let client = create_test_client("Test");
    let client_id = client.client_id.clone();
    manager.register_client(client).unwrap();

    assert!(manager.unregister_client(&client_id).is_ok());
    assert_eq!(manager.client_count(), 0);
}

#[test]
fn test_unregister_nonexistent_client() {
    let mut manager = create_test_manager();
    let result = manager.unregister_client("nonexistent");
    assert!(result.is_err());
}

#[test]
fn test_update_client_heartbeat() {
    let mut manager = create_test_manager();
    let client = create_test_client("Test");
    let client_id = client.client_id.clone();
    manager.register_client(client).unwrap();

    let result = manager.update_client_heartbeat(&client_id);
    assert!(result.is_ok());
}

#[test]
fn test_update_heartbeat_nonexistent() {
    let mut manager = create_test_manager();
    let result = manager.update_client_heartbeat("nonexistent");
    assert!(result.is_err());
}

#[test]
fn test_get_client() {
    let mut manager = create_test_manager();
    let client = create_test_client("Test");
    let client_id = client.client_id.clone();
    manager.register_client(client).unwrap();

    let fetched = manager.get_client(&client_id);
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().client_name, "Test");
}

#[test]
fn test_list_clients() {
    let mut manager = create_test_manager();
    manager.register_client(create_test_client("C1")).unwrap();
    manager.register_client(create_test_client("C2")).unwrap();

    let clients = manager.list_clients();
    assert_eq!(clients.len(), 2);
}

#[test]
fn test_update_client_status() {
    let mut manager = create_test_manager();
    let client = create_test_client("Test");
    let client_id = client.client_id.clone();
    manager.register_client(client).unwrap();

    manager
        .update_client_status(&client_id, ClientStatus::Busy)
        .unwrap();
    let fetched = manager.get_client(&client_id).unwrap();
    assert_eq!(fetched.status, ClientStatus::Busy);
}

#[test]
fn test_cleanup_stale_clients() {
    let mut manager = GatewayManager::new(GatewayConfig {
        heartbeat_timeout_secs: 0, // 立即超时
        ..Default::default()
    });

    let client = create_test_client("Stale");
    let client_id = client.client_id.clone();
    manager.register_client(client).unwrap();

    // 手动设置旧的 heartbeat
    if let Some(c) = manager.get_client_mut(&client_id) {
        c.last_heartbeat = "2020-01-01T00:00:00+00:00".to_string();
    }

    let cleaned = manager.cleanup_stale_clients();
    assert_eq!(cleaned, 1);
    assert_eq!(manager.client_count(), 0);
}

// ── 会话管理 ──

#[test]
fn test_create_session() {
    let mut manager = create_test_manager();
    let owner_client = create_test_client("Owner");
    let owner_id = owner_client.client_id.clone();
    manager.register_client(owner_client).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();

    let result = manager.create_session(session);
    assert!(result.is_ok());
    assert_eq!(manager.session_count(), 1);

    // 验证客户端关联了会话
    let client = manager.get_client(&owner_id).unwrap();
    assert!(client.sessions.contains(&session_id));
}

#[test]
fn test_create_session_max_limit() {
    let mut manager = GatewayManager::new(GatewayConfig {
        max_sessions: 2,
        ..Default::default()
    });

    manager
        .register_client(create_test_client("Owner"))
        .unwrap();
    let owner_id = manager.list_clients()[0].client_id.clone();

    manager
        .create_session(create_test_session(&owner_id))
        .unwrap();
    manager
        .create_session(create_test_session(&owner_id))
        .unwrap();

    let result = manager.create_session(create_test_session(&owner_id));
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("已达到最大会话数"));
}

#[test]
fn test_close_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    assert!(manager.close_session(&session_id).is_ok());
    assert_eq!(manager.session_count(), 0);
}

#[test]
fn test_close_nonexistent_session() {
    let mut manager = create_test_manager();
    let result = manager.close_session("nonexistent");
    assert!(result.is_err());
}

#[test]
fn test_share_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let participant = create_test_client("Participant");
    let participant_id = participant.client_id.clone();
    manager.register_client(participant).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let result = manager.share_session(&session_id, &participant_id);
    assert!(result.is_ok());

    let session = manager.get_session(&session_id).unwrap();
    assert!(session.participant_client_ids.contains(&participant_id));
    assert_eq!(session.status, GatewaySessionStatus::Shared);
}

/// 回归：重复 share 同一 client 不得在路由表里产生重复项，
/// 否则 route_message 会把同一条消息投递给同一接收者多次。
#[test]
fn test_share_session_duplicate_does_not_duplicate_route() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let participant = create_test_client("Participant");
    let participant_id = participant.client_id.clone();
    manager.register_client(participant).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    manager.share_session(&session_id, &participant_id).unwrap();
    manager.share_session(&session_id, &participant_id).unwrap();

    let msg = GatewayMessage::new(
        owner_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({}),
    )
    .with_session(session_id);
    let recipients = manager.route_message(msg).unwrap();
    assert_eq!(
        recipients
            .iter()
            .filter(|id| *id == &participant_id)
            .count(),
        1,
        "重复 share 不应导致重复投递"
    );
}

/// 回归：owner 不能被 share（add_participant 会静默拒绝），否则消息会投递给源自己。
#[test]
fn test_share_session_owner_rejected() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let result = manager.share_session(&session_id, &owner_id);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("拥有者"));
}

#[test]
fn test_share_session_disabled() {
    let mut manager = GatewayManager::new(GatewayConfig {
        allow_cross_client_sessions: false,
        ..Default::default()
    });

    manager
        .register_client(create_test_client("Owner"))
        .unwrap();
    manager.register_client(create_test_client("P1")).unwrap();

    let owner_id = manager.list_clients()[0].client_id.clone();
    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let p1_id = {
        let clients = manager.list_clients();
        clients
            .iter()
            .find(|c| c.client_name == "P1")
            .unwrap()
            .client_id
            .clone()
    };

    let result = manager.share_session(&session_id, &p1_id);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("未启用"));
}

#[test]
fn test_unshare_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let participant = create_test_client("P1");
    let p1_id = participant.client_id.clone();
    manager.register_client(participant).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();
    manager.share_session(&session_id, &p1_id).unwrap();

    assert!(manager.unshare_session(&session_id, &p1_id).is_ok());

    let session = manager.get_session(&session_id).unwrap();
    assert!(!session.participant_client_ids.contains(&p1_id));
}

#[test]
fn test_unshare_owner_not_allowed() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let result = manager.unshare_session(&session_id, &owner_id);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("拥有者"));
}

#[test]
fn test_get_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let fetched = manager.get_session(&session_id);
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().owner_client_id, owner_id);
}

#[test]
fn test_list_sessions() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    manager
        .create_session(create_test_session(&owner_id))
        .unwrap();
    manager
        .create_session(create_test_session(&owner_id))
        .unwrap();

    let sessions = manager.list_sessions();
    assert_eq!(sessions.len(), 2);
}

#[test]
fn test_touch_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let old_activity = manager
        .get_session(&session_id)
        .unwrap()
        .last_activity
        .clone();
    std::thread::sleep(std::time::Duration::from_millis(10));
    manager.touch_session(&session_id).unwrap();
    let new_activity = manager
        .get_session(&session_id)
        .unwrap()
        .last_activity
        .clone();
    assert_ne!(new_activity, old_activity);
}

#[test]
fn test_cleanup_idle_sessions() {
    let mut manager = GatewayManager::new(GatewayConfig {
        session_idle_timeout_secs: 0, // 立即超时
        ..Default::default()
    });

    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    // 手动设置旧的 last_activity
    if let Some(s) = manager.get_session_mut(&session_id) {
        s.last_activity = "2020-01-01T00:00:00+00:00".to_string();
    }

    let cleaned = manager.cleanup_idle_sessions();
    assert_eq!(cleaned, 1);
    assert_eq!(manager.session_count(), 0);
}

// ── 消息路由 ──

#[test]
fn test_route_message_point_to_point() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();

    let msg = GatewayMessage::new(
        c1_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({"data": "hello"}),
    )
    .with_target(c2_id.clone());

    let result = manager.route_message(msg);
    assert!(result.is_ok());
    assert!(result.unwrap().contains(&c2_id));
}

/// 回归：点对点自目标消息（source==target）不得入队，否则永久滞留污染有界队列。
#[test]
fn test_route_message_to_self_not_queued() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let msg = GatewayMessage::new(
        c1_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({}),
    )
    .with_target(c1_id.clone());

    let result = manager.route_message(msg);
    assert!(result.is_ok());
    assert!(result.unwrap().is_empty(), "自目标消息不应产生接收者");
    assert!(
        manager.poll_messages(&c1_id).is_empty(),
        "自目标消息不应入队"
    );
}

#[test]
fn test_route_message_to_nonexistent_client() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let msg = GatewayMessage::new(c1_id, GatewayMessageType::NewMessage, serde_json::json!({}))
        .with_target("nonexistent".to_string());

    let result = manager.route_message(msg);
    assert!(result.is_err());
}

#[test]
fn test_route_message_to_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let p1 = create_test_client("P1");
    let p1_id = p1.client_id.clone();
    manager.register_client(p1).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();
    manager.share_session(&session_id, &p1_id).unwrap();

    let msg = GatewayMessage::new(
        owner_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({}),
    )
    .with_session(session_id);

    let result = manager.route_message(msg);
    assert!(result.is_ok());
    let recipients = result.unwrap();
    // 应该包含 p1（参与者），但不包含 owner（源）
    assert!(recipients.contains(&p1_id));
    assert!(!recipients.contains(&owner_id));
}

/// R13-GW-001 回归测试：向已关闭/不存在的会话发消息必须报错且不得入队，
/// 否则消息将永久滞留队列成为污染数据。
#[test]
fn test_route_message_to_nonexistent_session_errors_and_queues_nothing() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    // 会话不存在
    let msg_to_missing = GatewayMessage::new(
        owner_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({}),
    )
    .with_session("no_such_session".to_string());
    let result = manager.route_message(msg_to_missing);
    assert!(result.is_err());
    assert_eq!(manager.pending_message_count(), 0);

    // 会话存在但随后被关闭
    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();
    manager.close_session(&session_id).unwrap();
    let msg_to_closed = GatewayMessage::new(
        owner_id,
        GatewayMessageType::NewMessage,
        serde_json::json!({}),
    )
    .with_session(session_id);
    let result = manager.route_message(msg_to_closed);
    assert!(result.is_err());
    assert_eq!(manager.pending_message_count(), 0);
}

/// R13-GW-001 回归测试：广播开启但除源外无其他在线客户端时，消息不应入队。
/// 否则该广播无任何接收者，永远无法投递完成，会滞留队列挤占容量。
#[test]
fn test_broadcast_only_source_queues_nothing() {
    let mut manager = create_test_manager(); // enable_broadcast 默认开启
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let result = manager.broadcast(
        &c1_id,
        GatewayMessageType::SystemNotification,
        serde_json::json!({}),
    );
    // 广播开启、但除源自身外无其他客户端 → 无有效接收者 → 不入队
    assert!(result.is_ok());
    assert_eq!(manager.pending_message_count(), 0);
}

#[test]
fn test_broadcast_message() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    manager.register_client(c2).unwrap();

    let result = manager.broadcast(
        &c1_id,
        GatewayMessageType::SystemNotification,
        serde_json::json!({"msg": "broadcast"}),
    );
    assert!(result.is_ok());
    assert_eq!(manager.pending_message_count(), 1);
}

#[test]
fn test_broadcast_disabled() {
    let mut manager = GatewayManager::new(GatewayConfig {
        enable_broadcast: false,
        ..Default::default()
    });

    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    manager.register_client(c2).unwrap();

    let result = manager.broadcast(
        &c1_id,
        GatewayMessageType::SystemNotification,
        serde_json::json!({}),
    );
    assert!(result.is_ok());
    // R13-GW-001修正：广播禁用时无任何有效接收者，消息不应入队，
    // 否则将永久滞留队列并挤占容量。返回成功但入队数为 0。
    assert_eq!(manager.pending_message_count(), 0);
}

#[test]
fn test_send_to_client() {
    let mut manager = create_test_manager();
    let target = create_test_client("Target");
    let target_id = target.client_id.clone();
    manager.register_client(target).unwrap();

    let result = manager.send_to_client(
        &target_id,
        GatewayMessageType::SystemNotification,
        serde_json::json!({"msg": "hello"}),
    );
    assert!(result.is_ok());
    assert_eq!(manager.pending_message_count(), 1);
}

#[test]
fn test_send_to_session() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    let result = manager.send_to_session(
        &session_id,
        GatewayMessageType::NewMessage,
        serde_json::json!({}),
    );
    assert!(result.is_ok());
}

#[test]
fn test_poll_messages() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();

    // 发送点对点消息
    let msg = GatewayMessage::new(
        c1_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({"data": "test"}),
    )
    .with_target(c2_id.clone());
    manager.route_message(msg).unwrap();

    // C2 轮询应该收到消息
    let messages = manager.poll_messages(&c2_id);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].source_client_id, c1_id);

    // C1 轮询不应该收到消息
    let messages = manager.poll_messages(&c1_id);
    assert!(messages.is_empty());

    // 再次轮询 C2 应该为空（已被消费）
    let messages = manager.poll_messages(&c2_id);
    assert!(messages.is_empty());
}

#[test]
fn test_poll_messages_broadcast() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();

    // 广播消息
    let msg = GatewayMessage::new(
        c1_id.clone(),
        GatewayMessageType::SystemNotification,
        serde_json::json!({}),
    );
    manager.route_message(msg).unwrap();

    // C2 应该收到广播
    let messages = manager.poll_messages(&c2_id);
    assert_eq!(messages.len(), 1);

    // C1 不应该收到自己的广播
    let messages = manager.poll_messages(&c1_id);
    assert!(messages.is_empty());
}

#[test]
fn test_message_queue_max_capacity() {
    let mut manager = GatewayManager::new(GatewayConfig {
        max_pending_messages: 2,
        max_clients: 10,
        ..Default::default()
    });

    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();

    // 发送 3 条消息，队列容量为 2
    for i in 0..3 {
        let msg = GatewayMessage::new(
            c1_id.clone(),
            GatewayMessageType::NewMessage,
            serde_json::json!({"seq": i}),
        )
        .with_target(c2_id.clone());
        manager.route_message(msg).unwrap();
    }

    // 队列应该只有 2 条消息（最旧的被移除）
    assert_eq!(manager.pending_message_count(), 2);
}

// ── 统计 ──

#[test]
fn test_get_stats() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    manager.register_client(c1).unwrap();

    let stats = manager.get_stats();
    assert_eq!(stats.connected_clients, 1);
    assert_eq!(stats.active_sessions, 0);
    assert_eq!(stats.pending_messages, 0);
    assert!(stats.uptime_secs < 5);
    assert!(stats.clients_by_type.contains_key("gui"));
}

#[test]
fn test_get_stats_with_sessions() {
    let mut manager = create_test_manager();
    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    manager
        .create_session(create_test_session(&owner_id))
        .unwrap();

    let stats = manager.get_stats();
    assert_eq!(stats.connected_clients, 1);
    assert_eq!(stats.active_sessions, 1);
}

#[test]
fn test_total_messages_routed() {
    let mut manager = create_test_manager();
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("C2");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();

    for _ in 0..5 {
        let msg = GatewayMessage::new(
            c1_id.clone(),
            GatewayMessageType::NewMessage,
            serde_json::json!({}),
        )
        .with_target(c2_id.clone());
        manager.route_message(msg).unwrap();
    }

    let stats = manager.get_stats();
    assert_eq!(stats.total_messages_routed, 5);
}

// ── 全局单例 ──

#[test]
fn test_global_gateway_init() {
    // 注意：全局单例测试需要隔离，这里仅测试初始化逻辑
    // 由于全局单例在测试间共享，需要小心处理
    let config = GatewayConfig::default();
    let manager = GatewayManager::new(config);
    assert_eq!(manager.client_count(), 0);
    assert_eq!(manager.session_count(), 0);
}

#[test]
fn test_global_gateway_not_initialized() {
    // 如果全局单例尚未初始化，此测试验证不会 panic
    // 实际调用 global_gateway() 会 panic，这里仅验证 is_gateway_initialized 返回 false
    // 注意：由于其他测试可能已初始化，这里不硬性断言
}

// ── 综合场景 ──

#[test]
fn test_full_workflow() {
    let mut manager = create_test_manager();

    // 1. 注册多个客户端
    let c1 = create_test_client("Alice");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();

    let c2 = create_test_client("Bob");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();

    let c3 = create_test_client("Charlie");
    let c3_id = c3.client_id.clone();
    manager.register_client(c3).unwrap();

    assert_eq!(manager.client_count(), 3);

    // 2. Alice 创建会话
    let session = create_test_session(&c1_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();

    // 3. 共享会话给 Bob 和 Charlie
    manager.share_session(&session_id, &c2_id).unwrap();
    manager.share_session(&session_id, &c3_id).unwrap();

    let session = manager.get_session(&session_id).unwrap();
    assert_eq!(session.participant_client_ids.len(), 2);

    // 4. Alice 发送消息到会话
    let msg = GatewayMessage::new(
        c1_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!({"text": "Hello everyone!"}),
    )
    .with_session(session_id.clone());
    manager.route_message(msg).unwrap();

    // 5. Bob 和 Charlie 轮询消息
    let bob_msgs = manager.poll_messages(&c2_id);
    assert_eq!(bob_msgs.len(), 1);

    let charlie_msgs = manager.poll_messages(&c3_id);
    assert_eq!(charlie_msgs.len(), 1);

    // Alice 不应收到自己的消息
    let alice_msgs = manager.poll_messages(&c1_id);
    assert!(alice_msgs.is_empty());

    // 6. 取消共享 Charlie
    manager.unshare_session(&session_id, &c3_id).unwrap();

    let session = manager.get_session(&session_id).unwrap();
    assert_eq!(session.participant_client_ids.len(), 1);

    // 7. 关闭会话
    manager.close_session(&session_id).unwrap();
    assert_eq!(manager.session_count(), 0);

    // 8. 注销客户端
    manager.unregister_client(&c1_id).unwrap();
    manager.unregister_client(&c2_id).unwrap();
    manager.unregister_client(&c3_id).unwrap();
    assert_eq!(manager.client_count(), 0);
}

#[test]
fn test_unregister_cleans_up_sessions_and_routes() {
    let mut manager = create_test_manager();

    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let p1 = create_test_client("P1");
    let p1_id = p1.client_id.clone();
    manager.register_client(p1).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();
    manager.share_session(&session_id, &p1_id).unwrap();

    // 注销 P1
    manager.unregister_client(&p1_id).unwrap();

    // P1 应该从会话参与者中移除
    let session = manager.get_session(&session_id).unwrap();
    assert!(!session.participant_client_ids.contains(&p1_id));
}

#[test]
fn test_get_client_sessions() {
    let mut manager = create_test_manager();

    let owner = create_test_client("Owner");
    let owner_id = owner.client_id.clone();
    manager.register_client(owner).unwrap();

    let p1 = create_test_client("P1");
    let p1_id = p1.client_id.clone();
    manager.register_client(p1).unwrap();

    let session = create_test_session(&owner_id);
    let session_id = session.session_id.clone();
    manager.create_session(session).unwrap();
    manager.share_session(&session_id, &p1_id).unwrap();

    let owner_sessions = manager.get_client_sessions(&owner_id);
    assert_eq!(owner_sessions.len(), 1);

    let p1_sessions = manager.get_client_sessions(&p1_id);
    assert_eq!(p1_sessions.len(), 1);
}

/// F18(1) 回归：create_session 必须拒绝未注册的 owner，避免会话路由中
/// 包含永不 poll 的客户端，使 poll_messages 的 all_received 永不满、消息滞留。
#[test]
fn test_create_session_rejects_unregistered_owner() {
    let mut manager = create_test_manager();
    let session = GatewaySession::new("Orphan".to_string(), "ghost-client".to_string());
    let session_id = session.session_id.clone();

    let err = manager.create_session(session).unwrap_err();
    assert!(matches!(err, CoreError::SessionError(_)));
    assert!(err.to_string().contains("ghost-client"));
    assert_eq!(manager.session_count(), 0);
    assert!(!manager.routes.contains_key(&session_id));
}

/// F18(2) 回归：队列满 pop_front 丢弃旧消息时，必须同步清理该消息的 message_receipts。
#[test]
fn test_queue_overflow_cleans_dropped_message_receipts() {
    let mut manager = GatewayManager::new(GatewayConfig {
        max_pending_messages: 2,
        max_clients: 10,
        ..Default::default()
    });
    let c1 = create_test_client("C1");
    let c1_id = c1.client_id.clone();
    manager.register_client(c1).unwrap();
    let c2 = create_test_client("C2");
    let c2_id = c2.client_id.clone();
    manager.register_client(c2).unwrap();
    let c3 = create_test_client("C3");
    manager.register_client(c3).unwrap();

    // C1 广播给 C2/C3；仅 C2 轮询 → 消息留在队列且保留 C2 回执。
    let first = GatewayMessage::new(
        c1_id.clone(),
        GatewayMessageType::NewMessage,
        serde_json::json!(1),
    );
    let first_id = first.message_id.clone();
    manager.route_message(first).unwrap();
    assert!(manager
        .poll_messages(&c2_id)
        .iter()
        .any(|m| m.message_id == first_id));
    assert_eq!(
        manager.message_receipts.get(&first_id).map(|s| s.len()),
        Some(1)
    );

    // 再入队两条点对点消息，容量 2 → 丢弃队首的第 1 条消息。
    for seq in 2..=3 {
        let msg = GatewayMessage::new(
            c1_id.clone(),
            GatewayMessageType::NewMessage,
            serde_json::json!(seq),
        )
        .with_target(c2_id.clone());
        manager.route_message(msg).unwrap();
    }

    assert_eq!(manager.pending_message_count(), 2);
    assert!(
        !manager.message_receipts.contains_key(&first_id),
        "被 pop_front 丢弃的消息回执必须清理，防止泄漏"
    );
}
