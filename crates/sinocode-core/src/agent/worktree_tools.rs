// =============================================================================
// SinoCode Core - 模型可见的 worktree 工具（DSH enter/exit_worktree 对标）
// =============================================================================
//
// 复用点：CLI `/batch` 早已用 `git worktree add --detach` 做隔离执行，本模块
// 复用同一目录约定（`<项目根>/.sinocode/worktrees/<name>`）与"结果保留"策略，
// 不另造工作树实现。差异是：这里把**当前会话**移入工作树，而不是派一个子任务。
//
// 换根需要同时改三处，缺一就会"看起来在 worktree 里、实际还在原目录"：
//   1. `AgentLoop.project_root`（提示词 / 项目指令 / 任务树作用域）
//   2. `ToolExecutor.context.working_dir`（所有文件/命令工具的解析基准）
//   3. 记录原根目录与工作目录，供 `exit_worktree` 精确还原
// 沙箱 `allowed_paths` 不动：工作树位于原项目根之内，仍受同一白名单约束。
//
// 边界：工作树状态随会话内存在内存，进程重启不自动恢复（与原 `/batch` 的
// "worktree 保留、由人检查后清理"语义一致）；退出时**不删除**工作树。
// =============================================================================

use super::*;
use sinocode_tools::error::ToolResult;
use sinocode_tools::types::ToolExecutionResult;
use std::path::{Path, PathBuf};

/// 把 worktree 路径归一到可比较形式：相对路径按进程 cwd 展开，canonicalize
/// 去掉 `.` / `..` 与 Windows `\\?\` 前缀；Windows 盘符大小写不敏感。
///
/// `git worktree list` 输出绝对路径且盘符大小写由 git 决定，而 `project_root`
/// 可能来自配置（小写盘符）或 GUI 默认值（相对路径 `"."`）。逐字比较会把已
/// 注册的工作树误判成「未注册残留目录」，这里统一口径。
fn normalized_worktree_path(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let canonical = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    let raw = canonical.to_string_lossy().replace('\\', "/");
    let trimmed = raw.strip_prefix("//?/").unwrap_or(&raw);
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// 当前会话的工作树驻留状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorktreeSession {
    name: String,
    path: PathBuf,
    original_root: PathBuf,
    original_working_dir: String,
}

/// 是否是 worktree 工具（AgentLoop 拦截分派用）。
pub(crate) fn is_worktree_tool(name: &str) -> bool {
    matches!(name, "enter_worktree" | "exit_worktree" | "worktree_list")
}

fn validate_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err("工作树名称需非空且不超过 64 字符".to_string());
    }
    if name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err("工作树名称不能包含路径分隔符或为 . / ..".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
    {
        return Err("工作树名称只允许字母数字与 - _ . +".to_string());
    }
    Ok(())
}

