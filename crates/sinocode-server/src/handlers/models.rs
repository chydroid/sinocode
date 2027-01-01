// =============================================================================
// SinoCode Server - 模型管理 Handler
// =============================================================================
// 处理模型列表查询和模型切换操作。
// =============================================================================

use crate::error::ApiError;
use crate::protocol::NegotiatedJson;
use crate::state::AppState;
use crate::types::{ModelInfo, RefreshModelsRequest, SwitchModelRequest};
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

/// P1-1：刷新动态模型目录
///
/// `POST /api/models/refresh`，请求体 [RefreshModelsRequest]：
/// - `provider` 缺省时刷新全部已注册提供商；
/// - `force=true` 绕过 TTL 强制调用 provider 的 `/models` 端点；
/// - 单个 provider 不支持动态目录或拉取失败时回退其静态配置列表（不报错）。
///
/// 返回刷新后的模型目录（结构与 GET /api/models 一致，按 provider 名排序）。
pub async fn refresh_models(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<RefreshModelsRequest>,
) -> Result<Json<Vec<ModelInfo>>, ApiError> {
    // ModelRouter 是廉价 Clone（provider 均为 Arc），且克隆体共享动态目录缓存
    // （Arc<Mutex>）。在快照上执行可能跨网络的刷新，避免持有 router 读锁跨
    // .await 阻塞配置热重载的 router 重建；刷新写入的共享缓存对持锁 router 同样可见。
    let snapshot = state.router.read().await.clone();
    if let Some(name) = req.provider.as_deref() {
        if snapshot.get_provider(name).is_none() {
            return Err(ApiError::invalid_provider(format!(
                "提供商 '{}' 未注册",
                name
            )));
        }
    }

    let catalog = snapshot
        .refresh_catalog(req.provider.as_deref(), req.force)
        .await;

    let mut models: Vec<ModelInfo> = catalog
        .into_iter()
        .filter_map(|(name, available_models)| {
            let provider = snapshot.get_provider(&name)?;
            Some(ModelInfo {
                provider: name,
                provider_type: provider.provider_type().as_str().to_string(),
                default_model: provider.default_model().to_string(),
                available_models,
            })
        })
        .collect();
    models.sort_by(|a, b| a.provider.cmp(&b.provider));

    Ok(Json(models))
}

/// 切换模型
///
/// POST /api/models/switch
pub async fn switch_model(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<SwitchModelRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // 校验模型名：必须非空且仅包含允许字符
    if req.model.trim().is_empty() {
        return Err(ApiError::invalid_model("模型名称不能为空"));
    }
    if !is_valid_model_name(&req.model) {
        return Err(ApiError::invalid_model("模型名称包含非法字符"));
    }

    // 校验模型是否已知：静态配置列表 ∪ P1-1 动态目录缓存。
    // 使刷新端点发现的新模型无需重启/改配置即可切换。
    let router = state.router.read().await;
    if !router.is_model_known(&req.model) {
        return Err(ApiError::invalid_model(format!(
            "模型 '{}' 不在任何已注册提供商的可用模型列表中",
            req.model
        )));
    }
    // 如果请求指定了提供商，校验该提供商是否存在且支持该模型（同样含动态缓存）
    if let Some(ref requested_provider) = req.provider {
        if router.get_provider(requested_provider).is_none() {
            return Err(ApiError::invalid_provider(format!(
                "提供商 '{}' 未注册",
                requested_provider
            )));
        }
        if !router.is_model_known_for(requested_provider, &req.model) {
            return Err(ApiError::invalid_model(format!(
                "提供商 '{}' 不支持模型 '{}'",
                requested_provider, req.model
            )));
        }
    }
    drop(router);

    // 更新配置中的默认模型
    // R13-DEEP-009: 将 save 移到锁外执行，避免写锁持有期间执行同步文件 I/O
    // 阻塞所有读请求。同时分离 config 和 router 锁获取，避免嵌套锁。
    // 参照 update_config 的修复模式（R7.3k）。
    let config_to_save = {
        let mut updated = state.config.read().await.clone();
        if let Some(provider) = &req.provider {
            updated.general.default_provider = provider.clone();
        }
        updated.general.default_model = req.model.clone();
        updated
    };

    // 锁外执行 save（同步 IO，不阻塞读请求）；失败即返回，内存默认模型保持不变
    config_to_save
        .save()
        .map_err(|e| ApiError::model_switch_failed(e.to_string()))?;

    // 落盘成功后才写回内存（失败时内存不能领先磁盘，否则重启又切回旧模型）
    *state.config.write().await = config_to_save;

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
///
/// P1-1：判定范围为静态配置列表 ∪ 动态目录缓存（`is_model_known`），
/// 与 [switch_model] 的校验口径保持一致。
pub(crate) fn validate_model_exists(
    router: &sinocode_models::router::ModelRouter,
    model: &str,
) -> Result<(), ApiError> {
    if router.is_model_known(model) {
        Ok(())
    } else {
        Err(ApiError::invalid_model(format!(
            "模型 '{}' 不在任何已注册提供商的可用模型列表中",
            model
        )))
    }
}
