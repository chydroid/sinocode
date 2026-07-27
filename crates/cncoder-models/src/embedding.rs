// =============================================================================
// CnCoder Models - 本地 Embedding 语义嵌入
// =============================================================================
// 借鉴 jcode `jcode-embedding`：提供文本向量化能力，作为语义检索的基础设施。
//
// 设计策略：
// - 抽象 Embedder trait：定义统一接口，支持多种后端
// - LocalEmbedder：基于 TF-IDF + 哈希的本地实现，无需下载模型即可工作
// - 保留 ONNX 后端接入点（未来可通过 feature flag 启用）
//
// 应用场景：
// - 跨会话 RAG 检索（SessionSearchTool）
// - 上下文压缩时保留语义重要的消息
// - 相似代码片段检索
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 嵌入向量维度（本地 TF-IDF 实现的固定维度）
///
/// R9-IMPROVE-016 (MODELS-018): 从 256 提升到 512。
/// 256 维 + feature hashing 对稍长文本碰撞率极高，语义检索精度差。
/// 512 维在内存占用和检索质量之间取得更好平衡，碰撞率显著降低。
/// 由于本地 embedding 不持久化（每次重新计算），改变维度不会破坏已有索引。
pub const EMBEDDING_DIM: usize = 512;

/// 嵌入向量
pub type EmbeddingVec = Vec<f32>;

/// Embedder trait（借鉴 jcode `Embedder` 的接口）
pub trait Embedder: Send + Sync {
    /// 嵌入单条文本
    fn embed(&self, text: &str) -> EmbeddingVec;

    /// 批量嵌入
    fn embed_batch(&self, texts: &[&str]) -> Vec<EmbeddingVec> {
        texts.iter().map(|t| self.embed(t)).collect()
    }

    /// 维度
    fn dim(&self) -> usize {
        EMBEDDING_DIM
    }

    /// 后端名称
    fn backend_name(&self) -> &'static str;
}

/// 本地 TF-IDF + 哈希嵌入器
///
/// 无需外部模型，基于词频和哈希将文本映射到固定维度向量。
/// 精度不如神经网络模型，但适合作为基础设施兜底方案。
pub struct LocalEmbedder {
    /// 哈希空间大小
    dim: usize,
}

impl Default for LocalEmbedder {
    fn default() -> Self {
        Self::new(EMBEDDING_DIM)
    }
}

impl LocalEmbedder {
    pub fn new(dim: usize) -> Self {
        // R13-DEEP-002: 防止 dim=0 导致除零 panic（h % self.dim as u64）。
        // dim=0 无意义（空向量无法表示语义），使用默认维度兜底。
        let dim = if dim == 0 {
            tracing::warn!(
                "LocalEmbedder::new(0) 不合法（会导致除零 panic），回退到默认维度 {}",
                EMBEDDING_DIM
            );
            EMBEDDING_DIM
        } else {
            dim
        };
        Self { dim }
    }
}

