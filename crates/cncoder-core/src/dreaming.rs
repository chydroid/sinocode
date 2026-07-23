// =============================================================================
// CnCoder Core - Dreaming 自动记忆系统
// =============================================================================
// 参考 Claude Code 的 Dreaming 功能：会话结束后，系统定时扫描历史，
// 自动提炼、精炼 Memory。
//
// 设计理念：
//   - 会话结束后自动扫描历史，提炼模式、偏好和决策到长期记忆
//   - 记忆存储在 .cncoder/dreaming/memories.json
//   - 支持关键词匹配检索相关记忆，注入到 Prompt
//   - 按引用次数和创建时间排序，保留最重要的记忆
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};


/// Dreaming 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamingConfig {
    /// 是否启用 Dreaming
    pub enabled: bool,
    /// 扫描间隔（秒）
    pub scan_interval_secs: u64,
    /// 最大记忆条目数
    pub max_memory_entries: usize,
    /// 需要提炼的模式类型
    pub pattern_types: Vec<PatternType>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PatternType {
    /// 反复出现的错误
    RecurringMistakes,
    /// 共享的工作流
    SharedWorkflows,
    /// 团队偏好
    TeamPreferences,
    /// 架构决策
    ArchitecturalDecisions,
    /// 代码风格偏好
    CodeStylePreferences,
}

impl Default for DreamingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scan_interval_secs: 3600, // 1小时
            max_memory_entries: 100,
            pattern_types: vec![
                PatternType::RecurringMistakes,
                PatternType::SharedWorkflows,
                PatternType::TeamPreferences,
                PatternType::ArchitecturalDecisions,
            ],
        }
    }
}

/// 提炼出的记忆条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamMemory {
    /// 记忆 ID
    pub id: String,
    /// 模式类型
    pub pattern_type: PatternType,
    /// 记忆内容
    pub content: String,
    /// 来源会话 ID
    pub source_session_id: Option<String>,
    /// 提炼时间
    pub created_at: DateTime<Utc>,
    /// 被引用次数（衡量重要性）
    pub reference_count: u32,
    /// 最后引用时间
    pub last_referenced: Option<DateTime<Utc>>,
}

/// Dreaming 引擎
pub struct DreamingEngine {
    config: DreamingConfig,
    memory_path: PathBuf,
    memories: Vec<DreamMemory>,
}

impl DreamingEngine {
    pub fn new(config: DreamingConfig, project_root: &Path) -> Self {
        let memory_path = project_root.join(".cncoder").join("dreaming");
        let mut engine = Self {
            config,
            memory_path,
            memories: Vec::new(),
        };
        let _ = engine.load_memories().map_err(|e| {
            tracing::warn!("加载记忆失败: {}", e);
        });
        engine
    }

    /// 加载已有记忆
    ///
    /// R10-F6: 记忆文件损坏时备份原文件（避免下次保存覆盖导致永久丢失），
    /// 再回退为空列表，并在日志中记录备份路径供用户恢复。
    fn load_memories(&mut self) -> Result<(), String> {
        let file = self.memory_path.join("memories.json");
        if file.exists() {
            let content = std::fs::read_to_string(&file)
                .map_err(|e| format!("读取记忆文件失败: {}", e))?;
            self.memories = serde_json::from_str(&content).unwrap_or_else(|e| {
                let backup = file.with_extension(format!(
                    "json.corrupt-{}",
                    chrono::Utc::now().timestamp()
                ));
                let backup_msg = if std::fs::rename(&file, &backup).is_ok() {
                    format!("原文件已备份至 {:?}", backup)
                } else {
                    "备份失败".to_string()
                };
                tracing::warn!(
                    "记忆文件解析失败，使用空列表: {} (文件: {:?}, {})",
                    e, file, backup_msg
                );
                Vec::new()
            });
        }
        Ok(())
    }

