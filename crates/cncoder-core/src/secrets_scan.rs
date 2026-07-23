// =============================================================================
// CnCoder Core - 密钥扫描器 (Secrets Scanner)
// =============================================================================
// 借鉴 SWE-agent 的内置密钥扫描功能：
// - 检测代码中硬编码的 API Key、密码、令牌、证书等敏感信息
// - 提供预配置的密钥模式库（AWS、GitHub、JWT、私钥等）
// - 返回结构化扫描结果，支持掩码输出
//
// 这是 AI 编码中的 #1 安全问题：AI 生成的代码经常硬编码密钥，
// 本模块在编辑后自动扫描，防止密钥泄露到版本控制。
// =============================================================================

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// 密钥扫描结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretFinding {
    /// 密钥类型
    pub secret_type: SecretType,
    /// 匹配到的文本（完整值）
    pub matched_text: String,
    /// 掩码后的文本（仅显示前4后4字符）
    pub masked_text: String,
    /// 行号（从 1 开始）
    pub line_number: usize,
    /// 列号（从 1 开始）
    pub column: usize,
    /// 严重级别
    pub severity: Severity,
}

/// 密钥类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SecretType {
    /// AWS Access Key ID
    AwsAccessKeyId,
    /// AWS Secret Access Key
    AwsSecretAccessKey,
    /// GitHub Personal Access Token
    GithubToken,
    /// GitLab Personal Access Token
    GitlabToken,
    /// Slack Token
    SlackToken,
    /// Google API Key
    GoogleApiKey,
    /// JWT (JSON Web Token)
    Jwt,
    /// PEM 格式私钥
    PrivateKey,
    /// 通用 API Key（key=、api_key= 等）
    GenericApiKey,
    /// 硬编码密码（password=、passwd= 等）
    HardcodedPassword,
    /// 数据库连接字符串中的密码
    DatabaseConnectionString,
    /// Stripe Key
    StripeKey,
    /// OpenAI API Key
    OpenAiApiKey,
    /// Anthropic API Key
    AnthropicApiKey,
    /// Bearer Token
    BearerToken,
}

impl SecretType {
    /// 获取严重级别
    pub fn default_severity(&self) -> Severity {
        match self {
            SecretType::PrivateKey => Severity::Critical,
            SecretType::AwsSecretAccessKey => Severity::Critical,
            SecretType::Jwt => Severity::High,
            SecretType::AwsAccessKeyId => Severity::High,
            SecretType::GithubToken => Severity::High,
            SecretType::GitlabToken => Severity::High,
            SecretType::SlackToken => Severity::High,
            SecretType::StripeKey => Severity::High,
            SecretType::OpenAiApiKey => Severity::High,
            SecretType::AnthropicApiKey => Severity::High,
            SecretType::GoogleApiKey => Severity::Medium,
            SecretType::BearerToken => Severity::Medium,
            SecretType::DatabaseConnectionString => Severity::High,
            SecretType::GenericApiKey => Severity::Medium,
            SecretType::HardcodedPassword => Severity::Medium,
        }
    }
}

/// 严重级别
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// 低风险
    Low,
    /// 中等风险
    Medium,
    /// 高风险
    High,
    /// 严重风险
    Critical,
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Severity::Low => write!(f, "LOW"),
            Severity::Medium => write!(f, "MEDIUM"),
            Severity::High => write!(f, "HIGH"),
            Severity::Critical => write!(f, "CRITICAL"),
        }
    }
}

/// 密钥模式规则
struct SecretPattern {
    secret_type: SecretType,
    pattern: Regex,
}

/// 全局编译的模式缓存
static PATTERNS: OnceLock<Vec<SecretPattern>> = OnceLock::new();

