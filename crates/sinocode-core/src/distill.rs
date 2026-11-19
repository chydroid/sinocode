// =============================================================================
// SinoCode Core - Distill 自我改进引擎
// =============================================================================
// /distill 功能：
// 1. 分析会话历史中的工具调用序列
// 2. 发现重复出现的工作流模式（n-gram 子序列匹配）
// 3. 将高频模式打包为可复用的技能（Skill）
// 4. 生成的技能保存为 Markdown 文件，可被插件系统加载
//
// 与 Dreaming 引擎互补：
// - Dreaming：提取事实性记忆（决策、偏好、架构笔记）
// - Distill：提取程序性记忆（工作流、操作序列、技能）
//
// ⚠️ 状态：孤岛模块（R10-DEEP-016 标记）
// DistillEngine 的顶层入口（with_defaults / distill_and_save）从未被项目内
// 任何生产代码调用，仅在 lib.rs 通过 pub use 重新导出但无消费者。
// 模块内部形成完整调用链（distill_and_save → analyze / distill_skills /
// save_skills），但该链路在生产代码中从未被触发。
//
// 注意：slash_commands.rs 中虽有 /distill 斜杠命令，但其 build_distill_prompt
// 只生成提示词交由 LLM 执行，并未调用本模块的 Rust API。
//
// 当前仅作为设计储备保留。如需启用，最自然的接入点是在 /distill 命令的
// handler 中调用 DistillEngine::distill_and_save，传入会话历史并指定
// 输出目录（如 ~/.sinocode/skills/）。
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// 工具调用记录（从会话历史中提取）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    /// 工具名称
    pub tool_name: String,
    /// 调用参数摘要（用于模式匹配，非完整参数）
    pub args_summary: String,
    /// 调用时间戳
    pub timestamp: DateTime<Utc>,
}

impl ToolCallRecord {
    /// 创建新的工具调用记录
    pub fn new(tool_name: impl Into<String>, args_summary: impl Into<String>) -> Self {
        Self {
            tool_name: tool_name.into(),
            args_summary: args_summary.into(),
            timestamp: Utc::now(),
        }
    }

    /// 模式签名（用于匹配：工具名 + 参数摘要前缀）
    pub fn signature(&self) -> String {
        // 取参数摘要的前 50 个字符作为签名，避免过长
        let args_prefix: String = self.args_summary.chars().take(50).collect();
        format!("{}({})", self.tool_name, args_prefix)
    }

    /// 简化签名（仅工具名，用于粗粒度模式匹配）
    pub fn tool_signature(&self) -> &str {
        &self.tool_name
    }
}

/// 会话的工具调用序列
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionToolSequence {
    /// 会话 ID
    pub session_id: String,
    /// 工具调用序列（按时间顺序）
    pub calls: Vec<ToolCallRecord>,
}

/// 发现的工作流模式
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowPattern {
    /// 模式 ID
    pub id: String,
    /// 模式名称（自动生成或手动命名）
    pub name: String,
    /// 工具调用序列签名（工具名列表）
    pub tool_sequence: Vec<String>,
    /// 出现次数
    pub occurrence_count: usize,
    /// 出现的会话 ID 列表
    pub source_sessions: Vec<String>,
    /// 首次发现时间
    pub first_seen: DateTime<Utc>,
    /// 最后发现时间
    pub last_seen: DateTime<Utc>,
    /// 模式描述（自动生成）
    pub description: String,
}

impl WorkflowPattern {
    /// 是否值得提炼为技能（出现次数 >= 阈值）
    pub fn is_distillable(&self, min_occurrences: usize) -> bool {
        self.occurrence_count >= min_occurrences && self.tool_sequence.len() >= 2
    }

    /// 生成技能文件名
    pub fn skill_filename(&self) -> String {
        format!("{}.md", self.name.replace(' ', "-").to_lowercase())
    }
}

