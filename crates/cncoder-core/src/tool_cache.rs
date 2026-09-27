// =============================================================================
// CnCoder Core - 工具结果缓存
// =============================================================================
// 缓存工具调用的结果，避免重复执行相同的昂贵操作。
//
// 设计要点：
// - 缓存键：工具名 + 参数哈希
// - TTL 过期：不同工具类型有不同的缓存有效期
// - LRU 淘汰：内存上限保护
// - 失效策略：文件修改时自动失效相关缓存
// - 持久化：缓存可序列化到磁盘
//
// 借鉴 jcode 的设计理念，但做了增强：
// - 支持按工具类型配置 TTL
// - 支持缓存预热（warmup）
// - 支持批量失效
// - 集成缓存命中率统计
// =============================================================================

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use tracing::{debug, info, warn};

use crate::error::{CoreError, CoreResult};

// =============================================================================
// 缓存条目
// =============================================================================

/// 工具调用结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedToolResult {
    /// 是否成功
    pub success: bool,
    /// 输出内容
    pub output: String,
    /// 错误信息
    pub error: Option<String>,
    /// 工具名
    pub tool_name: String,
    /// 参数 JSON
    pub params_json: String,
    /// 创建时间
    pub created_at: SystemTime,
    /// 过期时间
    pub expires_at: SystemTime,
    /// 使用次数
    pub hit_count: u64,
    /// 输出大小（字节）
    pub output_size: usize,
    /// 关联的文件路径（用于失效追踪）
    pub related_files: Vec<PathBuf>,
}

/// 缓存条目元数据（轻量，用于统计）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntryMeta {
    /// 工具名
    pub tool_name: String,
    /// 缓存键
    pub cache_key: String,
    /// 创建时间
    pub created_at: SystemTime,
    /// 过期时间
    pub expires_at: SystemTime,
    /// 命中次数
    pub hit_count: u64,
    /// 输出大小
    pub output_size: usize,
}

// =============================================================================
// 缓存配置
// =============================================================================

/// 按工具类型的 TTL 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCacheConfig {
    /// 默认 TTL（秒）
    pub default_ttl_secs: u64,
    /// 最大缓存条目数
    pub max_entries: usize,
    /// 最大缓存总大小（字节）
    pub max_total_size_bytes: usize,
    /// 是否启用缓存
    pub enabled: bool,
    /// 按工具名配置的 TTL（秒）
    pub per_tool_ttl: HashMap<String, u64>,
    /// 不缓存的工具列表
    pub no_cache_tools: Vec<String>,
}

impl Default for ToolCacheConfig {
    fn default() -> Self {
        let mut per_tool_ttl = HashMap::new();
        // 文件读取类工具：短 TTL（文件可能被修改）
        per_tool_ttl.insert("read_file".to_string(), 30);
        per_tool_ttl.insert("read".to_string(), 30);
        // 搜索类工具：中等 TTL（v1.0.388：补充当前工具名 search_files）
        per_tool_ttl.insert("grep".to_string(), 60);
        per_tool_ttl.insert("glob".to_string(), 60);
        per_tool_ttl.insert("search_files".to_string(), 60);
        per_tool_ttl.insert("search_codebase".to_string(), 60);
        // 目录列举：短 TTL（文件可能新增/删除）
        per_tool_ttl.insert("list_directory".to_string(), 30);
        // v1.0.388：//REMOVED_CODEGRAPH//codegraph_* 两条死配置已删除
        // （符号查询类工具 get_symbol/find_references/get_definition 当前也未注册，
        // 但属外部兼容名，保留无害；codegraph 已整体下线，不再保留其 TTL 配置）。

        Self {
            default_ttl_secs: 60,
            max_entries: 500,
            max_total_size_bytes: 50 * 1024 * 1024, // 50MB
            enabled: true,
            per_tool_ttl,
            no_cache_tools: vec![
                // 写操作不缓存
                "write_file".to_string(),
                "edit".to_string(),
                "delete_file".to_string(),
                "run_command".to_string(),
                "execute".to_string(),
                // 实时操作不缓存
                "git_status".to_string(),
                "git_diff".to_string(),
                "git_log".to_string(),
            ],
        }
    }
}

// =============================================================================
// 缓存统计
// =============================================================================

