// =============================================================================
// CnCoder Tools - Built-in MCP Servers
// =============================================================================
// 内置 MCP 服务器，以原生 Rust 实现，无需外部子进程或配置。
// 提供 4 个内置 MCP 服务器：
// - builtin_memory: 跨会话持久化记忆（键值存储）
// - builtin_github: GitHub API 集成（仓库、Issue、PR）
// - builtin_sqlite: SQLite 数据库查询与 Schema 检查
// - builtin_filesystem: 沙箱化文件访问（限制在项目目录内）
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::executor::{
    find_similar_files_deep, format_read_line, resolve_path, safe_truncate,
};
use crate::mcp::McpTool;
use crate::types::ToolExecutionResult;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

// =============================================================================
// 内置 MCP 服务器定义
// =============================================================================

/// 内置服务器元数据
pub const BUILTIN_SERVERS: &[(&str, &str)] = &[
    ("builtin_memory", "跨会话持久化记忆系统，支持存取键值知识"),
    ("builtin_github", "GitHub API 集成，可浏览仓库、Issue、PR 和搜索代码"),
    ("builtin_sqlite", "SQLite 数据库查询与 Schema 检查，支持只读查询"),
    ("builtin_filesystem", "沙箱化文件访问，限制在项目目录内"),
];

/// 获取所有内置 MCP 工具定义（用于注册到 ToolRegistry）
pub fn get_builtin_tools() -> Vec<(String, Vec<McpTool>)> {
    vec![
        ("builtin_memory".to_string(), get_memory_tools()),
        ("builtin_github".to_string(), get_github_tools()),
        ("builtin_sqlite".to_string(), get_sqlite_tools()),
        ("builtin_filesystem".to_string(), get_filesystem_tools()),
    ]
}

/// 执行内置 MCP 工具
pub async fn execute_builtin_tool(
    server_name: &str,
    tool_name: &str,
    args: &Value,
    context: &crate::types::ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match server_name {
        "builtin_memory" => execute_memory_tool(tool_name, args, context).await,
        "builtin_github" => execute_github_tool(tool_name, args, context).await,
        "builtin_sqlite" => execute_sqlite_tool(tool_name, args, context).await,
        "builtin_filesystem" => execute_filesystem_tool(tool_name, args, context).await,
        _ => Err(ToolError::ExecutionFailed {
            tool: crate::types::sanitize_tool_name(&format!("mcp__builtin__{}__{}", server_name, tool_name)),
            message: format!("未知的内置 MCP 服务器: '{}'", server_name),
        }),
    }
}

// =============================================================================
// Memory MCP - 跨会话持久化记忆
// =============================================================================
// 基于 JSON 文件的键值存储，保存在 ~/.cncoder/builtin-memory.json
// 支持 tags 标签分类和全文内容搜索
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MemoryEntry {
    key: String,
    value: String,
    tags: Vec<String>,
    created_at: u64,
    updated_at: u64,
}

struct MemoryStore {
    file_path: PathBuf,
    entries: HashMap<String, MemoryEntry>,
}

impl MemoryStore {
    fn load(file_path: &Path) -> Self {
        let entries = if file_path.exists() {
            std::fs::read_to_string(file_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<MemoryEntry>>(&s).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|e| (e.key.clone(), e))
                .collect()
        } else {
            HashMap::new()
        };
        Self {
            file_path: file_path.to_path_buf(),
            entries,
        }
    }

    fn save(&self) -> std::io::Result<()> {
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let entries: Vec<&MemoryEntry> = self.entries.values().collect();
        let json = serde_json::to_string_pretty(&entries)?;
        std::fs::write(&self.file_path, json)
    }

    fn remember(&mut self, key: &str, value: &str, tags: Vec<String>) -> ToolResult<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let entry = MemoryEntry {
            key: key.to_string(),
            value: value.to_string(),
            tags,
            created_at: self.entries.get(key).map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };
        self.entries.insert(key.to_string(), entry);
        self.save().map_err(|e| ToolError::ExecutionFailed {
            tool: "remember".to_string(),
            message: format!("保存记忆失败: {}", e),
        })?;
        Ok(format!("已记住 '{}'", key))
    }

    fn recall(&self, key: &str) -> Option<String> {
        self.entries.get(key).map(|e| {
            let tags = if e.tags.is_empty() {
                String::new()
            } else {
                format!("\n标签: {}", e.tags.join(", "))
            };
            format!("{}{}", e.value, tags)
        })
    }

    fn forget(&mut self, key: &str) -> ToolResult<String> {
        if self.entries.remove(key).is_some() {
            self.save().map_err(|e| ToolError::ExecutionFailed {
                tool: "forget".to_string(),
                message: format!("保存记忆失败: {}", e),
            })?;
            Ok(format!("已忘记 '{}'", key))
        } else {
            Err(ToolError::ExecutionFailed {
                tool: "forget".to_string(),
                message: format!("未找到键 '{}'", key),
            })
        }
    }

    fn list(&self) -> Vec<serde_json::Value> {
        let mut items: Vec<serde_json::Value> = self
            .entries
            .values()
            .map(|e| {
                serde_json::json!({
                    "key": e.key,
                    "summary": e.value.chars().take(100).collect::<String>(),
                    "tags": e.tags,
                    "updated_at": e.updated_at,
                })
            })
            .collect();
        items.sort_by(|a, b| {
            b["updated_at"]
                .as_u64()
                .cmp(&a["updated_at"].as_u64())
        });
        items
    }

    fn search(&self, query: &str) -> Vec<serde_json::Value> {
        let q = query.to_lowercase();
        let mut results: Vec<serde_json::Value> = self
            .entries
            .values()
            .filter(|e| {
                e.key.to_lowercase().contains(&q)
                    || e.value.to_lowercase().contains(&q)
                    || e.tags.iter().any(|t| t.to_lowercase().contains(&q))
            })
            .map(|e| {
                serde_json::json!({
                    "key": e.key,
                    "value": e.value,
                    "tags": e.tags,
                    "updated_at": e.updated_at,
                })
            })
            .collect();
        results.sort_by(|a, b| {
            b["updated_at"]
                .as_u64()
                .cmp(&a["updated_at"].as_u64())
        });
        results
    }
}

fn memory_store() -> &'static Mutex<MemoryStore> {
    use std::sync::OnceLock;
    static STORE: OnceLock<Mutex<MemoryStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        let path = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".cncoder")
            .join("builtin-memory.json");
        Mutex::new(MemoryStore::load(&path))
    })
}

fn get_memory_tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "remember".to_string(),
            description: "记住一条知识。将键值对存储到持久化记忆中，支持标签分类。后续可通过 recall 或 search_memories 检索。适合存储项目约定、架构决策、常用命令等。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "记忆键名（唯一标识，如 'project_conventions'）"},
                    "value": {"type": "string", "description": "记忆内容"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "标签列表（可选，用于分类检索）"}
                },
                "required": ["key", "value"]
            }),
        },
        McpTool {
            name: "recall".to_string(),
            description: "回忆一条知识。通过键名检索之前记住的内容。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "记忆键名"}
                },
                "required": ["key"]
            }),
        },
        McpTool {
            name: "forget".to_string(),
            description: "删除一条记忆。通过键名移除已存储的知识。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "要删除的记忆键名"}
                },
                "required": ["key"]
            }),
        },
        McpTool {
            name: "list_memories".to_string(),
            description: "列出所有记忆。返回所有存储的记忆键名、摘要和标签，按更新时间倒序排列。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        McpTool {
            name: "search_memories".to_string(),
            description: "搜索记忆。通过关键词搜索记忆的键名、内容和标签。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索关键词"}
                },
                "required": ["query"]
            }),
        },
    ]
}

