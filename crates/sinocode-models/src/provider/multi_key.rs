// =============================================================================
// SinoCode Models - 同一提供商多把 API Key 的无缝轮换
// =============================================================================
// 一个提供商配多把 key 时，把「配额耗尽」的压力分散到多把 key 上，而不是让
// 整个提供商立刻进入冷却、把会话降级到别的提供商。
//
// # 为什么是「包装器」而不是让 ProviderConfig 持有一个 key 列表
//
// 凭据被烤进 `reqwest::Client` 的 default_headers（见 `openai.rs::OpenAiProvider::new`
// 与 `anthropic.rs::AnthropicProvider::new`），一个实例只服务一把 key。给每把 key
// 建一个独立实例最省事，也天然避开「共享 client 改鉴权头」的并发竞态；本包装器
// 因此对上层（ModelRouter / AgentLoop / GUI）完全透明 —— 它就是一个 ModelProvider。
//
// # 轮换策略（与用户诉求一一对应）
//
// - **顺序优先**：平时只用靠前的健康 key；只有它返回配额/凭据类错误才换下一把。
// - **来回两轮**：第一轮试完未冷却的 key 后等一小会儿，再把全部 key 探第二轮
//   （额度是按 key 计的限速常常按分钟重置，第二探有意义）。
// - **两轮都失败才放弃本提供商**：返回最后一个错误，由 ModelRouter 现有的
//   `classify_failover_error_message` 把该提供商标记不可用并切到其它提供商。
// - **不轮换的情形**：网络瞬时抖动、上下文超限（413）、模型不存在 —— 换 key
//   不会变好，直接上抛，别白烧额度。
//
// # 冷却状态放在实例里，不放 provider_health 全局注册表
//
// 注册表按 provider 名建键，把 `名字#key2` 这种 key 级键塞进去会让所有
// 「按 provider 列举健康状态」的诊断与 UI 出现幽灵条目。key 级状态随
// MultiKeyProvider 实例存活即可：`Arc` 让克隆出的子路由器共享同一份状态，
// 配置变更重建 provider 时状态自然清零。
// =============================================================================

use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{ModelError, ModelResult};
use crate::failover::{
    classify_failover_error_message, error_looks_like_quota_exhaustion, FailoverDecision,
};
use crate::provider::{create_provider, ModelProvider};
use crate::types::{ChatRequest, ChatResponse, ChatStreamChunk};
use crate::ProviderConfig;

/// 全部 key 至少轮换两轮才放弃本提供商（「来回 2 次均出错后再换 provider」）。
const KEY_PASSES: usize = 2;

/// 第二轮前的等待窗口。
///
/// 刚失败的 key 立刻再撞一次多半还是失败，但按分钟重置的限速确实可能自愈；
/// 2 秒是「给一次机会」和「别把会话拖死」之间的折中。
const SECOND_PASS_WAIT: Duration = Duration::from_secs(2);

/// 配额/限速类失败后该 key 的基础冷却时长（连续失败按 2 的幂翻倍）。
const QUOTA_BASE_COOLDOWN: Duration = Duration::from_secs(30);

/// 凭据本身失效（invalid api key / 401 / 403）后的冷却时长。
///
/// 这类失败不会自愈，短时间内别再拿它撞；但也不做永久拉黑 —— 用户可能在
/// GUI 里换了 key，而重建 provider 时状态本就清零。
const CREDENTIAL_COOLDOWN: Duration = Duration::from_secs(600);

/// 单把 key 冷却时长上限。
const MAX_KEY_COOLDOWN: Duration = Duration::from_secs(600);

/// 单把 key 的轮换状态。
#[derive(Debug, Clone, Default)]
struct KeyState {
    /// 连续失败次数（成功即清零），用于冷却时长指数退避。
    consecutive_failures: u32,
    /// 冷却截止时间；`None` = 可用。
    cooled_until: Option<Instant>,
}

