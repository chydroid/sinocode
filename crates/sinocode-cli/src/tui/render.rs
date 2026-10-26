// =============================================================================
// SinoCode TUI - 渲染层
// =============================================================================
// 界面只负责「把状态画出来」：判定与放行都留在 `App` 与 `ToolExecutor` 里，
// 这一层不写规则、不改状态。拆成子模块而不是新 crate：渲染函数要读 `App` 的
// 私有字段，子模块天然看得见，不必为此把字段改成 pub(crate) 而对全 crate 开放。

use super::*;
use unicode_width::UnicodeWidthStr;

/// 右侧面板（Token/Diff）的固定宽度（布局与折行宽度共用，单一来源）
pub(super) const SIDE_PANEL_WIDTH: u16 = 35;

/// 对话区内宽（折行宽度）：`ui()` 布局与 `sync_chat_cache` 共用同一口径。
/// 窄终端下 Layout 求解（Percentage(100)+Length(35)）可能把左区挤到比
/// 简单减法更小——那是 cassowary 的挤压，本函数按名义宽度计算，偏差
/// 只影响极端窄屏的折行位置，不丢字（登记 §9.15 边界）。
pub(super) fn chat_area_width(total_width: u16, side_panel: SidePanel) -> u16 {
    match side_panel {
        SidePanel::Hidden => total_width,
        SidePanel::Token | SidePanel::Diff | SidePanel::TaskGraph => {
            total_width.saturating_sub(SIDE_PANEL_WIDTH)
        }
    }
}

// =============================================================================
// 渲染
// =============================================================================

/// 渲染 TUI 界面（`tui` 每帧调这一个入口，其余函数都是它的内部构件）
pub(super) fn ui(f: &mut Frame, app: &App) {
    // 根据右侧面板状态决定布局
    let right_constraint = match app.side_panel {
        SidePanel::Hidden => Constraint::Min(0),
        SidePanel::Token | SidePanel::Diff | SidePanel::TaskGraph => {
            Constraint::Length(SIDE_PANEL_WIDTH)
        }
    };

    // 主布局：左侧主区域 + 右侧面板
    let main_layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(100), // 左侧主区域
            right_constraint,            // 右侧面板
        ])
        .split(f.area());

    let left_area = main_layout[0];
    let right_area = main_layout[1];

    // 左侧布局：标题栏 + 对话区 + 审批条 + 输入框
    // 审批条只在有待批请求时占位，否则收成 0 行，不动其余渲染函数。
    let show_approval = app.pending_approval.is_some();
    // 审批条高度是定值，多一行内容就多留一行：有「可放行路径」时若仍给 6 行，
    // 最底下的按键提示会被裁掉，用户看不到 `[p]` 也就永远不会去按它。
    let has_path_target = app
        .pending_approval
        .as_ref()
        .map(|pending| pending.path_target.is_some())
        .unwrap_or(false);
    let left_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // 标题栏
            Constraint::Min(5),    // 对话区
            if show_approval {
                Constraint::Length(if has_path_target { 7 } else { 6 })
            } else {
                Constraint::Length(0)
            },
            Constraint::Length(3), // 输入框
            Constraint::Length(1), // 快捷键提示
        ])
        .split(left_area);

    render_title_bar(f, left_layout[0], app);
    render_chat_area(f, left_layout[1], app);
    if show_approval {
        render_approval_bar(f, left_layout[2], app);
    }
    render_input_box(f, left_layout[3], app);
    render_shortcut_bar(f, left_layout[4], app);

    // 右侧面板
    if app.side_panel != SidePanel::Hidden {
        match app.side_panel {
            SidePanel::Token => render_token_panel(f, right_area, app),
            SidePanel::Diff => render_diff_panel(f, right_area, app),
            SidePanel::TaskGraph => render_task_graph_panel(f, right_area, app),
            SidePanel::Hidden => {}
        }
    }
}

/// 渲染任务图面板（规划 M5「对外暴露」→ TUI 消费入口）。
///
/// 只读消费：`TaskConsumeView` 每次现算阻塞原因（M4 约束，不写任何
/// `task_event`），与 Pi `blocked(record)` 无状态纯函数一致。
fn render_task_graph_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" 任务图 ");
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(consume) = app.task_consume.as_ref() else {
        let placeholder = Paragraph::new("任务图未装配\n\n（会话保存未启用或装配失败）")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(placeholder, inner);
        return;
    };

    let text = consume.render(app.session_id.as_deref());
    let paragraph = Paragraph::new(text).wrap(Wrap { trim: true });
    f.render_widget(paragraph, inner);
}

