// =============================================================================
// CnCoder Core - 重启快照（崩溃恢复）
// =============================================================================
// 借鉴 jcode `restart_snapshot`：进程退出前保存当前活跃会话 ID，
// 下次启动时若快照未过期则自动恢复，避免用户手动 --resume <id>。
//
// 核心能力：
// 1. save_current_snapshot：保存当前活跃会话 ID 到 restart-snapshot.json
// 2. load_snapshot：加载快照（若存在且未过期）
// 3. clear_snapshot：清除快照（正常退出时调用）
// 4. set_auto_restore_on_next_start：标记下次启动时自动恢复
//
// 快照时效：AUTO_RESTORE_CRASH_MAX_AGE_HOURS = 24 小时
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// 自动恢复的最大快照年龄（小时）
///
/// 借鉴 jcode `AUTO_RESTORE_CRASH_MAX_AGE_HOURS = 24`：
/// 超过 24 小时的快照视为过期，不自动恢复。
const AUTO_RESTORE_CRASH_MAX_AGE_HOURS: i64 = 24;

/// 重启快照中的单个会话条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartSnapshotSession {
    /// 会话 ID
    pub session_id: String,
    /// 显示名称（会话标题）
    pub display_name: Option<String>,
}

/// 重启快照
///
/// 保存进程退出时的活跃会话信息，用于下次启动时自动恢复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartSnapshot {
    /// 快照格式版本
    pub version: u32,
    /// 快照创建时间（RFC3339）
    pub created_at: String,
    /// 活跃会话列表（最后一个是当前焦点会话）
    pub sessions: Vec<RestartSnapshotSession>,
    /// 是否在下次启动时自动恢复
    pub auto_restore: bool,
}

impl Default for RestartSnapshot {
    fn default() -> Self {
        Self {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions: Vec::new(),
            auto_restore: false,
        }
    }
}

/// 获取快照文件路径
///
/// 默认路径：`~/.cncoder/restart-snapshot.json`
/// 可通过 `CNCODER_HOME` 环境变量覆盖根目录（主要用于测试隔离）。
fn snapshot_path() -> Option<PathBuf> {
    // 测试/自定义覆盖：CNCODER_HOME 环境变量优先
    if let Ok(custom_home) = std::env::var("CNCODER_HOME") {
        if !custom_home.is_empty() {
            return Some(PathBuf::from(custom_home).join("restart-snapshot.json"));
        }
    }
    let home = dirs::home_dir()?;
    Some(home.join(".cncoder").join("restart-snapshot.json"))
}

// =============================================================================
// 核心逻辑（接受路径参数，便于测试）
// =============================================================================

/// 将快照写入指定路径（原子写入：先写临时文件再 rename）
fn write_snapshot_to(path: &Path, snapshot: &RestartSnapshot) -> Option<()> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent).ok()?;
        }
    }

    match serde_json::to_string_pretty(snapshot) {
        Ok(content) => {
            let tmp_path = path.with_extension("json.tmp");
            if std::fs::write(&tmp_path, &content).is_err() {
                return None;
            }
            if std::fs::rename(&tmp_path, path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
                return None;
            }
            debug!("重启快照已保存: {:?}", path);
            Some(())
        }
        Err(e) => {
            warn!("序列化重启快照失败: {}", e);
            None
        }
    }
}

/// 从指定路径读取并解析快照（检查年龄）
fn read_snapshot_from(path: &Path) -> Option<RestartSnapshot> {
    let content = std::fs::read_to_string(path).ok()?;
    let snapshot: RestartSnapshot = serde_json::from_str(&content).ok()?;

    // 检查快照年龄
    if let Ok(created) = chrono::DateTime::parse_from_rfc3339(&snapshot.created_at) {
        let age = chrono::Utc::now().signed_duration_since(created.with_timezone(&chrono::Utc));
        if age.num_hours() > AUTO_RESTORE_CRASH_MAX_AGE_HOURS {
            info!(
                "重启快照已过期（{}小时 > {}小时），不自动恢复",
                age.num_hours(),
                AUTO_RESTORE_CRASH_MAX_AGE_HOURS
            );
            return None;
        }
    }

    Some(snapshot)
}

// =============================================================================
// 公共 API
// =============================================================================

/// 保存当前活跃会话快照（借鉴 jcode `save_current_snapshot`）
///
/// 在进程退出前调用，记录当前活跃的会话 ID 列表。
/// 下次启动时，若快照未过期且标记 auto_restore，则自动恢复最后一个会话。
pub fn save_current_snapshot(sessions: Vec<RestartSnapshotSession>) -> Option<()> {
    let path = snapshot_path()?;
    let snapshot = RestartSnapshot {
        version: 1,
        created_at: chrono::Utc::now().to_rfc3339(),
        sessions,
        auto_restore: true,
    };
    write_snapshot_to(&path, &snapshot)
}

