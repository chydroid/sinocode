// =============================================================================
// 工作区信任继承 —— 公开 API 集成测试
// =============================================================================
// 覆盖 CLI/TUI 启动确认所依赖的语义：在项目根确认过一次信任后，
// 同一目录树下的子目录启动时直接沿用，不再重复询问。
//
// 每个用例的临时目录都带 `.git`，使 `resolve_workspace_root` 停在各自的
// 项目根上，不受运行环境（如 %TEMP% 位于家目录之下）影响。

use std::path::PathBuf;

fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    sinocode_core::init_workspace_trust_manager(dir.path());

    let parent = dir.path().join("proj");
    std::fs::create_dir_all(parent.join(".git")).unwrap();
    let child = parent.join("crates").join("demo");
    std::fs::create_dir_all(&child).unwrap();
    (dir, parent, child)
}

#[test]
fn child_of_trusted_workspace_needs_no_confirm() {
    let (_dir, parent, child) = setup();

    assert_eq!(
        sinocode_core::workspace_trust_status(&child),
        sinocode_core::TrustStatus::Unconfirmed,
        "首次打开的目录应为未确认（需要启动确认）"
    );

    assert!(
        sinocode_core::trust_workspace(&parent, Some("集成测试：项目根确认")),
        "信任记录应写入成功"
    );

    assert_eq!(
        sinocode_core::workspace_trust_status(&parent),
        sinocode_core::TrustStatus::Trusted
    );
    assert_eq!(
        sinocode_core::workspace_trust_status(&child),
        sinocode_core::TrustStatus::Trusted,
        "项目根确认过后，子目录启动不应再询问"
    );
    assert!(
        sinocode_core::is_workspace_trusted(&child),
        "子目录应继承项目根信任，加载项目资源"
    );
}

#[test]
fn untrusted_workspace_stays_untrusted_for_children() {
    let (_dir, parent, child) = setup();

    assert!(sinocode_core::trust_workspace(&parent, None));
    assert!(sinocode_core::untrust_workspace(&parent));

    assert_eq!(
        sinocode_core::workspace_trust_status(&child),
        sinocode_core::TrustStatus::Untrusted,
        "显式撤销信任的项目，其子目录也应为不受信任"
    );
}

#[test]
fn separate_workspace_stays_unconfirmed() {
    let (dir, parent, _child) = setup();

    let other = dir.path().join("other");
    std::fs::create_dir_all(other.join(".git")).unwrap();

    assert!(sinocode_core::trust_workspace(&parent, None));

    assert_eq!(
        sinocode_core::workspace_trust_status(&other),
        sinocode_core::TrustStatus::Unconfirmed,
        "信任不跨项目根，独立工作区仍需首次确认"
    );
}
