// =============================================================================
// SinoCode Core - Agent Loop: 步骤：构建提示词
// =============================================================================

use super::*;
use crate::context::prompt_sections;

impl AgentLoop {
    // =========================================================================
    // 各步骤实现
    // =========================================================================

    /// 步骤：构建 Prompt
    ///
    /// 使用 ContextManager 的 PromptBuilder 按分层顺序构建发送给模型的消息列表，
    /// 检查是否需要压缩，然后推进到推理状态。
    pub(super) async fn step_build_prompt(&mut self) -> CoreResult<()> {
        trace!("步骤: 构建 Prompt");

        // 每轮迭代开始时同步实时历史镜像（若宿主安装了）。
        // 此时上一轮的工具调用与结果已全部 push 进 self.messages，
        // 宿主若在推理中途中止，就能从镜像里拿到这些成果并回填会话历史。
        self.sync_messages_mirror();

        // ── 注入后台任务完成提醒 ────────────────────────────────────────
        // 异步工具的结果已就地回填到对应 tool_result，但模型可能正忙着别的
        // 事、未必注意到；这里补一行提醒，明确「结果已到达 + 不要重复派发」。
        let nudges = self.take_async_nudges();
        if !nudges.is_empty() {
            let notice = nudges.join("\n");
            self.messages.push(ChatMessage::user_injected(notice));
        }

        // 调试日志：记录构建 Prompt 时的状态
        {
            let msg_count = self.messages.len();
            let state = &self.state.state;
            info!(
                "step_build_prompt 开始：当前状态={:?}, 消息数={}, 迭代={}",
                state, msg_count, self.state.iteration
            );
        }

        // UserPromptSubmit hook：用户提交消息后触发，Hook 可拒绝执行。
        //
        // 去重：`step_build_prompt` 在主循环每轮迭代都会重新构建提示词，若在此无条件
        // 派发，一次提交会按迭代次数重复触发 Hook（实测 3 次）。一份用户输入只派发一次，
        // 标记在 `last_user_input` 赋值处复位。
        let mut hook_rejected = false;
        let mut rejection_reason = String::new();
        if !self.user_prompt_hook_fired {
            if let Some(ref hook_manager) = self.state.hook_manager {
                self.user_prompt_hook_fired = true;
                let user_input = self.last_user_input.clone().unwrap_or_default();
                let context = HookContext {
                    event: HookEvent::UserPromptSubmit,
                    tool_name: None,
                    tool_args: None,
                    tool_result: None,
                    user_input: Some(user_input),
                    session_id: None,
                    file_path: None,
                    turn_iteration: None,
                    turn_stats: None,
                    provider_observation: None,
                };
                // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
                // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
                // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
                // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
                let results = {
                    let hm = hook_manager.read().await;
                    hm.execute_hooks(HookEvent::UserPromptSubmit, &context)
                        .await
                };
                // 读锁已释放
                if !sinocode_plugins::hooks::results_should_proceed(&results) {
                    rejection_reason = sinocode_plugins::hooks::results_denial_reason(&results)
                        .unwrap_or("Hook 拒绝")
                        .to_string();
                    hook_rejected = true;
                }
            }
        }
        if hook_rejected {
            warn!("UserPromptSubmit Hook 拒绝了执行: {}", rejection_reason);
            self.state.state = AgentState::Error;
            self.state.error_message = Some(format!("Hook 拒绝了用户输入: {}", rejection_reason));
            return Ok(());
        }

        // ── v1.0.316 B2：每轮注入 todo 清单状态 ──
        // 让模型每轮都能看到自己的进度：[x] N 已完成 / [~] M 进行中 / [ ] P 待完成
        // v1.0.322：
        //   ① 角色从 developer 改为 system——developer 角色会原样发给 OpenAI 兼容 API，
        //      DeepSeek/MiMo 等国内提供商只接受 system/user/assistant/tool，可能直接 400；
        //   ② total==0（本任务未使用 todo_write，含旧版本遗留）时移除残留进度消息，
        //      避免上个任务的进度污染新任务。
        // v1.0.402（缓存修复）：旧实现把进度提示 push 成历史中的 system 消息并每轮
        //   原位改写——todo 状态（待办/进行中/完成）几乎每轮都变，该消息位于历史中部，
        //   其字节每轮变化会击穿其后全部历史的前缀缓存；且该消息在同次构建稍后会被
        //   「移除尾部 system」逻辑弹出，模型实际收不到（v1.0.322 起的事实死代码）。
        //   现改为：始终清除历史中的残留进度消息，仅把最新清单放入 dynamic_parts
        //   （Tier3，provider 发送层重定位到当轮最后一条 user，不落在任何稳定前缀里）。
        let mut todo_progress_hint: Option<String> = None;
        {
            let (pending, in_progress, completed, total) = self.extract_todo_write_status();
            if total > 0 {
                todo_progress_hint = Some(format!(
                    "【当前任务进度】\n完成 {} | 进行中 {} | 待完成 {} | 总计 {}\n\
                     记得更新 todo_write；结束前确认待完成项都已处理。",
                    completed, in_progress, pending, total
                ));
                debug!(
                    "todo 进度提示将随动态后缀注入: {}/{}/{}",
                    completed, in_progress, pending
                );
            }
            // 无论本轮是否有活动 todo，都清除历史内残留的进度提示（旧任务/旧版本注入），
            // 避免一条固定的过期 system 留在历史中部；最新状态由动态后缀每轮承载。
            let before_len = self.messages.len();
            self.messages.retain(|m| {
                !(m.role == "system" || m.role == "developer")
                    || !m.content.as_text().starts_with("【当前任务进度】")
            });
            if self.messages.len() != before_len {
                debug!("已从历史中移除旧的 todo 进度提示消息，改由动态后缀承载");
            }
        }

        // B5: 消息条数硬上限保护（防止 token 压缩未触发但消息堆积导致内存增长）
        // 当消息数超过 500 条时，强制触发压缩，避免内存线性增长
        const MAX_MESSAGES_BEFORE_FORCE_COMPACT: usize = 500;
        if self.messages.len() > MAX_MESSAGES_BEFORE_FORCE_COMPACT {
            warn!(
                "消息条数 {} 超过硬上限 {}，触发强制压缩",
                self.messages.len(),
                MAX_MESSAGES_BEFORE_FORCE_COMPACT
            );
            self.handle_event(AgentEvent::CompactionNeeded).await?;
            return Ok(());
        }

        // R26-FIX(压缩前先剥离 few-shot)：上一轮构建 Prompt 时注入的 few-shot 示例
        // 会残留在 self.messages 中。若在压缩检查/压缩执行时仍保留它们，会被计入 Token
        // 估算（过早触发压缩）、被 LLM 摘要当成对话内容、并在压缩后残留为 user 角色消息，
        // 模型会误把 few-shot 示例（如"把 docs/guide.md 旧标题改新标题"）当成真实任务，
        // 从而在压缩后输出与任务无关的总结（用户报告的"压缩后立即结束任务"）。
        // 此处先剥离，再检查是否需要压缩；后续若无需压缩，few-shot 会在 prompt 尾部重新注入。
        self.messages
            .retain(|m| m.name.as_deref() != Some("fewshot"));

        // 检查是否需要上下文压缩（基于实际消息估算 Token）
        // 修复：budget.used 在 Agent 循环中不随消息累积更新（仅在会话恢复/压缩时重建），
        // 导致 needs_compaction/should_auto_compact 基于过期数据永不触发。
        //
        // Plan-Boundary Compaction（SoL-Pi 对齐 #11 P1-2）：
        // 默认只在 todo_write 标记 step 完成（pending_boundary 存在）时才触发 compaction。
        // 唯一例外是 window_protection：context 接近硬上限（剩 16K token 预留）时强制触发。
        // v1.0.414：压缩水位改用「真实 usage 锚点 + 尾部增量」估算
        // （对标 Pi estimate.ts），无锚点/锚点失配时自动回退全量词法；
        // 与 needs_compaction_for_messages 的阈值口径一致（> threshold），
        // 此处直接复用同一 estimated，避免两种估算同轮打架。
        //
        // 该估算在下面 4 层管线中同样复用（estimate_hint）：两者作用于同一份
        // messages（中间无任何变更），管线内再全量扫一遍属纯重复工作。
        let estimated = self.current_context_token_estimate();
        // 阈值：全局 compaction_threshold，命中小窗口模型的策略表时按
        // threshold_ratio 折算（否则「小窗口模型单独一档」只是配置摆设）。
        let threshold = self.effective_compaction_threshold();
        // 把有效阈值同步进 builder：4 层管线内部的「尾部预算 / 收尾天花板」
        // 都读 builder 的阈值，若只改触发判定，策略命中时两处会自相矛盾。
        // 仅在数值变化时写入，避免每轮无意义覆盖。
        if self.context.builder().compaction_threshold() != threshold {
            self.context
                .builder_mut()
                .set_compaction_threshold(threshold);
        }
        // 压缩冷却 / 无效熔断闸门（v1.0.617）：距上次压缩新增内容不足阈值 20%，
        // 或上次压缩已被判定无效（水位仍 ≥70% 阈值）时，不再发起 LLM 压缩，
        // 只走下方 4 层确定性管线。这是 16:33–16:55 连压 21 次事故的兜底闸门。
        let compaction_allowed = self.context.llm_compaction_allowed(estimated, threshold);
        {
            const WINDOW_RESERVE_TOKENS: usize = 16_384; // 与 Pi DEFAULT_COMPACTION_ECONOMICS.windowReserveTokens 对齐
            let window_protection = estimated >= threshold.saturating_sub(WINDOW_RESERVE_TOKENS);

            // C 档 §8-1（Pi 后台压缩档对齐）：
            // 旧逻辑：estimated > threshold 且 pending_boundary/window_protection 才压缩——
            // 不调 todo_write 的会话完全没有 Plan-Boundary 触发点，只能等 16K 窗口保护兜底。
            // 新逻辑：新增「后台压缩档」，estimated 达到 threshold*90% 且 pending_boundary 存在时
            // 立即触发压缩（不等到超阈值），提前消化压力；仍不抢控制权（压缩走既有
            // handle_event(CompactionNeeded) 路径，在迭代边界执行）。
            // 语义：比「超阈值」提前一档，对应 Pi `blocking - 32768` 就启动后台压缩的设计。
            let background_trigger = estimated >= threshold.saturating_mul(90) / 100;

            if estimated > threshold {
                let boundary_ok = self.state.pending_boundary.is_some();
                let should_compact = boundary_ok || window_protection;

                if !should_compact {
                    debug!(
                        "Plan-Boundary Compaction: 抑制 compaction（无 pending_boundary，context {estimated}/{threshold} 还够），等下一个 step 完成再触发"
                    );
                } else if !compaction_allowed {
                    debug!(
                        "压缩冷却/无效熔断中（estimated={estimated}/{threshold}），跳过 LLM 压缩，仅走 4 层管线"
                    );
                    self.state.pending_boundary = None;
                } else if self.state.compaction_no_reduction {
                    warn!("检测到零删减压缩标志，跳过空转压缩，改由 4 层管线裁剪");
                    self.state.pending_boundary = None;
                } else {
                    info!(
                        "上下文估算 {} tokens 超过压缩阈值 {}，{}触发压缩{}",
                        estimated,
                        threshold,
                        if boundary_ok {
                            "[plan-boundary]"
                        } else {
                            "[window-protection]"
                        },
                        if let Some(n) = self.state.pending_boundary {
                            format!(" (pending_boundary={n})")
                        } else {
                            String::new()
                        }
                    );
                    if boundary_ok {
                        self.state.plan_boundary_compaction_count += 1;
                    }
                    self.state.pending_boundary = None;
                    self.handle_event(AgentEvent::CompactionNeeded).await?;
                    return Ok(());
                }
            } else if background_trigger && self.state.pending_boundary.is_some() {
                // 后台压缩档：未超阈值但已达 90%，且有 step 刚完成 → 提前触发，
                // 避免等到超阈值才被动应对（长会话下能显著降低「压缩后溢出窗口」风险）。
                if !compaction_allowed {
                    debug!("后台压缩档：压缩冷却/熔断中，跳过 LLM 压缩");
                } else if self.state.compaction_no_reduction {
                    debug!(
                        "后台压缩档：estimated {estimated}/{threshold} 已达 90%，但零删减压缩标志置位，跳过"
                    );
                } else {
                    info!(
                        "后台压缩档：上下文估算 {} tokens 达到阈值 90%（{}）且 pending_boundary 存在，提前触发压缩（未等超阈值）",
                        estimated,
                        threshold
                    );
                    self.state.plan_boundary_compaction_count += 1;
                    self.state.pending_boundary = None;
                    self.handle_event(AgentEvent::CompactionNeeded).await?;
                    return Ok(());
                }
            } else if self.state.pending_boundary.is_some() && estimated >= threshold * 60 / 100 {
                debug!(
                    "Plan-Boundary Compaction: pending_boundary 存在但 context {estimated}/{threshold} 未达后台档 90%，让 4 层管线先裁剪"
                );
            }
        }

        // 运行 4 层压缩管线（对标 compaction pipeline）
        // 在构建最终 Prompt 前对消息列表进行渐进式压缩；复用上方锚点估算，
        // 避免每步再全量词法扫一遍历史（第 1 层截断时管线自动回退全量）。
        let pipeline_result = self
            .context
            .compact_pipeline_with_estimate(&mut self.messages, Some(estimated));
        // 4 层管线的 snip 折叠会原地移除中段旧消息；与完整 step_compact 一样
        // 发 CompactionPerformed，让 TUI 能把被移除的原始消息放进上滚归档。
        // 只报告实际移除的消息，避免把仍可见的历史重复归档。
        let archived_count = pipeline_result.archived.len();
        if pipeline_result.snip_compacted && archived_count > 0 {
            // 自动压缩：权威历史末尾留一条可见提示（三端聊天记录可见，随会话持久化）。
            // 连续裁剪且中间没有新消息时不重复插，避免一次压力期刷出多行相同提示。
            if !self
                .messages
                .last()
                .is_some_and(|m| m.is_compaction_notice())
            {
                self.messages.push(ChatMessage::compaction_notice());
            }
            let archived = pipeline_result
                .archived
                .iter()
                .map(crate::agent::CompactionArchivedMsg::from_message)
                .collect();
            let _ = self
                .event_tx
                .send(AgentStreamEvent::CompactionPerformed {
                    messages_before: archived_count,
                    messages_after: 0,
                    summary: None,
                    source: Vec::new(),
                    archived,
                    manual: false,
                })
                .await;
        }
        // v1.0.318：从全清改成智能保留——只清 tool_call_id 已从 messages 完全消失的条目。
        // 旧代码直接 clear_results() 会导致截断消息里的 read_tool_result 引用悬空（消息还在但存储没了）
        // live id 来源有两类：① tool 结果消息的 tool_call_id；② assistant 工具调用消息
        // tool_calls 内的 id。压缩若只保留其一，另一引用仍指向存储结果，不能误清。
        let mut live_ids: std::collections::HashSet<&str> = self
            .messages
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        for m in &self.messages {
            if let Some(tcs) = m.tool_calls.as_ref() {
                for tc in tcs {
                    live_ids.insert(tc.id.as_str());
                }
            }
        }
        sinocode_tools::tool_result_store::retain_only(&live_ids);
        // 指纹表也同理保留仍在 messages 里的
        self.turn_result_fingerprints
            .retain(|_, tc_id| live_ids.contains(tc_id.as_str()));
        if pipeline_result.tool_result_truncated > 0
            || pipeline_result.snip_compacted
            || pipeline_result.microcompact_saved > 0
        {
            // v1.0.414：管线就地截断/裁剪/微压缩改变了锚点描述的前缀，
            // 失效锚点回退全量估算（指纹虽可能仍命中，但内容已缩水）。
            self.invalidate_token_anchor();
            info!(
                "4 层压缩管线: 截断 {} 字符, 裁剪={}, 微压缩 {} 字符",
                pipeline_result.tool_result_truncated,
                pipeline_result.snip_compacted,
                pipeline_result.microcompact_saved,
            );
        }
        // 如果第 4 层（LLM 摘要）需要触发，转入压缩状态
        if pipeline_result.llm_compacted {
            // FIX(防空转)：与上方 needs_compaction_for_messages 分支协同，4 层管线触发的
            // LLM 摘要同样不应在零删减后再触发，避免重复注入强制续行消息。
            if !compaction_allowed {
                warn!("4 层管线 LLM 摘要被压缩冷却/熔断闸门抑制，跳过空转压缩");
            } else if self.state.compaction_no_reduction {
                warn!("4 层管线 LLM 摘要被零删减标志抑制，跳过空转压缩");
            } else {
                self.handle_event(AgentEvent::CompactionNeeded).await?;
                return Ok(());
            }
        }
        // 此处标志安全复位：无论是 needs_compaction_for_messages 还是 llm_compacted
        // 触发的空转，本轮都已完成检查与处理。若下一轮消息未新增，标志仍会被重新
        // 置位；若消息新增了，说明有了新的可压缩内容，清空标志让正常压缩能触发。
        if self.state.compaction_no_reduction {
            self.state.compaction_no_reduction = false;
        }

        // 成功构建 Prompt（无需压缩），重置连续压缩计数器
        self.state.consecutive_compactions = 0;

        // 使用 PromptBuilder 构建分层 Prompt
        // 拆分为「静态前缀 + 半动态中段 + 动态后缀」三条系统消息，提升 provider 端
        // prompt cache 命中率：
        //   - Tier1 静态前缀（核心规则/沙箱/开发者/项目指令/技术栈/Skills）：会话期间
        //     几乎不变，Anthropic 标记 cache_control，DeepSeek 等命中自动前缀缓存
        //   - Tier2 半动态中段（仓库符号地图/目录指令）：偶尔变化，放入独立缓存断点，
        //     变化时不使静态前缀缓存失效
        //   - Tier3 动态后缀（规则/记忆/checkpoint/mission/日期）：随带变化，置于最末
        let builder = self.context.builder();
        let current_hash = builder.compute_static_hash();
        let tier1_unchanged =
            current_hash == self.last_tier1_hash && self.last_system_build.is_some();

        let (static_system, semi_dynamic, dynamic_base) = builder.build_system_message_incremental(
            self.last_system_build.as_ref(),
            // 透传上一次的字段哈希：函数内部不再用「拼接串哈希」去比字段哈希
            // （两者语义不同，恒不相等会导致增量分支成为死代码）。
            // last_tier1_hash 初值为 0（哨兵），首轮 last_system_build 为
            // None 时函数不会走增量分支，无需额外判空。
            self.last_tier1_hash,
        );

        self.last_system_build = Some((
            static_system.clone(),
            semi_dynamic.clone(),
            dynamic_base.clone(),
        ));
        self.last_tier1_hash = current_hash;

        if tier1_unchanged {
            debug!("Tier1 静态前缀未变，复用缓存");
        }

        let mut semi_parts: Vec<String> = Vec::new();
        if !semi_dynamic.is_empty() {
            semi_parts.push(semi_dynamic);
        }
        let mut dynamic_parts: Vec<String> = Vec::new();
        if !dynamic_base.is_empty() {
            dynamic_parts.push(dynamic_base);
        }
        // v1.0.402：todo 进度随动态后缀重定位到末条 user，逐轮变化不击穿稳定前缀
        if let Some(todo_hint) = todo_progress_hint {
            dynamic_parts.push(todo_hint);
        }

        // 注入输出风格指令（会话内稳定，放入半动态中段，紧邻静态前缀）
        let style_instruction = self.config.output_style.to_instruction().to_string();
        if !style_instruction.is_empty() {
            semi_parts.push(style_instruction);
        }

        // 注入会话级环境信息（对标 MiMo-Code 的 prompt cache 优化）
        // 使用会话创建时间而非每次推理的当前时间，确保系统提示词在会话期间保持不变，
        // 提高 prompt cache 命中率。日期粒度到天，避免时间变化影响缓存。
        let os_name = std::env::consts::OS;
        let os_display = match os_name {
            "windows" => "Windows",
            "linux" => "Linux",
            "macos" => "macOS",
            other => other,
        };
        // v1.0.227：确定当前环境需要的 Shell 类型。安装/启动时即确定本版本 SinoCode 运行
        // 的真实环境，权威地告诉 LLM 该用哪种语法，杜绝"用本环境不兼容的命令"导致的
        // （如 Windows 下跑 bash 的 ls/mv 报『不是内部或外部命令』）反复失败重试。
        // Windows 下按用户设置 `default_shell` 显示（默认 Git Bash），与执行器实际
        // 使用的 shell 同源，避免提示词说 PowerShell 却实际跑 bash 的语法错配。
        let windows_bash = os_name == "windows"
            && sinocode_tools::types::ShellKind::from_config(&self.config.default_shell)
                == sinocode_tools::types::ShellKind::GitBash;
        let shell_display = match os_name {
            "windows" if windows_bash => "Git Bash（POSIX）",
            "windows" => "PowerShell 7 (pwsh)",
            "linux" => "bash（POSIX）",
            "macos" => "zsh/bash（POSIX）",
            other => other,
        };
        let shell_commands_hint = match os_name {
            "windows" if !windows_bash => {
                "PowerShell 语法：Get-ChildItem / Move-Item / Copy-Item / Remove-Item / Set-Content"
            }
            _ => "POSIX 语法：ls / mv / cp / rm / grep / find",
        };
        let shell_forbidden_hint = match os_name {
            "windows" if !windows_bash => {
                "禁止 bash/Unix 语法（ls / mv / cp / rm / cat / cd /d 等）"
            }
            "windows" => "禁止 PowerShell 专有语法（Get-ChildItem / Set-Content 等）",
            _ => "禁止 cmd/PowerShell 专有语法",
        };
        // 命令由本 shell 直接执行。模型若再套一层 `pwsh -Command "..."`，外层会先把
        // 内层双引号里的 $变量 展开成空串（2026-10-29 连续 ParserError 事故）。
        let shell_nesting_hint = match os_name {
            "windows" if !windows_bash => "\n命令已由该 Shell 直接执行：不要嵌套 `pwsh -Command \"...\"`；需要字面 $ 时用单引号字符串。",
            _ => "\n命令已由该 Shell 直接执行：不要嵌套 `sh -c \"...\"` 造成二次展开。",
        };
        let project_root_str = self.project_root.to_string_lossy();
        // R29-FIX(权威环境块/防臆造路径)：环境信息是模型判断"我在哪、能在哪里读文件"的
        // 唯一权威依据。此前该块埋在中段提示词较深处，模型可能凭训练记忆臆造一个
        // 不存在的默认路径（如用户看到的 macOS 路径 /Users/jachy/Code/ExamPlus/），
        // 且调用 read_file/repo_map 等工具时才被沙箱拒绝"路径超出项目范围"。
        // 此处把 OS + 绝对项目根目录 + 沙箱越界规则写得更醒目、更权威，并要求模型
        // 在任何文件类工具调用前先依据此根目录构造路径，不得杜撰其它顶级路径。
        // 🔧 规范化：Windows std::fs::canonicalize 常返回 "\\?\E:\..." 扩展前缀路径，
        // 直接 replace('\\',"/") 会得到 "//?/E:/..." 这种怪异路径喂给模型，导致后续
        // 拼路径出错。故先剥掉 "\\?\"（或其正斜杠变体 "//?/"），再统一为正斜杠。
        let mut root_str = project_root_str.as_ref();
        for prefix in ["\\\\?\\", "//?/"] {
            if let Some(rest) = root_str.strip_prefix(prefix) {
                root_str = rest;
                break;
            }
        }
        // 统一路径分隔符为正斜杠，利于跨平台工具与模型拼接
        let project_root_escaped = root_str.replace('\\', "/");
        semi_parts.push(format!(
            "\n\n=== 环境信息（权威，禁止臆造路径）===\n\
             操作系统: {} | Shell: {}\n\
             命令语法: {}；{}{}\n\
             项目根目录(沙箱根): {}\n\
             路径必须基于项目根目录；臆造其他顶级路径（/Users/xxx、~/xxx 等）会被沙箱拦截。\n\
             当前日期: {}",
            os_display,
            shell_display,
            shell_commands_hint,
            shell_forbidden_hint,
            shell_nesting_hint,
            project_root_escaped,
            self.session_created_at.format("%Y-%m-%d")
        ));

        // 长期记忆写入契约（对齐 ZCode `# Memory`）：memory_save / memory_search 是
        // 延迟工具，未加载时模型看不到其使用指南；契约常驻中段，避免「什么都记」
        // 或「该记的不记」。仅在接入持久化存储时注入，否则工具本身不可用。
        if self.persistent_memory.is_some() {
            semi_parts.push(format!("\n\n{}", prompt_sections::MEMORY_CONTRACT_SECTION));
        }

        // Git 快照（每用户轮次采集一次，同轮复用）：直接给出分支/脏净/最近提交，
        // 省掉模型反复 `git status` 的开销，也避免它凭训练记忆臆造仓库状态。
        // 放 Tier3 动态后缀，轮次间变化不击穿稳定前缀缓存。
        if !self.git_snapshot_loaded {
            self.git_snapshot_loaded = true;
            self.git_snapshot = super::git_snapshot::collect_git_snapshot(&self.project_root).await;
        }
        if let Some(snapshot) = self.git_snapshot.as_ref() {
            dynamic_parts.push(snapshot.clone());
        }

        // 注入当前实际使用的模型名，避免模型虚构自身身份
        // 在构建阶段即解析（与 step_infer 的 route 决策一致），使模型能如实回答
        // "当前用的什么模型 / 你是什么模型" 之类的问题。
        // 与 step_infer / 实际请求路径共用 `route_for_session`：显示的模型必须
        // 就是本轮真正会用的模型（粘性命中也一致），否则提示词里的「当前模型」
        // 会在简单/复杂轮之间跳变，且与实际请求不符。
        let resolved_model = match &self.router {
            Some(router) => {
                let ui = self.last_user_input.clone().unwrap_or_default();
                router
                    .route_for_session(&ui)
                    .map(|(_, m)| m)
                    .unwrap_or_else(|_| self.model_name().to_string())
            }
            None => self.model_name().to_string(),
        };
        dynamic_parts.push(format!(
            "\n\n[[当前模型]]\n当前模型: {}。被问「用什么模型」时如实回答，不要虚构其他身份。",
            resolved_model
        ));

        // 呈现能力说明（对标 ZCode 的 harness 能力段）：GUI 用 Markdown 渲染，
        // 说清楚支持哪些格式，模型才会用表格/图，而不是为终端做 ASCII 排版。
        // 会话内稳定，放中段；CLI 不注入。
        if self.config.gui_surface {
            semi_parts.push(format!("\n\n{}", prompt_sections::GUI_SURFACE_SECTION));
        }

        // 计划模式：只有模型知道「现在是计划模式、写操作不会落地」，才不会
        // 反复重试被记录为计划步骤的工具调用，也才知道何时该停下等审批。
        if self.config.plan_mode {
            dynamic_parts.push(format!("\n\n{}", prompt_sections::PLAN_MODE_SECTION));
        }

        // 验证/复核型任务：给出**一次性完成判据**。这类任务本来有天然的完成边界，
        // 但实测（2026-11-27 GUI 会话 17:17–17:43）模型没有判据可言，把"确认代码
        // 是否正确"做成了 208 次工具的开放式探索（73 次 git status、0 次写入 26 分钟），
        // 自己写下 "I need to stop this meaningless repeated reading" 却停不下来。
        // 放在 Tier3 动态后缀：只在验证型轮次出现，不污染常驻前缀缓存。
        if super::heuristics::is_verification_task(
            self.last_user_input.as_deref().unwrap_or_default(),
        ) {
            dynamic_parts.push(format!(
                "\n\n{}",
                prompt_sections::VERIFICATION_SCOPE_SECTION
            ));
        }

        // 不在系统提示词中硬编码项目专属的构建/打包规则（否则易被模型原文引用而泄漏
        // 系统提示）；确有约定时写入项目记忆或按需加载的 Skill。

        // 移除上一轮注入的系统消息（系统提示词和自主循环提醒），防止重复注入
        // 仅移除开头和结尾的系统消息，保留对话中间的运行时系统消息（如策略提示）；
        // R-v1.0.384 起持久记忆/代码检索已折叠进 user 消息，不再出现在历史中部。
        // PERF-BUG-002 修复：用 drain 替代 while remove(0)，避免 O(N²) 复杂度
        let leading_sys_count = self
            .messages
            .iter()
            .take_while(|m| m.role == "system")
            .count();
        if leading_sys_count > 0 {
            self.messages.drain(..leading_sys_count);
        }
        while self.messages.last().is_some_and(|m| m.role == "system") {
            self.messages.pop();
        }

        // C2: 移除上一轮注入的 few-shot 消息（通过 name == "fewshot" 标记识别），防止累积
        self.messages
            .retain(|m| m.name.as_deref() != Some("fewshot"));

        // E3: 移除上一轮注入的 session-context 信封（通过内容精确识别），防止跨轮累积；
        // 本轮会在 assembly 末尾注入 fresh 信封，旧信封历史中一般只保留在摘要里。
        self.messages.retain(|m| match &m.content {
            sinocode_models::types::MessageContent::Text(s) => {
                !crate::session_context::is_content(s)
            }
            _ => true,
        });

        // 2. 记忆摘要（不注入动态系统段；改由 session-context 信封承载背景记忆，
        //    使 per-turn 系统前缀保持字节稳定、信封块单独缓存对齐——对齐 Reasonix
        //    `sessioncontext.Sections{BackgroundMemory}`）
        let mut background_memory: String = String::new();
        if let Some(ref memory) = self.memory {
            let summary = memory.memory_summary().await;
            if !summary.is_empty() {
                background_memory = summary;
            }
        }

        // 2.5 上下文记忆 Checkpoint 注入（对标 MiMo-Code 的 renderRebuildContext）
        // 在上下文压缩后，将 checkpoint.md + MEMORY.md 注入系统提示，恢复关键信息。
        //
        // 只投递一次（按内容指纹去重）：checkpoint 在压缩时写入，内容不会自行
        // 更新；若每轮都把同一段全文拼进 Tier3，模型会持续把压缩前的旧进度当成
        // 当前状态。2026-12-09 21:20 会话实证：checkpoint 写着「Bug 2/Bug 3 尚未
        // 修改」，而改动早已落地，模型随后 ~70 个连续轮次以
        // “The checkpoint memory is stale — …” 复述同一判断。压缩路径本身已把
        // 同一份进度摘要作为 trailing user 消息注入历史，故这里只需在内容变化后
        // （首次压缩、再次压缩写入新内容）投递一次；内容未变时跳过。
        if let Some(ref cp_manager) = self.memory_checkpoint {
            if let Some(rebuild_context) = cp_manager.build_rebuild_context() {
                let fingerprint = Self::tool_result_fingerprint(&rebuild_context);
                if self.last_injected_checkpoint_fingerprint.as_deref()
                    != Some(fingerprint.as_str())
                {
                    self.last_injected_checkpoint_fingerprint = Some(fingerprint);
                    dynamic_parts.push(format!(
                        "{}\n\n（以上「会话检查点」是压缩时刻写入的历史摘要，不是当前状态；\
                         与工具实测冲突时一律以工具输出为准，不要为核对本摘要而重复执行工具。）",
                        rebuild_context
                    ));
                    debug!("已注入上下文记忆 checkpoint（内容有变化，仅投递一次）");
                } else {
                    debug!("checkpoint 内容未变，跳过重复注入");
                }
            }
        }

        // G5: Mission 系统提醒注入
        // 如果当前会话有活跃的 Mission，注入目标提醒让模型记得整体目标，
        // 避免长任务中"忘记目标"陷入局部优化或偏离方向
        if let Some(sid) = &self.session_id {
            if let Some(reminder) = crate::mission::active_system_reminder(sid) {
                dynamic_parts.push(reminder);
                debug!("已注入 Mission 系统提醒: session={}", sid);
            } else {
                // R10-DEEP-009: mission 未创建或非活跃状态，记录原因便于调试
                debug!(
                    "Mission 系统提醒未注入: session={}, 原因: {}",
                    sid,
                    match crate::mission::get(sid) {
                        None => "mission 未创建".to_string(),
                        Some(m) => format!("mission 状态非活跃: {}", m.status),
                    }
                );
            }
        }

        // Think-only 递进提醒走 Tier3 动态后缀：不写历史、不打断稳定前缀缓存。
        // step_decide 在纯思考空转时写入，这里 take 消费，逐轮重建不累积。
        if let Some(nudge) = self.pending_think_only_nudge.take() {
            dynamic_parts.push(nudge);
        }

        // 行为守卫提示（重复工具 / 只读打转 / 低产出 / 首次落笔停滞）同样走
        // Tier3 动态后缀，且**只投递一轮**：守卫在 Deciding/Executing 里写入
        // pending，这里 drain 后即永久消失。历史里不再留任何守卫断言——
        // 2026-12-09 会话里模型把留在历史里的过期断言逐轮复述了 25 次。
        for nudge in self.pending_guard_nudges.drain(..) {
            self.guard_nudges_delivered += 1;
            self.last_delivered_guard_nudge = Some(nudge.clone());
            dynamic_parts.push(nudge);
        }

        // 4. System-reminder 注入（防止自主循环中的"乐观停止"）
        // 在自主循环模式（max_iterations > 1）下每轮注入"继续工作"提醒。
        // v1.0.388：iteration=0 不再注入。首轮还没有任何工具结果可"继续"，
        // 系统提示词已明确要求使用工具完成任务；实测弱模型（agnes 会话）首轮
        // 看到"第 1/N 轮"提醒后幻觉出自造的 <system-reminder>（"你的自主循环
        // 即将耗尽…"）并直接空回复终止任务。从第 2 轮（iteration>=1）起注入。
        // 移至 dynamic_parts，避免影响核心缓存前缀。
        //
        // v1.0.672：阻塞型后台任务（并行子代理批次）在飞时**不注入**。
        // 此刻批次协议要求「结束本轮回复、等自动回填」（见 run_subagents_parallel
        // 占位文案与 tool_result_store 的批次进度文案），Task Gate / Goal Gate 也已
        // 按同一口径放行收尾；再注入「继续下一步，任务未真正完成前不要停止」会与
        // 调度提示直接冲突。2026-12-20 会话实证：模型在 reasoning 里同时看到两条
        // 相反指令（"the reminder says continue"），据此反复查询批次，52 轮仍未收尾，
        // 白烧 token 与墙钟。批次完成后阻塞任务出清，提醒自动恢复。
        if self.config.max_iterations > 1
            && self.state.iteration > 0
            && !self.has_blocking_async_tools()
        {
            let reminder =
                build_autonomous_loop_reminder(self.state.iteration, self.config.max_iterations);
            dynamic_parts.push(reminder);
            debug!(
                "已注入自主循环提醒（第 {}/{} 轮）",
                self.state.iteration + 1,
                self.config.max_iterations
            );
        }

        // v1.0.331：宽泛可切分任务的并行派发提醒。放在 dynamic_parts 中逐轮重建，
        // 不会累积；模型一旦成功派发并行子代理（parallel_dispatched）即停止注入。
        // 两种触发：① 任务开头前 N 轮强提醒；② 已累计大量只读调用却仍未派发时补提醒
        // （只靠 ① 不够——实测头几轮一过模型就退化成逐个文件顺序读）。
        if should_inject_parallel_hint(
            self.parallel_hint_applicable,
            self.parallel_dispatched,
            self.state.iteration,
            self.readonly_calls_without_parallel,
            self.parallel_hints_sent,
        ) {
            dynamic_parts.push(PARALLEL_SUBAGENT_HINT.to_string());
            self.parallel_hints_sent += 1;
            self.readonly_calls_without_parallel = 0;
            debug!(
                "已注入并行派发提醒（第 {} 次，轮次 {}，此前累计只读调用触发={}）",
                self.parallel_hints_sent,
                self.state.iteration + 1,
                self.state.iteration >= PARALLEL_HINT_EARLY_ROUNDS as usize
            );
        }

        // 构建最终消息列表
        // R26-FIX: 上下文压缩后在 dynamic_parts 中注入指引，提示模型 few-shot 示例仅作
        // 格式参考而非真实任务，避免模型将压缩后残留的 few-shot 误当作已完成任务。
        if self.context.compaction_count() > 0 {
            let mut notice = String::from(
                "\n\n⚠️ 上下文已压缩：few-shot 示例仅作格式参考，不是真实任务；\
                 以压缩摘要和最近真实对话为准。",
            );
            // 计划文件本身不在对话历史里，压缩后摘要可能丢掉步骤：补一句路径让模型重读
            if let Some(plan) = &self.plan_file_path {
                notice.push_str(&format!(
                    "\n当前执行计划见 `{plan}`，执行前按需 read_file 重读，不要凭记忆续写。"
                ));
            }
            dynamic_parts.push(notice);
        }

        // 3. session-context 信封（对齐 Reasonix `sessioncontext.Build`）
        // 放入 Tier3 动态后缀，而非历史中的独立 user 消息：provider 发送层
        // （Anthropic / OpenAI / Gemini）会把动态后缀重定位到当轮最后一条
        // user/tool 消息，历史消息字节保持不变。
        // 此前信封作为独立 user 消息插在**全部历史之前**，背景记忆一变就改写
        // 整段历史前缀，导致缓存整体失效；即便不变，每轮剥离再插回也在改动
        // 历史结构。移入动态后缀后，记忆变化只影响当轮尾部消息。
        // Environment 段只保留与上方「环境信息」权威块互补的最小信息。
        let env_display = format!(
            "操作系统: {} | 会话开始日期: {}",
            os_display,
            self.session_created_at.format("%Y-%m-%d")
        );
        let snapshot = crate::session_context::build(crate::session_context::Sections {
            environment: env_display,
            workspace: project_root_escaped,
            background_memory,
            skills_catalog: String::new(),
        });
        if !snapshot.content.is_empty() {
            debug!(
                "注入 session-context 信封 (digest={})",
                &snapshot.digest[..8]
            );
            dynamic_parts.push(snapshot.content);
        }

        let mut final_messages = Vec::new();

        // 1a. 静态系统提示词（稳定前缀，参与缓存）
        // 前置追加 host 生成的 session-context 权威指令（PolicyBlock，字节稳定），
        // 声明运行态信封的语义，使逐轮系统前缀保持稳定以最大化前缀缓存命中。
        if !static_system.is_empty() {
            let content = format!(
                "{}\n\n{}",
                crate::session_context::policy_block(),
                static_system
            );
            final_messages.push(ChatMessage::system(&content));
        }

        // 1b. 半动态系统中段（偶尔变化，独立缓存断点，紧随静态前缀）
        if !semi_parts.is_empty() {
            final_messages.push(ChatMessage::system(semi_parts.join("\n\n")));
        }

        // 1c. 动态系统后缀（随带变化，不参与前缀缓存，置于最末）
        // 打 sinocode_dynamic 标记：provider 发送层会将其移出 system 前缀、
        // 重定位到当轮最后一条 user 消息，避免逐轮变化的文本打断 tools/历史
        // 的前缀缓存（Anthropic tools 断点与 OpenAI 系自动前缀缓存）。
        if !dynamic_parts.is_empty() {
            let mut dynamic_msg = ChatMessage::system(dynamic_parts.join("\n\n"));
            dynamic_msg.name = Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME.to_string());
            final_messages.push(dynamic_msg);
        }

