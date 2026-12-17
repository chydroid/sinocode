// =============================================================================
// 会话 v2 阶段 A：JSONL 镜像测试
// =============================================================================

use super::jsonl_mirror::mirror_flag_enabled;
use super::*;
use crate::session::SessionConfig;
use sinocode_models::types::ChatMessage;

fn test_data(id: &str, messages: Vec<ChatMessage>) -> SessionData {
    let now = Utc::now();
    SessionData {
        id: id.to_string(),
        title: Some("镜像测试会话".to_string()),
        created_at: now,
        updated_at: now,
        status: SessionStatus::Completed,
        config: SessionConfig::default(),
        messages,
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        project_root: None,
        agent_loop_state: None,
        model: Some("test-model".to_string()),
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 3,
        tool_call_decisions: HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        message_feedback: Vec::new(),
    }
}

async fn mirror_text(dir: &std::path::Path, id: &str) -> String {
    tokio::fs::read_to_string(dir.join(format!("{}.jsonl", id)))
        .await
        .expect("镜像文件应存在")
}

fn count_lines(text: &str, needle: &str) -> usize {
    text.lines().filter(|l| l.contains(needle)).count()
}

/// 保存后生成镜像；头/消息/meta 齐全，可从镜像重建
#[tokio::test]
async fn test_mirror_created_on_save() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-create";
    let data = test_data(
        id,
        vec![
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好，有什么可以帮你？"),
        ],
    );

    store.save_data(&data).await.unwrap();

    let text = mirror_text(dir.path(), id).await;
    assert!(text.starts_with(r#"{"typ":"session""#), "首行应为会话头");
    assert_eq!(count_lines(&text, r#""typ":"messages""#), 1);
    assert_eq!(count_lines(&text, r#""typ":"meta""#), 1);

    let audit = store.mirror_audit(id).await.unwrap();
    assert!(audit.complete);
    assert_eq!(audit.messages, 2);
    assert_eq!(audit.truncated_tail_bytes, 0);

    let rebuilt = store.load_from_mirror(id).await.unwrap();
    assert_eq!(rebuilt.id, id);
    assert_eq!(rebuilt.title.as_deref(), Some("镜像测试会话"));
    assert_eq!(rebuilt.model.as_deref(), Some("test-model"));
    assert_eq!(rebuilt.iteration_count, 3);
    assert_eq!(
        serde_json::to_string(&rebuilt.messages).unwrap(),
        serde_json::to_string(&data.messages).unwrap()
    );
}

/// 追加消息：仅追加增量记录，不重复已有消息
#[tokio::test]
async fn test_mirror_appends_only_new_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-append";
    let mut messages = vec![ChatMessage::user("第一问")];

    store
        .save_data(&test_data(id, messages.clone()))
        .await
        .unwrap();
    let first_len = mirror_text(dir.path(), id).await.lines().count();

    messages.push(ChatMessage::assistant("第一答"));
    messages.push(ChatMessage::user("第二问"));
    store
        .save_data(&test_data(id, messages.clone()))
        .await
        .unwrap();

    let text = mirror_text(dir.path(), id).await;
    assert_eq!(
        text.lines().count(),
        first_len + 2,
        "应新增 1 条 messages + 1 条 meta"
    );
    assert_eq!(count_lines(&text, r#""typ":"messages""#), 2);
    // `from` 记录增量起点，避免陈旧消息被重复镜像
    assert!(text.contains(r#""from":1"#), "第二次追加应从下标 1 开始");
    assert_eq!(count_lines(&text, r#""typ":"replace""#), 0);

    let rebuilt = store.load_from_mirror(id).await.unwrap();
    assert_eq!(rebuilt.messages.len(), 3);
    assert_eq!(
        serde_json::to_string(&rebuilt.messages).unwrap(),
        serde_json::to_string(&messages).unwrap()
    );
}

/// 同数量但最后一条内容变化（流式收尾）→ 追加 replace 记录
#[tokio::test]
async fn test_mirror_replaces_updated_last_message() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-replace";

    let first = test_data(
        id,
        vec![ChatMessage::user("问题"), ChatMessage::assistant("部分")],
    );
    store.save_data(&first).await.unwrap();

    let mut second = first.clone();
    second.messages[1] = ChatMessage::assistant("完整回答");
    store.save_data(&second).await.unwrap();

    let text = mirror_text(dir.path(), id).await;
    assert_eq!(count_lines(&text, r#""typ":"replace""#), 1);
    assert!(text.contains(r#""index":1"#));

    let rebuilt = store.load_from_mirror(id).await.unwrap();
    assert_eq!(rebuilt.messages[1].content.as_text(), "完整回答");
    let audit = store.mirror_audit(id).await.unwrap();
    assert_eq!(audit.replace_records, 1);
}

/// 消息数减少（rewind / 压缩回退）→ reset 记录，重建以 reset 后为准
#[tokio::test]
async fn test_mirror_reset_on_message_shrink() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-reset";

    let long = test_data(
        id,
        vec![
            ChatMessage::user("一"),
            ChatMessage::assistant("二"),
            ChatMessage::user("三"),
        ],
    );
    store.save_data(&long).await.unwrap();

    let short = test_data(id, vec![ChatMessage::user("只剩一")]);
    store.save_data(&short).await.unwrap();

    let audit = store.mirror_audit(id).await.unwrap();
    assert_eq!(audit.reset_records, 1);
    assert_eq!(audit.messages, 1);

    let rebuilt = store.load_from_mirror(id).await.unwrap();
    assert_eq!(rebuilt.messages.len(), 1);
    assert_eq!(rebuilt.messages[0].content.as_text(), "只剩一");
}

/// 崩溃截断：最后一行不完整时忽略该行，仍可重建到最后一条完整记录
#[tokio::test]
async fn test_mirror_tolerates_truncated_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-truncated";
    let data = test_data(
        id,
        vec![
            ChatMessage::user("完整消息"),
            ChatMessage::assistant("也完整"),
        ],
    );
    store.save_data(&data).await.unwrap();

    // 模拟崩溃：追加一条写了一半的 meta 记录
    let path = dir.path().join(format!("{}.jsonl", id));
    let mut text = tokio::fs::read_to_string(&path).await.unwrap();
    text.push_str(r#"{"typ":"meta","data":{"id":"#);
    tokio::fs::write(&path, text).await.unwrap();

    let audit = store.mirror_audit(id).await.unwrap();
    assert!(!audit.complete, "存在截断尾行时不应判定为完整");
    assert!(audit.truncated_tail_bytes > 0);

    let rebuilt = store.load_from_mirror(id).await.unwrap();
    assert_eq!(rebuilt.messages.len(), 2);
    assert_eq!(rebuilt.messages[1].content.as_text(), "也完整");
}

/// 中间行损坏（非尾部截断）→ 明确报错，不静默产出残缺会话
#[tokio::test]
async fn test_mirror_rejects_middle_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-corrupt";
    store
        .save_data(&test_data(id, vec![ChatMessage::user("一")]))
        .await
        .unwrap();

    let path = dir.path().join(format!("{}.jsonl", id));
    let text = tokio::fs::read_to_string(&path).await.unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.insert(1, "not-json");
    tokio::fs::write(&path, lines.join("\n") + "\n")
        .await
        .unwrap();

    assert!(store.load_from_mirror(id).await.is_err());
    assert!(store.mirror_audit(id).await.is_err());
}

/// 删除会话同时清理镜像
#[tokio::test]
async fn test_mirror_removed_with_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-delete";
    store
        .save_data(&test_data(id, vec![ChatMessage::user("hi")]))
        .await
        .unwrap();
    assert!(dir.path().join(format!("{}.jsonl", id)).exists());

    store.delete(id).await.unwrap();
    assert!(!dir.path().join(format!("{}.json", id)).exists());
    assert!(!dir.path().join(format!("{}.jsonl", id)).exists());
}

/// 新进程（无内存进度）基于磁盘镜像继续增量追加，不重复历史消息
#[tokio::test]
async fn test_mirror_resumes_across_processes() {
    let dir = tempfile::tempdir().unwrap();
    let id = "mirror-resume";
    let first = test_data(
        id,
        vec![ChatMessage::user("一"), ChatMessage::assistant("二")],
    );
    {
        let store = SessionStore::new(dir.path().to_path_buf());
        store.save_data(&first).await.unwrap();
    }

    let mut second = first.clone();
    second.messages.push(ChatMessage::user("三"));
    {
        let store = SessionStore::new(dir.path().to_path_buf());
        store.save_data(&second).await.unwrap();

        let text = mirror_text(dir.path(), id).await;
        assert_eq!(count_lines(&text, r#""typ":"messages""#), 2);
        assert!(text.contains(r#""from":2"#), "新进程应从中断处继续追加");
        let rebuilt = store.load_from_mirror(id).await.unwrap();
        assert_eq!(rebuilt.messages.len(), 3);
    }
}

/// 镜像不承载事件流/快照（体积控制）：重建结果在这几个字段为空
#[tokio::test]
async fn test_mirror_omits_events_and_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let id = "mirror-meta-scope";
    let mut data = test_data(id, vec![ChatMessage::user("hi")]);
    data.events = Some(vec![crate::agent::AgentStreamEvent::System("x".into())]);
    store.save_data(&data).await.unwrap();

    let text = mirror_text(dir.path(), id).await;
    assert!(!text.contains(r#""events""#), "meta 不应携带事件流");
    assert!(!text.contains(r#""snapshots""#), "meta 不应携带快照栈");

    let rebuilt = store.load_from_mirror(id).await.unwrap();
    assert!(rebuilt.events.is_none());
    assert!(rebuilt.snapshots.is_empty());
    // 其余元数据仍完整保留
    assert_eq!(rebuilt.iteration_count, 3);
}

/// 未保存过的会话没有镜像 → 明确报错
#[tokio::test]
async fn test_load_from_missing_mirror_errors() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    assert!(store.load_from_mirror("no-such-session").await.is_err());
    assert!(store.mirror_audit("no-such-session").await.is_err());
}

/// 开关解析：缺省开启，显式关闭值生效
#[test]
fn test_mirror_flag_parsing() {
    assert!(mirror_flag_enabled(None));
    assert!(mirror_flag_enabled(Some("1")));
    assert!(mirror_flag_enabled(Some("true")));
    assert!(!mirror_flag_enabled(Some("0")));
    assert!(!mirror_flag_enabled(Some("false")));
    assert!(!mirror_flag_enabled(Some(" OFF ")));
    assert!(!mirror_flag_enabled(Some("no")));
}
