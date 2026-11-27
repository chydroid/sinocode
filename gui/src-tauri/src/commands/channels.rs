// =============================================================================
// Tauri Commands - 消息渠道（Webhook 机器人）
// =============================================================================

use std::sync::Arc;

use tauri::State;

use crate::AppState;

/// 测试单个渠道：用当前填写的 Webhook 发一条探测消息（不写配置）。
#[tauri::command]
pub(crate) async fn message_channel_test(
    channel: String,
    webhook: String,
    probe_text: Option<String>,
) -> Result<String, String> {
    let kind = crate::message_channels::ChannelKind::parse(&channel)
        .ok_or_else(|| format!("未知消息渠道: {channel}"))?;
    let text = probe_text.unwrap_or_else(|| "SinoCode 消息渠道测试".to_string());
    crate::message_channels::send_text(kind, &webhook, &text).await
}

/// 用已保存且启用的渠道群发一条消息（任务完成通知复用同一路径）。
#[tauri::command]
pub(crate) async fn message_channel_notify(
    state: State<'_, Arc<AppState>>,
    text: String,
) -> Result<usize, String> {
    let targets = {
        let config = state.config.read().await;
        crate::message_channels::ChannelTarget::from_config(&config)
    };
    Ok(crate::message_channels::notify_targets(targets, &text).await)
}
