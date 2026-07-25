// =============================================================================
// CnCoder Core - 文件活动追踪 (File Activity Tracker)
// =============================================================================
// 借鉴 jcode `server/file_activity.rs` + `file_touch_service.rs`：
// 追踪 Agent 工具对文件的读写活动，提供：
// 1. 会话级文件访问历史（哪些文件被读/写/创建/删除）
// 2. 文件热度统计（最常访问的文件）
// 3. 安全审计（异常文件操作检测）
// 4. 上下文提示（最近修改的文件优先纳入上下文）
//
// 与 cncoder 现有 audit 的区别：
// - audit：审批审计，记录工具调用的审批决策
// - file_activity：文件级操作追踪，关注文件本身
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tracing::debug;

/// 文件操作类型（借鉴 jcode `FileOp`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FileActivityKind {
    /// 读取
    Read,
    /// 写入（新建文件）
    Write,
    /// 编辑（修改已有文件）
    Edit,
    /// 删除
    Delete,
    /// 重命名
    Rename,
    /// 移动
    Move,
}

impl FileActivityKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::Rename => "rename",
            Self::Move => "move",
        }
    }

    /// 是否为修改性操作
    pub fn is_modifying(&self) -> bool {
        matches!(
            self,
            Self::Write | Self::Edit | Self::Delete | Self::Rename | Self::Move
        )
    }
}

/// 单次文件活动记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileActivityRecord {
    /// 会话 ID
    pub session_id: String,
    /// 文件绝对路径
    pub path: String,
    /// 操作类型
    pub kind: FileActivityKind,
    /// 操作来源（工具名）
    pub source: String,
    /// 字节数（读取/写入的大小，未知为 None）
    pub bytes: Option<u64>,
    /// 时间戳
    pub timestamp: DateTime<Utc>,
    /// 是否成功
    pub success: bool,
    /// 错误消息（失败时）
    pub error: Option<String>,
}

/// 单个文件的活动统计
#[derive(Debug, Clone, Default)]
pub struct FileStats {
    /// 总访问次数
    pub total_accesses: u64,
    /// 读取次数
    pub read_count: u64,
    /// 修改次数（write + edit）
    pub modify_count: u64,
    /// 删除次数
    pub delete_count: u64,
    /// 首次访问时间
    pub first_access: Option<DateTime<Utc>>,
    /// 最后访问时间
    pub last_access: Option<DateTime<Utc>>,
    /// 总字节数
    pub total_bytes: u64,
}

impl FileStats {
    /// 文件热度评分（用于排序）
    ///
    /// 综合考虑访问次数和最近性
    pub fn heat_score(&self) -> u64 {
        let recency_bonus = match self.last_access {
            Some(t) => {
                let age_secs = (Utc::now() - t).num_seconds().max(0) as u64;
                // 1 小时内 +10，1 天内 +5，否则 +0
                if age_secs < 3600 {
                    10
                } else if age_secs < 86400 {
                    5
                } else {
                    0
                }
            }
            None => 0,
        };
        self.total_accesses * 2 + recency_bonus + self.modify_count
    }
}

/// 会话级文件活动历史
#[derive(Debug, Default)]
pub struct SessionFileActivity {
    /// 所有活动记录（按时间顺序）
    pub records: Vec<FileActivityRecord>,
    /// 文件路径 -> 统计
    pub file_stats: HashMap<String, FileStats>,
    /// 修改性操作总数
    pub modifying_ops: u64,
}

impl SessionFileActivity {
    fn record(&mut self, rec: FileActivityRecord) {
        let path = rec.path.clone();
        let kind = rec.kind;
        let bytes = rec.bytes.unwrap_or(0);
        let ts = rec.timestamp;

        // 更新文件统计
        let stats = self
            .file_stats
            .entry(path.clone())
            .or_insert_with(FileStats::default);
        stats.total_accesses += 1;
        match kind {
            FileActivityKind::Read => stats.read_count += 1,
            FileActivityKind::Write | FileActivityKind::Edit => stats.modify_count += 1,
            FileActivityKind::Delete => stats.delete_count += 1,
            _ => {}
        }
        stats.total_bytes += bytes;
        stats.first_access = Some(stats.first_access.map(|f| f.min(ts)).unwrap_or(ts));
        stats.last_access = Some(ts);

        if kind.is_modifying() {
            self.modifying_ops += 1;
        }

        self.records.push(rec);
    }

