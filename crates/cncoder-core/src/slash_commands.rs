// =============================================================================
// CnCoder Core - 斜杠命令系统 (Slash Commands)
// =============================================================================
// 借鉴 GitHub Copilot 和 Continue.dev 的斜杠命令：
// - /tests  - 为选定代码生成单元测试
// - /docs   - 自动生成文档
// - /fix    - 调试和修复代码
// - /explain- 解释代码逻辑
// - /review - 代码审查
// - /refactor - 重构建议
// - /optimize - 性能优化建议
//
// 每个命令有预定义的提示模板，减少用户重复输入。
// =============================================================================

use serde::{Deserialize, Serialize};

// =============================================================================
// 斜杠命令定义
// =============================================================================

/// 斜杠命令
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SlashCommand {
    /// 生成单元测试
    Tests,
    /// 生成文档
    Docs,
    /// 修复代码
    Fix,
    /// 解释代码
    Explain,
    /// 代码审查
    Review,
    /// 重构建议
    Refactor,
    /// 性能优化
    Optimize,
    /// 生成提交信息
    Commit,
    /// 安全检查
    Security,
    /// 自定义命令
    Custom(String),
}

impl SlashCommand {
    /// 从用户输入解析斜杠命令
    ///
    /// 输入格式: "/tests" 或 "/tests 参数..."
    pub fn parse(input: &str) -> Option<(Self, String)> {
        let input = input.trim();
        if !input.starts_with('/') {
            return None;
        }

        let rest = &input[1..];
        let (cmd, args) = match rest.find(char::is_whitespace) {
            Some(pos) => (&rest[..pos], rest[pos..].trim().to_string()),
            None => (rest, String::new()),
        };

        let command = match cmd.to_lowercase().as_str() {
            "tests" | "test" => Self::Tests,
            "docs" | "doc" | "document" | "documentation" => Self::Docs,
            "fix" | "bug" | "bugfix" => Self::Fix,
            "explain" | "exp" => Self::Explain,
            "review" | "code-review" => Self::Review,
            "refactor" => Self::Refactor,
            "optimize" | "optimise" | "perf" | "performance" => Self::Optimize,
            "commit" | "commit-msg" | "commitmsg" => Self::Commit,
            "security" | "sec" | "vuln" => Self::Security,
            other => Self::Custom(other.to_string()),
        };

        Some((command, args))
    }

    /// 获取命令名称
    pub fn name(&self) -> &str {
        match self {
            Self::Tests => "tests",
            Self::Docs => "docs",
            Self::Fix => "fix",
            Self::Explain => "explain",
            Self::Review => "review",
            Self::Refactor => "refactor",
            Self::Optimize => "optimize",
            Self::Commit => "commit",
            Self::Security => "security",
            Self::Custom(name) => name,
        }
    }

    /// 获取命令描述
    pub fn description(&self) -> &str {
        match self {
            Self::Tests => "为指定代码生成单元测试",
            Self::Docs => "生成文档注释或 API 文档",
            Self::Fix => "修复代码中的错误或问题",
            Self::Explain => "解释代码的逻辑和功能",
            Self::Review => "对代码进行审查，指出问题和改进建议",
            Self::Refactor => "提供重构建议，改善代码结构",
            Self::Optimize => "分析性能瓶颈并提供优化建议",
            Self::Commit => "根据代码变更生成提交信息",
            Self::Security => "检查代码中的安全漏洞",
            Self::Custom(_) => "自定义命令",
        }
    }

    /// 获取所有内置命令
    pub fn builtin_commands() -> Vec<Self> {
        vec![
            Self::Tests,
            Self::Docs,
            Self::Fix,
            Self::Explain,
            Self::Review,
            Self::Refactor,
            Self::Optimize,
            Self::Commit,
            Self::Security,
        ]
    }
}

impl std::fmt::Display for SlashCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "/{}", self.name())
    }
}

// =============================================================================
// 提示模板生成
// =============================================================================

/// 斜杠命令执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlashCommandResult {
    /// 命令
    pub command: SlashCommand,
    /// 生成的提示词
    pub prompt: String,
    /// 用户提供的参数
    pub args: String,
    /// 建议的上下文文件（如需要）
    pub context_files: Vec<String>,
}