/// 一个提供商的多把 API Key 轮换包装器。
///
/// 见模块头注释。由 `sinocode-core` 的 `create_provider_from_entry` 在解析出
/// ≥ 2 把凭据时构造；单把 key 仍走原来的具体 provider 实例，行为不变。
pub struct MultiKeyProvider {
    /// 用户配置的提供商名（只用于日志与错误文案，绝不包含 key 内容）。
    name: String,
    /// 每把 key 一个独立 provider 实例，顺序即优先级。
    members: Vec<Arc<dyn ModelProvider>>,
    /// 对外展示/路由用的配置（取首个实例 —— 各 key 除凭据外完全相同）。
    display_config: ProviderConfig,
    /// 与 [Self::members] 等长的 key 状态；`Arc<Mutex<..>>` 使克隆出的
    /// 子路由器（子代理）共享同一份轮换状态。
    key_state: Arc<Mutex<Vec<KeyState>>>,
}

impl MultiKeyProvider {
    /// 用 `keys`（按优先级排序）为 `base_config` 描述的提供商建一个轮换池。
    ///
    /// 要求至少 2 把 key —— 单把 key 请直接用 `create_provider`，
    /// 包装它只会白多一层转发。
    ///
    /// 注意：`base_config` 的 `secret_key` 会原样复制给每个成员。文心一言和
    /// Bedrock 的凭据是 **key+secret 成对**，不同 key 配同一个 secret 是错的，
    /// 因此这两类 provider 不应交给本包装器（由配置层把关）。
    pub fn new(name: &str, base_config: ProviderConfig, keys: &[String]) -> ModelResult<Self> {
        if keys.len() < 2 {
            return Err(ModelError::ApiError(format!(
                "提供商 {} 的多 key 池需要至少 2 把 key（收到 {} 把）",
                name,
                keys.len()
            )));
        }

        let mut members = Vec::with_capacity(keys.len());
        for key in keys {
            let mut config = base_config.clone();
            config.api_key = Some(key.clone());
            // 池内成员一律关掉「429 同 key 退避重试」：额度耗尽型 429 用同一把
            // key 重试必然再失败，还要等最长 3×60s 的 Retry-After。立即上抛，
            // 把时间让给换下一把 key —— 这是「无缝切换」的前提。
            config.retry_on_rate_limit = false;
            members.push(create_provider(config)?);
        }

        let display_config = members[0].config().clone();
        Ok(Self {
            name: name.to_string(),
            members,
            display_config,
            key_state: Arc::new(Mutex::new(vec![KeyState::default(); keys.len()])),
        })
    }

