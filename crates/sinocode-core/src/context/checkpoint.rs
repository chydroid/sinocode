// =============================================================================
// SinoCode Core - 上下文：Checkpoint 记忆系统
// =============================================================================

use super::*;

// =============================================================================
// Checkpoint 记忆系统
// =============================================================================
// 对标 MiMo-Code 的 checkpoint 记忆系统：
// - checkpoint.md：会话级检查点，记录关键决策和已完成操作
// - MEMORY.md：项目级持久记忆，跨会话保留
// - 压缩时自动生成 checkpoint
// - 上下文重建时注入 checkpoint + 保留尾部消息

/// Checkpoint 记忆的最大字符数
pub(super) const CHECKPOINT_MAX_CHARS: usize = 8_000;
/// MEMORY.md 的最大字符数
pub(super) const MEMORY_MAX_CHARS: usize = 10_000;

/// Checkpoint 记忆管理器
///
/// 管理项目级 `.sinocode/` 目录下的 checkpoint 和 memory 文件。
/// 在上下文压缩时自动生成 checkpoint 摘要，在上下文重建时注入。
pub struct CheckpointManager {
    /// 项目根目录
    project_root: PathBuf,
    /// `.sinocode/` 目录路径
    sinocode_dir: PathBuf,
}

impl CheckpointManager {
    /// 创建 CheckpointManager
    pub fn new(project_root: &Path) -> Self {
        let sinocode_dir = project_root.join(".sinocode");
        Self {
            project_root: project_root.to_path_buf(),
            sinocode_dir,
        }
    }

    /// 返回 `.sinocode/` 目录路径（用于日志输出）
    pub fn sinocode_dir(&self) -> &Path {
        &self.sinocode_dir
    }

    /// 返回项目根目录路径
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// 确保 `.sinocode/` 目录存在
    fn ensure_dir(&self) -> CoreResult<()> {
        if !self.sinocode_dir.exists() {
            std::fs::create_dir_all(&self.sinocode_dir)?;
        }
        Ok(())
    }

    /// checkpoint.md 文件路径
    fn checkpoint_path(&self) -> PathBuf {
        self.sinocode_dir.join("checkpoint.md")
    }

    /// MEMORY.md 文件路径
    fn memory_path(&self) -> PathBuf {
        self.sinocode_dir.join("MEMORY.md")
    }

    /// 保存 checkpoint 内容
    ///
    /// 在上下文压缩时调用，将 LLM 生成的摘要写入 checkpoint.md
    pub fn save_checkpoint(&self, content: &str) -> CoreResult<()> {
        self.ensure_dir()?;
        let truncated = if content.len() > CHECKPOINT_MAX_CHARS {
            let cut = content_char_boundary(content, CHECKPOINT_MAX_CHARS);
            &content[..cut]
        } else {
            content
        };
        // R15-DEEP-029: 改用原子写入，避免写入过程中崩溃导致 checkpoint 损坏，
        // 下次会话恢复时上下文断裂。
        sinocode_tools::atomic_write_file_sync(&self.checkpoint_path(), truncated.as_bytes())?;
        debug!("Checkpoint 已保存 ({} 字符)", truncated.chars().count()); // R13-F15: 显示字符数而非字节数
        Ok(())
    }

    /// 加载 checkpoint 内容
    ///
    /// 在上下文重建时调用，返回 checkpoint.md 的内容
    pub fn load_checkpoint(&self) -> Option<String> {
        let path = self.checkpoint_path();
        match std::fs::read_to_string(&path) {
            Ok(content) if !content.trim().is_empty() => {
                let truncated = if content.len() > CHECKPOINT_MAX_CHARS {
                    let cut = content_char_boundary(&content, CHECKPOINT_MAX_CHARS);
                    content[..cut].to_string()
                } else {
                    content
                };
                Some(truncated)
            }
            _ => None,
        }
    }

