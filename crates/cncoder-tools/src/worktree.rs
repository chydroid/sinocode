// =============================================================================
// Git Worktree 隔离
// =============================================================================
// 使用 git worktree 创建隔离的工作区，具有硬拒绝规则
// 对标 Claude Code 的 Dynamic Workflows 工作区隔离
// =============================================================================

use std::path::{Path, PathBuf};
use uuid::Uuid;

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
        let git_result = std::process::Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&worktree_path)
            .arg("HEAD")
            .current_dir(&self.project_root)
            .stdin(std::process::Stdio::null())
            .output();

        match git_result {
            Ok(output) if output.status.success() => {
                tracing::info!("Git worktree 创建成功: {}", worktree_path.display());
            }
            _ => {
                // 如果不是 git 仓库或 git worktree 失败，使用简单拷贝
                tracing::warn!("无法创建 git worktree，使用文件链接模式");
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
            let _ = git_cmd.output();

            // 删除目录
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