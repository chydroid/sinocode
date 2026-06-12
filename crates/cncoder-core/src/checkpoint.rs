// =============================================================================
// CnCoder Core - 检查点/回滚系统
// =============================================================================
// 参考 Claude Code 的 Checkpoint 架构，实现文件修改前的自动检查点创建
// 和通过 /rewind 命令回滚到任意检查点的功能。
//
// 设计要点：
//   1. 每次文件修改前自动创建检查点，保存文件内容和对话历史
//   2. 检查点独立于子代理，存储在本地磁盘
//   3. 支持回滚到任意检查点，恢复文件内容和对话历史
//   4. 检查点创建不影响主流程性能（异步写入）
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use cncoder_tools::types::CheckpointCallback;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use tracing::{debug, info, warn};
use uuid::Uuid;

/// 检查点元数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointMeta {
    /// 检查点 ID
    pub id: String,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 触发原因
    pub trigger: CheckpointTrigger,
    /// 描述（如 "修改了 src/main.rs"）
    pub description: String,
    /// 受影响的文件列表
    pub affected_files: Vec<String>,
    /// 对话历史长度（消息数）
    pub message_count: usize,
    /// 关联的子代理 ID（如果有）
    pub subagent_id: Option<String>,
}

/// 检查点触发原因
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointTrigger {
    /// 文件创建
    FileCreated,
    /// 文件修改
    FileModified,
    /// 文件删除
    FileDeleted,
    /// 命令执行
    CommandExecuted,
    /// 手动创建
    Manual,
    /// 子代理开始前
    SubagentStart,
    /// 上下文压缩前
    PreCompaction,
}

/// 文件快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSnapshot {
    /// 文件路径（相对于项目根目录）
    pub path: String,
    /// 文件内容（None 表示文件不存在）
    pub content: Option<String>,
    /// 文件哈希（SHA-256）
    pub hash: Option<String>,
}

/// 检查点数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    /// 元数据
    pub meta: CheckpointMeta,
    /// 文件快照
    pub file_snapshots: Vec<FileSnapshot>,
    /// 对话历史快照（序列化的 ChatMessage 列表）
    pub conversation_snapshot: Vec<serde_json::Value>,
}

/// 回滚结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindResult {
    /// 回滚到的检查点 ID
    pub checkpoint_id: String,
    /// 恢复的文件列表
    pub restored_files: Vec<String>,
    /// 删除的文件列表（检查点后新建的文件）
    pub deleted_files: Vec<String>,
    /// 对话历史恢复到的消息数
    pub restored_message_count: usize,
}

/// 默认最大检查点数量
const DEFAULT_MAX_CHECKPOINTS: usize = 50;

/// 检查点索引文件名
const INDEX_FILE_NAME: &str = "index.json";

// =============================================================================
// 检查点管理器
// =============================================================================

/// 检查点管理器
///
/// 负责检查点的创建、存储、回滚和清理。
/// 检查点存储在 `~/.cncoder/checkpoints/{project_hash}/` 目录下，
/// 每个检查点保存为独立的 JSON 文件，索引文件记录所有检查点的元数据。
pub struct CheckpointManager {
    /// 检查点存储目录
    storage_dir: PathBuf,
    /// 项目根目录
    project_root: PathBuf,
    /// 检查点索引（内存缓存）
    index: Vec<CheckpointMeta>,
    /// 最大检查点数量
    max_checkpoints: usize,
}

impl CheckpointManager {
    /// 创建检查点管理器
    ///
    /// # 参数
    /// - `project_root`: 项目根目录路径
    /// - `storage_dir`: 检查点存储目录路径
    /// - `max_checkpoints`: 最大检查点数量
    pub fn new(project_root: PathBuf, storage_dir: PathBuf, max_checkpoints: usize) -> CoreResult<Self> {
        // 确保存储目录存在
        std::fs::create_dir_all(&storage_dir).map_err(|e| {
            CoreError::Internal(format!("创建检查点存储目录失败: {}", e))
        })?;

        // 加载已有索引
        let index = Self::load_index(&storage_dir)?;

        info!(
            "检查点管理器初始化完成，存储目录: {:?}，已有检查点: {}",
            storage_dir, index.len()
        );

        Ok(Self {
            storage_dir,
            project_root,
            index,
            max_checkpoints,
        })
    }

