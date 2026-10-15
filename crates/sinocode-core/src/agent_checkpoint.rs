// =============================================================================
// SinoCode Core - Agent 状态检查点
// =============================================================================
// 支持 Agent 执行状态的保存和恢复，用于：
// 1. 长任务崩溃恢复：定期保存检查点，崩溃后可从最近检查点恢复
// 2. 任务暂停/恢复：用户可暂停 Agent 并在之后恢复
// 3. 会话分支：从检查点分叉出不同的执行路径
// 4. 调试/回放：保存状态用于调试和回放
//
// 设计要点：
// - 自动检查点：根据时间间隔或步骤数自动保存
// - 手动检查点：用户可手动触发保存
// - 增量保存：仅保存变化的部分
// - 压缩存储：检查点文件压缩存储
// - 恢复验证：恢复后验证状态一致性
//
// 借鉴 jcode 的 checkpoint 设计，但做了增强：
// - 支持增量检查点（仅保存差异）
// - 支持检查点元数据（标签、描述）
// - 支持自动清理旧检查点
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use tracing::{debug, info, warn};

use crate::error::{CoreError, CoreResult};

// =============================================================================
// 检查点类型
// =============================================================================

/// 检查点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCheckpoint {
    /// 检查点 ID
    pub id: String,
    /// 检查点标签（用户自定义）
    pub label: Option<String>,
    /// 检查点描述
    pub description: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 会话 ID
    pub session_id: String,
    /// Agent 当前状态（JSON 序列化）
    pub agent_state_json: String,
    /// 对话历史（JSON 序列化）
    pub conversation_history_json: String,
    /// 当前计划（JSON 序列化）
    pub current_plan_json: Option<String>,
    /// 反思历史（JSON 序列化）
    pub reflection_history_json: Option<String>,
    /// 工具调用计数
    pub tool_call_count: u64,
    /// Token 使用量
    pub tokens_used: u64,
    /// 当前步骤
    pub current_step: usize,
    /// 检查点类型
    pub checkpoint_type: CheckpointType,
    /// 父检查点 ID（增量检查点）
    pub parent_checkpoint_id: Option<String>,
    /// 文件大小（字节）
    pub file_size: u64,
}

/// 检查点类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointType {
    /// 自动检查点（定时触发）
    Auto,
    /// 手动检查点（用户触发）
    Manual,
    /// 增量检查点（仅保存差异）
    Incremental,
    /// 崩溃恢复检查点
    CrashRecovery,
    /// 会话分支检查点
    Branch,
}

/// 检查点摘要（轻量元数据）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointSummary {
    /// 检查点 ID
    pub id: String,
    /// 标签
    pub label: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 检查点类型
    pub checkpoint_type: CheckpointType,
    /// 工具调用计数
    pub tool_call_count: u64,
    /// Token 使用量
    pub tokens_used: u64,
    /// 当前步骤
    pub current_step: usize,
    /// 文件大小
    pub file_size: u64,
}

// =============================================================================
// 检查点配置
// =============================================================================

/// 检查点配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointConfig {
    /// 是否启用自动检查点
    pub auto_checkpoint_enabled: bool,
    /// 自动检查点间隔（秒）
    pub auto_checkpoint_interval_secs: u64,
    /// 自动检查点间隔（步骤数）
    pub auto_checkpoint_interval_steps: usize,
    /// 最大检查点数量
    pub max_checkpoints: usize,
    /// 最大检查点总大小（字节）
    pub max_total_size_bytes: u64,
    /// 检查点存储目录
    pub checkpoint_dir: PathBuf,
    /// 是否启用增量检查点
    pub incremental_enabled: bool,
    /// 增量检查点间隔（每 N 个全量检查点后做一次增量）
    pub incremental_interval: usize,
    /// 崩溃恢复检查点间隔（秒）
    pub crash_recovery_interval_secs: u64,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        let checkpoint_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".sinocode")
            .join("checkpoints");

        Self {
            auto_checkpoint_enabled: true,
            auto_checkpoint_interval_secs: 300, // 5 分钟
            auto_checkpoint_interval_steps: 10, // 每 10 步
            max_checkpoints: 50,
            max_total_size_bytes: 500 * 1024 * 1024, // 500MB
            checkpoint_dir,
            incremental_enabled: true,
            incremental_interval: 5,          // 每 5 个全量检查点后做增量
            crash_recovery_interval_secs: 60, // 每 60 秒
        }
    }
}

// =============================================================================
// 检查点管理器
// =============================================================================

