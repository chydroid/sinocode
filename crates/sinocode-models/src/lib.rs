//! # SinoCode Models - 模型抽象层
//!
//! 本模块提供统一的模型接口，支持多种 AI 模型提供商。
//!
//! 设计理念：
//!   多端点支持和 模型抽象，SinoCode 的模型层
//!   通过 trait 定义统一接口，每个模型提供商（OpenAI、Anthropic、本地模型等）
//!   实现该接口，使上层业务逻辑与具体模型实现解耦。
//!
//! 支持的模型提供商：
//!   - OpenAI (GPT-5, GPT-5.4, o4, o4-mini)
//!   - Anthropic (Claude 4 Opus/Sonnet/Haiku)
//!   - 本地模型 (Ollama, LM Studio)
//!   - 国产模型 (DeepSeek, 通义千问, 智谱GLM) - Phase 1+

pub mod attempt_tracker;
pub mod auth;
pub mod effort;
pub mod embedding;
pub mod error;
pub mod failover;
pub mod model_catalog;
pub mod network_retry;
pub mod overflow_detect;
pub mod pricing;
pub mod provider;
pub mod provider_activity;
// v1.0.442：导出 provider_doctor —— CLI 的 `sinocode provider test` 需要它做
// 连通性测试。此前该模块存在但**未在 lib.rs 注册**，等于一份死代码，
// 谁都调不到（GUI 侧是自己手写 15s 超时的 HTTP 测试，逻辑与它重复）。
pub mod provider_doctor;
pub mod provider_health;
pub mod reasoning_effort;
pub mod router;
pub mod structured_output;
pub mod types;

// 重新导出核心类型
pub use auth::{AuthError, AuthTokenStore, OAuthRefreshConfig, OAuthToken, OAuthTokenManager};
pub use error::ModelError;
pub use failover::{
    classify_failover_error_message, error_looks_like_credential_failure,
    error_looks_like_quota_exhaustion, estimate_tokens_from_chars,
    should_mark_provider_unavailable, FailoverDecision, ProviderFailoverPrompt,
};
pub use model_catalog::{
    context_window as model_context_window, lookup as lookup_model,
    max_output_tokens as model_max_output_tokens, supports_reasoning as model_supports_reasoning,
    ModelMeta,
};
pub use pricing::{
    estimate_cost, lookup as lookup_pricing, models_dev_provider_id,
    resolve_cost as resolve_pricing, ModelCost,
};
pub use provider::{
    create_provider, detect_ollama_capabilities, fresh_transport_client, shared_http_client,
    AnthropicProvider, BedrockProvider, DeepSeekProvider, GeminiProvider, GroqProvider,
    ModelProvider, MultiKeyProvider, OllamaCapabilities, OllamaModelInfo, OllamaProvider,
    OpenAiProvider, OpenRouterProvider, ProviderConfig, ProviderType, QwenProvider, WenxinProvider,
    ZhipuProvider,
};
pub use router::{ModelRouter, RouteInfo, AUTO_MODEL_SELECT};
pub use types::*;

// 重新导出 Embedding 相关类型
pub use embedding::{
    batch_cosine_similarity, cosine_similarity, create_best_embedder, current_backend, embed,
    embed_batch, embed_cache_stats, find_similar, is_model_available, set_global_embedder,
    Embedder, EmbeddingEntry, EmbeddingIndex, EmbeddingVec, LocalEmbedder, EMBEDDING_DIM,
};

// 重新导出结构化输出相关类型
pub use structured_output::{
    build_format_instruction, build_response_format, extract_json_from_text, JsonSchemaDefinition,
    StructuredOutputConfig, StructuredOutputMode, StructuredOutputParser, ValidationResult,
};

// ONNX Embedder（仅在启用 onnx-embedding feature 时可用）
#[cfg(feature = "onnx-embedding")]
pub use embedding::OnnxEmbedder;
