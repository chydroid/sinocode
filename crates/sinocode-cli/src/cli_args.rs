// =============================================================================
// SinoCode CLI - 命令行参数定义
// =============================================================================

use super::*;
pub use crate::provider_cmd::ScopeArg;

// =============================================================================
// CLI 参数定义
// =============================================================================

/// SinoCode - 快 · 稳 · 强
///
/// AI 开发框架，提供 GUI 与 CLI（含 TUI/REPL）三种开发界面。
/// 完全兼容 Claude Code 插件生态，支持多模型调用。
#[derive(Parser, Debug)]
#[command(
    name = "sinocode",
    version = env!("CARGO_PKG_VERSION"),
    author = "SinoCode Team",
    about = "SinoCode - 快 · 稳 · 强",
    long_about = "AI 开发框架，提供 GUI 与 CLI（含 TUI/REPL）三种开发界面。\n完全兼容 Claude Code 插件生态，支持多模型调用。",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// 用户消息（非交互模式）
    #[arg(short = 'm', long = "message")]
    pub message: Option<String>,

    /// 非交互模式：执行提示词后退出（对标 Claude Code -p）
    #[arg(short = 'p', long = "prompt")]
    pub prompt: Option<String>,

    /// 运行模式（当前仅支持 "rpc"：stdin/stdout JSONL 控制面，§7.9）
    #[arg(long = "mode")]
    pub mode: Option<String>,

    /// 从标准输入读取提示词（用于管道，对标 Claude Code --stdin）
    #[arg(long = "stdin")]
    pub stdin: bool,

    /// 指定使用的模型（留空则使用配置默认模型）
    #[arg(long = "model", default_value = "")]
    pub model: String,

    /// 使用本地模型（Ollama / LM Studio）
    #[arg(long = "oss", default_value_t = false)]
    pub oss: bool,

    /// 项目路径
    #[arg(short = 'P', long = "project")]
    pub project: Option<String>,

    /// Plan 模式：只读探索，不修改文件
    #[arg(long = "plan", default_value_t = false)]
    pub plan: bool,

    /// 恢复之前的会话
    #[arg(long = "resume")]
    pub resume: Option<String>,

    /// 详细输出
    #[arg(short = 'v', long = "verbose", default_value_t = false)]
    pub verbose: bool,

    /// 调试输出（比 --verbose 更详细）
    #[arg(long, global = true, default_value_t = false)]
    pub debug: bool,

    /// 显式启动 TUI 界面（sinocode 不带参数时已默认进入 TUI）
    #[arg(long = "tui", default_value_t = false)]
    pub tui: bool,

    /// 启动经典 REPL（行编辑提示符界面；默认入口是 TUI）
    #[arg(long = "repl", default_value_t = false)]
    pub repl: bool,

    /// Headless 模式：非交互式执行（用于 CI/CD）
    #[arg(long = "headless")]
    pub headless: Option<String>,

    /// 权限模式（配合 Headless 使用）：suggest, auto-edit, full-auto
    #[arg(long = "permission-mode", default_value = "auto-edit")]
    pub permission_mode: String,

    /// 输出格式：text, json, json-stream（逐事件 JSONL）, quiet
    #[arg(short = 'o', long = "output-format", default_value = "text")]
    pub output_format: String,

    /// 努力级别：fast, normal, high, ultra（对标 Claude Code /fast /xhigh）
    #[arg(short = 'e', long = "effort")]
    pub effort: Option<String>,

    /// 最大迭代次数（默认取 config 的 agent.max_iterations，未配置时回落到 200）
    #[arg(long = "max-iterations")]
    pub max_iterations: Option<usize>,

    /// 检查更新
    #[arg(long = "check-update", default_value_t = false)]
    pub check_update: bool,

    /// 自动下载并安装更新
    #[arg(long = "auto-update", default_value_t = false)]
    pub auto_update: bool,

    /// 以 MCP Server 模式运行（通过 stdio 暴露工具给外部 AI Agent）
    #[arg(long = "mcp-server", default_value_t = false)]
    pub mcp_server: bool,

    /// 自动确认所有操作（跳过权限提示，对标 --dangerously-skip-permissions）
    #[arg(long = "yes", default_value_t = false)]
    pub yes: bool,

    /// 退出时不自动保存会话
    #[arg(long = "no-save", default_value_t = false)]
    pub no_save: bool,

    /// 指定配置文件路径（默认: ~/.sinocode/config.toml）
    #[arg(long = "config")]
    pub config: Option<String>,

    /// 将非交互模式输出写入文件（而非 stdout）
    #[arg(long = "output")]
    pub output: Option<String>,

    /// 子命令
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// SinoCode CLI 子命令
#[derive(Subcommand, Debug)]
pub enum Commands {
    /// 配置管理
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },

    /// 大模型提供商（LLM Provider）配置管理
    ///
    /// v1.0.442 新增。此前 CLI 只能读配置、切默认模型，**无法创建任何
    /// provider 条目**，导致只安装 CLI 的用户根本配不出可用的大模型 ——
    /// 必须依赖 GUI 先配好。CLI 与 GUI 共享同一份 `~/.sinocode/config.toml`，
    /// 两边配置实时互通。
    Provider {
        #[command(subcommand)]
        action: provider_cmd::ProviderAction,
    },

    /// 插件管理
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },

    /// 会话管理
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },

    /// 定时任务管理（供 Skill 经已有 run_command 工具调用，不新增模型工具）
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },

    /// 训练轨迹（Training Trace）管理
    ///
    /// 导出 TRL / OpenEnv 可消费的训练样本（JSONL），或查看某会话已落盘的
    /// 全量 token 轨迹。采集需要 `SINOCODE_TRACE_FULL=1`（并按 provider 打开
    /// `return_token_ids`），未开启时侧车目录为空。
    Trace {
        #[command(subcommand)]
        action: TraceAction,
    },

    /// 离线评测（确定性、零网络）
    ///
    /// `canary` 是「故意很小、已知必须通过」的冒烟集：写完代码想确认 harness
    /// 没被改坏时跑它，几秒出结论，任一用例失败即非零退出码。
    Eval {
        #[command(subcommand)]
        action: EvalAction,
    },

    /// 诊断检查（检查配置、API Key、网络、Git 等）
    Doctor,

    /// 显示生效的 TUI 键位表（含覆盖来源与冲突诊断）
    Hotkeys,

    /// 列出可用模型
    Models,

    /// 列出已注册工具
    Tools,

    /// 显示版本信息
    Version,

    /// 显示帮助
    Help,

    /// 生成 Shell 补全脚本（支持 bash/zsh/fish/powershell）
    ///
    /// 示例：
    ///   sinocode completions bash > /etc/bash_completion.d/sinocode
    ///   sinocode completions zsh > "${fpath[1]}/_sinocode"
    ///   sinocode completions fish > ~/.config/fish/completions/sinocode.fish
    ///   sinocode completions powershell | Out-String | Invoke-Expression
    Completions {
        /// 目标 Shell 类型（bash/zsh/fish/powershell/elvish）
        shell: String,
    },

    /// 子代理 worker（内部命令，由 Fork 模式父进程派生）
    ///
    /// 不在帮助中显示，仅供 SubagentManager 调用。
    #[command(hide = true)]
    SubagentWorker {
        /// SubagentConfig JSON 文件路径
        config: String,
        /// 任务文本
        task: String,
    },
}

