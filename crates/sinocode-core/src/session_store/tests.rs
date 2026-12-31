use super::*;
use crate::session::SessionConfig;
use sinocode_models::error::ModelResult;
use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
use sinocode_models::types::ChatMessage;
use sinocode_models::types::ChatRequest;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use std::sync::Arc;

/// 测试用 Mock 模型提供商
struct MockProvider;

#[async_trait::async_trait]
impl ModelProvider for MockProvider {
    async fn chat(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<sinocode_models::types::ChatResponse> {
        Err(sinocode_models::error::ModelError::ApiError(
            "Mock provider".to_string(),
        ))
    }
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        static CONFIG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();
        CONFIG.get_or_init(|| ProviderConfig::openai("test-key"))
    }
}

/// 创建测试用 Session
fn create_test_session() -> Session {
    let provider = Arc::new(MockProvider) as Arc<dyn ModelProvider>;
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    Session::new(None, provider, executor)
}

/// 创建测试用消息列表
fn create_test_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage::system("你是一个有帮助的助手"),
        ChatMessage::user("请帮我创建一个 Rust 项目"),
        ChatMessage::assistant("好的，我来帮你创建一个 Rust 项目。"),
    ]
}

/// 测试 SessionStore 创建
#[test]
fn test_session_store_new() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    assert_eq!(store.storage_dir, dir.path());
}

/// 测试默认路径创建
#[test]
fn test_session_store_default_path() {
    let store = SessionStore::default_path();
    assert!(store.is_ok());
    let store = store.unwrap();
    assert!(store.storage_dir.to_string_lossy().contains(".sinocode"));
    assert!(store.storage_dir.to_string_lossy().contains("sessions"));
}

/// 测试会话保存和加载
#[tokio::test]
async fn test_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let session = create_test_session();
    let messages = create_test_messages();
    let session_id = session.id().to_string();

    // 保存
    store.save(&session, &messages).await.unwrap();

    // 验证文件存在
    let file_path = dir.path().join(format!("{}.json", session_id));
    assert!(file_path.exists());

    // 加载
    let loaded = store.load(&session_id).await.unwrap();
    assert_eq!(loaded.id, session_id);
    assert_eq!(loaded.messages.len(), 3);
    assert_eq!(loaded.status, SessionStatus::New);
}

/// 测试保存时自动创建目录
#[tokio::test]
async fn test_auto_create_dir() {
    let dir = tempfile::tempdir().unwrap();
    let nested_dir = dir.path().join("a").join("b").join("sessions");
    let store = SessionStore::new(nested_dir.clone());

    let session = create_test_session();
    let messages = create_test_messages();

    // 保存到不存在的嵌套目录
    store.save(&session, &messages).await.unwrap();
    assert!(nested_dir.exists());
}

/// 测试加载不存在的会话
#[tokio::test]
async fn test_load_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let result = store.load("nonexistent-id").await;
    assert!(result.is_err());
}

/// 测试列出会话
#[tokio::test]
async fn test_list_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 保存两个会话
    let session1 = create_test_session();
    let id1 = session1.id().to_string();
    store
        .save(&session1, &create_test_messages())
        .await
        .unwrap();

    let session2 = create_test_session();
    let id2 = session2.id().to_string();
    store
        .save(&session2, &create_test_messages())
        .await
        .unwrap();

    // 列出所有会话
    let list = store.list().await.unwrap();
    assert_eq!(list.len(), 2);

    // 验证元数据
    let ids: Vec<&str> = list.iter().map(|m| m.id.as_str()).collect();
    assert!(ids.contains(&id1.as_str()));
    assert!(ids.contains(&id2.as_str()));

    // 验证消息数量
    for metadata in &list {
        assert_eq!(metadata.message_count, 3);
    }
}

/// 测试列出空目录
#[tokio::test]
async fn test_list_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let list = store.list().await.unwrap();
    assert!(list.is_empty());
}

/// 测试删除会话
#[tokio::test]
async fn test_delete_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let session = create_test_session();
    let id = session.id().to_string();
    store.save(&session, &create_test_messages()).await.unwrap();

    // 删除
    store.delete(&id).await.unwrap();

    // 验证文件已删除
    let file_path = dir.path().join(format!("{}.json", id));
    assert!(!file_path.exists());

    // 再次加载应失败
    let result = store.load(&id).await;
    assert!(result.is_err());
}

/// 测试删除不存在的会话
#[tokio::test]
async fn test_delete_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let result = store.delete("nonexistent-id").await;
    assert!(result.is_err());
}

