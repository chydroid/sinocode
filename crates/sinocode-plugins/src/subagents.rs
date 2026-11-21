// =============================================================================
// SinoCode Plugins - Subagents / Custom Agents 系统
// =============================================================================
// 支持从 Markdown 文件加载自定义 Agent 配置。
//
// 对标 `.claude/agents/*.md` 和 agents 配置。
//
// 文件格式：
// ```markdown
// ---
// name: code-reviewer
// description: 代码审查专家，关注代码质量与最佳实践
// tools: Read, Grep, Glob, Bash
// model: claude-sonnet-4-20250514
// ---
// 你是一位资深的代码审查专家。你的职责是：
// 1. 检查代码质量
// 2. 发现潜在 bug
// 3. 提出改进建议
// ```
//
// 文件名（去掉 .md）即为 Agent 名称。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// Subagent 类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubagentType {
    Explore,
    Plan,
    GeneralPurpose,
    Review,
    Test,
    Translate,
    Custom(String),
}

/// Subagent 配置（程序内部使用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentConfig {
    pub name: String,
    pub subagent_type: SubagentType,
    pub description: String,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub model: Option<String>,
    pub max_iterations: Option<usize>,
}

/// 自定义 Agent 配置（从 Markdown 文件加载）
///
/// 对标 `.claude/agents/*.md`。
/// 文件名（去掉 .md）即为 Agent 名称。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomAgent {
    /// Agent 名称（唯一标识）
    pub name: String,
    /// Agent 描述（用于展示和路由选择）
    pub description: String,
    /// 允许使用的工具列表（可选，逗号分隔）
    /// 如果为空，表示允许所有工具
    pub allowed_tools: Option<Vec<String>>,
    /// 指定使用的模型（可选）
    pub model: Option<String>,
    /// 系统提示词（Markdown 正文）
    pub system_prompt: String,
    /// 命令文件路径
    pub source: PathBuf,
}

impl CustomAgent {
    /// 从 Markdown 文件加载自定义 Agent
    ///
    /// 文件名（去掉 .md）即为 Agent 名称。
    /// 文件可包含 YAML frontmatter（--- 分隔）和正文内容（系统提示词）。
    pub fn from_file(path: &Path) -> Result<Self, String> {
        // Agent 文件是用户手写的 Markdown；中文 Windows 编辑器可能存成 GBK，
        // 不能把「非 UTF-8」当成「读失败」而丢掉整个子代理。
        let bytes = std::fs::read(path)
            .map_err(|e| format!("读取 Agent 文件失败 {}: {}", path.display(), e))?;
        let content = sinocode_tools::decode_output(&bytes);

        let name = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let (frontmatter, body) = parse_agent_frontmatter(&content);

        let mut agent = CustomAgent {
            name,
            description: String::new(),
            allowed_tools: None,
            model: None,
            system_prompt: body.trim().to_string(),
            source: path.to_path_buf(),
        };

        // 解析 frontmatter
        if let Some(fm) = frontmatter {
            for line in fm.lines() {
                let line = line.trim();
                if let Some(val) = line.strip_prefix("name:") {
                    // frontmatter 中的 name 可覆盖文件名
                    let n = val.trim().trim_matches('"').to_string();
                    if !n.is_empty() {
                        agent.name = n;
                    }
                } else if let Some(val) = line.strip_prefix("description:") {
                    agent.description = val.trim().trim_matches('"').to_string();
                } else if let Some(val) = line.strip_prefix("tools:") {
                    let tools: Vec<String> = val
                        .trim()
                        .trim_matches('"')
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !tools.is_empty() {
                        agent.allowed_tools = Some(tools);
                    }
                } else if let Some(val) = line.strip_prefix("model:") {
                    agent.model = Some(val.trim().trim_matches('"').to_string());
                }
            }
        }

        // 如果没有描述，使用 system_prompt 的第一行
        if agent.description.is_empty() {
            agent.description = agent
                .system_prompt
                .lines()
                .next()
                .unwrap_or("自定义 Agent")
                .chars()
                .take(80)
                .collect();
        }

        Ok(agent)
    }