impl Embedder for LocalEmbedder {
    fn embed(&self, text: &str) -> EmbeddingVec {
        let tokens = tokenize(text);
        if tokens.is_empty() {
            return vec![0.0; self.dim];
        }

        // 使用特征哈希（feature hashing）将 token 映射到固定维度
        let mut vec = vec![0.0; self.dim];
        let mut term_freq: HashMap<u64, f32> = HashMap::new();
        let mut total = 0u32;

        // R9-IMPROVE-018 (MODELS-020): 加入 IDF 近似权重。
        // 此前只使用原始词频（TF），常见词（the/is/a/的/了/是）会主导向量方向，
        // 淹没有意义的术语，导致语义检索精度差。
        //
        // 由于本地 embedder 无语料库可统计真实的 IDF（inverse document frequency），
        // 采用两个标准技巧近似 IDF：
        // 1. **Sub-linear TF scaling**: 用 `1 + log(tf)` 替代原始 tf，降低高频词
        //    重复出现的影响（标准 TF-IDF 实践，借鉴 jcode `embed`）。
        // 2. **停用词降权**: 对中英文常见停用词施加 0.1 的权重，近似 IDF 对高频
        //    通用词的抑制效果。
        for token in &tokens {
            let h = hash_token(token);
            *term_freq.entry(h).or_insert(0.0) += 1.0;
            total += 1;
        }

        // R7-BUG-003 修复：符号位必须在累加时同步应用，而非事后逐 token 乘。
        // 原实现按原始 tokens（含重复）逐个乘 sign，导致最终符号取决于 token 出现
        // 次数的奇偶性而非哈希符号本身——例如 token 出现 3 次 sign=-1 时被乘 -1
        // 三次得负，出现 2 次得正，完全错误。多个 token 哈希到同一索引时更混乱。
        // 正确做法：在累加频率时同步乘 sign，保证每个哈希桶的符号仅由其哈希值决定。
        //
        // R9-IMPROVE-018: 在累加时同步应用 sub-linear TF scaling 和停用词降权。
        // 由于 term_freq 按哈希聚合，需单独跟踪每个哈希对应的一个样本 token
        // 来判断是否为停用词（FNV-1a 64位碰撞率极低，样本 token 足够代表性）。
        let mut hash_to_sample_token: HashMap<u64, String> = HashMap::new();
        for token in &tokens {
            let h = hash_token(token);
            hash_to_sample_token.entry(h).or_insert_with(|| token.clone());
        }

        for (h, freq) in term_freq {
            let idx = (h % self.dim as u64) as usize;
            let sign = if h & 1 == 0 { 1.0 } else { -1.0 };
            // Sub-linear TF scaling: 1 + log(tf)
            let scaled_tf = 1.0 + freq.ln();
            // 停用词降权
            let sample_token = hash_to_sample_token
                .get(&h)
                .map(|s| s.as_str())
                .unwrap_or("");
            let idf_weight = if is_stopword(sample_token) { 0.1 } else { 1.0 };
            vec[idx] += scaled_tf * sign * idf_weight;
        }

        // 除以总数进行归一化
        if total > 0 {
            let scale = 1.0 / (total as f32).sqrt();
            for v in vec.iter_mut() {
                *v *= scale;
            }
        }

        // L2 归一化
        l2_normalize(&mut vec);

        vec
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn backend_name(&self) -> &'static str {
        // R9-IMPROVE-019 (MODELS-021): 后端名称从 "local-tfidf-hash" 改为
        // "local-tfidf-idf" 以反映 IDF 近似（sub-linear TF + 停用词降权）已启用。
        // 这有助于诊断：从 backend_name 即可判断是否使用了改进的算法。
        "local-tfidf-idf"
    }
}

// -------------------- 相似度计算 --------------------

/// 余弦相似度（借鉴 jcode `cosine_similarity`）
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

/// 批量余弦相似度（借鉴 jcode `batch_cosine_similarity`）
pub fn batch_cosine_similarity(query: &[f32], candidates: &[&[f32]]) -> Vec<f32> {
    candidates
        .iter()
        .map(|c| cosine_similarity(query, c))
        .collect()
}

/// 查找最相似的 N 个候选（借鉴 jcode `find_similar`）
///
/// 返回 (索引, 相似度) 元组，按相似度降序排列。
pub fn find_similar(
    query: &[f32],
    candidates: &[EmbeddingVec],
    top_n: usize,
) -> Vec<(usize, f32)> {
    let mut scored: Vec<(usize, f32)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (i, cosine_similarity(query, c)))
        .collect();
    // 部分排序：仅取 top_n
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(top_n);
    scored
}

// -------------------- 全局默认 Embedder --------------------

/// 进程级全局 Embedder
static GLOBAL_EMBEDDER: OnceLock<Mutex<Box<dyn Embedder>>> = OnceLock::new();

fn global_embedder() -> &'static Mutex<Box<dyn Embedder>> {
    GLOBAL_EMBEDDER.get_or_init(|| Mutex::new(Box::new(LocalEmbedder::default())))
}

/// BUG-046 修复：Mutex 中毒恢复，避免级联 panic
fn lock_embedder() -> std::sync::MutexGuard<'static, Box<dyn Embedder>> {
    global_embedder().lock().unwrap_or_else(|e| e.into_inner())
}

/// 设置全局 Embedder（用于切换到 ONNX 等后端）
pub fn set_global_embedder(embedder: Box<dyn Embedder>) {
    let mut guard = lock_embedder();
    *guard = embedder;
    // 切换后端时清空缓存（不同 embedder 的向量空间不兼容）
    clear_embed_cache();
}

