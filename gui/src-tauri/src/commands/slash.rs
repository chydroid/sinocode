// =============================================================================
// Tauri Commands - 斜杠命令目录对接与 GUI 分发
// =============================================================================
// 命令名/别名/分类/描述的唯一来源是 [`sinocode_core::slash_catalog`]，TUI 与
// GUI 共用同一张表。此前 GUI 的下拉只有 core 枚举里的 31 条，TUI/REPL 的本地
// 命令（/help /sessions /doctor /trust …）既看不到也按不动。
//
// 这里的约定是「下拉只列 GUI 真能执行的命令」：`[gui_executable]` = core 枚举
// 覆盖到的（由 chat.rs 就地执行）+ 本文件 `[route]` 表覆盖到的。没接入的命令
// 不进下拉，按下去也只说清去哪用——「列表里有、按下去报未知命令」是假动作。

use std::collections::HashSet;
use std::sync::Arc;

use sinocode_core::agent_mode::AgentMode;
use sinocode_core::slash_catalog::{self as catalog, Category, CommandSpec, Surface};
use sinocode_core::slash_commands::{list_commands_with_category, CommandInfo, SlashCommand};
use sinocode_models::types::{ChatMessage as ModelChatMessage, ChatRequest};

use crate::persistence::emit_system_event;
use crate::AppState;

/// 分发结果
pub(crate) enum Outcome {
    /// 已在 GUI 内执行完毕，结果已回显到对话，本轮不必发给模型
    Handled,
    /// GUI 分发没有接管（未接入的名字），调用方按自定义命令/未知命令继续
    Continue,
}

/// GUI 已接入的目录命令。新增一条 = 在 `ROUTES` 登记 + 加 dispatch 臂，
/// 下拉与 /help 会自动跟上（表本身由守卫测试校验，写错名字编不出「看不见」的命令）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Help,
    Sessions,
    Session,
    Resume,
    New,
    Fork,
    Tree,
    Checkpoints,
    Name,
    /// `/model [模型名]`
    Model,
    /// `/models`
    Models,
    /// `/provider`
    Provider,
    /// `/think [级别]`
    Think,
    /// `/fast` `/normal` `/high` `/ultra`：固定档位
    Effort(&'static str),
    Context,
    Find,
    Diff,
    ToolsAudit,
    Doctor,
    History,
    Changelog,
    /// `/trust [status|off]`
    Trust,
    /// `/untrust`（等价 /trust off）
    Untrust,
    /// `/permissions [list|mode|add|remove|clear|tool|whitelist]`
    Permissions,
    /// `/sandbox [strict|network] [on|off]`
    Sandbox,
    /// `/add-dir <路径>`
    AddDir,
    /// `/mcp`
    Mcp,
    /// `/hooks`
    Hooks,
    /// `/agents`
    Agents,
    /// `/config [set <键> <值>]`
    Config,
    /// `/theme`
    Theme,
    /// `/thoughts`：折叠/展开思考内容（与 Ctrl+T / TUI 同源）
    Thoughts,
    /// `/hotkeys`
    Hotkeys,
    /// `/copy`
    Copy,
    /// `/plan`：切到 Plan（只读）模式
    Plan,
    /// `/showplan`：只读回显最近一次写盘的计划文件
    ShowPlan,
    /// `/approve` `/reject`：回应正在等待的审批
    Approve,
    Reject,
    /// `/plugins`：插件/技能面板 + 已装清单
    Plugins,
    /// `/task-graph`：打开任务图面板 + 状态分布
    TaskGraph,
    /// `/schedule` `/loop`：打开「定时任务」面板（宿主感知版常驻调度器已接入）
    Schedule,
    /// `/skills`：列出运行时已装技能
    Skills,
    /// `/preview <会话ID前缀>`：只读预览别的会话，不切换当前会话
    Preview,
    /// `/recap`：另起一次模型调用生成会话回顾，不占用对话轮次
    Recap,
    /// `/output-style [风格]`
    OutputStyle,
    /// 只给精确指引的命令（GUI 没有对应基础设施，或本就属于外部工具）
    Guide,
}

/// 命令名 → 分发目标。表驱动，守卫测试据此核对「每条路由的名字都在目录里」。
const ROUTES: &[(&str, Route)] = &[
    ("help", Route::Help),
    ("sessions", Route::Sessions),
    ("preview", Route::Preview),
    ("recap", Route::Recap),
    ("session", Route::Session),
    ("resume", Route::Resume),
    ("new", Route::New),
    ("fork", Route::Fork),
    ("tree", Route::Tree),
    ("checkpoints", Route::Checkpoints),
    ("name", Route::Name),
    ("model", Route::Model),
    ("models", Route::Models),
    ("provider", Route::Provider),
    ("think", Route::Think),
    ("fast", Route::Effort("low")),
    ("normal", Route::Effort("medium")),
    ("high", Route::Effort("high")),
    ("ultra", Route::Effort("xhigh")),
    ("context", Route::Context),
    ("find", Route::Find),
    ("diff", Route::Diff),
    ("tools-audit", Route::ToolsAudit),
    ("doctor", Route::Doctor),
    ("history", Route::History),
    ("changelog", Route::Changelog),
    ("trust", Route::Trust),
    ("untrust", Route::Untrust),
    ("permissions", Route::Permissions),
    ("sandbox", Route::Sandbox),
    ("add-dir", Route::AddDir),
    ("mcp", Route::Mcp),
    ("hooks", Route::Hooks),
    ("agents", Route::Agents),
    ("config", Route::Config),
    ("theme", Route::Theme),
    ("thoughts", Route::Thoughts),
    ("hotkeys", Route::Hotkeys),
    ("copy", Route::Copy),
    ("plan", Route::Plan),
    ("showplan", Route::ShowPlan),
    ("approve", Route::Approve),
    ("reject", Route::Reject),
    ("plugins", Route::Plugins),
    ("task-graph", Route::TaskGraph),
    ("skills", Route::Skills),
    ("output-style", Route::OutputStyle),
    ("import", Route::Guide),
    ("share", Route::Guide),
    ("batch", Route::Guide),
    ("login", Route::Guide),
    ("logout", Route::Guide),
    ("upgrade", Route::Guide),
    ("feedback", Route::Guide),
    ("ide", Route::Guide),
    ("vim", Route::Guide),
    ("statusline", Route::Guide),
    ("terminal-setup", Route::Guide),
    ("install-github-app", Route::Guide),
    ("pr-comments", Route::Guide),
    ("privacy-settings", Route::Guide),
    ("simplify", Route::Guide),
    ("agent", Route::Guide),
    ("schedule", Route::Schedule),
    ("loop", Route::Schedule),
    ("ambient", Route::Guide),
];

fn route(name: &str) -> Option<Route> {
    ROUTES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, route)| *route)
}

/// 需要前端接手的动作。会话标签、面板开关、剪贴板只在前端有唯一真相，后端
/// 自己改状态会让界面与后端各说各话（标签还在旧会话上，下一句话就写错了归属）。
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UiCommand<'a> {
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    /// 面板类动作的参数（目前只用来带设置页标签 id）
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
}

pub(crate) fn send_ui(
    app: &tauri::AppHandle,
    action: &'static str,
    session_id: Option<&str>,
    title: Option<&str>,
) {
    use tauri::Emitter;
    let _ = app.emit(
        "slash-ui",
        UiCommand {
            action,
            session_id,
            title,
            value: None,
        },
    );
}

fn send_ui_value(app: &tauri::AppHandle, action: &'static str, value: &str) {
    use tauri::Emitter;
    let _ = app.emit(
        "slash-ui",
        UiCommand {
            action,
            session_id: None,
            title: None,
            value: Some(value),
        },
    );
}

/// core 的 `SlashCommand` 枚举是否认识这个名字（`Custom` 表示不认识）
fn in_builtin_enum(name: &str) -> bool {
    matches!(
        SlashCommand::parse(&format!("/{name}")),
        Some((cmd, _)) if !matches!(cmd, SlashCommand::Custom(_))
    )
}

/// 别名 → 规范名；目录里没有的名字原样返回
fn canonical_name(name: &str) -> &str {
    catalog::canonical(name)
        .map(|spec| spec.name)
        .unwrap_or(name)
}

/// 按用户输入的名字（含别名）取分发目标
fn routed(name: &str) -> Option<Route> {
    route(canonical_name(name))
}

/// GUI 能否执行这条命令（别名先归一到规范名，否则 /h、/cls 这类会误判成未接入）
fn gui_executable(name: &str) -> bool {
    let target = canonical_name(name);
    in_builtin_enum(target) || route(target).is_some()
}

/// 目录分类 → 前端徽标 slug（沿用 core 既有的 prompt/workflow/mode/utility/custom）
fn category_slug(category: Category) -> &'static str {
    match category {
        Category::Session => "session",
        Category::Model => "model",
        Category::Context => "context",
        Category::Workspace => "workspace",
        Category::Config => "config",
        Category::Task => "prompt",
        Category::Info => "info",
    }
}

/// 把 GUI 已接入、但 core 枚举列表没给出的命令补进前端下拉
///
/// 别名（/cls、/h、/? …）一并补上，与 TUI 的 Tab 补全候选池一致；同名条目以
/// core 的描述为准（那条会写明 GUI 语义），别名指向规范名。
pub(crate) fn append_gui_commands(out: &mut Vec<CommandInfo>) {
    let mut seen: HashSet<String> = out.iter().map(|c| c.name.clone()).collect();
    for spec in catalog::COMMANDS {
        if !gui_executable(spec.name) {
            continue;
        }
        push_unique(
            out,
            &mut seen,
            spec.name,
            spec.description,
            category_slug(spec.category),
        );
        for alias in spec.aliases {
            push_unique(
                out,
                &mut seen,
                alias,
                &format!("别名 → /{}", spec.name),
                category_slug(spec.category),
            );
        }
    }
}

fn push_unique(
    out: &mut Vec<CommandInfo>,
    seen: &mut HashSet<String>,
    name: &str,
    description: &str,
    category: &'static str,
) {
    if !seen.insert(name.to_string()) {
        return;
    }
    out.push(CommandInfo {
        name: name.to_string(),
        description: description.to_string(),
        category: category.to_string(),
    });
}

/// GUI 视角的 `/help`：只列 GUI 已接入的命令——下拉能看到什么，帮助里就有什么
fn gui_help_text(project_root: &str) -> String {
    let mut s =
        String::from("GUI 命令一览（斜杠命令，输入 / 触发补全；/help <命令> 查看详情）：\n");
    for category in Category::ORDER {
        let entries: Vec<&CommandSpec> = catalog::COMMANDS
            .iter()
            .filter(|spec| spec.category == category && gui_executable(spec.name))
            .collect();
        if entries.is_empty() {
            continue;
        }
        s.push_str(&format!("【{}】\n", category.label()));
        for spec in entries {
            s.push_str(&format!("  /{:<16} {}\n", spec.name, spec.description));
        }
    }
    // 枚举里有、目录里没覆盖的（提示词与工作流类），沿用 core 的端中性描述
    let extras: Vec<String> = list_commands_with_category()
        .into_iter()
        .filter(|c| catalog::canonical(&c.name).is_none())
        .map(|c| format!("  /{:<16} {}\n", c.name, c.description))
        .collect();
    if !extras.is_empty() {
        s.push_str("【提示词与工作流】\n");
        s.push_str(&extras.join(""));
    }
    let custom: Vec<String> =
        sinocode_plugins::load_all_custom_commands(std::path::Path::new(project_root))
            .into_iter()
            .map(|c| format!("  /{:<16} {}\n", c.name, c.description))
            .collect();
    if !custom.is_empty() {
        s.push_str("【项目/用户自定义命令】\n");
        s.push_str(&custom.join(""));
    }
    s.push_str("提示：本地命令在 GUI 内直接执行；提示词类命令会展开后交给模型；只给指引的命令会说明该在哪个面板或命令行里做，GUI 不代做。");
    s
}

/// 目录里有、GUI 还没接入：说清去哪用，而不是笼统的「未知命令」
fn cli_only_notice(spec: &CommandSpec) -> String {
    format!(
        "/{} 尚未接入 GUI（{}；在 CLI 里：{}）。\n用法：/{}\n命令行方式：在终端运行 sinocode，TUI 和 REPL 都支持这条命令。",
        spec.name,
        spec.category.label(),
        spec.kind.label(Surface::Tui),
        spec.usage
    )
}

/// 命令按不下去时的说明：目录里有 → 说清去哪用；完全没有 → 未知 + 近似建议
pub(crate) fn unknown_command_notice(name: &str) -> String {
    if let Some(spec) = catalog::canonical(name) {
        return cli_only_notice(spec);
    }
    let mut text = format!("未知命令 /{name}。输入 / 可查看可用命令列表（含项目自定义命令）。");
    if let Some(suggestion) = sinocode_core::slash_commands::suggest_command(name) {
        text.push_str(&format!("\n你是要输入 {suggestion} 吗？"));
    }
    text
}

/// `/help <命令>` 的 GUI 版本：命中目录就用共享详情，并补一句 GUI 的实际行为
fn command_detail(name: &str) -> String {
    if let Some(spec) = catalog::canonical(name) {
        let mut text = catalog::command_help(name, Surface::Gui).unwrap_or_default();
        // 「执行」行来自共享 kind，而 kind 描述的是 CLI/TUI 的现实：/plugins、
        // /output-style 在目录里是指引类，GUI 里却真执行。以 GUI 的实际行为重写。
        if let Some(target) = route(spec.name) {
            let gui_kind = if matches!(target, Route::Guide) {
                "GUI 内只给指引（不代做）"
            } else {
                "GUI 本地执行（不进模型上下文）"
            };
            if let Some(start) = text.find("\n执行：") {
                let end = text[start + 1..]
                    .find('\n')
                    .map(|offset| start + 1 + offset)
                    .unwrap_or(text.len());
                text.replace_range(start..end, &format!("\n执行：{gui_kind}"));
            }
        }
        // 指引类命令确实「能用」，但它不替你做这件事。说成「可直接使用」会让
        // 用户在 GUI 里等一个永远不会发生的登录/导入。
        text.push_str(if matches!(route(spec.name), Some(Route::Guide)) {
            "\n状态：GUI 只给指引——运行它会说清该在哪个面板或命令行里做，不代做。"
        } else if route(spec.name) == Some(Route::Thoughts) || gui_executable(spec.name) {
            "\n状态：GUI 已接入，可直接使用。"
        } else {
            "\n状态：GUI 端未接入，请在 CLI/TUI 中使用。"
        });
        return text;
    }
    // 枚举里的提示词/工作流命令：core 已经带了端中性的描述
    if let Some((cmd, _)) = SlashCommand::parse(&format!("/{name}")) {
        if !matches!(cmd, SlashCommand::Custom(_)) {
            let desc = list_commands_with_category()
                .into_iter()
                .find(|c| c.name == cmd.name())
                .map(|c| c.description)
                .unwrap_or_else(|| "展开为提示词交给模型".to_string());
            return format!(
                "/{} — {}\n执行：GUI 本地执行或展开为提示词，详见 /help。",
                cmd.name(),
                desc
            );
        }
    }
    unknown_command_notice(name)
}

