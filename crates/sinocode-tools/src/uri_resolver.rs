// =============================================================================
// SinoCode Tools - URI 虚拟文件系统解析器
// =============================================================================
// 将 GitHub PR、Issue、子 Agent 输出、Skill 内容、规则等统一为文件路径语义，
// 让 read 工具能像读取本地文件一样读取这些资源。
//
// 支持的 URI scheme:
// - skill://<name>          读取 Skill 完整内容
// - rule://<name>           读取规则内容
// - agent://<id>/<path>     从子 Agent 输出中按 JSON path 提取字段
// - pr://<number>           读取 GitHub PR（通过 gh CLI）
// - issue://<number>        读取 GitHub Issue（通过 gh CLI）
// =============================================================================

use crate::error::ToolError;
use crate::types::{ToolContext, ToolExecutionResult};
use std::collections::HashMap;
use std::sync::OnceLock;
use tokio::sync::RwLock;
use tracing::debug;

/// 子 Agent 结果的全局注册表
///
/// 子 Agent 完成后将结构化结果存入此注册表，
// read 工具通过 `agent://<id>/<path>` URI 读取。
type AgentRegistry = RwLock<HashMap<String, serde_json::Value>>;

static AGENT_REGISTRY: OnceLock<AgentRegistry> = OnceLock::new();

/// R17-DEEP-004: 注册表最大容量上限
/// 子代理结果通常在被读取后即不再需要，但生产代码中从不调用 unregister。
/// 设置上限防止长期运行的服务因累积子代理结果而导致内存无限增长。
/// 超过上限时清空旧条目（子代理结果为短生命周期数据，旧结果极少被再次读取）。
const MAX_AGENT_REGISTRY_SIZE: usize = 200;

fn agent_registry() -> &'static AgentRegistry {
    AGENT_REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 注册子 Agent 的结果（供 agent:// URI 读取）
pub fn register_agent_result(agent_id: &str, result: serde_json::Value) {
    let mut map = agent_registry().blocking_write();
    // R17-DEEP-004: 容量保护，防止无界增长
    if map.len() >= MAX_AGENT_REGISTRY_SIZE {
        tracing::warn!(
            "agent_registry 已达上限 ({}), 清空旧条目",
            MAX_AGENT_REGISTRY_SIZE
        );
        map.clear();
    }
    map.insert(agent_id.to_string(), result);
    debug!("已注册 agent 结果: {}", agent_id);
}

/// 异步注册子 Agent 的结果
pub async fn register_agent_result_async(agent_id: &str, result: serde_json::Value) {
    let mut map = agent_registry().write().await;
    // R17-DEEP-004: 容量保护，防止无界增长
    if map.len() >= MAX_AGENT_REGISTRY_SIZE {
        tracing::warn!(
            "agent_registry 已达上限 ({}), 清空旧条目",
            MAX_AGENT_REGISTRY_SIZE
        );
        map.clear();
    }
    map.insert(agent_id.to_string(), result);
    debug!("已注册 agent 结果: {}", agent_id);
}

/// 移除已注册的子 Agent 结果
pub fn unregister_agent_result(agent_id: &str) {
    let mut map = agent_registry().blocking_write();
    map.remove(agent_id);
}

/// 异步移除已注册的子 Agent 结果
pub async fn unregister_agent_result_async(agent_id: &str) {
    let mut map = agent_registry().write().await;
    map.remove(agent_id);
}

/// 清空所有已注册的子 Agent 结果
pub fn clear_agent_results() {
    let mut map = agent_registry().blocking_write();
    map.clear();
}

/// 异步清空所有已注册的子 Agent 结果
pub async fn clear_agent_results_async() {
    let mut map = agent_registry().write().await;
    map.clear();
}

/// URI scheme 类型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UriScheme {
    Skill,
    Rule,
    Agent,
    Pr,
    Issue,
}

impl UriScheme {
    /// 从字符串解析 scheme
    fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "skill" => Some(Self::Skill),
            "rule" => Some(Self::Rule),
            "agent" => Some(Self::Agent),
            "pr" => Some(Self::Pr),
            "issue" => Some(Self::Issue),
            _ => None,
        }
    }
}

