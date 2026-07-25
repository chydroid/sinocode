// =============================================================================
// CnCoder Core - 会话备份自动清理 (Session Backup Pruning)
// =============================================================================
// 借鉴 jcode `session/maintenance.rs`：
// - 定期清理过期的会话备份文件（.bak）
// - 通过速率限制避免清理任务频繁执行
// - 仅清理 .bak 文件，不影响原始会话文件
//
// 解决的问题：
//   session_store 在保存时可能产生备份，缺少自动清理会导致
//   长期使用后积累大量过期备份文件。
// =============================================================================

use std::path::Path;
use std::time::{Duration, SystemTime};
use tracing::{debug, info};

/// 备份文件保留时间（默认 7 天）
const BACKUP_RETENTION_DAYS: u64 = 7;

/// 清理速率限制间隔（默认 1 小时）
const PRUNE_INTERVAL_SECS: u64 = 3600;

/// 上次清理时间（进程级，简单速率限制）
static LAST_PRUNE: std::sync::Mutex<Option<SystemTime>> = std::sync::Mutex::new(None);

/// 检查是否可以进行清理（速率限制）
///
/// 借鉴 jcode `claim_prune_slot`：通过时间间隔限制清理频率，
/// 避免每次保存会话都触发清理。
///
/// # 返回
/// - `true`: 距上次清理已超过间隔，可以执行清理
/// - `false`: 在间隔内，跳过清理
fn claim_prune_slot() -> bool {
    // BUG-046 修复：Mutex 中毒恢复，避免级联 panic
    let mut last = LAST_PRUNE.lock().unwrap_or_else(|e| e.into_inner());
    let now = SystemTime::now();

    match *last {
        Some(last_time) => {
            let elapsed = now.duration_since(last_time).unwrap_or(Duration::ZERO);
            if elapsed < Duration::from_secs(PRUNE_INTERVAL_SECS) {
                return false;
            }
        }
        None => {}
    }

    *last = Some(now);
    true
}

/// 清理指定目录中的过期备份文件（借鉴 jcode `prune_old_session_backups_in`）
///
/// # 参数
/// - `sessions_dir`: 会话存储目录
///
/// # 返回
/// 清理的文件数量
pub fn prune_old_session_backups_in(sessions_dir: &Path) -> usize {
    let retention = Duration::from_secs(BACKUP_RETENTION_DAYS * 24 * 3600);
    let now = SystemTime::now();
    let mut pruned = 0;

    let entries = match std::fs::read_dir(sessions_dir) {
        Ok(e) => e,
        Err(e) => {
            debug!("读取会话目录失败: {:?}: {}", sessions_dir, e);
            return 0;
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();

        // 仅清理 .bak 文件
        if path.extension().and_then(|e| e.to_str()) != Some("bak") {
            continue;
        }

        // 检查文件修改时间
        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };

        let modified = match metadata.modified() {
            Ok(t) => t,
            Err(_) => continue,
        };

        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age > retention {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    pruned += 1;
                    debug!(
                        "清理过期备份文件: {:?} (age={}天)",
                        path,
                        age.as_secs() / 86400
                    );
                }
                Err(e) => {
                    debug!("删除备份文件失败: {:?}: {}", path, e);
                }
            }
        }
    }

    if pruned > 0 {
        info!(
            "会话备份清理: 删除了 {} 个过期备份文件（保留 {} 天）",
            pruned, BACKUP_RETENTION_DAYS
        );
    }

    pruned
}

/// 清理过期会话备份（带速率限制）
///
/// 借鉴 jcode `prune_old_session_backups`：
/// 1. 检查速率限制（每小时最多执行一次）
/// 2. 清理指定目录中超过保留期的 .bak 文件
///
/// # 参数
/// - `sessions_dir`: 会话存储目录
///
/// # 返回
/// 清理的文件数量（0 表示未执行清理或无过期文件）
pub fn prune_old_session_backups(sessions_dir: &Path) -> usize {
    if !claim_prune_slot() {
        debug!("会话备份清理：速率限制内，跳过本次清理");
        return 0;
    }

    prune_old_session_backups_in(sessions_dir)
}

/// 强制清理（跳过速率限制，用于手动触发）
pub fn force_prune(sessions_dir: &Path) -> usize {
    prune_old_session_backups_in(sessions_dir)
}

/// 获取备份保留天数
pub fn retention_days() -> u64 {
    BACKUP_RETENTION_DAYS
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::thread::sleep;

    #[test]
    fn test_prune_removes_old_bak() {
        let dir = std::env::temp_dir().join("test_prune_old_bak");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 创建一个"旧"的 .bak 文件
        let old_bak = dir.join("session_old.bak");
        fs::write(&old_bak, "old backup").unwrap();

        // 修改文件时间为 10 天前
        let ten_days_ago = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
        let _ = filetime::set_file_mtime(
            &old_bak,
            filetime::FileTime::from_system_time(ten_days_ago),
        );

        // 强制清理
        let pruned = force_prune(&dir);
        assert_eq!(pruned, 1);
        assert!(!old_bak.exists());

        // 清理
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prune_keeps_recent_bak() {
        let dir = std::env::temp_dir().join("test_prune_recent_bak");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 创建一个"新"的 .bak 文件
        let recent_bak = dir.join("session_recent.bak");
        fs::write(&recent_bak, "recent backup").unwrap();

        // 强制清理
        let pruned = force_prune(&dir);
        assert_eq!(pruned, 0); // 不应清理新文件
        assert!(recent_bak.exists());

        // 清理
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prune_ignores_non_bak() {
        let dir = std::env::temp_dir().join("test_prune_non_bak");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 创建一个"旧"的非 .bak 文件
        let old_json = dir.join("session_old.json");
        fs::write(&old_json, "old session").unwrap();

        let ten_days_ago = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
        let _ = filetime::set_file_mtime(
            &old_json,
            filetime::FileTime::from_system_time(ten_days_ago),
        );

        // 强制清理
        let pruned = force_prune(&dir);
        assert_eq!(pruned, 0); // 不应清理非 .bak 文件
        assert!(old_json.exists());

        // 清理
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prune_nonexistent_dir() {
        let pruned = force_prune(std::path::Path::new("/nonexistent/path/12345"));
        assert_eq!(pruned, 0);
    }

    #[test]
    fn test_retention_days() {
        assert_eq!(retention_days(), 7);
    }
}
