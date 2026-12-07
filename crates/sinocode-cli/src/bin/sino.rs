//! `sino` —— `sinocode` 的短命令启动器。
//!
//! 目标：终端里输入 `sino` 与 `sinocode` 行为完全一致；无参数启动时同样进入 TUI。
//!
//! 为什么是一个“转交器”而不是第二份 CLI：
//! - 若用 `[[bin]]` 复用 `src/main.rs`，整个 CLI（含全部依赖）会被编译两遍，
//!   发布包也会多一份 30MB 级 exe；`cargo test -p sinocode-cli` 还会重跑一遍
//!   全部用例。
//! - 若在安装期把 `sinocode.exe` 复制/硬链接为 `sino.exe`，自动更新（只替换
//!   `current_exe` = `sinocode.exe`）之后，副本/硬链接仍指向旧文件内容，用户会
//!   出现「sinocode 是新版、sino 是旧版」的版本分裂。
//!
//! 本启动器不含任何版本/业务逻辑，只做三件事：定位同目录主程序、原样转交
//! argv/env/stdio、把子进程退出码原样带回。因此它自身永远不会过时：主程序
//! 更新后 `sino` 自动跟着新版本走。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 主程序文件名（与 `[[bin]] name = "sinocode"` 对应）。
const PRIMARY_BIN: &str = if cfg!(windows) {
    "sinocode.exe"
} else {
    "sinocode"
};

/// 解析与 `sino` 同目录的主程序。
///
/// 只认同目录：`PATH` 里可能残留用户旧版 `sinocode`，从 PATH 回退会让
/// 「随包更新」失效。找不到时明确报错，由用户修正安装布局。
fn primary_bin_path(current_exe: &Path) -> Option<PathBuf> {
    let dir = current_exe.parent()?;
    let candidate = dir.join(PRIMARY_BIN);
    candidate.is_file().then_some(candidate)
}

fn main() {
    let current_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("sino: 无法定位自身可执行文件: {e}");
            std::process::exit(1);
        }
    };
    let Some(primary) = primary_bin_path(&current_exe) else {
        let dir = current_exe
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<未知目录>".to_string());
        eprintln!("sino: 未在 {dir} 找到 {PRIMARY_BIN}；请把 sino 与 sinocode 放在同一目录");
        std::process::exit(1);
    };

    let mut cmd = Command::new(&primary);
    // args_os 保留非 UTF-8 参数（Windows 路径/中文参数都不经过 lossy 转换）。
    cmd.args(std::env::args_os().skip(1));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // exec 直接把当前进程替换为主程序：信号、退出码、进程组语义都与
        // 直接运行 sinocode 一致，不额外占一个进程。
        let err = cmd.exec();
        eprintln!("sino: 启动 {} 失败: {err}", primary.display());
        std::process::exit(1);
    }

    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(status) => {
                // 保留完整 i32 退出码（Windows 服务/脚本可能使用大于 255 的码）。
                std::process::exit(status.code().unwrap_or(1));
            }
            Err(e) => {
                eprintln!("sino: 启动 {} 失败: {e}", primary.display());
                std::process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_primary_bin_in_same_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let primary = dir.path().join(PRIMARY_BIN);
        std::fs::write(&primary, b"stub").expect("write stub");
        // 启动器自身文件名不影响解析，只看所在目录。
        let launcher = dir
            .path()
            .join(if cfg!(windows) { "sino.exe" } else { "sino" });
        assert_eq!(
            primary_bin_path(&launcher).as_deref(),
            Some(primary.as_path())
        );
    }

    #[test]
    fn refuses_to_guess_when_primary_bin_is_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let launcher = dir
            .path()
            .join(if cfg!(windows) { "sino.exe" } else { "sino" });
        assert!(primary_bin_path(&launcher).is_none());
    }
}
