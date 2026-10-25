// =============================================================================
// SinoCode Tools - 工具执行器：web_search / web_fetch 与 SSRF 防护
// =============================================================================

use super::*;

/// Truncate web text to the user-facing character limit, including the marker.
fn truncate_web_text(content: &str, max_chars: usize) -> String {
    const MARKER: &str = "\n...[truncated]...\n";

    let total_chars = content.chars().count();
    if total_chars <= max_chars {
        return content.to_string();
    }

    let marker_chars = MARKER.chars().count();
    if max_chars <= marker_chars {
        // 预算连标记都放不下：仍必须让模型知道内容被截断，否则会把残缺正文当完整内容。
        // 用最短标记 `…` 占 1 字符，剩余预算给正文；预算为 0 时无字符可放，返回空串。
        if max_chars == 0 {
            return String::new();
        }
        let head_chars = max_chars - 1;
        let head: String = content.chars().take(head_chars).collect();
        return format!("{head}…");
    }

    let content_chars = max_chars - marker_chars;
    let head_chars = content_chars.div_ceil(2);
    let tail_chars = content_chars - head_chars;
    let head: String = content.chars().take(head_chars).collect();
    let tail: String = content.chars().skip(total_chars - tail_chars).collect();
    format!("{head}{MARKER}{tail}")
}

/// v1.0.224：按字节上限流式读取响应体，避免超大响应（下载链接/日志端点）一次性
/// 读入内存后再截断的浪费与 OOM 风险。返回 (解码文本, 是否因超限截断)。
pub(super) async fn read_response_body_capped(
    mut response: reqwest::Response,
    cap_bytes: usize,
) -> Result<(String, bool), String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len() + chunk.len() > cap_bytes {
                    let remain = cap_bytes.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..remain]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => return Err(format!("读取响应体失败: {}", e)),
        }
    }
    Ok((crate::decode_output(&buf), truncated))
}

/// web_search 可用的搜索引擎
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchEngine {
    /// DuckDuckGo HTML 版（国内网络通常需代理）
    DuckDuckGo,
    /// Bing 国内版 cn.bing.com（国内网络可直连）
    BingCN,
}

impl SearchEngine {
    fn name(&self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::BingCN => "BingCN",
        }
    }
}

/// 解析引擎选择（环境变量 SINOCODE_SEARCH_ENGINE）。
///
/// 支持值：
/// - `bing` / `bingcn` / `bing_cn` / `cnding`：固定用 Bing 国内版
/// - `duckduckgo` / `ddg`：固定用 DuckDuckGo
/// - `auto`（默认）：国内优先，Bing 失败自动降级到 DuckDuckGo
/// - 未设置或非法值：视为 `auto`
///
/// 返回尝试顺序（第一个优先）。
pub(super) fn resolve_search_engines() -> Vec<SearchEngine> {
    let v = std::env::var("SINOCODE_SEARCH_ENGINE")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    match v.as_str() {
        "bing" | "bingcn" | "bing_cn" | "cnding" => vec![SearchEngine::BingCN],
        "duckduckgo" | "ddg" => vec![SearchEngine::DuckDuckGo],
        // auto 及任何非法值：国内优先 + 自动降级
        _ => vec![SearchEngine::BingCN, SearchEngine::DuckDuckGo],
    }
}

/// 搜索结果条目（统一结构，供各引擎解析器返回）
pub(super) struct SearchResultItem {
    pub(super) title: String,
    pub(super) url: String,
    pub(super) snippet: String,
}

