// =============================================================================
// GUI Tauri Commands - 生图 / 视频模型配置与连通性探测
// =============================================================================

use tauri::State;

use crate::dto::MediaModelTestResult;
use crate::state::AppState;
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::media::{MediaModelConfig, DEFAULT_IMAGE_ENDPOINT, DEFAULT_VIDEO_ENDPOINT};
use std::sync::Arc;

/// 读取一个任务型模型槽位的配置。
/// 从已配置的 provider 条目解析凭据与默认 base_url。
async fn resolve_provider(
    state: &AppState,
    config: &MediaModelConfig,
) -> (String, Vec<String>, Vec<String>) {
    let full = state.config.read().await;
    let name = config.provider.trim();
    let provider = full
        .general
        .providers
        .iter()
        .find(|entry| name.is_empty() || entry.name.eq_ignore_ascii_case(name));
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
    if !effective.is_configured() {
        return Ok(MediaModelTestResult {
            success: false,
            message: "请填写模型名称，并确保提供商已配置 API 端点或 API Key".into(),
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
    let body = serde_json::json!({
        "model": effective.model,
        "prompt": "tiny solid color test image, 1x1",
    });
    let body = effective.merged_body(body);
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
        })
        .unwrap_or_default();
    let started = std::time::Instant::now();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", api_key))
        .header("Content-Type", "application/json")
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
        return Ok(MediaModelTestResult {
            success: false,
            message: format!(
                "生成端点返回 HTTP {}：{}",
                status.as_u16(),
                text.chars().take(500).collect::<String>()
            ),
            latency_ms,
            sample_path: None,
        });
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
