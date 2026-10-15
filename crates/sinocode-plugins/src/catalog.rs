// =============================================================================
// SinoCode Plugins - 内置插件目录（Built-in Catalog）
// =============================================================================
// 随程序分发的插件包模板：UI 由条目元数据驱动，安装 = 参数化生成插件包文件
// 并落盘到 ~/.sinocode/plugins/<id>/。新增插件只需追加一个 CatalogEntry。
// =============================================================================

use crate::error::{PluginError, PluginResult};
use crate::marketplace::get_plugin_install_dir;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::info;

/// 安装参数表单字段（驱动设置页表单）
#[derive(Debug, Clone)]
pub struct CatalogParamField {
    pub id: &'static str,
    pub label: &'static str,
    pub required: bool,
    /// true → 密钥类输入（password 框、掩码、不回显）
    pub secret: bool,
    pub default: &'static str,
    pub placeholder: &'static str,
    pub help: &'static str,
}

/// 生成的单个文件
struct GeneratedFile {
    rel_path: &'static str,
    content: String,
}

/// 内置插件目录条目
pub struct CatalogEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub homepage: &'static str,
    pub params: &'static [CatalogParamField],
    generate: fn(&HashMap<String, String>) -> PluginResult<Vec<GeneratedFile>>,
}

impl CatalogEntry {
    /// 生成插件包文件（不落盘）
    pub fn render(
        &self,
        params: &HashMap<String, String>,
    ) -> PluginResult<Vec<(&'static str, String)>> {
        Ok((self.generate)(params)?
            .into_iter()
            .map(|f| (f.rel_path, f.content))
            .collect())
    }
}

#[derive(Serialize)]
pub struct CatalogParamMeta {
    pub id: &'static str,
    pub label: &'static str,
    pub required: bool,
    pub secret: bool,
    pub default: &'static str,
    pub placeholder: &'static str,
    pub help: &'static str,
}

#[derive(Serialize)]
pub struct CatalogEntryMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub homepage: &'static str,
    pub params: Vec<CatalogParamMeta>,
}

const OPENVIKING_ID: &str = "openviking";
const OV_PLUGIN_VERSION: &str = "1.0.0";

static CATALOG_ENTRIES: [CatalogEntry; 1] = [CatalogEntry {
    id: OPENVIKING_ID,
    name: "OpenViking 上下文数据库",
    description: "火山引擎 OpenViking 连接器：跨会话长期记忆、历史经验与资源检索。工具按需加载，激活技能后才连接服务。",
    version: OV_PLUGIN_VERSION,
    homepage: "https://github.com/volcengine/OpenViking",
    params: &[
        CatalogParamField {
            id: "url",
            label: "服务地址",
            required: true,
            secret: false,
            default: "http://127.0.0.1:1933",
            placeholder: "http://127.0.0.1:1933 或 https://你的服务域名",
            help: "本机自建默认 http://127.0.0.1:1933；火山云与远程服务填实际域名。安装器自动补 /mcp 后缀。",
        },
        CatalogParamField {
            id: "api_key",
            label: "API Key（选填）",
            required: false,
            secret: true,
            default: "",
            placeholder: "本地免鉴权可留空；远程服务填 API Key",
            help: "以 Authorization: Bearer 形式发送；留空表示本地免鉴权模式。",
        },
    ],
    generate: generate_openviking,
}];

/// 全部内置条目
pub fn entries() -> &'static [CatalogEntry] {
    &CATALOG_ENTRIES
}

/// 按 id 查找条目
pub fn get_entry(id: &str) -> Option<&'static CatalogEntry> {
    entries().iter().find(|e| e.id == id)
}

/// 条目的可序列化元数据列表（供 Tauri 命令返回前端）
pub fn list_meta() -> Vec<CatalogEntryMeta> {
    entries().iter().map(CatalogEntryMeta::from).collect()
}

impl From<&CatalogEntry> for CatalogEntryMeta {
    fn from(e: &CatalogEntry) -> Self {
        Self {
            id: e.id,
            name: e.name,
            description: e.description,
            version: e.version,
            homepage: e.homepage,
            params: e
                .params
                .iter()
                .map(|p| CatalogParamMeta {
                    id: p.id,
                    label: p.label,
                    required: p.required,
                    secret: p.secret,
                    default: p.default,
                    placeholder: p.placeholder,
                    help: p.help,
                })
                .collect(),
        }
    }
}

