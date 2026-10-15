// =============================================================================
// SinoCode Core - Prompt 缓存管理
// =============================================================================
// Prompt Caching 支持，用于缓存 Prompt 的前缀部分（系统消息 + 项目指令 + 规则），
// 避免重复发送不变的上下文，降低延迟和 Token 消耗。
//
// 设计要点：
// - Prompt 的前缀部分（系统消息 + 项目指令 + 规则）通常是固定的，可以缓存
// - 对话历史是动态的，不缓存
// - 缓存命中时，API 请求可以设置 cached_prefix_tokens 参数
// - 缓存存储在 ~/.sinocode/cache/prompt_cache.json
// - LRU 淘汰策略
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use sinocode_models::types::ChatMessage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tracing::{debug, info, warn};

// =============================================================================
// Cache 失效记录（借鉴 jcode `cache_invalidation`）
// =============================================================================
// 记录 prompt cache 失效的原因和来源，用于诊断 cache miss。
// 进程内全局 ring buffer，最近 N 条记录。

/// Cache 失效记录
#[derive(Debug, Clone)]
pub struct CacheInvalidationRecord {
    /// 失效来源（如 "config reload"、"prompt changed"、"manual clear"）
    pub source: String,
    /// 失效原因详情
    pub detail: String,
    /// 记录时间
    pub timestamp: DateTime<Utc>,
}

/// 全局 cache 失效记录 ring buffer（进程级，最近 32 条）
static INVALIDATION_LOG: Mutex<Vec<CacheInvalidationRecord>> = Mutex::new(Vec::new());
const MAX_INVALIDATION_RECORDS: usize = 32;

/// 记录一次 cache 失效（借鉴 jcode `cache_invalidation::record`）
pub fn record_cache_invalidation(source: &str, detail: &str) {
    let record = CacheInvalidationRecord {
        source: source.to_string(),
        detail: detail.to_string(),
        timestamp: Utc::now(),
    };
    if let Ok(mut log) = INVALIDATION_LOG.lock() {
        log.push(record);
        if log.len() > MAX_INVALIDATION_RECORDS {
            log.remove(0);
        }
    }
}

/// 查询指定时间之后的 cache 失效记录（借鉴 jcode `most_recent_since`）
pub fn cache_invalidation_since(since: DateTime<Utc>) -> Vec<CacheInvalidationRecord> {
    if let Ok(log) = INVALIDATION_LOG.lock() {
        log.iter()
            .filter(|r| r.timestamp > since)
            .cloned()
            .collect()
    } else {
        Vec::new()
    }
}

/// 获取最近的 cache 失效记录
pub fn recent_cache_invalidations(count: usize) -> Vec<CacheInvalidationRecord> {
    if let Ok(log) = INVALIDATION_LOG.lock() {
        log.iter().rev().take(count).cloned().collect()
    } else {
        Vec::new()
    }
}

// =============================================================================
// 全局命中率统计（借鉴 jcode `cache_metrics`）
// =============================================================================
// 进程级原子计数器，跟踪所有 PromptCache 实例的 hit/miss 总数。
// 借鉴 jcode 的设计：即使 PromptCache 被重建（如配置热重载），
// 全局计数器仍保留，便于诊断长期缓存效果。

/// 全局命中次数
static GLOBAL_HIT_COUNT: AtomicU64 = AtomicU64::new(0);
/// 全局未命中次数
static GLOBAL_MISS_COUNT: AtomicU64 = AtomicU64::new(0);

