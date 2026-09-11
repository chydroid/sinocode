// =============================================================================
// CnCoder - 工具意图日志 + 操作级工具记忆（借鉴 Pi session/values op.tool_memo）
// =============================================================================
//
// 差距 C：操作级工具记忆 / 参数持久化。
//   工具可在崩溃/中断/换操作间保留自身状态，如"上轮已 scan 到行 500，这轮接着
//   行 1500"。本模块把 memo 存进"工具意图日志"，挂在 tool_call_id 之下。
//
// 差距一：工具调用的持久化意图 + 崩溃/中断恢复与安全重放的基础数据结构。
//   执行前写 {tool_call_id, tool_name, args_hash, replay, status:Pending}，
//   完成后写 status:Done；崩溃恢复时对 replay=Safe 的只读意图自动安全重放，
//   对 replay=Never 的写意图以"中断标记"收尾。本模块只解决"如何记录、如何
//   查询、如何分类"，实际重放/注入由 crash_recovery / agent 消费。
//
// 存储：JSONL 文件（每个工具调用一行），进程内保持内存镜像，变更后整体落盘，
//   首次构造时从磁盘恢复镜像。
// =============================================================================

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// 工具执行意图的回收安全性
///
/// - `Safe`:  只读/幂等工具（read/grep/codegraph/web_search 等），参数一致时
///             重放无副作用，崩溃后可自动安全重放。
/// - `Never`: 写类工具（edit/write/structured_edit/shell 等），中断时结果未知，
///             不能安全重放，只能以"中断标记"收尾注入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayPolicy {
    Safe,
    Never,
}

/// 工具意图的生命周期状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolIntentStatus {
    /// 已记录、尚未执行完成
    Pending,
    /// 已成功完成
    Done,
    /// 被中断/结果未知（replay=Never 的写意图在中断时转此态）
    Interrupted,
}

/// 一条工具意图记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolIntentRecord {
    pub tool_call_id: String,
    pub tool_name: String,
    /// 参数的可稳定哈希（跨进程稳定，供恢复时匹配相同调用）
    pub args_hash: String,
    pub replay: ReplayPolicy,
    pub status: ToolIntentStatus,
    /// 工具级记忆（差距 C）：工具可在执行中写入，恢复时读回注入
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memo: Option<serde_json::Value>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

/// 工具意图日志（JSONL 持久化 + 内存镜像）
pub struct ToolIntentLog {
    file: PathBuf,
    current: Mutex<HashMap<String, ToolIntentRecord>>,
}

