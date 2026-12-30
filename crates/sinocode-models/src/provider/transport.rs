// =============================================================================
// SinoCode Models - 提供商：SSE 解析与 HTTP 传输
// =============================================================================

use super::*;

/// SSE 分帧缓冲：把「累积文本 + 跨读 UTF-8 残字节 + 消费游标」收在一个结构里。
///
/// 旧实现每读一次网络字节就 `String::from_utf8_lossy(...).to_string()` +
/// `replace("\r\n", "\n")` 两次整段分配，每提取一个事件又 `to_string()` +
/// `drain(..)` 把剩余缓冲区 memmove 一遍（一个 TCP 段里带几十个事件时近似
/// O(n²)）。这里改为：
/// - `take_event()` 返回借用 `&str`，只推进 `cursor`，不搬移缓冲区；
/// - 只有游标越过阈值才 `drain` 一次，摊还 O(1)；
/// - `push_bytes` 用 `Cow` 解码、就地做 CRLF 归一化，无 CRLF 时零额外拷贝。
pub(crate) struct SseBuffer {
    buffer: String,
    pending_bytes: Vec<u8>,
    cursor: usize,
}

/// 游标超过这个比例/绝对量才压紧缓冲区，避免长期只增不减。
const SSE_COMPACT_THRESHOLD: usize = 64 * 1024;

impl SseBuffer {
    pub(super) fn new() -> Self {
        Self {
            buffer: String::new(),
            pending_bytes: Vec::new(),
            cursor: 0,
        }
    }

    /// 供缓冲区上限保护使用的「未消费 + 待解码」字节量。
    pub(super) fn len(&self) -> usize {
        self.buffer.len().saturating_sub(self.cursor) + self.pending_bytes.len()
    }

    /// 把一次网络读到的字节追加进来（跨读边界的 UTF-8 残字节留到下次）。
    pub(super) fn push_bytes(&mut self, bytes: &[u8]) {
        self.pending_bytes.extend_from_slice(bytes);
        let take = match std::str::from_utf8(&self.pending_bytes) {
            Ok(_) => self.pending_bytes.len(),
            Err(e) => match e.error_len() {
                None => e.valid_up_to(),
                Some(_) => self.pending_bytes.len(),
            },
        };
        if take == 0 {
            return;
        }
        // `\r\n` 被拆到两次读时，尾部裸 `\r` 留到下次，否则逐段 replace 配不成对。
        let take = if self.pending_bytes[take - 1] == b'\r' {
            take - 1
        } else {
            take
        };
        if take == 0 {
            return;
        }
        let text = match std::str::from_utf8(&self.pending_bytes[..take]) {
            Ok(s) => std::borrow::Cow::Borrowed(s),
            Err(_) => String::from_utf8_lossy(&self.pending_bytes[..take]),
        };
        // 只有真的含 CRLF 才分配：绝大多数 SSE 流是纯 \n，直接 push_str 借用。
        if text.contains("\r\n") {
            let normalized = text.replace("\r\n", "\n");
            self.buffer.push_str(&normalized);
        } else {
            self.buffer.push_str(&text);
        }
        self.pending_bytes.drain(..take);
    }

    /// 取出下一个完整事件，只推进游标、**不搬移剩余缓冲区**。
    ///
    /// 旧实现每个事件都 `buffer.drain(..event_end)`：一个 TCP 段里带几十个
    /// 事件时，剩余内容被反复 memmove，复杂度近似 O(n²)。这里返回事件文本
    /// 的一份所有权拷贝（每个事件 1 次小分配），把代价从「整段缓冲区搬移」
    /// 降到「事件本身一次拷贝」；游标越过阈值才压紧一次，摊还 O(1)。
    pub(super) fn take_event(&mut self) -> Option<String> {
        // 上一次留下的游标若已越过阈值，先搬掉已消费前缀再找新事件。
        if self.cursor >= SSE_COMPACT_THRESHOLD && self.cursor >= self.buffer.len() / 2 {
            self.buffer.drain(..self.cursor);
            self.cursor = 0;
        }
        let boundary = self.buffer[self.cursor..].find("\n\n")? + self.cursor;
        let event = self.buffer[self.cursor..boundary].to_string();
        self.cursor = boundary + 2;
        Some(event)
    }
}

/// 取出一个 SSE 事件里的全部 `data:` 载荷。
///
/// SSE 规范允许 `data: {...}` 与 `data:{...}`（冒号后一个空格可选），且同一事件里
/// 多条 `data:` 行按规范须用 `\n` 拼接成一个载荷。`event:` / `id:` / `retry:` /
/// 注释行（`:` 开头）与空 `data:` 行都跳过。
///
/// 此前 Anthropic / Bedrock / Gemini / Wenxin 各自用 `strip_prefix("data: ")` 且只取
/// 一行（标量覆盖或首次命中即 `return`）：同一事件里的其余 `data:` 行会被静默丢弃，
/// 聚合网关把多条事件塞进同一 `\n\n` 块时就会丢文本 / 丢工具参数。与
/// [`OpenAiSseStream`](super::openai::OpenAiSseStream) 的 `parse_event_payloads` 同口径。
pub(super) fn sse_data_payloads(event_text: &str) -> Vec<&str> {
    event_text
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("data:")?;
            let payload = rest
                .strip_prefix(' ')
                .unwrap_or(rest)
                .trim_end_matches('\r')
                .trim();
            (!payload.is_empty()).then_some(payload)
        })
        .collect()
}

/// 按 `event:` 行把一个 SSE 事件切成「(事件类型, 该组全部 data 载荷)」序列。
///
/// 规范上一个事件只有一种 event 类型、其 data 行拼成一个载荷；但聚合网关会把
/// 多个带各自 `event:` 的子事件合并进同一个 `\n\n` 块（Anthropic / Bedrock
/// 的 `event:` + `data:` 形态）。旧实现用标量 `event_type` / `data`，最后一条
/// `data` 会与最后一条 `event` 配对、前面的全部丢失。这里切组后逐组解析，
/// 保证顺序与配对都不丢。
pub(super) fn sse_event_groups<'a>(event_text: &'a str) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut groups: Vec<(&'a str, Vec<&'a str>)> = Vec::new();
    let mut current_event: &'a str = "";
    let mut current_payloads: Vec<&'a str> = Vec::new();

    for line in event_text.lines() {
        if let Some(et) = line.strip_prefix("event:") {
            // 只在遇到新 `event:` 且当前组已有载荷时才切组；
            // 否则（组开头的连续 event: 行）只更新类型，避免造出空组。
            if !current_payloads.is_empty() {
                groups.push((
                    std::mem::take(&mut current_event),
                    std::mem::take(&mut current_payloads),
                ));
            }
            current_event = et
                .strip_prefix(' ')
                .unwrap_or(et)
                .trim_end_matches('\r')
                .trim();
        } else if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest
                .strip_prefix(' ')
                .unwrap_or(rest)
                .trim_end_matches('\r')
                .trim();
            if !payload.is_empty() {
                current_payloads.push(payload);
            }
        }
    }
    if !current_payloads.is_empty() {
        groups.push((current_event, current_payloads));
    }
    groups
}

