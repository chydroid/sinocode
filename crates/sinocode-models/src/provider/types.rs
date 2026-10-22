// =============================================================================
// SinoCode Models - 提供商：Provider 类型与配置
// =============================================================================

use super::*;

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

/// [ProviderConfig::retry_on_rate_limit] 的 serde 默认值。
///
/// 缺字段时沿用历史行为（命中 429 先用同一把凭据退避重试）。
fn default_retry_on_rate_limit() -> bool {
    true
}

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

    /// 命中 429（配额耗尽 / 速率限制）时，是否先用**同一把凭据**退避重试。
    ///
    /// 默认 true —— 单凭据场景下瞬时限速确实可能自愈，退避重试是对的。
    /// 但一个提供商配了多把 API Key 时（见 [crate::provider::MultiKeyProvider]），
    /// 额度耗尽型 429 用同一把 key 重试必然再失败，还要吃掉最长 3×60s 的
    /// Retry-After 等待；此时置 false 让它立即上抛，才能把时间让给换下一把 key。
    #[serde(default = "default_retry_on_rate_limit")]
    pub retry_on_rate_limit: bool,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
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
            retry_on_rate_limit: true,
        }
    }
}
