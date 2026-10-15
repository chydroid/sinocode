// =============================================================================
// SinoCode Core - Append-only 会话日志
// =============================================================================
// 对标 Claude Code 的 append-only session storage
//
// 每条消息追加写入文件，不需要重写整个文件。
// 恢复时重放日志重建完整会话状态。
//
// 日志格式：每行一个 JSON 对象（JSONL 格式），方便追加写入和逐行解析。
// =============================================================================

use chrono::Utc;
use sinocode_models::types::{ChatMessage, FunctionCall, ToolCall};
use serde::{Deserialize, Serialize};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::warn;

// =============================================================================
// 日志条目类型
// =============================================================================

/// 日志条目类型
///
/// 每种条目对应会话生命周期中的一个事件。
/// 使用 serde 的 tag 标记，便于反序列化时区分类型。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum LogEntry {
    /// 会话创建
    #[serde(rename = "session_created")]
    SessionCreated {
        id: String,
        created_at: String,
        config: SessionConfigSnapshot,
    },
    /// 用户消息
    #[serde(rename = "user_message")]
    UserMessage { content: String, timestamp: String },
    /// 助手回复
    #[serde(rename = "assistant_message")]
    AssistantMessage {
        content: String,
        tool_calls: Option<Vec<ToolCallSnapshot>>,
        timestamp: String,
    },
    /// 工具结果
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        content: String,
        success: bool,
        timestamp: String,
    },
    /// 上下文压缩事件
    #[serde(rename = "compaction")]
    Compaction {
        summary: String,
        messages_removed: usize,
        timestamp: String,
    },
    /// 会话状态快照（定期保存）
    #[serde(rename = "state_snapshot")]
    StateSnapshot {
        agent_state: String,
        compaction_count: usize,
        total_tokens_used: usize,
        timestamp: String,
    },
}

/// 会话配置快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfigSnapshot {
    pub model: String,
    pub plan_mode: bool,
    pub effort_level: String,
}

/// 工具调用快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallSnapshot {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

impl From<&ToolCall> for ToolCallSnapshot {
    fn from(tc: &ToolCall) -> Self {
        Self {
            id: tc.id.clone(),
            name: tc.function.name.clone(),
            arguments: tc.function.arguments.clone(),
        }
    }
}

impl From<ToolCallSnapshot> for ToolCall {
    fn from(snap: ToolCallSnapshot) -> Self {
        Self {
            id: snap.id,
            call_type: "function".to_string(),
            function: FunctionCall {
                name: snap.name,
                arguments: snap.arguments,
            },
        }
    }
}

// =============================================================================
// Append-only 会话日志管理器
// =============================================================================

/// Append-only 会话日志管理器
///
/// 负责日志文件的追加写入和重放恢复。
/// 日志文件采用 JSONL 格式（每行一个 JSON 对象），
/// 追加写入时只需在文件末尾添加一行，无需重写整个文件。
///
/// 性能优化：持有持久的 `BufWriter<File>` 句柄，避免每条日志
/// 都执行 open/write/flush/close 系统调用循环。
pub struct SessionLog {
    /// 日志文件路径（用于 replay 和 compact_log）
    path: PathBuf,
    /// 持久化的缓冲写入器（线程安全）
    ///
    /// 使用 `Mutex` 保护以支持从多个异步任务安全追加。
    /// `BufWriter` 减少 write 系统调用次数；每次 `append` 后调用 `flush`
    /// 以保证日志的持久性（崩溃后不丢失已写入的条目）。
    ///
    /// 使用 `Option` 以便 `compact_log` 能临时 `take()` 走写入器，
    /// 在文件被重写后再重新打开——避免在 Windows 上无法重命名
    /// 仍被打开的文件。
    writer: Mutex<Option<BufWriter<std::fs::File>>>,
}

