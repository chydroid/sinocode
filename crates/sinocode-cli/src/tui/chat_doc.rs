// =============================================================================
// SinoCode TUI - ChatDocument（对话区内容模型）
// =============================================================================
// §9.2 #5 渲染内核统一的第一块：把「对话历史 + 流式输出 + 思考 + 工具卡片」
// 的行构建从渲染函数里抽出来，成为可独立构建、可缓存的内容模型。
//
// 与渲染层的关系：`build` 是纯函数（读 `App`、产出 `ChatDocument`，不改任何
// 状态），由 `App::sync_chat_cache` 在每帧 `draw` **之前**按需调用（签名未变
// 时复用上次结果）；`render.rs` 只把现成的 `lines` 画上去。这样「每帧全量
// 重建」收敛为「内容变化才重建」（§9.9 边界 1 的根因），渲染函数恢复成
// 纯粹的「把状态画出来」。
//
// 导入是显式的（§9.9 边界 3 的债）：这个模块到底依赖什么，读 use 段就知道，
// 不再借 `use super::*;` 搭父模块的便车。

use crate::tui::{App, AppStatus};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use sinocode_models::types::ChatMessage;

use super::render_card;

/// 对话区的内容模型：逻辑行 + 工具卡片首行映射
///
/// `card_rows` 把每张工具卡片的 `call_id` 映射到它在 `lines` 中的首行下标，
/// 供聚焦滚动联动使用（`focus_card` 据此调整 `scroll_offset`）。**口径是
/// 逻辑行**：`Paragraph` 的滚动按 wrap 折行后的物理行走，长消息上方的卡片
/// 实际物理位置 ≥ 此值——联动是「卡片滚进视口」的近似，精确口径要等
/// 折行归属定案（复刻 wrap 或自管折行），见报告 §9.13 边界 1。
pub(super) struct ChatDocument {
    pub lines: Vec<Line<'static>>,
    pub card_rows: Vec<(String, usize)>,
}

impl ChatDocument {
    /// 聚焦滚动联动查某张卡片的首行下标
    pub fn card_row(&self, call_id: &str) -> Option<usize> {
        self.card_rows
            .iter()
            .find(|(id, _)| id == call_id)
            .map(|(_, row)| *row)
    }
}

/// 从应用状态构建对话区内容（纯函数：不改状态）
///
/// 逻辑与原 `render_chat_area` 的构建段一致（快照测试护航零行为变化）；
/// 顺带记录卡片首行映射。
pub(super) fn build(app: &App) -> ChatDocument {
    let mut lines: Vec<Line> = Vec::new();
    let mut card_rows: Vec<(String, usize)> = Vec::new();

    // 渲染历史消息（下标即工具卡片的挂靠键 `msg_index`）
    for (msg_index, msg) in app.messages.iter().enumerate() {
        match msg.role.as_str() {
            "user" => {
                // 用户消息：绿色背景标识
                lines.push(Line::from(vec![
                    Span::styled(
                        " 你 ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                ]));
                for text_line in msg.content.as_text().lines() {
                    lines.push(Line::from(Span::styled(
                        text_line.to_owned(),
                        Style::default().fg(Color::Green),
                    )));
                }
                lines.push(Line::from("")); // 空行分隔
            }
            "assistant" => {
                // AI 回复：白色文本
                lines.push(Line::from(vec![
                    Span::styled(
                        " AI ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                ]));
                // 简单 Markdown 渲染：代码块高亮
                let mut in_code_block = false;
                for text_line in msg.content.as_text().lines() {
                    if text_line.starts_with("```") {
                        in_code_block = !in_code_block;
                        if in_code_block {
                            // 代码块开始行
                            let lang = text_line.trim_start_matches('`').trim();
                            lines.push(Line::from(Span::styled(
                                format!("┌ {} ", lang),
                                Style::default().fg(Color::DarkGray),
                            )));
                        } else {
                            lines.push(Line::from(Span::styled(
                                "└──",
                                Style::default().fg(Color::DarkGray),
                            )));
                        }
                        continue;
                    }
                    if in_code_block {
                        lines.push(Line::from(Span::styled(
                            format!("│ {}", text_line),
                            Style::default().fg(Color::Yellow),
                        )));
                    } else {
                        lines.push(Line::from(Span::styled(
                            text_line.to_owned(),
                            Style::default().fg(Color::White),
                        )));
                    }
                }
                lines.push(Line::from("")); // 空行分隔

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
                        lines.push(Line::from(Span::styled(
                            "  ○ 工具调用准备中…",
                            Style::default().fg(Color::DarkGray),
                        )));
                    }
                } else {
                    for card in cards {
                        let expanded = app.expanded_cards.contains(&card.call_id);
                        let focused = app.focused_card.as_deref() == Some(card.call_id.as_str());
                        // 记录卡片首行：聚焦滚动联动按它把卡片滚进视口
                        card_rows.push((card.call_id.clone(), lines.len()));
                        lines.extend(render_card::card_lines(card, expanded, focused));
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
            lines.extend(render_card::card_lines(tc, false, false));
        }
    }

    // 渲染当前思考（推理）内容——用灰色/斜体区分于 AI 正文，实时展示模型在工作
    if !app.current_thinking.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                " 🧠 思考中 ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.is_generating { " ●" } else { "" },
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(" "),
        ]));
        for line in app.current_thinking.lines() {
            if line.trim().is_empty() {
                continue;
            }
            // 思考内容单行截断到 ~600 字符，防止超长思考占据整屏
            let trimmed: String = line.chars().take(600).collect();
            lines.push(Line::from(Span::styled(
                trimmed,
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            )));
        }
    }

    // 渲染当前流式输出
    if !app.current_output.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                " AI ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.is_generating { " ●" } else { "" },
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(" "),
        ]));

        let mut in_code_block = false;
        for text_line in app.current_output.lines() {
            if text_line.starts_with("```") {
                in_code_block = !in_code_block;
                if in_code_block {
                    let lang = text_line.trim_start_matches('`').trim();
                    lines.push(Line::from(Span::styled(
                        format!("┌ {} ", lang),
                        Style::default().fg(Color::DarkGray),
                    )));
                } else {
                    lines.push(Line::from(Span::styled(
                        "└──",
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                continue;
            }
            if in_code_block {
                lines.push(Line::from(Span::styled(
                    format!("│ {}", text_line),
                    Style::default().fg(Color::Yellow),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    text_line.to_owned(),
                    Style::default().fg(Color::White),
                )));
            }
        }
    }

    // 错误状态
    if app.status == AppStatus::Error && app.current_output.is_empty() {
        lines.push(Line::from(Span::styled(
            "发生错误，请检查配置或重试",
            Style::default().fg(Color::Red),
        )));
    }

    ChatDocument { lines, card_rows }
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
