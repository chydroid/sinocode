use super::*;

/// 保存当前会话到 JSON 文件
pub(crate) async fn handle_save_session(session: &ReplSession) {
    match SessionStore::default_path() {
        Ok(_store) => {
            // 使用当前消息的第一条用户消息作为标题
            let title = session
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| truncate_str(&m.content.as_text(), 50));
            let session_id = sinocode_core::generate_session_id(None);
            let now = chrono::Utc::now();
            let data = sinocode_core::session_store::SessionData {
                id: session_id.clone(),
                title,
                created_at: now,
                updated_at: now,
                status: sinocode_core::session::SessionStatus::WaitingForUser,
                config: sinocode_core::session::SessionConfig::default(),
                messages: session.messages.clone(),
                snapshots: Vec::new(),
                snapshot_index: 0,
                events: None,
                parent_session_id: None,
                agent_loop_state: None,
                model: None,
                interrupt_reason: None,
                // R-FIX-2026-10-26（CLI 补齐）：落盘上下文快照，resume 时可恢复压缩历史
                context_snapshot: session.current_context_snapshot().await,

                iteration_count: 0,

                tool_call_decisions: std::collections::HashMap::new(),
                rewind_undo_snapshot: None,
                // 新导出/保存的会话：尚无任务事件流
                task_events: Vec::new(),
                project_root: None,
            };
            match serde_json::to_string_pretty(&data) {
                Ok(json) => {
                    // 直接写入文件
                    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
                    let dir = home.join(".sinocode").join("sessions");
                    let _ = std::fs::create_dir_all(&dir);
                    let path = dir.join(format!("{}.json", session_id));
                    match std::fs::write(&path, json) {
                        Ok(_) => println!("✅ 会话已保存 (ID: {})", session_id),
                        Err(e) => println!("[错误] 保存会话失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 序列化会话失败: {}", e),
            }
        }
        Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
    }
}

/// 导出当前会话为 Markdown 或 JSON
pub(crate) async fn handle_export_session(session: &ReplSession, args: &str) {
    // 支持 /export --json [file] 和 /export [file]（默认 Markdown）
    let (use_json, filename) = if let Some(rest) = args.strip_prefix("--json") {
        let rest = rest.trim();
        let fname = if rest.is_empty() {
            format!(
                "sinocode_session_{}.json",
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            )
        } else {
            rest.to_string()
        };
        (true, fname)
    } else {
        let fname = if args.is_empty() {
            format!(
                "sinocode_session_{}.md",
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            )
        } else {
            args.to_string()
        };
        (false, fname)
    };

    // 构造 SessionData 以复用 SessionStore 的导出方法
    let session_id = session
        .session_id
        .clone()
        .unwrap_or_else(|| sinocode_core::generate_session_id(None));
    let now = chrono::Utc::now();
    let data = sinocode_core::session_store::SessionData {
        id: session_id,
        title: session
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| truncate_str(&m.content.as_text(), 50)),
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::WaitingForUser,
        config: sinocode_core::session::SessionConfig::default(),
        messages: session.messages.clone(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        model: Some(session.current_model.clone()),
        interrupt_reason: None,
        // R-FIX-2026-10-26（CLI 补齐）：导出同样带上上下文快照
        context_snapshot: session.current_context_snapshot().await,

        iteration_count: 0,

        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        // 新导出/保存的会话：尚无任务事件流
        task_events: Vec::new(),
        project_root: None,
    };

    if use_json {
        match SessionStore::export_json(&data) {
            Ok(json) => match std::fs::write(&filename, &json) {
                Ok(_) => println!("[完成] 已导出 JSON 到 {}", filename),
                Err(e) => println!("[错误] 写入文件失败: {}", e),
            },
            Err(e) => println!("[错误] JSON 导出失败: {}", e),
        }
    } else {
        let md = SessionStore::export_markdown(&data);
        match std::fs::write(&filename, &md) {
            Ok(_) => println!("[完成] 已导出 Markdown 到 {}", filename),
            Err(e) => println!("[错误] 导出失败: {}", e),
        }
    }
}