// =============================================================================
// 参数工具
// =============================================================================

fn param(params: &HashMap<String, String>, id: &str) -> String {
    params
        .get(id)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// 把服务基址规范化为 MCP 端点 URL：
/// - 仅允许 http/https，且必须带主机名
/// - 去掉尾部 `/`
/// - 路径已以 `/mcp` 结尾则原样返回，否则补 `/mcp`
pub fn normalize_mcp_base(input: &str) -> PluginResult<String> {
    let raw = input.trim().trim_end_matches('/');
    if raw.is_empty() {
        return Err(PluginError::Other("服务地址不能为空".to_string()));
    }
    let rest = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .ok_or_else(|| PluginError::Other("服务地址必须以 http:// 或 https:// 开头".to_string()))?;
    // 拒绝 http:///path 这类无主机地址
    if rest.is_empty() || rest.starts_with('/') {
        return Err(PluginError::Other("服务地址缺少主机名".to_string()));
    }
    if raw.ends_with("/mcp") {
        Ok(raw.to_string())
    } else {
        Ok(format!("{}/mcp", raw))
    }
}

/// 已安装插件包目录（用户级/项目级）
pub fn install_dir(id: &str, scope: &str, project_root: Option<&Path>) -> PluginResult<PathBuf> {
    get_plugin_install_dir(scope, id, project_root)
}

/// 生成并落盘内置插件包。
///
/// - `scope` = user/project；目标已存在时整体覆盖重生成（改参重装）。
/// - 密钥字段（secret）传入空值且目标包已存在时，自动保留旧值，避免回显/重填。
pub async fn install_builtin(
    entry: &CatalogEntry,
    params: &HashMap<String, String>,
    scope: &str,
    project_root: Option<&Path>,
) -> PluginResult<PathBuf> {
    let dest = install_dir(entry.id, scope, project_root)?;

    // 必填校验（默认值补齐）
    let mut effective = params.clone();
    for field in entry.params {
        let v = effective.get(field.id).map(|s| s.trim()).unwrap_or("");
        if v.is_empty() {
            if !field.default.is_empty() {
                effective.insert(field.id.to_string(), field.default.to_string());
            } else if field.required {
                return Err(PluginError::Other(format!("缺少必填参数: {}", field.label)));
            }
        }
    }

    // 密钥留空且为重装：保留旧值
    if dest.exists() {
        preserve_secrets(entry, &dest, &mut effective)?;
    }

    let files = entry.render(&effective)?;
    if dest.exists() {
        tokio::fs::remove_dir_all(&dest)
            .await
            .map_err(|e| PluginError::Other(format!("清理旧插件目录失败: {}", e)))?;
    }
    tokio::fs::create_dir_all(&dest)
        .await
        .map_err(|e| PluginError::Other(format!("创建插件目录失败: {}", e)))?;
    for (rel_path, content) in &files {
        let path = dest.join(rel_path);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| PluginError::Other(format!("创建插件子目录失败: {}", e)))?;
        }
        sinocode_tools::atomic_write_file(&path, content.as_bytes())
            .await
            .map_err(|e| PluginError::Other(format!("写入插件文件 {} 失败: {}", rel_path, e)))?;
    }
    info!(
        "内置插件 {} 已安装到 {}（{} 个文件）",
        entry.id,
        dest.display(),
        files.len()
    );
    Ok(dest)
}

/// 重装时从旧 mcp/servers.json 保留密钥（当前仅 Bearer 头，条目可在未来扩展）
fn preserve_secrets(
    entry: &CatalogEntry,
    dest: &Path,
    params: &mut HashMap<String, String>,
) -> PluginResult<()> {
    if entry.id != OPENVIKING_ID {
        return Ok(());
    }
    let key_field = "api_key";
    if !param(params, key_field).is_empty() {
        return Ok(());
    }
    let servers_path = dest.join("mcp").join("servers.json");
    let Ok(content) = std::fs::read_to_string(&servers_path) else {
        return Ok(());
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
        return Ok(());
    };
    if let Some(key) = v
        .pointer("/mcpServers/openviking/headers/Authorization")
        .and_then(|v| v.as_str())
        .and_then(|s| s.strip_prefix("Bearer "))
    {
        params.insert(key_field.to_string(), key.to_string());
    }
    Ok(())
}