/// 加载快照（借鉴 jcode `load_snapshot`）
///
/// 若快照文件不存在、解析失败或超过 AUTO_RESTORE_CRASH_MAX_AGE_HOURS，返回 None。
pub fn load_snapshot() -> Option<RestartSnapshot> {
    let path = snapshot_path()?;
    read_snapshot_from(&path)
}

/// 清除快照（借鉴 jcode `clear_snapshot`）
///
/// 在正常退出时调用，避免下次启动时误恢复。
pub fn clear_snapshot() {
    if let Some(path) = snapshot_path() {
        if path.exists() {
            if let Err(e) = std::fs::remove_file(&path) {
                debug!("清除重启快照失败（可忽略）: {}", e);
            } else {
                debug!("重启快照已清除: {:?}", path);
            }
        }
    }
}

/// 设置下次启动时是否自动恢复（借鉴 jcode `set_auto_restore_on_next_start`）
///
/// 修改现有快照的 auto_restore 字段。若快照不存在则无操作。
pub fn set_auto_restore_on_next_start(auto_restore: bool) {
    if let Some(mut snapshot) = load_snapshot() {
        snapshot.auto_restore = auto_restore;
        if let Some(path) = snapshot_path() {
            write_snapshot_to(&path, &snapshot);
        }
    }
}

/// 检查并获取可恢复的会话 ID
///
/// 返回 Some(session_id) 表示应自动恢复该会话，None 表示无需恢复。
/// 仅当快照存在、未过期、且 auto_restore=true 时返回会话 ID。
pub fn get_restorable_session() -> Option<String> {
    let snapshot = load_snapshot()?;
    if !snapshot.auto_restore {
        return None;
    }
    snapshot.sessions.last().map(|s| s.session_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_save_and_load_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");

        let sessions = vec![RestartSnapshotSession {
            session_id: "test-session-123".to_string(),
            display_name: Some("测试会话".to_string()),
        }];
        let snapshot = RestartSnapshot {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions,
            auto_restore: true,
        };
        assert!(write_snapshot_to(&path, &snapshot).is_some());

        let loaded = read_snapshot_from(&path);
        assert!(loaded.is_some(), "快照应加载成功");
        let loaded = loaded.unwrap();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].session_id, "test-session-123");
        assert!(loaded.auto_restore);
    }

    #[test]
    fn test_clear_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");

        let snapshot = RestartSnapshot::default();
        assert!(write_snapshot_to(&path, &snapshot).is_some());
        assert!(read_snapshot_from(&path).is_some(), "保存后快照应存在");

        assert!(path.exists());
        let _ = std::fs::remove_file(&path);
        assert!(!path.exists(), "清除后快照应不存在");
    }

    #[test]
    fn test_get_restorable_session_logic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");

        let sessions = vec![RestartSnapshotSession {
            session_id: "restore-me".to_string(),
            display_name: None,
        }];
        let snapshot = RestartSnapshot {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions,
            auto_restore: true,
        };
        write_snapshot_to(&path, &snapshot);

        let loaded = read_snapshot_from(&path).unwrap();
        assert!(loaded.auto_restore);
        let session_id = loaded.sessions.last().map(|s| s.session_id.clone());
        assert_eq!(session_id, Some("restore-me".to_string()));
    }

    #[test]
    fn test_no_snapshot_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonexistent.json");
        let result = read_snapshot_from(&path);
        assert!(result.is_none(), "不存在的快照应返回 None");
    }

    #[test]
    fn test_set_auto_restore_false() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");

        let sessions = vec![RestartSnapshotSession {
            session_id: "test".to_string(),
            display_name: None,
        }];
        let mut snapshot = RestartSnapshot {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions,
            auto_restore: true,
        };
        write_snapshot_to(&path, &snapshot);

        // 模拟 set_auto_restore_on_next_start(false)
        snapshot.auto_restore = false;
        write_snapshot_to(&path, &snapshot);

        let loaded = read_snapshot_from(&path).unwrap();
        assert!(!loaded.auto_restore, "auto_restore 应为 false");
    }

    #[test]
    fn test_load_nonexistent_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("never-existed.json");
        let snapshot = read_snapshot_from(&path);
        assert!(snapshot.is_none(), "不存在的快照应返回 None");
    }

    #[test]
    fn test_snapshot_default() {
        let snap = RestartSnapshot::default();
        assert_eq!(snap.version, 1);
        assert!(snap.sessions.is_empty());
        assert!(!snap.auto_restore);
    }

    #[test]
    fn test_write_snapshot_creates_parent_dir() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b").join("c");
        let path = nested.join("restart-snapshot.json");

        let snapshot = RestartSnapshot::default();
        assert!(write_snapshot_to(&path, &snapshot).is_some());
        assert!(path.exists(), "快照文件应存在（含自动创建父目录）");
    }
}