fn group_meta(id: &str, project_root: Option<&str>) -> SessionMetadata {
    SessionMetadata {
        id: id.to_string(),
        title: Some(id.to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::Completed,
        message_count: 1,
        model: "test-model".to_string(),
        parent_session_id: None,
        project_root: project_root.map(|s| s.to_string()),
    }
}

/// 等价根目录归到同一组（Windows 盘符大小写 + 尾分隔符）。
///
/// 大小写折叠是 Windows 专有语义：Linux 上 `E:\proj` 与 `e:/proj/` 就是两个
/// 不同的相对目录名，拆成两组才是正确行为。
#[cfg(windows)]
#[test]
fn group_sessions_by_project_merges_equivalent_roots() {
    let sessions = vec![
        group_meta("a", Some("E:\\proj")),
        group_meta("b", Some("e:/proj/")),
        group_meta("c", Some("E:/other")),
        group_meta("d", None),
    ];
    let groups = group_sessions_by_project(&sessions);
    let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(labels, vec!["E:\\proj", "E:/other", "未知项目"]);
    assert_eq!(
        groups[0]
            .sessions
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    assert_eq!(groups[2].sessions.len(), 1);
}

/// 跨平台的等价写法：相对路径 `proj/` 与 `proj` 归一化后相同，应并组。
#[test]
fn group_sessions_by_project_merges_relative_equivalent_roots() {
    let sessions = vec![
        group_meta("a", Some("proj/")),
        group_meta("b", Some("proj")),
        group_meta("c", Some("other")),
        group_meta("d", None),
    ];
    let groups = group_sessions_by_project(&sessions);
    let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(labels, vec!["proj/", "other", "未知项目"]);
    assert_eq!(
        groups[0]
            .sessions
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    assert_eq!(groups[2].sessions.len(), 1);
}

/// 测试导出 Markdown
#[test]
fn test_export_markdown() {
    let data = SessionData {
        id: "test-id".to_string(),
        title: Some("测试会话".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::Completed,
        config: SessionConfig::default(),
        messages: vec![
            ChatMessage::system("系统提示"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let md = SessionStore::export_markdown(&data);

    assert!(md.contains("# 测试会话"));
    assert!(md.contains("👤 User"));
    assert!(md.contains("🤖 Assistant"));
    assert!(md.contains("⚙️ System"));
    assert!(md.contains("你好"));
    assert!(md.contains("你好！"));
}

/// 测试导出 Markdown - 未命名会话
#[test]
fn test_export_markdown_no_title() {
    let data = SessionData {
        id: "test-id".to_string(),
        title: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::New,
        config: SessionConfig::default(),
        messages: vec![],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let md = SessionStore::export_markdown(&data);
    assert!(md.contains("# 未命名会话"));
}

/// 测试导出 Markdown - 带工具调用的消息
#[test]
fn test_export_markdown_with_tool_calls() {
    let data = SessionData {
        id: "test-id".to_string(),
        title: Some("工具调用测试".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::Running,
        config: SessionConfig::default(),
        messages: vec![ChatMessage::assistant_with_tools(
            "让我读取文件",
            vec![sinocode_models::types::ToolCall {
                id: "call_1".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: "{\"path\": \"/test.txt\"}".to_string(),
                },
            }],
        )],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let md = SessionStore::export_markdown(&data);
    assert!(md.contains("调用工具"));
    assert!(md.contains("read_file"));
}

/// 测试导出 JSON
#[test]
fn test_export_json() {
    let data = SessionData {
        id: "test-id".to_string(),
        title: Some("测试会话".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::Completed,
        config: SessionConfig::default(),
        messages: vec![ChatMessage::user("你好")],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let json = SessionStore::export_json(&data).unwrap();

    // 验证 JSON 格式正确
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["id"], "test-id");
    assert_eq!(parsed["title"], "测试会话");
    assert_eq!(parsed["messages"].as_array().unwrap().len(), 1);
}

/// 测试 SessionData 序列化和反序列化
#[test]
fn test_session_data_roundtrip() {
    let data = SessionData {
        id: "roundtrip-id".to_string(),
        title: Some("往返测试".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::WaitingForUser,
        config: SessionConfig::default(),
        messages: vec![
            ChatMessage::user("测试消息"),
            ChatMessage::assistant("回复消息"),
        ],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let json = serde_json::to_string(&data).unwrap();
    let deserialized: SessionData = serde_json::from_str(&json).unwrap();

    assert_eq!(deserialized.id, data.id);
    assert_eq!(deserialized.title, data.title);
    assert_eq!(deserialized.status, data.status);
    assert_eq!(deserialized.messages.len(), data.messages.len());
}

/// 测试 extract_metadata
#[test]
fn test_extract_metadata() {
    let data = SessionData {
        id: "meta-test-id".to_string(),
        title: Some("元数据测试".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::Running,
        config: SessionConfig::default(),
        messages: vec![
            ChatMessage::user("消息1"),
            ChatMessage::assistant("消息2"),
            ChatMessage::user("消息3"),
        ],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let json = serde_json::to_string(&data).unwrap();
    let metadata = SessionStore::extract_metadata(&json).unwrap();

    assert_eq!(metadata.id, "meta-test-id");
    assert_eq!(metadata.title, Some("元数据测试".to_string()));
    assert_eq!(metadata.status, SessionStatus::Running);
    assert_eq!(metadata.message_count, 3);
}

/// 测试 extract_metadata - 缺少必要字段
#[test]
fn test_extract_metadata_missing_fields() {
    let json = r#"{"title": "no id"}"#;
    let result = SessionStore::extract_metadata(json);
    assert!(result.is_err());
}

/// 测试完整流程：保存 → 列表 → 加载 → 删除
#[tokio::test]
async fn test_full_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 创建并保存会话
    let session = create_test_session();
    let mut messages = create_test_messages();
    let id = session.id().to_string();

    store.save(&session, &messages).await.unwrap();

    // 列表查询
    let list = store.list().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id);

    // 加载
    let loaded = store.load(&id).await.unwrap();
    assert_eq!(loaded.id, id);
    assert_eq!(loaded.messages.len(), 3);

    // 追加消息并重新保存
    messages.push(ChatMessage::user("追加消息"));
    store.save(&session, &messages).await.unwrap();

    // 重新加载验证
    let loaded = store.load(&id).await.unwrap();
    assert_eq!(loaded.messages.len(), 4);

    // 删除
    store.delete(&id).await.unwrap();
    let list = store.list().await.unwrap();
    assert!(list.is_empty());
}

/// 测试会话文件路径生成
#[test]
fn test_session_file_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 合法 ID 应成功（可读式 ID，不再是 UUID）
    let valid_uuid = generate_session_id(None);
    let path = store.session_file_path(&valid_uuid).unwrap();
    assert_eq!(path, dir.path().join(format!("{}.json", valid_uuid)));
    assert!(store.session_file_path("abc-123").is_ok());

    // 非法 ID 应失败（含路径分隔符 / Windows 非法文件名字符 / "."、".."）
    assert!(store.session_file_path("../../etc/passwd").is_err());
    assert!(store.session_file_path("会话:123").is_err());
    assert!(store.session_file_path(".").is_err());
    assert!(store.session_file_path("..").is_err());
}

/// 测试 SQLite 索引与 JSON 文件的一致性
///
/// 验证 save/delete 后索引记录数与实际会话数一致，
/// 以及 list() 能正确从索引读取。
#[tokio::test]
async fn test_sqlite_index_consistency() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 初始索引应为空（或 0）
    assert_eq!(store.index_count().unwrap_or(0), 0);

    // 保存 3 个会话
    let mut ids = Vec::new();
    for _ in 0..3 {
        let session = create_test_session();
        let id = session.id().to_string();
        store.save(&session, &create_test_messages()).await.unwrap();
        ids.push(id);
    }

    // 索引应包含 3 条记录
    assert_eq!(store.index_count().unwrap_or(0), 3);

    // list() 应返回 3 条（优先从 SQLite 索引读取）
    let list = store.list().await.unwrap();
    assert_eq!(list.len(), 3);

    // 删除一个
    store.delete(&ids[0]).await.unwrap();

    // 索引应只剩 2 条
    assert_eq!(store.index_count().unwrap_or(0), 2);

    // list() 应返回 2 条
    let list = store.list().await.unwrap();
    assert_eq!(list.len(), 2);
    // 被删除的 id 不应出现在列表中
    assert!(!list.iter().any(|m| m.id == ids[0]));
}

/// 测试索引重建：删除 sessions.db 后 list() 应自动回退并重建
#[tokio::test]
async fn test_index_rebuild_on_missing() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = SessionStore::new(dir.path().to_path_buf());

        // 保存 2 个会话
        let session1 = create_test_session();
        let id1 = session1.id().to_string();
        store
            .save(&session1, &create_test_messages())
            .await
            .unwrap();

        let session2 = create_test_session();
        let id2 = session2.id().to_string();
        store
            .save(&session2, &create_test_messages())
            .await
            .unwrap();

        // 索引应有 2 条
        assert_eq!(store.index_count().unwrap_or(0), 2);

        // 记录 id 用于后续验证
        let ids = (id1, id2);

        // 显式 drop store，释放 SQLite 文件锁（Windows 上必须）
        drop(store);

        // 删除 SQLite 索引文件，模拟索引丢失
        let db_path = dir.path().join("sessions.db");
        let _ = std::fs::remove_file(&db_path);
        // WAL/SHM 临时文件也清理
        let _ = std::fs::remove_file(dir.path().join("sessions.db-wal"));
        let _ = std::fs::remove_file(dir.path().join("sessions.db-shm"));

        // 重新创建 store（重新打开索引）
        let store2 = SessionStore::new(dir.path().to_path_buf());

        // list() 应回退到 JSON 扫描并重建索引
        let list = store2.list().await.unwrap();
        assert_eq!(list.len(), 2);

        // 重建后索引应有 2 条
        assert_eq!(store2.index_count().unwrap_or(0), 2);

        // 验证两个 id 都在列表中
        let list_ids: Vec<&str> = list.iter().map(|m| m.id.as_str()).collect();
        assert!(list_ids.contains(&ids.0.as_str()));
        assert!(list_ids.contains(&ids.1.as_str()));
    }
}

/// M9: 测试并发保存同一会话不会导致数据丢失或文件损坏
///
/// 启动多个并发任务同时保存同一 session_id（带不同的消息内容），
/// 验证：
/// 1. 所有保存操作都能成功完成（无 panic、无写入失败）
/// 2. 最终文件存在且可被正确反序列化
/// 3. 文件内容是某一次完整保存的结果（而非多次写入交错的损坏数据）
#[tokio::test]
async fn test_concurrent_save_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));

    // 使用同一 session_id 进行并发保存（必须是合法 UUID 格式）
    let session_id = generate_session_id(None);

    // 构造 N 个不同的 SessionData 变体（每个有不同 user/assistant 内容，便于验证完整性）
    let n = 8;
    let mut handles = Vec::new();
    for i in 0..n {
        let store_clone = store.clone();
        let data = SessionData {
            id: session_id.clone(),
            title: Some(format!("concurrent-{}", i)),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::Running,
            config: SessionConfig::default(),
            messages: vec![
                ChatMessage::system("test"),
                ChatMessage::user(format!("variant-{}", i)),
                ChatMessage::assistant(format!("reply-{}", i)),
            ],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            goal_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree: None,
            project_root: None,

            message_feedback: Vec::new(),
        };
        handles.push(tokio::spawn(async move {
            store_clone.save_data(&data).await.expect("并发保存失败")
        }));
    }

    // 等待所有保存完成
    for handle in handles {
        handle.await.expect("task panicked");
    }

    // 验证文件存在且可加载
    let loaded = store.load(&session_id).await.expect("加载失败");
    assert_eq!(loaded.id, session_id);
    // 消息数量必须是某次完整保存的结果（3 条），不能是交错写入的损坏数据
    assert_eq!(
        loaded.messages.len(),
        3,
        "消息数量异常，可能是并发写入导致数据交错损坏"
    );

    // 验证消息内容成对一致（即 user/assistant 必须来自同一次保存）
    let user_content = loaded
        .messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    let assistant_content = loaded
        .messages
        .iter()
        .find(|m| m.role == "assistant")
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    assert!(
        user_content.starts_with("variant-"),
        "user 内容异常: {}",
        user_content
    );
    // 提取 variant 索引
    let idx: usize = user_content
        .strip_prefix("variant-")
        .and_then(|s| s.parse().ok())
        .expect("无法解析 variant 索引");
    assert_eq!(
        assistant_content,
        format!("reply-{}", idx),
        "user/assistant 不匹配，可能是并发写入交错: user={} assistant={}",
        user_content,
        assistant_content
    );
}

/// M9: 测试并发保存不同会话可以并行执行（不阻塞）
///
/// 不同 session_id 的保存应可并行，验证锁是 per-session 而非全局。
#[tokio::test]
async fn test_concurrent_save_different_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));

    let n = 5;
    let mut handles = Vec::new();
    for _ in 0..n {
        let store_clone = store.clone();
        let session_id = generate_session_id(None);
        let data = SessionData {
            id: session_id.clone(),
            title: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::New,
            config: SessionConfig::default(),
            messages: create_test_messages(),
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            goal_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree: None,
            project_root: None,

            message_feedback: Vec::new(),
        };
        handles.push(tokio::spawn(async move {
            store_clone.save_data(&data).await.expect("保存失败");
            session_id
        }));
    }

    let mut saved_ids = Vec::new();
    for handle in handles {
        saved_ids.push(handle.await.expect("task panicked"));
    }

    // 所有不同 session 都应成功保存
    assert_eq!(saved_ids.len(), n);
    let list = store.list().await.unwrap();
    assert_eq!(list.len(), n);
}

/// 测试 .bak 备份在保存时被创建
///
/// 保存已存在的会话时应生成 .bak 备份。
#[tokio::test]
async fn test_bak_backup_created_on_save() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let session_id = generate_session_id(None);
    let mut data = SessionData {
        id: session_id.clone(),
        title: Some("v1".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        status: SessionStatus::New,
        config: SessionConfig::default(),
        messages: create_test_messages(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    // 第一次保存（无 .bak 生成，因为文件不存在）
    store.save_data(&data).await.unwrap();

    let bak_path = dir.path().join(format!("{}.bak", session_id));
    assert!(
        !bak_path.exists(),
        "首次保存不应生成 .bak（无旧文件可备份）"
    );

    // 修改后第二次保存（应生成 .bak）
    data.title = Some("v2".to_string());
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    store.save_data(&data).await.unwrap();

    assert!(bak_path.exists(), "第二次保存应生成 .bak 备份");
    // .bak 内容应是 v1
    let bak_content = tokio::fs::read_to_string(&bak_path).await.unwrap();
    assert!(bak_content.contains("v1"), ".bak 应保留上一版内容");
}

/// 回归：并发保存不得产出「混血」.bak（坏备份）。
///
/// `atomic_write` 旧实现直接 `copy(主文件 → .bak)`：拷贝是字节级非原子操作。
/// 跨进程/跨实例并发保存同一会话（R13-SS-001 已承认 GUI 与 CLI 同时保存的真实
/// 场景）时，两份拷贝可能读到**不同版本**的主文件、又各自按自己的偏移写同一个
/// .bak —— 备份成为两个版本的字节混合，无法解析；主文件一旦损坏，load 的
/// .bak 兜底（见 mod.rs 恢复分支）也失败，两份全丢。
/// 修复后 .bak 走「唯一临时文件 + 原子 rename」，任何时刻都是完整版本。
///
/// 本测试用多个并发写者写入互不相同的大 payload（放大拷贝交错窗口），
/// 逐轮断言：主文件与 .bak 都必须与某个已知版本**逐字节一致**。
/// 注：旧代码在 Windows 上可能因 CopyFileEx 的目标独占共享模式而侥幸通过，
/// 在 POSIX 上两份拷贝必然可交错；本测试在两个平台都锁死修复后的不变量。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_concurrent_atomic_write_keeps_bak_intact() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));
    let path = dir.path().join("race.json");

    // 已知版本集合：v0 + 每个写者一个互不相同的 ~1MB payload
    let make_payload = |i: usize| -> Vec<u8> {
        format!(r#"{{"v":{},"pad":"{}"}}"#, i, "x".repeat(1024 * 1024)).into_bytes()
    };
    let mut versions: Vec<Vec<u8>> = vec![make_payload(0)];
    for i in 1..=12 {
        versions.push(make_payload(i));
    }

    // 初始版本落盘（此时无 .bak）
    store.atomic_write(&path, &versions[0]).await.unwrap();

    for round in 0..6 {
        let mut handles = Vec::new();
        for payload in versions.iter().skip(1) {
            let store = Arc::clone(&store);
            let path = path.clone();
            let payload = payload.clone();
            handles.push(tokio::spawn(async move {
                store.atomic_write(&path, &payload).await
            }));
        }
        for h in handles {
            h.await
                .expect("写入任务不应 panic")
                .expect("原子写不应失败");
        }

        // 主文件：必须是某次写入的完整结果（rename 原子性保证）
        let main = tokio::fs::read(&path).await.unwrap();
        assert!(
            versions.contains(&main),
            "第 {round} 轮：主文件必须是某个已知版本的完整内容（长度 {}）",
            main.len()
        );

        // .bak：必须也是某个已知版本的完整内容，不得是字节混合
        let bak_path = path.with_extension("bak");
        if bak_path.exists() {
            let bak = tokio::fs::read(&bak_path).await.unwrap();
            assert!(
                versions.contains(&bak),
                "第 {round} 轮：.bak 必须是某个已知版本的完整内容，不得是混血（长度 {}）",
                bak.len()
            );
        }

        // 不得残留临时文件（主 tmp 与 bak tmp 都应清理或落位）
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "第 {round} 轮：不应残留临时文件: {:?}",
            leftovers
        );
    }
}

/// 测试 prune_old_backups 清理过期 .bak 文件
///
/// 超过 max_age_days 的 .bak 应被清理
/// 新于 max_age_days 的应保留。
#[tokio::test]
async fn test_prune_old_backups() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 1. 创建一个"旧" .bak 文件（修改时间为 60 天前）
    let old_bak = dir.path().join("old-session.bak");
    tokio::fs::write(&old_bak, b"{}").await.unwrap();

    // 把修改时间设置为 60 天前
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 24 * 60 * 60);
    let _ = filetime::set_file_mtime(&old_bak, filetime::FileTime::from_system_time(old_time));

    // 2. 创建一个"新" .bak 文件（修改时间为当前）
    let new_bak = dir.path().join("new-session.bak");
    tokio::fs::write(&new_bak, b"{}").await.unwrap();

    // 3. 创建一个非 .bak 文件（不应被清理）
    let json_file = dir.path().join("session.json");
    tokio::fs::write(&json_file, b"{}").await.unwrap();

    // 执行清理：保留 30 天
    let pruned = store.prune_old_backups(30).await.unwrap();

    // 应清理 1 个（旧的）
    assert_eq!(pruned, 1, "应清理 1 个过期 .bak 文件");
    assert!(!old_bak.exists(), "旧 .bak 应被删除");
    assert!(new_bak.exists(), "新 .bak 应保留");
    assert!(json_file.exists(), "非 .bak 文件不应被清理");
}

/// 测试 prune_old_backups 在空目录上不报错
#[tokio::test]
async fn test_prune_old_backups_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let pruned = store.prune_old_backups(30).await.unwrap();
    assert_eq!(pruned, 0, "空目录应清理 0 个文件");
}

