// =============================================================================
// SinoCode Core - Agent Loop: 主循环
// =============================================================================

use super::*;

impl AgentLoop {
    // =========================================================================
    // 核心 run 方法
    // =========================================================================

    /// 迭代边界消费软中断队列（QueuedMessages steering）。
    ///
    /// 用户在 Agent 运行期间发送的补充消息（`queue_user_steer` → `SoftInterruptSource::UserMessage`）
    /// 会在每个迭代开始前被取出并注入为一条 user 消息，让模型在新一轮推理中看到并回应；
    /// 非用户来源（如系统通知）仍以 system 消息注入，保持与既有 G14 后置注入一致。
    pub(super) async fn drain_steering_queue(&mut self) {
        // 优先处理手动压缩请求（@compact 软中断），其余补充消息再按来源注入
        if let Err(e) = self.handle_manual_compact().await {
            warn!("ManualCompact 处理失败: {}", e);
        }
        let Some(sid) = self.session_id.as_deref() else {
            return;
        };
        // goal-round 续轮不消费用户插话：用户输入优先于目标驱动，队列
        // 留给下一用户轮次注入（权威也随真实用户输入恢复 DirectHuman）。
        // 不取走条目（不进 in-flight），崩溃恢复语义不变。
        if self.goal_turn_authority == super::goal_lifecycle::GoalAuthority::GoalRound {
            if crate::soft_interrupt::pending_count(sid) > 0 {
                info!("goal-round 让路：用户插话留待下一用户轮次注入");
            }
            return;
        }
        let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(sid);
        self.inject_soft_interrupts(interrupts);
    }