async fn git_output(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .await
        .map_err(|e| format!("无法执行 git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

impl AgentLoop {
    /// 执行 worktree 工具。
    pub(crate) async fn execute_worktree_tool(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        match tool_name {
            "enter_worktree" => self.enter_worktree(args).await,
            "exit_worktree" => self.exit_worktree().await,
            "worktree_list" => self.worktree_list().await,
            other => Ok(ToolExecutionResult::failure(
                other,
                format!("未知的 worktree 工具: {other}"),
            )),
        }
    }

    async fn enter_worktree(
        &mut self,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if let Err(e) = validate_name(name) {
            return Ok(ToolExecutionResult::failure("enter_worktree", e));
        }
        let name = name.trim().to_string();

        let (original_root, original_working_dir) = match &self.worktree {
            Some(state) => {
                if state.name == name && state.path.is_dir() {
                    return Ok(ToolExecutionResult::success(
                        "enter_worktree",
                        format!("会话已驻留在工作树 {}（{}）", name, state.path.display()),
                    )
                    .with_structured_content(serde_json::json!({
                        "name": name, "path": state.path.to_string_lossy()
                    })));
                }
                (
                    state.original_root.clone(),
                    state.original_working_dir.clone(),
                )
            }
            None => (
                self.project_root.clone(),
                self.executor.context().working_dir.clone(),
            ),
        };

        if git_output(&original_root, &["rev-parse", "--is-inside-work-tree"])
            .await
            .as_deref()
            != Ok("true")
        {
            return Ok(ToolExecutionResult::failure(
                "enter_worktree",
                "当前项目不是 git 仓库（或 git 不可用），无法创建工作树",
            ));
        }

        let path = original_root
            .join(".sinocode")
            .join("worktrees")
            .join(&name);
        if path.is_dir() {
            // 目录存在 ≠ 已注册 worktree：失败残留的普通目录也会命中 is_dir()。
            // 用 `git worktree list --porcelain` 校验注册状态，否则后续会把空目录
            // 当成完整项目切入（read_file 全报不存在）。路径统一成斜杠比较。
            let listed = git_output(&original_root, &["worktree", "list", "--porcelain"])
                .await
                .unwrap_or_default();
            let wanted = normalized_worktree_path(&path);
            let registered = listed.lines().any(|line| {
                line.strip_prefix("worktree ")
                    .is_some_and(|p| normalized_worktree_path(Path::new(p.trim())) == wanted)
            });
            if !registered {
                return Ok(ToolExecutionResult::failure(
                    "enter_worktree",
                    format!(
                        "目录 {} 已存在但未注册为 git worktree（可能是上次创建失败的残留）；请清理后重试或换一个名称",
                        path.display()
                    ),
                ));
            }
        }
        if !path.is_dir() {
            if let Err(parent) = std::fs::create_dir_all(path.parent().expect("worktree 有父目录"))
            {
                return Ok(ToolExecutionResult::failure(
                    "enter_worktree",
                    format!("创建工作树目录失败: {parent}"),
                ));
            }
            if let Err(e) = git_output(
                &original_root,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    &path.to_string_lossy(),
                    "HEAD",
                ],
            )
            .await
            {
                return Ok(ToolExecutionResult::failure(
                    "enter_worktree",
                    format!("创建工作树失败: {e}"),
                ));
            }
        }

        // 三处换根：执行器工作目录 → 项目根 → Git 快照失效重采。
        let mut executor = (*self.executor).clone();
        executor.context_mut().working_dir = path.to_string_lossy().to_string();
        self.executor = Arc::new(executor);
        self.set_project_root(path.clone());
        self.git_snapshot_loaded = false;
        self.worktree = Some(WorktreeSession {
            name: name.clone(),
            path: path.clone(),
            original_root,
            original_working_dir,
        });

        Ok(ToolExecutionResult::success(
            "enter_worktree",
            format!(
                "会话已移入工作树 {}（{}）。工作树与分支会保留；用 exit_worktree 返回原目录。",
                name,
                path.display()
            ),
        )
        .with_structured_content(serde_json::json!({
            "name": name, "path": path.to_string_lossy()
        })))
    }

    async fn exit_worktree(&mut self) -> ToolResult<ToolExecutionResult> {
        let Some(state) = self.worktree.take() else {
            return Ok(ToolExecutionResult::failure(
                "exit_worktree",
                "当前会话不在工作树中；先用 enter_worktree 进入",
            ));
        };
        // 逆序还原：执行器工作目录 → 项目根 → 快照重采。
        let mut executor = (*self.executor).clone();
        executor.context_mut().working_dir = state.original_working_dir.clone();
        self.executor = Arc::new(executor);
        self.set_project_root(state.original_root.clone());
        self.git_snapshot_loaded = false;
        Ok(ToolExecutionResult::success(
            "exit_worktree",
            format!(
                "已退出工作树 {}，返回 {}。工作树内容保留，未自动删除。",
                state.name,
                state.original_root.display()
            ),
        )
        .with_structured_content(serde_json::json!({
            "name": state.name, "path": state.path.to_string_lossy(),
            "restored_root": state.original_root.to_string_lossy()
        })))
    }

    async fn worktree_list(&mut self) -> ToolResult<ToolExecutionResult> {
        let root = self
            .worktree
            .as_ref()
            .map(|s| s.original_root.clone())
            .unwrap_or_else(|| self.project_root.clone());
        let mut paths = Vec::new();
        let mut normalized_paths = Vec::new();
        if let Ok(list) = git_output(&root, &["worktree", "list", "--porcelain"]).await {
            for line in list.lines() {
                if let Some(path) = line.strip_prefix("worktree ") {
                    let p = path.trim();
                    normalized_paths.push(normalized_worktree_path(Path::new(p)));
                    paths.push(p.to_string());
                }
            }
        }
        // 只列出真正注册的工作树：失败残留的普通目录不能被当作可用工作树展示
        // （enter_worktree 也会拒绝它们，两处口径必须一致）。
        let pool = root.join(".sinocode").join("worktrees");
        if let Ok(entries) = std::fs::read_dir(&pool) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    let candidate = normalized_worktree_path(&entry.path());
                    if !normalized_paths.contains(&candidate) {
                        continue;
                    }
                    let p = entry.path().to_string_lossy().to_string();
                    if !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
        }
        if paths.is_empty() {
            return Ok(ToolExecutionResult::success(
                "worktree_list",
                "当前没有已登记的 git worktree。",
            )
            .with_structured_content(serde_json::json!({ "worktrees": [] })));
        }
        let active = self
            .worktree
            .as_ref()
            .map(|s| normalized_worktree_path(&s.path));
        let mut text = format!("已登记 {} 个工作树：\n", paths.len());
        for path in &paths {
            let marker =
                if active.as_deref() == Some(normalized_worktree_path(Path::new(path)).as_str()) {
                    " [当前会话]"
                } else {
                    ""
                };
            text.push_str(&format!("- {path}{marker}\n"));
        }
        Ok(ToolExecutionResult::success("worktree_list", text)
            .with_structured_content(serde_json::json!({ "worktrees": paths, "active": active })))
    }
}
