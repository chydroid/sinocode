use super::*;

/// 当前运行时的条目树（空树 → `None`，落盘时省略字段以实现旧会话零迁移）。
///
/// `/save`、退出自动保存与 TUI 退出保存共用：漏传会让 `/branch` `/checkout`
/// `/context-edit` 的结果只在内存里，重启后全丢。
pub(crate) fn runtime_entry_tree(
    session: &ReplSession,
) -> Option<sinocode_core::session_tree::RuntimeEntryTree> {
    session
        .agent_loop
        .as_ref()
        .map(|al| al.entry_tree())
        .filter(|tree| !tree.is_empty())
        .cloned()
}

/// 当前运行时的显式目标状态（供会话保存覆盖旧快照）。
pub(crate) fn runtime_goal_state(
    session: &ReplSession,
) -> Option<sinocode_core::session_store::SessionGoalState> {
    session.agent_loop.as_ref().and_then(|agent_loop| {
        sinocode_core::session_store::SessionGoalState::from_runtime(
            agent_loop.goal_condition(),
            agent_loop.goal_restore_suppressed(),
        )
    })
}

/// 构造待落盘的会话数据：若已有同 ID 会话，则保留其创建时间、配置、快照栈、
/// 任务事件流等运行态，只覆盖消息/上下文快照/条目树/更新时间。
///
/// 此前 `/save` 与 REPL 退出保存都按“新会话”构造并整份覆盖，
/// `--resume` 后退出会把旧会话的任务事件流、创建时间、撤销快照与配置全部清空。
///
/// `entry_tree` 必须由调用方从**当前运行时**传入（`AgentLoop::entry_tree()`），
/// 不能沿用 `existing` 里的旧值：`/branch`、`/checkout`、`/context-edit` 只改
/// 内存树，旧值会让重启后的分支停留在上次保存的时刻；`/clear` 后运行时树为空，
/// 传 `None` 覆盖才能让清空真正落盘（否则旧分支会被“复活”）。
#[allow(clippy::too_many_arguments)] // 与 SessionData 字段一一对应，拆结构体会让调用点更啰嗦
pub(crate) fn build_session_data(
    existing: Option<sinocode_core::session_store::SessionData>,
    id: String,
    title: Option<String>,
    messages: Vec<sinocode_models::types::ChatMessage>,
    context_snapshot: Option<sinocode_core::context::ContextSnapshot>,
    entry_tree: Option<sinocode_core::session_tree::RuntimeEntryTree>,
    status: sinocode_core::session::SessionStatus,
    goal_state: Option<sinocode_core::session_store::SessionGoalState>,
) -> sinocode_core::session_store::SessionData {
    let now = chrono::Utc::now();
    match existing {
        Some(mut data) => {
            data.id = id;
            data.updated_at = now;
            data.status = status;
            data.messages = messages;
            data.context_snapshot = context_snapshot;
            data.entry_tree = entry_tree;
            // None 表示当前没有可观测的引擎状态（如引擎重建失败），不能
            // 擦掉磁盘上已有的 Active/Cleared；显式清除会传 Some(Cleared)。
            if let Some(goal_state) = goal_state {
                data.goal_state = Some(goal_state);
            }
            if data.title.is_none() {
                data.title = title;
            }
            data
        }
        None => sinocode_core::session_store::SessionData {
            id,
            title,
            created_at: now,
            updated_at: now,
            status,
            config: sinocode_core::session::SessionConfig::default(),
            messages,
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            goal_state,
            model: None,
            interrupt_reason: None,
            context_snapshot,
            iteration_count: 0,
            tool_call_decisions: std::collections::HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree,
            project_root: None,
            message_feedback: Vec::new(),
        },
    }
}

