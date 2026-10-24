//! 可复现安装回归测试（报告 §7.4，任务 #28）。
//!
//! 覆盖 `place()` 与安装记录的取数链路：安装记下「哪个来源的哪个提交」，
//! `update` 用提交号判空转并在换版时结转上一版，`rollback` 按提交号复现旧内容，
//! 卸载把目录与记录一起清掉。
//!
//! 全部用例用 project 作用域 + tempdir，不写真实 `~/.sinocode`。

use sinocode_plugins::marketplace::{InstalledKind, MarketplaceClient, UpdateOutcome};
use sinocode_plugins::{InstallLock, InstallOrigin, RecordKind};
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(cwd: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Windows 反斜杠路径给 git 时统一成正斜杠，避免转义歧义
fn url_of(repo: &Path) -> String {
    repo.to_string_lossy().replace('\\', "/")
}

fn write_skill(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: skill {name}\n---\n\n# {body}\n"),
    )
    .unwrap();
}

/// 建「上游」仓库：集合形态（README + 唯一技能 skills/ir-demo），返回仓库目录
fn make_upstream(tmp: &Path) -> PathBuf {
    let repo = tmp.join("upstream");
    write_skill(&repo.join("skills").join("ir-demo"), "ir-demo", "v1");
    std::fs::write(repo.join("README.md"), "# ir upstream").unwrap();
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

/// 上游新增一个提交（技能正文换成 body），返回新提交号
fn bump_upstream(repo: &Path, body: &str) -> String {
    write_skill(&repo.join("skills").join("ir-demo"), "ir-demo", body);
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "--quiet",
            "-m",
            body,
        ],
    );
    git(repo, &["rev-parse", "HEAD"])
}

fn installed_skill(project: &Path) -> PathBuf {
    project.join(".sinocode").join("skills").join("ir-demo")
}

fn skill_body(project: &Path) -> String {
    std::fs::read_to_string(installed_skill(project).join("SKILL.md")).unwrap()
}

/// 安装 → 记录来源与提交 → 卸载 → 目录与记录同时消失
#[tokio::test]
async fn git_install_records_origin_and_commit() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_upstream(up.path());
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let client = MarketplaceClient::new();
    let entry = client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .expect("git 安装应成功");
    assert_eq!(entry.kind, InstalledKind::Skill);
    assert_eq!(entry.name, "ir-demo");
    assert_eq!(entry.commit.as_deref(), Some(head.as_str()));
    assert!(skill_body(proj.path()).contains("v1"));
    // 克隆下来的 .git 不该跟进安装目录
    assert!(!entry.path.join(".git").exists());

    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let record = lock.find_by_name("ir-demo").expect("安装应写入记录");
    assert_eq!(record.kind, RecordKind::Skill);
    assert_eq!(record.path, entry.path);
    assert_eq!(record.commit.as_deref(), Some(head.as_str()));
    assert!(record.previous_commit.is_none());
    match &record.origin {
        InstallOrigin::Git {
            url,
            branch,
            entry_path,
        } => {
            assert_eq!(url, &url_of(&repo));
            assert!(branch.is_none());
            assert!(entry_path.is_empty());
        }
        other => panic!("应记录 git 来源，实得 {:?}", other),
    }
    // 暂存目录用完即清，不留崩溃残留之外的垃圾
    let staging = proj.path().join(".sinocode").join(".install-tmp");
    assert!(
        staging
            .read_dir()
            .map(|mut d| d.next().is_none())
            .unwrap_or(true),
        "安装后暂存目录应为空"
    );

    let (removed, kind) = client
        .uninstall("ir-demo", "project", Some(proj.path()))
        .await
        .expect("卸载应成功");
    assert_eq!(kind, InstalledKind::Skill);
    assert!(!removed.exists());
    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    assert!(
        lock.find_by_name("ir-demo").is_none(),
        "卸载后不应留幽灵记录"
    );
}

