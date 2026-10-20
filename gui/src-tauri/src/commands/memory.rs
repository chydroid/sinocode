// =============================================================================
// Tauri Commands - 持久化记忆 / 模式状态 / 斜杠命令
// =============================================================================

use std::sync::Arc;

use sinocode_core::agent_mode::{AgentMode, ModeTransition};
use sinocode_core::persistent_memory::{MemoryCategory, MemoryEntry};

use crate::AppState;

/// 列出持久化记忆条目
///
/// `category` 为 None 时列出所有类别，否则仅列出指定类别。
#[tauri::command]
pub(crate) async fn memory_list(
    state: tauri::State<'_, Arc<AppState>>,
    category: Option<String>,
) -> Result<Vec<MemoryEntry>, String> {
    let store = state.memory_store.read().await;
    let entries = if let Some(cat_str) = category {
        let cat = MemoryCategory::parse_str(&cat_str)
            .ok_or_else(|| format!("无效的记忆类别: {}", cat_str))?;
        store.list_by_category(cat, 500)
    } else {
        // 列出所有类别（合并）
        let mut all = Vec::new();
        for cat in MemoryCategory::all() {
            if let Ok(entries) = store.list_by_category(*cat, 500) {
                all.extend(entries);
            }
        }
        Ok(all)
    }
    .map_err(|e| format!("列出记忆失败: {}", e))?;
    Ok(entries)
}

/// 全文检索持久化记忆（FTS5 + CJK 兜底）
#[tauri::command]
pub(crate) async fn memory_search(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<MemoryEntry>, String> {
    let store = state.memory_store.read().await;
    let results = store
        .search(&query, 50)
        .map_err(|e| format!("搜索记忆失败: {}", e))?;
    Ok(results.into_iter().map(|r| r.entry).collect())
}

/// 添加新的记忆条目
#[tauri::command]
pub(crate) async fn memory_add(
    state: tauri::State<'_, Arc<AppState>>,
    category: String,
    title: String,
    content: String,
    tags: Vec<String>,
) -> Result<MemoryEntry, String> {
    let store = state.memory_store.read().await;
    let cat = MemoryCategory::parse_str(&category)
        .ok_or_else(|| format!("无效的记忆类别: {}", category))?;
    let entry = MemoryEntry {
        id: String::new(),
        category: cat,
        title,
        content,
        task_id: None,
        tags,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        reference_count: 0,
    };
    store.add(entry).map_err(|e| format!("添加记忆失败: {}", e))
}

/// 删除记忆条目
#[tauri::command]
pub(crate) async fn memory_delete(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<bool, String> {
    let store = state.memory_store.read().await;
    store
        .delete(&id)
        .map_err(|e| format!("删除记忆失败: {}", e))
}

/// 获取当前 Agent 模式（Build/Plan/Compose/Review/Debug）
#[tauri::command]
pub(crate) async fn mode_get(state: tauri::State<'_, Arc<AppState>>) -> Result<AgentMode, String> {
    let ms = state.mode_state.read().await;
    Ok(ms.current)
}

/// 切换 Agent 模式
///
/// 遵循模式状态机的转换规则（如 Build 可转到任意模式，Plan 只能转回 Build 等）。
#[tauri::command]
pub(crate) async fn mode_set(
    state: tauri::State<'_, Arc<AppState>>,
    target: String,
) -> Result<ModeTransition, String> {
    let target_mode =
        AgentMode::parse_str(&target).ok_or_else(|| format!("无效的 Agent 模式: {}", target))?;
    let mut ms = state.mode_state.write().await;
    ms.transition(target_mode)?;
    // 返回最后一条切换记录（transition 在同模式时可能不记录，构造一个返回）
    Ok(ms
        .last_transition()
        .cloned()
        .unwrap_or_else(|| ModeTransition::new(target_mode, target_mode)))
}

/// 获取模式切换历史
#[tauri::command]
pub(crate) async fn mode_history(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ModeTransition>, String> {
    let ms = state.mode_state.read().await;
    Ok(ms.history.clone())
}

/// 列出所有可用的斜杠命令（供前端自动补全，含分类）
#[tauri::command]
pub(crate) async fn slash_commands_list(
) -> Result<Vec<sinocode_core::slash_commands::CommandInfo>, String> {
    Ok(sinocode_core::slash_commands::list_commands_with_category())
}
