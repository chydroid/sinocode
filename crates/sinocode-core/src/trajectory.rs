// =============================================================================
// SinoCode Core - 持久轨迹 (Persistent Trajectory)
// =============================================================================

// - 以 JSONL 记录一次运行/会话的带类型事件流，可离线回放与分析
// - 每条记录包含 schema_version / seq / ts / kind 与负载字段
// - 逐条 flush，进程被杀也能保留每一行已完成的记录
// - 记录失败绝不阻塞调用方热循环（仅 warn 日志）
//
// 解决的问题：
//   sinocode 的 agent 运行过程（模型请求、工具调用、turn 流转）只存在于
//   内存状态与 event_tx 事件流，无法离线复盘。本模块提供进程级、持久的
//   会话轨迹文件，记录 key events，供诊断、审计与用量核对。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use tracing::warn;

/// 轨迹记录 schema 版本（字段布局变更时递增）
///
/// v2（#11）：新增 `message_feedback` kind（消息级人工标注，见 `message_feedback` 模块）。
/// 只增 kind，旧记录（v1）字节不变、仍可解析。
pub const TRAJECTORY_SCHEMA_VERSION: u32 = 2;

/// 轨迹记录类型
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrajectoryEvent {
    /// 一次运行/会话开始
    RunStart {
        session_id: String,
        model: String,
        task: String,
    },
    /// 一次模型推理完成（含用量与成本）
    ModelUsage {
        provider: String,
        model: String,
        prompt: u32,
        completion: u32,
        cache_hit: u32,
        cache_miss: u32,
        cost_usd: f64,
    },
    /// TT-004: 一次模型调用的真实 token 捕获（OpenEnv TrainingTrace 的落盘投影）
    ///
    /// 仅在 provider 返回引擎原生 token id（vLLM/SGLang）时记录；普通 provider
    /// 不产生该事件，轨迹字节与旧版一致。
    TokenCapture {
        model: String,
        turn_iteration: usize,
        capture_level: String,
        prompt_token_count: usize,
        completion_token_count: usize,
        prompt_tokens: u32,
        completion_tokens: u32,
        warnings: Vec<String>,
    },
    /// 一次工具调用执行完成
    ToolCall {
        name: String,
        duration_ms: u64,
        success: bool,
        error: String,
    },
    /// 一个 turn 结束
    TurnComplete { no_content: bool },
    /// 一次运行/会话结束
    RunEnd { reason: String },
    /// 消息级反馈（#11）：评分/分类/备注，纯审计标注，绝不进入模型历史
    MessageFeedback {
        session_id: String,
        message_id: String,
        rating: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// 写入磁盘的轨迹记录外壳
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrajectoryRecord {
    pub schema_version: u32,
    pub seq: u64,
    pub ts: i64,
    #[serde(flatten)]
    pub event: TrajectoryEvent,
}

/// 单会话轨迹写入器：内存缓冲 + 逐条 flush
struct SessionWriter {
    file: Box<dyn Write + Send>,
    seq: u64,
}

impl SessionWriter {
    /// 打开（不存在则新建）会话轨迹文件
    fn open(path: &PathBuf) -> Option<Self> {
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    warn!("Trajectory 创建目录失败 {}: {}", parent.display(), e);
                    return None;
                }
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        Some(SessionWriter {
            file: Box::new(file),
            seq: 0,
        })
    }

    fn record(&mut self, event: TrajectoryEvent) {
        self.seq += 1;
        let rec = TrajectoryRecord {
            schema_version: TRAJECTORY_SCHEMA_VERSION,
            seq: self.seq,
            ts: now_unix_ms(),
            event,
        };
        let line = match serde_json::to_string(&rec) {
            Ok(s) => s + "\n",
            Err(e) => {
                warn!("Trajectory 序列化失败: {}", e);
                return;
            }
        };
        if let Err(e) = self.file.write_all(line.as_bytes()) {
            warn!("Trajectory 写入失败: {}", e);
            return;
        }
        // 逐条 flush：被杀进程也保留已完成的行
        if let Err(e) = self.file.flush() {
            warn!("Trajectory flush 失败: {}", e);
        }
    }
}

/// 进程级会话写入器注册表：session_id -> writer
static WRITERS: Mutex<Option<HashMap<String, SessionWriter>>> = Mutex::new(None);

fn writers() -> std::sync::MutexGuard<'static, Option<HashMap<String, SessionWriter>>> {
    WRITERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// 会话轨迹目录：<base>/trajectory
fn trajectory_dir() -> PathBuf {
    if let Ok(home) = std::env::var("SINOCODE_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("trajectory");
        }
    }
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".sinocode").join("trajectory")
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 将事件记入某会话的轨迹文件
pub fn record(session_id: &str, event: TrajectoryEvent) {
    let mut reg = writers();
    let map = reg.get_or_insert_with(Default::default);
    let writer = map.entry(session_id.to_string()).or_insert_with(|| {
        let path = trajectory_dir().join(format!("{}.jsonl", sanitize(session_id)));
        SessionWriter::open(&path).unwrap_or_else(|| {
            // 用空占位，避免每次调用重复尝试打开
            SessionWriter {
                file: Box::new(std::io::sink()),
                seq: 0,
            }
        })
    });
    writer.record(event);
}

