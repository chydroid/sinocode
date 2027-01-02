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

use crate::syntax_highlight::{highlight_line, lang_from_path, HlState, Tok};
use ratatui::style::{Color, Modifier, Style};
use sinocode_tools::diff_view::{
    parse_target_path, strip_change_diff_section, CHANGE_STATS_PREFIX,
};
use unicode_width::UnicodeWidthStr;

use super::rows::CachedRow;
use super::textutil;
use super::theme::Theme;

/// 展开态结果正文的字符上限（超长截尾加提示）。
///
/// 主循环按内容签名增量重建（§9.14），15MB 级的命令输出不能整段进
/// 渲染缓冲；折叠态只显示摘要，展开态也只放开到这里。
const RESULT_CLIP: usize = 2000;

/// diff 段行数上限（超出截断 + 提示，防止大 diff 撑爆对话区）
const DIFF_CLIP: usize = 24;

/// 参数摘要在卡片头行的字符上限
const ARGS_CLIP: usize = 60;

/// 调用目的（intent）行的字符上限——窄终端也放得下一句完整目的
const INTENT_CLIP: usize = 80;

/// diff 行号的显示宽度（右对齐；万行级文件也够）
const DIFF_NO_WIDTH: usize = 5;

/// 变更色条的最大宽度（字符）——取「本段 diff 最宽一行」再封顶，
/// 让整块 diff 的色条收成矩形（对齐截图里的条形效果）
const DIFF_BAR_MAX_WIDTH: usize = 100;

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

/// 新增行底色：深绿 #25422b（比原 256 色 Indexed(22) 更深，整行铺开不刺眼）
pub(super) const ADDED_BG: Color = Color::Rgb(0x25, 0x42, 0x2b);
/// 删除行底色：深红 #4e3230（比原 256 色 Indexed(52) 更深）
pub(super) const REMOVED_BG: Color = Color::Rgb(0x4e, 0x32, 0x30);

/// 变更行的色条底色（§9.22：Claude Code 同款整行底色条）
///
/// 背景用固定的深绿 `#25422b` / 深红 `#4e3230` 而不是标准 16 色的
/// `Green`/`Red`：标准盘的这两种底色在多数终端偏亮，整行铺开很刺眼。
/// 前景不在此限定——内容由 [`bar_token_style`] 按语法高亮 token 取色，
/// 文字颜色服从高亮（此前统一白字把 token 色全盖掉了）。
///
/// 卡片与右侧全量 Diff 面板共用，保证同一份变更在两处看起来一致。
pub(super) fn change_bar_style(added: bool) -> Style {
    Style::default().bg(bar_bg(added))
}

/// 色条底色：新增深绿 / 删除深红（固定 RGB，不随明暗主题切换）
fn bar_bg(added: bool) -> Color {
    if added {
        ADDED_BG
    } else {
        REMOVED_BG
    }
}

/// 色条上的 token 前景色：底色固定为深绿/深红，token 色因此固定用深色
/// 调色板（`Theme::dark()`）——浅色主题的深色文字在深底上不可读，与
/// `change_bar_style` 不随主题切换的前提保持一致。
pub(super) fn bar_token_style(added: bool, tok: Tok) -> Style {
    Theme::dark().code_token_style(tok).bg(bar_bg(added))
}

/// 目的行：工具名下一行的「意图：…」（进行中 / 已完成都显示）
///
/// 目的已在 `App` 侧从参数里提取（`tool_intent::extract`），这里只画。
/// 为空时不占行——旧会话或外部调用不带 intent 的卡片不会多出空白行。
/// 过长按 [`INTENT_CLIP`] 截断，避免窄终端里挤掉状态行。
fn push_intent_row(rows: &mut Vec<CachedRow>, card: &super::ToolCallStatus, theme: Theme) {
    if card.intent.trim().is_empty() {
        return;
    }
    rows.push(CachedRow::of(vec![
        (Style::default().fg(theme.muted), "    意图：".to_string()),
        (
            Style::default().fg(theme.text),
            clip(&card.intent, INTENT_CLIP),
        ),
    ]));
}

