// =============================================================================
// CnCoder Plugins - 配置格式导入
// =============================================================================
// 对标 oh-my-pi 的配置格式导入功能：将其他 AI 编码工具的配置格式
// 转换为 CnCoder 的 RuleFile 格式。
//
// 支持的源格式：
// 1. Cursor MDC (.cursor/rules/*.mdc) - 带 YAML frontmatter 的规则文件
// 2. Cline .clinerules - 纯文本规则文件
// 3. Copilot applyTo (.github/copilot-instructions.md) - 带applyTo模式的指令
// =============================================================================

use crate::compat::RuleFile;
use std::path::Path;
use tracing::{debug, info, warn};

// =============================================================================
// Cursor MDC 导入
// =============================================================================

/// 从文件内容解析 YAML frontmatter
///
/// MDC 文件格式：
/// ```mdc
/// ---
/// description: Rule description
/// globs: ["**/*.rs"]
/// alwaysApply: false
/// ---
/// Rule content here
/// ```
fn parse_frontmatter(content: &str) -> (Option<serde_yaml::Value>, String) {
    if !content.starts_with("---") {
        return (None, content.to_string());
    }

    let rest = &content[3..]; // 跳过开头的 ---
    if let Some(end) = rest.find("---") {
        let yaml_str = rest[..end].trim();
        let body = rest[end + 3..].trim_start_matches('\n').to_string();
        match serde_yaml::from_str::<serde_yaml::Value>(yaml_str) {
            Ok(val) => return (Some(val), body),
            Err(e) => {
                warn!("解析 frontmatter 失败: {}", e);
                return (None, content.to_string());
            }
        }
    }

    (None, content.to_string())
}

/// 导入 Cursor MDC 文件为 RuleFile
pub fn import_cursor_mdc(path: &Path) -> Option<RuleFile> {
    let content = std::fs::read_to_string(path).ok()?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("cursor_rule")
        .to_string();

    let (frontmatter_val, body) = parse_frontmatter(&content);

    // 解析 frontmatter 字段
    let (description, globs, always_apply) = if let Some(ref fm) = frontmatter_val {
        let desc = fm
            .get("description")
            .and_then(|v| v.as_str())
            .map(String::from);
        let globs = fm.get("globs").map(|v| match v {
            serde_yaml::Value::String(s) => vec![s.clone()],
            serde_yaml::Value::Sequence(seq) => seq
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
            _ => Vec::new(),
        });
        let always = fm
            .get("alwaysApply")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        (desc, globs, always)
    } else {
        (None, None, false)
    };

    // 构建 RuleFile 内容
    let mut rule_content = String::new();
    if let Some(ref desc) = description {
        rule_content.push_str(&format!("# {}\n\n", desc));
    }
    if let Some(ref globs) = globs {
        if !globs.is_empty() {
            rule_content.push_str(&format!("适用文件: {}\n\n", globs.join(", ")));
        }
    }
    if always_apply {
        rule_content.push_str("[始终应用]\n\n");
    }
    rule_content.push_str(&body);

    debug!("导入 Cursor MDC: {} (from {:?})", name, path);
    Some(RuleFile {
        name,
        content: rule_content,
        path: path.to_path_buf(),
    })
}

/// 批量导入 Cursor MDC 文件
///
/// 扫描 `.cursor/rules/` 目录下所有 `.mdc` 文件。
pub async fn import_cursor_mdc_dir(project_root: &Path) -> Vec<RuleFile> {
    let cursor_rules_dir = project_root.join(".cursor").join("rules");
    if !cursor_rules_dir.exists() {
        debug!("Cursor 规则目录不存在: {:?}", cursor_rules_dir);
        return Vec::new();
    }

    let mut rules = Vec::new();
    let mut entries = match tokio::fs::read_dir(&cursor_rules_dir).await {
        Ok(e) => e,
        Err(e) => {
            warn!("读取 Cursor 规则目录失败: {}", e);
            return Vec::new();
        }
    };

    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("mdc") {
            if let Some(rule) = import_cursor_mdc(&path) {
                rules.push(rule);
            }
        }
    }

    info!("从 Cursor 导入 {} 个规则", rules.len());
    rules
}

// =============================================================================
// Cline .clinerules 导入
// =============================================================================