/// 同一组的多条 `data:` 行：先按 SSE 规范用 `\n` 拼接后解析；拼接结果不是合法
/// JSON 再逐行兜底（部分网关把多条**完整** JSON 直接塞进同一事件）。
///
/// 返回所有成功解析出的结果；任一行都不会被静默吞掉（解析错误本身会作为
/// `Some(Err(..))` 结果入队，合法但无需产出的事件则没有结果）。与 OpenAI 侧
/// `parse_event_payloads` 的行为一致。
///
/// 之所以要单独校验「拼接串是否合法 JSON」而不能只看 `parse` 是否返回
/// `Some`：这些 provider 的 `parse_event` 对非法 JSON 返回的是
/// `Some(Err(ParseError))`，若把它当成「拼接成功」就会带着错误提前返回、
/// 跳过逐行兜底，反而把同事件里其余完整载荷全丢了。
pub(super) fn parse_sse_payloads<T, F>(payloads: &[&str], mut parse: F) -> Vec<T>
where
    F: FnMut(&str) -> Option<T>,
{
    let mut results = Vec::new();
    if payloads.is_empty() {
        return results;
    }
    if payloads.len() > 1 {
        let joined = payloads.join("\n");
        if serde_json::from_str::<serde_json::Value>(&joined).is_ok() {
            if let Some(value) = parse(&joined) {
                results.push(value);
            }
            return results;
        }
    }
    for payload in payloads {
        if let Some(value) = parse(payload) {
            results.push(value);
        }
    }
    results
}

// =============================================================================
// 带重试的 HTTP 请求
// =============================================================================

/// 默认最大重试次数
pub(super) const DEFAULT_MAX_RETRIES: u32 = 3;

/// R10-F16: 流式推理超时时间（秒），与错误消息保持同步
pub(super) const STREAM_TIMEOUT_SECS: u64 = 300;

/// R16-DEEP-043: 非流式响应体读取超时（秒）
///
/// `request_with_retry` 内部对 `execute()` 有 120 秒超时，但仅保护连接建立
/// 和响应头接收阶段。返回后 `response.json().await`（body 解析）无超时保护，
/// 恶意/异常服务端可在发送响应头后慢速滴注响应体，导致调用无限期挂起。
/// 此超时覆盖 body 读取阶段，防止资源被长期占用。
pub(super) const BODY_READ_TIMEOUT_SECS: u64 = 120;

/// R4-BUG-011 修复：SSE 缓冲区上限（10 MB）。
///
/// 三个 SSE 解析器（OpenAi / Anthropic / Wenxin）的 `buffer: String` 在
/// 持续接收字节但未遇到 `\n\n` 事件分隔符时会无限增长。正常情况下单条
/// SSE 事件远小于 1 MB，10 MB 已是极端宽松的上限。
///
/// 超过上限通常意味着上游发送了格式错误的数据（缺少 `\n\n` 分隔符）、
/// 连接被劫持或服务端 bug。直接返回错误比 OOM 更安全。
pub(super) const SSE_MAX_BUFFER_SIZE: usize = 10 * 1024 * 1024;

/// R7-FIX-004: SSE 流单次 poll 最大产出事件数
///
/// 防止单次 poll 处理过多缓冲事件导致调度器饥饿（其他 task 无法获得执行时间）。
/// 达到上限后返回 Poll::Pending 并唤醒 waker，让运行时有机会调度其他 task。
pub(super) const SSE_MAX_ITEMS_PER_POLL: usize = 100;

/// R16-F1: 脱敏 URL 中的敏感查询参数
///
/// reqwest 错误的 Display 会输出完整 URL，文心一言等 Provider 将
/// access_token / client_secret 拼接到 URL 查询串中，导致密钥泄露到
/// 日志和错误链。本函数将敏感参数值替换为 `<redacted>`。
pub(super) fn mask_url_secrets(s: &str) -> String {
    // 覆盖常见的敏感参数名
    const SENSITIVE_PARAMS: &[&str] = &[
        "access_token",
        "client_secret",
        "client_id",
        "api_key",
        "token",
        "secret",
        // v1.0.418 安全修复：Google Gemini 把 API Key 拼在 query 上
        // （`{base}/models/{m}:streamGenerateContent?alt=sse&key={api_key}`，
        // 见本文件 Gemini 请求构造处），而此前名单里只有 `api_key` 没有 `key`，
        // 导致 reqwest 错误 Display 里的完整 URL 把真实 Key 原样带进
        // `tracing::warn!` → 落盘到 ~/.sinocode/logs/。Gemini 是 GUI 设置里
        // 推荐的 provider，这条路径命中率高。
        //
        // 匹配用的是字面 `param=`，所以 `key=` 也会命中 `monkey=` 这类
        // 极少出现的 query 名。宁可过度脱敏（安全方向），不冒漏密钥的风险。
        "key",
    ];
    let mut result = s.to_string();
    for param in SENSITIVE_PARAMS {
        // 匹配 `param=value` 模式（value 到下一个 & 或字符串末尾）
        let needle = format!("{}=", param);
        // R4-BUG-001 修复：原实现 `while let Some(start) = result.find(&needle)`
        // 在 replace_range 后未推进搜索位置，导致同一 `param=` 被反复匹配，
        // 形成**无限循环**——文心一言等 Provider 发生任何 HTTP 错误时进程永久挂起。
        // 修复：记录搜索起点，每次替换后跳过已处理区域。
        let mut search_from = 0usize;
        while let Some(rel_start) = result[search_from..].find(&needle) {
            let start = search_from + rel_start;
            let value_start = start + needle.len();
            let value_end = result[value_start..]
                .find('&')
                .map(|p| value_start + p)
                .unwrap_or(result.len());
            result.replace_range(value_start..value_end, "<redacted>");
            // 推进搜索位置到替换后的 `<redacted>` 之后，避免重复匹配
            search_from = value_start + "<redacted>".len();
        }
    }
    result
}