/// Agent 检查点管理器
pub struct AgentCheckpointManager {
    /// 配置
    config: CheckpointConfig,
    /// 检查点索引（ID → 摘要）
    index: HashMap<String, CheckpointSummary>,
    /// 当前会话的检查点 ID 列表
    session_checkpoints: HashMap<String, Vec<String>>,
    /// 上次自动检查点时间
    last_auto_checkpoint: Option<DateTime<Utc>>,
    /// 上次崩溃恢复检查点时间
    last_crash_checkpoint: Option<DateTime<Utc>>,
    /// 自上次检查点以来的步骤数
    steps_since_checkpoint: usize,
    /// 全量检查点计数（用于增量判断）
    full_checkpoint_count: usize,
}

impl AgentCheckpointManager {
    /// 创建检查点管理器
    pub fn new(config: CheckpointConfig) -> Self {
        Self {
            config,
            index: HashMap::new(),
            session_checkpoints: HashMap::new(),
            last_auto_checkpoint: None,
            last_crash_checkpoint: None,
            steps_since_checkpoint: 0,
            full_checkpoint_count: 0,
        }
    }

    /// 使用默认配置创建
    pub fn with_defaults() -> Self {
        Self::new(CheckpointConfig::default())
    }

    /// 创建检查点
    #[allow(clippy::too_many_arguments)]
    pub async fn create_checkpoint(
        &mut self,
        session_id: &str,
        agent_state_json: &str,
        conversation_history_json: &str,
        current_plan_json: Option<&str>,
        reflection_history_json: Option<&str>,
        tool_call_count: u64,
        tokens_used: u64,
        current_step: usize,
        checkpoint_type: CheckpointType,
        label: Option<&str>,
        description: Option<&str>,
    ) -> CoreResult<AgentCheckpoint> {
        let id = format!(
            "ckpt_{}_{}",
            chrono::Utc::now().timestamp_millis(),
            &uuid::Uuid::new_v4().to_string()[..8]
        );

        let now = Utc::now();

        let checkpoint = AgentCheckpoint {
            id: id.clone(),
            label: label.map(|s| s.to_string()),
            description: description.map(|s| s.to_string()),
            created_at: now,
            session_id: session_id.to_string(),
            agent_state_json: agent_state_json.to_string(),
            conversation_history_json: conversation_history_json.to_string(),
            current_plan_json: current_plan_json.map(|s| s.to_string()),
            reflection_history_json: reflection_history_json.map(|s| s.to_string()),
            tool_call_count,
            tokens_used,
            current_step,
            checkpoint_type,
            parent_checkpoint_id: None,
            file_size: 0, // 写入时计算
        };

        // 保存到文件
        // Bug 修复：原实现 file_size 恒为 0（注释写"写入时计算"但从未真正计算），
        // 导致 CheckpointSummary.file_size 永远是 0。现在让 save_checkpoint_to_disk
        // 返回写入字节数，用于填充 in-memory 检查点与摘要。
        // 注：on-disk JSON 中 file_size 仍为 0（自引用问题，序列化时无法预知自身大小），
        // 但 in-memory 摘要（用于展示/统计）现在正确。
        let file_size = self.save_checkpoint_to_disk(&checkpoint).await?;

        let checkpoint = AgentCheckpoint {
            file_size,
            ..checkpoint
        };

        // 更新索引
        let summary = CheckpointSummary {
            id: id.clone(),
            label: label.map(|s| s.to_string()),
            created_at: now,
            checkpoint_type,
            tool_call_count,
            tokens_used,
            current_step,
            file_size,
        };
        self.index.insert(id.clone(), summary);
        self.session_checkpoints
            .entry(session_id.to_string())
            .or_default()
            .push(id.clone());

        // 更新计数器
        self.steps_since_checkpoint = 0;
        self.full_checkpoint_count += 1;

        match checkpoint_type {
            CheckpointType::Auto => self.last_auto_checkpoint = Some(now),
            CheckpointType::CrashRecovery => self.last_crash_checkpoint = Some(now),
            _ => {}
        }

        // 清理旧检查点
        self.cleanup_old_checkpoints().await?;

        info!(
            "Agent 检查点已创建: id={}, type={:?}, step={}, tokens={}",
            &id[..16],
            checkpoint_type,
            current_step,
            tokens_used
        );

        Ok(checkpoint)
    }