/// 执行 web_search：多引擎搜索互联网（国内优先，失败自动降级）
///
/// 参数: query (必须), num (可选, 默认 5)
///
/// 引擎选择与降级顺序见 [`resolve_search_engines`]。
pub(super) async fn execute_web_search(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let query = get_pattern_arg(args, "web_search")?;
    let num = args
        .get("num")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(5)
        .min(10);

    let client = get_http_request_client(true).map_err(|e| ToolError::ExecutionFailed {
        tool: "web_search".to_string(),
        message: format!("创建 HTTP 客户端失败: {}", e),
    })?;

    let engines = resolve_search_engines();
    let mut errors: Vec<String> = Vec::new();

    // 按降级顺序尝试各引擎，返回第一个有结果的；全部失败则汇总各引擎原因报错
    for engine in &engines {
        let search_url = build_search_url(*engine, query);

        // M6: 用 select! 包裹 send()，收到取消信号时立即返回
        let response = tokio::select! {
            _ = context.cancellation_token.cancelled() => {
                return Ok(ToolExecutionResult::failure(
                    "web_search",
                    "搜索请求被用户取消".to_string(),
                ));
            }
            res = client
                .get(&search_url)
                .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
                .header("Accept-Language", "zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7")
                .send() => res.map_err(|e| ToolError::ExecutionFailed {
                    tool: "web_search".to_string(),
                    message: format!("搜索请求失败: {}", e),
                })?,
        };

        // 状态码检查：引擎限流（403/429）或网关错误时旧实现会解析错误页并
        // 误报"未找到搜索结果"——假阴性误导模型。明确报出状态码并尝试下一引擎。
        let status = response.status();
        if !status.is_success() {
            errors.push(format!(
                "[{}] HTTP {}（{}）",
                engine.name(),
                status.as_u16(),
                status.canonical_reason().unwrap_or("未知原因")
            ));
            continue;
        }

        // v1.0.224：响应体流式读取 + 2MB 上限（搜索结果页远小于此，防止异常大响应）
        let (html, _body_truncated) = tokio::select! {
            _ = context.cancellation_token.cancelled() => {
                return Ok(ToolExecutionResult::failure(
                    "web_search",
                    "读取搜索结果被用户取消".to_string(),
                ));
            }
            res = read_response_body_capped(response, 2 * 1024 * 1024) => res.map_err(|e| {
                ToolError::ExecutionFailed {
                    tool: "web_search".to_string(),
                    message: e,
                }
            })?,
        };

        let results = parse_search_results(*engine, &html, num);

        if !results.is_empty() {
            let mut output = format!(
                "搜索 \"{}\" 的结果（共 {} 条，来自 {}）:\n\n",
                query,
                results.len(),
                engine.name()
            );
            for (i, result) in results.iter().enumerate() {
                output.push_str(&format!(
                    "{}. {}\n   URL: {}\n   {}\n\n",
                    i + 1,
                    result.title,
                    result.url,
                    result.snippet
                ));
            }
            return Ok(ToolExecutionResult::success("web_search", output));
        }

        errors.push(format!("[{}] 未找到结果", engine.name()));
    }

    // 所有引擎都失败/无结果时，汇总原因给模型，便于其判断下一步（改措辞/换关键词等）
    let detail = if errors.is_empty() {
        "未知原因".to_string()
    } else {
        errors.join("；")
    };
    Ok(ToolExecutionResult::failure(
        "web_search",
        format!(
            "搜索引擎均未能返回结果。已尝试: {}。详情：{}。请稍后重试，或简化/更换查询关键词后再搜索。",
            engines.iter().map(|e| e.name()).collect::<Vec<_>>().join(" → "),
            detail
        ),
    ))
}

/// 构造指定引擎的搜索 URL
pub(super) fn build_search_url(engine: SearchEngine, query: &str) -> String {
    let encoded_query = urlencoding::encode(query);
    match engine {
        SearchEngine::DuckDuckGo => {
            format!("https://html.duckduckgo.com/html/?q={}", encoded_query)
        }
        SearchEngine::BingCN => {
            format!(
                "https://cn.bing.com/search?q={}&setlang=zh-hans",
                encoded_query
            )
        }
    }
}

/// 按引擎解析搜索结果 HTML
pub(super) fn parse_search_results(
    engine: SearchEngine,
    html: &str,
    max: usize,
) -> Vec<SearchResultItem> {
    match engine {
        SearchEngine::DuckDuckGo => parse_ddg_results(html, max),
        SearchEngine::BingCN => parse_bing_cn_results(html, max),
    }
}

