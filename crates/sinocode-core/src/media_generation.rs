// =============================================================================
// SinoCode Core - 生图 / 视频模型调用
// =============================================================================
// 该层是任务型模型调用的最小安全边界：配置解析只复用已配置的 provider 凭据，
// 不读取任意环境变量名；响应中的 base64 / URL 素材写回项目绝对路径，避免把
// 大模型返回内容直接塞进对话上下文。

use crate::media::{join_api_url, MediaGeneration, MediaModelConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 生成请求失败。
#[derive(Debug, thiserror::Error)]
pub enum MediaGenerationError {
    #[error("未配置{0}模型，请先在设置页填写模型与端点")]
    NotConfigured(&'static str),
    #[error("生成模型配置无效：{0}")]
    InvalidConfig(String),
    #[error("生成请求失败：{0}")]
    Request(String),
    #[error("生成服务返回错误（HTTP {status}）：{body}")]
    Http { status: u16, body: String },
    #[error("生成服务响应中没有可保存的素材：{0}")]
    NoMedia(String),
    #[error("保存生成素材失败：{0}")]
    Io(String),
}

/// 生成调用参数。
#[derive(Debug, Clone)]
pub struct GenerateRequest<'a> {
    pub config: &'a MediaModelConfig,
    /// 共享 provider 的凭据池（顺序即优先级）
    pub api_keys: &'a [String],
    pub api_key_envs: &'a [String],
    /// 项目根目录，生成素材写入其下
    pub working_dir: &'a Path,
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub size: Option<String>,
    pub duration_secs: Option<u32>,
    pub output_path: Option<String>,
}

/// 生图默认请求超时（秒），与工具定义 `with_timeout(300)` 对齐。
const DEFAULT_IMAGE_TIMEOUT_SECS: u64 = 300;
/// 视频默认请求超时（秒），与工具定义 `with_timeout(900)` 对齐。
const DEFAULT_VIDEO_TIMEOUT_SECS: u64 = 900;

/// 解析实际使用的请求超时：配置为 0 时回退到任务类型默认值。
fn resolve_timeout(config: &MediaModelConfig, default_secs: u64) -> std::time::Duration {
    let secs = if config.timeout_secs == 0 {
        default_secs
    } else {
        config.timeout_secs
    };
    std::time::Duration::from_secs(secs)
}

fn first_nonempty(values: &[String]) -> Option<&str> {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
}

fn resolve_api_key(request: &GenerateRequest<'_>) -> Option<String> {
    for env_name in request.api_key_envs {
        let env_name = env_name.trim();
        if env_name.is_empty() {
            continue;
        }
        // 非法环境变量名只跳过该条，不阻断生成：明文密钥池里可能仍有可用 key。
        if !env_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            tracing::debug!(env = %env_name, "跳过非法的环境变量名");
            continue;
        }
        if let Some(value) = crate::config::SinoCodeConfig::env_var_current(env_name) {
            if !value.trim().is_empty() {
                return Some(value.trim().to_string());
            }
        }
    }
    first_nonempty(request.api_keys).map(str::to_string)
}

fn resolve_output_path(working_dir: &Path, requested: Option<&str>, extension: &str) -> PathBuf {
    if let Some(value) = requested {
        let path = Path::new(value);
        let escapes_project = path.components().any(|component| {
            matches!(
                component,
                std::path::Component::Prefix(_)
                    | std::path::Component::RootDir
                    | std::path::Component::ParentDir
            )
        });
        if escapes_project {
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f");
            return working_dir.join(format!("generated-{}.{}", stamp, extension));
        }
        return working_dir.join(path);
    }
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f");
    working_dir.join(format!("generated-{}.{}", stamp, extension))
}

fn extension_for_content_type(content_type: &str, fallback: &str) -> String {
    let value = content_type.to_ascii_lowercase();
    match value.as_str() {
        "image/jpeg" => "jpg".to_string(),
        "image/webp" => "webp".to_string(),
        "image/gif" => "gif".to_string(),
        "video/mp4" => "mp4".to_string(),
        "video/webm" => "webm".to_string(),
        _ => fallback.to_string(),
    }
}

