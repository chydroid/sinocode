// =============================================================================
// SinoCode TUI - 斜杠命令目录与处理器
// =============================================================================
// 对标 Pi `core/slash-commands.ts` 与 Claude Code 的 TUI 命令面：
//
// 1. **单一事实源**：命令名、别名、分类、描述、用法集中在 [`COMMANDS`]，
//    `/help`、Tab 补全、分发三处共用同一张表——新增命令不会再出现
//    「补全里有、help 里没有、按下去没反应」的三份真相。
// 2. **本地优先**：能本地完成的（会话保存/恢复、撤销、权限、信任、诊断、
//    上下文统计、推理强度）直接执行，不把命令文本污染进模型上下文。
// 3. **异步不阻塞 UI**：会话读写、检查点、撤销/重做等放到 tokio 任务，
//    结果通过 `AppEvent::CommandNotice` / `SessionLoaded` 回送主循环。
// 4. **需要 CLI 基础设施的命令给出精确指引**（导入/分享/登录/IDE 等），
//    而不是笼统的「暂不支持」。
// =============================================================================

use super::*;
use chrono::Utc;
use sinocode_core::session_store::{SessionData, SessionStore};
use sinocode_core::slash_commands::{build_prompt, suggest_command, SlashCommand as SC};
use std::future::Future;
use std::path::{Path, PathBuf};

// =============================================================================
// 命令目录
// =============================================================================

/// 命令分类（/help 分组与展示顺序）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Category {
    Session,
    Model,
    Context,
    Workspace,
    Config,
    Task,
    Info,
}

impl Category {
    fn label(self) -> &'static str {
        match self {
            Self::Session => "会话与历史",
            Self::Model => "模型与推理",
            Self::Context => "上下文与输出",
            Self::Workspace => "工作区与安全",
            Self::Config => "配置与诊断",
            Self::Task => "任务（发给模型执行）",
            Self::Info => "信息与帮助",
        }
    }

    const ORDER: [Self; 7] = [
        Self::Session,
        Self::Model,
        Self::Context,
        Self::Workspace,
        Self::Config,
        Self::Task,
        Self::Info,
    ];
}

/// 命令执行方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandKind {
    /// TUI 本地直接执行
    Local,
    /// 构造提示词交给模型
    Prompt,
    /// 需要 CLI / 外部基础设施，给出精确指引
    Guidance,
}

/// 一条命令的静态描述
#[derive(Debug, Clone, Copy)]
pub(super) struct CommandSpec {
    /// 规范名（不含前导 `/`）
    pub name: &'static str,
    /// 别名（不含前导 `/`）
    pub aliases: &'static [&'static str],
    pub category: Category,
    pub description: &'static str,
    /// 用法示例（含参数占位）
    pub usage: &'static str,
    pub kind: CommandKind,
}

const fn cmd(
    name: &'static str,
    aliases: &'static [&'static str],
    category: Category,
    description: &'static str,
    usage: &'static str,
    kind: CommandKind,
) -> CommandSpec {
    CommandSpec {
        name,
        aliases,
        category,
        description,
        usage,
        kind,
    }
}

/// 全部 TUI 斜杠命令（顺序即 /help 展示顺序）
pub(super) const COMMANDS: &[CommandSpec] = &[
    // ── 会话与历史 ──────────────────────────────────────────────
    cmd(
        "help",
        &["h", "?"],
        Category::Info,
        "显示命令帮助；/help <命令> 查看详细用法",
        "help [命令]",
        CommandKind::Local,
    ),
    cmd(
        "clear",
        &["cls", "reset"],
        Category::Session,
        "清空当前对话上下文（不删除磁盘会话）",
        "clear",
        CommandKind::Local,
    ),
    cmd(
        "new",
        &["fresh"],
        Category::Session,
        "清空对话并开始新会话（下次 /save 生成新 ID）",
        "new",
        CommandKind::Local,
    ),
    cmd(
        "save",
        &["persist"],
        Category::Session,
        "保存当前会话到 ~/.sinocode/sessions/",
        "save [标题]",
        CommandKind::Local,
    ),
    cmd(
        "export",
        &["dump"],
        Category::Session,
        "导出会话为 Markdown/JSON/JSONL 文件",
        "export [路径.md|.json|.jsonl]",
        CommandKind::Local,
    ),
    cmd(
        "sessions",
        &["session-list"],
        Category::Session,
        "列出已保存的会话（最近更新在前）",
        "sessions [数量]",
        CommandKind::Local,
    ),
    cmd(
        "resume",
        &["load"],
        Category::Session,
        "恢复历史会话到当前 TUI（无参打开选择器，↑↓/数字/回车选中，直接回车即载入最近一条）",
        "resume [会话ID|last]",
        CommandKind::Local,
    ),
    cmd(
        "session",
        &["info"],
        Category::Session,
        "显示当前会话 ID、标题、消息数与项目根",
        "session",
        CommandKind::Local,
    ),
    cmd(
        "name",
        &["title", "rename"],
        Category::Session,
        "设置会话标题（随 /save 持久化）",
        "name <标题>",
        CommandKind::Local,
    ),
    cmd(
        "fork",
        &["clone"],
        Category::Session,
        "从当前对话派生一个新会话（保留源会话）",
        "fork [标题]",
        CommandKind::Local,
    ),
    cmd(
        "tree",
        &["session-tree"],
        Category::Session,
        "以树形列出会话分支（父子关系）",
        "tree",
        CommandKind::Local,
    ),
    cmd(
        "undo",
        &[],
        Category::Session,
        "撤销最近一次写文件操作",
        "undo",
        CommandKind::Local,
    ),
    cmd(
        "redo",
        &[],
        Category::Session,
        "重做最近一次被撤销的写文件操作",
        "redo",
        CommandKind::Local,
    ),
    cmd(
        "checkpoints",
        &["checkpoint"],
        Category::Session,
        "列出文件检查点",
        "checkpoints",
        CommandKind::Local,
    ),
    cmd(
        "rewind",
        &["rollback"],
        Category::Session,
        "回滚文件到指定检查点（并尽量恢复对话快照）",
        "rewind [last|检查点ID|list]",
        CommandKind::Local,
    ),
    cmd(
        "compact",
        &["compress"],
        Category::Session,
        "压缩当前上下文（由模型生成摘要）",
        "compact [保留轮数]",
        CommandKind::Prompt,
    ),
    cmd(
        "import",
        &[],
        Category::Session,
        "导入 JSONL 会话（需 CLI）",
        "import <文件.jsonl>",
        CommandKind::Guidance,
    ),
    cmd(
        "share",
        &[],
        Category::Session,
        "分享会话（需 CLI / 分享服务）",
        "share",
        CommandKind::Guidance,
    ),
    cmd(
        "quit",
        &["exit", "q"],
        Category::Session,
        "退出 TUI",
        "quit",
        CommandKind::Local,
    ),
    // ── 模型与推理 ──────────────────────────────────────────────
    cmd(
        "model",
        &[],
        Category::Model,
        "切换模型；无参数时列出可用模型",
        "model [模型名]",
        CommandKind::Local,
    ),
    cmd(
        "models",
        &["scoped-models", "model-list"],
        Category::Model,
        "列出当前 provider 的可用模型",
        "models",
        CommandKind::Local,
    ),
    cmd(
        "think",
        &["thinking"],
        Category::Model,
        "查看/设置推理强度（none|minimal|low|medium|high|xhigh|max）",
        "think [级别]",
        CommandKind::Local,
    ),
    cmd(
        "fast",
        &[],
        Category::Model,
        "快速模式：推理强度 low",
        "fast",
        CommandKind::Local,
    ),
    cmd(
        "normal",
        &[],
        Category::Model,
        "标准模式：推理强度 medium",
        "normal",
        CommandKind::Local,
    ),
    cmd(
        "high",
        &[],
        Category::Model,
        "深度模式：推理强度 high",
        "high",
        CommandKind::Local,
    ),
    cmd(
        "ultra",
        &[],
        Category::Model,
        "极限模式：推理强度 xhigh",
        "ultra",
        CommandKind::Local,
    ),
    cmd(
        "provider",
        &[],
        Category::Model,
        "显示当前 provider、端点与能力",
        "provider",
        CommandKind::Local,
    ),
    // ── 上下文与输出 ────────────────────────────────────────────
    cmd(
        "context",
        &[],
        Category::Context,
        "估算上下文占用与剩余空间",
        "context",
        CommandKind::Local,
    ),
    cmd(
        "cost",
        &["spend", "spending", "usage"],
        Category::Context,
        "查看消费账本；--all 聚合全部历史会话",
        "cost [--all|detail]",
        CommandKind::Local,
    ),
    cmd(
        "status",
        // `progress` 是别名而非另一条命令：REPL 的 `"/status" | "/progress"` 同样
        // 落到 `show_status()`，两个界面都在本地展示状态；核心
        // `SlashCommand::Progress` 的「进度仪表盘」提示词只服务于 GUI，不会被
        // 这里误当成任务发给模型。
        &["progress"],
        Category::Context,
        "显示模型、模式、状态、Token 与会话信息",
        "status",
        CommandKind::Local,
    ),
    cmd(
        "find",
        &["search"],
        Category::Context,
        "在对话中搜索并跳转到命中行",
        "find <关键词>",
        CommandKind::Local,
    ),
    cmd(
        "diff",
        &["changes"],
        Category::Context,
        "显示工作区 git 变更摘要",
        "diff",
        CommandKind::Local,
    ),
    cmd(
        "plan",
        &[],
        Category::Context,
        "切换 Plan 只读模式",
        "plan",
        CommandKind::Local,
    ),
    cmd(
        "approve",
        &[],
        Category::Context,
        "批准当前计划（TUI 暂未接入计划审批）",
        "approve",
        CommandKind::Guidance,
    ),
    cmd(
        "reject",
        &[],
        Category::Context,
        "拒绝当前计划（TUI 暂未接入计划审批）",
        "reject",
        CommandKind::Guidance,
    ),
    cmd(
        "showplan",
        &[],
        Category::Context,
        "查看当前计划步骤（需 CLI/REPL）",
        "showplan",
        CommandKind::Guidance,
    ),
    cmd(
        "diagnostics",
        &["diag"],
        Category::Context,
        "运行代码诊断（由模型调用检查工具）",
        "diagnostics [路径]",
        CommandKind::Prompt,
    ),
    cmd(
        "tools-audit",
        &[],
        Category::Context,
        "估算工具定义占用的上下文 Token",
        "tools-audit",
        CommandKind::Local,
    ),
    // ── 工作区与安全 ────────────────────────────────────────────
    cmd(
        "trust",
        &[],
        Category::Workspace,
        "查看/授予工作区信任；/trust off 撤销",
        "trust [status|off]",
        CommandKind::Local,
    ),
    cmd(
        "untrust",
        &[],
        Category::Workspace,
        "撤销工作区信任（等价 /trust off）",
        "untrust",
        CommandKind::Local,
    ),
    cmd(
        "permissions",
        &["perms"],
        Category::Workspace,
        "权限设置：模式切换与 allow/deny/ask 规则（与 GUI 设置页共用）",
        "permissions [mode <strict|recommended|relaxed|full>|add|remove|clear]",
        CommandKind::Local,
    ),
    cmd(
        "sandbox",
        &[],
        Category::Workspace,
        "沙箱设置：严格模式与网络访问（与 GUI 安全页共用，热生效）",
        "sandbox [strict|network] [on|off]",
        CommandKind::Local,
    ),
    cmd(
        "add-dir",
        &[],
        Category::Workspace,
        "把目录加入路径白名单（持久化）",
        "add-dir <路径>",
        CommandKind::Local,
    ),
    cmd(
        "mcp",
        &[],
        Category::Workspace,
        "查看 MCP 配置文件与已配置服务器数量",
        "mcp",
        CommandKind::Local,
    ),
    cmd(
        "hooks",
        &[],
        Category::Workspace,
        "查看 hooks 配置来源与数量",
        "hooks",
        CommandKind::Local,
    ),
    cmd(
        "agents",
        &[],
        Category::Workspace,
        "列出自定义 Agent（.sinocode/agents、.claude/agents）",
        "agents",
        CommandKind::Local,
    ),
    cmd(
        "plugins",
        &["plugin"],
        Category::Workspace,
        "插件/技能管理（需 CLI）",
        "plugins [list|install|...]",
        CommandKind::Guidance,
    ),
    cmd(
        "init",
        &["initialize"],
        Category::Workspace,
        "分析项目并生成项目指令文件",
        "init",
        CommandKind::Prompt,
    ),
    cmd(
        "review",
        &["code-review"],
        Category::Workspace,
        "代码审查（可指定文件或 diff）",
        "review [文件|diff]",
        CommandKind::Prompt,
    ),
    cmd(
        "tests",
        &[],
        Category::Workspace,
        "为指定代码生成单元测试",
        "tests [文件|模块]",
        CommandKind::Prompt,
    ),
    cmd(
        "test",
        &["testfix"],
        Category::Workspace,
        "测试驱动修复循环",
        "test [最大轮数]",
        CommandKind::Prompt,
    ),
    cmd(
        "docs",
        &["doc", "documentation"],
        Category::Workspace,
        "生成文档注释或 API 文档",
        "docs [文件|模块]",
        CommandKind::Prompt,
    ),
    cmd(
        "fix",
        &["bugfix"],
        Category::Workspace,
        "修复代码中的错误",
        "fix [问题描述]",
        CommandKind::Prompt,
    ),
    cmd(
        "explain",
        &["exp"],
        Category::Workspace,
        "解释代码逻辑",
        "explain [文件|问题]",
        CommandKind::Prompt,
    ),
    cmd(
        "refactor",
        &[],
        Category::Workspace,
        "提供重构建议",
        "refactor [文件|模块]",
        CommandKind::Prompt,
    ),
    cmd(
        "optimize",
        &["perf"],
        Category::Workspace,
        "分析性能瓶颈并给出优化建议",
        "optimize [文件|模块]",
        CommandKind::Prompt,
    ),
    cmd(
        "commit",
        &["commit-msg"],
        Category::Workspace,
        "根据变更生成提交信息",
        "commit [范围]",
        CommandKind::Prompt,
    ),
    cmd(
        "security",
        &["sec", "vuln"],
        Category::Workspace,
        "检查安全漏洞",
        "security [路径]",
        CommandKind::Prompt,
    ),
    cmd(
        "memory",
        &["mem"],
        Category::Workspace,
        "持久化记忆管理（search/add/list）",
        "memory [search|add|list]",
        CommandKind::Prompt,
    ),
    cmd(
        "tasks",
        &["task", "todos"],
        Category::Workspace,
        "任务树管理（add/done/list）",
        "tasks [add|done|list]",
        CommandKind::Prompt,
    ),
    cmd(
        "mode",
        &[],
        Category::Workspace,
        "切换 Agent 模式（build/plan/compose/review/debug）",
        "mode <模式>",
        CommandKind::Prompt,
    ),
    cmd(
        "max",
        &[],
        Category::Workspace,
        "Max Mode 并行 best-of-N 推理",
        "max <问题>",
        CommandKind::Prompt,
    ),
    cmd(
        "distill",
        &[],
        Category::Workspace,
        "Distill 工作流提炼",
        "distill [会话ID]",
        CommandKind::Prompt,
    ),
    cmd(
        "compose",
        &[],
        Category::Workspace,
        "Compose specs 驱动工作流",
        "compose <spec|plan|execute|review|verify|merge>",
        CommandKind::Prompt,
    ),
    cmd(
        "goal",
        &[],
        Category::Workspace,
        "目标条件管理（set/clear/status）",
        "goal [set|clear|status]",
        CommandKind::Prompt,
    ),
    cmd(
        "verify",
        &["check"],
        Category::Workspace,
        "质量验证（clippy/test/tsc/doc）",
        "verify [clippy|test|tsc|doc|all]",
        CommandKind::Prompt,
    ),
    cmd(
        "batch",
        &[],
        Category::Workspace,
        "并行执行多个任务（需 CLI 的 worktree 能力）",
        "batch <任务1> | <任务2>",
        CommandKind::Guidance,
    ),
    // ── 配置与诊断 ──────────────────────────────────────────────
    cmd(
        "config",
        &["settings"],
        Category::Config,
        "查看/修改配置项（与 CLI `config set` 同一套键白名单）",
        "config [set <键> <值> [--scope user|project|active]]",
        CommandKind::Local,
    ),
    cmd(
        "doctor",
        &[],
        Category::Config,
        "自检：配置、信任、会话存储、provider、工具",
        "doctor",
        CommandKind::Local,
    ),
    cmd(
        "reload",
        &[],
        Category::Config,
        "重新加载键位配置",
        "reload",
        CommandKind::Local,
    ),
    cmd(
        "theme",
        &[],
        Category::Config,
        "在深色/浅色主题间切换",
        "theme",
        CommandKind::Local,
    ),
    cmd(
        "hotkeys",
        &["keys"],
        Category::Config,
        "显示当前生效的键位表",
        "hotkeys",
        CommandKind::Local,
    ),
    cmd(
        "history",
        &[],
        Category::Config,
        "显示输入历史（跨会话持久化）",
        "history [数量]",
        CommandKind::Local,
    ),
    cmd(
        "copy",
        &[],
        Category::Config,
        "复制最近一条助手回复到剪贴板",
        "copy",
        CommandKind::Local,
    ),
    cmd(
        "changelog",
        &["release-notes"],
        Category::Config,
        "显示版本与更新日志位置",
        "changelog",
        CommandKind::Local,
    ),
    cmd(
        "vim",
        &[],
        Category::Config,
        "Vim 编辑模式（TUI 使用 Normal/Editing 双模式）",
        "vim",
        CommandKind::Guidance,
    ),
    cmd(
        "statusline",
        &[],
        Category::Config,
        "自定义状态栏（需 GUI/配置文件）",
        "statusline",
        CommandKind::Guidance,
    ),
    cmd(
        "output-style",
        &[],
        Category::Config,
        "设置输出风格（需 CLI）",
        "output-style <default|explanatory|learning>",
        CommandKind::Guidance,
    ),
    cmd(
        "terminal-setup",
        &[],
        Category::Config,
        "终端键位/剪贴板设置指引",
        "terminal-setup",
        CommandKind::Guidance,
    ),
    cmd(
        "ide",
        &[],
        Category::Config,
        "IDE 集成指引",
        "ide",
        CommandKind::Guidance,
    ),
    cmd(
        "login",
        &[],
        Category::Config,
        "登录 provider（需 CLI）",
        "login [provider]",
        CommandKind::Guidance,
    ),
    cmd(
        "logout",
        &[],
        Category::Config,
        "退出 provider 登录（需 CLI）",
        "logout [provider]",
        CommandKind::Guidance,
    ),
    cmd(
        "upgrade",
        &[],
        Category::Config,
        "升级 SinoCode（需 CLI）",
        "upgrade",
        CommandKind::Guidance,
    ),
    cmd(
        "feedback",
        &[],
        Category::Config,
        "提交反馈",
        "feedback",
        CommandKind::Guidance,
    ),
    cmd(
        // 刻意不叫 `bug`：核心 `SlashCommand::parse` 已把 `/bug` 定为 `/fix` 的
        // 别名（REPL 里 `/bug` 走修复提示词）。目录外的 `/bug` 仍落到那条路径，
        // 两个界面对同一个名字语义一致；「报告问题」用 `/report`（意图同 Pi 的
        // `/bug`，但不与修复命令撞名）。
        "report",
        &["issue"],
        Category::Config,
        "报告问题（附带诊断信息）",
        "report [描述]",
        CommandKind::Guidance,
    ),
    cmd(
        "install-github-app",
        &[],
        Category::Config,
        "安装 GitHub App（需 CLI/网页流程）",
        "install-github-app",
        CommandKind::Guidance,
    ),
    cmd(
        "pr-comments",
        &[],
        Category::Config,
        "查看 PR 评论（需 gh CLI）",
        "pr-comments [PR编号]",
        CommandKind::Guidance,
    ),
    cmd(
        "privacy-settings",
        &[],
        Category::Config,
        "隐私设置（需 GUI/配置文件）",
        "privacy-settings",
        CommandKind::Guidance,
    ),
];