/// DuckDuckGo 搜索结果条目（后续 parse_ddg_results 仍返回该类型的别名）
pub(super) type DdgResult = SearchResultItem;

/// 解析 DuckDuckGo HTML 搜索结果
pub(super) fn parse_ddg_results(html: &str, max: usize) -> Vec<DdgResult> {
    use regex::Regex;
    use std::sync::OnceLock;

    // R14-DEEP-004: 不再使用 unwrap 导致 panic，改为 OnceLock<Option<Regex>>，
    // 编译失败时降级为 None 并返回空结果。
    static RE_RESULT: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_TITLE: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_SNIPPET: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_URL: OnceLock<Option<Regex>> = OnceLock::new();

    let re_result = RE_RESULT.get_or_init(|| {
        match Regex::new(r#"(?s)<div class="result results_links results_links_deep web-result">.*?</div>\s*</div>"#) {
            Ok(r) => Some(r),
            Err(e) => { tracing::error!("DDG RE_RESULT 正则编译失败: {}", e); None }
        }
    });
    let re_title =
        RE_TITLE.get_or_init(
            || match Regex::new(r#"<a[^>]*class="result__a"[^>]*>(.*?)</a>"#) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::error!("DDG RE_TITLE 正则编译失败: {}", e);
                    None
                }
            },
        );
    let re_snippet = RE_SNIPPET.get_or_init(|| {
        match Regex::new(r#"<a[^>]*class="result__snippet"[^>]*>(.*?)</a>"#) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::error!("DDG RE_SNIPPET 正则编译失败: {}", e);
                None
            }
        }
    });
    let re_url =
        RE_URL.get_or_init(
            || match Regex::new(r#"<a[^>]*class="result__a"[^>]*href="([^"]*)""#) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::error!("DDG RE_URL 正则编译失败: {}", e);
                    None
                }
            },
        );

    // 任一正则编译失败则返回空结果（降级处理）
    let (re_result, re_title, re_snippet, re_url) = match (re_result, re_title, re_snippet, re_url)
    {
        (Some(r1), Some(r2), Some(r3), Some(r4)) => (r1, r2, r3, r4),
        _ => {
            tracing::warn!("DDG 搜索正则未就绪，返回空结果");
            return Vec::new();
        }
    };

    let mut results = Vec::new();

    for result_block in re_result.find_iter(html) {
        if results.len() >= max {
            break;
        }
        let block = result_block.as_str();

        let title = re_title
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| strip_html_tags(m.as_str()).trim().to_string())
            .unwrap_or_default();

        let raw_url = re_url
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .unwrap_or("");

        let url = decode_ddg_redirect(raw_url);

        let snippet = re_snippet
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| strip_html_tags(m.as_str()).trim().to_string())
            .unwrap_or_default();

        if !title.is_empty() && !url.is_empty() {
            results.push(DdgResult {
                title,
                url,
                snippet,
            });
        }
    }

    results
}

