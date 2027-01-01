// =============================================================================
// SinoCode Sandbox - 审计日志
// =============================================================================

use crate::error::{SandboxError, SandboxResult};
use crate::permission::{ActionTier, ApprovalResult, OperationType, RiskLevel};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use uuid::Uuid;

/// TT-002: 审计拒绝统计摘要（可消费，供 CLI / hook / 报告读取）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DenyStats {
    /// 内存中的审计条目总数
    pub total: usize,
    /// 被拒绝（Denied）的条目数
    pub denied: usize,
    /// 拒绝率 = denied / total（total=0 时为 0）
    pub deny_rate: f64,
    /// 按风险等级聚合的拒绝数（键为 RiskLevel 的 Debug 名）
    #[serde(default)]
    pub denied_by_risk: Vec<(String, usize)>,
    /// 按操作类型聚合的拒绝数（键为 OperationType 的 Debug 名）
    #[serde(default)]
    pub denied_by_operation: Vec<(String, usize)>,
}

impl DenyStats {
    /// 人类可读摘要（对齐 safeagents「检查 N 次、拦截 M 次」的口径）。
    pub fn summary(&self) -> String {
        format!(
            "审计: 检查 {} 次, 拦截 {} 次 (拒绝率 {:.1}%)",
            self.total,
            self.denied,
            self.deny_rate * 100.0
        )
    }
}

fn increment_named(bucket: &mut Vec<(String, usize)>, key: String) {
    if let Some((_, count)) = bucket.iter_mut().find(|(k, _)| *k == key) {
        *count += 1;
    } else {
        bucket.push((key, 1));
    }
}

/// 审批生命周期阶段
///
/// 一次需要用户审批的操作会在审计里留下两条记录：
/// - `Asked`：已把请求交给应答者（UI / 远程审批），此时 `result = Pending`；
/// - `Decided`：拿到最终决定（用户、超时、策略回退或 fail-closed）。
///
/// 两条共享同一个 `permission_request_id`。崩溃或进程被杀时只会留下 `Asked`，
/// 因此「有 asked 无 decided」本身就是可检测的未决请求证据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPhase {
    /// 请求已发出，等待决定
    Asked,
    /// 已得到最终决定
    Decided,
}

/// 审计日志条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub operation: OperationType,
    pub target: String,
    pub risk_level: RiskLevel,
    pub result: ApprovalResult,
    pub details: Option<String>,
    /// 动作分级
    ///
    /// 记录该操作是被自动放行（AutoAllowed）还是需要审批（RequiresPermission），
    /// 便于审计分析权限策略的有效性。
    /// 使用 `#[serde(default)]` 保持与旧日志文件的向后兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_tier: Option<ActionTier>,
    /// 权限审批请求 ID（关联 PermissionRequest.id，便于追踪审批流程）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_request_id: Option<String>,
    /// 审批阶段（asked / decided）。
    ///
    /// 旧日志没有该字段，反序列化为 `None`，语义等同「单条终态记录」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_phase: Option<ApprovalPhase>,
    /// 谁做出了决定。
    ///
    /// 取值约定：
    /// - `user`：UI / 远程应答者明确批准或拒绝；
    /// - `timeout`：应答超时（按拒绝处理）；
    /// - `queued`：应答者排队中、同步路径无法等待（按拒绝处理）；
    /// - `policy.auto_allowed`：动作分级为 AutoAllowed；
    /// - `policy.auto_approve_low_risk`：无应答者时按低风险策略自动放行；
    /// - `policy.no_answerer_fallback`：无应答者时回退 `check_operation`（兼容旧行为，需警惕）；
    /// - `policy.never`：`approval_policy = never`，无应答者直接拒绝；
    /// - `hard_deny`：命中硬性拒绝规则；
    /// - `once_grant`：消费了一次性会话授权。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

impl AuditEntry {
    /// 标记审批阶段
    pub fn with_phase(mut self, phase: ApprovalPhase) -> Self {
        self.approval_phase = Some(phase);
        self
    }

    /// 标记决定来源
    pub fn with_decided_by(mut self, by: impl Into<String>) -> Self {
        self.decided_by = Some(by.into());
        self
    }
}