    /// 追加内容到 MEMORY.md
    ///
    /// 将重要信息（用户偏好、关键决策等）追加到项目级持久记忆
    pub fn append_memory(&self, entry: &str) -> CoreResult<()> {
        self.ensure_dir()?;
        // R15-DEEP-030: 修复 load_memory 失败导致用户记忆被清空的严重 bug。
        // 原实现 load_memory().unwrap_or_default() 在文件读取失败（权限/IO 错误）时
        // 静默返回空字符串，随后整体写回会覆盖原有记忆，一次磁盘故障即清空用户全部记忆。
        // 修复：直接读取并区分"文件不存在"（正常，返回空）和"读取失败"（错误，向上传递）。
        let existing = match std::fs::read_to_string(self.memory_path()) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                tracing::error!(
                    "读取 MEMORY.md 失败 ({}): {}，拒绝写入以保护已有记忆",
                    self.memory_path().display(),
                    e
                );
                return Err(CoreError::IoError(e));
            }
        };
        let mut content = existing;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(entry);
        // 超限时截断，保留最新的内容
        if content.len() > MEMORY_MAX_CHARS {
            // 修复：直接切片 content[start..] 会因 start 不在 UTF-8 字符边界上而 panic。
            // 先用 floor_char_boundary 向前找到最近的字符边界，再切片。
            let mut start = content.len() - MEMORY_MAX_CHARS;
            // 向前扫描到字符边界（content[start..] 需要合法 UTF-8）
            while start < content.len() && !content.is_char_boundary(start) {
                start += 1;
            }
            // 进一步跳过可能的前半个换行符或残缺字符
            while start < content.len() && content.as_bytes().get(start) == Some(&b'\n') {
                start += 1;
            }
            content = format!("...[早期记忆已截断]...\n{}", &content[start..]);
        }
        // R15-DEEP-030: 改用原子写入，避免写入过程中崩溃导致 MEMORY.md 损坏。
        sinocode_tools::atomic_write_file_sync(&self.memory_path(), content.as_bytes())?;
        debug!("MEMORY.md 已追加 ({} 字符)", content.chars().count()); // R13-F15: 显示字符数而非字节数
        Ok(())
    }

    /// 加载 MEMORY.md 内容
    pub fn load_memory(&self) -> Option<String> {
        match std::fs::read_to_string(self.memory_path()) {
            Ok(content) if !content.trim().is_empty() => Some(content),
            Ok(_) => None, // 文件存在但为空
            Err(e) => {
                // R15-DEEP-030: 区分 NotFound（正常）和其他 IO 错误（应告警）
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        "读取 MEMORY.md 失败 ({}): {}",
                        self.memory_path().display(),
                        e
                    );
                }
                None
            }
        }
    }

    /// 构建上下文重建时注入的 checkpoint 段落
    ///
    /// 将 checkpoint.md + MEMORY.md 合并为一个系统提示段落
    pub fn build_rebuild_context(&self) -> Option<String> {
        let checkpoint = self.load_checkpoint();
        let memory = self.load_memory();

        match (checkpoint, memory) {
            (Some(cp), Some(mem)) => Some(format!(
                "--- 检查点记忆 ---\n\
                ## 会话检查点\n{cp}\n\n\
                ## 项目记忆\n{mem}"
            )),
            (Some(cp), None) => Some(format!("--- 检查点记忆 ---\n## 会话检查点\n{cp}")),
            (None, Some(mem)) => Some(format!("--- 检查点记忆 ---\n## 项目记忆\n{mem}")),
            (None, None) => None,
        }
    }

    /// 生成 checkpoint 摘要的提示词
    ///
    /// 返回让 LLM 生成 checkpoint 摘要的系统指令
    pub fn build_checkpoint_prompt(messages: &[ChatMessage]) -> String {
        let mut conversation_summary = String::new();
        let max_msgs = 30.min(messages.len());
        let start = messages.len().saturating_sub(max_msgs);
        for (i, msg) in messages[start..].iter().enumerate() {
            let role = match msg.role.as_str() {
                "user" => "用户",
                "assistant" => "助手",
                "tool" => "工具结果",
                "system" => "系统",
                _ => "未知",
            };
            let content = msg.content.as_text();
            let preview = if content.len() > 500 {
                format!("{}...", &content[..content_char_boundary(&content, 500)])
            } else {
                content.clone()
            };
            conversation_summary.push_str(&format!("{}. [{}] {}\n", i + 1, role, preview));
        }

        format!(
            "请分析以下对话历史，生成一份简洁的检查点摘要，用于上下文压缩后恢复关键信息。\n\n\
            对话历史（最近 {} 条）：\n{conversation_summary}\n\n\
            请按以下格式输出：\n\
            ## 已完成的操作\n\
            - 列出已完成的文件修改、命令执行等\n\n\
            ## 关键决策\n\
            - 列出用户的要求和你的实现选择\n\n\
            ## 待办事项\n\
            - 列出尚未完成的任务\n\n\
            ## 用户偏好\n\
            - 列出用户表达的特殊要求或偏好\n\n\
            要求：\n\
            1. 只记录重要信息，忽略无关细节\n\
            2. 用简洁的要点，不用长段落\n\
            3. 保持事实性，不要推测\n\
            4. 总长度不超过 2000 字符",
            max_msgs
        )
    }

    /// 清除 checkpoint（会话开始时可选调用）
    pub fn clear_checkpoint(&self) -> CoreResult<()> {
        let path = self.checkpoint_path();
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}
