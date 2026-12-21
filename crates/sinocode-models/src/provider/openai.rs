// =============================================================================
// SinoCode Models - 提供商：OpenAI 兼容提供商
// =============================================================================

use super::*;
use std::sync::atomic::AtomicU64;

/// 400 探测中可单独降级的可选增强字段。
///
/// 变体顺序即**探测优先级**：先放弃只影响用量统计的 `stream_options`，最后才放弃
/// 影响输入缓存命中率的会话路由键。两者必须能独立禁用——旧实现把它们一起剥、
/// 一起永久禁用，网关只拒绝 `stream_options` 时路由键会被连带误杀。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionalField {
    StreamOptions,
    PromptCacheKey,
}

impl OptionalField {
    fn json_key(self) -> &'static str {
        match self {
            Self::StreamOptions => "stream_options",
            Self::PromptCacheKey => "prompt_cache_key",
        }
    }

    /// 错误文案中可能出现的字段名/别名（大小写不敏感子串匹配）。
    fn error_hints(self) -> &'static [&'static str] {
        match self {
            Self::StreamOptions => &["stream_options", "stream options", "include_usage"],
            Self::PromptCacheKey => &[
                "prompt_cache_key",
                "prompt cache key",
                "cache routing key",
                "metadata.user_id",
            ],
        }
    }
}

/// 当前请求体实际携带的可选字段（按探测优先级排序）。
fn optional_fields_in_body(body: &serde_json::Value) -> Vec<OptionalField> {
    let mut fields = Vec::with_capacity(2);
    if body.get(OptionalField::StreamOptions.json_key()).is_some() {
        fields.push(OptionalField::StreamOptions);
    }
    if body.get(OptionalField::PromptCacheKey.json_key()).is_some() {
        fields.push(OptionalField::PromptCacheKey);
    }
    fields
}

/// 决定逐个字段试探的顺序：错误文案点名了某个字段就先试它，否则按固定优先级。
///
/// 文案匹配只是**加分项**——错误文案经 `summarize_http_body` 折叠截断，国内网关
/// 也常用纯中文描述；匹配不到就退回固定顺序，不影响正确性，最多多一次 400 往返。
fn probe_order(body: &serde_json::Value, err: &str) -> Vec<OptionalField> {
    let mut fields = optional_fields_in_body(body);
    if fields.len() < 2 {
        return fields;
    }
    let lower = err.to_ascii_lowercase();
    let hinted = fields
        .iter()
        .find(|f| f.error_hints().iter().any(|h| lower.contains(h)))
        .copied();
    if let Some(field) = hinted {
        fields.retain(|f| *f != field);
        fields.insert(0, field);
    }
    fields
}

/// 认证/凭证类失败判定（SCNet 等网关会用 400 + "Authorization格式错误" 冒充参数错误）。
fn is_auth_failure(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("authorization")
        || err.contains("401")
        || err.contains("认证")
        || err.contains("鉴权")
        || lower.contains("api key")
        || err.contains("apikey")
        || lower.contains("unauthorized")
        || lower.contains("authentication")
}

/// 引擎 logprob 模式（OpenEnv Harbor 启动探测的三态结论）。
///
/// `processed` 是 GRPO 重要性比需要的「采样分布 logprob」；`raw` 是
/// temperature/top-p 之前的值，看起来完整但训练语义是错的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineLogprobMode {
    Unknown,
    Processed,
    Raw,
}

impl EngineLogprobMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Processed => "processed",
            Self::Raw => "raw",
        }
    }
}

/// OpenAI API 提供商
///
/// 支持 OpenAI 的 Chat Completions API 和 Responses API。
/// 使用 reqwest 作为 HTTP 客户端，支持流式和非流式输出。
pub struct OpenAiProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,

    /// 构造 client 时设置的 default_headers 快照。
    ///
    /// `request_with_retry` 重试会切到不带 default_headers 的 fresh client，
    /// 必须把这份头显式烘焙进每次 Request，否则重试请求会丢失认证信息。
    default_headers: reqwest::header::HeaderMap,

    /// `stream_options` 探测降级的冷却截止时刻（Unix 秒，0 = 从未降级）。
    /// 400 且「只移除该字段重试成功」后写入 `now + 6h`：冷却期内不发，过期后自动
    /// 重新探测一次，避免一次偶发 400 让本进程永久失去精确用量统计。
    stream_options_disabled_until: AtomicU64,

    /// 会话缓存路由键 `prompt_cache_key` 探测降级的冷却截止时刻，语义同上。
    /// v1.0.640：此前是永久 bool；一次误导性 400 就会让本进程内所有会话永久失去
    /// 缓存亲和（同会话请求散列到不同缓存区），改为冷却后可自愈。
    prompt_cache_key_disabled_until: AtomicU64,

    /// 结构化输出能力档位（构造时按端点声明；`chat`/`chat_stream` 入口据此
    /// 显式拒绝越档请求，`build_request_body` 只在档位覆盖时写 `response_format`）。
    structured_output_support: crate::structured_output::StructuredOutputSupport,

    /// logprob 模式探测结果缓存：仅在请求显式开启 token 捕获时惰性探测一次。
    logprob_mode: tokio::sync::OnceCell<EngineLogprobMode>,
}

impl OpenAiProvider {
    /// 读取配置的缓存路由键（OpenAI `prompt_cache_key`）
    ///
    /// 来源为 `ProviderConfig.extra["prompt_cache_key"]`（由用户配置层的
    /// `[[general.providers]] cache_routing_key` 注入，且仅 `provider_type`
    /// 为 `openai` 时注入——其它 OpenAI 兼容网关不认识该字段）。
    /// 相同 key 的请求会被路由到同一缓存区域，提升前缀缓存命中率。
    /// 未配置时不发送该字段，保持原有请求体不变。
    fn prompt_cache_key(&self) -> Option<&str> {
        self.config
            .extra
            .get("prompt_cache_key")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    }

    /// 该可选字段当前是否处于探测降级冷却期。
    fn optional_field_disabled(&self, field: OptionalField) -> bool {
        let until = match field {
            OptionalField::StreamOptions => &self.stream_options_disabled_until,
            OptionalField::PromptCacheKey => &self.prompt_cache_key_disabled_until,
        }
        .load(Ordering::Relaxed);
        until != 0 && probe_now_secs() < until
    }

    /// 确认网关不接受该字段：进入冷却期（`now + 6h`），期间停发，过期后自动重探。
    fn disable_optional_field(&self, field: OptionalField) {
        let until = probe_now_secs().saturating_add(OPTIONAL_FIELD_PROBE_COOLDOWN_SECS);
        match field {
            OptionalField::StreamOptions => self
                .stream_options_disabled_until
                .store(until, Ordering::Relaxed),
            OptionalField::PromptCacheKey => self
                .prompt_cache_key_disabled_until
                .store(until, Ordering::Relaxed),
        }
    }

    /// 仅用于单测：模拟已确认不支持（永不过期）。
    #[cfg(test)]
    fn disable_optional_field_for_test(&self, field: OptionalField) {
        match field {
            OptionalField::StreamOptions => self
                .stream_options_disabled_until
                .store(u64::MAX, Ordering::Relaxed),
            OptionalField::PromptCacheKey => self
                .prompt_cache_key_disabled_until
                .store(u64::MAX, Ordering::Relaxed),
        }
    }