/// 配置子命令
#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// 显示当前配置
    Show,
    /// 设置配置项
    Set {
        key: String,
        value: String,
        /// 写入作用域：user=用户级，project=项目级，active=当前生效的那份（默认）
        #[arg(long = "scope", default_value = "active")]
        scope: ScopeArg,
    },
    /// 初始化配置
    Init,
    /// 输出配置 JSON Schema（draft 2020-12），供编辑器补全 / CI 校验使用
    Schema {
        /// 改为输出 Markdown 配置目录（与 docs/config-catalog.md 同源）
        #[arg(long)]
        catalog: bool,
    },
}

/// 插件子命令
#[derive(Subcommand, Debug)]
pub enum PluginAction {
    /// 安装插件/技能（支持本地路径、git URL、市场名）
    ///
    /// GitHub 集合仓库（如 mattpocock/skills，含多个 SKILL.md 子目录）可加 `--all` 一次性安装全部技能；
    /// 带子路径的页面 URL（如 `.../tree/main/xxx`）会自动定位到该子目录安装单个技能。
    Install {
        /// 要安装的名称（可以是本地路径、git URL，或 <skill>@<marketplace>）
        name: String,
        /// 从 git URL 安装
        #[arg(long)]
        git: bool,
        /// 从本地路径安装
        #[arg(long)]
        path: bool,
        /// 集合仓库：安装其中全部技能（仅对 git URL 有效）
        #[arg(long)]
        all: bool,
        /// 按提交号安装（仅对 git URL 有效）：复现某一版内容，已装目录会被覆盖
        #[arg(long)]
        commit: Option<String>,
        /// 安装作用域：user 或 project
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 卸载插件/技能
    Uninstall {
        name: String,
        /// 卸载作用域：user 或 project
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 列出已安装插件
    List,
    /// 搜索市场中的技能
    Search { query: String },
    /// 市场管理
    Marketplace {
        #[command(subcommand)]
        action: MarketplaceAction,
    },
    /// 更新已安装的插件/技能
    Update { name: Option<String> },
    /// 回滚到安装记录里的上一版提交（`plugin update` 换掉的那一版）
    Rollback {
        name: String,
        /// 回滚作用域：user 或 project
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 启用插件/技能
    Enable { name: String },
    /// 禁用插件/技能
    Disable { name: String },
}

/// 市场管理子命令
#[derive(Subcommand, Debug)]
pub enum MarketplaceAction {
    /// 添加市场源
    Add { name: String, source: String },
    /// 列出已配置的市场源
    List,
    /// 移除市场源
    Remove { name: String },
    /// 更新市场清单缓存
    Update { name: Option<String> },
}

/// 定时任务子命令
#[derive(Subcommand, Debug)]
pub enum ScheduleAction {
    /// 添加 cron 定时任务
    Add {
        /// 任务名
        #[arg(long)]
        name: String,
        /// 五字段 cron：分 时 日 月 星期（本地时间）
        #[arg(long)]
        cron: String,
        /// 到点载荷（斜杠命令或提示词）
        #[arg(long)]
        command: String,
        /// 来源渠道（feishu/dingtalk/wecom/qq/clawbot）：到点结果回发该渠道
        #[arg(long)]
        channel: Option<String>,
        /// 到点是否新建会话
        #[arg(long)]
        new_session: bool,
    },
    /// 添加固定间隔任务
    Loop {
        #[arg(long)]
        name: String,
        /// 间隔，如 30m / 1h（最小 5s）
        #[arg(long)]
        interval: String,
        #[arg(long)]
        command: String,
        /// 来源渠道（feishu/dingtalk/wecom/qq/clawbot）
        #[arg(long)]
        channel: Option<String>,
        /// 到点是否新建会话
        #[arg(long)]
        new_session: bool,
    },
    /// 添加一次性延迟任务
    Once {
        #[arg(long)]
        name: String,
        #[arg(long)]
        delay_secs: u64,
        #[arg(long)]
        command: String,
        /// 来源渠道（feishu/dingtalk/wecom/qq/clawbot）
        #[arg(long)]
        channel: Option<String>,
        /// 到点是否新建会话
        #[arg(long)]
        new_session: bool,
    },
    /// 列出任务
    List,
    /// 查看某任务的投递回执历史（最新在前）
    History {
        #[arg(long)]
        id: String,
    },
    /// 删除任务
    Remove {
        #[arg(long)]
        id: String,
    },
    /// 启停任务
    Toggle {
        #[arg(long)]
        id: String,
    },
}

/// 会话子命令
#[derive(Subcommand, Debug)]
pub enum SessionAction {
    /// 列出历史会话
    List,
    /// 删除会话
    Delete { id: String },
    /// 导出会话（格式：json（默认）/ markdown / jsonl 开放交换格式）
    Export { id: String, format: Option<String> },
    /// 从开放 JSONL 文件导入会话（sinocode-session-jsonl v1）
    ///
    /// 文件格式见 `SessionStore::export_jsonl`（头行 + 逐条消息 + meta 尾行）。
    /// 导入后会话写入本地会话存储，可用 `sinocode --resume <ID>` 恢复。
    ///
    /// 示例：
    ///   sinocode session import ./backup/my-session.jsonl
    Import {
        /// 开放 JSONL 文件路径
        file: String,
        /// 指定导入后的会话 ID（缺省时使用文件头中的 id）
        #[arg(long)]
        id: Option<String>,
    },
    /// 渲染会话分支树（基于 parent_session_id 父子关系）
    ///
    /// 不带参数：列出所有根会话（无父会话），每行显示其直接子会话数；
    /// 带参数：从指定会话递归渲染整棵子树。
    ///
    /// 示例：
    ///   sinocode session tree
    ///   sinocode session tree <会话ID>
    Tree {
        /// 起点会话 ID（缺省：全部根会话）
        #[arg(long)]
        from: Option<String>,
        /// 最大递归深度（缺省 5，防止过深树刷屏）
        #[arg(long, default_value = "5")]
        depth: u32,
    },
    /// 校验会话的 JSONL 镜像（条目级审计 + 崩溃截断检测 + 重建比对）
    ///
    /// 不带参数：汇总所有会话的镜像状态，只列出异常项；
    /// 带参数：详细校验指定会话，并与 JSON 权威文件逐条比对消息。
    ///
    /// 示例：
    ///   sinocode session verify
    ///   sinocode session verify <会话ID>
    Verify {
        /// 会话 ID（缺省：汇总全部会话）
        id: Option<String>,
    },
    /// 跨会话语义检索（按消息正文召回，不只是标题/ID）
    ///
    /// 本地 TF-IDF 嵌入，无需网络与外部模型。首次检索会预热最近 100 个会话，
    /// 之后同一进程内增量复用。命中按相似度排序，并给出会话 ID 便于 --resume。
    ///
    /// 示例：
    ///   sinocode session search "压缩后任务中断"
    ///   sinocode session search "MCP 超时" --top 5
    Search {
        /// 检索词（自然语言）
        query: String,
        /// 返回条数上限
        #[arg(long, default_value = "10")]
        top: usize,
    },
    /// 查看会话的执行轨迹（本地 JSONL 审计流）
    ///
    /// 轨迹按会话 ID 存在 `~/.sinocode/trajectory/<会话ID>.jsonl`，记录运行
    /// 开始/结束、模型用量、工具调用与每轮收尾。此前只写不读、没有任何导出
    /// 入口；该命令是只读视图，不改动轨迹文件。
    ///
    /// 示例：
    ///   sinocode session trajectory <会话ID>
    ///   sinocode session trajectory <会话ID> --kind tool_call --limit 20
    ///   sinocode session trajectory <会话ID> --json | jq .
    Trajectory {
        /// 会话 ID
        id: String,
        /// 只看某类事件（run_start / model_usage / tool_call / turn_complete / run_end）
        #[arg(long = "kind")]
        kind: Option<String>,
        /// 最多显示多少条（按时间序取最近 N 条；0 = 全部）
        #[arg(long, default_value = "100")]
        limit: usize,
        /// 输出原始 JSONL（每行一条），便于脚本消费
        #[arg(long)]
        json: bool,
    },
}

/// 训练轨迹子命令
#[derive(Subcommand, Debug)]
pub enum TraceAction {
    /// 从评测报告导出训练样本（默认脱敏）
    ///
    /// 报告由 `sinocode-evals` 产出（`EvalReport` JSON）。导出器按 `case_id`
    /// 关联 `<SINOCODE_HOME>/trace/<case_id>.jsonl`，逐条校验后写出
    /// `<case_id>.training_trace.jsonl`。`reward` 为 null 表示该样本未被评分，
    /// 不会被写成 0。
    ///
    /// 示例：
    ///   sinocode trace export report.json --out-dir ./training-traces
    Export {
        /// 评测报告 JSON 路径
        report: String,
        /// 输出目录
        #[arg(long, default_value = "training-traces")]
        out_dir: String,
        /// 关闭脱敏（仅在受控环境、明确知情时使用）
        #[arg(long)]
        no_redact: bool,
    },
    /// 查看某会话已落盘的训练轨迹概览
    ///
    /// 示例：
    ///   sinocode trace show my-session-id --limit 5
    Show {
        /// 会话 ID（与评测 case_id 一致）
        session: String,
        /// 最多显示多少轮（按写入顺序取最后 N 轮；0 = 全部）
        #[arg(long, default_value = "10")]
        limit: usize,
        /// 输出原始 JSONL（每行一条），便于脚本消费
        #[arg(long)]
        json: bool,
    },
    /// 查看 trace 目录与采集开关状态
    Status,
}

/// 离线评分子命令
#[derive(Subcommand, Debug)]
pub enum EvalAction {
    /// 跑 canary 冒烟集（3 个确定性用例，全过才算通过）
    ///
    /// 用例覆盖「写文件 → 读回」「编辑既有文件」「纯文本收尾（无工具）」三条主链路，
    /// 零网络、零 API Key。任一失败即非零退出码，可直接当 CI 门禁：
    ///
    ///   sinocode eval canary
    Canary,
}
