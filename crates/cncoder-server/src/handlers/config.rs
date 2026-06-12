// =============================================================================
// CnCoder Server - 配置管理 Handler
// =============================================================================
// 处理配置的获取、更新和初始化操作。
// =============================================================================

use crate::error::ApiError;
use crate::state::AppState;
use crate::types::UpdateConfigRequest;
use axum::extract::State;
use axum::Json;

/// 获取当前配置
///
/// GET /api/config
pub async fn get_config(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.config.read().await;

    // 返回配置时隐藏 API Key 的值
    let mut config_value = serde_json::to_value(&*config)
        .map_err(|e| ApiError::config_load_failed(e.to_string()))?;

    drop(config);

    // 掩码 api_keys 中的值
    if let Some(api_keys) = config_value.get_mut("api_keys").and_then(|v| v.as_object_mut()) {
        for (_key, value) in api_keys.iter_mut() {
            if let Some(secret) = value.as_str() {
                *value = serde_json::Value::String(mask_secret(secret));
            }
        }
    }

    Ok(Json(config_value))
}

/// 掩码敏感字符串，保留前4位和后4位
///
/// 使用字符边界安全切片，避免在多字节 UTF-8 字符中间切割。
fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        "*".repeat(chars.len())
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len()-4..].iter().collect();
        format!("{}****{}", prefix, suffix)
    }
}

/// 更新配置
///
/// PUT /api/config
pub async fn update_config(
    State(state): State<AppState>,
    Json(req): Json<UpdateConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut config = state.config.write().await;

    // 按字段更新
    if let Some(provider) = req.default_provider {
        config.general.default_provider = provider;
    }
    if let Some(model) = req.default_model {
        config.general.default_model = model;
    }
    if let Some(window) = req.context_window {
        config.general.context_window = window;
    }
    if let Some(root) = req.project_root {
        config.general.project_root = Some(root);
    }
    if let Some(enabled) = req.network_enabled {
        config.sandbox.network_enabled = enabled;
    }
    if let Some(strict) = req.strict_mode {
        config.sandbox.strict_mode = strict;
    }

    // 保存配置到文件
    config
        .save()
        .map_err(|e| ApiError::config_save_failed(e.to_string()))?;

    tracing::info!("配置已更新");

    Ok(Json(serde_json::json!({
        "success": true,
        "message": "配置已更新"
    })))
}

/// 初始化配置
///
/// POST /api/config/init
pub async fn init_config(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.config.read().await;

    match cncoder_core::config::CnCoderConfig::init() {
        Ok(path) => {
            tracing::info!("配置文件已初始化: {:?}", path);
            Ok(Json(serde_json::json!({
                "success": true,
                "message": format!("配置文件已创建: {:?}", path)
            })))
        }
        Err(_) => {
            // 配置文件已存在
            drop(config);
            Err(ApiError::config_already_exists())
        }
    }
}
