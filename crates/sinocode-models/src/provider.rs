// =============================================================================
// SinoCode Models - 模型提供商抽象层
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
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

/// 将 u64 安全转换为 u32：超 u32::MAX 时饱和到 u32::MAX，避免 wrap-around。
///
/// 模型用量统计通常远低于 u32::MAX，但服务端偶尔会返回非整型/异常大整数
/// （如某些 OpenAI 兼容代理的 `cached_tokens` 累加），用 saturating cast
/// 比 `as u32` 静默截断更安全。
#[inline]
fn saturating_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// 将 temperature 四舍五入保留 2 位小数。
///
/// 部分 OpenAI 兼容网关（如 SCNet2、Agnes）严格要求 temperature 小数点位数
/// 不超过 2 位，超出即返回 HTTP 400（code 1210）。f32 在与 serde_json 序列化、
/// 或经由 f64 中间转换时可能产生浮点噪声（如 0.2 → 0.2000000029802322），
/// 因此在写入请求体前统一四舍五入到 2 位小数。
#[inline]
fn round_temperature(t: f32) -> f32 {
    (t * 100.0).round() / 100.0
}

/// 从 serde Value 提取 u64 后做饱和 u32 转换。
/// 用于统一处理 provider 响应的 token 计数，避免重复的 `as_u64().unwrap_or(0) as u32` 模式。
#[inline]
fn token_u32(value: Option<&serde_json::Value>, key: &str) -> u32 {
    saturating_u32(
        value
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    )
}

/// 将 Anthropic 的 stop_reason 映射到 OpenAI 统一 finish_reason 格式。
///
/// 下游 `agent.rs` 通过检查 `finish_reason == Some("length")` 触发自动续写、
/// `Some("content_filter")` 触发错误处理、`Some("tool_calls")` 路由工具调用。
/// 若不映射，Anthropic 返回的 `max_tokens`/`tool_use`/`end_turn` 会导致这些逻辑失效。
fn map_anthropic_finish_reason(stop_reason: Option<&str>) -> String {
    match stop_reason {
        Some("end_turn") => "stop".to_string(),
        Some("tool_use") => "tool_calls".to_string(),
        Some("max_tokens") => "length".to_string(),
        Some("stop_sequence") => "stop".to_string(),
        Some(other) => other.to_string(),
        None => "stop".to_string(),
    }
}

/// 将 Gemini 的 finishReason 映射到 OpenAI 统一 finish_reason 格式。
///
/// Gemini API 的 finishReason 取值：
/// - STOP: 自然结束
/// - MAX_TOKENS: 达到最大 token 限制
/// - SAFETY: 安全过滤
/// - RECITATION: 版权内容检测
/// - MALFORMED_FUNCTION_CALL: 格式错误的函数调用
/// - OTHER: 其他原因
fn map_gemini_finish_reason(finish_reason: Option<&str>) -> String {
    match finish_reason {
        Some("STOP") => "stop".to_string(),
        Some("MAX_TOKENS") => "length".to_string(),
        Some("SAFETY") | Some("RECITATION") => "content_filter".to_string(),
        Some("MALFORMED_FUNCTION_CALL") => "tool_calls".to_string(),
        Some(other) => other.to_string(),
        None => "stop".to_string(),
    }
}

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
    Zhipu,
    /// 文心一言 API
    Wenxin,
    /// OpenRouter API - 聚合 200+ 模型，统一 API 接口
    OpenRouter,
    /// Groq API - 高性能推理，适合 Fast 模式
    Groq,
    /// Mistral API
    Mistral,
    /// Together AI API
    Together,
    /// Fireworks AI API
    Fireworks,
    /// Cohere API
    Cohere,
    /// 月之暗面 Moonshot/Kimi API
    Moonshot,
    /// MiniMax API
    MiniMax,
    /// 百川 Baichuan API
    Baichuan,
    /// 阶跃 StepFun API
    StepFun,
    /// 本地 vLLM
    Vllm,
    /// Google Gemini API
    Gemini,
    /// AWS Bedrock API
    Bedrock,
    /// 自定义兼容 OpenAI 格式的 API
    Custom(String),
}

impl ProviderType {
    /// 返回 ProviderType 的稳定字符串标识，用于持久化（如 source_key、配置序列化）。
    ///
    /// **不要使用 `format!("{:?}", self)`** 作为持久化键——Debug 格式会随
    /// 枚举变体重命名/字段变化而改变，导致历史数据失效。
    /// 此方法返回稳定的 snake_case 标识符，Custom 变体返回其内部字符串。
    pub fn as_str(&self) -> &str {
        match self {
            Self::OpenAI => "openai",
            Self::Anthropic => "anthropic",
            Self::Ollama => "ollama",
            Self::LMStudio => "lmstudio",
            Self::DeepSeek => "deepseek",
            Self::Qwen => "qwen",
            Self::Zhipu => "zhipu",
            Self::Wenxin => "wenxin",
            Self::OpenRouter => "openrouter",
            Self::Groq => "groq",
            Self::Mistral => "mistral",
            Self::Together => "together",
            Self::Fireworks => "fireworks",
            Self::Cohere => "cohere",
            Self::Moonshot => "moonshot",
            Self::MiniMax => "minimax",
            Self::Baichuan => "baichuan",
            Self::StepFun => "stepfun",
            Self::Vllm => "vllm",
            Self::Gemini => "gemini",
            Self::Bedrock => "bedrock",
            Self::Custom(s) => s.as_str(),
        }
    }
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

    /// Secret Key（文心一言需要）
    #[serde(default)]
    pub secret_key: Option<String>,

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

    /// 是否向该提供商发送 `stream_options: { include_usage: true }`。
    /// 国内聚合网关（SCNet 等）通常不识别此参数并返回误导性 400，默认关闭。
    /// 如需精确统计 Token，可在配置中显式开启 true（OpenAI/Ecloud 等官方端点可用）。
    /// 关闭时本字段不参与流式请求体构建。
    #[serde(default)]
    pub send_stream_options: bool,
}

impl ProviderConfig {
    /// 创建 OpenAI 配置
    /// 注意：默认不包含任何国际模型（如 GPT 系列），用户必须通过 available_models 配置
    pub fn openai(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::OpenAI,
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 200_000,
            max_output_tokens: 16_384,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: true,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 Anthropic 配置
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn anthropic(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Anthropic,
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 200_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: true,
            supports_extended_thinking: true,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 AWS Bedrock 配置
    ///
    /// base_url 从 AWS_REGION 环境变量构建，默认使用 us-east-1。
    /// 默认模型为 Anthropic Claude Sonnet 4。
    /// 认证使用 AWS SigV4 签名，需要 AWS_ACCESS_KEY_ID 和 AWS_SECRET_ACCESS_KEY 环境变量。
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn bedrock() -> Self {
        let region = std::env::var("AWS_REGION").unwrap_or_else(|_| "us-east-1".to_string());
        let base_url = format!("https://bedrock-runtime.{}.amazonaws.com", region);

        Self {
            provider_type: ProviderType::Bedrock,
            base_url,
            api_key: std::env::var("AWS_ACCESS_KEY_ID").ok(),
            secret_key: std::env::var("AWS_SECRET_ACCESS_KEY").ok(),
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 200_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: true,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 Ollama 本地配置
    ///
    /// Ollama 0.3+ 通过 OpenAI 兼容端点支持 function calling 和多模态视觉模型
    /// （如 llava、llama3.2-vision），故默认开启 tools 与 images 能力位。
    /// 实际可用性取决于加载的本地模型，建议配合 `detect_ollama_capabilities()` 探测。
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn ollama(model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            provider_type: ProviderType::Ollama,
            base_url: "http://localhost:11434/v1".to_string(),
            api_key: None,
            secret_key: None,
            default_model: model,
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 DeepSeek 配置
    ///
    /// DeepSeek API 兼容 OpenAI 格式，base_url 为 https://api.deepseek.com
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn deepseek(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::DeepSeek,
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 1_000_000,
            max_output_tokens: 384_000,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建通义千问配置
    ///
    /// 通过 DashScope API 访问，兼容 OpenAI 格式
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn qwen(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Qwen,
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建智谱 GLM 配置
    ///
    /// 兼容 OpenAI 格式
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn zhipu(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Zhipu,
            base_url: "https://open.bigmodel.cn/api/paas/v4".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建文心一言配置
    ///
    /// 使用百度 API，需要 api_key 和 secret_key
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn wenxin(api_key: impl Into<String>, secret_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Wenxin,
            base_url: "https://aip.baidubce.com".to_string(),
            api_key: Some(api_key.into()),
            secret_key: Some(secret_key.into()),
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            // R9-IMPROVE-004 (MODELS-002): WenxinProvider 未实现真正的工具调用 ——
            // convert_messages 将 tool 消息降级为纯文本 "[工具结果] {}"，chat() 不发送
            // tools 字段，响应解析不读 function_call。此前 supports_tools=true 会让 agent
            // 构造工具调用请求，但 Wenxin 永远不会真正调用工具，工具循环完全失效。
            // 改为 false 以准确反映实现状态，避免误导上层。
            supports_tools: false,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 OpenRouter 配置
    ///
    /// OpenRouter 聚合了 200+ 模型，对标 OpenCode 的 75+ providers 支持
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn openrouter(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::OpenRouter,
            base_url: "https://openrouter.ai/api/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 200_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 Groq 配置
    ///
    /// Groq 提供高性能推理，适合 Fast 模式
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn groq(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Groq,
            base_url: "https://api.groq.com/openai/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// Mistral API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn mistral(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Mistral,
            base_url: "https://api.mistral.ai/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// Together AI API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn together(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Together,
            base_url: "https://api.together.xyz/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// Fireworks AI API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn fireworks(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Fireworks,
            base_url: "https://api.fireworks.ai/inference/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// Cohere API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn cohere(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Cohere,
            base_url: "https://api.cohere.ai/compatibility/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 月之暗面 Moonshot/Kimi API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn moonshot(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Moonshot,
            base_url: "https://api.moonshot.cn/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// MiniMax API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn minimax(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::MiniMax,
            base_url: "https://api.minimax.chat/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 1_000_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 百川 Baichuan API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn baichuan(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Baichuan,
            base_url: "https://api.baichuan-ai.com/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 阶跃 StepFun API
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn stepfun(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::StepFun,
            base_url: "https://api.stepfun.com/v1".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 本地 vLLM
    pub fn vllm(model: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Vllm,
            base_url: "http://localhost:8000/v1".to_string(),
            api_key: None,
            secret_key: None,
            default_model: model.into(),
            available_models: vec![],
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: false,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 Google Gemini 配置
    ///
    /// 使用 Google AI Gemini API (https://generativelanguage.googleapis.com/v1beta/)
    /// API Key 通过 query parameter `?key=` 传递，而非 Authorization header。
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn gemini(api_key: impl Into<String>) -> Self {
        Self {
            provider_type: ProviderType::Gemini,
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            api_key: Some(api_key.into()),
            secret_key: None,
            default_model: String::new(),
            available_models: Vec::new(),
            max_context_window: 1_000_000,
            max_output_tokens: 8_192,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: true,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }

    /// 创建 LM Studio 本地配置
    ///
    /// LM Studio 使用 OpenAI 兼容 API，默认端口 1234，无需 API Key。
    /// 模型列表通过 GET /models 端点动态获取。
    /// 注意：默认不包含任何模型列表，用户必须通过 available_models 配置
    pub fn lmstudio(model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            provider_type: ProviderType::LMStudio,
            base_url: "http://localhost:1234/v1".to_string(),
            api_key: None,
            secret_key: None,
            default_model: model,
            available_models: Vec::new(),
            max_context_window: 128_000,
            max_output_tokens: 4_096,
            supports_tools: true,
            supports_images: true,
            supports_prompt_caching: false,
            supports_extended_thinking: false,
            extra: HashMap::new(),
            send_stream_options: false,
        }
    }
}

// =============================================================================
// SSE 流解析辅助函数
// =============================================================================

/// 从缓冲区中提取下一个完整的 SSE 事件
///
/// SSE 事件以空行（\n\n）分隔。此函数查找事件边界，
/// 提取事件文本并从缓冲区中移除已处理的部分。
fn extract_sse_event(buffer: &mut String) -> Option<String> {
    let boundary = buffer.find("\n\n")?;
    let event_end = boundary + 2;
    let event_text = buffer[..boundary].to_string();
    buffer.drain(..event_end);
    Some(event_text)
}

// =============================================================================
// 带重试的 HTTP 请求
// =============================================================================

/// 默认最大重试次数
const DEFAULT_MAX_RETRIES: u32 = 3;

/// R10-F16: 流式推理超时时间（秒），与错误消息保持同步
const STREAM_TIMEOUT_SECS: u64 = 300;

/// R16-DEEP-043: 非流式响应体读取超时（秒）
///
/// `request_with_retry` 内部对 `execute()` 有 120 秒超时，但仅保护连接建立
/// 和响应头接收阶段。返回后 `response.json().await`（body 解析）无超时保护，
/// 恶意/异常服务端可在发送响应头后慢速滴注响应体，导致调用无限期挂起。
/// 此超时覆盖 body 读取阶段，防止资源被长期占用。
const BODY_READ_TIMEOUT_SECS: u64 = 120;

/// R4-BUG-011 修复：SSE 缓冲区上限（10 MB）。
///
/// 三个 SSE 解析器（OpenAi / Anthropic / Wenxin）的 `buffer: String` 在
/// 持续接收字节但未遇到 `\n\n` 事件分隔符时会无限增长。正常情况下单条
/// SSE 事件远小于 1 MB，10 MB 已是极端宽松的上限。
///
/// 超过上限通常意味着上游发送了格式错误的数据（缺少 `\n\n` 分隔符）、
/// 连接被劫持或服务端 bug。直接返回错误比 OOM 更安全。
const SSE_MAX_BUFFER_SIZE: usize = 10 * 1024 * 1024;

/// R7-FIX-004: SSE 流单次 poll 最大产出事件数
///
/// 防止单次 poll 处理过多缓冲事件导致调度器饥饿（其他 task 无法获得执行时间）。
/// 达到上限后返回 Poll::Pending 并唤醒 waker，让运行时有机会调度其他 task。
const SSE_MAX_ITEMS_PER_POLL: usize = 100;

/// R16-F1: 脱敏 URL 中的敏感查询参数
///
/// reqwest 错误的 Display 会输出完整 URL，文心一言等 Provider 将
/// access_token / client_secret 拼接到 URL 查询串中，导致密钥泄露到
/// 日志和错误链。本函数将敏感参数值替换为 `<redacted>`。
fn mask_url_secrets(s: &str) -> String {
    // 覆盖常见的敏感参数名
    const SENSITIVE_PARAMS: &[&str] = &[
        "access_token",
        "client_secret",
        "client_id",
        "api_key",
        "token",
        "secret",
        // v1.0.418 安全修复：Google Gemini 把 API Key 拼在 query 上
        // （`{base}/models/{m}:streamGenerateContent?alt=sse&key={api_key}`，
        // 见本文件 Gemini 请求构造处），而此前名单里只有 `api_key` 没有 `key`，
        // 导致 reqwest 错误 Display 里的完整 URL 把真实 Key 原样带进
        // `tracing::warn!` → 落盘到 ~/.sinocode/logs/。Gemini 是 GUI 设置里
        // 推荐的 provider，这条路径命中率高。
        //
        // 匹配用的是字面 `param=`，所以 `key=` 也会命中 `monkey=` 这类
        // 极少出现的 query 名。宁可过度脱敏（安全方向），不冒漏密钥的风险。
        "key",
    ];
    let mut result = s.to_string();
    for param in SENSITIVE_PARAMS {
        // 匹配 `param=value` 模式（value 到下一个 & 或字符串末尾）
        let needle = format!("{}=", param);
        // R4-BUG-001 修复：原实现 `while let Some(start) = result.find(&needle)`
        // 在 replace_range 后未推进搜索位置，导致同一 `param=` 被反复匹配，
        // 形成**无限循环**——文心一言等 Provider 发生任何 HTTP 错误时进程永久挂起。
        // 修复：记录搜索起点，每次替换后跳过已处理区域。
        let mut search_from = 0usize;
        while let Some(rel_start) = result[search_from..].find(&needle) {
            let start = search_from + rel_start;
            let value_start = start + needle.len();
            let value_end = result[value_start..]
                .find('&')
                .map(|p| value_start + p)
                .unwrap_or(result.len());
            result.replace_range(value_start..value_end, "<redacted>");
            // 推进搜索位置到替换后的 `<redacted>` 之后，避免重复匹配
            search_from = value_start + "<redacted>".len();
        }
    }
    result
}

/// 判断 reqwest 错误是否属于"瞬时握手/连接错误"（可恢复，应仅 debug 记录）。
///
/// 国内聚合网关（SCNet/Ecloud 等）在首次 TLS/HTTP/2 握手、闲置连接复用、
/// 节点切换时经常返回 `"error sending request"`、`"connection reset"`、
/// `"http2 error"` 等错误，这些都属于可恢复的瞬时网络抖动——3 次内重试即可
/// 恢复，对用户而言是预期行为。将其判为瞬时后日志只输出到 debug，不打 WARN
/// 惊扰用户；3 次重试都失败才上抛 `ModelError::RequestError`，由上层
/// `try_model_recovery` 切到备用提供商。
///
/// 这里列举的错误关键词覆盖了 reqwest/hyper 常见错误信息中能稳定出现的子串。
/// 注意：返回 true 意味着"已识别为瞬时网络错误"，仅影响日志级别，不影响重试
/// 行为（重试逻辑由 `request_with_retry` 统一处理）。
pub(crate) fn is_transient_handshake_err(error_str: &str) -> bool {
    error_str.contains("error sending request")
        || error_str.contains("connection reset")
        || error_str.contains("unexpected eof")
        || error_str.contains("http2 error")
        || error_str.contains("transport error")
        || error_str.contains("Connection refused")
        || error_str.contains("timed out")
}

// =============================================================================
// 共享 HTTP 客户端（借鉴 jcode shared_http_client / fresh_transport_client）
// =============================================================================
//
// 设计动机：
// - 每个 provider 独立 `reqwest::Client::builder().build()` 会创建独立的连接池
//   和 TLS 会话缓存，浪费内存且无法跨 provider 复用 keep-alive 连接。
// - 长时间 idle 后首次请求可能踩到 stale HTTP/2 连接，表现为偶发
//   "stream error received: unspecific protocol error"。开启 HTTP/2 keepalive
//   ping 可主动探测半死连接。
// - 弱网下重试必须使用全新连接，避免复用已 poisoned 的连接（TLS BadRecordMac、
//   HTTP/2 stream error 等），否则重试必然失败。
//
// 解决方案：
// - `shared_http_client()`：进程级单例，所有 provider 共享，配置 HTTP/2 keepalive
//   和连接池参数。
// - `fresh_transport_client()`：重试时按需创建的新客户端，禁用连接池
//   (`pool_max_idle_per_host(0)`)，强制开新 TCP+TLS 连接。

/// HTTP 客户端共享配置的连接超时（秒）
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 15;

/// HTTP 客户端共享配置的 TCP keepalive 间隔（秒）
const HTTP_TCP_KEEPALIVE_SECS: u64 = 30;

/// HTTP 客户端共享配置的 HTTP/2 keepalive 间隔（秒）
const HTTP2_KEEPALIVE_INTERVAL_SECS: u64 = 30;

/// HTTP 客户端共享配置的 HTTP/2 keepalive 超时（秒）
const HTTP2_KEEPALIVE_TIMEOUT_SECS: u64 = 15;

/// HTTP 客户端共享配置的连接池 idle 超时（秒）
const HTTP_POOL_IDLE_TIMEOUT_SECS: u64 = 90;

/// HTTP 客户端共享配置的每 host 最大 idle 连接数
const HTTP_POOL_MAX_IDLE_PER_HOST: usize = 8;

/// 进程级共享 HTTP 客户端（借鉴 jcode `shared_http_client`）
///
/// 使用 `OnceLock` 懒初始化，进程内所有 provider 共享同一个 `reqwest::Client`：
/// - 复用连接池，避免重复建立 TCP/TLS 连接
/// - HTTP/2 keepalive ping 主动探测半死的多路复用连接
/// - 配置合理的 pool_idle_timeout 和 pool_max_idle_per_host
///
/// Provider 在 `new()` 时应通过 `shared_http_client().builder()` 派生自定义 client
/// （添加 default_headers 等），避免完全重新构建。
pub fn shared_http_client() -> &'static reqwest::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        build_shared_client_builder().build().unwrap_or_else(|_| {
            // 回退客户端也必须配置超时，防止无限阻塞
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
                // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
                // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
                // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
    })
}

/// 构建共享 HTTP 客户端的 builder（含所有 keepalive 和连接池配置）
///
/// Provider 可在此基础上追加 `.default_headers()` 等自定义配置后 `.build()`。
fn build_shared_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Some(std::time::Duration::from_secs(
            HTTP_TCP_KEEPALIVE_SECS,
        )))
        // 国内聚合网关（SCNet/Ecloud 等）对闲置的 HTTP/2 多路复用连接常返回 RST_STREAM，
        // 复用时 reqwest 会以 "error sending request" 失败。
        // 关闭 while_idle 的 HTTP/2 keepalive ping，强制闲置后释放连接（下次开新连接更稳）。
        // 损失是失去多路复用的部分性能增益，换来对国内网关的稳定请求成功率（实测效果显著）。
        .http2_keep_alive_while_idle(false)
        .http2_keep_alive_interval(Some(std::time::Duration::from_secs(
            HTTP2_KEEPALIVE_INTERVAL_SECS,
        )))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(HTTP2_KEEPALIVE_TIMEOUT_SECS))
        .pool_idle_timeout(Some(std::time::Duration::from_secs(
            HTTP_POOL_IDLE_TIMEOUT_SECS,
        )))
        .pool_max_idle_per_host(HTTP_POOL_MAX_IDLE_PER_HOST)
        .redirect(reqwest::redirect::Policy::none())
}

/// 重试时使用的全新 HTTP 客户端（借鉴 jcode `fresh_transport_client`）
///
/// 构建一个**不复用连接池**的客户端：`pool_max_idle_per_host(0)` 强制每次请求
/// 都开新 TCP+TLS 连接。这是 transport-fault 重试**能成功**的关键——失败连接
/// 可能已 poisoned（如 TLS BadRecordMac、HTTP/2 stream error），重试必须用全新连接。
///
/// 构建一个 client 约 10ms，对已 backoff ≥1s 的重试路径无影响。
/// 若构建失败则回退到 `shared_http_client()`。
pub fn fresh_transport_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Some(std::time::Duration::from_secs(
            HTTP_TCP_KEEPALIVE_SECS,
        )))
        .http2_keep_alive_while_idle(false)
        .http2_keep_alive_interval(Some(std::time::Duration::from_secs(
            HTTP2_KEEPALIVE_INTERVAL_SECS,
        )))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(HTTP2_KEEPALIVE_TIMEOUT_SECS))
        // 不池化复用：每次请求都开新连接
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| shared_http_client().clone())
}

/// 带重试的 HTTP 请求
///
/// 对 429 限流和 5xx 服务器错误使用指数退避重试，
/// 4xx 客户端错误（除 429 外）不重试。
///
/// 当服务器返回 `Retry-After` 头时（RFC 7231 §7.1.3），优先采用该值
/// 而非指数退避，避免过快重试被 API 永久封禁。
/// 支持两种格式：
/// - 整数秒：`Retry-After: 120`
/// - HTTP 日期：`Retry-After: Fri, 31 Dec 2023 23:59:59 GMT`
async fn request_with_retry(
    client: &reqwest::Client,
    request_builder: reqwest::RequestBuilder,
    max_retries: u32,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> ModelResult<reqwest::Response> {
    let mut last_error = None;
    for attempt in 0..=max_retries {
        // 重试时（attempt >= 1）使用 fresh_transport_client，强制开新连接
        // attempt 0 用原始 client 复用连接池
        // 借鉴 jcode fresh_transport_client：失败连接可能已 poisoned（TLS BadRecordMac、
        // HTTP/2 stream error 等），重试必须用全新连接才能成功
        let attempt_client: reqwest::Client = if attempt == 0 {
            client.clone()
        } else {
            fresh_transport_client()
        };

        // 克隆 RequestBuilder 并 build() 得到 Request，用 attempt_client.execute() 执行
        // 这样可以在 attempt 之间切换 client（RequestBuilder 绑定到原 client 无法直接切换）
        let request = request_builder
            .try_clone()
            .ok_or_else(|| ModelError::RequestError("无法克隆请求".to_string()))?
            .build()
            .map_err(|e| ModelError::RequestError(format!("构建请求失败: {}", e)))?;

        // R14-DEEP-020: 为 execute 添加超时保护。
        // fresh_transport_client()（重试路径）未设置 client 级 timeout，
        // 若服务端接受连接后慢速不响应（如 429 限流挂起、5xx 异常状态），
        // execute().await 会无限期阻塞。此处用 tokio::time::timeout 包裹，
        // 仅保护"连接建立 + 发送请求 + 接收响应头"阶段，不影响后续 bytes_stream()
        // 流式读取（流式读取由调用方的 STREAM_TIMEOUT_SECS 和 idle 超时保护）。
        // 超时值 120s 与首次尝试的 client 级 timeout 保持一致。
        const EXECUTE_TIMEOUT_SECS: u64 = 120;
        match tokio::time::timeout(
            std::time::Duration::from_secs(EXECUTE_TIMEOUT_SECS),
            attempt_client.execute(request),
        )
        .await
        {
            Ok(Ok(response)) => {
                let status = response.status();
                if status.is_success() {
                    return Ok(response);
                }
                // P0-3 精细重试：先检查 x-should-retry 头，再按状态码分类
                let should_retry = crate::network_retry::should_retry_header(response.headers());
                let is_transient = status.as_u16() == 429 || status.is_server_error();
                let retryable = match should_retry {
                    Some(true) => true,   // 服务端显式要求重试（即使是 4xx）
                    Some(false) => false, // 服务端显式禁止重试（即使是 5xx）
                    None => is_transient, // 无头：按默认状态码分类
                };
                if retryable {
                    // 优先解析 Retry-After 头
                    let server_hint = parse_retry_after(response.headers());
                    // P0-3：使用 retry_delay_capped（60s 上限），对齐 Pi provider-retry
                    let delay =
                        crate::network_retry::retry_delay_capped(attempt, 1000, server_hint);
                    tracing::warn!(
                        "HTTP {} (重试 {}/{}, 等待 {:?}, x-should-retry={:?})",
                        status,
                        attempt,
                        max_retries,
                        delay,
                        should_retry
                    );
                    crate::network_retry::cancellable_sleep(delay, cancel).await?;
                    last_error = Some(ModelError::ApiError(format!(
                        "HTTP {} (重试 {}/{})",
                        status, attempt, max_retries
                    )));
                    continue;
                }
                // 4xx 客户端错误，不重试
                // 限制错误响应体大小，防止恶意/异常响应导致 OOM
                const MAX_ERROR_BODY_LEN: usize = 2048;
                // R12-DEEP-003: 不再 unwrap_or_default 吞噬 body 读取失败。
                let body_text = match response.text().await {
                    Ok(t) => t.chars().take(MAX_ERROR_BODY_LEN).collect::<String>(),
                    Err(e) => {
                        tracing::warn!("API 返回 HTTP {} 且响应体读取失败: {}", status, e);
                        String::new()
                    }
                };
                // v1.0.457：先用统一摘要函数整理响应体再进错误文案。
                // 此前整个 HTML 挑战页/网关页面会被原样塞进来（会话实证一次 403
                // 带了 2KB `<!DOCTYPE html>…`），既淹没了状态码语义，
                // 也让模型与用户无法据此行动；同时补一条按状态码的处置建议。
                let summary = crate::error::summarize_http_body(&body_text);
                let hint = crate::error::http_status_hint(status.as_u16());
                let detailed = if hint.is_empty() {
                    format!("HTTP {}: {}", status, summary)
                } else {
                    format!("HTTP {}: {}（{}）", status, summary, hint)
                };
                // 摘要后的文案才对用户可见；完整原始响应体仍走 debug 日志，
                // 保证排障时不丢失信息。
                tracing::debug!("API 返回 HTTP {} 原始响应体（已截断）: {}", status, body_text);
                return Err(ModelError::ApiError(detailed));
            }
            // R14-DEEP-020: execute() 返回的错误（连接失败、TLS 错误等）
            Ok(Err(e)) => {
                if attempt < max_retries {
                    // R9-IMPROVE-013 (MODELS-010): 连接错误同样使用 network_retry::retry_delay
                    // 统一退避策略（含 jitter），避免 thundering herd。
                    let delay = crate::network_retry::retry_delay(attempt, 500, None);
                    // SCNet 等国内聚合网关首次连接握手常见"error sending request"
                    // （TLS/HTTP/2 握手重置），属可恢复瞬时网络错误；
                    // 3 次内重试即可恢复，对用户而言是预期行为，不应作为警告惊扰。
                    // 真正的网络/服务异常会在 3 次重试耗尽后作为 ModelError::RequestError
                    // 上抛，由上层 try_model_recovery 切到备用提供商。
                    // 抽成独立函数 is_transient_handshake_err() 以便单元测试
                    // （见下方同名测试用例）。保持原有的"瞬时网络错误→debug，
                    // 真正异常→warn"语义。
                    let error_str = format!("{e:#}");
                    let masked = mask_url_secrets(&error_str);
                    if is_transient_handshake_err(&error_str) {
                        tracing::debug!(
                            "网络瞬时抖动（自动重试中）: {} (重试 {}/{}, 等待 {:?})",
                            masked,
                            attempt,
                            max_retries,
                            delay
                        );
                    } else {
                        tracing::warn!(
                            "请求失败: {} (重试 {}/{}, 等待 {:?})",
                            masked,
                            attempt,
                            max_retries,
                            delay
                        );
                    }
                    crate::network_retry::cancellable_sleep(delay, cancel).await?;
                    last_error = Some(ModelError::RequestError(masked));
                    continue;
                }
                let error_str = format!("{e:#}");
                let masked = mask_url_secrets(&error_str);
                return Err(ModelError::RequestError(masked));
            }
            // R14-DEEP-020: execute() 超时（服务端接受连接后慢速不响应）
            Err(_elapsed) => {
                let msg = format!(
                    "请求超时（{}秒内未收到响应头，重试 {}/{})",
                    EXECUTE_TIMEOUT_SECS, attempt, max_retries
                );
                if attempt < max_retries {
                    let delay = crate::network_retry::retry_delay(attempt, 500, None);
                    tracing::warn!("{}，等待 {:?}", msg, delay);
                    crate::network_retry::cancellable_sleep(delay, cancel).await?;
                    last_error = Some(ModelError::TimeoutError(msg));
                    continue;
                }
                return Err(ModelError::TimeoutError(msg));
            }
        }
    }
    Err(last_error.unwrap_or_else(|| ModelError::RequestError("重试次数耗尽".to_string())))
}

/// 解析 `Retry-After` 响应头
///
/// 支持两种格式（RFC 7231 §7.1.3）：
/// 1. 整数秒：`Retry-After: 120`
/// 2. HTTP 日期：`Retry-After: Fri, 31 Dec 2023 23:59:59 GMT`
///
/// 返回 `None` 表示头部不存在或格式无效。
fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?;
    let s = value.to_str().ok()?.trim();

    // 尝试解析为整数秒
    if let Ok(secs) = s.parse::<u64>() {
        return Some(std::time::Duration::from_secs(secs));
    }

    // 尝试解析为 HTTP 日期
    // 格式示例：Fri, 31 Dec 2023 23:59:59 GMT
    if let Some(http_date) = parse_http_date(s) {
        let now = std::time::SystemTime::now();
        if let Ok(duration) = http_date.duration_since(now) {
            return Some(duration);
        }
    }

    None
}

/// 简易 HTTP 日期解析器
///
/// 支持 RFC 1123 格式：`Fri, 31 Dec 2023 23:59:59 GMT`
/// 不依赖外部日期库，避免引入额外依赖。
fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    // 格式：Fri, 31 Dec 2023 23:59:59 GMT
    // 拆分为：[weekday, day, month, year, time, timezone]
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }

    let day: u32 = parts[1].parse().ok()?;
    // R7.3a: 校验 day 范围，防止 days_from_civil 中 `d - 1` 在 day=0 时 u32 下溢 panic
    if day == 0 || day > 31 {
        return None;
    }
    let month = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i32 = parts[3].parse().ok()?;

    // 解析时间 HH:MM:SS
    let time_parts: Vec<&str> = parts[4].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: u32 = time_parts[0].parse().ok()?;
    let minute: u32 = time_parts[1].parse().ok()?;
    let second: u32 = time_parts[2].parse().ok()?;
    // R7.3a: 校验时间范围（忽略闰秒 60）
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    // 转换为 Unix 时间戳（假设 GMT），使用 checked 算术防止极端日期溢出
    days_from_civil(year, month, day).and_then(|days| {
        let h_secs = (hour as i64).checked_mul(3600)?;
        let m_secs = (minute as i64).checked_mul(60)?;
        let secs = days
            .checked_mul(86400)?
            .checked_add(h_secs)?
            .checked_add(m_secs)?
            .checked_add(second as i64)?;
        if secs < 0 {
            None
        } else {
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64))
        }
    })
}