async fn execute_memory_tool(
    tool_name: &str,
    args: &Value,
    _context: &crate::types::ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match tool_name {
        "remember" => {
            let key = args["key"]
                .as_str()
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: "remember".to_string(),
                    message: "缺少 'key' 参数".to_string(),
                })?;
            let value = args["value"]
                .as_str()
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: "remember".to_string(),
                    message: "缺少 'value' 参数".to_string(),
                })?;
            let tags: Vec<String> = args["tags"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let result = memory_store().lock().unwrap().remember(key, value, tags)?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_memory__remember",
                result,
            ))
        }
        "recall" => {
            let key = args["key"]
                .as_str()
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: "recall".to_string(),
                    message: "缺少 'key' 参数".to_string(),
                })?;
            match memory_store().lock().unwrap().recall(key) {
                Some(value) => Ok(ToolExecutionResult::success(
                    "mcp__builtin_memory__recall",
                    value,
                )),
                None => Err(ToolError::ExecutionFailed {
                    tool: "recall".to_string(),
                    message: format!("未找到记忆 '{}'", key),
                }),
            }
        }
        "forget" => {
            let key = args["key"]
                .as_str()
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: "forget".to_string(),
                    message: "缺少 'key' 参数".to_string(),
                })?;
            let result = memory_store().lock().unwrap().forget(key)?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_memory__forget",
                result,
            ))
        }
        "list_memories" => {
            let entries = memory_store().lock().unwrap().list();
            let json = serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_memory__list_memories",
                json,
            ))
        }
        "search_memories" => {
            let query = args["query"]
                .as_str()
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: "search_memories".to_string(),
                    message: "缺少 'query' 参数".to_string(),
                })?;
            let results = memory_store().lock().unwrap().search(query);
            let json = serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_memory__search_memories",
                json,
            ))
        }
        _ => Err(ToolError::ExecutionFailed {
            tool: format!("mcp__builtin_memory__{}", tool_name),
            message: format!("未知的记忆工具: '{}'", tool_name),
        }),
    }
}

// =============================================================================
// GitHub MCP - GitHub API 集成
// =============================================================================
// 使用 GitHub REST API v3，通过环境变量或配置读取 GITHUB_TOKEN
// 若未配置 token，仍可访问公共仓库（有速率限制）
// =============================================================================

fn get_github_token() -> Option<String> {
    // 优先从环境变量读取
    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        return Some(token);
    }
    if let Ok(token) = std::env::var("GH_TOKEN") {
        return Some(token);
    }
    None
}

fn github_api_url(path: &str) -> String {
    format!("https://api.github.com{}", path)
}

fn get_github_headers() -> reqwest::header::HeaderMap {
    use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(USER_AGENT, reqwest::header::HeaderValue::from_static("CnCoder/1.0"));
    headers.insert(ACCEPT, reqwest::header::HeaderValue::from_static("application/vnd.github.v3+json"));
    if let Some(token) = get_github_token() {
        if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token)) {
            headers.insert(AUTHORIZATION, val);
        }
    }
    headers
}

fn get_github_tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "list_repos".to_string(),
            description: "列出用户或组织的 GitHub 仓库。可指定 owner（用户名或组织名），不指定则列出当前用户仓库。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "owner": {"type": "string", "description": "用户名或组织名（可选，不指定则列出当前用户仓库）"},
                    "per_page": {"type": "integer", "description": "每页数量（默认 30，最大 100）"}
                },
                "additionalProperties": false
            }),
        },
        McpTool {
            name: "list_issues".to_string(),
            description: "列出仓库的 Issue。需要指定 owner 和 repo。支持按状态过滤。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "owner": {"type": "string", "description": "仓库所有者"},
                    "repo": {"type": "string", "description": "仓库名称"},
                    "state": {"type": "string", "enum": ["open", "closed", "all"], "description": "Issue 状态（默认 open）"},
                    "per_page": {"type": "integer", "description": "每页数量（默认 30）"}
                },
                "required": ["owner", "repo"]
            }),
        },
        McpTool {
            name: "get_issue".to_string(),
            description: "获取 Issue 或 PR 的详细信息。需要指定 owner、repo 和 issue_number。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "owner": {"type": "string", "description": "仓库所有者"},
                    "repo": {"type": "string", "description": "仓库名称"},
                    "issue_number": {"type": "integer", "description": "Issue 编号"}
                },
                "required": ["owner", "repo", "issue_number"]
            }),
        },
        McpTool {
            name: "search_code".to_string(),
            description: "在 GitHub 上搜索代码。需要指定搜索关键词，可选限定仓库范围。注意：搜索代码需要认证 token。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索关键词（支持 GitHub 搜索语法，如 'repo:user/repo keyword'）"},
                    "per_page": {"type": "integer", "description": "每页数量（默认 10，最大 100）"}
                },
                "required": ["query"]
            }),
        },
        McpTool {
            name: "list_pull_requests".to_string(),
            description: "列出仓库的 Pull Request。需要指定 owner 和 repo。支持按状态过滤。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "owner": {"type": "string", "description": "仓库所有者"},
                    "repo": {"type": "string", "description": "仓库名称"},
                    "state": {"type": "string", "enum": ["open", "closed", "all"], "description": "PR 状态（默认 open）"},
                    "per_page": {"type": "integer", "description": "每页数量（默认 30）"}
                },
                "required": ["owner", "repo"]
            }),
        },
        McpTool {
            name: "get_pull_request".to_string(),
            description: "获取 Pull Request 的详细信息。需要指定 owner、repo 和 pull_number。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "owner": {"type": "string", "description": "仓库所有者"},
                    "repo": {"type": "string", "description": "仓库名称"},
                    "pull_number": {"type": "integer", "description": "PR 编号"}
                },
                "required": ["owner", "repo", "pull_number"]
            }),
        },
        McpTool {
            name: "create_issue".to_string(),
            description: "在指定仓库中创建一个 Issue。需要指定 owner、repo、title。可选填 body 和 labels。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "owner": {"type": "string", "description": "仓库所有者"},
                    "repo": {"type": "string", "description": "仓库名称"},
                    "title": {"type": "string", "description": "Issue 标题"},
                    "body": {"type": "string", "description": "Issue 正文内容（可选）"},
                    "labels": {"type": "array", "items": {"type": "string"}, "description": "标签列表（可选）"}
                },
                "required": ["owner", "repo", "title"]
            }),
        },
    ]
}

async fn execute_github_api_get(path: &str) -> ToolResult<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("创建 HTTP 客户端失败: {}", e),
        })?;

    let response = client
        .get(github_api_url(path))
        .headers(get_github_headers())
        .send()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("GitHub API 请求失败: {}", e),
        })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("读取响应失败: {}", e),
        })?;

    if !status.is_success() {
        return Err(ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("GitHub API 返回错误 ({}): {}", status.as_u16(), body),
        });
    }

    Ok(body)
}

async fn execute_github_api_post(path: &str, body: &Value) -> ToolResult<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("创建 HTTP 客户端失败: {}", e),
        })?;

    let response = client
        .post(github_api_url(path))
        .headers(get_github_headers())
        .json(body)
        .send()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("GitHub API 请求失败: {}", e),
        })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("读取响应失败: {}", e),
        })?;

    if !status.is_success() {
        return Err(ToolError::ExecutionFailed {
            tool: "github_api".to_string(),
            message: format!("GitHub API 返回错误 ({}): {}", status.as_u16(), body),
        });
    }

    Ok(body)
}

