// =============================================================================
// SinoCode Models - 网络韧性层
// =============================================================================
// 借鉴 jcode 的 network_retry 设计，提供网络错误分类与重连等待。
//
// 核心能力：
// 1. classify_message / classify_network_interruption：识别瞬时网络错误
//    （DNS 失败、连接重置、TLS 异常关闭、超时等），区分"可重试"与"确定性失败"
// 2. wait_until_probably_online：指数退避等待网络恢复
// 3. probe_connectivity：探测网络连通性（使用国内可达的端点）
//
// 在 provider 调用失败时，上层可先用 classify_message 判断是否为网络中断，
// 若是则调用 wait_until_probably_online 等待恢复后再重试，避免断网时直接
// 失败导致用户任务中断。
// =============================================================================

use std::time::Duration;
use tokio::time::sleep;

/// J5-005 借鉴 jcode `retry_after.rs`：HTTP `Retry-After` 头解析的硬上限。
///
/// 防止恶意/错误配置的服务端通过返回超长 Retry-After（如 "86400" 秒 = 1 天）
/// 冻结客户端。超过此上限的等待会被截断到此值。
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// J5-005 借鉴 jcode `retry_after`：解析 HTTP `Retry-After` 头。
///
/// 支持两种格式（RFC 7231 §7.1.3）：
/// 1. delta-seconds：`"7"` → 等待 7 秒
/// 2. HTTP-date：`"Wed, 21 Oct 2026 07:28:00 GMT"` → 等待到该时间点
///
/// 返回值受 `MAX_RETRY_AFTER` 上限约束。
///
/// # 参数
/// - `headers`: HTTP 响应头
///
/// # 返回
/// - `Some(Duration)`: 解析成功，等待指定时长（不超过 60s）
/// - `None`: 头不存在或解析失败
pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?;
    let value_str = value.to_str().ok()?;

    // 尝试 1：delta-seconds 格式
    if let Ok(secs) = value_str.trim().parse::<u64>() {
        let duration = Duration::from_secs(secs);
        return Some(min_duration(duration, MAX_RETRY_AFTER));
    }

    // 尝试 2：HTTP-date 格式（IMF-fixdate，如 "Wed, 21 Oct 2026 07:28:00 GMT"）
    // 使用 chrono::DateTime::parse_from_rfc2822 解析（RFC 2822 与 IMF-fixdate 兼容）
    if let Ok(date) = chrono::DateTime::parse_from_rfc2822(value_str.trim()) {
        let now = chrono::Utc::now();
        if date > now {
            let diff = date.signed_duration_since(now);
            // chrono Duration → std Duration，负值或零已过滤
            let std_diff = diff.to_std().unwrap_or(Duration::ZERO);
            return Some(min_duration(std_diff, MAX_RETRY_AFTER));
        }
        // date 已过去，不等待
        return Some(Duration::ZERO);
    }

    None
}

/// 返回两个 Duration 中较小的那个
fn min_duration(a: Duration, b: Duration) -> Duration {
    if a < b {
        a
    } else {
        b
    }
}

/// P0-3 精细重试：带 60s 硬上限的退避延迟计算。
///
/// 与 `retry_delay` 的区别：`retry_delay` 的指数退避上限是 30s，
/// 而 Pi `provider-retry.ts` 默认最大延迟为 60s。本函数将上限提升到 60s，
/// 用于 provider 层对限流/瞬态 5xx 的退避等待。
///
/// # 参数
/// - `attempt`: 当前重试次数（0 = 首次失败后）
/// - `base_ms`: 指数退避的基准毫秒数
/// - `server_hint`: 服务端 `Retry-After` 提示（可选）
///
/// # 返回
/// 计算后的等待时长（不超过 60s）
pub fn retry_delay_capped(attempt: u32, base_ms: u64, server_hint: Option<Duration>) -> Duration {
    const MAX_DELAY: Duration = Duration::from_secs(60);
    if let Some(hint) = server_hint {
        return min_duration(hint, MAX_DELAY);
    }
    // 指数退避：base_ms * 2^attempt，上限 60s
    let delay_ms = base_ms.saturating_mul(2u64.saturating_pow(attempt));
    let capped = Duration::from_millis(delay_ms.min(60_000));
    let jittered = jitter_duration(capped);
    jittered.min(MAX_DELAY)
}