/// 会话 id 用于文件名，需清理不可用于路径的字符
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                'x'
            }
        })
        .collect()
}

/// 便捷封装：RunStart
pub fn record_run_start(session_id: &str, model: &str, task: &str) {
    record(
        session_id,
        TrajectoryEvent::RunStart {
            session_id: session_id.to_string(),
            model: model.to_string(),
            task: task.to_string(),
        },
    );
}

/// 便捷封装：ModelUsage
#[allow(clippy::too_many_arguments)] // 字段与 TrajectoryEvent::ModelUsage 一一对应，拆结构体会让调用点更啰嗦
pub fn record_model_usage(
    session_id: &str,
    provider: &str,
    model: &str,
    prompt: u32,
    completion: u32,
    cache_hit: u32,
    cache_miss: u32,
    cost_usd: f64,
) {
    record(
        session_id,
        TrajectoryEvent::ModelUsage {
            provider: provider.to_string(),
            model: model.to_string(),
            prompt,
            completion,
            cache_hit,
            cache_miss,
            cost_usd,
        },
    );
}

/// TT-004: 便捷封装 —— 真实 token 捕获落盘
#[allow(clippy::too_many_arguments)] // 字段与 TrajectoryEvent::TokenCapture 一一对应
pub fn record_token_capture(
    session_id: &str,
    model: &str,
    turn_iteration: usize,
    capture_level: &str,
    prompt_token_count: usize,
    completion_token_count: usize,
    prompt_tokens: u32,
    completion_tokens: u32,
    warnings: Vec<String>,
) {
    record(
        session_id,
        TrajectoryEvent::TokenCapture {
            model: model.to_string(),
            turn_iteration,
            capture_level: capture_level.to_string(),
            prompt_token_count,
            completion_token_count,
            prompt_tokens,
            completion_tokens,
            warnings,
        },
    );
}

/// TT-004/A2: 捕获结算的唯一写入口。
///
/// 流式主循环、子代理流式路径、非流式回退三条路都要做同样的事：先记计数轨迹，
/// 再在 `SINOCODE_TRACE_FULL=1` 且捕获可训练时落训练轨迹侧车。此前这段逻辑在
/// 前两条路上各抄了一遍，非流式回退压根没有——A2 补齐时抽成单一实现，避免三份
/// 口径继续漂移（尤其「不可训练就跳过」这条门控，漏一处就等于往训练集里灌假样本）。
pub fn settle_token_capture(
    session_id: &str,
    capture: &mut crate::harness_intel::TokenCapture,
    adapter: Option<&str>,
    source: &str,
) {
    if !capture.has_engine_data() {
        return;
    }
    capture.validate();
    record_token_capture(
        session_id,
        &capture.model,
        capture.turn_iteration,
        capture.capture_level.as_str(),
        capture.prompt_token_ids.len(),
        capture.completion_token_ids.len(),
        capture.prompt_tokens,
        capture.completion_tokens,
        capture.warnings.clone(),
    );
    // P0: 完整训练轨迹侧车文件默认关闭，需 SINOCODE_TRACE_FULL=1。
    // 只有 `is_trainable()` 的捕获才落盘：缺 token id / 有对齐告警的样本写进去
    // 只会污染训练集，宁可少一条也不要假样本。
    if std::env::var("SINOCODE_TRACE_FULL").as_deref() == Ok("1") {
        if !capture.is_trainable() {
            warn!(
                target: "harness.capture",
                session = %session_id,
                level = capture.capture_level.as_str(),
                warnings = ?capture.warnings,
                "捕获不可训练，跳过训练轨迹落盘"
            );
        } else {
            capture.metadata = serde_json::json!({
                "session_id": session_id,
                "turn_iteration": capture.turn_iteration,
                "source": source,
            });
            // A1：把生效的 adapter 版本记进训练样本，训练侧据此区分 A/B。
            if let Some(tag) = adapter {
                capture.metadata["adapter"] = serde_json::json!(tag);
            }
            match crate::harness_intel::training_turn_from_capture(capture, None) {
                Ok(turn) => crate::trace::record_training_turn(&turn),
                Err(e) => warn!(target: "harness.capture", "训练轨迹构造失败: {e}"),
            }
        }
    }
    tracing::info!(
        target: "harness.capture",
        session = %session_id,
        level = capture.capture_level.as_str(),
        source = source,
        prompt_ids = capture.prompt_token_ids.len(),
        completion_ids = capture.completion_token_ids.len(),
        warnings = ?capture.warnings,
        "真实 token 捕获已落盘"
    );
}