    /// 渲染系统提示词，支持 $ARGUMENTS 占位符
    pub fn render_prompt(&self, args: &str) -> String {
        self.system_prompt.replace("$ARGUMENTS", args)
    }
}

/// 解析 YAML frontmatter
///
/// 返回 (frontmatter, body)。如果没有 frontmatter，返回 (None, 原始内容)。
fn parse_agent_frontmatter(content: &str) -> (Option<&str>, &str) {
    if !content.starts_with("---\n") && !content.starts_with("---\r\n") {
        return (None, content);
    }
    let rest = &content[3..];
    let rest = rest.trim_start_matches(['\r', '\n']);
    if let Some(end) = rest.find("\n---") {
        let frontmatter = &rest[..end];
        let body_start = end + 4;
        let body = &rest[body_start..];
        let body = body.trim_start_matches(['\r', '\n']);
        (Some(frontmatter), body)
    } else {
        (None, content)
    }
}

/// 从目录加载所有自定义 Agent
pub fn load_agents_from_dir(dir: &Path) -> Vec<CustomAgent> {
    let mut agents = Vec::new();

    if !dir.is_dir() {
        return agents;
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                match CustomAgent::from_file(&path) {
                    Ok(agent) => {
                        debug!("加载自定义 Agent: {} from {}", agent.name, path.display());
                        agents.push(agent);
                    }
                    Err(e) => {
                        warn!("加载 Agent 文件失败 {}: {}", path.display(), e);
                    }
                }
            }
        }
    }

    agents
}

