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

use crate::syntax_highlight::{
    highlight_line, lang_from_fence, strip_html_comments_in_line, HlState, Lang, Tok,
};
use crate::tui::{App, AppStatus, TurnSummary};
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
    /// 思考折叠/展开的可点击行：(展示消息下标, 物理行)。
    ///
    /// 折叠态是占位行、单条展开态是「🧠 思考」标题行——点击这两行切换该条
    /// 思考的展开状态（鼠标交互，2026-12-20）。全局展开（`!hide_thinking`）时
    /// 不登记：那时没有可折叠的目标。
    pub thinking_rows: Vec<(usize, usize)>,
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
/// 展示序列 = 压缩归档 + 权威历史。生产路径（`App::sync_chat_cache`）把
/// 两段分开缓存、流式 token 只重建实时段；本函数是完整拼装版本，测试与
/// 一次性构建用（非测试构建会报 dead_code，故只在 `cfg(test)` 下编译）。
#[cfg(test)]
pub(super) fn build(app: &App, width: usize) -> ChatDocument {
    let archived = build_archived(app, width);
    let live = build_live(app, width, display_message_count_in(&app.archived_messages));
    combine(&archived, live)
}

/// 展示消息条数（只数 user/assistant；与工具卡片 `msg_index` 同口径）。
///
/// 引擎注入的 user 消息（守卫提示/自动续跑/分支摘要等）不占位：它们只存在于
/// 权威历史，实时装配里没有，计入会让 MessagesSynced 替换后卡片下标漂移。
pub(super) fn display_message_count_in(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .filter(|m| {
            matches!(m.role.as_str(), "user" | "assistant")
                && !sinocode_core::agent::is_agent_injected_user_message(m)
                && !crate::tui::is_local_display_message(m)
        })
        .count()
}

/// 压缩提示行：暗色斜体，前后留空行；不占展示下标、不挂卡片。
///
/// 自动压缩提示消息（`ChatMessage::compaction_notice`）与手动压缩提示
/// （`App.compaction_notices`）共用同一外观。
fn push_compaction_notice_rows(lines: &mut Vec<CachedRow>, theme: &Theme, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if !lines.is_empty() {
        lines.push(CachedRow::empty());
    }
    lines.push(CachedRow::styled(
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::ITALIC),
        format!("  {text}"),
    ));
}

/// 构建归档段的文档（只有压缩时才会变；流式 token 不重建这一段）
pub(super) fn build_archived(app: &App, width: usize) -> ChatDocument {
    let mut lines: Vec<CachedRow> = Vec::new();
    let mut card_rows: Vec<(String, usize)> = Vec::new();
    let mut prompt_rows: Vec<usize> = Vec::new();
    let mut thinking_rows: Vec<(usize, usize)> = Vec::new();

    let mut display_idx = 0usize;
    for msg in &app.archived_messages {
        // 自动压缩提示（core 写入权威历史的留痕）：渲染成暗色系统行，
        // 不占展示下标（与 compaction_notices 同口径）。
        if msg.is_compaction_notice() {
            push_compaction_notice_rows(&mut lines, &app.theme, &msg.content.as_text());
            continue;
        }
        if msg.role != "user" && msg.role != "assistant" {
            continue;
        }
        // 插话注入消息：不占展示下标（卡片刻度不变），但还原成原话展示
        if msg.role == "user" {
            if let Some(items) =
                sinocode_core::soft_interrupt::parse_injected_message(&msg.content.as_text())
            {
                for item in items {
                    push_interject_rows(&item, width, &app.theme, &mut lines);
                }
                continue;
            }
        }
        // 注入的 user 消息不占展示下标也不渲染（与 display_messages 同口径）
        if sinocode_core::agent::is_agent_injected_user_message(msg) {
            continue;
        }
        // 本端通知：照常渲染，但不推进展示下标（权威历史里没有它们，
        // 推进会让后续卡片在同步后整体错位，见 is_local_display_message）
        if crate::tui::is_local_display_message(msg) {
            push_message_rows(
                app,
                usize::MAX,
                msg,
                width,
                &mut lines,
                &mut card_rows,
                &mut prompt_rows,
                &mut thinking_rows,
            );
            continue;
        }
        push_message_rows(
            app,
            display_idx,
            msg,
            width,
            &mut lines,
            &mut card_rows,
            &mut prompt_rows,
            &mut thinking_rows,
        );
        display_idx += 1;
    }
    // 上下文压缩提示：排在归档旧消息之后、实时消息之前（压缩发生的时点）。
    // 只渲染成暗色系统行，不带卡片/用户下标——不影响实时段 msg_index_base。
    for notice in &app.compaction_notices {
        push_compaction_notice_rows(&mut lines, &app.theme, notice);
    }
    finish_document(lines, card_rows, prompt_rows, thinking_rows, width)
}

