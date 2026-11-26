// =============================================================================
// SinoCode TUI - 本地命令直执行（`!` / `!!` 前缀）
// =============================================================================
// 对标 Pi `interactive-mode.ts` 的 handleBashCommand（见 pi 仓库
// packages/coding-agent/src/modes/interactive/interactive-mode.ts:3539）：
//
//   - `!<命令>`  → 直接在本机执行，结果**进入**后续模型上下文
//   - `!!<命令>` → 直接在本机执行，结果**不进入**模型上下文
//
// 与「让模型去调 run_command」的区别：这条路径由用户显式发起，不经过模型
// 决策，因此不占一轮推理、不需要模型理解意图；也因此在权限语义上走
// **用户直连**口径——用户亲手敲下的命令即视为授权，不再弹审批条
// （Pi 的 ! 同样是直连执行，不弹审批）。安全面不减：
//
//   - `run_command` 执行层先做危险命令硬拦截（run_command.rs 的
//     `dangerous_command_reason`，位于审批之前，`rm -rf /` 这类永不因
//     跳过审批而放行）；
//   - 路径/沙箱检查同样在执行层与白名单门内完成；
//   - Plan 模式不下发执行（`!` 的语义是「动手」，与只读模式冲突）。
//
// 与审批条的关系：跳过的是「是否允许调用 run_command」这一问，不跳过
// 命令本身的安全判定——因此这里临时置 `skip_approval`，执行完立即还原。
//
// 记录落点（关键设计）：`!!` 要「看得见但模型看不见」。模型每轮由 core
// 重新装配历史（`MessagesSynced` 会用权威历史整体替换 `App.messages`），
// 因此本地记录不能只活在 `App.messages`：`!` 的记录以**注入标记**的 user
// 消息写入 `App.messages`（渲染层按标记跳过，模型侧正常可见）；`!!` 的记录
// 只进 `App.local_commands`（仅本端渲染，永不进请求）。这样两轮之后
// `!` 的结果仍在上下文里，`!!` 的结果仍在对话区、却一次也没发给模型。

use sinocode_models::types::ChatMessage;
use sinocode_tools::types::ToolExecutionResult;

/// 解析出来的本地命令
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalCommand {
    /// 实际执行的命令（已剥掉前缀并 trim）
    pub command: String,
    /// 是否排除出模型上下文（`!!`）
    pub exclude_from_context: bool,
    /// 持久终端会话名（`!@name cmd` / `!!@name cmd`），None 表示一次性执行
    pub session: Option<String>,
}

/// TUI 用户直连的终端 owner（与模型侧 "agent" 隔离）
pub(super) const TERMINAL_USER_OWNER: &str = "user";

/// 解析 `!` / `!!` 前缀（纯函数，便于单测边界）
///
/// 返回 `None` 表示「不是本地命令」：首字符不是 `!`，或剥完前缀只有空白
/// （如单独输入 `!` / `!!`）——后者应保持普通输入行为，不能拿空命令去执行。
///
/// 注意 `!!` 必须先于 `!` 判定：两个叹号是「排除上下文」，一个叹号是
/// 「计入上下文」，顺着 `starts_with('!')` 再剥 1 个字符会把 `!!ls` 误判。
pub(super) fn parse_local_command(input: &str) -> Option<LocalCommand> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('!') {
        return None;
    }
    let (rest, exclude_from_context) = match trimmed.strip_prefix("!!") {
        Some(rest) => (rest, true),
        None => (&trimmed[1..], false),
    };
    let rest = rest.trim_start();
    // 持久会话语法：`!@name cmd` / `!!@name cmd`。@ 后到空白为会话名。
    let (rest, session) = if let Some(after_at) = rest.strip_prefix('@') {
        let end = after_at.find(char::is_whitespace).unwrap_or(after_at.len());
        let name = after_at[..end].trim();
        if name.is_empty() {
            return None;
        }
        (&after_at[end..], Some(name.to_string()))
    } else {
        (rest, None)
    };
    let command = rest.trim();
    if command.is_empty() {
        return None;
    }
    Some(LocalCommand {
        command: command.to_string(),
        exclude_from_context,
        session,
    })
}

