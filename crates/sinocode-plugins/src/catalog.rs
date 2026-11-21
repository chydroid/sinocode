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
    /// 例：OpenViking 存于 headers/Authorization，Tavily 存于 env/TAVILY_API_KEY。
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

const OPENVIKING_ID: &str = "openviking";
const OV_PLUGIN_VERSION: &str = "1.0.0";

// 浏览器自动化 / 联网搜索类 MCP 从「用户手工敲 npx 命令」下沉为内置编目一键安装
// （与 OpenViking 同一套 install_builtin 流程）：自己敲命令 + 自配代理门槛太高，
// 导致 MCP 能力实际不可用。内置编目 = 参数化生成插件包（mcp/servers.json +
// SKILL.md）→ 落盘 → reload_plugin_runtime → scan_plugin_transports →
// 按需连接中枢接管。Playwright 首次启动要下载浏览器内核；Tavily 默认走国内镜像。
// stdio 子进程继承父进程环境，系统代理变量（HTTP(S)_PROXY）随应用启动时的
// 规范化一起生效，无需额外注入。
const PLAYWRIGHT_ID: &str = "playwright";
const TAVILY_ID: &str = "tavily-search";
const BROWSER_PLUGIN_VERSION: &str = "1.0.0";

static CATALOG_ENTRIES: [CatalogEntry; 3] = [
    CatalogEntry {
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
            secret_pointer: None,
            secret_prefix: "",
        },
        CatalogParamField {
            id: "api_key",
            label: "API Key（选填）",
            required: false,
            secret: true,
            default: "",
            placeholder: "本地免鉴权可留空；远程服务填 API Key",
            help: "以 Authorization: Bearer 形式发送；留空表示本地免鉴权模式。",
            secret_pointer: Some("headers/Authorization"),
            secret_prefix: "Bearer ",
        },
    ],
    generate: generate_openviking,
},
    // ── 浏览器自动化 ──
    CatalogEntry {
        id: PLAYWRIGHT_ID,
        name: "Playwright 浏览器自动化",
        description: "用真实浏览器（Chromium）完成需要 JS 渲染的网页操作：导航、点击、填表、截图、抓取动态内容。首次启动 npx 会下载浏览器内核，请保持联网。",
        version: BROWSER_PLUGIN_VERSION,
        homepage: "https://github.com/microsoft/playwright-mcp",
        params: &[],
        generate: generate_playwright,
    },
    // ── 联网搜索（API 引擎，比内置 web_search 更结构化） ──
    CatalogEntry {
        id: TAVILY_ID,
        name: "Tavily 联网搜索",
        description: "Tavily 搜索 API：返回结构化结果（标题/URL/摘要），适合需要精确引用来源的深度调研。需自行到 https://tavily.com 申请 API Key。",
        version: BROWSER_PLUGIN_VERSION,
        homepage: "https://github.com/tavily-ai/tavily-mcp",
        params: &[
            CatalogParamField {
                id: "api_key",
                label: "Tavily API Key",
                required: true,
                secret: true,
                default: "",
                placeholder: "tvly-...",
                help: "到 https://tavily.com 免费申请；留空无法使用。",
                secret_pointer: Some("env/TAVILY_API_KEY"),
                secret_prefix: "",
            },
        ],
        generate: generate_tavily,
    },
];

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

// =============================================================================
// Playwright / Tavily 条目生成逻辑
// =============================================================================

