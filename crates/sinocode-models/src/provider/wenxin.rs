// =============================================================================
// SinoCode Models - 提供商：文心一言提供商
// =============================================================================

use super::*;

/// 文心一言 API 提供商
///
/// 使用百度 API，格式与 OpenAI 不同。
/// 需要先获取 access_token，再调用 chat 接口。
pub struct WenxinProvider {
    /// 提供商配置
    config: ProviderConfig,
    /// HTTP 客户端
    client: reqwest::Client,

    /// 构造 client 时设置的 default_headers 快照。
    ///
    /// `request_with_retry` 重试会切到不带 default_headers 的 fresh client，
    /// 必须把这份头显式烘焙进每次 Request，否则重试请求会丢失认证信息。
    default_headers: reqwest::header::HeaderMap,
    /// 内存缓存的 OAuth 令牌（合并为单锁，避免双锁死锁风险）
    token_cache: tokio::sync::RwLock<Option<crate::auth::OAuthToken>>,
    /// 令牌管理器：磁盘持久化 + 跨进程锁内双检（多进程不再各换一份令牌）
    token_manager: crate::auth::OAuthTokenManager,
}

/// 文心 access_token 提前续期窗口（秒）：30 天令牌留 1 天余量
const WENXIN_TOKEN_SKEW_SECS: i64 = 24 * 3600;
/// 文心 access_token 默认时长（秒）：服务端未返回 expires_in 时按 30 天计
const WENXIN_TOKEN_DEFAULT_TTL_SECS: i64 = 30 * 24 * 3600;

impl WenxinProvider {
    /// 创建新的文心一言提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        // 使用共享 HTTP 客户端配置（HTTP/2 keepalive + 连接池）
        let client = build_shared_client_builder()
            // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
            // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
            // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
            .build()
            .map_err(ModelError::HttpError)?;

        Ok(Self {
            config,
            client,
            default_headers: reqwest::header::HeaderMap::new(),
            token_cache: tokio::sync::RwLock::new(None),
            token_manager: crate::auth::OAuthTokenManager::new(
                crate::auth::AuthTokenStore::default(),
            ),
        })
    }

    /// 获取 access_token
    ///
    /// 文心一言使用 OAuth 2.0 client_credentials 获取 access_token，有效期约 30 天。
    ///
    /// 解析顺序（两档兜底）：
    /// 1. 内存缓存命中且未过期 → 直接返回（避免每次请求读盘）。
    /// 2. 交给令牌管理器：读本地持久化令牌（`~/.sinocode/auth/wenxin.json`），
    ///    有效则复用；无效则在**跨进程锁内双检**后重新换取并落盘——多进程同时
    ///    冷启动时只有一个真正去换，其余复用换好的那份。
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

        // 档 2：持久化令牌 + 过期时在跨进程锁内重新换取
        let token = self
            .token_manager
            .ensure_valid_with("wenxin", WENXIN_TOKEN_SKEW_SECS, || self.fetch_new_token())
            .await
            .map_err(|e| match e {
                // 缺凭据是配置问题，别降级成普通 API 错误
                crate::auth::AuthError::MissingCredential(msg) => ModelError::MissingApiKey(msg),
                other => ModelError::ApiError(other.to_string()),
            })?;

        {
            let mut cache = self.token_cache.write().await;
            *cache = Some(token.clone());
        }
        Ok(token.access_token)
    }

    /// 向百度换取新的 access_token（client_credentials 授权码）
    async fn fetch_new_token(&self) -> Result<crate::auth::OAuthToken, crate::auth::AuthError> {
        let now = chrono::Utc::now().timestamp();

        let api_key = self.config.api_key.as_ref().ok_or_else(|| {
            crate::auth::AuthError::MissingCredential("文心 API Key 未配置".to_string())
        })?;
        let secret_key = self.config.secret_key.as_ref().ok_or_else(|| {
            crate::auth::AuthError::MissingCredential("文心 Secret Key 未配置".to_string())
        })?;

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
                crate::auth::AuthError::AcquisitionFailed {
                    provider: "wenxin".to_string(),
                    message: masked,
                }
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
            return Err(crate::auth::AuthError::AcquisitionFailed {
                provider: "wenxin".to_string(),
                message: format!("HTTP {}", status),
            });
        }

        let data: serde_json::Value =
            resp.json()
                .await
                .map_err(|e| crate::auth::AuthError::AcquisitionFailed {
                    provider: "wenxin".to_string(),
                    message: e.to_string(),
                })?;

        let token = data
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| crate::auth::AuthError::AcquisitionFailed {
                provider: "wenxin".to_string(),
                message: "响应缺少 access_token".to_string(),
            })?
            .to_string();

        // 服务端可能返回 expires_in（秒）；未返回时按 30 天兜底
        let issued_at = now;
        let expires_in = data
            .get("expires_in")
            .and_then(|v| v.as_i64())
            .filter(|ttl| *ttl > 0)
            .unwrap_or(WENXIN_TOKEN_DEFAULT_TTL_SECS);

        Ok(crate::auth::OAuthToken::new(
            token,
            None,
            issued_at,
            Some(expires_in),
        ))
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
    pub(super) fn convert_messages(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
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
            &self.default_headers,
            self.client.post(&url).json(&body),
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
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
            capture: Default::default(),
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
                // 文心一言协议没有缓存用量字段：命中率统计必须按「未上报」处理，
                // 否则 0 会被误当成「真 0 命中」拉低整体命中率。
                cache_fields_reported: false,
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
                &self.default_headers,
                self.client.post(&url).json(&body),
                DEFAULT_MAX_RETRIES,
                self.config.retry_on_rate_limit,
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
    /// SSE 分帧缓冲（累积文本 + 跨读 UTF-8 残字节 + 消费游标，见 `SseBuffer`）
    sse: SseBuffer,
    /// 是否完成
    done: bool,
    /// 模型名称（用于构造 ChatStreamChunk）
    model: String,
    /// chunk 计数器（用于 choices index）
    chunk_index: u32,
    /// 一个 SSE 事件可能含多条 `data:` 行，解析出的结果先入队，每次 poll 只
    /// 产出一条（对齐 OpenAiSseStream 的 pending_chunks）。`is_end` 只标记流结束，
    /// 不清空队列——同事件中位于它之后/之前的载荷仍须保序产出。
    pending_results: std::collections::VecDeque<ModelResult<ChatStreamChunk>>,
}

