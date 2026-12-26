// =============================================================================
// 检查点 / Diff / 回滚 / 会话文件变更 Tauri Commands
// =============================================================================

use std::sync::Arc;

use serde::Serialize;
use tauri::Emitter;

use crate::commands::util::{get_project_root, normalize_session_change_path};
use crate::events::spawn_lifecycle_hook;
use crate::AppState;

// 以下命令暴露 sinocode-core 的 CheckpointManager 功能给前端，
// 使 GUI 的 DiffViewer 组件可以列出检查点、查看 diff、触发回滚。

/// 检查点元信息（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckpointMetaDto {
    pub id: String,
    pub description: String,
    pub trigger: String,
    pub affected_files: Vec<String>,
    pub created_at: String,
    pub file_count: usize,
}

/// 文件 diff（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileDiffDto {
    pub path: String,
    pub diff_type: String,
    pub patch: String,
    pub lines_added: usize,
    pub lines_removed: usize,
}

/// 检查点 diff 结果（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckpointDiffDto {
    pub changed_files: Vec<FileDiffDto>,
    pub total_lines_added: usize,
    pub total_lines_removed: usize,
}

/// 回滚结果（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RewindResultDto {
    pub success: bool,
    pub checkpoint_id: String,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub message: String,
}

/// 列出所有检查点
#[tauri::command]
pub(crate) async fn list_checkpoints(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<CheckpointMetaDto>, String> {
    let cp_callback = state.checkpoint_callback.read().await;
    let callback = cp_callback
        .as_ref()
        .ok_or_else(|| "检查点管理器未初始化".to_string())?;
    let manager = callback.manager();
    let checkpoints = manager.list_checkpoints();
    // core 索引最旧在前；对上统一按最新在前返回，与 /rewind 的编号语义一致
    let result: Vec<CheckpointMetaDto> = checkpoints
        .iter()
        .rev()
        .map(|cp| CheckpointMetaDto {
            id: cp.id.clone(),
            description: cp.description.clone(),
            trigger: format!("{:?}", cp.trigger),
            affected_files: cp.affected_files.clone(),
            created_at: cp.created_at.to_rfc3339(),
            file_count: cp.affected_files.len(),
        })
        .collect();
    Ok(result)
}

/// 获取检查点与当前磁盘状态的 diff
#[tauri::command]
pub(crate) async fn diff_with_current(
    state: tauri::State<'_, Arc<AppState>>,
    checkpoint_id: String,
) -> Result<CheckpointDiffDto, String> {
    // 先 clone Arc 释放读锁，避免跨 diff I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();
    let diff = manager
        .diff_with_current(&checkpoint_id)
        .await
        .map_err(|e| format!("获取 diff 失败: {}", e))?;

    Ok(convert_checkpoint_diff(&diff))
}

/// 获取两个检查点之间的 diff
#[tauri::command]
pub(crate) async fn diff_checkpoints(
    state: tauri::State<'_, Arc<AppState>>,
    from_id: String,
    to_id: String,
) -> Result<CheckpointDiffDto, String> {
    // 先 clone Arc 释放读锁，避免跨 diff I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();
    let diff = manager
        .diff_checkpoints(&from_id, &to_id)
        .await
        .map_err(|e| format!("获取 diff 失败: {}", e))?;

    Ok(convert_checkpoint_diff(&diff))
}

/// 将 core 层的 CheckpointDiff 转换为前端 DTO
pub(crate) fn convert_checkpoint_diff(
    diff: &sinocode_core::checkpoint::CheckpointDiff,
) -> CheckpointDiffDto {
    let changed_files: Vec<FileDiffDto> = diff
        .file_diffs
        .iter()
        .map(|f| {
            let patch = f.patch.clone().unwrap_or_default();
            // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
            FileDiffDto {
                path: f.path.clone(),
                diff_type: format!("{:?}", f.diff_type),
                lines_added: f.lines_added,
                lines_removed: f.lines_removed,
                patch,
            }
        })
        .collect();

    let total_lines_added = changed_files.iter().map(|f| f.lines_added).sum();
    let total_lines_removed = changed_files.iter().map(|f| f.lines_removed).sum();

    CheckpointDiffDto {
        changed_files,
        total_lines_added,
        total_lines_removed,
    }
}

/// 回滚到指定检查点
#[tauri::command]
pub(crate) async fn rewind_checkpoint(
    state: tauri::State<'_, Arc<AppState>>,
    checkpoint_id: String,
) -> Result<RewindResultDto, String> {
    // 先 clone Arc 释放读锁，避免跨 rewind 文件 I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();
    let result = manager
        .rewind(&checkpoint_id)
        .await
        .map_err(|e| format!("回滚失败: {}", e))?;

    // v1.0.410：回滚成功 → PostRewind hook（Observer）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::PostRewind,
        state.current_session_id.read().await.clone(),
    );

    Ok(RewindResultDto {
        success: true,
        checkpoint_id: result.checkpoint_id.clone(),
        restored_files: result.restored_files.clone(),
        deleted_files: result.deleted_files.clone(),
        message: format!(
            "已回滚到检查点 {}：恢复 {} 个文件，删除 {} 个文件",
            result.checkpoint_id,
            result.restored_files.len(),
            result.deleted_files.len()
        ),
    })
}

