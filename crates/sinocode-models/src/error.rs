// =============================================================================
// SinoCode Models - 错误类型
// =============================================================================

use thiserror::Error;

/// 模型层的错误类型
#[derive(Error, Debug)]
pub enum ModelError {
    /// API 调用失败
    #[error("API 调用失败: {0}")]
    ApiError(String),

    /// API Key 未配置
    #[error("未配置 API Key")]
    MissingApiKey(String),

    /// 认证失败
    #[error("认证失败: {0}")]
    AuthenticationError(String),

    /// 请求超时
    #[error("请求超时: {0}")]
    TimeoutError(String),

    /// 速率限制
    #[error("速率限制: {0}")]
    RateLimitError(String),

    /// 模型不支持请求的功能
    #[error("模型不支持: {0}")]
    UnsupportedFeature(String),

    /// 上下文窗口溢出
    #[error("上下文窗口溢出: {0}")]
    ContextOverflow(String),

    /// 响应解析失败
    #[error("响应解析失败: {0}")]
    ParseError(String),

    /// 请求构建失败
    #[error("请求错误: {0}")]
    RequestError(String),

    /// 流式响应错误
    #[error("流式响应错误: {0}")]
    StreamError(String),

    /// HTTP 请求错误
    ///
    /// Display 会沿 source 链下探（最多 5 层）取最深层的原因拼进文案：
    /// reqwest 顶层 Display 只有「error sending request for url (…)」，
    /// 真正可诊断的 `connect ECONNREFUSED 127.0.0.1:8080` 藏在 source 链底
    /// （对标 Pi 4c992154d「keep the underlying cause in connection error
    /// messages」，5 层上限同款）。
    #[error("HTTP 错误: {}", format_error_chain(.0))]
    HttpError(#[from] reqwest::Error),

    /// JSON 序列化错误
    #[error("JSON 错误: {0}")]
    JsonError(#[from] serde_json::Error),

    /// 所有模型（含回退链）均请求失败
    #[error("所有模型均请求失败（主模型及回退链）")]
    AllModelsFailed,

    /// 请求被取消（停止任务打断重试退避/等待网络恢复）
    #[error("请求已取消")]
    Cancelled,
}

/// 错误响应体进入用户可见文案前的截取长度（v1.0.457）
///
/// 传输层为防止 OOM 已有 2048 的读取上限，但那是**读多少**，不是**展示多少**。
/// 会话实证：一次 403 把整整 2KB 的 Cloudflare 挑战页 HTML
/// （`<!DOCTYPE html>…`）原样拼进错误文案，既淹没了真正的故障信息，
/// 也让错误在日志/UI 里几乎无法阅读。
const SHOWN_BODY_LEN: usize = 300;

/// source 链下探的层数上限（与 Pi 4c992154d 同款）
const ERROR_CHAIN_DEPTH: usize = 5;

/// 沿错误 source 链下探，把最深层的原因拼进顶层文案
///
/// 连接类错误的原因（`connect ECONNREFUSED …` / DNS 失败 / 超时）不在
/// reqwest 顶层 Display 里，而在 hyper 的 source 链底——只显示顶层等于
/// 「Connection error.」什么都不说。链底与顶层同文（无更深原因）时不重复拼。
pub(crate) fn format_error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let top = err.to_string();
    let mut deepest = String::new();
    let mut current = err.source();
    for _ in 0..ERROR_CHAIN_DEPTH {
        match current {
            Some(e) => {
                deepest = e.to_string();
                current = e.source();
            }
            None => break,
        }
    }
    if deepest.is_empty() || deepest == top {
        top
    } else {
        format!("{top}（原因: {deepest}）")
    }
}

/// 把 HTTP 错误响应体整理成一句话摘要（v1.0.457）
///
/// # 为什么需要
///
/// 网关（Cloudflare / Nginx / API 网关）返回 4xx/5xx 时，响应体常常是一整个 HTML
/// 页面而不是 JSON 错误信息。把页面正文直接拼进错误文案有三个后果：
/// ①真正有用的状态码原因被淹没；②日志与 UI 里出现大段噪声；③模型/用户据此
/// 完全无法判断该换 Key、还是限流、还是服务端故障。
///
/// # 处理策略
/// - 识别出 HTML：剥离标签，仅保留 `<title>` 或首段可见文本，并标注「已省略」；
/// - JSON /plain text：折叠空白后按长度截断（超长附「…（已截断）」标记，不静默丢内容）；
/// - 空体：明确写「（响应体为空）」，避免错误文案以冒号结尾显得残缺。
pub fn summarize_http_body(body: &str) -> String {
    let head_probe = body
        .chars()
        .take(200)
        .collect::<String>()
        .to_ascii_lowercase();
    let looks_like_html = head_probe.contains("<!doctype html") || head_probe.contains("<html");

    if looks_like_html {
        let title = extract_html_title(body);
        return match title {
            Some(t) if !t.is_empty() => format!("<HTML 页面> 标题「{}」（正文已省略）", t),
            _ => "<HTML 页面>（正文已省略，非 JSON 错误信息）".to_string(),
        };
    }

    let collapsed: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return "（响应体为空）".to_string();
    }
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(SHOWN_BODY_LEN).collect();
    if chars.next().is_some() {
        format!("{}…（已截断）", head)
    } else {
        head
    }
}

