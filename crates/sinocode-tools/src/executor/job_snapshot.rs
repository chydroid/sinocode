// =============================================================================
// SinoCode Tools - 后台作业元数据快照（跨进程持久化，对标 DSH durable job 表）
// =============================================================================
//
// 背景：作业表原先只在 `ToolExecutor` 内存里，进程退出即失效——重启后
// `job_list` 为空，模型无法追踪上一进程启动的作业（日志其实已落盘
// `.sinocode/background/bg-<id>.log`，但没有元数据可定位）。
//
// 设计：
// - 快照文件 `.sinocode/background/jobs.json`：每作业的 id/pid/命令/cwd/
//   启动时间/终态；启动、转后台、结束、被杀时 best-effort 落盘。
// - 应用入口显式调用 `enable_job_persistence()` 开启（与 script store 同
//   口径：落盘是应用层决策，测试构造的临时 executor 不写真实工作区）。
// - 重启加载时，上一进程遗留的「非终态」作业一律标记 `missing`（进程已
//   不在本表内，不猜活死）；历史日志仍可用 `job_output` 读取。
// - id 计数器从快照最大 id 续起，避免新作业复用旧 id 覆盖旧日志。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 快照格式版本（未来字段演进时区分）
const SNAPSHOT_VERSION: u32 = 1;
/// 快照保留的作业条数上限（防无限增长；按 id 保留最新）
const MAX_SNAPSHOT_JOBS: usize = 200;

/// 单个作业的持久化元数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedJob {
    /// 内部递增 ID
    pub id: u64,
    /// OS 进程 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// 命令字符串
    pub command: String,
    /// 工作目录
    pub cwd: String,
    /// 启动时间（RFC3339）
    pub started_at: String,
    /// 是否已结束（落盘时刻的已知状态）
    #[serde(default)]
    pub finished: bool,
    /// 退出码（已结束且可知时）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// 上一进程遗留且未确认终态：进程已不在，仅历史日志可读
    #[serde(default)]
    pub missing: bool,
}

/// 作业快照文件整体
#[derive(Debug, Clone, Serialize, Deserialize)]
struct JobSnapshotFile {
    version: u32,
    jobs: Vec<PersistedJob>,
}

/// 作业元数据持久化状态（挂在 ToolExecutor 上，跨 Clone 共享）
pub(super) struct JobPersistence {
    /// 快照文件路径（`.sinocode/background/jobs.json`）
    path: PathBuf,
    /// 元数据表（含 missing 历史作业）
    jobs: HashMap<u64, PersistedJob>,
    /// 串行化「读-改-写」，防并发覆盖
    write_lock: std::sync::Mutex<()>,
}

