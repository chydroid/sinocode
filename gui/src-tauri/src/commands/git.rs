// =============================================================================
// Tauri Commands - Git
// =============================================================================

use std::sync::Arc;

use crate::commands::util::{get_project_root, validate_path_within_root};
use crate::{decode_terminal_output, AppState};

/// Git 操作结果
#[derive(Debug, serde::Serialize)]
pub(crate) struct GitStatusEntry {
    status: String,
    file: String,
}

/// Windows 创建进程标志：不创建控制台窗口。
/// 仅用 CREATE_NO_WINDOW，勿叠加 DETACHED_PROCESS（会与管道 stdio 组合令
/// cmd/git 等进程挂起，导致命令超时）。
#[cfg(windows)]
const NO_CONSOLE_FLAGS: u32 = 0x08000000;

/// 创建 Git 子进程，Windows 下附加 NO_CONSOLE_FLAGS 标志，避免弹窗
pub(crate) fn git_command() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    #[cfg(windows)]
    {
        cmd.creation_flags(NO_CONSOLE_FLAGS);
    }
    // P7.3d: 设置 kill_on_drop，避免前端取消/超时/窗口关闭时 git 子进程泄漏
    cmd.kill_on_drop(true);
    cmd
}

/// 校验 Git 用户参数不以 `-` 开头，防止选项注入（如 `--exec`、`-c`）
pub(crate) fn validate_git_arg(arg: &str, kind: &str) -> Result<(), String> {
    if arg.starts_with('-') {
        return Err(format!("{} 不能以 '-' 开头: {}", kind, arg));
    }
    if arg.is_empty() {
        return Err(format!("{} 不能为空", kind));
    }
    Ok(())
}

/// 获取 Git 状态（git status --porcelain=v1）
#[tauri::command]
pub(crate) async fn git_status(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<GitStatusEntry>, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["status", "--porcelain=v1"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git status 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git status 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let text = decode_terminal_output(&output.stdout);
    let entries = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let status = l.chars().take(2).collect::<String>();
            let file = l.get(3..).unwrap_or("").trim().to_string();
            GitStatusEntry { status, file }
        })
        .collect();
    Ok(entries)
}

/// 获取文件 diff（git diff --no-color <file>）
#[tauri::command]
pub(crate) async fn git_diff(
    state: tauri::State<'_, Arc<AppState>>,
    file: String,
) -> Result<String, String> {
    validate_git_arg(&file, "diff 文件路径")?;
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["diff", "--no-color", "--", &file])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff 失败: {}", e))?;
    Ok(decode_terminal_output(&output.stdout).to_string())
}

/// 获取工作区所有变更的 diff（git diff --no-color，不含参数）
#[tauri::command]
pub(crate) async fn git_diff_all(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["diff", "--no-color"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff 失败: {}", e))?;
    Ok(decode_terminal_output(&output.stdout).to_string())
}

/// 变更文件信息（用于 DiffViewer Git 模式文件列表）
#[derive(serde::Serialize)]
pub(crate) struct FileChangeInfo {
    path: String,
    status: String,
}

/// 获取工作区变更文件列表（git diff --name-status）
#[tauri::command]
pub(crate) async fn git_diff_files(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<FileChangeInfo>, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["diff", "--name-status"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff --name-status 失败: {}", e))?;

    let stdout = decode_terminal_output(&output.stdout);
    let files: Vec<FileChangeInfo> = stdout
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let parts: Vec<&str> = line.splitn(2, '\t').collect();
            if parts.len() == 2 {
                Some(FileChangeInfo {
                    status: parts[0].to_string(),
                    path: parts[1].to_string(),
                })
            } else {
                None
            }
        })
        .collect();
    Ok(files)
}

/// 对比两个文件（使用 git diff --no-index，无需文件在 git 仓库内）
#[tauri::command]
pub(crate) async fn compare_files(
    state: tauri::State<'_, Arc<AppState>>,
    file_a: String,
    file_b: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;

    // 拒绝绝对路径，强制基于项目根目录
    if std::path::Path::new(&file_a).is_absolute() {
        return Err("文件 A 不能使用绝对路径".to_string());
    }
    if std::path::Path::new(&file_b).is_absolute() {
        return Err("文件 B 不能使用绝对路径".to_string());
    }

    let abs_a = validate_path_within_root(&file_a, &project_root, true).await?;
    let abs_b = validate_path_within_root(&file_b, &project_root, true).await?;

    // 验证文件存在
    if !abs_a.exists() {
        return Err(format!("文件 A 不存在: {}", abs_a.display()));
    }
    if !abs_b.exists() {
        return Err(format!("文件 B 不存在: {}", abs_b.display()));
    }

    // git diff --no-index 返回码：0=相同，1=有差异，>1=错误
    let output = git_command()
        .args([
            "diff",
            "--no-index",
            "--no-color",
            &abs_a.to_string_lossy(),
            &abs_b.to_string_lossy(),
        ])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git diff --no-index 失败: {}", e))?;

    let stdout = decode_terminal_output(&output.stdout).to_string();
    if stdout.is_empty() {
        Ok("（两个文件内容相同）".to_string())
    } else {
        Ok(stdout)
    }
}