/// 解析 URI 字符串
///
/// 返回 (scheme, remainder) 或 None（如果不是合法的 URI）。
/// URI 格式: `<scheme>://<remainder>`
fn parse_uri(path: &str) -> Option<(UriScheme, String)> {
    let sep = path.find("://")?;
    let scheme_str = &path[..sep];
    let scheme = UriScheme::from_str(scheme_str)?;
    let remainder = path[sep + 3..].to_string();
    if remainder.is_empty() {
        return None;
    }
    Some((scheme, remainder))
}

/// 判断路径是否为支持的 URI scheme
pub fn is_uri_path(path: &str) -> bool {
    parse_uri(path).is_some()
}

/// 尝试解析 URI 并返回结果
///
/// 如果路径不是 URI scheme，返回 `None`（调用方应回退到普通文件读取）。
/// 如果是 URI scheme 但解析失败，返回 `Some(Err(...))`。
/// 如果解析成功，返回 `Some(Ok(...))`。
pub async fn try_resolve_uri(
    path: &str,
    context: &ToolContext,
) -> Option<Result<ToolExecutionResult, ToolError>> {
    let (scheme, remainder) = parse_uri(path)?;

    let result = match scheme {
        UriScheme::Skill => resolve_skill(&remainder, context).await,
        UriScheme::Rule => resolve_rule(&remainder, context).await,
        UriScheme::Agent => resolve_agent(&remainder).await,
        UriScheme::Pr => resolve_pr(&remainder, context).await,
        UriScheme::Issue => resolve_issue(&remainder, context).await,
    };

    Some(result)
}

/// 解析 skill://<name>
async fn resolve_skill(
    name: &str,
    context: &ToolContext,
) -> Result<ToolExecutionResult, ToolError> {
    let loader = context
        .skill_loader
        .as_ref()
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: "skill:// URI 需要 skill_loader 支持，但当前未配置".to_string(),
        })?;

    let content = loader
        .load_skill_content(name)
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!("加载 Skill '{}' 失败: {}", name, e),
        })?;

    let mut output = format!("# Skill: {}\n\n## 正文\n{}\n", content.name, content.body);

    if !content.supporting_files.is_empty() {
        output.push_str("\n## 支持文件\n");
        for f in &content.supporting_files {
            output.push_str(&format!("- {}\n", f));
        }
    }

    if !content.scripts.is_empty() {
        output.push_str("\n## 脚本\n");
        for s in &content.scripts {
            output.push_str(&format!("- {}\n", s));
        }
    }

    let mut result = ToolExecutionResult::success("read_file", output);
    result
        .metadata
        .insert("uri_scheme".to_string(), "skill".to_string());
    result
        .metadata
        .insert("skill_name".to_string(), name.to_string());
    // 供宿主做插件按需 MCP 懒连接（技能路径 → 插件包）
    if let Some(path) = content.file_path {
        result.metadata.insert("skill_path".to_string(), path);
    }
    Ok(result)
}

/// 解析 rule://<name>
async fn resolve_rule(name: &str, context: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
    // 安全校验：拒绝路径穿越字符
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.starts_with('.')
    {
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!("无效的规则名称: {}", name),
        });
    }
    // 规则文件搜索路径: working_dir/.sinocode/rules/<name>.md
    // 或 working_dir/.claude/rules/<name>.md
    let working_dir = std::path::Path::new(&context.working_dir);
    let candidates = [
        working_dir
            .join(".sinocode")
            .join("rules")
            .join(format!("{}.md", name)),
        working_dir
            .join(".claude")
            .join("rules")
            .join(format!("{}.md", name)),
    ];

    for path in &candidates {
        if path.exists() {
            // 与主 read_file 路径一致：规则文件可能是 GBK/Shift_JIS/Big5 编码，
            // 直接 read_to_string 会因非 UTF-8 报「stream did not contain valid UTF-8」，
            // 导致 rule:// 读不到中文规则（2026-11-21 实测）。
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|e| ToolError::ExecutionFailed {
                    tool: "read_file".to_string(),
                    message: format!("读取规则文件失败: {}", e),
                })?;
            let content = crate::decode_output(&bytes);
            let mut result = ToolExecutionResult::success("read_file", content);
            result
                .metadata
                .insert("uri_scheme".to_string(), "rule".to_string());
            result
                .metadata
                .insert("rule_name".to_string(), name.to_string());
            return Ok(result);
        }
    }

    Err(ToolError::ExecutionFailed {
        tool: "read_file".to_string(),
        message: format!(
            "规则 '{}' 未找到（已搜索 .sinocode/rules/ 和 .claude/rules/）",
            name
        ),
    })
}