    /// 缓存路由键三档门控（对标 Pi 的 promptCacheKeyMode）
    ///
    /// - `disabled`：从不发送；
    /// - `enabled`：有键就发（用户显式知情）；
    /// - `auto`（缺省）：有键即发——官方 openai.com 与 OpenAI 兼容网关（Magpie /
    ///   workbuddy 等代理实测可用，支持按 key 做缓存亲和）都受益。未探测过的网关首次
    ///   请求如返回 400，请求层会**只移除该字段**重试；仅当它确实是 400 的原因才进入
    ///   6h 冷却（`prompt_cache_key_disabled_until`），不会再因别的字段（如
    ///   `stream_options`）被拒而被连带误杀。
    ///   此前「非官方域一律不发」的保守口径让 v1.0.561 接好的会话稳定键在网关上实际
    ///   从未上线，同会话请求被散列到不同缓存区，是输入缓存命中率的主要缺口。
    ///
    /// 键优先级：请求级（会话稳定键，前端逐请求携带）> 配置级（extra）。
    fn resolve_prompt_cache_key(&self, request_key: Option<&str>) -> Option<String> {
        let mode = self
            .config
            .extra
            .get("prompt_cache_key_mode")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "auto".to_string());
        if mode == "disabled" {
            return None;
        }
        // 探测降级对 auto/enabled 一视同仁：确认网关不识别该字段后，冷却期内继续
        // 发送只会多一次注定失败的 400 往返。冷却过期会自动重新探测一次。
        if self.optional_field_disabled(OptionalField::PromptCacheKey) {
            return None;
        }
        let key = request_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.prompt_cache_key())?;
        (!key.is_empty()).then(|| key.to_string())
    }

    /// 构造一次 Chat Completions 请求体（`chat` / `chat_stream` 共用）
    ///
    /// 抽成共用函数的唯一目的：**影响前缀缓存命中的字段必须在两条发送路径上
    /// 完全同口径**。此前 `chat_stream` 只读配置级键、忽略请求级
    /// `prompt_cache_key`，而生产主路径几乎全是流式——v1.0.561 新增的
    /// 「会话稳定缓存路由键」在 OpenAI 协议上实际从未上线，同会话请求可能被
    /// 网关散列到不同缓存区，输入缓存命中率因此偏低。
    ///
    /// `stream = true` 时额外处理 `stream_options`（三态配置 > 显式配置 >
    /// 域名白名单 > 400 探测降级），其余字段与 `stream = false` 完全一致。
    fn build_request_body(&self, request: &ChatRequest, stream: bool) -> serde_json::Value {
        let mut body = serde_json::json!({
            "model": request.model,
            "messages": self.openai_messages(&request.messages),
            "stream": stream,
        });

        // 缓存路由键（prompt_cache_key）：相同 key 的请求被路由到同一缓存区域，
        // 提升前缀缓存命中率。三档门控见 `resolve_prompt_cache_key`。
        if let Some(cache_key) = self.resolve_prompt_cache_key(request.prompt_cache_key.as_deref())
        {
            body["prompt_cache_key"] = serde_json::json!(cache_key);
        }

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
        // 推理强度（reasoning_effort）：调用方已在模型能力目录确认支持后才会设置；
        // 未设置的请求字节保持与旧版完全一致，不影响前缀缓存。
        if let Some(effort) = request.reasoning_effort {
            body["reasoning_effort"] = serde_json::json!(effort.as_str());
        }

        // 结构化输出：只在调用方显式设置、且 provider 档位覆盖该模式时写入。
        // 默认 `None` 时请求体字节与旧版完全一致；越档请求已在入口显式报错，
        // 这里再判一次是为了保证任何内部调用点都不会绕过能力位发出不支持的字段。
        if let Some(config) = request.structured_output.as_ref() {
            if crate::structured_output::ensure_supported(
                self.structured_output_support,
                Some(config),
            )
            .is_ok()
            {
                if let Some(response_format) =
                    crate::structured_output::build_response_format(config)
                {
                    body["response_format"] = response_format;
                }
            }
        }

        // v1.0.392：默认不发送 stream_options（国内聚合网关普遍不识别此参数，会返回
        // 误导性 400）；但对已知兼容的官方/主流端点默认开启，以拿到精确的末帧 usage，
        // 否则这些协议下流式轮次的 token 统计整轮归零（只能靠上层粗估兜底）。
        // 优先级：Provider 显式配置 send_stream_options > host 白名单；
        // 自动探测对任意来源的开启都生效，确认被拒后进入 6h 冷却、过期自动重探。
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
        // TT-003: 合并用户配置的额外请求体（LoRA adapter / token 捕获参数）。
        // 只补 body 中尚不存在的键——核心协议字段（model/messages/tools 等）
        // 永远由本函数生成，用户配置不能覆盖，避免破坏请求语义。
        // 未配置时 extra_body_json 不存在，请求体字节与旧版完全一致。
        if let Some(extra_json) = self.config.extra.get("extra_body_json") {
            match serde_json::from_str::<serde_json::Value>(extra_json) {
                Ok(serde_json::Value::Object(map)) => {
                    if let Some(body_obj) = body.as_object_mut() {
                        for (key, value) in map {
                            body_obj.entry(key).or_insert(value);
                        }
                    }
                }
                Ok(_) => {
                    tracing::warn!("provider extra_body_json 不是 JSON object，已忽略");
                }
                Err(e) => {
                    tracing::warn!("provider extra_body_json 解析失败，已忽略: {}", e);
                }
            }
        }

        if stream {
            let host_allows_stream_usage = STREAM_USAGE_HOST_ALLOWLIST
                .iter()
                .any(|h| self.config.base_url.to_lowercase().contains(h));
            // §8.7 compat.stream_options 三态：on 强制发送（压过 host 白名单）、
            // off 强制关闭（压过 send_stream_options 与白名单）、未配置走既有逻辑
            // （探测降级仍生效——网关拒绝后三个分支都在冷却期内停发）。
            let compat_stream = self
                .config
                .extra
                .get("compat_stream_options")
                .map(String::as_str);
            let send_stream_options = match compat_stream {
                Some("on") => true,
                Some("off") => false,
                _ => self.config.send_stream_options || host_allows_stream_usage,
            };
            if !self.optional_field_disabled(OptionalField::StreamOptions) && send_stream_options {
                body["stream_options"] = serde_json::json!({"include_usage": true});
            }
        }

        body
    }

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
    pub(super) fn openai_messages(&self, messages: &[ChatMessage]) -> Vec<serde_json::Value> {
        // Tier3 动态系统后缀（逐轮变化）不保留为 system 消息：它会截断
        // DeepSeek/Qwen 等按消息前缀匹配的自动缓存。收集后并入当轮最后
        // 一条 user 消息（该消息每轮本来就是新内容）。
        // 历史中部的运行时 system 提示（重复工具自纠偏/低产出收敛等）同样逐轮
        // 出现/消失，留在原位会改写该点之后的历史字节，击穿前缀缓存——一并
        // 并入动态后缀重定位。开头连续 system（Tier1/Tier2 稳定前缀）保留原位。
        let mut dynamic_parts: Vec<String> = Vec::new();
        let mut out: Vec<serde_json::Value> = Vec::new();
        let mut leading_system = true;
        for m in messages {
            if m.role == "system" {
                let text = m.content.as_text();
                if m.name.as_deref() == Some(DYNAMIC_SYSTEM_NAME) || !leading_system {
                    if !text.is_empty() {
                        dynamic_parts.push(text.to_string());
                    }
                    continue;
                }
                if text.is_empty() {
                    leading_system = false;
                }
            } else {
                leading_system = false;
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
            // reasoning_content 回放策略（OpenAI 兼容协议）：
            // 只有「纯思考轮」（assistant、无工具调用、无可见正文）才回传 reasoning_content，
            // 供纯思考停滞恢复与思考连续性使用；已落地的推进轮（带 tool_calls 或可见正文）
            // 一律不回传——其结论已固化在 tool_calls / 正文 / 工具结果里，回传只是把历史思考
            // 原样喂回模型。实测（session_202612210938279400000 第一轮）历史思考占消息体积
            // 70%+，把上下文推过压缩阈值 → 压缩省略早期工具结果 → 模型重复读取已读文件
            // （50 对重叠读取、27 对完全相同），简单任务被拖成 30 分钟 185 步。
            // 推进轮统一省略后，历史消息字节跨轮稳定（每条消息的「推进/纯思考」属性创建即固定），
            // 不击穿前缀缓存；也符合 DeepSeek 等协议「reasoning_content 仅作输出、不得进入输入」
            // 的约定。Anthropic 路径在 convert_messages 另行回放带签名的 thinking 块，不受此影响。
            let is_pure_thinking = m.role == "assistant"
                && !m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty())
                && m.content.as_text_cow().trim().is_empty();
            if is_pure_thinking {
                if let Some(ref reasoning) = m.reasoning_content {
                    v["reasoning_content"] = serde_json::Value::String(reasoning.clone());
                }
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

        // 使用共享 HTTP 客户端配置（HTTP/2 keepalive + 连接池）
        // 在共享配置基础上追加 default_headers
        let client = build_shared_client_builder()
            .default_headers(headers.clone())
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self {
            structured_output_support: if config.base_url.to_lowercase().contains("api.openai.com")
            {
                crate::structured_output::StructuredOutputSupport::JsonSchema
            } else {
                crate::structured_output::StructuredOutputSupport::Json
            },
            config,
            client,
            default_headers: headers,
            stream_options_disabled_until: AtomicU64::new(0),
            prompt_cache_key_disabled_until: AtomicU64::new(0),
            logprob_mode: tokio::sync::OnceCell::new(),
        })
    }

    /// 覆盖结构化输出能力档位（OpenAI 兼容子类按自家端点能力设置）
    pub fn with_structured_output_support(
        mut self,
        support: crate::structured_output::StructuredOutputSupport,
    ) -> Self {
        self.structured_output_support = support;
        self
    }

    /// 发送请求；若因可选增强字段返回 400，逐字段**独立**探测降级。
    ///
    /// 契约（v1.0.640）：每次探测只让一个字段缺席，其余原样。只有「去掉该字段后
    /// 重试成功」才禁用该字段；失败则立刻恢复它再试下一个。旧实现把 `stream_options`
    /// 与 `prompt_cache_key` 一起剥、一起永久禁用——网关只拒绝 `stream_options` 时
    /// 会话稳定路由键被连带误杀，同会话请求散列到不同缓存区。
    ///
    /// 所有探测都失败时**不禁用任何字段**，上抛原始 400（后续请求仍按原始 body 发送），
    /// 避免把「上下文超长 / 模型名错误」这类无关 400 误归因到可选字段。
    /// `chat()` 与 `chat_stream()` 共用本方法，两条发送链路同口径。
    async fn send_with_optional_field_probe(
        &self,
        url: &str,
        body: &mut serde_json::Value,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> ModelResult<reqwest::Response> {
        let first = request_with_retry(
            &self.client,
            &self.default_headers,
            self.client.post(url).json(&*body),
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
            cancel,
        )
        .await;
        let first_err = match first {
            Ok(resp) => return Ok(resp),
            Err(e) => e,
        };
        let err_msg = format!("{first_err}");
        if !(err_msg.contains("400") || err_msg.contains("Bad Request")) {
            return Err(first_err);
        }
        let plan = probe_order(body, &err_msg);
        if plan.is_empty() {
            return Err(first_err);
        }

        let mut last_err = String::new();
        for field in plan {
            let key = field.json_key();
            let removed = match body.as_object_mut().and_then(|m| m.remove(key)) {
                Some(v) => v,
                None => continue,
            };
            let retried = request_with_retry(
                &self.client,
                &self.default_headers,
                self.client.post(url).json(&*body),
                DEFAULT_MAX_RETRIES,
                self.config.retry_on_rate_limit,
                cancel,
            )
            .await;
            match retried {
                Ok(resp) => {
                    self.disable_optional_field(field);
                    tracing::info!(
                        "已适配提供商的可选字段限制（后续请求不再携带 {}，其余字段保留）；原始响应: {}",
                        key, err_msg
                    );
                    return Ok(resp);
                }
                Err(e) => {
                    // 该字段不是（唯一）真凶：恢复后继续试下一个，保证每次只差一个字段
                    last_err = format!("{e}");
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert(key.to_string(), removed);
                    }
                }
            }
        }

        // 全部探测失败：SCNet 等网关会用 400 + "Authorization格式错误" 冒充参数错误，
        // 这里只记诊断日志，错误本体仍上抛给上层做 provider 故障切换。
        let diag = format!("{err_msg} | 逐字段探测后: {last_err}");
        if is_auth_failure(&diag) {
            tracing::warn!(
                "提供商 API 调用的认证/凭证失败（逐字段探测后确认，不重试同一坏 Key）: {}",
                diag
            );
        }
        Err(first_err)
    }

    /// 入口处校验结构化输出档位
    ///
    /// 越档请求在**发送前**显式报 `UnsupportedFeature`：静默丢掉约束会让调用方
    /// 以为拿到了受约束的输出，属于伪造能力。
    fn ensure_structured_output_supported(&self, request: &ChatRequest) -> ModelResult<()> {
        crate::structured_output::ensure_supported(
            self.structured_output_support,
            request.structured_output.as_ref(),
        )
        .map_err(ModelError::UnsupportedFeature)
    }
}