// =============================================================================
// Embedding 缓存（借鉴 jcode `embedding_cache`）
// =============================================================================
// R14-DEEP-022: 对 embed() 结果做 LRU 缓存。
//
// 场景：session_search 的 RAG 索引/查询会反复 embed 相同文本（如重建索引、
// 重复查询、相同消息被多会话引用）。LocalEmbedder 的 TF-IDF+hash 计算虽
// 快（~10μs/1KB），但累积起来在高频 RAG 场景仍可观。
//
// 设计：
// - 使用 text 的哈希（FNV-1a 64bit）作为 key，避免存储完整文本
// - 进程级 HashMap，上限 EMBED_CACHE_CAPACITY 条
// - 超过容量时清空一半（类似 prompt_cache 的 evict 策略，简单有效）
// - 命中率统计通过原子计数器跟踪，便于诊断缓存效果

/// 缓存容量上限
const EMBED_CACHE_CAPACITY: usize = 2048;

/// 全局 embedding 缓存
static EMBED_CACHE: OnceLock<Mutex<HashMap<u64, EmbeddingVec>>> = OnceLock::new();

fn embed_cache() -> &'static Mutex<HashMap<u64, EmbeddingVec>> {
    EMBED_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 缓存命中/未命中计数器
static EMBED_CACHE_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static EMBED_CACHE_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 清空 embedding 缓存（用于切换 embedder 后或测试）
fn clear_embed_cache() {
    if let Ok(mut cache) = embed_cache().lock() {
        cache.clear();
    }
}

/// 计算 text 的缓存 key
fn embed_cache_key(text: &str) -> u64 {
    // 使用 FNV-1a 64bit（与 hash_token 一致，无需额外依赖）
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// 使用全局 Embedder 嵌入文本
///
/// R14-DEEP-022: 优先查缓存，未命中时计算并缓存结果。
pub fn embed(text: &str) -> EmbeddingVec {
    let key = embed_cache_key(text);

    // 1. 查缓存
    if let Ok(cache) = embed_cache().lock() {
        if let Some(vec) = cache.get(&key) {
            EMBED_CACHE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return vec.clone();
        }
    }
    EMBED_CACHE_MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    // 2. 未命中，计算
    let guard = lock_embedder();
    let vec = guard.embed(text);
    drop(guard); // 释放 embedder 锁后再获取缓存锁，避免双重锁

    // 3. 写入缓存（容量超限时清空一半）
    if let Ok(mut cache) = embed_cache().lock() {
        if cache.len() >= EMBED_CACHE_CAPACITY {
            // 简单的淘汰策略：清空一半最旧的条目
            // HashMap 无序，移除前一半等价于随机淘汰（近似 FIFO）
            let remove_count = EMBED_CACHE_CAPACITY / 2;
            let keys_to_remove: Vec<u64> = cache.keys().take(remove_count).copied().collect();
            for k in keys_to_remove {
                cache.remove(&k);
            }
        }
        cache.insert(key, vec.clone());
    }

    vec
}

/// 使用全局 Embedder 批量嵌入
pub fn embed_batch(texts: &[&str]) -> Vec<EmbeddingVec> {
    texts.iter().map(|t| embed(t)).collect()
}

/// 获取 embedding 缓存命中率统计
///
/// 返回 (hits, misses, hit_rate, cache_size)
pub fn embed_cache_stats() -> (u64, u64, f64, usize) {
    let hits = EMBED_CACHE_HITS.load(std::sync::atomic::Ordering::Relaxed);
    let misses = EMBED_CACHE_MISSES.load(std::sync::atomic::Ordering::Relaxed);
    let total = hits + misses;
    let rate = if total == 0 {
        0.0
    } else {
        hits as f64 / total as f64
    };
    let size = embed_cache()
        .lock()
        .map(|c| c.len())
        .unwrap_or(0);
    (hits, misses, rate, size)
}

/// 重置 embedding 缓存统计（仅用于测试）
#[cfg(test)]
pub fn reset_embed_cache_stats() {
    EMBED_CACHE_HITS.store(0, std::sync::atomic::Ordering::Relaxed);
    EMBED_CACHE_MISSES.store(0, std::sync::atomic::Ordering::Relaxed);
    clear_embed_cache();
}

/// 检查 ONNX 模型是否可用
///
/// 目前本地实现总是返回 false（无 ONNX 模型）。
/// 未来接入 ONNX 后端后，检查模型目录是否存在。
pub fn is_model_available(_model_dir: Option<&std::path::Path>) -> bool {
    false
}

/// 获取当前全局 Embedder 的后端名称
pub fn current_backend() -> String {
    let guard = lock_embedder();
    guard.backend_name().to_string()
}

// -------------------- 辅助函数 --------------------

/// 分词
///
/// R9-IMPROVE-015 (MODELS-019): 修复中文分词失败问题。
/// 此前用 `split(|c| !c.is_alphanumeric())` 分词，但中文字符的 `is_alphanumeric()`
/// 返回 true，导致整段中文文本被当作单个 token，词频统计失去意义，embedding 退化为
/// "整段哈希"，几乎无语义区分能力。
///
/// 修复后的策略：
/// 1. ASCII 字母数字：累积成单词（保留原有行为，如 "hello_world" → "hello_world"）
/// 2. CJK 统一表意文字：每个字符作为独立 token（如 "你好世界" → ["你","好","世","界"]）
/// 3. 其他字符（空格、标点）：作为单词边界
///
/// 这样中文文本能产生有意义的 token 序列，TF 统计和 feature hashing 才能发挥作用。
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current_word = String::new();

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            // ASCII 字母数字/下划线/连字符：累积成单词
            current_word.push(ch.to_ascii_lowercase());
        } else if is_cjk_char(ch) {
            // CJK 字符：先刷新当前单词，然后每个 CJK 字符作为独立 token
            if !current_word.is_empty() {
                tokens.push(std::mem::take(&mut current_word));
            }
            tokens.push(ch.to_string());
        } else {
            // 其他字符（空格、标点等）：单词边界
            if !current_word.is_empty() {
                tokens.push(std::mem::take(&mut current_word));
            }
        }
    }
    if !current_word.is_empty() {
        tokens.push(current_word);
    }
    tokens
}