/// 渲染标题栏
fn render_title_bar(f: &mut Frame, area: Rect, app: &App) {
    let mode_str = if app.plan_mode { "Plan" } else { "Code" };
    let status_str = match app.status {
        AppStatus::Idle => "就绪",
        AppStatus::Generating => "推理中...",
        AppStatus::ToolCalling => "工具调用中...",
        AppStatus::AwaitingApproval => "等待审批...",
        AppStatus::Error => "错误",
    };

    let title = Line::from(vec![
        Span::styled(
            " SinoCode",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" v{}", env!("CARGO_PKG_VERSION")),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw(" │ "),
        Span::styled(&app.model_name, Style::default().fg(Color::Yellow)),
        Span::raw(" │ "),
        Span::styled(
            mode_str,
            Style::default()
                .fg(if app.plan_mode {
                    Color::Magenta
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" │ "),
        Span::styled(
            status_str,
            Style::default().fg(match app.status {
                AppStatus::Idle => Color::Green,
                AppStatus::Generating | AppStatus::ToolCalling => Color::Yellow,
                AppStatus::AwaitingApproval => Color::LightRed,
                AppStatus::Error => Color::Red,
            }),
        ),
    ]);

    let paragraph =
        Paragraph::new(title).style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(paragraph, area);
}

/// 渲染对话区域
///
/// 行内容来自 `App.chat_cache`（`App::sync_chat_cache` 在 draw 前按签名
/// 刷新，内容变化才重建，§9.2 #5 增量渲染）；本函数只负责滚动计算与
/// `Paragraph` 绘制。debug 构建下核对缓存签名与当前状态一致，防止将来
/// 出现「忘了 sync 就渲染」的调用方画出陈旧内容。
///
/// 缓存命中路径的渲染零字符串拷贝（自管行类型 `rows.rs`，`Cow::Borrowed`
/// 借用缓存里的 `Rc<str>`）——每帧只剩每行一个 `Vec<Span>` 骨架分配
///（§9.14 边界 3 的自管行类型已落地）。
fn render_chat_area(f: &mut Frame, area: Rect, app: &App) {
    debug_assert_eq!(
        {
            let mut key = app.chat_cache_key(chat_area_width(f.area().width, app.side_panel));
            key.width = app.chat_cache.key.width;
            key
        },
        app.chat_cache.key,
        "渲染前必须先 sync_chat_cache（run_tui 主循环与测试 helper 负责）"
    );
    let doc = &app.chat_cache.doc;
    let total_lines = doc.rows.len();

    // 计算滚动
    let visible_height = area.height.saturating_sub(2) as usize; // 减去边框
    let max_scroll = total_lines.saturating_sub(visible_height);
    let effective_scroll = app.scroll_offset.min(max_scroll);

    let chat_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray));

    // 行内容已预折（chat_doc → wrap，§9.2 #5）且为自管行类型（rows.rs，
    // §9.14 边界 3）：`borrow_rows` 以 Cow::Borrowed 借用缓存里的 Rc<str>——
    // 字符串零拷贝，每帧只剩每行一个 Vec<Span> 骨架分配
    let paragraph = Paragraph::new(super::rows::borrow_rows(&doc.rows))
        .block(chat_block)
        .scroll((effective_scroll as u16, 0));

    f.render_widget(paragraph, area);
}

