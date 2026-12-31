// =============================================================================
// SinoCode Core - 检查点/回滚系统
// =============================================================================
// 参考 Checkpoint 架构，实现文件修改前的自动检查点创建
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
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sinocode_tools::types::CheckpointCallback;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 原子写入临时文件的进程内自增计数器。
///
/// 与 `session_store::TMP_WRITE_COUNTER` 同口径：`create_checkpoint_background`
/// 在 `tokio::spawn` 里并发跑快照，每个任务结束都会 `save_index()`；固定名
/// `index.json.tmp` 会让两个任务写同一个临时文件（后写者截断前写者），并在
/// rename 时互相偷走/删除对方的 tmp，表现为索引内容错乱或 rename 失败。
static TMP_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// R13-CKPT-002 修复：二进制文件快照的前缀标记。
///
/// 非 UTF-8（二进制）文件不能直接作为字符串保存，否则会被误当作
/// content=None（视为"检查点后新建"）而在 rewind 时被错误删除。
/// snapshot_file 将二进制内容十六进制编码并加此前缀，restore_file
/// 按前缀解码还原。前缀特意不含十六进制数字前的纯字符组合，避免与
/// 正常文本内容首行误匹配。
const BINARY_CONTENT_PREFIX: &str = "@@sinocode-binary-hex-v1:";

/// R9-F5: 原子写入 JSON 文件（tmp + fsync + rename），防止崩溃导致半截文件
///
/// PERSIST-BUG-001 修复：在 rename 前对 tmp 文件执行 sync_all（fsync），
/// 确保数据落盘后再原子替换。否则在 OS 崩溃/断电时，rename 可能
/// 先于数据落盘，导致目标文件存在但内容为空或部分写入。
async fn atomic_write_json(path: &Path, content: &str) -> CoreResult<()> {
    // 唯一临时名：进程 id + 自增序号。并发写同一目标时各自独立，互不覆盖。
    let unique = TMP_WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp_path = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), unique));

    // PERSIST-BUG-001 修复：用 File + sync_all 替代 tokio::fs::write，
    // 确保数据落盘后再 rename
    {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&tmp_path)
            .await
            .map_err(|e| CoreError::Internal(format!("创建临时文件 {:?} 失败: {}", tmp_path, e)))?;
        file.write_all(content.as_bytes())
            .await
            .map_err(|e| CoreError::Internal(format!("写入临时文件 {:?} 失败: {}", tmp_path, e)))?;
        file.sync_all().await.map_err(|e| {
            CoreError::Internal(format!("sync 临时文件 {:?} 失败: {}", tmp_path, e))
        })?; // 关键：fsync 确保数据落盘
             // file drop 时关闭句柄
    }

    if let Err(e) = tokio::fs::rename(&tmp_path, path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(CoreError::Internal(format!(
            "原子写入 {:?} 失败: {}",
            path, e
        )));
    }
    Ok(())
}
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
    /// 轮次序号（本轮用户消息对应的回退检查点标记）
    /// 为 `Some(n)` 表示该检查点在用户消息 n 发送后、Agent 处理前创建，
    /// 用作"回退到本轮聊天之前的状态"的目标检查点。
    #[serde(default)]
    pub round_index: Option<usize>,
    /// 会话 ID（轮次号按会话隔离）。旧检查点 JSON 无此字段 → 反序列化为 `None`，
    /// 归为 legacy：只在使用旧版无会话上下文入口（显式传 `None`）时可见，
    /// 不参与新会话的轮次匹配，避免跨会话回滚到别人的文件状态。
    #[serde(default)]
    pub session_id: Option<String>,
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
    /// D3: 写操作前自动检查点
    AutoBeforeWrite,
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
    /// 文件快照（非 git 仓库时使用；git 仓库时为空，使用 git_tree_hash）
    pub file_snapshots: Vec<FileSnapshot>,
    /// 对话历史快照（序列化的 ChatMessage 列表）
    pub conversation_snapshot: Vec<serde_json::Value>,
    /// Git 树对象哈希（git 仓库时使用 `git stash create` 生成）
    ///
    /// Git Snapshot：在 git 仓库中，使用 git 对象库
    /// 做轻量、增量、可 diff 的快照，无需复制文件内容。
    /// `rewind` 时通过 `git checkout <hash> -- <paths>` 恢复文件。
    /// None 表示非 git 仓库或快照创建失败，回退到 file_snapshots。
    #[serde(default)]
    pub git_tree_hash: Option<String>,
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

/// 单个文件的 diff 结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDiff {
    /// 文件路径
    pub path: String,
    /// diff 类型
    pub diff_type: FileDiffType,
    /// unified diff 文本（修改时有内容）
    pub patch: Option<String>,
    /// 精确统计的新增行数（由 TextDiff ops 计算，不依赖 patch 文本反推；
    /// CRLF/LF 归一化后计数，避免"很小修改"被误报为整文件 +N -N）
    #[serde(default)]
    pub lines_added: usize,
    /// 精确统计的删除行数（含义同 `lines_added`）
    #[serde(default)]
    pub lines_removed: usize,
}

/// 文件变更类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FileDiffType {
    /// 文件被添加
    Added,
    /// 文件被修改
    Modified,
    /// 文件被删除
    Deleted,
    /// 文件无变化
    Unchanged,
}

/// 两个检查点之间的 diff 结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointDiff {
    /// 起始检查点 ID
    pub from_checkpoint_id: String,
    /// 目标检查点 ID
    pub to_checkpoint_id: String,
    /// 各文件的 diff
    pub file_diffs: Vec<FileDiff>,
    /// 变更文件数
    pub changed_files: usize,
    /// 新增行数
    pub lines_added: usize,
    /// 删除行数
    pub lines_removed: usize,
}

/// 默认最大检查点数量
const DEFAULT_MAX_CHECKPOINTS: usize = 50;

/// 检查点索引文件名
const INDEX_FILE_NAME: &str = "index.json";
/// 会话文件变更记录的持久化文件（存放于每个项目检查点目录下）
const SESSION_CHANGES_FILE: &str = "session_changes.json";
/// 会话写前基线的持久化文件（与变更记录同目录）。
/// 必须持久化：基线检查点会被超限 GC，git HEAD 在内容已提交时也无法反映改动，
/// 仅靠内存会让 App 重启后的行数统计退化为 0。
const SESSION_BASELINES_FILE: &str = "session_baselines.json";
/// 轮次号高水位持久化文件（与检查点索引同目录），内容为「下一个可用轮次号」。
/// 轮次检查点与写检查点共用 max_checkpoints 预算，可能被超限 GC 全部清掉；
/// 仅按「存活 round_index 最大值 +1」发号会让下一轮回到 0 重号。
/// 高水位只进不退，保证同一存储目录内轮次号不重复。
const ROUND_NEXT_INDEX_FILE: &str = "round_next_index.txt";
/// 轮次号发号跨进程锁文件名（与高水位文件同目录）。
/// 发号是「读高水位 → 写回高水位」的 read-modify-write，同项目多窗口/多进程
/// 并发开轮必须串行；锁用 OS 文件锁挂在句柄上，进程崩溃由内核释放。
const ROUND_NEXT_LOCK_FILE: &str = "round_next_index.lock";

/// 轮次号发号锁文件名：按会话隔离（与 [`round_high_water_file_name`] 同源命名）。
/// 全局单锁会让不相关会话互相串行；一旦某会话持锁做慢 IO 超 10s，其他会话
/// 会一起超时降级为无锁发号并产生重号。按会话隔离后不同会话互不阻塞。
fn round_index_lock_file_name(session_id: Option<&str>) -> String {
    round_high_water_file_name(session_id)
        .strip_suffix(".txt")
        .map(|stem| format!("{}.lock", stem))
        .unwrap_or_else(|| ROUND_NEXT_LOCK_FILE.to_string())
}

/// 轮次号高水位文件名：按会话隔离。
///
/// - `session_id=None`（legacy 调用点）沿用旧的全局文件 `round_next_index.txt`；
/// - 新会话使用 `round_next_index.<session>.txt`，同一项目多个会话互不串号。
///
/// 会话 id 中的非文件名字符统一替换为 `_`（会话 id 实际为 `session_<时间戳>` 或 UUID，
/// 替换后仍唯一）；不删除旧的全局高水位文件，legacy 调用点仍可读。
fn round_high_water_file_name(session_id: Option<&str>) -> String {
    match session_id {
        None => ROUND_NEXT_INDEX_FILE.to_string(),
        Some(sid) => {
            let safe: String = sid
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            format!("round_next_index.{}.txt", safe)
        }
    }
}

/// 轮次号发号锁持有者（drop 即释放文件锁）
struct RoundIndexLock {
    _file: std::fs::File,
}

/// 获取轮次号发号锁（异步轮询 `File::try_lock`，不阻塞运行时线程）。
/// 等待超时返回 Err，由调用方降级为无锁发号并告警。
async fn acquire_round_index_lock(
    storage_dir: &Path,
    session_id: Option<&str>,
) -> CoreResult<RoundIndexLock> {
    use std::time::{Duration, Instant};
    const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
    const RETRY: Duration = Duration::from_millis(5);
    let path = storage_dir.join(round_index_lock_file_name(session_id));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| CoreError::Internal(format!("打开轮次号锁文件失败 {:?}: {}", path, e)))?;
    let deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(RoundIndexLock { _file: file }),
            Err(e) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(CoreError::Internal(format!(
                        "等待轮次号发号锁超时（{} 秒）: {}",
                        WAIT_TIMEOUT.as_secs(),
                        e
                    )));
                }
                tokio::time::sleep(RETRY.min(deadline - now)).await;
            }
        }
    }
}

// =============================================================================
// 检查点管理器
// =============================================================================

/// 检查点管理器
///
/// 负责检查点的创建、存储、回滚和清理。
/// 检查点存储在 `~/.sinocode/checkpoints/{project_hash}/` 目录下，
/// 每个检查点保存为独立的 JSON 文件，索引文件记录所有检查点的元数据。
pub struct CheckpointManager {
    /// 检查点存储目录
    storage_dir: PathBuf,
    /// 项目根目录
    project_root: PathBuf,
    /// 检查点索引（内存缓存，使用内部可变性避免外部 Mutex 持锁跨 await）
    index: Mutex<Vec<CheckpointMeta>>,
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
    pub fn new(
        project_root: PathBuf,
        storage_dir: PathBuf,
        max_checkpoints: usize,
    ) -> CoreResult<Self> {
        // 确保存储目录存在
        std::fs::create_dir_all(&storage_dir)
            .map_err(|e| CoreError::Internal(format!("创建检查点存储目录失败: {}", e)))?;

        // 加载已有索引
        let index = Self::load_index(&storage_dir)?;

        info!(
            "检查点管理器初始化完成，存储目录: {:?}，已有检查点: {}",
            storage_dir,
            index.len()
        );

        Ok(Self {
            storage_dir,
            project_root,
            index: Mutex::new(index),
            max_checkpoints,
        })
    }

    /// 使用默认路径创建检查点管理器
    ///
    /// 默认存储路径: `~/.sinocode/checkpoints/{project_hash}/`
    /// 其中 project_hash 为项目根目录 SHA-256 哈希的前 8 位。
    pub fn default_path(project_root: PathBuf) -> CoreResult<Self> {
        let project_hash = Self::compute_project_hash(&project_root);
        let storage_dir = dirs::home_dir()
            .ok_or_else(|| CoreError::Internal("无法获取用户主目录".to_string()))?
            .join(".sinocode")
            .join("checkpoints")
            .join(&project_hash);

        Self::new(project_root, storage_dir, DEFAULT_MAX_CHECKPOINTS)
    }

    /// 使用默认路径和自定义最大检查点数量创建
    pub fn with_max_checkpoints(project_root: PathBuf, max_checkpoints: usize) -> CoreResult<Self> {
        let project_hash = Self::compute_project_hash(&project_root);
        let storage_dir = dirs::home_dir()
            .ok_or_else(|| CoreError::Internal("无法获取用户主目录".to_string()))?
            .join(".sinocode")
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
        &self,
        trigger: CheckpointTrigger,
        description: String,
        affected_files: Vec<String>,
        conversation: &[serde_json::Value],
    ) -> CoreResult<String> {
        self.create_checkpoint_inner(
            trigger,
            description,
            affected_files,
            conversation,
            None,
            None,
        )
        .await
    }

    /// 创建"轮次检查点"（本轮用户消息对应的回退目标）
    ///
    /// 在用户消息发送后、Agent 处理前调用，保存当前文件状态与对话快照，
    /// 并标记 `round_index`，供前端"回退到本轮聊天之前的状态"使用。
    pub async fn create_round_checkpoint(
        &self,
        round_index: usize,
        session_id: Option<String>,
        description: String,
        affected_files: Vec<String>,
        conversation: &[serde_json::Value],
    ) -> CoreResult<String> {
        self.create_checkpoint_inner(
            CheckpointTrigger::Manual,
            description,
            affected_files,
            conversation,
            Some(round_index),
            session_id,
        )
        .await
    }

    /// 创建检查点（内部实现，支持可选轮次标记）
    async fn create_checkpoint_inner(
        &self,
        trigger: CheckpointTrigger,
        description: String,
        affected_files: Vec<String>,
        conversation: &[serde_json::Value],
        round_index: Option<usize>,
        session_id: Option<String>,
    ) -> CoreResult<String> {
        let checkpoint_id = Uuid::new_v4().to_string();
        let created_at = Utc::now();

        // 优先尝试 git 快照（轻量、增量、可 diff）
        // Git Snapshot：git 仓库中使用 git 对象库
        let git_tree_hash = if Self::is_git_repo(&self.project_root).await {
            match Self::create_git_snapshot(&self.project_root).await {
                Ok(Some(hash)) => {
                    debug!("git 快照已创建: {}", hash);
                    Some(hash)
                }
                Ok(None) => None, // 工作树干净或无变更
                Err(e) => {
                    warn!("git 快照创建失败，回退到文件快照: {}", e);
                    None
                }
            }
        } else {
            None
        };

        // 为受影响的文件创建快照。
        // 注意：无论是否为 git 仓库都会保存文件内容快照，而非仅将 git 快照作为
        // 唯一来源。这样 `diff_checkpoint_file_with_current` / `revert_file_in_checkpoint`
        // 在 git 仓库中也能基于内容做 per-file diff 与还原（git 快照仅用于整棵树的
        // 快速回滚优化）。对修改的文件而言，复制内容成本可接受。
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
            description: description.clone(),
            affected_files: affected_files.clone(),
            message_count: conversation.len(),
            subagent_id: None,
            round_index,
            session_id,
        };

        let checkpoint = Checkpoint {
            meta: meta.clone(),
            file_snapshots,
            conversation_snapshot: conversation.to_vec(),
            git_tree_hash,
        };

        // 异步写入检查点文件
        self.save_checkpoint(&checkpoint).await?;

        // 更新索引：只在同步块内持锁，不跨 await
        // R17-DEEP-003: 合并 push 和 len 检查到同一次锁内，消除 TOCTOU 竞态
        // （原实现 push 后释放锁，再重新加锁检查 len，期间可能被其他线程修改）
        let should_cleanup = {
            let mut idx = self.index.lock().unwrap_or_else(|e| e.into_inner());
            idx.push(meta);
            idx.len() > self.max_checkpoints
        };
        self.save_index().await?;

        // 如果超过最大检查点数量，清理最旧的
        if should_cleanup {
            self.cleanup().await?;
        }

        // R17-DEEP-003: 直接使用本地 description 变量，无需再次加锁获取 last
        debug!("检查点已创建: {} ({})", checkpoint_id, description);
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