/// 构建斜杠命令的提示词
///
/// 根据命令类型和参数，生成结构化的提示词。
/// 借鉴 GitHub Copilot 的斜杠命令：每个命令有专门的提示模板。
pub fn build_prompt(command: &SlashCommand, args: &str, code_context: Option<&str>) -> SlashCommandResult {
    let (prompt, context_files) = match command {
        SlashCommand::Tests => build_tests_prompt(args, code_context),
        SlashCommand::Docs => build_docs_prompt(args, code_context),
        SlashCommand::Fix => build_fix_prompt(args, code_context),
        SlashCommand::Explain => build_explain_prompt(args, code_context),
        SlashCommand::Review => build_review_prompt(args, code_context),
        SlashCommand::Refactor => build_refactor_prompt(args, code_context),
        SlashCommand::Optimize => build_optimize_prompt(args, code_context),
        SlashCommand::Commit => build_commit_prompt(args, code_context),
        SlashCommand::Security => build_security_prompt(args, code_context),
        SlashCommand::Custom(name) => (
            format!("执行自定义命令 /{}：\n{}\n{}", name, args, code_context.unwrap_or("")),
            vec![],
        ),
    };

    SlashCommandResult {
        command: command.clone(),
        prompt,
        args: args.to_string(),
        context_files,
    }
}

fn build_tests_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let framework_hint = if args.is_empty() {
        "使用项目当前使用的测试框架".to_string()
    } else {
        format!("使用 {} 测试框架", args)
    };

    let prompt = format!(
        "请为以下代码生成全面的单元测试。\n\
        要求：\n\
        1. {}\n\
        2. 覆盖正常路径和边界情况\n\
        3. 包含错误场景测试\n\
        4. 测试名称清晰表达意图\n\
        5. 遵循 AAA 模式（Arrange-Act-Assert）\n\n\
        {}",
        framework_hint,
        code.unwrap_or("（请指定要测试的代码）")
    );
    (prompt, vec![])
}

fn build_docs_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let doc_type = if args.is_empty() {
        "文档注释".to_string()
    } else {
        args.to_string()
    };

    let prompt = format!(
        "请为以下代码生成{}。\n\
        要求：\n\
        1. 遵循语言的标准文档规范（如 Rust 的 rustdoc、Python 的 docstring）\n\
        2. 描述函数/类/模块的用途\n\
        3. 记录所有参数、返回值和可能的错误\n\
        4. 包含使用示例\n\
        5. 标注 deprecated 或 unsafe 等特殊属性\n\n\
        {}",
        doc_type,
        code.unwrap_or("（请指定要生成文档的代码）")
    );
    (prompt, vec![])
}

fn build_fix_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let error_info = if args.is_empty() {
        "".to_string()
    } else {
        format!("\n错误信息：{}\n", args)
    };

    let prompt = format!(
        "请分析并修复以下代码中的问题。{}\n\
        要求：\n\
        1. 找出根本原因，而非仅修复表面症状\n\
        2. 提供修复后的完整代码\n\
        3. 解释修复原因和方案\n\
        4. 检查是否有类似的潜在问题\n\
        5. 确保修复不引入新问题\n\n\
        {}",
        error_info,
        code.unwrap_or("（请指定要修复的代码）")
    );
    (prompt, vec![])
}

fn build_explain_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let focus = if args.is_empty() {
        "".to_string()
    } else {
        format!("\n重点关注：{}", args)
    };

    let prompt = format!(
        "请详细解释以下代码的逻辑和功能。{}\n\
        要求：\n\
        1. 逐段解释代码功能\n\
        2. 说明算法或设计模式的选择原因\n\
        3. 标注关键决策点和分支逻辑\n\
        4. 指出可能的注意事项或副作用\n\
        5. 用通俗易懂的语言说明\n\n\
        {}",
        focus,
        code.unwrap_or("（请指定要解释的代码）")
    );
    (prompt, vec![])
}