/// 判断 reqwest 错误是否属于"瞬时握手/连接错误"（可恢复，应仅 debug 记录）。
///
/// 国内聚合网关（SCNet/Ecloud 等）在首次 TLS/HTTP/2 握手、闲置连接复用、
/// 节点切换时经常返回 `"error sending request"`、`"connection reset"`、
/// `"http2 error"` 等错误，这些都属于可恢复的瞬时网络抖动——3 次内重试即可
/// 恢复，对用户而言是预期行为。将其判为瞬时后日志只输出到 debug，不打 WARN
/// 惊扰用户；3 次重试都失败才上抛 `ModelError::RequestError`，由上层
/// `try_model_recovery` 切到备用提供商。
///
/// 这里列举的错误关键词覆盖了 reqwest/hyper 常见错误信息中能稳定出现的子串。
/// 注意：返回 true 意味着"已识别为瞬时网络错误"，仅影响日志级别，不影响重试
/// 行为（重试逻辑由 `request_with_retry` 统一处理）。
pub(crate) fn is_transient_handshake_err(error_str: &str) -> bool {
    error_str.contains("error sending request")
        || error_str.contains("connection reset")
        || error_str.contains("unexpected eof")
        || error_str.contains("http2 error")
        || error_str.contains("transport error")
        || error_str.contains("Connection refused")
        || error_str.contains("timed out")
}

// =============================================================================
// 共享 HTTP 客户端
// =============================================================================
//
// 设计动机：
// - 每个 provider 独立 `reqwest::Client::builder().build()` 会创建独立的连接池
//   和 TLS 会话缓存，浪费内存且无法跨 provider 复用 keep-alive 连接。
// - 长时间 idle 后首次请求可能踩到 stale HTTP/2 连接，表现为偶发
//   "stream error received: unspecific protocol error"。开启 HTTP/2 keepalive
//   ping 可主动探测半死连接。
// - 弱网下重试必须使用全新连接，避免复用已 poisoned 的连接（TLS BadRecordMac、
//   HTTP/2 stream error 等），否则重试必然失败。
//
// 解决方案：
// - `shared_http_client()`：进程级单例，所有 provider 共享，配置 HTTP/2 keepalive
//   和连接池参数。
// - `fresh_transport_client()`：重试时按需创建的新客户端，禁用连接池
//   (`pool_max_idle_per_host(0)`)，强制开新 TCP+TLS 连接。

/// HTTP 客户端共享配置的连接超时（秒）
pub(super) const HTTP_CONNECT_TIMEOUT_SECS: u64 = 15;

/// HTTP 客户端共享配置的 TCP keepalive 间隔（秒）
pub(super) const HTTP_TCP_KEEPALIVE_SECS: u64 = 30;

/// HTTP 客户端共享配置的 HTTP/2 keepalive 间隔（秒）
pub(super) const HTTP2_KEEPALIVE_INTERVAL_SECS: u64 = 30;

/// HTTP 客户端共享配置的 HTTP/2 keepalive 超时（秒）
pub(super) const HTTP2_KEEPALIVE_TIMEOUT_SECS: u64 = 15;

/// HTTP 客户端共享配置的连接池 idle 超时（秒）
pub(super) const HTTP_POOL_IDLE_TIMEOUT_SECS: u64 = 90;

/// HTTP 客户端共享配置的每 host 最大 idle 连接数
pub(super) const HTTP_POOL_MAX_IDLE_PER_HOST: usize = 8;

/// 进程级共享 HTTP 客户端
///
/// 使用 `OnceLock` 懒初始化，进程内所有 provider 共享同一个 `reqwest::Client`：
/// - 复用连接池，避免重复建立 TCP/TLS 连接
/// - HTTP/2 keepalive ping 主动探测半死的多路复用连接
/// - 配置合理的 pool_idle_timeout 和 pool_max_idle_per_host
///
/// Provider 在 `new()` 时应通过 `shared_http_client().builder()` 派生自定义 client
/// （添加 default_headers 等），避免完全重新构建。
pub fn shared_http_client() -> &'static reqwest::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        build_shared_client_builder().build().unwrap_or_else(|_| {
            // 回退客户端也必须配置超时，防止无限阻塞
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
                // 不设 client 级全局 timeout：全局 timeout 覆盖整个请求生命周期（含流式响应体读取），
                // 会让超过 120s 的流式响应被 reqwest 以 "error decoding response body: operation timed out"
                // 强制中断。流式读取由 agent 的 idle 超时保护，非流式读取由 BODY_READ_TIMEOUT_SECS 包裹保护。
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
    })
}

/// 构建共享 HTTP 客户端的 builder（含所有 keepalive 和连接池配置）
///
/// Provider 可在此基础上追加 `.default_headers()` 等自定义配置后 `.build()`。
pub(super) fn build_shared_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Some(std::time::Duration::from_secs(
            HTTP_TCP_KEEPALIVE_SECS,
        )))
        // 国内聚合网关（SCNet/Ecloud 等）对闲置的 HTTP/2 多路复用连接常返回 RST_STREAM，
        // 复用时 reqwest 会以 "error sending request" 失败。
        // 关闭 while_idle 的 HTTP/2 keepalive ping，强制闲置后释放连接（下次开新连接更稳）。
        // 损失是失去多路复用的部分性能增益，换来对国内网关的稳定请求成功率（实测效果显著）。
        .http2_keep_alive_while_idle(false)
        .http2_keep_alive_interval(Some(std::time::Duration::from_secs(
            HTTP2_KEEPALIVE_INTERVAL_SECS,
        )))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(HTTP2_KEEPALIVE_TIMEOUT_SECS))
        .pool_idle_timeout(Some(std::time::Duration::from_secs(
            HTTP_POOL_IDLE_TIMEOUT_SECS,
        )))
        .pool_max_idle_per_host(HTTP_POOL_MAX_IDLE_PER_HOST)
        .redirect(reqwest::redirect::Policy::none())
}

/// 重试时使用的全新 HTTP 客户端
///
/// 构建一个**不复用连接池**的客户端：`pool_max_idle_per_host(0)` 强制每次请求
/// 都开新 TCP+TLS 连接。这是 transport-fault 重试**能成功**的关键——失败连接
/// 可能已 poisoned（如 TLS BadRecordMac、HTTP/2 stream error），重试必须用全新连接。
///
/// 构建一个 client 约 10ms，对已 backoff ≥1s 的重试路径无影响。
/// 若构建失败则回退到 `shared_http_client()`。
pub fn fresh_transport_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Some(std::time::Duration::from_secs(
            HTTP_TCP_KEEPALIVE_SECS,
        )))
        .http2_keep_alive_while_idle(false)
        .http2_keep_alive_interval(Some(std::time::Duration::from_secs(
            HTTP2_KEEPALIVE_INTERVAL_SECS,
        )))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(HTTP2_KEEPALIVE_TIMEOUT_SECS))
        // 不池化复用：每次请求都开新连接
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| shared_http_client().clone())
}