    /// 使用默认路径创建检查点管理器
    ///
    /// 默认存储路径: `~/.cncoder/checkpoints/{project_hash}/`
    /// 其中 project_hash 为项目根目录 SHA-256 哈希的前 8 位。
    pub fn default_path(project_root: PathBuf) -> CoreResult<Self> {
        let project_hash = Self::compute_project_hash(&project_root);
        let storage_dir = dirs::home_dir()
            .ok_or_else(|| CoreError::Internal("无法获取用户主目录".to_string()))?
            .join(".cncoder")
            .join("checkpoints")
            .join(&project_hash);

        Self::new(project_root, storage_dir, DEFAULT_MAX_CHECKPOINTS)
    }

    /// 使用默认路径和自定义最大检查点数量创建
    pub fn with_max_checkpoints(project_root: PathBuf, max_checkpoints: usize) -> CoreResult<Self> {
        let project_hash = Self::compute_project_hash(&project_root);
        let storage_dir = dirs::home_dir()
            .ok_or_else(|| CoreError::Internal("无法获取用户主目录".to_string()))?
            .join(".cncoder")
            .join("checkpoints")
            .join(&project_hash);

        Self::new(project_root, storage_dir, max_checkpoints)
    }

    /// 创建检查点
    ///
    /// 在文件修改前调用，保存受影响文件的当前内容和对话历史。
    /// 检查点创建是异步的，不影响主流程性能。
    ///
    /// # 参数
    /// - `trigger`: 触发原因
    /// - `description`: 检查点描述
    /// - `affected_files`: 受影响的文件路径列表（相对于项目根目录）
    /// - `conversation`: 当前对话历史的序列化表示
    ///
    /// # 返回
    /// 新创建的检查点 ID
    pub async fn create_checkpoint(
        &mut self,
        trigger: CheckpointTrigger,
        description: String,
        affected_files: Vec<String>,
        conversation: &[serde_json::Value],
    ) -> CoreResult<String> {
        let checkpoint_id = Uuid::new_v4().to_string();
        let created_at = Utc::now();

        // 为受影响的文件创建快照
        let mut file_snapshots = Vec::with_capacity(affected_files.len());
        for file_path in &affected_files {
            let full_path = match Self::validate_path_within_root(file_path, &self.project_root) {
                Ok(p) => p,
                Err(e) => {
                    warn!("文件路径验证失败 {}: {}", file_path, e);
                    file_snapshots.push(FileSnapshot {
                        path: file_path.clone(),
                        content: None,
                        hash: None,
                    });
                    continue;
                }
            };
            let snapshot = Self::snapshot_file(&full_path).await;
            match snapshot {
                Ok(s) => {
                    file_snapshots.push(FileSnapshot {
                        path: file_path.clone(),
                        content: s.content,
                        hash: s.hash,
                    });
                }
                Err(e) => {
                    // 快照失败不阻断主流程，记录警告
                    warn!("文件快照失败 {}: {}", file_path, e);
                    file_snapshots.push(FileSnapshot {
                        path: file_path.clone(),
                        content: None,
                        hash: None,
                    });
                }
            }
        }

        let meta = CheckpointMeta {
            id: checkpoint_id.clone(),
            created_at,
            trigger,
            description,
            affected_files: affected_files.clone(),
            message_count: conversation.len(),
            subagent_id: None,
        };

        let checkpoint = Checkpoint {
            meta: meta.clone(),
            file_snapshots,
            conversation_snapshot: conversation.to_vec(),
        };

        // 异步写入检查点文件
        self.save_checkpoint(&checkpoint).await?;

        // 更新索引
        self.index.push(meta);
        self.save_index()?;

        // 如果超过最大检查点数量，清理最旧的
        if self.index.len() > self.max_checkpoints {
            self.cleanup().await?;
        }

        debug!("检查点已创建: {} ({})", checkpoint_id, self.index.last().unwrap().description);
        Ok(checkpoint_id)
    }