/// 提炼出的技能定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistilledSkill {
    /// 技能名称
    pub name: String,
    /// 技能描述
    pub description: String,
    /// 触发条件（什么样的任务适合使用此技能）
    pub trigger: String,
    /// 工作流步骤
    pub steps: Vec<String>,
    /// 来源模式 ID
    pub source_pattern_id: String,
    /// 创建时间
    pub created_at: DateTime<Utc>,
}

impl DistilledSkill {
    /// 转为 SKILL.md 格式的 Markdown
    pub fn to_markdown(&self) -> String {
        let mut md = format!("# {}\n\n", self.name);
        md.push_str(&format!(
            "> 自动提炼的技能（源自工作流模式 {}）\n\n",
            self.source_pattern_id
        ));
        md.push_str(&format!(
            "**创建时间**: {}\n\n",
            self.created_at.format("%Y-%m-%d %H:%M")
        ));
        md.push_str("## 描述\n\n");
        md.push_str(&self.description);
        md.push_str("\n\n## 触发条件\n\n");
        md.push_str(&self.trigger);
        md.push_str("\n\n## 工作流步骤\n\n");
        for (i, step) in self.steps.iter().enumerate() {
            md.push_str(&format!("{}. {}\n", i + 1, step));
        }
        md
    }
}

/// Distill 引擎配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistillConfig {
    /// 最小模式长度（工具调用次数）
    pub min_pattern_length: usize,
    /// 最大模式长度
    pub max_pattern_length: usize,
    /// 最小出现次数（才值得提炼为技能）
    pub min_occurrences: usize,
    /// 最多保留的技能数量
    pub max_skills: usize,
}

impl Default for DistillConfig {
    fn default() -> Self {
        Self {
            min_pattern_length: 2,
            max_pattern_length: 8,
            min_occurrences: 2,
            max_skills: 20,
        }
    }
}

/// Distill 自我改进引擎
///
/// 分析会话工具调用历史，发现重复模式，提炼为可复用技能。
pub struct DistillEngine {
    config: DistillConfig,
}

impl DistillEngine {
    /// 创建 Distill 引擎
    pub fn new(config: DistillConfig) -> Self {
        Self { config }
    }

    /// 使用默认配置创建
    pub fn with_defaults() -> Self {
        Self::new(DistillConfig::default())
    }