/// 上游没动 → update 是空转，不重新抓取也不改记录
#[tokio::test]
async fn update_is_noop_when_upstream_unchanged() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_upstream(up.path());
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let client = MarketplaceClient::new();
    client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .unwrap();

    match client
        .update_install("ir-demo", "project", Some(proj.path()))
        .await
        .expect("更新应成功")
    {
        UpdateOutcome::UpToDate { commit } => assert_eq!(commit, head),
        other => panic!("上游未变应判为已最新，实得 {:?}", other),
    }
    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let record = lock.find_by_name("ir-demo").unwrap();
    assert_eq!(record.commit.as_deref(), Some(head.as_str()));
    assert!(record.previous_commit.is_none());
}

/// 上游有新提交 → 更新换版并结转上一版；回滚复现旧内容并可再次回滚
#[tokio::test]
async fn update_advances_commit_and_rollback_restores_previous() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_upstream(up.path());
    let first = git(&repo, &["rev-parse", "HEAD"]);

    let client = MarketplaceClient::new();
    client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .unwrap();
    assert!(skill_body(proj.path()).contains("v1"));

    // 装完之后上游才前进
    let second = bump_upstream(&repo, "v2");
    assert_ne!(first, second, "夹具必须真的产生两个提交");

    match client
        .update_install("ir-demo", "project", Some(proj.path()))
        .await
        .expect("有新提交时更新应成功")
    {
        UpdateOutcome::Updated {
            entry,
            previous_commit,
            warnings,
        } => {
            assert_eq!(entry.commit.as_deref(), Some(second.as_str()));
            assert_eq!(previous_commit.as_deref(), Some(first.as_str()));
            assert!(warnings.is_empty(), "不应有告警: {:?}", warnings);
        }
        other => panic!("上游有新提交应更新，实得 {:?}", other),
    }
    assert!(skill_body(proj.path()).contains("v2"));

    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let record = lock.find_by_name("ir-demo").unwrap();
    assert_eq!(record.commit.as_deref(), Some(second.as_str()));
    assert_eq!(record.previous_commit.as_deref(), Some(first.as_str()));

    // 回滚 = 按上一版提交重新抓取
    let rolled = client
        .rollback_install("ir-demo", "project", Some(proj.path()))
        .await
        .expect("回滚应成功");
    assert_eq!(rolled.commit.as_deref(), Some(first.as_str()));
    assert!(skill_body(proj.path()).contains("v1"));

    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let record = lock.find_by_name("ir-demo").unwrap();
    assert_eq!(record.commit.as_deref(), Some(first.as_str()));
    assert_eq!(record.previous_commit.as_deref(), Some(second.as_str()));
}

/// 按提交号安装可复现历史内容，且覆盖已安装目录无需先卸载
#[tokio::test]
async fn install_at_commit_reproduces_older_content() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_upstream(up.path());
    let first = git(&repo, &["rev-parse", "HEAD"]);
    bump_upstream(&repo, "v2");

    let client = MarketplaceClient::new();
    client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .unwrap();
    assert!(skill_body(proj.path()).contains("v2"));

    let entry = client
        .install_git_at_commit(&url_of(&repo), &first, "project", Some(proj.path()))
        .await
        .expect("按提交安装应成功");
    assert_eq!(entry.commit.as_deref(), Some(first.as_str()));
    assert!(skill_body(proj.path()).contains("v1"));
}

/// 非法提交号与重名安装都必须报错，且不动已有内容与记录
#[tokio::test]
async fn failed_install_leaves_existing_content_and_record_untouched() {
    let up = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let repo = make_upstream(up.path());
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let client = MarketplaceClient::new();
    client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .unwrap();

    // 不带 --commit 的重复安装：目标是已存在目录 → 拒绝，不静默覆盖
    let err = client
        .install_from_git(&url_of(&repo), "project", Some(proj.path()))
        .await
        .expect_err("重复安装必须报错");
    assert!(
        err.to_string().contains("已存在"),
        "报错应说明目标已存在: {err}"
    );

    // 提交号会被拼进 git 参数，非十六进制必须先挡下
    assert!(client
        .install_git_at_commit(
            &url_of(&repo),
            "--upload-pack=evil",
            "project",
            Some(proj.path())
        )
        .await
        .is_err());

    assert!(skill_body(proj.path()).contains("v1"));
    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let record = lock.find_by_name("ir-demo").expect("记录应仍在");
    assert_eq!(record.commit.as_deref(), Some(head.as_str()));
    assert!(record.previous_commit.is_none());
}
