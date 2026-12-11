//! 市场安装回归测试（R-FIX-2026-10-12）。
//!
//! 修复的两个实测 bug：
//! 1. `path="./"` 的集合类条目（anthropic-skills 全部条目、anthropic-official 部分条目）
//!    会把整仓复制进 `~/.sinocode/skills/<条目名>/`，根目录无 SKILL.md → 加载器不认 →
//!    「绿色安装成功提示 + 已安装列表永远看不到」的幽灵安装（用户 2026-10-12 19:4x 实测）。
//! 2. Claude Code 插件包格式的 `agents/*.md` 从不被加载（只扫 `subagents/*.json|yaml`）
//!    导致 agent 类插件包（如 code-simplifier）装了也看不见。
//!
//! 注意：测试写入真实用户目录（~/.sinocode/skills、~/.sinocode/plugins），
//! 每个用例用唯一名称并在结束时走 `MarketplaceClient::uninstall` 清理
//! （目录 + `plugins.lock.json` 记录一起删掉，不给真实锁文件留幽灵记录）。

use sinocode_plugins::compat::PluginCompatLayer;
use sinocode_plugins::marketplace::{
    InstalledEntry, MarketplaceClient, MarketplaceSkillEntry, MarketplaceSource,
};
use std::path::Path;
use std::process::Command;

fn make_source(name: &str, source_type: &str, source: &Path) -> MarketplaceSource {
    MarketplaceSource {
        name: name.to_string(),
        source_type: source_type.to_string(),
        source: source.to_string_lossy().to_string(),
        url: String::new(),
        branch: "main".to_string(),
        added_at: "2026-10-12T00:00:00Z".to_string(),
        last_updated: "2026-10-12T00:00:00Z".to_string(),
    }
}

fn make_entry(name: &str, path: &str) -> MarketplaceSkillEntry {
    MarketplaceSkillEntry {
        name: name.to_string(),
        description: "regression".to_string(),
        version: "1.0.0".to_string(),
        path: path.to_string(),
        author: None,
        tags: vec![],
        triggers: vec![],
        entry_type: "skill".to_string(),
        icon: None,
    }
}

fn write_skill(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: skill {name}\n---\n\n# {name}\n"),
    )
    .unwrap();
}

/// 卸载测试装出来的条目：删目录的同时清掉安装记录
async fn cleanup(client: &MarketplaceClient, entry: &InstalledEntry) {
    client
        .uninstall(&entry.name, "user", None)
        .await
        .expect("清理测试安装");
}

/// 用 compat 层加载（list_plugins 的数据源），返回已加载技能名集合
async fn loaded_skill_names() -> Vec<String> {
    let proj = tempfile::tempdir().unwrap();
    PluginCompatLayer::new(proj.path().to_path_buf())
        .load_all()
        .await
        .expect("load_all")
        .skills
        .iter()
        .map(|s| s.metadata.name.clone())
        .collect()
}

async fn loaded_subagent_names() -> Vec<String> {
    let proj = tempfile::tempdir().unwrap();
    PluginCompatLayer::new(proj.path().to_path_buf())
        .load_all()
        .await
        .expect("load_all")
        .subagents
        .iter()
        .map(|s| s.name.clone())
        .collect()
}

/// 路径 1（原有正常路径）：本地市场 + 合法技能 → 安装 → 列表可见
#[tokio::test]
async fn market_install_valid_skill_is_visible() {
    let tmp = tempfile::tempdir().unwrap();
    let market_dir = tmp.path().join("market");
    write_skill(&market_dir, "reg-valid-skill");

    let client = MarketplaceClient::new();
    let installed = client
        .install_skill(
            &make_source("reg-local-1", "local", &market_dir),
            &make_entry("reg-valid-skill", ""),
            "user",
            None,
        )
        .await
        .expect("安装应成功");
    assert!(installed.path.join("SKILL.md").exists());

    assert!(
        loaded_skill_names()
            .await
            .contains(&"reg-valid-skill".to_string()),
        "新装技能应出现在已安装列表数据源中"
    );
    cleanup(&client, &installed).await;
}

/// 路径 2（bug 现场）：集合仓库（多技能子目录）+ 条目名匹配 → 只安装对应子目录 → 可见
#[tokio::test]
async fn market_install_collection_entry_resolves_named_subdir() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write_skill(&repo.join("reg-alpha"), "reg-alpha");
    write_skill(&repo.join("reg-beta"), "reg-beta");
    std::fs::write(repo.join("README.md"), "# collection").unwrap();

    let client = MarketplaceClient::new();
    let installed = client
        .install_skill(
            &make_source("reg-collection", "local", &repo),
            &make_entry("reg-beta", "./"),
            "user",
            None,
        )
        .await
        .expect("集合仓库条目名匹配应成功");
    // 只装了 reg-beta 子目录，不是整仓
    assert!(installed.path.join("SKILL.md").exists());
    assert!(
        !installed.path.join("README.md").exists(),
        "不应把整仓复制进去: {:?}",
        installed.path
    );
    assert!(loaded_skill_names().await.contains(&"reg-beta".to_string()));
    cleanup(&client, &installed).await;
}