/// 规范名或别名 → 命令描述
pub(super) fn canonical(name: &str) -> Option<&'static CommandSpec> {
    let name = name.trim_start_matches('/').to_ascii_lowercase();
    COMMANDS
        .iter()
        .find(|spec| spec.name == name || spec.aliases.iter().any(|alias| *alias == name))
}

/// Tab 补全候选池（规范名 + 全部别名，去 `/`）
pub(super) fn all_names() -> Vec<&'static str> {
    let mut names = Vec::with_capacity(COMMANDS.len() * 2);
    for spec in COMMANDS {
        names.push(spec.name);
        names.extend(spec.aliases.iter().copied());
    }
    names
}

/// `/help` 总览：按分类分组
pub(super) fn help_text() -> String {
    let mut s = String::from("TUI 命令（输入 / 后按 Tab 补全；/help <命令> 查看详情）：\n");
    for category in Category::ORDER {
        s.push_str(&format!("【{}】\n", category.label()));
        for spec in COMMANDS.iter().filter(|spec| spec.category == category) {
            s.push_str(&format!("  /{:<16} {}\n", spec.name, spec.description));
        }
    }
    s.push_str(
        "提示：本地命令直接执行；任务命令构造提示词交给模型；标注「需 CLI」的命令会给出精确指引。",
    );
    s
}

/// `/help <命令>`：单条详情
pub(super) fn command_help(name: &str) -> Option<String> {
    let spec = canonical(name)?;
    let kind = match spec.kind {
        CommandKind::Local => "TUI 本地执行",
        CommandKind::Prompt => "构造提示词交给模型",
        CommandKind::Guidance => "需要 CLI/外部基础设施（会给出指引）",
    };
    let mut s = format!(
        "/{} — {}\n用法：/{}\n分类：{}\n执行：{}",
        spec.name,
        spec.description,
        spec.usage,
        spec.category.label(),
        kind
    );
    if !spec.aliases.is_empty() {
        let aliases: Vec<String> = spec
            .aliases
            .iter()
            .map(|alias| format!("/{alias}"))
            .collect();
        s.push_str(&format!("\n别名：{}", aliases.join("、")));
    }
    Some(s)
}

// =============================================================================
// 分发入口
// =============================================================================

impl App {
    /// TUI 斜杠命令入口。返回 `false` 表示请求退出。
    pub(super) fn handle_slash_command(
        &mut self,
        input: &str,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        let mut parts = input.splitn(2, char::is_whitespace);
        let raw = parts.next().unwrap_or("").trim();
        let args = parts.next().unwrap_or("").trim();
        let name = raw.trim_start_matches('/').to_ascii_lowercase();
        if name.is_empty() {
            return true;
        }

        if let Some(spec) = canonical(&name) {
            return match spec.kind {
                CommandKind::Local => self.run_local_command(spec, args, tx),
                CommandKind::Prompt => {
                    self.run_prompt_command(spec.name, args, tx);
                    true
                }
                CommandKind::Guidance => {
                    self.push_notice(&guidance_text(spec.name, args));
                    true
                }
            };
        }

        // 目录外命令：仍走核心斜杠命令（自定义命令、未来新增命令）
        if let Some((cmd, cmd_args)) = SC::parse(input) {
            match cmd {
                SC::Custom(_) => {
                    let mut notice = format!("未知命令「{raw}」。");
                    if let Some(suggestion) = suggest_command(&name) {
                        notice.push_str(&format!("你是要输入 {suggestion} 吗？"));
                    }
                    notice.push_str("可用命令见 /help。");
                    self.push_notice(&notice);
                }
                _ => {
                    let result = build_prompt(&cmd, &cmd_args, None);
                    self.submit_message(result.prompt, false, tx.clone());
                }
            }
        } else {
            self.push_notice(&format!("未知命令「{raw}」。可用命令见 /help。"));
        }
        true
    }

    /// 任务类命令：与 CLI 同源的核心提示词模板
    fn run_prompt_command(&mut self, name: &str, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let input = format!("/{name} {args}");
        match SC::parse(&input) {
            Some((cmd, cmd_args)) => {
                let result = build_prompt(&cmd, &cmd_args, None);
                self.submit_message(result.prompt, false, tx.clone());
            }
            None => self.push_notice(&format!("无法解析命令 /{name}。")),
        }
    }

    // =========================================================================
    // 本地命令分发
    // =========================================================================