/// 轮次回退 DTO（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RewindRoundResultDto {
    pub success: bool,
    /// 回滚到的轮次序号（D1/D2/...）
    pub round_index: usize,
    /// 回退后保留的对话消息数（截断到该轮之前）
    pub restored_message_count: usize,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub message: String,
}

/// 回退到"本轮聊天之前的状态"（对标 Claude Code /rewind）
///
/// 用户在聊天中对某轮用户消息点击"回退"按钮时调用：
/// 1. 通过轮次注册表找到该轮创建的轮次检查点；
/// 2. 回滚检查点之后的所有文件修改（恢复/删除）；
/// 3. 将当前会话的对话历史截断到该轮之前。
#[tauri::command]
pub(crate) async fn rewind_to_round(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
    round_index: usize,
) -> Result<RewindRoundResultDto, String> {
    // 先 clone Arc 释放读锁，避免跨 rewind 文件 I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };

    // 查找该轮的回退目标检查点
    // R41-FIX: round_checkpoints 是内存 Vec，切换会话时被清空。
    // 先尝试从持久化检查点重建注册表再查找。
    callback.rebuild_round_checkpoints_from_storage(Some(&session_id));
    let round_info = callback
        .find_round_checkpoint(round_index)
        .ok_or_else(|| format!("未找到第 {} 轮的回退检查点", round_index + 1))?;

    // 回滚文件到该轮的轮次检查点
    let manager = callback.manager();
    let result = manager
        .rewind(&round_info.checkpoint_id)
        .await
        .map_err(|e| format!("回滚失败: {}", e))?;

    // 截断会话对话历史到该轮之前（该轮的用户消息及其后的消息一并移除）
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    // 计算该轮的回退截断点。
    // round_info.message_count 是 Agent 内部完整消息数（含 system/fewshot/
    // agent-injected 等装配与注入消息），不能直接拿来截断会话历史；
    // 快照「非 system 计数 - 1」同样会被 fewshot（写前自动检查点）与
    // 续跑护栏注入（"继续"轮）虚增，导致截断点偏大、本轮用户消息删不掉。
    // 正确做法：以快照中本轮真实用户消息的稳定 id 在会话历史里定位截断点。
    let checkpoint = manager
        .get_checkpoint(&round_info.checkpoint_id)
        .await
        .map_err(|e| format!("读取回退检查点对话快照失败: {}", e))?;
    let truncate_to = rewind_truncate_len(&checkpoint.conversation_snapshot, &data.messages, true);
    let original_len = data.messages.len();
    let mut new_data = data.clone();
    new_data.messages.truncate(truncate_to);
    new_data.updated_at = chrono::Utc::now();
    // 清空旧的事件流，避免前端恢复出已回退掉的流式事件
    new_data.events = None;
    state
        .session_store
        .save_data(&new_data)
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    // 同步内存中的当前消息与事件缓存
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        for msg in &new_data.messages {
            messages.push(msg.clone());
        }
    }
    state.current_events.write().await.clear();
    // 回退后历史已被替换，旧镜像必须丢弃，否则下一次发消息会把回退掉的内容带回
    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;

    tracing::info!(
        "已回退到第 {} 轮聊天之前：消息 {} -> {} 条，恢复 {} 个文件，删除 {} 个文件",
        round_index + 1,
        original_len,
        truncate_to,
        result.restored_files.len(),
        result.deleted_files.len()
    );

    // v1.0.410：轮次回退成功 → PostRewind hook（Observer）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::PostRewind,
        Some(session_id.clone()),
    );

    Ok(RewindRoundResultDto {
        success: true,
        round_index,
        restored_message_count: truncate_to,
        restored_files: result.restored_files.clone(),
        deleted_files: result.deleted_files.clone(),
        message: format!(
            "已回退到第 {} 轮聊天之前：对话回退到 {} 条，恢复 {} 个文件，删除 {} 个文件",
            round_index + 1,
            truncate_to,
            result.restored_files.len(),
            result.deleted_files.len()
        ),
    })
}