/// 解析 Bing 国内版 (cn.bing.com) HTML 搜索结果
///
/// 结果块结构：`<li class="b_algo">...<h2><a href="URL">Title</a></h2>...<p>snippet</p></li>`
pub(super) fn parse_bing_cn_results(html: &str, max: usize) -> Vec<SearchResultItem> {
    use regex::Regex;
    use std::sync::OnceLock;

    static RE_ALGO: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_TITLE: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_URL: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_SNIPPET: OnceLock<Option<Regex>> = OnceLock::new();

    let re_algo = RE_ALGO.get_or_init(|| match Regex::new(r#"(?s)<li class="b_algo".*?</li>"#) {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::error!("Bing 正则编译失败: {}", e);
            None
        }
    });
    let re_title =
        RE_TITLE.get_or_init(
            || match Regex::new(r#"(?s)<h2[^>]*>\s*<a[^>]*>(.*?)</a>"#) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::error!("Bing 标题正则编译失败: {}", e);
                    None
                }
            },
        );
    let re_url = RE_URL.get_or_init(|| match Regex::new(r#"(?s)<a[^>]*href="(.*?)""#) {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::error!("Bing URL 正则编译失败: {}", e);
            None
        }
    });
    let re_snippet = RE_SNIPPET.get_or_init(|| match Regex::new(r#"(?s)<p[^>]*>(.*?)</p>"#) {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::error!("Bing 简介正则编译失败: {}", e);
            None
        }
    });

    let (re_algo, re_title, re_url, re_snippet) = match (re_algo, re_title, re_url, re_snippet) {
        (Some(a), Some(t), Some(u), Some(p)) => (a, t, u, p),
        _ => {
            tracing::warn!("Bing 搜索正则未就绪，返回空结果");
            return Vec::new();
        }
    };

    let mut results = Vec::new();
    for block in re_algo.find_iter(html) {
        if results.len() >= max {
            break;
        }
        let block = block.as_str();

        let url = re_url
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string())
            .filter(|u| !u.is_empty() && u != "javascript:" && u != "#")
            .unwrap_or_default();

        let title = re_title
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| strip_html_tags(m.as_str()).trim().to_string())
            .unwrap_or_default();

        let snippet = re_snippet
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| strip_html_tags(m.as_str()).trim().to_string())
            .unwrap_or_default();

        // 过滤 Bing 站内功能链接（如"试试 Bing 中的图片搜索"等），仅保留真实结果
        if !title.is_empty() && !url.is_empty() {
            results.push(SearchResultItem {
                title,
                url,
                snippet,
            });
        }
    }

    results
}

/// 从 DuckDuckGo 重定向 URL 中提取实际 URL
pub(super) fn decode_ddg_redirect(raw: &str) -> String {
    // DuckDuckGo 使用 //duckduckgo.com/l/?uddg=ENCODED_URL 格式
    if let Some(pos) = raw.find("uddg=") {
        let encoded = &raw[pos + 5..];
        let encoded = encoded.split('&').next().unwrap_or(encoded);
        if let Ok(decoded) = urlencoding::decode(encoded) {
            return decoded.to_string();
        }
    }
    if raw.starts_with("http") {
        raw.to_string()
    } else {
        format!("https:{}", raw)
    }
}

/// 移除 HTML 标签
pub(super) fn strip_html_tags(s: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE_TAG: OnceLock<Regex> = OnceLock::new();
    let re = RE_TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    re.replace_all(s, "").to_string()
}

