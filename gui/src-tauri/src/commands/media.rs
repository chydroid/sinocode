// =============================================================================
// GUI Tauri Commands - 生图 / 视频模型配置与连通性探测
// =============================================================================

use tauri::State;

use crate::dto::MediaModelTestResult;
use crate::state::AppState;
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::media::{MediaModelConfig, DEFAULT_IMAGE_ENDPOINT, DEFAULT_VIDEO_ENDPOINT};
use sinocode_core::media_generation::{
    build_request_body, missing_param_hint, poll_task_media, remote_id, response_has_media,
};
use std::sync::Arc;

/// 读取一个任务型模型槽位的配置。
///
/// 只认槽位显式指定的 provider：provider 为空时不再借用列表里第一个 provider，
/// 否则「测试连接」能过、保存后真实生成拿不到同一份凭据。
async fn resolve_provider(
    state: &AppState,
    config: &MediaModelConfig,
) -> (String, Vec<String>, Vec<String>) {
    let name = config.provider.trim();
    if name.is_empty() {
        return (String::new(), Vec::new(), Vec::new());
    }
    let full = state.config.read().await;
    let provider = full
        .general
        .providers
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(name));
    let Some(provider) = provider else {
        return (String::new(), Vec::new(), Vec::new());
    };
    let base_url = config
        .base_url
        .trim()
        .to_string()
        .or_else_empty(|| provider.base_url.clone().unwrap_or_default());
    (
        base_url,
        full.get_api_keys(&provider.name),
        provider.env_var_names(),
    )
}

trait OrElseEmpty {
    fn or_else_empty<F: FnOnce() -> String>(self, fallback: F) -> String;
}

impl OrElseEmpty for String {
    fn or_else_empty<F: FnOnce() -> String>(self, fallback: F) -> String {
        if self.is_empty() {
            fallback()
        } else {
            self
        }
    }
}

fn effective_config(config: &MediaModelConfig, base_url: String) -> MediaModelConfig {
    MediaModelConfig {
        base_url,
        ..config.clone()
    }
}

/// 测试生图 / 视频模型配置：走真实生成端点，触发一次最小生成任务。
#[tauri::command]
pub(crate) async fn test_media_model(
    state: State<'_, Arc<AppState>>,
    kind: String,
    config: MediaModelConfig,
) -> Result<MediaModelTestResult, String> {
    let (base_url, api_keys, api_key_envs) = resolve_provider(&state, &config).await;
    let effective = effective_config(&config, base_url);
    if config.provider.trim().is_empty() {
        return Ok(MediaModelTestResult {
            success: false,
            message: "请选择所属提供商：未指定提供商时无法解析 API Key，真实生成也会失败".into(),
            latency_ms: 0,
            sample_path: None,
        });
    }
    if !effective.is_configured() {
        return Ok(MediaModelTestResult {
            success: false,
            message: format!(
                "{} 未配置完整：需要模型名称与端点（可留空继承提供商 {}\n的 base_url）",
                effective.model.trim(),
                config.provider.trim()
            ),
            latency_ms: 0,
            sample_path: None,
        });
    }
    let default_endpoint = if kind == "video" {
        DEFAULT_VIDEO_ENDPOINT
    } else {
        DEFAULT_IMAGE_ENDPOINT
    };
    let endpoint = effective.resolved_endpoint(default_endpoint);
    let url = sinocode_core::media::join_api_url(effective.base_url.trim(), endpoint);
    // 与真实生成路径同口径：配置为 0 时回退到 300 秒，避免「测试连接」无限挂起。
    let timeout_secs = if effective.timeout_secs == 0 {
        300
    } else {
        effective.timeout_secs
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败：{}", e))?;
    // 与真实生成共用同一构造函数：extra_body 覆盖、video 的 duration 口径一致。
    let prompt = if kind == "video" {
        "a one second solid color test clip"
    } else {
        "tiny solid color test image, 1x1"
    };
    let body = build_request_body(&effective, &kind, prompt, None, None, None);
    let api_key = api_key_envs
        .iter()
        .map(|env_name| env_name.trim())
        .filter(|env_name| !env_name.is_empty())
        .filter(|env_name| env_name.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .filter_map(SinoCodeConfig::env_var_current)
        .map(|value| value.trim().to_string())
        .find(|value| !value.is_empty())
        .or_else(|| {
            api_keys
                .iter()
                .map(|key| key.trim())
                .find(|key| !key.is_empty())
                .map(str::to_string)
        });
    let started = std::time::Instant::now();
    let mut request = client.post(&url).header("Content-Type", "application/json");
    // 与真实生成同口径：没有可用 key 时不发空 `Bearer `。
    if let Some(key) = api_key.as_deref() {
        request = request.header("Authorization", format!("Bearer {}", key));
    }
    let response = request
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("请求生成端点失败：{}", e))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| format!("读取生成响应失败：{}", e))?;
    let latency_ms = started.elapsed().as_millis() as u64;
    if !status.is_success() {
        let code = status.as_u16();
        let mut detail: String = text.chars().take(500).collect();
        if let Some(hint) = missing_param_hint(code, &text) {
            detail.push_str(&format!("（{}）", hint));
        }
        if api_key.is_none() && matches!(code, 401 | 403) {
            detail.push_str(&format!(
                "（未找到可用 API Key：请检查提供商 `{}` 是否已配置密钥）",
                config.provider.trim()
            ));
        }
        return Ok(MediaModelTestResult {
            success: false,
            message: format!("生成端点返回 HTTP {}：{}", code, detail),
            latency_ms,
            sample_path: None,
        });
    }
    // 端点可达不等于配置可用：Agnes Video 等异步服务创建任务时只返回 task id，
    // 与真实生成共用同一条轮询路径，真正取回素材才报成功。
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        if !response_has_media(&value) {
            if let Some(id) = remote_id(&value) {
                let polled = poll_task_media(&effective, &url, api_key.as_deref(), &id).await;
                let latency_ms = started.elapsed().as_millis() as u64;
                return Ok(match polled {
                    Ok(_) => MediaModelTestResult {
                        success: true,
                        message: format!(
                            "生成端点可达且轮询取回素材：{}（任务 {id}）",
                            effective.model
                        ),
                        latency_ms,
                        sample_path: None,
                    },
                    Err(error) => MediaModelTestResult {
                        success: false,
                        message: format!("生成端点已接受任务但轮询失败：{error}"),
                        latency_ms,
                        sample_path: None,
                    },
                });
            }
        }
    }
    Ok(MediaModelTestResult {
        success: true,
        message: format!(
            "生成端点可达：{}（HTTP {}）",
            effective.model,
            status.as_u16()
        ),
        latency_ms,
        sample_path: None,
    })
}
