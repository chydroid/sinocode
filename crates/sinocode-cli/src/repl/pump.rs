// =============================================================================
// SinoCode CLI - REPL 空闲泵：到点的定时任务与 ambient 后台循环
// =============================================================================
// core 侧的 `TaskScheduler` 与 ambient 注册表都只记录状态，自身没有执行循环
// （`SchedulerRunner` 此前也没有任何消费者）。这个泵就是缺失的那一端：REPL 每次
// 回到提示符等待输入时，按 `next_wake` 给出的最早到期时刻被唤醒，把到点的任务
// 载荷当作斜杠命令真执行，并把到点的 ambient 会话推进一轮。
//
// 语义取自 pi 的 durable scheduler：单个「最早到期」定时器（不是每个任务一个
// timer）、忙时排队而非并发（一轮推理进行中不会插队）、触发即重排（长空闲后
// 只补一次，不会把欠下的周期一次性打满）。
//
// 两种执行时机：提示符边界（每轮结束、下一次 readline 发起之前，此刻终端空闲，
// 任何工作都能安全执行）与空闲唤醒（`--yes` 会话才有，见 `idle_wake_allowed`）。
// =============================================================================

use super::*;
use crate::slash::reset_conversation_for_new_session;
use sinocode_core::ambient;
use sinocode_core::scheduler::{DeliveryOutcome, SchedulerEvent, SharedTaskScheduler};

/// 回写一次投递回执（失败/忙碌/跳过都要留痕，否则任务表只显示「跑过 N 次」）。
///
/// 取锁失败（毒化）仍取回数据；任务已被删除时 `record_delivery` 返回 false，忽略。
fn record_delivery_receipt(
    scheduler: &SharedTaskScheduler,
    task_id: &str,
    outcome: DeliveryOutcome,
    detail: Option<String>,
) {
    let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
    guard.record_delivery(task_id, outcome, detail);
}

///
/// `tokio::time::Instant` 走单调钟，机器休眠期间不推进；若按「距到期还有多久」
/// 一次性睡过去，唤醒点会整体延后一个休眠时长。分段重查的代价只是每分钟 3 次的
/// 空转检查（`tick` 只遍历任务表），换来 cron 的墙钟语义。
///
/// 与 core 的 `DYNAMIC_WAKE_SEGMENT_SECS` 同步为 20s：CLI 新建的短延迟任务若
/// 碰上宿主刚睡下，最坏迟到从约 60s 降到约 20s。
const MAX_WAKE_SEGMENT_SECS: u64 = 20;