impl ToolIntentLog {
    /// 打开（或创建）指定目录下的意图日志。目录不存在会自动创建。
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = dir.join("tool_intent_log.jsonl");
        let mut current = HashMap::new();
        if file.exists() {
            let reader = BufReader::new(fs::File::open(&file)?);
            for line in reader.lines() {
                let line = line?;
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Ok(rec) = serde_json::from_str::<ToolIntentRecord>(line) {
                    current.insert(rec.tool_call_id.clone(), rec);
                }
            }
        }
        Ok(Self {
            file,
            current: Mutex::new(current),
        })
    }

    /// 记录一条待执行的工具意图。若同 tool_call_id 已存在则覆盖。
    pub fn record(
        &self,
        tool_call_id: &str,
        tool_name: &str,
        args_hash: String,
        replay: ReplayPolicy,
    ) -> std::io::Result<()> {
        let now = now_ms();
        let rec = ToolIntentRecord {
            tool_call_id: tool_call_id.to_string(),
            tool_name: tool_name.to_string(),
            args_hash,
            replay,
            status: ToolIntentStatus::Pending,
            memo: None,
            created_ms: now,
            updated_ms: now,
        };
        self.upsert(rec)
    }

    /// 将意图标记为已完成
    pub fn mark_done(&self, tool_call_id: &str) -> std::io::Result<()> {
        self.with_mut(tool_call_id, |rec| {
            rec.status = ToolIntentStatus::Done;
            rec.updated_ms = now_ms();
        })
    }

    /// 将意图标记为中断（replay=Never 的写意图，中断时结果未知）
    pub fn mark_interrupted(&self, tool_call_id: &str) -> std::io::Result<()> {
        self.with_mut(tool_call_id, |rec| {
            rec.status = ToolIntentStatus::Interrupted;
            rec.updated_ms = now_ms();
        })
    }

    /// 写入工具级记忆（差距 C）
    pub fn set_memo(
        &self,
        tool_call_id: &str,
        memo: serde_json::Value,
    ) -> std::io::Result<()> {
        self.with_mut(tool_call_id, |rec| {
            rec.memo = Some(memo);
            rec.updated_ms = now_ms();
        })
    }

    /// 读取某工具调用的记忆
    pub fn load_memo(&self, tool_call_id: &str) -> Option<serde_json::Value> {
        self.current
            .lock()
            .map(|m| m.get(tool_call_id).and_then(|r| r.memo.clone()))
            .unwrap_or(None)
    }

    /// 读取某工具调用记录
    pub fn get(&self, tool_call_id: &str) -> Option<ToolIntentRecord> {
        self.current
            .lock()
            .map(|m| m.get(tool_call_id).cloned())
            .unwrap_or(None)
    }

    /// 崩溃恢复：可安全自动重放（ReplayPolicy::Safe 且未完成）的意图
    pub fn pending_replay_safe(&self) -> Vec<ToolIntentRecord> {
        self.pending_by(|r| r.replay == ReplayPolicy::Safe)
    }

    /// 崩溃恢复：不可安全重放（ReplayPolicy::Never 且未完成）的意图，
    /// 需以"中断标记"收尾注入
    pub fn pending_never_replay(&self) -> Vec<ToolIntentRecord> {
        self.pending_by(|r| r.replay == ReplayPolicy::Never)
    }

    fn pending_by(&self, pred: impl Fn(&ToolIntentRecord) -> bool) -> Vec<ToolIntentRecord> {
        let m = match self.current.lock() {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        m.values()
            .filter(|r| r.status == ToolIntentStatus::Pending && pred(r))
            .cloned()
            .collect()
    }

    /// 清理陈旧记录（超过 max_age_ms 且非 Pending），防止日志无限增长。
    /// 返回移除的条数。
    pub fn prune_older_than(&self, max_age_ms: u64) -> std::io::Result<usize> {
        let cutoff = now_ms().saturating_sub(max_age_ms);
        let to_remove: Vec<String> = {
            let m = self.current.lock().unwrap();
            m.iter()
                .filter(|(_, r)| {
                    r.status != ToolIntentStatus::Pending && r.updated_ms < cutoff
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        if to_remove.is_empty() {
            return Ok(0);
        }
        {
            let mut m = self.current.lock().unwrap();
            for k in &to_remove {
                m.remove(k);
            }
        }
        self.flush()?;
        Ok(to_remove.len())
    }

    /// 当前记录总数（诊断用）
    pub fn len(&self) -> usize {
        self.current.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 崩溃恢复辅助：把未完成的写意图（ReplayPolicy::Never 且 Pending）标记为
    /// Interrupted，并返回其 tool_call_id，交由上层注入"中断标记"消息。
    /// 只读意图（Safe）保持不动（幂等可安全重放）。
    pub fn close_pending_writes(&self, mark: bool) -> Vec<String> {
        let pend = self.pending_never_replay();
        let ids: Vec<String> = pend.iter().map(|r| r.tool_call_id.clone()).collect();
        if mark {
            for r in &pend {
                let _ = self.mark_interrupted(&r.tool_call_id);
            }
        }
        ids
    }

    fn upsert(&self, rec: ToolIntentRecord) -> std::io::Result<()> {
        {
            let mut m = self.current.lock().unwrap();
            m.insert(rec.tool_call_id.clone(), rec);
        }
        self.flush()
    }

    fn with_mut(
        &self,
        tool_call_id: &str,
        f: impl FnOnce(&mut ToolIntentRecord),
    ) -> std::io::Result<()> {
        let key = tool_call_id.to_string();
        let changed = {
            let mut m = self.current.lock().unwrap();
            if let Some(rec) = m.get_mut(&key) {
                f(rec);
                true
            } else {
                false
            }
        };
        if changed {
            self.flush()?;
        }
        Ok(())
    }

    /// 全量落盘（把内存镜像写成 JSONL）
    fn flush(&self) -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&self.file)?;
        let m = self.current.lock().unwrap();
        let mut buf = String::new();
        for rec in m.values() {
            buf.push_str(&serde_json::to_string(rec)?);
            buf.push('\n');
        }
        file.write_all(buf.as_bytes())
    }
}

pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// FNV-1a 64 位哈希：跨进程稳定，供 args_hash 使用
pub fn fnv1a64(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", hash)
}

// =============================================================================
// 测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cncoder_tool_intent_{}_{}", tag, now_ms()))
    }

    #[test]
    fn test_record_done_and_reload() {
        let dir = tmp_dir("reload");
        let log = ToolIntentLog::open(&dir).unwrap();
        log.record("c1", "read_file", fnv1a64("a.txt"), ReplayPolicy::Safe)
            .unwrap();
        log.mark_done("c1").unwrap();

        // 重新打开，磁盘状态需完整恢复
        let reloaded = ToolIntentLog::open(&dir).unwrap();
        let rec = reloaded.get("c1").unwrap();
        assert_eq!(rec.tool_call_id, "c1");
        assert_eq!(rec.tool_name, "read_file");
        assert_eq!(rec.replay, ReplayPolicy::Safe);
        assert_eq!(rec.status, ToolIntentStatus::Done);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_memo_set_and_load() {
        let dir = tmp_dir("memo");
        let log = ToolIntentLog::open(&dir).unwrap();
        log.record("c1", "scan_file", fnv1a64("big.txt"), ReplayPolicy::Safe)
            .unwrap();
        assert!(log.load_memo("c1").is_none());

        log.set_memo("c1", serde_json::json!({ "cursor": 500, "total": 900 }))
            .unwrap();
        let memo = log.load_memo("c1").unwrap();
        assert_eq!(memo["cursor"], 500);

        // 跨重开 persist
        let reloaded = ToolIntentLog::open(&dir).unwrap();
        assert_eq!(reloaded.load_memo("c1").unwrap()["cursor"], 500);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_pending_classification_for_recovery() {
        let dir = tmp_dir("cls");
        let log = ToolIntentLog::open(&dir).unwrap();
        log.record("r1", "grep", fnv1a64("x"), ReplayPolicy::Safe).unwrap();
        log.record("w1", "edit_file", fnv1a64("y"), ReplayPolicy::Never)
            .unwrap();
        log.record("r2", "read_file", fnv1a64("z"), ReplayPolicy::Safe).unwrap();
        log.mark_done("r1").unwrap();

        // 完成后不应再进入回收集合：r1(grep) 已 done，剩余 Safe 待回收的是 r2(read_file)
        let safe = log.pending_replay_safe();
        assert_eq!(safe.len(), 1);
        assert_eq!(safe[0].tool_name, "read_file");

        let never = log.pending_never_replay();
        assert_eq!(never.len(), 1);
        assert_eq!(never[0].tool_name, "edit_file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_close_pending_writes_marks_interrupted_keeps_safe() {
        let dir = tmp_dir("close");
        let log = ToolIntentLog::open(&dir).unwrap();
        log.record("w1", "edit_file", fnv1a64("y"), ReplayPolicy::Never)
            .unwrap();
        log.record("r1", "read_file", fnv1a64("z"), ReplayPolicy::Safe)
            .unwrap();
        log.record("wdone", "write_file", fnv1a64("q"), ReplayPolicy::Never)
            .unwrap();
        log.mark_done("wdone").unwrap(); // 已完成的不应被回收

        // 未标记占用：返回写意图 id，但状态仍为 Pending
        let ids = log.close_pending_writes(false);
        assert_eq!(ids, vec!["w1"]);
        assert_eq!(
            log.get("w1").unwrap().status,
            ToolIntentStatus::Pending
        );

        // 标记占用：返回写意图 id，并将 w1 置为 Interrupted；只读 r1 保持 Pending
        let ids2 = log.close_pending_writes(true);
        assert_eq!(ids2, vec!["w1"]);
        assert_eq!(
            log.get("w1").unwrap().status,
            ToolIntentStatus::Interrupted
        );
        assert_eq!(
            log.get("r1").unwrap().status,
            ToolIntentStatus::Pending
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_next_session_reuses_tool_call_id_preserves_status() {
        let dir = tmp_dir("reuse");
        {
            let log = ToolIntentLog::open(&dir).unwrap();
            log.record("c1", "read_file", fnv1a64("a"), ReplayPolicy::Safe)
                .unwrap();
        }
        // 新会话沿用同一 tool_call_id：保留原状态
        let log = ToolIntentLog::open(&dir).unwrap();
        log.set_memo("c1", serde_json::json!("placeholder")).unwrap();
        assert_eq!(log.get("c1").unwrap().status, ToolIntentStatus::Pending);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prune_only_non_pending() {
        let dir = tmp_dir("prune");
        let log = ToolIntentLog::open(&dir).unwrap();
        log.record("done1", "read_file", fnv1a64("a"), ReplayPolicy::Safe)
            .unwrap();
        log.mark_done("done1").unwrap();
        log.record("pend1", "read_file", fnv1a64("b"), ReplayPolicy::Safe)
            .unwrap();
        // 用伪造的古老 updated_ms 模拟过期已完成记录
        log.with_mut("done1", |r| r.updated_ms = 1).unwrap();

        let removed = log.prune_older_than(10_000_000).unwrap();
        assert_eq!(removed, 1);
        assert!(log.get("done1").is_none());
        assert!(log.get("pend1").is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_fn1a64_deterministic() {
        assert_eq!(fnv1a64("hello"), fnv1a64("hello"));
        assert_ne!(fnv1a64("hello"), fnv1a64("hell0"));
    }
}