async fn execute_github_tool(
    tool_name: &str,
    args: &Value,
    _context: &crate::types::ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match tool_name {
        "list_repos" => {
            let owner = args["owner"].as_str();
            let per_page = args["per_page"].as_u64().unwrap_or(30).min(100);
            let path = if let Some(owner) = owner {
                format!("/users/{}/repos?per_page={}&sort=updated", owner, per_page)
            } else {
                format!("/user/repos?per_page={}&sort=updated", per_page)
            };
            let body = execute_github_api_get(&path).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__list_repos",
                body,
            ))
        }
        "list_issues" => {
            let owner = args["owner"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "list_issues".to_string(),
                message: "缺少 'owner' 参数".to_string(),
            })?;
            let repo = args["repo"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "list_issues".to_string(),
                message: "缺少 'repo' 参数".to_string(),
            })?;
            let state = args["state"].as_str().unwrap_or("open");
            let per_page = args["per_page"].as_u64().unwrap_or(30).min(100);
            let path = format!("/repos/{}/{}/issues?state={}&per_page={}&sort=updated", owner, repo, state, per_page);
            let body = execute_github_api_get(&path).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__list_issues",
                body,
            ))
        }
        "get_issue" => {
            let owner = args["owner"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "get_issue".to_string(), message: "缺少 'owner' 参数".to_string(),
            })?;
            let repo = args["repo"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "get_issue".to_string(), message: "缺少 'repo' 参数".to_string(),
            })?;
            let issue_number = args["issue_number"].as_u64().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "get_issue".to_string(), message: "缺少 'issue_number' 参数".to_string(),
            })?;
            let path = format!("/repos/{}/{}/issues/{}", owner, repo, issue_number);
            let body = execute_github_api_get(&path).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__get_issue",
                body,
            ))
        }
        "search_code" => {
            let query = args["query"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "search_code".to_string(), message: "缺少 'query' 参数".to_string(),
            })?;
            let per_page = args["per_page"].as_u64().unwrap_or(10).min(100);
            let encoded = urlencoding::encode(query);
            let path = format!("/search/code?q={}&per_page={}", encoded, per_page);
            let body = execute_github_api_get(&path).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__search_code",
                body,
            ))
        }
        "list_pull_requests" => {
            let owner = args["owner"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "list_pull_requests".to_string(), message: "缺少 'owner' 参数".to_string(),
            })?;
            let repo = args["repo"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "list_pull_requests".to_string(), message: "缺少 'repo' 参数".to_string(),
            })?;
            let state = args["state"].as_str().unwrap_or("open");
            let per_page = args["per_page"].as_u64().unwrap_or(30).min(100);
            let path = format!("/repos/{}/{}/pulls?state={}&per_page={}&sort=updated", owner, repo, state, per_page);
            let body = execute_github_api_get(&path).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__list_pull_requests",
                body,
            ))
        }
        "get_pull_request" => {
            let owner = args["owner"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "get_pull_request".to_string(), message: "缺少 'owner' 参数".to_string(),
            })?;
            let repo = args["repo"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "get_pull_request".to_string(), message: "缺少 'repo' 参数".to_string(),
            })?;
            let pull_number = args["pull_number"].as_u64().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "get_pull_request".to_string(), message: "缺少 'pull_number' 参数".to_string(),
            })?;
            let path = format!("/repos/{}/{}/pulls/{}", owner, repo, pull_number);
            let body = execute_github_api_get(&path).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__get_pull_request",
                body,
            ))
        }
        "create_issue" => {
            let owner = args["owner"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "create_issue".to_string(), message: "缺少 'owner' 参数".to_string(),
            })?;
            let repo = args["repo"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "create_issue".to_string(), message: "缺少 'repo' 参数".to_string(),
            })?;
            let title = args["title"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "create_issue".to_string(), message: "缺少 'title' 参数".to_string(),
            })?;
            let mut payload = serde_json::json!({
                "title": title,
            });
            if let Some(body) = args["body"].as_str() {
                payload["body"] = serde_json::Value::String(body.to_string());
            }
            if let Some(labels) = args["labels"].as_array() {
                payload["labels"] = serde_json::Value::Array(labels.clone());
            }
            let path = format!("/repos/{}/{}/issues", owner, repo);
            let body = execute_github_api_post(&path, &payload).await?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_github__create_issue",
                body,
            ))
        }
        _ => Err(ToolError::ExecutionFailed {
            tool: format!("mcp__builtin_github__{}", tool_name),
            message: format!("未知的 GitHub 工具: '{}'", tool_name),
        }),
    }
}

// =============================================================================
// SQLite MCP - SQLite 数据库查询与 Schema 检查
// =============================================================================
// 只读查询，支持 SELECT 语句、列出表、描述 Schema
// =============================================================================

fn get_sqlite_tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "query".to_string(),
            description: "在 SQLite 数据库上执行只读 SELECT 查询。结果以 JSON 格式返回，每行一个对象。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "database_path": {"type": "string", "description": "SQLite 数据库文件路径（绝对路径）"},
                    "sql": {"type": "string", "description": "SQL 查询语句（仅支持 SELECT）"},
                    "params": {"type": "array", "items": {}, "description": "查询参数（可选，用于参数化查询）"}
                },
                "required": ["database_path", "sql"]
            }),
        },
        McpTool {
            name: "list_tables".to_string(),
            description: "列出 SQLite 数据库中的所有表名。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "database_path": {"type": "string", "description": "SQLite 数据库文件路径（绝对路径）"}
                },
                "required": ["database_path"]
            }),
        },
        McpTool {
            name: "describe_table".to_string(),
            description: "获取 SQLite 表的 Schema 信息（列名、类型、是否可为空、默认值等）。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "database_path": {"type": "string", "description": "SQLite 数据库文件路径（绝对路径）"},
                    "table_name": {"type": "string", "description": "表名"}
                },
                "required": ["database_path", "table_name"]
            }),
        },
        McpTool {
            name: "list_databases".to_string(),
            description: "扫描项目目录下的所有 SQLite 数据库文件（.db, .sqlite, .sqlite3）。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "directory": {"type": "string", "description": "扫描目录路径（默认项目根目录）"}
                },
                "additionalProperties": false
            }),
        },
    ]
}