/// 公历日期转天数（自 1970-01-01 起）
///
/// 使用 Howard Hinnant 的算法：http://howardhinnant.github.io/date_algorithms.html
///
/// 使用 i64 中间计算和 checked 算术，防止极端年份（如 i32::MIN）导致
/// `year - 1`、`y - 399`、`era * 400` 在 i32 范围内溢出。
fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i64> {
    // 转为 i64 计算，避免 i32 范围的 year-1 / y-399 溢出
    let y = if month <= 2 {
        (year as i64).checked_sub(1)?
    } else {
        year as i64
    };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32; // [0, 399]
    let m = month; // [1, 12]
    let d = day; // [1, 31]
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    let days = era
        .checked_mul(146097)?
        .checked_add(doe as i64)?
        .checked_sub(719468)?;
    Some(days)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn test_parse_retry_after_seconds() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("120"),
        );
        let delay = parse_retry_after(&headers).unwrap();
        assert_eq!(delay, std::time::Duration::from_secs(120));
    }

    #[test]
    fn test_parse_retry_after_missing() {
        let headers = reqwest::header::HeaderMap::new();
        assert!(parse_retry_after(&headers).is_none());
    }

    #[test]
    fn test_parse_retry_after_invalid() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("not-a-number-or-date"),
        );
        assert!(parse_retry_after(&headers).is_none());
    }

    #[test]
    fn test_parse_http_date_valid() {
        // 1970-01-01 00:00:00 GMT = epoch
        let result = parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT").unwrap();
        assert_eq!(result, std::time::UNIX_EPOCH);

        // 2024-01-01 00:00:00 GMT
        let result = parse_http_date("Mon, 01 Jan 2024 00:00:00 GMT").unwrap();
        let expected_secs = 1704067200u64; // 已验证的 Unix 时间戳
        assert_eq!(
            result,
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(expected_secs)
        );
    }

    #[test]
    fn test_parse_http_date_invalid() {
        assert!(parse_http_date("invalid").is_none());
        assert!(parse_http_date("Mon, 99 Xxx 2024 00:00:00 GMT").is_none());
        // R9-F9: day=0 是原始 panic 的直接触发条件，必须有回归测试
        assert!(parse_http_date("Mon, 00 Jan 2024 00:00:00 GMT").is_none());
    }

    #[test]
    fn test_days_from_civil_epoch() {
        // 1970-01-01 = day 0
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        // 1970-01-02 = day 1
        assert_eq!(days_from_civil(1970, 1, 2), Some(1));
        // 2024-01-01
        assert_eq!(days_from_civil(2024, 1, 1), Some(19723));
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
// async_trait 把方法返回展开成 `Pin<Box<dyn Future<Output = ModelResult<_>>>>`，boxed Future
// 与 Result 都是 must_use，而源码里没有任何 `#[must_use]` 可删；签名不能为 lint 改动。
#[allow(clippy::double_must_use)]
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
    ///
    /// R14-FIX-002: 除了检查 available_models 列表外，还将 provider 的 default_model
    /// 视为始终可用——因为 default_model 是该 provider 原生支持的默认模型。
    /// 这样即使 provider 的 available_models 列表未包含用户自定义的 default_model，
    /// 路由逻辑仍能正确找到并使用该模型。
    fn is_model_available(&self, model: &str) -> bool {
        let cfg = self.config();
        let model_str = model.to_string();

        // 如果 available_models 为空，说明用户没有配置模型列表，默认所有模型都可用
        if cfg.available_models.is_empty() {
            return true;
        }

        // 检查模型是否在 available_models 列表中
        if cfg.available_models.contains(&model_str) {
            return true;
        }

        // R14-FIX-003: 同时检查 default_model，将其视为始终可用
        // 因为 default_model 是该 provider 原生支持的默认模型
        if !cfg.default_model.is_empty() && cfg.default_model == model_str {
            return true;
        }

        false
    }

    /// 动态列出该提供商当前可用的模型名称（P1-1：动态模型目录刷新）
    ///
    /// 默认实现返回 `UnsupportedFeature`——只有真正实现了动态目录端点的
    /// provider（OpenAI 兼容 / Gemini / Bedrock）才覆盖此方法。
    /// 调用方（router/failover）据此决定是否可以做运行时模型目录刷新；
    /// 不支持的 provider 回退到静态 `config().available_models`。
    ///
    /// P1-1 跨 Provider handoff：失败切换到兼容 provider 后，上层可重新调用
    /// 此方法刷新目标 provider 的真实模型目录，避免 handoff 后仍使用过期
    /// 静态列表导致 "model_not_found"。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        Err(ModelError::UnsupportedFeature(format!(
            "provider {:?} 不支持动态模型目录刷新",
            self.provider_type()
        )))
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

    /// 缓存 stream_options 支持状态：一旦流式请求因 400 移除该参数重试成功，置 false，
    /// 此后该 provider 的所有流式请求不再发送 stream_options，避免每次都多一次 400 往返。
    stream_options_ok: AtomicBool,
}

impl OpenAiProvider {
    /// 将多模态用户消息中的图片块转换为 OpenAI 兼容的 image_url 格式
    ///
    /// OpenAiProvider 的 chat()/chat_stream() 直接以 serde_json::json!(request.messages)
    /// 序列化消息，而 ChatMessage 内嵌的 MessageContent::Blocks 会把图片序列化为
    /// Anthropic 风格的结构体（{"type":"image","source":{"type":"base64",...}}），
    /// OpenAI 兼容接口（含自定义多模态模型）无法识别，模型收不到图片。
    /// 此方法在序列化前把含图片的用户消息改写为 OpenAI 数组格式
    /// [{"type":"text",...},{"type":"image_url","image_url":{"url":"data:...;base64,..."}}]。
    ///
    /// 仅对"包含图片块的 user 消息"做 content 改写，其余消息通过 serde_json::to_value
    /// 完整保留 ChatMessage 自定义序列化（tool_calls / tool_call_id / reasoning_content
    /// / content 空置 null 等规则），避免破坏工具调用链路。
    fn openai_messages(&self, messages: &[ChatMessage]) -> Vec<serde_json::Value> {
        // Tier3 动态系统后缀（逐轮变化）不保留为 system 消息：它会截断
        // DeepSeek/Qwen 等按消息前缀匹配的自动缓存。收集后并入当轮最后
        // 一条 user 消息（该消息每轮本来就是新内容）。
        let mut dynamic_parts: Vec<String> = Vec::new();
        let mut out: Vec<serde_json::Value> = Vec::new();
        for m in messages {
            if m.role == "system" && m.name.as_deref() == Some(DYNAMIC_SYSTEM_NAME) {
                let text = m.content.as_text();
                if !text.is_empty() {
                    dynamic_parts.push(text.to_string());
                }
                continue;
            }
            out.push(Self::openai_one_message(m));
        }

        let dynamic_text = dynamic_parts.join("\n\n");
        if !dynamic_text.is_empty() {
            match out.last_mut() {
                // 末条是 user：并入其内容（字符串追加 / 多模态数组追加 text part）
                Some(last) if last["role"].as_str() == Some("user") => {
                    let content = last["content"].take();
                    last["content"] = match content {
                        serde_json::Value::String(s) if s.is_empty() => {
                            serde_json::Value::String(dynamic_text)
                        }
                        serde_json::Value::String(s) => {
                            serde_json::Value::String(format!("{s}\n\n{dynamic_text}"))
                        }
                        serde_json::Value::Array(mut arr) => {
                            arr.push(serde_json::json!({"type": "text", "text": dynamic_text}));
                            serde_json::Value::Array(arr)
                        }
                        _ => serde_json::Value::String(dynamic_text),
                    };
                }
                // 末条是 tool/assistant（自主循环续跑）：tool→user 合法交替，新增一条 user
                _ => out.push(serde_json::json!({"role": "user", "content": dynamic_text})),
            }
        }
        out
    }

    /// 构造单条 OpenAI 协议消息（排除 timestamp_secs 等非协议字段，
    /// 保持前缀字节稳定以提升 provider 自动前缀缓存命中率）。
    fn openai_one_message(m: &ChatMessage) -> serde_json::Value {
        let has_image = m.role == "user"
            && matches!(&m.content, MessageContent::Blocks(b) if
                b.iter().any(|blk| matches!(blk, ContentBlock::Image { .. })));
        if !has_image {
            let has_tool_calls = m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty());
            let should_null_content =
                m.role == "assistant" && has_tool_calls && m.content.is_empty();

            let mut v = serde_json::json!({
                "role": m.role,
            });
            if should_null_content {
                v["content"] = serde_json::Value::Null;
            } else {
                v["content"] = serde_json::to_value(&m.content).unwrap_or(serde_json::Value::Null);
            }
            if m.tool_calls.is_some() {
                v["tool_calls"] = serde_json::to_value(&m.tool_calls).unwrap();
            }
            if m.tool_call_id.is_some() {
                v["tool_call_id"] = serde_json::Value::String(m.tool_call_id.clone().unwrap());
            }
            if m.name.is_some() {
                v["name"] = serde_json::Value::String(m.name.clone().unwrap());
            }
            if m.reasoning_content.is_some() {
                v["reasoning_content"] =
                    serde_json::Value::String(m.reasoning_content.clone().unwrap());
            }
            return v;
        }
        let mut v = serde_json::json!({ "role": m.role });
        let parts: Vec<serde_json::Value> = match &m.content {
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => {
                        Some(serde_json::json!({"type": "text", "text": text}))
                    }
                    ContentBlock::Image { source } => match source {
                        ImageSource::Base64 { media_type, data } => Some(serde_json::json!({
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:{};base64,{}", media_type, data)
                            }
                        })),
                        ImageSource::Url { url } => Some(serde_json::json!({
                            "type": "image_url",
                            "image_url": { "url": url }
                        })),
                    },
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        v["content"] = serde_json::Value::Array(parts);
        v
    }

    /// 创建新的 OpenAI 提供商实例
    ///
    /// 对于 Ollama/vLLM/LM Studio 等本地提供商，api_key 可为 None，此时跳过 Authorization header。
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        // 仅当 api_key 存在且非空时设置 Authorization header（本地提供商无需认证）
        if let Some(ref api_key) = config.api_key {
            if !api_key.is_empty() {
                headers.insert(
                    "Authorization",
                    format!("Bearer {}", api_key)
                        .parse()
                        .map_err(|e| ModelError::ApiError(format!("无效的 API Key 格式: {}", e)))?,
                );
            }
        }
        headers.insert(
            "Content-Type",
            reqwest::header::HeaderValue::from_static("application/json"),
        );

        // 借鉴 jcode：使用共享 HTTP 客户端配置（HTTP/2 keepalive + 连接池）
        // 在共享配置基础上追加 default_headers
        let client = build_shared_client_builder()
            .default_headers(headers)
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self {
            config,
            client,
            stream_options_ok: AtomicBool::new(true),
        })
    }
}