/// 测试 prune_old_backups 在不存在的目录上不报错
#[tokio::test]
async fn test_prune_old_backups_nonexistent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("does-not-exist");
    let store = SessionStore::new(nonexistent);

    let pruned = store.prune_old_backups(30).await.unwrap();
    assert_eq!(pruned, 0, "不存在的目录应清理 0 个文件");
}

// =============================================================================
// A 档：开放 JSONL 会话格式（sinocode-session-jsonl v1）
// =============================================================================

/// 构造一个带消息的 SessionData（不走 Session 运行时依赖）
fn build_jsonl_test_data() -> SessionData {
    let now = chrono::Utc::now();
    let mut data = SessionData {
        id: "test-session-jsonl".to_string(),
        title: Some("JSONL 测试会话".to_string()),
        created_at: now,
        updated_at: now,
        status: crate::session::SessionStatus::Completed,
        config: SessionConfig::default(),
        messages: Vec::new(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: Some("parent-session".to_string()),
        project_root: None,
        agent_loop_state: None,
        goal_state: None,
        model: Some("test-model".to_string()),
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 2,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        message_feedback: Vec::new(),
    };
    data.config.working_dir = Some("./test-cwd".to_string());
    data.messages = create_test_messages();
    data
}

/// 导出 JSONL：结构正确（头/消息逐行/meta 末行）
#[test]
fn test_export_jsonl_structure() {
    let data = build_jsonl_test_data();
    let jsonl = SessionStore::export_jsonl(&data).unwrap();

    let lines: Vec<&str> = jsonl.lines().collect();
    // 1 头 + N 消息 + 1 meta
    assert_eq!(lines.len(), 1 + data.messages.len() + 1);

    let head: SessionJsonlHeader = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(head.typ, "session");
    assert_eq!(head.version, SESSION_JSONL_VERSION);
    assert_eq!(head.id, "test-session-jsonl");
    assert_eq!(head.title.as_deref(), Some("JSONL 测试会话"));
    assert_eq!(head.parent_session_id.as_deref(), Some("parent-session"));
    assert_eq!(head.cwd.as_deref(), Some("./test-cwd"));

    // 条目 id 与 parent 链必须跟随消息的**稳定 id**（存储迁移后不再是
    // 位置式 m0/m1），这是 context_edit / 分支摘要能跨导出定位的前提。
    let first_id = data.messages[0]
        .id
        .as_deref()
        .expect("会话消息必须带稳定 id");
    let mid: SessionJsonlMessage = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(mid.typ, "message");
    assert_eq!(mid.id, first_id, "条目 id 必须等于消息稳定 id");
    assert!(mid.parent_id.is_none());

    let mid2: SessionJsonlMessage = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(mid2.parent_id.as_deref(), Some(first_id));
    assert_eq!(mid2.id, data.messages[1].id.as_deref().unwrap());

    let tail: SessionJsonlMeta = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(tail.typ, "meta");
    // meta.data 不应包含 messages（逐行展开，避免重复）
    assert!(
        tail.data.get("messages").is_none(),
        "meta.data 不应携带 messages"
    );
    assert_eq!(
        tail.data.get("model").and_then(|v| v.as_str()),
        Some("test-model")
    );
}

/// 导出 → 导入 → 再导出：幂等
#[test]
fn test_export_import_export_idempotent() {
    let data = build_jsonl_test_data();
    let jsonl1 = SessionStore::export_jsonl(&data).unwrap();

    let imported = SessionStore::import_jsonl(&jsonl1).unwrap();
    let jsonl2 = SessionStore::export_jsonl(&imported).unwrap();
    assert_eq!(jsonl1, jsonl2, "导出→导入→再导出必须幂等");
}

/// 导入恢复关键字段
#[test]
fn test_import_jsonl_restores_fields() {
    let data = build_jsonl_test_data();
    let jsonl = SessionStore::export_jsonl(&data).unwrap();
    let imported = SessionStore::import_jsonl(&jsonl).unwrap();

    assert_eq!(imported.id, data.id);
    assert_eq!(imported.title, data.title);
    assert_eq!(imported.parent_session_id, data.parent_session_id);
    assert_eq!(imported.model, data.model);
    assert_eq!(imported.iteration_count, data.iteration_count);
    assert_eq!(imported.messages.len(), data.messages.len());
    // 逐条消息往返一致
    let reimported_msgs = serde_json::to_string(&imported.messages).unwrap();
    let original_msgs = serde_json::to_string(&data.messages).unwrap();
    assert_eq!(reimported_msgs, original_msgs);
}

/// 无 meta 行：从头 + 消息行重建最小会话
#[test]
fn test_import_jsonl_without_meta_line() {
    let data = build_jsonl_test_data();
    let full = SessionStore::export_jsonl(&data).unwrap();
    let no_meta = full
        .lines()
        .filter(|l| !l.trim_start().starts_with(r#"{"typ":"meta""#));
    let text: String = no_meta.collect::<Vec<_>>().join("\n");

    let imported = SessionStore::import_jsonl(&text).unwrap();
    assert_eq!(imported.id, data.id);
    assert_eq!(imported.title, data.title);
    assert_eq!(imported.parent_session_id, data.parent_session_id);
    assert_eq!(imported.messages.len(), data.messages.len());
    // 无 meta：配置走默认
    assert_eq!(imported.iteration_count, 0);
    assert!(imported.model.is_none());
}

/// 拒绝：缺头 / 未知类型 / 版本不匹配
#[test]
fn test_import_jsonl_rejects_invalid() {
    // 缺会话头
    assert!(SessionStore::import_jsonl("{}").is_err());
    // 未知条目类型
    assert!(SessionStore::import_jsonl(
        r#"{"typ":"session","version":1,"id":"x","timestamp":"t"}
{"typ":"bogus"}"#
    )
    .is_err());
    // 版本不匹配
    assert!(SessionStore::import_jsonl(
        r#"{"typ":"session","version":99,"id":"x","timestamp":"t"}"#
    )
    .is_err());
    // 非 JSON 行
    assert!(SessionStore::import_jsonl(
        r#"{"typ":"session","version":1,"id":"x","timestamp":"t"}
not-json"#
    )
    .is_err());
}

/// 导入外部手写 JSONL（模拟 pi 风格：只有头 + 消息行，消息含 role/content）
#[test]
fn test_import_jsonl_foreign_handwritten() {
    let text = r#"{
  "typ":"session","version":1,"id":"foreign-1","timestamp":"2026-01-01T00:00:00Z","title":"外部导入"
}
{"typ":"message","id":"m0","parent_id":null,"timestamp":"","message":{"role":"user","content":"hi"}}
{"typ":"message","id":"m1","parent_id":"m0","timestamp":"","message":{"role":"assistant","content":"hello"}}
"#;
    let imported = SessionStore::import_jsonl(text).unwrap();
    assert_eq!(imported.id, "foreign-1");
    assert_eq!(imported.title.as_deref(), Some("外部导入"));
    assert_eq!(imported.messages.len(), 2);
    // 再导出幂等
    let roundtrip =
        SessionStore::import_jsonl(&SessionStore::export_jsonl(&imported).unwrap()).unwrap();
    assert_eq!(roundtrip.messages.len(), 2);
}

/// 导入 Pi v3 会话：`type`/`parentId` 键、Pi 消息形状、工具调用与压缩条目
#[test]
fn test_import_pi_v3_session() {
    let text = r#"{"type":"session","version":3,"id":"pi-1","timestamp":"2026-01-01T00:00:00Z","cwd":"/work"}
{"type":"message","id":"p1","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":[{"type":"text","text":"看一下目录"}]}}
{"type":"message","id":"p2","parentId":"p1","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"好的"},{"type":"toolCall","id":"call-1","name":"bash","arguments":{"command":"ls"}}]}}
{"type":"message","id":"p3","parentId":"p2","timestamp":"2026-01-01T00:00:03Z","message":{"role":"toolResult","toolCallId":"call-1","content":[{"type":"text","text":"a.txt"}],"isError":false}}
{"type":"compaction","id":"c1","parentId":"p3","timestamp":"2026-01-01T00:00:10Z","summary":"用户要求查看目录","firstKeptEntryId":"p1","tokensBefore":900}
"#;
    let imported = SessionStore::import_jsonl(text).unwrap();
    assert_eq!(imported.id, "pi-1");
    assert_eq!(imported.config.working_dir.as_deref(), Some("/work"));
    assert_eq!(imported.messages.len(), 3);
    let calls = imported.messages[1]
        .tool_calls
        .as_ref()
        .expect("Pi toolCall 块应转为 SinoCode tool_calls");
    assert_eq!(calls[0].id, "call-1");
    assert_eq!(calls[0].function.name, "bash");
    assert_eq!(imported.messages[2].role, "tool");
    assert_eq!(imported.messages[2].tool_call_id.as_deref(), Some("call-1"));
    let snapshot = imported.context_snapshot.expect("Pi 压缩应映射为快照");
    assert_eq!(
        snapshot.compacted_summary.as_deref(),
        Some("用户要求查看目录")
    );
    assert_eq!(snapshot.compactions[0].first_kept_index, 0);
}

// =============================================================================
// M1 持久化闭环：事件流 → 磁盘 → 回放 → 图
// =============================================================================
// 规划 §M1 验收：任务事件流必须随会话落盘并可原样回放，
// 且「由磁盘回放得到的图」与「直接回放内存事件流得到的图」必须完全一致
// ——这是 §4.1 核心不变式（图是事件流的纯函数投影）的端到端证明。

/// 构造一条最小任务事件流：创建 + 两次状态推进 + 一条 checkpoint
fn sample_task_events() -> Vec<crate::task::TaskEventLine> {
    use crate::task::{
        ConversationId, TaskEvent, TaskEventLine, TaskId, TaskOwnership, TaskRecord, TaskState,
    };

    let task_id = TaskId::new("t-1").expect("测试用任务 ID 非空");
    let conv = ConversationId::new("main").expect("测试用对话 ID 非空");
    let record = TaskRecord {
        id: task_id.clone(),
        kind: "implement".to_string(),
        ownership: TaskOwnership::Conversation {
            conversation: conv.clone(),
        },
        conversation_id: conv.clone(),
        conversations: vec![conv],
        background: false,
        abandon_on_restart: false,
        abort_requested: false,
        abort_reason: None,
        restarts: 0,
        checkpoint: serde_json::Value::Null,
        state: TaskState::Pending {
            phase: "init".to_string(),
        },
    };

    vec![
        TaskEventLine::new(
            0,
            1_700_000_000_000,
            task_id.clone(),
            TaskEvent::Created {
                record: Box::new(record),
            },
        ),
        TaskEventLine::new(
            1,
            1_700_000_000_001,
            task_id.clone(),
            TaskEvent::StateChanged {
                state: TaskState::Running {
                    phase: "coding".to_string(),
                },
                phase: Some("coding".to_string()),
            },
        ),
        TaskEventLine::new(
            2,
            1_700_000_000_002,
            task_id,
            TaskEvent::Checkpoint {
                checkpoint: serde_json::json!({"step": 3}),
            },
        ),
    ]
}

/// 构造一个带任务事件流的会话数据
fn session_data_with_task_events(events: Vec<crate::task::TaskEventLine>) -> SessionData {
    SessionData {
        id: "m1-task-events".to_string(),
        title: Some("M1 事件流落盘".to_string()),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        status: crate::session::SessionStatus::WaitingForUser,
        config: SessionConfig::default(),
        messages: vec![ChatMessage::user("起一个任务")],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: events,
        entry_tree: None,
        project_root: None,
        message_feedback: Vec::new(),
    }
}

/// 事件流随会话落盘后逐条保真，且回放得到的图与内存回放完全一致。
#[tokio::test]
async fn test_task_events_roundtrip_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let events = sample_task_events();
    let data = session_data_with_task_events(events.clone());
    store.save_data(&data).await.unwrap();

    // 1) 磁盘往返：事件流逐条保真（不丢字段、不改顺序）
    let loaded = store.load("m1-task-events").await.unwrap();
    assert_eq!(
        loaded.task_events, events,
        "任务事件流必须随会话 JSON 原样落盘并恢复"
    );

    // 2) 回放一致：由磁盘恢复的事件流回放，与直接回放内存事件流等价
    let from_disk = loaded.task_graph();
    let from_memory = crate::task::TaskGraph::replay(events.iter());
    assert_eq!(
        from_disk, from_memory,
        "图必须是事件流的纯函数投影：磁盘回放 == 内存回放"
    );
    assert_eq!(from_disk.skipped, 0, "合法事件流不应有跳过行");
    assert_eq!(from_disk.last_seq, Some(2));

    // 3) 图内容正确：任务存在且已推进到 Running/coding
    let graph = from_disk.graph;
    assert_eq!(graph.tasks().count(), 1);
    let task_id = crate::task::TaskId::new("t-1").unwrap();
    let rec = graph.get(&task_id).expect("回放后任务应存在");
    assert_eq!(
        rec.state,
        crate::task::TaskState::Running {
            phase: "coding".to_string()
        }
    );
    assert_eq!(rec.checkpoint, serde_json::json!({"step": 3}));
}

/// 老会话（JSON 里没有 `task_events` 字段）加载后得到空图，且不报错。
#[tokio::test]
async fn test_legacy_session_without_task_events() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 用真实结构生成老格式：空事件流因 skip_serializing_if 不会出现在 JSON 里，
    // 正好等价于「加字段之前写出的老会话文件」。
    // 手工拼最小 JSON 会因 config 的必填子结构变化而脆弱，故这里走序列化路径。
    let legacy = session_data_with_task_events(Vec::new());
    let mut value = serde_json::to_value(&legacy).unwrap();
    let obj = value.as_object_mut().unwrap();
    assert!(
        !obj.contains_key("task_events"),
        "空事件流不应被序列化，等同老文件形态"
    );
    obj.insert("id".to_string(), serde_json::json!("legacy-no-tasks"));
    let path = dir.path().join("legacy-no-tasks.json");
    std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();

    let loaded = store.load("legacy-no-tasks").await.unwrap();
    assert!(
        loaded.task_events.is_empty(),
        "老会话无 task_events 字段时应默认空流（零迁移）"
    );
    let outcome = loaded.task_graph();
    assert_eq!(outcome.skipped, 0);
    assert_eq!(outcome.last_seq, None);
    assert_eq!(outcome.graph.tasks().count(), 0, "老会话任务图应为空");
}

