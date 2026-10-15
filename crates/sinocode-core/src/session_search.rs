// =============================================================================
// SinoCode Core - 跨会话 RAG 检索 (Session Search)
// =============================================================================
// 借鉴 jcode `session_search.rs` + `session_search_index.rs`：
// 跨所有历史会话进行语义检索，让 agent 能回忆过往工作。
//
// 核心功能：
// 1. 索引历史会话消息（用户消息 + assistant 回复 + 工具调用摘要）
// 2. 基于向量相似度检索最相关的 N 条历史消息
// 3. 按会话分组去重，避免同一会话多次出现
// 4. 异步预热索引（借鉴 jcode `spawn_recent_index_warmup`）
//
// 与 sinocode 现有 session_store 的区别：
// - session_store：按会话 ID 查询完整历史，无跨会话检索
// - session_search：跨所有会话语义检索，返回最相关的片段
//
// =============================================================================
// ⚠️ 状态：部分接入（仅清理钩子，核心检索功能未启用）
// =============================================================================
// R9-IMPROVE-029: 本模块已在 lib.rs 注册为 pub mod，但仅 session_store.rs 的
// delete_session 路径调用了 session_search::clear_session_index（会话删除时清理索引）。
// 核心跨会话 RAG 检索功能（index_session/search_sessions）未启用。
//
// 当前仅作为基础设施储备，供未来跨会话语义检索场景接入。
// 接入前不应在 UI 或文档中宣称"支持跨会话 RAG 检索"。
// =============================================================================

#[cfg(test)]
use chrono::Utc;
use sinocode_models::embedding::{embed, EmbeddingEntry, EmbeddingIndex};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tracing::debug;

/// 检索结果条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    /// 会话 ID
    pub session_id: String,
    /// 匹配文本
    pub text: String,
    /// 相似度分数（0.0 - 1.0）
    pub score: f32,
    /// 消息角色（user/assistant/tool）
    pub role: String,
    /// 时间戳
    pub timestamp: String,
    /// 上下文（前一条消息摘要，可选）
    pub context_before: Option<String>,
}

/// 检索选项
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// 返回的最大条目数
    pub top_n: usize,
    /// 每个会话最多返回几条（去重）
    pub max_per_session: usize,
    /// 最小相似度阈值
    pub min_score: f32,
    /// 限制搜索的会话 ID 列表（None 表示搜索所有）
    pub session_filter: Option<Vec<String>>,
    /// 是否包含工具调用消息
    pub include_tool_messages: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            top_n: 10,
            max_per_session: 2,
            min_score: 0.3,
            session_filter: None,
            include_tool_messages: false,
        }
    }
}

/// 待索引的历史消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexableMessage {
    /// 会话 ID
    pub session_id: String,
    /// 消息文本
    pub text: String,
    /// 角色
    pub role: String,
    /// 时间戳
    pub timestamp: String,
}

/// 进程级全局索引
static GLOBAL_INDEX: OnceLock<Mutex<SessionSearchIndex>> = OnceLock::new();

fn global_index() -> &'static Mutex<SessionSearchIndex> {
    GLOBAL_INDEX.get_or_init(|| Mutex::new(SessionSearchIndex::new()))
}

/// BUG-046 修复：Mutex 中毒恢复，避免级联 panic
fn lock_index() -> std::sync::MutexGuard<'static, SessionSearchIndex> {
    global_index().lock().unwrap_or_else(|e| e.into_inner())
}

/// 会话搜索索引
pub struct SessionSearchIndex {
    /// 嵌入索引
    index: EmbeddingIndex,
    /// 已索引的会话 ID 集合（避免重复索引）
    indexed_sessions: std::collections::HashSet<String>,
    /// 总消息数
    total_messages: usize,
}

impl Default for SessionSearchIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionSearchIndex {
    pub fn new() -> Self {
        Self {
            index: EmbeddingIndex::new(),
            indexed_sessions: std::collections::HashSet::new(),
            total_messages: 0,
        }
    }

