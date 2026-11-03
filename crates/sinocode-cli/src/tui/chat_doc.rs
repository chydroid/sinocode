// =============================================================================
// SinoCode TUI - ChatDocument（对话区内容模型）
// =============================================================================
// §9.2 #5 渲染内核统一的第一块：把「对话历史 + 流式输出 + 思考 + 工具卡片」
// 的行构建从渲染函数里抽出来，成为可独立构建、可缓存的内容模型。
//
// 与渲染层的关系：`build` 是纯函数（读 `App`、产出 `ChatDocument`，不改任何
// 状态），由 `App::sync_chat_cache` 在每帧 `draw` **之前**按需调用（签名未变
// 时复用上次结果）；`render.rs` 只把现成的行画上去。这样「每帧全量
// 重建」收敛为「内容变化才重建」（§9.9 边界 1 的根因），渲染函数恢复成
// 纯粹的「把状态画出来」。
//
// 行类型是自管的 [`CachedRow`]（`Rc<str>` span，rows.rs）：构建期一次性
// 分配，渲染期以 `Cow::Borrowed` 借用——字符串零拷贝（§9.14 边界 3 的
// 自管行类型）。
//
// 导入是显式的（§9.9 边界 3 的债）：这个模块到底依赖什么，读 use 段就知道，
// 不再借 `use super::*;` 搭父模块的便车。

use crate::tui::{App, AppStatus};
use ratatui::style::{Color, Modifier, Style};
use sinocode_models::types::ChatMessage;
use unicode_width::UnicodeWidthStr;

use super::render_card;
use super::rows::CachedRow;
use super::table;
use super::textutil;
use super::theme::Theme;
use super::wrap;

/// 对话区的内容模型：物理行 + 工具卡片首行映射
///
/// `lines` 已按对话区宽度**预折**（`wrap` 模块，§9.2 #5 wrap 归属定案）：
/// 行数、行号、视口全部物理行口径——`max_scroll` 精确（滚到底即到底，
/// §9.13 边界 1 收口）、聚焦联动的 `card_rows` 精确（§9.12 边界 1 收口）。
pub(super) struct ChatDocument {
    /// 物理行（每行显示宽度 ≤ 构建宽度；Paragraph 不再需要 Wrap）
    pub rows: Vec<CachedRow>,
    /// 卡片 call_id → 首个物理行下标（聚焦滚动联动用）
    pub card_rows: Vec<(String, usize)>,
    /// 每条用户消息的首个物理行下标（跳转上/下一条用户消息用）
    pub prompt_rows: Vec<usize>,
}

impl ChatDocument {
    /// 聚焦滚动联动查某张卡片的首行下标
    pub fn card_row(&self, call_id: &str) -> Option<usize> {
        self.card_rows
            .iter()
            .find(|(id, _)| id == call_id)
            .map(|(_, row)| *row)
    }

    /// 某一物理行的纯文本（span 拼接），搜索/高亮用
    fn row_text(row: &CachedRow) -> String {
        row.spans.iter().map(|s| s.text.as_ref()).collect()
    }

    /// 大小写不敏感子串搜索，返回命中的物理行下标（全文搜索）
    pub fn search_rows(&self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return Vec::new();
        }
        let q = query.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| Self::row_text(row).to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }
}

