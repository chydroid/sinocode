// =============================================================================
// SinoCode TUI - 渲染层
// =============================================================================
// 界面只负责「把状态画出来」：判定与放行都留在 `App` 与 `ToolExecutor` 里，
// 这一层不写规则、不改状态。拆成子模块而不是新 crate：渲染函数要读 `App` 的
// 私有字段，子模块天然看得见，不必为此把字段改成 pub(crate) 而对全 crate 开放。

use crate::syntax_highlight::{highlight_line, lang_from_path, HlState, Tok};
use sinocode_tools::diff_view::parse_target_path;

use super::component::Component;
use super::*;
use crate::tui::theme::{self, Theme};
use ratatui::layout::Alignment;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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

/// 一帧渲染产出的几何信息（主循环存回 `App`，键鼠/滚动条/搜索定位共用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameInfo {
    /// 对话区可见内容行数（不含最底预留的「回到底部」提示行）
    pub viewport_rows: u16,
    /// 对话区内容矩形（无边框；滚动条就贴在它最右列）
    pub chat_inner: Rect,
    /// 「回到底部」提示条矩形（仅本帧真的画出时非 None；鼠标点击命中用，
    /// 与渲染同一来源，键位重绑/窄屏裁剪后命中范围自动跟随）
    pub jump_hint: Option<Rect>,
    /// 输入框内容区（鼠标拖选命中用）
    pub input_view: InputView,
}

/// 输入框内容区几何：文本矩形 + 当前视口滚动行
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct InputView {
    /// 输入文本的可用矩形（不含边框与左右留白）
    pub text_rect: Rect,
    /// 内容向上滚出的行数（命中反查要加回来）
    pub scroll: usize,
}

/// 渲染 TUI 界面（`tui` 每帧调这一个入口，其余函数都是它的内部构件）
///
/// 返回对话区几何（[`FrameInfo`]）：主循环存回 `App.chat_viewport` 与
/// `App.chat_inner`，让键鼠滚动、滚动条拖拽、搜索定位与渲染用同一视口口径。
pub(super) fn ui(f: &mut Frame, app: &App) -> FrameInfo {
    // 浅色主题自带背景（2026-11-16 重做）：先整帧铺一层暖白底，再让各组件
    // 在上面画。旧版把背景完全交给终端，深色终端上黑字直接不可见。
    // 深色主题 `bg=None`，继续跟随用户终端配色（历史行为零变化）。
    if let Some(bg) = app.theme.bg {
        let frame_area = f.area();
        f.buffer_mut()
            .set_style(frame_area, Style::default().fg(app.theme.text).bg(bg));
    }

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

    // 左侧布局：对话区 + 审批条 + 输入框 + 状态栏
    // 审批条只在有待批请求时占位，否则收成 0 行，不动其余渲染函数。
    let show_approval = app.pending_approval.is_some();
    // 审批条高度与渲染同源：先用与 `render_approval_bar` 同一份内容构造数出
    // 逻辑行数（宽度口径 = 左区宽度 − 边框 2），再加边框定高。此前高度固定
    // 6/7 行、参数折行交给 Paragraph 自折，长 py 命令会把最底下的按键提示行
    // 挤出屏幕——用户只看到「等待审批」却找不到任何可批准的按键（v1.0.533 实测）。
    // 上限 16 行：极端长输入不允许吃满整屏。
    let approval_height = if show_approval {
        (approval_bar_content(app, left_area.width).len() as u16)
            .saturating_add(2)
            .min(APPROVAL_BAR_MAX_HEIGHT)
    } else {
        0
    };
    let input_h = input_height(app, left_area.width);
    // 底部「子代理工作」面板：输入框之下、状态栏之上；无子代理时 0 行
    // （布局与历史版本完全一致，用户要求「没有工作时恢复原状」）。
    let subagent_h = subagent_panel_height(app, left_area.height, approval_height, input_h);
    let left_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5), // 对话区
            Constraint::Length(approval_height),
            Constraint::Length(input_h), // 输入框：单行 3，多行自适应长高（上限 8）
            Constraint::Length(subagent_h),
            Constraint::Length(1), // 状态栏（顶栏/底栏合并成一条）
        ])
        .split(left_area);

    // 各区域都是 `Component`：布局定矩形，组件只画（组件实现见下方）
    let jump_hint = ChatView.render(f, left_layout[0], app);
    if show_approval {
        ApprovalBar.render(f, left_layout[1], app);
    }
    let input_view = render_input_box(f, left_layout[2], app);
    SubagentPanel.render(f, left_layout[3], app);
    StatusBar.render(f, left_layout[4], app);

    // 右侧面板（Component，按需绘制）
    match app.side_panel {
        SidePanel::Token => TokenPanel.render(f, right_area, app),
        SidePanel::Diff => DiffPanel.render(f, right_area, app),
        SidePanel::TaskGraph => TaskGraphPanel.render(f, right_area, app),
        SidePanel::Hidden => {}
    }

    // 补全候选下拉（§9.27）：覆盖对话区底部，晚画 = 在聊天行之上
    // （模态会话选择器比它更上层，在其后画）
    render_completion_menu(f, input_view, app);

    // 会话选择器（/resume 无参）：模态覆盖层，画在主布局之上（最后画 = 最上层）
    if app.session_picker.is_some() {
        render_session_picker(f, f.area(), app);
    }

    // 模型选择器（/model 无参）：同款模态覆盖层（比会话选择器更上层，后画）
    if app.model_picker.is_some() {
        render_model_picker(f, f.area(), app);
    }

    // /fork（无参）用户消息选择器：同款居中模态
    if app.fork_picker.is_some() {
        render_fork_picker(f, f.area(), app);
    }

    // 搜索 overlay（/find 无参）：最上层的紧凑浮动条，贴在对话区底部
    if app.search_overlay.is_some() {
        render_search_overlay(f, f.area(), app);
    }

    // Ctrl+R 历史搜索：同款紧凑浮动条（编辑态内联）
    if app.history_search.is_some() {
        render_history_search(f, f.area(), app);
    }

    // 全屏会话树浏览器（/tree）：覆盖整个 frame
    if app.session_tree.is_some() {
        render_session_tree(f, f.area(), app);
    }

    // 任务清单只读弹窗（/tasks、/todolist）：最后画 = 最上层
    if app.task_overlay.is_some() {
        render_task_overlay(f, f.area(), app);
    }

    // 浅色模式收尾：渲染层还有大量为深底写死的颜色字面量（白字标题/表格、
    // 黄工具名、青焦点标、深绿深红 diff 底…）。逐个改走主题字段的改动面
    // 过大且容易漏，这里在所有组件（含模态覆盖层）画完之后做一次集中映射。
    // 必须在最后一层之后执行，否则后画的层会绕过映射。
    if app.theme.bg.is_some() {
        for cell in f.buffer_mut().content.iter_mut() {
            if let Some(fg) = theme::light_fg_override(cell.fg) {
                cell.fg = fg;
            }
            if let Some(bg) = theme::light_bg_override(cell.bg) {
                cell.bg = bg;
            }
        }
    }

    // 对话区几何：可见行数（render_chat_area 的同一口径：最底 1 行留给
    // 回底提示）+ 内容矩形（无边框后直接覆盖整个对话区）
    let chat_area = left_layout[0];
    FrameInfo {
        viewport_rows: chat_area.height.saturating_sub(1),
        chat_inner: chat_area,
        jump_hint,
        input_view,
    }
}

// ── UI 组件（`Component` 的区域实现；绘制逻辑即下方各 render_* 函数）──
//
// 零大小结构体 + 一段委托，把「区域绘制」纳入统一的 `Component` 接口：`ui()`
// 布局定矩形，组件只画。加新面板 = 实现一个 Component，不动 `ui()`（结构价值）。
// 绘制逻辑**不动**（render_tests 逐帧锁着输出），此处只套统一接口。

/// 状态栏（顶栏 + 底栏合并成一条，占屏幕最后一行）
///
/// 此前是两条固定信息条：顶栏放品牌/模型/模式/状态/项目/分支，底栏放
/// 权限模式/切换键/更新提示。两条各占一行、信息互补但有重复（模式与状态
/// 分居两端），窄屏下反而挤压对话区。现在合成一条：左侧放「运行态」
/// （品牌/模型/模式/权限），中段放项目，右段放更新/键位提示，最右放状态段。
pub(super) struct StatusBar;
impl Component for StatusBar {
    fn render(&self, f: &mut Frame, area: Rect, app: &App) {
        render_status_bar(f, area, app);
    }
}

pub(super) struct ChatView;
impl ChatView {
    /// 对话区渲染 + 回报「回到底部」提示条矩形（本帧没画时为 None）。
    /// 不走 `Component`：与输入框同理，需要回报几何供鼠标命中（`FrameInfo.jump_hint`）。
    /// 模态/浮层（补全菜单、会话/模型选择器、搜索条、会话树、任务清单弹窗）盖住提示条时
    /// 回报 None——条子看不见就不可点，点击仍归浮层背后的原有口径。
    fn render(&self, f: &mut Frame, area: Rect, app: &App) -> Option<Rect> {
        let hint = render_chat_area(f, area, app);
        let covered = app.completion.is_some()
            || app.session_picker.is_some()
            || app.model_picker.is_some()
            || app.fork_picker.is_some()
            || app.search_overlay.is_some()
            || app.history_search.is_some()
            || app.session_tree.is_some()
            || app.task_overlay.is_some();
        if covered {
            None
        } else {
            hint
        }
    }
}

pub(super) struct ApprovalBar;
impl Component for ApprovalBar {
    fn render(&self, f: &mut Frame, area: Rect, app: &App) {
        render_approval_bar(f, area, app);
    }
}

/// 底部「子代理工作」面板（输入框之下、状态栏之上）
///
/// 高度由 [`subagent_panel_height`] 决定：没有正在工作的子代理时是 0 行，
/// 组件空跑不画——布局与没有这个面板时完全一致（用户要求恢复原状）。
pub(super) struct SubagentPanel;
impl Component for SubagentPanel {
    fn render(&self, f: &mut Frame, area: Rect, app: &App) {
        render_subagent_panel(f, area, app);
    }
}

pub(super) struct TokenPanel;
impl Component for TokenPanel {
    fn render(&self, f: &mut Frame, area: Rect, app: &App) {
        render_token_panel(f, area, app);
    }
}

pub(super) struct DiffPanel;
impl Component for DiffPanel {
    fn render(&self, f: &mut Frame, area: Rect, app: &App) {
        render_diff_panel(f, area, app);
    }
}

pub(super) struct TaskGraphPanel;
impl Component for TaskGraphPanel {
    fn render(&self, f: &mut Frame, area: Rect, app: &App) {
        render_task_graph_panel(f, area, app);
    }
}

/// 渲染任务图面板（规划 M5「对外暴露」→ TUI 消费入口）。
///
/// 只读消费：`TaskConsumeView` 每次现算阻塞原因（M4 约束，不写任何
/// `task_event`），与 Pi `blocked(record)` 无状态纯函数一致。
fn render_task_graph_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.border))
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

/// 状态栏一格：文案 + 样式 + 可选内嵌提示段 + 窄屏丢弃优先级（越大越不该丢）
#[derive(Clone, Debug)]
struct BarCell {
    text: String,
    style: Style,
    /// 内嵌在 text 之后的提示段；窄屏时 hint 段可独立降级（先丢 hint 保留主值）
    hint: Option<(String, Style)>,
    /// 丢弃优先级：0 = 最先丢，数值越大越晚丢
    priority: u8,
}

impl BarCell {
    fn new(text: impl Into<String>, style: Style, priority: u8) -> Self {
        Self {
            text: text.into(),
            style,
            hint: None,
            priority,
        }
    }

    /// 带内嵌提示段（提示段可独立降级：窄屏时先丢 hint 保留主值）
    fn with_hint(mut self, hint: String, style: Style) -> Self {
        self.hint = Some((hint, style));
        self
    }

    fn width(&self) -> usize {
        let h = self
            .hint
            .as_ref()
            .map(|(t, _)| UnicodeWidthStr::width(t.as_str()))
            .unwrap_or(0);
        UnicodeWidthStr::width(self.text.as_str()) + h
    }

    /// 丢弃 hint 段（保留主值）
    fn strip_hint(&mut self) {
        self.hint = None;
    }
}

/// 上滚时首行固定的用户指令：取「视口顶部已经越过的最后一条用户输入」。
///
/// `prompt_rows` 与这里筛出的用户消息一一对应（归档段 + 实时段，顺序一致；
/// 插话/引擎注入消息不在 prompt_rows 里，也不该当普通指令固定显示）。
pub(super) fn sticky_prompt_text(app: &App, scroll: usize) -> Option<String> {
    if !app.sticky_prompt || app.follow_bottom || scroll == 0 {
        return None;
    }
    let mut texts: Vec<String> = Vec::new();
    for msg in app.archived_messages.iter().chain(app.messages.iter()) {
        if msg.role != "user" {
            continue;
        }
        if sinocode_core::soft_interrupt::parse_injected_message(&msg.content.as_text()).is_some() {
            continue;
        }
        if sinocode_core::agent::is_agent_injected_user_message(msg) {
            continue;
        }
        texts.push(msg.content.as_text());
    }
    let mut chosen = None;
    for (row, text) in app.chat_cache.doc.prompt_rows.iter().zip(texts.iter()) {
        if *row < scroll {
            chosen = Some(text.clone());
        } else {
            break;
        }
    }
    chosen
}

/// 权限颜色：full 红、relaxed 深绿、recommended 深黄、strict 保持原深灰。
/// 颜色走主题语义字段（浅色主题下经 `light_fg_override` 统一压深），
/// 不再写死 ANSI 深色 RGB。
pub(super) fn permission_style(mode: &str, strict_style: Style, theme: Theme) -> Style {
    let color = match mode {
        "full" => Some(theme.error),
        "relaxed" => Some(theme.ok),
        "recommended" => Some(theme.warn),
        _ => None,
    };
    match color {
        Some(c) => Style::default().fg(c),
        None => strict_style,
    }
}