/// 导入 Cline .clinerules 文件为 RuleFile
///
/// .clinerules 是纯文本文件，直接作为规则内容导入。
pub fn import_clinerules(path: &Path) -> Option<RuleFile> {
    let content = std::fs::read_to_string(path).ok()?;
    let name = "clinerules".to_string();

    debug!("导入 Cline .clinerules: {:?}", path);
    Some(RuleFile {
        name,
        content,
        path: path.to_path_buf(),
    })
}

/// 在项目根目录查找并导入 .clinerules
pub async fn import_clinerules_from_project(project_root: &Path) -> Option<RuleFile> {
    let clinerules_path = project_root.join(".clinerules");
    if !clinerules_path.exists() {
        debug!(".clinerules 文件不存在");
        return None;
    }

    let content = tokio::fs::read_to_string(&clinerules_path)
        .await
        .ok()?;

    info!("从 Cline .clinerules 导入规则");
    Some(RuleFile {
        name: "clinerules".to_string(),
        content,
        path: clinerules_path,
    })
}

// =============================================================================
// Copilot 指令导入
// =============================================================================

/// 导入 GitHub Copilot 指令文件
///
/// Copilot 使用 `.github/copilot-instructions.md` 作为指令文件。
/// 文件中可能包含 `applyTo` 模式注释，用于指定规则适用的文件范围。
pub fn import_copilot_instructions(path: &Path) -> Option<RuleFile> {
    let content = std::fs::read_to_string(path).ok()?;
    let name = "copilot_instructions".to_string();

    // 提取 applyTo 模式（如果有）
    let apply_to = extract_copilot_apply_to(&content);

    let mut rule_content = String::new();
    if let Some(ref patterns) = apply_to {
        rule_content.push_str(&format!("# Copilot 指令 (applyTo: {})\n\n", patterns.join(", ")));
    } else {
        rule_content.push_str("# Copilot 指令\n\n");
    }
    rule_content.push_str(&content);

    debug!("导入 Copilot 指令: {:?}", path);
    Some(RuleFile {
        name,
        content: rule_content,
        path: path.to_path_buf(),
    })
}

/// 从 Copilot 指令文件中提取 applyTo 模式
///
/// Copilot 使用 HTML 注释格式：`<!-- applyTo: **/*.rs -->`
fn extract_copilot_apply_to(content: &str) -> Option<Vec<String>> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
            let inner = trimmed
                .trim_start_matches("<!--")
                .trim_end_matches("-->")
                .trim();
            if let Some(rest) = inner.strip_prefix("applyTo:") {
                let patterns: Vec<String> = rest
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !patterns.is_empty() {
                    return Some(patterns);
                }
            }
        }
    }
    None
}

/// 在项目根目录查找并导入 Copilot 指令
pub async fn import_copilot_from_project(project_root: &Path) -> Option<RuleFile> {
    let copilot_path = project_root
        .join(".github")
        .join("copilot-instructions.md");
    if !copilot_path.exists() {
        debug!("Copilot 指令文件不存在");
        return None;
    }

    let content = tokio::fs::read_to_string(&copilot_path)
        .await
        .ok()?;

    let apply_to = extract_copilot_apply_to(&content);
    let mut rule_content = String::new();
    if let Some(ref patterns) = apply_to {
        rule_content.push_str(&format!("# Copilot 指令 (applyTo: {})\n\n", patterns.join(", ")));
    } else {
        rule_content.push_str("# Copilot 指令\n\n");
    }
    rule_content.push_str(&content);

    info!("从 Copilot 指令导入规则");
    Some(RuleFile {
        name: "copilot_instructions".to_string(),
        content: rule_content,
        path: copilot_path,
    })
}

// =============================================================================
// 统一导入入口
// =============================================================================

/// 导入结果
#[derive(Debug, Clone)]
pub struct ImportResult {
    /// 导入的规则列表
    pub rules: Vec<RuleFile>,
    /// 导入来源
    pub source: String,
}