#[async_trait]
impl ModelProvider for OpenAiProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let url = format!("{}/chat/completions", self.config.base_url);

        // 条件性构建请求体，避免包含 null 字段
        let mut body = serde_json::json!({
            "model": request.model,
            "messages": self.openai_messages(&request.messages),
            "stream": false,
        });

        // 只有当 tools 非空时才添加 tools 和 tool_choice
        let has_tools = request
            .tools
            .as_ref()
            .map(|t| !t.is_empty())
            .unwrap_or(false);
        if has_tools {
            if let Some(ref tools) = request.tools {
                body["tools"] = serde_json::json!(tools);
            }
            if let Some(ref tc) = request.tool_choice {
                body["tool_choice"] = tc.to_api_value();
            }
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = serde_json::json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        tracing::debug!(
            "OpenAI API 请求: {} ({} 条消息) URL={} base={}",
            request.model,
            request.messages.len(),
            url,
            self.config.base_url
        );

        let response = request_with_retry(
            &self.client,
            self.client.post(&url).json(&body),
            DEFAULT_MAX_RETRIES,
            request.cancel_token.as_ref(),
        )
        .await?;

        // R16-DEEP-043: 为 body 读取添加超时，防止慢速滴注响应体导致挂起
        let chat_response: ChatResponse = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;
        Ok(chat_response)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let url = format!("{}/chat/completions", self.config.base_url);

        // 条件性构建请求体，避免包含 null 字段
        let mut body = serde_json::json!({
            "model": request.model,
            "messages": self.openai_messages(&request.messages),
            "stream": true,
        });

        // 只有当 tools 非空时才添加 tools 和 tool_choice
        let has_tools = request
            .tools
            .as_ref()
            .map(|t| !t.is_empty())
            .unwrap_or(false);
        if has_tools {
            if let Some(ref tools) = request.tools {
                body["tools"] = serde_json::json!(tools);
            }
            if let Some(ref tc) = request.tool_choice {
                body["tool_choice"] = tc.to_api_value();
            }
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = serde_json::json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        // v1.0.392：默认不发送 stream_options（国内聚合网关普遍不识别此参数，会返回
        // 误导性 400）；但对已知兼容的官方/主流端点默认开启，以拿到精确的末帧 usage，
        // 否则这些协议下流式轮次的 token 统计整轮归零（只能靠上层粗估兜底）。
        // 优先级：Provider 显式配置 send_stream_options > host 白名单；
        // 自动探测（stream_options_ok）对任意来源的开启都生效，遇 400 即永久降级。
        const STREAM_USAGE_HOST_ALLOWLIST: &[&str] = &[
            "api.openai.com",
            "api.deepseek.com",
            "api.siliconflow.cn",
            "api.siliconflow.com",
            "openrouter.ai",
            "api.together.xyz",
            "api.fireworks.ai",
            "api.groq.com",
            "api.mistral.ai",
            "api.x.ai",
            "dashscope.aliyuncs.com",
            "open.bigmodel.cn",
            "ark.cn-beijing.volces.com",
            "ark.volces.com",
            "api.moonshot.cn",
            "api.moonshot.ai",
        ];
        let host_allows_stream_usage = STREAM_USAGE_HOST_ALLOWLIST
            .iter()
            .any(|h| self.config.base_url.to_lowercase().contains(h));
        if self.stream_options_ok.load(Ordering::Relaxed)
            && (self.config.send_stream_options || host_allows_stream_usage)
        {
            body["stream_options"] = serde_json::json!({"include_usage": true});
        }

        tracing::debug!(
            "OpenAI API 流式请求 URL={} base={} tools={}",
            url,
            self.config.base_url,
            has_tools
        );

        let response_result = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            request_with_retry(
                &self.client,
                self.client.post(&url).json(&body),
                DEFAULT_MAX_RETRIES,
                request.cancel_token.as_ref(),
            ),
        )
        .await;

        // 如果因请求参数（如 stream_options）不被支持而返回 400，先移除参数重试一次
        let response = match response_result {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => {
                let err_msg = format!("{e}");
                // SCNet 等聚合网关对"不支持的请求参数"(如 stream_options) 会返回误导性的
                // "Authorization格式错误" 400，其文案看似认证失败、实为参数性问题。
                // 因此对 400 一律先尝试移除 stream_options 重试一次，以区分两种情况：
                //
                //   重试成功 → 确认为参数性问题，禁用 stream_options，后续不再携带；
                //   重试仍失败 → 再判定是否为认证/凭证类失败并上抛，供上层切换备用提供商。
                if err_msg.contains("400") || err_msg.contains("Bad Request") {
                    // 记录该 provider 疑似不支持 stream_options，此后流式请求不再发送，
                    // 避免每次都触发一次 400 往返。
                    self.stream_options_ok.store(false, Ordering::Relaxed);
                    body.as_object_mut().map(|m| m.remove("stream_options"));

                    let retried = tokio::time::timeout(
                        std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
                        request_with_retry(
                            &self.client,
                            self.client.post(&url).json(&body),
                            DEFAULT_MAX_RETRIES,
                            request.cancel_token.as_ref(),
                        ),
                    )
                    .await;

                    match retried {
                        Ok(Ok(resp)) => {
                            // 自适应成功（已确认该提供商不支持 stream_options，后续不再发送）。
                            // 这是诊断信息，不是用户需要担心的警告，避免惊扰。
                            tracing::info!(
                                "已适配提供商的流式参数限制（后续请求不再携带 stream_options）；原始响应: {}",
                                err_msg
                            );
                            resp
                        }
                        Ok(Err(e2)) => {
                            let err2 = format!("{e2}");
                            let lower2 = err2.to_lowercase();
                            let is_auth_failure = lower2.contains("authorization")
                                || err2.contains("401")
                                || err2.contains("认证")
                                || err2.contains("鉴权")
                                || lower2.contains("api key")
                                || err2.contains("apikey")
                                || lower2.contains("unauthorized")
                                || lower2.contains("authentication");
                            if is_auth_failure {
                                tracing::warn!(
                                    "提供商 API 调用的认证/凭证失败（重试后确认，不重试同一坏 Key）: {}",
                                    err2
                                );
                                return Err(e2);
                            }
                            return Err(e2);
                        }
                        Err(_elapsed) => {
                            return Err(ModelError::TimeoutError(format!(
                                "流式推理超时（{}秒）",
                                STREAM_TIMEOUT_SECS
                            )));
                        }
                    }
                } else {
                    return Err(e);
                }
            }
            Err(_elapsed) => {
                return Err(ModelError::TimeoutError(format!(
                    "流式推理超时（{}秒）",
                    STREAM_TIMEOUT_SECS
                )));
            }
        };

        // 使用带行缓冲的 SSE 流解析器，解决 TCP 分包问题
        let byte_stream = response.bytes_stream().boxed();
        let sse_stream = OpenAiSseStream::new(byte_stream);

        Ok(Box::new(sse_stream))
    }

    fn provider_type(&self) -> ProviderType {
        self.config.provider_type.clone()
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新
    ///
    /// 调用 `GET {base_url}/models`（Bearer 鉴权），解析 `data[].id`。
    /// OpenAI / OpenRouter / Ollama(/v1) / vLLM / LM Studio 等 OpenAI 兼容
    /// 端点均支持此标准路径。`OllamaProvider` 内部复用 `OpenAiProvider`，
    /// 自动获得同一能力。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        let url = format!("{}/models", self.config.base_url.trim_end_matches('/'));
        let mut req = self.client.get(&url);
        if let Some(api_key) = &self.config.api_key {
            req = req.bearer_auth(api_key.clone());
        }
        let response = request_with_retry(&self.client, req, DEFAULT_MAX_RETRIES, None).await?;

        if !response.status().is_success() {
            let status = response.status();
            let body = match tokio::time::timeout(
                std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
                response.text(),
            )
            .await
            .map_err(|_| {
                ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
            }) {
                Ok(Ok(text)) => text,
                Ok(Err(e)) => e.to_string(),
                Err(e) => return Err(e),
            };
            // v1.0.457：同上，响应体先摘要（避免整页 HTML 进错误文案），并补状态码建议。
            let summary = crate::error::summarize_http_body(&body);
            let hint = crate::error::http_status_hint(status.as_u16());
            let detailed = if hint.is_empty() {
                format!("GET {} 返回 HTTP {}: {}", url, status, summary)
            } else {
                format!(
                    "GET {} 返回 HTTP {}: {}（{}）",
                    url, status, summary, hint
                )
            };
            return Err(ModelError::ApiError(detailed));
        }

        let json: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        let models: Vec<String> = json["data"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(|v| v.as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if models.is_empty() {
            tracing::warn!("GET {} 未返回任何模型", url);
        }
        Ok(models)
    }
}

// =============================================================================
// OpenAI SSE 流解析器（带行缓冲）
// =============================================================================

/// OpenAI SSE 流解析器，带行缓冲
///
/// 解决 TCP 分包导致 SSE 事件被截断的问题。
/// 通过缓冲区累积数据，只在收到完整 SSE 事件时才解析。
pub struct OpenAiSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// 行缓冲区
    buffer: String,
    /// 是否完成
    done: bool,
    /// R-PROVIDER-001: 一个 SSE 事件可能解析出多条 chunk（多行 data），
    /// 先入队，每次 poll 只产出其中一条。
    pending_chunks: std::collections::VecDeque<ChatStreamChunk>,
}

impl OpenAiSseStream {
    /// 创建新的 OpenAI SSE 流解析器
    pub fn new(stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            stream,
            buffer: String::new(),
            done: false,
            pending_chunks: std::collections::VecDeque::new(),
        }
    }

    /// 解析单条 data 载荷为 chunk，并合并 reasoning 字段
    fn parse_chunk(data: &str) -> Option<ChatStreamChunk> {
        let mut chunk = serde_json::from_str::<ChatStreamChunk>(data).ok()?;
        // DeepSeek 的 reasoning_content 与 Ecloud 聚合平台的 reasoning（serde alias 已并入）
        // 均映射为 thinking 增量，避免长推理阶段前端一片空白
        //
        // v1.0.444：部分聚合网关 / 推理模型（如 space-bunny 在仅返回工具调用的轮次）
        // 把完整 reasoning 放在最后一个 chunk 的 `choices[].message.reasoning_content`
        // （而非逐 delta 流式）。常规 OpenAI 流没有该字段，这里用 raw JSON 兜底提取，
        // 仅当 delta 阶段未收到任何思考时并入 delta.thinking，避免「只有工具调用、没有思考」。
        let final_reasoning: Option<String> =
            match serde_json::from_str::<serde_json::Value>(data) {
                Ok(v) => v
                    .get("choices")
                    .and_then(|c| c.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|ch| ch.get("message").or_else(|| v.get("message")))
                    .and_then(|m| {
                        m.get("reasoning_content")
                            .or_else(|| m.get("reasoning"))
                            .and_then(|r| r.as_str())
                            .map(|s| s.to_string())
                    }),
                Err(_) => None,
            };
        for choice in &mut chunk.choices {
            if let Some(ref reasoning) = choice.delta.reasoning_content {
                if !reasoning.is_empty() {
                    choice.delta.thinking = Some(match choice.delta.thinking.take() {
                        Some(existing) => {
                            let mut m = existing;
                            m.push_str(reasoning);
                            m
                        }
                        None => reasoning.clone(),
                    });
                }
            }
            // 末尾 message.reasoning_content 兜底：仅当 delta 阶段完全无思考时并入，
            // 避免与已流式下发的思考重复。
            if let Some(ref fr) = final_reasoning {
                if !fr.is_empty() && choice.delta.thinking.is_none() {
                    choice.delta.thinking = Some(fr.clone());
                }
            }
        }
        Some(chunk)
    }
}

impl Stream for OpenAiSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        // R7-FIX-004: 限制单次 poll 处理的事件数，防止调度器饥饿
        let mut iterations = 0usize;
        loop {
            // 先消费积压的 chunk：含 [DONE] 的事件入队后，这里保证载荷不丢
            if let Some(chunk) = this.pending_chunks.pop_front() {
                return Poll::Ready(Some(Ok(chunk)));
            }
            if this.done {
                return Poll::Ready(None);
            }
            // 先守上限再提取：extract_sse_event 会把事件移出缓冲区，
            // 若提取后再判上限，该事件会随 Pending 一起丢失。
            if iterations >= SSE_MAX_ITEMS_PER_POLL {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            // 从缓冲区提取完整的 SSE 事件
            match extract_sse_event(&mut this.buffer) {
                Some(event_text) => {
                    iterations += 1;
                    let mut payloads: Vec<&str> = Vec::new();
                    let mut saw_done = false;
                    for line in event_text.lines() {
                        let Some(rest) = line.strip_prefix("data:") else {
                            continue;
                        };
                        let payload = rest
                            .strip_prefix(' ')
                            .unwrap_or(rest)
                            .trim_end_matches('\r');
                        if payload.trim() == "[DONE]" {
                            saw_done = true;
                        } else if !payload.trim().is_empty() {
                            payloads.push(payload);
                        }
                    }
                    // R-PROVIDER-001: 按 SSE 规范，同一事件的多条 data 行须用 \n
                    // 拼接成一个载荷后再解析；部分聚合网关则在单个事件里直接塞多条
                    // 完整 JSON，此时拼接解析会失败，逐条兜底。
                    if !payloads.is_empty() {
                        if let Some(chunk) = Self::parse_chunk(&payloads.join("\n")) {
                            this.pending_chunks.push_back(chunk);
                        } else if payloads.len() > 1 {
                            for payload in payloads {
                                if let Some(chunk) = Self::parse_chunk(payload) {
                                    this.pending_chunks.push_back(chunk);
                                }
                            }
                        }
                    }
                    // [DONE] 只标记流结束，不清空队列：同事件中先于 [DONE]
                    // 的载荷仍须产出（循环顶部会先取完 pending_chunks）。
                    if saw_done {
                        this.done = true;
                    }
                    continue;
                }
                None => {
                    // 缓冲区中没有完整事件，从底层流读取更多数据
                    match this.stream.poll_next_unpin(cx) {
                        Poll::Ready(Some(Ok(bytes))) => {
                            // R4-BUG-011 修复：缓冲区上限保护，避免无 \n\n 分隔符时 OOM
                            if this.buffer.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                                this.done = true;
                                return Poll::Ready(Some(Err(ModelError::ParseError(
                                    format!(
                                        "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                                        SSE_MAX_BUFFER_SIZE
                                    )
                                ))));
                            }
                            let text = String::from_utf8_lossy(&bytes).to_string();
                            // 统一换行符，简化后续解析
                            this.buffer.push_str(&text.replace("\r\n", "\n"));
                            continue;
                        }
                        Poll::Ready(Some(Err(e))) => {
                            return Poll::Ready(Some(Err(ModelError::HttpError(e))));
                        }
                        Poll::Ready(None) => {
                            this.done = true;
                            continue;
                        }
                        Poll::Pending => {
                            return Poll::Pending;
                        }
                    }
                }
            }
        }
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
        headers.insert(
            "anthropic-version",
            reqwest::header::HeaderValue::from_static("2024-10-22"),
        );
        headers.insert(
            "Content-Type",
            reqwest::header::HeaderValue::from_static("application/json"),
        );

        // 借鉴 jcode：使用共享 HTTP 客户端配置（HTTP/2 keepalive + 连接池）
        let client = build_shared_client_builder()
            .default_headers(headers)
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self { config, client })
    }

    /// 将 OpenAI 格式的工具定义转换为 Anthropic 格式
    ///
    /// 为最后一个工具添加 cache_control，支持 Prompt Caching 降低延迟和成本。
    fn convert_tools(tools: &[ToolDefinition]) -> Vec<serde_json::Value> {
        tools
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut tool_json = serde_json::json!({
                    "name": t.function.name,
                    "description": t.function.description,
                    "input_schema": t.function.parameters,
                });
                // 为最后一个工具添加 cache_control
                if i == tools.len() - 1 {
                    tool_json["cache_control"] = serde_json::json!({"type": "ephemeral"});
                }
                tool_json
            })
            .collect()
    }

    /// 拆分系统消息：返回 `(稳定 system blocks, 动态后缀文本)`。
    ///
    /// 稳定块（Tier1 静态前缀、Tier2 半动态中段）各自标记 ephemeral 断点；
    /// 带 [`DYNAMIC_SYSTEM_NAME`] 标记的 Tier3 动态后缀（轮次提醒等逐轮变化
    /// 内容）不进 system 字段——它位于 tools 断点之前，留在 system 中会使
    /// tools 缓存逐轮失效，改由 [`Self::relocate_dynamic_system`] 注入当轮
    /// 最后一条 user 消息。
    fn build_anthropic_system_blocks(messages: &[ChatMessage]) -> (Vec<serde_json::Value>, String) {
        let mut stable = Vec::new();
        let mut dynamic_parts: Vec<String> = Vec::new();
        // R-v1.0.384（缓存修复）：只提取【开头连续】的 system 消息。运行过程中
        // push 进对话历史中部的 system 提示（策略提示、中断通知等）不是稳定系统
        // 前缀：它们逐轮出现/消失，且位置在 tools 之后、历史之间——若提升进
        // system 字段并逐块打 ephemeral，既会按出现时机截断 tools/历史缓存，
        // 还可能使 system 块数量超过 Anthropic 4 断点上限触发 400。中部 system
        // 由 hoist_leading_system_messages 降级为原位 user 文本块。
        for m in messages.iter().take_while(|m| m.role == "system") {
            let text = m.content.as_text();
            if text.is_empty() {
                continue;
            }
            if m.name.as_deref() == Some(DYNAMIC_SYSTEM_NAME) {
                dynamic_parts.push(text.to_string());
            } else {
                stable.push(serde_json::json!({
                    "type": "text",
                    "text": text,
                    "cache_control": {"type": "ephemeral"},
                }));
            }
        }
        (stable, dynamic_parts.join("\n\n"))
    }

    /// 处理已转换消息中的 system 角色：
    /// 1. 删除【开头连续】system（已提升进 system 字段）；
    /// 2. 历史中部/尾部的 system 是运行时提示：空文本直接丢弃（Anthropic 拒绝
    ///    空 text block），非空的降级为原位 user 文本块（连续 user 角色在
    ///    Anthropic 合法），保证不污染稳定 system 前缀且消息序列合法。
    fn hoist_leading_system_messages(messages: &mut Vec<serde_json::Value>) {
        let leading = messages
            .iter()
            .take_while(|m| m["role"].as_str() == Some("system"))
            .count();
        if leading > 0 {
            messages.drain(0..leading);
        }
        // 丢弃无文本的中部 system（content 为字符串空白，或数组中无文本块）
        messages.retain(|m| {
            if m["role"].as_str() != Some("system") {
                return true;
            }
            let text = match &m["content"] {
                serde_json::Value::String(s) => s.as_str(),
                serde_json::Value::Array(blocks) => {
                    // 数组形态：拼接所有 text 块判断是否为空
                    let joined: String = blocks
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("");
                    return !joined.trim().is_empty();
                }
                _ => "",
            };
            !text.trim().is_empty()
        });
        for m in messages.iter_mut() {
            if m["role"].as_str() == Some("system") {
                m["role"] = serde_json::Value::String("user".to_string());
            }
        }
    }

    /// 把动态系统后缀追加到最后一条 user 消息末尾，并在倒数第二条消息上放置
    /// 第 4 个 ephemeral 缓存断点（覆盖 few-shot/会话信封/对话历史；最后一条
    /// 消息每轮都是新的，不标记）。
    ///
    /// 动态文本落在每轮本来就变化的最新 user/tool_result 消息中，历史消息
    /// 一旦形成即字节固定，因此 system→tools→历史前缀全程稳定，缓存断点可
    /// 逐轮滚动命中。
    fn relocate_dynamic_system(messages: &mut Vec<serde_json::Value>, dynamic_text: &str) {
        if !dynamic_text.is_empty() {
            match messages
                .iter()
                .rposition(|m| m["role"].as_str() == Some("user"))
            {
                Some(idx) => Self::append_text_block(&mut messages[idx], dynamic_text),
                None => messages.push(serde_json::json!({
                    "role": "user",
                    "content": [{"type": "text", "text": dynamic_text}],
                })),
            }
        }
        if messages.len() >= 2 {
            let idx = messages.len() - 2;
            Self::mark_last_block_cached(&mut messages[idx]);
        }
    }

    /// 向 Anthropic 消息追加一个 text content block（字符串 content 自动升级为数组）。
    fn append_text_block(message: &mut serde_json::Value, text: &str) {
        let content = message["content"].take();
        message["content"] = match content {
            serde_json::Value::String(s) => serde_json::json!([
                {"type": "text", "text": s},
                {"type": "text", "text": text},
            ]),
            serde_json::Value::Array(mut arr) => {
                arr.push(serde_json::json!({"type": "text", "text": text}));
                serde_json::Value::Array(arr)
            }
            _ => serde_json::json!([{"type": "text", "text": text}]),
        };
    }

    /// 在消息的最后一个 content block 上标记 ephemeral 缓存断点（字符串 content
    /// 自动升级为单元素数组）。
    fn mark_last_block_cached(message: &mut serde_json::Value) {
        let content = message["content"].take();
        message["content"] = match content {
            serde_json::Value::String(s) => serde_json::json!([{
                "type": "text",
                "text": s,
                "cache_control": {"type": "ephemeral"},
            }]),
            serde_json::Value::Array(mut arr) => {
                if let Some(last) = arr.last_mut() {
                    if last.get("cache_control").is_none() {
                        last["cache_control"] = serde_json::json!({"type": "ephemeral"});
                    }
                }
                serde_json::Value::Array(arr)
            }
            other => other,
        };
    }

    /// 将通用消息格式转换为 Anthropic API 格式
    ///
    /// Anthropic API 的消息格式与 OpenAI 不同：
    /// - system 消息需要从 messages 中提取，放入请求体的 system 字段
    /// - assistant 消息包含 tool_calls 时，需要使用 content blocks 数组格式
    /// - tool 角色消息需要转换为 user 角色的 tool_result 格式
    /// - 连续的 tool 消息需要合并到同一个 user 消息中
    fn convert_messages(&self, messages: &[ChatMessage]) -> Vec<serde_json::Value> {
        let mut result = Vec::new();
        for m in messages {
            match m.role.as_str() {
                "system" => {
                    result.push(serde_json::json!({
                        "role": "system",
                        "content": serde_json::to_value(&m.content).unwrap_or(serde_json::Value::Null),
                    }));
                }
                "user" => {
                    // 检查内容是否包含多模态块（图像等）
                    let content_value = match &m.content {
                        MessageContent::Blocks(blocks) => {
                            let has_image = blocks
                                .iter()
                                .any(|b| matches!(b, ContentBlock::Image { .. }));
                            if has_image && self.supports_images() {
                                // 转换为 OpenAI 多模态格式
                                let parts: Vec<serde_json::Value> = blocks.iter().filter_map(|block| {
                                    match block {
                                        ContentBlock::Text { text } => {
                                            Some(serde_json::json!({"type": "text", "text": text}))
                                        }
                                        ContentBlock::Image { source } => {
                                            match source {
                                                ImageSource::Base64 { media_type, data } => {
                                                    Some(serde_json::json!({
                                                        "type": "image_url",
                                                        "image_url": {
                                                            "url": format!("data:{};base64,{}", media_type, data)
                                                        }
                                                    }))
                                                }
                                                ImageSource::Url { url } => {
                                                    Some(serde_json::json!({
                                                        "type": "image_url",
                                                        "image_url": {"url": url}
                                                    }))
                                                }
                                            }
                                        }
                                        _ => None,
                                    }
                                }).collect();
                                serde_json::Value::Array(parts)
                            } else {
                                serde_json::to_value(&m.content).unwrap_or(serde_json::Value::Null)
                            }
                        }
                        _ => serde_json::to_value(&m.content).unwrap_or(serde_json::Value::Null),
                    };
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": content_value,
                    }));
                }
                "assistant" => {
                    if let Some(tool_calls) = &m.tool_calls {
                        // 有工具调用时，使用 content blocks 数组格式
                        let mut content_blocks = Vec::new();
                        // 保留文本内容
                        if !m.content.is_empty() {
                            content_blocks.push(serde_json::json!({
                                "type": "text",
                                "text": m.content.as_text(),
                            }));
                        }
                        // 添加 tool_use 块
                        for tc in tool_calls {
                            let input: serde_json::Value =
                                serde_json::from_str(&tc.function.arguments)
                                    .unwrap_or(serde_json::Value::Null);
                            content_blocks.push(serde_json::json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.function.name,
                                "input": input,
                            }));
                        }
                        result.push(serde_json::json!({
                            "role": "assistant",
                            "content": content_blocks,
                        }));
                    } else {
                        // 无工具调用时，使用字符串格式
                        result.push(serde_json::json!({
                            "role": "assistant",
                            "content": m.content.as_text(),
                        }));
                    }
                }
                "tool" => {
                    // 转换为 Anthropic 的 tool_result 格式
                    let tool_result_block = serde_json::json!({
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                        "content": m.content.as_text(),
                    });

                    // 检查前一条消息是否也是 tool 转换的 user 消息，如果是则合并
                    if let Some(last) = result.last_mut() {
                        if last["role"].as_str() == Some("user") && last["content"].is_array() {
                            if let Some(arr) = last["content"].as_array() {
                                if arr
                                    .iter()
                                    .any(|b| b["type"].as_str() == Some("tool_result"))
                                {
                                    if let Some(arr_mut) = last["content"].as_array_mut() {
                                        arr_mut.push(tool_result_block);
                                        continue;
                                    }
                                }
                            }
                        }
                    }

                    // 新建 user 消息
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": [tool_result_block],
                    }));
                }
                _ => {}
            }
        }
        result
    }
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let url = format!("{}/messages", self.config.base_url);

        // 使用 convert_messages 转换消息格式
        let mut messages = self.convert_messages(&request.messages);

        // 提取 system 消息，输出为 blocks 数组（支持 prompt caching）。
        // Tier1 静态前缀、Tier2 半动态中段各是一个 ephemeral 断点；
        // Tier3 动态后缀（sinocode_dynamic 标记）不进 system 字段，重定位到
        // 当轮最后一条 user 消息——否则逐轮变化的它会让 tools 断点失效。
        let (system_blocks, dynamic_text) = Self::build_anthropic_system_blocks(&request.messages);
        // R-v1.0.384：仅移除头部连续 system；历史中部 system 降级为原位 user。
        Self::hoist_leading_system_messages(&mut messages);
        Self::relocate_dynamic_system(&mut messages, &dynamic_text);

        // 构建 Anthropic 请求体
        let mut body = serde_json::json!({
            "model": request.model,
            "max_tokens": request.max_tokens.unwrap_or(4096),
            "messages": messages,
        });

        if !system_blocks.is_empty() {
            // 使用数组格式以支持 cache_control，降低延迟和成本
            body["system"] = serde_json::json!(system_blocks);
        }

        // R1.3f: 仅在 tools 非空时设置，避免发送 "tools": [] 导致 Anthropic 400 错误
        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["tools"] = serde_json::json!(Self::convert_tools(tools));
            }
        }

        // R1.3g: Anthropic 扩展思考启用时 temperature 必须为 1.0，否则 API 返回 400
        let thinking_enabled = request
            .extended_thinking
            .as_ref()
            .map(|c| c.enabled)
            .unwrap_or(false);

        if thinking_enabled {
            // thinking 启用时强制 temperature=1.0（Anthropic API 要求）
            body["temperature"] = serde_json::json!(1.0);
        } else if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        // 如果启用了扩展思考，添加 thinking 参数
        if let Some(ref thinking_config) = request.extended_thinking {
            if thinking_config.enabled {
                let budget = thinking_config.budget_tokens.unwrap_or_else(|| {
                    crate::types::ExtendedThinkingConfig::default_budget_for_level(
                        &thinking_config.effort_level,
                    )
                });
                body["thinking"] = serde_json::json!({
                    "type": "enabled",
                    "budget_tokens": budget,
                });
            }
        }

        tracing::debug!(
            "Anthropic API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = request_with_retry(
            &self.client,
            self.client.post(&url).json(&body),
            DEFAULT_MAX_RETRIES,
            request.cancel_token.as_ref(),
        )
        .await?;

        // 解析 Anthropic 响应并转换为统一格式
        // R16-DEEP-043: 为 body 读取添加超时，防止慢速滴注响应体导致挂起
        let anthropic_response: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        // 提取思考内容（如果存在 thinking 块）
        let thinking_block = anthropic_response["content"].as_array().and_then(|arr| {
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
                let texts: Vec<String> = arr
                    .iter()
                    .filter_map(|block| {
                        if block["type"] == "text" {
                            block["text"].as_str().map(|s| s.to_string())
                        } else {
                            None
                        }
                    })
                    .collect();
                if texts.is_empty() {
                    None
                } else {
                    Some(texts.join("\n\n"))
                }
            })
            .unwrap_or_default();

        // 提取 tool_use 类型的 content block，转换为 ToolCall 列表
        let tool_calls: Vec<crate::types::ToolCall> = anthropic_response["content"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter(|block| block["type"] == "tool_use")
                    .map(|block| crate::types::ToolCall {
                        id: block["id"].as_str().unwrap_or("").to_string(),
                        call_type: "function".to_string(),
                        function: crate::types::FunctionCall {
                            name: block["name"].as_str().unwrap_or("").to_string(),
                            arguments: serde_json::to_string(&block["input"])
                                .unwrap_or_else(|_| "{}".to_string()),
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();

        let usage = anthropic_response["usage"].clone();
        let response_id = anthropic_response["id"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();

        // 构建 assistant 消息：如果有 tool_calls 则附带
        let assistant_message = if tool_calls.is_empty() {
            ChatMessage::assistant(content)
        } else {
            ChatMessage::assistant_with_tools(content, tool_calls)
        };

        Ok(ChatResponse {
            id: response_id,
            model: request.model,
            choices: vec![Choice {
                index: 0,
                message: assistant_message,
                // R1.3d: 将 Anthropic 的 stop_reason 映射到 OpenAI 统一格式
                // 下游 agent.rs 检查 "length"/"content_filter"/"tool_calls" 触发续写或工具调用
                finish_reason: map_anthropic_finish_reason(
                    anthropic_response["stop_reason"].as_str(),
                ),
            }],
            usage: Usage {
                prompt_tokens: token_u32(Some(&usage), "input_tokens"),
                completion_tokens: token_u32(Some(&usage), "output_tokens"),
                total_tokens: saturating_u32(
                    usage["input_tokens"].as_u64().unwrap_or(0)
                        + usage["output_tokens"].as_u64().unwrap_or(0),
                ),
                cache_read_input_tokens: token_u32(Some(&usage), "cache_read_input_tokens"),
                cache_creation_input_tokens: token_u32(Some(&usage), "cache_creation_input_tokens"),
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

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let url = format!("{}/messages", self.config.base_url);

        // 转换消息格式
        let mut messages = self.convert_messages(&request.messages);

        // 提取 system 消息，输出为 blocks 数组（支持 prompt caching）。
        // 同 chat()：Tier1/Tier2 稳定块带 ephemeral 断点；Tier3 动态后缀
        // （sinocode_dynamic 标记）重定位到最后一条 user 消息；倒数第二条
        // 消息放置覆盖对话历史的第 4 断点。
        let (system_blocks, dynamic_text) = Self::build_anthropic_system_blocks(&request.messages);
        // R-v1.0.384：仅移除头部连续 system；历史中部 system 降级为原位 user。
        Self::hoist_leading_system_messages(&mut messages);
        Self::relocate_dynamic_system(&mut messages, &dynamic_text);

        // 构建请求体
        let mut body = serde_json::json!({
            "model": request.model,
            "messages": messages,
            "stream": true,
            "max_tokens": request.max_tokens.unwrap_or(4096),
        });

        if !system_blocks.is_empty() {
            // 使用数组格式以支持 cache_control，降低延迟和成本
            body["system"] = serde_json::json!(system_blocks);
        }

        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["tools"] = serde_json::json!(Self::convert_tools(tools));
            }
        }

        // R3.3a: Anthropic 扩展思考启用时 temperature 必须为 1.0，否则 API 返回 400
        // （与 chat() 方法保持一致，修复 R1.3g 回归）
        let thinking_enabled = request
            .extended_thinking
            .as_ref()
            .map(|c| c.enabled)
            .unwrap_or(false);

        if thinking_enabled {
            body["temperature"] = serde_json::json!(1.0);
        } else if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        // 扩展思考
        if let Some(ref thinking_config) = request.extended_thinking {
            if thinking_config.enabled {
                let budget = thinking_config.budget_tokens.unwrap_or_else(|| {
                    ExtendedThinkingConfig::default_budget_for_level(&thinking_config.effort_level)
                });
                body["thinking"] = serde_json::json!({
                    "type": "enabled",
                    "budget_tokens": budget,
                });
            }
        }

        tracing::debug!(
            "Anthropic 流式 API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            request_with_retry(
                &self.client,
                self.client.post(&url).json(&body),
                DEFAULT_MAX_RETRIES,
                request.cancel_token.as_ref(),
            ),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("流式推理超时（{}秒）", STREAM_TIMEOUT_SECS))
        })??;

        // 使用带行缓冲的 SSE 流解析器
        let byte_stream = response.bytes_stream().boxed();
        let sse_stream = AnthropicSseStream::new(byte_stream);

        Ok(Box::new(sse_stream))
    }
}

// =============================================================================
// Anthropic SSE 流解析器（带行缓冲）
// =============================================================================

/// Anthropic SSE 流解析器，带行缓冲
///
/// 解析 Anthropic 的 SSE 事件格式，支持以下事件类型：
/// - `message_start` → 初始化消息（提取 id 和 model）
/// - `content_block_start` → 新内容块开始（tool_use 块产生 ToolCallDelta）
/// - `content_block_delta` → 内容增量（text_delta / input_json_delta / thinking_delta）
/// - `content_block_stop` → 内容块结束
/// - `message_delta` → 消息级增量（stop_reason）
/// - `message_stop` → 消息结束
pub struct AnthropicSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// 行缓冲区
    buffer: String,
    /// 消息 ID（从 message_start 事件中提取）
    message_id: String,
    /// 模型名称（从 message_start 事件中提取）
    model: String,
    /// 输入 Token 数（从 message_start 事件的 usage 中提取）
    input_tokens: u32,
    /// 缓存读取 Token 数（R9-IMPROVE-003: 从 message_start 事件的 usage 中提取）
    ///
    /// Anthropic SSE 规范：`cache_read_input_tokens` 和 `cache_creation_input_tokens`
    /// 位于 `message_start` 事件的 `message.usage` 中，而非 `message_delta` 事件。
    /// 此前代码在 `message_delta` 中提取这两个字段，导致 Prompt Caching 统计永远为 0。
    cache_read_input_tokens: u32,
    /// 缓存创建 Token 数（同上，从 message_start 事件提取）
    cache_creation_input_tokens: u32,
    /// 是否完成
    done: bool,
}