/// 加载所有自定义 Agent（项目级 + 用户级）
///
/// 搜索顺序（后者覆盖前者）：
/// 1. `~/.sinocode/agents/*.md`（用户级）
/// 2. `~/.claude/agents/*.md`（用户级，Claude Code 兼容）
/// 3. `.sinocode/agents/*.md`（项目级）
/// 4. `.claude/agents/*.md`（项目级，Claude Code 兼容）
pub fn load_all_custom_agents(project_root: &Path) -> Vec<CustomAgent> {
    let mut agents = Vec::new();
    let mut seen_names = std::collections::HashSet::new();

    let mut search_paths = Vec::new();

    // 用户级
    if let Some(home) = dirs::home_dir() {
        search_paths.push(home.join(".sinocode").join("agents"));
        search_paths.push(home.join(".claude").join("agents"));
    }

    // 项目级
    search_paths.push(project_root.join(".sinocode").join("agents"));
    search_paths.push(project_root.join(".claude").join("agents"));

    for dir in &search_paths {
        let dir_agents = load_agents_from_dir(dir);
        for agent in dir_agents {
            if seen_names.insert(agent.name.clone()) {
                agents.push(agent);
            } else {
                // 覆盖同名 Agent
                if let Some(existing) = agents.iter_mut().find(|a| a.name == agent.name) {
                    *existing = agent;
                }
            }
        }
    }

    if !agents.is_empty() {
        info!("加载了 {} 个自定义 Agent", agents.len());
    }

    agents
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_parse_agent_frontmatter_with_fm() {
        let content = "---\nname: reviewer\ndescription: Code reviewer\nmodel: gpt-4\n---\nYou are a code reviewer.";
        let (fm, body) = parse_agent_frontmatter(content);
        assert!(fm.is_some());
        assert!(fm.unwrap().contains("description: Code reviewer"));
        assert!(body.contains("You are a code reviewer."));
    }

    #[test]
    fn test_parse_agent_frontmatter_without_fm() {
        let content = "Just a system prompt without frontmatter";
        let (fm, body) = parse_agent_frontmatter(content);
        assert!(fm.is_none());
        assert_eq!(body, content);
    }

    #[test]
    fn test_custom_agent_from_file() {
        let tmp = std::env::temp_dir().join("sinocode_test_agent");
        let _ = std::fs::create_dir_all(&tmp);

        let agent_file = tmp.join("reviewer.md");
        let mut file = std::fs::File::create(&agent_file).unwrap();
        write!(
            file,
            "---\nname: reviewer\ndescription: 代码审查专家\ntools: Read, Grep, Glob\nmodel: claude-sonnet-4-20250514\n---\n你是一位资深的代码审查专家。\n请审查 $ARGUMENTS 的代码质量。"
        )
        .unwrap();

        let agent = CustomAgent::from_file(&agent_file).unwrap();
        assert_eq!(agent.name, "reviewer");
        assert_eq!(agent.description, "代码审查专家");
        assert_eq!(
            agent.allowed_tools,
            Some(vec![
                "Read".to_string(),
                "Grep".to_string(),
                "Glob".to_string()
            ])
        );
        assert_eq!(agent.model, Some("claude-sonnet-4-20250514".to_string()));
        assert!(agent.system_prompt.contains("你是一位资深的代码审查专家"));

        // 测试渲染
        let rendered = agent.render_prompt("src/main.rs");
        assert!(rendered.contains("请审查 src/main.rs 的代码质量"));

        let _ = std::fs::remove_file(&agent_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_custom_agent_no_frontmatter() {
        let tmp = std::env::temp_dir().join("sinocode_test_agent2");
        let _ = std::fs::create_dir_all(&tmp);

        let agent_file = tmp.join("simple.md");
        let mut file = std::fs::File::create(&agent_file).unwrap();
        write!(file, "You are a helpful assistant.").unwrap();

        let agent = CustomAgent::from_file(&agent_file).unwrap();
        assert_eq!(agent.name, "simple");
        assert_eq!(agent.system_prompt, "You are a helpful assistant.");
        assert!(agent.description.contains("helpful assistant"));
        assert!(agent.allowed_tools.is_none());
        assert!(agent.model.is_none());

        let _ = std::fs::remove_file(&agent_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_agents_from_dir() {
        let tmp = std::env::temp_dir().join("sinocode_test_agents_dir");
        let agents_dir = tmp.join(".sinocode").join("agents");
        let _ = std::fs::create_dir_all(&agents_dir);

        let mut f1 = std::fs::File::create(agents_dir.join("agent1.md")).unwrap();
        write!(f1, "---\ndescription: Agent 1\n---\nSystem prompt 1").unwrap();

        let mut f2 = std::fs::File::create(agents_dir.join("agent2.md")).unwrap();
        write!(
            f2,
            "---\ndescription: Agent 2\ntools: Bash\n---\nSystem prompt 2"
        )
        .unwrap();

        let agents = load_agents_from_dir(&agents_dir);
        assert_eq!(agents.len(), 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// GBK 编码的子代理 Markdown 不能因为「非 UTF-8」而整个丢失。
    #[test]
    fn test_custom_agent_from_file_decodes_gbk() {
        let tmp = std::env::temp_dir().join("sinocode_test_agent_gbk");
        let _ = std::fs::create_dir_all(&tmp);
        let agent_file = tmp.join("gbk-reviewer.md");

        // GBK 字节：正文「你是一位资深的代码审查专家」
        let mut bytes: Vec<u8> = b"---\nname: gbk-reviewer\ndescription: gbk agent\n---\n".to_vec();
        bytes.extend_from_slice(&[
            0xC4, 0xE3, 0xCA, 0xC7, 0xD2, 0xBB, 0xCE, 0xBB, 0xD7, 0xCA, 0xC9, 0xEE, 0xB5, 0xC4,
            0xB4, 0xFA, 0xC2, 0xEB, 0xC9, 0xF3, 0xB2, 0xE9, 0xD7, 0xA8, 0xBC, 0xD2,
        ]);
        std::fs::write(&agent_file, &bytes).unwrap();

        let agent = CustomAgent::from_file(&agent_file).expect("GBK agent 应能加载");
        assert_eq!(agent.name, "gbk-reviewer");
        assert!(agent.system_prompt.contains("代码审查专家"));

        let _ = std::fs::remove_file(&agent_file);
        let _ = std::fs::remove_dir(&tmp);
    }
}