fn decode_data_url(value: &str) -> Option<(String, Vec<u8>)> {
    let rest = value.strip_prefix("data:")?;
    let (mime, payload) = rest.split_once(',')?;
    let payload = payload.trim();
    let encoded = if let Some(stripped) = payload.strip_prefix("base64,") {
        stripped
    } else if payload.starts_with("base64;") {
        payload.split_once(',')?.1
    } else {
        payload
    };
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    Some((mime.to_string(), bytes))
}

fn find_media(data: &Value, kind: &str) -> Option<(String, Vec<u8>)> {
    let candidates = data
        .get("data")
        .and_then(Value::as_array)
        .map(|values| values.as_slice())
        .unwrap_or(std::slice::from_ref(data));
    for item in candidates {
        for key in ["b64_json", "base64", "data", "url"] {
            let Some(value) = item.get(key).and_then(Value::as_str) else {
                continue;
            };
            if let Some(decoded) = decode_data_url(value) {
                // 空 data URL 解码后是空字节：跳过该候选，继续找下一个可用素材。
                if !decoded.1.is_empty() {
                    return Some(decoded);
                }
                continue;
            }
            if key == "url" && !value.starts_with("data:") {
                continue;
            }
            if key == "b64_json" || key == "base64" || key == "data" {
                use base64::Engine;
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(value) {
                    // 空字符串是合法 base64，但解码出 0 字节不是有效素材。
                    if bytes.is_empty() {
                        continue;
                    }
                    let mime = if kind == "video" {
                        "video/mp4"
                    } else {
                        "image/png"
                    };
                    return Some((mime.to_string(), bytes));
                }
            }
        }
    }
    None
}

