// =============================================================================
// SinoCode Plugins - Slash Commands
// =============================================================================
// 支持两种斜杠命令：
// 1. 内置命令：由 CLI 代码直接实现
// 2. 自定义命令：从 Markdown 文件加载（.sinocode/commands/*.md 或 .claude/commands/*.md）
//
// 自定义命令格式：
// ```markdown
// ---
// description: 运行项目测试
// allowed-tools: Bash
// model: claude-sonnet-4-20250514
// argument-hint: [test-name]
// ---
// 请运行项目的测试套件 $ARGUMENTS 并分析结果。
// ```
//
// 文件名（去掉 .md）即为命令名，如 `test.md` → `/test`

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// 斜杠命令定义（内置命令）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub args: Vec<CommandArg>,
    pub handler: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandArg {
    pub name: String,
    pub description: String,
    pub required: bool,
}

/// 自定义斜杠命令（从 Markdown 文件加载）
///
/// 对标 Claude Code 的 `.claude/commands/*.md` 和 OpenCode 的 commands 配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomCommand {
    /// 命令名称（不含 / 前缀）
    pub name: String,
    /// 命令描述
    pub description: String,
    /// 允许使用的工具列表（可选，逗号分隔）
    pub allowed_tools: Option<Vec<String>>,
    /// 指定使用的模型（可选）
    pub model: Option<String>,
    /// 参数提示（可选）
    pub argument_hint: Option<String>,
    /// Prompt 模板内容（包含 $ARGUMENTS 占位符）
    pub prompt: String,
    /// 命令文件路径
    pub source: PathBuf,
}

impl CustomCommand {
    /// 从 Markdown 文件加载自定义命令
    ///
    /// 文件名（去掉 .md）即为命令名。
    /// 文件可包含 YAML frontmatter（--- 分隔）和正文内容。
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("读取命令文件失败 {}: {}", path.display(), e))?;

        let name = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let (frontmatter, body) = parse_frontmatter(&content);

        let mut cmd = CustomCommand {
            name,
            description: String::new(),
            allowed_tools: None,
            model: None,
            argument_hint: None,
            prompt: body.trim().to_string(),
            source: path.to_path_buf(),
        };

        // 解析 frontmatter
        if let Some(fm) = frontmatter {
            for line in fm.lines() {
                let line = line.trim();
                if let Some(val) = line.strip_prefix("description:") {
                    cmd.description = val.trim().trim_matches('"').to_string();
                } else if let Some(val) = line.strip_prefix("allowed-tools:") {
                    let tools: Vec<String> = val
                        .trim()
                        .trim_matches('"')
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !tools.is_empty() {
                        cmd.allowed_tools = Some(tools);
                    }
                } else if let Some(val) = line.strip_prefix("model:") {
                    cmd.model = Some(val.trim().trim_matches('"').to_string());
                } else if let Some(val) = line.strip_prefix("argument-hint:") {
                    cmd.argument_hint = Some(val.trim().trim_matches('"').to_string());
                }
            }
        }

        // 如果没有描述，使用 prompt 的第一行
        if cmd.description.is_empty() {
            cmd.description = cmd
                .prompt
                .lines()
                .next()
                .unwrap_or("自定义命令")
                .chars()
                .take(60)
                .collect();
        }

        Ok(cmd)
    }

    /// 渲染 prompt，替换 $ARGUMENTS 占位符
    pub fn render_prompt(&self, args: &str) -> String {
        self.prompt.replace("$ARGUMENTS", args)
    }
}

/// 解析 YAML frontmatter
///
/// 返回 (frontmatter, body)。如果没有 frontmatter，返回 (None, 原始内容)。
fn parse_frontmatter(content: &str) -> (Option<&str>, &str) {
    if !content.starts_with("---\n") && !content.starts_with("---\r\n") {
        return (None, content);
    }
    // 找到第二个 ---
    let rest = &content[3..]; // 跳过第一个 ---
    let rest = rest.trim_start_matches(['\r', '\n']);
    if let Some(end) = rest.find("\n---") {
        let frontmatter = &rest[..end];
        let body_start = end + 4; // \n---
        let body = &rest[body_start..];
        let body = body.trim_start_matches(['\r', '\n']);
        (Some(frontmatter), body)
    } else {
        (None, content)
    }
}

/// 从目录加载所有自定义命令
///
/// 扫描指定目录下的所有 `.md` 文件，将其加载为自定义命令。
pub fn load_commands_from_dir(dir: &Path) -> Vec<CustomCommand> {
    let mut commands = Vec::new();

    if !dir.is_dir() {
        return commands;
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                match CustomCommand::from_file(&path) {
                    Ok(cmd) => {
                        debug!("加载自定义命令: /{} from {}", cmd.name, path.display());
                        commands.push(cmd);
                    }
                    Err(e) => {
                        warn!("加载命令文件失败 {}: {}", path.display(), e);
                    }
                }
            }
        }
    }

    commands
}