// =============================================================================
// 会话文件变更（任务完成总结）Tauri Commands
// =============================================================================
// 这些命令服务"任务完成总结"卡片：列出本次会话中被修改的文件，
// 支持逐一查看 diff、一键确认所有修改、一键撤销所有修改或单独撤销某个文件。

/// 会话内文件变更项（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionFileChangeDto {
    pub file_path: String,
    pub baseline_checkpoint_id: String,
    /// 变更类型：Added / Modified / Deleted（与基线检查点对比）
    pub diff_type: String,
    /// 本次会话中该文件新增的行数
    pub lines_added: usize,
    /// 本次会话中该文件删除的行数
    pub lines_removed: usize,
}

/// 会话文件 diff（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionFileDiffDto {
    pub file_path: String,
    pub diff_type: String,
    pub patch: String,
    pub lines_added: usize,
    pub lines_removed: usize,
}

/// 会话文件变更汇总（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionChangesDto {
    pub files: Vec<SessionFileChangeDto>,
    pub modified_count: usize,
    pub added_count: usize,
    pub deleted_count: usize,
}

/// 判断某文件是否为"为完成任务临时生成的脚本文件"，应从文件变动列表中过滤。
///
/// 规则（按推荐的通用启发式）：
/// - 路径中含临时目录段（`temp` / `tmp` / `scratch` 等），如 `temp/verify_*.php`；
/// - 文件名带临时/校验性关键字：`temp_` / `tmp_` / `verify_` / `tst_` 前缀，
///   `_temp` / `_tmp` 后缀，或 `.tmp` 扩展名。
pub(crate) fn is_temp_script_file(rel_path: &str) -> bool {
    const TEMP_DIRS: [&str; 3] = ["temp", "tmp", "scratch"];
    const TEMP_PREFIXES: [&str; 4] = ["temp_", "tmp_", "verify_", "tst_"];
    const TEMP_SUFFIXES: [&str; 2] = ["_temp", "_tmp"];

    let norm = rel_path.replace('\\', "/");
    let segments: Vec<&str> = norm.split('/').collect();
    let (dirs, file_name) = segments.split_at(segments.len().saturating_sub(1));
    let file_name = file_name.first().copied().unwrap_or("");
    // 目录段命中临时目录名
    if dirs.iter().any(|d| TEMP_DIRS.contains(d)) {
        return true;
    }
    // 文件名（忽略扩展名）命中临时关键字
    let stem = file_name.split('.').next().unwrap_or(file_name);
    TEMP_PREFIXES.iter().any(|p| stem.starts_with(p))
        || TEMP_SUFFIXES.iter().any(|s| stem.ends_with(s))
        || file_name.ends_with(".tmp")
}