/// 把历史会话 `session_id` 载入当前 REPL 会话（与 TUI `cmd_resume` / 选择器回车
/// 同一套语义：丢弃当前引擎 → 重建 → 回灌历史与压缩快照 → 任务事件宿主重建）
///
/// 调用方负责取到 `SessionData`（`/resume` 显式 ID、选择器回车、`/sessions` 列表
/// 等），本函数只做「换会话」这一步，避免两处各写一份重复的重建逻辑。
pub(crate) async fn resume_session_into(
    session: &mut ReplSession,
    session_id: String,
    data: sinocode_core::session_store::SessionData,
) {
    session.messages = data.messages.clone();
    session.session_id = Some(session_id.clone());
    session.session_title = data.title.clone();
    // 累计用量计数属于被换掉的会话：/status、/context、/cost 直接读这几项，
    // 不清零会把上一会话的 token/费用算进新会话（与 /clear 的 reset_conversation 同口径）。
    session.total_prompt_tokens = 0;
    session.total_completion_tokens = 0;
    session.total_cache_read_tokens = 0;
    sinocode_core::process_title::set_client_session_title(&session_id);
    // 进程标题先写，窗口标题最后写：Windows 上 proctitle 会改控制台标题，
    // 顺序反了会把会话标题覆盖成 sinocode:c:<id>。
    crate::terminal_title::sync_terminal_title(
        crate::terminal_title::CliSurface::Repl,
        session.session_title.as_deref(),
    );
    // 先丢弃当前引擎，避免 rebuild 把**旧会话**的压缩快照搬运到目标会话；
    // 随后恢复目标会话自己的快照。
    session.agent_loop = None;
    // 任务事件宿主绑定旧 session_id，必须重建，否则恢复后的事件继续写入旧会话文件。
    session.task_event_host = None;
    session.planned_steps.clear();
    // 重建引擎并回灌历史（复用 rebuild 的子代理重注入/审批通道重连）
    session.rebuild_agent_loop();
    if let Some(ref mut al) = session.agent_loop {
        al.set_messages(session.messages.clone());
        // P4：恢复运行时条目树——否则 `/branch` 与 `/context-edit` 的结果在
        // `/resume` 后消失（消息还在，但分支不可切换、编辑不再投影）。
        if let Some(tree) = data.entry_tree.clone() {
            al.set_entry_tree(tree);
        }
        if let Some(ref snapshot) = data.context_snapshot {
            al.restore_from_context_snapshot(snapshot);
        }
        match sinocode_core::session_store::SessionGoalState::from_session(&data) {
            Some(sinocode_core::session_store::SessionGoalState::Active { condition }) => {
                al.set_goal_condition(condition);
            }
            Some(sinocode_core::session_store::SessionGoalState::Cleared) => {
                al.clear_goal_condition();
            }
            None => {}
        }
    }
    *session.context_snapshot.write().await = data.context_snapshot.clone();
    match &data.title {
        Some(t) => println!(
            "📂 已恢复会话: {} (ID: {}, {} 条消息)",
            t,
            session_id,
            session.messages.len()
        ),
        None => println!(
            "📂 已恢复会话 (ID: {}, {} 条消息)",
            session_id,
            session.messages.len()
        ),
    }
}

/// 保存当前会话到 JSON 文件
pub(crate) async fn handle_save_session(session: &mut ReplSession) {
    match SessionStore::default_path() {
        Ok(store) => {
            // 使用当前消息的第一条用户消息作为标题
            let title = session
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| {
                    truncate_str(
                        &sinocode_core::session_store::strip_retrieved_context_blocks(
                            &m.content.as_text(),
                        ),
                        50,
                    )
                })
                .filter(|t| !t.trim().is_empty());
            // 复用当前会话 ID：每次 /save 新生成会把同一对话复制成多份，
            // 且退出自动保存还会再写一份。
            let session_id = session
                .session_id
                .clone()
                .unwrap_or_else(|| sinocode_core::generate_session_id(None));
            // 只把「文件不存在」当作新建会话；文件存在但损坏/读不动时中止保存，
            // 否则会整份覆盖掉快照栈、任务事件流与创建时间（.bak 也会被顶掉）。
            let existing = match store.load_existing(&session_id).await {
                Ok(existing) => existing,
                Err(e) => {
                    println!(
                        "[错误] 会话 {} 存在但读取失败，已中止保存以免覆盖原数据: {}",
                        session_id, e
                    );
                    return;
                }
            };
            let mut data = build_session_data(
                existing,
                session_id.clone(),
                title,
                session.messages.clone(),
                session.current_context_snapshot().await,
                runtime_entry_tree(session),
                sinocode_core::session::SessionStatus::WaitingForUser,
                runtime_goal_state(session),
            );
            if data.project_root.is_none() {
                data.project_root = Some(session.project_dir.to_string_lossy().into_owned());
            }
            match store.save_data(&data).await {
                Ok(_) => {
                    session.session_id = Some(session_id.clone());
                    session.session_title = data.title.clone();
                    crate::terminal_title::sync_terminal_title(
                        crate::terminal_title::CliSurface::Repl,
                        session.session_title.as_deref(),
                    );
                    println!("✅ 会话已保存 (ID: {})", session_id);
                }
                Err(e) => println!("[错误] 保存会话失败: {}", e),
            }
        }
        Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
    }
}

