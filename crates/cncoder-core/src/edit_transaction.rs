// =============================================================================
// CnCoder Core - 多文件原子编辑事务
// =============================================================================
// 借鉴 Aider/Cursor 的多文件原子编辑能力：当 Agent 需要同时修改多个相互依赖的
// 文件时（如重命名一个被多处引用的函数），任何一个文件编辑失败都应回滚整个
// 操作，避免留下半成品状态。
//
// 实现策略：基于现有的 CheckpointManager 提供的事务语义
//   - begin:  创建检查点（保存受影响文件的当前状态），开启事务
//   - record: 记录事务内的编辑操作数（用于审计）
//   - commit: 标记事务完成，检查点保留以便后续 /rewind
//   - rollback: 调用 CheckpointManager.rewind() 恢复到事务开始前的状态
//
// 与 Claude Code 的 EditTransaction 对比：
//   ✅ 原子性（all-or-nothing）
//   ✅ 多文件协调
//   ✅ 失败自动回滚
//   ✅ 基于检查点，可中途回滚
// =============================================================================

use crate::checkpoint::{CheckpointManager, CheckpointTrigger};
use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use cncoder_tools::types::TransactionInfo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

/// 编辑事务状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionState {
    /// 已开始，未提交
    Active,
    /// 已提交（所有编辑成功保留）
    Committed,
    /// 已回滚（恢复到事务开始前的状态）
    RolledBack,
    /// 已超时或显式丢弃
    Abandoned,
    /// 回滚失败（磁盘状态可能不一致，需人工介入）
    Failed,
}

impl TransactionState {
    pub fn as_str(&self) -> &'static str {
        match self {
            TransactionState::Active => "active",
            TransactionState::Committed => "committed",
            TransactionState::RolledBack => "rolled_back",
            TransactionState::Abandoned => "abandoned",
            TransactionState::Failed => "failed",
        }
    }
}

/// 编辑事务元数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditTransaction {
    /// 事务 ID
    pub id: String,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
    /// 事务描述（如 "重构 UserService 并更新调用方"）
    pub description: String,
    /// 事务状态
    pub state: TransactionState,
    /// 该事务覆盖的文件列表（事务开始时声明的，用于创建检查点）
    pub affected_files: Vec<String>,
    /// 关联的检查点 ID（事务开始时创建）
    pub checkpoint_id: Option<String>,
    /// 事务内已执行的编辑操作数
    pub operations: usize,
    /// 失败原因（如有）
    pub failure_reason: Option<String>,
}

/// 编辑事务管理器
///
/// 基于检查点系统实现多文件原子编辑事务。
///
/// 典型用法：
/// ```ignore
/// let tx_id = manager.begin("重构 User 服务".to_string(), vec!["src/user.rs".into()]).await?;
/// // 执行多个 edit_file 调用...
/// manager.record_operation(&tx_id).await?;
/// // 全部成功 → 提交
/// manager.commit(&tx_id).await?;
/// // 或任一失败 → 回滚
/// manager.rollback(&tx_id).await?;
/// ```
pub struct EditTransactionManager {
    /// 关联的检查点管理器（CheckpointManager 内部已使用 Mutex，无需再包一层 async Mutex）
    checkpoint: Arc<CheckpointManager>,
    /// 事务表（事务 ID → 事务元数据）
    transactions: Arc<Mutex<HashMap<String, EditTransaction>>>,
}