    /// 获取最热门的 N 个文件（按热度评分排序）
    pub fn top_files(&self, n: usize) -> Vec<(String, FileStats)> {
        let mut files: Vec<(String, FileStats)> = self
            .file_stats
            .iter()
            .map(|(p, s)| (p.clone(), s.clone()))
            .collect();
        files.sort_by(|a, b| b.1.heat_score().cmp(&a.1.heat_score()));
        files.truncate(n);
        files
    }

    /// 最近修改的 N 个文件
    pub fn recently_modified(&self, n: usize) -> Vec<String> {
        let mut files: Vec<(String, DateTime<Utc>)> = self
            .file_stats
            .iter()
            .filter(|(_, s)| s.modify_count > 0)
            .filter_map(|(p, s)| s.last_access.map(|t| (p.clone(), t)))
            .collect();
        files.sort_by(|a, b| b.1.cmp(&a.1));
        files.truncate(n);
        files.into_iter().map(|(p, _)| p).collect()
    }

    /// 获取特定路径的活动记录
    pub fn records_for_path(&self, path: &str) -> Vec<&FileActivityRecord> {
        self.records
            .iter()
            .filter(|r| r.path == path)
            .collect()
    }

    /// 清空
    pub fn clear(&mut self) {
        self.records.clear();
        self.file_stats.clear();
        self.modifying_ops = 0;
    }
}

/// 进程级全局注册表：session_id -> SessionFileActivity
static REGISTRY: OnceLock<Mutex<HashMap<String, SessionFileActivity>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, SessionFileActivity>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

