// =============================================================================
// CnCoder Sandbox - 审批队列（借鉴 jcode `safety::ApprovalQueue`）
// =============================================================================
// 管理未决的权限审批请求，支持：
// 1. 入队：将 PermissionRequest 加入队列，返回 Queued 状态
// 2. 出队：用户审批后，通过 request_id 查找并移除
// 3. 过期清理：超过 TTL 的请求自动转为 Timeout
// 4. 持久化：将未决请求保存到磁盘，进程崩溃后可恢复
//
// 设计要点：
// - 队列是进程内单例（通过 OnceLock 全局管理）
// - 持久化路径：~/.cncoder/approval-queue.json
// - TTL 默认 300 秒（5 分钟），可配置
// - 原子写入：先写临时文件再 rename，避免写入中断导致文件损坏
// =============================================================================

use crate::permission::{PermissionRequest, PermissionResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tracing::{debug, info, warn};

/// 默认审批请求过期时间（秒）
const DEFAULT_TTL_SECS: i64 = 300; // 5 分钟

/// 持久化文件名
const QUEUE_FILE_NAME: &str = "approval-queue.json";

/// 队列中单个未决请求的条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueEntry {
    /// 原始审批请求
    pub request: PermissionRequest,
    /// 入队时间
    pub enqueued_at: DateTime<Utc>,
    /// 过期时间
    pub expires_at: DateTime<Utc>,
}

/// 审批队列（借鉴 jcode `safety::ApprovalQueue`）
///
/// 管理未决审批请求的生命周期，支持 TTL 过期清理和磁盘持久化。
/// 通过全局单例访问，确保进程内所有审批请求统一管理。
pub struct ApprovalQueue {
    /// 未决请求（request_id -> QueueEntry）
    pending: HashMap<String, QueueEntry>,
    /// 已决结果缓存（request_id -> PermissionResult）
    /// 保留一段时间供异步查询，之后自动清理
    resolved: HashMap<String, PermissionResult>,
    /// 请求过期时间（秒）
    ttl_secs: i64,
    /// 持久化目录
    store_dir: PathBuf,
}

impl ApprovalQueue {
    /// 创建新的审批队列
    pub fn new(ttl_secs: i64, store_dir: PathBuf) -> Self {
        Self {
            pending: HashMap::new(),
            resolved: HashMap::new(),
            ttl_secs,
            store_dir,
        }
    }

