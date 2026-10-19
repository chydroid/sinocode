use super::*;

impl AgentLoop {

        /// 工具调用完成后的统一后处理（串行与并发共用）——`step_execute` 的 Phase 3。
    ///
    /// v1.0.422：此前串行分支与并发分支各手工同步一份「工具执行完成后要做的事」，
    /// 同一类问题（E2 连续失败计数）历史上被并行侧漏修 **3 次**、E2 limit 检查 2 次、
    /// E3 token 审计 2 次、file_activity / 软中断各 1 次——补一处漏另一处的循环没有尽头。
    /// 本方法是唯一实现：新增检查只需改这一处，两个分支退化为只负责「怎么调度」。
    ///
    /// 语义已对齐的细节（此前两侧不一致）：
    /// - **上下文封顶与截断恢复提示**此前只存在于串行侧；并发侧把未封顶的结果直接写入
    ///   历史，而并发组恰恰是 `read_file` / `grep` / `web_fetch` 这类大输出工具的归宿。
    ///   现统一在此处封顶（与 `process_tool_calls` 的 Phase 3 口径一致）。
    /// - **连续失败上限**的措辞统一采用串行侧 / `process_tool_calls` 的既有文案
    ///   （仓库内 4 处用它、2 处用另一套），且不再向事件流额外发 `Error`——同一条件
    ///   此前两侧给前端两种不同呈现。
    ///
    /// 关于守卫栏：本方法内所有「仅写工具/后台命令可达」的分支，判定条件都取自
    /// **工具身份或工具自身产物**（`is_anchor_reread_tool` / `is_file_edit_tool` /
    /// `MUTATING_TOOL_NAMES` / `background_id.is_some()`），**不含「串行 / 并行」分支**
    /// ——这是 Phase B 的核心要求，因此它们对并发组成员恒为假。这些代码是串行侧既有
    /// 实现的整体平移，实现份数由 1 变 1，可达性未变，并发侧并未被新塞入任何分支。
    /// 该不变量由 `test_write_tools_are_never_parallelizable` 固化为可执行断言。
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
        // 含 offset/limit、old_str/new_str 等区分参数，避免翻页读/连续编辑误判）
        let signature = sinocode_tools::executor::normalize_tool_identity(
            tool_name,
            args,
            &self.executor.context().working_dir,
        );
        self.state.recent_tool_signatures.push_back(signature);
        if self.state.recent_tool_signatures.len() > RECENT_TOOL_SIGNATURE_WINDOW {
            self.state.recent_tool_signatures.pop_front();
        }