/// 状态栏左段固定的运行态单元格（品牌 / 版本 / 模型 / 模式 / 权限）
///
/// 优先级按「用户此刻需要什么」排：
/// - 权限最高：等待审批时首先要知道该不该按 y（状态段已移到最右侧，见 status_cell）；
/// - 项目次之：这是提问上下文，旧顶栏一直常驻显示，不该因为合并而丢；
/// - 模型 / 模式再次：切模型后确认一眼有用，但 `/model` 随时可查；
/// - 品牌 / 版本最低：纯装饰，窄屏最先让位。
fn status_bar_cells(app: &App) -> Vec<BarCell> {
    let faint = Style::default().fg(Color::DarkGray);
    let mode_str = if app.plan_mode { "Plan" } else { "Code" };
    // 品牌与版本合并为一格（用户要求）：主名青色、版本号 faint 两段，同一格渲染。
    // 版本作为可剥离的 hint：窄屏先丢版本，再丢整格。
    let brand_text = " SinoCode".to_string();
    let brand_hint = format!(" v{}", env!("CARGO_PKG_VERSION"));
    // 模式格内嵌 Ctrl+P切换 提示（用户要求）：模式值保留原色（Plan 紫 / Code 绿），
    // 切换键提示段用 faint（与普通文字一致，不再继承模式色），提示前留一个空格
    // 与模式值分开。提示文案取自生效键位表（`TuiAction::TogglePlan` 首选绑定），
    // 无绑定时只报模式值不报提示。
    let plan_key_hint = primary_label(app, keymap::TuiAction::TogglePlan)
        .map(|k| format!(" {k}切换"))
        .unwrap_or_default();
    let mode_color = if app.plan_mode {
        Color::Magenta
    } else {
        Color::Green
    };
    // 权限值与切换提示拆两段：值用权限色（full 红 / relaxed 深绿 / recommended 深黄 /
    // strict 灰），提示段 ` Shift+Tab切换` 用 faint（与普通文字一致，不再被权限色带色），
    // 提示前留一个空格与权限值分开。
    let perm_mode = app.config.agent.permission_mode.as_str();
    let perm_value = perm_mode.to_ascii_uppercase();
    let perm_style = permission_style(perm_mode, faint, app.theme);
    // 用户若摘掉了 TogglePlan 绑定，就不挂空 hint（空段没有宽度却会白占一次
    // 降级循环，也让「无绑定不写假提示」的契约在内部不自洽）。
    let mode_cell = BarCell::new(mode_str, Style::default().fg(mode_color), 10);
    let mode_cell = if plan_key_hint.is_empty() {
        mode_cell
    } else {
        mode_cell.with_hint(plan_key_hint, faint)
    };
    vec![
        // 品牌（青色）+ 版本（faint）内嵌；丢弃优先级 6（低于项目 8，
        // 40 列极窄屏先丢品牌与版本，保住项目/模型/模式/权限/状态/键位）。
        BarCell::new(brand_text, Style::default().fg(Color::Cyan), 6).with_hint(brand_hint, faint),
        BarCell::new(
            app.model_name.clone(),
            Style::default().fg(Color::Yellow),
            9,
        ),
        // 模式值（mode_color）+ 内嵌 Ctrl+P切换 提示（faint）
        mode_cell,
        // 权限值（权限色）+ 内嵌 Shift+Tab切换 提示（faint）。
        // 状态段（就绪/推理中/等待审批等）已按用户要求移到最右侧，见 status_cell。
        BarCell::new(perm_value.to_string(), perm_style, 12)
            .with_hint(" Shift+Tab切换".to_string(), faint),
    ]
}

/// 状态段（用户口语里的「就续」=「就绪」）：固定在状态栏**最右侧**，
/// 优先级最高，窄屏时最后才让位——等待审批时这是最该被看见的信息。
fn status_cell(app: &App) -> BarCell {
    let (status_str, status_color) = match app.status {
        AppStatus::Idle => ("就绪", Color::Green),
        AppStatus::Generating => ("推理中...", Color::Yellow),
        AppStatus::ToolCalling => ("工具调用中...", Color::Yellow),
        AppStatus::AwaitingApproval => ("等待审批...", Color::LightRed),
        AppStatus::Error => ("错误", Color::Red),
        AppStatus::WaitingAsync => ("等待子代理返回结果...", Color::Yellow),
    };
    BarCell::new(status_str, Style::default().fg(status_color), 99)
}

/// 状态栏可丢的次要段（项目目录）
///
/// 项目是提问上下文，旧顶栏一直常驻显示；优先级高于装饰性字段，
/// 但低于「状态 / 权限 / 键位表入口」。git 分支已按用户要求从状态栏移除。
fn status_bar_optional(app: &App) -> Vec<BarCell> {
    let faint = Style::default().fg(Color::DarkGray);
    // 工作区文件夹名：取 `project_dir` 的末段（run_tui 已规范化为绝对路径），
    // 与系统提示/路径白名单同源。极少数取不到末段（如路径是盘符根）时回退到
    // 完整路径展示，而非显示一个点。
    let project_label = app
        .project_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| app.project_dir.to_string_lossy().into_owned());
    // 用户要求状态栏不显示 git 分支（`master` 等），只保留工作区文件夹名。
    let mut cells = vec![BarCell::new(project_label, faint, 8)];
    // 目标指示（🎯 + 截断的目标描述）：让「当前在为哪个目标工作」不用开弹窗
    // 也能看到；优先级 7（高于品牌 6、低于项目 8），窄屏先让位。
    // 详情与 criteria 达成态在 /tasks 弹窗底部与 /goal status。
    if let Some(goal) = &app.goal_condition {
        let label = clip_display_width(&goal.description, 24);
        cells.push(BarCell::new(format!("🎯 {label}"), faint, 7));
    }
    cells
}

/// 新版本提示（在右段键位提示之后、状态段之前）
///
/// 2026-11-17：打开期间自动装好（staging 完成）优先显示「已装·重启可应用」
/// （绿色）；仅「可用」提示（自动安装失败的回退态）保持旧样（青色）。
///
/// 2026-12-01：用户要求新版本安装提醒的显示优先级高于品牌，因此固定
/// 优先级为 14（见 `render_status_bar`）：窄屏先丢品牌，最后才丢这条提醒；
/// 只有最右侧状态段（99）比它更高。（键位入口已移入输入框占位提示，不再参与。）
fn status_bar_notice(app: &App) -> Option<(String, Color)> {
    if let Some(v) = app.update_installed.clone() {
        Some((format!("✓ v{v} 已装 · 重启可应用 "), Color::Green))
    } else {
        app.update_notice
            .clone()
            .map(|v| (format!("↑ 新版本 v{v} 可用 · 重启升级 "), Color::Cyan))
    }
}

/// 渲染状态栏（屏幕最后一行：运行态 + 权限 + 项目 + 更新提醒 + 最右侧状态段）
///
/// 合并前的两条固定信息条：顶栏（品牌/模型/模式/状态/项目/分支）占第一行，
/// 底栏（权限模式/切换键）占最后一行。两条都在报「现在是什么状态」，
/// 分居屏幕两端让用户来回扫两眼，窄屏还白吃一行对话区。现在合成一条状态栏，
/// 一次看完：左段运行态、中段项目、右段更新提醒，最右侧是状态段。
/// 键位表入口（`/hotkeys 键位`）已移入输入框占位提示，不再占底栏。
///
/// 宽度不足时按 [`BarCell::priority`] 从低到高逐格丢弃（版本 → 品牌 → 项目 →
/// 权限 → 更新提醒），状态段优先级最高、最后才让位；不折行——状态栏是固定
/// 高度的信息条，折行会把输入框顶出屏幕。
fn render_status_bar(f: &mut Frame, area: Rect, app: &App) {
    let faint = Style::default().fg(Color::DarkGray);

    // 瞬时反馈（如「已复制」「找到 N 处」）整行优先：它是对刚按下动作的回应，
    // 与固定信息抢位置只会让用户错过反馈。下次输入即被清除。
    if let Some(flash) = &app.status_flash {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" ✓ {flash}"),
                Style::default().fg(app.theme.ok),
            ))),
            area,
        );
        return;
    }

    // 聚焦卡片是临时模态：那组键位别处看不到（`/hotkeys` 也不列聚焦态），
    // 整行让给提示——与合并前的底栏行为逐字节一致。
    if app.input_mode == InputMode::Normal && app.focused_card.is_some() {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(focused_bar_text(app), faint))),
            area,
        );
        return;
    }

    // 状态栏是固定信息条，只做展示：次要字段（版本/权限/项目）统一用
    // DarkGray，比正文的 Gray/White 暗一档，不会抢对话区视线。此前先 DIM（部分
    // 终端渲得发虚）再改 Gray（用户反馈「太白、太凸现」），最终落到 DarkGray——
    // 既是项目里通行的次要色，也在浅色主题映射到 LIGHT_MUTED。
    //
    // 左段按阅读顺序排列（品牌→版本→模型→模式→权限→项目），
    // 状态段（就绪等）已按用户要求移到右段最末端。
    let mut left: Vec<BarCell> = status_bar_cells(app);
    left.extend(status_bar_optional(app));

    // 右段：新版本安装提醒优先级 14（高于品牌 6，窄屏时最后才让位给状态段）；
    // 键位表入口（`/hotkeys 键位`）已移到输入框占位提示，不再在这里占格。
    // 状态段固定在**最右端**且优先级 99：等待审批时这是最该被看见的信息。
    let mut hints: Vec<BarCell> = Vec::new();
    if let Some((text, color)) = status_bar_notice(app) {
        hints.push(BarCell::new(text, Style::default().fg(color), 14));
    }
    hints.push(status_cell(app));

    // 宽度求解：左段各格用 ` │ ` 连接（3 列），右段各格用两个空格。
    // 带内嵌 hint 的格（品牌/模式/权限）hint 段紧跟主格、不加分隔符，
    // 宽度按 `BarCell::width()` 计算（主 + hint 合计）。
    const SEP_W: usize = 3;
    let left_width = |cells: &[BarCell]| -> usize {
        let text: usize = cells.iter().map(|c| c.width()).sum();
        let seps = SEP_W * cells.len().saturating_sub(1);
        text + seps
    };
    let right_width = |cells: &[BarCell]| -> usize {
        let text: usize = cells.iter().map(|c| c.width()).sum();
        let gaps = 2 * cells.len().saturating_sub(1);
        text + gaps
    };

    // 宽度不足时的丢弃策略（两阶段）：
    // 1. 先丢 hint 段（保留主值）：从最低优先级的格开始，strip hint 直到放下；
    // 2. 仍放不下再整格丢弃：从最低优先级开始，丢整格直到放下。
    let budget = area.width as usize;
    let fits = |l: &[BarCell], r: &[BarCell]| -> bool {
        let gap = if !l.is_empty() && !r.is_empty() { 1 } else { 0 };
        left_width(l) + gap + right_width(r) < budget
    };
    // 阶段一：丢 hint 段（从最低优先级开始）
    while !fits(&left, &hints) {
        // 找左段中最低优先级且有 hint 的格下标
        let left_idx: Option<usize> = left
            .iter()
            .enumerate()
            .filter(|(_, c)| c.hint.is_some())
            .min_by_key(|(_, c)| c.priority)
            .map(|(i, _)| i);
        if let Some(i) = left_idx {
            left[i].strip_hint();
            continue;
        }
        // 左段没有可 strip 的 hint，看右段
        let right_idx: Option<usize> = hints
            .iter()
            .enumerate()
            .filter(|(_, c)| c.hint.is_some())
            .min_by_key(|(_, c)| c.priority)
            .map(|(i, _)| i);
        if let Some(i) = right_idx {
            hints[i].strip_hint();
            continue;
        }
        break; // 没有 hint 可丢了，进入阶段二
    }
    // 阶段二：整格丢弃
    while !fits(&left, &hints) {
        let left_min = left.iter().map(|c| c.priority).min();
        let right_min = hints.iter().map(|c| c.priority).min();
        match (left_min, right_min) {
            (Some(lp), Some(rp)) if lp < rp => {
                remove_lowest(&mut left);
            }
            (Some(_), Some(_)) => {
                remove_lowest(&mut hints);
            }
            (Some(_), None) => {
                remove_lowest(&mut left);
            }
            (None, Some(_)) => {
                remove_lowest(&mut hints);
            }
            (None, None) => break,
        }
    }

    let mut line: Vec<Span<'static>> = Vec::new();
    for c in &left {
        if !line.is_empty() {
            line.push(Span::styled(" │ ", faint));
        }
        line.push(Span::styled(c.text.clone(), c.style));
        if let Some((hint_text, hint_style)) = &c.hint {
            line.push(Span::styled(hint_text.clone(), *hint_style));
        }
    }
    let used = left_width(&left) + right_width(&hints);
    let gap = if left.is_empty() || hints.is_empty() {
        0
    } else {
        1
    };
    let pad = budget.saturating_sub(used + gap);
    if pad > 0 {
        line.push(Span::raw(" ".repeat(pad)));
    }
    for (i, c) in hints.iter().enumerate() {
        if i > 0 {
            line.push(Span::raw("  "));
        }
        line.push(Span::styled(c.text.clone(), c.style));
    }

    // 不再整条 DIM：DIM 在部分终端把文字渲得发虚，正常强度更清晰。
    f.render_widget(Paragraph::new(Line::from(line)), area);
}

/// 丢掉一格最低优先级的单元格（同优先级丢最后一个，即更靠右/更次要的那个）
fn remove_lowest(cells: &mut Vec<BarCell>) {
    if let Some((idx, _)) = cells
        .iter()
        .enumerate()
        .min_by_key(|(i, c)| (c.priority, usize::MAX - *i))
    {
        cells.remove(idx);
    }
}
/// 可见窗口的物理行区间 `[start, end)`（纯函数，便于单测长历史偏移）
///
/// `offset` 越界时夹到文档末尾，`viewport` 为 0 时返回空区间。
fn visible_rows(total: usize, viewport: usize, offset: usize) -> std::ops::Range<usize> {
    let start = offset.min(total);
    let end = start.saturating_add(viewport).min(total);
    start..end
}

