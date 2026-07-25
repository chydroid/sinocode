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
pub const EMBEDDING_DIM: usize = 256;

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
        let mut term_freq: HashMap<u64, u32> = HashMap::new();
        let mut total = 0u32;

        for token in &tokens {
            let h = hash_token(token);
            *term_freq.entry(h).or_insert(0) += 1;
            total += 1;
        }

        // R7-BUG-003 修复：符号位必须在累加时同步应用，而非事后逐 token 乘。
        // 原实现按原始 tokens（含重复）逐个乘 sign，导致最终符号取决于 token 出现
        // 次数的奇偶性而非哈希符号本身——例如 token 出现 3 次 sign=-1 时被乘 -1
        // 三次得负，出现 2 次得正，完全错误。多个 token 哈希到同一索引时更混乱。
        // 正确做法：在累加频率时同步乘 sign，保证每个哈希桶的符号仅由其哈希值决定。
        for (h, freq) in term_freq {
            let idx = (h % self.dim as u64) as usize;
            let sign = if h & 1 == 0 { 1.0 } else { -1.0 };
            vec[idx] += freq as f32 * sign;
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
        "local-tfidf-hash"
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
}

/// 使用全局 Embedder 嵌入文本
pub fn embed(text: &str) -> EmbeddingVec {
    let guard = lock_embedder();
    guard.embed(text)
}

/// 使用全局 Embedder 批量嵌入
pub fn embed_batch(texts: &[&str]) -> Vec<EmbeddingVec> {
    let guard = lock_embedder();
    guard.embed_batch(texts)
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

/// 分词（简单实现：按非字母数字字符分割，转小写）
fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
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
        // 中文会被当作一个 token（因为 is_alphanumeric 对中文返回 true）
        assert!(tokens.contains(&"world".to_string()));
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
        assert_eq!(e.backend_name(), "local-tfidf-hash");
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
        assert_eq!(backend, "local-tfidf-hash");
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
}