/// 从 HTML 里提取 `<title>`（只做极小范围的文本匹配，不引入 HTML 解析依赖）
fn extract_html_title(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let gt = body[start..].find('>')? + start + 1;
    let end = lower[gt..].find("</title")? + gt;
    let title = body[gt..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(title.chars().take(120).collect())
}

/// 按状态码给出中文处置建议（v1.0.457）
///
/// 会话实证：403 的处置与「限流」「服务端故障」「Key 错误」完全不同，
/// 但旧文案只给 `HTTP 403: <body>`，用户拿到的是一串 HTML，无法行动。
pub fn http_status_hint(status: u16) -> &'static str {
    match status {
        401 => "未授权：API Key 缺失或无效，请检查 Provider 配置中的密钥",
        403 => "被拒绝：Key 无权限 / 账户未开通该模型 / 风控拦截，请确认账户与模型权限",
        404 => "接口或模型不存在：请检查 Endpoint 与模型名是否匹配当前服务商",
        408 | 504 => "网关超时：上游响应过慢，可稍后重试",
        429 => "触发限流：请降低请求频率或稍后重试",
        400 => "请求被服务端判定非法：常见为参数/模型名与服务商不匹配",
        402 => "账户余额或额度不足：请充值或调整计费方式",
        500..=599 => "服务端错误：服务商侧故障，重试或稍后再试",
        _ => "",
    }
}

impl ModelError {
    /// 判断该错误是否为可重试的瞬时错误（对标 MiMo-Code `isRetryableTransientError`）
    ///
    /// 可重试：网络错误、超时、速率限制、5xx 服务器错误、流中断
    /// 不可重试：认证失败、API Key 缺失、功能不支持、上下文溢出、解析错误
    pub fn is_retryable(&self) -> bool {
        match self {
            ModelError::TimeoutError(_) => true,
            ModelError::RateLimitError(_) => true,
            ModelError::RequestError(_) => true,
            ModelError::HttpError(_) => true,
            ModelError::StreamError(_) => true,
            // API 错误需要检查状态码
            ModelError::ApiError(msg) => {
                // 检查是否包含可重试的 HTTP 状态码 (429/500/502/503/504/529)
                let lower = msg.to_lowercase();
                lower.contains("429")
                    || lower.contains("500")
                    || lower.contains("502")
                    || lower.contains("503")
                    || lower.contains("504")
                    || lower.contains("529")
                    || lower.contains("rate limit")
                    || lower.contains("overloaded")
                    || lower.contains("too many requests")
                    || lower.contains("service unavailable")
                    || lower.contains("bad gateway")
                    || lower.contains("internal server error")
                    || lower.contains("gateway timeout")
            }
            // 不可重试的错误
            ModelError::MissingApiKey(_) => false,
            ModelError::AuthenticationError(_) => false,
            ModelError::UnsupportedFeature(_) => false,
            ModelError::ContextOverflow(_) => false,
            ModelError::ParseError(_) => false,
            ModelError::JsonError(_) => false,
            ModelError::AllModelsFailed => false,
            ModelError::Cancelled => false,
        }
    }
}

