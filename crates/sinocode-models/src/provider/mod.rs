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

mod anthropic;
mod bedrock;
mod gemini;
mod multi_key;
mod ollama_caps;
mod openai;
#[cfg(test)]
mod tests;
mod transport;
mod types;
mod util;
mod wenxin;

pub use anthropic::{AnthropicProvider, AnthropicSseStream};
pub use bedrock::{BedrockProvider, BedrockSseStream};
pub use gemini::{GeminiProvider, GeminiSseStream};
pub use multi_key::MultiKeyProvider;
pub use ollama_caps::{detect_ollama_capabilities, OllamaCapabilities, OllamaModelInfo};
pub use openai::{
    sse_parse_drop_count, DeepSeekProvider, GroqProvider, OllamaProvider, OpenAiProvider,
    OpenAiSseStream, OpenRouterProvider, QwenProvider, ZhipuProvider,
};
#[allow(unused_imports)] // 供 crate 内部（含测试）使用，非 test 构建下无引用
pub(crate) use transport::is_transient_handshake_err;
pub use transport::{fresh_transport_client, shared_http_client, ModelProvider};
pub use types::{ProviderConfig, ProviderType};
pub use wenxin::{WenxinProvider, WenxinSseStream};

#[allow(unused_imports)] // 供 provider 子模块（含测试）使用
pub(crate) use transport::SseBuffer;
use transport::{
    build_shared_client_builder, mask_url_secrets, parse_sse_payloads, request_with_retry,
    sse_data_payloads, sse_event_groups, BODY_READ_TIMEOUT_SECS, DEFAULT_MAX_RETRIES,
    SSE_MAX_BUFFER_SIZE, SSE_MAX_ITEMS_PER_POLL, STREAM_TIMEOUT_SECS,
};
use util::*;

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