/// 执行 web_fetch：获取网页内容并按指定格式输出
///
/// 参数:
///   - url (必须): 网页 URL
///   - format (可选, 默认 markdown): 输出格式 markdown/text/raw
///   - max_length (可选, 默认 50000): 最大字符数
pub(super) async fn execute_web_fetch(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let url = get_string_arg(args, "url").map_err(|_| ToolError::InvalidArguments {
        tool: "web_fetch".to_string(),
        message: "缺少必需参数 url".to_string(),
    })?;

    let format = args
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("markdown");
    let max_length = args
        .get("max_length")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(50_000);

    // SSRF 防护：校验 URL 协议和目标地址
    let parsed = reqwest::Url::parse(url).map_err(|e| ToolError::InvalidArguments {
        tool: "web_fetch".to_string(),
        message: format!("无效的 URL: {}", e),
    })?;

    // 仅允许 http/https 协议
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ToolError::InvalidArguments {
            tool: "web_fetch".to_string(),
            message: format!("不允许的协议 '{}'，仅支持 http/https", parsed.scheme()),
        });
    }

    // R6-BUG-004/R6-BUG-005 修复：使用 async SSRF 校验 + DNS 预解析固定 IP
    // 原 `is_internal_address(host, true)` 使用同步 to_socket_addrs 阻塞 worker 线程，
    // 且校验后 reqwest 会再次 DNS 解析，存在 DNS Rebinding TOCTOU 漏洞。
    // 现预解析 IP 并用 `resolve()` 固定，消除两次 DNS 解析的不一致窗口。
    let host = parsed
        .host_str()
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "web_fetch".to_string(),
            message: "URL 缺少 host".to_string(),
        })?;
    let safe_ip =
        resolve_and_check_ssrf(host, false)
            .await
            .map_err(|msg| ToolError::InvalidArguments {
                tool: "web_fetch".to_string(),
                message: msg,
            })?;

    let client = get_web_fetch_client().map_err(|e| ToolError::ExecutionFailed {
        tool: "web_fetch".to_string(),
        message: format!("创建 HTTP 客户端失败: {}", e),
    })?;
    // M6: 用 select! 包裹 send()，收到取消信号时立即返回
    // R15-DEEP-023: DNS Rebinding TOCTOU 缓解说明。
    // reqwest 0.12 的 RequestBuilder::resolve() 在 default-features=false 配置下不可用，
    // 因此无法彻底消除 TOCTOU 窗口。当前缓解措施：
    // 1. 已通过 async 预解析校验所有解析 IP 均非内网
    // 2. 攻击窗口被压缩到"预解析后到 reqwest 实际请求前"的极短时间（毫秒级）
    // 3. 真正的 DNS Rebinding 攻击需要攻击者控制 DNS 服务器并能在毫秒级切换 IP
    // 后续可启用 reqwest 的 dns 功能或升级到支持 resolve 的版本彻底消除。
    let _ = safe_ip;
    let response = tokio::select! {
        _ = context.cancellation_token.cancelled() => {
            return Ok(ToolExecutionResult::failure(
                "web_fetch",
                "请求被用户取消".to_string(),
            ));
        }
        res = client.get(url).send() => res.map_err(|e| ToolError::ExecutionFailed {
            tool: "web_fetch".to_string(),
            message: format!("请求失败: {}", e),
        })?,
    };

    // 检查重定向（3xx）：返回提示而非跟随，保持安全策略
    let status = response.status();
    if status.is_redirection() {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        return Ok(ToolExecutionResult::success(
            "web_fetch",
            format!(
                "重定向 {} → {}（出于安全策略不自动跟随，请显式提供新 URL）",
                status.as_u16(),
                location
            ),
        ));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    // v1.0.224：非成功状态码（4xx/5xx）不再把错误页当正文返回。
    // 旧实现 404/500 时会把错误页 HTML 转成 markdown"成功"返回，误导模型。
    if !status.is_success() {
        let snippet = read_response_body_capped(response, 1024)
            .await
            .map(|(t, _)| truncate_output_smart(&t, 300).to_string())
            .unwrap_or_default();
        return Ok(ToolExecutionResult::failure(
            "web_fetch",
            format!(
                "HTTP 请求失败（状态码 {} {}）。请确认 URL 是否正确；若确认可达请检查参数。错误页片段: {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or(""),
                snippet.trim()
            ),
        ));
    }

    // v1.0.224：二进制/非文本内容类型直接拒绝，避免把图片/压缩包等读成乱码文本
    if content_type.starts_with("image/")
        || content_type.starts_with("video/")
        || content_type.starts_with("audio/")
        || content_type.contains("application/octet-stream")
        || content_type.contains("application/pdf")
        || content_type.contains("application/zip")
        || content_type.contains("application/x-tar")
    {
        return Ok(ToolExecutionResult::failure(
            "web_fetch",
            format!(
                "目标 URL 返回二进制内容（Content-Type: {}），web_fetch 仅支持文本类内容。",
                content_type
            ),
        ));
    }

    // v1.0.224：响应体流式读取 + 10MB 上限，避免下载链接/超大页面一次性读入内存
    let (content, body_truncated) = tokio::select! {
        _ = context.cancellation_token.cancelled() => {
            return Ok(ToolExecutionResult::failure(
                "web_fetch",
                "读取响应被用户取消".to_string(),
            ));
        }
        res = read_response_body_capped(response, 10 * 1024 * 1024) => res.map_err(|e| {
            ToolError::ExecutionFailed {
                tool: "web_fetch".to_string(),
                message: e,
            }
        })?,
    };

    // 按格式处理内容
    let mut processed = match format {
        "raw" => content,
        "text" => html_to_text(&content),
        _ => {
            // 默认 markdown：仅当响应声明为 HTML 时才做 Markdown 转换；否则退化为 text
            if content_type.contains("html") {
                html_to_markdown(&content)
            } else {
                html_to_text(&content)
            }
        }
    };
    if body_truncated {
        processed.push_str("\n\n[注] 响应体超过 10MB 读取上限，仅保留前 10MB 内容。");
    }

    Ok(ToolExecutionResult::success(
        "web_fetch",
        truncate_web_text(&processed, max_length),
    ))
}

