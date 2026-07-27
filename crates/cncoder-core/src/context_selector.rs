//! 上下文智能选择模块
//! 基于相关性评分自动选取最有价值的上下文
//! 参考 Cursor 的 codebase indexing 和 Claude Code 的上下文压缩策略
//!
//! ⚠️ 状态：孤岛模块（R10-DEEP-016 标记）
//!
//! ContextSelector 的所有公开 API（new / select_context / build_file_candidates /
//! build_message_candidates）从未被项目内任何生产代码调用。模块内部形成闭合
//! 调用链（select_context 调用 score_relevance 等），但顶层入口
//! ContextSelector::new 从未在生产路径被构造。
//!
//! `.trae/documents/codegraph-rust-port-plan.md` 中规划了 ContextSelector
//! 与 CodeGraph 的集成，但尚未落地。当前仅作为设计储备保留。
//! 如需启用，最自然的接入点是在 agent.rs step_build_prompt 中调用
//! ContextSelector::select_context 自动选取相关文件作为上下文。

use crate::token_counter::TokenCounter;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use tracing::debug;

/// 上下文候选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextCandidate {
    /// 来源标识（文件路径、消息索引等）
    pub source: String,
    /// 内容
    pub content: String,
    /// 相关性评分（0.0 - 1.0）
    pub relevance_score: f64,
    /// 估算 token 数
    pub estimated_tokens: usize,
    /// 候选类型
    pub candidate_type: CandidateType,
}

/// 候选项类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum CandidateType {
    /// 当前打开的文件
    OpenFile,
    /// 最近修改的文件
    RecentFile,
    /// 包含查询关键词的文件
    KeywordMatch,
    /// 符号定义
    SymbolDefinition,
    /// 历史消息
    ConversationMessage,
    /// 工具调用结果
    ToolResult,
    /// CodeGraph 图谱符号（来自 codegraph_explore / codegraph_search）
    CodeGraphSymbol,
}

/// 上下文选择器
///
/// 基于相关性评分自动选取最有价值的上下文信息。
/// 使用贪心算法在 token 预算内选择性价比最高的候选项。
pub struct ContextSelector {
    /// 最大 token 预算
    max_tokens: usize,
}

impl ContextSelector {
    /// 创建新的上下文选择器
    pub fn new(max_tokens: usize) -> Self {
        Self { max_tokens }
    }

    /// 计算文本与查询的相关性评分
    ///
    /// 评分因素：
    /// 1. 关键词重叠度（查询词在文本中出现的频率）
    /// 2. TF-IDF 简化版（稀有词匹配得分更高）
    /// 3. 位置权重（文件名匹配 > 符号名匹配 > 内容匹配）
    /// 4. 时近性（最近访问的文件得分更高）
    ///
    /// # 算法
    /// - 提取查询关键词（extract_keywords）
    /// - 对每个关键词计算在候选文本中的出现次数
    /// - 关键词在 source（文件路径）中匹配：×2.0 权重
    /// - 关键词在候选文本中匹配：×1.0 权重
    /// - 短文本（< 100 字符）的匹配密度更高
    /// - 最终归一化到 0.0-1.0：score / (score + 10)
    pub fn score_relevance(query: &str, candidate_text: &str, candidate_source: &str) -> f64 {
        let keywords = extract_keywords(query);
        if keywords.is_empty() {
            return 0.0;
        }

        let text_lower = candidate_text.to_lowercase();
        let source_lower = candidate_source.to_lowercase();

        let mut raw_score: f64 = 0.0;
        for keyword in &keywords {
            let kw_lower = keyword.to_lowercase();
            // 关键词在候选文本中匹配：×1.0 权重
            let text_count = text_lower.matches(&kw_lower).count();
            // 关键词在 source（文件路径）中匹配：×2.0 权重
            let source_count = source_lower.matches(&kw_lower).count();
            raw_score += text_count as f64 * 1.0;
            raw_score += source_count as f64 * 2.0;
        }

        if raw_score == 0.0 {
            return 0.0;
        }

        // 短文本（< 100 字符）的匹配密度更高
        let text_len = candidate_text.chars().count();
        if text_len > 0 && text_len < 100 {
            raw_score *= 100.0 / text_len as f64;
        }

        // 归一化到 0.0-1.0：score / (score + 10)
        raw_score / (raw_score + 10.0)
    }