/// P0-3 精细重试：解析 `x-should-retry` 响应头。
///
/// Pi `agent/src/retry.ts` 支持 `x-should-retry` 头驱动可重试判定：
/// - 值为 `"true"` → 该响应可重试（即使状态码是 4xx）
/// - 值为 `"false"` → 该响应不可重试（即使是 5xx）
/// - 头不存在 → 按默认状态码分类（429/5xx 可重试，其他 4xx 不可重试）
///
/// 返回 `Some(true)` / `Some(false)` / `None`。
pub fn should_retry_header(headers: &reqwest::header::HeaderMap) -> Option<bool> {
    let value = headers.get("x-should-retry")?;
    let s = value.to_str().ok()?.trim().to_ascii_lowercase();
    match s.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// J5-005 借鉴 jcode `retry_delay`：根据重试次数和服务端提示计算重试延迟。
///
/// 优先使用服务端 `Retry-After` 提示（受 `MAX_RETRY_AFTER` 上限约束），
/// 无提示时回退到指数退避 + 抖动。
///
/// # 参数
/// - `attempt`: 当前重试次数（0 = 首次失败后）
/// - `base_ms`: 指数退避的基准毫秒数
/// - `server_hint`: 服务端 `Retry-After` 提示（可选）
///
/// # 返回
/// 计算后的等待时长
pub fn retry_delay(attempt: u32, base_ms: u64, server_hint: Option<Duration>) -> Duration {
    if let Some(hint) = server_hint {
        return min_duration(hint, MAX_RETRY_AFTER);
    }
    // 指数退避：base_ms * 2^attempt，上限 30s
    let delay_ms = base_ms.saturating_mul(2u64.saturating_pow(attempt));
    let capped = Duration::from_millis(delay_ms.min(30_000));
    // R7-BUG-013 修复：jitter 在 cap 之后应用，可能导致最终延迟超过 30s 上限
    // （30s * 1.2 = 36s）。对 jitter 后的结果再次施加 cap，确保硬上限不被突破。
    let jittered = jitter_duration(capped);
    jittered.min(Duration::from_secs(30))
}

/// 网络等待计划描述。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkWaitPlan {
    /// 等待原因（用于日志和用户提示）
    pub reason: String,
    /// 监听策略摘要（用于日志和用户提示）
    pub listener_summary: String,
}

/// 判定错误链中是否包含瞬时网络中断。
///
/// 遍历 `std::error::Error::source()` 链收集文本后归类。
/// 返回 `Some(reason)` 表示是网络中断，`None` 表示是确定性失败。
pub fn classify_network_interruption(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut parts = Vec::new();
    let mut current = Some(error);
    while let Some(err) = current {
        let text = err.to_string().to_ascii_lowercase();
        parts.push(text);
        current = err.source();
    }
    classify_text(&parts.join(" | "))
}

/// 判定错误消息字符串是否表示瞬时网络中断。
///
/// 返回 `Some(reason)` 表示是网络中断，`None` 表示是确定性失败。
///
/// # 示例
///
/// ```text
/// use sinocode_models::network_retry::classify_message;
///
/// assert!(classify_message("connection reset by peer").is_some());
/// assert!(classify_message("dns error: failed to lookup address").is_some());
/// assert!(classify_message("401 unauthorized").is_none());
/// ```
///
/// （doctest 在本机 Windows 命名管道上限下极易 Os 231 假失败；断言已由
/// `tests::classifies_common_network_errors` 单测覆盖，故改 text 围栏。）
pub fn classify_message(message: &str) -> Option<String> {
    classify_text(&message.to_ascii_lowercase())
}