async fn execute_sqlite_tool(
    tool_name: &str,
    args: &Value,
    _context: &crate::types::ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match tool_name {
        "query" => {
            let db_path = args["database_path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "sqlite_query".to_string(), message: "缺少 'database_path' 参数".to_string(),
            })?;
            let sql = args["sql"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "sqlite_query".to_string(), message: "缺少 'sql' 参数".to_string(),
            })?;

            let sql_trimmed = sql.trim().to_uppercase();
            if !sql_trimmed.starts_with("SELECT") && !sql_trimmed.starts_with("PRAGMA") {
                return Err(ToolError::ExecutionFailed {
                    tool: "sqlite_query".to_string(),
                    message: "仅支持 SELECT 和 PRAGMA 查询（只读）".to_string(),
                });
            }

            let db_path = PathBuf::from(db_path);
            if !db_path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "sqlite_query".to_string(),
                    message: format!("数据库文件不存在: {}", db_path.display()),
                });
            }

            let db_path_clone = db_path.clone();
            let sql_owned = sql.to_string();
            let params: Vec<serde_json::Value> = args["params"]
                .as_array()
                .cloned()
                .unwrap_or_default();

            let result = tokio::task::spawn_blocking(move || {
                let conn = rusqlite::Connection::open(&db_path_clone)
                    .map_err(|e| format!("打开数据库失败: {}", e))?;

                let mut stmt = conn.prepare(&sql_owned)
                    .map_err(|e| format!("SQL 解析失败: {}", e))?;

                let col_count = stmt.column_count();
                let col_names: Vec<String> = (0..col_count)
                    .map(|i| stmt.column_name(i).unwrap_or("?").to_string())
                    .collect();

                let rows: Vec<serde_json::Value> = if params.is_empty() {
                    stmt.query_map([], |row| {
                        let mut map = serde_json::Map::new();
                        for (i, name) in col_names.iter().enumerate() {
                            let val = match row.get::<_, rusqlite::types::Value>(i) {
                                Ok(rusqlite::types::Value::Null) => serde_json::Value::Null,
                                Ok(rusqlite::types::Value::Integer(n)) => serde_json::json!(n),
                                Ok(rusqlite::types::Value::Real(f)) => serde_json::json!(f),
                                Ok(rusqlite::types::Value::Text(s)) => serde_json::json!(s),
                                Ok(rusqlite::types::Value::Blob(b)) => serde_json::json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b)),
                                Err(_) => serde_json::Value::Null,
                            };
                            map.insert(name.clone(), val);
                        }
                        Ok(serde_json::Value::Object(map))
                    })
                    .map_err(|e| format!("查询执行失败: {}", e))?
                    .filter_map(|r| r.ok())
                    .collect()
                } else {
                    // 参数化查询
                    let rusqlite_params: Vec<Box<dyn rusqlite::types::ToSql>> = params.iter()
                        .map(|v| {
                            let b: Box<dyn rusqlite::types::ToSql> = match v {
                                serde_json::Value::String(s) => Box::new(s.clone()),
                                serde_json::Value::Number(n) => {
                                    if let Some(i) = n.as_i64() {
                                        Box::new(i)
                                    } else if let Some(f) = n.as_f64() {
                                        Box::new(f)
                                    } else {
                                        Box::new(n.to_string())
                                    }
                                }
                                serde_json::Value::Null => Box::new(rusqlite::types::Null),
                                serde_json::Value::Bool(b) => Box::new(*b),
                                _ => Box::new(v.to_string()),
                            };
                            b
                        })
                        .collect::<Vec<_>>();
                    let param_refs: Vec<&dyn rusqlite::types::ToSql> = rusqlite_params.iter()
                        .map(|b| b.as_ref())
                        .collect();

                    stmt.query_map(param_refs.as_slice(), |row| {
                        let mut map = serde_json::Map::new();
                        for (i, name) in col_names.iter().enumerate() {
                            let val = match row.get::<_, rusqlite::types::Value>(i) {
                                Ok(rusqlite::types::Value::Null) => serde_json::Value::Null,
                                Ok(rusqlite::types::Value::Integer(n)) => serde_json::json!(n),
                                Ok(rusqlite::types::Value::Real(f)) => serde_json::json!(f),
                                Ok(rusqlite::types::Value::Text(s)) => serde_json::json!(s),
                                Ok(rusqlite::types::Value::Blob(b)) => serde_json::json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b)),
                                Err(_) => serde_json::Value::Null,
                            };
                            map.insert(name.clone(), val);
                        }
                        Ok(serde_json::Value::Object(map))
                    })
                    .map_err(|e| format!("查询执行失败: {}", e))?
                    .filter_map(|r| r.ok())
                    .collect()
                };

                serde_json::to_string_pretty(&serde_json::json!({
                    "columns": col_names,
                    "rows": rows,
                    "row_count": rows.len(),
                }))
                .map_err(|e| format!("JSON 序列化失败: {}", e))
            })
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "sqlite_query".to_string(),
                message: format!("spawn_blocking 失败: {}", e),
            })?
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "sqlite_query".to_string(),
                message: e,
            })?;

            Ok(ToolExecutionResult::success("mcp__builtin_sqlite__query", result))
        }
        "list_tables" => {
            let db_path = args["database_path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "sqlite_list_tables".to_string(), message: "缺少 'database_path' 参数".to_string(),
            })?;
            let db_path = PathBuf::from(db_path);
            if !db_path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "sqlite_list_tables".to_string(),
                    message: format!("数据库文件不存在: {}", db_path.display()),
                });
            }

            let db_path_clone = db_path.clone();
            let result = tokio::task::spawn_blocking(move || {
                let conn = rusqlite::Connection::open(&db_path_clone)
                    .map_err(|e| format!("打开数据库失败: {}", e))?;
                let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                    .map_err(|e| format!("查询失败: {}", e))?;
                let tables: Vec<String> = stmt.query_map([], |row| row.get(0))
                    .map_err(|e| format!("执行失败: {}", e))?
                    .filter_map(|r| r.ok())
                    .collect();
                serde_json::to_string_pretty(&serde_json::json!({
                    "database": db_path_clone.to_string_lossy(),
                    "tables": tables,
                    "table_count": tables.len(),
                }))
                .map_err(|e| format!("JSON 序列化失败: {}", e))
            })
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "sqlite_list_tables".to_string(),
                message: format!("spawn_blocking 失败: {}", e),
            })?
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "sqlite_list_tables".to_string(),
                message: e,
            })?;

            Ok(ToolExecutionResult::success("mcp__builtin_sqlite__list_tables", result))
        }
        "describe_table" => {
            let db_path = args["database_path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "sqlite_describe_table".to_string(), message: "缺少 'database_path' 参数".to_string(),
            })?;
            let table_name = args["table_name"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "sqlite_describe_table".to_string(), message: "缺少 'table_name' 参数".to_string(),
            })?;

            let db_path = PathBuf::from(db_path);
            if !db_path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "sqlite_describe_table".to_string(),
                    message: format!("数据库文件不存在: {}", db_path.display()),
                });
            }

            let db_path_clone = db_path.clone();
            let table_name_owned = table_name.to_string();
            let result = tokio::task::spawn_blocking(move || {
                let conn = rusqlite::Connection::open(&db_path_clone)
                    .map_err(|e| format!("打开数据库失败: {}", e))?;
                let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", table_name_owned))
                    .map_err(|e| format!("PRAGMA 失败: {}", e))?;

                let columns: Vec<serde_json::Value> = stmt.query_map([], |row| {
                    Ok(serde_json::json!({
                        "cid": row.get::<_, i32>(0)?,
                        "name": row.get::<_, String>(1)?,
                        "type": row.get::<_, String>(2)?,
                        "notnull": row.get::<_, bool>(3)?,
                        "dflt_value": row.get::<_, Option<String>>(4)?,
                        "pk": row.get::<_, bool>(5)?,
                    }))
                })
                .map_err(|e| format!("PRAGMA 执行失败: {}", e))?
                .filter_map(|r| r.ok())
                .collect();

                serde_json::to_string_pretty(&serde_json::json!({
                    "table": table_name_owned,
                    "columns": columns,
                    "column_count": columns.len(),
                }))
                .map_err(|e| format!("JSON 序列化失败: {}", e))
            })
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "sqlite_describe_table".to_string(),
                message: format!("spawn_blocking 失败: {}", e),
            })?
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "sqlite_describe_table".to_string(),
                message: e,
            })?;

            Ok(ToolExecutionResult::success("mcp__builtin_sqlite__describe_table", result))
        }
        "list_databases" => {
            let dir = args["directory"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                });

            let mut databases = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() {
                        if let Some(ext) = path.extension() {
                            match ext.to_str().unwrap_or("") {
                                "db" | "sqlite" | "sqlite3" => {
                                    let size = std::fs::metadata(&path)
                                        .map(|m| m.len())
                                        .unwrap_or(0);
                                    databases.push(serde_json::json!({
                                        "path": path.to_string_lossy(),
                                        "size_bytes": size,
                                        "size_kb": size / 1024,
                                    }));
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }

            let result = serde_json::to_string_pretty(&serde_json::json!({
                "directory": dir.to_string_lossy(),
                "databases": databases,
                "count": databases.len(),
            }))
            .unwrap_or_else(|_| "{}".to_string());

            Ok(ToolExecutionResult::success("mcp__builtin_sqlite__list_databases", result))
        }
        _ => Err(ToolError::ExecutionFailed {
            tool: format!("mcp__builtin_sqlite__{}", tool_name),
            message: format!("未知的 SQLite 工具: '{}'", tool_name),
        }),
    }
}

// =============================================================================
// Filesystem MCP - 沙箱化文件访问
// =============================================================================
// 提供安全的文件读写操作，限制在项目目录范围内。
// 相当于内置的 Filesystem MCP Server，但无需外部配置。
// 设计借鉴 jcode 的 read/ls/find：二进制检测 + 多编码解码 + 行号 + 截断 +
// 相似文件建议 + 递归目录列表 + glob 忽略 + 元信息丰富。
// =============================================================================

