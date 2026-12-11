//! 多生态技能在线安装回归（Phase 2）。
//!
//! 覆盖：集合仓库无 marketplace.json 时从技能目录合成清单；扁平 .md 技能
//! （Pi/DSH 生态）安装时归一化为 `<name>/SKILL.md`；目录式技能（.agents/skills）
//! 同样可合成并安装。全部用 local 市场 + project 作用域 + tempdir，
//! 不需要 git、不写真实 `~/.sinocode`。

use sinocode_plugins::marketplace::{InstalledKind, MarketplaceClient, MarketplaceSource};
use std::path::Path;

fn local_source(base: &Path, name: &str) -> MarketplaceSource {
    MarketplaceSource {
        name: name.to_string(),
        source_type: "local".to_string(),
        source: base.to_string_lossy().to_string(),
        url: base.to_string_lossy().to_string(),
        branch: "main".to_string(),
        added_at: String::new(),
        last_updated: String::new(),
    }
}

/// Pi 风格扁平 .md（无 marketplace.json）→ 合成清单 → 安装归一化为 SKILL.md
#[tokio::test]
async fn flat_md_skill_synthesized_and_installed() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let pi = market.path().join(".pi").join("skills");
    std::fs::create_dir_all(&pi).unwrap();
    std::fs::write(
        pi.join("flat-skill.md"),
        "---\nname: flat-skill\ndescription: A flat Pi skill.\n---\n\n# Flat\nBody.\n",
    )
    .unwrap();

    let source = local_source(market.path(), "pi-local");
    let client = MarketplaceClient::new();
    let manifest = client
        .fetch_manifest(&source)
        .await
        .expect("无 marketplace.json 时应合成清单");
    let entry = manifest
        .skills
        .iter()
        .find(|s| s.name == "flat-skill")
        .expect("清单应含 flat-skill");
    assert_eq!(entry.description, "A flat Pi skill.");

    let installed = client
        .install_skill(&source, entry, "project", Some(proj.path()))
        .await
        .expect("扁平技能安装应成功");
    assert_eq!(installed.kind, InstalledKind::Skill);
    assert_eq!(installed.name, "flat-skill");
    let skill_md = proj
        .path()
        .join(".sinocode")
        .join("skills")
        .join("flat-skill")
        .join("SKILL.md");
    assert!(skill_md.exists(), "扁平 .md 应归一化为 <name>/SKILL.md");
}

/// .agents/skills 目录式技能（DSH 风格）→ 合成清单 → 安装
#[tokio::test]
async fn dir_skill_in_agents_dir_synthesized_and_installed() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let skill = market
        .path()
        .join(".agents")
        .join("skills")
        .join("dir-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: dir-skill\ndescription: A dir skill.\n---\nBody\n",
    )
    .unwrap();

    let source = local_source(market.path(), "agents-local");
    let client = MarketplaceClient::new();
    let manifest = client.fetch_manifest(&source).await.expect("合成清单");
    let entry = manifest
        .skills
        .iter()
        .find(|s| s.name == "dir-skill")
        .expect("清单应含 dir-skill");
    let installed = client
        .install_skill(&source, entry, "project", Some(proj.path()))
        .await
        .expect("目录式技能安装应成功");
    assert_eq!(installed.kind, InstalledKind::Skill);
    assert!(proj
        .path()
        .join(".sinocode")
        .join("skills")
        .join("dir-skill")
        .join("SKILL.md")
        .exists());
}