    /// 回滚到指定检查点
    ///
    /// 恢复检查点中保存的文件内容和对话历史。
    /// 对于检查点后新建的文件（快照中标记为不存在的），会将其删除。
    ///
    /// # 参数
    /// - `checkpoint_id`: 目标检查点 ID
    ///
    /// # 返回
    /// 回滚结果，包含恢复和删除的文件列表
    pub async fn rewind(&self, checkpoint_id: &str) -> CoreResult<RewindResult> {
        let checkpoint = self.load_checkpoint(checkpoint_id).await?;

        let mut restored_files = Vec::new();
        let mut deleted_files = Vec::new();

        // 恢复文件快照
        for snapshot in &checkpoint.file_snapshots {
            match &snapshot.content {
                Some(_content) => {
                    // 文件在快照中存在，恢复内容
                    match Self::restore_file(snapshot, &self.project_root).await {
                        Ok(()) => {
                            restored_files.push(snapshot.path.clone());
                        }
                        Err(e) => {
                            warn!("恢复文件失败 {}: {}", snapshot.path, e);
                        }
                    }
                }
                None => {
                    // 快照中文件不存在，如果当前文件存在则删除
                    let full_path = match Self::validate_path_within_root(&snapshot.path, &self.project_root) {
                        Ok(p) => p,
                        Err(e) => {
                            warn!("文件路径验证失败 {}: {}", snapshot.path, e);
                            continue;
                        }
                    };
                    if full_path.exists() {
                        match tokio::fs::remove_file(&full_path).await {
                            Ok(()) => {
                                deleted_files.push(snapshot.path.clone());
                                info!("删除检查点后新建的文件: {}", snapshot.path);
                            }
                            Err(e) => {
                                warn!("删除文件失败 {}: {}", snapshot.path, e);
                            }
                        }
                    }
                }
            }
        }

        info!(
            "回滚完成: 恢复 {} 个文件，删除 {} 个文件",
            restored_files.len(),
            deleted_files.len()
        );

        Ok(RewindResult {
            checkpoint_id: checkpoint_id.to_string(),
            restored_files,
            deleted_files,
            restored_message_count: checkpoint.meta.message_count,
        })
    }

    /// 回滚到上一个检查点
    pub async fn rewind_last(&self) -> CoreResult<RewindResult> {
        let last_id = self
            .index
            .last()
            .map(|m| m.id.clone())
            .ok_or_else(|| CoreError::Internal("没有可用的检查点".to_string()))?;

        self.rewind(&last_id).await
    }

    /// 列出所有检查点
    pub fn list_checkpoints(&self) -> &[CheckpointMeta] {
        &self.index
    }

    /// 获取检查点详情
    pub async fn get_checkpoint(&self, id: &str) -> CoreResult<Checkpoint> {
        self.load_checkpoint(id).await
    }

    /// 清理旧检查点
    ///
    /// 保留最近 max_checkpoints 个检查点，删除更早的。
    /// 返回删除的检查点数量。
    pub async fn cleanup(&mut self) -> CoreResult<usize> {
        if self.index.len() <= self.max_checkpoints {
            return Ok(0);
        }

        let remove_count = self.index.len() - self.max_checkpoints;
        let to_remove: Vec<CheckpointMeta> = self.index.drain(..remove_count).collect();

        for meta in &to_remove {
            let checkpoint_path = self.storage_dir.join(format!("{}.json", meta.id));
            if checkpoint_path.exists() {
                if let Err(e) = tokio::fs::remove_file(&checkpoint_path).await {
                    warn!("删除检查点文件失败 {}: {}", meta.id, e);
                }
            }
        }

        self.save_index()?;

        info!("清理了 {} 个旧检查点", remove_count);
        Ok(remove_count)
    }