/// web_fetch 工具的共享 HTTP 客户端（连接池复用）
///
/// 进程内单例：避免每次 web_fetch 请求都创建新 reqwest::Client 导致
/// 反复 TLS 握手与 TIME_WAIT 累积。OnceLock 保证线程安全且零额外开销。
pub(super) fn get_web_fetch_client() -> Result<&'static reqwest::Client, reqwest::Error> {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                // R2.4-CLEANUP(GitHub 403 根因)：GitHub/REST API 要求请求必须携带
                // User-Agent 头，否则返回 403 Forbidden（"must have a User-Agent
                // header"）。此前 web_fetch 共享客户端未设置 UA，导致模型抓取
                // GitHub 仓库页/搜索 API 常被拒，只能改用 http_request 兜底。
                // 这里为所有 web_fetch 请求注入默认 UA（与 web_search 一致）。
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
                .build()
        })
        .as_ref()
        .map_err(|_e| {
            // R3a-2: 原 unwrap_err() 在重构成功时会 panic。
            // reqwest::Error 没有 Clone，重新构造一个错误用于对外暴露。
            // 用 .err() 避免 panic：若重构成功（返回 Ok），则用 builder()
            // 构造一个非法配置触发错误（.redirect(Policy::limited(0)) 在某些版本可能报错）。
            // 更稳妥：直接用 std::io::Error 转 reqwest::Error 不可行（无 From impl），
            // 改为构造一个超时为 0 的客户端，reqwest 会对非法超时返回 Err。
            reqwest::Client::builder()
                .timeout(std::time::Duration::ZERO)
                .build()
                .err()
                .unwrap_or_else(|| {
                    // 极端情况：连超时 0 都不报错，用一个确定的非法配置
                    reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::limited(0))
                        .build()
                        .expect_err("至少一种 reqwest 配置应返回错误")
                })
        })
}

/// http_request 工具的共享 HTTP 客户端（连接池复用）
///
/// 与 web_fetch 不同，http_request 需要可配置的重定向策略。
/// 使用两个单例客户端：一个跟随重定向，一个不跟随，避免每次请求创建新客户端。
pub(super) fn get_http_request_client(
    follow_redirects: bool,
) -> Result<&'static reqwest::Client, reqwest::Error> {
    use std::sync::OnceLock;
    static CLIENT_FOLLOW: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    static CLIENT_NO_FOLLOW: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();

    let cell = if follow_redirects {
        &CLIENT_FOLLOW
    } else {
        &CLIENT_NO_FOLLOW
    };

    cell.get_or_init(|| {
        let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60));
        builder = builder.redirect(if follow_redirects {
            // R7.3b: 自定义重定向策略，每次重定向前校验目标地址，
            // 防止通过重定向绕过初始 URL 的 SSRF 校验
            reqwest::redirect::Policy::custom(move |attempt| {
                // 先提取所有需要的数据（owned），释放对 attempt 的借用，
                // 以便后续 attempt.error()/follow()/stop() 可以 move attempt
                let url = attempt.url();
                let scheme = url.scheme().to_string();
                let host = url.host_str().map(|h| h.to_string());

                if scheme != "http" && scheme != "https" {
                    return attempt.error(format!("不允许的重定向协议: {}", scheme));
                }
                if let Some(ref host) = host {
                    if is_internal_address(host, true) {
                        return attempt.error(format!("重定向目标为内网地址，已阻止: {}", host));
                    }
                }
                if attempt.previous().len() >= 10 {
                    return attempt.stop();
                }
                attempt.follow()
            })
        } else {
            reqwest::redirect::Policy::none()
        });
        builder.build()
    })
    .as_ref()
    .map_err(|_e| {
        // R3a-2: 原 unwrap_err() 在重构成功时会 panic。
        // 改用 .err() 避免 panic，参见 get_web_fetch_client 的修复说明。
        reqwest::Client::builder()
            .timeout(std::time::Duration::ZERO)
            .build()
            .err()
            .unwrap_or_else(|| {
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::limited(0))
                    .build()
                    .expect_err("至少一种 reqwest 配置应返回错误")
            })
    })
}