/// 审计日志查询过滤器
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// 按操作类型过滤
    pub operation: Option<OperationType>,
    /// 按风险等级过滤（大于等于）
    pub min_risk: Option<RiskLevel>,
    /// 只看被拒绝的操作
    pub denied_only: bool,
    /// 只看某个审批阶段（`None` = 全部）
    pub phase: Option<ApprovalPhase>,
    /// 时间范围起始
    pub from: Option<DateTime<Utc>>,
    /// 时间范围结束
    pub to: Option<DateTime<Utc>>,
}

/// 审计日志管理器
#[derive(Clone)]
pub struct AuditLogger {
    /// 日志文件路径
    log_file: PathBuf,
    /// 内存中的日志条目（最近 N 条）
    recent_entries: VecDeque<AuditEntry>,
    /// 尚未落盘的条目队列，保证 flush 幂等。
    ///
    /// `Arc<Mutex>` 避免 `Clone` 时深拷贝待写队列导致重复落盘；`Mutex` 保留 `flush(&self)` 既有签名。
    pending: std::sync::Arc<std::sync::Mutex<VecDeque<AuditEntry>>>,
    /// 最大内存条目数
    max_entries: usize,
    /// 日志文件最大字节数（超过则轮转）
    max_file_bytes: u64,
}

/// 默认最大内存条目数
const DEFAULT_MAX_ENTRIES: usize = 1000;
/// 默认日志文件最大大小（10 MB）
const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// 保留的轮转文件数量
const MAX_ROTATED_FILES: usize = 3;

/// 待写队列达到该长度时自动落盘。
///
/// 生产路径没有外部 flush 调用者；阈值触发保证进程异常退出时只损失最近少量低风险记录。
const AUTO_FLUSH_THRESHOLD: usize = 32;

/// 该条目是否必须立即落盘。
///
/// 审计日志的核心价值是「被拒绝/高风险操作」的证据链：这类条目不能等
/// 队列攒满或进程正常退出，必须在 `log()` 返回前完成写盘。
fn entry_requires_immediate_flush(result: &ApprovalResult, risk_level: RiskLevel) -> bool {
    !result.is_allowed() || risk_level >= RiskLevel::High
}