/// 本地命令的执行记录（展示 + 上下文两用）
#[derive(Debug, Clone)]
pub(super) struct LocalCommandRecord {
    pub command: String,
    /// 是否排除出模型上下文（决定展示样式与是否写入历史）
    pub exclude_from_context: bool,
    /// 是否执行成功（exit code == 0）
    pub success: bool,
    /// 退出码（拿不到时为 None，如超时/被沙箱中断）
    pub exit_code: Option<i32>,
    /// 输出原文（已按展示上限截断）
    pub output: String,
    /// 是否因过长被截断（截断时 `output` 末尾带提示，不静默丢内容）
    pub truncated: bool,
    pub duration_ms: u64,
}

impl LocalCommandRecord {
    /// 从 `run_command` 的执行结果构造记录
    pub(super) fn from_result(
        command: &str,
        exclude_from_context: bool,
        r: &ToolExecutionResult,
    ) -> Self {
        let exit_code = r
            .details
            .as_ref()
            .and_then(|d| d.get("exit_code"))
            .and_then(|v| v.as_i64())
            .map(|v| v as i32);
        let (output, truncated) =
            truncate_for_display(r.content.as_deref().unwrap_or(""), r.error.as_deref());
        Self {
            command: command.to_string(),
            exclude_from_context,
            success: r.success,
            exit_code,
            output,
            truncated,
            duration_ms: r.duration_ms,
        }
    }

    /// 失败明细：给模型看的时候必须说明是失败而非空输出
    fn failure_note(&self) -> Option<String> {
        if self.success {
            return None;
        }
        match self.exit_code {
            Some(code) => Some(format!("Command exited with code {code}")),
            None => Some("Command failed".to_string()),
        }
    }
}

/// 展示/上下文共用的输出上限（按行数）
const MAX_OUTPUT_LINES: usize = 200;
/// 展示上限（按字符数，CJK 安全）
const MAX_OUTPUT_CHARS: usize = 20_000;

/// 截断输出（保留**头部**，与终端的阅读习惯一致，并在末尾标注）
///
/// 保留头部而非尾部：用户敲 `!git status` 想先看文件列表，尾部只是零散条目；
/// Pi 的 bash 组件同样是从尾部截断用于**上下文**、展示保留头部（见
/// pi `bash-execution.ts` 的 preview 与 contextTruncation 两套口径）。
fn truncate_for_display(content: &str, error: Option<&str>) -> (String, bool) {
    let mut text = String::new();
    if !content.is_empty() {
        text.push_str(content);
    }
    if let Some(err) = error {
        if !err.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(err);
        }
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > MAX_OUTPUT_LINES {
        let kept: String = lines[..MAX_OUTPUT_LINES].join("\n");
        let dropped = lines.len() - MAX_OUTPUT_LINES;
        return (
            format!("{kept}\n…（已截断 {dropped} 行，共 {} 行）", lines.len()),
            true,
        );
    }
    let chars = text.chars().count();
    if chars > MAX_OUTPUT_CHARS {
        let kept: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
        return (format!("{kept}\n…（已截断，共 {chars} 字符）"), true);
    }
    (text, false)
}

/// `!` 命令写入模型上下文的文本（Pi `bashExecutionToText` 同口径）
///
/// 形状固定为「Ran `cmd` + ```输出``` 」，让模型明确这是用户在本机执行过的
/// 命令及其真实输出，而不是它自己或系统编造的内容。
pub(super) fn context_text(record: &LocalCommandRecord) -> String {
    let mut text = format!("Ran `{}`\n", record.command);
    if record.output.is_empty() {
        text.push_str("(no output)");
    } else {
        text.push_str("```\n");
        text.push_str(&record.output);
        text.push_str("\n```");
    }
    if let Some(note) = record.failure_note() {
        text.push_str("\n\n");
        text.push_str(&note);
    }
    if record.truncated {
        text.push_str("\n\n[Output truncated]");
    }
    text
}

