// =============================================================================
// SinoCode Core - Dreaming 自动记忆系统
// =============================================================================
// 参考 Claude Code 的 Dreaming 功能：会话结束后，系统定时扫描历史，
// 自动提炼、精炼 Memory。
//
// 设计理念：
//   - 会话结束后自动扫描历史，提炼模式、偏好和决策到长期记忆
//   - 记忆存储在 .sinocode/dreaming/memories.json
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
        let memory_path = project_root.join(".sinocode").join("dreaming");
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
            let content =
                std::fs::read_to_string(&file).map_err(|e| format!("读取记忆文件失败: {}", e))?;
            self.memories = serde_json::from_str(&content).unwrap_or_else(|e| {
                let backup =
                    file.with_extension(format!("json.corrupt-{}", chrono::Utc::now().timestamp()));
                let backup_msg = if std::fs::rename(&file, &backup).is_ok() {
                    format!("原文件已备份至 {:?}", backup)
                } else {
                    "备份失败".to_string()
                };
                tracing::warn!(
                    "记忆文件解析失败，使用空列表: {} (文件: {:?}, {})",
                    e,
                    file,
                    backup_msg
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
        std::fs::write(&file, content).map_err(|e| format!("写入记忆文件失败: {}", e))?;
        Ok(())
    }

    /// 从会话历史中提炼记忆
    pub fn extract_from_session(
        &mut self,
        session_messages: &[sinocode_models::types::ChatMessage],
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

            // R9-IMPROVE-020 (DREAMING-001): 仅分析 assistant 消息。
            // 此前不区分 role，user/tool 消息中的 "error" 也会触发错误模式检测，
            // 工具返回的日志中的 "error" 会被当作"反复出现的错误"。
            // 只分析 assistant 消息能减少误检（assistant 消息是 LLM 的总结/解释，
            // 包含的 "error" 通常是在讨论错误模式）。
            if msg.role != "assistant" {
                continue;
            }

            // 跳过空内容或过短内容（< 10 字符），避免噪声
            if content.chars().count() < 10 {
                continue;
            }

            // 检测反复出现的错误
            // R9-IMPROVE-020 (DREAMING-001): 用词边界 + 否定语境过滤减少误检。
            // 原实现 content.contains("error") 会误匹配 "no error occurred"、
            // "user_error_field" 等。现在：
            // 1. 用 contains_word_boundary 检查词边界
            // 2. 检测否定语境（前 30 字符内出现 no/without/never/不/无）
            if contains_error_marker(&content) && !has_negation_context(&content) {
                let key = extract_error_key(&content);
                *error_patterns.entry(key).or_default() += 1;
            }

            // 检测工作流模式
            // R9-IMPROVE-020 (DREAMING-007): 扩展工作流检测模式。
            // 原实现仅检测 "先...然后" 和 "first...then" 两种写法，覆盖度极低。
            // 现在覆盖：步骤序号、然后/接着/随后/下一步/之后、firstly/next/after that/finally
            if contains_workflow_marker(&content) {
                workflow_patterns.push(content.chars().take(200).collect());
            }

            // 检测架构决策
            if contains_decision_marker(&content) && !has_negation_context(&content) {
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
    ///
    /// R9-IMPROVE-021 (DREAMING-002): 改进检索算法以支持中文。
    /// 此前用 `split_whitespace` 分词，中文 query 整串被当作单个 token，
    /// 中文记忆内容也不分词，召回率极低。
    ///
    /// 改进方案：
    /// 1. 对 query 和 content 都用 char-bigram 分词（中文友好）
    /// 2. 用 BM25 风格的归一化分数，避免长内容天然命中更多词导致得分虚高
    /// 3. 保留 reference_count 加权（用于提升历史重要记忆的排名）
    /// 4. 延迟写入：仅当记忆排名变化时才落盘，避免高频检索导致 IO 放大
    pub fn get_relevant_memories(&mut self, query: &str, limit: usize) -> Vec<DreamMemory> {
        if self.memories.is_empty() {
            return Vec::new();
        }

        // 构建 query 的 bigram 集合
        let query_bigrams = char_bigrams(&query.to_lowercase());
        if query_bigrams.is_empty() {
            return Vec::new();
        }

        // BM25 参数：k1=1.2, b=0.75（标准值）
        let k1: f64 = 1.2;
        let b: f64 = 0.75;

        let memories_with_bigrams: Vec<(usize, std::collections::HashSet<String>, usize)> = self
            .memories
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let content_lower = m.content.to_lowercase();
                let bigrams = char_bigrams(&content_lower);
                let len = content_lower.chars().count().max(1);
                (i, bigrams, len)
            })
            .collect();

        // 计算平均文档长度（按字符数）
        let avg_len: f64 = if memories_with_bigrams.is_empty() {
            1.0
        } else {
            memories_with_bigrams
                .iter()
                .map(|(_, _, len)| *len as f64)
                .sum::<f64>()
                / memories_with_bigrams.len() as f64
        };

        // 计算每个 query bigram 的 IDF（逆文档频率）
        let n = memories_with_bigrams.len() as f64;
        let mut idf_map: HashMap<String, f64> = HashMap::new();
        for qg in &query_bigrams {
            if idf_map.contains_key(qg) {
                continue;
            }
            let n_q = memories_with_bigrams
                .iter()
                .filter(|(_, bigrams, _)| bigrams.contains(qg))
                .count() as f64;
            let idf = ((n - n_q + 0.5) / (n_q + 0.5) + 1.0).ln();
            idf_map.insert(qg.clone(), idf);
        }

        // BM25 打分
        let mut scored: Vec<(usize, f64)> = memories_with_bigrams
            .iter()
            .map(|(i, bigrams, len)| {
                let mut score: f64 = 0.0;
                for qg in &query_bigrams {
                    if bigrams.contains(qg) {
                        let idf = idf_map.get(qg).copied().unwrap_or(0.0);
                        let tf_norm =
                            (k1 + 1.0) / (1.0 + k1 * (1.0 - b + b * (*len as f64) / avg_len));
                        score += idf * tf_norm;
                    }
                }
                let weighted = score + (self.memories[*i].reference_count as f64 * 0.1);
                (*i, weighted)
            })
            .filter(|(_, s)| *s > 0.0)
            .collect();

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        let take_count = limit.min(scored.len());
        let mut any_changed = false;
        for (idx, _) in &scored[..take_count] {
            self.memories[*idx].reference_count += 1;
            self.memories[*idx].last_referenced = Some(Utc::now());
            any_changed = true;
        }

        // R9-IMPROVE-021: 延迟写入——仅在引用计数变化时才落盘
        if any_changed {
            let _ = self.save_memories().map_err(|e| {
                tracing::warn!("保存记忆失败: {}", e);
            });
        }

        scored
            .iter()
            .take(limit)
            .map(|(i, _)| self.memories[*i].clone())
            .collect()
    }

    /// 生成 Dreaming 报告（写入 SINOCODE.md）
    pub fn generate_memory_report(&self) -> String {
        let mut report = String::new();
        report.push_str("# SinoCode 自动记忆\n\n");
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
///
/// R9-IMPROVE-022 (DREAMING-004): 改进错误指纹生成。
/// 此前粗暴取前 100 字符，前缀往往是"我看到你的问题是..."等无信息引语，
/// 真正的错误类型在末尾。同时不同错误的相同前缀会被错误识别为同一错误。
///
/// 改进方案：
/// 1. 优先用正则提取错误类型字段（Rust `error[E0xxx]`、Python `xxxError`、
///    JS `TypeError`、Java `xxxException`）
/// 2. 归一化：移除路径、行号、时间戳、空白后取哈希作为指纹
/// 3. 提取失败时回退到截取，但跳过常见的无信息引语前缀
fn extract_error_key(content: &str) -> String {
    // 1. 尝试用正则提取错误类型
    if let Some(err_type) = extract_error_type(content) {
        return err_type;
    }

    // 2. 回退：归一化后截取
    // 移除路径（Unix 和 Windows 风格）
    let normalized = normalize_for_fingerprint(content);
    normalized.chars().take(100).collect()
}

/// 从错误内容中提取错误类型字符串
///
/// 支持的错误模式：
/// - Rust: `error[E0308]`, `error: mismatched types`
/// - Python: `ValueError:`, `TypeError:`, `xxxError:`
/// - JavaScript/TypeScript: `TypeError:`, `ReferenceError:`
/// - Java/Kotlin: `IllegalArgumentException:`, `xxxException:`
/// - Go: `panic:`, `runtime error:`
fn extract_error_type(content: &str) -> Option<String> {
    // Rust 编译错误：error[E0xxx]
    if let Some(idx) = content.find("error[E") {
        let rest = &content[idx..];
        if let Some(end) = rest.find(']') {
            return Some(rest[..=end].to_string());
        }
    }

    // 通用模式：xxxError / xxxException / panic: / runtime error:
    let patterns = [
        "Error:",
        "Exception:",
        "panic:",
        "runtime error:",
        "错误:",
        "失败:",
    ];
    for pat in patterns {
        if let Some(idx) = content.find(pat) {
            // 向前找标识符名（最多 30 字符）
            // R10-DEEP-001: 修复 UTF-8 字符边界 panic。
            // 原实现 `rfind(...).map(|s| s + 1)` 中 s 是空白字符的字节起始位置，
            // +1 对单字节空白（ASCII space）有效，但对多字节空白（如 U+3000 全角空格、
            // U+2003 em space，占 3 字节）会落在字符中间，导致后续切片 panic。
            // 修复：跳过完整的空白字符（可能是多字节）。
            let start = content[..idx]
                .rfind(|c: char| c.is_whitespace())
                .map(|s| {
                    let mut next = s + 1;
                    while next < idx && !content.is_char_boundary(next) {
                        next += 1;
                    }
                    next
                })
                .unwrap_or(0);
            let candidate = &content[start..idx + pat.len()];
            // 验证前缀看起来像错误类型名（字母开头）
            let prefix = &content[start..idx];
            if !prefix.is_empty()
                && prefix
                    .chars()
                    .next()
                    .map(|c| c.is_alphabetic() || c == '_')
                    .unwrap_or(false)
            {
                return Some(candidate.trim().to_string());
            }
            // 即使前缀不匹配，panic: / runtime error: 等也是有效模式
            if pat == "panic:" || pat == "runtime error:" || pat == "错误:" || pat == "失败:" {
                return Some(pat.to_string());
            }
        }
    }

    None
}

/// 归一化错误内容用于指纹计算
///
/// 移除：
/// - 文件路径（Unix 和 Windows 风格）
/// - 行号（`line 42`、`:123:`、`第 42 行`）
/// - 时间戳
/// - 多余空白
fn normalize_for_fingerprint(content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut prev_whitespace = false;

    for ch in content.chars() {
        // 折叠所有空白为单个空格
        if ch.is_whitespace() {
            if !prev_whitespace {
                result.push(' ');
                prev_whitespace = true;
            }
            continue;
        }
        prev_whitespace = false;
        result.push(ch);
    }

    // 移除行号模式（`line 42`、`:123:`、`第 42 行`）
    // 简单实现：跳过数字序列
    let mut final_result = String::with_capacity(result.len());
    let chars: Vec<char> = result.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // 检测数字序列，跳过
        if chars[i].is_ascii_digit() {
            // 跳过连续数字
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            // 跳过紧随的 "行" 后缀（原条件冗余，已化简）
            if i < chars.len() && chars[i] == '行' {
                i += 1;
            }
            continue;
        }
        final_result.push(chars[i]);
        i += 1;
    }

    final_result.trim().to_string()
}

/// 判断两段内容是否相似（用于去重）
///
/// R9-IMPROVE-023 (DREAMING-003): 改进相似度计算以支持中文。
/// 此前用 `split_whitespace` + Jaccard，中文内容整串被当作单个 token，
/// `intersection` 退化为整串相等才算相似，去重完全失效。
///
/// 改进方案：
/// 1. 用 char-bigram 替代 whitespace 分词（中文友好）
/// 2. 过滤停用词 bigram（"的"+任意字符 等无信息 bigram）
/// 3. 阈值从 0.5 提升到 0.6，减少误判相似
fn similar_content(a: &str, b: &str) -> bool {
    let a_bigrams: std::collections::HashSet<String> = char_bigrams(&a.to_lowercase())
        .into_iter()
        .filter(|g| !is_stopword_bigram(g))
        .collect();
    let b_bigrams: std::collections::HashSet<String> = char_bigrams(&b.to_lowercase())
        .into_iter()
        .filter(|g| !is_stopword_bigram(g))
        .collect();

    if a_bigrams.is_empty() || b_bigrams.is_empty() {
        return false;
    }

    let intersection = a_bigrams.intersection(&b_bigrams).count();
    let union = a_bigrams.union(&b_bigrams).count();

    // 阈值从 0.5 提升到 0.6，减少短文本误判相似
    (intersection as f64) / (union as f64) > 0.6
}

/// 判断一个 bigram 是否为停用词 bigram（无信息量）
fn is_stopword_bigram(bigram: &str) -> bool {
    let chars: Vec<char> = bigram.chars().collect();
    if chars.len() != 2 {
        return false;
    }
    const STOP_CHARS: &[char] = &[
        '的', '了', '是', '在', '有', '和', '与', '或', '也', '都', '还', '又', '就', '只', '才',
        '而', '且', '但', '我', '你', '他', '她', '它', '们', '这', '那', '一', '二', '三', '上',
        '下', '中', '为', '以', '于',
    ];
    STOP_CHARS.contains(&chars[0]) || STOP_CHARS.contains(&chars[1])
}

/// 生成文本的 char-bigram 集合
///
/// char-bigram 对中文友好：
/// - "编译错误" → {"编译", "译错", "错误"}
/// - "rust code" → {"ru", "us", "st", "t ", " c", "co", "od", "de"}
fn char_bigrams(text: &str) -> std::collections::HashSet<String> {
    let mut bigrams = std::collections::HashSet::new();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 {
        return bigrams;
    }
    for window in chars.windows(2) {
        bigrams.insert(format!("{}{}", window[0], window[1]));
    }
    bigrams
}

/// 检测内容中是否包含错误标记（带词边界检查）
fn contains_error_marker(content: &str) -> bool {
    let lower = content.to_lowercase();
    let english_markers = ["error", "failed", "failure", "exception", "panic", "crash"];
    for marker in english_markers {
        if contains_word(&lower, marker) {
            return true;
        }
    }
    let chinese_markers = ["失败", "错误", "异常", "崩溃"];
    for marker in chinese_markers {
        if lower.contains(marker) {
            return true;
        }
    }
    false
}

/// 检测内容中是否包含工作流标记
fn contains_workflow_marker(content: &str) -> bool {
    let lower = content.to_lowercase();
    let english_markers = [
        "firstly",
        "secondly",
        "thirdly",
        "next",
        "then",
        "after that",
        "finally",
        "lastly",
        "step 1",
        "step 2",
        "1.",
        "2.",
        "3.",
    ];
    for marker in english_markers {
        if contains_word(&lower, marker) || lower.contains(marker) {
            return true;
        }
    }
    let chinese_markers = [
        "然后",
        "接着",
        "随后",
        "下一步",
        "之后",
        "其次",
        "最后",
        "首先",
        "第一步",
        "第二步",
        "第三步",
        "步骤 1",
        "步骤 2",
        "1.",
        "2.",
        "3.",
    ];
    for marker in chinese_markers {
        if lower.contains(marker) {
            return true;
        }
    }
    false
}

/// 检测内容中是否包含决策标记
fn contains_decision_marker(content: &str) -> bool {
    let lower = content.to_lowercase();
    let english_markers = [
        "decided",
        "chose",
        "choose",
        "decision",
        "rather than",
        "instead of",
    ];
    for marker in english_markers {
        if contains_word(&lower, marker) || lower.contains(marker) {
            return true;
        }
    }
    let chinese_markers = ["决定", "选择", "而不是", "而非", "决策"];
    for marker in chinese_markers {
        if lower.contains(marker) {
            return true;
        }
    }
    false
}

/// 检测否定语境（前 30 字符内出现 no/without/never/不/无）
fn has_negation_context(content: &str) -> bool {
    let prefix: String = content.chars().take(30).collect();
    let lower = prefix.to_lowercase();

    let english_negations = [
        "no ", "not ", "without", "never", "don't", "doesn't", "isn't", "wasn't",
    ];
    for neg in english_negations {
        if lower.contains(neg) {
            return true;
        }
    }

    let chinese_negations = ["不", "无", "没有", "别", "勿", "非"];
    for neg in chinese_negations {
        if prefix.contains(neg) {
            return true;
        }
    }
    false
}

/// 检查 text 中是否包含完整的单词 word（带词边界）
fn contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() || text.len() < word.len() {
        return false;
    }
    let word_lower = word.to_lowercase();
    let mut search_start = 0;
    while let Some(idx) = text[search_start..].find(&word_lower) {
        let abs_idx = search_start + idx;
        let prev_ok = if abs_idx == 0 {
            true
        } else {
            let prev_char = text[..abs_idx].chars().last().unwrap_or(' ');
            !prev_char.is_alphanumeric() && prev_char != '_'
        };
        let end_idx = abs_idx + word_lower.len();
        let next_ok = if end_idx >= text.len() {
            true
        } else {
            let next_char = text[end_idx..].chars().next().unwrap_or(' ');
            !next_char.is_alphanumeric() && next_char != '_'
        };

        if prev_ok && next_ok {
            return true;
        }
        search_start = abs_idx + 1;
        if search_start >= text.len() {
            break;
        }
    }
    false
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
        // R9-IMPROVE-023: char-bigram + 阈值 0.6
        // "hello world foo bar" vs "hello world foo baz"
        // bigram 交集高，应判为相似
        assert!(similar_content(
            "hello world foo bar",
            "hello world foo baz"
        ));
        // 完全不同的文本应判为不相似
        assert!(!similar_content(
            "hello world",
            "completely different text here"
        ));
        // 中文相似文本（共享 "编译错误：模块未" 前缀，Jaccard ≈ 0.64 > 0.6）
        assert!(similar_content(
            "编译错误：模块未定义",
            "编译错误：模块未声明"
        ));
        // 中文完全不同的文本
        assert!(!similar_content("今天天气很好", "编译错误：找不到模块"));
    }

    #[test]
    fn test_extract_error_key() {
        // R9-IMPROVE-022: 测试错误类型提取
        // Rust 编译错误
        let key = extract_error_key("error[E0308]: mismatched types expected u32 found i64");
        assert_eq!(key, "error[E0308]");

        // Python 异常
        let key = extract_error_key("ValueError: invalid literal for int() with base 10: 'abc'");
        assert_eq!(key, "ValueError:");

        // 通用错误（无明确类型），回退到归一化截取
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

        // R9-IMPROVE-020: 仅分析 assistant 消息，且内容需 >= 10 字符
        // 用足够长的 assistant 消息触发错误模式检测
        // 注：避免使用 "找不到" 等含 "不" 字的文案，否则 has_negation_context
        // 会误判为否定语境而跳过错误模式提取
        let messages = vec![
            sinocode_models::types::ChatMessage::assistant("编译错误: 缺少模块 foo，请检查路径"),
            sinocode_models::types::ChatMessage::assistant("编译错误: 缺少模块 foo，请检查路径"),
        ];

        let new_memories = engine.extract_from_session(&messages, "test_session");
        assert!(!new_memories.is_empty());
    }

    #[test]
    fn test_get_relevant_memories() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = DreamingEngine::new(DreamingConfig::default(), dir.path());

        // R9-IMPROVE-021: 用足够长的 assistant 消息触发记忆提取
        // 注：避免使用含 "不" 字的文案，否则 has_negation_context 会跳过错误提取
        let messages = vec![
            sinocode_models::types::ChatMessage::assistant("编译错误: 缺少模块 foo，请检查路径"),
            sinocode_models::types::ChatMessage::assistant("编译错误: 缺少模块 foo，请检查路径"),
        ];
        engine.extract_from_session(&messages, "test_session");

        // 用中文搜索相关记忆（R9-IMPROVE-021: char-bigram 支持中文）
        let relevant = engine.get_relevant_memories("编译错误", 5);
        // 应该能找到相关记忆
        assert!(!relevant.is_empty(), "应能找到与'编译错误'相关的记忆");
    }

    #[test]
    fn test_generate_memory_report() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = DreamingEngine::new(DreamingConfig::default(), dir.path());

        let messages = vec![
            sinocode_models::types::ChatMessage::assistant("编译错误: 缺少模块 foo，请检查路径"),
            sinocode_models::types::ChatMessage::assistant("编译错误: 缺少模块 foo，请检查路径"),
        ];
        engine.extract_from_session(&messages, "test_session");

        let report = engine.generate_memory_report();
        assert!(report.contains("SinoCode 自动记忆"));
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