/// 目录命令的 GUI 分发入口。调用方只在 `SlashCommand` 枚举不认识该名字时进入。
///
/// 入参 `state: &Arc<AppState>`：Tauri 命令侧解引用 `State` 后传入；
/// 内部触发侧直接持有 `Arc`。行为与 `State` 版本完全一致（经 `Deref` 解包）。
pub(crate) async fn dispatch(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    name: &str,
    args: &str,
) -> Outcome {
    let state_arc = state.clone();
    let Some(target) = routed(name) else {
        // 未接入的名字交回调用方：项目自定义命令文件优先，都没有才说「去哪用」
        return Outcome::Continue;
    };
    let notice = match target {
        Route::Help => {
            let project_root = crate::commands::util::get_project_root(&state_arc).await;
            if args.trim().is_empty() {
                gui_help_text(&project_root)
            } else {
                command_detail(args.trim())
            }
        }
        Route::Sessions => sessions_text(state_arc.clone(), args).await,
        Route::Session => session_text(state_arc.clone()).await,
        Route::Checkpoints => checkpoints_text(state_arc.clone()).await,
        Route::Tree => tree_text(state_arc.clone()).await,
        Route::Name => rename_text(state_arc.clone(), app, args).await,
        Route::Resume => return resume(&state_arc, app, session_id, args).await,
        Route::Fork => return fork_text(state_arc.clone(), app, session_id).await,
        Route::New => {
            send_ui(app, "new-session", None, None);
            "🆕 已新建对话。原会话仍在磁盘上，用 /sessions 找回。".to_string()
        }
        Route::Model => return model_action(state_arc.clone(), app, session_id, args).await,
        Route::Models => {
            send_ui(app, "open-model-menu", None, None);
            "🧭 已打开模型选择器；也可以直接 /model <模型名> 切换。".to_string()
        }
        Route::Provider => provider_text(state_arc.clone()).await,
        Route::Think => return think_action(state_arc.clone(), app, session_id, args).await,
        Route::Effort(level) => {
            return apply_effort(state_arc.clone(), app, session_id, level).await
        }
        Route::Context => context_text(&state_arc).await,
        Route::Find => {
            // 正文只在对话面板里有实例（滚动位置、渲染后的条目都在前端），
            // 后端翻事件流找不到用户此刻看到的那条消息，所以交给前端跳转。
            let keyword = args.trim();
            if keyword.is_empty() {
                "用法：/find <关键词>\n在当前对话里查找并跳到第一条命中。".to_string()
            } else {
                send_ui(app, "find-in-chat", None, Some(keyword));
                format!("🔎 已在当前对话中查找「{keyword}」。")
            }
        }
        Route::Diff => diff_text(state_arc.clone()).await,
        Route::ToolsAudit => tools_audit_text(state_arc.clone()),
        Route::Doctor => doctor_text(state_arc.clone()).await,
        Route::History => history_text(state_arc.clone(), args).await,
        Route::Changelog => changelog_text(state_arc.clone()).await,
        Route::Trust => return trust_action(state_arc.clone(), app, session_id, args, false).await,
        Route::Untrust => {
            return trust_action(state_arc.clone(), app, session_id, args, true).await
        }
        Route::Permissions => {
            return permissions_action(state_arc.clone(), app, session_id, args).await
        }
        Route::Sandbox => return sandbox_action(state_arc.clone(), app, session_id, args).await,
        Route::AddDir => add_dir_text(state_arc.clone(), args).await,
        Route::Mcp => return mcp_action(state_arc.clone(), app, session_id).await,
        Route::Hooks => return hooks_action(state_arc.clone(), app, session_id).await,
        Route::Agents => agents_text(state_arc.clone()).await,
        Route::Config => return config_action(state_arc.clone(), app, session_id, args).await,
        Route::Theme => {
            // 主题的真相在前端（ThemeContext 决定渲染并记进 localStorage），
            // 后端自己算一份"下一个主题"就会和状态栏按钮各切各的。
            send_ui(app, "toggle-theme", None, None);
            "🌓 已切换界面主题（深色 → 浅色 → 高对比度循环，和状态栏的主题按钮同一个开关）。"
                .to_string()
        }
        Route::Hotkeys => {
            send_ui(app, "open-command-palette", None, None);
            hotkeys_text()
        }
        Route::Thoughts => {
            // `/thoughts` 与 Ctrl+T / TUI 同源：折叠/展开思考内容（只影响展示）。
            // 真相在前端（ChatPanel 的 hideThinking 状态），后端只把动作送过去。
            send_ui(app, "toggle-thinking", None, None);
            "🧠 已切换思考内容显示（与 Ctrl+T 同源）。".to_string()
        }
        Route::Copy => {
            // 复制走前端：剪贴板 API 只在 WebView 里有，正文也在前端渲染着。
            send_ui(app, "copy-last-reply", None, None);
            "📋 已请求复制最近一条助手回复（没有可复制内容时界面会提示）。".to_string()
        }
        Route::Plan => return plan_action(state_arc.clone(), app, session_id).await,
        Route::ShowPlan => showplan_text(state_arc.clone()).await,
        Route::Approve => return approval_action(state_arc.clone(), app, session_id, true).await,
        Route::Reject => return approval_action(state_arc.clone(), app, session_id, false).await,
        Route::Plugins => return plugins_action(state_arc.clone(), app, session_id, args).await,
        Route::TaskGraph => {
            send_ui_value(app, "open-panel", "task-graph");
            task_graph_text(state_arc.clone(), session_id).await
        }
        Route::Schedule => {
            send_ui_value(app, "open-panel", "schedule");
            schedule_text(state_arc.clone())
        }
        Route::Skills => skills_text(state_arc.clone()).await,
        Route::Preview => preview_text(&state_arc, args).await,
        Route::Recap => return recap_action(state_arc.clone(), app, session_id).await,
        Route::OutputStyle => {
            return output_style_action(state_arc.clone(), app, session_id, args).await
        }
        Route::Guide => gui_guidance_text(canonical_name(name), args),
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

/// 会话按更新时间倒序（`/resume <序号>` 与列表必须同一套顺序，否则序号指向别的会话）
async fn sorted_sessions(state: &Arc<AppState>) -> Vec<crate::dto::SessionMetadataFront> {
    let mut items = crate::commands::session::list_sessions_impl(state)
        .await
        .unwrap_or_default();
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
}

/// `/sessions [关键词]`：不带参数列本项目，带关键词跨项目按标题/ID 搜索
async fn sessions_text(state: Arc<AppState>, args: &str) -> String {
    let keyword = args.trim();
    let (items, scope) = if keyword.is_empty() {
        (sorted_sessions(&state).await, "本项目")
    } else {
        match crate::commands::session::search_sessions_impl(&state, keyword.to_string()).await {
            Ok(v) => (v, "匹配关键词"),
            Err(e) => return format!("❌ 搜索会话失败：{e}"),
        }
    };
    if items.is_empty() {
        return if keyword.is_empty() {
            "🗂 本项目还没有已保存的会话。发一条消息或 /save 后即可出现在这里。".to_string()
        } else {
            format!("🗂 没有标题或 ID 匹配「{keyword}」的会话。")
        };
    }
    let mut s = format!(
        "🗂 会话（{scope}，共 {} 条，最多显示 15 条）：\n",
        items.len()
    );
    for (i, m) in items.iter().take(15).enumerate() {
        s.push_str(&format!(
            "{}. {} — {} 条 · {} · {}（ID {}）\n",
            i + 1,
            m.title.clone().unwrap_or_else(|| "（未命名）".to_string()),
            m.message_count,
            m.model,
            short_time(&m.updated_at),
            m.id
        ));
    }
    s.push_str("\n用 /resume <序号|ID 前缀> 载入，例如 /resume 2。");
    s
}

/// `/session`：当前会话的状态卡
async fn session_text(state: Arc<AppState>) -> String {
    let id = state.current_session_id.read().await.clone();
    let meta = state.current_session_meta.read().await.clone();
    let count = state.current_messages.read().await.len();
    let model = state.config.read().await.general.default_model.clone();
    let root = crate::commands::util::get_project_root(&state).await;
    let compactions = state
        .context_snapshot
        .read()
        .await
        .as_ref()
        .map(|s| s.compaction_count)
        .unwrap_or(0);
    match id {
        None => format!(
            "📄 当前会话尚未落盘（还没有 ID）。\n消息 {count} 条 · 模型 {model}\n项目：{root}\n输入 /save 或发一条消息即可保存。"
        ),
        Some(id) => {
            let title = meta
                .as_ref()
                .and_then(|m| m.title.clone())
                .unwrap_or_else(|| "（未命名）".to_string());
            let parent = meta
                .as_ref()
                .and_then(|m| m.parent_session_id.clone())
                .map(|p| format!("\n源会话：{p}"))
                .unwrap_or_default();
            format!(
                "📄 当前会话\n标题：{title}\nID：{id}\n消息：{count} 条\n模型：{model}\n项目：{root}\n上下文压缩次数：{compactions}{parent}"
            )
        }
    }
}

/// `/checkpoints`：与 `/rewind list` 共用同一份清单文本，两处说法不会分叉
pub(crate) async fn checkpoints_text(state: Arc<AppState>) -> String {
    let cb = state.checkpoint_callback.read().await.clone();
    let Some(cb) = cb else {
        return "检查点管理器未初始化。".to_string();
    };
    let cps = cb.manager().list_checkpoints();
    if cps.is_empty() {
        return "📜 暂无检查点。".to_string();
    }
    let mut t = String::from("📜 可用检查点（最新在前）：\n");
    for (i, cp) in cps.iter().rev().take(10).enumerate() {
        t.push_str(&format!(
            "{}. [{}] {}（{}）\n",
            i + 1,
            cp.id,
            cp.description,
            cp.created_at.format("%m-%d %H:%M")
        ));
    }
    t.push_str("\n输入 /rewind 回滚到最近一个检查点。");
    t
}

/// `/tree`：往上追父会话、往下列分支，看清这个会话是从哪条支线来的
async fn tree_text(state: Arc<AppState>) -> String {
    let Some(current) = state.current_session_id.read().await.clone() else {
        return "当前会话还没有落盘，没有分支关系可显示。用 /save 保存后再看。".to_string();
    };
    let mut line = String::new();
    let mut ancestors: Vec<String> = Vec::new();
    let mut cursor = state
        .session_store
        .load(&current)
        .await
        .ok()
        .and_then(|d| d.parent_session_id);
    // 只追 10 层：环形引用或很深的分支链不至于把命令卡住
    while let Some(parent) = cursor {
        if ancestors.len() >= 10 || ancestors.contains(&parent) {
            ancestors.push("…（更早的层级已省略）".to_string());
            break;
        }
        ancestors.push(parent.clone());
        cursor = state
            .session_store
            .load(&parent)
            .await
            .ok()
            .and_then(|d| d.parent_session_id);
    }
    for (depth, a) in ancestors.iter().rev().enumerate() {
        line.push_str(&format!("{}├─ {a}\n", "  ".repeat(depth)));
    }
    let prefix = "  ".repeat(ancestors.len());
    line.push_str(&format!("{prefix}▶ {current}（当前）\n"));
    match state.session_store.children_of(&current).await {
        Ok(children) if children.is_empty() => {
            line.push_str(&format!("{prefix}   （没有分支会话）"))
        }
        Ok(children) => {
            for c in children.iter().take(20) {
                line.push_str(&format!(
                    "{prefix}└─ {} {}（{} 条）\n",
                    c.id,
                    c.title.clone().unwrap_or_default(),
                    c.message_count
                ));
            }
        }
        Err(e) => line.push_str(&format!("{prefix}   读取分支失败：{e}")),
    }
    format!("🌳 会话谱系\n{line}")
}

/// `/resume [序号|ID 前缀|last]`：不带参数打开会话历史面板，由前端完成切换
async fn resume(
    state: &Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let token = args.trim();
    if token.is_empty() {
        send_ui(app, "open-history", None, None);
        emit_system_event(
            app,
            session_id,
            "🗂 已打开会话历史面板，点选任意一条即在新标签载入。\n也可以用 /resume <序号|ID 前缀> 直接载入。"
                .to_string(),
        );
        return Outcome::Handled;
    }
    let items = sorted_sessions(state).await;
    let mut target = resolve_session(token, &items);
    if target.is_none() {
        // 本项目列表里没有 → 当成全局 ID 再试一次（跨项目恢复）
        if let Ok(Some(_)) = state.session_store.load_existing(token).await {
            target = Some(token.to_string());
        }
    }
    match target {
        Some(id) => {
            send_ui(app, "resume-session", Some(&id), None);
            emit_system_event(app, session_id, format!("↩️ 正在载入会话 {id}…"));
        }
        None => emit_system_event(
            app,
            session_id,
            format!("❌ 找不到会话「{token}」。用 /sessions 查看列表（序号或 ID 前缀都可以）。"),
        ),
    }
    Outcome::Handled
}

/// 序号 / `last` / ID 前缀 → 会话 ID。前缀有歧义时不猜，让用户补全。
fn resolve_session(token: &str, items: &[crate::dto::SessionMetadataFront]) -> Option<String> {
    let lowered = token.to_lowercase();
    if lowered == "last" {
        return items.first().map(|m| m.id.clone());
    }
    if let Ok(n) = lowered.parse::<usize>() {
        return if n >= 1 {
            items.get(n - 1).map(|m| m.id.clone())
        } else {
            None
        };
    }
    let exact = items.iter().find(|m| m.id.to_lowercase() == lowered);
    if let Some(m) = exact {
        return Some(m.id.clone());
    }
    let mut hits = items
        .iter()
        .filter(|m| m.id.to_lowercase().starts_with(&lowered));
    let first = hits.next()?.id.clone();
    if hits.next().is_some() {
        None
    } else {
        Some(first)
    }
}

/// `/fork`：分支出新会话后交给前端打开新标签（后端自己切会让标签栏停在源会话）
async fn fork_text(state: Arc<AppState>, app: &tauri::AppHandle, session_id: &str) -> Outcome {
    let Some(source) = state.current_session_id.read().await.clone() else {
        emit_system_event(
            app,
            session_id,
            "❌ 当前会话还没保存，先 /save 或发一条消息再分支。".to_string(),
        );
        return Outcome::Handled;
    };
    match crate::commands::session::branch_session_impl(&state, source.clone()).await {
        Ok(new_id) => {
            send_ui(app, "resume-session", Some(&new_id), None);
            emit_system_event(
                app,
                session_id,
                format!("🌿 已从 {source} 分支出新会话 {new_id}，正在打开。"),
            );
        }
        Err(e) => emit_system_event(app, session_id, format!("❌ 分支失败：{e}")),
    }
    Outcome::Handled
}

/// `/name <标题>`：改写会话文件里的标题，并让前端标签同步显示
async fn rename_text(state: Arc<AppState>, app: &tauri::AppHandle, args: &str) -> String {
    let title = args.trim();
    if title.is_empty() {
        return "用法：/name <会话标题>".to_string();
    }
    let Some(id) = state.current_session_id.read().await.clone() else {
        return "❌ 当前会话还没保存，先 /save 或发一条消息再命名。".to_string();
    };
    // 与 send_message 抢同一把锁：运行中用磁盘上的旧正文回写会把在途消息抹掉
    let Ok(_guard) = state.send_lock.try_lock() else {
        return "❌ 正在处理请求，稍后再改名。".to_string();
    };
    let mut data = match state.session_store.load(&id).await {
        Ok(d) => d,
        Err(e) => return format!("❌ 读取会话失败：{e}"),
    };
    data.title = Some(title.to_string());
    if let Err(e) = state.session_store.save_data(&data).await {
        return format!("❌ 保存失败：{e}");
    }
    if let Some(meta) = state.current_session_meta.write().await.as_mut() {
        meta.title = Some(title.to_string());
    }
    // 任务栏窗口名同步为新会话名
    state.sync_session_window_title(Some(title));
    send_ui(app, "rename-session", Some(&id), Some(title));
    format!("✏️ 会话已命名为「{title}」。")
}

/// `/model [模型名]`：无参打开选择器；带参先在后端校验，再交给前端落地。
///
/// 切换动作留在前端做：选中值的形态（`provider/model`）、持久化 default_model +
/// default_provider、以及下拉高亮都由同一段逻辑负责，后端另写一份必然分叉。
async fn model_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let raw = args.trim();
    if raw.is_empty() {
        send_ui(app, "open-model-menu", None, None);
        emit_system_event(
            app,
            session_id,
            "🧭 已打开模型选择器；也可以直接 /model <模型名> 切换。".to_string(),
        );
        return Outcome::Handled;
    }
    let models = crate::commands::config::list_available_models_impl(&state)
        .await
        .unwrap_or_default();
    match resolve_model(raw, &models) {
        ModelMatch::Found(name) => {
            send_ui(app, "set-model", None, Some(&name));
            emit_system_event(
                app,
                session_id,
                format!("🧭 正在把模型切到「{name}」，下一条消息生效。"),
            );
        }
        ModelMatch::Ambiguous(hits) => emit_system_event(
            app,
            session_id,
            format!(
                "⚠️ 「{raw}」在多个提供商下同名：{}。请用完整写法 /model 提供商/{raw}。",
                hits.join("、")
            ),
        ),
        ModelMatch::Missing => emit_system_event(
            app,
            session_id,
            format!(
                "❌ 模型「{raw}」不在当前可用列表里。\n可用（最多列 12 个）：{}\n/models 可打开选择器逐个看。",
                if models.is_empty() {
                    "（没有已配置的提供商）".to_string()
                } else {
                    models.iter().take(12).cloned().collect::<Vec<_>>().join("、")
                }
            ),
        ),
    }
    Outcome::Handled
}

/// 模型名匹配结果
enum ModelMatch {
    /// 命中唯一模型，值即应当写入配置的选中值
    Found(String),
    /// 裸名在多个提供商下都有
    Ambiguous(Vec<String>),
    /// 一个都没命中
    Missing,
}

fn resolve_model(raw: &str, models: &[String]) -> ModelMatch {
    let lowered = raw.to_lowercase();
    if models.iter().any(|m| *m == raw) {
        return ModelMatch::Found(raw.to_string());
    }
    let hits: Vec<String> = models
        .iter()
        .filter(|m| {
            let bare = m.rsplit('/').next().unwrap_or(m);
            m.to_lowercase() == lowered || bare.to_lowercase() == lowered
        })
        .cloned()
        .collect();
    match hits.len() {
        0 => ModelMatch::Missing,
        1 => ModelMatch::Found(hits[0].clone()),
        _ => ModelMatch::Ambiguous(hits),
    }
}

/// `/think [级别]`：无参回显当前档位，带参写入（状态栏随后端重新读取）
async fn think_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let level = args.trim();
    if level.is_empty() {
        let current = format!("{:?}", *state.effort_level.read().await);
        emit_system_event(
            app,
            session_id,
            format!(
                "当前推理强度：{current}\n用法：/think <none|low|medium|high|xhigh>\n快捷：/fast /normal /high /ultra"
            ),
        );
        return Outcome::Handled;
    }
    apply_effort(state, app, session_id, level).await
}