/// M5 端到端：创建任务 → 中途「kill」→ 重启恢复 → 图与磁盘一致。
///
/// 模拟方式：把「运行中未收尾」的事件流落盘后丢弃所有内存态（等价于进程被杀），
/// 再走 `SessionStore::load` + `task_graph()` 回放 + `plan_restart` 推导，
/// 然后把恢复事件追加落盘并重新加载，验证两次回放结果一致。
#[tokio::test]
async fn test_restart_recovery_matches_disk() {
    use crate::task::restart::{plan_restart, RestartPolicy};
    use crate::task::{
        ConversationId, OutcomeStatus, TaskEvent, TaskEventLine, TaskId, TaskOwnership, TaskRecord,
        TaskState,
    };

    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    // 1) 「创建」：父任务标记 abandon_on_restart，带一个存活子任务
    let parent_id = TaskId::new("p-1").unwrap();
    let child_id = TaskId::new("c-1").unwrap();
    let parent_conv = ConversationId::new("parent").unwrap();
    let child_conv = ConversationId::new("child").unwrap();

    let parent_record = TaskRecord {
        id: parent_id.clone(),
        kind: "implement".to_string(),
        ownership: TaskOwnership::Conversation {
            conversation: parent_conv.clone(),
        },
        conversation_id: parent_conv.clone(),
        conversations: vec![parent_conv],
        background: false,
        abandon_on_restart: true,
        abort_requested: false,
        abort_reason: None,
        restarts: 0,
        checkpoint: serde_json::json!({"step": 2}),
        state: TaskState::Pending {
            phase: "init".to_string(),
        },
    };
    let child_record = TaskRecord {
        id: child_id.clone(),
        kind: "implement".to_string(),
        ownership: TaskOwnership::Task {
            parent: parent_id.clone(),
        },
        conversation_id: child_conv.clone(),
        conversations: vec![child_conv],
        background: false,
        abandon_on_restart: false,
        abort_requested: false,
        abort_reason: None,
        restarts: 0,
        checkpoint: serde_json::Value::Null,
        state: TaskState::Pending {
            phase: "init".to_string(),
        },
    };

    let events = vec![
        TaskEventLine::new(
            0,
            1_700_000_000_000,
            parent_id.clone(),
            TaskEvent::Created {
                record: Box::new(parent_record),
            },
        ),
        TaskEventLine::new(
            1,
            1_700_000_000_001,
            parent_id.clone(),
            TaskEvent::StateChanged {
                state: TaskState::Running {
                    phase: "coding".to_string(),
                },
                phase: Some("coding".to_string()),
            },
        ),
        TaskEventLine::new(
            2,
            1_700_000_000_002,
            child_id.clone(),
            TaskEvent::Created {
                record: Box::new(child_record),
            },
        ),
        TaskEventLine::new(
            3,
            1_700_000_000_003,
            child_id.clone(),
            TaskEvent::StateChanged {
                state: TaskState::Running {
                    phase: "coding".to_string(),
                },
                phase: Some("coding".to_string()),
            },
        ),
    ];

    let mut data = session_data_with_task_events(events.clone());
    data.id = "m5-restart".to_string();
    store.save_data(&data).await.unwrap();
    // 此处丢弃 data，等价于进程被 kill：内存图与视图全丢，只剩磁盘事件流
    drop(data);

    // 2) 「重启」：从磁盘回放重建图
    let loaded = store.load("m5-restart").await.unwrap();
    let replayed = loaded.task_graph();
    assert_eq!(replayed.skipped, 0, "崩溃前的事件流必须可完整回放");
    assert_eq!(replayed.graph.tasks().count(), 2);
    assert_eq!(replayed.last_seq, Some(3));

    // 3) 按策略推导恢复计划：父任务离开 abandon_on_restart → 级联中止
    let next_seq = replayed.last_seq.map(|s| s + 1).unwrap_or(0);
    let plan = plan_restart(
        &replayed.graph,
        next_seq,
        1_700_000_000_100,
        &RestartPolicy::default(),
    );
    assert_eq!(
        plan.abandoned,
        vec![parent_id.clone(), child_id.clone()],
        "abandon_on_restart 必须级联到子任务"
    );
    assert!(plan.resumed.is_empty());
    assert!(!plan.events.is_empty());

    // seq 必须紧接磁盘最大 seq，否则重启后的事件会被回放判为乱序而丢弃
    assert_eq!(plan.events[0].seq, 4);

    // 4) 恢复事件原子落盘（模拟逐条追加后保存），再次加载
    let mut after_events = events.clone();
    after_events.extend(plan.events.iter().cloned());
    let mut data = loaded;
    data.task_events = after_events.clone();
    store.save_data(&data).await.unwrap();

    let reloaded = store.load("m5-restart").await.unwrap();
    let after = reloaded.task_graph();
    assert_eq!(after.skipped, 0, "恢复事件必须全部可回放");
    assert_eq!(
        after.graph,
        crate::task::TaskGraph::replay(after_events.iter()).graph,
        "重启后图必须严格等于磁盘事件流回放（图与磁盘一致）"
    );

    // 5) 语义校验：父任务仍有存活子任务 → Completing(aborted)；子任务 Terminal(aborted)
    let parent = after.graph.get(&parent_id).unwrap();
    assert!(
        matches!(
            parent.state,
            TaskState::Completing {
                outcome_status: OutcomeStatus::Aborted,
                ..
            }
        ),
        "父任务应处于 Completing(aborted)，实际 {:?}",
        parent.state
    );
    let child = after.graph.get(&child_id).unwrap();
    assert!(matches!(child.state, TaskState::Terminal(_)));
    assert_eq!(
        child.state.outcome().map(|o| o.status),
        Some(OutcomeStatus::Aborted)
    );
    assert!(child.abort_requested, "级联中止必须留下中止标记");
}

