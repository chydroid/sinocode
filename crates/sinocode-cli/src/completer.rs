// =============================================================================
// SinoCode CLI - Rustyline 补全器
// =============================================================================
// 为终端交互提供斜杠命令（slash command）补全：Tab 展开/循环候选，
// 输入过程中用内联 hint 提示首个匹配命令；回车时若仍是命令前缀，
// 直接按首个匹配命令提交（与 TUI 下拉的 Enter 语义一致）。
//
// 特性：
// 1. 内置命令补全（/help, /model, /exit 等）
// 2. 自定义命令补全（从 .claude/commands/ 和 .sinocode/commands/ 加载）
// 3. 补全仅在输入以 / 开头时触发
// 4. 兼容 命令格式
// =============================================================================

use rustyline::completion::Completer;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::Helper;
use std::borrow::Cow;
use std::cell::RefCell;
#[cfg(windows)]
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::Instant;

/// 多行输入块的开标记（首行独占一行）
fn is_multiline_open(line: &str) -> bool {
    matches!(line.trim(), "```" | "'''")
}

/// 多行输入块的闭标记（末行独占一行）
fn is_multiline_close(line: &str) -> bool {
    matches!(line.trim(), "```" | "'''" | "--")
}

/// `line` 是「已闭合的多行块」时返回剥掉首尾标记行的正文，否则 `None`。
///
/// 只有开标记一行（还没开始写正文/闭标记）不算闭合——Validator 靠它区分
/// 「Enter 继续输入」与「Enter 提交整块」。
pub(crate) fn multiline_body(line: &str) -> Option<String> {
    let mut lines = line.lines();
    if !is_multiline_open(lines.next()?) {
        return None;
    }
    if !is_multiline_close(lines.next_back()?) {
        return None;
    }
    Some(lines.collect::<Vec<_>>().join("\n"))
}

/// 处于未闭合多行块中（Enter 应换行继续输入，而非提交）
pub(crate) fn multiline_incomplete(line: &str) -> bool {
    is_multiline_open(line.lines().next().unwrap_or("")) && multiline_body(line).is_none()
}

/// CLI 专属分发分支（不在核心 `SlashCommand` 枚举里的命令）
///
/// 内置命令的主列表在运行时从核心 `list_commands_with_category()` 生成
/// （提示词类 /tests /docs /fix、工作流类 /verify /goal /cost 等此前缺失 16+ 条）；
/// 这里只保留 CLI 分发器自己独有的分支。
const CLI_EXTRAS: &[(&str, &str)] = &[
    ("/help", "显示帮助信息（/help <cmd> 查看特定命令详细帮助）"),
    ("/history", "显示最近使用的命令历史"),
    ("/exit", "退出 SinoCode"),
    ("/quit", "退出 SinoCode"),
    ("/model", "切换模型"),
    ("/models", "列出所有可用模型"),
    (
        "/provider",
        "管理大模型提供商（list / show / use / test / path）",
    ),
    ("/plan", "切换 Plan 模式"),
    ("/approve", "批准当前计划"),
    ("/reject", "拒绝当前计划"),
    ("/showplan", "显示当前计划步骤"),
    ("/recap", "生成会话回顾摘要"),
    ("/ambient", "环境上下文"),
    ("/think", "切换扩展思考模式"),
    ("/fast", "快速模式"),
    ("/normal", "标准模式"),
    ("/high", "高级模式"),
    ("/ultra", "超级模式"),
    ("/simplify", "代码简化分析"),
    ("/status", "显示当前状态"),
    ("/checkpoints", "列出所有检查点"),
    ("/branch", "在指定消息处开分支（保留后缀可切换）"),
    ("/tree", "查看分支与上下文编辑"),
    ("/checkout", "切换到指定分支"),
    ("/context-edit", "编辑未来上下文（原始历史不变）"),
    ("/sessions", "列出所有已保存的会话"),
    ("/preview", "预览指定会话"),
    ("/schedule", "添加定时任务"),
    ("/loop", "添加循环任务"),
    ("/task-graph", "显示本会话任务图（任务 / 状态 / 阻塞原因）"),
    ("/batch", "并行执行多个任务"),
    ("/context", "显示上下文使用情况"),
    ("/tools-audit", "审计工具 Token 成本"),
    ("/capture", "真实 token 捕获与沙箱拦截统计"),
    ("/diff", "显示 Git 变更"),
    ("/changes", "显示当前会话修改的文件"),
    ("/agents", "列出自定义 Agent"),
    ("/agent", "调用自定义 Agent"),
    (
        "/skills",
        "列出全部已安装技能（消息中用 @skill:<名称> 显式调用）",
    ),
    ("/plugin", "插件/技能管理"),
    ("/permissions", "权限规则管理"),
    ("/hooks", "Hooks 配置查看"),
    ("/mcp", "MCP 服务器管理"),
    ("/trust", "工作区信任管理（status / 信任 / off）"),
    ("/resume", "恢复指定会话（last 或会话 ID）"),
];