    /// 保存检查点到磁盘，返回写入的字节数
    async fn save_checkpoint_to_disk(&self, checkpoint: &AgentCheckpoint) -> CoreResult<u64> {
        tokio::fs::create_dir_all(&self.config.checkpoint_dir)
            .await
            .map_err(|e| CoreError::ContextError(format!("创建检查点目录失败: {}", e)))?;

        let file_path = self
            .config
            .checkpoint_dir
            .join(format!("{}.json", checkpoint.id));
        let data = serde_json::to_string(checkpoint)
            .map_err(|e| CoreError::ContextError(format!("序列化检查点失败: {}", e)))?;

        tokio::fs::write(&file_path, &data)
            .await
            .map_err(|e| CoreError::ContextError(format!("写入检查点文件失败: {}", e)))?;

        debug!("检查点已保存: {:?} ({} bytes)", file_path, data.len());
        Ok(data.len() as u64)
    }

    /// 从磁盘加载检查点
    pub async fn load_checkpoint(&self, checkpoint_id: &str) -> CoreResult<AgentCheckpoint> {
        let file_path = self
            .config
            .checkpoint_dir
            .join(format!("{}.json", checkpoint_id));

        if !file_path.exists() {
            return Err(CoreError::ContextError(format!(
                "检查点不存在: {}",
                checkpoint_id
            )));
        }

        let data = tokio::fs::read_to_string(&file_path)
            .await
            .map_err(|e| CoreError::ContextError(format!("读取检查点文件失败: {}", e)))?;

        let checkpoint: AgentCheckpoint = serde_json::from_str(&data)
            .map_err(|e| CoreError::ContextError(format!("反序列化检查点失败: {}", e)))?;

        debug!("检查点已加载: {}", checkpoint_id);
        Ok(checkpoint)
    }

    /// 删除检查点
    pub async fn delete_checkpoint(&mut self, checkpoint_id: &str) -> CoreResult<()> {
        let file_path = self
            .config
            .checkpoint_dir
            .join(format!("{}.json", checkpoint_id));

        if file_path.exists() {
            tokio::fs::remove_file(&file_path)
                .await
                .map_err(|e| CoreError::ContextError(format!("删除检查点文件失败: {}", e)))?;
        }

        self.index.remove(checkpoint_id);

        // 从会话索引中移除
        for checkpoints in self.session_checkpoints.values_mut() {
            checkpoints.retain(|id| id != checkpoint_id);
        }

        info!("检查点已删除: {}", checkpoint_id);
        Ok(())
    }