/// MCP read_file 读取大文件时的字节预算（与 executor.read_file 一致）
const MCP_MAX_FILE_READ_SIZE: usize = 100 * 1024;

/// 列表目录默认上限
const MCP_LIST_DIR_DEFAULT_LIMIT: usize = 500;

/// 搜索文件默认上限
const MCP_SEARCH_DEFAULT_LIMIT: usize = 200;

/// 判断内容是否像二进制文件（与 executor.read_file 一致）
fn looks_like_binary(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(8192);
    bytes[..check_len].contains(&0x00)
}

/// 判断路径是否应被忽略（与 executor 内部规则一致）
fn should_skip_dir_name(name: &str) -> bool {
    matches!(
        name,
        "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".git"
            | ".svn"
            | ".hg"
            | ".idea"
            | ".vscode"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".next"
            | ".nuxt"
            | ".venv"
            | "env"
            | ".env"
            | "coverage"
            | ".coverage"
    )
}

/// 检查路径中是否含被忽略的目录组件
fn path_has_ignored_dir(path: &Path) -> bool {
    path.components().any(|c| {
        if let std::path::Component::Normal(os_str) = c {
            os_str.to_str().map(should_skip_dir_name).unwrap_or(false)
        } else {
            false
        }
    })
}

/// 文件大小格式化（人类可读）
fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;
    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.2} {}", size, UNITS[unit_idx])
    }
}

/// 时间戳格式化为 ISO 8601
fn format_timestamp(secs: u64) -> String {
    use std::time::{Duration, UNIX_EPOCH};
    let _datetime = UNIX_EPOCH + Duration::from_secs(secs);
    // 简化实现：仅输出秒级时间戳，避免引入 chrono 依赖
    format!("{} (epoch seconds)", secs)
}

fn get_filesystem_tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "read_file".to_string(),
            description: "读取文件内容，限制在项目目录内。自动检测二进制文件，支持多编码（UTF-8/GBK/Shift_JIS/Big5），默认带行号输出，超长行截断（>2000 字符），文件不存在时给出相似文件建议。可选 start_line/end_line（1-based）或 offset/limit 行范围参数。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径（绝对路径或相对于项目根目录）"},
                    "start_line": {"type": "integer", "minimum": 1, "description": "起始行号（1-based，与 end_line 配对使用，不可与 offset 同时使用）"},
                    "end_line": {"type": "integer", "minimum": 1, "description": "结束行号（1-based，包含；与 start_line 配对）"},
                    "offset": {"type": "integer", "minimum": 0, "description": "起始行号（0-based，与 limit 配对使用）"},
                    "limit": {"type": "integer", "minimum": 1, "description": "读取行数（与 offset 配对）"},
                    "max_bytes": {"type": "integer", "minimum": 1024, "description": "最大读取字节数（默认 100KB，超出时截断并提示）"}
                },
                "required": ["path"]
            }),
        },
        McpTool {
            name: "list_directory".to_string(),
            description: "列出目录内容。可选递归模式（自动跳过 node_modules/target/.git 等），支持隐藏文件开关和数量上限，返回每个条目的大小、修改时间和类型。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "目录路径（绝对路径或相对于项目根目录）"},
                    "recursive": {"type": "boolean", "description": "是否递归列出子目录（默认 false）"},
                    "include_hidden": {"type": "boolean", "description": "是否包含隐藏文件/目录（默认 false）"},
                    "limit": {"type": "integer", "minimum": 1, "description": "最大条目数（默认 500）"}
                },
                "required": ["path"]
            }),
        },
        McpTool {
            name: "search_files".to_string(),
            description: "按 glob 模式搜索文件。支持通配符如 '**/*.rs'、'src/**/*.ts'。自动跳过 node_modules/target/.git 等大型目录，避免结果污染。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "glob 搜索模式（如 '**/*.rs'、'src/**/*.ts'）"},
                    "root": {"type": "string", "description": "搜索根目录（默认项目根目录）"},
                    "limit": {"type": "integer", "minimum": 1, "description": "最大结果数（默认 200）"}
                },
                "required": ["pattern"]
            }),
        },
        McpTool {
            name: "get_file_info".to_string(),
            description: "获取文件元信息：大小（含人类可读格式）、修改时间、是否为符号链接、扩展名、文件类型分类（文本/二进制/可执行/压缩/图片/源码等）。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径（绝对路径或相对于项目根目录）"}
                },
                "required": ["path"]
            }),
        },
        McpTool {
            name: "read_file_lines".to_string(),
            description: "读取文件指定行范围（1-based，包含起止），带行号输出。适合查看大文件的特定部分，超长行自动截断到 2000 字符。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径"},
                    "start": {"type": "integer", "minimum": 1, "description": "起始行号（1-based）"},
                    "end": {"type": "integer", "minimum": 1, "description": "结束行号（包含）"}
                },
                "required": ["path", "start", "end"]
            }),
        },
    ]
}

/// 单层列出目录条目（内部辅助）
fn list_dir_entries(path: &Path, include_hidden: bool) -> ToolResult<Vec<serde_json::Value>> {
    let mut entries = Vec::new();
    let read_dir = std::fs::read_dir(path).map_err(|e| ToolError::ExecutionFailed {
        tool: "filesystem_list_directory".to_string(),
        message: format!("读取目录失败: {}", e),
    })?;
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        if should_skip_dir_name(&name) && !include_hidden {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        entries.push(serde_json::json!({
            "name": name,
            "is_dir": metadata.is_dir(),
            "is_file": metadata.is_file(),
            "is_symlink": metadata.file_type().is_symlink(),
            "size_bytes": metadata.len(),
            "size_human": format_size(metadata.len()),
            "modified_epoch": modified,
        }));
    }
    // 目录优先 + 名称升序
    entries.sort_by(|a, b| {
        let a_dir = a["is_dir"].as_bool().unwrap_or(false);
        let b_dir = b["is_dir"].as_bool().unwrap_or(false);
        if a_dir != b_dir {
            b_dir.cmp(&a_dir)
        } else {
            a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or(""))
        }
    });
    Ok(entries)
}

/// 递归列出目录（广度优先，跳过被忽略目录）
fn list_dir_recursive(
    root: &Path,
    include_hidden: bool,
    remaining: &mut usize,
    results: &mut Vec<serde_json::Value>,
) -> ToolResult<()> {
    if *remaining == 0 {
        return Ok(());
    }
    let entries = list_dir_entries(root, include_hidden)?;
    for entry in entries {
        if *remaining == 0 {
            break;
        }
        let name = entry["name"].as_str().unwrap_or("").to_string();
        let is_dir = entry["is_dir"].as_bool().unwrap_or(false);
        let full_path = root.join(&name);
        let mut annotated = entry.clone();
        annotated["path"] = serde_json::Value::String(full_path.display().to_string());
        if is_dir && !path_has_ignored_dir(&full_path) {
            // 先压入目录条目本身，再递归子项
            results.push(annotated);
            *remaining -= 1;
            list_dir_recursive(&full_path, include_hidden, remaining, results)?;
        } else {
            results.push(annotated);
            *remaining -= 1;
        }
    }
    Ok(())
}