/// 斜杠命令补全器
///
/// 持有当前可用的命令列表（内置 + 自定义）。
/// 自定义命令可通过 `set_custom_commands` 动态更新。
pub struct SlashCommandCompleter {
    /// 内置命令（核心枚举 + CLI 专属分支），`new()` 时生成
    builtin: Vec<String>,
    /// 自定义命令名（不含 / 前缀）
    custom_commands: RefCell<Vec<String>>,
    /// 最近一次渲染刷新时间：供 [`PasteAwareEnter`] 区分粘贴突发与人工 Enter。
    ///
    /// rustyline 的 Windows 输入走 Win32 控制台 API，没有 bracketed paste：
    /// 粘贴文本里的换行会作为 Enter 提交。粘贴的按键间隔 <5ms、人工按键
    /// ≥30ms，因此用「上一次 hint 刷新」的时间做判定。Unix 上 bracketed
    /// paste 正常工作，该时钟不参与判定。
    #[cfg(windows)]
    paste_clock: Option<Arc<Mutex<Instant>>>,
}

impl SlashCommandCompleter {
    /// 创建新的补全器
    pub fn new() -> Self {
        // 主列表以核心枚举为准（list_commands_with_category），CLI 专属分支补充——
        // 此前是手写常量且缺 /tests /docs /fix /verify /goal 等 16+ 条，
        // 与 /help 输出和实际分发都不一致
        let mut builtin: Vec<String> = sinocode_core::slash_commands::list_commands_with_category()
            .into_iter()
            .map(|c| format!("/{}", c.name))
            .collect();
        for (name, _) in CLI_EXTRAS {
            if !builtin.iter().any(|n| n == name) {
                builtin.push(name.to_string());
            }
        }
        Self {
            builtin,
            custom_commands: RefCell::new(Vec::new()),
            #[cfg(windows)]
            paste_clock: None,
        }
    }

    /// 接入粘贴突发时钟（REPL 输入线程创建编辑器时调用）。
    ///
    /// 时钟在每次 [`Hinter::hint`] 刷新时更新；Enter 的
    /// [`PasteAwareEnter`] 处理函数读取它判断「这次 Enter 是否紧跟前一个按键」。
    #[cfg(windows)]
    pub fn with_paste_clock(mut self, clock: Arc<Mutex<Instant>>) -> Self {
        self.paste_clock = Some(clock);
        self
    }

    /// 更新自定义命令列表
    ///
    /// 在加载完 `.claude/commands/` 和 `.sinocode/commands/` 后调用。
    pub fn set_custom_commands(&self, names: Vec<String>) {
        *self.custom_commands.borrow_mut() = names;
    }

    /// 获取所有候选命令（内置 + 自定义），已去重
    fn all_candidates(&self) -> Vec<String> {
        let mut cmds: Vec<String> = self.builtin.clone();
        let custom = self.custom_commands.borrow();
        for name in custom.iter() {
            let full = format!("/{}", name);
            if !cmds.contains(&full) {
                cmds.push(full);
            }
        }
        cmds
    }

    /// 取出「命令名阶段」的输入：整行以 `/` 开头且还没有空格（未进入参数）。
    ///
    /// 非 `/` 开头或带空格的 `/model gpt` 都不算，返回 `None`。
    fn slash_query<'a>(&self, line: &'a str) -> Option<&'a str> {
        if !line.starts_with('/') || line.contains(char::is_whitespace) {
            return None;
        }
        Some(line)
    }

    /// 首个匹配命令；已精确命中某个命令时返回 `None`（无需补全）。
    ///
    /// REPL 的 Enter 语义：用户只输入了命令前缀（如 `/h`）时，回车直接执行
    /// 第一项匹配命令（与 TUI 下拉一致）；精确命令 / 带参数的行原样提交。
    pub fn first_match(&self, line: &str) -> Option<String> {
        let query = self.slash_query(line)?;
        let first = self
            .all_candidates()
            .into_iter()
            .find(|cmd| cmd.starts_with(query))?;
        (first != query).then_some(first)
    }
}