fn build_review_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let focus = if args.is_empty() {
        "全面审查".to_string()
    } else {
        format!("重点关注：{}", args)
    };

    let prompt = format!(
        "请对以下代码进行严格审查。审查范围：{}。\n\n\
        审查维度：\n\
        1. **正确性** - 逻辑是否正确，是否有 bug\n\
        2. **安全性** - 是否有注入、XSS、敏感信息泄露等风险\n\
        3. **性能** - 是否有性能瓶颈或不必要的开销\n\
        4. **可读性** - 命名是否清晰，结构是否合理\n\
        5. **可维护性** - 是否易于修改和扩展\n\
        6. **最佳实践** - 是否遵循语言和框架的最佳实践\n\n\
        输出格式：\n\
        - 按严重级别分类（P0 严重 / P1 重要 / P2 建议 / P3 优化）\n\
        - 每个问题包含：位置、描述、建议修复方案\n\n\
        {}",
        focus,
        code.unwrap_or("（请指定要审查的代码）")
    );
    (prompt, vec![])
}

fn build_refactor_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let goal = if args.is_empty() {
        "改善代码结构、可读性和可维护性".to_string()
    } else {
        args.to_string()
    };

    let prompt = format!(
        "请对以下代码提供重构建议。重构目标：{}。\n\n\
        要求：\n\
        1. 保持外部行为不变（行为等价重构）\n\
        2. 提供重构后的完整代码\n\
        3. 逐项说明每处改动的原因\n\
        4. 评估重构带来的改进（可读性、性能、可维护性）\n\
        5. 标注风险点，建议渐进式重构步骤\n\n\
        {}",
        goal,
        code.unwrap_or("（请指定要重构的代码）")
    );
    (prompt, vec![])
}

fn build_optimize_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let focus = if args.is_empty() {
        "综合性能优化".to_string()
    } else {
        format!("优化重点：{}", args)
    };

    let prompt = format!(
        "请分析以下代码的性能，并提供优化建议。{}\n\n\
        分析维度：\n\
        1. **时间复杂度** - 算法效率分析\n\
        2. **空间复杂度** - 内存使用分析\n\
        3. **I/O 效率** - 磁盘/网络操作\n\
        4. **并发性能** - 是否可并行化\n\
        5. **缓存策略** - 是否可利用缓存\n\n\
        输出：\n\
        - 性能瓶颈分析\n\
        - 优化后的代码\n\
        - 预期性能提升\n\
        - 基准测试建议\n\n\
        {}",
        focus,
        code.unwrap_or("（请指定要优化的代码）")
    );
    (prompt, vec![])
}

fn build_commit_prompt(args: &str, _code: Option<&str>) -> (String, Vec<String>) {
    let scope = if args.is_empty() {
        "".to_string()
    } else {
        format!("作用域：{}\n", args)
    };

    let prompt = format!(
        "请根据当前 git diff 生成提交信息。{}\n\
        要求：\n\
        1. 遵循 Conventional Commits 规范（feat/fix/docs/refactor/test/chore）\n\
        2. 标题简洁明了（50 字以内）\n\
        3. 正文说明「为什么」而非「做了什么」\n\
        4. 如有关联 issue，标注 Fixes #N\n\
        5. 如有破坏性变更，标注 BREAKING CHANGE\n\n\
        请先执行 git diff --staged 查看变更内容，然后生成提交信息。",
        scope
    );
    (prompt, vec![])
}

fn build_security_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    let focus = if args.is_empty() {
        "全面安全检查".to_string()
    } else {
        format!("检查重点：{}", args)
    };

    let prompt = format!(
        "请对以下代码进行安全审查。{}\n\n\
        检查清单：\n\
        1. **注入攻击** - SQL 注入、命令注入、XSS\n\
        2. **认证授权** - 权限校验是否完善\n\
        3. **敏感信息** - 硬编码密钥、密码、Token\n\
        4. **加密安全** - 弱加密、不安全随机数\n\
        5. **输入验证** - 是否信任外部输入\n\
        6. **错误处理** - 是否泄露敏感信息\n\
        7. **依赖安全** - 已知漏洞依赖\n\
        8. **OWASP Top 10** - 检查常见漏洞\n\n\
        输出：\n\
        - 按严重级别分类（严重/高/中/低/信息）\n\
        - 每个漏洞包含：位置、描述、修复建议、CWE 编号\n\n\
        {}",
        focus,
        code.unwrap_or("（请指定要检查的代码）")
    );
    (prompt, vec![])
}

