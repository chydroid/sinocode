// =============================================================================
// SinoCode Models - 模型路由器
// =============================================================================
// 智能模型路由：根据任务复杂度自动选择最优模型。
//
// 路由策略：
//   简单任务 → 快速廉价模型（Haiku / GPT-5-mini）
//   中等任务 → 平衡模型（Sonnet / GPT-5）
//   复杂任务 → 最强模型（Opus / GPT-5.4）
//   探索任务 → 轻量模型（Haiku）
//   用户可手动指定模型，覆盖自动路由
// =============================================================================

use crate::error::{ModelError, ModelResult};
use crate::failover::classify_failover_error_message;
use crate::provider::ModelProvider;
use crate::types::{ChatRequest, ChatResponse, ChatStreamChunk};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// "让AI自行选择" 模型哨兵值
///
/// 当用户在聊天框选择此值时，模型路由将根据任务复杂度自动选择模型。
pub const AUTO_MODEL_SELECT: &str = "__sinocode_auto__";

/// P1-1：动态模型目录缓存 TTL（秒）。
///
/// TTL 内的动态拉取结果直接复用，避免每次打开模型下拉都请求 provider 端点；
/// 用户手动刷新时以 `force_refresh=true` 绕过 TTL。
pub const MODEL_CATALOG_TTL_SECS: u64 = 300;

/// P1-1：单个 provider 的动态模型目录缓存条目
///
/// 仅缓存**成功拉取到的动态列表**；拉取失败不写缓存，下次调用仍会重试。
/// 最终对外返回的是「动态列表 ∪ 静态 config.available_models」并集，并集在
/// 读取时现算（静态配置来自 provider config，不单独缓存）。
#[derive(Debug, Clone)]
struct CachedCatalog {
    /// 拉取成功的时刻
    fetched_at: Instant,
    /// provider 端点返回的动态模型目录
    dynamic_models: Vec<String>,
    /// v1.0.588：动态目录里声明支持推理（reasoning）的模型名。
    ///
    /// 与 static `model_catalog` 取并集后供 `provider_supports_reasoning` 查询，
    /// 让"网关声明支持但静态目录未登记"的模型也能收到 `reasoning_effort`。
    reasoning_models: Vec<String>,
}

impl CachedCatalog {
    fn new(dynamic_models: Vec<String>, reasoning_models: Vec<String>) -> Self {
        Self {
            fetched_at: Instant::now(),
            dynamic_models,
            reasoning_models,
        }
    }
}

/// 判断错误是否为"模型不被提供商支持"类错误
///
/// 配置污染可能把模型加入不支持它的提供商列表（如 minimax-m2.5 混入 mimo 的
/// available_models），此时 API 返回 "Unsupported model" / "model_not_found"。
/// 此类确定性错误应尝试下一个声明支持该模型的提供商，而不是直接失败
/// （HashMap 遍历顺序不定，污染会导致同模型随机路由到错误提供商）。
fn is_model_unsupported_error(err_msg: &str) -> bool {
    let msg = err_msg.to_lowercase();
    msg.contains("unsupported model")
        || msg.contains("model_not_found")
        || msg.contains("model not found")
        || msg.contains("model not exist")
        || msg.contains("no such model")
}

// =============================================================================
// 任务复杂度级别
// =============================================================================

/// 任务复杂度级别
///
/// 用于模型路由决策。根据用户输入的特征自动判断任务复杂度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaskComplexity {
    /// 简单任务：代码补全、语法检查、单行修改
    Simple,
    /// 中等任务：代码重构、Bug修复、单文件修改
    Medium,
    /// 复杂任务：架构设计、大型重构、跨模块改动
    Complex,
    /// 探索任务：文件搜索、代码分析、信息收集
    Exploration,
}

impl TaskComplexity {
    /// 根据用户输入的内容自动判断任务复杂度
    ///
    /// 判断规则：
    /// - 包含"架构"、"设计"、"重构"等关键词 → Complex
    /// - 包含"搜索"、"查找"、"分析"、"探索"等关键词 → Exploration
    /// - 短消息 (< 50 字符) → Simple
    /// - 默认 → Medium
    pub fn from_user_input(input: &str) -> Self {
        let input_lower = input.to_lowercase();

        // 复杂任务关键词
        let complex_keywords = [
            "架构",
            "设计",
            "重构",
            "重写",
            "迁移",
            "architecture",
            "design",
            "refactor",
            "rewrite",
            "migrate",
            "overhaul",
        ];
        if complex_keywords.iter().any(|k| input_lower.contains(k)) {
            return Self::Complex;
        }

        // 探索任务关键词
        let exploration_keywords = [
            "搜索", "查找", "探索", "分析", "查看", "检查", "search", "find", "explore", "analyze",
            "check", "look",
        ];
        if exploration_keywords.iter().any(|k| input_lower.contains(k)) {
            return Self::Exploration;
        }

        // 简单任务：短消息（中文信息密度高，阈值适当降低）
        if input.chars().count() < 20 {
            return Self::Simple;
        }

        // 默认中等
        Self::Medium
    }
}

// =============================================================================
// 路由配置
// =============================================================================

/// 模型路由配置
#[derive(Debug, Clone, Default)]
pub struct RouterConfig {
    /// 简单任务使用的模型
    pub simple_model: String,
    /// 中等任务使用的模型
    pub medium_model: String,
    /// 复杂任务使用的模型
    pub complex_model: String,
    /// 探索任务使用的模型
    pub exploration_model: String,
    /// 用户手动指定的模型（覆盖自动路由）
    pub user_override: Option<String>,
    /// "让AI自行选择"模式的模型顺序列表：从上到下依次尝试，前一个不可用就换下一个
    pub auto_select_models: Vec<String>,
    /// "让AI自行选择"模式的兜底模型：列表内所有模型都不可用时使用
    pub auto_fallback_model: String,
}

impl RouterConfig {
    /// 创建适用于 Anthropic 模型的配置
    pub fn anthropic() -> Self {
        Self {
            simple_model: "claude-haiku-4-20250514".to_string(),
            medium_model: "claude-sonnet-4-20250514".to_string(),
            complex_model: "claude-opus-4-20250514".to_string(),
            exploration_model: "claude-haiku-4-20250514".to_string(),
            user_override: None,
            auto_select_models: vec![
                "claude-haiku-4-20250514".to_string(),
                "claude-sonnet-4-20250514".to_string(),
                "claude-opus-4-20250514".to_string(),
            ],
            auto_fallback_model: String::new(),
        }
    }
}

// =============================================================================
// 模型路由器
// =============================================================================

/// 模型路由信息（用于追踪 fallback 决策）
#[derive(Debug, Clone, Default)]
pub struct RouteInfo {
    /// 是否发生了模型回退
    pub fallback_occurred: bool,
    /// 原始请求的模型
    pub original_model: String,
    /// 实际使用的模型
    pub actual_model: String,
    /// 回退原因描述
    pub fallback_reason: String,
    /// 原始提供商（未知时为 None，例如用户所选模型一开始就不在任何提供商列表中）
    pub from_provider: Option<String>,
    /// 实际使用的提供商
    pub to_provider: Option<String>,
}

/// 模型路由器
///
/// 管理多个模型提供商，根据任务复杂度自动选择最优模型。
///
/// # 使用示例
///
/// ```ignore
/// let mut router = ModelRouter::new();
/// router.add_provider("openai", openai_provider).await?;
/// router.add_provider("anthropic", anthropic_provider).await?;
///
/// // 自动路由
/// let (provider_name, model) = router.route("重构用户认证模块")?;
/// ```
pub struct ModelRouter {
    /// 已注册的提供商（名称 → 提供商）
    providers: HashMap<String, Arc<dyn ModelProvider>>,

    /// 默认提供商名称
    default_provider: Option<String>,

    /// 路由配置
    config: RouterConfig,

    /// 提供商对应的路由配置
    provider_configs: HashMap<String, RouterConfig>,

    /// 模型回退链（主模型失败时按顺序尝试）
    fallback_models: Vec<String>,

    /// 最近一次路由决策信息（用于通知用户模型切换）
    last_route_info: Mutex<Option<RouteInfo>>,

    /// `config.user_override` 是否来自**用户显式选择**（聊天框/设置页/启动参数）。
    ///
    /// `user_override` 有两个写入方：用户显式选模型，以及
    /// [`Self::try_model_recovery`] 之外的自动恢复（`AgentLoop` 的顺序链切换）。
    /// 后者只是「当前先试哪个模型」的运行期状态，不具备「用户明确要求这个
    /// 提供商」的语义。此前两者共用一个字段，自动恢复因此继承了显式选择的
    /// 两项特权（豁免提供商冷却 + 钉住路由提供商）：恢复候选一旦落在刚超时
    /// 冷却的网关上，冷却被绕过、请求再次打到同一个坏网关，再失败再恢复，
    /// 形成跨轮来回切换（2026-11-30 21:53 会话实证）。
    user_override_is_explicit: bool,

    /// P1-1：各 provider 的动态模型目录缓存（provider 名称 → 缓存条目）
    ///
    /// 用 `Arc<Mutex<..>>` 包裹使 [ModelRouter::clone] 出来的路由器（子代理等）
    /// 共享同一份缓存，避免克隆体各刷各的。
    catalog_cache: Arc<Mutex<HashMap<String, CachedCatalog>>>,

    /// 会话级路由粘性：最近一次自动路由选定的 `(provider, model)`。
    ///
    /// 自动路由（`route_default`）按**每轮用户输入**的复杂度在
    /// simple/medium/complex/exploration 之间选模型。每换一次模型就换一个
    /// provider 缓存命名空间，该轮输入 100% miss——一个「简单→复杂→简单」
    /// 交替的会话命中率可以接近 0。`route_for_session` 在本字段命中时直接沿用，
    /// 只有显式换模型、目标模型不可用/提供商冷却、故障恢复或配置变更才失效。
    sticky_route: Mutex<Option<(String, String)>>,
}

impl Clone for ModelRouter {
    /// 廉价克隆：provider 都是 `Arc<dyn ModelProvider>`（含鉴权/cookie/HTTP 客户端），
    /// 克隆后子代理拿到的 provider 与父会话完全一致（v1.0.325：修复子代理因使用
    /// 启动期默认 provider 而丢鉴权，导致 401 "No cookie auth credentials found"）。
    /// 路由决策为 per-call 状态，克隆体重新开始（last_route_info 置空）。
    fn clone(&self) -> Self {
        let mut cloned = Self::new();
        for (name, provider) in &self.providers {
            cloned.add_provider(
                name.clone(),
                provider.clone(),
                self.provider_configs.get(name).cloned(),
            );
        }
        if let Some(default) = &self.default_provider {
            cloned.set_default_provider(default.clone());
        }
        cloned.set_router_config(self.config.clone());
        cloned.set_fallback_models(self.fallback_models.clone());
        // set_router_config 会按 `config.user_override` 是否具体模型推断「显式」，
        // 无法区分自动恢复写入的值；这里显式复制原始语义。
        cloned.user_override_is_explicit = self.user_override_is_explicit;
        // P1-1：克隆体共享动态目录缓存（同 providers、同鉴权，缓存可安全复用）
        cloned.catalog_cache = self.catalog_cache.clone();
        // 路由粘性是**会话级**状态：克隆体（子代理/不同会话）从空开始，
        // 避免把父会话的模型选择强加到另一条会话上。
        cloned
    }
}

impl ModelRouter {
    /// 创建新的模型路由器
    pub fn new() -> Self {
        Self {
            providers: HashMap::new(),
            default_provider: None,
            config: RouterConfig::default(),
            provider_configs: HashMap::new(),
            fallback_models: Vec::new(),
            last_route_info: Mutex::new(None),
            user_override_is_explicit: false,
            catalog_cache: Arc::new(Mutex::new(HashMap::new())),
            sticky_route: Mutex::new(None),
        }
    }

    /// 会话级路由：自动路由选定后**沿用同一模型**，避免按每轮输入的复杂度来回切。
    ///
    /// 与 [`Self::route`] 的唯一差异就是粘性：`route()` 语义保持不变（每次按当前
    /// 输入重新判断），供需要「每次重新决策」的调用方使用。
    ///
    /// 粘性失效条件（任一满足即重新路由）：
    /// - 用户**显式**换模型（`user_override_is_explicit`）；
    /// - 上次选定的模型无法再解析到提供商（模型被删 / 提供商下线）；
    /// - 该提供商进入冷却（不能为了粘性硬打失败网关）。
    ///
    /// 自动恢复（`set_auto_recovery_override`）与配置变更会主动清除粘性，
    /// 保证故障切换能立刻生效。
    pub fn route_for_session(&self, user_input: &str) -> ModelResult<(String, String)> {
        // 用户显式选择永远优先：换模型必须立刻生效，不能被粘性覆盖。
        if self.user_override_is_explicit {
            self.clear_sticky_route();
            return self.route(user_input);
        }

        let sticky = self
            .sticky_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((provider, model)) = sticky {
            // 粘性命中要求「提供商仍在、仍认领该模型、未冷却」，然后**原样沿用**。
            // 不能再用 `find_provider_for_model_with_policy` 重新排序解析：同一模型
            // 被多个 provider 认领时，冷却状态一变排序结果就漂移，静默换 provider
            // 等于换一个缓存命名空间，粘性就白做了。
            let usable = !crate::provider_health::should_skip_provider(&provider)
                && self.providers.get(&provider).is_some_and(|p| {
                    p.is_model_available(&model) || self.is_model_known_for(&provider, &model)
                });
            if usable {
                // 命中粘性也要清掉上一轮的回退提示，避免上层读到陈旧 route_info
                *self
                    .last_route_info
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                return Ok((provider, model));
            }
            self.clear_sticky_route();
        }

        let routed = self.route(user_input)?;
        self.set_sticky_route(&routed);
        Ok(routed)
    }

    /// 清除会话级路由粘性（用户换模型 / 故障恢复 / 配置变更时调用）。
    pub fn clear_sticky_route(&self) {
        *self.sticky_route.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn set_sticky_route(&self, route: &(String, String)) {
        *self.sticky_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route.clone());
    }

    /// 按请求中指定的模型解析提供商并发起**流式**推理。
    ///
    /// 与 [ModelRouter::chat_with_model] 的提供商解析规则一致（声明该模型的候选 →
    /// 冷却跳过 → 多候选依次尝试 → 默认提供商兜底），区别仅在于调用 `chat_stream`。
    /// 供子代理使用：必须与父代理走完全相同的「模型→提供商（含鉴权）」解析链路，
    /// 同时流式输出可规避非流式请求在长输出时的「响应体读取超时」。
    ///
    /// v1.0.556 起入口先做 [`Self::resolve_direct_call_target`]：本函数拿到的是设置页
    /// 保存的原始值、从来没经过 `route()`，因此必须自己解释 `provider/` 前缀，
    /// 并把解析出的提供商置于候选首位。`chat_with_model` 仍保持 v1.0.536 口径
    /// （它由 `route()` 喂已剥前缀的真名，不做二次解释）。
    pub async fn chat_stream_for_model(
        &self,
        mut request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        // v1.0.556 入口解析：本函数过去按「原始保存值」找候选，并把该值原样放进请求体，
        // 等于绕过了 find_provider_for_model 的第零轮——同一个模型值在父会话（经 route()）
        // 能正确剥前缀路由，在子代理却带着 `provider/` 前缀直达 API（网关实测
        // `magpie/auto/hy4free` → 404、`auto/hy4free` → 200）。
        let explicit_provider =
            self.resolve_direct_call_target(&request.model)
                .map(|(name, wire)| {
                    request.model = wire;
                    name
                });
        let model = request.model.clone();

        // 收集声明支持该模型的提供商，跳过冷却中的
        let mut candidates: Vec<(&String, &Arc<dyn ModelProvider>)> = self
            .providers
            .iter()
            .filter(|(name, p)| self.provider_claims_model(name, p, model.as_str()))
            .collect();
        // 先按「分层优先级 → 名称」排序再前置显式提供商：`providers` 是 HashMap，
        // 随机遍历顺序会让「多个提供商认领同一裸模型」的故障转移链跨进程/跨实例
        // 漂移（不同网关的 prompt cache 命名空间彼此独立，每次改派都要冷启动）。
        // 分层必须与 `route()` 相同，否则 route() 报 A、请求实际落到 B。
        self.sort_claiming_candidates(&mut candidates, model.as_str());
        // 显式前缀指向的提供商置于候选首位（同 find_provider_for_model 第零轮的
        // 「显式意图优先」）；其余认领裸名的提供商仍留在链里做故障转移。
        if let Some(name) = explicit_provider.as_deref() {
            if let Some(idx) = candidates.iter().position(|(n, _)| n.as_str() == name) {
                if idx > 0 {
                    // rotate 而不是 swap：把显式提供商提到首位的同时，保持其余
                    // 候选原有的「分层 → 名称」顺序，故障转移链才不会被打乱。
                    candidates[..=idx].rotate_right(1);
                }
            }
        }
        let first_candidate = candidates.first().map(|(name, _)| (*name).clone());

        let mut last_err: Option<ModelError> = None;
        for (name, provider) in &candidates {
            // 显式 `provider/model` 指向的提供商即使处于冷却期也必须真触达：
            // 子代理与父会话同口径，不能把用户的明确选择静默换成别的网关。
            let pinned = explicit_provider.as_deref() == Some(name.as_str());
            if !pinned && crate::provider_health::should_skip_provider(name) {
                tracing::info!("流式推理跳过冷却中的提供商 {}", name);
                continue;
            }
            match provider.chat_stream(request.clone()).await {
                Ok(stream) => {
                    if let Some(first) = first_candidate.as_deref() {
                        if first != name.as_str() {
                            self.record_provider_switch(first, name, &model);
                        }
                    }
                    return Ok(stream);
                }
                Err(e) => {
                    let err_msg = format!("{}", e);
                    // v1.0.347：用 classify_failover_error_message 统一判断故障转移策略
                    // 之前只处理了 is_model_unsupported_error，401/403/429 直接传播错误
                    let decision = classify_failover_error_message(&err_msg);
                    if decision.should_mark_unavailable() {
                        // 401/403/429 等确定性故障：立即触发冷却（连记 3 次失败跳过阈值）
                        crate::provider_health::record_failure(name);
                        crate::provider_health::record_failure(name);
                        crate::provider_health::record_failure(name);
                        tracing::warn!(
                            "提供商 {} 因 {} 立即标记冷却，流式尝试下一个候选",
                            name,
                            err_msg
                        );
                    } else if decision.should_switch_provider() {
                        crate::provider_health::record_failure(name);
                        tracing::warn!(
                            "提供商 {} 拒绝模型 {}（{}），流式尝试下一个候选",
                            name,
                            model,
                            err_msg
                        );
                    } else {
                        crate::provider_health::record_failure(name);
                        // 瞬时传输错误 / 未知错误：不切换，直接返回让上层重试
                        return Err(e);
                    }
                    last_err = Some(e);
                    continue;
                }
            }
        }

        // 无候选或全部拒绝 → 多 provider 兜底链：遍历所有 provider 的 default_model，只要有一个不冷却就用。
        tracing::warn!(
            "模型 {} 无可用候选，default_provider={:?} 也不可用/冷却，尝试遍历全部 provider",
            model,
            self.default_provider
        );
        let mut all_providers: Vec<(&String, &Arc<dyn ModelProvider>)> =
            self.providers.iter().collect();
        all_providers.sort_by(|a, b| a.0.cmp(b.0));
        for (name, provider) in all_providers {
            if crate::provider_health::should_skip_provider(name) {
                continue;
            }
            // v1.0.557：default_model 可能是存量双前缀坏数据（magpie/magpie/…），
            // 原样发 API 会让 wire 名在坏值与剥好前缀的选定名之间横跳，先归一。
            let fallback_model = self.normalize_provider_default_model(name, provider.as_ref());
            if fallback_model.is_empty() {
                continue;
            }
            let mut fallback_request = request.clone();
            fallback_request.model = fallback_model.clone();
            tracing::info!(
                "模型 {} 无可用候选，流式回退到提供商 {} 的默认模型 {}",
                model,
                name,
                fallback_model
            );
            match provider.chat_stream(fallback_request).await {
                Ok(stream) => {
                    if fallback_model != model {
                        self.set_last_route_info(RouteInfo {
                            fallback_occurred: true,
                            original_model: model.clone(),
                            actual_model: fallback_model.clone(),
                            fallback_reason: format!(
                                "模型「{}」无可用提供商，已改用提供商 {} 的「{}」",
                                model, name, fallback_model
                            ),
                            from_provider: first_candidate.clone(),
                            to_provider: Some(name.clone()),
                        });
                    }
                    return Ok(stream);
                }
                Err(e) => {
                    tracing::warn!("提供商 {} 兜底模型 {} 也失败: {}", name, fallback_model, e);
                    continue;
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            crate::error::ModelError::ApiError(format!("未找到支持模型 {} 的可用提供商", model))
        }))
    }

    /// 获取最近一次路由决策信息
    pub fn get_last_route_info(&self) -> Option<RouteInfo> {
        self.last_route_info.lock().unwrap().clone()
    }

    /// 清除最近一次路由决策信息
    pub fn clear_last_route_info(&self) {
        *self.last_route_info.lock().unwrap() = None;
    }

    /// 按请求中指定的模型解析提供商并发起**非流式**推理。
    ///
    /// 与 [ModelRouter::chat_stream_for_model] 相同的提供商解析/兜底规则，
    /// 供不支持流式的 provider 作为回退路径使用。
    pub async fn chat_for_model(&self, mut request: ChatRequest) -> ModelResult<ChatResponse> {
        // 入口解析与 chat_stream_for_model 同口径：provider 不支持流式而回退到这里时，
        // 带 `provider/` 前缀的保存值同样必须剥掉，否则非流式路径仍是硬 404。
        // chat_with_model 自身保持 v1.0.536 口径（它拿到的是已剥前缀的真名，不再二次解释）。
        if let Some((provider, wire)) = self.resolve_direct_call_target(&request.model) {
            request.model = wire;
            if crate::provider_health::should_skip_provider(&provider) {
                // 显式模型 + 提供商冷却：钉住所选提供商，不静默换模型。
                return self.chat_with_routed_provider(&provider, request).await;
            }
        }
        self.chat_with_model(request).await
    }

    /// 设置最近一次路由决策信息
    fn set_last_route_info(&self, info: RouteInfo) {
        *self.last_route_info.lock().unwrap() = Some(info);
    }