/// 写入推理强度：唯一写入口仍是 `effort::set_effort_level`（含落盘与预算换算），
/// 这里只负责回显，避免第二套持久化。
///
/// v1.0.597：状态栏的「思考」控件已移除，不再需要 `effort-changed` 回读通知；
/// 事件仍保留（其它订阅方可能依赖），但前端不再有监听者。
async fn apply_effort(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    level: &str,
) -> Outcome {
    match crate::commands::effort::set_effort_level_impl(&state, level.to_string()).await {
        Ok(display) => {
            // v1.0.596：不再发 `effort-changed` —— 状态栏的「思考」选择器已随
            // 「改为按任务难度自动定档」一并移除，前端没有任何监听分支。
            // 保留事件会让 `slashUiBridge.test.ts`（逐条校验后端动作都有前端监听）
            // 失败，也正是这条测试要防的「发了没人接」。
            emit_system_event(
                app,
                session_id,
                format!("🧠 推理强度已设为 {display}，下一条消息生效。"),
            );
        }
        Err(e) => emit_system_event(
            app,
            session_id,
            format!(
                "❌ {e}。可选档位：auto（按任务难度自动）/ none / low / medium / high / xhigh。"
            ),
        ),
    }
    Outcome::Handled
}

/// `/provider`：当前提供商与能力
async fn provider_text(state: Arc<AppState>) -> String {
    let (model, provider_name) = {
        let config = state.config.read().await;
        (
            config.general.default_model.clone(),
            config.general.default_provider.clone(),
        )
    };
    let Some(provider) = state.get_default_provider().await else {
        return format!(
            "🔌 未配置可用提供商（default_provider={:?}，default_model={:?}）。\n在设置面板填好 API Key 后再试。",
            provider_name, model
        );
    };
    let cfg = provider.config();
    format!(
        "🔌 提供商\n名称：{provider_name}\n类型：{:?}\n默认模型：{}\n端点：{}\n上下文窗口：{}\n最大输出：{}\n能力：工具={} 图像={} Prompt Cache={} 扩展思考={} 推理强度={}",
        provider.provider_type(),
        if cfg.default_model.is_empty() { &model } else { &cfg.default_model },
        cfg.base_url,
        cfg.max_context_window,
        provider.max_output_tokens(),
        cfg.supports_tools,
        cfg.supports_images,
        cfg.supports_prompt_caching,
        cfg.supports_extended_thinking,
        provider.supports_reasoning_effort(),
    )
}

/// 工具定义的序列化字符数（估算口径与 TUI 一致：约 3 字符 1 token）
/// 工具定义（name/description/parameters）的 token 估算，与 `TokenCounter` 同口径
fn tool_definition_tokens(state: &Arc<AppState>) -> Vec<(String, usize)> {
    state
        .executor
        .registry()
        .all()
        .iter()
        .map(|tool| {
            let json = serde_json::to_string(&serde_json::json!({
                "name": tool.name.clone(),
                "description": tool.description.clone(),
                "parameters": tool.parameters.clone(),
            }))
            .unwrap_or_default();
            (
                tool.name.clone(),
                sinocode_core::TokenCounter::count_tokens(&json),
            )
        })
        .collect()
}

/// `/context`：估算上下文占用与剩余空间
async fn context_text(state: &Arc<AppState>) -> String {
    let messages = state.current_messages.read().await.clone();
    let measurement = sinocode_core::token_counter::measure_context(&messages, None, 0);
    let tools = tool_definition_tokens(state);
    let tool_tokens: usize = tools.iter().map(|(_, tokens)| *tokens).sum();
    // GUI 的 current_messages 只有聊天历史，没有系统提示/usage 锚点，所以这里
    // 明确标注口径：消息词法 + 工具 schema，仍不含系统提示。CLI 侧的 /context
    // 走 AgentLoop::measure_context（带锚点 + 头部注入段），两者数字不必相等。
    let estimate = measurement.total;
    let request_estimate = estimate.saturating_add(tool_tokens);
    let window = match state.get_default_provider().await {
        Some(provider) => provider.config().max_context_window,
        None => 0,
    };
    let compactions = state
        .context_snapshot
        .read()
        .await
        .as_ref()
        .map(|s| s.compaction_count)
        .unwrap_or(0);
    let mut s = format!(
        "📊 上下文估算（消息词法 + 工具定义，不含系统提示）\n  消息数：{}\n  消息估算 Token：{estimate}\n  工具定义估算：{tool_tokens} Token（{} 个工具）\n  合计估算：{request_estimate}\n  上下文窗口：{}\n",
        messages.len(),
        tools.len(),
        if window == 0 { "未知".to_string() } else { window.to_string() }
    );
    if window > 0 {
        let used = request_estimate as f64 / window as f64 * 100.0;
        s.push_str(&format!(
            "  估算占用：{used:.1}%（不含系统提示）\n  剩余约：{}\n",
            window.saturating_sub(request_estimate)
        ));
    }
    s.push_str(&format!(
        "  已压缩次数：{compactions}\n提示：/compact 让模型压缩上下文；Token 记账见 /cost。"
    ));
    s
}

/// `/status`：模型、模式、会话、Token 与项目根
///
/// `chat.rs` 的 `SlashCommand::Progress` 臂也调它：`/status` 这个名字在 core 枚举里
/// 是提示词类命令，分发器只会收到枚举不认识的名字，所以那条臂才是 GUI 的实际入口。
pub(crate) async fn status_text(state: Arc<AppState>) -> String {
    let (model, provider_name) = {
        let config = state.config.read().await;
        (
            config.general.default_model.clone(),
            config.general.default_provider.clone(),
        )
    };
    let effort = format!("{:?}", *state.effort_level.read().await);
    let mode = state
        .mode_state
        .read()
        .await
        .current
        .display_name()
        .to_string();
    let messages = state.current_messages.read().await.len();
    let tool_count = state.executor.registry().all().len();
    let window = match state.get_default_provider().await {
        Some(provider) => provider.config().max_context_window,
        None => 0,
    };
    let session = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_else(|| "(未保存)".to_string());
    let root = crate::commands::util::get_project_root(&state).await;
    format!(
        "📡 状态\n  模型：{model}\n  提供商：{provider_name}\n  推理强度：{effort}\n  模式：{mode}\n  消息数：{messages}\n  工具数：{tool_count}\n  上下文窗口：{}\n  会话：{session}\n  项目：{root}\n提示：Token 与费用见 /cost，上下文占用见 /context。",
        if window == 0 { "未知".to_string() } else { window.to_string() }
    )
}

/// `/diff`：工作区变更摘要（完整 diff 在「变更」面板里看）
async fn diff_text(state: Arc<AppState>) -> String {
    let dir = crate::commands::util::get_project_root(&state).await;
    let mut s = String::from("🗂 工作区变更\n");
    match git_text(&dir, &["status", "--short"]).await {
        Ok(text) if !text.trim().is_empty() => {
            s.push_str("【git status --short】\n");
            s.push_str(&truncate(&text, 4000));
            s.push('\n');
        }
        Ok(_) => s.push_str("  git status：干净\n"),
        Err(e) => s.push_str(&format!("  git status 失败：{e}\n")),
    }
    match git_text(&dir, &["diff", "--stat"]).await {
        Ok(text) if !text.trim().is_empty() => {
            s.push_str("【git diff --stat】\n");
            s.push_str(&truncate(&text, 4000));
        }
        Ok(_) => s.push_str("  git diff：无未暂存改动"),
        Err(e) => s.push_str(&format!("  git diff 失败：{e}")),
    }
    s.push_str("\n提示：逐文件行级 diff 在「变更」面板里看。");
    s
}

/// 在项目根跑一条只读 git 命令，返回 stdout；失败时把 stderr 当错误文本带回
async fn git_text(dir: &str, args: &[&str]) -> Result<String, String> {
    let output = crate::commands::git::git_command()
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(crate::decode_terminal_output(&output.stdout))
    } else {
        Err(crate::decode_terminal_output(&output.stderr))
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut s: String = text.chars().take(max_chars).collect();
    s.push_str("\n…（已截断）");
    s
}

/// `/tools-audit`：估算工具定义占用的上下文 Token
fn tools_audit_text(state: Arc<AppState>) -> String {
    let mut rows: Vec<(String, usize)> = tool_definition_tokens(&state);
    rows.sort_by_key(|row| std::cmp::Reverse(row.1));
    let total: usize = rows.iter().map(|(_, tokens)| *tokens).sum();
    let mut s = format!(
        "🧰 工具定义 Token 估算（共 {} 个，约 {} Token）：\n",
        rows.len(),
        total
    );
    for (name, tokens) in rows.iter().take(25) {
        s.push_str(&format!("  {name:<28} ~{tokens}\n"));
    }
    if rows.len() > 25 {
        s.push_str(&format!("  … 还有 {} 个\n", rows.len() - 25));
    }
    s.push_str("提示：工具定义每轮都会发送；精简 MCP/工具可降低固定开销。");
    s
}

/// `/doctor`：复用与设置页同一个连接检查，不另起一套判定
async fn doctor_text(state: Arc<AppState>) -> String {
    let version = crate::commands::config::get_version();
    match crate::commands::chat::health_check_impl(state.clone(), None).await {
        Ok(result) => {
            let head = if result.connected {
                format!(
                    "🩺 连接正常（{} / {}）",
                    version,
                    result.provider.unwrap_or_default()
                )
            } else {
                format!(
                    "🩺 连接不可用（{version}）：{}",
                    result.error.unwrap_or_else(|| "未知原因".to_string())
                )
            };
            format!(
                "{head}\n模型：{}\n其余自检项（hooks、MCP、工作区信任）在设置面板对应标签里看。",
                result.model.unwrap_or_else(|| "(未指定)".to_string())
            )
        }
        Err(e) => format!("🩺 自检失败（{version}）：{e}"),
    }
}

/// `/history [条数]`：本会话的用户输入。
///
/// TUI 的同名命令读的是 `tui_history.json`（行编辑历史），GUI 没有这份状态；
/// 这里给的是当前会话里的输入历史，并在文案里说明差别，不让用户以为丢了记录。
async fn history_text(state: Arc<AppState>, args: &str) -> String {
    let limit = args.trim().parse::<usize>().unwrap_or(20).clamp(1, 100);
    let messages = state.current_messages.read().await;
    let inputs: Vec<String> = messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_text())
        .filter(|text| !text.trim().is_empty())
        .collect();
    if inputs.is_empty() {
        return "🕘 当前会话还没有用户输入。".to_string();
    }
    let total = inputs.len();
    let mut s = format!(
        "🕘 本会话输入历史（共 {total} 条，显示最近 {} 条）：\n",
        total.min(limit)
    );
    for (index, entry) in inputs.iter().enumerate().skip(total.saturating_sub(limit)) {
        let one_line = entry.replace('\n', " ⏎ ");
        s.push_str(&format!(
            "  {:>4}. {}\n",
            index + 1,
            truncate(&one_line, 160)
        ));
    }
    s.push_str("说明：GUI 不共享 TUI 的行编辑历史（tui_history.json）。");
    s
}

/// `/changelog`：读项目根的 CHANGELOG.md（与 TUI 同源，取前 20 行）
async fn changelog_text(state: Arc<AppState>) -> String {
    let version = crate::commands::config::get_version();
    let root = crate::commands::util::get_project_root(&state).await;
    let path = std::path::Path::new(&root).join("CHANGELOG.md");
    let mut s = format!("📜 SinoCode GUI {version}\n");
    // G5: 同步磁盘读移入 spawn_blocking（path 先 clone 成 owned）；
    // JoinError 按读取失败处理，与原 Err 分支同样回退
    let read_path = path.clone();
    match tokio::task::spawn_blocking(move || std::fs::read_to_string(&read_path)).await {
        Ok(Ok(text)) => {
            s.push_str(&format!("更新日志：{}\n最近条目：\n", path.display()));
            for line in text.lines().take(20) {
                s.push_str(&format!("  {line}\n"));
            }
            s = s.trim_end().to_string();
        }
        Ok(Err(_)) | Err(_) => s.push_str("当前项目里没有 CHANGELOG.md。"),
    }
    s
}

// ── 工作区与安全 ──────────────────────────────────────────────

/// 设置页标签 id，与 `gui/src/components/Settings.tsx` 的 `TabId` 同名。
/// 前端只认名单内的值（名单外的停在当前标签），守卫测试再挡住拼错的常量。
const SETTINGS_TAB_SECURITY: &str = "security";
const SETTINGS_TAB_MCP: &str = "mcp";
const SETTINGS_TAB_HOOKS: &str = "hooks";
const SETTINGS_TAB_MODEL: &str = "model";

/// 让前端把设置页打开并停在指定标签上
fn open_settings(app: &tauri::AppHandle, tab: &str) {
    send_ui_value(app, "open-settings-tab", tab);
}

/// `/trust` 想做的三件事：看状态、授予、撤销
enum TrustOp {
    Status,
    Grant,
    Revoke,
}