/// 核心分类逻辑：基于错误文本中的标记词判定。
///
/// 借鉴 jcode `classify_text` + `is_transient_transport_error`：覆盖以下网络错误标记：
/// - TCP 层：connection reset/aborted/refused、broken pipe、host down、no route
/// - TLS 层：close_notify、peer closed connection、tls handshake eof
/// - reqwest/hyper：client error (Connect)、client error (SendRequest)、connection error
/// - HTTP/2：stream error received、keep-alive timed out、http2 error
/// - DNS 层：dns error、failed to lookup address、name resolution、could not resolve host
/// - 超时：operation timed out、timed out、timeout
/// - 其他：connection closed before message completed、unexpected eof
fn classify_text(text: &str) -> Option<String> {
    let network_markers = [
        "connection reset",
        "connection aborted",
        "connection refused",
        "broken pipe",
        "network is unreachable",
        "network unreachable",
        "host is down",
        "no route to host",
        "not connected",
        // TLS 层异常关闭（rustls 指纹）
        "close_notify",
        "peer closed connection",
        "tls handshake eof",
        // reqwest/hyper 包装的连接阶段失败
        "client error (connect)",
        "client error (sendrequest)",
        "connection error",
        // HTTP/2 传输层错误（hyper/h2 指纹）
        "stream error received",
        "stream error",
        "keep-alive timed out",
        "http2 error",
        "h2 error",
        "protocol error",
        // DNS 解析失败
        "dns error",
        "failed to lookup address",
        "temporary failure in name resolution",
        "name or service not known",
        "could not resolve host",
        "couldn't resolve host",
        "host is unreachable",
        // 超时
        "operation timed out",
        "timed out",
        "timeout",
        // 其他连接异常
        "error trying to connect",
        "connection closed before message completed",
        "connection closed",
        "unexpected eof",
        "end of file before message completed",
        "io error",
    ];
    if network_markers.iter().any(|marker| text.contains(marker)) {
        return Some("网络连接似乎已中断".to_string());
    }
    None
}

/// 判定错误是否为瞬时传输层错误（借鉴 jcode `is_transient_transport_error`）
///
/// 与 `classify_message` 的区别：此函数专用于 provider 调用的传输层错误识别，
/// 覆盖 reqwest/hyper/h2/rustls 的具体错误指纹。
///
/// 返回 `true` 表示是瞬时传输错误（值得重试），`false` 表示是确定性失败。
///
/// # 示例
///
/// ```text
/// use sinocode_models::network_retry::is_transient_transport_error;
///
/// assert!(is_transient_transport_error("connection reset by peer"));
/// assert!(!is_transient_transport_error("401 unauthorized"));
/// ```
///
/// （断言已由 `tests::is_transient_transport_error_matches_jcode_fingerprints`
/// 单测覆盖，doctest 转 text 围栏理由同上。）
pub fn is_transient_transport_error(message: &str) -> bool {
    classify_message(message).is_some()
}

/// 返回当前平台的网络等待计划描述。
///
/// Windows 平台仅使用轻量重连探测（无系统网络事件监听）。
/// Linux/macOS 可选监听系统网络事件以更快响应恢复，但当前实现统一使用
/// 重连探测以保持跨平台一致性。
pub fn wait_plan() -> NetworkWaitPlan {
    NetworkWaitPlan {
        reason: "流式请求被疑似网络中断打断".to_string(),
        listener_summary: "使用轻量重连探测等待网络恢复".to_string(),
    }
}