/// 把 client 的 default_headers 补齐到已 `build()` 的 Request 上。
///
/// reqwest 只在 `Client::execute()` 内部合并 default headers，且用的是
/// `Entry::Vacant` 语义（请求里已有的头优先、绝不覆盖）；`RequestBuilder::build()`
/// 产出的 Request **不含** client 的 default headers。
///
/// `request_with_retry` 在重试时会切到 [`fresh_transport_client`]（它没有
/// default_headers）来强制开新 TCP+TLS 连接，若不显式补齐，重试请求就会丢掉
/// `Authorization` / `x-api-key` / `Content-Type` —— 线上表现为「首次 429
/// 后的重试返回 401」，或 SigV4 请求缺 content-type 导致签名校验失败。
///
/// 这里复刻 reqwest 的合并语义：只补缺失的头，保留请求级显式头原值
/// （Bedrock 的 SigV4 `Authorization` / `x-amz-date` 等动态签名必须原样透传）。
fn merge_default_headers(request: &mut reqwest::Request, defaults: &reqwest::header::HeaderMap) {
    for (name, value) in defaults {
        if !request.headers().contains_key(name) {
            request.headers_mut().insert(name.clone(), value.clone());
        }
    }
}

/// 带重试的 HTTP 请求
///
/// 对 429 限流和 5xx 服务器错误使用指数退避重试，
/// 4xx 客户端错误（除 429 外）不重试。
///
/// 当服务器返回 `Retry-After` 头时（RFC 7231 §7.1.3），优先采用该值
/// 而非指数退避，避免过快重试被 API 永久封禁。
/// 支持两种格式：
/// - 整数秒：`Retry-After: 120`
/// - HTTP 日期：`Retry-After: Fri, 31 Dec 2023 23:59:59 GMT`
///
/// `default_headers` 必须是构造 `client` 时传给 `ClientBuilder::default_headers`
/// 的那一份快照（由各 provider 持有）。原因见 [`merge_default_headers`]：
/// 重试会换 client，而 reqwest 的 default headers 绑在 client 上、不跟着 Request 走。
/// 每个 provider 都要显式传入，编译器会保证新增调用点不会被漏掉。
pub(super) async fn request_with_retry(
    client: &reqwest::Client,
    default_headers: &reqwest::header::HeaderMap,
    request_builder: reqwest::RequestBuilder,
    max_retries: u32,
    retry_on_rate_limit: bool,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> ModelResult<reqwest::Response> {
    let mut last_error = None;
    for attempt in 0..=max_retries {
        // 重试时（attempt >= 1）使用 fresh_transport_client，强制开新连接
        // attempt 0 用原始 client 复用连接池
        // 失败连接可能已 poisoned（TLS BadRecordMac
        // HTTP/2 stream error 等），重试必须用全新连接才能成功
        let attempt_client: reqwest::Client = if attempt == 0 {
            client.clone()
        } else {
            fresh_transport_client()
        };

        // 克隆 RequestBuilder 并 build() 得到 Request，用 attempt_client.execute() 执行
        // 这样可以在 attempt 之间切换 client（RequestBuilder 绑定到原 client 无法直接切换）
        let mut request = request_builder
            .try_clone()
            .ok_or_else(|| ModelError::RequestError("无法克隆请求".to_string()))?
            .build()
            .map_err(|e| ModelError::RequestError(format!("构建请求失败: {}", e)))?;
        // build() 出来的 Request 不带 client 的 default_headers，而重试用的
        // fresh_transport_client 也没有 default_headers —— 必须在这里把认证头
        // 烘焙进 Request，才能保证每一次尝试（含重试）都携带完整凭据。
        merge_default_headers(&mut request, default_headers);

        // R14-DEEP-020: 为 execute 添加超时保护。
        // fresh_transport_client()（重试路径）未设置 client 级 timeout，
        // 若服务端接受连接后慢速不响应（如 429 限流挂起、5xx 异常状态），
        // execute().await 会无限期阻塞。此处用 tokio::time::timeout 包裹，
        // 仅保护"连接建立 + 发送请求 + 接收响应头"阶段，不影响后续 bytes_stream()
        // 流式读取（流式读取由调用方的 STREAM_TIMEOUT_SECS 和 idle 超时保护）。
        // 超时值 120s 与首次尝试的 client 级 timeout 保持一致。
        const EXECUTE_TIMEOUT_SECS: u64 = 120;
        match tokio::time::timeout(
            std::time::Duration::from_secs(EXECUTE_TIMEOUT_SECS),
            attempt_client.execute(request),
        )
        .await
        {
            Ok(Ok(response)) => {
                let status = response.status();
                if status.is_success() {
                    return Ok(response);
                }
                // P0-3 精细重试：先检查 x-should-retry 头，再按状态码分类
                let should_retry = crate::network_retry::should_retry_header(response.headers());
                // 多把 API Key 的池成员会把 retry_on_rate_limit 关成 false：额度耗尽型
                // 429 用同一把 key 重试必然再失败，还要等最长 3×60s 的 Retry-After，
                // 因此让它落到下面的「不重试」分支，读出响应体立即上抛，
                // 把换 key 的时机交给 [crate::provider::MultiKeyProvider]。
                // 显式关掉 429 重试（多 Key 池成员）时，服务端的 x-should-retry
                // 也不得把它拉回同一把 key 上退避——这正是要立即换 key 的场景。
                let retryable =
                    should_retry_response(status.as_u16(), should_retry, retry_on_rate_limit);
                // 最后一次尝试不再 sleep：否则本应立即返回的错误会额外等待
                // 8~60 秒，并丢掉响应体里区分“配额/超窗/鉴权”的关键信息。
                if retryable && attempt < max_retries {
                    // 优先解析 Retry-After 头
                    let server_hint = parse_retry_after(response.headers());
                    // P0-3：使用 retry_delay_capped（60s 上限），对齐 Pi provider-retry
                    let delay =
                        crate::network_retry::retry_delay_capped(attempt, 1000, server_hint);
                    tracing::warn!(
                        "HTTP {} (重试 {}/{}, 等待 {:?}, x-should-retry={:?})",
                        status,
                        attempt,
                        max_retries,
                        delay,
                        should_retry
                    );
                    crate::network_retry::cancellable_sleep(delay, cancel).await?;
                    last_error = Some(ModelError::ApiError(format!(
                        "HTTP {} (重试 {}/{})",
                        status, attempt, max_retries
                    )));
                    continue;
                }
                // 4xx 客户端错误，不重试
                // 限制错误响应体大小，防止恶意/异常响应导致 OOM
                const MAX_ERROR_BODY_LEN: usize = 2048;
                // R12-DEEP-003: 不再 unwrap_or_default 吞噬 body 读取失败。
                let body_text = match response.text().await {
                    Ok(t) => t.chars().take(MAX_ERROR_BODY_LEN).collect::<String>(),
                    Err(e) => {
                        tracing::warn!("API 返回 HTTP {} 且响应体读取失败: {}", status, e);
                        String::new()
                    }
                };
                // v1.0.457：先用统一摘要函数整理响应体再进错误文案。
                // 此前整个 HTML 挑战页/网关页面会被原样塞进来（会话实证一次 403
                // 带了 2KB `<!DOCTYPE html>…`），既淹没了状态码语义，
                // 也让模型与用户无法据此行动；同时补一条按状态码的处置建议。
                let summary = crate::error::summarize_http_body(&body_text);
                let hint = crate::error::http_status_hint(status.as_u16());
                let detailed = if hint.is_empty() {
                    format!("HTTP {}: {}", status, summary)
                } else {
                    format!("HTTP {}: {}（{}）", status, summary, hint)
                };
                // 摘要后的文案才对用户可见；完整原始响应体仍走 debug 日志，
                // 保证排障时不丢失信息。
                tracing::debug!(
                    "API 返回 HTTP {} 原始响应体（已截断）: {}",
                    status,
                    body_text
                );
                return Err(ModelError::ApiError(detailed));
            }
            // R14-DEEP-020: execute() 返回的错误（连接失败、TLS 错误等）
            Ok(Err(e)) => {
                if attempt < max_retries {
                    // R9-IMPROVE-013 (MODELS-010): 连接错误同样使用 network_retry::retry_delay
                    // 统一退避策略（含 jitter），避免 thundering herd。
                    let delay = crate::network_retry::retry_delay(attempt, 500, None);
                    // SCNet 等国内聚合网关首次连接握手常见"error sending request"
                    // （TLS/HTTP/2 握手重置），属可恢复瞬时网络错误；
                    // 3 次内重试即可恢复，对用户而言是预期行为，不应作为警告惊扰。
                    // 真正的网络/服务异常会在 3 次重试耗尽后作为 ModelError::RequestError
                    // 上抛，由上层 try_model_recovery 切到备用提供商。
                    // 抽成独立函数 is_transient_handshake_err() 以便单元测试
                    // （见下方同名测试用例）。保持原有的"瞬时网络错误→debug，
                    // 真正异常→warn"语义。
                    let error_str = format!("{e:#}");
                    let masked = mask_url_secrets(&error_str);
                    if is_transient_handshake_err(&error_str) {
                        tracing::debug!(
                            "网络瞬时抖动（自动重试中）: {} (重试 {}/{}, 等待 {:?})",
                            masked,
                            attempt,
                            max_retries,
                            delay
                        );
                    } else {
                        tracing::warn!(
                            "请求失败: {} (重试 {}/{}, 等待 {:?})",
                            masked,
                            attempt,
                            max_retries,
                            delay
                        );
                    }
                    crate::network_retry::cancellable_sleep(delay, cancel).await?;
                    last_error = Some(ModelError::RequestError(masked));
                    continue;
                }
                let error_str = format!("{e:#}");
                let masked = mask_url_secrets(&error_str);
                return Err(ModelError::RequestError(masked));
            }
            // R14-DEEP-020: execute() 超时（服务端接受连接后慢速不响应）
            Err(_elapsed) => {
                let msg = format!(
                    "请求超时（{}秒内未收到响应头，重试 {}/{})",
                    EXECUTE_TIMEOUT_SECS, attempt, max_retries
                );
                if attempt < max_retries {
                    let delay = crate::network_retry::retry_delay(attempt, 500, None);
                    tracing::warn!("{}，等待 {:?}", msg, delay);
                    crate::network_retry::cancellable_sleep(delay, cancel).await?;
                    last_error = Some(ModelError::TimeoutError(msg));
                    continue;
                }
                return Err(ModelError::TimeoutError(msg));
            }
        }
    }
    Err(last_error.unwrap_or_else(|| ModelError::RequestError("重试次数耗尽".to_string())))
}

/// 解析 `Retry-After` 响应头
///
/// 支持两种格式（RFC 7231 §7.1.3）：
/// 1. 整数秒：`Retry-After: 120`
/// 2. HTTP 日期：`Retry-After: Fri, 31 Dec 2023 23:59:59 GMT`
///
/// 返回 `None` 表示头部不存在或格式无效。
pub(super) fn parse_retry_after(
    headers: &reqwest::header::HeaderMap,
) -> Option<std::time::Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?;
    let s = value.to_str().ok()?.trim();

    // 尝试解析为整数秒
    if let Ok(secs) = s.parse::<u64>() {
        return Some(std::time::Duration::from_secs(secs));
    }

    // 尝试解析为 HTTP 日期
    // 格式示例：Fri, 31 Dec 2023 23:59:59 GMT
    if let Some(http_date) = parse_http_date(s) {
        let now = std::time::SystemTime::now();
        if let Ok(duration) = http_date.duration_since(now) {
            return Some(duration);
        }
    }

    None
}