/// 获取本次会话中被修改的文件列表（含基线检查点 ID）
#[tauri::command]
pub(crate) async fn get_session_changes(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<SessionChangesDto, String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let changes = callback.session_changes();

    let mut files = Vec::with_capacity(changes.len());
    let (mut modified_count, mut added_count, mut deleted_count) = (0, 0, 0);

    // 项目根目录：新增文件的行数统计需基于根目录解析相对路径后读磁盘，
    // 不能直接 read(ch.file_path)（ch.file_path 是相对 project_root 的路径，
    // 而 Tauri 进程的工作目录是安装目录，直接读会失败返回 0）
    let project_root = get_project_root(&state).await;

    // 逐个文件判断变更类型（基于基线检查点 vs 当前磁盘），并统计增删行数
    let manager = callback.manager();
    for ch in &changes {
        // 过滤掉为完成任务临时生成的脚本文件（temp/tmp/verify_ 等），不列入变动列表
        if is_temp_script_file(&ch.file_path) {
            tracing::debug!("文件变动列表跳过临时脚本: {}", ch.file_path);
            continue;
        }
        // 优先使用"会话写前基线"（写操作执行前主线程同步捕获，非 git 也可靠）：
        // 对当前磁盘内容做精确 diff，得到增删行数，完全绕开 git/后台快照竞态。
        if let Some(base) = callback.session_baseline(&ch.file_path) {
            if let Ok(Some(diff)) = manager
                .diff_with_session_baseline(&ch.file_path, base.existed, base.content)
                .await
            {
                let diff_type = match diff.diff_type {
                    sinocode_core::checkpoint::FileDiffType::Added => {
                        added_count += 1;
                        "Added".to_string()
                    }
                    sinocode_core::checkpoint::FileDiffType::Deleted => {
                        deleted_count += 1;
                        "Deleted".to_string()
                    }
                    _ => {
                        modified_count += 1;
                        "Modified".to_string()
                    }
                };
                // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
                let (lines_added, lines_removed) = (diff.lines_added, diff.lines_removed);
                files.push(SessionFileChangeDto {
                    file_path: ch.file_path.clone(),
                    baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
                    diff_type,
                    lines_added,
                    lines_removed,
                });
                continue;
            }
        }
        // 本轮"新增"的文件（首次写操作时磁盘上尚不存在）：即使后续又被多次
        // 修改/覆盖，仍应统计为"新增"而非"修改"。
        if ch.was_new {
            added_count += 1;
            // 新增文件：全部行视为新增（行数为当前磁盘内容行数）
            let full_path = if std::path::Path::new(&ch.file_path).is_absolute() {
                ch.file_path.clone()
            } else {
                std::path::Path::new(&project_root)
                    .join(&ch.file_path)
                    .to_string_lossy()
                    .to_string()
            };
            // 若文件已被删除（如验证后清理的临时文件），磁盘读不到行数，
            // 回退到基线检查点快照统计"删除前创建的行数"，避免显示 0
            // G5: 同步磁盘读移入 spawn_blocking，避免阻塞 async 执行器；
            // 闭包捕获 owned String，JoinError 时按读取失败处理（计 0，走下方回退）
            let mut lines_added =
                tokio::task::spawn_blocking(move || count_physical_file_lines(&full_path))
                    .await
                    .unwrap_or(0);
            if lines_added == 0 {
                if let Ok(cp) = manager.get_checkpoint(&ch.baseline_checkpoint_id).await {
                    lines_added = cp
                        .file_snapshots
                        .iter()
                        .find(|s| s.path == ch.file_path)
                        .and_then(|s| s.content.as_deref())
                        .map(|c| c.lines().count())
                        .unwrap_or(0);
                }
            }
            // 快照也缺失（历史检查点未保存 per-file 快照）时，无法恢复新增文件
            // 的"删除前行数"（新增文件在基线检查点时刻尚不存在，git 树/HEAD 也不含它），
            // 保持 0，避免编译失败的无效引用。
            files.push(SessionFileChangeDto {
                file_path: ch.file_path.clone(),
                baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
                diff_type: "Added".to_string(),
                lines_added,
                lines_removed: 0,
            });
            continue;
        }
        let diff = match manager
            .diff_checkpoint_file_with_current(&ch.baseline_checkpoint_id, &ch.file_path)
            .await
        {
            Ok(d) => d,
            Err(e) => {
                // 基线检查点可能已被清理，跳过该文件但记录日志
                tracing::warn!("获取文件变更类型失败 {}: {}", ch.file_path, e);
                files.push(SessionFileChangeDto {
                    file_path: ch.file_path.clone(),
                    baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
                    diff_type: "Modified".to_string(),
                    lines_added: 0,
                    lines_removed: 0,
                });
                continue;
            }
        };
        let diff_type = match diff.diff_type {
            sinocode_core::checkpoint::FileDiffType::Added => {
                added_count += 1;
                "Added".to_string()
            }
            sinocode_core::checkpoint::FileDiffType::Deleted => {
                deleted_count += 1;
                "Deleted".to_string()
            }
            _ => {
                modified_count += 1;
                "Modified".to_string()
            }
        };
        // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
        let (lines_added, lines_removed) = (diff.lines_added, diff.lines_removed);
        files.push(SessionFileChangeDto {
            file_path: ch.file_path.clone(),
            baseline_checkpoint_id: ch.baseline_checkpoint_id.clone(),
            diff_type,
            lines_added,
            lines_removed,
        });
    }

    Ok(SessionChangesDto {
        files,
        modified_count,
        added_count,
        deleted_count,
    })
}

/// 获取指定会话文件的 diff（基线检查点 vs 当前磁盘）
#[tauri::command]
pub(crate) async fn diff_session_file(
    state: tauri::State<'_, Arc<AppState>>,
    file_path: String,
) -> Result<SessionFileDiffDto, String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    // 通过会话变更记录找到该文件的基线检查点
    let baseline = callback
        .session_changes()
        .into_iter()
        .find(|c| c.file_path == file_path)
        .ok_or_else(|| format!("文件 {} 不在本次会话的变更记录中", file_path))?
        .baseline_checkpoint_id;

    let manager = callback.manager();
    // 优先使用"会话写前基线"（非 git 也可靠）计算单文件 diff
    let diff = if let Some(base) = callback.session_baseline(&file_path) {
        match manager
            .diff_with_session_baseline(&file_path, base.existed, base.content)
            .await
        {
            Ok(Some(d)) => d,
            _ => manager
                .diff_checkpoint_file_with_current(&baseline, &file_path)
                .await
                .map_err(|e| format!("获取文件 diff 失败: {}", e))?,
        }
    } else {
        manager
            .diff_checkpoint_file_with_current(&baseline, &file_path)
            .await
            .map_err(|e| format!("获取文件 diff 失败: {}", e))?
    };

    let patch = diff.patch.clone().unwrap_or_default();
    // 直接取核心层 TextDiff 精确统计的行数（行尾归一化），
    let (lines_added, lines_removed) = (diff.lines_added, diff.lines_removed);

    Ok(SessionFileDiffDto {
        file_path: diff.path.clone(),
        diff_type: format!("{:?}", diff.diff_type),
        patch,
        lines_added,
        lines_removed,
    })
}