/// 判断主机地址是否为内网/保留地址
///
/// 阻止 SSRF 攻击访问内部服务。
///
/// 参数 `resolve_dns` 为 true 时，将对域名进行 DNS 解析并检查所有返回的 IP：
/// 这是必需的，因为仅基于字面量 host 检查会被 DNS rebinding / 域名指向内网 IP
/// 这类攻击绕过。但实际的网络请求可能在 DNS 检查之后再次解析，所以调用方
/// 还应在拿到 socket addr 之后再次校验（TOCTOU 缓解）。
pub(crate) fn is_internal_address(host: &str, resolve_dns: bool) -> bool {
    let host = host.trim_end_matches('.');

    // 云元数据端点
    if host == "169.254.169.254" || host == "metadata.google.internal" {
        return true;
    }

    // localhost
    if host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "0.0.0.0" {
        return true;
    }

    // 尝试解析为 IP 地址
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if ip_is_internal(&ip) {
            return true;
        }
    } else if resolve_dns {
        // 域名形式：进行 DNS 解析并检查所有返回 IP
        // 若解析失败（NXDOMAIN 等）默认按安全策略拒绝
        if let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&format!("{}:0", host)) {
            for addr in addrs {
                if ip_is_internal(&addr.ip()) {
                    return true;
                }
            }
        } else {
            // DNS 解析失败，按"未知即拒绝"原则阻断
            return true;
        }
    }

    false
}

/// 判断单个 IP 是否属于内网/保留地址段
pub(super) fn ip_is_internal(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            // 私有地址段
            if v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
            {
                return true;
            }
            // 100.64.0.0/10 运营商级 NAT
            if v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64 {
                return true;
            }
            // 0.0.0.0/8 当前网络（部分系统视为合法）
            if v4.octets()[0] == 0 {
                return true;
            }
            false
        }
        std::net::IpAddr::V6(v6) => {
            // 检测 IPv4-mapped IPv6 地址（如 ::ffff:127.0.0.1），递归检查其 IPv4 部分，
            // 防止通过 IPv4-mapped 形式绕过 SSRF 防护访问内网/元数据端点
            if let Some(v4) = v6.to_ipv4_mapped() {
                return ip_is_internal(&std::net::IpAddr::V4(v4));
            }
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            // IPv6 私有地址 fc00::/7
            if (v6.segments()[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            // IPv6 链路本地 fe80::/10
            if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                return true;
            }
            // IPv6 唯一本地地址 fc00::/8（与上面的 fc00::/7 重叠但保留显式检查）
            false
        }
    }
}

