    use super::*;

    /// P1-2：rewind undo 快照必须真实落盘并可经 load 恢复（回放契约磁盘层）
    #[tokio::test]
    async fn test_p1_2_rewind_snapshot_persists_through_save_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 回滚前 4 条可见消息；当前（回滚后）只剩 2 条
        let pre_rewind = vec![
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
            ChatMessage::user("问题2"),
            ChatMessage::assistant("回答2"),
        ];
        let snapshot = MessageRewindSnapshot {
            messages: pre_rewind.clone(),
            visible_message_count: 4,
            created_at: Utc::now(),
        };
        let data = SessionData {
            id: "p1-2-rewind".to_string(),
            title: Some("回放契约".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::WaitingForUser,
            config: SessionConfig::default(),
            messages: vec![ChatMessage::user("问题1"), ChatMessage::assistant("回答1")],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: Some(snapshot),
            project_root: None,
        };

        store.save_data(&data).await.unwrap();
        let loaded = store.load("p1-2-rewind").await.unwrap();

        let restored = loaded
            .rewind_undo_snapshot
            .expect("rewind undo 快照必须随会话 JSON 落盘并恢复");
        assert_eq!(restored.messages.len(), 4);
        assert_eq!(restored.visible_message_count, 4);
        assert!(restored.is_consistent());
        // 当前消息仍为回滚后的 2 条
        assert_eq!(loaded.messages.len(), 2);
    }