/// 撤销本次会话中单个文件的修改（恢复到基线检查点状态）
#[tauri::command]
pub(crate) async fn revert_session_file(
    state: tauri::State<'_, Arc<AppState>>,
    file_path: String,
) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    // 前端可能传入绝对路径/反斜杠，规范化为相对 project_root 的正斜杠路径以匹配记录 key
    let project_root = get_project_root(&state).await;
    let normalized = normalize_session_change_path(&file_path, &project_root);
    let baseline = callback
        .session_changes()
        .into_iter()
        .find(|c| c.file_path == normalized)
        .ok_or_else(|| format!("文件 {} 不在本次会话的变更记录中", normalized))?
        .baseline_checkpoint_id;

    let manager = callback.manager();
    manager
        .revert_checkpoint_file(&baseline, &normalized)
        .await
        .map_err(|e| format!("还原文件失败: {}", e))?;

    // 撤销后移除此文件的变更记录（已回到基线，无需再展示）
    callback.remove_session_change(&normalized);

    tracing::info!("已还原会话文件: {}", file_path);

    // 广播：会话文件变更已更新
    if let Some(handle) = state
        .app_handle
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        let _ = handle.emit(
            "session-changes-updated",
            serde_json::json!({ "action": "revert_file", "file_path": file_path }),
        );
    }

    Ok(())
}

/// 一键撤销本次会话所有文件的修改
#[tauri::command]
pub(crate) async fn revert_all_session_changes(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let changes = callback.session_changes();
    let manager = callback.manager();
    let mut reverted = Vec::new();

    for ch in &changes {
        match manager
            .revert_checkpoint_file(&ch.baseline_checkpoint_id, &ch.file_path)
            .await
        {
            Ok(()) => {
                reverted.push(ch.file_path.clone());
                callback.remove_session_change(&ch.file_path);
            }
            Err(e) => {
                tracing::warn!("撤销文件失败 {}: {}", ch.file_path, e);
            }
        }
    }

    tracing::info!("一键撤销会话文件修改，共 {} 个", reverted.len());

    // 广播：会话文件变更已更新
    if !reverted.is_empty() {
        if let Some(handle) = state
            .app_handle
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let _ = handle.emit(
                "session-changes-updated",
                serde_json::json!({ "action": "revert_all", "files": reverted }),
            );
        }
    }

    Ok(reverted)
}

/// 确认（接受）单个会话文件的修改：从变更记录中移除。
/// 文件内容已保留在磁盘，仅清除跟踪状态。
#[tauri::command]
pub(crate) async fn accept_session_file(
    state: tauri::State<'_, Arc<AppState>>,
    file_path: String,
) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    // 前端可能传入绝对路径/反斜杠，规范化为相对 project_root 的正斜杠路径以匹配记录 key
    let project_root = get_project_root(&state).await;
    let normalized = normalize_session_change_path(&file_path, &project_root);
    callback.remove_session_change(&normalized);
    tracing::info!("已接受会话文件修改: {}", file_path);

    // 广播：会话文件变更已更新（使用原始路径，前端 tab.path 与之匹配）
    if let Some(handle) = state
        .app_handle
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        let _ = handle.emit(
            "session-changes-updated",
            serde_json::json!({ "action": "accept_file", "file_path": file_path }),
        );
    }

    Ok(())
}

/// 确认（接受）本次会话的所有文件修改：清空变更记录。
/// 文件内容已保留在磁盘，仅清除跟踪状态，避免下次总结重复展示。
#[tauri::command]
pub(crate) async fn accept_all_session_changes(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    callback.clear_session_changes();
    tracing::info!("已接受本次会话的所有文件修改（清空变更记录）");

    // 广播：会话文件变更已更新，前端聊天卡片与编辑器 diff 模式同步刷新
    if let Some(handle) = state
        .app_handle
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        let _ = handle.emit(
            "session-changes-updated",
            serde_json::json!({ "action": "accept_all" }),
        );
    }

    Ok(())
}

/// 清除本次会话的文件变更记录（切换会话 / 新会话开始时调用）
#[tauri::command]
pub(crate) async fn clear_session_changes(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    callback.clear_session_changes();
    Ok(())
}

