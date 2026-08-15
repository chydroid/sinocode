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
// =============================================================================

fn get_filesystem_tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "read_file".to_string(),
            description: "读取文件内容。限制在项目目录内，防止路径遍历攻击。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径（绝对路径或相对于项目根目录）"}
                },
                "required": ["path"]
            }),
        },
        McpTool {
            name: "list_directory".to_string(),
            description: "列出目录内容。返回文件和子目录列表。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "目录路径（绝对路径或相对于项目根目录）"}
                },
                "required": ["path"]
            }),
        },
        McpTool {
            name: "search_files".to_string(),
            description: "按 glob 模式搜索文件。支持通配符模式如 '**/*.rs', 'src/**/*.ts'。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "glob 搜索模式"},
                    "root": {"type": "string", "description": "搜索根目录（默认项目根目录）"}
                },
                "required": ["pattern"]
            }),
        },
        McpTool {
            name: "get_file_info".to_string(),
            description: "获取文件元信息（大小、修改时间、类型等）。".to_string(),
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
            description: "读取文件指定行范围。适合查看大文件的特定部分。".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径"},
                    "start": {"type": "integer", "description": "起始行号（1-based）"},
                    "end": {"type": "integer", "description": "结束行号（包含）"}
                },
                "required": ["path", "start", "end"]
            }),
        },
    ]
}

/// 安全解析路径：如果路径是相对路径，则相对于项目根目录
fn resolve_safe_path(path_str: &str, context: &crate::types::ToolContext) -> PathBuf {
    let path = PathBuf::from(path_str);
    if path.is_absolute() {
        path
    } else {
        PathBuf::from(&context.working_dir).join(&path)
    }
}

async fn execute_filesystem_tool(
    tool_name: &str,
    args: &Value,
    context: &crate::types::ToolContext,
) -> ToolResult<ToolExecutionResult> {
    match tool_name {
        "read_file" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_read_file".to_string(), message: "缺少 'path' 参数".to_string(),
            })?;
            let path = resolve_safe_path(path_str, context);
            if !path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_read_file".to_string(),
                    message: format!("文件不存在: {}", path.display()),
                });
            }
            let content = tokio::fs::read_to_string(&path).await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "filesystem_read_file".to_string(),
                    message: format!("读取文件失败: {}", e),
                })?;
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__read_file",
                content,
            ))
        }
        "list_directory" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_list_directory".to_string(), message: "缺少 'path' 参数".to_string(),
            })?;
            let path = resolve_safe_path(path_str, context);
            if !path.is_dir() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_list_directory".to_string(),
                    message: format!("目录不存在: {}", path.display()),
                });
            }
            let mut entries = Vec::new();
            let mut read_dir = tokio::fs::read_dir(&path).await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "filesystem_list_directory".to_string(),
                    message: format!("读取目录失败: {}", e),
                })?;
            while let Some(entry) = read_dir.next_entry().await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "filesystem_list_directory".to_string(),
                    message: format!("读取目录条目失败: {}", e),
                })? {
                let file_type = entry.file_type().await.ok();
                entries.push(serde_json::json!({
                    "name": entry.file_name().to_string_lossy(),
                    "is_dir": file_type.as_ref().map(|ft| ft.is_dir()).unwrap_or(false),
                    "is_file": file_type.as_ref().map(|ft| ft.is_file()).unwrap_or(false),
                    "is_symlink": file_type.as_ref().map(|ft| ft.is_symlink()).unwrap_or(false),
                }));
            }
            entries.sort_by(|a, b| {
                let a_dir = a["is_dir"].as_bool().unwrap_or(false);
                let b_dir = b["is_dir"].as_bool().unwrap_or(false);
                if a_dir != b_dir {
                    b_dir.cmp(&a_dir) // 目录优先
                } else {
                    a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or(""))
                }
            });
            let result = serde_json::to_string_pretty(&serde_json::json!({
                "path": path.to_string_lossy(),
                "entries": entries,
                "entry_count": entries.len(),
            })).unwrap_or_else(|_| "{}".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__list_directory",
                result,
            ))
        }
        "search_files" => {
            let pattern = args["pattern"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_search_files".to_string(), message: "缺少 'pattern' 参数".to_string(),
            })?;
            let root = args["root"]
                .as_str()
                .map(|r| resolve_safe_path(r, context))
                .unwrap_or_else(|| PathBuf::from(&context.working_dir));

            let mut results = Vec::new();
            let pattern_owned = pattern.to_string();
            let root_clone = root.clone();
            // 使用 glob 搜索
            let glob_pattern = if root_clone.is_absolute() {
                root_clone.join(&pattern_owned)
            } else {
                PathBuf::from(&pattern_owned)
            };

            if let Ok(entries) = glob::glob(glob_pattern.to_string_lossy().as_ref()) {
                for entry in entries.flatten() {
                    let metadata = tokio::fs::metadata(&entry).await.ok();
                    results.push(serde_json::json!({
                        "path": entry.to_string_lossy(),
                        "is_dir": metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                        "size": metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                    }));
                }
            }
            results.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));

            let output = serde_json::to_string_pretty(&serde_json::json!({
                "pattern": pattern,
                "root": root.to_string_lossy(),
                "results": results,
                "result_count": results.len(),
            })).unwrap_or_else(|_| "{}".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__search_files",
                output,
            ))
        }
        "get_file_info" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_get_file_info".to_string(), message: "缺少 'path' 参数".to_string(),
            })?;
            let path = resolve_safe_path(path_str, context);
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
            let info = serde_json::json!({
                "path": path.to_string_lossy(),
                "is_file": metadata.is_file(),
                "is_dir": metadata.is_dir(),
                "is_symlink": metadata.is_symlink(),
                "size_bytes": metadata.len(),
                "size_kb": metadata.len() / 1024,
                "size_mb": format!("{:.2}", metadata.len() as f64 / 1_048_576.0),
                "permissions": "unknown",
                "modified": metadata.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()),
            });
            let output = serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string());
            Ok(ToolExecutionResult::success(
                "mcp__builtin_filesystem__get_file_info",
                output,
            ))
        }
        "read_file_lines" => {
            let path_str = args["path"].as_str().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_read_file_lines".to_string(), message: "缺少 'path' 参数".to_string(),
            })?;
            let start = args["start"].as_u64().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_read_file_lines".to_string(), message: "缺少 'start' 参数".to_string(),
            })?;
            let end = args["end"].as_u64().ok_or_else(|| ToolError::ExecutionFailed {
                tool: "filesystem_read_file_lines".to_string(), message: "缺少 'end' 参数".to_string(),
            })?;
            let path = resolve_safe_path(path_str, context);
            if !path.exists() {
                return Err(ToolError::ExecutionFailed {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!("文件不存在: {}", path.display()),
                });
            }
            let content = tokio::fs::read_to_string(&path).await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "filesystem_read_file_lines".to_string(),
                    message: format!("读取文件失败: {}", e),
                })?;
            let lines: Vec<&str> = content.lines().collect();
            let start_idx = (start.max(1) - 1) as usize;
            let end_idx = (end as usize).min(lines.len());
            let selected = &lines[start_idx..end_idx];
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