    /// 索引单条消息
    pub fn add_message(&mut self, msg: IndexableMessage) {
        // 跳过过短的消息
        if msg.text.trim().len() < 5 {
            return;
        }

        let embedding = embed(&msg.text);
        let mut metadata = HashMap::new();
        metadata.insert("session_id".to_string(), msg.session_id.clone());
        metadata.insert("role".to_string(), msg.role.clone());
        metadata.insert("timestamp".to_string(), msg.timestamp.clone());

        self.index.add(EmbeddingEntry {
            text: msg.text,
            embedding,
            metadata,
        });
        self.indexed_sessions.insert(msg.session_id);
        self.total_messages += 1;
    }

    /// 批量索引消息
    pub fn add_messages(&mut self, messages: Vec<IndexableMessage>) {
        for msg in messages {
            self.add_message(msg);
        }
    }

    /// 索引完整会话（若已索引则跳过）
    ///
    /// 返回是否实际索引（false 表示已索引过）
    pub fn index_session(&mut self, session_id: &str, messages: Vec<IndexableMessage>) -> bool {
        if self.indexed_sessions.contains(session_id) {
            debug!("会话 {} 已索引，跳过", session_id);
            return false;
        }
        let count = messages.len();
        self.add_messages(messages);
        debug!(
            "索引会话 {}: {} 条消息（总计 {} 条）",
            session_id, count, self.total_messages
        );
        true
    }

    /// 搜索
    pub fn search(&self, query: &str, opts: &SearchOptions) -> Vec<SearchResult> {
        if self.index.is_empty() {
            return Vec::new();
        }

        let query_vec = embed(query);

        let filter = |entry: &EmbeddingEntry| -> bool {
            // 会话过滤
            if let Some(ref filter) = opts.session_filter {
                let sid = entry
                    .metadata
                    .get("session_id")
                    .map(|s| s.as_str())
                    .unwrap_or("");
                if !filter.iter().any(|f| f == sid) {
                    return false;
                }
            }
            // 工具消息过滤
            if !opts.include_tool_messages
                && entry.metadata.get("role").map(|s| s.as_str()) == Some("tool")
            {
                return false;
            }
            true
        };

        let raw_results = self
            .index
            .search_with_filter(&query_vec, opts.top_n * 3, filter);

        // 按会话分组去重
        let mut per_session: HashMap<String, Vec<(&EmbeddingEntry, f32)>> = HashMap::new();
        for (entry, score) in raw_results {
            if score < opts.min_score {
                continue;
            }
            let sid = entry
                .metadata
                .get("session_id")
                .cloned()
                .unwrap_or_default();
            per_session.entry(sid).or_default().push((entry, score));
        }

        // 每个会话最多保留 max_per_session 条
        let mut all_results: Vec<SearchResult> = Vec::new();
        for (_, mut entries) in per_session {
            entries.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            entries.truncate(opts.max_per_session);
            for (entry, score) in entries {
                all_results.push(SearchResult {
                    session_id: entry
                        .metadata
                        .get("session_id")
                        .cloned()
                        .unwrap_or_default(),
                    text: entry.text.clone(),
                    score,
                    role: entry.metadata.get("role").cloned().unwrap_or_default(),
                    timestamp: entry.metadata.get("timestamp").cloned().unwrap_or_default(),
                    context_before: None,
                });
            }
        }

        // 按相似度降序排序
        all_results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        all_results.truncate(opts.top_n);
        all_results
    }

    /// 清空索引
    pub fn clear(&mut self) {
        self.index.clear();
        self.indexed_sessions.clear();
        self.total_messages = 0;
    }

    /// 清除指定会话的索引
    pub fn clear_session(&mut self, session_id: &str) {
        self.index
            .entries
            .retain(|e| e.metadata.get("session_id") != Some(&session_id.to_string()));
        self.indexed_sessions.remove(session_id);
        self.total_messages = self.index.entries.len();
    }

