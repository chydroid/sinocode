// =============================================================================
// SinoCode Core - Agent：Git 快照（提示词上下文注入）
// =============================================================================

use std::path::Path;
use tokio::process::Command;

/// 采集仓库快照，供系统提示词动态后缀注入。
///
/// 对齐 ZCode 的 `gitStatus` 段：直接告诉模型当前分支、未提交改动规模、最近
/// 若干次提交（含提交信息风格），避免模型每轮自行 `git status` 或凭训练记忆
/// 臆造仓库状态。非 git 仓库 / git 不可用时返回 None（静默降级，不报错）。
///
/// 采集成本约几十毫秒，由调用方按用户轮次缓存，一轮内复用同一份文本。
pub(super) async fn collect_git_snapshot(root: &Path) -> Option<String> {
    #[cfg(target_os = "windows")]
    fn setup_no_window(cmd: &mut Command) {
        cmd.creation_flags(0x08000000);
    }
    #[cfg(not(target_os = "windows"))]
    fn setup_no_window(_cmd: &mut Command) {}

    async fn run_git(root: &Path, args: &[&str]) -> Option<String> {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .current_dir(root)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        setup_no_window(&mut cmd);
        let out = tokio::time::timeout(std::time::Duration::from_secs(5), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    }

    // 非 git 仓库直接跳过（worktree 内部也可能失败，统一视为无快照）
    let inside = run_git(root, &["rev-parse", "--is-inside-work-tree"]).await?;
    if inside.trim() != "true" {
        return None;
    }

    let branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(unknown)".to_string());

    let status_line = match run_git(root, &["status", "--porcelain=v1"]).await {
        Some(text) => {
            let mut tracked = 0usize;
            let mut untracked = 0usize;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                if line.starts_with("??") {
                    untracked += 1;
                } else {
                    tracked += 1;
                }
            }
            match (tracked, untracked) {
                (0, 0) => "工作区干净".to_string(),
                (t, 0) => format!("{t} 个文件已改动未提交"),
                (0, u) => format!("{u} 个未跟踪文件，无已跟踪改动"),
                (t, u) => format!("{t} 个文件已改动，另有 {u} 个未跟踪文件"),
            }
        }
        None => "工作区状态未知".to_string(),
    };

    let mut block = format!(
        "\n\n=== Git 快照（补充信息；有冲突时以工具实测为准）===\n\
         分支: {} | {}\n",
        branch, status_line
    );

    if let Some(log) = run_git(
        root,
        &["log", "-5", "--date=short", "--pretty=format:%h %s"],
    )
    .await
    {
        let commits: Vec<String> = log
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let mut s: String = l.chars().take(100).collect();
                if l.chars().count() > 100 {
                    s.push('…');
                }
                s
            })
            .collect();
        if !commits.is_empty() {
            block.push_str("最近提交:\n");
            for c in commits {
                block.push_str(&format!("- {c}\n"));
            }
        }
    }

    block.push_str(
        "本段只是省一次 git status 的补充信息。**与工具实测冲突时一律以工具输出为准**；\
         **不要为了核对本快照而重复执行 git status**（同一状态查第二次即为浪费）。\
         提交/推送前用 git status/diff 复核；提交信息风格参照最近提交。",
    );
    Some(block)
}
