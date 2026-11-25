// =============================================================================
// SinoCode Core - 跨会话 RAG 检索 (Session Search)
// =============================================================================
// + `session_search_index.rs`：
// 跨所有历史会话进行语义检索，让 agent 能回忆过往工作。
//
// 核心功能：
// 1. 索引历史会话消息（用户消息 + assistant 回复 + 工具调用摘要）
// 2. 基于向量相似度检索最相关的 N 条历史消息
// 3. 按会话分组去重，避免同一会话多次出现
// 4. 异步预热索引
//
// 与 sinocode 现有 session_store 的区别：
// - session_store：按会话 ID 查询完整历史，无跨会话检索
// - session_search：跨所有会话语义检索，返回最相关的片段
//
// =============================================================================
// 接线状态：已启用
// =============================================================================
// 写入侧：`session_store::save_data_locked` 每次落盘调 `index_session_incremental`
//         （只嵌入新增尾部）；`warm_from_store` 在检索前按更新时间补齐最近
//         DEFAULT_WARM_SESSIONS 个历史会话。索引会话数有上限
//         MAX_INDEXED_SESSIONS，超出按「最久未写入」淘汰。
// 读取侧：CLI `sinocode session search`、TUI `/recall`、GUI `search_sessions`
//         经 `recall` 查询。索引是**进程内内存态**，不落盘、不跨进程共享。
// 嵌入后端是本地 TF-IDF + 特征哈希（sinocode_models::embedding），无需网络/模型。
// =============================================================================

#[cfg(test)]
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sinocode_models::embedding::{embed, EmbeddingEntry, EmbeddingIndex};
use std::collections::{HashMap, VecDeque};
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

/// 索引最多保留多少个会话（超出按「最久未写入」淘汰）。
///
/// 落盘钩子对**每个**被保存的会话都建索引，长驻进程（GUI）里会话数只增不减；
/// 启动期的一次性维护（标题回填、超大历史压缩）还会批量走同一个落盘入口，
/// 绕过 `DEFAULT_WARM_SESSIONS` 的预热门槛。没有上限就是内存无界增长。
///
/// 取 150 而非 100：给预热留出余量，避免「预热刚补齐最近 100 个，写入钩子
/// 立刻把它们挤掉」的抖动。淘汰按写入顺序而非纯插入顺序（见 `mark_indexed`），
/// 预热补齐的会话会被移到队尾，下一次检索因此命中缓存而不是重新嵌入。
pub const MAX_INDEXED_SESSIONS: usize = 150;