/// 便捷封装：ToolCall
pub fn record_tool_call(
    session_id: &str,
    name: &str,
    duration_ms: u64,
    success: bool,
    error: &str,
) {
    record(
        session_id,
        TrajectoryEvent::ToolCall {
            name: name.to_string(),
            duration_ms,
            success,
            error: error.to_string(),
        },
    );
}

/// 便捷封装：TurnComplete
pub fn record_turn_complete(session_id: &str, no_content: bool) {
    record(session_id, TrajectoryEvent::TurnComplete { no_content });
}

/// 便捷封装：RunEnd
pub fn record_run_end(session_id: &str, reason: &str) {
    record(
        session_id,
        TrajectoryEvent::RunEnd {
            reason: reason.to_string(),
        },
    );
}

/// 便捷封装：MessageFeedback（#11）
///
/// `session_id` 会被写入事件体（离线筛选时无需依赖文件名）；`rating` 由调用方
/// 校验后传入（`"up"` / `"down"`）。字段 `category` / `note` 省略时**不写出键**，
/// 旧读者即使遇到未知 kind 也只会跳过该行（`read_session` 容错约定）。
pub fn record_message_feedback(
    session_id: &str,
    message_id: &str,
    rating: &str,
    category: Option<&str>,
    note: Option<&str>,
) {
    record(
        session_id,
        TrajectoryEvent::MessageFeedback {
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            rating: rating.to_string(),
            category: category.map(|s| s.to_string()),
            note: note.map(|s| s.to_string()),
        },
    );
}

/// 测试用：清空会话写入器
pub fn reset_writers() {
    let mut reg = writers();
    *reg = None;
}

/// 某会话的轨迹文件路径（文件可能尚不存在）。
///
/// 抽成公开函数是为了让 CLI / 诊断能显示「到底该看哪个文件」，
/// 而不是各自再拼一遍目录规则（`SINOCODE_HOME` 与 `~/.sinocode` 两种基址）。
pub fn session_path(session_id: &str) -> PathBuf {
    trajectory_dir().join(format!("{}.jsonl", sanitize(session_id)))
}