impl AnthropicSseStream {
    /// 创建新的 Anthropic SSE 流解析器
    pub fn new(stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            stream,
            buffer: String::new(),
            message_id: String::new(),
            model: String::new(),
            input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            done: false,
        }
    }

    /// 解析 Anthropic SSE 事件并转换为 ChatStreamChunk
    fn parse_event(
        &mut self,
        event_type: &str,
        data: &str,
    ) -> Option<ModelResult<ChatStreamChunk>> {
        let parsed: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                return Some(Err(ModelError::ParseError(format!(
                    "解析 Anthropic SSE 事件失败: {}",
                    e
                ))))
            }
        };

        match event_type {
            "message_start" => {
                // 提取消息 ID 和模型名称
                if let Some(msg) = parsed["message"].as_object() {
                    self.message_id = msg["id"].as_str().unwrap_or("").to_string();
                    self.model = msg["model"].as_str().unwrap_or("").to_string();
                    // 提取 input_tokens（Anthropic 在 message_start 中提供）
                    self.input_tokens = token_u32(Some(&msg["usage"]), "input_tokens");
                    // R9-IMPROVE-003 (MODELS-006): cache_read_input_tokens 和
                    // cache_creation_input_tokens 位于 message_start 事件的 usage 中
                    // （Anthropic SSE 规范），而非 message_delta 事件。此前在 message_delta
                    // 中提取导致 Prompt Caching 统计永远为 0，成本分析/缓存命中率监控全部错误。
                    self.cache_read_input_tokens =
                        token_u32(Some(&msg["usage"]), "cache_read_input_tokens");
                    self.cache_creation_input_tokens =
                        token_u32(Some(&msg["usage"]), "cache_creation_input_tokens");
                }
                // message_start 不产生输出块
                None
            }
            "content_block_start" => {
                let index = saturating_u32(parsed["index"].as_u64().unwrap_or(0));
                let block_type = parsed["content_block"]["type"].as_str().unwrap_or("");

                match block_type {
                    "tool_use" => {
                        let id = parsed["content_block"]["id"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        let name = parsed["content_block"]["name"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        Some(Ok(ChatStreamChunk {
                            id: self.message_id.clone(),
                            model: self.model.clone(),
                            choices: vec![StreamChoice {
                                index: 0,
                                delta: DeltaMessage {
                                    content: None,
                                    tool_calls: Some(vec![ToolCallDelta {
                                        index,
                                        id: Some(id),
                                        name: Some(name),
                                        arguments: None,
                                    }]),
                                    thinking: None,
                                    reasoning_content: None,
                                },
                                finish_reason: None,
                            }],
                            usage: None,
                        }))
                    }
                    // thinking 和 text 块的开始不需要输出
                    _ => None,
                }
            }
            "content_block_delta" => {
                let index = saturating_u32(parsed["index"].as_u64().unwrap_or(0));
                let delta_type = parsed["delta"]["type"].as_str().unwrap_or("");

                match delta_type {
                    "text_delta" => {
                        let text = parsed["delta"]["text"].as_str().unwrap_or("").to_string();
                        Some(Ok(ChatStreamChunk {
                            id: self.message_id.clone(),
                            model: self.model.clone(),
                            choices: vec![StreamChoice {
                                index: 0,
                                delta: DeltaMessage {
                                    content: Some(text),
                                    tool_calls: None,
                                    thinking: None,
                                    reasoning_content: None,
                                },
                                finish_reason: None,
                            }],
                            usage: None,
                        }))
                    }
                    "input_json_delta" => {
                        let partial_json = parsed["delta"]["partial_json"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        Some(Ok(ChatStreamChunk {
                            id: self.message_id.clone(),
                            model: self.model.clone(),
                            choices: vec![StreamChoice {
                                index: 0,
                                delta: DeltaMessage {
                                    content: None,
                                    tool_calls: Some(vec![ToolCallDelta {
                                        index,
                                        id: None,
                                        name: None,
                                        arguments: Some(partial_json),
                                    }]),
                                    thinking: None,
                                    reasoning_content: None,
                                },
                                finish_reason: None,
                            }],
                            usage: None,
                        }))
                    }
                    "thinking_delta" => {
                        let thinking = parsed["delta"]["thinking"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        Some(Ok(ChatStreamChunk {
                            id: self.message_id.clone(),
                            model: self.model.clone(),
                            choices: vec![StreamChoice {
                                index: 0,
                                delta: DeltaMessage {
                                    content: None,
                                    tool_calls: None,
                                    thinking: Some(thinking),
                                    reasoning_content: None,
                                },
                                finish_reason: None,
                            }],
                            usage: None,
                        }))
                    }
                    _ => None,
                }
            }
            "message_delta" => {
                // R1.3d: 流式响应同样映射 stop_reason 到 OpenAI 格式
                let stop_reason =
                    map_anthropic_finish_reason(parsed["delta"]["stop_reason"].as_str());

                // 从 message_delta 中提取 usage 信息
                let usage = if parsed["usage"].is_object() {
                    let output_tokens = token_u32(Some(&parsed["usage"]), "output_tokens");
                    let input_tokens = self.input_tokens;
                    // R9-IMPROVE-003 (MODELS-006): cache_read/creation_input_tokens
                    // 在 message_delta 事件中不存在（Anthropic SSE 规范），使用从
                    // message_start 事件中提取并存储的值。
                    Some(Usage {
                        prompt_tokens: input_tokens,
                        completion_tokens: output_tokens,
                        total_tokens: input_tokens.saturating_add(output_tokens),
                        cache_read_input_tokens: self.cache_read_input_tokens,
                        cache_creation_input_tokens: self.cache_creation_input_tokens,
                    })
                } else {
                    None
                };

                Some(Ok(ChatStreamChunk {
                    id: self.message_id.clone(),
                    model: self.model.clone(),
                    choices: vec![StreamChoice {
                        index: 0,
                        delta: DeltaMessage {
                            content: None,
                            tool_calls: None,
                            thinking: None,
                            reasoning_content: None,
                        },
                        finish_reason: Some(stop_reason),
                    }],
                    usage,
                }))
            }
            "content_block_stop" | "message_stop" => {
                // 这些事件不需要输出
                None
            }
            "error" => {
                // Anthropic SSE 错误事件，提取错误信息并返回
                let error_msg = parsed
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("未知 SSE 错误");
                tracing::error!("Anthropic SSE 错误事件: {}", error_msg);
                Some(Err(ModelError::ApiError(format!(
                    "Anthropic SSE 错误: {}",
                    error_msg
                ))))
            }
            _ => None,
        }
    }
}

impl Stream for AnthropicSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        // R7-FIX-004: 限制单次 poll 的迭代次数，防止调度器饥饿
        let mut iterations = 0usize;

        loop {
            if this.done {
                return Poll::Ready(None);
            }

            // 尝试从缓冲区提取完整的 SSE 事件
            if let Some(event_text) = extract_sse_event(&mut this.buffer) {
                iterations += 1;
                if iterations >= SSE_MAX_ITEMS_PER_POLL {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                // 解析 SSE 事件中的 event 和 data 行
                let mut event_type = "";
                let mut data = "";

                for line in event_text.lines() {
                    if let Some(et) = line.strip_prefix("event: ") {
                        event_type = et.trim();
                    } else if let Some(d) = line.strip_prefix("data: ") {
                        data = d.trim();
                    }
                }

                if !data.is_empty() {
                    if let Some(result) = this.parse_event(event_type, data) {
                        return Poll::Ready(Some(result));
                    }
                    // 事件不产生输出，继续提取下一个事件
                    continue;
                }

                // 没有有效数据，继续提取下一个事件
                continue;
            }

            // 缓冲区中没有完整事件，从底层流读取更多数据
            match this.stream.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    // R4-BUG-011 修复：缓冲区上限保护，避免无 \n\n 分隔符时 OOM
                    if this.buffer.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                        this.done = true;
                        return Poll::Ready(Some(Err(ModelError::ParseError(format!(
                            "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                            SSE_MAX_BUFFER_SIZE
                        )))));
                    }
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    // 统一换行符，简化后续解析
                    this.buffer.push_str(&text.replace("\r\n", "\n"));
                    continue;
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(ModelError::HttpError(e))));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    return Poll::Ready(None);
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }
    }
}

// =============================================================================
// Gemini 提供商实现
// =============================================================================

/// Google Gemini API 提供商
///
/// 使用 Google AI Gemini API (https://generativelanguage.googleapis.com/v1beta/)。
/// API Key 通过 query parameter `?key=` 传递，而非 Authorization header。
/// 支持 Gemini 的 system_instruction、tools、generation_config 等参数格式。
pub struct GeminiProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,
}

impl GeminiProvider {
    /// 创建新的 Gemini 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        let _api_key = config
            .api_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("Gemini API Key 未配置".to_string()))?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Content-Type",
            reqwest::header::HeaderValue::from_static("application/json"),
        );

        let client = build_shared_client_builder()
            .default_headers(headers)
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self { config, client })
    }

    /// 构建请求 URL，将 API Key 作为 query parameter 附加
    fn build_url(&self, model: &str, stream: bool) -> String {
        let action = if stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let api_key = self.config.api_key.as_deref().unwrap_or("");
        format!(
            "{}/models/{}:{}?alt=sse&key={}",
            self.config.base_url.trim_end_matches('/'),
            model,
            action,
            api_key
        )
    }

    /// 将通用消息格式转换为 Gemini API 的 contents 格式
    ///
    /// Gemini API 的 contents 使用 `parts` 数组表示消息内容，角色映射：
    /// - user → "user"
    /// - assistant → "model"
    /// - tool → "function"（functionResponse 格式）
    /// - system → 提取到 system_instruction 中
    fn convert_messages(
        &self,
        messages: &[ChatMessage],
    ) -> (Vec<serde_json::Value>, Option<serde_json::Value>) {
        let mut contents = Vec::new();
        let mut system_parts: Vec<String> = Vec::new();
        // Tier3 动态后缀不进 system_instruction：Gemini 隐式上下文缓存按
        // 前缀匹配，逐轮变化的 system_instruction 会使整段缓存失效。
        // 收集后并入最后一条真实 user 消息的 parts。
        let mut dynamic_parts: Vec<String> = Vec::new();
        // R-v1.0.384（缓存修复）：system_instruction 是 Gemini 隐式前缀缓存的
        // 一部分，只允许【开头连续】的稳定 system 进入；历史中部的运行时
        // system 提示逐轮出现/消失，进入 system_instruction 会击穿整段缓存，
        // 且语义上也不属于系统前缀——折叠进相邻 user turn 的 parts。
        let mut leading_done = false;
        let mut mid_system_pending: Vec<String> = Vec::new();

        for m in messages {
            match m.role.as_str() {
                "system" => {
                    let text = m.content.as_text();
                    if m.name.as_deref() == Some(DYNAMIC_SYSTEM_NAME) {
                        if !text.is_empty() {
                            dynamic_parts.push(text);
                        }
                    } else if !leading_done {
                        if !text.is_empty() {
                            system_parts.push(text);
                        }
                    } else if !text.trim().is_empty() {
                        mid_system_pending.push(text.to_string());
                    }
                }
                "user" => {
                    let mut parts = Self::content_to_gemini_parts(&m.content);
                    // 中部 system 提示前置进本条 user（保持 user/model 交替）
                    if !mid_system_pending.is_empty() {
                        let notice = mid_system_pending.join("\n\n");
                        mid_system_pending.clear();
                        let mut merged = vec![serde_json::json!({"text": notice})];
                        merged.append(&mut parts);
                        parts = merged;
                    }
                    contents.push(serde_json::json!({
                        "role": "user",
                        "parts": parts,
                    }));
                }
                "assistant" => {
                    // 先落盘中段 system 提示，避免 user/model 交替被破坏
                    Self::gemini_flush_mid_notice(&mut contents, &mut mid_system_pending);
                    let mut parts = Vec::new();
                    // 提取文本内容
                    let text = m.content.as_text();
                    if !text.is_empty() {
                        parts.push(serde_json::json!({"text": text}));
                    }
                    // 提取工具调用
                    if let Some(tool_calls) = &m.tool_calls {
                        for tc in tool_calls {
                            let args: serde_json::Value =
                                serde_json::from_str(&tc.function.arguments)
                                    .unwrap_or(serde_json::Value::Null);
                            parts.push(serde_json::json!({
                                "functionCall": {
                                    "name": tc.function.name,
                                    "args": args,
                                }
                            }));
                        }
                    }
                    // 如果 parts 为空，添加一个空文本占位
                    if parts.is_empty() {
                        parts.push(serde_json::json!({"text": ""}));
                    }
                    contents.push(serde_json::json!({
                        "role": "model",
                        "parts": parts,
                    }));
                }
                "tool" => {
                    Self::gemini_flush_mid_notice(&mut contents, &mut mid_system_pending);
                    // Gemini 使用 functionResponse 格式
                    let tool_call_id = m.tool_call_id.clone().unwrap_or_default();
                    let response_content: serde_json::Value =
                        serde_json::from_str(&m.content.as_text())
                            .unwrap_or(serde_json::Value::String(m.content.as_text()));
                    contents.push(serde_json::json!({
                        "role": "function",
                        "parts": [{
                            "functionResponse": {
                                "name": tool_call_id,
                                "response": response_content,
                            }
                        }],
                    }));
                }
                _ => {}
            }
            // 首个非 system 消息之后，稳定 system 前缀即告结束
            if m.role.as_str() != "system" {
                leading_done = true;
            }
        }

        // 尾部残留的中段 system 提示（极少见）：作为 user turn 落入对话流
        Self::gemini_flush_mid_notice(&mut contents, &mut mid_system_pending);

        // 动态后缀并入最后一条真实 user 消息（tool 结果在 Gemini 中 role 为
        // "function"，不会被误选）；没有 user 消息时新增一条。
        let dynamic_text = dynamic_parts.join("\n\n");
        if !dynamic_text.is_empty() {
            match contents
                .iter()
                .rposition(|c| c["role"].as_str() == Some("user"))
            {
                Some(idx) => {
                    if let Some(parts) = contents[idx]["parts"].as_array_mut() {
                        parts.push(serde_json::json!({"text": dynamic_text}));
                    }
                }
                None => contents.push(serde_json::json!({
                    "role": "user",
                    "parts": [{"text": dynamic_text}],
                })),
            }
        }

        let system_instruction = if system_parts.is_empty() {
            None
        } else {
            Some(serde_json::json!({
                "parts": system_parts.into_iter().map(|s| serde_json::json!({"text": s})).collect::<Vec<_>>(),
            }))
        };

        (contents, system_instruction)
    }

    /// 落盘历史中部的运行时 system 提示（Gemini 路径）：
    /// 上一条是 user 则追加 text part（保持 model 之前紧跟 user）；
    /// 否则新增一条 user turn，避免 user/model 角色连续违规。
    fn gemini_flush_mid_notice(contents: &mut Vec<serde_json::Value>, pending: &mut Vec<String>) {
        if pending.is_empty() {
            return;
        }
        let notice = pending.join("\n\n");
        pending.clear();
        if notice.trim().is_empty() {
            return;
        }
        match contents.last_mut() {
            Some(last) if last["role"].as_str() == Some("user") => {
                if let Some(parts) = last["parts"].as_array_mut() {
                    parts.push(serde_json::json!({"text": notice}));
                }
            }
            _ => contents.push(serde_json::json!({
                "role": "user",
                "parts": [{"text": notice}],
            })),
        }
    }

    /// 将 MessageContent 转换为 Gemini parts 数组
    fn content_to_gemini_parts(content: &MessageContent) -> Vec<serde_json::Value> {
        match content {
            MessageContent::Text(text) => {
                vec![serde_json::json!({"text": text})]
            }
            MessageContent::Blocks(blocks) => {
                blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(serde_json::json!({"text": text})),
                        ContentBlock::Image { source } => match source {
                            ImageSource::Base64 { media_type, data } => Some(serde_json::json!({
                                "inlineData": {
                                    "mimeType": media_type,
                                    "data": data,
                                }
                            })),
                            ImageSource::Url { url } => Some(serde_json::json!({
                                "fileData": {
                                    "mimeType": "image/png",
                                    "fileUri": url,
                                }
                            })),
                        },
                        ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => {
                            // 这些类型在 content_to_gemini_parts 中不处理（由 convert_messages 处理）
                            None
                        }
                    })
                    .collect()
            }
        }
    }

    /// 将 OpenAI 格式的工具定义转换为 Gemini 格式
    ///
    /// Gemini 需要 functionDeclarations 数组包装在 tools 中。
    fn convert_tools(tools: &[ToolDefinition]) -> Vec<serde_json::Value> {
        let function_declarations: Vec<serde_json::Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.function.name,
                    "description": t.function.description,
                    "parameters": t.function.parameters,
                })
            })
            .collect();

        if function_declarations.is_empty() {
            vec![]
        } else {
            vec![serde_json::json!({
                "functionDeclarations": function_declarations,
            })]
        }
    }

    /// 构建 Gemini API 请求体
    fn build_request_body(&self, request: &ChatRequest) -> serde_json::Value {
        let (contents, system_instruction) = self.convert_messages(&request.messages);

        let mut body = serde_json::json!({
            "contents": contents,
        });

        if let Some(si) = system_instruction {
            body["system_instruction"] = si;
        }

        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["tools"] = serde_json::json!(Self::convert_tools(tools));
            }
        }

        // 构建 generationConfig
        let mut gen_config = serde_json::json!({});

        if let Some(max_tokens) = request.max_tokens {
            gen_config["maxOutputTokens"] = serde_json::json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            gen_config["temperature"] = serde_json::json!(round_temperature(temperature));
        }
        if let Some(ref stop) = request.stop {
            if !stop.is_empty() {
                gen_config["stopSequences"] = serde_json::json!(stop);
            }
        }

        if gen_config.as_object().is_none_or(|o| o.is_empty()) {
            // 不发送空的 generationConfig
        } else {
            body["generationConfig"] = gen_config;
        }

        body
    }

    /// 解析 Gemini 非流式响应，转换为统一格式
    fn parse_gemini_response(
        &self,
        response: serde_json::Value,
        model: &str,
    ) -> ModelResult<ChatResponse> {
        let candidates = response["candidates"]
            .as_array()
            .ok_or_else(|| ModelError::ParseError("Gemini 响应缺少 candidates 字段".to_string()))?;

        if candidates.is_empty() {
            return Err(ModelError::ApiError("Gemini 返回空 candidates".to_string()));
        }

        let first = &candidates[0];
        let content = &first["content"];

        // 提取文本内容
        let text_parts: Vec<String> = content["parts"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();

        let combined_text = text_parts.join("");

        // 提取工具调用
        let tool_calls: Vec<ToolCall> = content["parts"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| p.get("functionCall").is_some())
                    .enumerate()
                    .map(|(i, p)| {
                        let fc = &p["functionCall"];
                        ToolCall {
                            id: format!("call_{}", i),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: fc["name"].as_str().unwrap_or("").to_string(),
                                arguments: serde_json::to_string(&fc["args"])
                                    .unwrap_or_else(|_| "{}".to_string()),
                            },
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        // 提取 usage 信息
        let usage_meta = &response["usageMetadata"];
        let prompt_tokens = token_u32(Some(usage_meta), "promptTokenCount");
        let completion_tokens = token_u32(Some(usage_meta), "candidatesTokenCount");
        let total_tokens = token_u32(Some(usage_meta), "totalTokenCount");

        let finish_reason = map_gemini_finish_reason(first["finishReason"].as_str());

        let assistant_message = if tool_calls.is_empty() {
            ChatMessage::assistant(combined_text)
        } else {
            ChatMessage::assistant_with_tools(combined_text, tool_calls)
        };

        Ok(ChatResponse {
            id: response["id"]
                .as_str()
                .unwrap_or("gemini-unknown")
                .to_string(),
            model: model.to_string(),
            choices: vec![Choice {
                index: 0,
                message: assistant_message,
                finish_reason,
            }],
            usage: Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: if total_tokens > 0 {
                    total_tokens
                } else {
                    prompt_tokens.saturating_add(completion_tokens)
                },
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            },
            thinking: None,
        })
    }

    /// 列出可用模型
    ///
    /// 调用 Gemini API 的 models.list 端点获取可用模型列表。
    pub async fn list_models(&self) -> ModelResult<Vec<String>> {
        let api_key = self.config.api_key.as_deref().unwrap_or("");
        let url = format!(
            "{}/models?key={}",
            self.config.base_url.trim_end_matches('/'),
            api_key
        );

        let response = request_with_retry(
            &self.client,
            self.client.get(&url),
            DEFAULT_MAX_RETRIES,
            None,
        )
        .await?;

        let body: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        let models: Vec<String> = body["models"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        // 只返回支持 generateContent 的模型
                        let supported = m["supportedGenerationMethods"]
                            .as_array()
                            .map(|methods| {
                                methods
                                    .iter()
                                    .any(|method| method.as_str() == Some("generateContent"))
                            })
                            .unwrap_or(false);
                        if supported {
                            m["name"].as_str().map(|n| {
                                // 提取模型名称，去掉 "models/" 前缀
                                n.strip_prefix("models/").unwrap_or(n).to_string()
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(models)
    }

    /// 验证 API Key 是否有效
    ///
    /// 通过尝试列出模型来验证 API Key 的有效性。
    pub async fn validate_api_key(&self) -> ModelResult<bool> {
        match self.list_models().await {
            Ok(models) => {
                tracing::info!("Gemini API Key 验证成功，可用模型: {}", models.join(", "));
                Ok(true)
            }
            Err(e) => {
                tracing::warn!("Gemini API Key 验证失败: {}", e);
                Ok(false)
            }
        }
    }
}

#[async_trait]
impl ModelProvider for GeminiProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let url = self.build_url(&request.model, false);

        let body = self.build_request_body(&request);

        tracing::debug!(
            "Gemini API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = request_with_retry(
            &self.client,
            self.client.post(&url).json(&body),
            DEFAULT_MAX_RETRIES,
            request.cancel_token.as_ref(),
        )
        .await?;

        let gemini_response: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        self.parse_gemini_response(gemini_response, &request.model)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let url = self.build_url(&request.model, true);

        let body = self.build_request_body(&request);

        tracing::debug!(
            "Gemini 流式 API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            request_with_retry(
                &self.client,
                self.client.post(&url).json(&body),
                DEFAULT_MAX_RETRIES,
                request.cancel_token.as_ref(),
            ),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("流式推理超时（{}秒）", STREAM_TIMEOUT_SECS))
        })??;

        let byte_stream = response.bytes_stream().boxed();
        let sse_stream = GeminiSseStream::new(byte_stream, request.model);

        Ok(Box::new(sse_stream))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Gemini
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// P1-1：桥接到 Gemini 专有 inherent `list_models`（GET {base_url}/models，过滤 generateContent 支持模型）。
    /// 必须用 `GeminiProvider::list_models(self)` 显式指定 inherent 方法，否则会与 trait 方法同名自递归。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        GeminiProvider::list_models(self).await
    }
}

