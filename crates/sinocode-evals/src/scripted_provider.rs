// =============================================================================
// sinocode-evals - 脚本化 ModelProvider（确定性、零网络）
// =============================================================================
// 按 EvalCase.turns 逐轮返回预置响应：
// - 主路径实现 chat_stream（AgentLoop 推理走流式），用 futures::stream::iter
//   产出 content delta、tool_call delta 与末块 usage/finish_reason；
// - chat 作为非流式回退同样实现（返回等价 ChatResponse）；
// - 轮次耗尽后再被请求返回明确的 ModelError（"脚本轮次耗尽"），绝不 panic；
// - 参数 JSON 中的 ${WORKDIR} 在构造时替换为临时工作目录绝对路径。
// =============================================================================

use async_trait::async_trait;
use futures::stream;
use sinocode_models::error::{ModelError, ModelResult};
use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
use sinocode_models::types::{
    ChatMessage, ChatRequest, ChatResponse, ChatStreamChunk, Choice, DeltaMessage, FunctionCall,
    StreamChoice, ToolCall, ToolCallDelta, Usage,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::case::ScriptedTurn;

/// 脚本化 provider：按顺序消费预置轮次
pub struct ScriptedProvider {
    config: ProviderConfig,
    turns: Mutex<VecDeque<ScriptedTurn>>,
    /// 已服务的推理轮数（诊断用）
    calls: AtomicUsize,
}

impl ScriptedProvider {
    /// workdir 用于替换脚本参数中的 ${WORKDIR} 占位符
    pub fn new(workdir: &std::path::Path, turns: Vec<ScriptedTurn>) -> Self {
        let mut config = ProviderConfig::openai("eval-scripted-key");
        config.supports_tools = true;
        config.default_model = "scripted-model".to_string();
        config.available_models = vec!["scripted-model".to_string()];

        let workdir_str = workdir.to_string_lossy().replace('\\', "/");
        let turns = turns
            .into_iter()
            .map(|t| ScriptedTurn {
                text: t.text.replace("${WORKDIR}", &workdir_str),
                tool_calls: t
                    .tool_calls
                    .into_iter()
                    .map(|tc| crate::case::ScriptedToolCall {
                        id: tc.id,
                        name: tc.name,
                        arguments: substitute_workdir(tc.arguments, &workdir_str),
                    })
                    .collect(),
                prompt_tokens: t.prompt_tokens,
                completion_tokens: t.completion_tokens,
            })
            .collect();

        Self {
            config,
            turns: Mutex::new(turns),
            calls: AtomicUsize::new(0),
        }
    }

    /// 已服务的推理轮数
    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn next_turn(&self) -> ModelResult<ScriptedTurn> {
        let mut guard = self
            .turns
            .lock()
            .map_err(|e| ModelError::ApiError(format!("scripted provider 锁中毒: {}", e)))?;
        match guard.pop_front() {
            Some(turn) => {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(turn)
            }
            None => Err(ModelError::ApiError(format!(
                "脚本轮次耗尽：ScriptedProvider 只预置了 {} 轮响应，但 Agent 请求了第 {} 轮",
                self.calls.load(Ordering::SeqCst),
                self.calls.load(Ordering::SeqCst) + 1
            ))),
        }
    }
}

/// 递归替换 JSON 字符串值中的 ${WORKDIR}
fn substitute_workdir(value: serde_json::Value, workdir: &str) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(s.replace("${WORKDIR}", workdir)),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .into_iter()
                .map(|v| substitute_workdir(v, workdir))
                .collect(),
        ),
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, substitute_workdir(v, workdir)))
                .collect(),
        ),
        other => other,
    }
}

#[async_trait]
impl ModelProvider for ScriptedProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        let turn = self.next_turn()?;
        let tool_calls: Vec<ToolCall> = turn
            .tool_calls
            .iter()
            .map(|tc| ToolCall {
                id: tc.id.clone(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: tc.name.clone(),
                    arguments: tc.arguments.to_string(),
                },
            })
            .collect();
        let message = if tool_calls.is_empty() {
            ChatMessage::assistant(&turn.text)
        } else {
            ChatMessage::assistant_with_tools(&turn.text, tool_calls)
        };
        let finish_reason = if turn.tool_calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        };
        Ok(ChatResponse {
            capture: Default::default(),
            id: format!("scripted-{}", self.call_count()),
            model: self.config.default_model.clone(),
            choices: vec![Choice {
                index: 0,
                message,
                finish_reason: finish_reason.to_string(),
            }],
            usage: Usage {
                cache_fields_reported: true,
                prompt_tokens: turn.prompt_tokens,
                completion_tokens: turn.completion_tokens,
                total_tokens: turn.prompt_tokens + turn.completion_tokens,
                ..Default::default()
            },
            thinking: None,
        })
    }

    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let turn = self.next_turn()?;
        let model = self.config.default_model.clone();
        let call_id = self.call_count();
        let mut chunks: Vec<ModelResult<ChatStreamChunk>> = Vec::new();

        // 1) 正文增量（有正文时）
        if !turn.text.is_empty() {
            chunks.push(Ok(ChatStreamChunk {
                capture_warnings: Vec::new(),
                capture_logprob_mode: None,
                prompt_token_ids: None,
                completion_token_ids: None,
                per_token_logps: None,
                id: format!("scripted-chunk-{call_id}"),
                model: model.clone(),
                choices: vec![StreamChoice {
                    index: 0,
                    delta: DeltaMessage {
                        content: Some(turn.text.clone()),
                        tool_calls: None,
                        thinking: None,
                        reasoning_content: None,
                    },
                    finish_reason: None,
                }],
                usage: None,
                thinking_signature: None,
            }));
        }

        // 2) 工具调用增量（每个工具调用一块）
        for (i, tc) in turn.tool_calls.iter().enumerate() {
            chunks.push(Ok(ChatStreamChunk {
                capture_warnings: Vec::new(),
                capture_logprob_mode: None,
                prompt_token_ids: None,
                completion_token_ids: None,
                per_token_logps: None,
                id: format!("scripted-chunk-{call_id}"),
                model: model.clone(),
                choices: vec![StreamChoice {
                    index: 0,
                    delta: DeltaMessage {
                        content: None,
                        tool_calls: Some(vec![ToolCallDelta {
                            index: i as u32,
                            id: Some(tc.id.clone()),
                            name: Some(tc.name.clone()),
                            arguments: Some(tc.arguments.to_string()),
                        }]),
                        thinking: None,
                        reasoning_content: None,
                    },
                    finish_reason: None,
                }],
                usage: None,
                thinking_signature: None,
            }));
        }

        // 3) 末块：usage + finish_reason
        let finish_reason = if turn.tool_calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        };
        chunks.push(Ok(ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: format!("scripted-chunk-{call_id}"),
            model,
            choices: vec![StreamChoice {
                index: 0,
                delta: DeltaMessage {
                    content: None,
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: Some(finish_reason.to_string()),
            }],
            usage: Some(Usage {
                cache_fields_reported: true,
                prompt_tokens: turn.prompt_tokens,
                completion_tokens: turn.completion_tokens,
                total_tokens: turn.prompt_tokens + turn.completion_tokens,
                ..Default::default()
            }),
            thinking_signature: None,
        }));

        Ok(Box::new(stream::iter(chunks)))
    }

    fn provider_type(&self) -> ProviderType {
        self.config.provider_type.clone()
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}
