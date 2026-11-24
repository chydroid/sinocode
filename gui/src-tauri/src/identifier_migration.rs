// =============================================================================
// SinoCode GUI - Tauri identifier 数据迁移
// =============================================================================
//
// Tauri 用 identifier 派生 WebView2 用户数据目录（Windows 下
// `%LOCALAPPDATA%/<identifier>/EBWebView`）与 Windows 通知 AUMID。
// 应用 identifier 切换后，必须在 tauri::Builder 启动之前把旧目录下的数据
// 迁到新目录，否则用户会丢登录态、缓存和本地存储。
//
// 策略：
// - 新目录不存在 → 整体 rename（原子、零拷贝）；
// - 新目录已存在 → 逐项合并，只搬走新目录里缺失的条目，冲突时保留新数据；
// - 任何 I/O 失败只告警，不阻断启动。
// =============================================================================

use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// 迁移前的 Tauri identifier（历史数据目录名，不能拼错）
const LEGACY_IDENTIFIER: &str = "com.cncoder.app";
/// 当前 Tauri identifier，必须与 `tauri.conf.json` 保持一致
const CURRENT_IDENTIFIER: &str = "com.sinocode.app";

/// 在 `run()` 最开头调用，必须早于 `tauri::Builder`。
pub(crate) fn run() {
    migrate_base(dirs::data_local_dir(), "data_local");
    migrate_base(dirs::config_dir(), "config");
}

fn migrate_base(base: Option<PathBuf>, label: &str) {
    let Some(base) = base else { return };
    let old = base.join(LEGACY_IDENTIFIER);
    let new = base.join(CURRENT_IDENTIFIER);
    if old == new || !old.exists() {
        return;
    }
    if !new.exists() {
        match std::fs::rename(&old, &new) {
            Ok(()) => info!("[identifier-migration] {label}: 已整体迁移应用数据目录"),
            Err(e) => warn!(
                "[identifier-migration] {label}: 目录改名失败 {} → {}: {}",
                old.display(),
                new.display(),
                e
            ),
        }
        return;
    }
    merge_dir(&old, &new, label);
}

/// 把 `old` 中 `new` 尚不存在的文件/子目录搬过去；同名项保留 `new` 的版本。
fn merge_dir(old: &Path, new: &Path, label: &str) {
    let Ok(entries) = std::fs::read_dir(old) else {
        return;
    };
    for entry in entries.flatten() {
        let src = entry.path();
        let dst = new.join(entry.file_name());
        if src.is_dir() {
            if dst.is_dir() {
                merge_dir(&src, &dst, label);
                // 只在空目录时成功；有冲突文件残留则保留旧目录，避免误删。
                let _ = std::fs::remove_dir(&src);
            } else if !dst.exists() {
                if let Err(e) = std::fs::rename(&src, &dst) {
                    warn!(
                        "[identifier-migration] {label}: 子目录迁移失败 {} → {}: {}",
                        src.display(),
                        dst.display(),
                        e
                    );
                }
            }
        } else if !dst.exists() {
            if let Err(e) = std::fs::rename(&src, &dst) {
                warn!(
                    "[identifier-migration] {label}: 文件迁移失败 {} → {}: {}",
                    src.display(),
                    dst.display(),
                    e
                );
            }
        }
    }
    let _ = std::fs::remove_dir(old);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "sinocode-ident-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn renames_legacy_dir_when_new_is_absent() {
        let base = temp_base("rename");
        let old = base.join(LEGACY_IDENTIFIER);
        let new = base.join(CURRENT_IDENTIFIER);
        std::fs::create_dir_all(old.join("EBWebView")).unwrap();
        std::fs::write(old.join("EBWebView").join("Local State"), "state").unwrap();

        migrate_base(Some(base.clone()), "test");

        assert!(!old.exists());
        assert!(new.join("EBWebView").join("Local State").is_file());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn merges_without_overwriting_new_data() {
        let base = temp_base("merge");
        let old = base.join(LEGACY_IDENTIFIER);
        let new = base.join(CURRENT_IDENTIFIER);
        std::fs::create_dir_all(old.join("EBWebView")).unwrap();
        std::fs::write(old.join("EBWebView").join("old-only"), "old").unwrap();
        std::fs::write(old.join("EBWebView").join("conflict"), "legacy").unwrap();
        std::fs::create_dir_all(new.join("EBWebView")).unwrap();
        std::fs::write(new.join("EBWebView").join("conflict"), "current").unwrap();

        migrate_base(Some(base.clone()), "test");

        assert_eq!(
            std::fs::read_to_string(new.join("EBWebView").join("old-only")).unwrap(),
            "old"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("EBWebView").join("conflict")).unwrap(),
            "current"
        );
        let _ = std::fs::remove_dir_all(base);
    }
}