    /// 从候选列表中选择最优上下文组合
    ///
    /// 贪心算法：按 score/token 比率排序，依次选取直到预算耗尽。
    ///
    /// # 策略
    /// 1. 计算每个候选的性价比：score / max(tokens, 1)
    /// 2. 按性价比降序排序
    /// 3. 贪心选取，非对话候选项累计 token 不超过 max_tokens * 0.8（保留 20% 给对话历史）
    /// 4. 对话历史类型的候选可使用全部预算（优先级更高）
    pub fn select_context(&self, candidates: Vec<ContextCandidate>) -> Vec<ContextCandidate> {
        if candidates.is_empty() || self.max_tokens == 0 {
            return Vec::new();
        }

        let total = candidates.len();

        // 分离对话历史和非对话候选项
        let (mut conversation, mut others): (Vec<ContextCandidate>, Vec<ContextCandidate>) =
            candidates
                .into_iter()
                .partition(|c| c.candidate_type == CandidateType::ConversationMessage);
        others.sort_by(|a, b| {
            let ratio_a = a.relevance_score / a.estimated_tokens.max(1) as f64;
            let ratio_b = b.relevance_score / b.estimated_tokens.max(1) as f64;
            ratio_b
                .partial_cmp(&ratio_a)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // 对话历史按相关性降序排序（优先级更高）
        conversation.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // 非对话候选项最多使用 80% 预算（保留 20% 给对话历史）
        let budget_for_others = (self.max_tokens as f64 * 0.8) as usize;
        let mut selected: Vec<ContextCandidate> = Vec::new();
        let mut used_tokens = 0usize;

        // 贪心选取非对话候选项
        for candidate in others {
            if used_tokens + candidate.estimated_tokens <= budget_for_others {
                used_tokens += candidate.estimated_tokens;
                selected.push(candidate);
            }
        }

        // 选取对话历史（可使用全部预算）
        for candidate in conversation {
            if used_tokens + candidate.estimated_tokens <= self.max_tokens {
                used_tokens += candidate.estimated_tokens;
                selected.push(candidate);
            }
        }

        debug!(
            "上下文选择: {} 个候选 -> {} 个选中, 使用 {} / {} tokens",
            total,
            selected.len(),
            used_tokens,
            self.max_tokens
        );

        selected
    }

    /// 从文件列表构建上下文候选
    ///
    /// 对每个文件计算相关性评分，按评分降序取前 `max_files` 个。
    pub fn build_file_candidates(
        query: &str,
        files: &[(String, String)],
        max_files: usize,
    ) -> Vec<ContextCandidate> {
        let mut candidates: Vec<ContextCandidate> = files
            .iter()
            .map(|(path, content)| {
                let score = Self::score_relevance(query, content, path);
                let tokens = TokenCounter::count_tokens(content);
                let candidate_type = if score > 0.0 {
                    CandidateType::KeywordMatch
                } else {
                    CandidateType::RecentFile
                };
                ContextCandidate {
                    source: path.clone(),
                    content: content.clone(),
                    relevance_score: score,
                    estimated_tokens: tokens,
                    candidate_type,
                }
            })
            .collect();

        // 按相关性降序排序，取前 max_files 个
        candidates.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        candidates.truncate(max_files);
        candidates
    }

    /// 从对话历史构建上下文候选
    ///
    /// 对每条消息计算相关性评分。消息格式为 JSON 对象，
    /// 支持字符串 content 和数组 content（多模态消息）。
    pub fn build_message_candidates(
        query: &str,
        messages: &[serde_json::Value],
    ) -> Vec<ContextCandidate> {
        messages
            .iter()
            .enumerate()
            .map(|(i, msg)| {
                let content = extract_message_content(msg);
                let source = format!("message_{}", i);
                let score = Self::score_relevance(query, &content, &source);
                let tokens = TokenCounter::count_tokens(&content);
                ContextCandidate {
                    source,
                    content,
                    relevance_score: score,
                    estimated_tokens: tokens,
                    candidate_type: CandidateType::ConversationMessage,
                }
            })
            .collect()
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 提取查询关键词（中文分词 + 英文分词）
///
/// - 英文：按 `\W+` 分割，转小写，去停用词，过滤长度 < 2 的词
/// - 中文：按 2 字组切分（bigram），去停用词
fn extract_keywords(text: &str) -> Vec<String> {
    let mut keywords = Vec::new();
    let re = get_word_split_regex();

    for token in re.split(text) {
        if token.is_empty() {
            continue;
        }

        if token.chars().any(is_cjk_char) {
            // 包含 CJK 字符：提取 ASCII 词和 CJK bigram
            extract_mixed_keywords(token, &mut keywords);
        } else {
            // 纯 ASCII 或其他 Unicode：作为普通关键词
            let lower = token.to_lowercase();
            if lower.chars().count() >= 2 && !is_stop_word(&lower) {
                keywords.push(lower);
            }
        }
    }

    keywords
}

/// 从混合文本中提取 ASCII 词和 CJK bigram
///
/// 处理同时包含 ASCII 和 CJK 字符的 token，
/// 分别提取英文单词和中文 bigram。
fn extract_mixed_keywords(token: &str, keywords: &mut Vec<String>) {
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    for ch in token.chars() {
        if ch.is_ascii_alphanumeric() {
            // 遇到 ASCII 字符，先刷新 CJK 缓冲区
            if !cjk_buf.is_empty() {
                add_cjk_bigrams(&cjk_buf, keywords);
                cjk_buf.clear();
            }
            ascii_buf.push(ch);
        } else if is_cjk_char(ch) {
            // 遇到 CJK 字符，先刷新 ASCII 缓冲区
            if !ascii_buf.is_empty() {
                add_ascii_keyword(&ascii_buf, keywords);
                ascii_buf.clear();
            }
            cjk_buf.push(ch);
        }
        // 其他字符（如重音字母）忽略，不刷新缓冲区
    }

    // 刷新剩余缓冲区
    if !ascii_buf.is_empty() {
        add_ascii_keyword(&ascii_buf, keywords);
    }
    if !cjk_buf.is_empty() {
        add_cjk_bigrams(&cjk_buf, keywords);
    }
}

/// 添加 ASCII 关键词（过滤停用词和短词）
fn add_ascii_keyword(word: &str, keywords: &mut Vec<String>) {
    let lower = word.to_lowercase();
    if lower.chars().count() >= 2 && !is_stop_word(&lower) {
        keywords.push(lower);
    }
}

/// 添加 CJK bigram（过滤停用词）
fn add_cjk_bigrams(chars: &[char], keywords: &mut Vec<String>) {
    for i in 0..chars.len().saturating_sub(1) {
        let bigram: String = chars[i..i + 2].iter().collect();
        if !is_stop_word(&bigram) {
            keywords.push(bigram);
        }
    }
}

/// 判断是否为停用词
fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.contains(&word)
}

/// 获取词分割正则表达式（懒加载）
// R14-DEEP-010: 不再使用 expect 导致 panic，改为编译失败时返回永不匹配的降级正则。
fn get_word_split_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\W+").unwrap_or_else(|e| {
            tracing::error!("词分割正则编译失败: {}，降级为永不匹配", e);
            Regex::new(r"$^").unwrap()
        })
    })
}