/// 简易 HTTP 日期解析器
///
/// 支持 RFC 1123 格式：`Fri, 31 Dec 2023 23:59:59 GMT`
/// 不依赖外部日期库，避免引入额外依赖。
pub(super) fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    // 格式：Fri, 31 Dec 2023 23:59:59 GMT
    // 拆分为：[weekday, day, month, year, time, timezone]
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }

    let day: u32 = parts[1].parse().ok()?;
    // R7.3a: 校验 day 范围，防止 days_from_civil 中 `d - 1` 在 day=0 时 u32 下溢 panic
    if day == 0 || day > 31 {
        return None;
    }
    let month = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i32 = parts[3].parse().ok()?;

    // 解析时间 HH:MM:SS
    let time_parts: Vec<&str> = parts[4].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: u32 = time_parts[0].parse().ok()?;
    let minute: u32 = time_parts[1].parse().ok()?;
    let second: u32 = time_parts[2].parse().ok()?;
    // R7.3a: 校验时间范围（忽略闰秒 60）
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    // 转换为 Unix 时间戳（假设 GMT），使用 checked 算术防止极端日期溢出
    days_from_civil(year, month, day).and_then(|days| {
        let h_secs = (hour as i64).checked_mul(3600)?;
        let m_secs = (minute as i64).checked_mul(60)?;
        let secs = days
            .checked_mul(86400)?
            .checked_add(h_secs)?
            .checked_add(m_secs)?
            .checked_add(second as i64)?;
        if secs < 0 {
            None
        } else {
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64))
        }
    })
}