/// 回滚到上一个检查点（同时截断对话历史）
///
/// 回滚最近一次文件修改产生的检查点，恢复文件内容到检查点状态，
/// 并将当前会话的对话历史截断到该检查点对应的轮次之前。
/// 前端"回退到本轮会话之前状态"按钮调用此命令。
#[tauri::command]
pub(crate) async fn rewind_last_checkpoint(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<RewindRoundResultDto, String> {
    rewind_checkpoint_opt(&state, None).await
}

/// 回滚到指定检查点（`target` 为 None 时回滚最近一个）
///
/// `/rewind [n|id]`：按序号（与 `/rewind list` 的编号一致，最新在前）或
/// 检查点 ID（支持前缀）回滚。此前 GUI 端任何参数都被静默当成「回滚最近」，
/// `/rewind 3` 实际回滚到最近检查点，与 CLI 行为、core 描述都不符。
pub(crate) async fn rewind_checkpoint_opt(
    state: &Arc<AppState>,
    target: Option<&str>,
) -> Result<RewindRoundResultDto, String> {
    // 从当前会话状态读取 session_id（前端无需传递，避免按钮因缺参必崩）
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .ok_or_else(|| "当前没有活动会话，无法回退".to_string())?;
    // 先 clone Arc 释放读锁，避免跨 rewind 文件 I/O await 持有锁阻塞写者
    let callback = {
        let cp_callback = state.checkpoint_callback.read().await;
        cp_callback
            .as_ref()
            .ok_or_else(|| "检查点管理器未初始化".to_string())?
            .clone()
    };
    let manager = callback.manager();

    // 1. 回滚文件到目标检查点
    let file_result = match target {
        None => manager.rewind_last().await,
        Some(t) => {
            // 序号 → list_checkpoints 的第 N 项（最新在前）；其余按 ID 前缀匹配
            let cps = manager.list_checkpoints();
            let resolved = if let Ok(n) = t.parse::<usize>() {
                if n == 0 {
                    None
                } else {
                    // core 索引最旧在前，编号按最新在前：第 N 项 = 倒数第 N 个
                    cps.iter().rev().nth(n - 1).map(|cp| cp.id.clone())
                }
            } else {
                // ID 前缀匹配同样优先取最新（重复前缀时不让旧检查点抢先）
                cps.iter()
                    .rev()
                    .find(|cp| cp.id.starts_with(t))
                    .map(|cp| cp.id.clone())
            };
            let Some(checkpoint_id) = resolved else {
                return Err(format!(
                    "未找到检查点 '{t}'。用 /rewind list（或无参回滚）查看可用检查点。"
                ));
            };
            manager.rewind(&checkpoint_id).await
        }
    }
    .map_err(|e| format!("文件回滚失败: {}", e))?;

    // 2. 加载回滚到的检查点，计算对话截断点
    let checkpoint = manager
        .get_checkpoint(&file_result.checkpoint_id)
        .await
        .map_err(|e| format!("读取检查点快照失败: {}", e))?;

    // 3. 加载当前会话并截断（恢复到检查点时刻的对话状态，不再多减一条）
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;
    let truncate_to = rewind_truncate_len(&checkpoint.conversation_snapshot, &data.messages, false);

    let original_len = data.messages.len();
    let effective_truncate = truncate_to.min(original_len);
    let mut new_data = data.clone();
    new_data.messages.truncate(effective_truncate);
    new_data.updated_at = chrono::Utc::now();
    // 清空旧的事件流，避免前端恢复出已回退掉的流式事件
    new_data.events = None;
    state
        .session_store
        .save_data(&new_data)
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    // 4. 同步内存中的当前消息与事件缓存
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        for msg in &new_data.messages {
            messages.push(msg.clone());
        }
    }
    state.current_events.write().await.clear();
    // 同上：回退到检查点后旧镜像必须丢弃
    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;

    tracing::info!(
        "已回退到上一个检查点：消息 {} -> {} 条，恢复 {} 个文件，删除 {} 个文件",
        original_len,
        effective_truncate,
        file_result.restored_files.len(),
        file_result.deleted_files.len()
    );

    // v1.0.410：回退成功 → PostRewind hook（Observer）
    spawn_lifecycle_hook(
        state,
        sinocode_plugins::hooks::HookEvent::PostRewind,
        Some(session_id.clone()),
    );

    Ok(RewindRoundResultDto {
        success: true,
        round_index: checkpoint.meta.round_index.unwrap_or(0),
        restored_message_count: effective_truncate,
        restored_files: file_result.restored_files.clone(),
        deleted_files: file_result.deleted_files.clone(),
        message: format!(
            "已回退：对话 {}→{} 条，恢复 {} 个文件，删除 {} 个文件",
            original_len,
            effective_truncate,
            file_result.restored_files.len(),
            file_result.deleted_files.len()
        ),
    })
}

