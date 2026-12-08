// =============================================================================
// SinoCode Models - 提供商：AWS Bedrock 提供商
// =============================================================================

use super::*;
use std::sync::atomic::AtomicU64;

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

/// Converse 的缓存断点字段按**模型族**不同，插了不被接受的字段会 400。
///
/// 依据 AWS 文档「Supported models, Regions, and explicit caching limits」的
/// *Fields that accept prompt cache checkpoints* 一列：
///
/// | 模型族 | system | messages | tools |
/// | --- | --- | --- | --- |
/// | Claude（`anthropic.*` / 推理配置文件 / ARN） | ✓ | ✓ | ✓ |
/// | Amazon Nova | ✓ | ✓ | ✗ |
/// | Amazon Ergo | ✓ | ✗ | ✓ |
/// | OpenAI GPT（`openai.*`） | ✗ | ✗ | ✗（Converse 不支持显式缓存） |
///
/// 未识别的模型按 Claude 口径（最宽）处理：真不支持时由「400 → 剥离 → 6h 冷却」
/// 兜底，行为与修复前一致，不会把请求打死。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CachePointFields {
    pub system: bool,
    pub tools: bool,
    pub messages: bool,
}

impl CachePointFields {
    /// 按模型 id 判定允许的断点字段。
    ///
    /// 用「包含」而非前缀匹配：Bedrock 的模型 id 可能是裸模型
    /// （`anthropic.claude-sonnet-5`）、跨区推理配置文件
    /// （`us.anthropic.claude-sonnet-5`）或完整 ARN。
    pub(super) fn for_model(model: &str) -> Self {
        let m = model.trim().to_ascii_lowercase();
        if m.contains("openai.") || m.contains("gpt-") {
            // GPT-5.6+ 在 Bedrock 上只支持 Responses / InvokeModel 的显式断点，
            // Converse 明确不支持；任何字段都会 ValidationException。
            Self {
                system: false,
                tools: false,
                messages: false,
            }
        } else if m.contains("nova") {
            Self {
                system: true,
                tools: false,
                messages: true,
            }
        } else if m.contains("ergo") {
            Self {
                system: true,
                tools: true,
                messages: false,
            }
        } else {
            Self {
                system: true,
                tools: true,
                messages: true,
            }
        }
    }