    /// 池里的 key 把数（供诊断文案使用，不暴露任何 key 内容）。
    pub fn key_count(&self) -> usize {
        self.members.len()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Vec<KeyState>> {
        // Mutex 中毒意味着持锁期间 panic，属底层 bug 信号；恢复数据继续用，
        // 与 provider_health::lock_registry 的策略一致。
        self.key_state.lock().unwrap_or_else(|e| {
            tracing::error!("MultiKeyProvider key_state Mutex 中毒（持锁期间 panic），已恢复使用");
            e.into_inner()
        })
    }

    fn is_cooling(&self, index: usize) -> bool {
        self.state()[index]
            .cooled_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// 记下这次失败并把该 key 推入冷却；冷却时长按连续失败次数指数退避。
    fn note_failure(&self, index: usize, base_cooldown: Duration) {
        let mut state = self.state();
        let key = &mut state[index];
        key.consecutive_failures = key.consecutive_failures.saturating_add(1);
        let extra = key.consecutive_failures.saturating_sub(1).min(5);
        let cooldown = (base_cooldown * (1u32 << extra)).min(MAX_KEY_COOLDOWN);
        key.cooled_until = Some(Instant::now() + cooldown);
    }

    fn note_success(&self, index: usize) {
        let mut state = self.state();
        state[index] = KeyState::default();
    }

    /// 未冷却的 key 下标（保持配置顺序 = 优先级）；全部冷却时退回全部下标 ——
    /// 宁可探一次，也不要因为冷却就把一个还有救的提供商直接判死。
    fn healthy_indices(&self) -> Vec<usize> {
        let healthy: Vec<usize> = (0..self.members.len())
            .filter(|i| !self.is_cooling(*i))
            .collect();
        if healthy.is_empty() {
            (0..self.members.len()).collect()
        } else {
            healthy
        }
    }

    /// 该错误是否值得换一把 key 重试；`Some(冷却时长)` = 换，`None` = 上抛。
    ///
    /// 复用 `classify_failover_error_message`：它把「配额耗尽」与「凭据失效」
    /// 都判为 RetryAndMarkUnavailable，正是换 key 可能救回来的两类；再用
    /// 配额判定区分冷却长度。
    fn rotation_cooldown(error_message: &str) -> Option<Duration> {
        match classify_failover_error_message(error_message) {
            FailoverDecision::RetryAndMarkUnavailable => {
                Some(if error_looks_like_quota_exhaustion(error_message) {
                    QUOTA_BASE_COOLDOWN
                } else {
                    CREDENTIAL_COOLDOWN
                })
            }
            _ => None,
        }
    }

    /// 轮换执行：按 [Self::healthy_indices] 的顺序试第一轮，等
    /// [SECOND_PASS_WAIT] 后把全部 key 再试第二轮。
    ///
    /// `call` 收到具体成员实例与请求副本，因此 chat / chat_stream 共用同一套
    /// 轮换逻辑，只在最终返回类型上不同。
    async fn with_rotation<T, Fut, F>(&self, request: ChatRequest, mut call: F) -> ModelResult<T>
    where
        Fut: std::future::Future<Output = ModelResult<T>>,
        F: FnMut(Arc<dyn ModelProvider>, ChatRequest) -> Fut,
    {
        let first_pass = self.healthy_indices();
        // 第二轮：全部 key 再来一遍（「来回」语义）。KEY_PASSES 改动时这里跟着变。
        let plan: Vec<usize> = first_pass
            .iter()
            .copied()
            .chain(0..self.members.len())
            .take(KEY_PASSES * self.members.len())
            .collect();
        let second_pass_at = first_pass.len();

        let mut last_err: Option<ModelError> = None;
        for (step, index) in plan.iter().enumerate() {
            if step == second_pass_at && second_pass_at > 0 {
                tracing::info!(
                    "提供商 {} 的 {} 把 API Key 第一轮均失败，{} 毫秒后回头重试",
                    self.name,
                    self.members.len(),
                    SECOND_PASS_WAIT.as_millis()
                );
                // 等待必须可被「停止任务」打断，否则取消要等满一个窗口。
                crate::network_retry::cancellable_sleep(
                    SECOND_PASS_WAIT,
                    request.cancel_token.as_ref(),
                )
                .await?;
            }

            let member = self.members[*index].clone();
            match call(member, request.clone()).await {
                Ok(value) => {
                    self.note_success(*index);
                    if step > 0 {
                        tracing::info!(
                            "提供商 {} 已切换到 {} 并恢复推理（第 {}/{} 次尝试）",
                            self.name,
                            key_label(*index),
                            step + 1,
                            plan.len()
                        );
                    }
                    return Ok(value);
                }
                Err(e) => {
                    let message = format!("{}", e);
                    let Some(cooldown) = Self::rotation_cooldown(&message) else {
                        // 换 key 不可能变好（网络抖动 / 上下文超限 / 模型不存在 /
                        // 用户已取消）：原样上抛，保留错误的真实语义给上层。
                        return Err(e);
                    };
                    self.note_failure(*index, cooldown);
                    tracing::warn!(
                        "提供商 {} 的 {} 失败（{}），冷却 {:?} 后切换到下一把 API Key",
                        self.name,
                        key_label(*index),
                        message,
                        cooldown
                    );
                    last_err = Some(e);
                }
            }
        }

        // 两轮都失败：把最后一个错误带上「轮换过几把 key」的说明交回上层。
        // ModelRouter 的 classify_failover_error_message 据此把这个提供商标记
        // 不可用并切换到其它提供商 —— 这段完全复用现成链路，无需改动。
        // 原文案保留在前， appended 说明只加尾注，保证 429 等状态码仍可被识别。
        let last = last_err.unwrap_or_else(|| {
            ModelError::ApiError(format!("提供商 {} 无可用 API Key", self.name))
        });
        Err(ModelError::ApiError(format!(
            "{}（已在 {} 把 API Key 间轮换 {} 次均失败）",
            last,
            self.members.len(),
            plan.len()
        )))
    }
}

/// key 的可读标签（**绝不**包含 key 内容，日志与错误文案都用它）。
fn key_label(index: usize) -> String {
    format!("API Key #{}", index + 1)
}

#[async_trait]
impl ModelProvider for MultiKeyProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.with_rotation(request, |member, request| async move {
            member.chat(request).await
        })
        .await
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.with_rotation(request, |member, request| async move {
            member.chat_stream(request).await
        })
        .await
    }