impl WenxinSseStream {
    /// 创建新的文心一言 SSE 流解析器
    pub fn new(
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        model: String,
    ) -> Self {
        Self {
            stream,
            sse: SseBuffer::new(),
            done: false,
            model,
            chunk_index: 0,
            pending_results: std::collections::VecDeque::new(),
        }
    }

    /// 解析单条 `data:` 载荷并构造 chunk。`is_end` 只置位 `done`，不提前
    /// 截断流（旧实现在 `return` 前把 `done=true`，同事件后续载荷全丢）。
    fn parse_event(&mut self, data: &str) -> Option<ModelResult<ChatStreamChunk>> {
        let wenxin_chunk: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return None, // 解析失败跳过此行（与旧行为一致）
        };
        let result_text = wenxin_chunk["result"].as_str().unwrap_or("").to_string();
        let is_end = wenxin_chunk["is_end"].as_bool().unwrap_or(false);
        let id = wenxin_chunk["id"].as_str().unwrap_or("wenxin").to_string();

        let usage = if is_end {
            let u = &wenxin_chunk["usage"];
            if !u.is_null() {
                Some(Usage {
                    // 同非流式：文心协议不返回缓存用量字段
                    cache_fields_reported: false,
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

        let idx = self.chunk_index;
        self.chunk_index += 1;

        let chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id,
            model: self.model.clone(),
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
            thinking_signature: None,
        };

        if is_end {
            self.done = true;
        }
        Some(Ok(chunk))
    }
}

impl Stream for WenxinSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        // R7-FIX-004: 限制单次 poll 的迭代次数，防止调度器饥饿
        let mut iterations = 0usize;

        loop {
            // 先消费积压结果，再判 done：is_end 所在的事件里其余载荷仍须产出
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

            // 尝试从缓冲区提取完整的 SSE 事件
            if let Some(event_text) = this.sse.take_event() {
                iterations += 1;
                // 解析事件里的**全部** `data:` 行（\n 拼接 + 逐行兜底）。
                // 旧实现命中第一条合法 data 行就 return，且 is_end 会提前
                // 置 done，同事件其余载荷全丢。
                let payloads = sse_data_payloads(&event_text);
                let results = parse_sse_payloads(&payloads, |data| this.parse_event(data));
                for result in results {
                    this.pending_results.push_back(result);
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