/// 公历日期转天数（自 1970-01-01 起）
///
/// 使用 Howard Hinnant 的算法：http://howardhinnant.github.io/date_algorithms.html
///
/// 使用 i64 中间计算和 checked 算术，防止极端年份（如 i32::MIN）导致
/// `year - 1`、`y - 399`、`era * 400` 在 i32 范围内溢出。
pub(super) fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i64> {
    // 转为 i64 计算，避免 i32 范围的 year-1 / y-399 溢出
    let y = if month <= 2 {
        (year as i64).checked_sub(1)?
    } else {
        year as i64
    };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32; // [0, 399]
    let m = month; // [1, 12]
    let d = day; // [1, 31]
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    let days = era
        .checked_mul(146097)?
        .checked_add(doe as i64)?
        .checked_sub(719468)?;
    Some(days)
}

// =============================================================================
// 模型提供商 Trait
// =============================================================================

/// 模型提供商抽象接口
///
/// 所有模型提供商必须实现此 trait，提供统一的推理接口。
/// 上层 Agent Loop 通过此接口与模型交互，无需关心具体提供商。
///
/// # 实现指南
/// - `chat`: 非流式推理，返回完整响应
/// - `chat_stream`: 流式推理，返回 Stream
/// - 辅助方法提供能力查询
#[async_trait]
// async_trait 把方法返回展开成 `Pin<Box<dyn Future<Output = ModelResult<_>>>>`，boxed Future
// 与 Result 都是 must_use，而源码里没有任何 `#[must_use]` 可删；签名不能为 lint 改动。
#[allow(clippy::double_must_use)]
pub trait ModelProvider: Send + Sync {
    /// 非流式聊天推理
    ///
    /// 发送请求并等待完整响应。适用于需要完整输出的场景。
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse>;

    /// 流式聊天推理
    ///
    /// 返回 SSE 流式响应，适用于需要实时展示输出的场景。
    /// 默认实现返回不支持错误，子类可覆盖。
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        Err(ModelError::UnsupportedFeature("流式输出".to_string()))
    }

    /// 获取提供商类型
    fn provider_type(&self) -> ProviderType;

    /// 获取配置
    fn config(&self) -> &ProviderConfig;

    /// 当前生效的 LoRA adapter 标签（`{profile}-v{version}`）。
    ///
    /// 默认从 `ProviderConfig.extra["adapter_tag"]` 读——配置层把命名 profile
    /// 展开成请求体片段时顺手写入，模型层不需要每个 provider 各写一遍。
    /// 上层把它记进训练轨迹 metadata，训练侧据此区分 adapter A/B。
    fn adapter_tag(&self) -> Option<&str> {
        self.config()
            .extra
            .get("adapter_tag")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
    }

    /// 获取当前生效的输入缓存 TTL（秒）。
    /// 默认使用 Anthropic ephemeral 的 5 分钟窗口；支持更长 TTL 的 provider
    /// 可覆盖此方法，并在运行时能力降级后返回实际生效值。
    fn cache_ttl_secs(&self) -> u64 {
        5 * 60
    }

    /// 是否支持工具调用
    fn supports_tools(&self) -> bool {
        self.config().supports_tools
    }

    /// 是否支持强制工具选择（`ToolChoice::Required`）。
    ///
    /// 默认 false。当前只有 OpenAI 协议请求体写出字面量 `"required"`；Anthropic
    /// （`"any"`）、Gemini（`ANY`）、Bedrock/Wenxin 各有自己的强制工具语法，
    /// 未做映射前一律不得消费 Required，否则调用方会误以为约束已上线。
    fn supports_forced_tool_choice(&self) -> bool {
        false
    }

    /// 是否支持图像输入
    fn supports_images(&self) -> bool {
        self.config().supports_images
    }

    /// 是否支持扩展思考
    fn supports_extended_thinking(&self) -> bool {
        self.config().supports_extended_thinking
    }

    /// 请求构造器是否会写出 `reasoning_effort`（OpenAI Chat Completions 协议参数）。
    ///
    /// 默认 false：Anthropic 用 `thinking.budget_tokens`，Gemini/Bedrock/Wenxin
    /// 各有自己的协议。只有 OpenAI 系请求体构造器返回 true；上层据此决定是否
    /// 读取会话推理强度，避免把参数发给不认识它的端点导致 400。
    fn supports_reasoning_effort(&self) -> bool {
        false
    }

    /// provider 对结构化输出的支持档位（逐家声明，默认不支持）。
    ///
    /// 携带 `request.structured_output` 的请求只有在档位覆盖该模式时才会被写进
    /// wire；否则 provider 必须在发送前返回 `UnsupportedFeature`，不得静默丢弃约束。
    fn structured_output_support(&self) -> crate::structured_output::StructuredOutputSupport {
        crate::structured_output::StructuredOutputSupport::None
    }

    /// 入口校验：请求携带的结构化输出约束必须落在本 provider 档位内。
    ///
    /// 越档时返回 `UnsupportedFeature`（发送前即失败），绝不静默丢弃约束——
    /// 静默丢弃会让调用方以为拿到了受约束的输出。
    fn ensure_structured_output_supported(&self, request: &ChatRequest) -> ModelResult<()> {
        crate::structured_output::ensure_supported(
            self.structured_output_support(),
            request.structured_output.as_ref(),
        )
        .map_err(ModelError::UnsupportedFeature)
    }

    /// 获取上下文窗口大小
    fn context_window(&self) -> usize {
        self.config().max_context_window
    }

    /// 获取最大输出 Token
    fn max_output_tokens(&self) -> u32 {
        self.config().max_output_tokens
    }

    /// 获取默认模型名称
    fn default_model(&self) -> &str {
        &self.config().default_model
    }

    /// 检查模型是否可用
    ///
    /// R14-FIX-002: 除了检查 available_models 列表外，还将 provider 的 default_model
    /// 视为始终可用——因为 default_model 是该 provider 原生支持的默认模型。
    /// 这样即使 provider 的 available_models 列表未包含用户自定义的 default_model，
    /// 路由逻辑仍能正确找到并使用该模型。
    fn is_model_available(&self, model: &str) -> bool {
        let cfg = self.config();
        let model_str = model.to_string();

        // 如果 available_models 为空，说明用户没有配置模型列表，默认所有模型都可用
        if cfg.available_models.is_empty() {
            return true;
        }

        // 检查模型是否在 available_models 列表中
        if cfg.available_models.contains(&model_str) {
            return true;
        }

        // R14-FIX-003: 同时检查 default_model，将其视为始终可用
        // 因为 default_model 是该 provider 原生支持的默认模型
        !cfg.default_model.is_empty() && cfg.default_model == model_str
    }

    /// 动态列出该提供商当前可用的模型名称（P1-1：动态模型目录刷新）
    ///
    /// 默认实现返回 `UnsupportedFeature`——只有真正实现了动态目录端点的
    /// provider（OpenAI 兼容 / Gemini / Bedrock）才覆盖此方法。
    /// 调用方（router/failover）据此决定是否可以做运行时模型目录刷新；
    /// 不支持的 provider 回退到静态 `config().available_models`。
    ///
    /// P1-1 跨 Provider handoff：失败切换到兼容 provider 后，上层可重新调用
    /// 此方法刷新目标 provider 的真实模型目录，避免 handoff 后仍使用过期
    /// 静态列表导致 "model_not_found"。
    async fn list_models(&self) -> ModelResult<Vec<String>> {
        Err(ModelError::UnsupportedFeature(format!(
            "provider {:?} 不支持动态模型目录刷新",
            self.provider_type()
        )))
    }

    /// 动态目录里声明支持推理（reasoning / extended thinking）的模型名。
    ///
    /// v1.0.588：静态 `model_catalog` 无法覆盖聚合网关不断新增的模型（实测
    /// magpie 的 `raccoon/sn-qwen4-max-p` 在 `/v1/models` 里声明 `"reasoning": true`
    /// 却未进静态目录），导致 `effective_reasoning_effort` 的静态门槛把这些模型
    /// 一律判为不支持推理、永不发送 `reasoning_effort`。本方法让 provider 把
    /// 动态目录里的能力声明一并带出来，供 router 与静态目录取并集。
    ///
    /// 默认实现返回空集：不支持动态目录的 provider、或目录未声明能力的网关，
    /// 行为与改造前完全一致（静态目录口径）。OpenAI 兼容 provider 覆写本方法，
    /// 从 `/v1/models` 原始 JSON 里提取 `reasoning` / `supported_parameters`。
    async fn list_reasoning_models(&self) -> ModelResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// 一次动态目录拉取，同时返回「全部模型名」与「声明支持推理的模型名」。
    ///
    /// 默认实现组合 [`Self::list_models`] 与 [`Self::list_reasoning_models`]；
    /// OpenAI 兼容 provider 覆写为一次 HTTP 请求解析两者，避免重复拉取。
    async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
        let models = self.list_models().await?;
        let reasoning = self.list_reasoning_models().await.unwrap_or_default();
        Ok((models, reasoning))
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod sse_buffer_tests {
    use super::SseBuffer;

    #[test]
    fn test_multiple_events_in_one_read_preserve_order() {
        let mut buf = SseBuffer::new();
        buf.push_bytes(b"data: {\"a\":1}\n\ndata: {\"a\":2}\n\ndata: {\"a\":3}\n\n");
        let got: Vec<String> = std::iter::from_fn(|| buf.take_event()).collect();
        assert_eq!(
            got,
            vec!["data: {\"a\":1}", "data: {\"a\":2}", "data: {\"a\":3}"]
        );
        assert_eq!(buf.len(), 0, "事件全部取出后不应残留字节");
    }

    #[test]
    fn test_split_reads_and_split_multibyte_char() {
        let mut buf = SseBuffer::new();
        // 「数据」被 TCP 切成两段；\r\n 也被拆开
        let s = "data: 数据\r\n\r\n";
        let bytes = s.as_bytes();
        buf.push_bytes(&bytes[..bytes.len() - 4]);
        assert!(buf.take_event().is_none(), "事件未完整前不应产出");
        buf.push_bytes(&bytes[bytes.len() - 4..]);
        assert_eq!(
            buf.take_event().as_deref(),
            Some("data: 数据"),
            "CRLF 归一化与跨读多字节字符都必须正确"
        );
    }

    #[test]
    fn test_partial_event_stays_buffered_and_crlf_normalized() {
        let mut buf = SseBuffer::new();
        buf.push_bytes(b"event: x\r\ndata: {\"k\":");
        assert!(buf.take_event().is_none());
        buf.push_bytes(b"1}\r\n\r\n");
        assert_eq!(
            buf.take_event().as_deref(),
            Some("event: x\ndata: {\"k\":1}")
        );
    }

    #[test]
    fn test_compaction_does_not_lose_unread_bytes() {
        let mut buf = SseBuffer::new();
        // 大量小事件推过 64KB 压紧阈值，验证压紧后剩余事件不丢
        let mut payload = Vec::new();
        for i in 0..9000 {
            payload.extend_from_slice(format!("data: {{\"i\":{i}}}\n\n").as_bytes());
        }
        buf.push_bytes(&payload);
        let mut count = 0;
        while let Some(ev) = buf.take_event() {
            assert!(ev.starts_with("data: "));
            count += 1;
        }
        assert_eq!(count, 9000, "压紧过程中不得丢失任何事件");
        assert_eq!(buf.len(), 0);
    }

    #[test]
    fn test_invalid_utf8_is_lossy_decoded() {
        let mut buf = SseBuffer::new();
        buf.push_bytes(b"data: ab\xffcd\n\n");
        let ev = buf.take_event().unwrap();
        assert!(
            ev.contains('\u{fffd}'),
            "非法字节按 lossy 处理，不得卡住缓冲区"
        );
    }
}

