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
    /// 动作分级（借鉴 jcode `safety::ActionTier`）
    ///
    /// 记录该操作是被自动放行（AutoAllowed）还是需要审批（RequiresPermission），
    /// 便于审计分析权限策略的有效性。
    /// 使用 `#[serde(default)]` 保持与旧日志文件的向后兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_tier: Option<ActionTier>,
    /// 权限审批请求 ID（关联 PermissionRequest.id，便于追踪审批流程）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_request_id: Option<String>,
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

impl AuditLogger {
    pub fn new(log_dir: PathBuf) -> Self {
        // 确保日志目录存在
        let log_file = log_dir.join("sandbox_audit.jsonl");
        Self {
            log_file,
            recent_entries: VecDeque::with_capacity(DEFAULT_MAX_ENTRIES),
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
            max_entries,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    /// 记录操作
    pub async fn log(&mut self, entry: AuditEntry) {
        tracing::info!(
            "[AUDIT] {}: {:?} {} -> {:?}",
            entry.timestamp,
            entry.operation,
            entry.target,
            entry.result
        );

        // 添加到内存
        if self.recent_entries.len() >= self.max_entries {
            self.recent_entries.pop_front();
        }
        self.recent_entries.push_back(entry);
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
        }
    }

    /// 创建一条审计日志（完整版本，包含 action_tier 和 permission_request_id）
    ///
    /// 借鉴 jcode 的审计日志设计：记录动作分级和审批请求 ID，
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

                // 只看被拒绝的操作
                if filter.denied_only && entry.result.is_allowed() {
                    return false;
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

    /// 持久化日志到磁盘（JSONL 格式：每行一个 JSON 对象）
    ///
    /// 写入前检查文件大小，超过 `max_file_bytes` 时自动轮转：
    /// `sandbox_audit.jsonl` → `sandbox_audit.jsonl.1` → `sandbox_audit.jsonl.2` → ...（最多保留 3 个轮转文件）
    pub async fn flush(&self) -> SandboxResult<()> {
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

        // 将内存中的条目追加写入文件
        let mut lines = String::new();
        for entry in &self.recent_entries {
            let json = serde_json::to_string(entry)
                .map_err(|e| SandboxError::AuditError(format!("序列化日志条目失败: {}", e)))?;
            lines.push_str(&json);
            lines.push('\n');
        }

        if !lines.is_empty() {
            // 使用追加模式写入，避免覆盖磁盘上已有的历史审计条目
            // （recent_entries 是有上限的环形缓冲，旧条目被驱逐后若用 write 覆盖会丢失）
            use tokio::fs::OpenOptions;
            use tokio::io::AsyncWriteExt;
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_file)
                .await
                .map_err(|e| SandboxError::AuditError(format!("打开日志文件失败: {}", e)))?;
            file.write_all(lines.as_bytes())
                .await
                .map_err(|e| SandboxError::AuditError(format!("写入日志文件失败: {}", e)))?;
        }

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

        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            match serde_json::from_str::<AuditEntry>(line) {
                Ok(entry) => {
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
}
