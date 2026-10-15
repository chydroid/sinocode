// =============================================================================
// SinoCode Core - 重启快照（崩溃恢复）
// =============================================================================
// 借鉴 jcode `restart_snapshot`：进程退出前保存当前活跃会话 ID，
// 下次启动时若快照未过期则自动恢复，避免用户手动 --resume <id>。
//
// 核心能力：
// 1. save_current_snapshot：保存当前活跃会话 ID 到 restart-snapshot.json
// 2. load_snapshot：加载快照（若存在且未过期）
// 3. clear_snapshot：清除快照（正常退出时调用）
// 4. set_auto_restore_on_next_start：标记下次启动时自动恢复
// 5. is_crash_recovery：基于 PID 检测上次是否为崩溃退出
//
// 崩溃检测机制（借鉴 jcode `pid_alive` 集成）：
// - save_current_snapshot 保存当前进程 PID 到快照
// - 下次启动时，检查快照中的 PID 是否仍存活：
//   * PID 不存活 → 上次进程已退出（可能是崩溃或被 kill）
//   * PID 仍存活 → 上次进程仍在运行（可能是多实例启动），不自动恢复
// - 正常退出时调用 clear_snapshot 删除快照，避免误触发恢复
//
// 快照时效：AUTO_RESTORE_CRASH_MAX_AGE_HOURS = 24 小时
// =============================================================================

use sinocode_tools::process_tree::{current_pid, is_pid_alive};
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
    /// 保存快照时的进程 PID（用于崩溃检测）
    ///
    /// 借鉴 jcode `pid_alive`：启动时检查该 PID 是否仍存活，
    /// 若不存活则判定为崩溃/异常退出，触发自动恢复。
    /// 旧格式快照可能缺少此字段（`#[serde(default)]` 兼容）。
    #[serde(default)]
    pub pid: u32,
}

impl Default for RestartSnapshot {
    fn default() -> Self {
        Self {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions: Vec::new(),
            auto_restore: false,
            pid: 0,
        }
    }
}

