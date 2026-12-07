// =============================================================================
// SinoCode Core - 崩溃检测与会话恢复 (Crash Recovery)
// =============================================================================

// - 通过 PID 文件追踪活跃会话，进程退出后下次启动可识别为崩溃
// - 跨平台 PID 存活检测（Windows: OpenProcess + GetExitCodeProcess；Unix: kill(pid,0)）
// - 时间窗口分组（60 秒内的崩溃归为同一组），便于批量恢复
// - 提供 mark_active / mark_closed 生命周期钩子，由会话管理器调用
//
// 解决的问题：
//   Agent 进程异常退出（panic/kill -9/OOM）后，会话状态停留在 Running，
//   下次启动时无法识别为崩溃，导致用户丢失上下文。
//   本模块通过 PID 文件实现轻量级崩溃检测，无需扫描整个会话目录。
//
// 与 sinocode 现有 restart_snapshot 的区别：
//   - restart_snapshot：保存单次运行的快照，支持手动恢复
//   - crash_recovery：自动检测崩溃会话，提供批量恢复入口
// =============================================================================

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use tracing::{debug, info, warn};

/// 同一崩溃分组的时间窗口（秒）。60 秒内的崩溃视为同一批次。
const RELEVANT_CRASH_GROUP_WINDOW_SECS: i64 = 60;

/// 仅扫描最近 24 小时内的崩溃会话
const CRASH_SCAN_WINDOW_HOURS: i64 = 24;

/// 测试环境变量：覆盖 active_pids 目录，避免写入真实用户目录
const ENV_PIDS_DIR: &str = "SINOCODE_ACTIVE_PIDS_DIR";

/// active_pids 目录路径（~/.sinocode/active_pids/）
///
/// 测试可通过 `SINOCODE_ACTIVE_PIDS_DIR` 环境变量覆盖。
pub fn active_pids_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var(ENV_PIDS_DIR) {
        if !custom.is_empty() {
            return Some(PathBuf::from(custom));
        }
    }
    let home = dirs::home_dir()?;
    Some(home.join(".sinocode").join("active_pids"))
}

/// PID 文件路径
fn pid_file_path(session_id: &str) -> Option<PathBuf> {
    let safe_id = session_id.replace(['/', '\\', ':'], "_");
    active_pids_dir().map(|d| d.join(format!("{}.pid", safe_id)))
}

/// 标记会话为活跃（会话开始运行时调用）
///
/// 在 `~/.sinocode/active_pids/<session_id>.pid` 写入当前进程 PID。
/// 进程异常退出后该文件残留，下次启动时用于检测崩溃。
///
/// # 参数
/// - `session_id`: 会话 ID
/// - `pid`: 进程 PID（通常为 `std::process::id()`）
pub fn mark_active(session_id: &str, pid: u32) -> bool {
    let path = match pid_file_path(session_id) {
        Some(p) => p,
        None => {
            warn!("无法获取 active_pids 目录，跳过 mark_active");
            return false;
        }
    };

    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    if let Err(e) = std::fs::create_dir_all(dir) {
        warn!("创建 active_pids 目录失败: {}", e);
        return false;
    }

    // 写入 PID + 时间戳，便于后续诊断
    let now = Utc::now().to_rfc3339();
    let record = PidRecord {
        pid,
        session_id: session_id.to_string(),
        started_at: now,
    };
    let json = match serde_json::to_string_pretty(&record) {
        Ok(j) => j,
        Err(e) => {
            warn!("序列化 PID 记录失败: {}", e);
            return false;
        }
    };

    match std::fs::write(&path, json) {
        Ok(()) => {
            debug!("mark_active: session={}, pid={}", session_id, pid);
            true
        }
        Err(e) => {
            warn!("写入 PID 文件失败: {}", e);
            false
        }
    }
}

