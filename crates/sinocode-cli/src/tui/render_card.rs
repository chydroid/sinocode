// =============================================================================
// SinoCode TUI - 工具卡片渲染
// =============================================================================
// 卡片是「对话流里的一次工具调用」：折叠一行摘要，展开看完整结果，对齐
// Pi 的内联工具卡片。状态（`ToolCallStatus`）由 `App` 维护，这里只画——
// 不改状态、不做判定。纯函数不持状态，超长截断全部在此收敛，测试直接
// 喂构造数据。
//
// 行类型是自管的 [`CachedRow`]（`Rc<str>` span，rows.rs）——构建期一次性
// 分配，渲染期借用，字符串零拷贝（§9.14 边界 3）。
//
// 卡片不进 `App.messages`（那个列表会整个克隆发给模型），渲染时挂在
// 发起它的 assistant 消息之下、按 `call_id` 与 `tool_calls` 表对齐。

use ratatui::style::{Color, Modifier, Style};

use super::rows::CachedRow;
use super::textutil;

/// 展开态结果正文的字符上限（超长截尾加提示）。
///
/// 主循环按内容签名增量重建（§9.14），15MB 级的命令输出不能整段进
/// 渲染缓冲；折叠态只显示摘要，展开态也只放开到这里。
const RESULT_CLIP: usize = 2000;

/// diff 段行数上限（超出截断 + 提示，防止大 diff 撑爆对话区）
const DIFF_CLIP: usize = 24;