    /// 记录「同模型、换提供商」的切换。
    ///
    /// 若 route() 已经记录过「换模型」的回退信息，则保留原始模型与原始原因，
    /// 仅追加提供商切换说明，避免覆盖掉更重要的信息。
    fn record_provider_switch(&self, from: &str, to: &str, model: &str) {
        let switch_note = format!("提供商 {} 不可用，已切换到 {}（模型 {}）", from, to, model);
        let info = match self.get_last_route_info() {
            Some(prev) if prev.fallback_occurred => RouteInfo {
                fallback_reason: format!("{}；{}", prev.fallback_reason, switch_note),
                actual_model: model.to_string(),
                from_provider: prev
                    .from_provider
                    .clone()
                    .or_else(|| Some(from.to_string())),
                to_provider: Some(to.to_string()),
                ..prev
            },
            _ => RouteInfo {
                fallback_occurred: true,
                original_model: model.to_string(),
                actual_model: model.to_string(),
                fallback_reason: switch_note,
                from_provider: Some(from.to_string()),
                to_provider: Some(to.to_string()),
            },
        };
        self.set_last_route_info(info);
    }

    /// 添加模型提供商
    pub fn add_provider(
        &mut self,
        name: impl Into<String>,
        provider: Arc<dyn ModelProvider>,
        config: Option<RouterConfig>,
    ) {
        let name = name.into();
        if self.default_provider.is_none() {
            self.default_provider = Some(name.clone());
        }
        if let Some(cfg) = config {
            self.provider_configs.insert(name.clone(), cfg);
        }
        self.providers.insert(name, provider);
    }

    /// 设置默认提供商
    pub fn set_default_provider(&mut self, name: impl Into<String>) {
        self.default_provider = Some(name.into());
    }

    /// 获取默认提供商
    pub fn default_provider_name(&self) -> Option<&str> {
        self.default_provider.as_deref()
    }

    /// 获取提供商数量
    pub fn provider_count(&self) -> usize {
        self.providers.len()
    }

    /// 路由器内是否有任一提供商声明支持该模型（v1.0.325：供子代理选模型时
    /// 做可用性校验，避免再用启动期固定 provider 的模型列表误判而调包模型名）
    pub fn is_model_available(&self, model: &str) -> bool {
        self.providers.values().any(|p| p.is_model_available(model))
    }

    /// 默认提供商的默认模型名（找不到默认提供商时返回 None）
    pub fn default_model(&self) -> Option<String> {
        self.default_provider
            .as_ref()
            .and_then(|name| self.providers.get(name))
            .map(|p| p.config().default_model.clone())
    }

    /// 用户手动指定模型（覆盖自动路由）
    pub fn set_user_override(&mut self, model: Option<String>) {
        self.config.user_override = model;
        self.user_override_is_explicit = true;
        // 换模型必须立刻生效，粘性不得把旧模型钉回去
        self.clear_sticky_route();
    }

    /// 写入**自动恢复**的模型覆盖（顺序链在失败后切换候选）。
    ///
    /// 与 [`Self::set_user_override`] 的唯一区别是不授予「用户显式选择」的
    /// 特权：该模型仍受提供商级冷却约束，选路结果也不会被钉住。自动恢复本来
    /// 就是「这个模型不行，换下一个试试」，若继承显式语义就会绕过冷却、把请求
    /// 重新打回刚失败的网关，与恢复目的相反。
    pub fn set_auto_recovery_override(&mut self, model: Option<String>) {
        self.config.user_override = model;
        self.user_override_is_explicit = false;
        // 故障恢复的核心诉求就是「换一个试试」：粘性若把旧模型钉住，
        // 恢复会被下一轮 route_for_session 静默撤销。
        self.clear_sticky_route();
    }

    /// 还原一次「临时覆盖」之前保存的 override，**连同其显式语义**一起还原。
    ///
    /// `/agent` 单次调用与自定义命令会临时把 override 换成命令自带的模型，
    /// 执行完再还原。旧实现用 [`Self::set_user_override`] 还原，会把「自动恢复
    /// 写入的模型」重新标记成用户显式选择——此后该模型豁免提供商冷却、并被钉住
    /// 提供商，等于用一次命令调用悄悄撤销了自动恢复的健康约束（2026-11-30
    /// 21:53 会话里「换模型也无效、每轮来回切」的同类路径）。
    ///
    /// `explicit` 必须取自保存时的 [`Self::user_override_is_explicit`]。
    pub fn restore_user_override(&mut self, model: Option<String>, explicit: bool) {
        self.config.user_override = model;
        self.user_override_is_explicit = explicit;
        // 还原后重新按当前选择决策，不沿用旧粘性
        self.clear_sticky_route();
    }

    /// 获取当前的用户模型覆盖设置
    pub fn user_override(&self) -> Option<String> {
        self.config.user_override.clone()
    }

    /// 当前 `user_override` 是否代表**用户显式选择**（而非自动恢复写入）。
    ///
    /// 供上层诊断/提示使用：自动恢复的模型不享受「豁免提供商冷却 + 钉住提供
    /// 商」两项特权。
    pub fn user_override_is_explicit(&self) -> bool {
        self.user_override_is_explicit
    }

    /// 设置模型回退链（主模型失败时按顺序尝试）
    pub fn set_fallback_models(&mut self, models: Vec<String>) {
        self.fallback_models = models;
    }

    /// 设置路由配置（覆盖默认的 RouterConfig）
    ///
    /// 用于根据已注册提供商的实际可用模型设置路由策略，
    /// 避免使用 RouterConfig::default() 中硬编码的模型名。
    pub fn set_router_config(&mut self, config: RouterConfig) {
        // 保留现有的 user_override（如果已设置）
        let existing_override = self.config.user_override.take();
        let existing_explicit = self.user_override_is_explicit;
        self.config = config;
        if existing_override.is_some() {
            self.config.user_override = existing_override;
            self.user_override_is_explicit = existing_explicit;
        } else {
            // 新配置自带的 user_override（配置文件里的选择）按显式选择处理。
            self.user_override_is_explicit = self.config.user_override.is_some();
        }
        // 配置变更可能改了 simple/medium/complex 指向，旧粘性不再可信
        self.clear_sticky_route();
    }

    /// 获取路由配置的引用（用于在 send_message 中复制到 cloned_router）
    pub fn router_config(&self) -> &RouterConfig {
        &self.config
    }

    /// 获取回退模型链
    pub fn fallback_models(&self) -> &[String] {
        &self.fallback_models
    }

    /// 提供商是否声明支持该模型（静态 `available_models` ∪ 动态目录缓存）。
    ///
    /// 模型下拉框会展示动态目录刷新出来的模型，路由必须同样认它们，
    /// 否则用户选中动态模型后会被静默替换成自动路由的结果。
    fn provider_claims_model(
        &self,
        name: &str,
        provider: &std::sync::Arc<dyn ModelProvider>,
        model: &str,
    ) -> bool {
        provider.is_model_available(model) || self.is_model_known_for(name, model)
    }

    /// 候选提供商的**分层优先级**：显式登记(0) → 动态目录(1) → 来者不拒(2)。
    ///
    /// `route()` 用这套分层挑选承接模型的首选提供商；`chat_with_model` /
    /// `chat_stream_with_model_fallback` 是同一轮的**第二次**选路，必须用完全
    /// 相同的规则，否则两处会各自挑到不同网关：route() 报 A、请求实际落到 B，
    /// 上层再按 B 的响应改「当前模型」，下一轮又从 A 开始——表现就是模型在
    /// 两个网关之间每轮来回切换（2026-11-30 21:53 会话的另一条同源路径）。
    fn claim_tier(&self, name: &str, provider: &dyn ModelProvider, model: &str) -> u8 {
        if provider.is_model_available(model) {
            let cfg = provider.config();
            // 目录为空且默认模型不是它 = 「来者不拒」，优先级最低：
            // 否则一个不填目录的聚合网关会劫持任意模型。
            if cfg.available_models.is_empty() && cfg.default_model != model {
                2
            } else {
                0
            }
        } else if self.is_model_known_for(name, model) {
            // 静态不可用但动态目录命中 = 仅由 /v1/models 声明
            1
        } else {
            // 调用方已用 provider_claims_model 过滤；走到这里说明不认领，
            // 排到最后，避免被误当成首选。
            u8::MAX
        }
    }

    /// 按「分层优先级 → 提供商名」排序候选，供所有选路入口共用。
    ///
    /// `providers` 是 HashMap，遍历顺序由 RandomState 决定，跨进程/跨实例都不同；
    /// 只按名称排序只能保证「同一层内」稳定，无法保证「分层」一致——所以排序键
    /// 必须是 `(层, 名称)`。显式 `provider/model` 指向的提供商由调用方再前置。
    fn sort_claiming_candidates(
        &self,
        candidates: &mut Vec<(&String, &Arc<dyn ModelProvider>)>,
        model: &str,
    ) {
        candidates.sort_by(|a, b| {
            self.claim_tier(a.0, a.1.as_ref(), model)
                .cmp(&self.claim_tier(b.0, b.1.as_ref(), model))
                .then_with(|| a.0.cmp(b.0))
        });
    }