        // 优先使用 git 快照恢复
        if let Some(ref tree_hash) = checkpoint.git_tree_hash {
            info!("使用 git 快照恢复: {}", tree_hash);
            let paths: Vec<String> = checkpoint.meta.affected_files.clone();
            match Self::rewind_git_snapshot(&self.project_root, tree_hash, &paths).await {
                Ok(restored) => {
                    restored_files = restored;
                    // R13-CKPT-001 修复：git 成功路径原来不处理 content.is_none() 的快照
                    // （检查点后新建的文件），导致 git checkout 恢复后这些文件仍残留在工作区，
                    // 回滚不完整。与 git 失败回退分支对称地补齐删除逻辑。
                    for snapshot in &checkpoint.file_snapshots {
                        if snapshot.content.is_none() {
                            let full_path = match Self::validate_path_within_root(
                                &snapshot.path,
                                &self.project_root,
                            ) {
                                Ok(p) => p,
                                Err(e) => {
                                    warn!("文件路径验证失败 {}: {}", snapshot.path, e);
                                    continue;
                                }
                            };
                            if tokio::fs::try_exists(&full_path).await.unwrap_or(false) {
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
                Err(e) => {
                    warn!("git 快照恢复失败，回退到文件快照: {}", e);
                    // 回退到文件快照恢复
                    // R11-F5: 补齐 content.is_none() 分支的删除逻辑（与非 git 路径对称），
                    // 否则检查点后新建的文件不会被清理，导致工作区状态不一致
                    for snapshot in &checkpoint.file_snapshots {
                        match &snapshot.content {
                            Some(_) => {
                                match Self::restore_file(snapshot, &self.project_root).await {
                                    Ok(()) => restored_files.push(snapshot.path.clone()),
                                    Err(e) => warn!("恢复文件失败 {}: {}", snapshot.path, e),
                                }
                            }
                            None => {
                                // 快照中文件不存在，如果当前文件存在则删除
                                let full_path = match Self::validate_path_within_root(
                                    &snapshot.path,
                                    &self.project_root,
                                ) {
                                    Ok(p) => p,
                                    Err(e) => {
                                        warn!("文件路径验证失败 {}: {}", snapshot.path, e);
                                        continue;
                                    }
                                };
                                if tokio::fs::try_exists(&full_path).await.unwrap_or(false) {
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
                }
            }
        } else {
            // 非 git 仓库：恢复文件快照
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
                        let full_path = match Self::validate_path_within_root(
                            &snapshot.path,
                            &self.project_root,
                        ) {
                            Ok(p) => p,
                            Err(e) => {
                                warn!("文件路径验证失败 {}: {}", snapshot.path, e);
                                continue;
                            }
                        };
                        if tokio::fs::try_exists(&full_path).await.unwrap_or(false) {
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
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .map(|m| m.id.clone())
            .ok_or_else(|| CoreError::Internal("没有可用的检查点".to_string()))?;

        self.rewind(&last_id).await
    }

    /// 列出所有检查点
    pub fn list_checkpoints(&self) -> Vec<CheckpointMeta> {
        self.index.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 获取检查点详情
    pub async fn get_checkpoint(&self, id: &str) -> CoreResult<Checkpoint> {
        self.load_checkpoint(id).await
    }

    /// 清理旧检查点
    ///
    /// 保留最近 max_checkpoints 个检查点，删除更早的。
    /// 返回删除的检查点数量。
    pub async fn cleanup(&self) -> CoreResult<usize> {
        let to_remove: Vec<CheckpointMeta> = {
            let mut idx = self.index.lock().unwrap_or_else(|e| e.into_inner());
            if idx.len() <= self.max_checkpoints {
                return Ok(0);
            }
            let remove_count = idx.len() - self.max_checkpoints;
            idx.drain(..remove_count).collect()
        };

        for meta in &to_remove {
            let checkpoint_path = self.storage_dir.join(format!("{}.json", meta.id));
            if tokio::fs::try_exists(&checkpoint_path)
                .await
                .unwrap_or(false)
            {
                if let Err(e) = tokio::fs::remove_file(&checkpoint_path).await {
                    warn!("删除检查点文件失败 {}: {}", meta.id, e);
                }
            }
        }

        self.save_index().await?;

        info!("清理了 {} 个旧检查点", to_remove.len());
        Ok(to_remove.len())
    }

    /// 获取项目根目录
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// 获取检查点存储目录（~/.sinocode/checkpoints/{project_hash}/）
    pub fn storage_dir(&self) -> &Path {
        &self.storage_dir
    }

    /// 获取检查点数量
    pub fn checkpoint_count(&self) -> usize {
        self.index.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 比较两个检查点之间的文件差异
    ///
    /// 检查点 diff 功能：
    /// 加载两个检查点的文件快照，逐文件比较内容，
    /// 生成 unified diff 格式的补丁文本。
    pub async fn diff_checkpoints(&self, from_id: &str, to_id: &str) -> CoreResult<CheckpointDiff> {
        let from = self.load_checkpoint(from_id).await?;
        let to = self.load_checkpoint(to_id).await?;

        let from_map: std::collections::HashMap<&str, &FileSnapshot> = from
            .file_snapshots
            .iter()
            .map(|s| (s.path.as_str(), s))
            .collect();
        let to_map: std::collections::HashMap<&str, &FileSnapshot> = to
            .file_snapshots
            .iter()
            .map(|s| (s.path.as_str(), s))
            .collect();

        let mut file_diffs = Vec::new();
        let mut lines_added = 0usize;
        let mut lines_removed = 0usize;

        // 收集所有文件路径（保持稳定排序）
        let mut all_paths: Vec<&str> = from_map.keys().copied().collect();
        for path in to_map.keys() {
            if !from_map.contains_key(path) {
                all_paths.push(path);
            }
        }
        all_paths.sort();

        for path in all_paths {
            let from_snap = from_map.get(path).copied();
            let to_snap = to_map.get(path).copied();
            let from_content = from_snap.and_then(|s| s.content.as_deref()).unwrap_or("");
            let to_content = to_snap.and_then(|s| s.content.as_deref()).unwrap_or("");

            let (diff_type, patch, added, removed) = match (from_snap, to_snap) {
                (None, Some(_)) => {
                    // 文件新增：全部行计为新增（归一化行尾后统计，与 Modified 分支一致）
                    let (a, _) = count_diff_lines("", to_content);
                    (
                        FileDiffType::Added,
                        Some(generate_unified_diff(path, "", to_content)),
                        a,
                        0,
                    )
                }
                (Some(_), None) => {
                    // 文件删除：全部行计为删除（归一化行尾后统计，与 Modified 分支一致）
                    let (_, r) = count_diff_lines(from_content, "");
                    (
                        FileDiffType::Deleted,
                        Some(generate_unified_diff(path, from_content, "")),
                        0,
                        r,
                    )
                }
                (Some(f), Some(t)) => {
                    if f.hash == t.hash {
                        (FileDiffType::Unchanged, None, 0, 0)
                    } else {
                        let (a, r) = count_diff_lines(from_content, to_content);
                        (
                            FileDiffType::Modified,
                            Some(generate_unified_diff(path, from_content, to_content)),
                            a,
                            r,
                        )
                    }
                }
                (None, None) => continue,
            };

            lines_added += added;
            lines_removed += removed;
            file_diffs.push(FileDiff {
                path: path.to_string(),
                diff_type,
                patch,
                lines_added: added,
                lines_removed: removed,
            });
        }

        let changed_files = file_diffs
            .iter()
            .filter(|d| d.diff_type != FileDiffType::Unchanged)
            .count();

        Ok(CheckpointDiff {
            from_checkpoint_id: from_id.to_string(),
            to_checkpoint_id: to_id.to_string(),
            file_diffs,
            changed_files,
            lines_added,
            lines_removed,
        })
    }

    /// 比较指定检查点与当前磁盘文件状态的差异
    ///
    /// "compare current state with any previous checkpoint" 功能。
    pub async fn diff_with_current(&self, checkpoint_id: &str) -> CoreResult<CheckpointDiff> {
        let checkpoint = self.load_checkpoint(checkpoint_id).await?;

        let mut file_diffs = Vec::new();
        let mut lines_added = 0usize;
        let mut lines_removed = 0usize;

        for snapshot in &checkpoint.file_snapshots {
            let full_path = Self::validate_path_within_root(&snapshot.path, &self.project_root)?;
            let old_content = snapshot.content.as_deref().unwrap_or("");
            let old_exists = snapshot.content.is_some();

            // R6-BUG-002 修复：原代码两次调用 try_exists（读取内容前 + 判断 new_exists），
            // 中间文件可能被删除/创建导致 TOCTOU 竞态，使 new_content 与 new_exists 不一致。
            // 修复：只调用一次 try_exists，复用结果，保证一致性。
            let new_exists = tokio::fs::try_exists(&full_path).await.unwrap_or(false);
            // 读字节再解码：GBK 等非 UTF-8 文件用 read_to_string 会整份报错，
            // 导致整个变更面板拿不到任何 diff（与 diff_with_session_baseline 同口径）。
            let new_content = if new_exists {
                let bytes = tokio::fs::read(&full_path).await.map_err(|e| {
                    CoreError::Internal(format!("读取文件 {} 失败: {}", full_path.display(), e))
                })?;
                sinocode_tools::decode_output(&bytes)
            } else {
                String::new()
            };

            let (diff_type, patch, added, removed) = if !old_exists && new_exists {
                let a = new_content.lines().count();
                (
                    FileDiffType::Added,
                    Some(generate_unified_diff(&snapshot.path, "", &new_content)),
                    a,
                    0,
                )
            } else if old_exists && !new_exists {
                let r = old_content.lines().count();
                (
                    FileDiffType::Deleted,
                    Some(generate_unified_diff(&snapshot.path, old_content, "")),
                    0,
                    r,
                )
            } else if old_content == new_content {
                (FileDiffType::Unchanged, None, 0, 0)
            } else {
                let (a, r) = count_diff_lines(old_content, &new_content);
                (
                    FileDiffType::Modified,
                    Some(generate_unified_diff(
                        &snapshot.path,
                        old_content,
                        &new_content,
                    )),
                    a,
                    r,
                )
            };

            lines_added += added;
            lines_removed += removed;
            file_diffs.push(FileDiff {
                path: snapshot.path.clone(),
                diff_type,
                patch,
                lines_added: added,
                lines_removed: removed,
            });
        }

        let changed_files = file_diffs
            .iter()
            .filter(|d| d.diff_type != FileDiffType::Unchanged)
            .count();

        Ok(CheckpointDiff {
            from_checkpoint_id: checkpoint_id.to_string(),
            to_checkpoint_id: "current".to_string(),
            file_diffs,
            changed_files,
            lines_added,
            lines_removed,
        })
    }

    /// 比较指定检查点中单个文件与当前磁盘状态的差异
    ///
    /// 用于"任务完成总结"中展示单个文件的修改 diff：
    /// 加载检查点中该文件的快照（修改前的状态），与当前磁盘内容对比。
    ///
    /// # 参数
    /// - `checkpoint_id`: 检查点 ID（通常为该文件在任务中最早被修改时创建的检查点，即基线）
    /// - `file_path`: 文件路径（相对于项目根目录）
    ///
    /// # 返回
    /// 该文件与当前状态的差异
    pub async fn diff_checkpoint_file_with_current(
        &self,
        checkpoint_id: &str,
        file_path: &str,
    ) -> CoreResult<FileDiff> {
        // 基线内容解析：优先检查点快照/git 树；缺失（历史快照为空、基线检查点被
        // 超限清理）或遭后台快照"竞态捕获为写后内容"时，兜底 git HEAD 恢复，
        // 保证"文件变动"行数统计稳定可用（此前多次修不好，多因基线来源不可靠）。
        let full_path = Self::validate_path_within_root(file_path, &self.project_root)?;

        // R6-BUG-002 同 diff_with_current：只调用一次 try_exists，避免 TOCTOU 竞态
        let new_exists = tokio::fs::try_exists(&full_path).await.unwrap_or(false);
        // 同上：按字节读再解码，GBK 既有文件不能让单文件 diff 直接报错。
        let new_content = if new_exists {
            let bytes = tokio::fs::read(&full_path).await.map_err(|e| {
                CoreError::Internal(format!("读取文件 {} 失败: {}", full_path.display(), e))
            })?;
            sinocode_tools::decode_output(&bytes)
        } else {
            String::new()
        };

        let (old_content, old_exists) = self
            .resolve_baseline_content(checkpoint_id, file_path, &new_content)
            .await;

        let (diff_type, patch, lines_added, lines_removed) =
            Self::build_file_diff(file_path, &old_content, old_exists, &new_content);

        Ok(FileDiff {
            path: file_path.to_string(),
            diff_type,
            patch,
            lines_added,
            lines_removed,
        })
    }

    /// 依据"旧(基线)内容 + 新(当前)内容"生成文件 diff 与类型，并**同步**计算精确
    /// 增删行数（基于 TextDiff ops，行尾归一化），让 FileDiff 自带可信统计，
    /// 避免调用方再对 unified diff 文本逐行反推（会误计 hunk 头 `@@ ... +x,y @@`
    /// 等行，CRLF/全量替换时尤甚，导致"小改动"被报成 +7524 -7524）。
    /// `old_exists=false` 表示基线中文件不存在（→ 新增）；`new_content` 非空即当前存在。
    fn build_file_diff(
        file_path: &str,
        old_content: &str,
        old_exists: bool,
        new_content: &str,
    ) -> (FileDiffType, Option<String>, usize, usize) {
        let new_exists = !new_content.is_empty();
        if !old_exists && new_exists {
            let added = count_diff_lines("", new_content).0;
            (
                FileDiffType::Added,
                Some(generate_unified_diff(file_path, "", new_content)),
                added,
                0,
            )
        } else if old_exists && !new_exists {
            let removed = count_diff_lines(old_content, "").1;
            (
                FileDiffType::Deleted,
                Some(generate_unified_diff(file_path, old_content, "")),
                0,
                removed,
            )
        } else if old_content == new_content {
            (FileDiffType::Unchanged, None, 0, 0)
        } else {
            let (added, removed) = count_diff_lines(old_content, new_content);
            (
                FileDiffType::Modified,
                Some(generate_unified_diff(file_path, old_content, new_content)),
                added,
                removed,
            )
        }
    }

    /// 使用"会话写前基线"对当前磁盘内容生成 diff。
    ///
    /// 由主代理线程在 `record_session_change`（写操作执行前）同步捕获的基线，
    /// 不依赖 git、也不受后台快照"竞态捕获为写后内容"影响，因此**非版本管理、
    /// 非 git 工作区也能稳定统计文件变动行数**。基线缺失时返回 None，交由调用方
    /// 回退到检查点/git 逻辑。
    pub async fn diff_with_session_baseline(
        &self,
        file_path: &str,
        existed: bool,
        old_content: Option<String>,
    ) -> CoreResult<Option<FileDiff>> {
        let full_path = Self::validate_path_within_root(file_path, &self.project_root)?;
        let new_exists = tokio::fs::try_exists(&full_path).await.unwrap_or(false);
        let old = old_content.unwrap_or_default();

        if !existed && !new_exists {
            // 写前与当前都不存在：无有意义的 diff
            return Ok(None);
        }

        let new_content = if new_exists {
            // 读字节再解码：文件可能是 GBK/Shift_JIS/Big5（中文 Windows 编辑器默认 GBK），
            // 直接 read_to_string 会因非 UTF-8 报错，整个变更面板拿不到 diff。
            let bytes = tokio::fs::read(&full_path).await.map_err(|e| {
                CoreError::Internal(format!("读取文件 {} 失败: {}", full_path.display(), e))
            })?;
            sinocode_tools::decode_output(&bytes)
        } else {
            String::new()
        };

        let (diff_type, patch, lines_added, lines_removed) =
            Self::build_file_diff(file_path, &old, existed, &new_content);
        Ok(Some(FileDiff {
            path: file_path.to_string(),
            diff_type,
            patch,
            lines_added,
            lines_removed,
        }))
    }

    /// 解析某文件在基线检查点时刻的内容，用于 diff 与行数统计。
    ///
    /// 按可靠性降序尝试多种来源，最终总尝试 git HEAD 兜底——即使基线检查点
    /// 已被清理（超限 GC）、或快照被后台并发"竞态捕获"为写后内容也能恢复：
    /// 1. 检查点 per-file 快照内容（若与当前不同 → 确凿"写前"基线，采用，避免跨会话叠加 HEAD 统计）
    /// 2. 检查点记录的 git 树哈希（`git cat-file blob <tree>:<path>`）
    /// 3. git HEAD 基线（`git cat-file blob HEAD:<path>`）：若 HEAD 与当前不同，
    ///    说明检查点快照可能是写后/缺省，用 HEAD 回填更早基准计算行数
    ///
    /// 返回 `(old_content, old_exists)`；无法恢复时 `("", false)`。
    async fn resolve_baseline_content(
        &self,
        checkpoint_id: &str,
        file_path: &str,
        new_content: &str,
    ) -> (String, bool) {
        // 收集"检查点来源"候选（快照内容 + git 树内容）
        let mut checkpoint_candidates: Vec<String> = Vec::new();
        match self.load_checkpoint(checkpoint_id).await {
            Ok(cp) => {
                if let Some(s) = cp.file_snapshots.iter().find(|s| s.path == file_path) {
                    if let Some(c) = s.content.as_deref() {
                        checkpoint_candidates.push(c.to_string());
                    }
                }
                if let Some(hash) = cp.git_tree_hash.as_deref() {
                    match Self::read_git_tree_file(&self.project_root, hash, file_path).await {
                        Ok(Some(c)) => checkpoint_candidates.push(c),
                        Ok(None) => {}
                        Err(e) => {
                            warn!(
                                "检查点 {} 读取 git 树文件 {} 失败: {}",
                                checkpoint_id, file_path, e
                            );
                        }
                    }
                }
            }
            // 基线检查点已被清理 → 无法从其恢复，直接靠 HEAD 兜底
            Err(_) => {
                warn!(
                    "基线检查点 {} 缺失（可能被超限清理），用 git HEAD 兜底恢复基线 {}",
                    checkpoint_id, file_path
                );
            }
        }

        // git HEAD 兜底来源（无论检查点是否存在都尝试）
        let head_content = Self::read_git_tree_file(&self.project_root, "HEAD", file_path)
            .await
            .ok()
            .flatten();

        // 1) 与当前不同的检查点候选 → 确凿写前基线
        for c in &checkpoint_candidates {
            if c != new_content {
                return (c.clone(), true);
            }
        }
        // 2) 检查点候选与当前相同（或缺失）但 HEAD 与当前不同 → 快照可能竞态捕获为写后，改用 HEAD
        if let Some(h) = &head_content {
            if h != new_content {
                return (h.clone(), true);
            }
        }
        // 3) 存在检查点候选（与当前相同 → 真未变化），返回之
        if let Some(c) = checkpoint_candidates.into_iter().next() {
            return (c, true);
        }
        // 4) 仅剩 HEAD（可能与当前相同或为 None）
        match head_content {
            Some(h) => (h, true),
            None => (String::new(), false),
        }
    }

    /// 将单个文件恢复到指定检查点中的状态（还原该文件的本次修改）
    ///
    /// 用于"任务完成总结"中的"还原单个文件"操作：
    /// 将文件恢复到任务最早检查点（基线）时的内容。若基线中文件不存在则删除该文件。
    ///
    /// # 参数
    /// - `checkpoint_id`: 检查点 ID（通常为该文件在任务中最早被修改时创建的检查点，即基线）
    /// - `file_path`: 文件路径（相对于项目根目录）
    pub async fn revert_checkpoint_file(
        &self,
        checkpoint_id: &str,
        file_path: &str,
    ) -> CoreResult<()> {
        let checkpoint = self.load_checkpoint(checkpoint_id).await?;
        let snapshot = checkpoint
            .file_snapshots
            .iter()
            .find(|s| s.path == file_path)
            .ok_or_else(|| {
                CoreError::Internal(format!(
                    "检查点中不包含文件 {}（可能未在该检查点记录）: {}",
                    file_path, checkpoint_id
                ))
            })?;

        Self::restore_file(snapshot, &self.project_root).await
    }

    /// 后台异步创建检查点（Checkpoint Writer 子代理模式）
    ///
    /// Checkpoint Writer 子代理：主代理推理循环不被文件快照 IO 阻塞。
    /// 生成 checkpoint_id 和元数据后立即返回，文件快照在 `tokio::spawn` 后台任务中完成。
    /// 适用于写操作前的高频自动检查点场景。
    ///
    /// 注意：由于后台写入，调用后短期内 `list_checkpoints()` 可能不包含此检查点。
    /// 需要同步等待的场景（如 rewind 前的检查点）请使用 `create_checkpoint`。
    pub fn create_checkpoint_background(
        self: &Arc<Self>,
        trigger: CheckpointTrigger,
        description: String,
        affected_files: Vec<String>,
        conversation: Vec<serde_json::Value>,
    ) -> String {
        let checkpoint_id = Uuid::new_v4().to_string();
        let created_at = Utc::now();
        let manager = Arc::clone(self);
        let meta = CheckpointMeta {
            id: checkpoint_id.clone(),
            created_at,
            trigger,
            description: description.clone(),
            affected_files: affected_files.clone(),
            message_count: conversation.len(),
            subagent_id: None,
            round_index: None,
            session_id: None,
        };
        let checkpoint_id_for_log = checkpoint_id.clone();

        // 后台执行文件快照和保存
        tokio::spawn(async move {
            // 优先尝试 git 快照
            let git_tree_hash = if Self::is_git_repo(&manager.project_root).await {
                match Self::create_git_snapshot(&manager.project_root).await {
                    Ok(Some(hash)) => Some(hash),
                    Ok(None) => None,
                    Err(e) => {
                        warn!("后台 git 快照创建失败，回退到文件快照: {}", e);
                        None
                    }
                }
            } else {
                None
            };

            // 无论 git 快照是否成功都保存 per-file 内容快照，与同步版 create_checkpoint
            // 保持一致。此前仅当 git_tree_hash.is_none() 时才保存——git 仓库中基线检查点
            // file_snapshots 恒为空，导致 diff_checkpoint_file_with_current（任务总结的
            // 单文件 diff 与增删行数统计）找不到快照直接报错，"文件变动"行数全部显示 0。
            let mut file_snapshots = Vec::with_capacity(affected_files.len());
            for file_path in &affected_files {
                let full_path =
                    match Self::validate_path_within_root(file_path, &manager.project_root) {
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
                match Self::snapshot_file(&full_path).await {
                    Ok(s) => file_snapshots.push(FileSnapshot {
                        path: file_path.clone(),
                        content: s.content,
                        hash: s.hash,
                    }),
                    Err(e) => {
                        warn!("文件快照失败 {}: {}", file_path, e);
                        file_snapshots.push(FileSnapshot {
                            path: file_path.clone(),
                            content: None,
                            hash: None,
                        });
                    }
                }
            }

            let checkpoint = Checkpoint {
                meta: meta.clone(),
                file_snapshots,
                conversation_snapshot: conversation,
                git_tree_hash,
            };

            if let Err(e) = manager.save_checkpoint(&checkpoint).await {
                warn!("后台保存检查点 {} 失败: {}", checkpoint_id_for_log, e);
                return;
            }

            // 更新索引（同步块内持锁，不跨 await）
            {
                let mut idx = manager.index.lock().unwrap_or_else(|e| e.into_inner());
                idx.push(meta);
            }
            if let Err(e) = manager.save_index().await {
                warn!("后台保存检查点索引失败: {}", e);
                return;
            }

            // 超限清理
            let should_cleanup = manager
                .index
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
                > manager.max_checkpoints;
            if should_cleanup {
                if let Err(e) = manager.cleanup().await {
                    warn!("后台清理旧检查点失败: {}", e);
                }
            }

            debug!(
                "后台检查点已创建: {} ({})",
                checkpoint_id_for_log, description
            );
        });

        checkpoint_id
    }

    // =========================================================================
    // 内部辅助方法
    // =========================================================================

    /// 检查项目根目录是否为 git 仓库
    async fn is_git_repo(project_root: &Path) -> bool {
        let mut cmd = tokio::process::Command::new("git");
        cmd.args(["rev-parse", "--is-inside-work-tree"])
            .current_dir(project_root);
        // R8.3e: Windows 上隐藏控制台窗口
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        cmd.output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// 创建 git 快照（使用 `git stash create` 生成树对象哈希）
    ///
    /// `git stash create` 创建一个表示当前工作树和暂存区状态的 commit 对象，
    /// 但不修改工作树或引用。返回该 commit 的哈希。
    /// 如果工作树是干净的（无变更），返回 None，调用方应回退到文件快照。
    async fn create_git_snapshot(project_root: &Path) -> CoreResult<Option<String>> {
        let mut cmd = tokio::process::Command::new("git");
        cmd.args(["stash", "create"]).current_dir(project_root);
        // R8.3e: Windows 上隐藏控制台窗口
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let output = cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git stash create 执行失败: {}", e)))?;

        if !output.status.success() {
            return Ok(None);
        }

        let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if hash.is_empty() {
            // 工作树干净，无变更可快照
            Ok(None)
        } else {
            Ok(Some(hash))
        }
    }

    /// 从 git 树对象读取指定文件的基线内容（降级恢复用）
    ///
    /// 当基线检查点没有保存 per-file 快照（历史版本在 git 快照成功时跳过），
    /// 用 `git cat-file blob <tree_hash>:<path>` 从树哈希读取该文件在基线时刻的内容。
    /// 输出非 UTF-8（如二进制）时返回 None；文件在树中不存在也返回 None。
    async fn read_git_tree_file(
        project_root: &Path,
        tree_hash: &str,
        file_path: &str,
    ) -> CoreResult<Option<String>> {
        let mut cmd = tokio::process::Command::new("git");
        cmd.args(["cat-file", "blob", &format!("{}:{}", tree_hash, file_path)])
            .current_dir(project_root);
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let output = cmd
            .output()
            .await
            .map_err(|e| CoreError::Internal(format!("git cat-file 执行失败: {}", e)))?;

        if !output.status.success() {
            // 文件在树中不存在或命令失败
            return Ok(None);
        }
        match String::from_utf8(output.stdout) {
            Ok(s) => Ok(Some(s)),
            Err(_) => {
                // 非 UTF-8（二进制文件）不适合做文本 diff，视为不可恢复
                warn!("git 树文件 {} 不是有效 UTF-8，跳过基线恢复", file_path);
                Ok(None)
            }
        }
    }

    /// 从 git 快照恢复文件
    ///
    /// 使用 `git checkout <hash> -- <paths>` 从树对象恢复指定文件。
    async fn rewind_git_snapshot(
        project_root: &Path,
        tree_hash: &str,
        paths: &[String],
    ) -> CoreResult<Vec<String>> {
        let mut restored = Vec::new();
        for path in paths {
            let mut cmd = tokio::process::Command::new("git");
            cmd.args(["checkout", tree_hash, "--", path])
                .current_dir(project_root);
            // R12-F10: 补齐 CREATE_NO_WINDOW，与同文件 is_git_repo/create_git_snapshot 保持一致
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000);
            }
            let output = cmd
                .output()
                .await
                .map_err(|e| CoreError::Internal(format!("git checkout 失败: {}", e)))?;

            if output.status.success() {
                restored.push(path.clone());
            } else {
                warn!(
                    "git checkout 恢复文件失败 {}: {}",
                    path,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
        Ok(restored)
    }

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
        // SEC-BUG-005 修复：同步版本也需解析符号链接，否则攻击者可在项目内创建
        // 指向 /etc 等系统目录的符号链接，绕过沙箱写项目外文件。
        // 仅对已存在的路径补充 canonicalize 二次校验（不存在路径无法 canonicalize）。
        if full_path.exists() {
            let canonical = std::fs::canonicalize(&full_path).map_err(|e| {
                CoreError::Internal(format!("无法解析符号链接 {:?}: {}", full_path, e))
            })?;
            // R6-BUG-009 修复：canonicalize 在 Windows 上返回 `\\?\` 前缀的扩展路径，
            // 而传入的 project_root 可能是普通路径，直接 starts_with 比较会因前缀
            // 不一致而误判为逃逸，导致所有文件操作失败。
            // 修复：对 project_root 也执行 canonicalize（若存在），用规范化后的
            // 根路径做前缀比较。project_root 不存在时回退到 lexical 比较。
            let canonical_root =
                std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
            if !canonical.starts_with(&canonical_root) {
                return Err(CoreError::Internal(format!(
                    "符号链接逃逸出项目根目录: {} -> {}",
                    file_path,
                    canonical.display()
                )));
            }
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
        let content = tokio::fs::read(path)
            .await
            .map_err(|e| CoreError::Internal(format!("计算文件哈希失败 {:?}: {}", path, e)))?;
        let mut hasher = Sha256::new();
        hasher.update(&content);
        let result = hasher.finalize();
        Ok(format!("{:x}", result))
    }

    /// 读取文件快照
    ///
    /// 读取文件内容并计算哈希。如果文件不存在，返回 None 值。
    async fn snapshot_file(path: &Path) -> CoreResult<FileSnapshot> {
        if !tokio::fs::try_exists(path).await.unwrap_or(false) {
            return Ok(FileSnapshot {
                path: path.to_string_lossy().to_string(),
                content: None,
                hash: None,
            });
        }

        let raw = tokio::fs::read(path)
            .await
            .map_err(|e| CoreError::Internal(format!("读取文件快照失败 {:?}: {}", path, e)))?;
        let content = match String::from_utf8(raw.clone()) {
            Ok(text) => text,
            Err(_) => {
                // R13-CKPT-002 修复：非 UTF-8（二进制）文件若被当作 content=None 记录，
                // rewind 时会把仍存在的该文件误判为"检查点后新建"而删除——数据丢失。
                // 改为十六进制保存并加前缀标记，restore_file 按标记解码还原。
                let hex_text: String = raw.iter().map(|b| format!("{:02x}", b)).collect();
                format!("{}{}", BINARY_CONTENT_PREFIX, hex_text)
            }
        };
        let hash = Self::compute_file_hash(path).await?;

        Ok(FileSnapshot {
            path: path.to_string_lossy().to_string(),
            content: Some(content),
            hash: Some(hash),
        })
    }

    /// 将十六进制快照内容还原为字节
    fn decode_hex_snapshot(hex: &str) -> CoreResult<Vec<u8>> {
        let hex = hex.trim();
        if !hex.len().is_multiple_of(2) {
            return Err(CoreError::Internal("十六进制快照长度非法".to_string()));
        }
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        for i in (0..hex.len()).step_by(2) {
            let b = u8::from_str_radix(&hex[i..i + 2], 16)
                .map_err(|_| CoreError::Internal("十六进制快照解码失败".to_string()))?;
            bytes.push(b);
        }
        Ok(bytes)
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
                    tokio::fs::create_dir_all(parent).await.map_err(|e| {
                        CoreError::Internal(format!("恢复文件创建目录失败 {:?}: {}", parent, e))
                    })?;
                }
                // 二进制快照（带标记）解码为字节还原；文本原样写出
                let bytes = if let Some(hex_part) = content.strip_prefix(BINARY_CONTENT_PREFIX) {
                    Self::decode_hex_snapshot(hex_part)?
                } else {
                    content.as_bytes().to_vec()
                };
                tokio::fs::write(&full_path, bytes).await.map_err(|e| {
                    CoreError::Internal(format!("恢复文件写入失败 {:?}: {}", full_path, e))
                })?;
                debug!("已恢复文件: {}", snapshot.path);
            }
            None => {
                // 快照中文件不存在，删除当前文件
                if tokio::fs::try_exists(&full_path).await.unwrap_or(false) {
                    tokio::fs::remove_file(&full_path).await.map_err(|e| {
                        CoreError::Internal(format!("恢复时删除文件失败 {:?}: {}", full_path, e))
                    })?;
                    debug!("已删除文件: {}", snapshot.path);
                }
            }
        }

        Ok(())
    }

    /// 保存检查点到磁盘
    async fn save_checkpoint(&self, checkpoint: &Checkpoint) -> CoreResult<()> {
        let path = self
            .storage_dir
            .join(format!("{}.json", checkpoint.meta.id));
        let json = serde_json::to_string_pretty(checkpoint)?;
        // R9-F5: 使用原子写入（tmp + rename），防止崩溃导致半截 JSON
        atomic_write_json(&path, &json).await?;
        Ok(())
    }

    /// 从磁盘加载检查点
    ///
    /// R10-F3: 文件损坏（JSON 解析失败）时从内存索引中移除该条目并删除损坏文件，
    /// 返回错误让调用方选择其他检查点，而非阻断整个检查点系统。
    async fn load_checkpoint(&self, id: &str) -> CoreResult<Checkpoint> {
        // R7-BUG-001 修复：校验 checkpoint_id 为合法 UUID 格式，
        // 防止通过 /rewind <id> 注入 ../../etc/passwd 等路径实现路径遍历。
        // 检查点 ID 由 create_checkpoint 用 Uuid::new_v4 生成，必为标准 UUID 格式。
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(CoreError::Internal(format!(
                "非法检查点 ID（必须是 UUID 格式）: {}",
                id
            )));
        }
        let path = self.storage_dir.join(format!("{}.json", id));
        if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Err(CoreError::Internal(format!("检查点不存在: {}", id)));
        }
        let json = tokio::fs::read_to_string(&path).await?;
        match serde_json::from_str::<Checkpoint>(&json) {
            Ok(checkpoint) => Ok(checkpoint),
            Err(e) => {
                warn!("检查点 {} 内容损坏，已从索引移除: {}", id, e);
                // 从内存索引中移除损坏的检查点条目
                self.index
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|m| m.id != id);
                // 删除损坏的检查点文件
                let _ = tokio::fs::remove_file(&path).await;
                Err(CoreError::Internal(format!(
                    "检查点 {} 内容损坏并已清理: {}",
                    id, e
                )))
            }
        }
    }

    /// 保存索引到磁盘（异步，避免在异步上下文中执行同步 IO）
    async fn save_index(&self) -> CoreResult<()> {
        let path = self.storage_dir.join(INDEX_FILE_NAME);
        let index_snapshot = self.index.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let json = serde_json::to_string_pretty(&index_snapshot)?;
        // R10-F1: 使用原子写入（tmp + rename），防止崩溃导致 index.json 半截文件
        atomic_write_json(&path, &json).await?;
        Ok(())
    }

    /// 从磁盘加载索引
    ///
    /// R10-F2: index.json 损坏时降级重建（扫描磁盘上所有检查点文件），
    /// 而非直接返回错误阻断 CheckpointManager 初始化。
    fn load_index(storage_dir: &Path) -> CoreResult<Vec<CheckpointMeta>> {
        let path = storage_dir.join(INDEX_FILE_NAME);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let json = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                warn!("读取检查点索引失败，将重建: {}", e);
                return Self::rebuild_index_from_disk(storage_dir);
            }
        };
        match serde_json::from_str::<Vec<CheckpointMeta>>(&json) {
            Ok(idx) => Ok(idx),
            Err(e) => {
                warn!("解析检查点索引失败，将重建: {}", e);
                // 备份损坏的 index.json 供事后分析
                let backup =
                    path.with_extension(format!("json.corrupt-{}", chrono::Utc::now().timestamp()));
                let _ = std::fs::rename(&path, &backup);
                Self::rebuild_index_from_disk(storage_dir)
            }
        }
    }

    /// R10-F2: 扫描存储目录下所有检查点文件，重建索引
    ///
    /// 当 index.json 损坏或缺失时调用。遍历所有 `{id}.json` 文件
    /// （排除 index.json 和 *.tmp），逐个解析提取 CheckpointMeta。
    fn rebuild_index_from_disk(storage_dir: &Path) -> CoreResult<Vec<CheckpointMeta>> {
        let mut index = Vec::new();
        let entries = match std::fs::read_dir(storage_dir) {
            Ok(e) => e,
            Err(e) => {
                warn!("扫描检查点目录失败，返回空索引: {}", e);
                return Ok(Vec::new());
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // 仅处理 .json 文件，排除 index.json 和 .tmp 文件
            let filename = match path.file_name().and_then(|n| n.to_str()) {
                Some(n) => n,
                None => continue,
            };
            if !filename.ends_with(".json") || filename == INDEX_FILE_NAME {
                continue;
            }
            // 解析检查点文件提取 meta
            let json = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(_) => continue,
            };
            // 只解析 meta 字段，避免完整 Checkpoint 反序列化开销
            #[derive(Deserialize)]
            struct MetaOnly {
                meta: CheckpointMeta,
            }
            if let Ok(meta_only) = serde_json::from_str::<MetaOnly>(&json) {
                index.push(meta_only.meta);
            }
        }
        // 按创建时间排序
        index.sort_by_key(|m| m.created_at);
        info!("从磁盘重建检查点索引: {} 条", index.len());
        Ok(index)
    }
}

// =============================================================================
// Diff 辅助函数
// =============================================================================

/// 归一化行尾为 `\n`，消除 CRLF/LF 差异对 diff 的干扰。
///
/// 背景：基线（写前）内容读取与当前磁盘内容读取可能因 Agent 写盘换行风格
/// 不一致而出现 CRLF vs LF 差异；`TextDiff::from_lines` 按整行（含行尾字节）
/// 比较，一旦行尾不同会把每一行都判定为 replace，导致"很小的修改"被统计成
/// 整文件 +N -N（如 +7524 -7524）。归一化后再比较，只统计真实内容变化。
fn normalize_line_endings(content: &str) -> String {
    content.replace("\r\n", "\n")
}

/// 生成 unified diff 格式的补丁文本
///
/// 使用 similar 库的 TextDiff 逐行比较，输出 unified diff 格式。
/// 比较前统一行尾为 `\n`，避免 CRLF/LF 差异导致整文件被误判为全量变更。
fn generate_unified_diff(path: &str, old_content: &str, new_content: &str) -> String {
    use similar::TextDiff;

    let old = normalize_line_endings(old_content);
    let new = normalize_line_endings(new_content);
    let diff = TextDiff::from_lines(&old, &new);
    let mut output = String::new();
    output.push_str(&format!("--- a/{}\n", path));
    output.push_str(&format!("+++ b/{}\n", path));

    for hunk in diff.unified_diff().context_radius(3).iter_hunks() {
        output.push_str(&hunk.to_string());
    }

    output
}

/// 统计 diff 的新增和删除行数
fn count_diff_lines(old_content: &str, new_content: &str) -> (usize, usize) {
    use similar::TextDiff;

    let old = normalize_line_endings(old_content);
    let new = normalize_line_endings(new_content);
    let diff = TextDiff::from_lines(&old, &new);
    let mut added = 0usize;
    let mut removed = 0usize;

    for op in diff.ops() {
        match op.tag() {
            // 注意：一个 op 可能覆盖连续多行，必须按 range 长度累加；
            // 只 +1 会把"连续插入 N 行"统计成 1 行，导致徽标行数严重偏小。
            similar::DiffTag::Insert => added += op.new_range().len(),
            similar::DiffTag::Delete => removed += op.old_range().len(),
            similar::DiffTag::Replace => {
                // Replace 操作包含旧行（删除）和新行（新增）
                removed += op.old_range().len();
                added += op.new_range().len();
            }
            similar::DiffTag::Equal => {}
        }
    }

    (added, removed)
}

/// 将任意文件路径（绝对/相对/反斜杠）规范化为项目根相对路径（正斜杠）。
/// 若输入已是相对路径（不匹配 project_root），则只做分隔符规范化；
/// 若是绝对路径且落在 project_root 下，则剥离 project_root 前缀。
fn normalize_to_project_relative(file_path: &str, project_root: &std::path::Path) -> String {
    let normalized_slashes = file_path.replace('\\', "/");
    let p = std::path::Path::new(&normalized_slashes);
    if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(project_root) {
            rel.to_string_lossy().replace('\\', "/")
        } else {
            normalized_slashes
        }
    } else {
        normalized_slashes
    }
}

// =============================================================================
// CheckpointCallback 实现
// =============================================================================

/// 检查点回调包装器
///
/// 包装 CheckpointManager 并满足 sinocode-tools 中 CheckpointCallback trait 的接口要求。
/// CheckpointManager 自身已使用内部可变性，因此 wrapper 不再额外加锁，
/// 避免 create_checkpoint 等异步方法持锁跨 await。
///
/// 额外职责：跟踪"当前会话"中每个被修改文件的基线检查点 ID。
/// 每次写操作前创建的检查点保存了文件修改前的状态，记录 `file_path -> checkpoint_id`
/// 映射，供前端"任务完成总结"展示单个文件的 diff 并支持一键确认/还原。
pub struct CheckpointCallbackWrapper {
    /// 共享的检查点管理器
    inner: Arc<CheckpointManager>,
    /// 当前会话内被修改文件 → 变更记录（含基线检查点 ID 与是否新增）
    /// 用 std Mutex 保护，仅在同步块内持锁，不跨 await。
    session_changes: std::sync::Mutex<std::collections::HashMap<String, SessionFileChange>>,
    /// 当前会话内每个被修改文件的"写前基线"（在主代理线程、写操作执行前同步捕获）。
    /// 不依赖 git、不受后台快照竞态影响，保证非版本管理工作区也能稳定统计行数。
    session_baselines: std::sync::Mutex<std::collections::HashMap<String, SessionBaseline>>,
    /// 轮次检查点注册表：按用户消息发送顺序记录每个轮次的回退目标检查点
    round_checkpoints: std::sync::Mutex<Vec<RoundCheckpointInfo>>,
}

/// 会话级"写前基线"。
///
/// 在 `record_session_change`（写操作真正执行前）由主代理线程同步读取文件内容生成，
/// 因此无论是否 git 版本管理、也无论后台快照是否竞态，都是可靠的"修改前"参照，
/// 用于任务总结中该文件增删行数的精确统计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBaseline {
    /// 文件路径（项目根相对，正斜杠）
    pub file_path: String,
    /// 写前磁盘上是否存在该文件
    pub existed: bool,
    /// 写前完整内容（existed=true 时可能有值；读取失败/过大则为 None）
    pub content: Option<String>,
}

/// 轮次回退检查点信息（供前端"回退到本轮聊天之前的状态"）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoundCheckpointInfo {
    /// 轮次序号（自 0 递增，对应每条用户消息）
    pub round_index: usize,
    /// 该轮的回退目标检查点 ID
    pub checkpoint_id: String,
    /// 创建该轮检查点时的对话消息数（用于回退后截断消息）
    pub message_count: usize,
    /// 该轮的用户消息原文（用于前端匹配展示）
    pub user_message: String,
}

/// 会话内单个文件变更记录（供前端展示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionFileChange {
    /// 文件路径（相对于项目根目录）
    pub file_path: String,
    /// 基线检查点 ID（保存了该文件本次修改前的状态）
    pub baseline_checkpoint_id: String,
    /// 该文件是否为本轮"新增"（首次记录时磁盘上尚不存在）。
    /// 新增文件即使本轮后续又被多次修改/覆盖，仍应计为新增而非修改。
    #[serde(default)]
    pub was_new: bool,
    /// 最近修改时间（Unix 毫秒），用于按"最近修改"排序展示
    #[serde(default)]
    pub last_modified: u64,
}

impl CheckpointCallbackWrapper {
    /// 从 CheckpointManager 创建回调包装器。
    /// 启动时从检查点目录加载上次会话未决的文件变更记录，以便 App 重启后继续展示。
    pub fn new(manager: CheckpointManager) -> Self {
        let persist_path = manager.storage_dir().join(SESSION_CHANGES_FILE);
        // 上次会话可能遗留未接受/未拒绝的变更，恢复以便 App 重启后继续展示
        let restored: std::collections::HashMap<String, SessionFileChange> =
            std::fs::read_to_string(&persist_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
        if !restored.is_empty() {
            tracing::info!("恢复上次会话未决文件变更 {} 条", restored.len());
        }
        let map = restored
            .into_iter()
            .map(|(k, mut v)| {
                v.file_path = k.clone();
                (k, v)
            })
            .collect();
        // 写前基线同样要恢复：基线检查点会被超限 GC，git HEAD 在改动已提交时也与
        // 当前内容一致，二者都无法再还原"写前内容"；只保留内存基线会导致 App 重启后
        // 文件变动列表的行数全部退化为 0（前端 +N/-M 徽标因此不渲染）。
        let baselines_path = manager.storage_dir().join(SESSION_BASELINES_FILE);
        let restored_baselines: std::collections::HashMap<String, SessionBaseline> =
            std::fs::read_to_string(&baselines_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
        let project_root = manager.project_root().to_path_buf();
        let baselines = restored_baselines
            .into_values()
            .map(|mut b| {
                let norm = normalize_to_project_relative(&b.file_path, &project_root);
                b.file_path = norm.clone();
                (norm, b)
            })
            .collect();
        Self {
            inner: Arc::new(manager),
            session_changes: std::sync::Mutex::new(map),
            session_baselines: std::sync::Mutex::new(baselines),
            round_checkpoints: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// 会话变更记录持久化文件路径（位于当前项目检查点目录下）
    fn session_changes_persist_path(&self) -> std::path::PathBuf {
        self.inner.storage_dir().join(SESSION_CHANGES_FILE)
    }

    /// 将当前会话变更记录写入磁盘（捕获 IO 失败，不阻塞主流程）
    fn persist_session_changes(&self) {
        let data = {
            let map = self
                .session_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.clone()
        };
        if let Ok(json) = serde_json::to_string(&data) {
            if std::fs::write(self.session_changes_persist_path(), json).is_err() {
                tracing::warn!("写入会话变更记录到磁盘失败");
            }
        }
    }

    /// 将会话写前基线写入磁盘（捕获 IO 失败，不阻塞主流程）。
    ///
    /// 基线内容最长 4MiB/文件，仅在实际记录/清理时写一次；持久化后即使基线检查点
    /// 被 GC、改动被提交，App 重启后仍能还原"写前内容"并算出正确的增删行数。
    fn persist_session_baselines(&self) {
        let data = {
            let map = self
                .session_baselines
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.clone()
        };
        let path = self.inner.storage_dir().join(SESSION_BASELINES_FILE);
        if let Ok(json) = serde_json::to_string(&data) {
            if std::fs::write(&path, json).is_err() {
                tracing::warn!("写入会话写前基线到磁盘失败");
            }
        }
    }

    /// 获取内部管理器的共享引用
    pub fn manager(&self) -> Arc<CheckpointManager> {
        self.inner.clone()
    }

    /// 获取检查点数量
    pub fn checkpoint_count(&self) -> usize {
        self.inner.checkpoint_count()
    }

    /// 获取检查点列表快照
    pub fn list_checkpoints_snapshot(&self) -> Vec<crate::checkpoint::CheckpointMeta> {
        self.inner.list_checkpoints()
    }

    /// 记录一个文件被修改（关联到其基线检查点）
    ///
    /// 仅当该文件在本次会话中尚未被记录时写入最早（基线）检查点 ID，
    /// 保证后续 diff/还原都基于"本次修改前"的状态。
    /// 该写操作在工具真正写文件前调用（钩子），此时若目标文件尚不存在，
    /// 说明它是本轮"新增"文件，标记 was_new=true，使其统计为"新增"而非"修改"。
    ///
    /// 路径规范化（R3-DEDUPE-FIX）：无论调用方传入相对/绝对路径，均统一归为
    /// 项目根相对路径（正斜杠）作为 HashMap key，避免同文件在 session_changes
    /// 中同时存"相对"和"绝对"两条记录，导致前端只显示其中一条、行数统计
    /// 丢失其他文件。
    pub fn record_session_change(&self, file_path: &str, checkpoint_id: &str) {
        let normalized = normalize_to_project_relative(file_path, self.inner.project_root());
        // was_new 判定以规范化后的相对路径为准（磁盘不存在 = 新增）
        let is_new = !self.inner.project_root().join(&normalized).exists();
        let now = Utc::now().timestamp_millis() as u64;
        let mut first_record = false;
        {
            let mut map = self
                .session_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !map.contains_key(&normalized) {
                first_record = true;
            }
            map.entry(normalized.clone())
                .and_modify(|c| c.last_modified = now)
                .or_insert_with(|| SessionFileChange {
                    file_path: normalized.clone(),
                    baseline_checkpoint_id: checkpoint_id.to_string(),
                    was_new: is_new,
                    last_modified: now,
                });
        }
        // 首次记录该文件时：在主代理线程、写操作真正执行前，**同步**捕获"写前内容"
        // 作为会话基线。这既不依赖 git、也不受后台快照"竞态捕获为写后内容"影响，
        // 保证非版本管理/非 git 工作区也能稳定显示文件变动行数。
        if first_record {
            self.capture_session_baseline(&normalized, !is_new);
        } else if self
            .session_baselines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&normalized)
            .is_none()
        {
            // 记录从磁盘恢复（App 重启）或由旧版本写入、内存中没有基线时，
            // 在本次写操作真正执行前补捕一次写前内容，避免只能回退到已被 GC 的
            // 基线检查点 / 与当前内容相同的 git HEAD，导致行数统计为 0。
            self.capture_session_baseline(&normalized, !is_new);
        }
        self.persist_session_changes();
        self.persist_session_baselines();
    }

    /// 同步捕获某文件的会话级"写前基线"（写操作执行前调用）。
    /// 已在缓存中则跳过（保留最早的一次基线）。读失败/内容过大时 content=None，仍保留 existed 标记。
    fn capture_session_baseline(&self, normalized: &str, existed: bool) {
        let mut bl = self
            .session_baselines
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if bl.contains_key(normalized) {
            return;
        }
        let content = if existed {
            // 限制单文件捕获大小，避免超大文件（如 node_modules 产物）阻塞主线程太久
            const MAX_CAPTURE_BYTES: u64 = 4 * 1024 * 1024; // 4MiB
            match std::fs::metadata(self.inner.project_root().join(normalized)) {
                Ok(m) if m.len() <= MAX_CAPTURE_BYTES => {
                    // 同样按字节读再解码：GBK 文件用 read_to_string 会返回 None，
                    // 基线内容丢失后变更面板会把整份文件当成新增。
                    std::fs::read(self.inner.project_root().join(normalized))
                        .ok()
                        .map(|bytes| sinocode_tools::decode_output(&bytes))
                }
                _ => None,
            }
        } else {
            None
        };
        bl.insert(
            normalized.to_string(),
            SessionBaseline {
                file_path: normalized.to_string(),
                existed,
                content,
            },
        );
    }

    /// 获取某文件在本次会话中的"写前基线"（无则 None）。
    ///
    /// 用于任务总结的增删行数统计：优先使用该基线对当前磁盘内容做精确 diff，
    /// 完全不依赖 git/检查点，非版本管理工作区同样可靠。
    pub fn session_baseline(&self, file_path: &str) -> Option<SessionBaseline> {
        let normalized = normalize_to_project_relative(file_path, self.inner.project_root());
        self.session_baselines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&normalized)
            .cloned()
    }

    /// 获取本次会话中被修改的文件及基线检查点 ID 列表
    ///
    /// R3-DEDUPE-FIX：加载时对每条记录的 file_path 再做一次规范化，
    /// 合并历史遗留的"同文件多条相对/绝对路径键"到一条（取较早/较可信的基线）。
    pub fn session_changes(&self) -> Vec<SessionFileChange> {
        let map = self
            .session_changes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let project_root = self.inner.project_root();

        // 先规范化每条记录的 key/file_path，再以规范化路径为键做二次合并
        let mut merged: std::collections::BTreeMap<String, SessionFileChange> =
            std::collections::BTreeMap::new();
        for (k, v) in map.iter() {
            let norm = normalize_to_project_relative(k, project_root);
            let mut entry = v.clone();
            entry.file_path = norm.clone();
            match merged.get_mut(&norm) {
                Some(existing) => {
                    // 保留较老（先写）的基线检查点与 was_new 标记；last_modified 取较新
                    if entry.last_modified > existing.last_modified {
                        existing.last_modified = entry.last_modified;
                    }
                }
                None => {
                    merged.insert(norm, entry);
                }
            }
        }
        // 若规范化合并改变了 map 的形状，立即回写以免后续仍存双条目
        if merged.len() != map.len() {
            drop(map); // 先释放锁才能重新获取 mut
            let mut guard = self
                .session_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.clear();
            guard.extend(merged.iter().map(|(k, v)| (k.clone(), v.clone())));
            drop(guard);
            self.persist_session_changes();
        }

        let mut items: Vec<SessionFileChange> = merged.into_values().collect();
        // 按最近修改时间倒序，保证前端"最近修改的 3 个文件"语义
        items.sort_by_key(|b| std::cmp::Reverse(b.last_modified));
        items
    }

    /// 移除一个文件的变更记录（该文件被还原/确认后不再跟踪）
    pub fn remove_session_change(&self, file_path: &str) {
        // 兼容前端传入的绝对路径/反斜杠：同时尝试原始 key 与规范化 key
        let normalized = {
            let p = std::path::Path::new(file_path);
            if p.is_absolute() {
                p.strip_prefix(self.inner.project_root())
                    .unwrap_or(p)
                    .to_string_lossy()
                    .replace('\\', "/")
            } else {
                file_path.replace('\\', "/")
            }
        };
        {
            let mut map = self
                .session_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.remove(file_path);
            map.remove(&normalized);
        }
        // 基线同步移除：否则文件被接受/还原后基线仍占用磁盘并在下次写入时
        // 被误当作"本次修改前内容"，导致行数统计跨轮次串味。
        {
            let mut baselines = self
                .session_baselines
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            baselines.remove(file_path);
            baselines.remove(&normalized);
        }
        self.persist_session_changes();
        self.persist_session_baselines();
    }

    /// 清空本次会话的文件变更记录（新会话开始时调用）
    pub fn clear_session_changes(&self) {
        {
            let mut map = self
                .session_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.clear();
        }
        {
            let mut baselines = self
                .session_baselines
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            baselines.clear();
        }
        self.persist_session_changes();
        self.persist_session_baselines();
    }

    /// 创建"轮次检查点"并登记到注册表
    ///
    /// 在用户消息进入 Agent 处理前调用，保存当前对话与文件状态作为该轮的回退目标。
    /// 返回该轮次的序号（自 0 递增）；失败时返回 None（不阻断主流程）。
    pub async fn create_round_checkpoint(
        &self,
        user_message: &str,
        session_id: Option<&str>,
        conversation: &[serde_json::Value],
    ) -> Option<usize> {
        // 发号是 read-modify-write（读高水位 → 创建检查点 → 写回高水位），
        // 同项目多窗口/多进程并发开轮时必须串行，否则会拿到同一个轮次号（#3）。
        // 锁覆盖整个发号过程；拿锁失败时降级为无锁发号并告警，不阻断主流程。
        let _round_lock = match acquire_round_index_lock(self.inner.storage_dir(), session_id).await
        {
            Ok(lock) => Some(lock),
            Err(e) => {
                warn!(
                    "获取轮次号发号锁失败，降级为无锁发号（并发下可能重号）: {}",
                    e
                );
                None
            }
        };
        // GUI 路径下每条用户消息都会新建一个 CheckpointCallbackWrapper（见
        // chat.rs::send_message_impl），其内存注册表初始为空；若继续用 reg.len()
        // 作轮次号，则每轮都会得到 0，前端点第 N 轮回退时 find_round_checkpoint(N)
        // 必然落空。改以持久化检查点的 round_index 最大值 +1 作为下一轮次号。
        // 但轮次检查点与写检查点共用 max_checkpoints 预算：一轮内写检查点超过
        // 预算时 GC 会把所有轮次检查点清掉，「最大值 +1」随之回到 0，与本会话
        // 已用过的轮次号重复（前端按「第 N 条用户消息」编号，点早期轮次回退会
        // 命中最新一轮的检查点，静默回退到错误状态）。故再与持久化高水位取 max，
        // 保证轮次号只进不退、GC 后不重号。
        let storage_next = self
            .inner
            .list_checkpoints()
            .iter()
            .filter(|meta| meta.session_id.as_deref() == session_id)
            .filter_map(|meta| meta.round_index)
            .max()
            .map_or(0, |max| max + 1);
        let high_water_path = self
            .inner
            .storage_dir()
            .join(round_high_water_file_name(session_id));
        let persisted_next = match std::fs::read_to_string(&high_water_path) {
            Ok(s) => match s.trim().parse::<usize>() {
                Ok(n) => n,
                Err(e) => {
                    // 高水位损坏/为空时降级为 0，GC 后会重号：必须留可观测痕迹（#2）。
                    warn!(
                        "轮次号高水位文件损坏，已降级为 0（GC 后可能重号，建议修复或删除该文件后重建）: {}: {}",
                        high_water_path.display(),
                        e
                    );
                    0
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => {
                warn!(
                    "读取轮次号高水位文件失败，已降级为 0（GC 后可能重号）: {}: {}",
                    high_water_path.display(),
                    e
                );
                0
            }
        };
        let round_index = storage_next.max(persisted_next);

        {
            let mut reg = self
                .round_checkpoints
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            reg.push(RoundCheckpointInfo {
                round_index,
                checkpoint_id: String::new(), // 占位，创建成功后由全量重建填充
                message_count: conversation.len(),
                user_message: user_message.to_string(),
            });
        }

        let desc = format!("本轮聊天开始（D{}）", round_index + 1);
        match self
            .inner
            .create_round_checkpoint(
                round_index,
                session_id.map(str::to_string),
                desc,
                vec![],
                conversation,
            )
            .await
        {
            Ok(checkpoint_id) => {
                // 以持久化结果为准全量重建注册表：新建 wrapper 的内存表
                // 初始只有当前一轮，不重建会导致历史轮次 find_round_checkpoint 落空。
                self.rebuild_round_checkpoints_from_storage(session_id);
                // 持久化轮次号高水位：即使本轮检查点日后被 GC，后续轮次也不会
                // 复用其轮次号。失败仅告警（退化为「存活最大值 +1」，不阻断主流程）。
                if let Err(e) =
                    atomic_write_json(&high_water_path, &(round_index + 1).to_string()).await
                {
                    warn!("持久化轮次号高水位失败: {}", e);
                }
                info!("已创建轮次检查点 D{}: {}", round_index + 1, checkpoint_id);
                Some(round_index)
            }
            Err(e) => {
                warn!("创建轮次检查点失败: {}", e);
                // 创建失败时移除占位，避免留下无效回退目标
                let mut reg = self
                    .round_checkpoints
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                reg.retain(|r| r.round_index != round_index);
                None
            }
        }
    }

    /// 获取所有轮次检查点信息（按轮次升序）
    pub fn list_round_checkpoints(&self) -> Vec<RoundCheckpointInfo> {
        self.round_checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 按轮次序号查找回退目标检查点 ID
    pub fn find_round_checkpoint(&self, round_index: usize) -> Option<RoundCheckpointInfo> {
        self.round_checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|r| r.round_index == round_index)
            .cloned()
    }

    /// 清空轮次检查点注册表（切换会话/新会话时调用，避免跨会话串扰）
    pub fn clear_round_checkpoints(&self) {
        self.round_checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// R41-FIX: 从持久化检查点重建轮次注册表。
    ///
    /// 问题：`round_checkpoints` 是内存 Vec，切换/重载会话时被清空但不恢复，
    /// 导致用户点"回退到本轮"时 `find_round_checkpoint` 返回 None。
    /// 解决：从磁盘上持久化的 `CheckpointMeta`（含 round_index 字段）
    /// 重建内存注册表，使重载会话后回退功能仍可用。
    pub fn rebuild_round_checkpoints_from_storage(&self, session_id: Option<&str>) {
        let mut reg = self
            .round_checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 不再因 reg 非空而跳过：create_round_checkpoint 在新建 wrapper 上
        // 只压入了当前一轮的占位项，必须全量重建才能覆盖历史轮次。
        // 按会话过滤：同一项目多个会话共享检查点目录，只收录当前会话的轮次
        // 检查点（legacy 检查点 session_id=None，只对 None 会话可见）。
        let checkpoints = self.inner.list_checkpoints();
        let mut rebuilt: Vec<RoundCheckpointInfo> = checkpoints
            .into_iter()
            .filter(|meta| meta.session_id.as_deref() == session_id)
            .filter_map(|meta| {
                meta.round_index.map(|idx| RoundCheckpointInfo {
                    round_index: idx,
                    checkpoint_id: meta.id,
                    message_count: meta.message_count,
                    user_message: String::new(), // 持久化时未存原文，留空
                })
            })
            .collect();
        rebuilt.sort_by_key(|r| r.round_index);
        *reg = rebuilt;
    }
}

#[async_trait::async_trait]
impl CheckpointCallback for CheckpointCallbackWrapper {
    /// 在写操作前自动创建检查点（后台子代理模式）
    ///
    /// Checkpoint Writer 子代理：使用 `create_checkpoint_background`
    /// 在后台 tokio 任务中完成文件快照，不阻塞主代理工具执行。
    /// 检查点创建失败时仅记录警告，不阻断工具执行。
    async fn create_checkpoint_before_write(&self, description: &str, affected_files: Vec<String>) {
        let cp_id = self.inner.create_checkpoint_background(
            CheckpointTrigger::FileModified,
            description.to_string(),
            affected_files.clone(),
            vec![], // 自动检查点不保存对话历史
        );
        // 记录每个受影响文件到其基线检查点
        for f in &affected_files {
            self.record_session_change(f, &cp_id);
        }
        debug!(
            "写操作前已调度后台检查点: {}（{} 个文件）",
            cp_id,
            affected_files.len()
        );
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
    async fn is_git_available() -> bool {
        tokio::process::Command::new("git")
            .arg("--version")
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// 在指定目录运行 git 命令，返回值字符串
    async fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = tokio::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .expect("git 命令执行失败");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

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

    /// `atomic_write_json` 并发写同一目标时，临时文件必须各自唯一。
    ///
    /// 回归：旧实现固定用 `path.with_extension("json.tmp")` 作为临时名，
    /// 而 `create_checkpoint_background` 由 `tokio::spawn` 并发执行、各自
    /// `save_index()`，于是多个任务会抢写同一个 tmp：先完成的 rename 走它，
    /// 后完成的 rename 找不到源文件 → `Err`（检查点索引静默丢失），
    /// 极端交错下还会把别人的半截内容 rename 成正式文件。
    /// 修复后临时名带 pid + 自增序号（与 `session_store` 同口径），
    /// 所有并发写入都应成功，且最终文件内容是其中一次写入的完整结果。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_atomic_write_json_concurrent_writers_do_not_collide() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(INDEX_FILE_NAME);

        // 32 个并发写入，内容互不相同且足够大，放大交错窗口
        let payloads: Vec<String> = (0..32)
            .map(|i| serde_json::to_string_pretty(&vec![i; 256]).unwrap())
            .collect();

        let mut handles = Vec::new();
        for payload in payloads.clone() {
            let target = path.clone();
            handles.push(tokio::spawn(async move {
                atomic_write_json(&target, &payload).await
            }));
        }

        let mut failures = Vec::new();
        for h in handles {
            match h.await.expect("写入任务不应 panic") {
                Ok(()) => {}
                Err(e) => failures.push(e.to_string()),
            }
        }
        assert!(
            failures.is_empty(),
            "并发原子写不应有失败（旧实现固定 tmp 名会 rename 失败）: {:?}",
            failures
        );

        // 最终文件必须是某一次写入的**完整**内容，不能是半截或空文件
        let final_content = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(
            payloads.contains(&final_content),
            "最终内容必须是某次写入的完整结果，实际长度 {}",
            final_content.len()
        );

        // 不应残留任何临时文件
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不应残留临时文件: {:?}", leftovers);
    }

    /// 回归：GUI 每条用户消息都会新建 CheckpointCallbackWrapper（内存注册表为空），
    /// 轮次号必须跨 wrapper 递增，否则前端点第 N 轮回退时找不到目标检查点。
    #[tokio::test]
    async fn test_round_checkpoint_index_across_fresh_wrappers() {
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let mk_manager = || {
            CheckpointManager::new(
                project_dir.path().to_path_buf(),
                storage_dir.path().to_path_buf(),
                10,
            )
            .unwrap()
        };
        let conversation = vec![serde_json::json!({"role": "user", "content": "q"})];

        // 模拟三条用户消息：每条都在发送时新建 wrapper（GUI 路径的真实行为）。
        // 必须在上一次 checkpoint 持久化之后再建 manager，使其 new() 加载到最新索引。
        let first = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            first
                .create_round_checkpoint("q1", None, &conversation)
                .await,
            Some(0)
        );

        let second = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            second
                .create_round_checkpoint("q2", None, &conversation)
                .await,
            Some(1)
        );

        let third = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            third
                .create_round_checkpoint("q3", None, &conversation)
                .await,
            Some(2)
        );

        // 回退侧拿到的是最新 wrapper，重建后必须能按 0/1/2 找到各自检查点
        let rewind_side = super::CheckpointCallbackWrapper::new(mk_manager());
        rewind_side.rebuild_round_checkpoints_from_storage(None);
        let r0 = rewind_side.find_round_checkpoint(0).expect("round 0");
        let r1 = rewind_side.find_round_checkpoint(1).expect("round 1");
        let r2 = rewind_side.find_round_checkpoint(2).expect("round 2");
        assert_ne!(r0.checkpoint_id, r1.checkpoint_id);
        assert_ne!(r1.checkpoint_id, r2.checkpoint_id);
    }

    /// 回归（2026-12-22 审计 #1）：同一项目下多个会话共享检查点目录，
    /// 轮次号必须按会话隔离。会话 B 点「第 1 轮」不得命中会话 A 残留的检查点。
    ///
    /// 旧实现：`rebuild_round_checkpoints_from_storage` 灌入全部磁盘检查点，
    /// `find_round_checkpoint(0)` 取列表里第一个 round_index==0 —— 也就是先创建的
    /// 会话 A 的检查点；会话 B 回退会还原成 A 的文件状态并截断 B 的消息。
    #[tokio::test]
    async fn test_round_checkpoint_isolated_per_session() {
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let mk_manager = || {
            CheckpointManager::new(
                project_dir.path().to_path_buf(),
                storage_dir.path().to_path_buf(),
                100,
            )
            .unwrap()
        };
        let conversation = vec![serde_json::json!({"role": "user", "content": "q"})];

        // 会话 A 先产生两轮
        let a = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            a.create_round_checkpoint("a1", Some("sess-a"), &conversation)
                .await,
            Some(0)
        );
        assert_eq!(
            a.create_round_checkpoint("a2", Some("sess-a"), &conversation)
                .await,
            Some(1)
        );
        a.rebuild_round_checkpoints_from_storage(Some("sess-a"));
        let a0 = a.find_round_checkpoint(0).expect("A round 0").checkpoint_id;
        let a1 = a.find_round_checkpoint(1).expect("A round 1").checkpoint_id;

        // 会话 B 在共享同一存储目录的同一项目中从 0 开始编号
        let b = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            b.create_round_checkpoint("b1", Some("sess-b"), &conversation)
                .await,
            Some(0),
            "会话 B 首轮必须是 0（前端会话内 0 基编号），不得沿用会话 A 的高水位"
        );
        assert_eq!(
            b.create_round_checkpoint("b2", Some("sess-b"), &conversation)
                .await,
            Some(1)
        );
        b.rebuild_round_checkpoints_from_storage(Some("sess-b"));
        let b0 = b.find_round_checkpoint(0).expect("B round 0").checkpoint_id;
        let b1 = b.find_round_checkpoint(1).expect("B round 1").checkpoint_id;

        assert_ne!(b0, a0, "会话 B 第 1 轮不得命中会话 A 的检查点");
        assert_ne!(b1, a1, "会话 B 第 2 轮不得命中会话 A 的检查点");
        assert_eq!(
            b.find_round_checkpoint(0).unwrap().checkpoint_id,
            b0,
            "会话 B 第 1 轮必须稳定解析到自己的检查点"
        );

        // 旧行为复现：不过滤 session_id 时 round_index==0 的首个匹配就是会话 A 的检查点
        let manager = mk_manager();
        let old_hit = manager
            .list_checkpoints()
            .into_iter()
            .find(|m| m.round_index == Some(0))
            .expect("存在 round 0 检查点");
        assert_eq!(old_hit.id, a0, "旧逻辑（无会话过滤）必然命中会话 A");
        assert_ne!(old_hit.id, b0);

        // 持久化元数据确实带上了会话归属
        let meta_b = manager
            .list_checkpoints()
            .into_iter()
            .find(|m| m.id == b0)
            .expect("B 的检查点在索引中");
        assert_eq!(meta_b.session_id.as_deref(), Some("sess-b"));
    }

    /// 兼容回归：旧检查点（session_id=None）归为 legacy，不参与新会话匹配；
    /// 旧全局高水位 `round_next_index.txt` 也不得把新会话的轮次号抬高。
    #[tokio::test]
    async fn test_legacy_round_checkpoint_not_matched_by_new_session() {
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let mk_manager = || {
            CheckpointManager::new(
                project_dir.path().to_path_buf(),
                storage_dir.path().to_path_buf(),
                100,
            )
            .unwrap()
        };
        let conversation = vec![serde_json::json!({"role": "user", "content": "q"})];

        // 旧入口（无会话上下文）产生一轮：走旧的全局高水位文件
        let legacy = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            legacy
                .create_round_checkpoint("old", None, &conversation)
                .await,
            Some(0)
        );
        legacy.rebuild_round_checkpoints_from_storage(None);
        let legacy_id = legacy.find_round_checkpoint(0).unwrap().checkpoint_id;
        let legacy_high_water = storage_dir.path().join(super::ROUND_NEXT_INDEX_FILE);
        assert_eq!(
            std::fs::read_to_string(&legacy_high_water).unwrap(),
            "1",
            "前提：旧全局高水位已被 legacy 轮次写过"
        );

        // 新会话（带 session_id）：从 0 重新开始，不受 legacy 全局高水位影响
        let new_session = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            new_session
                .create_round_checkpoint("new", Some("sess-new"), &conversation)
                .await,
            Some(0),
            "新会话首轮必须从 0 起，不得被旧全局高水位抬高"
        );
        new_session.rebuild_round_checkpoints_from_storage(Some("sess-new"));
        let new_id = new_session.find_round_checkpoint(0).unwrap().checkpoint_id;
        assert_ne!(
            new_id, legacy_id,
            "新会话第 1 轮不得命中 legacy 检查点（session_id=None）"
        );

        // legacy 入口仍能看到旧检查点（向后兼容，不删除任何磁盘检查点）
        let legacy_view = super::CheckpointCallbackWrapper::new(mk_manager());
        legacy_view.rebuild_round_checkpoints_from_storage(None);
        assert_eq!(
            legacy_view.find_round_checkpoint(0).unwrap().checkpoint_id,
            legacy_id
        );
        assert!(
            legacy_view.find_round_checkpoint(1).is_none(),
            "新会话的轮次不得混入 legacy 视图"
        );
    }

    /// 回归：GC 把轮次检查点全部清掉后，轮次号不得重号。
    ///
    /// 轮次检查点与每次写操作的自动检查点共用同一 `max_checkpoints` 预算；
    /// 一轮内写检查点超过预算时，`cleanup` 按最旧前缀删除，会把**所有**轮次
    /// 检查点清掉。若仍按「存活检查点 round_index 最大值 +1」发号，下一轮会
    /// 回到 0，与本会话第一轮已用过的轮次号重复：前端按「第 N 条用户消息」
    /// 编号（ChatPanel.tsx roundIndexByRenderIndex），点第一轮「回退」会命中
    /// 最新一轮的检查点，静默回退到错误状态。本测试锁死：轮次检查点全部被
    /// GC 后，新轮次号继续递增，且 find_round_checkpoint(0) 不得解析到新轮次。
    #[tokio::test]
    async fn test_round_checkpoint_index_not_reused_after_gc() {
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let mk_manager = || {
            CheckpointManager::new(
                project_dir.path().to_path_buf(),
                storage_dir.path().to_path_buf(),
                3, // 小预算：3 个写检查点即可把轮次检查点挤出索引
            )
            .unwrap()
        };
        let conversation = vec![serde_json::json!({"role": "user", "content": "q"})];

        let first = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            first
                .create_round_checkpoint("q1", None, &conversation)
                .await,
            Some(0)
        );

        // 写检查点涌入：GC 删最旧前缀，轮次 0 的检查点被清掉
        let manager = mk_manager();
        for i in 0..3 {
            manager
                .create_checkpoint(
                    CheckpointTrigger::FileModified,
                    format!("write {i}"),
                    vec![],
                    &[],
                )
                .await
                .unwrap();
        }
        assert!(
            manager
                .list_checkpoints()
                .iter()
                .all(|m| m.round_index.is_none()),
            "前提：轮次检查点应已全部被 GC"
        );

        // 下一轮（新建 wrapper，GUI 真实行为）：不得重新使用轮次号 0
        let second = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            second
                .create_round_checkpoint("q2", None, &conversation)
                .await,
            Some(1),
            "GC 后轮次号必须继续递增，不得回到 0 重号"
        );
        assert!(
            second.find_round_checkpoint(0).is_none(),
            "轮次 0 的检查点已被 GC，不得解析到新轮次的检查点（错误回退目标）"
        );