#[test]
fn strip_retrieved_context_blocks_removes_injected_prefix() {
    let text = "<retrieved_context>\n[持久记忆] 某条旧结论\n</retrieved_context>\n\n真正的用户指令";
    assert_eq!(strip_retrieved_context_blocks(text), "真正的用户指令");
}

#[test]
fn strip_retrieved_context_blocks_drops_unclosed_block() {
    // 未闭合的注入块按「到这里都是上下文」处理，宁可少显示也不外泄
    assert_eq!(
        strip_retrieved_context_blocks("<retrieved_context>\n半截内容"),
        ""
    );
}

#[test]
fn sanitize_messages_drops_context_only_user_turn() {
    let mut msgs = vec![
        ChatMessage::user("<retrieved_context>\n记忆\n</retrieved_context>"),
        ChatMessage::user("继续"),
        ChatMessage::assistant("好的"),
    ];
    sanitize_messages(&mut msgs);
    assert_eq!(msgs.len(), 2, "纯上下文载体不应作为用户消息保留");
    assert_eq!(msgs[0].content.as_text(), "继续");
}

#[test]
fn continuation_title_detection_covers_bare_and_host_wrapper() {
    assert!(is_continuation_session_title("继续"));
    assert!(is_continuation_session_title("【继续】"));
    assert!(is_continuation_session_title(
        "（系统提示）用户回复【继续】不是新指令…"
    ));
    assert!(!is_continuation_session_title("修复 /resume 列表"));
    assert!(!is_continuation_session_title(""));
}

#[test]
fn continuation_prompt_detection_ignores_real_instructions() {
    assert!(is_continuation_prompt("继续"));
    assert!(is_continuation_prompt("  继续。 "));
    assert!(is_continuation_prompt(
        "<retrieved_context>\n记忆\n</retrieved_context>\n继续"
    ));
    assert!(is_continuation_prompt(
        "（系统提示）用户回复【继续】不是新指令…"
    ));
    assert!(!is_continuation_prompt(
        "继续修 /resume 的列表，但要先补测试"
    ));
    assert!(!is_continuation_prompt(""));
}

/// 存盘与读盘两侧都要剥离注入的检索上下文：磁盘上不能留、恢复后不能回显。
#[tokio::test]
async fn save_and_load_strip_injected_retrieved_context() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let session = create_test_session();
    let id = session.id().to_string();
    let messages = vec![
        ChatMessage::user(
            "<retrieved_context>\n[持久记忆] 旧结论\n</retrieved_context>\n真正的指令",
        ),
        ChatMessage::assistant("好的"),
        ChatMessage::user("<retrieved_context>\n只有上下文\n</retrieved_context>"),
    ];
    store.save(&session, &messages).await.unwrap();

    let raw = std::fs::read_to_string(dir.path().join(format!("{id}.json"))).unwrap();
    assert!(!raw.contains("<retrieved_context>"), "磁盘上不得残留注入块");

    let loaded = store.load(&id).await.unwrap();
    assert_eq!(
        loaded.messages.len(),
        2,
        "纯上下文载体不应作为用户消息恢复出来"
    );
    assert_eq!(loaded.messages[0].content.as_text(), "真正的指令");
}

#[test]
fn continuation_prompt_detection_ignores_retrieved_context() {
    assert!(is_continuation_prompt("继续"));
    assert!(is_continuation_prompt(
        "<retrieved_context>\n[记忆] 旧结论\n</retrieved_context>\n\n继续"
    ));
    assert!(is_continuation_prompt(
        "（系统提示）用户回复【继续】不是新指令，而是…"
    ));
    assert!(!is_continuation_prompt("继续之前先修一下登录页"));
    assert!(!is_continuation_prompt(
        "<retrieved_context>\n只有上下文\n</retrieved_context>"
    ));
}