/// 构建实时段的**历史部分**（权威历史消息 + 其下挂的工具卡片）
///
/// 每个流式 token 都会让 `current_output` 变长，若整段实时历史跟着重建，
/// 长会话里每个 token 都要把所有历史消息的 markdown 与语法高亮重跑一遍
/// （输入延迟的主因）。拆出这一段后，流式期间只有尾部重建，历史部分按
/// [`LiveHistoryKey`] 命中缓存（见 `App::sync_chat_cache`）。
///
/// `msg_index_base` 是实时段首条展示消息在整份展示序列里的下标（= 归档段
/// 条数）：工具卡片按它换算挂靠位置。
pub(super) fn build_live_history(app: &App, width: usize, msg_index_base: usize) -> ChatDocument {
    let mut lines: Vec<CachedRow> = Vec::new();
    let mut card_rows: Vec<(String, usize)> = Vec::new();
    let mut prompt_rows: Vec<usize> = Vec::new();
    let mut thinking_rows: Vec<(usize, usize)> = Vec::new();

    let mut display_idx = 0usize;
    // 本端插话回显按锚点落位：`anchor` = 插话发生时已展示的消息条数，气泡画在
    // 下标 `anchor` 的那条展示消息之前（= 上一条消息之后）。之后的输出在气泡
    // 下面继续长、气泡随之上移；钉在流式尾部会一直停在对话区最底（2026-12-21
    // 用户反馈）。锚点非降序（展示条数只增），按前缀消费、每条只画一次；锚点
    // 还没到位的留给 `build_live_tail` 兜底。
    let mut echoes = app.interjections.iter().peekable();
    for msg in &app.messages {
        // 自动压缩提示：暗色系统行，不占展示下标（权威历史里真实存在，/resume 后仍在）
        if msg.is_compaction_notice() {
            push_compaction_notice_rows(&mut lines, &app.theme, &msg.content.as_text());
            continue;
        }
        if msg.role != "user" && msg.role != "assistant" {
            continue;
        }
        // 插话注入消息：正文是给模型看的协议包装（`[用户补充信息]` + 指令 + 兜底），
        // **不占展示下标**（否则工具卡片的 `msg_index` 会整体漂移），但要用解析出
        // 的原始正文画一条插话气泡——那是用户真说过的话，不能因为它已经被包装
        // 成给模型的指令就从界面上消失。
        if msg.role == "user" {
            if let Some(items) =
                sinocode_core::soft_interrupt::parse_injected_message(&msg.content.as_text())
            {
                for item in items {
                    push_interject_rows(&item, width, &app.theme, &mut lines);
                }
                continue;
            }
        }
        // 其余注入的 user 消息不占展示下标也不渲染（与 display_messages 同口径）
        if sinocode_core::agent::is_agent_injected_user_message(msg) {
            continue;
        }
        // 本端通知：渲染但不占展示下标（详见 is_local_display_message）
        if crate::tui::is_local_display_message(msg) {
            push_message_rows(
                app,
                usize::MAX,
                msg,
                width,
                &mut lines,
                &mut card_rows,
                &mut prompt_rows,
                &mut thinking_rows,
            );
            continue;
        }
        // 锚点落在这条消息之前的插话：画在它上面（= 上一条消息之后）
        let g = msg_index_base + display_idx;
        while let Some(echo) = echoes.peek() {
            if echo.anchor > g {
                break;
            }
            push_interject_rows(&echo.text, width, &app.theme, &mut lines);
            echoes.next();
        }
        push_message_rows(
            app,
            g,
            msg,
            width,
            &mut lines,
            &mut card_rows,
            &mut prompt_rows,
            &mut thinking_rows,
        );
        display_idx += 1;
    }

    finish_document(lines, card_rows, prompt_rows, thinking_rows, width)
}

