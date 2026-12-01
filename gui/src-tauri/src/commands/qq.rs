// =============================================================================
// Tauri Commands - QQ 官方机器人通知
// =============================================================================

use std::sync::Arc;

use crate::AppState;

#[tauri::command]
pub(crate) async fn qq_test_connection(
    app_id: String,
    app_secret: String,
) -> Result<String, String> {
    crate::qq::test_connection(&app_id, &app_secret).await
}

#[tauri::command]
pub(crate) async fn qq_last_sender_open_id(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    Ok(state.qq_bridge.last_sender_open_id().await)
}

#[tauri::command]
pub(crate) async fn qq_send_test_message(
    state: tauri::State<'_, Arc<AppState>>,
    probe_text: Option<String>,
) -> Result<String, String> {
    let cfg = state.config.read().await;
    let qc = crate::qq::QQConfig {
        enabled: cfg.general.qq_enabled,
        app_id: cfg.general.qq_app_id.clone(),
        app_secret: cfg.general.qq_app_secret.clone(),
        timeout_minutes: 30,
    };
    drop(cfg);
    if !qc.enabled {
        return Err("qq disabled".to_string());
    }
    if qc.app_id.is_empty() || qc.app_secret.is_empty() {
        return Err("app_id/app_secret missing".to_string());
    }
    state
        .qq_bridge
        .test_send(&probe_text.unwrap_or_else(|| "test from SinoCode".to_string()))
        .await
}