/// 列出所有可用斜杠命令
pub fn list_commands() -> Vec<(SlashCommand, &'static str)> {
    SlashCommand::builtin_commands()
        .into_iter()
        .map(|cmd| {
            let desc = match &cmd {
                SlashCommand::Tests => "生成单元测试",
                SlashCommand::Docs => "生成文档",
                SlashCommand::Fix => "修复代码",
                SlashCommand::Explain => "解释代码",
                SlashCommand::Review => "代码审查",
                SlashCommand::Refactor => "重构建议",
                SlashCommand::Optimize => "性能优化",
                SlashCommand::Commit => "生成提交信息",
                SlashCommand::Security => "安全检查",
                SlashCommand::Custom(_) => "",
            };
            (cmd, desc)
        })
        .collect()
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tests_command() {
        let (cmd, args) = SlashCommand::parse("/tests").unwrap();
        assert_eq!(cmd, SlashCommand::Tests);
        assert_eq!(args, "");
    }

    #[test]
    fn test_parse_tests_with_args() {
        let (cmd, args) = SlashCommand::parse("/tests jest").unwrap();
        assert_eq!(cmd, SlashCommand::Tests);
        assert_eq!(args, "jest");
    }

    #[test]
    fn test_parse_fix_with_error() {
        let (cmd, args) = SlashCommand::parse("/fix panic at line 42").unwrap();
        assert_eq!(cmd, SlashCommand::Fix);
        assert_eq!(args, "panic at line 42");
    }

    #[test]
    fn test_parse_docs() {
        let (cmd, _) = SlashCommand::parse("/docs").unwrap();
        assert_eq!(cmd, SlashCommand::Docs);
    }

    #[test]
    fn test_parse_explain() {
        let (cmd, _) = SlashCommand::parse("/explain").unwrap();
        assert_eq!(cmd, SlashCommand::Explain);
    }

    #[test]
    fn test_parse_review() {
        let (cmd, _) = SlashCommand::parse("/review").unwrap();
        assert_eq!(cmd, SlashCommand::Review);
    }

    #[test]
    fn test_parse_refactor() {
        let (cmd, _) = SlashCommand::parse("/refactor").unwrap();
        assert_eq!(cmd, SlashCommand::Refactor);
    }

    #[test]
    fn test_parse_optimize() {
        let (cmd, _) = SlashCommand::parse("/optimize").unwrap();
        assert_eq!(cmd, SlashCommand::Optimize);
    }

    #[test]
    fn test_parse_commit() {
        let (cmd, _) = SlashCommand::parse("/commit").unwrap();
        assert_eq!(cmd, SlashCommand::Commit);
    }

    #[test]
    fn test_parse_security() {
        let (cmd, _) = SlashCommand::parse("/security").unwrap();
        assert_eq!(cmd, SlashCommand::Security);
    }

    #[test]
    fn test_parse_custom() {
        let (cmd, args) = SlashCommand::parse("/customcmd arg1 arg2").unwrap();
        assert_eq!(cmd, SlashCommand::Custom("customcmd".to_string()));
        assert_eq!(args, "arg1 arg2");
    }

    #[test]
    fn test_parse_not_slash() {
        assert!(SlashCommand::parse("tests").is_none());
        assert!(SlashCommand::parse("").is_none());
    }

    #[test]
    fn test_parse_case_insensitive() {
        let (cmd, _) = SlashCommand::parse("/TESTS").unwrap();
        assert_eq!(cmd, SlashCommand::Tests);

        let (cmd, _) = SlashCommand::parse("/Fix").unwrap();
        assert_eq!(cmd, SlashCommand::Fix);
    }

    #[test]
    fn test_parse_aliases() {
        let (cmd, _) = SlashCommand::parse("/test").unwrap();
        assert_eq!(cmd, SlashCommand::Tests);

        let (cmd, _) = SlashCommand::parse("/doc").unwrap();
        assert_eq!(cmd, SlashCommand::Docs);

        let (cmd, _) = SlashCommand::parse("/bug").unwrap();
        assert_eq!(cmd, SlashCommand::Fix);

        let (cmd, _) = SlashCommand::parse("/perf").unwrap();
        assert_eq!(cmd, SlashCommand::Optimize);
    }

    #[test]
    fn test_command_name() {
        assert_eq!(SlashCommand::Tests.name(), "tests");
        assert_eq!(SlashCommand::Docs.name(), "docs");
        assert_eq!(SlashCommand::Fix.name(), "fix");
    }

    #[test]
    fn test_command_display() {
        assert_eq!(SlashCommand::Tests.to_string(), "/tests");
        assert_eq!(SlashCommand::Review.to_string(), "/review");
    }

    #[test]
    fn test_command_description() {
        assert!(!SlashCommand::Tests.description().is_empty());
        assert!(!SlashCommand::Fix.description().is_empty());
    }

    #[test]
    fn test_builtin_commands() {
        let cmds = SlashCommand::builtin_commands();
        assert_eq!(cmds.len(), 9);
        assert!(cmds.contains(&SlashCommand::Tests));
        assert!(cmds.contains(&SlashCommand::Docs));
        assert!(cmds.contains(&SlashCommand::Fix));
        assert!(cmds.contains(&SlashCommand::Explain));
        assert!(cmds.contains(&SlashCommand::Review));
        assert!(cmds.contains(&SlashCommand::Commit));
        assert!(cmds.contains(&SlashCommand::Security));
    }

    #[test]
    fn test_build_tests_prompt() {
        let result = build_prompt(&SlashCommand::Tests, "jest", Some("function add(a, b) { return a + b; }"));
        assert!(result.prompt.contains("jest"));
        assert!(result.prompt.contains("单元测试"));
        assert!(result.prompt.contains("function add"));
    }

    #[test]
    fn test_build_docs_prompt() {
        let result = build_prompt(&SlashCommand::Docs, "", Some("pub fn greet() {}"));
        assert!(result.prompt.contains("文档注释"));
        assert!(result.prompt.contains("rustdoc"));
    }

    #[test]
    fn test_build_fix_prompt_with_error() {
        let result = build_prompt(&SlashCommand::Fix, "panic: index out of bounds", Some("code here"));
        assert!(result.prompt.contains("panic: index out of bounds"));
        assert!(result.prompt.contains("根本原因"));
    }

    #[test]
    fn test_build_review_prompt() {
        let result = build_prompt(&SlashCommand::Review, "", Some("some code"));
        assert!(result.prompt.contains("正确性"));
        assert!(result.prompt.contains("安全性"));
        assert!(result.prompt.contains("P0 严重"));
    }

    #[test]
    fn test_build_commit_prompt() {
        let result = build_prompt(&SlashCommand::Commit, "", None);
        assert!(result.prompt.contains("Conventional Commits"));
        assert!(result.prompt.contains("git diff"));
    }

    #[test]
    fn test_build_security_prompt() {
        let result = build_prompt(&SlashCommand::Security, "", Some("code"));
        assert!(result.prompt.contains("OWASP"));
        assert!(result.prompt.contains("注入"));
        assert!(result.prompt.contains("CWE"));
    }

    #[test]
    fn test_build_optimize_prompt() {
        let result = build_prompt(&SlashCommand::Optimize, "内存", Some("code"));
        assert!(result.prompt.contains("内存"));
        assert!(result.prompt.contains("时间复杂度"));
    }

    #[test]
    fn test_list_commands() {
        let cmds = list_commands();
        assert_eq!(cmds.len(), 9);
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Tests));
    }

    #[test]
    fn test_build_prompt_no_code() {
        let result = build_prompt(&SlashCommand::Explain, "", None);
        assert!(result.prompt.contains("请指定要解释的代码"));
    }

    #[test]
    fn test_custom_command_prompt() {
        let cmd = SlashCommand::Custom("mycmd".to_string());
        let result = build_prompt(&cmd, "arg1", Some("code"));
        assert!(result.prompt.contains("mycmd"));
        assert!(result.prompt.contains("arg1"));
    }
}