    /// 使用默认路径创建队列
    ///
    /// 默认路径：`~/.cncoder/`
    /// 可通过 `CNCODER_HOME` 环境变量覆盖。
    pub fn with_default_dir() -> Self {
        let store_dir = if let Ok(custom_home) = std::env::var("CNCODER_HOME") {
            PathBuf::from(custom_home)
        } else {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".cncoder")
        };
        Self::new(DEFAULT_TTL_SECS, store_dir)
    }

    /// 将审批请求入队（借鉴 jcode `enqueue`）
    ///
    /// 返回 `PermissionResult::Queued { request_id }`，调用方可通过
    /// `request_id` 后续查询审批结果。
    pub fn enqueue(&mut self, request: PermissionRequest) -> PermissionResult {
        let now = Utc::now();
        let expires_at = now + chrono::Duration::seconds(self.ttl_secs);
        let request_id = request.id.clone();

        let entry = QueueEntry {
            request,
            enqueued_at: now,
            expires_at,
        };

        debug!(
            "审批请求入队: id={}, ttl={}s",
            request_id, self.ttl_secs
        );
        self.pending.insert(request_id.clone(), entry);
        PermissionResult::Queued { request_id }
    }

    /// 解决审批请求（用户做出决定）
    ///
    /// 将请求从 pending 移到 resolved，并返回是否成功解决。
    pub fn resolve(&mut self, request_id: &str, result: PermissionResult) -> bool {
        if self.pending.remove(request_id).is_some() {
            debug!(
                "审批请求已解决: id={}, result={:?}",
                request_id, result
            );
            self.resolved.insert(request_id.to_string(), result);
            true
        } else {
            warn!("尝试解决不存在的审批请求: id={}", request_id);
            false
        }
    }

    /// 查询审批结果（借鉴 jcode `check_approval`）
    ///
    /// 返回值：
    /// - `Some(PermissionResult)`: 已决结果（Approved/Denied/Timeout）
    /// - `Some(PermissionResult::Queued { .. })`: 仍在等待审批
    /// - `None`: 请求不存在或已过期被清理
    pub fn check(&self, request_id: &str) -> Option<PermissionResult> {
        // 先查已决结果
        if let Some(result) = self.resolved.get(request_id) {
            return Some(result.clone());
        }
        // 再查未决队列
        if let Some(entry) = self.pending.get(request_id) {
            // 检查是否已过期
            if Utc::now() > entry.expires_at {
                return Some(PermissionResult::Timeout);
            }
            return Some(PermissionResult::Queued {
                request_id: request_id.to_string(),
            });
        }
        None
    }

    /// 清理过期请求（借鉴 jcode `cleanup_expired`）
    ///
    /// 将超过 expires_at 的未决请求移到 resolved 并标记为 Timeout。
    /// 返回清理的请求数量。
    pub fn cleanup_expired(&mut self) -> usize {
        let now = Utc::now();
        let expired_ids: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, entry)| now > entry.expires_at)
            .map(|(id, _)| id.clone())
            .collect();

        let count = expired_ids.len();
        for id in &expired_ids {
            self.pending.remove(id);
            self.resolved.insert(id.clone(), PermissionResult::Timeout);
            debug!("审批请求过期清理: id={}", id);
        }

        if count > 0 {
            info!("清理 {} 个过期审批请求", count);
        }
        count
    }

    /// 清理已决结果缓存（避免 resolved 无限增长）
    ///
    /// 当 resolved 数量超过阈值时清空，避免内存占用过大。
    /// `retention_secs` 参数保留用于未来按时间清理的扩展，当前未使用。
    pub fn cleanup_resolved(&mut self, _retention_secs: i64) -> usize {
        // resolved 不存储时间戳，因此简化为：当 resolved 数量超过阈值时清空
        // 这是因为 resolved 仅用于短期查询，不需要长期保留
        const MAX_RESOLVED_ENTRIES: usize = 100;
        if self.resolved.len() > MAX_RESOLVED_ENTRIES {
            let count = self.resolved.len();
            self.resolved.clear();
            debug!("清理 {} 个已决审批结果缓存", count);
            return count;
        }
        0
    }

    /// 获取未决请求数量
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// 获取已决结果数量
    pub fn resolved_count(&self) -> usize {
        self.resolved.len()
    }

    /// 获取所有未决请求的 ID 列表
    pub fn pending_ids(&self) -> Vec<String> {
        self.pending.keys().cloned().collect()
    }

    /// 持久化队列到磁盘（借鉴 jcode `persist`）
    ///
    /// 将未决请求保存到 `approval-queue.json`，进程崩溃后可恢复。
    /// 仅持久化 pending 请求，不持久化 resolved（已决结果无需恢复）。
    pub fn save_to_disk(&self) -> std::io::Result<()> {
        let path = self.store_dir.join(QUEUE_FILE_NAME);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let entries: Vec<&QueueEntry> = self.pending.values().collect();
        let data = serde_json::to_string_pretty(&entries).map_err(|e| {
            std::io::Error::other(format!("序列化审批队列失败: {}", e))
        })?;

        // 原子写入：先写临时文件再 rename
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, &data)?;
        std::fs::rename(&tmp_path, &path)?;

        debug!(
            "审批队列已持久化: {} 个未决请求 -> {:?}",
            entries.len(),
            path
        );
        Ok(())
    }

    /// 从磁盘加载队列（借鉴 jcode `restore`）
    ///
    /// 读取 `approval-queue.json` 并恢复未决请求。
    /// 加载后自动执行一次过期清理，移除已过期的请求。
    pub fn load_from_disk(&mut self) -> std::io::Result<usize> {
        let path = self.store_dir.join(QUEUE_FILE_NAME);
        if !path.exists() {
            debug!("审批队列文件不存在，跳过加载");
            return Ok(0);
        }

        let data = std::fs::read_to_string(&path)?;
        let entries: Vec<QueueEntry> = serde_json::from_str(&data).map_err(|e| {
            warn!("审批队列文件格式错误，将忽略: {}", e);
            std::io::Error::other(format!("反序列化审批队列失败: {}", e))
        })?;

        let count = entries.len();
        for entry in entries {
            // 重新计算过期时间：若原 expires_at 已过期，直接标记为 Timeout
            if Utc::now() > entry.expires_at {
                self.resolved
                    .insert(entry.request.id.clone(), PermissionResult::Timeout);
            } else {
                self.pending.insert(entry.request.id.clone(), entry);
            }
        }

        info!("从磁盘加载审批队列: {} 个未决请求", count);
        Ok(count)
    }

    /// 清空队列（仅用于测试和重置）
    pub fn clear(&mut self) {
        self.pending.clear();
        self.resolved.clear();
    }
}

// =============================================================================
// 全局单例（进程级）
// =============================================================================