/// 解析 `/export` 的旗标与文件名（纯函数便于回归测试）。
///
/// 旗标（`--json` / `--jsonl` / `--html` / `--htm`，大小写不敏感）优先；
/// 无旗标时按文件名扩展名推断；两者都无 → Markdown。与 TUI 的
/// `parse_export_args` / `infer_export_format` 同口径。
pub(crate) fn parse_export_args(args: &str) -> (Option<&'static str>, String) {
    let mut flag: Option<&'static str> = None;
    let mut target_word: Option<&str> = None;
    for w in args.split_whitespace() {
        if w.starts_with("--") {
            let lowered = w.to_ascii_lowercase();
            if lowered == "--json" {
                flag = Some("json");
            } else if lowered == "--jsonl" {
                flag = Some("jsonl");
            } else if lowered == "--html" || lowered == "--htm" {
                flag = Some("html");
            }
            continue;
        }
        if target_word.is_none() {
            target_word = Some(w);
        }
    }
    let target = target_word.unwrap_or("").to_string();
    let lowered_target = target.to_ascii_lowercase();
    let format: Option<&'static str> = if let Some(f) = flag {
        Some(f)
    } else if lowered_target.ends_with(".jsonl") {
        Some("jsonl")
    } else if lowered_target.ends_with(".json") {
        Some("json")
    } else if lowered_target.ends_with(".html") || lowered_target.ends_with(".htm") {
        Some("html")
    } else {
        None
    };
    (format, target)
}

/// 导出当前会话为 Markdown、JSON、JSONL 或 HTML
///
/// 格式解析与 TUI `/export` 同口径（旗标优先、扩展名推断兜底）：裸写
/// `report.json` / `backup.jsonl` / `page.html` 必须按扩展名导出，否则
/// 会被当成文档名写出 Markdown；`--jsonl` 也必须被识别而不是切成 `--json`
/// 后把 `l` 当文档名。
pub(crate) async fn handle_export_session(session: &ReplSession, args: &str) {
    // 支持 /export [--json|--jsonl|--html] [file]（默认 Markdown）
    let (flag, target) = parse_export_args(args);
    let format = flag;
    let filename = if target.is_empty() {
        format!(
            "sinocode_session_{}.{}",
            chrono::Utc::now().format("%Y%m%d_%H%M%S"),
            format.unwrap_or("md")
        )
    } else {
        target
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
            .map(|m| {
                truncate_str(
                    &sinocode_core::session_store::strip_retrieved_context_blocks(
                        &m.content.as_text(),
                    ),
                    50,
                )
            })
            .filter(|t| !t.trim().is_empty()),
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
        goal_state: runtime_goal_state(session),
        model: Some(session.current_model.clone()),
        interrupt_reason: None,
        // R-FIX-2026-10-26（CLI 补齐）：导出同样带上上下文快照
        context_snapshot: session.current_context_snapshot().await,

        iteration_count: 0,

        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        // 新导出/保存的会话：尚无任务事件流
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,

        message_feedback: Vec::new(),
    };

    let write_export = |content: &str| -> std::io::Result<()> {
        if let Some(parent) = std::path::Path::new(&filename).parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&filename, content)
    };
    match format {
        Some("json") => match SessionStore::export_json(&data) {
            Ok(json) => match write_export(&json) {
                Ok(_) => println!("[完成] 已导出 JSON 到 {}", filename),
                Err(e) => println!("[错误] 写入文件失败: {}", e),
            },
            Err(e) => println!("[错误] JSON 导出失败: {}", e),
        },
        Some("jsonl") => match SessionStore::export_jsonl(&data) {
            Ok(jsonl) => match write_export(&jsonl) {
                Ok(_) => println!("[完成] 已导出 JSONL 到 {}", filename),
                Err(e) => println!("[错误] 写入文件失败: {}", e),
            },
            Err(e) => println!("[错误] JSONL 导出失败: {}", e),
        },
        Some("html") => {
            let html = SessionStore::export_html(&data);
            match write_export(&html) {
                Ok(_) => println!("[完成] 已导出 HTML 到 {}", filename),
                Err(e) => println!("[错误] 导出失败: {}", e),
            }
        }
        _ => {
            let md = SessionStore::export_markdown(&data);
            match write_export(&md) {
                Ok(_) => println!("[完成] 已导出 Markdown 到 {}", filename),
                Err(e) => println!("[错误] 导出失败: {}", e),
            }
        }
    }
}

