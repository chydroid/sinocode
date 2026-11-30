use super::*;
use chrono::Utc;

/// 写一个「v1.0.438 之前」的老会话 JSON：有 config.root_path、无顶层 project_root。
fn write_legacy_session(dir: &Path, id: &str, root_path: &str) {
    let json = serde_json::json!({
        "id": id,
        "title": "老会话",
        "created_at": Utc::now().to_rfc3339(),
        "updated_at": Utc::now().to_rfc3339(),
        "status": "Completed",
        "model": "test-model",
        "messages": [],
        "config": {
            "root_path": root_path,
            "agent_config": { "model": "test-model" }
        }
    });
    std::fs::write(
        dir.join(format!("session_{}.json", id)),
        serde_json::to_string(&json).unwrap(),
    )
    .unwrap();
}

/// 写一个 v1.0.438+ 的新会话 JSON：有权威顶层 project_root。
fn write_modern_session(dir: &Path, id: &str, project_root: &str) {
    let json = serde_json::json!({
        "id": id,
        "title": "新会话",
        "created_at": Utc::now().to_rfc3339(),
        "updated_at": Utc::now().to_rfc3339(),
        "status": "Completed",
        "model": "test-model",
        "messages": [],
        "project_root": project_root,
        "config": { "root_path": "D:/some/other/place" }
    });
    std::fs::write(
        dir.join(format!("session_{}.json", id)),
        serde_json::to_string(&json).unwrap(),
    )
    .unwrap();
}

/// v1.0.442 核心回归：老会话（无 project_root 字段）应能按项目找回。
///
/// 这正是用户报的「本项目之前的对话历史看不到」：会话文件完好，
/// 只是没有顶层 project_root，v1.0.438 的隔离逻辑把它们全判为「不归属」。
#[test]
fn legacy_session_project_resolved_from_config_root_path() {
    let value = serde_json::json!({
        "config": { "root_path": "E:\\develop\\novel_reader" }
    });
    let got = resolve_project_root(&value);
    assert_eq!(
        got.as_deref(),
        Some("E:\\develop\\novel_reader"),
        "老会话应能从 config.root_path 推断项目归属"
    );
}

/// 权威字段优先于回填来源：顶层 project_root 不得被推导值覆盖。
#[test]
fn authoritative_project_root_wins_over_root_path() {
    let value = serde_json::json!({
        "project_root": "E:/authoritative",
        "config": { "root_path": "E:\\develop\\other" }
    });
    assert_eq!(
        resolve_project_root(&value).as_deref(),
        Some("E:/authoritative"),
        "顶层 project_root 是权威值，必须优先"
    );
}

/// 顶层字段存在但为空串时，应继续往下找回填来源（而不是当成"已归属空项目"）。
#[test]
fn empty_project_root_falls_back_to_root_path() {
    let value = serde_json::json!({
        "project_root": "   ",
        "config": { "root_path": "E:\\develop\\x" }
    });
    assert_eq!(
        resolve_project_root(&value).as_deref(),
        Some("E:\\develop\\x")
    );
}

/// 两条线索都没有时归为 None —— 保持 v1.0.438 语义：无法确认归属就不展示。
#[test]
fn no_project_clues_yields_none() {
    let value = serde_json::json!({ "config": {} });
    assert!(resolve_project_root(&value).is_none());
    let bare = serde_json::json!({});
    assert!(resolve_project_root(&bare).is_none());
}

/// working_dir 作为更老会话的兜底来源。
#[test]
fn working_dir_is_last_resort_clue() {
    let value = serde_json::json!({
        "config": { "working_dir": "E:\\develop\\legacy" }
    });
    assert_eq!(
        resolve_project_root(&value).as_deref(),
        Some("E:\\develop\\legacy")
    );
}

