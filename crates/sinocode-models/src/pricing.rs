//! 实时模型定价目录
//!
//! 数据源：<https://models.dev/api.json>，免费无鉴权 JSON 目录，覆盖 140+ 提供商的
//! 每模型 `input`/`output`/`cache_read`/`cache_write` USD 每百万 token 价格。
//!
//! # 设计
//!
//! - 24 小时磁盘缓存（`~/.sinocode/cache/models_dev_pricing.json`）
//! - 同步 `lookup()` 永不阻塞网络；缓存缺失/过期时调度后台刷新
//! - 内存缓存按磁盘路径键控，避免不同 `SINOCODE_HOME` 串扰
//! - 使用 `crate::provider::shared_http_client()` 复用连接池
//!
//! # 查询流程
//!
//! 调用方先查 curated 静态表（精确、人工审核），再查本目录，
//! 最后查 provider 特定源（如 OpenRouter endpoints），最后才用兜底值。

use crate::provider::shared_http_client;
use crate::ProviderType;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API_URL: &str = "https://models.dev/api.json";
const CACHE_FILE: &str = "models_dev_pricing.json";
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// 每模型 USD 价格（每百万 token）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelCost {
    /// 输入 token 价格（USD / 百万 token）
    pub input_usd_per_mtok: f64,
    /// 输出 token 价格（USD / 百万 token）
    pub output_usd_per_mtok: f64,
    /// 缓存读 token 价格（可选，USD / 百万 token）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_usd_per_mtok: Option<f64>,
    /// 缓存写 token 价格（可选，USD / 百万 token）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_usd_per_mtok: Option<f64>,
}

/// 磁盘/内存缓存结构
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PricingCache {
    /// 缓存写入时间（UNIX 秒），用于 TTL 检查
    pub(crate) cached_at_unix_secs: u64,
    /// provider id（models.dev id）→ model id → cost
    pub(crate) providers: HashMap<String, HashMap<String, ModelCost>>,
}

/// 内存缓存：按磁盘路径键控，避免不同 `SINOCODE_HOME` 串扰。
///
/// 用 `Arc` 持有，避免每次查询都深拷贝多模型 map（数千条目深拷贝会显著占用 CPU）。
static MEMORY_CACHE: Mutex<Option<(PathBuf, Arc<PricingCache>)>> = Mutex::new(None);

/// 后台刷新进行中标志：`true` 表示已有刷新任务在跑，跳过新调度。
static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// 返回缓存文件路径：`~/.sinocode/cache/models_dev_pricing.json`
fn cache_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".sinocode")
        .join("cache")
        .join(CACHE_FILE)
}

/// 当前 UNIX 时间（秒），失败时返回 0
fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 加载缓存：优先内存，未命中则从磁盘读取并回填内存。
fn load_cache() -> Option<Arc<PricingCache>> {
    let path = cache_path();
    {
        let memory = MEMORY_CACHE.lock().ok()?;
        if let Some((cached_path, cache)) = memory.as_ref() {
            if cached_path == &path {
                return Some(Arc::clone(cache));
            }
        }
    }
    let bytes = std::fs::read(&path).ok()?;
    let cache: PricingCache = serde_json::from_slice(&bytes).ok()?;
    let cache = Arc::new(cache);
    if let Ok(mut memory) = MEMORY_CACHE.lock() {
        *memory = Some((path, Arc::clone(&cache)));
    }
    Some(cache)
}

/// 保存缓存：同时写入内存和磁盘。
fn save_cache(cache: &PricingCache) {
    let path = cache_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            tracing::warn!("[pricing] 创建缓存目录失败: {}", e);
        }
    }
    if let Ok(mut memory) = MEMORY_CACHE.lock() {
        *memory = Some((path.clone(), Arc::new(cache.clone())));
    }
    if let Ok(json) = serde_json::to_vec_pretty(cache) {
        if let Err(e) = std::fs::write(&path, json) {
            tracing::warn!("[pricing] 写入磁盘缓存失败: {}", e);
        }
    }
}