/// 统计磁盘上真实文件的行数（用于"新增文件"的增行统计）；读取失败按 0 计。
pub(crate) fn count_physical_file_lines(path: &str) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// 计算回退后会话历史应保留的消息数。
///
/// 快照来自 AgentLoop 内部完整历史，含 system / fewshot / session-context 信封
/// 等每轮重建的装配消息；而会话历史经 `clean_chat_messages` 清洗后落盘。
/// 两侧口径不一致，直接数快照「非 system 消息数」会被 fewshot（写前自动
/// 检查点在 step_build_prompt 之后创建）虚增，截断点偏大导致回退不完整。
///
/// `before_round_user = true`（轮次回退）：截断到快照中最后一条**真实用户
/// 消息**之前（该消息即本轮输入，连同其后消息一并移除）。引擎注入的 user
/// 消息（`agent-injected`，如"继续"轮的续跑护栏提示在创建轮次检查点之前
/// push）不算真实用户消息，须按 core 同源判定跳过。
/// `before_round_user = false`（检查点回退）：保留到快照末尾（恢复到检查点
/// 时刻的对话状态，与 CLI `/rewind` 的整段恢复语义一致）。
///
/// 定位策略（优先级从高到低）：
/// 1. 目标前缀的最后一条消息带稳定 id 时，在当前会话历史里按 id 精确定位
///    ——压缩/裁剪改变历史前缀时计数法必然错位，id 不受影响；
/// 2. 旧会话消息可能无 id：按「同口径清洗后的前缀长度」计数；
/// 3. 目标前缀为空（回退到会话开头）→ 0。
fn rewind_truncate_len(
    snapshot: &[serde_json::Value],
    session_messages: &[sinocode_models::types::ChatMessage],
    before_round_user: bool,
) -> usize {
    let cleaned: Vec<sinocode_models::types::ChatMessage> =
        crate::persistence::clean_chat_messages(
            sinocode_core::session_store::messages_from_persisted_values(snapshot.to_vec())
                .unwrap_or_default(),
        )
        .into_iter()
        .filter(|m| m.role != "system")
        .collect();
    let keep_len = if before_round_user {
        match cleaned.iter().rposition(|m| {
            m.role == "user" && !sinocode_core::agent::is_agent_injected_user_message(m)
        }) {
            Some(pos) => pos,
            None => 0,
        }
    } else {
        cleaned.len()
    };
    if keep_len == 0 {
        return 0;
    }
    if let Some(last_id) = cleaned[keep_len - 1].id.as_deref() {
        if let Some(pos) = session_messages
            .iter()
            .position(|m| m.id.as_deref() == Some(last_id))
        {
            return (pos + 1).min(session_messages.len());
        }
    }
    keep_len.min(session_messages.len())
}

/// 回退截断计数回归测试：快照含装配/注入消息时不得虚增截断点。
#[cfg(test)]
mod rewind_truncate_tests {
    use super::rewind_truncate_len;
    use sinocode_models::types::ChatMessage;

    fn snapshot_json(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
        messages
            .iter()
            .map(|m| sinocode_core::session_store::persisted_message_value(m).unwrap())
            .collect()
    }

    /// 轮次回退：快照 = 上轮历史 + 本轮用户消息。截断点必须是本轮用户消息
    /// 之前（保留上轮历史），fewshot/system/信封不得计入。
    #[test]
    fn round_rewind_excludes_assembly_messages() {
        let u1 = ChatMessage::user("第一轮任务");
        let a1 = ChatMessage::assistant("第一轮回复");
        let u2 = ChatMessage::user("第二轮任务");
        let mut fewshot = ChatMessage::user("虚构示例");
        fewshot.name = Some("fewshot".to_string());
        let sys = ChatMessage::system("系统提示");
        let session = vec![
            u1.clone(),
            a1.clone(),
            u2.clone(),
            ChatMessage::assistant("第二轮回复"),
        ];
        let snapshot = snapshot_json(&[sys, fewshot, u1, a1, u2]);
        assert_eq!(rewind_truncate_len(&snapshot, &session, true), 2);
    }

    /// "继续"轮：创建轮次检查点之前引擎已 push 续跑护栏注入（agent-injected
    /// user 消息）。它不是真实用户输入，不得把截断点向后推。
    #[test]
    fn round_rewind_skips_agent_injected_hint() {
        let u1 = ChatMessage::user("原始任务");
        let a1 = ChatMessage::assistant("已完成");
        let u2 = ChatMessage::user("继续");
        let hint = ChatMessage::user_injected("【Task Gate】请复核后继续");
        let session = vec![u1.clone(), a1.clone(), u2.clone(), hint.clone()];
        let snapshot = snapshot_json(&[u1, a1, u2, hint]);
        assert_eq!(rewind_truncate_len(&snapshot, &session, true), 2);
    }