    /// 获取项目根目录
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// 获取检查点数量
    pub fn checkpoint_count(&self) -> usize {
        self.index.len()
    }

    // =========================================================================
    // 内部辅助方法
    // =========================================================================

    /// 规范化路径，解析 `.` 和 `..` 组件
    fn normalize_path(path: &Path) -> PathBuf {
        let mut components = Vec::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !components.is_empty() {
                        components.pop();
                    }
                }
                c => components.push(c),
            }
        }
        components.iter().collect()
    }

    /// 验证路径是否在项目根目录内，防止路径遍历攻击
    fn validate_path_within_root(file_path: &str, project_root: &Path) -> CoreResult<PathBuf> {
        let path = Path::new(file_path);
        if path.is_absolute() {
            return Err(CoreError::Internal(format!(
                "不允许使用绝对路径: {}",
                file_path
            )));
        }
        let full_path = Self::normalize_path(&project_root.join(path));
        if !full_path.starts_with(project_root) {
            return Err(CoreError::Internal(format!(
                "路径逃逸出项目根目录: {}",
                file_path
            )));
        }
        Ok(full_path)
    }

    /// 计算项目根目录的 SHA-256 哈希（取前 8 位）
    fn compute_project_hash(project_root: &Path) -> String {
        let path_str = project_root.to_string_lossy();
        let mut hasher = Sha256::new();
        hasher.update(path_str.as_bytes());
        let result = hasher.finalize();
        format!("{:x}", result)[..8].to_string()
    }

    /// 计算文件 SHA-256 哈希
    async fn compute_file_hash(path: &Path) -> CoreResult<String> {
        let content = tokio::fs::read(path).await?;
        let mut hasher = Sha256::new();
        hasher.update(&content);
        let result = hasher.finalize();
        Ok(format!("{:x}", result))
    }

    /// 读取文件快照
    ///
    /// 读取文件内容并计算哈希。如果文件不存在，返回 None 值。
    async fn snapshot_file(path: &Path) -> CoreResult<FileSnapshot> {
        if !path.exists() {
            return Ok(FileSnapshot {
                path: path.to_string_lossy().to_string(),
                content: None,
                hash: None,
            });
        }

        let content = tokio::fs::read_to_string(path).await?;
        let hash = Self::compute_file_hash(path).await?;

        Ok(FileSnapshot {
            path: path.to_string_lossy().to_string(),
            content: Some(content),
            hash: Some(hash),
        })
    }

    /// 恢复文件快照
    ///
    /// 将文件内容写回到磁盘。如果快照内容为 None，则删除文件。
    async fn restore_file(snapshot: &FileSnapshot, project_root: &Path) -> CoreResult<()> {
        let full_path = Self::validate_path_within_root(&snapshot.path, project_root)?;

        match &snapshot.content {
            Some(content) => {
                // 确保父目录存在
                if let Some(parent) = full_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(&full_path, content).await?;
                debug!("已恢复文件: {}", snapshot.path);
            }
            None => {
                // 快照中文件不存在，删除当前文件
                if full_path.exists() {
                    tokio::fs::remove_file(&full_path).await?;
                    debug!("已删除文件: {}", snapshot.path);
                }
            }
        }

        Ok(())
    }

    /// 保存检查点到磁盘
    async fn save_checkpoint(&self, checkpoint: &Checkpoint) -> CoreResult<()> {
        let path = self.storage_dir.join(format!("{}.json", checkpoint.meta.id));
        let json = serde_json::to_string_pretty(checkpoint)?;
        tokio::fs::write(&path, json).await?;
        Ok(())
    }

    /// 从磁盘加载检查点
    async fn load_checkpoint(&self, id: &str) -> CoreResult<Checkpoint> {
        let path = self.storage_dir.join(format!("{}.json", id));
        if !path.exists() {
            return Err(CoreError::Internal(format!("检查点不存在: {}", id)));
        }
        let json = tokio::fs::read_to_string(&path).await?;
        let checkpoint: Checkpoint = serde_json::from_str(&json)?;
        Ok(checkpoint)
    }

    /// 保存索引到磁盘
    fn save_index(&self) -> CoreResult<()> {
        let path = self.storage_dir.join(INDEX_FILE_NAME);
        let json = serde_json::to_string_pretty(&self.index)?;
        std::fs::write(&path, json)?;
        Ok(())
    }

    /// 从磁盘加载索引
    fn load_index(storage_dir: &Path) -> CoreResult<Vec<CheckpointMeta>> {
        let path = storage_dir.join(INDEX_FILE_NAME);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let json = std::fs::read_to_string(path)?;
        let index: Vec<CheckpointMeta> = serde_json::from_str(&json)?;
        Ok(index)
    }
}