/// 将 sinocode `ProviderType` 映射到 models.dev provider id。
///
/// models.dev 使用稳定的 provider id（如 `anthropic`、`openai`、`deepseek`），
/// 与 sinocode 内部枚举的 snake_case 标识基本对齐，但部分需要特殊映射。
pub fn models_dev_provider_id(provider_type: &ProviderType) -> Option<&'static str> {
    Some(match provider_type {
        ProviderType::OpenAI => "openai",
        ProviderType::Anthropic => "anthropic",
        ProviderType::OpenRouter => "openrouter",
        ProviderType::DeepSeek => "deepseek",
        ProviderType::Qwen => "alibaba",
        ProviderType::Zhipu => "zhipu",
        ProviderType::Wenxin => "baidu",
        ProviderType::Groq => "groq",
        ProviderType::Mistral => "mistral",
        ProviderType::Together => "togetherai",
        ProviderType::Fireworks => "fireworks-ai",
        ProviderType::Cohere => "cohere",
        ProviderType::Moonshot => "moonshotai",
        ProviderType::MiniMax => "minimax",
        ProviderType::Baichuan => "baichuan",
        ProviderType::StepFun => "stepfun",
        ProviderType::Gemini => "google",
        ProviderType::Bedrock => "amazon-bedrock",
        // 本地推理无外部定价
        ProviderType::Ollama | ProviderType::LMStudio | ProviderType::Vllm => return None,
        // 自定义 provider 无法预知映射
        ProviderType::Custom(_) => return None,
    })
}

/// 规整化模型 ID：去除前后空白，处理常见的 OpenRouter `provider/model` 前缀。
///
/// 调用 `lookup` 时若带 provider 前缀（如 `anthropic/claude-3-opus`），
/// 会先尝试原 ID，未命中再剥离前缀重试 bare model name。
fn normalize_model_id(model: &str) -> &str {
    model.trim()
}

/// 查询模型的实时定价。
///
/// 永不阻塞网络：缓存缺失时返回 `None` 并调度后台刷新。
///
/// # 参数
/// - `provider_type`：sinocode 内部 provider 类型枚举
/// - `model`：模型 ID（如 `claude-3-5-sonnet-20241022`、`gpt-5.4`）
///
/// # 返回
/// `Some(ModelCost)` 表示缓存中找到定价；`None` 表示未找到或缓存不可用。
pub fn lookup(provider_type: &ProviderType, model: &str) -> Option<ModelCost> {
    let provider_id = models_dev_provider_id(provider_type)?;
    let cache = ensure_cache_fresh()?;
    let models = cache.providers.get(provider_id)?;
    let model = normalize_model_id(model);
    if let Some(cost) = models.get(model) {
        return Some(*cost);
    }
    // OpenRouter 风格 ID（`anthropic/claude-...`）：剥离前缀后重试 bare model name
    if let Some((_, bare)) = model.rsplit_once('/') {
        return models.get(bare).copied();
    }
    None
}

/// 解析模型定价：静态目录优先，其次 models.dev 缓存。
///
/// 静态目录（[`crate::model_catalog`]）保证离线/首次启动也有价格，
/// models.dev 缓存覆盖目录之外的长尾模型。所有成本计算都应走这里，
/// 避免同一个模型在不同调用点使用不同价格。
pub fn resolve_cost(provider_type: &ProviderType, model: &str) -> Option<ModelCost> {
    crate::model_catalog::lookup(model)
        .and_then(|meta| meta.pricing)
        .or_else(|| lookup(provider_type, model))
}

/// 返回尽可能新鲜的缓存；缓存缺失/过期时调度后台刷新。
fn ensure_cache_fresh() -> Option<Arc<PricingCache>> {
    let cache = load_cache();
    let stale = cache
        .as_ref()
        .map(|c| now_unix_secs().saturating_sub(c.cached_at_unix_secs) >= CACHE_TTL_SECS)
        .unwrap_or(true);
    if stale {
        schedule_refresh();
    }
    cache
}

