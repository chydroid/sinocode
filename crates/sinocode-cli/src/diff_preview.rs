// =============================================================================
// SinoCode CLI - Diff 预览渲染
// =============================================================================
// 在工具执行审批前，显示统一的 diff 预览，包含：
// - 行级别增删统计
// - 颜色编码（绿色新增 / 红色删除 / 灰色上下文）
// - 上下文行显示
// =============================================================================

use std::io::{IsTerminal, Write};

/// ANSI 颜色码
const COLOR_GREEN: &str = "\x1b[32m";
const COLOR_RED: &str = "\x1b[31m";
const COLOR_CYAN: &str = "\x1b[36m";
const COLOR_DIM: &str = "\x1b[2m";
const COLOR_BOLD: &str = "\x1b[1m";
const COLOR_RESET: &str = "\x1b[0m";

/// Diff 渲染结果
pub struct DiffPreview {
    /// 渲染后的 diff 文本（含 ANSI 颜色码）
    pub rendered: String,
    /// 新增行数
    pub lines_added: usize,
    /// 删除行数
    pub lines_removed: usize,
}

impl DiffPreview {
    /// 是否有变化
    pub fn has_changes(&self) -> bool {
        self.lines_added > 0 || self.lines_removed > 0
    }
}

/// 检测当前终端是否支持颜色
fn supports_color() -> bool {
    std::io::stdout().is_terminal()
}

/// 获取颜色前缀（如果不支持颜色则返回空）
fn color(code: &str) -> &'static str {
    if supports_color() {
        // 安全：code 是常量字符串
        match code {
            "\x1b[32m" => COLOR_GREEN,
            "\x1b[31m" => COLOR_RED,
            "\x1b[36m" => COLOR_CYAN,
            "\x1b[2m" => COLOR_DIM,
            "\x1b[1m" => COLOR_BOLD,
            _ => "",
        }
    } else {
        ""
    }
}

/// 计算并渲染两段文本之间的 unified diff
///
/// # 参数
/// - `old_text`: 原始文本
/// - `new_text`: 修改后文本
/// - `context_lines`: 上下文行数（默认 3）
pub fn render_diff(old_text: &str, new_text: &str, context_lines: usize) -> DiffPreview {
    use similar::{ChangeTag, TextDiff};

    let diff = TextDiff::from_lines(old_text, new_text);
    let grouped = diff.grouped_ops(context_lines);

    let mut rendered = String::new();
    let mut lines_added = 0;
    let mut lines_removed = 0;

    for group in grouped {
        for op in group {
            for change in diff.iter_changes(&op) {
                let line = change.value();
                match change.tag() {
                    ChangeTag::Insert => {
                        lines_added += 1;
                        rendered.push_str(&format!(
                            "{}+ {}{}\n",
                            color(COLOR_GREEN),
                            line,
                            color(COLOR_RESET)
                        ));
                    }
                    ChangeTag::Delete => {
                        lines_removed += 1;
                        rendered.push_str(&format!(
                            "{}- {}{}\n",
                            color(COLOR_RED),
                            line,
                            color(COLOR_RESET)
                        ));
                    }
                    ChangeTag::Equal => {
                        rendered.push_str(&format!(
                            "{}  {}{}\n",
                            color(COLOR_DIM),
                            line,
                            color(COLOR_RESET)
                        ));
                    }
                }
            }
        }
        // 组间分隔
        rendered.push_str(&format!("{}\n", color(COLOR_DIM)));
    }

    // 去除末尾多余的分隔
    if rendered.ends_with("\n\n") {
        rendered.pop();
    }

    DiffPreview {
        rendered,
        lines_added,
        lines_removed,
    }
}

/// 渲染文件修改的 diff 预览
///
/// 针对 edit_file 工具：显示 old_str → new_str 的 diff
pub fn render_edit_diff(file_path: &str, old_str: &str, new_str: &str) -> String {
    let diff = render_diff(old_str, new_str, 3);
    let mut output = String::new();

    output.push_str(&format!(
        "{}文件: {}{}\n",
        color(COLOR_BOLD),
        file_path,
        color(COLOR_RESET)
    ));

    if diff.has_changes() {
        output.push_str(&format!(
            "{}  {} 行新增, {} 行删除{}\n",
            color(COLOR_CYAN),
            diff.lines_added,
            diff.lines_removed,
            color(COLOR_RESET)
        ));
        output.push_str(&format!(
            "{}───────────────────────────{}\n",
            color(COLOR_DIM),
            color(COLOR_RESET)
        ));
        output.push_str(&diff.rendered);
    } else {
        output.push_str("(无变化)\n");
    }

    output
}