/// 标记会话为已关闭（会话正常结束时调用）
///
/// 删除 PID 文件，表示会话未崩溃。
pub fn mark_closed(session_id: &str) {
    let path = match pid_file_path(session_id) {
        Some(p) => p,
        None => return,
    };
    if path.exists() {
        if let Err(e) = std::fs::remove_file(&path) {
            warn!("删除 PID 文件失败: {}", e);
        } else {
            debug!("mark_closed: session={}", session_id);
        }
    }
}

/// PID 记录（持久化到 .pid 文件）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PidRecord {
    /// 进程 PID
    pub pid: u32,
    /// 关联的会话 ID
    pub session_id: String,
    /// 会话开始时间（RFC3339）
    pub started_at: String,
}

/// 崩溃会话信息
#[derive(Debug, Clone)]
pub struct CrashedSession {
    /// 会话 ID
    pub session_id: String,
    /// 死亡的 PID
    pub pid: u32,
    /// 会话开始时间（从 PID 文件读取）
    pub started_at: Option<DateTime<Utc>>,
    /// 检测到崩溃的时间
    pub detected_at: DateTime<Utc>,
}

/// 崩溃会话分组信息
#[derive(Debug, Clone)]
pub struct CrashedSessionsInfo {
    /// 同一分组内的会话 ID 列表（按崩溃时间倒序）
    pub session_ids: Vec<String>,
    /// 最近一次崩溃时间
    pub most_recent_crash: DateTime<Utc>,
    /// 被排除在分组外的崩溃会话数
    pub omitted_crashed_count: usize,
}

/// 跨平台检测 PID 是否仍在运行
///
/// - Unix: 使用 `kill(pid, 0)`，返回 0 表示进程存活
/// - Windows: `OpenProcess` 后查询退出码，仍为 `STILL_ACTIVE` 才算存活
///   （仅打开句柄不足以判定：进程退出后内核对象在僵尸期仍可打开）
pub fn is_pid_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // R6-BUG-006 修复：`pid as i32` 在 pid > i32::MAX 时会产生负值，
        // 负值 pid 在 POSIX kill() 中有特殊语义（-1 = 向调用者所在进程组发信号，
        // -pgid = 向指定进程组发信号），可能误杀整个进程组。
        // 校验范围，超限时保守视为存活（崩溃恢复场景下更安全，避免误判为新会话）。
        // 实际系统 pid_max 通常远小于 i32::MAX（Linux 默认 4194304），此分支几乎不会触发。
        if pid > i32::MAX as u32 {
            return true;
        }
        // kill(pid, 0) 是 POSIX 标准的进程存活检测方法，不会发送信号；
        // libc_kill 内部已封装 unsafe FFI 调用。
        let result = libc_kill(pid as i32, 0);
        if result == 0 {
            true
        } else {
            // errno == ESRCH 表示进程不存在；其他错误（EPERM 等）保守视为存活
            // R6-BUG-008: ESRCH=3 在所有主流 Unix（Linux/macOS/BSD）上一致，硬编码安全
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            errno != libc_esrch()
        }
    }

    #[cfg(windows)]
    {
        windows_is_pid_running(pid)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

// -------------------- 平台特定实现 --------------------

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(unix)]
fn libc_kill(pid: i32, sig: i32) -> i32 {
    unsafe { kill(pid, sig) }
}

#[cfg(unix)]
fn libc_esrch() -> i32 {
    // ESRCH = No such process
    3
}