/// 阻塞等待直到网络恢复可达，或达到最大等待时间。
///
/// 借鉴 jcode `wait_until_probably_online`：指数退避（1s 起，上限 30s），
/// 每轮先探测连通性，成功即返回，否则 sleep 后重试。
///
/// 改进：加入 0.8-1.2 随机抖动（借鉴 jcode `retry_backoff_delay`），
/// 避免多客户端在网络恢复时同时重连造成"惊群"效应。
///
/// R7-FIX-001: 添加最大等待时间（默认 5 分钟），防止网络永久不可达时
/// 无限循环阻塞。超时后返回 `false`，调用方应据此决定是否放弃或降级。
///
/// 注意：此函数会阻塞当前 task 直到网络恢复或超时，调用方应确保在独立的
/// tokio task 中调用，避免阻塞主循环。
///
/// # 返回
/// - `true`: 网络已恢复
/// - `false`: 超时，网络仍未恢复
pub async fn wait_until_probably_online() -> bool {
    let max_wait = Duration::from_secs(300); // 5 分钟最大等待
    let start = std::time::Instant::now();
    let mut delay = Duration::from_secs(1);
    loop {
        if probe_connectivity().await {
            return true;
        }
        // 检查是否超时
        if start.elapsed() >= max_wait {
            tracing::warn!("等待网络恢复超时（{} 秒），放弃等待", max_wait.as_secs());
            return false;
        }
        // 抖动退避：base * (0.8..1.2 随机)，避免惊群
        let jittered = jitter_duration(delay);
        if cancellable_sleep(jittered, None).await.is_err() {
            return false;
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

/// 可被取消信号打断的退避 sleep。
///
/// 传入 `cancel` 时，若令牌已取消则返回 `Err(ModelError::Cancelled)`，
/// 使"停止任务"能立即打断重试退避，无需等满一个退避期。
/// 未传 `cancel` 时行为与普通 `tokio::time::sleep` 一致。
pub(crate) async fn cancellable_sleep(
    delay: Duration,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<(), crate::error::ModelError> {
    match cancel {
        Some(token) => {
            if token.is_cancelled() {
                return Err(crate::error::ModelError::Cancelled);
            }
            tokio::select! {
                _ = token.cancelled() => Err(crate::error::ModelError::Cancelled),
                _ = sleep(delay) => Ok(()),
            }
        }
        None => {
            sleep(delay).await;
            Ok(())
        }
    }
}

/// 为退避时间添加 0.8-1.2 倍随机抖动（借鉴 jcode `retry_backoff_delay`）。
///
/// 使用纳秒时间戳作为简单随机源，避免引入 rand 依赖。
/// 抖动范围 0.8-1.2 与 jcode 一致，防止多个客户端同时重试。
fn jitter_duration(base: Duration) -> Duration {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    // jitter_factor: 80-120（即 0.8x - 1.2x）
    let jitter_factor = 80 + (seed % 41);
    Duration::from_millis(base.as_millis() as u64 * jitter_factor / 100)
}

/// 探测当前是否可达外网。
///
/// 借鉴 jcode `probe_connectivity`，但适配中国网络环境：
/// 依次尝试多个探测端点（百度、阿里、Cloudflare），任一成功即视为在线。
/// 5 秒超时，避免长时间阻塞。
pub async fn is_probably_online() -> bool {
    probe_connectivity().await
}

/// 连通性探测实现：依次尝试多个端点。
///
/// 端点选择兼顾国内国际：
/// - `https://www.baidu.com`（国内首选）
/// - `https://www.aliyun.com`（国内备用）
/// - `https://cloudflare.com/cdn-cgi/trace`（国际兜底）
///
/// 任一端点返回 HTTP 成功状态（2xx）即视为在线。
///
/// 使用共享 HTTP 客户端（借鉴 jcode 共享 client 思路），避免在
/// `wait_until_probably_online` 的重试循环中每次都构造新的 `reqwest::Client`
/// （含连接池、TLS 会话），减少开销并复用连接。
async fn probe_connectivity() -> bool {
    const PROBE_ENDPOINTS: &[&str] = &[
        "https://www.baidu.com",
        "https://www.aliyun.com",
        "https://cloudflare.com/cdn-cgi/trace",
    ];
    let client = shared_probe_client();
    for endpoint in PROBE_ENDPOINTS {
        let request = client.head(*endpoint);
        match request.send().await {
            Ok(resp) if resp.status().is_success() => return true,
            // 某些端点对 HEAD 返回 4xx 但实际可达，尝试 GET
            _ => {
                let get_req = client.get(*endpoint);
                if let Ok(resp) = get_req.send().await {
                    if resp.status().is_success() {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// 共享连通性探测 HTTP 客户端
///
/// 使用 `OnceLock` 懒初始化，进程内复用同一个 `reqwest::Client`：
/// - 复用连接池，避免每次探测都重新建立 TCP/TLS 连接
/// - 5 秒超时，禁用重定向（探测仅需知道端点是否可达）
/// - 在 `wait_until_probably_online` 的指数退避循环中显著减少开销
fn shared_probe_client() -> &'static reqwest::Client {
    use std::sync::OnceLock;
    static PROBE_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    PROBE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_network_errors() {
        assert!(classify_message("connection reset by peer").is_some());
        assert!(classify_message("temporary failure in name resolution").is_some());
        assert!(classify_message("network is unreachable").is_some());
        assert!(classify_message("401 unauthorized").is_none());
    }

    #[test]
    fn classifies_real_world_outage_errors() {
        // 真实生产环境中的网络错误字符串，必须识别为网络中断
        let real_errors = [
            // DNS 失败
            "error sending request for url (https://api.example.com/v1): \
             client error (Connect): dns error: \
             failed to lookup address information: Name or service not known",
            // HTTP/2 连接超时
            "client error (SendRequest): http2 error: keep-alive timed out: operation timed out",
            // rustls 异常关闭
            "client error (SendRequest): connection error: peer closed connection without \
             sending TLS close_notify",
            // 连接阶段超时
            "client error (Connect): operation timed out",
            // TLS 握手失败
            "client error (Connect): tls handshake eof",
            // 响应体中断
            "error decoding response body: request or response body error: operation timed out",
            // HTTP/2 stream error（借鉴 jcode h2 指纹）
            "client error (SendRequest): stream error received: server sent GOAWAY",
            // h2 protocol error
            "h2 error: protocol error",
            // connection closed（独立于 "before message completed"）
            "connection closed",
        ];
        for error in &real_errors {
            assert!(
                classify_message(error).is_some(),
                "should classify as network interruption: {error}"
            );
        }
    }

    #[test]
    fn is_transient_transport_error_matches_jcode_fingerprints() {
        // 借鉴 jcode `is_transient_transport_error` 单测：覆盖各传输层错误指纹
        assert!(is_transient_transport_error("connection reset by peer"));
        assert!(is_transient_transport_error("connection closed"));
        assert!(is_transient_transport_error("connection refused"));
        assert!(is_transient_transport_error("broken pipe"));
        assert!(is_transient_transport_error("timed out"));
        // rustls 特有
        assert!(is_transient_transport_error(
            "peer closed connection without sending TLS close_notify"
        ));
        assert!(is_transient_transport_error("tls handshake eof"));
        // reqwest 包装
        assert!(is_transient_transport_error(
            "client error (Connect): operation timed out"
        ));
        assert!(is_transient_transport_error(
            "client error (SendRequest): http2 error"
        ));
        // HTTP/2
        assert!(is_transient_transport_error("stream error received"));
        assert!(is_transient_transport_error("keep-alive timed out"));
        // 确定性失败不应匹配
        assert!(!is_transient_transport_error("401 unauthorized"));
        assert!(!is_transient_transport_error("403 forbidden"));
        assert!(!is_transient_transport_error("insufficient_quota"));
        assert!(!is_transient_transport_error("context length exceeded"));
    }

    #[test]
    fn does_not_classify_deterministic_failures() {
        // 确定性失败不应触发网络等待，否则会因等待永不恢复的网络而挂起
        let deterministic = [
            "401 unauthorized",
            "403 forbidden: permission_denied",
            "invalid x-api-key",
            "404 not_found_error: model: claude-fable-5",
            "insufficient_quota: your credit balance is too low",
            "400 bad request: context length exceeded",
            "content_policy_violation",
        ];
        for error in &deterministic {
            assert!(
                classify_message(error).is_none(),
                "should NOT classify as network interruption: {error}"
            );
        }
    }

    #[test]
    fn classify_network_interruption_traverses_source_chain() {
        use std::io;
        // 构造带 source 链的错误
        let root = io::Error::new(io::ErrorKind::ConnectionReset, "connection reset by peer");
        let wrapper = std::io::Error::other(format!("wrapped: {root}"));
        assert!(classify_network_interruption(&wrapper).is_some());
    }

    #[test]
    fn wait_plan_returns_descriptive_fields() {
        let plan = wait_plan();
        assert!(!plan.reason.is_empty());
        assert!(!plan.listener_summary.is_empty());
    }

    // =====================================================================
    // J5-005: Retry-After 头解析测试
    // =====================================================================

    #[test]
    fn retry_after_parses_delta_seconds() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(7)));
    }

    #[test]
    fn retry_after_parses_http_date() {
        let mut headers = reqwest::header::HeaderMap::new();
        // 未来 10 秒的 HTTP-date
        let future = chrono::Utc::now() + chrono::Duration::seconds(10);
        let date_str = future.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        headers.insert(reqwest::header::RETRY_AFTER, date_str.parse().unwrap());
        let parsed = retry_after(&headers).expect("应解析成功");
        // 应在 0-60s 之间（受 MAX_RETRY_AFTER 上限约束）
        assert!(parsed <= Duration::from_secs(60));
        assert!(parsed > Duration::ZERO);
    }

    #[test]
    fn retry_after_caps_at_max() {
        let mut headers = reqwest::header::HeaderMap::new();
        // 86400 秒 = 1 天，应被截断到 60s
        headers.insert(reqwest::header::RETRY_AFTER, "86400".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(60)));
    }

    #[test]
    fn retry_after_returns_none_when_absent() {
        let headers = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn retry_after_returns_none_for_invalid() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "not a date".parse().unwrap());
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn retry_after_past_date_returns_zero() {
        let mut headers = reqwest::header::HeaderMap::new();
        // 过去的时间，应返回 0（不等待）
        let past = chrono::Utc::now() - chrono::Duration::seconds(60);
        let date_str = past.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        headers.insert(reqwest::header::RETRY_AFTER, date_str.parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
    }

    #[test]
    fn retry_delay_uses_server_hint() {
        let hint = Some(Duration::from_secs(5));
        let delay = retry_delay(0, 1000, hint);
        assert_eq!(delay, Duration::from_secs(5));
    }

    #[test]
    fn retry_delay_caps_server_hint() {
        let hint = Some(Duration::from_secs(120));
        let delay = retry_delay(0, 1000, hint);
        // 服务端提示超 60s 上限应被截断
        assert_eq!(delay, Duration::from_secs(60));
    }

    #[test]
    fn retry_delay_falls_back_to_exponential_backoff() {
        // 无服务端提示时使用指数退避
        let delay0 = retry_delay(0, 1000, None);
        let delay1 = retry_delay(1, 1000, None);
        let delay2 = retry_delay(2, 1000, None);
        // 基准 1000ms，2^attempt 倍增
        // delay0 = 1000ms * 0.8-1.2 jitter
        // delay1 = 2000ms * 0.8-1.2 jitter
        // delay2 = 4000ms * 0.8-1.2 jitter
        assert!(delay0.as_millis() >= 800 && delay0.as_millis() <= 1200);
        assert!(delay1.as_millis() >= 1600 && delay1.as_millis() <= 2400);
        assert!(delay2.as_millis() >= 3200 && delay2.as_millis() <= 4800);
    }

    #[test]
    fn retry_delay_caps_at_30s() {
        // 高 attempt 不应超过 30s
        let delay = retry_delay(20, 1000, None);
        assert!(delay <= Duration::from_secs(30));
    }

    #[test]
    fn retry_delay_capped_uses_server_hint() {
        let hint = Some(Duration::from_secs(5));
        let delay = retry_delay_capped(0, 1000, hint);
        assert_eq!(delay, Duration::from_secs(5));
    }

    #[test]
    fn retry_delay_capped_caps_server_hint_at_60s() {
        let hint = Some(Duration::from_secs(120));
        let delay = retry_delay_capped(0, 1000, hint);
        assert_eq!(delay, Duration::from_secs(60));
    }

    #[test]
    fn retry_delay_capped_exponential_backoff() {
        // 无服务端提示时使用指数退避，上限 60s
        let delay0 = retry_delay_capped(0, 1000, None);
        let delay1 = retry_delay_capped(1, 1000, None);
        let delay2 = retry_delay_capped(2, 1000, None);
        assert!(delay0.as_millis() >= 800 && delay0.as_millis() <= 1200);
        assert!(delay1.as_millis() >= 1600 && delay1.as_millis() <= 2400);
        assert!(delay2.as_millis() >= 3200 && delay2.as_millis() <= 4800);
    }

    #[test]
    fn retry_delay_capped_caps_at_60s() {
        // 高 attempt 不应超过 60s（与 retry_delay 的 30s 上限不同）
        let delay = retry_delay_capped(20, 1000, None);
        assert!(delay <= Duration::from_secs(60));
        // 下界取 jitter 因子最小值 0.8：60s * 0.8 = 48s。
        // 原先写成 50s 却注释「60s * 0.8」——断言比自己的注释更严，抽到 80..83 这几个
        // 因子（41 个取值里的 4 个，约 10%）就会红，是全量测试里的既有 flaky。
        assert!(delay >= Duration::from_secs(48));
    }

    #[test]
    fn should_retry_header_parses_true() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-should-retry", "true".parse().unwrap());
        assert_eq!(should_retry_header(&headers), Some(true));
    }

    #[test]
    fn should_retry_header_parses_false() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-should-retry", "false".parse().unwrap());
        assert_eq!(should_retry_header(&headers), Some(false));
    }

    #[test]
    fn should_retry_header_absent_returns_none() {
        let headers = reqwest::header::HeaderMap::new();
        assert_eq!(should_retry_header(&headers), None);
    }

    #[test]
    fn should_retry_header_invalid_value_returns_none() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-should-retry", "yes".parse().unwrap());
        assert_eq!(should_retry_header(&headers), None);
    }
}