    /// 分析会话序列，发现工作流模式
    ///
    /// 算法：n-gram 子序列匹配
    /// 1. 对每个会话，提取所有长度为 n 的工具名子序列（n 从 min 到 max）
    /// 2. 统计每个子序列在所有会话中的出现次数
    /// 3. 出现次数 >= min_occurrences 的子序列作为候选模式
    /// 4. 去重：移除被更长模式包含的短模式
    pub fn analyze(&self, sessions: &[SessionToolSequence]) -> Vec<WorkflowPattern> {
        let mut pattern_counts: HashMap<Vec<String>, Vec<String>> = HashMap::new();
        let mut pattern_first_seen: HashMap<Vec<String>, DateTime<Utc>> = HashMap::new();
        let mut pattern_last_seen: HashMap<Vec<String>, DateTime<Utc>> = HashMap::new();

        // 1. 提取所有 n-gram 并统计
        for session in sessions {
            let tool_names: Vec<&str> = session.calls.iter().map(|c| c.tool_signature()).collect();

            // n 从 1 起：`windows(0)` 会 panic，而 `len() < 0` 恒假挡不住它。
            // 长度 0 的模式本身无意义，配置传 0 时按 1 生效。
            let min_len = self.config.min_pattern_length.max(1);
            for n in min_len..=self.config.max_pattern_length {
                if tool_names.len() < n {
                    continue;
                }
                for window in tool_names.windows(n) {
                    let key: Vec<String> = window.iter().map(|s| s.to_string()).collect();
                    pattern_counts
                        .entry(key.clone())
                        .or_default()
                        .push(session.session_id.clone());

                    // 更新时间戳
                    let first_call_time = session
                        .calls
                        .first()
                        .map(|c| c.timestamp)
                        .unwrap_or_else(Utc::now);
                    let last_call_time = session
                        .calls
                        .last()
                        .map(|c| c.timestamp)
                        .unwrap_or_else(Utc::now);
                    pattern_first_seen
                        .entry(key.clone())
                        .and_modify(|t| {
                            if *t > first_call_time {
                                *t = first_call_time;
                            }
                        })
                        .or_insert(first_call_time);
                    pattern_last_seen
                        .entry(key.clone())
                        .and_modify(|t| {
                            if *t < last_call_time {
                                *t = last_call_time;
                            }
                        })
                        .or_insert(last_call_time);
                }
            }
        }

        // 2. 筛选出现次数 >= min_occurrences 的模式
        let mut candidates: Vec<WorkflowPattern> = pattern_counts
            .into_iter()
            .filter(|(_, sessions)| {
                // 注意：同一会话内多次出现也算
                sessions.len() >= self.config.min_occurrences
            })
            .map(|(tool_sequence, occurrences)| {
                // Bug 修复：pattern_counts 按「出现次数」累积，每个出现（含同一会话内
                // 的多个窗口）都会 push 一次 session_id，导致 source_sessions 含大量
                // 重复，且 distill_skill 据此打印"出现在 N 个会话中"时把重复当成不同会话，
                // 会话数被显著夸大。此处去重：occurrence_count 保留总出现次数，
                // source_sessions 去重后只表示"不重复的会话列表"。
                let occurrence_count = occurrences.len();
                let mut seen = std::collections::HashSet::new();
                let source_sessions: Vec<String> = occurrences
                    .into_iter()
                    .filter(|sid| seen.insert(sid.clone()))
                    .collect();
                let first_seen = pattern_first_seen
                    .get(&tool_sequence)
                    .copied()
                    .unwrap_or_else(Utc::now);
                let last_seen = pattern_last_seen
                    .get(&tool_sequence)
                    .copied()
                    .unwrap_or_else(Utc::now);
                let name = Self::generate_pattern_name(&tool_sequence);
                let description = Self::generate_description(&tool_sequence, occurrence_count);
                WorkflowPattern {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    tool_sequence,
                    occurrence_count,
                    source_sessions,
                    first_seen,
                    last_seen,
                    description,
                }
            })
            .collect();

        // 3. 去重：移除被更长模式完全包含的短模式
        candidates.sort_by(|a, b| {
            // 先按长度降序，再按出现次数降序
            b.tool_sequence
                .len()
                .cmp(&a.tool_sequence.len())
                .then_with(|| b.occurrence_count.cmp(&a.occurrence_count))
        });

        let mut filtered: Vec<WorkflowPattern> = Vec::new();
        for candidate in candidates {
            let is_subsequence = filtered.iter().any(|existing| {
                Self::is_subsequence_of(&candidate.tool_sequence, &existing.tool_sequence)
            });
            if !is_subsequence {
                filtered.push(candidate);
            }
        }

        // 4. 截断到 max_skills
        filtered.truncate(self.config.max_skills);
        info!("Distill 分析完成: 发现 {} 个工作流模式", filtered.len());
        filtered
    }

    /// 将工作流模式提炼为技能
    pub fn distill_skill(&self, pattern: &WorkflowPattern) -> Option<DistilledSkill> {
        if !pattern.is_distillable(self.config.min_occurrences) {
            return None;
        }

        let steps: Vec<String> = pattern
            .tool_sequence
            .iter()
            .map(|tool| format!("调用 {} 工具", tool))
            .collect();

        let trigger = format!(
            "当需要执行类似以下操作序列时：{}",
            pattern.tool_sequence.join(" → ")
        );

        let description = format!(
            "此技能源自 {} 次重复出现的工作流模式（出现在 {} 个会话中）。{}",
            pattern.occurrence_count,
            pattern.source_sessions.len(),
            pattern.description
        );

        Some(DistilledSkill {
            name: pattern.name.clone(),
            description,
            trigger,
            steps,
            source_pattern_id: pattern.id.clone(),
            created_at: Utc::now(),
        })
    }