/// 记录一次缓存命中
pub fn record_cache_hit() {
    GLOBAL_HIT_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// 记录一次缓存未命中
pub fn record_cache_miss() {
    GLOBAL_MISS_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// 获取全局缓存命中率统计
///
/// 返回 (hit_count, miss_count, hit_rate)。
/// hit_rate = hit_count / (hit_count + miss_count)，无数据时返回 0.0。
pub fn cache_hit_rate_stats() -> (u64, u64, f64) {
    let hit = GLOBAL_HIT_COUNT.load(Ordering::Relaxed);
    let miss = GLOBAL_MISS_COUNT.load(Ordering::Relaxed);
    let total = hit + miss;
    let rate = if total == 0 {
        0.0
    } else {
        hit as f64 / total as f64
    };
    (hit, miss, rate)
}

/// 重置全局缓存命中率统计（仅用于测试）
#[cfg(test)]
pub fn reset_cache_hit_rate_stats() {
    GLOBAL_HIT_COUNT.store(0, Ordering::Relaxed);
    GLOBAL_MISS_COUNT.store(0, Ordering::Relaxed);
}

// =============================================================================
// 缓存条目
// =============================================================================

/// Prompt 缓存条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    /// 缓存内容的哈希
    pub content_hash: String,
    /// 缓存的 Prompt 前缀（可缓存部分）
    pub prefix_messages: Vec<ChatMessage>,
    /// 缓存创建时间
    pub created_at: DateTime<Utc>,
    /// 最后使用时间
    pub last_used: DateTime<Utc>,
    /// 使用次数
    pub use_count: usize,
    /// 估算的 Token 数
    pub token_count: usize,
}

// =============================================================================
// Prompt 缓存管理器
// =============================================================================

/// Prompt 缓存管理器
///
/// 负责缓存 Prompt 的前缀部分，避免重复传输不变的上下文。
/// 使用 SHA-256 哈希计算缓存键，LRU 策略淘汰过期条目。
pub struct PromptCache {
    /// 缓存条目（key 为 content_hash）
    entries: HashMap<String, CacheEntry>,
    /// 最大缓存条目数
    max_entries: usize,
    /// 缓存目录
    cache_dir: PathBuf,
}

impl PromptCache {
    /// 创建新的 Prompt 缓存管理器
    ///
    /// # 参数
    /// - `cache_dir`: 缓存文件存储目录
    /// - `max_entries`: 最大缓存条目数
    pub fn new(cache_dir: PathBuf, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
            cache_dir,
        }
    }

    /// 使用默认路径创建缓存管理器
    ///
    /// 默认缓存路径: ~/.sinocode/cache/
    pub fn with_default_dir(max_entries: usize) -> Self {
        let cache_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".sinocode")
            .join("cache");
        Self::new(cache_dir, max_entries)
    }

    /// 查找缓存
    ///
    /// 检查前缀消息是否匹配已缓存的条目。
    /// 如果命中，更新最后使用时间和使用次数。
    pub fn lookup(&mut self, messages: &[ChatMessage]) -> Option<&CacheEntry> {
        let prefix = Self::extract_cacheable_prefix(messages);
        let hash = Self::compute_hash(&prefix);

        if let Some(entry) = self.entries.get_mut(&hash) {
            entry.last_used = Utc::now();
            entry.use_count += 1;
            // R14-DEEP-018: 记录全局命中率统计
            record_cache_hit();
            debug!(
                "缓存命中: hash={}, 使用次数={}",
                &hash[..8],
                entry.use_count
            );
            // 由于借用限制，需要重新获取不可变引用
            self.entries.get(&hash)
        } else {
            // R14-DEEP-018: 记录全局命中率统计
            record_cache_miss();
            debug!("缓存未命中: hash={}", &hash[..8]);
            None
        }
    }

    /// 插入缓存
    ///
    /// 将 Prompt 的前缀部分（系统消息 + 项目指令）缓存。
    /// 如果缓存已满，先执行淘汰。
    pub fn insert(&mut self, messages: &[ChatMessage]) -> CacheEntry {
        let prefix = Self::extract_cacheable_prefix(messages);
        let hash = Self::compute_hash(&prefix);
        let token_count = Self::estimate_tokens(&prefix);

        // 如果已存在，更新使用信息
        if let Some(existing) = self.entries.get_mut(&hash) {
            existing.last_used = Utc::now();
            existing.use_count += 1;
            return existing.clone();
        }

        // 缓存已满，执行淘汰
        if self.entries.len() >= self.max_entries {
            self.evict();
        }

        let entry = CacheEntry {
            content_hash: hash.clone(),
            prefix_messages: prefix,
            created_at: Utc::now(),
            last_used: Utc::now(),
            use_count: 1,
            token_count,
        };

        info!(
            "插入缓存: hash={}, token数={}",
            &hash[..8],
            entry.token_count
        );
        self.entries.insert(hash, entry.clone());
        entry
    }

    /// 计算消息内容的 SHA-256 哈希
    ///
    /// 将消息的 role + content 拼接后计算哈希
    fn compute_hash(messages: &[ChatMessage]) -> String {
        let mut hasher = Sha256::new();
        for msg in messages {
            hasher.update(msg.role.as_bytes());
            hasher.update(msg.content.as_bytes());
            // 包含 name 字段（如果有）
            if let Some(name) = &msg.name {
                hasher.update(name.as_bytes());
            }
        }
        let result = hasher.finalize();
        format!("{:x}", result)
    }

    /// 提取可缓存的前缀消息
    ///
    /// 只缓存系统消息和 developer 消息（通常是固定的上下文），
    /// 不缓存对话历史（动态变化）。
    fn extract_cacheable_prefix(messages: &[ChatMessage]) -> Vec<ChatMessage> {
        let mut prefix = Vec::new();
        for msg in messages {
            match msg.role.as_str() {
                "system" | "developer" => {
                    prefix.push(msg.clone());
                }
                // 遇到第一条非系统/非 developer 消息，停止提取
                _ => break,
            }
        }
        prefix
    }

    /// 估算消息列表的 Token 数
    ///
    /// R10-DEEP-021: 改用 `TokenCounter::count_tokens` 精确计数（BPE 模拟）。
    /// 原实现 `chars / 4` 在中文/代码场景下严重低估（中文每字符约 1.5 token，
    /// 而非 0.25），导致 prompt_cache 的 token_count 字段不准确，影响 LRU
    /// 淘汰决策。现在统一使用项目唯一的精确 token 计数实现。
    fn estimate_tokens(messages: &[ChatMessage]) -> usize {
        use crate::token_counter::TokenCounter;
        let mut total = 0usize;
        for msg in messages {
            // 每条消息约 4 token 固定开销（role + 格式标记）+ 内容 token
            total += 4
                + TokenCounter::count_tokens(&msg.role)
                + TokenCounter::count_tokens(&msg.content);
        }
        total
    }

    /// 清理过期缓存（LRU 淘汰）
    ///
    /// 淘汰最近最少使用的条目，每次淘汰 max_entries 的 25%
    pub fn evict(&mut self) {
        if self.entries.is_empty() {
            return;
        }

        // 按最后使用时间排序，淘汰最旧的
        let mut entries_by_time: Vec<_> = self
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.last_used))
            .collect();
        entries_by_time.sort_by_key(|(_, t)| *t);

        // 淘汰 25% 最旧的条目（至少淘汰 1 个）
        let evict_count = (self.max_entries / 4).max(1);
        let to_evict: Vec<_> = entries_by_time
            .into_iter()
            .take(evict_count)
            .map(|(k, _)| k)
            .collect();

        for key in &to_evict {
            if let Some(removed) = self.entries.remove(key) {
                debug!(
                    "淘汰缓存: hash={}, 使用次数={}",
                    &key[..8],
                    removed.use_count
                );
            }
        }

        // 借鉴 jcode `cache_invalidation::record`：记录 LRU 淘汰事件
        record_cache_invalidation(
            "lru_evict",
            &format!(
                "LRU 淘汰 {} 个条目（容量上限 {}）",
                to_evict.len(),
                self.max_entries
            ),
        );

        info!("LRU 淘汰: 移除了 {} 个条目", to_evict.len());
    }

    /// 保存缓存到磁盘
    ///
    /// 将所有缓存条目序列化为 JSON 并写入文件
    pub async fn save(&self) -> CoreResult<()> {
        // 确保目录存在
        tokio::fs::create_dir_all(&self.cache_dir)
            .await
            .map_err(|e| CoreError::ContextError(format!("创建缓存目录失败: {}", e)))?;

        let cache_file = self.cache_dir.join("prompt_cache.json");
        let data =
            serde_json::to_string_pretty(&self.entries).map_err(CoreError::SerializationError)?;

        tokio::fs::write(&cache_file, data)
            .await
            .map_err(|e| CoreError::ContextError(format!("写入缓存文件失败: {}", e)))?;

        // 借鉴 jcode `cache_invalidation::record`：记录保存事件
        record_cache_invalidation(
            "save",
            &format!("保存 {} 个缓存条目到磁盘", self.entries.len()),
        );

        debug!("保存缓存到: {:?}", cache_file);
        Ok(())
    }

    /// 从磁盘加载缓存
    ///
    /// 读取缓存文件并反序列化为缓存条目
    pub async fn load(&mut self) -> CoreResult<()> {
        let cache_file = self.cache_dir.join("prompt_cache.json");

        if !cache_file.exists() {
            debug!("缓存文件不存在，跳过加载");
            return Ok(());
        }

        let data = tokio::fs::read_to_string(&cache_file)
            .await
            .map_err(|e| CoreError::ContextError(format!("读取缓存文件失败: {}", e)))?;

        let entries: HashMap<String, CacheEntry> = serde_json::from_str(&data).map_err(|e| {
            warn!("缓存文件格式错误，将忽略: {}", e);
            CoreError::SerializationError(e)
        })?;

        self.entries = entries;
        info!("加载缓存: {} 个条目", self.entries.len());

        // 借鉴 jcode `cache_invalidation::record`：记录加载事件
        // 加载是冷启动重建缓存，相当于让之前的内存失效记录"过期"
        record_cache_invalidation(
            "load",
            &format!("从磁盘加载 {} 个缓存条目（冷启动重建）", self.entries.len()),
        );

        Ok(())
    }

    /// 获取当前缓存条目数
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 缓存是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 清空所有缓存
    pub fn clear(&mut self) {
        let count = self.entries.len();
        self.entries.clear();

        // 借鉴 jcode `cache_invalidation::record`：记录清空事件
        if count > 0 {
            record_cache_invalidation("manual_clear", &format!("手动清空 {} 个缓存条目", count));
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::ChatMessage;

    #[test]
    fn test_compute_hash_deterministic() {
        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("用户消息"),
        ];
        let hash1 = PromptCache::compute_hash(&messages);
        let hash2 = PromptCache::compute_hash(&messages);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_compute_hash_different_for_different_content() {
        let messages1 = vec![ChatMessage::system("系统指令A")];
        let messages2 = vec![ChatMessage::system("系统指令B")];
        let hash1 = PromptCache::compute_hash(&messages1);
        let hash2 = PromptCache::compute_hash(&messages2);
        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_extract_cacheable_prefix() {
        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::system("第二条系统指令"),
            ChatMessage::user("用户消息"),
            ChatMessage::assistant("助手回复"),
        ];
        let prefix = PromptCache::extract_cacheable_prefix(&messages);
        assert_eq!(prefix.len(), 2);
        assert_eq!(prefix[0].role, "system");
        assert_eq!(prefix[1].role, "system");
    }

    #[test]
    fn test_extract_cacheable_prefix_no_system() {
        let messages = vec![
            ChatMessage::user("用户消息"),
            ChatMessage::assistant("助手回复"),
        ];
        let prefix = PromptCache::extract_cacheable_prefix(&messages);
        assert!(prefix.is_empty());
    }

    #[test]
    fn test_insert_and_lookup() {
        let mut cache = PromptCache::new(PathBuf::from("/tmp/test_cache"), 100);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("用户消息"),
        ];

        // 插入缓存
        let entry = cache.insert(&messages);
        assert!(!entry.content_hash.is_empty());
        assert_eq!(entry.use_count, 1);

        // 查找缓存
        let found = cache.lookup(&messages);
        assert!(found.is_some());
        assert_eq!(found.unwrap().use_count, 2); // 插入+查找 = 2次
    }

    #[test]
    fn test_lookup_miss() {
        let mut cache = PromptCache::new(PathBuf::from("/tmp/test_cache"), 100);

        let messages1 = vec![ChatMessage::system("系统指令A")];
        let messages2 = vec![ChatMessage::system("系统指令B")];

        cache.insert(&messages1);
        let found = cache.lookup(&messages2);
        assert!(found.is_none());
    }

    #[test]
    fn test_evict() {
        let mut cache = PromptCache::new(PathBuf::from("/tmp/test_cache"), 4);

        // 插入 4 个条目填满缓存
        for i in 0..4 {
            let messages = vec![ChatMessage::system(format!("系统指令 {}", i))];
            cache.insert(&messages);
        }
        assert_eq!(cache.len(), 4);

        // 插入第 5 个，触发淘汰
        let messages = vec![ChatMessage::system("系统指令 4")];
        cache.insert(&messages);

        // 淘汰后应该少于 5 个
        assert!(cache.len() <= 4);
    }

    #[test]
    fn test_estimate_tokens() {
        let messages = vec![
            ChatMessage::system("这是一个系统指令"),
            ChatMessage::user("用户消息"),
        ];
        let tokens = PromptCache::estimate_tokens(&messages);
        assert!(tokens > 0);
    }

    #[test]
    fn test_clear() {
        let mut cache = PromptCache::new(PathBuf::from("/tmp/test_cache"), 100);
        let messages = vec![ChatMessage::system("系统指令")];
        cache.insert(&messages);
        assert!(!cache.is_empty());

        cache.clear();
        assert!(cache.is_empty());
    }

    #[tokio::test]
    async fn test_save_and_load() {
        let temp_dir = tempfile::tempdir().unwrap();
        let cache_path = temp_dir.path().to_path_buf();

        // 创建并写入缓存
        {
            let mut cache = PromptCache::new(cache_path.clone(), 100);
            let messages = vec![ChatMessage::system("测试系统指令")];
            cache.insert(&messages);
            cache.save().await.unwrap();
        }

        // 重新加载
        {
            let mut cache = PromptCache::new(cache_path, 100);
            cache.load().await.unwrap();
            assert_eq!(cache.len(), 1);

            // 验证可以查找到
            let messages = vec![ChatMessage::system("测试系统指令")];
            let found = cache.lookup(&messages);
            assert!(found.is_some());
        }
    }

    #[test]
    fn test_insert_same_content_updates_count() {
        let mut cache = PromptCache::new(PathBuf::from("/tmp/test_cache"), 100);
        let messages = vec![ChatMessage::system("系统指令")];

        let entry1 = cache.insert(&messages);
        assert_eq!(entry1.use_count, 1);

        let entry2 = cache.insert(&messages);
        assert_eq!(entry2.use_count, 2);

        // 只有一个条目
        assert_eq!(cache.len(), 1);
    }
}
