// =============================================================================
// CnCoder Server - 模型管理 Handler
// =============================================================================
// 处理模型列表查询和模型切换操作。
// =============================================================================

use crate::error::ApiError;
use crate::state::AppState;
use crate::types::{ModelInfo, SwitchModelRequest};
use axum::extract::State;
use axum::Json;

/// 列出可用模型
///
/// GET /api/models
pub async fn list_models(
    State(state): State<AppState>,
) -> Result<Json<Vec<ModelInfo>>, ApiError> {
    let router = state.router.read().await;

    let provider_names = router.list_providers();

    let models: Vec<ModelInfo> = provider_names
        .iter()
        .filter_map(|name| {
            let provider = router.get_provider(name)?;
            let available_models = router.list_models(name)?;
            Some(ModelInfo {
                provider: name.to_string(),
                provider_type: format!("{:?}", provider.provider_type()),
                default_model: provider.default_model().to_string(),
                available_models: available_models.to_vec(),
            })
        })
        .collect();

    Ok(Json(models))
}

/// 切换模型
///
/// POST /api/models/switch
pub async fn switch_model(
    State(state): State<AppState>,
    Json(req): Json<SwitchModelRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // 更新配置中的默认模型
    let mut config = state.config.write().await;

    if let Some(provider) = &req.provider {
        config.general.default_provider = provider.clone();
    }
    config.general.default_model = req.model.clone();

    // 保存配置
    config
        .save()
        .map_err(|e| ApiError::model_switch_failed(e.to_string()))?;

    // 如果指定了提供商，也更新路由器的用户覆盖
    let mut router = state.router.write().await;
    router.set_user_override(Some(req.model.clone()));

    tracing::info!("模型已切换: {:?}", req.model);

    Ok(Json(serde_json::json!({
        "success": true,
        "message": format!("模型已切换为: {}", req.model)
    })))
}