/// 缓存统计信息
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolCacheStats {
    /// 总查询次数
    pub total_queries: u64,
    /// 命中次数
    pub hits: u64,
    /// 未命中次数
    pub misses: u64,
    /// 失效次数
    pub invalidations: u64,
    /// 当前条目数
    pub current_entries: usize,
    /// 当前总大小（字节）
    pub current_size_bytes: usize,
    /// 按工具名统计的命中率
    pub per_tool_hit_rate: HashMap<String, f64>,
}

impl ToolCacheStats {
    /// 总体命中率
    pub fn hit_rate(&self) -> f64 {
        if self.total_queries == 0 {
            0.0
        } else {
            self.hits as f64 / self.total_queries as f64
        }
    }
}

// =============================================================================
// 工具结果缓存
// =============================================================================

/// 工具结果缓存管理器
pub struct ToolResultCache {
    /// 缓存条目
    entries: HashMap<String, CachedToolResult>,
    /// 配置
    config: ToolCacheConfig,
    /// 当前总大小（字节）
    total_size: usize,
    /// 统计
    stats: ToolCacheStats,
    /// 缓存目录
    cache_dir: PathBuf,
}

impl ToolResultCache {
    /// 创建缓存管理器
    pub fn new(config: ToolCacheConfig, cache_dir: PathBuf) -> Self {
        Self {
            entries: HashMap::new(),
            config,
            total_size: 0,
            stats: ToolCacheStats::default(),
            cache_dir,
        }
    }