/// 从应用状态构建对话区内容（纯函数：不改状态）
///
/// 构建逻辑行（与原 `render_chat_area` 的构建段一致，快照测试护航），
/// 再按 `width`（对话区内宽）折成物理行；卡片行号随映射换算到物理行。
pub(super) fn build(app: &App, width: usize) -> ChatDocument {
    let t = app.theme;
    let mut lines: Vec<CachedRow> = Vec::new();
    let mut card_rows: Vec<(String, usize)> = Vec::new();
    let mut prompt_rows: Vec<usize> = Vec::new();

    // 渲染历史消息（下标即工具卡片的挂靠键 `msg_index`）
    for (msg_index, msg) in app.messages.iter().enumerate() {
        match msg.role.as_str() {
            "user" => {
                // 用户消息：上下横线围框、正文靠右，不带角色标识。
                // 右侧留 1 列：`render_chat_area` 把滚动条画在区域最右列，
                // 贴边的正文会被它盖掉最后一格。
                let w = width.saturating_sub(1);
                prompt_rows.push(lines.len());
                let user = Style::default().fg(t.user);
                // 会话首条就是用户消息时，顶部框线会和聊天区的 Borders::TOP
                // 贴成双线，此时省掉（有前置内容才画）
                if !lines.is_empty() {
                    lines.push(CachedRow::styled(user, user_rule(w)));
                }
                for text_line in textutil::strip_ansi(&msg.content.as_text()).lines() {
                    lines.extend(user_body_rows(text_line, w, user));
                }
                lines.push(CachedRow::styled(user, user_rule(w)));
                lines.push(CachedRow::empty()); // 空行分隔
            }
            "assistant" => {
                // 简单 Markdown 渲染：代码块高亮 + 管道表格
                push_markdown_lines(&mut lines, &msg.content.as_text(), &t, width);
                lines.push(CachedRow::empty()); // 空行分隔

                // 工具卡片内联在这条 assistant 消息之下：卡片记录带着发起它的
                // 消息下标（`msg_index`），按它分组取出，顺序即调用顺序。
                // 不查消息里的 `tool_calls[].id` 对齐——App 侧组装消息与
                // run_agent_loop 重写调用 id 是两个时刻，id 不同源。
                let msg_idx = msg_index;
                let cards = app
                    .tool_calls
                    .iter()
                    .filter(|c| c.msg_index == msg_idx)
                    .collect::<Vec<_>>();
                if cards.is_empty() {
                    // 该消息声称有工具调用但卡片还没到（ToolCallStart 在
                    // StreamDone 之后才到的渲染间隙）：占位一行。
                    if msg
                        .tool_calls
                        .as_ref()
                        .is_some_and(|calls| !calls.is_empty())
                    {
                        lines.push(CachedRow::styled(
                            Style::default().fg(t.muted),
                            "  ○ 工具调用准备中…",
                        ));
                    }
                } else {
                    for card in cards {
                        let expanded = app.expanded_cards.contains(&card.call_id);
                        let focused = app.focused_card.as_deref() == Some(card.call_id.as_str());
                        // 记录卡片首行：聚焦滚动联动按它把卡片滚进视口
                        card_rows.push((card.call_id.clone(), lines.len()));
                        lines.extend(render_card::card_rows(card, expanded, focused));
                    }
                }
            }
            _ => {}
        }
    }

    // 流式增量阶段的工具调用预览：参数还在拼装，正式卡片要等 StreamDone
    // 之后由 ToolCallStart 创建，这里先给出「正在生成工具调用」的形态。
    for tc in &app.stream_tool_preview {
        if !tc.name.is_empty() {
            lines.extend(render_card::card_rows(tc, false, false));
        }
    }

    // 渲染当前思考（推理）内容——用灰色/斜体区分于 AI 正文，实时展示模型在工作
    if !app.current_thinking.is_empty() {
        lines.push(CachedRow::of(vec![
            (
                Style::default()
                    .fg(Color::Black)
                    .bg(t.muted)
                    .add_modifier(Modifier::BOLD),
                " 🧠 思考中 ".to_string(),
            ),
            (
                Style::default().fg(t.code),
                if app.is_generating {
                    " ●".to_string()
                } else {
                    String::new()
                },
            ),
            (Style::default(), " ".to_string()),
        ]));
        for line in textutil::strip_ansi(&app.current_thinking).lines() {
            if line.trim().is_empty() {
                continue;
            }
            // 思考内容单行截断到 ~600 字符，防止超长思考占据整屏
            let trimmed: String = line.chars().take(600).collect();
            lines.push(CachedRow::styled(
                Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
                trimmed,
            ));
        }
    }

    // 渲染当前流式输出
    if !app.current_output.is_empty() {
        // 生成中的脉冲标记（生成已结束就不再画，免得多出一行空行）
        if app.is_generating {
            lines.push(CachedRow::styled(Style::default().fg(t.code), " ●"));
        }
        push_markdown_lines(&mut lines, &app.current_output, &t, width);
    }

    // 排队中的 follow-up 消息（可见，Pi QueuedMessages 同款）：让用户看得见
    // 「还有几件事等着发」，而不是只在输入框标题里给个数字。
    for (i, queued) in app.queue_snapshot().iter().enumerate() {
        let preview: String = queued.chars().take(60).collect();
        let more = if queued.chars().count() > 60 {
            "…"
        } else {
            ""
        };
        lines.push(CachedRow::styled(
            Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
            format!("  ⏳ [排队 {}] {}{}", i + 1, preview, more),
        ));
    }

    // 错误状态
    if app.status == AppStatus::Error && app.current_output.is_empty() {
        lines.push(CachedRow::styled(
            Style::default().fg(t.error),
            "发生错误，请检查配置或重试",
        ));
    }

    // 自管折行（§9.2 #5）：逻辑行 → 物理行；卡片行号随映射换算
    let (rows, mapping) = wrap::wrap_rows(&lines, width);
    let card_rows = card_rows
        .into_iter()
        .map(|(id, logical)| {
            let physical = mapping.get(logical).copied().unwrap_or(logical);
            (id, physical)
        })
        .collect();
    let prompt_rows = prompt_rows
        .into_iter()
        .map(|logical| mapping.get(logical).copied().unwrap_or(logical))
        .collect();
    ChatDocument {
        rows,
        card_rows,
        prompt_rows,
    }
}