    /// 一个字段都不支持（连 `cachePoint` 都不该出现在请求体里）。
    pub(super) fn is_empty(&self) -> bool {
        !self.system && !self.tools && !self.messages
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

    /// 构造 client 时设置的 default_headers 快照。
    ///
    /// `request_with_retry` 重试会切到不带 default_headers 的 fresh client，
    /// 必须把这份头显式烘焙进每次 Request，否则重试请求会丢失认证信息。
    default_headers: reqwest::header::HeaderMap,

    /// `cachePoint` 探测降级的冷却截止时刻（Unix 秒，0 = 从未降级）。
    ///
    /// Converse 的提示缓存是**显式**的：不插 `cachePoint` 就完全不走缓存（该模型
    /// 命中率结构性为 0）。部分模型/区域不支持该字段会返回 ValidationException，
    /// 因此首次失败后剥离 `cachePoint` 重试并进入 6h 冷却，过期再探测。
    cache_points_disabled_until: AtomicU64,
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
            cache_points_disabled_until: AtomicU64::new(0),
        })
    }

    /// 当前是否应携带提示缓存断点。
    ///
    /// `compat_cache_points = off` 优先（用户/运维在实测拒绝时显式关闭）；
    /// 否则按探测冷却判断（确认被拒后 6h 内不发，过期自动重探）。
    fn cache_points_enabled(&self) -> bool {
        if self
            .config
            .extra
            .get("compat_cache_points")
            .map(String::as_str)
            == Some("off")
        {
            return false;
        }
        let until = self.cache_points_disabled_until.load(Ordering::Relaxed);
        until == 0 || probe_now_secs() >= until
    }

    /// 仅用于单测：把冷却截止时刻设成指定值（模拟冷却过期）。
    #[cfg(test)]
    pub(super) fn set_cache_points_cooldown_for_test(&self, until_epoch_secs: u64) {
        self.cache_points_disabled_until
            .store(until_epoch_secs, Ordering::Relaxed);
    }

    /// 确认模型/区域不支持 `cachePoint`：进入冷却期（`now + 6h`）。
    pub(super) fn disable_cache_points(&self) {
        let until = probe_now_secs().saturating_add(OPTIONAL_FIELD_PROBE_COOLDOWN_SECS);
        self.cache_points_disabled_until
            .store(until, Ordering::Relaxed);
    }

    /// 在 Converse 请求体上插入显式提示缓存断点（最多 3 个，低于 4 上限）。
    ///
    /// 位置顺序对应 Converse 的缓存层级：`system`（Tier1/Tier2 稳定前缀）→
    /// `toolConfig.tools`（工具 schema）→ 最后一条消息的 `content` 末尾（滚动覆盖
    /// 对话历史）。不插断点就等于完全不用缓存——这是此前 Bedrock 路径命中率结构性
    /// 为 0 的根因。
    ///
    /// **`cachePoint` 是 content block，不是 Message**：Converse 的 `messages` 数组
    /// 元素必须带 `role` + `content`，把裸 `{"cachePoint":…}` 追加进 `messages` 会
    /// 直接 400（缺 role/content），随后触发剥离重试 + 6h 冷却，缓存永远不生效。
    /// 因此历史断点必须追加到**最后一条消息的 `content` 数组**末尾。
    ///
    /// **断点字段按模型族不同**（见 [`CachePointFields::for_model`]）：插了模型
    /// 不接受的字段同样会 400，进而把整条链路的缓存剥光并进入 6h 冷却。
    pub(super) fn insert_cache_points(body: &mut serde_json::Value, fields: CachePointFields) {
        let point = serde_json::json!({"cachePoint": {"type": "default"}});
        if fields.system {
            if let Some(system) = body.get_mut("system").and_then(|v| v.as_array_mut()) {
                if !system.is_empty() {
                    system.push(point.clone());
                }
            }
        }
        if fields.tools {
            if let Some(tools) = body
                .get_mut("toolConfig")
                .and_then(|v| v.get_mut("tools"))
                .and_then(|v| v.as_array_mut())
            {
                if !tools.is_empty() {
                    tools.push(point.clone());
                }
            }
        }
        if fields.messages {
            if let Some(content) = body
                .get_mut("messages")
                .and_then(|v| v.as_array_mut())
                .and_then(|msgs| msgs.last_mut())
                .and_then(|m| m.get_mut("content"))
                .and_then(|v| v.as_array_mut())
            {
                content.push(point);
            }
        }
    }

    /// 移除请求体中所有 `cachePoint` 元素，返回是否真的移除了。
    pub(super) fn strip_cache_points(body: &mut serde_json::Value) -> bool {
        let mut removed = false;
        if let Some(system) = body.get_mut("system").and_then(|v| v.as_array_mut()) {
            let before = system.len();
            system.retain(|item| item.get("cachePoint").is_none());
            removed |= system.len() != before;
        }
        if let Some(tools) = body
            .get_mut("toolConfig")
            .and_then(|v| v.get_mut("tools"))
            .and_then(|v| v.as_array_mut())
        {
            let before = tools.len();
            tools.retain(|item| item.get("cachePoint").is_none());
            removed |= tools.len() != before;
        }
        // 历史断点在最后一条消息的 `content` 数组内（cachePoint 是 content block），
        // 不能只 retain messages 顶层元素。保留 messages 顶层的清理，兼容旧格式。
        if let Some(messages) = body.get_mut("messages").and_then(|v| v.as_array_mut()) {
            let before = messages.len();
            messages.retain(|item| item.get("cachePoint").is_none());
            removed |= messages.len() != before;
            for msg in messages.iter_mut() {
                if let Some(content) = msg.get_mut("content").and_then(|v| v.as_array_mut()) {
                    let before = content.len();
                    content.retain(|item| item.get("cachePoint").is_none());
                    removed |= content.len() != before;
                }
            }
        }
        removed
    }

    /// 错误是否明确指向 `cachePoint` / 提示缓存不被支持。
    ///
    /// 必须同时是 400/ValidationException 且文案提到缓存：不能凭「任意 400」就剥断点，
    /// 否则鉴权/模型名之类的错误会让缓存被误关。
    pub(super) fn is_cache_point_rejection(err: &str) -> bool {
        let lower = err.to_ascii_lowercase();
        let mentions_cache = lower.contains("cachepoint")
            || lower.contains("cache point")
            || lower.contains("prompt caching")
            || lower.contains("prompt cache");
        let bad_request = err.contains("400")
            || lower.contains("validationexception")
            || lower.contains("bad request");
        mentions_cache && bad_request
    }

    /// 构造 Converse 请求体（`chat` / `chat_stream` 共用）。
    ///
    /// **影响前缀缓存的字段必须在两条发送路径上完全同口径**：`cachePoint` 的插入
    /// 位置、`system`/`tools` 的结构一旦流式与非流式分叉，同会话两类请求就会落到
    /// 不同缓存前缀。
    ///
    /// `model` 必须是**本轮实际请求的模型**（调用点已解析过默认值）：断点字段按
    /// 模型族取舍（Nova 不收 `tools`、Ergo 不收 `messages`、OpenAI GPT 在 Converse
    /// 上完全不支持显式缓存），插错字段会 400 并把整条缓存链路剥光。
    pub(super) fn converse_body(&self, request: &ChatRequest, model: &str) -> serde_json::Value {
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
        if self.cache_points_enabled() {
            let fields = CachePointFields::for_model(model);
            if !fields.is_empty() {
                Self::insert_cache_points(&mut body, fields);
            }
        }
        body
    }

    /// 序列化 + SigV4 签名 + 发送一次（重试交给 `request_with_retry`）。
    ///
    /// 签名绑定 body 字节，因此每次改动 body（如剥离 `cachePoint`）都必须重新走
    /// 本函数重新签名，不能复用旧签。
    async fn post_signed_converse(
        &self,
        model: &str,
        stream: bool,
        body: &serde_json::Value,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> ModelResult<reqwest::Response> {
        let url = self.converse_url(model, stream);
        let body_bytes =
            serde_json::to_vec(body).map_err(|e| ModelError::ParseError(e.to_string()))?;
        let access_key = self.config.api_key.as_deref().unwrap_or("");
        let secret_key = self.config.secret_key.as_deref().unwrap_or("");
        let region = self.region();
        let action = if stream {
            "converse-stream"
        } else {
            "converse"
        };
        let uri = format!("/model/{}/{}", model, action);
        let sig = sign_aws_request(access_key, secret_key, region, "POST", &uri, &body_bytes);
        let builder = self
            .client
            .post(&url)
            .header("Authorization", &sig.authorization)
            .header("x-amz-date", &sig.amz_date)
            .header("x-amz-content-sha256", &sig.content_sha256)
            .body(body_bytes);

        if stream {
            tokio::time::timeout(
                std::time::Duration::from_secs(STREAM_TIMEOUT_SECS),
                request_with_retry(
                    &self.client,
                    &self.default_headers,
                    builder,
                    DEFAULT_MAX_RETRIES,
                    self.config.retry_on_rate_limit,
                    cancel,
                ),
            )
            .await
            .map_err(|_| {
                ModelError::TimeoutError(format!("流式推理超时（{}秒）", STREAM_TIMEOUT_SECS))
            })?
        } else {
            request_with_retry(
                &self.client,
                &self.default_headers,
                builder,
                DEFAULT_MAX_RETRIES,
                self.config.retry_on_rate_limit,
                cancel,
            )
            .await
        }
    }

    /// 发送 Converse 请求；若明确因 `cachePoint` 被拒，剥离断点重签重试一次。
    ///
    /// 全失败时上抛**原始**错误（更贴近用户实际请求），不改变既有错误语义。
    async fn send_converse(
        &self,
        model: &str,
        stream: bool,
        body: &mut serde_json::Value,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> ModelResult<reqwest::Response> {
        let first = self.post_signed_converse(model, stream, body, cancel).await;
        let first_err = match first {
            Ok(resp) => return Ok(resp),
            Err(e) => e,
        };
        let err_msg = format!("{first_err}");
        if !Self::is_cache_point_rejection(&err_msg) || !Self::strip_cache_points(body) {
            return Err(first_err);
        }
        match self.post_signed_converse(model, stream, body, cancel).await {
            Ok(resp) => {
                self.disable_cache_points();
                tracing::info!(
                    "已适配 Bedrock 提示缓存限制（后续请求不再携带 cachePoint，冷却过期后重试）；原始响应: {}",
                    err_msg
                );
                Ok(resp)
            }
            Err(_) => Err(first_err),
        }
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
    pub(super) fn convert_messages(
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
            &self.default_headers,
            self.client
                .get(&url)
                .header("Authorization", &sig.authorization)
                .header("x-amz-date", &sig.amz_date)
                .header("x-amz-content-sha256", &sig.content_sha256),
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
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
            // 不能在构造 body 前把 request.model move 走：`converse_body(&request)`
            // 还要借整个 request。
            request.model.clone()
        };
        // 共用构造器（含提示缓存断点），流式/非流式同口径。
        let mut body = self.converse_body(&request, &model);

        tracing::debug!(
            "Bedrock Converse API 请求: {} ({} 条消息)",
            model,
            request.messages.len()
        );

        let response = self
            .send_converse(&model, false, &mut body, request.cancel_token.as_ref())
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
        // 只有响应体真的带了缓存字段才算已上报（字段缺失 ≠ 真 0 命中）。
        let cache_reported = [
            "cacheReadInputTokens",
            "cacheWriteInputTokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .any(|k| usage.get(k).is_some());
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
            capture: Default::default(),
            id: response_id,
            model,
            choices: vec![Choice {
                index: 0,
                message: assistant_message,
                finish_reason: map_anthropic_finish_reason(bedrock_response["stopReason"].as_str()),
            }],
            usage: Usage {
                cache_fields_reported: cache_reported,
                prompt_tokens: token_u32(Some(&usage), "inputTokens"),
                completion_tokens: token_u32(Some(&usage), "outputTokens"),
                total_tokens: token_u32(Some(&usage), "totalTokens"),
                // Bedrock Converse API（Claude 模型）支持 prompt caching，命中/写入
                // 字段为 `cacheReadInputTokens` / `cacheWriteInputTokens`（camelCase，
                // 与 inputTokens 平铺）；部分直连 Anthropic 协议的端点用 snake_case
                // 的 `cache_read_input_tokens` / `cache_creation_input_tokens`。
                // 两种字段名任一命中即生效（saturating 兜底），取不到保持 0。
                cache_read_input_tokens: token_u32(Some(&usage), "cacheReadInputTokens")
                    .max(token_u32(Some(&usage), "cache_read_input_tokens")),
                cache_creation_input_tokens: token_u32(Some(&usage), "cacheWriteInputTokens")
                    .max(token_u32(Some(&usage), "cache_creation_input_tokens")),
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
            // 不能在构造 body 前把 request.model move 走：`converse_body(&request)`
            // 还要借整个 request。
            request.model.clone()
        };
        // 与 chat() 共用同一个构造器：cachePoint / system / tools 的结构不能分叉，
        // 否则同会话的流式与非流式请求会落到不同缓存前缀。
        let mut body = self.converse_body(&request, &model);

        tracing::debug!(
            "Bedrock Converse Stream API 请求: {} ({} 条消息)",
            model,
            request.messages.len()
        );

        let response = self
            .send_converse(&model, true, &mut body, request.cancel_token.as_ref())
            .await?;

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
    /// SSE 分帧缓冲（累积文本 + 跨读 UTF-8 残字节 + 消费游标，见 `SseBuffer`）
    sse: SseBuffer,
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
    /// 一个 SSE 事件可能含多组 `event:` + 多条 `data:` 行，解析出的结果先入队，
    /// 每次 poll 只产出一条（对齐 OpenAiSseStream 的 pending_chunks）。
    pending_results: std::collections::VecDeque<ModelResult<ChatStreamChunk>>,
}

impl BedrockSseStream {
    /// 创建新的 Bedrock SSE 流解析器
    pub fn new(stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            stream,
            sse: SseBuffer::new(),
            message_id: String::new(),
            model: String::new(),
            done: false,
            input_tokens: 0,
            output_tokens: 0,
            stop_reason: None,
            pending_results: std::collections::VecDeque::new(),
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
                                content: Some(text.to_string()),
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
                // 工具调用参数增量
                else if let Some(input) = delta["toolUse"]["input"].as_str() {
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
                                    arguments: Some(input.to_string()),
                                }]),
                                thinking: None,
                                reasoning_content: None,
                            },
                            finish_reason: None,
                        }],
                        usage: None,
                        thinking_signature: None,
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
                    usage: None,
                    thinking_signature: None,
                }))
            }
            "metadata" => {
                self.input_tokens = token_u32(Some(&parsed["usage"]), "inputTokens");
                self.output_tokens = token_u32(Some(&parsed["usage"]), "outputTokens");
                let total = token_u32(Some(&parsed["usage"]), "totalTokens");
                // 同非流式路径：兼容 camelCase（Bedrock 官方）与 snake_case（Anthropic 协议）
                let cache_read = token_u32(Some(&parsed["usage"]), "cacheReadInputTokens")
                    .max(token_u32(Some(&parsed["usage"]), "cache_read_input_tokens"));
                let cache_creation = token_u32(Some(&parsed["usage"]), "cacheWriteInputTokens")
                    .max(token_u32(
                        Some(&parsed["usage"]),
                        "cache_creation_input_tokens",
                    ));
                // 只有响应体真的带了缓存字段才算已上报（字段缺失 ≠ 真 0 命中）
                let cache_reported = [
                    "cacheReadInputTokens",
                    "cacheWriteInputTokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .any(|k| parsed["usage"].get(k).is_some());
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
                        finish_reason: self.stop_reason.clone(),
                    }],
                    usage: Some(Usage {
                        cache_fields_reported: cache_reported,
                        prompt_tokens: self.input_tokens,
                        completion_tokens: self.output_tokens,
                        total_tokens: total,
                        cache_read_input_tokens: cache_read,
                        cache_creation_input_tokens: cache_creation,
                    }),
                    thinking_signature: None,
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
            // 先消费积压结果，再判 done：同事件里的多条 chunk 必须全部产出
            if let Some(result) = this.pending_results.pop_front() {
                return Poll::Ready(Some(result));
            }
            if this.done {
                return Poll::Ready(None);
            }

            // 先守上限再提取，避免已取出的事件随 Pending 一起丢失
            if iterations >= SSE_MAX_ITEMS_PER_POLL {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }

            if let Some(event_text) = this.sse.take_event() {
                iterations += 1;
                // 按 `event:` 切组、逐组解析全部 `data:` 行（含 \n 拼接 +
                // 逐行兜底）。旧实现的标量 event_type/data 只留最后一组，
                // messageStop / metadata 与前面的 contentBlockDelta 同处一个
                // `\n\n` 块时会被静默丢弃。
                for (event_type, payloads) in sse_event_groups(&event_text) {
                    let results =
                        parse_sse_payloads(&payloads, |data| this.parse_event(event_type, data));
                    for result in results {
                        this.pending_results.push_back(result);
                    }
                }
                continue;
            }

            match this.stream.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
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
