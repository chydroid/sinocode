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
    /// 密钥在 mcp/servers.json 服务器对象内的存放位置（JSON Pointer，相对服务器对象）。
    /// 例：HTTP 型服务存于 headers/Authorization，stdio 型存于 env/SOME_API_KEY。
    /// 用于重装保留旧值与设置页回显（值本身永不回传前端）。
    pub secret_pointer: Option<&'static str>,
    /// 存放值的固定前缀（如 Bearer ），读取时需剥离；无前缀用空串。
    pub secret_prefix: &'static str,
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
    pub secret_pointer: Option<&'static str>,
    pub secret_prefix: &'static str,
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

// 内置编目：参数化生成插件包（mcp/servers.json + SKILL.md）→ 落盘 →
// reload_plugin_runtime → scan_plugin_transports → 按需连接中枢接管。
//
// 2026-12-03：移除 OpenViking / Playwright / Tavily 三个官方条目——它们的能力与
// 用户自行配置的 MCP 服务器完全重复，官方目录不再随程序分发这些连接器。
// 引擎（参数表单、密钥保留、install_builtin）保留，新增条目只需追加 CatalogEntry。
static CATALOG_ENTRIES: [CatalogEntry; 0] = [];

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
                    secret_pointer: p.secret_pointer,
                    secret_prefix: p.secret_prefix,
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
    let mut effective = params.clone();

    // 密钥留空且为重装：保留旧值（须先于必填校验，否则 Tavily 这类必填密钥会被误判缺失）
    if dest.exists() {
        preserve_secrets(entry, &dest, &mut effective)?;
    }

    // 必填校验（默认值补齐）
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

