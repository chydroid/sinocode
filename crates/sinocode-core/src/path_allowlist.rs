// =============================================================================
// SinoCode Core - 路径白名单持久化（<project>/.sinocode/path_allowlist.json）
// =============================================================================
// 这份清单存的是**用户逐条确认过的路径模式**（v1.0.437 引入），与
// `trusted_tools.json`（工具名）分开，用户能分别查看与撤销。
//
// 为什么要有自由函数而不是只留在 `AgentLoop` 上：写它的是 core 审批分支
// （`ApprovalDecision::ApprovedWithPath`），读它的却是每个前端各自的启动装配
// —— TUI/GUI 拿不到当时那个 `AgentLoop` 实例。规则只能有一份，所以文件路径、
// JSON 形态、容错策略都放在这里，`AgentLoop` 的方法只是薄封装。

use crate::error::{CoreError, CoreResult};
use std::path::{Path, PathBuf};

/// 白名单文件名（放在 `<project_root>/.sinocode/` 下）
const FILE_NAME: &str = "path_allowlist.json";

/// 某个项目根对应的白名单文件路径
///
/// 先归一化项目根再拼接。原因：调用方给的项目根形态并不统一——core 的
/// `AgentLoop::project_root` 是 canonicalize 过的绝对路径，而 TUI 只能拿到
/// `ToolContext::working_dir`（`--project` 传什么就是什么，可能相对）。不归一
/// 就会写出两份文件，用户这次授权的路径下次读不回来。
/// canonicalize 失败（目录还不存在等）时按原样使用，不因此拒绝保存。
pub fn file_for(project_root: &Path) -> PathBuf {
    let root = std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    root.join(".sinocode").join(FILE_NAME)
}

/// 读取路径模式；文件不存在或内容损坏时返回空表
///
/// 损坏的白名单只意味着「用户之前的授权读不回来」，不该把整个 CLI 启动拖崩，
/// 所以解析失败记 warn 后按空表继续（与 `trusted_tools.json` 的加载策略一致）。
pub fn load(project_root: &Path) -> Vec<String> {
    let path = file_for(project_root);
    let data = match std::fs::read_to_string(&path) {
        Ok(d) => d,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("读取路径白名单失败 ({}): {}", path.display(), e);
            }
            return Vec::new();
        }
    };
    match serde_json::from_str::<Vec<String>>(&data) {
        Ok(patterns) => patterns,
        Err(e) => {
            tracing::warn!("解析路径白名单失败（已忽略，{}）: {}", path.display(), e);
            Vec::new()
        }
    }
}

/// 把整份模式表写回磁盘（覆盖式；调用方传入的即执行器里的当前集合）
pub fn save(project_root: &Path, patterns: &[String]) -> CoreResult<()> {
    let path = file_for(project_root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            tracing::warn!("创建 .sinocode 目录失败: {}", e);
            CoreError::IoError(e)
        })?;
    }
    let data = serde_json::to_string_pretty(patterns).map_err(CoreError::SerializationError)?;
    std::fs::write(&path, data).map_err(CoreError::IoError)?;
    tracing::debug!(
        "路径白名单已保存到 {}（{} 条）",
        path.display(),
        patterns.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 读回写进去的模式，顺序与内容都不该变
    #[test]
    fn round_trips_patterns() {
        let root = tempfile::tempdir().expect("tempdir");
        let patterns = vec!["E:/proj/.env".to_string(), "E:/proj/secrets/**".to_string()];

        save(root.path(), &patterns).expect("保存应成功");
        assert_eq!(load(root.path()), patterns, "读回应与写入一致");
        assert!(file_for(root.path()).exists());
    }

    /// 空表也要能落盘（撤销到最后一条时不能留着旧文件骗人）
    #[test]
    fn saves_empty_list() {
        let root = tempfile::tempdir().expect("tempdir");
        save(root.path(), &["a".to_string()]).expect("save");
        save(root.path(), &[]).expect("save empty");
        assert!(load(root.path()).is_empty());
    }

    /// 文件不存在时按空表继续，绝不报错——首次使用的项目根本没有这个文件
    #[test]
    fn missing_file_loads_empty() {
        let root = tempfile::tempdir().expect("tempdir");
        assert!(load(root.path()).is_empty());
        assert!(!file_for(root.path()).exists());
    }

    /// 内容损坏时忽略并返回空表：坏白名单只等于「授权读不回来」，不该阻断启动
    #[test]
    fn malformed_content_loads_empty() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = file_for(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
        std::fs::write(&path, "{ not json ]").expect("write");
        assert!(load(root.path()).is_empty(), "解析失败应降级为空表");
    }

    /// 非字符串数组（例如被人手写成了对象）同样按空表处理，不该 panic
    #[test]
    fn wrong_shape_loads_empty() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = file_for(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
        std::fs::write(&path, r#"{"allow": true}"#).expect("write");
        assert!(load(root.path()).is_empty());
    }

    /// 同一个目录的相对写法与绝对写法必须指向同一份文件
    ///
    /// TUI 传的 `working_dir` 可能是 `.`，core 的 `project_root` 是 canonicalize
    /// 过的绝对路径；两者若算出不同文件，授权就只在当次界面里有效。
    #[test]
    fn relative_and_absolute_roots_resolve_to_the_same_file() {
        let cwd = std::env::current_dir().expect("current_dir");
        assert_eq!(
            file_for(Path::new(".")),
            file_for(&cwd),
            "相对根与绝对根应归一到同一路径"
        );
    }
}