/// 生成 Playwright 浏览器自动化插件包。
///
/// 首次启动 npx playwright-mcp 会下载浏览器内核，需保持联网。
/// stdio 子进程继承父进程环境变量（含 GUI 启动时规范化过的代理变量）。
/// 不覆盖 PLAYWRIGHT_BROWSERS_PATH：Playwright 默认按平台选择缓存目录，
/// 且不展开 `~`（相对路径会落到子进程 cwd，安装目录通常不可写）。
fn generate_playwright(_params: &HashMap<String, String>) -> PluginResult<Vec<GeneratedFile>> {
    let plugin_json = serde_json::to_string_pretty(&serde_json::json!({
        "name": PLAYWRIGHT_ID,
        "description": "Playwright 浏览器自动化（Chromium）：导航/点击/填表/截图/抓取动态内容",
        "version": BROWSER_PLUGIN_VERSION,
        "author": "SinoCode built-in catalog",
        "homepage": "https://github.com/microsoft/playwright-mcp",
        "license": "MIT",
        "keywords": ["browser", "playwright", "automation", "mcp"],
    }))
    .map_err(|e| PluginError::Other(format!("生成 plugin.json 失败: {}", e)))?;

    let servers_json = serde_json::to_string_pretty(&serde_json::json!({
        "x-sinocode-on-demand": true,
        "mcpServers": {
            PLAYWRIGHT_ID: {
                "command": "npx",
                "args": ["-y", "@playwright/mcp@latest"]
            }
        }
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
            rel_path: "skills/playwright-browser/SKILL.md",
            content: PLAYWRIGHT_SKILL_MD.to_string(),
        },
    ])
}

/// 生成 Tavily 联网搜索插件包。
/// 与手工添加 MCP 一致，默认注入国内镜像 TAVILY_BASE_URL（想用官方域名可覆盖）。
fn generate_tavily(params: &HashMap<String, String>) -> PluginResult<Vec<GeneratedFile>> {
    let api_key = param(params, "api_key");
    if api_key.is_empty() {
        return Err(PluginError::Other(
            "缺少必填参数: Tavily API Key".to_string(),
        ));
    }

    let plugin_json = serde_json::to_string_pretty(&serde_json::json!({
        "name": TAVILY_ID,
        "description": "Tavily 联网搜索 API：结构化结果（标题/URL/摘要），适合精确引用来源的深度调研",
        "version": BROWSER_PLUGIN_VERSION,
        "author": "SinoCode built-in catalog",
        "homepage": "https://github.com/tavily-ai/tavily-mcp",
        "license": "MIT",
        "keywords": ["search", "tavily", "web", "mcp"],
    }))
    .map_err(|e| PluginError::Other(format!("生成 plugin.json 失败: {}", e)))?;

    let servers_json = serde_json::to_string_pretty(&serde_json::json!({
        "x-sinocode-on-demand": true,
        "mcpServers": {
            TAVILY_ID: {
                "command": "npx",
                "args": ["-y", "tavily-mcp@latest"],
                "env": {
                    "TAVILY_API_KEY": api_key,
                    "TAVILY_BASE_URL": "https://api.tavily.cn"
                }
            }
        }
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
            rel_path: "skills/tavily-search/SKILL.md",
            content: TAVILY_SKILL_MD.to_string(),
        },
    ])
}

/// Playwright 技能：按需连接的触发入口（加载此技能才会连接 Playwright MCP）。
const PLAYWRIGHT_SKILL_MD: &str = r#"---
name: playwright-browser
description: 用真实 Chromium 浏览器完成需要 JS 渲染的网页操作：打开页面、点击、填表、截图、抓取动态内容。仅在内置 web_fetch 拿不到内容或需要交互时使用。
triggers: [浏览器, 打开网页, 点击, 填表, 截图, 动态网页, playwright]
tags: [browser, playwright, automation, mcp]
---

# Playwright 浏览器工作流

已接通 Playwright MCP（本地 Chromium）。静态页面优先用 web_fetch，下列情形才用浏览器。

## 何时使用
- 页面内容由 JS 动态渲染，web_fetch 只拿到空壳。
- 需要登录态、点击、滚动、填表、下载或截图验证。
- 需要在真实浏览器里复现前端问题。

## 怎么使用
1. 先 `browser_navigate` 打开目标 URL，等页面加载完成。
2. 用 `browser_snapshot` 读取可访问性树定位元素（比截图更省 token）；需要时 `browser_take_screenshot`。
3. 交互用 `browser_click` / `browser_type`，每次操作后重新 snapshot 确认状态。
4. 取数据优先用 snapshot 文本；大段内容再落盘处理。