        match result {
            Ok(mut exec_result) => {
                // 若工具返回后台 ID（空闲超时自动转后台），挂接后台看护轮询。
                // 判定依据是工具自身产物 background_id，与调度方式无关：全仓唯一写入点
                // 是 executor 对 run_command 的 ConvertedToBackground 分支，而
                // run_command 恒为 parallelizable(false)，故并发组不会命中本分支。
                self.maybe_spawn_background_watch(tc, &mut exec_result);

                // ── 异步工具「占位阶段」────────────────────────────────────
                // 工具已把后台任务挂上（调用方用 register_async_tool 登记），
                // 这里只落地占位 tool_result，主循环立刻继续；真实结果由
                // `apply_async_completion` 在完成时就地回填到同一条消息。
                //
                // 刻意不发 ToolCallFinished：前端工具卡片保持「运行中」，
                // 完成时再发（带真实耗时与正文）。也不计成败 —— 此刻尚无成败。
                if let Some(pending) = exec_result.async_pending.clone() {
                    let placeholder = exec_result.content.clone().unwrap_or_default();
                    let text = if placeholder.is_empty() {
                        format!(
                            "已转入后台执行（{}），结果会在完成后自动回填到本条结果中。",
                            pending.label
                        )
                    } else {
                        placeholder
                    };
                    self.messages.push(ChatMessage::tool_result(&tc.id, &text));
                    self.log_entry(LogEntry::ToolResult {
                        tool_call_id: tc.id.clone(),
                        tool_name: tool_name.to_string(),
                        content: text.clone(),
                        success: true,
                        timestamp: chrono::Utc::now().to_rfc3339(),
                    });
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolExecuted {
                            tool_name: tool_name.to_string(),
                            result: text,
                            is_error: false,
                            async_pending: true,
                        })
                        .await;
                    return FinalizeOutcome::Continue;
                }

                // todo_write 是任务列表的权威来源：成功后同步任务进度条，
                // 确保模型调用 todo_write 后进度实时更新（不依赖后续 [task-step] 标记）
                if tool_name == "todo_write" && exec_result.success {
                    self.sync_task_steps_from_todo_write(args).await;
                }
                if exec_result.success {
                    self.state.circuit_breaker.record_success();
                    // E2: 工具成功，归零连续失败计数
                    self.state.consecutive_tool_failures = 0;
                    // 成功说明目标可达、方法有效，复位防幻觉失速计数
                    self.state.consecutive_failed_key = None;
                    self.state.consecutive_failed_count = 0;
                    // v1.0.389：记录本轮确实产生了写操作（auto_review 门槛）
                    if MUTATING_TOOL_NAMES.contains(&tool_name) {
                        self.task_mutation_observed = true;
                    }
                    // I4：记录本轮已成功执行的只读调用（供后续同参数调用复用）
                    if self.is_readonly_tool(tool_name) {
                        let dup_key = format!("{}::{}", tool_name, args);
                        self.turn_executed_calls.insert(dup_key, tc.id.clone());
                    }
                } else {
                    // RecoverableError：可恢复错误不记录断路器失败
                    // （对标 MiMo-Code：参数错误/文件不存在等可由模型自我纠正）
                    let error_msg = exec_result.error.as_deref().unwrap_or("未知错误");
                    let error_class = ToolErrorClass::from_error_message(error_msg);
                    if !error_class.is_recoverable() {
                        self.state.circuit_breaker.record_failure();
                        // E2: 工具执行失败，仅不可恢复错误才递增连续失败计数
                        // （可恢复错误由模型自我纠正，不计入，避免同批次误触发硬停止）
                        self.state.consecutive_tool_failures += 1;
                    }
                    // 防幻觉失速检测：即便可恢复错误，也统计"同一归一化目标"连续失败，
                    // 达到阈值即注入换策略强提示，避免模型（尤其小模型）反复臆造路径空转烧 token。
                    self.record_consecutive_failed_target(tool_name, args);
                }

                // 发送工具调用完成事件
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallFinished {
                        call_id: tc.id.clone(),
                        tool_name: tool_name.to_string(),
                        success: exec_result.success,
                        duration_ms: exec_result.duration_ms,
                        error_message: if exec_result.success {
                            None
                        } else {
                            exec_result.error.clone()
                        },
                        recoverable: if exec_result.success {
                            false
                        } else {
                            ToolErrorClass::from_error_message(
                                exec_result.error.as_deref().unwrap_or("未知错误"),
                            )
                            .is_recoverable()
                        },
                    })
                    .await;

                // G7: 发布工具完成事件到 Event Bus（借鉴 jcode bus）
                // R9-BUG-003: 仅在 session_id 存在时发布。只在 Ok 分支发布——
                // 工具抛异常 ≠ 工具完成，故 Err 分支不发布 completed。
                if let Some(sid) = self.session_id.as_deref() {
                    crate::event_bus::publish_tool_completed(
                        sid,
                        &tc.id,
                        tool_name,
                        exec_result.success,
                        exec_result.duration_ms,
                    );
                }

