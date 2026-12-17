// =============================================================================
// SinoCode Core - 斜杠命令系统 (Slash Commands)
// =============================================================================
// 和 Continue.dev 的斜杠命令：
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
    /// 持久化记忆管理（/memory search|add|list）
    Memory,
    /// 任务树管理（/tasks add|done|list）
    Tasks,
    /// 切换 Agent 模式（/mode build|plan|compose|review|debug）
    Mode,
    /// 运行 Max Mode（/max <问题>）
    Max,
    /// 运行 Distill（/distill [session_id]）
    Distill,
    /// Compose 工作流（/compose spec|plan|execute|review|verify|merge）
    Compose,
    /// 目标评估（/goal set|clear|status）
    Goal,
    /// 清空当前会话上下文
    Clear,
    /// 立即保存当前会话
    Save,
    /// 导出当前会话（默认 Markdown，--json 导出 JSON）
    Export,
    /// 回滚到指定检查点（/rewind [index|id]）
    Rewind,
    /// 撤销最近一次写操作（/undo）
    Undo,
    /// 重做最近一次被撤销的操作（/redo）
    Redo,
    /// 质量验证（/verify [clippy|test|tsc|doc|all]）
    Verify,
    /// D4: 测试驱动修复循环（/test [max_iterations]）
    ///
    /// 运行项目测试，若失败则将失败信息注入 agent 上下文触发自动修复，
    /// 循环直到测试通过或达到最大迭代次数。对标 /test。
    Test,
    /// 进度仪表盘（/progress）
    Progress,
    /// 真实 token 捕获与沙箱拦截统计（/capture）
    Capture,
    /// 消费账本查看（/cost [detail]，无参数显示汇总，detail 显示每 provider 明细）
    ///
    /// 接入 sinocode_models::provider_activity 读取 API，让 record_spend 写入的
    /// 跨 provider 消费数据可被用户查看。修复 R10-DEEP-013：消费账本只写不读孤岛。
    Cost,
    /// 代码诊断（/diagnostics，触发 check_code 工具）
    Diagnostics,
    /// 手动上下文压缩（/compact）
    Compact,
    /// 初始化项目（/init 分析项目结构并生成 AGENTS.md）
    Init,
    /// 热重载资源（对标 Pi `/reload`）
    ///
    /// 重新加载 hooks / 扩展 / skills / 提示词 / 项目配置，并按
    /// `SessionStop(reason=reload) → 重建运行时 → SessionStart(reason=reload)`
    /// 顺序通知扩展清理并重建进程内状态；无需重启长会话。
    Reload,
    /// 在指定可见消息处开分支（P4 运行时条目树；/branch <n|last>）
    Branch,
    /// 查看分支与上下文编辑列表（P4 运行时条目树）
    Tree,
    /// 切换到指定分支（P4 运行时条目树；/checkout <分支ID>）
    Checkout,
    /// 追加式上下文编辑（P4 context_edit；/context-edit <目标> [--clear|<内容>|--undo <编辑ID>]）
    ContextEdit,
    /// 从系统变更台账生成 Markdown runbook（E6）
    ///
    /// CLI 本地执行并发起落盘，不调用模型。GUI/TUI 本轮未接入：枚举里保留命令名，
    /// 是为了让 `/runbook` 的解析、帮助与接线契约保持一致，后续接入无需再改协议。
    Runbook,
    /// 消息级反馈（评分/分类/备注，不进模型历史；/feedback <message_id|last> <up|down> [--category X] [--note 文本]）
    Feedback,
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
            "tests" => Self::Tests,
            // D4: /test 独立于 /tests（生成测试），指向测试驱动修复循环
            "test" | "testfix" => Self::Test,
            "docs" | "doc" | "document" | "documentation" => Self::Docs,
            "fix" | "bug" | "bugfix" => Self::Fix,
            "explain" | "exp" => Self::Explain,
            "review" | "code-review" => Self::Review,
            "refactor" => Self::Refactor,
            "optimize" | "optimise" | "perf" | "performance" => Self::Optimize,
            "commit" | "commit-msg" | "commitmsg" => Self::Commit,
            "security" | "sec" | "vuln" => Self::Security,
            "memory" | "mem" => Self::Memory,
            "tasks" | "task" | "todo" => Self::Tasks,
            "mode" => Self::Mode,
            "max" => Self::Max,
            "distill" => Self::Distill,
            "compose" => Self::Compose,
            "goal" => Self::Goal,
            "clear" | "cls" | "reset" => Self::Clear,
            "save" | "persist" => Self::Save,
            "export" | "dump" => Self::Export,
            "rewind" | "rollback" => Self::Rewind,
            "undo" => Self::Undo,
            "redo" => Self::Redo,
            "verify" | "check" => Self::Verify,
            "progress" | "status" => Self::Progress,
            "capture" | "trace-capture" => Self::Capture,
            "cost" | "spend" | "spending" => Self::Cost,
            "diagnostics" | "diag" | "check_code" => Self::Diagnostics,
            "compact" | "compress" | "distill_context" => Self::Compact,
            "init" | "initialize" => Self::Init,
            "reload" | "refresh" => Self::Reload,
            "branch" => Self::Branch,
            "tree" | "branches" => Self::Tree,
            "checkout" | "co" | "switch-branch" => Self::Checkout,
            "context-edit" | "edit-ctx" | "ctx-edit" => Self::ContextEdit,
            "runbook" => Self::Runbook,
            "feedback" | "rate" => Self::Feedback,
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
            Self::Memory => "memory",
            Self::Tasks => "tasks",
            Self::Mode => "mode",
            Self::Max => "max",
            Self::Distill => "distill",
            Self::Compose => "compose",
            Self::Goal => "goal",
            Self::Clear => "clear",
            Self::Save => "save",
            Self::Export => "export",
            Self::Rewind => "rewind",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Verify => "verify",
            Self::Test => "test",
            Self::Progress => "progress",
            Self::Capture => "capture",
            Self::Cost => "cost",
            Self::Diagnostics => "diagnostics",
            Self::Compact => "compact",
            Self::Init => "init",
            Self::Reload => "reload",
            Self::Branch => "branch",
            Self::Tree => "tree",
            Self::Checkout => "checkout",
            Self::ContextEdit => "context-edit",
            Self::Runbook => "runbook",
            Self::Feedback => "feedback",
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
            Self::Review => "代码审查（支持 diff 参数审查 Git 变更）",
            Self::Refactor => "提供重构建议，改善代码结构",
            Self::Optimize => "分析性能瓶颈并提供优化建议",
            Self::Commit => "根据代码变更生成提交信息",
            Self::Security => "检查代码中的安全漏洞",
            Self::Memory => "持久化记忆管理（search/add/list）",
            Self::Tasks => "任务树管理（add/done/list）",
            Self::Mode => "切换 Agent 模式（build/plan/compose/review/debug）",
            Self::Max => "运行 Max Mode 并行 best-of-N 推理",
            Self::Distill => "运行 Distill 工作流提炼",
            Self::Compose => "Compose specs-driven 工作流操作",
            Self::Goal => "目标评估管理（set/clear/status）",
            Self::Clear => "清空当前会话上下文",
            Self::Save => "立即保存当前会话",
            Self::Export => "导出当前会话（Markdown 或 JSON）",
            Self::Rewind => "回滚到指定检查点（/rewind [index|id]，无参数列出可用检查点）",
            Self::Undo => "撤销最近一次写操作（edit_file/delete_file 等）",
            Self::Redo => "重做最近一次被撤销的操作",
            Self::Verify => "运行质量验证（clippy/test/tsc/doc）",
            Self::Test => "测试驱动修复循环：运行测试→失败→自动修复→重试（/test [max_iterations]）",
            Self::Progress => "显示项目进度仪表盘",
            Self::Capture => "查看真实 token 捕获与沙箱拦截统计（/capture）",
            Self::Cost => "查看跨 provider 消费账本（/cost [detail] 显示明细）",
            Self::Diagnostics => "运行代码诊断检查（check_code 工具）",
            Self::Compact => "手动压缩当前会话上下文",
            Self::Init => "分析项目结构并生成 AGENTS.md 项目指令文件",
            Self::Reload => "热重载 hooks/扩展/skills/提示词与项目配置（无需重启会话）",
            Self::Branch => "在指定可见消息处开分支，保留后缀为可切换分支（/branch <n|last>）",
            Self::Tree => "查看分支与上下文编辑列表（运行时条目树）",
            Self::Checkout => "切换到指定分支（/checkout <分支ID>，支持前缀匹配）",
            Self::ContextEdit => "追加式上下文编辑：/context-edit <消息ID|#N> [--clear|<新内容>]，--undo <编辑ID> 撤销",
            Self::Runbook => "生成系统变更 runbook（CLI 本地执行；GUI/TUI 暂未接入）",
            Self::Feedback => "消息级反馈：评分/分类/备注（不进模型历史，只落轨迹审计流）",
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
            Self::Memory,
            Self::Tasks,
            Self::Mode,
            Self::Max,
            Self::Distill,
            Self::Compose,
            Self::Goal,
            Self::Clear,
            Self::Save,
            Self::Export,
            Self::Rewind,
            Self::Undo,
            Self::Redo,
            Self::Verify,
            Self::Test,
            Self::Progress,
            Self::Capture,
            Self::Cost,
            Self::Diagnostics,
            Self::Compact,
            Self::Init,
            Self::Reload,
            Self::Branch,
            Self::Tree,
            Self::Checkout,
            Self::ContextEdit,
            Self::Runbook,
            Self::Feedback,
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
/// 斜杠命令：每个命令有专门的提示模板。
pub fn build_prompt(
    command: &SlashCommand,
    args: &str,
    code_context: Option<&str>,
) -> SlashCommandResult {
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
        SlashCommand::Memory => build_memory_prompt(args),
        SlashCommand::Tasks => build_tasks_prompt(args),
        SlashCommand::Mode => build_mode_prompt(args),
        SlashCommand::Max => build_max_prompt(args),
        SlashCommand::Distill => build_distill_prompt(args),
        SlashCommand::Compose => build_compose_prompt(args),
        SlashCommand::Goal => build_goal_prompt(args),
        SlashCommand::Clear => (
            "当前会话上下文已清空，可继续输入新问题。".to_string(),
            vec![],
        ),
        SlashCommand::Save => ("请立即保存当前会话状态到持久化存储。".to_string(), vec![]),
        SlashCommand::Export => (
            "请将当前会话导出为 Markdown 或 JSON 格式。".to_string(),
            vec![],
        ),
        SlashCommand::Rewind => (
            "列出所有可用检查点，或回滚到指定检查点。无参数时列出检查点，有参数时回滚。"
                .to_string(),
            vec![],
        ),
        SlashCommand::Undo => (
            "撤销最近一次写操作（如 edit_file、delete_file）。".to_string(),
            vec![],
        ),
        SlashCommand::Redo => ("重做最近一次被撤销的操作，恢复其效果。".to_string(), vec![]),
        SlashCommand::Verify => build_verify_prompt(args),
        SlashCommand::Test => build_test_prompt(args),
        SlashCommand::Progress => build_progress_prompt(args),
        SlashCommand::Capture => (
            "查看当前会话的真实 token 捕获与沙箱拦截统计。".to_string(),
            vec![],
        ),
        SlashCommand::Cost => build_cost_prompt(args),
        SlashCommand::Diagnostics => build_diagnostics_prompt(args),
        SlashCommand::Compact => build_compact_prompt(args),
        SlashCommand::Init => build_init_prompt(args),
        // CLI 直接执行热重载并 return，不会走到 build_prompt；这里给出兜底文案，
        // 保证 GUI 等其它命令源引用公共 API 时不会缺分支。
        SlashCommand::Reload => (
            "重新加载 hooks/扩展/skills/提示词与项目配置（无需重启会话）。".to_string(),
            vec![],
        ),
        // P4 运行时条目树：CLI 直接执行并 return，这里给 GUI 等其它命令源兜底文案
        SlashCommand::Branch => (
            "在指定可见消息处开分支，保留后缀为可切换分支（/branch <n|last>）。".to_string(),
            vec![],
        ),
        SlashCommand::Tree => (
            "查看分支与上下文编辑列表（运行时条目树）。".to_string(),
            vec![],
        ),
        SlashCommand::Checkout => (
            "切换到指定分支（/checkout <分支ID>，支持前缀匹配）。".to_string(),
            vec![],
        ),
        SlashCommand::ContextEdit => (
            "追加式上下文编辑：目标在未来请求中被移除或替换，原始历史不变。".to_string(),
            vec![],
        ),
        // E6：CLI 在 `slash/mod.rs` 直接落盘并 return，不会走到这里；保留端中性兜底，
        // 避免 GUI 等其它命令源引用 `build_prompt` 时缺分支。GUI/TUI 本轮未接入。
        SlashCommand::Runbook => (
            "生成系统变更 runbook 是 CLI 本地操作：请在 REPL 中执行 /runbook（不调用模型，\
             GUI/TUI 暂未接入）。"
                .to_string(),
            vec![],
        ),
        // #11：CLI 本地写入轨迹反馈并 return，不会走到这里；保留端中性兜底，
        // 避免 GUI 等其它命令源引用 build_prompt 时缺分支（反馈不进模型历史）。
        SlashCommand::Feedback => (
            "消息级反馈是本地操作（/feedback），不会发送给模型；请在 CLI 或 GUI 中使用。"
                .to_string(),
            vec![],
        ),
        SlashCommand::Custom(name) => (
            format!(
                "执行自定义命令 /{}：\n{}\n{}",
                name,
                args,
                code_context.unwrap_or("")
            ),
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
        3. 覆盖错误场景\n\
        4. 测试名表达意图\n\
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
        1. 遵循语言标准文档规范（如 Rust 的 rustdoc、Python 的 docstring）\n\
        2. 描述函数/类/模块的用途\n\
        3. 记录所有参数、返回值与错误\n\
        4. 包含使用示例\n\
        5. 标注 deprecated、unsafe 等特殊属性\n\n\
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
        1. 定位根本原因，不止于表面症状\n\
        2. 提供修复后的完整代码\n\
        3. 说明修复原因与方案\n\
        4. 检查是否存在类似的潜在问题\n\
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
        2. 说明算法或设计模式的选型原因\n\
        3. 标注关键决策点与分支逻辑\n\
        4. 指出可能的注意事项或副作用\n\
        5. 用通俗语言说明\n\n\
        {}",
        focus,
        code.unwrap_or("（请指定要解释的代码）")
    );
    (prompt, vec![])
}

