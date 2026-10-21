//! =============================================================================
//! Magpie 网关命令（Tauri）
//! =============================================================================
//!
//! 与 CLI 的 `sinocode provider magpie ...` 共用 `sinocode_core::magpie` 的
//! 纯编排逻辑，避免两边行为漂移。
//!
//! 每个命令的落盘流程统一为：`config_save_mutex` 串行化 → 改内存配置 →
//! save → 释放锁 → rebuild_router。与既有 provider 命令保持一致。

use std::sync::Arc;

use sinocode_core::magpie::{self, MagpieStatus};

use crate::AppState;

/// 当前 Magpie 状态（探测 + 已保存配置）
#[tauri::command]
pub(crate) async fn magpie_status(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<MagpieStatus, String> {
    // 先克隆配置再 await 探测：不能持着读锁跨网络请求，否则会阻塞所有配置写入
    let snapshot = state.config.read().await.clone();
    Ok(magpie::status(&snapshot).await)
}

/// 接入 Magpie
///
/// `models` 为空时自动从 `/v1/models` 拉取完整目录；传入则使用给定列表。
#[tauri::command]
pub(crate) async fn magpie_connect(
    state: tauri::State<'_, Arc<AppState>>,
    models: Option<Vec<String>>,
) -> Result<MagpieStatus, String> {
    let detection = magpie::detect().await;
    if !detection.detected {
        return Err(detection.error.unwrap_or_else(|| {
            "未检测到 Magpie，请先启动 Magpie（magpie serve 或桌面端）".to_string()
        }));
    }

    let models = match models.filter(|m| !m.is_empty()) {
        Some(m) => m,
        None => magpie::fetch_models(&detection.base_url).await?,
    };

    {
        let _save_guard = state.config_save_mutex.lock().await;
        let mut config = state.config.write().await;
        magpie::configure(&mut config, &detection.base_url, models)?;
        config.save().map_err(|e| format!("保存配置失败: {}", e))?;
    }

    state.rebuild_router().await;
    let snapshot = state.config.read().await.clone();
    Ok(magpie::status(&snapshot).await)
}

/// 断开 Magpie，并还原接入前的默认 provider/model
#[tauri::command]
pub(crate) async fn magpie_disconnect(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<MagpieStatus, String> {
    let changed = {
        let _save_guard = state.config_save_mutex.lock().await;
        let mut config = state.config.write().await;
        let changed = magpie::disconnect(&mut config)?;
        config.save().map_err(|e| format!("保存配置失败: {}", e))?;
        changed
    };
    if !changed {
        return Err("当前未接入 Magpie".to_string());
    }

    state.rebuild_router().await;
    let snapshot = state.config.read().await.clone();
    Ok(magpie::status(&snapshot).await)
}

/// 刷新 Magpie 模型目录
///
/// 保留用户当前选中的模型（仍在目录中时），返回最新的模型列表。
#[tauri::command]
pub(crate) async fn magpie_refresh_models(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    let configured = {
        let config = state.config.read().await;
        magpie::is_configured(&config)
    };
    if !configured {
        return Err("当前未接入 Magpie".to_string());
    }

    let detection = magpie::detect().await;
    let base_url = if detection.detected {
        detection.base_url
    } else {
        let saved_base_url = {
            let config = state.config.read().await;
            magpie::entry(&config).and_then(|e| e.base_url.clone())
        };
        saved_base_url.ok_or_else(|| {
            detection
                .error
                .clone()
                .unwrap_or_else(|| "未检测到 Magpie".to_string())
        })?
    };

    let models = magpie::fetch_models(&base_url).await?;

    let applied = {
        let _save_guard = state.config_save_mutex.lock().await;
        let mut config = state.config.write().await;
        let applied = magpie::apply_models(&mut config, models)?;
        config.save().map_err(|e| format!("保存配置失败: {}", e))?;
        applied
    };

    state.rebuild_router().await;
    Ok(applied)
}

/// 选择 Magpie 下的默认模型（并确保 Magpie 是默认 provider）
#[tauri::command]
pub(crate) async fn magpie_select_model(
    state: tauri::State<'_, Arc<AppState>>,
    model: String,
) -> Result<(), String> {
    {
        let _save_guard = state.config_save_mutex.lock().await;
        let mut config = state.config.write().await;
        magpie::select_model(&mut config, &model)?;
        // 用户在 Magpie 卡片里选模型，语义就是「用 Magpie 这个 provider」
        config.general.default_provider = magpie::MAGPIE_PROVIDER_NAME.to_string();
        config.general.default_model = model.clone();
        config.save().map_err(|e| format!("保存配置失败: {}", e))?;
    }

    state.rebuild_router().await;
    Ok(())
}

/// 获取 Magpie 的配置文件路径（仅用于界面提示，不会写入）
#[tauri::command]
pub(crate) fn magpie_settings_path() -> Option<String> {
    magpie::settings_path().map(|p| p.to_string_lossy().to_string())
}
