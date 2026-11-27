// =============================================================================
// SinoCode GUI - 消息渠道（Webhook 机器人）
// =============================================================================
// 飞书走独立 SDK 长连接；钉钉 / 企业微信 / 微信 ClawBot 走群机器人 Webhook：
// 同构的 text 消息体 `{"msgtype":"text","text":{"content":...}}`，无需公网回调。
// 未启用或 Webhook 为空时静默跳过，不让通知失败影响主任务。
// =============================================================================

use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    DingTalk,
    WeCom,
    ClawBot,
}

impl ChannelKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "dingtalk" => Some(Self::DingTalk),
            "wecom" => Some(Self::WeCom),
            "clawbot" => Some(Self::ClawBot),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DingTalk => "钉钉机器人",
            Self::WeCom => "企业微信机器人",
            Self::ClawBot => "微信 ClawBot",
        }
    }
}

/// 向单个 Webhook 发送文本消息。
pub async fn send_text(kind: ChannelKind, webhook: &str, text: &str) -> Result<String, String> {
    if webhook.trim().is_empty() {
        return Err("Webhook 地址为空".to_string());
    }
    let lower = webhook.trim().to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://127.0.0.1") {
        return Err("Webhook 地址必须使用 HTTPS".to_string());
    }
    let client = reqwest::Client::new();
    let response = client
        .post(webhook)
        .json(&json!({ "msgtype": "text", "text": { "content": text } }))
        .send()
        .await
        .map_err(|e| format!("{}请求失败: {e}", kind.label()))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .unwrap_or_else(|_| json!({ "raw": "non-json response" }));
    // 钉钉/企微用 errcode=0 表示成功；其它渠道只要 2xx 即视为送达。
    let errcode = body.get("errcode").and_then(Value::as_i64).unwrap_or(0);
    if errcode != 0 {
        return Err(format!(
            "{}返回错误 {errcode}: {}",
            kind.label(),
            body.get("errmsg").and_then(Value::as_str).unwrap_or("")
        ));
    }
    if !status.is_success() {
        return Err(format!("{}返回 HTTP {status}", kind.label()));
    }
    Ok(format!("{}已发送", kind.label()))
}

/// 读取配置并向所有已启用的 Webhook 渠道群发文本；返回成功渠道数。
pub async fn notify_enabled(config: &sinocode_core::config::SinoCodeConfig, text: &str) -> usize {
    let general = &config.general;
    let targets: [(ChannelKind, bool, &str); 3] = [
        (
            ChannelKind::DingTalk,
            general.dingtalk_enabled,
            &general.dingtalk_webhook,
        ),
        (
            ChannelKind::WeCom,
            general.wecom_enabled,
            &general.wecom_webhook,
        ),
        (
            ChannelKind::ClawBot,
            general.clawbot_enabled,
            &general.clawbot_webhook,
        ),
    ];
    let mut sent = 0usize;
    for (kind, enabled, webhook) in targets {
        if !enabled {
            continue;
        }
        match send_text(kind, webhook, text).await {
            Ok(_) => sent += 1,
            Err(e) => tracing::warn!("[message_channels] {} 发送失败: {e}", kind.label()),
        }
    }
    sent
}