static GLOBAL_QUEUE: OnceLock<Mutex<ApprovalQueue>> = OnceLock::new();

/// 获取全局审批队列的 Mutex 引用
fn global_queue() -> &'static Mutex<ApprovalQueue> {
    GLOBAL_QUEUE.get_or_init(|| Mutex::new(ApprovalQueue::with_default_dir()))
}

/// 初始化全局审批队列（使用自定义配置）
pub fn init_global_queue(ttl_secs: i64, store_dir: PathBuf) {
    // OnceLock 已初始化则忽略
    let _ = GLOBAL_QUEUE.set(Mutex::new(ApprovalQueue::new(ttl_secs, store_dir)));
}

/// 全局入队（便捷方法）
pub fn enqueue(request: PermissionRequest) -> PermissionResult {
    let mut queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.enqueue(request)
}

/// 全局解决（便捷方法）
pub fn resolve(request_id: &str, result: PermissionResult) -> bool {
    let mut queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.resolve(request_id, result)
}

/// 全局查询（便捷方法）
pub fn check(request_id: &str) -> Option<PermissionResult> {
    let queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.check(request_id)
}

/// 全局过期清理（便捷方法）
pub fn cleanup_expired() -> usize {
    let mut queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.cleanup_expired()
}

/// 全局持久化（便捷方法）
pub fn save_queue_to_disk() -> std::io::Result<()> {
    let queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.save_to_disk()
}

/// 全局加载（便捷方法）
pub fn load_queue_from_disk() -> std::io::Result<usize> {
    let mut queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.load_from_disk()
}