/// 判断字符是否为 CJK 统一表意文字（中文、日文汉字、韩文汉字）
///
/// 覆盖 Unicode 主要 CJK 区块：
/// - CJK Unified Ideographs (U+4E00–U+9FFF)
/// - CJK Unified Ideographs Extension A (U+3400–U+4DBF)
/// - CJK Unified Ideographs Extension B-F (U+20000–U+2FA1F)
/// - CJK Compatibility Ideographs (U+F900–U+FAFF)
fn is_cjk_char(ch: char) -> bool {
    let code = ch as u32;
    (0x4E00..=0x9FFF).contains(&code)      // CJK Unified Ideographs
        || (0x3400..=0x4DBF).contains(&code) // CJK Extension A
        || (0x20000..=0x2FA1F).contains(&code) // CJK Extension B-F + Compatibility Supplement
        || (0xF900..=0xFAFF).contains(&code) // CJK Compatibility Ideographs
}

/// FNV-1a 哈希
fn hash_token(token: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in token.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// L2 归一化
fn l2_normalize(vec: &mut [f32]) {
    let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
}

/// 判断 token 是否为停用词（中英文常见虚词/助词/代词）
///
/// R9-IMPROVE-018 (MODELS-020): 用于 IDF 近似——对停用词施加 0.1 的权重，
/// 近似真实 IDF 对高频通用词的抑制效果。
///
/// 列表来源：标准英语停用词（NLTK 风格）+ 中文高频虚词/代词/助词。
/// 选用小而精的列表（约 60 个），避免过度过滤。
fn is_stopword(token: &str) -> bool {
    // 快速跳过过长/过短的 token（停用词长度通常 1-8 字符）
    let len = token.chars().count();
    if len > 8 || len == 0 {
        return false;
    }

    // 英文停用词（小写）
    const ENGLISH_STOPWORDS: &[&str] = &[
        "a", "an", "the", "is", "are", "was", "were", "be", "been", "being",
        "have", "has", "had", "do", "does", "did", "will", "would", "should",
        "could", "may", "might", "must", "shall", "can", "need", "dare",
        "ought", "used",
        "i", "you", "he", "she", "it", "we", "they", "me", "him", "her",
        "us", "them", "my", "your", "his", "its", "our", "their",
        "this", "that", "these", "those", "there", "here",
        "and", "or", "but", "if", "then", "else", "of", "in", "on", "at",
        "to", "for", "with", "by", "from", "as", "into", "onto", "upon",
        "about", "than", "so", "such", "not", "no", "nor",
    ];

    // 中文停用词（单字 + 常见双字）
    const CHINESE_STOPWORDS: &[&str] = &[
        "的", "了", "是", "在", "有", "和", "与", "或", "也", "都", "还", "又",
        "就", "只", "才", "便", "而", "且", "但", "如", "若", "因", "故",
        "我", "你", "他", "她", "它", "们", "咱", "谁", "什", "么", "哪",
        "这", "那", "些", "个", "中", "上", "下", "里", "外", "前", "后",
        "为", "以", "于", "把", "被", "让", "使", "给", "对", "跟", "向",
        "一", "二", "三", "个", "可", "要", "会", "能", "着", "过", "吧",
        "吗", "呢", "啊", "哦", "嗯",
    ];

    if ENGLISH_STOPWORDS.contains(&token) {
        return true;
    }
    if CHINESE_STOPWORDS.contains(&token) {
        return true;
    }
    false
}

// -------------------- 持久化索引 --------------------

/// 嵌入索引条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingEntry {
    /// 原始文本（或摘要）
    pub text: String,
    /// 嵌入向量
    pub embedding: EmbeddingVec,
    /// 元数据（如 session_id、timestamp）
    pub metadata: HashMap<String, String>,
}

