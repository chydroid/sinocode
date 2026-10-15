// =============================================================================
// SinoCode Core - 优先级代码审查 (P0-P3 裁决)
// =============================================================================
// 对标 oh-my-pi 的优先级代码审查功能：将审查发现按严重性分级，
// P0 阻断操作，P1 需用户确认，P2/P3 为建议。
//
// 优先级定义：
// - P0 (Critical): 安全漏洞、数据丢失、崩溃、远程代码执行
// - P1 (High):     逻辑错误、缺失错误处理、资源泄漏
// - P2 (Medium):   代码质量、性能问题、可维护性
// - P3 (Low):      风格、命名、微小改进
// =============================================================================

use serde::{Deserialize, Serialize};
use std::fmt;

/// 审查优先级
///
/// 声明顺序为 P3→P0，使 Ord 比较: P0 > P1 > P2 > P3（P0 最高优先级）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReviewPriority {
    /// P3 - 低：风格、命名
    #[serde(rename = "P3")]
    P3,
    /// P2 - 中：代码质量、性能问题
    #[serde(rename = "P2")]
    P2,
    /// P1 - 高：逻辑错误、缺失错误处理
    #[serde(rename = "P1")]
    P1,
    /// P0 - 严重：安全漏洞、数据丢失、崩溃
    #[serde(rename = "P0")]
    P0,
}

impl fmt::Display for ReviewPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReviewPriority::P0 => write!(f, "P0-严重"),
            ReviewPriority::P1 => write!(f, "P1-高"),
            ReviewPriority::P2 => write!(f, "P2-中"),
            ReviewPriority::P3 => write!(f, "P3-低"),
        }
    }
}

impl ReviewPriority {
    /// 该优先级是否应阻断操作
    pub fn blocks_action(&self) -> bool {
        matches!(self, ReviewPriority::P0)
    }

    /// 该优先级是否需要用户确认
    pub fn requires_confirmation(&self) -> bool {
        matches!(self, ReviewPriority::P0 | ReviewPriority::P1)
    }

    /// 图标（用于终端输出）
    pub fn icon(&self) -> &'static str {
        match self {
            ReviewPriority::P0 => "🔴",
            ReviewPriority::P1 => "🟠",
            ReviewPriority::P2 => "🟡",
            ReviewPriority::P3 => "🔵",
        }
    }
}

/// 审查发现（单条问题）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewFinding {
    /// 优先级
    pub priority: ReviewPriority,
    /// 文件路径
    pub file: String,
    /// 行号（1-based，可选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// 问题类别（如 "security", "logic", "performance", "style"）
    pub category: String,
    /// 问题描述
    pub message: String,
    /// 修复建议
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// 审查结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewResult {
    /// 所有审查发现
    pub findings: Vec<ReviewFinding>,
    /// 审查摘要
    pub summary: String,
    /// 审查的文件列表
    pub reviewed_files: Vec<String>,
}

impl ReviewResult {
    /// 创建空审查结果
    pub fn empty() -> Self {
        Self {
            findings: Vec::new(),
            summary: "无审查发现".to_string(),
            reviewed_files: Vec::new(),
        }
    }

    /// 是否存在阻断级问题（P0）
    pub fn has_blocking_issues(&self) -> bool {
        self.findings.iter().any(|f| f.priority.blocks_action())
    }