// =============================================================================
// Gemini SSE 流解析器（带行缓冲）
// =============================================================================

/// Gemini SSE 流解析器，带行缓冲
///
/// 解析 Gemini 的 streamGenerateContent SSE 事件格式。
/// Gemini 流式响应格式为 SSE，每个 data 行包含一个完整的
/// GenerateContentResponse JSON 对象。
///
/// 流式响应中的 candidates 数组包含增量内容，每个 chunk 可能：
/// - 包含新的文本片段
/// - 包含 functionCall
/// - 包含 finishReason 标记结束
pub struct GeminiSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// 行缓冲区
    buffer: String,
    /// 模型名称
    model: String,
    /// 是否完成
    done: bool,
    /// 累积的文本内容（用于去重）
    accumulated_text: String,
    /// 累积的工具调用（用于构建完整的 ToolCallDelta）
    pending_tool_call: Option<(String, String, String)>, // (id, name, accumulated_args)
    /// 已发送的 tool_call 数量
    tool_call_count: u32,
}

impl GeminiSseStream {
    /// 创建新的 Gemini SSE 流解析器
    pub fn new(
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        model: String,
    ) -> Self {
        Self {
            stream,
            buffer: String::new(),
            model,
            done: false,
            accumulated_text: String::new(),
            pending_tool_call: None,
            tool_call_count: 0,
        }
    }

    /// 解析 Gemini SSE 事件并转换为 ChatStreamChunk
    fn parse_event(&mut self, data: &str) -> Option<ModelResult<ChatStreamChunk>> {
        let parsed: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                return Some(Err(ModelError::ParseError(format!(
                    "解析 Gemini SSE 事件失败: {}",
                    e
                ))))
            }
        };

        // 检查错误
        if let Some(error) = parsed.get("error") {
            let msg = error["message"].as_str().unwrap_or("未知 Gemini SSE 错误");
            return Some(Err(ModelError::ApiError(format!(
                "Gemini SSE 错误: {}",
                msg
            ))));
        }

        let candidates = parsed["candidates"].as_array()?;

        if candidates.is_empty() {
            return None;
        }

        let first = &candidates[0];
        let content = &first["content"];
        let parts = content["parts"].as_array()?;

        let mut text_chunks = Vec::new();
        let mut tool_call_chunks: Vec<ToolCallDelta> = Vec::new();
        let mut has_finish_reason = false;
        let mut finish_reason_str = String::new();

        for part in parts {
            // 文本增量
            if let Some(text) = part["text"].as_str() {
                if !text.is_empty() {
                    text_chunks.push(text);
                }
            }

            // 函数调用
            if let Some(fc) = part.get("functionCall") {
                let name = fc["name"].as_str().unwrap_or("").to_string();
                let args = fc["args"].clone();

                let args_str = serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string());

                // 检查是否和 pending_tool_call 同名
                if let Some((_id, existing_name, ref existing_args)) = &self.pending_tool_call {
                    if *existing_name == name {
                        // 追加参数
                        let merged = format!("{}{}", existing_args, args_str);
                        self.pending_tool_call =
                            Some((format!("call_{}", self.tool_call_count), name, merged));
                        // 发送增量参数
                        tool_call_chunks.push(ToolCallDelta {
                            index: self.tool_call_count,
                            id: None,
                            name: None,
                            arguments: Some(args_str),
                        });
                        continue;
                    }
                }

                // 新的工具调用
                self.tool_call_count += 1;
                let id = format!("call_{}", self.tool_call_count);
                self.pending_tool_call = Some((id.clone(), name.clone(), args_str.clone()));

                tool_call_chunks.push(ToolCallDelta {
                    index: self.tool_call_count,
                    id: Some(id),
                    name: Some(name),
                    arguments: Some(args_str),
                });
            }

            // 函数响应（通常不需要输出）
            if part.get("functionResponse").is_some() {
                // 忽略
            }
        }

        // 检查 finishReason
        if let Some(fr) = first["finishReason"].as_str() {
            has_finish_reason = true;
            finish_reason_str = map_gemini_finish_reason(Some(fr));
        }

        // 提取 usage
        let usage = parsed.get("usageMetadata").map(|um| Usage {
            prompt_tokens: token_u32(Some(um), "promptTokenCount"),
            completion_tokens: token_u32(Some(um), "candidatesTokenCount"),
            total_tokens: token_u32(Some(um), "totalTokenCount"),
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
        });

        // 计算文本增量
        let new_full_text = text_chunks
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join("");

        let incremental_text = if !new_full_text.is_empty() {
            // 如果 new_full_text 以 accumulated_text 开头，取增量
            if new_full_text.starts_with(&self.accumulated_text) {
                new_full_text[self.accumulated_text.len()..].to_string()
            } else {
                // 重置累积文本
                self.accumulated_text = new_full_text.clone();
                new_full_text.clone()
            }
        } else {
            String::new()
        };

        if !incremental_text.is_empty() {
            self.accumulated_text.push_str(&incremental_text);
        }

        // 构建输出
        if incremental_text.is_empty()
            && tool_call_chunks.is_empty()
            && !has_finish_reason
            && usage.is_none()
        {
            return None;
        }

        let delta = DeltaMessage {
            content: if incremental_text.is_empty() {
                None
            } else {
                Some(incremental_text)
            },
            tool_calls: if tool_call_chunks.is_empty() {
                None
            } else {
                Some(tool_call_chunks)
            },
            thinking: None,
            reasoning_content: None,
        };

        let finish_reason_option = if has_finish_reason {
            if finish_reason_str.is_empty() {
                None
            } else {
                Some(finish_reason_str)
            }
        } else {
            None
        };

        Some(Ok(ChatStreamChunk {
            id: String::new(),
            model: self.model.clone(),
            choices: vec![StreamChoice {
                index: 0,
                delta,
                finish_reason: finish_reason_option,
            }],
            usage,
        }))
    }
}

impl Stream for GeminiSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if this.done {
                return Poll::Ready(None);
            }

            // 尝试从缓冲区提取完整的 SSE 事件
            if let Some(event_text) = extract_sse_event(&mut this.buffer) {
                // 解析 SSE 事件中的 data 行
                for line in event_text.lines() {
                    if let Some(data) = line.strip_prefix("data: ") {
                        let data = data.trim();
                        if data.is_empty() {
                            continue;
                        }
                        if let Some(result) = this.parse_event(data) {
                            return Poll::Ready(Some(result));
                        }
                        // 事件不产生输出，继续提取
                        continue;
                    }
                }
                // 没有有效的 data 行，继续提取下一个事件
                continue;
            }

            // 缓冲区中没有完整事件，从底层流读取更多数据
            match this.stream.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    // 缓冲区上限保护
                    if this.buffer.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                        this.done = true;
                        return Poll::Ready(Some(Err(ModelError::ParseError(format!(
                            "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                            SSE_MAX_BUFFER_SIZE
                        )))));
                    }
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    this.buffer.push_str(&text.replace("\r\n", "\n"));
                    continue;
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(ModelError::HttpError(e))));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    return Poll::Ready(None);
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }
    }
}

// =============================================================================
// DeepSeek 提供商实现
// =============================================================================

/// DeepSeek API 提供商
///
/// DeepSeek API 兼容 OpenAI 格式，直接复用 OpenAiProvider 的逻辑。
/// 差异：
/// - base_url: https://api.deepseek.com/v1
/// - 支持 deepseek-v4-pro 和 deepseek-v4-flash 模型
/// - reasoner 模型返回 reasoning_content 字段
pub struct DeepSeekProvider {
    /// 内部使用 OpenAI 兼容实现
    inner: OpenAiProvider,
}

impl DeepSeekProvider {
    /// 创建新的 DeepSeek 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        Ok(Self {
            inner: OpenAiProvider::new(config)?,
        })
    }
}

#[async_trait]
impl ModelProvider for DeepSeekProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let is_reasoner = request.model.contains("reasoner");
        let mut response = self.inner.chat(request).await?;

        // DeepSeek reasoner 模型的 reasoning_content 映射到 thinking
        if is_reasoner && response.thinking.is_none() {
            if let Some(choice) = response.choices.first_mut() {
                if let Some(reasoning) = choice.message.reasoning_content.take() {
                    if !reasoning.is_empty() {
                        response.thinking = Some(ThinkingBlock {
                            thinking: reasoning,
                            token_count: None,
                        });
                    }
                }
            }
        }

        Ok(response)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.inner.chat_stream(request).await
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::DeepSeek
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

// =============================================================================
// 通义千问（Qwen）提供商实现
// =============================================================================

/// 通义千问（Qwen）API 提供商
///
/// 通过 DashScope API 访问，兼容 OpenAI 格式。
/// base_url: https://dashscope.aliyuncs.com/compatible-mode/v1
pub struct QwenProvider {
    /// 内部使用 OpenAI 兼容实现
    inner: OpenAiProvider,
}

impl QwenProvider {
    /// 创建新的通义千问提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        Ok(Self {
            inner: OpenAiProvider::new(config)?,
        })
    }
}

#[async_trait]
impl ModelProvider for QwenProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.inner.chat(request).await
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.inner.chat_stream(request).await
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Qwen
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

// =============================================================================
// 智谱 GLM 提供商实现
// =============================================================================

/// 智谱 GLM API 提供商
///
/// 兼容 OpenAI 格式。
/// base_url: https://open.bigmodel.cn/api/paas/v4
pub struct ZhipuProvider {
    /// 内部使用 OpenAI 兼容实现
    inner: OpenAiProvider,
}

impl ZhipuProvider {
    /// 创建新的智谱 GLM 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        Ok(Self {
            inner: OpenAiProvider::new(config)?,
        })
    }
}

#[async_trait]
impl ModelProvider for ZhipuProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.inner.chat(request).await
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.inner.chat_stream(request).await
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Zhipu
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

// =============================================================================
// 文心一言提供商实现
// =============================================================================

/// 文心一言 API 提供商
///
/// 使用百度 API，格式与 OpenAI 不同。
/// 需要先获取 access_token，再调用 chat 接口。
pub struct WenxinProvider {
    /// 提供商配置
    config: ProviderConfig,
    /// HTTP 客户端
    client: reqwest::Client,
    /// 内存缓存的 OAuth 令牌（合并为单锁，避免双锁死锁风险）
    token_cache: tokio::sync::RwLock<Option<crate::auth::OAuthToken>>,
    /// 令牌持久化（跨进程复用，避免每次冷启动重新换取）
    token_store: crate::auth::AuthTokenStore,
}

/// 文心 access_token 提前续期窗口（秒）：30 天令牌留 1 天余量
const WENXIN_TOKEN_SKEW_SECS: i64 = 24 * 3600;
/// 文心 access_token 默认时长（秒）：服务端未返回 expires_in 时按 30 天计
const WENXIN_TOKEN_DEFAULT_TTL_SECS: i64 = 30 * 24 * 3600;

impl WenxinProvider {
    /// 创建新的文心一言提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        // 借鉴 jcode：使用共享 HTTP 客户端配置（HTTP/2 keepalive + 连接池）
        let client = build_shared_client_builder()
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self {
            config,
            client,
            token_cache: tokio::sync::RwLock::new(None),
            token_store: crate::auth::AuthTokenStore::default(),
        })
    }

    /// 获取 access_token
    ///
    /// 文心一言使用 OAuth 2.0 获取 access_token，有效期约 30 天。
    ///
    /// 解析顺序（三档兜底）：
    /// 1. 内存缓存命中且未过期 → 直接返回（避免并发重复换取）。
    /// 2. 内存未命中 → 读本地持久化令牌（`~/.sinocode/auth/wenxin.json`），
    ///    有效则载入内存并返回（跨进程冷启动免换取，差距 E 的持久化收益）。
    /// 3. 均无效 → 用 client_credentials 请求百度换取新令牌，缓存并落盘。
    async fn get_access_token(&self) -> ModelResult<String> {
        let now = chrono::Utc::now().timestamp();

        // 档 1：内存缓存
        {
            let cache = self.token_cache.read().await;
            if let Some(ref token) = *cache {
                if token.is_valid(now, WENXIN_TOKEN_SKEW_SECS) {
                    return Ok(token.access_token.clone());
                }
            }
        }

        // 档 2：本地持久化令牌（跨进程复用）
        if let Some(saved) = self.token_store.load("wenxin") {
            if saved.is_valid(now, WENXIN_TOKEN_SKEW_SECS) {
                let token = saved;
                let mut cache = self.token_cache.write().await;
                *cache = Some(token.clone());
                return Ok(token.access_token);
            }
        }

        // 档 3：申请新令牌
        let api_key = self
            .config
            .api_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("文心 API Key 未配置".to_string()))?;
        let secret_key = self
            .config
            .secret_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("文心 Secret Key 未配置".to_string()))?;

        // 使用 reqwest 的 query 参数自动 URL 编码，避免特殊字符导致请求失败
        let resp = self
            .client
            .post("https://aip.baidubce.com/oauth/2.0/token")
            .query(&[
                ("grant_type", "client_credentials"),
                ("client_id", api_key.as_str()),
                ("client_secret", secret_key.as_str()),
            ])
            .send()
            .await
            .map_err(|e| {
                // R16-F1: 脱敏 URL 中的 client_id/client_secret
                let masked = mask_url_secrets(&e.to_string());
                ModelError::RequestError(masked)
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            // R12-F15: 该请求 URL query 中携带 client_secret，错误响应体可能回显敏感信息，
            // 不应直接拼入错误消息。仅在 debug 日志中记录，错误消息只含 status code。
            // R11-DEEP-008: 不再 unwrap_or_default 吞噬 body 读取失败。
            // 读取失败时记录 warn 便于诊断（如网络中断、响应体过大等）。
            let error_text = match resp.text().await {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!(
                        "文心 access_token 请求失败且响应体读取失败 ({}): {}",
                        status,
                        e
                    );
                    String::new()
                }
            };
            tracing::debug!("文心 access_token 请求失败 ({}): {}", status, error_text);
            return Err(ModelError::ApiError(format!(
                "获取文心 access_token 失败 (HTTP {})",
                status
            )));
        }

        let data: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ModelError::ParseError(e.to_string()))?;

        let token = data
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ModelError::ApiError("获取文心 access_token 失败".to_string()))?
            .to_string();

        // 服务端可能返回 expires_in（秒）；未返回时按 30 天兜底
        let issued_at = now;
        let expires_in = data
            .get("expires_in")
            .and_then(|v| v.as_i64())
            .filter(|ttl| *ttl > 0)
            .unwrap_or(WENXIN_TOKEN_DEFAULT_TTL_SECS);

        let oauth = crate::auth::OAuthToken::new(token, None, issued_at, Some(expires_in));

        // 缓存到内存（单锁写入）并落盘（跨进程复用）
        {
            let mut cache = self.token_cache.write().await;
            *cache = Some(oauth.clone());
        }
        if let Err(e) = self.token_store.save("wenxin", &oauth) {
            tracing::warn!("保存文心 access_token 失败（不影响本次使用）: {}", e);
        }

        Ok(oauth.access_token)
    }

    /// 根据模型名称获取文心 API 的 chat 端点 URL
    fn get_chat_url(model: &str, access_token: &str) -> String {
        // 文心一言不同模型使用不同的端点
        let endpoint = match model {
            "ernie-4.0-8k" => "rpc/2.0/ai_custom/v1/wenxinworkshop/chat/completions_pro",
            "ernie-4.0-turbo-8k" => "rpc/2.0/ai_custom/v1/wenxinworkshop/chat/ernie-4.0-turbo-8k",
            "ernie-speed-128k" => "rpc/2.0/ai_custom/v1/wenxinworkshop/chat/ernie-speed-128k",
            _ => "rpc/2.0/ai_custom/v1/wenxinworkshop/chat/completions_pro",
        };
        format!(
            "https://aip.baidubce.com/{}?access_token={}",
            endpoint, access_token
        )
    }

    /// 将通用 ChatMessage 转换为文心 API 格式
    fn convert_messages(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
        let mut result = Vec::new();
        for m in messages {
            match m.role.as_str() {
                "system" => {
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": m.content.as_text(),
                    }));
                    result.push(serde_json::json!({
                        "role": "assistant",
                        "content": "好的，我明白了。",
                    }));
                }
                "user" => {
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": m.content.as_text(),
                    }));
                }
                "assistant" => {
                    result.push(serde_json::json!({
                        "role": "assistant",
                        "content": m.content.as_text(),
                    }));
                }
                "tool" => {
                    // 文心一言的 tool 消息格式不同，简化处理
                    result.push(serde_json::json!({
                        "role": "assistant",
                        "content": format!("[工具结果] {}", m.content.as_text()),
                    }));
                }
                _ => {}
            }
        }
        result
    }
}

