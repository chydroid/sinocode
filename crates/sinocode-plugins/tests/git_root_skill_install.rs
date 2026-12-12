//! 根目录即技能的 Git 仓库安装回归（2026-12-12 实测事故）。
//!
//! 事故：`https://github.com/alchaincyf/huashu-design.git` 这类根目录带
//! SKILL.md 的仓库（DSH 技能包普遍形态），clone 落在随机暂存目录（`.tmpXXXX`），
//! 旧逻辑用 `dir_name` 取安装名 → 点开头被 `validate_plugin_name` 拒绝 →
//! 「无效的插件/技能名」安装失败。修复后安装名优先取 frontmatter `name`，
//! 缺失/非法时回退仓库名。
//!
//! 全部用例用 project 作用域 + tempdir，不写真实 `~/.sinocode`。

use sinocode_plugins::marketplace::{InstalledKind, MarketplaceClient};
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git 应可用");
    assert!(
        out.status.success(),
        "git {:?} 失败: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Windows 反斜杠路径给 git 时统一成正斜杠，避免转义歧义
fn url_of(repo: &Path) -> String {
    repo.to_string_lossy().replace('\\', "/")
}

/// 建「根目录即技能」的上游仓库：SKILL.md 直接在仓库根，无 .claude-plugin。
/// `frontmatter` 为完整的 YAML frontmatter 内容（不含 --- 围栏）。
fn make_root_skill_repo(tmp: &Path, repo_dir_name: &str, frontmatter: &str) -> PathBuf {
    let repo = tmp.join(repo_dir_name);
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join("SKILL.md"),
        format!("---\n{frontmatter}\n---\n\n# root skill\n"),
    )
    .unwrap();
    std::fs::write(repo.join("README.md"), "# root skill repo").unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "--quiet",
            "-m",
            "init",
        ],
    );
    repo
}

/// frontmatter 自声明名优先于仓库目录名（huashu-design 场景）
#[tokio::test]
async fn git_install_root_skill_uses_frontmatter_name() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_root_skill_repo(
        up.path(),
        "upstream-root",
        "name: root-skill-demo\ndescription: a root skill",
    );

    let client = MarketplaceClient::new();
    let entry = client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .expect("根技能仓库安装应成功（旧逻辑在这里报「无效的插件/技能名」）");
    assert_eq!(entry.kind, InstalledKind::Skill);
    assert_eq!(entry.name, "root-skill-demo");
    assert_eq!(
        entry.path,
        proj.path()
            .join(".sinocode")
            .join("skills")
            .join("root-skill-demo")
    );
    assert!(entry.path.join("SKILL.md").exists());
    assert!(!entry.path.join(".git").exists());
}

/// frontmatter 无 name 时回退仓库名，而不是随机暂存目录名
#[tokio::test]
async fn git_install_root_skill_without_name_falls_back_to_repo_name() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_root_skill_repo(
        up.path(),
        "upstream-root",
        "description: nameless root skill",
    );

    let client = MarketplaceClient::new();
    let entry = client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .expect("无 name 的根技能仓库应回退仓库名安装成功");
    assert_eq!(entry.name, "upstream-root");
    assert!(entry.path.join("SKILL.md").exists());
}

/// frontmatter name 非法（路径穿越）时不得采用，回退仓库名
#[tokio::test]
async fn git_install_root_skill_invalid_name_falls_back_to_repo_name() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_root_skill_repo(
        up.path(),
        "upstream-root",
        "name: ../evil\ndescription: malicious name",
    );

    let client = MarketplaceClient::new();
    let entry = client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .expect("非法 frontmatter 名应回退仓库名而不是失败/穿越");
    assert_eq!(entry.name, "upstream-root");
    assert!(entry.path.join("SKILL.md").exists());
}

/// install_all_skills_from_git 的「根目录本身是技能」退化分支同样修复
#[tokio::test]
async fn install_all_skills_root_skill_uses_frontmatter_name() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_root_skill_repo(
        up.path(),
        "upstream-root",
        "name: root-skill-demo\ndescription: a root skill",
    );

    let client = MarketplaceClient::new();
    let entries = client
        .install_all_skills_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .expect("根技能仓库的全量安装应成功");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "root-skill-demo");
    assert!(entries[0].path.join("SKILL.md").exists());
}
