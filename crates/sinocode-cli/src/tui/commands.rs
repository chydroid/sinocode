// =============================================================================
// SinoCode TUI - 斜杠命令目录与处理器
// =============================================================================
// 对标 Pi `core/slash-commands.ts` 与 Claude Code 的 TUI 命令面：
//
// 1. **单一事实源**：命令名、别名、分类、描述、用法集中在 [`COMMANDS`]，
//    `/help`、Tab 补全、分发三处共用同一张表——新增命令不会再出现
//    「补全里有、help 里没有、按下去没反应」的三份真相。
// 2. **本地优先**：能本地完成的（会话保存/恢复、撤销、权限、信任、诊断、
//    上下文统计、推理强度）直接执行，不把命令文本污染进模型上下文。
// 3. **异步不阻塞 UI**：会话读写、检查点、撤销/重做等放到 tokio 任务，
//    结果通过 `AppEvent::CommandNotice` / `SessionLoaded` 回送主循环。
// 4. **需要 CLI 基础设施的命令给出精确指引**（导入/分享/登录/IDE 等），
//    而不是笼统的「暂不支持」。
// =============================================================================

use super::ForkSnapshot;
use super::*;
use chrono::Utc;
use sinocode_core::session_store::{SessionData, SessionStore};
use sinocode_core::slash_commands::{build_prompt, suggest_command, SlashCommand as SC};
use std::future::Future;
use std::path::{Path, PathBuf};

// =============================================================================
// 命令目录
// =============================================================================
// 目录本身（命令名、别名、分类、描述、用法、执行方式）已上移到
// [`sinocode_core::slash_catalog`]——TUI 与 GUI 共用同一张表，避免
// 「补全里有、help 里没有、按下去没反应」在三端各写一份而漂移。
// 本文件只保留 TUI 视角的执行分发与文案包装。

pub(super) use sinocode_core::slash_catalog::{canonical, CommandKind, CommandSpec};

impl App {
    /// 载入会话后回填目标快照与清除墓碑（SessionLoaded / ContinuationLoaded 共用）。
    pub(super) fn apply_loaded_goal_state(
        &mut self,
        goal_state: Option<sinocode_core::session_store::SessionGoalState>,
    ) {
        self.goal_condition = goal_state
            .as_ref()
            .and_then(|state| state.condition().cloned());
        self.goal_restore_suppressed = goal_state.as_ref().is_some_and(|state| state.is_cleared());
        self.goal_evaluations.clear();
    }

    /// 当前运行时目标状态（保存/导出/fork 统一口径）。
    pub(super) fn runtime_goal_state(
        &self,
    ) -> Option<sinocode_core::session_store::SessionGoalState> {
        sinocode_core::session_store::SessionGoalState::from_runtime(
            self.goal_condition.as_ref(),
            self.goal_restore_suppressed,
        )
    }
}

/// 异步载入上一会话（含续跑片段）并回投 [`AppEvent::ContinuationLoaded`]。
pub(crate) fn spawn_continuation_load(
    session_id: String,
    task_tx: mpsc::UnboundedSender<AppEvent>,
) {
    tokio::spawn(async move {
        let result = async {
            let store = sinocode_core::session_store::SessionStore::default_path()
                .map_err(|e| format!("无法初始化会话存储：{e}"))?;
            let data = store
                .load_with_continuations(&session_id)
                .await
                .map_err(|e| format!("恢复上一会话失败（{session_id}）：{e}"))?;
            let goal_state = sinocode_core::session_store::SessionGoalState::from_session(&data);
            Ok::<_, String>((session_id, data.title, data.messages, goal_state))
        }
        .await;

        match result {
            Ok((session_id, title, messages, goal_state)) => {
                let _ = task_tx.send(AppEvent::ContinuationLoaded {
                    session_id,
                    title,
                    messages,
                    goal_state,
                });
            }
            Err(e) => {
                let _ = task_tx.send(AppEvent::ContinuationLoadFailed(e));
            }
        }
    });
}

/// TUI 视角的 /help 总表
pub(super) fn help_text() -> String {
    let mut s = sinocode_core::slash_catalog::help_text(sinocode_core::slash_catalog::Surface::Tui);
    // 底栏不再常驻键位串，完整键位表的入口必须在这里指得到。
    // 不写死具体键名：重绑后 /hotkeys 才是唯一真相。
    s.push_str("\n键位表见 /hotkeys（含权限模式循环键）。");
    // TUI 视角的使用说明：不只列命令，也把双模式、输入/排队、本机命令、
    // 选区复制与自定义键位这些常用操作写清楚。以下键名均为默认键位，
    // 用户重绑后以 /hotkeys 的生效表为准（故标题里显式提示）。
    s.push_str(
        "\n使用技巧（默认键位，改键后以 /hotkeys 为准）：\
         \n  · 输入框双模式：Esc 在「编辑」与「普通」间切换；普通态按 i 或 Enter 进入编辑，q 退出 TUI。\
         \n  · 命令与参数：输入 / 开头按 Tab 补全；/help <命令> 查看单条用法与别名。\
         \n  · 常用切换：Shift+Tab 循环权限模式；Ctrl+P 切换 Plan 模式；Ctrl+T 折叠/展开思考块（或 /thoughts）；Tab 补全（无候选时切换右侧面板）。\
         \n  · 生成中继续输入：Enter 发送（生成中进入排队）；Ctrl+Enter 立即插话，输入为空时升级排队最早一条。\
         \n  · 编辑按键：Delete 删后一个字符、Alt+D 删后一个词、Ctrl+W 删前一个词；Ctrl+Y 粘贴剪切内容、Alt+Y 轮换更早的剪切；Ctrl+Z 撤销。\
         \n  · 换行：Alt+Enter 或 Ctrl+J（支持 kitty 键盘协议的终端 Shift+Enter 也可）。\
         \n  · 本机命令：!命令 执行后结果进入模型上下文；!!命令 仅本端可见、不进上下文。\
         \n  · 长文本与图片：Ctrl+G 用外部编辑器编辑输入；Ctrl+V 或 Shift+Insert 粘贴（剪贴板有截图/图片文件时自动以 @image: 引用附加，普通或编辑态均可；大段文本自动折叠为标记）。\
         \n  · 选择与复制：鼠标拖选对话或输入文本，Ctrl+C 或 Ctrl+Insert 复制；Ctrl+A 全选输入框。\
         \n  · 历史与回看：空输入时 ↑/↓ 翻输入历史；Ctrl+R 搜索历史；Ctrl+Home / Ctrl+End 跳对话首尾；/find 搜索对话。\
         \n  · 会话选择器（/resume）：直接输入即搜索；Ctrl+R 重命名、Ctrl+D 删除（需确认）、回车载入。\
         \n  · 派生与导出：/fork 选一条用户消息从它之前分叉（正文回填输入框）；/export x.html 导出可读网页。\
         \n  · 自定义键位：改 ~/.sinocode/keybindings.json 或项目 .sinocode/keybindings.json，/reload 重载。",
    );
    s
}

/// `/help <命令>`：单条详情（TUI 视角）
pub(super) fn command_help(name: &str) -> Option<String> {
    // 目录把 `/tasks` 标成 Prompt（面向 REPL/GUI 的「交给模型管理任务树」），
    // 但 TUI 端在目录分发前覆盖为只读弹窗。这里按 TUI 的实际行为重写详情，
    // 否则 /help tasks 会错误地宣称「构造提示词交给模型」。
    if let Some(spec) = canonical(name) {
        if spec.name == "tasks" {
            return Some(format!(
                "/tasks — 查看当前任务清单（todo_write 维护）\n用法：/tasks\n分类：{}\n执行：TUI 本地只读弹窗（不进模型上下文、不排队消息）\n别名：/task、/todos；同视图：/todolist（/todo）",
                spec.category.label()
            ));
        }
        // `/goal` 在目录里是 Prompt，但 TUI 端在目录分发前覆盖为本地
        // set/clear/status（与 REPL /goal 同口径），详情按 TUI 真实行为写。
        if spec.name == "goal" {
            return Some(format!(
                "/goal — 目标条件管理（Goal Gate 收尾仲裁对照它判定任务完成）\n用法：/goal set <目标描述>（注册目标，未达成会被要求继续）\n　　　/goal clear（清除目标）\n　　　/goal 或 /goal status（查看目标与逐条达成态）\n分类：{}\n执行：TUI 本地执行（跨轮持久；目标显示在 /tasks 清单最下一行，criteria 达成态随 Goal Judge 更新）",
                spec.category.label()
            ));
        }
        // `/import` 在目录里是 Guidance（GUI 无导入入口），但 TUI 已能直接读
        // JSONL 落盘，故详情按 TUI 的真实行为写，不让用户以为还要跳 CLI。
        if spec.name == "import" {
            return Some(format!(
                "/import — 导入 JSONL 会话\n用法：/import <文件.jsonl>\n分类：{}\n执行：TUI 本地执行（相对路径按当前项目根解析；同 ID 已存在时覆盖写入；导入后用 /resume 打开）\n支持：SinoCode 导出的 JSONL 与 Pi v1–v3 会话文件",
                spec.category.label()
            ));
        }
        // `/fork` 无参在 TUI 是用户消息选择器（Pi 同款），与目录里「整段派生」
        // 的描述不同，按 TUI 真实行为重写。
        if spec.name == "fork" {
            return Some(format!(
                "/fork — 派生新会话\n用法：/fork（打开用户消息选择器，↑↓ 选、Enter 从该消息之前派生并把正文填回输入框）\n　　　/fork <标题>（整段历史派生并指定标题）\n分类：{}\n执行：TUI 本地执行（保留源会话；父会话 ID 记入会话树）",
                spec.category.label()
            ));
        }
    }
    sinocode_core::slash_catalog::command_help(name, sinocode_core::slash_catalog::Surface::Tui)
}

/// 把「整对象 JSON 值 + 可选尾部 `--scope X`」拆开，供媒体槽位这类含空格的值使用。
///
/// 只认**末尾**的 `--scope user|project|active`：JSON 内容里若恰好出现 `--scope`
/// 字样（如某个字段值），不在末尾就仍算值的一部分，不会误切。
pub(super) fn split_trailing_scope(tail: &str) -> (&str, &str) {
    let trimmed = tail.trim_end();
    for scope in ["user", "project", "active"] {
        let suffix = format!("--scope {scope}");
        if let Some(value) = trimmed.strip_suffix(&suffix) {
            // 值必须非空，且 `--scope` 前至少隔一个空白（避免把 `x--scope` 误拆）
            if value.ends_with(char::is_whitespace) {
                return (value.trim_end(), &trimmed[value.len()..]);
            }
        }
    }
    (trimmed, "")
}

/// 解析 `/export` 的旗标与文件名。纯函数便于回归测试。
///
/// 旗标（`--json` / `--jsonl` / `--html` / `--htm`，大小写不敏感）与裸文件名
/// 的区分：旗标没跟文件名时应「选格式 + 用默认名」，而不是写出一个名为
/// `--html` 的 markdown 文件。非 `--` 开头的多词参数按「多余参数忽略」处理。
pub(super) fn parse_export_args(args: &str) -> (Option<&'static str>, String) {
    let mut flag: Option<&'static str> = None;
    let mut target_word: Option<&str> = None;
    for w in args.split_whitespace() {
        if w.starts_with("--") {
            let lowered = w.to_ascii_lowercase();
            if lowered == "--json" {
                flag = Some("json");
            } else if lowered == "--jsonl" {
                flag = Some("jsonl");
            } else if lowered == "--html" || lowered == "--htm" {
                flag = Some("html");
            }
            continue;
        }
        if target_word.is_none() {
            target_word = Some(w);
        }
    }
    (flag, target_word.unwrap_or("").to_string())
}

/// 导出格式优先级：显式旗标 > 扩展名推断（大小写不敏感）> markdown 兜底。
pub(super) fn infer_export_format(
    flag: Option<&'static str>,
    target: &str,
) -> Option<&'static str> {
    if let Some(f) = flag {
        return Some(f);
    }
    let t = target.to_ascii_lowercase();
    if t.ends_with(".jsonl") {
        Some("jsonl")
    } else if t.ends_with(".json") {
        Some("json")
    } else if t.ends_with(".html") || t.ends_with(".htm") {
        Some("html")
    } else {
        None
    }
}

/// 计算导出落点：空文件名 → 项目根下的默认名；绝对路径（含 verbatim 前缀
/// `\\\\?\\D:\\...`，本身就是绝对路径）原样放行；其余一律按**项目根**解析
/// （与 `/import` 对齐——注释此前写「与默认落点同源」但按进程 cwd 解析，
/// TUI 以 `-P <根>` 启动时两者分叉：用户在 A 目录看到导出失败、
/// B 目录冒出文件）。
pub(super) fn resolve_export_target_path(
    target: &str,
    project_root: &std::path::Path,
    default_name: &str,
) -> PathBuf {
    if target.is_empty() {
        return PathBuf::from(project_root).join(default_name);
    }
    let rel = PathBuf::from(target);
    if rel.is_absolute() {
        rel
    } else {
        PathBuf::from(project_root).join(rel)
    }
}

// =============================================================================
// 分发入口
// =============================================================================

impl App {
    /// TUI 斜杠命令入口。返回 `false` 表示请求退出。
    pub(super) fn handle_slash_command(
        &mut self,
        input: &str,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        let mut parts = input.splitn(2, char::is_whitespace);
        let raw = parts.next().unwrap_or("").trim();
        let args = parts.next().unwrap_or("").trim();
        let name = raw.trim_start_matches('/').to_ascii_lowercase();
        if name.is_empty() {
            return true;
        }

        if let Some(spec) = canonical(&name) {
            // `/tasks`（别名 `/task` `/todos`）：目录里登记为 Prompt（面向
            // GUI 的「可带指令」语义），但 TUI 端是**只读任务清单弹窗**。
            // 此前走 Prompt 分支会把「显示当前任务树」排进消息队列——用户
            // 只是想看一眼清单，却惊动了主推理进程（实测反馈）。这里在
            // 目录分发前拦截：覆盖全部别名，且不触碰 messages / 队列。
            // 与 `/compact` 的 TUI 覆盖同一手法（目录保持跨端单一事实源）。
            if spec.name == "tasks" {
                self.open_task_overlay();
                return true;
            }
            // `/goal`：目录里是 Prompt（面向 GUI 的提示词/后端命令语义），
            // 但 TUI 端与 REPL `/goal` 同口径：本地 set/clear/status，
            // 不惊动推理进程。目标经 EngineTurnConfig.goal_condition 跨轮
            // 注入引擎，Goal Gate 收尾仲裁真的对照它判定（非提示词增强）。
            if spec.name == "goal" {
                self.cmd_goal(args);
                return true;
            }
            return match spec.kind {
                CommandKind::Local => self.run_local_command(spec, args, tx),
                CommandKind::Prompt => {
                    self.run_prompt_command(spec.name, args, tx);
                    true
                }
                CommandKind::Guidance => {
                    self.push_notice(&guidance_text(spec.name, args));
                    true
                }
            };
        }

        // 目录外命令：仍走核心斜杠命令（自定义命令、未来新增命令）
        if let Some((cmd, cmd_args)) = SC::parse(input) {
            match cmd {
                SC::Custom(_) => {
                    let mut notice = format!("未知命令「{raw}」。");
                    if let Some(suggestion) = suggest_command(&name) {
                        notice.push_str(&format!("你是要输入 {suggestion} 吗？"));
                    }
                    notice.push_str("可用命令见 /help。");
                    self.push_notice(&notice);
                }
                _ => {
                    let result = build_prompt(&cmd, &cmd_args, None);
                    self.submit_message(result.prompt, false, tx.clone());
                }
            }
        } else {
            self.push_notice(&format!("未知命令「{raw}」。可用命令见 /help。"));
        }
        true
    }

    /// 任务类命令：与 CLI 同源的核心提示词模板
    fn run_prompt_command(&mut self, name: &str, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let input = format!("/{name} {args}");
        match SC::parse(&input) {
            Some((cmd, cmd_args)) => {
                let result = build_prompt(&cmd, &cmd_args, None);
                self.submit_message(result.prompt, false, tx.clone());
            }
            None => self.push_notice(&format!("无法解析命令 /{name}。")),
        }
    }

    // =========================================================================
    // 本地命令分发
    // =========================================================================

    fn run_local_command(
        &mut self,
        spec: &'static CommandSpec,
        args: &str,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        match spec.name {
            "help" => self.cmd_help(args),
            "clear" => self.cmd_clear(),
            "new" => self.cmd_new(),
            "save" => self.cmd_save(args, tx),
            "export" => self.cmd_export(args, tx),
            "import" => self.cmd_import(args, tx),
            "sessions" => self.cmd_sessions(args, tx),
            "resume" => self.cmd_resume(args, tx),
            "session" => self.push_notice(&self.session_text()),
            "name" => self.cmd_name(args),
            "fork" => self.cmd_fork(args, tx),
            "tree" => self.cmd_tree(args, tx),
            "recall" => self.cmd_recall(args, tx),
            "undo" => self.cmd_undo(tx, false),
            "redo" => self.cmd_undo(tx, true),
            "checkpoints" => self.cmd_checkpoints(tx),
            "rewind" => self.cmd_rewind(args, tx),
            "quit" => {
                self.push_notice("再见！");
                return false;
            }
            "model" => self.cmd_model(args),
            "models" => self.push_notice(&self.models_text()),
            "think" => self.cmd_think(args),
            "fast" => self.set_effort(ReasoningEffort::Low, "fast"),
            "normal" => self.set_effort(ReasoningEffort::Medium, "normal"),
            "high" => self.set_effort(ReasoningEffort::High, "high"),
            "ultra" => self.set_effort(ReasoningEffort::Xhigh, "ultra"),
            "provider" => self.push_notice(&self.provider_text()),
            "context" => self.push_notice(&self.context_text()),
            "cost" => self.cmd_cost(args, tx),
            // 手动压缩：与 GUI 同语义——运行中入队 ManualCompact 软中断
            //（由 core 在迭代边界执行 step_compact），空闲直接压缩当前消息。
            // 命令目录把它标成 Prompt（面向 GUI 的「可带指令」语义），TUI 这里
            // 覆盖为本地命令，避免把「请压缩上下文」当普通问题发给模型（那只会
            // 让模型口头总结，历史一条都不会被折叠）。
            "compact" => self.cmd_compact(args, tx),
            "status" => self.push_notice(&self.status_text()),
            // 与 `/tasks` 共用只读弹窗：不写会话历史、不提交消息。
            "todolist" => self.open_task_overlay(),
            // 无参：打开交互式搜索 overlay（逐字实时重算 + 常驻 i/N）；
            // 有参：保留旧的即时搜索行为（脚本/习惯兼容）
            "find" => {
                if args.trim().is_empty() {
                    self.open_search_overlay();
                } else {
                    self.run_search(args);
                }
            }
            "diff" => self.push_notice(&self.git_diff_text()),
            "plan" => self.cmd_plan(),
            "tools-audit" => self.push_notice(&self.tools_audit_text()),
            "trust" => self.cmd_trust(args),
            "untrust" => self.cmd_trust("off"),
            "permissions" => self.cmd_permissions(args),
            "sandbox" => self.cmd_sandbox(args),
            "add-dir" => self.cmd_add_dir(args),
            "mcp" => self.push_notice(&self.mcp_text()),
            "hooks" => self.push_notice(&self.hooks_text()),
            "agents" => self.push_notice(&self.agents_text()),
            "config" => self.cmd_config(args),
            "doctor" => self.push_notice(&self.doctor_text()),
            "schedule" => self.cmd_schedule(args),
            "loop" => self.cmd_loop(args),
            "reload" => self.cmd_reload(),
            "theme" => self.cmd_theme(),
            // 与 Ctrl+T 同源：折叠/展开思考内容（只影响展示，模型照常推理）。
            // 名字用 `thoughts`：`/thinking` 已是 `/think`（推理强度）的别名，
            // 不能抢——`/think` 改的是模型参数，本命令只改展示。
            "thoughts" => self.toggle_thinking(),
            "hotkeys" => self.push_notice(&format!(
                "TUI 键位表（生效值，可在 ~/.sinocode/keybindings.json 或项目 .sinocode/keybindings.json 覆盖）：\n{}",
                self.keymap.summary_text()
            )),
            "history" => self.cmd_history(args),
            "copy" => self.cmd_copy(),
            "changelog" => self.cmd_changelog(),
            _ => self.push_notice(&format!(
                "/{} 尚未在 TUI 中实现，请用 /help 查看可用命令。",
                spec.name
            )),
        }
        true
    }

