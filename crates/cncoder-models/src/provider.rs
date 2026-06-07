// =============================================================================
// CnCoder Models - 模型提供商抽象层
// =============================================================================
// 定义统一的模型提供商接口和具体实现。
//
// 核心 trait: ModelProvider
// 实现:
//   - OpenAiProvider: OpenAI API (GPT-5, GPT-5.4, o4, o4-mini)
//   - AnthropicProvider: Anthropic API (Claude 4 Opus/Sonnet/Haiku)
//   - LocalProvider (Phase 1): 本地模型 (Ollama, LM Studio)
// =============================================================================

use crate::error::{ModelError, ModelResult};
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// =============================================================================
// 模型提供商类型
// =============================================================================

/// 支持的模型提供商类型
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderType {
    /// OpenAI API
    OpenAI,
    /// Anthropic API
    Anthropic,
    /// 本地 Ollama
    Ollama,
    /// 本地 LM Studio
    LMStudio,
    /// DeepSeek API
    DeepSeek,
    /// 通义千问 API
    Qwen,
    /// 智谱 GLM API
    ZhipuGLM,
    /// 自定义兼容 OpenAI 格式的 API
    Custom(String),
}

// =============================================================================
// 模型提供商配置
// =============================================================================

/// 模型提供商配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// 提供商类型
    pub provider_type: ProviderType,

    /// API 基础 URL
    pub base_url: String,

    /// API Key
    pub api_key: Option<String>,

    /// 默认模型名称
    pub default_model: String,

    /// 可用模型列表
    pub available_models: Vec<String>,

    /// 最大上下文窗口
    pub max_context_window: usize,

    /// 最大输出 Token
    pub max_output_tokens: u32,

    /// 是否支持工具调用
    pub supports_tools: bool,

    /// 是否支持图像输入
    pub supports_images: bool,

    /// 是否支持 Prompt Caching
    pub supports_prompt_caching: bool,

    /// 是否支持 Extended Thinking（扩展思考）
    pub supports_extended_thinking: bool,

    /// 额外配置（HTTP headers、自定义参数等）
    pub extra: HashMap<String, String>,
}

impl ProviderConfig {
    /// 创建 OpenAI 配置
    pub fn openai(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::OpenAI,
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: Some(api_key.into()),
            default_model: "gpt-5".to_string(),
            available_models: vec![
                "gpt-5".to_string(),
                "gpt-5-mini".to_string(),
                "gpt-5.4".to_string(),
                "o4".to_string(),
                "o4-mini".to_string(),
            ],
            max_context_window: 200_000,
            max_output_tokens: 16_384,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: true,
            supports_extended_thinking: false,
            extra: HashMap::new(),
        }
    }

    /// 创建 Anthropic 配置
    pub fn anthropic(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Anthropic,
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: Some(api_key.into()),
            default_model: "claude-sonnet-4-20250514".to_string(),
            available_models: vec![
                "claude-opus-4-20250514".to_string(),
                "claude-sonnet-4-20250514".to_string(),
                "claude-haiku-4-20250514".to_string(),
            ],
            max_context_window: 200_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: true,
            supports_extended_thinking: true,
            extra: HashMap::new(),
        }
    }

    /// 创建 Ollama 本地配置
    pub fn ollama(model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            provider_type: ProviderType::Ollama,
            base_url: "http://localhost:11434/v1".to_string(),
            api_key: None,
            default_model: model.clone(),
            available_models: vec![model],
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: false,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
        }
    }
}

// =============================================================================
// 模型提供商 Trait
// =============================================================================

/// 模型提供商抽象接口
///
/// 所有模型提供商必须实现此 trait，提供统一的推理接口。
/// 上层 Agent Loop 通过此接口与模型交互，无需关心具体提供商。
///
/// # 实现指南
/// - `chat`: 非流式推理，返回完整响应
/// - `chat_stream`: 流式推理，返回 Stream
/// - 辅助方法提供能力查询
#[async_trait]
pub trait ModelProvider: Send + Sync {
    /// 非流式聊天推理
    ///
    /// 发送请求并等待完整响应。适用于需要完整输出的场景。
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse>;