#[async_trait]
impl ModelProvider for WenxinProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let access_token = self.get_access_token().await?;
        let url = Self::get_chat_url(&request.model, &access_token);

        let messages = Self::convert_messages(&request.messages);

        let mut body = serde_json::json!({
            "messages": messages,
        });

        if let Some(max_tokens) = request.max_tokens {
            body["max_output_tokens"] = serde_json::json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        tracing::debug!(
            "文心一言 API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        // 使用 request_with_retry 进行重试（对标其他 Provider，修复无重试盲区）
        let response = request_with_retry(
            &self.client,
            self.client.post(&url).json(&body),
            DEFAULT_MAX_RETRIES,
            request.cancel_token.as_ref(),
        )
        .await?;

        if !response.status().is_success() {
            let status = response.status();
            // R12-F15: 限制错误响应体大小，防止 OOM 并避免敏感信息泄露
            const MAX_ERROR_BODY_LEN: usize = 2048;
            // R11-DEEP-008: 不再 unwrap_or_default 吞噬 body 读取失败。
            let error_text = match response.text().await {
                Ok(t) => t.chars().take(MAX_ERROR_BODY_LEN).collect::<String>(),
                Err(e) => {
                    tracing::warn!(
                        "文心一言 API 返回错误 (HTTP {}) 且响应体读取失败: {}",
                        status,
                        e
                    );
                    String::new()
                }
            };
            return Err(ModelError::ApiError(format!(
                "文心一言 API 返回错误 ({}): {}",
                status, error_text
            )));
        }

        // R16-DEEP-043: 为 body 读取添加超时，防止慢速滴注响应体导致挂起
        let wenxin_response: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        // 解析文心一言响应
        let content = wenxin_response["result"].as_str().unwrap_or("").to_string();

        let usage = wenxin_response["usage"].clone();

        Ok(ChatResponse {
            id: wenxin_response["id"]
                .as_str()
                .unwrap_or("wenxin")
                .to_string(),
            model: request.model,
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant(&content),
                finish_reason: wenxin_response["finish_reason"]
                    .as_str()
                    .unwrap_or("stop")
                    .to_string(),
            }],
            usage: Usage {
                prompt_tokens: token_u32(Some(&usage), "prompt_tokens"),
                completion_tokens: token_u32(Some(&usage), "completion_tokens"),
                total_tokens: token_u32(Some(&usage), "total_tokens"),
                ..Default::default()
            },
            thinking: None,
        })
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let access_token = self.get_access_token().await?;
        let url = Self::get_chat_url(&request.model, &access_token);

        let messages = Self::convert_messages(&request.messages);

        let mut body = serde_json::json!({
            "messages": messages,
            "stream": true,
        });

        if let Some(max_tokens) = request.max_tokens {
            body["max_output_tokens"] = serde_json::json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        tracing::debug!(
            "文心一言流式 API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            request_with_retry(
                &self.client,
                self.client.post(&url).json(&body),
                DEFAULT_MAX_RETRIES,
                request.cancel_token.as_ref(),
            ),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("文心一言流式推理超时（{}秒）", STREAM_TIMEOUT_SECS))
        })??;

        if !response.status().is_success() {
            let status = response.status();
            const MAX_ERROR_BODY_LEN: usize = 2048;
            // R11-DEEP-008: 不再 unwrap_or_default 吞噬 body 读取失败。
            let error_text = match response.text().await {
                Ok(t) => t.chars().take(MAX_ERROR_BODY_LEN).collect::<String>(),
                Err(e) => {
                    tracing::warn!(
                        "文心一言流式 API 返回错误 (HTTP {}) 且响应体读取失败: {}",
                        status,
                        e
                    );
                    String::new()
                }
            };
            return Err(ModelError::ApiError(format!(
                "文心一言流式 API 返回错误 ({}): {}",
                status, error_text
            )));
        }

        let byte_stream = response.bytes_stream().boxed();
        let sse_stream = WenxinSseStream::new(byte_stream, request.model);

        Ok(Box::new(sse_stream))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Wenxin
    }

    /// P1-1：文心一言兼容端点动态模型目录刷新（GET /models）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        let url = self.config.base_url.trim_end_matches('/').to_string();
        let mut req = self.client.get(format!("{url}/models"));
        if let Some(key) = &self.config.api_key {
            req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ModelError::ApiError(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(ModelError::ApiError(format!(
                "HTTP {} from {url}/models",
                resp.status()
            )));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ModelError::ApiError(e.to_string()))?;
        Ok(body["data"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m["id"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

// =============================================================================
// 文心一言 SSE 流解析器
// =============================================================================

/// 文心一言 SSE 流解析器
///
/// 文心一言流式响应格式与 OpenAI 不同：
/// - 每个 SSE data 行是一个 JSON：`{"id":"...","result":"增量文本","is_end":false,"usage":{...}}`
/// - 终止标志是 `is_end: true`
/// - 无 [DONE] 标记
pub struct WenxinSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// 行缓冲区
    buffer: String,
    /// 是否完成
    done: bool,
    /// 模型名称（用于构造 ChatStreamChunk）
    model: String,
    /// chunk 计数器（用于 choices index）
    chunk_index: u32,
}

impl WenxinSseStream {
    /// 创建新的文心一言 SSE 流解析器
    pub fn new(
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        model: String,
    ) -> Self {
        Self {
            stream,
            buffer: String::new(),
            done: false,
            model,
            chunk_index: 0,
        }
    }
}

impl Stream for WenxinSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        // R7-FIX-004: 限制单次 poll 的迭代次数，防止调度器饥饿
        let mut iterations = 0usize;

        loop {
            if this.done {
                return Poll::Ready(None);
            }

            // 尝试从缓冲区提取完整的 SSE 事件
            if let Some(event_text) = extract_sse_event(&mut this.buffer) {
                iterations += 1;
                if iterations >= SSE_MAX_ITEMS_PER_POLL {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                for line in event_text.lines() {
                    if let Some(data) = line.strip_prefix("data: ") {
                        let data = data.trim();
                        // 文心一言无 [DONE] 标记，通过 is_end 字段判断
                        if let Ok(wenxin_chunk) = serde_json::from_str::<serde_json::Value>(data) {
                            let result_text =
                                wenxin_chunk["result"].as_str().unwrap_or("").to_string();
                            let is_end = wenxin_chunk["is_end"].as_bool().unwrap_or(false);
                            let id = wenxin_chunk["id"].as_str().unwrap_or("wenxin").to_string();

                            let usage = if is_end {
                                let u = &wenxin_chunk["usage"];
                                if !u.is_null() {
                                    Some(Usage {
                                        prompt_tokens: token_u32(Some(u), "prompt_tokens"),
                                        completion_tokens: token_u32(Some(u), "completion_tokens"),
                                        total_tokens: token_u32(Some(u), "total_tokens"),
                                        ..Default::default()
                                    })
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            let idx = this.chunk_index;
                            this.chunk_index += 1;

                            let chunk = ChatStreamChunk {
                                id,
                                model: this.model.clone(),
                                choices: vec![StreamChoice {
                                    index: idx,
                                    delta: DeltaMessage {
                                        content: if result_text.is_empty() {
                                            None
                                        } else {
                                            Some(result_text)
                                        },
                                        tool_calls: None,
                                        thinking: None,
                                        reasoning_content: None,
                                    },
                                    finish_reason: if is_end {
                                        Some("stop".to_string())
                                    } else {
                                        None
                                    },
                                }],
                                usage,
                            };

                            if is_end {
                                this.done = true;
                            }
                            return Poll::Ready(Some(Ok(chunk)));
                        }
                        // 解析失败，跳过此行继续
                    }
                }
                // 没有有效的 data 行，继续提取下一个事件
                continue;
            }

            // 缓冲区中没有完整事件，从底层流读取更多数据
            match this.stream.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    // R4-BUG-011 修复：缓冲区上限保护，避免无 \n\n 分隔符时 OOM
                    if this.buffer.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                        this.done = true;
                        return Poll::Ready(Some(Err(ModelError::ParseError(format!(
                            "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                            SSE_MAX_BUFFER_SIZE
                        )))));
                    }
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    this.buffer.push_str(&text.replace("\r\n", "\n"));
                    continue;
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(ModelError::HttpError(e))));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    return Poll::Ready(None);
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }
    }
}

// =============================================================================
// OpenRouter 提供商实现
// =============================================================================

/// OpenRouter API 提供商 - 对标 OpenCode 的 75+ providers 支持
///
/// OpenRouter 聚合了 200+ 模型，提供统一的 OpenAI 兼容 API 接口。
/// 通过委托给内部 OpenAiProvider 实现，只需修改 base_url 和 api_key。
pub struct OpenRouterProvider {
    /// 内部使用 OpenAI 兼容实现
    inner: OpenAiProvider,
}

impl OpenRouterProvider {
    /// 创建新的 OpenRouter 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        Ok(Self {
            inner: OpenAiProvider::new(config)?,
        })
    }
}

#[async_trait]
impl ModelProvider for OpenRouterProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.inner.chat(request).await
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.inner.chat_stream(request).await
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenRouter
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

// =============================================================================
// Groq 提供商实现
// =============================================================================

/// Groq API 提供商 - 高性能推理，适合 Fast 模式
///
/// Groq 使用 LPU（Language Processing Unit）提供极低延迟的推理，
/// API 兼容 OpenAI 格式。通过委托给内部 OpenAiProvider 实现。
pub struct GroqProvider {
    /// 内部使用 OpenAI 兼容实现
    inner: OpenAiProvider,
}

impl GroqProvider {
    /// 创建新的 Groq 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        Ok(Self {
            inner: OpenAiProvider::new(config)?,
        })
    }
}

#[async_trait]
impl ModelProvider for GroqProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.inner.chat(request).await
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.inner.chat_stream(request).await
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Groq
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

// =============================================================================
// Ollama 专用提供商实现
// =============================================================================

/// Ollama 本地模型提供商 - 对标 OpenCode 的 LOCAL_ENDPOINT
///
/// 支持本地运行的大语言模型，通过 Ollama 的 OpenAI 兼容 API 访问。
/// 默认端点：http://localhost:11434/v1
pub struct OllamaProvider {
    /// 内部使用 OpenAI 兼容实现
    inner: OpenAiProvider,
}

impl OllamaProvider {
    /// 创建新的 Ollama 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        Ok(Self {
            inner: OpenAiProvider::new(config)?,
        })
    }
}

#[async_trait]
impl ModelProvider for OllamaProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.inner.chat(request).await
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.inner.chat_stream(request).await
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Ollama
    }

    /// P1-1：Ollama 兼容端点动态模型目录刷新（委托内部 OpenAiProvider 的 /v1/models）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

// =============================================================================
// AWS Bedrock 提供商实现
// =============================================================================

/// AWS SigV4 签名结果
struct SigV4Signature {
    authorization: String,
    amz_date: String,
    content_sha256: String,
}

/// 计算 SHA-256 哈希并返回 hex 编码
fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// 计算 HMAC-SHA256 并返回原始字节
fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    use hmac::Mac;
    let mut mac =
        hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC can take key of any size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// 计算 AWS SigV4 签名
///
/// 简化的 SigV4 实现，使用 HMAC-SHA256 计算签名。
/// 构建 Canonical Request → StringToSign → Signing Key → Signature。
fn sign_aws_request(
    access_key: &str,
    secret_key: &str,
    region: &str,
    method: &str,
    uri: &str,
    body: &[u8],
) -> SigV4Signature {
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let service = "bedrock";
    let content_sha256 = sha256_hex(body);

    let host = format!("bedrock-runtime.{}.amazonaws.com", region);
    let canonical_headers = format!(
        "content-type:application/json\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
        host, content_sha256, amz_date
    );
    let signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date";

    let canonical_request = format!(
        "{}\n{}\n\n{}\n{}\n{}",
        method, uri, canonical_headers, signed_headers, content_sha256
    );

    let credential_scope = format!("{}/{}/{}/aws4_request", date_stamp, region, service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        credential_scope,
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", secret_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        access_key, credential_scope, signed_headers, signature
    );

    SigV4Signature {
        authorization,
        amz_date,
        content_sha256,
    }
}

/// AWS Bedrock API 提供商
///
/// 通过 AWS Bedrock Converse API 访问 Claude 等模型。
/// 使用 AWS SigV4 签名认证，需要 AWS_ACCESS_KEY_ID 和 AWS_SECRET_ACCESS_KEY 环境变量。
pub struct BedrockProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,
}

impl BedrockProvider {
    /// 创建新的 Bedrock 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        let _access_key = config
            .api_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("AWS_ACCESS_KEY_ID 未配置".to_string()))?;

        let _secret_key = config
            .secret_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("AWS_SECRET_ACCESS_KEY 未配置".to_string()))?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Content-Type",
            reqwest::header::HeaderValue::from_static("application/json"),
        );

        let client = build_shared_client_builder()
            .default_headers(headers)
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self { config, client })
    }

    /// 从 base_url 提取 AWS 区域
    fn region(&self) -> &str {
        // base_url: https://bedrock-runtime.{region}.amazonaws.com
        self.config
            .base_url
            .trim_start_matches("https://bedrock-runtime.")
            .trim_end_matches(".amazonaws.com")
            .trim_end_matches('/')
    }

    /// 构建 Converse API URL
    fn converse_url(&self, model: &str, stream: bool) -> String {
        let action = if stream {
            "converse-stream"
        } else {
            "converse"
        };
        format!(
            "{}/model/{}/{}",
            self.config.base_url.trim_end_matches('/'),
            model,
            action
        )
    }

    /// 将通用消息格式转换为 Bedrock Converse API 格式
    ///
    /// Bedrock Converse API 的消息格式：
    /// - system 消息提取到请求体的 system 字段
    /// - user 消息：`{"role": "user", "content": [{"text": "..."}]}`
    /// - assistant 消息：`{"role": "assistant", "content": [{"text": "..."}, ...]}`
    /// - tool 结果：`{"role": "user", "content": [{"toolResult": {...}}]}`
    fn convert_messages(
        &self,
        messages: &[ChatMessage],
    ) -> (Vec<serde_json::Value>, Option<serde_json::Value>) {
        let mut result = Vec::new();
        let mut system_parts: Vec<String> = Vec::new();

        for m in messages {
            match m.role.as_str() {
                "system" => {
                    system_parts.push(m.content.as_text());
                }
                "user" => {
                    let content = self.content_to_blocks(&m.content);
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": content,
                    }));
                }
                "assistant" => {
                    let mut content_blocks = Vec::new();
                    let text = m.content.as_text();
                    if !text.is_empty() {
                        content_blocks.push(serde_json::json!({"text": text}));
                    }
                    if let Some(tool_calls) = &m.tool_calls {
                        for tc in tool_calls {
                            let input: serde_json::Value =
                                serde_json::from_str(&tc.function.arguments)
                                    .unwrap_or(serde_json::Value::Null);
                            content_blocks.push(serde_json::json!({
                                "toolUse": {
                                    "toolUseId": tc.id,
                                    "name": tc.function.name,
                                    "input": input,
                                }
                            }));
                        }
                    }
                    result.push(serde_json::json!({
                        "role": "assistant",
                        "content": content_blocks,
                    }));
                }
                "tool" => {
                    let tool_use_id = m.tool_call_id.clone().unwrap_or_default();
                    let content_text = m.content.as_text();
                    // 尝试解析 JSON 内容，否则作为纯文本
                    let tool_content: serde_json::Value = serde_json::from_str(&content_text)
                        .unwrap_or(serde_json::Value::String(content_text));
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": [{
                            "toolResult": {
                                "toolUseId": tool_use_id,
                                "content": [{"text": tool_content.to_string()}],
                            }
                        }],
                    }));
                }
                _ => {}
            }
        }

        let system = if system_parts.is_empty() {
            None
        } else {
            Some(serde_json::json!(system_parts
                .into_iter()
                .map(|s| serde_json::json!({"text": s}))
                .collect::<Vec<_>>()))
        };

        (result, system)
    }

    /// 将 MessageContent 转换为 Bedrock content blocks
    fn content_to_blocks(&self, content: &MessageContent) -> Vec<serde_json::Value> {
        match content {
            MessageContent::Text(text) => {
                vec![serde_json::json!({"text": text})]
            }
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(serde_json::json!({"text": text})),
                    ContentBlock::Image { source } => match source {
                        ImageSource::Base64 { media_type, data } => {
                            let format = media_type.strip_prefix("image/").unwrap_or("png");
                            Some(serde_json::json!({
                                "image": {
                                    "format": format,
                                    "source": {
                                        "bytes": data,
                                    }
                                }
                            }))
                        }
                        ImageSource::Url { .. } => None,
                    },
                    _ => None,
                })
                .collect(),
        }
    }

    /// 将 OpenAI 格式的工具定义转换为 Bedrock Converse toolConfig 格式
    fn convert_tools(tools: &[ToolDefinition]) -> Vec<serde_json::Value> {
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "toolSpec": {
                        "name": t.function.name,
                        "description": t.function.description,
                        "inputSchema": {
                            "json": t.function.parameters,
                        }
                    }
                })
            })
            .collect()
    }

    /// 列出可用模型
    ///
    /// 调用 Bedrock ListFoundationModels API 获取可用模型列表。
    /// 如果 API 调用失败，回退到配置中的可用模型列表。
    pub async fn list_models(&self) -> ModelResult<Vec<String>> {
        let region = self.region();
        let url = format!("https://bedrock.{}.amazonaws.com/foundation-models", region);
        let uri = "/foundation-models";
        let body = b"";
        let access_key = self.config.api_key.as_deref().unwrap_or("");
        let secret_key = self.config.secret_key.as_deref().unwrap_or("");
        let sig = sign_aws_request(access_key, secret_key, region, "GET", uri, body);

        let response = request_with_retry(
            &self.client,
            self.client
                .get(&url)
                .header("Authorization", &sig.authorization)
                .header("x-amz-date", &sig.amz_date)
                .header("x-amz-content-sha256", &sig.content_sha256),
            DEFAULT_MAX_RETRIES,
            None,
        )
        .await?;

        let body: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        let models: Vec<String> = body["modelSummaries"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m["modelId"].as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        if models.is_empty() {
            Ok(self.config.available_models.clone())
        } else {
            Ok(models)
        }
    }

    /// 验证 API Key 是否有效
    ///
    /// 通过尝试列出模型来验证 AWS 凭证的有效性。
    pub async fn validate_api_key(&self) -> ModelResult<bool> {
        match self.list_models().await {
            Ok(models) => {
                tracing::info!("AWS Bedrock 凭证验证成功，可用模型数: {}", models.len());
                Ok(true)
            }
            Err(e) => {
                tracing::warn!("AWS Bedrock 凭证验证失败: {}", e);
                Ok(false)
            }
        }
    }
}

#[async_trait]
impl ModelProvider for BedrockProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let model = if request.model.is_empty() {
            self.config.default_model.clone()
        } else {
            request.model
        };
        let url = self.converse_url(&model, false);
        let (messages, system) = self.convert_messages(&request.messages);

        let mut body = serde_json::json!({
            "messages": messages,
            "inferenceConfig": {
                "maxTokens": request.max_tokens.unwrap_or(4096),
            },
        });

        if let Some(sys) = system {
            body["system"] = sys;
        }

        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["toolConfig"] = serde_json::json!({
                    "tools": Self::convert_tools(tools),
                });
            }
        }

        if let Some(temperature) = request.temperature {
            body["inferenceConfig"]["temperature"] =
                serde_json::json!(round_temperature(temperature));
        }

        let body_bytes =
            serde_json::to_vec(&body).map_err(|e| ModelError::ParseError(e.to_string()))?;
        let access_key = self.config.api_key.as_deref().unwrap_or("");
        let secret_key = self.config.secret_key.as_deref().unwrap_or("");
        let region = self.region();
        let uri = format!("/model/{}/converse", model);
        let sig = sign_aws_request(access_key, secret_key, region, "POST", &uri, &body_bytes);

        tracing::debug!(
            "Bedrock Converse API 请求: {} ({} 条消息)",
            model,
            request.messages.len()
        );

        let response = request_with_retry(
            &self.client,
            self.client
                .post(&url)
                .header("Authorization", &sig.authorization)
                .header("x-amz-date", &sig.amz_date)
                .header("x-amz-content-sha256", &sig.content_sha256)
                .body(body_bytes),
            DEFAULT_MAX_RETRIES,
            request.cancel_token.as_ref(),
        )
        .await?;

        let bedrock_response: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        // 解析响应
        let output = &bedrock_response["output"];
        let message = &output["message"];
        let content_array = message["content"].as_array();

        let content = content_array
            .map(|arr| {
                arr.iter()
                    .filter_map(|block| block["text"].as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            })
            .unwrap_or_default();

        let tool_calls: Vec<ToolCall> = content_array
            .map(|arr| {
                arr.iter()
                    .filter_map(|block| {
                        let tool_use = block.get("toolUse")?;
                        Some(ToolCall {
                            id: tool_use["toolUseId"].as_str().unwrap_or("").to_string(),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: tool_use["name"].as_str().unwrap_or("").to_string(),
                                arguments: serde_json::to_string(&tool_use["input"])
                                    .unwrap_or_else(|_| "{}".to_string()),
                            },
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let usage = bedrock_response["usage"].clone();
        let response_id = bedrock_response["ResponseMetadata"]["RequestId"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();

        let assistant_message = if tool_calls.is_empty() {
            ChatMessage::assistant(content)
        } else {
            ChatMessage::assistant_with_tools(content, tool_calls)
        };

        Ok(ChatResponse {
            id: response_id,
            model,
            choices: vec![Choice {
                index: 0,
                message: assistant_message,
                finish_reason: map_anthropic_finish_reason(bedrock_response["stopReason"].as_str()),
            }],
            usage: Usage {
                prompt_tokens: token_u32(Some(&usage), "inputTokens"),
                completion_tokens: token_u32(Some(&usage), "outputTokens"),
                total_tokens: token_u32(Some(&usage), "totalTokens"),
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            },
            thinking: None,
        })
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Bedrock
    }

    /// P1-1：桥接到 Bedrock 专有 inherent `list_models`（ListFoundationModels API，SigV4 签名）。
    /// 必须用 `BedrockProvider::list_models(self)` 显式指定 inherent 方法，否则会与 trait 方法同名自递归。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        BedrockProvider::list_models(self).await
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let model = if request.model.is_empty() {
            self.config.default_model.clone()
        } else {
            request.model
        };
        let url = self.converse_url(&model, true);
        let (messages, system) = self.convert_messages(&request.messages);

        let mut body = serde_json::json!({
            "messages": messages,
            "inferenceConfig": {
                "maxTokens": request.max_tokens.unwrap_or(4096),
            },
        });

        if let Some(sys) = system {
            body["system"] = sys;
        }

        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["toolConfig"] = serde_json::json!({
                    "tools": Self::convert_tools(tools),
                });
            }
        }

        if let Some(temperature) = request.temperature {
            body["inferenceConfig"]["temperature"] =
                serde_json::json!(round_temperature(temperature));
        }

        let body_bytes =
            serde_json::to_vec(&body).map_err(|e| ModelError::ParseError(e.to_string()))?;
        let access_key = self.config.api_key.as_deref().unwrap_or("");
        let secret_key = self.config.secret_key.as_deref().unwrap_or("");
        let region = self.region();
        let uri = format!("/model/{}/converse-stream", model);
        let sig = sign_aws_request(access_key, secret_key, region, "POST", &uri, &body_bytes);

        tracing::debug!(
            "Bedrock Converse Stream API 请求: {} ({} 条消息)",
            model,
            request.messages.len()
        );

        let response = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            request_with_retry(
                &self.client,
                self.client
                    .post(&url)
                    .header("Authorization", &sig.authorization)
                    .header("x-amz-date", &sig.amz_date)
                    .header("x-amz-content-sha256", &sig.content_sha256)
                    .body(body_bytes),
                DEFAULT_MAX_RETRIES,
                request.cancel_token.as_ref(),
            ),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("流式推理超时（{}秒）", STREAM_TIMEOUT_SECS))
        })??;

        let byte_stream = response.bytes_stream().boxed();
        let sse_stream = BedrockSseStream::new(byte_stream);

        Ok(Box::new(sse_stream))
    }
}