/// 参数摘要在卡片头行的字符上限
const ARGS_CLIP: usize = 60;

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!(
            "{}…",
            text.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

/// 渲染一张工具卡片
///
/// - 进行中：单行 `● name(args…) 执行中`
/// - 折叠：单行 `▸ [工具] name (123ms) · 参数首行`
/// - 展开：头行 + 参数行 + 结果全文（超长截尾）
///
/// 聚焦态行首加 `❯` 并加亮，用户翻历史时看得见选中落在哪张卡上。
pub(super) fn card_rows(
    card: &super::ToolCallStatus,
    expanded: bool,
    focused: bool,
) -> Vec<CachedRow> {
    let focus_mark = if focused { "❯ " } else { "  " };

    // 进行中：无结果可展开，固定单行 + 流式输出尾部（命令类工具逐行产出）
    if !card.completed {
        let mut rows = vec![CachedRow::of(vec![
            (Style::default().fg(Color::Cyan), focus_mark.to_string()),
            (
                Style::default().fg(Color::Black).bg(Color::Yellow),
                " ● ".to_string(),
            ),
            (
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
                format!(" {} ", card.name),
            ),
            (
                Style::default().fg(Color::DarkGray),
                format!("({})… 执行中", clip(&card.args_summary, ARGS_CLIP)),
            ),
        ])];
        // 流式输出尾部：stdout 灰、stderr 红，只画末尾若干行（有界）
        for (stream_type, line) in &card.output_tail {
            let style = if stream_type == "stderr" {
                Style::default().fg(Color::Red)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            rows.push(CachedRow::styled(style, format!("    {}", clip(line, 120))));
        }
        return rows;
    }

    // 状态徽标：不带背景块——带底色的方框会与相邻卡片上下连成一片，
    // 显得臃肿。改成 Claude 同款的纯色字形（绿✓/红✗），紧凑又规整。
    let (badge, badge_style) = if card.success {
        (" ✓ ", Style::default().fg(Color::Green))
    } else {
        (" ✗ ", Style::default().fg(Color::Red))
    };
    let mut rows = Vec::new();

    // 头行：聚焦标 + 状态徽标 + 工具名 + 耗时 + 参数摘要
    let name_style = if focused {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Yellow)
    };
    rows.push(CachedRow::of(vec![
        (Style::default().fg(Color::Cyan), focus_mark.to_string()),
        (badge_style, badge.to_string()),
        (name_style, format!(" {} ", card.name)),
        (
            Style::default().fg(Color::DarkGray),
            format!("({}ms)", card.duration_ms),
        ),
        (
            Style::default().fg(Color::DarkGray),
            format!(" · {}", clip(&card.args_summary, ARGS_CLIP)),
        ),
    ]));

    if !expanded {
        return rows;
    }

    // 展开体：参数行 + 结果全文 + diff 段（§9.20；缩进与头行的聚焦标等宽对齐）
    rows.push(CachedRow::styled(
        Style::default().fg(Color::DarkGray),
        format!("    参数: {}", textutil::strip_ansi(&card.args_summary)),
    ));
    let text = if card.result_full.is_empty() {
        "(空结果)".to_string()
    } else if card.result_full.chars().count() > RESULT_CLIP {
        format!(
            "{}\n…（结果过长，已截断显示前 {RESULT_CLIP} 字符）",
            textutil::strip_ansi(&card.result_full)
                .chars()
                .take(RESULT_CLIP)
                .collect::<String>()
        )
    } else {
        textutil::strip_ansi(&card.result_full)
    };
    let body_style = if card.success {
        Style::default().fg(Color::White)
    } else {
        Style::default().fg(Color::Red)
    };
    for text_line in text.lines() {
        rows.push(CachedRow::styled(body_style, format!("    {}", text_line)));
    }

    // diff 段：变更前后对照（红删绿增、段头青色、上下文白），
    // 上限 24 行 + 截断提示，防止大 diff 撑爆对话区
    if !card.diff.is_empty() {
        let target = card
            .file_path
            .as_deref()
            .map(|p| format!(" {}", p))
            .unwrap_or_default();
        rows.push(CachedRow::styled(
            Style::default().fg(Color::DarkGray),
            format!("    diff:{target}"),
        ));
        for dl in card.diff.iter().take(DIFF_CLIP) {
            let style = match dl.line_type {
                super::DiffLineType::Added => Style::default().fg(Color::Green),
                super::DiffLineType::Removed => Style::default().fg(Color::Red),
                super::DiffLineType::Header => Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
                super::DiffLineType::Context => Style::default().fg(Color::White),
            };
            rows.push(CachedRow::styled(style, format!("      {}", dl.content)));
        }
        if card.diff.len() > DIFF_CLIP {
            rows.push(CachedRow::styled(
                Style::default().fg(Color::DarkGray),
                format!(
                    "      …（diff 共 {} 行，已截断显示前 {DIFF_CLIP} 行）",
                    card.diff.len()
                ),
            ));
        }
    }
    rows.push(CachedRow::empty()); // 空行分隔，与消息间距一致
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, args: &str) -> super::super::ToolCallStatus {
        super::super::ToolCallStatus {
            call_id: "t1:0".to_string(),
            msg_index: 0,
            name: name.to_string(),
            args_summary: args.to_string(),
            completed: false,
            success: false,
            result_summary: String::new(),
            result_full: String::new(),
            duration_ms: 0,
            file_path: None,
            diff: Vec::new(),
            output_tail: std::collections::VecDeque::new(),
        }
    }

    fn text_of(row: &CachedRow) -> String {
        row.spans.iter().map(|s| s.text.as_ref()).collect()
    }

    #[test]
    fn in_flight_card_is_a_single_line() {
        let rows = card_rows(&card("run_command", "{}"), false, false);
        assert_eq!(rows.len(), 1, "进行中只有一行");
        let text = text_of(&rows[0]);
        assert!(text.contains("run_command"), "实际: {text}");
        assert!(text.contains("执行中"), "实际: {text}");
    }

    #[test]
    fn collapsed_card_shows_status_and_duration_but_not_the_result() {
        let mut c = card("read_file", r#"{"path":"a.txt"}"#);
        c.completed = true;
        c.success = true;
        c.duration_ms = 123;
        c.result_full = "机密内容".to_string();

        let rows = card_rows(&c, false, false);
        let text = text_of(&rows[0]);
        assert!(text.contains("✓"), "实际: {text}");
        assert!(text.contains("123ms"), "实际: {text}");
        assert!(text.contains("a.txt"), "参数摘要应在头行: {text}");
        assert!(!text.contains("机密内容"), "折叠态不得泄漏结果: {text}");
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn expanded_card_shows_the_full_result_and_truncates_huge_ones() {
        let mut c = card("read_file", "{}");
        c.completed = true;
        c.success = true;
        c.result_full = "第一行\n第二行".to_string();

        let rows = card_rows(&c, true, false);
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains("第一行") && joined.contains("第二行"),
            "实际: {joined}"
        );

        // 超长结果截尾，防 15MB 级输出撑爆每帧重建的渲染缓冲
        let mut huge = card("run_command", "{}");
        huge.completed = true;
        huge.result_full = "x".repeat(RESULT_CLIP + 500);
        let rows = card_rows(&huge, true, false);
        let total: usize = rows.iter().map(|r| text_of(r).chars().count()).sum();
        assert!(
            total < RESULT_CLIP + 200,
            "展开体必须被截断，实际 {total} 字符"
        );
    }

    /// §9.20：写文件类工具的展开卡渲染 diff 段——红删绿增、目标文件入头行
    #[test]
    fn expanded_file_card_renders_diff_section() {
        let mut c = card("edit_file", r#"{"file_path": "/tmp/a.rs"}"#);
        c.completed = true;
        c.success = true;
        c.result_full = "文件: /tmp/a.rs".to_string();
        c.file_path = Some("/tmp/a.rs".to_string());
        c.diff = vec![
            super::super::DiffLine {
                content: "let x = 1;".to_string(),
                line_type: super::super::DiffLineType::Removed,
            },
            super::super::DiffLine {
                content: "let y = 1;".to_string(),
                line_type: super::super::DiffLineType::Added,
            },
        ];

        let rows = card_rows(&c, true, false);
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join(
            "
",
        );
        assert!(
            joined.contains("diff: /tmp/a.rs"),
            "diff 头行带目标文件: {joined}"
        );
        assert!(joined.contains("let x = 1;"), "删除行入 diff 段: {joined}");
        assert!(joined.contains("let y = 1;"), "新增行入 diff 段: {joined}");

        // 折叠态不渲染 diff 段
        let collapsed = card_rows(&c, false, false);
        let joined_c: String = collapsed.iter().map(text_of).collect::<Vec<_>>().join(
            "
",
        );
        assert!(!joined_c.contains("diff:"), "折叠态无 diff: {joined_c}");
    }

    /// §9.20：diff 段超 DIFF_CLIP 行截断 + 提示
    #[test]
    fn long_diff_section_is_truncated() {
        let mut c = card("edit_file", "{}");
        c.completed = true;
        c.success = true;
        c.result_full = "ok".to_string();
        c.diff = (0..DIFF_CLIP + 10)
            .map(|i| super::super::DiffLine {
                content: format!("line {i}"),
                line_type: super::super::DiffLineType::Added,
            })
            .collect();

        let rows = card_rows(&c, true, false);
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join(
            "
",
        );
        assert!(
            joined.contains(&format!("diff 共 {} 行", DIFF_CLIP + 10)),
            "超长 diff 应有截断提示: {joined}"
        );
        let diff_line_count = rows
            .iter()
            .map(text_of)
            .filter(|l| l.trim_start().starts_with("line "))
            .count();
        assert_eq!(diff_line_count, DIFF_CLIP, "只渲染前 {DIFF_CLIP} 行 diff");
    }

    #[test]
    fn failed_card_is_marked_and_focus_is_visible() {
        let mut c = card("run_command", "{}");
        c.completed = true;
        c.success = false;

        let plain = text_of(&card_rows(&c, false, false)[0]);
        let focused = text_of(&card_rows(&c, false, true)[0]);
        assert!(plain.contains("✗"), "实际: {plain}");
        assert!(focused.starts_with("❯"), "聚焦标应在行首: {focused}");
        assert!(!plain.starts_with("❯"), "未聚焦不应有聚焦标: {plain}");
    }
}