    fn provider_type(&self) -> crate::ProviderType {
        self.members[0].provider_type()
    }

    fn supports_reasoning_effort(&self) -> bool {
        self.members[0].supports_reasoning_effort()
    }

    /// 强制工具选择能力跟着成员 provider 走：多 key 只是同一端点的轮换，
    /// 不改变 wire 协议。默认实现 false 会让包装后的 DeepSeek 丢失该能力。
    fn supports_forced_tool_choice(&self) -> bool {
        self.members[0].supports_forced_tool_choice()
    }

    fn config(&self) -> &ProviderConfig {
        &self.display_config
    }

    /// 各 provider 的 TTL 可能不同（Anthropic 会覆盖默认值），跟着成员走。
    fn cache_ttl_secs(&self) -> u64 {
        self.members[0].cache_ttl_secs()
    }

    /// 列模型也用轮换，但只做一轮：目录拉取不在推理热路径上，失败时
    /// 上层会回退到静态 `available_models`。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        let mut last_err: Option<ModelError> = None;
        for index in self.healthy_indices() {
            match self.members[index].list_models().await {
                Ok(models) => {
                    self.note_success(index);
                    return Ok(models);
                }
                Err(e) => {
                    let message = format!("{}", e);
                    if let Some(cooldown) = Self::rotation_cooldown(&message) {
                        self.note_failure(index, cooldown);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ModelError::ApiError(format!("提供商 {} 无可用 API Key", self.name))
        }))
    }