/// 由「最早到期墙钟时刻」换算出本次应当睡到的单调时刻。
///
/// 已到期 → 立即醒；远期到期 → 最多先睡一个分段，醒来后重算（不会漏掉休眠）。
fn wake_instant(
    at: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<tokio::time::Instant> {
    let at = at?;
    let lead = (at - now)
        .to_std()
        .unwrap_or(std::time::Duration::ZERO)
        .min(std::time::Duration::from_secs(MAX_WAKE_SEGMENT_SECS));
    Some(tokio::time::Instant::now() + lead)
}

/// 所有待触发工作中最早的时刻（定时任务与各 ambient 会话取最小值）。
pub(crate) fn earliest_due(session: &ReplSession) -> Option<chrono::DateTime<chrono::Utc>> {
    let mut due = session
        .scheduler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .next_due_at();
    for id in ambient::list_active_sessions() {
        if let Some(at) = ambient::next_due_at(&id) {
            due = Some(due.map_or(at, |cur| cur.min(at)));
        }
    }
    due
}

/// 泵下次应当醒来的时刻；没有任何待触发工作时返回 `None`（一直等输入即可）。
pub(crate) fn next_wake(session: &ReplSession) -> Option<tokio::time::Instant> {
    let now = chrono::Utc::now();
    wake_instant(earliest_due(session), now)
}

/// 空闲时能否靠定时器唤醒去跑后台工作。
///
/// 空闲等待期间 rustyline 仍占着控制台（`readline` 不提供取消），而一轮推理的审批
/// 提示要从 stdin 读答案：两个读者抢同一个控制台输入缓冲，结果是审批永远等不到
/// 回答、用户看到半行乱码。只有 `--yes`（自动批准）会话不存在这条 stdin 读取，
/// 才可以在用户打字期间把到点的工作真跑起来；其余会话把它排队到提示符边界执行
/// （见 `interactive.rs` 每轮开始处的 `pump_due_work`）。
pub(crate) fn idle_wake_allowed(session: &ReplSession) -> bool {
    session.auto_approve
}

/// 一条到点载荷该怎么执行。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Payload<'a> {
    /// 斜杠命令：在当前位置按命令执行
    Slash(&'a str),
    /// DSH 插件命令（`dsh plugin ...`）：端上命令，按命令执行而非发给模型
    Dsh(&'a str),
    /// 自然语言：作为一条用户消息注入会话（pi 的调度载荷同样是提示词）
    Prompt(&'a str),
    /// 会结束会话：不自动执行
    EndSession,
    /// 需要独占控制台（读 stdin / 切 raw 模式），空闲唤醒期间不能跑
    NeedsConsole,
}

/// 判定载荷的执行方式。
///
/// 结束 REPL 的命令必须挡掉：`/schedule "*/5 * * * *" /exit` 合法地登记进调度器，
/// 但若照跑，用户会在某次敲回车前发现会话自己没了。
///
/// 控制台独占命令（`/resume` 的会话选择器、`/model <未知模型>` 的确认）只在空闲
/// 唤醒时挡掉：那时 rustyline 正握着控制台，后台再读 stdin / 切 raw 模式会抢同一个
/// 输入缓冲（表现为按键乱码、确认永远等不到回答）。回到提示符边界执行就没有冲突。
///
/// TUI 的常驻 watcher 复用同一判定（同进程 crate 内 `pub(crate)`），保证「哪些
/// 载荷能自动跑」在 REPL 与 TUI 只有一份实现。
pub(crate) fn plan_payload(command: &str, idle_wake: bool) -> Payload<'_> {
    let trimmed = command.trim();
    // DSH 兼容层：`dsh plugin ...`（可带前导 `/`）是命令，不能当提示词发给模型
    if sinocode_plugins::parse_dsh_command(trimmed).is_some() {
        return Payload::Dsh(trimmed);
    }
    if !trimmed.starts_with('/') {
        return Payload::Prompt(trimmed);
    }
    let name = trimmed
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(name.as_str(), "exit" | "quit" | "q") {
        return Payload::EndSession;
    }
    if idle_wake && matches!(name.as_str(), "resume" | "model") {
        return Payload::NeedsConsole;
    }
    Payload::Slash(trimmed)
}

/// 本段唤醒的调度推进：**两个角色都** `refresh_from_storage`（owner 才能看到别的
/// 宿主刚登记的任务，非 owner 保持内存表最新），但只有触发宿主 `tick`。
///
/// 拆成纯同步函数便于直接断言「非触发宿主不推进」——`fire_due_tasks` 里的
/// `tick` 一旦被无条件调用，同一到期任务就会被多个宿主各触发一次。
fn advance_scheduler(
    scheduler: &sinocode_core::scheduler::SharedTaskScheduler,
    is_trigger_host: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<SchedulerEvent> {
    let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_from_storage();
    if is_trigger_host {
        guard.tick(now)
    } else {
        Vec::new()
    }
}

/// 只读刷新内存任务表（`/tasks` 列表等纯读路径用）。
///
/// 任务表可能刚被 TUI/GUI/模型工具在别的进程里登记或推进；不刷新的话列表会一直
/// 停在 REPL 启动时的那一份。本函数只读文件、不改调度状态。
pub(crate) fn refresh_scheduler(scheduler: &sinocode_core::scheduler::SharedTaskScheduler) {
    scheduler
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .refresh_from_storage();
}

/// 触发所有到点的定时任务。
///
/// 载荷是斜杠命令就按命令执行；自然语言则作为一条用户消息发给模型。返回触发条数
/// （含被跳过的条数——任务状态已由 `tick` 推进，不会下一轮再问一次）。
///
/// 与 `SchedulerRunner::start_dynamic_hosted` 同一套跨进程语义：REPL 与 TUI/GUI
/// 共享 `~/.sinocode/scheduled_tasks.json`，只有拿到触发宿主锁的进程推进任务表；
/// 其余进程每段唤醒只 `refresh_from_storage`（把别的宿主登记/推进的任务同步进
/// 内存表，供 `/tasks` 与模型 `list_scheduled_tasks` 读到），不 `tick`——否则同一
/// 到期任务会被多个宿主各触发一次。`trigger_host` 为 None（测试 / 未装配）时按
/// 唯一宿主处理，保持旧行为。
pub(crate) async fn fire_due_tasks(session: &mut ReplSession, idle_wake: bool) -> usize {
    let is_trigger_host = match session.trigger_host.as_mut() {
        Some(host) => host.beat_or_retry(),
        None => true,
    };
    let events = advance_scheduler(&session.scheduler, is_trigger_host, chrono::Utc::now());
    let count = events.len();
    for event in events {
        let SchedulerEvent::TaskTriggered {
            task_id,
            command,
            new_session,
            ..
        } = event
        else {
            continue;
        };
        // 先判定载荷能否执行，再决定要不要重置会话：`/exit`、需要独占控制台的
        // 载荷根本不会跑，此时先清会话等于白白丢掉用户当前上下文，还什么都没做。
        let planned = plan_payload(&command, idle_wake);
        let executable = !matches!(planned, Payload::EndSession | Payload::NeedsConsole);
        // 「到点新建会话」：在执行前重置（等价 /new），让载荷落在干净上下文里。
        // 只清本轮会话，不动磁盘上的历史会话文件。
        if new_session && executable {
            reset_conversation_for_new_session(session);
            println!("🆕 定时任务 {task_id}：已新建会话，接下来在本会话执行载荷");
        }
        match planned {
            Payload::EndSession => {
                println!(
                    "⚠ 定时任务 {task_id} 的载荷「{command}」会结束会话，不自动执行（本轮已跳过，下次到期仍会提示）"
                );
                record_delivery_receipt(
                    &session.scheduler,
                    &task_id,
                    DeliveryOutcome::Skipped,
                    Some("载荷会结束会话，已跳过".to_string()),
                );
            }
            Payload::NeedsConsole => {
                println!(
                    "⏭ 定时任务 {task_id} 的载荷「{command}」需要控制台交互，空闲唤醒时跳过（本次不执行；回到提示符后可手动运行）"
                );
                record_delivery_receipt(
                    &session.scheduler,
                    &task_id,
                    DeliveryOutcome::Skipped,
                    Some("需要控制台交互，空闲唤醒时跳过".to_string()),
                );
            }
            Payload::Slash(cmd) => {
                println!("\n⏰ 定时任务 {task_id} 触发：{cmd}");
                // 返回值 false 表示命令要求退出 REPL；泵不替用户结束会话，只提示。
                if !handle_slash_command(cmd, session).await {
                    println!("⚠ 定时任务 {task_id} 的载荷请求结束会话，已忽略；REPL 继续。");
                    record_delivery_receipt(
                        &session.scheduler,
                        &task_id,
                        DeliveryOutcome::Skipped,
                        Some("载荷请求结束会话，已忽略".to_string()),
                    );
                } else {
                    record_delivery_receipt(
                        &session.scheduler,
                        &task_id,
                        DeliveryOutcome::Delivered,
                        Some(format!("斜杠命令 {cmd}")),
                    );
                }
            }
            Payload::Dsh(cmd) => {
                println!("\n⏰ 定时任务 {task_id} 触发：{cmd}");
                // plan_payload 已判定为 dsh 命令，parse 必然命中
                if let Some(dsh_cmd) = sinocode_plugins::parse_dsh_command(cmd) {
                    match handle_dsh_command(dsh_cmd, session).await {
                        Ok(()) => record_delivery_receipt(
                            &session.scheduler,
                            &task_id,
                            DeliveryOutcome::Delivered,
                            Some("dsh 命令".to_string()),
                        ),
                        Err(e) => record_delivery_receipt(
                            &session.scheduler,
                            &task_id,
                            DeliveryOutcome::Failed,
                            Some(format!("dsh 命令失败: {e}")),
                        ),
                    }
                } else {
                    record_delivery_receipt(
                        &session.scheduler,
                        &task_id,
                        DeliveryOutcome::Failed,
                        Some("dsh 命令解析失败".to_string()),
                    );
                }
            }
            Payload::Prompt(text) => {
                println!("\n⏰ 定时任务 {task_id} 触发：{text}");
                match session.process_user_message(text).await {
                    Ok(()) => record_delivery_receipt(
                        &session.scheduler,
                        &task_id,
                        DeliveryOutcome::Delivered,
                        None,
                    ),
                    Err(e) => {
                        println!("⚠ 定时任务 {task_id} 执行失败: {e}");
                        record_delivery_receipt(
                            &session.scheduler,
                            &task_id,
                            DeliveryOutcome::Failed,
                            Some(format!("{e}")),
                        );
                    }
                }
            }
        }
    }
    count
}

/// 读取本轮的累计统计（工具调用次数 / 成本）。
///
/// 降级路径（`agent_loop` 为 None，走简化循环）拿不到计数，返回 0：
/// 成本上限对那一轮不起作用，但循环次数、总时长、连续错误三个上限仍照常生效。
fn cumulative_stats(session: &ReplSession) -> (u64, f64) {
    session
        .agent_loop
        .as_ref()
        .map(|agent| {
            let stats = agent.session_stats();
            (stats.tool_call_count, stats.total_cost_usd)
        })
        .unwrap_or((0, 0.0))
}

/// 本轮摘要：取最后一条助手回复的前 200 字
fn cycle_summary(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .rev()
        .find(|msg| msg.role == "assistant")
        .map(|msg| msg.content.as_text().chars().take(200).collect::<String>())
        .unwrap_or_else(|| "（本轮没有助手回复）".to_string())
}

/// 推进所有到点的 ambient 会话，每个跑一轮。返回实际推进的轮数。
///
/// 一轮 = 把目标作为一条消息注入当前会话（与用户自己发的消息同一条链路），
/// 结束后按 core 的安全上限记账：`record_cycle` 内部会判定连续错误、总时长、
/// 循环次数与成本上限，触限即把会话置为 Failed/Completed，泵随即不再排程。
pub(crate) async fn run_due_ambient_cycles(session: &mut ReplSession) -> usize {
    let now = chrono::Utc::now();
    let mut ran = 0;
    for id in ambient::list_active_sessions() {
        match ambient::next_due_at(&id) {
            Some(due) if due <= now => {}
            _ => continue,
        }
        let Some(view) = ambient::get_session(&id) else {
            continue;
        };
        if !ambient::mark_cycle_start(&id) {
            // 状态非 Pending/Waiting（例如上一轮仍在跑或已被暂停），本轮不抢占
            continue;
        }
        let round = view.stats.cycles_completed + 1;
        println!(
            "\n🌗 Ambient {id} 第 {}/{} 轮唤醒：{}",
            round, view.config.safety.max_cycles, view.config.objective
        );
        let prompt = format!(
            "[ambient 后台循环 第 {round} 轮] 目标：{}\n请只推进一步（需要用工具核实现状就先去核实），然后用一段话说明本轮进展与下一步。",
            view.config.objective
        );
        let before = cumulative_stats(session);
        // 本轮只看待这一轮之后新增的消息：上一轮的回复还在历史末尾，
        // 不加标记就会把旧进展当成本轮摘要记进 cycle_history
        let round_start = session.messages.len();
        let result = session.process_user_message(&prompt).await;
        let after = cumulative_stats(session);
        let tool_calls = after.0.saturating_sub(before.0);
        let cost = (after.1 - before.1).max(0.0);
        // 单轮工具预算：超支的轮次按一次错误记账，交给连续错误上限决定是否终止
        let budget = view.config.safety.effective_tool_call_budget();
        let over_budget = tool_calls > budget as u64;
        if over_budget {
            println!(
                "⚠ Ambient 本轮工具调用 {tool_calls} 次，超过单轮预算 {budget}，本轮记一次错误"
            );
        }
        let errors = u32::from(result.is_err()) + u32::from(over_budget);
        if let Err(e) = &result {
            println!("⚠ Ambient 本轮失败: {e}");
        }
        let summary = cycle_summary(
            // 压缩可能重排 `messages`（长度变短），越界时退回全量历史而不是 panic
            session
                .messages
                .get(round_start..)
                .unwrap_or(&session.messages),
        );
        ambient::record_cycle(&id, summary, tool_calls as u32, errors, cost);
        if let Some(report) = ambient::status_report(&id) {
            println!("  {report}");
        }
        ran += 1;
    }
    ran
}

/// 一次唤醒里该做的全部后台工作：先跑定时任务，再推 ambient 循环。
///
/// `idle_wake` 为 true 表示用户正在提示符前打字（只有 `--yes` 会话会走到这里），
/// 此时需要独占控制台的载荷要推迟到提示符边界执行，见 [`plan_payload`]。
pub(crate) async fn pump_due_work(session: &mut ReplSession, idle_wake: bool) {
    fire_due_tasks(session, idle_wake).await;
    run_due_ambient_cycles(session).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_plan_blocks_session_ending_slash_commands() {
        // 用户能登记，泵不能照跑——否则会话在无人操作时自己退出
        for cmd in ["/exit", "/quit", "/q", "/Q", "/quit --force"] {
            assert_eq!(
                plan_payload(cmd, false),
                Payload::EndSession,
                "{cmd} 不该被自动执行"
            );
        }
        for cmd in ["/review", "/status", "/tasks", "/loop 5m /status"] {
            assert_eq!(plan_payload(cmd, false), Payload::Slash(cmd));
        }
    }

    /// 自然语言载荷按提示词执行（与 pi 的调度载荷同义），不能被当「未知命令」丢掉；
    /// 提示词里出现 exit 也只是普通文本，不该套用结束会话的守卫
    #[test]
    fn payload_plan_treats_plain_text_as_prompt() {
        assert_eq!(
            plan_payload("检查构建是否通过", true),
            Payload::Prompt("检查构建是否通过")
        );
        assert_eq!(
            plan_payload("exit 之后总结一下", true),
            Payload::Prompt("exit 之后总结一下")
        );
    }

    /// 需要独占控制台的命令只在空闲唤醒时推迟：那时 rustyline 握着控制台，
    /// 后台再读 stdin / 切 raw 模式会抢同一个输入缓冲
    #[test]
    fn payload_plan_defers_console_commands_only_while_idle() {
        for cmd in ["/resume", "/resume last", "/model gpt-4o"] {
            assert_eq!(plan_payload(cmd, true), Payload::NeedsConsole, "{cmd}");
            assert_eq!(plan_payload(cmd, false), Payload::Slash(cmd), "{cmd}");
        }
    }

    /// DSH 兼容层：`dsh plugin ...` 载荷是端上命令，不能当提示词发给模型；
    /// 形近的普通文本仍按提示词走。
    #[test]
    fn payload_plan_routes_dsh_commands_as_commands() {
        for cmd in [
            "dsh plugin --profile web add github:alchaincyf/huashu-design",
            "dsh plugin add ds-harness-remote",
            "/dsh plugin",
            "DSH Plugin remove x",
        ] {
            assert_eq!(plan_payload(cmd, false), Payload::Dsh(cmd), "{cmd}");
            assert_eq!(plan_payload(cmd, true), Payload::Dsh(cmd), "{cmd}");
        }
        for plain in ["帮我看看 dsh plugin 是什么", "dsh 是什么", "plugin add foo"] {
            assert_eq!(
                plan_payload(plain, false),
                Payload::Prompt(plain),
                "{plain}"
            );
        }
    }

    /// 摘要只看本轮新增的消息：历史末尾上一轮的回复不能冒充本轮进展
    #[test]
    fn cycle_summary_uses_last_assistant_reply_of_the_round() {
        let msgs = [
            ChatMessage::assistant("上一轮的结论"),
            ChatMessage::user("[ambient 后台循环 第 2 轮] 目标：盯构建"),
            ChatMessage::assistant("本轮已核实构建通过"),
        ];
        assert_eq!(cycle_summary(&msgs[1..]), "本轮已核实构建通过");
        // 本轮没有助手回复（推理失败）时给占位文本，不拿旧内容顶替
        assert_eq!(
            cycle_summary(&msgs[1..2]),
            "（本轮没有助手回复）".to_string()
        );
        // 超长回复截到 200 字，避免 cycle_history 无限膨胀
        let long = ChatMessage::assistant("x".repeat(500));
        assert_eq!(cycle_summary(&[long]).chars().count(), 200);
    }

    /// 唤醒点按墙钟算，但最多先睡一个分段：机器休眠期间单调钟不走，
    /// 一次性睡到「30 分钟后」会让到期点整体后移一个休眠时长。
    #[test]
    fn wake_instant_clamps_far_future_to_one_segment_and_fires_immediately_when_overdue() {
        let now = chrono::Utc::now();
        let seg = std::time::Duration::from_secs(MAX_WAKE_SEGMENT_SECS);

        // 没有排程 → 不武装定时器，只等输入
        assert!(wake_instant(None, now).is_none());

        // 早已到期 → 立即醒（不能等到下一个分段）
        let overdue = now - chrono::Duration::seconds(600);
        let at = wake_instant(Some(overdue), now).unwrap();
        assert!(
            at <= tokio::time::Instant::now(),
            "已到期应当立即醒来，而不是排到下一个分段"
        );

        // 30 分钟后到期 → 只睡 1 个分段，醒来重算
        let far = now + chrono::Duration::seconds(1800);
        let at = wake_instant(Some(far), now).unwrap();
        let lead = at.duration_since(tokio::time::Instant::now());
        assert!(
            lead <= seg,
            "远期到期的第一段不该超过 {MAX_WAKE_SEGMENT_SECS}s，实测 {lead:?}"
        );

        // 10 秒后到期 → 按真实剩余时间睡（不必缩到分段）
        let near = now + chrono::Duration::seconds(10);
        let at = wake_instant(Some(near), now).unwrap();
        let lead = at.duration_since(tokio::time::Instant::now());
        assert!(
            lead > std::time::Duration::from_secs(5) && lead <= seg,
            "近端到期应睡到接近真实剩余时间，实测 {lead:?}"
        );
    }

    // ---- 泵的两端接线：登记的命令/目标确实被执行（缺陷 1、缺陷 2 的判据）----
    // ModelRouter / ToolExecutor / ToolRegistry / PluginRuntime 由 `use super::*` 带入

    /// 不挂任何提供商的会话：一轮推理必然立刻失败（不触网、不授权），
    /// 足够验证「到点的工作真的被跑掉并记账」，而不是只登记不执行。
    async fn offline_session(tag: &str) -> ReplSession {
        let mut dir = std::env::temp_dir();
        dir.push(format!("sinocode-pump-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let executor = Arc::new(ToolExecutor::new(
            Arc::new(ToolRegistry::default()),
            Default::default(),
        ));
        let plugin_runtime = Arc::new(RwLock::new(
            PluginRuntime::new(dir.clone(), false)
                .await
                .expect("测试用插件运行时初始化失败"),
        ));
        ReplSession::new(
            ModelRouter::new(),
            executor,
            "offline-model".to_string(),
            false,
            dir,
            5,
            plugin_runtime,
            false,
            200_000,
            AgentLoopConfig::default(),
            None,
        )
    }

    /// 回归：定时新建会话的同步重置必须清掉压缩快照槽（与异步 `reset_conversation`
    /// 同口径），否则新会话会残留上一会话的压缩状态。
    #[tokio::test]
    async fn reset_for_new_session_clears_context_snapshot() {
        let mut session = offline_session("reset-snapshot").await;
        let snapshot = sinocode_core::context::ContextSnapshot {
            compacted_summary: Some("上一会话摘要".to_string()),
            compaction_count: 1,
            ..Default::default()
        };
        *session.context_snapshot.write().await = Some(snapshot);
        session.messages.push(ChatMessage::user("旧消息"));

        crate::slash::reset_conversation_for_new_session(&mut session);

        assert!(session.messages.is_empty());
        assert!(
            session.context_snapshot.read().await.is_none(),
            "同步重置应清空压缩快照"
        );
        assert!(session.session_id.is_none());
    }

    /// 缺陷 1：`/schedule`、`/loop` 登记的任务此前没有任何执行端，永远不会跑。
    /// 泵必须把到点任务的载荷当斜杠命令真执行，并把任务重排到下一次。
    #[tokio::test]
    async fn due_scheduled_payload_is_executed_and_rescheduled() {
        let mut session = offline_session("sched").await;
        // `ReplSession::new` 装配的是 `TaskScheduler::load_user()`（真实用户任务表），
        // 测试绝不能读写它：换成本用例专属的纯内存调度器，避免污染用户数据。
        session.scheduler = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::new(),
        ));
        let id = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_interval_task("切换计划模式".to_string(), "5s", "/plan".to_string(), None)
            .unwrap();
        // 模拟「登记后一直没回到提示符，任务早已到期」
        session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks_mut()
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());

        assert!(!session.plan_mode);
        assert_eq!(
            fire_due_tasks(&mut session, false).await,
            1,
            "到点任务应触发一次"
        );
        assert!(
            session.plan_mode,
            "载荷 /plan 必须真的被执行——只计数不执行就是原缺陷"
        );

        let task = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        assert_eq!(task.run_count, 1);
        assert!(
            task.next_run
                .as_ref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_some_and(|t| t.with_timezone(&chrono::Utc) > chrono::Utc::now()),
            "触发后要重排到未来，否则下一轮立刻再打一次"
        );

        // 未到点的任务不会被顺带执行
        let before = session.plan_mode;
        assert_eq!(fire_due_tasks(&mut session, false).await, 0);
        assert_eq!(session.plan_mode, before, "未到点不应再动状态");
    }

    /// DSH 兼容层：到点的 `dsh plugin ...` 载荷必须走 handle_dsh_command，
    /// 而不是当提示词发给模型。用 Unsupported 子命令做判据（不触网）：
    /// 执行后任务照常推进记账，且会话历史里不会多出这条「用户消息」。
    #[tokio::test]
    async fn due_dsh_payload_is_executed_as_command_not_prompt() {
        let mut session = offline_session("sched-dsh").await;
        session.scheduler = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::new(),
        ));
        let payload = "dsh plugin remove foo";
        let id = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_interval_task("dsh 卸载".to_string(), "5s", payload.to_string(), None)
            .unwrap();
        session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks_mut()
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());

        assert_eq!(fire_due_tasks(&mut session, false).await, 1);
        assert!(
            !session
                .messages
                .iter()
                .any(|m| m.content.as_text().contains("dsh plugin")),
            "dsh 载荷不得作为聊天消息进入会话历史"
        );
        let task = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        assert_eq!(task.run_count, 1, "dsh 载荷按命令执行并记账");
    }

    /// 回归（2026-12-19-r2）：dsh 命令安装失败必须记 Failed 回执。
    /// 旧实现不检查 handle_dsh_command 结果，无条件记 Delivered。
    #[tokio::test]
    async fn due_dsh_payload_failure_recorded_as_failed_receipt() {
        let mut session = offline_session("sched-dsh-fail").await;
        session.scheduler = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::new(),
        ));
        // 本地不存在的路径：install_from_path 立即失败，不触网。
        let payload = "dsh plugin add file:/sinocode-no-such-plugin-path";
        let id = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_interval_task("dsh 安装失败".to_string(), "5s", payload.to_string(), None)
            .unwrap();
        session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks_mut()
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());

        assert_eq!(fire_due_tasks(&mut session, false).await, 1);
        let task = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        let last = task
            .delivery_history
            .last()
            .expect("成功触发后必须写入投递回执");
        assert_eq!(
            last.outcome,
            DeliveryOutcome::Failed,
            "dsh 安装失败必须记 Failed，实际回执: {last:?}"
        );
        let detail = last.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("dsh 命令失败"),
            "失败回执应附带失败原因，实际: {detail}"
        );
    }

    /// `new_session = true` 的任务：到点必须先清空当前会话，再执行载荷。
    ///
    /// 这是「帮我在 30 秒后新建一个会话」里唯一能被宿主保证的部分——载荷内容
    /// 由模型决定，但「换一个干净会话」必须由泵自己做到，否则就是在一段旧上下文
    /// 里继续跑，和用户说的完全不是一回事。
    #[tokio::test]
    async fn due_task_with_new_session_flag_resets_conversation_first() {
        let mut session = offline_session("sched-new").await;
        session.scheduler = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::new(),
        ));
        // 预置一段旧对话：重置后应当消失
        session
            .messages
            .push(sinocode_models::types::ChatMessage::user("上一轮的旧问题"));
        session.session_id = Some("old-session-id".to_string());

        let id = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_interval_task_ex(
                "新建会话后执行".to_string(),
                "5s",
                "/plan".to_string(),
                None,
                true,
            )
            .unwrap();
        session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks_mut()
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());

        assert_eq!(fire_due_tasks(&mut session, false).await, 1);
        assert!(
            session.session_id.is_none(),
            "到点新建会话必须清掉旧会话 ID（下次保存生成新 ID）"
        );
        assert!(
            !session
                .messages
                .iter()
                .any(|m| m.content.as_text().contains("上一轮的旧问题")),
            "到点新建会话必须先清空旧对话，否则等于在旧上下文里继续跑"
        );
        assert!(session.plan_mode, "清会话不影响载荷照常执行");
    }

    /// `new_session` + 不可执行的载荷（`/exit`）不得清空会话：什么都没跑，
    /// 却把用户当前上下文擦掉，是最没道理的一种结果。
    #[tokio::test]
    async fn due_task_new_session_skips_reset_when_payload_cannot_run() {
        let mut session = offline_session("sched-new-exit").await;
        session.scheduler = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::new(),
        ));
        session
            .messages
            .push(sinocode_models::types::ChatMessage::user("不该被清掉"));
        session.session_id = Some("keep-on-skip".to_string());

        let id = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_interval_task_ex(
                "会结束会话".to_string(),
                "5s",
                "/exit".to_string(),
                None,
                true,
            )
            .unwrap();
        session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks_mut()
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());

        // 事件仍算一次触发（任务已推进），但会话必须原样保留
        assert_eq!(fire_due_tasks(&mut session, false).await, 1);
        assert_eq!(session.session_id.as_deref(), Some("keep-on-skip"));
        assert!(session
            .messages
            .iter()
            .any(|m| m.content.as_text().contains("不该被清掉")));
    }

    /// 未带 `new_session` 的任务必须保持旧行为：不重置会话。
    #[tokio::test]
    async fn due_task_without_flag_keeps_conversation() {
        let mut session = offline_session("sched-keep").await;
        session.scheduler = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::new(),
        ));
        session
            .messages
            .push(sinocode_models::types::ChatMessage::user("保留的老问题"));
        session.session_id = Some("keep-session-id".to_string());

        let id = session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_interval_task("照旧执行".to_string(), "5s", "/plan".to_string(), None)
            .unwrap();
        session
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks_mut()
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());

        assert_eq!(fire_due_tasks(&mut session, false).await, 1);
        assert_eq!(session.session_id.as_deref(), Some("keep-session-id"));
        assert!(session
            .messages
            .iter()
            .any(|m| m.content.as_text().contains("保留的老问题")));
    }

    /// 非触发宿主只刷新、不推进：同一到期任务不能被多个宿主各触发一次。
    ///
    /// 用同一份文件构造两个调度器实例（模拟 REPL 与 TUI/GUI 两个进程）：
    /// 宿主 A 登记并推进任务表落盘，宿主 B 的内存表还是旧的；B 的
    /// `advance_scheduler(.., false, ..)` 必须把 A 落盘的任务读进来（证明
    /// `refresh_from_storage` 真的调了），但**不能** `tick`（返回空、run_count
    /// 不变）；切到触发宿主身份后才触发一次。
    #[test]
    fn non_trigger_host_refreshes_but_never_ticks() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("sinocode-pump-host-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("scheduled_tasks.json");
        let _ = std::fs::remove_file(&path);

        // 宿主 A：登记任务后先落盘（此时 next_run 在未来）
        let mut host_a = sinocode_core::scheduler::TaskScheduler::from_path(&path);
        host_a
            .add_interval_task("提醒".to_string(), "1h", "/status".to_string(), None)
            .unwrap();
        host_a.persist();

        // 宿主 B：读到「未到期」的旧表（next_run 仍是未来）
        let host_b = Arc::new(std::sync::Mutex::new(
            sinocode_core::scheduler::TaskScheduler::from_path(&path),
        ));
        {
            let guard = host_b.lock().unwrap();
            let next = guard.list_tasks()[0]
                .next_run
                .as_ref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .unwrap();
            assert!(
                next.with_timezone(&chrono::Utc) > chrono::Utc::now(),
                "前置条件：B 载入时应是未到期的旧表"
            );
        }

        // 宿主 A 把 next_run 拨到过去并落盘（模拟「早已到期」，B 尚未察觉）
        for task in host_a.list_tasks_mut() {
            task.next_run = Some((chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());
        }
        host_a.persist();

        // 非触发宿主：刷新到「已到期」但绝不 tick
        let events = advance_scheduler(&host_b, false, chrono::Utc::now());
        assert!(events.is_empty(), "非触发宿主不得 tick");
        {
            let guard = host_b.lock().unwrap();
            assert_eq!(
                guard.list_tasks()[0].run_count,
                0,
                "非触发宿主不得推进任务状态"
            );
            let next = guard.list_tasks()[0]
                .next_run
                .as_ref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .unwrap();
            assert!(
                next.with_timezone(&chrono::Utc) <= chrono::Utc::now(),
                "refresh_from_storage 必须把 A 落盘的到期状态读进来"
            );
        }

        // 切为触发宿主：同一份到期任务这时才触发一次
        let events = advance_scheduler(&host_b, true, chrono::Utc::now());
        assert_eq!(events.len(), 1, "触发宿主应推进一次");
        assert_eq!(host_b.lock().unwrap().list_tasks()[0].run_count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 缺陷 2：`start_ambient` 此前只往注册表塞一条记录，循环从不推进。
    /// 泵要按目标跑一轮、记账，并在触到上限后不再排程。
    #[tokio::test]
    async fn ambient_rounds_are_run_and_stopped_by_the_ceiling() {
        let mut session = offline_session("ambient").await;
        let id = "pump_test_ambient".to_string();
        ambient::remove_session(&id);
        assert!(ambient::start_ambient(AmbientConfig {
            session_id: id.clone(),
            objective: "盯住构建结果".to_string(),
            // 间隔 0 秒：每轮结束即下一轮到点，测试不必真等
            schedule: AmbientSchedule::Fixed { interval_secs: 0 },
            safety: AmbientSafetyLimits {
                max_tool_calls_per_cycle: 5,
                max_cycles: 2,
                max_total_duration_secs: 3600,
                max_cost_usd: None,
                // 无提供商的轮次必然报错，别让它抢先终止
                max_consecutive_errors: 9,
            },
            // 早已到期
            started_at: chrono::Utc::now() - chrono::Duration::seconds(600),
            tags: vec!["test".to_string()],
        }));
        assert!(ambient::next_due_at(&id).unwrap() <= chrono::Utc::now());

        assert_eq!(run_due_ambient_cycles(&mut session).await, 1);
        assert_eq!(run_due_ambient_cycles(&mut session).await, 1);
        let view = ambient::get_session(&id).unwrap();
        assert_eq!(view.stats.cycles_completed, 2, "两轮都要真跑过并记账");
        assert_eq!(view.status, ambient::AmbientStatus::Completed);
        assert!(
            !view.cycle_history.is_empty(),
            "每轮摘要要留下，否则事后无从查证后台做了什么"
        );

        // 触顶后：不再排程，也不再被推进
        assert!(ambient::next_due_at(&id).is_none(), "已终态不应再排下一次");
        assert_eq!(run_due_ambient_cycles(&mut session).await, 0);
        assert_eq!(ambient::get_session(&id).unwrap().stats.cycles_completed, 2);
        ambient::remove_session(&id);
    }

    /// B1 回归（v1.0.709）：`/compact` 未配置 provider 降级本地裁剪后，
    /// 引擎历史必须与宿主 `session.messages` 同步。旧实现只裁宿主侧，
    /// 下一轮 `run_turn` 成功后宿主会把引擎旧历史整体拷回，本地裁剪
    /// （含「[上下文摘要] 已压缩 N 条」标记）被静默抹掉。
    #[tokio::test]
    async fn compact_fallback_syncs_agent_loop_history() {
        use sinocode_models::error::ModelResult;
        use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
        use sinocode_models::types::{ChatRequest, ChatResponse};

        /// 永不成功的假 provider：只用于挂进 AgentLoop，`/compact` 的
        /// 无-provider 分支根本不会调它（调用到即测试失守）。
        struct CompactMockProvider(ProviderConfig);
        #[async_trait::async_trait]
        impl ModelProvider for CompactMockProvider {
            async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
                Err(sinocode_models::error::ModelError::ApiError(
                    "mock: 不应被调用".into(),
                ))
            }
            fn provider_type(&self) -> ProviderType {
                ProviderType::OpenAI
            }
            fn config(&self) -> &ProviderConfig {
                &self.0
            }
        }

        let mut session = offline_session("compact-sync").await;
        // offline 会话没配 provider，ReplSession::new 建不出引擎；手动挂上，
        // 模拟「引擎已装配但本会话压缩路径查不到可用 provider」。
        let executor = session.executor.clone();
        session.agent_loop = Some(AgentLoop::new(
            AgentLoopConfig::default(),
            Arc::new(CompactMockProvider(ProviderConfig::openai("mock-key"))),
            executor,
        ));
        for i in 0..10 {
            session
                .messages
                .push(sinocode_models::types::ChatMessage::user(format!(
                    "问题 {i}"
                )));
        }

        // 空 router → /compact 走「未配置模型提供商」本地裁剪分支
        crate::slash::handle_slash_command("/compact", &mut session).await;

        assert!(
            session
                .messages
                .iter()
                .any(|m| m.content.as_text().contains("[上下文摘要] 已压缩")),
            "本地裁剪必须留下「[上下文摘要]」标记: {:?}",
            session.messages
        );
        assert!(
            session.messages.len() < 10,
            "裁剪后宿主历史必须缩短，实际 {} 条",
            session.messages.len()
        );
        let engine = session.agent_loop.as_ref().expect("引擎句柄仍在");
        // ChatMessage 未实现 PartialEq，逐条比 role + 正文文本
        let engine_msgs = engine.messages();
        assert_eq!(
            engine_msgs.len(),
            session.messages.len(),
            "引擎与宿主历史条数必须一致"
        );
        assert!(
            engine_msgs
                .iter()
                .zip(session.messages.iter())
                .all(|(e, h)| e.role == h.role && e.content.as_text() == h.content.as_text()),
            "本地裁剪后引擎历史必须与宿主侧逐条一致（旧实现不同步，下一轮会被压缩前的旧历史整体覆盖）"
        );
    }
}