impl EditTransactionManager {
    /// 创建事务管理器
    pub fn new(checkpoint: Arc<CheckpointManager>) -> Self {
        Self {
            checkpoint,
            transactions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 开始一个新的事务
    ///
    /// # 参数
    /// - `description`: 事务描述
    /// - `affected_files`: 受影响的文件路径列表（相对于项目根目录）
    ///
    /// # 返回
    /// 新创建的事务 ID
    ///
    /// # 流程
    /// 1. 生成事务 ID
    /// 2. 调用 CheckpointManager 创建检查点（保存文件当前状态）
    /// 3. 记录事务元数据
    pub async fn begin(
        &self,
        description: String,
        affected_files: Vec<String>,
    ) -> CoreResult<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        // 创建检查点（保存事务开始前的文件状态）
        // CheckpointManager 内部已做同步保护，此处直接调用异步方法，不持外部锁跨 await
        let cp_id = self
            .checkpoint
            .create_checkpoint(
                CheckpointTrigger::Manual,
                format!("事务开始: {}", description),
                affected_files.clone(),
                &[],
            )
            .await?;

        let tx = EditTransaction {
            id: id.clone(),
            created_at: now,
            updated_at: now,
            description,
            state: TransactionState::Active,
            affected_files,
            checkpoint_id: Some(cp_id),
            operations: 0,
            failure_reason: None,
        };

        self.transactions
            .lock()
            .await
            .insert(id.clone(), tx);
        Ok(id)
    }

    /// 记录事务内的一个编辑操作
    ///
    /// 在事务活跃期间，每次成功执行一个编辑工具后调用，递增操作计数。
    pub async fn record_operation(&self, tx_id: &str) -> CoreResult<()> {
        let mut txs = self.transactions.lock().await;
        let tx = txs
            .get_mut(tx_id)
            .ok_or_else(|| CoreError::Internal(format!("事务不存在: {}", tx_id)))?;
        if tx.state != TransactionState::Active {
            return Err(CoreError::Internal(format!(
                "事务状态不是 active（当前: {}），无法记录操作",
                tx.state.as_str()
            )));
        }
        tx.operations += 1;
        tx.updated_at = Utc::now();
        Ok(())
    }

    /// 提交事务
    ///
    /// 标记事务完成，所有编辑保留。检查点保留以便后续 `/rewind`。
    pub async fn commit(&self, tx_id: &str) -> CoreResult<EditTransaction> {
        let mut txs = self.transactions.lock().await;
        let tx = txs
            .get_mut(tx_id)
            .ok_or_else(|| CoreError::Internal(format!("事务不存在: {}", tx_id)))?;
        if tx.state != TransactionState::Active {
            return Err(CoreError::Internal(format!(
                "事务状态不是 active（当前: {}），无法提交",
                tx.state.as_str()
            )));
        }
        tx.state = TransactionState::Committed;
        tx.updated_at = Utc::now();
        Ok(txs.get(tx_id).cloned().unwrap())
    }

    /// 回滚事务
    ///
    /// 调用 CheckpointManager.rewind() 恢复到事务开始前的文件状态。
    pub async fn rollback(&self, tx_id: &str) -> CoreResult<EditTransaction> {
        // 先取出事务信息和检查点 ID（不修改状态，等回滚成功后再改）
        let (checkpoint_id, _) = {
            let txs = self.transactions.lock().await;
            let tx = txs
                .get(tx_id)
                .ok_or_else(|| CoreError::Internal(format!("事务不存在: {}", tx_id)))?;
            if tx.state != TransactionState::Active {
                return Err(CoreError::Internal(format!(
                    "事务状态不是 active（当前: {}），无法回滚",
                    tx.state.as_str()
                )));
            }
            (tx.checkpoint_id.clone(), tx.clone())
        };

        // 执行回滚（CheckpointManager 内部已做同步保护，无需外部锁）
        // R1.3a: 若 rewind 失败，事务状态被标记为 Failed（而非保持 Active），
        // 因为 rewind 失败意味着磁盘状态可能不一致，不应再允许重试 rollback
        // （rollback 要求 Active 状态，Failed 会被拒绝，强制人工介入）。
        if let Some(cp_id) = checkpoint_id {
            if let Err(e) = self.checkpoint.rewind(&cp_id).await {
                // 回滚失败：标记 Failed 而非 RolledBack，保持状态与磁盘一致
                let mut txs = self.transactions.lock().await;
                if let Some(tx) = txs.get_mut(tx_id) {
                    tx.state = TransactionState::Failed;
                    tx.failure_reason = Some(format!("rollback 失败: {}", e));
                    tx.updated_at = Utc::now();
                }
                return Err(e);
            }
        }

        // 回滚成功后才标记为 RolledBack
        let mut txs = self.transactions.lock().await;
        if let Some(tx) = txs.get_mut(tx_id) {
            tx.state = TransactionState::RolledBack;
            tx.updated_at = Utc::now();
        }
        // R14-F4: 使用 ok_or_else 替代 unwrap，防止并发删除后 panic
        txs.get(tx_id)
            .cloned()
            .ok_or_else(|| CoreError::Internal(format!("事务不存在: {}", tx_id)))
    }

    /// 标记事务失败（记录失败原因，不自动回滚）
    ///
    /// 调用方应在捕获到编辑错误后调用此方法，然后决定是否调用 `rollback`。
    pub async fn mark_failed(
        &self,
        tx_id: &str,
        reason: String,
    ) -> CoreResult<EditTransaction> {
        let mut txs = self.transactions.lock().await;
        let tx = txs
            .get_mut(tx_id)
            .ok_or_else(|| CoreError::Internal(format!("事务不存在: {}", tx_id)))?;
        tx.failure_reason = Some(reason);
        tx.updated_at = Utc::now();
        Ok(txs.get(tx_id).cloned().unwrap())
    }

    /// 获取事务详情
    pub async fn get(&self, tx_id: &str) -> Option<EditTransaction> {
        self.transactions.lock().await.get(tx_id).cloned()
    }

    /// 列出所有活跃事务
    pub async fn list_active(&self) -> Vec<EditTransaction> {
        self.transactions
            .lock()
            .await
            .values()
            .filter(|t| t.state == TransactionState::Active)
            .cloned()
            .collect()
    }

    /// 列出所有事务（按创建时间倒序）
    pub async fn list_all(&self) -> Vec<EditTransaction> {
        let mut all: Vec<EditTransaction> =
            self.transactions.lock().await.values().cloned().collect();
        all.sort_by_key(|t| std::cmp::Reverse(t.created_at));
        all
    }

    /// 丢弃事务（不回滚，仅标记为 Abandoned）
    ///
    /// 适用于：事务超时、用户取消、检查点已被清理等无法回滚的场景。
    pub async fn abandon(&self, tx_id: &str) -> CoreResult<EditTransaction> {
        let mut txs = self.transactions.lock().await;
        let tx = txs
            .get_mut(tx_id)
            .ok_or_else(|| CoreError::Internal(format!("事务不存在: {}", tx_id)))?;
        tx.state = TransactionState::Abandoned;
        tx.updated_at = Utc::now();
        Ok(txs.get(tx_id).cloned().unwrap())
    }

    /// 获取活跃事务数量
    pub async fn active_count(&self) -> usize {
        self.transactions
            .lock()
            .await
            .values()
            .filter(|t| t.state == TransactionState::Active)
            .count()
    }
}

// =============================================================================
// EditTransactionCallback 实现
// =============================================================================

/// 编辑事务回调包装器
///
/// 实现 `cncoder_tools::types::EditTransactionCallback` trait，
/// 将工具层的回调请求转发到 `EditTransactionManager`。
/// 通过依赖倒置避免 cncoder-tools 对 cncoder-core 的循环依赖。
pub struct EditTransactionCallbackWrapper {
    manager: Arc<EditTransactionManager>,
}

impl EditTransactionCallbackWrapper {
    /// 从 `EditTransactionManager` 创建回调包装器
    pub fn new(manager: Arc<EditTransactionManager>) -> Self {
        Self { manager }
    }