/// 从项目根目录导入所有外部配置格式
///
/// 自动检测并导入：
/// 1. Cursor MDC (.cursor/rules/*.mdc)
/// 2. Cline .clinerules
/// 3. Copilot 指令 (.github/copilot-instructions.md)
pub async fn import_all_external_configs(project_root: &Path) -> Vec<ImportResult> {
    let mut results = Vec::new();

    // Cursor MDC
    let cursor_rules = import_cursor_mdc_dir(project_root).await;
    if !cursor_rules.is_empty() {
        results.push(ImportResult {
            rules: cursor_rules,
            source: "cursor".to_string(),
        });
    }

    // Cline .clinerules
    if let Some(rule) = import_clinerules_from_project(project_root).await {
        results.push(ImportResult {
            rules: vec![rule],
            source: "cline".to_string(),
        });
    }

    // Copilot 指令
    if let Some(rule) = import_copilot_from_project(project_root).await {
        results.push(ImportResult {
            rules: vec![rule],
            source: "copilot".to_string(),
        });
    }

    let total: usize = results.iter().map(|r| r.rules.len()).sum();
    if total > 0 {
        info!(
            "导入外部配置: {} 个来源, {} 个规则",
            results.len(),
            total
        );
    }

    results
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_frontmatter_valid() {
        let content = "---\ndescription: Test rule\nglobs: [\"**/*.rs\"]\nalwaysApply: true\n---\nRule body here";
        let (fm, body) = parse_frontmatter(content);
        assert!(fm.is_some());
        assert_eq!(body, "Rule body here");
        let fm = fm.unwrap();
        assert_eq!(
            fm.get("description").and_then(|v| v.as_str()),
            Some("Test rule")
        );
        assert_eq!(
            fm.get("alwaysApply").and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn test_parse_frontmatter_no_frontmatter() {
        let content = "Just plain text\nNo frontmatter";
        let (fm, body) = parse_frontmatter(content);
        assert!(fm.is_none());
        assert_eq!(body, content);
    }

    #[test]
    fn test_parse_frontmatter_invalid_yaml() {
        let content = "---\ninvalid: [yaml: content\n---\nbody";
        let (fm, body) = parse_frontmatter(content);
        assert!(fm.is_none());
        assert!(body.contains("---"));
    }

    #[test]
    fn test_import_cursor_mdc() {
        let dir = tempfile::tempdir().unwrap();
        let mdc_path = dir.path().join("test_rule.mdc");
        std::fs::write(
            &mdc_path,
            "---\ndescription: My test rule\nglobs: [\"**/*.rs\", \"**/*.toml\"]\nalwaysApply: false\n---\nThis is the rule content.\nFollow it strictly.",
        )
        .unwrap();

        let rule = import_cursor_mdc(&mdc_path).unwrap();
        assert_eq!(rule.name, "test_rule");
        assert!(rule.content.contains("My test rule"));
        assert!(rule.content.contains("**/*.rs"));
        assert!(rule.content.contains("This is the rule content."));
        assert!(!rule.content.contains("[始终应用]"));
    }

    #[test]
    fn test_import_cursor_mdc_always_apply() {
        let dir = tempfile::tempdir().unwrap();
        let mdc_path = dir.path().join("always.mdc");
        std::fs::write(
            &mdc_path,
            "---\ndescription: Always rule\nalwaysApply: true\n---\nBody",
        )
        .unwrap();

        let rule = import_cursor_mdc(&mdc_path).unwrap();
        assert!(rule.content.contains("[始终应用]"));
    }

    #[test]
    fn test_import_cursor_mdc_no_frontmatter() {
        let dir = tempfile::tempdir().unwrap();
        let mdc_path = dir.path().join("plain.mdc");
        std::fs::write(&mdc_path, "Just plain content").unwrap();

        let rule = import_cursor_mdc(&mdc_path).unwrap();
        assert_eq!(rule.name, "plain");
        assert_eq!(rule.content, "Just plain content");
    }

    #[test]
    fn test_import_clinerules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".clinerules");
        std::fs::write(&path, "Always write tests\nUse clear naming").unwrap();

        let rule = import_clinerules(&path).unwrap();
        assert_eq!(rule.name, "clinerules");
        assert!(rule.content.contains("Always write tests"));
    }

    #[test]
    fn test_extract_copilot_apply_to() {
        let content = "<!-- applyTo: **/*.rs, **/*.ts -->\nWrite clean code";
        let patterns = extract_copilot_apply_to(content);
        assert!(patterns.is_some());
        let patterns = patterns.unwrap();
        assert_eq!(patterns.len(), 2);
        assert!(patterns.contains(&"**/*.rs".to_string()));
        assert!(patterns.contains(&"**/*.ts".to_string()));
    }

    #[test]
    fn test_extract_copilot_apply_to_single() {
        let content = "<!-- applyTo: **/*.py -->\nPython rules";
        let patterns = extract_copilot_apply_to(content);
        assert_eq!(patterns, Some(vec!["**/*.py".to_string()]));
    }

    #[test]
    fn test_extract_copilot_apply_to_none() {
        let content = "No applyTo here\nJust regular content";
        let patterns = extract_copilot_apply_to(content);
        assert!(patterns.is_none());
    }

    #[test]
    fn test_import_copilot_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copilot-instructions.md");
        std::fs::write(
            &path,
            "<!-- applyTo: **/*.rs -->\nUse Rust conventions.\nPrefer iterators.",
        )
        .unwrap();

        let rule = import_copilot_instructions(&path).unwrap();
        assert_eq!(rule.name, "copilot_instructions");
        assert!(rule.content.contains("applyTo"));
        assert!(rule.content.contains("**/*.rs"));
        assert!(rule.content.contains("Use Rust conventions"));
    }

    #[test]
    fn test_import_copilot_no_apply_to() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copilot-instructions.md");
        std::fs::write(&path, "Just some instructions").unwrap();

        let rule = import_copilot_instructions(&path).unwrap();
        assert!(rule.content.contains("Copilot 指令"));
        assert!(!rule.content.contains("applyTo"));
    }

    #[tokio::test]
    async fn test_import_all_empty_project() {
        let dir = tempfile::tempdir().unwrap();
        let results = import_all_external_configs(dir.path()).await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_import_all_with_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let cursor_dir = dir.path().join(".cursor").join("rules");
        tokio::fs::create_dir_all(&cursor_dir).await.unwrap();
        tokio::fs::write(
            cursor_dir.join("rule1.mdc"),
            "---\ndescription: Rule 1\n---\nContent 1",
        )
        .await
        .unwrap();

        let results = import_all_external_configs(dir.path()).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].source, "cursor");
        assert_eq!(results[0].rules.len(), 1);
        assert_eq!(results[0].rules[0].name, "rule1");
    }

    #[tokio::test]
    async fn test_import_all_with_clinerules() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(".clinerules"), "Cline rules content")
            .await
            .unwrap();

        let results = import_all_external_configs(dir.path()).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].source, "cline");
        assert_eq!(results[0].rules[0].name, "clinerules");
    }

    #[tokio::test]
    async fn test_import_all_with_copilot() {
        let dir = tempfile::tempdir().unwrap();
        let github_dir = dir.path().join(".github");
        tokio::fs::create_dir_all(&github_dir).await.unwrap();
        tokio::fs::write(
            github_dir.join("copilot-instructions.md"),
            "<!-- applyTo: **/*.rs -->\nRust rules",
        )
        .await
        .unwrap();

        let results = import_all_external_configs(dir.path()).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].source, "copilot");
        assert_eq!(results[0].rules[0].name, "copilot_instructions");
    }

    #[tokio::test]
    async fn test_import_all_multiple_sources() {
        let dir = tempfile::tempdir().unwrap();

        // Cursor
        let cursor_dir = dir.path().join(".cursor").join("rules");
        tokio::fs::create_dir_all(&cursor_dir).await.unwrap();
        tokio::fs::write(
            cursor_dir.join("r1.mdc"),
            "---\ndescription: R1\n---\nContent",
        )
        .await
        .unwrap();

        // Cline
        tokio::fs::write(dir.path().join(".clinerules"), "Cline rules")
            .await
            .unwrap();

        // Copilot
        let github_dir = dir.path().join(".github");
        tokio::fs::create_dir_all(&github_dir).await.unwrap();
        tokio::fs::write(
            github_dir.join("copilot-instructions.md"),
            "Copilot rules",
        )
        .await
        .unwrap();

        let results = import_all_external_configs(dir.path()).await;
        assert_eq!(results.len(), 3);
        let sources: Vec<&str> = results.iter().map(|r| r.source.as_str()).collect();
        assert!(sources.contains(&"cursor"));
        assert!(sources.contains(&"cline"));
        assert!(sources.contains(&"copilot"));
    }
}