fn build_review_prompt(args: &str, code: Option<&str>) -> (String, Vec<String>) {
    // 检测 diff 模式
    let trimmed = args.trim();
    if let Some(rest) = trimmed.strip_prefix("diff") {
        let diff_target = rest.trim();
        let git_cmd = if diff_target.is_empty() {
            "git diff".to_string()
        } else if diff_target == "--staged" || diff_target == "--cached" {
            "git diff --cached".to_string()
        } else {
            format!("git diff {}", diff_target)
        };

        let prompt = format!(
            "请对当前 Git 变更进行严格代码审查。\n\n\
            ## 步骤\n\
            1. 用 run_command 执行 `{}` 获取变更内容\n\
            2. diff 为空时告知用户无变更可审查\n\
            3. 逐个审查 diff 中的变更文件\n\n\
            ## 审查维度\n\
            1. **正确性** - 新增/修改逻辑是否有 bug，边界条件是否处理\n\
            2. **安全性** - 是否引入注入、XSS、敏感信息泄露等风险\n\
            3. **性能** - 是否有性能回退或不必要开销\n\
            4. **可读性** - 命名是否清晰，结构是否合理\n\
            5. **可维护性** - 是否易于修改和扩展\n\
            6. **最佳实践** - 是否遵循语言和框架的最佳实践\n\n\
            ## 输出格式\n\
            - 按严重级别分类（P0 严重 / P1 重要 / P2 建议 / P3 优化）\n\
            - 每个问题包含：文件名、行号范围、描述、建议修复方案\n\
            - 末尾给出整体评价和建议的下一步行动\n",
            git_cmd
        );
        return (prompt, vec![]);
    }

    let focus = if args.is_empty() {
        "全面审查".to_string()
    } else {
        format!("重点关注：{}", args)
    };

    let prompt = format!(
        "请对以下代码进行严格审查。审查范围：{}。\n\n\
        审查维度：\n\
        1. **正确性** - 逻辑是否正确、有无 bug\n\
        2. **安全性** - 是否有注入、XSS、敏感信息泄露等风险\n\
        3. **性能** - 是否有性能瓶颈或不必要开销\n\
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
        4. 评估改进收益（可读性、性能、可维护性）\n\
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
        1. **时间复杂度** - 算法效率\n\
        2. **空间复杂度** - 内存使用\n\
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
        2. 标题简明（50 字以内）\n\
        3. 正文说明「为什么」而非「做了什么」\n\
        4. 有关联 issue 时标注 Fixes #N\n\
        5. 有破坏性变更时标注 BREAKING CHANGE\n\n\
        先执行 git diff --staged 查看变更，再生成提交信息。",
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
        8. **OWASP Top 10** - 常见漏洞\n\n\
        输出：\n\
        - 按严重级别分类（严重/高/中/低/信息）\n\
        - 每个漏洞包含：位置、描述、修复建议、CWE 编号\n\n\
        {}",
        focus,
        code.unwrap_or("（请指定要检查的代码）")
    );
    (prompt, vec![])
}