impl JobPersistence {
    /// 从工作目录构造并加载既有快照。
    ///
    /// 加载语义：非终态作业标记 `missing`（上一进程已退出，句柄不在）；
    /// 返回快照中的最大 id（供计数器续起，0 表示无历史）。
    pub fn load(working_dir: &str) -> (Self, u64) {
        let dir = PathBuf::from(working_dir)
            .join(".sinocode")
            .join("background");
        let path = dir.join("jobs.json");
        let mut jobs = HashMap::new();
        let mut max_id = 0u64;
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(file) = serde_json::from_str::<JobSnapshotFile>(&text) {
                if file.version == SNAPSHOT_VERSION {
                    for mut job in file.jobs {
                        if !job.finished {
                            job.missing = true;
                        }
                        max_id = max_id.max(job.id);
                        jobs.insert(job.id, job);
                    }
                }
            }
        }
        (
            Self {
                path,
                jobs,
                write_lock: std::sync::Mutex::new(()),
            },
            max_id,
        )
    }

    /// 登记（或覆盖）一个作业的元数据并落盘
    pub fn record(&mut self, job: PersistedJob) {
        self.jobs.insert(job.id, job);
        self.prune();
        self.persist();
    }

    /// 更新作业终态并落盘；作业不在表中时忽略（未开启持久化前启动的作业）
    pub fn mark_finished(&mut self, id: u64, exit_code: Option<i32>) {
        if let Some(job) = self.jobs.get_mut(&id) {
            if job.finished && job.exit_code == exit_code && !job.missing {
                return;
            }
            job.finished = true;
            job.exit_code = exit_code;
            job.missing = false;
            self.persist();
        }
    }

    /// 历史作业快照（按 id 升序；调用方自行与活表合并）
    pub fn history(&self) -> Vec<PersistedJob> {
        let mut jobs: Vec<PersistedJob> = self.jobs.values().cloned().collect();
        jobs.sort_by_key(|j| j.id);
        jobs
    }

    /// 查单个作业的持久化元数据
    pub fn get(&self, id: u64) -> Option<PersistedJob> {
        self.jobs.get(&id).cloned()
    }

    /// 该作业的日志文件路径（与 impl_background::background_log_path 同口径）
    pub fn log_path(&self, id: u64) -> PathBuf {
        self.path
            .parent()
            .unwrap_or(Path::new("."))
            .join(format!("bg-{}.log", id))
    }

    /// 从历史作业日志的 `offset` 字节处读取至多 `max_bytes` 字节。
    ///
    /// 返回 `(片段, 日志总字节数, 下一页 offset)`；文件不存在返回 None。
    /// 只读取所需窗口，不把整个日志读进内存。窗口末端落在 UTF-8 字符
    /// 中间时回退到字符边界；若窗口连一个多字节字符都装不下，则补读完整
    /// 字符，保证下一页 offset 必然前进。非 UTF-8 日志由 from_utf8_lossy
    /// 兜底替换。stdout/stderr 在日志里是交错的，无法分离。
    pub fn read_log_window(
        &self,
        id: u64,
        offset: usize,
        max_bytes: usize,
    ) -> Option<(String, usize, Option<usize>)> {
        use std::io::{Read, Seek, SeekFrom};

        let path = self.log_path(id);
        let mut file = std::fs::File::open(&path).ok()?;
        let total = file.metadata().ok()?.len() as usize;
        if offset >= total || max_bytes == 0 {
            return Some((String::new(), total, None));
        }
        file.seek(SeekFrom::Start(offset as u64)).ok()?;
        let remaining = total - offset;
        let window = max_bytes.min(remaining);
        // 额外探测至多 3 字节：窗口边界落在多字节 UTF-8 字符中时，可向后
        // 找到该字符的完整边界，同时仍保持有界读取。
        let probe = window.saturating_add(3).min(remaining);
        let mut buf = vec![0u8; probe];
        let mut filled = 0usize;
        while filled < probe {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        buf.truncate(filled);
        let mut end = window.min(filled);
        // 若窗口末尾切在多字节 UTF-8 字符中间，继续读到该字符结束（至多
        // 再 3 字节，已包含在 probe 里）。这样即使日志前面夹有非法字节，
        // 也不会把末尾合法字符切坏，next_offset 始终落在字符边界上。
        if end < filled && (buf[end] & 0xC0) == 0x80 {
            while end < filled && (buf[end] & 0xC0) == 0x80 {
                end += 1;
            }
        }
        if end == 0 && filled > 0 {
            end = 1;
        }
        let next = offset.saturating_add(end);
        Some((
            String::from_utf8_lossy(&buf[..end]).to_string(),
            total,
            (next < total).then_some(next),
        ))
    }

    fn prune(&mut self) {
        if self.jobs.len() <= MAX_SNAPSHOT_JOBS {
            return;
        }
        let mut ids: Vec<u64> = self.jobs.keys().copied().collect();
        ids.sort_unstable();
        let drop_count = self.jobs.len() - MAX_SNAPSHOT_JOBS;
        for id in ids.into_iter().take(drop_count) {
            self.jobs.remove(&id);
        }
    }

    fn persist(&self) {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut jobs: Vec<PersistedJob> = self.jobs.values().cloned().collect();
        jobs.sort_by_key(|j| j.id);
        let file = JobSnapshotFile {
            version: SNAPSHOT_VERSION,
            jobs,
        };
        let Ok(text) = serde_json::to_string_pretty(&file) else {
            return;
        };
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // 原子写：先写临时文件再 rename，防半截 JSON 让下次启动读不到历史
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64, finished: bool) -> PersistedJob {
        PersistedJob {
            id,
            pid: Some(1000 + id as u32),
            command: format!("echo job-{id}"),
            cwd: "C:/proj".to_string(),
            started_at: "2026-12-28T00:00:00+08:00".to_string(),
            finished,
            exit_code: if finished { Some(0) } else { None },
            missing: false,
        }
    }

    #[test]
    fn record_and_reload_marks_running_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().to_string_lossy().to_string();
        let (mut persistence, max_id) = JobPersistence::load(&working);
        assert_eq!(max_id, 0);
        persistence.record(job(1, true));
        persistence.record(job(2, false));

        let (reloaded, max_id) = JobPersistence::load(&working);
        assert_eq!(max_id, 2, "计数器应从快照最大 id 续起");
        let done = reloaded.get(1).unwrap();
        assert!(done.finished && !done.missing);
        let orphan = reloaded.get(2).unwrap();
        assert!(orphan.missing, "上一进程的非终态作业必须标记 missing");
    }

    #[test]
    fn mark_finished_updates_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().to_string_lossy().to_string();
        let (mut persistence, _) = JobPersistence::load(&working);
        persistence.record(job(7, false));
        persistence.mark_finished(7, Some(3));
        let (reloaded, _) = JobPersistence::load(&working);
        let done = reloaded.get(7).unwrap();
        assert!(done.finished);
        assert_eq!(done.exit_code, Some(3));
        assert!(!done.missing);
    }

    #[test]
    fn prune_keeps_latest_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().to_string_lossy().to_string();
        let (mut persistence, _) = JobPersistence::load(&working);
        for id in 1..=(MAX_SNAPSHOT_JOBS as u64 + 10) {
            persistence.record(job(id, true));
        }
        let history = persistence.history();
        assert_eq!(history.len(), MAX_SNAPSHOT_JOBS);
        assert_eq!(history[0].id, 11, "应淘汰最旧的作业");
    }

    #[test]
    fn corrupted_snapshot_degrades_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let bg = dir.path().join(".sinocode").join("background");
        std::fs::create_dir_all(&bg).unwrap();
        std::fs::write(bg.join("jobs.json"), "{ not json").unwrap();
        let (persistence, max_id) = JobPersistence::load(&dir.path().to_string_lossy());
        assert_eq!(max_id, 0);
        assert!(persistence.history().is_empty());
    }

    #[test]
    fn read_log_window_paginates_large_log() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().to_string_lossy().to_string();
        let (mut persistence, _) = JobPersistence::load(&working);
        persistence.record(job(1, true));
        let log = persistence.log_path(1);
        std::fs::write(&log, "0123456789").unwrap();

        let (first, total, next) = persistence.read_log_window(1, 0, 4).unwrap();
        assert_eq!(first, "0123");
        assert_eq!(total, 10);
        assert_eq!(next, Some(4));

        let (second, total, next) = persistence.read_log_window(1, 4, 4).unwrap();
        assert_eq!(second, "4567");
        assert_eq!(total, 10);
        assert_eq!(next, Some(8));

        let (last, total, next) = persistence.read_log_window(1, 8, 4).unwrap();
        assert_eq!(last, "89");
        assert_eq!(total, 10);
        assert_eq!(next, None);
    }

    #[test]
    fn read_log_window_does_not_split_utf8_characters() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().to_string_lossy().to_string();
        let (mut persistence, _) = JobPersistence::load(&working);
        persistence.record(job(1, true));
        let log = persistence.log_path(1);
        let text = "中文日志";
        std::fs::write(&log, text).unwrap();

        // max_bytes=1 小于一个汉字的 3 字节宽度，仍必须完整输出该字符并前进。
        let (first, total, next) = persistence.read_log_window(1, 0, 1).unwrap();
        assert_eq!(first, "中");
        assert_eq!(total, text.len());
        assert_eq!(next, Some(3));

        let mut collected = first;
        let mut offset = next.unwrap();
        loop {
            let (chunk, _, next) = persistence.read_log_window(1, offset, 4).unwrap();
            collected.push_str(&chunk);
            match next {
                Some(value) => offset = value,
                None => break,
            }
        }
        assert_eq!(collected, text);
    }

    #[test]
    fn read_log_window_preserves_utf8_after_invalid_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let working = dir.path().to_string_lossy().to_string();
        let (mut persistence, _) = JobPersistence::load(&working);
        persistence.record(job(1, true));
        let log = persistence.log_path(1);
        std::fs::write(&log, [0xFF, 0xE4, 0xB8, 0xAD, b'!']).unwrap();

        let (first, total, next) = persistence.read_log_window(1, 0, 2).unwrap();
        assert_eq!(first, "\u{FFFD}中");
        assert_eq!(total, 5);
        assert_eq!(next, Some(4), "不能把「中」截成两半");

        let (second, _, next) = persistence.read_log_window(1, 4, 2).unwrap();
        assert_eq!(second, "!");
        assert_eq!(next, None);
    }
}