/// 会话搜索索引
pub struct SessionSearchIndex {
    /// 嵌入索引
    index: EmbeddingIndex,
    /// 已索引的会话 ID 集合（避免重复索引）
    indexed_sessions: std::collections::HashSet<String>,
    /// 每个会话已索引的**原始消息条数**（增量索引用：只嵌入新增尾部）
    indexed_len: HashMap<String, usize>,
    /// 会话写入顺序（队首最久未写入），容量淘汰用
    index_order: VecDeque<String>,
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
            indexed_len: HashMap::new(),
            index_order: VecDeque::new(),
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
        self.mark_indexed(&msg.session_id);
        // 计数取实际条目数而非 +=1：mark_indexed 可能淘汰会话，clear_session
        // 已按剩余条目重算过总数，再自增就把刚加的那条重复计一次。
        self.total_messages = self.index.entries.len();
    }

    /// 登记会话已进索引，并把它移到写入队尾；超出容量时淘汰最久未写入的会话
    ///
    /// 「移到队尾」是防抖动的关键：`warm_from_store` 每次检索前补齐最近 100 个
    /// 会话，若按纯插入顺序淘汰，刚补齐的会话会被随后的写入挤掉，下一次检索
    /// 又得重新读盘嵌入。按写入顺序淘汰后，预热过的会话留在队尾，重复检索命中缓存。
    fn mark_indexed(&mut self, session_id: &str) {
        if self.indexed_sessions.insert(session_id.to_string()) {
            self.index_order.push_back(session_id.to_string());
        } else if self.index_order.back().map(|s| s.as_str()) != Some(session_id) {
            self.index_order.retain(|s| s != session_id);
            self.index_order.push_back(session_id.to_string());
        }
        while self.indexed_sessions.len() > MAX_INDEXED_SESSIONS {
            match self.index_order.pop_front() {
                Some(oldest) => {
                    debug!("跨会话索引超出容量，淘汰会话 {}", oldest);
                    self.clear_session(&oldest);
                }
                None => break,
            }
        }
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
                let context_before = self.context_before_for(entry);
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
                    context_before,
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

    /// 取同会话中紧邻 `target` 的前一条消息摘要，填充 `SearchResult.context_before`。
    ///
    /// v1.0.596：该字段此前恒为 `None`（声明了但从未填充）。这里只做元数据/文本
    /// 读取，不触碰嵌入向量，也不改 `recall()` 的 wire 行为。用指针定位 target
    /// 在 `entries` 中的位置，向前找第一条同会话消息；没有则 `None`。
    fn context_before_for(&self, target: &EmbeddingEntry) -> Option<String> {
        let sid = target.metadata.get("session_id")?.as_str();
        let pos = self
            .index
            .entries
            .iter()
            .position(|e| std::ptr::eq(e, target))?;
        self.index.entries[..pos]
            .iter()
            .rev()
            .find(|e| e.metadata.get("session_id").map(|s| s.as_str()) == Some(sid))
            .map(|prev| summarize_for_index(&prev.text, 160))
    }

    /// 清空索引
    pub fn clear(&mut self) {
        self.index.clear();
        self.indexed_sessions.clear();
        self.indexed_len.clear();
        self.index_order.clear();
        self.total_messages = 0;
    }

    /// 清除指定会话的索引
    pub fn clear_session(&mut self, session_id: &str) {
        self.index
            .entries
            .retain(|e| e.metadata.get("session_id") != Some(&session_id.to_string()));
        self.indexed_sessions.remove(session_id);
        self.indexed_len.remove(session_id);
        self.index_order.retain(|s| s != session_id);
        self.total_messages = self.index.entries.len();
    }

    /// 增量索引一个会话：只嵌入新增的消息尾部。
    ///
    /// 会话每轮都会落盘，全量重嵌是 O(n²)；这里按「已索引原始条数」取尾部。
    /// 消息数变少（压缩 / 回退 / 分支）时整体重建，避免索引与权威历史错位。
    ///
    /// 已知边界：条数不变但正文被改写（如撤销后重写同样条数）不会重新嵌入，
    /// 召回可能命中旧文本。对话是追加式的，这种情形少；要消除得按内容指纹比对，
    /// 代价是每次落盘全量哈希，本轮不做。
    pub fn upsert_session_messages(
        &mut self,
        session_id: &str,
        messages: &[sinocode_models::types::ChatMessage],
    ) {
        let prev = self.indexed_len.get(session_id).copied().unwrap_or(0);
        let shrank = messages.len() < prev;
        if !shrank && messages.len() == prev && self.indexed_sessions.contains(session_id) {
            return;
        }
        if shrank {
            self.clear_session(session_id);
        }
        let start = if shrank { 0 } else { prev };
        let tail = chat_messages_to_indexable(session_id, &messages[start..]);
        self.add_messages(tail);
        self.mark_indexed(session_id);
        self.indexed_len
            .insert(session_id.to_string(), messages.len());
    }

    /// 该会话是否已进索引
    pub fn is_indexed(&self, session_id: &str) -> bool {
        self.indexed_sessions.contains(session_id)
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
        // 重建 indexed_sessions 与写入顺序（条目顺序即写入顺序）
        let sids: Vec<String> = self
            .index
            .entries
            .iter()
            .filter_map(|e| e.metadata.get("session_id").cloned())
            .collect();
        self.indexed_sessions.clear();
        self.index_order.clear();
        for sid in sids {
            self.mark_indexed(&sid);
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

/// 权威会话消息 → 可索引消息（时间戳取消息自带的 Unix 秒，缺失则留空）
pub fn chat_messages_to_indexable(
    session_id: &str,
    messages: &[sinocode_models::types::ChatMessage],
) -> Vec<IndexableMessage> {
    let tuples: Vec<(String, String, String)> = messages
        .iter()
        .map(|m| {
            let ts = m
                .timestamp_secs
                .and_then(|s| chrono::DateTime::from_timestamp(s as i64, 0))
                .map(|d| d.to_rfc3339())
                .unwrap_or_default();
            (m.role.clone(), m.content.as_text(), ts)
        })
        .collect();
    messages_to_indexable(session_id, &tuples)
}

/// 增量索引一个会话（落盘入口调用，只嵌入新增尾部）
pub fn index_session_incremental(
    session_id: &str,
    messages: &[sinocode_models::types::ChatMessage],
) {
    lock_index().upsert_session_messages(session_id, messages);
}

/// 该会话是否已进索引
pub fn is_session_indexed(session_id: &str) -> bool {
    lock_index().is_indexed(session_id)
}

/// 预热时最多加载多少个会话（按更新时间倒序取最近的）。
///
/// 索引是进程内内存态：每个会话要读一份 JSON 并逐条嵌入，无上限会让首次检索
/// 卡住并吃满内存。取最近 100 个覆盖绝大多数「上次那个问题」场景。
pub const DEFAULT_WARM_SESSIONS: usize = 100;

/// 从会话存储预热索引：按更新时间取最近 `limit` 个，已索引的跳过。
///
/// 每次检索前调用是幂等的——只有新出现/未索引的会话才会真正读盘。
pub async fn warm_from_store(
    store: &crate::session_store::SessionStore,
    limit: usize,
) -> IndexStats {
    let mut metas = match store.list().await {
        Ok(m) => m,
        Err(e) => {
            debug!("跨会话检索预热：列出会话失败 {e}");
            return index_stats();
        }
    };
    metas.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    for meta in metas.into_iter().take(limit) {
        if is_session_indexed(&meta.id) {
            continue;
        }
        match store.load(&meta.id).await {
            Ok(data) => index_session_incremental(&data.id, &data.messages),
            Err(e) => debug!("跨会话检索预热：加载会话 {} 失败 {e}", meta.id),
        }
    }
    index_stats()
}

/// 跨会话检索：按需预热 + 语义检索。空查询直接返回空，不触发预热。
pub async fn recall(
    store: &crate::session_store::SessionStore,
    query: &str,
    opts: &SearchOptions,
) -> Vec<SearchResult> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    warm_from_store(store, DEFAULT_WARM_SESSIONS).await;
    search(query, opts)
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

    /// v1.0.596：`context_before` 此前恒为 `None`。同会话有前驱时必须带上摘要，
    /// 且中文 UTF-8 内容不能被截断破坏；会话第一条仍是 `None`。
    #[test]
    fn test_search_populates_context_before() {
        let mut idx = SessionSearchIndex::new();
        idx.add_message(make_msg(
            "s1",
            "user",
            "上一次我们讨论了 Rust 的所有权与借用规则",
        ));
        idx.add_message(make_msg(
            "s1",
            "user",
            "rust ownership and borrowing concepts are important",
        ));
        // 另一个会话的干扰项，不应被当成前驱
        idx.add_message(make_msg("s2", "user", "cooking pasta with tomato sauce"));

        let opts = SearchOptions {
            top_n: 10,
            max_per_session: 2,
            min_score: 0.0,
            session_filter: Some(vec!["s1".to_string()]),
            include_tool_messages: false,
        };
        let results = idx.search("rust ownership", &opts);

        let hit = results
            .iter()
            .find(|r| r.text.contains("ownership"))
            .expect("应命中 rust ownership 那条");
        let ctx = hit
            .context_before
            .as_deref()
            .expect("同会话有前一条，context_before 不应为 None");
        assert!(ctx.contains("所有权"), "前一条摘要应保留中文内容: {}", ctx);

        let first = results
            .iter()
            .find(|r| r.text.contains("所有权"))
            .expect("应能检索到会话第一条");
        assert!(
            first.context_before.is_none(),
            "会话第一条不应有 context_before"
        );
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

    // ── 接线：增量索引 / 权威消息转换 / 端到端召回 ──

    use sinocode_models::types::ChatMessage;

    #[test]
    fn upsert_indexes_only_new_tail() {
        let mut idx = SessionSearchIndex::new();
        let first = ChatMessage::user("第一条消息内容足够长");
        idx.upsert_session_messages("tail-s1", std::slice::from_ref(&first));
        assert_eq!(idx.stats().total_messages, 1);

        // 同一批重复落盘：不得重复嵌入
        idx.upsert_session_messages("tail-s1", std::slice::from_ref(&first));
        assert_eq!(idx.stats().total_messages, 1, "重复落盘应幂等");

        // 追加一条：只嵌入尾部
        let second = ChatMessage::assistant("第二条消息内容足够长");
        idx.upsert_session_messages("tail-s1", &[first, second]);
        assert_eq!(idx.stats().total_messages, 2, "只应新增尾部一条");
    }

    #[test]
    fn upsert_rebuilds_when_history_shrinks() {
        let mut idx = SessionSearchIndex::new();
        let msgs = vec![
            ChatMessage::user("第一条消息内容足够长"),
            ChatMessage::assistant("第二条消息内容足够长"),
        ];
        idx.upsert_session_messages("shrink-s1", &msgs);
        assert_eq!(idx.stats().total_messages, 2);

        // 压缩 / 回退后消息变少：整体重建，不留孤儿条目
        idx.upsert_session_messages("shrink-s1", &msgs[..1]);
        assert_eq!(idx.stats().total_messages, 1);
        assert_eq!(idx.stats().total_sessions, 1);
    }

    #[test]
    fn chat_messages_to_indexable_skips_system_and_empty() {
        let msgs = vec![
            ChatMessage::system("系统提示词不进检索索引"),
            ChatMessage::user("   "),
            ChatMessage::user("真实用户问题内容"),
        ];
        let out = chat_messages_to_indexable("conv-s1", &msgs);
        assert_eq!(out.len(), 1, "system 与空白消息应被跳过");
        assert_eq!(out[0].role, "user");
        assert_eq!(out[0].session_id, "conv-s1");
    }

    /// 端到端：落盘钩子建索引 → recall 按正文召回（不只是标题匹配）。
    /// 阈值放到 0 是为了钉住「接线通不通」，不依赖本地嵌入的相关性调参。
    #[tokio::test]
    async fn recall_finds_session_by_message_body() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::session_store::SessionStore::new(dir.path().to_path_buf());
        let sid = format!("recall_e2e_{}", std::process::id());
        let now = chrono::Utc::now();
        let data = crate::session_store::SessionData {
            id: sid.clone(),
            // 标题刻意不含检索词：只有正文召回才能命中
            title: Some(" unrelated-title ".to_string()),
            created_at: now,
            updated_at: now,
            status: crate::session::SessionStatus::Completed,
            config: crate::session::SessionConfig::default(),
            messages: vec![
                ChatMessage::user("修复 MCP 工具重名导致的幽灵调用"),
                ChatMessage::assistant("已定位到注册表 hash 后缀未剥离"),
            ],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            project_root: None,
            agent_loop_state: None,
            model: Some("test-model".to_string()),
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 1,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree: None,
        };
        store.save_data(&data).await.unwrap();

        // 落盘入口应已把该会话纳入索引（无需显式预热）
        assert!(is_session_indexed(&sid), "save_data 应触发增量索引");

        let opts = SearchOptions {
            top_n: 5,
            min_score: 0.0,
            ..Default::default()
        };
        let results = recall(&store, "MCP 工具 重名 幽灵", &opts).await;
        assert!(
            results.iter().any(|r| r.session_id == sid),
            "应按正文召回该会话，实际: {:?}",
            results
        );

        clear_session_index(&sid);
    }

    #[tokio::test]
    async fn recall_empty_query_does_not_warm() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::session_store::SessionStore::new(dir.path().to_path_buf());
        let opts = SearchOptions::default();
        assert!(recall(&store, "   ", &opts).await.is_empty());
    }

    // ── 容量上限：落盘钩子对每个被保存的会话都建索引，没有上限就是内存无界增长 ──

    #[test]
    fn index_evicts_oldest_session_over_capacity() {
        let mut idx = SessionSearchIndex::new();
        for i in 0..=MAX_INDEXED_SESSIONS {
            idx.add_message(make_msg(
                &format!("cap-s{i}"),
                "user",
                "足够长的消息正文内容",
            ));
        }
        assert_eq!(idx.stats().total_sessions, MAX_INDEXED_SESSIONS);
        assert!(!idx.is_indexed("cap-s0"), "最久未写入的会话应被淘汰");
        assert!(idx.is_indexed(&format!("cap-s{}", MAX_INDEXED_SESSIONS)));
        assert_eq!(
            idx.stats().total_messages,
            MAX_INDEXED_SESSIONS,
            "淘汰必须连嵌入条目一起清掉，否则内存照样涨"
        );
        assert_eq!(idx.index_order.len(), idx.stats().total_sessions);
    }

    #[test]
    fn writing_again_moves_session_out_of_eviction_order() {
        let mut idx = SessionSearchIndex::new();
        for i in 0..MAX_INDEXED_SESSIONS {
            idx.add_message(make_msg(
                &format!("lru-s{i}"),
                "user",
                "足够长的消息正文内容",
            ));
        }
        // 重新写入最旧的那个：它应被移到队尾。否则每次检索前的预热补齐都会
        // 被随后的写入挤掉，下一次检索又得重新读盘嵌入（抖动）。
        idx.add_message(make_msg("lru-s0", "user", "追加的一条新消息内容"));
        idx.add_message(make_msg("lru-new", "user", "足够长的消息正文内容"));
        assert!(idx.is_indexed("lru-s0"), "刚写入过的会话不该被淘汰");
        assert!(!idx.is_indexed("lru-s1"), "应淘汰最久未写入的那个");
        assert_eq!(idx.stats().total_sessions, MAX_INDEXED_SESSIONS);
    }

    #[test]
    fn upsert_and_clear_keep_eviction_order_consistent() {
        let mut idx = SessionSearchIndex::new();
        let msg = ChatMessage::user("足够长的消息正文内容");
        for i in 0..MAX_INDEXED_SESSIONS {
            idx.upsert_session_messages(&format!("up-s{i}"), std::slice::from_ref(&msg));
        }
        assert_eq!(idx.stats().total_sessions, MAX_INDEXED_SESSIONS);

        // 清掉中间一个：写入队列必须同步收缩，否则淘汰会拿到已不存在的会话 id，
        // 名额白占、容量收敛不到上限
        idx.clear_session("up-s5");
        assert_eq!(idx.index_order.len(), MAX_INDEXED_SESSIONS - 1);

        idx.upsert_session_messages("up-new1", std::slice::from_ref(&msg));
        idx.upsert_session_messages("up-new2", std::slice::from_ref(&msg));
        assert_eq!(idx.stats().total_sessions, MAX_INDEXED_SESSIONS);
        assert!(!idx.is_indexed("up-s0"));
        assert!(idx.is_indexed("up-new2"));
        assert_eq!(idx.index_order.len(), idx.stats().total_sessions);
    }
}