/// 用户消息框线：占满给定宽度（正文可用宽，已扣掉滚动条那一列）
fn user_rule(width: usize) -> String {
    "─".repeat(width)
}

/// 用户正文行：靠右 = 行首补白 span + 正文 span
///
/// 超宽的行先按 `width` 自管折行、再逐物理行补白——先折后补，补白才不会
/// 扭曲断点，折出来的每一行也都能贴齐右缘。补白独立成一个**没有任何颜色**
/// 的 span，是为了让 [`selection::extract`](super::selection) 认出它并把
/// 剪贴板里的补白去掉——粘出去的应该是正文本身，不是 30 个前导空格。
fn user_body_rows(text: &str, width: usize, user: Style) -> Vec<CachedRow> {
    let logical = CachedRow::styled(user, text.to_string());
    wrap::wrap_row(&logical, width)
        .into_iter()
        .map(|phys| {
            let body: String = phys.spans.iter().map(|s| s.text.as_ref()).collect();
            let pad = width.saturating_sub(UnicodeWidthStr::width(body.as_str()));
            if pad == 0 {
                return phys;
            }
            CachedRow::of(vec![(Style::default(), " ".repeat(pad)), (user, body)])
        })
        .collect()
}

/// 逐行渲染一段 Markdown：围栏代码块高亮 + 管道表格 + 标题/引用/分隔线/列表
/// + 行内样式；`<summary-start>` 结论块用「空行 + 绿色双线」与任务过程分隔。
///
/// 表格只在代码块外识别（代码块里的竖线是原文）；表格行已按 `width`
/// 排好列并折好行，不会再进后续自管折行。
fn push_markdown_lines(lines: &mut Vec<CachedRow>, text: &str, t: &Theme, width: usize) {
    let text = textutil::strip_ansi(text);
    let raw: Vec<&str> = text.lines().collect();
    let mut in_code_block = false;
    let mut i = 0;
    while i < raw.len() {
        let line = raw[i];
        if line.starts_with("```") {
            in_code_block = !in_code_block;
            if in_code_block {
                let lang = line.trim_start_matches('`').trim();
                lines.push(CachedRow::styled(
                    Style::default().fg(t.muted),
                    format!("┌ {} ", lang),
                ));
            } else {
                lines.push(CachedRow::styled(Style::default().fg(t.muted), "└──"));
            }
            i += 1;
            continue;
        }
        if !in_code_block {
            // 结论块边界：`<summary-start>` / `</summary-end>` 是模型给最终
            // 结论打的标记，标记本身不渲染——开头处画「空行 + 绿色双线」，
            // 把结论和上面的任务过程隔开。
            let tline = line.trim();
            if tline == "<summary-start>" {
                lines.push(CachedRow::empty());
                lines.push(CachedRow::styled(
                    Style::default().fg(t.ok),
                    "═".repeat(width),
                ));
                lines.push(CachedRow::empty());
                i += 1;
                continue;
            }
            if tline == "</summary-end>" {
                i += 1;
                continue;
            }
            if let Some((table_rows, next)) = table::render_markdown_table(
                &raw,
                i,
                width,
                Style::default().fg(t.border),
                Style::default()
                    .fg(t.assistant)
                    .add_modifier(Modifier::BOLD),
                Style::default().fg(t.assistant),
            ) {
                lines.extend(table_rows);
                i = next;
                continue;
            }
            if render_block_line(lines, line, t, width) {
                i += 1;
                continue;
            }
        }
        if in_code_block {
            lines.push(CachedRow::styled(
                Style::default().fg(t.code),
                format!("│ {}", line),
            ));
        } else {
            let spans = inline_spans(line, Style::default().fg(t.assistant), t);
            lines.push(CachedRow::of(spans));
        }
        i += 1;
    }
}

