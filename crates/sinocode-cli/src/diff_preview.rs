// =============================================================================
// SinoCode CLI - Diff 预览渲染
// =============================================================================
// 在工具执行审批前，显示统一的 diff 预览，包含：
// - 行级别增删统计
// - 颜色编码（绿色新增 / 红色删除 / 灰色上下文）
// - 上下文行显示
// =============================================================================

use std::io::{IsTerminal, Write};
use unicode_width::UnicodeWidthStr;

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
    // 读字节再解码：GBK 等非 UTF-8 文件用 read_to_string 会返回 None，
    // 于是覆盖已有文件的审批预览被误当成「新文件」，用户看不到将被替换的内容
    // （2026-11-21 实测）。与 read_file 工具共用同一套解码阶梯。
    let bytes = std::fs::read(&expanded).ok()?;
    Some(sinocode_tools::decode_output(&bytes))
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

// ── 执行后变更展示（§9.22：REPL 对齐 TUI 卡片 / Claude Code 的 Update 样式）──

/// 变更行色条：新增深绿底白字（256 色 22，与 TUI 卡片同款）
const BG_ADDED: &str = "\x1b[38;5;15;48;5;22m";
/// 变更行色条：删除深红底白字（256 色 52，与 TUI 卡片同款）
const BG_REMOVED: &str = "\x1b[38;5;15;48;5;52m";
/// 变更行号列（色条内偏暗）
const FG_BAR_DIM: &str = "\x1b[2m";

/// 色条最大宽度（字符）；超出按实际内容宽度收口，避免整行铺满终端
const BAR_MAX_WIDTH: usize = 100;

/// 把一次写文件类工具调用的结果渲染成「已应用变更」文本（ANSI）
///
/// 审批前预览（`render_edit_diff` / `render_write_diff`）说的是「将要改什么」；
/// 这里说的是「已经改了什么」——直接解析工具结果里的 `--- 变更 diff ---`
/// 段（`sinocode_tools::diff_view`，与 TUI 卡片同一来源），带行号与色条。
///
/// 非写文件类工具、或结果里没有变更段时返回 `None`（调用方不打印）。
pub fn render_applied_change_diff(tool_name: &str, result: &str) -> Option<String> {
    use sinocode_tools::diff_view::{
        parse_change_diff_section, parse_change_stats, parse_target_path, ChangeKind,
    };

    // v1.0.655：write_file 收编进 edit_file。历史会话事件里的工具名仍是
    // write_file，UI 匹配保留两个名字（新调用只会产生 edit_file）。
    if !matches!(tool_name, "edit_file" | "write_file") {
        return None;
    }
    let lines = parse_change_diff_section(result);
    let stats = parse_change_stats(result);
    if lines.is_empty() && stats.is_none() {
        return None;
    }

    let target = parse_target_path(result).unwrap_or_else(|| "(未知目标)".to_string());
    // v1.0.655：write_file 收编进 edit_file，统一用 "Update" 动词
    // （原 write_file 用 "Write"、edit_file 用 "Update"，合并后不再区分）。
    let verb = "Update";
    let (added, removed) = stats.unwrap_or_else(|| {
        let added = lines.iter().filter(|l| l.kind == ChangeKind::Added).count();
        let removed = lines
            .iter()
            .filter(|l| l.kind == ChangeKind::Removed)
            .count();
        (added, removed)
    });

    let mut out = String::new();
    out.push_str(&format!(
        "{COLOR_DIM} ⏺ {COLOR_RESET}{COLOR_BOLD}{verb}({target}){COLOR_RESET}\n"
    ));
    out.push_str(&format!(
        "{COLOR_DIM} ⎿ {COLOR_RESET}{COLOR_GREEN}新增 {added} 行{COLOR_RESET}{COLOR_DIM}, {COLOR_RESET}{COLOR_RED}删除 {removed} 行{COLOR_RESET}\n"
    ));

    // 色条宽度：本段可见行最宽者（含行号与符号列），封顶
    let bar_width = lines
        .iter()
        .map(|l| 6 + 2 + UnicodeWidthStr::width(strip_ansi_for_width(&l.content).as_str()))
        .max()
        .unwrap_or(0)
        .min(BAR_MAX_WIDTH);

    for line in &lines {
        let no = line
            .line_no
            .map(|n| format!("{n:>5} "))
            .unwrap_or_else(|| "      ".to_string());
        match line.kind {
            ChangeKind::Added | ChangeKind::Removed => {
                let bg = if line.kind == ChangeKind::Added {
                    BG_ADDED
                } else {
                    BG_REMOVED
                };
                let marker = if line.kind == ChangeKind::Added {
                    " + "
                } else {
                    " - "
                };
                let pad = bar_width.saturating_sub(
                    6 + 2 + UnicodeWidthStr::width(strip_ansi_for_width(&line.content).as_str()),
                );
                let content = strip_ansi_for_width(&line.content);
                out.push_str(&format!(
                    "{bg}{FG_BAR_DIM}{no}{COLOR_BOLD}{marker}{COLOR_RESET}{bg}{content}{}{COLOR_RESET}\n",
                    " ".repeat(pad)
                ));
            }
            ChangeKind::Header => {
                out.push_str(&format!(
                    "{COLOR_DIM}{no}{COLOR_RESET}{COLOR_CYAN}{COLOR_BOLD}{}{COLOR_RESET}\n",
                    line.content
                ));
            }
            ChangeKind::Context => {
                out.push_str(&format!(
                    "{COLOR_DIM}{no}{COLOR_RESET}{COLOR_DIM}   {}{COLOR_RESET}\n",
                    line.content
                ));
            }
            ChangeKind::Notice => {
                out.push_str(&format!(
                    "{COLOR_DIM}      {COLOR_DIM}   {}{COLOR_RESET}\n",
                    line.content
                ));
            }
        }
    }

    Some(out)
}