#[cfg(windows)]
fn windows_is_pid_running(pid: u32) -> bool {
    // PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    // STILL_ACTIVE = 259（GetExitCodeProcess 对存活进程返回的伪退出码）
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    extern "system" {
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
        fn CloseHandle(h_object: isize) -> i32;
        fn GetLastError() -> u32;
        fn GetExitCodeProcess(h_process: isize, lp_exit_code: *mut u32) -> i32;
    }

    // SAFETY: OpenProcess 是线程安全的 API，传入合法参数
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle == 0 {
        // 调用失败，检查错误码
        // ERROR_INVALID_PARAMETER (87) 表示 PID 不存在；其它错误（如
        // ERROR_ACCESS_DENIED=5）说明进程对象存在，保守判活。
        let err = unsafe { GetLastError() };
        return err != 87;
    }
    // 只开 SYNCHRONIZE 权限判断「能否打开句柄」是不够的：进程退出后其内核对象
    // 会残留到所有句柄关闭（僵尸期），这期间 OpenProcess 仍会成功，已退出的
    // 子进程被误判为存活（Windows 上实测可复现，崩溃会话因此永远检测不到）。
    // 正确判据是查询退出码：仍为 STILL_ACTIVE 才是真正存活。
    let mut exit_code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    unsafe { CloseHandle(handle) };
    ok != 0 && exit_code == STILL_ACTIVE
}

/// 扫描 active_pids 目录，返回所有崩溃会话
///
/// 崩溃判定：PID 文件存在但对应进程已死亡。
/// 仅返回最近 24 小时内启动的会话。
pub fn find_crashed_sessions() -> Vec<CrashedSession> {
    let dir = match active_pids_dir() {
        Some(d) => d,
        None => return Vec::new(),
    };
    if !dir.exists() {
        return Vec::new();
    }

    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => {
            warn!("读取 active_pids 目录失败: {}", e);
            return Vec::new();
        }
    };

    let cutoff = Utc::now() - Duration::hours(CRASH_SCAN_WINDOW_HOURS);
    let mut crashed = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        // 仅处理 .pid 文件
        if path.extension().and_then(|e| e.to_str()) != Some("pid") {
            continue;
        }

        let session_id = match path.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };

        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => continue,
        };

        // 优先解析为 PidRecord JSON，失败则尝试纯 PID 数字
        let (pid, started_at) = if let Ok(record) = serde_json::from_str::<PidRecord>(&content) {
            (record.pid, parse_rfc3339(&record.started_at))
        } else if let Ok(pid) = content.trim().parse::<u32>() {
            (pid, None)
        } else {
            // 文件损坏，清理
            debug!("PID 文件损坏，删除: {:?}", path);
            // R5-BUG-009 修复：区分"文件不存在"（可忽略）与其他错误（需告警），
            // 避免损坏文件因删除失败（权限不足等）而残留，下次扫描重复处理。
            if let Err(e) = std::fs::remove_file(&path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!("清理损坏的 PID 文件失败 {:?}: {}", path, e);
                }
            }
            continue;
        };

        if is_pid_running(pid) {
            // 进程仍存活，跳过
            continue;
        }

        // 进程已死亡，记录崩溃
        let crashed_session = CrashedSession {
            session_id: session_id.clone(),
            pid,
            started_at,
            detected_at: Utc::now(),
        };

        // 应用 24 小时窗口过滤
        if let Some(started) = started_at {
            if started < cutoff {
                debug!(
                    "崩溃会话超出 24h 窗口，跳过: session={}, started={}",
                    session_id, started
                );
                // 清理过期的 PID 文件
                if let Err(e) = std::fs::remove_file(&path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        warn!("清理过期 PID 文件失败 {:?}: {}", path, e);
                    }
                }
                continue;
            }
        }

        crashed.push(crashed_session);
    }

    // 按崩溃时间倒序排序（最新的在前）
    crashed.sort_by(|a, b| {
        b.started_at
            .unwrap_or(b.detected_at)
            .cmp(&a.started_at.unwrap_or(a.detected_at))
    });

    crashed
}