#[async_trait]
impl ModelProvider for OpenAiProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.ensure_structured_output_supported(&request)?;
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );

        // 条件性构建请求体，避免包含 null 字段（与流式路径共用同一构造器）
        let mut body = self.build_request_body(&request, false);

        tracing::debug!(
            "OpenAI API 请求: {} ({} 条消息) URL={} base={}",
            request.model,
            request.messages.len(),
            url,
            self.config.base_url
        );

        // 非流式路径同样走 400 逐字段探测（本路径 body 不含 stream_options，
        // 因此只有 prompt_cache_key 一个候选），与流式路径共用同一实现、口径一致。
        let response = self
            .send_with_optional_field_probe(&url, &mut body, request.cancel_token.as_ref())
            .await?;

        // A2: 非流式同样要能拿到引擎 token id。裸 `response.json::<ChatResponse>()`
        // 会把 vLLM/SGLang 附带的 `prompt_token_ids` / `choices[].token_ids` /
        // `logprobs.content` 全部丢掉——非流式回退（provider 不支持流式时）因此
        // 永远只能产生 `CaptureLevel::Text`，训练侧拿不到一条可用样本。
        // 这里先解析成 `Value` 交给与流式完全相同的 `capture_engine_token_ids`
        // （同一套哨兵配对/错位丢弃规则），再从中取出响应本体。
        let raw: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        let capture = if self.capture_enabled() {
            let mut probe = ChatStreamChunk::default();
            capture_engine_token_ids(&raw, &mut probe);
            if probe.prompt_token_ids.is_some()
                || probe.completion_token_ids.is_some()
                || probe.per_token_logps.is_some()
            {
                let mode = self.logprob_mode().await;
                crate::types::ResponseCapture {
                    prompt_token_ids: probe.prompt_token_ids.unwrap_or_default(),
                    completion_token_ids: probe.completion_token_ids.unwrap_or_default(),
                    per_token_logps: probe.per_token_logps.unwrap_or_default(),
                    warnings: probe.capture_warnings,
                    logprob_mode: Some(mode.as_str().to_string()),
                }
            } else {
                crate::types::ResponseCapture::default()
            }
        } else {
            crate::types::ResponseCapture::default()
        };

        let mut chat_response: ChatResponse =
            serde_json::from_value(raw).map_err(|e| ModelError::ParseError(e.to_string()))?;
        chat_response.capture = capture;
        // 本解析路径属于 OpenAiProvider
        chat_response
            .usage
            .log_cache_hit(&request.model, crate::provider::ProviderType::OpenAI);
        Ok(chat_response)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.ensure_structured_output_supported(&request)?;
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );

        // 条件性构建请求体（与 chat() 共用同一构造器：缓存路由键等字段不会
        // 因流式/非流式而分叉）。
        let mut body = self.build_request_body(&request, true);

        // OpenEnv 配方：开启 token 捕获时先探测服务端 logprob 模式，
        // 结果随每个 chunk 下传，训练侧据此拒绝 raw logprob 样本。
        let capture_mode = if self.capture_enabled() {
            let mode = self.logprob_mode().await;
            if mode == EngineLogprobMode::Raw {
                tracing::warn!(
                    target: "harness.capture",
                    "服务端返回 raw logprob（未配置 --logprobs-mode processed_logprobs）；该轨迹只能用于评测，不可用于训练"
                );
            }
            Some(mode)
        } else {
            None
        };

        tracing::debug!(
            "OpenAI API 流式请求 URL={} base={} tools={}",
            url,
            self.config.base_url,
            body.get("tools").is_some()
        );

        // 400 可选字段探测由 `send_with_optional_field_probe` 统一处理：逐字段独立
        // 重试，只禁用确实导致 400 的那一个。`stream_options` 与 `prompt_cache_key`
        // 绝不再一起剥、一起永久禁用——否则网关仅拒绝 stream_options 时会话缓存
        // 路由键会被连带误杀（v1.0.640）。
        let response_result = tokio::time::timeout(
            std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
            self.send_with_optional_field_probe(&url, &mut body, request.cancel_token.as_ref()),
        )
        .await;
        let response = match response_result {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => return Err(e),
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

        if let Some(mode) = capture_mode {
            Ok(Box::new(sse_stream.map(move |item| {
                item.map(|mut chunk| {
                    chunk.capture_logprob_mode = Some(mode.as_str().to_string());
                    chunk
                })
            })))
        } else {
            Ok(Box::new(sse_stream))
        }
    }

    fn provider_type(&self) -> ProviderType {
        self.config.provider_type.clone()
    }

    fn supports_reasoning_effort(&self) -> bool {
        // §8.7 compat 覆盖：聚合网关不认 reasoning_effort 字段（返回误导性
        // 400）时，配置 compat.reasoning_effort=false 强制关闭——core 据此
        // 不再选阶梯值，请求里也不出现该字段。内建厂商不受影响（无该键）。
        !matches!(
            self.config
                .extra
                .get("compat_reasoning_effort")
                .map(String::as_str),
            Some("off")
        )
    }

    /// 强制工具选择只对明确支持 OpenAI `tool_choice: "required"` 的厂商放开。
    ///
    /// 官方 OpenAI 与 DeepSeek 的 Chat Completions 文档均列出 `required`；
    /// OpenRouter/Groq/Qwen/Zhipu 等聚合或兼容端点是否透传取决于上游模型，
    /// 一律按不支持处理（宁可不强制，也不能在空转兜底阶段引入 400）。
    /// `compat_tool_choice=off` 供运维在网关实测拒绝时关闭。
    fn supports_forced_tool_choice(&self) -> bool {
        matches!(
            self.config.provider_type,
            ProviderType::OpenAI | ProviderType::DeepSeek
        ) && !matches!(
            self.config
                .extra
                .get("compat_tool_choice")
                .map(String::as_str),
            Some("off")
        )
    }

    /// 构造时声明的结构化输出档位：官方 OpenAI 支持严格 JSON Schema，
    /// 其余 OpenAI 兼容端点保守按 `json_object` 声明。
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.structured_output_support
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
        self.fetch_models_catalog().await.map(|(models, _)| models)
    }

    /// v1.0.588：一次 `GET /models` 同时解析模型名与推理能力声明。
    ///
    /// 网关（实测 magpie）在 `/v1/models` 里用 `reasoning: true` /
    /// `supported_parameters: ["reasoning"]` 声明推理能力，但静态目录未登记这些
    /// 模型；原实现只取 `data[].id`，能力字段在解析时被丢弃。这里一次拉取解析两者。
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.fetch_models_catalog().await
    }
}

impl OpenAiProvider {
    /// 用户是否显式开启了引擎 token id 捕获（LoRA/torch 配方所需）。
    pub fn capture_enabled(&self) -> bool {
        self.config
            .extra
            .get("extra_body_json")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .and_then(|v| v.get("return_token_ids").and_then(|b| b.as_bool()))
            .unwrap_or(false)
    }