## 注意
- 首次调用要等 npx 下载浏览器内核，可能较慢，不要重复重试。
- 结束时用 `browser_close`，避免残留进程。

## 降级
- 工具报错或超时：改用 web_fetch / web_search，或提示用户检查网络与代理，不阻塞主任务。
"#;

/// Tavily 技能：按需连接的触发入口（加载此技能才会连接 Tavily MCP）。
const TAVILY_SKILL_MD: &str = r#"---
name: tavily-search
description: Tavily 搜索 API：返回结构化结果（标题/URL/摘要），适合需要精确引用来源的联网调研。内置 web_search 无结果或需要引用时使用。
triggers: [搜索, 联网, 调研, 查找资料, tavily, 来源]
tags: [search, tavily, web, mcp]
---

# Tavily 联网搜索工作流

已接通 Tavily MCP。简单事实优先内置 web_search；需要结构化结果与来源引用时用 Tavily。

## 何时使用
- 需要带 URL 与摘要的搜索结果，便于引用来源。
- 内置搜索无结果或质量差，需要换引擎重试。
- 深度调研需要多轮检索 + 内容提取。

## 怎么使用
1. 用 Tavily 搜索：查询写成具体问题或关键词组合，一次 3-5 条即可。
2. 需要正文时按 URL 再提取，总结要点并附链接。
3. 多条结果交叉验证，冲突时说明分歧。

## 注意
- 结果可能过时：注明检索时间，重要结论引用原始来源。
- 避免重复搜索同一查询。

## 降级
- 服务报错（密钥失效/额度用尽）：改用内置 web_search/web_fetch，并提示用户检查 Tavily API Key。
"#;

const OPENVIKING_SKILL_MD: &str = r#"---
name: openviking-memory
description: 跨会话长期记忆与历史经验检索（OpenViking 上下文数据库）。需要回忆"上次/以前/记住"的信息、查找历史任务经验、沉淀可复用知识或项目资源时使用。
triggers: [记住, 回忆, 上次, 以前, 记忆, 经验, 教训, openviking]
tags: [memory, context, openviking]
---

# OpenViking 记忆工作流

已接通 OpenViking 上下文数据库（viking:// 文件式记忆）。仅在确有跨会话信息需求时使用，避免无谓调用。

## 何时检索
- 用户提到"上次/之前/以前/还记得/按惯例"等跨会话指代。
- 长任务需要历史决策、踩坑教训、相似任务经验。
- 当前上下文缺少项目背景，而该背景可能已被沉淀。

## 怎么检索
1. 先用 `search`（按当前任务组织查询）或 `find`（按条件直接查询）。
2. 结果按目录返回：先看 L0 摘要 / L1 概览判断相关性，相关再 `read` L2 全文；用 `list`/`tree` 定位目录，`grep`/`glob` 精确找文件。
3. 只取与当前任务相关的内容，引用后简要说明用了哪条记忆。

## 何时沉淀
- 任务完成后：把可复用的决策、根因、踩坑、用户偏好写入记忆（`remember`）。
- 用户明确说"记住……"：立即 `remember`，一条记忆只写一个主题，具体、可复用。
- 文档/代码库/网页等大块资料用 `add_resource` 登记，由数据库解析建索引。
- 删除错误记忆用 `forget`。