/// 渲染一张工具卡片
///
/// - 进行中：`● name(args…) 执行中` + 下一行调用目的
/// - 折叠：`▸ [工具] name (123ms) · 参数首行` + 下一行调用目的；写文件类工具另附变更 diff
/// - 展开：头行 + 调用目的 + 变更 diff + 参数行 + 结果全文（超长截尾）
///
/// 聚焦态行首加 `❯` 并加亮，用户翻历史时看得见选中落在哪张卡上。
pub(super) fn card_rows(
    card: &super::ToolCallStatus,
    expanded: bool,
    focused: bool,
    diff_full: bool,
    theme: Theme,
) -> Vec<CachedRow> {
    let focus_mark = if focused { "❯ " } else { "  " };

    // 进行中：无结果可展开，固定单行 + 流式输出尾部（命令类工具逐行产出）
    if !card.completed {
        let mut rows = vec![CachedRow::of(vec![
            (
                Style::default().fg(if focused {
                    theme.code_number
                } else {
                    theme.muted
                }),
                focus_mark.to_string(),
            ),
            (
                Style::default().fg(Color::Black).bg(theme.warn),
                " ● ".to_string(),
            ),
            (
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
                format!(" {} ", card.name),
            ),
            (
                Style::default().fg(theme.muted),
                format!("({})… 执行中", clip(&card.args_summary, ARGS_CLIP)),
            ),
        ])];
        // 目的行紧跟在命令下一行：执行中也能一眼看出这次调用在做什么
        push_intent_row(&mut rows, card, theme);
        // 流式输出尾部：stdout 灰、stderr 红，只画末尾若干行（有界）
        for (stream_type, line) in &card.output_tail {
            let style = if stream_type == "stderr" {
                Style::default().fg(theme.error)
            } else {
                Style::default().fg(theme.muted)
            };
            rows.push(CachedRow::styled(style, format!("    {}", clip(line, 120))));
        }
        return rows;
    }

    // 状态徽标：不带背景块——带底色的方框会与相邻卡片上下连成一片，
    // 显得臃肿。改成 Claude 同款的纯色字形（绿✓/红✗），紧凑又规整。
    let (badge, badge_style) = if card.success {
        (" ✓ ", Style::default().fg(theme.ok))
    } else {
        (" ✗ ", Style::default().fg(theme.error))
    };
    let mut rows = Vec::new();

    // 头行：聚焦标 + 状态徽标 + 工具名 + 耗时 + 参数摘要
    let name_style = if focused {
        Style::default()
            .fg(theme.code_number)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.warn)
    };
    rows.push(CachedRow::of(vec![
        (
            Style::default().fg(if focused {
                theme.code_number
            } else {
                theme.muted
            }),
            focus_mark.to_string(),
        ),
        (badge_style, badge.to_string()),
        (name_style, format!(" {} ", card.name)),
        (
            Style::default().fg(theme.muted),
            format!("({}ms)", card.duration_ms),
        ),
        (
            Style::default().fg(theme.muted),
            format!(" · {}", clip(&card.args_summary, ARGS_CLIP)),
        ),
    ]));

    // 目的行：命令下一行，折叠态也可见（此前只有展开的「参数」里才看得到）
    push_intent_row(&mut rows, card, theme);

    // §9.22：变更 diff 默认可见——不再等展开（截图里的 Claude Code 就是
    // 编辑完直接在对话流里显示改了什么）。没有 diff 段的卡片不受影响。
    // 折叠态受 DIFF_CLIP 预算限制；展开态 / `diff_full` 开关都放开到全部行。
    // `diff_full` 是 Diff 面板的全局开关（Ctrl+O 切换），与单卡展开态正交：
    // 它专门解的是「长 diff 被 DIFF_CLIP 折叠」，不影响非写文件类卡片。
    let has_diff = push_change_diff(
        &mut rows,
        card,
        if expanded || diff_full {
            usize::MAX
        } else {
            DIFF_CLIP
        },
        theme,
    );
    if has_diff {
        // diff 结束后空一行：+/- 内容与后续的参数行/结果正文/下一张卡片隔开
        rows.push(CachedRow::empty());
    }

    if !expanded {
        return rows;
    }

    // 展开体：参数行 + 结果全文（diff 段已在上方着色渲染，正文里剥掉，
    // 否则同一份改动会在卡片里出现两遍）
    rows.push(CachedRow::styled(
        Style::default().fg(theme.muted),
        format!("    参数: {}", textutil::strip_ansi(&card.args_summary)),
    ));
    // 统计行与 diff 段都已在卡片上方渲染过，正文里去掉避免重复
    let result_text = strip_change_diff_section(&card.result_full)
        .lines()
        .filter(|l| !l.trim_start().starts_with(CHANGE_STATS_PREFIX))
        .collect::<Vec<_>>()
        .join("\n");
    let text = if result_text.is_empty() {
        "(空结果)".to_string()
    } else if result_text.chars().count() > RESULT_CLIP {
        format!(
            "{}\n…（结果过长，已截断显示前 {RESULT_CLIP} 字符）",
            textutil::strip_ansi(&result_text)
                .chars()
                .take(RESULT_CLIP)
                .collect::<String>()
        )
    } else {
        textutil::strip_ansi(&result_text)
    };
    let body_style = if card.success {
        Style::default().fg(theme.text)
    } else {
        Style::default().fg(theme.error)
    };
    for text_line in text.lines() {
        rows.push(CachedRow::styled(body_style, format!("    {}", text_line)));
    }
    rows.push(CachedRow::empty()); // 空行分隔，与消息间距一致
    rows
}