    fn run_local_command(
        &mut self,
        spec: &'static CommandSpec,
        args: &str,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        match spec.name {
            "help" => self.cmd_help(args),
            "clear" => self.cmd_clear(),
            "new" => self.cmd_new(),
            "save" => self.cmd_save(args, tx),
            "export" => self.cmd_export(args, tx),
            "sessions" => self.cmd_sessions(args, tx),
            "resume" => self.cmd_resume(args, tx),
            "session" => self.push_notice(&self.session_text()),
            "name" => self.cmd_name(args),
            "fork" => self.cmd_fork(args, tx),
            "tree" => self.cmd_tree(tx),
            "undo" => self.cmd_undo(tx, false),
            "redo" => self.cmd_undo(tx, true),
            "checkpoints" => self.cmd_checkpoints(tx),
            "rewind" => self.cmd_rewind(args, tx),
            "quit" => {
                self.push_notice("再见！");
                return false;
            }
            "model" => self.cmd_model(args),
            "models" => self.push_notice(&self.models_text()),
            "think" => self.cmd_think(args),
            "fast" => self.set_effort(ReasoningEffort::Low, "fast"),
            "normal" => self.set_effort(ReasoningEffort::Medium, "normal"),
            "high" => self.set_effort(ReasoningEffort::High, "high"),
            "ultra" => self.set_effort(ReasoningEffort::Xhigh, "ultra"),
            "provider" => self.push_notice(&self.provider_text()),
            "context" => self.push_notice(&self.context_text()),
            "cost" => self.cmd_cost(args, tx),
            "status" => self.push_notice(&self.status_text()),
            "find" => self.run_search(args),
            "diff" => self.push_notice(&self.git_diff_text()),
            "plan" => self.cmd_plan(),
            "tools-audit" => self.push_notice(&self.tools_audit_text()),
            "trust" => self.cmd_trust(args),
            "untrust" => self.cmd_trust("off"),
            "permissions" => self.cmd_permissions(args),
            "sandbox" => self.cmd_sandbox(args),
            "add-dir" => self.cmd_add_dir(args),
            "mcp" => self.push_notice(&self.mcp_text()),
            "hooks" => self.push_notice(&self.hooks_text()),
            "agents" => self.push_notice(&self.agents_text()),
            "config" => self.cmd_config(args),
            "doctor" => self.push_notice(&self.doctor_text()),
            "reload" => self.cmd_reload(),
            "theme" => self.cmd_theme(),
            "hotkeys" => self.push_notice(&format!(
                "TUI 键位表（生效值，可在 ~/.sinocode/keybindings.json 或项目 .sinocode/keybindings.json 覆盖）：\n{}",
                self.keymap.summary_text()
            )),
            "history" => self.cmd_history(args),
            "copy" => self.cmd_copy(),
            "changelog" => self.cmd_changelog(),
            _ => self.push_notice(&format!(
                "/{} 尚未在 TUI 中实现，请用 /help 查看可用命令。",
                spec.name
            )),
        }
        true
    }

    // =========================================================================
    // 会话
    // =========================================================================

    fn cmd_help(&mut self, args: &str) {
        if args.trim().is_empty() {
            self.push_notice(&help_text());
        } else if let Some(text) = command_help(args) {
            self.push_notice(&text);
        } else {
            let mut notice = format!("没有命令 /{}。", args.trim());
            if let Some(suggestion) = suggest_command(args) {
                notice.push_str(&format!("你是要输入 {suggestion} 吗？"));
            }
            notice.push_str("全部命令见 /help。");
            self.push_notice(&notice);
        }
    }

    fn cmd_clear(&mut self) {
        // 生成中清空会被后台任务收尾的 MessagesSynced 整体换回旧历史，
        // 让用户误以为清空失败；此时明确拒绝，等本轮收口再清。
        if self.is_generating {
            self.push_notice("当前仍在生成中：请等本轮结束（或 Esc 停止）后再 /clear。");
            return;
        }
        self.reset_conversation_state();
        self.push_notice("对话历史已清空：后续回复不再引用之前的任何内容。");
    }

    fn cmd_new(&mut self) {
        if self.is_generating {
            self.push_notice("当前仍在生成中：请等本轮结束（或 Esc 停止）后再 /new。");
            return;
        }
        self.reset_conversation_state();
        self.session_id = None;
        self.session_title = None;
        self.push_notice("已开始新会话：下次 /save 会生成新的会话 ID。");
    }

    fn reset_conversation_state(&mut self) {
        self.messages.clear();
        self.tool_calls.clear();
        self.diff_content.clear();
        self.stream_tool_preview.clear();
        self.clear_search();
        self.selection = None;
        self.scroll_offset = 0;
        self.follow_bottom = true;
        self.undo_stack = tui_edit::UndoStack::default();
    }