#[cfg(test)]
mod default_headers_tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};

    #[test]
    fn merge_fills_missing_but_never_overwrites_explicit_headers() {
        // 复刻 reqwest::Client::execute 的 Entry::Vacant 语义：请求级显式头优先。
        // Bedrock 的 SigV4 Authorization / x-amz-date 是每次请求动态算出来的，
        // 一旦被 default_headers 覆盖，签名就会对不上。
        let mut defaults = HeaderMap::new();
        defaults.insert(AUTHORIZATION, HeaderValue::from_static("Bearer default"));
        defaults.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_static("default-key"),
        );
        defaults.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut request = reqwest::Client::new()
            .post("http://127.0.0.1:1/v1/chat")
            .header("authorization", "AWS4-HMAC-SHA256 Credential=sig-xyz")
            .build()
            .expect("构建请求");

        merge_default_headers(&mut request, &defaults);

        let got = request.headers();
        assert_eq!(
            got.get(AUTHORIZATION).unwrap(),
            "AWS4-HMAC-SHA256 Credential=sig-xyz",
            "动态签名绝不能被 default_headers 覆盖"
        );
        assert_eq!(got.get("x-api-key").unwrap(), "default-key");
        assert_eq!(got.get(CONTENT_TYPE).unwrap(), "application/json");
    }

    #[test]
    fn merge_is_case_insensitive_and_empty_defaults_are_noop() {
        // HeaderName 会规范化大小写：DEFAULT 里的 Authorization 与请求里显式
        // 设置的 authorization 是同一个键，不能出现两个同名头。
        let mut defaults = HeaderMap::new();
        defaults.insert(AUTHORIZATION, HeaderValue::from_static("Bearer default"));
        let mut explicit = reqwest::Client::new()
            .post("http://127.0.0.1:1/v1/chat")
            .header("AUTHORIZATION", "Bearer explicit")
            .build()
            .unwrap();
        merge_default_headers(&mut explicit, &defaults);
        assert_eq!(
            explicit.headers().get(AUTHORIZATION).unwrap(),
            "Bearer explicit"
        );
        assert_eq!(explicit.headers().len(), 1, "不应出现重复的同名头");

        let mut untouched = reqwest::Client::new()
            .post("http://127.0.0.1:1/v1/chat")
            .header("x-custom", "keep")
            .build()
            .unwrap();
        merge_default_headers(&mut untouched, &HeaderMap::new());
        assert_eq!(untouched.headers().len(), 1);
        assert_eq!(untouched.headers().get("x-custom").unwrap(), "keep");
    }
}