async fn execute_filesystem_tool(
    tool_name: &str,
    args: &Value,
    context: &crate::types::ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match tool_name {
        "read_file" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_read_file".to_string(),
                message: "缺少 'path' 参数".to_string(),
            })?;

            // 解析路径：复用 executor 的安全路径解析（NUL 过滤、路径遍历防护、受保护文件检查）
            let path = resolve_path(path_str, context)?;

            // 读取字节（按 jcode 风格：先读字节、二进制检测、多编码解码）
            let raw_bytes = match tokio::fs::read(&path).await {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // 借鉴 jcode read：文件不存在时给出相似文件建议；
                    // 同目录无匹配时跨目录（有限深度）搜索，提升调用成功率
                    let suggestions = find_similar_files_deep(&path, &context.working_dir);
                    let msg = if suggestions.is_empty() {
                        format!("文件 '{}' 不存在", path.display())
                    } else {
                        format!(
                            "文件 '{}' 不存在。你是否想找:\n{}",
                            path.display(),
                            suggestions.join("\n")
                        )
                    };
                    return Err(ToolError::ExecutionFailed {
                        tool: "filesystem_read_file".to_string(),
                        message: msg,
                    });
                }
                Err(e) => {
                    return Err(ToolError::ExecutionFailed {
                        tool: "filesystem_read_file".to_string(),
                        message: format!("读取文件失败: {}", e),
                    });
                }
            };

            if looks_like_binary(&raw_bytes) {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_read_file".to_string(),
                    message: format!(
                        "文件 '{}' 是二进制文件（包含 null 字节），无法作为文本读取。\
                         如需元信息请使用 get_file_info",
                        path.display()
                    ),
                });
            }

            // 多编码解码（与 executor 保持一致：使用 crate::decode_output 兼容 UTF-8/GBK/Shift_JIS/Big5）
            let content = crate::decode_output(&raw_bytes);

            // 按预算截断（与 executor 行为一致）
            let max_bytes = args["max_bytes"]
                .as_u64()
                .map(|v| v as usize)
                .unwrap_or(MCP_MAX_FILE_READ_SIZE);
            let (content, was_truncated) = if max_bytes > 0 && content.len() > max_bytes {
                (safe_truncate(&content, max_bytes).to_string(), true)
            } else {
                (content, false)
            };

            // 行范围参数解析：start_line/end_line（1-based）与 offset/limit（0-based）互斥
            let start_line = args["start_line"].as_u64();
            let end_line = args["end_line"].as_u64();
            let offset = args["offset"].as_u64();
            let limit = args["limit"].as_u64();

            if start_line.is_some() && offset.is_some() {
                return Err(ToolError::InvalidArguments {
                    tool: "filesystem_read_file".to_string(),
                    message: "start_line（1-based）与 offset（0-based）不能同时使用".to_string(),
                });
            }

            let result_content = if start_line.is_some() || offset.is_some() || limit.is_some() {
                let lines: Vec<&str> = content.lines().collect();
                let (start_idx, count) = if let Some(sl) = start_line {
                    if sl == 0 {
                        return Err(ToolError::InvalidArguments {
                            tool: "filesystem_read_file".to_string(),
                            message: "start_line 必须 ≥ 1".to_string(),
                        });
                    }
                    let start = (sl - 1) as usize;
                    let end = end_line.map(|el| el as usize).unwrap_or(lines.len());
                    if let Some(el) = end_line {
                        if el == 0 {
                            return Err(ToolError::InvalidArguments {
                                tool: "filesystem_read_file".to_string(),
                                message: "end_line 必须 ≥ 1".to_string(),
                            });
                        }
                        if el < sl {
                            return Err(ToolError::InvalidArguments {
                                tool: "filesystem_read_file".to_string(),
                                message: format!("end_line ({}) 不能小于 start_line ({})", el, sl),
                            });
                        }
                    }
                    (start, end.saturating_sub(start))
                } else {
                    let start = offset.unwrap_or(0) as usize;
                    let count = limit.map(|l| l as usize).unwrap_or(lines.len().saturating_sub(start));
                    (start, count)
                };
                let end_idx = (start_idx + count).min(lines.len());
                let start = start_idx.min(lines.len());
                lines[start..end_idx]
                    .iter()
                    .enumerate()
                    .map(|(i, line)| {
                        format!("{:>6}\t{}", start + i + 1, format_read_line(line))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                // 默认带行号输出（与 executor.read_file 对齐）
                content
                    .lines()
                    .enumerate()
                    .map(|(i, line)| {
                        format!("{:>6}\t{}", i + 1, format_read_line(line))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };

            let line_count = content.lines().count();
            let mut final_content = if result_content.trim().is_empty() {
                "(空文件)".to_string()
            } else {
                result_content
            };

            if was_truncated {
                final_content.push_str(&format!(
                    "\n\n[文件过大，已截断到 ~{} 字节（共 {} 行）。使用 offset/limit 或 max_bytes 调整读取范围]",
                    max_bytes, line_count
                ));
            }
            if line_count > 1000 {
                final_content.push_str(&format!(
                    "\n\n[提示] 文件共 {} 行，建议使用 read_file_lines 分段读取。",
                    line_count
                ));
            }

            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__read_file",
                final_content,
            ))
        }
        "list_directory" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_list_directory".to_string(),
                message: "缺少 'path' 参数".to_string(),
            })?;
            let path = resolve_path(path_str, context)?;
            if !path.is_dir() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_list_directory".to_string(),
                    message: format!("目录不存在: {}", path.display()),
                });
            }

            let recursive = args["recursive"].as_bool().unwrap_or(false);
            let include_hidden = args["include_hidden"].as_bool().unwrap_or(false);
            let limit = args["limit"].as_u64().map(|v| v as usize).unwrap_or(MCP_LIST_DIR_DEFAULT_LIMIT);

            let mut entries: Vec<serde_json::Value> = Vec::new();
            if recursive {
                // 强制 include_hidden 时不跳过被忽略目录；否则跳过
                let mut remaining = limit;
                if include_hidden {
                    // 简易递归（不过滤）：同步阻塞读取但目录树一般不大
                    fn walk(
                        dir: &Path,
                        include_hidden: bool,
                        remaining: &mut usize,
                        results: &mut Vec<serde_json::Value>,
                    ) -> std::io::Result<()> {
                        if *remaining == 0 {
                            return Ok(());
                        }
                        for entry in std::fs::read_dir(dir)?.flatten() {
                            if *remaining == 0 {
                                break;
                            }
                            let name = entry.file_name().to_string_lossy().to_string();
                            if !include_hidden && name.starts_with('.') {
                                continue;
                            }
                            let metadata = entry.metadata().ok();
                            let full_path = entry.path();
                            let mut item = serde_json::json!({
                                "name": name,
                                "path": full_path.display().to_string(),
                                "is_dir": metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                                "is_file": metadata.as_ref().map(|m| m.is_file()).unwrap_or(false),
                                "is_symlink": metadata.as_ref().map(|m| m.file_type().is_symlink()).unwrap_or(false),
                                "size_bytes": metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                                "size_human": format_size(metadata.as_ref().map(|m| m.len()).unwrap_or(0)),
                            });
                            let is_dir = metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                            results.push(item.clone());
                            *remaining -= 1;
                            if is_dir {
                                let _ = walk(&full_path, include_hidden, remaining, results);
                            }
                            let _ = &mut item; // 抑制未使用警告
                        }
                        Ok(())
                    }
                    walk(&path, true, &mut remaining, &mut entries).map_err(|e| ToolError::ExecutionFailed {
                        tool: "filesystem_list_directory".to_string(),
                        message: format!("递归目录失败: {}", e),
                    })?;
                } else {
                    list_dir_recursive(&path, false, &mut remaining, &mut entries)?;
                }
            } else {
                entries = list_dir_entries(&path, include_hidden)?;
                if entries.len() > limit {
                    entries.truncate(limit);
                }
                // 单层模式下补上 path 字段便于前端展示
                for entry in &mut entries {
                    entry["path"] = serde_json::Value::String(
                        path.join(entry["name"].as_str().unwrap_or("")).display().to_string()
                    );
                }
            }

            let total_files = entries.iter().filter(|e| e["is_file"].as_bool().unwrap_or(false)).count();
            let total_dirs = entries.iter().filter(|e| e["is_dir"].as_bool().unwrap_or(false)).count();

            let result = serde_json::to_string_pretty(&serde_json::json!({
                "path": path.display().to_string(),
                "recursive": recursive,
                "include_hidden": include_hidden,
                "entries": entries,
                "entry_count": entries.len(),
                "file_count": total_files,
                "dir_count": total_dirs,
                "truncated": entries.len() >= limit,
            })).unwrap_or_else(|_| "{}".to_string());

            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__list_directory",
                result,
            ))
        }
        "search_files" => {
            let pattern = args["pattern"].as_str().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_search_files".to_string(),
                message: "缺少 'pattern' 参数".to_string(),
            })?;
            let root = args["root"]
                .as_str()
                .map(|r| resolve_path(r, context))
                .transpose()?
                .unwrap_or_else(|| PathBuf::from(&context.working_dir));

            if !root.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_search_files".to_string(),
                    message: format!("搜索根目录不存在: {}", root.display()),
                });
            }

            let limit = args["limit"].as_u64().map(|v| v as usize).unwrap_or(MCP_SEARCH_DEFAULT_LIMIT);
            let glob_pattern = if root.is_absolute() {
                root.join(pattern)
            } else {
                PathBuf::from(pattern)
            };

            let mut results: Vec<serde_json::Value> = Vec::new();
            let mut skipped_dirs: usize = 0;
            if let Ok(entries) = glob::glob(glob_pattern.to_string_lossy().as_ref()) {
                for entry in entries.flatten() {
                    // 跳过包含被忽略目录的路径
                    if path_has_ignored_dir(&entry) {
                        skipped_dirs += 1;
                        continue;
                    }
                    if results.len() >= limit {
                        break;
                    }
                    let metadata = tokio::fs::metadata(&entry).await.ok();
                    let modified = metadata.as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs());
                    results.push(serde_json::json!({
                        "path": entry.display().to_string(),
                        "is_dir": metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                        "size_bytes": metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                        "size_human": format_size(metadata.as_ref().map(|m| m.len()).unwrap_or(0)),
                        "modified_epoch": modified,
                    }));
                }
            }
            results.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));

            let output = serde_json::to_string_pretty(&serde_json::json!({
                "pattern": pattern,
                "root": root.display().to_string(),
                "results": results,
                "result_count": results.len(),
                "truncated": results.len() >= limit,
                "skipped_ignored": skipped_dirs,
            })).unwrap_or_else(|_| "{}".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__search_files",
                output,
            ))
        }
        "get_file_info" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_get_file_info".to_string(),
                message: "缺少 'path' 参数".to_string(),
            })?;
            let path = resolve_path(path_str, context)?;
            if !path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_get_file_info".to_string(),
                    message: format!("路径不存在: {}", path.display()),
                });
            }
            let metadata = tokio::fs::metadata(&path).await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "filesystem_get_file_info".to_string(),
                    message: format!("获取文件信息失败: {}", e),
                })?;

            // 文件类型分类（借鉴 jcode 风格）
            let file_type_category = if metadata.is_dir() {
                "directory"
            } else if metadata.is_symlink() {
                "symlink"
            } else {
                let ext = path.extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                match ext.as_str() {
                    "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "java" | "go" | "c" | "cpp" | "h" | "hpp"
                    | "cs" | "rb" | "php" | "swift" | "kt" | "sh" | "ps1" | "bat" => "source_code",
                    "md" | "markdown" | "txt" | "log" | "json" | "yaml" | "yml" | "toml" | "xml" | "html" | "css" => "text",
                    "png" | "jpg" | "jpeg" | "gif" | "bmp" | "svg" | "webp" | "ico" => "image",
                    "exe" | "msi" | "dll" | "so" | "dylib" => "executable",
                    "zip" | "tar" | "gz" | "bz2" | "7z" | "rar" | "xz" => "archive",
                    "pdf" => "document",
                    _ => "other",
                }
            };

            let modified = metadata.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            let created = metadata.created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            let accessed = metadata.accessed()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());

            // 借用前 8KB 检测是否二进制
            let is_binary_hint = if metadata.is_file() {
                std::fs::read(&path).ok()
                    .map(|b| looks_like_binary(&b))
                    .unwrap_or(false)
            } else {
                false
            };

            let info = serde_json::json!({
                "path": path.display().to_string(),
                "name": path.file_name().map(|n| n.to_string_lossy().to_string()),
                "extension": path.extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()),
                "is_file": metadata.is_file(),
                "is_dir": metadata.is_dir(),
                "is_symlink": metadata.is_symlink(),
                "file_type_category": file_type_category,
                "is_binary_hint": is_binary_hint,
                "size_bytes": metadata.len(),
                "size_human": format_size(metadata.len()),
                "created_epoch": created,
                "modified_epoch": modified,
                "accessed_epoch": accessed,
                "modified_human": modified.map(format_timestamp),
            });
            let output = serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__get_file_info",
                output,
            ))
        }
        "read_file_lines" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_read_file_lines".to_string(),
                message: "缺少 'path' 参数".to_string(),
            })?;
            let start = args["start"].as_u64().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_read_file_lines".to_string(),
                message: "缺少 'start' 参数".to_string(),
            })?;
            let end = args["end"].as_u64().ok_or_else(|| ToolError::InvalidArguments {
                tool: "filesystem_read_file_lines".to_string(),
                message: "缺少 'end' 参数".to_string(),
            })?;
            if start == 0 || end == 0 {
                return Err(ToolError::InvalidArguments {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: "start 和 end 必须 ≥ 1（1-based）".to_string(),
                });
            }
            if end < start {
                return Err(ToolError::InvalidArguments {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!("end ({}) 不能小于 start ({})", end, start),
                });
            }
            let path = resolve_path(path_str, context)?;
            if !path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!("文件不存在: {}", path.display()),
                });
            }
            let raw_bytes = tokio::fs::read(&path).await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!("读取文件失败: {}", e),
                })?;
            if looks_like_binary(&raw_bytes) {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!(
                        "文件 '{}' 是二进制文件，无法作为文本按行读取",
                        path.display()
                    ),
                });
            }
            let content = crate::decode_output(&raw_bytes);
            let lines: Vec<&str> = content.lines().collect();
            let start_idx = (start - 1) as usize;
            let end_idx = (end as usize).min(lines.len());
            if start_idx >= lines.len() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!(
                        "起始行 {} 超出文件总行数 {}",
                        start,
                        lines.len()
                    ),
                });
            }
            let selected: Vec<String> = lines[start_idx..end_idx]
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    format!("{:>6}\t{}", start_idx + i + 1, format_read_line(line))
                })
                .collect();
            let result = format!(
                "文件: {}\n行 {}-{} (共 {} 行):\n\n{}",
                path.display(),
                start,
                end_idx,
                lines.len(),
                selected.join("\n")
            );
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__read_file_lines",
                result,
            ))
        }
        _ => Err(ToolError::ExecutionFailed {
            tool: format!("mcp__builtin_filesystem__{}", tool_name),
            message: format!("未知的文件系统工具: '{}'", tool_name),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个测试使用唯一临时目录，避免并行测试互相干扰
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mcp_fs_{}_{}_{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn make_context(dir: &Path) -> crate::types::ToolContext {
        crate::types::ToolContext {
            working_dir: dir.to_string_lossy().to_string(),
            current_tool_name: std::sync::Arc::new(std::sync::RwLock::new(None)),
            runtime_overrides: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashSet::new())),
            protected_files: vec![],
            max_file_read_size: 100 * 1024,
            ..Default::default()
        }
    }

    #[test]
    fn test_looks_like_binary() {
        assert!(looks_like_binary(&[0x00, 0x01, 0x02]));
        assert!(!looks_like_binary(b"hello world"));
        // 空字节数组不 panic
        assert!(!looks_like_binary(&[]));
    }

    #[test]
    fn test_format_size() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.00 KB");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(1048576), "1.00 MB");
    }

    #[test]
    fn test_should_skip_dir_name() {
        assert!(should_skip_dir_name("node_modules"));
        assert!(should_skip_dir_name("target"));
        assert!(should_skip_dir_name(".git"));
        assert!(!should_skip_dir_name("src"));
        assert!(!should_skip_dir_name("crates"));
    }

    #[test]
    fn test_path_has_ignored_dir() {
        assert!(path_has_ignored_dir(Path::new("a/b/node_modules/c")));
        assert!(path_has_ignored_dir(Path::new("target/debug")));
        assert!(!path_has_ignored_dir(Path::new("src/main.rs")));
    }

    #[tokio::test]
    async fn test_read_file_not_found_suggests_similar() {
        let dir = temp_dir("test_read_file_not_found_suggests_similar");
        // 创建相似文件
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        std::fs::write(dir.join("README.md"), "# test").unwrap();

        let ctx = make_context(&dir);
        // 请求不存在的文件，但存在相似名
        let args = serde_json::json!({ "path": "config.toml" });
        let result = execute_filesystem_tool("read_file", &args, &ctx).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = format!("{:?}", err);
        assert!(msg.contains("不存在"), "错误信息应包含'不存在': {}", msg);
        assert!(msg.contains("config.json"), "应给出相似文件建议: {}", msg);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_read_file_with_line_range() {
        let dir = temp_dir("test_read_file_with_line_range");
        let content = "line1\nline2\nline3\nline4\nline5\n";
        std::fs::write(dir.join("test.txt"), content).unwrap();

        let ctx = make_context(&dir);
        // start_line/end_line（1-based）
        let args = serde_json::json!({ "path": "test.txt", "start_line": 2, "end_line": 4 });
        let result = execute_filesystem_tool("read_file", &args, &ctx).await.unwrap();
        assert!(result.content.as_deref().unwrap_or("").contains("line2"));
        assert!(result.content.as_deref().unwrap_or("").contains("line3"));
        assert!(result.content.as_deref().unwrap_or("").contains("line4"));
        assert!(!result.content.as_deref().unwrap_or("").contains("line5"));
        // 带行号
        assert!(result.content.as_deref().unwrap_or("").contains("     2\tline2"));

        // offset/limit（0-based）
        let args2 = serde_json::json!({ "path": "test.txt", "offset": 0, "limit": 2 });
        let result2 = execute_filesystem_tool("read_file", &args2, &ctx).await.unwrap();
        assert!(result2.content.as_deref().unwrap_or("").contains("line1"));
        assert!(result2.content.as_deref().unwrap_or("").contains("line2"));
        assert!(!result2.content.as_deref().unwrap_or("").contains("line3"));

        // 互斥校验
        let args3 = serde_json::json!({ "path": "test.txt", "start_line": 1, "offset": 0 });
        let result3 = execute_filesystem_tool("read_file", &args3, &ctx).await;
        assert!(result3.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_read_file_binary_detection() {
        let dir = temp_dir("test_read_file_binary_detection");
        std::fs::write(dir.join("bin.dat"), [0x00, 0x01, 0x02, 0x03]).unwrap();

        let ctx = make_context(&dir);
        let args = serde_json::json!({ "path": "bin.dat" });
        let result = execute_filesystem_tool("read_file", &args, &ctx).await;
        assert!(result.is_err());
        let msg = format!("{:?}", result.unwrap_err());
        assert!(msg.contains("二进制"), "应提示二进制文件: {}", msg);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_list_directory_basic() {
        let dir = temp_dir("test_list_directory_basic");
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/b.txt"), "b").unwrap();

        let ctx = make_context(&dir);
        let args = serde_json::json!({ "path": "." });
        let result = execute_filesystem_tool("list_directory", &args, &ctx).await.unwrap();
        assert!(result.content.as_deref().unwrap_or("").contains("a.txt"));
        assert!(result.content.as_deref().unwrap_or("").contains("sub"));
        assert!(result.content.as_deref().unwrap_or("").contains("file_count"));

        // 递归模式
        let args2 = serde_json::json!({ "path": ".", "recursive": true });
        let result2 = execute_filesystem_tool("list_directory", &args2, &ctx).await.unwrap();
        assert!(result2.content.as_deref().unwrap_or("").contains("b.txt"), "递归应包含子目录文件");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_list_directory_skips_ignored() {
        let dir = temp_dir("test_list_directory_skips_ignored");
        std::fs::write(dir.join("keep.txt"), "keep").unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::write(dir.join("node_modules/dep.js"), "x").unwrap();

        let ctx = make_context(&dir);
        let args = serde_json::json!({ "path": "." });
        let result = execute_filesystem_tool("list_directory", &args, &ctx).await.unwrap();
        assert!(result.content.as_deref().unwrap_or("").contains("keep.txt"));
        assert!(!result.content.as_deref().unwrap_or("").contains("node_modules"), "默认应跳过 node_modules");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_search_files_glob() {
        let dir = temp_dir("test_search_files_glob");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn f() {}").unwrap();
        std::fs::write(dir.join("README.md"), "# hi").unwrap();

        let ctx = make_context(&dir);
        let args = serde_json::json!({ "pattern": "src/*.rs" });
        let result = execute_filesystem_tool("search_files", &args, &ctx).await.unwrap();
        assert!(result.content.as_deref().unwrap_or("").contains("main.rs"));
        assert!(result.content.as_deref().unwrap_or("").contains("lib.rs"));
        assert!(!result.content.as_deref().unwrap_or("").contains("README.md"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_get_file_info() {
        let dir = temp_dir("test_get_file_info");
        std::fs::write(dir.join("main.rs"), "fn main() {}").unwrap();

        let ctx = make_context(&dir);
        let args = serde_json::json!({ "path": "main.rs" });
        let result = execute_filesystem_tool("get_file_info", &args, &ctx).await.unwrap();
        assert!(result.content.as_deref().unwrap_or("").contains("source_code"), "应分类为源码: {:?}", result.content);
        assert!(result.content.as_deref().unwrap_or("").contains("size_bytes"));
        assert!(result.content.as_deref().unwrap_or("").contains("main.rs"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_read_file_lines() {
        let dir = temp_dir("test_read_file_lines");
        let content = (1..=10).map(|i| format!("line{}", i)).collect::<Vec<_>>().join("\n");
        std::fs::write(dir.join("big.txt"), content).unwrap();

        let ctx = make_context(&dir);
        let args = serde_json::json!({ "path": "big.txt", "start": 3, "end": 5 });
        let result = execute_filesystem_tool("read_file_lines", &args, &ctx).await.unwrap();
        assert!(result.content.as_deref().unwrap_or("").contains("line3"));
        assert!(result.content.as_deref().unwrap_or("").contains("line5"));
        assert!(!result.content.as_deref().unwrap_or("").contains("line6"));

        // 越界校验
        let args2 = serde_json::json!({ "path": "big.txt", "start": 0, "end": 5 });
        let result2 = execute_filesystem_tool("read_file_lines", &args2, &ctx).await;
        assert!(result2.is_err(), "start=0 应报错");

        // end < start 校验
        let args3 = serde_json::json!({ "path": "big.txt", "start": 5, "end": 3 });
        let result3 = execute_filesystem_tool("read_file_lines", &args3, &ctx).await;
        assert!(result3.is_err(), "end<start 应报错");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_path_traversal_blocked() {
        let dir = temp_dir("test_path_traversal_blocked");
        std::fs::write(dir.join("secret.txt"), "secret").unwrap();

        let ctx = make_context(&dir);
        // 尝试路径穿越读取工作目录外的文件
        let args = serde_json::json!({ "path": "../secret.txt" });
        let result = execute_filesystem_tool("read_file", &args, &ctx).await;
        assert!(result.is_err(), "路径穿越应被拒绝");

        let _ = std::fs::remove_dir_all(&dir);
    }
}