// =============================================================================
// SinoCode Core - 长期记忆管理
// =============================================================================
// 参考 Claude Code 的 Markdown 记忆文件设计，将重要信息存储在项目根目录的
// SINOCODE.md 文件中。该文件是人类可读可编辑的 Markdown 格式，包含：
// - 项目概述
// - 关键决策
// - 代码风格偏好
// - 常用模式
// - 已知问题
// - 架构笔记
//
// 设计原则：
// - 人类可读可编辑：用户可以直接编辑 SINOCODE.md
// - 自动保存：压缩时自动提取重要信息写入
// - 注入系统提示词：记忆摘要作为系统提示词的一部分
// =============================================================================

use crate::error::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info};

/// 记忆文件名
const MEMORY_FILE_NAME: &str = "SINOCODE.md";

/// 记忆内容
///
/// 结构化存储项目的重要信息，每个分区对应 Markdown 文件中的一个章节。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryContent {
    /// 项目概述
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_overview: Option<String>,

    /// 关键决策
    #[serde(default)]
    pub key_decisions: Vec<String>,

    /// 代码风格偏好
    #[serde(default)]
    pub code_style: Vec<String>,

    /// 常用模式
    #[serde(default)]
    pub common_patterns: Vec<String>,

    /// 已知问题
    #[serde(default)]
    pub known_issues: Vec<String>,

    /// 架构笔记
    #[serde(default)]
    pub architecture_notes: Vec<String>,
}

impl MemoryContent {
    /// 是否为空（没有任何信息）
    pub fn is_empty(&self) -> bool {
        self.project_overview.is_none()
            && self.key_decisions.is_empty()
            && self.code_style.is_empty()
            && self.common_patterns.is_empty()
            && self.known_issues.is_empty()
            && self.architecture_notes.is_empty()
    }
}

/// 长期记忆管理器
///
/// 将重要信息存储在项目根目录的 SINOCODE.md 文件中。
/// 支持：
/// - 自动加载和保存记忆
/// - 增量添加决策、架构笔记等
/// - Markdown 格式的人类可读存储
/// - 记忆摘要注入到系统提示词
pub struct MemoryManager {
    /// 项目根目录
    project_root: PathBuf,

    /// 记忆文件路径
    memory_file: PathBuf,

    /// 缓存的记忆内容
    cache: Arc<RwLock<MemoryContent>>,
}

impl MemoryManager {
    /// 创建记忆管理器
    ///
    /// # 参数
    /// - `project_root`: 项目根目录路径，SINOCODE.md 将存放在此目录下
    pub fn new(project_root: PathBuf) -> Self {
        let memory_file = project_root.join(MEMORY_FILE_NAME);
        Self {
            project_root,
            memory_file,
            cache: Arc::new(RwLock::new(MemoryContent::default())),
        }
    }

    /// 获取记忆文件路径
    pub fn memory_file_path(&self) -> &PathBuf {
        &self.memory_file
    }

    /// 获取项目根目录
    pub fn project_root(&self) -> &PathBuf {
        &self.project_root
    }

    /// 加载记忆
    ///
    /// 从 SINOCODE.md 文件加载记忆内容。如果文件不存在，返回空记忆。
    pub async fn load(&self) -> CoreResult<MemoryContent> {
        // R2.3a: 移除 exists() 预检查避免 TOCTOU 竞态
        // 直接尝试读取，NotFound 时返回默认值
        let markdown = match tokio::fs::read_to_string(&self.memory_file).await {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!("记忆文件不存在: {:?}", self.memory_file);
                return Ok(MemoryContent::default());
            }
            Err(e) => return Err(CoreError::IoError(e)),
        };

        let content = Self::from_markdown(&markdown);

        // 更新缓存
        {
            let mut cache = self.cache.write().await;
            *cache = content.clone();
        }

        debug!(
            "已加载记忆: {} 条决策, {} 条架构笔记",
            content.key_decisions.len(),
            content.architecture_notes.len()
        );

