// =============================================================================
// CnCoder Tools - 工具语义搜索
// =============================================================================
// 当 MCP 工具数量过多时，使用 BM25 算法搜索匹配工具。
// 支持按工具名称和描述进行语义搜索，快速定位所需工具。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 工具搜索索引
///
/// 使用 BM25 算法对工具进行语义搜索。
/// 当 MCP 工具数量过多时，通过关键词搜索快速定位所需工具。
pub struct ToolSearchIndex {
    /// 工具列表
    tools: Vec<SearchableTool>,
    /// 倒排索引（词 → 工具索引列表）
    inverted_index: HashMap<String, Vec<usize>>,
    /// IDF 值
    idf: HashMap<String, f64>,
    /// 工具数量
    doc_count: usize,
}

/// 可搜索的工具
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchableTool {
    /// 工具名称
    pub name: String,
    /// 工具描述
    pub description: String,
    /// 来源（内置/MCP 服务器名）
    pub source: String,
}

impl ToolSearchIndex {
    /// 创建新的搜索索引
    pub fn new(tools: Vec<SearchableTool>) -> Self {
        let doc_count = tools.len();
        let mut inverted_index: HashMap<String, Vec<usize>> = HashMap::new();
        let mut doc_freq: HashMap<String, usize> = HashMap::new();

        for (idx, tool) in tools.iter().enumerate() {
            let tokens = tokenize(&format!("{} {}", tool.name, tool.description));
            // 使用 HashSet 去重，确保同一文档内同一 token 只计一次，
            // 避免 inverted_index 重复 push 和 doc_freq 重复计数导致 BM25 评分偏差
            let unique_tokens: std::collections::HashSet<String> = tokens.into_iter().collect();
            for token in unique_tokens {
                inverted_index
                    .entry(token.clone())
                    .or_default()
                    .push(idx);
                *doc_freq.entry(token).or_default() += 1;
            }
        }

        // 计算 IDF
        let idf: HashMap<String, f64> = doc_freq
            .into_iter()
            .map(|(term, freq)| {
                let idf = ((doc_count as f64 + 1.0) / (freq as f64 + 1.0)).ln() + 1.0;
                (term, idf)
            })
            .collect();

        Self {
            tools,
            inverted_index,
            idf,
            doc_count,
        }
    }

    /// 搜索工具
    ///
    /// 根据查询关键词搜索匹配的工具，返回按相关度排序的结果列表。
    /// `limit` 参数控制返回结果的最大数量。
    pub fn search(&self, query: &str, limit: usize) -> Vec<(f64, &SearchableTool)> {
        let query_tokens = tokenize(query);
        if query_tokens.is_empty() {
            return Vec::new();
        }

        let mut scores: HashMap<usize, f64> = HashMap::new();

        for token in &query_tokens {
            if let Some(doc_indices) = self.inverted_index.get(token) {
                let idf = self.idf.get(token).copied().unwrap_or(1.0);
                for &idx in doc_indices {
                    *scores.entry(idx).or_default() += idf;
                }
            }
        }

        let mut results: Vec<_> = scores
            .into_iter()
            .map(|(idx, score)| (score, &self.tools[idx]))
            .collect();
        results.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(limit);

        tracing::debug!(
            "搜索 '{}' 在 {} 个工具中找到 {} 个匹配",
            query, self.doc_count, results.len()
        );

        results
    }
}

/// 简单分词
///
/// 将文本转为小写，按非字母数字字符分割（包括下划线），
/// 对于中文文本，额外按单字符分割以支持部分匹配。
/// 过滤掉空字符串和单字符词（英文），但保留单字符中文词。
fn tokenize(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut tokens = Vec::new();

    // 先按非字母数字字符分割
    for part in lower.split(|c: char| !c.is_alphanumeric()) {
        if part.is_empty() {
            continue;
        }
        // 检查是否包含 CJK 字符
        let has_cjk = part.chars().any(is_cjk_char);
        if has_cjk {
            // 对 CJK 部分按单字符分割，同时保留非 CJK 连续部分
            let mut buffer = String::new();
            for ch in part.chars() {
                if is_cjk_char(ch) {
                    // 先输出缓冲区中的非 CJK 部分
                    if !buffer.is_empty() {
                        if buffer.len() > 1 {
                            tokens.push(buffer.clone());
                        }
                        buffer.clear();
                    }
                    // 输出单个 CJK 字符
                    tokens.push(ch.to_string());
                } else {
                    buffer.push(ch);
                }
            }
            if !buffer.is_empty() && buffer.len() > 1 {
                tokens.push(buffer);
            }
        } else {
            if part.len() > 1 {
                tokens.push(part.to_string());
            }
        }
    }

    tokens
}

/// 判断字符是否为 CJK（中日韩）字符
fn is_cjk_char(ch: char) -> bool {
    matches!(ch,
        '\u{4E00}'..='\u{9FFF}' |   // CJK Unified Ideographs
        '\u{3400}'..='\u{4DBF}' |   // CJK Unified Ideographs Extension A
        '\u{3000}'..='\u{303F}' |   // CJK Symbols and Punctuation
        '\u{3040}'..='\u{309F}' |   // Hiragana
        '\u{30A0}'..='\u{30FF}' |   // Katakana
        '\u{AC00}'..='\u{D7AF}'     // Hangul Syllables
    )
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_search_index_basic() {
        let tools = vec![
            SearchableTool {
                name: "read_file".to_string(),
                description: "读取文件内容".to_string(),
                source: "builtin".to_string(),
            },
            SearchableTool {
                name: "write_file".to_string(),
                description: "写入文件内容".to_string(),
                source: "builtin".to_string(),
            },
            SearchableTool {
                name: "run_command".to_string(),
                description: "执行命令行命令".to_string(),
                source: "builtin".to_string(),
            },
        ];

        let index = ToolSearchIndex::new(tools);
        let results = index.search("文件", 5);
        assert!(!results.is_empty());
        // read_file 和 write_file 应该排在前面
        assert!(results[0].1.name.contains("file"));
    }

    #[test]
    fn test_search_index_empty_query() {
        let tools = vec![SearchableTool {
            name: "read_file".to_string(),
            description: "读取文件".to_string(),
            source: "builtin".to_string(),
        }];
        let index = ToolSearchIndex::new(tools);
        let results = index.search("", 5);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_index_no_match() {
        let tools = vec![SearchableTool {
            name: "read_file".to_string(),
            description: "读取文件".to_string(),
            source: "builtin".to_string(),
        }];
        let index = ToolSearchIndex::new(tools);
        let results = index.search("数据库", 5);
        assert!(results.is_empty());
    }

    #[test]
    fn test_tokenize() {
        let tokens = tokenize("read_file content");
        assert!(tokens.contains(&"read".to_string()));
        assert!(tokens.contains(&"file".to_string()));
        assert!(tokens.contains(&"content".to_string()));
    }
}