    /// 获取统计信息
    pub fn stats(&self) -> IndexStats {
        IndexStats {
            total_messages: self.total_messages,
            total_sessions: self.indexed_sessions.len(),
        }
    }

    /// 序列化索引为 JSON（用于持久化）
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        self.index.to_json()
    }

    /// 从 JSON 加载索引
    pub fn load_from_json(&mut self, json: &str) -> Result<(), serde_json::Error> {
        let restored = EmbeddingIndex::from_json(json)?;
        self.index = restored;
        // 重建 indexed_sessions
        self.indexed_sessions.clear();
        for entry in &self.index.entries {
            if let Some(sid) = entry.metadata.get("session_id") {
                self.indexed_sessions.insert(sid.clone());
            }
        }
        self.total_messages = self.index.entries.len();
        Ok(())
    }
}

/// 索引统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStats {
    pub total_messages: usize,
    pub total_sessions: usize,
}

// -------------------- 全局便捷函数 --------------------

/// 向全局索引添加消息
pub fn add_message(msg: IndexableMessage) {
    let mut idx = lock_index();
    idx.add_message(msg);
}

/// 批量添加消息
pub fn add_messages(messages: Vec<IndexableMessage>) {
    let mut idx = lock_index();
    idx.add_messages(messages);
}

/// 索引会话
pub fn index_session(session_id: &str, messages: Vec<IndexableMessage>) -> bool {
    let mut idx = lock_index();
    idx.index_session(session_id, messages)
}

/// 搜索
pub fn search(query: &str, opts: &SearchOptions) -> Vec<SearchResult> {
    let idx = lock_index();
    idx.search(query, opts)
}

/// 快速搜索（使用默认选项）
pub fn quick_search(query: &str, top_n: usize) -> Vec<SearchResult> {
    let opts = SearchOptions {
        top_n,
        ..Default::default()
    };
    search(query, &opts)
}

/// 清空全局索引
pub fn clear_index() {
    let mut idx = lock_index();
    idx.clear();
}

/// 清除指定会话
pub fn clear_session_index(session_id: &str) {
    let mut idx = lock_index();
    idx.clear_session(session_id);
}

/// 获取统计信息
pub fn index_stats() -> IndexStats {
    let idx = lock_index();
    idx.stats()
}

/// 格式化搜索结果为可读文本（用于注入到 agent 上下文）
pub fn format_search_results(results: &[SearchResult]) -> String {
    if results.is_empty() {
        return String::new();
    }

    let mut output = String::new();
    output.push_str("[跨会话语义检索结果]\n");
    for (i, r) in results.iter().enumerate() {
        output.push_str(&format!(
            "{}. [score={:.3}, session={}, role={}] {}\n",
            i + 1,
            r.score,
            r.session_id,
            r.role,
            r.text.chars().take(200).collect::<String>()
        ));
    }
    output
}

/// 生成会话摘要（用于索引）
///
/// 提取消息的关键内容，截断到合理长度。
///
/// R8-BUG-008 修复：原实现长度判断用字节（`text.len()`）但截断用字符
/// （`text.chars().take(max_len)`），对多字节 UTF-8 文本（如中文）语义不一致：
/// 一个 50 字符的中文文本约 150 字节，`len() <= 100` 为 false 触发截断，
/// 但 `chars().take(100)` 取 100 个字符（300 字节），结果比原文还长。
/// 修复：统一为字节语义——按字节截断，但保证不切断 UTF-8 字符边界。
pub fn summarize_for_index(text: &str, max_len: usize) -> String {
    if text.len() <= max_len {
        return text.to_string();
    }
    // 按字节截断，回退到最近的字符边界避免切断 UTF-8 字符
    let mut end = max_len;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = text.get(..end).unwrap_or(text);
    format!("{}...", truncated)
}