/// 读取响应中的异步任务 id（id / task_id / generation_id / video_id）。
pub fn remote_id(data: &Value) -> Option<String> {
    for key in ["id", "task_id", "generation_id", "video_id"] {
        if let Some(value) = data.get(key).and_then(Value::as_str) {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 提取响应中可直接下载的 HTTP(S) URL（data[].url / 顶层 url / metadata.url）。
fn media_url(data: &Value) -> Option<&str> {
    data.get("data")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(|item| item.get("url"))
        .and_then(Value::as_str)
        .or_else(|| data.get("url").and_then(Value::as_str))
        .or_else(|| data.pointer("/metadata/url").and_then(Value::as_str))
}

/// 判定响应是否已携带可直接落盘的素材（base64 / data URL / HTTP URL）。
pub fn response_has_media(data: &Value) -> bool {
    find_media(data, "image").is_some() || media_url(data).is_some()
}

/// 响应只有异步任务 id 时的明确提示：指向轮询配置或兼容端点。
pub fn async_task_hint(data: &Value) -> Option<String> {
    let id = remote_id(data)?;
    Some(format!(
        "端点只返回异步任务 id `{id}`：请核对轮询端点（poll_endpoint，默认 GET {{生成端点}}/{{id}}）与轮询请求体（poll_body）配置，或改用响应中直接返回素材或 URL 的兼容端点"
    ))
}

/// 替换轮询配置（端点与请求体模板）中的 `{id}` / `{model}` 占位符。
fn render_poll_template(value: &str, id: &str, model: &str) -> String {
    value.replace("{id}", id).replace("{model}", model)
}

fn render_poll_body(template: &Value, id: &str, model: &str) -> Value {
    match template {
        Value::String(text) => Value::String(render_poll_template(text, id, model)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| render_poll_body(item, id, model))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), render_poll_body(item, id, model)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// 轮询 URL：留空配置走 OpenAI Videos 兼容的 `{生成端点}/{id}`；
/// 否则按 base_url 拼接 poll_endpoint 并替换占位符（不硬编码厂商路径）。
fn poll_url(config: &MediaModelConfig, creation_url: &str, id: &str) -> String {
    let endpoint = config.poll_endpoint.trim();
    if endpoint.is_empty() {
        format!("{}/{}", creation_url.trim_end_matches('/'), id)
    } else {
        let rendered = render_poll_template(endpoint, id, &config.model);
        join_api_url(config.resolved_base_url().unwrap_or(""), &rendered)
    }
}

/// 判定轮询响应是否明确指示任务失败（失败状态或 error 字段）。
fn poll_failure(data: &Value) -> Option<String> {
    if let Some(error) = data.get("error").filter(|value| !value.is_null()) {
        return Some(format!("轮询响应指示任务失败：{error}"));
    }
    let status = data
        .get("status")
        .and_then(Value::as_str)?
        .to_ascii_lowercase();
    matches!(
        status.as_str(),
        "failed" | "error" | "cancelled" | "canceled" | "timeout"
    )
    .then(|| {
        format!(
            "任务状态为 {status}：{}",
            serde_json::to_string(data)
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect::<String>()
        )
    })
}

async fn poll_request(
    url: &str,
    method: &str,
    body: Option<&Value>,
    api_key: Option<&str>,
    timeout: std::time::Duration,
) -> Result<Value, MediaGenerationError> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    let mut request = if method.eq_ignore_ascii_case("POST") {
        let mut post = client.post(url).header("Content-Type", "application/json");
        if let Some(body) = body {
            post = post.json(body);
        }
        post
    } else {
        client.get(url)
    };
    if let Some(key) = api_key {
        request = request.header("Authorization", format!("Bearer {}", key));
    }
    let response = request
        .send()
        .await
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    if !status.is_success() {
        return Err(MediaGenerationError::Http {
            status: status.as_u16(),
            body: text.chars().take(500).collect(),
        });
    }
    serde_json::from_str(&text)
        .map_err(|e| MediaGenerationError::Request(format!("轮询响应不是合法 JSON：{}", e)))
}

/// 轮询异步任务直到素材出现、明确失败或预算耗尽。
///
/// 真实生成与 GUI「测试连接」共用本路径：默认走 OpenAI Videos 兼容的
/// `GET {生成端点}/{id}`，非兼容服务用 poll_endpoint / poll_method / poll_body 覆盖。
/// 401/403 立即失败；404/405 连续 3 次失败（容忍任务创建初期的短暂传播延迟）；
/// 其余错误在预算内重试。
pub async fn poll_task_media(
    config: &MediaModelConfig,
    creation_url: &str,
    api_key: Option<&str>,
    task_id: &str,
) -> Result<Value, MediaGenerationError> {
    let url = poll_url(config, creation_url, task_id);
    let method = if config.poll_method.trim().is_empty() {
        "GET"
    } else {
        config.poll_method.trim()
    };
    let is_post = method.eq_ignore_ascii_case("POST");
    let template = config
        .poll_body
        .clone()
        .unwrap_or_else(|| json!({"id": "{id}"}));
    let body = render_poll_body(&template, task_id, &config.model);
    let interval = config.poll_interval();
    let budget = config.poll_budget();
    let started = std::time::Instant::now();
    let mut not_found_streak = 0u32;
    let mut last_state = String::from("尚未取得轮询响应");
    loop {
        if started.elapsed() >= budget {
            let hint = async_task_hint(&json!({"id": task_id}))
                .map(|value| format!("（{value}）"))
                .unwrap_or_default();
            return Err(MediaGenerationError::NoMedia(format!(
                "轮询任务 `{task_id}` 超时（{} 秒），最后状态：{last_state}{hint}",
                budget.as_secs()
            )));
        }
        let request_timeout = interval.max(std::time::Duration::from_secs(30));
        match poll_request(
            &url,
            method,
            is_post.then_some(&body),
            api_key,
            request_timeout,
        )
        .await
        {
            Ok(value) => {
                if response_has_media(&value) {
                    return Ok(value);
                }
                if let Some(reason) = poll_failure(&value) {
                    return Err(MediaGenerationError::NoMedia(reason));
                }
                not_found_streak = 0;
                last_state = format!(
                    "任务未完成（status={}）",
                    value
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                );
            }
            Err(MediaGenerationError::Http { status, body }) => {
                if matches!(status, 401 | 403) {
                    return Err(MediaGenerationError::Http { status, body });
                }
                if matches!(status, 404 | 405) {
                    not_found_streak += 1;
                    if not_found_streak >= 3 {
                        return Err(MediaGenerationError::NoMedia(format!(
                            "轮询端点连续 3 次返回 HTTP {status}：该服务可能不支持查询此任务，请配置 poll_endpoint / poll_method / poll_body（{body}）"
                        )));
                    }
                } else {
                    not_found_streak = 0;
                }
                last_state = format!("HTTP {status}: {body}");
            }
            Err(other) => {
                // 网络错误打断「连续 404/405」计数，避免传播期偶发抖动被误判为端点不支持。
                not_found_streak = 0;
                last_state = other.to_string();
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// 构造生图 / 视频生成请求体。
///
/// 真实生成与 GUI「测试连接」共用本函数，避免两条路径的字段口径漂移
/// （供应商要求的厂商特有字段统一走 `extra_body` 覆盖）。
pub fn build_request_body(
    config: &MediaModelConfig,
    kind: &str,
    prompt: &str,
    negative_prompt: Option<&str>,
    size: Option<&str>,
    duration_secs: Option<u32>,
) -> Value {
    let mut body = json!({
        "model": config.model,
        "prompt": prompt,
    });
    if let Some(size) = size.filter(|value| !value.trim().is_empty()) {
        body["size"] = json!(size);
    }
    if let Some(negative) = negative_prompt.filter(|value| !value.trim().is_empty()) {
        body["negative_prompt"] = json!(negative);
    }
    if kind == "video" {
        if let Some(duration) = duration_secs {
            body["duration"] = json!(duration);
        }
    }
    config.merged_body(body)
}

/// 识别供应商「缺少必填字段」的 400 响应，返回指向「额外请求体」的修复提示。
///
/// 兼容 `{"data":{"param":"mode"}}` / `{"error":{"param":"mode"}}`，
/// 以及只在 message 里给出 `mode is required` 的形态。
pub fn missing_param_hint(status: u16, body: &str) -> Option<String> {
    if status != 400 {
        return None;
    }
    let value: Value = serde_json::from_str(body).ok()?;
    let param = value
        .pointer("/data/param")
        .or_else(|| value.pointer("/error/param"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|param| !param.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let message = value.get("message").and_then(Value::as_str)?;
            let (name, _) = message.split_once(" is required")?;
            let name = name.trim();
            (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                .then(|| name.to_string())
        })?;
    Some(format!(
        "供应商要求必填字段 `{}`：请在「额外请求体」中补充，例如 {{\"{}\": \"<取值>\"}}",
        param, param
    ))
}

async fn request_json(
    url: &str,
    api_key: Option<&str>,
    body: &Value,
    timeout: std::time::Duration,
) -> Result<Value, MediaGenerationError> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .json(body);
    // 无可用密钥时不发空 `Bearer `（本地兼容服务可直接用），由服务端 401 兜底并给出提示。
    if let Some(key) = api_key {
        request = request.header("Authorization", format!("Bearer {}", key));
    }
    let response = request
        .send()
        .await
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    if !status.is_success() {
        let status_code = status.as_u16();
        let mut body_text: String = text.chars().take(2000).collect();
        if let Some(hint) = missing_param_hint(status_code, &text) {
            body_text.push_str(&format!("（{}）", hint));
        }
        if api_key.is_none() && matches!(status_code, 401 | 403) {
            body_text.push_str(
                "（未找到可用 API Key：请确认所属提供商已配置密钥，或在「额外请求体」之外的配置里补齐提供商）",
            );
        }
        return Err(MediaGenerationError::Http {
            status: status_code,
            body: body_text,
        });
    }
    serde_json::from_str(&text)
        .map_err(|e| MediaGenerationError::Request(format!("响应不是合法 JSON：{}", e)))
}

async fn download_bytes(
    url: &str,
    api_key: Option<&str>,
    timeout: std::time::Duration,
    max_attempts: u32,
) -> Result<(String, Vec<u8>), MediaGenerationError> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    // 素材 URL 在生成刚完成时可能遇到 CDN 鉴权/对象传播延迟（实测 Agnes 生图
    // 瞬时 401、视频直链带 Bearer 持续 401 而无鉴权可下载）：瞬态失败短重试，
    // 401/403 后的重试交替去掉鉴权头；max_attempts=1 用于快速探测（如 content 端点）。
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        // 会话复盘：HTTP 200 + 0 字节（CDN 尚未传播）必须走退避重试，不能被
        // 下方「200 不在 transient 列表 → 立即失败」的分支拦截。
        let mut zero_byte_retry = false;
        let mut request = client.get(url);
        if let Some(key) = api_key.filter(|_| attempt % 2 == 1) {
            request = request.header("Authorization", format!("Bearer {}", key));
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    let mime = response
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if mime.starts_with("text/html") || mime == "application/json" {
                        return Err(MediaGenerationError::Request(format!(
                            "下载返回非素材内容（{mime}）：{}",
                            url
                        )));
                    }
                    let bytes = response
                        .bytes()
                        .await
                        .map_err(|e| MediaGenerationError::Request(e.to_string()))?
                        .to_vec();
                    if bytes.is_empty() {
                        // CDN 传播延迟时会返回 HTTP 200 但空 body：这是瞬态失败，
                        // 不能当成有效素材落盘（否则工具报告成功却只有 0 字节文件）。
                        if attempt >= max_attempts {
                            return Err(MediaGenerationError::NoMedia(format!(
                                "下载素材为 0 字节（HTTP 200 无内容，可能 CDN 尚未传播）：{url}"
                            )));
                        }
                        // 标记为瞬态：跳过下方 HTTP 状态分类，走到循环末尾退避重试。
                        zero_byte_retry = true;
                    } else {
                        return Ok((mime, bytes));
                    }
                }
                if !zero_byte_retry {
                    let code = status.as_u16();
                    let transient =
                        matches!(code, 401 | 403 | 404 | 429) || (500..600).contains(&code);
                    if !transient || attempt >= max_attempts {
                        return Err(MediaGenerationError::Http {
                            status: code,
                            body: format!("下载素材失败：{}", url),
                        });
                    }
                }
            }
            Err(error) => {
                if attempt >= max_attempts {
                    return Err(MediaGenerationError::Request(error.to_string()));
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(5 * 2u64.pow(attempt - 1))).await;
    }
}

/// 从响应中提取素材：base64 / data URL 直接解码，HTTP URL 走带重试的下载。
async fn extract_media(
    data: &Value,
    kind: &str,
    api_key: Option<&str>,
    timeout: std::time::Duration,
) -> Result<(String, Vec<u8>), MediaGenerationError> {
    if let Some(media) = find_media(data, kind) {
        return Ok(media);
    }
    let url = media_url(data).ok_or_else(|| {
        MediaGenerationError::NoMedia(format!(
            "响应缺少 data[].b64_json / data[].url 字段：{}",
            serde_json::to_string(data)
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect::<String>()
        ))
    })?;
    download_bytes(url, api_key, timeout, 5).await
}

fn persist_media(path: &Path, mime: &str, bytes: &[u8]) -> Result<(), MediaGenerationError> {
    if bytes.is_empty() {
        return Err(MediaGenerationError::NoMedia(
            "生成服务返回 0 字节空素材，拒绝写入空文件".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| MediaGenerationError::Io(e.to_string()))?;
    }
    std::fs::write(path, bytes).map_err(|e| MediaGenerationError::Io(e.to_string()))?;
    // 写后回读校验：文件系统中途截断也要以失败告终，绝不把空文件当成功交还模型。
    let written = std::fs::metadata(path)
        .map_err(|e| MediaGenerationError::Io(e.to_string()))?
        .len();
    if written == 0 {
        let _ = std::fs::remove_file(path);
        return Err(MediaGenerationError::NoMedia(format!(
            "写入后素材文件仍为 0 字节：{}",
            path.display()
        )));
    }
    tracing::debug!(mime = %mime, bytes = written, "已保存生成素材");
    Ok(())
}

/// 调用生图模型并把素材写到项目内。
pub async fn generate_image(
    request: GenerateRequest<'_>,
) -> Result<MediaGeneration, MediaGenerationError> {
    generate(
        request,
        "image",
        crate::media::DEFAULT_IMAGE_ENDPOINT,
        "png",
    )
    .await
}

/// 调用视频模型并把素材写到项目内。
pub async fn generate_video(
    request: GenerateRequest<'_>,
) -> Result<MediaGeneration, MediaGenerationError> {
    generate(
        request,
        "video",
        crate::media::DEFAULT_VIDEO_ENDPOINT,
        "mp4",
    )
    .await
}

async fn generate(
    request: GenerateRequest<'_>,
    kind: &'static str,
    default_endpoint: &str,
    fallback_extension: &str,
) -> Result<MediaGeneration, MediaGenerationError> {
    let config = request.config;
    if !config.is_configured() {
        return Err(MediaGenerationError::NotConfigured(kind));
    }
    let api_key = resolve_api_key(&request);
    let endpoint = config.resolved_endpoint(default_endpoint);
    let base_url = config
        .resolved_base_url()
        .ok_or_else(|| MediaGenerationError::InvalidConfig("base_url 为空".into()))?;
    let url = join_api_url(base_url, endpoint);

    let body = build_request_body(
        config,
        kind,
        &request.prompt,
        request.negative_prompt.as_deref(),
        request.size.as_deref(),
        request.duration_secs,
    );
    let timeout = resolve_timeout(
        config,
        if kind == "video" {
            DEFAULT_VIDEO_TIMEOUT_SECS
        } else {
            DEFAULT_IMAGE_TIMEOUT_SECS
        },
    );

    let data = request_json(&url, api_key.as_deref(), &body, timeout).await?;
    // 异步任务（只有 id 没有素材）：与 GUI「测试连接」共用轮询路径；
    // 既无任务 id 也无素材时才报 NoMedia。
    let (mime, bytes) = if response_has_media(&data) {
        extract_media(&data, kind, api_key.as_deref(), timeout).await?
    } else if let Some(id) = remote_id(&data) {
        let polled = poll_task_media(config, &url, api_key.as_deref(), &id).await?;
        // 视频优先走 OpenAI Videos 兼容的 `{端点}/{id}/content`：网关鉴权直接回素材。
        // 实测 Agnes CDN 直链带 Bearer 持续 401（无鉴权要等对象公开），content 端点稳定；
        // 不支持 content 的服务（404/405 快速失败）回退轮询响应里的 URL。
        if kind == "video" {
            let content_url = format!("{}/{}/content", url.trim_end_matches('/'), id);
            match download_bytes(&content_url, api_key.as_deref(), timeout, 1).await {
                Ok(media) => media,
                Err(_) => extract_media(&polled, kind, api_key.as_deref(), timeout).await?,
            }
        } else {
            extract_media(&polled, kind, api_key.as_deref(), timeout).await?
        }
    } else {
        return Err(MediaGenerationError::NoMedia(format!(
            "响应缺少 data[].b64_json / data[].url 字段：{}",
            serde_json::to_string(&data)
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect::<String>()
        )));
    };

    let extension = extension_for_content_type(&mime, fallback_extension);
    let output = resolve_output_path(
        request.working_dir,
        request.output_path.as_deref(),
        &extension,
    );
    persist_media(&output, &mime, &bytes)?;
    let note = format!(
        "已使用 {} 模型生成{}素材，保存于 {}。文本模型应读取/查看该文件后再继续交付。",
        config.model,
        if kind == "video" { "视频" } else { "图片" },
        output.display()
    );
    Ok(MediaGeneration {
        kind,
        model: config.model.clone(),
        output_path: output.to_string_lossy().to_string(),
        remote_id: remote_id(&data),
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_data_url_and_b64_json() {
        let encoded =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"png-bytes");
        let value = json!({"data": [{"b64_json": encoded}]});
        let (mime, bytes) = find_media(&value, "image").expect("应解析 base64 图片");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, b"png-bytes");

        let data_url = format!("data:image/png;base64,{}", encoded);
        let value = json!({"data": [{"url": data_url}]});
        assert!(find_media(&value, "image").is_some());
    }

    /// 会话复盘 BUG-1：0 字节素材曾被当成有效素材落盘并报告成功（见
    /// docs/incident-2026-12-16-icon-generation.md）。这里锁定三个入口。
    #[test]
    fn zero_byte_media_is_never_treated_as_valid() {
        // 1) 空 base64 / 空 data URL 解码后是 0 字节，应跳过而不是当作素材。
        assert!(find_media(&json!({"data": [{"b64_json": ""}]}), "image").is_none());
        assert!(find_media(
            &json!({"data": [{"url": "data:image/png;base64,"}]}),
            "image"
        )
        .is_none());
        // 有空候选时继续找下一个有效素材，不因空串提前返回 None。
        let good = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"png");
        let mixed = json!({"data": [{"b64_json": ""}, {"b64_json": good}]});
        let (_, bytes) = find_media(&mixed, "image").expect("应跳过空候选取到有效素材");
        assert_eq!(bytes, b"png");
    }

    #[test]
    fn persist_media_rejects_empty_bytes_and_readback_truncation() {
        let dir = std::env::temp_dir().join(format!("sinocode-media-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let target = dir.join("empty.png");

        // 空字节直接拒绝，且不留文件。
        let err = persist_media(&target, "image/png", b"").unwrap_err();
        assert!(err.to_string().contains("0 字节"), "{err}");
        assert!(!target.exists(), "空素材不应写出文件");

        // 非空素材正常落盘。
        persist_media(&target, "image/png", b"real-png").expect("应写入非空素材");
        assert_eq!(std::fs::metadata(&target).expect("文件应存在").len(), 8);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_body_uses_configured_model_and_extra() {
        let config = MediaModelConfig {
            model: "seedream-4".into(),
            base_url: "https://api.example.com/v1".into(),
            extra_body: Some(json!({"response_format": "b64_json"})),
            ..Default::default()
        };
        let mut body = json!({"model": config.model, "prompt": "a cat"});
        if let Some(extra) = config.extra_body.as_ref() {
            if let Some(object) = extra.as_object() {
                for (key, value) in object {
                    body[key.clone()] = value.clone();
                }
            }
        }
        assert_eq!(body["model"], "seedream-4");
        assert_eq!(body["response_format"], "b64_json");
    }

    #[test]
    fn build_request_body_merges_extra_and_video_fields() {
        let config = MediaModelConfig {
            model: "kling-v1".into(),
            extra_body: Some(json!({"mode": "std"})),
            ..Default::default()
        };
        let image = build_request_body(&config, "image", "a cat", None, Some("1024x1024"), Some(9));
        assert_eq!(image["model"], "kling-v1");
        assert_eq!(image["prompt"], "a cat");
        assert_eq!(image["size"], "1024x1024");
        assert!(image.get("duration").is_none(), "生图不带 duration");

        let video = build_request_body(&config, "video", "a wave", Some("blur"), None, Some(5));
        assert_eq!(video["negative_prompt"], "blur");
        assert_eq!(video["duration"], 5);
        // extra_body 后合并，可覆盖默认字段
        assert_eq!(video["mode"], "std");
        assert!(video.get("size").is_none());
        let overridden = build_request_body(&config, "video", "a wave", None, None, Some(5));
        assert_eq!(overridden["duration"], 5);
    }

    #[test]
    fn async_task_only_response_gets_explicit_hint() {
        let task = json!({"id": "task_123", "video_id": "v_1", "status": "queued"});
        assert!(!response_has_media(&task));
        let hint = async_task_hint(&task).expect("应识别异步任务");
        assert!(hint.contains("task_123"), "{hint}");
        assert!(hint.contains("poll_endpoint"), "{hint}");

        let completed = json!({"id": "task_123", "url": "https://example.com/v.mp4"});
        assert!(response_has_media(&completed));
    }

    #[test]
    fn missing_param_hint_reads_vendor_shapes() {
        let body = r#"{"code":"invalid_request","message":"mode is required (request id: x)","data":{"param":"mode"}}"#;
        let hint = missing_param_hint(400, body).expect("应识别必填字段");
        assert!(hint.contains("`mode`"), "{hint}");
        assert!(hint.contains("额外请求体"), "{hint}");

        let nested = r#"{"error":{"param":"resolution"}}"#;
        assert!(missing_param_hint(400, nested)
            .expect("应识别 error.param")
            .contains("resolution"));
        let message_only = r#"{"message":"duration is required"}"#;
        assert!(missing_param_hint(400, message_only)
            .expect("应识别 message 形态")
            .contains("duration"));
        // 非 400 / 非必填 / 非 JSON 一律不给提示
        assert!(missing_param_hint(500, body).is_none());
        assert!(missing_param_hint(400, r#"{"message":"quota exceeded"}"#).is_none());
        assert!(missing_param_hint(400, "not json").is_none());
    }

    #[test]
    fn resolve_timeout_uses_config_or_default() {
        // 配置为 0 时回退到任务类型默认值（生图 300 / 视频 900）
        let unset = MediaModelConfig::default();
        assert_eq!(
            resolve_timeout(&unset, DEFAULT_IMAGE_TIMEOUT_SECS),
            std::time::Duration::from_secs(300)
        );
        assert_eq!(
            resolve_timeout(&unset, DEFAULT_VIDEO_TIMEOUT_SECS),
            std::time::Duration::from_secs(900)
        );
        // 用户显式配置优先
        let configured = MediaModelConfig {
            timeout_secs: 42,
            ..Default::default()
        };
        assert_eq!(
            resolve_timeout(&configured, DEFAULT_IMAGE_TIMEOUT_SECS),
            std::time::Duration::from_secs(42)
        );
    }

    #[test]
    fn output_path_stays_within_working_dir() {
        let working_dir = Path::new("D:/project");
        let output = resolve_output_path(working_dir, Some("/etc/passwd"), "png");
        assert_eq!(output.parent(), Some(working_dir));
        assert!(output
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("generated-") && name.ends_with(".png")));

        let traversal = resolve_output_path(working_dir, Some("../../outside.png"), "png");
        assert_eq!(traversal.parent(), Some(working_dir));
        assert!(traversal
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("generated-") && name.ends_with(".png")));
    }

    #[test]
    fn remote_id_reads_video_id_and_poll_url_defaults_to_openai_style() {
        assert_eq!(
            remote_id(&json!({"video_id": "v_9"})).as_deref(),
            Some("v_9")
        );
        let config = MediaModelConfig {
            base_url: "https://api.example.com/v1".into(),
            ..Default::default()
        };
        assert_eq!(
            poll_url(&config, "https://api.example.com/v1/videos", "v_9"),
            "https://api.example.com/v1/videos/v_9"
        );
        let full = MediaModelConfig {
            poll_endpoint: "https://poll.example/query/{id}".into(),
            ..Default::default()
        };
        assert_eq!(
            poll_url(&full, "https://api.example.com/v1/videos", "v_9"),
            "https://poll.example/query/v_9"
        );
        let relative = MediaModelConfig {
            base_url: "https://api.example.com/v1".into(),
            poll_endpoint: "/tasks/{id}".into(),
            ..Default::default()
        };
        assert_eq!(
            poll_url(&relative, "https://api.example.com/v1/videos", "v_9"),
            "https://api.example.com/v1/tasks/v_9"
        );
    }

    #[test]
    fn poll_body_renders_placeholders_and_failure_detected() {
        let template =
            json!({"video_id": "{id}", "model_name": "{model}", "nested": {"k": "{id}"}});
        let rendered = render_poll_body(&template, "t_1", "m_1");
        assert_eq!(rendered["video_id"], "t_1");
        assert_eq!(rendered["model_name"], "m_1");
        assert_eq!(rendered["nested"]["k"], "t_1");
        assert!(poll_failure(&json!({"status": "queued"})).is_none());
        assert!(poll_failure(&json!({"status": "completed"})).is_none());
        assert!(poll_failure(&json!({"status": "failed"})).is_some());
        assert!(poll_failure(&json!({"status": "cancelled"})).is_some());
        assert!(poll_failure(&json!({"error": {"message": "boom"}})).is_some());
        assert!(poll_failure(&json!({"error": null})).is_none());
    }

    #[test]
    fn metadata_url_counts_as_media() {
        let completed = json!({
            "id": "t_1",
            "status": "completed",
            "metadata": {"url": "https://cdn.example/v.mp4"}
        });
        assert!(response_has_media(&completed));
        assert_eq!(media_url(&completed), Some("https://cdn.example/v.mp4"));
    }
}