    /// 将 `EditTransaction` 转换为工具层的 `TransactionInfo`
    fn to_info(tx: &EditTransaction) -> TransactionInfo {
        TransactionInfo {
            id: tx.id.clone(),
            description: tx.description.clone(),
            state: tx.state.as_str().to_string(),
            affected_files: tx.affected_files.clone(),
            operations: tx.operations,
            failure_reason: tx.failure_reason.clone(),
            checkpoint_id: tx.checkpoint_id.clone(),
        }
    }
}

#[async_trait::async_trait]
impl cncoder_tools::types::EditTransactionCallback for EditTransactionCallbackWrapper {
    async fn begin_transaction(
        &self,
        description: &str,
        affected_files: Vec<String>,
    ) -> Result<String, String> {
        self.manager
            .begin(description.to_string(), affected_files)
            .await
            .map_err(|e| e.to_string())
    }

    async fn record_operation(&self, tx_id: &str) -> Result<(), String> {
        self.manager
            .record_operation(tx_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn commit_transaction(
        &self,
        tx_id: &str,
    ) -> Result<TransactionInfo, String> {
        self.manager
            .commit(tx_id)
            .await
            .map(|tx| Self::to_info(&tx))
            .map_err(|e| e.to_string())
    }

    async fn rollback_transaction(
        &self,
        tx_id: &str,
    ) -> Result<TransactionInfo, String> {
        self.manager
            .rollback(tx_id)
            .await
            .map(|tx| Self::to_info(&tx))
            .map_err(|e| e.to_string())
    }

    async fn get_transaction(&self, tx_id: &str) -> Option<TransactionInfo> {
        self.manager
            .get(tx_id)
            .await
            .map(|tx| Self::to_info(&tx))
    }

    async fn list_active_transactions(&self) -> Vec<TransactionInfo> {
        self.manager
            .list_active()
            .await
            .iter()
            .map(Self::to_info)
            .collect()
    }

    async fn list_all_transactions(&self) -> Vec<TransactionInfo> {
        self.manager
            .list_all()
            .await
            .iter()
            .map(Self::to_info)
            .collect()
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 创建测试用的事务管理器
    ///
    /// 返回 `(project_dir, storage_dir, manager)`：必须保留两个 TempDir 直到测试结束，
    /// 否则目录会被提前删除导致检查点写入失败。
    async fn create_test_manager() -> (TempDir, TempDir, EditTransactionManager) {
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let manager = CheckpointManager::new(
            project_dir.path().to_path_buf(),
            storage_dir.path().to_path_buf(),
            50,
        )
        .unwrap();
        let tx_manager = EditTransactionManager::new(Arc::new(manager));
        (project_dir, storage_dir, tx_manager)
    }

    #[tokio::test]
    async fn test_begin_transaction() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试事务".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        assert!(!tx_id.is_empty());

        let tx = manager.get(&tx_id).await.unwrap();
        assert_eq!(tx.description, "测试事务");
        assert_eq!(tx.state, TransactionState::Active);
        assert_eq!(tx.affected_files, vec!["a.rs".to_string()]);
        assert_eq!(tx.operations, 0);
        assert!(tx.checkpoint_id.is_some());
    }

    #[tokio::test]
    async fn test_record_operation() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();

        manager.record_operation(&tx_id).await.unwrap();
        manager.record_operation(&tx_id).await.unwrap();

        let tx = manager.get(&tx_id).await.unwrap();
        assert_eq!(tx.operations, 2);
    }

    #[tokio::test]
    async fn test_record_operation_on_nonexistent_tx() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let result = manager.record_operation("nonexistent").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_record_operation_after_commit() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        manager.commit(&tx_id).await.unwrap();

        let result = manager.record_operation(&tx_id).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_commit_transaction() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("提交测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        manager.record_operation(&tx_id).await.unwrap();

        let tx = manager.commit(&tx_id).await.unwrap();
        assert_eq!(tx.state, TransactionState::Committed);
        assert_eq!(tx.operations, 1);
    }

    #[tokio::test]
    async fn test_commit_nonexistent() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let result = manager.commit("nonexistent").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_double_commit() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        manager.commit(&tx_id).await.unwrap();
        let result = manager.commit(&tx_id).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_rollback_restores_files() {
        let (project_dir, _storage_dir, manager) = create_test_manager().await;

        // 创建文件并开始事务
        let file = project_dir.path().join("a.rs");
        tokio::fs::write(&file, "原始内容").await.unwrap();

        let tx_id = manager
            .begin("回滚测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();

        // 修改文件
        tokio::fs::write(&file, "修改后内容").await.unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&file).await.unwrap(),
            "修改后内容"
        );

        // 回滚
        let tx = manager.rollback(&tx_id).await.unwrap();
        assert_eq!(tx.state, TransactionState::RolledBack);

        // 验证文件已恢复
        assert_eq!(
            tokio::fs::read_to_string(&file).await.unwrap(),
            "原始内容"
        );
    }