/// `/trust [status|off]` 与 `/untrust`
///
/// 授予/撤销复用设置页与信任门那两条命令（写完会热重载插件运行时），
/// 不在这里另起一套信任存储，否则设置页读到的还是旧值。
async fn trust_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
    untrust: bool,
) -> Outcome {
    let root = crate::commands::util::get_project_root(&state).await;
    let arg = args.trim().to_lowercase();
    let op = if untrust || arg == "off" || arg == "untrust" {
        TrustOp::Revoke
    } else if arg.is_empty() || arg == "status" {
        TrustOp::Status
    } else {
        TrustOp::Grant
    };
    let notice = match op {
        TrustOp::Status => {
            let status = sinocode_core::workspace_trust_status(std::path::Path::new(&root));
            let hint = if status == sinocode_core::TrustStatus::Trusted {
                "项目内 hooks / 扩展 / MCP 会加载。"
            } else {
                "未信任：只加载全局资源。用 /trust 授予，/trust off 撤销。"
            };
            format!("🛡 工作区：{root}\n信任状态：{status}\n{hint}")
        }
        TrustOp::Grant => match crate::commands::plugins::trust_current_workspace_impl(&state).await
        {
            Ok(()) => format!(
                "🛡 已信任工作区：{root}\n项目内 hooks / 扩展 / MCP 已热重载生效；项目级 config.toml 属启动期配置，需下次启动应用。"
            ),
            Err(e) => format!("❌ 信任失败：{e}"),
        },
        TrustOp::Revoke => {
            match crate::commands::plugins::untrust_current_workspace_impl(&state).await {
                Ok(()) => format!(
                    "🛡 已撤销工作区信任：{root}\n项目内 hooks / 扩展 / MCP 已卸载，只保留全局资源。"
                ),
                Err(e) => format!("❌ 撤销信任失败：{e}"),
            }
        }
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

const PERMISSIONS_USAGE: &str = "用法：\n  /permissions                                  当前权限与「始终允许」列表\n  /permissions mode <strict|recommended|relaxed|full>  切换权限模式\n  /permissions add allow <规则>                       加入本项目「始终允许」\n  /permissions remove allow <规则>\n  /permissions clear [allow]\n  （deny/ask 只写在 CLI/TUI 的 permissions.json，GUI 执行链不读那份）\n  /permissions tool <工具名> [auto|confirm|deny|clear]  per-tool 策略\n  /permissions whitelist [add|remove|clear] <命令>       命令白名单";

/// GUI 侧的权限只有两个真实存储：
/// - `config.toml`：权限模式、per-tool 策略、命令白名单（设置页同一份，写下去即热生效）
/// - `approval_rules.json`：沙箱「始终允许」命令（按项目隔离）
///
/// TUI/REPL 的 allow/deny/ask 列表在 `~/.sinocode/permissions.json`，GUI 的执行链
/// 不读那一份，所以 `deny` / `ask` 在这里只说清去哪改，不谎称已经拦住了。
async fn permissions_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let parts: Vec<&str> = args.splitn(3, ' ').collect();
    let sub = parts
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("list");
    let second = parts.get(1).copied().unwrap_or("").trim();
    let third = parts.get(2).copied().unwrap_or("").trim();
    let notice = match sub {
        "list" | "show" => {
            open_settings(app, SETTINGS_TAB_SECURITY);
            permissions_text(state.clone()).await
        }
        "mode" => set_permission_mode(state.clone(), second).await,
        "add" | "remove" => {
            if third.is_empty() {
                format!(
                    "用法：/permissions {sub} allow <规则>\n示例：/permissions {sub} allow git status\nGUI 这侧写得动的只有 allow（本项目「始终允许」）；deny/ask 只在 CLI/TUI 的 permissions.json 里生效。\n{PERMISSIONS_USAGE}"
                )
            } else if matches!(second, "deny" | "ask") {
                cli_side_rules_notice(second, third)
            } else if second != "allow" {
                format!(
                    "未知列表：{second}\nGUI 这侧写得动的是 allow（本项目的「始终允许」）；deny/ask 只存在于 CLI/TUI 的 permissions.json。\n{PERMISSIONS_USAGE}"
                )
            } else {
                edit_approval_rule(state.clone(), sub == "add", third).await
            }
        }
        "clear" => {
            if matches!(second, "deny" | "ask") {
                cli_side_rules_notice(second, "*")
            } else {
                clear_approval_rules(state.clone(), second).await
            }
        }
        "tool" => edit_tool_permission(state.clone(), second, third).await,
        "whitelist" => edit_command_whitelist(state.clone(), second, third).await,
        other => format!("未知子命令：permissions {other}\n{PERMISSIONS_USAGE}"),
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

/// deny/ask 列表：GUI 不读 `permissions.json`，说清去哪改，别给假承诺
fn cli_side_rules_notice(list_name: &str, rule: &str) -> String {
    format!(
        "⚠️ GUI 的执行链不读 ~/.sinocode/permissions.json 里的 {list_name} 列表（那条通道只有 CLI/TUI 生效）。\n这条 {list_name} 操作（规则「{rule}」）不会改变 GUI 的执行行为，这里也不会替你写它。\n可以做的：/permissions tool <工具名> deny 拦整个工具，/permissions whitelist 限制可执行命令，或在终端里改 {list_name} 列表。"
    )
}

/// `/permissions` 现状：模式 + 「始终允许」+ per-tool 策略 + 白名单 + 沙箱开关
async fn permissions_text(state: Arc<AppState>) -> String {
    let (mode, tools, allowed, strict, network) = {
        let config = state.config.read().await;
        (
            config.agent.permission_mode.clone(),
            config
                .agent
                .tool_permissions
                .iter()
                .map(|(name, policy)| format!("{name}={}", policy_label(policy)))
                .collect::<Vec<String>>(),
            config.general.allowed_commands.clone(),
            config.sandbox.strict_mode,
            config.sandbox.network_enabled,
        )
    };
    let rules = state
        .sandbox_guard
        .read()
        .await
        .permissions()
        .list_persistent_rules();
    let mut s = String::from("🔐 权限\n");
    s.push_str(&format!("  权限模式：{mode}\n"));
    s.push_str(&format!(
        "  严格模式={} 网络访问={}\n",
        on_off(strict),
        on_off(network)
    ));
    s.push_str(&format!("  「始终允许」（本项目，{} 条）：\n", rules.len()));
    if rules.is_empty() {
        s.push_str("    （空）\n");
    }
    for rule in rules.iter().take(20) {
        s.push_str(&format!("    + {}（{}）\n", rule.pattern, rule.operation));
    }
    if rules.len() > 20 {
        s.push_str(&format!("    … 还有 {} 条\n", rules.len() - 20));
    }
    s.push_str(&format!("  per-tool 策略（{} 条）：\n", tools.len()));
    if tools.is_empty() {
        s.push_str("    （未单独设置，按权限模式判定）\n");
    }
    for line in tools.iter().take(20) {
        s.push_str(&format!("    - {line}\n"));
    }
    if allowed.is_empty() {
        s.push_str("  命令白名单：未限制（空列表 = 不限制）\n");
    } else {
        s.push_str(&format!(
            "  命令白名单（{} 条）：{}\n",
            allowed.len(),
            allowed
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    s.push_str("存储：模式/策略/白名单在 config.toml，「始终允许」在 ~/.sinocode/approval_rules.json，均与设置页「安全与沙箱」同一份；改完立即生效。");
    s
}

fn policy_label(policy: &sinocode_tools::types::PermissionPolicy) -> &'static str {
    use sinocode_tools::types::PermissionPolicy as P;
    match policy {
        P::Auto => "auto",
        P::Confirm => "confirm",
        P::Deny => "deny",
    }
}

fn on_off(value: bool) -> &'static str {
    if value {
        "开"
    } else {
        "关"
    }
}

/// `/permissions mode <x>`：唯一写入口仍是 `config::set_config`（含执行器热同步）
async fn set_permission_mode(state: Arc<AppState>, target: &str) -> String {
    if target.is_empty() {
        let current = state.config.read().await.agent.permission_mode.clone();
        return format!(
            "当前权限模式：{current}\n可选：strict（全部工具需确认）/ recommended（高风险才确认）/ relaxed（仅 Dangerous 级确认）/ full（全自动放行，谨慎）"
        );
    }
    if !matches!(target, "strict" | "recommended" | "relaxed" | "full") {
        return format!("无效权限模式：{target}（可选 strict/recommended/relaxed/full）");
    }
    match crate::commands::config::set_config_impl(
        &state,
        "permission_mode".to_string(),
        target.to_string(),
    )
    .await
    {
        Ok(()) => format!("✓ 权限模式已设为 {target}（config.toml 已写入，设置页「安全与沙箱」同步，下一条工具调用起生效）"),
        Err(e) => format!("❌ 切换权限模式失败：{e}"),
    }
}

/// 增删「始终允许」：写沙箱持久规则（`add_persistent_rule` 内部即落盘）
async fn edit_approval_rule(state: Arc<AppState>, add: bool, rule: &str) -> String {
    let root = crate::commands::util::get_project_root(&state).await;
    let mut guard = state.sandbox_guard.write().await;
    if add {
        if guard
            .permissions()
            .list_persistent_rules()
            .iter()
            .any(|r| r.pattern == rule)
        {
            return format!("规则已存在：{rule}（本项目「始终允许」里已有这条）");
        }
        guard.permissions_mut().add_persistent_rule(
            rule.to_string(),
            "CommandExecute".to_string(),
            root,
        );
        return format!("✓ 已加入「始终允许」：{rule}\n（写入 ~/.sinocode/approval_rules.json，按项目隔离，重启后仍有效）");
    }
    if guard.permissions_mut().remove_persistent_rule(rule) {
        format!("✓ 已移除「始终允许」：{rule}")
    } else {
        format!("没找到这条规则：{rule}\n用 /permissions 看当前列表。")
    }
}

async fn clear_approval_rules(state: Arc<AppState>, list_name: &str) -> String {
    if !list_name.is_empty() && list_name != "allow" {
        return format!("用法：/permissions clear [allow|deny|ask]（未知列表：{list_name}）");
    }
    let mut guard = state.sandbox_guard.write().await;
    let count = guard.permissions().list_persistent_rules().len();
    guard.permissions_mut().clear_persistent_rules();
    format!("✓ 已清空本项目「始终允许」的 {count} 条规则（approval_rules.json 已写回）")
}

/// `/permissions tool`：per-tool 策略整表读写（set_config 的 tool_permissions 是全量替换）
async fn edit_tool_permission(state: Arc<AppState>, name: &str, policy: &str) -> String {
    let current: Vec<(String, String)> = {
        let config = state.config.read().await;
        config
            .agent
            .tool_permissions
            .iter()
            .map(|(k, v)| (k.clone(), policy_label(v).to_string()))
            .collect()
    };
    if name.is_empty() {
        if current.is_empty() {
            return "（未设置 per-tool 策略，全部按权限模式判定）\n用法：/permissions tool <工具名> <auto|confirm|deny|clear>".to_string();
        }
        let mut s = format!("per-tool 策略（{} 条）：\n", current.len());
        for (tool, value) in &current {
            s.push_str(&format!("  {tool}={value}\n"));
        }
        s.push_str("修改：/permissions tool <工具名> <auto|confirm|deny>，clear 恢复默认。");
        return s;
    }
    let mut map: serde_json::Map<String, serde_json::Value> = current
        .into_iter()
        .map(|(tool, value)| (tool, serde_json::Value::String(value)))
        .collect();
    if policy.is_empty() || policy.eq_ignore_ascii_case("clear") {
        map.remove(name);
    } else {
        if !matches!(policy.to_lowercase().as_str(), "auto" | "confirm" | "deny") {
            return format!("无效策略：{policy}（可选 auto/confirm/deny，或 clear 恢复默认）");
        }
        map.insert(
            name.to_string(),
            serde_json::Value::String(policy.to_lowercase()),
        );
    }
    let json = serde_json::Value::Object(map).to_string();
    match crate::commands::config::set_config_impl(
        &state,
        "tool_permissions".to_string(),
        json,
    )
    .await
    {
        Ok(()) => format!(
            "✓ 工具「{name}」策略已设为 {}\n（写入 config.toml，与设置页「工具权限」共用；下一条消息起生效）",
            if policy.is_empty() || policy.eq_ignore_ascii_case("clear") { "默认（清除单独设置）" } else { policy }
        ),
        Err(e) => format!("❌ 设置工具策略失败：{e}"),
    }
}

/// `/permissions whitelist`：可执行命令白名单（空列表 = 不限制），写下去热同步执行器
async fn edit_command_whitelist(state: Arc<AppState>, sub: &str, rest: &str) -> String {
    let current: Vec<String> = state.config.read().await.general.allowed_commands.clone();
    match sub {
        "" | "list" => {
            if current.is_empty() {
                return "命令白名单：未限制（空列表 = 不限制可执行命令）\n用法：/permissions whitelist add <命令>（支持 * 通配，如 \"git *\"）".to_string();
            }
            let mut s = format!("命令白名单（{} 条）：\n", current.len());
            for cmd in &current {
                s.push_str(&format!("  + {cmd}\n"));
            }
            s.push_str("修改：/permissions whitelist add|remove <命令>，clear 清空（= 不限制）。");
            s
        }
        "add" | "remove" => {
            if rest.is_empty() {
                return format!(
                    "用法：/permissions whitelist {sub} <命令>（支持 * 通配，如 \"git *\"）"
                );
            }
            let mut list = current.clone();
            if sub == "add" {
                if list.iter().any(|c| c == rest) {
                    return format!("白名单里已有这条：{rest}");
                }
                list.push(rest.to_string());
            } else {
                let before = list.len();
                list.retain(|c| c != rest);
                if list.len() == before {
                    return format!("没找到这条：{rest}");
                }
            }
            let message = if sub == "add" {
                format!("✓ 已加入白名单「{rest}」")
            } else {
                format!("✓ 已从白名单移除「{rest}」")
            };
            apply_whitelist(state, list, message).await
        }
        "clear" => {
            apply_whitelist(
                state,
                Vec::new(),
                "✓ 已清空命令白名单（= 不限制）".to_string(),
            )
            .await
        }
        other => format!("未知子命令：whitelist {other}。可用：list / add / remove / clear"),
    }
}

/// 白名单整表写回 `set_config`（它同时热同步执行器，避免只有磁盘有新版）
async fn apply_whitelist(state: Arc<AppState>, list: Vec<String>, message: String) -> String {
    let json = serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string());
    match crate::commands::config::set_config_impl(&state, "allowed_commands".to_string(), json)
        .await
    {
        Ok(()) => {
            format!("{message}\n（写入 config.toml 并热同步执行器，立即生效；空列表 = 不限制）")
        }
        Err(e) => format!("❌ 更新命令白名单失败：{e}"),
    }
}

/// `/sandbox`：严格模式与网络访问（与设置页共用 config.toml，写下去即重建守卫）
async fn sandbox_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let parts: Vec<&str> = args.split_whitespace().collect();
    let notice = match parts.as_slice() {
        [] | ["status"] => {
            open_settings(app, SETTINGS_TAB_SECURITY);
            sandbox_text(state.clone()).await
        }
        [field, value] => {
            let key = match field.to_ascii_lowercase().as_str() {
                "strict" => Some("strict_mode"),
                "network" => Some("network_enabled"),
                _ => None,
            };
            let on = match value.to_ascii_lowercase().as_str() {
                "on" | "true" | "开" => Some("true"),
                "off" | "false" | "关" => Some("false"),
                _ => None,
            };
            match (key, on) {
                (None, _) => format!(
                    "未知字段：{field}（可选 strict/network）\n用法：/sandbox [strict|network] [on|off]"
                ),
                (Some(_), None) => format!("无效值：{value}（on/off）"),
                (Some(key), Some(on)) => {
                    match crate::commands::config::set_config_impl(
                        &state,
                        key.to_string(),
                        on.to_string(),
                    )
                    .await
                    {
                        Ok(()) => format!(
                            "✓ 沙箱 {field} 已设为 {on}（config.toml 已写入，沙箱守卫即时重建，立即生效；设置页「安全与沙箱」同步）"
                        ),
                        Err(e) => format!("❌ 设置沙箱项失败：{e}"),
                    }
                }
            }
        }
        other => format!(
            "用法：/sandbox [strict|network] [on|off]（当前参数：{other:?}）\n严格模式 = 白名单外命令需审批、越界路径硬拒；网络关 = web 工具硬拒。"
        ),
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

async fn sandbox_text(state: Arc<AppState>) -> String {
    let (strict, network) = {
        let config = state.config.read().await;
        (config.sandbox.strict_mode, config.sandbox.network_enabled)
    };
    let root = crate::commands::util::get_project_root(&state).await;
    let patterns = sinocode_core::path_allowlist::load(std::path::Path::new(&root));
    format!(
        "🧱 沙箱\n  严格模式 (strict)：{}\n  网络访问 (network)：{}\n  路径白名单（{} 条，存 {}）\n\n切换：/sandbox strict on|off　/sandbox network on|off\n严格模式 = 白名单外命令需审批、越界路径硬拒；网络关 = web 工具硬拒。",
        on_off(strict),
        on_off(network),
        patterns.len(),
        sinocode_core::path_allowlist::file_for(std::path::Path::new(&root)).display()
    )
}

/// `/add-dir <路径>`：会话内放行 + 持久化到项目路径白名单（与 TUI 同一个文件）
async fn add_dir_text(state: Arc<AppState>, args: &str) -> String {
    let raw = args.trim();
    if raw.is_empty() {
        return "用法：/add-dir <路径>\n把目录加入工具路径白名单：本会话立即生效，并持久化到项目 `.sinocode/path_allowlist.json`。"
            .to_string();
    }
    let root = crate::commands::util::get_project_root(&state).await;
    let candidate = std::path::PathBuf::from(raw);
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        std::path::Path::new(&root).join(candidate)
    };
    let canonical = absolute.canonicalize().unwrap_or(absolute);
    if !canonical.exists() {
        return format!("❌ 目录不存在：{}", canonical.display());
    }
    let pattern = format!("{}/**", canonical.display());
    // 先让本会话生效，再落盘：落盘失败时话要说清「只在这轮对话里放行」
    state.executor.context().allow_path(&pattern);
    let project = std::path::Path::new(&root);
    let mut patterns = sinocode_core::path_allowlist::load(project);
    if !patterns.iter().any(|p| p == &pattern) {
        patterns.push(pattern.clone());
        if let Err(e) = sinocode_core::path_allowlist::save(project, &patterns) {
            return format!(
                "⚠️ 已在本会话放行 {}，但持久化失败：{e}",
                canonical.display()
            );
        }
    }
    format!(
        "📂 已把目录加入路径白名单：{}\n（模式：{pattern}，跨会话生效；/sandbox 看现状）",
        canonical.display()
    )
}

/// `/mcp`：列 GUI 的 MCP 存储并打开设置页对应标签
async fn mcp_action(state: Arc<AppState>, app: &tauri::AppHandle, session_id: &str) -> Outcome {
    open_settings(app, SETTINGS_TAB_MCP);
    let text = mcp_text(state.clone()).await;
    emit_system_event(app, session_id, text);
    Outcome::Handled
}

/// JSON 里某个字段的条目数：对象算键数、数组算元素数，读不到/格式不对返回 None。
/// （`mcpServers` 是对象，GUI 的 `hooks.json` 写的是数组，两种都得认）
fn json_entries_len(path: &std::path::Path, field: &str) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let node = value.get(field)?;
    if let Some(map) = node.as_object() {
        return Some(map.len());
    }
    node.as_array().map(|items| items.len())
}

async fn mcp_text(state: Arc<AppState>) -> String {
    let root = crate::commands::util::get_project_root(&state).await;
    let servers = crate::commands::mcp::load_mcp_configs().await;
    let store = crate::commands::mcp::mcp_config_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("(不可用：{e})"));
    let mut s = String::from("🔌 MCP 服务器\n");
    s.push_str(&format!("  GUI 存储：{store}\n"));
    s.push_str(&format!("  已配置：{} 个\n", servers.len()));
    for cfg in &servers {
        s.push_str(&format!(
            "    {} {name}：{command} {args}\n",
            if cfg.auto_connect { "▶" } else { "⏸" },
            name = cfg.name,
            command = cfg.command,
            args = cfg.args.join(" ")
        ));
    }
    if servers.is_empty() {
        s.push_str("    （空）在设置页「MCP 服务器」里添加。\n");
    }
    let mut extras: Vec<String> = Vec::new();
    for rel in [".mcp.json", ".sinocode/mcp.json", ".claude/mcp.json"] {
        let path = std::path::Path::new(&root).join(rel);
        if path.exists() {
            let count = json_entries_len(&path, "mcpServers")
                .map(|n| format!("{n} 个服务器"))
                .unwrap_or_else(|| "解析不到 mcpServers".to_string());
            extras.push(format!("    {}（{count}）", path.display()));
        }
    }
    if !extras.is_empty() {
        s.push_str("  项目里另有（走插件/Claude 兼容层加载，GUI 那份列表不读写它们）：\n");
        s.push_str(&extras.join("\n"));
        s.push('\n');
    }
    s.push_str("连接状态、工具数与启停在设置页「MCP 服务器」标签里管理（已为你打开）。");
    s
}

/// `/hooks`：运行时已注册的 hooks + 配置文件来源，并打开设置页对应标签
async fn hooks_action(state: Arc<AppState>, app: &tauri::AppHandle, session_id: &str) -> Outcome {
    open_settings(app, SETTINGS_TAB_HOOKS);
    let text = hooks_text(state.clone()).await;
    emit_system_event(app, session_id, text);
    Outcome::Handled
}

async fn hooks_text(state: Arc<AppState>) -> String {
    let registered: Vec<String> = {
        let runtime = state.plugin_runtime.read().await;
        let manager = runtime.hook_manager().read().await;
        manager
            .list_hooks()
            .iter()
            .map(|h| {
                format!(
                    "    {} {name}（{event:?}）\n",
                    if h.enabled { "▶" } else { "⏸" },
                    name = h.name,
                    event = h.event
                )
            })
            .collect()
    };
    let mut s = String::from("🪝 Hooks\n");
    s.push_str(&format!("  已注册进运行时：{} 个\n", registered.len()));
    s.push_str(&registered.iter().take(25).cloned().collect::<String>());
    if registered.len() > 25 {
        s.push_str(&format!("    … 还有 {} 个\n", registered.len() - 25));
    }
    let root = crate::commands::util::get_project_root(&state).await;
    let mut files: Vec<String> = Vec::new();
    for rel in [
        ".sinocode/settings.json",
        ".claude/settings.json",
        ".sinocode/hooks/hooks.json",
    ] {
        let path = std::path::Path::new(&root).join(rel);
        if let Some(n) = json_entries_len(&path, "hooks") {
            files.push(format!("    {}（{n} 个 hook）", path.display()));
        } else if path.exists() {
            files.push(format!("    {}（存在，未配置 hooks 字段）", path.display()));
        }
    }
    if let Some(home) = dirs::home_dir() {
        for rel in ["settings.json", "hooks/hooks.json"] {
            let path = home.join(".sinocode").join(rel);
            if let Some(n) = json_entries_len(&path, "hooks") {
                files.push(format!("    {}（{n} 个 hook）", path.display()));
            } else if path.exists() {
                files.push(format!("    {}（存在，未配置 hooks 字段）", path.display()));
            }
        }
    }
    s.push_str("  配置文件：\n");
    if files.is_empty() {
        s.push_str("    （没有找到 hooks 配置文件）\n");
    } else {
        s.push_str(&files.join("\n"));
        s.push('\n');
    }
    s.push_str(
        "编辑与新增在设置页「Hooks」标签（已为你打开）；项目级 hooks 需要工作区受信任（/trust）。",
    );
    s
}

/// `/agents`：扫自定义 Agent 目录（与 TUI 同一套路径）
async fn agents_text(state: Arc<AppState>) -> String {
    let root = crate::commands::util::get_project_root(&state).await;
    let project = std::path::Path::new(&root);
    let mut dirs = vec![
        project.join(".sinocode").join("agents"),
        project.join(".claude").join("agents"),
    ];
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".sinocode").join("agents"));
    }
    let mut s = String::from("🤖 自定义 Agent\n");
    let mut total = 0usize;
    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        // G5: 目录枚举移入 spawn_blocking（dir 先 clone 成 owned）；
        // JoinError 按空目录处理，与原 read_dir 失败（flatten 后为空）一致
        let scan_dir = dir.clone();
        let mut names: Vec<String> = tokio::task::spawn_blocking(move || {
            std::fs::read_dir(&scan_dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let ext = path.extension().and_then(|e| e.to_str())?;
                    if matches!(ext, "md" | "toml" | "yaml" | "yml") {
                        path.file_stem()
                            .map(|stem| stem.to_string_lossy().to_string())
                    } else {
                        None
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            continue;
        }
        total += names.len();
        s.push_str(&format!("  {}（{}）：\n", dir.display(), names.len()));
        for name in names.iter().take(20) {
            s.push_str(&format!("    - {name}\n"));
        }
        if names.len() > 20 {
            s.push_str(&format!("    … 还有 {} 个\n", names.len() - 20));
        }
    }
    if total == 0 {
        s.push_str("  未找到自定义 Agent 定义（.sinocode/agents、.claude/agents 或 ~/.sinocode/agents）。\n");
    }
    s.push_str("运行中的子代理在「子智能体视图」看（Ctrl+Shift+A）。");
    s
}

// ── 配置与界面 ────────────────────────────────────────────────

/// `/config`：无参看现状并打开设置页；`set <键> <值>` 走 GUI 唯一的写入口 `set_config`
async fn config_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let rest = args.trim();
    let notice = if rest.is_empty() || rest == "list" {
        open_settings(app, SETTINGS_TAB_MODEL);
        config_text(state.clone()).await
    } else {
        let mut parts = rest.split_whitespace();
        match parts.next() {
            Some("set") | Some("s") => {
                let key = parts.next().unwrap_or("").to_string();
                let value = parts.next().unwrap_or("").to_string();
                let scope = parts.next().unwrap_or("");
                if key.is_empty() || value.is_empty() {
                    format!(
                        "用法：/config set <键> <值>\n{CONFIG_KEY_HINT}\nGUI 的作用域固定为用户级 config.toml（与设置页同一份），不接受 CLI 的 --scope。"
                    )
                } else if !scope.is_empty() {
                    "⚠️ 未执行：GUI 的 /config set 不区分作用域（--scope 是 CLI 的参数，会写到项目文件里）。\n要改用户级配置就去掉 --scope 重试，或直接在设置页改。".to_string()
                } else {
                    match crate::commands::config::set_config_impl(
                        &state,
                        key.clone(),
                        value.clone(),
                    )
                    .await
                    {
                        Ok(()) => {
                            // 前端各面板靠 DOM 的 config-changed 重新读配置；不通知的话
                            // 状态栏与设置页会一直显示旧值，用户以为没写进去。
                            send_ui(app, "config-changed", None, None);
                            let mut notice = format!(
                                "⚙️ 已写入 {key} = {value}\n（用户级 config.toml，界面与设置页已同步刷新）"
                            );
                            // 主题与语言的界面真相在前端本地状态（localStorage），这两键
                            // 只写进 config.toml。说「界面已刷新」就是假承诺，直说去哪切。
                            if matches!(key.as_str(), "theme" | "language") {
                                notice.push_str(
                                    "\n注意：本界面的主题/语言由界面自己的状态决定，这一项不影响它——主题用状态栏按钮或 /theme，语言在设置页「外观」里切。",
                                );
                            }
                            notice
                        }
                        Err(e) => format!("❌ 设置 {key} 失败：{e}\n{CONFIG_KEY_HINT}"),
                    }
                }
            }
            Some(other) => format!("未知 /config 子命令：{other}\n用法：/config [set <键> <值>]"),
            None => String::new(),
        }
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

const CONFIG_KEY_HINT: &str = "常用键：default_model、default_provider、context_window、permission_mode、strict_mode、network_enabled、allowed_commands、tool_permissions、max_iterations、compaction_threshold、extended_thinking_enabled、thinking_effort_level、theme、language、server_port";

async fn config_text(state: Arc<AppState>) -> String {
    let config = state.config.read().await;
    let effort = format!("{:?}", *state.effort_level.read().await);
    let mut s = String::from("⚙️ 配置（GUI 运行时 = 设置页读写的那份）\n");
    s.push_str(&format!(
        "  模型={} provider={}\n",
        config.general.default_model, config.general.default_provider
    ));
    s.push_str(&format!(
        "  上下文窗口={} 语言={} 主题={}\n",
        config.general.context_window, config.general.language, config.general.theme
    ));
    s.push_str(&format!(
        "  权限模式={} 严格模式={} 网络={}\n",
        config.agent.permission_mode,
        on_off(config.sandbox.strict_mode),
        on_off(config.sandbox.network_enabled)
    ));
    s.push_str(&format!(
        "  Plan={} 推理强度={effort}\n  最大迭代={} 压缩阈值={}\n",
        on_off(config.agent.plan_mode),
        config.agent.max_iterations,
        config.agent.compaction_threshold
    ));
    drop(config);
    s.push_str(&format!(
        "  项目配置文件：{}\n  用户配置文件：{}\n",
        sinocode_core::config::SinoCodeConfig::find_config_file()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(未找到)".to_string()),
        sinocode_core::config::SinoCodeConfig::user_config_path_pub()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(不可用)".to_string())
    ));
    s.push_str(&format!(
        "修改：/config set <键> <值>（写用户级 config.toml），或在已打开的设置页里改。\n{CONFIG_KEY_HINT}"
    ));
    s
}

/// `/hotkeys`：GUI 的键位内置在前端，这里给出实际生效的那份清单
fn hotkeys_text() -> String {
    let rows = [
        "全局：Ctrl+Shift+P 命令面板 / Ctrl+, 设置 / Ctrl+Shift+M 纯交互模式 / Ctrl+N 新对话",
        "面板（Ctrl+Shift+字母）：E 会话历史 / X 插件 / Y 记忆 / G Git / A 子智能体 / T 任务图 / K Diff / H 提示记录 / D 仪表盘",
        "编辑器：Ctrl+P 文件搜索 / Ctrl+Shift+F 内容搜索 / Ctrl+Shift+O 符号搜索 / Ctrl+H 替换 / Ctrl+B 文件树 / Ctrl+` 终端",
        "聊天：Ctrl+T 折叠/展开思考内容（与 TUI 同源）/ Ctrl+. 折叠展开全部执行过程 / Ctrl+Shift+S 停止当前任务",
    ];
    let mut s = String::from("⌨️ GUI 快捷键（已打开命令面板，可按名字搜索全部动作）\n");
    for row in rows {
        s.push_str(&format!("  {row}\n"));
    }
    s.push_str("说明：GUI 的键位写在前端里，不吃 TUI 的 keymap.toml（自定义键位与 /reload 只影响 CLI/TUI）。");
    s
}

// ── 计划、审批、插件与输出风格 ────────────────────────────────

/// `/plan`：在 Plan（只读）与 Build 之间切换执行模式
///
/// 切换的是 `state.mode_state`（机制 A：5 态 AgentMode 工具白名单），每轮发消息
/// 时由 `chat.rs` 同步给 AgentLoop，工具能否执行按 `AgentMode::is_tool_allowed`
/// 判定。它与 `config.agent.plan_mode`（机制 B：提示词注入 / 批次拦截 / 计划写盘，
/// 并在装配点派生机制 C 的工具层风险拦截）是正交的两套开关：后者是设置页的
/// 真相源，执行链确实读取它、不是空勾。这里刻意只切 A 不动 B/C——core 的 B 会
/// 触发「写盘计划 → 等待批准」，而 GUI 没有计划批准出口，联动会把用户卡死。
async fn plan_action(state: Arc<AppState>, app: &tauri::AppHandle, session_id: &str) -> Outcome {
    let mut machine = state.mode_state.write().await;
    let from = machine.current;
    let to = if matches!(from, AgentMode::Plan) {
        AgentMode::Build
    } else {
        AgentMode::Plan
    };
    let notice = match machine.transition(to) {
        Ok(()) => {
            // 状态栏的模式标签只在挂载时读一次；不通知就会一直显示旧模式。
            drop(machine);
            send_ui(app, "mode-changed", None, None);
            plan_notice(from, to)
        }
        Err(e) => format!(
            "⚠️ 模式切换失败：{e}\n当前仍是「{}」。",
            from.display_name()
        ),
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

/// `/plan` 成功后的说明。措辞只描述 mode_state（机制 A）真正改变了什么，不提
/// 设置页：设置页的「Plan 模式」勾是 `config.agent.plan_mode`（机制 B/C）的真相
/// 源，执行链读取它、并非「不会动的勾」，只是与 `/plan` 正交、不会随之改变。
/// 若说「已同步设置页」会让用户误以为两套开关联动。
fn plan_notice(from: AgentMode, to: AgentMode) -> String {
    format!(
        "🗺 执行模式：{} → {}（下一轮消息起生效）\nPlan = 只读：写文件与执行命令类工具会被拦下，读/搜索/诊断不受影响。\n说明：/plan 只切换执行模式白名单，不触发计划写盘与审批；/approve 回应的是工具权限审批卡片，不是计划批准。",
        from.display_name(),
        to.display_name()
    )
}

/// `/showplan`：读最近一次写盘的执行计划（`.sinocode/plans/plan_<时间戳>.md`）
///
/// 计划文件由核心在 Plan 模式分析后写盘；GUI 没有 REPL 那种「批准/拒绝计划」的
/// 内存通道（agent 在跑着的那一轮里才持有 planned_steps），所以这里只做只读回显。
async fn showplan_text(state: Arc<AppState>) -> String {
    let root = crate::commands::util::get_project_root(&state).await;
    let dir = std::path::Path::new(&root).join(".sinocode").join("plans");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|e| e.to_str()) == Some("md")
                && path
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with("plan_"))
                    .unwrap_or(false)
        })
        .collect();
    files.sort();
    let Some(newest) = files.last().cloned() else {
        return format!(
            "🗺 还没有写盘的执行计划（{}）。\n计划由 Plan 模式的分析产出：/plan 进入 Plan 模式，让智能体给出步骤后落到这里。",
            dir.display()
        );
    };
    // G5: 读计划文件移入 spawn_blocking（newest 先 clone 成 owned）；
    // JoinError 按读取失败处理，与原 unwrap_or_default 一致
    let read_path = newest.clone();
    let body = tokio::task::spawn_blocking(move || std::fs::read_to_string(&read_path))
        .await
        .unwrap_or_else(|_| Ok(String::new()))
        .unwrap_or_default();
    let shown: String = body.chars().take(1400).collect();
    let total = body.chars().count();
    format!(
        "🗺 执行计划（最新一份，项目里共 {} 份）\n  文件：{}\n{}\n",
        files.len(),
        newest.display(),
        if total > shown.chars().count() {
            format!(
                "{shown}\n… 其余 {} 字见文件全文",
                total - shown.chars().count()
            )
        } else {
            shown
        }
    )
}

