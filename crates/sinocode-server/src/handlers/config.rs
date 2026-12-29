// =============================================================================
// SinoCode Server - 配置管理 Handler
// =============================================================================
// 处理配置的获取、更新和初始化操作。
// =============================================================================

use crate::error::ApiError;
use crate::protocol::NegotiatedJson;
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
    let mut config_value =
        serde_json::to_value(&*config).map_err(|e| ApiError::config_load_failed(e.to_string()))?;

    drop(config);

    // 掩码 api_keys 中的值
    //
    // 一个提供商的值可能是字符串（一把 key）或数组（多把 key 池），两种都要盖住 ——
    // 只处理 as_str 会让数组形态的 key 明文出现在 GET /api/config 的响应里。
    if let Some(api_keys) = config_value
        .get_mut("api_keys")
        .and_then(|v| v.as_object_mut())
    {
        for (_key, value) in api_keys.iter_mut() {
            match value {
                serde_json::Value::String(secret) => *secret = mask_secret(secret),
                serde_json::Value::Array(list) => {
                    for item in list.iter_mut() {
                        if let serde_json::Value::String(secret) = item {
                            *secret = mask_secret(secret);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(Json(config_value))
}

/// 掩码敏感字符串
///
/// 统一返回固定掩码，避免泄露长度、前缀或后缀信息。
fn mask_secret(_s: &str) -> String {
    "***".to_string()
}

/// 更新配置
///
/// PUT /api/config
pub async fn update_config(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<UpdateConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // R7.3k: 将 canonicalize 和 save 移到锁外执行，避免写锁持有期间
    // 执行 async/sync IO 阻塞所有读请求

    // 1. 在锁外校验 project_root（async IO）
    let canonical_root: Option<String> = if let Some(root) = req.project_root.as_ref() {
        let root_path = std::path::Path::new(root);
        if !root_path.is_absolute() {
            return Err(ApiError::bad_request("project_root 必须为绝对路径"));
        }
        let canonical = tokio::fs::canonicalize(root_path)
            .await
            .map_err(|e| ApiError::bad_request(format!("project_root 无法解析: {}", e)))?;
        if !canonical.is_dir() {
            return Err(ApiError::bad_request("project_root 必须是目录"));
        }
        Some(canonical.to_string_lossy().to_string())
    } else {
        None
    };

    // 2. 获取写锁，应用变更后克隆供锁外保存
    let config_to_save = {
        let mut config = state.config.write().await;
        let mut updated = config.clone();
        apply_update(&mut updated, &req, canonical_root)?;
        *config = updated.clone();
        updated
    }; // 写锁释放

    // 3. 锁外执行 save（同步 IO，不阻塞读请求）
    config_to_save
        .save()
        .map_err(|e| ApiError::config_save_failed(e.to_string()))?;

    // 4. 立即把新配置应用到派生组件（router / sandbox_guard / executor working_dir /
    //    permission_rules / plugin_runtime）。
    //    审计 3.8：ConfigWatcher 只在启动时已存在配置文件时启用（config_watch_paths
    //    过滤 p.exists()），启动时没有用户配置文件的部署里 save() 不会触发任何监听，
    //    只改内存 config 会让 project_root / network_enabled / strict_mode /
    //    default_model 等字段对派生组件不生效。这里直接同步重建，监听器若也在跑
    //    会因内容相同被去重，不会重复重建。
    crate::apply_hot_reload_config(&state, &config_to_save, ".").await;

    tracing::info!("配置已更新");

    Ok(Json(serde_json::json!({
        "success": true,
        "message": "配置已更新"
    })))
}

/// 校验并应用配置变更。
///
/// 契约：返回 `Err` 时不得留下任何已应用的字段（调用方只在成功后写回 state）。
fn apply_update(
    config: &mut sinocode_core::SinoCodeConfig,
    req: &UpdateConfigRequest,
    canonical_root: Option<String>,
) -> Result<(), ApiError> {
    // 先完成全部校验：任何一项失败都不得留下已应用的字段。
    // R17-BUG-005: context_window 下限防止 0 值触发 TokenBudget 除零 panic。
    if let Some(window) = req.context_window {
        if window < 1000 {
            return Err(ApiError::bad_request(
                "context_window 最小为 1000，防止 TokenBudget 计算异常",
            ));
        }
    }

    if let Some(provider) = &req.default_provider {
        config.general.default_provider = provider.clone();
    }
    if let Some(model) = &req.default_model {
        config.general.default_model = model.clone();
    }
    if let Some(window) = req.context_window {
        config.general.context_window = window;
    }
    if let Some(canonical) = canonical_root {
        config.general.project_root = Some(canonical);
    }
    if let Some(enabled) = req.network_enabled {
        config.sandbox.network_enabled = enabled;
    }
    if let Some(strict) = req.strict_mode {
        config.sandbox.strict_mode = strict;
    }
    Ok(())
}

/// 初始化配置
///
/// POST /api/config/init
pub async fn init_config(State(_): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    // R13-DEEP-010: 移除不必要的读锁。
    // SinoCodeConfig::init() 是静态方法，不读取 state.config 内容，
    // 持有读锁会在同步文件 I/O 期间阻塞所有 config 写请求（如 update_config、
    // switch_model）和读请求，无任何保护作用。
    match sinocode_core::config::SinoCodeConfig::init() {
        Ok(path) => {
            tracing::info!("配置文件已初始化: {:?}", path);
            Ok(Json(serde_json::json!({
                "success": true,
                "message": format!("配置文件已创建: {:?}", path)
            })))
        }
        Err(_) => {
            // 配置文件已存在
            Err(ApiError::config_already_exists())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_request(context_window: Option<usize>) -> UpdateConfigRequest {
        UpdateConfigRequest {
            default_provider: Some("probe-provider".to_string()),
            default_model: Some("probe-model".to_string()),
            context_window,
            project_root: None,
            network_enabled: Some(true),
            strict_mode: Some(true),
        }
    }

    /// 校验失败必须整体不生效。
    ///
    /// 曾经的问题：`context_window < 1000` 的检查夹在赋值中间，返回 400 时前面的
    /// `default_provider` / `default_model` 已写进内存，导致“请求失败但配置变了”。
    #[test]
    fn invalid_context_window_leaves_config_untouched() {
        let mut config = sinocode_core::SinoCodeConfig::default();
        let before = config.clone();

        let result = apply_update(&mut config, &sample_request(Some(10)), None);

        assert!(result.is_err(), "超小 context_window 应被拒绝");
        assert_eq!(
            config.general.default_provider,
            before.general.default_provider
        );
        assert_eq!(config.general.default_model, before.general.default_model);
        assert_eq!(config.general.context_window, before.general.context_window);
        assert_eq!(
            config.sandbox.network_enabled,
            before.sandbox.network_enabled
        );
        assert_eq!(config.sandbox.strict_mode, before.sandbox.strict_mode);
    }

    /// 合法请求正常应用全部字段
    #[test]
    fn valid_update_is_applied() {
        let mut config = sinocode_core::SinoCodeConfig::default();

        apply_update(&mut config, &sample_request(Some(8000)), None).unwrap();

        assert_eq!(config.general.default_provider, "probe-provider");
        assert_eq!(config.general.default_model, "probe-model");
        assert_eq!(config.general.context_window, 8000);
        assert!(config.sandbox.network_enabled);
        assert!(config.sandbox.strict_mode);
    }
}