    /// 是否存在需确认的问题（P0 或 P1）
    pub fn has_confirmation_issues(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.priority.requires_confirmation())
    }

    /// 按优先级分组
    pub fn findings_by_priority(&self) -> Vec<(ReviewPriority, Vec<&ReviewFinding>)> {
        let mut groups = Vec::new();
        for priority in [
            ReviewPriority::P0,
            ReviewPriority::P1,
            ReviewPriority::P2,
            ReviewPriority::P3,
        ] {
            let matching: Vec<&ReviewFinding> = self
                .findings
                .iter()
                .filter(|f| f.priority == priority)
                .collect();
            if !matching.is_empty() {
                groups.push((priority, matching));
            }
        }
        groups
    }

    /// 各优先级的问题数量
    pub fn counts_by_priority(&self) -> PriorityCounts {
        let mut counts = PriorityCounts::default();
        for f in &self.findings {
            match f.priority {
                ReviewPriority::P0 => counts.p0 += 1,
                ReviewPriority::P1 => counts.p1 += 1,
                ReviewPriority::P2 => counts.p2 += 1,
                ReviewPriority::P3 => counts.p3 += 1,
            }
        }
        counts
    }

    /// 是否应阻断操作
    pub fn should_block(&self) -> bool {
        self.has_blocking_issues()
    }

    /// 格式化为人类可读的字符串
    pub fn format(&self) -> String {
        let counts = self.counts_by_priority();
        let mut output = String::new();

        output.push_str("═══════════════════════════════════════\n");
        output.push_str("          代码审查报告\n");
        output.push_str("═══════════════════════════════════════\n\n");

        // 统计摘要
        output.push_str(&format!("审查文件: {} 个\n", self.reviewed_files.len()));
        output.push_str(&format!(
            "发现问题: {} 个 (🔴P0:{} 🟠P1:{} 🟡P2:{} 🔵P3:{})\n\n",
            self.findings.len(),
            counts.p0,
            counts.p1,
            counts.p2,
            counts.p3
        ));

        // 阻断判定
        if self.should_block() {
            output.push_str("⛔ 操作已阻断：存在 P0 严重问题，必须修复后才能继续！\n\n");
        } else if self.has_confirmation_issues() {
            output.push_str("⚠ 警告：存在 P1 问题，建议确认后再继续\n\n");
        } else {
            output.push_str("✅ 无阻断级问题\n\n");
        }

        // 按优先级输出
        for (priority, findings) in self.findings_by_priority() {
            output.push_str(&format!(
                "{} {} ({} 个)\n",
                priority.icon(),
                priority,
                findings.len()
            ));
            output.push_str("───────────────────────────────\n");
            for f in findings {
                output.push_str(&format!("  📄 {}", f.file));
                if let Some(line) = f.line {
                    output.push_str(&format!(":{}", line));
                }
                output.push_str(&format!(" [{}]\n", f.category));
                output.push_str(&format!("    {}\n", f.message));
                if let Some(ref suggestion) = f.suggestion {
                    output.push_str(&format!("    💡 建议: {}\n", suggestion));
                }
                output.push('\n');
            }
            output.push('\n');
        }

        // 摘要
        if !self.summary.is_empty() {
            output.push_str("───────────────────────────────\n");
            output.push_str(&format!("摘要: {}\n", self.summary));
        }

        output
    }
}

/// 各优先级的问题计数
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PriorityCounts {
    pub p0: usize,
    pub p1: usize,
    pub p2: usize,
    pub p3: usize,
}

/// 代码审查子代理的系统提示
pub const CODE_REVIEW_SYSTEM_PROMPT: &str = r#"你是一个专业的代码审查专家。你的任务是审查代码变更，识别潜在问题，并按优先级分类。

## 优先级定义

- **P0 (严重)**: 安全漏洞（SQL注入、XSS、命令注入、路径遍历）、数据丢失、系统崩溃、远程代码执行、硬编码密钥/密码
- **P1 (高)**: 逻辑错误、缺失的错误处理、资源泄漏（文件/连接未关闭）、竞态条件、空指针解引用
- **P2 (中)**: 代码质量问题、性能问题（O(n²)循环、不必要的克隆）、可维护性问题、缺失的边界检查
- **P3 (低)**: 命名不规范、代码风格、注释缺失、微小改进

## 输出格式

请以 JSON 格式输出审查结果，格式如下：

```json
{
  "findings": [
    {
      "priority": "P0",
      "file": "src/main.rs",
      "line": 42,
      "category": "security",
      "message": "SQL注入漏洞：直接拼接用户输入到SQL查询",
      "suggestion": "使用参数化查询替代字符串拼接"
    }
  ],
  "summary": "发现3个问题，其中1个P0严重问题需要立即修复"
}
```