/// `/runbook` 的落盘路径。
///
/// 会话在本项目里是 `~/.sinocode/sessions/{id}.json` 平铺文件，没有独立会话目录，
/// 因此 runbook 与同名会话放在同一目录：`{id}.runbook.md`。文件名带会话 id，
/// 避免多个会话互相覆盖；路径仍由 `SessionStore` 决定，不在这里重拼目录规则。
pub(crate) fn runbook_path(storage_dir: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    storage_dir.join(format!("{session_id}.runbook.md"))
}

/// 写入 runbook（单独抽出来，便于不启动 AgentLoop 就能测落盘行为）。
pub(crate) fn write_runbook_file(
    storage_dir: &std::path::Path,
    session_id: &str,
    markdown: &str,
) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(storage_dir)?;
    let path = runbook_path(storage_dir, session_id);
    std::fs::write(&path, markdown)?;
    Ok(path)
}

/// `/runbook`：把当前 AgentLoop 的系统变更台账渲染成 Markdown 并落盘。
///
/// 只读 `system_mutations`（运行时字段），不持久化、不调用模型。GUI 本轮未接入：
/// GUI 的命令分发在 `gui/src-tauri/src/commands/chat.rs`，本次刻意不修改。
pub(crate) fn handle_runbook(session: &mut ReplSession) {
    let markdown = match session.agent_loop.as_ref() {
        Some(agent_loop) => agent_loop.render_runbook(),
        None => {
            println!(
                "⚠ 当前没有 AgentLoop（简化循环模式），无法生成 runbook：\
                 系统变更台账只在 AgentLoop 运行时采集。"
            );
            return;
        }
    };

    let store = match SessionStore::default_path() {
        Ok(store) => store,
        Err(e) => {
            println!("[错误] 无法初始化会话存储，runbook 未写入: {}", e);
            return;
        }
    };
    // 未保存过的会话也要有稳定文件名；与 `/save` 一样先生成并复用会话 ID，
    // 之后 `/save` 会写同一个 `{id}.json`，runbook 不会变成孤儿。
    let session_id = session
        .session_id
        .clone()
        .unwrap_or_else(|| sinocode_core::generate_session_id(None));
    session.session_id = Some(session_id.clone());

    match write_runbook_file(store.storage_dir(), &session_id, &markdown) {
        Ok(path) => {
            let absolute = std::fs::canonicalize(&path).unwrap_or(path);
            println!("✅ 系统变更 runbook 已写入 {}", absolute.display());
            println!("   仅覆盖当前进程/当前会话内刚发生的系统变更（重启或 GUI 重建引擎后清空）。");
        }
        Err(e) => println!("[错误] 写入 runbook 失败: {}", e),
    }
}