// =============================================================================
// CheckpointCallback 实现
// =============================================================================

/// 检查点回调包装器
///
/// 使用内部可变性（Mutex）包装 CheckpointManager，
/// 使其可以在 &self 上下文中调用 create_checkpoint（需要 &mut self）。
/// 这是为了满足 cncoder-tools 中 CheckpointCallback trait 的接口要求。
pub struct CheckpointCallbackWrapper {
    /// 内部可变的检查点管理器
    inner: tokio::sync::Mutex<CheckpointManager>,
}

impl CheckpointCallbackWrapper {
    /// 从 CheckpointManager 创建回调包装器
    pub fn new(manager: CheckpointManager) -> Self {
        Self {
            inner: tokio::sync::Mutex::new(manager),
        }
    }

    /// 获取内部管理器的可变引用（用于 rewind 等需要 &mut 的操作）
    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, CheckpointManager> {
        self.inner.lock().await
    }

    /// 获取检查点数量（同步方法，使用 try_lock 避免阻塞）
    ///
    /// 如果无法获取锁（锁被占用），返回 0。
    pub fn checkpoint_count(&self) -> usize {
        match self.inner.try_lock() {
            Ok(guard) => guard.checkpoint_count(),
            Err(_) => 0,
        }
    }

    /// 获取检查点列表的快照（同步方法，使用 try_lock 避免阻塞）
    ///
    /// 如果无法获取锁（锁被占用），返回空列表。
    pub fn list_checkpoints_snapshot(&self) -> Vec<crate::checkpoint::CheckpointMeta> {
        match self.inner.try_lock() {
            Ok(guard) => guard.list_checkpoints().to_vec(),
            Err(_) => Vec::new(),
        }
    }
}