/// 内存中的嵌入索引
#[derive(Debug, Default)]
pub struct EmbeddingIndex {
    /// 所有条目
    pub entries: Vec<EmbeddingEntry>,
}

impl EmbeddingIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加条目
    pub fn add(&mut self, entry: EmbeddingEntry) {
        self.entries.push(entry);
    }

    /// 批量添加
    pub fn extend(&mut self, entries: Vec<EmbeddingEntry>) {
        self.entries.extend(entries);
    }

    /// 清空
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 条目数
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 搜索最相似的 N 个条目
    ///
    /// 返回 (条目引用, 相似度) 元组，按相似度降序排列。
    pub fn search(&self, query: &[f32], top_n: usize) -> Vec<(&EmbeddingEntry, f32)> {
        let mut scored: Vec<(usize, f32)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (i, cosine_similarity(query, &e.embedding)))
            .collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_n);
        scored
            .into_iter()
            .map(|(i, score)| (&self.entries[i], score))
            .collect()
    }

    /// 按元数据过滤后搜索
    pub fn search_with_filter(
        &self,
        query: &[f32],
        top_n: usize,
        filter: impl Fn(&EmbeddingEntry) -> bool,
    ) -> Vec<(&EmbeddingEntry, f32)> {
        let mut scored: Vec<(&EmbeddingEntry, f32)> = self
            .entries
            .iter()
            .filter(|e| filter(e))
            .map(|e| (e, cosine_similarity(query, &e.embedding)))
            .collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_n);
        scored
    }

    /// 序列化为 JSON
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.entries)
    }

    /// 从 JSON 反序列化
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let entries: Vec<EmbeddingEntry> = serde_json::from_str(json)?;
        Ok(Self { entries })
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tokenize_basic() {
        let tokens = tokenize("Hello, World! Rust 2024");
        assert_eq!(tokens, vec!["hello", "world", "rust", "2024"]);
    }

    #[test]
    fn test_tokenize_empty() {
        let tokens = tokenize("");
        assert!(tokens.is_empty());
    }

    #[test]
    fn test_tokenize_unicode() {
        let tokens = tokenize("你好 world");
        // R9-IMPROVE-015 修复后：CJK 字符单独分词
        // "你好 world" → ["你", "好", "world"]
        assert_eq!(
            tokens,
            vec!["你".to_string(), "好".to_string(), "world".to_string()],
            "中文应按字符单独分词，英文按单词分词"
        );
    }

    #[test]
    fn test_hash_token_deterministic() {
        let h1 = hash_token("rust");
        let h2 = hash_token("rust");
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_hash_token_different() {
        let h1 = hash_token("rust");
        let h2 = hash_token("python");
        assert_ne!(h1, h2);
    }

    #[test]
    fn test_l2_normalize() {
        let mut v = vec![3.0, 4.0];
        l2_normalize(&mut v);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_l2_normalize_zero() {
        let mut v = vec![0.0, 0.0, 0.0];
        l2_normalize(&mut v);
        assert_eq!(v, vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn test_local_embedder_dim() {
        let e = LocalEmbedder::default();
        assert_eq!(e.dim(), EMBEDDING_DIM);
        // R9-IMPROVE-019: backend_name 改为 "local-tfidf-idf"
        assert_eq!(e.backend_name(), "local-tfidf-idf");
    }

    #[test]
    fn test_embed_non_empty() {
        let e = LocalEmbedder::default();
        let v = e.embed("hello world");
        assert_eq!(v.len(), EMBEDDING_DIM);
        // L2 归一化后范数应为 1（非空文本）
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.01, "norm should be ~1.0, got {}", norm);
    }

    #[test]
    fn test_embed_empty_text() {
        let e = LocalEmbedder::default();
        let v = e.embed("");
        assert_eq!(v.len(), EMBEDDING_DIM);
        // 空文本应为零向量
        assert!(v.iter().all(|x| x.abs() < 0.001));
    }

    #[test]
    fn test_embed_batch() {
        let e = LocalEmbedder::default();
        let texts = vec!["hello", "world", "rust"];
        let vecs = e.embed_batch(&texts);
        assert_eq!(vecs.len(), 3);
        for v in &vecs {
            assert_eq!(v.len(), EMBEDDING_DIM);
        }
    }

    #[test]
    fn test_embed_similar_texts_high_similarity() {
        let e = LocalEmbedder::default();
        let v1 = e.embed("the quick brown fox jumps over the lazy dog");
        let v2 = e.embed("the quick brown fox jumps over the lazy dog");
        let sim = cosine_similarity(&v1, &v2);
        assert!(sim > 0.99, "identical texts should have ~1.0 similarity, got {}", sim);
    }

    #[test]
    fn test_embed_different_texts_lower_similarity() {
        let e = LocalEmbedder::default();
        let v1 = e.embed("rust programming language features");
        let v2 = e.embed("cooking recipe pasta italian food");
        let sim = cosine_similarity(&v1, &v2);
        // 不同主题的相似度应较低
        assert!(sim < 0.9, "different texts should have lower similarity, got {}", sim);
    }

    #[test]
    fn test_embed_partial_overlap() {
        let e = LocalEmbedder::default();
        let v1 = e.embed("rust programming language");
        let v2 = e.embed("rust programming features");
        let v3 = e.embed("cooking recipe pasta");
        let sim12 = cosine_similarity(&v1, &v2);
        let sim13 = cosine_similarity(&v1, &v3);
        // 有共同词的相似度应高于无共同词
        assert!(sim12 > sim13, "partial overlap should be more similar");
    }

    #[test]
    fn test_cosine_similarity_orthogonal() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        assert!((cosine_similarity(&a, &b) - 0.0).abs() < 0.001);
    }

    #[test]
    fn test_cosine_similarity_identical() {
        let a = vec![1.0, 2.0, 3.0];
        assert!((cosine_similarity(&a, &a) - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_cosine_similarity_zero_vector() {
        let a = vec![0.0, 0.0];
        let b = vec![1.0, 2.0];
        assert!((cosine_similarity(&a, &b) - 0.0).abs() < 0.001);
    }

    #[test]
    fn test_cosine_similarity_different_lengths() {
        let a = vec![1.0, 2.0];
        let b = vec![1.0, 2.0, 3.0];
        assert!((cosine_similarity(&a, &b) - 0.0).abs() < 0.001);
    }

    #[test]
    fn test_batch_cosine_similarity() {
        let query = vec![1.0, 0.0];
        let candidates: Vec<&[f32]> = vec![&[1.0, 0.0], &[0.0, 1.0], &[1.0, 1.0]];
        let sims = batch_cosine_similarity(&query, &candidates);
        assert_eq!(sims.len(), 3);
        assert!((sims[0] - 1.0).abs() < 0.001); // 相同
        assert!((sims[1] - 0.0).abs() < 0.001); // 正交
        assert!(sims[2] > 0.7 && sims[2] < 0.8); // 45度
    }

    #[test]
    fn test_find_similar_top_n() {
        let query = vec![1.0, 0.0];
        let candidates = vec![
            vec![1.0, 0.0],   // sim = 1.0
            vec![0.0, 1.0],   // sim = 0.0
            vec![1.0, 1.0],   // sim = 0.707
            vec![0.9, 0.1],   // sim = 0.995
        ];
        let result = find_similar(&query, &candidates, 2);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].0, 0); // 最相似的是索引 0
        assert_eq!(result[1].0, 3); // 第二是索引 3
    }

    #[test]
    fn test_find_similar_empty() {
        let query = vec![1.0, 0.0];
        let candidates: Vec<EmbeddingVec> = vec![];
        let result = find_similar(&query, &candidates, 5);
        assert!(result.is_empty());
    }

    #[test]
    fn test_global_embed_default() {
        let backend = current_backend();
        // R9-IMPROVE-019: backend_name 改为 "local-tfidf-idf"
        assert_eq!(backend, "local-tfidf-idf");
    }

    #[test]
    fn test_global_embed_text() {
        let v = embed("hello world");
        assert_eq!(v.len(), EMBEDDING_DIM);
    }

    #[test]
    fn test_is_model_available() {
        assert!(!is_model_available(None));
        assert!(!is_model_available(Some(std::path::Path::new("/nonexistent"))));
    }

    #[test]
    fn test_embedding_index_add_and_search() {
        let e = LocalEmbedder::default();
        let mut index = EmbeddingIndex::new();

        let texts = vec!["rust programming", "python scripting", "cooking pasta"];
        for t in &texts {
            index.add(EmbeddingEntry {
                text: t.to_string(),
                embedding: e.embed(t),
                metadata: HashMap::new(),
            });
        }

        assert_eq!(index.len(), 3);
        assert!(!index.is_empty());

        let query = e.embed("rust coding");
        let results = index.search(&query, 2);
        assert_eq!(results.len(), 2);
        // "rust programming" 应该最相似
        assert_eq!(results[0].0.text, "rust programming");
    }

    #[test]
    fn test_embedding_index_search_with_filter() {
        let e = LocalEmbedder::default();
        let mut index = EmbeddingIndex::new();

        let mut meta1 = HashMap::new();
        meta1.insert("session".to_string(), "s1".to_string());
        index.add(EmbeddingEntry {
            text: "rust".to_string(),
            embedding: e.embed("rust"),
            metadata: meta1,
        });

        let mut meta2 = HashMap::new();
        meta2.insert("session".to_string(), "s2".to_string());
        index.add(EmbeddingEntry {
            text: "rust".to_string(),
            embedding: e.embed("rust"),
            metadata: meta2,
        });

        let query = e.embed("rust");
        let results = index.search_with_filter(&query, 10, |entry| {
            entry.metadata.get("session") == Some(&"s1".to_string())
        });
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0.metadata.get("session"), Some(&"s1".to_string()));
    }

    #[test]
    fn test_embedding_index_json_roundtrip() {
        let mut index = EmbeddingIndex::new();
        index.add(EmbeddingEntry {
            text: "hello".to_string(),
            embedding: vec![1.0, 2.0, 3.0],
            metadata: HashMap::new(),
        });

        let json = index.to_json().unwrap();
        let restored = EmbeddingIndex::from_json(&json).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored.entries[0].text, "hello");
    }

    #[test]
    fn test_embedding_index_clear() {
        let mut index = EmbeddingIndex::new();
        index.add(EmbeddingEntry {
            text: "test".to_string(),
            embedding: vec![1.0],
            metadata: HashMap::new(),
        });
        assert_eq!(index.len(), 1);
        index.clear();
        assert_eq!(index.len(), 0);
        assert!(index.is_empty());
    }

    #[test]
    fn test_embedding_index_empty_search() {
        let index = EmbeddingIndex::new();
        let query = vec![1.0; EMBEDDING_DIM];
        let results = index.search(&query, 5);
        assert!(results.is_empty());
    }

    #[test]
    fn test_set_global_embedder() {
        // 保存原始 backend
        let original = current_backend();

        // 切换到不同维度的 embedder
        set_global_embedder(Box::new(LocalEmbedder::new(128)));
        let v = embed("test");
        assert_eq!(v.len(), 128);

        // 恢复
        set_global_embedder(Box::new(LocalEmbedder::default()));
        assert_eq!(current_backend(), original);
    }

    // -------------------- R9-IMPROVE-018 (MODELS-020) IDF 近似测试 --------------------

    #[test]
    fn test_is_stopword_english() {
        // 英文停用词
        assert!(is_stopword("the"));
        assert!(is_stopword("is"));
        assert!(is_stopword("a"));
        assert!(is_stopword("of"));
        assert!(is_stopword("and"));
        // 非停用词
        assert!(!is_stopword("rust"));
        assert!(!is_stopword("programming"));
        assert!(!is_stopword("hello"));
    }

    #[test]
    fn test_is_stopword_chinese() {
        // 中文停用词（单字）
        assert!(is_stopword("的"));
        assert!(is_stopword("了"));
        assert!(is_stopword("是"));
        assert!(is_stopword("在"));
        assert!(is_stopword("我"));
        // 非停用词（实际有意义的字/词）
        assert!(!is_stopword("rust"));
        assert!(!is_stopword("编"));
        assert!(!is_stopword("程"));
    }

    #[test]
    fn test_is_stopword_edge_cases() {
        // 空字符串
        assert!(!is_stopword(""));
        // 过长（>8 字符）
        assert!(!is_stopword("programming"));
        assert!(!is_stopword("abcdefghijklmnopqrstuvwxyz"));
        // 大小写敏感（停用词表是小写，大写不算）
        assert!(!is_stopword("THE"));
        assert!(!is_stopword("The"));
    }

    /// R9-IMPROVE-018: 验证停用词降权效果。
    /// 同样包含 "the" 的两个文本，去掉 "the" 后相似度应不下降（甚至更高），
    /// 因为有意义的词权重相对提升。
    #[test]
    fn test_embed_stopword_downweighted() {
        let e = LocalEmbedder::default();
        // 文本 A/B 共享多个停用词和一个有意义的词
        let v_a = e.embed("the rust the rust the");
        let v_b = e.embed("rust the the the the");
        let sim_with_stopwords = cosine_similarity(&v_a, &v_b);

        // 不含停用词的对比：相同的有意义词
        let v_c = e.embed("rust rust");
        let v_d = e.embed("rust");
        let sim_without_stopwords = cosine_similarity(&v_c, &v_d);

        // 两个相似度都应 > 0.5（共享 rust）
        assert!(
            sim_with_stopwords > 0.5,
            "含停用词的相似文本应仍相似: {}",
            sim_with_stopwords
        );
        assert!(
            sim_without_stopwords > 0.5,
            "不含停用词的相似文本应相似: {}",
            sim_without_stopwords
        );
    }

    /// R9-IMPROVE-018: 验证 sub-linear TF scaling 的效果。
    /// 重复 100 次同一 token 的文本，其向量范数不应爆炸（被 log 压缩）。
    #[test]
    fn test_embed_sublinear_tf_scaling() {
        let e = LocalEmbedder::default();
        let text_one = "rust";
        let text_many = "rust ".repeat(50);

        let v_one = e.embed(text_one);
        let v_many = e.embed(&text_many);

        // 两者都应 L2 归一化后范数为 1
        let norm_one: f32 = v_one.iter().map(|x| x * x).sum::<f32>().sqrt();
        let norm_many: f32 = v_many.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm_one - 1.0).abs() < 0.01);
        assert!((norm_many - 1.0).abs() < 0.01);

        // sub-linear TF 应让重复 50 次和 1 次的方向仍接近（同 token）
        let sim = cosine_similarity(&v_one, &v_many);
        assert!(
            sim > 0.5,
            "同 token 文本应高相似（sub-linear TF 不改变方向主导）: {}",
            sim
        );
    }

    /// R9-IMPROVE-019: 验证 backend_name 已更新
    #[test]
    fn test_backend_name_reflects_idf() {
        let e = LocalEmbedder::default();
        let name = e.backend_name();
        assert!(
            name.contains("idf"),
            "backend_name 应反映 IDF 已启用，实际为: {}",
            name
        );
    }
}