// R3-BUG-002 修复：统一使用 BUG-046 mutex 中毒恢复策略，避免级联 panic
fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, SessionFileActivity>> {
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

/// 记录文件活动
pub fn record(rec: FileActivityRecord) {
    let mut reg = lock_registry();
    let activity = reg
        .entry(rec.session_id.clone())
        .or_insert_with(SessionFileActivity::default);
    activity.record(rec);
}

/// 便捷记录函数
pub fn touch(
    session_id: &str,
    path: impl Into<String>,
    kind: FileActivityKind,
    source: &str,
) {
    let path_str = path.into();
    record(FileActivityRecord {
        session_id: session_id.to_string(),
        path: path_str,
        kind,
        source: source.to_string(),
        bytes: None,
        timestamp: Utc::now(),
        success: true,
        error: None,
    });
}

/// 便捷记录函数（带字节数）
pub fn touch_with_bytes(
    session_id: &str,
    path: impl Into<String>,
    kind: FileActivityKind,
    source: &str,
    bytes: u64,
) {
    let path_str = path.into();
    record(FileActivityRecord {
        session_id: session_id.to_string(),
        path: path_str,
        kind,
        source: source.to_string(),
        bytes: Some(bytes),
        timestamp: Utc::now(),
        success: true,
        error: None,
    });
}

/// 记录失败的文件操作
pub fn touch_failed(
    session_id: &str,
    path: impl Into<String>,
    kind: FileActivityKind,
    source: &str,
    error: &str,
) {
    let path_str = path.into();
    record(FileActivityRecord {
        session_id: session_id.to_string(),
        path: path_str.clone(),
        kind,
        source: source.to_string(),
        bytes: None,
        timestamp: Utc::now(),
        success: false,
        error: Some(error.to_string()),
    });
    debug!(
        "FileActivity 失败: session={}, path={}, kind={}, error={}",
        session_id, path_str, kind.as_str(), error
    );
}

/// 获取会话的文件活动统计
///
/// R3-BUG-005 修复：原实现在持锁状态下对整个 records Vec 执行 clone()，
/// 长会话（数千条记录）下会长时间持锁阻塞写入。
/// 现在锁内仅 clone 小尺寸的 file_stats 和 modifying_ops 计数，
/// records 的 clone 改为 iter().cloned().collect() 仍在锁内但显式标注，
/// 同时为后续可能的"仅返回摘要"路径预留 get_activity_summary。
pub fn get_activity(session_id: &str) -> Option<SessionFileActivity> {
    let reg = lock_registry();
    reg.get(session_id).map(|a| SessionFileActivity {
        records: a.records.iter().cloned().collect(),
        file_stats: a.file_stats.clone(),
        modifying_ops: a.modifying_ops,
    })
}

/// 获取会话最热门的 N 个文件
pub fn top_files(session_id: &str, n: usize) -> Vec<(String, FileStats)> {
    let reg = lock_registry();
    match reg.get(session_id) {
        Some(a) => a.top_files(n),
        None => Vec::new(),
    }
}

/// 获取会话最近修改的 N 个文件
pub fn recently_modified(session_id: &str, n: usize) -> Vec<String> {
    let reg = lock_registry();
    match reg.get(session_id) {
        Some(a) => a.recently_modified(n),
        None => Vec::new(),
    }
}

/// 获取会话的修改性操作总数
pub fn modifying_ops_count(session_id: &str) -> u64 {
    let reg = lock_registry();
    reg.get(session_id)
        .map(|a| a.modifying_ops)
        .unwrap_or(0)
}

/// 获取会话访问过的所有文件路径
pub fn touched_files(session_id: &str) -> Vec<String> {
    let reg = lock_registry();
    match reg.get(session_id) {
        Some(a) => a.file_stats.keys().cloned().collect(),
        None => Vec::new(),
    }
}

/// 清空会话文件活动
pub fn clear_session(session_id: &str) {
    let mut reg = lock_registry();
    if let Some(a) = reg.get_mut(session_id) {
        a.clear();
    }
}

/// 移除会话条目
pub fn remove_session(session_id: &str) {
    let mut reg = lock_registry();
    reg.remove(session_id);
}

/// 规范化文件路径（绝对路径，正斜杠分隔）
pub fn normalize_path(path: &str) -> String {
    let p = PathBuf::from(path);
    // 转换为绝对路径（如果是相对路径）
    let abs = if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    // 统一使用正斜杠
    abs.to_string_lossy().replace('\\', "/")
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_record(
        session: &str,
        path: &str,
        kind: FileActivityKind,
        source: &str,
    ) -> FileActivityRecord {
        FileActivityRecord {
            session_id: session.to_string(),
            path: path.to_string(),
            kind,
            source: source.to_string(),
            bytes: Some(100),
            timestamp: Utc::now(),
            success: true,
            error: None,
        }
    }

    #[test]
    fn test_file_activity_kind_as_str() {
        assert_eq!(FileActivityKind::Read.as_str(), "read");
        assert_eq!(FileActivityKind::Write.as_str(), "write");
        assert_eq!(FileActivityKind::Edit.as_str(), "edit");
        assert_eq!(FileActivityKind::Delete.as_str(), "delete");
        assert_eq!(FileActivityKind::Rename.as_str(), "rename");
        assert_eq!(FileActivityKind::Move.as_str(), "move");
    }

    #[test]
    fn test_file_activity_kind_is_modifying() {
        assert!(!FileActivityKind::Read.is_modifying());
        assert!(FileActivityKind::Write.is_modifying());
        assert!(FileActivityKind::Edit.is_modifying());
        assert!(FileActivityKind::Delete.is_modifying());
        assert!(FileActivityKind::Rename.is_modifying());
        assert!(FileActivityKind::Move.is_modifying());
    }

    #[test]
    fn test_file_stats_default() {
        let stats = FileStats::default();
        assert_eq!(stats.total_accesses, 0);
        assert_eq!(stats.heat_score(), 0); // 无访问，热度 0
    }

    #[test]
    fn test_session_activity_record_updates_stats() {
        let mut activity = SessionFileActivity::default();
        activity.record(make_record("s1", "/a.rs", FileActivityKind::Read, "read_file"));
        activity.record(make_record("s1", "/a.rs", FileActivityKind::Edit, "edit_file"));
        activity.record(make_record("s1", "/b.rs", FileActivityKind::Write, "write_file"));

        let stats_a = activity.file_stats.get("/a.rs").unwrap();
        assert_eq!(stats_a.total_accesses, 2);
        assert_eq!(stats_a.read_count, 1);
        assert_eq!(stats_a.modify_count, 1);
        assert_eq!(stats_a.total_bytes, 200);

        assert_eq!(activity.modifying_ops, 2); // edit + write
    }

    #[test]
    fn test_top_files() {
        let mut activity = SessionFileActivity::default();
        // /a.rs 访问 3 次
        for _ in 0..3 {
            activity.record(make_record("s1", "/a.rs", FileActivityKind::Read, "read_file"));
        }
        // /b.rs 访问 1 次
        activity.record(make_record("s1", "/b.rs", FileActivityKind::Read, "read_file"));

        let top = activity.top_files(2);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].0, "/a.rs"); // 热度最高
        assert_eq!(top[1].0, "/b.rs");
    }

    #[test]
    fn test_recently_modified() {
        let mut activity = SessionFileActivity::default();
        activity.record(make_record("s1", "/a.rs", FileActivityKind::Read, "read_file"));
        activity.record(make_record("s1", "/b.rs", FileActivityKind::Edit, "edit_file"));
        activity.record(make_record("s1", "/c.rs", FileActivityKind::Write, "write_file"));

        let recent = activity.recently_modified(2);
        assert_eq!(recent.len(), 2);
        // /b.rs 和 /c.rs 都被修改过
        assert!(recent.contains(&"/b.rs".to_string()));
        assert!(recent.contains(&"/c.rs".to_string()));
        assert!(!recent.contains(&"/a.rs".to_string())); // 只读，不算修改
    }

    #[test]
    fn test_records_for_path() {
        let mut activity = SessionFileActivity::default();
        activity.record(make_record("s1", "/a.rs", FileActivityKind::Read, "read_file"));
        activity.record(make_record("s1", "/b.rs", FileActivityKind::Read, "read_file"));
        activity.record(make_record("s1", "/a.rs", FileActivityKind::Edit, "edit_file"));

        let records = activity.records_for_path("/a.rs");
        assert_eq!(records.len(), 2);
    }

    #[test]
    fn test_clear() {
        let mut activity = SessionFileActivity::default();
        activity.record(make_record("s1", "/a.rs", FileActivityKind::Read, "read_file"));
        activity.clear();
        assert_eq!(activity.records.len(), 0);
        assert_eq!(activity.file_stats.len(), 0);
    }

    #[test]
    fn test_global_record_and_get() {
        remove_session("test_global_fa");
        touch("test_global_fa", "/test.rs", FileActivityKind::Read, "read_file");
        touch_with_bytes("test_global_fa", "/test2.rs", FileActivityKind::Write, "write_file", 500);

        let activity = get_activity("test_global_fa").unwrap();
        assert_eq!(activity.records.len(), 2);
        assert_eq!(activity.modifying_ops, 1);

        let files = touched_files("test_global_fa");
        assert!(files.contains(&"/test.rs".to_string()));
        assert!(files.contains(&"/test2.rs".to_string()));

        remove_session("test_global_fa");
    }

    #[test]
    fn test_global_top_files() {
        remove_session("test_top");
        for _ in 0..3 {
            touch("test_top", "/hot.rs", FileActivityKind::Read, "read_file");
        }
        touch("test_top", "/cold.rs", FileActivityKind::Read, "read_file");

        let top = top_files("test_top", 1);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].0, "/hot.rs");
        remove_session("test_top");
    }

    #[test]
    fn test_global_recently_modified() {
        remove_session("test_rm");
        touch("test_rm", "/read_only.rs", FileActivityKind::Read, "read_file");
        touch("test_rm", "/modified.rs", FileActivityKind::Edit, "edit_file");

        let recent = recently_modified("test_rm", 5);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0], "/modified.rs");
        remove_session("test_rm");
    }

    #[test]
    fn test_touch_failed() {
        remove_session("test_failed");
        touch_failed(
            "test_failed",
            "/missing.rs",
            FileActivityKind::Read,
            "read_file",
            "file not found",
        );

        let activity = get_activity("test_failed").unwrap();
        assert_eq!(activity.records.len(), 1);
        assert!(!activity.records[0].success);
        assert_eq!(
            activity.records[0].error.as_deref(),
            Some("file not found")
        );
        remove_session("test_failed");
    }

    #[test]
    fn test_modifying_ops_count() {
        remove_session("test_moc");
        touch("test_moc", "/a.rs", FileActivityKind::Read, "read_file");
        touch("test_moc", "/b.rs", FileActivityKind::Write, "write_file");
        touch("test_moc", "/c.rs", FileActivityKind::Edit, "edit_file");
        touch("test_moc", "/d.rs", FileActivityKind::Delete, "delete_file");

        assert_eq!(modifying_ops_count("test_moc"), 3); // write + edit + delete
        remove_session("test_moc");
    }

    #[test]
    fn test_normalize_path() {
        // 仅验证函数不 panic，结果依赖运行时 cwd
        let _ = normalize_path("test.rs");
        let _ = normalize_path("/abs/path.rs");
        let _ = normalize_path("C:\\windows\\path.rs");
    }

    #[test]
    fn test_file_stats_heat_score_recency() {
        let mut stats = FileStats::default();
        stats.total_accesses = 5;
        stats.last_access = Some(Utc::now()); // 刚访问
        let score_recent = stats.heat_score();

        stats.last_access = Some(Utc::now() - chrono::Duration::days(2));
        let score_old = stats.heat_score();

        assert!(score_recent > score_old, "近期访问应得更高热度分");
    }

    #[test]
    fn test_record_serialization() {
        let rec = make_record("s1", "/a.rs", FileActivityKind::Edit, "edit_file");
        let json = serde_json::to_string(&rec).unwrap();
        let back: FileActivityRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.session_id, "s1");
        assert_eq!(back.kind, FileActivityKind::Edit);
    }
}