    /// 解析模型值里的显式提供商前缀：`provider/model` → `(provider, model)`。
    ///
    /// 在已注册提供商名里取**最长**的 `name/` 前缀（提供商名本身可能含 `/`，
    /// 不能按首个 `/` 切分）。前缀不是已注册提供商（如 openrouter 的
    /// `deepseek/deepseek-chat`）时返回 None，调用方按裸模型名处理。
    /// 聊天框/设置页为区分不同提供商的同名模型，保存值统一带提供商前缀，
    /// 路由、可用性校验、能力查询都经此解析。
    fn explicit_provider_prefix<'a>(&'a self, model: &'a str) -> Option<(&'a str, &'a str)> {
        let mut best: Option<(&'a str, &'a str)> = None;
        for name in self.providers.keys() {
            if name.is_empty() {
                continue;
            }
            let Some(bare) = model.strip_prefix(&format!("{name}/")) else {
                continue;
            };
            if bare.is_empty() {
                continue;
            }
            if best.is_none_or(|(prev, _)| name.len() > prev.len()) {
                best = Some((name.as_str(), bare));
            }
        }
        best
    }

    /// 查找支持指定模型的提供商
    ///
    /// 优先返回非冷却期的提供商。多个 provider 同时认领同一模型时，结果
    /// **必须是确定性的**（显式登记 > 动态目录 > 来者不拒，同层按名称排序）：
    /// `providers` 是 HashMap，随机顺序会让同会话请求在两次启动间落到不同
    /// 网关，而不同网关的 prompt cache 命名空间彼此独立 → 整段缓存反复重建。
    ///
    /// 设置页的自动选择链/兜底下拉为区分不同提供商的同名模型，保存值形如
    /// `provider/model`。前两轮按完整字符串匹配（兼容裸模型名与 magpie 这类
    /// 目录本身带前缀的模型）；全串无人认领时，第三轮在已注册提供商名中找
    /// 最长的 `name/` 前缀精确路由（提供商名本身可能含 `/`，不能按首个 `/`
    /// 切分），请求模型名剥掉该前缀。前缀不是已注册提供商（如 openrouter 的
    /// `deepseek/deepseek-chat`）或该提供商未声明此模型时，仍按不可用处理，
    /// 交由调用方走后续候选。
    fn find_provider_for_model(
        &self,
        model: &str,
    ) -> Result<(String, String), crate::error::ModelError> {
        self.find_provider_for_model_with_policy(model, false)
    }

    /// 查找支持指定模型的提供商，并显式控制是否允许命中冷却期的提供商。
    ///
    /// `allow_cooling_provider` 只用于**用户显式选择**的模型：提供商级冷却
    /// 是自动选路的健康门控，不能反过来否定用户明确指定的模型。否则冷却期间
    /// 同提供商的任何模型都会被判成「不在任何已注册提供商的可用模型列表中」，
    /// 用户改选同组另一个模型也无效，随后每轮自动路由按冷却状态来回换候选
    /// （2026-11-30 会话实测：magpie 冷却后 `magpie/auto/hy4flash` 每轮报
    /// 「当前不可用」，实际却在 auto/hy4flash 与 OpenRouter 之间反复切换）。
    ///
    /// 自动选择链 / 默认路由仍走 [`Self::find_provider_for_model`]（false），
    /// 保持「冷却期跳过该提供商、换下一个候选」的原有语义。
    fn find_provider_for_model_with_policy(
        &self,
        model: &str,
        allow_cooling_provider: bool,
    ) -> Result<(String, String), crate::error::ModelError> {
        // 第零轮（v1.0.536）：显式 `provider/model` 前缀优先——与 chat_with_model
        // 同口径。设置页/顺序链的带前缀模型名是用户的显式意图（AGNES 提供商的
        // agnes-3.0-flash），必须优先于「整串被别的提供商认领」的污染口径，否则
        // AgentLoop 绑定的提供商与 chat 实际路由的提供商分叉。前缀提供商在冷却
        // 期时仅自动选路跳过；用户显式选择（allow_cooling_provider）仍在此轮返回。
        if let Some((prefix, bare)) = self.explicit_provider_prefix(model) {
            if let Some(provider) = self.providers.get(prefix) {
                if self.provider_claims_model(prefix, provider, bare)
                    && (allow_cooling_provider
                        || !crate::provider_health::should_skip_provider(prefix))
                {
                    return Ok((prefix.to_string(), bare.to_string()));
                }
            }
        }
        // 第一轮：按「显式登记 → 动态目录 → 来者不拒」分层，层内按提供商名排序。
        //
        // 为什么必须排序：`providers` 是 HashMap，遍历顺序由 RandomState 决定，
        // 跨进程/跨 Router 实例都不同。同一模型被多个 provider 认领时（配置污染、
        // Magpie 等聚合网关与直连 provider 共用模型名），随机顺序会让同一会话的
        // 请求在两次启动间落到不同网关 —— **不同网关的 prompt cache 命名空间
        // 彼此独立**，每次切换都要整段冷启动（2026-11-16 缓存命中率审计）。
        // 分层则保证「用户显式把模型登记进 available_models 的 provider」优先于
        // 「available_models 为空、来者不拒」的 provider，避免后者劫持任意模型。
        let mut listed: Vec<&String> = Vec::new();
        let mut dynamic_only: Vec<&String> = Vec::new();
        let mut accept_all: Vec<&String> = Vec::new();
        for (name, provider) in &self.providers {
            if crate::provider_health::should_skip_provider(name) {
                continue;
            }
            if provider.is_model_available(model) {
                let cfg = provider.config();
                if cfg.available_models.is_empty() && cfg.default_model != model {
                    accept_all.push(name);
                } else {
                    listed.push(name);
                }
            } else if self.is_model_known_for(name, model) {
                // is_model_available 为 false 还能命中 = 仅动态目录（/v1/models）认领
                dynamic_only.push(name);
            }
        }
        for mut bucket in [listed, dynamic_only, accept_all] {
            bucket.sort();
            if let Some(name) = bucket.first() {
                return Ok(((*name).clone(), model.to_string()));
            }
        }
        // 第二轮：所有支持该模型的 provider 都在冷却期，降级返回按名称排序的第一个
        // （同样排序，保证降级路径也不会因 HashMap 顺序漂移）。
        let mut cooling: Vec<&String> = self
            .providers
            .iter()
            .filter(|(n, p)| self.provider_claims_model(n, p, model))
            .map(|(n, _)| n)
            .collect();
        cooling.sort();
        if let Some(name) = cooling.first() {
            if !allow_cooling_provider {
                // 自动选路**不能**降级使用冷却中的提供商：chat_with_model 会按
                // 健康门控跳过它、改由默认提供商兜底，于是 route() 报 A、实际
                // 请求落到 B，每轮都触发一次「模型已切换」；冷却到期后又切回 A。
                // 这里如实报「冷却中」，让顺序链换下一个候选（2026-11-30
                // 21:55–22:08 会话里 magpie 与 OpenRouter 的来回跳即此路径）。
                let remaining = crate::provider_health::cooldown_remaining(name)
                    .map(|d| format!("，剩余 {} 秒", d.as_secs()))
                    .unwrap_or_default();
                return Err(crate::error::ModelError::ApiError(format!(
                    "模型 '{}' 的提供商 '{}' 处于冷却期{}",
                    model, name, remaining
                )));
            }
            tracing::warn!(
                "所有支持模型 '{}' 的 provider 都在冷却期，降级使用 {}",
                model,
                name
            );
            // 降级路径同样不能把 `provider/model` 整串当真名发 API：显式前缀
            // 归属的提供商认领裸名时，wire 必须是裸名（2026-11-30 会话里
            // `magpie/auto/hy4flash` 冷却降级后被原样发出 → 404，下一轮归一
            // 又变回裸名，制造一次真实「模型已切换」）。
            if let Some((prefix, bare)) = self.explicit_provider_prefix(model) {
                if let Some(provider) = self.providers.get(prefix) {
                    if self.provider_claims_model(prefix, provider, bare) {
                        return Ok((prefix.to_string(), bare.to_string()));
                    }
                }
            }
            return Ok(((*name).clone(), model.to_string()));
        }
        // 第三轮：显式 `provider/model` 形式按前缀精确路由（同轮 1 口径：
        // 提供商在冷却期视为本轮不可用，由顺序链换下一个候选）。
        if let Some((prefix, bare_model)) = self.explicit_provider_prefix(model) {
            let provider = &self.providers[prefix];
            if self.provider_claims_model(prefix, provider, bare_model) {
                if crate::provider_health::should_skip_provider(prefix) {
                    if allow_cooling_provider {
                        tracing::info!(
                            "显式指定提供商 '{}' 的模型 '{}' 处于冷却期，按用户选择继续使用",
                            prefix,
                            bare_model
                        );
                        return Ok((prefix.to_string(), bare_model.to_string()));
                    }
                    tracing::warn!(
                        "显式指定提供商 '{}' 的模型 '{}' 处于冷却期，视为本轮不可用",
                        prefix,
                        bare_model
                    );
                } else {
                    return Ok((prefix.to_string(), bare_model.to_string()));
                }
            }
        }
        // 第四轮（v1.0.557）：存量坏数据自愈——历史版本写进配置的「provider/
        // 限定值再包一层提供商前缀」（如 magpie/magpie/auto/hy4free，目录真名
        // auto/hy4free）整串无人认领，走到这里会被判「不可用」，用户显式选择被
        // 静默调包进自动链/默认兜底。归一到目录真名后按第零轮同口径认领：
        // 优先原前缀归属提供商，其次任意认领者；全部冷却则仍按不可用处理
        //（交由调用方走顺序链换候选，保持冷却语义）。
        let healed = self.normalize_claimed_model(model);
        if healed != model {
            if let Some((prefix, _)) = self.explicit_provider_prefix(model) {
                if let Some(p) = self.providers.get(prefix) {
                    if self.provider_claims_model(prefix, p, &healed)
                        && (allow_cooling_provider
                            || !crate::provider_health::should_skip_provider(prefix))
                    {
                        tracing::warn!(
                            "模型值 '{}' 带冗余提供商前缀，已归一为 '{}'",
                            model,
                            healed
                        );
                        return Ok((prefix.to_string(), healed));
                    }
                }
            }
            // 与第零/一轮同口径：providers 是 HashMap，裸 iter().find() 的顺序
            // 由 RandomState 决定，多个 provider 同时认领 healed 名时会跨进程/跨
            // Router 实例漂移，导致同一坏值路由到不同网关、prompt cache 命名空间
            // 反复冷启动。收集认领者按名称排序后取第一个。
            let mut claimers: Vec<&String> = self
                .providers
                .iter()
                .filter(|(n, p)| {
                    self.provider_claims_model(n, p, &healed)
                        && (allow_cooling_provider
                            || !crate::provider_health::should_skip_provider(n))
                })
                .map(|(n, _)| n)
                .collect();
            claimers.sort();
            if let Some(name) = claimers.first() {
                tracing::warn!("模型值 '{}' 带冗余提供商前缀，已归一为 '{}'", model, healed);
                return Ok(((*name).clone(), healed));
            }
        }
        if let Some((prefix, _)) = self.explicit_provider_prefix(model) {
            if let Some(remaining) = crate::provider_health::cooldown_remaining(prefix) {
                return Err(crate::error::ModelError::ApiError(format!(
                    "模型 '{}' 的提供商 '{}' 处于冷却期（剩余 {} 秒）",
                    model,
                    prefix,
                    remaining.as_secs()
                )));
            }
        }
        Err(crate::error::ModelError::ApiError(format!(
            "模型 '{}' 不在任何已注册提供商的可用模型列表中",
            model
        )))
    }

    /// 「不经 `route()` 的直接调用入口」的前缀解析：返回 `(提供商, 真正发给 API 的名字)`。
    ///
    /// [Self::chat_stream_for_model] / [Self::chat_for_model] 拿到的是设置页/配置里的
    /// 原始保存值（可能带 `provider/` 前缀），从来没经过 [Self::find_provider_for_model]；
    /// 这里复用同一条解析，让子代理与父会话共享「模型 → 提供商（含鉴权）」判定。
    ///
    /// 只在**确实剥掉了已注册提供商自己的前缀**时返回 `Some`：整串认领的形态（人工添加
    /// 的 `magpie/…` 式模型名、openrouter 的 `deepseek/deepseek-chat`）返回 `None` 并原样
    /// 发送，保持 v1.0.536「不做二次前缀解释，否则会被同名提供商劫持」的口径。
    fn resolve_direct_call_target(&self, model: &str) -> Option<(String, String)> {
        // 直连入口拿到的是设置页/子代理的显式模型值，与用户显式选择同口径：
        // 提供商级冷却不能把「这个模型属于谁」改写成不可用。
        let (provider, wire) = self.find_provider_for_model_with_policy(model, true).ok()?;
        (wire != model).then_some((provider, wire))
    }

    /// 直接调用入口实际会发给 API 的模型名，与上面两个入口内部同一判定。
    ///
    /// 供调用方（子代理推理入口）把「展示值/用量账本里的模型名」与真正发出去的名字
    /// 对齐——否则同一个值在请求体里是裸名、在账本里是带前缀的保存值。
    pub fn effective_wire_model(&self, model: &str) -> String {
        self.resolve_direct_call_target(model)
            .map(|(_, wire)| wire)
            .unwrap_or_else(|| model.to_string())
    }

    /// 解析当前应生效的推理提供商（用于绑定 AgentLoop）
    ///
    /// 若用户通过 /model 覆盖了具体模型，则返回提供该模型的提供商；
    /// 否则返回默认提供商。
    ///
    /// 修复 R27-BUG：此前 AgentLoop 始终绑定 `default_provider`，切换模型后
    /// 实际请求仍打到旧提供商（如账号已封禁的 SCNet），而 route_info 却显示新
    /// 提供商，导致用户误以为路由异常且持续收到旧提供商的错误（如 HTTP 431）。
    pub fn resolve_agent_provider_name(&self) -> Option<String> {
        if let Some(user_model) = self.config.user_override.as_deref() {
            if user_model != AUTO_MODEL_SELECT {
                // 与 route() 同口径：只有用户显式选择才豁免冷却；自动恢复写入的
                // override 仍按健康门控解析，否则 AgentLoop 会绑定到冷却中的网关。
                if let Ok((name, _)) = self
                    .find_provider_for_model_with_policy(user_model, self.user_override_is_explicit)
                {
                    tracing::info!(
                        "AgentLoop 绑定提供商: {}（用户覆盖模型 {}）",
                        name,
                        user_model
                    );
                    return Some(name);
                }
            }
        }
        let fallback = self.default_provider_name().map(String::from);
        tracing::info!("AgentLoop 绑定默认提供商: {:?}", fallback);
        fallback
    }

    /// 自动路由
    ///
    /// 支持三种模式：
    /// 1. 用户指定具体模型 → 直接使用（带健康检查）
    /// 2. 用户选择 "让AI自行选择" → 按 `auto_select_models` 顺序依次尝试，
    ///    全部不可用时使用 `auto_fallback_model`，仍未命中再回退默认提供商
    /// 3. 无用户指定 → 使用 RouterConfig 默认配置（按任务复杂度）
    ///
    /// # 参数
    /// - `user_input`: 用户输入（模式 3 下用于判断任务复杂度）
    ///
    /// # 返回
    /// - `(provider_name, model_name)`: 选中的提供商名称和模型名称
    pub fn route(&self, user_input: &str) -> ModelResult<(String, String)> {
        if self.providers.is_empty() {
            return Err(crate::error::ModelError::ApiError(
                "尚未注册任何模型提供商，请先在设置中配置 API Key".to_string(),
            ));
        }

        // 每轮路由重新记录决策，避免上一轮的回退信息误导本轮提示。
        // 推理期间（chat_with_model / route_and_chat_stream）发生的回退会在本轮
        // 结束前写入，供上层补发一次可见提示。
        *self.last_route_info.lock().unwrap() = None;

        // ── 模式 1：用户选择了 "让AI自行选择" ──
        if let Some(ref user_model) = self.config.user_override {
            if user_model == AUTO_MODEL_SELECT {
                return self.route_auto_select(user_input);
            }

            // ── 模式 2：用户指定了具体模型 ──
            // 用户显式选择的模型不受提供商级冷却限制：冷却只应影响自动选路，
            // 不能把「用户选的模型」判成不存在并每轮换候选。
            //
            // 但**自动恢复**写入的 override 不是用户选择（见
            // `user_override_is_explicit`）：它必须照常受冷却约束，否则恢复
            // 候选正好是刚冷却的提供商时会绕过健康门控、再次打到坏网关，
            // 失败后再次恢复，形成跨轮来回切换。
            match self
                .find_provider_for_model_with_policy(user_model, self.user_override_is_explicit)
            {
                Ok(result) => Ok(result),
                Err(err) => {
                    // 用户指定的模型不在任何提供商的可用列表中。
                    // 仍回退到自动路由保证任务能跑，但必须记录回退信息，
                    // 否则上层会把「换成了别的模型」当成正常路由静默执行。
                    tracing::warn!(
                        "用户指定的模型 '{}' 不可用，回退到自动路由: {}",
                        user_model,
                        err
                    );
                    let original_model = user_model.clone();
                    let result = self.route_auto_select(user_input);
                    if let Ok((provider, model)) = &result {
                        self.set_last_route_info(RouteInfo {
                            fallback_occurred: true,
                            original_model: original_model.clone(),
                            actual_model: model.clone(),
                            fallback_reason: format!(
                                "用户所选模型「{}」当前不可用（{}）",
                                original_model, err
                            ),
                            from_provider: None,
                            to_provider: Some(provider.clone()),
                        });
                    }
                    result
                }
            }
        } else {
            // ── 模式 3：无用户指定 → 使用 RouterConfig 默认配置 ──
            self.route_default(user_input)
        }
    }

    /// AI 自动选择模式：按配置的顺序链依次尝试模型
    ///
    /// 规则：
    /// - 从上到下逐个尝试，模型不在任何提供商的可用列表中即视为「不行」，换下一个；
    /// - 列表内全部不可用时使用 `auto_fallback_model` 兜底；
    /// - 兜底模型也不可用时回退到默认提供商的 default_model。
    fn route_auto_select(&self, _user_input: &str) -> ModelResult<(String, String)> {
        // 清除上一次路由信息
        *self.last_route_info.lock().unwrap() = None;

        let mut chain = self.auto_select_candidates();
        if chain.is_empty() {
            // 兼容只填了旧版 simple/complex 的 RouterConfig（配置迁移前的调用方）
            for legacy in [&self.config.simple_model, &self.config.complex_model] {
                let model = legacy.trim();
                if model.is_empty() || model == AUTO_MODEL_SELECT {
                    continue;
                }
                if chain.iter().any(|m| m == model) {
                    continue;
                }
                chain.push(model.to_string());
            }
        }
        if chain.is_empty() {
            tracing::info!("AI 自动选择: 未配置候选模型，回退到默认提供商");
            return self.fallback_to_default_provider(
                TaskComplexity::Medium,
                "(未指定)",
                "(未指定)",
            );
        }

        let fallback = self.config.auto_fallback_model.trim().to_string();
        let fallback_in_list = !fallback.is_empty()
            && self
                .config
                .auto_select_models
                .iter()
                .any(|m| m.trim() == fallback);

        for (idx, model) in chain.iter().enumerate() {
            match self.find_provider_for_model(model) {
                Ok((provider, resolved)) => {
                    let is_fallback =
                        !fallback_in_list && !fallback.is_empty() && model == &fallback;
                    if idx == 0 {
                        tracing::info!("AI 自动选择: 使用顺序链首项模型 '{}'", resolved);
                        self.set_last_route_info(RouteInfo {
                            fallback_occurred: false,
                            original_model: resolved.clone(),
                            actual_model: resolved.clone(),
                            fallback_reason: String::new(),
                            from_provider: None,
                            to_provider: Some(provider.clone()),
                        });
                    } else {
                        let reason = if is_fallback {
                            format!(
                                "自动选择列表中的模型均不可用，已使用兜底模型「{}」",
                                resolved
                            )
                        } else {
                            format!(
                                "自动选择顺序中的前 {} 个模型不可用，已改用「{}」",
                                idx, resolved
                            )
                        };
                        tracing::warn!("AI 自动选择: {}，实际使用 '{}'", reason, resolved);
                        self.set_last_route_info(RouteInfo {
                            fallback_occurred: true,
                            original_model: chain[0].clone(),
                            actual_model: resolved.clone(),
                            fallback_reason: reason,
                            from_provider: None,
                            to_provider: Some(provider.clone()),
                        });
                    }
                    return Ok((provider, resolved));
                }
                Err(err) => {
                    tracing::warn!("AI 自动选择: 模型 '{}' 不可用: {}", model, err);
                }
            }
        }

        // 顺序链全部不可用：回退到默认提供商的 default_model
        let first_model = chain[0].as_str();
        let result = self.fallback_to_default_provider(
            TaskComplexity::Medium,
            first_model,
            chain.last().map(String::as_str).unwrap_or(first_model),
        );
        if let Ok((ref provider, ref model)) = result {
            self.set_last_route_info(RouteInfo {
                fallback_occurred: true,
                original_model: first_model.to_string(),
                actual_model: model.clone(),
                fallback_reason: format!(
                    "自动选择与兜底模型均不可用，回退到默认提供商 {} 的模型 {}",
                    provider, model
                ),
                from_provider: None,
                to_provider: Some(provider.clone()),
            });
        }
        result
    }

    /// "让AI自行选择"模式的候选模型顺序：配置列表 + 兜底模型
    ///
    /// 去空值、去内部哨兵、去重复。路由与运行时模型故障切换共用这一顺序，
    /// 保证「从上到下一个不行了换下一个」在首轮选择和运行中切换时一致。
    pub fn auto_select_candidates(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for model in self
            .config
            .auto_select_models
            .iter()
            .map(|m| m.trim())
            .chain(std::iter::once(self.config.auto_fallback_model.trim()))
        {
            if model.is_empty() || model == AUTO_MODEL_SELECT {
                continue;
            }
            if out.iter().any(|m| m == model) {
                continue;
            }
            out.push(model.to_string());
        }
        out
    }

    /// 回退到默认提供商的 default_model
    fn fallback_to_default_provider(
        &self,
        complexity: TaskComplexity,
        primary_model: &str,
        _fallback_model: &str,
    ) -> ModelResult<(String, String)> {
        let provider_name = self.default_provider.as_ref().ok_or_else(|| {
            crate::error::ModelError::ApiError("没有注册任何模型提供商".to_string())
        })?;

        // v1.0.557：default_model 可能是存量双前缀坏数据（magpie/magpie/…），
        // 原样返回会让 request.model 带坏值发 API，先归一到目录真名。
        let fallback_model = self
            .providers
            .get(provider_name)
            .map(|p| self.normalize_provider_default_model(provider_name, p.as_ref()))
            .unwrap_or_else(|| primary_model.to_string());

        // 降为 debug：自动回退属正常容错，默认不打扰用户；当前使用的模型由
        // 上方 info 级"模型路由: 复杂度/提供商/模型"以及 Agent 的[路由]日志展示。
        tracing::debug!(
            "AI 自动选择最终回退: 复杂度={:?}, 使用默认提供商 {} 的模型 {} (原请求: {})",
            complexity,
            provider_name,
            fallback_model,
            primary_model
        );

        Ok((provider_name.clone(), fallback_model))
    }

    /// 默认路由模式（无用户指定模型时）
    fn route_default(&self, user_input: &str) -> ModelResult<(String, String)> {
        let complexity = TaskComplexity::from_user_input(user_input);

        let target_model = match complexity {
            TaskComplexity::Simple => &self.config.simple_model,
            TaskComplexity::Medium => &self.config.medium_model,
            TaskComplexity::Complex => &self.config.complex_model,
            TaskComplexity::Exploration => &self.config.exploration_model,
        };

        if target_model.is_empty() {
            return self.fallback_to_default_provider(complexity, "(未指定)", "(未指定)");
        }

        match self.find_provider_for_model(target_model) {
            Ok((provider, model)) => {
                tracing::info!(
                    "模型路由: 任务复杂度={:?}, 提供商={}, 模型={}",
                    complexity,
                    provider,
                    model
                );
                Ok((provider, model))
            }
            Err(_) => {
                tracing::warn!("默认路由模型 '{}' 不可用，回退到默认提供商", target_model);
                self.fallback_to_default_provider(complexity, target_model, target_model)
            }
        }
    }

    /// 获取指定提供商的引用
    pub fn get_provider(&self, name: &str) -> Option<&Arc<dyn ModelProvider>> {
        self.providers.get(name)
    }

    /// 列出所有注册的提供商
    pub fn list_providers(&self) -> Vec<&str> {
        self.providers.keys().map(|s| s.as_str()).collect()
    }

    /// 获取指定提供商支持的模型列表
    pub fn list_models(&self, provider_name: &str) -> Option<&[String]> {
        self.providers
            .get(provider_name)
            .map(|p| p.config().available_models.as_slice())
    }

    /// P1-1：合并动态目录与静态配置目录
    ///
    /// 动态端点返回的模型在前，静态 `config.available_models` 中未被动态目录
    /// 覆盖的模型补尾并整体去重。并集语义保证端点偶发漏报（分页/权限）时，
    /// 用户已在配置中声明的模型不会从列表中消失。
    fn merge_catalog(dynamic: Vec<String>, static_models: &[String]) -> Vec<String> {
        let mut merged: Vec<String> = Vec::with_capacity(dynamic.len() + static_models.len());
        for model in dynamic.into_iter().chain(static_models.iter().cloned()) {
            if !merged.contains(&model) {
                merged.push(model);
            }
        }
        merged
    }

    /// P1-1：带 TTL 缓存的动态模型目录（动态 ∪ 静态，并集、去重、动态在前）
    ///
    /// 契约：
    /// - provider 未注册 → 返回 `None`；
    /// - 非强制刷新且缓存未过 TTL → 直接返回缓存并集，**不发起网络请求**；
    /// - 缓存过期或 `force_refresh=true` → 调用 `ModelProvider::list_models()`，
    ///   成功后写入缓存并返回并集；
    /// - provider 不支持动态目录（`UnsupportedFeature`）或请求失败 → 回退静态
    ///   `config().available_models`，**不把错误抛给列表 UI**，失败不写缓存
    ///   （下次调用仍会重试）。
    pub async fn list_models_cached(
        &self,
        provider_name: &str,
        force_refresh: bool,
    ) -> Option<Vec<String>> {
        let provider = self.providers.get(provider_name)?;
        let static_models = provider.config().available_models.clone();

        if !force_refresh {
            // 缓存命中检查：std::Mutex 仅在本块内短暂持有，绝不跨 .await
            let fresh = {
                let cache = self
                    .catalog_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                cache
                    .get(provider_name)
                    .filter(|entry| {
                        entry.fetched_at.elapsed() < Duration::from_secs(MODEL_CATALOG_TTL_SECS)
                    })
                    .map(|entry| Self::merge_catalog(entry.dynamic_models.clone(), &static_models))
            };
            if let Some(models) = fresh {
                return Some(models);
            }
        }

        match provider.list_models_with_capabilities().await {
            Ok((dynamic, reasoning_models)) => {
                let merged = Self::merge_catalog(dynamic.clone(), &static_models);
                {
                    let mut cache = self
                        .catalog_cache
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    cache.insert(
                        provider_name.to_string(),
                        CachedCatalog::new(dynamic, reasoning_models),
                    );
                }
                Some(merged)
            }
            Err(ModelError::UnsupportedFeature(reason)) => {
                tracing::debug!(
                    "provider {} 不支持动态模型目录（{}），使用静态配置列表",
                    provider_name,
                    reason
                );
                Some(static_models)
            }
            Err(err) => {
                tracing::warn!(
                    "动态拉取 provider {} 模型目录失败，回退静态配置列表: {}",
                    provider_name,
                    err
                );
                Some(static_models)
            }
        }
    }

    /// P1-1：刷新单个（或全部）provider 的动态模型目录
    ///
    /// 多个 provider 并发刷新；单个 provider 失败已在
    /// [ModelRouter::list_models_cached] 内隔离为静态回退，不影响其他 provider。
    /// 指定的 provider 未注册时返回空 map。
    pub async fn refresh_catalog(
        &self,
        provider_name: Option<&str>,
        force: bool,
    ) -> HashMap<String, Vec<String>> {
        let names: Vec<String> = match provider_name {
            Some(name) => {
                if self.providers.contains_key(name) {
                    vec![name.to_string()]
                } else {
                    return HashMap::new();
                }
            }
            None => self.providers.keys().cloned().collect(),
        };

        let futures = names.iter().map(|name| async move {
            // list_models_cached 对已注册 provider 恒返回 Some，None 仅在并发
            // 移除 provider 时出现，直接 flatten 丢弃。
            self.list_models_cached(name, force)
                .await
                .map(|models| (name.clone(), models))
        });
        futures::future::join_all(futures)
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    /// P1-1：模型是否为任一已注册 provider 已知
    ///
    /// 判定来源 = 静态 `available_models`/`default_model`（`is_model_available`）
    /// ∪ 动态目录缓存。供模型切换等校验使用，使刷新后新发现的模型可直接切换。
    ///
    /// `provider/model` 形式（聊天框/设置页保存值）按前缀解析到对应提供商后
    /// 用剥前缀的模型名校验——子代理模型校验与运行时故障恢复（`try_model_recovery`）
    /// 都走这里，不认前缀会把用户明确选择的模型静默调包成默认模型。
    pub fn is_model_known(&self, model: &str) -> bool {
        if self
            .providers
            .values()
            .any(|provider| provider.is_model_available(model))
        {
            return true;
        }
        if let Some((prefix, bare_model)) = self.explicit_provider_prefix(model) {
            if let Some(provider) = self.providers.get(prefix) {
                if self.provider_claims_model(prefix, provider, bare_model) {
                    return true;
                }
            }
        }
        let cache_hit = {
            let cache = self
                .catalog_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache
                .values()
                .any(|entry| entry.dynamic_models.iter().any(|m| m == model))
        };
        if cache_hit {
            return true;
        }
        // v1.0.557：存量双前缀坏数据自愈——剥到目录真名再认领一次，否则
        // 子代理模型校验与运行时故障恢复会把用户实际在用的模型判成未知。
        let healed = self.normalize_claimed_model(model);
        healed != model && self.is_model_claimed(&healed)
    }

    /// P1-1：指定 provider 是否已知某模型（静态 `default_model`/`available_models`
    /// ∪ 该 provider 的动态目录缓存，纯缓存查询，不发起网络请求）
    pub fn is_model_known_for(&self, provider_name: &str, model: &str) -> bool {
        let Some(provider) = self.providers.get(provider_name) else {
            return false;
        };
        if provider.is_model_available(model) {
            return true;
        }
        let cache = self
            .catalog_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .get(provider_name)
            .is_some_and(|entry| entry.dynamic_models.iter().any(|m| m == model))
    }

    /// v1.0.588：指定 provider 下的模型是否支持推理（reasoning / reasoning_effort）。
    ///
    /// 静态 `model_catalog` 优先（精确/前缀匹配），其次该 provider 的动态目录
    /// 能力声明（`/v1/models` 的 `reasoning` / `supported_parameters`）。两者取并集：
    /// - 静态目录覆盖了主流模型，行为与改造前一致；
    /// - 聚合网关新增的模型（如 magpie 的 `raccoon/sn-qwen4-max-p`）即使未进静态
    ///   目录，只要网关声明支持推理也能被识别，从而让 core 发送 `reasoning_effort`。
    ///
    /// 纯缓存查询，不发起网络请求：动态能力在 UI 拉取模型目录 / `refresh_catalog`
    /// 时写入缓存（TTL [`MODEL_CATALOG_TTL_SECS`]），缓存未命中时退化为静态口径。
    pub fn provider_supports_reasoning(&self, provider_name: &str, model: &str) -> bool {
        if crate::model_catalog::supports_reasoning(model) {
            return true;
        }
        // model 可能带 `provider/` 前缀（保存值），缓存里是网关裸名 → 剥掉该 provider
        // 前缀再比对。不能用 `normalize_claimed_model`：它「认领优先」，而带前缀的
        // 坏值本身可能被 available_models 认领（真实 magpie 配置就是如此）→ 不会剥。
        let bare = self
            .explicit_provider_prefix(model)
            .map(|(_, bare)| bare)
            .unwrap_or(model);
        let cache = self
            .catalog_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = cache.get(provider_name);
        if entry
            .is_some_and(|e| e.fetched_at.elapsed() < Duration::from_secs(MODEL_CATALOG_TTL_SECS))
        {
            entry.is_some_and(|e| e.reasoning_models.iter().any(|m| m == bare || m == model))
        } else {
            false
        }
    }

    /// 路由并执行推理
    ///
    /// 根据用户输入自动选择模型，然后调用对应 provider 的 chat 方法。
    /// 这是 ModelRouter 的核心便捷方法，将路由决策和推理调用合二为一。
    ///
    /// # 参数
    /// - `user_input`: 用户输入，用于判断任务复杂度并选择模型
    /// - `request`: 推理请求（model 字段会被路由结果覆盖）
    ///
    /// # 返回
    /// 模型的推理响应
    pub async fn route_and_chat(
        &self,
        user_input: &str,
        mut request: ChatRequest,
    ) -> ModelResult<ChatResponse> {
        // 会话级粘性：同会话沿用上次模型，避免按本轮输入复杂度来回切换
        // （每切一次换一个缓存命名空间）。显式换模型/冷却/故障恢复仍会立即生效。
        let (provider_name, model_name) = self.route_for_session(user_input)?;

        // 设置请求中的模型为路由选择的模型
        request.model = model_name;

        tracing::info!("路由推理: 提供商={}, 模型={}", provider_name, request.model);

        // 用户显式选定的模型：必须真正送达 route() 解析出的提供商。
        // ① 提供商冷却时不能把明确选择改写成默认提供商/自动链（否则用户看到
        //   「选了 A，实际跑 B」，且改选同组另一模型也无效）；
        // ② 保存值是 `provider/model` 时，同一裸模型可能被多个提供商认领，
        //   chat_with_model 会按 HashMap 顺序重新选，导致显式归属被送进另一个
        //   网关。带前缀的显式选择一律钉住归属。
        if self.should_pin_routed_provider(&provider_name) {
            return self
                .chat_with_routed_provider(&provider_name, request)
                .await;
        }

        // 使用带回退的聊天请求（主模型失败时按回退链尝试）
        self.chat_with_fallback(request).await
    }

    /// 当前是否由用户显式选定了具体模型（而非「让AI自行选择」/未指定）。
    fn has_explicit_user_model(&self) -> bool {
        // 自动恢复写进来的 override 只是运行期「先试这个」，不是用户意图：
        // 若按显式处理，恢复结果会被钉住提供商并绕过冷却，见字段注释。
        self.user_override_is_explicit
            && self
                .config
                .user_override
                .as_deref()
                .is_some_and(|model| model != AUTO_MODEL_SELECT)
    }

    /// 显式选路结果是否必须钉住（不允许 chat_with_model 再按健康状态/哈希顺序改派）。
    fn should_pin_routed_provider(&self, provider_name: &str) -> bool {
        if !self.has_explicit_user_model() {
            return false;
        }
        // `route()` 已经因为「用户所选模型确实不存在」回退到自动链时，本次结果
        // 不是用户的显式选择：继续交给 chat_with_fallback 走完整回退链，保留
        // 原有的容错能力。只钉住「route() 真正解析出用户所选模型」的情形。
        if self
            .get_last_route_info()
            .is_some_and(|info| info.fallback_occurred)
        {
            return false;
        }
        if crate::provider_health::should_skip_provider(provider_name) {
            return true;
        }
        self.config
            .user_override
            .as_deref()
            .is_some_and(|model| self.explicit_provider_prefix(model).is_some())
    }

    /// 直接把请求交给 `route()` 选出的提供商。
    ///
    /// 只用于用户显式选定模型的路径：提供商级冷却是自动选路的健康门控，
    /// 不能把用户的明确选择改写成别的模型或别的网关。失败时如实返回错误，
    /// 由上层决定提示/重试，不做静默替换。
    async fn chat_with_routed_provider(
        &self,
        provider_name: &str,
        request: ChatRequest,
    ) -> ModelResult<ChatResponse> {
        let provider = self.providers.get(provider_name).ok_or_else(|| {
            crate::error::ModelError::ApiError(format!("提供商 {} 未注册", provider_name))
        })?;
        let result = provider.chat(request).await;
        match &result {
            Ok(_) => crate::provider_health::record_success(provider_name),
            Err(e) => {
                let decision = classify_failover_error_message(&format!("{}", e));
                if decision.should_mark_unavailable() {
                    // 与既有确定性故障口径一致：连续记 3 次触发冷却，供自动
                    // 选路避开该提供商；显式选择本身仍不受冷却拦截。
                    crate::provider_health::record_failure(provider_name);
                    crate::provider_health::record_failure(provider_name);
                    crate::provider_health::record_failure(provider_name);
                } else {
                    crate::provider_health::record_failure(provider_name);
                }
            }
        }
        result
    }

    /// 使用指定模型调用推理（查找支持该模型的提供商）
    ///
    /// 优先选择支持该模型的提供商；若没有提供商显式支持，
    /// 回退到默认提供商。
    ///
    /// R17-FIX: 配置污染场景下多个提供商可能同时声明支持同一模型
    /// （HashMap 遍历顺序不定），若先命中的提供商被 API 拒绝
    /// （"Unsupported model"），依次尝试下一个候选提供商。
    ///
    /// v1.0.536：本函数**不做**前缀解释，模型名原样认领、原样发 API——
    /// 用户在设置里人工添加的模型名可能本身就带「提供商样式」前缀
    /// （如 0.5折模型 下的 `magpie/dots3/dots3-note-prev`），那是模型身份
    /// 的一部分，必须完整送达该提供商；在这里再做前缀解释会把请求劫持到
    /// 前缀同名的其他提供商。带前缀口径（`provider/model`）的**解释只发生在
    /// `find_provider_for_model` 的第零轮**：route() 解析时剥掉的仅是归属
    /// 提供商自己的前缀，进入本函数的名字就是该提供商目录里的真名。
    async fn chat_with_model(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let model = request.model.clone();

        // 收集声明支持该模型的提供商（静态列表 ∪ 动态目录）
        // 跳过处于冷却期的提供商
        //
        // 必须按「分层优先级 → 名称」排序：`providers` 是 HashMap，遍历顺序由
        // RandomState 决定。`find_provider_for_model` 已经为此显式分层排序（见其
        // 注释：不同网关的 prompt cache 命名空间彼此独立，跨轮换网关等于每次
        // 冷启动），但本函数是 `route()` 之后的**第二次**选路——多个提供商同时
        // 认领同一裸模型时（聚合网关 + 直连、配置污染），route() 选中的 A 会被
        // 这里改派给 B，请求实际落点与回退提示不一致，且每轮可能不同。排序规则
        // 必须与 `route()` 完全一致（只按名称排会在「来者不拒」与「显式登记」
        // 之间再次分叉），才能保证两次选路落到同一提供商。
        let mut claiming: Vec<(&String, &std::sync::Arc<dyn ModelProvider>)> = self
            .providers
            .iter()
            .filter(|(name, p)| self.provider_claims_model(name.as_str(), p, model.as_str()))
            .collect();
        self.sort_claiming_candidates(&mut claiming, model.as_str());

        // 实际尝试过、但失败/被跳过的提供商。用于在最终改由默认提供商兜底时
        // 记录 from→to，让上层能向用户提示「模型/提供商被替换了」。
        let mut attempted_provider: Option<String> = None;

        if claiming.len() == 1 {
            // 单一候选（常态）：直接移交所有权，零克隆
            let (name, provider) = claiming[0];
            attempted_provider = Some(name.clone());
            if !crate::provider_health::should_skip_provider(name) {
                // v1.0.347：确定性故障需要掉出本分支走到默认提供商兜底，
                // 提前 clone 一份避免 request 被消费后兜底不可用
                let result = provider.chat(request.clone()).await;
                match &result {
                    Ok(_) => {
                        crate::provider_health::record_success(name);
                        return result;
                    }
                    Err(e) => {
                        let err_msg = format!("{}", e);
                        let decision = classify_failover_error_message(&err_msg);
                        if decision.should_mark_unavailable() {
                            // 401/403/429 等确定性故障立即冷却，掉出 if 到默认提供商兜底
                            crate::provider_health::record_failure(name);
                            crate::provider_health::record_failure(name);
                            crate::provider_health::record_failure(name);
                            tracing::warn!(
                                "单一候选 {} 因 {} 立即冷却，尝试默认提供商兜底",
                                name,
                                err_msg
                            );
                        } else {
                            crate::provider_health::record_failure(name);
                            return result;
                        }
                    }
                }
                // 确定性故障已记录冷却，继续往下走到默认提供商兜底
            }
            tracing::info!(
                "跳过冷却中的提供商 {}（模型 {}），回退到默认提供商",
                name,
                model
            );
        } else if claiming.len() > 1 {
            // 多个候选（配置污染或共享模型场景）：
            // 依次尝试，"Unsupported model" 类错误切换下一个候选
            let mut last_result: Option<ModelResult<ChatResponse>> = None;
            // 最近一个失败的候选提供商：成功者不是第一个候选时，据此记录切换来源
            let mut last_failed_provider: Option<String> = None;
            for (name, provider) in &claiming {
                if crate::provider_health::should_skip_provider(name) {
                    tracing::info!(
                        "跳过冷却中的提供商 {}（模型 {}），尝试下一个候选",
                        name,
                        model
                    );
                    last_failed_provider.get_or_insert_with(|| name.to_string());
                    continue;
                }
                // 保留请求副本供后续候选重试
                let result = provider.chat(request.clone()).await;
                match &result {
                    Ok(_) => {
                        crate::provider_health::record_success(name);
                        if let Some(from) = last_failed_provider.as_deref() {
                            if from != name.as_str() {
                                self.set_last_route_info(RouteInfo {
                                    fallback_occurred: true,
                                    original_model: model.clone(),
                                    actual_model: model.clone(),
                                    fallback_reason: format!(
                                        "同一模型「{}」已从提供商 {} 切换到 {}",
                                        model, from, name
                                    ),
                                    from_provider: Some(from.to_string()),
                                    to_provider: Some(name.to_string()),
                                });
                            }
                        }
                        return result;
                    }
                    Err(e) => {
                        let err_msg = format!("{}", e);
                        // v1.0.347：统一用 classify_failover_error_message 判断故障转移
                        let decision = classify_failover_error_message(&err_msg);
                        if decision.should_mark_unavailable() {
                            // 401/403/429 等确定性故障：立即冷却，切下一个候选
                            crate::provider_health::record_failure(name);
                            crate::provider_health::record_failure(name);
                            crate::provider_health::record_failure(name);
                            tracing::warn!(
                                "提供商 {} 因 {} 立即标记冷却，尝试下一个候选提供商",
                                name,
                                err_msg
                            );
                        } else if decision.should_switch_provider() {
                            crate::provider_health::record_failure(name);
                            tracing::warn!(
                                "提供商 {} 声明支持模型 {} 但 API 拒绝（{}），尝试下一个候选提供商",
                                name,
                                model,
                                err_msg
                            );
                        } else {
                            crate::provider_health::record_failure(name);
                            return result;
                        }
                        last_failed_provider = Some(name.to_string());
                        last_result = Some(result);
                        continue;
                    }
                }
            }
            // 所有候选均拒绝该模型 → 返回最后的错误
            if let Some(result) = last_result {
                return result;
            }
            // 全部候选处于冷却期 → 回退到默认提供商
        }

        // 没有找到显式支持该模型的提供商，使用默认提供商
        // R14-FIX-001: 回退时必须同时替换模型名为默认 provider 的 default_model，
        // 否则会将不支持的模型名（如 gpt-5-mini 发给 deepseek）直接传给 API，
        // 导致 HTTP 406 "model_not_found" 错误。
        if let Some(name) = &self.default_provider {
            if let Some(provider) = self.providers.get(name) {
                // 默认提供商也检查健康状态
                if crate::provider_health::should_skip_provider(name) {
                    tracing::warn!("默认提供商 {} 处于冷却期，无法回退", name);
                } else {
                    // v1.0.557：default_model 可能是存量双前缀坏数据（magpie/magpie/…），
                    // 原样发 API 会让 wire 名在坏值与剥好前缀的选定名之间横跳
                    //（实测「模型已切换」提示每轮交替刷屏），先归一到目录真名。
                    let fallback_model =
                        self.normalize_provider_default_model(name, provider.as_ref());
                    let provider_changed = attempted_provider
                        .as_deref()
                        .is_some_and(|p| p != name.as_str());
                    if fallback_model != model {
                        tracing::info!(
                            "模型 '{}' 在 provider '{}' 中不可用，回退到默认模型 '{}'",
                            model,
                            name,
                            fallback_model
                        );
                    }
                    // 换模型或换提供商都是对用户可见的行为变化：记录回退信息，
                    // 由上层（AgentLoop）向用户提示，避免「以为在用所选模型」。
                    if fallback_model != model || provider_changed {
                        let reason = if fallback_model != model {
                            format!(
                                "模型「{}」当前不可用，已改用提供商 {} 的「{}」",
                                model, name, fallback_model
                            )
                        } else {
                            format!(
                                "提供商 {} 不可用，已切换到 {}",
                                attempted_provider.as_deref().unwrap_or("?"),
                                name
                            )
                        };
                        self.set_last_route_info(RouteInfo {
                            fallback_occurred: true,
                            original_model: model.clone(),
                            actual_model: fallback_model.clone(),
                            fallback_reason: reason,
                            from_provider: attempted_provider.clone(),
                            to_provider: Some(name.clone()),
                        });
                    }
                    let mut fallback_request = request;
                    fallback_request.model = fallback_model;
                    let result = provider.chat(fallback_request).await;
                    match &result {
                        Ok(_) => crate::provider_health::record_success(name),
                        Err(_) => crate::provider_health::record_failure(name),
                    }
                    return result;
                }
            }
        }

        Err(crate::error::ModelError::ApiError(format!(
            "没有可用的提供商支持模型 '{}'",
            model
        )))
    }

    /// 带回退的聊天请求
    ///
    /// 先尝试主模型（request.model），失败后按 `fallback_models` 顺序依次尝试。
    /// 所有模型均失败时返回 `ModelError::AllModelsFailed`。
    pub async fn chat_with_fallback(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        let primary_model = request.model.clone();

        // 先尝试主模型
        match self.chat_with_model(request.clone()).await {
            Ok(response) => return Ok(response),
            Err(e) => {
                // R16-DEEP-051: 使用 FailoverDecision 分类错误
                // 决定是否标记 provider 不可用，并记录结构化日志
                let error_msg = format!("{}", e);
                let decision = crate::failover::classify_failover_error_message(&error_msg);
                tracing::warn!(
                    "主模型 '{}' 请求失败，尝试回退（failover={:?}）: {}",
                    primary_model,
                    decision,
                    e
                );
                // provider_health 的成败记账已由 chat_with_model 内部按真实
                // 提供商名完成；此处再记一次会重复计数（确定性故障在内部已连续
                // 记 3 次），并可能把失败记到 find_provider_for_model 解析出的
                // 另一个候选提供商头上。
            }
        }

        // 按顺序尝试回退模型
        //
        // 「让AI自行选择」模式下先走配置的顺序链（含兜底模型），再走提供商顺序
        // 回退链，保证非流式路径与首轮路由是同一套「从上到下一个不行换下一个」。
        // 顺序链里路由器不认识的模型直接跳过：chat_with_model 对未知模型会降级
        // 到默认提供商的默认模型，等于把无关模型也重试一遍。
        let mut fallback_sequence: Vec<String> = Vec::new();
        if self.config.user_override.as_deref() == Some(AUTO_MODEL_SELECT) {
            fallback_sequence.extend(
                self.auto_select_candidates()
                    .into_iter()
                    .filter(|m| self.is_model_known(m)),
            );
        }
        let extra_fallbacks: Vec<String> = self
            .fallback_models
            .iter()
            .filter(|m| !fallback_sequence.contains(m))
            .cloned()
            .collect();
        fallback_sequence.extend(extra_fallbacks);

        for fallback_model in &fallback_sequence {
            if fallback_model == &primary_model {
                continue;
            }
            tracing::info!("尝试回退模型: {}", fallback_model);

            let mut fallback_request = request.clone();
            fallback_request.model = fallback_model.clone();

            match self.chat_with_model(fallback_request).await {
                Ok(response) => {
                    tracing::info!("回退模型 '{}' 成功", fallback_model);
                    // 成功状态同样已由 chat_with_model 内部按提供商名记录
                    return Ok(response);
                }
                Err(e) => {
                    let error_msg = format!("{}", e);
                    let decision = crate::failover::classify_failover_error_message(&error_msg);
                    tracing::warn!(
                        "回退模型 '{}' 也失败（failover={:?}）: {}",
                        fallback_model,
                        decision,
                        e
                    );
                    // 失败状态同样已由 chat_with_model 内部按提供商名记录
                }
            }
        }

        Err(crate::error::ModelError::AllModelsFailed)
    }

    /// 路由并执行流式推理
    ///
    /// 根据用户输入自动选择模型，然后调用对应 provider 的 chat_stream 方法。
    /// 返回可以动态分发的 Stream，适用于需要实时展示输出的场景。
    ///
    /// # 参数
    /// - `user_input`: 用户输入，用于判断任务复杂度并选择模型
    /// - `request`: 推理请求（model 字段会被路由结果覆盖）
    ///
    /// # 返回
    /// 流式响应的 Stream
    pub async fn route_and_chat_stream(
        &self,
        user_input: &str,
        mut request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        // 同 route_and_chat：流式主路径同样走会话级粘性，否则同一会话的
        // 流式请求仍会按每轮复杂度换模型、击穿前缀缓存。
        let (provider_name, model_name) = self.route_for_session(user_input)?;
        let provider = self.providers.get(&provider_name).ok_or_else(|| {
            crate::error::ModelError::ApiError(format!("提供商 {} 未注册", provider_name))
        })?;

        // 设置请求中的模型为路由选择的模型
        // 注意：clone 后保留 model_name 供后续健康检查使用
        request.model = model_name.clone();

        tracing::info!(
            "路由流式推理: 提供商={}, 模型={}",
            provider_name,
            request.model
        );

        // 用户显式选定的模型：钉住所选提供商（含冷却期直连）。自动选路仍按
        // 健康门控换候选。
        if self.should_pin_routed_provider(&provider_name) {
            let result = provider.chat_stream(request).await;
            match &result {
                Ok(_) => {}
                Err(e) => {
                    let decision = classify_failover_error_message(&format!("{}", e));
                    if decision.should_mark_unavailable() {
                        crate::provider_health::record_failure(&provider_name);
                        crate::provider_health::record_failure(&provider_name);
                        crate::provider_health::record_failure(&provider_name);
                    } else {
                        crate::provider_health::record_failure(&provider_name);
                    }
                }
            }
            return result;
        }

        // 检查 per-provider 健康状态
        // 若主提供商处于冷却期，尝试找到支持同模型的替代提供商
        if crate::provider_health::should_skip_provider(&provider_name) {
            tracing::info!(
                "主提供商 {} 处于冷却期，流式推理尝试替代提供商",
                provider_name
            );
            // 搜索支持同模型的替代提供商
            // R14-FIX-002: 使用 is_model_available() 替代直接访问 available_models
            let mut alts: Vec<(&String, &Arc<dyn ModelProvider>)> = self
                .providers
                .iter()
                .filter(|(n, p)| self.provider_claims_model(n, p, model_name.as_str()))
                .collect();
            // 与 route() 同口径：显式登记 → 动态目录 → 来者不拒，层内按名称。
            // 只按名称排会让「来者不拒」的空目录聚合网关排到显式登记者前面。
            self.sort_claiming_candidates(&mut alts, model_name.as_str());
            for (alt_name, alt_provider) in alts {
                if alt_name != &provider_name
                    && !crate::provider_health::should_skip_provider(alt_name)
                {
                    tracing::info!(
                        "流式推理切换到替代提供商 {}（模型 {}）",
                        alt_name,
                        model_name
                    );
                    let result = alt_provider.chat_stream(request).await;
                    if result.is_err() {
                        crate::provider_health::record_failure(alt_name);
                    } else {
                        self.record_provider_switch(&provider_name, alt_name, &model_name);
                    }
                    // 流式路径仅在创建失败时记录失败；
                    // 创建成功时不立即记录成功，因为流消费阶段可能仍会失败。
                    // 流消费失败由 agent/ 的 circuit_breaker 处理。
                    return result;
                }
            }
            // 无替代提供商，记录失败并返回错误
            crate::provider_health::record_failure(&provider_name);
            return Err(crate::error::ModelError::ApiError(format!(
                "提供商 {} 处于冷却期且无可用替代提供商",
                provider_name
            )));
        }

        // 是否存在其他声明支持该模型的提供商（配置污染时用于切换重试）
        let has_alt = self.providers.iter().any(|(n, p)| {
            n != &provider_name && self.provider_claims_model(n, p, model_name.as_str())
        });

        if !has_alt {
            // 无候选替代（常态）：直接移交所有权，零克隆
            let result = provider.chat_stream(request).await;
            if result.is_err() {
                crate::provider_health::record_failure(&provider_name);
            }
            // 创建成功时不立即记录成功，因为流消费阶段可能仍会失败。
            // 流消费失败由 agent/ 的 circuit_breaker 处理。
            result
        } else {
            // 存在候选替代（配置污染/共享模型场景）：
            // 主提供商被 API 拒绝（"Unsupported model"）时切换候选重试
            let result = provider.chat_stream(request.clone()).await;
            match result {
                Ok(stream) => Ok(stream),
                Err(e) => {
                    crate::provider_health::record_failure(&provider_name);
                    let err_text = format!("{}", e);
                    if !is_model_unsupported_error(&err_text) {
                        // 与 chat_with_model / chat_stream_for_model 保持一致：
                        // 配额、鉴权、5xx 等可切换错误也应尝试其余候选提供商，
                        // 否则多 provider 冗余在主流式路径上形同虚设。
                        let decision = crate::failover::classify_failover_error_message(&err_text);
                        if !decision.should_switch_provider() {
                            return Err(e);
                        }
                    }
                    tracing::warn!(
                        "提供商 {} 声明支持模型 {} 但 API 拒绝（{}），流式推理尝试候选提供商",
                        provider_name,
                        model_name,
                        e
                    );
                    self.chat_stream_with_model_fallback(request, &model_name, Some(&provider_name))
                        .await
                }
            }
        }
    }

    /// 流式推理：主提供商被 API 拒绝（"Unsupported model"，配置污染场景）时，
    /// 依次尝试其余声明支持该模型的提供商
    async fn chat_stream_with_model_fallback(
        &self,
        request: ChatRequest,
        model_name: &str,
        skip_provider: Option<&str>,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        // 与其它选路入口同口径：按「分层优先级 → 名称」排序，避免 HashMap 随机
        // 顺序让同一模型在多个认领者之间跨轮漂移（不同网关的 prompt cache 互不
        // 共享），也避免「来者不拒」者抢在显式登记者前面。
        let mut candidates: Vec<(&String, &Arc<dyn ModelProvider>)> = self
            .providers
            .iter()
            .filter(|(n, p)| self.provider_claims_model(n, p, model_name))
            .collect();
        self.sort_claiming_candidates(&mut candidates, model_name);
        for (name, provider) in candidates {
            if Some(name.as_str()) == skip_provider {
                continue;
            }
            if crate::provider_health::should_skip_provider(name) {
                continue;
            }
            tracing::warn!("流式推理切换到候选提供商 {}（模型 {}）", name, model_name);
            let result = provider.chat_stream(request.clone()).await;
            match result {
                Ok(stream) => {
                    if let Some(from) = skip_provider {
                        self.record_provider_switch(from, name, model_name);
                    }
                    return Ok(stream);
                }
                Err(e) => {
                    crate::provider_health::record_failure(name);
                    let err_msg = format!("{}", e);
                    if !is_model_unsupported_error(&err_msg) {
                        return Err(e);
                    }
                    tracing::warn!(
                        "候选提供商 {} 同样拒绝模型 {}（{}），继续尝试",
                        name,
                        model_name,
                        err_msg
                    );
                }
            }
        }
        Err(crate::error::ModelError::ApiError(format!(
            "所有声明支持模型 '{}' 的提供商均拒绝该模型",
            model_name
        )))
    }

    /// 获取路由决策信息（不执行推理）
    ///
    /// 返回路由选择的提供商名称和模型名称，供调用方显示路由信息。
    ///
    /// 走会话级粘性（[`Self::route_for_session`]）：CLI/UI 预告的模型必须就是
    /// 本轮实际请求用的模型，否则用户会在「简单→复杂」轮之间看到模型名跳变，
    /// 而实际请求其实一直沿用首次选定的那个。
    pub fn route_info(&self, user_input: &str) -> ModelResult<(String, String)> {
        self.route_for_session(user_input)
    }

    /// 判断给定模型是否支持图像输入（供前端在发送图片前给出提示）
    ///
    /// - "让AI自行选择"（AUTO）→ 乐观返回 true，不阻塞图片发送
    /// - 具体模型 → 找到首个提供该模型的提供商，取其 supports_images 能力
    /// - 找不到提供该模型的提供商 → None（由调用方决定默认值）
    pub fn supports_images(&self, model: &str) -> Option<bool> {
        if model == AUTO_MODEL_SELECT {
            return Some(true);
        }
        // 必须与真实路由（chat_with_model）同口径：先解析出实际会承接该模型的
        // provider，再取其能力。旧实现按 HashMap 随机顺序遍历 providers，取首个
        // is_model_available 命中的——available_models 为空的「来者不拒」provider
        // 会劫持任意模型的能力答案，返回与实际路由不同的 provider 的 supports_images
        // （既可能错，也可能跨进程漂移）。
        let (provider_name, _) = self.find_provider_for_model(model).ok()?;
        self.providers
            .get(&provider_name)
            .map(|provider| provider.supports_images())
    }

    /// 按模型值解析提供商（供 GUI 健康检查等外部调用方与路由共用同一套判定）。
    ///
    /// 支持裸模型名与 `provider/model` 前缀形式；解析失败返回 None。
    pub fn resolve_provider_for_model(&self, model: &str) -> Option<(String, String)> {
        self.find_provider_for_model(model).ok()
    }

    /// 仅解析显式 `provider/model` 前缀：前缀是已注册提供商、且该提供商认领裸模型时
    /// 返回 `(提供商名, 裸模型名)`，否则返回 None。
    ///
    /// 与 [`Self::resolve_provider_for_model`] 的区别：不落到默认提供商/轮询兜底，
    /// 因此裸模型名不会被臆断给某个提供商。供「只绑定单个提供商、不过路由器」的
    /// 调用方（TUI）在启动时选中模型值真正指向的提供商，与 GUI 的显式前缀路由同口径
    /// （只做前缀解析，不含冷却期降级）。
    pub fn explicit_provider_binding(&self, model: &str) -> Option<(String, String)> {
        let (prefix, bare) = self.explicit_provider_prefix(model)?;
        let provider = self.providers.get(prefix)?;
        self.provider_claims_model(prefix, provider, bare)
            .then(|| (prefix.to_string(), bare.to_string()))
    }

    /// 是否被任一已注册提供商认领（静态目录 ∪ 动态缓存，不考虑冷却）。
    fn is_model_claimed(&self, model: &str) -> bool {
        self.providers
            .iter()
            .any(|(name, p)| self.provider_claims_model(name, p, model))
    }

    /// default_model 专用归一：剥掉冗余的「本提供商名/」前缀，剥到目录成员
    /// 为止（v1.0.557）。
    ///
    /// 不能复用 [`Self::normalize_claimed_model`]：is_model_available 的
    /// 「default_model 恒可用」条款（R14-FIX-003）会让坏值**自我认领**，
    /// 归一在第一步就被短路。这里直接比对静态目录（available_models）与
    /// 动态缓存，绕开该条款。目录为空时不剥（「来者不拒」语义，无比对基准）。
    fn normalize_provider_default_model(&self, name: &str, provider: &dyn ModelProvider) -> String {
        let default_model = provider.config().default_model.trim().to_string();
        if default_model.is_empty() {
            return default_model;
        }
        // v1.0.614：本提供商自己的前缀冗余时先归一。污染目录（历史写入）里
        // 同时有 `x` 与 `provider/x`，下面的 contains 早退会把带前缀值原样
        // 放行，于是默认兜底轮发出 `provider/x`、响应 model_name 也是它，
        // 下一轮 route() 又给 `x` → 每轮「模型已切换」前缀/裸名横跳
        // （2026-11-30 会话 21:55–21:57 实测）。
        // 只在**本提供商**认领裸名时剥：目录里前缀即身份的模型（0.5折
        // `magpie/dots3/…`）不会被误伤。
        //
        // 目录为空是「来者不拒」语义，没有比对基准，不剥（与下方兜底一致）。
        let catalog_is_empty = provider.config().available_models.is_empty();
        if !catalog_is_empty {
            if let Some(bare) = default_model.strip_prefix(&format!("{name}/")) {
                if !bare.is_empty() && self.is_model_known_for(name, bare) {
                    return bare.to_string();
                }
            }
        }
        if provider
            .config()
            .available_models
            .iter()
            .any(|m| m == &default_model)
        {
            return default_model;
        }
        let own_prefix = format!("{name}/");
        let mut cur = default_model.as_str();
        while let Some(bare) = cur.strip_prefix(&own_prefix) {
            if bare.is_empty() {
                break;
            }
            if self.is_model_known_for(name, bare) {
                return bare.to_string();
            }
            cur = bare;
        }
        default_model
    }

    /// 把模型值归一化成「提供商目录里真实存在的名字」（v1.0.557）。
    ///
    /// 背景：历史版本曾把 `provider/` 限定值再包一层提供商前缀写进配置
    /// （实测 magpie 提供商存过 `magpie/magpie/auto/hy4free`，目录真名是
    /// `auto/hy4free`）。这类值整串无人认领，路由按「不可用」处理掉进默认
    /// 兜底，兜底又把坏值原样发 API，且 RouteInfo.actual_model 在剥好前缀的
    /// 选定名与坏值之间反复横跳（「模型已切换」提示刷屏）。
    ///
    /// 口径：**认领优先**——整串已被认领（含 0.5折 `magpie/dots3/…` 这类
    /// 自样式前缀即模型身份的合法形态）原样返回；仅当无人认领时才逐层剥
    /// 已注册提供商前缀，每剥一层看是否被认领，剥到认领为止；剥穿仍无人
    /// 认领则原样返回（保持旧语义，由调用方按不可用处理）。
    ///
    /// 与 [`Self::resolve_provider_for_model`] 的区别：本方法**不考虑提供商
    /// 冷却状态**，对同一输入恒定返回同一结果。
    fn normalize_claimed_model(&self, model: &str) -> String {
        let mut cur = model.trim().to_string();
        if cur.is_empty() || self.is_model_claimed(&cur) {
            return cur;
        }
        while let Some((_, bare)) = self.explicit_provider_prefix(&cur) {
            if bare.is_empty() {
                break;
            }
            cur = bare.to_string();
            if self.is_model_claimed(&cur) {
                return cur;
            }
        }
        model.to_string()
    }

    /// 把模型值归一化成「真正发给 API 的名字」：剥掉已注册提供商的 `provider/` 前缀。
    ///
    /// 设置页保存的自动选择链项形如 `provider/model`，而运行时记录的当前模型是
    /// 路由剥掉前缀后的裸名。两者直接字符串比较永远不相等，会让「当前模型在链里的
    /// 位置」查不出来、「这个模型还没试过」永远判不成立。对齐链序时必须走这里。
    ///
    /// v1.0.557：委托 [`Self::normalize_claimed_model`]——认领优先、可剥多层，
    /// 兼容存量双前缀坏数据，且整串被认领的自样式前缀模型名（0.5折 的
    /// `magpie/dots3/…`）不再被误剥。
    pub fn api_model_name(&self, model: &str) -> String {
        self.normalize_claimed_model(model)
    }

    /// 获取模型的上下文窗口大小
    ///
    /// 查询 [`crate::model_catalog`] 的 per-model 元数据；未登记模型返回 200_000
    /// 兜底值（保持历史行为）。
    pub fn get_context_window(&self, model: &str) -> usize {
        crate::model_catalog::context_window(model).unwrap_or(200_000)
    }
}