/// 从 JSON 消息中提取内容字符串
///
/// 支持两种 content 格式：
/// - 字符串：直接返回
/// - 数组：拼接所有 type=text 块的 text 字段
fn extract_message_content(msg: &serde_json::Value) -> String {
    match msg.get("content") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| {
                if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                    b.get("text").and_then(|t| t.as_str()).map(String::from)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 判断字符是否为 CJK（中日韩）字符
fn is_cjk_char(ch: char) -> bool {
    matches!(ch,
        '\u{4E00}'..='\u{9FFF}'   // CJK Unified Ideographs
        | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
        | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
    )
}

/// 简化的停用词表
const STOP_WORDS: &[&str] = &[
    // 英文停用词
    "the", "a", "an", "is", "are", "was", "were", "be", "been",
    "have", "has", "had", "do", "does", "did", "will", "would",
    "should", "could", "may", "might", "must", "shall", "can",
    "of", "in", "on", "at", "to", "for", "with", "by", "from",
    "as", "into", "about", "than", "then", "so", "if", "but",
    "and", "or", "not", "no", "yes", "this", "that", "these",
    "those", "i", "you", "he", "she", "it", "we", "they",
    "what", "which", "who", "when", "where", "why", "how",
    "all", "each", "every", "both", "few", "more", "most",
    "other", "some", "such", "only", "own", "same", "too",
    "very", "just", "now",
    // 中文停用词
    "的", "了", "在", "是", "我", "有", "和", "就", "不",
    "人", "都", "一", "一个", "上", "也", "很", "到", "说",
    "要", "去", "你", "会", "着", "没有", "看", "好", "自",
    "己", "这",
];

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_keywords_english() {
        let keywords = extract_keywords("hello world rust programming");
        assert!(keywords.contains(&"hello".to_string()));
        assert!(keywords.contains(&"world".to_string()));
        assert!(keywords.contains(&"rust".to_string()));
        assert!(keywords.contains(&"programming".to_string()));
    }

    #[test]
    fn test_extract_keywords_chinese() {
        let keywords = extract_keywords("你好世界编程");
        // 应包含 bigram
        assert!(keywords.contains(&"你好".to_string()));
        assert!(keywords.contains(&"世界".to_string()));
        assert!(keywords.contains(&"编程".to_string()));
    }

    #[test]
    fn test_extract_keywords_mixed() {
        let keywords = extract_keywords("hello 你好 world 世界");
        assert!(keywords.contains(&"hello".to_string()));
        assert!(keywords.contains(&"world".to_string()));
        assert!(keywords.contains(&"你好".to_string()));
        assert!(keywords.contains(&"世界".to_string()));
    }

    #[test]
    fn test_extract_keywords_stopwords() {
        let keywords = extract_keywords("the is a hello");
        // 停用词应被过滤
        assert!(!keywords.contains(&"the".to_string()));
        assert!(!keywords.contains(&"is".to_string()));
        assert!(!keywords.contains(&"a".to_string()));
        // 只保留非停用词
        assert!(keywords.contains(&"hello".to_string()));
        assert_eq!(keywords.len(), 1);
    }

    #[test]
    fn test_score_relevance_high() {
        let score = ContextSelector::score_relevance(
            "rust programming",
            "rust programming language features",
            "main.rs",
        );
        assert!(score > 0.3, "高相关性评分应 > 0.3, 实际: {}", score);
    }

    #[test]
    fn test_score_relevance_low() {
        let score = ContextSelector::score_relevance(
            "rust programming",
            "this is a long text about cooking and recipes with no relevant keywords except rust",
            "recipe.txt",
        );
        assert!(score < 0.2, "低相关性评分应 < 0.2, 实际: {}", score);
        assert!(score > 0.0, "有匹配应 > 0.0, 实际: {}", score);
    }

    #[test]
    fn test_score_relevance_no_match() {
        let score = ContextSelector::score_relevance(
            "rust",
            "cooking recipe food delicious",
            "recipe.txt",
        );
        assert_eq!(score, 0.0, "无匹配评分应为 0.0, 实际: {}", score);
    }

    #[test]
    fn test_score_relevance_source_match() {
        let text_only_score = ContextSelector::score_relevance(
            "main",
            "some random content here",
            "doc.txt",
        );
        let source_match_score = ContextSelector::score_relevance(
            "main",
            "some random content here",
            "src/main.rs",
        );
        assert!(
            source_match_score > text_only_score,
            "文件名匹配应加分: source={} > text_only={}",
            source_match_score,
            text_only_score
        );
        assert!(source_match_score > 0.0, "有 source 匹配应 > 0.0");
    }

    #[test]
    fn test_select_context_within_budget() {
        let selector = ContextSelector::new(1000);
        let candidates = vec![
            ContextCandidate {
                source: "file1.rs".to_string(),
                content: "content1".to_string(),
                relevance_score: 0.8,
                estimated_tokens: 100,
                candidate_type: CandidateType::KeywordMatch,
            },
            ContextCandidate {
                source: "file2.rs".to_string(),
                content: "content2".to_string(),
                relevance_score: 0.6,
                estimated_tokens: 100,
                candidate_type: CandidateType::KeywordMatch,
            },
        ];
        let selected = selector.select_context(candidates);
        assert_eq!(selected.len(), 2, "预算内应全选");
    }

    #[test]
    fn test_select_context_exceeds_budget() {
        let selector = ContextSelector::new(150);
        let candidates = vec![
            ContextCandidate {
                source: "file1.rs".to_string(),
                content: "content1".to_string(),
                relevance_score: 0.8,
                estimated_tokens: 100,
                candidate_type: CandidateType::KeywordMatch,
            },
            ContextCandidate {
                source: "file2.rs".to_string(),
                content: "content2".to_string(),
                relevance_score: 0.6,
                estimated_tokens: 100,
                candidate_type: CandidateType::KeywordMatch,
            },
            ContextCandidate {
                source: "file3.rs".to_string(),
                content: "content3".to_string(),
                relevance_score: 0.4,
                estimated_tokens: 100,
                candidate_type: CandidateType::KeywordMatch,
            },
        ];
        let selected = selector.select_context(candidates);
        // 80% 预算 = 120 tokens，只能选 1 个（100 tokens）
        assert_eq!(selected.len(), 1, "超预算应截断");
        // 应选性价比最高的
        assert_eq!(selected[0].source, "file1.rs");
    }

    #[test]
    fn test_build_file_candidates() {
        let files = vec![
            ("src/main.rs".to_string(), "fn main() {}".to_string()),
            ("src/lib.rs".to_string(), "pub mod test;".to_string()),
            ("README.md".to_string(), "documentation".to_string()),
        ];
        let candidates = ContextSelector::build_file_candidates("main function", &files, 2);
        assert_eq!(candidates.len(), 2, "应限制为 max_files 个");
        // main.rs 应排第一（包含 "main"）
        assert_eq!(candidates[0].source, "src/main.rs");
    }

    #[test]
    fn test_build_message_candidates() {
        let messages = vec![
            serde_json::json!({"role": "user", "content": "help with rust"}),
            serde_json::json!({"role": "assistant", "content": "sure, here is help"}),
        ];
        let candidates = ContextSelector::build_message_candidates("rust help", &messages);
        assert_eq!(candidates.len(), 2);
        assert!(candidates
            .iter()
            .all(|c| c.candidate_type == CandidateType::ConversationMessage));
    }

    #[test]
    fn test_empty_query() {
        // 空查询应返回 0.0 评分
        let score = ContextSelector::score_relevance("", "some content", "file.rs");
        assert_eq!(score, 0.0);

        // 空查询应返回空关键词
        let keywords = extract_keywords("");
        assert!(keywords.is_empty());

        // 空查询构建文件候选应全部为 0 分
        let files = vec![("file.rs".to_string(), "content".to_string())];
        let candidates = ContextSelector::build_file_candidates("", &files, 10);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].relevance_score, 0.0);
    }
}