impl SessionLog {
    /// 创建或打开会话日志
    ///
    /// 打开（或创建）日志文件并持有持久句柄，避免后续每次追加都重新打开文件。
    /// 确保日志文件的父目录存在。
    pub fn open(path: &Path) -> Result<Self, String> {
        // 确保目录存在
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建日志目录失败: {}", e))?;
        }

        // 一次性打开文件，后续 append 复用此句柄
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("打开日志文件失败: {}", e))?;

        Ok(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(Some(BufWriter::new(file))),
        })
    }

    /// 追加一条日志条目
    ///
    /// 将条目序列化为 JSON 并追加到日志文件末尾。
    /// 每次追加后立即 flush，确保数据落盘。
    ///
    /// 性能：复用持久 `BufWriter<File>` 句柄，避免每条日志的 open/close 开销。
    pub fn append(&self, entry: &LogEntry) -> Result<(), String> {
        let mut line =
            serde_json::to_string(entry).map_err(|e| format!("序列化日志条目失败: {}", e))?;
        line.push('\n');

        // 锁定持久写入器
        let mut guard = self
            .writer
            .lock()
            .map_err(|e| format!("日志锁中毒: {}", e))?;
        let writer = guard
            .as_mut()
            .ok_or_else(|| "日志写入器不可用（可能在 compact_log 期间）".to_string())?;

        writer
            .write_all(line.as_bytes())
            .map_err(|e| format!("写入日志失败: {}", e))?;

        writer.flush().map_err(|e| format!("刷新日志失败: {}", e))?;

        Ok(())
    }

    /// 重放日志，重建会话状态
    ///
    /// 逐行读取日志文件并反序列化为 LogEntry。
    /// 损坏的行会被跳过，不中断重放过程。
    pub fn replay(&self) -> Result<Vec<LogEntry>, String> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }

        let content =
            std::fs::read_to_string(&self.path).map_err(|e| format!("读取日志文件失败: {}", e))?;

        let mut entries = Vec::new();
        for line in content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<LogEntry>(line) {
                Ok(entry) => entries.push(entry),
                Err(e) => {
                    // 损坏的行跳过，不中断重放
                    warn!("跳过损坏的日志行: {}", e);
                }
            }
        }

        Ok(entries)
    }

    /// 从日志重建消息列表
    ///
    /// 重放日志中的所有条目，将 UserMessage、AssistantMessage、
    /// ToolResult 和 Compaction 条目转换为 ChatMessage。
    pub fn rebuild_messages(&self) -> Result<Vec<ChatMessage>, String> {
        let entries = self.replay()?;
        let mut messages = Vec::new();

        for entry in entries {
            match entry {
                LogEntry::UserMessage { content, .. } => {
                    messages.push(ChatMessage::user(&content));
                }
                LogEntry::AssistantMessage {
                    content,
                    tool_calls,
                    ..
                } => {
                    if let Some(tcs) = tool_calls {
                        let tool_calls: Vec<ToolCall> =
                            tcs.into_iter().map(|tc| tc.into()).collect();
                        messages.push(ChatMessage::assistant_with_tools(&content, tool_calls));
                    } else {
                        messages.push(ChatMessage::assistant(&content));
                    }
                }
                LogEntry::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } => {
                    messages.push(ChatMessage::tool_result(&tool_call_id, &content));
                }
                LogEntry::Compaction { summary, .. } => {
                    // 压缩事件作为系统消息插入
                    messages.push(ChatMessage::system(format!("[上下文压缩摘要] {}", summary)));
                }
                _ => {} // SessionCreated 和 StateSnapshot 不产生消息
            }
        }

        Ok(messages)
    }

    /// 压缩日志文件（将旧日志合并为摘要）
    ///
    /// 当日志条目数量超过阈值时，保留最近的条目，
    /// 将旧条目合并为一条 Compaction 摘要。
    /// 压缩后使用原子写入替换原日志文件。
    ///
    /// 注意：压缩会重写整个文件，因此需要先 flush 并丢弃旧的写入器，
    /// 重写文件后再打开新的写入器，避免句柄指向被替换的旧 inode。
    ///
    /// BUG-4.1 修复：原实现存在两个问题：
    /// 1. `replay()` 在未持有写入器锁的情况下调用，并发 `append()` 可能在
    ///    `replay()` 与 `take()` 之间写入新条目，压缩后这些条目丢失（数据丢失）。
    /// 2. `take()` 后若 `std::fs::write` 或 `rename` 失败，写入器留在 None 状态，
    ///    后续所有 `append()` 永久失败（写入器永久不可用）。
    ///
    /// 修复：持有写入器锁贯穿整个压缩过程，且无论写入是否成功都尝试恢复写入器。
    pub fn compact_log(&self) -> Result<(), String> {
        // 持有写入器锁整个压缩过程，防止：
        // 1. 并发 append() 在 replay() 与 take() 之间写入新条目（数据丢失）
        // 2. 压缩失败时写入器留在 None 状态（永久不可用）
        let mut writer_guard = self
            .writer
            .lock()
            .map_err(|e| format!("日志锁中毒: {}", e))?;

        // 压缩前先 flush，确保 BufWriter 中的缓冲数据已落盘
        if let Some(writer) = writer_guard.as_mut() {
            writer
                .flush()
                .map_err(|e| format!("压缩前 flush 失败: {}", e))?;
        }

        let entries = self.replay()?;
        if entries.len() < 50 {
            return Ok(()); // 不需要压缩
        }

        // 保留最近 30 条，旧的合并为摘要
        let recent: Vec<LogEntry> = entries.iter().rev().take(30).rev().cloned().collect();
        let old_count = entries.len() - recent.len();

        // 创建压缩后的日志
        let mut compacted = Vec::new();
        compacted.push(LogEntry::Compaction {
            summary: format!("日志压缩: {} 条旧记录已合并", old_count),
            messages_removed: old_count,
            timestamp: Utc::now().to_rfc3339(),
        });
        compacted.extend(recent);

        // 序列化压缩后的日志
        // R16-DEEP-047: 不再静默丢弃序列化失败的条目，记录警告并保留占位信息
        let content: String = compacted
            .iter()
            .map(|e| match serde_json::to_string(e) {
                Ok(s) => s + "\n",
                Err(err) => {
                    tracing::warn!("日志条目序列化失败，保留占位信息: {}", err);
                    format!(
                        "{{\"error\":\"序列化失败: {}\",\"timestamp\":\"{}\"}}\n",
                        err.to_string().replace('"', "\\\""),
                        Utc::now().to_rfc3339()
                    )
                }
            })
            .collect();

        // 释放文件句柄（Windows 上 rename 需要文件未被打开）
        // take() 后 writer_guard 为 None，但锁仍持有，并发 append() 会阻塞等待而非失败
        let _ = writer_guard.take();

        // 使用临时文件 + rename 实现原子写入
        // std::fs::rename 在 Unix 上是原子操作且覆盖目标；
        // 在 Windows 上使用 MoveFileExW + MOVEFILE_REPLACE_EXISTING，也会覆盖目标。
        let temp_path = self.path.with_extension("compact_tmp");
        let write_result = std::fs::write(&temp_path, &content)
            .and_then(|_| std::fs::rename(&temp_path, &self.path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&temp_path);
                format!("压缩日志原子写入失败: {}", e)
            });

        // 无论写入是否成功，都尝试重新打开文件恢复写入器：
        // - 写入成功：打开新的压缩后文件
        // - 写入失败：原始文件仍完好，打开它即可恢复正常
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("压缩后重新打开日志失败: {}", e))?;
        *writer_guard = Some(BufWriter::new(file));

        write_result?;

        Ok(())
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试日志追加和重放
    #[test]
    fn test_append_and_replay() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("test.log");
        let log = SessionLog::open(&log_path).unwrap();

        // 追加几条日志
        log.append(&LogEntry::SessionCreated {
            id: "test-session".to_string(),
            created_at: Utc::now().to_rfc3339(),
            config: SessionConfigSnapshot {
                model: "gpt-4".to_string(),
                plan_mode: false,
                effort_level: "medium".to_string(),
            },
        })
        .unwrap();

        log.append(&LogEntry::UserMessage {
            content: "你好".to_string(),
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        log.append(&LogEntry::AssistantMessage {
            content: "你好！".to_string(),
            tool_calls: None,
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        // 重放
        let entries = log.replay().unwrap();
        assert_eq!(entries.len(), 3);

        // 验证类型
        assert!(matches!(entries[0], LogEntry::SessionCreated { .. }));
        assert!(matches!(entries[1], LogEntry::UserMessage { .. }));
        assert!(matches!(entries[2], LogEntry::AssistantMessage { .. }));
    }

    /// 测试从日志重建消息
    #[test]
    fn test_rebuild_messages() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("test.log");
        let log = SessionLog::open(&log_path).unwrap();

        // 追加消息日志
        log.append(&LogEntry::UserMessage {
            content: "请帮我写代码".to_string(),
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        log.append(&LogEntry::AssistantMessage {
            content: "好的".to_string(),
            tool_calls: Some(vec![ToolCallSnapshot {
                id: "call_1".to_string(),
                name: "write_file".to_string(),
                arguments: r#"{"path": "test.rs"}"#.to_string(),
            }]),
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        log.append(&LogEntry::ToolResult {
            tool_call_id: "call_1".to_string(),
            tool_name: "write_file".to_string(),
            content: "文件已创建".to_string(),
            success: true,
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        // 重建消息
        let messages = log.rebuild_messages().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[2].role, "tool");
        assert!(messages[1].tool_calls.is_some());
    }

    /// 测试空日志文件
    #[test]
    fn test_replay_empty() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("nonexistent.log");
        let log = SessionLog::open(&log_path).unwrap();

        let entries = log.replay().unwrap();
        assert!(entries.is_empty());
    }

    /// 测试损坏行的容错
    #[test]
    fn test_replay_corrupted_line() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("corrupted.log");
        let log = SessionLog::open(&log_path).unwrap();

        // 写入正常日志
        log.append(&LogEntry::UserMessage {
            content: "正常消息".to_string(),
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        // 手动写入损坏的行
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .unwrap();
        writeln!(file, "this is not valid json").unwrap();

        // 再写入正常日志
        log.append(&LogEntry::UserMessage {
            content: "另一条正常消息".to_string(),
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();

        // 重放应跳过损坏的行
        let entries = log.replay().unwrap();
        assert_eq!(entries.len(), 2); // 跳过了损坏的行
    }

    /// 测试日志压缩
    #[test]
    fn test_compact_log() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("compact.log");
        let log = SessionLog::open(&log_path).unwrap();

        // 写入 60 条日志（超过压缩阈值 50）
        for i in 0..60 {
            log.append(&LogEntry::UserMessage {
                content: format!("消息 {}", i),
                timestamp: Utc::now().to_rfc3339(),
            })
            .unwrap();
        }

        // 压缩
        log.compact_log().unwrap();

        // 重放，应该有 1 条 Compaction + 30 条最近消息
        let entries = log.replay().unwrap();
        assert_eq!(entries.len(), 31); // 1 compaction + 30 recent
        assert!(matches!(entries[0], LogEntry::Compaction { .. }));
    }

    /// 测试 ToolCallSnapshot 与 ToolCall 的转换
    #[test]
    fn test_tool_call_snapshot_conversion() {
        let snapshot = ToolCallSnapshot {
            id: "call_123".to_string(),
            name: "read_file".to_string(),
            arguments: r#"{"path": "/test.rs"}"#.to_string(),
        };

        let tool_call: ToolCall = snapshot.into();
        assert_eq!(tool_call.id, "call_123");
        assert_eq!(tool_call.function.name, "read_file");
        assert_eq!(tool_call.call_type, "function");
    }
}