/// 端到端：混合库（新会话 + 老会话）里，两个项目各自都能查到自己的会话。
#[tokio::test]
async fn list_by_project_recovers_legacy_sessions_after_backfill() {
    let dir = tempfile::tempdir().unwrap();
    write_modern_session(dir.path(), "modern", "E:/develop/alpha");
    write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");

    let store = SessionStore::new(dir.path().to_path_buf());

    // 首次调用触发惰性回填，beta 项目应能查到那条老会话
    let beta = store.list_by_project("E:/develop/beta").await.unwrap();
    assert_eq!(
        beta.len(),
        1,
        "老会话应被回填后出现在项目历史中（用户投诉的核心场景）"
    );
    assert_eq!(beta[0].id, "legacy");

    // alpha 项目只应看到自己的新会话，不受回填影响
    let alpha = store.list_by_project("E:/develop/alpha").await.unwrap();
    assert_eq!(alpha.len(), 1);
    assert_eq!(alpha[0].id, "modern");
}

/// 回填不得改写用户的 JSON 文件 —— 它只是读取期的索引补偿。
#[tokio::test]
async fn backfill_does_not_mutate_user_json() {
    let dir = tempfile::tempdir().unwrap();
    write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");
    let path = dir.path().join("session_legacy.json");
    let before = std::fs::read_to_string(&path).unwrap();

    let store = SessionStore::new(dir.path().to_path_buf());
    let _ = store.list_by_project("E:/develop/beta").await.unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(before, after, "回填只补索引，不应污染用户的会话文件");
}

/// 回填不得覆盖已有归属：已归属会话的权威值不能被推导值顶掉。
#[tokio::test]
async fn backfill_never_overwrites_existing_assignment() {
    let dir = tempfile::tempdir().unwrap();
    // 该会话 config.root_path 指向 beta，但权威 project_root 是 alpha
    write_modern_session(dir.path(), "authoritative", "E:/develop/alpha");
    write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");

    let store = SessionStore::new(dir.path().to_path_buf());
    let _ = store.list_by_project("E:/develop/alpha").await.unwrap();

    // alpha 下只能有 authoritative 那条，不能混进 root_path 推导的 legacy
    let alpha = store.list_by_project("E:/develop/alpha").await.unwrap();
    assert_eq!(
        alpha.len(),
        1,
        "回填不得把 root_path 推导值写进已归属的会话"
    );
    assert_eq!(alpha[0].id, "authoritative");
}

/// 项目查询已有结果时不应触发全量 JSON 回填。
///
/// 启动期 `list_by_project` 是 TUI 首帧前的热路径；若因库里残留未归属记录
/// 每个新进程都全量解析会话 JSON，会直接拖慢启动。只有空查询仍需要回填。
#[tokio::test]
async fn list_by_project_skips_backfill_when_result_is_non_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().to_path_buf());
    let mut modern = SessionData::empty("modern");
    modern.project_root = Some(normalize_project_root("E:/develop/alpha"));
    modern.messages = vec![ChatMessage::user("新任务")];
    store.save_data(&modern).await.unwrap();
    let mut unassigned = SessionData::empty("unassigned");
    unassigned.messages = vec![ChatMessage::user("遗留索引记录")];
    store.save_data(&unassigned).await.unwrap();
    write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");

    let alpha = store.list_by_project("E:/develop/alpha").await.unwrap();
    assert_eq!(alpha.len(), 1);
    assert_eq!(alpha[0].id, "modern");

    assert!(
        !store.project_backfill_done.load(Ordering::Relaxed),
        "有结果的查询不应消耗进程级回填机会"
    );
    let stats = store
        .sqlite_index
        .as_ref()
        .unwrap()
        .assignment_stats()
        .unwrap();
    assert_eq!(
        stats,
        (2, 1),
        "非空查询应跳过 JSON 全扫，保留进程级回填机会"
    );

    let beta = store.list_by_project("E:/develop/beta").await.unwrap();
    assert_eq!(beta.len(), 1, "后续空项目查询仍应触发一次回填并救回老会话");
    assert_eq!(beta[0].id, "legacy");
    assert!(store.project_backfill_done.load(Ordering::Relaxed));
}