    /// v1.0.588：能力声明与模型列表同源拉取（同样按健康 Key 轮换）。
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        let mut last_err: Option<ModelError> = None;
        for index in self.healthy_indices() {
            match self.members[index].list_models_with_capabilities().await {
                Ok(pair) => {
                    self.note_success(index);
                    return Ok(pair);
                }
                Err(e) => {
                    let message = format!("{}", e);
                    if let Some(cooldown) = Self::rotation_cooldown(&message) {
                        self.note_failure(index, cooldown);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ModelError::ApiError(format!("提供商 {} 无可用 API Key", self.name))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ChatResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 可编程的假成员：按预设脚本返回错误或成功，并记录自己被调用了几次。
    struct ScriptedProvider {
        config: ProviderConfig,
        /// 每次 chat 依次取用；`Some(文本)` = 返回该错误，`None` = 成功。
        outcomes: Mutex<Vec<Option<String>>>,
        calls: Arc<AtomicUsize>,
    }

    impl ScriptedProvider {
        fn new(key: &str, outcomes: Vec<Option<String>>) -> Arc<Self> {
            Arc::new(Self {
                config: ProviderConfig::openai(key),
                outcomes: Mutex::new(outcomes),
                calls: Arc::new(AtomicUsize::new(0)),
            })
        }
    }

    #[async_trait]
    impl ModelProvider for ScriptedProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let next = self
                .outcomes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(n)
                .cloned()
                .flatten();
            match next {
                Some(message) => Err(ModelError::ApiError(message)),
                None => Ok(ChatResponse {
                    capture: Default::default(),
                    id: "faux".to_string(),
                    model: self.config.default_model.clone(),
                    choices: vec![],
                    usage: Default::default(),
                    thinking: None,
                }),
            }
        }

        fn provider_type(&self) -> crate::ProviderType {
            self.config.provider_type.clone()
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    fn request() -> ChatRequest {
        ChatRequest::new("gpt-test", vec![])
    }

    /// 手装实例（绕过 `new()` 里的 create_provider，以便塞进脚本化的成员）。
    fn pool(members: Vec<Arc<dyn ModelProvider>>) -> MultiKeyProvider {
        let display_config = members[0].config().clone();
        MultiKeyProvider {
            name: "demo".to_string(),
            key_state: Arc::new(Mutex::new(vec![KeyState::default(); members.len()])),
            members,
            display_config,
        }
    }

    #[tokio::test]
    async fn rotates_to_next_key_when_first_is_rate_limited() {
        let k1 = ScriptedProvider::new(
            "k1",
            vec![Some("HTTP 429: exceeded your current quota".into())],
        );
        let k2 = ScriptedProvider::new("k2", vec![None]);
        let pool = pool(vec![k1.clone(), k2.clone()]);

        let got = pool.chat(request()).await;

        assert!(got.is_ok(), "第一把 429 后应无缝换第二把: {:?}", got.err());
        assert_eq!(k1.calls.load(Ordering::SeqCst), 1);
        assert_eq!(k2.calls.load(Ordering::SeqCst), 1, "第二把 key 才被用上");
    }

    #[tokio::test]
    async fn gives_up_after_two_passes_and_keeps_status_code_for_failover() {
        // 两把 key 都持续 429 → 4 次尝试后上抛，且文案里 429 仍可被识别，
        // ModelRouter 才会把该提供商标记不可用并切到别的提供商。
        let err = "HTTP 429: too many requests".to_string();
        let k1 = ScriptedProvider::new("k1", (0..4).map(|_| Some(err.clone())).collect());
        let k2 = ScriptedProvider::new("k2", (0..4).map(|_| Some(err.clone())).collect());
        let pool = pool(vec![k1.clone(), k2.clone()]);

        let got = pool.chat(request()).await;
        let message = format!("{}", got.unwrap_err());

        assert_eq!(
            k1.calls.load(Ordering::SeqCst) + k2.calls.load(Ordering::SeqCst),
            KEY_PASSES * 2,
            "来回两轮共 4 次尝试"
        );
        assert!(
            classify_failover_error_message(&message).should_mark_unavailable(),
            "轮换耗尽后的文案仍须触发 provider 级降级，实有: {}",
            message
        );
        assert!(message.contains("API Key"), "文案要说明轮换过几把 key");
    }

    #[tokio::test]
    async fn does_not_rotate_for_context_overflow() {
        // 413/上下文超限换 key 不会变好 —— 必须只打一次，别白烧额度。
        let k1 =
            ScriptedProvider::new("k1", vec![Some("HTTP 413: context length exceeded".into())]);
        let k2 = ScriptedProvider::new("k2", vec![None]);
        let pool = pool(vec![k1.clone(), k2.clone()]);

        let got = pool.chat(request()).await;

        assert!(got.is_err());
        assert_eq!(k1.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            k2.calls.load(Ordering::SeqCst),
            0,
            "不该为了 413 去烧第二把 key"
        );
    }

    #[tokio::test]
    async fn prefers_the_first_key_again_once_it_recovers() {
        // 顺序优先：k1 失败进入冷却 → 本次请求用 k2；k1 冷却期内再次请求仍用 k2。
        let k1 = ScriptedProvider::new("k1", vec![Some("HTTP 429: rate limit".into()), None, None]);
        let k2 = ScriptedProvider::new("k2", vec![None, None]);
        let pool = pool(vec![k1.clone(), k2.clone()]);

        assert!(pool.chat(request()).await.is_ok(), "第一轮 k1 失败 k2 成功");
        assert!(pool.chat(request()).await.is_ok());

        assert_eq!(
            k1.calls.load(Ordering::SeqCst),
            1,
            "k1 冷却期内不该被再次撞上"
        );
        assert_eq!(k2.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn members_skip_same_key_rate_limit_retries() {
        // 池内成员必须关掉「429 同 key 退避重试」，否则换 key 前要先等最长 3 分钟。
        let base = ProviderConfig::openai("placeholder");
        let pool = MultiKeyProvider::new("demo", base, &["a".to_string(), "b".to_string()])
            .expect("两把 key 应构造成功");

        assert!(
            !pool.config().retry_on_rate_limit,
            "对外配置应反映成员的真实重试策略"
        );
        assert_eq!(pool.key_count(), 2);
    }

    #[tokio::test]
    async fn refuses_single_key_pool() {
        let base = ProviderConfig::openai("placeholder");
        assert!(MultiKeyProvider::new("demo", base, &["only".to_string()]).is_err());
    }
}