## 审查要点

1. **安全性**: 检查输入验证、认证授权、加密使用、敏感信息处理
2. **正确性**: 检查逻辑错误、边界条件、异常处理
3. **性能**: 检查算法复杂度、内存使用、I/O效率
4. **可维护性**: 检查代码结构、命名、注释、重复代码
5. **资源管理**: 检查文件句柄、网络连接、内存分配的释放

请仔细审查每个文件，不要遗漏任何潜在问题。如果代码质量良好，返回空的 findings 数组。"#;

/// 解析子代理输出为审查结果
pub fn parse_review_output(output: &str, reviewed_files: Vec<String>) -> ReviewResult {
    // 尝试从输出中提取 JSON
    let json_str = extract_json_block(output);

    let parsed: Result<serde_json::Value, _> = serde_json::from_str(json_str);

    match parsed {
        Ok(val) => {
            let findings: Vec<ReviewFinding> = val
                .get("findings")
                .and_then(|f| serde_json::from_value(f.clone()).ok())
                .unwrap_or_default();

            let summary = val
                .get("summary")
                .and_then(|s| s.as_str())
                .unwrap_or("审查完成")
                .to_string();

            ReviewResult {
                findings,
                summary,
                reviewed_files,
            }
        }
        Err(_) => {
            // JSON 解析失败，返回原始输出作为摘要
            ReviewResult {
                findings: Vec::new(),
                summary: format!("审查输出解析失败，原始输出:\n{}", output),
                reviewed_files,
            }
        }
    }
}

