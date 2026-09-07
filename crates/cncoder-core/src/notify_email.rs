// =============================================================================
// CnCoder Core - Email 通知
// =============================================================================
// 借鉴 jcode `jcode-notify-email`：
// - 任务完成通知
// - 错误告警通知
// - 自定义通知模板
// - 支持 SMTP 发送
// =============================================================================

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::OnceLock;
use tokio::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

// =============================================================================
// 通知类型
// =============================================================================

/// 通知类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum NotificationType {
    /// 任务完成
    TaskCompleted,
    /// 任务失败
    TaskFailed,
    /// 错误告警
    ErrorAlert,
    /// Overnight 任务完成
    OvernightComplete,
    /// 更新可用
    UpdateAvailable,
    /// 每日摘要
    DailySummary,
    /// 自定义
    Custom,
}

impl NotificationType {
    /// 获取通知类型的显示名称
    pub fn display_name(&self) -> &str {
        match self {
            NotificationType::TaskCompleted => "任务完成",
            NotificationType::TaskFailed => "任务失败",
            NotificationType::ErrorAlert => "错误告警",
            NotificationType::OvernightComplete => "Overnight 完成",
            NotificationType::UpdateAvailable => "更新可用",
            NotificationType::DailySummary => "每日摘要",
            NotificationType::Custom => "自定义通知",
        }
    }
}

// =============================================================================
// 通知优先级
// =============================================================================

/// 通知优先级
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum NotificationPriority {
    Low = 0,
    Normal = 1,
    High = 2,
    Critical = 3,
}

// =============================================================================
// 通知状态
// =============================================================================

/// 通知发送状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum NotificationStatus {
    Pending,
    Sending,
    Sent,
    Failed,
}

// =============================================================================
// Email 配置
// =============================================================================

/// Email 通知配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailConfig {
    /// SMTP 服务器地址
    pub smtp_host: String,
    /// SMTP 端口
    pub smtp_port: u16,
    /// 发件人邮箱
    pub from_email: String,
    /// 发件人名称
    pub from_name: String,
    /// SMTP 用户名
    pub username: String,
    /// SMTP 密码
    pub password: String,
    /// 是否启用 TLS
    #[serde(default = "default_true")]
    pub use_tls: bool,
    /// 默认收件人列表
    #[serde(default)]
    pub default_recipients: Vec<String>,
    /// 是否启用通知
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 通知类型过滤
    #[serde(default)]
    pub notify_on: Vec<NotificationType>,
}

fn default_true() -> bool {
    true
}

impl Default for EmailConfig {
    fn default() -> Self {
        Self {
            smtp_host: String::new(),
            smtp_port: 587,
            from_email: String::new(),
            from_name: "CnCoder".to_string(),
            username: String::new(),
            password: String::new(),
            use_tls: true,
            default_recipients: Vec::new(),
            enabled: false,
            notify_on: vec![
                NotificationType::TaskCompleted,
                NotificationType::TaskFailed,
                NotificationType::ErrorAlert,
            ],
        }
    }
}

impl EmailConfig {
    /// 检查配置是否有效
    pub fn is_valid(&self) -> bool {
        !self.smtp_host.is_empty()
            && !self.from_email.is_empty()
            && !self.username.is_empty()
            && !self.password.is_empty()
    }

    /// 检查是否应发送指定类型的通知
    pub fn should_notify(&self, notification_type: NotificationType) -> bool {
        if !self.enabled {
            return false;
        }
        self.notify_on.is_empty() || self.notify_on.contains(&notification_type)
    }
}

// =============================================================================
// Email 通知
// =============================================================================

/// Email 通知
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailNotification {
    /// 通知 ID
    pub id: String,
    /// 通知类型
    pub notification_type: NotificationType,
    /// 收件人列表
    pub recipients: Vec<String>,
    /// 邮件主题
    pub subject: String,
    /// 邮件正文（纯文本）
    pub body_text: String,
    /// 邮件正文（HTML）
    pub body_html: Option<String>,
    /// 优先级
    pub priority: NotificationPriority,
    /// 创建时间
    pub created_at: String,
    /// 发送状态
    pub status: NotificationStatus,
}

impl EmailNotification {
    /// 创建新的通知
    pub fn new(
        notification_type: NotificationType,
        recipients: Vec<String>,
        subject: String,
        body_text: String,
        priority: NotificationPriority,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            notification_type,
            recipients,
            subject,
            body_text,
            body_html: None,
            priority,
            created_at: Utc::now().to_rfc3339(),
            status: NotificationStatus::Pending,
        }
    }

    /// 设置 HTML 正文
    pub fn with_html(mut self, body_html: String) -> Self {
        self.body_html = Some(body_html);
        self
    }
}

// =============================================================================
// 统计信息
// =============================================================================

/// Email 通知统计信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailStats {
    pub total_sent: u64,
    pub total_failed: u64,
    pub pending: usize,
    pub success_rate: f64,
}

// =============================================================================
// 邮件模板
// =============================================================================

/// 邮件模板构建器
struct EmailTemplate;