    fn cmd_save(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        if args.trim().is_empty() {
            // 保持现有标题
        } else {
            self.session_title = Some(args.trim().to_string());
        }
        let id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        self.session_id = Some(id.clone());
        let title = self
            .session_title
            .clone()
            .or_else(|| default_title(&self.messages));
        let messages = self.messages.clone();
        let model = self.model_name.clone();
        let project_root = self.executor.context().working_dir.clone();
        let pending = format!("正在保存会话 {id} …");

        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("保存失败：无法初始化会话存储（{e}）"),
            };
            let mut data = match store.load_existing(&id).await {
                Ok(Some(data)) => data,
                _ => make_session_data(&id, title.clone(), messages.clone(), &model, &project_root),
            };
            data.messages = messages;
            data.title = title;
            data.model = Some(model);
            data.updated_at = Utc::now();
            if data.project_root.is_none() {
                data.project_root = Some(project_root);
            }
            match store.save_data(&data).await {
                Ok(()) => format!("已保存会话 {}（{} 条消息）。", id, data.messages.len()),
                Err(e) => format!("保存失败：{e}"),
            }
        });
        self.push_notice(&pending);
    }

    fn cmd_export(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        let title = self
            .session_title
            .clone()
            .or_else(|| default_title(&self.messages));
        let messages = self.messages.clone();
        let model = self.model_name.clone();
        let project_root = self.executor.context().working_dir.clone();
        let target = args.trim().to_string();

        spawn_notice(tx, async move {
            let data = match SessionStore::default_path() {
                Ok(store) => match store.load_existing(&id).await {
                    Ok(Some(mut data)) => {
                        data.messages = messages;
                        data
                    }
                    _ => make_session_data(
                        &id,
                        title.clone(),
                        messages.clone(),
                        &model,
                        &project_root,
                    ),
                },
                Err(_) => {
                    make_session_data(&id, title.clone(), messages.clone(), &model, &project_root)
                }
            };

            let (content, default_name) = if target.ends_with(".jsonl") {
                match SessionStore::export_jsonl(&data) {
                    Ok(text) => (text, format!("sinocode-session-{id}.jsonl")),
                    Err(e) => return format!("导出失败：{e}"),
                }
            } else if target.ends_with(".json") {
                match SessionStore::export_json(&data) {
                    Ok(text) => (text, format!("sinocode-session-{id}.json")),
                    Err(e) => return format!("导出失败：{e}"),
                }
            } else {
                (
                    SessionStore::export_markdown(&data),
                    format!("sinocode-session-{id}.md"),
                )
            };

            let path = if target.is_empty() {
                PathBuf::from(&project_root).join(default_name)
            } else {
                PathBuf::from(&target)
            };
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return format!("导出失败：无法创建目录 {}（{e}）", parent.display());
                    }
                }
            }
            match std::fs::write(&path, content) {
                Ok(()) => format!("已导出会话到 {}", path.display()),
                Err(e) => format!("导出失败：{e}"),
            }
        });
        self.push_notice("正在导出会话 …");
    }

    fn cmd_sessions(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let limit = args.trim().parse::<usize>().unwrap_or(15).clamp(1, 100);
        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("无法初始化会话存储：{e}"),
            };
            let mut list = match store.list().await {
                Ok(list) => list,
                Err(e) => return format!("读取会话列表失败：{e}"),
            };
            // 与 /resume 选择器同口径：0 条消息的空壳和「继续」片段都不是任务起点
            list.retain(|m| {
                m.message_count > 0
                    && !sinocode_core::session_store::is_continuation_session_title(
                        m.title.as_deref().unwrap_or(""),
                    )
            });
            if list.is_empty() {
                return "暂无已保存会话。用 /save 保存当前会话。".to_string();
            }
            list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
            let total = list.len();
            let mut s = format!("已保存会话（共 {total} 个，显示最近 {limit} 个）：\n");
            for meta in list.iter().take(limit) {
                let title = meta.title.as_deref().unwrap_or("(无标题)");
                let parent = meta
                    .parent_session_id
                    .as_deref()
                    .map(|p| format!(" ← {}", short_id(p)))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "  {}  {}  [{} 条]{}  {}\n",
                    short_id(&meta.id),
                    meta.updated_at.format("%m-%d %H:%M"),
                    meta.message_count,
                    parent,
                    title
                ));
            }
            s.push_str("恢复：/resume <ID|last>");
            s
        });
    }

    fn cmd_resume(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let target = args.trim().to_string();
        // 无参 = Claude 同款：打开会话选择器（↑↓/数字/回车/ Esc），直接回车即载入
        // 最近一条；`/resume last` 保持旧语义直接载入最近一条。
        if target.is_empty() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let sessions = match SessionStore::default_path() {
                    Ok(store) => store
                        .list()
                        .await
                        .map_err(|e| format!("读取会话列表失败：{e}")),
                    Err(e) => Err(format!("无法初始化会话存储：{e}")),
                };
                match sessions {
                    Ok(mut list) => {
                        // 0 条消息的空壳会话不可恢复；以「继续」开头的续跑片段
                        // 也不是任务起点（用户要的是完整任务过程），都不进入选择器。
                        list.retain(|m| {
                            m.message_count > 0
                                && !sinocode_core::session_store::is_continuation_session_title(
                                    m.title.as_deref().unwrap_or(""),
                                )
                        });
                        list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
                        let _ = tx.send(AppEvent::SessionPickerReady { sessions: list });
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::CommandNotice(e));
                    }
                }
            });
            self.push_notice("正在列出历史会话 …");
            return;
        }
        let tx = tx.clone();
        // 解析目标 ID（last / 完整 ID / 短前缀）后走同一套载入路径
        let target_for_id = target.clone();
        tokio::spawn(async move {
            let resolved: Result<String, String> = async {
                let store =
                    SessionStore::default_path().map_err(|e| format!("无法初始化会话存储：{e}"))?;
                let id = if target_for_id == "last" {
                    let mut list = store
                        .list()
                        .await
                        .map_err(|e| format!("读取会话列表失败：{e}"))?;
                    // 0 条消息的空壳会话不可恢复，跳过；「继续」类续跑片段
                    // 同样跳过（它们不是任务起点）。
                    list.retain(|m| {
                        m.message_count > 0
                            && !sinocode_core::session_store::is_continuation_session_title(
                                m.title.as_deref().unwrap_or(""),
                            )
                    });
                    list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
                    list.first()
                        .map(|m| m.id.clone())
                        .ok_or_else(|| "没有可恢复的历史会话。".to_string())?
                } else if target_for_id.contains('-') || target_for_id.len() > 12 {
                    target_for_id.clone()
                } else {
                    // 允许短 ID 前缀
                    let list = store
                        .list()
                        .await
                        .map_err(|e| format!("读取会话列表失败：{e}"))?;
                    list.iter()
                        .find(|m| m.id.starts_with(&target_for_id))
                        .map(|m| m.id.clone())
                        .unwrap_or_else(|| target_for_id.clone())
                };
                Ok(id)
            }
            .await;

            match resolved {
                Ok(id) => spawn_load_session_into(&tx, id),
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(e));
                }
            }
        });
        self.push_notice("正在恢复会话 …");
    }

    fn cmd_name(&mut self, args: &str) {
        let title = args.trim();
        if title.is_empty() {
            self.push_notice(&match &self.session_title {
                Some(title) => format!("当前会话标题：{title}"),
                None => "当前会话还没有标题。用法：/name <标题>".to_string(),
            });
            return;
        }
        self.session_title = Some(title.to_string());
        self.push_notice(&format!("会话标题已设为「{title}」（/save 时持久化）。"));
    }

    fn cmd_fork(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let new_id = sinocode_core::generate_session_id(None);
        let parent = self.session_id.clone();
        let title = if args.trim().is_empty() {
            self.session_title
                .clone()
                .or_else(|| default_title(&self.messages))
                .map(|t| format!("{t} (fork)"))
        } else {
            Some(args.trim().to_string())
        };
        let messages = self.messages.clone();
        let model = self.model_name.clone();
        let project_root = self.executor.context().working_dir.clone();
        let new_id_for_task = new_id.clone();
        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("派生失败：无法初始化会话存储（{e}）"),
            };
            let mut data =
                make_session_data(&new_id_for_task, title, messages, &model, &project_root);
            data.parent_session_id = parent;
            match store.save_data(&data).await {
                Ok(()) => format!(
                    "已派生新会话 {}（保留当前会话）。用 /resume {} 打开。",
                    new_id_for_task, new_id_for_task
                ),
                Err(e) => format!("派生失败：{e}"),
            }
        });
        self.push_notice(&format!("正在派生会话 {new_id} …"));
    }

    fn cmd_tree(&mut self, tx: &mpsc::UnboundedSender<AppEvent>) {
        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("无法初始化会话存储：{e}"),
            };
            let list = match store.list().await {
                Ok(list) => list,
                Err(e) => return format!("读取会话列表失败：{e}"),
            };
            if list.is_empty() {
                return "暂无已保存会话。".to_string();
            }
            let mut children: std::collections::HashMap<
                String,
                Vec<&sinocode_core::session_store::SessionMetadata>,
            > = std::collections::HashMap::new();
            let mut roots = Vec::new();
            for meta in &list {
                match &meta.parent_session_id {
                    Some(parent) if list.iter().any(|m| &m.id == parent) => {
                        children.entry(parent.clone()).or_default().push(meta);
                    }
                    _ => roots.push(meta),
                }
            }
            roots.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
            let mut s = String::from("会话树（最近更新在前）：\n");
            let mut visited = std::collections::HashSet::new();
            for root in roots.iter().take(20) {
                render_tree_node(&mut s, root, &children, 0, &mut visited);
            }
            s.push_str("恢复：/resume <ID|last>");
            s
        });
    }

    fn cmd_undo(&mut self, tx: &mpsc::UnboundedSender<AppEvent>, redo: bool) {
        let executor = self.executor.clone();
        spawn_notice(tx, async move {
            if redo {
                match executor.redo_last().await {
                    Ok(desc) => format!("已重做：{desc}"),
                    Err(e) => format!("重做失败：{e}"),
                }
            } else {
                match executor.undo_last().await {
                    Ok(desc) => format!("已撤销：{desc}"),
                    Err(e) => format!("撤销失败：{e}"),
                }
            }
        });
    }

    fn cmd_checkpoints(&mut self, tx: &mpsc::UnboundedSender<AppEvent>) {
        let root = self.executor.context().working_dir.clone();
        spawn_notice(tx, async move {
            match sinocode_core::checkpoint::CheckpointManager::default_path(PathBuf::from(root)) {
                Ok(manager) => format_checkpoints(&manager.list_checkpoints()),
                Err(e) => format!("无法读取检查点：{e}"),
            }
        });
    }

    fn cmd_rewind(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let root = self.executor.context().working_dir.clone();
        let target = args.trim().to_string();
        let tx = tx.clone();
        tokio::spawn(async move {
            let manager = match sinocode_core::checkpoint::CheckpointManager::default_path(
                PathBuf::from(root),
            ) {
                Ok(manager) => manager,
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(format!("无法读取检查点：{e}")));
                    return;
                }
            };
            if target == "list" {
                let _ = tx.send(AppEvent::CommandNotice(format_checkpoints(
                    &manager.list_checkpoints(),
                )));
                return;
            }
            let result = if target.is_empty() || target == "last" {
                manager.rewind_last().await
            } else {
                manager.rewind(&target).await
            };
            match result {
                Ok(result) => {
                    let mut notice = format!(
                        "已回滚到检查点 {}：恢复 {} 个文件，删除 {} 个文件。",
                        result.checkpoint_id,
                        result.restored_files.len(),
                        result.deleted_files.len()
                    );
                    if let Ok(checkpoint) = manager.get_checkpoint(&result.checkpoint_id).await {
                        let restored: Vec<ChatMessage> = checkpoint
                            .conversation_snapshot
                            .iter()
                            .filter_map(|value| {
                                serde_json::from_value::<ChatMessage>(value.clone()).ok()
                            })
                            .collect();
                        if !restored.is_empty() {
                            notice
                                .push_str(&format!("\n对话历史已恢复 {} 条消息。", restored.len()));
                            let _ = tx.send(AppEvent::ConversationRestored { messages: restored });
                        }
                    }
                    let _ = tx.send(AppEvent::CommandNotice(notice));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(format!("回滚失败：{e}")));
                }
            }
        });
    }

    fn session_text(&self) -> String {
        format!(
            "当前会话：\n  ID：{}\n  标题：{}\n  消息数：{}\n  模型：{}\n  项目根：{}\n  任务 ID：{}",
            self.session_id.as_deref().unwrap_or("(尚未保存)"),
            self.session_title.as_deref().unwrap_or("(无标题)"),
            self.messages.len(),
            self.model_name,
            self.executor.context().working_dir,
            self.current_task_id.as_deref().unwrap_or("(无)"),
        )
    }

    fn status_text(&self) -> String {
        let status = match self.status {
            AppStatus::Idle => "就绪",
            AppStatus::Generating => "推理中",
            AppStatus::ToolCalling => "工具调用中",
            AppStatus::AwaitingApproval => "等待审批",
            AppStatus::Error => "错误",
        };
        format!(
            "会话状态：\n  模型：{}\n  推理强度：{}\n  模式：{}\n  状态：{}\n  消息数：{}\n  工具数：{}\n  上下文窗口：{}\n  已用 token：{}（输入 {} / 输出 {}）\n  会话：{}",
            self.model_name,
            self.reasoning_effort
                .map(|effort| effort.as_str())
                .unwrap_or("默认"),
            if self.plan_mode { "Plan" } else { "Code" },
            status,
            self.messages.len(),
            self.tools.len(),
            self.context_window,
            self.total_prompt_tokens + self.total_completion_tokens,
            self.total_prompt_tokens,
            self.total_completion_tokens,
            self.session_id.as_deref().unwrap_or("(未保存)"),
        )
    }

    // =========================================================================
    // 模型与推理
    // =========================================================================

    fn cmd_model(&mut self, args: &str) {
        let name = args.trim();
        if name.is_empty() {
            self.push_notice(&self.models_text());
            return;
        }
        self.model_name = name.to_string();
        let note = if self.provider.supports_reasoning_effort()
            && sinocode_models::model_catalog::supports_reasoning(name)
        {
            "（该模型支持推理强度，可用 /think 调整）"
        } else {
            ""
        };
        self.push_notice(&format!("已切换到模型「{name}」，下一条消息生效。{note}"));
    }

    fn models_text(&self) -> String {
        let config = self.provider.config();
        let mut s = format!(
            "当前模型：{}\nProvider：{:?}\n",
            self.model_name,
            self.provider.provider_type()
        );
        if config.available_models.is_empty() {
            s.push_str("可用模型：未在 provider 配置中声明（可直接 /model <模型名> 指定）。");
        } else {
            s.push_str(&format!(
                "可用模型（{}）：\n",
                config.available_models.len()
            ));
            for model in config.available_models.iter().take(40) {
                let marker = if model == &self.model_name { " *" } else { "" };
                s.push_str(&format!("  - {model}{marker}\n"));
            }
            if config.available_models.len() > 40 {
                s.push_str(&format!(
                    "  … 还有 {} 个，完整目录请用 `sinocode models`。\n",
                    config.available_models.len() - 40
                ));
            }
        }
        s.push_str("切换：/model <模型名>；推理强度：/think low|medium|high|xhigh|max");
        s
    }

    fn cmd_think(&mut self, args: &str) {
        let level = args.trim();
        if level.is_empty() {
            let current = self
                .reasoning_effort
                .map(|effort| effort.as_str())
                .unwrap_or("(跟随 provider 默认)");
            self.push_notice(&format!(
                "当前推理强度：{current}\n用法：/think <none|minimal|low|medium|high|xhigh|max>\n快捷：/fast /normal /high /ultra"
            ));
            return;
        }
        match ReasoningEffort::from_str(level) {
            Some(effort) => self.set_effort(effort, level),
            None => self
                .push_notice("未知推理强度。可选：none、minimal、low、medium、high、xhigh、max。"),
        }
    }

    fn set_effort(&mut self, effort: ReasoningEffort, label: &str) {
        self.reasoning_effort = Some(effort);
        let supported = self.provider.supports_reasoning_effort()
            && sinocode_models::model_catalog::supports_reasoning(&self.model_name);
        let note = if supported {
            "下一条消息生效。"
        } else {
            "当前 provider/模型未声明支持 reasoning_effort，可能不生效。"
        };
        self.push_notice(&format!(
            "推理强度已设为 {label}（{}），{note}",
            effort.as_str()
        ));
    }

    fn provider_text(&self) -> String {
        let config = self.provider.config();
        format!(
            "Provider：{:?}\n模型：{}\n端点：{}\n上下文窗口：{}\n最大输出：{}\n能力：工具={} 图像={} Prompt Cache={} 扩展思考={} 推理强度={}",
            self.provider.provider_type(),
            self.model_name,
            config.base_url,
            config.max_context_window,
            self.provider.max_output_tokens(),
            config.supports_tools,
            config.supports_images,
            config.supports_prompt_caching,
            config.supports_extended_thinking,
            self.provider.supports_reasoning_effort(),
        )
    }

    // =========================================================================
    // 上下文
    // =========================================================================

    fn context_text(&self) -> String {
        let chars: usize = self
            .messages
            .iter()
            .map(|m| m.content.as_text().chars().count())
            .sum();
        let tool_chars: usize = self
            .tools
            .iter()
            .map(|tool| {
                serde_json::to_string(tool)
                    .map(|json| json.chars().count())
                    .unwrap_or(0)
            })
            .sum();
        // 粗估：中文约 1 字 1 token，英文约 4 字符 1 token；这里取 /3 的折中值
        let estimate = (chars + tool_chars) / 3;
        let used = if self.context_window == 0 {
            0.0
        } else {
            estimate as f64 / self.context_window as f64 * 100.0
        };
        format!(
            "上下文估算：\n  消息字符：{chars}\n  工具定义字符：{tool_chars}\n  估算 Token：{estimate}\n  上下文窗口：{}\n  估算占用：{used:.1}%\n  已记账 Token：输入 {} / 输出 {}\n提示：/compact 可让模型压缩上下文。",
            self.context_window,
            self.total_prompt_tokens,
            self.total_completion_tokens,
        )
    }

    fn cmd_cost(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let args = args.trim();
        if args.contains("--all") {
            spawn_notice(tx, async move {
                match SessionStore::default_path() {
                    Ok(store) => match store.aggregate_costs().await {
                        Ok(agg) => format!(
                            "跨会话消费汇总：\n  会话数：{}\n  费用：${:.4}\n  输入 Token：{}\n  输出 Token：{}",
                            agg.session_count,
                            agg.total_cost_usd,
                            agg.total_input_tokens,
                            agg.total_output_tokens
                        ),
                        Err(e) => format!("聚合消费失败：{e}"),
                    },
                    Err(e) => format!("无法初始化会话存储：{e}"),
                }
            });
            self.push_notice("正在聚合历史会话消费 …");
            return;
        }
        let summary = sinocode_models::provider_activity::summary_text();
        self.push_notice(&format!(
            "消费账本：\n{summary}\n本次会话已记账：输入 {} / 输出 {} Token。\n提示：/cost --all 聚合全部历史会话。",
            self.total_prompt_tokens, self.total_completion_tokens
        ));
    }

    fn git_diff_text(&self) -> String {
        let dir = self.executor.context().working_dir.clone();
        let stat = git_output(&dir, &["diff", "--stat"]);
        let status = git_output(&dir, &["status", "--short"]);
        let mut s = String::from("工作区变更：\n");
        match status {
            Ok(text) if !text.trim().is_empty() => {
                s.push_str("【git status --short】\n");
                s.push_str(&truncate(&text, 4000));
                s.push('\n');
            }
            Ok(_) => s.push_str("  git status：干净\n"),
            Err(e) => {
                s.push_str(&format!("  git status 失败：{e}\n"));
            }
        }
        match stat {
            Ok(text) if !text.trim().is_empty() => {
                s.push_str("【git diff --stat】\n");
                s.push_str(&truncate(&text, 4000));
            }
            Ok(_) => s.push_str("  git diff：无未暂存改动"),
            Err(e) => s.push_str(&format!("  git diff 失败：{e}")),
        }
        s
    }

    fn tools_audit_text(&self) -> String {
        let mut rows: Vec<(String, usize)> = self
            .tools
            .iter()
            .map(|tool| {
                let chars = serde_json::to_string(tool)
                    .map(|json| json.chars().count())
                    .unwrap_or(0);
                (tool.function.name.clone(), chars / 3)
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.1));
        let total: usize = rows.iter().map(|(_, tokens)| *tokens).sum();
        let mut s = format!(
            "工具定义 Token 估算（共 {} 个，约 {} Token）：\n",
            rows.len(),
            total
        );
        for (name, tokens) in rows.iter().take(25) {
            s.push_str(&format!("  {name:<28} ~{tokens}\n"));
        }
        if rows.len() > 25 {
            s.push_str(&format!("  … 还有 {} 个\n", rows.len() - 25));
        }
        s.push_str("提示：工具定义每轮都会发送；精简工具可降低固定开销。");
        s
    }

    fn cmd_plan(&mut self) {
        self.toggle_plan_mode();
        self.push_notice(&format!(
            "Plan 模式：{}",
            if self.plan_mode {
                "开（只读，不改文件）"
            } else {
                "关"
            }
        ));
    }

    // =========================================================================
    // 工作区与安全
    // =========================================================================

    fn cmd_trust(&mut self, args: &str) {
        let root = PathBuf::from(&self.executor.context().working_dir);
        match args.trim().to_lowercase().as_str() {
            "" | "status" => {
                let status = sinocode_core::workspace_trust_status(&root);
                let hint = match status {
                    sinocode_core::TrustStatus::Trusted => {
                        "项目内 hooks / 扩展 / MCP / config.toml 会加载。"
                    }
                    _ => "未信任：仅加载全局资源；运行 /trust 信任，/trust off 撤销。",
                };
                self.push_notice(&format!(
                    "工作区：{}\n信任状态：{}\n{}",
                    root.display(),
                    status,
                    hint
                ));
            }
            "off" | "untrust" => {
                if sinocode_core::untrust_workspace(&root) {
                    self.push_notice("已撤销工作区信任：项目内 hooks/扩展/配置不再加载。");
                } else {
                    self.push_notice("撤销信任失败：无法写入信任记录。");
                }
            }
            _ => {
                if sinocode_core::trust_workspace(&root, Some("TUI /trust 命令")) {
                    self.push_notice(
                        "已信任工作区。项目 config.toml 将在下次启动生效；hooks/扩展在重启后加载。",
                    );
                } else {
                    self.push_notice("信任失败：无法写入信任记录。");
                }
            }
        }
    }

    fn permissions_text(&self) -> String {
        let rules = self.executor.permission_rules_handle();
        let guard = rules.read().unwrap_or_else(|e| e.into_inner());
        let mode = self
            .executor
            .context()
            .permission_mode
            .read()
            .map(|m| m.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        let path = crate::runtime::permissions_file_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(无法定位用户主目录)".to_string());
        let mut s = format!("权限模式：{mode}\n规则文件：{path}\n");
        s.push_str(&format!("allow（{}）：\n", guard.allow.len()));
        for rule in guard.allow.iter().take(30) {
            s.push_str(&format!("  + {rule}\n"));
        }
        s.push_str(&format!("deny（{}）：\n", guard.deny.len()));
        for rule in guard.deny.iter().take(30) {
            s.push_str(&format!("  - {rule}\n"));
        }
        s.push_str(&format!("ask（{}）：\n", guard.ask.len()));
        for rule in guard.ask.iter().take(30) {
            s.push_str(&format!("  ? {rule}\n"));
        }
        s.push_str("修改：/permissions mode <strict|recommended|relaxed|full>\n");
        s.push_str("      /permissions add|remove|clear <allow|deny|ask> [rule]\n");
        s.push_str("与 GUI 设置页共用同一份 config.toml 与 permissions.json；GUI 侧的修改在下次启动 TUI 时生效。");
        s
    }

    /// `/permissions` 权限设置：模式切换 + allow/deny/ask 规则管理
    ///
    /// 与 REPL 的 `/permissions`（`slash/handlers.rs`）和 GUI 安全页共用同一份
    /// 存储：权限模式落 `~/.sinocode/config.toml`（executor 句柄即时生效），
    /// 规则落 `~/.sinocode/permissions.json`。GUI 侧改动在 TUI 下次启动时生效。
    ///
    /// 内存变更（`set_permission_mode` / `apply_permission_rule_*`）与落盘
    /// 分离：测试直接调内存版，不碰真实用户目录。
    fn cmd_permissions(&mut self, args: &str) {
        let parts: Vec<&str> = args.splitn(3, ' ').collect();
        match parts.first().copied().unwrap_or("list") {
            "" | "list" | "show" => self.push_notice(&self.permissions_text()),
            "mode" => self.cmd_permissions_mode(parts.get(1).copied().unwrap_or("").trim()),
            "add" | "remove" => {
                let sub = parts.first().copied().unwrap_or("add");
                let list_name = parts.get(1).copied().unwrap_or("");
                let rule = parts.get(2).copied().unwrap_or("").trim();
                if !matches!(list_name, "allow" | "deny" | "ask") || rule.is_empty() {
                    self.push_notice(&format!(
                        "用法: /permissions {sub} <allow|deny|ask> <rule>\n示例: /permissions {sub} allow run_command(git status)"
                    ));
                    return;
                }
                let message = if sub == "add" {
                    self.apply_permission_rule_add(list_name, rule)
                } else {
                    self.apply_permission_rule_remove(list_name, rule)
                };
                // 已存在的规则/未命中的移除不重复落盘
                if message.starts_with('✓') {
                    match self.persist_permission_rules() {
                        None => self.push_notice(&format!("{message}\n（已写入 ~/.sinocode/permissions.json，GUI 与 REPL 共用，立即生效）")),
                        Some(err) => self.push_notice(&format!(
                            "{message}\n（内存已生效，但 {err}——下次启动会回退，请检查目录权限）"
                        )),
                    }
                } else {
                    self.push_notice(&message);
                }
            }
            "clear" => {
                let list_name = parts.get(1).copied().unwrap_or("").trim();
                let message = match list_name {
                    "" => self.apply_permission_rule_clear(None),
                    "allow" | "deny" | "ask" => self.apply_permission_rule_clear(Some(list_name)),
                    other => {
                        self.push_notice(&format!(
                            "用法: /permissions clear [allow|deny|ask]（未知列表: {other}）"
                        ));
                        return;
                    }
                };
                match self.persist_permission_rules() {
                    None => self.push_notice(&format!(
                        "{message}\n（已写入 ~/.sinocode/permissions.json，立即生效）"
                    )),
                    Some(err) => self.push_notice(&format!(
                        "{message}\n（内存已生效，但 {err}——下次启动会回退，请检查目录权限）"
                    )),
                }
            }
            "tool" => {
                // /permissions tool                       列出 per-tool 策略
                // /permissions tool <名> <auto|confirm|deny>
                // /permissions tool <名> clear            恢复默认
                let name = parts.get(1).copied().unwrap_or("").trim();
                let policy = parts.get(2).copied().unwrap_or("").trim();
                if name.is_empty() {
                    self.push_notice(&self.tool_permissions_text());
                    return;
                }
                if policy.is_empty() || policy.eq_ignore_ascii_case("clear") {
                    let message = self.apply_tool_policy_clear(name);
                    match crate::runtime::persist_config_edit_to_user_config(|c| {
                        c.agent.tool_permissions.remove(name);
                    }) {
                        Ok(()) => self.push_notice(&format!(
                            "{message}\n（已写入 ~/.sinocode/config.toml，GUI 设置页共用；下一条消息起生效）"
                        )),
                        Err(e) => self.push_notice(&format!(
                            "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                        )),
                    }
                    return;
                }
                let Some(parsed) = Self::parse_tool_policy(policy) else {
                    self.push_notice(&format!(
                        "[错误] 无效策略: {policy}（可选 auto/confirm/deny，或 clear 恢复默认）"
                    ));
                    return;
                };
                let message = self.apply_tool_policy_set(name, parsed);
                match crate::runtime::persist_config_edit_to_user_config(|c| {
                    c.agent.tool_permissions.insert(name.to_string(), parsed);
                }) {
                    Ok(()) => self.push_notice(&format!(
                        "{message}\n（已写入 ~/.sinocode/config.toml，GUI 设置页共用；下一条消息起生效）"
                    )),
                    Err(e) => self.push_notice(&format!(
                        "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                    )),
                }
            }
            "whitelist" => {
                // /permissions whitelist                     查看生效白名单
                // /permissions whitelist add|remove <命令>    增删（支持 * 通配）
                // /permissions whitelist clear                清空 = 不限制
                let sub = parts.get(1).copied().unwrap_or("list");
                let rest = parts.get(2).copied().unwrap_or("").trim();
                match sub {
                    "list" | "" => self.push_notice(&self.command_whitelist_text()),
                    "add" | "remove" => {
                        if rest.is_empty() {
                            self.push_notice(&format!("用法: /permissions whitelist {sub} <命令>（支持 * 通配，如 \"git *\"）"));
                            return;
                        }
                        let (message, list) = if sub == "add" {
                            self.apply_command_whitelist_add(rest)
                        } else {
                            self.apply_command_whitelist_remove(rest)
                        };
                        // 热通道 + 落盘
                        self.sync_command_whitelist_override(&list);
                        match crate::runtime::persist_config_edit_to_user_config(|c| {
                            c.general.allowed_commands = list;
                        }) {
                            Ok(()) => self.push_notice(&format!(
                                "{message}\n（已写入 ~/.sinocode/config.toml 并热同步执行器，立即生效）"
                            )),
                            Err(e) => self.push_notice(&format!(
                                "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                            )),
                        }
                    }
                    "clear" => {
                        let message = self.apply_command_whitelist_clear();
                        self.sync_command_whitelist_override(&Vec::new());
                        match crate::runtime::persist_config_edit_to_user_config(|c| {
                            c.general.allowed_commands = Vec::new();
                        }) {
                            Ok(()) => self.push_notice(&format!(
                                "{message}\n（已写入 ~/.sinocode/config.toml 并热同步执行器；白名单语义 = 空列表不限制）"
                            )),
                            Err(e) => self.push_notice(&format!(
                                "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                            )),
                        }
                    }
                    other => self.push_notice(&format!(
                        "未知子命令: whitelist {other}。可用: list, add, remove, clear"
                    )),
                }
            }
            other => self.push_notice(&format!(
                "未知子命令: {other}。可用子命令: list, mode, add, remove, clear, tool, whitelist"
            )),
        }
    }

    /// 解析 per-tool 策略参数（大小写不敏感）
    fn parse_tool_policy(text: &str) -> Option<sinocode_tools::types::PermissionPolicy> {
        use sinocode_tools::types::PermissionPolicy;
        match text.to_ascii_lowercase().as_str() {
            "auto" => Some(PermissionPolicy::Auto),
            "confirm" => Some(PermissionPolicy::Confirm),
            "deny" => Some(PermissionPolicy::Deny),
            _ => None,
        }
    }

    /// per-tool 策略清单文本（含未显式配置时的回退口径说明）
    fn tool_permissions_text(&self) -> String {
        let map = &self.config.agent.tool_permissions;
        let mut s = format!("per-tool 工具策略（{} 项显式配置）：\n", map.len());
        let mut names: Vec<_> = map.keys().collect();
        names.sort();
        for name in names {
            s.push_str(&format!("  {name}: {:?}\n", map[name]));
        }
        if map.is_empty() {
            s.push_str("  （无显式配置——需要审批的工具按 confirm 处理，其余 auto）\n");
        }
        s.push_str(
            "设置: /permissions tool <工具名> <auto|confirm|deny>；clear 恢复默认。\n\
             显式 deny 的工具在 TUI 不弹审批、直接拒；auto 不弹审批直接放行。",
        );
        s
    }

    /// 命令白名单的生效清单文本（含来源标注）
    fn command_whitelist_text(&self) -> String {
        let override_active = self
            .executor
            .allowed_commands_override_handle()
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        let (source, list) = match &override_active {
            Some(v) => ("运行时热更白名单", v.clone()),
            None => (
                "启动配置（config.general.allowed_commands）",
                self.config.general.allowed_commands.clone(),
            ),
        };
        if list.is_empty() {
            return format!("命令白名单：未启用（所有命令不受白名单限制）\n来源: {source}\n启用: /permissions whitelist add <命令>（支持 * 通配）");
        }
        let mut s = format!("命令白名单（{} 项，来源: {source}）：\n", list.len());
        for cmd in &list {
            s.push_str(&format!("  {cmd}\n"));
        }
        s.push_str("语义: 仅清单内命令直接执行，其余命令走审批/拒绝；clear = 清空（不限制）。");
        s
    }

    /// per-tool 策略写入（仅内存）：会话配置副本同步，审批门在下一条消息的
    /// 快照里生效
    pub(super) fn apply_tool_policy_set(
        &mut self,
        tool: &str,
        policy: sinocode_tools::types::PermissionPolicy,
    ) -> String {
        self.config
            .agent
            .tool_permissions
            .insert(tool.to_string(), policy);
        format!("✓ 已设置 {tool} 的工具策略: {policy:?}")
    }

    /// 移除 per-tool 策略（仅内存），恢复默认口径
    pub(super) fn apply_tool_policy_clear(&mut self, tool: &str) -> String {
        if self.config.agent.tool_permissions.remove(tool).is_some() {
            format!("✓ 已清除 {tool} 的显式策略（恢复默认口径）")
        } else {
            format!("ℹ️ {tool} 本就没有显式策略")
        }
    }

    /// 白名单加一条（仅内存）；首条会改变语义，提示里说明
    pub(super) fn apply_command_whitelist_add(&mut self, command: &str) -> (String, Vec<String>) {
        let was_empty = self.config.general.allowed_commands.is_empty();
        let mut list = std::mem::take(&mut self.config.general.allowed_commands);
        if list.iter().any(|c| c == command) {
            self.config.general.allowed_commands = list.clone();
            return (format!("ℹ️ 白名单已存在: {command}"), list);
        }
        list.push(command.to_string());
        self.config.general.allowed_commands = list.clone();
        let mut message = format!("✓ 已加入命令白名单: {command}");
        if was_empty {
            message.push_str(
                "\n⚠ 白名单从「未启用」变为「启用」：此后仅清单内命令直接执行，其余命令将走审批/拒绝。用 /permissions whitelist clear 可回到不限制。",
            );
        }
        self.sync_command_whitelist_override(&list);
        (message, list)
    }

    /// 白名单移除一条（仅内存）
    pub(super) fn apply_command_whitelist_remove(
        &mut self,
        command: &str,
    ) -> (String, Vec<String>) {
        let mut list = std::mem::take(&mut self.config.general.allowed_commands);
        let before = list.len();
        list.retain(|c| c != command);
        self.config.general.allowed_commands = list.clone();
        self.sync_command_whitelist_override(&list);
        if list.len() < before {
            (format!("✓ 已从白名单移除: {command}"), list)
        } else {
            (format!("ℹ️ 白名单中没有: {command}"), list)
        }
    }

    /// 清空白名单（仅内存）。语义 = 空列表不限制
    pub(super) fn apply_command_whitelist_clear(&mut self) -> String {
        self.config.general.allowed_commands = Vec::new();
        self.sync_command_whitelist_override(&Vec::new());
        "✓ 已清空命令白名单（不限制任何命令）".to_string()
    }

    /// 把内存白名单同步到执行器热通道（GUI set_config 同一份语义：空列表 = 不限制）
    fn sync_command_whitelist_override(&self, list: &[String]) {
        let effective = if list.is_empty() {
            None
        } else {
            Some(list.to_vec())
        };
        *self
            .executor
            .allowed_commands_override_handle()
            .write()
            .unwrap_or_else(|e| e.into_inner()) = effective;
    }

    /// `/sandbox`：查看/热切换沙箱设置（严格模式、网络访问）
    ///
    /// 与 GUI 安全页共用同一份 config.sandbox：修改后**就地重建**共享守卫
    /// （所有持有同一 Arc 的审批门立即用上新配置）并落盘 config.toml。
    /// 守卫未装配（测试）时仅落盘，重启后生效。
    fn cmd_sandbox(&mut self, args: &str) {
        let parts: Vec<&str> = args.split_whitespace().collect();
        match parts.as_slice() {
            [] | ["status"] => {
                let s = &self.config.sandbox;
                self.push_notice(&format!(
                    "沙箱设置：
  严格模式 (strict): {}
  网络访问 (network): {}

                     切换: /sandbox strict on|off　/sandbox network on|off
                     严格模式 = 白名单外命令需审批、越界路径硬拒；网络关 = web 工具硬拒。",
                    if s.strict_mode { "开" } else { "关" },
                    if s.network_enabled { "开" } else { "关" },
                ));
            }
            [field, value] => {
                let is_strict = match field.to_ascii_lowercase().as_str() {
                    "strict" => true,
                    "network" => false,
                    other => {
                        self.push_notice(&format!(
                            "[错误] 未知字段: {other}（可选 strict/network）"
                        ));
                        return;
                    }
                };
                let value = match value.to_ascii_lowercase().as_str() {
                    "on" | "开" => true,
                    "off" | "关" => false,
                    other => {
                        self.push_notice(&format!("[错误] 无效值: {other}（on/off）"));
                        return;
                    }
                };
                if is_strict {
                    self.config.sandbox.strict_mode = value;
                } else {
                    self.config.sandbox.network_enabled = value;
                }
                let persist = crate::runtime::persist_config_edit_to_user_config(|c| {
                    if is_strict {
                        c.sandbox.strict_mode = value;
                    } else {
                        c.sandbox.network_enabled = value;
                    }
                });
                let label = format!(
                    "{}={}",
                    if is_strict {
                        "严格模式"
                    } else {
                        "网络访问"
                    },
                    if value { "开" } else { "关" }
                );
                match (&self.sandbox_guard, &persist) {
                    (Some(guard), Ok(())) => {
                        // 就地重建守卫内容：审批门持有的同一 Arc 立即用上新配置
                        let cfg = self.config.clone();
                        let dir = self.executor.context().working_dir.clone();
                        let g = guard.clone();
                        tokio::spawn(async move {
                            crate::runtime::apply_sandbox_settings_in_place(&g, &cfg, &dir).await;
                        });
                        self.push_notice(&format!(
                            "✓ 沙箱 {label}（守卫已热重建，立即生效；config.toml 已写入，GUI 安全页共用）"
                        ));
                    }
                    (None, _) => {
                        self.push_notice(&format!("✓ 沙箱 {label}（守卫未装配，重启后生效）"));
                    }
                    (_, Err(e)) => {
                        self.push_notice(&format!(
                            "✓ 沙箱 {label}（内存已生效，但 {e}——下次启动会回退）"
                        ));
                    }
                }
            }
            other => self.push_notice(&format!(
                "用法: /sandbox [strict|network] [on|off]（当前参数: {other:?}）"
            )),
        }
    }

    /// `/permissions mode`：热切换权限模式并落盘 config.toml
    fn cmd_permissions_mode(&mut self, target: &str) {
        if target.is_empty() {
            let current = self
                .executor
                .permission_mode_handle()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            self.push_notice(&format!(
                "当前权限模式: {current}\n\
                 用法: /permissions mode <strict|recommended|relaxed|full>\n  \
                 strict      全部工具调用需确认\n  \
                 recommended 高风险才确认（默认）\n  \
                 relaxed     仅 Dangerous 级确认\n  \
                 full        全自动放行（谨慎）"
            ));
            return;
        }
        if !matches!(target, "strict" | "recommended" | "relaxed" | "full") {
            self.push_notice(&format!(
                "[错误] 无效权限模式: {target}（可选 strict/recommended/relaxed/full）"
            ));
            return;
        }
        self.set_permission_mode(target);
        // 落盘：GUI 设置页与 REPL `/permissions mode` 共用同一份 config.toml，
        // 三端互通。共享助手按「磁盘现状 + 新模式」写，会话启动快照不会把
        // 另一端运行期间写下的设置悄悄回退。写盘失败不回滚内存——本会话按
        // 用户的意思生效，只是重启后回旧值（与「始终允许」同一取舍）。
        let persist_note = match crate::runtime::persist_permission_mode_to_user_config(target) {
            Ok(()) => {
                "已写入 ~/.sinocode/config.toml（GUI 设置页与 CLI 共用，重启后仍有效）".to_string()
            }
            Err(e) => format!("写盘失败（本会话仍已生效，重启后回旧值）: {e}"),
        };
        self.push_notice(&format!("权限模式已切换为: {target}\n{persist_note}"));
    }

    /// 权限模式热切换（仅内存）：executor 句柄即时生效 + 会话配置副本同步
    ///
    /// 落盘由调用方决定：真实命令写 config.toml，测试不碰磁盘。
    pub(super) fn set_permission_mode(&mut self, mode: &str) {
        *self
            .executor
            .permission_mode_handle()
            .write()
            .unwrap_or_else(|e| e.into_inner()) = mode.to_string();
        self.config.agent.permission_mode = mode.to_string();
    }

    /// 添加一条权限规则（仅内存）。与审批门/「始终允许」用同一份规则集。
    pub(super) fn apply_permission_rule_add(&mut self, list_name: &str, rule: &str) -> String {
        let rules_handle = self.executor.permission_rules_handle();
        let mut guard = rules_handle.write().unwrap_or_else(|e| e.into_inner());
        let target = match list_name {
            "allow" => &mut guard.allow,
            "deny" => &mut guard.deny,
            _ => &mut guard.ask,
        };
        if target.iter().any(|r| r == rule) {
            return format!("ℹ️ 规则已存在于 {list_name} 列表: {rule}");
        }
        target.push(rule.to_string());
        format!("✓ 已添加 {list_name} 规则: {rule}")
    }

    /// 移除匹配的权限规则（仅内存）
    pub(super) fn apply_permission_rule_remove(&mut self, list_name: &str, rule: &str) -> String {
        let rules_handle = self.executor.permission_rules_handle();
        let mut guard = rules_handle.write().unwrap_or_else(|e| e.into_inner());
        let target = match list_name {
            "allow" => &mut guard.allow,
            "deny" => &mut guard.deny,
            _ => &mut guard.ask,
        };
        let before = target.len();
        target.retain(|r| r != rule);
        let removed = before - target.len();
        if removed > 0 {
            format!("✓ 已从 {list_name} 列表移除 {removed} 条规则: {rule}")
        } else {
            format!("ℹ️ 未在 {list_name} 列表中找到规则: {rule}")
        }
    }

    /// 清空权限规则（仅内存）：指定列表或全部
    fn apply_permission_rule_clear(&mut self, list_name: Option<&str>) -> String {
        let rules_handle = self.executor.permission_rules_handle();
        let mut guard = rules_handle.write().unwrap_or_else(|e| e.into_inner());
        match list_name {
            Some("allow") => guard.allow.clear(),
            Some("deny") => guard.deny.clear(),
            Some("ask") => guard.ask.clear(),
            _ => {
                guard.allow.clear();
                guard.deny.clear();
                guard.ask.clear();
            }
        }
        match list_name {
            Some(name) => format!("✓ 已清空 {name} 列表"),
            None => "✓ 已清空所有权限规则".to_string(),
        }
    }

    /// 当前规则集落盘到 ~/.sinocode/permissions.json；失败返回错误摘要
    fn persist_permission_rules(&self) -> Option<String> {
        let rules = self
            .executor
            .permission_rules_handle()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match crate::runtime::save_permission_rules(&rules) {
            Ok(()) => None,
            Err(e) => Some(e.to_string()),
        }
    }

    fn cmd_add_dir(&mut self, args: &str) {
        let raw = args.trim();
        if raw.is_empty() {
            self.push_notice("用法：/add-dir <路径>");
            return;
        }
        let root = self.executor.context().working_dir.clone();
        let candidate = PathBuf::from(raw);
        let absolute = if candidate.is_absolute() {
            candidate
        } else {
            PathBuf::from(&root).join(candidate)
        };
        let canonical = absolute.canonicalize().unwrap_or(absolute);
        if !canonical.exists() {
            self.push_notice(&format!("目录不存在：{}", canonical.display()));
            return;
        }
        let pattern = format!("{}/**", canonical.display());
        self.executor.context().allow_path(&pattern);
        let project_root = Path::new(&root);
        let mut patterns = sinocode_core::path_allowlist::load(project_root);
        if !patterns.iter().any(|p| p == &pattern) {
            patterns.push(pattern.clone());
            if let Err(e) = sinocode_core::path_allowlist::save(project_root, &patterns) {
                self.push_notice(&format!(
                    "已在本会话放行 {}，但持久化失败：{e}",
                    canonical.display()
                ));
                return;
            }
        }
        self.push_notice(&format!(
            "已把目录加入路径白名单：{}\n（模式：{}，跨会话生效）",
            canonical.display(),
            pattern
        ));
    }

    fn mcp_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let mut candidates = vec![
            root.join(".mcp.json"),
            root.join(".sinocode").join("mcp.json"),
            root.join(".claude").join("mcp.json"),
        ];
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".sinocode").join("mcp.json"));
        }
        let mut s = String::from("MCP 配置：\n");
        let mut found = false;
        for path in &candidates {
            if !path.exists() {
                continue;
            }
            found = true;
            match count_mcp_servers(path) {
                Some(count) => s.push_str(&format!("  ✓ {}（{count} 个服务器）\n", path.display())),
                None => s.push_str(&format!(
                    "  ✓ {}（存在，但无法解析 mcpServers）\n",
                    path.display()
                )),
            }
        }
        if !found {
            s.push_str("  未找到 .mcp.json / .sinocode/mcp.json / .claude/mcp.json\n");
        }
        s.push_str("管理：用 CLI 的 /mcp list|add|remove（TUI 启动时按项目级/用户级配置连接）。");
        s
    }

    fn hooks_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let mut candidates = vec![
            root.join(".sinocode").join("settings.json"),
            root.join(".claude").join("settings.json"),
        ];
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".sinocode").join("settings.json"));
        }
        let mut s = String::from("Hooks 配置：\n");
        let mut found = false;
        for path in &candidates {
            if !path.exists() {
                continue;
            }
            found = true;
            match count_hooks(path) {
                Some(count) => s.push_str(&format!("  ✓ {}（{count} 个 hook）\n", path.display())),
                None => s.push_str(&format!(
                    "  ✓ {}（存在，未配置 hooks 字段）\n",
                    path.display()
                )),
            }
        }
        if !found {
            s.push_str("  未找到 settings.json。\n");
        }
        s.push_str("查看明细：CLI 的 /hooks list；配置格式：{\"hooks\": {\"PreToolUse\": [...]}}");
        s
    }

    fn agents_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let mut dirs = vec![root.join(".sinocode").join("agents")];
        dirs.push(root.join(".claude").join("agents"));
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".sinocode").join("agents"));
        }
        let mut s = String::from("自定义 Agent：\n");
        let mut total = 0;
        for dir in &dirs {
            if !dir.is_dir() {
                continue;
            }
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let ext = path.extension().and_then(|e| e.to_str())?;
                    if matches!(ext, "md" | "toml" | "yaml" | "yml") {
                        path.file_stem()
                            .map(|stem| stem.to_string_lossy().to_string())
                    } else {
                        None
                    }
                })
                .collect();
            names.sort();
            if names.is_empty() {
                continue;
            }
            total += names.len();
            s.push_str(&format!("  {}（{}）：\n", dir.display(), names.len()));
            for name in names {
                s.push_str(&format!("    - {name}\n"));
            }
        }
        if total == 0 {
            s.push_str("  未找到自定义 Agent（.sinocode/agents 或 .claude/agents）。\n");
        }
        s.push_str("调用：用 CLI 的 /agent <name> [args]。");
        s
    }

    // =========================================================================
    // 配置与诊断
    // =========================================================================

    fn config_text(&self) -> String {
        let project = sinocode_core::config::SinoCodeConfig::find_config_file();
        let user = sinocode_core::config::SinoCodeConfig::user_config_path_pub();
        let perms = crate::runtime::permissions_file_path();
        let store = dirs::home_dir()
            .map(|home| {
                home.join(".sinocode")
                    .join("sessions")
                    .display()
                    .to_string()
            })
            .unwrap_or_else(|| "(不可用)".to_string());
        let mut s = String::from("配置：\n");
        s.push_str(&format!(
            "  项目配置：{}\n",
            project
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(未找到)".to_string())
        ));
        s.push_str(&format!(
            "  用户配置：{}\n",
            user.map(|p| p.display().to_string())
                .unwrap_or_else(|| "(未找到)".to_string())
        ));
        s.push_str(&format!(
            "  权限规则：{}\n",
            perms
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(不可用)".to_string())
        ));
        s.push_str(&format!("  会话目录：{store}\n"));
        s.push_str(&format!(
            "  当前：模型={} 模式={} 上下文={} Plan={} 推理强度={}\n",
            self.model_name,
            if self.plan_mode { "Plan" } else { "Code" },
            self.context_window,
            self.plan_mode,
            self.reasoning_effort.map(|e| e.as_str()).unwrap_or("默认")
        ));
        s.push_str("修改配置：编辑上述 TOML/JSON，或运行 `/config set <键> <值>`。");
        s
    }

    /// `/config` 入口：无参展示现状，`set <键> <值>` 走 CLI 同一套写盘逻辑
    /// （键白名单、作用域、fail-fast 全部一致，避免两份实现漂移）。
    ///
    /// 写盘成功后重新加载内存配置并同步当前会话状态，让改动即时生效。
    fn cmd_config(&mut self, args: &str) {
        let rest = args.trim();
        if rest.is_empty() {
            self.push_notice(&self.config_text());
            return;
        }
        let mut parts = rest.split_whitespace();
        match parts.next() {
            Some("set") | Some("s") => {
                let key = match parts.next() {
                    Some(k) if !k.is_empty() => k.to_string(),
                    _ => {
                        self.push_notice(
                            "用法：/config set <键> <值> [--scope user|project|active]",
                        );
                        return;
                    }
                };
                let value = match parts.next() {
                    Some(v) if !v.is_empty() => v.to_string(),
                    _ => {
                        self.push_notice(
                            "用法：/config set <键> <值> [--scope user|project|active]",
                        );
                        return;
                    }
                };
                let scope = match parts.next() {
                    Some("--scope") => match parts.next() {
                        Some("user") => crate::cli_args::ScopeArg::User,
                        Some("project") => crate::cli_args::ScopeArg::Project,
                        Some("active") => crate::cli_args::ScopeArg::Active,
                        Some(other) => {
                            self.push_notice(&format!(
                                "未知作用域：{other}。可选 user|project|active"
                            ));
                            return;
                        }
                        None => {
                            self.push_notice("--scope 需要一个值：user|project|active");
                            return;
                        }
                    },
                    Some(other) => {
                        self.push_notice(&format!("未知参数：{other}。用法：/config set <键> <值> [--scope user|project|active]"));
                        return;
                    }
                    None => crate::cli_args::ScopeArg::Active,
                };
                // 复用 CLI 的 handle_config（quiet=true 避免 stdout 污染 TUI 屏幕）
                match crate::commands::handle_config(
                    Some(crate::cli_args::ConfigAction::Set { key, value, scope }),
                    true,
                ) {
                    Ok(()) => {
                        // 写盘成功：重新加载并同步内存态，让本次会话立即看到新值
                        self.reload_config();
                        self.push_notice("⚙️  配置已保存并同步到当前会话。");
                    }
                    Err(e) => {
                        self.push_notice(&format!("设置配置项失败：{e}"));
                    }
                }
            }
            Some(other) => {
                self.push_notice(&format!(
                    "未知 /config 子命令：{other}。用法：/config [set <键> <值>]"
                ));
            }
            None => {}
        }
    }

    /// 重新加载 SinoCodeConfig 并同步到当前会话状态（模型名/上下文/plan/推理强度等）
    fn reload_config(&mut self) {
        let cfg = sinocode_core::config::SinoCodeConfig::load();
        // 模型与默认 provider：仅在用户未在会话里手动切过时跟随配置
        // （会话内的 /model 优先级高于配置文件，避免「改了配置却把模型改回去」）
        if self.model_name == cfg.general.default_model || self.model_name.is_empty() {
            self.model_name = cfg.general.default_model.clone();
        }
        self.context_window = cfg.general.context_window;
        self.plan_mode = cfg.agent.plan_mode;
        self.config = cfg.clone();
        // 推理强度：仅在配置里显式声明了 effort 时跟随
        self.reasoning_effort = None;
        // 权限/沙箱规则已在各自命令里直接落盘，这里只刷新引用
    }

    fn doctor_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let trust = sinocode_core::workspace_trust_status(&root);
        let store_ok = sinocode_core::session_store::SessionStore::default_path().is_ok();
        let config_found = sinocode_core::config::SinoCodeConfig::find_config_file().is_some();
        let perms_found = crate::runtime::permissions_file_path()
            .map(|p| p.exists())
            .unwrap_or(false);
        let git = root.join(".git").exists();
        let reasoning = self.provider.supports_reasoning_effort()
            && sinocode_models::model_catalog::supports_reasoning(&self.model_name);
        let mut s = String::from("TUI 自检：\n");
        s.push_str(&format!("  {} 工作目录：{}\n", ok(git), root.display()));
        s.push_str(&format!(
            "  {} 工作区信任：{}\n",
            ok(trust.is_trusted()),
            trust
        ));
        s.push_str(&format!(
            "  {} 配置文件：{}\n",
            ok(config_found),
            if config_found {
                "已找到"
            } else {
                "使用默认配置"
            }
        ));
        s.push_str(&format!(
            "  {} 权限规则文件：{}\n",
            ok(perms_found),
            if perms_found {
                "存在"
            } else {
                "未创建（使用内置规则）"
            }
        ));
        s.push_str(&format!(
            "  {} 会话存储：{}\n",
            ok(store_ok),
            if store_ok { "可用" } else { "不可用" }
        ));
        s.push_str(&format!(
            "  {} Provider：{:?} / {}\n",
            ok(true),
            self.provider.provider_type(),
            self.model_name
        ));
        s.push_str(&format!(
            "  {} 推理强度支持：{}\n",
            ok(reasoning),
            if reasoning {
                "是"
            } else {
                "否（/think 可能不生效）"
            }
        ));
        s.push_str(&format!(
            "  {} 工具：{} 个；MCP 配置：{}；hooks 配置：{}\n",
            ok(!self.tools.is_empty()),
            self.tools.len(),
            if self.mcp_text().contains('✓') {
                "有"
            } else {
                "无"
            },
            if self.hooks_text().contains('✓') {
                "有"
            } else {
                "无"
            },
        ));
        s.push_str(&format!(
            "  键位配置诊断：{} 条\n",
            self.keymap.diagnostics.len()
        ));
        for diagnostic in self.keymap.diagnostics.iter().take(5) {
            s.push_str(&format!("    - {diagnostic}\n"));
        }
        s.push_str("如某项异常，运行 `sinocode doctor` 获取完整诊断。");
        s
    }

    fn cmd_reload(&mut self) {
        let root = self.executor.context().working_dir.clone();
        let keymap = keymap::Keymap::load(dirs::home_dir().as_deref(), Path::new(&root));
        let diagnostics = keymap.diagnostics.len();
        self.keymap = keymap;
        self.push_notice(&format!(
            "键位配置已重新加载（诊断 {diagnostics} 条）。用 /hotkeys 查看生效值。"
        ));
    }

    fn cmd_theme(&mut self) {
        self.theme = if self.theme == theme::Theme::light() {
            theme::Theme::dark()
        } else {
            theme::Theme::light()
        };
        let name = if self.theme == theme::Theme::light() {
            "浅色"
        } else {
            "深色"
        };
        self.push_notice(&format!("主题已切换为{name}。"));
    }

    fn cmd_history(&mut self, args: &str) {
        let limit = args.trim().parse::<usize>().unwrap_or(20).clamp(1, 100);
        if self.history.is_empty() {
            self.push_notice("暂无输入历史。");
            return;
        }
        let total = self.history.len();
        let mut s = format!("输入历史（共 {total} 条，显示最近 {limit} 条）：\n");
        for (index, entry) in self
            .history
            .iter()
            .enumerate()
            .skip(total.saturating_sub(limit))
        {
            let one_line = entry.replace('\n', " ⏎ ");
            s.push_str(&format!(
                "  {:>4}. {}\n",
                index + 1,
                truncate(&one_line, 160)
            ));
        }
        s.push_str("跨会话持久化于 ~/.sinocode/tui_history.json");
        self.push_notice(&s);
    }

    fn cmd_copy(&mut self) {
        let text = self
            .messages
            .iter()
            .rev()
            .find(|m| {
                m.role == "assistant" && !m.content.as_text().trim_start().starts_with("[系统]")
            })
            .map(|m| m.content.as_text());
        match text {
            Some(text) if !text.trim().is_empty() => match copy_to_clipboard(&text) {
                Ok(()) => self.push_notice(&format!(
                    "已复制最近一条助手回复（{} 字符）。",
                    text.chars().count()
                )),
                Err(e) => self.push_notice(&format!("复制失败：{e}")),
            },
            _ => self.push_notice("没有可复制的助手回复。"),
        }
    }

    fn cmd_changelog(&mut self) {
        let version = env!("CARGO_PKG_VERSION");
        let root = PathBuf::from(&self.executor.context().working_dir);
        let candidates = [
            root.join("CHANGELOG.md"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../CHANGELOG.md"),
        ];
        let found = candidates.iter().find(|path| path.exists());
        let mut s = format!("SinoCode TUI {version}\n");
        match found {
            Some(path) => {
                s.push_str(&format!("更新日志：{}\n", path.display()));
                if let Ok(text) = std::fs::read_to_string(path) {
                    s.push_str("最近条目：\n");
                    for line in text.lines().take(20) {
                        s.push_str(&format!("  {line}\n"));
                    }
                }
            }
            None => s.push_str("未找到 CHANGELOG.md。"),
        }
        self.push_notice(&s);
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 异步任务结果以系统通知回送；任务内不得再借 `&self`。
fn spawn_notice<F>(tx: &mpsc::UnboundedSender<AppEvent>, future: F)
where
    F: Future<Output = String> + Send + 'static,
{
    let tx = tx.clone();
    tokio::spawn(async move {
        let text = future.await;
        let _ = tx.send(AppEvent::CommandNotice(text));
    });
}

impl App {
    /// TUI 退出时把本轮对话落盘（与 CLI/GUI 共用 `~/.sinocode/sessions/`）。
    ///
    /// 此前 TUI 只有显式 `/save` 才写会话文件，导致 TUI 里的对话在 `/resume`
    /// 中完全看不到。这里在退出前落盘一次；`messages` 为空则跳过，
    /// 避免重新产生「0 条内容」的空壳会话。
    pub(crate) async fn persist_session_on_exit(&mut self) {
        if self.messages.is_empty() {
            return;
        }
        let store = match SessionStore::default_path() {
            Ok(store) => store,
            Err(e) => {
                tracing::warn!("TUI 退出保存会话失败：无法初始化会话存储（{e}）");
                return;
            }
        };
        self.persist_session_to(&store).await;
    }

    /// 把当前对话落盘到指定 store（退出路径与测试共用）；空对话直接跳过。
    pub(crate) async fn persist_session_to(&mut self, store: &SessionStore) {
        if self.messages.is_empty() {
            return;
        }
        let id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        self.session_id = Some(id.clone());
        let title = self
            .session_title
            .clone()
            .or_else(|| default_title(&self.messages));
        let project_root = self.project_dir.to_string_lossy().into_owned();
        let mut data = match store.load_existing(&id).await {
            Ok(Some(data)) => data,
            _ => make_session_data(
                &id,
                title.clone(),
                self.messages.clone(),
                &self.model_name,
                &project_root,
            ),
        };
        data.messages = self.messages.clone();
        data.title = title;
        data.model = Some(self.model_name.clone());
        data.updated_at = Utc::now();
        if data.project_root.is_none() {
            data.project_root = Some(project_root);
        }
        if let Err(e) = store.save_data(&data).await {
            tracing::warn!("TUI 退出保存会话 {id} 失败: {e}");
        }
    }
}

fn make_session_data(
    id: &str,
    title: Option<String>,
    messages: Vec<ChatMessage>,
    model: &str,
    project_root: &str,
) -> SessionData {
    let now = Utc::now();
    SessionData {
        id: id.to_string(),
        title,
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::Completed,
        config: sinocode_core::session::SessionConfig::default(),
        messages,
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        model: Some(model.to_string()),
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        project_root: Some(project_root.to_string()),
    }
}

fn default_title(messages: &[ChatMessage]) -> Option<String> {
    messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| {
            // 注入的检索上下文不属于用户说的话，标题里不能带出来
            let text =
                sinocode_core::session_store::strip_retrieved_context_blocks(&m.content.as_text());
            let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            truncate(&one_line, 48)
        })
        .filter(|title| !title.is_empty())
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// 按会话 ID 载入历史会话（后台读盘 + 发 [`AppEvent::SessionLoaded` 的异步路径）
///
/// 供会话选择器（`/resume` 无参）回车后调用，与 `cmd_resume` 的显式 ID 路径共用
/// 同一套落盘读取与事件派发。
pub(crate) fn spawn_load_session_into(tx: &mpsc::UnboundedSender<AppEvent>, session_id: String) {
    let tx = tx.clone();
    tokio::spawn(async move {
        let result: Result<(String, Option<String>, Vec<ChatMessage>), String> = async {
            let store =
                SessionStore::default_path().map_err(|e| format!("无法初始化会话存储：{e}"))?;
            let data = store
                .load_with_continuations(&session_id)
                .await
                .map_err(|e| format!("恢复会话失败（{session_id}）：{e}"))?;
            Ok((session_id, data.title, data.messages))
        }
        .await;
        match result {
            Ok((session_id, title, messages)) => {
                let _ = tx.send(AppEvent::SessionLoaded {
                    session_id,
                    title,
                    messages,
                });
            }
            Err(e) => {
                let _ = tx.send(AppEvent::CommandNotice(e));
            }
        }
    });
}

fn render_tree_node(
    out: &mut String,
    meta: &sinocode_core::session_store::SessionMetadata,
    children: &std::collections::HashMap<
        String,
        Vec<&sinocode_core::session_store::SessionMetadata>,
    >,
    depth: usize,
    visited: &mut std::collections::HashSet<String>,
) {
    if depth > 12 || !visited.insert(meta.id.clone()) {
        return;
    }
    let title = meta.title.as_deref().unwrap_or("(无标题)");
    out.push_str(&format!(
        "{}{}  {}  [{} 条]  {}\n",
        "  ".repeat(depth),
        short_id(&meta.id),
        meta.updated_at.format("%m-%d %H:%M"),
        meta.message_count,
        title
    ));
    if let Some(kids) = children.get(&meta.id) {
        let mut kids = kids.clone();
        kids.sort_by_key(|m| m.updated_at);
        for kid in kids {
            render_tree_node(out, kid, children, depth + 1, visited);
        }
    }
}

fn format_checkpoints(checkpoints: &[sinocode_core::checkpoint::CheckpointMeta]) -> String {
    if checkpoints.is_empty() {
        return "暂无检查点（TUI 尚未启用自动检查点；CLI 的写操作会创建）。".to_string();
    }
    let mut s = format!("检查点（共 {} 个，最新在前）：\n", checkpoints.len());
    for checkpoint in checkpoints.iter().take(20) {
        let files = if checkpoint.affected_files.is_empty() {
            String::new()
        } else {
            format!("  文件：{}", checkpoint.affected_files.join(", "))
        };
        s.push_str(&format!(
            "  {}  {}  {}\n{}",
            short_id(&checkpoint.id),
            checkpoint.created_at.format("%m-%d %H:%M"),
            checkpoint.description,
            if files.is_empty() {
                String::new()
            } else {
                format!("{files}\n")
            }
        ));
    }
    s.push_str("回滚：/rewind <ID|last>");
    s
}

fn count_mcp_servers(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let servers = value
        .get("mcpServers")
        .or_else(|| value.get("mcp_servers"))?;
    servers.as_object().map(|map| map.len())
}

fn count_hooks(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let hooks = value.get("hooks")?.as_object()?;
    Some(
        hooks
            .values()
            .map(|entry| entry.as_array().map(|array| array.len()).unwrap_or(0))
            .sum(),
    )
}

fn git_output(dir: &str, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("无法运行 git：{e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn ok(condition: bool) -> &'static str {
    if condition {
        "✓"
    } else {
        "✗"
    }
}

fn guidance_text(name: &str, args: &str) -> String {
    let args = args.trim();
    match name {
        "import" => format!(
            "/import 需要 CLI 的会话导入能力：\n  sinocode session import {}\n（TUI 内可用 /resume 打开已导入会话）",
            if args.is_empty() { "<文件.jsonl>" } else { args }
        ),
        "share" => "/share 需要分享服务；本地可先导出可读文本自行分发：\n  sinocode session export <会话ID> markdown\nTUI 内也可用 /export <文件.md> 直接落盘。".to_string(),
        "approve" | "reject" | "showplan" => format!(
            "/{name} 依赖 REPL 的计划审批通道；TUI 目前只支持 /plan 切换只读模式。\n请在 CLI/REPL 模式中使用该命令。"
        ),
        "batch" => "/batch 需要 git worktree 隔离，仅在 REPL（默认交互模式）内可用：\n  1. 退出 TUI 后直接运行 sinocode（不带 --tui）\n  2. 在提示符输入：/batch 任务1 | 任务2 | 任务3\nTUI 中可依次发送多个任务（生成期消息会进入队列，但不会并行隔离）。".to_string(),
        "plugins" => format!(
            "插件/技能管理请用 CLI（`plugin install` 从 git 装时必须显式加 --git）：\n  sinocode plugin list\n  sinocode plugin search <关键词>\n  sinocode plugin install <技能名|名称@市场>\n  sinocode plugin install <git URL> --git\n  sinocode plugin install <本地目录> --path\n  sinocode plugin update [名称]\n  sinocode plugin rollback <名称>\n{}\nTUI 的 /agents 可查看项目内自定义 Agent。",
            if args.is_empty() { String::new() } else { format!("（你输入了：{args}）") }
        ),
        "vim" => "TUI 已内置两种模式：Normal（滚动/聚焦卡片）与 Editing（输入）。\nEsc 在两种模式间切换；键位可用 ~/.sinocode/keybindings.json 覆盖，/hotkeys 查看。".to_string(),
        "statusline" => "TUI 状态栏由渲染器固定生成（模型 / 模式 / Token / 会话），当前没有自定义配置项。\n如需改动布局，请修改 crates/sinocode-cli/src/tui/render.rs 的底部状态栏。".to_string(),
        "output-style" => format!(
            "输出风格没有 `config set` 键（`sinocode config set` 只接受白名单键，未知键会直接报错）。\n两种可行方式：\n  1. 在 REPL 交互模式里用 /style {}（会同步注入系统提示词）\n  2. 手写 config.toml 的 [agent] 段：\n       output_style = \"{}\"   # default | explanatory | learning\nTUI 暂未接线该字段，改动后需重启。",
            if args.is_empty() { "default" } else { args },
            if args.is_empty() { "default" } else { args }
        ),
        "terminal-setup" => "终端建议：\n  - 使用 Windows Terminal / iTerm2 / kitty 等支持真彩色与 bracketed paste 的终端\n  - Shift+拖拽 使用终端原生选区；Ctrl+Insert 复制应用选区\n  - 若 End/Home 被终端占用，可在 keybindings.json 重绑 scroll_bottom/scroll_top".to_string(),
        "ide" => "SinoCode 当前没有 IDE 扩展，也没有 `--ide` 参数（该标志不存在，照抄会直接报错）。\n可选替代：\n  - 在终端里运行 sinocode --tui\n  - 用 GUI 桌面版（Tauri 应用，自带文件树与编辑器面板）".to_string(),
        "login" => format!(
            "配置 provider 请用 CLI（`provider add` 必须显式传 --name，密钥推荐走环境变量）：\n  sinocode provider add --name {0} --base-url <地址> --model <模型> --api-key-env <环境变量名> --set-default\n  sinocode provider test {0}\n（明文密钥改用 --key-source plaintext --api-key-stdin，需配合 --yes 确认）\n配置完成后重启 TUI 生效。",
            if args.is_empty() { "<名称>" } else { args },
        ),
        "logout" => format!(
            "移除 provider 或轮换密钥请用 CLI：\n  sinocode provider remove {} --yes\n  sinocode provider list\n",
            if args.is_empty() { "<名称>" } else { args }
        ),
        "upgrade" => "升级方式：\n  sinocode --check-update      （只检查）\n  sinocode --auto-update       （检查并自动下载安装当前平台包）\n  或手动下载：https://gitee.com/chydroid/sinocode/releases\n  源码重装：cargo install --path crates/sinocode-cli --force".to_string(),
        "feedback" => "反馈渠道：\n  https://gitee.com/chydroid/sinocode/issues\n请附上 /doctor 的输出与复现步骤。".to_string(),
        "report" => {
            let mut s = String::from("报告问题：\n  https://gitee.com/chydroid/sinocode/issues\n请附上 /doctor 输出、/changelog 版本与复现步骤。\n");
            if !args.is_empty() {
                s.push_str(&format!("你的描述：{args}\n"));
            }
            s
        }
        "install-github-app" => "GitHub App 安装需要网页授权流程：\n  打开仓库 Settings → Integrations → GitHub Apps；本仓库主站为 Gitee，无需该流程。".to_string(),
        "pr-comments" => format!(
            "查看 PR 评论需要 gh CLI：\n  gh pr view {} --comments\n",
            if args.is_empty() { "<PR编号>" } else { args }
        ),
        "privacy-settings" => "SinoCode 目前没有遥测/上报，也没有 config.toml 的 [privacy] 段（照抄该配置项会报未知键）。\n实际相关的本地数据：\n  - 会话记录  ~/.sinocode/sessions/       （sinocode session delete <ID> 可删）\n  - 运行日志  ~/.sinocode/logs/           （仅保留 7 天，自动清理）\n  - 输入历史  ~/.sinocode/tui_history.json（删除该文件即清空）\nAPI Key 只以环境变量名或明文写在 config.toml，不会外发。".to_string(),
        _ => format!("/{name} 需要 CLI 或外部基础设施，请在 CLI 模式使用；/help 查看 TUI 可用命令。"),
    }
}