// =============================================================================
// 新增模块的命令提示构建
// =============================================================================

fn build_memory_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "列出所有持久化记忆条目，按更新时间倒序排列。".to_string()
    } else {
        let parts: Vec<&str> = args.splitn(2, char::is_whitespace).collect();
        match parts[0] {
            "search" => {
                let query = parts.get(1).copied().unwrap_or("");
                format!("在持久化记忆中搜索：{}", query)
            }
            "add" => {
                let body = parts.get(1).copied().unwrap_or("");
                format!("添加新的持久化记忆条目：{}", body)
            }
            "list" => "列出所有持久化记忆条目".to_string(),
            "delete" => {
                let id = parts.get(1).copied().unwrap_or("");
                format!("删除持久化记忆条目：{}", id)
            }
            _ => format!("持久化记忆操作：{}", args),
        }
    };
    (prompt, vec![])
}

fn build_tasks_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "显示当前任务树（树形结构）".to_string()
    } else {
        let parts: Vec<&str> = args.splitn(2, char::is_whitespace).collect();
        match parts[0] {
            "add" => {
                let body = parts.get(1).copied().unwrap_or("");
                format!("向任务树添加新任务：{}", body)
            }
            "done" => {
                let id = parts.get(1).copied().unwrap_or("");
                format!("将任务标记为完成：{}", id)
            }
            "list" => "列出所有任务（扁平形式）".to_string(),
            "tree" => "以树形结构显示任务".to_string(),
            _ => format!("任务树操作：{}", args),
        }
    };
    (prompt, vec![])
}

fn build_mode_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "显示当前 Agent 模式及所有可用模式：build/plan/compose/review/debug".to_string()
    } else {
        match args.trim() {
            "build" => "切换到 **构建模式**（默认：可读写文件、执行命令）".to_string(),
            "plan" => "切换到 **计划模式**（只读分析：不修改文件、不执行有副作用命令）".to_string(),
            "compose" => {
                "切换到 **组合模式**（specs-driven 工作流：Spec→Plan→Execute→Review→Verify→Merge）"
                    .to_string()
            }
            "review" => "切换到 **审查模式**（代码审查：只读 + 生成评审报告）".to_string(),
            "debug" => "切换到 **调试模式**（系统性诊断：复现→定位→假设→验证→修复）".to_string(),
            other => format!(
                "未知模式 '{}'，可选：build/plan/compose/review/debug",
                other
            ),
        }
    };
    (prompt, vec![])
}

fn build_max_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "请提供要使用 Max Mode 解决的问题。例如：/max 如何优化这个函数的性能？".to_string()
    } else {
        format!(
            "使用 **Max Mode**（并行 best-of-N 推理 + Judge 评选）解决以下问题：\n\n{}\n\n\
             生成 N=3 条独立推理路径，由 Judge 按以下维度评分：\n\
             - 正确性（35%）\n\
             - 完整性（20%）\n\
             - 代码质量（15%）\n\
             - 性能（10%）\n\
             - 可读性（10%）\n\
             - 安全性（10%）\n\
             综合得分最高者为最终方案。",
            args
        )
    };
    (prompt, vec![])
}

fn build_distill_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "分析当前会话的工具调用序列，发现重复工作流模式并提炼为可复用技能。".to_string()
    } else {
        format!(
            "分析会话 {} 的工具调用序列，发现重复工作流并提炼为技能。",
            args
        )
    };
    (prompt, vec![])
}

fn build_compose_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "显示当前 Compose 工作流状态和当前阶段。".to_string()
    } else {
        match args.trim() {
            "spec" => {
                "Compose 阶段：定义规格（title, description, acceptance_criteria, constraints）"
                    .to_string()
            }
            "plan" => "Compose 阶段：基于规格制定计划（拆分任务列表）".to_string(),
            "execute" => "Compose 阶段：按计划逐个执行任务".to_string(),
            "review" => "Compose 阶段：审查执行结果".to_string(),
            "verify" => "Compose 阶段：验证是否满足验收标准".to_string(),
            "merge" => "Compose 阶段：合并到主线".to_string(),
            other => format!(
                "未知 Compose 阶段 '{}'，可选：spec/plan/execute/review/verify/merge",
                other
            ),
        }
    };
    (prompt, vec![])
}

fn build_goal_prompt(args: &str) -> (String, Vec<String>) {
    let prompt = if args.is_empty() {
        "显示当前目标评估状态。".to_string()
    } else {
        let parts: Vec<&str> = args.splitn(2, char::is_whitespace).collect();
        match parts[0] {
            "set" => {
                let body = parts.get(1).copied().unwrap_or("");
                format!("设置目标条件：{}", body)
            }
            "clear" => "清除当前目标条件".to_string(),
            "status" => "显示目标评估状态和评估次数".to_string(),
            _ => format!("目标评估操作：{}", args),
        }
    };
    (prompt, vec![])
}

fn build_verify_prompt(args: &str) -> (String, Vec<String>) {
    let scope = if args.trim().is_empty() {
        "all"
    } else {
        args.trim()
    };
    let prompt = format!(
        "请执行项目质量验证，范围：{}\n\n\
        按以下顺序运行验证命令，逐个报告结果：\n\
        1. **clippy**: `cargo clippy --workspace --all-targets -- -D warnings`\n\
        2. **test**: `cargo test --workspace --lib`\n\
        3. **tsc**: gui/ 或 frontend/ 存在时运行 `npx tsc --noEmit`\n\
        4. **doc**: `cargo doc --workspace --no-deps`（可选，--doc 时运行）\n\n\
        输出格式（Markdown 表格）：\n\
        | 检查项 | 状态 | 警告数 | 错误数 | 耗时 |\n\
        |--------|------|--------|--------|------|\n\n\
        有错误则列出具体位置和修复建议；全部通过则明确输出「✓ 所有质量检查通过」。",
        scope
    );
    (prompt, vec![])
}

/// D4: 构建测试驱动修复循环的提示词
///
/// 此 prompt 作为 agent 的初始指令，告知 agent 即将进入测试驱动修复模式。
/// 实际的测试失败信息由 CLI 层（`execute_test_fix`）在每轮迭代中动态注入。
fn build_test_prompt(args: &str) -> (String, Vec<String>) {
    let max_iterations = if args.trim().is_empty() {
        3
    } else {
        args.trim().parse::<usize>().unwrap_or(3).clamp(1, 10)
    };
    let prompt = format!(
        "即将进入**测试驱动修复循环**（最多 {} 轮）。\n\n\
        流程：\n\
        1. 运行项目测试命令（cargo test / npm test / pytest / go test，自动检测项目类型）\n\
        2. 测试通过则输出「✓ 所有测试通过」并结束\n\
        3. 测试失败则分析原因，定位到具体代码位置\n\
        4. 用 edit_file 等工具修复代码\n\
        5. 重新运行测试验证修复\n\
        6. 循环步骤 2-5 直到全部通过或达到最大轮数\n\n\
        要求：\n\
        - 每轮只修失败测试，不改无关代码\n\
        - 修复后必须重跑测试确认，不要假设成功\n\
        - 同一失败连续 2 轮无法修复时，总结原因并停止\n\
        - 最终输出修复摘要：修复了哪些文件、哪些测试由失败转为通过",
        max_iterations
    );
    (prompt, vec![])
}