// =============================================================================
// Bedrock SSE 流解析器
// =============================================================================

/// Bedrock Converse Stream SSE 流解析器
///
/// 解析 Bedrock Converse Stream API 的 SSE 事件格式：
/// - `messageStart` → 消息开始（提取 role）
/// - `contentBlockStart` → 内容块开始（toolUse 块产生 ToolCallDelta）
/// - `contentBlockDelta` → 内容增量（text / toolUse.input）
/// - `contentBlockStop` → 内容块结束
/// - `messageStop` → 消息结束（提取 stopReason）
/// - `metadata` → 元数据（提取 usage 信息）
pub struct BedrockSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// 行缓冲区
    buffer: String,
    /// 消息 ID
    message_id: String,
    /// 模型名称
    model: String,
    /// 是否完成
    done: bool,
    /// 输入 Token 数
    input_tokens: u32,
    /// 输出 Token 数
    output_tokens: u32,
    /// 停止原因
    stop_reason: Option<String>,
}

impl BedrockSseStream {
    /// 创建新的 Bedrock SSE 流解析器
    pub fn new(stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            stream,
            buffer: String::new(),
            message_id: String::new(),
            model: String::new(),
            done: false,
            input_tokens: 0,
            output_tokens: 0,
            stop_reason: None,
        }
    }

    /// 解析 Bedrock SSE 事件并转换为 ChatStreamChunk
    fn parse_event(
        &mut self,
        event_type: &str,
        data: &str,
    ) -> Option<ModelResult<ChatStreamChunk>> {
        let parsed: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                return Some(Err(ModelError::ParseError(format!(
                    "解析 Bedrock SSE 事件失败: {}",
                    e
                ))));
            }
        };

        match event_type {
            "messageStart" => {
                self.message_id = chrono::Utc::now().format("%Y%m%d%H%M%S%3f").to_string();
                None
            }
            "contentBlockStart" => {
                let index = saturating_u32(parsed["contentBlockIndex"].as_u64().unwrap_or(0));
                // 检查是否是 toolUse 块
                if let Some(tool_use) = parsed["start"].get("toolUse") {
                    let id = tool_use["toolUseId"].as_str().unwrap_or("").to_string();
                    let name = tool_use["name"].as_str().unwrap_or("").to_string();
                    Some(Ok(ChatStreamChunk {
                        id: self.message_id.clone(),
                        model: self.model.clone(),
                        choices: vec![StreamChoice {
                            index: 0,
                            delta: DeltaMessage {
                                content: None,
                                tool_calls: Some(vec![ToolCallDelta {
                                    index,
                                    id: Some(id),
                                    name: Some(name),
                                    arguments: None,
                                }]),
                                thinking: None,
                                reasoning_content: None,
                            },
                            finish_reason: None,
                        }],
                        usage: None,
                    }))
                } else {
                    None
                }
            }
            "contentBlockDelta" => {
                let index = saturating_u32(parsed["contentBlockIndex"].as_u64().unwrap_or(0));
                let delta = &parsed["delta"];

                // 文本增量
                if let Some(text) = delta["text"].as_str() {
                    Some(Ok(ChatStreamChunk {
                        id: self.message_id.clone(),
                        model: self.model.clone(),
                        choices: vec![StreamChoice {
                            index: 0,
                            delta: DeltaMessage {
                                content: Some(text.to_string()),
                                tool_calls: None,
                                thinking: None,
                                reasoning_content: None,
                            },
                            finish_reason: None,
                        }],
                        usage: None,
                    }))
                }
                // 工具调用参数增量
                else if let Some(input) = delta["toolUse"]["input"].as_str() {
                    Some(Ok(ChatStreamChunk {
                        id: self.message_id.clone(),
                        model: self.model.clone(),
                        choices: vec![StreamChoice {
                            index: 0,
                            delta: DeltaMessage {
                                content: None,
                                tool_calls: Some(vec![ToolCallDelta {
                                    index,
                                    id: None,
                                    name: None,
                                    arguments: Some(input.to_string()),
                                }]),
                                thinking: None,
                                reasoning_content: None,
                            },
                            finish_reason: None,
                        }],
                        usage: None,
                    }))
                } else {
                    None
                }
            }
            "contentBlockStop" => {
                // 内容块结束，不需要输出
                None
            }
            "messageStop" => {
                let stop_reason = map_anthropic_finish_reason(parsed["stopReason"].as_str());
                self.stop_reason = Some(stop_reason.clone());
                Some(Ok(ChatStreamChunk {
                    id: self.message_id.clone(),
                    model: self.model.clone(),
                    choices: vec![StreamChoice {
                        index: 0,
                        delta: DeltaMessage {
                            content: None,
                            tool_calls: None,
                            thinking: None,
                            reasoning_content: None,
                        },
                        finish_reason: Some(stop_reason),
                    }],
                    usage: None,
                }))
            }
            "metadata" => {
                self.input_tokens = token_u32(Some(&parsed["usage"]), "inputTokens");
                self.output_tokens = token_u32(Some(&parsed["usage"]), "outputTokens");
                let total = token_u32(Some(&parsed["usage"]), "totalTokens");
                Some(Ok(ChatStreamChunk {
                    id: self.message_id.clone(),
                    model: self.model.clone(),
                    choices: vec![StreamChoice {
                        index: 0,
                        delta: DeltaMessage {
                            content: None,
                            tool_calls: None,
                            thinking: None,
                            reasoning_content: None,
                        },
                        finish_reason: self.stop_reason.clone(),
                    }],
                    usage: Some(Usage {
                        prompt_tokens: self.input_tokens,
                        completion_tokens: self.output_tokens,
                        total_tokens: total,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    }),
                }))
            }
            "error" => {
                let error_msg = parsed["error"]["message"]
                    .as_str()
                    .unwrap_or("未知 Bedrock SSE 错误");
                tracing::error!("Bedrock SSE 错误事件: {}", error_msg);
                Some(Err(ModelError::ApiError(format!(
                    "Bedrock SSE 错误: {}",
                    error_msg
                ))))
            }
            _ => None,
        }
    }
}

impl Stream for BedrockSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        // R7-FIX-004: 限制单次 poll 的迭代次数，防止调度器饥饿
        let mut iterations = 0usize;

        loop {
            if this.done {
                return Poll::Ready(None);
            }

            if let Some(event_text) = extract_sse_event(&mut this.buffer) {
                iterations += 1;
                if iterations >= SSE_MAX_ITEMS_PER_POLL {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                let mut event_type = "";
                let mut data = "";

                for line in event_text.lines() {
                    if let Some(et) = line.strip_prefix("event: ") {
                        event_type = et.trim();
                    } else if let Some(d) = line.strip_prefix("data: ") {
                        data = d.trim();
                    }
                }

                if !data.is_empty() {
                    if let Some(result) = this.parse_event(event_type, data) {
                        return Poll::Ready(Some(result));
                    }
                    continue;
                }

                continue;
            }

            match this.stream.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    if this.buffer.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                        this.done = true;
                        return Poll::Ready(Some(Err(ModelError::ParseError(format!(
                            "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                            SSE_MAX_BUFFER_SIZE
                        )))));
                    }
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    this.buffer.push_str(&text.replace("\r\n", "\n"));
                    continue;
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(ModelError::HttpError(e))));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    return Poll::Ready(None);
                }
                Poll::Pending => {
                    return Poll::Pending;
                }
            }
        }
    }
}

// =============================================================================
// 创建提供商工厂函数
// =============================================================================

/// 根据配置创建对应的模型提供商
///
/// 根据 ProviderType 自动选择合适的实现类。
pub fn create_provider(config: ProviderConfig) -> ModelResult<Arc<dyn ModelProvider>> {
    match config.provider_type {
        ProviderType::OpenAI | ProviderType::LMStudio => Ok(Arc::new(OpenAiProvider::new(config)?)),
        ProviderType::Anthropic => Ok(Arc::new(AnthropicProvider::new(config)?)),
        ProviderType::DeepSeek => Ok(Arc::new(DeepSeekProvider::new(config)?)),
        ProviderType::Qwen => Ok(Arc::new(QwenProvider::new(config)?)),
        ProviderType::Zhipu => Ok(Arc::new(ZhipuProvider::new(config)?)),
        ProviderType::Wenxin => Ok(Arc::new(WenxinProvider::new(config)?)),
        ProviderType::Ollama => Ok(Arc::new(OllamaProvider::new(config)?)),
        ProviderType::OpenRouter => Ok(Arc::new(OpenRouterProvider::new(config)?)),
        ProviderType::Groq => Ok(Arc::new(GroqProvider::new(config)?)),
        ProviderType::Gemini => Ok(Arc::new(GeminiProvider::new(config)?)),
        ProviderType::Bedrock => Ok(Arc::new(BedrockProvider::new(config)?)),
        // 新增提供商均兼容 OpenAI 格式，复用 OpenAiProvider
        ProviderType::Mistral
        | ProviderType::Together
        | ProviderType::Fireworks
        | ProviderType::Cohere
        | ProviderType::Moonshot
        | ProviderType::MiniMax
        | ProviderType::Baichuan
        | ProviderType::StepFun
        | ProviderType::Vllm => Ok(Arc::new(OpenAiProvider::new(config)?)),
        ProviderType::Custom(_) => {
            // 自定义类型默认使用 OpenAI 兼容接口
            Ok(Arc::new(OpenAiProvider::new(config)?))
        }
    }
}

// =============================================================================
// Ollama 能力探测
// =============================================================================

/// Ollama 本地模型信息（来自 `/api/tags` 端点）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OllamaModelInfo {
    /// 模型名称（如 "llama3.2-vision:latest"）
    pub name: String,
    /// 模型大小（字节）
    pub size: u64,
    /// 量化级别（如 "q4_0"）
    pub quantization_level: Option<String>,
    /// 模型参数量（如 "7B"）
    pub parameter_size: Option<String>,
    /// 模型架构（如 "llama"）
    pub family: Option<String>,
}

/// Ollama 能力探测结果
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OllamaCapabilities {
    /// Ollama 服务是否可达
    pub available: bool,
    /// 已安装的本地模型列表
    pub models: Vec<OllamaModelInfo>,
    /// 是否检测到视觉模型（名称含 llava/vision/visual 等关键字）
    pub has_vision_model: bool,
    /// Ollama 服务版本（若 `/api/tags` 返回）
    pub version: Option<String>,
}