/// 单行块级 Markdown（标题/引用/分隔线/无序列表）→ 渲染行。
///
/// 返回 `false` 表示这一行不是块级语法，交给普通正文路径（仍吃行内样式）。
fn render_block_line(lines: &mut Vec<CachedRow>, line: &str, t: &Theme, width: usize) -> bool {
    let trimmed = line.trim();
    // 分隔线：--- / *** / ___（整行至少 3 个同一字符）
    if let Some(first) = trimmed.chars().next() {
        if trimmed.chars().count() >= 3 && trimmed.chars().all(|c| c == first) {
            lines.push(CachedRow::styled(
                Style::default().fg(t.border),
                "─".repeat(width),
            ));
            return true;
        }
    }
    // 标题：# ~ ######（后跟空格才算，#标签 不误伤）
    let after_hashes = trimmed.trim_start_matches('#');
    let hash_count = trimmed.len() - after_hashes.len();
    if (1..=6).contains(&hash_count) && after_hashes.starts_with(' ') {
        let title = after_hashes.trim_start();
        let mut style = Style::default()
            .fg(t.assistant)
            .add_modifier(Modifier::BOLD);
        if hash_count == 1 {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        lines.push(CachedRow::styled(style, title.to_string()));
        return true;
    }
    // 引用：> 文本
    if let Some(rest) = trimmed.strip_prefix("> ") {
        lines.push(CachedRow::styled(
            Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
            format!("▏ {}", rest),
        ));
        return true;
    }
    if trimmed == ">" {
        lines.push(CachedRow::styled(Style::default().fg(t.muted), "▏"));
        return true;
    }
    // 无序列表：- / * 开头 → 圆点；正文吃行内样式（**加粗**、`代码`）
    for marker in ["- ", "* "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            let spans = inline_spans(&format!("• {}", rest), Style::default().fg(t.assistant), t);
            lines.push(CachedRow::of(spans));
            return true;
        }
    }
    false
}

/// 行内样式：`**加粗**` 与 `` `行内代码` ``。
///
/// 标记成对出现才生效，否则按字面保留——数学式 `2**3`、单个反引号不被误吞。
fn inline_spans(text: &str, base: Style, t: &Theme) -> Vec<(Style, String)> {
    let has_bold = text.matches("**").count() >= 2;
    let has_code = text.matches('`').count() >= 2;
    if !has_bold && !has_code {
        return vec![(base, text.to_string())];
    }
    let style_now = |bold: bool, code: bool| {
        let mut style = base;
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if code {
            style = style.fg(t.code);
        }
        style
    };
    let mut spans: Vec<(Style, String)> = Vec::new();
    let mut buf = String::new();
    let mut bold = false;
    let mut code = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if has_bold && c == '*' && chars.peek() == Some(&'*') {
            chars.next();
            if !buf.is_empty() {
                spans.push((style_now(bold, code), std::mem::take(&mut buf)));
            }
            bold = !bold;
            continue;
        }
        if has_code && c == '`' {
            if !buf.is_empty() {
                spans.push((style_now(bold, code), std::mem::take(&mut buf)));
            }
            code = !code;
            continue;
        }
        buf.push(c);
    }
    if !buf.is_empty() {
        spans.push((style_now(bold, code), buf));
    }
    if spans.is_empty() {
        return vec![(base, text.to_string())];
    }
    spans
}

/// 消息内容的签名口径：历史消息入列后不可变，只有末条会随流式增长，
/// 所以「条数 + 总字节 + 末条长度」足以检测任何可见变化。
pub(super) fn messages_signature(
    messages: &[ChatMessage],
) -> (usize, usize, Option<(String, usize)>) {
    let count = messages.len();
    let total_bytes: usize = messages.iter().map(|m| m.content.as_text().len()).sum();
    let last = messages
        .last()
        .map(|m| (m.role.clone(), m.content.as_text().len()));
    (count, total_bytes, last)
}