/// 渲染审批条
///
/// 显示待批工具、参数摘要与被拦原因（原因来自执行器本身，不另立一套判定），
/// 并列出三个按键。参数与原因各自截断，避免长命令撑爆固定 6 行区块。
fn render_approval_bar(f: &mut Frame, area: Rect, app: &App) {
    let Some(pending) = app.pending_approval.as_ref() else {
        return;
    };
    let clip = |text: &str, max: usize| -> String {
        if text.chars().count() <= max {
            text.to_string()
        } else {
            format!(
                "{}…",
                text.chars().take(max.saturating_sub(1)).collect::<String>()
            )
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 需要你的确认 ")
        .style(Style::default().fg(Color::LightRed));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("工具: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                clip(&pending.tool, 60),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("参数: ", Style::default().fg(Color::DarkGray)),
            Span::raw(clip(&pending.args, inner.width.saturating_mul(2) as usize)),
        ]),
        Line::from(vec![
            Span::styled("原因: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                clip(&pending.reason, 120),
                Style::default().fg(Color::Yellow),
            ),
        ]),
    ];
    // 有可放行路径时才多一行：用户要看得见「这次授权到底放开哪个文件」
    if let Some(target) = pending.path_target.as_ref() {
        lines.push(Line::from(vec![
            Span::styled("可放行路径: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                clip(target, inner.width.saturating_mul(2) as usize),
                Style::default().fg(Color::Cyan),
            ),
        ]));
    }
    // 四个放行档位只显示**真的能解开这次拒绝**的键，可用性全部来自执行器
    // （见 `AppEvent::ApprovalRequired` 的 `can_grant` / `can_persist_allow` /
    // `path_target`）。被安全门拦下的调用只留「拒绝」，用户不会按到一个
    // 按了不生效的键。键位提示保持短标签：条高按「一行提示占一行」留白，
    // 提示折行就会被裁掉。
    let mut keys = Vec::new();
    if pending.can_grant {
        keys.push(Span::styled("[y] ", Style::default().fg(Color::Green)));
        keys.push(Span::raw("本次允许  "));
        keys.push(Span::styled("[a] ", Style::default().fg(Color::Green)));
        keys.push(Span::raw("本会话都允许  "));
    }
    if pending.can_persist_allow {
        keys.push(Span::styled("[s] ", Style::default().fg(Color::Green)));
        keys.push(Span::raw("始终允许  "));
    }
    if pending.path_target.is_some() {
        keys.push(Span::styled("[p] ", Style::default().fg(Color::Green)));
        keys.push(Span::raw("允许该路径  "));
    }
    keys.push(Span::styled("[n]/Esc ", Style::default().fg(Color::Red)));
    keys.push(Span::raw("拒绝"));
    lines.push(Line::from(keys));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// 渲染输入框
fn render_input_box(f: &mut Frame, area: Rect, app: &App) {
    let input_style = match app.input_mode {
        InputMode::Normal => Style::default().fg(Color::DarkGray),
        InputMode::Editing => Style::default().fg(Color::White),
    };

    let mut title = match app.input_mode {
        InputMode::Normal => String::from(" 按 i 进入编辑模式 "),
        InputMode::Editing => String::from(" 输入消息 (Enter 发送，生成中则排队; Esc 退出编辑) "),
    };
    if !app.follow_ups.is_empty() {
        title.push_str(&format!(
            "· 排队 {} 条，空输入时 Esc 取回 ",
            app.follow_ups.len()
        ));
    }

    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(match app.input_mode {
            InputMode::Normal => Style::default().fg(Color::DarkGray),
            InputMode::Editing => Style::default().fg(Color::Cyan),
        })
        .title(title);

    let input = Paragraph::new(app.input.as_str())
        .style(input_style)
        .block(input_block)
        .wrap(Wrap { trim: true });

    f.render_widget(input, area);

    // 显示光标（仅编辑模式）
    if app.input_mode == InputMode::Editing {
        // 计算光标在输入框内的位置
        let input_area = area.inner(Margin {
            vertical: 0,
            horizontal: 1,
        });
        // 光标列按**显示宽度**算，不按字符数：CJK 占 2 列，按字符数会把
        // 中文输入的光标画进已写下的字中间。多行输入（含 \n）的行号仍是
        // 旧账（§9.6 已知边界），这里只把宽度口径修对。
        let cursor_width = UnicodeWidthStr::width(&app.input[..app.cursor_position]);
        // 兜底防止终端宽度为 0 时除零 panic，并统一 row/col 使用同一除数
        let width = (input_area.width as usize).max(1);
        let row = cursor_width / width;
        let col = cursor_width % width;

        f.set_cursor_position((input_area.x + col as u16, input_area.y + row as u16));
    }
}

/// 渲染快捷键提示栏
fn render_shortcut_bar(f: &mut Frame, area: Rect, app: &App) {
    // 聚焦卡片时 Esc 的语义变了（取消聚焦而非退出），提示条必须跟着换，
    // 否则用户会以为按 Esc 会退出而不敢按。
    let shortcuts = if app.input_mode == InputMode::Normal && app.focused_card.is_some() {
        " ❯卡片  Enter/Space:展开/收起  o/O:切卡片  Esc:取消聚焦  ↑↓:滚动"
    } else {
        match app.input_mode {
            InputMode::Normal => " ↑↓:滚动  o/O:工具卡片  Tab:面板  Ctrl+P:Plan  Ctrl+L:清屏  i:编辑  q:退出",
            InputMode::Editing => {
                " Enter/Ctrl+S:发送  Ctrl+←→:按词  Ctrl+W/K/U/Y/Z:编辑  Tab:面板  Ctrl+P:Plan  Ctrl+L:清屏  Ctrl+C:退出"
            }
        }
    };

    let paragraph =
        Paragraph::new(shortcuts).style(Style::default().fg(Color::DarkGray).bg(Color::Black));
    f.render_widget(paragraph, area);
}

/// 渲染 Token 监控面板
fn render_token_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Token 监控 ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    let total_tokens = app.total_prompt_tokens + app.total_completion_tokens;
    let usage_ratio = if app.context_window > 0 {
        total_tokens as f64 / app.context_window as f64
    } else {
        0.0
    };

    let prompt_ratio = if app.context_window > 0 {
        app.total_prompt_tokens as f64 / app.context_window as f64
    } else {
        0.0
    };

    let completion_ratio = if app.context_window > 0 {
        app.total_completion_tokens as f64 / app.context_window as f64
    } else {
        0.0
    };

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // 总用量
            Constraint::Length(1), // 进度条
            Constraint::Length(1), // 空行
            Constraint::Length(2), // 输入 Token
            Constraint::Length(1), // 进度条
            Constraint::Length(1), // 空行
            Constraint::Length(2), // 输出 Token
            Constraint::Length(1), // 进度条
            Constraint::Length(1), // 空行
            Constraint::Length(1), // 上下文窗口
            Constraint::Length(1), // 消息数
            Constraint::Min(0),    // 剩余空间
        ])
        .split(inner);

    // 总用量
    let total_label = Paragraph::new(Line::from(vec![
        Span::styled("总用量: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", total_tokens),
            Style::default()
                .fg(if usage_ratio > 0.8 {
                    Color::Red
                } else if usage_ratio > 0.5 {
                    Color::Yellow
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" / {}", app.context_window),
            Style::default().fg(Color::DarkGray),
        ),
    ]));
    f.render_widget(total_label, layout[0]);

    // 总用量进度条
    let gauge_color = if usage_ratio > 0.8 {
        Color::Red
    } else if usage_ratio > 0.5 {
        Color::Yellow
    } else {
        Color::Green
    };
    let total_gauge = Gauge::default()
        .gauge_style(Style::default().fg(gauge_color).bg(Color::DarkGray))
        .ratio(usage_ratio.min(1.0))
        .label(format!("{:.1}%", usage_ratio * 100.0));
    f.render_widget(total_gauge, layout[1]);

    // 输入 Token
    let prompt_label = Paragraph::new(Line::from(vec![
        Span::styled("输入: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.total_prompt_tokens),
            Style::default().fg(Color::Blue),
        ),
    ]));
    f.render_widget(prompt_label, layout[3]);

    let prompt_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Blue).bg(Color::DarkGray))
        .ratio(prompt_ratio.min(1.0));
    f.render_widget(prompt_gauge, layout[4]);

    // 输出 Token
    let completion_label = Paragraph::new(Line::from(vec![
        Span::styled("输出: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.total_completion_tokens),
            Style::default().fg(Color::Magenta),
        ),
    ]));
    f.render_widget(completion_label, layout[6]);

    let completion_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Magenta).bg(Color::DarkGray))
        .ratio(completion_ratio.min(1.0));
    f.render_widget(completion_gauge, layout[7]);

    // 上下文窗口
    let window_label = Paragraph::new(Line::from(vec![
        Span::styled("窗口: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.context_window),
            Style::default().fg(Color::DarkGray),
        ),
    ]));
    f.render_widget(window_label, layout[9]);

    // 消息数
    let msg_label = Paragraph::new(Line::from(vec![
        Span::styled("消息: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.messages.len()),
            Style::default().fg(Color::Cyan),
        ),
    ]));
    f.render_widget(msg_label, layout[10]);
}

/// 渲染 Diff 预览面板
fn render_diff_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Diff 预览 ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    if app.diff_content.is_empty() {
        let placeholder = Paragraph::new("暂无 Diff 内容\n\n工具修改文件后将在此显示")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(placeholder, inner);
        return;
    }

    let lines: Vec<Line> = app
        .diff_content
        .iter()
        .map(|dl| {
            let style = match dl.line_type {
                DiffLineType::Added => Style::default().fg(Color::Green),
                DiffLineType::Removed => Style::default().fg(Color::Red),
                DiffLineType::Header => Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
                DiffLineType::Context => Style::default().fg(Color::White),
            };
            Line::from(Span::styled(&dl.content, style))
        })
        .collect();

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(paragraph, inner);
}