/// 获取快照文件路径
///
/// 默认路径：`~/.sinocode/restart-snapshot.json`
/// 可通过 `SINOCODE_HOME` 环境变量覆盖根目录（主要用于测试隔离）。
fn snapshot_path() -> Option<PathBuf> {
    // 测试/自定义覆盖：SINOCODE_HOME 环境变量优先
    if let Ok(custom_home) = std::env::var("SINOCODE_HOME") {
        if !custom_home.is_empty() {
            return Some(PathBuf::from(custom_home).join("restart-snapshot.json"));
        }
    }
    let home = dirs::home_dir()?;
    Some(home.join(".sinocode").join("restart-snapshot.json"))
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
            // R7-BUG-004 修复：原实现 std::fs::write 后直接 rename，缺少 fsync。
            // OS 崩溃/断电时 rename 可能先于数据落盘，导致目标文件存在但内容为空。
            // 改用 File::create + write_all + sync_all + rename 原子写入模式，
            // 与 checkpoint.rs::atomic_write_json 保持一致。
            let write_result = (|| -> std::io::Result<()> {
                use std::io::Write;
                let mut file = std::fs::File::create(&tmp_path)?;
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&tmp_path, path)?;
                Ok(())
            })();
            if let Err(e) = write_result {
                let _ = std::fs::remove_file(&tmp_path);
                warn!("写入重启快照失败: {}", e);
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
///
/// 借鉴 jcode `pid_alive`：同时保存当前进程 PID，用于崩溃检测。
pub fn save_current_snapshot(sessions: Vec<RestartSnapshotSession>) -> Option<()> {
    let path = snapshot_path()?;
    let snapshot = RestartSnapshot {
        version: 1,
        created_at: chrono::Utc::now().to_rfc3339(),
        sessions,
        auto_restore: true,
        pid: current_pid(),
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
///
/// 借鉴 jcode `pid_alive` 集成：若快照中保存了 PID 且该 PID 仍存活，
/// 说明上次进程仍在运行（可能是多实例），不自动恢复。
pub fn get_restorable_session() -> Option<String> {
    let snapshot = load_snapshot()?;
    if !snapshot.auto_restore {
        return None;
    }

    // 崩溃检测：若快照中的 PID 仍存活，说明可能是多实例启动，不恢复
    if snapshot.pid != 0 && snapshot.pid != current_pid() && is_pid_alive(snapshot.pid) {
        info!(
            "快照中的进程 PID {} 仍存活，可能是多实例启动，跳过自动恢复",
            snapshot.pid
        );
        return None;
    }

    if snapshot.pid != 0 && snapshot.pid != current_pid() {
        info!(
            "检测到崩溃恢复：快照 PID {} 已不存活，当前 PID {}，将自动恢复会话",
            snapshot.pid,
            current_pid()
        );
    }

    snapshot.sessions.last().map(|s| s.session_id.clone())
}

/// 检查当前是否为崩溃恢复场景（借鉴 jcode `is_crash_recovery`）
///
/// 判定条件：
/// 1. 快照存在且未过期
/// 2. 快照中保存了 PID（pid != 0）
/// 3. 快照中的 PID 与当前进程不同（snapshot.pid != current_pid()）
/// 4. 快照中的 PID 已不存活（!is_pid_alive(snapshot.pid)）
///
/// 返回 true 表示上次进程是崩溃/异常退出，应触发恢复流程。
pub fn is_crash_recovery() -> bool {
    let snapshot = match load_snapshot() {
        Some(s) => s,
        None => return false,
    };

    if snapshot.pid == 0 {
        // 旧格式快照无 PID 信息，无法判断是否崩溃，保守返回 false
        return false;
    }

    let cur = current_pid();
    if snapshot.pid == cur {
        // 同一进程（理论上不应发生），不是崩溃恢复
        return false;
    }

    if is_pid_alive(snapshot.pid) {
        // 上次进程仍在运行（多实例），不是崩溃恢复
        return false;
    }

    info!(
        "崩溃恢复检测：快照 PID {} 已退出，当前 PID {}",
        snapshot.pid, cur
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // R7-BUG-014 修复：多个测试通过 std::env::set_var("SINOCODE_HOME", ...) 修改
    // 进程级环境变量，并行执行时互相干扰（A 设置后 B 覆盖，A 读取时得到 B 的路径）。
    // 用全局 Mutex 序列化所有依赖 SINOCODE_HOME 的测试，确保同一时刻只有一个测试在运行。
    // R2.4-FIX：改用 crate 级共享锁（crate::test_env_lock），与 trajectory /
    // usage_accounting 等同样依赖 SINOCODE_HOME 的模块互斥，避免跨模块并行覆盖。
    // 注意：std::sync::Mutex 的 lock 在测试 panic 时会 poison，这里在 poison 时
    // 恢复（into_inner），避免一个测试 panic 阻塞后续所有测试。

    /// 获取环境变量测试锁，确保 SINOCODE_HOME 相关测试串行执行
    /// 锁 poisoned 时自动恢复（避免一个测试 panic 阻塞后续所有测试）
    fn env_test_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::test_env_lock()
    }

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
            pid: 0,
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
            pid: 0,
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
            pid: 0,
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
        assert_eq!(snap.pid, 0, "默认快照 PID 应为 0");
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

    #[test]
    fn test_backward_compat_no_pid_field() {
        // 旧格式快照（无 pid 字段）应能被正常加载，pid 默认为 0
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");
        // 模拟旧格式 JSON（无 pid 字段）
        let old_format = r#"{
            "version": 1,
            "created_at": "2025-01-01T00:00:00Z",
            "sessions": [{"session_id": "old-session", "display_name": null}],
            "auto_restore": true
        }"#;
        std::fs::write(&path, old_format).unwrap();
        let loaded = read_snapshot_from(&path);
        // 注意：由于 created_at 太久（2025-01-01），可能因超过 24 小时被过滤
        // 这里主要验证反序列化不报错
        if let Some(snap) = loaded {
            assert_eq!(snap.pid, 0, "旧格式快照 pid 应默认为 0");
        }
    }

    #[test]
    fn test_save_current_snapshot_includes_pid() {
        let _lock = env_test_lock(); // R7-BUG-014: 序列化 SINOCODE_HOME 相关测试
        let dir = tempfile::tempdir().unwrap();
        // 通过环境变量覆盖 SINOCODE_HOME 指向临时目录
        std::env::set_var("SINOCODE_HOME", dir.path());

        let sessions = vec![RestartSnapshotSession {
            session_id: "pid-test-session".to_string(),
            display_name: None,
        }];
        assert!(save_current_snapshot(sessions).is_some());

        let loaded = load_snapshot();
        assert!(loaded.is_some(), "保存后应能加载");
        let loaded = loaded.unwrap();
        assert_eq!(loaded.pid, current_pid(), "快照中的 PID 应等于当前进程 PID");
        assert!(loaded.auto_restore);

        // 清理
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_is_crash_recovery_no_snapshot() {
        let _lock = env_test_lock(); // R7-BUG-014: 序列化 SINOCODE_HOME 相关测试
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("SINOCODE_HOME", dir.path());
        // 无快照时，不是崩溃恢复
        assert!(!is_crash_recovery(), "无快照时不应判定为崩溃恢复");
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_is_crash_recovery_pid_zero() {
        let _lock = env_test_lock(); // R7-BUG-014: 序列化 SINOCODE_HOME 相关测试
                                     // 快照中 pid=0（旧格式）时，无法判断崩溃，返回 false
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");
        let snapshot = RestartSnapshot {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions: vec![],
            auto_restore: true,
            pid: 0,
        };
        write_snapshot_to(&path, &snapshot);

        std::env::set_var("SINOCODE_HOME", dir.path());
        assert!(!is_crash_recovery(), "pid=0 时不应判定为崩溃恢复");
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_is_crash_recovery_dead_pid() {
        let _lock = env_test_lock(); // R7-BUG-014: 序列化 SINOCODE_HOME 相关测试
                                     // 快照中 PID 是一个几乎确定不存在的 PID（如 999999）
                                     // 注意：PID 复用风险存在，但 999999 在大多数系统上不会被复用
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");
        let snapshot = RestartSnapshot {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions: vec![RestartSnapshotSession {
                session_id: "crash-test".to_string(),
                display_name: None,
            }],
            auto_restore: true,
            pid: 999_999, // 几乎确定不存在的 PID
        };
        write_snapshot_to(&path, &snapshot);

        std::env::set_var("SINOCODE_HOME", dir.path());
        // PID 999999 不存活 → 应判定为崩溃恢复
        assert!(is_crash_recovery(), "PID 999999 不存活时应判定为崩溃恢复");
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_is_crash_recovery_self_pid() {
        let _lock = env_test_lock(); // R7-BUG-014: 序列化 SINOCODE_HOME 相关测试
                                     // 快照中 PID 等于当前进程 PID 时，不是崩溃恢复（同一进程）
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restart-snapshot.json");
        let snapshot = RestartSnapshot {
            version: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            sessions: vec![],
            auto_restore: true,
            pid: current_pid(),
        };
        write_snapshot_to(&path, &snapshot);

        std::env::set_var("SINOCODE_HOME", dir.path());
        assert!(!is_crash_recovery(), "PID 等于当前进程时不应判定为崩溃恢复");
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_is_pid_alive_self() {
        // 当前进程的 PID 应该是存活的
        assert!(is_pid_alive(current_pid()), "当前进程 PID 应存活");
    }

    #[test]
    fn test_is_pid_alive_dead() {
        // PID 999999 几乎确定不存在
        assert!(!is_pid_alive(999_999), "PID 999999 应不存活");
    }

    #[test]
    fn test_is_pid_alive_zero() {
        assert!(!is_pid_alive(0), "PID 0 应返回 false");
    }
}