/// 调度一次性后台刷新。
///
/// - 用 `REFRESH_IN_FLIGHT` 保证同一时刻只有一个刷新任务
/// - 测试构建或环境变量 `SINOCODE_DISABLE_PRICING_REFRESH=1` 时不发起网络请求
/// - 优先复用当前 tokio runtime；无 runtime 时起独立线程 + 临时 runtime
/// - 使用 Drop guard 确保任务 panic 或被取消时 `REFRESH_IN_FLIGHT` 也能重置
pub fn schedule_refresh() {
    // 测试构建保持纯净，不发起网络请求
    let forced = std::env::var_os("SINOCODE_FORCE_PRICING_REFRESH").is_some();
    if !forced && (cfg!(test) || std::env::var_os("SINOCODE_DISABLE_PRICING_REFRESH").is_some()) {
        return;
    }
    if REFRESH_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    // Drop guard：无论 async 任务正常完成、panic 还是被 runtime 取消，
    // 都保证 REFRESH_IN_FLIGHT 被重置为 false，避免永久阻塞后续刷新
    struct RefreshGuard;
    impl Drop for RefreshGuard {
        fn drop(&mut self) {
            REFRESH_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }
    let work = || async {
        let _guard = RefreshGuard;
        if let Err(e) = refresh_now().await {
            tracing::warn!("[pricing] models.dev 缓存刷新失败: {:#}", e);
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(work());
    } else {
        std::thread::spawn(move || {
            if let Ok(runtime) = tokio::runtime::Runtime::new() {
                runtime.block_on(work());
            } else {
                REFRESH_IN_FLIGHT.store(false, Ordering::SeqCst);
            }
        });
    }
}

/// 拉取目录并持久化缓存。
async fn refresh_now() -> Result<()> {
    let client = shared_http_client();
    let response = client
        .get(API_URL)
        .header("Accept", "application/json")
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .context("HTTP 请求失败")?;
    if !response.status().is_success() {
        anyhow::bail!("HTTP {}", response.status());
    }
    let body = response.text().await.context("读取响应体失败")?;
    let cache = parse_api_response(&body)?;
    save_cache(&cache);
    tracing::info!(
        "[pricing] models.dev 缓存已刷新: {} providers, {} priced models",
        cache.providers.len(),
        cache.providers.values().map(HashMap::len).sum::<usize>()
    );
    Ok(())
}

/// 解析 models.dev API 响应为 `PricingCache`。
///
/// 期望结构：
/// ```json
/// {
///   "anthropic": {
///     "models": {
///       "claude-3-5-sonnet": { "cost": { "input": 3, "output": 15, "cache_read": 0.3, "cache_write": 3.75 } }
///     }
///   }
/// }
/// ```
pub(crate) fn parse_api_response(body: &str) -> Result<PricingCache> {
    let json: serde_json::Value = serde_json::from_str(body).context("响应不是合法 JSON")?;
    let top = json
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("顶层应为 provider 对象"))?;

    let mut providers: HashMap<String, HashMap<String, ModelCost>> = HashMap::new();
    for (provider_id, provider) in top {
        let Some(models) = provider.get("models").and_then(|m| m.as_object()) else {
            continue;
        };
        let mut parsed_models = HashMap::new();
        for (model_id, model) in models {
            let Some(cost) = model.get("cost") else {
                continue;
            };
            let (Some(input), Some(output)) = (
                cost.get("input").and_then(|v| v.as_f64()),
                cost.get("output").and_then(|v| v.as_f64()),
            ) else {
                continue;
            };
            parsed_models.insert(
                model_id.clone(),
                ModelCost {
                    input_usd_per_mtok: input,
                    output_usd_per_mtok: output,
                    cache_read_usd_per_mtok: cost.get("cache_read").and_then(|v| v.as_f64()),
                    cache_write_usd_per_mtok: cost.get("cache_write").and_then(|v| v.as_f64()),
                },
            );
        }
        if !parsed_models.is_empty() {
            providers.insert(provider_id.clone(), parsed_models);
        }
    }

    if providers.is_empty() {
        anyhow::bail!("models.dev 响应中无可定价模型");
    }
    Ok(PricingCache {
        cached_at_unix_secs: now_unix_secs(),
        providers,
    })
}

/// 估算单次调用的 USD 成本。
///
/// # 参数
/// - `provider_type`：provider 类型
/// - `model`：模型 ID
/// - `input_tokens`：输入 token 数
/// - `output_tokens`：输出 token 数
/// - `cache_read_tokens`：缓存读 token 数（可选，按 cache_read 价计费）
///
/// # 返回
/// `Some(usd)` 表示有定价可估算；`None` 表示缓存未命中或无该 provider 映射。
///
/// # 计算
/// `cost = input_tokens * input_price / 1_000_000 + output_tokens * output_price / 1_000_000 + cache_read_tokens * cache_read_price / 1_000_000`
pub fn estimate_cost(
    provider_type: &ProviderType,
    model: &str,
    input_tokens: usize,
    output_tokens: usize,
    cache_read_tokens: Option<usize>,
) -> Option<f64> {
    let cost = resolve_cost(provider_type, model)?;
    let mut total = 0.0;
    total += input_tokens as f64 * cost.input_usd_per_mtok / 1_000_000.0;
    total += output_tokens as f64 * cost.output_usd_per_mtok / 1_000_000.0;
    if let Some(cache_read) = cache_read_tokens {
        if let Some(cache_read_price) = cost.cache_read_usd_per_mtok {
            total += cache_read as f64 * cache_read_price / 1_000_000.0;
        }
    }
    Some(total)
}

// =============================================================================
// 测试专用辅助
// =============================================================================

/// 测试互斥锁：所有改动共享缓存（内存+磁盘）的测试必须先持有此锁，
/// 避免并行测试相互覆盖磁盘缓存文件导致 flaky 失败。
#[cfg(test)]
static TEST_CACHE_MUTEX: Mutex<()> = Mutex::new(());

#[cfg(test)]
fn lock_test_cache() -> std::sync::MutexGuard<'static, ()> {
    TEST_CACHE_MUTEX.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
fn save_test_cache(entries: &[(&str, &str, ModelCost)]) {
    let mut providers: HashMap<String, HashMap<String, ModelCost>> = HashMap::new();
    for (provider, model, cost) in entries {
        providers
            .entry((*provider).to_string())
            .or_default()
            .insert((*model).to_string(), *cost);
    }
    save_cache(&PricingCache {
        cached_at_unix_secs: now_unix_secs(),
        providers,
    });
}

#[cfg(test)]
fn clear_memory_cache_for_tests() {
    if let Ok(mut memory) = MEMORY_CACHE.lock() {
        *memory = None;
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_models_dev_shape() {
        let body = r#"{
            "deepseek": {
                "id": "deepseek",
                "models": {
                    "deepseek-v3": {
                        "cost": {"input": 0.14, "output": 0.28, "cache_read": 0.0028}
                    },
                    "free-model": {"cost": {"input": 0, "output": 0}},
                    "no-cost-model": {}
                }
            },
            "anthropic": {
                "models": {
                    "claude-sonnet-4": {
                        "cost": {"input": 3, "output": 15, "cache_read": 0.3, "cache_write": 3.75}
                    }
                }
            }
        }"#;
        let cache = parse_api_response(body).expect("应解析成功");
        let deepseek = cache.providers.get("deepseek").expect("应有 deepseek");
        assert_eq!(deepseek.len(), 2, "无 cost 字段的模型应被跳过");
        let flash = deepseek.get("deepseek-v3").expect("应有 deepseek-v3");
        assert!((flash.input_usd_per_mtok - 0.14).abs() < 1e-9);
        assert!((flash.output_usd_per_mtok - 0.28).abs() < 1e-9);
        assert_eq!(flash.cache_read_usd_per_mtok, Some(0.0028));
        assert_eq!(flash.cache_write_usd_per_mtok, None);

        let sonnet = cache
            .providers
            .get("anthropic")
            .and_then(|m| m.get("claude-sonnet-4"))
            .expect("应有 claude-sonnet-4");
        assert!((sonnet.input_usd_per_mtok - 3.0).abs() < 1e-9);
        assert_eq!(sonnet.cache_write_usd_per_mtok, Some(3.75));
    }

    #[test]
    fn rejects_empty_response() {
        assert!(parse_api_response("{}").is_err());
        assert!(parse_api_response("[]").is_err());
    }

    #[test]
    fn rejects_invalid_json() {
        assert!(parse_api_response("not json").is_err());
        assert!(parse_api_response("").is_err());
    }

    #[test]
    fn provider_mapping_covers_sinocode_providers() {
        assert_eq!(
            models_dev_provider_id(&ProviderType::Anthropic),
            Some("anthropic")
        );
        assert_eq!(
            models_dev_provider_id(&ProviderType::OpenAI),
            Some("openai")
        );
        assert_eq!(
            models_dev_provider_id(&ProviderType::DeepSeek),
            Some("deepseek")
        );
        assert_eq!(models_dev_provider_id(&ProviderType::Qwen), Some("alibaba"));
        assert_eq!(
            models_dev_provider_id(&ProviderType::Moonshot),
            Some("moonshotai")
        );
        assert_eq!(
            models_dev_provider_id(&ProviderType::Gemini),
            Some("google")
        );
        assert_eq!(
            models_dev_provider_id(&ProviderType::Bedrock),
            Some("amazon-bedrock")
        );
    }

    #[test]
    fn provider_mapping_returns_none_for_local_providers() {
        assert_eq!(models_dev_provider_id(&ProviderType::Ollama), None);
        assert_eq!(models_dev_provider_id(&ProviderType::LMStudio), None);
        assert_eq!(models_dev_provider_id(&ProviderType::Vllm), None);
        assert_eq!(
            models_dev_provider_id(&ProviderType::Custom("foo".to_string())),
            None
        );
    }

    #[test]
    fn lookup_uses_cache_and_strips_provider_prefix() {
        // 此测试会写入磁盘缓存（测试环境 home 目录），
        // sinocode 未提供 test home 隔离
        // 通过 TEST_CACHE_MUTEX 串行化避免并行测试相互覆盖磁盘缓存。
        let _guard = lock_test_cache();
        clear_memory_cache_for_tests();

        save_test_cache(&[
            (
                "anthropic",
                "claude-sonnet-4",
                ModelCost {
                    input_usd_per_mtok: 3.0,
                    output_usd_per_mtok: 15.0,
                    cache_read_usd_per_mtok: Some(0.3),
                    cache_write_usd_per_mtok: Some(3.75),
                },
            ),
            (
                "openrouter",
                "kimi-k2",
                ModelCost {
                    input_usd_per_mtok: 0.5,
                    output_usd_per_mtok: 2.0,
                    cache_read_usd_per_mtok: None,
                    cache_write_usd_per_mtok: None,
                },
            ),
        ]);

        // 直接命中
        let sonnet = lookup(&ProviderType::Anthropic, "claude-sonnet-4").expect("应有定价");
        assert!((sonnet.input_usd_per_mtok - 3.0).abs() < 1e-9);

        // OpenRouter 风格 ID 剥离前缀后命中
        let kimi = lookup(&ProviderType::OpenRouter, "moonshotai/kimi-k2").expect("应有定价");
        assert!((kimi.output_usd_per_mtok - 2.0).abs() < 1e-9);

        // 未知模型返回 None
        assert!(lookup(&ProviderType::Anthropic, "claude-unknown").is_none());

        // 本地 provider 返回 None
        assert!(lookup(&ProviderType::Ollama, "llama3").is_none());

        clear_memory_cache_for_tests();
    }

    #[test]
    fn estimate_cost_calculates_input_output_and_cache_read() {
        let _guard = lock_test_cache();
        clear_memory_cache_for_tests();

        // 用静态目录之外的模型，确保走 models.dev 缓存路径
        save_test_cache(&[(
            "anthropic",
            "claude-sonnet-9-experimental",
            ModelCost {
                input_usd_per_mtok: 3.0,
                output_usd_per_mtok: 15.0,
                cache_read_usd_per_mtok: Some(0.3),
                cache_write_usd_per_mtok: Some(3.75),
            },
        )]);

        // 1M input + 0.5M output + 2M cache_read
        // = 3.0 + 7.5 + 0.6 = 11.1 USD
        let cost = estimate_cost(
            &ProviderType::Anthropic,
            "claude-sonnet-9-experimental",
            1_000_000,
            500_000,
            Some(2_000_000),
        )
        .expect("应估算成本");
        assert!((cost - 11.1).abs() < 1e-6, "估算成本 {} 应接近 11.1", cost);

        // 无 cache_read_tokens
        let cost_no_cache = estimate_cost(
            &ProviderType::Anthropic,
            "claude-sonnet-9-experimental",
            1_000_000,
            500_000,
            None,
        )
        .expect("应估算成本");
        assert!(
            (cost_no_cache - 10.5).abs() < 1e-6,
            "估算成本 {} 应为 10.5",
            cost_no_cache
        );

        // 未知 provider/model 返回 None
        assert!(estimate_cost(&ProviderType::Ollama, "llama3", 1000, 500, None).is_none());

        clear_memory_cache_for_tests();
    }

    /// 静态目录优先于 models.dev 缓存：人工审核过的价格不应被缓存覆盖。
    #[test]
    fn estimate_cost_prefers_static_catalog() {
        let _guard = lock_test_cache();
        clear_memory_cache_for_tests();

        save_test_cache(&[(
            "anthropic",
            "claude-sonnet-4",
            ModelCost {
                input_usd_per_mtok: 999.0,
                output_usd_per_mtok: 999.0,
                cache_read_usd_per_mtok: Some(999.0),
                cache_write_usd_per_mtok: None,
            },
        )]);

        let cost = estimate_cost(
            &ProviderType::Anthropic,
            "claude-sonnet-4",
            1_000_000,
            500_000,
            None,
        )
        .expect("静态目录应提供定价");
        assert!(
            (cost - 10.5).abs() < 1e-6,
            "应使用静态目录 3/15，实际 {cost}"
        );

        clear_memory_cache_for_tests();
    }

    #[test]
    fn estimate_cost_ignores_cache_read_when_pricing_missing() {
        let _guard = lock_test_cache();
        clear_memory_cache_for_tests();

        // 该模型无 cache_read_usd_per_mtok 字段
        save_test_cache(&[(
            "openrouter",
            "kimi-k2",
            ModelCost {
                input_usd_per_mtok: 0.5,
                output_usd_per_mtok: 2.0,
                cache_read_usd_per_mtok: None,
                cache_write_usd_per_mtok: None,
            },
        )]);

        // 提供 cache_read_tokens 但无该字段定价 → 仅按 input/output 计费
        let cost = estimate_cost(
            &ProviderType::OpenRouter,
            "kimi-k2",
            1_000_000,
            500_000,
            Some(2_000_000),
        )
        .expect("应估算成本");
        // 0.5 + 1.0 = 1.5 USD（cache_read 部分被忽略）
        assert!((cost - 1.5).abs() < 1e-6, "成本应为 1.5, 实际 {}", cost);

        clear_memory_cache_for_tests();
    }

    #[test]
    fn schedule_refresh_is_noop_in_tests() {
        // 测试构建中 schedule_refresh 不应发起网络请求
        // 仅验证调用不 panic 且 REFRESH_IN_FLIGHT 保持 false
        schedule_refresh();
        assert!(!REFRESH_IN_FLIGHT.load(Ordering::SeqCst));
    }
}