    /// 批量提炼技能
    pub fn distill_skills(&self, patterns: &[WorkflowPattern]) -> Vec<DistilledSkill> {
        patterns
            .iter()
            .filter_map(|p| self.distill_skill(p))
            .collect()
    }

    /// 保存技能到文件
    pub fn save_skill(skill: &DistilledSkill, output_dir: &Path) -> CoreResult<PathBuf> {
        std::fs::create_dir_all(output_dir).map_err(CoreError::IoError)?;
        let filename = format!("{}.md", skill.name.replace(' ', "-").to_lowercase());
        let path = output_dir.join(&filename);
        let md = skill.to_markdown();
        std::fs::write(&path, &md).map_err(CoreError::IoError)?;
        info!("保存技能到: {:?}", path);
        Ok(path)
    }

    /// 批量保存技能
    pub fn save_skills(skills: &[DistilledSkill], output_dir: &Path) -> CoreResult<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for skill in skills {
            match Self::save_skill(skill, output_dir) {
                Ok(path) => paths.push(path),
                Err(e) => warn!("保存技能 {} 失败: {}", skill.name, e),
            }
        }
        Ok(paths)
    }

    /// 完整的 distill 流程：分析 → 提炼 → 保存
    pub fn distill_and_save(
        &self,
        sessions: &[SessionToolSequence],
        output_dir: &Path,
    ) -> CoreResult<Vec<DistilledSkill>> {
        let patterns = self.analyze(sessions);
        let skills = self.distill_skills(&patterns);
        if !skills.is_empty() {
            Self::save_skills(&skills, output_dir)?;
        }
        info!("Distill 完成: 提炼了 {} 个技能", skills.len());
        Ok(skills)
    }

    /// 生成模式名称
    fn generate_pattern_name(tool_sequence: &[String]) -> String {
        let abbreviated: Vec<String> = tool_sequence
            .iter()
            .map(|t| {
                // 取工具名的前 4 个字符作为缩写
                let chars: Vec<char> = t.chars().take(4).collect();
                chars.into_iter().collect()
            })
            .collect();
        format!("workflow-{}", abbreviated.join("-"))
    }

    /// 生成模式描述
    fn generate_description(tool_sequence: &[String], count: usize) -> String {
        format!(
            "重复出现 {} 次的工具调用序列: {}",
            count,
            tool_sequence.join(" → ")
        )
    }

    /// 检查 sub 是否是 full 的子序列
    fn is_subsequence_of(sub: &[String], full: &[String]) -> bool {
        if sub.len() >= full.len() {
            return false;
        }
        // 检查 sub 是否作为连续子序列出现在 full 中
        if full.len() < sub.len() {
            return false;
        }
        for i in 0..=(full.len() - sub.len()) {
            if full[i..i + sub.len()] == *sub {
                return true;
            }
        }
        false
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_sequence(session_id: &str, tools: &[&str]) -> SessionToolSequence {
        let calls: Vec<ToolCallRecord> =
            tools.iter().map(|t| ToolCallRecord::new(*t, "")).collect();
        SessionToolSequence {
            session_id: session_id.to_string(),
            calls,
        }
    }

    #[test]
    fn test_tool_call_record_signature() {
        let record = ToolCallRecord::new("read_file", "path/to/file.rs");
        let sig = record.signature();
        assert!(sig.contains("read_file"));
        assert!(sig.contains("path/to/file.rs"));
    }

    #[test]
    fn test_tool_call_record_signature_truncation() {
        let long_args = "a".repeat(100);
        let record = ToolCallRecord::new("write_file", &long_args);
        let sig = record.signature();
        // 签名应截断参数摘要
        assert!(sig.len() < 100);
    }

    #[test]
    fn test_workflow_pattern_is_distillable() {
        let pattern = WorkflowPattern {
            id: "test".to_string(),
            name: "test".to_string(),
            tool_sequence: vec!["read".to_string(), "write".to_string()],
            occurrence_count: 3,
            source_sessions: vec!["s1".to_string(), "s2".to_string(), "s3".to_string()],
            first_seen: Utc::now(),
            last_seen: Utc::now(),
            description: "test".to_string(),
        };
        assert!(pattern.is_distillable(2));
        assert!(!pattern.is_distillable(5));
    }

    #[test]
    fn test_workflow_pattern_skill_filename() {
        let pattern = WorkflowPattern {
            id: "test".to_string(),
            name: "My Workflow".to_string(),
            tool_sequence: vec![],
            occurrence_count: 0,
            source_sessions: vec![],
            first_seen: Utc::now(),
            last_seen: Utc::now(),
            description: "".to_string(),
        };
        assert_eq!(pattern.skill_filename(), "my-workflow.md");
    }

    #[test]
    fn test_analyze_finds_repeated_pattern() {
        let engine = DistillEngine::with_defaults();
        let sessions = vec![
            make_sequence("s1", &["read_file", "edit_file", "write_file"]),
            make_sequence("s2", &["read_file", "edit_file", "write_file"]),
        ];

        let patterns = engine.analyze(&sessions);
        assert!(!patterns.is_empty());

        // 应该找到 read_file → edit_file → write_file 模式
        let full_pattern = patterns.iter().find(|p| p.tool_sequence.len() == 3);
        assert!(full_pattern.is_some());
        let full_pattern = full_pattern.unwrap();
        assert_eq!(full_pattern.occurrence_count, 2);
        assert!(full_pattern.source_sessions.contains(&"s1".to_string()));
        assert!(full_pattern.source_sessions.contains(&"s2".to_string()));
    }

    #[test]
    fn test_analyze_no_repeated_pattern() {
        let engine = DistillEngine::with_defaults();
        let sessions = vec![
            make_sequence("s1", &["read_file", "edit_file"]),
            make_sequence("s2", &["bash", "grep"]),
        ];

        let patterns = engine.analyze(&sessions);
        // 没有重复模式
        assert!(patterns.is_empty());
    }

    #[test]
    fn test_analyze_single_session() {
        let engine = DistillEngine::with_defaults();
        let sessions = vec![make_sequence(
            "s1",
            &["read_file", "edit_file", "read_file", "edit_file"],
        )];

        let patterns = engine.analyze(&sessions);
        // 同一会话内重复的模式也应该被发现
        assert!(!patterns.is_empty());
    }

    #[test]
    fn test_analyze_deduplication() {
        let engine = DistillEngine::with_defaults();
        let sessions = vec![
            make_sequence("s1", &["read_file", "edit_file", "write_file"]),
            make_sequence("s2", &["read_file", "edit_file", "write_file"]),
        ];

        let patterns = engine.analyze(&sessions);
        // 不应该同时有 [read_file, edit_file] 和 [read_file, edit_file, write_file]
        // 因为前者是后者的子序列
        let has_two = patterns.iter().any(|p| {
            p.tool_sequence.len() == 2 && p.tool_sequence == vec!["read_file", "edit_file"]
        });
        let has_three = patterns.iter().any(|p| p.tool_sequence.len() == 3);
        // 如果有三长度模式，不应有被其包含的二长度模式
        if has_three {
            assert!(!has_two || patterns.len() == 1);
        }
    }

    #[test]
    fn test_analyze_respects_min_occurrences() {
        let config = DistillConfig {
            min_pattern_length: 2,
            max_pattern_length: 5,
            min_occurrences: 5, // 高阈值
            max_skills: 10,
        };
        let engine = DistillEngine::new(config);
        let sessions = vec![
            make_sequence("s1", &["read", "write"]),
            make_sequence("s2", &["read", "write"]),
        ];

        let patterns = engine.analyze(&sessions);
        // 只出现 2 次，不满足 5 次阈值
        assert!(patterns.is_empty());
    }

    /// `min_pattern_length = 0` 时 `tool_names.len() < n` 恒假，守卫失效，
    /// `windows(0)` 直接 panic。配置是 `Deserialize` 公开类型，外部可传 0。
    #[test]
    fn test_analyze_zero_min_pattern_length_does_not_panic() {
        let config = DistillConfig {
            min_pattern_length: 0,
            max_pattern_length: 3,
            min_occurrences: 2,
            max_skills: 10,
        };
        let engine = DistillEngine::new(config);
        let sessions = vec![
            make_sequence("s1", &["read", "write"]),
            make_sequence("s2", &["read", "write"]),
        ];

        let patterns = engine.analyze(&sessions);
        // 长度 0 的模式无意义，不应出现在结果里
        assert!(patterns.iter().all(|p| !p.tool_sequence.is_empty()));
    }

    #[test]
    fn test_analyze_respects_max_skills() {
        let config = DistillConfig {
            min_pattern_length: 1,
            max_pattern_length: 3,
            min_occurrences: 2,
            max_skills: 2,
        };
        let engine = DistillEngine::new(config);
        let sessions = vec![
            make_sequence("s1", &["a", "b", "c", "d"]),
            make_sequence("s2", &["a", "b", "c", "d"]),
        ];

        let patterns = engine.analyze(&sessions);
        assert!(patterns.len() <= 2);
    }

    #[test]
    fn test_distill_skill() {
        let engine = DistillEngine::with_defaults();
        let pattern = WorkflowPattern {
            id: "p1".to_string(),
            name: "test-workflow".to_string(),
            tool_sequence: vec![
                "read_file".to_string(),
                "edit_file".to_string(),
                "write_file".to_string(),
            ],
            occurrence_count: 3,
            source_sessions: vec!["s1".to_string(), "s2".to_string(), "s3".to_string()],
            first_seen: Utc::now(),
            last_seen: Utc::now(),
            description: "test".to_string(),
        };

        let skill = engine.distill_skill(&pattern);
        assert!(skill.is_some());
        let skill = skill.unwrap();
        assert_eq!(skill.name, "test-workflow");
        assert_eq!(skill.steps.len(), 3);
        assert!(skill.trigger.contains("read_file"));
        assert!(skill.description.contains("3"));
    }

    #[test]
    fn test_distill_skill_not_distillable() {
        let engine = DistillEngine::with_defaults();
        let pattern = WorkflowPattern {
            id: "p1".to_string(),
            name: "test".to_string(),
            tool_sequence: vec!["read".to_string()],
            occurrence_count: 1,
            source_sessions: vec!["s1".to_string()],
            first_seen: Utc::now(),
            last_seen: Utc::now(),
            description: "test".to_string(),
        };

        let skill = engine.distill_skill(&pattern);
        assert!(skill.is_none());
    }

    #[test]
    fn test_distill_skills_batch() {
        let engine = DistillEngine::with_defaults();
        let patterns = vec![
            WorkflowPattern {
                id: "p1".to_string(),
                name: "workflow-1".to_string(),
                tool_sequence: vec!["read".to_string(), "write".to_string()],
                occurrence_count: 3,
                source_sessions: vec!["s1".to_string()],
                first_seen: Utc::now(),
                last_seen: Utc::now(),
                description: "test".to_string(),
            },
            WorkflowPattern {
                id: "p2".to_string(),
                name: "workflow-2".to_string(),
                tool_sequence: vec!["grep".to_string(), "edit".to_string()],
                occurrence_count: 2,
                source_sessions: vec!["s2".to_string()],
                first_seen: Utc::now(),
                last_seen: Utc::now(),
                description: "test".to_string(),
            },
        ];

        let skills = engine.distill_skills(&patterns);
        assert_eq!(skills.len(), 2);
    }

    #[test]
    fn test_save_skill() {
        let tmp = TempDir::new().unwrap();
        let skill = DistilledSkill {
            name: "Test Skill".to_string(),
            description: "test description".to_string(),
            trigger: "test trigger".to_string(),
            steps: vec!["step1".to_string(), "step2".to_string()],
            source_pattern_id: "p1".to_string(),
            created_at: Utc::now(),
        };

        let path = DistillEngine::save_skill(&skill, tmp.path()).unwrap();
        assert!(path.exists());
        assert_eq!(path.file_name().unwrap(), "test-skill.md");

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("# Test Skill"));
        assert!(content.contains("step1"));
    }

    #[test]
    fn test_distill_and_save() {
        let tmp = TempDir::new().unwrap();
        let engine = DistillEngine::with_defaults();
        let sessions = vec![
            make_sequence("s1", &["read_file", "edit_file", "write_file"]),
            make_sequence("s2", &["read_file", "edit_file", "write_file"]),
            make_sequence("s3", &["read_file", "edit_file", "write_file"]),
        ];

        let skills = engine.distill_and_save(&sessions, tmp.path()).unwrap();
        assert!(!skills.is_empty());

        // 验证文件已保存
        let skill_files: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().collect();
        assert!(!skill_files.is_empty());
    }

    #[test]
    fn test_distill_and_save_no_patterns() {
        let tmp = TempDir::new().unwrap();
        let engine = DistillEngine::with_defaults();
        let sessions = vec![make_sequence("s1", &["a"]), make_sequence("s2", &["b"])];

        let skills = engine.distill_and_save(&sessions, tmp.path()).unwrap();
        assert!(skills.is_empty());
    }

    #[test]
    fn test_skill_to_markdown() {
        let skill = DistilledSkill {
            name: "My Skill".to_string(),
            description: "A test skill".to_string(),
            trigger: "When doing X".to_string(),
            steps: vec!["Do A".to_string(), "Do B".to_string()],
            source_pattern_id: "p1".to_string(),
            created_at: Utc::now(),
        };

        let md = skill.to_markdown();
        assert!(md.contains("# My Skill"));
        assert!(md.contains("A test skill"));
        assert!(md.contains("When doing X"));
        assert!(md.contains("1. Do A"));
        assert!(md.contains("2. Do B"));
    }

    #[test]
    fn test_generate_pattern_name() {
        let name = DistillEngine::generate_pattern_name(&[
            "read_file".to_string(),
            "edit_file".to_string(),
        ]);
        assert!(name.starts_with("workflow-"));
        assert!(name.contains("read"));
        assert!(name.contains("edit"));
    }

    #[test]
    fn test_is_subsequence_of() {
        assert!(DistillEngine::is_subsequence_of(
            &["a".to_string(), "b".to_string()],
            &["a".to_string(), "b".to_string(), "c".to_string()],
        ));
        assert!(DistillEngine::is_subsequence_of(
            &["b".to_string(), "c".to_string()],
            &["a".to_string(), "b".to_string(), "c".to_string()],
        ));
        assert!(!DistillEngine::is_subsequence_of(
            &["a".to_string(), "c".to_string()],
            &["a".to_string(), "b".to_string(), "c".to_string()],
        ));
        assert!(!DistillEngine::is_subsequence_of(
            &["a".to_string(), "b".to_string(), "c".to_string()],
            &["a".to_string(), "b".to_string()],
        ));
    }

    #[test]
    fn test_empty_sessions() {
        let engine = DistillEngine::with_defaults();
        let patterns = engine.analyze(&[]);
        assert!(patterns.is_empty());
    }

    #[test]
    fn test_short_sequences() {
        let engine = DistillEngine::with_defaults();
        let sessions = vec![
            make_sequence("s1", &["only_one_tool"]),
            make_sequence("s2", &["only_one_tool"]),
        ];

        let patterns = engine.analyze(&sessions);
        // min_pattern_length=2，单工具序列不应被匹配
        assert!(patterns.is_empty());
    }
}
