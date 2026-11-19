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
/// 对标 `.claude/commands/*.md` 和 commands 配置。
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

        // 解析 frontmatter：真正的 YAML 解析（§7.5 补齐项——此前逐行前缀
        // 匹配，列表值 / 多行字符串 / 带引号值全都解析不了）
        if let Some(fm) = frontmatter {
            match serde_yaml::from_str::<CommandFrontmatter>(fm) {
                Ok(parsed) => {
                    if let Some(d) = parsed.description {
                        cmd.description = d;
                    }
                    if let Some(tools) = parsed.allowed_tools {
                        let tools = tools_into_list(&tools);
                        if !tools.is_empty() {
                            cmd.allowed_tools = Some(tools);
                        }
                    }
                    cmd.model = parsed.model;
                    cmd.argument_hint = parsed.argument_hint.map(|v| value_into_hint(&v));
                }
                Err(e) => {
                    // 坏 YAML 降级：忽略整个 frontmatter（行为同「无 frontmatter」），
                    // 描述回退到正文第一行——不因格式错误丢掉整个命令
                    warn!(
                        "命令 {:?} 的 frontmatter 不是合法 YAML，已忽略: {}",
                        path.display(),
                        e
                    );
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

    /// 渲染 prompt，展开参数占位符
    ///
    /// 支持的形态（§7.5 补齐项；2026-11-17 对齐 Pi `prompt-templates.md`）：
    /// - `$ARGUMENTS` / `$@`：整个参数串原样展开（Claude Code 生态兼容，保留空格）
    /// - `$1`..`$9`：第 N 个参数，**按 shell 风格引号分词**，缺位展开为空串
    /// - `${N}`：同 `$N`
    /// - `${N:-默认}`：第 N 个参数缺位时用默认值
    /// - `${@:-默认}`：全部参数（以空格连接），为空时用默认值
    /// - `${@:N}` / `${@:N:L}`：从第 N 个参数起的全部 / L 个参数
    ///
    /// 引号规则同 Pi：引号只在参数开头生效，词中撇号保持文本；引号内的
    /// `\` 后跟同种引号时保留该引号，其它反斜杠原样；未闭合引号按文本保留。
    ///
    /// 其余 `$` 开头的内容原样保留（不吞用户的字面美元符）。
    pub fn render_prompt(&self, args: &str) -> String {
        expand_parameters(&self.prompt, args)
    }
}

/// 命令 frontmatter 的 YAML schema（§7.5：真 YAML 解析）
#[derive(Debug, Default, serde::Deserialize)]
struct CommandFrontmatter {
    #[serde(default)]
    description: Option<String>,
    /// 生态里字符串（逗号分隔）与列表两种写法都常见——先收 Value 再统一转换
    #[serde(rename = "allowed-tools", default)]
    allowed_tools: Option<serde_yaml::Value>,
    #[serde(default)]
    model: Option<String>,
    /// 收 Value：生态惯写 `argument-hint: [file]` 在 YAML 里是 flow
    /// sequence，收 String 会让整个 frontmatter 解析失败（§7.10 实测教训）
    #[serde(rename = "argument-hint", default)]
    argument_hint: Option<serde_yaml::Value>,
}

/// argument-hint 的 YAML Value → 提示字符串
///
/// sequence 手拼紧凑形式（`[file]` → "[file]"，与旧逐行解析的产出一致；
/// serde_yaml::to_string 产块形式 `- file`，不是想要的）；标量取字符串形式。
fn value_into_hint(value: &serde_yaml::Value) -> String {
    match value {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Sequence(seq) => {
            let items: Vec<String> = seq.iter().map(scalar_to_string).collect();
            format!("[{}]", items.join(", "))
        }
        other => scalar_to_string(other),
    }
}

/// 非字符串标量的字符串形式（数字/布尔；复杂结构返回占位——argument-hint
/// 的合法形态就是字符串或标量序列，复杂结构本身就该在警告里露脸）
fn scalar_to_string(v: &serde_yaml::Value) -> String {
    match v {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Number(n) => n.to_string(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// allowed-tools 的字符串/列表统一转换
fn tools_into_list(value: &serde_yaml::Value) -> Vec<String> {
    match value {
        serde_yaml::Value::String(s) => s
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        serde_yaml::Value::Sequence(seq) => seq
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// 展开参数占位符（`render_prompt` 的实现体）
///
/// 手写单遍扫描（不用 regex）：模式集合小且互不歧义，扫描器比正则更可
/// 审计。`$` 后不匹配任何已知模式时原样保留。
fn expand_parameters(template: &str, args: &str) -> String {
    let words = split_args(args);
    let nth = |n: usize| {
        words
            .get(n.wrapping_sub(1))
            .map(String::as_str)
            .unwrap_or("")
    };

    let mut out = String::with_capacity(template.len() + args.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            // 按字符边界复制（模板含中文时字节中段不会是 '$'，安全）
            let ch_len = utf8_char_len(bytes[i]);
            out.push_str(&template[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        // $ 之后：依次试 ARGUMENTS / @ / {N...} / N
        if template[i..].starts_with("$ARGUMENTS") {
            out.push_str(args);
            i += "$ARGUMENTS".len();
        } else if template[i..].starts_with("$@") {
            out.push_str(args);
            i += 2;
        } else if bytes.get(i + 1) == Some(&b'{') {
            // 必须先确认是 `${`：只判「后面有 `}`」会让 `$x}` / `$中}` 走到
            // 下面的切片，起点越过终点或落在多字节字符内部直接 panic。
            let Some(rel_end) = template[i..].find('}') else {
                // `${` 未闭合：原样保留 '$'，下一轮从 '{' 继续
                out.push('$');
                i += 1;
                continue;
            };
            let inner = &template[i + 2..i + rel_end]; // 跳过 "${"
                                                       // `${@...}`：Pi 语义的「全部参数 / 切片 / 默认值」
            if let Some(expanded) = expand_at_forms(inner, &words) {
                out.push_str(&expanded);
                i += rel_end + 1;
                continue;
            }
            if let Some((num_part, default)) = inner.split_once(":-") {
                if let Ok(n) = num_part.parse::<usize>() {
                    let word = nth(n);
                    if word.is_empty() {
                        out.push_str(default);
                    } else {
                        out.push_str(word);
                    }
                    i += rel_end + 1;
                    continue;
                }
            } else if let Ok(n) = inner.parse::<usize>() {
                out.push_str(nth(n));
                i += rel_end + 1;
                continue;
            }
            // ${...} 不是参数形态：原样保留 '$'，下一轮从 '{' 继续
            out.push('$');
            i += 1;
        } else if i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 1] != b'0'
            // $10 是「不认识的形态」原样保留，不是 $1 后跟 0
            && !bytes.get(i + 2).is_some_and(u8::is_ascii_digit)
        {
            let n = (bytes[i + 1] - b'0') as usize;
            out.push_str(nth(n));
            i += 2;
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

/// UTF-8 首字节 → 字符字节长度（扫描器用）
fn utf8_char_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// 按 shell 风格切分参数（对齐 Pi `prompt-templates.md`）
///
/// - 空白分隔参数；
/// - 引号只在**参数开头**生效，词中的撇号保持文本（`doesn't` 不进入引用态）；
/// - 双引号内 `\"` / 单引号内 `\'` 保留对应引号，其它反斜杠原样；
/// - 未闭合引号按文本保留（引号字符留在参数开头）。
fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' {
                    // 只吞咽「同种引号」前的反斜杠，其它反斜杠原样保留
                    if chars.peek() == Some(&q) {
                        current.push(q);
                        chars.next();
                    } else {
                        current.push(c);
                    }
                } else if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None => {
                if c.is_whitespace() {
                    if in_arg {
                        args.push(std::mem::take(&mut current));
                        in_arg = false;
                    }
                } else if (c == '"' || c == '\'') && !in_arg {
                    quote = Some(c);
                    in_arg = true;
                } else {
                    current.push(c);
                    in_arg = true;
                }
            }
        }
    }

    if let Some(q) = quote {
        // 未闭合引号：把引号字符放回参数开头，按文本保留
        current.insert(0, q);
    }
    if in_arg {
        args.push(current);
    }
    args
}

/// `${@...}` 形态的展开（对齐 Pi：全部参数 / 默认值 / 切片）
///
/// 支持 `${@:-默认}`、`${@:N}`、`${@:N:L}`；其它形态返回 `None` 交给
/// 调用方按「未知形态原样保留」处理。N 从 1 开始计数。
fn expand_at_forms(inner: &str, words: &[String]) -> Option<String> {
    let rest = inner.strip_prefix('@')?;
    if let Some(default) = rest.strip_prefix(":-") {
        return Some(if words.is_empty() {
            default.to_string()
        } else {
            words.join(" ")
        });
    }
    let spec = rest.strip_prefix(':')?;
    let (start_part, len_part) = match spec.split_once(':') {
        Some((s, l)) => (s, Some(l)),
        None => (spec, None),
    };
    let start: usize = start_part.parse().ok()?;
    if start == 0 {
        return Some(String::new());
    }
    let from = start - 1;
    let selected: Vec<&str> = match len_part {
        Some(l) => {
            let len: usize = l.parse().ok()?;
            words
                .iter()
                .skip(from)
                .take(len)
                .map(String::as_str)
                .collect()
        }
        None => words.iter().skip(from).map(String::as_str).collect(),
    };
    Some(selected.join(" "))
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
    // ── §7.5 补齐项：参数展开 ──

    fn expand(template: &str, args: &str) -> String {
        expand_parameters(template, args)
    }

    #[test]
    fn positional_and_default_expansion() {
        assert_eq!(expand("跑 $1 和 $2", "测试 分析"), "跑 测试 和 分析");
        assert_eq!(expand("缺位 $3 展开为空", "只有一词"), "缺位  展开为空");
        // ${N:-默认}：缺位取默认、有位取参数
        assert_eq!(expand("用 ${2:-后备} 执行", "只有一词"), "用 后备 执行");
        assert_eq!(expand("用 ${2:-后备} 执行", "甲 乙"), "用 乙 执行");
        // ${N} 裸形态
        assert_eq!(expand("${1}!", "你好"), "你好!");
    }

    #[test]
    fn whole_args_forms_stay_compatible() {
        assert_eq!(expand("全量 $ARGUMENTS 结束", "a b  c"), "全量 a b  c 结束");
        assert_eq!(expand("全量 $@ 结束", "a b  c"), "全量 a b  c 结束");
        // 原样空格保留（$ARGUMENTS 是原样展开，不是分词重组）
    }

    #[test]
    fn unknown_dollar_forms_are_preserved() {
        assert_eq!(expand("价格 $100 与 $HOME", ""), "价格 $100 与 $HOME");
        // $10 不是 $1 后跟 0：按两位数字原样保留（避免误拆）
        assert_eq!(expand("编号 $10", "a"), "编号 $10");
        // ${...} 非数字形态原样保留
        assert_eq!(expand("env ${PATH}", ""), "env ${PATH}");
        // 中文与 $ 混排不丢字符
        assert_eq!(expand("$1 与 $2 中文", "甲 乙"), "甲 与 乙 中文");
    }

    /// `$` 后不是 `${` 但同段稍后出现 `}` 时，不得按 `${...}` 解析。
    ///
    /// 旧实现只判「后面有 `}`」就取 `&template[i + 2..i + rel_end]`，
    /// 于是 `$x}` / `$}` 起点越过终点、`$中}` 起点落在多字节字符内部，
    /// 两种都直接 panic。契约是「其余 `$` 开头的内容原样保留」，
    /// 渲染是每条自定义命令的热路径，用户写的模板不可让它 panic。
    #[test]
    fn dollar_without_brace_is_preserved_even_with_later_brace() {
        assert_eq!(expand("成本 $x} 元", ""), "成本 $x} 元");
        assert_eq!(expand("$}", ""), "$}");
        assert_eq!(expand("价格 $中} 尾", ""), "价格 $中} 尾");
        //  shell/JS 模板常见形态：`${` 之外的 `$` 与后续 `}` 同段共存
        assert_eq!(expand("echo $HOME} && ${1}", "甲"), "echo $HOME} && 甲");
        // 真正的 ${N} 仍照常展开
        assert_eq!(expand("${1}", "甲"), "甲");
    }

    #[test]
    fn quoted_arguments_are_split_like_pi() {
        assert_eq!(
            expand("$1|$2", "\"API compatibility\" fast"),
            "API compatibility|fast"
        );
        // 引号内转义同种引号：保留引号、不结束引用
        assert_eq!(
            expand("$1", "\"the \\\"fast\\\" path\""),
            "the \"fast\" path"
        );
        // 词中撇号保持文本（不在参数开头，不进入引用态）
        assert_eq!(expand("$1|$2", "doesn't work"), "doesn't|work");
        // 未闭合引号按文本保留（引号留在参数开头）
        assert_eq!(expand("$1", "\"unclosed arg"), "\"unclosed arg");
        assert_eq!(expand("$1|$2", "'a b' c"), "a b|c");
    }

    #[test]
    fn at_slice_and_default_forms() {
        assert_eq!(expand("${@:-默认}", ""), "默认");
        assert_eq!(expand("${@:-默认}", "a b"), "a b");
        assert_eq!(expand("${@:2}", "a b c"), "b c");
        assert_eq!(expand("${@:2:2}", "a b c d"), "b c");
        assert_eq!(expand("${@:2:0}", "a b"), "");
        assert_eq!(expand("${@:9}", "a b"), "");
        // 切片按引号分词后的参数计数
        assert_eq!(expand("${@:2}", "\"a b\" c"), "c");
    }

    // ── §7.5 补齐项：frontmatter 真 YAML ──

    #[test]
    fn frontmatter_yaml_supports_lists_quotes_and_multiline() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("yaml-cmd.md");
        std::fs::write(
            &path,
            "---
description: 列表形态的命令
allowed-tools:
  - Bash
  - Read
model: \"deepseek-chat\"
argument-hint: '[文件] [模式]'
---
正文 $1",
        )
        .unwrap();
        let cmd = CustomCommand::from_file(&path).unwrap();
        assert_eq!(cmd.description, "列表形态的命令");
        assert_eq!(
            cmd.allowed_tools,
            Some(vec!["Bash".to_string(), "Read".to_string()])
        );
        assert_eq!(cmd.model.as_deref(), Some("deepseek-chat"));
        assert_eq!(cmd.argument_hint.as_deref(), Some("[文件] [模式]"));
    }

    #[test]
    fn frontmatter_string_tools_and_legacy_behavior() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("str-cmd.md");
        // 逗号分隔字符串（旧形态）在新解析下照常工作
        std::fs::write(
            &path,
            "---
description: 字符串形态
allowed-tools: Bash, Read
---
做 $1",
        )
        .unwrap();
        let cmd = CustomCommand::from_file(&path).unwrap();
        assert_eq!(
            cmd.allowed_tools,
            Some(vec!["Bash".to_string(), "Read".to_string()])
        );
        assert_eq!(cmd.render_prompt("某事"), "做 某事");
    }

    #[test]
    fn broken_yaml_degrades_to_prompt_first_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad-cmd.md");
        std::fs::write(
            &path,
            "---
description: [未闭合
  bad: :
---
正文第一行作为回退描述
正文内容",
        )
        .unwrap();
        let cmd = CustomCommand::from_file(&path).unwrap();
        // 坏 YAML：frontmatter 整体忽略，描述回退正文首行，命令仍可用
        assert_eq!(cmd.description, "正文第一行作为回退描述");
        assert!(cmd.prompt.contains("正文内容"));
    }
}