    /// 保存记忆到磁盘
    fn save_memories(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.memory_path)
            .map_err(|e| format!("创建记忆目录失败: {}", e))?;
        let file = self.memory_path.join("memories.json");
        let content = serde_json::to_string_pretty(&self.memories)
            .map_err(|e| format!("序列化记忆失败: {}", e))?;
        std::fs::write(&file, content)
            .map_err(|e| format!("写入记忆文件失败: {}", e))?;
        Ok(())
    }

    /// 从会话历史中提炼记忆
    pub fn extract_from_session(
        &mut self,
        session_messages: &[cncoder_models::types::ChatMessage],
        session_id: &str,
    ) -> Vec<DreamMemory> {
        let mut new_memories = Vec::new();

        // 分析消息中的模式
        let mut error_patterns: HashMap<String, u32> = HashMap::new();
        let mut workflow_patterns: Vec<String> = Vec::new();
        let mut decision_patterns: Vec<String> = Vec::new();

        for msg in session_messages {
            // P6.4: 用 as_text() 替代 Deref，避免 Blocks 变体静默返回空字符串
            // 导致错误模式/工作流模式/决策模式检测全部静默失败
            let content = msg.content.as_text();

            // 检测反复出现的错误
            if content.contains("error")
                || content.contains("Error")
                || content.contains("失败")
                || content.contains("错误")
            {
                let key = extract_error_key(&content);
                *error_patterns.entry(key).or_default() += 1;
            }

            // 检测工作流模式
            if (content.contains("先") && content.contains("然后"))
                || (content.contains("first") && content.contains("then"))
            {
                workflow_patterns.push(content.chars().take(200).collect());
            }

            // 检测架构决策
            if content.contains("决定")
                || content.contains("选择")
                || content.contains("decided")
                || content.contains("chose")
                || (content.contains("使用") && content.contains("而不是"))
            {
                decision_patterns.push(content.chars().take(200).collect());
            }
        }

        // 生成记忆条目
        let now = Utc::now();
        // 为每条记忆生成唯一 ID（原实现所有条目共享同一时间戳导致 ID 重复）
        let mut id_counter: u32 = 0;
        let ts = now.timestamp_millis();

        for (error, count) in error_patterns {
            if count >= 2 {
                // 出现2次以上的错误才记录
                id_counter += 1;
                new_memories.push(DreamMemory {
                    id: format!("dream_{}_{}", ts, id_counter),
                    pattern_type: PatternType::RecurringMistakes,
                    content: format!("反复出现的错误（{}次）: {}", count, error),
                    source_session_id: Some(session_id.to_string()),
                    created_at: now,
                    reference_count: 0,
                    last_referenced: None,
                });
            }
        }

        for workflow in workflow_patterns {
            id_counter += 1;
            new_memories.push(DreamMemory {
                id: format!("dream_{}_{}", ts, id_counter),
                pattern_type: PatternType::SharedWorkflows,
                content: format!("工作流模式: {}", workflow),
                source_session_id: Some(session_id.to_string()),
                created_at: now,
                reference_count: 0,
                last_referenced: None,
            });
        }

        for decision in decision_patterns {
            id_counter += 1;
            new_memories.push(DreamMemory {
                id: format!("dream_{}_{}", ts, id_counter),
                pattern_type: PatternType::ArchitecturalDecisions,
                content: format!("架构决策: {}", decision),
                source_session_id: Some(session_id.to_string()),
                created_at: now,
                reference_count: 0,
                last_referenced: None,
            });
        }

        // 合并到现有记忆（去重）
        for memory in &new_memories {
            let is_duplicate = self.memories.iter().any(|m| {
                m.pattern_type == memory.pattern_type
                    && similar_content(&m.content, &memory.content)
            });
            if !is_duplicate {
                self.memories.push(memory.clone());
            }
        }

        // 裁剪到最大条目数
        if self.memories.len() > self.config.max_memory_entries {
            // 按引用次数和创建时间排序，保留重要的
            self.memories.sort_by(|a, b| {
                b.reference_count
                    .cmp(&a.reference_count)
                    .then(b.created_at.cmp(&a.created_at))
            });
            self.memories.truncate(self.config.max_memory_entries);
        }

        let _ = self.save_memories().map_err(|e| {
            tracing::warn!("保存记忆失败: {}", e);
        });
        new_memories
    }

    /// 获取相关记忆（用于注入到 Prompt）
    pub fn get_relevant_memories(&mut self, query: &str, limit: usize) -> Vec<DreamMemory> {
        // 简单关键词匹配
        let query_lower = query.to_lowercase();
        let mut scored: Vec<(usize, f64)> = self
            .memories
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let content_lower = m.content.to_lowercase();
                let score = query_lower
                    .split_whitespace()
                    .filter(|w| content_lower.contains(*w))
                    .count() as f64;
                // 加权：引用次数越多的记忆越重要
                let weighted = score + (m.reference_count as f64 * 0.5);
                (i, weighted)
            })
            .filter(|(_, s)| *s > 0.0)
            .collect();

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        // 先更新引用计数
        let take_count = limit.min(scored.len());
        for (idx, _) in &scored[..take_count] {
            self.memories[*idx].reference_count += 1;
            self.memories[*idx].last_referenced = Some(Utc::now());
        }

        let _ = self.save_memories().map_err(|e| {
            tracing::warn!("保存记忆失败: {}", e);
        });

        // 然后收集结果（克隆以避免借用冲突）
        scored
            .iter()
            .take(limit)
            .map(|(i, _)| self.memories[*i].clone())
            .collect()
    }

    /// 生成 Dreaming 报告（写入 CNCODER.md）
    pub fn generate_memory_report(&self) -> String {
        let mut report = String::new();
        report.push_str("# CnCoder 自动记忆\n\n");
        report.push_str("<!-- 此文件由 Dreaming 系统自动生成和维护 -->\n\n");

        // 按类型分组
        let mut grouped: HashMap<PatternType, Vec<&DreamMemory>> = HashMap::new();
        for memory in &self.memories {
            grouped
                .entry(memory.pattern_type.clone())
                .or_default()
                .push(memory);
        }

        for (pattern_type, memories) in &grouped {
            let type_name = match pattern_type {
                PatternType::RecurringMistakes => "## 反复出现的错误\n",
                PatternType::SharedWorkflows => "## 工作流模式\n",
                PatternType::TeamPreferences => "## 团队偏好\n",
                PatternType::ArchitecturalDecisions => "## 架构决策\n",
                PatternType::CodeStylePreferences => "## 代码风格偏好\n",
            };
            report.push_str(type_name);
            for memory in memories {
                report.push_str(&format!(
                    "- {} (引用 {} 次)\n",
                    memory.content, memory.reference_count
                ));
            }
            report.push('\n');
        }

        report
    }

    /// 获取记忆数量
    pub fn memory_count(&self) -> usize {
        self.memories.len()
    }

    /// 获取所有记忆引用
    pub fn memories(&self) -> &[DreamMemory] {
        &self.memories
    }

    /// 获取配置引用
    pub fn config(&self) -> &DreamingConfig {
        &self.config
    }
}