/// 获取编译好的密钥模式列表
fn get_patterns() -> &'static Vec<SecretPattern> {
    PATTERNS.get_or_init(|| {
        vec![
            // === 高特定性模式（优先匹配） ===
            // AWS Access Key ID: AKIA 开头的 20 字符
            SecretPattern {
                secret_type: SecretType::AwsAccessKeyId,
                pattern: Regex::new(r"AKIA[0-9A-Z]{16}").unwrap(),
            },
            // AWS Secret Access Key: 40 字符的 base64
            SecretPattern {
                secret_type: SecretType::AwsSecretAccessKey,
                pattern: Regex::new(r#"(?i)aws_secret_access_key\s*[:=]\s*['"]?[A-Za-z0-9/+=]{40}['"]?"#).unwrap(),
            },
            // GitHub Token: ghp_/gho_/ghu_/ghs_/ghr_ 开头
            SecretPattern {
                secret_type: SecretType::GithubToken,
                pattern: Regex::new(r"gh[pousr]_[A-Za-z0-9]{36}").unwrap(),
            },
            // GitLab Token: glpat- 开头
            SecretPattern {
                secret_type: SecretType::GitlabToken,
                pattern: Regex::new(r"glpat-[A-Za-z0-9_-]{20}").unwrap(),
            },
            // Slack Token: xox[baprs]- 开头
            SecretPattern {
                secret_type: SecretType::SlackToken,
                pattern: Regex::new(r"xox[baprs]-[A-Za-z0-9-]{10,}").unwrap(),
            },
            // Google API Key: AIza 开头的 39 字符
            SecretPattern {
                secret_type: SecretType::GoogleApiKey,
                pattern: Regex::new(r"AIza[0-9A-Za-z_-]{35}").unwrap(),
            },
            // Stripe Key: sk_live_/rk_live_
            SecretPattern {
                secret_type: SecretType::StripeKey,
                pattern: Regex::new(r"sk_live_[A-Za-z0-9]{24,}|rk_live_[A-Za-z0-9]{24,}").unwrap(),
            },
            // OpenAI API Key: sk- 开头（48 字符）
            SecretPattern {
                secret_type: SecretType::OpenAiApiKey,
                pattern: Regex::new(r"sk-[A-Za-z0-9]{40,}").unwrap(),
            },
            // Anthropic API Key: sk-ant- 开头
            SecretPattern {
                secret_type: SecretType::AnthropicApiKey,
                pattern: Regex::new(r"sk-ant-[A-Za-z0-9_-]{90,}").unwrap(),
            },
            // JWT: eyJ 开头的三段式
            SecretPattern {
                secret_type: SecretType::Jwt,
                pattern: Regex::new(r"eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap(),
            },
            // PEM 私钥
            SecretPattern {
                secret_type: SecretType::PrivateKey,
                pattern: Regex::new(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----").unwrap(),
            },
            // Bearer Token
            SecretPattern {
                secret_type: SecretType::BearerToken,
                pattern: Regex::new(r"(?i)bearer\s+[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap(),
            },
            // 数据库连接字符串: mongodb://、postgres://、mysql:// 中包含密码
            SecretPattern {
                secret_type: SecretType::DatabaseConnectionString,
                pattern: Regex::new(r"(?i)(?:mongodb|postgres|mysql|redis)://[^:]+:[^@]+@").unwrap(),
            },
            // === 低特定性模式（最后匹配） ===
            // 通用 API Key: api_key=, apikey=, key= 后跟引号字符串
            SecretPattern {
                secret_type: SecretType::GenericApiKey,
                pattern: Regex::new(r#"(?i)(?:api_key|apikey|api-key)\s*[:=]\s*['"]([A-Za-z0-9_-]{16,})['"]"#).unwrap(),
            },
            // 硬编码密码: password=, passwd=, pwd= 后跟引号字符串
            SecretPattern {
                secret_type: SecretType::HardcodedPassword,
                pattern: Regex::new(r#"(?i)(?:password|passwd|pwd)\s*[:=]\s*['"]([^'"]{4,})['"]"#).unwrap(),
            },
        ]
    })
}

/// 掩码敏感文本（显示前4后4字符，中间用 * 代替）
fn mask_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    // 统一使用字符计数判断，避免字节长度与字符计数混用导致下溢
    if chars.len() <= 12 {
        return "*".repeat(chars.len());
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    // 使用 saturating_sub 防止字符数小于 8 时下溢 panic
    let mask_len = chars.len().saturating_sub(8);
    format!("{}{}{}", prefix, "*".repeat(mask_len), suffix)
}

/// 扫描文本中的密钥
///
/// 返回所有检测到的密钥列表，按行号排序。
pub fn scan_text(content: &str) -> Vec<SecretFinding> {
    let patterns = get_patterns();
    let mut findings = Vec::new();

    for (line_idx, line) in content.lines().enumerate() {
        for pattern in patterns {
            for m in pattern.pattern.find_iter(line) {
                let masked = mask_text(m.as_str());
                findings.push(SecretFinding {
                    secret_type: pattern.secret_type.clone(),
                    matched_text: m.as_str().to_string(),
                    masked_text: masked,
                    line_number: line_idx + 1,
                    column: m.start() + 1,
                    severity: pattern.secret_type.default_severity(),
                });
            }
        }
    }

    findings.sort_by(|a, b| {
        a.line_number
            .cmp(&b.line_number)
            .then(a.column.cmp(&b.column))
    });
    findings
}

/// 扫描文件中的密钥
///
/// 读取文件内容并扫描。如果文件无法读取，返回空列表。
pub async fn scan_file(path: &std::path::Path) -> Vec<SecretFinding> {
    // R12-F5: 限制文件大小，防止超大文件（如日志、数据库 dump）导致 OOM
    const MAX_SCAN_SIZE: u64 = 10 * 1024 * 1024; // 10 MiB
    if let Ok(metadata) = tokio::fs::metadata(path).await {
        if metadata.len() > MAX_SCAN_SIZE {
            tracing::debug!(
                "跳过过大文件的密钥扫描: {:?} ({} bytes > {} bytes)",
                path,
                metadata.len(),
                MAX_SCAN_SIZE
            );
            return Vec::new();
        }
    }
    match tokio::fs::read_to_string(path).await {
        Ok(content) => scan_text(&content),
        Err(_) => Vec::new(),
    }
}

/// 格式化扫描结果为可读文本
///
/// 用于将扫描结果追加到工具输出中，指导 Agent 进行修复。
pub fn format_findings(findings: &[SecretFinding]) -> Option<String> {
    if findings.is_empty() {
        return None;
    }

    let mut output = String::new();
    output.push_str(&format!(
        "⚠️  检测到 {} 个潜在密钥泄露：\n",
        findings.len()
    ));

    for f in findings {
        output.push_str(&format!(
            "  [{}] 第 {} 行 第 {} 列: {} ({:?})\n",
            f.severity, f.line_number, f.column, f.masked_text, f.secret_type
        ));
    }

    output.push_str("\n请将密钥移到环境变量或配置文件中，不要硬编码在源代码里。");
    Some(output)
}

/// 获取严重级别以上的发现数量
pub fn count_by_severity(findings: &[SecretFinding], min_severity: Severity) -> usize {
    findings
        .iter()
        .filter(|f| f.severity >= min_severity)
        .count()
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scan_aws_access_key() {
        let code = "aws_key = \"AKIAIOSFODNN7EXAMPLE\"";
        let findings = scan_text(code);
        assert!(!findings.is_empty());
        assert_eq!(findings[0].secret_type, SecretType::AwsAccessKeyId);
        assert_eq!(findings[0].severity, Severity::High);
    }

    #[test]
    fn test_scan_github_token() {
        let code = "token = \"ghp_1234567890abcdefghijklmnopqrstuvwxyz\"";
        let findings = scan_text(code);
        assert!(!findings.is_empty());
        assert_eq!(findings[0].secret_type, SecretType::GithubToken);
    }

    #[test]
    fn test_scan_jwt() {
        let code = "jwt = \"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U\"";
        let findings = scan_text(code);
        assert!(!findings.is_empty());
        assert_eq!(findings[0].secret_type, SecretType::Jwt);
    }

    #[test]
    fn test_scan_private_key() {
        let code = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA...";
        let findings = scan_text(code);
        assert!(!findings.is_empty());
        assert_eq!(findings[0].secret_type, SecretType::PrivateKey);
        assert_eq!(findings[0].severity, Severity::Critical);
    }

    #[test]
    fn test_scan_hardcoded_password() {
        let code = "password = \"mySecret123\"";
        let findings = scan_text(code);
        assert!(!findings.is_empty());
        assert_eq!(findings[0].secret_type, SecretType::HardcodedPassword);
    }

    #[test]
    fn test_scan_openai_key() {
        let code = "const key = \"sk-1234567890abcdefghijklmnopqrstuvwxyz1234567890ABCDEFGHIJKLMNOP\"";
        let findings = scan_text(code);
        let has_openai = findings.iter().any(|f| f.secret_type == SecretType::OpenAiApiKey);
        assert!(has_openai, "应检测到 OpenAI API Key");
    }

    #[test]
    fn test_scan_database_connection_string() {
        let code = "url = \"mongodb://user:password123@localhost:27017/db\"";
        let findings = scan_text(code);
        assert!(!findings.is_empty());
        assert_eq!(findings[0].secret_type, SecretType::DatabaseConnectionString);
    }

    #[test]
    fn test_scan_no_secrets() {
        let code = "fn main() {\n    println!(\"hello world\");\n}\n";
        let findings = scan_text(code);
        assert!(findings.is_empty());
    }

    #[test]
    fn test_mask_text() {
        let masked = mask_text("AKIAIOSFODNN7EXAMPLE");
        assert!(masked.starts_with("AKIA"));
        assert!(masked.ends_with("MPLE"));
        assert!(masked.contains('*'));
    }

    #[test]
    fn test_mask_short_text() {
        let masked = mask_text("short");
        assert_eq!(masked, "*****");
    }

    #[test]
    fn test_format_findings_empty() {
        assert!(format_findings(&[]).is_none());
    }

    #[test]
    fn test_format_findings_with_results() {
        let findings = vec![SecretFinding {
            secret_type: SecretType::AwsAccessKeyId,
            matched_text: "AKIAIOSFODNN7EXAMPLE".to_string(),
            masked_text: "AKIA************MPLE".to_string(),
            line_number: 5,
            column: 15,
            severity: Severity::High,
        }];
        let output = format_findings(&findings).unwrap();
        assert!(output.contains("1 个潜在密钥泄露"));
        assert!(output.contains("第 5 行"));
        assert!(output.contains("HIGH"));
    }

    #[test]
    fn test_count_by_severity() {
        let findings = vec![
            SecretFinding {
                secret_type: SecretType::HardcodedPassword,
                matched_text: "test".to_string(),
                masked_text: "****".to_string(),
                line_number: 1,
                column: 1,
                severity: Severity::Medium,
            },
            SecretFinding {
                secret_type: SecretType::PrivateKey,
                matched_text: "test".to_string(),
                masked_text: "****".to_string(),
                line_number: 2,
                column: 1,
                severity: Severity::Critical,
            },
        ];
        assert_eq!(count_by_severity(&findings, Severity::High), 1);
        assert_eq!(count_by_severity(&findings, Severity::Medium), 2);
    }

    #[test]
    fn test_multiple_findings_sorted() {
        let code = "line1: password = \"test1234\"\nline2: AKIAIOSFODNN7EXAMPLE\nline3: token = \"ghp_1234567890abcdefghijklmnopqrstuvwxyz\"";
        let findings = scan_text(code);
        assert!(findings.len() >= 3);
        // 验证按行号排序
        for i in 1..findings.len() {
            assert!(findings[i - 1].line_number <= findings[i].line_number);
        }
    }
}
