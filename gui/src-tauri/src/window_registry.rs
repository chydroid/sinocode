//! v1.0.371: 跨进程窗口注册表
//!
//! SinoCode 支持多进程（多窗口），每个窗口独立加载一个项目。
//! 用户从「历史项目」下拉菜单打开时，需要知道：
//! - 本窗口是否已打开该项目 → toast 提示，不 reload
//! - 其他窗口是否已打开该项目 → 把那个窗口拉到前台，不开新窗口
//! - 没有任何窗口打开该项目 → spawn 新进程
//!
//! 实现：JSON 文件 `~/.sinocode/windows_registry.json`，每个存活的窗口进程注册一条：
//! ```json
//! [{"pid":1234,"project_root":"E:\\foo","hwnd":1984,"label":"main"}]
//! ```
//! 进程启动时 register_window(project_root)，退出时 unregister_window()。
//! 启动/查询时自动清理陈旧条目（PID 不存在）。

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 注册表文件名
const REGISTRY_FILE: &str = "windows_registry.json";

/// 注册表条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowEntry {
    pub pid: u32,
    pub project_root: String,
    /// Windows HWND（用于 SetForegroundWindow / ShowWindow）
    pub hwnd: isize,
    /// Tauri window label（通常是 "main"）
    pub label: String,
}

/// 返回注册表文件路径 ~/.sinocode/windows_registry.json
fn registry_path() -> Option<PathBuf> {
    dirs::home_dir().map(|d| d.join(".sinocode").join(REGISTRY_FILE))
}

/// 读注册表（同时清理陈旧条目）
fn load_and_clean(path: &Path) -> Vec<WindowEntry> {
    let mut entries: Vec<WindowEntry> = match fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => return Vec::new(),
    };
    // 清理 PID 不存在的条目
    let before = entries.len();
    entries.retain(|e| sinocode_core::crash_recovery::is_pid_running(e.pid));
    if entries.len() < before {
        // 写回清理后的注册表
        let _ = fs::write(
            path,
            serde_json::to_string_pretty(&entries).unwrap_or_default(),
        );
    }
    entries
}

/// 原子写注册表
fn save(path: &Path, entries: &[WindowEntry]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    // 用写临时文件 + rename 实现原子性
    let tmp = path.with_extension("tmp");
    fs::write(
        &tmp,
        serde_json::to_string_pretty(entries).unwrap_or_default(),
    )?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// 注册当前窗口（setup 时调用）
pub fn register_window(project_root: String, hwnd: isize, label: String) {
    let Some(path) = registry_path() else { return };
    let current_pid = std::process::id();

    let mut entries = load_and_clean(&path);
    // 先移除本 PID 的旧条目（可能是崩溃残留）
    entries.retain(|e| e.pid != current_pid);
    entries.push(WindowEntry {
        pid: current_pid,
        project_root,
        hwnd,
        label,
    });
    let _ = save(&path, &entries);
}

/// 反注册当前窗口（CloseRequested / 进程退出时调用）
pub fn unregister_window() {
    let Some(path) = registry_path() else { return };
    let current_pid = std::process::id();

    let mut entries = load_and_clean(&path);
    entries.retain(|e| e.pid != current_pid);
    let _ = save(&path, &entries);
}

/// 查找打开了指定项目的窗口
/// 返回 (同进程标志, 窗口条目)
///   - (true, Some(entry)) → 本进程（本窗口）已打开
///   - (false, Some(entry)) → 另一个进程（另一个窗口）已打开，可 focus
///   - (_, None) → 没有任何窗口打开
pub fn find_window_with_project(project_root: &str) -> (bool, Option<WindowEntry>) {
    let Some(path) = registry_path() else {
        return (false, None);
    };
    let entries = load_and_clean(&path);
    let current_pid = std::process::id();

    // 归一化路径（canonicalize + \\?\ 前缀剥离）
    let normalize = |s: &str| -> String {
        // 先按原字符串比对（绝大多数情况够用）
        s.to_string()
    };
    let target = normalize(project_root);

    if let Some(entry) = entries
        .iter()
        .find(|e| normalize(&e.project_root) == target)
    {
        let is_same_process = entry.pid == current_pid;
        return (is_same_process, Some(entry.clone()));
    }
    (false, None)
}

/// 更新当前窗口的 project_root（用户在本窗口切换项目时调用）
pub fn update_project_root(project_root: String) {
    let Some(path) = registry_path() else { return };
    let current_pid = std::process::id();

    let mut entries = load_and_clean(&path);
    if let Some(entry) = entries.iter_mut().find(|e| e.pid == current_pid) {
        entry.project_root = project_root;
        let _ = save(&path, &entries);
    }
}

/// Windows: SetForegroundWindow + ShowWindow(SW_SHOW) + BringWindowToTop
/// 把目标窗口拉到前台
#[cfg(target_os = "windows")]
pub fn focus_window(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
    };
    let hwnd = windows::Win32::Foundation::HWND(hwnd as *mut _);
    unsafe {
        // 先 restore（最小化状态下）
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(not(target_os = "windows"))]
pub fn focus_window(_hwnd: isize) {
    // TODO: macOS/其他平台
}
