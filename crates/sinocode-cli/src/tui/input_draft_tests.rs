// =============================================================================
// SinoCode TUI - 未发送输入草稿持久化测试
// =============================================================================

use super::*;

fn temp_path(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "sinocode-tui-draft-{tag}-{}-{}.json",
        std::process::id(),
        nanos
    ))
}

#[test]
fn draft_round_trips_with_multiline_text() {
    let path = temp_path("roundtrip");
    let draft = InputDraft::new("/proj/a", "第一行\n第二行\n/plan 第三行");
    assert!(save_draft_to(&path, &draft));

    let loaded = load_draft_from(&path).expect("草稿应能读回");
    assert_eq!(loaded.text, draft.text, "多行草稿必须原样保留");
    assert_eq!(loaded.project_root, "/proj/a");
    assert_eq!(loaded.version, DRAFT_VERSION);

    clear_draft_at(&path);
    assert!(!path.exists(), "清除后文件不应存在");
    assert!(load_draft_from(&path).is_none());
}

#[test]
fn blank_draft_is_treated_as_absent() {
    let path = temp_path("blank");
    // 只有空白的草稿不该在任何重启后"恢复"出一个空输入框
    save_draft_to(&path, &InputDraft::new("/proj/a", "   \n\t "));
    assert!(load_draft_from(&path).is_none());

    // 损坏的 JSON 同样退化为 None，不能 panic
    std::fs::write(&path, "{not json").unwrap();
    assert!(load_draft_from(&path).is_none());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn draft_is_scoped_to_project_root() {
    let draft = InputDraft::new("/proj/a", "只属于 A 项目");
    assert!(draft_belongs_to(&draft, "/proj/a"), "同项目应可恢复");
    assert!(!draft_belongs_to(&draft, "/proj/b"), "换项目不该串草稿");

    // 旧格式没有 project_root：不归属任何项目，任何项目都能恢复
    let legacy = InputDraft {
        version: 0,
        project_root: String::new(),
        text: "旧草稿".to_string(),
        updated_at: String::new(),
    };
    assert!(draft_belongs_to(&legacy, "/proj/b"));
}

#[test]
fn draft_path_honours_sinocode_home() {
    // 只验证路径拼装口径（不读写环境变量，避免与并行用例互相干扰）
    assert_eq!(
        input_draft_path()
            .as_deref()
            .map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned())),
        Some(Some("tui_input_draft.json".to_string())),
        "草稿文件必须叫 tui_input_draft.json"
    );
}