    // =========================================================================
    // 会话
    // =========================================================================

    fn cmd_help(&mut self, args: &str) {
        if args.trim().is_empty() {
            self.push_notice(&help_text());
        } else if let Some(text) = command_help(args) {
            self.push_notice(&text);
        } else {
            let mut notice = format!("没有命令 /{}。", args.trim());
            if let Some(suggestion) = suggest_command(args) {
                notice.push_str(&format!("你是要输入 {suggestion} 吗？"));
            }
            notice.push_str("全部命令见 /help。");
            self.push_notice(&notice);
        }
    }

    fn cmd_clear(&mut self) {
        // 生成中清空会被后台任务收尾的 MessagesSynced 整体换回旧历史，
        // 让用户误以为清空失败；此时明确拒绝，等本轮收口再清。
        // 空闲态压缩在途同理：`ManualCompactDone` 回投会整体替换 messages，
        // 把「已清空」重新写回压缩结果。`compaction_inflight`（自动压缩收尾
        // 窗口、或手动摘要进行中）与 /resume 守卫同口径：迟到的压缩收口事件
        // 同样会整体替换 messages，必须在守卫里拦住。
        if self.is_generating || self.compact_inflight || self.compaction_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /clear。");
            return;
        }
        self.reset_conversation_state(true);
        self.push_notice("对话历史已清空：后续回复不再引用之前的任何内容。");
    }

    fn cmd_new(&mut self) {
        // 与 /clear 同口径：压缩在途（含自动压缩收尾窗口 `compaction_inflight`）
        // 时迟到的压缩收口事件会整体替换 messages，把刚重置的新会话冲掉。
        if self.is_generating || self.compact_inflight || self.compaction_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /new。");
            return;
        }
        self.reset_conversation_state(false);
        self.session_id = None;
        self.session_title = None;
        crate::terminal_title::sync_terminal_title(crate::terminal_title::CliSurface::Tui, None);
        self.push_notice("已开始新会话：下次 /save 会生成新的会话 ID。");
    }

    /// `/rewind` 恢复检查点对话：整体换历史并失效所有按旧历史记账的状态。
    ///
    /// 旧压缩摘要/水位描述的是被回滚掉的对话，不清则下一轮把已回滚内容
    /// 的摘要灌回引擎（模型「记得」已被撤销的对话）；与 /clear 同口径。
    /// 单条思考展开/工具卡片按展示下标记账，整体换历史后全部失效。
    pub(super) fn restore_conversation(&mut self, messages: Vec<ChatMessage>) {
        self.messages = messages;
        self.sig_memo.borrow_mut().valid = false;
        self.archived_messages.clear();
        self.pending_archived.clear();
        self.compaction_notices.clear();
        self.context_snapshot = None;
        if let Ok(mut guard) = self.context_snapshot_store.try_write() {
            *guard = None;
        }
        self.compaction_inflight = false;
        self.compact_inflight = false;
        self.expanded_thinking.clear();
        self.local_commands.clear();
        self.interjections.clear();
        self.reply_in_flight = false;
        self.task_steps.clear();
        self.task_current = 0;
        self.goal_condition = None;
        // /rewind 丢弃了目标：置墓碑（与 /clear 同口径），否则 runtime_goal_state
        // 返回 None，落盘只在 Some 时覆盖 data.goal_state，旧会话文件里的 Active
        // 目标会原样保留并在下次 /resume 时复活继续驱动 Goal Gate。
        self.goal_restore_suppressed = true;
        self.goal_evaluations.clear();
        self.rebuild_tool_cards_from_messages();
        self.stream_tool_preview.clear();
        self.current_output.clear();
        self.current_thinking.clear();
        self.follow_to_bottom();
    }

    pub(super) fn reset_conversation_state(&mut self, suppress_goal_restore: bool) {
        self.messages.clear();
        self.archived_messages.clear();
        self.pending_archived.clear();
        self.tool_calls.clear();
        self.diff_content.clear();
        self.stream_tool_preview.clear();
        // 卡片状态跟着卡片一起清：`expanded_cards`/`focused_card` 存的是 call_id，
        // 留着会让下一轮 `o`/`O` 聚焦到已不存在的卡片、或展开集合无限累积。
        self.expanded_cards.clear();
        self.focused_card = None;
        // 本端展示记录（`!`/`!!` 执行记录、插话回显）属于被清掉的会话，
        // 跨会话残留会让新会话里看到自己没执行过的命令/没说过的话。
        self.local_commands.clear();
        self.interjections.clear();
        self.reply_in_flight = false;
        // /clear 与 /new 重置会话：上一份任务清单快照不再属于当前上下文
        self.task_steps.clear();
        self.task_current = 0;
        // 目标条件同理：新会话不带旧目标（否则 Goal Gate 会拿旧目标拦新任务）
        self.goal_condition = None;
        // `/clear` 保留同一会话文件，必须留下墓碑，避免旧 events 里的
        // GoalUpdated(Some) 在保存重载后把目标复活；`/new`/删会话/从首条重问
        // 都是新会话，不带墓碑（否则会把全新会话记成 Cleared）。
        self.goal_restore_suppressed = suppress_goal_restore;
        self.goal_evaluations.clear();
        self.clear_search();
        self.selection = None;
        self.scroll_offset = 0;
        self.follow_bottom = true;
        self.undo_stack = tui_edit::UndoStack::default();
        // 压缩状态属于被清掉的会话：不重置会让下一轮新引擎灌回旧摘要
        // （表现为 /clear 之后模型还记得上一段对话被折叠的内容）。
        self.context_snapshot = None;
        if let Ok(mut guard) = self.context_snapshot_store.try_write() {
            *guard = None;
        }
        self.compaction_notices.clear();
        // 会话已重置：在途压缩结果不再适用于当前会话，标记一并清零
        // （否则若后台任务因故未回投事件，App 会永久卡在「压缩中」）。
        self.compact_inflight = false;
        // 自动压缩收尾窗口（自动压缩结束到下一轮推理之间）也一并撤掉：
        // 会话已重置，迟到的压缩提示不再属于当前会话。与 /clear、/new 守卫
        // 的 `compaction_inflight` 口径保持一致。
        self.compaction_inflight = false;
    }

    fn cmd_save(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        if args.trim().is_empty() {
            // 保持现有标题
        } else {
            self.session_title = Some(args.trim().to_string());
        }
        let id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        self.session_id = Some(id.clone());
        let title = self
            .session_title
            .clone()
            .or_else(|| default_title(&self.messages));
        // 保存后该会话就有了持久化标题：先让窗口标题跟随它（无标题则回落默认）。
        self.session_title = title.clone();
        crate::terminal_title::sync_terminal_title(
            crate::terminal_title::CliSurface::Tui,
            self.session_title.as_deref(),
        );
        let messages = self.messages.clone();
        let model = self.model_name.clone();
        let project_root = self.executor.context().working_dir.clone();
        let context_snapshot = self.context_snapshot.clone();
        let goal_state = sinocode_core::session_store::SessionGoalState::from_runtime(
            self.goal_condition.as_ref(),
            self.goal_restore_suppressed,
        );
        let pending = format!("正在保存会话 {id} …");

        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("保存失败：无法初始化会话存储（{e}）"),
            };
            let mut data = match store.load_existing(&id).await {
                Ok(Some(data)) => data,
                _ => make_session_data(
                    &id,
                    title.clone(),
                    messages.clone(),
                    &model,
                    &project_root,
                    context_snapshot.clone(),
                ),
            };
            data.messages = messages;
            data.title = title;
            data.model = Some(model);
            // 当前压缩状态是权威值（/clear 后为 None，必须覆盖旧文件里的残留）。
            data.context_snapshot = context_snapshot;
            if let Some(goal_state) = goal_state {
                data.goal_state = Some(goal_state);
            }
            data.updated_at = Utc::now();
            if data.project_root.is_none() {
                data.project_root = Some(project_root);
            }
            match store.save_data(&data).await {
                Ok(()) => format!("已保存会话 {}（{} 条消息）。", id, data.messages.len()),
                Err(e) => format!("保存失败：{e}"),
            }
        });
        self.push_notice(&pending);
    }

    fn cmd_export(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        let title = self
            .session_title
            .clone()
            .or_else(|| default_title(&self.messages));
        let messages = self.messages.clone();
        let model = self.model_name.clone();
        let project_root = self.executor.context().working_dir.clone();
        let context_snapshot = self.context_snapshot.clone();
        let goal_state = sinocode_core::session_store::SessionGoalState::from_runtime(
            self.goal_condition.as_ref(),
            self.goal_restore_suppressed,
        );
        // REPL 惯例旗标（`--json` / `--jsonl` / `--html` / `--htm`）与裸文件名
        // 的区分：旗标没跟文件名时应「选格式 + 用默认名」，而不是写出一个名为
        // `--html` 的 markdown 文件（大小写不敏感地认，避免 `--HTML` 漏判）。
        // 非 `--` 开头的多词参数按「多余参数忽略」处理（与本文件其它命令同口径）。
        let (flag, target) = parse_export_args(args);

        spawn_notice(tx, async move {
            let mut data = match SessionStore::default_path() {
                Ok(store) => match store.load_existing(&id).await {
                    Ok(Some(mut data)) => {
                        data.messages = messages;
                        data
                    }
                    _ => make_session_data(
                        &id,
                        title.clone(),
                        messages.clone(),
                        &model,
                        &project_root,
                        None,
                    ),
                },
                Err(_) => make_session_data(
                    &id,
                    title.clone(),
                    messages.clone(),
                    &model,
                    &project_root,
                    None,
                ),
            };
            // 导出的会话文件必须带上当前压缩状态，否则导入/恢复后摘要丢失。
            data.context_snapshot = context_snapshot;
            if let Some(goal_state) = goal_state {
                data.goal_state = Some(goal_state);
            }

            // 格式优先级：显式旗标（`--json/--jsonl/--html/--htm`）> 扩展名
            // 推断 > markdown 兜底。此前只看扩展名：只敲 `/export --html` 会写出
            // 一个名叫 `--html` 的 markdown 文件。
            let chosen = infer_export_format(flag, &target);
            let (content, default_name) = if chosen == Some("jsonl") {
                match SessionStore::export_jsonl(&data) {
                    Ok(text) => (text, format!("sinocode-session-{id}.jsonl")),
                    Err(e) => return format!("导出失败：{e}"),
                }
            } else if chosen == Some("json") {
                match SessionStore::export_json(&data) {
                    Ok(text) => (text, format!("sinocode-session-{id}.json")),
                    Err(e) => return format!("导出失败：{e}"),
                }
            } else if chosen == Some("html") {
                (
                    SessionStore::export_html(&data),
                    format!("sinocode-session-{id}.html"),
                )
            } else {
                (
                    SessionStore::export_markdown(&data),
                    format!("sinocode-session-{id}.md"),
                )
            };

            // 落点口径：相对路径一律按**项目根**解析（与 `/import` 对齐，
            // 注释此前写「与默认落点同源」但按进程 cwd 解析，TUI 以 `-P <根>`
            // 启动时两者分叉，用户在 A 目录看到导出失败、B 目录冒出文件）。
            // verbatim 前缀（`\\\\?\\D:\\...`）本身就是绝对路径，直接放行。
            let path = resolve_export_target_path(
                &target,
                std::path::Path::new(&project_root),
                &default_name,
            );
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return format!("导出失败：无法创建目录 {}（{e}）", parent.display());
                    }
                }
            }
            match std::fs::write(&path, content) {
                Ok(()) => format!("已导出会话到 {}", path.display()),
                Err(e) => format!("导出失败：{e}"),
            }
        });
        self.push_notice("正在导出会话 …");
    }

    fn cmd_import(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let target = args.trim().to_string();
        if target.is_empty() {
            self.push_notice(
                "用法：/import <文件.jsonl>\n\
                 支持 SinoCode 导出的 JSONL 与 Pi v1–v3 会话文件；导入后可用 /resume 打开。",
            );
            return;
        }
        // 相对路径按当前项目根解析（与 /export 默认落点同源）
        let root = PathBuf::from(&self.executor.context().working_dir);
        let path = if Path::new(&target).is_absolute() {
            PathBuf::from(&target)
        } else {
            root.join(&target)
        };
        spawn_notice(tx, async move {
            let text = match tokio::fs::read_to_string(&path).await {
                Ok(text) => text,
                Err(e) => return format!("读取 {} 失败：{e}", path.display()),
            };
            let data = match SessionStore::import_jsonl(&text) {
                Ok(data) => data,
                Err(e) => return format!("导入失败（{}）：{e}", path.display()),
            };
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("无法初始化会话存储：{e}"),
            };
            // 与 CLI `session import` 同语义：保留原 ID 与工作目录；**同 ID 已存在
            // 时拒绝**，不静默覆盖——导入的文件可能恰好与被导入会话同 ID（从本机
            // 导出再导回），覆盖会销毁本机那份的后续内容。要覆盖请先删再导。
            let id = data.id.clone();
            let count = data.messages.len();
            // v1.0.669：读取失败（文件损坏/IO 错误）**不得**当作「会话不存在」
            // ——覆盖会销毁可能可修复的数据。Err 直接拒绝导入并提示，与
            // persist_session_to 的 v1.0.662 护栏同口径。
            match store.load_existing(&id).await {
                Ok(Some(_existing)) => {
                    return format!(
                        "会话 {id} 已存在，未覆盖。如需替换，先 `sinocode session delete {id}` 再导入，\
                         或改用 CLI `sinocode session import {} --id <新会话ID>`。",
                        path.display()
                    );
                }
                Ok(None) => {}
                Err(e) => {
                    return format!(
                        "读取已存在会话 {id} 失败（{e}），为避免覆盖可能可修复的数据，已拒绝导入。"
                    );
                }
            }
            match store.save_data(&data).await {
                Ok(()) => format!("已导入会话 {id}（{count} 条消息）。用 /resume 打开。"),
                Err(e) => format!("导入后保存失败：{e}"),
            }
        });
        self.push_notice("正在导入会话 …");
    }

    fn cmd_sessions(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let limit = args.trim().parse::<usize>().unwrap_or(15).clamp(1, 100);
        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("无法初始化会话存储：{e}"),
            };
            let mut list = match store.list().await {
                Ok(list) => list,
                Err(e) => return format!("读取会话列表失败：{e}"),
            };
            // 与 /resume 选择器同口径：0 条消息的空壳和「继续」片段都不是任务起点
            list.retain(|m| {
                m.message_count > 0
                    && !sinocode_core::session_store::is_continuation_session_title(
                        m.title.as_deref().unwrap_or(""),
                    )
            });
            if list.is_empty() {
                return "暂无已保存会话。用 /save 保存当前会话。".to_string();
            }
            list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
            let total = list.len();
            let mut s = format!("已保存会话（共 {total} 个，显示最近 {limit} 个）：\n");
            let mut shown = 0usize;
            for group in sinocode_core::session_store::group_sessions_by_project(&list) {
                if shown >= limit {
                    break;
                }
                let folder = group
                    .label
                    .rsplit(['/', '\\'])
                    .find(|seg| !seg.is_empty())
                    .unwrap_or(&group.label)
                    .to_string();
                s.push_str(&format!("📁 {}\n", folder));
                for meta in group.sessions.iter().take(limit - shown) {
                    let title = meta.title.as_deref().unwrap_or("(无标题)");
                    let parent = meta
                        .parent_session_id
                        .as_deref()
                        .map(|p| format!(" ← {}", short_id(p)))
                        .unwrap_or_default();
                    s.push_str(&format!(
                        "  {}  {}  [{} 条]{}  {}\n",
                        short_id(&meta.id),
                        meta.updated_at.format("%m-%d %H:%M"),
                        meta.message_count,
                        parent,
                        title
                    ));
                }
                shown = shown.saturating_add(group.sessions.len().min(limit - shown));
            }
            s.push_str("恢复：/resume <ID|last>");
            s
        });
    }

    /// `/recall <检索词>`：跨会话语义检索（本地嵌入，按消息正文召回）
    fn cmd_recall(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let query = args.trim().to_string();
        if query.is_empty() {
            self.push_notice("用法：/recall <检索词>（例：/recall 压缩后任务中断）");
            return;
        }
        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("无法初始化会话存储：{e}"),
            };
            let opts = sinocode_core::session_search::SearchOptions {
                top_n: 8,
                ..Default::default()
            };
            let results = sinocode_core::session_search::recall(&store, &query, &opts).await;
            let stats = sinocode_core::session_search::index_stats();
            if results.is_empty() {
                return format!(
                    "未命中「{query}」（已索引 {} 个会话 / {} 条消息）",
                    stats.total_sessions, stats.total_messages
                );
            }
            let titles: std::collections::HashMap<String, String> = store
                .list()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|m| (m.id, m.title.unwrap_or_else(|| "(无标题)".to_string())))
                .collect();
            let mut s = format!(
                "跨会话检索「{query}」：{} 条命中（索引 {} 个会话 / {} 条消息）\n",
                results.len(),
                stats.total_sessions,
                stats.total_messages
            );
            for (i, r) in results.iter().enumerate() {
                let title = titles
                    .get(&r.session_id)
                    .cloned()
                    .unwrap_or_else(|| "(无标题)".to_string());
                let snippet: String = r
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(120)
                    .collect();
                s.push_str(&format!(
                    "  {}. [{:.3}] {}  {}\n     {}\n",
                    i + 1,
                    r.score,
                    short_id(&r.session_id),
                    title,
                    snippet
                ));
            }
            s.push_str("恢复：/resume <ID>");
            s
        });
    }

    fn cmd_resume(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        // 生成中/压缩中恢复会话会让旧引擎迟到的 MessagesSynced 覆盖新会话历史
        // 并按新 session_id 落盘；与 /clear、/new 同口径明确拒绝。
        if self.is_generating || self.compact_inflight || self.compaction_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /resume。");
            return;
        }
        let target = args.trim().to_string();
        // 无参 = Claude 同款：打开会话选择器（↑↓/数字/回车/ Esc），直接回车即载入
        // 最近一条；`/resume last` 保持旧语义直接载入最近一条。
        if target.is_empty() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let sessions = match SessionStore::default_path() {
                    Ok(store) => store
                        .list()
                        .await
                        .map_err(|e| format!("读取会话列表失败：{e}")),
                    Err(e) => Err(format!("无法初始化会话存储：{e}")),
                };
                match sessions {
                    Ok(mut list) => {
                        // 0 条消息的空壳会话不可恢复；以「继续」开头的续跑片段
                        // 也不是任务起点（用户要的是完整任务过程），都不进入选择器。
                        list.retain(|m| {
                            m.message_count > 0
                                && !sinocode_core::session_store::is_continuation_session_title(
                                    m.title.as_deref().unwrap_or(""),
                                )
                        });
                        list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
                        let _ = tx.send(AppEvent::SessionPickerReady { sessions: list });
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::CommandNotice(e));
                    }
                }
            });
            self.push_notice("正在列出历史会话 …");
            return;
        }
        let tx = tx.clone();
        // 解析目标 ID（last / 完整 ID / 短前缀）后走同一套载入路径
        let target_for_id = target.clone();
        tokio::spawn(async move {
            let resolved: Result<String, String> = async {
                let store =
                    SessionStore::default_path().map_err(|e| format!("无法初始化会话存储：{e}"))?;
                let id = if target_for_id == "last" {
                    let mut list = store
                        .list()
                        .await
                        .map_err(|e| format!("读取会话列表失败：{e}"))?;
                    // 0 条消息的空壳会话不可恢复，跳过；「继续」类续跑片段
                    // 同样跳过（它们不是任务起点）。
                    list.retain(|m| {
                        m.message_count > 0
                            && !sinocode_core::session_store::is_continuation_session_title(
                                m.title.as_deref().unwrap_or(""),
                            )
                    });
                    list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
                    list.first()
                        .map(|m| m.id.clone())
                        .ok_or_else(|| "没有可恢复的历史会话。".to_string())?
                } else if target_for_id.contains('-') || target_for_id.len() > 12 {
                    target_for_id.clone()
                } else {
                    // 允许短 ID 前缀
                    let list = store
                        .list()
                        .await
                        .map_err(|e| format!("读取会话列表失败：{e}"))?;
                    list.iter()
                        .find(|m| m.id.starts_with(&target_for_id))
                        .map(|m| m.id.clone())
                        .unwrap_or_else(|| target_for_id.clone())
                };
                Ok(id)
            }
            .await;

            match resolved {
                Ok(id) => spawn_load_session_into(&tx, id),
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(e));
                }
            }
        });
        self.push_notice("正在恢复会话 …");
    }

    fn cmd_name(&mut self, args: &str) {
        let title = args.trim();
        if title.is_empty() {
            self.push_notice(&match &self.session_title {
                Some(title) => format!("当前会话标题：{title}"),
                None => "当前会话还没有标题。用法：/name <标题>".to_string(),
            });
            return;
        }
        self.session_title = Some(title.to_string());
        crate::terminal_title::sync_terminal_title(
            crate::terminal_title::CliSurface::Tui,
            self.session_title.as_deref(),
        );
        self.push_notice(&format!("会话标题已设为「{title}」（/save 时持久化）。"));
    }

    fn cmd_fork(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        // 无参 = 用户消息选择器（对标 Pi `/fork`）：选一条消息，从它之前派生，
        // 并把该消息正文填回输入框。有参 = 保留旧语义（整段历史派生 + 指定标题）。
        if args.trim().is_empty() {
            self.open_fork_picker();
            return;
        }
        // 空对话派生会写出 0 条消息的会话文件，而 /resume 与 /sessions 都按
        // `message_count > 0` 过滤——那文件永远不会出现在任何列表里，只是
        // 磁盘垃圾。先拒掉，别让用户以为派生成功了。
        if self.messages.is_empty() {
            self.push_notice("当前会话还没有消息，无法派生。");
            return;
        }
        // 生成中派生会拿到一份「半轮」的消息前缀（assistant 已开始但工具结果
        // 还没回填），落盘的分支会缺 tool 配对。等本轮收口再派生。
        if self.is_generating || self.compact_inflight || self.compaction_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /fork。");
            return;
        }
        let snapshot = ForkSnapshot {
            messages: self.messages.clone(),
            parent_session_id: self.session_id.clone(),
            title: Some(args.trim().to_string()),
            model: self.model_name.clone(),
            project_root: self.executor.context().working_dir.clone(),
            // fork 继承父会话的压缩状态：否则新分支带着压缩后的消息列表却没有
            // 摘要信封，模型看不到被折叠的旧上下文，等于凭空丢掉一半历史。
            context_snapshot: self.context_snapshot.clone(),
            goal_state: sinocode_core::session_store::SessionGoalState::from_runtime(
                self.goal_condition.as_ref(),
                self.goal_restore_suppressed,
            ),
        };
        spawn_fork_at(&snapshot, tx);
    }

    fn cmd_tree(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        // 无参：全屏会话树浏览器（对标 Pi tree-selector.ts，type-to-search +
        // 树形展开 + 光标保持）。异步读列表，不阻塞渲染；事件回送由 UI 接管。
        // `--text` 保留旧的大段文本树（脚本/习惯兼容，也留一条旁路验证数据）。
        if args.trim() == "--text" {
            self.cmd_tree_text(tx);
            return;
        }
        let tx = tx.clone();
        tokio::spawn(async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(format!("无法初始化会话存储：{e}")));
                    return;
                }
            };
            let sessions = match store.list().await {
                Ok(list) => list,
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(format!("读取会话列表失败：{e}")));
                    return;
                }
            };
            // 先把树交给 UI（打开不等待正文索引），再后台建消息正文索引。
            let _ = tx.send(AppEvent::SessionTreeReady {
                sessions: sessions.clone(),
            });

            // 消息正文索引：按最近更新取前 N 个会话，拼小写正文供 type-to-search。
            // 上限沿用跨会话检索的预热门槛（100），避免一次性读上千份会话卡住后台。
            //
            // 内存约束（索引常驻到 `/tree` 关闭）：每个会话只保留前
            // `INDEX_PER_SESSION_CAP` 字节正文，且消息条数超过 `INDEX_MSG_CAP`
            // 的会话整份跳过——单个巨型会话不该把整棵树的索引撑到几十 MB。
            const INDEX_LIMIT: usize = 100;
            const INDEX_PER_SESSION_CAP: usize = 64 * 1024;
            const INDEX_MSG_CAP: usize = 400;
            let mut metas = sessions;
            metas.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
            let mut index: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for meta in metas.into_iter().take(INDEX_LIMIT) {
                if let Ok(data) = store.load(&meta.id).await {
                    if data.messages.len() > INDEX_MSG_CAP {
                        continue;
                    }
                    let mut joined = String::new();
                    for m in &data.messages {
                        if joined.len() >= INDEX_PER_SESSION_CAP {
                            break;
                        }
                        joined.push_str(&m.content.as_text());
                        joined.push('\n');
                    }
                    // 按字节上限截断，但必须落在字符边界（CJK 占 3 字节，
                    // 直接 truncate 会 panic）。
                    if joined.len() > INDEX_PER_SESSION_CAP {
                        let cut = (0..=INDEX_PER_SESSION_CAP)
                            .rev()
                            .find(|&i| joined.is_char_boundary(i))
                            .unwrap_or(0);
                        joined.truncate(cut);
                    }
                    if !joined.is_empty() {
                        index.insert(meta.id.clone(), joined.to_lowercase());
                    }
                }
                // 每读几份就让出一次，避免长任务独占 runtime 线程
                tokio::task::yield_now().await;
            }
            let _ = tx.send(AppEvent::SessionTreeMessagesReady { index });
        });
        self.push_notice(
            "正在打开会话树浏览器 …（输入即搜索标题/ID/模型/正文，↑↓ 导航，Enter 载入，Esc 退出）",
        );
    }

    /// `/tree --text`：旧的大段文本树（保留给脚本/习惯，数据路径与浏览器一致）
    fn cmd_tree_text(&mut self, tx: &mpsc::UnboundedSender<AppEvent>) {
        spawn_notice(tx, async move {
            let store = match SessionStore::default_path() {
                Ok(store) => store,
                Err(e) => return format!("无法初始化会话存储：{e}"),
            };
            let list = match store.list().await {
                Ok(list) => list,
                Err(e) => return format!("读取会话列表失败：{e}"),
            };
            if list.is_empty() {
                return "暂无已保存会话。".to_string();
            }
            let mut children: std::collections::HashMap<
                String,
                Vec<&sinocode_core::session_store::SessionMetadata>,
            > = std::collections::HashMap::new();
            let mut roots = Vec::new();
            for meta in &list {
                match &meta.parent_session_id {
                    Some(parent) if list.iter().any(|m| &m.id == parent) => {
                        children.entry(parent.clone()).or_default().push(meta);
                    }
                    _ => roots.push(meta),
                }
            }
            roots.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
            let mut s = String::from("会话树（最近更新在前）：\n");
            let mut visited = std::collections::HashSet::new();
            for root in roots.iter().take(20) {
                render_tree_node(&mut s, root, &children, 0, &mut visited);
            }
            s.push_str("恢复：/resume <ID|last>");
            s
        });
    }

    fn cmd_undo(&mut self, tx: &mpsc::UnboundedSender<AppEvent>, redo: bool) {
        let executor = self.executor.clone();
        spawn_notice(tx, async move {
            if redo {
                match executor.redo_last().await {
                    Ok(desc) => format!("已重做：{desc}"),
                    Err(e) => format!("重做失败：{e}"),
                }
            } else {
                match executor.undo_last().await {
                    Ok(desc) => format!("已撤销：{desc}"),
                    Err(e) => format!("撤销失败：{e}"),
                }
            }
        });
    }

    fn cmd_checkpoints(&mut self, tx: &mpsc::UnboundedSender<AppEvent>) {
        let root = self.executor.context().working_dir.clone();
        let session_id = self.session_id.clone();
        spawn_notice(tx, async move {
            match sinocode_core::checkpoint::CheckpointManager::default_path(PathBuf::from(root)) {
                Ok(manager) => {
                    let all = manager.list_checkpoints();
                    format_checkpoints(&session_scoped_checkpoints(&all, session_id.as_deref()))
                }
                Err(e) => format!("无法读取检查点：{e}"),
            }
        });
    }

    fn cmd_rewind(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        // 生成/压缩在途时拒绝：本轮收尾的 MessagesSynced / ManualCompactDone
        // 会整体替换 messages，把刚恢复的历史覆盖回去（与 /clear 同口径）。
        if self.is_generating || self.compact_inflight || self.compaction_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /rewind。");
            return;
        }
        let root = self.executor.context().working_dir.clone();
        let target = args.trim().to_string();
        let session_id = self.session_id.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let manager = match sinocode_core::checkpoint::CheckpointManager::default_path(
                PathBuf::from(root),
            ) {
                Ok(manager) => manager,
                Err(e) => {
                    let _ = tx.send(AppEvent::CommandNotice(format!("无法读取检查点：{e}")));
                    return;
                }
            };
            rewind_in_session(&manager, &target, session_id.as_deref(), &tx).await;
        });
    }

    fn session_text(&self) -> String {
        format!(
            "当前会话：\n  ID：{}\n  标题：{}\n  消息数：{}\n  模型：{}\n  项目根：{}\n  任务 ID：{}",
            self.session_id.as_deref().unwrap_or("(尚未保存)"),
            self.session_title.as_deref().unwrap_or("(无标题)"),
            self.messages.len(),
            self.model_name,
            self.executor.context().working_dir,
            self.current_task_id.as_deref().unwrap_or("(无)"),
        )
    }

    fn status_text(&self) -> String {
        let status = match self.status {
            AppStatus::Idle => "就绪",
            AppStatus::Generating => "推理中",
            AppStatus::ToolCalling => "工具调用中",
            AppStatus::AwaitingApproval => "等待审批",
            AppStatus::Error => "错误",
            AppStatus::WaitingAsync => "等待子代理返回结果",
        };
        // 输入缓存命中率（provider 未上报缓存时显式说「未上报」，不画 0%）
        let cache_hit = crate::turn_metrics::cache_hit_rate(
            self.total_cache_read_tokens,
            self.total_prompt_tokens,
        )
        .map(|r| format!("{:.1}%", r * 100.0))
        .unwrap_or_else(|| "未上报".to_string());
        format!(
            "会话状态：\n  模型：{}\n  推理强度：{}\n  模式：{}\n  状态：{}\n  消息数：{}\n  工具数：{}\n  上下文窗口：{}\n  已用 token：{}（输入 {} / 输出 {}）\n  缓存命中：{}（读 {} / 写 {}）\n  会话：{}",
            self.model_name,
            self.reasoning_effort
                .map(|effort| effort.as_str())
                .unwrap_or("默认"),
            if self.plan_mode { "Plan" } else { "Code" },
            status,
            self.messages.len(),
            self.tools.len(),
            self.context_window,
            self.total_prompt_tokens + self.total_completion_tokens,
            self.total_prompt_tokens,
            self.total_completion_tokens,
            cache_hit,
            self.total_cache_read_tokens,
            self.total_cache_creation_tokens,
            self.session_id.as_deref().unwrap_or("(未保存)"),
        )
    }

    // `/todolist`（别名 `/todo`）与 `/tasks` 的展示在 `render::render_task_overlay`：
    // 数据源仍是 `App.task_steps` / `task_current`（core 的 TaskSteps 事件回灌），
    // 但改为模态弹窗而不是 `push_notice`——查看清单不进会话历史、不提交消息。

    /// `/goal set|clear|pause|resume|edit|status`：本地目标条件管理（与 REPL `/goal` 同口径）。
    ///
    /// set/clear 只改 App 快照；目标经 `EngineTurnConfig.goal_condition`
    /// 在下一轮 build_engine 后注入（跨轮持久），Goal Gate 收尾仲裁对照它
    /// 判定。status 展示目标描述 + criteria 逐条达成态（权威 = Goal Judge，
    /// 空 evaluations = 尚未评估，不显示假勾选）。零推理副作用。
    fn cmd_goal(&mut self, args: &str) {
        let mut parts = args.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
        let body = parts.next().unwrap_or("").trim();
        match sub.as_str() {
            "set" => {
                if body.is_empty() {
                    self.push_notice(
                        "用法: /goal set <目标条件描述>（收尾仲裁将对照它判定任务完成）",
                    );
                    return;
                }
                let mut goal = sinocode_core::goal_evaluator::GoalCondition::custom(
                    body.to_string(),
                    Vec::new(),
                );
                // 用户显式注册 = 授权自动续轮（仅宿主命令开启；模型创建默认不开）。
                goal.auto_continue = true;
                self.goal_condition = Some(goal);
                self.goal_restore_suppressed = false;
                self.goal_evaluations.clear();
                self.push_notice(&format!(
                    "🎯 已注册目标条件：{body}\n   任务收尾时 Goal Gate 将对照该条件仲裁，未达成会被要求继续。\n   目标显示在 /tasks 清单最下一行；/goal status 查看达成态。"
                ));
            }
            "clear" => {
                self.goal_condition = None;
                self.goal_restore_suppressed = true;
                self.goal_evaluations.clear();
                self.push_notice("已清除目标条件");
            }
            "pause" | "resume" => {
                let max_goal_rounds = if sub == "resume" && !body.is_empty() {
                    match body.parse::<usize>() {
                        Ok(cap) if cap > 0 => Some(cap),
                        _ => {
                            self.push_notice(
                                "用法: /goal resume [最大续轮数]（正整数；省略则保持当前上限）",
                            );
                            return;
                        }
                    }
                } else {
                    None
                };
                match sinocode_core::agent::goal_lifecycle::apply_host_action_to_snapshot(
                    self.goal_condition.clone(),
                    &sub,
                    None,
                    None,
                    max_goal_rounds,
                ) {
                    Ok((goal, receipt)) => {
                        self.goal_condition = goal;
                        self.goal_restore_suppressed = false;
                        self.push_notice(&format!(
                            "🎯 {}",
                            receipt.lines().next().unwrap_or("")
                        ));
                    }
                    Err(reason) => self.push_notice(&format!("[目标] {reason}")),
                }
            }
            "edit" => {
                if body.is_empty() {
                    self.push_notice("用法: /goal edit <新目标描述>");
                    return;
                }
                match sinocode_core::agent::goal_lifecycle::apply_host_action_to_snapshot(
                    self.goal_condition.clone(),
                    "edit",
                    Some(body.to_string()),
                    None,
                    None,
                ) {
                    Ok((goal, receipt)) => {
                        self.goal_condition = goal;
                        self.goal_restore_suppressed = false;
                        self.goal_evaluations.clear();
                        self.push_notice(&format!(
                            "🎯 {}",
                            receipt.lines().next().unwrap_or("")
                        ));
                    }
                    Err(reason) => self.push_notice(&format!("[目标] {reason}")),
                }
            }
            _ => match &self.goal_condition {
                Some(goal) => {
                    let mut text = format!(
                        "🎯 当前目标条件（{}）: {}",
                        format!("{:?}", goal.goal_type).to_lowercase(),
                        goal.description
                    );
                    let phase_label = match goal.phase {
                        sinocode_core::goal_evaluator::GoalPhase::Active => "进行中",
                        sinocode_core::goal_evaluator::GoalPhase::Paused => "已暂停",
                        sinocode_core::goal_evaluator::GoalPhase::Blocked => "受阻",
                        sinocode_core::goal_evaluator::GoalPhase::Complete => "已完成",
                    };
                    text.push_str(&format!("\n  相位：{phase_label}（revision {}）", goal.revision));
                    if let Some(reason) = &goal.blocked_reason {
                        text.push_str(&format!("\n  受阻原因：{}", reason.message));
                    }
                    if goal.auto_continue || goal.rounds_started > 0 {
                        text.push_str(&format!(
                            "\n  自动续轮：{}（已续 {} 轮）",
                            if goal.auto_continue { "开" } else { "关" },
                            goal.rounds_started
                        ));
                    }
                    for (i, criterion) in goal.success_criteria.iter().enumerate() {
                        let mark = match self.goal_evaluations.iter().find(|e| e.index == i) {
                            Some(e) if e.met => "✓ 已达成",
                            Some(_) => "✗ 未达成",
                            None => "· 未评估",
                        };
                        text.push_str(&format!("\n  {mark}  {criterion}"));
                        if let Some(e) = self.goal_evaluations.iter().find(|e| e.index == i) {
                            if !e.reason.is_empty() {
                                text.push_str(&format!("（{}）", e.reason));
                            }
                        }
                    }
                    if goal.completed {
                        text.push_str("\n  状态：已完成");
                    }
                    self.push_notice(&text);
                }
                None => self.push_notice(
                    "当前未注册目标条件。用 /goal set <描述> 注册；模型 create_goal 创建的目标也会显示在这里。",
                ),
            },
        }
    }

    // =========================================================================
    // 模型与推理
    // =========================================================================

    fn cmd_model(&mut self, args: &str) {
        let name = args.trim();
        if name.is_empty() {
            // 无参数：打开交互式模型选择器（Claude Code 同款，↑↓/数字/Enter）；
            // 候选来自**全部已注册提供商**（静态 available_models ∪ default_model），
            // 不再只看启动时绑定的 provider——用户可跨提供商切换。
            let candidates = self.model_picker_candidates();
            if candidates.is_empty() {
                self.push_notice(&self.models_text());
                return;
            }
            let current = self.qualified_current_model();
            let providers: Vec<String> = candidates.iter().map(|(p, _)| p.clone()).collect();
            let models: Vec<String> = candidates.into_iter().map(|(_, m)| m).collect();
            self.model_picker = Some(super::ModelPicker::new(models, providers, current));
            return;
        }
        self.apply_model_choice(name);
    }

    /// 全部已配置提供商的模型候选：provider 名排序 → 各 provider 声明顺序，
    /// 并补上 `default_model`（CLI/配置指定但未写进 available_models 的模型）。
    fn model_picker_candidates(&self) -> Vec<(String, String)> {
        let mut names = self.router.list_providers();
        names.sort_unstable();
        let mut out = Vec::new();
        for name in names {
            let Some(provider) = self.router.get_provider(name) else {
                continue;
            };
            let mut declared = self
                .router
                .list_models(name)
                .map(|models| models.to_vec())
                .unwrap_or_default();
            let default_model = provider.default_model().to_string();
            let default_qualified = self.qualified_model(name, &default_model);
            if !default_model.is_empty()
                && !declared
                    .iter()
                    .any(|model| self.qualified_model(name, model) == default_qualified)
            {
                declared.push(default_model);
            }
            for model in declared {
                out.push((name.to_string(), model));
            }
        }
        out
    }

    /// 规范化的 `provider/model` 限定名：模型本身已带该 provider 前缀时不重复添加。
    fn qualified_model(&self, provider: &str, model: &str) -> String {
        if model.starts_with(&format!("{provider}/")) {
            model.to_string()
        } else {
            format!("{provider}/{model}")
        }
    }

    /// 当前模型的规范化限定名（标题栏/选择器/持久化都按这个口径对齐）。
    fn qualified_current_model(&self) -> String {
        let provider = self
            .router
            .resolve_agent_provider_name()
            .unwrap_or_else(|| self.provider_name.clone());
        self.qualified_model(&provider, &self.model_name)
    }

    /// 选择器选区：`(provider, model)` → 规范化 `provider/model` 后切换
    pub(super) fn apply_picked_model(&mut self, provider: &str, model: &str) {
        if provider.is_empty() {
            self.apply_model_choice(model);
            return;
        }
        let name = self.qualified_model(provider, model);
        self.apply_model_choice(&name);
    }

    /// 应用模型切换（`/model <名>` 与选择器 Enter 共用）：切换 + 推理强度提示
    pub(super) fn apply_model_choice(&mut self, name: &str) {
        self.model_name = name.to_string();
        self.sync_router_model_override();
        // 能力提示按「实际承接该模型的提供商」判定（跨提供商切换后才准确）；
        // 静态目录 ∪ 网关动态能力声明（与 core 的 effective_reasoning_effort 同口径）。
        let provider_name = self
            .router
            .resolve_agent_provider_name()
            .unwrap_or_else(|| self.provider_name.clone());
        let bare = name
            .strip_prefix(&format!("{provider_name}/"))
            .filter(|bare| !bare.is_empty())
            .unwrap_or(name);
        let supports_effort = self
            .router
            .get_provider(&provider_name)
            .map(|provider| provider.supports_reasoning_effort())
            .unwrap_or_else(|| self.provider.supports_reasoning_effort());
        let dynamic = self
            .router
            .provider_supports_reasoning(&provider_name, bare)
            || self
                .router
                .provider_supports_reasoning(&provider_name, name);
        let note = if supports_effort
            && (sinocode_models::model_catalog::supports_reasoning(bare)
                || sinocode_models::model_catalog::supports_reasoning(name)
                || dynamic)
        {
            "（该模型支持推理强度，可用 /think 调整）"
        } else {
            ""
        };
        self.push_notice(&format!("已切换到模型「{name}」，下一条消息生效。{note}"));
    }

    /// 把会话里当前展示的模型同步进路由器 override。
    ///
    /// 推理主路径每轮都会 `fork_router(&self.router, Some(bare_model))` 重新注入，
    /// 但**非推理路径**读的是 `self.router` 自身的 override：`/think` 的推理强度
    /// 提示、`/doctor` 自检、`/resume` 后重建的 `SubagentManager`
    /// （`fork_router(&self.router, None)`）以及会话自动命名。只改 `self.model_name`
    /// 会让这些路径仍按启动时的模型判断提供商——用户切到另一家后，`/think`
    /// 提示与子代理仍用旧提供商的能力声明。
    fn sync_router_model_override(&mut self) {
        if self.model_name.is_empty() {
            return;
        }
        self.router.set_user_override(Some(self.model_name.clone()));
    }

    fn models_text(&self) -> String {
        let provider_label = if self.provider_name.is_empty() {
            "（未绑定）".to_string()
        } else {
            self.provider_name.clone()
        };
        let mut s = format!(
            "当前模型：{}\n绑定提供商：{provider_label}\n",
            self.model_name
        );
        let current = self.qualified_current_model();
        let mut names = self.router.list_providers();
        names.sort_unstable();
        if names.is_empty() {
            s.push_str("可用模型：未在 provider 配置中声明（可直接 /model <模型名> 指定）。");
        } else {
            s.push_str(&format!("已配置模型（{} 个提供商）：\n", names.len()));
            let mut total = 0usize;
            for name in names {
                let Some(provider) = self.router.get_provider(name) else {
                    continue;
                };
                let models = self.router.list_models(name).unwrap_or(&[]);
                let default_model = provider.default_model();
                let default_qualified = self.qualified_model(name, default_model);
                let mut entries: Vec<&str> = models.iter().map(|model| model.as_str()).collect();
                if !default_model.is_empty()
                    && !entries
                        .iter()
                        .any(|model| self.qualified_model(name, model) == default_qualified)
                {
                    entries.push(default_model);
                }
                total += entries.len();
                s.push_str(&format!("  [{name}]（{} 个）\n", entries.len()));
                if entries.is_empty() {
                    s.push_str("    （未声明可用模型）\n");
                }
                for model in entries.iter().take(20) {
                    let marker = if self.qualified_model(name, model) == current {
                        " *"
                    } else {
                        ""
                    };
                    s.push_str(&format!("    - {model}{marker}\n"));
                }
                if entries.len() > 20 {
                    s.push_str(&format!(
                        "    … 还有 {} 个（完整目录：`sinocode models`）\n",
                        entries.len() - 20
                    ));
                }
            }
            if total == 0 {
                s.push_str("可用模型：均未声明（可直接 /model <模型名> 指定）。\n");
            }
        }
        s.push_str("切换：/model 打开选择器，或 /model <模型名>；推理强度：/think off|auto|low|medium|high|xhigh");
        s
    }

    fn cmd_think(&mut self, args: &str) {
        let level = args.trim();
        if level.is_empty() {
            let current = self
                .reasoning_effort
                .map(|effort| effort.as_str())
                .unwrap_or("(跟随 agent_effort_level 默认)");
            self.push_notice(&format!(
                "当前推理强度：{current}\n用法：/think <off|auto|low|medium|high|xhigh>（扩展: minimal, max）\n快捷：/fast /normal /high /ultra\n说明：off 关闭思考；auto 清除覆盖，回到 agent.agent_effort_level 的四档映射；xhigh 取模型支持的最高推理档。"
            ));
            return;
        }
        // off：显式关闭思考（ReasoningEffort::None 覆盖）；
        // auto/default/reset：清除显式覆盖，回到 config 里的 agent_effort_level 映射。
        // 需要这两个出口是因为覆盖值随 config 进引擎，没有它就没法「撤回/关闭」。
        if matches!(level.to_lowercase().as_str(), "auto" | "default" | "reset") {
            self.reasoning_effort = None;
            self.push_notice(
                "推理强度覆盖已清除，跟随 agent.agent_effort_level 映射（fast→low / normal→medium / high→high / ultra→xhigh），下一条消息生效。",
            );
            return;
        }
        if matches!(level.to_lowercase().as_str(), "off") {
            self.set_effort(ReasoningEffort::None, "off");
            return;
        }
        match ReasoningEffort::from_str(level) {
            Some(effort) => self.set_effort(effort, level),
            None => self.push_notice(
                "未知推理强度。可选：off、auto、low、medium、high（扩展：minimal、xhigh、max）。",
            ),
        }
    }

    fn set_effort(&mut self, effort: ReasoningEffort, label: &str) {
        self.reasoning_effort = Some(effort);
        // v1.0.588：与 apply_model_choice 同口径（静态 ∪ 网关动态能力）
        let dynamic = self
            .router
            .resolve_agent_provider_name()
            .map(|p| {
                self.router
                    .provider_supports_reasoning(&p, &self.model_name)
            })
            .unwrap_or(false);
        let supported = self.provider.supports_reasoning_effort()
            && (sinocode_models::model_catalog::supports_reasoning(&self.model_name) || dynamic);
        let note = if supported {
            "下一条消息生效。"
        } else {
            "当前 provider/模型未声明支持 reasoning_effort，可能不生效。"
        };
        self.push_notice(&format!(
            "推理强度已设为 {label}（{}），{note}",
            effort.as_str()
        ));
    }

    // =========================================================================
    // 定时任务（用户级持久化 + 常驻 watcher 触发，与模型 schedule_* 工具共享任务表）
    // =========================================================================

    /// `/schedule`：登记 cron 定时任务。
    ///
    /// 与 REPL 同源解析（带引号 cron 表达式 或 裸首个 token）；到点由本 TUI 的常驻
    /// watcher 触发——载荷是斜杠命令就走命令分派、否则当一条用户消息发给模型，
    /// 忙时排队、闲时执行。任务表持久化在 `~/.sinocode/scheduled_tasks.json`，
    /// 跨进程/重启保留，与模型 `schedule_*` 工具、REPL、GUI 共享同一份。
    fn cmd_schedule(&mut self, args: &str) {
        let rest = args.trim();
        if rest.is_empty() {
            self.push_notice(
                "用法: /schedule <cron表达式> <命令或提示词>\n示例: /schedule \"0 9 * * 1-5\" /review\n      /schedule \"*/5 * * * *\" 汇总昨天的提交并列出风险点\n管理: /schedule list | /schedule remove <ID> | /schedule toggle <ID>\ncron 按本地时间解释；到点由本 TUI 触发（忙时排队、闲时执行）。",
            );
            return;
        }
        // 管理子命令：cron 表达式只含数字与 `* , - /`，不会与这些词冲突。
        let mut tokens = rest.split_whitespace();
        match tokens.next().unwrap_or("") {
            "list" | "ls" => {
                self.push_notice(&self.schedule_list_text());
                return;
            }
            "remove" | "rm" | "delete" => {
                let id = tokens.next().unwrap_or("").to_string();
                if id.is_empty() {
                    self.push_notice("用法: /schedule remove <任务ID>（ID 见 /schedule list）");
                    return;
                }
                self.schedule_mutate(&id, true);
                return;
            }
            "toggle" | "enable" | "disable" => {
                let id = tokens.next().unwrap_or("").to_string();
                if id.is_empty() {
                    self.push_notice("用法: /schedule toggle <任务ID>（ID 见 /schedule list）");
                    return;
                }
                self.schedule_mutate(&id, false);
                return;
            }
            _ => {}
        }
        // 解析带引号的 cron 表达式；不带引号则首个空格前是表达式。
        let (expression, command) = if let Some(stripped) = rest.strip_prefix('"') {
            match stripped.find('"') {
                Some(end) => {
                    let expr = &stripped[..end];
                    let cmd = stripped[end + 1..].trim();
                    (expr.to_string(), cmd.to_string())
                }
                None => {
                    self.push_notice("[错误] cron 表达式缺少闭合引号");
                    return;
                }
            }
        } else {
            let tokens: Vec<&str> = rest.splitn(2, ' ').collect();
            if tokens.len() < 2 {
                self.push_notice("用法: /schedule <cron表达式> <命令或提示词>");
                return;
            }
            (tokens[0].to_string(), tokens[1].to_string())
        };
        if command.is_empty() {
            self.push_notice("[错误] 必须指定要执行的命令");
            return;
        }
        // 先 clone 出 Arc 再锁：借用不跨 push_notice（mutable self）存活。
        let result = match self.scheduler.clone() {
            Some(scheduler) => scheduler
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .add_cron_task(command.clone(), &expression, command, None),
            None => Err("当前 TUI 未装配调度器".to_string()),
        };
        match result {
            Ok(id) => self.push_notice(&format!(
                "已添加定时任务 (ID: {}, cron: {})\ncron 按本地时间解释；到点后载荷是斜杠命令就按命令执行，否则当作一条用户消息发给模型。\n任务持久化到 ~/.sinocode/scheduled_tasks.json，跨进程/重启保留；到点由本宿主触发（忙时排队、闲时执行）。",
                id, expression
            )),
            Err(e) => self.push_notice(&format!("添加定时任务失败: {e}")),
        }
    }

    /// `/schedule list`：列出用户级任务表（先读刷新，看到别的宿主登记/推进的任务）。
    fn schedule_list_text(&self) -> String {
        let tasks = match self.scheduler.clone() {
            Some(scheduler) => {
                let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                guard.refresh_from_storage();
                guard.list_tasks().to_vec()
            }
            None => {
                return "当前 TUI 未装配调度器".to_string();
            }
        };
        if tasks.is_empty() {
            return "没有定时任务。用 /schedule <cron表达式> <命令> 或 /loop <间隔> <命令> 登记。"
                .to_string();
        }
        let mut s = format!("定时任务列表 (共 {} 个)：\n", tasks.len());
        for task in &tasks {
            let status = if task.enabled { "启用" } else { "禁用" };
            let schedule_desc = match &task.schedule {
                sinocode_core::scheduler::ScheduleMode::Cron { expression } => {
                    format!("cron: {expression}")
                }
                sinocode_core::scheduler::ScheduleMode::Interval { description, .. } => {
                    format!("间隔: {description}")
                }
                sinocode_core::scheduler::ScheduleMode::Once { delay_seconds } => {
                    format!("延迟: {delay_seconds}s")
                }
            };
            s.push_str(&format!(
                "[{}] {} - {} ({})\n  下次执行: {}  已执行: {} 次  最近投递: {}\n",
                task.id,
                status,
                task.command,
                schedule_desc,
                task.next_run.as_deref().unwrap_or("N/A"),
                task.run_count,
                match &task.last_delivery {
                    Some(r) => match &r.detail {
                        Some(d) => format!("{}@{}({})", r.outcome.label(), r.at, d),
                        None => format!("{}@{}", r.outcome.label(), r.at),
                    },
                    None => "无回执".to_string(),
                }
            ));
        }
        s.push_str("删除: /schedule remove <ID>   启停: /schedule toggle <ID>");
        s
    }

    /// 删除（`remove = true`）或启停一条任务，并把结果推成通知。
    ///
    /// 注意 `TaskScheduler::toggle_task` 的返回值是**切换后的启用状态**，不是
    /// 「是否找到」：停用一个启用中的任务会返回 `false`。若直接拿它当成功标志，
    /// 停用会被误报成「找不到任务」（实测 2026-12-03）。这里先查任务是否在表里
    /// 判定命中，再切换并把新的启用状态回显出来。
    fn schedule_mutate(&mut self, id: &str, remove: bool) {
        let outcome = match self.scheduler.clone() {
            Some(scheduler) => {
                let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                guard.refresh_from_storage();
                if remove {
                    guard.remove_task(id).then_some(None)
                } else {
                    let exists = guard.list_tasks().iter().any(|t| t.id == id);
                    if exists {
                        let now_enabled = guard.toggle_task(id);
                        Some(Some(now_enabled))
                    } else {
                        None
                    }
                }
            }
            None => {
                self.push_notice("当前 TUI 未装配调度器");
                return;
            }
        };
        match outcome {
            Some(None) => self.push_notice(&format!("已删除定时任务 {id}")),
            Some(Some(true)) => self.push_notice(&format!("已启用定时任务 {id}")),
            Some(Some(false)) => self.push_notice(&format!("已停用定时任务 {id}")),
            None => {
                let action = if remove { "删除" } else { "切换状态" };
                self.push_notice(&format!(
                    "{action}失败：找不到任务 {id}（用 /schedule list 查看 ID）"
                ));
            }
        }
    }

    /// `/loop`：登记固定间隔循环任务（用户级持久化，到点由常驻 watcher 触发）。
    fn cmd_loop(&mut self, args: &str) {
        let rest = args.trim();
        if rest.is_empty() {
            self.push_notice(
                "用法: /loop <间隔> <命令或提示词>\n示例: /loop 5m /review\n      /loop 1h 检查 CI 状态，失败就定位第一个报错\n间隔单位: s(秒) m(分) h(时) d(天)，最小 1 秒",
            );
            return;
        }
        let tokens: Vec<&str> = rest.splitn(2, ' ').collect();
        if tokens.len() < 2 {
            self.push_notice("用法: /loop <间隔> <命令或提示词>");
            return;
        }
        let interval = tokens[0];
        let command = tokens[1].to_string();
        // 先 clone 出 Arc 再锁：借用不跨 push_notice（mutable self）存活。
        let result = match self.scheduler.clone() {
            Some(scheduler) => scheduler
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .add_interval_task(command.clone(), interval, command, None),
            None => Err("当前 TUI 未装配调度器".to_string()),
        };
        match result {
            Ok(id) => self.push_notice(&format!(
                "已添加循环任务 (ID: {}, 间隔: {})\n到点后载荷是斜杠命令就按命令执行，否则当作一条用户消息发给模型；一轮推理进行中会排队等它结束。\n任务持久化到 ~/.sinocode/scheduled_tasks.json，跨进程/重启保留；到点由本宿主触发。",
                id, interval
            )),
            Err(e) => self.push_notice(&format!("添加循环任务失败: {e}")),
        }
    }

    fn provider_text(&self) -> String {
        let config = self.provider.config();
        format!(
            "Provider：{:?}\n模型：{}\n端点：{}\n上下文窗口：{}\n最大输出：{}\n能力：工具={} 图像={} Prompt Cache={} 扩展思考={} 推理强度={}",
            self.provider.provider_type(),
            self.model_name,
            config.base_url,
            config.max_context_window,
            self.provider.max_output_tokens(),
            config.supports_tools,
            config.supports_images,
            config.supports_prompt_caching,
            config.supports_extended_thinking,
            self.provider.supports_reasoning_effort(),
        )
    }

    // =========================================================================
    // 上下文
    // =========================================================================

    fn context_text(&self) -> String {
        let chars: usize = self
            .messages
            .iter()
            .map(|m| m.content.as_text().chars().count())
            .sum();
        let tool_chars: usize = self
            .tools
            .iter()
            .map(|tool| {
                serde_json::to_string(tool)
                    .map(|json| json.chars().count())
                    .unwrap_or(0)
            })
            .sum();
        // 粗估：中文约 1 字 1 token，英文约 4 字符 1 token；这里取 /3 的折中值
        let estimate = (chars + tool_chars) / 3;
        let used = if self.context_window == 0 {
            0.0
        } else {
            estimate as f64 / self.context_window as f64 * 100.0
        };
        format!(
            "上下文估算：\n  消息字符：{chars}\n  工具定义字符：{tool_chars}\n  估算 Token：{estimate}\n  上下文窗口：{}\n  估算占用：{used:.1}%\n  已记账 Token：输入 {} / 输出 {}\n提示：/compact 可让模型压缩上下文。",
            self.context_window,
            self.total_prompt_tokens,
            self.total_completion_tokens,
        )
    }

    /// `/compact`：真正的上下文压缩（与 GUI 同语义）。
    ///
    /// - 运行中：入队 `ManualCompact` 软中断，由 core 在迭代边界走 `step_compact`
    ///   （与 GUI 运行中一致，不抢当前推理）；
    /// - 空闲：直接调 `compact_conversation_direct`（LLM 摘要），失败降级规则压缩。
    ///
    /// 命令目录把 `/compact` 标成 `Prompt` 是面向 GUI 的「可带压缩指令」语义；
    /// TUI 在这里显式接管，否则命令会被当成一句普通用户消息发给模型——模型只会
    /// 口头总结一遍，历史一条都不会被折叠。
    fn cmd_compact(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let directives = args.trim().to_string();
        // 空闲态压缩在途：重复 /compact 会并发烧两次 LLM，且两个结果互相覆盖。
        // `compaction_inflight` 是自动压缩收尾窗口（tui.rs 的「正在压缩上下文」），
        // 此时手动 /compact 会与在途自动压缩互相覆盖结果，与 /clear 同口径拦住。
        if self.compact_inflight || self.compaction_inflight {
            self.push_notice("上一次压缩仍在进行，请稍候…");
            return;
        }
        if self.is_generating {
            // 运行中：入队软中断，core 在下一个迭代边界执行 step_compact。
            let Some(sid) = self.session_id.clone() else {
                self.push_notice("会话未持久化，无法排队压缩；请等本轮结束后再执行 /compact。");
                return;
            };
            sinocode_core::soft_interrupt::queue_manual_compact(&sid, &directives);
            self.push_notice("已排队压缩：本轮迭代边界执行，压缩摘要会随后出现在对话区。");
            return;
        }

        // 历史太短（只剩 system + 1 轮）时压缩无意义，避免白烧一次 LLM。
        let conversational = self.messages.iter().filter(|m| m.role != "system").count();
        if conversational <= 2 {
            self.push_notice(&format!(
                "对话历史较短（{conversational} 条对话消息），无需压缩。"
            ));
            return;
        }

        // 摘要路由 + 策略表：与运行中 step_compact 同口径，否则「摘要路由到
        // 更小模型」「按模型覆盖摘要输出上限」在手动压缩里全部失效。
        let target = sinocode_core::context::ContextManager::resolve_summarization_target(
            self.config.agent.compaction_summarization_model.as_deref(),
            Some(self.model_name.as_str()),
            &self.model_name,
        );
        let (target_provider_name, summarization_model) = target;
        let provider = if !target_provider_name.is_empty() {
            self.router
                .get_provider(&target_provider_name)
                .cloned()
                .unwrap_or_else(|| self.provider.clone())
        } else {
            self.router
                .resolve_provider_for_model(&summarization_model)
                .and_then(|(name, _)| self.router.get_provider(&name).cloned())
                .unwrap_or_else(|| self.provider.clone())
        };
        let provider_type = provider.provider_type();
        let max_tokens_override =
            sinocode_core::context::ContextManager::resolve_model_compaction_policy(
                &self.config.agent.compaction_model_policies,
                provider_type.as_str(),
                &summarization_model,
            )
            .and_then(|p| p.max_tokens);
        let history = self.messages.clone();
        let directives_for_llm = directives.clone();
        let base_snapshot = self.context_snapshot.clone();
        let hook_manager = self.hook_manager.clone();
        let session_id = self.session_id.clone().unwrap_or_default();
        let tx = tx.clone();
        self.compact_inflight = true;
        self.push_notice("正在用模型摘要压缩上下文（会调用一次 LLM）…");
        tokio::spawn(async move {
            // 引擎归一 B5：空闲态 /compact 此前完全绕过 hooks。与 GUI
            // `compress_context_impl` / CLI REPL `run_compact_hook` 同一口径：
            // PreCompact 是 Gate（deny 必须干净终止），PostCompact 是 Observer。
            if let Err(reason) = run_tui_compact_hook(
                &hook_manager,
                sinocode_plugins::hooks::HookEvent::PreCompact,
                &session_id,
                true,
            )
            .await
            {
                let _ = tx.send(AppEvent::ManualCompactFinished(format!(
                    "压缩被 Hook 拦截：{reason}"
                )));
                return;
            }

            // 去掉展示层的 system（含旧摘要信封）与 fewshot：摘要函数只吃真实对话，
            // 旧信封由 ContextManager 内部按 `is_compaction_summary_envelope` 过滤
            // 并作为增量摘要起点。system 提示会由压缩函数从 messages 里自行保留，
            // 不在这里预剥——它要按信封/非信封分别处理。
            let mut msgs: Vec<sinocode_models::types::ChatMessage> = history
                .iter()
                .filter(|m| m.name.as_deref() != Some("fewshot"))
                .cloned()
                .collect();
            let before = msgs.len();

            // 走已导出的直接压缩入口（内部自带：旧摘要提取 → 迭代式摘要 →
            // system 保留/替换 → stable-id 继承），不要在这里再建一份临时
            // ContextManager：那会重复注入 system 头，也拿不到「是否真的压缩」。
            let result =
                sinocode_core::context::ContextManager::compact_conversation_direct_with_budget(
                    &mut msgs,
                    provider.as_ref(),
                    &directives_for_llm,
                    max_tokens_override,
                )
                .await;

            match result {
                // `Ok(None)` = 无需压缩或摘要未生效（历史太短/LLM 降级且无可折叠段）。
                // 必须与成功区分，否则会谎报「已压缩」并白白 +1 压缩计数。
                Ok(None) => {
                    let _ = tx.send(AppEvent::ManualCompactFinished(
                        "本次没有产生有效压缩（历史较短或摘要未生效），上下文保持不变。"
                            .to_string(),
                    ));
                }
                Ok(Some(summary)) => {
                    // Observer 口径：只记日志，proceed=false 不回滚已完成的压缩。
                    let _ = run_tui_compact_hook(
                        &hook_manager,
                        sinocode_plugins::hooks::HookEvent::PostCompact,
                        &session_id,
                        false,
                    )
                    .await;
                    // 被折叠的旧前缀（供上滚归档）：压缩后仍保留的尾部之前的部分
                    let archived = super::engine_adapter::archived_prefix(&history, &msgs);
                    // 压缩状态快照：以本轮压缩为准，带上基线的计数。
                    // `compaction_count` 必须 +1，否则 `/context` 与自动压缩冷却
                    // 看到的仍是压缩前的计数（GUI 空闲路径同样自增）。
                    let mut snapshot = base_snapshot.unwrap_or_default();
                    snapshot.compacted_summary = Some(summary);
                    snapshot.compaction_count = snapshot.compaction_count.saturating_add(1);
                    let after = msgs.len();
                    let _ = tx.send(AppEvent::ManualCompactDone {
                        messages: msgs,
                        archived,
                        before,
                        after,
                        snapshot: Some(snapshot),
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::ManualCompactFinished(format!(
                        "LLM 摘要压缩失败：{e}。已保留原历史，可稍后重试 /compact。"
                    )));
                }
            }
        });
    }

    fn cmd_cost(&mut self, args: &str, tx: &mpsc::UnboundedSender<AppEvent>) {
        let args = args.trim();
        if args.contains("--all") {
            spawn_notice(tx, async move {
                match SessionStore::default_path() {
                    Ok(store) => match store.aggregate_costs().await {
                        Ok(agg) => format!(
                            "跨会话消费汇总：\n  会话数：{}\n  费用：${:.4}\n  输入 Token：{}\n  输出 Token：{}",
                            agg.session_count,
                            agg.total_cost_usd,
                            agg.total_input_tokens,
                            agg.total_output_tokens
                        ),
                        Err(e) => format!("聚合消费失败：{e}"),
                    },
                    Err(e) => format!("无法初始化会话存储：{e}"),
                }
            });
            self.push_notice("正在聚合历史会话消费 …");
            return;
        }
        let summary = sinocode_models::provider_activity::summary_text();
        let cache = crate::turn_metrics::fmt_cache_hit(
            self.total_cache_read_tokens,
            self.total_prompt_tokens,
        )
        .unwrap_or_else(|| "缓存：未上报".to_string());
        self.push_notice(&format!(
            "消费账本：\n{summary}\n本次会话已记账：输入 {} / 输出 {} Token，{cache}（读 {} / 写 {}）。\n提示：/cost --all 聚合全部历史会话。",
            self.total_prompt_tokens,
            self.total_completion_tokens,
            self.total_cache_read_tokens,
            self.total_cache_creation_tokens
        ));
    }

    fn git_diff_text(&self) -> String {
        let dir = self.executor.context().working_dir.clone();
        let stat = git_output(&dir, &["diff", "--stat"]);
        let status = git_output(&dir, &["status", "--short"]);
        let mut s = String::from("工作区变更：\n");
        match status {
            Ok(text) if !text.trim().is_empty() => {
                s.push_str("【git status --short】\n");
                s.push_str(&truncate(&text, 4000));
                s.push('\n');
            }
            Ok(_) => s.push_str("  git status：干净\n"),
            Err(e) => {
                s.push_str(&format!("  git status 失败：{e}\n"));
            }
        }
        match stat {
            Ok(text) if !text.trim().is_empty() => {
                s.push_str("【git diff --stat】\n");
                s.push_str(&truncate(&text, 4000));
            }
            Ok(_) => s.push_str("  git diff：无未暂存改动"),
            Err(e) => s.push_str(&format!("  git diff 失败：{e}")),
        }
        s
    }

    fn tools_audit_text(&self) -> String {
        let mut rows: Vec<(String, usize)> = self
            .tools
            .iter()
            .map(|tool| {
                let chars = serde_json::to_string(tool)
                    .map(|json| json.chars().count())
                    .unwrap_or(0);
                (tool.function.name.clone(), chars / 3)
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.1));
        let total: usize = rows.iter().map(|(_, tokens)| *tokens).sum();
        let mut s = format!(
            "工具定义 Token 估算（共 {} 个，约 {} Token）：\n",
            rows.len(),
            total
        );
        for (name, tokens) in rows.iter().take(25) {
            s.push_str(&format!("  {name:<28} ~{tokens}\n"));
        }
        if rows.len() > 25 {
            s.push_str(&format!("  … 还有 {} 个\n", rows.len() - 25));
        }
        s.push_str("提示：工具定义每轮都会发送；精简工具可降低固定开销。");
        s
    }

    fn cmd_plan(&mut self) {
        self.toggle_plan_mode();
        self.push_notice(&format!(
            "Plan 模式：{}",
            if self.plan_mode {
                "开（只读，不改文件）"
            } else {
                "关"
            }
        ));
    }

    // =========================================================================
    // 工作区与安全
    // =========================================================================

    fn cmd_trust(&mut self, args: &str) {
        let root = PathBuf::from(&self.executor.context().working_dir);
        match args.trim().to_lowercase().as_str() {
            "" | "status" => {
                let status = sinocode_core::workspace_trust_status(&root);
                let hint = match status {
                    sinocode_core::TrustStatus::Trusted => {
                        "项目内 hooks / 扩展 / MCP / config.toml 会加载。"
                    }
                    _ => "未信任：仅加载全局资源；运行 /trust 信任，/trust off 撤销。",
                };
                self.push_notice(&format!(
                    "工作区：{}\n信任状态：{}\n{}",
                    root.display(),
                    status,
                    hint
                ));
            }
            "off" | "untrust" => {
                if sinocode_core::untrust_workspace(&root) {
                    self.push_notice("已撤销工作区信任：项目内 hooks/扩展/配置不再加载。");
                } else {
                    self.push_notice("撤销信任失败：无法写入信任记录。");
                }
            }
            _ => {
                if sinocode_core::trust_workspace(&root, Some("TUI /trust 命令")) {
                    self.push_notice(
                        "已信任工作区。项目 config.toml 将在下次启动生效；hooks/扩展在重启后加载。",
                    );
                } else {
                    self.push_notice("信任失败：无法写入信任记录。");
                }
            }
        }
    }

    fn permissions_text(&self) -> String {
        let rules = self.executor.permission_rules_handle();
        let guard = rules.read().unwrap_or_else(|e| e.into_inner());
        let mode = self
            .executor
            .context()
            .permission_mode
            .read()
            .map(|m| m.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        let path = crate::runtime::permissions_file_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(无法定位用户主目录)".to_string());
        let mut s = format!("权限模式：{mode}\n规则文件：{path}\n");
        s.push_str(&format!("allow（{}）：\n", guard.allow.len()));
        for rule in guard.allow.iter().take(30) {
            s.push_str(&format!("  + {rule}\n"));
        }
        s.push_str(&format!("deny（{}）：\n", guard.deny.len()));
        for rule in guard.deny.iter().take(30) {
            s.push_str(&format!("  - {rule}\n"));
        }
        s.push_str(&format!("ask（{}）：\n", guard.ask.len()));
        for rule in guard.ask.iter().take(30) {
            s.push_str(&format!("  ? {rule}\n"));
        }
        s.push_str("修改：/permissions mode <strict|recommended|relaxed|full>\n");
        // 循环键取自生效键位表：被重绑或摘键后不写假提示（与底栏同一口径）
        if let Some(k) = self
            .keymap
            .bindings_of(keymap::TuiAction::CyclePermission)
            .first()
        {
            s.push_str(&format!(
                "      {} 循环切换（仅本会话生效，不写盘）\n",
                k.label()
            ));
        }
        s.push_str("      /permissions add|remove|clear <allow|deny|ask> [rule]\n");
        s.push_str("与 GUI 设置页共用同一份 config.toml 与 permissions.json；GUI 侧的修改在下次启动 TUI 时生效。");
        s
    }

    /// `/permissions` 权限设置：模式切换 + allow/deny/ask 规则管理
    ///
    /// 与 REPL 的 `/permissions`（`slash/handlers.rs`）和 GUI 安全页共用同一份
    /// 存储：权限模式落 `~/.sinocode/config.toml`（executor 句柄即时生效），
    /// 规则落 `~/.sinocode/permissions.json`。GUI 侧改动在 TUI 下次启动时生效。
    ///
    /// 内存变更（`set_permission_mode` / `apply_permission_rule_*`）与落盘
    /// 分离：测试直接调内存版，不碰真实用户目录。
    fn cmd_permissions(&mut self, args: &str) {
        let parts: Vec<&str> = args.splitn(3, ' ').collect();
        match parts.first().copied().unwrap_or("list") {
            "" | "list" | "show" => self.push_notice(&self.permissions_text()),
            "mode" => self.cmd_permissions_mode(parts.get(1).copied().unwrap_or("").trim()),
            "add" | "remove" => {
                let sub = parts.first().copied().unwrap_or("add");
                let list_name = parts.get(1).copied().unwrap_or("");
                let rule = parts.get(2).copied().unwrap_or("").trim();
                if !matches!(list_name, "allow" | "deny" | "ask") || rule.is_empty() {
                    self.push_notice(&format!(
                        "用法: /permissions {sub} <allow|deny|ask> <rule>\n示例: /permissions {sub} allow run_command(git status)"
                    ));
                    return;
                }
                let message = if sub == "add" {
                    self.apply_permission_rule_add(list_name, rule)
                } else {
                    self.apply_permission_rule_remove(list_name, rule)
                };
                // 已存在的规则/未命中的移除不重复落盘
                if message.starts_with('✓') {
                    match self.persist_permission_rules() {
                        None => self.push_notice(&format!("{message}\n（已写入 ~/.sinocode/permissions.json，GUI 与 REPL 共用，立即生效）")),
                        Some(err) => self.push_notice(&format!(
                            "{message}\n（内存已生效，但 {err}——下次启动会回退，请检查目录权限）"
                        )),
                    }
                } else {
                    self.push_notice(&message);
                }
            }
            "clear" => {
                let list_name = parts.get(1).copied().unwrap_or("").trim();
                let message = match list_name {
                    "" => self.apply_permission_rule_clear(None),
                    "allow" | "deny" | "ask" => self.apply_permission_rule_clear(Some(list_name)),
                    other => {
                        self.push_notice(&format!(
                            "用法: /permissions clear [allow|deny|ask]（未知列表: {other}）"
                        ));
                        return;
                    }
                };
                match self.persist_permission_rules() {
                    None => self.push_notice(&format!(
                        "{message}\n（已写入 ~/.sinocode/permissions.json，立即生效）"
                    )),
                    Some(err) => self.push_notice(&format!(
                        "{message}\n（内存已生效，但 {err}——下次启动会回退，请检查目录权限）"
                    )),
                }
            }
            "tool" => {
                // /permissions tool                       列出 per-tool 策略
                // /permissions tool <名> <auto|confirm|deny>
                // /permissions tool <名> clear            恢复默认
                let name = parts.get(1).copied().unwrap_or("").trim();
                let policy = parts.get(2).copied().unwrap_or("").trim();
                if name.is_empty() {
                    self.push_notice(&self.tool_permissions_text());
                    return;
                }
                if policy.is_empty() || policy.eq_ignore_ascii_case("clear") {
                    let message = self.apply_tool_policy_clear(name);
                    match crate::runtime::persist_config_edit_to_user_config(|c| {
                        c.agent.tool_permissions.remove(name);
                    }) {
                        Ok(()) => self.push_notice(&format!(
                            "{message}\n（已写入 ~/.sinocode/config.toml，GUI 设置页共用；下一条消息起生效）"
                        )),
                        Err(e) => self.push_notice(&format!(
                            "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                        )),
                    }
                    return;
                }
                let Some(parsed) = Self::parse_tool_policy(policy) else {
                    self.push_notice(&format!(
                        "[错误] 无效策略: {policy}（可选 auto/confirm/deny，或 clear 恢复默认）"
                    ));
                    return;
                };
                let message = self.apply_tool_policy_set(name, parsed);
                match crate::runtime::persist_config_edit_to_user_config(|c| {
                    c.agent.tool_permissions.insert(name.to_string(), parsed);
                }) {
                    Ok(()) => self.push_notice(&format!(
                        "{message}\n（已写入 ~/.sinocode/config.toml，GUI 设置页共用；下一条消息起生效）"
                    )),
                    Err(e) => self.push_notice(&format!(
                        "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                    )),
                }
            }
            "whitelist" => {
                // /permissions whitelist                     查看生效白名单
                // /permissions whitelist add|remove <命令>    增删（支持 * 通配）
                // /permissions whitelist clear                清空 = 不限制
                let sub = parts.get(1).copied().unwrap_or("list");
                let rest = parts.get(2).copied().unwrap_or("").trim();
                match sub {
                    "list" | "" => self.push_notice(&self.command_whitelist_text()),
                    "add" | "remove" => {
                        if rest.is_empty() {
                            self.push_notice(&format!("用法: /permissions whitelist {sub} <命令>（支持 * 通配，如 \"git *\"）"));
                            return;
                        }
                        let (message, list) = if sub == "add" {
                            self.apply_command_whitelist_add(rest)
                        } else {
                            self.apply_command_whitelist_remove(rest)
                        };
                        // 热通道 + 落盘
                        self.sync_command_whitelist_override(&list);
                        match crate::runtime::persist_config_edit_to_user_config(|c| {
                            c.general.allowed_commands = list;
                        }) {
                            Ok(()) => self.push_notice(&format!(
                                "{message}\n（已写入 ~/.sinocode/config.toml 并热同步执行器，立即生效）"
                            )),
                            Err(e) => self.push_notice(&format!(
                                "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                            )),
                        }
                    }
                    "clear" => {
                        let message = self.apply_command_whitelist_clear();
                        self.sync_command_whitelist_override(&Vec::new());
                        match crate::runtime::persist_config_edit_to_user_config(|c| {
                            c.general.allowed_commands = Vec::new();
                        }) {
                            Ok(()) => self.push_notice(&format!(
                                "{message}\n（已写入 ~/.sinocode/config.toml 并热同步执行器；白名单语义 = 空列表不限制）"
                            )),
                            Err(e) => self.push_notice(&format!(
                                "{message}\n（内存已生效，但 {e}——下次启动会回退）"
                            )),
                        }
                    }
                    other => self.push_notice(&format!(
                        "未知子命令: whitelist {other}。可用: list, add, remove, clear"
                    )),
                }
            }
            other => self.push_notice(&format!(
                "未知子命令: {other}。可用子命令: list, mode, add, remove, clear, tool, whitelist"
            )),
        }
    }

    /// 解析 per-tool 策略参数（大小写不敏感）
    fn parse_tool_policy(text: &str) -> Option<sinocode_tools::types::PermissionPolicy> {
        use sinocode_tools::types::PermissionPolicy;
        match text.to_ascii_lowercase().as_str() {
            "auto" => Some(PermissionPolicy::Auto),
            "confirm" => Some(PermissionPolicy::Confirm),
            "deny" => Some(PermissionPolicy::Deny),
            _ => None,
        }
    }

    /// per-tool 策略清单文本（含未显式配置时的回退口径说明）
    fn tool_permissions_text(&self) -> String {
        let map = &self.config.agent.tool_permissions;
        let mut s = format!("per-tool 工具策略（{} 项显式配置）：\n", map.len());
        let mut names: Vec<_> = map.keys().collect();
        names.sort();
        for name in names {
            s.push_str(&format!("  {name}: {:?}\n", map[name]));
        }
        if map.is_empty() {
            s.push_str("  （无显式配置——需要审批的工具按 confirm 处理，其余 auto）\n");
        }
        s.push_str(
            "设置: /permissions tool <工具名> <auto|confirm|deny>；clear 恢复默认。\n\
             显式 deny 的工具在 TUI 不弹审批、直接拒；auto 不弹审批直接放行。",
        );
        s
    }

    /// 命令白名单的生效清单文本（含来源标注）
    fn command_whitelist_text(&self) -> String {
        let override_active = self
            .executor
            .allowed_commands_override_handle()
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        let (source, list) = match &override_active {
            Some(v) => ("运行时热更白名单", v.clone()),
            None => (
                "启动配置（config.general.allowed_commands）",
                self.config.general.allowed_commands.clone(),
            ),
        };
        if list.is_empty() {
            return format!("命令白名单：未启用（所有命令不受白名单限制）\n来源: {source}\n启用: /permissions whitelist add <命令>（支持 * 通配）");
        }
        let mut s = format!("命令白名单（{} 项，来源: {source}）：\n", list.len());
        for cmd in &list {
            s.push_str(&format!("  {cmd}\n"));
        }
        s.push_str("语义: 仅清单内命令直接执行，其余命令走审批/拒绝；clear = 清空（不限制）。");
        s
    }

    /// per-tool 策略写入（仅内存）：会话配置副本同步，审批门在下一条消息的
    /// 快照里生效
    pub(super) fn apply_tool_policy_set(
        &mut self,
        tool: &str,
        policy: sinocode_tools::types::PermissionPolicy,
    ) -> String {
        self.config
            .agent
            .tool_permissions
            .insert(tool.to_string(), policy);
        format!("✓ 已设置 {tool} 的工具策略: {policy:?}")
    }

    /// 移除 per-tool 策略（仅内存），恢复默认口径
    pub(super) fn apply_tool_policy_clear(&mut self, tool: &str) -> String {
        if self.config.agent.tool_permissions.remove(tool).is_some() {
            format!("✓ 已清除 {tool} 的显式策略（恢复默认口径）")
        } else {
            format!("ℹ️ {tool} 本就没有显式策略")
        }
    }

    /// 白名单加一条（仅内存）；首条会改变语义，提示里说明
    pub(super) fn apply_command_whitelist_add(&mut self, command: &str) -> (String, Vec<String>) {
        let was_empty = self.config.general.allowed_commands.is_empty();
        let mut list = std::mem::take(&mut self.config.general.allowed_commands);
        if list.iter().any(|c| c == command) {
            self.config.general.allowed_commands = list.clone();
            return (format!("ℹ️ 白名单已存在: {command}"), list);
        }
        list.push(command.to_string());
        self.config.general.allowed_commands = list.clone();
        let mut message = format!("✓ 已加入命令白名单: {command}");
        if was_empty {
            message.push_str(
                "\n⚠ 白名单从「未启用」变为「启用」：此后仅清单内命令直接执行，其余命令将走审批/拒绝。用 /permissions whitelist clear 可回到不限制。",
            );
        }
        self.sync_command_whitelist_override(&list);
        (message, list)
    }

    /// 白名单移除一条（仅内存）
    pub(super) fn apply_command_whitelist_remove(
        &mut self,
        command: &str,
    ) -> (String, Vec<String>) {
        let mut list = std::mem::take(&mut self.config.general.allowed_commands);
        let before = list.len();
        list.retain(|c| c != command);
        self.config.general.allowed_commands = list.clone();
        self.sync_command_whitelist_override(&list);
        if list.len() < before {
            (format!("✓ 已从白名单移除: {command}"), list)
        } else {
            (format!("ℹ️ 白名单中没有: {command}"), list)
        }
    }

    /// 清空白名单（仅内存）。语义 = 空列表不限制
    pub(super) fn apply_command_whitelist_clear(&mut self) -> String {
        self.config.general.allowed_commands = Vec::new();
        self.sync_command_whitelist_override(&Vec::new());
        "✓ 已清空命令白名单（不限制任何命令）".to_string()
    }

    /// 把内存白名单同步到执行器热通道（GUI set_config 同一份语义：空列表 = 不限制）
    fn sync_command_whitelist_override(&self, list: &[String]) {
        let effective = if list.is_empty() {
            None
        } else {
            Some(list.to_vec())
        };
        *self
            .executor
            .allowed_commands_override_handle()
            .write()
            .unwrap_or_else(|e| e.into_inner()) = effective;
    }

    /// `/sandbox`：查看/热切换沙箱设置（严格模式、网络访问）
    ///
    /// 与 GUI 安全页共用同一份 config.sandbox：修改后**就地重建**共享守卫
    /// （所有持有同一 Arc 的审批门立即用上新配置）并落盘 config.toml。
    /// 守卫未装配（测试）时仅落盘，重启后生效。
    fn cmd_sandbox(&mut self, args: &str) {
        let parts: Vec<&str> = args.split_whitespace().collect();
        match parts.as_slice() {
            [] | ["status"] => {
                let s = &self.config.sandbox;
                self.push_notice(&format!(
                    "沙箱设置：
  严格模式 (strict): {}
  网络访问 (network): {}

                     切换: /sandbox strict on|off　/sandbox network on|off
                     严格模式 = 白名单外命令需审批、越界路径硬拒；网络关 = web 工具硬拒。",
                    if s.strict_mode { "开" } else { "关" },
                    if s.network_enabled { "开" } else { "关" },
                ));
            }
            [field, value] => {
                let is_strict = match field.to_ascii_lowercase().as_str() {
                    "strict" => true,
                    "network" => false,
                    other => {
                        self.push_notice(&format!(
                            "[错误] 未知字段: {other}（可选 strict/network）"
                        ));
                        return;
                    }
                };
                let value = match value.to_ascii_lowercase().as_str() {
                    "on" | "开" => true,
                    "off" | "关" => false,
                    other => {
                        self.push_notice(&format!("[错误] 无效值: {other}（on/off）"));
                        return;
                    }
                };
                if is_strict {
                    self.config.sandbox.strict_mode = value;
                } else {
                    self.config.sandbox.network_enabled = value;
                }
                let persist = crate::runtime::persist_config_edit_to_user_config(|c| {
                    if is_strict {
                        c.sandbox.strict_mode = value;
                    } else {
                        c.sandbox.network_enabled = value;
                    }
                });
                let label = format!(
                    "{}={}",
                    if is_strict {
                        "严格模式"
                    } else {
                        "网络访问"
                    },
                    if value { "开" } else { "关" }
                );
                match (&self.sandbox_guard, &persist) {
                    (Some(guard), Ok(())) => {
                        // 就地重建守卫内容：审批门持有的同一 Arc 立即用上新配置
                        let cfg = self.config.clone();
                        let dir = self.executor.context().working_dir.clone();
                        let g = guard.clone();
                        tokio::spawn(async move {
                            crate::runtime::apply_sandbox_settings_in_place(&g, &cfg, &dir).await;
                        });
                        self.push_notice(&format!(
                            "✓ 沙箱 {label}（守卫已热重建，立即生效；config.toml 已写入，GUI 安全页共用）"
                        ));
                    }
                    (None, _) => {
                        self.push_notice(&format!("✓ 沙箱 {label}（守卫未装配，重启后生效）"));
                    }
                    (_, Err(e)) => {
                        self.push_notice(&format!(
                            "✓ 沙箱 {label}（内存已生效，但 {e}——下次启动会回退）"
                        ));
                    }
                }
            }
            other => self.push_notice(&format!(
                "用法: /sandbox [strict|network] [on|off]（当前参数: {other:?}）"
            )),
        }
    }

    /// `/permissions mode`：热切换权限模式并落盘 config.toml
    fn cmd_permissions_mode(&mut self, target: &str) {
        if target.is_empty() {
            let current = self
                .executor
                .permission_mode_handle()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            self.push_notice(&format!(
                "当前权限模式: {current}\n\
                 用法: /permissions mode <strict|recommended|relaxed|full>\n  \
                 strict      全部工具调用需确认\n  \
                 recommended 高风险才确认（默认）\n  \
                 relaxed     仅 Dangerous 级确认\n  \
                 full        全自动放行（谨慎）"
            ));
            return;
        }
        if !matches!(target, "strict" | "recommended" | "relaxed" | "full") {
            self.push_notice(&format!(
                "[错误] 无效权限模式: {target}（可选 strict/recommended/relaxed/full）"
            ));
            return;
        }
        self.set_permission_mode(target);
        // 落盘：GUI 设置页与 REPL `/permissions mode` 共用同一份 config.toml，
        // 三端互通。共享助手按「磁盘现状 + 新模式」写，会话启动快照不会把
        // 另一端运行期间写下的设置悄悄回退。写盘失败不回滚内存——本会话按
        // 用户的意思生效，只是重启后回旧值（与「始终允许」同一取舍）。
        let persist_note = match crate::runtime::persist_permission_mode_to_user_config(target) {
            Ok(()) => {
                "已写入 ~/.sinocode/config.toml（GUI 设置页与 CLI 共用，重启后仍有效）".to_string()
            }
            Err(e) => format!("写盘失败（本会话仍已生效，重启后回旧值）: {e}"),
        };
        self.push_notice(&format!("权限模式已切换为: {target}\n{persist_note}"));
    }

    /// 权限模式热切换（仅内存）：executor 句柄即时生效 + 会话配置副本同步
    ///
    /// 落盘由调用方决定：真实命令写 config.toml，测试不碰磁盘。
    pub(super) fn set_permission_mode(&mut self, mode: &str) {
        *self
            .executor
            .permission_mode_handle()
            .write()
            .unwrap_or_else(|e| e.into_inner()) = mode.to_string();
        self.config.agent.permission_mode = mode.to_string();
    }

    /// 添加一条权限规则（仅内存）。与审批门/「始终允许」用同一份规则集。
    pub(super) fn apply_permission_rule_add(&mut self, list_name: &str, rule: &str) -> String {
        let rules_handle = self.executor.permission_rules_handle();
        let mut guard = rules_handle.write().unwrap_or_else(|e| e.into_inner());
        let target = match list_name {
            "allow" => &mut guard.allow,
            "deny" => &mut guard.deny,
            _ => &mut guard.ask,
        };
        if target.iter().any(|r| r == rule) {
            return format!("ℹ️ 规则已存在于 {list_name} 列表: {rule}");
        }
        target.push(rule.to_string());
        format!("✓ 已添加 {list_name} 规则: {rule}")
    }

    /// 移除匹配的权限规则（仅内存）
    pub(super) fn apply_permission_rule_remove(&mut self, list_name: &str, rule: &str) -> String {
        let rules_handle = self.executor.permission_rules_handle();
        let mut guard = rules_handle.write().unwrap_or_else(|e| e.into_inner());
        let target = match list_name {
            "allow" => &mut guard.allow,
            "deny" => &mut guard.deny,
            _ => &mut guard.ask,
        };
        let before = target.len();
        target.retain(|r| r != rule);
        let removed = before - target.len();
        if removed > 0 {
            format!("✓ 已从 {list_name} 列表移除 {removed} 条规则: {rule}")
        } else {
            format!("ℹ️ 未在 {list_name} 列表中找到规则: {rule}")
        }
    }

    /// 清空权限规则（仅内存）：指定列表或全部
    fn apply_permission_rule_clear(&mut self, list_name: Option<&str>) -> String {
        let rules_handle = self.executor.permission_rules_handle();
        let mut guard = rules_handle.write().unwrap_or_else(|e| e.into_inner());
        match list_name {
            Some("allow") => guard.allow.clear(),
            Some("deny") => guard.deny.clear(),
            Some("ask") => guard.ask.clear(),
            _ => {
                guard.allow.clear();
                guard.deny.clear();
                guard.ask.clear();
            }
        }
        match list_name {
            Some(name) => format!("✓ 已清空 {name} 列表"),
            None => "✓ 已清空所有权限规则".to_string(),
        }
    }

    /// 当前规则集落盘到 ~/.sinocode/permissions.json；失败返回错误摘要
    fn persist_permission_rules(&self) -> Option<String> {
        let rules = self
            .executor
            .permission_rules_handle()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match crate::runtime::save_permission_rules(&rules) {
            Ok(()) => None,
            Err(e) => Some(e.to_string()),
        }
    }

    fn cmd_add_dir(&mut self, args: &str) {
        let raw = args.trim();
        if raw.is_empty() {
            self.push_notice("用法：/add-dir <路径>");
            return;
        }
        let root = self.executor.context().working_dir.clone();
        let candidate = PathBuf::from(raw);
        let absolute = if candidate.is_absolute() {
            candidate
        } else {
            PathBuf::from(&root).join(candidate)
        };
        let canonical = absolute.canonicalize().unwrap_or(absolute);
        if !canonical.exists() {
            self.push_notice(&format!("目录不存在：{}", canonical.display()));
            return;
        }
        let pattern = format!("{}/**", canonical.display());
        self.executor.context().allow_path(&pattern);
        let project_root = Path::new(&root);
        let mut patterns = sinocode_core::path_allowlist::load(project_root);
        if !patterns.iter().any(|p| p == &pattern) {
            patterns.push(pattern.clone());
            if let Err(e) = sinocode_core::path_allowlist::save(project_root, &patterns) {
                self.push_notice(&format!(
                    "已在本会话放行 {}，但持久化失败：{e}",
                    canonical.display()
                ));
                return;
            }
        }
        self.push_notice(&format!(
            "已把目录加入路径白名单：{}\n（模式：{}，跨会话生效）",
            canonical.display(),
            pattern
        ));
    }

    fn mcp_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let mut candidates = vec![
            root.join(".mcp.json"),
            root.join(".sinocode").join("mcp.json"),
            root.join(".claude").join("mcp.json"),
        ];
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".sinocode").join("mcp.json"));
        }
        let mut s = String::from("MCP 配置：\n");
        let mut found = false;
        for path in &candidates {
            if !path.exists() {
                continue;
            }
            found = true;
            match count_mcp_servers(path) {
                Some(count) => s.push_str(&format!("  ✓ {}（{count} 个服务器）\n", path.display())),
                None => s.push_str(&format!(
                    "  ✓ {}（存在，但无法解析 mcpServers）\n",
                    path.display()
                )),
            }
        }
        if !found {
            s.push_str("  未找到 .mcp.json / .sinocode/mcp.json / .claude/mcp.json\n");
        }
        s.push_str("管理：用 CLI 的 /mcp list|add|remove（TUI 启动时按项目级/用户级配置连接）。");
        s
    }

    fn hooks_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let mut candidates = vec![
            root.join(".sinocode").join("settings.json"),
            root.join(".claude").join("settings.json"),
        ];
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".sinocode").join("settings.json"));
        }
        let mut s = String::from("Hooks 配置：\n");
        let mut found = false;
        for path in &candidates {
            if !path.exists() {
                continue;
            }
            found = true;
            match count_hooks(path) {
                Some(count) => s.push_str(&format!("  ✓ {}（{count} 个 hook）\n", path.display())),
                None => s.push_str(&format!(
                    "  ✓ {}（存在，未配置 hooks 字段）\n",
                    path.display()
                )),
            }
        }
        if !found {
            s.push_str("  未找到 settings.json。\n");
        }
        s.push_str("查看明细：CLI 的 /hooks list；配置格式：{\"hooks\": {\"PreToolUse\": [...]}}");
        s
    }

    fn agents_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let mut dirs = vec![root.join(".sinocode").join("agents")];
        dirs.push(root.join(".claude").join("agents"));
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".sinocode").join("agents"));
        }
        let mut s = String::from("自定义 Agent：\n");
        let mut total = 0;
        for dir in &dirs {
            if !dir.is_dir() {
                continue;
            }
            let mut names: Vec<String> = std::fs::read_dir(dir)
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
                .collect();
            names.sort();
            if names.is_empty() {
                continue;
            }
            total += names.len();
            s.push_str(&format!("  {}（{}）：\n", dir.display(), names.len()));
            for name in names {
                s.push_str(&format!("    - {name}\n"));
            }
        }
        if total == 0 {
            s.push_str("  未找到自定义 Agent（.sinocode/agents 或 .claude/agents）。\n");
        }
        s.push_str("调用：用 CLI 的 /agent <name> [args]。");
        s
    }

    // =========================================================================
    // 配置与诊断
    // =========================================================================

    fn config_text(&self) -> String {
        let project = sinocode_core::config::SinoCodeConfig::find_config_file();
        let user = sinocode_core::config::SinoCodeConfig::user_config_path_pub();
        let perms = crate::runtime::permissions_file_path();
        let store = dirs::home_dir()
            .map(|home| {
                home.join(".sinocode")
                    .join("sessions")
                    .display()
                    .to_string()
            })
            .unwrap_or_else(|| "(不可用)".to_string());
        let mut s = String::from("配置：\n");
        s.push_str(&format!(
            "  项目配置：{}\n",
            project
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(未找到)".to_string())
        ));
        s.push_str(&format!(
            "  用户配置：{}\n",
            user.map(|p| p.display().to_string())
                .unwrap_or_else(|| "(未找到)".to_string())
        ));
        s.push_str(&format!(
            "  权限规则：{}\n",
            perms
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(不可用)".to_string())
        ));
        s.push_str(&format!("  会话目录：{store}\n"));
        s.push_str(&format!(
            "  当前：模型={} 模式={} 上下文={} Plan={} 推理强度={}\n",
            self.model_name,
            if self.plan_mode { "Plan" } else { "Code" },
            self.context_window,
            self.plan_mode,
            self.reasoning_effort.map(|e| e.as_str()).unwrap_or("默认")
        ));
        s.push_str("修改配置：编辑上述 TOML/JSON，或运行 `/config set <键> <值>`。");
        s
    }

    /// `/config` 入口：无参展示现状，`set <键> <值>` 走 CLI 同一套写盘逻辑
    /// （键白名单、作用域、fail-fast 全部一致，避免两份实现漂移）。
    ///
    /// 写盘成功后重新加载内存配置并同步当前会话状态，让改动即时生效。
    fn cmd_config(&mut self, args: &str) {
        let rest = args.trim();
        if rest.is_empty() {
            self.push_notice(&self.config_text());
            return;
        }
        let (sub, tail) = match rest.split_once(char::is_whitespace) {
            Some((sub, tail)) => (sub, tail.trim_start()),
            None => (rest, ""),
        };
        match sub {
            "set" | "s" => {
                let (key, tail) = match tail.split_once(char::is_whitespace) {
                    Some((k, t)) => (k, t.trim_start()),
                    None => (tail, ""),
                };
                if key.is_empty() {
                    self.push_notice("用法：/config set <键> <值> [--scope user|project|active]");
                    return;
                }
                // 媒体槽位是**整对象 JSON**（通常含空格），整段剩余都算值，只剥离尾部
                // 的 `--scope`；其它键沿用「值取首个 token」，避免改变既有命令语义。
                let (value, scope_tail) = if matches!(key, "image_model" | "video_model") {
                    split_trailing_scope(tail)
                } else {
                    match tail.split_once(char::is_whitespace) {
                        Some((v, t)) => (v, t.trim_start()),
                        None => (tail, ""),
                    }
                };
                if value.is_empty() {
                    self.push_notice("用法：/config set <键> <值> [--scope user|project|active]");
                    return;
                }
                let mut scope_parts = scope_tail.split_whitespace();
                let scope = match scope_parts.next() {
                    Some("--scope") => match scope_parts.next() {
                        Some("user") => crate::cli_args::ScopeArg::User,
                        Some("project") => crate::cli_args::ScopeArg::Project,
                        Some("active") => crate::cli_args::ScopeArg::Active,
                        Some(other) => {
                            self.push_notice(&format!(
                                "未知作用域：{other}。可选 user|project|active"
                            ));
                            return;
                        }
                        None => {
                            self.push_notice("--scope 需要一个值：user|project|active");
                            return;
                        }
                    },
                    Some(other) => {
                        self.push_notice(&format!("未知参数：{other}。用法：/config set <键> <值> [--scope user|project|active]"));
                        return;
                    }
                    None => crate::cli_args::ScopeArg::Active,
                };
                // 复用 CLI 的 handle_config（quiet=true 避免 stdout 污染 TUI 屏幕）
                match crate::commands::handle_config(
                    Some(crate::cli_args::ConfigAction::Set {
                        key: key.to_string(),
                        value: value.to_string(),
                        scope,
                    }),
                    true,
                ) {
                    Ok(()) => {
                        // 写盘成功：重新加载并同步内存态，让本次会话立即看到新值
                        self.reload_config();
                        self.push_notice("⚙️  配置已保存并同步到当前会话。");
                    }
                    Err(e) => {
                        self.push_notice(&format!("设置配置项失败：{e}"));
                    }
                }
            }
            other => {
                self.push_notice(&format!(
                    "未知 /config 子命令：{other}。用法：/config [set <键> <值>]"
                ));
            }
        }
    }

    /// 重新加载 SinoCodeConfig 并同步到当前会话状态（模型名/上下文/plan/推理强度等）
    fn reload_config(&mut self) {
        let cfg = sinocode_core::config::SinoCodeConfig::load();
        // 模型与默认 provider：仅在用户未在会话里手动切过时跟随配置
        // （会话内的 /model 优先级高于配置文件，避免「改了配置却把模型改回去」）
        if self.model_name == cfg.general.default_model || self.model_name.is_empty() {
            self.model_name = cfg.general.default_model.clone();
        }
        // 同上：`/config set` 改了默认模型时，路由器 override 必须一起跟上，
        // 否则非推理路径与子代理仍按旧模型解析提供商。
        self.sync_router_model_override();
        self.context_window = cfg.general.context_window;
        self.plan_mode = cfg.agent.plan_mode;
        // plan_mode 有三处派生（见 `toggle_plan_mode`）：App 字段、工具层
        // `executor.context().plan_mode` 句柄、config 副本。`/config set
        // agent.plan_mode` 或 `/reload` 只改前两者会让界面显示 Plan 而工具层
        // 仍按旧值放行写操作——这里把句柄一并写回，保持三处同源。
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = self.plan_mode;
        // `permission_mode` 同样有三处派生（显示源 `App.config`、工具层
        // `executor.context().permission_mode` 句柄、`self.config` 副本）。
        // 只改前两者会让 UI 显示档位与实际审批档位相反（真实审批源是句柄，
        // 见 executor/approval.rs）；`/reload` 与 `/config set
        // agent.permission_mode` 必须把句柄一并写回。
        // 注意必须写 `cfg` 的新值：`self.config` 此时还是旧副本（替换在下面），
        // 写旧值等于没同步。
        self.sync_permission_mode_to_executor_handle(&cfg.agent.permission_mode);
        // 主题跟随配置：`/config set general.theme light` 后立即生效，不再等重启。
        self.theme = theme::Theme::from_config_and_env(Some(cfg.general.theme.as_str()));
        self.config = cfg.clone();
        // 默认命令体系热重载：`/config set agent.default_shell ...` 后执行器必须立即
        // 换 Shell。否则系统提示已按新值描述（step_prompt 读的是 self.config），
        // 实际 run_command 仍走旧 Shell，模型收到的语法指引与执行语义不一致。
        // 与 GUI state.rs 的 4.0c 热重载同口径。
        self.apply_shell_kind_from_config(&cfg);
        // 媒体工具热重载：`/config set image_model ...` / `video_model` 改了槽位后，
        // 已注册的 spawn_image / spawn_video 仍握着旧配置（工具定义与执行体在启动时
        // 注册一次）。与 GUI state.rs 同口径：用新配置重建执行体（先移除再注册），
        // 否则「配置改得进、工具仍按旧 provider/模型生成」。失败只告警不中断配置重载。
        self.refresh_media_tools_from_config(&cfg);
        // 推理强度覆盖（`/think` 设置）不随配置重载清除。
        // 配置里没有 reasoning-effort 的键（只有 `agent.thinking_effort_level` 走
        // 扩展思考预算，与 `reasoning_effort` 是两条通道），故重载时没有可跟随的
        // 值；此前这里无条件置 `None`，等于用户 `reload` 一次就丢掉刚设的强度。
        // 需要回到 `agent_effort_level` 四档映射时，用 `/think auto` 显式清除。
        // 权限/沙箱规则已在各自命令里直接落盘，这里只刷新引用
    }

    /// 把 `permission_mode` 同步到工具层句柄（`/reload` / `/config set` 共用）。
    ///
    /// 抽成独立方法便于回归测试直接断言「配置变化 → 执行器句柄变化」——
    /// `reload_config` 会读真实用户配置，不适合单测直接驱动。
    pub(crate) fn sync_permission_mode_to_executor_handle(&self, mode: &str) {
        *self
            .executor
            .context()
            .permission_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = mode.to_string();
    }

    /// 用给定配置把 `agent.default_shell` 同步到执行器上下文（`/config set` 后立即生效）。
    ///
    /// 抽成独立方法便于回归测试直接断言「配置变化 → 执行器 Shell 变化」，不必走
    /// `/config set` 的落盘路径（`reload_config` 从磁盘读，测试会碰真实用户配置）。
    pub(crate) fn apply_shell_kind_from_config(&self, cfg: &sinocode_core::config::SinoCodeConfig) {
        self.executor
            .context()
            .set_shell_kind(sinocode_tools::types::ShellKind::from_config(
                &cfg.agent.default_shell,
            ));
    }

    /// 用给定配置重建已注册的媒体工具执行体（`spawn_image` / `spawn_video`）。
    ///
    /// 抽成独立方法便于回归测试直接验证「配置变化 → 执行体被重建」，而不必
    /// 走 `/config set` 的落盘路径。注册表是活的：`spawn_engine_turn` 每轮由
    /// `build_engine` 重新读 `executor.registry()`，因此重注册对下一轮模型可见。
    pub(crate) fn refresh_media_tools_from_config(
        &self,
        cfg: &sinocode_core::config::SinoCodeConfig,
    ) {
        let working_dir = std::path::PathBuf::from(&self.executor.context().working_dir);
        if let Err(e) = sinocode_core::media_tools::refresh_media_tools(
            self.executor.registry(),
            sinocode_core::media_tools::MediaToolConfig::from_config(cfg),
            working_dir,
        ) {
            tracing::warn!("媒体工具热重载失败: {e}");
        }
    }

    fn doctor_text(&self) -> String {
        let root = PathBuf::from(&self.executor.context().working_dir);
        let trust = sinocode_core::workspace_trust_status(&root);
        let store_ok = sinocode_core::session_store::SessionStore::default_path().is_ok();
        let config_found = sinocode_core::config::SinoCodeConfig::find_config_file().is_some();
        let perms_found = crate::runtime::permissions_file_path()
            .map(|p| p.exists())
            .unwrap_or(false);
        let git = root.join(".git").exists();
        // v1.0.588：自检也纳入网关动态能力声明
        let dynamic = self
            .router
            .resolve_agent_provider_name()
            .map(|p| {
                self.router
                    .provider_supports_reasoning(&p, &self.model_name)
            })
            .unwrap_or(false);
        let reasoning = self.provider.supports_reasoning_effort()
            && (sinocode_models::model_catalog::supports_reasoning(&self.model_name) || dynamic);
        let mut s = String::from("TUI 自检：\n");
        s.push_str(&format!("  {} 工作目录：{}\n", ok(git), root.display()));
        s.push_str(&format!(
            "  {} 工作区信任：{}\n",
            ok(trust.is_trusted()),
            trust
        ));
        s.push_str(&format!(
            "  {} 配置文件：{}\n",
            ok(config_found),
            if config_found {
                "已找到"
            } else {
                "使用默认配置"
            }
        ));
        s.push_str(&format!(
            "  {} 权限规则文件：{}\n",
            ok(perms_found),
            if perms_found {
                "存在"
            } else {
                "未创建（使用内置规则）"
            }
        ));
        s.push_str(&format!(
            "  {} 会话存储：{}\n",
            ok(store_ok),
            if store_ok { "可用" } else { "不可用" }
        ));
        s.push_str(&format!(
            "  {} Provider：{:?} / {}\n",
            ok(true),
            self.provider.provider_type(),
            self.model_name
        ));
        s.push_str(&format!(
            "  {} 推理强度支持：{}\n",
            ok(reasoning),
            if reasoning {
                "是"
            } else {
                "否（/think 可能不生效）"
            }
        ));
        s.push_str(&format!(
            "  {} 工具：{} 个；MCP 配置：{}；hooks 配置：{}\n",
            ok(!self.tools.is_empty()),
            self.tools.len(),
            if self.mcp_text().contains('✓') {
                "有"
            } else {
                "无"
            },
            if self.hooks_text().contains('✓') {
                "有"
            } else {
                "无"
            },
        ));
        s.push_str(&format!(
            "  键位配置诊断：{} 条\n",
            self.keymap.diagnostics.len()
        ));
        for diagnostic in self.keymap.diagnostics.iter().take(5) {
            s.push_str(&format!("    - {diagnostic}\n"));
        }
        s.push_str("如某项异常，运行 `sinocode doctor` 获取完整诊断。");
        s
    }

    fn cmd_reload(&mut self) {
        // 生成/压缩在途时重载配置会中途换模型、换主题、换 Shell——本轮请求
        // 已经带着旧参数发出去了，中途改会让「界面显示 A、实际在跑 B」。
        // 与 /clear /new /compact 同口径：等本轮收口再重载。
        if self.is_generating || self.compact_inflight || self.compaction_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /reload。");
            return;
        }
        let root = self.executor.context().working_dir.clone();
        let keymap = keymap::Keymap::load(dirs::home_dir().as_deref(), Path::new(&root));
        let diagnostics = keymap.diagnostics.len();
        self.keymap = keymap;
        // 配置一并重载（此前 /reload 只刷键位）：改过 config.toml 后不必重启，
        // 权限模式 / 模型 / 主题 / Shell / 媒体槽位都按新文件生效。
        self.reload_config();
        self.push_notice(&format!(
            "已重新加载配置与键位（键位诊断 {diagnostics} 条）。用 /hotkeys 查看生效键位。"
        ));
    }

    fn cmd_theme(&mut self) {
        self.theme = if self.theme == theme::Theme::light() {
            theme::Theme::dark()
        } else {
            theme::Theme::light()
        };
        let name = if self.theme == theme::Theme::light() {
            "浅色"
        } else {
            "深色"
        };
        // 落盘到 config.toml 的 `[general].theme`（与 GUI 设置页同一份），
        // 否则重启后主题回到默认，用户的切换等于白做。
        // 固定写**用户级**：主题是个人偏好，写进项目级 config.toml 会随仓库
        // 提交、影响同项目的其他人和 CI。项目级若显式设了 theme，重启后仍按
        // 项目级生效——这是配置优先级本身，不是本命令的职责。
        let value = if self.theme == theme::Theme::light() {
            "light"
        } else {
            "dark"
        };
        let persisted = match crate::commands::handle_config(
            Some(crate::cli_args::ConfigAction::Set {
                key: "general.theme".to_string(),
                value: value.to_string(),
                scope: crate::cli_args::ScopeArg::User,
            }),
            true,
        ) {
            Ok(()) => true,
            Err(e) => {
                self.push_notice(&format!("主题已切换为{name}，但写入配置失败：{e}"));
                return;
            }
        };
        if persisted {
            // 项目级覆盖时明确说清，避免用户下次启动发现「主题又变回去了」。
            // 写入后再读一次合并视图：若生效值与刚写的相同，说明没有项目级覆盖。
            let effective_matches = sinocode_core::config::SinoCodeConfig::load()
                .general
                .theme
                .eq_ignore_ascii_case(value);
            if effective_matches {
                self.push_notice(&format!("主题已切换为{name}并写入用户配置（重启后保持）。"));
            } else {
                self.push_notice(&format!(
                    "主题已切换为{name}并写入用户配置。注意：项目级 .sinocode/config.toml 的 \
                     general.theme 优先级更高，重启后可能仍按项目级生效。"
                ));
            }
        }
    }

    fn cmd_history(&mut self, args: &str) {
        let limit = args.trim().parse::<usize>().unwrap_or(20).clamp(1, 100);
        if self.history.is_empty() {
            self.push_notice("暂无输入历史。");
            return;
        }
        let total = self.history.len();
        let mut s = format!("输入历史（共 {total} 条，显示最近 {limit} 条）：\n");
        for (index, entry) in self
            .history
            .iter()
            .enumerate()
            .skip(total.saturating_sub(limit))
        {
            let one_line = entry.replace('\n', " ⏎ ");
            s.push_str(&format!(
                "  {:>4}. {}\n",
                index + 1,
                truncate(&one_line, 160)
            ));
        }
        s.push_str("跨会话持久化于 ~/.sinocode/tui_history.json");
        self.push_notice(&s);
    }

    fn cmd_copy(&mut self) {
        let text = self
            .messages
            .iter()
            .rev()
            .find(|m| {
                m.role == "assistant" && !m.content.as_text().trim_start().starts_with("[系统]")
            })
            .map(|m| m.content.as_text());
        match text {
            Some(text) if !text.trim().is_empty() => match copy_to_clipboard(&text) {
                Ok(()) => self.push_notice(&format!(
                    "已复制最近一条助手回复（{} 字符）。",
                    text.chars().count()
                )),
                Err(e) => self.push_notice(&format!("复制失败：{e}")),
            },
            _ => self.push_notice("没有可复制的助手回复。"),
        }
    }

    fn cmd_changelog(&mut self) {
        let version = env!("CARGO_PKG_VERSION");
        let root = PathBuf::from(&self.executor.context().working_dir);
        let candidates = [
            root.join("CHANGELOG.md"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../CHANGELOG.md"),
        ];
        let found = candidates.iter().find(|path| path.exists());
        let mut s = format!("SinoCode TUI {version}\n");
        match found {
            Some(path) => {
                s.push_str(&format!("更新日志：{}\n", path.display()));
                if let Ok(text) = std::fs::read_to_string(path) {
                    s.push_str("最近条目：\n");
                    for line in text.lines().take(20) {
                        s.push_str(&format!("  {line}\n"));
                    }
                }
            }
            None => s.push_str("未找到 CHANGELOG.md。"),
        }
        self.push_notice(&s);
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 异步任务结果以系统通知回送；任务内不得再借 `&self`。
fn spawn_notice<F>(tx: &mpsc::UnboundedSender<AppEvent>, future: F)
where
    F: Future<Output = String> + Send + 'static,
{
    let tx = tx.clone();
    tokio::spawn(async move {
        let text = future.await;
        let _ = tx.send(AppEvent::CommandNotice(text));
    });
}

/// 触发一次压缩相关 Hook（与 GUI `fire_compact_hook` / REPL `run_compact_hook` 同口径）。
///
/// TUI 没有 `PluginRuntime`，只有装配期注入的 `hook_manager`，因此直接吃它。
/// `gate = true`（PreCompact）：`proceed=false` 返回 Err 让调用方干净终止压缩；
/// `gate = false`（PostCompact，Observer）：只记日志，不回滚已完成的压缩。
async fn run_tui_compact_hook(
    hook_manager: &std::sync::Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    event: sinocode_plugins::hooks::HookEvent,
    session_id: &str,
    gate: bool,
) -> Result<(), String> {
    let ctx = sinocode_plugins::hooks::HookContext::new(event.clone())
        .with_session_id(session_id.to_string());
    let results = {
        let hm = hook_manager.read().await;
        hm.execute_hooks(event, &ctx).await
    };
    // Gate 判定看 `proceed`（all），不看理由文本：SDK 扩展可以构造
    // `proceed=false, reason=None`，只用 denial_reason 会漏判。
    if !sinocode_plugins::hooks::results_should_proceed(&results) {
        let reason =
            sinocode_plugins::hooks::results_denial_reason(&results).unwrap_or("Hook 拒绝");
        if gate {
            return Err(reason.to_string());
        }
        tracing::warn!(
            "PostCompact hook 报告问题 (session={}): {}",
            session_id,
            reason
        );
    }
    Ok(())
}

impl App {
    /// TUI 退出时把本轮对话落盘（与 CLI/GUI 共用 `~/.sinocode/sessions/`）。
    ///
    /// 此前 TUI 只有显式 `/save` 才写会话文件，导致 TUI 里的对话在 `/resume`
    /// 中完全看不到。这里在退出前落盘一次；`messages` 为空则跳过，
    /// 避免重新产生「0 条内容」的空壳会话。
    pub(crate) async fn persist_session_on_exit(&mut self) {
        if self.messages.is_empty() {
            return;
        }
        let store = match SessionStore::default_path() {
            Ok(store) => store,
            Err(e) => {
                tracing::warn!("TUI 退出保存会话失败：无法初始化会话存储（{e}）");
                return;
            }
        };
        self.persist_session_to(&store).await;
    }

    /// 把当前对话落盘到指定 store（退出路径与测试共用）；空对话直接跳过。
    pub(crate) async fn persist_session_to(&mut self, store: &SessionStore) {
        if self.messages.is_empty() {
            return;
        }
        let id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        self.session_id = Some(id.clone());
        let title = self
            .session_title
            .clone()
            .or_else(|| default_title(&self.messages));
        let project_root = self.project_dir.to_string_lossy().into_owned();
        // v1.0.662：Err（文件损坏/IO 失败）不视为「会话不存在」，放弃落盘
        // 避免整份覆盖摧毁损坏但可修复的会话数据（与 REPL 侧护栏同口径）。
        let mut data = match store.load_existing(&id).await {
            Ok(Some(data)) => data,
            Ok(None) => make_session_data(
                &id,
                title.clone(),
                self.messages.clone(),
                &self.model_name,
                &project_root,
                None,
            ),
            Err(e) => {
                tracing::warn!("TUI 落盘：读取会话 {} 失败，放弃本轮保存: {}", id, e);
                return;
            }
        };
        data.messages = self.messages.clone();
        data.title = title;
        data.model = Some(self.model_name.clone());
        let goal_state = sinocode_core::session_store::SessionGoalState::from_runtime(
            self.goal_condition.as_ref(),
            self.goal_restore_suppressed,
        );
        if let Some(goal_state) = goal_state {
            data.goal_state = Some(goal_state);
        }
        // 退出保存同样要带压缩状态：否则重启后 `/resume` 看到的是压缩前的
        // 消息列表但 `context_snapshot` 为 None，摘要被丢掉、压缩计数归零。
        data.context_snapshot = self.context_snapshot.clone();
        data.updated_at = Utc::now();
        if data.project_root.is_none() {
            data.project_root = Some(project_root);
        }
        if let Err(e) = store.save_data(&data).await {
            tracing::warn!("TUI 退出保存会话 {id} 失败: {e}");
        }
    }
}

/// `/fork` 派生：从给定快照（消息前缀 + 标题/模型/压缩状态/父会话）落盘新会话
///
/// `/fork`（整段历史）与 `/fork` 选择器（消息之前）共用这一条路径：只改快照里
/// 的 `messages`，落盘逻辑不重复。父会话 ID 记录为分支来源，`/tree` 据此成树。
pub(crate) fn spawn_fork_at(snapshot: &super::ForkSnapshot, tx: &mpsc::UnboundedSender<AppEvent>) {
    let new_id = sinocode_core::generate_session_id(None);
    let snapshot = snapshot.clone();
    let new_id_for_task = new_id.clone();
    // 单测 / 无 runtime 场景没有主循环可推送，跳过后台落盘（输入框回填等
    // 交互语义已由调用方完成）；生产环境总有 tokio runtime。
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    spawn_notice(tx, async move {
        let store = match SessionStore::default_path() {
            Ok(store) => store,
            Err(e) => return format!("派生失败：无法初始化会话存储（{e}）"),
        };
        let mut data = make_session_data(
            &new_id_for_task,
            snapshot.title,
            snapshot.messages,
            &snapshot.model,
            &snapshot.project_root,
            snapshot.context_snapshot,
        );
        data.parent_session_id = snapshot.parent_session_id;
        data.goal_state = snapshot.goal_state;
        match store.save_data(&data).await {
            Ok(()) => format!(
                "已派生新会话 {}（保留当前会话）。用 /resume {} 打开。",
                new_id_for_task, new_id_for_task
            ),
            Err(e) => format!("派生失败：{e}"),
        }
    });
}

pub(crate) fn make_session_data(
    id: &str,
    title: Option<String>,
    messages: Vec<ChatMessage>,
    model: &str,
    project_root: &str,
    context_snapshot: Option<sinocode_core::context::ContextSnapshot>,
) -> SessionData {
    let now = Utc::now();
    SessionData {
        id: id.to_string(),
        title,
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::Completed,
        config: sinocode_core::session::SessionConfig::default(),
        messages,
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: Some(model.to_string()),
        interrupt_reason: None,
        // 压缩状态必须随会话落盘：否则 `/save`、`/export`、`/fork` 与退出保存
        // 生成的会话文件 `context_snapshot` 恒为 None，`/resume` 后摘要与压缩
        // 计数全部丢失（`persist_turn_blocking` 已带，此处补齐其余入口）。
        context_snapshot,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: Some(project_root.to_string()),
        message_feedback: Vec::new(),
    }
}

pub(crate) fn default_title(messages: &[ChatMessage]) -> Option<String> {
    messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| {
            // 注入的检索上下文不属于用户说的话，标题里不能带出来
            let text =
                sinocode_core::session_store::strip_retrieved_context_blocks(&m.content.as_text());
            let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            // 27 个汉字 / 52 个英文字母封顶，超限补 `…`（与存储层同形态）。
            sinocode_core::session_title_ai::truncate_title_with_ellipsis(&one_line)
        })
        .filter(|title| !title.is_empty())
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// 后台读盘的会话载入结果：
/// `(session_id, title, messages, project_root, context_snapshot)`
type LoadedSession = (
    String,
    Option<String>,
    Vec<ChatMessage>,
    Option<String>,
    Option<sinocode_core::context::ContextSnapshot>,
    Option<sinocode_core::session_store::SessionGoalState>,
);

/// 按会话 ID 载入历史会话（后台读盘 + 发 [`AppEvent::SessionLoaded` 的异步路径）
///
/// 供会话选择器（`/resume` 无参）回车后调用，与 `cmd_resume` 的显式 ID 路径共用
/// 同一套落盘读取与事件派发。
pub(crate) fn spawn_load_session_into(tx: &mpsc::UnboundedSender<AppEvent>, session_id: String) {
    let tx = tx.clone();
    tokio::spawn(async move {
        let result: Result<LoadedSession, String> = async {
            let store =
                SessionStore::default_path().map_err(|e| format!("无法初始化会话存储：{e}"))?;
            let data = store
                .load_with_continuations(&session_id)
                .await
                .map_err(|e| format!("恢复会话失败（{session_id}）：{e}"))?;
            let project_root = resolve_session_project_root(&data);
            let goal_state = sinocode_core::session_store::SessionGoalState::from_session(&data);
            Ok((
                session_id,
                data.title,
                data.messages,
                project_root,
                data.context_snapshot,
                goal_state,
            ))
        }
        .await;
        match result {
            Ok((session_id, title, messages, project_root, context_snapshot, goal_state)) => {
                let _ = tx.send(AppEvent::SessionLoaded {
                    session_id,
                    title,
                    messages,
                    project_root,
                    context_snapshot,
                    goal_state,
                });
            }
            Err(e) => {
                let _ = tx.send(AppEvent::CommandNotice(e));
            }
        }
    });
}

/// 会话归属的项目根目录（优先级与 core `SessionStore::resolve_project_root` 一致）
///
/// 1. 顶层 `project_root`（v1.0.438+ 的权威字段，非空即采用）
/// 2. `config.root_path`（老会话回填来源）
/// 3. `config.working_dir`（更老的会话可能只记了工作目录，作为兜底）
///
/// 权威字段存在但为空串才继续往后找；不做「路径不存在就换下一个」的猜测——
/// 路径是否可用由 `App::switch_project_root` 校验，失败时保持当前目录并提示。
pub(super) fn resolve_session_project_root(data: &SessionData) -> Option<String> {
    let pick = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    pick(&data.project_root)
        .or_else(|| pick(&data.config.root_path))
        .or_else(|| pick(&data.config.working_dir))
}

fn render_tree_node(
    out: &mut String,
    meta: &sinocode_core::session_store::SessionMetadata,
    children: &std::collections::HashMap<
        String,
        Vec<&sinocode_core::session_store::SessionMetadata>,
    >,
    depth: usize,
    visited: &mut std::collections::HashSet<String>,
) {
    if depth > 12 || !visited.insert(meta.id.clone()) {
        return;
    }
    let title = meta.title.as_deref().unwrap_or("(无标题)");
    out.push_str(&format!(
        "{}{}  {}  [{} 条]  {}\n",
        "  ".repeat(depth),
        short_id(&meta.id),
        meta.updated_at.format("%m-%d %H:%M"),
        meta.message_count,
        title
    ));
    if let Some(kids) = children.get(&meta.id) {
        let mut kids = kids.clone();
        kids.sort_by_key(|m| m.updated_at);
        for kid in kids {
            render_tree_node(out, kid, children, depth + 1, visited);
        }
    }
}

/// `/rewind` 主体：只在本会话的检查点里解析目标，文件回滚成功后
/// 用与引擎 MessagesSynced 相同的清洗口径恢复对话（system/fewshot/
/// 注入包装不进展示与持久化域），快照损坏则只回滚文件不动对话。
pub(super) async fn rewind_in_session(
    manager: &sinocode_core::checkpoint::CheckpointManager,
    target: &str,
    session_id: Option<&str>,
    tx: &mpsc::UnboundedSender<AppEvent>,
) {
    let all = manager.list_checkpoints();
    let scoped = session_scoped_checkpoints(&all, session_id);
    if target == "list" {
        let _ = tx.send(AppEvent::CommandNotice(format_checkpoints(&scoped)));
        return;
    }
    let target_id = if target.is_empty() || target == "last" {
        scoped.last().map(|meta| meta.id.clone())
    } else {
        scoped
            .iter()
            .rev()
            .find(|meta| meta.id == target || meta.id.starts_with(target))
            .map(|meta| meta.id.clone())
    };
    let Some(target_id) = target_id else {
        let message = if scoped.is_empty() {
            "本会话暂无检查点可回滚（发送消息或执行写操作后会自动创建）。".to_string()
        } else {
            format!("未找到本会话的检查点「{target}」。用 /rewind list 查看可用检查点。")
        };
        let _ = tx.send(AppEvent::CommandNotice(message));
        return;
    };
    match manager.rewind(&target_id).await {
        Ok(result) => {
            let mut notice = format!(
                "已回滚到检查点 {}：恢复 {} 个文件，删除 {} 个文件。",
                short_id(&result.checkpoint_id),
                result.restored_files.len(),
                result.deleted_files.len()
            );
            if let Ok(checkpoint) = manager.get_checkpoint(&result.checkpoint_id).await {
                match sinocode_core::session_store::messages_from_persisted_values(
                    checkpoint.conversation_snapshot.clone(),
                ) {
                    Ok(messages) => {
                        let restored = super::engine_adapter::clean_engine_history(&messages);
                        if !restored.is_empty() {
                            notice
                                .push_str(&format!("\n对话历史已恢复 {} 条消息。", restored.len()));
                            let _ = tx.send(AppEvent::ConversationRestored { messages: restored });
                        }
                    }
                    Err(e) => {
                        notice.push_str(&format!(
                            "\n检查点对话快照损坏（{e}），仅回滚文件、保留当前对话。"
                        ));
                    }
                }
            }
            let _ = tx.send(AppEvent::CommandNotice(notice));
        }
        Err(e) => {
            let _ = tx.send(AppEvent::CommandNotice(format!("回滚失败：{e}")));
        }
    }
}

/// 检查点按会话过滤（/checkpoints 与 /rewind 共用）。
///
/// 存储目录按项目 hash 共享，REPL/GUI/headless 的检查点都落在同一目录：
/// 只认 meta.session_id 等于本会话的条目；当前无会话 ID（/new 之后尚未
/// 保存）时退回 legacy（session_id=None）条目，与 core 轮次注册表的
/// 会话过滤口径一致。返回保持索引序（最旧在前），rewind last 取尾项。
pub(super) fn session_scoped_checkpoints(
    checkpoints: &[sinocode_core::checkpoint::CheckpointMeta],
    session_id: Option<&str>,
) -> Vec<sinocode_core::checkpoint::CheckpointMeta> {
    checkpoints
        .iter()
        .filter(|meta| meta.session_id.as_deref() == session_id)
        .cloned()
        .collect()
}

pub(super) fn format_checkpoints(
    checkpoints: &[sinocode_core::checkpoint::CheckpointMeta],
) -> String {
    if checkpoints.is_empty() {
        return "本会话暂无检查点（发送消息或执行写操作后会自动创建）。".to_string();
    }
    let mut s = format!("检查点（共 {} 个，最新在前）：\n", checkpoints.len());
    for checkpoint in checkpoints.iter().rev().take(20) {
        let files = if checkpoint.affected_files.is_empty() {
            String::new()
        } else {
            format!("  文件：{}", checkpoint.affected_files.join(", "))
        };
        s.push_str(&format!(
            "  {}  {}  {}\n{}",
            short_id(&checkpoint.id),
            checkpoint.created_at.format("%m-%d %H:%M"),
            checkpoint.description,
            if files.is_empty() {
                String::new()
            } else {
                format!("{files}\n")
            }
        ));
    }
    s.push_str("回滚：/rewind <ID|last>");
    s
}

fn count_mcp_servers(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let servers = value
        .get("mcpServers")
        .or_else(|| value.get("mcp_servers"))?;
    servers.as_object().map(|map| map.len())
}

fn count_hooks(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let hooks = value.get("hooks")?.as_object()?;
    Some(
        hooks
            .values()
            .map(|entry| entry.as_array().map(|array| array.len()).unwrap_or(0))
            .sum(),
    )
}

fn git_output(dir: &str, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("无法运行 git：{e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn ok(condition: bool) -> &'static str {
    if condition {
        "✓"
    } else {
        "✗"
    }
}

fn guidance_text(name: &str, args: &str) -> String {
    let args = args.trim();
    match name {
        "share" => "/share 需要分享服务；本地可先导出可读文本自行分发：\n  sinocode session export <会话ID> markdown\nTUI 内也可用 /export <文件.md> 直接落盘。".to_string(),
        "approve" | "reject" | "showplan" => format!(
            "/{name} 依赖 REPL 的计划审批通道；TUI 目前只支持 /plan 切换只读模式。\n请在 CLI/REPL 模式中使用该命令。"
        ),
        "batch" => "/batch 需要 git worktree 隔离，仅在 REPL（`sinocode --repl`）内可用：\n  1. 退出 TUI 后运行 sinocode --repl\n  2. 在提示符输入：/batch 任务1 | 任务2 | 任务3\nTUI 中可依次发送多个任务（生成期消息会进入队列，但不会并行隔离）。".to_string(),
        "plugins" => format!(
            "插件/技能管理请用 CLI（`plugin install` 从 git 装时必须显式加 --git）：\n  sinocode plugin list\n  sinocode plugin search <关键词>\n  sinocode plugin install <技能名|名称@市场>\n  sinocode plugin install <git URL> --git\n  sinocode plugin install <本地目录> --path\n  sinocode plugin update [名称]\n  sinocode plugin rollback <名称>\n{}\nTUI 的 /agents 可查看项目内自定义 Agent。",
            if args.is_empty() { String::new() } else { format!("（你输入了：{args}）") }
        ),
        "task-graph" => "/task-graph 由 REPL 与 GUI 提供，TUI 没有本地任务图渲染。\n  REPL：sinocode --repl，在提示符里 /task-graph\n  GUI：工具菜单的「任务图」面板（也可在里面输入 /task-graph）\n任务数据本身照常写进会话记录，切到上述任一端都能看到。".to_string(),
        "skills" => "TUI 没有 /skills。已安装技能来自 ~/.sinocode/skills/、项目 .sinocode/skills/ 与插件包内的 skills/。\n列出与安装：\n  sinocode plugin list\n  sinocode plugin search <关键词>\n  sinocode plugin install <技能名|名称@市场>\n  sinocode plugin install <git URL> --git\n  sinocode plugin install <本地目录> --path\nREPL（sinocode --repl）里可用 /skills 直接列出全部技能名。".to_string(),
        "preview" => "TUI 没有 /preview。看会话列表与打开会话用：\n  /sessions            列出本项目会话（ID / 标题 / 更新时间 / 消息数）\n  /resume <序号>       直接打开其中一条（会切换当前会话）\n只想预览不切换：sinocode --repl 在 REPL 里 /preview <会话ID前缀>，或在 GUI 的对话里输入同一条命令。".to_string(),
        "recap" => "TUI 没有 /recap（它要另起一次模型调用做总结）。\n  REPL：sinocode --repl，提示符里 /recap\n  GUI：对话里 /recap，结果作为系统消息回到时间线\nTUI 里的等价做法：直接发「请回顾本会话：主要话题 / 已完成 / 未完成任务 / 重要结论」。".to_string(),
        "simplify" => "TUI 没有 /simplify（REPL 用只读子代理跑核心 AgentLoop::execute_simplify）。\n  本端可用：/review <文件> 做多维度审查，结果已含可维护性维度\n  要专门的简化建议：sinocode --repl，在提示符里 /simplify <文件路径>".to_string(),
        "agent" => "TUI 没有 /agent。调用自定义 Agent 要按定义切模型与工具集，这条链只在 REPL 里跑：\n  sinocode --repl，然后 /agent <名称> [参数]\n本端可先用 /agents 查看已加载的 Agent 与定义目录（项目 .sinocode/agents、.claude/agents、~/.sinocode/agents）；一次性任务也能用 sinocode -p \"<提示词>\"。".to_string(),
        "ambient" => "TUI 没有 /ambient，TUI 里不会触发。REPL 的那条启动后台自主循环：到点的一轮把目标注入会话让模型推进一步，受轮次/时长/成本/连续错误四类上限约束，状态只活在当次进程。\n要「等条件成立再继续」：把判定条件写进消息，让模型用工具去查；要跨进程周期性巡检：用系统计划任务按点调用 sinocode -p \"<提示词>\"。".to_string(),
        "vim" => "TUI 已内置两种模式：Normal（滚动/聚焦卡片）与 Editing（输入）。\nEsc 在两种模式间切换；键位可用 ~/.sinocode/keybindings.json 覆盖，/hotkeys 查看。".to_string(),
        "statusline" => "TUI 状态栏由渲染器固定生成（模型 / 模式 / Token / 会话），当前没有自定义配置项。\n如需改动布局，请修改 crates/sinocode-cli/src/tui/render.rs 的底部状态栏。".to_string(),
        "output-style" => format!(
            "输出风格没有 `config set` 键（`sinocode config set` 只接受白名单键，未知键会直接报错）。\n两种可行方式：\n  1. 在 REPL 交互模式里用 /style {}（会同步注入系统提示词）\n  2. 手写 config.toml 的 [agent] 段：\n       output_style = \"{}\"   # default | explanatory | learning\nTUI 暂未接线该字段，改动后需重启。",
            if args.is_empty() { "default" } else { args },
            if args.is_empty() { "default" } else { args }
        ),
        "terminal-setup" => "终端建议：\n  - 使用 Windows Terminal / iTerm2 / kitty 等支持真彩色与 bracketed paste 的终端\n  - Shift+拖拽 使用终端原生选区；Ctrl+Insert 复制应用选区\n  - 若 Ctrl+End/Ctrl+Home 被终端占用，可在 keybindings.json 重绑 scroll_bottom/scroll_top".to_string(),
        "ide" => "SinoCode 当前没有 IDE 扩展，也没有 `--ide` 参数（该标志不存在，照抄会直接报错）。\n可选替代：\n  - 在终端里运行 sinocode --tui\n  - 用 GUI 桌面版（Tauri 应用，自带文件树与编辑器面板）".to_string(),
        "login" => format!(
            "配置 provider 请用 CLI（`provider add` 必须显式传 --name，密钥推荐走环境变量）：\n  sinocode provider add --name {0} --base-url <地址> --model <模型> --api-key-env <环境变量名> --set-default\n  sinocode provider test {0}\n（明文密钥改用 --key-source plaintext --api-key-stdin，需配合 --yes 确认）\n配置完成后重启 TUI 生效。",
            if args.is_empty() { "<名称>" } else { args },
        ),
        "logout" => format!(
            "移除 provider 或轮换密钥请用 CLI：\n  sinocode provider remove {} --yes\n  sinocode provider list\n",
            if args.is_empty() { "<名称>" } else { args }
        ),
        "upgrade" => "升级方式：\n  sinocode --check-update      （只检查）\n  sinocode --auto-update       （检查并自动下载安装当前平台包）\n  或手动下载：https://github.com/chydroid/sinocode/releases\n  源码重装：cargo install --path crates/sinocode-cli --force".to_string(),
        "feedback" => "反馈渠道：\n  https://gitee.com/chydroid/sinocode/issues\n请附上 /doctor 的输出与复现步骤。".to_string(),
        "report" => {
            let mut s = String::from("报告问题：\n  https://gitee.com/chydroid/sinocode/issues\n请附上 /doctor 输出、/changelog 版本与复现步骤。\n");
            if !args.is_empty() {
                s.push_str(&format!("你的描述：{args}\n"));
            }
            s
        }
        "install-github-app" => "GitHub App 安装需要网页授权流程：\n  打开仓库 Settings → Integrations → GitHub Apps；本仓库主站为 Gitee，无需该流程。".to_string(),
        "pr-comments" => format!(
            "查看 PR 评论需要 gh CLI：\n  gh pr view {} --comments\n",
            if args.is_empty() { "<PR编号>" } else { args }
        ),
        "privacy-settings" => "SinoCode 目前没有遥测/上报，也没有 config.toml 的 [privacy] 段（照抄该配置项会报未知键）。\n实际相关的本地数据：\n  - 会话记录  ~/.sinocode/sessions/       （sinocode session delete <ID> 可删）\n  - 运行日志  ~/.sinocode/logs/           （仅保留 7 天，自动清理）\n  - 输入历史  ~/.sinocode/tui_history.json（删除该文件即清空）\nAPI Key 只以环境变量名或明文写在 config.toml，不会外发。".to_string(),
        "runbook" => "TUI 没有 /runbook：它从本进程内的系统变更台账生成 Markdown，需在 REPL 里执行。\n  sinocode --repl，提示符里输入 /runbook\n  产物：~/.sinocode/sessions/<会话ID>.runbook.md（会打印绝对路径）\n台账是运行时字段，只覆盖当前进程/当前会话内刚发生的变更；重启或 GUI 重建引擎后清空。".to_string(),
        _ => format!("/{name} 需要 CLI 或外部基础设施，请在 CLI 模式使用；/help 查看 TUI 可用命令。"),
    }
}