/// 从文本中提取 JSON 代码块
fn extract_json_block(text: &str) -> &str {
    // 查找 ```json ... ``` 代码块
    if let Some(start) = text.find("```json") {
        let after_start = &text[start + 7..];
        if let Some(end) = after_start.find("```") {
            return after_start[..end].trim();
        }
    }
    // 查找 ``` ... ``` 代码块
    if let Some(start) = text.find("```") {
        let after_start = &text[start + 3..];
        // 跳过可能的语言标识
        let after_start =
            if after_start.starts_with("json\n") || after_start.starts_with("json\r\n") {
                &after_start[4..]
            } else {
                after_start
            };
        if let Some(end) = after_start.find("```") {
            return after_start[..end].trim();
        }
    }
    // 尝试直接查找 { ... }
    if let Some(start) = text.find('{') {
        if let Some(end) = text.rfind('}') {
            if end > start {
                return &text[start..=end];
            }
        }
    }
    text
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_priority_ordering() {
        assert!(ReviewPriority::P0 > ReviewPriority::P1);
        assert!(ReviewPriority::P1 > ReviewPriority::P2);
        assert!(ReviewPriority::P2 > ReviewPriority::P3);
    }

    #[test]
    fn test_priority_blocks_action() {
        assert!(ReviewPriority::P0.blocks_action());
        assert!(!ReviewPriority::P1.blocks_action());
        assert!(!ReviewPriority::P2.blocks_action());
        assert!(!ReviewPriority::P3.blocks_action());
    }

    #[test]
    fn test_priority_requires_confirmation() {
        assert!(ReviewPriority::P0.requires_confirmation());
        assert!(ReviewPriority::P1.requires_confirmation());
        assert!(!ReviewPriority::P2.requires_confirmation());
        assert!(!ReviewPriority::P3.requires_confirmation());
    }

    #[test]
    fn test_priority_display() {
        assert_eq!(ReviewPriority::P0.to_string(), "P0-严重");
        assert_eq!(ReviewPriority::P1.to_string(), "P1-高");
        assert_eq!(ReviewPriority::P2.to_string(), "P2-中");
        assert_eq!(ReviewPriority::P3.to_string(), "P3-低");
    }

    #[test]
    fn test_review_result_empty() {
        let result = ReviewResult::empty();
        assert!(!result.has_blocking_issues());
        assert!(!result.has_confirmation_issues());
        assert!(!result.should_block());
        assert!(result.findings.is_empty());
    }

    #[test]
    fn test_review_result_with_p0() {
        let result = ReviewResult {
            findings: vec![ReviewFinding {
                priority: ReviewPriority::P0,
                file: "test.rs".to_string(),
                line: Some(10),
                category: "security".to_string(),
                message: "SQL注入".to_string(),
                suggestion: Some("使用参数化查询".to_string()),
            }],
            summary: "发现1个P0问题".to_string(),
            reviewed_files: vec!["test.rs".to_string()],
        };
        assert!(result.has_blocking_issues());
        assert!(result.should_block());
        assert!(result.has_confirmation_issues());
    }

    #[test]
    fn test_review_result_with_p1_only() {
        let result = ReviewResult {
            findings: vec![ReviewFinding {
                priority: ReviewPriority::P1,
                file: "test.rs".to_string(),
                line: None,
                category: "logic".to_string(),
                message: "逻辑错误".to_string(),
                suggestion: None,
            }],
            summary: "发现1个P1问题".to_string(),
            reviewed_files: vec!["test.rs".to_string()],
        };
        assert!(!result.has_blocking_issues());
        assert!(!result.should_block());
        assert!(result.has_confirmation_issues());
    }

    #[test]
    fn test_review_result_with_p2_p3_only() {
        let result = ReviewResult {
            findings: vec![
                ReviewFinding {
                    priority: ReviewPriority::P2,
                    file: "test.rs".to_string(),
                    line: None,
                    category: "performance".to_string(),
                    message: "O(n²)循环".to_string(),
                    suggestion: None,
                },
                ReviewFinding {
                    priority: ReviewPriority::P3,
                    file: "test.rs".to_string(),
                    line: None,
                    category: "style".to_string(),
                    message: "命名不规范".to_string(),
                    suggestion: None,
                },
            ],
            summary: "发现2个问题".to_string(),
            reviewed_files: vec!["test.rs".to_string()],
        };
        assert!(!result.has_blocking_issues());
        assert!(!result.should_block());
        assert!(!result.has_confirmation_issues());
    }

    #[test]
    fn test_counts_by_priority() {
        let result = ReviewResult {
            findings: vec![
                ReviewFinding {
                    priority: ReviewPriority::P0,
                    file: "a.rs".to_string(),
                    line: None,
                    category: "security".to_string(),
                    message: "P0".to_string(),
                    suggestion: None,
                },
                ReviewFinding {
                    priority: ReviewPriority::P0,
                    file: "b.rs".to_string(),
                    line: None,
                    category: "security".to_string(),
                    message: "P0".to_string(),
                    suggestion: None,
                },
                ReviewFinding {
                    priority: ReviewPriority::P1,
                    file: "c.rs".to_string(),
                    line: None,
                    category: "logic".to_string(),
                    message: "P1".to_string(),
                    suggestion: None,
                },
                ReviewFinding {
                    priority: ReviewPriority::P3,
                    file: "d.rs".to_string(),
                    line: None,
                    category: "style".to_string(),
                    message: "P3".to_string(),
                    suggestion: None,
                },
            ],
            summary: "4个问题".to_string(),
            reviewed_files: vec!["a.rs".to_string()],
        };
        let counts = result.counts_by_priority();
        assert_eq!(counts.p0, 2);
        assert_eq!(counts.p1, 1);
        assert_eq!(counts.p2, 0);
        assert_eq!(counts.p3, 1);
    }

    #[test]
    fn test_format_output() {
        let result = ReviewResult {
            findings: vec![ReviewFinding {
                priority: ReviewPriority::P0,
                file: "test.rs".to_string(),
                line: Some(42),
                category: "security".to_string(),
                message: "SQL注入漏洞".to_string(),
                suggestion: Some("使用参数化查询".to_string()),
            }],
            summary: "发现1个P0问题".to_string(),
            reviewed_files: vec!["test.rs".to_string()],
        };
        let formatted = result.format();
        assert!(formatted.contains("代码审查报告"));
        assert!(formatted.contains("P0"));
        assert!(formatted.contains("SQL注入漏洞"));
        assert!(formatted.contains("test.rs:42"));
        assert!(formatted.contains("操作已阻断"));
    }

    #[test]
    fn test_parse_review_output_valid_json() {
        let output = r#"```json
{
  "findings": [
    {
      "priority": "P0",
      "file": "main.rs",
      "line": 10,
      "category": "security",
      "message": "硬编码密码",
      "suggestion": "使用环境变量"
    }
  ],
  "summary": "发现1个P0问题"
}
```"#;
        let result = parse_review_output(output, vec!["main.rs".to_string()]);
        assert_eq!(result.findings.len(), 1);
        assert_eq!(result.findings[0].priority, ReviewPriority::P0);
        assert_eq!(result.findings[0].file, "main.rs");
        assert_eq!(result.findings[0].line, Some(10));
        assert!(result.has_blocking_issues());
        assert_eq!(result.summary, "发现1个P0问题");
    }

    #[test]
    fn test_parse_review_output_raw_json() {
        let output = r#"{"findings": [], "summary": "无问题"}"#;
        let result = parse_review_output(output, vec![]);
        assert!(result.findings.is_empty());
        assert_eq!(result.summary, "无问题");
    }

    #[test]
    fn test_parse_review_output_invalid() {
        let output = "这不是JSON";
        let result = parse_review_output(output, vec![]);
        assert!(result.findings.is_empty());
        assert!(result.summary.contains("解析失败"));
    }

    #[test]
    fn test_parse_review_output_multiple_findings() {
        let output = r#"```json
{
  "findings": [
    {"priority": "P0", "file": "a.rs", "category": "security", "message": "漏洞1"},
    {"priority": "P1", "file": "b.rs", "category": "logic", "message": "错误1"},
    {"priority": "P2", "file": "c.rs", "category": "performance", "message": "慢1"},
    {"priority": "P3", "file": "d.rs", "category": "style", "message": "风格1"}
  ],
  "summary": "4个问题"
}
```"#;
        let result = parse_review_output(output, vec![]);
        assert_eq!(result.findings.len(), 4);
        let counts = result.counts_by_priority();
        assert_eq!(counts.p0, 1);
        assert_eq!(counts.p1, 1);
        assert_eq!(counts.p2, 1);
        assert_eq!(counts.p3, 1);
    }

    #[test]
    fn test_extract_json_block_with_language_tag() {
        let text = "some text\n```json\n{\"key\": \"value\"}\n```\nmore text";
        let extracted = extract_json_block(text);
        assert!(extracted.contains("key"));
        assert!(extracted.contains("value"));
    }

    #[test]
    fn test_extract_json_block_without_language_tag() {
        let text = "some text\n```\n{\"key\": \"value\"}\n```\nmore text";
        let extracted = extract_json_block(text);
        assert!(extracted.contains("key"));
    }

    #[test]
    fn test_extract_json_block_raw_braces() {
        let text = "prefix {\"key\": \"value\"} suffix";
        let extracted = extract_json_block(text);
        assert!(extracted.contains("key"));
    }

    #[test]
    fn test_serialize_deserialize_finding() {
        let finding = ReviewFinding {
            priority: ReviewPriority::P1,
            file: "test.rs".to_string(),
            line: Some(100),
            category: "logic".to_string(),
            message: "错误处理缺失".to_string(),
            suggestion: Some("添加错误处理".to_string()),
        };
        let json = serde_json::to_string(&finding).unwrap();
        let deserialized: ReviewFinding = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.priority, ReviewPriority::P1);
        assert_eq!(deserialized.file, "test.rs");
        assert_eq!(deserialized.line, Some(100));
    }
}