/// 解析 `/feedback` 参数：`<message_id|last> <up|down> [--category <分类>] [--note <备注>]`。
///
/// 备注可以包含空格：`--note` 之后的所有 token 拼成一条备注；评分之后的裸文本
/// 同样按备注处理（兼容 `/feedback last down 答非所问`）。
pub(crate) fn parse_feedback_args(
    args: &str,
) -> Result<(String, String, Option<String>, Option<String>), String> {
    let mut iter = args.split_whitespace();
    let target = iter.next().ok_or_else(|| {
        "用法: /feedback <message_id|last> <up|down> [--category <分类>] [--note <备注>]"
            .to_string()
    })?;
    let rating = iter
        .next()
        .ok_or_else(|| "缺少评分（up|down）".to_string())?;
    let mut category: Option<String> = None;
    let mut note_parts: Vec<&str> = Vec::new();
    while let Some(tok) = iter.next() {
        match tok {
            "--category" | "-c" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--category 缺少取值".to_string())?;
                category = Some(val.to_string());
            }
            "--note" | "-n" => {
                // 备注吃掉剩余全部 token（允许含空格），不再解析后续选项
                note_parts.extend(iter.by_ref());
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("未知选项 {other}"));
            }
            other => note_parts.push(other),
        }
    }
    let note = if note_parts.is_empty() {
        None
    } else {
        Some(note_parts.join(" "))
    };
    Ok((target.to_string(), rating.to_string(), category, note))
}

/// 把 `<message_id|last>` 解析成消息 id。
///
/// `last` 取最后一条 assistant（没有则取最后一条消息）；未知 id 返回 `None`
/// ——按 #11 约定必须明确失败，不能静默记到不存在的消息上。
pub(crate) fn resolve_feedback_message_id(
    messages: &mut [ChatMessage],
    session_id: &str,
    target: &str,
) -> Option<String> {
    // 内存消息的 id 可能为空（稳定 id 只在持久化路径回填）；用持久化同一算法
    // 确定性补齐，保证 CLI `/feedback` 拿到的 id 与落盘/会话恢复后一致。
    sinocode_core::session_store::ensure_message_ids(session_id, messages);
    if target == "last" {
        return messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .or_else(|| messages.last())
            .and_then(|m| m.id.clone());
    }
    messages
        .iter()
        .find(|m| m.id.as_deref() == Some(target))
        .and_then(|m| m.id.clone())
}