fn build_progress_prompt(_args: &str) -> (String, Vec<String>) {
    // R10-DEEP-014 修复：接入 decision_journal 和 file_activity 读取 API。
    // 原实现只生成静态指令文本，从未调用任何读取函数，导致这两个模块的
    // 数据被持续写入但完全无法在 /progress 中查看（只写不读孤岛）。
    // 现在从全局注册表枚举最近活跃会话，把真实的决策摘要和文件活动
    // 嵌入到 prompt 中，让 LLM 基于真实数据生成进度报告。
    use crate::decision_journal;
    use crate::file_activity;

    // ── 1. 找出最近活跃会话（按 modifying_ops 降序，取 top 1）──
    let fa_sessions = file_activity::all_sessions();
    let active_session: Option<String> = if !fa_sessions.is_empty() {
        let mut best: Option<(String, u64)> = None;
        for sid in &fa_sessions {
            let ops = file_activity::modifying_ops_count(sid);
            match &best {
                None => best = Some((sid.clone(), ops)),
                Some((_, b_ops)) if ops > *b_ops => best = Some((sid.clone(), ops)),
                _ => {}
            }
        }
        best.map(|(s, _)| s)
    } else {
        None
    };

    // ── 2. 文件活动摘要（基于 active_session）──
    let file_activity_section = match &active_session {
        None => "*（当前无活跃会话的文件活动记录）*\n".to_string(),
        Some(sid) => {
            let touched = file_activity::touched_files(sid);
            let recent = file_activity::recently_modified(sid, 5);
            let ops = file_activity::modifying_ops_count(sid);
            let mut buf = String::new();
            buf.push_str(&format!("- 活跃会话：`{}`\n", shorten(sid, 16)));
            buf.push_str(&format!("- 修改性操作总数：{}\n", ops));
            buf.push_str(&format!("- 访问过的文件数：{}\n", touched.len()));
            if !recent.is_empty() {
                buf.push_str("- 最近修改的 5 个文件：\n");
                for f in &recent {
                    buf.push_str(&format!("  - {}\n", f));
                }
            } else {
                buf.push_str("- 最近修改的文件：（无）\n");
            }
            buf
        }
    };

    // ── 3. 决策日志摘要（基于 active_session 或所有 sessions）──
    let decision_section = match &active_session {
        None => {
            // 没有 file_activity 数据时，回退到 decision_journal 自身的 sessions
            let dj_sessions = decision_journal::all_sessions();
            if dj_sessions.is_empty() {
                "*（当前无决策日志记录）*\n".to_string()
            } else {
                let mut buf = format!("- 已记录决策的会话数：{}\n", dj_sessions.len());
                let total_entries: usize = dj_sessions
                    .iter()
                    .map(|s| decision_journal::entry_count(s))
                    .sum();
                buf.push_str(&format!("- 决策总条数：{}\n", total_entries));
                buf
            }
        }
        Some(sid) => {
            let count = decision_journal::entry_count(sid);
            if count == 0 {
                format!("- 会话 `{}` 暂无决策记录\n", shorten(sid, 16))
            } else {
                let report = decision_journal::summary_report(sid);
                format!(
                    "- 会话 `{}` 的决策摘要（共 {} 条）：\n```\n{}\n```\n",
                    shorten(sid, 16),
                    count,
                    report
                )
            }
        }
    };

    let prompt = format!(
        "请生成项目进度仪表盘，汇总以下信息：\n\n\
        ## 1. 任务完成情况\n\
        读取 `.sinocode/task_tree.md`（如存在），显示：\n\
        - 总任务数 / 已完成数 / 完成率\n\
        - 当前进行中的任务（InProgress）\n\
        - 下一个待办任务（Pending，按优先级排序）\n\n\
        ## 2. 会话文件活动（实时数据）\n\
        {file_activity_section}\n\
        ## 3. 会话决策日志（实时数据）\n\
        {decision_section}\n\
        ## 4. 持久化记忆\n\
        查询最近 5 条 decision/note 类别记忆条目\n\n\
        ## 5. 最近检查点\n\
        列出最近 3 个检查点的时间、触发原因、涉及文件数\n\n\
        ## 6. Git 状态\n\
        运行 `git status --short` 和 `git log --oneline -5`\n\
        显示未提交文件数与最近提交\n\n\
        ## 7. 下一步建议\n\
        基于以上信息给出 1-3 个后续任务建议",
        file_activity_section = file_activity_section,
        decision_section = decision_section,
    );
    (prompt, vec![".sinocode/task_tree.md".to_string()])
}

/// 将字符串截断到指定长度（用于在 prompt 中显示长 session_id）
fn shorten(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        s
    } else {
        // 注意 UTF-8 字符边界，避免 panic
        let mut end = max_len;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }
}

/// 构建 /cost 命令的提示词（R10-DEEP-013 修复）
///
/// 直接调用 provider_activity 读取 API，将跨 provider 消费账本数据
/// 注入到提示词中，让用户能看到 record_spend 写入的数据。
///
/// - 无参数：显示汇总（今日/本月/总计）
/// - `detail`：显示每 provider 明细
fn build_cost_prompt(args: &str) -> (String, Vec<String>) {
    use sinocode_models::provider_activity;

    let detail_mode = args.trim().eq_ignore_ascii_case("detail")
        || args.trim().eq_ignore_ascii_case("all")
        || args.trim().eq_ignore_ascii_case("verbose");

    // 调用读取 API（修复只写不读孤岛）
    let summary = provider_activity::summary_text();
    let prompt = if detail_mode {
        let entries = provider_activity::all_entries();
        if entries.is_empty() {
            "暂无消费记录（账本为空）。".to_string()
        } else {
            let mut buf = String::new();
            buf.push_str("# 跨 Provider 消费账本（明细）\n\n");
            buf.push_str(&format!("**汇总**：{}\n\n", summary));
            buf.push_str("| Provider | 当日 ($USD) | 当月 ($USD) | 总计 ($USD) | 最后使用 |\n");
            buf.push_str("|----------|-------------:|------------:|------------:|----------|\n");

            // 收集并按 all_time_usd 降序排序
            let mut rows: Vec<(&String, &provider_activity::ProviderActivityEntry)> =
                entries.iter().collect();
            rows.sort_by(|a, b| {
                let sa = a.1.spend.as_ref().map(|s| s.all_time_usd).unwrap_or(0.0);
                let sb = b.1.spend.as_ref().map(|s| s.all_time_usd).unwrap_or(0.0);
                sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
            });

            for (key, entry) in rows {
                let (day, month, all) = match &entry.spend {
                    Some(s) => (s.day_usd, s.month_usd, s.all_time_usd),
                    None => (0.0, 0.0, 0.0),
                };
                let last_used = entry
                    .last_used_unix_secs
                    .map(|secs| {
                        chrono::DateTime::<chrono::Utc>::from_timestamp(secs as i64, 0)
                            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_else(|| format!("{} (s)", secs))
                    })
                    .unwrap_or_else(|| "—".to_string());
                buf.push_str(&format!(
                    "| `{}` | {:.4} | {:.4} | {:.4} | {} |\n",
                    key, day, month, all, last_used
                ));
            }

            buf.push_str("\n> 提示：使用 `/cost` 查看汇总，`/cost detail` 查看明细。\n");
            buf
        }
    } else {
        format!("# 跨 Provider 消费账本\n\n**{}**\n\n> 提示：使用 `/cost detail` 查看每 provider 明细。", summary)
    };

    (prompt, vec![])
}

fn build_diagnostics_prompt(args: &str) -> (String, Vec<String>) {
    let target = if args.is_empty() {
        "整个项目".to_string()
    } else {
        args.to_string()
    };
    let prompt = format!(
        "请使用 check_code 工具对 {} 运行代码诊断检查。\n\n\
        要求：\n\
        1. 自动检测项目类型（Rust/Python/JS/Go）\n\
        2. 报告所有错误和警告\n\
        3. 可修复问题用 check_code 的 fix=true 自动修复\n\
        4. 总结诊断结果，列出关键问题",
        target
    );
    (prompt, vec![])
}

fn build_compact_prompt(args: &str) -> (String, Vec<String>) {
    let additional = if args.trim().is_empty() {
        String::new()
    } else {
        format!("\n\n用户附加压缩指令（必须遵从）：{}", args.trim())
    };
    let prompt = format!(
        "请立即压缩当前会话上下文：\n\n\
         1. 保留最近的用户请求和关键决策\n\
         2. 概括已完成的工作与工具调用结果\n\
         3. 丢弃冗余中间输出和大段代码\n\
         4. 保持压缩后的上下文仍可继续当前任务{}\n\n\
         压缩后简要说明保留的关键信息。",
        additional
    );
    (prompt, vec![])
}