    /// 流式聊天推理
    ///
    /// 返回 SSE 流式响应，适用于需要实时展示输出的场景。
    /// 默认实现返回不支持错误，子类可覆盖。
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        Err(ModelError::UnsupportedFeature("流式输出".to_string()))
    }

    /// 获取提供商类型
    fn provider_type(&self) -> ProviderType;

    /// 获取配置
    fn config(&self) -> &ProviderConfig;

    /// 是否支持工具调用
    fn supports_tools(&self) -> bool {
        self.config().supports_tools
    }

    /// 是否支持图像输入
    fn supports_images(&self) -> bool {
        self.config().supports_images
    }

    /// 是否支持扩展思考
    fn supports_extended_thinking(&self) -> bool {
        self.config().supports_extended_thinking
    }

    /// 获取上下文窗口大小
    fn context_window(&self) -> usize {
        self.config().max_context_window
    }

    /// 获取最大输出 Token
    fn max_output_tokens(&self) -> u32 {
        self.config().max_output_tokens
    }

    /// 获取默认模型名称
    fn default_model(&self) -> &str {
        &self.config().default_model
    }

    /// 检查模型是否可用
    fn is_model_available(&self, model: &str) -> bool {
        self.config().available_models.contains(&model.to_string())
    }
}

// =============================================================================
// OpenAI 提供商实现
// =============================================================================

/// OpenAI API 提供商
///
/// 支持 OpenAI 的 Chat Completions API 和 Responses API。
/// 使用 reqwest 作为 HTTP 客户端，支持流式和非流式输出。
pub struct OpenAiProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,
}

impl OpenAiProvider {
    /// 创建新的 OpenAI 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        let api_key = config
            .api_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("OpenAI API Key 未配置".to_string()))?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Authorization",
            format!("Bearer {}", api_key)
                .parse()
                .map_err(|e| ModelError::ApiError(format!("无效的 API Key 格式: {}", e)))?,
        );
        headers.insert("Content-Type", "application/json".parse().unwrap());

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self { config, client })
    }
}

#[async_trait]
impl ModelProvider for OpenAiProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let url = format!("{}/chat/completions", self.config.base_url);

        // 构建请求体
        let body = serde_json::json!({
            "model": request.model,
            "messages": request.messages,
            "tools": request.tools,
            "tool_choice": request.tool_choice,
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
            "stream": false,
        });

        tracing::debug!("OpenAI API 请求: {} ({} 条消息)", request.model, request.messages.len());

        let response = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(ModelError::HttpError)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(ModelError::ApiError(format!(
                "OpenAI API 返回错误 ({}): {}",
                status, error_text
            )));
        }

        let chat_response: ChatResponse = response.json().await.map_err(ModelError::HttpError)?;
        Ok(chat_response)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let url = format!("{}/chat/completions", self.config.base_url);

        let mut stream_request = request;
        stream_request.stream = Some(true);

        let response = self
            .client
            .post(&url)
            .json(&stream_request)
            .send()
            .await
            .map_err(ModelError::HttpError)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(ModelError::ApiError(format!(
                "OpenAI 流式 API 返回错误 ({}): {}",
                status, error_text
            )));
        }

        // 将响应流转换为 ChatStreamChunk 流
        use futures::StreamExt;
        let stream = response
            .bytes_stream()
            .map(|result| match result {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    // 解析 SSE 格式
                    for line in text.lines() {
                        if let Some(data) = line.strip_prefix("data: ") {
                            if data == "[DONE]" {
                                continue;
                            }
                            if let Ok(chunk) = serde_json::from_str::<ChatStreamChunk>(data) {
                                return Ok(chunk);
                            }
                        }
                    }
                    Err(ModelError::StreamError("无法解析流式响应".to_string()))
                }
                Err(e) => Err(ModelError::HttpError(e)),
            })
            .boxed();

        Ok(Box::new(stream))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

// =============================================================================
// Anthropic 提供商实现
// =============================================================================

/// Anthropic API 提供商
///
/// 支持 Anthropic 的 Messages API。
/// 注意：Anthropic API 的请求格式与 OpenAI 略有不同，需要适配。
pub struct AnthropicProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,
}