/// `/approve` `/reject`：回应正在等待的审批，唯一入口是 `submit_approval`
///
/// 它只往 `state.approval_tx` 投一个决定；没有卡片在等时核心回「当前没有等待
/// 审批的操作」，这里原样转达，不假装批准成功。
async fn approval_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    approved: bool,
) -> Outcome {
    let result = crate::commands::approval::submit_approval_impl(
        &state,
        approved,
        if approved {
            None
        } else {
            Some("用户用 /reject 拒绝".to_string())
        },
        Some(false),
        None,
    )
    .await;
    let notice = approval_notice(result, approved);
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

/// 审批回发的措辞。核心的错误原样转达：没有卡片在等时，`/approve` 什么也没批准，
/// 把它写成「已放行」会让用户以为被拦下的工具已经在跑。
fn approval_notice(result: Result<(), String>, approved: bool) -> String {
    match result {
        Ok(()) if approved => "✅ 已批准当前等待的操作（与审批卡片同一个通道，agent 立刻继续）。\n想一次性放行同类操作：在卡片里选「始终允许」，或 /permissions add allow <规则>。".to_string(),
        Ok(()) => "⛔ 已拒绝当前等待的操作，这一步不会执行。".to_string(),
        Err(e) => format!(
            "⚠️ {e}\n/approve 与 /reject 只在有审批卡片等待时用（生成中弹出）。平时看权限用 /permissions，看沙箱用 /sandbox。"
        ),
    }
}

/// `/plugins`：打开插件管理面板并回显运行时已装的包与技能
async fn plugins_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let args = args.trim();
    // 无参数：打开面板 + 已装清单（原行为）
    if args.is_empty() {
        send_ui_value(app, "open-panel", "plugins");
        let text = plugins_text(&state).await;
        emit_system_event(app, session_id, text);
        return Outcome::Handled;
    }
    let (sub, rest) = match args.split_once(char::is_whitespace) {
        Some((s, r)) => (s.to_lowercase(), r.trim()),
        None => (args.to_lowercase(), ""),
    };
    match sub.as_str() {
        "list" => {
            let text = plugins_text(&state).await;
            emit_system_event(app, session_id, text);
        }
        "search" => {
            let text = plugin_search_text(rest).await;
            emit_system_event(app, session_id, text);
        }
        "marketplace" | "markets" => {
            let text = plugin_marketplace_text().await;
            emit_system_event(app, session_id, text);
        }
        "install" => return plugin_install_action(&state, app, session_id, rest).await,
        _ => emit_system_event(app, session_id, plugin_usage_text()),
    }
    Outcome::Handled
}

