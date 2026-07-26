// =============================================================================
// Git Worktree 隔离
// =============================================================================
// 使用 git worktree 创建隔离的工作区，具有硬拒绝规则
// 对标 Claude Code 的 Dynamic Workflows 工作区隔离
// =============================================================================

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// R11-DEEP-011: git 命令执行超时上限。R10-F13 已通过 stdin=null 阻止凭据提示阻塞，
/// 但 git 在大仓库、网络文件系统或锁竞争场景下仍可能长时间卡住。60 秒足够完成
/// worktree 创建/删除（基于本地 HEAD，不涉及网络 fetch），超时则视为环境异常。
const GIT_COMMAND_TIMEOUT_SECS: u64 = 60;

/// 执行命令并应用超时（同步实现）
///
/// 使用 spawn + try_wait 轮询模式，超时后 kill 子进程。
/// 返回 (exit_status, stdout, stderr)，与 Command::output 行为一致。
fn run_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动子进程失败: {}", e))?;

    let deadline = Instant::now() + timeout;
    loop {
        match child
            .try_wait()
            .map_err(|e| format!("等待子进程失败: {}", e))?
        {
            Some(_status) => {
                // 进程已退出，使用 wait_with_output 捕获 stdout/stderr
                // try_wait 已确认退出，wait_with_output 会立即返回
                return child
                    .wait_with_output()
                    .map_err(|e| format!("收集子进程输出失败: {}", e));
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "命令执行超时（{}秒），已终止子进程",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Worktree 管理器 - 在隔离的 git worktree 中执行任务
///
/// 对标 Claude Code 的 /batch 命令：
/// - 隔离的 git worktree，防止任务相互干扰
/// - 硬拒绝规则：阻止写入项目根目录
/// - 任务完成后自动清理
pub struct WorktreeManager {
    /// 项目根目录
    project_root: PathBuf,
    /// 当前活动的 worktree 列表
    active_worktrees: Vec<Worktree>,
}

/// 工作树实例
#[derive(Debug, Clone)]
pub struct Worktree {
    /// 唯一 ID
    pub id: String,
    /// worktree 路径
    pub path: PathBuf,
    /// 任务描述
    pub task_name: String,
}

impl WorktreeManager {
    /// 创建新的 WorktreeManager
    pub fn new(project_root: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            active_worktrees: Vec::new(),
        }
    }

    /// 创建隔离的工作树
    ///
    /// 对标 Claude Code 的"isolated git worktree"
    pub fn create(&mut self, task_name: &str) -> Result<Worktree, String> {
        let id = Uuid::new_v4().to_string()[..8].to_string();
        let worktree_path = self
            .project_root
            .join(".cncoder")
            .join("worktrees")
            .join(&id);

        // 创建目录
        std::fs::create_dir_all(&worktree_path)
            .map_err(|e| format!("创建 worktree 目录失败: {}", e))?;

        // 尝试 git worktree add
        // R10-F13: 设置 stdin 为 null，防止 git 在凭据提示时等待输入导致永久阻塞
        // R11-DEEP-011: 添加 60 秒超时，防止大仓库/网络文件系统/锁竞争导致永久阻塞
        let mut git_cmd = std::process::Command::new("git");
        git_cmd
            .args(["worktree", "add", "--detach"])
            .arg(&worktree_path)
            .arg("HEAD")
            .current_dir(&self.project_root)
            .stdin(std::process::Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            git_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let git_result = run_with_timeout(
            &mut git_cmd,
            Duration::from_secs(GIT_COMMAND_TIMEOUT_SECS),
        );

        match git_result {
            Ok(output) if output.status.success() => {
                tracing::info!("Git worktree 创建成功: {}", worktree_path.display());
            }
            Ok(output) => {
                // git 命令执行完成但返回非零状态码
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::warn!(
                    "无法创建 git worktree（status={}），使用文件链接模式。stderr: {}",
                    output.status,
                    stderr.trim()
                );
                copy_project_files(&self.project_root, &worktree_path)?;
            }
            Err(e) => {
                // 启动失败或超时
                tracing::warn!("无法创建 git worktree: {}，使用文件链接模式", e);
                copy_project_files(&self.project_root, &worktree_path)?;
            }
        }

        let worktree = Worktree {
            id: id.clone(),
            path: worktree_path,
            task_name: task_name.to_string(),
        };

        self.active_worktrees.push(worktree.clone());
        Ok(worktree)
    }

    /// 清理指定的 worktree
    pub fn cleanup(&mut self, worktree_id: &str) -> Result<(), String> {
        if let Some(pos) = self.active_worktrees.iter().position(|w| w.id == worktree_id) {
            let worktree = self.active_worktrees.remove(pos);

            // 尝试 git worktree remove
            let mut git_cmd = std::process::Command::new("git");
            git_cmd
                .args(["worktree", "remove", "--force"])
                .arg(&worktree.path)
                .current_dir(&self.project_root)
                // R10-F13: 设置 stdin 为 null，防止凭据提示阻塞
                .stdin(std::process::Stdio::null());
            // R8.3e: Windows 上隐藏控制台窗口
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                git_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            // R11-DEEP-011: 不再 `let _ =` 静默丢弃 git 输出，且添加 60 秒超时。
            // 超时或失败不影响后续的物理删除（兜底），仅记录日志便于排障。
            match run_with_timeout(
                &mut git_cmd,
                Duration::from_secs(GIT_COMMAND_TIMEOUT_SECS),
            ) {
                Ok(output) if output.status.success() => {
                    tracing::debug!("git worktree remove 成功: {}", worktree.path.display());
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    tracing::warn!(
                        "git worktree remove 返回非零状态: {}，stderr: {}（将继续物理删除）",
                        output.status,
                        stderr.trim()
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "git worktree remove 执行失败: {}（将继续物理删除）",
                        e
                    );
                }
            }

            // 删除目录（兜底，无论 git 命令是否成功）
            if worktree.path.exists() {
                std::fs::remove_dir_all(&worktree.path)
                    .map_err(|e| format!("清理 worktree 失败: {}", e))?;
            }
        }
        Ok(())
    }

    /// 清理所有 worktree
    pub fn cleanup_all(&mut self) -> Vec<Result<(), String>> {
        let ids: Vec<String> = self
            .active_worktrees
            .iter()
            .map(|w| w.id.clone())
            .collect();

        ids.iter()
            .map(|id| self.cleanup(id))
            .collect()
    }

    /// 获取 worktree 的硬拒绝规则
    /// 对标 Claude Code 的 permissions.deny 规则
    pub fn get_deny_rules(&self, _worktree_id: &str) -> Vec<String> {
        let root = self.project_root.display().to_string();
        let sep = std::path::MAIN_SEPARATOR;
        vec![
            // 不允许写入项目根目录
            format!("{}{}", root, sep),
            // 不允许删除 .git 目录
            format!("{}{}.git{}{}", root, sep, sep, sep),
        ]
    }
}

/// 拷贝项目文件到 worktree（非 git 仓库的降级方案）
fn copy_project_files(src: &Path, dst: &Path) -> Result<(), String> {
    // 跳过 .git 和 target 目录
    // 注意：file_name 是目录条目的即时文件名（如 ".cncoder"），不含路径前缀，
    // 因此 skip_dirs 中不能使用 ".cncoder/worktrees" 这种路径形式
    let skip_dirs = [".git", "target", "node_modules", ".cncoder"];

    for entry in
        std::fs::read_dir(src).map_err(|e| format!("读取源目录失败: {}", e))?
    {
        let entry = entry.map_err(|e| format!("读取目录条目失败: {}", e))?;
        let path = entry.path();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        if skip_dirs.contains(&file_name) {
            continue;
        }

        let dest = dst.join(file_name);

        if path.is_dir() {
            std::fs::create_dir_all(&dest)
                .map_err(|e| format!("创建目录失败 {}: {}", dest.display(), e))?;
            // 递归拷贝（限制深度 3）
            copy_dir_limited(&path, &dest, 3)?;
        } else {
            // 使用硬链接（Windows 上使用拷贝）
            if std::fs::hard_link(&path, &dest).is_err() {
                std::fs::copy(&path, &dest)
                    .map_err(|e| format!("拷贝文件失败 {}: {}", path.display(), e))?;
            }
        }
    }

    Ok(())
}

/// 限制深度的目录拷贝
fn copy_dir_limited(src: &Path, dst: &Path, max_depth: u32) -> Result<(), String> {
    if max_depth == 0 {
        return Ok(());
    }

    for entry in
        std::fs::read_dir(src).map_err(|e| format!("读取目录失败: {}", e))?
    {
        let entry = entry.map_err(|e| format!("读取条目失败: {}", e))?;
        let path = entry.path();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        // 跳过隐藏文件和大型目录
        if file_name.starts_with('.') {
            continue;
        }

        let dest = dst.join(file_name);

        if path.is_dir() {
            std::fs::create_dir_all(&dest)
                .map_err(|e| format!("创建子目录失败 {}: {}", dest.display(), e))?;
            copy_dir_limited(&path, &dest, max_depth - 1)?;
        } else {
            std::fs::copy(&path, &dest)
                .map_err(|e| format!("拷贝文件失败 {}: {}", path.display(), e))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_worktree_manager_new() {
        let dir = std::env::temp_dir().join("cncoder_test_worktree");
        let manager = WorktreeManager::new(&dir);
        assert!(manager.active_worktrees.is_empty());
    }

    #[test]
    fn test_worktree_create_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = WorktreeManager::new(dir.path());

        // 创建 worktree
        let wt = manager.create("test_task").unwrap();
        assert!(wt.path.exists());
        assert_eq!(wt.task_name, "test_task");

        // 清理
        manager.cleanup(&wt.id).unwrap();
        assert!(!wt.path.exists());
        assert!(manager.active_worktrees.is_empty());
    }
}