#[async_trait::async_trait]
impl CheckpointCallback for CheckpointCallbackWrapper {
    /// 在写操作前自动创建检查点
    ///
    /// 通过 Mutex 获取内部可变引用，调用 CheckpointManager::create_checkpoint。
    /// 检查点创建失败时仅记录警告，不阻断工具执行。
    async fn create_checkpoint_before_write(
        &self,
        description: &str,
        affected_files: Vec<String>,
    ) {
        let mut manager = self.inner.lock().await;
        match manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                description.to_string(),
                affected_files,
                &[], // 自动检查点不保存对话历史
            )
            .await
        {
            Ok(cp_id) => {
                debug!("写操作前自动创建检查点: {}", cp_id);
            }
            Err(e) => {
                warn!("自动创建检查点失败: {}，继续执行工具", e);
            }
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 创建测试用的检查点管理器
    fn create_test_manager() -> (TempDir, TempDir, CheckpointManager) {
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();

        let manager = CheckpointManager::new(
            project_dir.path().to_path_buf(),
            storage_dir.path().to_path_buf(),
            10,
        )
        .unwrap();

        (project_dir, storage_dir, manager)
    }

    /// 测试检查点管理器初始化
    #[test]
    fn test_manager_init() {
        let (project_dir, _storage_dir, manager) = create_test_manager();
        assert_eq!(manager.checkpoint_count(), 0);
        assert_eq!(manager.project_root(), project_dir.path());
    }

    /// 测试项目哈希计算
    #[test]
    fn test_project_hash() {
        let path1 = PathBuf::from("/tmp/project1");
        let path2 = PathBuf::from("/tmp/project2");
        let path1_dup = PathBuf::from("/tmp/project1");

        let hash1 = CheckpointManager::compute_project_hash(&path1);
        let hash2 = CheckpointManager::compute_project_hash(&path2);
        let hash1_dup = CheckpointManager::compute_project_hash(&path1_dup);

        // 相同路径应产生相同哈希
        assert_eq!(hash1, hash1_dup);
        // 不同路径应产生不同哈希
        assert_ne!(hash1, hash2);
        // 哈希长度应为 8
        assert_eq!(hash1.len(), 8);
    }

    /// 测试创建检查点
    #[tokio::test]
    async fn test_create_checkpoint() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        // 在项目目录中创建一个测试文件
        let test_file = project_dir.path().join("test.txt");
        tokio::fs::write(&test_file, "hello world").await.unwrap();

        let conversation = vec![serde_json::json!({"role": "user", "content": "test"})];

        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "修改了 test.txt".to_string(),
                vec!["test.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        assert!(!checkpoint_id.is_empty());
        assert_eq!(manager.checkpoint_count(), 1);

        // 验证索引中的元数据
        let checkpoints = manager.list_checkpoints();
        assert_eq!(checkpoints.len(), 1);
        assert_eq!(checkpoints[0].id, checkpoint_id);
        assert_eq!(checkpoints[0].trigger, CheckpointTrigger::FileModified);
        assert_eq!(checkpoints[0].description, "修改了 test.txt");
        assert_eq!(checkpoints[0].affected_files, vec!["test.txt"]);
        assert_eq!(checkpoints[0].message_count, 1);
    }

    /// 测试创建检查点（文件不存在的情况）
    #[tokio::test]
    async fn test_create_checkpoint_nonexistent_file() {
        let (_project_dir, _storage_dir, mut manager) = create_test_manager();

        let conversation = vec![];

        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileCreated,
                "创建新文件 new_file.rs".to_string(),
                vec!["new_file.rs".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        assert!(!checkpoint_id.is_empty());

        // 验证快照中文件内容为 None
        let checkpoint = manager.get_checkpoint(&checkpoint_id).await.unwrap();
        assert_eq!(checkpoint.file_snapshots.len(), 1);
        assert!(checkpoint.file_snapshots[0].content.is_none());
        assert!(checkpoint.file_snapshots[0].hash.is_none());
    }

    /// 测试回滚检查点
    #[tokio::test]
    async fn test_rewind_checkpoint() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        // 创建初始文件
        let test_file = project_dir.path().join("test.txt");
        tokio::fs::write(&test_file, "原始内容").await.unwrap();

        let conversation = vec![serde_json::json!({"role": "user", "content": "test"})];

        // 创建检查点
        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "修改了 test.txt".to_string(),
                vec!["test.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        // 修改文件
        tokio::fs::write(&test_file, "修改后的内容").await.unwrap();
        assert_eq!(tokio::fs::read_to_string(&test_file).await.unwrap(), "修改后的内容");

        // 回滚
        let result = manager.rewind(&checkpoint_id).await.unwrap();

        assert_eq!(result.checkpoint_id, checkpoint_id);
        assert!(result.restored_files.contains(&"test.txt".to_string()));
        assert_eq!(tokio::fs::read_to_string(&test_file).await.unwrap(), "原始内容");
    }

    /// 测试回滚上一个检查点
    #[tokio::test]
    async fn test_rewind_last() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        let test_file = project_dir.path().join("test.txt");
        tokio::fs::write(&test_file, "版本1").await.unwrap();

        let conversation = vec![];

        // 创建第一个检查点（保存"版本1"）
        manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "第一次修改".to_string(),
                vec!["test.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        // 修改文件后创建第二个检查点（保存"版本2"）
        tokio::fs::write(&test_file, "版本2").await.unwrap();
        manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "第二次修改".to_string(),
                vec!["test.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        // 再修改文件
        tokio::fs::write(&test_file, "版本3").await.unwrap();

        // 回滚到上一个（第二个检查点，即"版本2"）
        let result = manager.rewind_last().await.unwrap();
        assert!(result.restored_files.contains(&"test.txt".to_string()));
        assert_eq!(tokio::fs::read_to_string(&test_file).await.unwrap(), "版本2");
    }

    /// 测试回滚时删除新建文件
    #[tokio::test]
    async fn test_rewind_delete_new_file() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        let conversation = vec![];

        // 创建检查点时 new_file.txt 不存在
        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileCreated,
                "创建新文件".to_string(),
                vec!["new_file.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        // 之后创建了该文件
        let new_file = project_dir.path().join("new_file.txt");
        tokio::fs::write(&new_file, "新建内容").await.unwrap();
        assert!(new_file.exists());

        // 回滚应删除该文件
        let result = manager.rewind(&checkpoint_id).await.unwrap();
        assert!(result.deleted_files.contains(&"new_file.txt".to_string()));
        assert!(!new_file.exists());
    }

    /// 测试清理旧检查点
    #[tokio::test]
    async fn test_cleanup() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        let test_file = project_dir.path().join("test.txt");
        tokio::fs::write(&test_file, "内容").await.unwrap();

        let conversation = vec![];

        // 创建 12 个检查点（超过 max_checkpoints=10）
        for i in 0..12 {
            manager
                .create_checkpoint(
                    CheckpointTrigger::FileModified,
                    format!("修改 #{}", i),
                    vec!["test.txt".to_string()],
                    &conversation,
                )
                .await
                .unwrap();
        }

        assert_eq!(manager.checkpoint_count(), 10);

        // 验证最旧的 2 个已被清理
        let checkpoints = manager.list_checkpoints();
        assert_eq!(checkpoints.len(), 10);
        // 第一个保留的应该是 #2
        assert!(checkpoints[0].description.contains("修改 #2"));
    }

    /// 测试获取检查点详情
    #[tokio::test]
    async fn test_get_checkpoint() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        let test_file = project_dir.path().join("test.txt");
        tokio::fs::write(&test_file, "hello").await.unwrap();

        let conversation = vec![
            serde_json::json!({"role": "user", "content": "hi"}),
            serde_json::json!({"role": "assistant", "content": "hello"}),
        ];

        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::Manual,
                "手动检查点".to_string(),
                vec!["test.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        let checkpoint = manager.get_checkpoint(&checkpoint_id).await.unwrap();

        assert_eq!(checkpoint.meta.id, checkpoint_id);
        assert_eq!(checkpoint.meta.trigger, CheckpointTrigger::Manual);
        assert_eq!(checkpoint.meta.message_count, 2);
        assert_eq!(checkpoint.file_snapshots.len(), 1);
        assert_eq!(checkpoint.file_snapshots[0].content, Some("hello".to_string()));
        assert!(checkpoint.file_snapshots[0].hash.is_some());
        assert_eq!(checkpoint.conversation_snapshot.len(), 2);
    }

    /// 测试获取不存在的检查点
    #[tokio::test]
    async fn test_get_nonexistent_checkpoint() {
        let (_project_dir, _storage_dir, manager) = create_test_manager();

        let result = manager.get_checkpoint("nonexistent-id").await;
        assert!(result.is_err());
    }

    /// 测试回滚空检查点列表
    #[tokio::test]
    async fn test_rewind_last_no_checkpoints() {
        let (_project_dir, _storage_dir, manager) = create_test_manager();

        let result = manager.rewind_last().await;
        assert!(result.is_err());
    }

    /// 测试文件哈希计算
    #[tokio::test]
    async fn test_compute_file_hash() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("hash_test.txt");
        tokio::fs::write(&file_path, "test content").await.unwrap();

        let hash1 = CheckpointManager::compute_file_hash(&file_path).await.unwrap();
        let hash2 = CheckpointManager::compute_file_hash(&file_path).await.unwrap();

        // 相同文件内容应产生相同哈希
        assert_eq!(hash1, hash2);
        // SHA-256 哈希长度为 64
        assert_eq!(hash1.len(), 64);
    }

    /// 测试检查点触发原因序列化
    #[test]
    fn test_trigger_serialization() {
        let trigger = CheckpointTrigger::FileModified;
        let json = serde_json::to_string(&trigger).unwrap();
        assert_eq!(json, "\"file_modified\"");

        let trigger = CheckpointTrigger::PreCompaction;
        let json = serde_json::to_string(&trigger).unwrap();
        assert_eq!(json, "\"pre_compaction\"");
    }

    /// 测试检查点元数据序列化
    #[test]
    fn test_meta_serialization() {
        let meta = CheckpointMeta {
            id: "test-id".to_string(),
            created_at: Utc::now(),
            trigger: CheckpointTrigger::Manual,
            description: "测试".to_string(),
            affected_files: vec!["a.rs".to_string(), "b.rs".to_string()],
            message_count: 5,
            subagent_id: Some("sub-1".to_string()),
        };

        let json = serde_json::to_string(&meta).unwrap();
        let deserialized: CheckpointMeta = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, "test-id");
        assert_eq!(deserialized.trigger, CheckpointTrigger::Manual);
        assert_eq!(deserialized.affected_files.len(), 2);
        assert_eq!(deserialized.message_count, 5);
        assert_eq!(deserialized.subagent_id, Some("sub-1".to_string()));
    }

