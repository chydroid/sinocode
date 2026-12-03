// =============================================================================
// SinoCode GUI - 内置插件目录 + catalog Tauri 命令支撑
// =============================================================================
// 职责：
// 1. 内置插件目录（catalog）的列出/安装/卸载/启停/连通性测试。
// 2. 插件 MCP 的宿主调和引擎在 sinocode_core::on_demand_mcp（GUI/CLI 共用），
//    本模块仅做 catalog DTO 与文件状态读取。
// =============================================================================

use serde::Serialize;
use sinocode_plugins::catalog::{self, CatalogEntryMeta, CatalogParamMeta};
use sinocode_plugins::compat;
use sinocode_plugins::marketplace::{get_plugin_install_dir, is_plugin_package};
use sinocode_tools::mcp::{McpClient, McpTransportConfig};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// 包名 → (服务器名, 传输配置) 的按需连接表
pub type OnDemandTable = HashMap<String, Vec<(String, McpTransportConfig)>>;

/// 当前会话的按需 MCP Hub（会话 ID → Hub），切换会话时旧 Hub 被 deactivate
pub type OnDemandSession = Arc<
    tokio::sync::RwLock<
        Option<(
            String,
            std::sync::Arc<sinocode_core::on_demand_mcp::OnDemandMcpHub>,
        )>,
    >,
>;

// =============================================================================
// 连通性测试
// =============================================================================

/// 10s initialize 探活。错误信息不回显 API Key。
pub async fn test_connection(url: &str, api_key: &str) -> Result<(), String> {
    let mcp_url = catalog::normalize_mcp_base(url).map_err(|e| format!("{}", e))?;
    let mut headers = HashMap::new();
    let key = api_key.trim();
    if !key.is_empty() {
        headers.insert("Authorization".to_string(), format!("Bearer {}", key));
    }
    let transport = McpTransportConfig::Http {
        url: mcp_url,
        headers,
    };
    let mut client = McpClient::from_transport_config_trusted(&transport)
        .map_err(|e| strip_secret(&e.to_string()))?;
    client.set_server_name("catalog-connection-test".to_string());
    match tokio::time::timeout(Duration::from_secs(10), client.start()).await {
        Ok(Ok(())) => {
            let _ = client.stop().await;
            Ok(())
        }
        Ok(Err(e)) => Err(strip_secret(&e.to_string())),
        Err(_) => Err("连接超时（10s），请检查服务地址与服务是否已启动".to_string()),
    }
}

/// 从错误文本中剔除 Bearer 密钥，避免回显到 UI
fn strip_secret(msg: &str) -> String {
    let lower = msg.to_lowercase();
    if let Some(idx) = lower.find("bearer ") {
        let mut out = msg.to_string();
        let tail = &out[idx + 7..];
        let end = tail
            .find(|c: char| c == '"' || c == '\'' || c == ',' || c == '}' || c.is_whitespace())
            .unwrap_or(tail.len());
        out.replace_range(idx + 7..idx + 7 + end, "***");
        out
    } else {
        msg.to_string()
    }
}

// =============================================================================
// Catalog 状态 DTO
// =============================================================================

#[derive(Serialize)]
pub struct CatalogInstalledInfo {
    /// user / project
    pub scope: String,
    /// 非密钥参数的当前值（回填表单）
    pub params: HashMap<String, String>,
    /// 密钥参数是否已保存（值不回传前端）
    pub secrets_set: HashMap<String, bool>,
    /// 是否启用（disabled_plugins.json）
    pub enabled: bool,
}

#[derive(Serialize)]
pub struct CatalogItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub homepage: String,
    pub params: Vec<CatalogParamMeta>,
    pub installed: Option<CatalogInstalledInfo>,
}

/// 列出内置目录条目及其安装状态
pub async fn list_catalog(project_root: &str) -> Vec<CatalogItem> {
    let disabled = compat::load_disabled_plugins().await;
    let mut items = Vec::new();
    for meta in catalog::list_meta() {
        let installed = read_installed(&meta, project_root, &disabled).await;
        items.push(catalog_item_from_meta(meta, installed));
    }
    items
}