impl Default for SlashCommandCompleter {
    fn default() -> Self {
        Self::new()
    }
}

impl Completer for SlashCommandCompleter {
    type Candidate = String;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Self::Candidate>)> {
        // 仅在输入以 / 开头时触发补全
        if !line.starts_with('/') {
            return Ok((0, Vec::new()));
        }

        // 获取当前光标位置前的内容
        let prefix = &line[..pos];

        // 只补全第一个词（命令名部分），不补全参数
        // 如果已有空格，说明已进入参数输入阶段，不补全
        if prefix.contains(' ') {
            return Ok((0, Vec::new()));
        }

        // 计算补全起始位置（从 / 开始）
        let start = 0;

        // 过滤匹配的命令
        let candidates: Vec<String> = self
            .all_candidates()
            .into_iter()
            .filter(|cmd| cmd.starts_with(prefix))
            .collect();

        Ok((start, candidates))
    }
}

impl Hinter for SlashCommandCompleter {
    type Hint = String;

    /// 行内 ghost 提示（rustyline 无法逐键弹候选列表，用内联提示近似 Claude 的
    /// 「边输入边提示」）：输入 `/` 或命令前缀时，把首个匹配命令的剩余部分
    /// 以暗色跟在光标后；Tab 仍可展开完整候选列表。
    fn hint(&self, line: &str, pos: usize, _ctx: &rustyline::Context<'_>) -> Option<Self::Hint> {
        // 每次刷新都记一次时间：粘贴的字符会逐个触发刷新，间隔在微秒级；
        // 人工按键之后到 Enter 的反应时间远大于突发窗口。
        #[cfg(windows)]
        if let Some(clock) = &self.paste_clock {
            *clock.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        }
        // 只在光标位于行尾时提示，避免在行中编辑时显示误导性的后缀
        if pos != line.len() {
            return None;
        }
        // 多行块未闭合：行内提示结束标记（旧逐行模式的入口提示移到这里，
        // 整块在同一缓冲里编辑，主循环无法在模式入口插打印）
        if multiline_incomplete(line) {
            return Some("  （多行输入：Enter 换行，``` / ''' / -- 结束）".to_string());
        }
        let query = self.slash_query(line)?;
        let first = self
            .all_candidates()
            .into_iter()
            .find(|cmd| cmd.starts_with(query))?;
        (first != query).then(|| first[query.len()..].to_string())
    }
}

impl Highlighter for SlashCommandCompleter {
    /// 提示符青色在**渲染时**注入，绝不能预烘焙进传给 `readline` 的字符串：
    /// rustyline 14 的 Windows 控制台后端按裸 unicode-width 计算提示符占位
    /// （不剥离 ANSI 转义），预烘焙会把 `\x1b[1;36m`+`\x1b[0m` 多算成 9 个
    /// 可见列，光标落在提示符右侧 9 列的“幽灵空格”处且 Backspace 删不掉
    /// （2026-11-21 用户反馈）。highlight 输出走剥转义的宽度计算，无此问题；
    /// 非 TTY / NO_COLOR 时 rustyline 不调用本方法，提示符天然为纯文本。
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        default: bool,
    ) -> Cow<'b, str> {
        if default && prompt.starts_with("sinocode>") {
            Cow::Owned(format!("\x1b[1;36m{prompt}\x1b[0m"))
        } else {
            Cow::Borrowed(prompt)
        }
    }

    /// hint 与正文同色时容易被误认为已输入内容；显式染成暗灰。
    /// rustyline 只在终端启用颜色时调用本方法，重定向输出时不会带转义序列。
    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        Cow::Owned(format!("\x1b[90m{hint}\x1b[0m"))
    }
}

