// =============================================================================
// Tauri Commands - 内置插件目录（catalog）
// =============================================================================

use std::sync::Arc;

use crate::commands::plugins::{plugin_config_path, reload_plugin_runtime};
use crate::commands::util::get_project_root;
use crate::plugin_catalog;
use crate::AppState;

/// 列出内置插件目录及每个条目的安装状态（密钥仅回传是否已设置，不回传值）
#[tauri::command]
pub(crate) async fn plugin_catalog_list(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<plugin_catalog::CatalogItem>, String> {
    let project_root = get_project_root(&state).await;
    Ok(plugin_catalog::list_catalog(&project_root).await)
}

/// 安装/改参重装内置插件（密钥留空时自动保留旧值）
#[tauri::command]
pub(crate) async fn plugin_catalog_install(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    params: std::collections::HashMap<String, String>,
) -> Result<String, String> {
    let dest = plugin_catalog::install(&id, params).await?;
    let project_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!("内置插件 {} 已安装到 {}", id, dest);
    Ok(dest)
}

/// 卸载内置插件
#[tauri::command]
pub(crate) async fn plugin_catalog_uninstall(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    plugin_catalog::uninstall(&id, &project_root).await?;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!("内置插件 {} 已卸载", id);
    Ok(())
}

/// 启用/禁用内置插件（复用 disabled_plugins.json 机制）
#[tauri::command]
pub(crate) async fn plugin_catalog_set_enabled(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    plugin_catalog::set_enabled(&id, enabled).await?;
    let project_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &project_root).await?;
    tracing::info!(
        "内置插件 {} 已{}",
        id,
        if enabled { "启用" } else { "禁用" }
    );
    Ok(())
}

/// 测试 OpenViking 类 HTTP MCP 服务的连通性（10s 超时，错误不回显密钥）
#[tauri::command]
pub(crate) async fn plugin_catalog_test_connection(
    url: String,
    api_key: String,
) -> Result<(), String> {
    plugin_catalog::test_connection(&url, &api_key).await
}

/// 本地持久记忆状态（供设置 → 插件 Tab 的「本地持久记忆」区展示）
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryStatsDto {
    /// 记忆存储目录（memory.db + Markdown 落盘位置）
    path: String,
    /// 当前记忆条目数
    count: usize,
    /// 是否启用任务完成自动沉淀
    auto_capture: bool,
    /// 检索注入字符预算
    recall_budget_chars: usize,
}

/// 返回本地持久记忆的存储路径、条目数与记忆配置
#[tauri::command]
pub(crate) async fn memory_stats(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<MemoryStatsDto, String> {
    let store = state.memory_store.read().await;
    let count = store
        .count()
        .map_err(|e| format!("读取记忆条目数失败: {e}"))?;
    let path = store.storage_dir().display().to_string();
    drop(store);
    let cfg = state.config.read().await;
    Ok(MemoryStatsDto {
        path,
        count,
        auto_capture: cfg.memory.auto_capture,
        recall_budget_chars: cfg.memory.recall_budget_chars,
    })
}

/// 获取插件配置
///
/// 从 `.sinocode/plugin_configs/<name>.json` 读取配置。
/// 若文件不存在则返回默认配置。
#[tauri::command]
pub(crate) async fn get_plugin_config(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<serde_json::Value, String> {
    let project_root = get_project_root(&state).await;
    let path = plugin_config_path(&project_root, &name);
    if !path.exists() {
        return Ok(serde_json::json!({
            "name": name,
            "enabled": true,
        }));
    }

    let content = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("读取插件配置失败: {e}"))?;
    serde_json::from_str(&content).map_err(|e| format!("解析插件配置失败: {e}"))
}

/// 更新插件配置
///
/// 将配置写入 `.sinocode/plugin_configs/<name>.json`。
#[tauri::command]
pub(crate) async fn update_plugin_config(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    config: serde_json::Value,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let path = plugin_config_path(&project_root, &name);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建插件配置目录失败: {e}"))?;
    }

    let content =
        serde_json::to_string_pretty(&config).map_err(|e| format!("序列化插件配置失败: {e}"))?;
    tokio::fs::write(&path, content)
        .await
        .map_err(|e| format!("写入插件配置失败: {e}"))?;

    tracing::info!("插件 {} 配置已更新", name);
    Ok(())
}