async fn read_installed(
    meta: &CatalogEntryMeta,
    project_root: &str,
    disabled: &[String],
) -> Option<CatalogInstalledInfo> {
    // 用户级优先，其次项目级
    let user_dir = get_plugin_install_dir("user", meta.id, None).ok()?;
    let proj_dir =
        get_plugin_install_dir("project", meta.id, Some(Path::new(project_root))).ok()?;
    let (dir, scope) = if is_plugin_package(&user_dir) {
        (user_dir, "user".to_string())
    } else if is_plugin_package(&proj_dir) {
        (proj_dir, "project".to_string())
    } else {
        return None;
    };

    let mut params = HashMap::new();
    let mut secrets_set = HashMap::new();
    if let Ok(content) = tokio::fs::read_to_string(dir.join("mcp").join("servers.json")).await {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
            for field in &meta.params {
                let pointer = format!("/mcpServers/{}/url", meta.id);
                if field.secret {
                    // 密钥位置由条目声明（HTTP 头 / stdio env），值不回传，仅回显是否已设置
                    let has = field
                        .secret_pointer
                        .and_then(|ptr| {
                            v.pointer(&format!("/mcpServers/{}/{}", meta.id, ptr))
                                .and_then(|x| x.as_str())
                        })
                        .map(|s| {
                            let raw = s.strip_prefix(field.secret_prefix).unwrap_or(s);
                            !raw.trim().is_empty()
                        })
                        .unwrap_or(false);
                    secrets_set.insert(field.id.to_string(), has);
                } else if let Some(val) = v.pointer(&pointer).and_then(|x| x.as_str()) {
                    // 回填时去掉安装器补的 /mcp 后缀，呈现用户填写的基址
                    params.insert(
                        field.id.to_string(),
                        val.trim_end_matches("/mcp").to_string(),
                    );
                }
            }
        }
    }

    Some(CatalogInstalledInfo {
        scope,
        params,
        secrets_set,
        enabled: !disabled.contains(&meta.id.to_string()),
    })
}

fn catalog_item_from_meta(
    meta: CatalogEntryMeta,
    installed: Option<CatalogInstalledInfo>,
) -> CatalogItem {
    CatalogItem {
        id: meta.id.to_string(),
        name: meta.name.to_string(),
        description: meta.description.to_string(),
        version: meta.version.to_string(),
        homepage: meta.homepage.to_string(),
        params: meta
            .params
            .into_iter()
            .map(|p| CatalogParamMeta {
                id: p.id,
                label: p.label,
                required: p.required,
                secret: p.secret,
                default: p.default,
                placeholder: p.placeholder,
                help: p.help,
                secret_pointer: p.secret_pointer,
                secret_prefix: p.secret_prefix,
            })
            .collect(),
        installed,
    }
}

// =============================================================================
// 安装 / 卸载 / 启停
// =============================================================================

/// 安装（或改参重装）内置插件包。成功返回安装目录显示字符串。
/// 安装即视为显式启用：自动从 disabled_plugins.json 移除该 id。
pub async fn install(id: &str, params: HashMap<String, String>) -> Result<String, String> {
    let entry = catalog::get_entry(id).ok_or_else(|| format!("未知内置插件: {}", id))?;
    let dest = catalog::install_builtin(entry, &params, "user", None)
        .await
        .map_err(|e| format!("{}", e))?;
    // 落盘后自动启用（历史上禁用后卸载重装不应保持停用态）
    let mut disabled = compat::load_disabled_plugins().await;
    if disabled.iter().any(|n| n == id) {
        disabled.retain(|n| n != id);
        compat::save_disabled_plugins(&disabled)
            .await
            .map_err(|e| format!("{}", e))?;
    }
    Ok(dest.display().to_string())
}

/// 卸载内置插件包（用户级与项目级同名包都会删除），并清除其禁用标记
pub async fn uninstall(id: &str, project_root: &str) -> Result<(), String> {
    let user_dir = get_plugin_install_dir("user", id, None).map_err(|e| format!("{}", e))?;
    let proj_dir = get_plugin_install_dir("project", id, Some(Path::new(project_root)))
        .map_err(|e| format!("{}", e))?;
    let mut removed_any = false;
    if is_plugin_package(&user_dir) {
        tokio::fs::remove_dir_all(&user_dir)
            .await
            .map_err(|e| format!("删除插件目录失败: {}", e))?;
        removed_any = true;
    }
    if is_plugin_package(&proj_dir) {
        tokio::fs::remove_dir_all(&proj_dir)
            .await
            .map_err(|e| format!("删除插件目录失败: {}", e))?;
        removed_any = true;
    }
    if !removed_any {
        return Err(format!("内置插件 {} 尚未安装", id));
    }
    // 清理可能残留的禁用标记
    let mut disabled = compat::load_disabled_plugins().await;
    if disabled.iter().any(|n| n == id) {
        disabled.retain(|n| n != id);
        let _ = compat::save_disabled_plugins(&disabled).await;
    }
    Ok(())
}

/// 启用/禁用内置插件包
pub async fn set_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut disabled = compat::load_disabled_plugins().await;
    if enabled {
        disabled.retain(|n| n != id);
    } else if !disabled.contains(&id.to_string()) {
        disabled.push(id.to_string());
    }
    compat::save_disabled_plugins(&disabled)
        .await
        .map_err(|e| format!("{}", e))
}