/// 获取未决请求数量（便捷方法）
pub fn pending_count() -> usize {
    let queue = global_queue().lock().expect("审批队列 Mutex 中毒");
    queue.pending_count()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{PermissionRequest, RiskLevel};

    fn make_request(action: &str) -> PermissionRequest {
        PermissionRequest::new(
            action.to_string(),
            RiskLevel::Medium,
            format!("target-{}", action),
        )
    }

    #[test]
    fn test_enqueue_returns_queued() {
        let mut queue = ApprovalQueue::new(DEFAULT_TTL_SECS, PathBuf::from("/tmp/test"));
        let req = make_request("test-action");
        let result = queue.enqueue(req);

        assert!(result.is_pending());
        assert_eq!(queue.pending_count(), 1);
    }

    #[test]
    fn test_resolve_moves_to_resolved() {
        let mut queue = ApprovalQueue::new(DEFAULT_TTL_SECS, PathBuf::from("/tmp/test"));
        let req = make_request("resolve-test");
        let result = queue.enqueue(req);
        let request_id = result.queued_request_id().unwrap().to_string();

        // 解决为 Approved
        assert!(queue.resolve(&request_id, PermissionResult::Approved { message: None }));
        assert_eq!(queue.pending_count(), 0);
        assert_eq!(queue.resolved_count(), 1);

        // 查询应返回 Approved
        let check_result = queue.check(&request_id);
        assert!(check_result.is_some());
        assert!(check_result.unwrap().is_allowed());
    }

    #[test]
    fn test_check_pending_returns_queued() {
        let mut queue = ApprovalQueue::new(DEFAULT_TTL_SECS, PathBuf::from("/tmp/test"));
        let req = make_request("check-pending");
        let result = queue.enqueue(req);
        let request_id = result.queued_request_id().unwrap().to_string();

        // 查询未决请求应返回 Queued
        let check_result = queue.check(&request_id);
        assert!(check_result.is_some());
        assert!(check_result.unwrap().is_pending());
    }

    #[test]
    fn test_check_nonexistent_returns_none() {
        let queue = ApprovalQueue::new(DEFAULT_TTL_SECS, PathBuf::from("/tmp/test"));
        assert!(queue.check("nonexistent-id").is_none());
    }

    #[test]
    fn test_cleanup_expired_removes_expired() {
        let mut queue = ApprovalQueue::new(-1, PathBuf::from("/tmp/test")); // TTL=-1 立即过期
        let req = make_request("expired-test");
        let result = queue.enqueue(req);
        let request_id = result.queued_request_id().unwrap().to_string();

        // TTL=-1，请求应立即过期
        // 注意：enqueue 时 expires_at = now + (-1s) = 过去时间
        let cleaned = queue.cleanup_expired();
        assert_eq!(cleaned, 1);
        assert_eq!(queue.pending_count(), 0);

        // 过期请求查询应返回 Timeout
        let check_result = queue.check(&request_id);
        assert!(check_result.is_some());
        assert!(!check_result.unwrap().is_allowed()); // Timeout 不被允许
    }

    #[test]
    fn test_cleanup_expired_keeps_active() {
        let mut queue = ApprovalQueue::new(3600, PathBuf::from("/tmp/test")); // TTL=1h
        let req = make_request("active-test");
        let _result = queue.enqueue(req);

        // TTL=1h，请求不应过期
        let cleaned = queue.cleanup_expired();
        assert_eq!(cleaned, 0);
        assert_eq!(queue.pending_count(), 1);
    }

    #[test]
    fn test_save_and_load_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = ApprovalQueue::new(3600, dir.path().to_path_buf());

        let req1 = make_request("disk-test-1");
        let req2 = make_request("disk-test-2");
        queue.enqueue(req1);
        queue.enqueue(req2);
        assert_eq!(queue.pending_count(), 2);

        // 保存
        queue.save_to_disk().unwrap();

        // 新队列加载
        let mut queue2 = ApprovalQueue::new(3600, dir.path().to_path_buf());
        let loaded = queue2.load_from_disk().unwrap();
        assert_eq!(loaded, 2);
        assert_eq!(queue2.pending_count(), 2);
    }

    #[test]
    fn test_load_nonexistent_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = ApprovalQueue::new(3600, dir.path().to_path_buf());
        let loaded = queue.load_from_disk().unwrap();
        assert_eq!(loaded, 0);
    }

    #[test]
    fn test_load_expired_requests_become_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = ApprovalQueue::new(-1, dir.path().to_path_buf()); // TTL=-1

        let req = make_request("load-expired-test");
        let result = queue.enqueue(req);
        let request_id = result.queued_request_id().unwrap().to_string();
        queue.save_to_disk().unwrap();

        // 新队列加载（TTL=3600 但原 expires_at 已过期）
        let mut queue2 = ApprovalQueue::new(3600, dir.path().to_path_buf());
        queue2.load_from_disk().unwrap();

        // 过期请求应直接进入 resolved（Timeout）
        assert_eq!(queue2.pending_count(), 0);
        let check_result = queue2.check(&request_id);
        assert!(check_result.is_some());
        assert!(!check_result.unwrap().is_allowed()); // Timeout
    }

    #[test]
    fn test_clear() {
        let mut queue = ApprovalQueue::new(3600, PathBuf::from("/tmp/test"));
        let id1 = queue
            .enqueue(make_request("clear-1"))
            .queued_request_id()
            .unwrap()
            .to_string();
        queue.enqueue(make_request("clear-2"));
        queue.resolve(&id1, PermissionResult::Approved { message: None });

        assert_eq!(queue.pending_count(), 1);
        assert_eq!(queue.resolved_count(), 1);

        queue.clear();
        assert_eq!(queue.pending_count(), 0);
        assert_eq!(queue.resolved_count(), 0);
    }

    #[test]
    fn test_pending_ids() {
        let mut queue = ApprovalQueue::new(3600, PathBuf::from("/tmp/test"));
        let req1 = make_request("ids-1");
        let req2 = make_request("ids-2");
        let id1 = queue.enqueue(req1).queued_request_id().unwrap().to_string();
        let id2 = queue.enqueue(req2).queued_request_id().unwrap().to_string();

        let ids = queue.pending_ids();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&id1));
        assert!(ids.contains(&id2));
    }

    #[test]
    fn test_permission_result_queued_variant() {
        let result = PermissionResult::Queued {
            request_id: "test-id".to_string(),
        };
        assert!(result.is_pending());
        assert!(!result.is_allowed());
        assert_eq!(result.queued_request_id(), Some("test-id"));
        assert_eq!(result.denial_reason(), None);
    }

    #[test]
    fn test_permission_result_is_pending() {
        assert!(PermissionResult::Queued { request_id: "x".to_string() }.is_pending());
        assert!(!PermissionResult::Approved { message: None }.is_pending());
        assert!(!PermissionResult::Denied { reason: "no".to_string() }.is_pending());
        assert!(!PermissionResult::Timeout.is_pending());
    }

    #[test]
    fn test_global_queue_basic() {
        // 使用 CNCODER_HOME 隔离测试环境
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("CNCODER_HOME", dir.path());

        let req = make_request("global-test");
        let result = enqueue(req);
        assert!(result.is_pending());
        let request_id = result.queued_request_id().unwrap().to_string();

        assert!(pending_count() >= 1);

        // 解决
        assert!(resolve(&request_id, PermissionResult::Approved { message: None }));

        // 查询
        let check_result = check(&request_id);
        assert!(check_result.is_some());
        assert!(check_result.unwrap().is_allowed());

        std::env::remove_var("CNCODER_HOME");
    }
}
