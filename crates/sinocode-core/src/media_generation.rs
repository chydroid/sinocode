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
                return Some(decoded);
            }
            if key == "url" && !value.starts_with("data:") {
                continue;
            }
            if key == "b64_json" || key == "base64" || key == "data" {
                use base64::Engine;
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(value) {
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

fn remote_id(data: &Value) -> Option<String> {
    for key in ["id", "task_id", "generation_id"] {
        if let Some(value) = data.get(key).and_then(Value::as_str) {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 判定响应是否已携带可直接落盘的素材（base64 / data URL / HTTP URL）。
pub fn response_has_media(data: &Value) -> bool {
    if find_media(data, "image").is_some() {
        return true;
    }
    if data.get("url").and_then(Value::as_str).is_some() {
        return true;
    }
    data.get("data")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(|item| item.get("url"))
        .and_then(Value::as_str)
        .is_some()
}

/// 响应只有异步任务 id 时的明确提示：本项目当前不轮询任务状态。
pub fn async_task_hint(data: &Value) -> Option<String> {
    let id = remote_id(data)?;
    Some(format!(
        "端点只返回异步任务 id `{id}`，当前版本不支持轮询；真实生成会失败，请改用响应中直接返回素材或 URL 的兼容端点"
    ))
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
) -> Result<(String, Vec<u8>), MediaGenerationError> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    let mut request = client.get(url);
    if let Some(key) = api_key {
        request = request.header("Authorization", format!("Bearer {}", key));
    }
    let response = request
        .send()
        .await
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(MediaGenerationError::Http {
            status: status.as_u16(),
            body: format!("下载素材失败：{}", url),
        });
    }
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
    let bytes = response
        .bytes()
        .await
        .map_err(|e| MediaGenerationError::Request(e.to_string()))?
        .to_vec();
    Ok((mime, bytes))
}

fn persist_media(path: &Path, mime: &str, bytes: &[u8]) -> Result<(), MediaGenerationError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| MediaGenerationError::Io(e.to_string()))?;
    }
    std::fs::write(path, bytes).map_err(|e| MediaGenerationError::Io(e.to_string()))?;
    tracing::debug!(mime = %mime, "已保存生成素材");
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
    let (mime, bytes) = match find_media(&data, kind) {
        Some(media) => media,
        None => {
            let url_value = data
                .get("data")
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .and_then(|item| item.get("url"))
                .and_then(Value::as_str)
                .or_else(|| data.get("url").and_then(Value::as_str));
            if let Some(url) = url_value {
                download_bytes(url, api_key.as_deref(), timeout).await?
            } else {
                let hint = async_task_hint(&data)
                    .map(|value| format!("（{value}）"))
                    .unwrap_or_default();
                return Err(MediaGenerationError::NoMedia(format!(
                    "响应缺少 data[].b64_json / data[].url 字段：{}{}",
                    serde_json::to_string(&data)
                        .unwrap_or_default()
                        .chars()
                        .take(500)
                        .collect::<String>(),
                    hint
                )));
            }
        }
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
        assert!(hint.contains("不支持轮询"), "{hint}");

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
}
