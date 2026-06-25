// =============================================================================
// CnCoder Core - Append-only 会话日志
// =============================================================================
// 对标 Claude Code 的 append-only session storage
//
// 每条消息追加写入文件，不需要重写整个文件。
// 恢复时重放日志重建完整会话状态。
//
// 日志格式：每行一个 JSON 对象（JSONL 格式），方便追加写入和逐行解析。
// =============================================================================

use chrono::Utc;
use cncoder_models::types::{ChatMessage, FunctionCall, ToolCall};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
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
    UserMessage {
        content: String,
        timestamp: String,
    },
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
pub struct SessionLog {
    /// 日志文件路径
    path: PathBuf,
}

impl SessionLog {
    /// 创建或打开会话日志
    ///
    /// 如果日志文件不存在，会在首次追加写入时自动创建。
    /// 确保日志文件的父目录存在。
    pub fn open(path: &Path) -> Result<Self, String> {
        // 确保目录存在
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建日志目录失败: {}", e))?;
        }

        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    /// 追加一条日志条目
    ///
    /// 将条目序列化为 JSON 并追加到日志文件末尾。
    /// 每次追加后立即 flush，确保数据落盘。
    pub fn append(&self, entry: &LogEntry) -> Result<(), String> {
        let mut line = serde_json::to_string(entry)
            .map_err(|e| format!("序列化日志条目失败: {}", e))?;
        line.push('\n');

        // 追加写入
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("打开日志文件失败: {}", e))?;

        file.write_all(line.as_bytes())
            .map_err(|e| format!("写入日志失败: {}", e))?;

        file.flush()
            .map_err(|e| format!("刷新日志失败: {}", e))?;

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

        let content = std::fs::read_to_string(&self.path)
            .map_err(|e| format!("读取日志文件失败: {}", e))?;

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
                    messages.push(ChatMessage::system(format!(
                        "[上下文压缩摘要] {}",
                        summary
                    )));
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
    pub fn compact_log(&self) -> Result<(), String> {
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
        let content: String = compacted
            .iter()
            .filter_map(|e| serde_json::to_string(e).ok())
            .map(|s| s + "\n")
            .collect();

        // 使用临时文件 + rename 实现原子写入
        let temp_path = self.path.with_extension("compact_tmp");
        std::fs::write(&temp_path, &content)
            .map_err(|e| format!("写入压缩日志失败: {}", e))?;

        // std::fs::rename 在 Unix 上是原子操作且覆盖目标；
        // 在 Windows 上使用 MoveFileExW + MOVEFILE_REPLACE_EXISTING，也会覆盖目标。
        // 不需要预先删除目标文件，否则删除成功但 rename 失败时会丢失数据。
        std::fs::rename(&temp_path, &self.path)
            .map_err(|e| {
                let _ = std::fs::remove_file(&temp_path);
                format!("重命名压缩日志失败: {}", e)
            })?;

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
        }).unwrap();

        log.append(&LogEntry::UserMessage {
            content: "你好".to_string(),
            timestamp: Utc::now().to_rfc3339(),
        }).unwrap();

        log.append(&LogEntry::AssistantMessage {
            content: "你好！".to_string(),
            tool_calls: None,
            timestamp: Utc::now().to_rfc3339(),
        }).unwrap();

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
        }).unwrap();

        log.append(&LogEntry::AssistantMessage {
            content: "好的".to_string(),
            tool_calls: Some(vec![ToolCallSnapshot {
                id: "call_1".to_string(),
                name: "write_file".to_string(),
                arguments: r#"{"path": "test.rs"}"#.to_string(),
            }]),
            timestamp: Utc::now().to_rfc3339(),
        }).unwrap();

        log.append(&LogEntry::ToolResult {
            tool_call_id: "call_1".to_string(),
            tool_name: "write_file".to_string(),
            content: "文件已创建".to_string(),
            success: true,
            timestamp: Utc::now().to_rfc3339(),
        }).unwrap();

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
        }).unwrap();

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
        }).unwrap();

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
            }).unwrap();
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