fn build_init_prompt(_args: &str) -> (String, Vec<String>) {
    let prompt = "请分析当前项目并生成 AGENTS.md 项目指令文件。步骤如下：\n\n\
        ## 1. 项目结构分析\n\
        - 读取根目录构建配置（Cargo.toml / package.json / pyproject.toml / go.mod 等）\n\
        - 用 list_dir 工具扫描顶层目录结构（跳过 node_modules / target / .git / dist / build）\n\
        - 识别项目类型（语言/框架/构建系统）\n\
        - 识别测试框架和测试目录位置\n\
        - 识别 lint/format 配置（.eslintrc / clippy / ruff / prettier 等）\n\
        - 识别 CI 配置（.github/workflows / .gitlab-ci.yml 等）\n\n\
        ## 2. 生成 AGENTS.md\n\
        在项目根目录创建 AGENTS.md，包含以下章节：\n\n\
        ```markdown\n\
        # 项目指令\n\n\
        ## 项目概述\n\
        <!-- 一句话描述项目用途和核心技术栈 -->\n\n\
        ## 构建与开发\n\
        <!-- 构建命令、开发服务器启动方式、依赖安装 -->\n\n\
        ## 测试\n\
        <!-- 测试命令、测试框架、测试目录结构 -->\n\n\
        ## 代码质量\n\
        <!-- lint 命令、format 命令、类型检查命令 -->\n\n\
        ## 项目架构\n\
        <!-- 关键目录说明、模块依赖关系、核心入口点 -->\n\n\
        ## 编码规范\n\
        <!-- 命名约定、代码风格、提交信息格式 -->\n\n\
        ## 注意事项\n\
        <!-- 已知陷阱、平台特定问题、性能敏感区域 -->\n\
        ```\n\n\
        ## 3. 要求\n\
        - 所有命令必须可直接复制执行\n\
        - 架构说明基于实际目录结构，不要臆测\n\
        - 多语言/多模块项目分别说明各部分\n\
        - 生成后简要总结项目特点\n"
        .to_string();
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
                SlashCommand::Review => "代码审查（/review diff 审查 Git 变更）",
                SlashCommand::Refactor => "重构建议",
                SlashCommand::Optimize => "性能优化",
                SlashCommand::Commit => "生成提交信息",
                SlashCommand::Security => "安全检查",
                SlashCommand::Memory => {
                    "持久化记忆（CLI：记忆文件管理 show|open|path；GUI：引导模型调用记忆工具）"
                }
                SlashCommand::Tasks => "任务树管理",
                SlashCommand::Mode => "切换 Agent 模式",
                SlashCommand::Max => "Max Mode 并行推理",
                SlashCommand::Distill => "工作流提炼",
                SlashCommand::Compose => "Compose 工作流",
                SlashCommand::Goal => "目标评估",
                SlashCommand::Clear => "清空会话",
                SlashCommand::Save => "保存会话",
                SlashCommand::Export => "导出会话",
                SlashCommand::Rewind => {
                    "回滚到指定检查点（无参/last 回滚最近一个，/rewind list 列出）"
                }
                SlashCommand::Undo => "撤销最近一次写操作",
                SlashCommand::Redo => "重做最近一次被撤销的操作",
                SlashCommand::Verify => "质量验证",
                SlashCommand::Test => {
                    "测试驱动修复循环（运行测试→失败→修复→重试；GUI 端为单次修复提示）"
                }
                SlashCommand::Progress => "进度仪表盘",
                SlashCommand::Capture => "查看真实 token 捕获与沙箱拦截统计",
                SlashCommand::Cost => "查看跨 provider 消费账本",
                SlashCommand::Diagnostics => "代码诊断",
                SlashCommand::Compact => "上下文压缩",
                SlashCommand::Init => {
                    "初始化项目（CLI：本地生成 SINOCODE.md；GUI：由模型生成 AGENTS.md）"
                }
                SlashCommand::Reload => "热重载 hooks/扩展/skills/提示词与项目配置（CLI）",
                SlashCommand::Branch => "在指定可见消息处开分支（保留后缀可切换）",
                SlashCommand::Tree => "查看分支与上下文编辑列表",
                SlashCommand::Checkout => "切换到指定分支（支持前缀匹配）",
                SlashCommand::ContextEdit => "追加式上下文编辑（未来请求生效，原始历史不变）",
                SlashCommand::Runbook => "生成系统变更 runbook（CLI 本地执行；GUI/TUI 暂未接入）",
                SlashCommand::Feedback => "消息级反馈（评分/分类/备注，不进模型历史）",
                SlashCommand::Custom(_) => "",
            };
            (cmd, desc)
        })
        .collect()
}

/// 带分类的命令信息（供前端自动补全展示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub category: String,
}

/// 列出所有可用斜杠命令（含分类）
///
/// 分类：
/// - `prompt`: 代码相关提示命令（Tests/Docs/Fix/Explain/Review/Refactor/Optimize/Commit/Security）
/// - `workflow`: 工作流管理命令（Memory/Tasks/Distill/Compose/Goal）
/// - `mode`: 模式切换命令（Mode/Max）
/// - `utility`: 实用操作命令（Clear/Save/Export）
pub fn list_commands_with_category() -> Vec<CommandInfo> {
    list_commands()
        .into_iter()
        .filter_map(|(cmd, desc)| {
            if desc.is_empty() {
                return None;
            }
            let category = match &cmd {
                SlashCommand::Tests
                | SlashCommand::Docs
                | SlashCommand::Fix
                | SlashCommand::Explain
                | SlashCommand::Review
                | SlashCommand::Refactor
                | SlashCommand::Optimize
                | SlashCommand::Commit
                | SlashCommand::Security => "prompt",
                SlashCommand::Memory
                | SlashCommand::Tasks
                | SlashCommand::Distill
                | SlashCommand::Compose
                | SlashCommand::Goal => "workflow",
                SlashCommand::Mode | SlashCommand::Max => "mode",
                SlashCommand::Clear | SlashCommand::Save | SlashCommand::Export => "utility",
                SlashCommand::Rewind | SlashCommand::Undo | SlashCommand::Redo => "utility",
                SlashCommand::Verify
                | SlashCommand::Test
                | SlashCommand::Progress
                | SlashCommand::Capture
                | SlashCommand::Cost
                | SlashCommand::Diagnostics => "workflow",
                SlashCommand::Compact => "utility",
                SlashCommand::Init => "utility",
                SlashCommand::Reload => "utility",
                SlashCommand::Branch
                | SlashCommand::Tree
                | SlashCommand::Checkout
                | SlashCommand::ContextEdit => "utility",
                SlashCommand::Runbook => "utility",
                SlashCommand::Feedback => "utility",
                SlashCommand::Custom(_) => return None,
            };
            Some(CommandInfo {
                name: cmd.name().to_string(),
                description: desc.to_string(),
                category: category.to_string(),
            })
        })
        .collect()
}

/// 返回所有「候选命令名」（不含前导 `/`）的集合。
///
/// 合并两类来源，保证 `suggest_command` 的纠错面与 `/help` 实际可用命令一致：
/// - 核心枚举命令（`SlashCommand::name()`，与 GUI 自动补全等源）；
/// - CLI 专属字面量命令（`/exit`、`/q`、`/model`、`/plan` 等不进核心枚举的）。
fn candidate_command_names() -> std::collections::HashSet<String> {
    let mut set: std::collections::HashSet<String> = SlashCommand::builtin_commands()
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    // CLI 专属命令（与 slash/mod.rs 的 match 分支及 /help 文案保持一致）
    for extra in [
        "exit",
        "quit",
        "q",
        "help",
        "h",
        "?",
        "model",
        "models",
        "mode",
        "plan",
        "approve",
        "reject",
        "showplan",
        "resume",
        "ambient",
        "recap",
        "think",
        "fast",
        "normal",
        "high",
        "ultra",
        "review",
        "simplify",
        "init",
        "status",
        "checkpoints",
        "sessions",
        "preview",
        "schedule",
        "loop",
        "task-graph",
        "style",
        "batch",
        "context",
        "tools-audit",
        "agents",
        "agent",
        "plugin",
        "permissions",
        "memory",
        "hooks",
        "mcp",
        "trust",
        "history",
    ] {
        set.insert(extra.to_string());
    }
    set
}