impl Validator for SlashCommandCompleter {
    /// 多行块整块留在同一编辑缓冲里：未闭合时 Enter 插换行继续输入，
    /// 闭合后才提交。这样 rustyline 默认的 ↑↓（LineUpOrPreviousHistory /
    /// LineDownOrNextHistory）在块内移行、首/末行边界翻历史，与 TUI 同语义。
    fn validate(&self, ctx: &mut ValidationContext) -> rustyline::Result<ValidationResult> {
        if multiline_incomplete(ctx.input()) {
            Ok(ValidationResult::Incomplete)
        } else {
            Ok(ValidationResult::Valid(None))
        }
    }
}

impl Helper for SlashCommandCompleter {}

/// Windows REPL：把「粘贴突发里的 Enter」改成插入换行。
///
/// rustyline 的 Windows 后端没有 bracketed paste，终端粘贴文本里的每个换行
/// 都会走默认 Enter 绑定（`AcceptOrInsertLine`）逐行提交。这里在默认绑定之前
/// 拦截：若 Enter 距上一次渲染刷新 ≤ [`crate::terminal::PASTE_BURST_WINDOW`]，
/// 说明它紧跟在一串粘贴字符之后，插入换行；否则返回 `None` 回落默认提交。
///
/// 只在 Windows 绑定（Unix 的 bracketed paste 会直接把整段文本交给编辑器）。
#[cfg(windows)]
pub(crate) struct PasteAwareEnter {
    clock: Arc<Mutex<Instant>>,
}

#[cfg(windows)]
impl PasteAwareEnter {
    pub(crate) fn new(clock: Arc<Mutex<Instant>>) -> Self {
        Self { clock }
    }
}

/// 距上一次刷新不超过突发窗口 → 这次 Enter 属于粘贴（纯函数，便于单测）。
#[cfg(windows)]
fn enter_is_paste_burst(elapsed: std::time::Duration) -> bool {
    elapsed <= crate::terminal::PASTE_BURST_WINDOW
}

#[cfg(windows)]
impl rustyline::ConditionalEventHandler for PasteAwareEnter {
    fn handle(
        &self,
        _ev: &rustyline::Event,
        _n: rustyline::RepeatCount,
        _positive: bool,
        _ctx: &rustyline::EventContext,
    ) -> Option<rustyline::Cmd> {
        let elapsed = self
            .clock
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or(std::time::Duration::MAX);
        if enter_is_paste_burst(elapsed) {
            Some(rustyline::Cmd::Insert(1, "\n".to_string()))
        } else {
            None // 回落默认 AcceptOrInsertLine
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 内置列表此前手写常量，缺 /tests /docs /fix /verify /goal 等 16+ 条
    /// 可执行命令——现在运行时从核心枚举生成，这里钉住关键命令在场
    #[test]
    fn builtin_candidates_cover_core_commands() {
        let cmds = SlashCommandCompleter::new().all_candidates();
        for want in [
            "/tests",
            "/docs",
            "/fix",
            "/explain",
            "/refactor",
            "/optimize",
            "/commit",
            "/security",
            "/verify",
            "/diagnostics",
            "/goal",
            "/max",
            "/distill",
            "/compose",
            "/cost",
            "/compact",
            "/progress",
            "/clear",
            "/save",
            "/export",
            "/runbook",
            "/rewind",
            "/branch",
            "/tree",
            "/checkout",
            "/context-edit",
            "/undo",
            "/redo",
            "/mode",
            "/tasks",
            "/memory",
            "/init",
            "/test",
            "/help",
            "/batch",
            "/task-graph",
            "/resume",
            "/ambient",
            "/simplify",
        ] {
            assert!(cmds.contains(&want.to_string()), "补全列表缺 {want}");
        }
    }

    use rustyline::history::DefaultHistory;

    /// 构造测试用 Context（空历史）
    fn make_ctx(history: &DefaultHistory) -> rustyline::Context<'_> {
        rustyline::Context::new(history)
    }

    #[test]
    fn test_complete_slash_prefix() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        // 输入 "/" 应返回所有命令
        let (start, candidates) = completer.complete("/", 1, &ctx).unwrap();
        assert_eq!(start, 0);
        assert!(!candidates.is_empty());
        assert!(candidates.iter().all(|c| c.starts_with('/')));
    }