/// 「继续」续跑片段不是任务起点：载入任务起点时按时间把它接在后面，
/// 恢复出完整任务过程；重复载入不会重复拼接。
#[tokio::test]
async fn test_load_with_continuations_merges_fragment_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let base = Utc::now();
    let project = Some("d:/develop/demo".to_string());

    let mut root = SessionData::empty("root-task");
    root.title = Some("实现登录功能".to_string());
    root.project_root = project.clone();
    root.created_at = base;
    root.messages = vec![
        ChatMessage::user("实现登录功能"),
        ChatMessage::assistant("先看一下现有代码"),
    ];
    root.goal_state = Some(SessionGoalState::Active {
        condition: crate::goal_evaluator::GoalCondition::custom("完成登录", vec![]),
    });
    root.events = Some(vec![crate::agent::AgentStreamEvent::User {
        content: "实现登录功能".to_string(),
        images: Vec::new(),
        created_at: None,
    }]);

    let mut frag = SessionData::empty("frag-continue");
    frag.title = Some("继续".to_string());
    frag.project_root = project.clone();
    frag.created_at = base + chrono::Duration::seconds(1);
    frag.messages = vec![
        ChatMessage::user("用户回复【继续】不是新指令，请继续推进最初的目标任务。"),
        ChatMessage::assistant("继续实现登录接口"),
    ];
    frag.goal_state = Some(SessionGoalState::Cleared);
    frag.events = Some(vec![crate::agent::AgentStreamEvent::User {
        content: "继续实现登录接口".to_string(),
        images: Vec::new(),
        created_at: None,
    }]);

    let mut other = SessionData::empty("other-task");
    other.title = Some("修复导出乱码".to_string());
    other.project_root = project;
    other.created_at = base + chrono::Duration::seconds(2);
    other.messages = vec![ChatMessage::user("修复导出乱码")];

    for data in [&root, &frag, &other] {
        store.save_data(data).await.unwrap();
    }

    let merged = store.load_with_continuations("root-task").await.unwrap();
    assert_eq!(
        merged.messages.len(),
        3,
        "只接紧随其后的续跑片段，并丢弃续接指令本身"
    );
    assert_eq!(merged.messages[2].content.as_text(), "继续实现登录接口");
    assert_eq!(
        merged.goal_state,
        Some(SessionGoalState::Cleared),
        "续跑片段的显式目标状态必须覆盖主会话的旧状态"
    );
    assert_eq!(
        merged.events.as_ref().map(Vec::len),
        Some(2),
        "续跑片段的事件流必须并入主会话"
    );

    // 合并结果落盘后再载入：片段已是连续子序列，不得重复拼接
    store.save_data(&merged).await.unwrap();
    let again = store.load_with_continuations("root-task").await.unwrap();
    assert_eq!(again.messages.len(), 3, "重复载入必须幂等");
    assert_eq!(again.goal_state, Some(SessionGoalState::Cleared));
    assert_eq!(
        again.events.as_ref().map(Vec::len),
        Some(2),
        "重复载入不得重复追加片段事件"
    );
}

/// 旧版本 load_with_continuations 只合并消息（不合并 goal_state/events）：
/// 升级后重载必须补回片段的目标状态与事件流；但主会话已有新版写入的显式
/// 目标状态（例如后续 clear 的墓碑）时不得被旧片段状态覆盖。
#[tokio::test]
async fn test_load_with_continuations_backfills_legacy_merged_root() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let base = Utc::now();
    let project = Some("d:/develop/demo".to_string());

    let legacy_root = |id: &str, goal_state: Option<SessionGoalState>| {
        let mut root = SessionData::empty(id);
        root.title = Some("实现登录功能".to_string());
        root.project_root = project.clone();
        root.created_at = base;
        // 模拟旧版合并结果：消息已包含片段内容，但没有片段的事件/目标状态。
        root.messages = vec![
            ChatMessage::user("实现登录功能"),
            ChatMessage::assistant("继续实现登录接口"),
        ];
        root.goal_state = goal_state;
        root
    };

    let mut frag = SessionData::empty("frag-continue");
    frag.title = Some("继续".to_string());
    frag.project_root = project.clone();
    frag.created_at = base + chrono::Duration::seconds(1);
    frag.messages = vec![
        ChatMessage::user("用户回复【继续】不是新指令，请继续推进最初的目标任务。"),
        ChatMessage::assistant("继续实现登录接口"),
    ];
    frag.goal_state = Some(SessionGoalState::Cleared);
    frag.events = Some(vec![crate::agent::AgentStreamEvent::User {
        content: "继续实现登录接口".to_string(),
        images: Vec::new(),
        created_at: None,
    }]);

    let legacy = legacy_root("legacy-root", None);
    let newer = legacy_root(
        "newer-root",
        Some(SessionGoalState::Active {
            condition: crate::goal_evaluator::GoalCondition::custom("新目标", vec![]),
        }),
    );
    store.save_data(&legacy).await.unwrap();
    store.save_data(&newer).await.unwrap();
    store.save_data(&frag).await.unwrap();

    let merged = store.load_with_continuations("legacy-root").await.unwrap();
    assert_eq!(merged.messages.len(), 2, "已合并消息不得重复追加");
    assert_eq!(
        merged.goal_state,
        Some(SessionGoalState::Cleared),
        "旧版合并丢失的片段目标状态/墓碑必须补回"
    );
    assert_eq!(
        merged.events.as_ref().map(Vec::len),
        Some(1),
        "旧版合并丢失的片段事件流必须补回"
    );

    let preserved = store.load_with_continuations("newer-root").await.unwrap();
    assert_eq!(preserved.messages.len(), 2, "已合并消息不得重复追加");
    match preserved.goal_state {
        Some(SessionGoalState::Active { condition }) => {
            assert_eq!(
                condition.description, "新目标",
                "主会话显式状态不得被旧片段覆盖"
            )
        }
        other => panic!("主会话显式目标状态应保留，实际: {other:?}"),
    }
    assert!(
        preserved.events.is_none(),
        "主会话已有自身事件流时不得把旧片段事件乱序追加到末尾"
    );
}

/// 标题取首条「真实用户请求」：注入上下文、续跑提示、本地斜杠命令都不算。
#[test]
fn title_from_messages_skips_non_requests() {
    let messages = vec![
        ChatMessage::system("系统提示"),
        ChatMessage::user("<retrieved_context>只有注入上下文</retrieved_context>"),
        ChatMessage::user("继续"),
        ChatMessage::user("/resume 3"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("  把   登录接口\n补上  "),
    ];
    assert_eq!(
        title_from_messages(&messages).as_deref(),
        Some("把 登录接口 补上")
    );
    // 提示词类斜杠命令本身就是用户请求，保留
    assert_eq!(
        title_from_messages(&[ChatMessage::user("/review 这段代码")]).as_deref(),
        Some("/review 这段代码")
    );
    assert_eq!(title_from_messages(&[]), None);
}

/// 回归（v1.0.700）：引擎注入消息不是「首条真实用户请求」——导入投影的
/// `[分支摘要]`（存量无标记，按前缀兜底）与带 agent-injected 标记的注入
/// 消息都不得成为会话标题。
#[test]
fn title_from_messages_skips_agent_injected() {
    let messages = vec![
        ChatMessage::user("[分支摘要]\n另一分支的结论"),
        ChatMessage::user_injected("[上下文压缩摘要]\n早前对话摘要"),
        ChatMessage::user_injected("扩展注入的任意文本"),
        ChatMessage::user("修复导入会话的标题"),
    ];
    assert_eq!(
        title_from_messages(&messages).as_deref(),
        Some("修复导入会话的标题")
    );
    // 全是注入消息时回落 None（由调用方保留随机名）
    assert_eq!(
        title_from_messages(&[ChatMessage::user("[分支摘要]\n只有分支摘要")]),
        None
    );
}

/// 随机会话名认不出是哪个任务：有正文后落盘即改用首条用户请求，用户命名不覆盖。
#[tokio::test]
async fn save_replaces_memorable_title_with_first_user_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let mut data = SessionData::empty("auto-title-1");
    data.title = Some(crate::memorable_name::memorable_name_from_session_id(
        "auto-title-1",
    ));
    data.messages = vec![
        ChatMessage::system("系统提示"),
        ChatMessage::user("修复 GUI 斜杠命令进队列"),
        ChatMessage::assistant("好的"),
    ];
    store.save_data(&data).await.unwrap();
    let saved = store.load("auto-title-1").await.unwrap();
    assert_eq!(saved.title.as_deref(), Some("修复 GUI 斜杠命令进队列"));

    let mut named = saved;
    named.title = Some("我起的名字".to_string());
    store.save_data(&named).await.unwrap();
    assert_eq!(
        store.load("auto-title-1").await.unwrap().title.as_deref(),
        Some("我起的名字"),
        "用户命名过的标题不得被自动改名覆盖"
    );
}

/// 没有正文时仍回落随机名，不能留下空标题。
#[tokio::test]
async fn empty_session_keeps_memorable_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    store
        .save_data(&SessionData::empty("auto-title-empty"))
        .await
        .unwrap();
    let title = store
        .load("auto-title-empty")
        .await
        .unwrap()
        .title
        .unwrap_or_default();
    assert!(crate::memorable_name::is_memorable_name(&title));
}

/// 启动回填：只改标题仍是随机名且有正文的会话，且可重复执行。
#[tokio::test]
async fn backfill_auto_titles_renames_only_random_names() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let mut random = SessionData::empty("backfill-random");
    random.title = Some(crate::memorable_name::memorable_name_from_session_id(
        "backfill-random",
    ));
    random.messages = vec![ChatMessage::user("排查发布脚本失败")];
    let mut named = SessionData::empty("backfill-named");
    named.title = Some("用户命名".to_string());
    named.messages = vec![ChatMessage::user("另一个任务")];
    // 直接写 JSON 模拟存量数据：走 save_data 会被落盘钩子先改好名，就测不到回填了。
    // 索引为空时 list() 回退 JSON 扫描，正好覆盖这条路径。
    for data in [&random, &named, &SessionData::empty("backfill-empty")] {
        let path = dir.path().join(format!("{}.json", data.id));
        tokio::fs::write(path, serde_json::to_string(data).unwrap())
            .await
            .unwrap();
    }

    assert_eq!(store.backfill_auto_titles().await.unwrap(), 1);
    assert_eq!(
        store
            .load("backfill-random")
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("排查发布脚本失败")
    );
    assert_eq!(
        store.load("backfill-named").await.unwrap().title.as_deref(),
        Some("用户命名")
    );
    assert_eq!(
        store.backfill_auto_titles().await.unwrap(),
        0,
        "回填必须幂等"
    );
}