        // C2: 注入 few-shot 工具调用示例（对标 MiMo-Code 的 message-based few-shot）
        // 始终注入 few-shot 示例以保持消息结构稳定（避免条件跳过导致 prefix cache 断裂）。
        // 示例内容由 `build_few_shot_messages` 确定性生成，字节序列每轮不变。
        // R26-FIX 关注点（压缩后模型误把 few-shot user 消息当真实任务）通过
        // 下方 dynamic_parts 中注入的指引语解决，而非移除 few-shot 本身。
        // v1.0.389：块内自带"内容为虚构演示、禁止执行/复述"的开场框架与内联标记
        // （见 `context/ 的 build_few_shot_messages`），
        // 修复新会话（compaction_count=0，此前无任何说明）把示例问题当真实用户请求
        // 继续作答、输出与示例假 tool_result 逐字吻合的无关内容。
        let few_shot_messages = builder.build_few_shot_messages();
        final_messages.extend(few_shot_messages);

        // 3. 对话历史
        // session-context 信封已并入 Tier3 动态后缀（见上），不再作为历史中的
        // 独立消息插入 —— 无论记忆是否变化，历史前缀都保持字节稳定。
        //
        // 这里原本是 `final_messages.extend(self.messages.clone())`：每步都把整段
        // 历史连每条 String 深拷贝一遍（300KB ≈ 32 µs + 数百次分配）。历史消息
        // 本轮不再单独使用，直接 `mem::take` 接管所有权，只搬运结构体本身。
        let history = std::mem::take(&mut self.messages);
        final_messages.extend(history);