// =============================================================================
// OpenViking 条目生成逻辑
// =============================================================================

fn generate_openviking(params: &HashMap<String, String>) -> PluginResult<Vec<GeneratedFile>> {
    let base = param(params, "url");
    let mcp_url = normalize_mcp_base(&base)?;
    let api_key = param(params, "api_key");

    let plugin_json = serde_json::to_string_pretty(&serde_json::json!({
        "name": "openviking",
        "description": "OpenViking 上下文数据库连接器（按需 MCP 工具 + 记忆技能）",
        "version": OV_PLUGIN_VERSION,
        "author": "SinoCode built-in catalog",
        "homepage": "https://github.com/volcengine/OpenViking",
        "license": "Apache-2.0",
        "keywords": ["memory", "context", "openviking"],
    }))
    .map_err(|e| PluginError::Other(format!("生成 plugin.json 失败: {}", e)))?;

    let server_entry = if api_key.is_empty() {
        serde_json::json!({ "type": "http", "url": mcp_url })
    } else {
        serde_json::json!({
            "type": "http",
            "url": mcp_url,
            "headers": { "Authorization": format!("Bearer {}", api_key) }
        })
    };
    let servers_json = serde_json::to_string_pretty(&serde_json::json!({
        "x-sinocode-on-demand": true,
        "mcpServers": { "openviking": server_entry }
    }))
    .map_err(|e| PluginError::Other(format!("生成 servers.json 失败: {}", e)))?;

    Ok(vec![
        GeneratedFile {
            rel_path: ".claude-plugin/plugin.json",
            content: plugin_json,
        },
        GeneratedFile {
            rel_path: "mcp/servers.json",
            content: servers_json,
        },
        GeneratedFile {
            rel_path: "skills/openviking-memory/SKILL.md",
            content: OPENVIKING_SKILL_MD.to_string(),
        },
    ])
}

const OPENVIKING_SKILL_MD: &str = r#"---
name: openviking-memory
description: 跨会话长期记忆与历史经验检索（OpenViking 上下文数据库）。需要回忆"上次/以前/记住"的信息、查找历史任务经验、沉淀可复用知识或项目资源时使用。
triggers: [记住, 回忆, 上次, 以前, 记忆, 经验, 教训, openviking]
tags: [memory, context, openviking]
---

# OpenViking 记忆工作流

你已接通 OpenViking 上下文数据库（viking:// 文件式记忆）。仅在确有跨会话信息需求时使用，避免无谓调用。

## 何时检索
- 用户提到"上次/之前/以前/还记得/按惯例"等跨会话指代。
- 长任务中需要历史决策、踩坑教训、相似任务经验。
- 当前上下文缺少项目背景，而该背景可能已被沉淀。

## 怎么检索
1. 先用 `search`（结合当前任务规划查询）或 `find`（直接条件查询）。
2. 结果按目录返回：先看 L0 摘要 / L1 概览判断相关性，相关再 `read` L2 全文；用 `list`/`tree` 定位目录，`grep`/`glob` 精确找文件。
3. 只取与当前任务相关的内容，引用后简要说明用了哪条记忆。

## 何时沉淀
- 任务正常完成后：把可复用的决策、根因、踩坑、用户偏好写入记忆（`remember`）。
- 用户明确说"记住……"：立即 `remember`，一条记忆只写一个主题，具体、可复用。
- 文档/代码库/网页等大块资料用 `add_resource` 登记，由数据库解析建索引。
- 删除错误记忆用 `forget`。