    /// 从一次探测响应中取 top-2 logprob 差值。
    fn top2_logprob_gap(value: &serde_json::Value) -> Option<f64> {
        let content = value
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("logprobs"))
            .and_then(|l| l.get("content"))
            .and_then(|c| c.as_array())?;
        let mut values: Vec<f64> = content
            .iter()
            .filter_map(|e| e.get("logprob").and_then(|v| v.as_f64()))
            .collect();
        if values.len() < 2 {
            return None;
        }
        values.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        Some(values[0] - values[1])
    }

    /// 根据 T=1/T=2 的 top-2 gap 判定 logprob 模式。
    ///
    /// processed logprob 是 `logsoftmax(logits/T)`，gap 随 1/T 缩放；
    /// raw logprob 与 temperature 无关，gap 基本不变。
    pub fn classify_logprob_mode(gap_t1: f64, gap_t2: f64) -> EngineLogprobMode {
        if gap_t1 <= 0.0 || gap_t2 <= 0.0 {
            return EngineLogprobMode::Unknown;
        }
        let ratio = gap_t2 / gap_t1;
        if (ratio - 0.5).abs() < 0.15 {
            EngineLogprobMode::Processed
        } else if (ratio - 1.0).abs() < 0.02 {
            EngineLogprobMode::Raw
        } else {
            EngineLogprobMode::Unknown
        }
    }

    /// 发起两次非流式探测，返回探测出的 logprob 模式。
    async fn probe_logprob_mode(&self) -> ModelResult<EngineLogprobMode> {
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let mut gaps = Vec::with_capacity(2);
        for temperature in [1.0_f64, 2.0_f64] {
            let mut body = serde_json::json!({
                "model": self.config.default_model,
                "messages": [{"role": "user", "content": "x"}],
                "max_tokens": 4,
                "temperature": temperature,
                "logprobs": true,
                "stream": false,
            });
            if let Some(extra) = self.config.extra.get("extra_body_json") {
                if let Ok(serde_json::Value::Object(map)) =
                    serde_json::from_str::<serde_json::Value>(extra)
                {
                    if let Some(obj) = body.as_object_mut() {
                        for (k, v) in map {
                            if k != "model" && k != "messages" {
                                obj.entry(k.clone()).or_insert(v);
                            }
                        }
                    }
                }
            }
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
                request_with_retry(
                    &self.client,
                    &self.default_headers,
                    self.client.post(&url).json(&body),
                    1,
                    false,
                    None,
                ),
            )
            .await
            .map_err(|_| ModelError::TimeoutError("logprob 模式探测超时".to_string()))??;
            if !response.status().is_success() {
                return Err(ModelError::ApiError(format!(
                    "logprob 模式探测返回 HTTP {}",
                    response.status()
                )));
            }
            let value: serde_json::Value = tokio::time::timeout(
                std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
                response.json(),
            )
            .await
            .map_err(|_| ModelError::TimeoutError("logprob 探测响应读取超时".to_string()))?
            .map_err(ModelError::HttpError)?;
            gaps.push(Self::top2_logprob_gap(&value).ok_or_else(|| {
                ModelError::ApiError("logprob 探测响应缺少至少两个 logprob".to_string())
            })?);
        }
        Ok(Self::classify_logprob_mode(gaps[0], gaps[1]))
    }

    /// 惰性执行并缓存探测结果；失败一律降级 Unknown，不阻断正常推理。
    pub async fn logprob_mode(&self) -> EngineLogprobMode {
        if let Some(mode) = self.logprob_mode.get() {
            return *mode;
        }
        match self
            .logprob_mode
            .get_or_try_init(|| self.probe_logprob_mode())
            .await
        {
            Ok(mode) => *mode,
            Err(e) => {
                tracing::warn!("logprob 模式探测失败，降级为 unknown: {e}");
                EngineLogprobMode::Unknown
            }
        }
    }

    /// 拉取 `GET /models`，一次解析出模型名与推理能力声明。
    /// 解析规则见 [`parse_catalog_capabilities`]。
    async fn fetch_models_catalog(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        let url = format!("{}/models", self.config.base_url.trim_end_matches('/'));
        let mut req = self.client.get(&url);
        if let Some(api_key) = &self.config.api_key {
            req = req.bearer_auth(api_key.clone());
        }
        let response = request_with_retry(
            &self.client,
            &self.default_headers,
            req,
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
            None,
        )
        .await?;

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
                format!("GET {} 返回 HTTP {}: {}（{}）", url, status, summary, hint)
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

        let (models, reasoning_models) = parse_catalog_capabilities(&json);
        if models.is_empty() {
            tracing::warn!("GET {} 未返回任何模型", url);
        }
        Ok((models, reasoning_models))
    }
}

/// 动态目录 JSON → (全部模型名, 声明支持 reasoning 的模型名)（纯函数，便于测试）。
///
/// 能力判定采取「任一声明即算支持」：`reasoning: true` 或
/// `supported_parameters` 含 `reasoning` / `reasoning_effort`。
/// 网关可能只给其中一种（magpie 两者都给，`reasoning_levels` 却为空）。
fn parse_catalog_capabilities(json: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let mut models = Vec::new();
    let mut reasoning_models = Vec::new();
    let Some(arr) = json.get("data").and_then(|v| v.as_array()) else {
        return (models, reasoning_models);
    };
    for entry in arr {
        let Some(id) = entry.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        models.push(id.to_string());
        let declared = entry
            .get("reasoning")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || entry
                .get("supported_parameters")
                .and_then(|v| v.as_array())
                .is_some_and(|params| {
                    params
                        .iter()
                        .filter_map(|p| p.as_str())
                        .any(|p| p == "reasoning" || p == "reasoning_effort")
                });
        if declared {
            reasoning_models.push(id.to_string());
        }
    }
    (models, reasoning_models)
}

// =============================================================================
// OpenAI SSE 流解析器（带行缓冲）
// =============================================================================

/// OpenAI SSE 流解析器，带行缓冲
///
/// 进程内累计「因无法解析而被丢弃的 SSE data 载荷」条数。只有**连 JSON 都不是**
/// 的载荷计入；合法 JSON 但不是流式 chunk 的载荷（仅带 usage 的收尾块、网关心跳、
/// 元数据）与上游 `error` 对象分别按「忽略」与「报错」处理，见 `parse_payload`。
///
/// 供上层（`AgentLoop::collect_stream`）在每轮推理前后取差值，用来区分
/// 「参数在传输层被吃掉」与「模型本来就没给参数」——GUI/CLI 默认日志级别是
/// error，`warn!` 不落盘，没有这个计数就只能靠猜。
static SSE_PARSE_DROP_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 读取 [`SSE_PARSE_DROP_COUNT`] 快照（单调递增，不重置）。
pub fn sse_parse_drop_count() -> u64 {
    SSE_PARSE_DROP_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// 累计丢弃计数，并给前 3 条留一条带载荷片段的日志（避免异常流刷满日志）。
///
/// 用 `error!` 而非 `warn!`：GUI 与 TUI 的默认过滤级别是 error，`warn!` 根本不
/// 落盘——2026-10-31 20:10 的会话里只留下了「同期有 1 条 SSE data 载荷解析失败被
/// 丢弃」这条计数，载荷本身完全无从查证。丢弃是传输层真实的数据丢失，前 3 条
/// 必须留下证据（每进程至多 3 条，不会刷屏）。
fn note_sse_parse_drops(failed: &[String]) {
    let first =
        SSE_PARSE_DROP_COUNT.fetch_add(failed.len() as u64, std::sync::atomic::Ordering::Relaxed);
    for (i, preview) in failed.iter().enumerate() {
        let seq = first + i as u64;
        if seq >= 3 {
            break;
        }
        tracing::error!(
            "SSE data 载荷无法解析，整条丢弃（本进程第 {} 次）: {}",
            seq + 1,
            preview
        );
    }
}

/// 解决 TCP 分包导致 SSE 事件被截断的问题。
/// 通过缓冲区累积数据，只在收到完整 SSE 事件时才解析。
pub struct OpenAiSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// SSE 分帧缓冲（累积文本 + 跨读 UTF-8 残字节 + 消费游标，见 `SseBuffer`）
    sse: SseBuffer,
    /// 是否完成
    done: bool,
    /// R-PROVIDER-001: 一个 SSE 事件可能解析出多条 chunk（多行 data），
    /// 先入队，每次 poll 只产出其中一条。
    pending_chunks: std::collections::VecDeque<ChatStreamChunk>,
    /// 上游在流中以 `error` 对象报错：同事件里已解析出的 chunk 先产出，
    /// 之后再把错误交给上层（此前该错误被当作「解析失败」静默丢弃）。
    pending_error: Option<ModelError>,
}

/// 单条 `data:` 载荷的归类。
enum PayloadKind {
    /// 可用的流式 chunk
    Chunk(Box<ChatStreamChunk>),
    /// 合法 JSON 但不是流式 chunk（仅带 usage 的收尾块、网关心跳、元数据）：静默忽略
    Ignored,
    /// 上游在流内报错（`{"error": {...}}`）
    Upstream(String),
    /// 连 JSON 都不是（或自称 chunk 却解析不出来）：真丢弃，计入计数
    Malformed(String),
}

/// 一次 SSE 事件的解析结果。
#[derive(Default)]
struct ParsedEvent {
    chunks: Vec<ChatStreamChunk>,
    malformed: Vec<String>,
    upstream_error: Option<String>,
}

/// 官方 OpenAI 约定的「该位置 logprob 不可用」占位值。
///
/// 官方文档原文：token 不在 top-20 之内时 `logprob` 返回 `-9999.0`，
/// 用来表示「这个 token 概率极低」，而**不是一个真实的对数概率**。
/// 把它当真实值收进训练样本，会让重要性采样拿到一个假信号——正是
/// RFC 006 要避免的「格式完美但语义错误」。因此遇到即跳过该位置，
/// 并记 `logprob_unavailable_sentinel` 告警（长度随之不齐 → 不可训练）。
const LOGPROB_UNAVAILABLE_SENTINEL: f64 = -9999.0;

/// 判定一个 logprob 是否为「不可用」占位值（留一点浮点余量）。
fn is_logprob_sentinel(logprob: f64) -> bool {
    (logprob - LOGPROB_UNAVAILABLE_SENTINEL).abs() < 1e-3
}