impl Default for ModelRouter {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ModelResult;
    use crate::provider::{ModelProvider, ProviderConfig, ProviderType};
    use crate::types::{ChatMessage, ChatRequest, ChatResponse, Choice, Usage};

    /// v1.0.588：推理能力判定 = 静态目录 ∪ provider 动态目录声明。
    #[test]
    fn provider_supports_reasoning_unions_static_and_dynamic_catalog() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::new("raccoon/sn-qwen4-max-p", "reply")),
            None,
        );
        // 动态目录声明 qwen4 支持推理（magpie 网关实测），静态目录未登记它
        {
            let mut cache = router.catalog_cache.lock().unwrap();
            cache.insert(
                "magpie".to_string(),
                CachedCatalog::new(
                    vec!["raccoon/sn-qwen4-max-p".to_string()],
                    vec!["raccoon/sn-qwen4-max-p".to_string()],
                ),
            );
        }
        assert!(router.provider_supports_reasoning("magpie", "raccoon/sn-qwen4-max-p"));
        // Q2 回归：保存值带 provider 前缀时归一后仍应命中缓存
        assert!(router.provider_supports_reasoning("magpie", "magpie/raccoon/sn-qwen4-max-p"));
        // 未声明的模型仍不支持
        assert!(!router.provider_supports_reasoning("magpie", "plain-model"));
        // 未知 provider 不支持
        assert!(!router.provider_supports_reasoning("unknown", "raccoon/sn-qwen4-max-p"));
    }

    /// 测试用的 Mock 模型提供商
    struct MockProvider {
        config: ProviderConfig,
        response: ChatResponse,
    }

    impl MockProvider {
        fn new(model: &str, response_text: &str) -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
                response: ChatResponse {
                    capture: Default::default(),
                    id: "mock-id".to_string(),
                    model: model.to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant(response_text),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage {
                        cache_fields_reported: true,
                        prompt_tokens: 10,
                        completion_tokens: 20,
                        total_tokens: 30,
                        ..Default::default()
                    },
                    thinking: None,
                },
            }
        }

        /// 使用指定的 ProviderConfig 创建 MockProvider
        fn with_config(config: ProviderConfig, model: &str, response_text: &str) -> Self {
            Self {
                config,
                response: ChatResponse {
                    capture: Default::default(),
                    id: "mock-id".to_string(),
                    model: model.to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant(response_text),
                        finish_reason: "stop".to_string(),
                    }],
                    usage: Usage {
                        cache_fields_reported: true,
                        prompt_tokens: 10,
                        completion_tokens: 20,
                        total_tokens: 30,
                        ..Default::default()
                    },
                    thinking: None,
                },
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for MockProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            Ok(self.response.clone())
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    #[test]
    fn test_task_complexity_simple() {
        let complexity = TaskComplexity::from_user_input("hello");
        assert_eq!(complexity, TaskComplexity::Simple);
    }

    #[test]
    fn test_task_complexity_complex() {
        let complexity = TaskComplexity::from_user_input("帮我重构用户认证模块的架构");
        assert_eq!(complexity, TaskComplexity::Complex);
    }

    #[test]
    fn test_task_complexity_exploration() {
        let complexity = TaskComplexity::from_user_input("搜索项目中所有的API端点");
        assert_eq!(complexity, TaskComplexity::Exploration);
    }

    #[test]
    fn test_task_complexity_medium() {
        let complexity = TaskComplexity::from_user_input(
            "修复登录页面的按钮样式问题，用户反馈按钮在移动端显示不正常",
        );
        assert_eq!(complexity, TaskComplexity::Medium);
    }

    #[test]
    fn test_router_config_default() {
        let config = RouterConfig::default();
        assert!(config.simple_model.is_empty());
        assert!(config.complex_model.is_empty());
    }

    #[test]
    fn test_router_config_anthropic() {
        let config = RouterConfig::anthropic();
        assert_eq!(config.simple_model, "claude-haiku-4-20250514");
        assert_eq!(config.complex_model, "claude-opus-4-20250514");
    }

    #[test]
    fn test_router_new_empty() {
        let router = ModelRouter::new();
        assert_eq!(router.provider_count(), 0);
        assert!(router.default_provider_name().is_none());
    }

    #[test]
    fn test_router_add_provider() {
        let mut router = ModelRouter::new();
        let provider = MockProvider::new("gpt-5", "你好");
        router.add_provider("openai", Arc::new(provider), None);
        assert_eq!(router.provider_count(), 1);
        assert_eq!(router.default_provider_name(), Some("openai"));
    }

    #[test]
    fn test_router_list_providers() {
        let mut router = ModelRouter::new();
        router.add_provider("openai", Arc::new(MockProvider::new("gpt-5", "你好")), None);
        router.add_provider(
            "anthropic",
            Arc::new(MockProvider::new("claude-sonnet-4-20250514", "你好")),
            None,
        );

        let providers = router.list_providers();
        assert_eq!(providers.len(), 2);
    }

    #[test]
    fn test_route_simple_task() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "openai",
            Arc::new(MockProvider::new("gpt-5-mini", "你好")),
            None,
        );
        router.set_router_config(RouterConfig {
            simple_model: "gpt-5-mini".to_string(),
            medium_model: "gpt-5".to_string(),
            complex_model: "gpt-5.4".to_string(),
            exploration_model: "gpt-5-mini".to_string(),
            user_override: None,
            ..Default::default()
        });

        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "openai");
        assert_eq!(model, "gpt-5-mini"); // 简单任务 → simple_model
    }

    /// 会话级路由粘性（v1.0.641）：自动路由不能按每轮输入的复杂度来回切模型——
    /// 每切一次就换一个 provider 缓存命名空间，该轮输入 100% miss。
    #[test]
    fn test_route_for_session_keeps_model_across_complexity_switch() {
        let mut router = ModelRouter::new();
        // provider 名刻意不叫 "openai"：provider_health 是进程级全局状态，
        // 其它单测可能把它标成冷却，粘性校验会因此偶发失效。
        router.add_provider(
            "sticky-test",
            Arc::new(MockProvider::new("gpt-5.4", "你好")),
            None,
        );
        router.set_router_config(RouterConfig {
            simple_model: "gpt-5-mini".to_string(),
            medium_model: "gpt-5".to_string(),
            complex_model: "gpt-5.4".to_string(),
            exploration_model: "gpt-5-mini".to_string(),
            user_override: None,
            ..Default::default()
        });

        // 首轮简单任务：按复杂度选 simple_model
        assert_eq!(router.route_for_session("你好").unwrap().1, "gpt-5-mini");
        // 下一轮复杂任务：粘性沿用 simple_model，不切到 complex_model
        assert_eq!(
            router.route_for_session("帮我重构整个系统架构").unwrap().1,
            "gpt-5-mini",
            "同会话必须沿用已选模型，不能按本轮复杂度切走"
        );
        // 对照：裸 route() 语义不变，每次重新判断
        assert_eq!(router.route("帮我重构整个系统架构").unwrap().1, "gpt-5.4");

        // 用户显式换模型：立即生效并打破粘性
        router.set_user_override(Some("gpt-5.4".to_string()));
        assert_eq!(router.route_for_session("你好").unwrap().1, "gpt-5.4");
    }

    #[test]
    fn test_route_for_session_auto_recovery_override_clears_stickiness() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "sticky-test",
            Arc::new(MockProvider::new("gpt-5.4", "ok")),
            None,
        );
        router.set_router_config(RouterConfig {
            simple_model: "gpt-5-mini".to_string(),
            ..Default::default()
        });
        assert_eq!(router.route_for_session("你好").unwrap().1, "gpt-5-mini");

        // 故障恢复写入新模型 → 粘性必须失效，否则下一轮会把恢复静默撤销
        router.set_auto_recovery_override(Some("recovered-model".to_string()));
        assert_eq!(
            router.route_for_session("你好").unwrap().1,
            "recovered-model"
        );
    }

    /// 粘性命中必须原样沿用 `(provider, model)`：同一模型被多个 provider 认领时，
    /// 冷却/新增 regimen 会让排序结果漂移，静默换 provider 等于换缓存命名空间。
    #[test]
    fn test_route_for_session_does_not_drift_when_new_provider_appears() {
        let mut router = ModelRouter::new();
        router.add_provider("zeta", Arc::new(MockProvider::new("m-shared", "ok")), None);
        router.set_router_config(RouterConfig {
            simple_model: "m-shared".to_string(),
            ..Default::default()
        });
        let first = router.route_for_session("你好").unwrap();
        assert_eq!(first.0, "zeta");

        // 之后加入一个按名称排序更靠前、也认领同一模型的提供商
        router.add_provider("alpha", Arc::new(MockProvider::new("m-shared", "ok")), None);
        let second = router.route_for_session("你好").unwrap();
        assert_eq!(
            second, first,
            "粘性不得因新提供商加入而静默漂移到别的 provider"
        );

        // 对照：裸 route() 会按排序重新选择 alpha
        assert_eq!(router.route("你好").unwrap().0, "alpha");
    }

    #[test]
    fn test_route_for_session_clear_resumes_complexity_routing() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "sticky-test",
            Arc::new(MockProvider::new("gpt-5.4", "ok")),
            None,
        );
        router.set_router_config(RouterConfig {
            simple_model: "gpt-5-mini".to_string(),
            complex_model: "gpt-5.4".to_string(),
            ..Default::default()
        });
        assert_eq!(router.route_for_session("你好").unwrap().1, "gpt-5-mini");
        router.clear_sticky_route();
        assert_eq!(
            router.route_for_session("帮我重构整个系统架构").unwrap().1,
            "gpt-5.4",
            "清除粘性后应恢复按复杂度选路"
        );
    }

    #[test]
    fn test_route_complex_task() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "openai",
            Arc::new(MockProvider::new("gpt-5.4", "你好")),
            None,
        );
        router.set_router_config(RouterConfig {
            simple_model: "gpt-5-mini".to_string(),
            medium_model: "gpt-5".to_string(),
            complex_model: "gpt-5.4".to_string(),
            exploration_model: "gpt-5-mini".to_string(),
            user_override: None,
            ..Default::default()
        });

        let (provider, model) = router.route("帮我重构整个系统架构").unwrap();
        assert_eq!(provider, "openai");
        assert_eq!(model, "gpt-5.4"); // 复杂任务 → complex_model
    }

    #[test]
    fn test_route_user_override() {
        let mut router = ModelRouter::new();
        router.add_provider("openai", Arc::new(MockProvider::new("gpt-5", "你好")), None);
        router.set_user_override(Some("o4".to_string()));

        let (_, model) = router.route("帮我重构整个系统架构").unwrap();
        assert_eq!(model, "o4"); // 用户覆盖优先
    }

    #[test]
    fn test_route_no_provider_error() {
        let router = ModelRouter::new();
        let result = router.route("hello");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_route_and_chat() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "openai",
            Arc::new(MockProvider::new("gpt-5-mini", "简单回复")),
            None,
        );

        let request = ChatRequest::new("any", vec![ChatMessage::user("hi")]);
        let response = router.route_and_chat("hi", request).await.unwrap();

        assert_eq!(response.choices.len(), 1);
        assert_eq!(response.choices[0].message.content.as_text(), "简单回复");
    }

    #[tokio::test]
    async fn test_route_and_chat_no_provider() {
        let router = ModelRouter::new();
        let request = ChatRequest::new("any", vec![ChatMessage::user("hi")]);
        let result = router.route_and_chat("hi", request).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_route_info() {
        let mut router = ModelRouter::new();
        router.add_provider("openai", Arc::new(MockProvider::new("gpt-5", "你好")), None);
        router.set_router_config(RouterConfig {
            simple_model: "gpt-5-mini".to_string(),
            medium_model: "gpt-5".to_string(),
            complex_model: "gpt-5.4".to_string(),
            exploration_model: "gpt-5-mini".to_string(),
            user_override: None,
            ..Default::default()
        });

        let (provider, model) = router.route_info("帮我重构架构").unwrap();
        assert_eq!(provider, "openai");
        assert_eq!(model, "gpt-5.4"); // 复杂任务
    }

    #[test]
    fn test_set_default_provider() {
        let mut router = ModelRouter::new();
        router.add_provider("openai", Arc::new(MockProvider::new("gpt-5", "你好")), None);
        router.add_provider(
            "anthropic",
            Arc::new(MockProvider::new("claude-sonnet-4-20250514", "你好")),
            None,
        );

        assert_eq!(router.default_provider_name(), Some("openai"));
        router.set_default_provider("anthropic");
        assert_eq!(router.default_provider_name(), Some("anthropic"));
    }

    #[test]
    fn test_get_context_window() {
        let router = ModelRouter::new();

        // 已知模型
        assert_eq!(router.get_context_window("gpt-5"), 256_000);
        assert_eq!(router.get_context_window("gpt-5.4"), 1_000_000);
        assert_eq!(
            router.get_context_window("claude-sonnet-4-20250514"),
            200_000
        );
        assert_eq!(router.get_context_window("deepseek-v4-pro"), 1_000_000);

        // 未知模型使用默认值
        assert_eq!(router.get_context_window("unknown-model"), 200_000);
    }

    /// 模拟用户发送编码任务的完整路由流程：
    /// 1. 注册 deepseek 提供商（available_models 包含 deepseek-v4-pro 等）
    /// 2. 设置 RouterConfig 使用实际可用的模型（非硬编码 GPT 模型）
    /// 3. 设置 user_override 为用户选择的模型
    /// 4. 路由应返回正确的提供商和模型
    #[test]
    fn test_route_with_custom_config_and_override() {
        let mut router = ModelRouter::new();
        // 模拟 deepseek 提供商
        let mut config = ProviderConfig::deepseek("test-key");
        config.available_models = vec![
            "deepseek-v4-pro".to_string(),
            "deepseek-v4-flash".to_string(),
        ];
        let provider = MockProvider::with_config(config, "deepseek-v4-flash", "编码任务完成");
        router.add_provider("deepseek", Arc::new(provider), None);

        // 设置 RouterConfig 使用实际可用的模型（模拟 rebuild_router 的行为）
        router.set_router_config(RouterConfig {
            simple_model: "deepseek-v4-flash".to_string(),
            medium_model: "deepseek-v4-pro".to_string(),
            complex_model: "deepseek-v4-pro".to_string(),
            exploration_model: "deepseek-v4-flash".to_string(),
            user_override: None,
            ..Default::default()
        });

        // 用户在前端选择了 "deepseek-v4-flash" 模型
        router.set_user_override(Some("deepseek-v4-flash".to_string()));

        // 路由应返回 deepseek 提供商和 deepseek-v4-flash 模型
        let (provider_name, model) = router.route("帮我创建一个 hello world 程序").unwrap();
        assert_eq!(provider_name, "deepseek");
        assert_eq!(model, "deepseek-v4-flash"); // user_override 优先
    }

    /// 测试：链项归一化只认「已注册提供商名」构成的前缀
    #[test]
    fn test_api_model_name_strips_registered_provider_prefix() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["zcode/GLM-5.3-Flash".to_string()];
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                provider_config,
                "zcode/GLM-5.3-Flash",
                "回复",
            )),
            None,
        );

        assert_eq!(
            router.api_model_name("magpie/zcode/GLM-5.3-Flash"),
            "zcode/GLM-5.3-Flash",
            "带已注册前缀的链项须剥掉前缀，才能与运行时记录的当前模型对齐"
        );
        assert_eq!(
            router.api_model_name("zcode/GLM-5.3-Flash"),
            "zcode/GLM-5.3-Flash",
            "已是裸名时保持不变"
        );
        assert_eq!(
            router.api_model_name("openrouter/deepseek/deepseek-chat"),
            "openrouter/deepseek/deepseek-chat",
            "前缀不是已注册提供商时按裸模型名整体处理"
        );
    }

    /// v1.0.557：归一化可剥多层，兼容存量「双前缀」坏数据
    /// （实测 magpie 提供商配置里存过 magpie/magpie/auto/hy4free，目录真名 auto/hy4free）
    #[test]
    fn test_api_model_name_strips_multi_layer_doubled_prefix() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["auto/hy4free".to_string()];
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                provider_config,
                "auto/hy4free",
                "回复",
            )),
            None,
        );

        assert_eq!(
            router.api_model_name("magpie/magpie/auto/hy4free"),
            "auto/hy4free",
            "双前缀坏值应剥到目录真名"
        );
        assert_eq!(
            router.api_model_name("magpie/auto/hy4free"),
            "auto/hy4free",
            "单层限定值剥到目录真名"
        );
        assert_eq!(
            router.api_model_name("auto/hy4free"),
            "auto/hy4free",
            "已是目录真名时保持不变"
        );
        assert_eq!(
            router.api_model_name("magpie/totally-unknown"),
            "magpie/totally-unknown",
            "剥后仍无人认领时原样返回（保持不可用语义）"
        );
    }

    /// v1.0.557：route() 对双前缀坏值自愈——归一到目录真名而不是判不可用，
    /// 避免用户显式选择被静默调包进自动链/默认兜底。
    /// default_model 用构建期治愈后的干净值（真实链路里 create_provider_from_entry /
    /// GUI rebuild_router 已归一），坏数据只出现在持久化的用户选择值上。
    #[test]
    fn test_route_heals_doubled_provider_prefix() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["auto/hy4free".to_string()];
        provider_config.default_model = "auto/hy4free".to_string();
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                provider_config,
                "auto/hy4free",
                "回复",
            )),
            None,
        );

        // 聊天框保存值（坏数据形态：provider/ 限定值再包一层前缀）
        router.set_user_override(Some("magpie/magpie/auto/hy4free".to_string()));
        let (provider_name, model) = router.route("测试任务").unwrap();
        assert_eq!(provider_name, "magpie");
        assert_eq!(model, "auto/hy4free", "双前缀坏值应归一到目录真名");
    }

    /// v1.0.557：is_model_known 对双前缀坏值自愈——子代理模型校验与运行时
    /// 故障恢复不应把用户实际在用的模型判成未知
    #[test]
    fn test_is_model_known_heals_doubled_prefix() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["auto/hy4free".to_string()];
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                provider_config,
                "auto/hy4free",
                "回复",
            )),
            None,
        );

        assert!(router.is_model_known("auto/hy4free"));
        assert!(router.is_model_known("magpie/magpie/auto/hy4free"));
        assert!(!router.is_model_known("magpie/totally-unknown"));
    }

    /// v1.0.557：默认提供商兜底时 default_model 若是双前缀坏值，须归一后再发，
    /// RouteInfo.actual_model 也记归一后的名字（否则「模型已切换」提示在
    /// 剥好前缀的选定名与坏值之间反复横跳——实测每轮交替刷屏）
    #[tokio::test]
    async fn test_default_fallback_normalizes_doubled_default_model() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["auto/hy4free".to_string()];
        provider_config.default_model = "magpie/magpie/auto/hy4free".to_string();
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                provider_config,
                "auto/hy4free",
                "回复",
            )),
            None,
        );

        // 请求目录外的模型 → 无认领候选 → 默认提供商兜底
        let request = ChatRequest::new("nonexistent-model".to_string(), vec![]);
        let response = router.chat_with_fallback(request).await.unwrap();
        assert_eq!(response.model, "auto/hy4free", "兜底应使用归一后的目录真名");
        let info = router.get_last_route_info().expect("兜底应记录 RouteInfo");
        assert!(info.fallback_occurred);
        assert_eq!(
            info.actual_model, "auto/hy4free",
            "actual_model 记归一后的名字，供切换提示与账本对齐"
        );
    }

    /// 测试：AI 自动选择按配置顺序尝试，首项不可用就换下一个，并记录回退信息
    #[test]
    fn test_route_auto_select_falls_through_ordered_chain() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec![
            "deepseek-v4-flash".to_string(),
            "deepseek-v4-pro".to_string(),
        ];
        router.add_provider(
            "deepseek",
            Arc::new(MockProvider::with_config(
                provider_config,
                "deepseek-v4-pro",
                "回复",
            )),
            None,
        );
        router.set_router_config(RouterConfig {
            auto_select_models: vec![
                "ghost-model".to_string(),
                "deepseek-v4-pro".to_string(),
                "deepseek-v4-flash".to_string(),
            ],
            auto_fallback_model: "deepseek-v4-flash".to_string(),
            ..Default::default()
        });
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        let (provider, model) = router.route("帮我重构").unwrap();
        assert_eq!(provider, "deepseek");
        assert_eq!(model, "deepseek-v4-pro", "首项不可用时应使用第二项");

        let info = router.get_last_route_info().expect("应记录回退信息");
        assert!(info.fallback_occurred);
        assert_eq!(info.original_model, "ghost-model");
        assert_eq!(info.actual_model, "deepseek-v4-pro");
        assert_eq!(info.to_provider.as_deref(), Some("deepseek"));
    }

    /// 测试：顺序链首项可用时不产生回退记录
    #[test]
    fn test_route_auto_select_prefers_first_available_model() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec![
            "deepseek-v4-flash".to_string(),
            "deepseek-v4-pro".to_string(),
        ];
        router.add_provider(
            "deepseek",
            Arc::new(MockProvider::with_config(
                provider_config,
                "deepseek-v4-flash",
                "回复",
            )),
            None,
        );
        router.set_router_config(RouterConfig {
            auto_select_models: vec![
                "deepseek-v4-flash".to_string(),
                "deepseek-v4-pro".to_string(),
            ],
            auto_fallback_model: "deepseek-v4-pro".to_string(),
            ..Default::default()
        });
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        let (_, model) = router.route("hi").unwrap();
        assert_eq!(model, "deepseek-v4-flash");

        let info = router.get_last_route_info().expect("应记录路由信息");
        assert!(!info.fallback_occurred);
    }

    /// 测试：顺序链全部不可用时使用兜底模型
    #[test]
    fn test_route_auto_select_uses_fallback_model() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["deepseek-v4-pro".to_string()];
        router.add_provider(
            "deepseek",
            Arc::new(MockProvider::with_config(
                provider_config,
                "deepseek-v4-pro",
                "回复",
            )),
            None,
        );
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["ghost-a".to_string(), "ghost-b".to_string()],
            auto_fallback_model: "deepseek-v4-pro".to_string(),
            ..Default::default()
        });
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        let (_, model) = router.route("hi").unwrap();
        assert_eq!(model, "deepseek-v4-pro");

        let info = router.get_last_route_info().expect("应记录回退信息");
        assert!(info.fallback_occurred);
        assert!(
            info.fallback_reason.contains("兜底模型"),
            "回退原因应说明使用了兜底模型: {}",
            info.fallback_reason
        );
    }

    /// 测试：`provider/model` 形式按前缀精确路由，区分不同提供商的同名模型，
    /// 且请求模型名剥掉提供商前缀
    #[test]
    fn test_route_auto_select_explicit_provider_prefix() {
        let mut router = ModelRouter::new();
        for name in ["zhipu", "scnet"] {
            let mut provider_config = ProviderConfig::deepseek("test-key");
            provider_config.available_models = vec!["glm-4.7".to_string()];
            router.add_provider(
                name,
                Arc::new(MockProvider::with_config(
                    provider_config,
                    "glm-4.7",
                    "回复",
                )),
                None,
            );
        }
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["zhipu/glm-4.7".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "zhipu", "带前缀的链项应精确路由到指定提供商");
        assert_eq!(model, "glm-4.7", "发往 API 的模型名应剥掉提供商前缀");
        let info = router.get_last_route_info().expect("应记录路由信息");
        assert!(!info.fallback_occurred);

        // 换另一个提供商的前缀应路由到另一个提供商
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["scnet/glm-4.7".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "scnet");
        assert_eq!(model, "glm-4.7");
    }

    /// 测试：显式前缀解析供「绑定单个提供商」的调用方使用——模型值属于另一个
    /// 提供商时返回该提供商与裸模型名；裸模型名/未注册前缀不臆断提供商。
    #[test]
    fn test_explicit_provider_binding_only_resolves_explicit_prefixes() {
        let mut router = ModelRouter::new();
        let mut notes = ProviderConfig::deepseek("test-key");
        notes.available_models = vec!["dots3-note-prev".to_string()];
        router.add_provider(
            "小红书dots",
            Arc::new(MockProvider::with_config(notes, "dots3-note-prev", "回复")),
            None,
        );
        let mut magpie = ProviderConfig::deepseek("test-key");
        magpie.available_models = vec!["workbuddy/deepseek-v4.1-flash".to_string()];
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                magpie,
                "workbuddy/deepseek-v4.1-flash",
                "回复",
            )),
            None,
        );

        // magpie 条目里残留的「别的提供商」限定名 → 应改绑到 小红书dots
        assert_eq!(
            router.explicit_provider_binding("小红书dots/dots3-note-prev"),
            Some(("小红书dots".to_string(), "dots3-note-prev".to_string()))
        );
        // 提供商自己的限定名 → 剥前缀，上游前缀保留
        assert_eq!(
            router.explicit_provider_binding("magpie/workbuddy/deepseek-v4.1-flash"),
            Some((
                "magpie".to_string(),
                "workbuddy/deepseek-v4.1-flash".to_string()
            ))
        );
        // 裸模型名 / 前缀不是已注册提供商 → 不做臆断
        assert_eq!(router.explicit_provider_binding("dots3-note-prev"), None);
        assert_eq!(
            router.explicit_provider_binding("openrouter/dots-studio/dots-3-note-preview:free"),
            None
        );
    }

    /// 测试：magpie 这类目录自带前缀的模型，链项写 `magpie/上游/模型` 时
    /// 只剥掉第一段提供商前缀，上游前缀保留
    #[test]
    fn test_route_auto_select_nested_prefix_keeps_upstream() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["anthropic/claude".to_string()];
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                provider_config,
                "anthropic/claude",
                "回复",
            )),
            None,
        );
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["magpie/anthropic/claude".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "magpie");
        assert_eq!(model, "anthropic/claude", "上游前缀不应被剥掉");
    }

    /// 回归（2026-11-19 12:35 GUI 会话）：`default_model` 存了 `provider/model` 形态，
    /// 且 provider 的 available_models 里同时有裸名与带前缀名（历史写入坏数据）。
    /// 直连分支拿到这个保存值时，`effective_wire_model` 必须剥掉**自己的** provider 前缀，
    /// 返回 API 真正接受的裸名；否则带前缀直达网关 → HTTP 400「模型不存在」。
    #[test]
    fn test_effective_wire_model_strips_prefix_even_when_prefixed_name_is_listed() {
        let mut router = ModelRouter::new();
        let mut config = ProviderConfig::deepseek("test-key");
        // 复刻 12:17 的 magpie provider：裸名与带前缀名同时在册
        config.available_models = vec![
            "raccoon/sn-qwen4-max-p".to_string(),
            "magpie/raccoon/sn-qwen4-max-p".to_string(),
        ];
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                config,
                "magpie/raccoon/sn-qwen4-max-p",
                "回复",
            )),
            None,
        );

        assert_eq!(
            router.effective_wire_model("magpie/raccoon/sn-qwen4-max-p"),
            "raccoon/sn-qwen4-max-p",
            "带自己 provider 前缀的保存值必须剥成裸名发给 API"
        );
        // 裸名幂等：已经是正确的 wire 名时不得改动
        assert_eq!(
            router.effective_wire_model("raccoon/sn-qwen4-max-p"),
            "raccoon/sn-qwen4-max-p"
        );
    }

    /// 测试：提供商名本身含 `/` 时按最长 `name/` 前缀匹配，不会切错提供商
    #[test]
    fn test_route_auto_select_provider_name_with_slash() {
        let mut router = ModelRouter::new();
        for (name, models) in [
            ("up", vec!["x".to_string()]),
            ("up/nested", vec!["m".to_string()]),
        ] {
            let mut provider_config = ProviderConfig::deepseek("test-key");
            provider_config.available_models = models;
            router.add_provider(
                name,
                Arc::new(MockProvider::with_config(provider_config, "m", "回复")),
                None,
            );
        }
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["up/nested/m".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "up/nested", "应匹配最长的提供商名前缀");
        assert_eq!(model, "m");
    }

    /// 测试：`provider/model` 形式的可用性校验（is_model_known / supports_images /
    /// resolve_provider_for_model）按前缀解析到对应提供商，供子代理模型校验、
    /// 运行时故障恢复与健康检查共用
    #[test]
    fn test_model_known_and_supports_images_with_prefix() {
        let mut router = ModelRouter::new();
        let mut provider_config = ProviderConfig::deepseek("test-key");
        provider_config.available_models = vec!["glm-4.7".to_string()];
        router.add_provider(
            "zhipu",
            Arc::new(MockProvider::with_config(
                provider_config,
                "glm-4.7",
                "回复",
            )),
            None,
        );

        assert!(router.is_model_known("zhipu/glm-4.7"));
        assert!(
            !router.is_model_known("scnet/glm-4.7"),
            "未注册提供商的前缀不算已知"
        );
        assert_eq!(
            router
                .resolve_provider_for_model("zhipu/glm-4.7")
                .map(|(p, m)| (p.as_str().to_string(), m)),
            Some(("zhipu".to_string(), "glm-4.7".to_string()))
        );
        // 图像能力由 provider 配置决定，这里只验证前缀形式能解析到提供商（Some）而非 None
        assert!(router.supports_images("zhipu/glm-4.7").is_some());
        assert!(router.supports_images("scnet/glm-4.7").is_none());
    }

    /// 回归：`supports_images` 必须与真实路由同口径。显式 `provider/model`
    /// 前缀指定的 provider，其图像能力不得被另一个「来者不拒」(available_models
    /// 为空) 的 provider 劫持。旧实现按 HashMap 顺序取首个 is_model_available
    /// 命中者，accept-all provider 会把带前缀的模型抢走，返回错误能力且跨进程漂移。
    #[test]
    fn test_supports_images_respects_explicit_prefix_over_accept_all() {
        let mut router = ModelRouter::new();

        // zhipu 显式声明 glm-4.7，且不支持图像。
        let mut zhipu_cfg = ProviderConfig::openai("k1");
        zhipu_cfg.available_models = vec!["glm-4.7".to_string()];
        zhipu_cfg.supports_images = false;
        router.add_provider(
            "zhipu",
            Arc::new(MockProvider::with_config(zhipu_cfg, "glm-4.7", "ok")),
            None,
        );

        // agg 来者不拒（available_models 为空），且支持图像。
        let mut agg_cfg = ProviderConfig::openai("k2");
        agg_cfg.available_models.clear();
        agg_cfg.supports_images = true;
        router.add_provider(
            "agg",
            Arc::new(MockProvider::with_config(agg_cfg, "any", "ok")),
            None,
        );

        // 显式前缀必须路由到 zhipu，能力为 false；不得被 agg 的 true 劫持。
        assert_eq!(
            router.supports_images("zhipu/glm-4.7"),
            Some(false),
            "显式前缀的能力应取自实际路由的 provider，而非 accept-all provider"
        );
        // 真实路由也应落到 zhipu，证明两者同口径。
        assert_eq!(
            router
                .resolve_provider_for_model("zhipu/glm-4.7")
                .map(|(p, _)| p),
            Some("zhipu".to_string())
        );
    }

    /// 测试：裸模型名（旧配置）仍按全串匹配路由；前缀未注册、前缀提供商
    /// 未声明该模型时按不可用处理，顺序链换下一项
    #[test]
    fn test_route_auto_select_prefix_fallback_and_bare_compat() {
        let mut router = ModelRouter::new();
        for (name, models) in [
            ("zhipu", vec!["glm-4.7".to_string()]),
            (
                "scnet",
                vec!["glm-4.7".to_string(), "scnet-pro".to_string()],
            ),
        ] {
            let mut provider_config = ProviderConfig::deepseek("test-key");
            provider_config.available_models = models;
            router.add_provider(
                name,
                Arc::new(MockProvider::with_config(
                    provider_config,
                    "glm-4.7",
                    "回复",
                )),
                None,
            );
        }
        router.set_user_override(Some(AUTO_MODEL_SELECT.to_string()));

        // 旧配置的裸模型名：仍按全串匹配（命中任一声明提供商即可）
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["glm-4.7".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        let (provider, model) = router.route("hi").unwrap();
        assert!(provider == "zhipu" || provider == "scnet");
        assert_eq!(model, "glm-4.7");

        // 前缀不是已注册提供商 → 该项不可用，换下一项
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["ghost/glm-4.7".to_string(), "scnet-pro".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "scnet");
        assert_eq!(model, "scnet-pro");
        let info = router.get_last_route_info().expect("应记录回退信息");
        assert!(info.fallback_occurred);

        // 前缀是已注册提供商但其未声明该模型 → 同样视为不可用，换下一项
        router.set_router_config(RouterConfig {
            auto_select_models: vec!["zhipu/scnet-pro".to_string(), "scnet-pro".to_string()],
            auto_fallback_model: String::new(),
            ..Default::default()
        });
        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "scnet");
        assert_eq!(model, "scnet-pro");
    }

    /// 测试：候选链去空值、去哨兵、去重复，兜底模型排在最后
    #[test]
    fn test_auto_select_candidates_cleaning() {
        let mut router = ModelRouter::new();
        router.set_router_config(RouterConfig {
            auto_select_models: vec![
                "model-a".to_string(),
                "".to_string(),
                "model-a".to_string(),
                AUTO_MODEL_SELECT.to_string(),
                "model-b".to_string(),
            ],
            auto_fallback_model: "model-b".to_string(),
            ..Default::default()
        });
        assert_eq!(
            router.auto_select_candidates(),
            vec!["model-a".to_string(), "model-b".to_string()]
        );
    }

    /// 测试：不设置 user_override 时，使用 RouterConfig 自动路由
    #[test]
    fn test_route_with_custom_config_no_override() {
        let mut router = ModelRouter::new();
        let mut config = ProviderConfig::deepseek("test-key");
        config.available_models = vec![
            "deepseek-v4-pro".to_string(),
            "deepseek-v4-flash".to_string(),
        ];
        let provider = MockProvider::with_config(config, "deepseek-v4-pro", "回复");
        router.add_provider("deepseek", Arc::new(provider), None);

        // 设置 RouterConfig 使用实际可用的模型
        router.set_router_config(RouterConfig {
            simple_model: "deepseek-v4-flash".to_string(),
            medium_model: "deepseek-v4-pro".to_string(),
            complex_model: "deepseek-v4-pro".to_string(),
            exploration_model: "deepseek-v4-flash".to_string(),
            user_override: None,
            ..Default::default()
        });

        // 简单任务应使用 simple_model
        let (_, model) = router.route("hi").unwrap();
        assert_eq!(model, "deepseek-v4-flash");

        // 复杂任务应使用 complex_model
        let (_, model) = router.route("帮我重构整个系统架构").unwrap();
        assert_eq!(model, "deepseek-v4-pro");
    }

    /// 测试：set_router_config 保留已设置的 user_override
    #[test]
    fn test_set_router_config_preserves_user_override() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "deepseek",
            Arc::new(MockProvider::new("deepseek-v4-flash", "回复")),
            None,
        );

        // 先设置 user_override
        router.set_user_override(Some("deepseek-v4-flash".to_string()));
        assert!(router.user_override().is_some());

        // 设置 RouterConfig 应保留 user_override
        router.set_router_config(RouterConfig {
            simple_model: "deepseek-v4-flash".to_string(),
            medium_model: "deepseek-v4-flash".to_string(),
            complex_model: "deepseek-v4-flash".to_string(),
            exploration_model: "deepseek-v4-flash".to_string(),
            user_override: None,
            ..Default::default()
        });

        // user_override 应仍然存在
        assert_eq!(
            router.user_override(),
            Some("deepseek-v4-flash".to_string())
        );
    }

    /// 测试：用户选中的模型不在任何提供商列表中时，必须记录回退信息
    /// （供上层向用户明确提示），而不是静默换成自动路由的模型。
    #[test]
    fn test_route_user_override_unknown_model_records_fallback() {
        let mut router = ModelRouter::new();
        let mut config = ProviderConfig::deepseek("test-key");
        config.available_models = vec!["deepseek-v4-flash".to_string()];
        router.add_provider(
            "deepseek",
            Arc::new(MockProvider::with_config(
                config,
                "deepseek-v4-flash",
                "回复",
            )),
            None,
        );
        router.set_router_config(RouterConfig {
            simple_model: "deepseek-v4-flash".to_string(),
            medium_model: "deepseek-v4-flash".to_string(),
            complex_model: "deepseek-v4-flash".to_string(),
            exploration_model: "deepseek-v4-flash".to_string(),
            user_override: None,
            ..Default::default()
        });
        router.set_user_override(Some("ghost-model".to_string()));

        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "deepseek");
        assert_eq!(model, "deepseek-v4-flash", "不可用时应回退到自动路由");

        let info = router.get_last_route_info().expect("应记录回退信息");
        assert!(info.fallback_occurred);
        assert_eq!(info.original_model, "ghost-model");
        assert_eq!(info.actual_model, "deepseek-v4-flash");
        assert_eq!(info.to_provider.as_deref(), Some("deepseek"));
        assert!(
            info.fallback_reason.contains("ghost-model"),
            "回退原因应包含原始模型: {}",
            info.fallback_reason
        );
    }

    /// 回归（2026-11-30 会话根因）：提供商连续失败进入冷却后，用户显式选择的
    /// 模型不得被判定为「不在任何已注册提供商的可用模型列表中」。否则每轮
    /// route() 都回退自动链，冷却到期又切回链首，形成模型来回跳。
    #[test]
    fn test_route_explicit_model_survives_provider_cooldown() {
        let provider_name = "cooldown-explicit-test";
        crate::provider_health::reset_provider(provider_name);

        let mut config = ProviderConfig::openai("mock-key");
        config.default_model = "auto/hy4flash".to_string();
        config.available_models = vec![
            "auto/hy4flash".to_string(),
            "loomy/deepseek-v4-flash-1017".to_string(),
        ];
        let mut router = ModelRouter::new();
        router.add_provider(
            provider_name,
            Arc::new(MockProvider::with_config(config, "auto/hy4flash", "回复")),
            None,
        );
        // 自动链配成会落到另一家（模拟冷却时旧实现的假回退）
        let mut other = ProviderConfig::openai("mock-key");
        other.default_model = "baidu/ernie-5.5-flash-preview:free".to_string();
        other.available_models = vec!["baidu/ernie-5.5-flash-preview:free".to_string()];
        router.add_provider(
            "cooldown-explicit-other",
            Arc::new(MockProvider::with_config(
                other,
                "baidu/ernie-5.5-flash-preview:free",
                "回复",
            )),
            None,
        );
        router.set_router_config(RouterConfig {
            auto_select_models: vec![
                format!("{provider_name}/auto/hy4flash"),
                "cooldown-explicit-other/baidu/ernie-5.5-flash-preview:free".to_string(),
            ],
            auto_fallback_model: "cooldown-explicit-other/baidu/ernie-5.5-flash-preview:free"
                .to_string(),
            ..Default::default()
        });
        router.set_user_override(Some(format!("{provider_name}/auto/hy4flash")));

        crate::provider_health::record_failure(provider_name);
        crate::provider_health::record_failure(provider_name);
        crate::provider_health::record_failure(provider_name);
        assert!(
            crate::provider_health::should_skip_provider(provider_name),
            "前置条件：提供商应处于冷却期"
        );

        let (provider, model) = router.route("hi").expect("显式模型必须仍可解析");
        assert_eq!(provider, provider_name);
        assert_eq!(model, "auto/hy4flash");
        assert!(
            router.get_last_route_info().is_none(),
            "显式选择不应产生任何回退提示"
        );

        crate::provider_health::reset_provider(provider_name);
        crate::provider_health::reset_provider("cooldown-explicit-other");
    }

    /// 同一场景换中文提供商名（`WY-国模按次/claude-haiku-5-5`），验证前缀解析
    /// 与冷却策略不依赖 ASCII 名称。
    #[test]
    fn test_route_explicit_model_survives_cooldown_for_chinese_provider() {
        let provider_name = "WY-国模按次";
        crate::provider_health::reset_provider(provider_name);

        let mut config = ProviderConfig::openai("mock-key");
        config.default_model = "claude-haiku-5-5".to_string();
        config.available_models = vec!["claude-haiku-5-5".to_string()];
        let mut router = ModelRouter::new();
        router.add_provider(
            provider_name,
            Arc::new(MockProvider::with_config(
                config,
                "claude-haiku-5-5",
                "回复",
            )),
            None,
        );
        router.set_user_override(Some(format!("{provider_name}/claude-haiku-5-5")));

        crate::provider_health::record_failure(provider_name);
        crate::provider_health::record_failure(provider_name);
        crate::provider_health::record_failure(provider_name);

        let (provider, model) = router.route("hi").expect("显式模型必须仍可解析");
        assert_eq!(provider, provider_name);
        assert_eq!(model, "claude-haiku-5-5");

        crate::provider_health::reset_provider(provider_name);
    }

    /// 自动恢复写入的 override **不是**用户显式选择：不得豁免冷却，也不得钉住
    /// 提供商。否则顺序链把模型切到刚超时冷却的网关后，下一轮会绕过健康门控
    /// 再打回同一个坏网关，失败后再次恢复——2026-11-30 21:53 会话里模型在
    /// magpie / OpenRouter 之间来回跳就是这条路径。
    #[test]
    fn test_auto_recovery_override_is_not_explicit_selection() {
        let cooling = "auto-recovery-cooling-test";
        let other = "auto-recovery-other-test";
        crate::provider_health::reset_provider(cooling);
        crate::provider_health::reset_provider(other);

        let mut cooling_config = ProviderConfig::openai("mock-key");
        cooling_config.default_model = "model-a".to_string();
        cooling_config.available_models = vec!["model-a".to_string()];
        let mut other_config = ProviderConfig::openai("mock-key");
        other_config.default_model = "model-a".to_string();
        other_config.available_models = vec!["model-a".to_string()];

        let mut router = ModelRouter::new();
        router.add_provider(
            cooling,
            Arc::new(MockProvider::with_config(cooling_config, "model-a", "回复")),
            None,
        );
        router.add_provider(
            other,
            Arc::new(MockProvider::with_config(other_config, "model-a", "回复")),
            None,
        );
        router.set_auto_recovery_override(Some(format!("{cooling}/model-a")));

        crate::provider_health::record_failure(cooling);
        crate::provider_health::record_failure(cooling);
        crate::provider_health::record_failure(cooling);
        assert!(
            crate::provider_health::should_skip_provider(cooling),
            "前置条件：恢复目标提供商应处于冷却期"
        );

        assert!(
            !router.has_explicit_user_model(),
            "自动恢复的 override 不是用户显式选择"
        );
        let (provider, model) = router.route("hi").expect("应回退到健康提供商");
        assert_eq!(
            provider, other,
            "自动恢复必须尊重冷却，不能在冷却期打回原提供商"
        );
        assert_eq!(model, "model-a");
        assert!(
            !router.should_pin_routed_provider(&provider),
            "自动恢复的结果不得钉住提供商"
        );

        // 对照：用户显式选择同一模型时仍享受两项特权
        router.set_user_override(Some(format!("{cooling}/model-a")));
        assert!(router.has_explicit_user_model());
        let (provider, _) = router.route("hi").expect("显式选择必须仍可解析");
        assert_eq!(provider, cooling, "显式选择不受提供商冷却拦截");
        assert!(
            router.should_pin_routed_provider(&provider),
            "显式选择必须钉住所选提供商"
        );

        crate::provider_health::reset_provider(cooling);
        crate::provider_health::reset_provider(other);
    }

    /// 克隆（子代理 / per-turn 副本）必须继承 override 的「显式/自动恢复」语义，
    /// 否则自动恢复出来的副本会重新获得显式特权。
    #[test]
    fn test_clone_preserves_override_explicitness() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "clone-explicit-test",
            Arc::new(MockProvider::new("m1", "回复")),
            None,
        );

        router.set_auto_recovery_override(Some("m1".to_string()));
        assert!(
            !router.clone().has_explicit_user_model(),
            "自动恢复语义必须随克隆保留"
        );

        router.set_user_override(Some("m1".to_string()));
        assert!(
            router.clone().has_explicit_user_model(),
            "显式选择语义必须随克隆保留"
        );
    }

    /// 命令临时换模型后的还原必须保持原语义：`/agent` 与自定义命令执行前保存
    /// override、执行后还原，若用 `set_user_override` 还原，会把自动恢复写入的
    /// 模型升级成「用户显式选择」，从此绕过提供商冷却。
    #[test]
    fn test_restore_user_override_keeps_auto_recovery_semantics() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "restore-semantics-test",
            Arc::new(MockProvider::new("m1", "回复")),
            None,
        );

        router.set_auto_recovery_override(Some("m1".to_string()));
        let saved_model = router.user_override();
        let saved_explicit = router.user_override_is_explicit();

        // 命令执行期间临时换成显式模型
        router.set_user_override(Some("m1".to_string()));
        assert!(router.has_explicit_user_model());

        router.restore_user_override(saved_model, saved_explicit);
        assert!(
            !router.user_override_is_explicit(),
            "还原自动恢复值后不得被标记为用户显式选择"
        );
        assert!(
            !router.has_explicit_user_model(),
            "还原后必须继续受提供商冷却约束"
        );

        // 对照：原本就是用户显式选择时，还原后仍保持显式
        router.set_user_override(Some("m1".to_string()));
        let saved_model = router.user_override();
        let saved_explicit = router.user_override_is_explicit();
        router.set_auto_recovery_override(Some("m2".to_string()));
        router.restore_user_override(saved_model, saved_explicit);
        assert!(
            router.has_explicit_user_model(),
            "用户显式选择在还原后必须仍是显式选择"
        );
    }

    /// 冷却期错误文案必须说「提供商冷却中」，不能误导成「模型不存在」。
    #[test]
    fn test_route_unknown_model_reports_cooldown_not_missing_model() {
        let provider_name = "cooldown-message-test";
        crate::provider_health::reset_provider(provider_name);

        let mut config = ProviderConfig::openai("mock-key");
        config.default_model = "m1".to_string();
        config.available_models = vec!["m1".to_string()];
        let mut router = ModelRouter::new();
        router.add_provider(
            provider_name,
            Arc::new(MockProvider::with_config(config, "m1", "回复")),
            None,
        );

        crate::provider_health::record_failure(provider_name);
        crate::provider_health::record_failure(provider_name);
        crate::provider_health::record_failure(provider_name);

        let err = router
            .find_provider_for_model(&format!("{provider_name}/not-listed"))
            .expect_err("目录里没有的模型仍应报错");
        let text = err.to_string();
        assert!(
            text.contains("冷却期"),
            "应提示提供商冷却而非模型不存在: {text}"
        );

        crate::provider_health::reset_provider(provider_name);
    }

    /// 测试：动态目录刷新出来的模型必须可被路由（下拉框会展示它们），
    /// 否则用户选中动态模型后会被静默替换成自动路由的结果。
    #[tokio::test]
    async fn test_route_user_override_dynamic_catalog_model() {
        let mut router = ModelRouter::new();
        let provider = CatalogProvider::new(&["static-a"], &["dyn-a"]);
        router.add_provider("p", Arc::new(provider), None);
        // 模拟前端刷新模型目录后再选择动态模型
        router.list_models_cached("p", false).await.unwrap();
        router.set_router_config(RouterConfig {
            simple_model: "static-a".to_string(),
            medium_model: "static-a".to_string(),
            complex_model: "static-a".to_string(),
            exploration_model: "static-a".to_string(),
            user_override: None,
            ..Default::default()
        });
        router.set_user_override(Some("dyn-a".to_string()));

        let (provider, model) = router.route("hi").unwrap();
        assert_eq!(provider, "p");
        assert_eq!(model, "dyn-a", "动态目录模型不应被静默替换");
        assert!(
            router.get_last_route_info().is_none(),
            "成功使用用户所选模型时不应记录回退"
        );
    }

    // =========================================================================
    // P1-1：动态模型目录刷新（TTL 缓存 / 强制刷新 / 失败回退 / Clone 共享）
    // =========================================================================

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// P1-1 测试用：统计 list_models 调用次数、可配置动态目录/失败行为的 provider
    struct CatalogProvider {
        config: ProviderConfig,
        call_count: Arc<AtomicUsize>,
        dynamic: Vec<String>,
        fail: bool,
    }

    impl CatalogProvider {
        fn new(static_models: &[&str], dynamic: &[&str]) -> Self {
            let mut config = ProviderConfig::openai("test-key");
            config.available_models = static_models.iter().map(|s| s.to_string()).collect();
            config.default_model = static_models
                .first()
                .copied()
                .unwrap_or_default()
                .to_string();
            Self {
                config,
                call_count: Arc::new(AtomicUsize::new(0)),
                dynamic: dynamic.iter().map(|s| s.to_string()).collect(),
                fail: false,
            }
        }

        fn failing(mut self) -> Self {
            self.fail = true;
            self
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for CatalogProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            Err(crate::error::ModelError::ApiError("not used".into()))
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }

        async fn list_models(&self) -> ModelResult<Vec<String>> {
            self.call_count.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                return Err(crate::error::ModelError::ApiError("boom".into()));
            }
            Ok(self.dynamic.clone())
        }
    }

    #[tokio::test]
    async fn test_p1_1_catalog_ttl_hit_avoids_refetch() {
        let mut router = ModelRouter::new();
        let provider = CatalogProvider::new(&["static-a"], &["dyn-a", "dyn-b"]);
        router.add_provider("p", Arc::new(provider), None);

        // 首次调用：发起动态拉取，返回「动态 ∪ 静态」并集，动态在前
        let first = router.list_models_cached("p", false).await.unwrap();
        assert_eq!(first, vec!["dyn-a", "dyn-b", "static-a"]);
        assert_eq!(
            router
                .get_provider("p")
                .unwrap()
                .config()
                .available_models
                .len(),
            1,
            "动态拉取不应回写污染静态 config"
        );

        // TTL 内第二次非强制调用：命中缓存，不再发起请求
        let second = router.list_models_cached("p", false).await.unwrap();
        assert_eq!(first, second);
        assert!(
            router.is_model_known("dyn-a"),
            "刷新发现的动态模型应被 is_model_known 识别"
        );
    }

    #[tokio::test]
    async fn test_p1_1_catalog_force_refresh_bypasses_ttl() {
        let mut router = ModelRouter::new();
        let provider = CatalogProvider::new(&[], &["dyn-a"]);
        let count = provider.call_count.clone();
        router.add_provider("p", Arc::new(provider), None);

        router.list_models_cached("p", false).await.unwrap();
        router.list_models_cached("p", false).await.unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 1, "TTL 内只应拉取一次");

        router.list_models_cached("p", true).await.unwrap();
        assert_eq!(
            count.load(Ordering::Relaxed),
            2,
            "force_refresh 必须绕过 TTL"
        );
    }

    #[tokio::test]
    async fn test_p1_1_catalog_fetch_error_falls_back_and_retries() {
        let mut router = ModelRouter::new();
        let provider = CatalogProvider::new(&["static-a"], &["dyn-a"]).failing();
        let count = provider.call_count.clone();
        router.add_provider("p", Arc::new(provider), None);

        // 拉取失败：回退静态列表，不抛错
        let models = router.list_models_cached("p", false).await.unwrap();
        assert_eq!(models, vec!["static-a"]);

        // 失败不写缓存：下次非强制调用仍会重新尝试拉取
        router.list_models_cached("p", false).await.unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 2);

        // 动态模型因从未成功拉取，不被识别
        assert!(!router.is_model_known("dyn-a"));
        assert!(router.is_model_known("static-a"));
    }

    #[tokio::test]
    async fn test_p1_1_catalog_unsupported_provider_uses_static() {
        let mut router = ModelRouter::new();
        // MockProvider 未覆盖 list_models（trait 默认返回 UnsupportedFeature）
        router.add_provider("p", Arc::new(MockProvider::new("m1", "hi")), None);

        let models = router.list_models_cached("p", false).await.unwrap();
        // 不支持动态目录时直接返回静态 available_models（openai 默认配置）
        assert_eq!(models, router.list_models("p").unwrap().to_vec());
        assert!(router.list_models_cached("missing", false).await.is_none());
    }

    #[tokio::test]
    async fn test_p1_1_catalog_union_dedup_dynamic_first() {
        let mut router = ModelRouter::new();
        // 动态/静态有重叠（配置污染或端点重复返回），需去重且动态在前
        let provider = CatalogProvider::new(&["shared", "static-only"], &["dyn-only", "shared"]);
        router.add_provider("p", Arc::new(provider), None);

        let models = router.list_models_cached("p", true).await.unwrap();
        assert_eq!(models, vec!["dyn-only", "shared", "static-only"]);
    }

    #[tokio::test]
    async fn test_p1_1_catalog_clone_shares_cache() {
        let mut router = ModelRouter::new();
        let provider = CatalogProvider::new(&["static-a"], &["dyn-a"]);
        let count = provider.call_count.clone();
        router.add_provider("p", Arc::new(provider), None);

        router.list_models_cached("p", false).await.unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 1);

        // 克隆体（子代理场景）共享缓存：TTL 内不再拉取
        let cloned = router.clone();
        let models = cloned.list_models_cached("p", false).await.unwrap();
        assert_eq!(models, vec!["dyn-a", "static-a"]);
        assert_eq!(
            count.load(Ordering::Relaxed),
            1,
            "Clone 必须共享动态目录缓存"
        );
    }

    #[tokio::test]
    async fn test_p1_1_refresh_catalog_all_and_single() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "a",
            Arc::new(CatalogProvider::new(&["sa"], &["da1", "da2"])),
            None,
        );
        router.add_provider("b", Arc::new(MockProvider::new("m1", "hi")), None);

        // 全量刷新：两个 provider 都在结果中，单 provider 失败（不支持）已隔离回退
        let all = router.refresh_catalog(None, true).await;
        assert_eq!(all.len(), 2);
        assert_eq!(all.get("a").unwrap(), &vec!["da1", "da2", "sa"]);
        assert!(all.contains_key("b"));

        // 指定 provider 刷新
        let single = router.refresh_catalog(Some("a"), false).await;
        assert_eq!(single.len(), 1);
        assert_eq!(single.get("a").unwrap(), &vec!["da1", "da2", "sa"]);

        // 未注册 provider → 空 map
        assert!(router.refresh_catalog(Some("nope"), true).await.is_empty());
    }

    // ═══ v1.0.536：显式 provider/ 前缀优先路由（选定模型必须真触达）═══
    //
    // 两类「带斜杠的模型名」必须区分（用户明确要求）：
    // 1. 设置页口径的限定值 `AGNES/agnes-3.0-flash`（= AGNES 提供商的
    //    agnes-3.0-flash）——第零轮按前缀解释、剥掉归属提供商前缀；
    // 2. 人工添加的**模型名本身**带提供商样式前缀（如 0.5折模型 下的
    //    `magpie/dots3/dots3-note-prev`）——那是名字的一部分，必须完整保留，
    //    绝不能被前缀解释劫持到前缀同名的其他提供商。

    /// 构造多提供商路由器（AGNES / justworker1 / 0.5折模型 / magpie）
    fn prefix_priority_router(agnes_knows_bare: bool) -> ModelRouter {
        let mut agnes_cfg = ProviderConfig::openai("mock-key");
        // available_models 为空 = 来者不拒（transport.rs 语义），default_model 也会参与
        // 认领——不认领场景两者都必须显式错开
        let agnes_model = if agnes_knows_bare {
            "agnes-3.0-flash"
        } else {
            "unrelated-model"
        };
        agnes_cfg.default_model = agnes_model.to_string();
        agnes_cfg.available_models = vec![agnes_model.to_string()];

        let mut gw_cfg = ProviderConfig::openai("mock-key");
        gw_cfg.default_model = "AGNES/agnes-3.0-flash".to_string();
        gw_cfg.available_models = vec!["AGNES/agnes-3.0-flash".to_string()];

        // 人工添加场景：0.5折模型 的目录里登记了带前缀的**完整模型名**
        let mut discount_cfg = ProviderConfig::openai("mock-key");
        discount_cfg.default_model = "magpie/dots3/dots3-note-prev".to_string();
        discount_cfg.available_models = vec!["magpie/dots3/dots3-note-prev".to_string()];

        // magpie 提供商认领剥掉自己前缀后的裸名（最坏的劫持前提）
        let mut magpie_cfg = ProviderConfig::openai("mock-key");
        magpie_cfg.default_model = "dots3/dots3-note-prev".to_string();
        magpie_cfg.available_models = vec!["dots3/dots3-note-prev".to_string()];

        let mut router = ModelRouter::new();
        router.add_provider(
            "AGNES",
            Arc::new(MockProvider::with_config(
                agnes_cfg,
                "agnes-3.0-flash",
                "from-agnes",
            )),
            None,
        );
        router.add_provider(
            "justworker1",
            Arc::new(MockProvider::with_config(
                gw_cfg,
                "AGNES/agnes-3.0-flash",
                "from-gw",
            )),
            None,
        );
        router.add_provider(
            "0.5折模型",
            Arc::new(MockProvider::with_config(
                discount_cfg,
                "magpie/dots3/dots3-note-prev",
                "from-discount",
            )),
            None,
        );
        router.add_provider(
            "magpie",
            Arc::new(MockProvider::with_config(
                magpie_cfg,
                "dots3/dots3-note-prev",
                "from-magpie",
            )),
            None,
        );
        router.set_default_provider("AGNES");
        router
    }

    /// 回归（v1.0.535 会话实测）：限定值 `AGNES/agnes-3.0-flash` 必须按前缀解释、
    /// 剥前缀路由到 AGNES 提供商——即便整串被 justworker1 认领（配置污染），
    /// 用户的显式意图也高于污染口径，选定模型必须真触达。
    #[test]
    fn find_provider_for_model_prefers_explicit_prefix() {
        let router = prefix_priority_router(true);
        let (provider, wire) = router
            .find_provider_for_model("AGNES/agnes-3.0-flash")
            .expect("前缀提供商认领裸名时应路由成功");
        assert_eq!(provider, "AGNES", "必须路由到前缀指向的提供商");
        assert_eq!(wire, "agnes-3.0-flash", "wire 名必须是剥前缀后的裸名");
    }

    /// 回归（用户 11-02 要求）：人工添加的模型名本身带提供商样式前缀时，
    /// 限定值剥掉的只是**归属提供商**自己的前缀，其余部分是模型身份、
    /// 必须完整保留——即便前缀同名的其他提供商认领剥后的裸名（最坏前提），
    /// 也不得劫持。
    #[test]
    fn find_provider_for_model_preserves_manual_prefixed_name() {
        let router = prefix_priority_router(true);
        let (provider, wire) = router
            .find_provider_for_model("0.5折模型/magpie/dots3/dots3-note-prev")
            .expect("人工添加的带前缀模型名应路由成功");
        assert_eq!(provider, "0.5折模型", "必须路由到模型登记所属的提供商");
        assert_eq!(
            wire, "magpie/dots3/dots3-note-prev",
            "人工前缀是模型身份的一部分，wire 名必须完整保留"
        );
    }

    /// 前缀提供商不认领裸名时，第零轮跳过、回退到整串认领者（兼容旧行为）
    #[test]
    fn find_provider_for_model_falls_back_to_full_string_claimer_without_prefix_claim() {
        let router = prefix_priority_router(false);
        let (provider, wire) = router
            .find_provider_for_model("AGNES/agnes-3.0-flash")
            .expect("整串认领者应接手");
        assert_eq!(provider, "justworker1");
        assert_eq!(wire, "AGNES/agnes-3.0-flash", "整串认领按原样发送");
    }

    /// 回归（11-16 缓存审计）：同一模型被多个 provider 认领时，解析结果必须
    /// 确定性（按名称排序），不能随 HashMap 的 RandomState 遍历顺序漂移。
    /// 漂移会让同一会话的请求在两次启动间落到不同网关，而不同网关的
    /// prompt cache 命名空间彼此独立 → 每次切换都整段冷启动。
    #[test]
    fn find_provider_for_model_is_deterministic_for_duplicate_claims() {
        fn build(order: [(&str, &str); 2]) -> ModelRouter {
            let mut router = ModelRouter::new();
            for (name, model) in order {
                let mut cfg = ProviderConfig::openai("mock-key");
                cfg.default_model = model.to_string();
                cfg.available_models = vec![model.to_string()];
                router.add_provider(
                    name.to_string(),
                    Arc::new(MockProvider::with_config(cfg, model, "ok")),
                    None,
                );
            }
            router
        }

        // 两种插入顺序都必须解析到同一个（按名称排序后的第一个）提供商
        let forward = build([("zeta", "shared-model"), ("alpha", "shared-model")]);
        let reverse = build([("alpha", "shared-model"), ("zeta", "shared-model")]);
        for router in [&forward, &reverse] {
            let (provider, wire) = router
                .find_provider_for_model("shared-model")
                .expect("至少一个 provider 认领，解析应成功");
            assert_eq!(provider, "alpha", "重复认领必须确定性选择（名称序）");
            assert_eq!(wire, "shared-model", "wire 名保持模型身份不变");
        }
    }

    /// 回归（11-16 缓存审计）：`available_models` 为空 = 来者不拒的 provider
    /// 不得劫持「显式登记了该模型」的 provider（旧实现按 HashMap 顺序可能
    /// 由来者不拒者先命中，请求被送到错误的 base_url）。
    #[test]
    fn find_provider_for_model_prefers_explicit_list_over_accept_all() {
        let mut wild_cfg = ProviderConfig::openai("mock-key");
        wild_cfg.default_model = "wild-default".to_string();
        // available_models 为空 → is_model_available 对任何模型都为 true

        let mut listed_cfg = ProviderConfig::openai("mock-key");
        listed_cfg.default_model = "m1".to_string();
        listed_cfg.available_models = vec!["m1".to_string()];

        let mut router = ModelRouter::new();
        router.add_provider(
            "a-wild".to_string(),
            Arc::new(MockProvider::with_config(wild_cfg, "wild-default", "ok")),
            None,
        );
        router.add_provider(
            "z-listed".to_string(),
            Arc::new(MockProvider::with_config(listed_cfg, "m1", "ok")),
            None,
        );

        let (provider, wire) = router.find_provider_for_model("m1").expect("解析应成功");
        assert_eq!(provider, "z-listed", "显式登记优先于来者不拒");
        assert_eq!(wire, "m1");
    }
}