## 降级
- 工具报错或服务不可达：立即放弃记忆路线，用当前上下文和本地文件继续，不重复重试、不阻塞任务，并提示用户可在"设置→插件"检查 OpenViking 地址与 API Key。
"#;

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn normalize_mcp_base_cases() {
        assert_eq!(
            normalize_mcp_base("http://127.0.0.1:1933/").unwrap(),
            "http://127.0.0.1:1933/mcp"
        );
        assert_eq!(
            normalize_mcp_base("https://ov.example.com").unwrap(),
            "https://ov.example.com/mcp"
        );
        assert_eq!(
            normalize_mcp_base("https://ov.example.com/mcp").unwrap(),
            "https://ov.example.com/mcp"
        );
        assert_eq!(
            normalize_mcp_base(" https://ov.example.com/mcp/ ").unwrap(),
            "https://ov.example.com/mcp"
        );
        assert!(normalize_mcp_base("ftp://x.com").is_err());
        assert!(normalize_mcp_base("").is_err());
        assert!(normalize_mcp_base("not a url").is_err());
    }

    #[test]
    fn render_openviking_with_key() {
        let entry = get_entry("openviking").expect("openviking 条目存在");
        let files = entry
            .render(&p(&[("url", "https://ov.example.com/"), ("api_key", "k1")]))
            .unwrap();
        let servers = files
            .iter()
            .find(|(path, _)| *path == "mcp/servers.json")
            .unwrap()
            .1
            .clone();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(
            v["mcpServers"]["openviking"]["url"],
            "https://ov.example.com/mcp"
        );
        assert_eq!(
            v["mcpServers"]["openviking"]["headers"]["Authorization"],
            "Bearer k1"
        );
        assert_eq!(v["x-sinocode-on-demand"], true);
        assert!(files
            .iter()
            .any(|(path, _)| *path == ".claude-plugin/plugin.json"));
        assert!(files
            .iter()
            .any(|(path, _)| *path == "skills/openviking-memory/SKILL.md"));
    }

    #[test]
    fn render_openviking_local_no_headers() {
        let entry = get_entry("openviking").unwrap();
        let files = entry
            .render(&p(&[("url", "http://127.0.0.1:1933"), ("api_key", "")]))
            .unwrap();
        let servers = files
            .iter()
            .find(|(path, _)| *path == "mcp/servers.json")
            .unwrap()
            .1
            .clone();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert!(v["mcpServers"]["openviking"]
            .as_object()
            .unwrap()
            .get("headers")
            .is_none());
        assert_eq!(
            v["mcpServers"]["openviking"]["url"],
            "http://127.0.0.1:1933/mcp"
        );
    }

    #[test]
    fn skill_body_budget_and_metadata() {
        let body = OPENVIKING_SKILL_MD;
        // front matter 可被兼容层解析：name 字段存在
        assert!(body.contains("name: openviking-memory"));
        let fm_end = body.match_indices("---").nth(1).unwrap().0;
        let content = &body[fm_end + 3..];
        let cjk = content
            .chars()
            .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
            .count();
        assert!(cjk <= 800, "技能正文汉字数 {} 超出 800 上限", cjk);
        // 五要素齐备
        for kw in ["何时检索", "怎么检索", "何时沉淀", "降级", "read"] {
            assert!(content.contains(kw), "缺少要素: {}", kw);
        }
    }

    #[test]
    fn catalog_is_data_driven() {
        let metas = list_meta();
        assert!(metas.iter().any(|m| m.id == "openviking"));
        let ov = metas.iter().find(|m| m.id == "openviking").unwrap();
        assert!(ov.params.iter().any(|f| f.id == "url" && f.required));
        assert!(ov.params.iter().any(|f| f.id == "api_key" && f.secret));
    }

    #[tokio::test]
    async fn install_and_reinstall_preserves_secret() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        // HOME 覆盖：get_plugin_install_dir 走真实 dirs::home_dir，无法直接重定向；
        // 这里直接验证 render + 文件落盘语义（project 作用域落到临时项目目录）。
        let project = root.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let entry = get_entry("openviking").unwrap();

        let dest = install_builtin(
            entry,
            &p(&[("url", "http://127.0.0.1:1933"), ("api_key", "secret-k")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();
        assert!(dest.join(".claude-plugin/plugin.json").exists());

        // 重装：api_key 留空 → 保留旧值；url 改掉
        let dest2 = install_builtin(
            entry,
            &p(&[("url", "https://ov2.example.com"), ("api_key", "")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();
        assert_eq!(dest, dest2);
        let servers = std::fs::read_to_string(dest.join("mcp/servers.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(
            v["mcpServers"]["openviking"]["url"],
            "https://ov2.example.com/mcp"
        );
        assert_eq!(
            v["mcpServers"]["openviking"]["headers"]["Authorization"],
            "Bearer secret-k"
        );
    }
}