/// TT-004: 从原始 SSE JSON 提取引擎返回的真实 token id / logprob。
///
/// 支持三种 vLLM/SGLang 形态（OpenEnv RFC 006 对齐）：
/// - 顶层 `prompt_token_ids: [int]`（SGLang / 部分 vLLM 版本）
/// - `choices[0].token_ids: [int]`（vLLM completion id）
/// - `choices[0].logprobs.content[].token` 为 `"token_id:N"` 字符串时反解 N
///   （仅作 token id 的**补充来源**；有整数 `token_ids` 时以整数为准，
///   绝不把 token 文本交给本地 tokenizer 重编码）
fn capture_engine_token_ids(value: &serde_json::Value, chunk: &mut ChatStreamChunk) {
    // prompt token ids：顶层数组
    if let Some(ids) = value.get("prompt_token_ids").and_then(|v| v.as_array()) {
        let parsed: Vec<u32> = ids
            .iter()
            .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect();
        if !parsed.is_empty() {
            chunk.prompt_token_ids = Some(parsed);
        }
    }
    // completion token ids + logprobs：取 choices[0]
    if let Some(first) = value
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
    {
        if let Some(ids) = first.get("token_ids").and_then(|v| v.as_array()) {
            let parsed: Vec<u32> = ids
                .iter()
                .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                .collect();
            if !parsed.is_empty() {
                chunk.completion_token_ids = Some(parsed);
            }
        }
        // logprobs.content[].logprob + `"token_id:N"` 哨兵逐位置配对。
        // OpenEnv `_pairing_mismatch` 的教训：只看长度无法发现 token 通道与
        // logprob 通道错位；错位时必须保留 id 作 context，丢弃整段 logprob。
        if let Some(entries) = first
            .get("logprobs")
            .and_then(|l| l.get("content"))
            .and_then(|c| c.as_array())
        {
            let mut parsed_logps = Vec::with_capacity(entries.len());
            let mut sentinel_ids = Vec::with_capacity(entries.len());
            let mut sentinel_count = 0usize;
            // -9999.0 占位值出现的位置数：不是真实概率，不能进 per_token_logps
            let mut unavailable_logprobs = 0usize;
            for entry in entries {
                if let Some(lp) = entry.get("logprob").and_then(|v| v.as_f64()) {
                    if is_logprob_sentinel(lp) {
                        unavailable_logprobs += 1;
                    } else {
                        parsed_logps.push(lp);
                    }
                }
                let token = entry.get("token").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(rest) = token.strip_prefix("token_id:") {
                    sentinel_count += 1;
                    sentinel_ids.push(rest.parse::<u32>().ok());
                } else {
                    sentinel_ids.push(None);
                }
            }
            if unavailable_logprobs > 0 {
                // 刻意不把占位值塞进 per_token_logps 占位对齐：NaN 会污染下游
                // 统计，而「丢掉该位置」会让长度小于 token 数，正好由
                // validate 的 logprob_misalign 机制把样本挡在训练集外。
                chunk
                    .capture_warnings
                    .push("logprob_unavailable_sentinel".to_string());
            }
            if chunk.completion_token_ids.is_none() && sentinel_count == entries.len() {
                let ids: Vec<u32> = sentinel_ids.iter().filter_map(|v| *v).collect();
                if ids.len() == entries.len() {
                    chunk.completion_token_ids = Some(ids);
                }
            }
            if let Some(ids) = &chunk.completion_token_ids {
                let mismatched = entries.len() == ids.len()
                    && sentinel_count == entries.len()
                    && sentinel_ids
                        .iter()
                        .zip(ids.iter())
                        .any(|(sentinel, id)| sentinel.is_some_and(|s| s != *id));
                if mismatched {
                    chunk
                        .capture_warnings
                        .push("token_logprob_pairing_mismatch".to_string());
                } else if !parsed_logps.is_empty() {
                    chunk.per_token_logps = Some(parsed_logps);
                }
            }
        }
    }
}

fn payload_preview(data: &str) -> String {
    data.chars().take(300).collect()
}

/// 从 `{"error": ...}` 形态的载荷里取出可读文案。
fn upstream_error_text(value: &serde_json::Value) -> Option<String> {
    let err = value.get("error")?;
    if err.is_null() {
        return None;
    }
    let text = match err {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(_) => ["message", "type", "code"]
            .iter()
            .filter_map(|k| err.get(*k))
            .filter(|v| !v.is_null())
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(": "),
        other => other.to_string(),
    };
    if text.trim().is_empty() {
        None
    } else {
        Some(text.chars().take(300).collect())
    }
}