/// 解析 agent://<id>/<json_path>
///
/// `<json_path>` 为可选的 JSON 路径，用 `.` 分隔。
/// 例如 `agent://abc123/findings.0.path` 从结果中提取 `findings[0].path`。
async fn resolve_agent(uri_rest: &str) -> Result<ToolExecutionResult, ToolError> {
    let (agent_id, json_path) = match uri_rest.find('/') {
        Some(pos) => (
            uri_rest[..pos].to_string(),
            Some(uri_rest[pos + 1..].to_string()),
        ),
        None => (uri_rest.to_string(), None),
    };

    let map = agent_registry().read().await;
    let value = map
        .get(&agent_id)
        .cloned()
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!(
                "agent:// URI 引用的 agent '{}' 未找到（可能尚未完成或已清除）",
                agent_id
            ),
        })?;

    let result_value = if let Some(ref path) = json_path {
        extract_json_path(&value, path)?
    } else {
        value.clone()
    };

    let content =
        serde_json::to_string_pretty(&result_value).unwrap_or_else(|_| result_value.to_string());
    let mut result = ToolExecutionResult::success("read_file", content);
    result
        .metadata
        .insert("uri_scheme".to_string(), "agent".to_string());
    result.metadata.insert("agent_id".to_string(), agent_id);
    Ok(result)
}

/// 从 JSON 值中按点分路径提取字段
///
/// 支持 `findings.0.path` → `value["findings"][0]["path"]`
fn extract_json_path(
    value: &serde_json::Value,
    path: &str,
) -> Result<serde_json::Value, ToolError> {
    let mut current = value;
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        current = if let Ok(idx) = segment.parse::<usize>() {
            current.get(idx).ok_or_else(|| ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!("JSON path '{}' 在索引 '{}' 处越界", path, segment),
            })?
        } else {
            current
                .get(segment)
                .ok_or_else(|| ToolError::ExecutionFailed {
                    tool: "read_file".to_string(),
                    message: format!("JSON path '{}' 在字段 '{}' 处不存在", path, segment),
                })?
        };
    }
    Ok(current.clone())
}

/// 解析 pr://<number> 或 pr://<owner/repo/number>
async fn resolve_pr(spec: &str, context: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
    resolve_gh_resource("pr", "pr", spec, context).await
}

/// 解析 issue://<number>
async fn resolve_issue(
    spec: &str,
    context: &ToolContext,
) -> Result<ToolExecutionResult, ToolError> {
    resolve_gh_resource("issue", "issue", spec, context).await
}

/// 通过 gh CLI 读取 GitHub 资源
///
/// `spec` 可以是 `<number>` 或 `<owner/repo/number>`。
async fn resolve_gh_resource(
    scheme_name: &str,
    gh_subcommand: &str,
    spec: &str,
    context: &ToolContext,
) -> Result<ToolExecutionResult, ToolError> {
    // 解析 spec: <number> 或 <owner/repo/number>
    let (repo_flag, number) = if let Some(idx) = spec.rfind('/') {
        let maybe_number = &spec[idx + 1..];
        let maybe_repo = &spec[..idx];
        if maybe_number.parse::<u64>().is_ok() && maybe_repo.contains('/') {
            (Some(maybe_repo.to_string()), maybe_number.to_string())
        } else {
            (None, spec.to_string())
        }
    } else {
        (None, spec.to_string())
    };

    // 验证 number 为合法数字
    if number.parse::<u64>().is_err() {
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!("{}:// URI 的资源编号无效: {}", scheme_name, spec),
        });
    }

    // 构建 gh 命令
    let mut cmd = tokio::process::Command::new("gh");
    cmd.arg(gh_subcommand)
        .arg("view")
        .arg(&number)
        .arg("--json");
    // R12-F10: 补齐 CREATE_NO_WINDOW，避免 gh 调用时闪窗
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x08000000);
    }
    match gh_subcommand {
        "pr" => {
            cmd.arg("number,title,body,state,author,createdAt,updatedAt,labels,additions,deletions,changedFiles,headRefName,baseRefName");
        }
        "issue" => {
            cmd.arg("number,title,body,state,author,createdAt,updatedAt,labels,assignees");
        }
        _ => {}
    }

    if let Some(repo) = &repo_flag {
        cmd.arg("--repo").arg(repo);
    }

    cmd.current_dir(&context.working_dir);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    // R10-F12: 设置 stdin 为 null 避免 gh 未认证时等待交互输入导致永久阻塞
    cmd.stdin(std::process::Stdio::null());

    // R10-F12: 添加 30s 超时，防止网络异常或 gh 卡住导致 Agent 循环挂死
    let output = match tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await
    {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return Err(ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: format!("执行 gh CLI 失败（是否已安装 gh？）: {}", e),
            });
        }
        Err(_) => {
            return Err(ToolError::ExecutionFailed {
                tool: "read_file".to_string(),
                message: "执行 gh CLI 超时（30s），可能是网络异常或 gh 未认证".to_string(),
            });
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ToolError::ExecutionFailed {
            tool: "read_file".to_string(),
            message: format!(
                "gh {} view {} 失败: {}",
                gh_subcommand,
                number,
                stderr.trim()
            ),
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);

    // 尝试美化 JSON 输出
    let content = if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&stdout) {
        format_github_resource(scheme_name, &json_val)
    } else {
        stdout.to_string()
    };

    let mut result = ToolExecutionResult::success("read_file", content);
    result
        .metadata
        .insert("uri_scheme".to_string(), scheme_name.to_string());
    result
        .metadata
        .insert("resource_number".to_string(), number);
    if let Some(repo) = repo_flag {
        result.metadata.insert("repo".to_string(), repo);
    }
    Ok(result)
}