/// 模型层的 Result 类型别名
pub type ModelResult<T> = Result<T, ModelError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retryable_errors() {
        // 可重试的瞬时错误
        assert!(ModelError::TimeoutError("请求超时".into()).is_retryable());
        assert!(ModelError::RateLimitError("速率限制".into()).is_retryable());
        assert!(ModelError::RequestError("connection reset".into()).is_retryable());
        assert!(ModelError::StreamError("stream interrupted".into()).is_retryable());
        assert!(ModelError::ApiError("HTTP 429: Too Many Requests".into()).is_retryable());
        assert!(ModelError::ApiError("HTTP 503: Service Unavailable".into()).is_retryable());
        assert!(ModelError::ApiError("rate limit exceeded".into()).is_retryable());
        assert!(ModelError::ApiError("Provider is overloaded".into()).is_retryable());
    }

    #[test]
    fn test_non_retryable_errors() {
        // 不可重试的永久错误
        assert!(!ModelError::MissingApiKey("openai".into()).is_retryable());
        assert!(!ModelError::AuthenticationError("无效的 API Key".into()).is_retryable());
        assert!(!ModelError::UnsupportedFeature("不支持的功能".into()).is_retryable());
        assert!(!ModelError::ContextOverflow("上下文过长".into()).is_retryable());
        assert!(!ModelError::ParseError("JSON 解析失败".into()).is_retryable());
        assert!(!ModelError::AllModelsFailed.is_retryable());
        // 400 客户端错误不含可重试状态码
        assert!(!ModelError::ApiError("HTTP 400: Bad Request".into()).is_retryable());
        assert!(!ModelError::ApiError("HTTP 404: Not Found".into()).is_retryable());
    }

    // =========================================================================
    // v1.0.457：HTTP 错误体摘要（会话实证：403 曾把整页 HTML 塞进错误文案）
    // =========================================================================

    #[test]
    fn summarize_body_collapses_html_into_title() {
        let html = "<!DOCTYPE html>\n<html lang=\"en-US\">\n<head>\n<title>Attention Required! | Cloudflare</title>\n</head>\n<body>\n<p>some very long page body</p>\n</body>\n</html>";
        let s = summarize_http_body(html);
        assert!(s.contains("Attention Required!"), "应提取 HTML 标题: {}", s);
        assert!(
            !s.contains("<p>") && !s.contains("<body>"),
            "HTML 标签必须被剥离，不得进入用户可见文案: {}",
            s
        );
        assert!(
            !s.contains("some very long page body"),
            "正文必须被省略: {}",
            s
        );
    }

    #[test]
    fn summarize_body_truncates_plain_text_with_marker() {
        let long = "错误信息".repeat(500);
        let s = summarize_http_body(&long);
        assert!(
            s.chars().count() <= SHOWN_BODY_LEN + 16,
            "必须截断: len={}",
            s.chars().count()
        );
        assert!(
            s.contains("已截断"),
            "截断必须显式标记，不得静默丢弃: {}",
            s
        );
    }

    #[test]
    fn summarize_body_handles_empty_and_json() {
        assert_eq!(summarize_http_body(""), "（响应体为空）");
        // JSON 错误体保留（它是真正有用的诊断信息）
        assert!(summarize_http_body("{\"error\":\"bad api key\"}").contains("bad api key"));
    }

    #[test]
    fn http_hints_cover_actionable_statuses() {
        // 会话实证那次是 403 —— 必须给出可行动的建议，而不是一串 HTML
        let h403 = http_status_hint(403);
        assert!(
            h403.contains("权限") || h403.contains("Key"),
            "403 提示需指明权限: {}",
            h403
        );
        assert!(!http_status_hint(401).is_empty());
        assert!(!http_status_hint(429).is_empty());
        assert!(!http_status_hint(500).is_empty());
        assert!(!http_status_hint(502).is_empty());
    }

    /// §9.31：source 链下探——连接类错误的最深层原因必须进文案
    #[test]
    fn error_chain_formatting_appends_deepest_cause() {
        use std::error::Error as _;
        use std::fmt;

        #[derive(Debug)]
        struct Leaf(String);
        impl fmt::Display for Leaf {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
        impl std::error::Error for Leaf {}

        #[derive(Debug)]
        struct Mid(Box<Leaf>);
        impl fmt::Display for Mid {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "error sending request for url (https://api.example.com)")
            }
        }
        impl std::error::Error for Mid {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&*self.0)
            }
        }

        // 顶层说什么都没说，链底才是可诊断信息
        let e = Mid(Box::new(Leaf("connect ECONNREFUSED 127.0.0.1:8080".into())));
        let out = format_error_chain(&e);
        assert!(
            out.contains("ECONNREFUSED 127.0.0.1:8080"),
            "链底原因应拼进文案: {out}"
        );
        assert!(
            out.starts_with("error sending request"),
            "顶层文案在前: {out}"
        );
        assert!(e.source().is_some());

        // 无更深层原因时不重复拼
        let bare = Leaf("只是一条错误".into());
        assert_eq!(format_error_chain(&bare), "只是一条错误");
        // 链底与顶层同文也不重复
        #[derive(Debug)]
        struct SelfSame;
        impl fmt::Display for SelfSame {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "same text")
            }
        }
        impl std::error::Error for SelfSame {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                None
            }
        }
        assert_eq!(format_error_chain(&SelfSame), "same text");
    }
}