/// `/feedback`：消息级反馈（#11），只写轨迹审计流，**绝不进入模型历史**。
pub(crate) fn handle_feedback(session: &mut ReplSession, args: &str) {
    let (target, rating, category, note) = match parse_feedback_args(args) {
        Ok(v) => v,
        Err(e) => {
            println!("✗ {}", e);
            return;
        }
    };
    // 未保存过的会话也要有稳定 session_id（与 /runbook 同口径），反馈才能
    // 挂到之后 /save 生成的同一份轨迹上。
    let session_id = session.session_id.clone().unwrap_or_else(|| {
        let id = sinocode_core::generate_session_id(None);
        session.session_id = Some(id.clone());
        id
    });
    let message_id = match resolve_feedback_message_id(&mut session.messages, &session_id, &target)
    {
        Some(id) => id,
        None => {
            println!(
                    "✗ 未找到消息 `{}`（用 `/feedback last ...` 标注最后一条助手回复，或传入会话里实际存在的 message_id）",
                    target
                );
            return;
        }
    };
    match sinocode_core::message_feedback::submit(
        &session_id,
        &message_id,
        &rating,
        category.as_deref(),
        note.as_deref(),
    ) {
        Ok(fb) => println!(
            "✓ 已记录消息级反馈：{} {} {}{}",
            fb.message_id,
            fb.rating.as_str(),
            fb.category.as_deref().unwrap_or("-"),
            fb.note
                .as_deref()
                .map(|n| format!(" note={n}"))
                .unwrap_or_default()
        ),
        Err(e) => println!("✗ 反馈未记录: {}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_core::session_tree::{OffPathBranch, RuntimeEntryTree};
    use sinocode_models::types::ChatMessage;

    fn tree_with_branch(anchor: &str) -> RuntimeEntryTree {
        RuntimeEntryTree {
            branches: vec![OffPathBranch {
                id: "b1".into(),
                root_parent: anchor.into(),
                messages: vec![ChatMessage::user("分支消息")],
                summary: Some("摘要".into()),
                created_at_ms: 1,
            }],
            edits: Vec::new(),
        }
    }

    fn data_with(tree: Option<RuntimeEntryTree>) -> sinocode_core::session_store::SessionData {
        sinocode_core::session_store::SessionData {
            id: "s1".into(),
            title: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            status: sinocode_core::session::SessionStatus::Completed,
            config: sinocode_core::session::SessionConfig::default(),
            messages: vec![ChatMessage::user("q")],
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
            entry_tree: tree,
            project_root: None,
            message_feedback: Vec::new(),
        }
    }

    /// `/runbook` 落盘：文件名带会话 id，内容原样写入（不依赖 AgentLoop）。
    #[test]
    fn write_runbook_file_persists_markdown_next_to_session() {
        let dir = tempfile::tempdir().expect("临时目录");
        let markdown = "# SinoCode 系统变更 Runbook\n\n- 生成时间：2026-11-23\n";
        let path =
            write_runbook_file(dir.path(), "session_test_1", markdown).expect("写入 runbook");

        assert_eq!(path, dir.path().join("session_test_1.runbook.md"));
        assert!(path.is_absolute(), "落盘路径必须是绝对路径: {path:?}");
        let written = std::fs::read_to_string(&path).expect("读回 runbook");
        assert!(written.contains("# SinoCode 系统变更 Runbook"));
        assert!(written.contains("生成时间"));
    }

    /// 新建会话：运行时树必须写进 SessionData（否则 `/branch` 重启即丢）
    #[test]
    fn build_session_data_carries_runtime_tree_for_new_session() {
        let data = build_session_data(
            None,
            "s1".into(),
            Some("标题".into()),
            vec![ChatMessage::user("q")],
            None,
            Some(tree_with_branch("u1")),
            sinocode_core::session::SessionStatus::WaitingForUser,
            None,
        );
        let tree = data.entry_tree.expect("新建会话也必须携带条目树");
        assert_eq!(tree.branches.len(), 1);
        assert_eq!(tree.branches[0].root_parent, "u1");
    }

    /// 已有会话：运行时树必须**覆盖**旧值，不能沿用 existing 里的树
    #[test]
    fn build_session_data_overwrites_existing_tree() {
        let existing = data_with(Some(tree_with_branch("old-anchor")));
        let data = build_session_data(
            Some(existing),
            "s1".into(),
            None,
            vec![ChatMessage::user("q")],
            None,
            Some(tree_with_branch("new-anchor")),
            sinocode_core::session::SessionStatus::WaitingForUser,
            None,
        );
        assert_eq!(
            data.entry_tree.unwrap().branches[0].root_parent,
            "new-anchor",
            "新树必须覆盖 existing 的旧树"
        );
    }

    /// `/clear` 后运行时树为空：传 None 必须清掉落盘的旧树（不能“复活”）
    #[test]
    fn build_session_data_none_clears_existing_tree() {
        let existing = data_with(Some(tree_with_branch("u1")));
        let data = build_session_data(
            Some(existing),
            "s1".into(),
            None,
            vec![ChatMessage::user("q")],
            None,
            None,
            sinocode_core::session::SessionStatus::WaitingForUser,
            None,
        );
        assert!(
            data.entry_tree.is_none(),
            "运行时树为空时必须清空落盘旧树（/clear 语义）"
        );
    }

    #[test]
    fn build_session_data_preserves_goal_state_when_runtime_is_unknown() {
        let goal = sinocode_core::goal_evaluator::GoalCondition::custom("旧目标", vec![]);
        let active = sinocode_core::session_store::SessionGoalState::Active {
            condition: goal.clone(),
        };
        let mut existing = data_with(None);
        existing.goal_state = Some(active.clone());

        let preserved = build_session_data(
            Some(existing.clone()),
            "s1".into(),
            None,
            vec![ChatMessage::user("q")],
            None,
            None,
            sinocode_core::session::SessionStatus::WaitingForUser,
            None,
        );
        assert_eq!(
            preserved.goal_state,
            Some(active),
            "引擎不可用时的 None 是未知状态，不得擦除已落盘目标"
        );

        let cleared = build_session_data(
            Some(existing),
            "s1".into(),
            None,
            vec![ChatMessage::user("q")],
            None,
            None,
            sinocode_core::session::SessionStatus::WaitingForUser,
            Some(sinocode_core::session_store::SessionGoalState::Cleared),
        );
        assert_eq!(
            cleared.goal_state,
            Some(sinocode_core::session_store::SessionGoalState::Cleared),
            "显式清除必须覆盖旧 Active"
        );
    }

    /// `/feedback` 参数：message_id + 评分 + `--note` 之后全部按备注拼接
    #[test]
    fn parse_feedback_args_handles_note_with_spaces() {
        let (target, rating, category, note) =
            parse_feedback_args("last down --category accuracy --note 数字 不对 且过时")
                .expect("参数应解析成功");
        assert_eq!(target, "last");
        assert_eq!(rating, "down");
        assert_eq!(category.as_deref(), Some("accuracy"));
        assert_eq!(note.as_deref(), Some("数字 不对 且过时"));
    }

    /// 评分之后的裸文本按备注处理；未知选项明确失败
    #[test]
    fn parse_feedback_args_rejects_unknown_option() {
        let (_, _, _, note) = parse_feedback_args("msg-1 up 回答很清楚").expect("裸文本按备注");
        assert_eq!(note.as_deref(), Some("回答很清楚"));
        assert!(parse_feedback_args("msg-1 up --bogus x").is_err());
        assert!(parse_feedback_args("msg-1").is_err(), "缺少评分必须失败");
    }

    /// `last` 取最后一条 assistant；未知 id 必须明确失败（None）
    #[test]
    fn resolve_feedback_message_id_last_and_unknown() {
        let mut messages = vec![
            ChatMessage::user("q"),
            ChatMessage::assistant("a1"),
            ChatMessage::user("q2"),
            ChatMessage::assistant("a2"),
        ];
        let last = resolve_feedback_message_id(&mut messages, "s_feedback", "last")
            .expect("last 必须解析出 id");
        assert_eq!(
            messages
                .iter()
                .find(|m| m.id.as_deref() == Some(last.as_str()))
                .map(|m| m.content.as_text()),
            Some("a2".to_string())
        );
        assert!(
            resolve_feedback_message_id(&mut messages, "s_feedback", "no-such-id").is_none(),
            "未知 id 不能静默落到别的消息"
        );
    }

    /// 旗标优先：`--jsonl` 不能被切成 `--json` + 文档名 `l`
    #[test]
    fn parse_export_args_flag_wins_and_jsonl_is_distinct() {
        let (format, target) = parse_export_args("--jsonl backup.jsonl");
        assert_eq!(format, Some("jsonl"));
        assert_eq!(target, "backup.jsonl");

        assert_eq!(
            parse_export_args("--json session.json"),
            (Some("json"), "session.json".to_string())
        );
        assert_eq!(
            parse_export_args("--html page.html"),
            (Some("html"), "page.html".to_string())
        );
        assert_eq!(parse_export_args("--HTML"), (Some("html"), String::new()));
    }

    /// 无旗标时按扩展名推断：裸写 `.json` / `.jsonl` / `.html` 必须按格式导出，
    /// 不能当文档名写出 Markdown
    #[test]
    fn parse_export_args_infers_format_from_extension() {
        assert_eq!(
            parse_export_args("report.json"),
            (Some("json"), "report.json".to_string())
        );
        assert_eq!(
            parse_export_args("backup.JSONL"),
            (Some("jsonl"), "backup.JSONL".to_string())
        );
        assert_eq!(
            parse_export_args("page.HTML"),
            (Some("html"), "page.HTML".to_string())
        );
        assert_eq!(
            parse_export_args("notes.md"),
            (None, "notes.md".to_string())
        );
        assert_eq!(parse_export_args(""), (None, String::new()));
        // 未知旗标被忽略，文档名仍按扩展名推断
        assert_eq!(
            parse_export_args("--bogus report.json"),
            (Some("json"), "report.json".to_string())
        );
    }
}