/// 将 GitHub 资源 JSON 格式化为可读的 Markdown
fn format_github_resource(kind: &str, value: &serde_json::Value) -> String {
    let title = value["title"].as_str().unwrap_or("(无标题)");
    let state = value["state"].as_str().unwrap_or("unknown");
    let number = value["number"].as_u64().unwrap_or(0);
    let author = value["author"]["login"].as_str().unwrap_or("unknown");
    let body = value["body"].as_str().unwrap_or("(无描述)");

    let mut output = format!(
        "# {} #{}: {}\n\n**状态**: {}\n**作者**: {}\n\n---\n\n{}\n",
        kind.to_uppercase(),
        number,
        title,
        state,
        author,
        body
    );

    if kind == "pr" {
        if let Some(additions) = value["additions"].as_u64() {
            output.push_str(&format!(
                "\n**变更**: +{} / -{} ({} 文件)\n",
                additions,
                value["deletions"].as_u64().unwrap_or(0),
                value["changedFiles"].as_u64().unwrap_or(0),
            ));
        }
        if let Some(head) = value["headRefName"].as_str() {
            output.push_str(&format!(
                "**分支**: {} → {}\n",
                head,
                value["baseRefName"].as_str().unwrap_or("?")
            ));
        }
    }

    if let Some(labels) = value["labels"].as_array() {
        if !labels.is_empty() {
            let label_names: Vec<&str> = labels.iter().filter_map(|l| l["name"].as_str()).collect();
            output.push_str(&format!("\n**标签**: {}\n", label_names.join(", ")));
        }
    }

    output
}

