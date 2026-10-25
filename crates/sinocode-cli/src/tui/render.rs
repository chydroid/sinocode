// =============================================================================
// SinoCode TUI - 渲染层
// =============================================================================
// 界面只负责「把状态画出来」：判定与放行都留在 `App` 与 `ToolExecutor` 里，
// 这一层不写规则、不改状态。拆成子模块而不是新 crate：渲染函数要读 `App` 的
// 私有字段，子模块天然看得见，不必为此把字段改成 pub(crate) 而对全 crate 开放。

use super::*;
use unicode_width::UnicodeWidthStr;

// =============================================================================
// 渲染
// =============================================================================

/// 渲染 TUI 界面（`tui` 每帧调这一个入口，其余函数都是它的内部构件）
pub(super) fn ui(f: &mut Frame, app: &App) {
    // 根据右侧面板状态决定布局
    let right_constraint = match app.side_panel {
        SidePanel::Hidden => Constraint::Min(0),
        SidePanel::Token | SidePanel::Diff => Constraint::Length(35),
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
            SidePanel::Hidden => {}
        }
    }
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
fn render_chat_area(f: &mut Frame, area: Rect, app: &App) {
    let mut lines: Vec<Line> = Vec::new();

    // 渲染历史消息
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
                    text_line,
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

    // 计算滚动
    let visible_height = area.height.saturating_sub(2) as usize; // 减去边框
    let total_lines = lines.len();
    let max_scroll = total_lines.saturating_sub(visible_height);
    let effective_scroll = app.scroll_offset.min(max_scroll);

    let chat_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray));

    let paragraph = Paragraph::new(lines)
        .block(chat_block)
        .wrap(Wrap { trim: false })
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
