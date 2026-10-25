// =============================================================================
// SinoCode CLI - Rustyline 补全器
// =============================================================================
// 为终端交互提供斜杠命令（slash command）的 Tab 补全。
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
use rustyline::validate::Validator;
use rustyline::Helper;
use std::cell::RefCell;

/// 内置斜杠命令列表
///
/// 与 handle_slash_command 中的 match 分支保持一致。
/// 每个元素是 (命令名, 简短描述)。
const BUILTIN_COMMANDS: &[(&str, &str)] = &[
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
    ("/compact", "手动压缩上下文"),
    ("/recap", "生成会话回顾摘要"),
    ("/think", "切换扩展思考模式"),
    ("/fast", "快速模式"),
    ("/normal", "标准模式"),
    ("/high", "高级模式"),
    ("/ultra", "超级模式"),
    ("/review", "代码审查"),
    ("/simplify", "代码简化分析"),
    ("/init", "生成项目指令初稿"),
    ("/status", "显示当前状态"),
    ("/clear", "清空对话历史"),
    ("/rewind", "回滚到指定检查点"),
    ("/undo", "撤销最近一次写操作"),
    ("/redo", "重做最近一次被撤销的操作"),
    ("/test", "测试驱动修复循环"),
    ("/checkpoints", "列出所有检查点"),
    ("/save", "保存当前会话"),
    ("/sessions", "列出所有已保存的会话"),
    ("/preview", "预览指定会话"),
    ("/schedule", "添加定时任务"),
    ("/loop", "添加循环任务"),
    ("/tasks", "列出所有定时任务"),
    ("/task-graph", "显示本会话任务图（任务 / 状态 / 阻塞原因）"),
    ("/style", "设置输出风格"),
    ("/batch", "并行执行多个任务"),
    ("/export", "导出当前会话为 Markdown/JSON"),
    ("/context", "显示上下文使用情况"),
    ("/cost", "显示 Token 用量与成本估算"),
    ("/tools-audit", "审计工具 Token 成本"),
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
    ("/memory", "记忆文件管理"),
    ("/hooks", "Hooks 配置查看"),
    ("/mcp", "MCP 服务器管理"),
];

/// 斜杠命令补全器
///
/// 持有当前可用的命令列表（内置 + 自定义）。
/// 自定义命令可通过 `set_custom_commands` 动态更新。
pub struct SlashCommandCompleter {
    /// 自定义命令名（不含 / 前缀）
    custom_commands: RefCell<Vec<String>>,
}

impl SlashCommandCompleter {
    /// 创建新的补全器
    pub fn new() -> Self {
        Self {
            custom_commands: RefCell::new(Vec::new()),
        }
    }

    /// 更新自定义命令列表
    ///
    /// 在加载完 `.claude/commands/` 和 `.sinocode/commands/` 后调用。
    pub fn set_custom_commands(&self, names: Vec<String>) {
        *self.custom_commands.borrow_mut() = names;
    }

    /// 获取所有候选命令（内置 + 自定义），已去重
    fn all_candidates(&self) -> Vec<String> {
        let mut cmds: Vec<String> = BUILTIN_COMMANDS
            .iter()
            .map(|(c, _)| c.to_string())
            .collect();
        let custom = self.custom_commands.borrow();
        for name in custom.iter() {
            let full = format!("/{}", name);
            if !cmds.contains(&full) {
                cmds.push(full);
            }
        }
        cmds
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

    fn hint(&self, _line: &str, _pos: usize, _ctx: &rustyline::Context<'_>) -> Option<Self::Hint> {
        // 不提供内联提示（避免干扰用户输入）
        None
    }
}

impl Highlighter for SlashCommandCompleter {}

impl Validator for SlashCommandCompleter {}

impl Helper for SlashCommandCompleter {}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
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
    fn test_all_candidates_contains_builtins() {
        let completer = SlashCommandCompleter::new();
        let candidates = completer.all_candidates();
        // 验证几个关键命令存在
        assert!(candidates.contains(&"/help".to_string()));
        assert!(candidates.contains(&"/exit".to_string()));
        assert!(candidates.contains(&"/model".to_string()));
        assert!(candidates.contains(&"/compact".to_string()));
    }
}
