// =============================================================================
// SinoCode Core - Agent Loop: 目标门禁与后台任务
// =============================================================================

use super::*;
use sinocode_models::structured_output::{
    StructuredOutputConfig, StructuredOutputParser, StructuredOutputSupport,
};

/// 收尾仲裁的最大次数（每个用户轮次，与 Goal Gate 共用 react 计数器）
///
/// 每次仲裁都要多打一次 judge 模型调用。沿用 `MAX_GOAL_REACT = 12` 会让
/// "judge 持续不同意、模型持续输出长推演"退化成十几次额外调用，故单独收紧
/// 到 2 次：模型只要补出规范总结就不会再被问，之后按启发式原样放行。
pub(super) const MAX_STOP_ARBITRATIONS: u32 = 2;

/// 按变更类型生成只读回读命令。
///
/// Goal Gate 的确定性门禁与 `/runbook` 共用这一份映射，避免两处各写一套后
/// 出现「门禁让跑 A、runbook 写 B」。认不出的类型退化为一句读取说明。
pub(super) fn system_mutation_readback(kind: &str, target: &str) -> String {
    match kind {
        "registry" => {
            let (path, value) = target.rsplit_once('\\').unwrap_or(("HKLM:\\...", target));
            format!("(Get-ItemProperty '{}').{}", path, value)
        }
        "bcd" => format!(
            "bcdedit /enum \"{{current}}\" | Select-String \"{}\"",
            target
        ),
        "credential" => format!("cmdkey /list | Select-String \"{}\"", target),
        "scheduled_task" => format!("schtasks /Query /TN \"{}\"", target),
        "service" => format!("sc qc \"{}\"", target),
        "firewall" => "netsh advfirewall firewall show rule name=all".to_string(),
        _ => format!("读取并确认 {}", target),
    }
}

/// 后台看护的输出进展判定。
///
/// `baseline` 为 `None` 表示尚未观测到输出：首次检查必须用**真实** stdout/stderr
/// 缓冲长度建立基线。旧实现用启动回执文本长度（`exec_result.content.len()`，
/// 中文回执 UTF-8 常达数百字节）当基线，而真实输出从 0 缓慢增长，导致
/// `current_len > last_output_len` 长期不成立——正常心跳的监控脚本被误判卡死并 kill。
///
/// 返回 `true` 表示本轮有进展（调用方应重置静默计数），`false` 表示无增长。
pub(super) fn judge_output_progress(baseline: &mut Option<usize>, current_len: usize) -> bool {
    match *baseline {
        None => {
            *baseline = Some(current_len);
            true
        }
        Some(prev) if current_len > prev => {
            *baseline = Some(current_len);
            true
        }
        Some(_) => false,
    }
}

/// 后台看护轮询间隔（秒）。与用户约定的 60s 对齐。
pub(super) const BACKGROUND_WATCH_POLL_INTERVAL_SECS: u64 = 60;

/// 后台看护连续无输出多少次判定卡死：60 × 60s = 60 分钟。
///
/// 由 10 次（约 10 分钟）放宽到 60 次（60 分钟）。发版/构建类命令常把输出
/// 重定向到日志文件（`> x.log 2>&1`），此时 executor 捕获的 stdout/stderr 恒为 0，
/// 看护无法据此判断进展；10 分钟不足以覆盖一次完整发版，也不足以覆盖旧机器上
/// 单线程编译，健康进程会被误判卡死并 kill。
pub(super) const BACKGROUND_WATCH_MAX_SILENT_CHECKS: u32 = 60;

/// 连续静默检查是否达到终止阈值。
///
/// 生产调用点：`watch_background_process`。抽成函数便于单测锁定「60 分钟」
/// 口径，避免只改注释不改判定、或测试与生产各写一套比较。
pub(super) fn background_watchdog_silent_limit_reached(silent_checks: u32) -> bool {
    silent_checks >= BACKGROUND_WATCH_MAX_SILENT_CHECKS
}

/// 单条验收命令的判定结果。
///
/// 刻意区分「失败」与「无法确认」：前者是命令真的跑了并返回非 0，模型可以
/// 修；后者是命令根本没拿到退出码（审批被拒、超时转后台、执行器报错），
/// 模型重跑同一个调用只会反复撞墙，且不应污染 `last_verification_failed`
/// 这条「最近一次构建/测试以非 0 退出码结束」的白名单口径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AcceptanceCommandOutcome {
    /// 退出码 0
    Passed,
    /// 命令执行完毕但退出码非 0
    Failed(String),
    /// 没拿到退出码，无法判定通过与否
    Unverified(String),
}

/// 把 `run_command` 的返回值归类成验收结论（纯函数，便于确定性单测）。
///
/// `run_command` 的契约（`attach_command_contract`）是：命令即使非 0 退出也返回
/// `success: true`，退出码只放在 `details.exit_code`；被转入后台时
/// `exit_code: null` + `background: true` + `background_id: Some(_)`。
/// 因此**只能**以 `exit_code` 为权威，`success` 不能当作验收通过。
pub(super) fn classify_acceptance_command(
    command: &str,
    result: &sinocode_tools::error::ToolResult<ToolExecutionResult>,
) -> AcceptanceCommandOutcome {
    let result = match result {
        Ok(result) => result,
        // 审批被拒：当前上下文没有审批通道（脚本/子代理/后台），重试必然再撞。
        Err(ToolError::RequiresApproval(msg) | ToolError::PermissionDenied(msg)) => {
            return AcceptanceCommandOutcome::Unverified(format!(
                "命令 `{command}`：未执行（需要审批，当前上下文无法确认：{msg}）"
            ));
        }
        // 超时/执行器错误：命令没有给出退出码，验收无法确认。
        Err(e) => {
            return AcceptanceCommandOutcome::Unverified(format!(
                "命令 `{command}`：无法确认（{e}）"
            ));
        }
    };

    let details = result.details.as_ref();
    let backgrounded = details
        .and_then(|d| d.get("background"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || result.background_id.is_some();

    match details
        .and_then(|d| d.get("exit_code"))
        .and_then(|v| v.as_i64())
    {
        Some(0) if !backgrounded => AcceptanceCommandOutcome::Passed,
        Some(code) if !backgrounded => {
            AcceptanceCommandOutcome::Failed(format!("命令 `{command}`：退出码 {code}"))
        }
        // 超时/空闲超时被自动转后台：进程仍在跑，此刻没有退出码，不能算通过。
        _ if backgrounded => AcceptanceCommandOutcome::Unverified(format!(
            "命令 `{command}`：无法确认（超过前台时限被转入后台，尚未产生退出码；\
             请缩短该命令或拆分后再验收）"
        )),
        _ => AcceptanceCommandOutcome::Unverified(format!(
            "命令 `{command}`：无法确认（{}）",
            result.error.as_deref().unwrap_or("未返回退出码")
        )),
    }
}

/// 从命令字符串里保守地提取「显式输出重定向」的目标路径。
///
/// `pwsh publish.ps1 > .sinocode/publish.log 2>&1` 这类命令的 stdout/stderr 被
/// shell 直接写进文件，executor 捕获缓冲恒为 0。若只看缓冲长度，健康长任务会被
/// 误判卡死。识别规则刻意保守：认不出就返回 `None`，退回原有判定，不制造假阴性。
///
/// - `>` / `>>` 后面紧跟 `&` 的是 fd 复制（`2>&1`），不是文件目标；
/// - 引号包裹的路径去掉引号，支持含空格的路径；
/// - 引号内的 `>` 不当重定向（如 `echo "a > b"`）；
/// - 目标取到下一个空白或 shell 控制符为止。
pub(super) fn redirected_output_path(command: &str) -> Option<String> {
    let bytes = command.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'>' => {
                // `>>` 追加模式：吃掉第二个 `>`
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    i += 1;
                }
                i += 1;
                // `>&` 是 fd 复制（如 2>&1），没有文件目标
                if i < bytes.len() && bytes[i] == b'&' {
                    continue;
                }
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let quote = bytes[i];
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    return (i < bytes.len() && i > start).then(|| command[start..i].to_string());
                }
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'|' | b'&' | b';' | b'<' | b'>')
                {
                    i += 1;
                }
                return (i > start).then(|| command[start..i].to_string());
            }
            // 跳过引号内的内容，避免把 `echo "a > b"` 误判为重定向
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    None
}

impl AgentLoop {
    /// 系统变更回读门禁。
    ///
    /// 不依赖 `goal_judge_before_stop` 配置：这是确定性正确性检查，不是 LLM 判断。
    fn unverified_system_mutation_hint(&self) -> Option<String> {
        let m = self.system_mutations.iter().find(|m| !m.verified)?;
        let readback = system_mutation_readback(&m.kind, &m.target);
        let expect = m
            .expect
            .as_ref()
            .map(|e| format!("并确认输出包含 `{}`", e))
            .unwrap_or_else(|| "并确认实际状态符合预期".to_string());
        let reboot = if m.needs_reboot {
            "；该项需要重启后重新验证"
        } else {
            ""
        };
        // E4：持久性审计（只对注册表/BCD 这类会被策略或固件覆盖的变更）。
        let audit = if matches!(m.kind.as_str(), "registry" | "bcd") {
            "\n持久性审计：确认无组策略覆盖（HKLM\\SOFTWARE\\Policies\\...）、\
             无 UEFI 锁定（SecConfig.efi）、无待生效更新回滚。"
        } else {
            ""
        };
        Some(format!(
            "系统变更台账 #{}：你执行了 `{}` 修改了 {}，但尚未回读验证{}\n\
             请先执行 `{}` {}，再输出最终总结。{}",
            m.seq, m.command, m.target, reboot, readback, expect, audit
        ))
    }

    /// Task Gate 检查（对标 MiMo-Code 的 task/gate.ts）
    ///
    /// 在 Goal Gate 之前执行，检查 task_tree 中是否有未完成任务。
    /// 如果有未完成任务且未达反应上限，注入 nudge 提示让模型继续收尾。
    ///
    /// 设计理念：
    /// - Task Gate 基于 task_tree 状态（无判官模型），"便宜"且快速
    /// - 先清理任务板，避免未完成任务污染 Goal Gate 的判定
    /// - 保守上限（3 次），因为无法区分"模型仍在工作"和"模型在拖延"
    ///
    /// 返回 true 表示需要继续循环（已注入 nudge），false 表示允许停止。
    pub(super) async fn task_gate_check(&mut self) -> bool {
        // 1. 反应次数超限 → 允许停止（自愈已静默，此处诚实提示一次：仍有任务未完成）
        if self.state.task_gate_react_count >= MAX_TASK_GATE_REACT {
            warn!(
                "Task Gate 反应次数已达上限 ({}/{})，允许停止",
                self.state.task_gate_react_count, MAX_TASK_GATE_REACT
            );
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(format!(
                    "[Task Gate] 已停止：仍有未完成任务，但已重试 {} 次仍未收尾，已放行停止。请检查任务列表。",
                    MAX_TASK_GATE_REACT
                )))
                .await;
            return false;
        }

        // 2. 单轮对话或首轮迭代 → 不检查
        if self.config.max_iterations <= 1 || self.state.iteration == 0 {
            return false;
        }

        // 2.5 后台阻塞任务（并行子代理批次）在飞 → 放行停止。
        // 与 Goal Gate 的批次豁免同一口径：收尾正是批次协议要求的行为
        // （"请立即结束本轮回复"），Responding 分支会阻塞等待批次完成并
        // 带着「后台任务已有结果返回」重入主循环，届时任务自然收尾。
        // 此前此处会先注入 3 次 nudge 拉回循环，与批次协议互相矛盾。
        if self.has_blocking_async_tools() {
            return false;
        }

        // 3. 检查 task_tree 是否有未完成任务
        let total = self.task_tree.total_count();
        let completed = self.task_tree.completed_count();
        if total <= completed {
            // 没有未完成任务，允许停止
            return false;
        }

