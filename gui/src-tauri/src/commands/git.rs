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
        .map(parse_porcelain_line)
        .collect();
    Ok(entries)
}

/// 解析 git status --porcelain=v1 的单行。
///
/// - 重命名/拷贝行形如 `R  old -> new`（`C` 同形态），file 取**新路径**；
/// - 路径含空格/特殊字符时 git 用双引号包裹并做 C 风格转义
///   （`\t` `\n` `\"` `\\` 与八进制 `\3xx` 等），需还原为真实路径。
fn parse_porcelain_line(line: &str) -> GitStatusEntry {
    let status = line.chars().take(2).collect::<String>();
    let path = line.get(3..).unwrap_or("");
    let path = if status.contains('R') || status.contains('C') {
        rename_new_path(path)
    } else {
        path
    };
    GitStatusEntry {
        status,
        file: unquote_git_path(path),
    }
}

/// 从 `old -> new` 中取出新路径部分（仍可能是带引号的原始形态）。
/// 旧路径若是引号串，可能内含 `" -> "`，必须先按转义规则找到闭合引号再分割。
fn rename_new_path(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix('"') {
        let bytes = rest.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'"' => break,
                _ => i += 1,
            }
        }
        // i 指向闭合引号（ASCII，字符边界安全）；其后应为 " -> "
        let after = rest.get(i + 1..).unwrap_or("");
        after.strip_prefix(" -> ").unwrap_or(path)
    } else {
        path.split_once(" -> ").map(|(_, new)| new).unwrap_or(path)
    }
}

/// 还原 git C 风格引号路径：去掉包裹双引号并解码转义
/// （`\a \b \f \n \r \t \v \\ \"` 与八进制 `\nnn`，八进制是 UTF-8 字节）。
/// 非引号路径保持原有 trim 行为。
fn unquote_git_path(path: &str) -> String {
    let Some(inner) = path.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return path.trim().to_string();
    };
    let src = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'\\' && i + 1 < src.len() {
            i += 1;
            match src[i] {
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0C),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'v' => out.push(0x0B),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'0'..=b'7' => {
                    let mut val: u32 = 0;
                    let mut n = 0;
                    while n < 3 && i < src.len() && (b'0'..=b'7').contains(&src[i]) {
                        val = val * 8 + (src[i] - b'0') as u32;
                        i += 1;
                        n += 1;
                    }
                    out.push(val as u8);
                    continue;
                }
                other => {
                    // 未知转义：原样保留
                    out.push(b'\\');
                    out.push(other);
                }
            }
            i += 1;
        } else {
            out.push(src[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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

    // git diff --no-index 返回码：0=相同，1=有差异，>1=错误。
    // 不能只看 stdout 是否为空：git 出错（如参数/环境异常）时 stdout 也为空，
    // 会被误报成「内容相同」。这里显式检查退出码，非 0/1（含被信号终止）报错。
    match output.status.code() {
        Some(0) | Some(1) => {}
        _ => {
            return Err(format!(
                "git diff --no-index 失败: {}",
                decode_terminal_output(&output.stderr)
            ));
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_path() {
        let e = parse_porcelain_line(" M src/main.rs");
        assert_eq!(e.status, " M");
        assert_eq!(e.file, "src/main.rs");
    }

    #[test]
    fn parse_rename_takes_new_path() {
        let e = parse_porcelain_line("R  old.txt -> new.txt");
        assert_eq!(e.status, "R ");
        assert_eq!(e.file, "new.txt");
    }

    #[test]
    fn parse_rename_with_worktree_modification() {
        let e = parse_porcelain_line("RM old.txt -> new.txt");
        assert_eq!(e.status, "RM");
        assert_eq!(e.file, "new.txt");
    }

    #[test]
    fn parse_copy_takes_new_path() {
        let e = parse_porcelain_line("C  a.txt -> b.txt");
        assert_eq!(e.status, "C ");
        assert_eq!(e.file, "b.txt");
    }

    #[test]
    fn parse_quoted_rename_with_spaces() {
        let e = parse_porcelain_line(r#"R  "old name.txt" -> "new name.txt""#);
        assert_eq!(e.file, "new name.txt");
    }

    #[test]
    fn parse_rename_old_path_contains_arrow() {
        // 旧路径引号串内含 " -> "，不能按第一个箭头分割
        let e = parse_porcelain_line(r#"R  "a -> b.txt" -> c.txt"#);
        assert_eq!(e.file, "c.txt");
    }

    #[test]
    fn parse_quoted_rename_with_escapes() {
        let e = parse_porcelain_line(r#"R  "old\t.txt" -> "new\t.txt""#);
        assert_eq!(e.file, "new\t.txt");
    }

    #[test]
    fn parse_non_rename_path_with_arrow_kept() {
        // 非 R/C 状态不做箭头分割
        let e = parse_porcelain_line(" M a -> b.txt");
        assert_eq!(e.file, "a -> b.txt");
    }

    #[test]
    fn unquote_octal_utf8() {
        // "文件.txt" 的 UTF-8 字节八进制转义
        let e = parse_porcelain_line(r#"?? "\346\226\207\344\273\266.txt""#);
        assert_eq!(e.status, "??");
        assert_eq!(e.file, "文件.txt");
    }

    #[test]
    fn unquote_backslash_and_quote() {
        let e = parse_porcelain_line(r#" M "a\\b\"c.txt""#);
        assert_eq!(e.file, "a\\b\"c.txt");
    }

    #[test]
    fn unquote_control_escapes() {
        assert_eq!(unquote_git_path(r#""a\nb\rc\td""#), "a\nb\rc\td");
    }

    #[test]
    fn unquote_plain_path_trimmed() {
        assert_eq!(unquote_git_path("src/lib.rs "), "src/lib.rs");
    }
}
