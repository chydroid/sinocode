//! 多窗口实例检测（第二个窗口不自动恢复项目）
//!
//! CnCoder 支持多进程（多窗口），每个窗口独立处理一个项目。
//! 但用户启动第二个窗口时，不应自动恢复上一个窗口正在使用的项目，
//! 而是显示空项目状态，让用户自己从「历史项目」下拉菜单选择。
//!
//! 机制：通过 ~/.cncoder/instance.lock 锁文件检测：
//! - 第一个实例：创建锁文件并持有句柄（进程退出时 OS 释放），
//!   进程存活期间其他实例无法创建同名文件。
//! - 第二个实例：锁文件已存在，读取其中 PID 判断是否为陈旧锁（进程已死）。
//!   若存活则为第二个实例；若已死（崩溃残留）则清除锁并作为第一个实例。
//!
//! v1.0.368 加固：两个进程几乎同时启动时的竞态——P1 拿到锁后还没来得及写 PID 就被
//! 调度出去，P2 读到空文件，误判为陈旧锁并抢锁。加 retry 退避让 P2 等 P1 写完。

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

/// 锁文件名
const INSTANCE_LOCK_FILE: &str = "instance.lock";

/// 保持锁文件句柄，进程退出时自动释放
static INSTANCE_LOCK_HANDLE: Mutex<Option<File>> = Mutex::new(None);

/// 返回实例锁文件路径 (~/.cncoder/instance.lock)
fn instance_lock_path() -> Option<PathBuf> {
    dirs::home_dir().map(|d| d.join(".cncoder").join(INSTANCE_LOCK_FILE))
}

/// 尝试创建锁文件并写入当前 PID，返回持有的文件句柄
fn try_acquire_lock(path: &PathBuf) -> Option<File> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .ok()?;
    let pid = std::process::id();
    let _ = write!(file, "{}", pid);
    let _ = file.flush();
    Some(file)
}

/// 检测当前进程是否为第二个实例（已有窗口在运行）
///
/// 返回 `true` 表示是第二个实例（应显示空项目，不恢复上一个窗口的项目）；
/// 返回 `false` 表示是第一个实例（已获取锁，应恢复上一次关闭时的项目）。
pub fn is_second_instance() -> bool {
    let path = match instance_lock_path() {
        Some(p) => p,
        // 无法确定用户主目录时，保守按第一个实例处理
        None => return false,
    };

    // 确保配置目录存在
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    // 尝试作为第一个实例获取锁
    if let Some(file) = try_acquire_lock(&path) {
        if let Ok(mut handle) = INSTANCE_LOCK_HANDLE.lock() {
            *handle = Some(file);
        }
        return false;
    }

    // 锁文件已存在——retry 退避 3 次，每次等 10ms
    // 只在「文件为空」这种瞬时状态下 retry（P1 刚创建文件但还没来得及写 PID）；
    // 其他情况（PID 存活 / PID 已死 / 文件损坏 / 读不到文件）都立即 break 走对应分支。
    const RETRY_COUNT: usize = 3;
    let mut empty_retries = 0usize;
    loop {
        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            // 读不到文件（权限等）→ 直接进陈旧锁清理
            Err(_) => break,
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            // 只有空文件才 retry——给 P1 时间写完 PID
            if empty_retries < RETRY_COUNT {
                empty_retries += 1;
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            // 等了 30ms 还是空文件 → 异常状态，进陈旧锁清理
            break;
        }
        match trimmed.parse::<u32>() {
            Ok(pid) if pid == std::process::id() => break, // 自己的 PID，陈旧锁
            Ok(pid) if cncoder_core::crash_recovery::is_pid_running(pid) => {
                // 另一个进程的存活 PID → 第二个实例
                return true;
            }
            _ => break, // parse 失败 或 PID 已死 → 进陈旧锁清理
        }
    }

    // 陈旧锁或内容异常：清除后重试，作为第一个实例
    // 注意：remove_file + try_acquire_lock 之间存在极小的竞态窗口（另一个进程也在清理重试），
    // 但此时两个进程都判断对方已死 → 最终 create_new 原子性保证只有一个拿到锁
    let _ = fs::remove_file(&path);
    if let Some(file) = try_acquire_lock(&path) {
        if let Ok(mut handle) = INSTANCE_LOCK_HANDLE.lock() {
            *handle = Some(file);
        }
        return false;
    }

    // 极端情况（如权限问题）无法获取锁，保守视为第二个实例
    true
}

/// 应用退出时显式释放锁（进程退出也会自动释放，此处为显式清理）
#[allow(dead_code)]
pub fn release_lock() {
    if let Ok(mut handle) = INSTANCE_LOCK_HANDLE.lock() {
        if handle.take().is_some() {
            if let Some(path) = instance_lock_path() {
                let _ = fs::remove_file(&path);
            }
        }
    }
}