        Ok(content)
    }

    /// 保存记忆
    ///
    /// 将记忆内容写入 SINOCODE.md 文件。
    pub async fn save(&self, content: &MemoryContent) -> CoreResult<()> {
        let markdown = Self::to_markdown(content);

        tokio::fs::write(&self.memory_file, &markdown)
            .await
            .map_err(CoreError::IoError)?;

        // 更新缓存
        {
            let mut cache = self.cache.write().await;
            *cache = content.clone();
        }

        info!("已保存记忆到: {:?}", self.memory_file);
        Ok(())
    }

    /// 添加决策
    ///
    /// 增量添加一条关键决策到记忆中。
    pub async fn add_decision(&self, decision: String) -> CoreResult<()> {
        let mut content = self.load().await?;
        // 避免重复
        if !content.key_decisions.contains(&decision) {
            content.key_decisions.push(decision);
            self.save(&content).await?;
        }
        Ok(())
    }

    /// 添加架构笔记
    pub async fn add_architecture_note(&self, note: String) -> CoreResult<()> {
        let mut content = self.load().await?;
        if !content.architecture_notes.contains(&note) {
            content.architecture_notes.push(note);
            self.save(&content).await?;
        }
        Ok(())
    }

    /// 添加代码风格偏好
    pub async fn add_code_style(&self, style: String) -> CoreResult<()> {
        let mut content = self.load().await?;
        if !content.code_style.contains(&style) {
            content.code_style.push(style);
            self.save(&content).await?;
        }
        Ok(())
    }

    /// 添加已知问题
    pub async fn add_known_issue(&self, issue: String) -> CoreResult<()> {
        let mut content = self.load().await?;
        if !content.known_issues.contains(&issue) {
            content.known_issues.push(issue);
            self.save(&content).await?;
        }
        Ok(())
    }

    /// 添加常用模式
    pub async fn add_common_pattern(&self, pattern: String) -> CoreResult<()> {
        let mut content = self.load().await?;
        if !content.common_patterns.contains(&pattern) {
            content.common_patterns.push(pattern);
            self.save(&content).await?;
        }
        Ok(())
    }

    /// 设置项目概述
    pub async fn set_project_overview(&self, overview: String) -> CoreResult<()> {
        let mut content = self.load().await?;
        content.project_overview = Some(overview);
        self.save(&content).await?;
        Ok(())
    }

    /// 批量添加决策（压缩时使用）
    pub async fn add_decisions(&self, decisions: Vec<String>) -> CoreResult<()> {
        if decisions.is_empty() {
            return Ok(());
        }
        let mut content = self.load().await?;
        for decision in decisions {
            if !content.key_decisions.contains(&decision) {
                content.key_decisions.push(decision);
            }
        }
        self.save(&content).await?;
        Ok(())
    }

    /// 生成记忆 Markdown
    ///
    /// 将 MemoryContent 转换为人类可读的 Markdown 格式。
    pub fn to_markdown(content: &MemoryContent) -> String {
        let mut parts = vec![
            "# SinoCode 项目记忆".to_string(),
            String::new(),
            "> 此文件由 SinoCode 自动维护，你也可以手动编辑。".to_string(),
            "> 编辑后将在下次对话时自动加载。".to_string(),
            String::new(),
        ];

        // 项目概述
        if let Some(ref overview) = content.project_overview {
            parts.push("## 项目概述".to_string());
            parts.push(String::new());
            parts.push(overview.clone());
            parts.push(String::new());
        }

        // 关键决策
        if !content.key_decisions.is_empty() {
            parts.push("## 关键决策".to_string());
            parts.push(String::new());
            for decision in &content.key_decisions {
                parts.push(format!("- {}", decision));
            }
            parts.push(String::new());
        }

        // 代码风格
        if !content.code_style.is_empty() {
            parts.push("## 代码风格".to_string());
            parts.push(String::new());
            for style in &content.code_style {
                parts.push(format!("- {}", style));
            }
            parts.push(String::new());
        }

        // 常用模式
        if !content.common_patterns.is_empty() {
            parts.push("## 常用模式".to_string());
            parts.push(String::new());
            for pattern in &content.common_patterns {
                parts.push(format!("- {}", pattern));
            }
            parts.push(String::new());
        }

        // 已知问题
        if !content.known_issues.is_empty() {
            parts.push("## 已知问题".to_string());
            parts.push(String::new());
            for issue in &content.known_issues {
                parts.push(format!("- {}", issue));
            }
            parts.push(String::new());
        }

        // 架构笔记
        if !content.architecture_notes.is_empty() {
            parts.push("## 架构笔记".to_string());
            parts.push(String::new());
            for note in &content.architecture_notes {
                parts.push(format!("- {}", note));
            }
            parts.push(String::new());
        }

        parts.join("\n")
    }

    /// 解析 Markdown 为 MemoryContent
    ///
    /// 从 SINOCODE.md 文件内容解析出结构化的记忆数据。
    pub fn from_markdown(markdown: &str) -> MemoryContent {
        let mut content = MemoryContent::default();
        let mut current_section: Option<String> = None;
        let mut overview_lines: Vec<String> = Vec::new();

        for line in markdown.lines() {
            let trimmed = line.trim();

            // 识别章节标题
            if let Some(stripped) = trimmed.strip_prefix("## ") {
                current_section = Some(stripped.trim().to_string());
                continue;
            }

            // 跳过文件头（# 标题）和说明（> 开头）
            if trimmed.starts_with("# ") || trimmed.starts_with("> ") || trimmed.is_empty() {
                continue;
            }

            // 根据当前章节解析内容
            if let Some(ref section) = current_section {
                match section.as_str() {
                    "项目概述" => {
                        overview_lines.push(trimmed.to_string());
                    }
                    "关键决策" => {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            content.key_decisions.push(item.to_string());
                        }
                    }
                    "代码风格" => {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            content.code_style.push(item.to_string());
                        }
                    }
                    "常用模式" => {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            content.common_patterns.push(item.to_string());
                        }
                    }
                    "已知问题" => {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            content.known_issues.push(item.to_string());
                        }
                    }
                    "架构笔记" => {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            content.architecture_notes.push(item.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }

        // 设置项目概述
        if !overview_lines.is_empty() {
            content.project_overview = Some(overview_lines.join("\n"));
        }

        content
    }

    /// 获取注入到系统提示词的记忆摘要
    ///
    /// 生成精简的记忆摘要，适合注入到系统提示词中。
    pub async fn memory_summary(&self) -> String {
        let content = self.cache.read().await;

        if content.is_empty() {
            return String::new();
        }

        let mut parts = Vec::new();
        parts.push("[项目记忆]".to_string());

        if let Some(ref overview) = content.project_overview {
            // 截断过长的概述（按字符计数，避免字节长度与字符计数混用导致截断失效）
            let chars: Vec<char> = overview.chars().collect();
            let truncated = if chars.len() > 500 {
                let s: String = chars.iter().take(500).collect();
                format!("{}...", s)
            } else {
                overview.clone()
            };
            parts.push(format!("概述: {}", truncated));
        }

        if !content.key_decisions.is_empty() {
            parts.push(format!("决策: {}", content.key_decisions.join("; ")));
        }

        if !content.code_style.is_empty() {
            parts.push(format!("风格: {}", content.code_style.join("; ")));
        }

        if !content.common_patterns.is_empty() {
            parts.push(format!("模式: {}", content.common_patterns.join("; ")));
        }

        if !content.known_issues.is_empty() {
            parts.push(format!("问题: {}", content.known_issues.join("; ")));
        }

        if !content.architecture_notes.is_empty() {
            parts.push(format!("架构: {}", content.architecture_notes.join("; ")));
        }

        parts.join("\n")
    }

    /// 获取缓存的内容（只读）
    pub async fn get_cached(&self) -> MemoryContent {
        self.cache.read().await.clone()
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 创建测试用的临时目录和 MemoryManager
    fn create_test_manager() -> (TempDir, MemoryManager) {
        let temp_dir = TempDir::new().unwrap();
        let manager = MemoryManager::new(temp_dir.path().to_path_buf());
        (temp_dir, manager)
    }

    #[test]
    fn test_to_markdown_empty() {
        let content = MemoryContent::default();
        let markdown = MemoryManager::to_markdown(&content);
        assert!(markdown.contains("# SinoCode 项目记忆"));
        assert!(!markdown.contains("## 关键决策"));
    }

    #[test]
    fn test_to_markdown_with_content() {
        let content = MemoryContent {
            project_overview: Some("这是一个 Rust 项目".to_string()),
            key_decisions: vec!["选择 tokio 异步运行时".to_string()],
            code_style: vec!["使用 4 空格缩进".to_string()],
            common_patterns: Vec::new(),
            known_issues: vec!["编译速度慢".to_string()],
            architecture_notes: vec!["采用分层架构".to_string()],
        };
        let markdown = MemoryManager::to_markdown(&content);

        assert!(markdown.contains("## 项目概述"));
        assert!(markdown.contains("这是一个 Rust 项目"));
        assert!(markdown.contains("## 关键决策"));
        assert!(markdown.contains("选择 tokio 异步运行时"));
        assert!(markdown.contains("## 代码风格"));
        assert!(markdown.contains("使用 4 空格缩进"));
        assert!(markdown.contains("## 已知问题"));
        assert!(markdown.contains("编译速度慢"));
        assert!(markdown.contains("## 架构笔记"));
        assert!(markdown.contains("采用分层架构"));
    }

    #[test]
    fn test_from_markdown() {
        let markdown = r#"# SinoCode 项目记忆

> 此文件由 SinoCode 自动维护，你也可以手动编辑。

## 项目概述

这是一个 Rust 项目

## 关键决策

- 选择 tokio 异步运行时
- 使用 PostgreSQL 数据库

## 代码风格

- 使用 4 空格缩进

## 已知问题

- 编译速度慢

## 架构笔记

- 采用分层架构
"#;

        let content = MemoryManager::from_markdown(markdown);

        assert_eq!(
            content.project_overview,
            Some("这是一个 Rust 项目".to_string())
        );
        assert_eq!(content.key_decisions.len(), 2);
        assert!(content
            .key_decisions
            .contains(&"选择 tokio 异步运行时".to_string()));
        assert!(content
            .key_decisions
            .contains(&"使用 PostgreSQL 数据库".to_string()));
        assert_eq!(content.code_style.len(), 1);
        assert_eq!(content.known_issues.len(), 1);
        assert_eq!(content.architecture_notes.len(), 1);
    }

    #[test]
    fn test_roundtrip() {
        let content = MemoryContent {
            project_overview: Some("测试项目".to_string()),
            key_decisions: vec!["决策1".to_string(), "决策2".to_string()],
            code_style: vec!["风格1".to_string()],
            common_patterns: vec!["模式1".to_string()],
            known_issues: vec!["问题1".to_string()],
            architecture_notes: vec!["笔记1".to_string()],
        };

        let markdown = MemoryManager::to_markdown(&content);
        let parsed = MemoryManager::from_markdown(&markdown);

        assert_eq!(parsed.project_overview, content.project_overview);
        assert_eq!(parsed.key_decisions, content.key_decisions);
        assert_eq!(parsed.code_style, content.code_style);
        assert_eq!(parsed.common_patterns, content.common_patterns);
        assert_eq!(parsed.known_issues, content.known_issues);
        assert_eq!(parsed.architecture_notes, content.architecture_notes);
    }

    #[tokio::test]
    async fn test_save_and_load() {
        let (temp_dir, manager) = create_test_manager();

        let content = MemoryContent {
            project_overview: Some("测试项目".to_string()),
            key_decisions: vec!["选择 Rust".to_string()],
            code_style: Vec::new(),
            common_patterns: Vec::new(),
            known_issues: Vec::new(),
            architecture_notes: Vec::new(),
        };

        manager.save(&content).await.unwrap();

        // 验证文件存在
        assert!(temp_dir.path().join(MEMORY_FILE_NAME).exists());

        // 加载并验证
        let loaded = manager.load().await.unwrap();
        assert_eq!(loaded.project_overview, Some("测试项目".to_string()));
        assert_eq!(loaded.key_decisions, vec!["选择 Rust".to_string()]);
    }

    #[tokio::test]
    async fn test_add_decision() {
        let (_temp_dir, manager) = create_test_manager();

        manager
            .add_decision("选择 tokio".to_string())
            .await
            .unwrap();
        manager
            .add_decision("使用 PostgreSQL".to_string())
            .await
            .unwrap();

        // 重复添加不应增加
        manager
            .add_decision("选择 tokio".to_string())
            .await
            .unwrap();

        let content = manager.load().await.unwrap();
        assert_eq!(content.key_decisions.len(), 2);
    }

    #[tokio::test]
    async fn test_add_architecture_note() {
        let (_temp_dir, manager) = create_test_manager();

        manager
            .add_architecture_note("采用分层架构".to_string())
            .await
            .unwrap();

        let content = manager.load().await.unwrap();
        assert_eq!(content.architecture_notes.len(), 1);
        assert!(content
            .architecture_notes
            .contains(&"采用分层架构".to_string()));
    }

    #[tokio::test]
    async fn test_memory_summary_empty() {
        let (_temp_dir, manager) = create_test_manager();
        let summary = manager.memory_summary().await;
        assert!(summary.is_empty());
    }

    #[tokio::test]
    async fn test_memory_summary_with_content() {
        let (_temp_dir, manager) = create_test_manager();

        let content = MemoryContent {
            project_overview: Some("Rust 项目".to_string()),
            key_decisions: vec!["选择 tokio".to_string()],
            code_style: Vec::new(),
            common_patterns: Vec::new(),
            known_issues: Vec::new(),
            architecture_notes: Vec::new(),
        };
        manager.save(&content).await.unwrap();

        let summary = manager.memory_summary().await;
        assert!(summary.contains("[项目记忆]"));
        assert!(summary.contains("Rust 项目"));
        assert!(summary.contains("选择 tokio"));
    }

    #[test]
    fn test_memory_content_is_empty() {
        let content = MemoryContent::default();
        assert!(content.is_empty());

        let content = MemoryContent {
            project_overview: Some("有内容".to_string()),
            ..Default::default()
        };
        assert!(!content.is_empty());
    }

    #[tokio::test]
    async fn test_load_nonexistent_file() {
        let (_temp_dir, manager) = create_test_manager();
        let content = manager.load().await.unwrap();
        assert!(content.is_empty());
    }
}