/// 渲染对话区域
///
/// 行内容来自 `App.chat_cache`（`App::sync_chat_cache` 在 draw 前按签名
/// 刷新，内容变化才重建，§9.2 #5 增量渲染）；本函数只负责滚动计算与
/// `Paragraph` 绘制。debug 构建下核对缓存签名与当前状态一致，防止将来
/// 出现「忘了 sync 就渲染」的调用方画出陈旧内容。
///
/// 只把**可见窗口**交给 ratatui：`Paragraph::scroll` 的偏移参数是 `u16`，
/// 长会话超过 65535 物理行后会被截断（上滚只能看到一段、更早内容错位/
/// 消失）。窗口切片后偏移恒为 0，行数不再有上限；同时每帧只构造可见行，
/// 长历史的渲染成本从 O(全文) 降到 O(视口)。
///
/// 缓存命中路径的渲染零字符串拷贝（自管行类型 `rows.rs`，`Cow::Borrowed`
/// 借用缓存里的 `Rc<str>`）——每帧只剩每行一个 `Vec<Span>` 骨架分配
///（§9.14 边界 3 的自管行类型已落地）。
fn render_chat_area(f: &mut Frame, area: Rect, app: &App) -> Option<Rect> {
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

    // 计算滚动：跟随态直接钉住底部（内容变长也不会把用户甩回顶部）；
    // 手动态用用户偏移并夹在 `max_scroll` 内。
    // 对话区不再画上边框（用户反馈顶行提示已移除，那条横线只剩视觉噪音）。
    // 最底 1 行预留给「回到底部」提示条，可见内容行 = 区域高 − 1。
    let visible_height = area.height.saturating_sub(1) as usize;
    let max_scroll = total_lines.saturating_sub(visible_height);
    let effective_scroll = if app.follow_bottom {
        max_scroll
    } else {
        app.scroll_offset.min(max_scroll)
    };

    // 可见窗口：只取视口覆盖的物理行（偏移不再交给 Paragraph::scroll，
    // 见函数头注释——u16 截断与 O(全文) 渲染都在这里收口）。
    let window = visible_rows(total_lines, visible_height, effective_scroll);
    let rows = &doc.rows[window.clone()];

    // 行内容已预折（chat_doc → wrap，§9.2 #5）且为自管行类型（rows.rs，
    // §9.14 边界 3）：`borrow_rows` 以 Cow::Borrowed 借用缓存里的 Rc<str>——
    // 字符串零拷贝，每帧只剩每行一个 Vec<Span> 骨架分配。
    // 文本选区激活时改用 `highlighted_lines_at`（选中段加背景，选区瞬态；
    // `window.start` 把窗口下标换算回整份文档的绝对行号）。
    let mut lines = match &app.selection {
        Some(sel) => selection::highlighted_lines_at(rows, sel, window.start),
        None => super::rows::borrow_rows(rows),
    };
    // 全文搜索高亮：命中行加背景，当前命中更强（Pi transcript search 同款）
    if !app.search_matches.is_empty() {
        let current = app.search_matches.get(app.search_current).copied();
        for (i, line) in lines.iter_mut().enumerate() {
            let abs = window.start + i;
            if app.search_matches.contains(&abs) {
                let bg = if Some(abs) == current {
                    app.theme.search_current
                } else {
                    app.theme.search_other
                };
                line.style = line.style.bg(bg);
            }
        }
    }
    let paragraph = Paragraph::new(lines);

    f.render_widget(paragraph, area);

    // 上滚时在首行固定显示「视口顶部刚越过的那条用户输入」（Claude Code 同款）：
    // 继续上滚越过更早的指令时自动切换；下滚 / 回到底部即消失。
    if let Some(text) = sticky_prompt_text(app, effective_scroll) {
        let header = Rect {
            x: area.x.saturating_add(1),
            y: area.y,
            width: area.width.saturating_sub(3).max(1),
            height: 1,
        };
        if header.y < area.y.saturating_add(area.height) && header.width > 4 {
            let budget = (header.width as usize).saturating_sub(4);
            let mut label = String::new();
            let mut used = 0usize;
            for ch in text.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + w > budget {
                    break;
                }
                used += w;
                label.push(ch);
            }
            let line = Line::from(vec![Span::styled(
                format!("↱ {label}"),
                Style::default().fg(Color::White),
            )]);
            f.render_widget(
                Paragraph::new(line).style(Style::default().bg(Color::DarkGray)),
                header,
            );
        }
    }

    // 空态欢迎页：对话区没有任何物理行（启动 / `/clear` 之后）才画。
    // 生成中、有流式输出或思考时 total_lines 必然非 0，天然不会盖住内容。
    if total_lines == 0
        && !app.is_generating
        && app.current_output.is_empty()
        && app.current_thinking.is_empty()
    {
        render_welcome_splash(f, area, app);
    }

    // 滚动条 + 「回到底部」提示（借鉴 Pi ScrollView：auto 滚动条 + Jump to latest）
    // 只在内容溢出视口时画；提示只在脱离跟随（用户在翻历史）时出现，
    // 不遮挡「正在跟随最新输出」的常规视野。
    // 返回值 = 本帧提示条矩形（没画时 None）：鼠标点击命中与渲染同一来源。
    let mut jump_hint = None;
    if total_lines > visible_height {
        let inner = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
        };
        if inner.height > 0 && inner.width > 1 {
            let bar_area = Rect {
                x: inner.x + inner.width - 1,
                y: inner.y,
                width: 1,
                height: inner.height,
            };
            let mut state = ScrollbarState::new(total_lines)
                .position(effective_scroll)
                .viewport_content_length(visible_height);
            f.render_stateful_widget(
                // 细滑块：不画整条轨道（track_symbol(None)），滑块用半宽块
                // `▐` 贴右缘——视觉上只有原文滚动条的一半宽，不再用一条
                // 贯穿整个对话区的亮色竖条抢视线。拖拽/命中口径不变。
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None)
                    .track_symbol(None)
                    .thumb_symbol("▐")
                    .thumb_style(Style::default().fg(Color::Gray)),
                bar_area,
                &mut state,
            );
        }
        if !app.follow_bottom {
            let jump_key = primary_label(app, keymap::TuiAction::ScrollToBottom)
                .unwrap_or_else(|| "End".to_string());
            let label = format!(" ↓ {jump_key}:最新 ");
            let w = (label.width() as u16).min(inner.width);
            if w > 0 && inner.height > 0 {
                let hint_area = Rect {
                    x: inner.x + inner.width.saturating_sub(w),
                    y: inner.y + inner.height.saturating_sub(1),
                    width: w,
                    height: 1,
                };
                f.render_widget(
                    Paragraph::new(label)
                        .style(Style::default().fg(Color::White).bg(Color::DarkGray)),
                    hint_area,
                );
                jump_hint = Some(hint_area);
            }
        }
    }
    jump_hint
}

/// 空态欢迎页：像素机器人（左）+ 三行提示（右）并排。
///
/// **与 REPL 刻意不同的布局**：REPL 是等宽文本流，徽标与文案拼进同一行即可；
/// TUI 的 `Paragraph` 按每行显示宽度逐行居中，三行文案宽度不同会把拼在同一行
/// 的徽标 span 逐行偏移不同量、撕成散块（实测截图）。因此 TUI 用两个独立 Rect：
/// 徽标画在固定 `WIDTH` 列的左框（每行恰好 WIDTH 列，左对齐不失真），文案画在
/// 右侧另一框（左对齐，三行起始 x 相同），两框之间留 `GAP` 列。整块作为一个
/// 居中单元定位，图标与文字的相对位置永远固定。
///
/// 右侧文案：名称/版本（青、粗）、主标语（琥珀 warn）、副标语（暗 muted），
/// LOGO 动画播完后逐行显现（品牌 → 主标语 → 副标语），占第 1/3/5 行、
/// 行间各空一行，对准机器人脸部。整体 8 行 + 1 空行 + 1 引导行。
///
/// 只在对话区零物理行时由 [`render_chat_area`] 调用。纯展示、不改 `App`；
/// 终端放不下时退化成纯文字，绝不挤压布局。
fn render_welcome_splash(f: &mut Frame, area: Rect, app: &App) {
    // 对话区已无边框：内容直接用整个区域
    let inner = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    };
    if inner.width < 24 || inner.height < 4 {
        return;
    }

    let accent = if app.theme == theme::Theme::light() {
        theme::LIGHT_CYAN
    } else {
        Color::Cyan
    };

    let tagline_sub = if inner.width >= 48 {
        crate::pixel_logo::TAGLINE_SUB
    } else {
        crate::pixel_logo::TAGLINE_MIN
    };
    // 右侧三行文案（各自独立，稍后放进自己的 Rect）。
    let brand = Line::from(vec![
        Span::styled(
            "SinoCode",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  v{}", env!("CARGO_PKG_VERSION")),
            Style::default().fg(app.theme.muted),
        ),
    ]);
    let main_line = Line::from(Span::styled(
        crate::pixel_logo::TAGLINE_MAIN,
        Style::default().fg(app.theme.warn),
    ));
    let sub_line = Line::from(Span::styled(
        tagline_sub,
        Style::default().fg(app.theme.muted),
    ));
    let hint = Line::from(Span::styled(
        "输入消息开始，或 /help 看帮助",
        Style::default().fg(app.theme.muted),
    ));

    // 高度够、宽度能容下「图标 + 间隔 + 最长文案」才画并排徽标；
    // 否则退化为无图标的纯文字（保留引导行），小终端优先保证可用。
    let text_w = [&brand, &main_line, &sub_line]
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.width()).sum::<usize>())
        .max()
        .unwrap_or(0);
    let banner_rows = crate::pixel_logo::BANNER_ROWS as u16;
    let gap = crate::pixel_logo::GAP as u16;
    let banner_w = crate::pixel_logo::WIDTH as u16 + gap + text_w as u16;
    let total_h = banner_rows + 2; // 8 行徽标 + 1 空行 + 1 引导行

    if inner.height >= total_h && inner.width >= banner_w {
        // 整块（图标+文案）作为居中单元的水平起点。
        let block_x = inner.x + inner.width.saturating_sub(banner_w) / 2;
        let block_y = inner.y + inner.height.saturating_sub(total_h) / 2;

        // 左框：徽标。每行恰好 WIDTH 列，左对齐——绝不逐行居中，否则图标错位。
        // 启动动画进行中按当前帧渲染（马赛克→跳→眨眼），空闲 15 秒时播「左右
        // 转眼」，其余时刻是静态徽标。
        let light = app.theme == theme::Theme::light();
        let logo_lines = match (app.splash.frame(), app.splash.look_frame()) {
            (Some(frame), _) => crate::pixel_logo::tui_animation_frame(frame, light),
            (None, Some(step)) => crate::pixel_logo::tui_look_frame(step, light),
            (None, None) => crate::pixel_logo::tui_lines(light),
        };
        f.render_widget(
            Paragraph::new(logo_lines).alignment(Alignment::Left),
            Rect {
                x: block_x,
                y: block_y,
                width: crate::pixel_logo::WIDTH as u16,
                height: banner_rows,
            },
        );

        // 右框：文案。用户要求「LOGO 动画播完后文字再逐行出现，且每行之间
        // 空一行」。三行 + 两个空行共 5 行，垂直居中到徽标 8 行内（第 1/3/5 行，
        // 对准机器人脸部）；左对齐保证三行起始 x 相同。用空行补齐到
        // BANNER_ROWS，避免 Paragraph 自行居中。
        let top = crate::pixel_logo::BANNER_ROWS.saturating_sub(5) / 2;
        let mut right_lines: Vec<Line<'static>> = (0..crate::pixel_logo::BANNER_ROWS)
            .map(|_| Line::from(""))
            .collect();
        let reveal = app.splash.text_reveal();
        if reveal >= 1 {
            right_lines[top] = brand;
        }
        if reveal >= 2 {
            right_lines[top + 2] = main_line;
        }
        if reveal >= 3 {
            right_lines[top + 4] = sub_line;
        }
        f.render_widget(
            Paragraph::new(right_lines).alignment(Alignment::Left),
            Rect {
                x: block_x + crate::pixel_logo::WIDTH as u16 + gap,
                y: block_y,
                width: text_w as u16 + 1,
                height: banner_rows,
            },
        );

        // 引导行整行居中，跨整个对话区。
        f.render_widget(
            Paragraph::new(hint).alignment(Alignment::Center),
            Rect {
                x: inner.x,
                y: block_y + banner_rows + 1,
                width: inner.width,
                height: 1,
            },
        );
    } else {
        // 放不下并排布局：退化为无图标的居中纯文字。
        let fallback = vec![brand, main_line, sub_line, Line::from(""), hint];
        let fallback_h = (fallback.len() as u16).min(inner.height);
        let top = inner.y + inner.height.saturating_sub(fallback_h) / 2;
        f.render_widget(
            Paragraph::new(fallback).alignment(Alignment::Center),
            Rect {
                x: inner.x,
                y: top,
                width: inner.width,
                height: fallback_h,
            },
        );
    }
}

// ── 审批条内容（布局与渲染共用同一份：先定行数再定高度）──

/// 参数显示的折行上限：长命令（如内联 py 脚本）逐行展示到这个数为止
const APPROVAL_ARGS_MAX_LINES: usize = 5;
/// 原因 / 可放行路径行的折行上限
const APPROVAL_FIELD_MAX_LINES: usize = 2;
/// 审批条总高度上限（含边框）：极端长输入不允许吃满整屏
const APPROVAL_BAR_MAX_HEIGHT: u16 = 16;

