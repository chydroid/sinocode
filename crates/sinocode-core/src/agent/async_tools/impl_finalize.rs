use super::*;

// =============================================================================
// 工具后处理的唯一实现（CLI `process_tool_calls` 与 GUI `finalize_tool_call` 共用）
// =============================================================================
//
// 历史背景（v1.0.422 / v1.0.505）：两条主循环各自手写「工具执行完成后要做的事」，
// 同类问题（E2 连续失败计数、E3 token 审计、file_activity、软中断……）被重复修过多次，
// 补一处漏另一处的循环没有尽头。本模块把后处理拆成四个共享步骤：
//
// 1. [`AgentLoop::try_tool_async_placeholder`] —— 异步工具占位落地；
// 2. [`AgentLoop::record_tool_outcome`] —— 记账（断路器 / 连续失败 / 冷却 / 写熔断 / 复用表）；
// 3. [`AgentLoop::shape_tool_result_content`] —— 内容整形（去重 / 编辑后钩子 / 封顶 / 截断提示）；
// 4. [`AgentLoop::record_tool_result_effects`] —— 副作用（hooks / 文件活动 / 事件总线 / 日志 / 软中断）。
//
// 调用方只负责「消息入历史」与「事件运输」，以及自身调度差异（GUI 的审批延后、
// CLI 的剩余调用终止与轨迹记录）。新增检查只需改这里，不再需要同步两份代码。

/// Markdown 表格单元格转义：`|` 会截断列，换行会截断行。
fn md_table_cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\r', '\n'], " ")
}

/// 从 edit_file 的「不唯一 / 无法确定目标」诊断里解析候选行号。
///
/// 诊断形如 `old_str 匹配 2 处（行: 2925, 2961）不唯一。…` 或
/// `…匹配所在行: 2925, 2961`。解析失败返回空 Vec（调用方退回纯文字提示）。
fn ambiguity_candidate_lines(msg: &str) -> Vec<usize> {
    const MAX: usize = 10;
    let Some(tail) = msg
        .split("（行: ")
        .nth(1)
        .or_else(|| msg.split("匹配所在行: ").nth(1))
    else {
        return Vec::new();
    };
    // 行号清单以右括号收尾；没有括号时取到行尾。
    let end = tail.find(['）', ')']).unwrap_or(tail.len());
    tail[..end]
        .split([',', '，'])
        .filter_map(|s| s.trim().trim_end_matches('.').trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .take(MAX)
        .collect()
}

/// 台账类型的中文标签（保留原始 kind，便于对回分类器）。
fn runbook_kind_label(kind: &str) -> &'static str {
    match kind {
        "registry" => "registry（注册表）",
        "bcd" => "bcd（启动配置）",
        "scheduled_task" => "scheduled_task（计划任务）",
        "credential" => "credential（凭据）",
        "service" => "service（服务）",
        "firewall" => "firewall（防火墙）",
        _ => "other（其他系统变更）",
    }
}

/// 按类型给出通用回滚方式。旧值未采集，统一要求先回读确认。
fn runbook_rollback_hint(kind: &str, target: &str) -> String {
    let readback = super::super::goal_gate::system_mutation_readback(kind, target);
    match kind {
        "registry" => format!(
            "先执行 `{}` 读取当前值，确认旧值后用 `Set-ItemProperty` 或 `reg add` 写回；\
             若该项由组策略下发，改本地值可能被覆盖。",
            readback
        ),
        "bcd" => format!(
            "先执行 `{}` 确认当前 BCD 项，再用 `bcdedit /set` 写回原值；BCD 变更通常需要重启生效。",
            readback
        ),
        "scheduled_task" => format!(
            "先执行 `{}` 确认任务存在与配置；新增任务可用 `schtasks /Delete /TN \"{}\" /F` 删除，\
             修改过的既有任务需按原触发器/动作重建。",
            readback, target
        ),
        "credential" => format!(
            "先执行 `{}` 确认目标；新增或写错的凭据用 `cmdkey /delete:{}` 删除。\
             密码必须由用户在本机重新输入，runbook 不保存任何凭据内容。",
            readback, target
        ),
        "service" => format!(
            "先执行 `{}` 读取当前启动类型/路径，再用 `sc config` 写回原值；服务变更通常需重启后完全生效。",
            readback
        ),
        "firewall" => format!(
            "先执行 `{}` 确认规则名与参数，再按规则名删除或按原参数重建；\
             若改的是既有规则，需逐项恢复协议/端口/方向/动作。",
            readback
        ),
        _ => format!(
            "先执行 `{}` 确认当前状态，再按变更前的实际值回写。",
            readback
        ),
    }
}

impl AgentLoop {
    /// 记录一条系统变更到台账（唯一入口：`record_tool_outcome` 的成功分支）。
    pub(crate) fn record_system_mutation(&mut self, command: &str) {
        let Some(intent) = sinocode_tools::executor::classify_system_mutation(command) else {
            return;
        };
        self.system_mutation_seq += 1;
        debug!(
            "系统变更台账 #{} [{}] {} <- {}",
            self.system_mutation_seq, intent.kind, intent.target, command
        );
        self.system_mutations.push(SystemMutation {
            seq: self.system_mutation_seq,
            kind: intent.kind,
            target: intent.target,
            expect: intent.expect,
            verified: false,
            needs_reboot: intent.needs_reboot,
            command: command.to_string(),
        });
    }

