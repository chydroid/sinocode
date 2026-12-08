// =============================================================================
// SinoCode Models - 提供商：Anthropic 提供商
// =============================================================================

use super::*;

/// Anthropic 1 小时缓存 TTL 所需的 beta 标识。
///
/// `cache_control.ttl = "1h"` 只对开通了 extended cache TTL 的账号/模型生效；
/// 缺少该 beta 权限时 API 返回 400。请求头形如
/// `anthropic-beta: extended-cache-ttl-2025-04-11`。
const EXTENDED_CACHE_TTL_BETA: &str = "extended-cache-ttl-2025-04-11";

/// Anthropic API 提供商
///
/// 支持 Anthropic 的 Messages API。
/// 注意：Anthropic API 的请求格式与 OpenAI 略有不同，需要适配。
pub struct AnthropicProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,

    /// 构造 client 时设置的 default_headers 快照。
    ///
    /// `request_with_retry` 重试会切到不带 default_headers 的 fresh client，
    /// 必须把这份头显式烘焙进每次 Request，否则重试请求会丢失认证信息。
    default_headers: reqwest::header::HeaderMap,

    /// 1 小时缓存 TTL 是否仍然可用。
    ///
    /// `cache_control.ttl = "1h"` 需要账号具备 `extended-cache-ttl` beta 权限，
    /// 未开通时 Anthropic 直接返回 400。一旦确认被拒即置 false，此后所有请求
    /// 都按默认 5 分钟 TTL 构造，避免每轮都白跑一次 400 往返。
    cache_ttl_1h_ok: AtomicBool,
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

        // 使用共享 HTTP 客户端配置（HTTP/2 keepalive + 连接池）
        let client = build_shared_client_builder()
            .default_headers(headers.clone())
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self {
            config,
            client,
            default_headers: headers,
            cache_ttl_1h_ok: AtomicBool::new(true),
        })
    }

    /// 把思考预算与 `max_tokens` 调整为彼此兼容的一对值。
    ///
    /// Anthropic 要求 `budget_tokens < max_tokens`（思考预算计入输出额度），
    /// 且 `budget_tokens` 有最小值下限。上游（core 的 `effective_thinking_config`）
    /// 已按模型输出上限夹过一次，这里是**协议层最后一道保险**：调用方可能直接
    /// 构造请求（测试、子代理、未来新增入口），不能假定上游一定会夹。
    ///
    /// 返回 `(max_tokens, budget)`，两者同为 `None` 表示不启用思考。
    fn reconcile_thinking_limits(
        max_tokens: Option<u32>,
        thinking: Option<&ExtendedThinkingConfig>,
    ) -> (u32, Option<u32>) {
        let max_tokens = max_tokens.unwrap_or(4096);
        let Some(cfg) = thinking.filter(|c| c.enabled) else {
            return (max_tokens, None);
        };
        let desired = cfg
            .budget_tokens
            .unwrap_or_else(|| ExtendedThinkingConfig::default_budget_for_level(&cfg.effort_level));
        // 下限 1024（Anthropic 对 thinking 预算的最低要求）；上限 = max_tokens - 1。
        // 若 max_tokens 本身太小（< 1025），放大 max_tokens 而不是压低预算——
        // 预算过小时思考等于关闭，用户显式开启的意义就没了。
        let budget = desired.max(1024);
        let final_max = max_tokens.max(budget + 1);
        (final_max, Some(budget))
    }

    /// 读取配置的缓存断点 TTL 选项
    ///
    /// 来源为 `ProviderConfig.extra["cache_ttl"]`（由用户配置层的
    /// `[[general.providers]] cache_ttl` 注入）。仅 `"1h"` 生效——Anthropic
    /// 支持 `5m`（默认）与 `1h` 两个 TTL；`1h` 让长会话在空闲超过 5 分钟后
    /// 仍能命中前缀缓存，避免按写入价重建整段前缀。
    /// 未配置或取值非法时返回 `None`（保持默认 5 分钟行为）。
    fn cache_ttl_option(&self) -> Option<&str> {
        // 已被 API 拒绝过（缺 extended-cache-ttl beta 权限）→ 永久按默认 5 分钟走
        if !self.cache_ttl_1h_ok.load(Ordering::Relaxed) {
            return None;
        }
        match self.config.extra.get("cache_ttl").map(|s| s.trim()) {
            Some("1h") => Some("1h"),
            Some(other) if !other.is_empty() => {
                tracing::warn!(
                    "Anthropic cache_ttl 取值非法（{other}），已忽略（可选值：5m / 1h）"
                );
                None
            }
            _ => None,
        }
    }

    /// 读取配置的缓存路由键
    ///
    /// 来源为 `ProviderConfig.extra["cache_routing_key"]`（由用户配置层的
    /// `[[general.providers]] cache_routing_key` 注入）。用于 Anthropic 的
    /// `metadata.user_id`——相同 user_id 的请求会被路由到同一缓存区域，
    /// 提升前缀缓存命中率。未配置时不发送 `metadata` 字段。
    fn cache_routing_key(&self) -> Option<&str> {
        self.config
            .extra
            .get("cache_routing_key")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    }

    /// 本次请求实际使用的缓存路由键：请求级（会话稳定键）> 配置级。
    ///
    /// `chat()` 与 `chat_stream()` 必须共用本函数——此前流式路径只读配置级，
    /// 请求级 `prompt_cache_key` 被静默丢弃，而生产主路径几乎全是流式，
    /// 导致同一会话的请求可能落到不同缓存区（`metadata.user_id` 是 Anthropic
    /// 侧的路由提示，缺失时缓存复用率下降）。
    pub(super) fn cache_routing_key_for(&self, request_key: Option<&str>) -> Option<String> {
        request_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.cache_routing_key().map(str::to_string))
    }

    /// 构造 Anthropic 缓存断点标记
    ///
    /// `cache_ttl` 为 `Some("1h")` 时使用 1 小时 TTL，其余情况保持 Anthropic
    /// 默认的 ephemeral（5 分钟 TTL）。
    fn cache_control_marker(cache_ttl: Option<&str>) -> serde_json::Value {
        match cache_ttl {
            Some("1h") => serde_json::json!({"type": "ephemeral", "ttl": "1h"}),
            _ => serde_json::json!({"type": "ephemeral"}),
        }
    }

    /// 构造 Anthropic 请求构建器
    ///
    /// `cache_ttl` 为 `Some("1h")` 时附带 `anthropic-beta` 头——Anthropic 要求
    /// 账号开通 extended cache TTL 且请求携带该 beta 标识，才接受
    /// `cache_control.ttl = "1h"`，否则返回 400。
    fn build_request(
        &self,
        url: &str,
        body: &serde_json::Value,
        cache_ttl: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let builder = self.client.post(url).json(body);
        if cache_ttl == Some("1h") {
            builder.header("anthropic-beta", EXTENDED_CACHE_TTL_BETA)
        } else {
            builder
        }
    }

    /// 递归剥离请求体中所有 `cache_control.ttl` 字段
    ///
    /// 用于 1h TTL 被拒后的降级重试：保留 ephemeral 断点本身（默认 5 分钟 TTL
    /// 仍然有效），只移除显式的 1h 声明。
    fn strip_cache_ttl(body: &mut serde_json::Value) {
        match body {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Object(cache_control)) = map.get_mut("cache_control")
                {
                    cache_control.remove("ttl");
                }
                for value in map.values_mut() {
                    Self::strip_cache_ttl(value);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items.iter_mut() {
                    Self::strip_cache_ttl(item);
                }
            }
            _ => {}
        }
    }

    /// 判断错误是否明确表示 1h TTL / extended-cache 权限被拒。
    ///
    /// 不能只按状态码判断：普通 403（鉴权、模型权限、Cloudflare）不应触发
    /// 1h TTL 熔断；也不能用 `contains("400")`，因为响应正文或重试文案可能
    /// 含有其他数字。要求 HTTP 状态码与 TTL/cache 关键词同时出现。
    pub(crate) fn is_ttl_rejection(err: &ModelError) -> bool {
        let ModelError::ApiError(msg) = err else {
            return false;
        };
        let lower = msg.to_ascii_lowercase();
        let status_matches = lower.contains("http 400") || lower.contains("http 403");
        let ttl_matches = lower.contains("ttl")
            || lower.contains("extended-cache")
            || lower.contains("cache_control")
            || lower.contains("cache control");
        status_matches && ttl_matches
    }

    /// 发送请求；1h TTL 被拒时降级为默认 5 分钟后重试
    ///
    /// `cache_control.ttl = "1h"` 依赖账号开通 extended cache TTL 权限，否则
    /// Anthropic 返回 400。此处一旦确认是 400 且本轮携带了 1h TTL，即永久关闭
    /// 该 provider 的 1h TTL 能力（`cache_ttl_1h_ok`），剥离所有 ttl 字段后
    /// 重试一次，后续请求不再白跑 400 往返。
    async fn send_with_ttl_fallback(
        &self,
        url: &str,
        body: &mut serde_json::Value,
        cache_ttl: Option<&str>,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> ModelResult<reqwest::Response> {
        let response = request_with_retry(
            &self.client,
            &self.default_headers,
            self.build_request(url, body, cache_ttl),
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
            cancel,
        )
        .await;

        let err = match response {
            Ok(resp) => return Ok(resp),
            Err(e) => e,
        };

        if cache_ttl != Some("1h") || !Self::is_ttl_rejection(&err) {
            return Err(err);
        }

        tracing::warn!(
            "Anthropic 拒绝 1h 缓存 TTL（缺 extended-cache-ttl beta 权限），已降级为默认 5 分钟 TTL"
        );
        self.cache_ttl_1h_ok.store(false, Ordering::Relaxed);
        Self::strip_cache_ttl(body);

        request_with_retry(
            &self.client,
            &self.default_headers,
            self.build_request(url, body, None),
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
            cancel,
        )
        .await
    }

    /// 将 OpenAI 格式的工具定义转换为 Anthropic 格式
    ///
    /// 为最后一个工具添加 cache_control，支持 Prompt Caching 降低延迟和成本。
    fn convert_tools(tools: &[ToolDefinition], cache_ttl: Option<&str>) -> Vec<serde_json::Value> {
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
                    tool_json["cache_control"] = Self::cache_control_marker(cache_ttl);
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
    pub(super) fn build_anthropic_system_blocks(
        messages: &[ChatMessage],
        cache_ttl: Option<&str>,
    ) -> (Vec<serde_json::Value>, String) {
        let mut stable = Vec::new();
        let mut dynamic_parts: Vec<String> = Vec::new();
        // R-v1.0.384（缓存修复）：只提取【开头连续】的 system 消息。运行过程中
        // push 进对话历史中部的 system 提示（策略提示、中断通知等）不是稳定系统
        // 前缀：它们逐轮出现/消失，且位置在 tools 之后、历史之间——若提升进
        // system 字段并逐块打 ephemeral，既会按出现时机截断 tools/历史缓存，
        // 还可能使 system 块数量超过 Anthropic 4 断点上限触发 400。中部 system
        // 由 hoist_leading_system_messages 提取出来并入动态后缀，重定位到末条 user。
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
                    "cache_control": Self::cache_control_marker(cache_ttl),
                }));
            }
        }
        (stable, dynamic_parts.join("\n\n"))
    }

    /// 处理已转换消息中的 system 角色：
    /// 1. 删除【开头连续】system（已提升进 system 字段）；
    /// 2. 历史中部/尾部的 system 是运行时提示：空文本直接丢弃；非空文本**提取出来**
    ///    交给调用方并入动态后缀，不原位降级为 user 文本块。
    ///
    /// 【为什么不原位降级】运行时提示（重复工具自纠偏、低产出收敛等）逐轮出现/消失，
    /// 原位写成 user 文本块会改写该点之后的全部消息字节，击穿对话历史缓存。
    /// 把它们重定位到当轮末条 user（本来每轮就变化）后，历史消息一旦形成即字节固定。
    ///
    /// 返回提取出的中段 system 文本（按原顺序以 `\n\n` 连接）。
    pub(super) fn hoist_leading_system_messages(messages: &mut Vec<serde_json::Value>) -> String {
        let leading = messages
            .iter()
            .take_while(|m| m["role"].as_str() == Some("system"))
            .count();
        if leading > 0 {
            messages.drain(0..leading);
        }
        // 提取中部 system 的非空文本，并从消息流中移除。
        let mut mid_texts: Vec<String> = Vec::new();
        messages.retain(|m| {
            if m["role"].as_str() != Some("system") {
                return true;
            }
            let text = match &m["content"] {
                serde_json::Value::String(s) => s.trim().to_string(),
                serde_json::Value::Array(blocks) => blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
                    .trim()
                    .to_string(),
                _ => String::new(),
            };
            if !text.is_empty() {
                mid_texts.push(text);
            }
            false
        });
        mid_texts.join("\n\n")
    }

    /// 把动态系统后缀追加到最后一条 user 消息末尾，并在倒数第二条消息上放置
    /// 第 4 个 ephemeral 缓存断点（覆盖 few-shot/会话信封/对话历史；最后一条
    /// 消息每轮都是新的，不标记）。
    ///
    /// 动态文本落在每轮本来就变化的最新 user/tool_result 消息中，历史消息
    /// 一旦形成即字节固定，因此 system→tools→历史前缀全程稳定，缓存断点可
    /// 逐轮滚动命中。
    pub(super) fn relocate_dynamic_system(
        messages: &mut Vec<serde_json::Value>,
        dynamic_text: &str,
        cache_ttl: Option<&str>,
    ) {
        if !dynamic_text.is_empty() {
            // 只并入【末条】user 消息：末条是当轮本来就变化的新输入，改写它不触碰任何
            // 已缓存的历史字节。此前用 rposition(role=="user")，当线缆尾部是 assistant
            // （如纯思考续写、无新 user 消息）时会命中更早的稳定 user 消息，把动态文本
            // 写进历史中段，击穿该点之后的全部缓存；同时第 4 断点的位置也会错乱。
            let last_is_user = messages
                .last()
                .is_some_and(|m| m["role"].as_str() == Some("user"));
            if last_is_user {
                Self::append_text_block(messages.last_mut().unwrap(), dynamic_text);
            } else {
                // 末条不是 user（assistant/tool_result）时新增一条 user 承载动态文本：
                // Anthropic 允许 tool(role=user) 后紧跟 user 文本块，且末条本来就不缓存。
                messages.push(serde_json::json!({
                    "role": "user",
                    "content": [{"type": "text", "text": dynamic_text}],
                }));
            }
        }
        if messages.len() >= 2 {
            let idx = messages.len() - 2;
            Self::mark_last_block_cached(&mut messages[idx], cache_ttl);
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
    fn mark_last_block_cached(message: &mut serde_json::Value, cache_ttl: Option<&str>) {
        let content = message["content"].take();
        message["content"] = match content {
            serde_json::Value::String(s) => serde_json::json!([{
                "type": "text",
                "text": s,
                "cache_control": Self::cache_control_marker(cache_ttl),
            }]),
            serde_json::Value::Array(mut arr) => {
                if let Some(last) = arr.last_mut() {
                    if last.get("cache_control").is_none() {
                        last["cache_control"] = Self::cache_control_marker(cache_ttl);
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
    ///
    /// `replay_thinking` 为 true（本次请求启用了扩展思考）时，带签名的历史
    /// assistant 消息会先回放 thinking 块：Anthropic 在多轮工具调用中要求
    /// 上一轮 thinking 块连同 signature 原样返回，否则 400。关闭思考时不能
    /// 回放（API 拒绝无 thinking 配置的 thinking 块）。
    pub(super) fn convert_messages(
        &self,
        messages: &[ChatMessage],
        replay_thinking: bool,
    ) -> Vec<serde_json::Value> {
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
                    // 直接用本仓库 ContentBlock 的原生序列化形状：Text →
                    // `{"type":"text","text":...}`、Image → `{"type":"image",
                    // "source":{"type":"base64","media_type":...,"data":...}}`，正是
                    // Anthropic Messages API 要求的格式。
                    //
                    // 此前这里手工转成 OpenAI 的 `image_url`（data URL），发给
                    // Anthropic 会被 400 拒绝；工具图片直读（read_file）上线后
                    // 该路径必然会走到。P3 一致性用例 test_anthropic_contract_consistency 覆盖。
                    let content_value =
                        serde_json::to_value(&m.content).unwrap_or(serde_json::Value::Null);
                    result.push(serde_json::json!({
                        "role": "user",
                        "content": content_value,
                    }));
                }
                "assistant" => {
                    let thinking_block = if replay_thinking {
                        match (&m.reasoning_content, &m.thinking_signature) {
                            (Some(text), Some(signature)) if !text.is_empty() => {
                                Some(serde_json::json!({
                                    "type": "thinking",
                                    "thinking": text,
                                    "signature": signature,
                                }))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };

                    if let Some(tool_calls) = &m.tool_calls {
                        // 有工具调用时，使用 content blocks 数组格式
                        let mut content_blocks = Vec::new();
                        // thinking 块必须是 assistant 内容的第一块
                        if let Some(thinking_block) = thinking_block {
                            content_blocks.push(thinking_block);
                        }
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
                    } else if let Some(thinking_block) = thinking_block {
                        let mut content_blocks = vec![thinking_block];
                        if !m.content.is_empty() {
                            content_blocks.push(serde_json::json!({
                                "type": "text",
                                "text": m.content.as_text(),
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
        // 结构化输出：Messages API 无 response_format 等价物，越档请求在发送前
        // 显式报 UnsupportedFeature，不得静默丢弃约束。
        self.ensure_structured_output_supported(&request)?;

        let url = format!("{}/messages", self.config.base_url.trim_end_matches('/'));

        // R1.3g: Anthropic 扩展思考启用时 temperature 必须为 1.0，否则 API 返回 400
        let thinking_enabled = request
            .extended_thinking
            .as_ref()
            .map(|c| c.enabled)
            .unwrap_or(false);

        // 使用 convert_messages 转换消息格式
        let mut messages = self.convert_messages(&request.messages, thinking_enabled);

        // 提取 system 消息，输出为 blocks 数组（支持 prompt caching）。
        // Tier1 静态前缀、Tier2 半动态中段各是一个 ephemeral 断点；
        // Tier3 动态后缀（sinocode_dynamic 标记）不进 system 字段，重定位到
        // 当轮最后一条 user 消息——否则逐轮变化的它会让 tools 断点失效。
        let cache_ttl = self.cache_ttl_option();
        let (system_blocks, dynamic_text) =
            Self::build_anthropic_system_blocks(&request.messages, cache_ttl);
        // R-v1.0.384：仅移除头部连续 system；历史中部 system 提取出来并入动态后缀。
        // 原位降级为 user 文本块会改写该点之后的历史缓存，统一重定位到末条 user。
        let mid_system = Self::hoist_leading_system_messages(&mut messages);
        let dynamic_text = if mid_system.is_empty() {
            dynamic_text
        } else if dynamic_text.is_empty() {
            mid_system
        } else {
            format!("{dynamic_text}\n\n{mid_system}")
        };
        Self::relocate_dynamic_system(&mut messages, &dynamic_text, cache_ttl);

        // 构建 Anthropic 请求体
        // `max_tokens` 与思考预算必须成对协调（要求 budget < max_tokens），
        // 见 `reconcile_thinking_limits`。
        let (max_tokens, thinking_budget) =
            Self::reconcile_thinking_limits(request.max_tokens, request.extended_thinking.as_ref());
        let mut body = serde_json::json!({
            "model": request.model,
            "max_tokens": max_tokens,
            "messages": messages,
        });

        if !system_blocks.is_empty() {
            // 使用数组格式以支持 cache_control，降低延迟和成本
            body["system"] = serde_json::json!(system_blocks);
        }

        // 缓存路由键（metadata.user_id）：相同 user_id 的请求会被路由到同一缓存
        // 区域，提升前缀缓存命中率。键优先级：请求级（会话稳定键）> 配置级。
        if let Some(routing_key) = self.cache_routing_key_for(request.prompt_cache_key.as_deref()) {
            body["metadata"] = serde_json::json!({"user_id": routing_key});
        }

        // R1.3f: 仅在 tools 非空时设置，避免发送 "tools": [] 导致 Anthropic 400 错误
        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["tools"] = serde_json::json!(Self::convert_tools(tools, cache_ttl));
            }
        }

        // R1.3g: Anthropic 扩展思考启用时 temperature 必须为 1.0，否则 API 返回 400
        if thinking_enabled {
            // thinking 启用时强制 temperature=1.0（Anthropic API 要求）
            body["temperature"] = serde_json::json!(1.0);
        } else if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        // 如果启用了扩展思考，添加 thinking 参数
        // 预算来自 `reconcile_thinking_limits`（已保证 budget < max_tokens）
        if let Some(budget) = thinking_budget {
            body["thinking"] = serde_json::json!({
                "type": "enabled",
                "budget_tokens": budget,
            });
        }

        tracing::debug!(
            "Anthropic API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = self
            .send_with_ttl_fallback(&url, &mut body, cache_ttl, request.cancel_token.as_ref())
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
                        signature: block["signature"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string()),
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

        // 逐请求缓存命中日志（非流式）：用量在此处一次性解析完成
        let usage_final = Usage {
            cache_fields_reported: true,
            prompt_tokens: token_u32(Some(&usage), "input_tokens"),
            completion_tokens: token_u32(Some(&usage), "output_tokens"),
            total_tokens: saturating_u32(
                usage["input_tokens"].as_u64().unwrap_or(0)
                    + usage["output_tokens"].as_u64().unwrap_or(0),
            ),
            cache_read_input_tokens: token_u32(Some(&usage), "cache_read_input_tokens"),
            cache_creation_input_tokens: token_u32(Some(&usage), "cache_creation_input_tokens"),
        };
        usage_final.log_cache_hit(&request.model, crate::provider::ProviderType::Anthropic);

        Ok(ChatResponse {
            capture: Default::default(),
            id: response_id,
            model: request.model,
            choices: vec![Choice {
                index: 0,
                message: assistant_message,
                // R1.3d: 将 Anthropic 的 stop_reason 映射到 OpenAI 统一格式
                // 下游 agent/ 检查 "length"/"content_filter"/"tool_calls" 触发续写或工具调用
                finish_reason: map_anthropic_finish_reason(
                    anthropic_response["stop_reason"].as_str(),
                ),
            }],
            usage: usage_final,
            thinking: thinking_block,
        })
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Anthropic
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn cache_ttl_secs(&self) -> u64 {
        if self.cache_ttl_option() == Some("1h") {
            60 * 60
        } else {
            5 * 60
        }
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        // 同 chat()：结构化输出越档请求在发送前显式报错。
        self.ensure_structured_output_supported(&request)?;

        let url = format!("{}/messages", self.config.base_url.trim_end_matches('/'));

        // R3.3a: Anthropic 扩展思考启用时 temperature 必须为 1.0，否则 API 返回 400
        // （与 chat() 方法保持一致，修复 R1.3g 回归）
        let thinking_enabled = request
            .extended_thinking
            .as_ref()
            .map(|c| c.enabled)
            .unwrap_or(false);

        // 转换消息格式（启用思考时回放历史 thinking 块及签名）
        let mut messages = self.convert_messages(&request.messages, thinking_enabled);

        // 提取 system 消息，输出为 blocks 数组（支持 prompt caching）。
        // 同 chat()：Tier1/Tier2 稳定块带 ephemeral 断点；Tier3 动态后缀
        // （sinocode_dynamic 标记）重定位到最后一条 user 消息；倒数第二条
        // 消息放置覆盖对话历史的第 4 断点。
        let cache_ttl = self.cache_ttl_option();
        let (system_blocks, dynamic_text) =
            Self::build_anthropic_system_blocks(&request.messages, cache_ttl);
        // R-v1.0.384：仅移除头部连续 system；历史中部 system 提取出来并入动态后缀。
        let mid_system = Self::hoist_leading_system_messages(&mut messages);
        let dynamic_text = if mid_system.is_empty() {
            dynamic_text
        } else if dynamic_text.is_empty() {
            mid_system
        } else {
            format!("{dynamic_text}\n\n{mid_system}")
        };
        Self::relocate_dynamic_system(&mut messages, &dynamic_text, cache_ttl);

        // 构建请求体
        // `max_tokens` 与思考预算成对协调（budget < max_tokens），同 chat()。
        let (max_tokens, thinking_budget) =
            Self::reconcile_thinking_limits(request.max_tokens, request.extended_thinking.as_ref());
        let mut body = serde_json::json!({
            "model": request.model,
            "messages": messages,
            "stream": true,
            "max_tokens": max_tokens,
        });

        if !system_blocks.is_empty() {
            // 使用数组格式以支持 cache_control，降低延迟和成本
            body["system"] = serde_json::json!(system_blocks);
        }

        // 缓存路由键（metadata.user_id）：同 chat()，请求级（会话稳定键）> 配置级。
        if let Some(routing_key) = self.cache_routing_key_for(request.prompt_cache_key.as_deref()) {
            body["metadata"] = serde_json::json!({"user_id": routing_key});
        }

        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["tools"] = serde_json::json!(Self::convert_tools(tools, cache_ttl));
            }
        }

        // R3.3a: Anthropic 扩展思考启用时 temperature 必须为 1.0，否则 API 返回 400
        // （与 chat() 方法保持一致，修复 R1.3g 回归）
        if thinking_enabled {
            body["temperature"] = serde_json::json!(1.0);
        } else if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(round_temperature(temperature));
        }

        // 扩展思考
        // 预算来自 `reconcile_thinking_limits`（已保证 budget < max_tokens）
        if let Some(budget) = thinking_budget {
            body["thinking"] = serde_json::json!({
                "type": "enabled",
                "budget_tokens": budget,
            });
        }

        tracing::debug!(
            "Anthropic 流式 API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            self.send_with_ttl_fallback(&url, &mut body, cache_ttl, request.cancel_token.as_ref()),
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
    /// SSE 分帧缓冲（累积文本 + 跨读 UTF-8 残字节 + 消费游标，见 `SseBuffer`）
    sse: SseBuffer,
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
    /// 一个 SSE 事件（\n\n 分隔块）可能含多组 `event:` + 多条 `data:` 行，
    /// 旧实现只保留最后一组、且解析出第一个结果就 return，其余载荷全丢。
    /// 与 OpenAiSseStream 的 pending_chunks 同口径：解析出的结果先入队，
    /// 每次 poll 只产出一条，保证顺序不丢。
    pending_results: std::collections::VecDeque<ModelResult<ChatStreamChunk>>,
}

impl AnthropicSseStream {
    /// 创建新的 Anthropic SSE 流解析器
    pub fn new(stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            stream,
            sse: SseBuffer::new(),
            message_id: String::new(),
            model: String::new(),
            input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            done: false,
            pending_results: std::collections::VecDeque::new(),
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
                    // 兜底：Anthropic 规范要求 cache_read/cache_creation 均落在
                    // message_start。若 creation>0 而 read==0 且 usage 对象本身
                    // 缺失，提示协议字段可能未正确落位（避免静默归零污染命中率）。
                    if self.cache_creation_input_tokens > 0
                        && self.cache_read_input_tokens == 0
                        && msg["usage"].is_null()
                    {
                        tracing::debug!(
                            "Anthropic SSE message_start: usage 对象缺失，\
                             cache_read/creation 均为 0（协议字段未落位？）"
                        );
                    }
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
                            capture_warnings: Vec::new(),
                            capture_logprob_mode: None,
                            prompt_token_ids: None,
                            completion_token_ids: None,
                            per_token_logps: None,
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
                            thinking_signature: None,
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
                            capture_warnings: Vec::new(),
                            capture_logprob_mode: None,
                            prompt_token_ids: None,
                            completion_token_ids: None,
                            per_token_logps: None,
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
                            thinking_signature: None,
                        }))
                    }
                    "input_json_delta" => {
                        let partial_json = parsed["delta"]["partial_json"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        Some(Ok(ChatStreamChunk {
                            capture_warnings: Vec::new(),
                            capture_logprob_mode: None,
                            prompt_token_ids: None,
                            completion_token_ids: None,
                            per_token_logps: None,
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
                            thinking_signature: None,
                        }))
                    }
                    "thinking_delta" => {
                        let thinking = parsed["delta"]["thinking"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        Some(Ok(ChatStreamChunk {
                            capture_warnings: Vec::new(),
                            capture_logprob_mode: None,
                            prompt_token_ids: None,
                            completion_token_ids: None,
                            per_token_logps: None,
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
                            thinking_signature: None,
                        }))
                    }
                    "signature_delta" => {
                        // thinking 块结束前 Anthropic 会下发签名；必须原样持久化，
                        // 下一轮请求随 thinking 块回放，否则多轮工具调用 400。
                        let signature = parsed["delta"]["signature"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        if signature.is_empty() {
                            None
                        } else {
                            Some(Ok(ChatStreamChunk {
                                capture_warnings: Vec::new(),
                                capture_logprob_mode: None,
                                prompt_token_ids: None,
                                completion_token_ids: None,
                                per_token_logps: None,
                                id: self.message_id.clone(),
                                model: self.model.clone(),
                                choices: Vec::new(),
                                usage: None,
                                thinking_signature: Some(signature),
                            }))
                        }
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
                    if input_tokens == 0 {
                        // 兜底诊断：正常流中 message_start 一定先于 message_delta
                        // 到达并携带 usage.input_tokens。此处为 0 说明 message_start
                        // 缺失或未带 usage——cache_read/creation 也会静默归零，
                        // 缓存统计与命中率观测全部失真，留痕便于排查协议变更。
                        tracing::debug!(
                            "Anthropic 流式响应未收到 message_start 的 usage（input_tokens=0），\
                             缓存统计将归零——疑似 SSE 事件缺失或协议变更"
                        );
                    }
                    // R9-IMPROVE-003 (MODELS-006): cache_read/creation_input_tokens
                    // 在 message_delta 事件中不存在（Anthropic SSE 规范），使用从
                    // message_start 事件中提取并存储的值。
                    Some(Usage {
                        cache_fields_reported: true,
                        prompt_tokens: input_tokens,
                        completion_tokens: output_tokens,
                        total_tokens: input_tokens.saturating_add(output_tokens),
                        cache_read_input_tokens: self.cache_read_input_tokens,
                        cache_creation_input_tokens: self.cache_creation_input_tokens,
                    })
                } else {
                    None
                };
                // 逐请求缓存命中日志：message_delta 每流一次，此处即每请求一条
                // （本流属于 AnthropicProvider，provider 类型即 Anthropic）
                if let Some(u) = usage.as_ref() {
                    u.log_cache_hit(&self.model, crate::provider::ProviderType::Anthropic);
                }

                Some(Ok(ChatStreamChunk {
                    capture_warnings: Vec::new(),
                    capture_logprob_mode: None,
                    prompt_token_ids: None,
                    completion_token_ids: None,
                    per_token_logps: None,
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
                    thinking_signature: None,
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
            // 先消费积压的结果：一个事件里解析出的多条 chunk 必须全部产出，
            // 不能像旧实现那样「第一条就 return」把同事件其余载荷丢掉。
            if let Some(result) = this.pending_results.pop_front() {
                return Poll::Ready(Some(result));
            }
            if this.done {
                return Poll::Ready(None);
            }

            // 先守上限再提取：take_event 会推进游标，
            // 若提取后再判上限，该事件会随 Pending 一起丢失
            // （丢 text_delta 缺字、丢 input_json_delta 参数残缺）。
            if iterations >= SSE_MAX_ITEMS_PER_POLL {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }

            // 尝试从缓冲区提取完整的 SSE 事件
            if let Some(event_text) = this.sse.take_event() {
                iterations += 1;
                // 按 `event:` 行切组，逐组解析全部 `data:` 行。
                // 旧实现用标量 event_type/data：最后一个 data 覆盖前面所有行、
                // 且只与最后一个 event 配对，聚合网关把多个事件塞进同一
                // `\n\n` 块时会丢 content_block_start / input_json_delta 等增量。
                for (event_type, payloads) in sse_event_groups(&event_text) {
                    let results =
                        parse_sse_payloads(&payloads, |data| this.parse_event(event_type, data));
                    for result in results {
                        this.pending_results.push_back(result);
                    }
                }
                continue;
            }

            // 缓冲区中没有完整事件，从底层流读取更多数据
            match this.stream.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    // R4-BUG-011 修复：缓冲区上限保护，避免无 \n\n 分隔符时 OOM
                    if this.sse.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                        this.done = true;
                        return Poll::Ready(Some(Err(ModelError::ParseError(format!(
                            "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                            SSE_MAX_BUFFER_SIZE
                        )))));
                    }
                    this.sse.push_bytes(&bytes);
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

#[cfg(test)]
mod signature_tests {
    use super::*;

    #[test]
    fn signature_delta_is_emitted_as_chunk_field() {
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            Box::pin(futures::stream::empty());
        let mut sse = AnthropicSseStream::new(stream);
        let result = sse.parse_event(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-123"}}"#,
        );
        let chunk = result
            .expect("signature_delta 应产出 chunk")
            .expect("不应报错");
        assert!(chunk.choices.is_empty(), "签名块不携带正文/工具增量");
        assert_eq!(chunk.thinking_signature.as_deref(), Some("sig-123"));
    }

    #[test]
    fn empty_signature_delta_is_ignored() {
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>> =
            Box::pin(futures::stream::empty());
        let mut sse = AnthropicSseStream::new(stream);
        let result = sse.parse_event(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":""}}"#,
        );
        assert!(result.is_none(), "空签名不应产生 chunk");
    }
}

#[cfg(test)]
mod thinking_budget_tests {
    use super::*;

    /// v1.0.596：Anthropic 要求 `budget_tokens < max_tokens`。
    ///
    /// 回归点：此前 `max_tokens` 固定取 `request.max_tokens.unwrap_or(4096)`，
    /// 与思考预算完全独立。GUI 选「高 32K」而模型 `max_tokens` 只有 32K/4K 时，
    /// budget 等于或超过 max_tokens → 服务端 400。
    #[test]
    fn budget_never_reaches_or_exceeds_max_tokens() {
        let high = ExtendedThinkingConfig {
            enabled: true,
            budget_tokens: Some(32_000),
            effort_level: crate::types::EffortLevel::High,
        };

        // 模型 max_tokens 恰好等于预算（旧实现会发出 32000 == 32000 → 400）
        let (max_tokens, budget) =
            AnthropicProvider::reconcile_thinking_limits(Some(32_000), Some(&high));
        let budget = budget.expect("启用思考时必须给出预算");
        assert!(
            budget < max_tokens,
            "budget({budget}) 必须严格小于 max_tokens({max_tokens})"
        );

        // 模型 max_tokens 小于预算（claude-3-opus 4096 配「高 32K」）
        let (max_tokens, budget) =
            AnthropicProvider::reconcile_thinking_limits(Some(4_096), Some(&high));
        assert!(
            budget.unwrap() < max_tokens,
            "max_tokens 放大后仍需严格大于预算"
        );
        assert!(max_tokens > 32_000, "应放大 max_tokens 而非牺牲思考深度");
    }

    /// 未启用思考时不得凭空放大 `max_tokens`，保持调用方原值。
    #[test]
    fn disabled_thinking_keeps_max_tokens_untouched() {
        let disabled = ExtendedThinkingConfig {
            enabled: false,
            budget_tokens: Some(64_000),
            effort_level: crate::types::EffortLevel::XHigh,
        };
        let (max_tokens, budget) =
            AnthropicProvider::reconcile_thinking_limits(Some(8_192), Some(&disabled));
        assert_eq!(max_tokens, 8_192);
        assert!(budget.is_none(), "disabled 时不应发出 thinking 字段");

        let (max_tokens, budget) = AnthropicProvider::reconcile_thinking_limits(None, None);
        assert_eq!(max_tokens, 4_096, "缺省仍为 4096，保持历史行为");
        assert!(budget.is_none());
    }

    /// 预算缺省时按档位推导，且同样受 max_tokens 约束。
    #[test]
    fn derived_budget_respects_max_tokens() {
        let medium = ExtendedThinkingConfig {
            enabled: true,
            budget_tokens: None,
            effort_level: crate::types::EffortLevel::Medium,
        };
        let (max_tokens, budget) =
            AnthropicProvider::reconcile_thinking_limits(Some(8_192), Some(&medium));
        // 中档默认 10K > 8192，须夹到合法范围
        assert!(budget.unwrap() < max_tokens);
    }
}

#[cfg(test)]
mod structured_output_tests {
    use super::*;

    fn provider() -> AnthropicProvider {
        AnthropicProvider::new(ProviderConfig::anthropic("test-key")).unwrap()
    }

    /// Anthropic Messages API 没有 `response_format`：越档请求必须显式报
    /// `UnsupportedFeature`，绝不能静默丢约束后照常发送。
    #[test]
    fn json_mode_is_rejected_explicitly() {
        let request = ChatRequest::new("claude-sonnet-4", vec![ChatMessage::user("hi")])
            .with_structured_output(crate::structured_output::StructuredOutputConfig::json());
        let err = provider()
            .ensure_structured_output_supported(&request)
            .expect_err("Anthropic 不支持结构化输出，必须报错");
        assert!(
            matches!(err, ModelError::UnsupportedFeature(_)),
            "应为 UnsupportedFeature，实际: {err:?}"
        );
    }

    /// 无约束请求必须放行（默认 `None` 时零行为变化）。
    #[test]
    fn unconstrained_request_passes() {
        let request = ChatRequest::new("claude-sonnet-4", vec![ChatMessage::user("hi")]);
        provider()
            .ensure_structured_output_supported(&request)
            .expect("无约束请求不应被拦截");
    }
}