async fn plugins_text(state: &Arc<AppState>) -> String {
    let packages = crate::commands::plugins::list_installed_packages_impl(state)
        .await
        .unwrap_or_default();
    let skills = crate::commands::plugins::list_installed_skills_impl(state)
        .await
        .unwrap_or_default();
    let mut s = String::from("🧩 插件与技能（已打开「插件管理」面板）\n");
    s.push_str(&format!("  插件包：{} 个\n", packages.len()));
    for pkg in packages.iter().take(20) {
        s.push_str(&format!(
            "    {} {}：{}\n",
            if pkg.enabled { "▶" } else { "⏸" },
            pkg.name,
            pkg.description
        ));
    }
    if packages.len() > 20 {
        s.push_str(&format!("    … 还有 {} 个\n", packages.len() - 20));
    }
    s.push_str(&format!("  技能：{} 个\n", skills.len()));
    for skill in skills.iter().take(20) {
        s.push_str(&format!("    {}：{}\n", skill.name, skill.description));
    }
    if skills.len() > 20 {
        s.push_str(&format!("    … 还有 {} 个\n", skills.len() - 20));
    }
    s.push_str(
        "聊天里直接装：/plugin install <技能名|名称@市场|git URL>；/plugin search <关键词>、/plugin marketplace、/plugin list。\n命令行方式（两边读同一份配置）：\n  sinocode plugin list | search <关键词> | install <技能名|名称@市场> | install <git URL> --git | install <本地目录> --path | update [名称] | rollback <名称>\n项目内的 hooks / 扩展 / MCP 需要工作区受信任（/trust）。",
    );
    s
}

fn plugin_usage_text() -> String {
    "用法：/plugin <子命令>\n  list                      已装插件与技能\n  search <关键词>           搜索全部市场源\n  marketplace               查看已配置市场源\n  install <技能名>          从市场安装（自动搜全部源）\n  install <名称@市场>       从指定市场安装\n  install <git URL> [--all] 从 Git 仓库安装（--all 装整个集合）\n不带子命令时打开「插件管理」面板。"
        .to_string()
}

/// `/plugin search <关键词>`：搜索全部市场源（与设置页市场同一命令）。
async fn plugin_search_text(query: &str) -> String {
    if query.is_empty() {
        return "用法：/plugin search <关键词>\n搜索全部已配置市场源；/plugin marketplace 看源列表。"
            .to_string();
    }
    match crate::commands::marketplace::marketplace_search(query.to_string(), None).await {
        Ok(entries) if entries.is_empty() => {
            format!("🔍 全部市场源里没有找到匹配「{query}」的技能。")
        }
        Ok(entries) => {
            let mut s = format!("🔍 市场搜索「{query}」（{} 个命中）：\n", entries.len());
            for e in entries.iter().take(20) {
                s.push_str(&format!("  - {}：{}\n", e.name, e.description));
            }
            if entries.len() > 20 {
                s.push_str(&format!("  … 还有 {} 个\n", entries.len() - 20));
            }
            s.push_str("安装：/plugin install <技能名> 或 /plugin install <名称@市场>");
            s
        }
        Err(e) => format!("⚠️ 市场搜索失败：{e}"),
    }
}

/// `/plugin marketplace`：已配置市场源清单（带生态归属）。
async fn plugin_marketplace_text() -> String {
    match crate::commands::marketplace::marketplace_list().await {
        Ok(sources) if sources.is_empty() => {
            "还没有配置市场源。在设置「插件/技能」页添加，或直接用 /plugin install <git URL> 安装。"
                .to_string()
        }
        Ok(sources) => {
            let mut s = format!("🏪 市场源（共 {} 个）：\n", sources.len());
            for m in &sources {
                s.push_str(&format!(
                    "  - {} [{}] {}\n",
                    m.name,
                    m.ecosystem(),
                    m.source
                ));
            }
            s.push_str("搜索：/plugin search <关键词>；安装：/plugin install <名称@市场>");
            s
        }
        Err(e) => format!("⚠️ 读取市场源失败：{e}"),
    }
}

/// `/plugin install` 目标解析：提取 --all/--git 旗标并判定是否 Git 源。
fn parse_install_target(rest: &str) -> (String, bool, bool) {
    let mut all = false;
    let mut force_git = false;
    let mut parts: Vec<&str> = Vec::new();
    for tok in rest.split_whitespace() {
        match tok {
            "--all" => all = true,
            "--git" => force_git = true,
            _ => parts.push(tok),
        }
    }
    let target = parts.join(" ");
    let is_git = force_git
        || target.contains("://")
        || target.starts_with("git@")
        || target.ends_with(".git");
    (target, all, is_git)
}

/// `/plugin install …`：与设置页安装共用同一落盘 + 热加载路径（impl）。
async fn plugin_install_action(
    state: &Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    rest: &str,
) -> Outcome {
    let (target, all, is_git) = parse_install_target(rest);
    if target.is_empty() {
        emit_system_event(app, session_id, plugin_usage_text());
        return Outcome::Handled;
    }
    let outcome: Result<String, String> = if is_git {
        crate::commands::marketplace::install_skill_from_git_impl(state, &target, "user", all).await
    } else {
        let (market, name) = match target.rsplit_once('@') {
            Some((n, m)) => (m, n),
            None => ("", target.as_str()),
        };
        crate::commands::marketplace::install_skill_from_marketplace_impl(
            state, market, name, "user",
        )
        .await
        .map(|_| name.to_string())
    };
    match outcome {
        Ok(installed) => {
            // 与面板安装同源：通知前端刷新插件列表
            send_ui(app, "refresh-plugins", None, None);
            emit_system_event(
                app,
                session_id,
                format!(
                    "✅ 已安装 {installed}（已热加载，聊天中 @技能 即可调用）。\n/plugin list 看已装清单；/plugins 打开管理面板。"
                ),
            );
        }
        Err(e) => {
            emit_system_event(
                app,
                session_id,
                format!(
                    "⚠️ 安装失败：{e}\n检查技能名（/plugin search <关键词>）或市场源（/plugin marketplace）；Git 安装请确认 git 可用且 URL 正确。"
                ),
            );
        }
    }
    Outcome::Handled
}

/// `/task-graph`：状态分布 + 前若干行。面板（TaskGraphPanel）里有子任务缩进、
/// 等待依赖与重启次数，这里只给一屏能读完的摘要。
async fn task_graph_text(state: Arc<AppState>, session_id: &str) -> String {
    match crate::commands::session::get_task_graph_impl(&state, session_id.to_string()).await {
        Ok(graph) => task_graph_summary(&graph, session_id),
        Err(e) => format!(
            "⚠️ 读取任务图失败：{e}\n会话还没保存过（本轮第一条消息之前没有落盘）时读不到任务图；先发一条消息，或在会话历史面板里选一个已保存的会话再看。"
        ),
    }
}

fn task_graph_summary(graph: &crate::dto::TaskGraphDto, session_id: &str) -> String {
    if graph.total == 0 {
        return "🧵 任务图（已打开面板）\n本会话没有任务记录。\n任务由智能体拆分工单时产生；/tasks 是待办清单提示词，两者不是同一份数据。".to_string();
    }
    let mut s = format!(
        "🧵 任务图（已打开面板，会话 {session_id}）\n  总计 {}：待办 {} / 运行 {} / 等待 {} / 休眠 {} / 收尾 {} / 终态 {} / 跳过 {}\n  阻塞 {} 个\n",
        graph.total,
        graph.pending,
        graph.running,
        graph.waiting,
        graph.sleeping,
        graph.completing,
        graph.terminal,
        graph.skipped,
        graph.blocked
    );
    for line in graph.lines.iter().take(15) {
        let mut tail = Vec::new();
        if let Some(reason) = line.blocked.as_ref() {
            tail.push(format!("阻塞：{reason}"));
        }
        if let Some(outcome) = line.outcome_status.as_ref() {
            tail.push(format!("结果：{outcome}"));
        }
        let suffix = if tail.is_empty() {
            String::new()
        } else {
            format!(" · {}", tail.join(" · "))
        };
        s.push_str(&format!(
            "  - {} · {} · {}{suffix}\n",
            line.id, line.kind, line.state
        ));
    }
    if graph.lines.len() > 15 {
        s.push_str(&format!("  … 还有 {} 行见面板\n", graph.lines.len() - 15));
    }
    s.push_str("依赖关系、子任务层级与重启次数在面板里看（阻塞原因是派生视图，不落盘）。");
    s
}

/// `/schedule` `/loop`：定时任务摘要（已打开「定时任务」面板）。
/// 任务表跨 GUI/TUI/REPL 共享，到点由宿主感知版常驻调度器统一触发；
/// 这里给一屏能读完的摘要，面板里有完整列表 + 新建 / 启停 / 删除入口。
fn schedule_text(state: Arc<AppState>) -> String {
    use crate::commands::scheduler::ScheduledTaskView;
    // 锁调度器读当前任务表（只读刷新，不写盘）
    let tasks: Vec<ScheduledTaskView> = {
        let Ok(mut guard) = state.scheduler.lock() else {
            return "⚠️ 读取调度器锁失败（中毒），定时任务面板可能显示过期数据。".to_string();
        };
        guard.refresh_from_storage();
        guard
            .list_tasks()
            .iter()
            .map(ScheduledTaskView::from)
            .collect()
    };
    if tasks.is_empty() {
        return "⏱ 定时任务（已打开面板）\n当前没有登记的定时任务。\n在面板里新建：cron（如 `*/5 * * * *` 每 5 分钟）、固定间隔（如 `5m`）或一次性延迟；载荷是斜杠命令（`/status`）或一段提示词，到点由常驻调度器自动执行。".to_string();
    }
    let mut s = format!("⏱ 定时任务（已打开面板，共 {} 个）：\n", tasks.len());
    for task in tasks.iter().take(15) {
        let state_flag = if task.enabled { "启用" } else { "停用" };
        s.push_str(&format!(
            "  - {} [{}] · {state_flag} · 已跑 {} 次\n",
            task.name, task.id, task.run_count
        ));
        if let Some(next) = task.next_run.as_deref() {
            s.push_str(&format!("      下次：{}\n", short_time(next)));
        }
    }
    if tasks.len() > 15 {
        s.push_str(&format!("  … 还有 {} 个见面板\n", tasks.len() - 15));
    }
    s.push_str("新建 / 启停 / 删除在面板里做；到点触发由本宿主（抢到触发锁）统一投递。");
    s
}

/// `/skills`：运行时已装技能清单（与 @ 菜单的「技能」类同一份来源）
async fn skills_text(state: Arc<AppState>) -> String {
    let skills = crate::commands::plugins::list_installed_skills_impl(&state)
        .await
        .unwrap_or_default();
    skills_list_text(&skills)
}

fn skills_list_text(skills: &[crate::dto::SkillBrief]) -> String {
    if skills.is_empty() {
        return "🎯 没有已加载的技能。\n可放技能的目录：~/.sinocode/skills/（用户级）、项目 .sinocode/skills/，以及已安装插件包内的 skills/。\n也可以用 `sinocode plugin install <技能名|名称@市场>` 从市场装（GUI 的插件管理面板里有安装入口）。".to_string();
    }
    let mut s = format!(
        "🎯 已加载技能（共 {} 个，与输入框 @ 菜单的「技能」类同一份来源）：\n",
        skills.len()
    );
    for skill in skills.iter().take(30) {
        s.push_str(&format!("  - {}：{}\n", skill.name, skill.description));
    }
    if skills.len() > 30 {
        s.push_str(&format!("  … 还有 {} 个\n", skills.len() - 30));
    }
    s.push_str("用法：输入框里打 @ 选技能，或直接写 @skill:<名称>（名称用上面这份）。\n/plugin 看已安装的插件包；/plugin install <技能名|名称@市场|git URL> 在聊天里直接安装。");
    s
}

/// `/preview <会话ID前缀>`：只读预览别的会话，当前会话不受影响（对齐 REPL 的同名命令）
async fn preview_text(state: &Arc<AppState>, args: &str) -> String {
    let target = args.trim();
    if target.is_empty() {
        return "用法：/preview <会话ID 或 ID 前缀>\n/sessions 里能看到每个会话的 ID；预览只读，不会切换当前会话。"
            .to_string();
    }
    // 前缀匹配用 /sessions 同一份列表（同样按更新时间倒序）：换一份来源，用户照着
    // 那份 ID 敲进来的前缀就会指到别的会话。
    let items = sorted_sessions(state).await;
    let matched: Vec<&crate::dto::SessionMetadataFront> = items
        .iter()
        .filter(|item| item.id.starts_with(target))
        .collect();
    if matched.is_empty() {
        return format!(
            "🔎 本项目里没有 ID 以「{target}」开头的会话。\n跨项目找请用 /sessions <关键词>（按标题与 ID 全文搜）。"
        );
    }
    if matched.len() > 1 && !matched.iter().any(|item| item.id == target) {
        let mut s = format!(
            "🔎 前缀「{target}」在本项目匹配到 {} 个会话，请再补几位 ID：\n",
            matched.len()
        );
        for item in matched.iter().take(10) {
            s.push_str(&format!(
                "  {} {}（{} 条消息）\n",
                item.id,
                item.title.as_deref().unwrap_or("(未命名)"),
                item.message_count
            ));
        }
        return s;
    }
    // 精确 ID 优先，其次唯一前缀
    let session_id = matched
        .iter()
        .find(|item| item.id == target)
        .unwrap_or(&matched[0])
        .id
        .clone();
    let data = match state
        .session_store
        .load_with_continuations(&session_id)
        .await
    {
        Ok(data) => data,
        Err(e) => return format!("❌ 读取会话 {session_id} 失败：{e}"),
    };
    let mut s = format!(
        "📋 会话预览（只读，当前会话未切换）\n  ID：{}\n  标题：{}\n  创建：{}\n  更新：{}\n  状态：{:?}\n  消息数：{}\n",
        data.id,
        data.title.as_deref().unwrap_or("(未命名)"),
        data.created_at.format("%Y-%m-%d %H:%M:%S UTC"),
        data.updated_at.format("%Y-%m-%d %H:%M:%S UTC"),
        data.status,
        data.messages.len()
    );
    if let Some(model) = &data.model {
        s.push_str(&format!("  最近模型：{model}\n"));
    }
    if let Some(parent) = &data.parent_session_id {
        s.push_str(&format!("  父会话：{parent}\n"));
    }
    s.push_str(&preview_message_lines(&data.messages));
    s
}