impl EmailTemplate {
    /// 构建 HTML 邮件模板
    fn build_html(
        title: &str,
        notification_type: &str,
        body: &str,
        priority: &str,
        timestamp: &str,
    ) -> String {
        let priority_color = match priority {
            "CRITICAL" => "#dc3545",
            "HIGH" => "#fd7e14",
            "NORMAL" => "#0d6efd",
            _ => "#6c757d",
        };

        format!(
            r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; margin: 0; padding: 0; background-color: #f5f5f5; }}
        .container {{ max-width: 600px; margin: 20px auto; background: #ffffff; border-radius: 8px; box-shadow: 0 2px 8px rgba(0,0,0,0.1); }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 24px; border-radius: 8px 8px 0 0; }}
        .header h1 {{ margin: 0; font-size: 20px; }}
        .meta {{ padding: 16px 24px; border-bottom: 1px solid #eee; }}
        .meta-item {{ display: inline-block; margin-right: 16px; font-size: 13px; color: #666; }}
        .badge {{ display: inline-block; padding: 2px 8px; border-radius: 4px; font-size: 12px; font-weight: 600; color: white; background-color: {}; }}
        .content {{ padding: 24px; }}
        .content pre {{ background: #f8f9fa; padding: 16px; border-radius: 4px; overflow-x: auto; font-size: 13px; line-height: 1.5; white-space: pre-wrap; word-wrap: break-word; }}
        .footer {{ padding: 16px 24px; border-top: 1px solid #eee; font-size: 12px; color: #999; text-align: center; }}
    </style>
</head>
<body>
    <div class="container">
        <div class="header">
            <h1>{title}</h1>
        </div>
        <div class="meta">
            <span class="meta-item">类型: {notification_type}</span>
            <span class="meta-item"><span class="badge">{priority}</span></span>
            <span class="meta-item">时间: {timestamp}</span>
        </div>
        <div class="content">
            <pre>{body}</pre>
        </div>
        <div class="footer">
            <p>此邮件由 CnCoder 自动发送，请勿回复。</p>
        </div>
    </div>
</body>
</html>"#,
            priority_color
        )
    }
}

// =============================================================================
// SMTP 客户端
// =============================================================================

/// SMTP 发送结果
#[derive(Debug)]
struct SmtpResult {
    success: bool,
    message: String,
}

/// 基础 SMTP 客户端（使用 tokio TCP 实现）
///
/// 实现基本的 SMTP 协议：EHLO → STARTTLS（可选）→ AUTH LOGIN → MAIL FROM → RCPT TO → DATA → QUIT
struct SmtpClient {
    host: String,
    port: u16,
    username: String,
    password: String,
    use_tls: bool,
}

impl SmtpClient {
    fn new(config: &EmailConfig) -> Self {
        Self {
            host: config.smtp_host.clone(),
            port: config.smtp_port,
            username: config.username.clone(),
            password: config.password.clone(),
            use_tls: config.use_tls,
        }
    }

    /// 发送邮件
    async fn send(
        &self,
        from_email: &str,
        from_name: &str,
        recipients: &[String],
        subject: &str,
        body_text: &str,
        body_html: Option<&str>,
    ) -> SmtpResult {
        let addr = format!("{}:{}", self.host, self.port);
        let stream = match TcpStream::connect(&addr).await {
            Ok(s) => s,
            Err(e) => {
                return SmtpResult {
                    success: false,
                    message: format!("SMTP 连接失败 ({}): {}", addr, e),
                };
            }
        };

        let mut conn = SmtpConnection::new(stream);

        // 读取服务器问候
        if let Err(e) = conn.read_response(220).await {
            return SmtpResult {
                success: false,
                message: format!("SMTP 服务器问候异常: {}", e),
            };
        }

        // EHLO
        if let Err(e) = conn.send_command("EHLO cncoder.local").await {
            return SmtpResult {
                success: false,
                message: format!("EHLO 失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(250).await {
            return SmtpResult {
                success: false,
                message: format!("EHLO 响应异常: {}", e),
            };
        }

        // STARTTLS（如果启用）
        if self.use_tls {
            if let Err(e) = conn.send_command("STARTTLS").await {
                return SmtpResult {
                    success: false,
                    message: format!("STARTTLS 命令失败: {}", e),
                };
            }
            if let Err(e) = conn.read_response(220).await {
                return SmtpResult {
                    success: false,
                    message: format!("STARTTLS 响应异常: {}", e),
                };
            }
            // R13-NOTIFY-002 修复：此客户端仅发送 STARTTLS 命令却从未真正升级为
            // TLS 连接，接着仍用明文 socket 发送 AUTH LOGIN 的 base64 凭据，
            // 在 `use_tls=true`（默认）下会静默泄露 SMTP 用户名/密码。
            // 这里不依赖额外 TLS 库，改为显式失败，避免明文泄露凭据。
            return SmtpResult {
                success: false,
                message: "此 SMTP 客户端未实现真正的 TLS 握手（send 仅发送 STARTTLS 而不升级连接），为避免明文泄露凭据已中止。请配置禁用 TLS（use_tls=false）或改用支持真实 TLS 的 SMTP 实现。".to_string(),
            };
        }

        // AUTH LOGIN
        if let Err(e) = conn.send_command("AUTH LOGIN").await {
            return SmtpResult {
                success: false,
                message: format!("AUTH LOGIN 失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(334).await {
            return SmtpResult {
                success: false,
                message: format!("AUTH LOGIN 响应异常: {}", e),
            };
        }

        // 发送用户名（base64）
        let encoded_username = base64_encode(&self.username);
        if let Err(e) = conn.send_raw(&encoded_username).await {
            return SmtpResult {
                success: false,
                message: format!("发送用户名失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(334).await {
            return SmtpResult {
                success: false,
                message: format!("用户名验证失败: {}", e),
            };
        }

        // 发送密码（base64）
        let encoded_password = base64_encode(&self.password);
        if let Err(e) = conn.send_raw(&encoded_password).await {
            return SmtpResult {
                success: false,
                message: format!("发送密码失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(235).await {
            return SmtpResult {
                success: false,
                message: format!("认证失败: {}", e),
            };
        }

        // MAIL FROM
        let mail_from = format!("MAIL FROM:<{}>", from_email);
        if let Err(e) = conn.send_command(&mail_from).await {
            return SmtpResult {
                success: false,
                message: format!("MAIL FROM 失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(250).await {
            return SmtpResult {
                success: false,
                message: format!("MAIL FROM 被拒绝: {}", e),
            };
        }

        // RCPT TO（每个收件人）
        let mut valid_recipients = Vec::new();
        for recipient in recipients {
            let rcpt_to = format!("RCPT TO:<{}>", recipient);
            if let Err(e) = conn.send_command(&rcpt_to).await {
                warn!("RCPT TO 失败 ({}): {}", recipient, e);
                continue;
            }
            match conn.read_response_multi(&[250, 251]).await {
                Ok(_) => valid_recipients.push(recipient.clone()),
                Err(e) => warn!("收件人被拒绝 ({}): {}", recipient, e),
            }
        }

        if valid_recipients.is_empty() {
            return SmtpResult {
                success: false,
                message: "所有收件人均被拒绝".to_string(),
            };
        }

        // DATA
        if let Err(e) = conn.send_command("DATA").await {
            return SmtpResult {
                success: false,
                message: format!("DATA 命令失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(354).await {
            return SmtpResult {
                success: false,
                message: format!("DATA 未就绪: {}", e),
            };
        }

        // 构建并发送邮件内容
        let mime_content = build_mime_message(
            from_email,
            from_name,
            &valid_recipients,
            subject,
            body_text,
            body_html,
        );
        // R13-NOTIFY-001 修复：SMTP DATA 阶段未做 dot-stuffing。按 RFC 5321，
        // 以 "." 开头的行会被服务器当作正文结束标记（`\r\n.\r\n`）处理，
        // 导致邮件正文被静默截断。此处对 MIME 内容做行级 dot-stuffing 后再发送。
        let mime_content = dot_stuff(&mime_content);
        if let Err(e) = conn.send_raw(&mime_content).await {
            return SmtpResult {
                success: false,
                message: format!("发送邮件内容失败: {}", e),
            };
        }
        // 发送结束标记
        if let Err(e) = conn.send_raw("\r\n.").await {
            return SmtpResult {
                success: false,
                message: format!("发送结束标记失败: {}", e),
            };
        }
        if let Err(e) = conn.read_response(250).await {
            return SmtpResult {
                success: false,
                message: format!("邮件发送失败: {}", e),
            };
        }

        // QUIT
        let _ = conn.send_command("QUIT").await;
        let _ = conn.read_response(221).await;

        SmtpResult {
            success: true,
            message: format!("邮件发送成功，{} 个收件人", valid_recipients.len()),
        }
    }
}

/// SMTP 连接封装
struct SmtpConnection {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl SmtpConnection {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            buf: vec![0u8; 4096],
        }
    }

    /// 发送命令（自动追加 \r\n）
    async fn send_command(&mut self, command: &str) -> Result<(), String> {
        let data = format!("{}\r\n", command);
        self.stream
            .write_all(data.as_bytes())
            .await
            .map_err(|e| format!("写入失败: {}", e))
    }

    /// 发送原始数据（用于 base64 和邮件内容）
    async fn send_raw(&mut self, data: &str) -> Result<(), String> {
        let data = format!("{}\r\n", data);
        self.stream
            .write_all(data.as_bytes())
            .await
            .map_err(|e| format!("写入失败: {}", e))
    }

    /// 读取响应并检查状态码
    async fn read_response(&mut self, expected_code: u16) -> Result<String, String> {
        let response = self.read_line().await?;
        let code = parse_smtp_code(&response);
        if code == expected_code {
            Ok(response)
        } else {
            Err(format!("期望状态码 {}，实际收到 {}: {}", expected_code, code, response.trim()))
        }
    }

    /// 读取响应并检查是否为多个可能的代码之一
    async fn read_response_multi(&mut self, expected_codes: &[u16]) -> Result<String, String> {
        let response = self.read_line().await?;
        let code = parse_smtp_code(&response);
        if expected_codes.contains(&code) {
            Ok(response)
        } else {
            Err(format!(
                "期望状态码 {:?}，实际收到 {}: {}",
                expected_codes,
                code,
                response.trim()
            ))
        }
    }

    /// 读取一行 SMTP 响应（处理多行响应）
    async fn read_line(&mut self) -> Result<String, String> {
        let mut result = String::new();
        loop {
            let n = self
                .stream
                .read(&mut self.buf)
                .await
                .map_err(|e| format!("读取失败: {}", e))?;
            if n == 0 {
                return Err("连接已关闭".to_string());
            }
            result.push_str(&String::from_utf8_lossy(&self.buf[..n]));
            if result.ends_with('\n') {
                // 检查是否为多行响应的最后一行
                // 多行响应格式: "250-xxx\r\n...250 yyy\r\n"
                // 最后一行特征是: 状态码后面跟空格（不是连字符）
                if result.len() >= 5 {
                    let last_line_start = result.rfind('\n').map(|i| i + 1).unwrap_or(0);
                    if let Some(last_line) = result.get(last_line_start..) {
                        if last_line.len() >= 4
                            && last_line.as_bytes().get(3) == Some(&b' ')
                        {
                            break;
                        }
                    }
                }
                // 如果只有一行或不符合多行特征，也跳出
                if !result.contains("\n-") && !result.contains("\r\n-") {
                    if result.len() >= 5
                        && result.as_bytes().get(3) == Some(&b'-')
                    {
                        // 多行响应但还没有结束，继续读取
                        continue;
                    }
                    break;
                }
                break;
            }
        }
        Ok(result)
    }
}

/// 解析 SMTP 响应状态码
fn parse_smtp_code(response: &str) -> u16 {
    response
        .get(0..3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// 简单的 base64 编码（仅用于 SMTP AUTH，不引入额外依赖）
fn base64_encode(input: &str) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut result = String::new();
    let mut chunks = bytes.chunks(3);

    for chunk in (&mut chunks).take(bytes.len() / 3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk[1] as u32;
        let b2 = chunk[2] as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        result.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
        result.push(CHARS[((n >> 6) & 0x3F) as usize] as char);
        result.push(CHARS[(n & 0x3F) as usize] as char);
    }

    let remainder = bytes.len() % 3;
    if remainder > 0 {
        let start = (bytes.len() / 3) * 3;
        let b0 = bytes[start] as u32;
        let b1 = if remainder > 1 {
            bytes[start + 1] as u32
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8);
        result.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
        if remainder == 2 {
            result.push(CHARS[((n >> 6) & 0x3F) as usize] as char);
        }
        result.push('=');
        if remainder == 1 {
            result.push('=');
        }
    }

    result
}

/// 构建 MIME 格式的邮件消息
fn build_mime_message(
    from_email: &str,
    from_name: &str,
    recipients: &[String],
    subject: &str,
    body_text: &str,
    body_html: Option<&str>,
) -> String {
    let boundary = format!("====cncoder_boundary_{}====", Uuid::new_v4());

    let mut msg = String::new();

    // 邮件头
    msg.push_str(&format!("From: {} <{}>\r\n", from_name, from_email));
    msg.push_str(&format!(
        "To: {}\r\n",
        recipients
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    msg.push_str(&format!("Subject: =?UTF-8?B?{}?=\r\n", base64_encode(subject)));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str(&format!(
        "Content-Type: multipart/alternative; boundary=\"{}\"\r\n",
        boundary
    ));
    msg.push_str("Date: ");
    msg.push_str(&chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S +0000").to_string());
    msg.push_str("\r\n");
    msg.push_str("Message-ID: <");
    msg.push_str(&Uuid::new_v4().to_string());
    msg.push_str("@cncoder>\r\n");
    msg.push_str("\r\n");

    // 纯文本部分
    msg.push_str(&format!("--{}\r\n", boundary));
    msg.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\n");
    msg.push_str("Content-Transfer-Encoding: base64\r\n");
    msg.push_str("\r\n");
    msg.push_str(&wrap_base64(&base64_encode(body_text)));
    msg.push_str("\r\n");

    // HTML 部分（如果有）
    if let Some(html) = body_html {
        msg.push_str(&format!("--{}\r\n", boundary));
        msg.push_str("Content-Type: text/html; charset=\"UTF-8\"\r\n");
        msg.push_str("Content-Transfer-Encoding: base64\r\n");
        msg.push_str("\r\n");
        msg.push_str(&wrap_base64(&base64_encode(html)));
        msg.push_str("\r\n");
    }

    // 结束边界
    msg.push_str(&format!("--{}--\r\n", boundary));

    msg
}

/// 将 base64 字符串按 76 字符换行
fn wrap_base64(input: &str) -> String {
    input
        .as_bytes()
        .chunks(76)
        .map(|chunk| String::from_utf8_lossy(chunk).to_string())
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// SMTP DATA dot-stuffing：在每行行首的 "." 前再补一个 "."。
/// 按 RFC 5321 4.5.2，以 "." 开头的行必须被转义为 ".."，
/// 否则服务器会把该行当作正文结束标记（`\r\n.\r\n`），导致后续正文被截断。
fn dot_stuff(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for line in input.split_inclusive('\n') {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
    }
    out
}

// =============================================================================
// Email 通知器
// =============================================================================

/// 已发送通知历史记录的上限
///
/// `EmailNotifier` 长期运行时会持续把发送成功的通知追加到 `sent_notifications`，
/// 若不设上限将无界增长、持续占用内存。保留最近 `MAX_SENT_HISTORY` 条即可满足
/// 历史查询（`sent_history()`）需求，超出部分按最旧优先裁剪。
const MAX_SENT_HISTORY: usize = 500;

/// Email 通知器
pub struct EmailNotifier {
    config: EmailConfig,
    pending_notifications: VecDeque<EmailNotification>,
    sent_notifications: Vec<EmailNotification>,
    total_sent: u64,
    total_failed: u64,
}

impl EmailNotifier {
    /// 创建新的通知器
    pub fn new(config: EmailConfig) -> Self {
        Self {
            config,
            pending_notifications: VecDeque::new(),
            sent_notifications: Vec::new(),
            total_sent: 0,
            total_failed: 0,
        }
    }

    /// 发送通知
    ///
    /// 根据配置过滤通知类型，无效配置或禁用的通知会直接返回 Ok。
    /// 发送失败时会自动重试（最多 3 次），每次重试间隔递增。
    pub async fn send(&mut self, mut notification: EmailNotification) -> Result<(), String> {
        if !self.config.enabled {
            debug!("Email 通知已禁用，跳过发送");
            return Ok(());
        }

        if !self.config.should_notify(notification.notification_type) {
            debug!(
                "通知类型 {:?} 未被配置接收，跳过发送",
                notification.notification_type
            );
            return Ok(());
        }

        if !self.config.is_valid() {
            warn!("Email 配置无效，跳过发送");
            return Ok(());
        }

        // 如果未指定收件人，使用默认收件人
        if notification.recipients.is_empty() {
            notification.recipients = self.config.default_recipients.clone();
        }

        if notification.recipients.is_empty() {
            warn!("无收件人，跳过发送");
            return Ok(());
        }

        // 如果未指定 HTML 正文，自动生成
        if notification.body_html.is_none() {
            let timestamp = &notification.created_at;
            let priority_str = format!("{:?}", notification.priority).to_uppercase();
            let type_str = notification.notification_type.display_name();
            notification.body_html = Some(EmailTemplate::build_html(
                &notification.subject,
                type_str,
                &notification.body_text,
                &priority_str,
                timestamp,
            ));
        }

        notification.status = NotificationStatus::Sending;
        info!(
            "正在发送邮件通知 [{}] 类型: {:?} 优先级: {:?}",
            notification.id, notification.notification_type, notification.priority
        );

        let smtp_client = SmtpClient::new(&self.config);

        // 重试机制：最多 3 次
        const MAX_RETRIES: u32 = 3;
        let mut last_error = String::new();

        let notification_id = notification.id.clone();
        for attempt in 1..=MAX_RETRIES {
            let result = smtp_client
                .send(
                    &self.config.from_email,
                    &self.config.from_name,
                    &notification.recipients,
                    &notification.subject,
                    &notification.body_text,
                    notification.body_html.as_deref(),
                )
                .await;

            if result.success {
                notification.status = NotificationStatus::Sent;
                self.total_sent += 1;
                self.record_sent(notification);
                info!(
                    "邮件通知发送成功 [{}] (尝试 {}/{})",
                    notification_id, attempt, MAX_RETRIES
                );
                return Ok(());
            }

            last_error = result.message;
            warn!(
                "邮件发送失败 [{}] (尝试 {}/{}): {}",
                notification_id, attempt, MAX_RETRIES, last_error
            );

            if attempt < MAX_RETRIES {
                // 递增等待时间：1s, 2s, 3s
                tokio::time::sleep(std::time::Duration::from_secs(attempt as u64)).await;
            }
        }

        // 所有重试均失败
        notification.status = NotificationStatus::Failed;
        self.total_failed += 1;
        error!(
            "邮件通知发送最终失败 [{}]: {}",
            notification_id, last_error
        );
        Err(last_error)
    }

    /// 发送任务完成通知
    pub async fn notify_task_completed(
        &mut self,
        task_name: &str,
        result: &str,
    ) -> Result<(), String> {
        let subject = format!("[CnCoder] 任务完成: {}", task_name);
        let body = format!(
            "任务「{}」已成功完成。\n\n结果:\n{}",
            task_name, result
        );
        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec![],
            subject,
            body,
            NotificationPriority::Normal,
        );
        self.send(notification).await
    }

    /// 发送任务失败通知
    pub async fn notify_task_failed(
        &mut self,
        task_name: &str,
        error: &str,
    ) -> Result<(), String> {
        let subject = format!("[CnCoder] 任务失败: {}", task_name);
        let body = format!(
            "任务「{}」执行失败。\n\n错误信息:\n{}",
            task_name, error
        );
        let notification = EmailNotification::new(
            NotificationType::TaskFailed,
            vec![],
            subject,
            body,
            NotificationPriority::High,
        );
        self.send(notification).await
    }

    /// 发送错误告警
    pub async fn notify_error(
        &mut self,
        error_type: &str,
        context: &str,
    ) -> Result<(), String> {
        let subject = format!("[CnCoder] 错误告警: {}", error_type);
        let body = format!(
            "系统检测到错误。\n\n错误类型: {}\n上下文:\n{}",
            error_type, context
        );
        let notification = EmailNotification::new(
            NotificationType::ErrorAlert,
            vec![],
            subject,
            body,
            NotificationPriority::Critical,
        );
        self.send(notification).await
    }

    /// 发送 Overnight 完成通知
    pub async fn notify_overnight_complete(
        &mut self,
        stats: &str,
    ) -> Result<(), String> {
        let subject = "[CnCoder] Overnight 任务完成".to_string();
        let body = format!(
            "Overnight 模式下的任务已完成。\n\n统计信息:\n{}",
            stats
        );
        let notification = EmailNotification::new(
            NotificationType::OvernightComplete,
            vec![],
            subject,
            body,
            NotificationPriority::Normal,
        );
        self.send(notification).await
    }

    /// 发送更新可用通知
    pub async fn notify_update_available(
        &mut self,
        version: &str,
        notes: &str,
    ) -> Result<(), String> {
        let subject = format!("[CnCoder] 新版本可用: v{}", version);
        let body = format!(
            "CnCoder 新版本 v{} 已可用。\n\n更新说明:\n{}",
            version, notes
        );
        let notification = EmailNotification::new(
            NotificationType::UpdateAvailable,
            vec![],
            subject,
            body,
            NotificationPriority::Low,
        );
        self.send(notification).await
    }

    /// 发送每日摘要
    pub async fn send_daily_summary(&mut self, summary: &str) -> Result<(), String> {
        let subject = format!(
            "[CnCoder] 每日摘要 - {}",
            chrono::Local::now().format("%Y-%m-%d")
        );
        let body = format!("今日工作摘要:\n\n{}", summary);
        let notification = EmailNotification::new(
            NotificationType::DailySummary,
            vec![],
            subject,
            body,
            NotificationPriority::Low,
        );
        self.send(notification).await
    }

    /// 将通知加入待发送队列（按优先级排序）
    pub fn enqueue(&mut self, notification: EmailNotification) {
        self.pending_notifications.push_back(notification);
        // 按优先级降序排列（高优先级先发送）
        let mut notifications: Vec<_> = self.pending_notifications.drain(..).collect();
        notifications.sort_by_key(|b| std::cmp::Reverse(b.priority));
        self.pending_notifications = notifications.into();
    }

    /// 处理所有待发送队列中的通知
    pub async fn flush_queue(&mut self) -> Vec<Result<(), String>> {
        let mut results = Vec::new();
        while let Some(notification) = self.pending_notifications.pop_front() {
            results.push(self.send(notification).await);
        }
        results
    }

    /// 获取统计信息
    pub fn get_stats(&self) -> EmailStats {
        let total = self.total_sent + self.total_failed;
        let success_rate = if total == 0 {
            100.0
        } else {
            (self.total_sent as f64 / total as f64) * 100.0
        };

        EmailStats {
            total_sent: self.total_sent,
            total_failed: self.total_failed,
            pending: self.pending_notifications.len(),
            success_rate: (success_rate * 100.0).round() / 100.0,
        }
    }

    /// 获取配置引用
    pub fn config(&self) -> &EmailConfig {
        &self.config
    }

    /// 更新配置
    pub fn update_config(&mut self, config: EmailConfig) {
        self.config = config;
    }

    /// 记录一次成功的发送
    ///
    /// R13-EMAIL-003 修复：限制已发送历史记录数量，避免长期运行无界增长。
    /// 超出 `MAX_SENT_HISTORY` 时丢弃最旧记录，仅保留最近的记录。
    fn record_sent(&mut self, notification: EmailNotification) {
        if self.sent_notifications.len() >= MAX_SENT_HISTORY {
            let excess = self.sent_notifications.len() + 1 - MAX_SENT_HISTORY;
            self.sent_notifications.drain(0..excess);
        }
        self.sent_notifications.push(notification);
    }

    /// 获取已发送通知的历史记录
    pub fn sent_history(&self) -> &[EmailNotification] {
        &self.sent_notifications
    }

    /// 获取待发送队列
    pub fn pending_queue(&self) -> &VecDeque<EmailNotification> {
        &self.pending_notifications
    }
}

// =============================================================================
// 全局单例
// =============================================================================

static EMAIL_NOTIFIER: OnceLock<Mutex<EmailNotifier>> = OnceLock::new();

/// 获取全局 Email 通知器
///
/// 使用前必须先调用 `init_email_notifier` 初始化。
///
/// # Panics
/// 如果未初始化则 panic。
pub fn global_email_notifier() -> &'static Mutex<EmailNotifier> {
    EMAIL_NOTIFIER.get().expect("Email 通知器未初始化，请先调用 init_email_notifier")
}

/// 初始化全局 Email 通知器
///
/// 幂等：重复调用会覆盖之前的配置。
///
/// R13-EMAIL-004 修复：原实现用 `OnceLock::set`，其首次调用成功后再次调用
/// 会被静默忽略，导致文档所称"重复调用会覆盖之前的配置"并不成立——后传入的
/// 配置永远不会生效。现改为：未初始化时创建新实例；已初始化时仅更新其配置
/// （保留历史记录与待发送队列），使重复初始化真正覆盖配置。
pub fn init_email_notifier(config: EmailConfig) {
    match EMAIL_NOTIFIER.get() {
        Some(existing) => {
            // 已初始化：仅更新配置（保留历史与队列）。try_lock 为同步获取 tokio 锁，
            // 极端并发占用下加锁失败则跳过本次覆盖（不损坏既有状态）。
            if let Ok(mut guard) = existing.try_lock() {
                guard.update_config(config);
            }
        }
        None => {
            let notifier = EmailNotifier::new(config);
            let _ = EMAIL_NOTIFIER.set(Mutex::new(notifier));
        }
    }
}

/// 获取全局 Email 通知器（可选）
///
/// 如果未初始化则返回 None。
pub fn try_global_email_notifier() -> Option<&'static Mutex<EmailNotifier>> {
    EMAIL_NOTIFIER.get()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notification_type_display_name() {
        assert_eq!(
            NotificationType::TaskCompleted.display_name(),
            "任务完成"
        );
        assert_eq!(
            NotificationType::TaskFailed.display_name(),
            "任务失败"
        );
        assert_eq!(
            NotificationType::ErrorAlert.display_name(),
            "错误告警"
        );
        assert_eq!(
            NotificationType::OvernightComplete.display_name(),
            "Overnight 完成"
        );
        assert_eq!(
            NotificationType::UpdateAvailable.display_name(),
            "更新可用"
        );
        assert_eq!(
            NotificationType::DailySummary.display_name(),
            "每日摘要"
        );
        assert_eq!(
            NotificationType::Custom.display_name(),
            "自定义通知"
        );
    }

    #[test]
    fn test_notification_priority_ordering() {
        assert!(NotificationPriority::Critical > NotificationPriority::High);
        assert!(NotificationPriority::High > NotificationPriority::Normal);
        assert!(NotificationPriority::Normal > NotificationPriority::Low);
        assert_eq!(NotificationPriority::Normal, NotificationPriority::Normal);
    }

    /// R13-EMAIL-003 回归：已发送历史应被 `MAX_SENT_HISTORY` 限制，
    /// 不会无界增长，且最旧的记录被最先丢弃。
    #[test]
    fn test_sent_history_bounded() {
        let mut notifier = EmailNotifier::new(EmailConfig::default());

        // 累计发送远超上限的通知
        for i in 0..(MAX_SENT_HISTORY + 100) {
            notifier.record_sent(EmailNotification::new(
                NotificationType::Custom,
                vec!["a@b.com".to_string()],
                format!("主题 {}", i),
                "正文".to_string(),
                NotificationPriority::Normal,
            ));
        }

        let hist = notifier.sent_history();
        assert_eq!(hist.len(), MAX_SENT_HISTORY, "历史记录不应超过上限");
        // 最旧的应被丢弃：最新一条的主题应是最后写入的
        assert_eq!(hist.last().unwrap().subject, format!("主题 {}", MAX_SENT_HISTORY + 99));
        // 最古老被丢弃：第一条不应是最初写入的
        assert_eq!(
            hist.first().unwrap().subject,
            format!("主题 {}", 100)
        );
    }

    #[test]
    fn test_email_config_default() {
        let config = EmailConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.smtp_port, 587);
        assert!(config.use_tls);
        assert!(config.default_recipients.is_empty());
        assert_eq!(config.notify_on.len(), 3);
        assert!(config.notify_on.contains(&NotificationType::TaskCompleted));
        assert!(config.notify_on.contains(&NotificationType::TaskFailed));
        assert!(config.notify_on.contains(&NotificationType::ErrorAlert));
    }

    #[test]
    fn test_email_config_is_valid() {
        let mut config = EmailConfig::default();
        assert!(!config.is_valid());

        config.smtp_host = "smtp.example.com".to_string();
        assert!(!config.is_valid());

        config.from_email = "test@example.com".to_string();
        assert!(!config.is_valid());

        config.username = "user".to_string();
        assert!(!config.is_valid());

        config.password = "pass".to_string();
        assert!(config.is_valid());
    }

    #[test]
    fn test_email_config_should_notify() {
        let mut config = EmailConfig {
            enabled: true,
            ..Default::default()
        };

        assert!(config.should_notify(NotificationType::TaskCompleted));
        assert!(config.should_notify(NotificationType::TaskFailed));
        assert!(config.should_notify(NotificationType::ErrorAlert));
        assert!(!config.should_notify(NotificationType::DailySummary));

        config.enabled = false;
        assert!(!config.should_notify(NotificationType::TaskCompleted));
    }

    #[test]
    fn test_email_notification_new() {
        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec!["user@example.com".to_string()],
            "测试主题".to_string(),
            "测试正文".to_string(),
            NotificationPriority::Normal,
        );

        assert!(!notification.id.is_empty());
        assert_eq!(notification.notification_type, NotificationType::TaskCompleted);
        assert_eq!(notification.recipients.len(), 1);
        assert_eq!(notification.subject, "测试主题");
        assert_eq!(notification.body_text, "测试正文");
        assert_eq!(notification.priority, NotificationPriority::Normal);
        assert_eq!(notification.status, NotificationStatus::Pending);
        assert!(notification.body_html.is_none());
    }

    #[test]
    fn test_email_notification_with_html() {
        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec!["user@example.com".to_string()],
            "测试".to_string(),
            "正文".to_string(),
            NotificationPriority::Normal,
        )
        .with_html("<p>HTML 正文</p>".to_string());

        assert_eq!(notification.body_html, Some("<p>HTML 正文</p>".to_string()));
    }

    #[test]
    fn test_email_stats() {
        let stats = EmailStats {
            total_sent: 10,
            total_failed: 2,
            pending: 3,
            success_rate: 83.33,
        };

        assert_eq!(stats.total_sent, 10);
        assert_eq!(stats.total_failed, 2);
        assert_eq!(stats.pending, 3);
        assert!((stats.success_rate - 83.33).abs() < 0.01);
    }

    #[test]
    fn test_notifier_creation_and_stats() {
        let config = EmailConfig::default();
        let notifier = EmailNotifier::new(config);

        let stats = notifier.get_stats();
        assert_eq!(stats.total_sent, 0);
        assert_eq!(stats.total_failed, 0);
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.success_rate, 100.0);
    }

    #[test]
    fn test_notifier_enqueue_sorts_by_priority() {
        let config = EmailConfig::default();
        let mut notifier = EmailNotifier::new(config);

        let n1 = EmailNotification::new(
            NotificationType::DailySummary,
            vec![],
            "低优先级".to_string(),
            "body".to_string(),
            NotificationPriority::Low,
        );
        let n2 = EmailNotification::new(
            NotificationType::ErrorAlert,
            vec![],
            "高优先级".to_string(),
            "body".to_string(),
            NotificationPriority::Critical,
        );
        let n3 = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec![],
            "中优先级".to_string(),
            "body".to_string(),
            NotificationPriority::Normal,
        );

        notifier.enqueue(n1);
        notifier.enqueue(n2);
        notifier.enqueue(n3);

        let queue = notifier.pending_queue();
        // 应该按优先级降序排列：Critical > Normal > Low
        assert_eq!(queue[0].priority, NotificationPriority::Critical);
        assert_eq!(queue[1].priority, NotificationPriority::Normal);
        assert_eq!(queue[2].priority, NotificationPriority::Low);
    }

    #[test]
    fn test_notifier_config_access() {
        let config = EmailConfig {
            smtp_host: "smtp.test.com".to_string(),
            ..Default::default()
        };
        let notifier = EmailNotifier::new(config);

        assert_eq!(notifier.config().smtp_host, "smtp.test.com");
    }

    #[test]
    fn test_notifier_update_config() {
        let config = EmailConfig::default();
        let mut notifier = EmailNotifier::new(config);

        let new_config = EmailConfig {
            smtp_host: "new.smtp.com".to_string(),
            ..Default::default()
        };
        notifier.update_config(new_config);

        assert_eq!(notifier.config().smtp_host, "new.smtp.com");
    }

    #[test]
    fn test_notifier_sent_history() {
        let config = EmailConfig::default();
        let notifier = EmailNotifier::new(config);

        assert!(notifier.sent_history().is_empty());
        assert!(notifier.pending_queue().is_empty());
    }

    #[test]
    fn test_base64_encode() {
        // RFC 4648 测试向量
        assert_eq!(base64_encode(""), "");
        assert_eq!(base64_encode("f"), "Zg==");
        assert_eq!(base64_encode("fo"), "Zm8=");
        assert_eq!(base64_encode("foo"), "Zm9v");
        assert_eq!(base64_encode("foob"), "Zm9vYg==");
        assert_eq!(base64_encode("fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode("foobar"), "Zm9vYmFy");
    }

    #[test]
    fn test_parse_smtp_code() {
        assert_eq!(parse_smtp_code("220 smtp.example.com ESMTP"), 220);
        assert_eq!(parse_smtp_code("250 OK"), 250);
        assert_eq!(parse_smtp_code("354 Start mail input"), 354);
        assert_eq!(parse_smtp_code("500 Error"), 500);
        assert_eq!(parse_smtp_code("invalid"), 0);
        assert_eq!(parse_smtp_code(""), 0);
    }

    #[test]
    fn test_build_mime_message() {
        let msg = build_mime_message(
            "sender@test.com",
            "Sender",
            &["recipient@test.com".to_string()],
            "Test Subject",
            "Hello World",
            None,
        );

        assert!(msg.contains("From: Sender <sender@test.com>"));
        assert!(msg.contains("To: recipient@test.com"));
        assert!(msg.contains("Subject: =?UTF-8?B?"));
        assert!(msg.contains("MIME-Version: 1.0"));
        assert!(msg.contains("multipart/alternative"));
        assert!(msg.contains("text/plain"));
        assert!(msg.contains("Content-Transfer-Encoding: base64"));
        // 正文被 base64 编码，验证编码后的内容
        assert!(msg.contains(&base64_encode("Hello World")));
        assert!(!msg.contains("text/html"));
    }

    #[test]
    fn test_build_mime_message_with_html() {
        let msg = build_mime_message(
            "sender@test.com",
            "Sender",
            &["recipient@test.com".to_string()],
            "Test Subject",
            "Hello World",
            Some("<p>Hello World</p>"),
        );

        assert!(msg.contains("text/plain"));
        assert!(msg.contains("text/html"));
        // HTML 正文也被 base64 编码
        assert!(msg.contains(&base64_encode("<p>Hello World</p>")));
    }

    #[test]
    fn test_email_template_html() {
        let html = EmailTemplate::build_html(
            "测试标题",
            "任务完成",
            "这是测试内容",
            "NORMAL",
            "2024-01-01T00:00:00Z",
        );

        assert!(html.contains("测试标题"));
        assert!(html.contains("任务完成"));
        assert!(html.contains("这是测试内容"));
        assert!(html.contains("NORMAL"));
        assert!(html.contains("CnCoder"));
    }

    #[test]
    fn test_wrap_base64() {
        let input = "A".repeat(100);
        let wrapped = wrap_base64(&input);
        // 每行最多 76 字符
        for line in wrapped.lines() {
            assert!(line.len() <= 76);
        }
    }

    #[test]
    fn test_notification_type_serde() {
        let types = vec![
            NotificationType::TaskCompleted,
            NotificationType::TaskFailed,
            NotificationType::ErrorAlert,
            NotificationType::OvernightComplete,
            NotificationType::UpdateAvailable,
            NotificationType::DailySummary,
            NotificationType::Custom,
        ];

        for t in &types {
            let json = serde_json::to_string(t).unwrap();
            let back: NotificationType = serde_json::from_str(&json).unwrap();
            assert_eq!(*t, back);
        }
    }

    #[test]
    fn test_email_config_serde() {
        let config = EmailConfig {
            smtp_host: "smtp.example.com".to_string(),
            smtp_port: 587,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            username: "user".to_string(),
            password: "pass".to_string(),
            use_tls: true,
            default_recipients: vec!["a@b.com".to_string()],
            enabled: true,
            notify_on: vec![NotificationType::TaskCompleted],
        };

        let json = serde_json::to_string(&config).unwrap();
        let back: EmailConfig = serde_json::from_str(&json).unwrap();

        assert_eq!(back.smtp_host, "smtp.example.com");
        assert_eq!(back.smtp_port, 587);
        assert_eq!(back.from_email, "test@example.com");
        assert_eq!(back.notify_on.len(), 1);
    }

    #[test]
    fn test_email_notification_serde() {
        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec!["user@example.com".to_string()],
            "主题".to_string(),
            "正文".to_string(),
            NotificationPriority::High,
        )
        .with_html("<p>HTML</p>".to_string());

        let json = serde_json::to_string(&notification).unwrap();
        let back: EmailNotification = serde_json::from_str(&json).unwrap();

        assert_eq!(back.id, notification.id);
        assert_eq!(back.notification_type, NotificationType::TaskCompleted);
        assert_eq!(back.subject, "主题");
        assert_eq!(back.body_html, Some("<p>HTML</p>".to_string()));
        assert_eq!(back.priority, NotificationPriority::High);
    }

    #[test]
    fn test_email_stats_serde() {
        let stats = EmailStats {
            total_sent: 5,
            total_failed: 1,
            pending: 2,
            success_rate: 83.33,
        };

        let json = serde_json::to_string(&stats).unwrap();
        let back: EmailStats = serde_json::from_str(&json).unwrap();

        assert_eq!(back.total_sent, 5);
        assert_eq!(back.total_failed, 1);
        assert_eq!(back.pending, 2);
    }

    #[test]
    fn test_notifier_disabled_config_skips_send() {
        let config = EmailConfig {
            enabled: false,
            ..Default::default()
        };
        let mut notifier = EmailNotifier::new(config);

        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec!["user@example.com".to_string()],
            "Test".to_string(),
            "Body".to_string(),
            NotificationPriority::Normal,
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(notifier.send(notification));
        // 禁用状态下应该成功（跳过发送）
        assert!(result.is_ok());
    }

    #[test]
    fn test_notifier_filtered_type_skips_send() {
        let config = EmailConfig {
            enabled: true,
            notify_on: vec![NotificationType::TaskCompleted],
            ..Default::default()
        };
        let mut notifier = EmailNotifier::new(config);

        let notification = EmailNotification::new(
            NotificationType::DailySummary,
            vec!["user@example.com".to_string()],
            "Test".to_string(),
            "Body".to_string(),
            NotificationPriority::Normal,
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(notifier.send(notification));
        // 类型被过滤，应该成功（跳过发送）
        assert!(result.is_ok());
    }

    #[test]
    fn test_notifier_invalid_config_skips_send() {
        let config = EmailConfig {
            enabled: true,
            notify_on: vec![NotificationType::TaskCompleted],
            ..Default::default()
        };
        let mut notifier = EmailNotifier::new(config);

        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec!["user@example.com".to_string()],
            "Test".to_string(),
            "Body".to_string(),
            NotificationPriority::Normal,
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(notifier.send(notification));
        // 配置无效，应该成功（跳过发送）
        assert!(result.is_ok());
    }

    #[test]
    fn test_notifier_empty_recipients_skips_send() {
        let config = EmailConfig {
            enabled: true,
            smtp_host: "smtp.test.com".to_string(),
            from_email: "test@test.com".to_string(),
            username: "user".to_string(),
            password: "pass".to_string(),
            notify_on: vec![NotificationType::TaskCompleted],
            ..Default::default()
        };
        let mut notifier = EmailNotifier::new(config);

        let notification = EmailNotification::new(
            NotificationType::TaskCompleted,
            vec![], // 空收件人，且默认收件人也为空
            "Test".to_string(),
            "Body".to_string(),
            NotificationPriority::Normal,
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(notifier.send(notification));
        // 无收件人，应该跳过
        assert!(result.is_ok());
    }

    #[test]
    fn test_global_notifier_init_and_access() {
        let config = EmailConfig {
            smtp_host: "smtp.test.com".to_string(),
            ..Default::default()
        };
        init_email_notifier(config);

        let notifier = global_email_notifier();
        let guard = notifier.try_lock().unwrap();
        assert_eq!(guard.config().smtp_host, "smtp.test.com");
    }

    /// R13-EMAIL-004 回归：重复 init 应覆盖配置（此前 OnceLock::set 会静默忽略）
    #[test]
    fn test_global_notifier_reinit_overwrites_config() {
        init_email_notifier(EmailConfig {
            smtp_host: "smtp.first.com".to_string(),
            ..Default::default()
        });
        init_email_notifier(EmailConfig {
            smtp_host: "smtp.second.com".to_string(),
            ..Default::default()
        });

        let guard = global_email_notifier().try_lock().unwrap();
        assert_eq!(guard.config().smtp_host, "smtp.second.com");
    }

    #[test]
    fn test_try_global_notifier_none() {
        // 注意：其他测试可能已经初始化了全局通知器
        // 这里只测试 try_global 不会 panic
        let _ = try_global_email_notifier();
    }
}