/// 加载所有自定义命令（项目级 + 用户级）
///
/// 搜索顺序（后者覆盖前者）：
/// 1. `~/.sinocode/commands/*.md`（用户级）
/// 2. `~/.claude/commands/*.md`（用户级，Claude Code 兼容）
/// 3. `.sinocode/commands/*.md`（项目级）
/// 4. `.claude/commands/*.md`（项目级，Claude Code 兼容）
pub fn load_all_custom_commands(project_root: &Path) -> Vec<CustomCommand> {
    let mut commands = Vec::new();
    let mut seen_names = std::collections::HashSet::new();

    // 搜索路径（按优先级从低到高）
    let mut search_paths = Vec::new();

    // 用户级
    if let Some(home) = dirs::home_dir() {
        search_paths.push(home.join(".sinocode").join("commands"));
        search_paths.push(home.join(".claude").join("commands"));
    }

    // 项目级
    search_paths.push(project_root.join(".sinocode").join("commands"));
    search_paths.push(project_root.join(".claude").join("commands"));

    for dir in &search_paths {
        let dir_commands = load_commands_from_dir(dir);
        for cmd in dir_commands {
            if seen_names.insert(cmd.name.clone()) {
                commands.push(cmd);
            } else {
                // 覆盖同名命令
                if let Some(existing) = commands.iter_mut().find(|c| c.name == cmd.name) {
                    *existing = cmd;
                }
            }
        }
    }

    if !commands.is_empty() {
        info!("加载了 {} 个自定义命令", commands.len());
    }

    commands
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_parse_frontmatter_with_fm() {
        let content = "---\ndescription: Test command\nmodel: gpt-4\n---\nDo the thing $ARGUMENTS";
        let (fm, body) = parse_frontmatter(content);
        assert!(fm.is_some());
        assert!(fm.unwrap().contains("description: Test command"));
        assert!(body.contains("Do the thing $ARGUMENTS"));
    }

    #[test]
    fn test_parse_frontmatter_without_fm() {
        let content = "Just a prompt without frontmatter";
        let (fm, body) = parse_frontmatter(content);
        assert!(fm.is_none());
        assert_eq!(body, content);
    }

    #[test]
    fn test_custom_command_from_file() {
        let tmp = std::env::temp_dir().join("sinocode_test_cmd");
        let _ = std::fs::create_dir_all(&tmp);

        let cmd_file = tmp.join("testcmd.md");
        let mut file = std::fs::File::create(&cmd_file).unwrap();
        write!(
            file,
            "---\ndescription: A test command\nallowed-tools: Bash, Read\nargument-hint: [file]\n---\nPlease test $ARGUMENTS now."
        )
        .unwrap();

        let cmd = CustomCommand::from_file(&cmd_file).unwrap();
        assert_eq!(cmd.name, "testcmd");
        assert_eq!(cmd.description, "A test command");
        assert_eq!(
            cmd.allowed_tools,
            Some(vec!["Bash".to_string(), "Read".to_string()])
        );
        assert_eq!(cmd.argument_hint, Some("[file]".to_string()));
        assert!(cmd.prompt.contains("Please test $ARGUMENTS now."));

        // 测试渲染
        let rendered = cmd.render_prompt("myfile.rs");
        assert!(rendered.contains("Please test myfile.rs now."));

        let _ = std::fs::remove_file(&cmd_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_custom_command_no_frontmatter() {
        let tmp = std::env::temp_dir().join("sinocode_test_cmd2");
        let _ = std::fs::create_dir_all(&tmp);

        let cmd_file = tmp.join("simple.md");
        let mut file = std::fs::File::create(&cmd_file).unwrap();
        write!(file, "Just run $ARGUMENTS").unwrap();

        let cmd = CustomCommand::from_file(&cmd_file).unwrap();
        assert_eq!(cmd.name, "simple");
        assert_eq!(cmd.prompt, "Just run $ARGUMENTS");
        assert!(cmd.description.contains("Just run"));

        let _ = std::fs::remove_file(&cmd_file);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_commands_from_dir() {
        let tmp = std::env::temp_dir().join("sinocode_test_cmds_dir");
        let cmds_dir = tmp.join(".sinocode").join("commands");
        let _ = std::fs::create_dir_all(&cmds_dir);

        // 创建两个命令文件
        let mut f1 = std::fs::File::create(cmds_dir.join("cmd1.md")).unwrap();
        write!(f1, "Command 1: $ARGUMENTS").unwrap();

        let mut f2 = std::fs::File::create(cmds_dir.join("cmd2.md")).unwrap();
        write!(
            f2,
            "---\ndescription: Second command\n---\nCommand 2: $ARGUMENTS"
        )
        .unwrap();

        let commands = load_commands_from_dir(&cmds_dir);
        assert_eq!(commands.len(), 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
