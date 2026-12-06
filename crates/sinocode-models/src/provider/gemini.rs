// =============================================================================
// SinoCode Models - 提供商：Gemini 提供商
// =============================================================================

use super::*;

/// Google Gemini API 提供商
///
/// 使用 Google AI Gemini API (https://generativelanguage.googleapis.com/v1beta/)。
/// API Key 通过 query parameter `?key=` 传递，而非 Authorization header。
/// 支持 Gemini 的 system_instruction、tools、generation_config 等参数格式。
pub struct GeminiProvider {
    /// 提供商配置
    config: ProviderConfig,

    /// HTTP 客户端
    client: reqwest::Client,

    /// 构造 client 时设置的 default_headers 快照。
    ///
    /// `request_with_retry` 重试会切到不带 default_headers 的 fresh client，
    /// 必须把这份头显式烘焙进每次 Request，否则重试请求会丢失认证信息。
    default_headers: reqwest::header::HeaderMap,
}

impl GeminiProvider {
    /// 创建新的 Gemini 提供商实例
    pub fn new(config: ProviderConfig) -> ModelResult<Self> {
        let _api_key = config
            .api_key
            .as_ref()
            .ok_or_else(|| ModelError::MissingApiKey("Gemini API Key 未配置".to_string()))?;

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
        })
    }

    /// 构建请求 URL，将 API Key 作为 query parameter 附加
    fn build_url(&self, model: &str, stream: bool) -> String {
        let action = if stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let api_key = self.config.api_key.as_deref().unwrap_or("");
        format!(
            "{}/models/{}:{}?alt=sse&key={}",
            self.config.base_url.trim_end_matches('/'),
            model,
            action,
            api_key
        )
    }

    /// 将通用消息格式转换为 Gemini API 的 contents 格式
    ///
    /// Gemini API 的 contents 使用 `parts` 数组表示消息内容，角色映射：
    /// - user → "user"
    /// - assistant → "model"
    /// - tool → "function"（functionResponse 格式）
    /// - system → 提取到 system_instruction 中
    pub(super) fn convert_messages(
        &self,
        messages: &[ChatMessage],
    ) -> (Vec<serde_json::Value>, Option<serde_json::Value>) {
        let mut contents = Vec::new();
        let mut system_parts: Vec<String> = Vec::new();
        // Tier3 动态后缀不进 system_instruction：Gemini 隐式上下文缓存按
        // 前缀匹配，逐轮变化的 system_instruction 会使整段缓存失效。
        // 收集后并入最后一条真实 user 消息的 parts。
        let mut dynamic_parts: Vec<String> = Vec::new();
        // R-v1.0.384（缓存修复）：system_instruction 是 Gemini 隐式前缀缓存的
        // 一部分，只允许【开头连续】的稳定 system 进入；历史中部的运行时
        // system 提示逐轮出现/消失，进入 system_instruction 会击穿整段缓存，
        // 且语义上也不属于系统前缀——折叠进相邻 user turn 的 parts。
        let mut leading_done = false;
        let mut mid_system_pending: Vec<String> = Vec::new();
        // Gemini 的 functionResponse 按【函数名】与 functionCall 配对（没有 id 字段），
        // 因此需要从历史里的 assistant tool_calls 建 id → name 映射；
        // 直接用 tool_call_id 当 name 会被 API 判定为「响应与调用不匹配」。
        let mut tool_names: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        for m in messages {
            match m.role.as_str() {
                "system" => {
                    let text = m.content.as_text();
                    if m.name.as_deref() == Some(DYNAMIC_SYSTEM_NAME) {
                        if !text.is_empty() {
                            dynamic_parts.push(text);
                        }
                    } else if !leading_done {
                        if !text.is_empty() {
                            system_parts.push(text);
                        }
                    } else if !text.trim().is_empty() {
                        mid_system_pending.push(text.to_string());
                    }
                }
                "user" => {
                    let mut parts = Self::content_to_gemini_parts(&m.content);
                    // 中部 system 提示前置进本条 user（保持 user/model 交替）
                    if !mid_system_pending.is_empty() {
                        let notice = mid_system_pending.join("\n\n");
                        mid_system_pending.clear();
                        let mut merged = vec![serde_json::json!({"text": notice})];
                        merged.append(&mut parts);
                        parts = merged;
                    }
                    contents.push(serde_json::json!({
                        "role": "user",
                        "parts": parts,
                    }));
                }
                "assistant" => {
                    // 先落盘中段 system 提示，避免 user/model 交替被破坏
                    Self::gemini_flush_mid_notice(&mut contents, &mut mid_system_pending);
                    let mut parts = Vec::new();
                    // 提取文本内容
                    let text = m.content.as_text();
                    if !text.is_empty() {
                        parts.push(serde_json::json!({"text": text}));
                    }
                    // 提取工具调用
                    if let Some(tool_calls) = &m.tool_calls {
                        for tc in tool_calls {
                            tool_names
                                .entry(tc.id.clone())
                                .or_insert_with(|| tc.function.name.clone());
                            let args: serde_json::Value =
                                serde_json::from_str(&tc.function.arguments)
                                    .unwrap_or(serde_json::Value::Null);
                            parts.push(serde_json::json!({
                                "functionCall": {
                                    "name": tc.function.name,
                                    "args": args,
                                }
                            }));
                        }
                    }
                    // 如果 parts 为空，添加一个空文本占位
                    if parts.is_empty() {
                        parts.push(serde_json::json!({"text": ""}));
                    }
                    contents.push(serde_json::json!({
                        "role": "model",
                        "parts": parts,
                    }));
                }
                "tool" => {
                    Self::gemini_flush_mid_notice(&mut contents, &mut mid_system_pending);
                    // Gemini 使用 functionResponse 格式
                    let tool_call_id = m.tool_call_id.clone().unwrap_or_default();
                    let response_content: serde_json::Value =
                        serde_json::from_str(&m.content.as_text())
                            .unwrap_or(serde_json::Value::String(m.content.as_text()));
                    // 优先用函数名配对；历史缺失（如裁剪掉 assistant 调用）时退回 id
                    let function_name = tool_names
                        .get(&tool_call_id)
                        .cloned()
                        .unwrap_or_else(|| tool_call_id.clone());
                    contents.push(serde_json::json!({
                        "role": "function",
                        "parts": [{
                            "functionResponse": {
                                "name": function_name,
                                "response": response_content,
                            }
                        }],
                    }));
                }
                _ => {}
            }
            // 首个非 system 消息之后，稳定 system 前缀即告结束
            if m.role.as_str() != "system" {
                leading_done = true;
            }
        }

        // 尾部残留的中段 system 提示（极少见）：作为 user turn 落入对话流
        Self::gemini_flush_mid_notice(&mut contents, &mut mid_system_pending);

        // 动态后缀并入最后一条真实 user 消息（tool 结果在 Gemini 中 role 为
        // "function"，不会被误选）；没有 user 消息时新增一条。
        let dynamic_text = dynamic_parts.join("\n\n");
        if !dynamic_text.is_empty() {
            match contents
                .iter()
                .rposition(|c| c["role"].as_str() == Some("user"))
            {
                Some(idx) => {
                    if let Some(parts) = contents[idx]["parts"].as_array_mut() {
                        parts.push(serde_json::json!({"text": dynamic_text}));
                    }
                }
                None => contents.push(serde_json::json!({
                    "role": "user",
                    "parts": [{"text": dynamic_text}],
                })),
            }
        }

        let system_instruction = if system_parts.is_empty() {
            None
        } else {
            Some(serde_json::json!({
                "parts": system_parts.into_iter().map(|s| serde_json::json!({"text": s})).collect::<Vec<_>>(),
            }))
        };

        (contents, system_instruction)
    }

    /// 落盘历史中部的运行时 system 提示（Gemini 路径）：
    /// 上一条是 user 则追加 text part（保持 model 之前紧跟 user）；
    /// 否则新增一条 user turn，避免 user/model 角色连续违规。
    fn gemini_flush_mid_notice(contents: &mut Vec<serde_json::Value>, pending: &mut Vec<String>) {
        if pending.is_empty() {
            return;
        }
        let notice = pending.join("\n\n");
        pending.clear();
        if notice.trim().is_empty() {
            return;
        }
        match contents.last_mut() {
            Some(last) if last["role"].as_str() == Some("user") => {
                if let Some(parts) = last["parts"].as_array_mut() {
                    parts.push(serde_json::json!({"text": notice}));
                }
            }
            _ => contents.push(serde_json::json!({
                "role": "user",
                "parts": [{"text": notice}],
            })),
        }
    }

    /// 将 MessageContent 转换为 Gemini parts 数组
    fn content_to_gemini_parts(content: &MessageContent) -> Vec<serde_json::Value> {
        match content {
            MessageContent::Text(text) => {
                vec![serde_json::json!({"text": text})]
            }
            MessageContent::Blocks(blocks) => {
                blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(serde_json::json!({"text": text})),
                        ContentBlock::Image { source } => match source {
                            ImageSource::Base64 { media_type, data } => Some(serde_json::json!({
                                "inlineData": {
                                    "mimeType": media_type,
                                    "data": data,
                                }
                            })),
                            ImageSource::Url { url } => Some(serde_json::json!({
                                "fileData": {
                                    "mimeType": "image/png",
                                    "fileUri": url,
                                }
                            })),
                        },
                        ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => {
                            // 这些类型在 content_to_gemini_parts 中不处理（由 convert_messages 处理）
                            None
                        }
                    })
                    .collect()
            }
        }
    }

    /// 将 OpenAI 格式的工具定义转换为 Gemini 格式
    ///
    /// Gemini 需要 functionDeclarations 数组包装在 tools 中。
    fn convert_tools(tools: &[ToolDefinition]) -> Vec<serde_json::Value> {
        let function_declarations: Vec<serde_json::Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.function.name,
                    "description": t.function.description,
                    "parameters": t.function.parameters,
                })
            })
            .collect();

        if function_declarations.is_empty() {
            vec![]
        } else {
            vec![serde_json::json!({
                "functionDeclarations": function_declarations,
            })]
        }
    }

    /// 构建 Gemini API 请求体
    fn build_request_body(&self, request: &ChatRequest) -> serde_json::Value {
        let (contents, system_instruction) = self.convert_messages(&request.messages);

        let mut body = serde_json::json!({
            "contents": contents,
        });

        if let Some(si) = system_instruction {
            body["system_instruction"] = si;
        }

        if let Some(ref tools) = request.tools {
            if !tools.is_empty() {
                body["tools"] = serde_json::json!(Self::convert_tools(tools));
            }
        }

        // 构建 generationConfig
        let mut gen_config = serde_json::json!({});

        if let Some(max_tokens) = request.max_tokens {
            gen_config["maxOutputTokens"] = serde_json::json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            gen_config["temperature"] = serde_json::json!(round_temperature(temperature));
        }
        if let Some(ref stop) = request.stop {
            if !stop.is_empty() {
                gen_config["stopSequences"] = serde_json::json!(stop);
            }
        }

        // 结构化输出：Gemini 用 `generationConfig.responseMimeType` /
        // `responseSchema` 表达约束。默认 `None` 时不写任何字段，请求体字节不变。
        if let Some(structured) = request.structured_output.as_ref() {
            if let Some(fragment) =
                crate::structured_output::build_gemini_response_config(structured)
            {
                if let Some(map) = fragment.as_object() {
                    for (key, value) in map {
                        gen_config[key] = value.clone();
                    }
                }
            }
        }

        if gen_config.as_object().is_none_or(|o| o.is_empty()) {
            // 不发送空的 generationConfig
        } else {
            body["generationConfig"] = gen_config;
        }

        body
    }

    /// 解析 Gemini 非流式响应，转换为统一格式
    fn parse_gemini_response(
        &self,
        response: serde_json::Value,
        model: &str,
    ) -> ModelResult<ChatResponse> {
        let candidates = response["candidates"]
            .as_array()
            .ok_or_else(|| ModelError::ParseError("Gemini 响应缺少 candidates 字段".to_string()))?;

        if candidates.is_empty() {
            return Err(ModelError::ApiError("Gemini 返回空 candidates".to_string()));
        }

        let first = &candidates[0];
        let content = &first["content"];

        // 提取文本内容
        let text_parts: Vec<String> = content["parts"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();

        let combined_text = text_parts.join("");

        // 提取工具调用
        let tool_calls: Vec<ToolCall> = content["parts"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| p.get("functionCall").is_some())
                    .enumerate()
                    .map(|(i, p)| {
                        let fc = &p["functionCall"];
                        ToolCall {
                            id: format!("call_{}", i),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: fc["name"].as_str().unwrap_or("").to_string(),
                                arguments: serde_json::to_string(&fc["args"])
                                    .unwrap_or_else(|_| "{}".to_string()),
                            },
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        // 提取 usage 信息
        let usage_meta = &response["usageMetadata"];
        let prompt_tokens = token_u32(Some(usage_meta), "promptTokenCount");
        let completion_tokens = token_u32(Some(usage_meta), "candidatesTokenCount");
        let total_tokens = token_u32(Some(usage_meta), "totalTokenCount");

        let finish_reason = map_gemini_finish_reason(first["finishReason"].as_str());

        let assistant_message = if tool_calls.is_empty() {
            ChatMessage::assistant(combined_text)
        } else {
            ChatMessage::assistant_with_tools(combined_text, tool_calls)
        };

        Ok(ChatResponse {
            capture: Default::default(),
            id: response["id"]
                .as_str()
                .unwrap_or("gemini-unknown")
                .to_string(),
            model: model.to_string(),
            choices: vec![Choice {
                index: 0,
                message: assistant_message,
                finish_reason,
            }],
            usage: Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: if total_tokens > 0 {
                    total_tokens
                } else {
                    prompt_tokens.saturating_add(completion_tokens)
                },
                cache_read_input_tokens: token_u32(Some(usage_meta), "cachedContentTokenCount"),
                // Gemini 的 implicit caching 不单独上报缓存写入量（写入不计入
                // usage），故 cache_creation 保持 0。
                cache_creation_input_tokens: 0,
            },
            thinking: None,
        })
    }

    /// 列出可用模型
    ///
    /// 调用 Gemini API 的 models.list 端点获取可用模型列表。
    pub async fn list_models(&self) -> ModelResult<Vec<String>> {
        let api_key = self.config.api_key.as_deref().unwrap_or("");
        let url = format!(
            "{}/models?key={}",
            self.config.base_url.trim_end_matches('/'),
            api_key
        );

        let response = request_with_retry(
            &self.client,
            &self.default_headers,
            self.client.get(&url),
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

        let models: Vec<String> = body["models"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        // 只返回支持 generateContent 的模型
                        let supported = m["supportedGenerationMethods"]
                            .as_array()
                            .map(|methods| {
                                methods
                                    .iter()
                                    .any(|method| method.as_str() == Some("generateContent"))
                            })
                            .unwrap_or(false);
                        if supported {
                            m["name"].as_str().map(|n| {
                                // 提取模型名称，去掉 "models/" 前缀
                                n.strip_prefix("models/").unwrap_or(n).to_string()
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(models)
    }

    /// 验证 API Key 是否有效
    ///
    /// 通过尝试列出模型来验证 API Key 的有效性。
    pub async fn validate_api_key(&self) -> ModelResult<bool> {
        match self.list_models().await {
            Ok(models) => {
                tracing::info!("Gemini API Key 验证成功，可用模型: {}", models.join(", "));
                Ok(true)
            }
            Err(e) => {
                tracing::warn!("Gemini API Key 验证失败: {}", e);
                Ok(false)
            }
        }
    }
}

#[async_trait]
impl ModelProvider for GeminiProvider {
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        self.ensure_structured_output_supported(&request)?;
        let url = self.build_url(&request.model, false);

        let body = self.build_request_body(&request);

        tracing::debug!(
            "Gemini API 请求: {} ({} 条消息)",
            request.model,
            request.messages.len()
        );

        let response = request_with_retry(
            &self.client,
            &self.default_headers,
            self.client.post(&url).json(&body),
            DEFAULT_MAX_RETRIES,
            self.config.retry_on_rate_limit,
            request.cancel_token.as_ref(),
        )
        .await?;

        let gemini_response: serde_json::Value = tokio::time::timeout(
            std::time::Duration::from_secs(BODY_READ_TIMEOUT_SECS),
            response.json(),
        )
        .await
        .map_err(|_| {
            ModelError::TimeoutError(format!("响应体读取超时（{}秒）", BODY_READ_TIMEOUT_SECS))
        })?
        .map_err(ModelError::HttpError)?;

        self.parse_gemini_response(gemini_response, &request.model)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        self.ensure_structured_output_supported(&request)?;
        let url = self.build_url(&request.model, true);

        let body = self.build_request_body(&request);

        tracing::debug!(
            "Gemini 流式 API 请求: {} ({} 条消息)",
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
            ModelError::TimeoutError(format!("流式推理超时（{}秒）", STREAM_TIMEOUT_SECS))
        })??;

        let byte_stream = response.bytes_stream().boxed();
        let sse_stream = GeminiSseStream::new(byte_stream, request.model);

        Ok(Box::new(sse_stream))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Gemini
    }

    /// Gemini 原生支持 `generationConfig.responseMimeType` +
    /// `responseSchema`（JSON Schema 子集，写入前由
    /// `build_gemini_response_config` 剔除不识别关键字）。
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        crate::structured_output::StructuredOutputSupport::JsonSchema
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// P1-1：桥接到 Gemini 专有 inherent `list_models`（GET {base_url}/models，过滤 generateContent 支持模型）。
    /// 必须用 `GeminiProvider::list_models(self)` 显式指定 inherent 方法，否则会与 trait 方法同名自递归。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        GeminiProvider::list_models(self).await
    }
}

// =============================================================================
// Gemini SSE 流解析器（带行缓冲）
// =============================================================================

/// Gemini SSE 流解析器，带行缓冲
///
/// 解析 Gemini 的 streamGenerateContent SSE 事件格式。
/// Gemini 流式响应格式为 SSE，每个 data 行包含一个完整的
/// GenerateContentResponse JSON 对象。
///
/// 流式响应中的 candidates 数组包含增量内容，每个 chunk 可能：
/// - 包含新的文本片段
/// - 包含 functionCall
/// - 包含 finishReason 标记结束
pub struct GeminiSseStream {
    /// 底层字节流
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    /// SSE 分帧缓冲（累积文本 + 跨读 UTF-8 残字节 + 消费游标，见 `SseBuffer`）
    sse: SseBuffer,
    /// 模型名称
    model: String,
    /// 是否完成
    done: bool,
    /// 累积的文本内容（用于去重）
    accumulated_text: String,
    /// 累积的工具调用（用于构建完整的 ToolCallDelta）
    pending_tool_call: Option<(String, String, String)>, // (id, name, accumulated_args)
    /// 已发送的 tool_call 数量
    tool_call_count: u32,
    /// 一个 SSE 事件可能含多条 `data:` 行（聚合网关合并 / 规范多行拼接），
    /// 解析出的结果先入队，每次 poll 只产出一条，避免「第一条就 return」丢包。
    pending_results: std::collections::VecDeque<ModelResult<ChatStreamChunk>>,
}

impl GeminiSseStream {
    /// 创建新的 Gemini SSE 流解析器
    pub fn new(
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        model: String,
    ) -> Self {
        Self {
            stream,
            sse: SseBuffer::new(),
            model,
            done: false,
            accumulated_text: String::new(),
            pending_tool_call: None,
            tool_call_count: 0,
            pending_results: std::collections::VecDeque::new(),
        }
    }

    /// 判断新到的同名 `functionCall.args` 是否是上一次调用的**参数续片**。
    ///
    /// Gemini 原生协议把 `args` 当作完整 JSON 对象下发，不会拆成字符串碎片；
    /// 只有部分聚合网关才按字节流拆分。旧实现只要「同名」就无条件拼接，
    /// 于是同一轮里两次调用同名工具（例如连续两次 `read_file`）会被粘成
    /// `{"path":"a"}{"path":"b"}`——不是合法 JSON，下游要么解析失败，要么
    /// 把空参数交给工具。
    ///
    /// 判定（`args_str` 是 `serde_json::to_string` 的产物，完整对象必以 `{` 开头）：
    /// - 已累积的 args 是完整 JSON 对象 → 上一条已结束，新到的是另一个调用；
    /// - 新到的 args 自身就是完整 JSON 对象 → 同上；
    /// - 否则视为上一条的续片（拆分到多 chunk 的网关形态）。
    fn is_argument_continuation(existing: &str, incoming: &str) -> bool {
        let is_complete_object = |s: &str| {
            s.trim_start().starts_with('{') && serde_json::from_str::<serde_json::Value>(s).is_ok()
        };
        !(is_complete_object(existing) || is_complete_object(incoming))
    }

    /// 解析 Gemini SSE 事件并转换为 ChatStreamChunk
    fn parse_event(&mut self, data: &str) -> Option<ModelResult<ChatStreamChunk>> {
        let parsed: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                return Some(Err(ModelError::ParseError(format!(
                    "解析 Gemini SSE 事件失败: {}",
                    e
                ))))
            }
        };

        // 检查错误
        if let Some(error) = parsed.get("error") {
            let msg = error["message"].as_str().unwrap_or("未知 Gemini SSE 错误");
            return Some(Err(ModelError::ApiError(format!(
                "Gemini SSE 错误: {}",
                msg
            ))));
        }

        let candidates = parsed["candidates"].as_array()?;

        if candidates.is_empty() {
            return None;
        }

        let first = &candidates[0];
        let content = &first["content"];
        let parts = content["parts"].as_array()?;

        let mut text_chunks = Vec::new();
        let mut tool_call_chunks: Vec<ToolCallDelta> = Vec::new();
        let mut has_finish_reason = false;
        let mut finish_reason_str = String::new();

        for part in parts {
            // 文本增量
            if let Some(text) = part["text"].as_str() {
                if !text.is_empty() {
                    text_chunks.push(text);
                }
            }

            // 函数调用
            if let Some(fc) = part.get("functionCall") {
                let name = fc["name"].as_str().unwrap_or("").to_string();
                let args = fc["args"].clone();

                let args_str = serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string());

                // 检查是否和 pending_tool_call 同名
                if let Some((_id, existing_name, ref existing_args)) = &self.pending_tool_call {
                    if *existing_name == name
                        && Self::is_argument_continuation(existing_args, &args_str)
                    {
                        // 追加参数
                        let merged = format!("{}{}", existing_args, args_str);
                        self.pending_tool_call =
                            Some((format!("call_{}", self.tool_call_count), name, merged));
                        // 发送增量参数
                        tool_call_chunks.push(ToolCallDelta {
                            index: self.tool_call_count,
                            id: None,
                            name: None,
                            arguments: Some(args_str),
                        });
                        continue;
                    }
                }

                // 新的工具调用
                self.tool_call_count += 1;
                let id = format!("call_{}", self.tool_call_count);
                self.pending_tool_call = Some((id.clone(), name.clone(), args_str.clone()));

                tool_call_chunks.push(ToolCallDelta {
                    index: self.tool_call_count,
                    id: Some(id),
                    name: Some(name),
                    arguments: Some(args_str),
                });
            }

            // 函数响应（通常不需要输出）
            if part.get("functionResponse").is_some() {
                // 忽略
            }
        }

        // 检查 finishReason
        if let Some(fr) = first["finishReason"].as_str() {
            has_finish_reason = true;
            finish_reason_str = map_gemini_finish_reason(Some(fr));
        }

        // 提取 usage
        let usage = parsed.get("usageMetadata").map(|um| Usage {
            prompt_tokens: token_u32(Some(um), "promptTokenCount"),
            completion_tokens: token_u32(Some(um), "candidatesTokenCount"),
            total_tokens: token_u32(Some(um), "totalTokenCount"),
            cache_read_input_tokens: token_u32(Some(um), "cachedContentTokenCount"),
            // 同非流式路径：Gemini 不上报缓存写入量，保持 0。
            cache_creation_input_tokens: 0,
        });

        // 计算文本增量
        let new_full_text = text_chunks
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join("");

        let incremental_text = if !new_full_text.is_empty() {
            // 如果 new_full_text 以 accumulated_text 开头，取增量
            if new_full_text.starts_with(&self.accumulated_text) {
                new_full_text[self.accumulated_text.len()..].to_string()
            } else {
                // 重置累积文本
                self.accumulated_text = new_full_text.clone();
                new_full_text.clone()
            }
        } else {
            String::new()
        };

        if !incremental_text.is_empty() {
            self.accumulated_text.push_str(&incremental_text);
        }

        // 构建输出
        if incremental_text.is_empty()
            && tool_call_chunks.is_empty()
            && !has_finish_reason
            && usage.is_none()
        {
            return None;
        }

        let delta = DeltaMessage {
            content: if incremental_text.is_empty() {
                None
            } else {
                Some(incremental_text)
            },
            tool_calls: if tool_call_chunks.is_empty() {
                None
            } else {
                Some(tool_call_chunks)
            },
            thinking: None,
            reasoning_content: None,
        };

        let finish_reason_option = if has_finish_reason {
            if finish_reason_str.is_empty() {
                None
            } else {
                Some(finish_reason_str)
            }
        } else {
            None
        };

        Some(Ok(ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: String::new(),
            model: self.model.clone(),
            choices: vec![StreamChoice {
                index: 0,
                delta,
                finish_reason: finish_reason_option,
            }],
            usage,
            thinking_signature: None,
        }))
    }
}