/// 构造写入 `App.messages` 的消息（`!` 用注入标记，`!!` 不调用本函数）
///
/// 用 `user_injected` 而非 `user`：渲染层按注入标记跳过（否则会出现「同一
/// 条命令既显示在本地命令块里、又画成用户气泡」的重复），而模型侧它仍是
/// 一条正常的 user 消息，内容可被后续推理读到。
pub(super) fn to_context_message(record: &LocalCommandRecord) -> ChatMessage {
    ChatMessage::user_injected(context_text(record))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_bang_as_context_command() {
        let parsed = parse_local_command("!git status").expect("应识别为本地命令");
        assert_eq!(parsed.command, "git status");
        assert!(!parsed.exclude_from_context, "单叹号应进入上下文");
    }

    #[test]
    fn parses_double_bang_as_excluded_command() {
        let parsed = parse_local_command("!!git status").expect("应识别为本地命令");
        assert_eq!(parsed.command, "git status", "两个叹号都要剥掉");
        assert!(parsed.exclude_from_context, "双叹号应排除出上下文");
    }

    #[test]
    fn parses_at_session_for_persistent_terminal() {
        let parsed = parse_local_command("!@dev pwd").expect("应识别为持久终端命令");
        assert_eq!(parsed.command, "pwd");
        assert_eq!(parsed.session.as_deref(), Some("dev"));
        assert!(!parsed.exclude_from_context);

        let excluded = parse_local_command("!!@dev pwd").expect("应识别");
        assert_eq!(excluded.command, "pwd");
        assert_eq!(excluded.session.as_deref(), Some("dev"));
        assert!(excluded.exclude_from_context);

        assert!(parse_local_command("!@ pwd").is_none(), "空会话名不应执行");
    }

    #[test]
    fn double_bang_wins_over_single_bang_prefix() {
        // 回归：先判 `!` 再剥 1 字符会把 `!!ls` 判成「命令 = !ls」
        let parsed = parse_local_command("!!ls").expect("应识别");
        assert_eq!(parsed.command, "ls");
        assert!(parsed.exclude_from_context);
    }

    #[test]
    fn leading_whitespace_and_inner_spacing_are_normalized() {
        assert_eq!(
            parse_local_command("   !  ls -la  ").map(|c| c.command),
            Some("ls -la".to_string())
        );
    }

    #[test]
    fn bare_bang_or_empty_is_not_a_local_command() {
        // 单独 `!` / `!!` / 只有空白：应当作普通输入，不能拿空命令去执行
        for input in ["!", "!!", "!   ", "!!  ", ""] {
            assert!(
                parse_local_command(input).is_none(),
                "{input:?} 不应识别为本地命令"
            );
        }
    }

    #[test]
    fn non_bang_input_is_not_a_local_command() {
        // 行内出现 `!` 不触发（如 `echo hi!`、`npm run build!`）
        for input in ["echo hi!", "npm run build!", "ls", "/help"] {
            assert!(parse_local_command(input).is_none(), "{input:?}");
        }
    }

    #[test]
    fn script_with_newlines_survives_parsing() {
        let input = "!echo one\necho two";
        assert_eq!(
            parse_local_command(input).map(|c| c.command),
            Some("echo one\necho two".to_string())
        );
    }

    #[test]
    fn context_text_matches_pi_shape() {
        let rec = LocalCommandRecord {
            command: "ls".into(),
            exclude_from_context: false,
            success: true,
            exit_code: Some(0),
            output: "a.txt\nb.txt".into(),
            truncated: false,
            duration_ms: 12,
        };
        let text = context_text(&rec);
        assert!(text.starts_with("Ran `ls`"), "{text}");
        assert!(text.contains("```\na.txt\nb.txt\n```"), "{text}");
        // 成功时不写退出码，避免噪声
        assert!(!text.contains("exited with code"), "{text}");
    }

    #[test]
    fn context_text_marks_empty_output_and_failure() {
        let rec = LocalCommandRecord {
            command: "false".into(),
            exclude_from_context: false,
            success: false,
            exit_code: Some(1),
            output: String::new(),
            truncated: false,
            duration_ms: 3,
        };
        let text = context_text(&rec);
        assert!(text.contains("(no output)"), "{text}");
        assert!(text.contains("Command exited with code 1"), "{text}");
    }

    #[test]
    fn output_truncation_is_marked_not_silent() {
        let many: String = (0..(MAX_OUTPUT_LINES + 30))
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (out, truncated) = truncate_for_display(&many, None);
        assert!(truncated);
        assert!(out.contains("line0"), "保留头部: 应先看到最早的输出");
        assert!(out.contains("已截断"), "截断必须留痕: {out}");
        assert!(out.lines().count() <= MAX_OUTPUT_LINES + 1);
    }

    #[test]
    fn context_message_is_injected_so_renderer_skips_it() {
        let rec = LocalCommandRecord {
            command: "ls".into(),
            exclude_from_context: false,
            success: true,
            exit_code: Some(0),
            output: "a".into(),
            truncated: false,
            duration_ms: 1,
        };
        let msg = to_context_message(&rec);
        assert!(
            msg.is_user_injected(),
            "`!` 的记录不能画成用户气泡（本地命令块已展示同一内容）"
        );
        assert_eq!(msg.role, "user", "模型侧仍是 user 消息，可被读到");
    }
}