    /// 快照末尾是注入消息（无真实用户消息可锚定其后的尾部）时，按最后一条
    /// 真实用户消息定位；旧会话无 id 时退回序数计数。
    #[test]
    fn round_rewind_falls_back_to_ordinal_without_ids() {
        let mut u1 = ChatMessage::user("任务");
        let mut a1 = ChatMessage::assistant("回复");
        let mut u2 = ChatMessage::user("继续");
        u1.id = None;
        a1.id = None;
        u2.id = None;
        let session = vec![u1.clone(), a1.clone(), u2.clone()];
        let snapshot = snapshot_json(&[u1, a1, u2]);
        assert_eq!(rewind_truncate_len(&snapshot, &session, true), 2);
    }

    /// 检查点回退（写前自动检查点）：快照含 fewshot 装配段，保留长度按清洗
    /// 后快照末尾定位，fewshot 不得虚增；恢复到快照时刻而非再减一条。
    #[test]
    fn checkpoint_rewind_restores_to_snapshot_tail() {
        let u1 = ChatMessage::user("改文件");
        let mut fewshot = ChatMessage::user("虚构示例");
        fewshot.name = Some("fewshot".to_string());
        let a1 = ChatMessage::assistant("准备写入");
        let session = vec![
            u1.clone(),
            a1.clone(),
            ChatMessage::tool_result("c1", "已写入"),
            ChatMessage::assistant("完成"),
        ];
        let snapshot = snapshot_json(&[ChatMessage::system("提示"), fewshot, u1, a1]);
        assert_eq!(rewind_truncate_len(&snapshot, &session, false), 2);
    }

    /// 历史被压缩改写（前缀与快照不再一一对应）时，id 锚定仍能精确定位。
    #[test]
    fn id_anchor_survives_prefix_rewrite() {
        let summary = ChatMessage::system("[已压缩历史摘要] …");
        let u1 = ChatMessage::user("最近一轮任务");
        let a1 = ChatMessage::assistant("最近一轮回复");
        let u2 = ChatMessage::user("本轮任务");
        // 会话历史已被压缩：只剩摘要 + 尾部；快照仍是压缩前全量。
        let session = vec![summary.clone(), u1.clone(), a1.clone(), u2.clone()];
        let old = ChatMessage::user("很久以前的任务");
        let snapshot = snapshot_json(&[old, u1, a1, u2]);
        // 摘要在会话清洗时保留（system 角色由 GUI 完成分支剔除，此处模拟
        // 落盘形态：不含 system）——id 锚定应命中 a1，保留 3 条。
        let session_no_sys: Vec<ChatMessage> =
            session.into_iter().filter(|m| m.role != "system").collect();
        assert_eq!(rewind_truncate_len(&snapshot, &session_no_sys, true), 2);
    }

    /// 首轮回退：快照只有本轮用户消息（+装配段）→ 清空历史。
    #[test]
    fn first_round_rewind_truncates_to_zero() {
        let u1 = ChatMessage::user("第一轮");
        let session = vec![u1.clone(), ChatMessage::assistant("回复")];
        let snapshot = snapshot_json(&[ChatMessage::system("提示"), u1]);
        assert_eq!(rewind_truncate_len(&snapshot, &session, true), 0);
    }
}

/// 临时脚本过滤判定测试
#[cfg(test)]
mod is_temp_script_file_tests {
    use super::is_temp_script_file;

    #[test]
    fn filters_by_temp_directory() {
        assert!(is_temp_script_file("temp/verify_1.php"));
        assert!(is_temp_script_file("scripts/tmp/probe.py"));
        assert!(is_temp_script_file("scratch/helper.sh"));
    }

    #[test]
    fn filters_by_temp_filename_keywords() {
        assert!(is_temp_script_file("temp_check.sh"));
        assert!(is_temp_script_file("tmp_import.py"));
        assert!(is_temp_script_file("verify_counter.ts"));
        assert!(is_temp_script_file("probe_tmp.py"));
        assert!(is_temp_script_file("data.tmp"));
    }

    #[test]
    fn keeps_real_source_files() {
        assert!(!is_temp_script_file("src/main.rs"));
        assert!(!is_temp_script_file("src/utils/helpers.rs"));
        assert!(!is_temp_script_file("src/auth/verify.rs")); // 文件名"verify"带 verify_ 前缀才命中
        assert!(!is_temp_script_file("tests/test_auth.rs"));
        assert!(!is_temp_script_file("webpack.config.js"));
        assert!(!is_temp_script_file("README.md"));
    }
}