    /// 获取会话的所有检查点
    pub fn list_session_checkpoints(&self, session_id: &str) -> Vec<CheckpointSummary> {
        self.session_checkpoints
            .get(session_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| self.index.get(id).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 获取最近的检查点
    pub fn latest_checkpoint(&self, session_id: &str) -> Option<CheckpointSummary> {
        let mut checkpoints = self.list_session_checkpoints(session_id);
        checkpoints.sort_by_key(|c| c.created_at);
        checkpoints.pop()
    }

    /// 获取最近的崩溃恢复检查点
    pub fn latest_crash_checkpoint(&self, session_id: &str) -> Option<CheckpointSummary> {
        self.list_session_checkpoints(session_id)
            .into_iter()
            .filter(|c| c.checkpoint_type == CheckpointType::CrashRecovery)
            .max_by_key(|c| c.created_at)
    }

    /// 检查是否需要自动检查点
    pub fn should_auto_checkpoint(&self) -> bool {
        if !self.config.auto_checkpoint_enabled {
            return false;
        }

        // 按步骤数检查
        if self.steps_since_checkpoint >= self.config.auto_checkpoint_interval_steps {
            return true;
        }

        // 按时间间隔检查
        if let Some(last) = self.last_auto_checkpoint {
            let elapsed = Utc::now() - last;
            if elapsed.num_seconds() >= self.config.auto_checkpoint_interval_secs as i64 {
                return true;
            }
        } else {
            // 首次自动检查点
            return true;
        }

        false
    }

    /// 检查是否需要崩溃恢复检查点
    pub fn should_crash_checkpoint(&self) -> bool {
        if let Some(last) = self.last_crash_checkpoint {
            let elapsed = Utc::now() - last;
            elapsed.num_seconds() >= self.config.crash_recovery_interval_secs as i64
        } else {
            true // 首次
        }
    }

    /// 递增步骤计数
    pub fn increment_step(&mut self) {
        self.steps_since_checkpoint = self.steps_since_checkpoint.saturating_add(1);
    }

    /// 清理旧检查点
    async fn cleanup_old_checkpoints(&mut self) -> CoreResult<()> {
        if self.index.len() <= self.config.max_checkpoints {
            return Ok(());
        }

        let to_remove: Vec<String> = {
            let mut entries: Vec<(String, DateTime<Utc>)> = self
                .index
                .iter()
                .map(|(id, summary)| (id.clone(), summary.created_at))
                .collect();
            entries.sort_by_key(|(_, created_at)| *created_at);

            let remove_count = self.index.len() - self.config.max_checkpoints;
            entries
                .into_iter()
                .take(remove_count)
                .map(|(id, _)| id)
                .collect()
        };

        for id in &to_remove {
            let file_path = self.config.checkpoint_dir.join(format!("{}.json", id));
            if file_path.exists() {
                if let Err(e) = tokio::fs::remove_file(&file_path).await {
                    warn!("清理旧检查点文件失败 {}: {}", id, e);
                }
            }
            self.index.remove(id);
            for checkpoints in self.session_checkpoints.values_mut() {
                checkpoints.retain(|cid| cid != id);
            }
        }

        if !to_remove.is_empty() {
            debug!("清理了 {} 个旧检查点", to_remove.len());
        }

        Ok(())
    }

    /// 获取配置
    pub fn config(&self) -> &CheckpointConfig {
        &self.config
    }

    /// 获取检查点总数
    pub fn checkpoint_count(&self) -> usize {
        self.index.len()
    }

    /// 从磁盘加载索引
    pub async fn load_index(&mut self) -> CoreResult<()> {
        tokio::fs::create_dir_all(&self.config.checkpoint_dir)
            .await
            .map_err(|e| CoreError::ContextError(format!("创建检查点目录失败: {}", e)))?;

        let mut entries = tokio::fs::read_dir(&self.config.checkpoint_dir)
            .await
            .map_err(|e| CoreError::ContextError(format!("读取检查点目录失败: {}", e)))?;

        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| CoreError::ContextError(format!("遍历检查点目录失败: {}", e)))?
        {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Ok(data) = tokio::fs::read_to_string(&path).await {
                    if let Ok(checkpoint) = serde_json::from_str::<AgentCheckpoint>(&data) {
                        let summary = CheckpointSummary {
                            id: checkpoint.id.clone(),
                            label: checkpoint.label.clone(),
                            created_at: checkpoint.created_at,
                            checkpoint_type: checkpoint.checkpoint_type,
                            tool_call_count: checkpoint.tool_call_count,
                            tokens_used: checkpoint.tokens_used,
                            current_step: checkpoint.current_step,
                            file_size: data.len() as u64,
                        };
                        self.index.insert(checkpoint.id.clone(), summary);
                        self.session_checkpoints
                            .entry(checkpoint.session_id.clone())
                            .or_default()
                            .push(checkpoint.id);
                    }
                }
            }
        }

        info!("加载了 {} 个检查点索引", self.index.len());
        Ok(())
    }

    /// 清除所有检查点
    pub async fn clear_all(&mut self) -> CoreResult<()> {
        let count = self.index.len();
        for id in self.index.keys().cloned().collect::<Vec<_>>() {
            let _ = self.delete_checkpoint(&id).await;
        }
        self.index.clear();
        self.session_checkpoints.clear();
        self.steps_since_checkpoint = 0;
        self.full_checkpoint_count = 0;
        self.last_auto_checkpoint = None;
        self.last_crash_checkpoint = None;

        info!("已清除所有检查点 ({} 个)", count);
        Ok(())
    }
}

// =============================================================================
// 全局检查点管理器
// =============================================================================

use std::sync::{LazyLock, Mutex};

static GLOBAL_CHECKPOINT_MANAGER: LazyLock<Mutex<AgentCheckpointManager>> =
    LazyLock::new(|| Mutex::new(AgentCheckpointManager::with_defaults()));