                // 记录失败方案（仅不可恢复错误才记录，避免策略误导）
                if !exec_result.success {
                    let error_msg = exec_result.error.as_deref().unwrap_or("未知错误");
                    let error_class = ToolErrorClass::from_error_message(error_msg);
                    if !error_class.is_recoverable() && error_class.needs_strategy_change() {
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

                // 将工具结果整形为模型可见文本
                let result_content = if exec_result.success {
                    exec_result.content.clone().unwrap_or_default()
                } else {
                    let error_msg = exec_result
                        .error
                        .as_deref()
                        .unwrap_or("未知错误")
                        .to_string();

                    // 失败时自动重试：读取最新文件内容，帮助模型基于最新内容重新编辑。
                    // R47-根因修复：从仅 edit_file 扩展至所有"锚点定位型"编辑工具
                    // （edit_file / multi_edit / multi_file_edit / syntax_aware_edit /
                    // apply_patch / patch / hash_edit / hashline_edit / insert_at_line /
                    // replace_lines）。这些工具的失败根因几乎等价——待替换的
                    // old_content/anchor 与磁盘当前内容不一致（上次编辑已生效、读取
                    // 内容过时或模型凭记忆编造上下文），此时换 new_string 无济于事，
                    // 必须给模型最新文件内容才能真正收敛；否则失败会退化为
                    // "建议: 未知错误"，模型只能盲目重试。
                    // 判定依据是工具名，与调度方式无关：锚点定位型编辑工具在注册表中
                    // 全部 parallelizable(false)，故并发组不会命中本分支。
                    if Self::is_anchor_reread_tool(tool_name) {
                        // 复用 extract_affected_files 提取受影响的第一个文件
                        let file_path =
                            Self::extract_affected_files(tool_name, args, &self.project_root)
                                .into_iter()
                                .next()
                                .unwrap_or_default();

                        if file_path.is_empty() {
                            // 未能确定目标文件时退化为分类提示，避免空 path 触发 read_file 报错
                            let error_class = ToolErrorClass::from_error_message(&error_msg);
                            format!(
                                "工具 {} 执行失败: {}\n建议: {}",
                                tool_name,
                                error_msg,
                                error_class.recovery_hint()
                            )
                        } else {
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
                                        "编辑失败: {}\n提示: 请先使用 read_file 读取文件最新内容，然后重新编辑。",
                                        error_msg
                                    )
                                }
                            }
                        }
                    } else {
                        // 使用精细化错误分类生成恢复提示
                        let error_class = ToolErrorClass::from_error_message(&error_msg);
                        format!(
                            "工具 {} 执行失败: {}\n建议: {}",
                            tool_name,
                            error_msg,
                            error_class.recovery_hint()
                        )
                    }
                };

                // B2：同轮重复工具结果指纹去重（对齐 Reasonix `dedupeProviderVisibleResult`）。
                // 同一推理轮内已出现字节一致的成功输出时，后续结果替换为一行去重标记
                // （完整内容按首次 tool_call_id 保留在全局 store，供 read_tool_result 恢复）。
                let mut result_content = result_content;

                // v1.0.463 跨迭代「轮询去重」：`read_tool_result` 反复读取同一个
                // 内容未变的结果时，抑制重复内容并给出「停止轮询」的提示。
                // 与 B2（同轮指纹去重、每轮清空）不同，本表**跨推理轮保留** ——
                // 2026-10-15 会话实证：父代理在 5 个连续迭代里用相同参数轮询同一
                // 批次的占位结果，每次都把同一段「已完成 k/N」文本重新灌进上下文
                // （另有同一页被读了 2 遍）。内容一旦发生实质变化（任务完成 / 有新
                // 输出 / 翻到新页）指纹即不同，本逻辑自动重置计数、放行新内容。
                let mut poll_suppressed = false;
                if let (true, "read_tool_result", Some(pid)) = (
                    exec_result.success,
                    tool_name,
                    // v1.0.478：查询键归一化。executor 支持 `id` 别名（见
                    // execute_read_tool_result 的 v1.0.445 注释），模型可能用
                    // `id` 或 `tool_call_id` 轮询同一批次；此前只认 `tool_call_id`，
                    // 导致键永不命中 → 每次都放行 → 父代理连续多轮空转等待。
                    args.get("tool_call_id")
                        .or_else(|| args.get("id"))
                        .and_then(|v| v.as_str()),
                ) {
                    let fingerprint = Self::tool_result_fingerprint(
                        &Self::normalize_poll_volatile(&result_content),
                    );
                    // 先克隆出上一轮状态，避免在 match 中同时持有不可变 / 可变借用
                    let prev = self.poll_repeat_state.get(pid).cloned();
                    let repeat = match prev {
                        Some((prev_fp, n)) if prev_fp == fingerprint => Some(n + 1),
                        _ => None,
                    };
                    let count = repeat.unwrap_or(1);
                    self.poll_repeat_state
                        .insert(pid.to_string(), (fingerprint, count));
                    if repeat.is_some() {
                        // v1.0.478：第 2 次起把文案升级为硬指令。实测父代理会连续
                        // 33 次轮询同一批次的占位结果（每次内容逐字一致），仅靠
                        // 「请不要继续轮询」的软提示收效甚微；这里明确要求立即结束
                        // 本轮回复，让 run 的 Responding 分支去阻塞等待后台批次。
                        result_content = if count >= 2 {
                            format!(
                                "[重复轮询已抑制: 该结果（同一 tool_call_id={}）已在第 1 次读取时\
                                 完整返回，本内容与上次逐字一致（第 {} 次读取）。后台批次仍在运行，\
                                 继续轮询只会浪费轮次且拿不到新信息。**请立即结束本轮回复，不要再\
                                 调用任何工具**；等待后台任务自行完成后，系统会带着结果重新进入\
                                 推理。]",
                                pid, count
                            )
                        } else {
                            format!(
                                "[重复轮询已抑制: 返回内容与上一次读取完全一致（同一 tool_call_id \
                                 已被读取第 {} 次）。不要在本轮或后续迭代里继续轮询它；请转去处理\
                                 其它可独立推进的工作，待其内容发生实质变化（任务完成 / 有新输出）\
                                 后再读取]",
                                count
                            )
                        };
                        poll_suppressed = true;
                    }
                }

                // B2：同轮重复工具结果指纹去重（对齐 Reasonix `dedupeProviderVisibleResult`）。
                // 同一推理轮内已出现字节一致的成功输出时，后续结果替换为一行去重标记
                // （完整内容按首次 tool_call_id 保留在全局 store，供 read_tool_result 恢复）。
                if !poll_suppressed && exec_result.success && !result_content.is_empty() {
                    let fingerprint = Self::tool_result_fingerprint(&result_content);
                    if let Some(existing_id) =
                        self.turn_result_fingerprints.get(&fingerprint).cloned()
                    {
                        result_content = format!(
                            "[重复工具结果已省略: 与本轮 tool_call_id={} 的输出完全一致。\
                             如需完整内容，可用 read_tool_result 工具按该 ID 分页读取]",
                            existing_id
                        );
                    } else {
                        self.turn_result_fingerprints
                            .insert(fingerprint, tc.id.clone());
                        self.store_tool_result(&tc.id, &result_content);
                    }
                }

                // 编辑后钩子：自动 lint / 自动 test
                // 借鉴 Aider：文件修改后自动检查代码质量，形成"编辑→检查→修复"闭环。
                // 判定依据是工具名（is_file_edit_tool），与调度方式无关：文件编辑类工具
                // 在注册表中全部 parallelizable(false)，故并发组不会命中本分支。
                let result_content = if exec_result.success && self.is_file_edit_tool(tool_name) {
                    self.run_post_edit_hooks(&result_content, args).await
                } else {
                    result_content
                };

                // B1：记录截断前的完整内容，用于判定是否发生截断并附加恢复提示
                let result_content_before_cap = result_content.clone();

                // guard_context_overflow：执行期对单条工具输出做预算控制
                // （借鉴 jcode `guard_context_overflow`，防止单条 grep/cat 撑爆历史）
                let result_content = crate::context::guard_context_overflow(
                    tool_name,
                    &result_content,
                    self.context.token_usage(),
                    self.context.budget().total_capacity,
                );
                // cap_tool_output_for_history：512KB 硬上限兜底
                // （借鉴 jcode `cap_tool_output_for_history`，保护 prompt cache）
                let result_content =
                    crate::context::cap_tool_output_for_history(tool_name, &result_content);

                // B1：截断恢复提示（对齐 Reasonix `session_tool_result`）
                // 模型可见内容若被截断/压缩（与本地完整内容不一致），附加一行提示，
                // 模型可用 read_tool_result 按 tool_call_id 分页恢复完整内容。
                let result_content = if result_content != result_content_before_cap
                    && !result_content.starts_with("[重复工具结果已省略")
                {
                    format!(
                        "{}\n\n[完整结果已暂存于本地，可用 read_tool_result 工具读取 \
                         tool_call_id={} 的完整内容（分页）]",
                        result_content, tc.id
                    )
                } else {
                    result_content
                };

                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &result_content));

                // 追加工具结果日志
                self.log_entry(LogEntry::ToolResult {
                    tool_call_id: tc.id.clone(),
                    tool_name: tool_name.to_string(),
                    content: result_content.clone(),
                    success: exec_result.success,
                    timestamp: chrono::Utc::now().to_rfc3339(),
                });

                // E3: 工具 Token 成本审计
                self.record_tool_token_usage(tool_name, &tc.function.arguments, &result_content);

                // PostToolUse hook
                self.run_post_tool_use(tool_name, args, &result_content)
                    .await;

                // G9: File Activity 追踪（借鉴 jcode file_touch_service）
                // 记录工具对文件的读写活动，用于会话级文件访问历史和热度统计
                self.record_file_activity(tool_name, args, exec_result.success, &result_content);

                // G14: 软中断注入（借鉴 jcode soft_interrupt）
                // 在工具执行后的安全点，检查是否有用户补充信息待注入。
                // 统一走 inject_soft_interrupts：用户来源以 user 消息注入，
                // 让模型在下一轮推理时作为新指令看到。
                if let Some(sid) = self.session_id.clone() {
                    if let Err(e) = self.handle_manual_compact().await {
                        warn!("ManualCompact 处理失败: {}", e);
                    }
                    let interrupts = crate::soft_interrupt::take_post_tool_soft_interrupt(&sid);
                    self.inject_soft_interrupts(interrupts);
                }

                // E2: Mistake Limits 检查（Ok 分支，仅失败时触发）
                if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                    warn!(
                        "连续工具失败达到上限 {}，终止当前迭代",
                        MAX_CONSECUTIVE_TOOL_FAILURES
                    );
                    self.messages.push(ChatMessage::system(format!(
                        "⚠️ 连续 {} 次工具调用失败，已自动停止。\
                        请检查工具参数、权限设置或环境配置后重试。",
                        self.state.consecutive_tool_failures
                    )));
                    return FinalizeOutcome::LimitReached;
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

                // RecoverableError：判断是否为可恢复错误
                let err_msg = format!("{}", e);
                let error_class = ToolErrorClass::from_error_message(&err_msg);
                let recoverable = error_class.is_recoverable();

                // 可恢复错误不记录断路器失败（模型可自我纠正）
                if !recoverable {
                    self.state.circuit_breaker.record_failure();
                }

                if recoverable {
                    debug!("工具 '{}' 可恢复错误（静默反馈）: {}", tool_name, err_msg);
                } else {
                    warn!("工具 '{}' 执行失败: {}", tool_name, err_msg);
                }

                // 仅不可恢复错误才记录 failed_approaches（避免策略误导）
                if !recoverable && error_class.needs_strategy_change() {
                    self.state.failed_approaches.push(format!(
                        "{}: {}",
                        tool_name,
                        error_class.recovery_hint()
                    ));
                    if self.state.failed_approaches.len() > 5 {
                        self.state.failed_approaches.remove(0);
                    }
                }

                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallFinished {
                        call_id: tc.id.clone(),
                        tool_name: tool_name.to_string(),
                        success: false,
                        duration_ms: 0,
                        error_message: Some(err_msg.chars().take(200).collect::<String>()),
                        recoverable,
                    })
                    .await;

                // 将错误结果也作为 tool 消息添加，让模型知道执行失败
                let error_feedback = format!(
                    "工具 '{}' 执行失败: {}\n建议: {}",
                    tool_name,
                    err_msg,
                    error_class.recovery_hint()
                );
                self.messages
                    .push(ChatMessage::tool_result(&tc.id, error_feedback.clone()));

                // PostToolUseFailure hook（工具失败时触发，独立于 PostToolUse）
                self.run_post_tool_use_failure(tool_name, args, &error_feedback)
                    .await;

                // E3: 工具 Token 成本审计（错误结果也计入）
                self.record_tool_token_usage(tool_name, &tc.function.arguments, &error_feedback);

                // 追加工具结果日志（失败）
                self.log_entry(LogEntry::ToolResult {
                    tool_call_id: tc.id.clone(),
                    tool_name: tool_name.to_string(),
                    content: error_feedback,
                    success: false,
                    timestamp: chrono::Utc::now().to_rfc3339(),
                });

                // E2: 工具执行错误（异常），仅不可恢复错误才递增连续失败计数 +
                //     Mistake Limits 检查（可恢复错误由模型自我纠正，不计入）
                if !recoverable {
                    self.state.consecutive_tool_failures += 1;
                }
                if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                    warn!(
                        "连续工具失败达到上限 {}，终止当前迭代",
                        MAX_CONSECUTIVE_TOOL_FAILURES
                    );
                    self.messages.push(ChatMessage::system(format!(
                        "⚠️ 连续 {} 次工具调用失败，已自动停止。\
                        请检查工具参数、权限设置或环境配置后重试。",
                        self.state.consecutive_tool_failures
                    )));
                    return FinalizeOutcome::LimitReached;
                }
                FinalizeOutcome::Continue
            }
        }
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