    #[test]
    fn test_complete_partial_command() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        // 输入 "/mo" 应匹配 /model 和 /models
        let (start, candidates) = completer.complete("/mo", 3, &ctx).unwrap();
        assert_eq!(start, 0);
        assert!(candidates.contains(&"/model".to_string()));
        assert!(candidates.contains(&"/models".to_string()));
        // 不应包含 /help
        assert!(!candidates.contains(&"/help".to_string()));
    }

    #[test]
    fn test_complete_exact_command() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        let (_, candidates) = completer.complete("/help", 5, &ctx).unwrap();
        assert!(candidates.contains(&"/help".to_string()));
    }

    #[test]
    fn test_no_complete_non_slash() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        // 非斜杠命令不补全
        let (_, candidates) = completer.complete("hello", 5, &ctx).unwrap();
        assert!(candidates.is_empty());
    }

    #[test]
    fn test_no_complete_after_space() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        // 已有空格（参数阶段）不补全
        let (_, candidates) = completer.complete("/model gpt", 10, &ctx).unwrap();
        assert!(candidates.is_empty());
    }

    #[test]
    fn test_complete_no_match() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        let (_, candidates) = completer.complete("/xyz", 4, &ctx).unwrap();
        assert!(candidates.is_empty());
    }

    #[test]
    fn test_custom_commands_included() {
        let completer = SlashCommandCompleter::new();
        completer.set_custom_commands(vec!["mycommand".to_string(), "review-pr".to_string()]);
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);

        let (_, candidates) = completer.complete("/my", 3, &ctx).unwrap();
        assert!(candidates.contains(&"/mycommand".to_string()));

        let (_, candidates) = completer.complete("/review", 7, &ctx).unwrap();
        // 应同时匹配内置 /review 和自定义 /review-pr
        assert!(candidates.contains(&"/review".to_string()));
        assert!(candidates.contains(&"/review-pr".to_string()));
    }

    #[test]
    fn test_custom_command_dedup() {
        let completer = SlashCommandCompleter::new();
        // 如果自定义命令与内置命令同名，不应重复
        completer.set_custom_commands(vec!["help".to_string()]);
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        let (_, candidates) = completer.complete("/help", 5, &ctx).unwrap();
        let help_count = candidates.iter().filter(|c| c.as_str() == "/help").count();
        assert_eq!(help_count, 1);
    }

    #[test]
    fn first_match_expands_incomplete_command_only() {
        let completer = SlashCommandCompleter::new();
        assert_eq!(completer.first_match("/hel").as_deref(), Some("/help"));
        assert_eq!(completer.first_match("/help"), None, "精确命令应原样提交");
        assert_eq!(completer.first_match("/model gpt"), None, "参数阶段不补全");
        assert_eq!(completer.first_match("hello"), None);
        assert_eq!(completer.first_match("/zzz"), None);
        assert!(
            completer.first_match("/").is_some(),
            "只输入 / 应按第一项展开"
        );
    }

    #[test]
    fn hint_shows_rest_of_first_match_at_line_end() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        let hint = completer.hint("/hel", 4, &ctx).expect("应给出内联提示");
        assert_eq!(format!("/hel{hint}"), "/help");
        assert_eq!(completer.hint("/help", 5, &ctx), None, "精确命中不提示");
        assert_eq!(completer.hint("/hel", 2, &ctx), None, "光标不在行尾不提示");
        assert_eq!(completer.hint("/model gpt", 10, &ctx), None);
        assert_eq!(completer.hint("hello", 5, &ctx), None);
    }

    #[test]
    fn test_all_candidates_contains_builtins() {
        let completer = SlashCommandCompleter::new();
        let candidates = completer.all_candidates();
        // 验证几个关键命令存在
        assert!(candidates.contains(&"/help".to_string()));
        assert!(candidates.contains(&"/exit".to_string()));
        assert!(candidates.contains(&"/model".to_string()));
        assert!(candidates.contains(&"/compact".to_string()));
    }

    #[test]
    fn multiline_body_strips_open_and_close_lines() {
        assert_eq!(
            multiline_body("```\nhello\nworld\n```").as_deref(),
            Some("hello\nworld")
        );
        assert_eq!(multiline_body("'''\na\n--").as_deref(), Some("a"));
        assert_eq!(multiline_body("```\n```").as_deref(), Some(""));
        assert_eq!(multiline_body("```"), None, "单独开标记行未闭合");
        assert_eq!(multiline_body("```\nhello"), None, "未闭合");
        assert_eq!(multiline_body("hello\n```"), None, "无开标记");
        assert_eq!(
            multiline_body("```rust\nhello\n```"),
            None,
            "开标记须独占一行"
        );
        assert_eq!(
            multiline_body("```\n  indented\n```").as_deref(),
            Some("  indented"),
            "正文缩进保留"
        );
    }

    #[test]
    fn multiline_incomplete_drives_enter_newline_until_closed() {
        // 普通输入永远一次 Enter 提交
        assert!(!multiline_incomplete("hello"));
        assert!(!multiline_incomplete("/model gpt"));
        assert!(!multiline_incomplete(""));
        // 开标记后 Enter 换行继续，整块留在同一缓冲
        assert!(multiline_incomplete("```"));
        assert!(multiline_incomplete("```\n"));
        assert!(multiline_incomplete("```\nhello\nworld"));
        assert!(multiline_incomplete("'''\nhello"));
        // 闭标记行出现后 Enter 提交整块
        assert!(!multiline_incomplete("```\nhello\n```"));
        assert!(!multiline_incomplete("```\nhello\n--"));
        assert!(!multiline_incomplete("'''\nhello\n'''"));
        assert!(!multiline_incomplete("```\n```"));
    }

    #[test]
    fn hint_guides_multiline_close_and_stays_out_of_slash_hints() {
        let completer = SlashCommandCompleter::new();
        let history = DefaultHistory::new();
        let ctx = make_ctx(&history);
        let hint = completer.hint("```", 3, &ctx).expect("开标记应给结束提示");
        assert!(hint.contains("--"), "提示应含结束标记: {hint}");
        assert!(completer.hint("```\nhello", 9, &ctx).is_some());
        assert_eq!(
            completer.hint("```\nhello\n```", 13, &ctx),
            None,
            "闭合后不提示"
        );
        // 光标不在缓冲尾（块中间行编辑）不提示
        assert_eq!(completer.hint("```\nhello", 4, &ctx), None);
        // 斜杠 hint 不受影响
        assert!(completer.hint("/hel", 4, &ctx).is_some());
    }

    /// 回归（2026-11-21）：提示符必须是纯文本，颜色只能由 highlight_prompt
    /// 在渲染时注入。预烘焙 ANSI 会被 rustyline Windows 后端多算 9 个可见列，
    /// 在提示符与首个输入字符之间留出删不掉的“幽灵空格”。
    #[test]
    fn repl_prompt_is_plain_text_and_highlight_injects_color() {
        let completer = SlashCommandCompleter::new();
        let prompt = "sinocode> ";
        // 传给 readline 的字符串不得含任何转义序列（宽度 = 可见宽度 10）
        assert!(!prompt.contains('\x1b'));
        assert_eq!(prompt.chars().count(), 10);
        // 默认提示符渲染时着青色，且剥掉转义后与原文逐字一致
        let hl = completer.highlight_prompt(prompt, true);
        assert_eq!(hl.as_ref(), "\x1b[1;36msinocode> \x1b[0m");
        assert_eq!(hl.replace("\x1b[1;36m", "").replace("\x1b[0m", ""), prompt);
        // 非默认提示符（如 reverse-i-search）原样透传，不误上色
        assert_eq!(
            completer.highlight_prompt("(search)`x': ", false),
            "(search)`x': "
        );
        // 其它字符串即使 default=true 也不上色（只认 REPL 提示符前缀）
        assert_eq!(completer.highlight_prompt("? ", true), "? ");
    }

    /// Windows REPL 粘贴突发：紧跟刷新的 Enter 插换行，人工 Enter 回落默认提交。
    #[cfg(windows)]
    #[test]
    fn paste_aware_enter_uses_shared_burst_window() {
        assert!(enter_is_paste_burst(std::time::Duration::from_millis(1)));
        assert!(enter_is_paste_burst(std::time::Duration::from_millis(20)));
        assert!(!enter_is_paste_burst(std::time::Duration::from_millis(120)));
        assert_eq!(
            crate::terminal::PASTE_BURST_WINDOW,
            std::time::Duration::from_millis(30),
            "TUI/REPL 必须共用同一突发窗口"
        );
    }
}