/// 内联变更 diff（§9.22）
///
/// 三部分，对齐 Claude Code 的 `⏺ Update(path)` 卡片：
/// 1. `⏺ Update(<path>)`——目标文件头
/// 2. `⎿ 新增 N 行, 删除 M 行`——增删统计（取结果文本里的独立统计行，
///    不受 diff 段 30 行截断预算影响）
/// 3. 带行号的 diff 行：删除红底、新增绿底，内容按目标文件语言做语法
///    高亮（前景跟 token 走，底色不变）
///
/// 没有变更（无 diff 段且无统计）时一行都不加，非写文件类工具零开销。
///
/// `max_lines`：折叠态用 `DIFF_CLIP` 控预算，展开态传 `usize::MAX` 显示全量。
///
/// 返回是否实际渲染了 diff 段：调用方据此在块尾补一个空行，让 diff 与
/// 后续内容（参数行/结果正文/下一张卡片）隔开（2026-11-16 用户反馈）。
fn push_change_diff(
    rows: &mut Vec<CachedRow>,
    card: &super::ToolCallStatus,
    max_lines: usize,
    theme: Theme,
) -> bool {
    if card.diff.is_empty() && card.diff_stats.is_none() {
        return false;
    }

    // 目标文件：优先参数里的 file_path（准确），回退到结果文本里的
    // `文件: …` / `成功写入文件: …`（会话恢复、参数被截断时仍能显示）
    let target = card
        .file_path
        .as_deref()
        .map(str::to_string)
        .or_else(|| parse_target_path(&card.result_full))
        .unwrap_or_default();
    // 内容高亮按目标文件扩展名选语言；跨行状态（块注释/三引号）在段内延续
    let lang = lang_from_path(&target);
    let mut hl_state = HlState::default();
    // v1.0.655：write_file 收编进 edit_file，统一用 "Update" 动词。
    let verb = "Update";
    rows.push(CachedRow::of(vec![
        (Style::default().fg(theme.muted), " ⏺ ".to_string()),
        (
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            format!("{verb}({target})"),
        ),
    ]));

    // 增删统计：统计行缺失（本版本之前的旧结果）时按已解析的 diff 行数回退
    let (added, removed) = card.diff_stats.unwrap_or_else(|| {
        let added = card
            .diff
            .iter()
            .filter(|d| d.line_type == super::DiffLineType::Added)
            .count();
        let removed = card
            .diff
            .iter()
            .filter(|d| d.line_type == super::DiffLineType::Removed)
            .count();
        (added, removed)
    });
    // 一句话说清改动量（对齐截图里的 `⎿ Added 7 lines, removed 1 line`），
    // 数字着色区分方向，不再额外重复 `+N / -M`
    rows.push(CachedRow::of(vec![
        (Style::default().fg(theme.muted), " ⎿ ".to_string()),
        (
            Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            format!("新增 {added} 行"),
        ),
        (Style::default().fg(theme.muted), ", ".to_string()),
        (
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
            format!("删除 {removed} 行"),
        ),
    ]));

    // 色条宽度：本段可见行里最宽的一行（含行号与符号列），封顶。
    // 基准里的 `+ 5` 是增删行标记列的贡献：标记串 " +    "/" -    " 共 6 字符，
    // 行号段自带 1 个尾随空格，故基准按 prefix-1 记（旧 3 字符标记对应 + 2）。
    let shown = card.diff.len().min(max_lines);
    let bar_width = card
        .diff
        .iter()
        .take(shown)
        .map(|dl| {
            DIFF_NO_WIDTH
                + 1
                + 5
                + UnicodeWidthStr::width(textutil::strip_ansi(&dl.content).as_str())
        })
        .max()
        .unwrap_or(0)
        .min(DIFF_BAR_MAX_WIDTH);

    for dl in card.diff.iter().take(shown) {
        let content = textutil::strip_ansi(&dl.content);
        let kind = dl.line_type;
        match kind {
            super::DiffLineType::Added | super::DiffLineType::Removed => {
                let added = kind == super::DiffLineType::Added;
                let bar = change_bar_style(added);
                let no = dl
                    .line_no
                    .map(|n| format!("{n:>DIFF_NO_WIDTH$} "))
                    .unwrap_or_else(|| " ".repeat(DIFF_NO_WIDTH + 1));
                // +/- 号与代码之间留 4 个空格：单空格时符号太贴内容，
                // 容易被看成代码的一部分（2026-11-16 用户反馈）
                let marker = if added { " +    " } else { " -    " };
                // 补空格让色条铺满统一宽度：多 span 行里补齐必须落在
                // 带底色的 span 上，否则条形会在内容末尾断掉
                let pad = bar_width.saturating_sub(
                    DIFF_NO_WIDTH + 1 + 5 + UnicodeWidthStr::width(content.as_str()),
                );
                // 内容按目标文件语言高亮：前景跟 token 走，底色仍是绿/红色条
                let mut toks: Vec<(Tok, String)> = Vec::new();
                highlight_line(lang, &content, &mut hl_state, &mut toks);
                let mut spans: Vec<(Style, String)> = vec![
                    (bar.add_modifier(Modifier::DIM), no),
                    (bar.add_modifier(Modifier::BOLD), marker.to_string()),
                ];
                if toks.is_empty() {
                    // 空行/纯空白：内容与补齐并成一段，底色兜底不断条
                    spans.push((bar, format!("{content}{}", " ".repeat(pad))));
                } else {
                    for (tok, text) in toks {
                        spans.push((bar_token_style(added, tok), text));
                    }
                    if pad > 0 {
                        spans.push((bar, " ".repeat(pad)));
                    }
                }
                rows.push(CachedRow::of(spans));
            }
            super::DiffLineType::Header => {
                let no = dl
                    .line_no
                    .map(|n| format!("{n:>DIFF_NO_WIDTH$} "))
                    .unwrap_or_else(|| " ".repeat(DIFF_NO_WIDTH + 1));
                rows.push(CachedRow::of(vec![
                    (Style::default().fg(theme.muted), no),
                    (
                        Style::default()
                            .fg(theme.code_number)
                            .add_modifier(Modifier::BOLD),
                        content,
                    ),
                ]));
            }
            super::DiffLineType::Context | super::DiffLineType::Notice => {
                // 上下文行不上底色也不着 token 色，但要喂给分词器：块注释/
                // 三引号等跨行状态要跟上文件实际内容，上下文里的 `*/` 才能把
                // 相邻增删行的高亮状态正确收掉
                if kind == super::DiffLineType::Context {
                    highlight_line(lang, &content, &mut hl_state, &mut Vec::new());
                }
                let muted = kind == super::DiffLineType::Notice;
                let no = dl
                    .line_no
                    .map(|n| format!("{n:>DIFF_NO_WIDTH$} "))
                    .unwrap_or_else(|| " ".repeat(DIFF_NO_WIDTH + 1));
                let style = if muted {
                    Style::default()
                        .fg(theme.muted)
                        .add_modifier(Modifier::ITALIC)
                } else {
                    Style::default().fg(theme.text)
                };
                rows.push(CachedRow::of(vec![
                    (Style::default().fg(theme.muted), no),
                    // 6 空格与增删行标记列（" +    "）对齐，代码列上下不错位
                    (style, format!("      {content}")),
                ]));
            }
        }
    }

    // 折叠态才提示「展开看完整」；展开态已经全量渲染，不该再出现这行
    if card.diff.len() > shown {
        rows.push(CachedRow::of(vec![
            (
                Style::default().fg(theme.muted),
                " ".repeat(DIFF_NO_WIDTH + 1),
            ),
            (
                Style::default()
                    .fg(theme.muted)
                    .add_modifier(Modifier::ITALIC),
                format!(
                    "      …（diff 共 {} 行，已截断显示前 {shown} 行，展开卡片看完整结果）",
                    card.diff.len()
                ),
            ),
        ]));
    }
    true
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
            intent: String::new(),
            completed: false,
            success: false,
            result_summary: String::new(),
            result_full: String::new(),
            duration_ms: 0,
            file_path: None,
            diff: Vec::new(),
            diff_stats: None,
            output_tail: std::collections::VecDeque::new(),
        }
    }

    fn diff_line(
        line_no: Option<usize>,
        line_type: super::super::DiffLineType,
        content: &str,
    ) -> super::super::DiffLine {
        super::super::DiffLine {
            content: content.to_string(),
            line_type,
            line_no,
        }
    }

    fn text_of(row: &CachedRow) -> String {
        row.spans.iter().map(|s| s.text.as_ref()).collect()
    }

    #[test]
    fn in_flight_card_is_a_single_line() {
        let rows = card_rows(
            &card("run_command", "{}"),
            false,
            false,
            false,
            Theme::dark(),
        );
        assert_eq!(rows.len(), 1, "进行中只有一行");
        let text = text_of(&rows[0]);
        assert!(text.contains("run_command"), "实际: {text}");
        assert!(text.contains("执行中"), "实际: {text}");
    }

    #[test]
    fn intent_row_is_rendered_under_the_command_while_running() {
        let mut c = card("run_command", r#"{"command":"cargo test"}"#);
        c.intent = "跑一遍核心单测".to_string();
        let rows = card_rows(&c, false, false, false, Theme::dark());
        assert_eq!(rows.len(), 2, "命令行 + 目的行");
        let header = text_of(&rows[0]);
        assert!(header.contains("run_command"), "实际: {header}");
        assert!(
            !header.contains("跑一遍核心单测"),
            "目的必须单独占下一行: {header}"
        );
        let intent_line = text_of(&rows[1]);
        assert!(
            intent_line.contains("意图：") && intent_line.contains("跑一遍核心单测"),
            "实际: {intent_line}"
        );
    }

    #[test]
    fn intent_row_shows_on_completed_card_and_survives_expanded() {
        let mut c = card("read_file", "{}");
        c.intent = "查看入口文件".to_string();
        c.completed = true;
        c.success = true;
        c.result_full = "fn main() {}".to_string();

        let collapsed = card_rows(&c, false, false, false, Theme::dark());
        assert_eq!(collapsed.len(), 2, "折叠态 = 头行 + 目的行");
        assert!(text_of(&collapsed[1]).contains("查看入口文件"));

        // 展开态只多一行目的，不得在「参数」行里再重复一遍
        let expanded = card_rows(&c, true, false, false, Theme::dark());
        let intent_rows = expanded
            .iter()
            .filter(|r| text_of(r).contains("意图："))
            .count();
        assert_eq!(intent_rows, 1, "目的行只出现一次");
        assert!(expanded.iter().any(|r| text_of(r).contains("查看入口文件")));
    }

    #[test]
    fn empty_intent_does_not_add_a_blank_row() {
        let c = card("read_file", "{}"); // intent 默认空（旧会话 / 外部调用）
        let rows = card_rows(&c, false, false, false, Theme::dark());
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn collapsed_card_shows_status_and_duration_but_not_the_result() {
        let mut c = card("read_file", r#"{"path":"a.txt"}"#);
        c.completed = true;
        c.success = true;
        c.duration_ms = 123;
        c.result_full = "机密内容".to_string();

        let rows = card_rows(&c, false, false, false, Theme::dark());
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

        let rows = card_rows(&c, true, false, false, Theme::dark());
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains("第一行") && joined.contains("第二行"),
            "实际: {joined}"
        );

        // 超长结果截尾，防 15MB 级输出撑爆每帧重建的渲染缓冲
        let mut huge = card("run_command", "{}");
        huge.completed = true;
        huge.result_full = "x".repeat(RESULT_CLIP + 500);
        let rows = card_rows(&huge, true, false, false, Theme::dark());
        let total: usize = rows.iter().map(|r| text_of(r).chars().count()).sum();
        assert!(
            total < RESULT_CLIP + 200,
            "展开体必须被截断，实际 {total} 字符"
        );
    }

    /// Diff 内容按目标文件语言做语法高亮：前景跟 token 走、底色仍是绿/红色
    /// 条——此前整段统一白字把高亮全盖掉了（回归门：不许退回 `fg(White)`）
    #[test]
    fn diff_lines_get_syntax_token_colors_over_bar_bgs() {
        let mut c = card("edit_file", r#"{"file_path": "src/main.rs"}"#);
        c.completed = true;
        c.success = true;
        c.result_full = "文件: src/main.rs".to_string();
        c.file_path = Some("src/main.rs".to_string());
        c.diff = vec![
            diff_line(Some(1), super::super::DiffLineType::Removed, "let x = 1;"),
            diff_line(Some(1), super::super::DiffLineType::Added, "let y = true;"),
        ];
        c.diff_stats = Some((1, 1));

        let rows = card_rows(&c, true, false, false, Theme::dark());
        let dark = super::super::theme::Theme::dark();
        use crate::tui::rows::CachedSpan;
        fn find_span<'a>(row: &'a CachedRow, text: &str) -> &'a CachedSpan {
            row.spans
                .iter()
                .find(|s| s.text.as_ref() == text)
                .unwrap_or_else(|| panic!("span `{text}` 应存在: {row:?}"))
        }
        fn row_of<'a>(rows: &'a [CachedRow], needle: &str) -> &'a CachedRow {
            rows.iter()
                .find(|r| text_of(r).contains(needle))
                .unwrap_or_else(|| panic!("diff 行 `{needle}` 应渲染: {rows:?}"))
        }

        // 删除行：关键字 `let` → 深色关键字色 + 深红底；数字 `1` → 数字色
        let removed_row = row_of(&rows, "let x = 1;");
        let removed = find_span(removed_row, "let");
        assert_eq!(removed.style.fg, Some(dark.code_keyword), "关键字前景色");
        assert_eq!(removed.style.bg, Some(super::REMOVED_BG), "删除行深红底");
        let removed_num = find_span(removed_row, "1");
        assert_eq!(removed_num.style.fg, Some(dark.code_number), "数字前景色");
        assert_eq!(removed_num.style.bg, Some(super::REMOVED_BG));

        // 新增行：关键字 `let` → 关键字色 + 深绿底；常量 `true` → 数字色
        let added_row = row_of(&rows, "let y = true;");
        let added = find_span(added_row, "let");
        assert_eq!(added.style.fg, Some(dark.code_keyword), "关键字前景色");
        assert_eq!(added.style.bg, Some(super::ADDED_BG), "新增行深绿底");
        let added_const = find_span(added_row, "true");
        assert_eq!(added_const.style.fg, Some(dark.code_number), "常量前景色");
        assert_eq!(added_const.style.bg, Some(super::ADDED_BG));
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
            diff_line(Some(1), super::super::DiffLineType::Removed, "let x = 1;"),
            diff_line(Some(1), super::super::DiffLineType::Added, "let y = 1;"),
        ];
        c.diff_stats = Some((1, 1));

        let rows = card_rows(&c, true, false, false, Theme::dark());
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains("Update(/tmp/a.rs)"),
            "变更头行带目标文件: {joined}"
        );
        assert!(joined.contains("let x = 1;"), "删除行入 diff 段: {joined}");
        assert!(joined.contains("let y = 1;"), "新增行入 diff 段: {joined}");
    }

    /// 2026-11-16 用户反馈：+/- 号与代码之间必须留 4 个空格——单空格时符号
    /// 太贴内容，容易被看成代码本身。上下文行同样加宽到 6 空格保持列对齐。
    #[test]
    fn diff_marker_has_four_spaces_and_context_aligns() {
        let mut c = card("edit_file", r#"{"file_path": "/tmp/a.rs"}"#);
        c.completed = true;
        c.success = true;
        c.result_full = "文件: /tmp/a.rs".to_string();
        c.file_path = Some("/tmp/a.rs".to_string());
        c.diff = vec![
            diff_line(Some(3), super::super::DiffLineType::Context, "fn main() {}"),
            diff_line(Some(4), super::super::DiffLineType::Added, "let y = 1;"),
            diff_line(Some(3), super::super::DiffLineType::Removed, "let x = 1;"),
        ];
        c.diff_stats = Some((1, 1));

        let rows = card_rows(&c, true, false, false, Theme::dark());
        let added_row = rows
            .iter()
            .find(|r| text_of(r).contains("let y = 1;"))
            .expect("新增行应渲染");
        let added_text = text_of(added_row);
        assert!(
            added_text.contains(" +    let y = 1;"),
            "+/‑ 号后必须跟 4 个空格: {added_text:?}"
        );
        let removed_row = rows
            .iter()
            .find(|r| text_of(r).contains("let x = 1;"))
            .expect("删除行应渲染");
        assert!(
            text_of(removed_row).contains(" -    let x = 1;"),
            "- 号后必须跟 4 个空格: {:?}",
            text_of(removed_row)
        );
        // 上下文行：6 空格 = 标记列宽度，代码列与增删行对齐
        let ctx_row = rows
            .iter()
            .find(|r| text_of(r).contains("fn main() {}"))
            .expect("上下文行应渲染");
        assert!(
            text_of(ctx_row).contains("      fn main() {}"),
            "上下文行代码列须与增删行对齐: {:?}",
            text_of(ctx_row)
        );
    }

    /// 2026-11-16 用户反馈：diff 块结束后要有一个空行与后续内容隔开
    #[test]
    fn diff_block_ends_with_blank_row() {
        let mut c = card("edit_file", r#"{"file_path": "/tmp/a.rs"}"#);
        c.completed = true;
        c.success = true;
        c.result_full = "成功写入文件: /tmp/a.rs".to_string();
        c.file_path = Some("/tmp/a.rs".to_string());
        c.diff = vec![diff_line(
            Some(1),
            super::super::DiffLineType::Added,
            "hello",
        )];
        c.diff_stats = Some((1, 0));

        // 折叠态：diff 是卡片最后一段，末行必须是空行
        let collapsed = card_rows(&c, false, false, false, Theme::dark());
        assert!(
            text_of(collapsed.last().unwrap()).trim().is_empty(),
            "折叠态 diff 末尾应有空行: {:?}",
            collapsed.last().unwrap()
        );

        // 展开态：diff 与参数行之间也要隔开
        let expanded = card_rows(&c, true, false, false, Theme::dark());
        let diff_end = expanded
            .iter()
            .position(|r| text_of(r).contains("hello"))
            .expect("diff 行应渲染");
        assert!(
            text_of(&expanded[diff_end + 1]).trim().is_empty(),
            "diff 块结束后应紧跟空行: {:?}",
            expanded.get(diff_end + 1)
        );

        // 非 diff 卡片不受影响：末尾不额外加空行（read_file 无 diff 段）
        let mut plain = card("read_file", r#"{"path":"a.txt"}"#);
        plain.completed = true;
        plain.success = true;
        let collapsed_plain = card_rows(&plain, false, false, false, Theme::dark());
        assert_eq!(
            collapsed_plain.len(),
            1,
            "无 diff 的折叠卡仍只有一行（头行）"
        );
    }

    /// §9.20：diff 段超 DIFF_CLIP 行截断 + 提示
    #[test]
    fn long_diff_section_is_truncated() {
        let mut c = card("edit_file", "{}");
        c.completed = true;
        c.success = true;
        c.result_full = "ok".to_string();
        c.diff = (0..DIFF_CLIP + 10)
            .map(|i| {
                diff_line(
                    Some(i + 1),
                    super::super::DiffLineType::Added,
                    &format!("line {i}"),
                )
            })
            .collect();

        // 折叠态：只渲染前 DIFF_CLIP 行 + 截断提示
        let rows = card_rows(&c, false, false, false, Theme::dark());
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains(&format!("diff 共 {} 行", DIFF_CLIP + 10)),
            "超长 diff 应有截断提示: {joined}"
        );
        let diff_line_count = rows
            .iter()
            .map(text_of)
            .filter(|l| l.contains("line "))
            .count();
        assert_eq!(
            diff_line_count, DIFF_CLIP,
            "折叠态只渲染前 {DIFF_CLIP} 行 diff"
        );

        // 展开态：全量渲染，不再有「展开卡片看完整结果」的空话
        let expanded_rows = card_rows(&c, true, false, false, Theme::dark());
        let expanded_line_count = expanded_rows
            .iter()
            .map(text_of)
            .filter(|l| l.contains("line "))
            .count();
        assert_eq!(expanded_line_count, DIFF_CLIP + 10, "展开态应显示完整 diff");
        let expanded_joined: String = expanded_rows
            .iter()
            .map(text_of)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !expanded_joined.contains("展开卡片看完整结果"),
            "展开态不应再提示展开: {expanded_joined}"
        );
    }

    /// §9.22：变更 diff 在**折叠态**默认可见（Claude Code 同款），
    /// 带目标文件头、增删统计、右对齐行号与整行色条
    #[test]
    fn collapsed_card_shows_the_change_diff_by_default() {
        let mut c = card("edit_file", r#"{"file_path": "src/a.rs"}"#);
        c.completed = true;
        c.success = true;
        c.file_path = Some("src/a.rs".to_string());
        c.result_full = "文件: src/a.rs\n替换: 1 处\n变更统计: 新增 7 行, 删除 1 行\n\n--- 变更 diff ---\n     4- old();\n     4+ new1();\n     5+ new2();".to_string();
        c.diff = vec![
            diff_line(Some(4), super::super::DiffLineType::Removed, "old();"),
            diff_line(Some(4), super::super::DiffLineType::Added, "new1();"),
            diff_line(Some(5), super::super::DiffLineType::Added, "new2();"),
        ];
        c.diff_stats = Some((7, 1));

        let rows = card_rows(&c, false, false, false, Theme::dark());
        let joined: String = rows.iter().map(text_of).collect::<Vec<_>>().join("\n");

        assert!(
            joined.contains("Update(src/a.rs)"),
            "折叠态应有目标文件头: {joined}"
        );
        assert!(
            joined.contains("新增 7 行, 删除 1 行"),
            "统计取结果里的独立统计行（7/1，而不是数可见的 3 行）: {joined}"
        );
        assert!(joined.contains("new1();"), "新增行应可见: {joined}");
        assert!(joined.contains("old();"), "删除行应可见: {joined}");
        assert!(
            joined.contains("   4 ") || joined.contains("  4 -"),
            "行号应右对齐显示: {joined}"
        );

        // 新增行整行深绿底、删除行整行深红底（色条是 Claude Code 的标志性样式）
        let added_row = rows
            .iter()
            .find(|r| text_of(r).contains("new1();"))
            .expect("新增行");
        let removed_row = rows
            .iter()
            .find(|r| text_of(r).contains("old();"))
            .expect("删除行");
        assert_eq!(added_row.spans[1].style.bg, Some(super::ADDED_BG));
        assert_eq!(removed_row.spans[1].style.bg, Some(super::REMOVED_BG));
        // 两种底色保留；内容不再统一白字，前景跟语法高亮 token 走
        // （`new1`/`old` 跟 `(` 是函数调用 token → `code_fn`，底色不变）
        let dark = super::super::theme::Theme::dark();
        let added_fn = added_row
            .spans
            .iter()
            .find(|s| s.text.as_ref() == "new1")
            .expect("新增行应有函数 token span");
        assert_eq!(added_fn.style.fg, Some(dark.code_fn), "函数调用前景色");
        assert_eq!(added_fn.style.bg, Some(super::ADDED_BG), "底色不变");
        let removed_fn = removed_row
            .spans
            .iter()
            .find(|s| s.text.as_ref() == "old")
            .expect("删除行应有函数 token span");
        assert_eq!(removed_fn.style.fg, Some(dark.code_fn), "函数调用前景色");
        assert_eq!(removed_fn.style.bg, Some(super::REMOVED_BG), "底色不变");

        // 色条收成矩形：同段里每行的总宽度一致
        let bar_width = |r: &CachedRow| -> usize { UnicodeWidthStr::width(text_of(r).as_str()) };
        assert_eq!(
            bar_width(added_row),
            bar_width(removed_row),
            "色条宽度应一致（矩形化）"
        );
    }

    /// §9.22：没有 diff 也没有统计的卡片（非写文件类工具）不产生任何附加行
    #[test]
    fn card_without_changes_adds_no_diff_rows() {
        let mut c = card("read_file", r#"{"path":"a.txt"}"#);
        c.completed = true;
        c.success = true;
        let rows = card_rows(&c, false, false, false, Theme::dark());
        assert_eq!(rows.len(), 1, "无变更时仍是一行摘要");
        assert!(!text_of(&rows[0]).contains("⎿"));
    }

    /// §9.22：参数里的 file_path 缺失（会话恢复 / 参数被截断）时，
    /// 从结果文本的 `文件: …` 取目标路径
    #[test]
    fn target_path_falls_back_to_result_text() {
        let mut c = card("edit_file", "{}");
        c.completed = true;
        c.success = true;
        c.result_full =
            "文件: /tmp/restored.rs\n替换: 1 处\n\n--- 变更 diff ---\n     1+ a".to_string();
        c.diff = vec![diff_line(Some(1), super::super::DiffLineType::Added, "a")];
        c.diff_stats = Some((1, 0));

        let joined: String = card_rows(&c, false, false, false, Theme::dark())
            .iter()
            .map(text_of)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("Update(/tmp/restored.rs)"),
            "应从结果文本取目标文件: {joined}"
        );
    }

    /// §9.22：展开态正文不再重复渲染纯文本 diff（卡片已着色渲染同一段）
    #[test]
    fn expanded_body_strips_the_raw_diff_section() {
        let mut c = card("edit_file", "{}");
        c.completed = true;
        c.success = true;
        c.result_full = "文件: /tmp/a.rs\n替换: 1 处\n变更统计: 新增 1 行, 删除 1 行\n\n--- 变更 diff ---\n     1- old\n     1+ new\n\n--- 编辑后上下文 (第 1 行) ---\n     1\tnew".to_string();
        c.diff = vec![
            diff_line(Some(1), super::super::DiffLineType::Removed, "old"),
            diff_line(Some(1), super::super::DiffLineType::Added, "new"),
        ];
        c.diff_stats = Some((1, 1));

        let rows = card_rows(&c, true, false, false, Theme::dark());
        let texts: Vec<String> = rows.iter().map(text_of).collect();
        let raw_diff_rows = texts
            .iter()
            .filter(|t| t.contains("1- old") || t.contains("1+ new"))
            .count();
        assert_eq!(raw_diff_rows, 0, "正文里不应再有原始 diff 文本: {texts:#?}");
        // 编辑后上下文属于结果正文，要保留
        assert!(
            texts.iter().any(|t| t.contains("new") && t.contains('1')),
            "编辑后上下文应保留: {texts:#?}"
        );
    }

    #[test]
    fn failed_card_is_marked_and_focus_is_visible() {
        let mut c = card("run_command", "{}");
        c.completed = true;
        c.success = false;

        let plain = text_of(&card_rows(&c, false, false, false, Theme::dark())[0]);
        let focused = text_of(&card_rows(&c, false, true, false, Theme::dark())[0]);
        assert!(plain.contains("✗"), "实际: {plain}");
        assert!(focused.starts_with("❯"), "聚焦标应在行首: {focused}");
        assert!(!plain.starts_with("❯"), "未聚焦不应有聚焦标: {plain}");
    }

    /// 用户指定的深色值：新增行 `#25422b`、删除行 `#4e3230`（防止改色时手滑）。
    #[test]
    fn diff_bar_colors_are_the_agreed_deep_green_and_red() {
        assert_eq!(super::ADDED_BG, Color::Rgb(0x25, 0x42, 0x2b));
        assert_eq!(super::REMOVED_BG, Color::Rgb(0x4e, 0x32, 0x30));
        assert_eq!(
            super::bar_bg(true),
            Color::Rgb(0x25, 0x42, 0x2b),
            "新增行深绿"
        );
        assert_eq!(
            super::bar_bg(false),
            Color::Rgb(0x4e, 0x32, 0x30),
            "删除行深红"
        );
    }
}
