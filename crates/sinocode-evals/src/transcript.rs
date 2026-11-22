// =============================================================================
// sinocode-evals - 转录（Transcript）
// =============================================================================
// AgentStreamEvent → 稳定的 TranscriptEvent 映射，支持 JSONL 写出/读回，
// 满足"离线重放"契约：从 JSONL 重建的转录必须能复算出完全一致的指标。
// =============================================================================

use crate::metrics::compute_metrics;
use serde::{Deserialize, Serialize};
use sinocode_core::agent::{AgentOutput, AgentStreamEvent};
use std::io::{BufRead, BufReader, Write};
use std::time::Instant;

/// 转录事件（稳定离线格式；新增变体只能追加，保证旧 JSONL 可读）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptEvent {
    /// 单调序号（从 0 开始）
    pub seq: u64,
    /// 相对运行开始的毫秒数
    pub elapsed_ms: u64,
    /// 事件负载
    #[serde(flatten)]
    pub kind: TranscriptEventKind,
}

/// 转录事件种类（从 AgentStreamEvent 投影而来，只保留评估需要的字段）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptEventKind {
    /// 一次推理开始
    InferenceStart {
        model: Option<String>,
        iteration: usize,
    },
    /// 流式正文片段
    Token { text: String },
    /// 一次推理完成（含 token 用量）
    InferenceComplete {
        has_tool_calls: bool,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
    },
    /// 工具调用开始
    ToolCall {
        call_id: String,
        tool_name: String,
        arguments: String,
    },
    /// 工具调用结束
    ToolResult {
        call_id: String,
        tool_name: String,
        success: bool,
        duration_ms: u64,
        error_message: Option<String>,
    },
    /// Agent 正常结束
    Done { output: String },
    /// Agent 报错结束
    Error { message: String },
    /// 评估器给出的最终评分（P0：None 表示 unscored，不可 coerced 为 0）。
    /// 事件化写入保证 JSONL 重放后指标一致。
    Evaluation { score: Option<f64>, success: bool },
}

impl TranscriptEventKind {
    /// 从 AgentStreamEvent 投影；评估不关心的事件变体返回 None
    pub fn from_agent_event(event: &AgentStreamEvent) -> Option<Self> {
        match event {
            AgentStreamEvent::InferenceStart {
                model_name,
                iteration,
                ..
            } => Some(Self::InferenceStart {
                model: model_name.clone(),
                iteration: *iteration,
            }),
            AgentStreamEvent::Token(text) => Some(Self::Token { text: text.clone() }),
            AgentStreamEvent::InferenceComplete {
                has_tool_calls,
                prompt_tokens,
                completion_tokens,
                ..
            } => Some(Self::InferenceComplete {
                has_tool_calls: *has_tool_calls,
                prompt_tokens: *prompt_tokens,
                completion_tokens: *completion_tokens,
            }),
            AgentStreamEvent::ToolCallStarted {
                call_id,
                tool_name,
                arguments,
            } => Some(Self::ToolCall {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                arguments: arguments.clone(),
            }),
            AgentStreamEvent::ToolCallFinished {
                call_id,
                tool_name,
                success,
                duration_ms,
                error_message,
                ..
            } => Some(Self::ToolResult {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                success: *success,
                duration_ms: *duration_ms,
                error_message: error_message.clone(),
            }),
            AgentStreamEvent::Done { output } => Some(Self::Done {
                output: match output {
                    AgentOutput::Text(text) => text.clone(),
                    AgentOutput::Error(message) => message.clone(),
                    other => format!("{other:?}"),
                },
            }),
            AgentStreamEvent::Error(message) => Some(Self::Error {
                message: message.clone(),
            }),
            _ => None,
        }
    }
}

/// 可序列化转录（JSONL 重放的载体）
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Transcript {
    pub events: Vec<TranscriptEvent>,
}

impl Transcript {
    /// 工具名调用序列（按发生顺序）
    pub fn tool_sequence(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|e| match &e.kind {
                TranscriptEventKind::ToolCall { tool_name, .. } => Some(tool_name.clone()),
                _ => None,
            })
            .collect()
    }

    /// 是否以 Error 结束（含未收到 Done 的情况由 runner 另行判定）
    pub fn terminal_error(&self) -> Option<&str> {
        match self.events.last().map(|e| &e.kind) {
            Some(TranscriptEventKind::Error { message }) => Some(message),
            _ => None,
        }
    }

    /// 是否以 Done 结束
    pub fn ended_done(&self) -> bool {
        matches!(
            self.events.last().map(|e| &e.kind),
            Some(TranscriptEventKind::Done { .. })
        )
    }

    /// 追加评估结论（event 化保证 JSONL 重放后评分类指标一致）。
    pub fn record_evaluation(&mut self, score: Option<f64>, success: bool) {
        let seq = self.events.len() as u64;
        let elapsed_ms = self.events.last().map(|e| e.elapsed_ms).unwrap_or(0);
        self.events.push(TranscriptEvent {
            seq,
            elapsed_ms,
            kind: TranscriptEventKind::Evaluation { score, success },
        });
    }

    /// 从转录事件复算指标（重放契约的核心）
    pub fn metrics(&self) -> crate::metrics::EvalMetrics {
        compute_metrics(self)
    }

    /// 写出为 JSONL（每事件一行）
    pub fn write_jsonl(&self, writer: &mut dyn Write) -> anyhow::Result<()> {
        for event in &self.events {
            serde_json::to_writer(&mut *writer, event)?;
            writeln!(writer)?;
        }
        Ok(())
    }

    /// 从 JSONL 读回
    pub fn from_jsonl(reader: &mut dyn std::io::Read) -> anyhow::Result<Self> {
        let buffered = BufReader::new(reader);
        let mut events = Vec::new();
        for (line_no, line) in buffered.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let event: TranscriptEvent = serde_json::from_str(&line)
                .map_err(|e| anyhow::anyhow!("JSONL 第 {} 行解析失败: {}", line_no + 1, e))?;
            events.push(event);
        }
        Ok(Self { events })
    }
}

/// 运行期转录记录器（带不可序列化的计时起点）
pub struct TranscriptRecorder {
    events: Vec<TranscriptEvent>,
    start: Instant,
}

impl Default for TranscriptRecorder {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            start: Instant::now(),
        }
    }
}

impl TranscriptRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一个 Agent 事件；不支持的变体被忽略
    pub fn record(&mut self, event: &AgentStreamEvent) {
        if let Some(kind) = TranscriptEventKind::from_agent_event(event) {
            self.events.push(TranscriptEvent {
                seq: self.events.len() as u64,
                elapsed_ms: self.start.elapsed().as_millis() as u64,
                kind,
            });
        }
    }

    /// 记录评估结论（runner 在断言求值后调用）。
    pub fn record_evaluation(&mut self, score: Option<f64>, success: bool) {
        self.events.push(TranscriptEvent {
            seq: self.events.len() as u64,
            elapsed_ms: self.start.elapsed().as_millis() as u64,
            kind: TranscriptEventKind::Evaluation { score, success },
        });
    }

    pub fn finish(self) -> Transcript {
        Transcript {
            events: self.events,
        }
    }
}