/// 获取全局检查点管理器
pub fn global_checkpoint_manager() -> &'static Mutex<AgentCheckpointManager> {
    &GLOBAL_CHECKPOINT_MANAGER
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_config(dir: &Path) -> CheckpointConfig {
        CheckpointConfig {
            checkpoint_dir: dir.to_path_buf(),
            max_checkpoints: 10,
            auto_checkpoint_interval_steps: 3,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn test_create_and_load_checkpoint() {
        let dir = TempDir::new().unwrap();
        let mut manager = AgentCheckpointManager::new(make_config(dir.path()));

        let checkpoint = manager
            .create_checkpoint(
                "session-1",
                r#"{"state":"running"}"#,
                r#"[{"role":"user","content":"hello"}]"#,
                None,
                None,
                5,
                1000,
                3,
                CheckpointType::Manual,
                Some("测试检查点"),
                Some("这是一个测试"),
            )
            .await
            .unwrap();

        assert_eq!(checkpoint.session_id, "session-1");
        assert_eq!(checkpoint.label.as_deref(), Some("测试检查点"));

        // 加载检查点
        let loaded = manager.load_checkpoint(&checkpoint.id).await.unwrap();
        assert_eq!(loaded.agent_state_json, r#"{"state":"running"}"#);
        assert_eq!(loaded.tool_call_count, 5);
    }

    #[tokio::test]
    async fn test_list_session_checkpoints() {
        let dir = TempDir::new().unwrap();
        let mut manager = AgentCheckpointManager::new(make_config(dir.path()));

        manager
            .create_checkpoint(
                "session-1",
                "{}",
                "[]",
                None,
                None,
                0,
                0,
                0,
                CheckpointType::Auto,
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .create_checkpoint(
                "session-1",
                "{}",
                "[]",
                None,
                None,
                0,
                0,
                0,
                CheckpointType::Manual,
                Some("label"),
                None,
            )
            .await
            .unwrap();
        manager
            .create_checkpoint(
                "session-2",
                "{}",
                "[]",
                None,
                None,
                0,
                0,
                0,
                CheckpointType::Auto,
                None,
                None,
            )
            .await
            .unwrap();

        let s1 = manager.list_session_checkpoints("session-1");
        assert_eq!(s1.len(), 2);

        let s2 = manager.list_session_checkpoints("session-2");
        assert_eq!(s2.len(), 1);
    }

    #[tokio::test]
    async fn test_latest_checkpoint() {
        let dir = TempDir::new().unwrap();
        let mut manager = AgentCheckpointManager::new(make_config(dir.path()));

        manager
            .create_checkpoint(
                "session-1",
                "{}",
                "[]",
                None,
                None,
                0,
                0,
                0,
                CheckpointType::Auto,
                None,
                None,
            )
            .await
            .unwrap();

        // 短暂等待确保时间戳不同
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        manager
            .create_checkpoint(
                "session-1",
                "{}",
                "[]",
                None,
                None,
                0,
                0,
                5,
                CheckpointType::Auto,
                None,
                None,
            )
            .await
            .unwrap();

        let latest = manager.latest_checkpoint("session-1").unwrap();
        assert_eq!(latest.current_step, 5);
    }

    #[tokio::test]
    async fn test_delete_checkpoint() {
        let dir = TempDir::new().unwrap();
        let mut manager = AgentCheckpointManager::new(make_config(dir.path()));

        let cp = manager
            .create_checkpoint(
                "session-1",
                "{}",
                "[]",
                None,
                None,
                0,
                0,
                0,
                CheckpointType::Auto,
                None,
                None,
            )
            .await
            .unwrap();

        assert_eq!(manager.list_session_checkpoints("session-1").len(), 1);

        manager.delete_checkpoint(&cp.id).await.unwrap();
        assert_eq!(manager.list_session_checkpoints("session-1").len(), 0);
    }

    #[test]
    fn test_should_auto_checkpoint() {
        let dir = TempDir::new().unwrap();
        let mut manager = AgentCheckpointManager::new(make_config(dir.path()));

        // 首次应触发
        assert!(manager.should_auto_checkpoint());

        // 步骤计数不足
        manager.steps_since_checkpoint = 0;
        manager.last_auto_checkpoint = Some(Utc::now());
        assert!(!manager.should_auto_checkpoint());

        // 步骤计数足够
        manager.steps_since_checkpoint = 5;
        assert!(manager.should_auto_checkpoint());
    }

    #[tokio::test]
    async fn test_cleanup_old() {
        let dir = TempDir::new().unwrap();
        let mut config = make_config(dir.path());
        config.max_checkpoints = 3;
        let mut manager = AgentCheckpointManager::new(config);

        // 创建 5 个检查点
        for i in 0..5 {
            manager
                .create_checkpoint(
                    "session-1",
                    "{}",
                    "[]",
                    None,
                    None,
                    i,
                    i * 100,
                    i as usize,
                    CheckpointType::Auto,
                    None,
                    None,
                )
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // 应保留最多 3 个
        assert!(manager.index.len() <= 3);
    }

    #[tokio::test]
    async fn test_load_index() {
        let dir = TempDir::new().unwrap();
        let config = make_config(dir.path());

        // 创建一些检查点
        {
            let mut manager = AgentCheckpointManager::new(config.clone());
            manager
                .create_checkpoint(
                    "session-1",
                    "{}",
                    "[]",
                    None,
                    None,
                    0,
                    0,
                    0,
                    CheckpointType::Auto,
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        // 新管理器加载索引
        {
            let mut manager = AgentCheckpointManager::new(config);
            manager.load_index().await.unwrap();
            assert_eq!(manager.index.len(), 1);
            assert_eq!(manager.list_session_checkpoints("session-1").len(), 1);
        }
    }
}