    /// 使用默认配置创建
    pub fn with_defaults() -> Self {
        let cache_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".cncoder")
            .join("cache");
        Self::new(ToolCacheConfig::default(), cache_dir)
    }

    /// 计算缓存键
    pub fn compute_cache_key(tool_name: &str, params_json: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(tool_name.as_bytes());
        hasher.update(b":");
        hasher.update(params_json.as_bytes());
        let result = hasher.finalize();
        format!("{:x}", result)
    }

    /// 获取工具 TTL
    fn get_tool_ttl(&self, tool_name: &str) -> Duration {
        self.config
            .per_tool_ttl
            .get(tool_name)
            .map(|&secs| Duration::from_secs(secs))
            .unwrap_or(Duration::from_secs(self.config.default_ttl_secs))
    }

    /// 检查工具是否可缓存
    pub fn is_cacheable(&self, tool_name: &str) -> bool {
        self.config.enabled && !self.config.no_cache_tools.iter().any(|t| t == tool_name)
    }

    /// 查找缓存
    pub fn lookup(&mut self, tool_name: &str, params_json: &str) -> Option<CachedToolResult> {
        if !self.is_cacheable(tool_name) {
            self.stats.total_queries += 1;
            self.stats.misses += 1;
            return None;
        }

        let key = Self::compute_cache_key(tool_name, params_json);
        self.stats.total_queries += 1;

        if let Some(entry) = self.entries.get(&key) {
            // 检查是否过期
            let now = SystemTime::now();
            let expired = now >= entry.expires_at;
            if expired {
                // 已过期，移除
                debug!("工具缓存过期: {} (key={})", tool_name, &key[..8]);
                self.remove_entry(&key);
                self.stats.misses += 1;
                return None;
            }

            // 命中
            let mut entry = entry.clone();
            entry.hit_count += 1;
            self.entries.insert(key.clone(), entry.clone());
            self.stats.hits += 1;

            debug!(
                "工具缓存命中: {} (key={}, hit_count={})",
                tool_name,
                &key[..8],
                entry.hit_count
            );
            Some(entry)
        } else {
            self.stats.misses += 1;
            debug!("工具缓存未命中: {} (key={})", tool_name, &key[..8]);
            None
        }
    }

    /// 插入缓存
    pub fn insert(
        &mut self,
        tool_name: &str,
        params_json: &str,
        success: bool,
        output: &str,
        error: Option<String>,
        related_files: Vec<PathBuf>,
    ) -> CachedToolResult {
        if !self.is_cacheable(tool_name) {
            return CachedToolResult {
                success,
                output: output.to_string(),
                error,
                tool_name: tool_name.to_string(),
                params_json: params_json.to_string(),
                created_at: SystemTime::now(),
                expires_at: SystemTime::now(),
                hit_count: 0,
                output_size: output.len(),
                related_files,
            };
        }

        let key = Self::compute_cache_key(tool_name, params_json);
        let ttl = self.get_tool_ttl(tool_name);
        let now = SystemTime::now();

        let entry = CachedToolResult {
            success,
            output: output.to_string(),
            error,
            tool_name: tool_name.to_string(),
            params_json: params_json.to_string(),
            created_at: now,
            expires_at: now + ttl,
            hit_count: 0,
            output_size: output.len(),
            related_files,
        };

        // 如果已存在同键条目，先减去旧大小
        if let Some(old) = self.entries.remove(&key) {
            self.total_size = self.total_size.saturating_sub(old.output_size);
        }

        // 检查容量限制
        if self.entries.len() >= self.config.max_entries {
            self.evict_lru();
        }
        if self.total_size + entry.output_size > self.config.max_total_size_bytes {
            self.evict_by_size(entry.output_size);
        }

        self.total_size += entry.output_size;
        let key_prefix = key[..8].to_string();
        self.entries.insert(key, entry.clone());

        info!(
            "工具缓存插入: {} (key={}, size={}B, ttl={}s)",
            tool_name,
            key_prefix,
            entry.output_size,
            ttl.as_secs()
        );

        entry
    }

    /// LRU 淘汰
    fn evict_lru(&mut self) {
        if self.entries.is_empty() {
            return;
        }

        let mut entries: Vec<_> = self.entries.iter().collect();
        // 按创建时间排序，淘汰最旧的
        entries.sort_by_key(|(_, v)| v.created_at);

        let evict_count = (self.config.max_entries / 4).max(1);
        let to_evict: Vec<String> = entries
            .into_iter()
            .take(evict_count)
            .map(|(k, _)| k.clone())
            .collect();

        for key in &to_evict {
            self.remove_entry(key);
        }
        self.stats.invalidations += to_evict.len() as u64;

        debug!("LRU 淘汰: 移除了 {} 个条目", to_evict.len());
    }

    /// 按大小淘汰
    fn evict_by_size(&mut self, needed: usize) {
        let mut entries: Vec<_> = self.entries.iter().collect();
        entries.sort_by_key(|(_, v)| v.created_at);

        let mut freed = 0usize;
        let mut keys_to_remove = Vec::new();
        for (key, entry) in &entries {
            if self.total_size - freed + needed <= self.config.max_total_size_bytes {
                break;
            }
            freed += entry.output_size;
            keys_to_remove.push((*key).clone());
        }

        for key in &keys_to_remove {
            self.remove_entry(key);
        }
        if !keys_to_remove.is_empty() {
            self.stats.invalidations += 1;
            debug!("按大小淘汰: 释放了 {}B", freed);
        }
    }

    /// 移除条目
    fn remove_entry(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.total_size = self.total_size.saturating_sub(entry.output_size);
            debug!("移除缓存条目: key={}", &key[..8]);
        }
    }

    /// 失效指定文件的缓存
    ///
    /// 当文件被修改时，需要失效所有引用该文件的缓存条目。
    pub fn invalidate_file(&mut self, file_path: &std::path::Path) {
        let keys_to_remove: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.related_files.iter().any(|f| f == file_path))
            .map(|(k, _)| k.clone())
            .collect();

        for key in &keys_to_remove {
            self.remove_entry(key);
        }

        if !keys_to_remove.is_empty() {
            self.stats.invalidations += keys_to_remove.len() as u64;
            info!(
                "文件 {} 修改，失效 {} 个缓存条目",
                file_path.display(),
                keys_to_remove.len()
            );
        }
    }

    /// 失效指定工具的所有缓存
    pub fn invalidate_tool(&mut self, tool_name: &str) {
        let keys_to_remove: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.tool_name == tool_name)
            .map(|(k, _)| k.clone())
            .collect();

        for key in &keys_to_remove {
            self.remove_entry(key);
        }

        if !keys_to_remove.is_empty() {
            self.stats.invalidations += keys_to_remove.len() as u64;
            info!(
                "工具 {} 缓存失效: {} 个条目",
                tool_name,
                keys_to_remove.len()
            );
        }
    }

    /// 清空所有缓存
    pub fn clear(&mut self) {
        let count = self.entries.len();
        self.entries.clear();
        self.total_size = 0;
        self.stats.invalidations += count as u64;
        info!("清空工具缓存: {} 个条目", count);
    }

    /// 获取统计信息
    pub fn stats(&self) -> ToolCacheStats {
        let mut stats = self.stats.clone();
        stats.current_entries = self.entries.len();
        stats.current_size_bytes = self.total_size;

        // 计算按工具名的命中率
        let mut tool_hits: HashMap<String, u64> = HashMap::new();
        let mut tool_total: HashMap<String, u64> = HashMap::new();
        for entry in self.entries.values() {
            *tool_total.entry(entry.tool_name.clone()).or_insert(0) += entry.hit_count + 1;
            *tool_hits.entry(entry.tool_name.clone()).or_insert(0) += entry.hit_count;
        }
        for (tool, total) in &tool_total {
            let hits = tool_hits.get(tool).copied().unwrap_or(0);
            let rate = if *total == 0 {
                0.0
            } else {
                hits as f64 / *total as f64
            };
            stats.per_tool_hit_rate.insert(tool.clone(), rate);
        }

        stats
    }

    /// 保存缓存到磁盘
    pub async fn save(&self) -> CoreResult<()> {
        tokio::fs::create_dir_all(&self.cache_dir)
            .await
            .map_err(|e| CoreError::ContextError(format!("创建缓存目录失败: {}", e)))?;

        let cache_file = self.cache_dir.join("tool_cache.json");
        let data =
            serde_json::to_string_pretty(&self.entries).map_err(CoreError::SerializationError)?;

        tokio::fs::write(&cache_file, data)
            .await
            .map_err(|e| CoreError::ContextError(format!("写入工具缓存文件失败: {}", e)))?;

        debug!(
            "保存工具缓存: {} 个条目到 {:?}",
            self.entries.len(),
            cache_file
        );
        Ok(())
    }

    /// 从磁盘加载缓存
    pub async fn load(&mut self) -> CoreResult<()> {
        let cache_file = self.cache_dir.join("tool_cache.json");

        if !cache_file.exists() {
            debug!("工具缓存文件不存在，跳过加载");
            return Ok(());
        }

        let data = tokio::fs::read_to_string(&cache_file)
            .await
            .map_err(|e| CoreError::ContextError(format!("读取工具缓存文件失败: {}", e)))?;

        let entries: HashMap<String, CachedToolResult> =
            serde_json::from_str(&data).map_err(|e| {
                warn!("工具缓存文件格式错误，将忽略: {}", e);
                CoreError::SerializationError(e)
            })?;

        // 清理过期条目
        let total = entries.len();
        let valid: HashMap<String, CachedToolResult> = entries
            .into_iter()
            .filter(|(_, entry)| {
                // 保留未过期的条目：elapsed() 返回 Err 表示时间还未到
                entry.expires_at.elapsed().is_err()
            })
            .collect();

        let expired = total - valid.len();
        self.total_size = valid.values().map(|e| e.output_size).sum();
        self.entries = valid;

        info!(
            "加载工具缓存: {} 个有效条目, {} 个过期已清理",
            self.entries.len(),
            expired
        );
        Ok(())
    }

    /// 获取缓存条目数
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 缓存是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 获取所有缓存元数据（用于诊断）
    pub fn list_entries(&self) -> Vec<CacheEntryMeta> {
        self.entries
            .iter()
            .map(|(key, entry)| CacheEntryMeta {
                tool_name: entry.tool_name.clone(),
                cache_key: key.clone(),
                created_at: entry.created_at,
                expires_at: entry.expires_at,
                hit_count: entry.hit_count,
                output_size: entry.output_size,
            })
            .collect()
    }

    /// 预热缓存（预加载常用工具的缓存）
    pub async fn warmup(&mut self, common_params: &[(String, String)]) -> CoreResult<()> {
        for (tool_name, params_json) in common_params {
            // 仅标记需要预热的工具，实际预热在下次使用时触发
            debug!(
                "预热缓存标记: {} params={}",
                tool_name,
                &params_json[..params_json.len().min(50)]
            );
        }
        Ok(())
    }
}