## 降级
- 工具报错或服务不可达：立即放弃记忆路线，用当前上下文和本地文件继续，不重试、不阻塞任务，并提示用户可在"设置→插件"检查 OpenViking 地址与 API Key。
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
        // 浏览器自动化 / 联网搜索已下沉为内置条目
        assert!(metas.iter().any(|m| m.id == "playwright"));
        let tv = metas.iter().find(|m| m.id == "tavily-search").unwrap();
        assert!(tv
            .params
            .iter()
            .any(|f| f.id == "api_key" && f.secret && f.required));
    }

    #[test]
    fn render_playwright_generates_npx_stdio_server() {
        let entry = get_entry("playwright").unwrap();
        let files = entry.render(&p(&[])).unwrap();
        let servers = files
            .iter()
            .find(|(path, _)| *path == "mcp/servers.json")
            .unwrap()
            .1
            .clone();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(v["x-sinocode-on-demand"], true);
        assert_eq!(v["mcpServers"]["playwright"]["command"], "npx");
        assert_eq!(v["mcpServers"]["playwright"]["args"][0], "-y");
        assert_eq!(
            v["mcpServers"]["playwright"]["args"][1],
            "@playwright/mcp@latest"
        );
        // 不写 PLAYWRIGHT_BROWSERS_PATH：Playwright 不展开 `~`，默认目录才是对的
        assert!(v["mcpServers"]["playwright"].get("env").is_none());
        assert!(files
            .iter()
            .any(|(path, _)| *path == ".claude-plugin/plugin.json"));
        // 按需 MCP 只在包内技能被加载时激活，必须随包下发 SKILL.md
        assert!(files
            .iter()
            .any(|(path, _)| *path == "skills/playwright-browser/SKILL.md"));
    }

    #[test]
    fn render_tavily_requires_key_and_writes_env() {
        let entry = get_entry("tavily-search").unwrap();
        // 缺密钥必须报错（不能生成一个永远不可用的包）
        assert!(entry.render(&p(&[("api_key", "")])).is_err());

        let files = entry.render(&p(&[("api_key", "tvly-test")])).unwrap();
        let servers = files
            .iter()
            .find(|(path, _)| *path == "mcp/servers.json")
            .unwrap()
            .1
            .clone();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(v["x-sinocode-on-demand"], true);
        assert_eq!(v["mcpServers"]["tavily-search"]["command"], "npx");
        assert_eq!(
            v["mcpServers"]["tavily-search"]["env"]["TAVILY_API_KEY"],
            "tvly-test"
        );
        // 与手工安装路径一致：默认走国内镜像，避免直连超时
        assert_eq!(
            v["mcpServers"]["tavily-search"]["env"]["TAVILY_BASE_URL"],
            "https://api.tavily.cn"
        );
        // 按需 MCP 只在包内技能被加载时激活，必须随包下发 SKILL.md
        assert!(files
            .iter()
            .any(|(path, _)| *path == "skills/tavily-search/SKILL.md"));
    }

    #[tokio::test]
    async fn reinstall_tavily_preserves_env_secret() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let entry = get_entry("tavily-search").unwrap();

        let dest = install_builtin(
            entry,
            &p(&[("api_key", "tvly-secret")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();

        // 重装：密钥留空 → 必填校验前先保留旧值，不应报错
        let dest2 = install_builtin(entry, &p(&[("api_key", "")]), "project", Some(&project))
            .await
            .unwrap();
        assert_eq!(dest, dest2);
        let servers = std::fs::read_to_string(dest.join("mcp/servers.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(
            v["mcpServers"]["tavily-search"]["env"]["TAVILY_API_KEY"],
            "tvly-secret"
        );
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
        let entry = get_entry("tavily-search").unwrap();

        let dest = install_builtin(
            entry,
            &p(&[("api_key", "tvly-secret")]),
            "project",
            Some(&project),
        )
        .await
        .unwrap();

        // 用 GBK 覆盖 servers.json：正文含中文说明（"中文说明" 的 GBK 字节）。
        let servers_path = dest.join("mcp/servers.json");
        let mut gbk: Vec<u8> = br#"{"mcpServers":{"tavily-search":{"description":""#.to_vec();
        gbk.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4, 0xCB, 0xB5, 0xC3, 0xF7]);
        gbk.extend_from_slice(br#"","env":{"TAVILY_API_KEY":"tvly-secret"}}}}"#);
        std::fs::write(&servers_path, &gbk).unwrap();

        // 重装：密钥留空 → 旧值应从 GBK 文件里读回来（不应静默丢失）
        install_builtin(entry, &p(&[("api_key", "")]), "project", Some(&project))
            .await
            .unwrap();
        let servers = std::fs::read_to_string(&servers_path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&servers).unwrap();
        assert_eq!(
            v["mcpServers"]["tavily-search"]["env"]["TAVILY_API_KEY"],
            "tvly-secret"
        );
    }
}
