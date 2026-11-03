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

use sinocode_core::slash_catalog::{self as catalog, Category, CommandSpec, Surface};
use sinocode_core::slash_commands::{list_commands_with_category, CommandInfo, SlashCommand};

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
    Status,
    Find,
    Diff,
    ToolsAudit,
    Doctor,
    History,
    Changelog,
}

/// 命令名 → 分发目标。表驱动，守卫测试据此核对「每条路由的名字都在目录里」。
const ROUTES: &[(&str, Route)] = &[
    ("help", Route::Help),
    ("sessions", Route::Sessions),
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
    ("status", Route::Status),
    ("find", Route::Find),
    ("diff", Route::Diff),
    ("tools-audit", Route::ToolsAudit),
    ("doctor", Route::Doctor),
    ("history", Route::History),
    ("changelog", Route::Changelog),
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
}

fn send_ui(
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
    s.push_str("提示：本地命令在 GUI 内直接执行；提示词类命令会展开后交给模型。");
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
        text.push_str(if gui_executable(spec.name) {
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
pub(crate) async fn dispatch(
    state: tauri::State<'_, Arc<AppState>>,
    app: &tauri::AppHandle,
    session_id: &str,
    name: &str,
    args: &str,
) -> Outcome {
    let Some(target) = routed(name) else {
        // 未接入的名字交回调用方：项目自定义命令文件优先，都没有才说「去哪用」
        return Outcome::Continue;
    };
    let notice = match target {
        Route::Help => {
            let project_root = crate::commands::util::get_project_root(&state).await;
            if args.trim().is_empty() {
                gui_help_text(&project_root)
            } else {
                command_detail(args.trim())
            }
        }
        Route::Sessions => sessions_text(&state, args).await,
        Route::Session => session_text(&state).await,
        Route::Checkpoints => checkpoints_text(&state).await,
        Route::Tree => tree_text(&state).await,
        Route::Name => rename_text(&state, app, args).await,
        Route::Resume => return resume(state, app, session_id, args).await,
        Route::Fork => return fork_text(state, app, session_id).await,
        Route::New => {
            send_ui(app, "new-session", None, None);
            "🆕 已新建对话。原会话仍在磁盘上，用 /sessions 找回。".to_string()
        }
        Route::Model => return model_action(state, app, session_id, args).await,
        Route::Models => {
            send_ui(app, "open-model-menu", None, None);
            "🧭 已打开模型选择器；也可以直接 /model <模型名> 切换。".to_string()
        }
        Route::Provider => provider_text(&state).await,
        Route::Think => return think_action(state, app, session_id, args).await,
        Route::Effort(level) => return apply_effort(state, app, session_id, level).await,
        Route::Context => context_text(&state).await,
        Route::Status => status_text(&state).await,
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
        Route::Diff => diff_text(&state).await,
        Route::ToolsAudit => tools_audit_text(&state),
        Route::Doctor => doctor_text(&state).await,
        Route::History => history_text(&state, args).await,
        Route::Changelog => changelog_text(&state).await,
    };
    emit_system_event(app, session_id, notice);
    Outcome::Handled
}

/// 会话按更新时间倒序（`/resume <序号>` 与列表必须同一套顺序，否则序号指向别的会话）
async fn sorted_sessions(
    state: &tauri::State<'_, Arc<AppState>>,
) -> Vec<crate::dto::SessionMetadataFront> {
    let mut items = crate::commands::session::list_sessions(state.clone())
        .await
        .unwrap_or_default();
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
}

/// `/sessions [关键词]`：不带参数列本项目，带关键词跨项目按标题/ID 搜索
async fn sessions_text(state: &tauri::State<'_, Arc<AppState>>, args: &str) -> String {
    let keyword = args.trim();
    let (items, scope) = if keyword.is_empty() {
        (sorted_sessions(state).await, "本项目")
    } else {
        match crate::commands::session::search_sessions(state.clone(), keyword.to_string()).await {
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
async fn session_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
    let id = state.current_session_id.read().await.clone();
    let meta = state.current_session_meta.read().await.clone();
    let count = state.current_messages.read().await.len();
    let model = state.config.read().await.general.default_model.clone();
    let root = crate::commands::util::get_project_root(state).await;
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
pub(crate) async fn checkpoints_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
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
async fn tree_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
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
    state: tauri::State<'_, Arc<AppState>>,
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
    let items = sorted_sessions(&state).await;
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
async fn fork_text(
    state: tauri::State<'_, Arc<AppState>>,
    app: &tauri::AppHandle,
    session_id: &str,
) -> Outcome {
    let Some(source) = state.current_session_id.read().await.clone() else {
        emit_system_event(
            app,
            session_id,
            "❌ 当前会话还没保存，先 /save 或发一条消息再分支。".to_string(),
        );
        return Outcome::Handled;
    };
    match crate::commands::session::branch_session(state.clone(), source.clone()).await {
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
async fn rename_text(
    state: &tauri::State<'_, Arc<AppState>>,
    app: &tauri::AppHandle,
    args: &str,
) -> String {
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
    send_ui(app, "rename-session", Some(&id), Some(title));
    format!("✏️ 会话已命名为「{title}」。")
}

/// `/model [模型名]`：无参打开选择器；带参先在后端校验，再交给前端落地。
///
/// 切换动作留在前端做：选中值的形态（`provider/model`）、持久化 default_model +
/// default_provider、以及下拉高亮都由同一段逻辑负责，后端另写一份必然分叉。
async fn model_action(
    state: tauri::State<'_, Arc<AppState>>,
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
    let models = crate::commands::config::list_available_models(state)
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
    state: tauri::State<'_, Arc<AppState>>,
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
/// 这里只负责回显并通知状态栏重新读取，避免第二套持久化。
async fn apply_effort(
    state: tauri::State<'_, Arc<AppState>>,
    app: &tauri::AppHandle,
    session_id: &str,
    level: &str,
) -> Outcome {
    match crate::commands::effort::set_effort_level(state, level.to_string()).await {
        Ok(display) => {
            send_ui(app, "effort-changed", None, Some(&display));
            emit_system_event(
                app,
                session_id,
                format!("🧠 推理强度已设为 {display}，下一条消息生效（状态栏「思考」同步）。"),
            );
        }
        Err(e) => emit_system_event(
            app,
            session_id,
            format!("❌ {e}\nGUI 的档位与状态栏一致：none / low / medium / high / xhigh。"),
        ),
    }
    Outcome::Handled
}

/// `/provider`：当前提供商与能力
async fn provider_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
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
fn tool_definition_chars(state: &tauri::State<'_, Arc<AppState>>) -> Vec<(String, usize)> {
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
            .map(|s| s.chars().count())
            .unwrap_or(0);
            (tool.name.clone(), json)
        })
        .collect()
}

/// `/context`：估算上下文占用与剩余空间
async fn context_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
    let chars: usize = state
        .current_messages
        .read()
        .await
        .iter()
        .map(|m| m.content.as_text().chars().count())
        .sum();
    let tools = tool_definition_chars(state);
    let tool_chars: usize = tools.iter().map(|(_, chars)| chars).sum();
    let estimate = (chars + tool_chars) / 3;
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
        "📊 上下文估算\n  消息字符：{chars}\n  工具定义字符：{tool_chars}（{} 个工具）\n  估算 Token：{estimate}\n  上下文窗口：{}\n",
        tools.len(),
        if window == 0 { "未知".to_string() } else { window.to_string() }
    );
    if window > 0 {
        let used = estimate as f64 / window as f64 * 100.0;
        s.push_str(&format!(
            "  估算占用：{used:.1}%\n  剩余约：{}\n",
            window.saturating_sub(estimate)
        ));
    }
    s.push_str(&format!(
        "  已压缩次数：{compactions}\n提示：/compact 让模型压缩上下文；Token 记账见 /cost。"
    ));
    s
}

/// `/status`：模型、模式、会话、Token 与项目根
async fn status_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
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
    let root = crate::commands::util::get_project_root(state).await;
    format!(
        "📡 状态\n  模型：{model}\n  提供商：{provider_name}\n  推理强度：{effort}\n  模式：{mode}\n  消息数：{messages}\n  工具数：{tool_count}\n  上下文窗口：{}\n  会话：{session}\n  项目：{root}\n提示：Token 与费用见 /cost，上下文占用见 /context。",
        if window == 0 { "未知".to_string() } else { window.to_string() }
    )
}

/// `/diff`：工作区变更摘要（完整 diff 在「变更」面板里看）
async fn diff_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
    let dir = crate::commands::util::get_project_root(state).await;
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
fn tools_audit_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
    let mut rows: Vec<(String, usize)> = tool_definition_chars(state)
        .into_iter()
        .map(|(name, chars)| (name, chars / 3))
        .collect();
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
async fn doctor_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
    let version = crate::commands::config::get_version();
    match crate::commands::chat::health_check(state.clone(), None).await {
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
async fn history_text(state: &tauri::State<'_, Arc<AppState>>, args: &str) -> String {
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
async fn changelog_text(state: &tauri::State<'_, Arc<AppState>>) -> String {
    let version = crate::commands::config::get_version();
    let root = crate::commands::util::get_project_root(state).await;
    let path = std::path::Path::new(&root).join("CHANGELOG.md");
    let mut s = format!("📜 SinoCode GUI {version}\n");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            s.push_str(&format!("更新日志：{}\n最近条目：\n", path.display()));
            for line in text.lines().take(20) {
                s.push_str(&format!("  {line}\n"));
            }
            s = s.trim_end().to_string();
        }
        Err(_) => s.push_str("当前项目里没有 CHANGELOG.md。"),
    }
    s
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
}