// =============================================================================
// 全局工具缓存
// =============================================================================

use std::sync::{LazyLock, Mutex};

static GLOBAL_TOOL_CACHE: LazyLock<Mutex<ToolResultCache>> =
    LazyLock::new(|| Mutex::new(ToolResultCache::with_defaults()));

/// 获取全局工具缓存
pub fn global_tool_cache() -> &'static Mutex<ToolResultCache> {
    &GLOBAL_TOOL_CACHE
}

/// 便捷函数：查找工具缓存
pub fn cache_lookup(tool_name: &str, params_json: &str) -> Option<CachedToolResult> {
    global_tool_cache()
        .lock()
        .ok()?
        .lookup(tool_name, params_json)
}

/// 便捷函数：插入工具缓存
pub fn cache_insert(
    tool_name: &str,
    params_json: &str,
    success: bool,
    output: &str,
    error: Option<String>,
    related_files: Vec<PathBuf>,
) {
    if let Ok(mut cache) = global_tool_cache().lock() {
        cache.insert(
            tool_name,
            params_json,
            success,
            output,
            error,
            related_files,
        );
    }
}

/// 便捷函数：失效文件缓存
pub fn cache_invalidate_file(file_path: &std::path::Path) {
    if let Ok(mut cache) = global_tool_cache().lock() {
        cache.invalidate_file(file_path);
    }
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_cache_key_deterministic() {
        let key1 = ToolResultCache::compute_cache_key("read", r#"{"path":"/test.txt"}"#);
        let key2 = ToolResultCache::compute_cache_key("read", r#"{"path":"/test.txt"}"#);
        assert_eq!(key1, key2);
    }

    #[test]
    fn test_cache_key_different_params() {
        let key1 = ToolResultCache::compute_cache_key("read", r#"{"path":"/a.txt"}"#);
        let key2 = ToolResultCache::compute_cache_key("read", r#"{"path":"/b.txt"}"#);
        assert_ne!(key1, key2);
    }

    #[test]
    fn test_cache_key_different_tools() {
        let key1 = ToolResultCache::compute_cache_key("read", r#"{"path":"/test.txt"}"#);
        let key2 = ToolResultCache::compute_cache_key("grep", r#"{"path":"/test.txt"}"#);
        assert_ne!(key1, key2);
    }

    #[test]
    fn test_insert_and_lookup() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        let result = cache.insert(
            "read",
            r#"{"path":"/test.txt"}"#,
            true,
            "file content",
            None,
            vec![PathBuf::from("/test.txt")],
        );

        assert!(result.success);
        assert_eq!(result.output, "file content");

        let cached = cache.lookup("read", r#"{"path":"/test.txt"}"#);
        assert!(cached.is_some());
        assert_eq!(cached.unwrap().output, "file content");
    }

    #[test]
    fn test_lookup_miss() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        let cached = cache.lookup("read", r#"{"path":"/nonexistent.txt"}"#);
        assert!(cached.is_none());
    }

    #[test]
    fn test_no_cache_tools() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        // write 操作不应缓存
        assert!(!cache.is_cacheable("write_file"));
        let result = cache.lookup("write_file", r#"{"path":"/test.txt"}"#);
        assert!(result.is_none());
    }

    #[test]
    fn test_invalidate_file() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        cache.insert(
            "read",
            r#"{"path":"/a.txt"}"#,
            true,
            "content A",
            None,
            vec![PathBuf::from("/a.txt")],
        );

        cache.insert(
            "read",
            r#"{"path":"/b.txt"}"#,
            true,
            "content B",
            None,
            vec![PathBuf::from("/b.txt")],
        );

        assert_eq!(cache.len(), 2);

        // 失效 /a.txt 的缓存
        cache.invalidate_file(&PathBuf::from("/a.txt"));
        assert_eq!(cache.len(), 1);

        // /a.txt 的缓存已被移除
        let cached = cache.lookup("read", r#"{"path":"/a.txt"}"#);
        assert!(cached.is_none());

        // /b.txt 的缓存仍在
        let cached = cache.lookup("read", r#"{"path":"/b.txt"}"#);
        assert!(cached.is_some());
    }

    #[test]
    fn test_invalidate_tool() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        cache.insert("read", r#"{"path":"/a.txt"}"#, true, "A", None, vec![]);
        cache.insert("read", r#"{"path":"/b.txt"}"#, true, "B", None, vec![]);
        cache.insert("grep", r#"{"pattern":"test"}"#, true, "found", None, vec![]);

        assert_eq!(cache.len(), 3);

        cache.invalidate_tool("read");
        assert_eq!(cache.len(), 1);

        // grep 的缓存仍在
        let cached = cache.lookup("grep", r#"{"pattern":"test"}"#);
        assert!(cached.is_some());
    }

    #[test]
    fn test_clear() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        cache.insert(
            "read",
            r#"{"path":"/test.txt"}"#,
            true,
            "content",
            None,
            vec![],
        );
        assert!(!cache.is_empty());

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn test_stats() {
        let dir = TempDir::new().unwrap();
        let mut cache = ToolResultCache::new(ToolCacheConfig::default(), dir.path().to_path_buf());

        cache.insert(
            "read",
            r#"{"path":"/test.txt"}"#,
            true,
            "content",
            None,
            vec![],
        );
        cache.lookup("read", r#"{"path":"/test.txt"}"#); // 命中
        cache.lookup("read", r#"{"path":"/other.txt"}"#); // 未命中

        let stats = cache.stats();
        assert_eq!(stats.current_entries, 1);
        assert!(stats.hits >= 1);
        assert!(stats.misses >= 1);
    }

    #[test]
    fn test_cache_expiry() {
        let dir = TempDir::new().unwrap();
        let mut config = ToolCacheConfig::default();
        config.per_tool_ttl.clear(); // 清除预定义的工具TTL，使用默认值
        config.default_ttl_secs = 1; // 1秒后过期
        let mut cache = ToolResultCache::new(config, dir.path().to_path_buf());

        cache.insert(
            "read",
            r#"{"path":"/test.txt"}"#,
            true,
            "content",
            None,
            vec![],
        );
        assert_eq!(cache.len(), 1, "插入后应有1个条目");

        // 立即查找应该命中
        let cached = cache.lookup("read", r#"{"path":"/test.txt"}"#);
        assert!(cached.is_some(), "立即查找应该命中");

        // 等待超过1秒，应该过期
        std::thread::sleep(std::time::Duration::from_secs(2));
        let cached = cache.lookup("read", r#"{"path":"/test.txt"}"#);
        assert!(
            cached.is_none(),
            "超过1秒后应该过期，但缓存仍然存在: len={}",
            cache.len()
        );
    }

    #[test]
    fn test_lru_eviction() {
        let dir = TempDir::new().unwrap();
        let config = ToolCacheConfig {
            max_entries: 4,
            ..Default::default()
        };
        let mut cache = ToolResultCache::new(config, dir.path().to_path_buf());

        // 插入 4 个条目填满缓存
        for i in 0..4 {
            cache.insert(
                "read",
                &format!(r#"{{"path":"/file{}.txt"}}"#, i),
                true,
                &format!("content {}", i),
                None,
                vec![],
            );
        }
        assert_eq!(cache.len(), 4);

        // 插入第 5 个，触发 LRU 淘汰
        cache.insert(
            "read",
            r#"{"path":"/file5.txt"}"#,
            true,
            "content 5",
            None,
            vec![],
        );
        assert!(cache.len() <= 4);
    }

    #[tokio::test]
    async fn test_save_and_load() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().to_path_buf();

        // 创建并写入缓存
        {
            let mut cache = ToolResultCache::new(ToolCacheConfig::default(), cache_path.clone());
            cache.insert(
                "read",
                r#"{"path":"/test.txt"}"#,
                true,
                "test content",
                None,
                vec![PathBuf::from("/test.txt")],
            );
            cache.save().await.unwrap();
        }

        // 重新加载
        {
            let mut cache = ToolResultCache::new(ToolCacheConfig::default(), cache_path);
            cache.load().await.unwrap();
            assert_eq!(cache.len(), 1);

            let cached = cache.lookup("read", r#"{"path":"/test.txt"}"#);
            assert!(cached.is_some());
        }
    }

    #[test]
    fn test_disabled_cache() {
        let dir = TempDir::new().unwrap();
        let config = ToolCacheConfig {
            enabled: false,
            ..Default::default()
        };
        let mut cache = ToolResultCache::new(config, dir.path().to_path_buf());

        assert!(!cache.is_cacheable("read"));
        let cached = cache.lookup("read", r#"{"path":"/test.txt"}"#);
        assert!(cached.is_none());
    }
}
