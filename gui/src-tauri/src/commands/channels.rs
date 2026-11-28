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

/// 启动某个渠道的真实连接（凭证来自当前配置）。
#[tauri::command]
pub(crate) async fn message_channel_connect(
    state: State<'_, Arc<AppState>>,
    channel: String,
) -> Result<String, String> {
    let config = state.config.read().await;
    let general = &config.general;
    let result = match channel.as_str() {
        "dingtalk" => {
            crate::channel_connectors::start_dingtalk(
                &general.dingtalk_client_id,
                &general.dingtalk_client_secret,
            )
            .await
        }
        "wecom" => {
            crate::channel_connectors::start_wecom(&general.wecom_bot_id, &general.wecom_bot_secret)
                .await
        }
        "clawbot" => crate::channel_connectors::start_clawbot(&general.clawbot_credentials).await,
        other => return Err(format!("未知消息渠道: {other}")),
    };
    result.map(|_| format!("{channel} 已连接"))
}

#[tauri::command]
pub(crate) async fn message_channel_disconnect() -> Result<(), String> {
    crate::channel_connectors::manager().disconnect_all().await;
    Ok(())
}

#[tauri::command]
pub(crate) async fn message_channel_status(
) -> Result<crate::channel_connectors::ConnectorStatus, String> {
    Ok(crate::channel_connectors::manager().status().await)
}

#[tauri::command]
pub(crate) async fn clawbot_start_login(app_handle: tauri::AppHandle) -> Result<String, String> {
    crate::channel_connectors::clawbot_start_login(app_handle).await
}

/// 用已保存且启用的渠道群发一条消息（任务完成通知复用同一路径）。
///
/// 返回**已排队**的渠道数（不是"已成功送达"数）：`notify_targets` 把每条发送
/// 交给后台任务，以不阻塞 GUI 事件循环，单条失败只写日志。调用方不得用该值
/// 判断投递成败——需要确认结果时看日志或各渠道侧的送达回执。
#[tauri::command]
pub(crate) async fn message_channel_notify(
    state: State<'_, Arc<AppState>>,
    text: String,
) -> Result<usize, String> {
    let targets = {
        let config = state.config.read().await;
        crate::message_channels::ChannelTarget::from_config(&config)
    };
    Ok(crate::message_channels::notify_targets(targets, &text))
}