/// 列出所有已注册的 agent 结果 ID（用于诊断）
pub fn list_registered_agents() -> Vec<String> {
    let map = agent_registry().blocking_read();
    map.keys().cloned().collect()
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_uri_skill() {
        let (scheme, remainder) = parse_uri("skill://my-skill").unwrap();
        assert_eq!(scheme, UriScheme::Skill);
        assert_eq!(remainder, "my-skill");
    }

    #[test]
    fn test_parse_uri_pr() {
        let (scheme, remainder) = parse_uri("pr://1428").unwrap();
        assert_eq!(scheme, UriScheme::Pr);
        assert_eq!(remainder, "1428");
    }

    #[test]
    fn test_parse_uri_agent_with_path() {
        let (scheme, remainder) = parse_uri("agent://abc123/findings.0.path").unwrap();
        assert_eq!(scheme, UriScheme::Agent);
        assert_eq!(remainder, "abc123/findings.0.path");
    }

    #[test]
    fn test_parse_uri_pr_with_repo() {
        let (scheme, remainder) = parse_uri("pr://owner/repo/1428").unwrap();
        assert_eq!(scheme, UriScheme::Pr);
        assert_eq!(remainder, "owner/repo/1428");
    }

    #[test]
    fn test_parse_uri_not_uri() {
        assert!(parse_uri("src/main.rs").is_none());
        assert!(parse_uri("./README.md").is_none());
        assert!(parse_uri("/absolute/path").is_none());
    }

    #[test]
    fn test_parse_uri_unknown_scheme() {
        assert!(parse_uri("unknown://foo").is_none());
        assert!(parse_uri("http://example.com").is_none());
        assert!(parse_uri("file:///tmp/x").is_none());
    }

    #[test]
    fn test_parse_uri_empty_remainder() {
        assert!(parse_uri("skill://").is_none());
    }

    #[test]
    fn test_is_uri_path() {
        assert!(is_uri_path("skill://my-skill"));
        assert!(is_uri_path("pr://123"));
        assert!(is_uri_path("issue://42"));
        assert!(!is_uri_path("src/main.rs"));
        assert!(!is_uri_path("skill://"));
    }

    #[test]
    fn test_extract_json_path_simple() {
        let value = serde_json::json!({"name": "test", "count": 42});
        let result = extract_json_path(&value, "name").unwrap();
        assert_eq!(result, serde_json::json!("test"));
    }

    #[test]
    fn test_extract_json_path_nested() {
        let value = serde_json::json!({
            "findings": [
                {"path": "/src/a.rs", "severity": "high"},
                {"path": "/src/b.rs", "severity": "low"}
            ]
        });
        let result = extract_json_path(&value, "findings.0.path").unwrap();
        assert_eq!(result, serde_json::json!("/src/a.rs"));

        let result2 = extract_json_path(&value, "findings.1.severity").unwrap();
        assert_eq!(result2, serde_json::json!("low"));
    }

    #[test]
    fn test_extract_json_path_not_found() {
        let value = serde_json::json!({"a": 1});
        assert!(extract_json_path(&value, "nonexistent").is_err());
    }

    #[test]
    fn test_extract_json_path_index_out_of_bounds() {
        let value = serde_json::json!([1, 2, 3]);
        assert!(extract_json_path(&value, "5").is_err());
    }

    #[tokio::test]
    async fn test_agent_registry_register_and_read() {
        let id = format!("test-agent-read-{}", uuid::Uuid::new_v4());
        register_agent_result_async(&id, serde_json::json!({"status": "ok"})).await;

        let result = resolve_agent(&id).await.unwrap();
        assert!(result.success);
        assert!(result.content.as_ref().unwrap().contains("ok"));
        assert_eq!(result.metadata.get("uri_scheme").unwrap(), "agent");

        unregister_agent_result_async(&id).await;
    }

    #[tokio::test]
    async fn test_agent_registry_not_found() {
        let result = resolve_agent("nonexistent-agent-xyz").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_agent_uri_with_json_path() {
        let id = format!("test-agent-path-{}", uuid::Uuid::new_v4());
        let data = serde_json::json!({
            "findings": [{"path": "/src/x.rs"}]
        });
        register_agent_result_async(&id, data).await;

        let uri = format!("{}/findings.0.path", id);
        let result = resolve_agent(&uri).await.unwrap();
        assert!(result.success);
        assert_eq!(result.content.as_ref().unwrap(), "\"/src/x.rs\"");

        unregister_agent_result_async(&id).await;
    }

    #[test]
    fn test_format_github_resource_pr() {
        let value = serde_json::json!({
            "title": "Fix bug",
            "state": "OPEN",
            "number": 1428,
            "author": {"login": "alice"},
            "body": "This fixes the crash",
            "additions": 10,
            "deletions": 5,
            "changedFiles": 2,
            "headRefName": "fix-branch",
            "baseRefName": "main",
            "labels": [{"name": "bug"}, {"name": "urgent"}]
        });
        let output = format_github_resource("pr", &value);
        assert!(output.contains("PR #1428"));
        assert!(output.contains("Fix bug"));
        assert!(output.contains("alice"));
        assert!(output.contains("fix-branch"));
        assert!(output.contains("bug, urgent"));
    }

    #[test]
    fn test_format_github_resource_issue() {
        let value = serde_json::json!({
            "title": "Feature request",
            "state": "OPEN",
            "number": 42,
            "author": {"login": "bob"},
            "body": "Please add X",
            "labels": []
        });
        let output = format_github_resource("issue", &value);
        assert!(output.contains("ISSUE #42"));
        assert!(output.contains("Feature request"));
        assert!(output.contains("bob"));
    }
}