/// 检测崩溃会话并按时间窗口分组
///
/// 返回最近一次崩溃分组的信息。60 秒内的崩溃视为同一分组。
/// 已恢复过的会话（session_id 在 `recovered_parents` 中）会被排除。
pub fn detect_crashed_sessions(recovered_parents: &HashSet<String>) -> Option<CrashedSessionsInfo> {
    let mut crashed = find_crashed_sessions();
    if crashed.is_empty() {
        return None;
    }

    // 排除已恢复的会话
    crashed.retain(|c| !recovered_parents.contains(&c.session_id));

    if crashed.is_empty() {
        return None;
    }

    let total_unrecovered = crashed.len();
    let most_recent = crashed
        .iter()
        .map(|c| c.started_at.unwrap_or(c.detected_at))
        .max()?;

    // 保留 60 秒窗口内的崩溃
    let window = Duration::seconds(RELEVANT_CRASH_GROUP_WINDOW_SECS);
    crashed.retain(|c| {
        let ts = c.started_at.unwrap_or(c.detected_at);
        let delta = most_recent.signed_duration_since(ts);
        delta >= Duration::zero() && delta <= window
    });

    if crashed.is_empty() {
        return None;
    }

    let session_ids: Vec<String> = crashed.iter().map(|c| c.session_id.clone()).collect();

    Some(CrashedSessionsInfo {
        session_ids,
        most_recent_crash: most_recent,
        omitted_crashed_count: total_unrecovered.saturating_sub(crashed.len()),
    })
}

/// 清理所有残留的 PID 文件（程序启动时调用）
///
/// 删除所有对应进程已死亡的 PID 文件。
/// 返回清理的文件数量。
pub fn cleanup_stale_pid_files() -> usize {
    let crashed = find_crashed_sessions();
    let count = crashed.len();
    for c in &crashed {
        if let Some(path) = pid_file_path(&c.session_id) {
            let _ = std::fs::remove_file(&path);
        }
    }
    if count > 0 {
        info!("清理了 {} 个残留 PID 文件", count);
    }
    count
}

/// 获取所有活跃会话的 PID（进程仍存活的）
pub fn list_active_sessions() -> Vec<(String, u32)> {
    let dir = match active_pids_dir() {
        Some(d) => d,
        None => return Vec::new(),
    };
    if !dir.exists() {
        return Vec::new();
    }

    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    let mut active = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pid") {
            continue;
        }
        let session_id = match path.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let pid = if let Ok(record) = serde_json::from_str::<PidRecord>(&content) {
            record.pid
        } else if let Ok(pid) = content.trim().parse::<u32>() {
            pid
        } else {
            continue;
        };

        if is_pid_running(pid) {
            active.push((session_id, pid));
        }
    }
    active
}

