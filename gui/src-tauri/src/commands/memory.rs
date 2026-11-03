// =============================================================================
// Tauri Commands - 持久化记忆 / 模式状态 / 斜杠命令
// =============================================================================

use std::path::PathBuf;
use std::sync::Arc;

use sinocode_core::agent_mode::{AgentMode, ModeTransition};
use sinocode_core::persistent_memory::{
    MemoryCategory, MemoryEntry, MemorySyncStats, PersistentMemoryStore,
};

use crate::AppState;

/// 列出持久化记忆条目
///
/// `category` 为 None 时列出所有类别（按更新时间倒序），否则仅列出指定类别。
#[tauri::command]
pub(crate) async fn memory_list(
    state: tauri::State<'_, Arc<AppState>>,
    category: Option<String>,
) -> Result<Vec<MemoryEntry>, String> {
    let store = state.memory_store.read().await;
    let entries = if let Some(cat_str) = category {
        let cat = MemoryCategory::parse_str(&cat_str)
            .ok_or_else(|| format!("无效的记忆类别: {}", cat_str))?;
        store.list_by_category(cat, 1000)
    } else {
        store.list_all(1000)
    }
    .map_err(|e| format!("列出记忆失败: {}", e))?;
    Ok(entries)
}

/// 全文检索持久化记忆（FTS5 + 多词 LIKE 兜底）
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

/// 更新记忆条目（标题 / 正文 / 标签，未传的字段保持不变）
#[tauri::command]
pub(crate) async fn memory_update(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    title: Option<String>,
    content: Option<String>,
    tags: Option<Vec<String>>,
) -> Result<MemoryEntry, String> {
    let store = state.memory_store.read().await;
    store
        .update(&id, title.as_deref(), content.as_deref(), tags.as_deref())
        .map_err(|e| format!("更新记忆失败: {}", e))?
        .ok_or_else(|| format!("未找到记忆条目: {}", id))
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

/// 从 Markdown 文件（MEMORY.md / checkpoint.md / notes.md / tasks/*/progress.md）
/// 反向同步到 SQLite，返回导入/更新/未变/跳过计数。
#[tauri::command]
pub(crate) async fn memory_sync_from_markdown(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<MemorySyncStats, String> {
    let store = state.memory_store.read().await;
    store
        .sync_from_markdown()
        .map_err(|e| format!("从 Markdown 同步记忆失败: {}", e))
}

/// 项目切换后，为新的项目根目录重新打开记忆存储。
///
/// 记忆是**按项目隔离**的（`<project>/.sinocode/memory`）。此前只在进程启动时
/// 打开一次：用户切换项目后，面板/检索/写入仍然指向旧项目的库，既看不到新
/// 项目的记忆，也会把旧项目记忆注入新项目上下文。此函数在项目切换时替换
/// 全局存储实例；失败时降级到临时目录，避免污染旧项目数据。
pub(crate) async fn reopen_memory_store(
    state: &AppState,
    project_root: &str,
) -> Result<(), String> {
    let memory_dir = PathBuf::from(project_root).join(".sinocode").join("memory");
    let store = PersistentMemoryStore::open(&memory_dir)
        .or_else(|e| {
            tracing::warn!(
                "项目切换后打开记忆存储失败，降级到临时目录: {}（目标: {}）",
                e,
                memory_dir.display()
            );
            let fallback = std::env::temp_dir()
                .join("sinocode_memory")
                .join(format!("project_switch_{}", std::process::id()));
            PersistentMemoryStore::open(&fallback)
        })
        .map_err(|e| format!("打开记忆存储失败: {}", e))?;

    let path = store.storage_dir().display().to_string();
    {
        let mut guard = state.memory_store.write().await;
        *guard = store;
    }
    tracing::info!("持久化记忆存储已切换到项目: {}", path);
    Ok(())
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
///
/// 除内置命令外合并项目/用户自定义命令（.sinocode/commands 等，与 CLI 同源）——
/// 此前 GUI 下拉不含自定义命令，用户放了命令文件也无法发现。
#[tauri::command]
pub(crate) async fn slash_commands_list(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<sinocode_core::slash_commands::CommandInfo>, String> {
    let mut out = sinocode_core::slash_commands::list_commands_with_category();
    crate::commands::slash::append_gui_commands(&mut out);
    let project_root = crate::commands::util::get_project_root(&state).await;
    for cmd in sinocode_plugins::load_all_custom_commands(std::path::Path::new(&project_root)) {
        use sinocode_core::slash_commands::SlashCommand;
        if let Some((builtin, _)) = SlashCommand::parse(&format!("/{}", cmd.name)) {
            if !matches!(builtin, SlashCommand::Custom(_)) {
                tracing::warn!(
                    "自定义命令 /{} 与内置命令冲突，将被内置命令遮蔽（与 CLI 加载时的警告同源）",
                    cmd.name
                );
            }
        }
        out.push(sinocode_core::slash_commands::CommandInfo {
            name: cmd.name,
            description: cmd.description,
            category: "custom".to_string(),
        });
    }
    Ok(out)
}