    /// 把 timed ask_user 超时后的**迟到回答**注入对话。
    ///
    /// DSH 把超时问题标为 `continued`，用户稍后回答时由投影把答案并入消息。
    /// 这里用 AgentLoop 内状态 + 用户输入 channel 实现同一效果：问题只在
    /// 本进程会话内保持可回答；重启后不恢复（见 §边界）。
    pub(super) fn drain_late_user_answers(&mut self) {
        let Some(call_id) = self.pending_timed_question.clone() else {
            return;
        };
        let Some(rx) = self.user_input_rx.as_mut() else {
            self.pending_timed_question = None;
            return;
        };
        let mut answers = Vec::new();
        for _ in 0..8 {
            match rx.try_recv() {
                Ok(answer) if !answer.trim().is_empty() => answers.push(answer.trim().to_string()),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if answers.is_empty() {
            return;
        }
        info!(
            "timed ask_user 收到迟到回答 {} 条: {}",
            answers.len(),
            call_id
        );
        for answer in &answers {
            let _ = self.event_tx.try_send(AgentStreamEvent::User {
                content: answer.clone(),
                images: Vec::new(),
                created_at: Some(chrono::Utc::now()),
            });
        }
        let joined = answers.join("\n");
        self.messages.push(ChatMessage::user(format!(
            "[用户对之前超时的问题（call_id={call_id}）的迟到回答]\n{joined}\n\
             [指令] 这是用户对该问题的补充回答，请据此继续处理，不要重复提问。"
        )));
        self.pending_timed_question = None;
    }

    /// 将软中断（含 QueuedMessages steering 补充消息）统一注入为对话消息。
    ///
    /// 用户来源（UserMessage）以 `role: user` 注入，让模型把补充信息当作新一轮用户指令来回应；
    /// 其他来源（系统通知等）以 `role: system` 注入。G14 后置注入与迭代边界的
    /// `drain_steering_queue` 共用本方法，保证注入语义一致。
    pub(super) fn inject_soft_interrupts(
        &mut self,
        interrupts: Vec<crate::soft_interrupt::SoftInterrupt>,
    ) {
        if interrupts.is_empty() {
            return;
        }
        let Some(msg) = crate::soft_interrupt::format_injected_message(&interrupts) else {
            // 无可注入正文：直接结算，避免条目卡在 in-flight 直到进程重启
            if let Some(sid) = self.session_id.clone() {
                crate::soft_interrupt::settle_taken(&sid, &interrupts, &[]);
            }
            return;
        };
        let all_user = interrupts
            .iter()
            .all(|i| i.source == crate::soft_interrupt::SoftInterruptSource::UserMessage);
        info!(
            "QueuedMessages: 注入补充消息 {} 条（user_role={}）",
            interrupts.len(),
            all_user
        );
        if all_user {
            // R-插话-004：为每条插话 emit 一个 User 流事件（原始正文，不含注入包装文本），
            // 使插话气泡进入会话事件流。此前注入只改 messages、不产生事件，
            // 会话重载/回放时插话从界面消失。前端 appendEvents 会对乐观插话气泡
            // （无 timestamp）就地回填时间戳合并，不会产生重复气泡。
            for it in &interrupts {
                let _ = self.event_tx.try_send(AgentStreamEvent::User {
                    content: it.content.clone(),
                    images: Vec::new(),
                    created_at: Some(chrono::Utc::now()),
                });
            }
            // 用户插话是新的用户输入：更新 last_user_input，使基于用户意图的判定
            // （如 is_verification_task）能识别插话内容，而非停留在上一轮原始任务。
            // 否则用户插话「验证一下 X」后，验证型完成判据仍按旧任务判定，判据不生效。
            self.last_user_input = Some(
                interrupts
                    .iter()
                    .map(|i| i.content.clone())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            // 插话属于新的用户输入：允许再派发一次 UserPromptSubmit Hook。
            self.user_prompt_hook_fired = false;
            // 用户插话（纠偏/补充）统一以 user role 注入，并内嵌一条明确指令，
            // 让弱模型把这条 user 消息识别为"用户新指令"并立即回应，而非沿惯性收尾。
            // 单条 user 消息自包含（正文 + 指令 + 兜底），不再拆出独立 system 消息
            // 或 <system-reminder> 标签——消除"跨 role 未闭合 XML 片段泄露到正文"
            // 的风险，同时让提醒语义集中在 user 指令层（最贴近用户视角，模型最易遵从）。
            let text = msg.to_string()
                + "\n[指令] 你刚收到上述用户插话。请优先处理并明确回应；"
                + "若需调整行为立即调整。回应后继续完成原有未结束任务，"
                + "不要因插话丢失进度，也不要直接结束本轮任务。";
            // 用 `user_injected` 而非 `user`：这条消息的正文是**给模型看的协议文本**
            // （`[用户补充信息]` 包装 + 指令 + 兜底），不是用户敲的字。展示层
            // 若把它当真实用户输入渲染，用户会看到自己从未输入过的指令段落；
            // 计入展示下标还会让工具卡片的 `msg_index` 整体漂移。
            // 前端展示的原始插话走上面逐个 emit 的 `User` 事件；会话回放时
            // 展示层可用 `soft_interrupt::parse_injected_message` 还原原话。
            self.messages.push(ChatMessage::user_injected(&text));
        } else {
            self.messages.push(ChatMessage::system(&msg));
        }
        // 注入完成才确认结算：此后崩溃不再恢复这批条目，避免重复注入；
        // 注入前崩溃则由持久化快照（队列 ∪ in-flight）在下次启动时恢复。
        if let Some(sid) = self.session_id.clone() {
            crate::soft_interrupt::settle_taken(&sid, &interrupts, &[]);
        }
    }

    /// v1.0.456：判定最终回复是否为「压缩摘要回显」（纯函数，便于单测）。
    ///
    /// 回显特征：正文以压缩摘要标记开头（规则折叠的 `[历史消息摘要` 或
    /// LLM 压缩的 `[已压缩历史摘要]`）。命中即视为无效最终输出——摘要不是
    /// 给用户的任务报告，直接展示等于让用户看到内部上下文管理产物。
    pub(super) fn is_compaction_digest_echo(text: &str) -> bool {
        let t = text.trim_start();
        t.starts_with("[历史消息摘要") || t.starts_with("[已压缩历史摘要]")
    }

    /// 处理手动压缩（/compact）软中断。
    ///
    /// 取出队列中的 `ManualCompact` 中断，若存在则调用 `step_compact_with`
    /// 执行真实的上下文压缩（自动与手动统一走同一压缩路径），并把首个中断的
    /// content 作为用户自定义压缩指令传入。
    ///
    /// # 返回
    /// `Ok(true)` 表示本次执行了压缩；`Ok(false)` 表示队列中没有待压缩请求。
    /// §9-4：主循环收尾分支中取出尚未消费的“用户 follow-up”消息。
    ///
    /// 现有 `drain_steering_queue` 在每个迭代开始处理 steering；本节补的是
    /// “agent 本来要结束，但最后一条用户补充消息是在收尾期间到达”的场景。
    /// 这里只取 `UserMessage` 来源，避免把系统通知/工具建议混入 follow-up 语义。
    pub(super) async fn drain_follow_up_soft_interrupts(
        &self,
    ) -> Vec<crate::soft_interrupt::SoftInterrupt> {
        let Some(sid) = self.session_id.as_deref() else {
            return Vec::new();
        };
        // goal-round 续轮让路：用户补充消息不注入续轮，留待下一用户轮次
        //（与 drain_steering_queue 同一让路语义；外层驱动据此停止续轮）。
        if self.goal_turn_authority == super::goal_lifecycle::GoalAuthority::GoalRound {
            return Vec::new();
        }
        let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(sid);
        let user_follow_ups: Vec<crate::soft_interrupt::SoftInterrupt> = interrupts
            .iter()
            .filter(|i| i.source == crate::soft_interrupt::SoftInterruptSource::UserMessage)
            .cloned()
            .collect();
        if user_follow_ups.len() != interrupts.len() {
            // 非用户来源放回队列尾部（保留到下一个安全点），并从 in-flight 移除，
            // 否则持久化快照会同时包含队列与 in-flight 两份相同条目。
            let others: Vec<crate::soft_interrupt::SoftInterrupt> = interrupts
                .into_iter()
                .filter(|i| i.source != crate::soft_interrupt::SoftInterruptSource::UserMessage)
                .collect();
            crate::soft_interrupt::settle_taken(sid, &[], &others);
        }
        user_follow_ups
    }

    pub(super) async fn handle_manual_compact(&mut self) -> CoreResult<bool> {
        let Some(sid) = self.session_id.clone() else {
            return Ok(false);
        };
        let interrupts = crate::soft_interrupt::take_source_soft_interrupt(
            &sid,
            crate::soft_interrupt::SoftInterruptSource::ManualCompact,
        );
        if interrupts.is_empty() {
            return Ok(false);
        }
        let directives = interrupts
            .first()
            .map(|i| i.content.clone())
            .unwrap_or_default();
        info!(
            "ManualCompact: 手动压缩请求已到达，执行 step_compact (directives={})",
            directives.len()
        );
        self.step_compact_with(&directives).await?;
        // 压缩成功才算消费完成：失败时条目留在 in-flight，重启后可重试
        crate::soft_interrupt::settle_taken(&sid, &interrupts, &[]);
        Ok(true)
    }

    /// 判断用户消息是否为"纯继续"式短指令（无新需求）。
    ///
    /// 只有当消息很短且以继续/continue 等关键词开头时才算，避免误伤带具体需求的
    /// 消息（模型在用户给出新任务时仍按正常流程执行）。
    pub(super) fn is_bare_continue_message(msg: &str) -> bool {
        let t = msg.trim().to_lowercase();
        // 过长说明带了具体内容/路径，视为新需求而非纯继续
        if t.chars().count() > 16 {
            return false;
        }
        const KEYS: &[&str] = &[
            "继续",
            "接着",
            "再继续",
            "继续执行",
            "继续吧",
            "接着干",
            "continue",
            "go on",
            "go ahead",
            "keep going",
            "继续做",
        ];
        KEYS.iter().any(|k| t == *k || t.starts_with(k))
    }

    /// 判断一段文本是否为系统注入的提示（非用户真实指令）。
    ///
    /// v1.0.577：补齐两类注入前缀——`[系统提示：...]`（auto_continue_output 的
    /// 截断续写消息）与 `进度检查：`（旧版本以 user 角色入史的自适应守护提示，
    /// 存量会话恢复后仍会以 user 角色出现）。否则「继续」的目标回溯会把它们
    /// 当作最近一条用户指令注入「真正的用户目标任务」段。
    pub(super) fn is_agent_hint(text: &str) -> bool {
        let t = text.trim();
        // goal-round 驱动文本是本轮的权威来源（GoalRound），不是可跳过的
        // hint：is_agent_hint 必须返回 false，目标回溯才会停在续轮消息上。
        if t.starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX) {
            return false;
        }
        t.starts_with("（系统提示）")
            || t.starts_with("(系统提示)")
            || t.starts_with("[系统提示")
            || t.starts_with("进度检查：")
            // v1.0.577：其余引擎注入类 user 消息的文本特征——新数据由
            // ChatMessage::user_injected 的 name 标记承载，这里只兜历史存量
            // （标记上线之前的旧会话恢复后仍按文本识别）
            || t.starts_with("请继续当前任务")
            || t.starts_with("你已达到最大迭代次数")
            || t.starts_with("【Task Gate】")
            || t.starts_with("【Goal Gate】")
            || t.starts_with("[分支摘要]")
            // JSONL 导入投影的压缩摘要（session_entry_log.rs）：新数据带
            // agent-injected 标记，这里兜导入存量（标记上线前的旧导入会话）。
            || t.starts_with("[上下文压缩摘要]")
            // 确定性折叠摘要 / 文件读取记录汇总：新数据由 ChatMessage::user_injected
            // 的 name 标记承载（context/mod.rs 折叠点），这里兜历史存量——旧会话以
            // 普通 user 消息持久化、无标记，按文本前缀识别避免被渲染成用户输入
            // （与 context::budgets 的 COLLAPSED_SUMMARY_MARKER / META_SUMMARY_MARKER 同源）。
            || t.starts_with("[历史消息摘要: ")
            || t.starts_with("[文件读取记录汇总]")
            || t.starts_with("<prepare-next-turn-context>")
            || t.starts_with("[Text Loop Recovery]")
            // 压缩续行提醒（post_compaction_continue_reminder）：旧会话存量消息
            // 没有 agent-injected 标记，按文本前缀兜底，避免被渲染成用户输入。
            || t.starts_with("=== 原始用户任务目标 ===")
            || t.starts_with("<system-reminder>")
            || t.starts_with("[后台任务完成]")
            || t.starts_with("[后台任务未完成即放弃]")
            || t.starts_with("[后台任务失败]")
            || t.starts_with("请继续执行任务")
            || t.starts_with("你前几次")
            || t.starts_with("你提到了要执行的操作")
            || t.starts_with("上次推理出错")
            || t.starts_with("上次推理超时")
            || t.starts_with("【系统纠正】")
            || t.starts_with("【最终纠正】")
            || t.starts_with("{\"pending\":true")
            || (t.starts_with('[') && t.contains("返回的图片（共"))
            || (t.starts_with('[') && t.contains("张图片，但当前模型"))
    }

    /// 向上回溯，找出"继续"背后真正的用户目标任务。
    ///
    /// 用户发"继续/继续任务/接着..."并非新指令，而是想继续完成最初的目标任务；
    /// 叠用多条"继续"时应逐层上溯，不能把"继续"本身当成目标。
    ///
    /// 优先级：消息历史中最近一条【非"继续"、非系统提示】的用户消息 > 会话使命记录的
    /// 原始目标 > 已捕获的非"继续" task_goal。
    pub(super) fn resolve_root_task_goal(&self) -> Option<String> {
        // 0. 运行时根目标优先（首条实质消息捕获，不受后续情绪消息污染）
        if let Some(root) = &self.root_goal {
            if !root.trim().is_empty() {
                return Some(root.trim().to_string());
            }
        }
        // 1. 向上扫描消息历史：跳过连续的"继续"式用户消息与系统提示，
        //    取最近一条带具体要求的用户指令作为真正目标。
        for m in self.messages.iter().rev() {
            if m.role == "user" {
                let t = m.content.as_text();
                // 新数据带 agent-injected 标记；旧会话没有标记时退回文本前缀识别。
                if m.is_user_injected() || Self::is_agent_hint(&t) {
                    continue;
                }
                // 情绪/元反馈不是目标（会话 B："你可真是太蠢了"）。
                if super::heuristics::is_meta_feedback_message(&t) {
                    continue;
                }
                // v1.0.577：会话存储口径的"续跑提示"（含标点/括号变体与
                // （系统提示）包装文本）同样不算目标——is_bare_continue_message
                // 只认 16 字以内的原文开头，拦不住被注入层加工过的消息。
                if crate::session_store::is_continuation_prompt(&t) {
                    continue;
                }
                if !Self::is_bare_continue_message(&t) {
                    // 返回值必须 trim：目标文本将嵌入「真正的用户目标任务」段，
                    // 带着前后空白注入会让模型看到歧义的段落边界
                    // （实测曾注入过 "\n\n继续"）。
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                    continue;
                }
                // 是"继续"→ 继续往上
            }
        }
        // 2. 会话使命记录的原始目标
        if let Some(sid) = &self.session_id {
            if let Some(mission) = crate::mission::get(sid) {
                let obj = mission.objective.trim().to_string();
                if !obj.is_empty() && !Self::is_bare_continue_message(&obj) {
                    return Some(obj);
                }
            }
        }
        // 3. 已捕获的非"继续" task_goal
        let tg = self.task_goal.trim().to_string();
        if !tg.is_empty() && !Self::is_bare_continue_message(&tg) {
            return Some(tg);
        }
        None
    }

    /// 针对"继续"指令，生成一条续做指令。
    ///
    /// 携带真正目标任务。语义定为「上一轮没真正达到要求，请继续推进」，
    /// 而不是「上一轮已完成，请复述总结」——用户主动发"继续"的场合，
    /// 绝大多数正是因为认为任务尚未按要求完成（v1.0.492 实机复盘：
    /// 旧实现只要历史里出现 `<summary-start>` 就判定已完成，于是指示模型
    /// 【不要再执行任何工具调用】，模型只能复述总结或反问用户，表现为
    /// "不记得前面的任务"）。
    ///
    /// 同时保留原护栏目的：提醒先复核现状、只补未完成部分，避免把已完成的
    /// 步骤从头重跑（曾导致 800+ 次冗余工具调用）。
    pub(super) fn continue_goal_directive(&self, real_goal: &str) -> Option<String> {
        Some(format!(
            "（系统提示）用户回复【继续】不是新指令，而是认为上一轮未真正达到要求，\
             要求你继续推进最初的目标任务。\n\
             === 真正的用户目标任务 ===\n{}\n===\n\
             判断标准是「目标是否实际达成并已验证」，而非「上一轮是否写过总结」——\
             总结可能只是宣称完成。\n\
             规则：\n\
             1. 先根据已有历史（含上一轮的工具调用与结果）确认推进到哪一步，只补未完成的部分；\
             不要从头重做已完成且与缺口无关的步骤，也不要反复调用同一个失败过的工具。\n\
             2. 缺失信息优先用工具查证（读文件/查日志/看产物现状），不要凭猜测下结论。\n\
             3. 若目标已达成并已验证：输出一句简短确认，并说明还能做什么。\n\
             4. 仅在目标本身无法从对话历史确定时才向用户提问；提问前先检索历史与会话记录。",
            real_goal
        ))
    }

    /// 把会话 Mission 同步到「当前用户轮次」。
    ///
    /// 旧实现只在会话首个 `run` 里创建 Mission（且之后永不更新），导致首轮任务
    /// 完成并提交后，后续每一轮仍把首轮 objective 注入系统提示。模型于是反复
    /// 输出「使命提醒指向旧的 XXX 任务（早已完成），当前实际工作是 XXX」，
    /// 被一个已经结束的任务持续拉回。
    ///
    /// 现在的语义：
    /// - 新的实质指令（非纯"继续"）→ `start_task` 替换目标并清理上个任务的检查点；
    /// - 纯"继续" → 保留当前目标（这是同一个任务的续跑），仅确保状态为活跃。
    ///
    /// 目标与 `task_goal` 使用同一截断口径，避免长粘贴/图片文本撑大系统提示。
    pub(super) fn sync_mission_for_turn(&self, user_message: &str) {
        let Some(sid) = &self.session_id else {
            return;
        };
        let objective = crate::task::types::truncate_task_goal(user_message);
        if objective.is_empty() {
            return;
        }
        if Self::is_bare_continue_message(user_message)
            || super::heuristics::is_meta_feedback_message(user_message)
        {
            // 续做同一任务 / 情绪反馈：保留原目标与检查点，
            // 不能把"继续"或"你可真是太蠢了"本身当成新目标。
            crate::mission::ensure_active(sid);
        } else {
            crate::mission::start_task(sid, objective);
        }
    }

    /// 运行 Agent 循环
    ///
    /// 驱动完整的 Agent 执行流程：
    /// 1. 接收用户消息
    /// 2. 构建 Prompt
    /// 3. 调用模型推理
    /// 4. 解析响应
    /// 5. 如果有工具调用则执行工具，然后回到步骤 2
    /// 6. 直到模型返回最终回复
    ///
    /// 在执行过程中，通过内部的事件 channel 发送流式事件，
    /// 外部消费者可通过 `subscribe()` 获取的接收器消费这些事件。
    ///
    /// # 参数
    /// - `user_message`: 用户输入的消息文本
    ///
    /// # 返回
    /// 最终输出与完整消息历史
    pub async fn run(
        mut self,
        user_message: String,
    ) -> CoreResult<(AgentOutput, Vec<ChatMessage>)> {
        self.run_turn(user_message).await
    }

    /// 引擎归一 B2：**可复用实例**的完整 FSM 入口（全 hooks + router + 审批 +
    /// 压缩 + 事件流），对标 `run()` 但借 `&mut self`，不消费引擎。
    ///
    /// 长生命周期宿主（REPL）此前只能用 `run_single`（扁平循环、只有 2 个 hook、
    /// 无 router/failover）；有了本方法即可与 GUI 共用同一条 `run_inner` 主循环，
    /// 又无需每轮重建 AgentLoop（避免 ~30 个 setter 的跨轮状态搬运）。
    /// `run()` 保留消费式签名给 GUI/evals，二者共用下面的任务图/事件收口。
    pub async fn run_turn(
        &mut self,
        mut user_message: String,
    ) -> CoreResult<(AgentOutput, Vec<ChatMessage>)> {
        // 跨轮目标恢复：GUI/TUI 每轮重建 AgentLoop，上一轮 create_goal 注册的
        // GoalCondition 只存在于历史里。此前只在目标工具入口恢复，导致下一轮
        // Goal Gate 收尾仲裁看不到目标（should_judge_stop 按 has_goal 判定）。
        // 在轮开头统一恢复一次（不覆盖宿主显式注册的状态），并把快照发给前端
        // ——GUI/TUI 的目标展示位据此在重建后立即恢复显示。
        self.ensure_goal_state_restored();
        if self.goal_condition().is_some() {
            self.emit_goal_updated();
        }
        // timed ask_user：若上一轮超时后用户又补了回答，先注入再开新回合。
        self.drain_late_user_answers();
        // A1 任务图接线：创建与收口**成对**放在最外层。
        //
        // 为何不散在主循环里：`run_inner` 有十余条提前退出路径（取消、总超时、
        // 无产出超时、卡死止损、低产出止损、推理失败、Idle 兜底、以及 `?` 提前
        // 返回……），逐条 emit 只要漏一处就留下永久 Running 的僵尸任务；而 GUI 与
        // CLI REPL 都走这里，漏点会被两条生产路径同时放大。
        // 因此：`Created` 在调用主体前发一次，`Outcome` 在结果返回后必定发一次，
        // 与 Pi「任何退出都必须产出终态」的不变式对齐。
        if let Some(sink) = self.task_event_sink.clone() {
            if let Some(task_id) = sink.allocate_task_id() {
                if let Some(record) = crate::task::types::new_agent_run_record(&task_id) {
                    let _ = sink.emit_event(
                        &task_id,
                        &crate::task::TaskEvent::Created {
                            record: Box::new(record),
                        },
                    );
                }
                self.current_task_id = Some(task_id);
            }
        }

        let sink = self.task_event_sink.clone();
        let task_id = self.current_task_id.clone();
        // `CancellationToken` 内部用 Arc，clone 共享同一取消状态：拿到的是
        // 返回时刻的实时值，而非启动时的快照。
        let cancel = self.cancellation_token.clone();

        // A1 任务图接线：checkpoint 事件边界。
        //
        // 动机（缺口 1）：`TaskEvent::Checkpoint` 此前只有回放/测试在消费，
        // 生产侧零 emit —— 面板上的任务只有「创建→终态」两头，中途的进度
        // 快照完全缺失，崩溃后也无法从 checkpoint 恢复。
        // 这里把「本次 run 的目标」作为首个 checkpoint 落盘（O(1)，不读摘要、
        // 不做 IO）。后续压缩/工具推进产生的 checkpoint 由主循环按需追加。
        if let Some((sink, task_id)) = sink.as_ref().zip(task_id.as_ref()) {
            let goal = crate::task::types::truncate_task_goal(&user_message);
            if !goal.is_empty() {
                let _ = sink.emit_event(
                    task_id,
                    &crate::task::TaskEvent::Checkpoint {
                        checkpoint: serde_json::json!({ "goal": goal }),
                    },
                );
            }
        }

        // A1 任务图接线：用户取消时补一条 `AbortRequested`。
        //
        // 为什么在这里发：取消可能发生在 `run_inner` 的任意 await 点，
        // 逐点 emit 会漏；而「取消标记已置位」是外层唯一可靠判据。
        // `AbortRequested` 只置标志、不改状态（终态仍由下面的 `Outcome` 收口），
        // 因此不会与 `Terminal` 迁移冲突。
        let abort_requested = cancel.is_cancelled();

        // 引擎归一 B0：按需在终态回灌权威历史（供 TUI/Server 这类「展示级 +
        // 权威级双副本」前端整体替换）。event_tx 必须在 run_inner 消费 self
        // 之前克隆出来；放在外层统一发一次，覆盖正常/错误/取消等全部退出路径，
        // 不逐分支漏发。默认关闭，见 AgentLoopConfig.emit_messages_synced。
        let sync_tx = self
            .config
            .emit_messages_synced
            .then(|| self.event_tx.clone());

        // goal-round 自动续轮驱动（对标 DSH goal driver）：一轮正常收尾后，
        // 若显式目标仍 Active 且宿主开启了 auto_continue，注入续轮消息再跑
        // 一轮。收口放在最外层：run_inner 的十余条退出路径不必逐条感知续轮，
        // 三端（GUI run / REPL·TUI·headless run_turn）共用同一驱动。
        let mut result;
        loop {
            result = self.run_inner(user_message).await;
            let finished_normally = !self.cancellation_token.is_cancelled()
                && matches!(&result, Ok((AgentOutput::Text(_), _)));
            if !finished_normally {
                break;
            }
            // 用户在飞行中排队的补充消息优先于目标驱动：让出本次续轮，
            // 队列留给下一用户轮次由宿主正常投递（不丢消息、不抢权威）。
            // 续轮的收尾兜底不消费插话（见 Responding 分支），队列在此仍非空。
            if self
                .session_id
                .as_deref()
                .is_some_and(|sid| crate::soft_interrupt::pending_count(sid) > 0)
            {
                info!("goal-round 让路：存在待处理的用户补充消息，停止续轮");
                break;
            }
            match super::goal_lifecycle::plan_goal_round(
                self.goal_condition(),
                self.cancellation_token.is_cancelled(),
            ) {
                super::goal_lifecycle::GoalRoundDecision::Continue { updated, message } => {
                    info!(
                        "goal-round 自动续轮 {}/{}（目标：{}）",
                        updated.rounds_started,
                        updated
                            .max_goal_rounds
                            .unwrap_or(super::goal_lifecycle::DEFAULT_MAX_GOAL_ROUNDS),
                        updated.description
                    );
                    self.set_goal_condition(updated);
                    self.emit_goal_updated();
                    self.goal_turn_authority = super::goal_lifecycle::GoalAuthority::GoalRound;
                    user_message = message;
                }
                super::goal_lifecycle::GoalRoundDecision::LimitReached(blocked) => {
                    warn!(
                        "goal-round 达到续轮上限，目标置 Blocked(round-limit)：{}",
                        blocked.description
                    );
                    self.set_goal_condition(blocked);
                    self.emit_goal_updated();
                    break;
                }
                super::goal_lifecycle::GoalRoundDecision::Stop => break,
            }
        }

        if let (Some(tx), Ok((_, messages))) = (sync_tx.as_ref(), &result) {
            // 压缩归档由 core 在 CompactionPerformed 事件里直接透传；这里
            // 不再重复搬运，避免 TUI 与 GUI/headless 同时收到两份归档。
            let _ = tx.try_send(AgentStreamEvent::MessagesSynced {
                messages: messages.clone(),
                archived: Vec::new(),
            });
        }

        if let (Some(sink), Some(task_id)) = (sink, task_id) {
            if abort_requested || cancel.is_cancelled() {
                let _ = sink.emit_event(
                    &task_id,
                    &crate::task::TaskEvent::AbortRequested {
                        reason: Some("用户取消".to_string()),
                    },
                );
            }
            let outcome = if cancel.is_cancelled() {
                // 取消退出可能返 `Error`（取消分支）也可能返 `Text`（带提示文案的
                // 软退出），统一按中止收口，不按输出类型判。
                let msg = match &result {
                    Ok((AgentOutput::Error(m), _)) => m.clone(),
                    Err(e) => e.to_string(),
                    _ => "推理已被用户取消".to_string(),
                };
                crate::task::TaskOutcome::aborted(msg)
            } else {
                match &result {
                    Ok((AgentOutput::Error(m), _)) => crate::task::TaskOutcome::failed(m.clone()),
                    Err(e) => crate::task::TaskOutcome::failed(e.to_string()),
                    Ok(_) => crate::task::TaskOutcome::completed(),
                }
            };
            let _ = sink.emit_event(&task_id, &crate::task::TaskEvent::Outcome { outcome });
        }

        result
    }

    /// `run` / `run_turn` 共用的主体（历史上就是 `run`）：创建/收口已上提到外层。
    ///
    /// 引擎归一 B2：改为 `&mut self`，使长生命周期宿主（REPL）可以用
    /// `run_turn()` 跑完整 FSM（全 hooks + router + 审批 + 压缩）而不必消费引擎。
    /// 各退出点由 `mem::take` 改为 `clone()`——返回历史不再抽空内部消息，
    /// 下一轮可继续复用同一实例。
    async fn run_inner(
        &mut self,
        user_message: String,
    ) -> CoreResult<(AgentOutput, Vec<ChatMessage>)> {
        info!("Agent Loop 开始运行，用户消息: {:?}", user_message);
        // 权威必须跟随本次真实驱动消息，不能沿用上一次自动续轮留下的
        // GoalRound。否则长生命周期引擎在新用户轮开头仍会拒绝消费插话队列，
        // 直到模型碰巧调用目标工具才恢复 DirectHuman，可能整轮漏答用户补充。
        self.goal_turn_authority = if user_message
            .trim_start()
            .starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX)
        {
            super::goal_lifecycle::GoalAuthority::GoalRound
        } else {
            super::goal_lifecycle::GoalAuthority::DirectHuman
        };

        // R24-FIX(会话隔离)：每个新任务开始前清除遗留的 checkpoint.md。
        // checkpoint.md 记录的是"上次任务/上次会话压缩时"的进度摘要，跨任务持久残留。
        // 若不清除，step_build_prompt 每次都会把旧任务的压缩总结（如数小时前的 readme
        // 修改）随 build_rebuild_context 注入系统提示，模型会误把旧总结当成当前任务的
        // 完成总结——这正是用户报告的"压缩后立即结束并输出无关旧总结"的根源之一。
        // 清除后 checkpoint 只承载"本次任务内"的压缩信息（同一次 run 中压缩时重新写入）。
        if let Some(ref cp_manager) = self.memory_checkpoint {
            if let Err(e) = cp_manager.clear_checkpoint() {
                warn!("清除遗留 checkpoint 失败（忽略，下次压缩时会覆盖）: {}", e);
            }
        }
        // 与新任务同时复位注入指纹：本次 run 的 checkpoint 只从压缩时刻重新写入，
        // 旧指纹若保留会让「内容恰好相同」的新 checkpoint 被误判为已投递。
        self.last_injected_checkpoint_fingerprint = None;

        // G16: 防休眠守卫
        // 在自主循环模式（max_iterations > 1）下，启动防休眠守卫防止系统休眠。
        // RAII guard 在 run 方法返回时自动释放 inhibit 锁。
        // 短任务（单轮问答）不需要防休眠，避免不必要的资源占用。
        // R16-DEEP-034: 用 chars().take() 代替字节切片，避免多字节字符（中文）边界 panic
        let truncated_msg: String = user_message.chars().take(80).collect();
        let _power_guard = PowerInhibitGuard::maybe_start(
            self.config.max_iterations > 1,
            format!("SinoCode 自主任务: {}", truncated_msg),
        );

        // G7: 发布会话开始事件到 Event Bus
        if let Some(sid) = &self.session_id {
            crate::event_bus::publish_session_started(sid);
        }

        // R10-DEEP-009 + R31-FIX: Mission 跟随「当前任务」，而不是会话首条消息。
        // 旧实现仅在 Mission 不存在时用首条用户消息创建，之后所有轮次都保留该
        // objective。首轮任务完成后，模型仍被逐轮提醒它，出现
        // 「使命提醒指向旧任务（早已完成）……当前实际工作是……」的反复干扰。
        // 现在每个用户轮次都同步目标：新任务替换、纯"继续"保留。
        // goal-round 续轮不是新任务：使命目标保持原样（续跑语义）。
        if user_message.starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX) {
            if let Some(sid) = &self.session_id {
                crate::mission::ensure_active(sid);
            }
        } else {
            self.sync_mission_for_turn(&user_message);
        }

        // 注册当前 turn 的取消令牌
        //
        // 注册后，外部 `stop_inference` 命令可通过 `cancel_session(session_id)`
        // 即时取消飞行中的推理，无需获取 agent 锁。
        // guard 在 run 方法返回时自动 drop，从注册表移除该 turn。
        let _turn_guard = self.session_id.as_ref().map(|sid| {
            crate::turn_cancel_registry::register_active_turn(sid, self.cancellation_token.clone())
        });

        // 重置停止提醒标志（每次新对话轮次允许再次注入）
        self.stop_reminder_injected = false;
        // 重复调用自纠偏提示按 run 计次：新用户输入后，上一次的重复串已被
        // `recent_tool_signatures.clear()` 打断（对齐 ZCode「新用户输入重置 streak」），
        // 提示配额也应同步归零，不能把用户显式续跑后的再次尝试当成同一轮。
        self.repeat_tool_advisory_count = 0;
        // 占位熔断的连续计数同理按 run 计：新用户输入打断占位串。
        self.placeholder_round_streak = 0;

        // 重置分类系统的重试计数器（新对话轮次开始）
        self.state.think_only_retries = 0;
        self.state.invalid_retries = 0;
        self.state.text_tool_call_retries = 0;
        self.state.failed_retries = 0;
        // 重置 Goal Gate 反应计数器（新对话轮次开始）
        self.state.goal_gate_react_count = 0;
        // 重置任务级重试计数器（新对话轮次开始）
        self.state.task_retry_count = 0;
        // 重置 Task Gate 反应计数器（新对话轮次开始）
        self.state.task_gate_react_count = 0;
        // 重置 Text Loop / N-gram 恢复计数器（新对话轮次开始）
        self.state.text_loop_recovery_count = 0;
        self.state.text_ngram_recovery_count = 0;
        // 重置 JS 泄漏恢复计数器（新对话轮次开始，v1.0.384）
        self.state.js_leak_recovery_count = 0;
        // 重置输出异常恢复计数器（新对话轮次开始，v1.0.388）
        self.state.output_anomaly_recovery_count = 0;
        // 引擎归一 B5 全量复查：`run_turn` 可复用同一实例（REPL/rpc/headless），
        // 但下面这些 FSM 护栏原本只在 `run()`（消费 self、每轮新实例）里天然归零。
        // 不重置会让 `state.iteration` 跨用户轮次累加：累计达到 max_iterations 后，
        // 每个新回合第一轮就触发「收尾提示 / 达到最大迭代次数 Error」，引擎永久报废。
        // 保留累计统计（total_* / tool_call_count / task_steps / hook_manager /
        // circuit_breaker），只清**每轮**判定状态。
        self.state.iteration = 0;
        self.state.max_iterations_nudge_injected = false;
        self.state.consecutive_compactions = 0;
        self.state.compaction_tolerance_remaining = 0;
        self.state.compaction_no_reduction = false;
        self.state.loop_detection_count = 0;
        self.state.recent_tool_signatures.clear();
        self.state.failed_approaches.clear();
        self.state.consecutive_tool_failures = 0;
        self.state.consecutive_failed_key = None;
        self.state.consecutive_failed_count = 0;
        self.state.consecutive_timeouts = 0;
        self.state.identical_failure = Default::default();
        self.state.invalid_output_continuation_count = 0;
        // v1.0.322：重置上个任务的 todo 清单状态。否则旧任务的 task_step_statuses 会跨
        // 用户轮次残留，导致新任务（未使用 todo_write）仍被注入旧进度提示、Goal Gate 误报
        // 有待完成项。step_build_prompt 会同步清除历史注入的进度消息。
        //
        // v1.0.559：但「继续 / continue / go on」不是新任务，而是同一任务的中途续跑。
        // 此时清空计划会同时造成两处不一致：
        //   ① 前端进度条没有收到清空事件，仍显示上一轮的旧进度；
        //   ② 后端 task_steps 已空，本次 run 正常结束时的「全部勾选」补发被跳过，
        //      进度条永远停在旧数字（会话实证：6 步计划做到第 2 步，用户发「继续」，
        //      后续 5 项全部完成后进度条仍是 1/6）。
        // 因此续跑轮次保留计划，让 todo_write / 收尾补发继续刷新真实进度。
        // 真正的「新任务」仍然清空，并显式通知前端，避免留下僵尸进度条。
        // goal-round 是同一目标的续跑而非新任务：保留 todo 计划与进度
        //（与「继续」同语义），否则每续一轮就清空前端进度条。
        if !crate::session_store::is_continuation_prompt(&user_message)
            && !user_message.starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX)
        {
            let had_task_steps = !self.state.task_steps.is_empty();
            self.state.task_steps.clear();
            self.state.task_step_statuses.clear();
            self.state.task_current = 0;
            if had_task_steps {
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::TaskSteps {
                        steps: Vec::new(),
                        current: 0,
                    })
                    .await;
            }
        }

        // 保存用户输入，供路由器使用
        self.last_user_input = Some(user_message.clone());
        self.user_prompt_hook_fired = false;
        // 新用户输入：上一轮的工具调用已全部落盘，PreToolUse 去重缓存可以丢弃。
        self.pre_tool_use_checked.clear();

        // v1.0.331：宽泛可切分任务（如"全面细致地检查本项目并修复 bug"）→ 注入并行派发提醒。
        // 仅靠系统提示词时，实测模型仍会自己逐个文件顺序读（9-18 14:15 会话 30 轮零派发）。
        // 无子代理管理器（未配置 provider）或非自主循环时不提醒，避免空提醒刷屏。
        self.parallel_dispatched = false;
        self.parallel_hints_sent = 0;
        self.readonly_calls_without_parallel = 0;
        // v1.0.389：重置本轮"是否发生过写操作"标记，作为 auto_review 的触发门槛
        self.task_mutation_observed = false;
        // 守卫提示的投递去重指纹按 run 重置：新用户输入可能正是"继续/修复"，
        // 同一族提示应允许在新任务里重新出现一次。
        self.guard_nudges_emitted.clear();
        self.pending_guard_nudges.clear();
        // 规则 3.7「只给方案不落地」的拦截配额按 run 归零：新用户输入后应重新允许拦一次。
        self.plan_only_stop_blocked = false;
        // 未补回的改动失败按轮次结账：上一轮的失败不该拦住这一轮的新任务收尾。
        self.pending_failed_mutations.clear();
        // 模型故障恢复按任务重新计预算：新任务应有完整的 3 轮顺序链，不该沿用
        // 上个任务试过的模型（CLI REPL 的 AgentLoop 跨任务长期存活）。
        self.model_recovery_tried.clear();
        self.model_recovery_round = 1;
        self.parallel_hint_applicable = self.subagent_manager.is_some()
            && self.config.max_iterations > 1
            && is_broad_decomposable_task(&user_message);
        if self.parallel_hint_applicable {
            info!(
                "检测到宽泛可切分任务，将在前 {} 轮强提醒并行派发子代理，并在累计 {} 次只读调用后补提醒（上限 {} 次）",
                PARALLEL_HINT_EARLY_ROUNDS,
                PARALLEL_HINT_REINFORCE_READONLY_CALLS,
                PARALLEL_HINT_MAX
            );
        }

        // R28-FIX(会话/任务隔离)：新任务开始时清除上下文管理器里跨任务残留的
        // 旧压缩摘要（compacted_summary / session_summary，可能从会话恢复带入）。
        // 否则本次压缩一旦 LLM 降级未产出新摘要，强制续行提醒会误用数小时前
        // 旧任务的摘要（如"CLI 修改 readme"），模型会把它误当当前任务的完成总结
        // 输出——"压缩后立即结束任务并输出无关总结"的根源之一。
        //
        // 但前端每轮新建引擎并把上下文快照灌回（GUI/TUI）时，经
        // `restore_from_context_snapshot` / `with_context_snapshot` 带进来的摘要
        // 是**同一会话**的压缩成果，不是「跨任务残留」：无条件清空会让压缩
        // 只生效一轮。判据取「本引擎装配时是否由外部带入摘要」（构造/恢复期
        // 置位的 `compaction_summary_carried`），而不是「字段当前非空」——
        // 后者在 REPL 复用同一引擎跑完一个任务后恒为真，会让跨任务隔离失效。
        // 先回填历史信封（宿主绕过 `set_messages` 直接塞历史时的兜底），
        // 再据「装配期携带标记」决定保留还是清空——顺序反过来会把刚判定为
        // 「跨任务」的摘要又回填回来。
        self.rehydrate_compaction_state_from_history();
        let carried_summary = self.compaction_summary_carried();
        if carried_summary {
            self.context.reset_task_compaction_gates();
        } else {
            self.context.clear_compaction_state();
        }

        // R25-FIX: 捕获权威任务目标。此字段用于上下文压缩后的强制续行提醒与进度摘要，
        // 是"原始任务目标"的唯一可靠来源。此前从 self.messages 扫描首个 user 消息，
        // 会被 few-shot 示例/注入的项目上下文（如 SINOCODE.md）污染，导致压缩后
        // 模型无端输出与任务无关的旧总结（用户报告的"压缩后立即结束任务"）。
        // 根目标保护：实质用户消息（新任务）才覆盖根目标；
        // "继续"与"你可真是太蠢了"这类元反馈不能覆盖，否则压缩会把情绪当成
        // "原始用户任务目标"（会话 B 实证）。
        //
        // GUI 每轮都会重建 AgentLoop，元反馈/继续消息到来时 root_goal 可能为空，
        // 此时从历史回溯恢复（resolve_root_task_goal 已跳过元反馈）。
        let is_meta = super::heuristics::is_meta_feedback_message(&user_message);
        let is_continue = Self::is_bare_continue_message(&user_message)
            || user_message.starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX);
        if !is_meta && !is_continue {
            self.root_goal = Some(crate::task::types::truncate_task_goal(&user_message));
        } else if self.root_goal.is_none() {
            self.root_goal = self.resolve_root_task_goal();
        }
        self.task_goal = self
            .root_goal
            .clone()
            .unwrap_or_else(|| truncate_str(&user_message, 600));

        // R27-FIX: 同步到 ContextManager，LLM 压缩提示词强制保留任务目标，
        // 确保压缩后的摘要始终围绕真实任务展开（而非 few-shot/SINOCODE.md 等注入内容）。
        self.context.set_task_goal(self.task_goal.clone());

        // 任务创建事件边界已在 `run` 外层发出（见 `run` 注释）。

        // ── 步骤 1：接收用户消息，进入 BuildingPrompt ──
        self.handle_event(AgentEvent::UserMessage(user_message.clone()))
            .await?;

        // @ 引用上下文展开：将消息中的 @file: @symbol: @docs: @url: 引用
        // 展开为实际内容并注入到用户消息中（消息进入上下文前预处理）
        let working_dir = self.project_root.to_string_lossy().to_string();
        let (expanded_message, expansions) =
            crate::context_reference::expand_references_in_text(&user_message, &working_dir).await;
        if !expansions.is_empty() {
            let success_count = expansions.iter().filter(|e| e.success).count();
            info!(
                "@ 引用展开: 共 {} 个引用, 成功 {} 个",
                expansions.len(),
                success_count
            );
        }

        // R-v1.0.384（缓存修复）：持久记忆检索结果不再作为独立 system 消息
        // 注入（首轮会被 leading drain 删除、后续轮次击穿历史前缀缓存），统一折叠进
        // 当轮 user 消息文本前缀。
        self.turn_had_tool_call = false;
        // 新用户轮次：复位 Git 快照，下一轮构建提示词时重新采集（同轮内复用）。
        self.git_snapshot_loaded = false;
        // v1.0.478：新用户轮次开始，复位强总结门控计数与跨迭代轮询去重表。
        // 去重表按 tool_call_id 记录，跨轮次已无意义（旧批次早已结束），
        // 一并清空可避免长会话下的无界增长。
        self.strong_summary_gate_blocks = 0;
        self.strong_summary_gate_tool_count = 0;
        // 验收门禁闩锁与强总结闩锁同口径：跨轮次必须复位，否则上一轮「验收失败
        // 但无新工作」留下的计数会让下一轮首次验收失败就被当作复读静默放行。
        self.acceptance_gate_blocks = 0;
        self.acceptance_gate_tool_count = 0;
        self.poll_repeat_state.clear();
        let memory_context = self.retrieve_persistent_memory(&user_message).await;
        let retrieved: Vec<String> = memory_context.into_iter().collect();
        let effective_message = Self::fold_retrieved_context(&expanded_message, &retrieved);

        // 将展开后的用户消息添加到对话历史
        // 若本轮携带了多模态图片，构造带图片块的 user 消息，否则使用纯文本
        let user_msg = {
            let images = std::mem::take(&mut self.initial_images);
            if user_message.starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX) {
                // goal-round 是引擎注入的协议文本而非用户真实输入：
                // 带 agent-injected 标记，前端不渲染成用户消息，
                // 会话标题/根目标回溯也据此跳过。
                ChatMessage::user_injected(effective_message.clone())
            } else if images.is_empty() {
                ChatMessage::user(effective_message.clone())
            } else {
                ChatMessage::user_multimodal(&effective_message, images)
            }
        };

        self.messages.push(user_msg);

        // ── 续跑护栏：用户仅说"继续"但根任务此前已给出完成总结 → 提示先复核而非重跑 ──
        // 避免模型把历史里的"继续"当作新指令、对已完成的任务从头再做一遍工具调用
        // （曾导致 800+ 次冗余工具调用及反复失败，最终只能靠手工中断）。
        if Self::is_bare_continue_message(&expanded_message) {
            // 向上回溯"继续"背后的真正目标任务（跳过连续的"继续"与系统提示）。
            if let Some(real_goal) = self.resolve_root_task_goal() {
                if let Some(hint) = self.continue_goal_directive(&real_goal) {
                    // user_injected：前端展示层跳过注入消息——否则 MessagesSynced
                    // 换入权威历史后，它会把工具卡片 msg_index 整体后移一格
                    self.messages.push(ChatMessage::user_injected(hint));
                }
            }
        }

        // 轮次回退：在 Agent 处理前创建"轮次检查点"，保存当前对话与文件状态，
        // 供前端"回退到本轮聊天之前的状态"按钮使用（对标 Claude Code /rewind）。
        if let Some(callback) = &self.checkpoint_callback {
            // 轮次检查点与自动检查点共用同一快照形状（含稳定 id），
            // 避免两条路径恢复出的历史不一致。
            let conversation_json = Self::conversation_snapshot_json(&self.messages);
            callback
                .create_round_checkpoint(
                    &user_message,
                    self.session_id.as_deref(),
                    &conversation_json,
                )
                .await;
        }

        // ── 主循环 ──
        let run_start = std::time::Instant::now();
        // （R2033）产出感知总超时的滚动基准：只要近期有正文输出或工具有效执行，
        // 就会被重置，因此持续推进的长任务不会因固定 1800s 墙钟被误杀停。
        let mut last_activity_instant = std::time::Instant::now();
        // 自动「继续」续跑次数：达到 agent_timeout 的静默窗口后仍无正文/工具活动，
        // 最多自动注入一次「继续」给模型机会续跑，避免真死时无限空转。
        let mut auto_continue_nudges: u32 = 0;
        // run 级"有效产出"墙钟：只在「向用户产出正文」或「工具确实成功推进」时重置。
        // 语义是"既没有正文、也没有任何有效工具产出"的连续静默才算模型异常——
        // 长编译/打包/安装期间模型反复轮询（check_command / read_tool_result /
        // Start-Sleep）属于正常推进，绝不能因此切模型（2026-10-21 会话实测：
        // 正常的 read_file 探索流水也让旧墙钟在 600s 触发两次误切换）。
        // 真正该兜底的场景（模型只思考不动作、连接卡死、反复报错无任何成功工具）
        // 仍然没有有效产出，墙钟照常触发。
        let mut last_wall_content_instant = std::time::Instant::now();
        // 工具同步阻塞执行累计时长：用于从 run 级墙钟中【扣除】真正阻塞在长耗时
        // 工具上的时间（如 electron-packager / cargo build / pip install，一次可
        // 阻塞数百秒）。扣除后，纯思考/空转/病态循环的时间仍被如实统计。
        let mut wall_tool_blocked = std::time::Duration::ZERO;
        // 连续无正文迭代计数：Inferring 步骤未产出正文 Token 时递增，
        // 产出正文时清零。超过 max_consecutive_no_content_iterations（默认 64）
        // 才判定为"工具调用循环"——这是唯一允许因"无实质产出"自动切换模型的
        // 阈值（用户规则 2026-12-17），其余停滞守卫只止损。
        let max_no_content_iterations = self.config.max_consecutive_no_content_iterations;
        let max_no_content_iterations_enabled = max_no_content_iterations > 0;
        let mut consecutive_no_content_iterations: u64 = 0;
        // 上一次无正文迭代的工具调用签名：用于区分"正常探索进展"（工具调用
        // 发生变化 → 重置计数）与"病态工具调用循环"（重复相同工具调用 → 递增）。
        let mut last_no_content_tool_signature: Option<String> = None;
        // ── 低产出空转守卫（与工具调用参数签名无关）──────────────────────────
        // 见 AgentLoopConfig::max_low_output_iterations 的说明：
        // consecutive_no_content_iterations 依赖"工具名+完整参数"签名，模型只要
        // 换文件/换行范围就被判为"正常进展"并清零计数；本守卫改判"本轮是否真的
        // 产生实质产出"，因此换参数的伪进展无法绕过。
        // 分阶段注入收敛提示（首轮=先交付结论+决策并要求同轮开始执行，后续按固定
        // 步长递进）。计数只在出现新目标/新信息/新推理时归零；达到提醒阈值
        // （默认 16）起为「必须落地行动」的强指令，4 倍阈值才止损。
        // 阶段推进由 low_output_nudge_checkpoint 决定。
        let max_low_output_iterations = self.config.max_low_output_iterations;
        let max_low_output_enabled = max_low_output_iterations > 0;
        let mut low_output_iterations: u64 = 0;
        let mut low_output_nudge_stage: u8 = 0;
        // 本次低产出连续段内已经调查过的只读目标。用于区分「有效多轮探索」与
        // 「重复探索」：只有读到新目标（且上一轮确有实质信息）才暂停累计；
        // 反复探查同一批文件/查询（哪怕结果很大）仍按空转计数。
        let mut low_output_seen_targets: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        // 达到提醒阈值后已向用户发过一次灰色提示（强指令已注入给模型）。
        let mut low_output_directive_notified = false;
        // ── 首次写操作停滞守卫（v1.0.631）──────────────────────────────────
        // 低产出守卫按「轮数」计数，仍可被成功只读工具、todo_write 和长工具执行
        // 稀释；本守卫改按墙钟判定「任务要求落盘，却迟迟没有第一次成功写操作」。
        // 只对明确写意图且非验证型任务启用；一旦出现首次写操作，本次 run 内
        // 永久关闭，避免对「改一点、再读一点」的正常交替误报。
        let mutation_stall_secs = self.config.no_mutation_stall_secs;
        let mutation_stall_goal = self.effective_task_goal();
        let mutation_stall_applicable = mutation_stall_secs > 0
            && !self.config.plan_mode
            && Self::goal_has_write_intent(&mutation_stall_goal)
            && !super::heuristics::is_explanatory_task(&mutation_stall_goal)
            && (!super::heuristics::is_verification_task(&mutation_stall_goal)
                || super::heuristics::verification_has_write_followup(&mutation_stall_goal));
        let mut mutation_stall_started = std::time::Instant::now();
        let mut mutation_stall_advisory_sent = false;
        let mut mutation_stall_directive_sent = false;
        let mut first_mutation_seen = self.task_mutation_observed;
        // 首次写操作停滞守卫的「有效推进」基准（2026-12-20 会话事故）：
        // 旧实现只在「首次成功写操作」或「后台任务回填」时复位墙钟，于是
        // 「推理在深入 / 只读探索持续命中新信息」都被当成空转。现在把这两类
        // 真实推进也记进指纹，指纹变化即复位（见下方守卫分支）。
        let mut mutation_stall_progress_fingerprint: Option<String> = None;
        // 本次守卫段内已探查过的只读目标：读到**新目标且结果有信息量**才算推进。
        let mut mutation_stall_seen_targets: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        // §9-5：轮次边界触发标志。true 表示当前迭代的工具结果已落地，
        // 进入 BuildingPrompt 时须触发一次 PrepareNextTurn（对齐 Pi `lastCompletedTurn`
        // 语义：assistant+工具结果之后、下一次 provider 请求前），触发后清零。
        // 首轮（尚无工具结果）不触发，避免把"用户首次请求"误当轮次边界。
        let mut pnt_turn_pending = false;
        loop {
            // MCP 服务器推送 notifications/tools/list_changed 后，在轮次边界
            // 重新拉 tools/list 并重建工具表。不在通知到达瞬间重入（会与在途
            // 请求争抢 stdio/SSE 流）；代次未变时只做几次非阻塞 try_lock。
            self.poll_mcp_tool_changes().await;

            info!(
                "Agent 迭代 #{} 开始，状态: {:?}",
                self.state.iteration, self.state.state
            );

            // 注：单次推理时长由流式层（stream_idle_timeout_secs /
            // thinking_only_timeout_secs）度量；run 级只保留「无正文迭代次数」
            // 与「无有效产出墙钟」，不再叠加单轮无正文超时（用户规则 2026-12-17）。
            // §9-5 轮次边界标志：仅在「本迭代工具成功落地」时置位（下方 Executing
            // 成功路径），进入 BuildingPrompt 触发钩子后清零；每迭代顶部清零，
            // 防止上一迭代中止/continue 残留 pending 在本迭代误触。
            let pnt_turn_trigger = pnt_turn_pending;
            pnt_turn_pending = false;

            // ── 异步工具结果回收（非阻塞）──────────────────────────────────
            // 后台任务（并行子代理批次 / 后台命令）完成即在此就地回填到对应
            // tool_result；下一轮推理自然带上完整结果。有回收说明「有产出」，
            // 必须刷新产出感知基准，否则长时间后台任务会被误判为模型卡死。
            if self.poll_async_tools().await {
                last_activity_instant = std::time::Instant::now();
                // 后台任务有真实进度（子代理完成、后台命令输出回填）→ 属于有效产出，
                // 同步刷新 run 级墙钟，避免长批次/长编译被误判为模型卡死而切模型。
                last_wall_content_instant = std::time::Instant::now();
                wall_tool_blocked = std::time::Duration::ZERO;
                // 后台子代理可能已经完成过写操作（apply_async_completion →
                // impl_finalize 置位 task_mutation_observed），这里必须同步，否则
                // 主循环仍以为「没落笔」，会在后台任务结束后误报停滞。
                // 与前台路径同口径：只在首次观测到写操作时复位计数并作废
                // 「尚未落笔」族提示。
                if self.task_mutation_observed && !first_mutation_seen {
                    first_mutation_seen = true;
                    low_output_iterations = 0;
                    low_output_nudge_stage = 0;
                    low_output_seen_targets.clear();
                    self.clear_guard_nudges();
                }
                // 后台任务完成是有效推进：重新计时，避免把等待/轮询时长算成空转。
                mutation_stall_started = std::time::Instant::now();
                mutation_stall_advisory_sent = false;
                mutation_stall_directive_sent = false;
            }
            // 是否有在飞的后台任务：等待期间模型反复轮询（同样的 check_command /
            // read_tool_result 调用）属于正常行为，不应计入"病态循环/空转"的
            // 模型异常判定，否则长编译会被误切模型。
            // v1.0.650：后台在飞 ≠ 本轮在等。只有上一轮确实在等后台任务
            // （等待类轮询 / 读框架后台日志）才豁免停滞守卫；否则模型凭
            // 「后台恰好有任务」就能无限原样重复与等待无关的调用。
            // 2026-12-12 会话实证：子代理批次在飞期间，主代理连续 20 次
            // `git status --short; git log --oneline -1`，所有停滞计数被每轮
            // 清零，无正文硬停/低产出/无正文超时全部失效，最后由用户手动停止。
            let background_in_flight = self.has_pending_async_tools();
            let awaiting_background_work = background_in_flight
                && self
                    .last_inference_tool_calls
                    .as_deref()
                    .is_some_and(super::heuristics::is_background_wait_round);
            if awaiting_background_work {
                // 后台任务在飞：等待/轮询属于正常推进，清空行为性停滞计数，
                // 避免长编译/长批次期间被"连续无正文迭代 / 只读空转"守卫误切模型。
                // 真正的卡死仍由后台任务自身的 deadline 与总超时兜底。
                consecutive_no_content_iterations = 0;
                last_no_content_tool_signature = None;
                low_output_iterations = 0;
                low_output_nudge_stage = 0;
                low_output_seen_targets.clear();
            }
            if background_in_flight {
                // 「首次写操作」墙钟守卫保持原语义：后台任务在飞就是真实工作，
                // 不论本轮是否在轮询都不得据此判定停滞。
                mutation_stall_started = std::time::Instant::now();
                mutation_stall_advisory_sent = false;
                mutation_stall_directive_sent = false;
            }

            // ── 首次写操作停滞守卫（墙钟）──────────────────────────────────
            // 只在「明确要求落盘 + 非验证/解释型任务 + 尚无成功写操作」时生效。
            // 达到阈值先提醒一次；两倍阈值改为强制落笔指令（不终止）；四倍阈值才止损。
            //
            // 即将执行工具或等待审批时跳过：这两步可能正是写操作（edit_file 待
            // 执行/待用户批准），此时止损会打断正在落地的修改；墙钟包含用户审批
            // 等待时长，也不应据此判定模型空转。
            let about_to_write = matches!(
                self.state.state,
                AgentState::Executing | AgentState::WaitingApproval
            );
            if mutation_stall_applicable
                && !first_mutation_seen
                && !background_in_flight
                && !about_to_write
            {
                // 推进判定在 `Inferring` 分支完成（那里 `last_inference_tool_calls`
                // 才是新鲜的；`step_decide` 会 `take()` 掉它，此处读到的是 None）。
                // 本处只按墙钟决定动作——而 `mutation_stall_action` 已把
                // 「先提示 → 再强指令 → 最后止损」写成硬约束。
                let elapsed = mutation_stall_started.elapsed().as_secs();
                match super::heuristics::mutation_stall_action(
                    elapsed,
                    mutation_stall_secs,
                    mutation_stall_advisory_sent,
                    mutation_stall_directive_sent,
                ) {
                    super::heuristics::MutationStallAction::None => {}
                    super::heuristics::MutationStallAction::Advise => {
                        mutation_stall_advisory_sent = true;
                        let rounds = self.state.iteration as u64;
                        let mut nudge =
                            super::heuristics::build_mutation_stall_reminder(elapsed, rounds);
                        if let Some(anchor) = build_task_plan_anchor(
                            &self.state.task_steps,
                            &self.state.task_step_statuses,
                            self.state.task_current,
                        ) {
                            nudge.push_str(&anchor);
                        }
                        warn!(
                            "首次写操作停滞守卫：{}s / {} 轮仍无成功写操作，注入收敛提示",
                            elapsed, rounds
                        );
                        self.push_guard_nudge(nudge);
                    }
                    super::heuristics::MutationStallAction::Direct => {
                        // 2×阈值：强指令 + 一次灰色提示，要求本轮必须落最小改动。
                        // 用户规则（2026-12-17）：先提醒、再强制行动，4×阈值才止损。
                        if !mutation_stall_directive_sent {
                            mutation_stall_directive_sent = true;
                            let rounds = self.state.iteration as u64;
                            let mut nudge =
                                super::heuristics::build_mutation_stall_reminder(elapsed, rounds);
                            nudge.push_str(
                                "
（系统强指令）本轮必须落地至少一处 edit_file 改动；\
                                 若确认无需改动，直接给出结论并结束任务。",
                            );
                            if let Some(anchor) = build_task_plan_anchor(
                                &self.state.task_steps,
                                &self.state.task_step_statuses,
                                self.state.task_current,
                            ) {
                                nudge.push_str(&anchor);
                            }
                            warn!(
                                "首次写操作停滞守卫：已 {}s 未落笔，注入强制落笔指令（止损阈值 {}s）",
                                elapsed,
                                mutation_stall_secs.saturating_mul(4)
                            );
                            self.push_guard_nudge(nudge);
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::System(format!(
                                    "已连续约 {}s 只读、尚未修改任何文件，已要求模型立即落最小改动。",
                                    elapsed
                                )))
                                .await;
                        }
                    }
                    super::heuristics::MutationStallAction::Stop => {
                        let reason = format!(
                            "任务要求落盘，但连续 {}s 只读探索、尚未修改任何文件",
                            elapsed
                        );
                        // 只止损、不切模型（用户规则 2026-12-17）：无实质产出类
                        // 原因不再触发自动切换，切换只留给"原模型无法提供服务"
                        // 与"连续 64 次无正文迭代"。
                        warn!(
                            "首次写操作停滞守卫：{}，终止推理循环（阈值 {}s）",
                            reason, mutation_stall_secs
                        );
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Warning(format!(
                                "{}。已给出收敛提示仍无落笔，任务已自动停止。请缩小任务或更换模型后重试。",
                                reason
                            )))
                            .await;
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(format!(
                                "任务已自动停止：{}",
                                reason
                            )))
                            .await;
                        self.settle_all_async_tools("任务已停止，不再等待后台任务")
                            .await;
                        return Ok((
                            AgentOutput::Error(format!("{}，已自动停止。", reason)),
                            self.messages.clone(),
                        ));
                    }
                }
            }

            // QueuedMessages: 迭代边界消费用户补充消息（steering），
            // 在每次推理前注入，确保非工具路径也能及时响应用户运行中发送的消息。
            self.drain_steering_queue().await;
            // timed ask_user：同一轮内超时后用户迟到的回答，在下一个推理边界注入。
            self.drain_late_user_answers();

            // E4: 取消令牌检查 — 允许外部优雅取消推理循环（GUI send_message 队列场景）
            if self.cancellation_token.is_cancelled() {
                info!("收到取消信号，终止 run 循环");
                // 后台任务已在飞，占位结果必须改成可读说明，不能停在「后台执行中」
                self.abandon_async_tools("用户已取消任务").await;
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error("推理已被用户取消".to_string()))
                    .await;
                return Ok((
                    AgentOutput::Error("推理已被用户取消".to_string()),
                    self.messages.clone(),
                ));
            }

            // agent_timeout_secs 总超时：改为「产出感知」滚动超时，而非固定墙钟。
            // 只要近期有正文输出（Inferring 产出正文）或工具有效执行（Executing 完成），
            // last_activity_instant 都会被重置 → 持续推进的长任务不会因固定 1800s
            // 墙钟被一刀切（这正是偶发的"有正常输出却被判 Agent 运行超时(1800s)"根因）。
            // 仅当整个窗口内既无正文、也无工具活动（模型/网络真正卡死）才触发超时。
            let inactivity_secs = last_activity_instant.elapsed().as_secs();
            if inactivity_secs >= self.config.agent_timeout_secs {
                // 自动「继续」续跑：可能是瞬时卡顿/网络抖动，给模型一次机会后再判。
                if auto_continue_nudges < MAX_AUTO_CONTINUE_NUDGES {
                    auto_continue_nudges += 1;
                    warn!(
                        "[auto-continue] Agent 连续 {}s 无正文输出且无工具活动，自动注入「继续」续跑（第 {}/{} 次）",
                        inactivity_secs, auto_continue_nudges, MAX_AUTO_CONTINUE_NUDGES
                    );
                    self.messages
                        .push(ChatMessage::user_injected("请继续当前任务。"));
                    last_activity_instant = std::time::Instant::now();
                    continue;
                }
                warn!(
                    "Agent 连续 {}s 无正文输出且无工具活动（超过产出感知总超时 {}s），终止推理循环",
                    inactivity_secs, self.config.agent_timeout_secs
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "Agent 连续 {}s 无有效产出（超过总超时 {}s），任务已停止：模型疑似卡死，请检查模型配置。",
                        inactivity_secs, self.config.agent_timeout_secs
                    )))
                    .await;
                // v1.0.447：提前退出也要收口，别让占位停在「后台执行中」
                self.settle_all_async_tools("任务已停止，不再等待后台任务")
                    .await;
                return Ok((
                    AgentOutput::Error(format!(
                        "Agent 连续 {}s 无有效产出（超过总超时 {}s），任务已停止。",
                        inactivity_secs, self.config.agent_timeout_secs
                    )),
                    self.messages.clone(),
                ));
            }

            // ── 跨迭代"有效产出"墙钟超时检查（run 级兜底）──
            // 触发条件收紧为：连续阈值时长【既没有正文，也没有任何有效工具产出】。
            // 正文产出、工具成功执行、后台任务进度都会刷新该基准，因此正常的
            // 长编译/打包（前台阻塞已扣除、后台任务持续执行）与探索性工具流水
            // 都不会再触发模型切换；只有模型真的只思考不动手、连接卡死、或
            // 工具连续失败且无任何进展时才会兜底切模型/止损。
            let wall_no_content_secs = self.config.no_content_wall_clock_timeout_secs;
            if wall_no_content_secs > 0
                && !awaiting_background_work
                && last_wall_content_instant
                    .elapsed()
                    .saturating_sub(wall_tool_blocked)
                    .as_secs()
                    >= wall_no_content_secs
            {
                let wall_reason = format!(
                    "连续 {}s 既无正文输出也无有效工具产出（模型疑似卡死或无法连接）",
                    wall_no_content_secs
                );
                if self.try_model_recovery(&wall_reason).await {
                    // 切到备用模型成功：清零墙钟重新计时，继续执行
                    last_wall_content_instant = std::time::Instant::now();
                    wall_tool_blocked = std::time::Duration::ZERO;
                    consecutive_no_content_iterations = 0;
                    last_no_content_tool_signature = None;
                    continue;
                }
                warn!(
                    "Agent 全程 {}s 既无正文也无有效工具产出，判定为卡死黑洞，终止推理循环",
                    wall_no_content_secs
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "模型连续 {}s 既无正文输出也无有效工具产出（疑似卡死或无法连接），已自动停止任务。请检查网络/模型配置，或更换模型后重试。",
                        wall_no_content_secs
                    )))
                    .await;
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "任务已自动停止：模型连续 {}s 既无正文输出也无有效工具产出",
                        wall_no_content_secs
                    )))
                    .await;
                // v1.0.447：提前退出也要收口，别让占位停在「后台执行中」
                self.settle_all_async_tools("任务已停止，不再等待后台任务")
                    .await;
                return Ok((
                    AgentOutput::Error(format!(
                        "模型连续 {}s 既无正文输出也无有效工具产出（疑似卡死或无法连接），已自动停止。",
                        wall_no_content_secs
                    )),
                    self.messages.clone(),
                ));
            }

            // 注意：会话级无正文超时检查已移至推理完成后执行，
            // 因为计时器在每次迭代开始时重置，此处检查无意义。
            // 超时检测逻辑见推理完成后的代码（Inferring 状态处理部分）。

            // 连续无正文迭代检查：模型连续 N 次迭代仅产出思考/工具调用而无正文
            // Token 时判定为"工具调用循环"。
            //
            // 用户规则（2026-12-17）：这是**唯一**允许因"没有实质产出"而自动
            // 切换模型的阈值，默认 64 次（旧默认 8 太激进——思考型模型常常连续
            // 多轮只有思考/换参数工具调用仍在正常推进，实测 qwen4-max 第 8 轮
            // 就被切走）。切换成功则继续执行；无备选可用才停止任务。
            if max_no_content_iterations_enabled
                && !awaiting_background_work
                && consecutive_no_content_iterations >= max_no_content_iterations
            {
                let iter_reason = format!(
                    "连续 {} 次迭代未输出实际内容",
                    consecutive_no_content_iterations
                );
                if self.try_model_recovery(&iter_reason).await {
                    // 模型切换成功，重置计数器（新模型是新的推进周期）
                    consecutive_no_content_iterations = 0;
                    last_no_content_tool_signature = None;
                    continue;
                }
                warn!(
                    "Agent 连续 {} 次迭代未产出正文 Token（仅思考/工具调用），判定为工具调用循环，终止推理循环",
                    consecutive_no_content_iterations
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "模型连续 {} 次迭代未输出实际内容（仅思考/工具调用），已判定为工具调用循环并自动停止任务。请简化任务或更换模型后重试。",
                        consecutive_no_content_iterations
                    )))
                    .await;
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error(format!(
                        "任务已自动停止：模型连续 {} 次迭代未输出实际内容（仅思考/工具调用）",
                        consecutive_no_content_iterations
                    )))
                    .await;
                // v1.0.447：提前退出也要收口，别让占位停在「后台执行中」
                self.settle_all_async_tools("任务已停止，不再等待后台任务")
                    .await;
                return Ok((
                    AgentOutput::Error(format!(
                        "模型连续 {} 次迭代未输出实际内容（仅思考/工具调用），已自动停止。",
                        consecutive_no_content_iterations
                    )),
                    self.messages.clone(),
                ));
            }

            // R9-IMPROVE-012 (POWER-INHIBIT-001): 刷新防休眠锁。
            // systemd/caffeinate 的 inhibit 锁会在 REFRESH_INTERVAL_SECS（30 分钟）后过期，
            // 此前 refresh_if_needed 从未被生产代码调用，导致长任务（如夜间构建、长会话推理）
            // 运行超过 30 分钟后系统进入休眠，任务中断。现在在主循环每次迭代时刷新。
            crate::power_inhibit::refresh_if_needed();

            match self.state.state {
                AgentState::BuildingPrompt => {
                    self.emit_state_change(AgentState::BuildingPrompt);
                    if pnt_turn_trigger {
                        if let Err(e) = self.prepare_next_turn().await {
                            warn!("PrepareNextTurn 钩子拦截: {}", e);
                            self.state.error_message = Some(e.to_string());
                            self.state.state = AgentState::Error;
                            continue;
                        }
                    }
                    info!(
                        "进入 BuildingPrompt 状态，消息数={}, 迭代={}",
                        self.messages.len(),
                        self.state.iteration
                    );
                    if let Err(e) = self.step_build_prompt().await {
                        let msg = format!("{}", e);
                        error!("BuildingPrompt 步骤失败: {}", msg);
                        // R10-DEEP-015: 发布 ErrorOccurred 事件到 EventBus
                        // R9-BUG-003: 仅在 session_id 存在时发布事件，避免使用 "__default__" 硬编码
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "building_prompt", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    info!("BuildingPrompt 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Inferring => {
                    self.emit_state_change(AgentState::Inferring);
                    info!(
                        "进入 Inferring 状态，消息数={}, 迭代={}",
                        self.messages.len(),
                        self.state.iteration
                    );
                    if let Err(e) = self.step_infer().await {
                        let msg = format!("{}", e);

                        // P0-1：PrepareRequest 钩子门控拒绝是**策略性控制流**（语义等同
                        // 用户主动终止本轮），不是推理故障：不发 ErrorOccurred、不重试、
                        // 不进 Error 终态，以普通 Done 回复干净收尾，保证 GUI 正常结束。
                        if let CoreError::HookGateDenied(reason) = e {
                            warn!("本轮请求被 PrepareRequest 钩子拦截，干净终止: {}", reason);
                            let notice = format!("本轮请求已被钩子拦截：\n\n{}", reason);
                            // 先发中性 Warning（前端渲染为系统提示，非红色错误），
                            // 再发 Done 正常收尾（停止 spinner），避免前端无 token
                            // 事件时实时视图看不到拦截原因。
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning(notice.clone()))
                                .await;
                            self.messages.push(ChatMessage::assistant(&notice));
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Done {
                                    output: AgentOutput::Text(notice.clone()),
                                })
                                .await;
                            if let Some(sid) = self.session_id.as_deref() {
                                crate::event_bus::publish_session_ended(
                                    sid,
                                    crate::event_bus::SessionEndReason::Cancelled,
                                );
                            }
                            self.state.state = AgentState::Idle;
                            self.state.error_message = None;
                            self.save_context_snapshot().await;
                            // v1.0.447：提前退出也要收口，别让占位停在「后台执行中」
                            self.settle_all_async_tools("任务已停止，不再等待后台任务")
                                .await;
                            return Ok((AgentOutput::Text(notice), self.messages.clone()));
                        }

                        error!("Inferring 步骤失败: {}", msg);
                        // R10-DEEP-015: 发布 ErrorOccurred 事件
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "inferring", &msg);
                        }

                        // M6 加固：取消错误跳过 task_retry，直接终止循环
                        //
                        // 取消是用户主动行为（cancellation_token 已被触发），
                        // 不应走 task_retry 路径（否则会重新推理与用户意图相悖）。
                        // 同时下一轮循环边界的 is_cancelled() 检查会捕获并返回。
                        if self.cancellation_token.is_cancelled() {
                            info!("推理因取消失败，跳过 task_retry 终止循环");
                            self.state.error_message = Some(msg);
                            self.state.state = AgentState::Error;
                            continue;
                        }

                        // 认证/凭证类错误，或持久限流(HTTP 429)：
                        // 这类错误重试同一模型毫无意义（同样的坏 Key/同样被限流的 Key 会再次失败），
                        // 直接尝试切换到备用模型（按「让AI自行选择」的顺序链，往往落在另一提供商）。
                        // 尤其 SCNet 等国内聚合网关会间歇性 429，HTTP 层退避重试耗尽后若仍失败，
                        // 切到备用提供商能让任务继续，避免因单个提供商限流而整体失败。
                        let is_rate_limited = matches!(
                            ToolErrorClass::from_error_message(&msg),
                            ToolErrorClass::RateLimited
                        );
                        // 模型侧连通性故障（无法连接/连接被重置/DNS/网关 5xx/请求超时）：
                        // 模型确实不可用，重试同一提供商通常无效 → 直接切备用模型兜底。
                        let is_connectivity_error = Self::is_model_connectivity_error(&msg);
                        // 模型不可用（模型不存在/未开通/不支持）：同样应切到备用模型，
                        // 否则任务会卡在用户选错的模型名上反复失败。
                        let is_model_unavailable = self.is_model_unavailable_error(&msg);
                        if self.is_auth_error(&msg)
                            || is_rate_limited
                            || is_connectivity_error
                            || is_model_unavailable
                        {
                            let cause = if is_rate_limited {
                                "提供商限流(HTTP 429)，自动切到备用模型"
                            } else if is_connectivity_error {
                                "模型无法连接（网络/网关/请求超时），自动切到备用模型"
                            } else if is_model_unavailable {
                                "所选模型不可用（模型不存在或未开通），自动切到备用模型"
                            } else {
                                "API Key 无效或过期（认证失败）"
                            };
                            if self.try_model_recovery(cause).await {
                                info!("{} 触发模型切换，回退到备用模型后重试", cause);
                                self.transition_to(AgentState::BuildingPrompt, None);
                                continue;
                            }
                            // 认证/限流/连通性失败且无可切换备用模型 → 走 attempt_task_retry，
                            // 会被判定为"不可重试"并进入 Error 状态，给出明确失败提示。
                        }

                        // 尝试任务级重试（双层重试 Layer 2）
                        // 对标 MiMo-Code 的三层 Retry 机制：步骤级重试（Layer 1）
                        // 已在 step_decide 中处理，此处是任务级重试（Layer 2）。
                        if self.attempt_task_retry(&msg).await {
                            // 重试成功，回到 BuildingPrompt 重新推理
                            self.transition_to(AgentState::BuildingPrompt, None);
                            continue;
                        }

                        // 重试耗尽，进入 Error 状态
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    // 本次推理产出了正文 Token → 重置会话级无正文超时计时器
                    if self
                        .last_inference_content
                        .as_ref()
                        .map(|c| !c.trim().is_empty())
                        .unwrap_or(false)
                    {
                        consecutive_no_content_iterations = 0;
                        last_no_content_tool_signature = None;
                        // 真正向用户输出了正文 → 重置 run 级墙钟（卡死黑洞检测基准）
                        last_wall_content_instant = std::time::Instant::now();
                        // 正文已产出，清空累计的工具阻塞时间（重新起算）
                        wall_tool_blocked = std::time::Duration::ZERO;
                        // 产出感知总超时的滚动基准同步重置：有正文输出即视为有产出
                        last_activity_instant = std::time::Instant::now();
                    } else {
                        // 本次推理仅产出思考/工具调用而无正文。
                        //
                        // 纯思考轮（有 reasoning、无可见正文、无工具调用）由
                        // step_decide 的 Think-only 预算统一管理：那里按「是否
                        // 重复」决定计数重置 / 第 4..12 轮递进提醒 / 第 13 轮
                        // 终止。这里若继续按「相同空工具签名」累加，会在第 8 轮
                        // 抢在提醒序列走完前切模型/停止，与用户要求的 4..12 节奏
                        // 冲突。因此纯思考轮一律清零本计数，并刷新 run 级墙钟：
                        // 600s「无正文/无工具产出」兜底原本会在约第 4 轮就把
                        // 正在做多轮审查的模型切走。纯思考的真正上限交给
                        // step_decide（13 轮无推进）与 agent_timeout。
                        // 必须同时「无工具调用」：工具调用轮常常也带 reasoning，
                        // 若只看 reasoning+空正文会把病态工具循环误当纯思考放过。
                        let thinking_only = super::heuristics::is_thinking_only_round(
                            self.last_inference_had_thinking,
                            self.last_inference_tool_calls
                                .as_ref()
                                .map_or(0, |tcs| tcs.len()),
                            self.last_inference_content.as_deref(),
                        );
                        if thinking_only {
                            consecutive_no_content_iterations = 0;
                            last_no_content_tool_signature = None;
                            last_wall_content_instant = std::time::Instant::now();
                            wall_tool_blocked = std::time::Duration::ZERO;
                            // 单次推理内的纯思考超时由 stream 层
                            // thinking_only_timeout_secs 负责。
                        } else {
                            // 非纯思考的无正文轮（工具调用/不完整正文）。
                            // 若模型调用了与上次不同的工具（正在推进任务），视为
                            // 正常探索进展，重置连续无正文计数；仅当重复调用相同
                            // 工具（病态循环）时递增。
                            let current_signature = self
                                .last_inference_tool_calls
                                .as_ref()
                                .map(|tcs| tool_calls_signature(tcs));
                            // 等待类工具轮询（check_command / read_tool_result 等）：
                            // 长编译、长批次运行期间模型反复轮询是正常行为，重复相同的
                            // 轮询调用不是病态循环，不能据此切模型。
                            let polling_only = self
                                .last_inference_tool_calls
                                .as_ref()
                                .map(|tcs| {
                                    !tcs.is_empty()
                                        && tcs
                                            .iter()
                                            .all(|tc| is_wait_polling_tool(&tc.function.name))
                                })
                                .unwrap_or(false);
                            // v1.0.577：有后台/异步任务在飞时同样豁免——发布/编译类长任务
                            // 期间模型用 Get-Content/tail 反复查看日志属于合法等待
                            // （2026-11-16 01:26 会话实测：publish 后台跑 16 分钟，模型每
                            // 15s 轮询一次 build log，命令族签名相同，若计入停滞会在
                            // 180s 触发无意义的模型切换）。收敛压力由 churn 提示承担。
                            // v1.0.650：后台在飞 ≠ 本轮在等。只有重复的等待类
                            // 轮询 / 后台日志读取才豁免；否则「后台恰好有任务」会让
                            // 无关调用的原样重复永久免检（见 is_background_wait_round）。
                            let background_pending = !self.async_tools.is_empty()
                                && self
                                    .last_inference_tool_calls
                                    .as_deref()
                                    .is_some_and(super::heuristics::is_background_wait_round);
                            match current_signature {
                                Some(sig) => {
                                    if polling_only || background_pending {
                                        // 正常等待：不计入停滞，保留墙钟/总超时兜底
                                        consecutive_no_content_iterations = 0;
                                        last_no_content_tool_signature = None;
                                    } else if last_no_content_tool_signature.as_deref()
                                        != Some(sig.as_str())
                                    {
                                        // 工具调用发生变化 → 正常进展，重置计数
                                        consecutive_no_content_iterations = 0;
                                        // 注意：不要在这里重置 last_wall_content_instant。
                                        // 墙钟按「工具是否真的成功执行」刷新（见 Executing 分支），
                                        // 而不是按"签名变了"刷新——否则失败的空转也能绕过检测。
                                        last_no_content_tool_signature = Some(sig);
                                    } else {
                                        // 重复相同工具调用 → 病态循环信号，递增
                                        consecutive_no_content_iterations += 1;
                                        last_no_content_tool_signature = Some(sig);
                                    }
                                }
                                None => {
                                    // 无工具调用、也非纯思考（例如空响应）→ 递增
                                    consecutive_no_content_iterations += 1;
                                    last_no_content_tool_signature = None;
                                }
                            }
                        }

                        // 自适应进度检查 nudge 已在 v1.0.633 移除：它与纯思考提醒、
                        // 重复工具自纠偏、低产出分级提示、无正文硬停四层重复，属于
                        // 用户明确要求削减的「过多干扰」。硬停路径保持不变。
                    }
                    // 推理推进判定被「低产出」与「落盘停滞」两个守卫共用；
                    // 它要对最多 8 条、每条 48K 字符的推理做 shingle 哈希，
                    // 每轮只算一次（此前两个守卫各算一次，等于双倍开销）。
                    // 两个守卫都关闭时不做任何计算（零开销）。
                    let reasoning_guard_needed = max_low_output_enabled
                        || (mutation_stall_applicable && !first_mutation_seen);
                    // 占位轮豁免堵漏（2026-12-26 17:55 会话）：模型每轮换措辞写
                    // 「我要停止占位、直接调用 memory_search」，8-gram 判重认为
                    // 是「新推理」→ 低产出计数每轮归零、落笔墙钟每轮复位，两条
                    // 守卫全程沉默（60 次占位约 15 分钟）。说「要停止占位」但
                    // 行动仍是占位＝没有推进：整批占位的轮次不认推理进展。
                    let placeholder_round = self
                        .last_inference_tool_calls
                        .as_deref()
                        .is_some_and(super::heuristics::is_placeholder_round);
                    let reasoning_progress = reasoning_guard_needed
                        && !placeholder_round
                        && super::heuristics::reasoning_has_new_content(&self.messages);
                    if max_low_output_enabled {
                        let iter_tools: Vec<(&str, bool)> = self
                            .last_inference_tool_calls
                            .as_ref()
                            .map(|tcs| {
                                tcs.iter()
                                    .map(|tc| {
                                        let name = tc.function.name.as_str();
                                        (name, self.is_readonly_tool(name))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        // v1.0.603：`run_command` 跑纯只读取证命令（git status/diff/log、
                        // grep、cat 等）时也算"只读轮"。否则模型每轮跑一次 git status
                        // 就把 low_output_iterations 归零，低产出守卫永不计数
                        // （2026-11-27 会话 17:30–17:43 共 94 次调用 0 次写入，
                        // 其中 34 次 git status，重放最长只有 26 轮，够不到 64）。
                        let readonly_probes: Vec<usize> = self
                            .last_inference_tool_calls
                            .as_ref()
                            .map(|tcs| {
                                tcs.iter()
                                    .enumerate()
                                    .filter(|(_, tc)| {
                                        if tc.function.name != "run_command" {
                                            return false;
                                        }
                                        let args: serde_json::Value =
                                            serde_json::from_str(&tc.function.arguments)
                                                .unwrap_or(serde_json::Value::Null);
                                        args.get("command")
                                            .and_then(|c| c.as_str())
                                            .map(|cmd| {
                                                super::heuristics::is_readonly_probe_command(cmd)
                                            })
                                            .unwrap_or(false)
                                    })
                                    .map(|(i, _)| i)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let content_chars = self
                            .last_inference_content
                            .as_deref()
                            .map(|c| c.trim().chars().count())
                            .unwrap_or(0);
                        // 轮询等待类工具（长编译/长批次期间的 check_command 等）不算
                        // "只读空转"：模型是在等真实任务完成，不是在反复推导。
                        // 框架自己引导的 `.sinocode/background/bg-N.log` 进度读取同理：
                        // 日志随进程推进而增长，逐次读它是官方建议的等待方式。
                        let iter_polling_only = (!iter_tools.is_empty()
                            && iter_tools
                                .iter()
                                .all(|(name, _)| is_wait_polling_tool(name)))
                            || self
                                .last_inference_tool_calls
                                .as_deref()
                                .is_some_and(super::heuristics::is_background_log_poll);
                        if iter_polling_only {
                            low_output_iterations = 0;
                            low_output_nudge_stage = 0;
                            low_output_seen_targets.clear();
                            low_output_directive_notified = false;
                        } else if is_low_output_iteration_with(
                            &iter_tools,
                            content_chars,
                            &readonly_probes,
                        ) {
                            // 判定「有效多轮探索」还是「重复探索」：
                            // ① 本轮出现此前没探查过的目标（新文件/新查询）；
                            // ② 上一轮工具结果确实带回了新信息（非空、非 no matches、
                            //    非重复占位）。
                            // 两者同时成立才暂停累计——大型项目的有效探索不应被
                            // 打断；只满足其一的（重复目标，或结果为空/无命中）仍计数。
                            // 只暂停、不归零：持续空转仍会推过阈值并硬停（不切模型）。
                            let iter_targets: Vec<String> = self
                                .last_inference_tool_calls
                                .as_ref()
                                .map(|tcs| {
                                    tcs.iter()
                                        .filter_map(|tc| {
                                            super::heuristics::readonly_call_target(
                                                &tc.function.name,
                                                &tc.function.arguments,
                                            )
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let novel_target = iter_targets
                                .iter()
                                .any(|t| !low_output_seen_targets.contains(t));
                            let informative =
                                super::heuristics::recent_tool_results_are_informative(
                                    &self.messages,
                                );
                            // 用户规则（2026-12-17）：推理只要有推进就不算空转。
                            // 本轮推理带来新内容（未复述更早的推理）时，即使全是
                            // 只读工具、正文很短，也按"有效推进"处理并归零。
                            if reasoning_progress {
                                low_output_iterations = 0;
                                low_output_nudge_stage = 0;
                                low_output_seen_targets.clear();
                                low_output_directive_notified = false;
                            } else if !(novel_target && informative) {
                                low_output_iterations += 1;
                            }
                            low_output_seen_targets.extend(iter_targets);
                        } else {
                            low_output_iterations = 0;
                            low_output_nudge_stage = 0;
                            low_output_seen_targets.clear();
                            low_output_directive_notified = false;
                        }

                        // 硬停：提醒与强制行动都已给过，仍连续只读空转且**没有
                        // 任何新目标/新信息/新推理** → 判定为真打转。
                        // 用户规则（2026-12-17）：阈值（默认 16）只提醒并强制行动，
                        // 4 倍阈值（默认 64）才止损；与"连续 64 次无正文迭代"同量级。
                        let low_output_stop =
                            super::heuristics::low_output_stop_threshold(max_low_output_iterations);
                        if low_output_iterations >= low_output_stop {
                            let reason = format!(
                                "连续 {} 轮只读探索且无实质产出（未修改任何文件，正文过短）",
                                low_output_iterations
                            );
                            // 只止损、不切模型（用户规则 2026-12-17）。
                            warn!(
                                "低产出空转守卫：{}，终止推理循环（阈值 {}，提醒阈值 {}）",
                                reason, low_output_stop, max_low_output_iterations
                            );
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning(format!(
                                    "{}。已多次提示收敛仍未推进，任务已自动停止。请把任务拆小或更换模型后重试。",
                                    reason
                                )))
                                .await;
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Error(format!(
                                    "任务已自动停止：{}",
                                    reason
                                )))
                                .await;
                            // v1.0.447：提前退出也要收口，别让占位停在「后台执行中」
                            self.settle_all_async_tools("任务已停止，不再等待后台任务")
                                .await;
                            return Ok((
                                AgentOutput::Error(format!("{}，已自动停止。", reason)),
                                self.messages.clone(),
                            ));
                        }

                        // 分阶段收敛提示（2026-11-20 18:01 GUI 会话立项）：
                        // 旧文案把"列结论"和"直接改代码"并列，缺决策门，模型据此
                        // 在 18:23 试修 B1、18:38 又回滚，多耗约 15 分钟。现在
                        // stage 0 要求交付结论 + 明确决策，并**同轮用 todo_write
                        // 落清单后立即执行**；stage 1+ 要求按清单行动或收尾。
                        // 2026-12-05 11:54 会话：旧 stage 0 的"本轮不要修改文件"
                        // 与任务提醒冲突，模型花整轮权衡后才继续探索，故已移除。
                        if let Some(nudge_at) = low_output_nudge_checkpoint(
                            max_low_output_iterations,
                            low_output_nudge_stage,
                        ) {
                            if low_output_iterations >= nudge_at {
                                let stage = low_output_nudge_stage;
                                let mut nudge = build_low_output_nudge(stage, nudge_at);
                                // 对标 DSH todo-reminder：模型反复推理常因每轮重新
                                // 推导计划。若已有 todo_write 清单，直接贴回提示，
                                // 让它按未完成项行动，而不是再做一轮全局权衡。
                                if let Some(anchor) = build_task_plan_anchor(
                                    &self.state.task_steps,
                                    &self.state.task_step_statuses,
                                    self.state.task_current,
                                ) {
                                    nudge.push_str(&anchor);
                                }
                                // 以 system 角色注入：user 角色会被 resolve_root_task_goal
                                // 当作"最近一条用户指令"回溯成继续包装器的目标（2026-11-16
                                // 01:08 会话：nudge 以 user 入史后目标回溯被污染）。
                                // 走一次性守卫通道：只投递一轮，不留进历史被逐轮复读。
                                self.push_guard_nudge(nudge);
                                if low_output_iterations >= max_low_output_iterations
                                    && !low_output_directive_notified
                                {
                                    low_output_directive_notified = true;
                                    let _ = self
                                        .event_tx
                                        .send(AgentStreamEvent::System(format!(
                                            "已连续 {} 轮只读探查且没有新信息，已要求模型立即落地改动或给出结论（阈值 {} 轮才停止）。",
                                            low_output_iterations, low_output_stop
                                        )))
                                        .await;
                                }
                                low_output_nudge_stage = low_output_nudge_stage.saturating_add(1);
                                info!(
                                    "低产出空转守卫：连续低产出迭代达 {}，已注入第 {} 阶段收敛提示（累计 {}）",
                                    nudge_at,
                                    stage + 1,
                                    low_output_iterations
                                );
                            }
                        }
                    }
                    // ── 首次写操作停滞守卫：推进判定（2026-12-20 会话事故）──────
                    // 必须放在 `Inferring` 分支内、`step_decide` 之前：
                    // `last_inference_tool_calls` 会被 `step_decide` `take()` 掉，
                    // 放到循环顶部读到的恒为 `None`（那会变成假接线）。
                    //
                    // 旧口径只在「首次成功写操作」时复位墙钟，于是「推理持续深入、
                    // 只读探索持续命中新信息」都被算成空转。这里补两类真实推进：
                    //   ① 本轮推理带来新内容（未复述更早轮次的方案）；
                    //   ② 本轮只读目标里有**此前没查过**的目标，且上一轮结果有信息量。
                    // 任一成立即复位墙钟与提示档位——提示要针对「连续无推进」，
                    // 而不是针对「累计耗时」。
                    if mutation_stall_applicable && !first_mutation_seen {
                        // 只读目标只提取一次：指纹判定与「已见目标」更新共用同一份
                        // （`run_command` 的目标要做命令族归一，重复提取等于双倍解析）。
                        let readonly_targets = self
                            .last_inference_tool_calls
                            .as_deref()
                            .map(super::heuristics::readonly_targets_of)
                            .unwrap_or_default();
                        let progress_fingerprint = super::heuristics::mutation_progress_fingerprint(
                            &self.messages,
                            &readonly_targets,
                            &mutation_stall_seen_targets,
                            reasoning_progress,
                        );
                        if progress_fingerprint.is_some()
                            && progress_fingerprint != mutation_stall_progress_fingerprint
                        {
                            debug!(
                                "首次写操作停滞守卫：检测到实质推进（新推理/新只读目标），复位计时"
                            );
                            mutation_stall_started = std::time::Instant::now();
                            mutation_stall_advisory_sent = false;
                            mutation_stall_directive_sent = false;
                            mutation_stall_progress_fingerprint = progress_fingerprint;
                        }
                        for target in readonly_targets {
                            mutation_stall_seen_targets.insert(target);
                        }
                        // 长时间大项目探索时防止无界增长（只用于「是否新目标」
                        // 判定，清空只会让下一轮重新计入，不改变止损语义）。
                        if mutation_stall_seen_targets.len() > 4096 {
                            mutation_stall_seen_targets.clear();
                        }
                    }
                    info!("Inferring 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Deciding => {
                    self.emit_state_change(AgentState::Deciding);
                    info!(
                        "进入 Deciding 状态，消息数={}, 迭代={}",
                        self.messages.len(),
                        self.state.iteration
                    );
                    if let Err(e) = self.step_decide().await {
                        let msg = format!("{}", e);
                        error!("Deciding 步骤失败: {}", msg);
                        // R9-BUG-003: 仅在 session_id 存在时发布事件
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "deciding", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    info!("Deciding 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Executing => {
                    self.emit_state_change(AgentState::Executing);
                    info!(
                        "进入 Executing 状态，消息数={}, 迭代={}",
                        self.messages.len(),
                        self.state.iteration
                    );
                    // 工具同步阻塞执行阶段：将这段"模型被长耗时工具阻塞"的时间从
                    // run 级无正文墙钟中扣除，避免合法长任务（打包/编译/安装）被误杀停；
                    // 同时保留对"纯思考/空转/病态工具循环"的兜底检测（见墙钟检查处）。
                    let exec_start = std::time::Instant::now();
                    // 本轮工具调用计数基线：用于判断执行阶段是否确有工具成功跑完
                    // （见下方 run 级「有效产出」墙钟的刷新条件）。
                    let tool_calls_before = self.state.tool_call_count;

                    // ── 工具执行阶段兜底（修复"run_command 卡死后一直转圈、停止无响应"）──
                    // 此前 step_execute() 是无外层超时、也不与取消令牌竞态的裸 `.await`：
                    // 一旦某个工具内部的 await 永不返回（未自护的 MCP/task/hook、或守护进程
                    // 持续占用管道的旧场景），run 级超时检查全停留在每轮状态机顶部无法执行，
                    // → Agent 无限"转圈"、输入/输出 Token 均为 0；用户点"停止"也因取消只
                    // 写入工具内部 select 而无反应，只能手工强制中断。
                    // 此处给工具阶段外包一层竞态：
                    //   ① 取消令牌 → "停止"按钮对任何卡死工具立即生效；
                    //   ② 前台上限 → 工具执行超过上限即强制中止返回，防止无限卡死。
                    // 被 drop 的 run_command future 会由 ProcessTreeChild::drop 回收整棵进程树；
                    // 已转入后台的命令仍留在 executor 后台表由看护轮询继续管理，不受影响。
                    // 工具阶段上限见 `TOOL_PHASE_WALL_SECS`（8h10m：run_command 上限 8h + 收尾余量）。
                    // 真正的失控工具先由各自的 default_timeout_secs 兜住；这里只防
                    // 「工具完全无视自身超时」的灾难性挂死。子代理批墙钟的余量护栏见 subagent/。
                    // step_err/step_aborted 是独立于 self 的局部变量，可在 select 分支内赋值
                    // （工具 future 持 &mut self，分支内不得触碰 self）。
                    let mut step_err: Option<crate::error::CoreError> = None;
                    let mut step_aborted = false;
                    {
                        // 内层作用域：让工具 future 在 select 结束后立即被 drop，
                        // 及时释放其对 self 的独占借用，外层才可安全继续访问 self。
                        let tool_cancel = self.cancellation_token.clone();
                        let tool_exec = self.step_execute();
                        tokio::pin!(tool_exec);
                        tokio::select! {
                            biased;
                            _ = tool_cancel.cancelled() => { step_aborted = true; }
                            r = &mut tool_exec => match r {
                                Ok(()) => {
                                    // §9-5：工具结果已落地，下一轮 BuildingPrompt 才触发轮次钩子
                                    pnt_turn_pending = true;
                                }
                                Err(e) => step_err = Some(e),
                            },
                            _ = tokio::time::sleep(std::time::Duration::from_secs(TOOL_PHASE_WALL_SECS)) => {
                                step_aborted = true;
                            }
                        };
                    }
                    // 工具 future 已被消费/丢弃，独占借用释放，可安全访问 self。
                    if let Some(e) = step_err {
                        let msg = format!("{}", e);
                        error!("Executing 步骤失败: {}", msg);
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "executing", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    if step_aborted {
                        let cancelled = self.cancellation_token.is_cancelled();
                        if cancelled {
                            warn!(
                                "Executing 阶段收到停止信号，已中止工具执行（不再等待工具自清理）"
                            );
                            // 配对被中止工具的前端事件，避免工具卡片永久转圈
                            self.emit_dangling_tool_finished("用户停止：工具执行被中止")
                                .await;
                        } else {
                            warn!(
                                "step_execute 未能在 {}s 兜底上限内返回，已强制中止工具执行（原工具 future 被丢弃、进程树由 Drop 回收）",
                                TOOL_PHASE_WALL_SECS
                            );
                            // 发 `Warning` 而非 `Error`：下面会补发 dangling
                            // ToolCallFinished 并回到下一轮 BuildingPrompt 继续，
                            // 属可恢复。GUI 把 `error` 当终态，会藏掉停止按钮、
                            // 写死 interruptReason，让仍在跑的后端无法中止。
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Warning(format!(
                                    "工具执行超过 {}s 兜底上限，系统已强制终止本次操作并恢复（可能是命令挂起或被守护进程阻塞）。",
                                    TOOL_PHASE_WALL_SECS
                                )))
                                .await;
                            // 为 Started 但永远等不到 Finished 的工具调用补发失败事件；
                            // 下一轮 BuildingPrompt 的 repair_unpaired_tool_calls 会补
                            // 占位 tool_result 保证 API 合法。
                            self.emit_dangling_tool_finished(&format!(
                                "工具阶段超过 {}s 兜底上限，执行被强制中止",
                                TOOL_PHASE_WALL_SECS
                            ))
                            .await;
                            // 当前仍卡在 Executing 且令牌未取消：交回给模型重新决策下一步，
                            // 而不是让状态机在未知扇区无限转圈。
                            self.state.state = AgentState::BuildingPrompt;
                        }
                    }
                    let exec_elapsed = exec_start.elapsed();
                    wall_tool_blocked += exec_elapsed;
                    // 长时间工具执行（编译/安装/全量测试）是真实工作，不是模型
                    // 只读空转；把它从「首次写操作」墙钟中扣除，避免合法长任务
                    // 在首次落笔前就被判停滞。小工具（读文件/grep）不扣，保持
                    // 对「读一点、想一会」空转的敏感度。
                    if exec_elapsed >= std::time::Duration::from_secs(60) {
                        mutation_stall_started += exec_elapsed;
                    }
                    // 产出感知总超时的滚动基准同步重置：有工具执行即视为有产出，
                    // 持续推进的长任务（打包/编译/安装等长工具）不会因固定墙钟被误杀停。
                    last_activity_instant = std::time::Instant::now();
                    // run 级「有效产出」墙钟：本轮确有工具成功执行完 → 属于真实推进，
                    // 刷新基准并清空阻塞累计。长编译/打包/轮询等待都由此排除在
                    // 「模型卡死 → 切换模型」的判定之外；只有连续失败/纯思考不动作
                    // 才会让墙钟继续累积。
                    if self.state.tool_call_count > tool_calls_before
                        && self.state.consecutive_tool_failures == 0
                    {
                        last_wall_content_instant = std::time::Instant::now();
                        wall_tool_blocked = std::time::Duration::ZERO;
                    }
                    // 首次成功写操作出现后，本次 run 内不再启用「迟迟不落笔」守卫。
                    // `task_mutation_observed` 只在 MUTATING_TOOL_NAMES 成功时置位
                    // （impl_finalize.rs），与权限/审批结果一致。
                    //
                    // 只在**首次**观测到写操作的那一轮做复位：该标记整轮 run 内保持
                    // true，若每轮都清空 pending，后续轮次里刚推入的守卫提示会在
                    // 下一次 step_prompt drain 之前被误删。
                    if self.task_mutation_observed && !first_mutation_seen {
                        first_mutation_seen = true;
                        // 成功落笔是**确定性推进**：低产出/只读取证类计数必须归零，
                        // 否则"还没有任何文件改动"的守卫会带着编辑前的旧计数继续
                        // 累加，在真正推进之后仍判定停滞（2026-12-09 会话：09:16:40
                        // 已成功改文件，09:18–09:22 仍反复注入"尚未修改任何文件"）。
                        low_output_iterations = 0;
                        low_output_nudge_stage = 0;
                        low_output_seen_targets.clear();
                        low_output_directive_notified = false;
                        mutation_stall_advisory_sent = false;
                        mutation_stall_directive_sent = false;
                        // 已投递/待投递的"尚未落笔"族提示全部作废。
                        self.clear_guard_nudges();
                    }
                    info!("Executing 步骤完成，当前状态={:?}", self.state.state);
                }

                AgentState::Compacting => {
                    self.emit_state_change(AgentState::Compacting);
                    // R-COMPACT-VISIBLE: 压缩提示已由 step_compact() 内部统一发送，
                    // 此处避免重复（用户只需要看到一句精简的提示）
                    if let Err(e) = self.step_compact().await {
                        let msg = format!("{}", e);
                        error!("Compacting 步骤失败: {}", msg);
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "compacting", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    // 压缩完成后保存 context_snapshot
                    self.save_context_snapshot().await;
                }

                AgentState::Responding => {
                    self.emit_state_change(AgentState::Responding);
                    // 收尾前兜底：若用户在本轮收尾前才「插话」（运行时补充指令），
                    // 迭代边界 drain_steering_queue 与 G14 工具后注入可能都已错过消费点，
                    // 直接收尾会让插话残留队列、指令得不到执行。发现未消费的软中断则
                    // 重新进入主循环（drain 后下一轮推理即把插话作为用户指令注入）。
                    if let Some(sid) = self.session_id.as_deref() {
                        if crate::soft_interrupt::pending_count(sid) > 0 {
                            // goal-round 续轮让路：用户插话优先于目标驱动，
                            // 本次续轮干净收口，队列留给下一用户轮次消费
                            //（不丢消息；外层驱动同样会因队列非空而停止续轮）。
                            if self.goal_turn_authority
                                == super::goal_lifecycle::GoalAuthority::GoalRound
                            {
                                info!(
                                    "goal-round 收尾发现用户插话，让出控制权（不注入、不再续轮）"
                                );
                            } else {
                                info!("收尾前发现未消费的插话软中断，重新进入主循环以执行用户指令");
                                self.drain_steering_queue().await;
                                continue;
                            }
                        }
                    }

                    // v1.0.456：压缩摘要回显防线（与上方插话重入同一模式：注入
                    // 纠正消息后 continue 重入主循环；digest_echo_retry_used 保证
                    // 每轮任务至多重试一次，不会循环）。实测 Done.output 与
                    // 会话末条 assistant 均为「[历史消息摘要: …]」原文——弱模型在
                    // 收尾轮把刚折叠注入的摘要复述成了"最终报告"。
                    if Self::is_compaction_digest_echo(&self.extract_final_response())
                        && !self.digest_echo_retry_used
                    {
                        self.digest_echo_retry_used = true;
                        warn!("最终回复是压缩摘要回显，注入纠正提示重入主循环重试一次");
                        self.messages.push(ChatMessage::user_injected(
                            "<system-reminder>你上一条回复输出的是上下文压缩摘要原文，而非任务总结，属无效回复。请基于本次实际工作（做了什么、修改/验证了哪些文件、结论与遗留问题）重新输出任务总结；严禁复述任何以「[历史消息摘要」或「[已压缩历史摘要]」开头的段落。</system-reminder>".to_string(),
                        ));
                        continue;
                    }

                    // ── 收尾前等待后台任务（异步 tool result 的兜底）──────────
                    // 模型已给出最终回复，但还有后台任务在飞（并行子代理 / 后台命令）。
                    // 此时若直接收尾，那些产出会被静默丢弃 —— 正是此前「子代理白跑」
                    // 的另一半成因。这里做**有界**等待：等到一个完成或最近 deadline
                    // 到期；拿到结果就回填并重入主循环，让模型基于真实结果继续。
                    //
                    // 有界性由两层保证：任务自身的 max_wait（默认 600s）与这里的
                    // 剩余总超时窗口；且每轮等待后任务必然从登记表移除（完成或放弃），
                    // 所以不会形成无限循环。
                    //
                    // v1.0.447：改成 while —— 一次 `wait_settle` 可能先捞到**非阻塞**
                    // 结果（后台命令跑完了），此时阻塞型任务（子代理批次）仍在飞，
                    // 若就此收尾会把它的结论一起放弃掉。循环直到「没有阻塞型任务」
                    // 或「等不到结果」为止。
                    let mut reenter_main_loop = false;
                    while self.has_blocking_async_tools() {
                        let remaining_budget = self
                            .config
                            .agent_timeout_secs
                            .saturating_sub(last_activity_instant.elapsed().as_secs());
                        // v1.0.517：等待上限尊重任务自身声明的 max_wait。此前写死
                        // ≤600s/轮，与 v1.0.476 把批次 max_wait 提到 1800s 脱节：
                        // 长批次必然在 600s 被「任务已收尾」收口放弃，且聚合结果
                        // 随 rx 丢弃（2026-10-28 会话实证：4+2 个探查子代理两批全丢）。
                        // 上限取阻塞任务里最长的剩余时间（仍受回合剩余预算封顶）；
                        // 任务自身 deadline 到期时由 wait_settle 以友好文案回收。
                        let hard_cap = std::time::Duration::from_secs(remaining_budget).min(
                            self.async_tools.blocking_max_remaining().unwrap_or(
                                std::time::Duration::from_secs(
                                    crate::async_tool::ASYNC_TOOL_MAX_WAIT_SECS,
                                ),
                            ),
                        );
                        // 即使 hard_cap 归零也走一次 wait_settle：其入场 poll 会把
                        // 刚好过期的任务以友好文案回收，避免「明明可回收却直接放弃」。
                        info!(
                            "收尾前等待后台任务：{} 个在飞（{}），上限 {}s",
                            self.async_tools.len(),
                            self.async_tools.pending_labels().join("、"),
                            hard_cap.as_secs()
                        );
                        let before = self.async_tools.len();
                        let wait_started = std::time::Instant::now();
                        let got = self.wait_async_tools_at_settlement(hard_cap).await;
                        // 等待本身是有效活动：不刷新会让「产出感知超时」
                        // 把这段时间算成模型卡死（后台任务跑 5 分钟很常见）。
                        last_activity_instant = std::time::Instant::now();
                        // 2026-12-20 会话事故：批次在飞时主循环不迭代，但
                        // `mutation_stall_started` 仍在走。本次实测 4 个只读子代理
                        // 批次阻塞 3228s，回填后第一次迭代墙钟从 0 一步跳到 2932s，
                        // 直接命中 4× 阈值硬停，提示一次都没发过。
                        // 等子代理/后台任务是**真实推进**（它们正在干活），必须
                        // 从「无落盘」墙钟里扣除；扣除后若本轮仍无推进才重新累计。
                        mutation_stall_started += wait_started.elapsed();
                        mutation_stall_advisory_sent = false;
                        mutation_stall_directive_sent = false;
                        if got {
                            // 拿到阻塞型结论：回到主循环让模型基于真实结果继续。
                            self.handle_event(AgentEvent::UserMessage(
                                "后台任务已有结果返回，请继续。".to_string(),
                            ))
                            .await?;
                            reenter_main_loop = true;
                            break;
                        }
                        // got == false 有两种情况，只能靠「登记表是否变短」区分：
                        //   ① 只回收到非阻塞结果（已回填）而阻塞型仍在飞 → 继续等
                        //   ② 什么都没收到（deadline / 预算耗尽）→ 必须退出，
                        //      否则 `has_blocking_async_tools()` 恒为真会死等。
                        if self.async_tools.len() >= before {
                            break;
                        }
                    }
                    if reenter_main_loop {
                        continue;
                    }
                    // 拿不到结果（已超时 / 预算耗尽 / 只剩非阻塞任务）→ 收口剩余任务，
                    // 把占位结果改写成可读说明，绝不给模型留一句「后台执行中」。
                    //
                    // v1.0.447：必须在 `has_blocking_async_tools()` 判断**之外**执行——
                    // 此前只在该分支内清理，纯后台命令的占位会带着「结果会自动回填」
                    // 的承诺被留在历史里，而回填再也不会发生。
                    self.settle_all_async_tools("任务已收尾，不再等待后台任务")
                        .await;

                    // Responding 状态下自动转换到 Idle
                    if let Err(e) = self.handle_event(AgentEvent::FinalResponse).await {
                        let msg = format!("{}", e);
                        error!("Responding 状态转换失败: {}", msg);
                        if let Some(sid) = self.session_id.as_deref() {
                            crate::event_bus::publish_error(sid, "responding", &msg);
                        }
                        self.state.error_message = Some(msg);
                        self.state.state = AgentState::Error;
                        continue;
                    }
                    // §9-4：Agent 即将 stop 时，若仍有用户补充消息在 soft_interrupt 队列，
                    // 对标 Pi `agent-loop.ts` 外层循环在 stop 前消费 `getFollowUpMessages`。
                    // 若命中则注入本轮上下文并继续主循环，而不是把新消息留到下一次 run。
                    let follow_ups = self.drain_follow_up_soft_interrupts().await;
                    if !follow_ups.is_empty() {
                        info!(
                            "FollowUp: agent 停止前到达 {} 条用户补充消息，继续处理而非结束本轮",
                            follow_ups.len()
                        );
                        self.inject_soft_interrupts(follow_ups);
                        self.state.state = AgentState::BuildingPrompt;
                        continue;
                    }
                    // 最终回复已在 step_decide 中提取
                    let mut final_text = self.extract_final_response();
                    // v1.0.336：归一化双份总结（长正文 + <summary-start> 精简块并存时
                    // 只保留规范块），防止前端把同一结论渲染两遍。归一化后同步回写
                    // 最后一条 assistant 消息，保证 Done 事件、持久化会话、上下文
                    // 三处内容一致（否则重开会话仍会看到双份）。
                    let normalized = Self::normalize_final_summary(&final_text);
                    if normalized != final_text {
                        final_text = normalized;
                        if let Some(last_assistant) = self
                            .messages
                            .iter_mut()
                            .rev()
                            .find(|m| m.role == "assistant")
                        {
                            last_assistant.content =
                                sinocode_models::types::MessageContent::Text(final_text.clone());
                        }
                    }

                    // 自动提交钩子（自动提交机制）
                    if self.config.auto_commit_after_task {
                        if let Err(e) = self.auto_commit().await {
                            warn!("自动提交失败: {}", e);
                        }
                    }

                    // 计算任务耗时（需在 final_text 移动前计算）
                    let elapsed_ms = run_start.elapsed().as_millis() as u64;
                    // 发送任务完成通知，需在 final_text 移动前调用
                    Self::notify_task_completed(self, &final_text, elapsed_ms).await;

                    // 任务正常完成：把现成最终回复沉淀为决策记忆（无额外 LLM 调用，失败不阻断）
                    self.auto_capture_if_enabled(&final_text, self.turn_had_tool_call)
                        .await;

                    // A1 任务图：终态由 `run` 外层统一收口（见 `run` 注释）。

                    let output = AgentOutput::Text(final_text);

                    // 发送会话统计（在 Done 之前）
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::SessionStats {
                            total_input_tokens: self.state.total_input_tokens,
                            total_output_tokens: self.state.total_output_tokens,
                            total_cost_usd: self.state.total_cost_usd,
                            tool_call_count: self.state.tool_call_count,
                            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
                            iteration_count: self.state.iteration,
                            elapsed_duration_ms: elapsed_ms,
                        })
                        .await;

                    // P0-1：轮次收尾触发 FinishTurn 钩子（Observer 模式，不阻塞）
                    self.trigger_finish_turn_hook().await;

                    // 任务正常结束：若已有任务步骤计划，将当前步推进到完成态，前端可据此勾选全部
                    if !self.state.task_steps.is_empty() {
                        self.state.task_current = self.state.task_steps.len();
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::TaskSteps {
                                steps: self.state.task_steps.clone(),
                                current: self.state.task_steps.len(),
                            })
                            .await;
                    }
                    // 不再生成无意义的兜底步骤（"步骤1、步骤2..."），
                    // 避免误导用户；前端会正确显示 "0/0 步已完成" 或直接隐藏进度条

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Done {
                            output: output.clone(),
                        })
                        .await;
                    // G7: 发布会话结束事件到 Event Bus
                    if let Some(sid) = &self.session_id {
                        crate::event_bus::publish_session_ended(
                            sid,
                            crate::event_bus::SessionEndReason::Completed,
                        );
                    }
                    info!("Agent Loop 正常结束，共迭代 {} 次", self.state.iteration);
                    // v1.0.503：移除死路的后台轮次摘要请求。预生成摘要唯一的消费方
                    // assemble_prepared_digest_summary 仍是 #[cfg(test)]，生产压缩只走
                    // LLM 管线；该调用每轮重放整个前缀却从不被使用（实测当日 5 次
                    // 调用、30 万 prompt token、约 20 万未命中），纯属成本与命中率损耗。
                    // v1.0.447：兜底收口（正常路径已在 Responding 收过，此处防的是
                    // UserInterrupt 等其它转入 Idle 的路径）：占位不留「后台执行中」。
                    self.settle_all_async_tools("任务已结束，不再等待后台任务")
                        .await;
                    // 返回前保存 context_snapshot
                    self.save_context_snapshot().await;
                    return Ok((output, self.messages.clone()));
                }

                AgentState::Error => {
                    let err_msg = self
                        .state
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "未知错误".to_string());

                    // 计算任务耗时
                    let elapsed_ms = run_start.elapsed().as_millis() as u64;

                    // 发送会话统计（即使在错误退出时也发送）
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::SessionStats {
                            total_input_tokens: self.state.total_input_tokens,
                            total_output_tokens: self.state.total_output_tokens,
                            total_cost_usd: self.state.total_cost_usd,
                            tool_call_count: self.state.tool_call_count,
                            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
                            iteration_count: self.state.iteration,
                            elapsed_duration_ms: elapsed_ms,
                        })
                        .await;

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(err_msg.clone()))
                        .await;
                    // G7: 发布会话结束事件到 Event Bus
                    if let Some(sid) = &self.session_id {
                        crate::event_bus::publish_session_ended(
                            sid,
                            crate::event_bus::SessionEndReason::Crashed,
                        );
                    }
                    // 发送任务失败通知
                    Self::notify_task_failed(self, &err_msg, elapsed_ms).await;

                    // A1 任务图：终态由 `run` 外层统一收口（见 `run` 注释）。

                    // v1.0.447：错误退出同样要收口，否则占位永远停在「后台执行中」
                    self.settle_all_async_tools("任务出错退出，不再等待后台任务")
                        .await;
                    // 返回前保存 context_snapshot
                    self.save_context_snapshot().await;
                    return Ok((AgentOutput::Error(err_msg), self.messages.clone()));
                }

                AgentState::Idle => {
                    // 不应该在这里到达 Idle，如果到达则返回错误
                    return Err(CoreError::Internal(
                        "Agent Loop 在非预期状态下到达 Idle".to_string(),
                    ));
                }

                AgentState::WaitingApproval => {
                    // 等待审批状态：阻塞等待外部审批信号
                    // 同时处理风险等级审批、执行器权限拒绝、doom_loop 三种场景
                    //
                    // 2026-12-20 会话事故（同类）：审批等待同样是「主循环不迭代」的
                    // 阻塞段。旧实现只在判定处 `about_to_write` 跳过，墙钟仍在走，
                    // 用户思考几分钟再批准就会被算成「只读空转」。这里记下等待
                    // 起点，分支结束时把这段时长从「无落盘」墙钟里扣除。
                    let approval_wait_started = std::time::Instant::now();

                    // PermissionRequest hook：进入审批等待即触发（生态对齐
                    // Claude Code 的 PermissionRequest；Observer，不阻断审批本身）。
                    // 工具名取本批第一个待审调用，审计/通知类脚本最常用它。
                    self.notify_lifecycle_hook(
                        HookEvent::PermissionRequest,
                        self.pending_tool_calls
                            .first()
                            .map(|tc| tc.function.name.as_str()),
                    )
                    .await;

                    // ── doom_loop 专用处理分支 ──
                    // 对标 MiMo-Code permission.ask({permission: "doom_loop"})
                    if self.pending_doom_loop {
                        // 执行器层 doom_loop 在第三次相同调用时就拒绝执行，Agent 层
                        // `step_decide` 的同一检查通常还没看到 3 条签名。自纠偏提示
                        // 必须在这条实际路径上补，否则模型只能看到用户审批结果、
                        // 看不到「你在原样重复，请换下一步或收尾」的可读要求。
                        let (repeat_tool, repeat_count) = {
                            let recent = &self.state.recent_tool_signatures;
                            match recent.back() {
                                Some(last) => {
                                    let count = recent
                                        .iter()
                                        .rev()
                                        .take_while(|s| s.as_str() == last.as_str())
                                        .count();
                                    let name = last
                                        .split_once(':')
                                        .map(|(name, _)| name)
                                        .unwrap_or(last.as_str())
                                        .to_string();
                                    (name, count)
                                }
                                None => (
                                    self.pending_tool_calls
                                        .first()
                                        .map(|tc| tc.function.name.clone())
                                        .unwrap_or_default(),
                                    self.state.loop_detection_threshold,
                                ),
                            }
                        };
                        // 进入本分支即已判定 doom（执行器阈值可与 Agent 层不同），
                        // 不再用 Agent 阈值二次过滤，否则执行器先触发时提示会被吞掉。
                        self.emit_repeat_tool_advisory(&repeat_tool, repeat_count)
                            .await;

                        let decision = if let Some(ref mut approval_rx) = self.approval_rx {
                            // 使用 select! 同时监听审批信号和取消令牌，
                            // 避免在 approval_rx.recv().await 上无限阻塞
                            // biased 确保取消信号优先于审批消息，保证取消即时性
                            tokio::select! {
                                biased;
                                _ = self.cancellation_token.cancelled() => {
                                    info!("doom_loop 审批等待被取消（cancellation_token）");
                                    None
                                }
                                d = approval_rx.recv() => d,
                            }
                        } else {
                            warn!("未设置审批通道，doom_loop 自动拒绝");
                            None
                        };

                        self.pending_doom_loop = false;

                        match decision {
                            Some(ApprovalDecision::Approved)
                            | Some(ApprovalDecision::ApprovedAll)
                            // v1.0.437：doom_loop 场景下「加入白名单某路径」同样
                            // 表达「允许继续」，走同一批准分支即可
                            // （路径白名单本身已在 WaitingApproval 分支写入）。
                            | Some(ApprovalDecision::ApprovedWithPath { .. })
                            // 引擎归一 B0：命令级/会话级放行同样表达「允许继续」。
                            | Some(ApprovalDecision::ApprovedCommand { .. })
                            | Some(ApprovalDecision::ApprovedSession) => {
                                info!("用户批准 doom_loop 继续，清空循环状态");
                                // 清空 Agent 层循环检测状态
                                self.state.recent_tool_signatures.clear();
                                self.state.loop_detection_count = 0;
                                self.state.failed_approaches.clear();
                                self.pending_permission_denied.clear();

                                // 清空 Executor 层 doom_loop 历史
                                // （避免 Executor 的 check_doom_loop 再次拒绝已批准的工具）
                                self.executor.clear_doom_loop_history().await;

                                // 工具级放行改由执行器的授权 API 承载（与 TUI §9.10 同一份机制）：
                                // - 普通「允许 / 允许该路径」：approve_once 守卫存入 approval_grants，
                                //   step_execute 结束时 drop 撤销（R16-DEEP-041 的生命周期由守卫承载）；
                                // - ApprovedAll：approve_for_session（不撤销），工具另进 trusted_tools。
                                // - ApprovedCommand { command }：按 2422-2431 同口径——
                                //   工具 approve_once(name, None) + 会话放行命令（不落持久化规则），
                                //   避免用户确认过的命令被 is_command_allowed 再次拦下（B0 语义）。
                                // - ApprovedSession：同 ApprovedAll 的会话放行，但不进 trusted_tools。
                                // - ApprovedWithPath：approve_once(name, None)（路径白名单已独立写入）。
                                // Executor 的 check_doom_loop 在 runtime_overrides 检查之后，
                                // 放行后不再拦截。
                                let decision_kind = match decision {
                                    Some(ApprovalDecision::ApprovedAll) | Some(ApprovalDecision::ApprovedSession) => "session",
                                    Some(ApprovalDecision::ApprovedCommand { ref command }) => {
                                        // 把用户确认过的这条命令写进会话放行集（不落规则）
                                        self.executor.approve_command_for_session(Some(command));
                                        "once"
                                    }
                                    _ => "once",
                                };
                                for tc in &self.pending_tool_calls {
                                    let name = tc.function.name.clone();
                                    if decision_kind == "session" {
                                        self.executor.approve_for_session(&name, None);
                                    } else {
                                        self.approval_grants
                                            .push(self.executor.approve_once(&name, None));
                                    }
                                }

                                // ApprovedAll：将工具加入持久化信任列表
                                if matches!(decision, Some(ApprovalDecision::ApprovedAll)) {
                                    for tc in &self.pending_tool_calls {
                                        self.config.trusted_tools.insert(tc.function.name.clone());
                                    }
                                    if let Err(e) = self.save_trusted_tools().await {
                                        warn!("保存信任工具失败: {}", e);
                                    }
                                }

                                // pending_tool_calls 保留，fire UserApproved → Executing
                                self.handle_event(AgentEvent::UserApproved).await?;
                            }
                            Some(ApprovalDecision::Rejected { reason }) => {
                                info!("用户拒绝 doom_loop: {}，注入策略调整提示", reason);
                                // PermissionDenied hook（生态对齐；Observer）
                                self.notify_lifecycle_hook(
                                    HookEvent::PermissionDenied,
                                    self.pending_tool_calls.first().map(|tc| tc.function.name.as_str()),
                                )
                                .await;
                                // 为 pending_tool_calls 添加 tool_result 反馈
                                // （避免孤儿 tool_calls 导致 API 400 错误）
                                for tc in &self.pending_tool_calls {
                                    let feedback = format!(
                                        "工具 '{}' 的执行被用户拒绝（doom_loop 检测）。\
                                         请换一种方法或检查上次工具返回的结果，避免重复相同操作。",
                                        tc.function.name
                                    );
                                    self.messages
                                        .push(ChatMessage::tool_result(&tc.id, &feedback));
                                }
                                // 记录循环状态
                                self.state.loop_detection_count += 1;
                                let loop_desc = self
                                    .pending_tool_calls
                                    .iter()
                                    .map(|tc| tc.function.name.clone())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                self.state
                                    .failed_approaches
                                    .push(format!("重复调用: {}", loop_desc));
                                // R17-DEEP-002: 限制 failed_approaches 长度，防止无界增长
                                // （与其他 push 点保持一致，最多保留 5 条）
                                if self.state.failed_approaches.len() > 5 {
                                    self.state.failed_approaches.remove(0);
                                }
                                self.state.recent_tool_signatures.clear();

                                // 注入策略调整提示
                                let strategy_hint =
                                    generate_strategy_hint(&self.state.failed_approaches);
                                self.messages.push(ChatMessage::system(&strategy_hint));

                                // 多次循环拒绝，建议用户介入
                                if self.state.loop_detection_count >= 3 {
                                    warn!("doom_loop 循环次数过多，建议用户介入");
                                    self.messages.push(ChatMessage::system(
                                        "检测到多次循环尝试，建议用户提供更明确的指示或检查任务是否可行。"
                                    ));
                                    self.state.loop_detection_count = 0;
                                    self.state.failed_approaches.clear();
                                }

                                // 清空待执行工具，不标记为拒绝（不走 Executing）
                                self.pending_tool_calls.clear();
                                self.pending_permission_denied.clear();
                                // 直接回到 BuildingPrompt 重新推理
                                self.transition_to(AgentState::BuildingPrompt, None);
                            }
                            None => {
                                info!("doom_loop 审批通道关闭，自动拒绝");
                                // 为 pending_tool_calls 添加 tool_result 反馈
                                for tc in &self.pending_tool_calls {
                                    let feedback = format!(
                                        "工具 '{}' 的执行被拒绝（doom_loop 检测，审批通道关闭）。",
                                        tc.function.name
                                    );
                                    self.messages
                                        .push(ChatMessage::tool_result(&tc.id, &feedback));
                                }
                                // 同 Rejected 处理
                                self.state.loop_detection_count += 1;
                                let loop_desc = self
                                    .pending_tool_calls
                                    .iter()
                                    .map(|tc| tc.function.name.clone())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                self.state
                                    .failed_approaches
                                    .push(format!("重复调用: {}", loop_desc));
                                // R17-DEEP-002: 限制 failed_approaches 长度，防止无界增长
                                if self.state.failed_approaches.len() > 5 {
                                    self.state.failed_approaches.remove(0);
                                }
                                self.state.recent_tool_signatures.clear();

                                let strategy_hint =
                                    generate_strategy_hint(&self.state.failed_approaches);
                                self.messages.push(ChatMessage::system(&strategy_hint));

                                if self.state.loop_detection_count >= 3 {
                                    warn!("doom_loop 循环次数过多，建议用户介入");
                                    self.messages.push(ChatMessage::system(
                                        "检测到多次循环尝试，建议用户提供更明确的指示或检查任务是否可行。"
                                    ));
                                    self.state.loop_detection_count = 0;
                                    self.state.failed_approaches.clear();
                                }

                                self.pending_tool_calls.clear();
                                self.pending_permission_denied.clear();
                                self.transition_to(AgentState::BuildingPrompt, None);
                            }
                        }
                    } else if let Some(ask_call_id) = self.pending_user_input.take() {
                        // ── ask_user 用户输入等待分支 ──
                        // 等待用户在 UI 上选择/输入回答，收到后注入 user 消息并继续循环。
                        // 与审批分支共用 WaitingApproval 状态，通过 pending_user_input 区分。
                        // 对标 DSH timed 模式：可选 timeout_secs 让等待有界。
                        // biased 顺序：取消 > 用户回答 > 超时，保证取消即时、且
                        // 已到达的回答不会被超时抢走。
                        let timeout = self.pending_user_input_timeout.take();
                        let (answer, timed_out) =
                            if let Some(ref mut user_input_rx) = self.user_input_rx {
                                if let Some(duration) = timeout {
                                    tokio::select! {
                                        biased;
                                        _ = self.cancellation_token.cancelled() => {
                                            info!("ask_user 等待被取消（cancellation_token）");
                                            (None, false)
                                        }
                                        a = user_input_rx.recv() => (a, false),
                                        _ = tokio::time::sleep(duration) => (None, true),
                                    }
                                } else {
                                    (
                                        tokio::select! {
                                            biased;
                                            _ = self.cancellation_token.cancelled() => {
                                                info!("ask_user 等待被取消（cancellation_token）");
                                                None
                                            }
                                            a = user_input_rx.recv() => a,
                                        },
                                        false,
                                    )
                                }
                            } else {
                                warn!("未设置用户输入通道，ask_user 自动取消");
                                (None, false)
                            };

                        if timed_out {
                            // 超时返回 pending 结果（而不是失败）：问题仍可被用户
                            // 稍后回答，模型应继续当前任务，不要重复提问。
                            // 对标 DSH `TimedUserQuestionResult`：先给稳定的 JSON
                            // `{"pending":true,"callId":...}`，再给自然语言说明。
                            let pending_text = format!(
                                "{{\"pending\":true,\"callId\":\"{}\"}}\n\
                                 [ask_user 等待超时；问题仍可由用户稍后回答，模型应继续当前任务，不要重复提问。]",
                                ask_call_id
                            );
                            self.pending_timed_question = Some(ask_call_id.clone());
                            let mut replaced = false;
                            for msg in &mut self.messages {
                                if msg.role == "tool"
                                    && msg.tool_call_id.as_deref() == Some(ask_call_id.as_str())
                                {
                                    msg.content = sinocode_models::types::MessageContent::text(
                                        pending_text.clone(),
                                    );
                                    replaced = true;
                                    break;
                                }
                            }
                            if !replaced {
                                self.messages.push(ChatMessage::user_injected(pending_text));
                            }
                            info!("ask_user 超时返回 pending 结果: {}", ask_call_id);
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolCallFinished {
                                    call_id: ask_call_id.clone(),
                                    tool_name: "ask_user".to_string(),
                                    success: true,
                                    duration_ms: 0,
                                    error_message: None,
                                    recoverable: false,
                                })
                                .await;
                            self.transition_to(AgentState::BuildingPrompt, None);
                        } else {
                            match answer {
                                Some(answer) => {
                                    let answer_trimmed = answer.trim().to_string();
                                    info!("收到 ask_user 用户输入: {}", answer_trimmed);
                                    // `exit_plan_mode` 的确认答复走专用结算：批准则退出计划模式
                                    // 并把计划正文交回模型，其余作为继续规划的反馈。
                                    // 结算后不再把确认语当自由提问答案追加 user 消息。
                                    if self.settle_exit_plan_answer(&ask_call_id, &answer_trimmed) {
                                        self.transition_to(AgentState::BuildingPrompt, None);
                                    } else {
                                        // 把回答写回 tool_result，替代 `[等待用户输入]` 占位。
                                        // 这既让本轮模型看到结构化答案，也让跨进程投影
                                        // （ask_user_projection）据此判定问题已 settled，
                                        // 重开会话后不会再显示为可回答卡片。
                                        for msg in &mut self.messages {
                                            if msg.role == "tool"
                                                && msg.tool_call_id.as_deref()
                                                    == Some(ask_call_id.as_str())
                                            {
                                                msg.content =
                                                    sinocode_models::types::MessageContent::text(
                                                        answer_trimmed.clone(),
                                                    );
                                                break;
                                            }
                                        }
                                        // 发送工具调用完成事件（前端据此将卡片标记为已回答）
                                        let _ = self
                                            .event_tx
                                            .send(AgentStreamEvent::ToolCallFinished {
                                                call_id: ask_call_id.clone(),
                                                tool_name: "ask_user".to_string(),
                                                success: true,
                                                duration_ms: 0,
                                                error_message: None,
                                                recoverable: false,
                                            })
                                            .await;
                                        // 将用户回答作为 user 消息注入，模型据此继续
                                        self.messages.push(ChatMessage::user(&answer_trimmed));
                                        self.transition_to(AgentState::BuildingPrompt, None);
                                    }
                                }
                                None => {
                                    // 用户取消或通道关闭：结束本轮（取消令牌已触发时，
                                    // 主循环顶部会检测到并优雅返回）
                                    info!("ask_user 等待被取消或通道关闭，结束本轮");
                                    // 计划确认被取消：清掉待结算标记，计划模式保持开启。
                                    if let Some((plan_call_id, _)) = self.pending_exit_plan.take() {
                                        if plan_call_id == ask_call_id {
                                            for msg in &mut self.messages {
                                                if msg.role == "tool"
                                                    && msg.tool_call_id.as_deref()
                                                        == Some(ask_call_id.as_str())
                                                {
                                                    msg.content =
                                                        sinocode_models::types::MessageContent::text(
                                                            "[Plan Mode] 计划确认被取消，计划模式保持开启。",
                                                        );
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    let _ = self
                                        .event_tx
                                        .send(AgentStreamEvent::ToolCallFinished {
                                            call_id: ask_call_id.clone(),
                                            tool_name: "ask_user".to_string(),
                                            success: false,
                                            duration_ms: 0,
                                            error_message: Some(
                                                "ask_user 被取消或通道关闭".to_string(),
                                            ),
                                            recoverable: true,
                                        })
                                        .await;
                                    self.transition_to(AgentState::BuildingPrompt, None);
                                }
                            }
                        }
                    } else {
                        // ── 常规审批处理（风险等级审批 / 执行器权限拒绝）──
                        if let Some(ref mut approval_rx) = self.approval_rx {
                            // 使用 select! 同时监听审批信号和取消令牌，
                            // 避免在 approval_rx.recv().await 上无限阻塞
                            // biased 确保取消信号优先于审批消息，保证取消即时性
                            let decision = tokio::select! {
                                biased;
                                _ = self.cancellation_token.cancelled() => {
                                    info!("常规审批等待被取消（cancellation_token）");
                                    None
                                }
                                d = approval_rx.recv() => d,
                            };
                            match decision {
                                Some(ApprovalDecision::Approved) => {
                                    info!("用户批准操作，进入执行状态");
                                    // 待审批工具的放行交给执行器（与 TUI §9.10 同一份机制）：
                                    // approve_once 守卫承载工具名 + 命令级的临时放行，
                                    // step_execute 结束时 drop 撤销（Approved 仅授权本次，
                                    // 不应永久跳过权限检查）。守卫的 added 语义保证不撤销
                                    // 既有授权（trusted_tools 同步进来的名字不受影响）。
                                    for tc in &self.pending_tool_calls {
                                        let name = tc.function.name.clone();
                                        let cmd = extract_pending_command(tc);
                                        self.approval_grants.push(
                                            self.executor.approve_once(&name, cmd.as_deref()),
                                        );
                                    }
                                    // 沙箱门不认执行器的临时放行：本轮被沙箱 Ask 拦下的
                                    // 操作要单独回记，否则批准完还是重复弹窗。
                                    self.grant_sandbox_once_for_pending().await;
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::ApprovedWithPath { path_pattern }) => {
                                    // v1.0.437：把用户确认过的**路径模式**加入白名单。
                                    //
                                    // 与 `ApprovedAll` 的关键差异：**不**把工具名加入
                                    // trusted_tools / runtime_overrides —— 那会把该工具
                                    // 触及的所有路径一并放行，远超用户确认的范围。
                                    // 这里只放行用户点名的那个路径（或目录）。
                                    info!("用户批准并将路径加入白名单: {}", path_pattern);
                                    let pattern = path_pattern.trim();
                                    if pattern.is_empty() {
                                        warn!("路径白名单模式为空，回退为本次允许");
                                        // 空模式等价于 Approved：仅本次放行（守卫随后撤销）
                                        for tc in &self.pending_tool_calls {
                                            let name = tc.function.name.clone();
                                            let cmd = extract_pending_command(tc);
                                            self.approval_grants.push(
                                                self.executor.approve_once(&name, cmd.as_deref()),
                                            );
                                        }
                                    } else {
                                        self.executor.context().allow_path(pattern);
                                        // 持久化到项目 .sinocode/，跨会话生效
                                        if let Err(e) = self.save_path_allowlist().await {
                                            warn!("保存路径白名单失败: {}", e);
                                        }
                                    }
                                    // 命令类工具额外按既有机制放行命令本身。
                                    // 只放命令、不插工具名（上面的守卫只在空模式回退时才产生）：
                                    // 与「不把工具名加入 trusted_tools / runtime_overrides」的
                                    // 范围承诺一致。
                                    for tc in &self.pending_tool_calls {
                                        let cmd = extract_pending_command(tc);
                                        self.executor.approve_command_for_session(cmd.as_deref());
                                    }
                                    // 「允许该路径」也是对本轮沙箱 Ask 的批准，同样回记
                                    self.grant_sandbox_once_for_pending().await;
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::ApprovedAll) => {
                                    info!("用户批准本次及后续同类操作（加入白名单）");
                                    // 启用自动审批低风险操作，后续不再弹出审批提示
                                    self.config.auto_approve_low_risk = true;
                                    // 内存放行交给执行器：approve_for_session 插工具名（不撤销，
                                    // 与 trusted 持久化同效）并放行命令；trusted_tools / 命令规则的
                                    // 跨会话持久化仍是本分支自己的事。
                                    // 收集需持久化的命令，await 前不持写锁，
                                    // 避免持 std::sync::RwLockWriteGuard 跨 await 导致 future !Send
                                    // 去重 + 过滤空串：同一命令多次出现只写一条规则，
                                    // 空串写进 permissions.json 会成为通配规则（沙箱 check_command
                                    // 命中即放行），等价于绕过命令审批。
                                    let mut persist_commands: Vec<String> = Vec::new();
                                    for tc in &self.pending_tool_calls {
                                        let tool_name = tc.function.name.clone();
                                        self.config.trusted_tools.insert(tool_name.clone());
                                        let cmd = extract_pending_command(tc);
                                        self.executor
                                            .approve_for_session(&tool_name, cmd.as_deref());
                                        if let Some(cmd) = cmd {
                                            if !cmd.trim().is_empty()
                                                && !persist_commands.iter().any(|c| c == &cmd)
                                            {
                                                persist_commands.push(cmd);
                                            }
                                        }
                                    }
                                    // 持久化审批规则：跨会话生效，
                                    // 沙箱 check_command 命中即自动放行
                                    for cmd in &persist_commands {
                                        self.add_persistent_command_rule(cmd).await;
                                    }
                                    // 持久化信任列表
                                    if let Err(e) = self.save_trusted_tools().await {
                                        warn!("保存信任工具失败: {}", e);
                                    }
                                    self.grant_sandbox_once_for_pending().await;
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::ApprovedCommand { command }) => {
                                    // 引擎归一 B0（对标 TUI `[c]`）：只把用户当下确认的
                                    // 这一条命令写成 Tool(command) 规则，持久化跨会话生效；
                                    // 不放宽整个工具名。用于本次执行的放行仍走 approve_once。
                                    info!("用户批准并持久化放行该命令: {}", command);
                                    if !command.trim().is_empty() {
                                        self.add_persistent_command_rule(&command).await;
                                        self.executor.approve_command_for_session(Some(&command));
                                    }
                                    for tc in &self.pending_tool_calls {
                                        let name = tc.function.name.clone();
                                        let cmd = extract_pending_command(tc);
                                        self.approval_grants.push(
                                            self.executor.approve_once(&name, cmd.as_deref()),
                                        );
                                    }
                                    self.grant_sandbox_once_for_pending().await;
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::ApprovedSession) => {
                                    // 引擎归一 B0（对标 TUI `[a]`）：本会话内同类操作放行，
                                    // 由执行器 approve_for_session 承载（不撤销、不落盘），
                                    // 进程退出即失效；不写 trusted_tools / 命令规则。
                                    info!("用户批准本会话内同类操作（不持久化）");
                                    for tc in &self.pending_tool_calls {
                                        let name = tc.function.name.clone();
                                        let cmd = extract_pending_command(tc);
                                        self.executor.approve_for_session(&name, cmd.as_deref());
                                    }
                                    self.grant_sandbox_once_for_pending().await;
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserApproved).await?;
                                }
                                Some(ApprovalDecision::Rejected { reason }) => {
                                    info!("用户拒绝操作: {}", reason);
                                    // PermissionDenied hook（生态对齐；Observer）。
                                    // 先于 pending_tool_calls 清空触发，取得到工具名。
                                    self.notify_lifecycle_hook(
                                        HookEvent::PermissionDenied,
                                        self.pending_tool_calls
                                            .first()
                                            .map(|tc| tc.function.name.as_str()),
                                    )
                                    .await;
                                    // 将被拒绝的工具调用标记为拒绝，但继续循环
                                    // 让模型收到拒绝反馈后调整策略，而非直接终止
                                    self.pending_rejected_ids = self
                                        .pending_tool_calls
                                        .iter()
                                        .map(|tc| tc.id.clone())
                                        .collect();
                                    self.pending_tool_calls.clear();
                                    self.pending_permission_denied.clear();
                                    // 不再返回 Error 终止循环，而是继续执行步骤
                                    // step_execute 会为被拒绝的工具添加反馈消息
                                    self.handle_event(AgentEvent::UserRejected).await?;
                                }
                                None => {
                                    // Channel 已关闭，视为拒绝，继续循环
                                    warn!("审批 channel 已关闭，自动拒绝操作");
                                    self.pending_rejected_ids = self
                                        .pending_tool_calls
                                        .iter()
                                        .map(|tc| tc.id.clone())
                                        .collect();
                                    self.pending_tool_calls.clear();
                                    self.pending_permission_denied.clear();
                                    self.handle_event(AgentEvent::UserRejected).await?;
                                }
                            }
                        } else {
                            // 没有 approval_rx，无法等待审批，拒绝操作但继续循环
                            warn!("未设置审批通道，自动拒绝操作");
                            self.pending_rejected_ids = self
                                .pending_tool_calls
                                .iter()
                                .map(|tc| tc.id.clone())
                                .collect();
                            self.pending_tool_calls.clear();
                            self.pending_permission_denied.clear();
                            self.handle_event(AgentEvent::UserRejected).await?;
                        }
                    }
                    // 审批等待属于「用户决策时间」，不是模型空转：从「无落盘」
                    // 墙钟里扣除，并复位提示档位（批准后模型是新的一轮推进）。
                    mutation_stall_started += approval_wait_started.elapsed();
                    mutation_stall_advisory_sent = false;
                    mutation_stall_directive_sent = false;
                }
            }
        }
    }
}