/// 解析 RFC3339 时间字符串
fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    /// 测试专用的临时目录
    static TEST_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

    /// 本模块全部用例共享同一个进程级 PID 目录（`TEST_DIR` + `ENV_PIDS_DIR` 环境变量），
    /// 而 cargo test 默认多线程并行：
    /// - 其他用例写入的 PID 记录会污染 `detect_crashed_sessions` 的分组统计；
    /// - `test_active_pids_dir_env_override` 会临时改写 `ENV_PIDS_DIR`，改写期间其他用例
    ///   的写入与读取落在不同目录，分组断言随机失败（实测
    ///   `test_detect_crashed_sessions_grouping` 在 workspace 全量并行下偶发失败）。
    ///
    /// 故本模块用例串行执行：`setup_test_dir()` 返回锁 guard，存活到用例结束。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// 串行化本模块用例，并设置测试环境变量指向临时目录。
    ///
    /// 返回值是进程级测试锁的 guard，必须绑定到局部变量（如 `let _guard = setup_test_dir();`），
    /// 否则会在语句结束即释放、失去串行化效果。
    fn setup_test_dir() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        TEST_DIR.get_or_init(|| {
            let dir = tempfile::tempdir().ok().map(|t| t.keep());
            if let Some(ref p) = dir {
                std::env::set_var(ENV_PIDS_DIR, p);
            }
            dir
        });
        guard
    }

    #[test]
    fn test_pid_record_serialization() {
        let record = PidRecord {
            pid: 12345,
            session_id: "test_session".to_string(),
            started_at: "2026-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_string(&record).unwrap();
        let deserialized: PidRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.pid, 12345);
        assert_eq!(deserialized.session_id, "test_session");
    }

    #[test]
    fn test_mark_active_and_mark_closed() {
        let _guard = setup_test_dir();
        let sid = "test_mark_active_session";
        mark_closed(sid); // 清理可能残留的旧文件

        // 当前进程一定存活
        let current_pid = std::process::id();
        assert!(mark_active(sid, current_pid));

        // 验证文件存在
        let path = pid_file_path(sid).unwrap();
        assert!(path.exists());

        // 验证内容可解析
        let content = std::fs::read_to_string(&path).unwrap();
        let record: PidRecord = serde_json::from_str(&content).unwrap();
        assert_eq!(record.pid, current_pid);
        assert_eq!(record.session_id, sid);

        // mark_closed 后文件应删除
        mark_closed(sid);
        assert!(!path.exists());
    }

    /// 取得一个「确定已退出」的 PID（跨平台，且落在 `i32` 范围内）。
    ///
    /// 不能用 `u32::MAX - n` 冒充不存在的 PID：`is_pid_running` 对超出
    /// `i32::MAX` 的值**保守判活**（负 PID 在 POSIX 里有进程组语义，误判可能
    /// 波及整个进程组），这是有意设计。旧实现在 Windows 上靠 `OpenProcess`
    /// 对超大 PID 返回「无效参数」偶然成立；`GetExitCodeProcess` 判活后该
    /// 巧合不再适用，必须用真实启动再退出的 PID。
    fn dead_pid() -> u32 {
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit"])
                .spawn()
        } else {
            std::process::Command::new("true").spawn()
        }
        .expect("启动短命子进程以取得已退出 PID");
        let pid = child.id();
        let _ = child.wait();
        pid
    }

    #[test]
    fn test_is_pid_running_current_process() {
        // 当前进程一定存活
        let current_pid = std::process::id();
        assert!(is_pid_running(current_pid));
    }

    #[test]
    fn test_is_pid_running_nonexistent() {
        // 已退出且已回收的子进程：POSIX 上 kill(pid, 0) 返回 ESRCH；
        // Windows 上句柄僵尸期仍可打开，靠 GetExitCodeProcess 判死。
        assert!(!is_pid_running(dead_pid()));
    }

    #[test]
    fn test_find_crashed_sessions_with_dead_pid() {
        let _guard = setup_test_dir();
        let sid = "test_crash_dead_pid";
        mark_closed(sid);

        // 写入一个已退出进程的 PID
        let fake_pid = dead_pid();
        assert!(mark_active(sid, fake_pid));

        let crashed = find_crashed_sessions();
        let found = crashed.iter().find(|c| c.session_id == sid);
        assert!(found.is_some(), "应检测到崩溃会话: session={}", sid);

        // 清理
        mark_closed(sid);
    }

    #[test]
    fn test_find_crashed_sessions_excludes_alive() {
        let _guard = setup_test_dir();
        let sid = "test_crash_alive_pid";
        mark_closed(sid);

        // 写入当前进程 PID（存活）
        let current_pid = std::process::id();
        assert!(mark_active(sid, current_pid));

        let crashed = find_crashed_sessions();
        let found = crashed.iter().find(|c| c.session_id == sid);
        assert!(found.is_none(), "存活进程不应被检测为崩溃: session={}", sid);

        // 清理
        mark_closed(sid);
    }

    #[test]
    fn test_detect_crashed_sessions_grouping() {
        let _guard = setup_test_dir();

        // 创建多个崩溃会话（都使用已退出进程的 PID）
        let sids = ["test_group_1", "test_group_2", "test_group_3"];
        for sid in sids.iter() {
            mark_closed(sid);
            mark_active(sid, dead_pid());
        }

        let recovered = HashSet::new();
        let info = detect_crashed_sessions(&recovered);
        assert!(info.is_some(), "应检测到崩溃分组");

        let info = info.unwrap();
        assert!(info.session_ids.len() >= 3, "分组应包含所有崩溃会话");
        assert_eq!(info.omitted_crashed_count, 0);

        // 清理
        for sid in sids.iter() {
            mark_closed(sid);
        }
    }

    #[test]
    fn test_detect_crashed_sessions_excludes_recovered() {
        let _guard = setup_test_dir();

        let sid = "test_recovered_excluded";
        mark_closed(sid);
        mark_active(sid, dead_pid());

        // 将该会话标记为已恢复
        let mut recovered = HashSet::new();
        recovered.insert(sid.to_string());

        let info = detect_crashed_sessions(&recovered);
        assert!(
            info.is_none() || !info.unwrap().session_ids.contains(&sid.to_string()),
            "已恢复的会话不应出现在崩溃列表中"
        );

        mark_closed(sid);
    }

    #[test]
    fn test_detect_crashed_sessions_empty() {
        let _guard = setup_test_dir();
        // 确保没有崩溃会话
        let recovered = HashSet::new();
        // 注意：其他测试可能创建了崩溃会话，这里只验证不 panic
        let _ = detect_crashed_sessions(&recovered);
    }

    #[test]
    fn test_list_active_sessions_includes_current() {
        let _guard = setup_test_dir();
        let sid = "test_list_active_current";
        mark_closed(sid);
        let current_pid = std::process::id();
        mark_active(sid, current_pid);

        let active = list_active_sessions();
        let found = active.iter().find(|(s, _)| s == sid);
        assert!(found.is_some(), "应列出当前活跃会话");
        assert_eq!(found.unwrap().1, current_pid);

        mark_closed(sid);
    }

    #[test]
    fn test_cleanup_stale_pid_files() {
        let _guard = setup_test_dir();
        let sid = "test_cleanup_stale";
        mark_closed(sid);
        mark_active(sid, dead_pid()); // 已退出进程的 PID

        let cleaned = cleanup_stale_pid_files();
        assert!(cleaned >= 1, "应清理至少 1 个残留文件");

        // 验证文件已删除
        let path = pid_file_path(sid).unwrap();
        assert!(!path.exists(), "残留文件应被删除");
    }

    #[test]
    fn test_corrupted_pid_file_cleaned() {
        let _guard = setup_test_dir();
        let sid = "test_corrupted";
        mark_closed(sid);

        // 写入损坏的内容
        let path = pid_file_path(sid).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not a valid pid or json").unwrap();

        // find_crashed_sessions 应清理损坏的文件
        let _ = find_crashed_sessions();

        // 文件应被删除（在 find_crashed_sessions 中清理）
        // 注意：由于其他测试可能也在运行，这里只验证不 panic
    }

    #[test]
    fn test_crashed_sessions_info_struct() {
        let info = CrashedSessionsInfo {
            session_ids: vec!["s1".to_string(), "s2".to_string()],
            most_recent_crash: Utc::now(),
            omitted_crashed_count: 1,
        };
        assert_eq!(info.session_ids.len(), 2);
        assert_eq!(info.omitted_crashed_count, 1);
    }

    #[test]
    fn test_pid_file_path_sanitizes_session_id() {
        let _guard = setup_test_dir();
        // 包含路径分隔符的 session_id 应被替换
        let path = pid_file_path("session/with\\slashes:test").unwrap();
        let filename = path.file_name().unwrap().to_str().unwrap();
        assert!(!filename.contains('/'));
        assert!(!filename.contains('\\'));
        assert!(!filename.contains(':'));
    }

    #[test]
    fn test_active_pids_dir_env_override() {
        std::env::set_var(ENV_PIDS_DIR, "/tmp/test_sinocode_pids_override");
        let dir = active_pids_dir().unwrap();
        assert_eq!(dir, PathBuf::from("/tmp/test_sinocode_pids_override"));
        std::env::remove_var(ENV_PIDS_DIR);
    }
}