        // 4. 有未完成任务，注入 nudge 提示
        self.state.task_gate_react_count += 1;
        let incomplete_count = total - completed;
        let nudge = format!(
            "\n\
             【Task Gate】仍有 {} 个未完成任务（已完成 {}/{}）。\n\
             <system-reminder>\n\
             你即将结束，但仍有 {} 个任务未完成。请先收尾：\n\
             - 用 task_done <id> <summary> 标记已完成的任务\n\
             - 用 task_abandon <id> <reason> 放弃不需要的任务\n\
             然后继续或回复；确实无法完成的，请说明原因。\n\
             </system-reminder>",
            incomplete_count, completed, total, incomplete_count,
        );

        // 自愈行为：检测到未完成任务 → 注入 nudge 拉回循环。
        // 不向用户弹黄字（此前每次都弹"第 X/3 次"，属自愈噪音），仅记日志。
        warn!(
            "Task Gate 注入 nudge（第 {}/{} 次反应，自愈合不打扰用户），未完成任务: {}/{}",
            self.state.task_gate_react_count, MAX_TASK_GATE_REACT, incomplete_count, total
        );

        // user_injected：Task Gate nudge 是引擎注入，前端展示层按标记过滤
        self.messages.push(ChatMessage::user_injected(&nudge));
        true
    }

    /// 上次 Goal Gate 拦截后模型是否没有产生任何新**有效工作**调用。
    ///
    /// v1.0.478 的「同一轮最多拦截一次」是为了防止模型反复复读同一份总结；
    /// 但一次性闩锁在整个用户轮次内有效，长任务（500 轮上限）中早被耗尽后，
    /// 后续即使 todo 仍 pending/in_progress，总结也会被直接放行。2026-10-23
    /// 12:42 实证：发布任务未完成（todo 仍 in_progress/pending）却放行最终总结。
    ///
    /// 现改为按「是否推进」判断：拦截后模型又调用了**有效工作**工具
    /// （work_tool_call_count 增长），说明它在继续工作而非复读，允许再次拦截；
    /// 无新有效工作才抑制拦截，避免复读。v1.0.579 口径修正：记账/轮询类调用
    /// （todo_write / read_tool_result 等，见 [`is_bookkeeping_tool`]）不算新
    /// 工作——续写提示教模型「先调 todo_write 同步」，模型照做后全量
    /// tool_call_count 增长会重开闩锁，拦截与应答互相喂养形成死循环
    /// （2026-11-16 21:02 会话实证：13 次拦截、58 轮空转）。
    pub(super) fn gate_block_repeat_without_progress(&self) -> bool {
        self.strong_summary_gate_blocks > 0
            && self.state.work_tool_call_count <= self.strong_summary_gate_tool_count
    }

    pub(super) fn record_summary_gate_block(&mut self) {
        self.strong_summary_gate_blocks += 1;
        self.strong_summary_gate_tool_count = self.state.work_tool_call_count;
        self.state.goal_gate_react_count += 1;
    }

    /// 验收门禁专属闩锁：仅当验收自身此前拦截过、且此后无新有效工作才放行。
    ///
    /// 刻意不复用 [`Self::gate_block_repeat_without_progress`]（读
    /// `strong_summary_gate_blocks`）：后者被 todo 未清零、中间进度等启发式规则
    /// 共用，验收首次失败会被它们提前 arm 的闩锁误判为「无新工作的复读」而静默
    /// 放行，确定性验收形同虚设（12-09 bug）。
    pub(super) fn acceptance_block_repeat_without_progress(&self) -> bool {
        self.acceptance_gate_blocks > 0
            && self.state.work_tool_call_count <= self.acceptance_gate_tool_count
    }

    fn record_acceptance_gate_block(&mut self) {
        self.acceptance_gate_blocks += 1;
        self.acceptance_gate_tool_count = self.state.work_tool_call_count;
        // 沿用全局反应上限，避免验收永远过不了时无限循环。
        self.state.goal_gate_react_count += 1;
    }

    /// 会话中是否出现过**真实**工具结果。
    ///
    /// 推理期间 `self.messages` 是「真实历史 + prompt 装配段」的混合体：
    /// few-shot 示例里自带 4 条 `role == "tool"` 的假结果，统一带
    /// `name == "fewshot"`（见 `context/prompt.rs::build_few_shot_messages`）。
    /// 若把它们算作「干过活」，首轮豁免会被反向击穿——2026-11-25 14:49
    /// 会话：用户只说「你好」，旧判据（扫 `role == "tool"`）因 few-shot 恒为
    /// true，规则 6 把 24 字符的礼貌反问判成未完成，注入 7 次续写提示，消耗
    /// 118,288 输入 / 1,486 输出。
    ///
    /// 注意：`self.state.tool_call_count` 是**会话累计**计数，不是每轮计数；
    /// 需要判断「本轮是否动过手」时用 `self.turn_had_tool_call`。
    pub(super) fn has_real_tool_work(&self) -> bool {
        self.messages
            .iter()
            .any(|m| m.role == "tool" && m.name.as_deref() != Some("fewshot"))
    }

    /// 当前用户请求是否只是纯寒暄/纯问答，不需要执行型门禁。
    ///
    /// 只用于「首轮豁免」：动作请求（创建/修改/修复/运行…）必须继续走规则 7，
    /// 否则「首轮无工具工作就放行」会让模型对真实任务只回一句「已完成」也通过。
    fn is_pure_social_or_qa(goal: &str) -> bool {
        let trimmed = goal.trim();
        if trimmed.is_empty() {
            return false;
        }
        if super::memory_accessors::is_greeting_only(trimmed) {
            return true;
        }
        // 纯问句且不含动作关键词：如「什么是幂等性？」。带动作词的问句
        // （「这个测试为什么失败？」）仍应让门禁推动模型去查。
        (trimmed.ends_with('?') || trimmed.ends_with('？')) && !Self::request_needs_tools(trimmed)
    }

    /// Goal Gate 检查（启发式 + LLM Judge 二级评估）
    ///
    /// 对标 MiMo-Code 的 goalGate() 机制（packages/opencode/src/session/goal.ts）。
    ///
    /// 先用轻量级启发式规则判定：
    /// - 强完成信号 / 放弃信号 / 反应次数超限 → 直接返回（明确判定）
    /// - 启发式无法明确判定（返回 NeedsMoreWork）时，若配置了 `goal_judge_model`，
    ///   则调用 `GoalEvaluator` 做独立 LLM judge 评估：
    ///     - judge 返回 `all_satisfied=true` → 允许停止（Completed）
    ///     - judge 返回 `all_satisfied=false` → 注入 judge 的 `summary` 作为续写提示
    /// - v1.0.525 收尾仲裁：启发式要放行（Completed）、但收尾较长且不是规范总结时，
    ///   同样问一次 judge（开关 `goal_judge_before_stop`，默认开启；每轮最多
    ///   `MAX_STOP_ARBITRATIONS` 次，模型补出规范总结后不再追问）。
    ///
    ///   LLM 调用失败或响应解析失败时降级：NeedMoreWork 路径保持原提示，
    ///   收尾仲裁路径保持放行，保证不会因 judge 故障而阻塞或拖住 Agent Loop。
    ///
    /// 暂停/受阻相位：仅豁免 LLM 仲裁/judge 与未验证系统变更的续写提示，
    /// 宿主声明的确定性验收（`run_acceptance`）仍必须执行；验收通过后直接
    /// Completed，不再走 `judge_before_stop`。Active 相位语义完全不变。
    pub(super) async fn goal_gate_check(&mut self, content: &str) -> GoalGateVerdict {
        // 确定性门禁：有未回读的系统变更时先补验证，不进入 LLM judge。
        // 达到反应上限后放行，避免回读命令不可用时无限循环。
        // 注意：暂停/受阻相位**不豁免**此确定性门禁，只豁免 LLM 仲裁与 judge。
        if self.state.goal_gate_react_count < MAX_GOAL_REACT {
            if let Some(hint) = self.unverified_system_mutation_hint() {
                self.state.goal_gate_react_count += 1;
                return GoalGateVerdict::NeedsMoreWork(hint);
            }
        }
        let verdict = self.goal_gate_heuristic_check(content).await;
        let is_paused_or_blocked = self
            .goal_condition()
            .is_some_and(crate::goal_evaluator::GoalCondition::is_paused_or_blocked);
        match verdict {
            // 启发式拿不准：显式配置了 judge 模型时才评审（保持原语义）
            GoalGateVerdict::NeedsMoreWork(ref hint) if self.config.goal_judge_model.is_some() => {
                if is_paused_or_blocked {
                    info!("Goal Gate：目标处于暂停/受阻相位，跳过 judge 放行收尾");
                    return GoalGateVerdict::Completed;
                }
                self.goal_gate_judge(content, hint).await
            }
            // 启发式要放行：先跑宿主声明的确定性验收，再决定是否交给 judge。
            //
            // 验收必须排在 `should_judge_stop` 之前——它是确定性判据，不能被
            // LLM 的「我认为完成了」绕过；同时只在模型真要被放行时才付命令
            // 执行成本（Impossible / NeedsMoreWork 的原 hint 保持不动）。
            GoalGateVerdict::Completed => {
                if let Some(hint) = self.run_acceptance().await {
                    // 用验收专属闩锁（12-09 bug）：模型修完再收尾是期望行为；
                    // 若验收永远过不了（例如环境缺依赖）且模型没有新工作，
                    // 放行停止，避免把模型锁死成死循环。不能读共享的
                    // `strong_summary_gate_blocks`——它会被本轮先前的 todo 未完成
                    // 等启发式拦截提前 arm，使验收首次失败被误判为复读而放行。
                    if self.acceptance_block_repeat_without_progress() {
                        warn!(
                            "Goal Gate 验收拦截后无新工具工作，强制放行以避免重复总结: {}",
                            hint
                        );
                        return GoalGateVerdict::Completed;
                    }
                    self.record_acceptance_gate_block();
                    warn!(
                        "Goal Gate 验收未通过（第 {}/{} 次反应），注入补救提示",
                        self.state.goal_gate_react_count, MAX_GOAL_REACT
                    );
                    return GoalGateVerdict::NeedsMoreWork(hint);
                }
                // 相位语义（DSH 对标批2）：目标处于暂停/受阻时不再强制续写——
                // 用户/模型显式声明的暂停或受阻，继续注入「请继续工作」违背意图，
                // 且会与模型的受阻声明互相打架形成空转。
                // 必须放在确定性验收之后：暂停/受阻只豁免 LLM 仲裁/judge，
                // 不得绕过未回读系统变更提示、run_acceptance 及其闩锁逻辑；
                // 验收通过后才直接 Completed，不走 judge_before_stop。
                // Active 相位语义完全不变。
                if is_paused_or_blocked {
                    info!("Goal Gate：目标处于暂停/受阻相位，放行收尾");
                    return GoalGateVerdict::Completed;
                }
                // 启发式要放行、验收也通过，但收尾不像规范总结：交给 judge
                // 复核，避免"默认放行"把半截推演当最终答复（2026-10-29 21:11 事故）。
                if self.should_judge_stop(content) {
                    self.goal_gate_judge_before_stop(content).await
                } else {
                    GoalGateVerdict::Completed
                }
            }
            _ => verdict,
        }
    }

    /// 执行宿主声明的验收判据（P1：Goal Gate 确定性层扩展）。
    ///
    /// 返回 `Some(hint)` 表示验收失败（调用方负责记账/闩锁），`None` 表示通过
    /// 或未声明验收。两条判据都直接读事实：
    /// - 文件：相对 `project_root` 解析，`exists` / `content_contains` 不符即失败；
    /// - 命令：直接用执行器跑 `run_command`，退出码 0 才算通过。
    ///
    /// **不复用 `record_verification_outcome`**：后者只认
    /// `is_verification_command` 白名单（cargo/npm test 等）。验收命令由宿主
    /// 显式声明，可能是 `node scripts/check.js` 这类不在白名单里的命令，走
    /// 白名单会被静默忽略，验收就形同虚设。
    ///
    /// 验收调用不进入消息历史 / `tool_sequence`：`ToolExecutor::execute` 本身
    /// 不发工具事件、不写消息，与模型调用工具的路径相互独立。
    async fn run_acceptance(&mut self) -> Option<String> {
        let spec = self.acceptance_spec.clone()?;
        if spec.is_empty() {
            return None;
        }

        let mut failures: Vec<String> = Vec::new();

        // ── 文件断言 ──
        for file in &spec.files {
            let candidate = std::path::Path::new(&file.path);
            let full = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                self.project_root.join(candidate)
            };

            if let Some(want_exists) = file.exists {
                let actual_exists = tokio::fs::metadata(&full).await.is_ok();
                if want_exists != actual_exists {
                    failures.push(format!(
                        "文件 `{}`：期望{}，实际{}",
                        file.path,
                        if want_exists { "存在" } else { "不存在" },
                        if actual_exists { "存在" } else { "不存在" },
                    ));
                }
            }

            if let Some(needle) = &file.content_contains {
                match tokio::fs::read_to_string(&full).await {
                    Ok(content) if content.contains(needle) => {}
                    Ok(_) => failures.push(format!(
                        "文件 `{}`：内容未包含期望片段 `{}`",
                        file.path, needle
                    )),
                    Err(e) => {
                        failures.push(format!("文件 `{}`：无法读取以校验内容（{e}）", file.path))
                    }
                }
            }
        }

        // ── 命令断言 ──
        // 先 clone Arc，避免 `&mut self` 与执行 future 的借用冲突。
        let executor = self.executor.clone();
        let mut command_failed = false;
        let mut unverified: Vec<String> = Vec::new();
        for command in &spec.commands {
            let args = serde_json::json!({ "command": command });
            match classify_acceptance_command(
                command,
                &executor.execute("run_command", &args).await,
            ) {
                AcceptanceCommandOutcome::Passed => {}
                AcceptanceCommandOutcome::Failed(msg) => {
                    command_failed = true;
                    failures.push(msg);
                }
                // 没拿到退出码（审批被拒 / 转后台 / 执行器报错）≠ 命令失败：
                // 单独收集，不置 `last_verification_failed`（见下方记账说明）。
                AcceptanceCommandOutcome::Unverified(msg) => unverified.push(msg),
            }
        }

        if failures.is_empty() && unverified.is_empty() {
            if !spec.commands.is_empty() {
                // 验收命令全部通过，清掉可能陈旧的失败标记，避免下一轮误拦。
                self.last_verification_failed = false;
            }
            return None;
        }

        // 只有「命令确实执行并失败」才更新白名单口径的验证标记。纯文件断言失败、
        // 或命令根本没跑（审批被拒/转后台）时置位，下一轮启发式会误报「最近一次
        // 构建/测试/检查命令以非 0 退出码结束」，与事实不符。
        if !spec.commands.is_empty() {
            self.last_verification_failed = command_failed;
        }

        let has_repairable = !failures.is_empty();
        let mut items = failures;
        items.extend(unverified.iter().cloned());
        let mut hint = format!(
            "【验收未通过】宿主声明的验收判据未满足：\n- {}",
            items.join("\n- ")
        );
        if has_repairable {
            hint.push_str(
                "\n\n请先按上述失败项修复：命令失败的重跑该命令至退出码 0；\
                 文件不符的创建或修正对应文件。通过验收后再输出最终总结，\
                 不要只改测试文案或宣称完成。",
            );
        }
        if !unverified.is_empty() {
            hint.push_str(
                "\n\n标注「无法确认」的项不是模型可自行修复的失败：不要重复同一调用撞墙；\
                 若命令需要审批，请由宿主在主对话中执行，或在总结里明确说明验收未能执行。",
            );
        }
        Some(hint)
    }

    /// 启发式判定"可停止"后，是否应让 LLM judge 复核一次。
    pub(super) fn should_judge_stop(&self, content: &str) -> bool {
        // 用户通过 /goal set 显式注册了目标条件 = 明确要求 gate 把关，
        // 本身就是仲裁的启用条件（不依赖 goal_judge_before_stop 配置）
        let user_goal_registered = self.goal_evaluator.as_ref().is_some_and(|e| e.has_goal());
        if !self.config.goal_judge_before_stop && !user_goal_registered {
            return false;
        }
        if self.goal_evaluator.is_none() {
            return false;
        }
        // 终态目标（模型已按验收标准声明 complete 并进入 wrap-up）不再仲裁：
        // 收尾总结正是终态回执要求的产物，judge 再拦一次只会逼模型重复总结。
        if self
            .goal_condition()
            .is_some_and(|goal| goal.phase == crate::goal_evaluator::GoalPhase::Complete)
        {
            return false;
        }
        // 单轮问答是问答模式，不做仲裁
        if self.config.max_iterations <= 1 {
            return false;
        }
        // 仲裁预算已用完：按启发式原样放行。这里也顺带覆盖了规则 1 的
        // goal_gate_react_count >= MAX_GOAL_REACT 强制放行分支（2 < 12），
        // 否则会出现"上限放行 → 再仲裁"的死循环。
        if self.state.goal_gate_react_count >= MAX_STOP_ARBITRATIONS {
            return false;
        }
        Self::stop_needs_judge(content)
    }

    /// 收尾形态是否"拿不准"：够长、又不是规范总结。
    ///
    /// 规范总结（`<summary-start>` / `## 任务完成` 等）不重复提问，省一次模型调用；
    /// 短回复由启发式规则 5/6 处理；较短的提问式收尾是在等用户回答，也不仲裁。
    pub(super) fn stop_needs_judge(content: &str) -> bool {
        let trimmed = content.trim();
        let len = trimmed.chars().count();
        if len < 800 {
            return false;
        }
        let lower = trimmed.to_lowercase();
        let has_summary_block = [
            "<summary-start>",
            "## 任务完成",
            "## 总结",
            "## 已完成",
            "## 完成",
        ]
        .iter()
        .any(|s| lower.contains(s));
        if has_summary_block {
            return false;
        }
        // 较短的提问式收尾是在等用户回答，不仲裁
        len >= 2000 || !(trimmed.contains('?') || trimmed.contains('？'))
    }

    /// Goal Gate 启发式检查（轻量级规则版本）
    ///
    /// 在 StepClassification::Final 时触发，检查模型声称的"任务完成"
    /// 是否真正满足用户请求。如果判定未完成，注入合成 user message
    /// 强制模型继续工作。
    ///
    /// 判定优先级（从高到低）：
    /// 1. 反应次数超限 → Completed（强制停止，避免无限循环）
    /// 2. 单轮对话或首轮迭代 → Completed（不做检查，尊重单轮回复）
    /// 3. 内容包含放弃信号 → Impossible（允许停止）
    ///
    /// 3.6 声称完成但本轮有未补回的文件改动失败 → NeedsMoreWork
    ///
    /// 4. 内容包含强完成信号 → Completed
    /// 5. 内容过短（< 30 字符）→ NeedsMoreWork（要求明确说明）
    /// 6. 内容主要是问题/请求更多上下文 → NeedsMoreWork
    /// 7. 用户请求需要工具操作但模型从未调用工具 → NeedsMoreWork
    /// 8. 默认 → Completed
    pub(super) async fn goal_gate_heuristic_check(&mut self, content: &str) -> GoalGateVerdict {
        // 0. 内容包含未解析的工具调用格式标记 → 放行（让工具调用解析逻辑处理）
        // 防止 Goal Gate 在模型输出工具调用格式但未被正确解析时误判为未完成
        let has_tool_call_markers = content.contains("<tool_call>")
            || content.contains("</tool_call>")
            || content.contains("<｜DSML｜tool_calls>")
            || content.contains("</｜DSML｜tool_calls>")
            || content.contains("to=functions.")
            || content.contains("<minimax:tool_call>")
            || content.contains("</minimax:tool_call>")
            || content.contains("<parameter name=")
            || content.contains("<invoke name=")
            || content.contains("</invoke>")
            || content.contains("<grep_search>")
            || content.contains("<read_file>")
            || content.contains("<search>")
            || content.contains("<search_content>")
            || content.contains("<search_file>")
            || content.contains("<list_directory>")
            || content.contains("<get_file_info>")
            || content.contains("<read_file_lines>")
            || content.contains("<multi_edit>")
            || content.contains("<replace_in_file>")
            || content.contains("<run_command>")
            || content.contains("<edit>")
            || content.contains("<write>")
            || content.contains("<task>")
            || content.contains("<bash>")
            || content.contains("<command>");
        if has_tool_call_markers {
            let has_complete_minimax = content.contains("<minimax:tool_call>")
                || content.contains("<invoke name=")
                || content.contains("<parameter name=")
                || content.contains("<grep_search>")
                || content.contains("<read_file>")
                || content.contains("<search_content>")
                || content.contains("<search_file>")
                || content.contains("<list_directory>")
                || content.contains("<get_file_info>")
                || content.contains("<read_file_lines>")
                || content.contains("<multi_edit>")
                || content.contains("<replace_in_file>")
                || content.contains("<run_command>")
                || content.contains("<edit>")
                || content.contains("<write>")
                || content.contains("<task>")
                || content.contains("<bash>")
                || content.contains("<command>");

            if has_complete_minimax {
                info!("Goal Gate：检测到完整的工具调用格式标记，放行");
                return GoalGateVerdict::Completed;
            }
        }

        // 1. 反应次数超限 → 强制停止（避免无限循环）
        // 这是 Gate 真正"放弃"的边界：模型反复宣称完成，但 Gate 始终无法确认。
        // 自愈过程已静默（不向用户弹黄字），但此刻值得对用户诚实提示一次：
        // 任务已放行停止，但可能并不完全，需用户自行确认。
        if self.state.goal_gate_react_count >= MAX_GOAL_REACT {
            warn!(
                "Goal Gate 反应次数已达上限 ({}/{})，允许停止",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(format!(
                    "[Goal Gate] 已停止：经过 {} 次续写尝试，模型仍宣称完成但 Gate 无法确认，已放行停止。请自行确认任务结果是否完整。",
                    MAX_GOAL_REACT
                )))
                .await;
            return GoalGateVerdict::Completed;
        }

        // 1.5 后台阻塞任务（并行子代理批次）在飞 → 放行收尾。
        //
        // 2026-11-16 21:02 会话实证：模型派出并行子代理批次后，按批次协议
        // （run_subagents_parallel 结果文案「请立即结束本轮回复，不要马上轮询」）
        // 输出「等待批次完成」的收尾；但 todo 清单里的批次项未清零，规则 7.8
        // 把它判成「回复不是最终总结」反复拦截——而批次项在批次完成前**不可能**
        // 标成 completed，于是形成死锁：模型被迫空轮询同一批次 27+11 次
        // （22:39–23:01，58 轮迭代），直到 12 次反应上限才放行。
        //
        // 此时收尾是正确行为：Responding 分支对阻塞任务有界等待（wait_settle），
        // 拿到结果即回填并以「后台任务已有结果返回，请继续」重入主循环，模型
        // 基于真实结果继续、todo 随之清零。放行不会丢失门禁——批次结果回来后
        // 模型的下一次收尾仍会完整经过本 Gate。
        if self.has_blocking_async_tools() {
            info!("Goal Gate：后台阻塞任务（子代理批次等）在飞，放行收尾（Responding 将等待并自动续跑）");
            return GoalGateVerdict::Completed;
        }

        // 1.9 纯寒暄轮次 → 不做执行型门禁。
        // 2026-11-25 14:49 会话：用户只说「你好」，模型礼貌反问后被规则 6
        // 判成「未完成」，注入 7 次续写提示。寒暄本身没有任务，执行型规则
        // （过短/提问/未调工具）在这里只会制造死循环。系统变更回读（规则 0）
        // 已在 goal_gate_check 入口执行，优先级高于本短路。
        let current_goal = self.effective_task_goal();
        if super::memory_accessors::is_greeting_only(&current_goal) {
            info!("Goal Gate：本轮用户请求为纯寒暄，跳过执行型门禁");
            return GoalGateVerdict::Completed;
        }

        // 2. 单轮对话，或「纯寒暄/纯问答」的首轮迭代 → 不检查
        // 单轮对话（max_iterations == 1）是问答模式，不做 Goal Gate。
        // 注意：不能只看 iteration == 0 —— 用户发「继续」后的续写轮次 iteration
        // 同样从 0 开始，但历史里已有大量工具产出。2026-10-21 会话实测：
        // 模型在该轮首迭代输出「继续收尾：写冒烟测试…」后停止，因本规则直接放行，
        // 任务未完成即结束，用户被迫再次发「继续」。
        //
        // 判据必须是「真实工具结果」：few-shot 示例里的假 tool 消息带
        // `name == "fewshot"`，不能算作干过活（否则首轮豁免永远失效）。
        // 同时不能对所有首轮都放行：动作请求仍要落到规则 7，防止模型对
        // 「创建文件」只回一句「已完成」就被静默接受。
        let first_turn_without_work = self.state.iteration == 0 && !self.has_real_tool_work();
        if self.config.max_iterations <= 1
            || (first_turn_without_work && Self::is_pure_social_or_qa(&current_goal))
        {
            return GoalGateVerdict::Completed;
        }

        let content_trimmed = content.trim();
        let content_lower = content_trimmed.to_lowercase();

        // 3. 放弃信号 → Impossible
        // 模型明确表示无法完成任务，允许停止
        // 优化：增加上下文感知，避免在讨论子任务时误判为放弃
        // 检查是否为总结性内容（含 summary 标签或明确完成信号）
        let has_summary_tag = content_lower.contains("<summary-start>")
            || content_lower.contains("<summary-end>")
            || content_lower.contains("## 任务完成")
            || content_lower.contains("## 总结")
            || content_lower.contains("## 已完成")
            || content_lower.contains("## 完成");
        // 检查是否含自然完成信号
        let has_natural_completion = [
            "已完成",
            "完成了",
            "已全部完成",
            "全部完成",
            "搞定",
            "已搞定",
            "done",
            "completed",
            "finished",
            "successfully",
            "accomplished",
            "任务完成",
            "工作完成",
            "处理完成",
            "全部搞定",
            "搞定了",
        ]
        .iter()
        .any(|s| content_lower.contains(*s));

        // 只有在内容不含总结标签且不含完成信号时，才检查放弃信号
        // 这样可以避免模型在总结中讨论子任务"无法完成"时被误判为放弃
        if !has_summary_tag && !has_natural_completion {
            let impossible_signals = [
                "无法完成",
                "无法实现",
                "不能完成",
                "无法继续",
                "无法访问",
                "没有权限",
                "无法解决",
                "i cannot",
                "i can't",
                "unable to",
                "not possible",
                "impossible to",
            ];
            if impossible_signals.iter().any(|s| content_lower.contains(s)) {
                return GoalGateVerdict::Impossible("模型表示无法完成任务".to_string());
            }
        }

        // 3.5 中间进度报告 → 未完成
        // 2026-10-21 会话实证：模型输出包含「## 已完成的工作」和「## 待办清单 - [ ] …」
        // 的状态汇报后停止，被下方「自然完成信号/结构化总结」规则误放行，用户被迫
        // 再发「继续」。结尾仍列有未勾选待办时，说明这不是最终总结。
        // 与强总结门控一致：同一用户轮次最多拦截一次，避免模型反复复读同一份报告。
        if let Some(reason) = Self::looks_like_intermediate_progress(content_trimmed) {
            if self.gate_block_repeat_without_progress() {
                warn!(
                    "Goal Gate：中间进度报告（{}）拦截后无新工具工作，强制放行以避免重复总结",
                    reason
                );
                return GoalGateVerdict::Completed;
            }
            self.record_summary_gate_block();
            warn!(
                "Goal Gate：检测到中间进度报告（{}，第 {}/{} 次反应），注入续写提示",
                reason, self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(format!(
                "这更像中间进度报告，而非最终总结（{}）。\
                 请继续执行剩余待办：每完成一项就用 todo_write 同步状态，\
                 全部完成后再输出最终总结；若被阻塞，请说明原因与下一步。",
                reason
            ));
        }

        // 3.6 声称完成，但本轮有「失败了还没补回」的文件改动 → 不允许停止
        // 2026-11-07 10:54 会话实证：edit_file 发出空参数 `{}` 失败（可恢复错误），
        // 模型接着读了两个文件，下一轮直接输出「任务目标已达成」收尾。既有规则
        // 只看 todo / task_tree / 总结形态，没有一条回看「改文件的工具失败了、
        // 此后也没成功过」；todo 与 task_tree 都为空时一路落到规则 8 默认放行。
        // 判据用宽口径完成信号而非 detect_task_completion：后者只扫末尾 100~200
        // 字节，完成词写在正文中段（正是该次事故的形态）时根本检测不到。
        // 只在声称完成时拦——提问式收尾（规则 6/6b/7.7）与明确放弃（规则 3）
        // 都是正常停点，不能被这条挡住。
        if has_summary_tag || has_natural_completion {
            if let Some(reason) = self.unresolved_mutation_reason() {
                if self.gate_block_repeat_without_progress() {
                    warn!(
                        "Goal Gate：改动未补回，拦截后无新工具工作，强制放行以避免重复总结；\
                         未消除的原因: {}",
                        reason
                    );
                    return GoalGateVerdict::Completed;
                }
                self.record_summary_gate_block();
                warn!(
                    "Goal Gate：改动未补回（第 {}/{} 次反应），注入续写提示\n{}",
                    self.state.goal_gate_react_count, MAX_GOAL_REACT, reason
                );
                return GoalGateVerdict::NeedsMoreWork(format!(
                    "【Goal Gate】收尾被拦截：{reason}\n\
                     失败的文件改动不会自己落盘，请先把它补回来：\n\
                     1. 参数错误（缺 file_path / old_str / content 等）→ 按报错给出的正确形态重发；\n\
                        锚点不确定时先 read_file 取当前内容再构造。\n\
                     2. 锚点找不到 / 不唯一 → 换锚点，或改用 edit_file 的 content 参数重写整段。\n\
                     3. 确实无需或无法完成 → 在最终答复里明确列出该文件与放弃原因，\n\
                        不要笼统宣称「任务已达成」。\n\
                     补回并验证后，再输出唯一一份最终总结。"
                ));
            }
        }

        // 3.7 用户要落地修改，但本轮没改任何文件，收尾却说「结论…下一步执行」→ 拦一次
        //
        // 2026-12-05 13:18 会话实证：首轮 16 个只读工具轮、29 次工具调用后，模型
        // 输出「## 结论（基于已读代码，未改动文件）」并以「决定 **立即修改**（下一步执行）」
        // 收尾，turn 直接结束，任务未完成；用户只能再发「好的，按计划落实」才继续。
        // 既有规则全放行：工具调用过（规则 7 不适用）、内容是结构化总结
        // （`looks_structured_summary` 让 7.6 通过）、没有 todo（7.8 不适用）。
        // `task_mutation_observed` 恰好提供「本轮有没有成功写文件」的确定性信号。
        // 只拦一次：若模型坚持不改并给出理由，下一轮同样形态不再阻断。
        let has_any_question_mark_now =
            content_trimmed.contains('?') || content_trimmed.contains('？');
        if !self.config.plan_mode
            && !self.task_mutation_observed
            && !self.plan_only_stop_blocked
            && !has_any_question_mark_now
            && Self::goal_has_write_intent(&current_goal)
            && Self::looks_like_plan_only_stop(content_trimmed)
        {
            self.plan_only_stop_blocked = true;
            self.state.goal_gate_react_count += 1;
            warn!(
                "Goal Gate：目标含写意图但本轮无成功写操作，收尾为『只给方案，下一步再改』形态（第 {}/{} 次反应），注入执行提示",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(
                "【Goal Gate】用户要求的是落地修改，但本轮没有成功修改任何文件，\
                 收尾却停在『结论/方案，下一步执行』。不要停在方案上：现在就调用 \
                 `edit_file`（或对应修改工具）完成修改并运行验证；\
                 若确实无需改动，请在最终答复里明确说明原因——读过哪些文件、\
                 为什么现有实现已满足要求，而不是笼统宣称『已完成』。"
                    .to_string(),
            );
        }

        // 4. 完成信号处理
        // v1.0.188: 区分「强总结信号」和「弱完成信号」：
        //   - 强总结信号（<summary-start>、## 任务完成、## 总结 等）= 模型已显式生成完整总结，
        //     无论 task_tree 状态如何，直接放行 Completed，避免强制再输出第二次总结。
        //   - 弱完成信号（"已完成"、"完成了" 等简短表述）= 可能是模型偷懒，结合 task_tree 检查。
        if Self::detect_task_completion(content_trimmed) {
            // 模型已输出规范总结标签
            let has_strong_summary_tag = content_lower.contains("<summary-start>")
                || content_lower.contains("<summary>")
                || content_lower.contains("## 任务完成")
                || content_lower.contains("## 总结")
                || content_lower.contains("## 已完成")
                || content_lower.contains("## 完成");
            if has_strong_summary_tag {
                // ── v1.0.316 B1：即使强完成信号也要做双重检查 ──
                // 不再"直接放行"，而是检查 todo 状态 + 用户编号覆盖率
                // 这修复了 reported session 里模型用 <summary-start> 绕过检查的问题
                let mut should_block = false;
                let mut block_reason = String::new();

                // 检查 1: todo_write 状态
                //
                // 2026-12-19：先看总结是否已**逐项点名**未完成项。门控提示一直
                // 承诺「某项确定无需/无法完成的，请在最终总结中说明原因」，但旧
                // 实现从不读取这句话——总结已写明「#11 未实施——原因…」仍被拦，
                // 模型只能再跑一轮同步清单 + 重发总结（2026-12-16 20:24 会话：
                // 16 项中 10 项完成、6 项在总结第三节逐项说明，仍被重复总结）。
                // 逐项点名才豁免；泛泛说「都完成了」仍按原口径拦截。
                let (pending, in_progress, completed, total) = self.extract_todo_write_status();
                if total > 0 && (pending > 0 || in_progress > 0) {
                    let unfinished = self.unfinished_todo_items();
                    let all_named = unfinished.len() == pending + in_progress
                        && Self::summary_accounts_for_unfinished_todos(
                            content_trimmed,
                            &unfinished,
                        );
                    if all_named {
                        warn!(
                            "Goal Gate：todo 未清零（{} 项），但总结已逐项点名未完成项，按提示口径放行",
                            unfinished.len()
                        );
                    } else {
                        should_block = true;
                        block_reason.push_str(&format!(
                            "todo 清单显示仍有 {} 项待完成 + {} 项进行中（共完成 {}/{}）。",
                            pending, in_progress, completed, total
                        ));
                    }
                }

                // 检查 2: 用户原始编号覆盖率（P1-1, Q3-2, BUG-17 等）
                let (user_ids, user_count) = self.extract_user_task_ids();
                if user_count >= 3 {
                    let claimed_ids = Self::extract_claimed_task_ids(content_trimmed);
                    let claimed_set: std::collections::HashSet<String> =
                        claimed_ids.into_iter().collect();
                    let matched = user_ids
                        .iter()
                        .filter(|id| claimed_set.contains(*id))
                        .count();
                    let coverage = matched as f64 / user_count as f64;
                    if coverage < 0.7 {
                        should_block = true;
                        let missing_ids: Vec<String> = user_ids
                            .iter()
                            .filter(|id| !claimed_set.contains(*id))
                            .take(10)
                            .cloned()
                            .collect();
                        block_reason.push_str(&format!(
                            "用户原始任务清单有 {} 个编号项，但总结只覆盖了 {} 个（覆盖率 {:.0}%），缺少的项包括: {}{}。",
                            user_count,
                            matched,
                            coverage * 100.0,
                            missing_ids.join(", "),
                            if user_ids.len() > 10 { "..." } else { "" }
                        ));
                    }
                }

                // 检查 3: 最近一次验证类命令是否失败。
                // run_command 的非 0 退出码只在输出文本里，不体现在 success 上；
                // 没有这条检查，模型可以在 `cargo test` FAILED 之后直接写总结并以
                // Completed 收尾（2026-11-30 09:38 会话实证：113 轮、宣称完成但
                // 目标测试仍红）。
                if self.last_verification_failed {
                    should_block = true;
                    block_reason.push_str(
                        "最近一次构建/测试/检查命令以非 0 退出码结束，验证尚未通过。\
                         请先按命令输出修复失败项并重跑通过，不要只改测试文案或宣称完成。",
                    );
                }

                // 检查 4: 总结 sanity（语言一致性 / 文件:行号引用 / 未验证猜测）
                if let Some(issue) = self.summary_sanity_issue(content_trimmed) {
                    should_block = true;
                    block_reason.push_str(&issue);
                }

                // ── v1.0.478 / 2026-10-23：防复读但仍保护未完成长任务 ──
                // v1.0.478 曾改为「同一用户轮次最多拦截一次」，实测（2026-10-16
                // 20:26）能避免模型输出 10 份重复总结。但一次性闩锁在长用户轮次
                // 中很早就被耗尽：2026-10-23 12:42 模型在 todo 仍 in_progress /
                // pending（发布任务未执行）时输出总结，被直接放行，任务提前结束。
                // 现改为按「拦截后是否还有新工具工作」判断：有新工作则在 todo
                // 未清零前继续拦截；无新工作（复读）才放行，兼顾两者。
                if should_block && self.gate_block_repeat_without_progress() {
                    warn!(
                        "Goal Gate 强信号门控拦截后无新工具工作，强制放行以避免重复总结；\
                         未消除的原因: {}",
                        block_reason
                    );
                    return GoalGateVerdict::Completed;
                }

                if should_block {
                    self.record_summary_gate_block();
                    warn!(
                        "Goal Gate 强信号门控触发（第 {}/{} 次反应）: {}",
                        self.state.goal_gate_react_count, MAX_GOAL_REACT, block_reason
                    );
                    // v1.0.476：会话实证（2026-10-16 08:33）拦截后模型只补做核验、
                    // 不更新 todo 状态，下一轮 Gate 读到的仍是旧清单 → 同一原因反复
                    // 拦截 → 同一份总结输出 2~3 遍。提示里明确要求**先用 todo_write
                    // 把清单同步成真实状态**，再输出总结，使下一轮检查能通过。
                    let hint = format!(
                        "【Goal Gate 检查】你的总结被拦截，原因：\n{}\n\n\
                         请按以下顺序处理：\n\
                         1. todo 清单与实际进度不符时（已完成项仍标记 pending/in_progress），\
                         先调用**一次** `todo_write`（建议 `merge:false` 提交完整清单）\
                         把已完成项同步成 completed；\n\
                         2. 确有部分项目无法或无需完成的，**在最终总结里逐项点名并说明原因**\
                         （点名编号或标题即可，不必重做）；\n\
                         3. 不要重做已完成的工作、不要重新跑已通过的验证；\n\
                         4. 处理完后**只输出一次** `<summary-start>` 总结，不要重复输出多份。",
                        block_reason
                    );
                    return GoalGateVerdict::NeedsMoreWork(hint);
                }

                // 所有检查通过，放行
                return GoalGateVerdict::Completed;
            }

            // 弱完成信号：仍需验证 task_tree 状态
            let has_incomplete_tasks =
                self.task_tree.total_count() > self.task_tree.completed_count();

            // 检查模型是否做了验证性工作（最近的工具调用是否是测试/检查类工具）
            let recent_tools_are_verification = self.recent_tools_are_verification();

            // 如果有未完成任务，且没有验证性工作，则强制继续
            if has_incomplete_tasks && !recent_tools_are_verification && self.state.iteration > 2 {
                warn!("Goal Gate：弱完成信号但任务树显示有未完成任务，注入续写提示");
                self.state.goal_gate_react_count += 1;
                return GoalGateVerdict::NeedsMoreWork(
                    "你输出了完成信号，但系统检测到仍有未完成的子任务。\n\
                     请检查：\n\
                     1. 计划的步骤是否都已实际执行\n\
                     2. 必要的文件是否都已创建/修改\n\
                     3. 是否运行测试或验证确认功能正常\n\
                     4. 若构建/打包了可执行程序或桌面应用，是否**实际启动产物**确认能运行\n\
                        （构建成功≠产物可用：入口文件/路径/依赖缺失时，产物可能一运行就崩溃退出）\n\
                     确有未完成的工作，请继续用工具执行。\n\
                     完成全部工作并验证后，再输出最终总结。"
                        .to_string(),
                );
            }

            // 弱完成信号同样要过「最近一次验证是否通过」这一关。
            // 与强信号分支不同，这里没有 todo 覆盖率等其它拦截原因，单独处理。
            if self.last_verification_failed {
                if self.gate_block_repeat_without_progress() {
                    warn!("Goal Gate：验证失败拦截后无新工具工作，强制放行以避免重复总结");
                    return GoalGateVerdict::Completed;
                }
                self.record_summary_gate_block();
                warn!("Goal Gate：最近一次验证命令失败，拦截弱完成信号");
                return GoalGateVerdict::NeedsMoreWork(
                    "你输出了完成信号，但最近一次构建/测试/检查命令以非 0 退出码结束。\n\
                     请先查看该命令输出、修复失败项并重跑通过，再输出最终总结；\
                     确实无法通过的，请在总结里明说未通过的原因与残留问题。"
                        .to_string(),
                );
            }

            if let Some(issue) = self.summary_sanity_issue(content_trimmed) {
                if self.gate_block_repeat_without_progress() {
                    warn!("Goal Gate：总结 sanity 拦截后无新工具工作，强制放行以避免重复总结");
                    return GoalGateVerdict::Completed;
                }
                self.record_summary_gate_block();
                warn!("Goal Gate：总结 sanity 未通过，拦截弱完成信号: {issue}");
                return GoalGateVerdict::NeedsMoreWork(format!(
                    "【Goal Gate】{issue}\n请修正后只输出一次最终总结。"
                ));
            }

            return GoalGateVerdict::Completed;
        }

        // 5. 内容过短 → 需要更多工作
        // 完成总结应该明确说明完成的内容，过短可能是提前停止
        // （如只回复"好的"、"done"、"完成了"而无具体说明）
        if content_trimmed.len() < 30 {
            if self.gate_block_repeat_without_progress() {
                warn!(
                    "Goal Gate[规则5]：短回复（{} 字节）拦截后无新工具工作，强制放行以避免死循环",
                    content_trimmed.len()
                );
                return GoalGateVerdict::Completed;
            }
            self.record_summary_gate_block();
            debug!(
                "Goal Gate[规则5]：短回复拦截（{} 字节，react {}/{}，tool_call_count={}）",
                content_trimmed.len(),
                self.state.goal_gate_react_count,
                MAX_GOAL_REACT,
                self.state.tool_call_count
            );
            return GoalGateVerdict::NeedsMoreWork(
                "回复过短。请明确总结已完成的工作；\
                 任务未完成的，请继续用工具执行。"
                    .to_string(),
            );
        }

        // 6. 内容主要是问题/请求更多上下文 → 需要继续工作
        // 只在内容较短时检查（长内容中的提问通常是澄清而非全部内容）
        if content_trimmed.len() < 500 {
            let question_signals = [
                "你能提供",
                "请告诉我",
                "请提供",
                "我需要更多信息",
                "你能确认",
                "请问",
                "需要你提供",
                "告诉我",
                "请告知",
                "麻烦你",
                "can you provide",
                "please provide",
                "i need more info",
                "could you tell",
                "please clarify",
            ];
            let question_count = question_signals
                .iter()
                .filter(|s| content_lower.contains(*s))
                .count();
            // 以问号结尾，或包含 2 个以上提问信号
            let ends_with_question =
                content_trimmed.ends_with('?') || content_trimmed.ends_with('？');
            if ends_with_question || question_count >= 2 {
                // v1.0.136: 执行型任务中模型已动过手（tool_call_count>0），现向用户
                // 索要必要信息（澄清/要我提供…）时，视为「等待用户输入」的正常停点，
                // 放行（Completed）把问题呈现给用户，避免被误判为「未完成」而反复注入
                // 续写提示、直到超限收尾异常。仅当模型一开始就抛问题（未调工具=敷衍）
                // 才仍判未完成注入续写。
                if self.state.tool_call_count > 0 {
                    info!("Goal Gate：模型向用户澄清信息（等待用户输入），允许停止");
                    return GoalGateVerdict::Completed;
                }
                if self.gate_block_repeat_without_progress() {
                    warn!(
                        "Goal Gate[规则6]：提问式回复拦截后无新工具工作，强制放行以避免死循环（react {}/{}）",
                        self.state.goal_gate_react_count, MAX_GOAL_REACT
                    );
                    return GoalGateVerdict::Completed;
                }
                self.record_summary_gate_block();
                debug!(
                    "Goal Gate[规则6]：提问式回复拦截（{} 字节，question_count={}，ends_with_question={}，react {}/{}，tool_call_count={}）",
                    content_trimmed.len(),
                    question_count,
                    ends_with_question,
                    self.state.goal_gate_react_count,
                    MAX_GOAL_REACT,
                    self.state.tool_call_count
                );
                return GoalGateVerdict::NeedsMoreWork(
                    "回复主要是提问。请基于现有信息继续执行任务；\
                     确实缺必要信息时，请说明缺什么、已尝试过什么。\
                     若本请求本身只是寒暄或无需工具即可完成的问答，\
                     直接给出一句完整答复即可，不要再追问。"
                        .to_string(),
                );
            }
        }

        // 6b. 执行型任务中，模型以提问向用户征求意见/抛选择（问号出现在任意位置，非仅句尾）
        // 修复：规则 6 只识别「以 ? 结尾」或命中固定提问关键词。但模型常把询问放在句中、
        // 以建议收尾，如「你希望用哪种方案修复？我推荐方案一…」——这类真正"等用户拿主意"
        // 的正常停点，因末尾不是 ?、也不含"告诉我/请提供"等关键词，会一路落入规则 7.6
        // （已调工具但缺规范总结）被判未完成、注入续写提示，循环打扰直到超限收尾异常。
        // 现在只要模型已动手（tool_call_count>0）、内容合理长度内且任意位置含问号，
        // 即视为等待用户回答而放行。
        let has_any_question_mark = content_trimmed.contains('？') || content_trimmed.contains('?');
        if self.state.tool_call_count > 0 && has_any_question_mark && content_trimmed.len() < 500 {
            info!("Goal Gate：模型向用户提问征求方案/意见（等待用户输入），允许停止");
            return GoalGateVerdict::Completed;
        }

        // 7. 用户请求需要工具操作但模型从未调用工具 → 需要继续工作
        // 检查用户原始请求是否包含动作关键词
        if self.state.tool_call_count == 0 {
            if let Some(user_request) = self.find_original_user_request() {
                if Self::request_needs_tools(&user_request) {
                    self.state.goal_gate_react_count += 1;
                    return GoalGateVerdict::NeedsMoreWork(
                        "用户请求需要具体操作（创建/修改/删除文件、运行命令等），\
                         但你尚未调用工具。请调用可用工具完成任务。"
                            .to_string(),
                    );
                }
            }
        }

        // 7.5 内容以任务意图短语开头（如「让我检查…」）→ 显然不是最终回复
        // 流截断/中断或重复去重后的残缺内容可能被分类为 Final，但以意图短语
        // 开头说明模型本打算继续工作。放行会导致任务被静默终止（无总结、无后续
        // 工具调用），因此注入续写提示强制回到循环。
        if Self::starts_with_task_intent(content_trimmed) {
            self.state.goal_gate_react_count += 1;
            warn!(
                "Goal Gate：最终回复以任务意图开头（第 {}/{} 次反应），注入续写提示",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(
                "回复以任务意图开头（如「让我…」），不是最终总结。\
                 请继续用工具执行，全部完成后再输出最终总结。"
                    .to_string(),
            );
        }

        // 7.7 执行型任务中模型向用户索要必要信息（未以 ? 结尾）→ 等待用户输入，允许停止
        // 与规则 6 互补：模型已动过手（tool_call_count>0）后，若明确请求用户提供某信息
        // （如「请检查以上配置后告诉我具体是哪个链接404，我帮你排查」），这是真正在等
        // 用户回答的正常停点，而非"未完成"。若不拦截，会先落入本函数下方的规则 7.6
        // （已调工具但无标准总结）被判未完成、注入续写提示，最终循环到 MAX_GOAL_REACT
        // 超限收尾异常（用户看到"任务可能未完成"刷屏后任务突兀结束）。
        let strong_ask_signals = [
            "告诉我",
            "请告诉我",
            "请提供",
            "请告知",
            "麻烦你告诉我",
            "你帮我确认",
            "请你确认",
            "你来确认",
            "请你提供",
            "需要你提供",
            "还是请你",
            "请你看看",
            "麻烦你",
            "please tell me",
            "please provide",
            "could you tell me",
            "can you provide",
        ];
        let has_strong_ask = self.state.tool_call_count > 0
            && content_trimmed.len() < 500
            && strong_ask_signals
                .iter()
                .any(|s| content_lower.contains(*s));
        if has_strong_ask {
            info!(
                "Goal Gate：模型向用户索要必要信息（等待用户输入），允许停止（第 {}/{} 次反应）",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::Completed;
        }

        // 7.8 todo 清单仍未清零 → 不允许停止
        // 修订前该检查只在「强总结标签」分支内生效，普通散文式收尾（无标签、无
        // 完成词、但长度 ≥50 字符）会经 7.6 的 has_summary_body 直接放行。
        // 2026-10-21 会话实证：模型把「写冒烟测试…：」这类未完成计划当最终回复，
        // done 时 todo 清单里仍有 pending/in_progress 项。
        // 与强总结门控一致：同一用户轮次最多拦截一次，避免反复复读。
        let worked_in_session = self.state.tool_call_count > 0 || self.has_real_tool_work();
        if worked_in_session {
            let (pending, in_progress, completed, total) = self.extract_todo_write_status();
            if total > 0 && (pending > 0 || in_progress > 0) {
                // 与强总结门控同一豁免口径：总结已逐项点名未完成项 → 视为已交代。
                let unfinished = self.unfinished_todo_items();
                let all_named = unfinished.len() == pending + in_progress
                    && Self::summary_accounts_for_unfinished_todos(content_trimmed, &unfinished);
                if all_named {
                    info!(
                        "Goal Gate[7.8]：todo 未清零（{} 项），但总结已逐项点名未完成项，放行",
                        unfinished.len()
                    );
                } else {
                    let reason = format!(
                        "todo 清单仍有 {} 项待完成 + {} 项进行中（共完成 {}/{}）",
                        pending, in_progress, completed, total
                    );
                    if self.gate_block_repeat_without_progress() {
                        warn!(
                            "Goal Gate：todo 未清零（{}）拦截后无新工具工作，强制放行",
                            reason
                        );
                        return GoalGateVerdict::Completed;
                    }
                    self.record_summary_gate_block();
                    warn!(
                        "Goal Gate：todo 未清零（{}，第 {}/{} 次反应），注入续写提示",
                        reason, self.state.goal_gate_react_count, MAX_GOAL_REACT
                    );
                    return GoalGateVerdict::NeedsMoreWork(format!(
                        "回复不是最终总结：{reason}。\
                         请先调用**一次** todo_write（建议 merge:false 提交完整清单）\
                         把已完成项同步成 completed；某项确定无需/无法完成的，\
                         **在最终总结里逐项点名并说明原因**（不必重做已完成的工作），\
                         最后只输出一份总结。"
                    ));
                }
            }
        }

        // 7.9 收尾不完整（悬空连接符 / 前向计划）→ 不允许停止
        // 2026-10-21 16:49 会话实证：模型输出「…写冒烟测试验证真实
        // claude-security 包：」后直接停止（结尾悬空冒号，明显是被截断或尚未写完）；
        // 16:56 又输出「继续收尾：写冒烟测试…。」（前向计划，非结论）。
        // 两种情况都被当作最终回复交给用户，任务因此提前结束。
        if let Some(reason) = Self::looks_like_incomplete_ending(content_trimmed, worked_in_session)
        {
            if self.gate_block_repeat_without_progress() {
                warn!(
                    "Goal Gate：收尾不完整（{}）拦截后无新工具工作，强制放行",
                    reason
                );
                return GoalGateVerdict::Completed;
            }
            self.record_summary_gate_block();
            warn!(
                "Goal Gate：收尾不完整（{}，第 {}/{} 次反应），注入续写提示",
                reason, self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(format!(
                "回复还没写完（{reason}）。\
                 请继续执行剩余工作并调用必要工具；\
                 全部完成后输出唯一一份完整的最终总结。"
            ));
        }

        // 7.6 已执行真实任务但最终回复既无标准总结、也无自然完成信号 → 判未完成
        // 任务类（非单轮问答）中，模型调用过工具、最终却以"评审/评估结论"
        // 等无完成信号的内容收尾（不含 `<summary-start>`/`## 任务完成`，也未
        // 明确说"已完成/完成…"），会让用户感觉"任务莫名其妙停止"。此时注入
        // 续写提示，要求补一个规范的 TASK_SUMMARY_INSTRUCTION 总结。
        //
        // 放行条件（避免误伤正常结束）：
        // - 已调用过工具（说明是执行类任务而非纯问答/评审）
        // - 非放弃方向（Impossible 信号已在规则 3 处理）
        // - 内容含着标准总结信号，或含明确的"自然完成信号"（√ 已完成/完成
        //   了/done/completed/finished 等）→ 视为正常收尾放行
        //
        // 只有两者皆无、且内容是"评审结论"式的长文本才拦截。这里刻意只对
        // 明确的完成动词放行，避免"评估认为 OK"这类隐性收尾绕过检查。
        let tool_side_worked = self.state.tool_call_count > 0;

        // 11270a: 先检查 detect_task_completion（包含强完成信号和弱完成信号），
        // 若检测到任何完成信号，直接放行（避免规则 7.6 的误判）
        if Self::detect_task_completion(content_trimmed) {
            return GoalGateVerdict::Completed;
        }

        let has_standard_summary = [
            "<summary-start>",
            "## 任务完成",
            "## 完成",
            "## 总结",
            "## 已完成",
        ]
        .iter()
        .any(|s| content_lower.contains(s));
        // 自然完成信号：明确表述"已经/已完成/完成了/搞定/done/completed
        // /finished/successfully/accomplished/all done"，均视作已完成
        // 优化：增加更多变体，防止模型使用近义表达时被误判
        let has_natural_completion = [
            "已完成",
            "完成了",
            "已全部完成",
            "全部完成",
            "搞定",
            "已搞定",
            "已完成全部",
            "完成全部",
            "done",
            " completed",
            "finished",
            "successfully",
            "accomplished",
            "已结束",
            "已收尾",
            "优化完成",
            "修改完成",
            "实现完成",
            "修复完成",
            "更新完成",
            "已修复",
            "已更新",
            "已实现",
            "已修改",
            "已优化",
            "已验证",
            "任务完成",
            "工作完成",
            "处理完成",
            "已处理",
            "全部搞定",
            "搞定了",
            "没问题",
            "ok了",
            "ok",
            "任务结束",
            "工作结束",
            "完成所有",
            "全部搞定了",
            "已全部搞定",
            "已完成所有",
            "完成了所有",
            "以上就是",
            "就这些",
            "到此为止",
            "就这样",
            "完成",
            "搞定了",
            "ok了",
            "没问题了",
        ]
        .iter()
        .any(|s| content_lower.contains(*s));
        // 附加检查：内容结构看起来像总结（含多个列表项或标题）
        // 即使没有明确完成信号，有结构的长内容也视为有效总结
        // 优化：降低门槛，只要有一定结构就放行
        let looks_structured_summary = content_trimmed.len() >= 100
            && (content_trimmed.contains('\n')
                && (content_trimmed.contains("- ")
                    || content_trimmed.contains("* ")
                    || content_trimmed.contains("1.")
                    || content_trimmed.contains("## ")
                    || content_trimmed.contains("**")
                    || content_trimmed.contains("\n")
                        && content_trimmed.chars().filter(|c| *c == '\n').count() >= 2));
        // 附加检查：内容看起来像总结正文（有多个段落或分区）
        let has_summary_body = Self::extract_summary_body(content_trimmed).chars().count() >= 50;
        if tool_side_worked
            && !has_standard_summary
            && !has_natural_completion
            && !looks_structured_summary
            && !has_summary_body
            && content_trimmed.len() >= 30
        {
            // 排除明确放弃：若含放弃信号则交由 Impossible 分支；此处只拦截"看似完成却无总结"
            // 同时避免对很短的、近似"好的/完成"的收尾重复打扰（已有规则 5 处理短内容）
            self.state.goal_gate_react_count += 1;
            warn!(
                "Goal Gate：已调用工具但最终回复缺少标准任务总结（第 {}/{} 次反应），注入续写提示",
                self.state.goal_gate_react_count, MAX_GOAL_REACT
            );
            return GoalGateVerdict::NeedsMoreWork(
                "你已执行任务，但最终回复缺少规范的任务总结。请立即用 `<summary-start>` 与 `</summary-end>` \
                     包裹输出标准 Markdown 总结：正文以 `## 任务完成` 为标题，分区块说明本轮完成的工作\
                     （逐项对照用户原始请求，每个问题/子项都给出答案）、修改的文件、测试与验证、\
                     问题与解决、下一步建议（如有）与结论。保持精简，不要堆砌上文，结束语独立成段。".to_string()
                .to_string(),
            );
        }

        // 8. 默认 → Completed
        GoalGateVerdict::Completed
    }

    /// 调用 judge 模型并解析其结论。
    ///
    /// 返回 None 表示"没有可用的 judge 或调用/解析失败"——降级方向由调用方决定：
    /// 启发式"需继续"时降级为需继续，收尾仲裁时降级为放行。
    async fn judge_all_satisfied(
        &mut self,
        content: &str,
    ) -> Option<crate::goal_evaluator::JudgeResponse> {
        let user_request = self.find_original_user_request().unwrap_or_default();
        let evidence = self.build_goal_evidence(content);

        let evaluator = self.goal_evaluator.as_ref()?;
        let prompt = evaluator.build_gate_judge_prompt(&user_request, content, &evidence);

        let model = self
            .config
            .goal_judge_model
            .clone()
            .unwrap_or_else(|| self.provider.default_model().to_string());
        let mut request = ChatRequest::new(model.clone(), vec![ChatMessage::user(prompt)]);

        // 结构化输出约束：judge 的 prompt 明确要求 JSON，因此这里请求 JSON 模式。
        // 只有 provider 自报支持时才附带约束——不支持时保持原有请求字节（judge
        // 不能因为一个可选约束而整体失败，那会让 Goal Gate 退化成纯启发式）。
        let structured_config =
            if self.provider.structured_output_support() >= StructuredOutputSupport::Json {
                let config = StructuredOutputConfig::json();
                request = request.with_structured_output(config.clone());
                Some(config)
            } else {
                None
            };

        debug!("Goal Gate Judge 调用模型: {}", model);
        match self.provider.chat(request).await {
            Ok(response) => {
                // v1.0.392：评审模型调用同样计费，计入任务统计
                self.account_aux_usage(&response.usage, &model, "goal-judge");
                let judge_text = response
                    .choices
                    .into_iter()
                    .next()
                    .map(|c| c.message.content.as_text())
                    .unwrap_or_default();
                // 只读校验：不改写 judge 文本、不重试；失败只做可观测记录，
                // 判定仍走 `parse_judge_response`（保持既有降级语义）。
                if let Some(config) = structured_config.as_ref() {
                    let validation = StructuredOutputParser::new(config.clone()).parse(&judge_text);
                    if !validation.valid {
                        warn!(
                            "Goal Gate Judge 输出不满足结构化约束（只读校验，不改写）: {:?}",
                            validation.errors
                        );
                    }
                }
                let judged = GoalEvaluator::parse_judge_response(&judge_text);
                if judged.is_none() {
                    warn!("Goal Gate Judge 响应解析失败，降级处理");
                }
                if let Some(judged) = judged.as_ref() {
                    // judge prompt 的 index 从 1 起（`达成标准: 1. …`），这里
                    // 归一成 0 基下标供前端逐条对照 success_criteria；越界项丢弃。
                    let criteria_len = self
                        .goal_condition()
                        .map(|g| g.success_criteria.len())
                        .unwrap_or(0);
                    self.last_goal_evaluations = judged
                        .criteria_evaluations
                        .iter()
                        .filter(|eval| eval.index >= 1 && eval.index <= criteria_len)
                        .map(|eval| crate::goal_evaluator::JudgeCriterionEval {
                            index: eval.index - 1,
                            met: eval.met,
                            reason: eval.reason.clone(),
                        })
                        .collect();
                    self.emit_goal_updated();
                }
                judged
            }
            Err(e) => {
                warn!("Goal Gate Judge LLM 调用失败: {}，降级处理", e);
                None
            }
        }
    }

    /// Goal Gate LLM Judge 评估
    ///
    /// 当启发式规则返回 NeedsMoreWork 时，调用独立 LLM judge 评估任务是否真正完成。
    /// - judge 返回 `all_satisfied=true` → Completed（允许停止）
    /// - judge 返回 `all_satisfied=false` → NeedsMoreWork（注入 judge summary 作为续写提示）
    ///
    /// LLM 调用或响应解析失败时降级为启发式结果（NeedsMoreWork + 原始 hint），
    /// 保证不会因 judge 故障而阻塞 Agent Loop。
    pub(super) async fn goal_gate_judge(
        &mut self,
        content: &str,
        heuristic_hint: &str,
    ) -> GoalGateVerdict {
        let Some(judged) = self.judge_all_satisfied(content).await else {
            // 调用或解析失败：降级为启发式结论
            return GoalGateVerdict::NeedsMoreWork(heuristic_hint.to_string());
        };

        if judged.all_satisfied {
            info!(
                "Goal Gate Judge 判定任务已完成 (confidence={:.2}): {}",
                judged.confidence, judged.summary
            );
            return GoalGateVerdict::Completed;
        }

        let reason = if judged.summary.trim().is_empty() {
            heuristic_hint.to_string()
        } else {
            format!("Goal Judge: {}", judged.summary)
        };
        info!(
            "Goal Gate Judge 判定任务未完成 (confidence={:.2}): {}",
            judged.confidence, reason
        );
        GoalGateVerdict::NeedsMoreWork(reason)
    }

    /// 收尾仲裁：启发式要放行时，让 judge 复核是否真的完成。
    ///
    /// 2026-10-29 21:11 事故：16k 字英文推演（结尾 "Let me check … first."）
    /// 既无 `<summary-start>`、也不含放弃信号，规则 7.6 因"看起来有结构"放行，
    /// 规则 8 默认 Completed——会话直接结束，任务半途而废且没有总结。
    ///
    /// 结论处理：
    /// - judge 认为未完成 → NeedsMoreWork（注入原因，回到循环继续工作）；
    /// - judge 认为完成 / 调用失败 / 解析失败 → Completed（维持原来的放行）。
    pub(super) async fn goal_gate_judge_before_stop(&mut self, content: &str) -> GoalGateVerdict {
        let Some(judged) = self.judge_all_satisfied(content).await else {
            return GoalGateVerdict::Completed;
        };

        if judged.all_satisfied {
            info!(
                "Goal Gate 收尾仲裁：judge 确认任务已完成 (confidence={:.2}): {}",
                judged.confidence, judged.summary
            );
            return GoalGateVerdict::Completed;
        }

        self.state.goal_gate_react_count += 1;
        let reason = if judged.summary.trim().is_empty() {
            "judge 判定任务尚未完成（未给出具体原因）".to_string()
        } else {
            judged.summary.clone()
        };
        warn!(
            "Goal Gate 收尾仲裁：judge 判定任务未完成（第 {}/{} 次仲裁，confidence={:.2}）: {}",
            self.state.goal_gate_react_count, MAX_STOP_ARBITRATIONS, judged.confidence, reason
        );
        GoalGateVerdict::NeedsMoreWork(format!(
            "【Goal Gate 收尾仲裁】独立评估认为任务尚未完成：{reason}\n\
             请继续用工具完成剩余工作；若确实已全部完成，请输出唯一一份规范总结\
             （`<summary-start>` … `</summary-end>`，正文以 `## 任务完成` 为标题）。"
        ))
    }

    /// 从当前 Agent 状态构建 Goal 评估证据
    ///
    /// 收集最近工具结果、迭代输出等信息，供 LLM Judge 评估使用。
    pub(super) fn build_goal_evidence(&self, assistant_response: &str) -> EvaluationEvidence {
        let mut evidence = EvaluationEvidence {
            last_iteration_output: Some(assistant_response.to_string()),
            ..Default::default()
        };

        // 提取最近的**真实**工具结果：跳过 few-shot 示例里的假 tool 消息，
        // 否则 judge 会把「# 旧标题 / src/config.ini:12: TODO」当成真实证据。
        for msg in self.messages.iter().rev() {
            if msg.role == "tool" && msg.name.as_deref() != Some("fewshot") {
                evidence.last_tool_result = Some(msg.content.as_text());
                break;
            }
        }

        evidence
    }

    /// 查找原始用户请求（首个非系统 user message）
    ///
    /// Goal Gate 用它判断用户请求是否需要工具操作。
    /// 最终总结的确定性 sanity 检查：语言一致性 / 文件:行号引用 / 未验证猜测。
    ///
    /// 系统提示里其实已有「用用户语言」「不要编造路径」「不要猜测」等规则
    /// （prompt_sections.rs），但 2026-11-30 15:54 会话证明提示无效：模型用英文
    /// 续写、总结引用了工作树不存在的 `mode_text`、并把"可能是旧二进制"当结论。
    /// 这里改成确定性门禁，拦截后仍保留无新工作的复读闩锁防死循环。
    pub(super) fn summary_sanity_issue(&self, content: &str) -> Option<String> {
        let is_cjk = |c: char| matches!(c, '\u{3400}'..='\u{9fff}');
        let user_goal = self.effective_task_goal();
        if user_goal.chars().any(is_cjk)
            && content.chars().count() >= 40
            && !content.chars().any(is_cjk)
        {
            return Some(
                "用户使用中文，但最终总结没有任何中文。请用用户语言（中文）输出总结，\
                 专有名词与代码可保留原文。"
                    .to_string(),
            );
        }

        // 引用校验：只认反引号里的 `path.ext:NN`，避免把 v1.0.612 之类误判。
        // 文件大小护栏：总结里的路径是模型给的，超大文件跳过校验，不阻塞收尾。
        const MAX_REF_FILE_BYTES: u64 = 8 * 1024 * 1024;
        let mut counts: std::collections::HashMap<String, Option<usize>> =
            std::collections::HashMap::new(); // Some(n)=行数；None=超大跳过
        let mut missing: std::collections::HashSet<String> = std::collections::HashSet::new();
        let bytes = content.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                if let Some(rel) = content[i + 1..].find('`') {
                    let token = &content[i + 1..i + 1 + rel];
                    if let Some((path, line)) = Self::split_file_line_ref(token) {
                        if !counts.contains_key(&path) && !missing.contains(&path) {
                            let full = if std::path::Path::new(&path).is_absolute() {
                                std::path::PathBuf::from(&path)
                            } else {
                                self.project_root.join(&path)
                            };
                            match std::fs::metadata(&full) {
                                Ok(meta) if meta.is_file() && meta.len() <= MAX_REF_FILE_BYTES => {
                                    match std::fs::read_to_string(&full)
                                        .ok()
                                        .map(|text| text.lines().count())
                                    {
                                        Some(n) => {
                                            counts.insert(path.clone(), Some(n));
                                        }
                                        None => {
                                            missing.insert(path.clone());
                                        }
                                    }
                                }
                                Ok(_) => {
                                    counts.insert(path.clone(), None);
                                }
                                Err(_) => {
                                    missing.insert(path.clone());
                                }
                            }
                        }
                        if missing.contains(&path) {
                            return Some(format!(
                                "总结引用了不存在的文件 `{token}`；\
                                 请只引用本轮工具结果中出现过且真实存在的文件与行号。"
                            ));
                        }
                        if counts
                            .get(&path)
                            .copied()
                            .flatten()
                            .is_some_and(|n| line > n)
                        {
                            return Some(format!(
                                "总结引用的文件行号越界 `{token}`；\
                                 请只引用本轮工具结果中出现过且真实存在的文件与行号。"
                            ));
                        }
                    }
                    i += rel + 2;
                    continue;
                }
            }
            i += 1;
        }

        // 未验证猜测：只在「同一句里既含猜测词又含完成断言」时拦截。
        // 仅凭「可能是」就拦会误伤正常的方案讨论（如"选项 B 可能更合适"）。
        let speculative = [
            "可能是",
            "也许是",
            "大概是",
            "推测",
            "估计是",
            "probably",
            "might be",
        ];
        let completion = [
            "已完成",
            "已确认",
            "已修复",
            "已验证",
            "已通过",
            "已实现",
            "已改",
            "完成依据",
            "done",
            "completed",
            "passed",
        ];
        let speculation_as_conclusion = content
            .split(['。', '！', '？', '；', '\n', '.', '!', '?', ';'])
            .any(|sentence| {
                let s = sentence.to_lowercase();
                speculative.iter().any(|p| s.contains(p))
                    && completion.iter().any(|p| s.contains(p))
            });
        if speculation_as_conclusion {
            return Some(
                "总结里用「可能是…」这类未验证猜测支撑了完成结论。\
                 请把猜测改成一次可执行的确认动作，或明确标注为未验证假设。"
                    .to_string(),
            );
        }
        None
    }

    /// 从反引号片段里拆出 `path.ext:NN`（或 `NN-MM`），非代码路径返回 None。
    fn split_file_line_ref(token: &str) -> Option<(String, usize)> {
        const EXTS: &[&str] = &[
            "rs", "ts", "tsx", "js", "jsx", "json", "toml", "md", "yml", "yaml", "py", "go",
            "java", "c", "cpp", "h", "sh", "ps1",
        ];
        let colon = token.rfind(':')?;
        let (path, rest) = token.split_at(colon);
        if path.is_empty() || !path.contains('.') {
            return None;
        }
        if !EXTS.contains(&path.rsplit('.').next()?) {
            return None;
        }
        let line = rest[1..].split('-').next()?.parse::<usize>().ok()?;
        (line > 0).then_some((path.to_string(), line))
    }

    pub(super) fn find_original_user_request(&self) -> Option<String> {
        // 优先权威目标：消息历史里的首条 user 消息可能是 few-shot 示例或注入的
        // 项目上下文（含"创建/修改/测试"等词），会把纯问答任务误判成"需要工具"，
        // 触发无意义的续写循环。`effective_task_goal` 已在入口捕获真实任务，
        // 仅在其为空（旧会话恢复等）时回退扫描历史并跳过注入消息。
        let goal = self.effective_task_goal();
        if goal.is_empty() {
            None
        } else {
            Some(goal)
        }
    }

    /// 用户目标是否包含「必须落盘修改」的强写意图。
    ///
    /// 与 [`Self::request_needs_tools`] 有意区分：后者包含「检查/分析/测试」等
    /// 只读动作，用于「完全没调工具」的粗判；本函数只认会改变文件的动词，
    /// 供规则 3.7 判断「本轮没改文件 + 只给方案就收尾」是否属于未完成。
    pub(super) fn goal_has_write_intent(goal: &str) -> bool {
        const WRITE_INTENT: &[&str] = &[
            "修改",
            "实现",
            "添加",
            "新增",
            "移除",
            "删除",
            "重构",
            "修复",
            "更新",
            "改造",
            "替换",
            "落地",
            "落实",
            "编写",
            "创建",
            "写入",
            "改成",
            "改为",
            "换成",
            "修正",
            "纠正",
            "应该是输出",
            "应该输出",
            "应该改成",
            "应该改为",
            "应改成",
            "应改为",
            "加上",
            "去掉",
            "implement",
            "modify",
            "refactor",
            "rewrite",
            "remove",
            "delete",
            "update",
        ];
        let lower = goal.to_lowercase();
        WRITE_INTENT.iter().any(|k| lower.contains(k))
    }

    /// 收尾是否呈现「只交付方案/结论，下一步再动手」的形态。
    ///
    /// 这些短语本身不是完成信号，反而说明模型把修改推到了「下一步」。仅在
    /// 目标含写意图且本轮没有任何成功写操作时才据此拦截（规则 3.7）。
    pub(super) fn looks_like_plan_only_stop(content: &str) -> bool {
        const PLAN_ONLY: &[&str] = &[
            "未改动文件",
            "未修改文件",
            "没有改动文件",
            "没有修改文件",
            "未修改任何文件",
            "没有修改任何文件",
            "尚未修改",
            "还未修改",
            "暂未修改",
            "未开始修改",
            "尚未开始修改",
            "还未开始修改",
            "仅给出方案",
            "只给出方案",
            "仅提供方案",
            "只提供方案",
            "仅给出结论",
            "只给出结论",
            "下一步执行",
            "下一步再执行",
            "接下来执行",
            "下一步开始修改",
            "准备开始修改",
            "即将开始修改",
            "先交付结论",
            "先给结论",
        ];
        let lower = content.to_lowercase();
        PLAN_ONLY.iter().any(|k| lower.contains(k))
    }

    /// 检查用户请求是否需要工具操作
    ///
    /// 通过关键词匹配判断：如果请求包含动作动词（创建/修改/删除/运行等），
    /// 则判定为需要工具操作。
    pub(super) fn request_needs_tools(request: &str) -> bool {
        let request_lower = request.to_lowercase();
        let action_keywords = [
            "创建",
            "修改",
            "删除",
            "运行",
            "执行",
            "安装",
            "配置",
            "实现",
            "添加",
            "移除",
            "重构",
            "测试",
            "部署",
            "构建",
            "修复",
            "更新",
            "检查",
            "分析",
            "create",
            "modify",
            "delete",
            "run",
            "execute",
            "install",
            "configure",
            "implement",
            "add",
            "remove",
            "refactor",
            "test",
            "deploy",
            "build",
            "fix",
            "update",
            "check",
            "analyze",
        ];
        action_keywords.iter().any(|k| request_lower.contains(k))
    }

    /// 若工具执行结果携带后台 ID，把「等它跑完」登记为**异步工具任务**。
    ///
    /// 被"前台超时/空闲超时自动转后台"（见 executor/）的 `run_command` 返回
    /// `background_id=Some(id)`。这里把后台看护登记成异步工具任务：
    /// 每 60s 轮询后台进程输出，有进展重置计数继续等；连续 60 次（60×60s）无
    /// 任何进展则 kill 进程树，并把失败原因作为该次 run_command 的 tool_result
    /// 回填到聊天记录（不发整轮错误事件）。进程结束时，把「退出码 +
    /// 输出尾部」**回填到该次调用的 tool_result** —— v1.0.446 之前这段结果
    /// 只进 GUI 事件，模型永远不知道后台命令成功还是失败（注册表里自 v1.0.439
    /// 起已无任何可查询后台输出的工具，结论根本无处可取）。
    ///
    /// 登记为 `blocking = false`：后台命令可能是长期服务（dev server 之类），
    /// 不能因为它没退出就卡住整轮收尾；只要在收尾前跑完，结果照样回填。
    /// 同一 id 只在同一 agent 运行期内 watch 一次。
    pub(super) fn maybe_spawn_background_watch(
        &mut self,
        tc: &ToolCall,
        exec_result: &mut sinocode_tools::types::ToolExecutionResult,
    ) {
        let Some(bg_id) = exec_result.background_id else {
            return;
        };
        if !self.watched_backgrounds.insert(bg_id) {
            // 已在看护中，跳过避免重复 spawn
            return;
        }
        let executor = self.executor.clone();
        let event_tx = self.event_tx.clone();
        let session_id = self.session_id.clone();
        let command = exec_result
            .content
            .as_deref()
            .unwrap_or("")
            .lines()
            .find(|l| l.starts_with("命令:"))
            .map(|l| l.trim_start_matches("命令:").trim().to_string())
            .unwrap_or_else(|| format!("后台命令 #{}", bg_id));
        // 回归修复：不再用启动回执文本长度当输出基线——那是另一路度量，
        // 会让心跳型长任务的输出永远追不上虚高基线而被误杀。首次检查以真实
        // stdout/stderr 缓冲长度建立基线（见 judge_output_progress）。
        let label = format!("后台命令 #{}", bg_id);
        self.register_async_tool(
            crate::async_tool::AsyncTaskMeta {
                call_id: tc.id.clone(),
                tool_name: tc.function.name.clone(),
                label: label.clone(),
                max_wait_secs: crate::async_tool::ASYNC_TOOL_MAX_WAIT_SECS,
                total: 0,
                blocking: false,
            },
            Self::watch_background_process(executor, event_tx, session_id, bg_id, command),
        );
        // 标记本次调用为异步：占位结果先落地，真实结果由看护完成时回填。
        exec_result.async_pending = Some(sinocode_tools::types::AsyncPending {
            task_id: bg_id.to_string(),
            label,
            max_wait_secs: 0,
        });
    }

    /// 后台进程看护轮询任务（每 60 秒）。
    ///
    /// - 进程自然完成（`running=false`）→ 发事件告知 GUI 结束与退出码，不再看护。
    /// - 输出有增长（`len > last_output_len`）→ 有进展，重置静默计数，继续轮询。
    ///   首次检查以**真实** stdout/stderr 缓冲长度建立基线（见 `judge_output_progress`），
    ///   而不是启动回执文本长度——两者度量对象不同，用后者会造成虚高基线误杀。
    /// - 输出被显式重定向到文件（如 `> x.log 2>&1`）时，捕获缓冲恒为 0，
    ///   改用该文件的字节数作为补充进展信号（见 `redirected_output_path`），
    ///   否则发版/构建类命令会被必然误判。
    /// - 连续 60 次检查（60×60s = 60 分钟）无任何输出增长且进程仍存活 → `kill_background_process`
    ///   终止进程树，把失败原因以普通 tool_result 回填进聊天记录，退出。
    /// - 后台 id 已不存在 / executor 释放 → 退出。
    ///
    /// v1.0.445：轮询间隔 120s → 60s，静默容忍 5 → 10（总时长仍约 10 分钟）。
    /// 本次：静默容忍 10 → 60（10 分钟 → 60 分钟），并为输出重定向命令
    /// 补上文件字节数这一进展信号，消除「重定向导致必误杀」。
    pub(super) async fn watch_background_process(
        executor: Arc<ToolExecutor>,
        event_tx: mpsc::Sender<AgentStreamEvent>,
        session_id: Option<String>,
        bg_id: u64,
        command: String,
    ) -> crate::async_tool::AsyncToolOutcome {
        let watch_started = std::time::Instant::now();
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            BACKGROUND_WATCH_POLL_INTERVAL_SECS,
        ));
        // 首次 tick 立即触发一次初始检查
        interval.tick().await;
        // None = 尚未建立基线。首次检查必须用真实输出长度建立基线，
        // 不用启动回执文本长度（那是另一个度量，虚高基线会误杀心跳任务）。
        let mut last_output_len: Option<usize> = None;
        let mut silent_checks = 0u32;

        loop {
            interval.tick().await;
            let info = executor.check_background_process(bg_id).await;
            let info = match info {
                Ok(info) => info,
                Err(_) => {
                    // 后台 id 已不存在（已清理/被外部 kill），无需再看护
                    tracing::debug!("后台看护：后台进程 {} 已不存在，退出看护", bg_id);
                    return crate::async_tool::AsyncToolOutcome::failure(format!(
                        "后台进程 #{} 已不存在（已被清理或被外部终止）",
                        bg_id
                    ))
                    .with_elapsed_ms(watch_started.elapsed().as_millis() as u64);
                }
            };

            if !info.running {
                // v1.0.445：进程结束，主动把结果（退出码 + 尾部输出）推给用户，
                // 而不是静默退出让用户无从判断命令成功还是失败。
                let tail: String = {
                    let mut s = info.stdout.clone();
                    s.push_str(&info.stderr);
                    if s.chars().count() > 2000 {
                        let skipped = s.chars().count() - 2000;
                        format!("...[前 {} 字符省略]\n{}", skipped, {
                            let idx = s.char_indices().nth(skipped).map(|(i, _)| i).unwrap_or(0);
                            &s[idx..]
                        })
                    } else {
                        s
                    }
                };
                let msg = match info.exit_code {
                    Some(0) => format!(
                        "后台命令\"{}\"已执行完成（退出码 0）。\n[输出尾部]\n{}",
                        command, tail
                    ),
                    Some(code) => format!(
                        "后台命令\"{}\"已结束，但退出码非 0（{}）。\n[输出尾部]\n{}",
                        command, code, tail
                    ),
                    None => format!(
                        "后台命令\"{}\"已结束（未取到退出码，可能被系统回收）。\n[输出尾部]\n{}",
                        command, tail
                    ),
                };
                // v1.0.467：区分成功与失败的事件语义。此前无论退出码 0（成功）还是
                // 非 0，一律发 Warning + publish_error —— 成功提示被前端染成黄色、
                // 又走了 error 总线，观感像"出问题了需介入"。改为：退出码 0 发 System
                // （中性灰，前端以信息框展示，不用警告色）；仅非 0 / 取不到退出码才
                // 走 Warning + publish_error 的警示通路。
                if info.exit_code == Some(0) {
                    let _ = event_tx.send(AgentStreamEvent::System(msg.clone())).await;
                } else {
                    let _ = event_tx.send(AgentStreamEvent::Warning(msg.clone())).await;
                    if let Some(sid) = session_id.as_deref() {
                        crate::event_bus::publish_error(sid, "background_watchdog", &msg);
                    }
                }
                tracing::info!(
                    "后台看护：进程 {} 已结束（exit={:?}）",
                    bg_id,
                    info.exit_code
                );
                // v1.0.446：结果回填给模型（此前只进 GUI，模型无从得知成败）
                let outcome = match info.exit_code {
                    Some(0) => crate::async_tool::AsyncToolOutcome::success(msg),
                    _ => crate::async_tool::AsyncToolOutcome::failure(msg),
                };
                return outcome.with_elapsed_ms(watch_started.elapsed().as_millis() as u64);
            }

            // 显式重定向的输出不在捕获缓冲里（恒为 0），用目标文件字节数补上，
            // 否则心跳/发版类命令会被必然误判卡死。路径相对时按后台进程 cwd 解析。
            let redirect_path = redirected_output_path(&info.command).map(|p| {
                let path = std::path::PathBuf::from(p);
                if path.is_absolute() {
                    path
                } else {
                    std::path::PathBuf::from(&info.cwd).join(path)
                }
            });
            let redirected_len = match redirect_path {
                Some(path) => tokio::fs::metadata(path)
                    .await
                    .map(|m| m.len() as usize)
                    .unwrap_or(0),
                None => 0,
            };
            let current_len = info
                .stdout
                .len()
                .saturating_add(info.stderr.len())
                .saturating_add(redirected_len);
            if judge_output_progress(&mut last_output_len, current_len) {
                silent_checks = 0;
                tracing::info!(
                    "后台看护：进程 {} 输出有进展，重置静默计数（len={}）",
                    bg_id,
                    current_len
                );
                continue;
            }

            silent_checks += 1;
            if background_watchdog_silent_limit_reached(silent_checks) {
                // 连续 60×60s 无进展：判定卡死，kill。
                //
                // 这里**不发**整轮错误事件、也不往错误总线发布：那会把
                // 「某条后台命令被终止」误表现为整轮推理失败——前端收到 error
                // 会设置 interruptReason，在输入框上方渲染粗体黄字横幅，且该
                // 提示不落在会话记录里。它只是这一次 run_command 失败，由下方
                // 的失败 outcome 正常回填成 tool_result 即可。
                let msg = format!(
                    "后台命令\"{}\"连续 {} 次（约 {} 分钟）检查无任何新输出，判定为卡死，已自动终止。",
                    command,
                    BACKGROUND_WATCH_MAX_SILENT_CHECKS,
                    BACKGROUND_WATCH_MAX_SILENT_CHECKS as u64
                        * BACKGROUND_WATCH_POLL_INTERVAL_SECS
                        / 60
                );
                let _ = executor.kill_background_process(bg_id).await;
                tracing::warn!(
                    "后台看护：进程 {} 连续 {} 次无进展，已 kill\n{}",
                    bg_id,
                    BACKGROUND_WATCH_MAX_SILENT_CHECKS,
                    msg
                );
                return crate::async_tool::AsyncToolOutcome::failure(msg)
                    .with_elapsed_ms(watch_started.elapsed().as_millis() as u64);
            }
            tracing::debug!(
                "后台看护：进程 {} 第 {} 次检查无新输出（len={}），继续观察",
                bg_id,
                silent_checks,
                current_len
            );
        }
    }
}