/// 预览正文：只铺前 3 条消息，其余给个数——整份历史既不 necessary 也会刷屏
fn preview_message_lines(messages: &[ModelChatMessage]) -> String {
    if messages.is_empty() {
        return "  这条会话没有消息记录（新建后还没发过内容，或历史已被清理）。\n".to_string();
    }
    let mut s = String::from("  开头几条消息：\n");
    for msg in messages.iter().take(3) {
        let label = match msg.role.as_str() {
            "system" => "⚙️ System",
            "user" => "👤 User",
            "assistant" => "🤖 Assistant",
            "tool" => "🔧 Tool",
            other => other,
        };
        s.push_str(&format!(
            "    {label}: {}\n",
            truncate(&msg.content.as_text(), 100)
        ));
    }
    if messages.len() > 3 {
        s.push_str(&format!("    … 还有 {} 条\n", messages.len() - 3));
    }
    s.push_str("  要接着聊这条会话：/sessions 看序号，/resume <序号> 打开（会切换当前会话）。\n");
    s
}

/// `/recap`：另起一次模型调用总结本会话，和 REPL 一样不占用对话轮次
async fn recap_action(state: Arc<AppState>, app: &tauri::AppHandle, session_id: &str) -> Outcome {
    emit_system_event(
        app,
        session_id,
        "📋 正在生成会话回顾（另起一次模型调用，不进对话轮次）…".to_string(),
    );
    let text = recap_text(state.clone()).await;
    emit_system_event(app, session_id, text);
    Outcome::Handled
}

async fn recap_text(state: Arc<AppState>) -> String {
    let (turns, user_count, assistant_count) = {
        let messages = state.current_messages.read().await;
        let user_count = messages.iter().filter(|m| m.role == "user").count();
        let assistant_count = messages.iter().filter(|m| m.role == "assistant").count();
        let turns: Vec<String> = messages
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .map(|m| format!("{}: {}", m.role, truncate(&m.content.as_text(), 500)))
            .collect();
        (turns, user_count, assistant_count)
    };
    if turns.is_empty() {
        return "📋 当前会话还没有用户与助手的往来，没有可回顾的内容。".to_string();
    }
    let stats = recap_stats(user_count, assistant_count);
    // 只取最近 40 条：整份历史塞进去，回顾请求自己就会顶满上下文
    let skip = turns.len().saturating_sub(RECAP_MAX_TURNS);
    let prompt = recap_prompt(&turns[skip..].join("\n"));
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return format!("📋 回顾降级（还没有可用的模型提供商）：\n{stats}");
    }
    let request = ChatRequest::new("default", vec![ModelChatMessage::user(&prompt)]);
    drop(router);
    // 引擎归一 B1：纳入 PrepareRequest Gate + ModelRouter failover。
    match crate::commands::chat::gated_gui_chat(state, request).await {
        Ok(response) => match response.choices.into_iter().next() {
            Some(choice) => format!("📋 会话回顾\n{}", choice.message.content.as_text()),
            None => format!("📋 模型返回空响应，降级为统计：\n{stats}"),
        },
        Err(e) => format!("📋 回顾生成失败（{e}），降级为统计：\n{stats}"),
    }
}

/// 回顾时铺进提示词的往来条数上限
const RECAP_MAX_TURNS: usize = 40;

/// 回顾提示词：与 REPL 的 /recap 同文，守卫测试逐条比对，避免两端问出不同的东西
fn recap_prompt(conversation: &str) -> String {
    format!(
        "请为以下对话生成一个简洁的回顾摘要，包括：\n1. 讨论的主要话题\n2. 已完成的工作\n3. 未完成的任务\n4. 重要的决策和结论\n\n对话内容:\n{conversation}"
    )
}

fn recap_stats(user_count: usize, assistant_count: usize) -> String {
    format!(
        "  用户消息：{user_count} 条\n  助手回复：{assistant_count} 条\n提示：模型可用时 /recap 会给出话题、已完成、未完成任务与结论。"
    )
}