        // 重启（新 manager 加载同一存储）后轮次号仍不回退
        let third = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            third
                .create_round_checkpoint("q3", None, &conversation)
                .await,
            Some(2)
        );
    }

    /// 回归（2026-12-22 审计 #2）：高水位文件损坏时不得静默降级。
    ///
    /// 旧实现 `.ok().and_then(|s| s.parse().ok()).unwrap_or(0)` 把「文件损坏」
    /// 与「首次运行（文件不存在）」合并处理，损坏后只能从存活检查点重算，
    /// GC 过一轮就重号，且没有任何日志痕迹。本测试锁死：损坏时必须发出 WARN。
    #[tokio::test]
    async fn test_round_checkpoint_high_water_corrupt_emits_warn() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tracing::instrument::WithSubscriber;

        #[derive(Clone)]
        struct WarnCapture(Arc<AtomicUsize>);
        impl tracing::Subscriber for WarnCapture {
            fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {
            }
            fn event(&self, event: &tracing::Event<'_>) {
                if *event.metadata().level() == tracing::Level::WARN {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            fn enter(&self, _span: &tracing::span::Id) {}
            fn exit(&self, _span: &tracing::span::Id) {}
        }

        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let mk_manager = || {
            CheckpointManager::new(
                project_dir.path().to_path_buf(),
                storage_dir.path().to_path_buf(),
                3,
            )
            .unwrap()
        };
        let conversation = vec![serde_json::json!({"role": "user", "content": "q"})];

        // 先正常发一轮（高水位=1），再用 3 个写检查点把轮次检查点挤出 GC
        let first = super::CheckpointCallbackWrapper::new(mk_manager());
        assert_eq!(
            first
                .create_round_checkpoint("q1", None, &conversation)
                .await,
            Some(0)
        );
        let manager = mk_manager();
        for i in 0..3 {
            manager
                .create_checkpoint(
                    CheckpointTrigger::FileModified,
                    format!("write {i}"),
                    vec![],
                    &[],
                )
                .await
                .unwrap();
        }
        assert!(
            manager
                .list_checkpoints()
                .iter()
                .all(|m| m.round_index.is_none()),
            "前提：轮次检查点应已全部被 GC"
        );

        // 写坏高水位文件，逼迫发号只能走降级分支
        let high_water_path = storage_dir.path().join(super::ROUND_NEXT_INDEX_FILE);
        assert!(high_water_path.exists(), "前提：高水位文件已生成");
        std::fs::write(&high_water_path, "not-a-number").unwrap();

        let warn_count = Arc::new(AtomicUsize::new(0));
        let second = super::CheckpointCallbackWrapper::new(mk_manager());
        let round_index = second
            .create_round_checkpoint("q2", None, &conversation)
            .with_subscriber(WarnCapture(warn_count.clone()))
            .await;
        assert_eq!(round_index, Some(0), "损坏时仍应降级发号，不阻断主流程");
        assert!(
            warn_count.load(Ordering::SeqCst) >= 1,
            "高水位文件损坏必须发出 warn，旧实现静默降级无法观测"
        );
    }

    /// 回归（2026-12-22 审计 #3）：同项目多实例并发开轮时必须串行发号，不得重号。
    ///
    /// 旧实现读取高水位→创建检查点→写回高水位全程无锁；并发任务会在
    /// 第一次写回前都读到 0，全部拿到同一轮次号。新实现用跨进程文件锁串行化。
    #[tokio::test]
    async fn test_round_checkpoint_concurrent_wrappers_get_unique_indices() {
        const N: usize = 8;
        let project_dir = TempDir::new().unwrap();
        let storage_dir = TempDir::new().unwrap();
        let conversation =
            std::sync::Arc::new(vec![serde_json::json!({"role": "user", "content": "q"})]);

        let tasks: Vec<_> = (0..N)
            .map(|i| {
                let project = project_dir.path().to_path_buf();
                let storage = storage_dir.path().to_path_buf();
                let conversation = conversation.clone();
                tokio::spawn(async move {
                    let manager = CheckpointManager::new(project, storage, 100).unwrap();
                    let wrapper = super::CheckpointCallbackWrapper::new(manager);
                    wrapper
                        .create_round_checkpoint(&format!("q{i}"), None, &conversation)
                        .await
                })
            })
            .collect();

        let mut indices = Vec::new();
        for task in tasks {
            indices.push(task.await.unwrap().expect("轮次检查点创建失败"));
        }
        indices.sort_unstable();
        assert_eq!(
            indices,
            (0..N).collect::<Vec<_>>(),
            "并发发号必须唯一且连续，实际: {}",
            indices
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
    }

    /// F19 回归：轮次号发号锁按会话隔离；其他会话持锁不得阻塞本会话发号，
    /// 避免全局单锁慢 IO 超 10s 后一并降级为无锁发号而重号。
    #[tokio::test]
    async fn test_round_index_lock_isolated_per_session() {
        let (_project_dir, storage_dir, _) = create_test_manager();
        let holder = super::acquire_round_index_lock(storage_dir.path(), Some("sess-a"))
            .await
            .expect("获取会话 A 的发号锁");

        // 会话 B 的锁文件不同，可立即获取；同一会话仍被串行化。
        let other = super::acquire_round_index_lock(storage_dir.path(), Some("sess-b")).await;
        assert!(other.is_ok(), "不同会话的发号锁必须互不阻塞");
        assert_ne!(
            super::round_index_lock_file_name(Some("sess-a")),
            super::round_index_lock_file_name(Some("sess-b"))
        );
        assert_eq!(
            super::round_index_lock_file_name(None),
            super::ROUND_NEXT_LOCK_FILE,
            "legacy 路径仍沿用旧全局锁文件"
        );
        drop(holder);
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
        let (project_dir, _storage_dir, manager) = create_test_manager();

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

    /// 检查点回滚的对话快照必须保住消息稳定 id。
    ///
    /// 生产端（`impl_step` / `run_loop`）用 `persisted_message_value` 写入带 id 的
    /// 形状，消费端（`review.rs` 的 /rewind、TUI 的 ConversationRestored）直接按
    /// `ChatMessage` 反序列化读回。此前生产端用 `to_value(m)`，而 `ChatMessage`
    /// 的自定义 Serialize 有意不输出 id —— 回滚后的历史 id 全丢，落盘再按内容
    /// 派生，导出条目与 `context_edit.target_id` 立刻指向不存在的历史。
    #[tokio::test]
    async fn test_checkpoint_conversation_snapshot_preserves_message_ids() {
        let (project_dir, _storage_dir, manager) = create_test_manager();
        let test_file = project_dir.path().join("ids.txt");
        tokio::fs::write(&test_file, "x").await.unwrap();

        let messages = [
            sinocode_models::types::ChatMessage::user("用户问题"),
            sinocode_models::types::ChatMessage::assistant("助手回答"),
        ];
        let ids: Vec<String> = messages.iter().map(|m| m.id.clone().unwrap()).collect();
        let conversation: Vec<serde_json::Value> = messages
            .iter()
            .map(|m| crate::session_store::persisted_message_value(m).unwrap())
            .collect();

        let checkpoint_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "修改了 ids.txt".to_string(),
                vec!["ids.txt".to_string()],
                &conversation,
            )
            .await
            .unwrap();

        let full = manager.get_checkpoint(&checkpoint_id).await.unwrap();
        let restored: Vec<sinocode_models::types::ChatMessage> = full
            .conversation_snapshot
            .iter()
            .map(|v| serde_json::from_value(v.clone()).unwrap())
            .collect();
        let restored_ids: Vec<String> = restored.iter().map(|m| m.id.clone().unwrap()).collect();
        assert_eq!(restored_ids, ids, "检查点快照必须原样带回消息 id");
    }

    /// 回归测试：git 仓库中 create_checkpoint_background 也必须保存 file_snapshots
    ///
    /// 此前仅当 git_tree_hash.is_none()（git 快照失败/非 git 仓库）才保存文件快照，
    /// git 仓库中基线检查点 file_snapshots 恒为空 → diff_checkpoint_file_with_current
    /// 找不到快照报错 → 任务总结"文件变动"的增删行数全部显示 0。
    #[tokio::test]
    async fn test_background_checkpoint_saves_snapshots_in_git_repo() {
        let (project_dir, _storage_dir, manager) = create_test_manager();

        // 初始化 git 仓库，确保 create_git_snapshot 成功（走 git 快照路径）
        let git_init = std::process::Command::new("git")
            .arg("init")
            .current_dir(project_dir.path())
            .output();
        if git_init.is_err() || !git_init.unwrap().status.success() {
            eprintln!("git 不可用，跳过回归测试");
            return;
        }

        // 创建文件并加入 git index（git write-tree 需要内容在 index 中）
        let test_file = project_dir.path().join("test.txt");
        tokio::fs::write(&test_file, "hello\nworld\n")
            .await
            .unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "test.txt"])
            .current_dir(project_dir.path())
            .output();

        let conversation = vec![serde_json::json!({"role": "user", "content": "test"})];
        let manager = std::sync::Arc::new(manager);
        let cp_id = manager.create_checkpoint_background(
            CheckpointTrigger::AutoBeforeWrite,
            "写操作前自动检查点".to_string(),
            vec!["test.txt".to_string()],
            conversation,
        );

        // 后台任务异步保存，轮询等待检查点落盘
        let mut checkpoint = None;
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if let Ok(c) = manager.get_checkpoint(&cp_id).await {
                checkpoint = Some(c);
                break;
            }
        }
        let checkpoint = checkpoint.expect("后台检查点应在 5s 内保存完成");

        assert!(
            !checkpoint.file_snapshots.is_empty(),
            "git 仓库中后台检查点也应保存文件快照"
        );
        assert_eq!(checkpoint.file_snapshots[0].path, "test.txt");
        assert!(
            checkpoint.file_snapshots[0].content.is_some(),
            "快照内容不应为空"
        );
    }

    /// 回归测试：`read_git_tree_file` 能从 git 树哈希读取基线文件内容
    ///
    /// 用于 `diff_checkpoint_file_with_current` 的降级恢复——历史基线检查点缺失
    /// per-file 快照时，从检查点记录的 git 树哈希读取基线内容，保证行数统计可用。
    #[tokio::test]
    async fn test_read_git_tree_file_falls_back_to_git_commit() {
        // git 不可用时跳过
        if !is_git_available().await {
            eprintln!("git 不可用，跳过");
            return;
        }

        let (project_dir, _storage_dir, _manager) = create_test_manager();
        let root = project_dir.path();
        let file_path = "sample.txt";

        // 初始化 git 仓库并提交「基线」内容
        run_git(root, &["init"]).await;
        // 设置 user 以便 commit
        let _ = run_git(root, &["config", "user.email", "test@example.com"]).await;
        let _ = run_git(root, &["config", "user.name", "Test"]).await;
        tokio::fs::write(root.join(file_path), "\nline0\nline1\nline2\n")
            .await
            .unwrap();
        run_git(root, &["add", file_path]).await;
        run_git(root, &["commit", "-m", "baseline"]).await;

        // 从 HEAD 得到树哈希，作为基线检查点记录的 git_tree_hash
        let tree_hash = run_git(root, &["rev-parse", "HEAD:"])
            .await
            .trim()
            .to_string();
        assert!(!tree_hash.is_empty());

        // 修改磁盘内容（模拟"当前"状态）
        tokio::fs::write(
            root.join(file_path),
            "\nline0\nline1\nline2\nline3\nline4\n",
        )
        .await
        .unwrap();

        // read_git_tree_file 应返回基线（HEAD 时）的 4 行内容
        let old = CheckpointManager::read_git_tree_file(root, &tree_hash, file_path)
            .await
            .unwrap();
        let old = old.expect("应从 git 树读到基线内容");
        assert_eq!(old.lines().count(), 4, "基线应为 4 行（含首空行）");
        assert!(!old.contains("line3"), "基线不应包含后续新行");
    }

    /// 回归测试：后台快照被"竞态捕获为写后内容"时，
    /// `diff_checkpoint_file_with_current` 用 git HEAD 兜底，仍能算出正确行数。
    ///
    /// 背景：write 工具执行前自动检查点走 `tokio::spawn` 后台快照，可能比写工具
    /// 更晚抓到文件内容 → 快照 = 当前（写后）内容 → old==new 判定为"未变化"，
    /// 行数统计为 0。此测试模拟该情形，验证 HEAD 兜底恢复"写前"基线。
    #[tokio::test]
    async fn test_diff_race_snapshot_falls_back_to_git_head() {
        if !is_git_available().await {
            eprintln!("git 不可用，跳过");
            return;
        }

        let (project_dir, _storage_dir, manager) = create_test_manager();
        let root = project_dir.path();
        let file_path = "sample.txt";

        // 基线：HEAD 提交 2 行
        run_git(root, &["init"]).await;
        let _ = run_git(root, &["config", "user.email", "test@example.com"]).await;
        let _ = run_git(root, &["config", "user.name", "Test"]).await;
        tokio::fs::write(root.join(file_path), "line1\nline2\n")
            .await
            .unwrap();
        run_git(root, &["add", file_path]).await;
        run_git(root, &["commit", "-m", "baseline"]).await;

        // 模拟竞态：磁盘已是写后内容（3 行），随后 create_checkpoint 捕获到的就是
        // 这 3 行（等同"后台快照晚于写工具抓到写后内容"）；而 HEAD 仍是 2 行基线。
        tokio::fs::write(root.join(file_path), "line1\nline2\nline3\n")
            .await
            .unwrap();
        let cp_id = manager
            .create_checkpoint(
                crate::checkpoint::CheckpointTrigger::Manual,
                "race".into(),
                vec![file_path.to_string()],
                &[],
            )
            .await
            .unwrap();

        let diff = manager
            .diff_checkpoint_file_with_current(&cp_id, file_path)
            .await
            .unwrap();
        // 快照(=3 行) == 当前(3 行)，但 HEAD(2 行) != 当前 → 应回填 HEAD 得出"增 1 行"
        assert_eq!(diff.diff_type, crate::checkpoint::FileDiffType::Modified);
        let patch = diff.patch.clone().unwrap_or_default();
        assert!(
            patch.contains("line3"),
            "应基于 HEAD 基线生成含新增 line3 的 diff，实际: {}",
            patch
        );
        // 统计增行应为 1（line3），删行为 0
        let added = patch
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++ "))
            .count();
        let removed = patch
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("--- "))
            .count();
        assert_eq!(added, 1, "新增行数应为 1");
        assert_eq!(removed, 0, "删除行数应为 0");
    }

    /// 回归测试：**非 git / 非版本管理**工作区也能稳定统计文件变动行数。
    ///
    /// `record_session_change` 在写操作执行前同步捕获"写前基线"，任何仓库形态都不
    /// 依赖后台快照竞态。此处用普通临时目录（无 git）验证：修改后 diff 仍能算出正确增删行数。
    #[tokio::test]
    async fn test_session_baseline_counts_lines_without_git() {
        let (project_dir, _storage_dir, manager) = create_test_manager();
        let root = project_dir.path();
        let file_path = "a.txt";

        // 非 git 目录下的既有文件：写前 2 行
        tokio::fs::write(root.join(file_path), "line1\nline2\n")
            .await
            .unwrap();

        let w = CheckpointCallbackWrapper::new(manager);
        // 模拟"写操作前"记录变更 → 同步捕获写前基线
        w.record_session_change(file_path, "cp_baseline");

        let base = w.session_baseline(file_path).expect("写前基线应被同步捕获");
        assert!(base.existed, "写前文件应已存在");
        assert_eq!(
            base.content
                .as_deref()
                .map(|c| c.lines().count())
                .unwrap_or(0),
            2
        );

        // 写工具真正执行：改到 3 行
        tokio::fs::write(root.join(file_path), "line1\nline2\nline3\n")
            .await
            .unwrap();

        // 用会话基线对当前磁盘 diff → 应得到 修改 +1 行
        let diff = w
            .manager()
            .diff_with_session_baseline(file_path, base.existed, base.content)
            .await
            .unwrap()
            .expect("非 git 下也应能基于写前基线生成 diff");
        assert_eq!(diff.diff_type, crate::checkpoint::FileDiffType::Modified);
        let patch = diff.patch.unwrap_or_default();
        let added = patch
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++ "))
            .count();
        let removed = patch
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("--- "))
            .count();
        assert_eq!(added, 1, "非 git 下新增行数应为 1");
        assert_eq!(removed, 0, "非 git 下删除行数应为 0");
    }

    /// GBK 编码的既有文件：会话基线必须能读出内容，diff 也不能报错。
    ///
    /// 旧实现两处都用 `read_to_string`：捕获基线时静默返回 `None`（整份文件被当成
    /// 新增），读取当前内容时直接报「stream did not contain valid UTF-8」。
    #[tokio::test]
    async fn test_session_baseline_decodes_gbk_file() {
        let (project_dir, _storage_dir, manager) = create_test_manager();
        let root = project_dir.path();
        let file_path = "gbk.txt";

        // GBK 字节："你好\n世界\n"
        let gbk_old: &[u8] = &[0xC4, 0xE3, 0xBA, 0xC3, 0x0A, 0xCA, 0xC0, 0xBD, 0xE7, 0x0A];
        tokio::fs::write(root.join(file_path), gbk_old)
            .await
            .unwrap();

        let w = CheckpointCallbackWrapper::new(manager);
        w.record_session_change(file_path, "cp_gbk_baseline");

        let base = w.session_baseline(file_path).expect("写前基线应被同步捕获");
        assert!(base.existed, "写前文件应已存在");
        assert_eq!(
            base.content.as_deref(),
            Some("你好\n世界\n"),
            "GBK 基线内容应被正确解码，而不是 None"
        );

        // 再写入 GBK 的 "你好\n世界\n新增\n"，多一行
        let gbk_new: &[u8] = &[
            0xC4, 0xE3, 0xBA, 0xC3, 0x0A, 0xCA, 0xC0, 0xBD, 0xE7, 0x0A, 0xD0, 0xC2, 0xD4, 0xF6,
            0x0A,
        ];
        tokio::fs::write(root.join(file_path), gbk_new)
            .await
            .unwrap();

        let diff = w
            .manager()
            .diff_with_session_baseline(file_path, base.existed, base.content)
            .await
            .expect("GBK 文件的会话基线 diff 不应报错")
            .expect("GBK 文件也应能生成 diff");
        assert_eq!(diff.diff_type, crate::checkpoint::FileDiffType::Modified);
        let patch = diff.patch.unwrap_or_default();
        let added = patch
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++ "))
            .count();
        let removed = patch
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("--- "))
            .count();
        assert_eq!(added, 1, "GBK 文件新增行数应为 1");
        assert_eq!(removed, 0, "GBK 文件删除行数应为 0");
    }

    /// GBK 编码的既有文件：检查点 diff 的两条生产路径都不能报错。
    ///
    /// `diff_with_current`（GUI「文件变动」列表）与
    /// `diff_checkpoint_file_with_current`（单文件 diff）此前都用
    /// `read_to_string` 读当前内容，GBK 文件直接报
    /// 「stream did not contain valid UTF-8」，整个变动视图打不开。
    #[tokio::test]
    async fn test_checkpoint_diff_decodes_gbk_file() {
        let (project_dir, _storage_dir, manager) = create_test_manager();
        let root = project_dir.path();
        let file_path = "gbk_cp.txt";

        // GBK 字节："你好\n世界\n"
        let gbk_old: &[u8] = &[0xC4, 0xE3, 0xBA, 0xC3, 0x0A, 0xCA, 0xC0, 0xBD, 0xE7, 0x0A];
        tokio::fs::write(root.join(file_path), gbk_old)
            .await
            .unwrap();

        let conversation = vec![serde_json::json!({"role": "user", "content": "改一行"})];
        let cp_id = manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "GBK 基线".to_string(),
                vec![file_path.to_string()],
                &conversation,
            )
            .await
            .unwrap();

        // 再写入 GBK 的 "你好\n世界\n新增\n"，多一行
        let gbk_new: &[u8] = &[
            0xC4, 0xE3, 0xBA, 0xC3, 0x0A, 0xCA, 0xC0, 0xBD, 0xE7, 0x0A, 0xD0, 0xC2, 0xD4, 0xF6,
            0x0A,
        ];
        tokio::fs::write(root.join(file_path), gbk_new)
            .await
            .unwrap();

        let all = manager
            .diff_with_current(&cp_id)
            .await
            .expect("GBK 文件的整体 diff 不应报错");
        let entry = all
            .file_diffs
            .iter()
            .find(|d| d.path == file_path)
            .expect("变动列表应包含该文件");
        // snapshot_file 对 GBK 字节按十六进制 BINARY 前缀存储（R13-CKPT-002），
        // 与 decode_output 后的当前文本不可直接比较，故整体 diff 只校验类型。
        assert_eq!(entry.diff_type, FileDiffType::Modified);

        let one = manager
            .diff_checkpoint_file_with_current(&cp_id, file_path)
            .await
            .expect("GBK 文件的单文件 diff 不应报错");
        assert_eq!(one.diff_type, FileDiffType::Modified);
        // 基线是 1 行 hex 串，当前是 3 行文本：整段替换 → +3 -1
        assert_eq!(
            one.lines_added, 3,
            "GBK 文件 hex 基线替换为 3 行文本应为 +3"
        );
        assert_eq!(one.lines_removed, 1, "GBK 文件 hex 基线替换应为 -1");
    }

    /// 会话变更：新增文件标记 was_new，且记录持久化后新实例能恢复
    #[test]
    fn test_session_change_was_new_and_persistence() {
        let (project_dir, storage_dir, manager) = create_test_manager();
        // 现有文件（磁盘上已存在）
        std::fs::write(project_dir.path().join("exist.txt"), "v1").unwrap();

        let w = CheckpointCallbackWrapper::new(manager);
        w.record_session_change("exist.txt", "cp_exist");
        w.record_session_change("new.txt", "cp_new");

        let s = w.session_changes();
        assert_eq!(s.len(), 2);
        let exist = s.iter().find(|c| c.file_path == "exist.txt").unwrap();
        assert!(!exist.was_new, "已存在文件不应标记为新增");
        let new_file = s.iter().find(|c| c.file_path == "new.txt").unwrap();
        assert!(new_file.was_new, "本轮新增文件应标记 was_new");
        assert_eq!(new_file.baseline_checkpoint_id, "cp_new");

        // 模拟 App 重启：用同一存储目录重建 wrapper，应恢复上次未决记录
        let manager2 = CheckpointManager::new(
            project_dir.path().to_path_buf(),
            storage_dir.path().to_path_buf(),
            50,
        )
        .unwrap();
        let w2 = CheckpointCallbackWrapper::new(manager2);
        let s2 = w2.session_changes();
        assert_eq!(s2.len(), 2, "重启后应恢复未决变更记录");
        assert!(
            s2.iter()
                .find(|c| c.file_path == "new.txt")
                .unwrap()
                .was_new,
            "重启后新增标记应保持"
        );

        // 移除后持久化：再重启不应包含该文件
        w2.remove_session_change("exist.txt");
        drop(w2);
        let manager3 = CheckpointManager::new(
            project_dir.path().to_path_buf(),
            storage_dir.path().to_path_buf(),
            50,
        )
        .unwrap();
        let w3 = CheckpointCallbackWrapper::new(manager3);
        assert_eq!(w3.session_changes().len(), 1);
        assert!(
            w3.session_changes()
                .iter()
                .all(|c| c.file_path == "new.txt"),
            "移除的文件不应再被恢复"
        );
    }

    /// 回归测试：写前基线随会话变更记录持久化，App 重启后行数统计仍可用。
    ///
    /// 背景：基线检查点会被超限 GC，改动提交后 git HEAD 也与当前内容一致，
    /// 二者都无法还原"写前内容"。若基线仅存内存，重启后 `get_session_changes`
    /// 只能得到 0/0，前端 +N/-M 徽标不渲染。
    #[tokio::test]
    async fn test_session_baseline_persists_across_restart() {
        let (project_dir, storage_dir, manager) = create_test_manager();
        let root = project_dir.path().to_path_buf();
        std::fs::write(root.join("a.txt"), "line1\nline2\n").unwrap();

        let w = CheckpointCallbackWrapper::new(manager);
        w.record_session_change("a.txt", "cp_baseline");
        // 写工具执行：2 行 -> 4 行（+2 -0）
        std::fs::write(root.join("a.txt"), "line1\nline2\nline3\nline4\n").unwrap();

        // 模拟 App 重启：同一存储目录重建 wrapper
        let manager2 =
            CheckpointManager::new(root.clone(), storage_dir.path().to_path_buf(), 50).unwrap();
        let w2 = CheckpointCallbackWrapper::new(manager2);

        let base = w2
            .session_baseline("a.txt")
            .expect("重启后应恢复写前基线（否则行数退化为 0）");
        assert!(base.existed);
        assert_eq!(base.content.as_deref(), Some("line1\nline2\n"));

        let diff = w2
            .manager()
            .diff_with_session_baseline("a.txt", base.existed, base.content)
            .await
            .unwrap()
            .expect("应按恢复的基线算出 diff");
        assert_eq!(diff.lines_added, 2, "新增行数应为 2");
        assert_eq!(diff.lines_removed, 0, "删除行数应为 0");
    }

    /// 回归测试：从磁盘恢复的变更记录若缺少基线（旧版本数据），
    /// 下次写前记录时必须补捕，而不是永久退化为 0 行数。
    #[test]
    fn test_restored_change_recaptures_missing_baseline() {
        let (project_dir, storage_dir, _manager) = create_test_manager();
        let root = project_dir.path().to_path_buf();
        std::fs::write(root.join("a.txt"), "v1\n").unwrap();

        // 模拟旧版本遗留：只有变更记录，没有基线文件
        let legacy: std::collections::HashMap<String, SessionFileChange> = [(
            "a.txt".to_string(),
            SessionFileChange {
                file_path: "a.txt".to_string(),
                baseline_checkpoint_id: "cp_gc".to_string(),
                was_new: false,
                last_modified: 1,
            },
        )]
        .into_iter()
        .collect();
        std::fs::write(
            storage_dir.path().join(SESSION_CHANGES_FILE),
            serde_json::to_string(&legacy).unwrap(),
        )
        .unwrap();

        let manager2 =
            CheckpointManager::new(root.clone(), storage_dir.path().to_path_buf(), 50).unwrap();
        let w = CheckpointCallbackWrapper::new(manager2);
        assert!(
            w.session_baseline("a.txt").is_none(),
            "旧数据没有基线文件，恢复后应为空"
        );

        // 下一次写操作前记录：应补捕当前（写前）内容作为基线
        w.record_session_change("a.txt", "cp_new");
        let base = w
            .session_baseline("a.txt")
            .expect("既有条目缺基线时应在写前补捕");
        assert!(base.existed);
        assert_eq!(base.content.as_deref(), Some("v1\n"));
    }

    /// 测试创建检查点（文件不存在的情况）
    #[tokio::test]
    async fn test_create_checkpoint_nonexistent_file() {
        let (_project_dir, _storage_dir, manager) = create_test_manager();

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
        let (project_dir, _storage_dir, manager) = create_test_manager();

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
        assert_eq!(
            tokio::fs::read_to_string(&test_file).await.unwrap(),
            "修改后的内容"
        );

        // 回滚
        let result = manager.rewind(&checkpoint_id).await.unwrap();

        assert_eq!(result.checkpoint_id, checkpoint_id);
        assert!(result.restored_files.contains(&"test.txt".to_string()));
        assert_eq!(
            tokio::fs::read_to_string(&test_file).await.unwrap(),
            "原始内容"
        );
    }

    /// 测试回滚上一个检查点
    #[tokio::test]
    async fn test_rewind_last() {
        let (project_dir, _storage_dir, manager) = create_test_manager();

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
        assert_eq!(
            tokio::fs::read_to_string(&test_file).await.unwrap(),
            "版本2"
        );
    }

    /// 测试回滚时删除新建文件
    #[tokio::test]
    async fn test_rewind_delete_new_file() {
        let (project_dir, _storage_dir, manager) = create_test_manager();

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
        let (project_dir, _storage_dir, manager) = create_test_manager();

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
        let (project_dir, _storage_dir, manager) = create_test_manager();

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
        assert_eq!(
            checkpoint.file_snapshots[0].content,
            Some("hello".to_string())
        );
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

        let hash1 = CheckpointManager::compute_file_hash(&file_path)
            .await
            .unwrap();
        let hash2 = CheckpointManager::compute_file_hash(&file_path)
            .await
            .unwrap();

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
            round_index: Some(3),
            session_id: Some("sess-1".to_string()),
        };

        let json = serde_json::to_string(&meta).unwrap();
        let deserialized: CheckpointMeta = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, "test-id");
        assert_eq!(deserialized.trigger, CheckpointTrigger::Manual);
        assert_eq!(deserialized.affected_files.len(), 2);
        assert_eq!(deserialized.message_count, 5);
        assert_eq!(deserialized.subagent_id, Some("sub-1".to_string()));
        assert_eq!(deserialized.round_index, Some(3));
        assert_eq!(deserialized.session_id.as_deref(), Some("sess-1"));
    }

    /// 兼容：旧检查点 JSON 无 `session_id` 字段时必须仍可反序列化，并归为 legacy（None）。
    #[test]
    fn test_meta_legacy_json_without_session_id_deserializes() {
        let json = r#"{"id":"old-cp","created_at":"2026-01-01T00:00:00Z","trigger":"manual","description":"d","affected_files":[],"message_count":1,"subagent_id":null,"round_index":2}"#;
        let meta: CheckpointMeta = serde_json::from_str(json).expect("旧检查点 JSON 必须可读");
        assert_eq!(meta.session_id, None, "无 session_id 的旧检查点归为 legacy");
        assert_eq!(meta.round_index, Some(2));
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
        let (project_dir, _storage_dir, manager) = create_test_manager();

        // 创建多个文件
        let file1 = project_dir.path().join("src/main.rs");
        let file2 = project_dir.path().join("src/lib.rs");
        tokio::fs::create_dir_all(project_dir.path().join("src"))
            .await
            .unwrap();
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
        tokio::fs::write(&file1, "fn main() { println!(\"hello\"); }")
            .await
            .unwrap();
        tokio::fs::write(&file2, "pub mod test;\npub mod new;")
            .await
            .unwrap();

        // 回滚
        let result = manager.rewind(&checkpoint_id).await.unwrap();
        assert_eq!(result.restored_files.len(), 2);
        assert_eq!(
            tokio::fs::read_to_string(&file1).await.unwrap(),
            "fn main() {}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&file2).await.unwrap(),
            "pub mod test;"
        );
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

    #[tokio::test]
    async fn test_diff_checkpoints() {
        use tempfile::TempDir;

        let project_dir = TempDir::new().unwrap();
        let storage_dir = project_dir.path().join(".checkpoints");
        let manager =
            CheckpointManager::new(project_dir.path().to_path_buf(), storage_dir, 10).unwrap();

        // 创建第一个检查点（包含一个文件）
        let file1 = project_dir.path().join("main.rs");
        tokio::fs::write(&file1, "fn main() {\n    println!(\"hello\");\n}\n")
            .await
            .unwrap();

        let cp1 = manager
            .create_checkpoint(
                CheckpointTrigger::FileCreated,
                "创建 main.rs".to_string(),
                vec!["main.rs".to_string()],
                &[],
            )
            .await
            .unwrap();

        // 修改文件后创建第二个检查点
        tokio::fs::write(&file1, "fn main() {\n    println!(\"world\");\n}\n")
            .await
            .unwrap();

        let cp2 = manager
            .create_checkpoint(
                CheckpointTrigger::FileModified,
                "修改 main.rs".to_string(),
                vec!["main.rs".to_string()],
                &[],
            )
            .await
            .unwrap();

        // 比较两个检查点
        let diff = manager.diff_checkpoints(&cp1, &cp2).await.unwrap();
        assert_eq!(diff.from_checkpoint_id, cp1);
        assert_eq!(diff.to_checkpoint_id, cp2);
        assert_eq!(diff.changed_files, 1);
        assert_eq!(diff.file_diffs.len(), 1);
        assert_eq!(diff.file_diffs[0].path, "main.rs");
        assert_eq!(diff.file_diffs[0].diff_type, FileDiffType::Modified);
        assert!(diff.file_diffs[0].patch.is_some());
        assert!(diff.lines_added > 0 || diff.lines_removed > 0);
    }

    #[tokio::test]
    async fn test_diff_with_current() {
        use tempfile::TempDir;

        let project_dir = TempDir::new().unwrap();
        let storage_dir = project_dir.path().join(".checkpoints");
        let manager =
            CheckpointManager::new(project_dir.path().to_path_buf(), storage_dir, 10).unwrap();

        // 创建文件并检查点
        let file1 = project_dir.path().join("app.rs");
        tokio::fs::write(&file1, "fn app() {}\n").await.unwrap();

        let cp = manager
            .create_checkpoint(
                CheckpointTrigger::FileCreated,
                "创建 app.rs".to_string(),
                vec!["app.rs".to_string()],
                &[],
            )
            .await
            .unwrap();

        // 修改文件（不创建新检查点）
        tokio::fs::write(&file1, "fn app() {\n    // updated\n}\n")
            .await
            .unwrap();

        // 比较检查点与当前状态
        let diff = manager.diff_with_current(&cp).await.unwrap();
        assert_eq!(diff.from_checkpoint_id, cp);
        assert_eq!(diff.to_checkpoint_id, "current");
        assert_eq!(diff.changed_files, 1);
        assert_eq!(diff.file_diffs[0].diff_type, FileDiffType::Modified);
    }

    #[test]
    fn test_generate_unified_diff() {
        let old = "line1\nline2\nline3\n";
        let new = "line1\nline2_modified\nline3\n";
        let patch = generate_unified_diff("test.rs", old, new);
        assert!(patch.contains("--- a/test.rs"));
        assert!(patch.contains("+++ b/test.rs"));
        assert!(patch.contains("line2"));
        assert!(patch.contains("line2_modified"));
    }

    #[test]
    fn test_unified_diff_line_prefixes_countable() {
        // 验证 similar 生成的 hunk 行均以 '+'(新增)/'-'(删除)/空格(上下文)开头，
        // 可被 count_diff_lines(patch, '+') 的 "以+开头且非++开头" 规则可靠统计
        let old = "line1\nline2\nline3\n";
        let new = "line1\nline2_modified\nline3\nline4\n";
        let patch = generate_unified_diff("test.rs", old, new);
        let mut plus = 0usize;
        let mut minus = 0usize;
        let mut hunk_lines = 0usize;
        for line in patch.lines().skip(2) {
            // skip 掉 ---/+++ 两个文件头
            if line.starts_with('+') && !line.starts_with("++") {
                plus += 1;
            }
            if line.starts_with('-') && !line.starts_with("--") {
                minus += 1;
            }
            if line.starts_with("@@") {
                hunk_lines += 1;
            }
        }
        // 修改 1 行 = 新增1 + 删除1；追加 1 行 = 新增1
        assert_eq!(plus, 2, "patch 应含 2 个新增行:\n{}", patch);
        assert_eq!(minus, 1, "patch 应含 1 个删除行:\n{}", patch);
        assert!(hunk_lines >= 1);
    }

    #[test]
    fn test_count_diff_lines() {
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\nd\n";
        let (added, removed) = count_diff_lines(old, new);
        assert!(added >= 1);
        assert!(removed >= 1);
    }

    #[test]
    fn test_crlf_lf_line_ending_difference_not_counted_as_full_file() {
        // 回归：基线为 CRLF、当前为 LF，且仅真实修改 1 行。
        // 修复前 `TextDiff::from_lines` 会把每行行尾差异都判为 replace，
        // 导致整文件 +N -N；修复后仅统计真实变化的那一行。
        // 同一份 5 行内容：基线写成 CRLF、当前写成 LF，仅第 2 行内容被真实修改。
        // 归一化后两边只剩那 1 行差异，行尾差异不应被计入。
        let base: Vec<String> = (0..5)
            .map(|i| {
                if i == 2 {
                    "line2_edited".to_string()
                } else {
                    format!("line{}", i)
                }
            })
            .collect();
        let old_crlf = base.join("\r\n"); // 基线：CRLF
        let new_lf = base.join("\n"); // 当前：LF（与基线内容完全相同，仅行尾不同）

        let (added, removed) = count_diff_lines(&old_crlf, &new_lf);
        // 内容相同、仅行尾不同 → 归一化后无任何真实变更
        assert_eq!(added, 0, "CRLF/LF 差异不应产生新增行，实际 added={}", added);
        assert_eq!(
            removed, 0,
            "CRLF/LF 差异不应产生删除行，实际 removed={}",
            removed
        );

        let patch = generate_unified_diff("test.rs", &old_crlf, &new_lf);
        assert!(
            !patch.contains("line0\r"),
            "patch 中不应残留 CRLF 行尾:\n{}",
            patch
        );
    }

    #[test]
    fn test_identical_content_ignoring_line_ending_is_unchanged() {
        // 同内容、仅行尾不同（CRLF vs LF）→ 归一化后无 diff，patch 为空
        let old = "a\r\nb\r\nc\r\n";
        let new = "a\nb\nc\n";
        let patch = generate_unified_diff("test.rs", old, new);
        assert_eq!(
            patch, "--- a/test.rs\n+++ b/test.rs\n",
            "行尾差异不应产生 hunk:\n{}",
            patch
        );
        let (added, removed) = count_diff_lines(old, new);
        assert_eq!(added, 0);
        assert_eq!(removed, 0);
    }
}
