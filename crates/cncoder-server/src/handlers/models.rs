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
pub async fn list_models(State(state): State<AppState>) -> Result<Json<Vec<ModelInfo>>, ApiError> {
    let router = state.router.read().await;

    let provider_names = router.list_providers();

    let models: Vec<ModelInfo> = provider_names
        .iter()
        .filter_map(|name| {
            let provider = router.get_provider(name)?;
            let available_models = router.list_models(name)?;
            Some(ModelInfo {
                provider: name.to_string(),
                // BUG-024 修复：使用 as_str() 返回稳定字符串，避免 Debug 格式不稳定
                provider_type: provider.provider_type().as_str().to_string(),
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
    // 校验模型名：必须非空且仅包含允许字符
    if req.model.trim().is_empty() {
        return Err(ApiError::invalid_model("模型名称不能为空"));
    }
    if !is_valid_model_name(&req.model) {
        return Err(ApiError::invalid_model("模型名称包含非法字符"));
    }

    // 校验模型是否在某个已注册提供商的可用列表中
    let router = state.router.read().await;
    let mut model_exists = false;
    let mut provider_exists = false;
    for name in router.list_providers() {
        if let Some(provider) = router.get_provider(name) {
            if provider
                .config()
                .available_models
                .iter()
                .any(|m| m == &req.model)
            {
                model_exists = true;
            }
        }
        if let Some(ref requested_provider) = req.provider {
            if name == requested_provider {
                provider_exists = true;
            }
        }
    }
    if !model_exists {
        return Err(ApiError::invalid_model(format!(
            "模型 '{}' 不在任何已注册提供商的可用模型列表中",
            req.model
        )));
    }
    // 如果请求指定了提供商，校验该提供商是否存在且支持该模型
    if let Some(ref requested_provider) = req.provider {
        if !provider_exists {
            return Err(ApiError::invalid_provider(format!(
                "提供商 '{}' 未注册",
                requested_provider
            )));
        }
        if let Some(models) = router.list_models(requested_provider) {
            if !models.iter().any(|m| m == &req.model) {
                return Err(ApiError::invalid_model(format!(
                    "提供商 '{}' 不支持模型 '{}'",
                    requested_provider, req.model
                )));
            }
        }
    }
    drop(router);

    // 更新配置中的默认模型
    // R13-DEEP-009: 将 save 移到锁外执行，避免写锁持有期间执行同步文件 I/O
    // 阻塞所有读请求。同时分离 config 和 router 锁获取，避免嵌套锁。
    // 参照 update_config 的修复模式（R7.3k）。
    let config_to_save = {
        let mut config = state.config.write().await;
        if let Some(provider) = &req.provider {
            config.general.default_provider = provider.clone();
        }
        config.general.default_model = req.model.clone();
        config.clone()
    }; // config 写锁释放

    // 锁外执行 save（同步 IO，不阻塞读请求）
    config_to_save
        .save()
        .map_err(|e| ApiError::model_switch_failed(e.to_string()))?;

    // 独立获取 router 写锁（不与 config 锁嵌套，避免死锁风险）
    {
        let mut router = state.router.write().await;
        router.set_user_override(Some(req.model.clone()));
    }

    tracing::info!("模型已切换: {:?}", req.model);

    Ok(Json(serde_json::json!({
        "success": true,
        "message": format!("模型已切换为: {}", req.model)
    })))
}

/// 校验模型名是否只包含安全字符
///
/// 允许字母、数字、下划线、连字符、点号、冒号和斜杠，
/// 防止通过模型名注入路径或命令。
pub(crate) fn is_valid_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == ':' || c == '/'
        })
}

/// 校验指定模型是否被任意已注册提供商支持
pub(crate) fn validate_model_exists(
    router: &cncoder_models::router::ModelRouter,
    model: &str,
) -> Result<(), ApiError> {
    for name in router.list_providers() {
        if let Some(provider) = router.get_provider(name) {
            if provider
                .config()
                .available_models
                .iter()
                .any(|m| m == model)
            {
                return Ok(());
            }
        }
    }
    Err(ApiError::invalid_model(format!(
        "模型 '{}' 不在任何已注册提供商的可用模型列表中",
        model
    )))
}