// ── 消息稳定 id / 旧会话兼容回放 ────────────────────────────────────────────

#[test]
fn ensure_message_ids_is_deterministic_unique_and_idempotent() {
    let mut messages = vec![
        ChatMessage::user("same"),
        ChatMessage::assistant("same"),
        ChatMessage::user("same"),
    ];
    for m in &mut messages {
        m.id = None; // 模拟完全没有 id 的旧会话
    }

    ensure_message_ids("s-legacy", &mut messages);
    let ids: Vec<String> = messages.iter().map(|m| m.id.clone().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        3,
        "位置不同但内容相同的消息也必须拿到不同 id"
    );

    // 已有 id 的调用是幂等的
    let mut again = messages.clone();
    ensure_message_ids("s-legacy", &mut again);
    assert_eq!(
        again.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>()
    );

    // 另一个进程加载同一旧文件，必须派生出完全相同的 id
    let mut fresh = messages.clone();
    for m in &mut fresh {
        m.id = None;
    }
    ensure_message_ids("s-legacy", &mut fresh);
    assert_eq!(
        fresh
            .iter()
            .map(|m| m.id.clone().unwrap())
            .collect::<Vec<_>>(),
        ids,
        "同一旧文件跨进程必须得到相同 id"
    );

    // 不同会话的派生 id 不应相同
    let mut other = messages.clone();
    for m in &mut other {
        m.id = None;
    }
    ensure_message_ids("s-other", &mut other);
    assert_ne!(other[0].id, messages[0].id);
}

#[test]
fn legacy_session_json_without_ids_round_trips_with_stable_ids() {
    let mut data = create_test_session().to_data();
    data.messages = vec![
        ChatMessage::user("旧消息"),
        ChatMessage::assistant("旧回答"),
    ];

    // 构造真正的旧文件：序列化后剥掉每条消息的 id（会话自身的 id 字段不动）
    let mut root = serde_json::to_value(&data).unwrap();
    let messages = root["messages"].as_array_mut().unwrap();
    assert!(messages[0].get("id").is_some(), "新格式默认写 id");
    for m in messages.iter_mut() {
        m.as_object_mut().unwrap().remove("id");
    }
    let legacy_json = serde_json::to_string(&root).unwrap();

    let mut loaded: SessionData = serde_json::from_str(&legacy_json).unwrap();
    assert!(
        loaded.messages.iter().all(|m| m.id.is_none()),
        "旧格式必须可读，且 id 为 None"
    );
    ensure_message_ids(&loaded.id, &mut loaded.messages);
    let ids: Vec<String> = loaded
        .messages
        .iter()
        .map(|m| m.id.clone().unwrap())
        .collect();

    // 写出后 JSON 带 id；再读回来 id 与内容都不变
    let saved = serde_json::to_string(&loaded).unwrap();
    let saved_value: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert!(saved_value["messages"][0].get("id").is_some());
    let reloaded: SessionData = serde_json::from_str(&saved).unwrap();
    assert_eq!(
        reloaded
            .messages
            .iter()
            .map(|m| m.id.clone().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(reloaded.messages.len(), 2);
    assert_eq!(reloaded.messages[0].content.as_text(), "旧消息");
    assert_eq!(reloaded.messages[1].content.as_text(), "旧回答");
}

#[tokio::test]
async fn store_load_migrates_legacy_file_and_preserves_ids() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let mut data = create_test_session().to_data();
    data.messages = vec![ChatMessage::user("A"), ChatMessage::assistant("B")];

    // 用 store 自己生成文件，再把消息里的 id 抹掉，模拟磁盘上的历史会话
    store.save_data(&data).await.unwrap();
    let path = store.session_file_path(&data.id).unwrap();
    let mut root: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for m in root["messages"].as_array_mut().unwrap().iter_mut() {
        m.as_object_mut().unwrap().remove("id");
    }
    std::fs::write(&path, serde_json::to_string(&root).unwrap()).unwrap();

    let loaded = store.load(&data.id).await.unwrap();
    let ids: Vec<String> = loaded
        .messages
        .iter()
        .map(|m| m.id.clone().expect("load 必须完成旧文件迁移"))
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);

    // 保存 → 再加载：稳定 id 不变，正文不变
    store.save_data(&loaded).await.unwrap();
    let reloaded = store.load(&data.id).await.unwrap();
    assert_eq!(
        reloaded
            .messages
            .iter()
            .map(|m| m.id.clone().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(reloaded.messages[1].content.as_text(), "B");
}

// ── 整段重写 / 快照持久化的 id 继承 ──────────────────────────────────────────

#[test]
fn compaction_carry_over_keeps_tail_ids_and_fills_new_messages() {
    let mut old = vec![
        ChatMessage::user("第一问"),
        ChatMessage::assistant("第一答"),
        ChatMessage::user("第二问"),
    ];
    ensure_message_ids("s-compact", &mut old);
    let old_ids: Vec<String> = old.iter().map(|m| m.id.clone().unwrap()).collect();

    // 压缩后：头部替换为摘要（新消息，无 id），尾部两条原样保留但重建时丢了 id
    // （`compacted_messages()` 从 PromptMessage 转换，`id: None`）
    let mut new = vec![
        ChatMessage::system("【历史摘要】前两条已压缩"),
        ChatMessage {
            id: None,
            ..old[1].clone()
        },
        ChatMessage {
            id: None,
            ..old[2].clone()
        },
    ];
    carry_over_message_ids(&old, &mut new);

    assert_eq!(
        new[1].id.as_deref(),
        Some(old_ids[1].as_str()),
        "压缩后未改动的尾部消息必须继承原 id"
    );
    assert_eq!(new[2].id.as_deref(), Some(old_ids[2].as_str()));
    assert!(
        new.iter().all(|m| m.id.is_some()),
        "压缩后不得留下无 id 消息（否则落盘按内容派生，id 会整体漂移）"
    );
    assert_eq!(
        new[0].id.as_deref().map(str::len),
        Some(32),
        "摘要等新消息应立即拿到 uuid，而不是留到落盘时派生"
    );
    // 幂等：再跑一次不改任何 id
    let before: Vec<_> = new.iter().map(|m| m.id.clone()).collect();
    carry_over_message_ids(&old, &mut new);
    assert_eq!(before, new.iter().map(|m| m.id.clone()).collect::<Vec<_>>());
}

#[test]
fn rewind_undo_snapshot_keeps_message_ids_across_persistence() {
    let mut data = create_test_session().to_data();
    data.messages = vec![
        ChatMessage::user("回滚前的问题"),
        ChatMessage::assistant("回滚前的回答"),
    ];
    ensure_message_ids(&data.id, &mut data.messages);
    let ids: Vec<String> = data
        .messages
        .iter()
        .map(|m| m.id.clone().unwrap())
        .collect();

    data.rewind_undo_snapshot = Some(crate::message_rewind::MessageRewindSnapshot {
        messages: data.messages.clone(),
        visible_message_count: 2,
        created_at: chrono::Utc::now(),
    });

    // 存盘再读：快照里的消息必须带着同一批 id（否则 undo_rewind 恢复出无 id 历史）
    let json = serde_json::to_string(&data).unwrap();
    let back: SessionData = serde_json::from_str(&json).unwrap();
    assert!(
        back.rewind_undo_snapshot.as_ref().unwrap().is_consistent(),
        "带 id 的快照仍应通过一致性校验"
    );
    let snapshot = back.rewind_undo_snapshot.unwrap();
    let restored: Vec<String> = snapshot
        .messages
        .iter()
        .map(|m| m.id.clone().expect("快照消息必须持久化 id"))
        .collect();
    assert_eq!(restored, ids);
    assert_eq!(snapshot.messages[0].content.as_text(), "回滚前的问题");
}

// =============================================================================
// P4：运行时条目树（分支 + context_edit）持久化与 JSONL 导出往返
// =============================================================================

/// 构造带条目树的 SessionData：活动路径 2 条消息 + 1 个分支（2 条消息）+
/// 1 条 context_edit（移除活动路径第 1 条）。
fn p4_session_data() -> SessionData {
    let mut m1 = ChatMessage::user("主线问题");
    m1.id = Some("pm1".into());
    let mut m2 = ChatMessage::assistant("主线回答");
    m2.id = Some("pm2".into());
    let mut b1 = ChatMessage::user("分支问题");
    b1.id = Some("pb1".into());
    let mut b2 = ChatMessage::assistant("分支回答");
    b2.id = Some("pb2".into());

    SessionData {
        id: "p4-tree".into(),
        title: Some("P4 条目树".into()),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        status: crate::session::SessionStatus::Completed,
        config: SessionConfig::default(),
        messages: vec![m1, m2],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: Some(crate::session_tree::RuntimeEntryTree {
            branches: vec![crate::session_tree::OffPathBranch {
                id: "branch-1".into(),
                root_parent: "pm1".into(),
                messages: vec![b1, b2],
                summary: Some("分支路径摘要".into()),
                created_at_ms: 1_700_000_000_000,
            }],
            edits: vec![crate::session_tree::ContextEditState {
                id: "edit-1".into(),
                target_id: "pm1".into(),
                replacement: None,
                created_at_leaf: "pm2".into(),
                created_at_ms: 1_700_000_000_001,
            }],
        }),
        project_root: None,
        message_feedback: Vec::new(),
    }
}

#[tokio::test]
async fn test_p4_entry_tree_persists_with_session_json() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let data = p4_session_data();
    store.save_data(&data).await.unwrap();

    let loaded = store.load("p4-tree").await.unwrap();
    let tree = loaded.entry_tree.expect("条目树必须随会话 JSON 落盘");
    assert_eq!(tree.branches.len(), 1);
    assert_eq!(tree.branches[0].messages.len(), 2);
    assert_eq!(tree.branches[0].messages[0].id.as_deref(), Some("pb1"));
    assert_eq!(tree.branches[0].summary.as_deref(), Some("分支路径摘要"));
    assert_eq!(tree.edits.len(), 1);
    assert_eq!(tree.edits[0].target_id, "pm1");
}

#[tokio::test]
async fn test_p4_jsonl_export_roundtrip_keeps_tree_and_active_leaf() {
    let data = p4_session_data();
    let jsonl = SessionStore::export_jsonl(&data).unwrap();

    // 导出条目：分支消息 + 分支摘要 + context_edit + 活动链（活动链在最后）
    assert!(jsonl.contains("\"pb1\""), "分支消息应导出为条目");
    assert!(jsonl.contains("branch_summary"), "分支摘要应导出");
    assert!(jsonl.contains("context_edit"), "context_edit 应导出");
    // 分支消息带唯一稳定 id 时直接采用；命名空间 id 仅在缺 id/碰撞时派生
    assert!(jsonl.contains("\"pb1\""));

    // 带 meta 导入：活动路径 = messages（不受分支影响），条目树原样恢复
    let imported = SessionStore::import_jsonl(&jsonl).unwrap();
    assert_eq!(
        imported
            .messages
            .iter()
            .map(|m| m.id.as_deref().expect("导入消息必须带 id"))
            .collect::<Vec<_>>(),
        vec!["pm1", "pm2"],
        "导入后活动路径必须是原活动链"
    );
    let tree = imported.entry_tree.expect("meta.data 应携带条目树");
    assert_eq!(tree.branches.len(), 1);
    assert_eq!(tree.branches[0].root_parent, "pm1");
    assert_eq!(tree.edits.len(), 1);
}

#[tokio::test]
async fn test_p4_jsonl_import_without_meta_projects_active_path_only() {
    let data = p4_session_data();
    let jsonl = SessionStore::export_jsonl(&data).unwrap();
    // 去掉 meta 行，模拟外部工具只消费条目
    let entries_only: String = jsonl
        .lines()
        .filter(|l| !l.contains("\"typ\":\"meta\""))
        .collect::<Vec<_>>()
        .join("\n");
    let imported = SessionStore::import_jsonl(&entries_only).unwrap();
    // 非 meta 导入走压缩/编辑投影：pm1 被编辑移除 → 只剩 pm2
    let texts: Vec<String> = imported
        .messages
        .iter()
        .map(|m| m.content.as_text())
        .collect();
    assert_eq!(texts, vec!["主线回答"], "投影应应用 context_edit 移除 pm1");
    assert!(
        imported.entry_tree.is_none(),
        "非 meta 导入不恢复条目树（活动路径线性导入）"
    );
}

// =============================================================================
// 归档标记（sidecar）回归：GUI 标签右键「归档本对话」依赖它持久化
// =============================================================================

/// 归档标记必须落盘到独立 sidecar，且跨 SessionStore 实例可见（重开应用后仍已归档）
#[tokio::test]
async fn archive_flag_persists_across_store_instances() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let session = create_test_session();
    let session_id = session.id().to_string();
    store.save(&session, &create_test_messages()).await.unwrap();

    // 初始无归档
    assert!(store.archived_ids().await.unwrap().is_empty());

    store.set_session_archived(&session_id, true).await.unwrap();
    assert!(store.archived_ids().await.unwrap().contains(&session_id));

    // 新实例（模拟重开应用）仍能读到归档标记
    let reopened = SessionStore::new(dir.path().to_path_buf());
    assert!(reopened.archived_ids().await.unwrap().contains(&session_id));

    // 取消归档是可逆的
    reopened
        .set_session_archived(&session_id, false)
        .await
        .unwrap();
    assert!(!store.archived_ids().await.unwrap().contains(&session_id));
}