impl Stream for GeminiSseStream {
    type Item = ModelResult<ChatStreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        // R7-FIX-004: 限制单次 poll 的迭代次数，防止调度器饥饿
        let mut iterations = 0usize;

        loop {
            // 先消费积压结果，再判 done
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
                // 解析事件里的**全部** `data:` 行：先按规范 \n 拼接，
                // 拼接不成合法 JSON 再逐行兜底。旧实现遇到第一条能产出
                // chunk 的 data 行就 return，同事件其余行全丢。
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
                    // 缓冲区上限保护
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
mod tests {
    use super::*;

    fn provider() -> GeminiProvider {
        GeminiProvider::new(ProviderConfig::gemini("test-key")).unwrap()
    }

    fn request() -> ChatRequest {
        ChatRequest::new("gemini-2.5-pro", vec![ChatMessage::user("输出 JSON")])
    }

    /// 默认路径不得出现结构化输出字段：wire 字节与旧版一致。
    #[test]
    fn body_omits_structured_output_when_unset() {
        let body = provider().build_request_body(&request());
        assert!(
            body.get("generationConfig")
                .and_then(|g| g.get("responseMimeType"))
                .is_none(),
            "未设置约束时不应写 responseMimeType: {body}"
        );
    }

    /// JSON 模式写入 `generationConfig.responseMimeType`。
    #[test]
    fn body_carries_response_mime_type_in_json_mode() {
        let req = request()
            .with_structured_output(crate::structured_output::StructuredOutputConfig::json());
        let body = provider().build_request_body(&req);
        assert_eq!(
            body["generationConfig"]["responseMimeType"],
            "application/json"
        );
    }

    /// JSON Schema 模式写入 `responseSchema`，并剔除 Gemini 不识别的关键字。
    #[test]
    fn body_carries_sanitized_response_schema() {
        let config = crate::structured_output::StructuredOutputConfig::with_schema(
            crate::structured_output::JsonSchemaDefinition {
                name: "verdict".to_string(),
                description: String::new(),
                strict: false,
                schema: serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "properties": {"ok": {"type": "boolean"}},
                    "additionalProperties": false,
                }),
            },
        );
        let body = provider().build_request_body(&request().with_structured_output(config));
        let schema = &body["generationConfig"]["responseSchema"];
        assert_eq!(schema["type"], "object");
        assert!(
            schema.get("$schema").is_none(),
            "Gemini 不接受 $schema，必须剔除"
        );
        assert!(
            schema.get("additionalProperties").is_none(),
            "Gemini 不接受 additionalProperties，必须剔除"
        );
    }

