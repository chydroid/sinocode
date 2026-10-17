// =============================================================================
// Tauri Commands - feishu notifications
// =============================================================================

use std::sync::Arc;

use crate::AppState;

#[tauri::command]
pub(crate) async fn feishu_test_connection(
    app_id: String,
    app_secret: String,
) -> Result<String, String> {
    crate::feishu::test_connection(&app_id, &app_secret).await
}

#[tauri::command]
pub(crate) async fn feishu_last_sender_open_id(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Option<String>, String> {
    Ok(state.feishu_bridge.last_sender_open_id().await)
}

#[tauri::command]
pub(crate) async fn feishu_send_test_message(
    state: tauri::State<'_, Arc<AppState>>,
    probe_text: Option<String>,
) -> Result<String, String> {
    let cfg = state.config.read().await;
    let fc = crate::feishu::FeishuConfig {
        enabled: cfg.general.feishu_enabled,
        app_id: cfg.general.feishu_app_id.clone(),
        app_secret: cfg.general.feishu_app_secret.clone(),
        target_open_id: cfg.general.feishu_target_open_id.clone(),
        timeout_minutes: cfg.general.feishu_timeout_minutes,
    };
    drop(cfg);
    if !fc.enabled {
        return Err("feishu disabled".to_string());
    }
    if fc.app_id.is_empty() || fc.app_secret.is_empty() {
        return Err("app_id/app_secret missing".to_string());
    }
    if fc.target_open_id.is_empty() {
        return Err("target open_id/chat_id missing".to_string());
    }
    if state.feishu_bridge.client.read().await.is_none() {
        state
            .feishu_bridge
            .rebuild_client(&fc.app_id, &fc.app_secret)
            .await;
    }
    state
        .feishu_bridge
        .test_send(&probe_text.unwrap_or_else(|| "test from SinoCode".to_string()))
        .await
}

// Helper: feishu ask_user timeout card JSON
#[allow(dead_code)]
pub(crate) fn feishu_timeout_card_json(call_id: &str, prompt: &str) -> String {
    let prompt_short = if prompt.chars().count() > 500 {
        format!("{}...", prompt.chars().take(500).collect::<String>())
    } else {
        prompt.to_string()
    };
    serde_json::json!({
        "config": { "wide_screen_mode": true },
        "header": {
            "title": { "tag": "plain_text", "content": "⏰ SinoCode 等待你的回复" },
            "template": "orange"
        },
        "elements": [
            { "tag": "div", "text": { "tag": "lark_md", "content": "**ask_user 等待超时，请直接回复本消息以继续 Agent 执行**" } },
            { "tag": "div", "text": { "tag": "lark_md", "content": format!("> {}", prompt_short) } },
            { "tag": "note", "elements": [ { "tag": "plain_text", "content": format!("call_id: {} | reply below to resume", call_id) } ] }
        ]
    }).to_string()
}