        // 用构建好的消息列表替换 self.messages，供后续推理使用
        self.messages = final_messages;

        // 提示缓存：检查系统提示词前缀是否命中缓存，命中时记录日志
        if let Some(ref mut cache) = self.prompt_cache {
            if cache.lookup(&self.messages).is_some() {
                debug!("提示缓存命中，系统提示词前缀已缓存，可减少重复传输");
            } else {
                // 缓存未命中，将当前前缀插入缓存
                cache.insert(&self.messages);
                debug!("提示缓存未命中，已将系统提示词前缀插入缓存");
            }
        }

        // Prompt 构建完成，推进到推理状态
        self.handle_event(AgentEvent::PromptBuilt).await?;
        Ok(())
    }

    /// 工具阶段被外层墙钟/取消强制中止（step_execute future 被 drop）后，
    /// 为「已发 ToolCallStarted 但永远等不到 ToolCallFinished」的调用补发失败事件，
    /// 避免前端工具卡片永久转圈。
    ///
    /// 判定依据：最后一条 assistant(tool_calls) 之后缺少对应 tool 结果消息的调用——
    /// 它们正是被 drop 在执行中的调用（Skip 项不发 Started 但一定会写 tool_result，
    /// 故不会误判）。仅当该 assistant 之后没有更新的 assistant 消息时才处理。
    pub(super) async fn emit_dangling_tool_finished(&self, reason: &str) {
        let Some(last_tc_idx) = self.messages.iter().rposition(|m| {
            m.role == "assistant" && m.tool_calls.as_ref().is_some_and(|t| !t.is_empty())
        }) else {
            return;
        };
        // 之后若已有新的 assistant 消息，说明那一轮早已完成，不属于本次中止现场
        if self.messages[last_tc_idx + 1..]
            .iter()
            .any(|m| m.role == "assistant")
        {
            return;
        }
        let paired: std::collections::HashSet<&str> = self.messages[last_tc_idx + 1..]
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        let dangling: Vec<(String, String)> = self.messages[last_tc_idx]
            .tool_calls
            .as_ref()
            .map(|tcs| {
                tcs.iter()
                    .filter(|tc| !paired.contains(tc.id.as_str()))
                    .map(|tc| (tc.id.clone(), tc.function.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (call_id, tool_name) in dangling {
            warn!(
                "为被中止的工具调用补发 ToolCallFinished(success=false): {}",
                call_id
            );
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallFinished {
                    call_id,
                    tool_name,
                    success: false,
                    duration_ms: 0,
                    error_message: Some(reason.to_string()),
                    recoverable: true,
                })
                .await;
        }
    }
}