/// 重装时从旧 mcp/servers.json 按参数的 secret_pointer 保留密钥值。
/// 通用实现：新增条目只需在参数上声明 secret_pointer / secret_prefix。
fn preserve_secrets(
    entry: &CatalogEntry,
    dest: &Path,
    params: &mut HashMap<String, String>,
) -> PluginResult<()> {
    let servers_path = dest.join("mcp").join("servers.json");
    // 用户会给 servers.json 加中文说明，中文 Windows 编辑器会存成 GBK；
    // 直接 read_to_string 会让整份读取失败，重装时旧密钥被静默丢弃。
    let Ok(bytes) = std::fs::read(&servers_path) else {
        return Ok(());
    };
    let content = sinocode_tools::decode_output(&bytes);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
        return Ok(());
    };
    for field in entry.params {
        let Some(ptr) = field.secret_pointer else {
            continue;
        };
        if !param(params, field.id).is_empty() {
            continue;
        }
        let full = format!("/mcpServers/{}/{}", entry.id, ptr);
        if let Some(raw) = v.pointer(&full).and_then(|x| x.as_str()) {
            let key = raw.strip_prefix(field.secret_prefix).unwrap_or(raw);
            if !key.is_empty() {
                params.insert(field.id.to_string(), key.to_string());
            }
        }
    }
    Ok(())
}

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

    // 官方条目已全部移除（能力与用户自建 MCP 重复），这里用测试专用条目
    // 覆盖通用引擎：参数校验、render、密钥保留（含 GBK 读回）。
    const TEST_PARAM: CatalogParamField = CatalogParamField {
        id: "api_key",
        label: "测试密钥",
        required: true,
        secret: true,
        default: "",
        placeholder: "",
        help: "",
        secret_pointer: Some("env/TEST_API_KEY"),
        secret_prefix: "",
    };

    const TEST_PARAMS: [CatalogParamField; 1] = [TEST_PARAM];

    fn generate_test(params: &HashMap<String, String>) -> PluginResult<Vec<GeneratedFile>> {
        let api_key = param(params, "api_key");
        if api_key.is_empty() {
            return Err(PluginError::Other("缺少必填参数: 测试密钥".to_string()));
        }
        let servers_json = serde_json::to_string_pretty(&serde_json::json!({
            "x-sinocode-on-demand": true,
            "mcpServers": { "test-server": { "command": "npx", "env": { "TEST_API_KEY": api_key } } }
        }))
        .map_err(|e| PluginError::Other(format!("生成 servers.json 失败: {}", e)))?;
        Ok(vec![GeneratedFile {
            rel_path: "mcp/servers.json",
            content: servers_json,
        }])
    }

    static TEST_ENTRY: CatalogEntry = CatalogEntry {
        id: "test-server",
        name: "测试条目",
        description: "引擎测试用",
        version: "0.0.0",
        homepage: "",
        params: &TEST_PARAMS,
        generate: generate_test,
    };

    #[test]
    fn catalog_has_no_official_entries() {
        // 2026-12-03：三个官方条目已删除，目录应为空且不残留旧 id。
        assert!(entries().is_empty());
        for id in ["openviking", "playwright", "tavily-search"] {
            assert!(get_entry(id).is_none(), "官方条目 {} 不应存在", id);
        }
        assert!(list_meta().is_empty());
    }

    #[test]
    fn render_generates_on_demand_server() {
        let files = TEST_ENTRY.render(&p(&[("api_key", "k1")])).unwrap();
        let servers = files
            .iter()
            .find(|(path, _)| *path == "mcp/servers.json")
            .unwrap()
            .1
            .clone();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(v["x-sinocode-on-demand"], true);
        assert_eq!(v["mcpServers"]["test-server"]["env"]["TEST_API_KEY"], "k1");
    }

    #[test]
    fn render_requires_secret() {
        assert!(TEST_ENTRY.render(&p(&[("api_key", "")])).is_err());
    }

    #[tokio::test]
    async fn install_and_reinstall_preserves_secret() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        let dest = install_builtin(
            &TEST_ENTRY,
            &p(&[("api_key", "secret-k")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();
        assert!(dest.join("mcp/servers.json").exists());

        // 重装：密钥留空 → 必填校验前先保留旧值，不应报错
        let dest2 = install_builtin(
            &TEST_ENTRY,
            &p(&[("api_key", "")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();
        assert_eq!(dest, dest2);
        let servers = std::fs::read_to_string(dest.join("mcp/servers.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(
            v["mcpServers"]["test-server"]["env"]["TEST_API_KEY"],
            "secret-k"
        );
    }

    /// 重装保留密钥：`mcp/servers.json` 被存成 GBK（用户加了中文说明）时，
    /// 旧密钥不能被静默丢弃——读失败会让重装的必填校验直接报错。
    ///
    /// 2026-11-21 实测：`preserve_secrets` 用 `read_to_string` 读该文件，
    /// 中文 Windows 编辑器存成 GBK 后整份读取失败，用户必须重新填一次密钥。
    #[tokio::test]
    async fn reinstall_preserves_secret_from_gbk_servers_json() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        let dest = install_builtin(
            &TEST_ENTRY,
            &p(&[("api_key", "secret-k")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();

        // 用 GBK 覆盖 servers.json：正文含中文说明（"中文说明" 的 GBK 字节）。
        let servers_path = dest.join("mcp/servers.json");
        let mut gbk: Vec<u8> = br#"{"mcpServers":{"test-server":{"description":""#.to_vec();
        gbk.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4, 0xCB, 0xB5, 0xC3, 0xF7]);
        gbk.extend_from_slice(br#"","env":{"TEST_API_KEY":"secret-k"}}}}"#);
        std::fs::write(&servers_path, &gbk).unwrap();

        // 重装：密钥留空 → 旧值应从 GBK 文件里读回来（不应静默丢失）
        install_builtin(
            &TEST_ENTRY,
            &p(&[("api_key", "")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();
        let servers = std::fs::read_to_string(&servers_path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(
            v["mcpServers"]["test-server"]["env"]["TEST_API_KEY"],
            "secret-k"
        );
    }
}