/// 判定非 2xx 响应是否重试。
///
/// `retry_on_rate_limit=false`（多 Key 池成员）时，429 必须立即上抛换 key，
/// 即使服务端带了 `x-should-retry: true` 也不得在同一把 key 上退避重试。
fn should_retry_response(
    status: u16,
    should_retry: Option<bool>,
    retry_on_rate_limit: bool,
) -> bool {
    let is_rate_limited = status == 429 && retry_on_rate_limit;
    let is_transient = is_rate_limited || (500..600).contains(&status);
    let rate_limit_opt_out = status == 429 && !retry_on_rate_limit;
    match should_retry {
        Some(true) => !rate_limit_opt_out,
        Some(false) => false,
        None => is_transient,
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn test_rate_limit_opt_out_beats_server_retry_header() {
        assert!(
            !should_retry_response(429, Some(true), false),
            "多 Key 池成员关掉 429 重试后，x-should-retry:true 也不得拉回同 key 重试"
        );
        assert!(
            should_retry_response(429, Some(true), true),
            "允许 429 重试时，x-should-retry:true 应生效"
        );
        assert!(!should_retry_response(429, None, false));
        assert!(should_retry_response(429, None, true));
        assert!(should_retry_response(503, Some(true), false));
        assert!(!should_retry_response(503, Some(false), true));
        assert!(should_retry_response(503, None, false));
    }

    #[test]
    fn test_parse_retry_after_seconds() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("120"),
        );
        let delay = parse_retry_after(&headers).unwrap();
        assert_eq!(delay, std::time::Duration::from_secs(120));
    }

    #[test]
    fn test_parse_retry_after_missing() {
        let headers = reqwest::header::HeaderMap::new();
        assert!(parse_retry_after(&headers).is_none());
    }

    #[test]
    fn test_parse_retry_after_invalid() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("not-a-number-or-date"),
        );
        assert!(parse_retry_after(&headers).is_none());
    }

    #[test]
    fn test_parse_http_date_valid() {
        // 1970-01-01 00:00:00 GMT = epoch
        let result = parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT").unwrap();
        assert_eq!(result, std::time::UNIX_EPOCH);

        // 2024-01-01 00:00:00 GMT
        let result = parse_http_date("Mon, 01 Jan 2024 00:00:00 GMT").unwrap();
        let expected_secs = 1704067200u64; // 已验证的 Unix 时间戳
        assert_eq!(
            result,
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(expected_secs)
        );
    }

    #[test]
    fn test_parse_http_date_invalid() {
        assert!(parse_http_date("invalid").is_none());
        assert!(parse_http_date("Mon, 99 Xxx 2024 00:00:00 GMT").is_none());
        // R9-F9: day=0 是原始 panic 的直接触发条件，必须有回归测试
        assert!(parse_http_date("Mon, 00 Jan 2024 00:00:00 GMT").is_none());
    }

    #[test]
    fn test_days_from_civil_epoch() {
        // 1970-01-01 = day 0
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        // 1970-01-02 = day 1
        assert_eq!(days_from_civil(1970, 1, 2), Some(1));
        // 2024-01-01
        assert_eq!(days_from_civil(2024, 1, 1), Some(19723));
    }
}

#[cfg(test)]
mod sse_helpers_tests {
    use super::*;

    #[test]
    fn test_sse_data_payloads_accepts_optional_space_and_skips_non_data() {
        let event = concat!(
            ": comment\n",
            "id: abc\n",
            "event: content_block_delta\n",
            "data: {\"a\":1}\n",
            "data:{\"b\":2}\n",
            "data:\n",
            "data:   \n",
        );
        assert_eq!(
            sse_data_payloads(event),
            vec!["{\"a\":1}", "{\"b\":2}"],
            "冒号后空格可选；空 data 行、注释、id、event 行都不应算载荷"
        );
    }

    #[test]
    fn test_sse_event_groups_pairs_each_event_with_its_own_data() {
        let event = concat!(
            "event: message_start\n",
            "data: {\"m\":1}\n",
            "event: content_block_delta\n",
            "data: {\"d\":1}\n",
            "data: {\"d\":2}\n",
        );
        let groups = sse_event_groups(event);
        assert_eq!(groups.len(), 2, "两个 event: 段应切成两组");
        assert_eq!(groups[0].0, "message_start");
        assert_eq!(groups[0].1, vec!["{\"m\":1}"]);
        assert_eq!(groups[1].0, "content_block_delta");
        assert_eq!(
            groups[1].1,
            vec!["{\"d\":1}", "{\"d\":2}"],
            "同一 event 段的多条 data 行必须都留在该组"
        );
    }

    #[test]
    fn test_sse_event_groups_accepts_bare_prefix_and_no_event_line() {
        // 无 event: 行时全部 data 归到空类型组；event: 后无空格也合法。
        assert_eq!(
            sse_event_groups("data: {\"x\":1}\ndata: {\"x\":2}\n"),
            vec![("", vec!["{\"x\":1}", "{\"x\":2}"])]
        );
        assert_eq!(
            sse_event_groups("event:content_block_delta\ndata:{\"x\":1}\n"),
            vec![("content_block_delta", vec!["{\"x\":1}"])]
        );
    }

    #[test]
    fn test_parse_sse_payloads_joins_multiline_then_falls_back_per_line() {
        // ① 规范多行：拼接后是一个合法 JSON。
        let split = ["{\"a\":1,", "\"b\":2}"];
        let joined = parse_sse_payloads(&split, |s| {
            serde_json::from_str::<serde_json::Value>(s).ok()
        });
        assert_eq!(joined.len(), 1, "多行拼接应只产出一个结果");
        assert_eq!(joined[0]["b"], 2);

        // ② 非标准网关：多条完整 JSON 塞同一事件，拼接非法 → 逐行兜底全部产出。
        let multi = ["{\"a\":1}", "{\"a\":2}"];
        let each = parse_sse_payloads(&multi, |s| {
            serde_json::from_str::<serde_json::Value>(s).ok()
        });
        assert_eq!(each.len(), 2, "逐行兜底不得丢任何一条");
        assert_eq!(each[0]["a"], 1);
        assert_eq!(each[1]["a"], 2);
    }
}