impl AuditLogger {
    pub fn new(log_dir: PathBuf) -> Self {
        // 确保日志目录存在
        let log_file = log_dir.join("sandbox_audit.jsonl");
        Self {
            log_file,
            recent_entries: VecDeque::with_capacity(DEFAULT_MAX_ENTRIES),
            pending: std::sync::Arc::new(std::sync::Mutex::new(VecDeque::new())),
            max_entries: DEFAULT_MAX_ENTRIES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    /// 使用自定义最大条目数创建
    pub fn with_max_entries(log_dir: PathBuf, max_entries: usize) -> Self {
        let log_file = log_dir.join("sandbox_audit.jsonl");
        Self {
            log_file,
            recent_entries: VecDeque::with_capacity(max_entries),
            pending: std::sync::Arc::new(std::sync::Mutex::new(VecDeque::new())),
            max_entries,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    /// 记录操作。
    ///
    /// 两种情况主动落盘：1. 高风险或非放行条目立即写盘；2. 待写队列达到阈值批量写盘。
    ///
    /// 写盘失败不会丢条目：`flush()` 会把批次原序放回队列，下次再试。
    pub async fn log(&mut self, entry: AuditEntry) {
        tracing::info!(
            "[AUDIT] {}: {:?} {} -> {:?}",
            entry.timestamp,
            entry.operation,
            entry.target,
            entry.result
        );

        let urgent = entry_requires_immediate_flush(&entry.result, entry.risk_level.clone());

        // 添加到内存
        if self.recent_entries.len() >= self.max_entries {
            self.recent_entries.pop_front();
        }
        // 待写队列与环形缓冲分开记：条目被 `max_entries` 驱逐前必须先落盘。
        let pending_len = match self.pending.lock() {
            Ok(mut pending) => {
                pending.push_back(entry.clone());
                pending.len()
            }
            // 毒化只说明别处在持锁时 panic 过，队列内容仍完整，照旧入队。
            Err(poisoned) => {
                let mut pending = poisoned.into_inner();
                pending.push_back(entry.clone());
                pending.len()
            }
        };
        self.recent_entries.push_back(entry);

        if urgent || pending_len >= AUTO_FLUSH_THRESHOLD {
            if let Err(e) = self.flush().await {
                tracing::warn!(
                    "审计日志自动落盘失败（条目仍保留在待写队列，下次重试）: {}",
                    e
                );
            }
        }
    }

    /// 创建一条审计日志（基础版本，不包含 action_tier 和 permission_request_id）
    ///
    /// 保留此方法以保持向后兼容；新代码应优先使用 `create_entry_with_tier`。
    pub fn create_entry(
        operation: OperationType,
        target: String,
        risk_level: RiskLevel,
        result: ApprovalResult,
        details: Option<String>,
    ) -> AuditEntry {
        AuditEntry {
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            operation,
            target,
            risk_level,
            result,
            details,
            action_tier: None,
            permission_request_id: None,
            approval_phase: None,
            decided_by: None,
        }
    }

    /// 创建一条审计日志（完整版本，包含 action_tier 和 permission_request_id）
    ///
    /// 审计日志设计：记录动作分级和审批请求 ID
    /// 便于后续审计分析权限策略的有效性，以及追踪完整审批流程。
    pub fn create_entry_with_tier(
        operation: OperationType,
        target: String,
        risk_level: RiskLevel,
        result: ApprovalResult,
        details: Option<String>,
        action_tier: Option<ActionTier>,
        permission_request_id: Option<String>,
    ) -> AuditEntry {
        AuditEntry {
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            operation,
            target,
            risk_level,
            result,
            details,
            action_tier,
            permission_request_id,
            approval_phase: None,
            decided_by: None,
        }
    }

    /// 查询日志
    pub fn query(&self, filter: AuditFilter) -> Vec<&AuditEntry> {
        self.recent_entries
            .iter()
            .filter(|entry| {
                // 按操作类型过滤
                if let Some(ref op) = filter.operation {
                    if std::mem::discriminant(&entry.operation) != std::mem::discriminant(op) {
                        return false;
                    }
                }

                // 按风险等级过滤
                if let Some(ref min_risk) = filter.min_risk {
                    if entry.risk_level < *min_risk {
                        return false;
                    }
                }

                // 只看被拒绝的操作（Pending 是「等待中」，不算拒绝）
                if filter.denied_only && !matches!(entry.result, ApprovalResult::Denied { .. }) {
                    return false;
                }

                // 按审批阶段过滤
                if let Some(phase) = filter.phase {
                    if entry.approval_phase != Some(phase) {
                        return false;
                    }
                }

                // 时间范围过滤
                if let Some(from) = filter.from {
                    if entry.timestamp < from {
                        return false;
                    }
                }
                if let Some(to) = filter.to {
                    if entry.timestamp > to {
                        return false;
                    }
                }

                true
            })
            .collect()
    }

    /// 获取最近的高风险操作
    pub fn recent_high_risk(&self, count: usize) -> Vec<&AuditEntry> {
        self.recent_entries
            .iter()
            .rev()
            .filter(|entry| entry.risk_level >= RiskLevel::High)
            .take(count)
            .collect()
    }

    /// 持久化尚未落盘的条目到磁盘（JSONL 格式：每行一个 JSON 对象）
    ///
    /// 幂等：同一条记录只会落盘一次，重复调用 `flush()` 不会再追加一遍。
    /// 写入前检查文件大小，超过 `max_file_bytes` 时自动轮转：
    /// `sandbox_audit.jsonl` → `sandbox_audit.jsonl.1` → `sandbox_audit.jsonl.2` → ...（最多保留 3 个轮转文件）
    pub async fn flush(&self) -> SandboxResult<()> {
        // 先整体取走待写队列再 await：`MutexGuard` 不是 `Send`，
        // 让它跨过 await 会在 tokio 任务里编译失败，所以这里刻意把持锁范围
        // 限制在无 await 的同一段里。
        let batch = match self.pending.lock() {
            Ok(mut pending) => std::mem::take(&mut *pending),
            // 毒化只说明别处在持锁时 panic 过，队列内容仍完整，照旧取用。
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };

        if batch.is_empty() {
            return Ok(());
        }

        if let Err(e) = self.write_batch(&batch).await {
            // 写失败必须原序放回队首：这些条目的审计证据只能等到下次 flush 再落盘，
            // 绝不能因为一次磁盘错误被静默丢弃。
            // 毒化只说明别处在持锁时 panic 过，队列内容仍完整，必须原序放回：
            // 用 `if let Ok` 会让这批尚未落盘的审计证据被静默丢弃。
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            for entry in batch.into_iter().rev() {
                pending.push_front(entry);
            }
            return Err(e);
        }

        Ok(())
    }

    /// `flush()` 的实际写盘动作：建目录 → 按需轮转 → 追加本批
    async fn write_batch(&self, batch: &VecDeque<AuditEntry>) -> SandboxResult<()> {
        use tokio::fs::OpenOptions;
        use tokio::io::AsyncWriteExt;

        // 确保目录存在
        if let Some(parent) = self.log_file.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| SandboxError::AuditError(format!("创建日志目录失败: {}", e)))?;
        }

        // 检查文件大小，超过阈值时轮转
        if let Ok(metadata) = tokio::fs::metadata(&self.log_file).await {
            if metadata.len() >= self.max_file_bytes {
                self.rotate_logs().await;
            }
        }

        let mut lines = String::new();
        for entry in batch {
            let json = serde_json::to_string(entry)
                .map_err(|e| SandboxError::AuditError(format!("序列化日志条目失败: {}", e)))?;
            lines.push_str(&json);
            lines.push('\n');
        }

        // 使用追加模式写入，避免覆盖磁盘上已有的历史审计条目
        // （recent_entries 是有上限的环形缓冲，旧条目被驱逐后若用 write 覆盖会丢失）
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_file)
            .await
            .map_err(|e| SandboxError::AuditError(format!("打开日志文件失败: {}", e)))?;
        file.write_all(lines.as_bytes())
            .await
            .map_err(|e| SandboxError::AuditError(format!("写入日志文件失败: {}", e)))?;
        // `tokio::fs::File` 的写入是缓冲的：`write_all` 返回时数据可能仍在后台
        // 阻塞任务里，直接 Drop 文件句柄会丢内容（Linux 上实测审计条目全部丢失）。
        // `flush` 会等待排队中的写完成，是落盘语义的必要一步。
        file.flush()
            .await
            .map_err(|e| SandboxError::AuditError(format!("刷新日志文件失败: {}", e)))?;

        Ok(())
    }

    /// 轮转日志文件：将现有文件重命名为 .1，.1 重命名为 .2，依此类推
    ///
    /// 最多保留 `MAX_ROTATED_FILES` 个轮转文件，超出数量的旧文件被删除。
    async fn rotate_logs(&self) {
        // 从最高编号开始删除超出数量的轮转文件
        for i in (MAX_ROTATED_FILES..MAX_ROTATED_FILES + 2).rev() {
            let old_path = format!("{}.{}", self.log_file.display(), i);
            let _ = tokio::fs::remove_file(&old_path).await;
        }

        // 从高到低依次重命名
        for i in (1..=MAX_ROTATED_FILES).rev() {
            let src = if i == 1 {
                self.log_file.clone()
            } else {
                PathBuf::from(format!("{}.{}", self.log_file.display(), i - 1))
            };
            let dst = PathBuf::from(format!("{}.{}", self.log_file.display(), i));
            let _ = tokio::fs::rename(&src, &dst).await;
        }
        tracing::info!("审计日志已轮转（超过 {} 字节）", self.max_file_bytes);
    }

    /// 导出审计日志为 JSON 格式
    ///
    /// 将内存中的所有审计条目导出为 JSON 数组，便于外部工具分析或合规审计。
    pub fn export_json(&self) -> SandboxResult<String> {
        serde_json::to_string_pretty(&self.recent_entries.iter().collect::<Vec<_>>())
            .map_err(|e| SandboxError::AuditError(format!("导出 JSON 失败: {}", e)))
    }

    /// 导出审计日志为 CSV 格式
    ///
    /// 每行一条记录，字段：id,timestamp,operation,target,risk_level,result,details
    pub fn export_csv(&self) -> SandboxResult<String> {
        let mut csv = String::from("id,timestamp,operation,target,risk_level,result,details\n");
        for entry in &self.recent_entries {
            let details = entry.details.as_deref().unwrap_or("");
            // CSV 转义：双引号包裹含逗号/引号/换行的字段
            let target = csv_escape(&entry.target);
            let details = csv_escape(details);
            csv.push_str(&format!(
                "{},{},{:?},{},{:?},{:?},{}\n",
                entry.id,
                entry.timestamp,
                entry.operation,
                target,
                entry.risk_level,
                entry.result,
                details
            ));
        }
        Ok(csv)
    }

    /// 加载历史日志
    pub async fn load(&mut self) -> SandboxResult<()> {
        if !self.log_file.exists() {
            return Ok(());
        }

        let content = tokio::fs::read_to_string(&self.log_file)
            .await
            .map_err(|e| SandboxError::AuditError(format!("读取日志文件失败: {}", e)))?;

        // 按 id 去重：同一份历史被重复加载（或文件里本就有旧实现留下的重复行）时，
        // 只保留一条。审计条目重复 = 证据失真，`count()` 也会虚高。
        let mut seen_ids: std::collections::HashSet<String> = self
            .recent_entries
            .iter()
            .map(|entry| entry.id.clone())
            .collect();

        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            match serde_json::from_str::<AuditEntry>(line) {
                Ok(entry) => {
                    if !seen_ids.insert(entry.id.clone()) {
                        continue;
                    }
                    if self.recent_entries.len() >= self.max_entries {
                        self.recent_entries.pop_front();
                    }
                    self.recent_entries.push_back(entry);
                }
                Err(e) => {
                    tracing::warn!("跳过无法解析的日志行: {} (错误: {})", line, e);
                }
            }
        }

        Ok(())
    }