/// 从消息列表生成可索引的消息（跳过空消息和系统消息）
pub fn messages_to_indexable(
    session_id: &str,
    messages: &[(String, String, String)], // (role, text, timestamp)
) -> Vec<IndexableMessage> {
    messages
        .iter()
        .filter(|(role, text, _)| !text.trim().is_empty() && role != "system")
        .map(|(role, text, ts)| IndexableMessage {
            session_id: session_id.to_string(),
            text: summarize_for_index(text, 1000),
            role: role.clone(),
            timestamp: ts.clone(),
        })
        .collect()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_msg(session: &str, role: &str, text: &str) -> IndexableMessage {
        IndexableMessage {
            session_id: session.to_string(),
            text: text.to_string(),
            role: role.to_string(),
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    #[test]
    fn test_search_options_default() {
        let opts = SearchOptions::default();
        assert_eq!(opts.top_n, 10);
        assert_eq!(opts.max_per_session, 2);
        assert!((opts.min_score - 0.3).abs() < 0.001);
        assert!(opts.session_filter.is_none());
        assert!(!opts.include_tool_messages);
    }

    #[test]
    fn test_index_add_message() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "hello world from rust"));
        assert_eq!(idx.total_messages, 1);
        assert_eq!(idx.indexed_sessions.len(), 1);
    }

    #[test]
    fn test_index_skips_short_messages() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "hi"));
        idx.add_message(make_msg("s1", "user", "ok"));
        assert_eq!(idx.total_messages, 0, "短消息应被跳过");
    }

    #[test]
    fn test_index_session_deduplication() {
        let mut idx = SessionSearchIndex::new();
        let msgs = vec![make_msg("s1", "user", "rust programming language")];
        assert!(idx.index_session("s1", msgs));
        // 第二次索引同一会话应返回 false
        let msgs2 = vec![make_msg("s1", "user", "different content here")];
        assert!(!idx.index_session("s1", msgs2));
    }

    #[test]
    fn test_search_returns_relevant() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg(
            "s1",
            "user",
            "how to implement binary search in rust",
        ));
        idx.add_message(make_msg("s2", "user", "cooking italian pasta recipe"));
        idx.add_message(make_msg(
            "s3",
            "user",
            "rust ownership and borrowing concepts",
        ));

        let results = idx.search("rust programming", &SearchOptions::default());
        assert!(!results.is_empty());
        // 最相关的应包含 rust
        assert!(results[0].text.contains("rust"));
    }

    #[test]
    fn test_search_empty_index() {
        let idx = SessionSearchIndex::new();
        let results = idx.search("anything", &SearchOptions::default());
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_min_score_filter() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "rust programming language"));

        let opts = SearchOptions {
            min_score: 0.99, // 极高阈值
            ..Default::default()
        };
        let results = idx.search("completely different topic cooking", &opts);
        // 相似度应低于 0.99，被过滤掉
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_max_per_session() {
        let mut idx = SessionSearchIndex::new();
        // 同一会话多条消息
        idx.add_message(make_msg("s1", "user", "rust programming language one"));
        idx.add_message(make_msg("s1", "user", "rust programming language two"));
        idx.add_message(make_msg("s1", "user", "rust programming language three"));

        let opts = SearchOptions {
            top_n: 10,
            max_per_session: 1,
            ..Default::default()
        };
        let results = idx.search("rust programming", &opts);
        // 每会话最多 1 条
        let s1_count = results.iter().filter(|r| r.session_id == "s1").count();
        assert!(s1_count <= 1);
    }

    #[test]
    fn test_search_session_filter() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "rust programming language"));
        idx.add_message(make_msg("s2", "user", "rust coding features"));

        let opts = SearchOptions {
            session_filter: Some(vec!["s1".to_string()]),
            ..Default::default()
        };
        let results = idx.search("rust", &opts);
        // 应只返回 s1 的结果
        assert!(results.iter().all(|r| r.session_id == "s1"));
    }

    #[test]
    fn test_search_exclude_tool_messages() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "rust programming language"));
        idx.add_message(make_msg("s1", "tool", "executed bash command rust"));

        let opts = SearchOptions {
            include_tool_messages: false,
            ..Default::default()
        };
        let results = idx.search("rust", &opts);
        // 不应包含 tool 消息
        assert!(results.iter().all(|r| r.role != "tool"));
    }

    #[test]
    fn test_search_include_tool_messages() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "tool", "executed rust command in bash"));

        let opts = SearchOptions {
            include_tool_messages: true,
            ..Default::default()
        };
        let results = idx.search("rust command", &opts);
        // 应包含 tool 消息
        assert!(results.iter().any(|r| r.role == "tool"));
    }

    #[test]
    fn test_clear_index() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "hello world"));
        idx.clear();
        assert_eq!(idx.total_messages, 0);
        assert!(idx.indexed_sessions.is_empty());
    }

    #[test]
    fn test_clear_session() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "hello from session one"));
        idx.add_message(make_msg("s2", "user", "hello from session two"));
        idx.clear_session("s1");
        assert!(!idx.indexed_sessions.contains("s1"));
        assert!(idx.indexed_sessions.contains("s2"));
    }

    #[test]
    fn test_stats() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "message one here"));
        idx.add_message(make_msg("s1", "user", "message two here"));
        idx.add_message(make_msg("s2", "user", "message three here"));

        let stats = idx.stats();
        assert_eq!(stats.total_messages, 3);
        assert_eq!(stats.total_sessions, 2);
    }

    #[test]
    fn test_json_roundtrip() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg("s1", "user", "rust programming language"));

        let json = idx.to_json().unwrap();
        let mut restored = SessionSearchIndex::new();
        restored.load_from_json(&json).unwrap();

        assert_eq!(restored.total_messages, 1);
        assert!(restored.indexed_sessions.contains("s1"));
    }

    #[test]
    fn test_format_search_results_empty() {
        let output = format_search_results(&[]);
        assert!(output.is_empty());
    }

    #[test]
    fn test_format_search_results_with_data() {
        let results = vec![SearchResult {
            session_id: "s1".to_string(),
            text: "hello world".to_string(),
            score: 0.85,
            role: "user".to_string(),
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            context_before: None,
        }];
        let output = format_search_results(&results);
        assert!(output.contains("[跨会话语义检索结果]"));
        assert!(output.contains("hello world"));
        assert!(output.contains("score=0.850"));
    }

    #[test]
    fn test_summarize_for_index_short() {
        let result = summarize_for_index("short text", 100);
        assert_eq!(result, "short text");
    }

    #[test]
    fn test_summarize_for_index_long() {
        let long_text = "a".repeat(200);
        let result = summarize_for_index(&long_text, 50);
        assert!(result.ends_with("..."));
        assert_eq!(result.len(), 53); // 50 + "..."
    }

    #[test]
    fn test_messages_to_indexable_filters() {
        let messages = vec![
            (
                "system".to_string(),
                "system prompt".to_string(),
                "ts1".to_string(),
            ),
            (
                "user".to_string(),
                "hello world".to_string(),
                "ts2".to_string(),
            ),
            ("user".to_string(), "".to_string(), "ts3".to_string()), // 空消息
            (
                "assistant".to_string(),
                "response here".to_string(),
                "ts4".to_string(),
            ),
        ];
        let result = messages_to_indexable("s1", &messages);
        // system 和空消息应被过滤
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].role, "user");
        assert_eq!(result[1].role, "assistant");
    }

    #[test]
    fn test_global_add_and_search() {
        // 使用唯一 session_id 避免并行干扰
        let sid = format!("test_global_{}", std::process::id());
        clear_session_index(&sid);

        add_message(make_msg(&sid, "user", "rust programming language features"));
        let results = quick_search("rust coding", 5);
        // 应能找到（至少不 panic）
        let _ = results;

        clear_session_index(&sid);
    }

    #[test]
    fn test_global_stats() {
        let stats = index_stats();
        // 验证函数可用
        let _ = stats.total_messages;
    }
}