    /// 测试回滚结果序列化
    #[test]
    fn test_rewind_result_serialization() {
        let result = RewindResult {
            checkpoint_id: "cp-1".to_string(),
            restored_files: vec!["a.rs".to_string()],
            deleted_files: vec!["b.rs".to_string()],
            restored_message_count: 3,
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: RewindResult = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.checkpoint_id, "cp-1");
        assert_eq!(deserialized.restored_files.len(), 1);
        assert_eq!(deserialized.deleted_files.len(), 1);
        assert_eq!(deserialized.restored_message_count, 3);
    }

    /// 测试多文件检查点与回滚
    #[tokio::test]
    async fn test_multiple_files_checkpoint_and_rewind() {
        let (project_dir, _storage_dir, mut manager) = create_test_manager();

        // 创建多个文件
        let file1 = project_dir.path().join("src/main.rs");
        let file2 = project_dir.path().join("src/lib.rs");
        tokio::fs::create_dir_all(project_dir.path().join("src")).await.unwrap();
        tokio::fs::write(&file1, "fn main() {}").await.unwrap();
        tokio::fs::write(&file2, "pub mod test;").await.unwrap();

        let conversation = vec![];

        // 创建检查点
        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "修改了多个文件".to_string(),
                vec!["src/main.rs".to_string(), "src/lib.rs".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        // 修改文件
        tokio::fs::write(&file1, "fn main() { println!(\"hello\"); }").await.unwrap();
        tokio::fs::write(&file2, "pub mod test;\npub mod new;").await.unwrap();

        // 回滚
        let result = manager.rewind(&checkpoint_id).await.unwrap();
        assert_eq!(result.restored_files.len(), 2);
        assert_eq!(tokio::fs::read_to_string(&file1).await.unwrap(), "fn main() {}");
        assert_eq!(tokio::fs::read_to_string(&file2).await.unwrap(), "pub mod test;");
    }

    /// 测试 default_path 创建
    #[test]
    fn test_default_path_creation() {
        let project_root = PathBuf::from("/tmp/my_project");
        let result = CheckpointManager::default_path(project_root);
        // 在 CI 环境中可能没有 home 目录，但大多数环境都有
        // 这里只验证不 panic
        if let Ok(manager) = result {
            assert_eq!(manager.project_root(), Path::new("/tmp/my_project"));
        }
    }
}