    /// 获取所有内存中的日志条目
    pub fn entries(&self) -> &VecDeque<AuditEntry> {
        &self.recent_entries
    }

    /// 获取内存中的日志条目数量
    pub fn count(&self) -> usize {
        self.recent_entries.len()
    }

    /// TT-002: 聚合审计日志中的拒绝统计（借鉴 Hugging Face safeagents 的
    /// 「130 万次调用、拦截 647 次」可观测口径）。
    ///
    /// 「审计只写不读」是本项目长期缺口（生产代码只 flush、从不消费内容）。
    /// 本方法把内存中的审计条目聚合成一份可消费的摘要：总数 / 拒绝数 /
    /// 拒绝率 / 按风险等级与操作类型的分布，供上层（CLI / hook / 报告）读取。
    pub fn deny_stats(&self) -> DenyStats {
        let mut stats = DenyStats::default();
        for entry in &self.recent_entries {
            // `asked` 阶段是同一次检查的中间记录：计入 total 会把一次检查
            // 统计成两次，抬高分母、稀释拒绝率。
            if matches!(entry.result, ApprovalResult::Pending) {
                continue;
            }
            stats.total += 1;
            if matches!(entry.result, ApprovalResult::Denied { .. }) {
                stats.denied += 1;
                increment_named(&mut stats.denied_by_risk, format!("{:?}", entry.risk_level));
                increment_named(
                    &mut stats.denied_by_operation,
                    format!("{:?}", entry.operation),
                );
            }
        }
        stats.deny_rate = if stats.total > 0 {
            stats.denied as f64 / stats.total as f64
        } else {
            0.0
        };
        stats
    }