/// `/output-style`：写 `config.agent.output_style`（AgentLoop 每轮从配置克隆，下一句即生效）
async fn output_style_action(
    state: Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    args: &str,
) -> Outcome {
    let value = args.trim();
    let current = {
        let config = state.config.read().await;
        output_style_label(&config.agent.output_style)
    };
    let notice = if value.is_empty() {
        format!(
            "🎨 输出风格：{current}\n可选 default / explanatory / learning；其它文本会作为自定义指令整段注入。\n设置页「模型」里是同一个字段（下拉 + 自定义指令框）。用法：/output-style <风格>"
        )
    } else {
        match crate::commands::config::set_config_impl(
            &state,
            "output_style".to_string(),
            value.to_string(),
        )
        .await
        {
            Ok(()) => {
                send_ui(app, "config-changed", None, None);
                format!(
                    "🎨 输出风格已设为 {value}（原：{current}）\n写入用户级 config.toml，下一轮消息起生效；要回到默认用 /output-style default。"
                )
            }
            Err(e) => format!("❌ 设置输出风格失败：{e}"),
        }
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

fn output_style_label(style: &sinocode_core::config::OutputStyle) -> String {
    use sinocode_core::config::OutputStyle as O;
    match style {
        O::Default => "default".to_string(),
        O::Explanatory => "explanatory".to_string(),
        O::Learning => "learning".to_string(),
        O::Custom { instructions } => format!("自定义：{instructions}"),
    }
}

/// 只给指引、GUI 不代做的外部能力。文案必须落到真实存在的入口：
/// 面板名、快捷键、CLI 子命令与参数都要能在仓库里对上，编出来的标志会让用户复制即报错。
fn gui_guidance_text(name: &str, args: &str) -> String {
    let extra = if args.is_empty() {
        String::new()
    } else {
        format!("\n（你输入了：{args}）")
    };
    let base = match name {
        "import" => "📥 GUI 里没有会话导入入口，用 CLI 导（只接受 sinocode-session-jsonl v1，即 `sinocode session export <会话ID> jsonl` 产出的文件）：\n  sinocode session import <文件.jsonl>\n  sinocode session import <文件.jsonl> --id <会话ID>\n导入后回到这里：/sessions 或会话历史面板（Ctrl+Shift+E）能看到，用 /resume <会话ID> 打开。".to_string(),
        "share" => "🔗 GUI 没有云端分享链接，分发靠导出文件：\n  /export <文件.md>            当前对话导出到项目里（Markdown/JSON 都支持）\n  sinocode session export <会话ID> markdown   命令行导出\n导出物自己发出去即可；/sessions 能查到会话 ID。".to_string(),
        "batch" => "⚙️ /batch 需要 git worktree 隔离与并行子进程，只有 CLI/REPL 有：直接运行 sinocode（不带 --tui），在提示符里 /batch 任务1 | 任务2 | 任务3。\nGUI 里的等效做法：一条消息列出多个任务（生成期收到的消息进入队列按序跑），或用 /ultra 提高子代理并发。".to_string(),
        "login" => "🔑 提供商与 API Key 在设置页「模型」里配（新增/编辑提供商、密钥与环境变量都在那一页）。\n命令行方式（与 GUI 共用 ~/.sinocode/config.toml）：\n  sinocode provider list\n  sinocode provider add --name <名称> --base-url <地址> --model <模型> --api-key-env <环境变量名>\n  sinocode provider test <名称>".to_string(),
        "logout" => "🚪 移除提供商或换密钥请在设置页「模型」里改（提供商条目与密钥池）。\n命令行：\n  sinocode provider remove <名称> --yes\n  sinocode provider list".to_string(),
        "upgrade" => "⬆️ 检查与安装新版在设置页「更新」里做（下载、安装、重启都在 GUI 流程内）。\n命令行：\n  sinocode --check-update      只检查\n  sinocode --auto-update       检查并下载安装当前平台包\n发布页：https://github.com/chydroid/sinocode/releases".to_string(),
        "feedback" => "📮 反馈渠道：https://gitee.com/chydroid/sinocode/issues\n请附上 /doctor 的输出、/changelog 里的版本号与复现步骤。".to_string(),
        "ide" => "🧩 SinoCode 没有 IDE 扩展，也没有 `--ide` 参数（这个标志不存在，照抄会报错）。\n你现在用的 GUI 就自带文件树、编辑器、内置终端与 Diff 面板；要终端形态就跑 `sinocode --tui`。".to_string(),
        "vim" => "⌨️ GUI 编辑器没有 vim 键位模式：界面快捷键写在前端，/hotkeys 看当前生效的那份清单（已打开命令面板，可搜索动作）。\n终端侧的 Normal/Editing 两态在 TUI 里用 Esc 切换，键位可用 ~/.sinocode/keybindings.json 覆盖。".to_string(),
        "statusline" => "📊 GUI 状态栏由前端组件固定（模型 / 模式 / Token / 推理强度 / 主题），没有自定义配置项。\n要改布局：gui/src/components/StatusBar.tsx；TUI 的状态栏在 crates/sinocode-cli/src/tui/render.rs。".to_string(),
        "terminal-setup" => "🖥 这条命令是给终端客户端的建议，GUI 不接管终端渲染（内置终端面板用 Ctrl+` 开）。\nCLI/TUI 侧：优先 Windows Terminal / iTerm2 / kitty 等支持真彩色与 bracketed paste 的终端；End/Home 被占用时可在 keybindings.json 重绑。".to_string(),
        "install-github-app" => "🔐 本仓库主站在 Gitee，没有 GitHub App 安装流程。\n确实要接 GitHub 时，在对话里让智能体跑 gh CLI（先 `gh auth login`），GUI 没有独立面板。".to_string(),
        "pr-comments" => "💬 GUI 没有 PR 评论面板，走 gh CLI：在对话里发送 `gh pr view <PR编号> --comments`（需要 gh 已登录），或在内置终端里直接跑。".to_string(),
        "privacy-settings" => "🕵️ SinoCode 没有遥测，也没有 config.toml 的 `[privacy]` 段（这个键不存在，写了会报未知配置项）。\n留在本地的数据与清理方式：\n  - 会话记录 ~/.sinocode/sessions/（sinocode session delete <会话ID>）\n  - 运行日志与崩溃日志在应用数据目录的 logs 下\n  - 记忆库 ~/.sinocode/memory/（GUI 记忆面板 Ctrl+Shift+Y 可看可删）\nAPI Key 以环境变量名或明文写在用户级 config.toml，不会外发。".to_string(),
        "simplify" => "🧹 /simplify 由只读子代理执行（core 的 AgentLoop::execute_simplify），而 GUI 的斜杠分发跑在智能体轮次开始之前，起不了那个子代理。\nGUI 里的等效做法：/review <文件> 拿多维度审查（含可维护性），或直接发一句「分析 <文件> 的复杂度与冗余，按原始/简化两段代码给建议」。\n要原样行为：在终端运行 sinocode（不带 --tui），在提示符里 /simplify <文件>。".to_string(),
        "agent" => "🤖 /agent 会按 Agent 定义切模型与工具集，这条执行链只在 REPL 里有：运行 sinocode（不带 --tui）后 /agent <名称> [参数]。\nGUI 里 /agents 列出已加载的 Agent 及所在目录（项目 .sinocode/agents、.claude/agents 与 ~/.sinocode/agents）；把那份 .md 正文贴进对话，智能体会按同一个角色工作，但 GUI 不替它换模型、也不收工具权限。\n命令行一次性执行：sinocode -p \"<提示词>\"。".to_string(),
        "schedule" => "⏱ GUI 已接入常驻调度器：到点任务会真跑（载荷是斜杠命令就按命令执行、否则当作一条用户消息发给模型），忙时排队、闲时执行。任务持久化在 ~/.sinocode/scheduled_tasks.json，跨 GUI/TUI/REPL 共享，同一时刻由抢到触发锁的那个宿主统一触发（不会多进程各跑一遍）。在「定时任务」面板里新建 / 启停 / 删除：cron（如 */5 * * * *）、固定间隔（如 5m）或一次性延迟。\nREPL（终端 sinocode，不带 --tui）与 TUI 也会触发同一张表。".to_string(),
        "loop" => "🔁 /loop 与 /schedule 共用同一个调度器：到点按间隔重复执行载荷，一轮推理进行中会排队等它结束。GUI 已接入常驻调度器，到点任务会真跑（忙排闲跑），任务持久化在 ~/.sinocode/scheduled_tasks.json 跨 GUI/TUI/REPL 共享，由抢到触发锁的宿主统一触发。\n只想在一次对话里连续推进多步：把步骤与验收条件写清发给智能体，中途可用 /status 看进展。".to_string(),
        "ambient" => "🌗 /ambient 启动后台自主循环：REPL 里到点的一轮会把目标注入会话、让模型推进一步，受轮次/时长/成本/连续错误四类上限约束，状态只存在那个进程里。GUI 没有对应面板，GUI 里不会触发。\n想「等某个条件成立再继续」：把判定条件写进消息，智能体会用工具去查；真要跨进程周期性巡检，用系统计划任务按点跑 sinocode -p \"<提示词>\"。".to_string(),
        other => format!(
            "/{other} 需要 CLI 或外部基础设施，GUI 没有对应执行链；请在终端里运行 sinocode（TUI/REPL 都支持），/help 看 GUI 已接入的命令。"
        ),
    };
    format!("{base}{extra}")
}

/// RFC3339 → 「月-日 时:分」；解析失败时原样截断，不让一条脏时间把命令整体打回
fn short_time(rfc3339: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| rfc3339.chars().take(16).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 下拉补进来的每条命令，GUI 必须真的能执行。「列表里有、按下去报未知命令」
    /// 是 GUI 过去整批命令的假动作，从源头拦住比事后解释便宜。
    #[test]
    fn appended_commands_are_all_executable_in_gui() {
        let mut out = list_commands_with_category();
        let baseline = out.len();
        append_gui_commands(&mut out);
        for cmd in &out[baseline..] {
            assert!(
                gui_executable(&cmd.name),
                "下拉补进了 GUI 执行不了的 /{}",
                cmd.name
            );
        }
    }

    /// 别名与规范名走同一条分发路径：/h 必须和 /help 一样能用，否则补全里点别名
    /// 会得到一句「尚未接入 GUI」，而规范名却工作正常。
    #[test]
    fn aliases_reach_the_same_route_as_their_canonical_name() {
        for spec in catalog::COMMANDS {
            if route(spec.name).is_none() {
                continue;
            }
            for alias in spec.aliases {
                assert!(
                    routed(alias).is_some(),
                    "别名 /{alias} 没有归到 /{} 的分发目标",
                    spec.name
                );
                assert!(gui_executable(alias), "别名 /{alias} 被判为 GUI 不可执行");
            }
        }
    }

    /// 路由表的名字必须都在共享目录里且只登记一次：写错一个字母的命令既不进下拉、
    /// 也永远不会被触发，只会作为死代码躺在 dispatch 里。
    #[test]
    fn routed_names_exist_in_the_catalog_and_are_registered_once() {
        let mut seen = HashSet::new();
        for (name, _) in ROUTES {
            assert!(
                catalog::canonical(name).is_some(),
                "路由表登记了目录里没有的 /{name}"
            );
            assert!(seen.insert(*name), "路由表重复登记 /{name}");
        }
    }

    /// `/plugin` 是 `/plugins` 的别名，必须归到同一路由（聊天安装入口靠它）。
    #[test]
    fn plugin_alias_routes_to_plugins() {
        assert!(matches!(routed("plugin"), Some(Route::Plugins)));
    }

    /// `/plugin install` 目标解析：旗标提取与 Git 源判定。
    #[test]
    fn plugin_install_target_parses_flags_and_git_urls() {
        let (t, all, git) = parse_install_target("https://github.com/x/y --all");
        assert_eq!(t, "https://github.com/x/y");
        assert!(all && git);
        let (t, all, git) = parse_install_target("demo-skill@anthropic-official");
        assert_eq!(t, "demo-skill@anthropic-official");
        assert!(!all && !git);
        let (t, _, git) = parse_install_target("owner/repo --git");
        assert_eq!(t, "owner/repo");
        assert!(git);
        let (_, _, git) = parse_install_target("git@github.com:x/y.git");
        assert!(git);
        let (t, _, git) = parse_install_target("demo-skill");
        assert_eq!(t, "demo-skill");
        assert!(!git);
    }

    /// 用法文案必须覆盖全部子命令，否则用户不知道聊天里能装。
    #[test]
    fn plugin_usage_lists_subcommands() {
        let text = plugin_usage_text();
        for sub in ["list", "search", "marketplace", "install"] {
            assert!(text.contains(sub), "/plugin 用法缺少 {sub}");
        }
    }

    /// 聊天安装与面板安装共用同一热加载路径：impl 里丢了 reload_plugin_runtime，
    /// /plugin install 装完的技能就不会进运行时，@ 菜单也找不到。
    #[test]
    fn plugin_install_impls_keep_hot_reload() {
        let src = include_str!("marketplace.rs");
        let market_impl = src
            .split("fn install_skill_from_marketplace_impl")
            .nth(1)
            .expect("市场安装 impl 不见了");
        let market_body = market_impl
            .split("fn install_skill_from_git_impl")
            .next()
            .unwrap();
        assert!(
            market_body.contains("reload_plugin_runtime"),
            "市场安装 impl 丢了热加载"
        );
        let git_impl = src
            .split("fn install_skill_from_git_impl")
            .nth(1)
            .expect("Git 安装 impl 不见了");
        assert!(
            git_impl.contains("reload_plugin_runtime"),
            "Git 安装 impl 丢了热加载"
        );
    }

    /// 帮助与下拉同源：GUI 未接入的命令不出现在 /help 列表里
    #[test]
    fn help_text_omits_commands_gui_cannot_run() {
        let text = gui_help_text("");
        for spec in catalog::COMMANDS {
            if gui_executable(spec.name) {
                continue;
            }
            assert!(
                !text.contains(&format!("/{:<16}", spec.name)),
                "/help 列出了 GUI 未接入的 /{}",
                spec.name
            );
        }
    }

    /// 目录条目与枚举条目合并后不能重名，否则下拉会出现两条同名命令
    #[test]
    fn completion_list_has_no_duplicate_names() {
        let mut out = list_commands_with_category();
        append_gui_commands(&mut out);
        let mut seen = HashSet::new();
        for cmd in &out {
            assert!(
                seen.insert(cmd.name.clone()),
                "补全列表出现重名 /{}",
                cmd.name
            );
        }
    }

    /// `/config` 的「常用键」清单必须全是 `set_config` 认得的分支：白名单外的键
    /// 会被回一句「未知的配置项」，清单里列一个就是命令自己在教用户怎么踩空。
    #[test]
    fn config_hint_lists_only_keys_set_config_accepts() {
        let set_config_src = include_str!("config.rs");
        let keys = CONFIG_KEY_HINT
            .split('：')
            .nth(1)
            .expect("常用键清单应为「常用键：a、b…」格式")
            .split('、')
            .map(str::trim)
            .filter(|k| !k.is_empty());
        let mut counted = 0;
        for key in keys {
            assert!(
                set_config_src.contains(&format!("\"{key}\" =>")),
                "/config 提示了 set_config 不认的键：{key}"
            );
            counted += 1;
        }
        // 分隔符被改动时上面会静默解析出 0~1 个键，断言锚点本身还在
        assert!(counted >= 10, "只解析出 {counted} 个键，清单格式可能变了");
    }

    /// deny/ask 走的是 GUI 执行链读不到的 `permissions.json`，回复里不能出现
    /// 任何「已经拦住/已经写入」的口气——假的安全感比一句「做不到」危险得多。
    #[test]
    fn cli_side_rule_refusal_never_claims_success() {
        let notice = cli_side_rules_notice("deny", "rm -rf*");
        assert!(notice.contains("permissions.json"), "要说清去哪份文件改");
        assert!(notice.contains("rm -rf*"), "要回显用户想加的规则");
        for lie in ["已添加", "已写入", "已生效", "已拦住", "✅"] {
            assert!(
                !notice.contains(lie),
                "deny 列表的拒绝文案里出现了「{lie}」，会被读成已经生效"
            );
        }
    }

    /// GUI 的键位硬编码在前端，与 TUI 的 keymap.toml 是两套。这句话被删掉后
    /// `/hotkeys` 就成了「改了键位表却没反应」的悬案现场。
    #[test]
    fn hotkeys_text_says_keymap_is_cli_only() {
        let text = hotkeys_text();
        assert!(text.contains("keymap.toml"), "/hotkeys 不再说明键位来源");
        assert!(text.contains("Ctrl+Shift+P"), "/hotkeys 少了实际键位");
        assert!(
            !text.contains('\u{3000}'),
            "全角空格会被 rustfmt 判为未跳过的空白字符，用普通缩进"
        );
    }

    /// 登记成 `Route::Guide` 的命令必须有自己的文案。只加路由行、忘了写文案，
    /// 用户点下去得到的是一句对谁都不负责的兜底废话。
    #[test]
    fn every_guide_route_has_purpose_built_copy() {
        let fallback = gui_guidance_text("这个名字不在任何分支里", "");
        let mut checked = 0;
        for (name, target) in ROUTES {
            if !matches!(*target, Route::Guide) {
                continue;
            }
            let text = gui_guidance_text(name, "");
            checked += 1;
            assert!(!text.trim().is_empty(), "/{name} 的指引是空的");
            assert_ne!(text, fallback, "/{name} 只有兜底文案，没写 GUI 的实际去处");
        }
        assert!(
            checked >= 10,
            "只扫到 {checked} 条指引命令，路由表格式可能变了"
        );
    }

    /// 指引里的每个入口都要真实存在：编一个 `sinocode --ide` 这样的标志，用户照抄
    /// 就报错。同时每条指引必须指向一个能落地动作的地方（面板/快捷键/CLI/仓库文件）。
    #[test]
    fn gui_guidance_cites_only_interfaces_that_exist() {
        const FABRICATED: &[&str] = &[
            "sinocode --ide",
            "config set output.style",
            "sinocode /batch",
            "install <名称|git URL>",
        ];
        let mut checked = 0;
        for (name, target) in ROUTES {
            if !matches!(*target, Route::Guide) {
                continue;
            }
            let text = gui_guidance_text(name, "示例参数");
            checked += 1;
            for bad in FABRICATED {
                assert!(
                    !text.contains(bad),
                    "/{name} 的指引里出现了不存在的接口：{bad}"
                );
            }
            assert!(
                text.contains("（你输入了：示例参数）"),
                "/{name} 吞掉了用户带的参数"
            );
            assert!(
                text.contains("设置页")
                    || text.contains("面板")
                    || text.contains("sinocode")
                    || text.contains("Ctrl+")
                    || text.contains("gui/src")
                    || text.contains("https://"),
                "/{name} 的指引没指向任何真实入口"
            );
        }
        assert!(
            checked >= 10,
            "只扫到 {checked} 条指引命令，路由表格式可能变了"
        );
    }

    /// GUI 的 `/recap` 是另起一次模型调用，提示词一旦和 REPL 分叉，同一个会话在两
    /// 端会回顾出不同的东西，而用户看不出差别。逐段比对真实来源，改一端漏另一端
    /// 当场失败。
    #[test]
    fn recap_prompt_asks_for_the_same_four_things_as_the_repl() {
        let repl_src = include_str!("../../../../crates/sinocode-cli/src/repl/status.rs");
        let compact: String = repl_src.chars().filter(|c| !c.is_whitespace()).collect();
        let prompt = recap_prompt("<会话记录>");
        // 只比问题本身：「对话内容:」之后是喂进去的历史，REPL 源码里当然没有
        let head = prompt
            .split("对话内容:")
            .next()
            .expect("回顾提示词应以「对话内容:」接上正文");
        let mut checked = 0;
        for line in head.lines().filter(|line| !line.trim().is_empty()) {
            let key = line.replace(' ', "");
            assert!(
                compact.contains(&key),
                "GUI 的 /recap 提示词与 REPL 分叉，REPL 里没有这句：{line}"
            );
            checked += 1;
        }
        assert!(checked >= 5, "只比对了 {checked} 行，提示词格式可能变了");
        assert!(
            prompt.ends_with("对话内容:\n<会话记录>"),
            "回顾提示词应以「对话内容:」接上正文"
        );
    }

    /// 空会话不能显示成「开头几条消息：（什么都没有）」——用户会以为历史被删了。
    #[test]
    fn preview_of_an_empty_session_says_so() {
        let text = preview_message_lines(&[]);
        assert!(text.contains("没有消息记录"), "{text}");
        assert!(!text.contains("开头几条消息"), "{text}");
    }

    /// 预览只铺前 3 条并交代剩余条数：整份历史既没必要，也会把面板刷满。
    #[test]
    fn preview_shows_three_messages_and_counts_the_rest() {
        let messages: Vec<ModelChatMessage> = (0..5)
            .map(|i| ModelChatMessage::user(format!("第 {i} 条消息内容")))
            .collect();
        let text = preview_message_lines(&messages);
        assert!(text.contains("第 0 条消息内容"), "{text}");
        assert!(text.contains("第 2 条消息内容"), "{text}");
        assert!(!text.contains("第 3 条消息内容"), "第 4 条不该铺开：{text}");
        assert!(text.contains("还有 2 条"), "剩余条数要说清：{text}");
        assert!(text.contains("/resume"), "要给出接着聊的入口：{text}");
    }

    /// schedule / loop 现在走 Route::Schedule（GUI 已接常驻调度器 + 定时任务面板），
    /// 只有 ambient 仍是 Route::Guide（GUI 没有对应面板）。守卫分别断言两端文案。
    #[test]
    fn scheduling_guidance_marks_gui_wired_and_ambient_repl_only() {
        // schedule / loop：GUI 已接入常驻调度器 + 面板，不能再写「GUI 里不会触发」
        for name in ["schedule", "loop"] {
            let text = gui_guidance_text(name, "");
            assert!(
                text.contains("已接入常驻调度器"),
                "/{name} 的指引没说明 GUI 已接入调度器：{text}"
            );
            assert!(
                !text.contains("GUI 里不会触发"),
                "/{name} 仍写着「GUI 里不会触发」的过时说法：{text}"
            );
            assert!(
                !text.contains("登记了不会自动执行") && !text.contains("没有执行循环"),
                "/{name} 的指引还在用「哪儿都不执行」的过时说法：{text}"
            );
        }
        // ambient：GUI 仍没有执行端，必须说清「GUI 里不会触发」
        let text = gui_guidance_text("ambient", "");
        assert!(
            text.contains("GUI 里不会触发"),
            "/ambient 的指引没交代 GUI 端不执行：{text}"
        );
    }

    /// 指引类命令在 `/help <命令>` 里不能写「GUI 已接入，可直接使用」——它不替用户
    /// 登录、不替用户导入，这样写会让用户在现场等一个永远不会发生的动作。
    #[test]
    fn help_detail_marks_guide_commands_as_advice_only() {
        let text = command_detail("login");
        assert!(text.contains("只给指引"), "/help login 没说清 GUI 不代做");
        assert!(
            !text.contains("可直接使用"),
            "/help login 承诺了 GUI 做不到的动作"
        );
        // 真接入的命令仍然要说「可用」，否则守卫把两类命令一起抹平也测不出来
        assert!(
            command_detail("sessions").contains("可直接使用"),
            "/help sessions 的接入状态说明丢了"
        );
    }

    /// 没有卡片在等时，核心的错误必须原样转达。把 `/approve` 写成「已放行」，
    /// 用户会以为被拦下的工具已经在跑。
    #[test]
    fn approval_relay_keeps_the_core_error_and_never_fakes_a_decision() {
        let empty = approval_notice(Err("当前没有等待审批的操作".to_string()), true);
        assert!(
            empty.contains("当前没有等待审批的操作"),
            "核心的错误被改写了，用户看不出真实原因"
        );
        for lie in ["已批准", "已放行", "已拒绝", "✅", "⛔"] {
            assert!(
                !empty.contains(lie),
                "无待审批时的 /approve 回复里出现了「{lie}」"
            );
        }
        assert!(approval_notice(Ok(()), true).contains("✅"));
        assert!(approval_notice(Ok(()), false).contains("已拒绝"));
    }

    /// `/plan` 只切 `state.mode_state`（机制 A）；设置页的勾是 `config.agent.plan_mode`
    /// （机制 B/C）的真相源，执行链确实读取它、不是空勾。两套开关正交且 `/plan`
    /// 不联动 B/C，文案不该指向设置页，避免用户误以为勾选会跟着变。
    #[test]
    fn plan_notice_reports_modes_and_stays_off_the_settings_switch() {
        let text = plan_notice(AgentMode::Build, AgentMode::Plan);
        assert!(text.contains("构建模式"), "没说清从哪个模式离开");
        assert!(text.contains("计划模式"), "没说清进了哪个模式");
        assert!(text.contains("只读"), "没说清 Plan 到底拦什么");
        assert!(
            !text.contains("设置页"),
            "/plan 不会动设置页的勾选，文案别指向它"
        );
    }

    /// `/showplan` 读的是核心计划写盘的那个目录。两边路径拼错一处，命令不会报错，
    /// 只会永远回一句「还没有写盘的计划」——所以直接盯住核心那侧的字面量。
    #[test]
    fn showplan_reads_the_directory_the_core_plan_writer_uses() {
        let core = include_str!("../../../../crates/sinocode-core/src/agent/review.rs");
        assert!(
            core.contains("join(\"plans\")"),
            "核心的计划目录变了，/showplan 的读取路径要跟着改"
        );
        assert!(
            core.contains("plan_{}.md"),
            "核心的计划文件名格式变了，/showplan 的 plan_ 前缀过滤要跟着改"
        );
    }

    /// 「执行」行来自共享 kind，说的是 CLI/TUI 的现实。GUI 真执行却仍写着「需要
    /// 外部基础设施」，用户等的就是一个永远不会发生的动作；重写时也不能吃掉别名行。
    #[test]
    fn help_detail_execution_line_follows_gui_behaviour() {
        for name in ["plugins", "output-style", "task-graph", "skills"] {
            let text = command_detail(name);
            assert!(
                text.contains("GUI 本地执行"),
                "/{name} 在 GUI 里真执行，「执行」行却还写着指引：{text}"
            );
            assert!(
                !text.contains("外部基础设施"),
                "/{name} 的「执行」行没被重写：{text}"
            );
        }
        assert!(
            command_detail("output-style").contains("别名：/style"),
            "重写执行行时吃掉了别名行"
        );
        assert!(
            command_detail("login").contains("只给指引"),
            "/help login 丢了指引标记"
        );
    }

    /// 技能与任务图的文案在取数据之前就写死，最容易说假话：空清单不能报计数，
    /// 无任务时不能留一句好看的「总计 0」。
    #[test]
    fn skills_and_task_graph_copy_stay_honest_when_empty() {
        let empty = skills_list_text(&[]);
        assert!(empty.contains("没有已加载的技能"));
        assert!(
            empty.contains("plugin install"),
            "要给出真实可执行的安装路径"
        );
        assert!(!empty.contains("共 0 个"), "空清单不该报出计数行");

        let skill = crate::dto::SkillBrief {
            name: "tdd".to_string(),
            description: "测试驱动开发".to_string(),
        };
        let text = skills_list_text(&[skill]);
        assert!(
            text.contains("共 1 个") && text.contains("tdd"),
            "清单里要回显技能名"
        );
        assert!(text.contains("@skill:"), "要给出 GUI 里真能用的调用方式");

        let none = crate::dto::TaskGraphDto {
            total: 0,
            pending: 0,
            running: 0,
            waiting: 0,
            sleeping: 0,
            completing: 0,
            terminal: 0,
            blocked: 0,
            last_seq: None,
            skipped: 0,
            lines: vec![],
        };
        let text = task_graph_summary(&none, "abc123");
        assert!(text.contains("没有任务记录"));
        assert!(text.contains("/tasks"), "要说清和待办清单不是一回事");
        assert!(!text.contains("总计"), "没有任务时不要报计数行");

        let line = crate::dto::TaskGraphLineDto {
            id: "t1".to_string(),
            kind: "agent".to_string(),
            state: "waiting".to_string(),
            phase: None,
            waiting_on: vec!["t0".to_string()],
            sleeping_until_ms: None,
            background: false,
            abort_reason: None,
            restarts: 0,
            outcome_status: None,
            outcome_message: None,
            blocked: Some("task_too_old".to_string()),
            parent: None,
        };
        let mut some = none.clone();
        some.total = 3;
        some.waiting = 1;
        some.blocked = 1;
        some.lines = vec![line];
        let text = task_graph_summary(&some, "abc123");
        assert!(
            text.contains("t1") && text.contains("task_too_old") && text.contains("阻塞 1 个"),
            "任务行与派生阻塞原因没进摘要：{text}"
        );
    }
}