/// 审批条的全部内容行（`ui()` 据此定高，`render_approval_bar` 据此绘制）
///
/// 单一事实来源：行在本函数里就按内容区宽度**手工折好**，渲染不再交给
/// `Paragraph` 自折——布局数出的行数与实际画出的行数永远一致，长参数
/// 无论折多少行，最后的按键提示行都不会被裁掉。
///
/// 键位提示永远排在最后一行：审批条的使命就是让用户看到能按什么。
pub(super) fn approval_bar_content(app: &App, area_width: u16) -> Vec<Line<'static>> {
    let Some(pending) = app.pending_approval.as_ref() else {
        return Vec::new();
    };
    // 内容区宽度 = 区块宽度 − 左右边框；极窄终端下保底 8 列，折行行数才有界
    let inner_width = area_width.saturating_sub(2).max(8) as usize;
    let mut lines = Vec::new();

    // 工具行：单行截断（工具名都是短 ASCII）
    lines.push(Line::from(vec![
        Span::styled("工具: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            clip_chars(&pending.tool, 60),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    // 参数行：命令类工具显示 command 原文（多行保留、可读），其余显示原始 JSON
    let args_text = pending_args_display(&pending.tool, &pending.args);
    push_field_lines(
        &mut lines,
        "参数: ",
        &args_text,
        inner_width,
        APPROVAL_ARGS_MAX_LINES,
        Style::default().fg(Color::White),
    );
    // 原因行（原因来自执行器本身，不另立一套判定）
    push_field_lines(
        &mut lines,
        "原因: ",
        &pending.reason,
        inner_width,
        APPROVAL_FIELD_MAX_LINES,
        Style::default().fg(Color::Yellow),
    );
    // 有可放行路径时才多一行：用户要看得见「这次授权到底放开哪个文件」
    if let Some(target) = pending.path_target.as_ref() {
        push_field_lines(
            &mut lines,
            "可放行路径: ",
            target,
            inner_width,
            APPROVAL_FIELD_MAX_LINES,
            Style::default().fg(Color::Cyan),
        );
    }
    // `[c]` 的授权范围单独成行（与「可放行路径」同理）：亮键必须亮出这次
    // 到底放开哪条命令——`Tool(command)` 规则原文，其它命令照常审批
    if let Some(command) = pending.command_target.as_ref() {
        push_field_lines(
            &mut lines,
            "命令级授权: ",
            &format!("{}({})", pending.tool, command),
            inner_width,
            APPROVAL_FIELD_MAX_LINES,
            Style::default().fg(Color::Cyan),
        );
    }
    // 四个放行档位只显示**真的能解开这次拒绝**的键，可用性全部来自执行器
    // （见 `AppEvent::ApprovalRequired` 的 `can_grant` / `can_persist_allow` /
    // `path_target`）。被安全门拦下的调用只留「拒绝」，用户不会按到一个
    // 按了不生效的键。
    lines.extend(approval_keys_lines(pending, inner_width));
    lines
}

/// 渲染审批条：画边框 + 画共享内容构造给出的行（行宽已折好，不再自折）
fn render_approval_bar(f: &mut Frame, area: Rect, app: &App) {
    let content = approval_bar_content(app, area.width);
    if content.is_empty() {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 需要你的确认 ")
        .style(Style::default().fg(Color::LightRed));
    let inner = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(content), inner);
}

/// 按字符数截断并带省略号（工具名等短文本用；长文本走 `push_field_lines` 折行）
fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!(
            "{}…",
            text.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

/// 审批条参数行显示文本：命令类工具解析参数 JSON、直接显示 `command` 原文
///
/// 此前显示的是原始 JSON 串（`{"command":"python -c \"...\""}`），py 代码
/// 里全是转义引号，用户根本读不出要执行什么。解析失败或非命令工具时
/// 回退原始 JSON 串（与旧行为一致）。
fn pending_args_display(tool: &str, raw_args: &str) -> String {
    const COMMAND_TOOLS: [&str; 3] = ["run_command", "bash", "shell"];
    if COMMAND_TOOLS.contains(&tool) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw_args) {
            if let Some(command) = v.get("command").and_then(|c| c.as_str()) {
                return command.to_string();
            }
        }
    }
    raw_args.to_string()
}

/// 按显示宽度把一段文本折成若干行（CJK 按 2 列计；`\n` 显式换行保留）
fn wrap_by_width(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_width = 0usize;
        for ch in paragraph.chars() {
            let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if current_width + ch_width > width && !current.is_empty() {
                out.push(std::mem::take(&mut current));
                current_width = 0;
            }
            current.push(ch);
            current_width += ch_width;
        }
        out.push(current);
    }
    out
}

/// 一个字段的多行渲染：首行带标签，续行按标签宽度对齐；超出 `max_lines`
/// 行时截断，末尾补一行截断标记（用户知道下面还有内容被藏了）
fn push_field_lines(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    text: &str,
    inner_width: usize,
    max_lines: usize,
    style: Style,
) {
    let label_width = unicode_width::UnicodeWidthStr::width(label);
    let text_width = inner_width.saturating_sub(label_width).max(1);
    let wrapped = wrap_by_width(text, text_width);
    let truncated = wrapped.len() > max_lines;
    let shown = wrapped.len().min(max_lines);
    for (i, row) in wrapped.iter().enumerate().take(shown) {
        let prefix = if i == 0 {
            label.to_string()
        } else {
            " ".repeat(label_width)
        };
        lines.push(Line::from(vec![
            Span::styled(prefix, Style::default().fg(Color::DarkGray)),
            Span::styled(row.clone(), style),
        ]));
    }
    if truncated {
        let remaining = wrapped.len() - shown;
        lines.push(Line::from(vec![
            Span::styled(
                " ".repeat(label_width),
                Style::default().fg(Color::DarkGray),
            ),
            Span::styled(
                format!("…（剩余 {remaining} 行已截断）"),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
    }
}

/// 按键提示行（可能折成多行）：带样式的分段按宽度贪心折行
///
/// 80 列下四键全开是 77 列（单行）；更窄的终端折成两行也必须计入高度，
/// 否则「拒绝」那半截会被裁掉——Esc 恒可用就成了没人看得见的承诺。
fn approval_keys_lines(pending: &PendingApproval, inner_width: usize) -> Vec<Line<'static>> {
    let green = Style::default().fg(Color::Green);
    let red = Style::default().fg(Color::Red);
    let mut segments: Vec<(String, Style)> = Vec::new();
    if pending.can_grant {
        segments.push(("[y] ".to_string(), green));
        segments.push(("本次允许  ".to_string(), green));
        segments.push(("[a] ".to_string(), green));
        segments.push(("本会话都允许  ".to_string(), green));
    }
    if pending.can_persist_allow {
        // `[c]` specifier 级（§9.28）：键行只放短标签——授权范围（完整规则文本）
        // 单独成行（见 `approval_bar_content` 的「命令级授权」），长文本进键行
        // 会把后面的键挤下屏
        if pending.command_target.is_some() {
            segments.push(("[c] ".to_string(), green));
            segments.push(("仅这条命令  ".to_string(), green));
        }
        segments.push(("[s] ".to_string(), green));
        segments.push(("始终允许  ".to_string(), green));
    }
    if pending.path_target.is_some() {
        segments.push(("[p] ".to_string(), green));
        segments.push(("允许该路径  ".to_string(), green));
    }
    segments.push(("[n]/Esc ".to_string(), red));
    segments.push(("拒绝".to_string(), red));

    // 贪心折行（段为原子单位，§9.28）：段放不进本行剩余宽度就整段换行——
    // 键元（`[n]/Esc` 这类）不许在词元中间被拆到两行，否则窄终端下用户看到
    // 的是「[n」「]/Esc」两个残片，哪个都按不动；单段本身超行宽（极窄终端）
    // 才允许段内断开。
    let mut rows: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    let mut row_width = 0usize;
    for (text, style) in segments {
        let seg_width: usize = text
            .chars()
            .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
            .sum();
        if row_width > 0 && row_width + seg_width > inner_width {
            rows.push(Vec::new());
            row_width = 0;
        }
        for ch in text.chars() {
            let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if row_width + ch_width > inner_width {
                rows.push(Vec::new());
                row_width = 0;
            }
            match rows.last_mut() {
                Some(last) => match last.last_mut() {
                    // 同样式相邻段合并，避免每字符一个 Span
                    Some((last_text, last_style)) if *last_style == style => last_text.push(ch),
                    _ => last.push((ch.to_string(), style)),
                },
                None => break,
            }
            row_width += ch_width;
        }
    }
    rows.into_iter()
        .map(|row| {
            Line::from(
                row.into_iter()
                    .map(|(text, style)| Span::styled(text, style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// 渲染输入框
/// 输入框高度上限（含边框）：再多就走内部视口滚动
const INPUT_MAX_HEIGHT: u16 = 8;

/// 编辑态空输入时的框内占位提示（有内容即消失）
///
/// 键位表入口（`/hotkeys 键位`）跟在 `/help 看帮助` 之后、空一格，
/// 不再占用状态栏最右段。
const INPUT_PLACEHOLDER: &str = "输入消息，/help 看帮助 /hotkeys 键位";

/// 输入内容的逻辑行（按 `\n` 切分；空输入是一行空串）
///
/// 折叠的粘贴（§9.23）在缓冲里是私用区标记，这里走显示投影换成
/// `[粘贴 N 行]` 并单独着色——占位符一眼可辨，且不泄漏标记字节。
/// 输入选区（`App::input_selection_range`）在投影后的文本上按原文下标
/// 着背景：占位符整体按标记起点归属，与复制/剪切取到的区间一致。
fn input_logical_rows(app: &App) -> Vec<rows::CachedRow> {
    // 投影缓存：流式期间 `input` 完全不变，但每帧 `input_height` 与
    // `render_input_box` 各调一次、主循环还持续重画——命中时直接复用缓存行，
    // 跳过每键全量折叠投影与选区着色（方案 3）。
    let selection = app.input_selection_range().map(|r| (r.start, r.end));
    {
        let memo = app.input_rows_memo.borrow();
        if let Some(c) = memo.as_ref() {
            if c.input == app.input
                && c.mode == app.input_mode
                && c.theme == app.theme
                && c.selection == selection
            {
                return c.rows.clone();
            }
        }
    }

    let style = match app.input_mode {
        InputMode::Normal => Style::default().fg(app.theme.muted),
        InputMode::Editing => Style::default().fg(app.theme.text),
    };
    let label_style = Style::default().fg(Color::Cyan).add_modifier(Modifier::DIM);
    let selection_owned = selection.map(|(s, e)| s..e);

    let mut out = Vec::new();
    let mut line_base = 0usize;
    for line in app.input.split('\n') {
        out.push(input_row(
            app,
            line,
            line_base,
            style,
            label_style,
            selection_owned.as_ref(),
        ));
        line_base += line.len() + 1;
    }

    {
        let mut memo = app.input_rows_memo.borrow_mut();
        *memo = Some(super::InputRowsMemo {
            input: app.input.clone(),
            mode: app.input_mode,
            theme: app.theme,
            selection,
            rows: out.clone(),
        });
    }
    out
}

/// 一条逻辑行的显示行（投影 + 占位符/选区着色）
fn input_row(
    app: &App,
    line: &str,
    line_base: usize,
    style: Style,
    label_style: Style,
    selection: Option<&std::ops::Range<usize>>,
) -> rows::CachedRow {
    if selection.is_none() && !line.contains('\u{E000}') {
        // 快路径：无选区、无折叠标记 → 单 span，不逐字符重排
        let proj = app.pasted.project(line);
        return rows::CachedRow::styled(style, proj.text);
    }
    let proj = app.pasted.project(line);
    if proj.text.is_empty() {
        return rows::CachedRow::empty();
    }
    let mut spans: Vec<(Style, String)> = Vec::new();
    for (display_pos, ch) in proj.text.char_indices() {
        let raw = line_base + proj.map[display_pos];
        // 占位符内部一律按标记起点着色（map 已把内部下标映射回起点）
        let in_mark = proj
            .marks
            .iter()
            .any(|&(from, to)| display_pos >= from && display_pos < to);
        let mut cell_style = if in_mark { label_style } else { style };
        if let Some(sel) = selection {
            if raw >= sel.start && raw < sel.end {
                // 前景一并覆盖：输入框里的占位符/标记色可能与选区底色同色，
                // 只换背景会让选中的那几个字消失（与聊天区选区同一口径）。
                cell_style = cell_style
                    .fg(selection::SELECTION_FG)
                    .bg(selection::SELECTION_BG);
            }
        }
        match spans.last_mut() {
            Some((last, text)) if *last == cell_style => text.push(ch),
            _ => spans.push((cell_style, ch.to_string())),
        }
    }
    rows::CachedRow::of(spans)
}

/// 输入框当前是否处于本地命令（`!` / `!!`）输入态。
///
/// 与 `local_command::parse_local_command` 的区别：这里只做**视觉反馈**，
/// 单独输入 `!` / `!!` 也算 CLI 输入态（用户还在敲命令）；是否真正执行仍由
/// 解析器决定。`!!` 必须先于 `!` 判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellInputKind {
    /// `!cmd`：本机执行，结果进入模型上下文
    ModelContext,
    /// `!!cmd`：本机执行，结果仅本端可见
    LocalOnly,
}

impl ShellInputKind {
    fn from_input(input: &str) -> Option<Self> {
        let trimmed = input.trim_start();
        if trimmed.starts_with("!!") {
            Some(Self::LocalOnly)
        } else if trimmed.starts_with('!') {
            Some(Self::ModelContext)
        } else {
            None
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::ModelContext => "CLI 命令",
            Self::LocalOnly => "CLI 命令 · 仅本端可见",
        }
    }

    fn footer(self) -> &'static str {
        match self {
            Self::ModelContext => "结果进入模型上下文",
            Self::LocalOnly => "结果不进入模型上下文（!!）",
        }
    }

    /// 上边框提示文案：把「命令类型」与「结果去向」合并成一条。
    ///
    /// 用户反馈：提示文字全放输入框上边线，下边线不要留任何提示。
    fn top_hint(self) -> String {
        format!("{} · {}", self.title(), self.footer())
    }

    fn color(self, theme: Theme) -> Color {
        match self {
            Self::ModelContext => theme.ok,
            Self::LocalOnly => theme.warn,
        }
    }
}

/// 输入引导符占用的列数：最左列固定的 `>` / `❯`（1 列）+ 一个半角空格（1 列）。
///
/// 2026-11-16 用户反馈：第一输入位置要跟最左侧的「>」保持一个半角空格的距离。
/// 内容区从 `area.x + INPUT_LEAD` 起，引导符画在 `area.x`，中间空出
/// `area.x + 1`。本地命令态只换字形/颜色，列宽不变。
const INPUT_LEAD: u16 = 2;
/// 输入内容右侧内边距（与历史左右各 1 列的观感一致）
const INPUT_RIGHT_PAD: u16 = 1;

/// 输入框内容区宽度（与渲染共用同一口径）
fn input_inner_width(area: Rect) -> usize {
    (area.width.saturating_sub(INPUT_LEAD + INPUT_RIGHT_PAD) as usize).max(1)
}

/// 输入框需要的总高度（内容物理行数 + 2 边框，下限 3，上限 [`INPUT_MAX_HEIGHT`]）
pub(super) fn input_height(app: &App, area_width: u16) -> u16 {
    let width = (area_width.saturating_sub(INPUT_LEAD + INPUT_RIGHT_PAD) as usize).max(1);
    let (physical, _) = wrap::wrap_rows(&input_logical_rows(app), width);
    (physical.len() as u16 + 2).clamp(3, INPUT_MAX_HEIGHT)
}

/// 底部「子代理工作」面板高度：一行一个正在工作的子代理，无子代理时为 0。
///
/// 0 行时布局与历史版本逐行一致（用户要求「没有工作时恢复原状」）。
/// 上限取「对话区至少留 5 行、且给审批条/输入框/状态栏让位」后的剩余空间：
/// 子代理并发默认 4、推理档位可到 12，不允许把对话区挤没；超出部分由
/// [`render_subagent_panel`] 折成最后一行「另 N 个」。
pub(super) fn subagent_panel_height(app: &App, area_height: u16, approval: u16, input: u16) -> u16 {
    let rows = app.subagents.len();
    if rows == 0 {
        return 0;
    }
    let fixed = 5u16
        .saturating_add(approval)
        .saturating_add(input)
        .saturating_add(1);
    let avail = area_height.saturating_sub(fixed);
    (rows as u16).min(avail)
}

/// 底部「子代理工作」面板：一行一个正在工作的子代理。
///
/// 形态：` ⠹ explore-2 · read_file src/a.rs · 2/6 · 12s`
/// - 首列 spinner 帧随 `animation_frame`（80ms 一帧）推进：等推理期间也在动；
/// - `action` 由 core 的 `SubagentStep` 每轮工具调用更新（启动时为「启动」）；
/// - `completed/total` 是本批进度，`total <= 1`（单任务路径）时省略；
/// - 末列是该子代理自己的已耗时，随每帧重绘跳动。
///
/// 只读 `app.subagents`，不改任何状态；行数超出区域时末行显示「另 N 个」。
fn render_subagent_panel(f: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || app.subagents.is_empty() {
        return;
    }
    let t = app.theme;
    let frame = SPINNER_FRAMES[(app.animation_frame % SPINNER_FRAMES.len() as u64) as usize];
    let max_rows = area.height as usize;
    let shown = if app.subagents.len() > max_rows {
        max_rows.saturating_sub(1)
    } else {
        app.subagents.len()
    };
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(max_rows);
    for row in app.subagents.iter().take(shown) {
        // 前缀（spinner + 名字）着色，正文压暗：名字是「谁」，其余是细节。
        let head = format!(" {frame} {}", row.name);
        let head_w = UnicodeWidthStr::width(head.as_str());
        let mut tail = format!(" · {}", row.action);
        if row.total > 1 {
            tail.push_str(&format!(" · {}/{}", row.completed, row.total));
        }
        tail.push_str(&format!(
            " · {}",
            super::chat_doc::format_elapsed(row.started.elapsed())
        ));
        let tail_w = area.width.saturating_sub(head_w as u16);
        let mut spans = vec![Span::styled(head, Style::default().fg(t.code))];
        // 极窄终端：名字本身就占满一行时不再拼尾段，避免多出 1 列（省略号）。
        if tail_w > 0 {
            spans.push(Span::styled(
                clip_display_width(&tail, tail_w),
                Style::default().fg(t.muted),
            ));
        }
        lines.push(Line::from(spans));
    }
    if app.subagents.len() > shown {
        let more = app.subagents.len() - shown;
        lines.push(Line::from(Span::styled(
            format!(" … 另 {more} 个子代理工作中"),
            Style::default().fg(t.muted),
        )));
    }
    f.render_widget(Paragraph::new(lines), area);
}

/// 光标在输入内容里的物理行号与列
///
/// 列 = 「行首到光标」前缀折行后**最后一段**的显示宽度（CJK 占 2 列，
/// §9.13 同源）。多行下光标物理行 = 所在逻辑行的物理起始（折行映射）+
/// 行内前缀折行数——「行首到光标」的前缀单独走同一条折行管线：贪婪折行
/// 的断点只取决于已扫描内容，前缀的折行与整行折行在前缀范围内一致。
fn input_cursor_phys(app: &App, width: usize, mapping: &[usize]) -> (usize, usize) {
    let cursor = app.cursor_position.min(app.input.len());
    let head = &app.input[..cursor];
    let logical_row = head.matches('\n').count();
    let line_start = head.rfind('\n').map(|i| i + 1).unwrap_or(0);
    // 前缀同样过显示投影：光标紧贴占位符之后时，列宽按 label 算而不是标记字节
    let proj = app.pasted.project(&app.input[line_start..cursor]);
    let prefix = rows::CachedRow::styled(Style::default(), proj.text);
    let prefix_rows = wrap::wrap_row(&prefix, width);
    let col: usize = prefix_rows
        .last()
        .unwrap()
        .spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.text.as_ref()))
        .sum();
    (mapping[logical_row] + prefix_rows.len() - 1, col)
}

/// 画输入框；返回文本区几何（鼠标命中/选区拖拽要用与渲染同源的坐标）
fn render_input_box(f: &mut Frame, area: Rect, app: &App) -> InputView {
    // 极小终端（总高放不下「对话区最小 5 + 输入框 3 + 状态栏 1」）时，垂直布局
    // 会把输入框矩形推到 frame 之外；下面的引导符、占位提示与光标都按
    // `area.y + 1` **绝对定位**写入，越界即触发 ratatui 的 Buffer 索引 panic
    // （终端一缩小 TUI 就崩）。先夹到 frame 内；连「上下边框 + 1 行内容」
    // 都不够时只返回几何、不绘制。
    let area = area.intersection(f.area());
    if area.height < 2 || area.width == 0 {
        return InputView {
            text_rect: Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: 0,
            },
            scroll: 0,
        };
    }
    let shell_input = ShellInputKind::from_input(&app.input);
    // 边框不再写键位串（完整键位表在 `/hotkeys`，底栏只报权限模式与切换键）。
    // 普通态保留「按 i 编辑」：vim 式双模式的唯一入口提示，删了新用户不知道
    // 怎么开始打字。键名取自生效键位表，重绑后不写假提示。
    let mut title = match app.input_mode {
        InputMode::Normal => {
            let edit_hint = format!(
                "按 {} 编辑",
                primary_label(app, keymap::TuiAction::EnterEdit).unwrap_or_else(|| "i".to_string())
            );
            match shell_input {
                Some(kind) => format!(" {} · {edit_hint} ", kind.top_hint()),
                None => format!(" {edit_hint} "),
            }
        }
        InputMode::Editing => shell_input
            .map(|kind| format!(" {} ", kind.top_hint()))
            .unwrap_or_default(),
    };
    if !app.queue_is_empty() {
        let sep = if title.is_empty() { " " } else { "· " };
        title.push_str(&format!(
            "{sep}排队 {} 条，空输入时 Esc 取回 ",
            app.queue_len()
        ));
        // 排队 ≠ 只能等：空输入按 Ctrl+Enter 把队头那条升级为插话，立即注入
        // 当前任务（此前只读取输入框，排队后输入为空 → 快捷键无反应）。
        title.push_str("· 空输入 Ctrl+Enter 立即插话最早一条 ");
    }
    // 插话和弦已按下第一键：在输入框标题上明确「Ctrl+S 生效」，
    // 否则用户看不到前缀态，会觉得 Ctrl+X 没反应（它本来是无选区的空操作）。
    if app.interject_armed {
        let sep = if title.is_empty() { " " } else { "· " };
        title.push_str(&format!("{sep}插话待确认：Ctrl+S 立即注入 "));
    }

    // 输入提示条（编辑态那条蓝字）同样压暗：终端字号是单一尺寸，这里用
    // DIM 降低视觉权重，让它看起来比上面的对话正文轻一档。
    // 本地命令输入态整框换语义色（`!` 绿 / `!!` 琥珀），并把命令类型与结果
    // 去向合并到上边框提示（用户反馈：提示文字全放上边线，下边线不留字）。
    let shell_color = shell_input.map(|kind| kind.color(app.theme));
    let title_style = match (app.input_mode, shell_color) {
        (_, Some(color)) => Style::default().fg(color).add_modifier(Modifier::DIM),
        (InputMode::Normal, None) => Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::DIM),
        (InputMode::Editing, None) => Style::default().fg(Color::Cyan).add_modifier(Modifier::DIM),
    };
    // 上下两条边框、不封闭（2026-11-16 用户反馈）：左右边框去掉后，
    // 最左列改放固定的「>」输入引导符（见下方 glyph 渲染）。
    // 左侧留 [`INPUT_LEAD`] 列：`>` 占 1 列 + 一个半角空格，第一输入位置从
    // 「>」右移一格（用户反馈）；右侧保留 1 列内边距。
    // 内容区起点/折行宽度/光标/鼠标/占位提示全部由这里的 padding 与
    // `input_area` 共同决定，改一处必须同步另一处（见 `input_inner_width`）。
    let input_block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .padding(ratatui::widgets::Padding {
            left: INPUT_LEAD,
            right: INPUT_RIGHT_PAD,
            top: 0,
            bottom: 0,
        })
        .border_style(match (app.input_mode, shell_color) {
            (_, Some(color)) => Style::default().fg(color),
            (InputMode::Normal, None) => Style::default().fg(Color::DarkGray),
            (InputMode::Editing, None) => Style::default().fg(Color::Cyan),
        })
        .title(Line::from(Span::styled(title, title_style)));

    // 内容区几何：横向内缩 [`INPUT_LEAD`] 列（`>` + 半角空格），纵向与 area 等高
    // （上下边框在 `visible` 里单独扣除）。不要退回对称的 `area.inner(Margin)`：
    // 它无法表达「左 2 右 1」的非对称内边距。
    let input_area = Rect::new(
        area.x.saturating_add(INPUT_LEAD),
        area.y,
        area.width.saturating_sub(INPUT_LEAD + INPUT_RIGHT_PAD),
        area.height,
    );
    let width = input_inner_width(area);
    let (physical, mapping) = wrap::wrap_rows(&input_logical_rows(app), width);

    // 视口：编辑态光标贴底、普通态贴底展示尾部；内容可视行数扣除上下
    // 边框，超出的行从上方滚出——光标永远可见。
    let visible = (input_area.height as usize).saturating_sub(2).max(1);
    let (phys_cursor, col) = input_cursor_phys(app, width, &mapping);
    let scroll = if app.input_mode == InputMode::Editing {
        (phys_cursor + 1).saturating_sub(visible)
    } else {
        physical.len().saturating_sub(visible)
    };
    let viewport: Vec<rows::CachedRow> = physical
        .iter()
        .skip(scroll)
        .take(visible)
        .cloned()
        .collect();

    let input =
        Paragraph::new(ratatui::text::Text::from(rows::borrow_rows(&viewport))).block(input_block);

    f.render_widget(input, area);

    // 输入引导符：最左列固定的「>」；本地命令态换成「❯」并跟随语义色。
    // 后画盖住该列的任何残留；仅画内容首行——多行输入延续行留空即可。
    let glyph = if shell_input.is_some() { "❯" } else { ">" };
    let glyph_style = match (app.input_mode, shell_color) {
        (_, Some(color)) => Style::default().fg(color),
        (InputMode::Editing, None) => Style::default().fg(Color::Cyan),
        (InputMode::Normal, None) => Style::default().fg(Color::DarkGray),
    };
    f.render_widget(
        Paragraph::new(glyph).style(glyph_style),
        Rect {
            x: area.x,
            y: input_area.y + 1,
            width: 1,
            height: 1,
        },
    );

    // 空输入时的框内占位提示：有内容即消失，不占边框也不与底栏重复。
    // 只在编辑态画——普通态不能打字，写「输入消息」会误导。
    if app.input_mode == InputMode::Editing && app.input.is_empty() && input_area.height > 2 {
        f.render_widget(
            Paragraph::new(INPUT_PLACEHOLDER).style(
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::DIM),
            ),
            Rect {
                x: input_area.x,
                y: input_area.y + 1,
                width: input_area.width,
                height: 1,
            },
        );
    }

    // 显示光标（仅编辑模式）。y 基准 = 上边框之内（输入框顶 + 1 + 视口内
    // 行）——旧单行实现的基准没扣上边框（§9.13 只钉了 x，y 从未断言），
    // 多行起修正。
    if app.input_mode == InputMode::Editing {
        let cursor_row = phys_cursor.saturating_sub(scroll) as u16;
        f.set_cursor_position((input_area.x + col as u16, input_area.y + 1 + cursor_row));
    }

    InputView {
        text_rect: Rect {
            x: input_area.x,
            y: input_area.y + 1,
            width: input_area.width,
            height: visible as u16,
        },
        scroll,
    }
}

// ═══ 快捷键提示条（§9.17 边界①收口：条上写的必须就是按了生效的）═══
// 普通/编辑态只报「权限模式 + 切换键」——完整键位表在 `/hotkeys`
// （与 CLI `sinocode hotkeys` 同源，入口在输入框占位提示里），不再在输入框
// 上下各写一遍造成 Enter/Esc 重复提示。聚焦卡片态是临时模态，键位别处看不到，
// 整条保留：默认键位下逐字节等于历史硬编码，涉及动作被重绑/摘键时才按生效表重排。

const BAR_FOCUSED_DEFAULT: &str =
    " ❯卡片  Enter/Space:展开/收起  o/O:切卡片  Esc:取消聚焦  ↑↓:滚动";

/// 绑定的展示名（提示条口径）：方向键用箭头字形，命名键首写大写；
/// 带修饰键的字符按「Ctrl+S」惯例大写——裸字符保持原样（o 与 O 是
/// 不同绑定，大小写敏感不能替用户归一）
fn display_label(b: &keymap::KeyBinding) -> String {
    let modified = b.ctrl || b.alt;
    let code = match &b.code {
        keymap::BindingCode::Char(c) if modified => c.to_uppercase().to_string(),
        keymap::BindingCode::Char(c) => c.to_string(),
        keymap::BindingCode::Up => "↑".to_string(),
        keymap::BindingCode::Down => "↓".to_string(),
        keymap::BindingCode::Left => "←".to_string(),
        keymap::BindingCode::Right => "→".to_string(),
        keymap::BindingCode::PageUp => "PgUp".to_string(),
        keymap::BindingCode::PageDown => "PgDn".to_string(),
        keymap::BindingCode::Home => "Home".to_string(),
        keymap::BindingCode::End => "End".to_string(),
        keymap::BindingCode::Enter => "Enter".to_string(),
        keymap::BindingCode::Tab => "Tab".to_string(),
        keymap::BindingCode::BackTab => "Shift+Tab".to_string(),
        keymap::BindingCode::Space => "Space".to_string(),
        keymap::BindingCode::Backspace => "Backspace".to_string(),
        keymap::BindingCode::Delete => "Delete".to_string(),
    };
    let mut s = String::new();
    if b.ctrl {
        s.push_str("Ctrl+");
    }
    if b.alt {
        s.push_str("Alt+");
    }
    s.push_str(&code);
    s
}

/// 动作的首选展示名（提示条只展示第一个绑定）；无绑定返回 None
fn primary_label(app: &App, action: keymap::TuiAction) -> Option<String> {
    app.keymap.bindings_of(action).first().map(display_label)
}

/// 动作全部绑定的展示名（多键动作如 Enter/Space、Enter/Ctrl+Enter/Ctrl+S）
fn all_labels(app: &App, action: keymap::TuiAction) -> Vec<String> {
    app.keymap
        .bindings_of(action)
        .iter()
        .map(display_label)
        .collect()
}

fn joined_labels(app: &App, action: keymap::TuiAction, sep: &str) -> Option<String> {
    let labels = all_labels(app, action);
    if labels.is_empty() {
        None
    } else {
        Some(labels.join(sep))
    }
}

/// 成对动作（o/O、词移动）：存在绑定的才拼进段，全缺则整段省略
fn pair_seg(
    app: &App,
    a: keymap::TuiAction,
    b: keymap::TuiAction,
    tail: &str,
    segs: &mut Vec<String>,
) {
    let mut labels: Vec<String> = Vec::new();
    if let Some(k) = primary_label(app, a) {
        labels.push(k);
    }
    if let Some(k) = primary_label(app, b) {
        labels.push(k);
    }
    if !labels.is_empty() {
        segs.push(format!("{}{tail}", labels.join("/")));
    }
}

/// 成对单键段：双键都是单字形时按老文案密排（↑↓），否则用 / 分隔
fn dense_pair_seg(
    app: &App,
    a: keymap::TuiAction,
    b: keymap::TuiAction,
    tail: &str,
    segs: &mut Vec<String>,
) {
    let mut labels: Vec<String> = Vec::new();
    if let Some(k) = primary_label(app, a) {
        labels.push(k);
    }
    if let Some(k) = primary_label(app, b) {
        labels.push(k);
    }
    if labels.is_empty() {
        return;
    }
    let joined = if labels.len() == 2 && labels.iter().all(|l| l.chars().count() == 1) {
        labels.concat()
    } else {
        labels.join("/")
    };
    segs.push(format!("{joined}{tail}"));
}

/// 聚焦卡片态的状态栏文案
///
/// 聚焦是临时模态、这组键位别处看不到（`/hotkeys` 也不列聚焦态），所以整行
/// 让给它：默认键位走历史常量（逐字节不变），涉及动作被重绑或摘键后才按
/// 生效表重排。
pub(super) fn focused_bar_text(app: &App) -> String {
    use keymap::TuiAction;

    let involved = [
        TuiAction::ToggleCardExpand,
        TuiAction::FocusNextCard,
        TuiAction::FocusPrevCard,
        TuiAction::ScrollUp,
        TuiAction::ScrollDown,
    ];
    if !app.keymap.any_binding_differs(&involved) {
        return BAR_FOCUSED_DEFAULT.to_string();
    }

    // 重排：无绑定的动作整段省略
    let mut segs: Vec<String> = vec!["❯卡片".to_string()];
    if let Some(k) = joined_labels(app, TuiAction::ToggleCardExpand, "/") {
        segs.push(format!("{k}:展开/收起"));
    }
    pair_seg(
        app,
        TuiAction::FocusNextCard,
        TuiAction::FocusPrevCard,
        ":切卡片",
        &mut segs,
    );
    segs.push("Esc:取消聚焦".to_string());
    dense_pair_seg(
        app,
        TuiAction::ScrollUp,
        TuiAction::ScrollDown,
        ":滚动",
        &mut segs,
    );
    format!(" {}", segs.join("  "))
}

/// 渲染 `/resume`（无参）会话选择器——居中模态覆盖层（Claude 同款）。
///
/// 列出历史会话，光标行加底色高亮；↑/↓/数字/回车/Esc 的键位判定都在 `App`
/// 侧（`handle_session_picker_key`），这里只按 `App.session_picker` 画。列表超
/// 视口时按光标滚动，选中项始终可见。
fn render_session_picker(f: &mut Frame, area: Rect, app: &App) {
    let Some(picker) = &app.session_picker else {
        return;
    };
    let sessions = &picker.visible;
    let cursor = picker.cursor;
    let total = sessions.len();
    let all_total = picker.sessions.len();

    // 可见行数 = 全屏高度去掉：边框 2 + 标题 1 + 底部提示 1；至少给 1 行，
    // 否则超小终端（高度 ≤5）下 scroll_top 的 `max_rows - 1` 会下溢 panic。
    let max_rows = area.height.saturating_sub(5).max(1);
    let rows = total.min(max_rows as usize).max(1) as u16;
    let box_w = area.width.saturating_sub(4).min(90);
    let box_h = rows + 4;
    let x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let y = area.y + (area.height.saturating_sub(box_h)) / 2;
    let picker_box = Rect::new(x, y, box_w, box_h);

    // 光标可见性滚动：把选中项推到可见窗口内（Paragraph::scroll 按行）
    let scroll_top = if cursor >= max_rows as usize {
        (cursor - (max_rows as usize - 1)) as u16
    } else {
        0
    };

    let mut lines: Vec<Line> = Vec::with_capacity(total);
    if total == 0 {
        lines.push(Line::from(Span::styled(
            format!("  没有匹配「{}」的会话", picker.query),
            Style::default().fg(app.theme.muted),
        )));
    }
    // 会话序号与 tui.rs 重排后的 `picker.visible` 扁平顺序一致：folder 行只做
    // 视觉分组，不参与光标/编号计数，否则跨项目时高亮会落到错误会话上。
    let mut session_idx = 0usize;
    for group in sinocode_core::session_store::group_sessions_by_project(sessions).iter() {
        let folder = group
            .label
            .rsplit(['/', '\\'])
            .find(|seg| !seg.is_empty())
            .unwrap_or(&group.label)
            .to_string();
        lines.push(Line::from(Span::styled(
            format!("📁 {}", folder),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )));
        for m in group.sessions.iter() {
            let i = session_idx;
            let title = m.title.as_deref().unwrap_or("(无标题)");
            let time = m.updated_at.format("%m-%d %H:%M");
            let count = m.message_count;
            let marker = if i == cursor { "▸ " } else { "  " };
            let idx = format!("{:>4}", i + 1);
            // 标题截断按显示宽度（CJK 占 2 列），给时间/条数留出固定位。
            // 46 列 = 23 个中文字符：去掉会话 ID 列后多出的空间用于标题，
            // 比原来的 20 个中文多 3 个字，更容易认出要恢复的会话。
            let title_clip: String = clip_display_width(title, 46);
            let row_text = format!("{marker}{idx}  {}  [{:>3} 条]  {}", time, count, title_clip);
            if i == cursor {
                lines.push(Line::from(Span::styled(
                    row_text,
                    Style::default()
                        .fg(Color::Cyan)
                        .bg(Color::DarkGray)
                        .add_modifier(Modifier::BOLD),
                )));
            } else {
                lines.push(Line::from(Span::raw(row_text)));
            }
            session_idx += 1;
        }
    }

    // 内联输入态：重命名 / 删除确认整行接管底部提示（含输入缓冲/目标 ID）
    let hint = match &picker.prompt {
        Some(SessionPickerPrompt::Rename(buffer)) => Line::from(Span::styled(
            format!(" 重命名：{buffer}▏  回车:提交 · Esc:取消 "),
            Style::default().fg(Color::Cyan),
        )),
        Some(SessionPickerPrompt::ConfirmDelete(id)) => Line::from(Span::styled(
            format!(" 删除会话 {id}？  y/回车:确认 · n/Esc:取消 "),
            Style::default().fg(Color::Red),
        )),
        None => Line::from(Span::styled(
            " ↑↓:移动 · 输入:搜索 · Ctrl+R:重命名 · Ctrl+D:删除 · 回车:载入 · Esc:返回 ",
            Style::default().fg(Color::DarkGray),
        )),
    };
    // 标题带查询串与命中计数：过滤后能看到「还有几条被过滤掉」
    let title_text = if picker.query.is_empty() {
        format!(" 恢复会话（{all_total} 个）")
    } else {
        format!(
            " 恢复会话 · 搜索「{}」{}/{} ",
            picker.query, total, all_total
        )
    };
    let top = Line::from(Span::styled(
        title_text,
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    let block = Block::bordered()
        .title(top)
        .title_bottom(hint)
        .border_style(Style::default().fg(app.theme.border))
        .style(Style::default().bg(Color::Reset));

    let paragraph = Paragraph::new(lines).scroll((scroll_top, 0)).block(block);
    f.render_widget(paragraph, picker_box);
}

/// 按显示宽度（`UnicodeWidthStr`）截断字符串，超宽补「…」
fn clip_display_width(s: &str, max: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    if s.width() <= max as usize {
        return s.to_string();
    }
    if max == 0 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut w: usize = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        // B-1 修复：max=0 时 `max as usize - 1` 会 usize 下溢（debug panic / release 回绕）；
        // 改为「剩余空间 >= 本字符宽 + 省略号宽」才保留，边界统一在 saturating_sub 口径。
        if w + cw + 1 > max as usize {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// 渲染 Token 监控面板
fn render_token_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.border))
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

    // 输入缓存命中率（借原本的空行，不改变面板布局）
    //
    // 只有 provider 真的上报过缓存（读或写 > 0）才画：未上报缓存的 provider
    // 画成 0% 会误导用户以为缓存全 miss。命中率分母是账单口径输入 token，
    // 与 core `SessionStats` / provider 计费一致。
    if app.total_cache_read_tokens > 0 || app.total_cache_creation_tokens > 0 {
        let mut spans = vec![Span::styled("缓存: ", Style::default().fg(Color::White))];
        spans.push(Span::styled(
            format!(
                "读 {}",
                crate::turn_metrics::fmt_tokens_k(app.total_cache_read_tokens)
            ),
            Style::default().fg(Color::Cyan),
        ));
        if let Some(rate) = crate::turn_metrics::cache_hit_rate(
            app.total_cache_read_tokens,
            app.total_prompt_tokens,
        ) {
            spans.push(Span::styled(
                format!(" ({:.0}%)", rate * 100.0),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if app.total_cache_creation_tokens > 0 {
            spans.push(Span::styled(
                format!(
                    " 写 {}",
                    crate::turn_metrics::fmt_tokens_k(app.total_cache_creation_tokens)
                ),
                Style::default().fg(Color::DarkGray),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), layout[8]);
    }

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
    // §9.21 联动（§9.20 边界①收口）：聚焦卡片的 diff 优先，面板标题带目标
    // 文件；无聚焦卡片回落全局面板（最近一次工具的输出，§9.12 旧行为）；
    // 聚焦卡片有但无 diff 段时明确告知，不回显别人的 diff（否则界面撒谎）。
    let (title, lines): (String, &[super::DiffLine]) = match app
        .focused_card
        .as_deref()
        .and_then(|id| app.tool_calls.iter().find(|c| c.call_id == id))
    {
        Some(card) if !card.diff.is_empty() => {
            let target = card
                .file_path
                .as_deref()
                .map(|p| format!(" {}", p))
                .unwrap_or_default();
            (
                format!(
                    " Diff ·{target} {} ",
                    if app.diff_full {
                        "·全量"
                    } else {
                        "·截断"
                    }
                ),
                card.diff.as_slice(),
            )
        }
        Some(_) => {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(app.theme.border))
                .title(" Diff 预览 ");
            let inner = block.inner(area);
            f.render_widget(block, area);
            let placeholder = Paragraph::new(
                "聚焦卡片无变更 diff\n\n该次调用未产生 diff 段（非写文件类工具或全文覆盖 content 形态）",
            )
            .style(Style::default().fg(Color::DarkGray));
            f.render_widget(placeholder, inner);
            return;
        }
        None => (
            format!(
                " Diff 预览 {} ",
                if app.diff_full {
                    "·全量"
                } else {
                    "·截断"
                }
            ),
            app.diff_content.as_slice(),
        ),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.border))
        .title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);

    if lines.is_empty() {
        let placeholder = Paragraph::new("暂无 Diff 内容\n\n工具修改文件后将在此显示")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(placeholder, inner);
        return;
    }

    // 高亮语言：聚焦卡片用目标文件路径（与卡片内联 diff 同一来源）；全局面板
    // 从 `+++ b/…` 头行抠——`try_parse_diff` 塞进来的是标准 unified diff 文本。
    // 都没有时退化为 Generic（仍做注释/字符串/数字/常量着色）。
    let target = app
        .focused_card
        .as_deref()
        .and_then(|id| app.tool_calls.iter().find(|c| c.call_id == id))
        .filter(|c| !c.diff.is_empty())
        .and_then(|card| {
            card.file_path
                .clone()
                .or_else(|| parse_target_path(&card.result_full))
        })
        .or_else(|| {
            lines.iter().find_map(|dl| {
                if dl.line_type != DiffLineType::Header {
                    return None;
                }
                let rest = dl.content.strip_prefix("+++")?.trim();
                Some(rest.strip_prefix("b/").unwrap_or(rest).to_string())
            })
        })
        .unwrap_or_default();
    let lang = lang_from_path(&target);
    let mut hl_state = HlState::default();

    let lines: Vec<Line> = lines
        .iter()
        .map(|dl| match dl.line_type {
            DiffLineType::Added | DiffLineType::Removed => {
                let added = dl.line_type == DiffLineType::Added;
                let bar = super::render_card::change_bar_style(added);
                // 内容按目标文件语言高亮：前景跟 token 走，底色仍是绿/红色条
                let mut toks: Vec<(Tok, String)> = Vec::new();
                highlight_line(lang, &dl.content, &mut hl_state, &mut toks);
                let mut spans: Vec<Span> = Vec::with_capacity(toks.len() + 1);
                if toks.is_empty() {
                    // 空行/纯空白：内容与补齐并成一段，底色兜底不断条
                    let pad = (inner.width as usize)
                        .saturating_sub(UnicodeWidthStr::width(dl.content.as_str()));
                    spans.push(Span::styled(
                        format!("{}{}", dl.content, " ".repeat(pad)),
                        bar,
                    ));
                } else {
                    for (tok, text) in toks {
                        spans.push(Span::styled(
                            text,
                            super::render_card::bar_token_style(added, tok),
                        ));
                    }
                    // 色条补齐到面板内宽，收成矩形——与卡片色条同一视觉；
                    // 补齐必须落在带底色的 span 上，否则条形在内容末尾断掉
                    let pad = (inner.width as usize)
                        .saturating_sub(UnicodeWidthStr::width(dl.content.as_str()));
                    if pad > 0 {
                        spans.push(Span::styled(" ".repeat(pad), bar));
                    }
                }
                Line::from(spans)
            }
            _ => {
                // 上下文行不上色，但要喂分词器：跨行高亮状态跟上文件实际
                // 内容，上下文里的 `*/` 才能收掉相邻增删行的注释状态
                if dl.line_type == DiffLineType::Context {
                    highlight_line(lang, &dl.content, &mut hl_state, &mut Vec::new());
                }
                let style = match dl.line_type {
                    DiffLineType::Header => Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                    DiffLineType::Context => Style::default().fg(Color::White),
                    _ => Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::ITALIC),
                };
                Line::from(Span::styled(dl.content.clone(), style))
            }
        })
        .collect();

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(paragraph, inner);
}

/// 补全候选下拉（§9.27，对标 Pi SelectList）：画在输入框上方的对话区底部
///
/// 最多 5 行，超出时滚动窗口对准选中项；选中行反色，行尾带 `(n/total)`
/// 滚动指示。无边框——省下 2 行给候选本身。先 `Clear` 再画，避免下面的
/// 对话行透出来。
fn render_completion_menu(f: &mut Frame, input_view: InputView, app: &App) {
    const MENU_MAX_ROWS: usize = 5;
    let Some(session) = app.completion.as_ref() else {
        return;
    };
    let total = session.candidates.len();
    if total == 0 {
        return;
    }
    let rect = input_view.text_rect;
    if rect.width < 8 {
        return;
    }
    // 候选区 + 上方细底线至少需要 2 行。极小终端（对话区被压成 0 行、
    // `text_rect.y` 只剩 1）时没有空间画下拉，直接不画——旧实现
    // `total.min(MENU_MAX_ROWS).min(rect.y).max(1)` 在 `rect.y == 1` 时
    // 得到 rows=1、`y = 0`、`underline = y - 1`，u16 下溢（debug 构建
    // 直接 panic，release 会画出 y=65535 的矩形）。
    if rect.y < 2 {
        return;
    }
    let rows = total.min(MENU_MAX_ROWS).min((rect.y - 1) as usize) as u16;
    let y = rect.y - rows;
    let area = Rect::new(rect.x, y, rect.width, rows);
    // 细底线画在候选区**上方**一整行（`y-1`），既不占候选行也不靠 Clear
    // 把边框擦掉；`y` 恒 ≥1（`rows ≤ rect.y`），不会越界。浅色画布上给
    // 浮层一条收边，深色下与对话区顶线同色，选中行反色仍是主层次。
    let underline = Rect::new(rect.x, y - 1, rect.width, 1);

    // 滚动窗口：选中项始终可见（与 Paragraph::scroll 的行口径一致）
    let visible = rows as usize;
    let start = if session.index < visible {
        0
    } else {
        (session.index + 1 - visible).min(total - visible)
    };

    let mut lines: Vec<Line> = Vec::with_capacity(visible);
    for (i, candidate) in session.candidates[start..start + visible]
        .iter()
        .enumerate()
    {
        let idx = start + i;
        let selected = idx == session.index;
        let mut spans: Vec<Span> = Vec::new();
        let mut style = Style::default().fg(app.theme.text);
        if selected {
            style = style.add_modifier(Modifier::REVERSED);
        }
        // 行宽预算：指示符 `(n/total)` 只在选中行出现，先给它留位
        let mut budget: u16 = rect.width;
        let indicator = if selected {
            let s = format!(" ({}/{})", idx + 1, total);
            budget = budget.saturating_sub(s.chars().count() as u16);
            s
        } else {
            String::new()
        };
        let label = clip_display_width(&candidate.label, budget.saturating_sub(1));
        budget = budget.saturating_sub(UnicodeWidthStr::width(label.as_str()) as u16);
        spans.push(Span::styled(label, style));
        if !candidate.desc.is_empty() {
            let desc_text = format!(" {}", candidate.desc);
            let desc = clip_display_width(&desc_text, budget);
            spans.push(Span::styled(
                desc,
                if selected {
                    Style::default()
                        .fg(app.theme.text)
                        .add_modifier(Modifier::REVERSED)
                } else {
                    Style::default().fg(app.theme.muted)
                },
            ));
        }
        if selected {
            spans.push(Span::styled(
                indicator,
                Style::default()
                    .fg(app.theme.text)
                    .add_modifier(Modifier::REVERSED),
            ));
        }
        lines.push(Line::from(spans));
    }

    f.render_widget(
        Paragraph::new("─".repeat(rect.width as usize))
            .style(Style::default().fg(app.theme.border)),
        underline,
    );
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines), area);
}

/// 模型选择器（/model 无参）：模态居中盒，↑↓/数字/Enter 切换
///
/// 每行：`[n] 模型名`，当前模型带 `✔` 后缀；选中行反色。底部一行操作提示。
/// 可见行数随终端高度自适应（列表超长时滚动窗口对准光标）。
fn render_model_picker(f: &mut Frame, area: Rect, app: &App) {
    let Some(picker) = &app.model_picker else {
        return;
    };
    let models = &picker.models;
    let total = picker.visible.len();
    let all_total = models.len();
    if all_total == 0 {
        return;
    }

    // 盒高 = 可见行数 + 标题 1 + 提示 1 + 边框 2；至多 16 行候选
    let max_rows = area.height.saturating_sub(6).clamp(1, 16) as usize;
    let rows = total.min(max_rows).max(1) as u16;
    let box_w = area.width.saturating_sub(4).clamp(24, 72);
    let box_h = rows + 4;
    let x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let y = area.y + (area.height.saturating_sub(box_h)) / 2;
    let picker_box = Rect::new(x, y, box_w, box_h);

    // 滚动窗口：光标始终可见
    let cursor = picker.cursor;
    let scroll_top = if cursor >= max_rows {
        cursor + 1 - max_rows
    } else {
        0
    };

    let mut lines: Vec<Line> = Vec::with_capacity(total.saturating_sub(scroll_top));
    if total == 0 {
        lines.push(Line::from(Span::styled(
            format!("  没有匹配「{}」的模型", picker.query),
            Style::default().fg(app.theme.muted),
        )));
    }
    for (pos, &i) in picker
        .visible
        .iter()
        .enumerate()
        .skip(scroll_top)
        .take(max_rows)
    {
        let model = &models[i];
        let provider = picker.providers.get(i).map(String::as_str).unwrap_or("");
        // 当前模型按规范化限定名比对：同名模型分属不同提供商时只标实际选中的那条
        let qualified = qualified_name(provider, model);
        let marker = if qualified == picker.current {
            " ✔"
        } else {
            ""
        };
        let provider_label = if provider.is_empty() {
            String::new()
        } else {
            format!("  · {provider}")
        };
        let num_label = format!("{:>3}. ", pos + 1);
        let selected = pos == cursor;
        let style = if selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::LightCyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        lines.push(Line::from(Span::styled(
            format!("{}{}{}{}", num_label, model, marker, provider_label),
            style,
        )));
    }

    let title = if picker.query.is_empty() {
        format!(" 选择模型（{all_total} 个 · ↑↓/数字，输入搜索，Enter 切换，Esc 取消） ")
    } else {
        format!(
            " 选择模型 · 搜索「{}」{}/{}（↑↓，Enter 切换，Esc 清搜索） ",
            picker.query, total, all_total
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .style(Style::default().fg(app.theme.border));
    let inner = block.inner(picker_box);
    f.render_widget(Clear, picker_box);
    f.render_widget(block, picker_box);
    f.render_widget(Paragraph::new(lines), inner);
}

/// `/fork`（无参）用户消息选择器
///
/// 居中模态：每条用户消息一行（序号 + 单行预览），选中行反色；回车从该消息
/// **之前**派生新会话并把正文填回输入框。列表超长时按光标滚动。
fn render_fork_picker(f: &mut Frame, area: Rect, app: &App) {
    let Some(picker) = &app.fork_picker else {
        return;
    };
    let total = picker.entries.len();
    if total == 0 {
        return;
    }
    let max_rows = area.height.saturating_sub(5).clamp(1, 14) as usize;
    let rows = total.min(max_rows) as u16;
    let box_w = area.width.saturating_sub(4).min(96);
    let box_h = rows + 4;
    let x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let y = area.y + (area.height.saturating_sub(box_h)) / 2;
    let picker_box = Rect::new(x, y, box_w, box_h);

    let cursor = picker.cursor;
    let scroll_top = if cursor >= max_rows {
        cursor + 1 - max_rows
    } else {
        0
    };
    let inner_w = box_w.saturating_sub(4) as usize;
    let mut lines: Vec<Line> = Vec::with_capacity(rows as usize);
    for (pos, (_, text)) in picker
        .entries
        .iter()
        .enumerate()
        .skip(scroll_top)
        .take(max_rows)
    {
        let selected = pos == cursor;
        let marker = if selected { "▸ " } else { "  " };
        let idx = format!("{:>3}. ", pos + 1);
        let budget = inner_w.saturating_sub(idx.len() + 2).max(8);
        let preview = clip_display_width(text, budget as u16);
        let style = if selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::LightCyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        lines.push(Line::from(Span::styled(
            format!("{marker}{idx}{preview}"),
            style,
        )));
    }

    let block = Block::bordered()
        .title(format!(" 从哪条消息之前派生（{total} 条） "))
        .title_bottom(Line::from(Span::styled(
            " ↑↓ 选择 · Enter 派生并回填该消息 · Esc 取消 ",
            Style::default().fg(Color::DarkGray),
        )))
        .border_style(Style::default().fg(app.theme.border))
        .style(Style::default().bg(Color::Reset));
    let inner = block.inner(picker_box);
    f.render_widget(Clear, picker_box);
    f.render_widget(block, picker_box);
    // 行已在上面按 `scroll_top` 跳过，这里不能再给 Paragraph 加 scroll，
    // 否则会双重滚动、把光标行顶出视口（与 render_model_picker 同口径）。
    f.render_widget(Paragraph::new(lines), inner);
}

/// 任务清单只读弹窗（`/tasks`、`/todolist`）
///
/// 对标 Pi `examples/extensions/todo.ts` 的 `TodoListComponent`：居中模态框，
/// 已完成项用绿色 `✓` + 暗色正文，未完成项用灰色 `○` + 正常正文——两类一眼
/// 可分。数据是 `todo_write` 回灌的只读快照（前 `task_current` 项已完成），
/// 本函数只画不改，也不向会话写入任何内容。
///
/// 长清单按光标滚动（与模型选择器同款）：`↑↓/PgUp/PgDn/Home/End` 移动
/// 光标，弹窗把光标行滚进视口；光标行加底色只是「读到哪了」的视觉锚点，
/// 不触发任何操作。Esc/Ctrl+C 关闭（键位在 `App::handle_task_overlay_key`）。
fn render_task_overlay(f: &mut Frame, area: Rect, app: &App) {
    let Some(overlay) = &app.task_overlay else {
        return;
    };
    if area.width < 24 || area.height < 6 {
        return;
    }
    let total = app.task_steps.len();
    let done = app.task_current.min(total);
    let t = app.theme;

    let box_w = area.width.saturating_sub(4).clamp(24, 72);
    // 目标区（分隔线 + 🎯 目标行 + criteria 逐条达成态）固定在清单最下方；
    // 高度先从预算里扣掉，步骤区在剩余空间里滚动（与 GUI 的目标行同口径）。
    let goal_rows: u16 = match &app.goal_condition {
        Some(goal) => 2 + goal.success_criteria.len() as u16,
        None => 0,
    };
    // 一屏至多 16 步，给标题/计数/空行/边框/目标区留余量
    let max_rows = area.height.saturating_sub(6 + goal_rows).clamp(1, 16) as usize;
    let rows = total.min(max_rows);
    // 快照可能在本帧之前缩短（TaskSteps 清空/替换）：光标先夹回有效范围，
    // 否则 skip(cursor) 会越过末尾、画出一个只有标题的空框。
    let focus = overlay.cursor.min(total.saturating_sub(1));
    // 光标可见性滚动：把光标项推到可见窗口内
    let scroll_top = if rows > 0 && focus >= rows {
        focus + 1 - rows
    } else {
        0
    };
    let content_rows: u16 = if total == 0 {
        if app.goal_condition.is_some() {
            goal_rows
        } else {
            3
        }
    } else {
        rows as u16 + 2 + goal_rows
    };
    let box_h = content_rows.saturating_add(2).min(area.height);
    let x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let y = area.y + (area.height.saturating_sub(box_h)) / 2;
    let task_box = Rect::new(x, y, box_w, box_h);
    let inner_w = box_w.saturating_sub(2) as usize;

    let mut lines: Vec<Line> = Vec::new();
    if total == 0 && app.goal_condition.is_none() {
        lines.push(Line::from(Span::styled(
            " 当前没有任务清单",
            Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            clip_display_width(
                " 模型调用 todo_write 规划步骤后，清单会实时显示在这里。",
                inner_w as u16,
            ),
            Style::default().fg(t.muted),
        )));
    } else if total > 0 {
        // 计数条：已完成绿色加粗，剩余待办用次要色
        lines.push(Line::from(vec![
            Span::styled(" 已完成 ", Style::default().fg(t.muted)),
            Span::styled(
                format!("{done}/{total}"),
                Style::default().fg(t.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  ·  待办 {}", total - done),
                Style::default().fg(t.muted),
            ),
        ]));
        lines.push(Line::from(""));

        for (i, step) in app
            .task_steps
            .iter()
            .enumerate()
            .skip(scroll_top)
            .take(rows)
        {
            let completed = i < done;
            // Pi 同款：完成打绿勾、正文压暗；未完成画空心圈、正文保持高对比。
            let (mark, mark_style, text_style) = if completed {
                (
                    "✓",
                    Style::default().fg(t.ok).add_modifier(Modifier::BOLD),
                    Style::default().fg(t.muted),
                )
            } else {
                (
                    "○",
                    Style::default().fg(t.muted),
                    Style::default().fg(t.text),
                )
            };
            let cursor = i == focus;
            let marker = if cursor { "▸ " } else { "  " };
            let num = format!("{:>2}. ", i + 1);
            let budget = inner_w
                .saturating_sub(2 + 2 + UnicodeWidthStr::width(num.as_str()))
                .max(4) as u16;
            let mut line = Line::from(vec![
                Span::styled(marker, Style::default().fg(t.warn)),
                Span::styled(format!("{mark} "), mark_style),
                Span::styled(num, Style::default().fg(t.muted)),
                Span::styled(clip_display_width(step, budget), text_style),
            ]);
            if cursor {
                line = line.style(Style::default().bg(Color::DarkGray));
            }
            lines.push(line);
        }
    }

    // 目标区固定在清单最下一行，与正常步骤用一条分隔线分开（用户要求，
    // 与 GUI 的目标行同口径）。criteria 达成态权威 = Goal Judge：
    // ✓ 已达成 / ✗ 未达成 / · 未评估（不显示假勾选）。终端无 hover，
    // 达成态直接常显（GUI 侧才是悬停展开）。
    if let Some(goal) = &app.goal_condition {
        if total > 0 {
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(t.border),
            )));
        }
        let done_badge = if goal.completed {
            "（已完成）"
        } else {
            ""
        };
        let goal_budget = (inner_w as u16).saturating_sub(4);
        lines.push(Line::from(vec![
            Span::styled(" 🎯 ", Style::default().fg(t.warn)),
            Span::styled(
                clip_display_width(&format!("{}{}", goal.description, done_badge), goal_budget),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
        ]));
        for (i, criterion) in goal.success_criteria.iter().enumerate() {
            let evaluation = app.goal_evaluations.iter().find(|e| e.index == i);
            let (mark, mark_style) = match evaluation {
                Some(e) if e.met => ("✓", Style::default().fg(t.ok).add_modifier(Modifier::BOLD)),
                Some(_) => ("✗", Style::default().fg(t.error)),
                None => ("·", Style::default().fg(t.muted)),
            };
            let suffix = match evaluation {
                Some(e) if !e.reason.is_empty() => format!("（{}）", e.reason),
                Some(_) => String::new(),
                None => "（未评估）".to_string(),
            };
            let budget = (inner_w as u16).saturating_sub(6);
            lines.push(Line::from(vec![
                Span::styled(format!("   {mark} "), mark_style),
                Span::styled(
                    clip_display_width(&format!("{criterion}{suffix}"), budget),
                    Style::default().fg(t.muted),
                ),
            ]));
        }
    }

    let block = Block::bordered()
        .title(Line::from(Span::styled(
            " 任务清单（Todos） ",
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        )))
        .title_bottom(Line::from(Span::styled(
            " 只读 · Esc 退出 · ↑↓ 滚动 ",
            Style::default().fg(t.muted),
        )))
        .border_style(Style::default().fg(t.border))
        .style(Style::default().bg(Color::Reset));
    let inner = block.inner(task_box);
    f.render_widget(Clear, task_box);
    f.render_widget(block, task_box);
    f.render_widget(Paragraph::new(lines), inner);
}

/// 搜索 overlay（`/find` 无参，对标 Pi `alt-screen-search.ts` 的常驻 i/N）
///
/// 贴在对话区底部的单行浮动条：`/ {query}▌  i/N  · ↑↓ · Enter · Esc`。
/// 复用 `render_chat_area` 已有的整行高亮（search_current 更强），本函数
/// 只负责输入框与计数，不碰背景行。先 `Clear` 再画，避免聊天行透出来。
fn render_search_overlay(f: &mut Frame, area: Rect, app: &App) {
    let Some(overlay) = app.search_overlay.as_ref() else {
        return;
    };
    let bar_w = area.width.min(72);
    let bar_h = 3u16;
    if area.height < 5 || area.width < 12 {
        return;
    }
    let x = area.x + (area.width.saturating_sub(bar_w)) / 2;
    // 底部往上留 2 行（快捷栏 1 行 + 1 行呼吸），覆盖输入框上方
    let y = area.y + area.height.saturating_sub(bar_h + 2);
    let box_area = Rect::new(x, y, bar_w, bar_h);

    let n = app.search_matches.len();
    let counter = if n == 0 {
        "0/0".to_string()
    } else {
        format!("{}/{}", app.search_current + 1, n)
    };
    // 查询文本按显示宽度裁剪，留位置给计数与提示（hint 按 Unicode 显示列算）
    let hint = "  · ↑↓跳转 · Ctrl+n/N · Enter · Esc";
    let prefix = " / ";
    let fixed = prefix.width()
        + 1 /* 光标 ▌ */
        + 1 /* 空格 */
        + counter.width()
        + hint.width()
        + 4 /* 边框 + 余量 */;
    let budget = (bar_w as usize).saturating_sub(fixed);
    let q = clip_display_width(&overlay.query, (budget.max(4)) as u16);
    let no_match = n == 0 && !q.is_empty();

    let line = Line::from(vec![
        Span::styled(prefix, Style::default().fg(Color::Cyan)),
        Span::styled(q, Style::default().fg(Color::White)),
        Span::styled("▌", Style::default().fg(Color::Yellow)),
        Span::raw(" "),
        Span::styled(
            counter,
            Style::default()
                .fg(if no_match { Color::Red } else { Color::Yellow })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(hint, Style::default().fg(Color::DarkGray)),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 搜索（实时） ")
        .style(Style::default().fg(app.theme.border));
    let inner = block.inner(box_area);
    f.render_widget(Clear, box_area);
    f.render_widget(block, box_area);
    f.render_widget(Paragraph::new(line), inner);
}

/// `Ctrl+R` 历史搜索浮层（编辑态内联）
///
/// 顶部一行查询串 + 计数，下面最多 5 条命中（最新在前）选中高亮；
/// 贴在对话区底部、输入框上方，先 `Clear` 再画避免透出。
fn render_history_search(f: &mut Frame, area: Rect, app: &App) {
    let Some(hs) = app.history_search.as_ref() else {
        return;
    };
    if area.height < 8 || area.width < 24 {
        return;
    }
    let bar_w = area.width.min(76);
    const MAX_ROWS: usize = 5;
    let visible = hs.matches.len().clamp(1, MAX_ROWS);
    let box_h = (visible + 3) as u16; // 边框2 + 查询1 + 命中行
    let x = area.x + (area.width.saturating_sub(bar_w)) / 2;
    let y = area.y + area.height.saturating_sub(box_h + 2);
    let box_area = Rect::new(x, y, bar_w, box_h);

    let n = hs.matches.len();
    let counter = if n == 0 {
        "0/0".to_string()
    } else {
        format!("{}/{}", hs.cursor + 1, n)
    };
    let inner_w = bar_w.saturating_sub(2) as usize;
    let query_budget = inner_w.saturating_sub(12).max(4);
    let q = clip_display_width(&hs.query, query_budget as u16);
    let mut lines: Vec<Line> = Vec::with_capacity(visible + 1);
    lines.push(Line::from(vec![
        Span::styled(" › ", Style::default().fg(Color::Cyan)),
        Span::styled(q, Style::default().fg(Color::White)),
        Span::styled("▌", Style::default().fg(Color::Yellow)),
        Span::raw(" "),
        Span::styled(
            counter,
            Style::default()
                .fg(if n == 0 { Color::Red } else { Color::Yellow })
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    if n == 0 {
        lines.push(Line::from(Span::styled(
            "   无匹配历史（退格修改查询 · Esc 取消）",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        // 窗口围绕选中项：尽量把选中行留在中间，至少露出 max 条
        let start = hs
            .cursor
            .saturating_sub(MAX_ROWS.saturating_sub(1) / 2)
            .min(n.saturating_sub(visible));
        for (pos, &idx) in hs.matches.iter().enumerate().skip(start).take(visible) {
            let entry = &app.history[idx];
            let one_line = entry.replace('\n', " ⏎ ");
            let selected = pos == hs.cursor;
            let marker = if selected { " ▸ " } else { "   " };
            let budget = inner_w.saturating_sub(4).max(8);
            let text = clip_display_width(&one_line, budget as u16);
            let style = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            lines.push(Line::from(Span::styled(format!("{marker}{text}"), style)));
        }
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(Span::styled(
            " 历史搜索 ",
            Style::default()
                .fg(app.theme.text)
                .add_modifier(Modifier::BOLD),
        )))
        .title_bottom(Line::from(Span::styled(
            " ↑↓ 选择 · Enter 填入 · Esc 取消 ",
            Style::default().fg(Color::DarkGray),
        )))
        .style(Style::default().fg(app.theme.border));
    let inner = block.inner(box_area);
    f.render_widget(Clear, box_area);
    f.render_widget(block, box_area);
    f.render_widget(Paragraph::new(lines), inner);
}

/// 全屏会话树浏览器（`/tree`，对标 Pi `tree-selector.ts`）
///
/// 布局：顶部一行「搜索: {query} (N 个会话)」+ 树形列表 + 底部键位提示。
/// 只读绘制：视口滚动按 cursor 现算（不 mutate App，符合组件纪律）。
/// 先 `Clear` 整屏再画，避免主布局透出来。
fn render_session_tree(f: &mut Frame, area: Rect, app: &App) {
    let Some(tree) = app.session_tree.as_ref() else {
        return;
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 会话树（输入即搜索） ")
        .style(Style::default().fg(app.theme.border));
    let inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);

    if inner.height < 3 {
        return;
    }
    // 顶行：搜索词 + 计数；底行：键位提示；中间是列表
    let head = Rect::new(inner.x, inner.y, inner.width, 1);
    let foot_y = inner.y + inner.height - 1;
    let foot = Rect::new(inner.x, foot_y, inner.width, 1);
    let list = Rect::new(
        inner.x,
        inner.y + 1,
        inner.width,
        inner.height.saturating_sub(2),
    );

    let head_line = Line::from(vec![
        Span::styled(" 搜索: ", Style::default().fg(Color::Cyan)),
        Span::styled(
            if tree.query.is_empty() {
                "（输入标题/ID/模型过滤）".to_string()
            } else {
                tree.query.clone()
            },
            Style::default().fg(Color::White),
        ),
        Span::styled("▌", Style::default().fg(Color::Yellow)),
        Span::raw("  "),
        Span::styled(
            format!("{} 个会话", tree.rows.len()),
            Style::default().fg(Color::DarkGray),
        ),
    ]);
    f.render_widget(Paragraph::new(head_line), head);

    let viewport = list.height as usize;
    // 视口顶部：按 cursor 现算（渲染层只读，不 mutate App）
    let scroll_top = if tree.cursor >= viewport && viewport > 0 {
        tree.cursor + 1 - viewport
    } else {
        0
    };
    let mut lines: Vec<Line> = Vec::new();
    for (i, row) in tree.rows.iter().enumerate().skip(scroll_top).take(viewport) {
        let selected = i == tree.cursor;
        let is_current = app.session_id.as_deref() == Some(row.meta.id.as_str());
        // 树形缩进：每层 3 列（与连接符 `├─`/`└─` 的 2 列 + 1 空格对齐）
        let indent = "│  ".repeat(row.depth);
        let marker = if is_current { "● " } else { "  " };
        let expand = if !row.has_children {
            "  "
        } else if row.expanded {
            "▾ "
        } else {
            "▸ "
        };
        let id_short: String = row.meta.id.chars().take(8).collect();
        let title = row.meta.title.as_deref().unwrap_or("(无标题)");
        let count = format!("[{} 条]", row.meta.message_count);
        let hit = if row.message_hit {
            " · 正文命中"
        } else {
            ""
        };
        let text = format!(
            "{}{}{}{}{} {} {}{}",
            marker, indent, row.connector, expand, id_short, count, title, hit
        );
        let text = clip_display_width(&text, list.width);
        let style = if selected {
            Style::default()
                .fg(Color::Cyan)
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD)
        } else if is_current {
            Style::default().fg(Color::Green)
        } else {
            Style::default()
        };
        lines.push(Line::from(vec![Span::styled(text, style)]));
    }
    if tree.rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "  （无匹配会话）",
            Style::default().fg(Color::DarkGray),
        )));
    }
    f.render_widget(Paragraph::new(lines), list);

    let foot_line = Line::from(vec![Span::styled(
        " ↑↓/PgUp/PgDn 导航 · Home/End 首尾 · ←/→ 折叠展开 · Enter 载入 · Esc 退出 ",
        Style::default().fg(Color::DarkGray),
    )]);
    f.render_widget(Paragraph::new(foot_line), foot);
}