    /// 获取日志文件路径
    pub fn log_file_path(&self) -> &PathBuf {
        &self.log_file
    }
}

/// CSV 字段转义：如果字段包含逗号、引号或换行符，用双引号包裹并将内部引号双写
fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::OperationType;

    fn make_entry(
        operation: OperationType,
        target: &str,
        risk_level: RiskLevel,
        result: ApprovalResult,
    ) -> AuditEntry {
        AuditEntry {
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            operation,
            target: target.to_string(),
            risk_level,
            result,
            details: None,
            action_tier: None,
            permission_request_id: None,
            approval_phase: None,
            decided_by: None,
        }
    }

    #[test]
    fn test_create_entry() {
        let entry = AuditLogger::create_entry(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
            ApprovalResult::Approved,
            None,
        );
        assert!(!entry.id.is_empty());
        assert_eq!(entry.target, "src/main.rs");
    }

    #[tokio::test]
    async fn test_log_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        let entry1 = make_entry(
            OperationType::FileRead,
            "src/main.rs",
            RiskLevel::Low,
            ApprovalResult::Approved,
        );
        let entry2 = make_entry(
            OperationType::CommandExecute,
            "rm -rf /",
            RiskLevel::Dangerous,
            ApprovalResult::Denied {
                reason: "危险命令".to_string(),
            },
        );

        logger.log(entry1).await;
        logger.log(entry2).await;

        assert_eq!(logger.count(), 2);
    }

    #[tokio::test]
    async fn test_query_by_operation() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        logger
            .log(make_entry(
                OperationType::FileRead,
                "a.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::CommandExecute,
                "ls",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::FileRead,
                "b.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;

        let filter = AuditFilter {
            operation: Some(OperationType::FileRead),
            ..Default::default()
        };
        let results = logger.query(filter);
        assert_eq!(results.len(), 2);
    }

    #[tokio::test]
    async fn test_query_denied_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        logger
            .log(make_entry(
                OperationType::FileRead,
                "a.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::CommandExecute,
                "sudo rm -rf /",
                RiskLevel::Dangerous,
                ApprovalResult::Denied {
                    reason: "危险".to_string(),
                },
            ))
            .await;

        let filter = AuditFilter {
            denied_only: true,
            ..Default::default()
        };
        let results = logger.query(filter);
        assert_eq!(results.len(), 1);
    }

    #[tokio::test]
    async fn test_recent_high_risk() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        logger
            .log(make_entry(
                OperationType::FileRead,
                "a.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::CommandExecute,
                "sudo ls",
                RiskLevel::High,
                ApprovalResult::Denied {
                    reason: "sudo".to_string(),
                },
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::FileDelete,
                "b.rs",
                RiskLevel::Dangerous,
                ApprovalResult::Denied {
                    reason: "危险".to_string(),
                },
            ))
            .await;

        let results = logger.recent_high_risk(10);
        assert_eq!(results.len(), 2);
    }

    /// v1.0.481 回归：高风险 / 被拒绝条目必须在 `log()` 返回前落盘，
    /// 不能依赖调用方（生产路径此前从不调用 flush）。
    #[tokio::test]
    async fn test_log_auto_flushes_urgent_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        logger
            .log(make_entry(
                OperationType::FileRead,
                "low.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        // 低风险放行条目：未达阈值，仍在内存队列里
        assert!(
            !logger.log_file_path().exists(),
            "低风险条目不应每条都触发写盘"
        );

        logger
            .log(make_entry(
                OperationType::CommandExecute,
                "rm -rf /",
                RiskLevel::Dangerous,
                ApprovalResult::Denied {
                    reason: "危险".to_string(),
                },
            ))
            .await;

        let raw = tokio::fs::read_to_string(logger.log_file_path())
            .await
            .expect("高风险/拒绝条目应立即落盘");
        assert_eq!(
            raw.lines().count(),
            2,
            "拒绝条目落盘时应把同队列里的低风险条目一并写出，实际:\n{}",
            raw
        );
    }

    /// v1.0.481 回归：低风险条目攒到阈值也必须自动落盘。
    #[tokio::test]
    async fn test_log_auto_flushes_at_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        for i in 0..AUTO_FLUSH_THRESHOLD {
            logger
                .log(make_entry(
                    OperationType::FileRead,
                    &format!("file_{}.rs", i),
                    RiskLevel::Low,
                    ApprovalResult::Approved,
                ))
                .await;
        }

        let raw = tokio::fs::read_to_string(logger.log_file_path())
            .await
            .expect("达到阈值后应自动落盘");
        assert_eq!(raw.lines().count(), AUTO_FLUSH_THRESHOLD);

        // 队列已清空：再 flush 不应重复写入
        logger.flush().await.unwrap();
        let raw2 = tokio::fs::read_to_string(logger.log_file_path())
            .await
            .unwrap();
        assert_eq!(raw2.lines().count(), AUTO_FLUSH_THRESHOLD);
    }

    #[tokio::test]
    async fn test_flush_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();

        // 写入
        let mut logger = AuditLogger::new(path.clone());
        logger
            .log(make_entry(
                OperationType::FileRead,
                "test.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::CommandExecute,
                "rm -rf /",
                RiskLevel::Dangerous,
                ApprovalResult::Denied {
                    reason: "危险".to_string(),
                },
            ))
            .await;
        logger.flush().await.unwrap();

        // 读取
        let mut logger2 = AuditLogger::new(path);
        logger2.load().await.unwrap();
        assert_eq!(logger2.count(), 2);
    }

    /// v1.0.480 回归：`flush()` 必须幂等，`load()` 必须按 id 去重。
    ///
    /// 旧实现每次 flush 追加**整个**环形缓冲，第二次 flush 就把同一批条目再写一遍；
    /// 审计日志是安全证据，重复即失真。
    #[tokio::test]
    async fn test_flush_is_idempotent_and_load_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();

        let mut logger = AuditLogger::new(path.clone());
        logger
            .log(make_entry(
                OperationType::FileRead,
                "a.rs",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger
            .log(make_entry(
                OperationType::FileDelete,
                "b.rs",
                RiskLevel::Dangerous,
                ApprovalResult::Denied {
                    reason: "危险".to_string(),
                },
            ))
            .await;

        for _ in 0..3 {
            logger.flush().await.unwrap();
        }
        let raw = tokio::fs::read_to_string(logger.log_file_path())
            .await
            .unwrap();
        assert_eq!(
            raw.lines().count(),
            2,
            "重复 flush 不得把同一批条目再写一遍，实际:\n{}",
            raw
        );

        logger
            .log(make_entry(
                OperationType::CommandExecute,
                "ls",
                RiskLevel::Low,
                ApprovalResult::Approved,
            ))
            .await;
        logger.flush().await.unwrap();
        let mut logger2 = AuditLogger::new(path);
        logger2.load().await.unwrap();
        assert_eq!(logger2.count(), 3);

        // 旧版本遗留在文件里的重复行，load 时按 id 折叠成一条
        let dup = raw.lines().next().unwrap().to_string();
        tokio::fs::write(logger.log_file_path(), format!("{}\n{}\n", dup, dup))
            .await
            .unwrap();
        let mut logger3 = AuditLogger::new(dir.path().to_path_buf());
        logger3.load().await.unwrap();
        assert_eq!(logger3.count(), 1, "同 id 的重复行必须折叠");
    }

    /// v1.0.480 回归：条目被 `max_entries` 驱逐之前必须先落到磁盘。
    ///
    /// 旧 flush 只写「内存里还剩的那些」，高频写入下早期操作的审计证据会凭空消失。
    #[tokio::test]
    async fn test_flush_covers_evicted_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::with_max_entries(dir.path().to_path_buf(), 2);

        for i in 0..5 {
            logger
                .log(make_entry(
                    OperationType::FileRead,
                    &format!("file_{}.rs", i),
                    RiskLevel::Low,
                    ApprovalResult::Approved,
                ))
                .await;
        }
        assert_eq!(logger.count(), 2);
        logger.flush().await.unwrap();

        let mut reloaded = AuditLogger::with_max_entries(dir.path().to_path_buf(), 100);
        reloaded.load().await.unwrap();
        assert_eq!(reloaded.count(), 5, "被驱逐的 3 条也必须落盘");
    }

    #[tokio::test]
    async fn test_max_entries_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::with_max_entries(dir.path().to_path_buf(), 3);

        for i in 0..5 {
            logger
                .log(make_entry(
                    OperationType::FileRead,
                    &format!("file_{}.rs", i),
                    RiskLevel::Low,
                    ApprovalResult::Approved,
                ))
                .await;
        }

        // 应该只保留最后 3 条
        assert_eq!(logger.count(), 3);
    }

    /// TT-002: 拒绝统计聚合（检查 N 次、拦截 M 次口径）
    #[tokio::test]
    async fn test_deny_stats_aggregates_denials() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        // 2 次放行 + 2 次拒绝（不同风险等级与操作类型）
        for (op, risk, result) in [
            (
                OperationType::FileRead,
                RiskLevel::Low,
                ApprovalResult::Approved,
            ),
            (
                OperationType::FileWrite,
                RiskLevel::Medium,
                ApprovalResult::AutoApproved,
            ),
            (
                OperationType::CommandExecute,
                RiskLevel::High,
                ApprovalResult::Denied {
                    reason: "sudo".into(),
                },
            ),
            (
                OperationType::FileDelete,
                RiskLevel::Dangerous,
                ApprovalResult::Denied {
                    reason: "rm".into(),
                },
            ),
        ] {
            logger.log(make_entry(op, "target", risk, result)).await;
        }

        let stats = logger.deny_stats();
        assert_eq!(stats.total, 4);
        assert_eq!(stats.denied, 2);
        assert!((stats.deny_rate - 0.5).abs() < 1e-9);
        assert!(stats
            .denied_by_risk
            .iter()
            .any(|(k, v)| k == "High" && *v == 1));
        assert!(stats
            .denied_by_operation
            .iter()
            .any(|(k, v)| k == "CommandExecute" && *v == 1));
        assert!(stats.summary().contains("拦截 2 次"));
    }

    #[test]
    fn test_deny_stats_empty() {
        let stats = DenyStats::default();
        assert_eq!(stats.total, 0);
        assert_eq!(stats.deny_rate, 0.0);
        assert!(stats.summary().contains("检查 0 次"));
    }

    /// `asked` 阶段（Pending）不能计入检查次数，也不能算拒绝
    #[tokio::test]
    async fn test_deny_stats_excludes_asked_phase() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        let asked = make_entry(
            OperationType::CommandExecute,
            "cargo build",
            RiskLevel::High,
            ApprovalResult::Pending,
        )
        .with_phase(ApprovalPhase::Asked);
        logger.log(asked).await;

        let decided = make_entry(
            OperationType::CommandExecute,
            "cargo build",
            RiskLevel::High,
            ApprovalResult::Denied {
                reason: "用户拒绝".into(),
            },
        )
        .with_phase(ApprovalPhase::Decided);
        logger.log(decided).await;

        let stats = logger.deny_stats();
        // total 只算 decided（1），而不是把 asked 也算成一次检查
        assert_eq!(stats.total, 1);
        assert_eq!(stats.denied, 1);
    }

    /// 审批阶段可过滤：asked 与 decided 共享 request id
    #[tokio::test]
    async fn test_query_by_approval_phase() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = AuditLogger::new(dir.path().to_path_buf());

        let asked = make_entry(
            OperationType::CommandExecute,
            "cargo build",
            RiskLevel::High,
            ApprovalResult::Pending,
        )
        .with_phase(ApprovalPhase::Asked);
        logger.log(asked).await;

        let decided = make_entry(
            OperationType::CommandExecute,
            "cargo build",
            RiskLevel::High,
            ApprovalResult::Approved,
        )
        .with_phase(ApprovalPhase::Decided)
        .with_decided_by("user");
        logger.log(decided).await;

        let only_asked = logger.query(AuditFilter {
            phase: Some(ApprovalPhase::Asked),
            ..Default::default()
        });
        assert_eq!(only_asked.len(), 1);
        assert!(matches!(only_asked[0].result, ApprovalResult::Pending));

        let only_decided = logger.query(AuditFilter {
            phase: Some(ApprovalPhase::Decided),
            ..Default::default()
        });
        assert_eq!(only_decided.len(), 1);
        assert_eq!(only_decided[0].decided_by.as_deref(), Some("user"));
    }

    /// 旧审计日志（没有 phase / decided_by）仍可反序列化
    #[test]
    fn test_audit_entry_backward_compatible_deserialize() {
        let old = serde_json::json!({
            "id": "legacy-1",
            "timestamp": "2026-01-01T00:00:00Z",
            "operation": "FileRead",
            "target": "src/main.rs",
            "risk_level": "Low",
            "result": "Approved",
            "details": null
        });
        let entry: AuditEntry = serde_json::from_value(old).expect("旧日志必须可读");
        assert!(entry.approval_phase.is_none());
        assert!(entry.decided_by.is_none());
        assert!(entry.permission_request_id.is_none());
    }
}