/// 读取某会话的轨迹记录（只读）。
///
/// 此前本模块**只写不读**：轨迹只落盘、没有任何导出入口，等于审计流只能靠
/// 手工 `cat`。这里补只读侧，由 `sinocode session trajectory <id>` 消费。
///
/// 容错约定：轨迹是 append-only，进程被杀可能留下半行 JSON。解析失败的行
/// 跳过并 warn（附行数），不让一行坏数据废掉整个文件；文件不存在返回空表，
/// 不算错误（新会话还没产生轨迹是正常状态）。
pub fn read_session(session_id: &str) -> std::io::Result<Vec<TrajectoryRecord>> {
    let path = session_path(session_id);
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let mut records = Vec::new();
    let mut skipped = 0usize;
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<TrajectoryRecord>(line) {
            Ok(record) => records.push(record),
            Err(_) => skipped += 1,
        }
    }
    if skipped > 0 {
        warn!(
            "Trajectory 文件 {} 有 {} 行无法解析（可能是崩溃截断），已跳过",
            path.display(),
            skipped
        );
    }
    Ok(records)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        // R2.4-FIX：与 usage_accounting / restart_snapshot 共享全局锁，
        // 序列化所有依赖 SINOCODE_HOME 的测试（此前各模块独立的 static 锁
        // 互不互斥，跨模块并行时 SINOCODE_HOME 被互相覆盖导致偶发失败）
        let lock = crate::test_env_lock();
        let dir = tempfile::tempdir().expect("创建 tempdir 失败");
        std::env::set_var("SINOCODE_HOME", dir.path());
        reset_writers();
        (lock, dir)
    }

    fn teardown() {
        reset_writers();
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_record_creates_jsonl_with_seq_and_ts() {
        let _lock = setup().0;
        record_run_start("s-123", "deepseek-chat", "实现用量核算");
        record_model_usage("s-123", "deepseek", "deepseek-chat", 100, 50, 20, 80, 0.001);
        record_tool_call("s-123", "read_file", 12, true, "");
        record_run_end("s-123", "done");

        let path = trajectory_dir().join("s-123.jsonl");
        assert!(path.exists());
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 4);

        // 第一条 seq=1 且 kind=run_start
        let first: TrajectoryRecord = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first.seq, 1);
        assert_eq!(first.schema_version, TRAJECTORY_SCHEMA_VERSION);
        assert!(matches!(first.event, TrajectoryEvent::RunStart { .. }));
        // 序列递增
        let second: TrajectoryRecord = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second.seq, 2);
        assert!(matches!(second.event, TrajectoryEvent::ModelUsage { .. }));
        teardown();
    }

    #[test]
    fn test_append_db_reopen_preserves_seq() {
        let _lock = setup().0;
        record_tool_call("s-append", "edit_file", 5, false, "boom");
        // 重置（模拟新进程）
        reset_writers();
        record_tool_call("s-append", "read_file", 3, true, "");
        // 新进程会打开现有文件追加，seq 重新从 1 计数（进程内序列）
        let content = std::fs::read_to_string(trajectory_dir().join("s-append.jsonl")).unwrap();
        assert_eq!(content.lines().count(), 2);
        teardown();
    }

    #[test]
    fn test_read_session_roundtrips_and_skips_bad_lines() {
        let _lock = setup().0;
        record_run_start("s-read", "deepseek-chat", "看轨迹");
        record_tool_call("s-read", "read_file", 7, true, "");
        record_run_end("s-read", "done");

        // 模拟进程被杀留下的半行：只这一行坏，前面三行必须仍可读。
        let path = session_path("s-read");
        let mut content = std::fs::read_to_string(&path).unwrap();
        content.push_str("{\"schema_version\":1,\"seq\":4,\"ts\":0,\"kind\":\"tool_ca");
        std::fs::write(&path, content).unwrap();

        let records = read_session("s-read").expect("读取轨迹");
        assert_eq!(records.len(), 3, "坏行应跳过，而不是丢掉整个文件");
        assert_eq!(records[0].seq, 1);
        assert!(matches!(records[0].event, TrajectoryEvent::RunStart { .. }));
        assert!(matches!(records[2].event, TrajectoryEvent::RunEnd { .. }));

        // 没有轨迹文件是正常状态（新会话），不是错误
        assert!(read_session("never-existed").unwrap().is_empty());
        teardown();
    }

    /// TT-004: 真实 token 捕获事件能写入并读回（P2 下游消费的基础）
    #[test]
    fn test_token_capture_roundtrip() {
        let _lock = setup().0;
        record_run_start("s-cap", "qwen3.8-27b", "capture");
        record_token_capture(
            "s-cap",
            "qwen3.8-27b",
            2,
            "full",
            100,
            20,
            100,
            20,
            vec!["logprob_misalign".to_string()],
        );
        record_run_end("s-cap", "done");

        let records = read_session("s-cap").expect("读取轨迹");
        assert_eq!(records.len(), 3);
        match &records[1].event {
            TrajectoryEvent::TokenCapture {
                model,
                capture_level,
                prompt_token_count,
                completion_token_count,
                warnings,
                ..
            } => {
                assert_eq!(model, "qwen3.8-27b");
                assert_eq!(capture_level, "full");
                assert_eq!(*prompt_token_count, 100);
                assert_eq!(*completion_token_count, 20);
                assert_eq!(warnings, &vec!["logprob_misalign".to_string()]);
            }
            other => panic!("期望 TokenCapture 事件，实际 {other:?}"),
        }
        teardown();
    }

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize("cli:dev/session"), "clixdevxsession");
        assert_eq!(sanitize("abc-123"), "abc-123");
    }
}