/// 取文本的显示宽度（先去掉 ANSI 序列）
fn strip_ansi_for_width(text: &str) -> String {
    if !text.contains('\x1b') {
        return text.to_string();
    }
    // 只剥 CSI（颜色/光标/清屏）：diff 行内容来自文件原文，夹带的就是这些
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if ('\x40'..='\x7e').contains(&n) {
                    break;
                }
            }
        }
    }
    out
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

    #[test]
    fn test_render_applied_change_diff_edit_file() {
        let result = "文件: src/a.rs\n编辑行: 2\n变更统计: 新增 1 行, 删除 1 行\n\n--- 变更 diff ---\n     1-     let x = 1;\n     1+     let y = 1;\n     2  let z = 2;";
        let out = render_applied_change_diff("edit_file", result).expect("应渲染变更");
        assert!(out.contains("⎿ "), "缺 Claude Code 式统计行: {out}");
        assert!(out.contains("Update(src/a.rs)"), "头行应带目标文件: {out}");
        // 统计数字各自着色，断言前先剥 ANSI
        let plain = strip_ansi_for_width(&out);
        assert!(
            plain.contains("新增 1 行, 删除 1 行"),
            "缺增删统计: {plain}"
        );
        assert!(plain.contains("    1 "), "缺右对齐行号: {plain}");
        assert!(out.contains(BG_ADDED), "新增行缺绿底色条: {out}");
        assert!(out.contains(BG_REMOVED), "删除行缺红底色条: {out}");
    }

    #[test]
    fn test_render_applied_change_diff_write_file_new_file() {
        let result = "成功写入文件: /tmp/new.txt\n变更统计: 新增 2 行, 删除 0 行\n\n--- 变更 diff ---\n     1+ hello\n     2+ world";
        let out = render_applied_change_diff("edit_file", result).expect("应渲染变更");
        // v1.0.655：write_file 收编进 edit_file，统一用 Update 动词。
        assert!(
            out.contains("Update(/tmp/new.txt)"),
            "合并后统一用 Update 动词: {out}"
        );
        let plain = strip_ansi_for_width(&out);
        assert!(plain.contains("新增 2 行, 删除 0 行"), "{plain}");
        assert!(!out.contains(BG_REMOVED), "纯新增不应出现删除色条: {out}");
    }

    #[test]
    fn test_render_applied_change_diff_skips_other_tools() {
        assert!(render_applied_change_diff("read_file", "文件: /tmp/a.rs").is_none());
        assert!(render_applied_change_diff("bash", "--- 变更 diff ---\n     1+ x").is_none());
    }

    #[test]
    fn test_render_applied_change_diff_without_section() {
        assert!(render_applied_change_diff("edit_file", "文件: /tmp/a.rs\n(无行级差异)").is_none());
    }

    #[test]
    fn test_render_applied_change_diff_pads_bars_to_equal_width() {
        let result =
            "文件: /tmp/a.rs\n\n--- 变更 diff ---\n     1- x\n     1+ a longer replacement line";
        let out = render_applied_change_diff("edit_file", result).expect("应渲染变更");
        let visible: Vec<&str> = out
            .lines()
            .filter(|l| l.contains(BG_ADDED) || l.contains(BG_REMOVED))
            .collect();
        assert_eq!(visible.len(), 2);
        let widths: Vec<usize> = visible
            .iter()
            .map(|l| UnicodeWidthStr::width(strip_ansi_for_width(l).as_str()))
            .collect();
        assert_eq!(widths[0], widths[1], "色条应等宽: {visible:#?}");
    }

    #[test]
    fn test_strip_ansi_for_width_handles_csi() {
        assert_eq!(strip_ansi_for_width("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi_for_width("plain"), "plain");
    }

    /// `write_file` 审批预览必须能读出 GBK 编码的既有文件。
    ///
    /// 2026-11-21 实测：`read_file_content` 用 `read_to_string`，GBK 文件返回 `None`，
    /// 于是 `render_write_diff` 走「新文件」分支——用户在**覆盖已有文件**的审批
    /// 提示里看到的是「新文件」，看不到将要被替换的内容，等于审批时没有 diff。
    #[cfg(windows)]
    #[test]
    fn test_read_file_content_decodes_gbk_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gbk.txt");
        // 「你好」的 GBK 字节 + LF
        std::fs::write(&path, vec![0xC4, 0xE3, 0xBA, 0xC3, b'\n']).unwrap();

        let content = read_file_content(&path.to_string_lossy())
            .expect("GBK 既有文件应可读出内容用于 diff 预览");
        assert_eq!(content, "你好\n");

        // 端到端：预览应走「覆盖」分支并展示删除/新增，而不是当成新文件
        let preview = render_write_diff(&path.to_string_lossy(), Some(&content), "世界\n");
        let plain = strip_ansi_for_width(&preview);
        assert!(
            plain.contains("1 行新增") && plain.contains("1 行删除"),
            "覆盖 GBK 文件应展示真实 diff，实际: {plain}"
        );
        assert!(
            !plain.contains("新文件"),
            "不得把既有文件当成新文件，实际: {plain}"
        );
    }
}