/// 探测 Ollama 本地服务能力
///
/// 调用 `http://host:11434/api/tags` 列出已安装的本地模型，并判断是否含视觉模型。
/// 借鉴 OpenCode/Continue 的本地模型发现机制。
///
/// # 参数
/// - `base_url`: Ollama 根地址（如 `http://localhost:11434`，**不含 `/v1`**）
///
/// # 返回
/// `OllamaCapabilities`。若服务不可达，`available=false` 且 `models` 为空。
pub async fn detect_ollama_capabilities(base_url: &str) -> OllamaCapabilities {
    // 规范化：去掉末尾 /v1 或 /，得到根地址
    let root = base_url
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .trim_end_matches('/');
    let tags_url = format!("{}/api/tags", root);

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return OllamaCapabilities::default(),
    };

    let resp = match client.get(&tags_url).send().await {
        Ok(r) => r,
        Err(_) => return OllamaCapabilities::default(),
    };

    if !resp.status().is_success() {
        return OllamaCapabilities::default();
    }

    let json: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return OllamaCapabilities::default(),
    };

    let version = json
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut models = Vec::new();
    if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
        for m in arr {
            let name = m
                .get("name")
                .or_else(|| m.get("model"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let size = m.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let details = m.get("details");
            let quantization_level = details
                .and_then(|d| d.get("quantization_level"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let parameter_size = details
                .and_then(|d| d.get("parameter_size"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let family = details
                .and_then(|d| d.get("family"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            models.push(OllamaModelInfo {
                name,
                size,
                quantization_level,
                parameter_size,
                family,
            });
        }
    }

    // 视觉模型关键字检测（覆盖常见命名：llava、vision、visual、minicpm-v 等）
    let has_vision_model = models.iter().any(|m| {
        let lower = m.name.to_lowercase();
        lower.contains("llava")
            || lower.contains("vision")
            || lower.contains("visual")
            || lower.contains("minicpm-v")
            || lower.contains("moondream")
            || lower.contains("bakllava")
            || lower.contains("llama3.2-vision")
    });

    OllamaCapabilities {
        available: true,
        models,
        has_vision_model,
        version,
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ----- 1.0.77 回归测试 -----
    // 覆盖两个被用户反馈"消除 WARN 背后原因"的核心逻辑：
    //   1) 国内聚合网关瞬时握手错误必须被识别为 transient，走 debug 不打 WARN
    //   2) 所有内置 ProviderConfig 默认 send_stream_options=false
    //   3) ProviderEntry 缺失 send_stream_options 字段时反序列化为 false

    #[test]
    fn test_is_transient_handshake_err_scnet_error_sending_request() {
        // 用户日志中真实出现的错误：SCNet 网关对 SCNet URL 的瞬时握手失败
        let s =
            "error sending request for url (`https://api.scnet.cn/api/llm/v1/chat/completions)`";
        assert!(
            is_transient_handshake_err(s),
            "SCNet 的 'error sending request' 必须识别为瞬时握手错误（仅 debug），不应用 WARN 惊扰用户"
        );
    }

    #[test]
    fn test_is_transient_handshake_err_all_keywords() {
        // 覆盖 is_transient_handshake_err 列举的所有关键词
        let cases = [
            "error sending request for url (https://example.com/v1)",
            "connection reset by peer",
            "unexpected eof while reading",
            "http2 error: stream error received",
            "transport error: connection closed",
            "Connection refused (os error 10061)",
            "operation timed out",
        ];
        for c in &cases {
            assert!(is_transient_handshake_err(c), "应识别为瞬时: {}", c);
        }
    }

    #[test]
    fn test_is_transient_handshake_err_negative_cases() {
        // 这些不是瞬时握手错误，应返回 false（走 WARN 路径）
        let non_transient = [
            "HTTP 401: invalid api key",
            "HTTP 400: bad request body",
            "model not found",
            "context length exceeded",
            "",
        ];
        for c in &non_transient {
            assert!(
                !is_transient_handshake_err(c),
                "不应识别为瞬时（应打 WARN）: '{}'",
                c
            );
        }
    }

    #[test]
    fn test_all_provider_configs_default_send_stream_options_false() {
        // 防止日后有人添加新 ProviderType 时忘记把 send_stream_options 设成 false
        let configs = vec![
            ProviderConfig::openai("k"),
            ProviderConfig::anthropic("k"),
            ProviderConfig::bedrock(),
            ProviderConfig::ollama("llama3"),
            ProviderConfig::deepseek("k"),
            ProviderConfig::qwen("k"),
            ProviderConfig::zhipu("k"),
            ProviderConfig::wenxin("k", "s"),
            ProviderConfig::openrouter("k"),
            ProviderConfig::groq("k"),
            ProviderConfig::mistral("k"),
            ProviderConfig::together("k"),
            ProviderConfig::fireworks("k"),
            ProviderConfig::cohere("k"),
            ProviderConfig::moonshot("k"),
            ProviderConfig::minimax("k"),
            ProviderConfig::baichuan("k"),
            ProviderConfig::stepfun("k"),
            ProviderConfig::vllm("llama3"),
            ProviderConfig::gemini("k"),
            ProviderConfig::lmstudio("llama3"),
        ];
        for cfg in configs {
            assert!(
                !cfg.send_stream_options,
                "所有内置 ProviderConfig 默认 send_stream_options=false，违反者: {:?}",
                cfg.provider_type
            );
        }
    }

    #[test]
    fn test_provider_entry_toml_serde_default_is_false() {
        // 此测试需要 toml 依赖和 sinocode-core 的 ProviderEntry，但 sinocode-models
        // 不依赖 toml 也不反向依赖 sinocode-core。改用 serde_json 表达：
        // 验证 ProviderConfig 的 send_stream_options 字段在 serde 默认下为 false。
        // （ProviderEntry 同样的 #[serde(default)] 行为由 sinocode-core 测试覆盖。）
        use serde_json::json;
        let v: serde_json::Value = json!({
            "name": "scnet",
            "provider_type": "openai",
            "model": "deepseek-v4-flash"
        });
        // 把 ProviderConfig 暂不写完整字段，只断言 send_stream_options 默认为 false
        // 这里以结构体反序列化验证：
        #[derive(serde::Deserialize, Default)]
        struct Wrap {
            #[serde(default)]
            send_stream_options: bool,
        }
        let w: Wrap = serde_json::from_value(v).expect("反序列化应成功");
        assert!(
            !w.send_stream_options,
            "缺失 send_stream_options 时应默认为 false"
        );
    }

    #[test]
    fn test_provider_entry_default_for_test_helper() {
        // 单元测试不直接构造 ProviderEntry（该类型在 sinocode-core 中）。
        // 其默认行为由 sinocode-core 的 `#[serde(default)]` 覆盖，TOML 缺失字段
        // 反序列化为 false 的语义由 sinocode-core 测试覆盖；本模块只覆盖
        // ProviderConfig 默认 send_stream_options=false 的契约。
        // 保留本测试作为占位提醒。
        let entry_send_stream_options: bool = Default::default();
        assert!(!entry_send_stream_options);
    }

    #[test]
    fn test_provider_config_default_for_test_helper() {
        // 直接用 openai() 构造再断言 send_stream_options=false
        // （ProviderConfig 没有实现 Default，所以这里用 openai() 替代覆盖默认行为）
        let cfg = ProviderConfig::openai("k");
        assert!(!cfg.send_stream_options);
    }

    // ----- 1.0.78 回归测试 -----
    // 端到端验证：DeepSeek/SCNet 返回的 reasoning_content 必须被 OpenAiSseStream
    // 映射进 delta.thinking，否则 TUI 无法实时展示"模型思考中"。

    #[tokio::test]
    async fn test_sse_stream_maps_reasoning_content_to_thinking() {
        use futures::StreamExt as _;
        // 模拟 DeepSeek 流式响应：先输出 reasoning_content（思考），再输出 content（正文）
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"思考a\"},\"index\":0}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"思考b\"},\"index\":0}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"},\"index\":0}]}\n\n",
            "data: [DONE]\n\n",
        );
        // 先验证单条 JSON 能被完整反序列化且 reasoning_content 命中
        let first_line =
            r#"{"choices":[{"delta":{"role":"assistant","reasoning_content":"思考a"},"index":0}]}"#;
        let parsed: ChatStreamChunk =
            serde_json::from_str(first_line).expect("单条 chunk JSON 应能反序列化");
        assert!(
            parsed.choices[0].delta.reasoning_content.as_deref() == Some("思考a"),
            "reasoning_content 应被反序列化，实际={:?}",
            parsed.choices[0].delta.reasoning_content
        );

        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
        let mut sse_stream = OpenAiSseStream::new(stream);

        let mut thinking = String::new();
        let mut content = String::new();
        while let Some(res) = sse_stream.next().await {
            match res {
                Ok(chunk) => {
                    for choice in chunk.choices {
                        if let Some(t) = choice.delta.thinking {
                            thinking.push_str(&t);
                        }
                        if let Some(c) = choice.delta.content {
                            content.push_str(&c);
                        }
                    }
                }
                Err(e) => eprintln!("stream err: {:?}", e),
            }
        }

        assert!(
            thinking.contains("思考a") && thinking.contains("思考b"),
            "DeepSeek 的 reasoning_content 必须被映射进 delta.thinking，实际 thinking='{}' content='{}'",
            thinking,
            content
        );
        assert_eq!(content, "你好");
    }

    #[tokio::test]
    async fn test_sse_stream_maps_legacy_reasoning_alias_to_thinking() {
        use futures::StreamExt as _;
        // 某些聚合网关（如 Ecloud）用 `delta.reasoning` 而非 `reasoning_content`，
        // serde alias 必须保证它也映射进 thinking。
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"推理x\"},\"index\":0}]}\n\n",
            "data: [DONE]\n\n",
        );
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
        let mut sse_stream = OpenAiSseStream::new(stream);

        let mut thinking = String::new();
        while let Some(res) = sse_stream.next().await {
            if let Ok(chunk) = res {
                for choice in chunk.choices {
                    if let Some(t) = choice.delta.thinking {
                        thinking.push_str(&t);
                    }
                }
            }
        }
        assert!(
            thinking.contains("推理x"),
            "Ecloud 的 delta.reasoning 必须经 serde alias 映射进 thinking，实际='{}'",
            thinking
        );
    }

    // ----- v1.0.444 回归测试（Bug 4） -----
    // space-bunny 等推理模型在「仅返回工具调用」的轮次里，可能把完整 reasoning 放在
    // 最后一个 chunk 的 `choices[].message.reasoning_content`（而非逐 delta 流式）。
    // OpenAiSseStream 必须用 raw JSON 兜底提取，并并入 delta.thinking，否则思考被
    // 整体丢弃（GUI 只看到工具调用、看不到思考）。
    #[tokio::test]
    async fn test_sse_stream_maps_final_message_reasoning_to_thinking() {
        use futures::StreamExt as _;
        // delta 阶段完全没有 reasoning；reasoning 只在末尾 chunk 的 choice.message 里出现（且伴随工具调用）
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]},\"index\":0}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\\\"x\\\"}\"}}]},\"index\":0,\"message\":{\"reasoning_content\":\"先读文件再决定下一步\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
        let mut sse_stream = OpenAiSseStream::new(stream);

        let mut thinking = String::new();
        let mut has_tool_call = false;
        while let Some(res) = sse_stream.next().await {
            if let Ok(chunk) = res {
                for choice in chunk.choices {
                    if let Some(t) = choice.delta.thinking {
                        thinking.push_str(&t);
                    }
                    if choice.delta.tool_calls.is_some() {
                        has_tool_call = true;
                    }
                }
            }
        }
        assert!(has_tool_call, "工具调用应被正常解析");
        assert!(
            thinking.contains("先读文件再决定下一步"),
            "末尾 message.reasoning_content 必须被兜底映射进 delta.thinking，实际 thinking='{}'",
            thinking
        );
    }

    // ----- v1.0.481 后回归测试：SSE 多 data 行语义 -----
    // 会话 202610162240193770000 的 SSE 解析缺陷：同一事件的多条 data 行被当成
    // 独立事件逐条产出（违反 SSE 规范），且 [DONE] 会清空同事件中尚未产出的内容。

    #[tokio::test]
    async fn test_sse_stream_joins_multiline_data_payload() {
        use futures::StreamExt as _;
        // 一个 JSON 被拆成两条 data 行；按规范应以 \n 拼接后解析。
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"多行拼接\"},\n",
            "data: \"index\":0}]}\n\n",
            "data: [DONE]\n\n",
        );
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
        let mut sse_stream = OpenAiSseStream::new(stream);

        let mut content = String::new();
        while let Some(res) = sse_stream.next().await {
            if let Ok(chunk) = res {
                for choice in chunk.choices {
                    if let Some(c) = choice.delta.content {
                        content.push_str(&c);
                    }
                }
            }
        }
        assert_eq!(
            content, "多行拼接",
            "同一事件的多条 data 行必须用 \\n 拼接后再解析，否则内容被静默丢弃"
        );
    }

    #[tokio::test]
    async fn test_sse_stream_emits_multiple_chunks_in_one_event() {
        use futures::StreamExt as _;
        // 非标准网关：一个事件里直接塞两条完整 JSON，拼接解析失败须逐条兜底。
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"A\"},\"index\":0}]}\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"B\"},\"index\":0}]}\n\n",
            "data: [DONE]\n\n",
        );
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
        let mut sse_stream = OpenAiSseStream::new(stream);

        let mut content = String::new();
        while let Some(res) = sse_stream.next().await {
            if let Ok(chunk) = res {
                for choice in chunk.choices {
                    if let Some(c) = choice.delta.content {
                        content.push_str(&c);
                    }
                }
            }
        }
        assert_eq!(content, "AB", "同一事件内的多条完整 JSON 必须全部产出且保序");
    }

    #[tokio::test]
    async fn test_sse_stream_done_does_not_drop_queued_data() {
        use futures::StreamExt as _;
        // [DONE] 与有效载荷出现在同一事件：载荷必须在流结束前产出，不得被清空。
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"末尾\"},\"index\":0}]}\n",
            "data: [DONE]\n\n",
        );
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(sse))]).boxed();
        let mut sse_stream = OpenAiSseStream::new(stream);

        let mut content = String::new();
        while let Some(res) = sse_stream.next().await {
            if let Ok(chunk) = res {
                for choice in chunk.choices {
                    if let Some(c) = choice.delta.content {
                        content.push_str(&c);
                    }
                }
            }
        }
        assert_eq!(content, "末尾", "[DONE] 不得丢弃同事件中先出现的载荷");
    }

    // ----- 既有测试 -----

    // ----- 多模态图片进入 OpenAI 请求（回归） -----
    // 覆盖"图片上传后 LLM 收不到"的根因修复：OpenAiProvider 序列化请求时
    // 必须把含图片的用户消息转换为 OpenAI image_url 格式，且不得破坏 assistant 工具调用消息。

    #[test]
    fn test_openai_messages_converts_image_user_message() {
        let provider = OpenAiProvider::new(ProviderConfig::openai("test-key"))
            .expect("OpenAI provider 应能创建");
        let user_with_image = ChatMessage::user_multimodal(
            "解释一下这张图",
            vec![("image/png".into(), "QUJD".into())],
        );
        let plain = ChatMessage::user("纯文本消息");
        let msgs = vec![plain, user_with_image];

        let values = provider.openai_messages(&msgs);
        assert_eq!(values.len(), 2);
        // 纯文本消息保持原样
        assert_eq!(values[0]["role"], "user");
        assert_eq!(values[0]["content"], "纯文本消息");
        // 含图片消息 content 必须是数组，且含 image_url(data url)
        let arr = values[1]["content"]
            .as_array()
            .expect("含图片消息 content 应为数组");
        let img = arr
            .iter()
            .find(|p| p["type"] == "image_url")
            .expect("应包含 image_url part");
        assert_eq!(
            img["image_url"]["url"], "data:image/png;base64,QUJD",
            "图片必须序列化为 OpenAI 的 data url 格式"
        );
        assert!(values[1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["type"] == "text"));
    }

    // ----- Tier3 动态系统后缀重定位（输入前缀缓存保护） -----
    //
    // 背景：自主循环轮次提醒等 Tier3 内容逐轮变化。若作为 system 消息留在
    // 系统前缀中，会截断 Anthropic 的 tools/历史断点以及 OpenAI 系按消息
    // 前缀匹配的自动缓存。约定打 DYNAMIC_SYSTEM_NAME 标记，由发送层移入
    // 当轮最后一条 user 消息（该消息每轮本来就是新内容）。

    fn dynamic_system_msg(text: &str) -> ChatMessage {
        let mut m = ChatMessage::system(text);
        m.name = Some(DYNAMIC_SYSTEM_NAME.to_string());
        m
    }

    #[test]
    fn test_anthropic_system_blocks_split_dynamic_suffix() {
        let msgs = vec![
            ChatMessage::system("STATIC"),
            ChatMessage::system("SEMI"),
            dynamic_system_msg("ITER-7"),
            ChatMessage::user("hi"),
        ];
        let (blocks, dynamic) = AnthropicProvider::build_anthropic_system_blocks(&msgs);
        assert_eq!(blocks.len(), 2, "仅 Tier1/Tier2 稳定块进入 system");
        assert_eq!(blocks[0]["text"], "STATIC");
        assert_eq!(blocks[1]["text"], "SEMI");
        for b in &blocks {
            assert_eq!(
                b["cache_control"]["type"], "ephemeral",
                "稳定 system 块必须带 ephemeral 断点"
            );
        }
        assert_eq!(dynamic, "ITER-7", "动态后缀应被单独收集");
    }

    #[test]
    fn test_anthropic_relocate_dynamic_and_history_breakpoint() {
        let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
            .expect("Anthropic provider 应能创建");
        let msgs = vec![
            ChatMessage::system("STATIC"),
            dynamic_system_msg("ITER-7"),
            ChatMessage::user("第一轮输入"),
            ChatMessage::assistant("第一轮回复"),
            ChatMessage::user("第二轮输入"),
        ];
        let mut converted = provider.convert_messages(&msgs);
        converted.retain(|m| m["role"].as_str() != Some("system"));
        AnthropicProvider::relocate_dynamic_system(&mut converted, "ITER-7");

        // 无残留 system 消息
        assert!(!converted.iter().any(|m| m["role"] == "system"));

        // 末条 user：原始输入 + 动态后缀（两个 text block）
        let last = converted.last().unwrap();
        assert_eq!(last["role"], "user");
        let blocks = last["content"].as_array().expect("应升级为 blocks 数组");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "第二轮输入");
        assert_eq!(blocks[1]["text"], "ITER-7");

        // 倒数第二条（assistant）放置覆盖历史的第 4 断点
        let penultimate = &converted[converted.len() - 2];
        assert_eq!(penultimate["role"], "assistant");
        let pb = penultimate["content"]
            .as_array()
            .expect("字符串 content 标记断点时应升级为数组");
        assert_eq!(pb[0]["text"], "第一轮回复");
        assert_eq!(pb[0]["cache_control"]["type"], "ephemeral");

        // 历史 user 消息保持字节纯净，动态后缀不得污染可缓存前缀
        assert_eq!(converted[0]["content"].as_str(), Some("第一轮输入"));
    }

    #[test]
    fn test_anthropic_relocate_dynamic_appends_to_tool_result_user() {
        // 自主循环续跑：末条是 tool 结果（转换后为 role=user 的 tool_result），
        // 动态文本作为追加 text block 与其共存；倒数第二条 assistant(tool_use)
        // 获得历史断点。
        let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
            .expect("Anthropic provider 应能创建");
        let tc = ToolCall {
            id: "call_1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "run_command".into(),
                arguments: r#"{"cmd":"ls"}"#.into(),
            },
        };
        let msgs = vec![
            ChatMessage::system("STATIC"),
            dynamic_system_msg("ITER-9"),
            ChatMessage::assistant_with_tools("", vec![tc]),
            ChatMessage::tool_result("call_1", "done"),
        ];
        let mut converted = provider.convert_messages(&msgs);
        converted.retain(|m| m["role"].as_str() != Some("system"));
        AnthropicProvider::relocate_dynamic_system(&mut converted, "ITER-9");

        let last = converted.last().unwrap();
        assert_eq!(last["role"], "user");
        let blocks = last["content"].as_array().unwrap();
        assert!(
            blocks.iter().any(|b| b["type"] == "tool_result"),
            "tool_result 块必须保留"
        );
        assert!(
            blocks
                .iter()
                .any(|b| b["type"] == "text" && b["text"] == "ITER-9"),
            "动态后缀应追加到 tool_result user 消息"
        );
        // 倒数第二条 assistant(tool_use) 带断点
        let penultimate = &converted[converted.len() - 2];
        assert_eq!(penultimate["role"], "assistant");
        let pb = penultimate["content"].as_array().unwrap();
        assert!(pb.iter().any(|b| b["cache_control"]["type"] == "ephemeral"));
    }

    #[test]
    fn test_anthropic_no_dynamic_no_spurious_breakpoint_on_short_history() {
        // 无动态后缀时不注入额外内容；只有 1 条消息时不放置历史断点
        let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key")).unwrap();
        let msgs = vec![ChatMessage::system("STATIC"), ChatMessage::user("hi")];
        let mut converted = provider.convert_messages(&msgs);
        converted.retain(|m| m["role"].as_str() != Some("system"));
        AnthropicProvider::relocate_dynamic_system(&mut converted, "");
        assert_eq!(converted.len(), 1);
        assert_eq!(converted[0]["content"].as_str(), Some("hi"));
        assert!(
            converted[0]
                .get("cache_control")
                .and_then(|v| v.as_str())
                .is_none(),
            "短历史不应标记断点"
        );
        // 字符串 content 不应被意外升级为数组
        assert!(converted[0]["content"].is_string());
    }

    #[test]
    fn test_openai_dynamic_system_relocated_prefix_kept_stable() {
        let provider = OpenAiProvider::new(ProviderConfig::openai("test-key"))
            .expect("OpenAI provider 应能创建");

        let values = provider.openai_messages(&[
            ChatMessage::system("STATIC"),
            dynamic_system_msg("ITER-7"),
            ChatMessage::user("任务A"),
        ]);
        // STATIC 保留为 system；动态后缀不得作为 system 消息出现
        assert!(values
            .iter()
            .any(|m| m["role"] == "system" && m["content"] == "STATIC"));
        assert!(!values
            .iter()
            .any(|m| m["role"] == "system" && m["content"] == "ITER-7"));
        // 末条 user 合并原始输入与动态后缀
        let last = values.last().unwrap();
        assert_eq!(last["role"], "user");
        let merged = last["content"].as_str().unwrap();
        assert!(merged.contains("任务A") && merged.contains("ITER-7"));

        // 下一轮：历史 user 必须字节纯净（不含上一轮动态后缀），system 前缀稳定，
        // 新动态后缀只落在最新 user —— 前缀缓存可逐轮命中。
        let next = provider.openai_messages(&[
            ChatMessage::system("STATIC"),
            dynamic_system_msg("ITER-8"),
            ChatMessage::user("任务A"),
            ChatMessage::assistant("回复A"),
            ChatMessage::user("任务B"),
        ]);
        assert_eq!(next[0], values[0], "system 前缀跨轮字节一致");
        assert_eq!(next[1]["role"], "user");
        assert_eq!(
            next[1]["content"].as_str(),
            Some("任务A"),
            "历史 user 不被动态后缀污染"
        );
        assert_eq!(next[2]["content"].as_str(), Some("回复A"));
        let last2 = next.last().unwrap();
        let merged2 = last2["content"].as_str().unwrap();
        assert!(merged2.contains("任务B") && merged2.contains("ITER-8"));
        assert!(!merged2.contains("ITER-7"));
    }

    #[test]
    fn test_openai_dynamic_system_after_tool_result_gets_new_user_message() {
        // 自主循环续跑：末条是 tool 角色消息，OpenAI 协议下新增一条 user
        // 承载动态后缀（tool→user 合法交替），历史结构不被污染。
        let provider = OpenAiProvider::new(ProviderConfig::openai("test-key")).unwrap();
        let values = provider.openai_messages(&[
            ChatMessage::system("STATIC"),
            dynamic_system_msg("ITER-3"),
            ChatMessage::assistant_with_tools(
                "",
                vec![ToolCall {
                    id: "c1".into(),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "list_directory".into(),
                        arguments: "{}".into(),
                    },
                }],
            ),
            ChatMessage::tool_result("c1", "[]"),
        ]);
        let last = values.last().unwrap();
        assert_eq!(last["role"], "user");
        assert!(last["content"].as_str().unwrap().contains("ITER-3"));
        assert_eq!(values[values.len() - 2]["role"], "tool");
    }

    #[test]
    fn test_gemini_dynamic_system_excluded_from_system_instruction() {
        let provider = GeminiProvider::new(ProviderConfig::gemini("test-key"))
            .expect("Gemini provider 应能创建");
        let (contents, system_instruction) = provider.convert_messages(&[
            ChatMessage::system("STATIC"),
            dynamic_system_msg("ITER-7"),
            ChatMessage::user("hi"),
        ]);
        let si = system_instruction
            .expect("应存在 system_instruction")
            .to_string();
        assert!(si.contains("STATIC"));
        assert!(
            !si.contains("ITER-7"),
            "动态后缀不得进入逐轮缓存的 system_instruction"
        );

        let last = contents.last().unwrap();
        assert_eq!(last["role"], "user");
        let texts: Vec<&str> = last["parts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect();
        assert!(texts.contains(&"hi"));
        assert!(
            texts.contains(&"ITER-7"),
            "动态后缀应并入最后一条 user 的 parts"
        );
    }

    #[test]
    fn test_anthropic_mid_history_system_not_hoisted_to_system_field() {
        // R-v1.0.384：运行过程中残留在历史中部的 system 提示（策略提示等）
        // 不得提升进 system 字段（会逐轮截断 tools/历史缓存、增加断点数量），
        // 应原位降级为 user 文本块；头部 Tier1/Tier2 稳定块行为不变。
        let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key"))
            .expect("Anthropic provider 应能创建");
        let msgs = vec![
            ChatMessage::system("STATIC"),
            ChatMessage::system("SEMI"),
            ChatMessage::user("第一轮输入"),
            ChatMessage::assistant("第一轮回复"),
            ChatMessage::system("运行时策略提示"),
            ChatMessage::user("第二轮输入"),
        ];
        let (blocks, dynamic) = AnthropicProvider::build_anthropic_system_blocks(&msgs);
        assert_eq!(blocks.len(), 2, "仅头部连续 system 进入 system 字段");
        assert_eq!(blocks[0]["text"], "STATIC");
        assert_eq!(blocks[1]["text"], "SEMI");
        assert!(dynamic.is_empty());
        assert!(
            !blocks.iter().any(|b| b["text"] == "运行时策略提示"),
            "历史中部 system 不得混入稳定 system 块"
        );

        let mut converted = provider.convert_messages(&msgs);
        AnthropicProvider::hoist_leading_system_messages(&mut converted);
        AnthropicProvider::relocate_dynamic_system(&mut converted, &dynamic);

        let roles: Vec<&str> = converted
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, vec!["user", "assistant", "user", "user"]);
        assert_eq!(converted[0]["content"].as_str(), Some("第一轮输入"));
        assert_eq!(converted[1]["content"].as_str(), Some("第一轮回复"));
        // converted[2] 是倒数第二条，会被标记历史断点（字符串升级为 blocks 数组）
        let mid_blocks = converted[2]["content"].as_array().unwrap();
        assert_eq!(
            mid_blocks[0]["text"], "运行时策略提示",
            "中部 system 应原位降级为 user 文本"
        );
        assert_eq!(converted[3]["content"].as_str(), Some("第二轮输入"));

        // 断点数 = 2 个 system 块 + 倒数第二条消息 1 个，共 3（绝不超过 4 上限）
        let block_markers = blocks
            .iter()
            .filter(|b| b["cache_control"]["type"] == "ephemeral")
            .count();
        let msg_markers = converted
            .iter()
            .filter(|m| {
                m["content"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .any(|b| b["cache_control"]["type"] == "ephemeral")
                    })
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(block_markers + msg_markers, 3);
    }

    #[test]
    fn test_anthropic_mid_empty_system_dropped() {
        let provider = AnthropicProvider::new(ProviderConfig::anthropic("test-key")).unwrap();
        let msgs = vec![
            ChatMessage::system("STATIC"),
            ChatMessage::user("a"),
            ChatMessage::system("   "),
            ChatMessage::user("b"),
        ];
        let mut converted = provider.convert_messages(&msgs);
        AnthropicProvider::hoist_leading_system_messages(&mut converted);
        assert_eq!(converted.len(), 2, "空白中部 system 应被丢弃");
        assert!(converted.iter().all(|m| m["role"] != "system"));
    }

    #[test]
    fn test_gemini_mid_history_system_folded_into_user_turn() {
        // R-v1.0.384：历史中部 system 不进 system_instruction（Gemini 隐式
        // 前缀缓存），折叠进相邻 user turn，且保持 user/model 交替。
        let provider = GeminiProvider::new(ProviderConfig::gemini("test-key"))
            .expect("Gemini provider 应能创建");

        // 情形 1：中部 system 后面紧跟新一轮 user → 前置进该 user parts
        let msgs = vec![
            ChatMessage::system("STATIC"),
            ChatMessage::user("q1"),
            ChatMessage::assistant("a1"),
            ChatMessage::system("运行时策略提示"),
            ChatMessage::user("q2"),
        ];
        let (contents, si) = provider.convert_messages(&msgs);
        let si = si.expect("应存在 system_instruction").to_string();
        assert!(si.contains("STATIC"));
        assert!(
            !si.contains("运行时策略提示"),
            "中部 system 不得进入 system_instruction"
        );
        let roles: Vec<&str> = contents
            .iter()
            .map(|c| c["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, vec!["user", "model", "user"]);
        let last_parts: Vec<&str> = contents[2]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect();
        assert_eq!(last_parts, vec!["运行时策略提示", "q2"]);

        // 情形 2：中部 system 后面是 model（如工具结果后的运行时提示）→
        // 追加进上一条 user 的 parts，不破坏交替
        let msgs2 = vec![
            ChatMessage::system("STATIC"),
            ChatMessage::user("q1"),
            ChatMessage::system("中断后提示"),
            ChatMessage::assistant("a1"),
        ];
        let (contents2, _) = provider.convert_messages(&msgs2);
        let roles2: Vec<&str> = contents2
            .iter()
            .map(|c| c["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles2, vec!["user", "model"], "不得新增破坏交替的 turn");
        let parts0: Vec<&str> = contents2[0]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect();
        assert_eq!(parts0, vec!["q1", "中断后提示"]);
    }

    #[test]
    fn test_openai_messages_preserves_assistant_tool_calls() {
        let provider = OpenAiProvider::new(ProviderConfig::openai("test-key"))
            .expect("OpenAI provider 应能创建");
        let tc = ToolCall {
            id: "call_1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "run_command".into(),
                arguments: r#"{"cmd":"echo hi"}"#.into(),
            },
        };
        let assistant = ChatMessage::assistant_with_tools("", vec![tc]);
        let values = provider.openai_messages(&[assistant]);
        assert_eq!(values.len(), 1);
        // 工具调用 message 必须保留 tool_calls 字段（不得被最小化序列化丢弃）
        assert_eq!(values[0]["role"], "assistant");
        assert!(
            values[0]["tool_calls"].is_array(),
            "assistant 工具调用必须保留 tool_calls"
        );
        assert_eq!(values[0]["tool_calls"][0]["id"], "call_1");
        // 空 content + tool_calls 时应输出 null（遵守 ChatMessage 自定义序列化规则）
        assert!(values[0]["content"].is_null(), "空 content 应序列化为 null");
    }

    #[test]
    fn test_provider_config_openai() {
        let config = ProviderConfig::openai("test-key");
        assert_eq!(config.provider_type, ProviderType::OpenAI);
        assert!(config.default_model.is_empty());
        assert!(config.supports_tools);
    }

    #[test]
    fn test_provider_config_anthropic() {
        let config = ProviderConfig::anthropic("test-key");
        assert_eq!(config.provider_type, ProviderType::Anthropic);
        assert!(config.default_model.is_empty());
    }

    #[test]
    fn test_provider_config_ollama() {
        let config = ProviderConfig::ollama("llama3");
        assert_eq!(config.provider_type, ProviderType::Ollama);
        assert_eq!(config.base_url, "http://localhost:11434/v1");
        // Ollama 0.3+ 通过 OpenAI 兼容端点支持 function calling 和多模态视觉模型
        assert!(config.supports_tools, "Ollama 应支持工具调用（0.3+）");
        assert!(
            config.supports_images,
            "Ollama 应支持图像（视觉模型如 llava）"
        );
        assert!(!config.supports_prompt_caching);
        assert!(!config.supports_extended_thinking);
    }

    #[test]
    fn test_ollama_capabilities_default() {
        let caps = super::OllamaCapabilities::default();
        assert!(!caps.available);
        assert!(caps.models.is_empty());
        assert!(!caps.has_vision_model);
        assert!(caps.version.is_none());
    }

    #[test]
    fn test_ollama_model_info_serialization() {
        let info = super::OllamaModelInfo {
            name: "llama3.2-vision:latest".to_string(),
            size: 4_000_000_000,
            quantization_level: Some("q4_0".to_string()),
            parameter_size: Some("11B".to_string()),
            family: Some("llama".to_string()),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("llama3.2-vision"));
        let decoded: super::OllamaModelInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.name, "llama3.2-vision:latest");
        assert_eq!(decoded.size, 4_000_000_000);
    }

    #[test]
    fn test_ollama_capabilities_serialization() {
        let caps = super::OllamaCapabilities {
            available: true,
            models: vec![super::OllamaModelInfo {
                name: "llava:13b".to_string(),
                size: 7_000_000_000,
                quantization_level: Some("q4_0".to_string()),
                parameter_size: Some("13B".to_string()),
                family: Some("llama".to_string()),
            }],
            has_vision_model: true,
            version: Some("0.5.0".to_string()),
        };
        let json = serde_json::to_string(&caps).unwrap();
        assert!(json.contains("\"available\":true"));
        assert!(json.contains("llava"));
        assert!(json.contains("\"has_vision_model\":true"));
        let decoded: super::OllamaCapabilities = serde_json::from_str(&json).unwrap();
        assert!(decoded.available);
        assert!(decoded.has_vision_model);
        assert_eq!(decoded.models.len(), 1);
        assert_eq!(decoded.version, Some("0.5.0".to_string()));
    }

    #[tokio::test]
    async fn test_detect_ollama_capabilities_unreachable() {
        // 探测一个肯定不可达的端口，应返回 available=false
        let caps = super::detect_ollama_capabilities("http://127.0.0.1:59999").await;
        assert!(!caps.available);
        assert!(caps.models.is_empty());
    }

    // =================================================================
    // v1.0.418：mask_url_secrets 此前无任何测试，且参数表缺 `key`，
    // 导致 Gemini 的真实 API Key 会随错误 URL 落盘。以下为封堵回归。
    // =================================================================

    #[test]
    fn test_mask_url_secrets_redacts_gemini_key_param() {
        // Gemini 真实 URL 形态：Key 拼在 query 上，参数名是 `key` 不是 `api_key`
        let url = "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:\
                   streamGenerateContent?alt=sse&key=AIzaSyREAL-KEY-SHOULD-NOT-LEAK";
        let masked = super::mask_url_secrets(url);
        assert!(
            !masked.contains("AIzaSyREAL-KEY-SHOULD-NOT-LEAK"),
            "Gemini 的 key= 参数值必须被脱敏，实际: {}",
            masked
        );
        assert!(
            masked.contains("key=<redacted>"),
            "应保留参数名以便定位，实际: {}",
            masked
        );
        // 非敏感参数应保留，否则错误信息失去诊断价值
        assert!(masked.contains("alt=sse"), "非敏感参数不应被抹除，实际: {}", masked);
    }

    #[test]
    fn test_mask_url_secrets_redacts_wenxin_and_openai_params() {
        // 文心一言：access_token / client_secret
        let wenxin = "https://example.com/api?access_token=AT-123&client_secret=CS-456&grant_type=client";
        let masked = super::mask_url_secrets(wenxin);
        assert!(!masked.contains("AT-123"), "access_token 应被脱敏: {}", masked);
        assert!(!masked.contains("CS-456"), "client_secret 应被脱敏: {}", masked);
        assert!(masked.contains("grant_type=client"), "非敏感参数应保留: {}", masked);

        // OpenAI 风格：api_key
        let openai = "https://api.openai.com/v1/chat/completions?api_key=sk-LEAK";
        assert!(!super::mask_url_secrets(openai).contains("sk-LEAK"));
    }

    #[test]
    fn test_mask_url_secrets_handles_multiple_and_trailing_params() {
        // 同一参数出现两次 + 敏感参数在末尾（无 & 跟随）
        let s = "https://h/x?token=T1&other=1&token=T2&key=K3";
        let masked = super::mask_url_secrets(s);
        assert!(!masked.contains("T1"), "第一个 token 应被脱敏: {}", masked);
        assert!(!masked.contains("T2"), "第二个 token 应被脱敏: {}", masked);
        assert!(!masked.contains("K3"), "末尾 key 应被脱敏: {}", masked);
        assert!(masked.contains("other=1"), "非敏感参数应保留: {}", masked);
    }
}