    /// 把后续成功的只读回读命令标记为对应变更的验证。
    pub(crate) fn mark_system_mutation_verified(
        &mut self,
        args: &serde_json::Value,
        content: &str,
    ) {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return;
        };
        let lower = command.to_lowercase();
        let is_readback = lower.contains("get-itemproperty")
            || lower.contains("reg query")
            || lower.contains("bcdedit /enum")
            || lower.contains("cmdkey /list")
            || lower.contains("get-ciminstance")
            || lower.contains("sc qc");
        if !is_readback {
            return;
        }
        for m in self.system_mutations.iter_mut().filter(|m| !m.verified) {
            let target_lower = m.target.to_lowercase();
            let leaf = m
                .target
                .rsplit('\\')
                .next()
                .unwrap_or(&m.target)
                .to_lowercase();
            // 回读命令常用 `(Get-ItemProperty 'HKLM:\...\Lsa').LsaCfgFlags` 这种形态，
            // 不会原样包含完整 target，因此同时接受"末段（值名/键名）"匹配。
            if !lower.contains(&target_lower) && (leaf.len() < 3 || !lower.contains(&leaf)) {
                continue;
            }
            if let Some(expect) = &m.expect {
                if !content.contains(expect) {
                    continue;
                }
            }
            m.verified = true;
            debug!("系统变更 #{} 已回读验证: {}", m.seq, m.target);
        }
    }

    /// 把系统变更台账渲染成可复现的 Markdown runbook。
    ///
    /// 数据源是 E1 的运行时台账（`system_mutations`）：GUI 每轮重建引擎、进程重启
    /// 都会清空它，因此本文件只承诺「当前进程/当前会话内刚发生的变更」，不为此
    /// 新增持久化字段。CLI `/runbook` 负责落盘；GUI 暂未接入。
    pub fn render_runbook(&self) -> String {
        let mut out = String::new();
        out.push_str("# SinoCode 系统变更 Runbook\n\n");
        out.push_str(&format!(
            "- 生成时间：{}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        ));
        let goal = self
            .root_goal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.effective_task_goal());
        out.push_str(&format!(
            "- 任务目标：{}\n",
            if goal.trim().is_empty() {
                "（当前会话未记录任务目标）"
            } else {
                goal.as_str()
            }
        ));
        out.push_str(
            "- 覆盖范围：仅当前进程/当前会话内刚发生的系统变更。GUI 每轮重建引擎或进程重启后\
             台账会清空；历史变更请查看会话导出与运行轨迹。\n\n",
        );

        if self.system_mutations.is_empty() {
            out.push_str("## 结论\n\n本次会话没有可记录的系统变更。\n");
            return out;
        }

        out.push_str("## 变更清单\n\n");
        out.push_str("| 序号 | 类型 | 目标 | 期望值 | 已回读 | 需重启 |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- |\n");
        for m in &self.system_mutations {
            let expect = m
                .expect
                .as_deref()
                .map(|e| format!("`{}`", md_table_cell(e)))
                .unwrap_or_else(|| "（未从命令中提取）".to_string());
            out.push_str(&format!(
                "| {} | {} | `{}` | {} | {} | {} |\n",
                m.seq,
                runbook_kind_label(&m.kind),
                md_table_cell(&m.target),
                expect,
                if m.verified { "✅ 是" } else { "❌ 否" },
                if m.needs_reboot { "是" } else { "否" },
            ));
        }

        out.push_str("\n## 按序执行与回读验证\n\n");
        for m in &self.system_mutations {
            out.push_str(&format!(
                "### {}. {} — `{}`\n\n",
                m.seq,
                runbook_kind_label(&m.kind),
                m.target
            ));
            out.push_str("原始命令：\n\n```powershell\n");
            out.push_str(m.command.trim());
            out.push_str("\n```\n\n");
            out.push_str("回读验证：\n\n```powershell\n");
            out.push_str(&super::super::goal_gate::system_mutation_readback(
                &m.kind, &m.target,
            ));
            out.push_str("\n```\n\n");
            match &m.expect {
                Some(expect) => out.push_str(&format!("- 期望：输出包含 `{}`\n", expect)),
                None => out.push_str("- 期望：变更后的实际状态与任务目标一致\n"),
            }
            out.push_str(&format!(
                "- 当前回读状态：{}\n",
                if m.verified {
                    "已回读并匹配"
                } else {
                    "尚未回读或未匹配"
                }
            ));
            if m.needs_reboot {
                out.push_str("- 该项需要重启后重新回读确认。\n");
            }
            out.push('\n');
        }

        out.push_str("## 回滚方式\n\n");
        out.push_str(
            "> **本 runbook 没有记录变更前的旧值。** 回滚前必须先执行上面对应的回读命令，\
             读取并确认当前值/旧值，再决定写回内容；不要按猜测值直接回写。\n\n",
        );
        for m in &self.system_mutations {
            out.push_str(&format!(
                "- #{} {}（`{}`）：{}\n",
                m.seq,
                runbook_kind_label(&m.kind),
                m.target,
                runbook_rollback_hint(&m.kind, &m.target)
            ));
        }

        out.push_str("\n## 持久性检查\n\n");
        let needs_policy_audit = self
            .system_mutations
            .iter()
            .any(|m| matches!(m.kind.as_str(), "registry" | "bcd"));
        if needs_policy_audit {
            out.push_str(
                "本次包含注册表/BCD 变更，重启或策略刷新后可能被反向覆盖：\n\n\
                 1. 组策略覆盖：`Test-Path \"HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\<组件>\"`；\
                 存在策略键时本地改动可能无效。\n\
                 2. 固件/UEFI 锁：检查是否存在 `SecConfig.efi` 或固件安全设置锁定；\
                 存在则需用户在固件层解锁。\n\
                 3. 待生效更新回滚：确认是否有 pending reboot 或待安装更新；\
                 更新/重启可能重置该值。\n\
                 4. 服务/驱动重写：确认是否有服务启动逻辑会重新写入该设置。\n",
            );
        } else {
            out.push_str(
                "本次变更不涉及注册表/BCD，无需 GPO / UEFI 专项检查；\
                 仍建议重启后重新回读确认实际状态。\n",
            );
        }

        out
    }

    /// GUI 主循环（`step_execute`）的工具后处理入口。
    ///
    /// 串行与并发分支共用；CLI 的 `process_tool_calls` 直接在 Phase 3 调用下文的
    /// 共享步骤，因此两条主循环的后处理口径一致。
    ///
    /// 返回 [`FinalizeOutcome`]，由调用方决定是继续下一个调用还是终止本层。
    pub(crate) async fn finalize_tool_call(
        &mut self,
        tc: &ToolCall,
        args: &serde_json::Value,
        result: Result<ToolExecutionResult, ToolError>,
    ) -> FinalizeOutcome {
        let tool_name: &str = &tc.function.name;

        // 记录工具签名用于循环检测（与 Executor 层 Doom Loop 同一身份函数，
        // 含 offset/limit、old_str/new_str 等区分参数，避免翻页读/连续编辑误判）。
        //
        // 等待轮询类工具（job_list / job_output / read_tool_result / check_command）
        // 不入窗口：等后台编译/测试时反复查同一作业就是正常推进（DSH 的
        // 「作业完成会通知，不要 busy-poll」是提示，不是禁止）。否则 20 多轮
        // 陈旧的「重复调用」自纠偏提示就会顶到 MAX_REPEAT_TOOL_ADVISORIES，
        // 模型逐轮花在解释「我在等测试」上（2026-12-09 会话实证）。
        //
        // 只豁免 job_*：read_tool_result / check_command 的空轮询本身可能是
        // 病态循环（2026-11-16 会话 27 次轮询不存在的批次），仍需计数。
        if !super::super::heuristics::is_background_job_tool(tool_name) {
            let signature = sinocode_tools::executor::normalize_tool_identity(
                tool_name,
                args,
                &self.executor.context().working_dir,
            );
            self.state.recent_tool_signatures.push_back(signature);
            if self.state.recent_tool_signatures.len() > RECENT_TOOL_SIGNATURE_WINDOW {
                self.state.recent_tool_signatures.pop_front();
            }
        }

        match result {
            Ok(mut exec_result) => {
                // 后台看护接线（v1.0.592 修复回归）：run_command 转后台
                // （run_in_background:true 或超时自动转后台）返回 background_id，
                // 必须在这里挂接 60s 看护并登记异步任务。v1.0.505 的 Phase B
                // 重构把本行从共享后处理中误删，只剩 CLI 路径还在调用——GUI
                // 主循环（step_execute → 本方法）的后台命令从此**无人看护**：
                // ① async_tools 恒空 → awaiting_background_work 恒 false，
                //    发布/编译期间模型轮询日志被「无实质进展循环」守卫误判
                //    （2026-11-22 01:09 会话实证：publish 后台跑 16 分钟，
                //    6 次 nudge + 5 次切模型全部打在正常等待上）；
                // ② 进程结束后结果不回填，模型只能自己 tail 日志；
                // ③ handle.finished 无人刷新，Doom Loop 的后台轮询豁免依赖
                //    check_doom_loop 的 try_wait 兜底才没有永久残留。
                // 判定依据是工具自身产物 background_id，与调度方式无关：
                // run_command 恒为 parallelizable(false)，并发组不会命中。
                self.maybe_spawn_background_watch(tc, &mut exec_result);

                // 异步工具「占位阶段」：主循环立刻继续，真实结果由
                // `apply_async_completion` 在完成时就地回填到同一条消息。
                if self
                    .try_tool_async_placeholder(tc, tool_name, &mut exec_result)
                    .await
                {
                    return FinalizeOutcome::Continue;
                }

                // 工具结果链式改写必须在任何下游（会话消息、审计、事件总线、
                // 会话日志）看到结果之前完成；异步占位路径由
                // apply_async_completion 单独处理，不在这里 double-apply。
                let exec_result = self
                    .apply_tool_result_hooks(tool_name, args, exec_result)
                    .await;

                // 验证类命令的成败要单独记账：run_command 非 0 退出码仍是
                // success=true，Goal Gate 收尾时靠这份记录拦住「测试失败却宣称完成」。
                self.record_verification_outcome(tool_name, args, &exec_result);

                let success = exec_result.success;
                let error_msg = exec_result.error.clone();
                let error_code = exec_result.error_code.clone();
                self.record_tool_outcome(&tc.id, tool_name, args, success, error_msg.as_deref())
                    .await;

                // 发送工具调用完成事件
                let recoverable = if success {
                    false
                } else {
                    ToolErrorClass::from_error_message(error_msg.as_deref().unwrap_or("未知错误"))
                        .is_recoverable()
                };
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallFinished {
                        call_id: tc.id.clone(),
                        tool_name: tool_name.to_string(),
                        success,
                        duration_ms: exec_result.duration_ms,
                        error_message: if success { None } else { error_msg.clone() },
                        recoverable,
                    })
                    .await;

                // 内容整形：轮询/同轮去重、编辑后钩子、上下文封顶、截断恢复提示
                let content = self
                    .shape_tool_result_content(
                        tc,
                        tool_name,
                        args,
                        success,
                        error_msg.as_deref(),
                        exec_result.content.clone().unwrap_or_default(),
                    )
                    .await;
                // 结构化结果并入模型可见文本（形状见 Tool::output_schema）
                let mut content = Self::merge_structured_content(
                    content,
                    exec_result.structured_content.as_ref(),
                );
                // 对标 DSH `tool/result.error.code`：失败时把稳定码放进模型可见
                // 文本，模型可据此自纠（而不是只能猜自然语言错误里的关键词）。
                if !success {
                    if let Some(code) = error_code.as_deref() {
                        content.push_str(&format!("\n[error_code: {code}]"));
                    }
                }

                // 引擎归一 B4：把「call_id + 结果正文」成对透出（TUI 结果卡片
                // 按 call_id 精确匹配并解析 diff）。与 ToolCallFinished 互补：
                // 后者只有成功/失败/耗时，不含正文。
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallResult {
                        call_id: tc.id.clone(),
                        content: content.clone(),
                        success,
                        duration_ms: exec_result.duration_ms,
                    })
                    .await;

                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &content));
                // 图片单独以 user 多模态消息投递（tool 消息不能带图片块）
                self.push_tool_result_images(tool_name, &exec_result.images);

                self.record_tool_result_effects(
                    tc,
                    tool_name,
                    args,
                    success,
                    false,
                    &content,
                    exec_result.duration_ms,
                )
                .await;

                // 只在**这次调用失败**之后询问：`consecutive_tool_failures` 会被成功
                // 归零所以无所谓，但空转计数只在「同工具+同参数成功」时清零——判停后
                // 穿插的其它成功若也走这个判定，会重复推同一条终止提示，并把一次健康
                // 调用当成停止信号。
                if !success && self.tool_failure_limit_reached() {
                    if !self.defer_failure_limit_notice {
                        self.push_tool_failure_limit_notice();
                    }
                    return FinalizeOutcome::LimitReached;
                }
                // 工具声明终止（如提问/提交计划）：不再执行本批次剩余调用
                if exec_result.terminate {
                    return FinalizeOutcome::Terminate;
                }
                FinalizeOutcome::Continue
            }
            Err(e) => {
                // 检查是否为权限拒绝错误
                // 如果是，保存到 pending_permission_denied 并稍后弹出权限对话框
                if Self::is_permission_denial(&e) {
                    let raw = format!("{}", e);
                    // Doom Loop 拦截复用 PermissionDenied 通道（审批语义一致），
                    // 但需区别对待：① 剥掉"工具权限不足"前缀——这不是文件系统
                    // 权限问题，避免误导；② 标记 pending_doom_loop，使审批走
                    // 专用分支，批准时清空 executor 的 doom 历史并加 runtime
                    // override，否则重跑仍会被 check_doom_loop 再次拒绝。
                    let (reason, is_doom) = match raw.find("检测到 Doom Loop") {
                        Some(idx) => (raw[idx..].to_string(), true),
                        None => (raw, false),
                    };
                    if is_doom {
                        warn!(
                            "工具 '{}' 执行期触发 Doom Loop，转入专用审批分支",
                            tool_name
                        );
                        self.pending_doom_loop = true;
                    } else {
                        warn!(
                            "工具 '{}' 权限被拒，将弹出权限对话框: {}",
                            tool_name, reason
                        );
                    }
                    self.pending_permission_denied.push((tc.clone(), reason));
                    // 不推送 tool_result，等待用户决定后重新执行
                    return FinalizeOutcome::PermissionDeferred;
                }

                let err_msg = format!("{}", e);
                let recoverable = ToolErrorClass::from_error_message(&err_msg).is_recoverable();
                self.record_tool_outcome(&tc.id, tool_name, args, false, Some(&err_msg))
                    .await;

                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallFinished {
                        call_id: tc.id.clone(),
                        tool_name: tool_name.to_string(),
                        success: false,
                        duration_ms: 0,
                        // v1.0.511：截断留痕，防半截路径误导（见 truncate_error_message）
                        error_message: Some(crate::agent::truncate_error_message(&err_msg, 200)),
                        recoverable,
                    })
                    .await;

                // 将错误结果也作为 tool 消息添加，让模型知道执行失败
                let error_feedback = self
                    .build_tool_failure_content(tool_name, args, &err_msg)
                    .await;
                // 引擎归一 B4：失败路径同样透出结果正文（解析失败/工具错误文本），
                // 让 TUI 结果卡片能显示原因，而不是只有红色状态。
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallResult {
                        call_id: tc.id.clone(),
                        content: error_feedback.clone(),
                        success: false,
                        duration_ms: 0,
                    })
                    .await;

                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &error_feedback));

                self.record_tool_result_effects(
                    tc,
                    tool_name,
                    args,
                    false,
                    true,
                    &error_feedback,
                    0,
                )
                .await;

                if self.tool_failure_limit_reached() {
                    if !self.defer_failure_limit_notice {
                        self.push_tool_failure_limit_notice();
                    }
                    return FinalizeOutcome::LimitReached;
                }
                FinalizeOutcome::Continue
            }
        }
    }

    /// 异步工具占位：已转入后台执行时返回 true（调用方应立即结束本次后处理）。
    ///
    /// 刻意不发 ToolCallFinished：前端工具卡片保持「运行中」，完成时再发
    /// （带真实耗时与正文）。也不计成败 —— 此刻尚无成败。
    pub(crate) async fn try_tool_async_placeholder(
        &mut self,
        tc: &ToolCall,
        tool_name: &str,
        exec_result: &mut ToolExecutionResult,
    ) -> bool {
        let Some(pending) = exec_result.async_pending.clone() else {
            return false;
        };
        let placeholder = exec_result.content.clone().unwrap_or_default();
        let text = if placeholder.is_empty() {
            format!(
                "已转入后台执行（{}），完成后结果会自动回填到本条结果。",
                pending.label
            )
        } else {
            placeholder
        };
        self.messages.push(ChatMessage::tool_result(&tc.id, &text));
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolExecuted {
                call_id: Some(tc.id.clone()),
                tool_name: tool_name.to_string(),
                result: text,
                is_error: false,
                async_pending: true,
                details: None,
            })
            .await;
        true
    }

    /// 记录「验证类命令」的最近成败，供 Goal Gate 收尾门禁使用。
    ///
    /// `run_command` 即使退出码非 0 也返回 `success = true`（退出码在结构化
    /// 契约的 `exit_code` 里），所以不能只看 `exec_result.success`。只对
    /// 构建/测试/lint 命令记账：`rg` 无匹配返回 1 属正常语义，记成失败会让
    /// 正常收尾被拦。
    pub(crate) fn record_verification_outcome(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
        exec_result: &ToolExecutionResult,
    ) {
        if tool_name != "run_command" {
            return;
        }
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return;
        };
        if !crate::agent::heuristics::is_verification_command(command) {
            return;
        }
        let exit_ok = exec_result
            .details
            .as_ref()
            .and_then(|d| d.get("exit_code"))
            .and_then(|v| v.as_i64())
            .map(|code| code == 0)
            .unwrap_or(exec_result.success);
        self.last_verification_failed = !exit_ok;
        if !exit_ok {
            warn!(
                "验证命令失败（退出码非 0），收尾门禁将要求重跑通过: {}",
                command
            );
        }
    }

    /// 统一记账（成功 / 失败都走这里）。
    ///
    /// 涵盖：断路器、连续失败计数、防幻觉失速、失败方案、写成功/失败熔断表、
    /// 未补回改动账本、工具冷却、只读调用复用表、todo_write 同步。
    pub(crate) async fn record_tool_outcome(
        &mut self,
        tool_call_id: &str,
        tool_name: &str,
        args: &serde_json::Value,
        success: bool,
        error_msg: Option<&str>,
    ) {
        // todo_write 是任务列表的权威来源：成功后同步任务进度条，
        // 确保模型调用 todo_write 后进度实时更新（不依赖后续 [task-step] 标记）
        if tool_name == "todo_write" && success {
            self.sync_task_steps_from_todo_write(args).await;
        }

        if success {
            self.state.circuit_breaker.record_success();
            // E2: 工具成功，归零连续失败计数
            self.state.consecutive_tool_failures = 0;
            // 成功说明目标可达、方法有效，复位防幻觉失速计数
            self.state.consecutive_failed_key = None;
            self.state.consecutive_failed_count = 0;
            // 同参数的调用这次成功了 → 此前那些失败不再说明无进展，清空转签名。
            // 注意只按「工具+参数」匹配，其它工具的成功**不**清零（见该方法注释）。
            self.state
                .clear_identical_failure_on_success(tool_name, args);
            // v1.0.389：记录本轮确实产生了写操作（auto_review 门槛）
            if MUTATING_TOOL_NAMES.contains(&tool_name) {
                self.task_mutation_observed = true;
            }
            // 写成功 → 清除同文件的写失败熔断记录
            self.clear_write_failures_after_mutation(tool_name, args);
            self.clear_pending_failed_mutations(tool_name, args);
            // 系统变更台账：run_command 的结构化系统写入也必须留痕。
            if tool_name == "run_command" {
                if let Some(command) = args.get("command").and_then(|v| v.as_str()) {
                    self.record_system_mutation(command);
                }
            }
            self.record_write_success(tool_name, args);
            crate::tool_cooldown::record_success(tool_name);
            // I4：记录本轮已成功执行的只读调用（供后续同参数调用复用）
            if self.is_readonly_tool(tool_name) {
                let dup_key = format!("{}::{}", tool_name, args);
                self.turn_executed_calls
                    .insert(dup_key, tool_call_id.to_string());
            }
            return;
        }

        let err = error_msg.unwrap_or("未知错误");
        let error_class = ToolErrorClass::from_error_message(err);
        let recoverable = error_class.is_recoverable();
        if recoverable {
            debug!("工具 '{}' 可恢复错误（静默反馈）: {}", tool_name, err);
        } else {
            warn!("工具 '{}' 执行失败: {}", tool_name, err);
        }

        // 改动失败先留痕，供收尾时判断「这次改动到底落盘了没有」。刻意放在
        // recoverable 分支之外：参数错误归为可恢复，恰恰是最容易被模型跳过
        // 重试、直接宣称完成的一类（2026-11-07 10:54 空参数 edit_file 实证）。
        self.record_pending_failed_mutation(tool_name, args, err);

        // RecoverableError：可恢复错误不记录断路器失败
        // （对标 MiMo-Code：参数错误/文件不存在等可由模型自我纠正）
        //
        // 「可由模型自我纠正」只对**换了参数的重试**成立，所以这里保持原样：
        // 无进展重发不去污染 consecutive_tool_failures——那个计数会被任何一次工具
        // 成功归零（见上面的 success 分支），穿插一次 read_file 就能把它清零，
        // 拿它当空转闸门恰好继承了它要治的那个失效。空转由 `identical_failure`
        // 自持计数，硬停在 `tool_failure_limit_reached()` 里独立判定。
        // 【会话实证】session_202611042048359350000（2026-11-04 21:02–22:25）里
        // `write_file` 缺 `content` 被原样重发 **49 次**，报错逐字相同；因参数错误
        // 归类为 `is_recoverable()`，`consecutive_tool_failures` 全程为 0，5 次
        // Mistake Limits 形同虚设，而按目标计数的 `consecutive_failed_key` 又被
        // 穿插的成功反复归零，连换策略提示都是 0 次触发。
        let identical_streak = self.state.record_identical_failure(tool_name, args, err);
        if !recoverable {
            self.state.circuit_breaker.record_failure();
            // E2: 工具执行失败，递增连续失败计数
            self.state.consecutive_tool_failures += 1;
            // 仅不可恢复错误才记录失败方案（避免策略误导）
            if error_class.needs_strategy_change() {
                self.state.failed_approaches.push(format!(
                    "{}: {}",
                    tool_name,
                    error_class.recovery_hint()
                ));
                if self.state.failed_approaches.len() > 5 {
                    self.state.failed_approaches.remove(0);
                }
            }
        }

        // 只注入一次：达到阈值后每次失败都推一条同文系统提示，既淹没报错本身，
        // 也让模型读到一堆重复提示而没有新信息。
        if identical_streak >= IDENTICAL_FAILURE_HINT_AT
            && !self.state.identical_failure.hint_injected
        {
            self.state.identical_failure.hint_injected = true;
            let head: String = err.chars().take(200).collect();
            warn!(
                "无进展空转：'{}' 同参数同报错连续失败 {} 次",
                tool_name, identical_streak
            );
            self.messages.push(ChatMessage::system(format!(
                "（系统提示）你已经连续 {identical_streak} 次用**完全相同的参数**调用 {tool_name}，\
                 每次都得到同一个报错：{head}\n\
                 原样重发不会产生不同结果，也不会自己补回缺失的参数。请改变这次调用本身：\
                 按工具的正确形态补齐必需参数、重新 read_file 后复制最新锚点，或换一种工具与方法；\
                 若确认无法推进，请直接停下并说明阻塞点，不要继续空转。"
            )));
        }

        // 防幻觉失速检测：即便可恢复错误，也统计"同一归一化目标"连续失败，
        // 达到阈值即注入换策略强提示，避免模型（尤其小模型）反复臆造路径空转烧 token。
        self.record_consecutive_failed_target(tool_name, args);

        // 只读工具失败不触发冷却 / 写失败熔断（模型可安全换参数重试）
        if self.is_readonly_tool(tool_name) {
            debug!(
                "只读工具 '{}' 失败（不触发冷却/写熔断）: {}",
                tool_name, err
            );
        } else {
            self.record_write_failure(tool_name, args, err);
            let cooldown_snap = crate::tool_cooldown::record_failure(tool_name, None, None);
            if cooldown_snap.is_cooling_down {
                warn!(
                    "工具 '{}' 进入冷却（第 {} 次，剩余 {} 秒）",
                    tool_name, cooldown_snap.cooldown_count, cooldown_snap.cooldown_remaining_secs
                );
            }
        }
    }

    /// 构造模型可见的失败内容（含自动重读最新文件 / 分类恢复建议）。
    pub(crate) async fn build_tool_failure_content(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
        error_msg: &str,
    ) -> String {
        // 失败时自动重试：读取最新文件内容，帮助模型基于最新内容重新编辑。
        // R47-根因修复：从仅 edit_file 扩展至所有"锚点定位型"编辑工具
        // （edit_file / multi_edit / multi_file_edit / syntax_aware_edit /
        // apply_patch / patch / hash_edit / hashline_edit / insert_at_line /
        // replace_lines）。这些工具的失败根因几乎等价——待替换的
        // old_content/anchor 与磁盘当前内容不一致（上次编辑已生效、读取
        // 内容过时或模型凭记忆编造上下文），此时换 new_string 无济于事，
        // 必须给模型最新文件内容才能真正收敛；否则失败会退化为
        // "建议: 未知错误"，模型只能盲目重试。
        if !Self::is_anchor_reread_tool(tool_name) {
            // 使用精细化错误分类生成恢复提示
            let error_class = ToolErrorClass::from_error_message(error_msg);
            return format!(
                "工具 {} 执行失败: {}\n建议: {}",
                tool_name,
                error_msg,
                error_class.recovery_hint()
            );
        }

        // edit_file 的 0 匹配诊断本身已带「最接近位置 + 差异行 + 可直接使用的
        // old_str」（见 write_edit.rs），再整文件回读只会用无关头部把上下文灌满、
        // 反而盖住关键差异（2026-11-30 会话实证：每次锚点失败都自动回读 2000 行）。
        // 已有定位证据时直接返回诊断，让模型基于那几行改锚点。
        if error_msg.contains("最接近位置") || error_msg.contains("可直接使用的 old_str")
        {
            return format!(
                "编辑失败: {error_msg}\n\n提示: 上面已给出最接近位置与可直接使用的 old_str，\
                 请直接基于该片段修正，不要整文件重读后再猜测。"
            );
        }

        // 复用 extract_affected_files 提取受影响的第一个文件
        let file_path = Self::extract_affected_files(tool_name, args, &self.project_root)
            .into_iter()
            .next()
            .unwrap_or_default();

        if file_path.is_empty() {
            // 未能确定目标文件时退化为分类提示，避免空 path 触发 read_file 报错
            let error_class = ToolErrorClass::from_error_message(error_msg);
            return format!(
                "工具 {} 执行失败: {}\n建议: {}",
                tool_name,
                error_msg,
                error_class.recovery_hint()
            );
        }

        // edit_file 的「old_str 匹配 N 处（行: a, b）不唯一 / 无法确定目标」同样是
        // 自足诊断：候选行号已全部列出，整文件回读（默认 2000 行）只会把候选行埋进
        // 无关内容。2026-12-21 会话实证：一次锚点歧义触发 2000 行回读，模型随后还要
        // 再 search 一次才拿到可消歧的上下文。这里改为只回读候选行附近的小窗口。
        if tool_name == "edit_file"
            && (error_msg.contains("不唯一") || error_msg.contains("无法确定目标"))
        {
            let mut hints = String::new();
            for line in ambiguity_candidate_lines(error_msg) {
                // read_file 的 offset 是 0-based，候选行号 line 是 1-based：
                // 想看 line-2..line+2 共 5 行，起点应为 0-based 的 line-3。
                let offset = line.saturating_sub(3);
                let read = self
                    .executor
                    .execute(
                        "read_file",
                        &serde_json::json!({
                            "path": &file_path,
                            "offset": offset,
                            "limit": 5
                        }),
                    )
                    .await;
                if let Ok(exec) = read {
                    if exec.success {
                        if let Some(content) = exec.content {
                            hints.push_str(&format!("\n--- 候选行 {line} 附近 ---\n{content}"));
                        }
                    }
                }
                if hints.chars().count() >= 2_000 {
                    break;
                }
            }
            return if hints.is_empty() {
                format!(
                    "编辑失败: {error_msg}\n\n提示: 上面已列出全部候选行号，请直接挑一行作为 \
                     start_line 重试，不要整文件重读后再猜。"
                )
            } else {
                format!(
                    "编辑失败: {error_msg}\n\n只回读了候选行附近（未整文件重读）：{hints}\n\n\
                     请用 start_line=<候选行号> 重试。"
                )
            };
        }

        let read_result = self
            .executor
            .execute("read_file", &serde_json::json!({"path": &file_path}))
            .await;

        match read_result {
            Ok(read_exec) if read_exec.success => {
                let latest_content = read_exec.content.unwrap_or_default();
                // 截断过长的文件内容，避免上下文爆炸
                let truncated = if latest_content.len() > 8000 {
                    // 安全截断：找到 8000 字节附近的字符边界
                    let mut end = 8000;
                    while end > 0 && !latest_content.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!(
                        "{}...(已截断，共 {} 字符)",
                        &latest_content[..end],
                        latest_content.chars().count()
                    ) // R13-F15: 显示字符数而非字节数
                } else {
                    latest_content
                };
                format!(
                    "编辑失败: {}\n\n已自动读取最新文件内容:\n{}\n\n请基于此内容重新编辑。",
                    error_msg, truncated
                )
            }
            _ => {
                format!(
                    "编辑失败: {}\n提示: 请先用 read_file 读取最新内容，再重新编辑。",
                    error_msg
                )
            }
        }
    }

    /// 内容整形：轮询去重 → 同轮指纹去重 → 编辑后钩子 → 上下文封顶 → 截断恢复提示。
    ///
    /// `raw_content` 为工具成功时的原始输出；失败内容由
    /// [`build_tool_failure_content`](Self::build_tool_failure_content) 生成。
    pub(crate) async fn shape_tool_result_content(
        &mut self,
        tc: &ToolCall,
        tool_name: &str,
        args: &serde_json::Value,
        success: bool,
        error_msg: Option<&str>,
        raw_content: String,
    ) -> String {
        let mut result_content = if success {
            raw_content
        } else {
            let base = self
                .build_tool_failure_content(tool_name, args, error_msg.unwrap_or("未知错误"))
                .await;
            // 失败时工具常已带回真实 stdout/stderr（最典型的是 run_command 的
            // "命令退出码: N / [stderr]"），而 build_tool_failure_content 只拿到
            // error_msg，会把这些证据整段丢掉，模型只剩「建议: 未知错误」可看，
            // 于是反复重跑同一条命令（2026-11-30 会话实证）。这里把原始输出补回。
            let raw = raw_content.trim();
            if raw.is_empty() || base.contains(raw) {
                base
            } else {
                let capped: String = raw.chars().take(4000).collect();
                format!(
                    "{base}\n\n[工具原始输出（失败时证据，先看这里再改）]\n{capped}{}",
                    if raw.chars().count() > 4000 {
                        "\n...[已截断，完整输出见工具结果详情页]"
                    } else {
                        ""
                    }
                )
            }
        };

        // 同一文件重叠区间的「重复读取提示」已在 v1.0.633 移除：它会改写工具
        // 结果正文（破坏该点之后的前缀缓存），且与 `step_decide` 的只读 churn
        // 提示重复。

        // v1.0.463 跨迭代「轮询去重」：`read_tool_result` 反复读取同一个
        // 内容未变的结果时，抑制重复内容并给出「停止轮询」的提示。
        // 与 B2（同轮指纹去重、每轮清空）不同，本表**跨推理轮保留** ——
        // 2026-10-15 会话实证：父代理在 5 个连续迭代里用相同参数轮询同一
        // 批次的占位结果，每次都把同一段「已完成 k/N」文本重新灌进上下文
        // （另有同一页被读了 2 遍）。内容一旦发生实质变化（任务完成 / 有新
        // 输出 / 翻到新页）指纹即不同，本逻辑自动重置计数、放行新内容。
        let mut poll_suppressed = false;
        if let (true, "read_tool_result", Some(pid)) = (
            success,
            tool_name,
            // v1.0.478：查询键归一化。executor 支持 `id` 别名（见
            // execute_read_tool_result 的 v1.0.445 注释），模型可能用
            // `id` 或 `tool_call_id` 轮询同一批次；此前只认 `tool_call_id`，
            // 导致键永不命中 → 每次都放行 → 父代理连续多轮空转等待。
            args.get("tool_call_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str()),
        ) {
            let fingerprint =
                Self::tool_result_fingerprint(&Self::normalize_poll_volatile(&result_content));
            // 先克隆出上一轮状态，避免在 match 中同时持有不可变 / 可变借用
            let prev = self.poll_repeat_state.get(pid).cloned();
            let repeat = match prev {
                Some((prev_fp, n)) if prev_fp == fingerprint => Some(n + 1),
                _ => None,
            };
            let count = repeat.unwrap_or(1);
            self.poll_repeat_state
                .insert(pid.to_string(), (fingerprint, count));
            // v1.0.565：抑制文案必须区分「真在跑」与「批次已收口但旧占位仍留在上下文」。
            // 后者说明后台结果已落库或已放弃等待，继续说「结果尚未生成」会让父代理
            // 停止轮询、结束会话，把已完成子代理的结论留在 store 里无人消费
            // （2026-11-28 10:32 会话实证）。
            let batch_closed =
                sinocode_tools::tool_result_store::get_batch(pid).is_some_and(|b| !b.running);
            if repeat.is_some() {
                // v1.0.478：第 2 次起把文案升级为硬指令。实测父代理会连续
                // 33 次轮询同一批次的占位结果（每次内容逐字一致），仅靠
                // 「请不要继续轮询」的软提示收效甚微；这里明确要求立即结束
                // 本轮回复，让 run 的 Responding 分支去阻塞等待后台批次。
                // v1.0.579 文案修正：旧文案「第 1 次读取时已完整返回」描述的是
                // 去重口径（首读内容与本次逐字一致），弱模型会误读成「结果已
                // 生成且已读走」→ 接着误判「结果已丢失、不可恢复」→ 重派任务
                // （2026-11-16 21:02 会话 22:49 实证，白耗 4 轮）。新文案把
                // 「批次仍在跑、结果尚未生成、并非丢失」说透。
                result_content = if batch_closed {
                    format!(
                        "[重复轮询已抑制（同一 tool_call_id={pid}）。该批次已收口，\
                         本条为重复的旧进度占位，不是最新结果。\
                         请改用 read_tool_result(tool_call_id=\"{pid}\", page=0) 读取完成后的正文；\
                         若正文说明聚合未完成，可按批次进度里列出的子代理 id 分别取回已落盘结论。]"
                    )
                } else if count >= 2 {
                    format!(
                        "[重复轮询已抑制（同一 tool_call_id={} 已第 {} 次读到逐字相同的占位内容）。\
                         该后台批次**仍在运行，结果尚未生成**：此前每次读取拿到的都是同一段进度占位，\
                         不是完整结果，也不是结果丢失，请勿重派任务。继续轮询只会空耗轮次且拿不到新信息。\
                         **请立即结束本轮回复，不要再调用任何工具**；批次完成后，系统会带着真实结果\
                         自动重新进入推理。]",
                        pid, count
                    )
                } else {
                    format!(
                        "[重复轮询已抑制: 返回内容与上次读取完全一致（同一 tool_call_id \
                         已读取第 {} 次）。请勿在本轮或后续迭代继续轮询；转去处理\
                         其它可独立推进的工作，待内容发生实质变化（任务完成 / 有新输出）\
                         后再读取]",
                        count
                    )
                };
                poll_suppressed = true;
            }
        }

        // v1.0.642：`job_output` 跨迭代轮询去重。
        //
        // 2026-12-09 21:20 会话实证：后台 `cargo test` 的 stdout 经管道缓冲，
        // 完成前始终为空，模型连续 73 次用同一参数轮询同一作业；每次结果只差
        // 「已运行=Ns」，其余逐字相同，把 ~42KB 相同文本灌进历史。
        // 按作业 id 记录归一化后的指纹：内容（状态/输出字节数/输出正文）一变即
        // 自动放行并重置计数；连续读到相同内容时替换为一句「没有新输出」提示。
        //
        // 注意**不能**像 `read_tool_result` 那样要求「立即结束本轮回复」：后台
        // 命令是 blocking=false，收尾时不存在可等待的阻塞任务，模型若直接收尾，
        // `settle_all_async_tools` 会放弃看护、真实结果不再回填。此处只抑制
        // 重复内容、控制上下文膨胀，不改变「继续等待」的推进方式。
        if !poll_suppressed && success && tool_name == "job_output" {
            let job_key = args.get("id").and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            });
            if let Some(job_id) = job_key {
                let fingerprint =
                    Self::tool_result_fingerprint(&Self::normalize_poll_volatile(&result_content));
                let key = format!("job:{job_id}");
                let prev = self.poll_repeat_state.get(&key).cloned();
                let repeat = match prev {
                    Some((prev_fp, n)) if prev_fp == fingerprint => Some(n + 1),
                    _ => None,
                };
                let count = repeat.unwrap_or(1);
                self.poll_repeat_state.insert(key, (fingerprint, count));
                if repeat.is_some() {
                    let running = result_content.contains("状态=running");
                    result_content = if running {
                        format!(
                            "[重复轮询已抑制（后台作业 #{} 自上次读取以来没有新输出，且仍在运行；\
                             相同内容已第 {} 次读取，不再重复注入）。作业完成时系统会把真实结果\
                             自动回填到原调用并通知你；期间请避免连续轮询同一作业，\
                             可先推进其它可独立开展的工作。]",
                            job_id, count
                        )
                    } else {
                        format!(
                            "[重复轮询已抑制（后台作业 #{} 已结束，状态 / 退出码 / 输出与上次读取\
                             完全一致，已第 {} 次读取）。结果已完整返回，请基于已有结果继续，\
                             无需重复读取。]",
                            job_id, count
                        )
                    };
                    poll_suppressed = true;
                }
            }
        }

        // B2：同轮重复工具结果指纹去重（对齐 Reasonix `dedupeProviderVisibleResult`）。
        // 同一推理轮内已出现字节一致的成功输出时，后续结果替换为一行去重标记
        // （完整内容按首次 tool_call_id 保留在全局 store，供 read_tool_result 恢复）。
        if !poll_suppressed && success && !result_content.is_empty() {
            let fingerprint = Self::tool_result_fingerprint(&result_content);
            if let Some(existing_id) = self.turn_result_fingerprints.get(&fingerprint).cloned() {
                result_content = format!(
                    "[重复工具结果已省略: 与本轮 tool_call_id={} 的输出完全一致。\
                     完整内容可用 read_tool_result 工具按该 ID 分页读取]",
                    existing_id
                );
            } else {
                self.turn_result_fingerprints
                    .insert(fingerprint, tc.id.clone());
                self.store_tool_result(&tc.id, &result_content);
            }
        }

        // Git 快照按「工具事件」失效（v1.0.603 空转修复）。
        //
        // 旧实现只在**新用户轮次**复位 `git_snapshot_loaded`，同轮内一切命令都不会
        // 让快照重建。后果是自维持的空转环：用户在 17:17 插话 → 采集快照（记的是
        // 8b169710、2 个改动文件）→ 模型在同一轮里 commit 了 0438da6f/655f71c9、
        // 工作区变成 7 个改动文件 → 快照文字永不更新 → 模型每轮读到「快照 vs 实测
        // 不一致」→ 判定「快照过时、须复核」→ 再跑一次 git status → 实测又被下一轮
        // 同一份旧快照否定。2026-11-27 GUI 会话实证：17:17–17:43 共 208 次工具调用，
        // 其中 73 次是 git status，模型在 12 个时刻逐字点名 “the git snapshot is stale”。
        //
        // 任何可能改变仓库状态的命令成功后都让快照失效，下一轮构建提示词时重采
        // （采集成本约几十毫秒，远低于一次 git status 往返 + 一轮 LLM）。
        // `run_command` 覆盖 git/cargo/npm 等全部命令类工具；文件编辑类工具在
        // `is_file_edit_tool` 名下单独判定（两者可能有交集，重复置位无害）。
        if success && (tool_name == "run_command" || self.is_file_edit_tool(tool_name)) {
            self.git_snapshot_loaded = false;
        }

        // B：todo_write 回执补齐权威全量清单。
        //
        // `execute_todo_write` 只能看到本次变更项，拿不到持久全貌；其自身注释
        // （misc_tools.rs）已记录"模型看不出进度而连写 8 次"的事故。core 持有
        // state.task_steps / task_step_statuses，在这里补一份快照，让模型第一次
        // 就能确认进度，不必靠重写清单去"确认"。
        if success && tool_name == "todo_write" {
            let canonical = sinocode_tools::normalize_tool_args(tool_name, args);
            let effective = canonical.as_ref().unwrap_or(args);
            let fingerprint = Self::tool_result_fingerprint(&effective.to_string());
            let unchanged =
                self.last_todo_write_fingerprint.as_deref() == Some(fingerprint.as_str());
            self.last_todo_write_fingerprint = Some(fingerprint);

            if !self.state.task_steps.is_empty() {
                let done = self
                    .state
                    .task_step_statuses
                    .iter()
                    .filter(|s| s.as_str() == "completed")
                    .count();
                result_content.push_str(&format!(
                    "\n\n[当前任务进度 {}/{}]\n",
                    done,
                    self.state.task_steps.len()
                ));
                for (i, step) in self.state.task_steps.iter().enumerate() {
                    let mark = match self.state.task_step_statuses.get(i).map(|s| s.as_str()) {
                        Some("completed") => "x",
                        Some("in_progress") => "~",
                        _ => " ",
                    };
                    result_content.push_str(&format!("[{mark}] {step}\n"));
                }
            }
            if unchanged {
                result_content
                    .push_str("\n[本次清单与上次完全相同，未产生任何变更；请勿重复同步任务列表。]");
            }
        }

        // 编辑后钩子：自动 lint / 自动 test
        // 文件修改后自动检查代码质量，形成"编辑→检查→修复"闭环。
        // 判定依据是工具名（is_file_edit_tool），与调度方式无关：文件编辑类工具
        // 在注册表中全部 parallelizable(false)，故并发组不会命中本分支。
        let result_content = if success && self.is_file_edit_tool(tool_name) {
            self.run_post_edit_hooks(&result_content, args).await
        } else {
            result_content
        };

        // B1：记录截断前的完整内容，用于判定是否发生截断并附加恢复提示
        let result_content_before_cap = result_content.clone();

        // guard_context_overflow：执行期对单条工具输出做预算控制
        // （防止单条 grep/cat 撑爆历史）
        let result_content = crate::context::guard_context_overflow(
            tool_name,
            &result_content,
            self.context.token_usage(),
            self.context.budget().total_capacity,
        );
        // cap_tool_output_for_history：512KB 硬上限兜底
        // （保护 prompt cache）
        let result_content =
            crate::context::cap_tool_output_for_history(tool_name, &result_content);

        // B1：截断恢复提示（对齐 Reasonix `session_tool_result`）
        // 模型可见内容若被截断/压缩（与本地完整内容不一致），附加一行提示，
        // 模型可用 read_tool_result 按 tool_call_id 分页恢复完整内容。
        if result_content != result_content_before_cap
            && !result_content.starts_with("[重复工具结果已省略")
            && !result_content.starts_with("[重复轮询已抑制")
        {
            format!(
                "{}\n\n[完整结果已暂存于本地，可用 read_tool_result 按 tool_call_id={} 分页读取]",
                result_content, tc.id
            )
        } else {
            result_content
        }
    }

    /// 后处理副作用：token 审计、PostToolUse 钩子、文件活动、事件总线、
    /// 会话日志、软中断 / 手动压缩。
    ///
    /// `is_execution_error` 区分「工具返回 success=false」（PostToolUse）与
    /// 「执行期异常」（PostToolUseFailure），沿用两条主循环的既有语义。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn record_tool_result_effects(
        &mut self,
        tc: &ToolCall,
        tool_name: &str,
        args: &serde_json::Value,
        success: bool,
        is_execution_error: bool,
        content: &str,
        duration_ms: u64,
    ) {
        // 系统变更台账：成功的只读回读命令标记对应变更为已验证。
        if success && tool_name == "run_command" {
            self.mark_system_mutation_verified(args, content);
        }
        // E3: 工具 Token 成本审计
        self.record_tool_token_usage(tool_name, &tc.function.arguments, content);

        // PostToolUse / PostToolUseFailure hook
        if is_execution_error {
            self.run_post_tool_use_failure(tool_name, args, content)
                .await;
        } else {
            self.run_post_tool_use(tool_name, args, content).await;
        }

        // G9: File Activity 追踪
        // 记录工具对文件的读写活动，用于会话级文件访问历史和热度统计
        self.record_file_activity(tool_name, args, success, content);

        // G7: 发布工具完成事件到 Event Bus
        // R9-BUG-003: 仅在 session_id 存在时发布；执行期异常也视为一次完成
        // （调用方已经落定了 tool_result，模型侧不会再重试同一调用）。
        if let Some(sid) = self.session_id.as_deref() {
            crate::event_bus::publish_tool_completed(sid, &tc.id, tool_name, success, duration_ms);
        }

        // G14: 软中断注入 + 手动压缩
        // 在工具执行后的安全点，检查是否有用户补充信息待注入。
        // 统一走 inject_soft_interrupts：用户来源以 user 消息注入，
        // 让模型在下一轮推理时作为新指令看到。
        if let Some(sid) = self.session_id.clone() {
            if let Err(e) = self.handle_manual_compact().await {
                warn!("ManualCompact 处理失败: {}", e);
            }
            // goal-round 续轮对用户插话让路（与 drain_steering_queue / 主循环
            // 收尾兜底同口径）：用户输入优先于目标驱动。这里不消费队列，外层
            // 驱动看到 pending_count > 0 会停止续轮，插话留给下一用户轮次注入。
            // 若在此提前消费，pending_count 归零，外层不再让路，用户插话会在
            // 受限的 goal-round 权威下被处理。
            if self.goal_turn_authority == crate::agent::goal_lifecycle::GoalAuthority::GoalRound {
                if crate::soft_interrupt::pending_count(&sid) > 0 {
                    info!("goal-round 让路：用户插话留待下一用户轮次注入（G14 注入点）");
                }
            } else {
                let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(&sid);
                self.inject_soft_interrupts(interrupts);
            }
        }
    }

    /// 把工具返回的结构化结果并入模型可见文本。
    ///
    /// 自然语言摘要仍然保留在前，JSON 追加在后——模型既能读到解释，也能解析
    /// 精确字段（退出码、行号等）而不必从散文里猜。`None` 时原样返回。
    pub(crate) fn merge_structured_content(
        content: String,
        structured: Option<&serde_json::Value>,
    ) -> String {
        match structured {
            Some(v) => format!("{}\n\n[structured_content]\n{}", content, v),
            None => content,
        }
    }

    /// 当前模型是否支持图像输入。
    ///
    /// 与 CLI 用户附图入口（`repl/run.rs`）同口径：能力位查不到（`None`）
    /// 按支持处理，只有明确 `false` 才降级。路由模式下优先取最后一次实际
    /// 路由到的模型，无路由时取 provider 配置。
    fn current_model_supports_images(&self) -> bool {
        match &self.router {
            Some(router) => {
                let model = router
                    .get_last_route_info()
                    .map(|info| info.actual_model)
                    .unwrap_or_else(|| self.model_name().to_string());
                router.supports_images(&model).unwrap_or(true)
            }
            None => self.provider.supports_images(),
        }
    }

    /// 把工具返回的图片作为一条 user 多模态消息追加到历史。
    ///
    /// OpenAI 兼容协议规定 tool 角色消息的内容只能是字符串，不能携带图片块；
    /// 因此图片必须紧跟在 tool_result 之后以 user 消息投递（Anthropic 的
    /// tool_result 同样允许后续 user 消息）。图片为空时不产生任何消息。
    ///
    /// 能力门控（对标 DSH `read-image.ts:136-138`）：模型明确不支持图像输入时
    /// 不注入多模态消息（端点会 400 或静默丢图），降级为文本元信息，并把原图
    /// 存入附件仓库发 id，切到多模态模型后用 `read_attachment` 可重新查看。
    pub(crate) fn push_tool_result_images(&mut self, tool_name: &str, images: &[ToolImage]) {
        if images.is_empty() {
            return;
        }
        if !self.current_model_supports_images() {
            let model = self.model_name().to_string();
            let notes: Vec<String> = images
                .iter()
                .map(|img| {
                    match self
                        .attachment_store
                        .store_image(&img.media_type, &img.data)
                    {
                        Ok(id) => format!(
                        "- {}（attachment_id=\"{}\"，可切到多模态模型后用 read_attachment 取回）",
                        img.media_type, id
                    ),
                        Err(_) => format!("- {}（无法存入附件仓库）", img.media_type),
                    }
                })
                .collect();
            let caption = format!(
                "[{} 返回了 {} 张图片，但当前模型 {} 不支持图像输入，图片未注入上下文。\n{}]",
                tool_name,
                images.len(),
                model,
                notes.join("\n")
            );
            self.messages.push(ChatMessage::user_injected(caption));
            return;
        }
        let caption = format!(
            "[{} 返回的图片（共 {} 张），请直接查看]",
            tool_name,
            images.len()
        );
        let pairs: Vec<(String, String)> = images
            .iter()
            .map(|img| (img.media_type.clone(), img.data.clone()))
            .collect();
        let mut image_msg = ChatMessage::user_multimodal(&caption, pairs);
        image_msg.name = Some(ChatMessage::INJECTED_MARKER.to_string());
        self.messages.push(image_msg);
    }

    /// 放弃剩余工具调用：为每个调用补一条 tool_result，避免悬空。
    ///
    /// 协议要求每个 tool_call 必须有且仅有一条 tool 消息；提前 `break` 会让
    /// 后续调用悬空，下一轮请求被服务端以 400 拒绝。
    ///
    /// `started_indices` 用于 CLI 路径：它在执行前就已为整批调用发过
    /// `ToolCallStarted`，因此这里必须为已发过的事件配对补发
    /// `ToolCallFinished`（`start_idx` 为 `remaining[0]` 在该批中的绝对下标）；
    /// GUI 串行路径是「执行前才发 Started」，剩余调用从未开始，传 `None` 即可。
    pub(crate) async fn skip_tool_calls(
        &mut self,
        remaining: &[ToolCall],
        start_idx: usize,
        started_indices: Option<&HashSet<usize>>,
        reason: &str,
    ) {
        for (offset, tc) in remaining.iter().enumerate() {
            self.messages
                .push(ChatMessage::tool_result(&tc.id, reason.to_string()));
            let was_started = started_indices
                .map(|set| set.contains(&(start_idx + offset)))
                .unwrap_or(false);
            if was_started {
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallFinished {
                        call_id: tc.id.clone(),
                        tool_name: tc.function.name.clone(),
                        success: false,
                        duration_ms: 0,
                        error_message: Some(reason.to_string()),
                        recoverable: true,
                    })
                    .await;
            }
        }
    }

    /// E2: Mistake Limits 检查（是否达到连续失败上限）。
    ///
    /// 两条独立的停止条件：
    /// 1. `consecutive_tool_failures` —— 连续**不可恢复**失败数，任一工具成功即归零；
    /// 2. `identical_failure.count` —— 同工具+同参数+同报错的原样重发数，
    ///    **不随穿插的成功归零**。
    ///
    /// (2) 必须自带闸门而不能挂到 (1) 上：可恢复错误（参数缺字段这类）原本
    /// 不计入 (1)，而把计数借给 (1) 又会让一次穿插的 read_file 成功把它清零
    /// ——恰好复现 (2) 要治的失效。会话实证见
    /// [`AgentLoopState::identical_failure`](super::super::AgentLoopState::identical_failure)。
    ///
    /// 提示语由 [`push_tool_failure_limit_notice`](Self::push_tool_failure_limit_notice)
    /// 单独插入：CLI 需先为被跳过的剩余调用补齐 tool_result / Finished 事件，
    /// 系统提示必须排在这些 tool 消息之后，否则会打断 assistant→tool 的配对。
    pub(crate) fn tool_failure_limit_reached(&self) -> bool {
        self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES
            || self.state.identical_failure.count >= IDENTICAL_FAILURE_HARD_STOP
    }

    /// 达到上限时注入的系统提示（文案与两条主循环的历史口径一致）。
    ///
    /// 按触发原因分别措辞：连续失败说「检查参数/权限/环境」，无进展重发说
    /// 「原样重发无效」——后者若套用前者的文案，会把模型推向「换个环境再试」，
    /// 而它该做的是改变这次调用本身。
    pub(crate) fn push_tool_failure_limit_notice(&mut self) {
        let streak = self.state.identical_failure.count;
        if streak >= IDENTICAL_FAILURE_HARD_STOP {
            warn!(
                "同一调用原样重发达到上限 {}，终止当前迭代",
                IDENTICAL_FAILURE_HARD_STOP
            );
            let tool = self
                .state
                .identical_failure
                .target
                .as_deref()
                .and_then(|t| t.split('\u{0}').next())
                .unwrap_or("工具");
            self.messages.push(ChatMessage::system(format!(
                "⚠️ 你对 {tool} 的同一个调用（参数逐字相同、每次报错也相同）已连续失败 {streak} 次，已自动停止本轮。\
                原样重发不会产生不同结果：请改变这次调用本身——按工具的正确形态补齐必需参数、\
                重新 read_file 后复制最新内容，或换一种工具与方法；若确认无法推进，请停下并说明阻塞点。"
            )));
            return;
        }
        warn!(
            "连续工具失败达到上限 {}，终止当前迭代",
            MAX_CONSECUTIVE_TOOL_FAILURES
        );
        self.messages.push(ChatMessage::system(format!(
            "⚠️ 连续 {} 次工具调用失败，已自动停止。\
            请检查工具参数、权限或环境配置后重试。",
            self.state.consecutive_tool_failures
        )));
    }

    /// 工具执行错误是否为「权限不足 / 需审批」类。
    ///
    /// 单独提出是因为它同时被两处消费：
    /// 1. [`AgentLoop::finalize_tool_call`]——决定是转入审批对话框（不写 tool_result）
    ///    还是作为普通失败反馈给模型；
    /// 2. 并发分支——此类错误走审批通道、**不计入** `parallelism_budget` 的
    ///    成功/失败统计（合并前该分支在统计之前 `continue`，语义保持不变）。
    pub(crate) fn is_permission_denial(e: &ToolError) -> bool {
        matches!(
            e,
            ToolError::PermissionDenied(_) | ToolError::RequiresApproval(_)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::create_default_test_agent;

    /// 回读窗口测试需要真实可执行的 read_file：executor 的 working_dir 与
    /// agent.project_root 都指向 tempdir，edit_file 的相对路径才能命中。
    fn agent_with_workdir(dir: &std::path::Path) -> AgentLoop {
        let registry = std::sync::Arc::new(sinocode_tools::registry::ToolRegistry::default());
        let ctx = sinocode_tools::types::ToolContext {
            working_dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let executor =
            std::sync::Arc::new(sinocode_tools::executor::ToolExecutor::new(registry, ctx));
        let mut agent = AgentLoop::new(
            crate::agent::AgentLoopConfig::default(),
            std::sync::Arc::new(NoopChatProvider),
            executor,
        );
        agent.set_project_root(dir.to_path_buf());
        agent
    }

    struct NoopChatProvider;

    #[async_trait::async_trait]
    impl sinocode_models::provider::ModelProvider for NoopChatProvider {
        async fn chat(
            &self,
            _request: sinocode_models::types::ChatRequest,
        ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
            Err(sinocode_models::error::ModelError::ApiError(
                "测试桩：不应发起推理".to_string(),
            ))
        }

        fn provider_type(&self) -> sinocode_models::provider::ProviderType {
            sinocode_models::provider::ProviderType::OpenAI
        }

        fn config(&self) -> &sinocode_models::provider::ProviderConfig {
            static CONFIG: std::sync::OnceLock<sinocode_models::provider::ProviderConfig> =
                std::sync::OnceLock::new();
            CONFIG.get_or_init(|| sinocode_models::provider::ProviderConfig::openai("k"))
        }
    }

    /// 结构化结果只在存在时追加，且保留原有自然语言摘要（模型两种都能用）。
    #[test]
    fn merge_structured_content_appends_json_only_when_present() {
        let content = "退出码 0，耗时 12ms".to_string();
        assert_eq!(
            AgentLoop::merge_structured_content(content.clone(), None),
            content
        );

        let json = serde_json::json!({"exit_code": 0, "wall_time_ms": 12});
        let merged = AgentLoop::merge_structured_content(content.clone(), Some(&json));
        assert!(merged.starts_with(&content), "自然语言摘要必须保留在前");
        assert!(merged.contains("[structured_content]"));
        assert!(merged.contains("\"exit_code\":0"));
    }

    fn test_agent() -> AgentLoop {
        create_default_test_agent()
    }

    fn tool_call(name: &str) -> ToolCall {
        ToolCall {
            id: "call_test".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    /// v1.0.633：同一文件重叠区间重读不再改写工具结果正文。
    ///
    /// 旧行为在第 3 次重叠读时往结果前拼「重复读取提示」，改写历史字节、
    /// 破坏前缀缓存；现由 `step_decide` 的只读 churn 提示统一处理。
    #[tokio::test]
    async fn repeated_overlapping_read_no_longer_rewrites_result() {
        let mut agent = test_agent();
        let tc = tool_call("read_file");
        let args = serde_json::json!({"file_path": "render.rs"});
        let page = "[FILE_READ_META: file='render.rs', total_lines=100, read_range=350-429, status=PARTIAL]\nbody";
        for _ in 0..4 {
            let shaped = agent
                .shape_tool_result_content(&tc, "read_file", &args, true, None, page.to_string())
                .await;
            assert!(
                !shaped.contains("重复读取提示"),
                "工具结果正文不得被守卫改写：{shaped}"
            );
        }
    }

    /// B：todo_write 回执带 core 权威全量清单；重复提交同一清单时提示无变更。
    #[tokio::test]
    async fn todo_receipt_includes_full_progress_and_detects_noop() {
        let mut agent = test_agent();
        agent.state.task_steps = vec!["定位源码".to_string(), "改文案".to_string()];
        agent.state.task_step_statuses = vec!["completed".to_string(), "in_progress".to_string()];
        let tc = tool_call("todo_write");
        let args = serde_json::json!({
            "merge": true,
            "todos": [{"content": "定位源码", "status": "completed"}]
        });
        let out = agent
            .shape_tool_result_content(
                &tc,
                "todo_write",
                &args,
                true,
                None,
                "任务列表已更新".to_string(),
            )
            .await;
        assert!(out.contains("[当前任务进度 1/2]"), "{out}");
        assert!(
            out.contains("[x] 定位源码") && out.contains("[~] 改文案"),
            "{out}"
        );

        let again = agent
            .shape_tool_result_content(
                &tc,
                "todo_write",
                &args,
                true,
                None,
                "任务列表已更新".to_string(),
            )
            .await;
        assert!(again.contains("未产生任何变更"), "{again}");
    }

    /// 歧义诊断的行号必须能被解析出来，供「只回读候选行附近」使用。
    ///
    /// 两种形态都来自 write_edit.rs：`（行: a, b）不唯一` 与
    /// `…无法确定目标。匹配所在行: a, b`。解析失败会退回纯文字提示（不整文件重读），
    /// 但那样模型仍需自己找上下文，所以这里锁死解析结果。
    #[test]
    fn ambiguity_candidate_lines_parses_both_diagnostics() {
        let ambiguous = "old_str 匹配 2 处（行: 2925, 2961）不唯一。请用更长的上下文、\
                         传 start_line=<行号> 消歧，或 replace_all=true 全部替换。";
        assert_eq!(ambiguity_candidate_lines(ambiguous), vec![2925, 2961]);

        let tied = "old_str 全文件匹配 5 处，start_line=10 附近（±5 行）找到 3 处，\
                    其中 2 处与 start_line 距离相同（4 行），无法确定目标。\
                    请用更长的上下文或 replace_all=true。匹配所在行: 6, 14, 30";
        assert_eq!(ambiguity_candidate_lines(tied), vec![6, 14, 30]);

        assert!(
            ambiguity_candidate_lines("old_str 未找到，最接近位置见下").is_empty(),
            "无候选行号时必须返回空，让调用方退回文字提示"
        );
    }

    /// 歧义失败**不得**整文件回读：只给候选行附近的窗口（读不到时给纯文字提示）。
    ///
    /// 2026-12-21 会话实证：一次 `old_str 匹配 2 处` 触发 2000 行回读，候选行
    /// 被无关内容埋掉，模型随后还要再 search 一次才拿到可消歧的上下文。
    #[tokio::test]
    async fn edit_ambiguity_failure_does_not_reread_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tui.rs");
        std::fs::write(&file, "let a = 1;\nlet a = 1;\n").unwrap();

        let mut agent = create_default_test_agent();
        let args = serde_json::json!({
            "file_path": file.to_string_lossy(),
            "old_str": "let a = 1;",
            "new_str": "let a = 2;"
        });
        let err = "old_str 匹配 2 处（行: 1, 2）不唯一。请用更长的上下文、\
                   传 start_line=<行号> 消歧，或 replace_all=true 全部替换。";

        let out = agent
            .build_tool_failure_content("edit_file", &args, err)
            .await;
        assert!(
            !out.contains("已自动读取最新文件内容"),
            "歧义诊断已带候选行号，不得整文件回读: {out}"
        );
        assert!(
            out.contains("start_line"),
            "必须把模型引向 start_line 消歧: {out}"
        );
        assert!(out.contains("1, 2"), "诊断原文必须保留候选行号: {out}");
    }

    /// 回归（v1.0.700）：候选行回读窗口必须以候选行为中心（line-2..line+2）。
    /// read_file 的 offset 是 0-based、候选行号是 1-based，旧实现
    /// `line.saturating_sub(2).max(1)` 使窗口整体后移一行（读 line-1..line+3），
    /// line=1/2 时 max(1) 还会跳过第 1 行——消歧最需要的上文恰好缺失。
    #[tokio::test]
    async fn edit_ambiguity_window_is_centered_on_candidate_line() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("amb.rs");
        let mut body = String::new();
        for n in 1..=10 {
            body.push_str(&format!("line-{n}\n"));
        }
        std::fs::write(&file, &body).unwrap();

        let mut agent = agent_with_workdir(dir.path());
        let args = serde_json::json!({
            "file_path": "amb.rs",
            "old_str": "line-5",
            "new_str": "line-x"
        });
        let err = "old_str 匹配 2 处（行: 5, 9）不唯一。请用更长的上下文、\
                   传 start_line=<行号> 消歧，或 replace_all=true 全部替换。";

        let out = agent
            .build_tool_failure_content("edit_file", &args, err)
            .await;

        let window = out
            .split("--- 候选行 5 附近 ---")
            .nth(1)
            .and_then(|rest| rest.split("--- 候选行").next())
            .expect("应包含候选行 5 的回读窗口");
        for n in 3..=7 {
            assert!(
                window.contains(&format!("line-{n}")),
                "候选行 5 的窗口应覆盖第 3..7 行，缺 line-{n}: {window}"
            );
        }
        assert!(
            !window.contains("line-8"),
            "窗口不得后移成 line-1..line+3（旧 off-by-one 会读到第 8 行）: {window}"
        );
        assert!(
            !window.contains("line-2"),
            "5 行窗口只应覆盖候选行 ±2 行，不含更远的上文: {window}"
        );
    }

    /// 候选行在文件开头（line=1）时，窗口必须从第 1 行开始，
    /// 旧实现 `.max(1)` 把 0-based offset 钳到 1，恰好跳过第 1 行。
    #[tokio::test]
    async fn edit_ambiguity_window_at_file_head_keeps_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("head.rs");
        std::fs::write(&file, "first-line\nsecond-line\nthird-line\n").unwrap();

        let mut agent = agent_with_workdir(dir.path());
        let args = serde_json::json!({
            "file_path": "head.rs",
            "old_str": "line",
            "new_str": "x"
        });
        let err = "old_str 匹配 3 处（行: 1, 2, 3）不唯一。请用更长的上下文、\
                   传 start_line=<行号> 消歧，或 replace_all=true 全部替换。";

        let out = agent
            .build_tool_failure_content("edit_file", &args, err)
            .await;

        let window = out
            .split("--- 候选行 1 附近 ---")
            .nth(1)
            .and_then(|rest| rest.split("--- 候选行").next())
            .expect("应包含候选行 1 的回读窗口");
        assert!(
            window.contains("first-line"),
            "line=1 的窗口必须包含第 1 行: {window}"
        );
    }
}