/// 路径 3：集合仓库 + 条目名不匹配 + 全仓唯一技能 → 自动安装该技能 → 可见
#[tokio::test]
async fn market_install_collection_single_skill_auto() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write_skill(&repo.join("skills").join("reg-only-one"), "reg-only-one");
    std::fs::write(repo.join("README.md"), "# collection").unwrap();

    let client = MarketplaceClient::new();
    let installed = client
        .install_skill(
            &make_source("reg-collection-2", "local", &repo),
            &make_entry("reg-entry-name", "./"),
            "user",
            None,
        )
        .await
        .expect("唯一技能的集合仓库应自动安装");
    assert!(installed.path.join("SKILL.md").exists());
    assert!(loaded_skill_names()
        .await
        .contains(&"reg-only-one".to_string()));
    cleanup(&client, &installed).await;
}

/// 路径 4（守卫）：多技能集合 + 条目名不匹配 → 明确报错，且不留下任何安装痕迹
#[tokio::test]
async fn market_install_multi_skill_mismatch_errors_without_phantom() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write_skill(&repo.join("reg-one"), "reg-one");
    write_skill(&repo.join("reg-two"), "reg-two");

    let client = MarketplaceClient::new();
    let err = client
        .install_skill(
            &make_source("reg-collection-3", "local", &repo),
            &make_entry("reg-nonexistent", "./"),
            "user",
            None,
        )
        .await
        .expect_err("多技能且条目名不匹配必须报错");
    let msg = err.to_string();
    assert!(
        msg.contains("reg-one") && msg.contains("reg-two"),
        "报错应列出候选: {msg}"
    );
    // 不留下幽灵安装目录
    let home = dirs::home_dir().unwrap();
    assert!(
        !home
            .join(".sinocode")
            .join("skills")
            .join("reg-nonexistent")
            .exists(),
        "不得制造幽灵安装目录"
    );
}

/// 路径 5（git 类型市场，覆盖 github/gitee/git 的同一分支）：本地 git 仓库当市场源
#[tokio::test]
async fn market_install_git_type_collection_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write_skill(&repo.join("reg-git-alpha"), "reg-git-alpha");
    write_skill(&repo.join("reg-git-beta"), "reg-git-beta");
    std::fs::write(repo.join("README.md"), "# git collection").unwrap();
    // 初始化为 git 仓库（两个 commit 确保 clone 有内容）
    for args in [
        vec!["init"],
        vec!["add", "-A"],
        vec![
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-m",
            "init",
        ],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(&repo)
            .output()
            .expect("git 应可用");
        assert!(out.status.success(), "git {:?} 失败", args);
    }
    let branch = String::from_utf8(
        Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    let mut source = make_source("reg-git", "git", &repo);
    source.url = repo.to_string_lossy().to_string();
    source.branch = branch;

    let client = MarketplaceClient::new();
    let installed = client
        .install_skill(&source, &make_entry("reg-git-beta", "./"), "user", None)
        .await
        .expect("git 市场集合条目应安装对应子目录");
    assert!(installed.path.join("SKILL.md").exists());
    assert!(!installed.path.join("README.md").exists());
    assert!(loaded_skill_names()
        .await
        .contains(&"reg-git-beta".to_string()));
    cleanup(&client, &installed).await;
}

/// bug 2：插件包内 agents/*.md 必须进入已安装列表（code-simplifier 实测复现）
#[tokio::test]
async fn plugin_package_markdown_agents_are_visible() {
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("pkg");
    std::fs::create_dir_all(pkg.join(".claude-plugin")).unwrap();
    std::fs::write(
        pkg.join(".claude-plugin").join("plugin.json"),
        r#"{"name": "reg-agent-pkg", "version": "1.0.0", "description": "test"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(pkg.join("agents")).unwrap();
    std::fs::write(
        pkg.join("agents").join("reg-agent.md"),
        "---\nname: reg-agent\ndescription: A regression test agent\nmodel: opus\n---\n\nYou are a test agent.\n",
    )
    .unwrap();

    let client = MarketplaceClient::new();
    let installed = client
        .install_skill(
            &make_source("reg-agent-market", "local", &pkg),
            &make_entry("reg-agent-pkg", ""),
            "user",
            None,
        )
        .await
        .expect("插件包安装应成功");
    assert_eq!(
        installed.kind,
        sinocode_plugins::marketplace::InstalledKind::Plugin
    );

    let names = loaded_subagent_names().await;
    assert!(
        names.contains(&"reg-agent".to_string()),
        "agents/*.md 应进入 subagent 列表，当前: {:?}",
        names
    );
    cleanup(&client, &installed).await;
}