/// 提取错误的关键信息（去重用）
fn extract_error_key(content: &str) -> String {
    // 取前100个字符作为错误标识
    content.chars().take(100).collect()
}

/// 判断两段内容是否相似（简单实现）
fn similar_content(a: &str, b: &str) -> bool {
    // Jaccard 相似度
    let a_words: std::collections::HashSet<String> = a
        .to_lowercase()
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    let b_words: std::collections::HashSet<String> = b
        .to_lowercase()
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();

    if a_words.is_empty() || b_words.is_empty() {
        return false;
    }

    let intersection = a_words.intersection(&b_words).count();
    let union = a_words.union(&b_words).count();

    (intersection as f64) / (union as f64) > 0.5
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dreaming_config_default() {
        let config = DreamingConfig::default();
        assert!(config.enabled);
        assert_eq!(config.scan_interval_secs, 3600);
    }

    #[test]
    fn test_similar_content() {
        assert!(similar_content(
            "hello world foo bar",
            "hello world foo baz"
        ));
        assert!(!similar_content(
            "hello world",
            "completely different text here"
        ));
    }

    #[test]
    fn test_extract_error_key() {
        let key = extract_error_key(
            "This is a very long error message that exceeds 100 characters and should be truncated to fit within the key length limit for deduplication purposes",
        );
        assert!(key.len() <= 100);
    }

    #[test]
    fn test_dreaming_engine_new() {
        let dir = tempfile::tempdir().unwrap();
        let engine = DreamingEngine::new(DreamingConfig::default(), dir.path());
        assert!(engine.memories.is_empty());
    }

    #[test]
    fn test_extract_from_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = DreamingEngine::new(DreamingConfig::default(), dir.path());

        let messages = vec![
            cncoder_models::types::ChatMessage::assistant("编译错误: 找不到模块 foo"),
            cncoder_models::types::ChatMessage::assistant("编译错误: 找不到模块 foo"),
        ];

        let new_memories = engine.extract_from_session(&messages, "test_session");
        assert!(!new_memories.is_empty());
    }

    #[test]
    fn test_get_relevant_memories() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = DreamingEngine::new(DreamingConfig::default(), dir.path());

        // 先添加一些记忆
        let messages = vec![
            cncoder_models::types::ChatMessage::assistant("编译错误: 找不到模块 foo"),
            cncoder_models::types::ChatMessage::assistant("编译错误: 找不到模块 foo"),
        ];
        engine.extract_from_session(&messages, "test_session");

        // 搜索相关记忆
        let relevant = engine.get_relevant_memories("编译错误", 5);
        // 应该能找到相关记忆
        assert!(!relevant.is_empty() || engine.memory_count() == 0);
    }

    #[test]
    fn test_generate_memory_report() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = DreamingEngine::new(DreamingConfig::default(), dir.path());

        let messages = vec![
            cncoder_models::types::ChatMessage::assistant("编译错误: 找不到模块 foo"),
            cncoder_models::types::ChatMessage::assistant("编译错误: 找不到模块 foo"),
        ];
        engine.extract_from_session(&messages, "test_session");

        let report = engine.generate_memory_report();
        assert!(report.contains("CnCoder 自动记忆"));
    }

    #[test]
    fn test_dreaming_config_serialization() {
        let config = DreamingConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: DreamingConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.enabled, config.enabled);
        assert_eq!(deserialized.scan_interval_secs, config.scan_interval_secs);
    }

    #[test]
    fn test_pattern_type_serialization() {
        let pt = PatternType::RecurringMistakes;
        let json = serde_json::to_string(&pt).unwrap();
        assert!(json.contains("recurring_mistakes"));

        let pt = PatternType::ArchitecturalDecisions;
        let json = serde_json::to_string(&pt).unwrap();
        assert!(json.contains("architectural_decisions"));
    }

    #[test]
    fn test_dream_memory_serialization() {
        let memory = DreamMemory {
            id: "dream_1234567890".to_string(),
            pattern_type: PatternType::SharedWorkflows,
            content: "测试记忆".to_string(),
            source_session_id: Some("session_1".to_string()),
            created_at: Utc::now(),
            reference_count: 3,
            last_referenced: Some(Utc::now()),
        };
        let json = serde_json::to_string(&memory).unwrap();
        let deserialized: DreamMemory = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, memory.id);
        assert_eq!(deserialized.content, memory.content);
        assert_eq!(deserialized.reference_count, 3);
    }
}