/// 计算两个字符串的受限 Damerau-Levenshtein（OSA）距离。
///
/// 在普通 Levenshtein（插入/删除/替换各计 1）基础上，额外允许一次
/// 「相邻字符交换」只计 1 次编辑，这样 `eixt`↔`exit`、`looop`↔`loop` 这类
/// 常见手误能被识别和纠正。取 `char` 维度以确保对 Unicode 正确。
fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            let sub = d[i - 1][j - 1] + cost;
            let ins = d[i][j - 1] + 1;
            let del = d[i - 1][j] + 1;
            let mut dist = sub.min(ins).min(del);
            // 相邻交换：a[i-1] 与 a[i-2] 被 b[j-2] 与 b[j-1] 对调
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                let trans = d[i - 2][j - 2] + 1;
                dist = dist.min(trans);
            }
            d[i][j] = dist;
        }
    }
    d[n][m]
}

/// 用户输入了未知斜杠命令时，给出最可能的正确命令（含前导 `/`）。
///
/// 适用于「命令级容错」：例如 `/eixt` → `Some("/exit")`、`/clera` → `Some("/clear")`。
/// 超过两处编辑差异（或输入过短）时返回 `None`，避免乱猜。
///
/// `typed` 可带或不带前导 `/`，大小写不敏感；函数只建议命中的候选，
/// 不会建议用户已输入的内容本身。
pub fn suggest_command(typed: &str) -> Option<String> {
    let raw = typed.trim().trim_start_matches('/');
    let normalized: String = raw.to_lowercase();
    if normalized.len() < 2 {
        return None;
    }
    let candidates = candidate_command_names();
    if candidates.contains(&normalized) {
        // 命中已知命令（无视大小写）。
        // 原样已是规范小写写法（如 /exit）→ 不算拼错，不提示；
        // 只是大小写写错（如 /EXIT、/Help）→ 提示规范写法。
        if !raw.chars().any(|c| c.is_uppercase()) {
            return None;
        }
        return Some(format!("/{}", normalized));
    }
    // 阈值：短命令（≤6 字符，如 exit/q/clear）容忍 2 处差异；
    // 较长命令容忍 3 处，避免拼写残半也强行纠错。
    let threshold = if normalized.len() <= 6 { 2 } else { 3 };
    let mut best: Option<(usize, String)> = None;
    for cand in &candidates {
        let dist = damerau_levenshtein(&normalized, cand);
        if dist == 0 || dist > threshold {
            continue;
        }
        let replace = match &best {
            None => true,
            Some((bd, bn)) => {
                if dist < *bd {
                    true
                } else if dist == *bd {
                    // 距离相等：确定性 tie-break——更短优先，再字典序更小
                    cand.len() < bn.len() || (cand.len() == bn.len() && cand < bn)
                } else {
                    false
                }
            }
        };
        if replace {
            best = Some((dist, cand.clone()));
        }
    }
    best.map(|(_, name)| format!("/{}", name))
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
    fn test_parse_test_command() {
        // D4: /test 独立于 /tests，指向测试驱动修复循环
        let (cmd, args) = SlashCommand::parse("/test").unwrap();
        assert_eq!(cmd, SlashCommand::Test);
        assert_eq!(args, "");
    }

    #[test]
    fn test_parse_test_with_iterations() {
        let (cmd, args) = SlashCommand::parse("/test 5").unwrap();
        assert_eq!(cmd, SlashCommand::Test);
        assert_eq!(args, "5");
    }

    #[test]
    fn test_parse_testfix_alias() {
        let (cmd, _) = SlashCommand::parse("/testfix").unwrap();
        assert_eq!(cmd, SlashCommand::Test);
    }

    #[test]
    fn test_build_test_prompt() {
        let result = build_test_prompt("");
        assert!(result.0.contains("测试驱动修复循环"));
        assert!(result.0.contains("最多 3 轮"));
        assert!(result.1.is_empty());
    }

    #[test]
    fn test_build_test_prompt_custom_iterations() {
        let result = build_test_prompt("5");
        assert!(result.0.contains("最多 5 轮"));
    }

    #[test]
    fn test_build_test_prompt_invalid_iterations_falls_back() {
        let result = build_test_prompt("abc");
        assert!(result.0.contains("最多 3 轮"));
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
    fn test_parse_reload_command() {
        let (cmd, args) = SlashCommand::parse("/reload").unwrap();
        assert_eq!(cmd, SlashCommand::Reload);
        assert!(args.is_empty());
        // 别名与大小写
        let (cmd_alias, _) = SlashCommand::parse("/ReFrEsH").unwrap();
        assert_eq!(cmd_alias, SlashCommand::Reload);
        // 命令清单、纠错候选与 /help 必须同步可见
        assert_eq!(cmd.name(), "reload");
        assert!(cmd.description().contains("热重载"));
        assert!(SlashCommand::builtin_commands().contains(&SlashCommand::Reload));
        assert!(candidate_command_names().contains("reload"));
    }

    #[test]
    fn test_parse_runbook_command() {
        let (cmd, args) = SlashCommand::parse("/runbook").unwrap();
        assert_eq!(cmd, SlashCommand::Runbook);
        assert!(args.is_empty());
        // 大小写不敏感，且命令面（名称/描述/清单/分类/补全候选）必须同步可见
        let (cmd_upper, _) = SlashCommand::parse("/RUNBOOK").unwrap();
        assert_eq!(cmd_upper, SlashCommand::Runbook);
        assert_eq!(cmd.name(), "runbook");
        assert!(cmd.description().contains("runbook"));
        assert!(SlashCommand::builtin_commands().contains(&SlashCommand::Runbook));
        assert!(candidate_command_names().contains("runbook"));
        let info = list_commands_with_category()
            .into_iter()
            .find(|c| c.name == "runbook")
            .expect("runbook 必须进入带分类的命令清单");
        assert_eq!(info.category, "utility");
    }

    #[test]
    fn test_parse_aliases() {
        // D4: /test 现在指向 Test（测试驱动修复循环），不再是 Tests 的别名
        let (cmd, _) = SlashCommand::parse("/test").unwrap();
        assert_eq!(cmd, SlashCommand::Test);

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
        // 30 个既有命令 + P4 的 branch/tree/checkout/context-edit + P0 的 capture
        // + E6 的 runbook + 消息级反馈的 feedback
        assert_eq!(cmds.len(), 37);
        assert!(cmds.contains(&SlashCommand::Tests));
        assert!(cmds.contains(&SlashCommand::Docs));
        assert!(cmds.contains(&SlashCommand::Fix));
        assert!(cmds.contains(&SlashCommand::Explain));
        assert!(cmds.contains(&SlashCommand::Review));
        assert!(cmds.contains(&SlashCommand::Commit));
        assert!(cmds.contains(&SlashCommand::Security));
        assert!(cmds.contains(&SlashCommand::Clear));
        assert!(cmds.contains(&SlashCommand::Save));
        assert!(cmds.contains(&SlashCommand::Export));
        assert!(cmds.contains(&SlashCommand::Diagnostics));
        assert!(cmds.contains(&SlashCommand::Compact));
        assert!(cmds.contains(&SlashCommand::Branch));
        assert!(cmds.contains(&SlashCommand::Tree));
        assert!(cmds.contains(&SlashCommand::Checkout));
        assert!(cmds.contains(&SlashCommand::ContextEdit));
    }

    #[test]
    fn test_build_tests_prompt() {
        let result = build_prompt(
            &SlashCommand::Tests,
            "jest",
            Some("function add(a, b) { return a + b; }"),
        );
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
        let result = build_prompt(
            &SlashCommand::Fix,
            "panic: index out of bounds",
            Some("code here"),
        );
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
    fn test_build_review_prompt_diff() {
        let result = build_prompt(&SlashCommand::Review, "diff", None);
        assert!(result.prompt.contains("git diff"));
        assert!(result.prompt.contains("Git 变更"));
        assert!(!result.prompt.contains("请指定要审查的代码"));
    }

    #[test]
    fn test_build_review_prompt_diff_staged() {
        let result = build_prompt(&SlashCommand::Review, "diff --staged", None);
        assert!(result.prompt.contains("git diff --cached"));
    }

    #[test]
    fn test_build_review_prompt_diff_commit() {
        let result = build_prompt(&SlashCommand::Review, "diff HEAD~1", None);
        assert!(result.prompt.contains("git diff HEAD~1"));
    }

    #[test]
    fn test_build_review_prompt_non_diff_focus() {
        let result = build_prompt(&SlashCommand::Review, "security", None);
        assert!(result.prompt.contains("重点关注：security"));
        assert!(!result.prompt.contains("git diff"));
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
        // 30 个既有命令 + P4 的 branch/tree/checkout/context-edit + P0 的 capture
        // + E6 的 runbook + 消息级反馈的 feedback
        assert_eq!(cmds.len(), 37);
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Tests));
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Clear));
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Save));
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Export));
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Diagnostics));
        assert!(cmds.iter().any(|(c, _)| *c == SlashCommand::Compact));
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

    #[test]
    fn test_parse_memory_command() {
        let (cmd, args) = SlashCommand::parse("/memory search 架构").unwrap();
        assert_eq!(cmd, SlashCommand::Memory);
        assert_eq!(args, "search 架构");
    }

    #[test]
    fn test_parse_memory_alias_mem() {
        let (cmd, _) = SlashCommand::parse("/mem list").unwrap();
        assert_eq!(cmd, SlashCommand::Memory);
    }

    #[test]
    fn test_parse_tasks_command() {
        let (cmd, args) = SlashCommand::parse("/tasks add 新任务").unwrap();
        assert_eq!(cmd, SlashCommand::Tasks);
        assert_eq!(args, "add 新任务");
    }

    #[test]
    fn test_parse_tasks_alias_todo() {
        let (cmd, _) = SlashCommand::parse("/todo list").unwrap();
        assert_eq!(cmd, SlashCommand::Tasks);
    }

    #[test]
    fn test_parse_mode_command() {
        let (cmd, args) = SlashCommand::parse("/mode plan").unwrap();
        assert_eq!(cmd, SlashCommand::Mode);
        assert_eq!(args, "plan");
    }

    #[test]
    fn test_parse_max_command() {
        let (cmd, args) = SlashCommand::parse("/max 如何优化性能").unwrap();
        assert_eq!(cmd, SlashCommand::Max);
        assert_eq!(args, "如何优化性能");
    }

    #[test]
    fn test_parse_distill_command() {
        let (cmd, _) = SlashCommand::parse("/distill").unwrap();
        assert_eq!(cmd, SlashCommand::Distill);
    }

    #[test]
    fn test_parse_init_command() {
        let (cmd, args) = SlashCommand::parse("/init").unwrap();
        assert_eq!(cmd, SlashCommand::Init);
        assert_eq!(args, "");
    }

    #[test]
    fn test_parse_init_alias() {
        let (cmd, _) = SlashCommand::parse("/initialize").unwrap();
        assert_eq!(cmd, SlashCommand::Init);
    }

    #[test]
    fn test_build_init_prompt() {
        let (prompt, files) = build_init_prompt("");
        assert!(prompt.contains("AGENTS.md"));
        assert!(prompt.contains("项目结构分析"));
        assert!(prompt.contains("构建与开发"));
        assert!(prompt.contains("测试"));
        assert!(files.is_empty());
    }

    #[test]
    fn test_parse_compose_command() {
        let (cmd, args) = SlashCommand::parse("/compose spec").unwrap();
        assert_eq!(cmd, SlashCommand::Compose);
        assert_eq!(args, "spec");
    }

    #[test]
    fn test_parse_goal_command() {
        let (cmd, args) = SlashCommand::parse("/goal set 测试通过").unwrap();
        assert_eq!(cmd, SlashCommand::Goal);
        assert_eq!(args, "set 测试通过");
    }

    #[test]
    fn test_builtin_commands_includes_new() {
        let cmds = SlashCommand::builtin_commands();
        assert!(cmds.contains(&SlashCommand::Memory));
        assert!(cmds.contains(&SlashCommand::Tasks));
        assert!(cmds.contains(&SlashCommand::Mode));
        assert!(cmds.contains(&SlashCommand::Max));
        assert!(cmds.contains(&SlashCommand::Distill));
        assert!(cmds.contains(&SlashCommand::Compose));
        assert!(cmds.contains(&SlashCommand::Goal));
        assert!(cmds.contains(&SlashCommand::Clear));
        assert!(cmds.contains(&SlashCommand::Save));
        assert!(cmds.contains(&SlashCommand::Export));
        assert!(cmds.contains(&SlashCommand::Diagnostics));
        assert!(cmds.contains(&SlashCommand::Compact));
        // P4 运行时条目树
        assert!(cmds.contains(&SlashCommand::Branch));
        assert!(cmds.contains(&SlashCommand::Tree));
        assert!(cmds.contains(&SlashCommand::Checkout));
        assert!(cmds.contains(&SlashCommand::ContextEdit));
        assert!(cmds.contains(&SlashCommand::Runbook));
        assert!(cmds.contains(&SlashCommand::Feedback));
        assert_eq!(cmds.len(), 37);
    }

    #[test]
    fn test_list_commands_includes_new() {
        let cmds = list_commands();
        let names: Vec<&str> = cmds.iter().map(|(c, _)| c.name()).collect();
        assert!(names.contains(&"memory"));
        assert!(names.contains(&"tasks"));
        assert!(names.contains(&"mode"));
        assert!(names.contains(&"max"));
        assert!(names.contains(&"distill"));
        assert!(names.contains(&"compose"));
        assert!(names.contains(&"goal"));
    }

    #[test]
    fn test_build_memory_prompt_search() {
        let (prompt, _) = build_memory_prompt("search 架构决策");
        assert!(prompt.contains("架构决策"));
    }

    #[test]
    fn test_build_memory_prompt_list() {
        let (prompt, _) = build_memory_prompt("list");
        assert!(prompt.contains("列出"));
    }

    #[test]
    fn test_build_tasks_prompt_add() {
        let (prompt, _) = build_tasks_prompt("add 实现登录功能");
        assert!(prompt.contains("实现登录功能"));
    }

    #[test]
    fn test_build_mode_prompt_build() {
        let (prompt, _) = build_mode_prompt("build");
        assert!(prompt.contains("构建模式"));
    }

    #[test]
    fn test_build_mode_prompt_unknown() {
        let (prompt, _) = build_mode_prompt("unknown");
        assert!(prompt.contains("未知模式"));
    }

    #[test]
    fn test_build_max_prompt_with_question() {
        let (prompt, _) = build_max_prompt("如何修复这个 bug");
        assert!(prompt.contains("如何修复这个 bug"));
        assert!(prompt.contains("Max Mode"));
        assert!(prompt.contains("正确性"));
    }

    #[test]
    fn test_build_max_prompt_empty() {
        let (prompt, _) = build_max_prompt("");
        assert!(prompt.contains("请提供"));
    }

    #[test]
    fn test_build_compose_prompt_phases() {
        let (prompt, _) = build_compose_prompt("spec");
        assert!(prompt.contains("规格"));
        let (prompt, _) = build_compose_prompt("verify");
        assert!(prompt.contains("验证"));
    }

    #[test]
    fn test_build_goal_prompt_set() {
        let (prompt, _) = build_goal_prompt("set 所有测试通过");
        assert!(prompt.contains("所有测试通过"));
    }

    #[test]
    fn test_parse_verify_command() {
        let (cmd, args) = SlashCommand::parse("/verify").unwrap();
        assert_eq!(cmd, SlashCommand::Verify);
        assert_eq!(args, "");

        let (cmd, args) = SlashCommand::parse("/check clippy").unwrap();
        assert_eq!(cmd, SlashCommand::Verify);
        assert_eq!(args, "clippy");
    }

    #[test]
    fn test_parse_progress_command() {
        let (cmd, args) = SlashCommand::parse("/progress").unwrap();
        assert_eq!(cmd, SlashCommand::Progress);
        assert_eq!(args, "");

        let (cmd, _) = SlashCommand::parse("/status").unwrap();
        assert_eq!(cmd, SlashCommand::Progress);
    }

    #[test]
    fn test_build_verify_prompt() {
        let (prompt, files) = build_verify_prompt("");
        assert!(prompt.contains("clippy"));
        assert!(prompt.contains("test"));
        assert!(prompt.contains("tsc"));
        assert!(prompt.contains("doc"));
        assert!(prompt.contains("质量验证"));
        assert!(files.is_empty());

        // 带参数
        let (prompt, _) = build_verify_prompt("clippy");
        assert!(prompt.contains("clippy"));
    }

    #[test]
    fn test_build_progress_prompt() {
        let (prompt, files) = build_progress_prompt("");
        assert!(prompt.contains("任务完成情况"));
        assert!(prompt.contains("Git 状态"));
        assert!(prompt.contains("下一步建议"));
        // R10-DEEP-014: /progress 现在接入 decision_journal/file_activity 读取 API，
        // prompt 中应包含"文件活动"和"决策日志"两个实时数据章节
        assert!(prompt.contains("文件活动"));
        assert!(prompt.contains("决策日志"));
        assert!(prompt.contains("检查点"));
        assert!(!files.is_empty());
        assert!(files.contains(&".sinocode/task_tree.md".to_string()));
    }

    #[test]
    fn test_build_progress_prompt_includes_realtime_data() {
        // R10-DEEP-014: 验证 /progress 接入了 file_activity 和 decision_journal 读取 API
        // 即使注册表为空，prompt 也应包含"无活跃会话"或"无决策日志记录"等回退文案，
        // 而不是只显示静态指令文本。
        let (prompt, _) = build_progress_prompt("");
        let has_realtime_section = prompt.contains("无活跃会话")
            || prompt.contains("活跃会话")
            || prompt.contains("修改性操作总数");
        assert!(
            has_realtime_section,
            "progress prompt 应包含 file_activity 实时数据，实际: {}",
            prompt
        );

        let has_decision_section = prompt.contains("无决策日志")
            || prompt.contains("决策摘要")
            || prompt.contains("决策总条数")
            || prompt.contains("暂无决策记录");
        assert!(
            has_decision_section,
            "progress prompt 应包含 decision_journal 实时数据，实际: {}",
            prompt
        );
    }

    #[test]
    fn test_parse_cost_command() {
        // 无参数 → 汇总模式
        let (cmd, args) = SlashCommand::parse("/cost").unwrap();
        assert_eq!(cmd, SlashCommand::Cost);
        assert_eq!(args, "");

        // 别名 spend
        let (cmd, _) = SlashCommand::parse("/spend").unwrap();
        assert_eq!(cmd, SlashCommand::Cost);

        // 别名 spending
        let (cmd, _) = SlashCommand::parse("/spending").unwrap();
        assert_eq!(cmd, SlashCommand::Cost);

        // detail 参数 → 明细模式
        let (cmd, args) = SlashCommand::parse("/cost detail").unwrap();
        assert_eq!(cmd, SlashCommand::Cost);
        assert_eq!(args, "detail");
    }

    #[test]
    fn test_build_cost_prompt_summary_mode() {
        // 汇总模式：返回的提示词应包含"消费账本"标题
        let (prompt, files) = build_cost_prompt("");
        assert!(prompt.contains("消费账本"));
        // 不应包含明细表格表头
        assert!(!prompt.contains("| Provider |"));
        assert!(files.is_empty());
    }

    #[test]
    fn test_build_cost_prompt_detail_mode() {
        // 明细模式：返回的提示词应触发明细分支。
        // 账本可能为空（生产环境无 SINOCODE_HOME 隔离），此时返回"暂无消费记录"；
        // 账本非空时返回带 | Provider | 表头的表格。两种情况都视为合法。
        // 此测试主要验证 detail/all/DETAIL 别名能进入明细分支（不被汇总分支吞掉）。
        for arg in ["detail", "DETAIL", "all", "verbose"] {
            let (prompt, _) = build_cost_prompt(arg);
            let is_detail_branch =
                prompt.contains("| Provider |") || prompt.contains("暂无消费记录");
            assert!(
                is_detail_branch,
                "参数 `{}` 应触发明细分支，实际 prompt: {}",
                arg, prompt
            );
            // 明细分支的两种结果都不应包含汇总模式的提示文案
            assert!(
                !prompt.contains("使用 `/cost detail` 查看每 provider 明细"),
                "参数 `{}` 不应进入汇总分支",
                arg
            );
        }

        // 汇总模式：无参数时应进入汇总分支
        let (prompt_summary, _) = build_cost_prompt("");
        assert!(
            prompt_summary.contains("使用 `/cost detail` 查看每 provider 明细"),
            "空参数应进入汇总分支，实际 prompt: {}",
            prompt_summary
        );
    }

    #[test]
    fn test_cost_command_in_builtin_list() {
        let builtins = SlashCommand::builtin_commands();
        assert!(
            builtins.contains(&SlashCommand::Cost),
            "Cost 命令应出现在 builtin_commands 列表中"
        );
    }

    #[test]
    fn test_cost_command_name_and_description() {
        assert_eq!(SlashCommand::Cost.name(), "cost");
        assert!(SlashCommand::Cost.description().contains("消费"));
    }

    #[test]
    fn test_cost_command_category() {
        let cmds = list_commands_with_category();
        let cost_cmd = cmds
            .iter()
            .find(|c| c.name == "cost")
            .expect("cost 命令应出现在分类列表中");
        assert_eq!(cost_cmd.category, "workflow");
    }

    #[test]
    fn test_parse_rewind_command() {
        let (cmd, args) = SlashCommand::parse("/rewind").unwrap();
        assert_eq!(cmd, SlashCommand::Rewind);
        assert_eq!(args, "");

        let (cmd, args) = SlashCommand::parse("/rewind 2").unwrap();
        assert_eq!(cmd, SlashCommand::Rewind);
        assert_eq!(args, "2");
    }

    #[test]
    fn test_parse_rewind_alias_rollback() {
        let (cmd, _) = SlashCommand::parse("/rollback").unwrap();
        assert_eq!(cmd, SlashCommand::Rewind);
    }

    #[test]
    fn test_parse_undo_command() {
        let (cmd, args) = SlashCommand::parse("/undo").unwrap();
        assert_eq!(cmd, SlashCommand::Undo);
        assert_eq!(args, "");
    }

    #[test]
    fn test_parse_redo_command() {
        let (cmd, args) = SlashCommand::parse("/redo").unwrap();
        assert_eq!(cmd, SlashCommand::Redo);
        assert_eq!(args, "");
    }

    #[test]
    fn test_builtin_commands_includes_rewind_undo_redo() {
        let cmds = SlashCommand::builtin_commands();
        assert!(cmds.contains(&SlashCommand::Rewind));
        assert!(cmds.contains(&SlashCommand::Undo));
        assert!(cmds.contains(&SlashCommand::Redo));
    }

    #[test]
    fn test_rewind_undo_redo_name_description() {
        assert_eq!(SlashCommand::Rewind.name(), "rewind");
        assert_eq!(SlashCommand::Undo.name(), "undo");
        assert_eq!(SlashCommand::Redo.name(), "redo");
        assert!(!SlashCommand::Rewind.description().is_empty());
        assert!(!SlashCommand::Undo.description().is_empty());
        assert!(!SlashCommand::Redo.description().is_empty());
    }

    #[test]
    fn test_rewind_undo_redo_display() {
        assert_eq!(SlashCommand::Rewind.to_string(), "/rewind");
        assert_eq!(SlashCommand::Undo.to_string(), "/undo");
        assert_eq!(SlashCommand::Redo.to_string(), "/redo");
    }

    #[test]
    fn test_list_commands_with_category_includes_rewind_undo_redo() {
        let cmds = list_commands_with_category();
        let names: Vec<&str> = cmds.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"rewind"));
        assert!(names.contains(&"undo"));
        assert!(names.contains(&"redo"));
        // 验证分类为 utility
        for cmd in &cmds {
            if cmd.name == "rewind" || cmd.name == "undo" || cmd.name == "redo" {
                assert_eq!(cmd.category, "utility");
            }
        }
    }

    #[test]
    fn test_suggest_command_transposition() {
        // 相邻字符交换（ei↔ie）应被纠正为 /exit
        assert_eq!(suggest_command("/eixt"), Some("/exit".to_string()));
        assert_eq!(suggest_command("eixt"), Some("/exit".to_string()));
    }

    #[test]
    fn test_suggest_command_single_delete() {
        assert_eq!(suggest_command("/exi"), Some("/exit".to_string()));
        assert_eq!(suggest_command("/clera"), Some("/clear".to_string()));
    }

    #[test]
    fn test_suggest_command_case_insensitive() {
        assert_eq!(suggest_command("/EXIT"), Some("/exit".to_string()));
        assert_eq!(suggest_command("/Clear"), Some("/clear".to_string()));
    }

    #[test]
    fn test_suggest_command_exact_no_suggestion() {
        // 精确命中已知命令不应给出「你是要输入」提示
        assert_eq!(suggest_command("/exit"), None);
        assert_eq!(suggest_command("/clear"), None);
    }

    #[test]
    fn test_suggest_command_too_different() {
        assert_eq!(suggest_command("/xyzqwert"), None);
        assert_eq!(suggest_command("/z"), None);
        assert_eq!(suggest_command(""), None);
    }

    #[test]
    fn test_suggest_command_longer_command() {
        assert_eq!(
            suggest_command("/diagostics"),
            Some("/diagnostics".to_string())
        );
    }
}