impl OpenAiSseStream {
    /// 创建新的 OpenAI SSE 流解析器
    pub fn new(stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            stream,
            sse: SseBuffer::new(),
            done: false,
            pending_chunks: std::collections::VecDeque::new(),
            pending_error: None,
        }
    }

    /// 解析并归类单条 `data:` 载荷。
    ///
    /// 关键区分（2026-10-31 20:10 会话的诊断噪音就是这里缺了分类）：
    /// - 连 JSON 都不是 → 真丢弃，计入 [`SSE_PARSE_DROP_COUNT`]；
    /// - 自称 chunk（带 `choices`）却解析不出来 → 同样算丢弃，参数可能就丢在这；
    /// - 合法 JSON 但没有 `choices`/`usage`（网关心跳、元数据）→ 忽略，不算丢弃；
    /// - 上游 `error` 对象 → 作为流错误上抛，而不是当成「解析失败」吞掉。
    fn parse_payload(data: &str) -> PayloadKind {
        let value: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return PayloadKind::Malformed(payload_preview(data)),
        };
        // 错误对象必须排在最前：`ChatStreamChunk` 容忍缺省字段，`{"error":...}`
        // 也能被反序列化成一条空 chunk，不先判就会把上游错误吞成「什么都没发生」。
        if let Some(err) = upstream_error_text(&value) {
            return PayloadKind::Upstream(err);
        }
        // 既无 choices 也无 usage：心跳 / 元数据。不是丢包，也不必产出空 chunk。
        if value.get("choices").is_none() && value.get("usage").is_none() {
            return PayloadKind::Ignored;
        }
        let Ok(mut chunk) = serde_json::from_str::<ChatStreamChunk>(data) else {
            // 带 choices（或用量）却解析不出来：正文/参数可能就丢在这里
            return PayloadKind::Malformed(payload_preview(data));
        };
        // 逐请求缓存命中日志：usage 只在收尾块出现一次，此处即每请求一条
        // （本解析器属于 OpenAiProvider，provider 类型即 OpenAI）
        if let Some(u) = chunk.usage.as_ref() {
            u.log_cache_hit(&chunk.model, crate::provider::ProviderType::OpenAI);
        }
        // DeepSeek 的 reasoning_content 与 Ecloud 聚合平台的 reasoning（serde alias 已并入）
        // 均映射为 thinking 增量，避免长推理阶段前端一片空白
        //
        // v1.0.444：部分聚合网关 / 推理模型（如 space-bunny 在仅返回工具调用的轮次）
        // 把完整 reasoning 放在最后一个 chunk 的 `choices[].message.reasoning_content`
        // （而非逐 delta 流式）。常规 OpenAI 流没有该字段，这里用 raw JSON 兜底提取，
        // 仅当 delta 阶段未收到任何思考时并入 delta.thinking，避免「只有工具调用、没有思考」。
        let final_reasoning: Option<String> = value
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|ch| ch.get("message").or_else(|| value.get("message")))
            .and_then(|m| {
                m.get("reasoning_content")
                    .or_else(|| m.get("reasoning"))
                    .and_then(|r| r.as_str())
                    .map(|s| s.to_string())
            });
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
        // TT-004: 捕获引擎直接返回的真实 token id（OpenEnv RFC 006：绝不本地重分词）。
        // 仅 vLLM/SGLang 以 --return-tokens-as-token-ids 启动时才有这些字段；
        // 普通 provider 没有则保持 None，逐字节兼容既有流。
        capture_engine_token_ids(&value, &mut chunk);
        PayloadKind::Chunk(Box::new(chunk))
    }

    /// 解析一个 SSE 事件里的全部 `data:` 载荷。
    ///
    /// 同一事件的多个 data 行按 SSE 规范应拼成一条 JSON，但部分聚合网关会把多条
    /// 完整 JSON 分放在同一事件的各行里，所以拼接失败后还要逐行兜底——只有拼、逐行
    /// 两种尝试都失败的载荷才算真丢弃（此前所有失败都静默返回 None，工具调用参数
    /// 就是这么消失的）。
    fn parse_event_payloads(payloads: &[&str]) -> ParsedEvent {
        let mut parsed = ParsedEvent::default();
        if payloads.is_empty() {
            return parsed;
        }
        if payloads.len() > 1 {
            if let PayloadKind::Chunk(chunk) = Self::parse_payload(&payloads.join("\n")) {
                parsed.chunks.push(*chunk);
                return parsed;
            }
        }
        for payload in payloads {
            match Self::parse_payload(payload) {
                PayloadKind::Chunk(chunk) => parsed.chunks.push(*chunk),
                PayloadKind::Ignored => {}
                PayloadKind::Upstream(msg) => {
                    if parsed.upstream_error.is_none() {
                        parsed.upstream_error = Some(msg);
                    }
                }
                PayloadKind::Malformed(preview) => parsed.malformed.push(preview),
            }
        }
        parsed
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
            // 同事件里的 chunk 已产出完毕，再把上游错误交给上层
            if let Some(err) = this.pending_error.take() {
                return Poll::Ready(Some(Err(err)));
            }
            if this.done {
                return Poll::Ready(None);
            }
            // 先守上限再提取：take_event 会推进游标，
            // 若提取后再判上限，该事件会随 Pending 一起丢失。
            if iterations >= SSE_MAX_ITEMS_PER_POLL {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            // 从缓冲区提取完整的 SSE 事件
            match this.sse.take_event() {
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
                    let parsed = Self::parse_event_payloads(&payloads);
                    for chunk in parsed.chunks {
                        this.pending_chunks.push_back(chunk);
                    }
                    if !parsed.malformed.is_empty() {
                        note_sse_parse_drops(&parsed.malformed);
                    }
                    if let Some(msg) = parsed.upstream_error {
                        // 已产出的 chunk 仍会先被取走（循环顶部），错误随后上抛，
                        // 由 collect_stream 标记 stream_interrupted 并自动续写。
                        this.pending_error = Some(ModelError::StreamError(format!(
                            "上游流式响应报错: {}",
                            msg
                        )));
                        this.done = true;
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
                            if this.sse.len() + bytes.len() > SSE_MAX_BUFFER_SIZE {
                                this.done = true;
                                return Poll::Ready(Some(Err(ModelError::ParseError(
                                    format!(
                                        "SSE 缓冲区超过上限 ({} bytes)，上游数据格式异常（缺少事件分隔符）",
                                        SSE_MAX_BUFFER_SIZE
                                    )
                                ))));
                            }
                            this.sse.push_bytes(&bytes);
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
                            signature: None,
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

    fn supports_forced_tool_choice(&self) -> bool {
        self.inner.supports_forced_tool_choice()
    }

    /// 结构化输出能力跟着内部 OpenAiProvider 走（DeepSeek 官方支持 json_object）
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.inner.structured_output_support()
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    /// v1.0.588：能力声明同样委托内部 OpenAiProvider（一次请求解析）
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.inner.list_models_with_capabilities().await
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

    fn supports_forced_tool_choice(&self) -> bool {
        self.inner.supports_forced_tool_choice()
    }

    /// 结构化输出能力跟着内部 OpenAiProvider 走
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.inner.structured_output_support()
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    /// v1.0.588：能力声明同样委托内部 OpenAiProvider（一次请求解析）
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.inner.list_models_with_capabilities().await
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

    fn supports_forced_tool_choice(&self) -> bool {
        self.inner.supports_forced_tool_choice()
    }

    /// 结构化输出能力跟着内部 OpenAiProvider 走
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.inner.structured_output_support()
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    /// v1.0.588：能力声明同样委托内部 OpenAiProvider（一次请求解析）
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.inner.list_models_with_capabilities().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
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

    fn supports_forced_tool_choice(&self) -> bool {
        self.inner.supports_forced_tool_choice()
    }

    /// 结构化输出能力跟着内部 OpenAiProvider 走（OpenRouter 透传 response_format）
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.inner.structured_output_support()
    }

    /// OpenRouter 统一接受 `reasoning_effort`（按模型能力透传）；
    /// §8.7 compat.reasoning_effort=false 时委托主实现强制关闭。
    fn supports_reasoning_effort(&self) -> bool {
        self.inner.supports_reasoning_effort()
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    /// v1.0.588：能力声明同样委托内部 OpenAiProvider（一次请求解析）
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.inner.list_models_with_capabilities().await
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

    fn supports_forced_tool_choice(&self) -> bool {
        self.inner.supports_forced_tool_choice()
    }

    /// 结构化输出能力跟着内部 OpenAiProvider 走（Groq 只接受 json_object）
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.inner.structured_output_support()
    }

    /// P1-1：OpenAI 兼容端点动态模型目录刷新（委托内部 OpenAiProvider）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    /// v1.0.588：能力声明同样委托内部 OpenAiProvider（一次请求解析）
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.inner.list_models_with_capabilities().await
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

    fn supports_forced_tool_choice(&self) -> bool {
        self.inner.supports_forced_tool_choice()
    }

    /// 结构化输出能力跟着内部 OpenAiProvider 走（Ollama 新版支持 json 格式）
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        self.inner.structured_output_support()
    }

    /// P1-1：Ollama 兼容端点动态模型目录刷新（委托内部 OpenAiProvider 的 /v1/models）
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        self.inner.list_models().await
    }

    /// v1.0.588：能力声明同样委托内部 OpenAiProvider
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        self.inner.list_models_with_capabilities().await
    }

    fn config(&self) -> &ProviderConfig {
        self.inner.config()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderConfig;

    /// v1.0.588：网关 `/v1/models` 的推理能力声明必须被保留（此前只取 id，能力被丢弃）。
    #[test]
    fn catalog_capabilities_extract_reasoning_from_gateway_declarations() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"data":[
                {"id":"raccoon/sn-qwen4-max-p","reasoning":true,
                 "supported_parameters":["tools","reasoning"],"reasoning_levels":[]},
                {"id":"plain-model","reasoning":false},
                {"id":"effort-style","supported_parameters":["reasoning_effort"]},
                {"id":"no-capability"}
            ]}"#,
        )
        .unwrap();
        let (models, reasoning) = parse_catalog_capabilities(&json);
        assert_eq!(models.len(), 4);
        assert!(reasoning.contains(&"raccoon/sn-qwen4-max-p".to_string()));
        assert!(reasoning.contains(&"effort-style".to_string()));
        assert!(!reasoning.contains(&"plain-model".to_string()));
        assert!(!reasoning.contains(&"no-capability".to_string()));
    }

    fn cfg(base_url: &str, extra: &[(&str, &str)]) -> ProviderConfig {
        let mut c = ProviderConfig::openai("test");
        c.base_url = base_url.to_string();
        for (k, v) in extra {
            c.extra.insert(k.to_string(), v.to_string());
        }
        c
    }

    /// 400 探测计划：默认先放弃只影响用量统计的 `stream_options`，保住会话路由键；
    /// 错误文案点名字段时先试被点名的那个（v1.0.640）。
    #[test]
    fn optional_field_probe_order_protects_cache_key_by_default() {
        let both = serde_json::json!({
            "stream_options": {"include_usage": true},
            "prompt_cache_key": "sinocode-session-abc",
        });
        assert_eq!(
            probe_order(&both, "HTTP 400: unsupported parameter"),
            vec![OptionalField::StreamOptions, OptionalField::PromptCacheKey]
        );
        assert_eq!(
            probe_order(&both, "HTTP 400: Unknown argument: prompt_cache_key"),
            vec![OptionalField::PromptCacheKey, OptionalField::StreamOptions]
        );
        assert_eq!(
            probe_order(&both, "HTTP 400: unrecognized stream_options"),
            vec![OptionalField::StreamOptions, OptionalField::PromptCacheKey]
        );

        // 只带其中一个字段时不做多余探测
        let only_key = serde_json::json!({"prompt_cache_key": "k"});
        assert_eq!(
            probe_order(&only_key, "HTTP 400: prompt_cache_key"),
            vec![OptionalField::PromptCacheKey]
        );
        assert!(probe_order(&serde_json::json!({"model": "m"}), "HTTP 400").is_empty());
    }

    /// 冷却期过后必须自动恢复发送，不能像旧 bool 那样一次 400 永久杀死能力。
    #[test]
    fn optional_field_cooldown_expires_and_resumes() {
        let p = OpenAiProvider::new(cfg("https://api.openai.com/v1", &[])).unwrap();
        let req = ChatRequest::new("m1", vec![ChatMessage::user("hi")])
            .with_prompt_cache_key("sinocode-session-abc");
        p.prompt_cache_key_disabled_until
            .store(probe_now_secs() + 3600, Ordering::Relaxed);
        p.stream_options_disabled_until
            .store(probe_now_secs() + 3600, Ordering::Relaxed);
        let body = p.build_request_body(&req, true);
        assert!(body.get("prompt_cache_key").is_none());
        assert!(body.get("stream_options").is_none());

        // 冷却过期（截止时刻早于 now）→ 两条字段都恢复发送
        p.prompt_cache_key_disabled_until
            .store(probe_now_secs().saturating_sub(1), Ordering::Relaxed);
        p.stream_options_disabled_until
            .store(probe_now_secs().saturating_sub(1), Ordering::Relaxed);
        let body = p.build_request_body(&req, true);
        assert_eq!(body["prompt_cache_key"], "sinocode-session-abc");
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    /// 前缀缓存不变量（**请求体字节级**）：同一会话连续两轮，第二轮的 `messages`
    /// 数组必须以第一轮为逐字节前缀，且两个可选字段的携带口径两轮一致。
    ///
    /// 这是比 `cache_tracker` 在线诊断更硬的闸门：任何"在历史中段插入/改写内容"
    /// 的改动（动态 system 误留原位、few-shot 重排、每轮重建系统消息等）都会让
    /// 本测试失败，不必等到线上账本命中率掉下去才发现。
    #[test]
    fn request_body_messages_are_byte_prefix_stable_across_turns() {
        let p = OpenAiProvider::new(cfg("https://api.openai.com/v1", &[])).unwrap();
        let keyed = |messages: Vec<ChatMessage>| {
            ChatRequest::new("m1", messages).with_prompt_cache_key("sinocode-session-abc")
        };

        let mut messages = vec![
            ChatMessage::system("STATIC TIER1"),
            ChatMessage::system("SEMI TIER2"),
            ChatMessage::user("第一问"),
        ];
        let first = p.build_request_body(&keyed(messages.clone()), true);
        let first_msgs = first["messages"].as_array().unwrap().clone();

        // 第二轮：助手回答 + 工具调用 + 工具结果 + 逐轮变化的动态后缀 + 新用户输入
        messages.push(ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: "c1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "list_directory".into(),
                    arguments: "{}".into(),
                },
            }],
        ));
        messages.push(ChatMessage::tool_result("c1", "[]"));
        let mut dynamic = ChatMessage::system("ITER-2 动态后缀");
        dynamic.name = Some(DYNAMIC_SYSTEM_NAME.to_string());
        messages.push(dynamic);
        messages.push(ChatMessage::user("第二问"));

        let second = p.build_request_body(&keyed(messages), true);
        let second_msgs = second["messages"].as_array().unwrap();

        assert!(second_msgs.len() > first_msgs.len());
        for (i, m) in first_msgs.iter().enumerate() {
            assert_eq!(
                &second_msgs[i], m,
                "第 {i} 条消息字节漂移，按最长公共前缀匹配的自动缓存会在此处失效"
            );
        }
        // 可选字段口径跨轮一致：400 探测只允许逐字段降级，不允许随轮次抖动
        assert_eq!(first["prompt_cache_key"], second["prompt_cache_key"]);
        assert_eq!(first["stream_options"], second["stream_options"]);
        // 动态后缀只落在当轮末条 user，不进入历史
        assert_eq!(second_msgs[2]["content"], "第一问");
    }

    /// 三档门控（对标 Pi promptCacheKeyMode）：auto 有键即发（400 探测降级）、
    /// enabled 放行、disabled 从不发；请求级键优先于配置级键。
    #[test]
    fn resolve_prompt_cache_key_gating() {
        let req_key = Some("sinocode-session-abc");

        // auto（缺省）+ 官方域名：发请求级键
        let p = OpenAiProvider::new(cfg("https://api.openai.com/v1", &[])).unwrap();
        assert_eq!(
            p.resolve_prompt_cache_key(req_key).as_deref(),
            Some("sinocode-session-abc")
        );

        // auto + 非 official（未探测）：发请求级键——网关（Magpie/workbuddy 等）
        // 支持按 key 做缓存亲和，首次请求若 400 由请求层探测降级，不在此拦。
        let p = OpenAiProvider::new(cfg("https://open.bigmodel.cn/api/paas/v4", &[])).unwrap();
        assert_eq!(
            p.resolve_prompt_cache_key(req_key).as_deref(),
            Some("sinocode-session-abc")
        );

        // auto + 非 official + 显式配置键：放行，请求级键优先
        let p = OpenAiProvider::new(cfg(
            "https://open.bigmodel.cn/api/paas/v4",
            &[("prompt_cache_key", "cfg-key")],
        ))
        .unwrap();
        assert_eq!(
            p.resolve_prompt_cache_key(req_key).as_deref(),
            Some("sinocode-session-abc")
        );

        // enabled：非官方域也发
        let p = OpenAiProvider::new(cfg(
            "https://open.bigmodel.cn/api/paas/v4",
            &[("prompt_cache_key_mode", "enabled")],
        ))
        .unwrap();
        assert_eq!(
            p.resolve_prompt_cache_key(req_key).as_deref(),
            Some("sinocode-session-abc")
        );

        // disabled：官方域也不发
        let p = OpenAiProvider::new(cfg(
            "https://api.openai.com/v1",
            &[("prompt_cache_key_mode", "disabled")],
        ))
        .unwrap();
        assert_eq!(p.resolve_prompt_cache_key(req_key), None);

        // 请求键缺失时回落配置级键（enabled）
        let p = OpenAiProvider::new(cfg(
            "https://open.bigmodel.cn/api/paas/v4",
            &[
                ("prompt_cache_key_mode", "enabled"),
                ("prompt_cache_key", "cfg-key"),
            ],
        ))
        .unwrap();
        assert_eq!(p.resolve_prompt_cache_key(None).as_deref(), Some("cfg-key"));
    }

    /// 400 探测降级：网关不识别 `prompt_cache_key` 时，`auto`/`enabled` 都停发，
    /// 避免每次请求都多一次注定失败的往返。探测标志置 false 后，即使 auto 也返回 None。
    #[test]
    fn resolve_prompt_cache_key_stops_after_gateway_rejects() {
        // auto：探测降级后停发
        let p = OpenAiProvider::new(cfg("https://open.bigmodel.cn/api/paas/v4", &[])).unwrap();
        p.disable_optional_field_for_test(OptionalField::PromptCacheKey);
        assert_eq!(
            p.resolve_prompt_cache_key(Some("sinocode-session-abc")),
            None
        );

        // enabled：探测降级后同样停发（继续发送只会每次多一次 400）
        let p = OpenAiProvider::new(cfg(
            "https://api.openai.com/v1",
            &[("prompt_cache_key_mode", "enabled")],
        ))
        .unwrap();
        p.disable_optional_field_for_test(OptionalField::PromptCacheKey);
        assert_eq!(
            p.resolve_prompt_cache_key(Some("sinocode-session-abc")),
            None
        );

        // disabled 不受探测标志影响：本来就从不发
        let p = OpenAiProvider::new(cfg(
            "https://api.openai.com/v1",
            &[("prompt_cache_key_mode", "disabled")],
        ))
        .unwrap();
        p.disable_optional_field_for_test(OptionalField::PromptCacheKey);
        assert_eq!(
            p.resolve_prompt_cache_key(Some("sinocode-session-abc")),
            None
        );
    }

    /// 回归（11-16 审计）：流式请求体必须与 `chat()` 同口径携带会话缓存路由键。
    /// 旧实现 chat_stream 只读配置级键，这条断言在旧代码上会失败。
    #[test]
    fn streaming_body_carries_session_prompt_cache_key() {
        let p = OpenAiProvider::new(cfg(
            "https://open.bigmodel.cn/api/paas/v4",
            &[("prompt_cache_key_mode", "enabled")],
        ))
        .unwrap();
        let req = ChatRequest::new("m1", vec![ChatMessage::user("hi")])
            .with_prompt_cache_key("sinocode-session-abc");

        let stream_body = p.build_request_body(&req, true);
        assert_eq!(stream_body["stream"], true);
        assert_eq!(
            stream_body["prompt_cache_key"], "sinocode-session-abc",
            "流式路径必须携带请求级会话缓存路由键"
        );

        let plain_body = p.build_request_body(&req, false);
        assert_eq!(plain_body["stream"], false);
        assert_eq!(plain_body["prompt_cache_key"], "sinocode-session-abc");
    }

    /// 流式路径必须沿用同一套三档门控：auto 有键即发（400 探测降级）、
    /// disabled 从不发。
    #[test]
    fn streaming_body_respects_prompt_cache_key_gating() {
        let req = ChatRequest::new("m1", vec![ChatMessage::user("hi")])
            .with_prompt_cache_key("session-key");

        // auto（缺省）+ 聚合网关：有键即发——网关若 400，由请求层探测降级，
        // 不在此处拦。
        let p = OpenAiProvider::new(cfg("https://open.bigmodel.cn/api/paas/v4", &[])).unwrap();
        assert_eq!(
            p.build_request_body(&req, true)["prompt_cache_key"],
            "session-key"
        );

        // disabled：连官方域也不发
        let p = OpenAiProvider::new(cfg(
            "https://api.openai.com/v1",
            &[("prompt_cache_key_mode", "disabled")],
        ))
        .unwrap();
        assert!(p
            .build_request_body(&req, true)
            .get("prompt_cache_key")
            .is_none());

        // auto + 官方域：发请求级键
        let p = OpenAiProvider::new(cfg("https://api.openai.com/v1", &[])).unwrap();
        assert_eq!(
            p.build_request_body(&req, true)["prompt_cache_key"],
            "session-key"
        );

        // 探测降级后：auto + 网关停发，避免每次请求都多一次注定失败的 400 往返
        let p = OpenAiProvider::new(cfg("https://open.bigmodel.cn/api/paas/v4", &[])).unwrap();
        p.disable_optional_field_for_test(OptionalField::PromptCacheKey);
        assert!(p
            .build_request_body(&req, true)
            .get("prompt_cache_key")
            .is_none());
    }

    /// 默认路径（未设置 structured_output）请求体必须**不含** `response_format`：
    /// 这是「默认行为保持现状、wire 字节不变」的硬约束。
    #[test]
    fn body_omits_response_format_when_structured_output_unset() {
        let p = OpenAiProvider::new(cfg("https://api.openai.com/v1", &[])).unwrap();
        let req = ChatRequest::new("m1", vec![ChatMessage::user("hi")]);
        assert!(p
            .build_request_body(&req, false)
            .get("response_format")
            .is_none());
        assert!(p
            .build_request_body(&req, true)
            .get("response_format")
            .is_none());
    }

    /// 开启 JSON 模式后，请求体必须带 `response_format`，且流式/非流式同口径。
    #[test]
    fn body_carries_response_format_when_json_mode_enabled() {
        let p = OpenAiProvider::new(cfg("https://api.deepseek.com/v1", &[])).unwrap();
        let req = ChatRequest::new("m1", vec![ChatMessage::user("hi")])
            .with_structured_output(crate::structured_output::StructuredOutputConfig::json());

        let plain = p.build_request_body(&req, false);
        assert_eq!(plain["response_format"]["type"], "json_object");
        let stream = p.build_request_body(&req, true);
        assert_eq!(stream["response_format"]["type"], "json_object");
    }

    /// JSON Schema 模式：官方 OpenAI 档位支持，`json_schema` 字段原样透传。
    #[test]
    fn body_carries_json_schema_for_official_openai() {
        let p = OpenAiProvider::new(cfg("https://api.openai.com/v1", &[])).unwrap();
        let schema = crate::structured_output::StructuredOutputConfig::with_schema(
            crate::structured_output::JsonSchemaDefinition {
                name: "verdict".to_string(),
                description: String::new(),
                strict: true,
                schema: serde_json::json!({
                    "type": "object",
                    "properties": {"ok": {"type": "boolean"}},
                    "required": ["ok"],
                    "additionalProperties": false,
                }),
            },
        );
        let req =
            ChatRequest::new("m1", vec![ChatMessage::user("hi")]).with_structured_output(schema);
        let body = p.build_request_body(&req, false);
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["response_format"]["json_schema"]["name"], "verdict");
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    }

    /// 越档请求必须在**发送前**报 `UnsupportedFeature`，而不是静默丢掉约束。
    #[test]
    fn json_schema_on_non_schema_endpoint_is_rejected_before_send() {
        let p = OpenAiProvider::new(cfg("https://api.deepseek.com/v1", &[])).unwrap();
        let schema = crate::structured_output::StructuredOutputConfig::with_schema(
            crate::structured_output::JsonSchemaDefinition {
                name: "verdict".to_string(),
                description: String::new(),
                strict: true,
                schema: serde_json::json!({"type": "object"}),
            },
        );
        let req =
            ChatRequest::new("m1", vec![ChatMessage::user("hi")]).with_structured_output(schema);
        let err = p
            .ensure_structured_output_supported(&req)
            .expect_err("只支持 json_object 的端点必须拒绝 JSON Schema 约束");
        assert!(
            matches!(err, ModelError::UnsupportedFeature(_)),
            "越档错误必须是 UnsupportedFeature，实际: {err:?}"
        );
        // 不越档（JSON 模式）时放行
        let ok_req = ChatRequest::new("m1", vec![ChatMessage::user("hi")])
            .with_structured_output(crate::structured_output::StructuredOutputConfig::json());
        assert!(p.ensure_structured_output_supported(&ok_req).is_ok());
    }

    /// OpenAI 兼容子类必须把内部能力档位透出去，否则上层（如 Goal Gate）
    /// 会在「provider 自报支持」这一步拿到默认的 `None` 而静默降级。
    #[test]
    fn openai_compatible_subclasses_delegate_structured_output_support() {
        let c = cfg("https://api.deepseek.com/v1", &[]);
        assert_eq!(
            DeepSeekProvider::new(c.clone())
                .unwrap()
                .structured_output_support(),
            crate::structured_output::StructuredOutputSupport::Json
        );
        assert_eq!(
            QwenProvider::new(c.clone())
                .unwrap()
                .structured_output_support(),
            crate::structured_output::StructuredOutputSupport::Json
        );
        assert_eq!(
            OllamaProvider::new(c).unwrap().structured_output_support(),
            crate::structured_output::StructuredOutputSupport::Json
        );
    }

    /// TT-003: extra_body 中的 LoRA / token 捕获参数合并进请求体；
    /// 核心协议字段（model/messages）不被覆盖；未配置时字节不变。
    #[test]
    fn extra_body_injected_without_overriding_core_fields() {
        let extra = r#"{"lora":"pi-adapter","return_token_ids":true,"model":"HACKED"}"#;
        let c = cfg("http://localhost:8000/v1", &[("extra_body_json", extra)]);
        let provider = OpenAiProvider::new(c).unwrap();
        let req = ChatRequest::new("qwen3.8-27b", vec![]);
        let body = provider.build_request_body(&req, false);
        assert_eq!(body["lora"], "pi-adapter");
        assert_eq!(body["return_token_ids"], true);
        // 核心字段由 build_request_body 生成，用户配置无法覆盖
        assert_eq!(body["model"], "qwen3.8-27b");
    }

    /// TT-003: 未配置 extra_body 时请求体不含任何额外字段（缓存字节兼容）
    #[test]
    fn no_extra_body_keeps_request_body_clean() {
        let c = cfg("http://localhost:8000/v1", &[]);
        let provider = OpenAiProvider::new(c).unwrap();
        let req = ChatRequest::new("m", vec![]);
        let body = provider.build_request_body(&req, false);
        assert!(body.get("lora").is_none());
        assert!(body.get("return_token_ids").is_none());
        assert!(body.get("extra_body_json").is_none());
    }

    /// TT-004: 从 vLLM SSE JSON 捕获真实 token id / logprob（绝不本地重分词）
    #[test]
    fn capture_engine_token_ids_from_vllm_payload() {
        let json = serde_json::json!({
            "prompt_token_ids": [10, 20, 30],
            "choices": [{
                "delta": {"content": "hi"},
                "token_ids": [40, 50],
                "logprobs": {"content": [
                    {"token": "token_id:40", "logprob": -0.1},
                    {"token": "token_id:50", "logprob": -0.25}
                ]}
            }],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        });
        let mut chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "x".into(),
            model: "m".into(),
            ..serde_json::from_value(serde_json::json!({"choices": [], "id": "x", "model": "m"}))
                .unwrap()
        };
        capture_engine_token_ids(&json, &mut chunk);
        assert_eq!(chunk.prompt_token_ids, Some(vec![10, 20, 30]));
        assert_eq!(chunk.completion_token_ids, Some(vec![40, 50]));
        assert_eq!(chunk.per_token_logps, Some(vec![-0.1, -0.25]));
    }

    /// TT-004: 普通 provider 无 token id 字段时保持 None（逐字节兼容）
    #[test]
    fn capture_engine_token_ids_absent_on_normal_provider() {
        let json = serde_json::json!({
            "choices": [{"delta": {"content": "hi"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        });
        let mut chunk: ChatStreamChunk = serde_json::from_value(serde_json::json!({
            "id": "x", "model": "m", "choices": [{"index": 0, "delta": {"content": "hi"}}]
        }))
        .unwrap();
        capture_engine_token_ids(&json, &mut chunk);
        assert!(chunk.prompt_token_ids.is_none());
        assert!(chunk.completion_token_ids.is_none());
        assert!(chunk.per_token_logps.is_none());
    }

    #[test]
    fn logprob_mode_probe_distinguishes_processed_from_raw() {
        assert_eq!(
            OpenAiProvider::classify_logprob_mode(6.75, 3.375),
            EngineLogprobMode::Processed
        );
        assert_eq!(
            OpenAiProvider::classify_logprob_mode(6.75, 6.75),
            EngineLogprobMode::Raw
        );
        assert_eq!(
            OpenAiProvider::classify_logprob_mode(0.0, 0.0),
            EngineLogprobMode::Unknown
        );
    }

    /// 官方 OpenAI 的 `-9999.0` 是「logprob 不可用」占位值，不是真实概率。
    ///
    /// 一旦把它当真实对数概率落盘，训练侧会拿假信号做重要性采样。这里必须
    /// 丢掉该位置并记告警——长度随之小于 token 数，下游据此拒绝该样本。
    #[test]
    fn capture_drops_unavailable_logprob_sentinel() {
        let json = serde_json::json!({
            "prompt_token_ids": [10, 20],
            "choices": [{
                "delta": {"content": "hi"},
                "token_ids": [40, 50, 60],
                "logprobs": {"content": [
                    {"token": "token_id:40", "logprob": -0.1},
                    {"token": "token_id:50", "logprob": -9999.0},
                    {"token": "token_id:60", "logprob": -0.3}
                ]}
            }]
        });
        let mut chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "x".into(),
            model: "m".into(),
            ..serde_json::from_value(serde_json::json!({"choices": [], "id": "x", "model": "m"}))
                .unwrap()
        };
        capture_engine_token_ids(&json, &mut chunk);
        // token id 照旧保留（它们是真的，可作 context）
        assert_eq!(chunk.completion_token_ids, Some(vec![40, 50, 60]));
        // 但 logprob 只剩真实的两条，不能与 3 个 token 对齐
        assert_eq!(chunk.per_token_logps, Some(vec![-0.1, -0.3]));
        assert!(
            chunk
                .capture_warnings
                .contains(&"logprob_unavailable_sentinel".to_string()),
            "必须记专属告警，实际: {:?}",
            chunk.capture_warnings
        );
        assert!(
            !chunk
                .per_token_logps
                .as_ref()
                .unwrap()
                .iter()
                .any(|lp| *lp <= -9999.0),
            "占位值绝不能进 per_token_logps"
        );
    }

    /// 全部位置都是占位值时：只保留 token id，不产出任何 logprob
    #[test]
    fn capture_all_sentinels_yields_tokens_without_logprobs() {
        let json = serde_json::json!({
            "choices": [{
                "token_ids": [1, 2],
                "logprobs": {"content": [
                    {"token": "token_id:1", "logprob": -9999.0},
                    {"token": "token_id:2", "logprob": -9999.0}
                ]}
            }]
        });
        let mut chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "x".into(),
            model: "m".into(),
            ..serde_json::from_value(serde_json::json!({"choices": [], "id": "x", "model": "m"}))
                .unwrap()
        };
        capture_engine_token_ids(&json, &mut chunk);
        assert_eq!(chunk.completion_token_ids, Some(vec![1, 2]));
        assert!(chunk.per_token_logps.is_none(), "无一条真实 logprob");
        assert!(chunk
            .capture_warnings
            .contains(&"logprob_unavailable_sentinel".to_string()));
    }

    #[test]
    fn capture_drops_logprobs_on_token_sentinel_mismatch() {
        let json = serde_json::json!({
            "choices": [{
                "token_ids": [40, 50],
                "logprobs": {"content": [
                    {"token": "token_id:40", "logprob": -0.1},
                    {"token": "token_id:999", "logprob": -0.25}
                ]}
            }]
        });
        let mut chunk: ChatStreamChunk = serde_json::from_value(serde_json::json!({
            "id": "x", "model": "m", "choices": [{"index": 0, "delta": {"content": "hi"}}]
        }))
        .unwrap();
        capture_engine_token_ids(&json, &mut chunk);
        assert_eq!(chunk.completion_token_ids, Some(vec![40, 50]));
        assert!(chunk.per_token_logps.is_none(), "错位 logprob 必须丢弃");
        assert!(chunk
            .capture_warnings
            .contains(&"token_logprob_pairing_mismatch".to_string()));
    }

    fn test_tool(name: &str) -> ToolDefinition {
        ToolDefinition {
            tool_type: "function".to_string(),
            function: FunctionDefinition {
                name: name.to_string(),
                description: "test".to_string(),
                parameters: serde_json::json!({"type":"object","properties":{}}),
            },
            cache_control: None,
        }
    }

    /// 强制工具选择只在明确支持 `tool_choice: "required"` 的厂商放开。
    #[test]
    fn forced_tool_choice_capability_is_conservative() {
        assert!(OpenAiProvider::new(ProviderConfig::openai("k"))
            .unwrap()
            .supports_forced_tool_choice());
        assert!(OpenAiProvider::new(ProviderConfig::deepseek("k"))
            .unwrap()
            .supports_forced_tool_choice());
        // 聚合/兼容端点不透传能力未知的 required，宁可退回 auto
        assert!(!OpenAiProvider::new(ProviderConfig::qwen("k"))
            .unwrap()
            .supports_forced_tool_choice());
        assert!(!OpenAiProvider::new(ProviderConfig::openrouter("k"))
            .unwrap()
            .supports_forced_tool_choice());
        // 运维可显式关闭（网关实测拒绝时）
        assert!(!OpenAiProvider::new(cfg(
            "https://api.openai.com/v1",
            &[("compat_tool_choice", "off")],
        ))
        .unwrap()
        .supports_forced_tool_choice());
        // DeepSeek 包装器必须把内部能力透出，否则生产路径拿不到 Required
        let deepseek = DeepSeekProvider::new(ProviderConfig::deepseek("k")).unwrap();
        assert!(deepseek.supports_forced_tool_choice());
    }

    /// Required 必须写成 OpenAI 字面量 `"required"`，且与 Auto/None 前缀保持兼容。
    #[test]
    fn build_request_body_serializes_required_tool_choice() {
        let provider = OpenAiProvider::new(ProviderConfig::openai("k")).unwrap();
        for (choice, expected) in [
            (ToolChoice::Required, "required"),
            (ToolChoice::Auto, "auto"),
            (ToolChoice::None, "none"),
        ] {
            let request = ChatRequest::new("gpt-test", vec![ChatMessage::user("hi")])
                .with_tools(vec![test_tool("read_file")])
                .with_tool_choice(choice);
            let body = provider.build_request_body(&request, false);
            assert_eq!(body["tool_choice"], expected);
        }
    }
}
