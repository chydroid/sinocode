// =============================================================================
// Slash 命令目录 —— TUI / REPL / GUI 的单一事实源
// =============================================================================
// 命令名、别名、分类、描述、用法与「执行方式」集中在 [`COMMANDS`]：
// `/help`、Tab/补全候选、分发三处共用同一张表。新增命令只需改这里，
// 各端的补全列表和帮助文本会同步出现。
//
// 放在 core 而不是 sinocode-cli，是因为 GUI（Tauri 后端）无法依赖二进制
// crate；此前命令面在 CLI 与 GUI 各写一份，已经出现过「GUI 里 /help 列了
// 却按不下去」的漂移。这里只描述命令，不描述执行：真正的执行分发仍留在
// 各端（TUI 的 `run_local_command`、GUI 的 `commands::slash`）。
//
// 文案约定：目录里的 description/usage 必须端中性，不能写「TUI」「终端」，
// 否则会出现在 GUI 帮助里说不清的场景。端特有的措辞由各端自行包装。
// =============================================================================

/// 命令所在的交互面，用于 help 文本与「执行方式」标签
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// 全屏 TUI
    Tui,
    /// 行式 REPL
    Repl,
    /// Tauri 桌面 GUI
    Gui,
}

impl Surface {
    /// 端名，用于「这条命令在哪里怎么跑」的措辞。帮助文本点名所在端，
    /// 用户才不会在 GUI 里读到一句只解释终端行为的话。
    pub fn label(self) -> &'static str {
        match self {
            Self::Tui => "TUI",
            Self::Repl => "REPL",
            Self::Gui => "GUI",
        }
    }
}

/// 命令分类（/help 分组与展示顺序）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Session,
    Model,
    Context,
    Workspace,
    Config,
    Task,
    Info,
}

impl Category {
    pub fn label(self) -> &'static str {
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