    /// 同一轮里两次调用**同名**工具必须各自成为独立调用，不得把两份完整
    /// 参数粘成一个非法 JSON（旧实现无条件拼接：`{"path":"a"}{"path":"b"}`）。
    #[test]
    fn same_name_function_calls_stay_separate() {
        let stream = GeminiSseStream::new(Box::pin(futures::stream::empty()), "m".into());
        let mut s = stream;
        let first = s
            .parse_event(
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"a.txt"}}}]}}]}"#,
            )
            .unwrap()
            .unwrap();
        let second = s
            .parse_event(
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"b.txt"}}}]}}]}"#,
            )
            .unwrap()
            .unwrap();

        let d1 = &first.choices[0].delta.tool_calls.as_ref().unwrap()[0];
        let d2 = &second.choices[0].delta.tool_calls.as_ref().unwrap()[0];
        assert_ne!(d1.index, d2.index, "两次调用必须落在不同 index 上");
        assert_eq!(d2.name.as_deref(), Some("read_file"), "第二次必须带名字");
        assert!(
            d2.id.is_some(),
            "第二次必须是新调用（带 id），而不是同名续片"
        );
        assert_eq!(d2.arguments.as_deref(), Some(r#"{"path":"b.txt"}"#));
    }

    /// 聚合网关把同一调用的 args 拆成多片时，仍按续片追加。
    #[test]
    fn fragmented_args_still_merge() {
        let mut s = GeminiSseStream::new(Box::pin(futures::stream::empty()), "m".into());
        // 非标准网关形态：args 直接是字符串碎片（非法 JSON）。
        let _ = s.parse_event(
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":"{\"path\":"}}]}}]}"#,
        );
        let second = s
            .parse_event(
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":"\"a.txt\"}"}}]}}]}"#,
            )
            .unwrap()
            .unwrap();
        let d = &second.choices[0].delta.tool_calls.as_ref().unwrap()[0];
        assert_eq!(d.index, 1, "续片必须复用上一条的 index");
        assert!(d.name.is_none(), "续片不得重复发名字");
    }

    /// Gemini 自报支持 JSON Schema 档位（否则上层不会附约束）。
    #[test]
    fn declares_json_schema_support() {
        assert_eq!(
            provider().structured_output_support(),
            crate::structured_output::StructuredOutputSupport::JsonSchema
        );
    }
}
