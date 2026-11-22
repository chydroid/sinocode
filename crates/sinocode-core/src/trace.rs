// =============================================================================
// SinoCode Core - 训练 trace 侧车落盘 (Training Trace Sidecar)
// =============================================================================
//
// P0 训练数据闭环的落盘侧：把 `harness_intel::TrainingTurn` 逐行追加到
// `<SINOCODE_HOME>/trace/<session>.jsonl`（缺省 `~/.sinocode/trace`）。
//
// 设计要点（对齐 trajectory.rs 的成熟口径）：
// - 进程级 writer 缓存：session -> writer，避免每行重新打开文件；
// - 逐行 flush：进程被杀也保留已完成的记录；
// - 记录失败绝不阻塞调用方热循环（仅 warn）；
// - session id 用于文件名前做 sanitize，防路径穿越；
// - Unix 尽力把文件权限设为 0600，Windows 尽力而为、失败忽略。
// =============================================================================

use crate::harness_intel::TrainingTurn;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use tracing::warn;

/// 单会话训练 trace 写入器：逐行追加 + flush。
struct SessionWriter {
    file: Box<dyn Write + Send>,
}

impl SessionWriter {
    fn open(path: &PathBuf) -> Option<Self> {
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    warn!("Trace 创建目录失败 {}: {}", parent.display(), e);
                    return None;
                }
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;

        // 尽力设为仅当前用户可读写；Windows 无等价 POSIX 权限，失败即忽略。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }

        Some(SessionWriter {
            file: Box::new(file),
        })
    }

    fn record(&mut self, turn: &TrainingTurn) {
        let line = match serde_json::to_string(turn) {
            Ok(s) => s + "\n",
            Err(e) => {
                warn!("Trace 序列化失败: {}", e);
                return;
            }
        };
        if let Err(e) = self.file.write_all(line.as_bytes()) {
            warn!("Trace 写入失败: {}", e);
            return;
        }
        // 逐行 flush：被杀进程也保留已完成的行。
        if let Err(e) = self.file.flush() {
            warn!("Trace flush 失败: {}", e);
        }
    }
}

/// 进程级会话写入器注册表：session_id -> writer。
static WRITERS: Mutex<Option<HashMap<String, SessionWriter>>> = Mutex::new(None);

fn writers() -> std::sync::MutexGuard<'static, Option<HashMap<String, SessionWriter>>> {
    WRITERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// trace 目录：`<SINOCODE_HOME>/trace` 或 `~/.sinocode/trace`。
pub fn trace_dir() -> PathBuf {
    if let Ok(home) = std::env::var("SINOCODE_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("trace");
        }
    }
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".sinocode").join("trace")
}

/// session id 用于文件名，需清理不可用于路径的字符（与 trajectory 同口径）。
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

/// 某会话的训练 trace 文件路径（文件可能尚不存在）。
fn session_path(session_id: &str) -> PathBuf {
    trace_dir().join(format!("{}.jsonl", sanitize(session_id)))
}

/// 把一条训练 turn 追加到其会话侧车文件。
///
/// session 从 `turn.metadata["session_id"]` 取，缺省 `"default"`。
/// 写入失败只 warn，绝不影响调用方主循环。
pub fn record_training_turn(turn: &TrainingTurn) {
    let session_id = turn
        .metadata
        .get("session_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("default");

    let mut reg = writers();
    let map = reg.get_or_insert_with(Default::default);
    let writer = map.entry(session_id.to_string()).or_insert_with(|| {
        let path = session_path(session_id);
        SessionWriter::open(&path).unwrap_or_else(|| {
            // 空占位，避免每次调用重复尝试打开失败的路径。
            SessionWriter {
                file: Box::new(std::io::sink()),
            }
        })
    });
    writer.record(turn);
}

/// 读取某会话的全部训练 turn（只读）。
///
/// 容错：解析失败的行跳过并 warn（附行数），不让一行坏数据废掉整个文件；
/// 文件不存在返回空表（新会话尚无数据是正常状态）。
pub fn read_session(session_id: &str) -> anyhow::Result<Vec<TrainingTurn>> {
    let path = session_path(session_id);
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };

    let mut turns = Vec::new();
    let mut skipped = 0usize;
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<TrainingTurn>(line) {
            Ok(turn) => turns.push(turn),
            Err(_) => skipped += 1,
        }
    }
    if skipped > 0 {
        warn!(
            "Trace 文件 {} 有 {} 行无法解析（可能是崩溃截断），已跳过",
            path.display(),
            skipped
        );
    }
    Ok(turns)
}

/// 测试用：清空进程级 writer 缓存，使下次写入重新打开（按当前 SINOCODE_HOME）。
pub fn reset_writers() {
    let mut reg = writers();
    *reg = None;
}