    #[tokio::test]
    async fn test_rollback_after_commit_fails() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        manager.commit(&tx_id).await.unwrap();
        let result = manager.rollback(&tx_id).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mark_failed() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        let tx = manager
            .mark_failed(&tx_id, "edit_file 失败: 行号越界".to_string())
            .await
            .unwrap();
        assert_eq!(tx.failure_reason, Some("edit_file 失败: 行号越界".to_string()));
        // 仍可回滚（状态仍是 Active）
        assert_eq!(tx.state, TransactionState::Active);
    }

    #[tokio::test]
    async fn test_abandon() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let tx_id = manager
            .begin("测试".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        let tx = manager.abandon(&tx_id).await.unwrap();
        assert_eq!(tx.state, TransactionState::Abandoned);
    }

    #[tokio::test]
    async fn test_list_active() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let id1 = manager
            .begin("事务1".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        let id2 = manager
            .begin("事务2".to_string(), vec!["b.rs".to_string()])
            .await
            .unwrap();
        manager.commit(&id1).await.unwrap();

        let active = manager.list_active().await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id2);
        assert_eq!(manager.active_count().await, 1);
    }

    #[tokio::test]
    async fn test_list_all_sorted_by_created_at_desc() {
        let (_project_dir, _storage_dir, manager) = create_test_manager().await;
        let id1 = manager
            .begin("事务1".to_string(), vec!["a.rs".to_string()])
            .await
            .unwrap();
        // 短暂等待确保 created_at 不同
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        let id2 = manager
            .begin("事务2".to_string(), vec!["b.rs".to_string()])
            .await
            .unwrap();

        let all = manager.list_all().await;
        assert_eq!(all.len(), 2);
        // 倒序：最新创建的在前
        assert_eq!(all[0].id, id2);
        assert_eq!(all[1].id, id1);
    }

    #[tokio::test]
    async fn test_multi_file_atomic_rollback() {
        let (project_dir, _storage_dir, manager) = create_test_manager().await;

        // 创建 3 个文件
        let file1 = project_dir.path().join("a.rs");
        let file2 = project_dir.path().join("b.rs");
        let file3 = project_dir.path().join("c.rs");
        tokio::fs::write(&file1, "内容 A").await.unwrap();
        tokio::fs::write(&file2, "内容 B").await.unwrap();
        tokio::fs::write(&file3, "内容 C").await.unwrap();

        // 开始事务
        let tx_id = manager
            .begin(
                "多文件重构".to_string(),
                vec!["a.rs".to_string(), "b.rs".to_string(), "c.rs".to_string()],
            )
            .await
            .unwrap();

        // 模拟 3 个文件都被修改（其中第 3 个失败）
        tokio::fs::write(&file1, "新内容 A").await.unwrap();
        manager.record_operation(&tx_id).await.unwrap();

        tokio::fs::write(&file2, "新内容 B").await.unwrap();
        manager.record_operation(&tx_id).await.unwrap();

        // 第 3 个文件编辑失败 → 标记失败并回滚
        manager
            .mark_failed(&tx_id, "c.rs 第 5 行不存在".to_string())
            .await
            .unwrap();
        manager.rollback(&tx_id).await.unwrap();

        // 验证所有文件都恢复到事务开始前的状态
        assert_eq!(tokio::fs::read_to_string(&file1).await.unwrap(), "内容 A");
        assert_eq!(tokio::fs::read_to_string(&file2).await.unwrap(), "内容 B");
        assert_eq!(tokio::fs::read_to_string(&file3).await.unwrap(), "内容 C");
    }
}