/// 构建实时段的**流式尾部**（工具调用预览 / 思考 / 当前输出 / 轮次摘要 /
/// 排队消息 / 错误状态），返回已按 `width` 折好的物理行
///
/// 这一段每个 token 都在变，必须与历史部分分开：历史部分命中缓存时这里
/// 仍要重建，但代价只跟本轮增量有关，不随历史长度增长。
pub(super) fn build_live_tail(app: &App, width: usize) -> Vec<CachedRow> {
    let t = app.theme;
    let mut lines: Vec<CachedRow> = Vec::new();
    // 下一条展示消息的下标（= 历史段已展示的条数）：尾部回显按它分前后两组落位。
    let lane_base = display_message_count_in(&app.archived_messages);
    let live_count = display_message_count_in(&app.messages);
    let next_idx = lane_base + live_count;

    // 本地命令（`!` / `!!`）执行记录：只做本端展示，`!!` 永不进模型上下文。
    // 放在流式尾部最前——时间线上它们先于后续推理产出；`!` 的注入消息
    // （user_injected）在历史段按标记跳过，这里画记录不会重复。
    for rec in &app.local_commands {
        let (badge, badge_color) = if rec.success {
            (" ✓ ", Color::Green)
        } else {
            (" ✗ ", Color::Red)
        };
        lines.push(CachedRow::of(vec![
            (Style::default().fg(Color::Cyan), "  ❯ ".to_string()),
            (Style::default().fg(badge_color), badge.to_string()),
            (Style::default().fg(t.code), format!("$ {}", rec.command)),
            (
                Style::default().fg(Color::DarkGray),
                format!("({}ms)", rec.duration_ms),
            ),
        ]));
        if rec.exclude_from_context {
            lines.push(CachedRow::styled(
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
                "    · 不进入模型上下文（!!）",
            ));
        }
        for line in rec.output.lines() {
            lines.push(CachedRow::styled(
                Style::default().fg(Color::DarkGray),
                format!("    {line}"),
            ));
        }
        lines.push(CachedRow::empty());
    }

    // 本端插话回显（历史段之后、流式内容之前的那组）：锚点落在下一条展示消息
    // 之前（`anchor < next_idx` 且被历史段画出，或 `anchor == next_idx`（历史
    // 段为空时更早的锚点））——插话发生在即将/正在流式的回复之前，画在流式
    // 内容之上，新 token 在气泡下面继续长、气泡随之自然上移。
    // 锚点更靠后（`> next_idx`）的属于「回复进行中插话」：core 先提交该回复
    // 再注入插话，由尾部下方那组画在流式内容之下。
    if !app.interjections.is_empty() {
        for echo in &app.interjections {
            let in_history = live_count > 0 && echo.anchor < next_idx;
            if !in_history && echo.anchor <= next_idx {
                push_interject_rows(&echo.text, width, &t, &mut lines);
            }
        }
    }

    // 流式增量阶段的工具调用预览：参数还在拼装，正式卡片要等 StreamDone
    // 之后由 ToolCallStart 创建，这里先给出「正在生成工具调用」的形态。
    for tc in &app.stream_tool_preview {
        if !tc.name.is_empty() {
            lines.extend(render_card::card_rows(
                tc,
                false,
                false,
                app.diff_full,
                app.theme,
            ));
        }
    }

    // 渲染当前思考（推理）内容——用灰色/斜体区分于 AI 正文，实时展示模型在工作。
    // 生成中即使 `current_thinking` 为空也要给这一行：不发 thinking token 的模型
    // 恰恰是「用户干等」的场景，把 spinner 只挂在 thinking 块内会漏掉它。
    if app.is_generating
        || app.compact_inflight
        || app.compaction_inflight
        || !app.current_thinking.is_empty()
    {
        lines.push(live_status_row(app));
        // Ctrl+T 隐藏思考块：状态行保留（它报告「在干什么」），只收起正文，
        // 屏幕留给输出与工具卡片。思考仍随消息持久化，重新显示即回来。
        if !app.hide_thinking {
            for line in
                textutil::strip_internal_scheduling(&textutil::strip_ansi(&app.current_thinking))
                    .lines()
            {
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
    }

    // 渲染当前流式输出
    if !app.current_output.is_empty() {
        // 生成中的脉冲标记（生成已结束就不再画，免得多出一行空行）
        if app.is_generating {
            lines.push(CachedRow::styled(Style::default().fg(t.code), " ●"));
        }
        push_markdown_lines(&mut lines, &app.current_output, &t, width);
    }

    // 本轮结束摘要：完成/停止/出错后定格一次（实时状态行已随 is_generating 消失）
    if !app.is_generating {
        if let Some(summary) = app.turn_summary.as_ref() {
            lines.extend(summary_rows(summary, &t));
        }
    }

    // 本端插话回显里「锚点排在当前流式回复之后」的那组：用户是在这条回复
    // 生成中途插的话，core 会先把它提交进历史、下一个迭代边界才注入插话，
    // 所以气泡画在流式内容之下（回复定稿后锚点自动落进历史段/上一组）。
    // 权威历史里对应的是 `user_injected` 包装消息（展示层跳过、不能原样渲染），
    // 于是「我到底说了什么」只能靠这里画——否则插话成功后对话区一片空白，
    // 用户会以为没发出去而重复发送。
    for echo in &app.interjections {
        if echo.anchor > next_idx {
            push_interject_rows(&echo.text, width, &t, &mut lines);
        }
    }

    // 排队中的 follow-up 消息（可见，Pi QueuedMessages 同款）：让用户看得见
    // 「还有几件事等着发」，而不是只在输入框标题里给个数字。
    app.with_queue(|queue| {
        for (i, queued) in queue.iter().enumerate() {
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
    });

    // 错误状态
    if app.status == AppStatus::Error && app.current_output.is_empty() {
        lines.push(CachedRow::styled(
            Style::default().fg(t.error),
            "发生错误，请检查配置或重试",
        ));
    }

    wrap::wrap_rows(&lines, width).0
}

/// 实时段完整文档 = 历史部分 + 流式尾部（测试与一次性构建用）
#[cfg(test)]
pub(super) fn build_live(app: &App, width: usize, msg_index_base: usize) -> ChatDocument {
    let mut doc = build_live_history(app, width, msg_index_base);
    doc.rows.extend(build_live_tail(app, width));
    doc
}

/// 正在执行的工具名（最近一条未完成卡片）；没有时返回 None。
fn active_tool_name(app: &App) -> Option<&str> {
    app.tool_calls
        .iter()
        .rev()
        .find(|tc| !tc.completed)
        .map(|tc| tc.name.as_str())
}

/// 实时状态行的左侧徽标：按当前阶段区分「思考中」与工具/命令执行、等待确认、
/// 等待子代理、生成回答，避免命令执行期间仍显示「思考中」误导用户。
fn live_status_badge(app: &App) -> &'static str {
    // 上下文压缩在途：自动压缩发生在轮内（`is_generating` 为真），必须**先**报
    // 压缩——否则状态行仍是「思考中 ⠋」，而对话区只剩一条静态的
    // 「[系统] 正在压缩上下文...」，用户看到的压缩进度没有任何动效
    // （2026-12-21 用户反馈「还是静止的」）。
    if app.compaction_inflight {
        return " ⟳ 压缩上下文中 ";
    }
    // 空闲态手动压缩在途：本轮没有推理在跑，状态行报告的是压缩本身。
    // 运行中排队的压缩仍走 step_compact（is_generating 路径），不进这里。
    if app.compact_inflight && !app.is_generating {
        return " ⟳ 压缩上下文中 ";
    }
    if !app.async_inflight.is_empty() {
        return " ⏳ 等待子代理 ";
    }
    match app.status {
        AppStatus::AwaitingApproval => " ⏳ 等待审批 ",
        AppStatus::WaitingAsync => " ⏳ 等待子代理 ",
        AppStatus::ToolCalling => {
            if active_tool_name(app) == Some("run_command") {
                " 🔧 命令执行中 "
            } else {
                " 🔧 工具执行中 "
            }
        }
        AppStatus::Generating if !app.current_output.is_empty() => " ✍ 生成回答中 ",
        _ => " 🧠 思考中 ",
    }
}

/// 生成中的实时状态行：` 🧠 思考中  ⠋ (1m 05s · ↑12.3k ↓856 · 深度思考中) `
///
/// 括号段的形态借鉴 Claude Code 的运行态行
/// （`✻ Roosting… (2m · ↓30.5k tokens · deep in thought)`），但不照搬：
/// 末段是真实阶段（等待确认/执行工具/生成回答/深度思考），token 只在
/// provider 回报 usage 后给精确值（流式期间用已生成文本估算输出）。
fn live_status_row(app: &App) -> CachedRow {
    let t = app.theme;
    let mut spans: Vec<(Style, String)> = vec![(
        Style::default()
            .fg(Color::Black)
            .bg(t.muted)
            .add_modifier(Modifier::BOLD),
        live_status_badge(app).to_string(),
    )];
    if app.is_generating || app.compact_inflight || app.compaction_inflight {
        // spinner 帧随 animation_frame 选取：帧号变化 → 签名变化 →
        // sync_chat_cache 重建实时段 → 重绘，动画就转起来了。
        // 用 braille 帧（⠋⠙⠹…），与 spinner.rs 同源；帧表在 tui 模块根部
        // 统一一份（底部子代理面板共用）。
        let frames = &super::SPINNER_FRAMES;
        let frame = frames[(app.animation_frame % frames.len() as u64) as usize];
        spans.push((Style::default().fg(t.code), format!(" {frame}")));
    }
    spans.push((Style::default(), " ".to_string()));
    if let Some(meta) = live_status_meta(app) {
        spans.push((Style::default().fg(t.muted), meta));
    }
    CachedRow::of(spans)
}

/// 状态行括号段：`(1m 05s · ↑12.3k ↓856 · 深度思考中)`
///
/// 只在本轮仍在跑（生成中或等审批）时给——结束后由 [`summary_row`] 定格
/// 显示一次。输入 token 等 provider 首次回报 usage 后才有；流式期间的输出
/// 是估算值。
fn live_status_meta(app: &App) -> Option<String> {
    // 空闲态压缩：turn_started_at 是上一轮的旧值、token 也是旧账，
    // 不能拿来冒充压缩耗时/用量；只给阶段文案。
    if (app.compact_inflight || app.compaction_inflight) && !app.is_generating {
        return Some("(模型摘要压缩中…)".to_string());
    }
    if !(app.is_generating || app.pending_approval.is_some()) {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(started) = app.turn_started_at {
        parts.push(format_elapsed(started.elapsed()));
    }
    let (prompt, completion) = app.live_turn_tokens();
    if prompt > 0 || completion > 0 {
        parts.push(token_metrics(prompt, completion));
    }
    // 输入缓存命中率：provider 回报 usage 后才出现；未上报缓存的 provider
    // （cache_read 恒 0）不画，避免把「不支持缓存」误报成 0% 命中。
    if let Some(rate) = app.live_turn_cache_hit() {
        parts.push(format!("缓存{:.0}%", rate * 100.0));
    }
    parts.push(
        if app.compaction_inflight {
            // 轮内压缩：括号段必须同口径报告压缩，否则徽标写「压缩上下文中」
            // 而括号仍写「深度思考中」，两个信号互相打架。
            "模型摘要压缩中"
        } else if !app.async_inflight.is_empty() {
            "等待子代理返回结果…"
        } else {
            match app.status {
                AppStatus::AwaitingApproval => "等待确认",
                AppStatus::ToolCalling => {
                    if active_tool_name(app) == Some("run_command") {
                        "执行命令中"
                    } else {
                        "执行工具中"
                    }
                }
                AppStatus::Generating if !app.current_output.is_empty() => "生成回答中",
                AppStatus::Generating if !app.current_thinking.is_empty() => "深度思考中",
                _ => "推理中",
            }
        }
        .to_string(),
    );
    Some(format!("({})", parts.join(" · ")))
}

/// 本轮结束摘要：主行 ` 已完成 (1m 05s · ↑12.3k ↓856)`，
/// 有「做了什么」数据时再补一行明细
/// `    5 次工具调用（1 次失败） · 改动 3 个文件（+120 -45） · 待办 4/5 步`
///
/// 2026-11-16 用户反馈「完成任务的总结不到位、不全面」：原来只有耗时与
/// token，看不出本轮究竟做了什么。明细行补齐工具调用/失败数、写入文件数与
/// 待办进度；没有任何这类数据时不画空行（保持历史单行观感）。
/// 2026-11-20 完善：文件改动补增删行数（GUI 总结卡片有「文件变动条」，
/// TUI 用一行带过同一信息，口径见 `turn_metrics`）。
///
/// 完成/停止/出错时定格一次，之后不再随帧变化；不写进消息历史（不喂模型）。
fn summary_rows(summary: &TurnSummary, t: &Theme) -> Vec<CachedRow> {
    let badge_style = if summary.ok {
        Style::default().fg(t.ok).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(t.error).add_modifier(Modifier::BOLD)
    };
    let mut parts = vec![format_elapsed(summary.elapsed)];
    if summary.prompt_tokens > 0 || summary.completion_tokens > 0 {
        parts.push(token_metrics(
            summary.prompt_tokens,
            summary.completion_tokens,
        ));
    }
    // 本轮输入缓存命中率（与实时状态行同口径；无缓存信号时省略）
    if let Some(seg) =
        crate::turn_metrics::fmt_cache_hit(summary.cache_read_tokens, summary.prompt_tokens)
    {
        parts.push(seg);
    }
    let mut rows = vec![CachedRow::of(vec![
        (badge_style, format!(" {} ", summary.label)),
        (
            Style::default().fg(t.muted),
            format!("({})", parts.join(" · ")),
        ),
    ])];

    // 明细行只汇总「本轮真的发生了的事」：没有清单/工具/写入就整段省略
    let mut detail: Vec<String> = Vec::new();
    if summary.tool_calls > 0 {
        let mut s = format!("{} 次工具调用", summary.tool_calls);
        if summary.tool_failures > 0 {
            s.push_str(&format!("（{} 次失败）", summary.tool_failures));
        }
        detail.push(s);
    }
    // 文件改动带增删行数（对齐 GUI 总结卡片的「文件变动条」精简版）
    if let Some(seg) = crate::turn_metrics::fmt_file_change(
        summary.files_changed,
        summary.lines_added,
        summary.lines_removed,
    ) {
        detail.push(seg);
    }
    if summary.task_total > 0 {
        detail.push(format!(
            "待办 {}/{} 步",
            summary.task_done, summary.task_total
        ));
    }
    if !detail.is_empty() {
        rows.push(CachedRow::of(vec![(
            Style::default().fg(t.muted).add_modifier(Modifier::DIM),
            format!("    {}", detail.join(" · ")),
        )]));
    }
    rows
}

/// 输入/输出 token 片段：`↑12.3k ↓856`（两数相邻成组，缺省的一侧省略）
fn token_metrics(prompt: u64, completion: u64) -> String {
    match (prompt > 0, completion > 0) {
        (true, true) => format!(
            "↑{} ↓{}",
            format_tokens_k(prompt),
            format_tokens_k(completion)
        ),
        (true, false) => format!("↑{}", format_tokens_k(prompt)),
        (false, true) => format!("↓{}", format_tokens_k(completion)),
        (false, false) => String::new(),
    }
}

/// 运行时长：`43s` / `2m 05s` / `2h 33m 43s`（TUI 实时行粒度到秒）
pub(super) fn format_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// token 数的 k 表示（TUI/REPL 单一来源，见 `turn_metrics`）
pub(super) fn format_tokens_k(n: u64) -> String {
    crate::turn_metrics::fmt_tokens_k(n)
}

/// 拼合归档段与实时段：实时段的物理行号统一加上归档前缀长度
///
/// 生产路径（`App::sync_chat_cache`）把两段分开缓存、分别挂在 `doc` 上；
/// 完整拼装只在测试与一次性构建时用，故 `cfg(test)`。
#[cfg(test)]
pub(super) fn combine(archived: &ChatDocument, live: ChatDocument) -> ChatDocument {
    let row_offset = archived.rows.len();

    let mut rows = archived.rows.clone();
    rows.extend(live.rows);

    let mut card_rows = archived.card_rows.clone();
    card_rows.extend(
        live.card_rows
            .into_iter()
            .map(|(id, row)| (id, row + row_offset)),
    );

    let mut prompt_rows = archived.prompt_rows.clone();
    prompt_rows.extend(live.prompt_rows.into_iter().map(|row| row + row_offset));

    let mut thinking_rows = archived.thinking_rows.clone();
    thinking_rows.extend(
        live.thinking_rows
            .into_iter()
            .map(|(msg, row)| (msg, row + row_offset)),
    );

    ChatDocument {
        rows,
        card_rows,
        prompt_rows,
        thinking_rows,
    }
}

/// 单条展示消息 → 逻辑行（用户框线 / assistant markdown + 工具卡片）
///
/// 对话区已不再画上边框，因此**每条**用户消息都完整地画上下两条框线；
/// 归档段与实时段分开构建时也不会再出现「首条消息免顶线」的特判。
#[allow(clippy::too_many_arguments)]
fn push_message_rows(
    app: &App,
    msg_index: usize,
    msg: &ChatMessage,
    width: usize,
    lines: &mut Vec<CachedRow>,
    card_rows: &mut Vec<(String, usize)>,
    prompt_rows: &mut Vec<usize>,
    thinking_rows: &mut Vec<(usize, usize)>,
) {
    let t = app.theme;
    match msg.role.as_str() {
        "user" => {
            // 用户消息：上下横线围框、正文靠右，不带角色标识。
            // 右侧留 1 列：`render_chat_area` 把滚动条画在区域最右列，
            // 贴边的正文会被它盖掉最后一格。
            let w = width.saturating_sub(1);
            prompt_rows.push(lines.len());
            let user = Style::default().fg(t.user);
            // 上下框线围出完整消息块；对话区无顶边框后不再需要「首条免顶线」
            lines.push(CachedRow::styled(user, user_rule(w)));
            let body = msg.content.as_text_cow();
            for text_line in textutil::strip_ansi(&body).lines() {
                lines.extend(user_body_rows(text_line, w, user));
            }
            // 多模态用户消息：图片块不在 as_text 里，补一行附件提示，避免用户
            // 以为图片没随消息发出（TUI Ctrl+V 剪贴板图片 / @image: 引用发送后可见）。
            let image_count = match &msg.content {
                sinocode_models::types::MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter(|b| matches!(b, sinocode_models::types::ContentBlock::Image { .. }))
                    .count(),
                _ => 0,
            };
            if image_count > 0 {
                lines.extend(user_body_rows(&format!("🖼 图片 ×{image_count}"), w, user));
            }
            lines.push(CachedRow::styled(user, user_rule(w)));
            lines.push(CachedRow::empty()); // 空行分隔
        }
        "assistant" => {
            // 思考内容先于正文：流式阶段结束后 `current_thinking` 会清空，
            // 历史里的 reasoning_content 是它唯一的留存形态。
            // 全局展开（Ctrl+T / `/thoughts`）→ 照常画；全局折叠时该条被鼠标
            // 单独展开过 → 画正文并在标题行提示可点击收起，否则 → 一行占位。
            // 占位行/标题行登记进 `thinking_rows`：鼠标点它就切换这一条。
            if !app.hide_thinking {
                if let Some(reasoning) = msg.reasoning_content.as_deref() {
                    push_reasoning_rows(lines, reasoning, &t, "  🧠 思考");
                }
            } else if let Some(reasoning) = msg.reasoning_content.as_deref() {
                let start = lines.len();
                let pushed = if app.expanded_thinking.contains(&msg_index) {
                    push_reasoning_rows(lines, reasoning, &t, "  🧠 思考（已展开 · 点击收起）")
                } else {
                    push_collapsed_thinking_row(lines, reasoning, &t)
                };
                // 本地展示消息（`msg_index = usize::MAX`）没有稳定展示下标，
                // 登记进来会让所有本地消息共用一个展开状态，故跳过。
                if pushed && msg_index != usize::MAX {
                    thinking_rows.push((msg_index, start));
                }
            }
            // 简单 Markdown 渲染：代码块高亮 + 管道表格
            push_markdown_lines(lines, &msg.content.as_text_cow(), &t, width);
            lines.push(CachedRow::empty()); // 空行分隔

            // 工具卡片内联在这条 assistant 消息之下：卡片记录带着发起它的
            // 消息下标（`msg_index`），按它分组取出，顺序即调用顺序。
            // 不查消息里的 `tool_calls[].id` 对齐——App 侧组装消息与
            // run_agent_loop 重写调用 id 是两个时刻，id 不同源。
            let cards = app
                .tool_calls
                .iter()
                .filter(|c| c.msg_index == msg_index)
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
                    lines.extend(render_card::card_rows(
                        card,
                        expanded,
                        focused,
                        app.diff_full,
                        app.theme,
                    ));
                }
            }
        }
        _ => {}
    }
}

/// 自管折行（§9.2 #5）：逻辑行 → 物理行；卡片/用户消息行号随映射换算
fn finish_document(
    lines: Vec<CachedRow>,
    card_rows: Vec<(String, usize)>,
    prompt_rows: Vec<usize>,
    thinking_rows: Vec<(usize, usize)>,
    width: usize,
) -> ChatDocument {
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
    let thinking_rows = thinking_rows
        .into_iter()
        .map(|(msg, logical)| (msg, mapping.get(logical).copied().unwrap_or(logical)))
        .collect();
    ChatDocument {
        rows,
        card_rows,
        prompt_rows,
        thinking_rows,
    }
}

/// 历史 assistant 消息的思考内容：暗色斜体，逐行限制到 600 字符（与流式
/// 尾部的 `current_thinking` 同口径），避免超长思考吃掉整屏。
///
/// 不跟随 `general.reasoning_preview_len`：那是 GUI 的折叠预览配置。TUI 只做
/// 整段展开/折叠（Ctrl+T、`/thoughts`，或点击单条），没有按字符数截断的预览，
/// 按它折叠等于再次「思考看不到」。
fn push_reasoning_rows(
    lines: &mut Vec<CachedRow>,
    reasoning: &str,
    t: &Theme,
    header: &str,
) -> bool {
    let text = textutil::strip_internal_scheduling(&textutil::strip_ansi(reasoning));
    if text.trim().is_empty() {
        return false;
    }
    lines.push(CachedRow::styled(
        Style::default()
            .fg(t.muted)
            .add_modifier(Modifier::ITALIC | Modifier::BOLD),
        header.to_string(),
    ));
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let trimmed: String = line.chars().take(600).collect();
        lines.push(CachedRow::styled(
            Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
            format!("  {trimmed}"),
        ));
    }
    true
}