    pub const ORDER: [Self; 7] = [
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
pub enum CommandKind {
    /// 端上本地直接执行，不进模型上下文
    Local,
    /// 构造提示词交给模型
    Prompt,
    /// 需要外部基础设施，给出精确指引
    Guidance,
}

impl CommandKind {
    /// 「执行方式」措辞（`/help <命令>` 用）：同一 kind 在不同端的落地方式不同
    pub fn label(self, surface: Surface) -> &'static str {
        match self {
            Self::Local => match surface {
                Surface::Gui => "GUI 本地执行（不进模型上下文）",
                Surface::Tui => "TUI 本地执行（不进模型上下文）",
                Surface::Repl => "REPL 本地执行（不进模型上下文）",
            },
            Self::Prompt => "构造提示词交给模型",
            Self::Guidance => match surface {
                Surface::Gui => "GUI 需要外部基础设施（会给出精确指引）",
                _ => "需要 CLI/外部基础设施（会给出精确指引）",
            },
        }
    }
}

/// 一条命令的静态描述
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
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

/// 全部斜杠命令（顺序即 /help 展示顺序）
pub const COMMANDS: &[CommandSpec] = &[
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
        "导出会话为 Markdown/JSON/JSONL/HTML 文件",
        "export [路径.md|.json|.jsonl|.html]",
        CommandKind::Local,
    ),
    cmd(
        "runbook",
        &[],
        Category::Session,
        "从系统变更台账生成 Markdown runbook（CLI/REPL 本地执行；GUI/TUI 暂未接入）",
        "runbook",
        CommandKind::Guidance,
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
        "恢复历史会话（无参打开会话选择器，选中即载入；直接回车载入最近一条）",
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
        "派生新会话：无参从选中的用户消息之前分叉（保留源会话），有参整段派生并命名",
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
        "recall",
        &["recall-search"],
        Category::Session,
        "跨会话语义检索历史消息正文（本地嵌入，不只是标题匹配）",
        "recall <检索词>",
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
        "压缩当前上下文（由模型生成摘要，本地执行不发给模型）",
        "compact [压缩指令]",
        CommandKind::Local,
    ),
    cmd(
        "import",
        &[],
        Category::Session,
        "导入 JSONL 会话（保留原 ID 与工作目录）",
        "import <文件.jsonl>",
        CommandKind::Local,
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
        "preview",
        &[],
        Category::Session,
        "按会话 ID 前缀预览已保存会话，不切换当前会话",
        "preview <会话ID前缀>",
        CommandKind::Guidance,
    ),
    cmd(
        "recap",
        &[],
        Category::Session,
        "生成当前会话的回顾摘要（话题/已完成/未完成/结论）",
        "recap",
        CommandKind::Guidance,
    ),
    cmd(
        "quit",
        &["exit", "q"],
        Category::Session,
        "退出交互界面（会话内容请先 /save）",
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
        "查看/设置推理强度（auto|none|minimal|low|medium|high|xhigh|max）",
        "think [级别|auto]",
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
        // 规范名刻意不用 `todo`：core 旧枚举把 "todo" 解析成 /tasks 的别名，
        // 而 GUI 的 gui_executable() 靠「旧枚举是否认识这个名字」判断要不要把
        // 命令列进 /help 与补全下拉——用 `todo` 会让一条 GUI 未接入的命令
        // 混进 GUI 的下拉里（按下无路由）。`todolist` 旧枚举不认识，GUI 会
        // 自动把它挡在下拉外；TUI 里 `/todolist`（规范名）与 `/todo`（别名）
        // 都能命中，因为 TUI 先查目录再回退旧枚举。
        // 同时避开 /tasks 已占用的 `todos` 与 /status 的别名 `progress`。
        "todolist",
        &["todo"],
        Category::Context,
        "查看 todo_write 维护的当前任务清单（只读，不打扰模型工作）",
        "todolist",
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
        "批准当前计划",
        "approve",
        CommandKind::Guidance,
    ),
    cmd(
        "reject",
        &[],
        Category::Context,
        "拒绝当前计划",
        "reject",
        CommandKind::Guidance,
    ),
    cmd(
        "showplan",
        &[],
        Category::Context,
        "查看当前计划步骤",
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
        "agent",
        &[],
        Category::Workspace,
        "调用指定名称的自定义 Agent 执行任务",
        "agent <名称> [参数…]",
        CommandKind::Guidance,
    ),
    cmd(
        "plugins",
        &["plugin"],
        Category::Workspace,
        "插件与技能管理",
        "plugins [list|install|...]",
        CommandKind::Guidance,
    ),
    cmd(
        "task-graph",
        &[],
        Category::Workspace,
        "本会话任务图（状态分布与派生阻塞原因）",
        "task-graph",
        CommandKind::Guidance,
    ),
    cmd(
        "skills",
        &[],
        Category::Workspace,
        "列出已安装技能与调用方式",
        "skills",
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
        "simplify",
        &[],
        Category::Workspace,
        "代码简化分析（复杂度、冗余、过度抽象）",
        "simplify <文件路径>",
        CommandKind::Guidance,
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
        "schedule",
        &[],
        Category::Workspace,
        "登记 cron 定时任务（用户级持久化，跨进程/重启保留；到点由当前宿主执行命令或提示词）",
        "schedule \"<cron 表达式>\" <命令>",
        CommandKind::Local,
    ),
    cmd(
        "loop",
        &[],
        Category::Workspace,
        "登记固定间隔循环任务（用户级持久化，跨进程/重启保留；到点由当前宿主执行命令或提示词）",
        "loop <间隔> <命令>",
        CommandKind::Local,
    ),
    cmd(
        "ambient",
        &[],
        Category::Workspace,
        "后台自主循环：REPL 到点按目标推进一轮（仅本进程，受上限约束）",
        "ambient <start|stop|status> [目标]",
        CommandKind::Guidance,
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
        "thoughts",
        &[],
        Category::Config,
        "折叠/展开思考内容（TUI 与 GUI 同 Ctrl+T）",
        "thoughts",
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
        "Vim 编辑模式（Normal/Editing 双模式）",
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
        &["style"],
        Category::Config,
        "设置输出风格",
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
pub fn canonical(name: &str) -> Option<&'static CommandSpec> {
    let name = name.trim_start_matches('/').to_ascii_lowercase();
    COMMANDS
        .iter()
        .find(|spec| spec.name == name || spec.aliases.iter().any(|alias| *alias == name))
}

/// Tab 补全候选池（规范名 + 全部别名，去 `/`）
pub fn all_names() -> Vec<&'static str> {
    let mut names = Vec::with_capacity(COMMANDS.len() * 2);
    for spec in COMMANDS {
        names.push(spec.name);
        names.extend(spec.aliases.iter().copied());
    }
    names
}

/// `/help` 总览：按分类分组（措辞随交互面变化，条目内容始终同源）
pub fn help_text(surface: Surface) -> String {
    let trigger = match surface {
        Surface::Gui => "输入 / 触发补全",
        _ => "输入 / 后按 Tab 补全",
    };
    let mut s = format!(
        "{} 命令一览（斜杠命令，{trigger}；/help <命令> 查看详情）：\n",
        surface.label()
    );
    for category in Category::ORDER {
        s.push_str(&format!("【{}】\n", category.label()));
        for spec in COMMANDS.iter().filter(|spec| spec.category == category) {
            s.push_str(&format!("  /{:<16} {}\n", spec.name, spec.description));
        }
    }
    s.push_str(match surface {
        Surface::Gui => "提示：本地命令在 GUI 内直接执行；任务命令构造提示词交给模型；设置类命令会打开对应面板。",
        _ => "提示：本地命令直接执行；任务命令构造提示词交给模型；标注「需 CLI」的命令会给出精确指引。",
    });
    s
}

/// `/help <命令>`：单条详情
pub fn command_help(name: &str, surface: Surface) -> Option<String> {
    let spec = canonical(name)?;
    let kind = spec.kind.label(surface);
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