/// `chat_stream_for_model` / `chat_for_model` 是「不经 route()」的直接调用入口
/// （子代理链路）。它们必须与 route() 用同一套 `provider/` 前缀解析，否则同一个
/// 保存值在父会话能跑通、在子代理却把带前缀的名字原样发给 API。
#[cfg(test)]
mod direct_call_prefix_tests {
    use super::*;
    use crate::error::ModelError;
    use crate::provider::{ModelProvider, ProviderConfig, ProviderType};
    use crate::types::{ChatMessage, ChatStreamChunk, DeltaMessage, StreamChoice};

    /// 记录每次收到的 request.model 的探针 provider；可指定是否实现流式。
    struct ProbeProvider {
        config: ProviderConfig,
        streaming: bool,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl ProbeProvider {
        fn new(available: &[&str], streaming: bool) -> Self {
            let seen = Arc::new(Mutex::new(Vec::new()));
            Self {
                config: ProviderConfig {
                    default_model: available.first().map(|m| m.to_string()).unwrap_or_default(),
                    available_models: available.iter().map(|m| m.to_string()).collect(),
                    ..ProviderConfig::openai("mock-key")
                },
                streaming,
                seen,
            }
        }

        fn with_empty_catalog(streaming: bool) -> Self {
            let seen = Arc::new(Mutex::new(Vec::new()));
            Self {
                config: ProviderConfig {
                    default_model: "auto/hy4free".to_string(),
                    available_models: Vec::new(),
                    ..ProviderConfig::openai("mock-key")
                },
                streaming,
                seen,
            }
        }

        fn models(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for ProbeProvider {
        async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
            self.seen.lock().unwrap().push(request.model.clone());
            Ok(ChatResponse {
                capture: Default::default(),
                id: "probe-id".to_string(),
                model: request.model.clone(),
                choices: vec![crate::types::Choice {
                    index: 0,
                    message: ChatMessage::assistant("from-probe"),
                    finish_reason: "stop".to_string(),
                }],
                usage: crate::types::Usage::default(),
                thinking: None,
            })
        }

        async fn chat_stream(
            &self,
            request: ChatRequest,
        ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
        {
            if !self.streaming {
                return Err(ModelError::UnsupportedFeature("流式输出".to_string()));
            }
            self.seen.lock().unwrap().push(request.model.clone());
            let chunk = ChatStreamChunk {
                capture_warnings: Vec::new(),
                capture_logprob_mode: None,
                prompt_token_ids: None,
                completion_token_ids: None,
                per_token_logps: None,
                id: "probe-id".to_string(),
                model: request.model.clone(),
                choices: vec![StreamChoice {
                    index: 0,
                    delta: DeltaMessage {
                        content: Some("from-probe".to_string()),
                        tool_calls: None,
                        thinking: None,
                        reasoning_content: None,
                    },
                    finish_reason: Some("stop".to_string()),
                }],
                usage: None,
                thinking_signature: None,
            };
            Ok(Box::new(futures::stream::iter(vec![Ok(chunk)])))
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    fn probe(streaming: bool, available: &[&str]) -> Arc<ProbeProvider> {
        Arc::new(ProbeProvider::new(available, streaming))
    }

    fn request(model: &str) -> ChatRequest {
        ChatRequest::new(model, vec![ChatMessage::user("只读任务：回答 ok")])
    }

    /// 显式前缀优先于「整串被别的提供商认领」：带前缀的保存值必须剥掉归属提供商
    /// 自己的前缀后发给该提供商，污染提供商一律不得接手。
    #[tokio::test]
    async fn stream_for_model_sends_bare_wire_to_prefixed_provider() {
        let owner = probe(true, &["auto/hy4free"]);
        let hijack = probe(true, &["dcpp1-owner/auto/hy4free"]);
        let mut router = ModelRouter::new();
        router.add_provider("dcpp1-owner", owner.clone(), None);
        router.add_provider("dcpp1-hijack", hijack.clone(), None);
        router.set_default_provider("dcpp1-owner");

        let mut stream = router
            .chat_stream_for_model(request("dcpp1-owner/auto/hy4free"))
            .await
            .expect("显式前缀应解析成功");
        use futures::StreamExt;
        while stream.next().await.is_some() {}

        assert_eq!(
            owner.models(),
            vec!["auto/hy4free".to_string()],
            "提供商必须收到剥掉自己前缀后的裸名"
        );
        assert_eq!(hijack.models(), Vec::<String>::new(), "污染提供商不得接手");
    }

    /// 人工添加的模型名本身带「提供商样式」前缀时，剥掉的只是归属提供商自己的
    /// 前缀，其余部分是模型身份，必须完整送达；同名前缀的其他提供商不得劫持。
    #[tokio::test]
    async fn stream_for_model_preserves_manual_prefixed_model_identity() {
        let shop = probe(true, &["magpie/dots3/dots3-note-prev"]);
        let magpie = probe(true, &["dots3/dots3-note-prev"]);
        let mut router = ModelRouter::new();
        router.add_provider("dcpp2-shop", shop.clone(), None);
        router.add_provider("dcpp2-magpie", magpie.clone(), None);
        router.set_default_provider("dcpp2-shop");

        let mut stream = router
            .chat_stream_for_model(request("dcpp2-shop/magpie/dots3/dots3-note-prev"))
            .await
            .expect("人工添加的带前缀模型名应解析成功");
        use futures::StreamExt;
        while stream.next().await.is_some() {}

        assert_eq!(
            shop.models(),
            vec!["magpie/dots3/dots3-note-prev".to_string()],
            "只剥归属提供商前缀，模型身份必须完整保留"
        );
        assert_eq!(
            magpie.models(),
            Vec::<String>::new(),
            "同名前缀提供商不得劫持"
        );
    }

    /// available_models 为空 = 该提供商认领一切（transport 默认实现）。此时带前缀
    /// 的保存值会被「整串认领」，路由层不做解析就原样发出去——网关实测
    /// `magpie/auto/hy4free` → 404、`auto/hy4free` → 200。这条是线上 404 的真实形态。
    #[tokio::test]
    async fn stream_for_model_strips_prefix_when_available_models_is_empty() {
        let any = Arc::new(ProbeProvider::with_empty_catalog(true));
        let mut router = ModelRouter::new();
        router.add_provider("dcpp3-any", any.clone(), None);
        router.set_default_provider("dcpp3-any");

        let mut stream = router
            .chat_stream_for_model(request("dcpp3-any/auto/hy4free"))
            .await
            .expect("空目录提供商应按前缀认领裸名");
        use futures::StreamExt;
        while stream.next().await.is_some() {}

        assert_eq!(
            any.models(),
            vec!["auto/hy4free".to_string()],
            "空 available_models 不得成为「带前缀原样发送」的理由"
        );
    }

    /// 非流式回退路径（provider 未实现 chat_stream 时子代理会走这里）同样必须剥前缀。
    #[tokio::test]
    async fn chat_for_model_strips_prefix_on_non_streaming_fallback() {
        let owner = probe(false, &["auto/hy4free"]);
        let hijack = probe(false, &["dcpp4-owner/auto/hy4free"]);
        let mut router = ModelRouter::new();
        router.add_provider("dcpp4-owner", owner.clone(), None);
        router.add_provider("dcpp4-hijack", hijack.clone(), None);
        router.set_default_provider("dcpp4-owner");

        let resp = router
            .chat_for_model(request("dcpp4-owner/auto/hy4free"))
            .await
            .expect("非流式回退应解析成功");

        assert_eq!(
            owner.models(),
            vec!["auto/hy4free".to_string()],
            "非流式回退也必须发给 API 裸名"
        );
        assert_eq!(hijack.models(), Vec::<String>::new());
        assert_eq!(resp.model, "auto/hy4free");
    }

    /// 前缀不是已注册提供商（如 openrouter 的 `deepseek/deepseek-chat`）时按
    /// 完整模型名处理，原样送达——不得被「剥前缀」误伤。
    #[tokio::test]
    async fn stream_for_model_leaves_unregistered_prefix_verbatim() {
        let gw = probe(true, &["deepseek/deepseek-chat"]);
        let mut router = ModelRouter::new();
        router.add_provider("dcpp5-gw", gw.clone(), None);
        router.set_default_provider("dcpp5-gw");

        let mut stream = router
            .chat_stream_for_model(request("deepseek/deepseek-chat"))
            .await
            .expect("整串认领应路由成功");
        use futures::StreamExt;
        while stream.next().await.is_some() {}

        assert_eq!(
            gw.models(),
            vec!["deepseek/deepseek-chat".to_string()],
            "非提供商前缀必须原样保留"
        );
    }

    /// 接线回归（2026-11-30 模型反复切换）：`route_and_chat` 拿到 `route()` 结果后
    /// 必须把请求交给选出的提供商，不能再进 `chat_with_fallback` → `chat_with_model`
    /// 按名称排序重新挑候选。两个提供商都认领同一裸模型时，旧实现会把显式选择
    /// `pin-owner/auto/hy4free` 改派给排序更靠前的 `pin-hijack`。
    #[tokio::test]
    async fn route_and_chat_pins_explicit_provider_without_reassignment() {
        let owner_name = "dcpp6-owner";
        let hijack_name = "dcpp6-hijack";
        crate::provider_health::reset_provider(owner_name);
        crate::provider_health::reset_provider(hijack_name);

        let owner = probe(false, &["auto/hy4free"]);
        let hijack = probe(false, &["auto/hy4free"]);
        let mut router = ModelRouter::new();
        router.add_provider(owner_name.to_string(), owner.clone(), None);
        router.add_provider(hijack_name.to_string(), hijack.clone(), None);
        router.set_default_provider(hijack_name);
        router.set_user_override(Some(format!("{owner_name}/auto/hy4free")));

        let response = router
            .route_and_chat("hi", request("ignored"))
            .await
            .expect("显式选择应路由成功");

        assert_eq!(response.model, "auto/hy4free");
        assert_eq!(
            owner.models(),
            vec!["auto/hy4free".to_string()],
            "请求必须送达用户显式选择的提供商"
        );
        assert_eq!(
            hijack.models(),
            Vec::<String>::new(),
            "不得按 HashMap 顺序改派给同模型的其他提供商"
        );
    }

    /// 同上，但所选提供商处于冷却期：显式选择仍须真正触达该提供商，
    /// 而不是被 `chat_with_model` 的健康门控改写。
    #[tokio::test]
    async fn route_and_chat_pins_explicit_provider_during_cooldown() {
        let owner_name = "dcpp7-owner";
        let hijack_name = "dcpp7-hijack";
        crate::provider_health::reset_provider(owner_name);
        crate::provider_health::reset_provider(hijack_name);

        let owner = probe(false, &["auto/hy4free"]);
        let hijack = probe(false, &["auto/hy4free"]);
        let mut router = ModelRouter::new();
        router.add_provider(owner_name.to_string(), owner.clone(), None);
        router.add_provider(hijack_name.to_string(), hijack.clone(), None);
        router.set_default_provider(hijack_name);
        router.set_user_override(Some(format!("{owner_name}/auto/hy4free")));

        crate::provider_health::record_failure(owner_name);
        crate::provider_health::record_failure(owner_name);
        crate::provider_health::record_failure(owner_name);
        assert!(
            crate::provider_health::should_skip_provider(owner_name),
            "前置条件：提供商应处于冷却期"
        );

        router
            .route_and_chat("hi", request("ignored"))
            .await
            .expect("冷却期内的显式选择仍应触达所选提供商");

        assert_eq!(
            owner.models(),
            vec!["auto/hy4free".to_string()],
            "冷却期不得把显式选择改写成其他提供商"
        );
        assert_eq!(hijack.models(), Vec::<String>::new());

        crate::provider_health::reset_provider(owner_name);
    }

    /// 流式路径同一接线：`route_and_chat_stream` 也不得二次改派。
    #[tokio::test]
    async fn route_and_chat_stream_pins_explicit_provider_without_reassignment() {
        use futures::StreamExt;

        let owner_name = "dcpp8-owner";
        let hijack_name = "dcpp8-hijack";
        crate::provider_health::reset_provider(owner_name);
        crate::provider_health::reset_provider(hijack_name);

        let owner = probe(true, &["auto/hy4free"]);
        let hijack = probe(true, &["auto/hy4free"]);
        let mut router = ModelRouter::new();
        router.add_provider(owner_name.to_string(), owner.clone(), None);
        router.add_provider(hijack_name.to_string(), hijack.clone(), None);
        router.set_default_provider(hijack_name);
        router.set_user_override(Some(format!("{owner_name}/auto/hy4free")));

        let mut stream = router
            .route_and_chat_stream("hi", request("ignored"))
            .await
            .expect("显式选择的流式路由应成功");
        while stream.next().await.is_some() {}

        assert_eq!(
            owner.models(),
            vec!["auto/hy4free".to_string()],
            "流式请求必须送达用户显式选择的提供商"
        );
        assert_eq!(hijack.models(), Vec::<String>::new());
    }

    /// 冷却降级轮（所有认领者都在冷却期）也必须剥掉显式前缀再发 API：
    /// 目录里同时登记 `magpie/...` 带前缀项时，降级轮会把整串当 wire 名，
    /// 网关 404 → 下一轮归一成裸名 → 一次真实「模型已切换」。
    ///
    /// 注意：显式选择（`allow_cooling_provider=true`）才走降级；自动选路在冷却期
    /// 必须报「冷却中」，否则 route() 选出的 A 会被 chat_with_model 跳过、
    /// 实际请求落到 B，每轮制造一次假的模型切换。
    #[tokio::test]
    async fn cooling_fallback_strips_explicit_prefix_before_calling_api() {
        let name = "dcpp9-owner";
        crate::provider_health::reset_provider(name);

        let owner = probe(false, &["auto/hy4flash", "dcpp9-owner/auto/hy4flash"]);
        let mut router = ModelRouter::new();
        router.add_provider(name.to_string(), owner.clone(), None);
        router.set_default_provider(name);

        crate::provider_health::record_failure(name);
        crate::provider_health::record_failure(name);
        crate::provider_health::record_failure(name);
        assert!(
            crate::provider_health::should_skip_provider(name),
            "前置条件：提供商应处于冷却期"
        );

        // 显式选择口径（allow_cooling_provider=true）：走第二轮降级；发出去的必须是裸名。
        let (provider, wire) = router
            .find_provider_for_model_with_policy("dcpp9-owner/auto/hy4flash", true)
            .expect("显式选择的冷却降级应返回候选");
        assert_eq!(provider, name);
        assert_eq!(wire, "auto/hy4flash", "降级不得把提供商前缀发去 API");

        // 自动选路口径（allow_cooling_provider=false）：不得降级使用冷却中的提供商。
        let err = router
            .find_provider_for_model("dcpp9-owner/auto/hy4flash")
            .expect_err("自动选路不应降级到冷却中的提供商");
        assert!(
            err.to_string().contains("冷却期"),
            "应如实报冷却中，而不是返回一个随后被 chat_with_model 跳过的候选: {err}"
        );

        crate::provider_health::reset_provider(name);
    }

    /// 默认提供商兜底轮不得把「本提供商自己的前缀」原样发出（2026-11-30
    /// 21:55–21:57 会话）：污染目录里同时有 `x` 与 `provider/x` 时，
    /// `normalize_provider_default_model` 的 contains 早退会让带前缀值直达网关，
    /// 响应 model_name 也是带前缀值，下一轮 route() 又给裸名 → 每轮
    /// 「模型已切换」前缀/裸名横跳。
    #[tokio::test]
    async fn default_provider_fallback_strips_own_prefix_even_when_listed() {
        let name = "dcpp10-owner";
        crate::provider_health::reset_provider(name);

        let owner = probe(false, &["auto/hy4flash", "dcpp10-owner/auto/hy4flash"]);
        let mut router = ModelRouter::new();
        router.add_provider(name.to_string(), owner.clone(), None);
        router.set_default_provider(name);

        // 无用户指定模型、默认路由模型为空 → fallback_to_default_provider
        let (provider, wire) = router.route("hi").expect("默认兜底应成功");
        assert_eq!(provider, name);
        assert_eq!(
            wire, "auto/hy4flash",
            "默认兜底轮不得把本提供商前缀当真名发 API"
        );

        // 裸名不在目录、只有带前缀形态时（0.5折 `magpie/dots3/…` 一类），
        // 前缀即身份，必须原样保留。
        let only_prefixed = "dcpp11-owner";
        crate::provider_health::reset_provider(only_prefixed);
        let prefixed = probe(false, &["dcpp11-owner/magpie/dots3/dots3-note-prev"]);
        let mut router = ModelRouter::new();
        router.add_provider(only_prefixed.to_string(), prefixed.clone(), None);
        router.set_default_provider(only_prefixed);

        let (_, wire) = router.route("hi").expect("默认兜底应成功");
        assert_eq!(
            wire, "dcpp11-owner/magpie/dots3/dots3-note-prev",
            "目录只有带前缀形态时不得凭前缀猜测剥离"
        );
    }

    /// 回归（2026-11-30 会话「模型不断切换」的同源缺陷）：`chat_with_model`
    /// 是 `route()` 之后的**第二次**选路，`providers` 是 HashMap，若按遍历
    /// 顺序挑候选，同一裸模型在多个认领者之间每轮可能落到不同网关（prompt
    /// cache 命名空间互不共享，且回退提示与真实落点不一致）。
    #[tokio::test]
    async fn chat_with_model_picks_claiming_provider_deterministically() {
        // 目录里同时登记裸名的两个提供商：名称排序靠前者必须稳定胜出。
        let first = probe(false, &["shared/model-x"]);
        let second = probe(false, &["shared/model-x"]);
        let mut router = ModelRouter::new();
        router.add_provider("dcpp12-a-first", first.clone(), None);
        router.add_provider("dcpp12-b-second", second.clone(), None);
        router.set_default_provider("dcpp12-b-second");

        for _ in 0..3 {
            let response = router
                .chat_with_model(request("shared/model-x"))
                .await
                .expect("模型应能路由");
            assert_eq!(response.model, "shared/model-x");
        }

        assert_eq!(
            first.models(),
            vec!["shared/model-x".to_string(); 3],
            "多个认领者必须按名称确定性选路，不得随 HashMap 顺序漂移"
        );
        assert_eq!(
            second.models(),
            Vec::<String>::new(),
            "排序靠后的认领者不应被随机选中"
        );
    }

    /// 流式候选链同理：`chat_stream_for_model` 的故障转移顺序也必须确定。
    #[tokio::test]
    async fn stream_for_model_candidates_are_deterministically_ordered() {
        use futures::StreamExt;

        let first = probe(true, &["shared/model-y"]);
        let second = probe(true, &["shared/model-y"]);
        let mut router = ModelRouter::new();
        router.add_provider("dcpp13-a-first", first.clone(), None);
        router.add_provider("dcpp13-b-second", second.clone(), None);
        router.set_default_provider("dcpp13-b-second");

        for _ in 0..3 {
            let mut stream = router
                .chat_stream_for_model(request("shared/model-y"))
                .await
                .expect("流式模型应能路由");
            while stream.next().await.is_some() {}
        }

        assert_eq!(
            first.models(),
            vec!["shared/model-y".to_string(); 3],
            "流式候选链首必须稳定"
        );
        assert_eq!(second.models(), Vec::<String>::new());
    }

    /// 回归（2026-11-30 模型反复切换）：`route()` 按「显式登记 → 动态目录 →
    /// 来者不拒」分层挑首选，而 `chat_with_model` / `chat_stream_for_model` 是同一
    /// 轮的第二次选路。只按名称排序时，名称更靠前的「来者不拒」空目录网关会抢走
    /// 显式登记者：route() 报 A、请求实际落 B，响应模型被记为 B，下一轮又从 A
    /// 开始——用户看到的就是每轮来回切换。三处必须落到同一个提供商。
    #[tokio::test]
    async fn route_and_chat_agree_on_tiered_candidate_order() {
        use futures::StreamExt;

        let accept_all_name = "dcpp14-a-accept-all";
        let listed_name = "dcpp14-z-listed";
        crate::provider_health::reset_provider(accept_all_name);
        crate::provider_health::reset_provider(listed_name);

        let accept_all = Arc::new(ProbeProvider::with_empty_catalog(true));
        let listed = probe(true, &["shared/model-z"]);
        let mut router = ModelRouter::new();
        router.add_provider(accept_all_name.to_string(), accept_all.clone(), None);
        router.add_provider(listed_name.to_string(), listed.clone(), None);
        router.set_default_provider(accept_all_name);
        router.set_user_override(Some("shared/model-z".to_string()));

        let (provider, wire) = router.route("hi").expect("显式模型应路由成功");
        assert_eq!(provider, listed_name, "显式登记必须优先于来者不拒");
        assert_eq!(wire, "shared/model-z");

        let response = router
            .chat_with_model(request("shared/model-z"))
            .await
            .expect("非流式请求应成功");
        assert_eq!(response.model, "shared/model-z");
        assert_eq!(
            listed.models(),
            vec!["shared/model-z".to_string()],
            "第二次选路必须与 route() 落到同一个显式登记者"
        );
        assert_eq!(
            accept_all.models(),
            Vec::<String>::new(),
            "来者不拒的空目录网关不得劫持显式登记的模型"
        );

        let mut stream = router
            .chat_stream_for_model(request("shared/model-z"))
            .await
            .expect("流式请求应成功");
        while stream.next().await.is_some() {}
        assert_eq!(
            listed.models(),
            vec!["shared/model-z".to_string(); 2],
            "流式候选链首同样必须是显式登记者"
        );
        assert_eq!(accept_all.models(), Vec::<String>::new());
    }

    /// 存量污染目录经 sanitize 后，`api_model_name` 必须把带前缀保存值归一成裸名：
    /// 这是 `normalize_claimed_model` 保持「认领优先」仍能消除抖动的前提——
    /// 认领优先只在目录本身干净时成立。
    #[test]
    fn api_model_name_strips_prefix_after_catalog_sanitize() {
        let mut router = ModelRouter::new();
        router.add_provider(
            "magpie",
            probe(
                false,
                &["workbuddy-ai/gpt-6.2-sol", "workbuddy-ai/hy4flash-free"],
            ),
            None,
        );

        assert_eq!(
            router.api_model_name("magpie/workbuddy-ai/gpt-6.2-sol"),
            "workbuddy-ai/gpt-6.2-sol"
        );
        assert_eq!(
            router.api_model_name("magpie/workbuddy-ai/hy4flash-free"),
            "workbuddy-ai/hy4flash-free"
        );
    }
}