/// 提交文件（git add + git commit）
#[tauri::command]
pub(crate) async fn git_commit(
    state: tauri::State<'_, Arc<AppState>>,
    files: Vec<String>,
    message: String,
) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("提交信息不能为空".to_string());
    }
    for f in &files {
        validate_git_arg(f, "提交文件路径")?;
    }

    let project_root = get_project_root(&state).await;

    // git add
    let mut add_cmd = git_command();
    add_cmd
        .arg("add")
        .arg("--")
        .args(&files)
        .current_dir(&project_root);
    let add_output = add_cmd
        .output()
        .await
        .map_err(|e| format!("执行 git add 失败: {}", e))?;
    if !add_output.status.success() {
        return Err(format!(
            "git add 失败: {}",
            String::from_utf8_lossy(&add_output.stderr)
        ));
    }

    // git commit
    let commit_output = git_command()
        .args(["commit", "-m", &message])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git commit 失败: {}", e))?;
    if !commit_output.status.success() {
        return Err(format!(
            "git commit 失败: {}",
            String::from_utf8_lossy(&commit_output.stderr)
        ));
    }
    Ok(())
}

/// 获取当前分支名（git branch --show-current）
#[tauri::command]
pub(crate) async fn git_branch(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["branch", "--show-current"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git branch 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git branch 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    Ok(decode_terminal_output(&output.stdout).trim().to_string())
}

/// 列出所有本地分支
#[tauri::command]
pub(crate) async fn git_branch_list(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["branch", "--format=%(refname:short)"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git branch 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git branch 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let branches = decode_terminal_output(&output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.trim().to_string())
        .collect();
    Ok(branches)
}

/// Git push（推送到远程仓库）
#[tauri::command]
pub(crate) async fn git_push(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["push"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git push 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git push 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let stdout = decode_terminal_output(&output.stdout).to_string();
    let stderr = decode_terminal_output(&output.stderr).to_string();
    Ok(if stdout.is_empty() { stderr } else { stdout })
}

/// Git pull（从远程仓库拉取）
#[tauri::command]
pub(crate) async fn git_pull(state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["pull"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git pull 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git pull 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let stdout = decode_terminal_output(&output.stdout).to_string();
    let stderr = decode_terminal_output(&output.stderr).to_string();
    Ok(if stdout.is_empty() { stderr } else { stdout })
}

/// Git checkout（切换分支）
#[tauri::command]
pub(crate) async fn git_checkout(
    state: tauri::State<'_, Arc<AppState>>,
    branch: String,
) -> Result<(), String> {
    validate_git_arg(&branch, "分支名")?;
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["checkout", &branch])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git checkout 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git checkout 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    Ok(())
}

/// Git stash 操作
#[tauri::command]
pub(crate) async fn git_stash(
    state: tauri::State<'_, Arc<AppState>>,
    action: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let args: Vec<&str> = match action.as_str() {
        "list" => vec!["stash", "list"],
        "push" => vec!["stash", "push", "-m", "auto-stash"],
        "pop" => vec!["stash", "pop"],
        "drop" => vec!["stash", "drop"],
        other => {
            return Err(format!(
                "未知 stash 操作 '{}'，支持: list / push / pop / drop",
                other
            ))
        }
    };
    let output = git_command()
        .args(&args)
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git stash {} 失败: {}", action, e))?;
    if !output.status.success() {
        return Err(format!(
            "git stash {} 失败: {}",
            action,
            decode_terminal_output(&output.stderr)
        ));
    }
    let stdout = decode_terminal_output(&output.stdout).to_string();
    let stderr = decode_terminal_output(&output.stderr).to_string();
    Ok(if stdout.is_empty() {
        if stderr.is_empty() {
            "完成".to_string()
        } else {
            stderr
        }
    } else {
        stdout
    })
}

/// Git 提交历史条目
#[derive(Debug, serde::Serialize)]
pub(crate) struct GitLogEntry {
    hash: String,
    author: String,
    date: String,
    message: String,
}

/// Git log（提交历史）
#[tauri::command]
pub(crate) async fn git_log(
    state: tauri::State<'_, Arc<AppState>>,
    max_count: Option<usize>,
) -> Result<Vec<GitLogEntry>, String> {
    let project_root = get_project_root(&state).await;
    // R1.3j: max(1) 防止 max_count=0 生成 "git log -0" 导致 git 报错
    let count = max_count.unwrap_or(50).max(1).to_string();
    let output = git_command()
        .args([
            "log",
            &format!("-{}", count),
            "--pretty=format:%H|%an|%ad|%s",
            "--date=short",
        ])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git log 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git log 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    let text = decode_terminal_output(&output.stdout);
    let entries = text
        .lines()
        .filter(|l| !l.is_empty())
        .filter_map(|l| {
            let parts: Vec<&str> = l.splitn(4, '|').collect();
            if parts.len() == 4 {
                Some(GitLogEntry {
                    hash: parts[0].to_string(),
                    author: parts[1].to_string(),
                    date: parts[2].to_string(),
                    message: parts[3].to_string(),
                })
            } else {
                None
            }
        })
        .collect();
    Ok(entries)
}

/// 检查当前项目目录是否为 Git 仓库
#[tauri::command]
pub(crate) async fn git_is_repo(state: tauri::State<'_, Arc<AppState>>) -> Result<bool, String> {
    let project_root = get_project_root(&state).await;
    let dot_git = std::path::Path::new(&project_root).join(".git");
    Ok(dot_git.exists())
}

/// 在当前项目目录初始化 Git 仓库
#[tauri::command]
pub(crate) async fn git_init(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let output = git_command()
        .args(["init"])
        .current_dir(&project_root)
        .output()
        .await
        .map_err(|e| format!("执行 git init 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "git init 失败: {}",
            decode_terminal_output(&output.stderr)
        ));
    }
    Ok(())
}