impl AnthropicProvider {
    /// 创建新的 Anthropic 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        let api_key = config
            .api_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("Anthropic API Key 未配置".to_string()))?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-api-key",
            api_key
                .parse()
                .map_err(|e| ModelError::ApiError(format!("无效的 API Key 格式: {}", e)))?,
        );
        headers.insert("anthropic-version", "2023-06-01".parse().unwrap());
        headers.insert("Content-Type", "application/json".parse().unwrap());

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self { config, client })
    }

    /// 将 OpenAI 格式的工具定义转换为 Anthropic 格式
    fn convert_tools(tools: &[ToolDefinition]) -> Vec<serde_json::Value> {
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.function.name,
                    "description": t.function.description,
                    "input_schema": t.function.parameters,
                })
            })
            .collect()
    }
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let url = format!("{}/messages", self.config.base_url);

        // 提取 system 消息
        let system_messages: Vec<String> = request
            .messages
            .iter()
            .filter(|m| m.role == "system")
            .map(|m| m.content.clone())
            .collect();

        let system_prompt = if system_messages.is_empty() {
            None
        } else {
            Some(system_messages.join("\n\n"))
        };

        // 提取非 system 消息
        let messages: Vec<serde_json::Value> = request
            .messages
            .iter()
            .filter(|m| m.role != "system")
            .map(|m| {
                let mut msg = serde_json::json!({
                    "role": m.role,
                    "content": m.content,
                });
                if let Some(ref tool_calls) = m.tool_calls {
                    msg["content"] = serde_json::json!(
                        tool_calls.iter().map(|tc| serde_json::json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.function.name,
                            "input": serde_json::from_str::<serde_json::Value>(&tc.function.arguments).unwrap_or_default(),
                        })).collect::<Vec<_>>()
                    );
                }
                msg
            })
            .collect();

        // 构建 Anthropic 请求体
        let mut body = serde_json::json!({
            "model": request.model,
            "max_tokens": request.max_tokens.unwrap_or(4096),
            "messages": messages,
        });

        if let Some(system) = system_prompt {
            body["system"] = serde_json::json!(system);
        }

        if let Some(ref tools) = request.tools {
            body["tools"] = serde_json::json!(Self::convert_tools(tools));
        }

        if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(temperature);
        }

        // 如果启用了扩展思考，添加 thinking 参数
        if let Some(ref thinking_config) = request.extended_thinking {
            if thinking_config.enabled {
                let budget = thinking_config.budget_tokens
                    .unwrap_or_else(|| crate::types::ExtendedThinkingConfig::default_budget_for_level(&thinking_config.effort_level));
                body["thinking"] = serde_json::json!({
                    "type": "enabled",
                    "budget_tokens": budget,
                });
            }
        }

        tracing::debug!("Anthropic API 请求: {} ({} 条消息)", request.model, request.messages.len());

        let response = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(ModelError::HttpError)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(ModelError::ApiError(format!(
                "Anthropic API 返回错误 ({}): {}",
                status, error_text
            )));
        }

        // 解析 Anthropic 响应并转换为统一格式
        let anthropic_response: serde_json::Value =
            response.json().await.map_err(ModelError::HttpError)?;

        // 提取思考内容（如果存在 thinking 块）
        let thinking_block = anthropic_response["content"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|block| {
                    if block["type"] == "thinking" {
                        Some(crate::types::ThinkingBlock {
                            thinking: block["thinking"].as_str().unwrap_or("").to_string(),
                            token_count: None,
                        })
                    } else {
                        None
                    }
                })
            });

        let content = anthropic_response["content"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|block| {
                    if block["type"] == "text" {
                        block["text"].as_str().map(|s| s.to_string())
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default();

        let usage = anthropic_response["usage"].clone();
        let response_id = anthropic_response["id"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();

        Ok(ChatResponse {
            id: response_id,
            model: request.model,
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant(content),
                finish_reason: anthropic_response["stop_reason"]
                    .as_str()
                    .unwrap_or("stop")
                    .to_string(),
            }],
            usage: Usage {
                prompt_tokens: usage["input_tokens"].as_u64().unwrap_or(0) as u32,
                completion_tokens: usage["output_tokens"].as_u64().unwrap_or(0) as u32,
                total_tokens: (usage["input_tokens"].as_u64().unwrap_or(0)
                    + usage["output_tokens"].as_u64().unwrap_or(0))
                    as u32,
            },
            thinking: thinking_block,
        })
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Anthropic
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_provider_config_openai() {
        let config = ProviderConfig::openai("test-key");
        assert_eq!(config.provider_type, ProviderType::OpenAI);
        assert_eq!(config.default_model, "gpt-5");
        assert!(config.supports_tools);
    }

    #[test]
    fn test_provider_config_anthropic() {
        let config = ProviderConfig::anthropic("test-key");
        assert_eq!(config.provider_type, ProviderType::Anthropic);
        assert_eq!(config.default_model, "claude-sonnet-4-20250514");
    }

    #[test]
    fn test_provider_config_ollama() {
        let config = ProviderConfig::ollama("llama3");
        assert_eq!(config.provider_type, ProviderType::Ollama);
        assert_eq!(config.base_url, "http://localhost:11434/v1");
        assert!(!config.supports_tools);
    }
}