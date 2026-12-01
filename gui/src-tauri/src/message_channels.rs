// =============================================================================
// SinoCode GUI - 消息渠道（Webhook 机器人）
// =============================================================================
// 飞书走独立 SDK 长连接；钉钉 / 企业微信 / 微信 ClawBot 走群机器人 Webhook：
// 同构的 text 消息体 `{"msgtype":"text","text":{"content":...}}`，无需公网回调。
// 未启用或 Webhook 为空时静默跳过，不让通知失败影响主任务。
// =============================================================================

use std::time::Duration;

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
    // Webhook 服务端无响应时必须有界，否则通知循环会挂住整个事件消费任务。
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;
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

/// 已启用渠道的发送目标（拥有 webhook 字符串，避免在 async 里持有配置读锁）。
pub struct ChannelTarget {
    pub kind: ChannelKind,
    pub webhook: String,
}

impl ChannelTarget {
    /// 从配置快照中提取启用的渠道；调用方 clone 后应释放配置锁再发送。
    pub fn from_config(config: &sinocode_core::config::SinoCodeConfig) -> Vec<Self> {
        let general = &config.general;
        [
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
        ]
        .into_iter()
        .filter(|(_, enabled, _)| *enabled)
        .map(|(kind, _, webhook)| ChannelTarget {
            kind,
            webhook: webhook.clone(),
        })
        .collect()
    }
}

/// 向已提取的目标群发文本；**不阻塞调用方**，返回已排队的发送数。
///
/// 串行 `await` 会让三条 webhook 各自用满 10s 超时，直接卡住 GUI 事件排空
/// 循环（完成通知就发在这一路径上）。这里把每条发送交给运行时后台任务，
/// 单条仍有 10s 总超时兜底；调用方无需等待，事件循环只承担一次 spawn 开销。
///
/// DSH core/bot.ts:814-847：发送失败按 retryable/rate-limit 退避重试最多 3 次，
/// 避免临时网络抖动导致通知丢失。
const WEBHOOK_MAX_RETRIES: u32 = 3;

/// webhook 重试退避：翻倍，封顶 4s（DSH core/bot.ts:814-847）。
fn next_webhook_backoff(current: Duration) -> Duration {
    (current * 2).min(Duration::from_secs(4))
}

/// 带退避重试的 webhook 发送：首次失败后按 500ms 起指数退避（封顶 4s）重试。
async fn send_text_with_retry(kind: ChannelKind, webhook: &str, text: &str) {
    let mut attempt: u32 = 0;
    let mut backoff = Duration::from_millis(500);
    loop {
        match send_text(kind, webhook, text).await {
            Ok(_) => return,
            Err(e) => {
                attempt += 1;
                if attempt >= WEBHOOK_MAX_RETRIES {
                    tracing::warn!(
                        "[message_channels] {} 发送失败（已重试 {} 次，放弃）: {e}",
                        kind.label(),
                        attempt - 1
                    );
                    return;
                }
                tracing::warn!(
                    "[message_channels] {} 发送失败（第 {} 次），{:?} 后重试: {e}",
                    kind.label(),
                    attempt,
                    backoff
                );
                tokio::time::sleep(backoff).await;
                backoff = next_webhook_backoff(backoff);
            }
        }
    }
}

pub fn notify_targets(targets: Vec<ChannelTarget>, text: &str) -> usize {
    let scheduled = targets.len();
    for target in targets {
        let text = text.to_string();
        tokio::spawn(async move {
            send_text_with_retry(target.kind, &target.webhook, &text).await;
        });
    }
    scheduled
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 接线回归：webhook 重试退避必须翻倍并封顶 4s（生产 send_text_with_retry 调用）。
    #[test]
    fn webhook_backoff_doubles_and_caps() {
        assert_eq!(
            next_webhook_backoff(Duration::from_millis(500)),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_webhook_backoff(Duration::from_secs(2)),
            Duration::from_secs(4)
        );
        assert_eq!(
            next_webhook_backoff(Duration::from_secs(4)),
            Duration::from_secs(4)
        );
    }

    /// 接线回归：重试上限常量与 DSH core/bot.ts 一致（最多 3 次尝试）。
    #[test]
    fn webhook_max_retries_is_three() {
        assert_eq!(WEBHOOK_MAX_RETRIES, 3);
    }
}
