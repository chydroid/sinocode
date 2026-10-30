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

use super::render_card;
use super::rows::CachedRow;
use super::textutil;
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
                // 用户消息：绿色背景标识
                prompt_rows.push(lines.len());
                lines.push(CachedRow::of(vec![
                    (
                        Style::default()
                            .fg(Color::Black)
                            .bg(t.user)
                            .add_modifier(Modifier::BOLD),
                        " 你 ".to_string(),
                    ),
                    (Style::default(), " ".to_string()),
                ]));
                for text_line in textutil::strip_ansi(&msg.content.as_text()).lines() {
                    lines.push(CachedRow::styled(Style::default().fg(t.user), text_line));
                }
                lines.push(CachedRow::empty()); // 空行分隔
            }
            "assistant" => {
                // AI 回复：白色文本
                lines.push(CachedRow::of(vec![
                    (
                        Style::default()
                            .fg(Color::Black)
                            .bg(t.badge_bg)
                            .add_modifier(Modifier::BOLD),
                        " AI ".to_string(),
                    ),
                    (Style::default(), " ".to_string()),
                ]));
                // 简单 Markdown 渲染：代码块高亮
                let mut in_code_block = false;
                for text_line in textutil::strip_ansi(&msg.content.as_text()).lines() {
                    if text_line.starts_with("```") {
                        in_code_block = !in_code_block;
                        if in_code_block {
                            // 代码块开始行
                            let lang = text_line.trim_start_matches('`').trim();
                            lines.push(CachedRow::styled(
                                Style::default().fg(t.muted),
                                format!("┌ {} ", lang),
                            ));
                        } else {
                            lines.push(CachedRow::styled(Style::default().fg(t.muted), "└──"));
                        }
                        continue;
                    }
                    if in_code_block {
                        lines.push(CachedRow::styled(
                            Style::default().fg(t.code),
                            format!("│ {}", text_line),
                        ));
                    } else {
                        lines.push(CachedRow::styled(
                            Style::default().fg(t.assistant),
                            text_line,
                        ));
                    }
                }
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
        lines.push(CachedRow::of(vec![
            (
                Style::default()
                    .fg(Color::Black)
                    .bg(t.badge_bg)
                    .add_modifier(Modifier::BOLD),
                " AI ".to_string(),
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

        let mut in_code_block = false;
        for text_line in textutil::strip_ansi(&app.current_output).lines() {
            if text_line.starts_with("```") {
                in_code_block = !in_code_block;
                if in_code_block {
                    let lang = text_line.trim_start_matches('`').trim();
                    lines.push(CachedRow::styled(
                        Style::default().fg(t.muted),
                        format!("┌ {} ", lang),
                    ));
                } else {
                    lines.push(CachedRow::styled(Style::default().fg(t.muted), "└──"));
                }
                continue;
            }
            if in_code_block {
                lines.push(CachedRow::styled(
                    Style::default().fg(t.code),
                    format!("│ {}", text_line),
                ));
            } else {
                lines.push(CachedRow::styled(
                    Style::default().fg(t.assistant),
                    text_line,
                ));
            }
        }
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