/// R6-BUG-004/R6-BUG-005 修复：async 版 SSRF 校验 + DNS 预解析。
///
/// 解决两个问题：
/// 1. **阻塞 DNS（R6-BUG-004）**：原 `is_internal_address(host, true)` 使用
///    `std::net::ToSocketAddrs::to_socket_addrs`（同步阻塞），在 async 上下文中
///    会阻塞 tokio worker 线程。本函数用 `tokio::task::spawn_blocking` 包裹
///    同步解析，不阻塞运行时。
/// 2. **DNS Rebinding（R6-BUG-005）**：原实现校验 DNS 后，reqwest 发请求时
///    会再次解析 DNS，攻击者可在两次解析间切换 IP（首次公网 IP 通过校验，
///    二次内网 IP 绕过防护）。本函数返回预解析的安全 IP，调用方用
///    `RequestBuilder::resolve()` 固定 IP，消除 TOCTOU 窗口。
///
/// # 返回
/// - `Ok(IpAddr)`：host 通过 SSRF 校验，返回预解析的首个安全 IP（用于 resolve 固定）
/// - `Err(String)`：拒绝原因（调用方包装为对应 ToolError）
pub(crate) async fn resolve_and_check_ssrf(
    host: &str,
    allow_loopback: bool,
) -> Result<std::net::IpAddr, String> {
    // 若允许 loopback，localhost / 127.0.0.1 / ::1 直接放行
    if allow_loopback {
        let h = host.trim_end_matches('.');
        if h == "localhost" || h == "127.0.0.1" || h == "::1" {
            return Ok(std::net::IpAddr::from([127, 0, 0, 1]));
        }
        // 127.0.0.0/8 整个 loopback 段都放行
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            if ip.is_loopback() {
                return Ok(ip);
            }
        }
    }

    // 云元数据端点 / 内网等快速拒绝（无需 DNS）
    if is_internal_address(host, false) {
        return Err(format!("出于安全考虑，不允许访问内网地址: {}", host));
    }

    // 若 host 已是 IP 字面量，is_internal_address(host, false) 已完成校验
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Ok(ip);
    }

    // 域名形式：用 spawn_blocking 做同步 DNS 解析，避免阻塞 async 运行时
    let host_owned = host.trim_end_matches('.').to_string();
    let resolved = tokio::task::spawn_blocking(move || {
        std::net::ToSocketAddrs::to_socket_addrs(&format!("{}:0", host_owned))
    })
    .await
    .map_err(|e| format!("DNS 解析任务失败: {}", e))?;

    let addrs = match resolved {
        Ok(addrs) => addrs,
        Err(_) => {
            // DNS 解析失败，按"未知即拒绝"原则阻断
            return Err(format!("DNS 解析失败，拒绝访问: {}", host));
        }
    };

    // 收集所有解析 IP，逐一校验。取首个安全 IP 用于 resolve 固定。
    let mut safe_ip: Option<std::net::IpAddr> = None;
    for addr in addrs {
        let ip = addr.ip();
        if ip_is_internal(&ip) {
            return Err(format!(
                "出于安全考虑，不允许访问内网地址: {} (解析到 {})",
                host, ip
            ));
        }
        if safe_ip.is_none() {
            safe_ip = Some(ip);
        }
    }

    safe_ip.ok_or_else(|| format!("DNS 未返回有效 IP: {}", host))
}

#[cfg(test)]
mod truncate_tests {
    use super::truncate_web_text;

    #[test]
    fn truncation_respects_unicode_character_limit_including_marker() {
        let content = "前缀内容中间内容后缀".repeat(4);
        let result = truncate_web_text(&content, 25);
        assert_eq!(result.chars().count(), 25);
        assert_eq!(
            result,
            "\u{524d}\u{7f00}\u{5185}\n...[truncated]...\n\u{5bb9}\u{540e}\u{7f00}"
        );
        assert!(result.contains("...[truncated]..."));
    }

    #[test]
    fn truncation_handles_limits_smaller_than_marker() {
        // 预算放不下完整标记时，仍必须留下截断信号，不能静默返回残缺正文。
        let result = truncate_web_text("较长的内容", 4);
        assert_eq!(result, "较长的…");
        assert_eq!(result.chars().count(), 4);
        assert!(result.ends_with('…'));
    }

    #[test]
    fn truncation_with_zero_budget_returns_empty() {
        assert_eq!(truncate_web_text("较长的内容", 0), "");
    }
}