/// 折叠态的思考占位行：保留「这里原本有思考」与字数，正文一行不画。
///
/// 与展开态首行同形（`🧠 思考`），只多一句折叠说明——用户据此知道内容仍在、
/// 以及怎么展开（鼠标点击本行，或 Ctrl+T / `/thoughts` 全局切换）。
/// 空思考不占行（与展开态一致）。返回是否真的画了这一行。
fn push_collapsed_thinking_row(lines: &mut Vec<CachedRow>, reasoning: &str, t: &Theme) -> bool {
    let text = textutil::strip_internal_scheduling(&textutil::strip_ansi(reasoning));
    let chars = text.chars().filter(|c| !c.is_whitespace()).count();
    if chars == 0 {
        return false;
    }
    lines.push(CachedRow::styled(
        Style::default().fg(t.muted),
        format!("  🧠 思考（已折叠 · {chars} 字 · 点击展开，或 Ctrl+T）"),
    ));
    true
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

/// 插话气泡：用户插话（注入运行中任务）的原话。
///
/// 与普通用户消息同样用横线围框 + 靠右正文，但顶部标一行「⇢ 插话」——
/// 插话是在任务执行中途追加的，视觉上要能区分于「这一轮的开头提问」。
fn push_interject_rows(text: &str, width: usize, t: &Theme, lines: &mut Vec<CachedRow>) {
    let w = width.saturating_sub(1);
    let user = Style::default().fg(t.user);
    lines.push(CachedRow::styled(
        Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
        "  ⇢ 插话（已注入当前任务）",
    ));
    for line in textutil::strip_ansi(text).lines() {
        lines.extend(user_body_rows(line, w, user));
    }
    lines.push(CachedRow::styled(user, user_rule(w)));
    lines.push(CachedRow::empty());
}

/// 逐行渲染一段 Markdown：围栏代码块语法高亮、HTML 注释隐藏、管道表格、
/// 标题/引用/分隔线/列表与行内样式；`<summary-start>` 结论块用空行加
/// 绿色双线与任务过程分隔，块内小标题前加 `◇ ` 做视觉层级（用户 2026-12-12
/// 要求；块外标题保持原样）。
///
/// 表格只在代码块外识别（代码块里的竖线是原文）；表格行已按 `width`
/// 排好列并折好行，不会再进后续自管折行。
///
/// 代码块整块缓冲到围栏闭合后一次性按语言高亮（`syntax_highlight`，对标
/// Pi 的 highlight.js 代码着色）；HTML 注释（`<!-- -->`，可跨行）按 Pi
/// 2026-11-04 同款处理——渲染层隐藏，代码块内的注释是字面内容不剥离。
fn push_markdown_lines(lines: &mut Vec<CachedRow>, text: &str, t: &Theme, width: usize) {
    let text = textutil::strip_ansi(text);
    let raw: Vec<&str> = text.lines().collect();
    let mut in_code_block = false;
    let mut code_lang = Lang::Generic;
    let mut code_buf: Vec<&str> = Vec::new();
    let mut in_html_comment = false;
    // 是否位于 `<summary-start>` 结论块内（块内标题加 ◇ 前缀）
    let mut in_summary = false;
    let mut i = 0;
    while i < raw.len() {
        let line = raw[i];
        if line.starts_with("```") {
            if in_code_block {
                emit_code_block(lines, &code_buf, code_lang, t);
                code_buf.clear();
                in_code_block = false;
                lines.push(CachedRow::styled(Style::default().fg(t.muted), "└──"));
            } else {
                in_code_block = true;
                let info = line.trim_start_matches('`').trim();
                code_lang = lang_from_fence(info);
                lines.push(CachedRow::styled(
                    Style::default().fg(t.muted),
                    format!("┌ {info} "),
                ));
            }
            i += 1;
            continue;
        }
        if in_code_block {
            code_buf.push(line);
            i += 1;
            continue;
        }
        // HTML 注释剥离：整行注释（或注释后只剩空白）不渲染；行内注释删除
        // 后按剩余内容走常规路径
        let stripped = strip_html_comments_in_line(line, &mut in_html_comment);
        let stripped = if stripped == line {
            None
        } else {
            Some(stripped)
        };
        if stripped.as_deref().is_some_and(|s| s.trim().is_empty()) {
            i += 1;
            continue;
        }
        let line: &str = stripped.as_deref().unwrap_or(line);

        // 结论块边界：`<summary-start>` / `</summary-end>` 是模型给最终
        // 结论打的标记，标记本身不渲染——开头处画「空行 + 绿色双线」，
        // 把结论和上面的任务过程隔开。
        // 隐藏集覆盖方言与缺 `/` 的残缺形态（实证 2026-11-07：模型输出
        // `<summary-end>` 裸显——归一化折成规范闭标签只救新会话，旧历史
        // 回放与流式半程仍会看到，渲染层必须自兜底）。
        let tline = line.trim();
        if tline == "<summary-start>" || tline == "<summary_start>" || tline == "<summary>" {
            in_summary = true;
            lines.push(CachedRow::empty());
            lines.push(CachedRow::styled(
                Style::default().fg(t.ok),
                "═".repeat(width),
            ));
            lines.push(CachedRow::empty());
            i += 1;
            continue;
        }
        if matches!(
            tline,
            "</summary-end>"
                | "</summary_end>"
                | "<summary-end>"
                | "<summary_end>"
                | "</summary-start>"
                | "</summary_start>"
                | "</summary>"
        ) {
            in_summary = false;
            i += 1;
            continue;
        }
        // 表格横线与正文/表头同色：行内的竖线 `│` 是正文 span（assistant 色），
        // 横线若用 border 色，同一张表就会出现两种线色（2026-12-12 用户反馈）。
        // 表头仍加粗，但颜色与正文一致。
        if let Some((table_rows, next)) = table::render_markdown_table(
            &raw,
            i,
            width,
            Style::default().fg(t.assistant),
            Style::default()
                .fg(t.assistant)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(t.assistant),
        ) {
            lines.extend(table_rows);
            i = next;
            continue;
        }
        if render_block_line(lines, line, t, width, in_summary) {
            i += 1;
            continue;
        }
        let spans = inline_spans(line, Style::default().fg(t.assistant), t);
        lines.push(CachedRow::of(spans));
        i += 1;
    }
    // 流式半程：围栏未闭合，剩余代码照样高亮
    if in_code_block {
        emit_code_block(lines, &code_buf, code_lang, t);
    }
}

/// 代码块按语言高亮输出（`│ ` 前缀 + token 着色；跨行状态仅在块内）
fn emit_code_block(lines: &mut Vec<CachedRow>, body: &[&str], lang: Lang, t: &Theme) {
    let prefix = Style::default().fg(t.code_border);
    let mut state = HlState::default();
    for line in body {
        let mut toks: Vec<(Tok, String)> = Vec::new();
        highlight_line(lang, line, &mut state, &mut toks);
        if toks.is_empty() {
            lines.push(CachedRow::styled(prefix, "│ "));
            continue;
        }
        let mut spans: Vec<(Style, String)> = Vec::with_capacity(toks.len() + 1);
        spans.push((prefix, "│ ".to_string()));
        for (tok, text) in toks {
            spans.push((t.code_token_style(tok), text));
        }
        lines.push(CachedRow::of(spans));
    }
}

/// 单行块级 Markdown（标题/引用/分隔线/无序列表）→ 渲染行。
///
/// 返回 `false` 表示这一行不是块级语法，交给普通正文路径（仍吃行内样式）。
///
/// `in_summary` 为真（`<summary-start>` 结论块内）时，标题前加 `◇ ` 前缀，
/// 让总结里的小标题在长段落中一眼可辨；块外标题不加。
fn render_block_line(
    lines: &mut Vec<CachedRow>,
    line: &str,
    t: &Theme,
    width: usize,
    in_summary: bool,
) -> bool {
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
        let text = if in_summary {
            format!("◇ {title}")
        } else {
            title.to_string()
        };
        lines.push(CachedRow::styled(style, text));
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
/// 所以「条数 + 字节摘要 + 末条长度」足以检测任何可见变化。
///
/// 归档与权威历史分开传：压缩会把 `messages` 的前缀挪进归档，两边条数
/// 此消彼长但展示序列不变；签名合起来算才不会因为一次压缩误判成「内容
/// 大变」而丢掉缓存（也不会漏掉归档真正增长的那次）。
///
/// 归档段只增不改，用「末条长度」代替整段求和：长会话里归档可能有几 MB，
/// 每帧对它做 O(总字节) 扫描会把流式渲染拖慢。
///
/// 性能口径：签名使用 `text_len()` 零分配读取，数值必须与改造前的
/// `as_text().len()` 完全一致，见下方 `signature_matches_as_text_len` 门禁。
///
/// 生产路径由 `App::message_sig`（增量备忘录命中 O(1)）替代；本函数只供
/// `signature_tests` 做等价性门禁，故 `cfg(test)`。
#[cfg(test)]
pub(super) fn messages_signature(
    archived: &[ChatMessage],
    messages: &[ChatMessage],
) -> (usize, usize, Option<(String, usize)>) {
    // 这里每帧都会跑（每次击键 / 每个流式 token / 每次 50ms dirty 帧），
    // 用 `text_len()` 而不是 `as_text().len()`：后者会把每条消息的正文整段
    // 克隆成 String 只为取一个长度，长工具结果下是 O(历史字节) 的无谓分配。
    let count = archived.len() + messages.len();
    let archived_bytes = archived.last().map(|m| m.content.text_len()).unwrap_or(0);
    let live_bytes: usize = messages.iter().map(|m| m.content.text_len()).sum();
    let last = messages
        .last()
        .or_else(|| archived.last())
        .map(|m| (m.role.clone(), m.content.text_len()));
    (count, archived_bytes + live_bytes, last)
}

#[cfg(test)]
mod signature_tests {
    use super::messages_signature;
    use sinocode_models::types::{ChatMessage, ContentBlock, MessageContent};

    /// 零分配改造的等价性门禁：`text_len()` 必须与旧的 `as_text().len()`
    /// 逐条一致（含多模态 Blocks 的 `join("\n")` 分隔符口径），否则缓存签名
    /// 会在旧会话里漂移，导致重建或缺帧。
    #[test]
    fn signature_matches_as_text_len() {
        let mut archived = vec![
            ChatMessage::user("归档首条"),
            ChatMessage::assistant("归档 *markdown* 内容\n第二行"),
        ];
        archived.push(ChatMessage::user_multimodal(
            "图片问题",
            vec![("image/png".into(), "base64-data".into())],
        ));
        let mut live = vec![
            ChatMessage::user("实时提问"),
            ChatMessage::assistant("实时回答，含中文与 emoji 🚀"),
        ];
        let blocks_msg = ChatMessage {
            content: MessageContent::blocks(vec![
                ContentBlock::Text {
                    text: "第一块".into(),
                },
                ContentBlock::Text {
                    text: "第二块".into(),
                },
            ]),
            ..ChatMessage::assistant("")
        };
        live.push(blocks_msg);

        let (count, bytes, last) = messages_signature(&archived, &live);
        let old_archived_bytes = archived.last().unwrap().content.as_text().len();
        let old_live_bytes: usize = live.iter().map(|m| m.content.as_text().len()).sum();
        let old_last = live
            .last()
            .map(|m| (m.role.clone(), m.content.as_text().len()));

        assert_eq!(count, archived.len() + live.len());
        assert_eq!(bytes, old_archived_bytes + old_live_bytes);
        assert_eq!(last, old_last);
        // Blocks 变体的分隔符开销必须被算进去（不是简单把两块长度相加）
        assert_eq!(
            live.last().unwrap().content.text_len(),
            live.last().unwrap().content.as_text().len()
        );
    }
}