/// 归档不删除会话：会话文件与内容必须保持可加载（对话历史里仍可重新打开）
#[tokio::test]
async fn archiving_keeps_session_loadable() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let session = create_test_session();
    let session_id = session.id().to_string();
    store.save(&session, &create_test_messages()).await.unwrap();

    store.set_session_archived(&session_id, true).await.unwrap();

    let loaded = store.load(&session_id).await.unwrap();
    assert_eq!(loaded.id, session_id);
    assert_eq!(loaded.messages.len(), 3);
}

/// 归档不存在的会话必须报错，且不能把垃圾 id 写进 sidecar
#[tokio::test]
async fn archiving_unknown_session_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());

    let err = store.set_session_archived("not-exist", true).await;
    assert!(err.is_err());
    assert!(store.archived_ids().await.unwrap().is_empty());
}

/// 删除会话时清理归档标记，避免同 id 会话重建后被误判为已归档
#[tokio::test]
async fn deleting_session_drops_archive_flag() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let session = create_test_session();
    let session_id = session.id().to_string();
    store.save(&session, &create_test_messages()).await.unwrap();
    store.set_session_archived(&session_id, true).await.unwrap();
    assert!(store.archived_ids().await.unwrap().contains(&session_id));

    store.delete(&session_id).await.unwrap();
    assert!(store.archived_ids().await.unwrap().is_empty());
}

/// sidecar 损坏时按「无归档」降级，不能拖垮 archived_ids 的调用方（会话列表）
#[tokio::test]
async fn corrupted_archive_index_degrades_to_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    tokio::fs::write(dir.path().join("archived_sessions.json"), b"{not json")
        .await
        .unwrap();

    let ids = store.archived_ids().await.unwrap();
    assert!(ids.is_empty());
}

#[test]
fn session_goal_state_roundtrip_and_legacy_events_fallback() {
    let goal = crate::goal_evaluator::GoalCondition::custom("目标", vec!["条件".to_string()]);
    let active = SessionGoalState::Active {
        condition: goal.clone(),
    };
    let json = serde_json::to_string(&active).unwrap();
    assert!(json.contains("\"status\":\"active\""), "{json}");
    assert_eq!(
        serde_json::from_str::<SessionGoalState>(&json).unwrap(),
        active
    );
    assert_eq!(active.condition(), Some(&goal));

    let cleared = SessionGoalState::Cleared;
    assert_eq!(
        serde_json::to_string(&cleared).unwrap(),
        r#"{"status":"cleared"}"#
    );
    assert!(cleared.is_cleared());
    assert!(cleared.condition().is_none());

    let mut data = SessionData::empty("legacy-goal");
    data.goal_state = None;
    let value = serde_json::to_value(&data).unwrap();
    assert!(
        value.get("goal_state").is_none(),
        "None 必须省略，保持旧会话序列化字节不变"
    );
    let mut legacy: SessionData = serde_json::from_value(value).unwrap();
    assert!(legacy.goal_state.is_none());
    assert!(SessionGoalState::from_session(&legacy).is_none());

    legacy.events = Some(vec![crate::agent::AgentStreamEvent::GoalUpdated {
        condition: Some(goal.clone()),
        criteria_evaluations: Vec::new(),
    }]);
    assert_eq!(
        SessionGoalState::from_session(&legacy),
        Some(SessionGoalState::Active {
            condition: goal.clone()
        })
    );

    legacy
        .events
        .as_mut()
        .unwrap()
        .push(crate::agent::AgentStreamEvent::GoalUpdated {
            condition: None,
            criteria_evaluations: Vec::new(),
        });
    assert_eq!(
        SessionGoalState::from_session(&legacy),
        Some(SessionGoalState::Cleared),
        "旧会话最后一条 GoalUpdated(None) 必须恢复为清除墓碑"
    );

    legacy.goal_state = Some(SessionGoalState::Cleared);
    assert_eq!(
        SessionGoalState::from_session(&legacy),
        Some(SessionGoalState::Cleared),
        "显式 goal_state 优先于事件流"
    );
}

/// F17 回归：delete 前已取到旧写锁 Arc 的在途保存，不得在 delete 完成后
/// 写回文件、更新索引或同步镜像而让已删除会话“复活”；同 id 重建的新代次保存仍可落盘。
#[tokio::test]
async fn test_inflight_save_after_delete_does_not_resurrect_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));
    let session = create_test_session();
    let id = session.id().to_string();
    let path = dir.path().join(format!("{}.json", id));
    store.save(&session, &create_test_messages()).await.unwrap();
    assert!(path.exists());

    // 模拟在途 save：已拿到旧锁 Arc 并等锁，尚未开始落盘。
    let (generation, stale_lock) = store.get_write_lock(&id);
    let inflight = {
        let store_clone = Arc::clone(&store);
        let old_lock = Arc::clone(&stale_lock);
        let data = crate::session_store::SessionData::empty(&id);
        tokio::spawn(async move {
            let _guard = old_lock.lock().await;
            store_clone.save_data_locked(&data, generation).await
        })
    };

    // 删除会话：删文件 + 递增代次，锁表条目保留为墓碑。
    store.delete(&id).await.unwrap();
    assert!(!path.exists());

    // 释放旧的写锁占用，让在途保存继续；其代次已落后，必须被丢弃。
    drop(stale_lock);
    inflight.await.unwrap().unwrap();
    assert!(!path.exists(), "delete 后的旧代次在途保存不得复活会话文件");
    assert!(
        store.load(&id).await.is_err(),
        "已删除会话不得重新出现于 load 或索引中"
    );
    assert_eq!(store.index_count(), Some(0));

    // 同 id 重建：新代次保存必须正常放行。
    assert!(generation == 0, "首次锁代次应为 0");
    let rebuilt = store
        .save_data(&crate::session_store::SessionData::empty(&id))
        .await;
    assert!(rebuilt.is_ok(), "delete 后同 id 新会话保存应放行");
    assert!(path.exists());
}
