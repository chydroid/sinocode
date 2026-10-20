//! CnCoder → SinoCode 更名的向后兼容迁移。
//!
//! 旧版数据位置：`~/.cncoder/`、`%APPDATA%\cncoder\`、项目内 `.cncoder/`、
//! `CNCODER_*` 环境变量、指令文件 `CNCODER.md`。新版启动时一次性迁移/回落，
//! 避免老用户数据「丢失」。旧版程序文件不受影响（迁移是改名而非删除）。

use std::path::Path;
use tracing::warn;

/// 进程入口统一调用：env 回落 + 用户级目录迁移。
/// 必须在任何 `env::var("SINOCODE_*")` 读取与任何 home 目录访问之前执行。
pub fn run_startup_migrations() {
    migrate_legacy_env_vars();
    migrate_legacy_user_home();
    migrate_legacy_appdata();
}

/// 把旧环境变量 `CNCODER_*` 复制到未设置的 `SINOCODE_*`。
/// 新名显式设置的值优先，旧变量不会被删除（兼容用户脚本）。
fn migrate_legacy_env_vars() {
    let legacy: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("CNCODER_"))
        .collect();
    for (k, v) in legacy {
        let new_key = format!("SINOCODE_{}", &k["CNCODER_".len()..]);
        if std::env::var_os(&new_key).is_none() {
            std::env::set_var(&new_key, v);
        }
    }
}

fn rename_dir_if_legacy(old: &Path, new: &Path) -> bool {
    if !old.exists() || new.exists() {
        return false;
    }
    match std::fs::rename(old, new) {
        Ok(()) => true,
        Err(e) => {
            // 并发启动时另一进程可能已完成迁移
            if !new.exists() {
                warn!(
                    "旧版目录迁移失败（{} → {}）: {}。请关闭所有 SinoCode 进程后重启；\
                     或手动将该目录改名。",
                    old.display(),
                    new.display(),
                    e
                );
            }
            false
        }
    }
}

fn rename_brand_md(dir: &Path) {
    let old_md = dir.join("CNCODER.md");
    if old_md.is_file() {
        let _ = std::fs::rename(&old_md, dir.join("SINOCODE.md"));
    }
}

/// `~/.cncoder/` → `~/.sinocode/`（会话、用量、skills、auth 等全部用户数据）。
fn migrate_legacy_user_home() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    if rename_dir_if_legacy(&home.join(".cncoder"), &home.join(".sinocode")) {
        rename_brand_md(&home.join(".sinocode"));
    }
}

/// `%APPDATA%/cncoder/` → `%APPDATA%/sinocode/`（用户级 MCP 配置等，CLI 与 GUI 共享）。
/// 注意：Tauri 自身的数据目录由 identifier `com.cncoder.app` 派生，刻意保留不动。
fn migrate_legacy_appdata() {
    if let Some(cfg) = dirs::config_dir() {
        rename_dir_if_legacy(&cfg.join("cncoder"), &cfg.join("sinocode"));
    }
}

/// 项目内 `.cncoder/` → `.sinocode/`（含指令文件 `CNCODER.md` 改名）。
/// 在解析出项目根目录后调用。
pub fn migrate_legacy_project_dir(project_root: &Path) {
    if rename_dir_if_legacy(
        &project_root.join(".cncoder"),
        &project_root.join(".sinocode"),
    ) {
        rename_brand_md(&project_root.join(".sinocode"));
    }
}