/// 渲染文件写入的 diff 预览
///
/// 针对 write_file 工具：与现有文件内容对比显示 diff
pub fn render_write_diff(file_path: &str, old_content: Option<&str>, new_content: &str) -> String {
    let mut output = String::new();

    output.push_str(&format!(
        "{}文件: {}{}\n",
        color(COLOR_BOLD),
        file_path,
        color(COLOR_RESET)
    ));

    match old_content {
        Some(old) if !old.is_empty() => {
            let diff = render_diff(old, new_content, 3);
            if diff.has_changes() {
                output.push_str(&format!(
                    "{}  {} 行新增, {} 行删除{}\n",
                    color(COLOR_CYAN),
                    diff.lines_added,
                    diff.lines_removed,
                    color(COLOR_RESET)
                ));
                output.push_str(&format!(
                    "{}───────────────────────────{}\n",
                    color(COLOR_DIM),
                    color(COLOR_RESET)
                ));
                output.push_str(&diff.rendered);
            } else {
                output.push_str("(内容相同，无变化)\n");
            }
        }
        _ => {
            // 新文件
            let line_count = new_content.lines().count();
            output.push_str(&format!(
                "{}  新文件, {} 行{}\n",
                color(COLOR_GREEN),
                line_count,
                color(COLOR_RESET)
            ));
            output.push_str(&format!(
                "{}───────────────────────────{}\n",
                color(COLOR_DIM),
                color(COLOR_RESET)
            ));
            // 显示新文件内容（绿色）
            for line in new_content.lines() {
                output.push_str(&format!(
                    "{}+ {}{}\n",
                    color(COLOR_GREEN),
                    line,
                    color(COLOR_RESET)
                ));
            }
        }
    }

    output
}

/// 渲染命令执行的预览
///
/// 针对 run_command 工具：显示将要执行的命令
pub fn render_command_preview(command: &str) -> String {
    format!(
        "{}命令: {}{}{}\n",
        color(COLOR_BOLD),
        color(COLOR_CYAN),
        command,
        color(COLOR_RESET)
    )
}

/// 读取文件内容（如果存在）
///
/// 用于 write_file 审批时获取现有文件内容以生成 diff
pub fn read_file_content(path: &str) -> Option<String> {
    let expanded = expand_path(path);
    std::fs::read_to_string(&expanded).ok()
}

/// 展开路径中的 ~ 和环境变量
fn expand_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().to_string();
        }
    }
    path.to_string()
}

/// 打印 diff 预览到 stdout
pub fn print_diff_preview(text: &str) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_diff_detects_additions() {
        let diff = render_diff("hello\nworld\n", "hello\nrust\nworld\n", 3);
        assert!(diff.lines_added >= 1);
        assert!(diff.has_changes());
    }

    #[test]
    fn test_render_diff_detects_removals() {
        let diff = render_diff("hello\nrust\nworld\n", "hello\nworld\n", 3);
        assert!(diff.lines_removed >= 1);
        assert!(diff.has_changes());
    }

    #[test]
    fn test_render_diff_no_changes() {
        let diff = render_diff("same\ncontent\n", "same\ncontent\n", 3);
        assert_eq!(diff.lines_added, 0);
        assert_eq!(diff.lines_removed, 0);
        assert!(!diff.has_changes());
    }

    #[test]
    fn test_render_edit_diff_contains_file_path() {
        let output = render_edit_diff("/tmp/test.rs", "old", "new");
        assert!(output.contains("/tmp/test.rs"));
        assert!(output.contains("行新增") || output.contains("行删除"));
    }

    #[test]
    fn test_render_write_diff_new_file() {
        let output = render_write_diff("/tmp/new.txt", None, "hello\nworld\n");
        assert!(output.contains("新文件"));
        assert!(output.contains("2 行"));
    }

    #[test]
    fn test_render_write_diff_existing_file() {
        let output = render_write_diff("/tmp/test.txt", Some("old\n"), "new\n");
        assert!(output.contains("行新增"));
        assert!(output.contains("行删除"));
    }

    #[test]
    fn test_render_command_preview() {
        let output = render_command_preview("ls -la");
        assert!(output.contains("ls -la"));
        assert!(output.contains("命令"));
    }

    #[test]
    fn test_expand_path_home() {
        let expanded = expand_path("~/test");
        // 在测试环境中 home_dir 可能返回不同路径，但不应包含 ~
        assert!(!expanded.contains("~"));
    }

    #[test]
    fn test_expand_path_no_tilde() {
        let expanded = expand_path("/usr/local/bin");
        assert_eq!(expanded, "/usr/local/bin");
    }
}
