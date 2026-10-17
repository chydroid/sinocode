// =============================================================================
// SinoCode Core - Agent Loop: 异步工具
// =============================================================================

use super::*;

impl AgentLoop {

    // =========================================================================
    // 异步工具（后台任务）：占位 + 回填
    //
    // 协议约束：一条 tool_call 只能有一条对应 tool 消息。所以「边跑边给模型发多条
    // 结果」做不到，但**那条消息的内容可以随时改写**。流程：
    //   1) 工具返回带 `async_pending` 的占位结果 → 主循环立刻继续（模型去做别的事）
    //   2) 后台任务完成 → 把同一条 tool_result 的内容就地替换成真实结果
    //   3) 攒一行提醒注入下一轮 prompt，避免模型注意不到结果已到达
    // 详见 `crate::async_tool` 与 `docs/plan-async-tool-result.md`。
    // =========================================================================

    /// 登记一个异步工具任务（后台任务已在调用方构造为 Future）。
    pub(super) fn register_async_tool<F>(&mut self, meta: crate::async_tool::AsyncTaskMeta, fut: F)
    where
        F: std::future::Future<Output = crate::async_tool::AsyncToolOutcome> + Send + 'static,
    {
        info!(
            "异步工具登记: call_id={}, tool={}, label={}, max_wait={}s",
            meta.call_id, meta.tool_name, meta.label, meta.max_wait_secs
        );
        self.async_tools.spawn(meta, fut);
    }

    /// 非阻塞收取已完成的异步任务（主循环每次迭代调用）。
    ///
    /// 返回是否有结果被回填 —— 调用方可据此刷新「产出感知」活动时间戳，
    /// 避免后台任务在跑时被误判为卡死。
    pub(super) async fn poll_async_tools(&mut self) -> bool {
        // ── 先吸收后台任务的内部进度（谁先完成谁先反馈）──────────────────
        // 并行子代理批次里某个子代理一完成，就把「已完成 k/N + 结论首行」
        // 就地写进该次调用的 tool_result —— 模型下一次推理即可见，
        // 不必等整批结束。整批结果到达时会被最终文案覆盖。
        let mut progressed = false;
        if let Some(rx) = self.async_progress_rx.as_mut() {
            while let Ok(msg) = rx.try_recv() {
                if self.async_tools.push_progress(&msg.call_id, msg.item) {
                    progressed = true;
                }
            }
        }
        if progressed {
            for (call_id, text) in self.async_tools.progress_previews() {
                for msg in self.messages.iter_mut() {
                    if msg.role == "tool" && msg.tool_call_id.as_deref() == Some(call_id.as_str()) {
                        msg.content = sinocode_models::types::MessageContent::Text(text.clone());
                    }
                }
            }
        }

        let done = self.async_tools.poll();
        if done.is_empty() {
            // 进度本身也是有效产出（后台任务确实在推进），同样要刷新活动基准，
            // 否则长时间分批返回的子代理会被「产出感知超时」误判为卡死。
            return progressed;
        }
        let count = done.len();
        for c in done {
            let is_subagent_batch = c.tool_name == "run_subagents_parallel";
            self.apply_async_completion(&c).await;
            // 子代理批次的 SubagentStop 生命周期 hook：派发时只发了 Start，
            // 批完成（在后台任务里）才有机会发 Stop —— 那里拿不到 &self，故在此补发。
            if is_subagent_batch {
                self.notify_lifecycle_hook(
                    HookEvent::SubagentStop,
                    Some("run_subagents_parallel"),
                )
                .await;
            }
        }
        info!("异步工具: {} 个后台任务已完成并回填 tool_result", count);
        true
    }

    /// 收尾等待：等至少一个后台任务完成，或最近 deadline 到期。
    ///
    /// 只在 `Responding` 收尾时使用 —— 此时模型已无话可说，等一等后台结果
    /// 才不会让子代理/后台命令的产出被静默丢弃。`hard_cap` 由调用方给出总上限。
    ///
    /// 返回值语义（v1.0.447 收紧）：**只有回收到阻塞型任务才返回 true**。
    /// 全部结果照样会被回填进历史，但为一个「dev server 已启动」这种非阻塞
    /// 结果再跑一整轮推理不划算 —— 调用方据此决定是否重入主循环。
    pub(super) async fn wait_async_tools_at_settlement(&mut self, hard_cap: std::time::Duration) -> bool {
        if self.async_tools.is_empty() {
            return false;
        }
        let done = self.async_tools.wait_settle(hard_cap).await;
        if done.is_empty() {
            return false;
        }
        let count = done.len();
        let mut any_blocking = false;
        for c in &done {
            if c.blocking {
                any_blocking = true;
            }
            self.apply_async_completion(c).await;
        }
        info!(
            "异步工具: 收尾等待回收 {} 个后台任务结果（阻塞型: {}）",
            count, any_blocking
        );
        any_blocking
    }

    /// 收尾/取消前把**所有**在飞异步任务收口。
    ///
    /// 必须覆盖 non-blocking 任务：后台长期命令（`blocking=false`）在
    /// Responding 分支里不会被等待，若只在 `has_blocking_async_tools()` 为真时
    /// 清理，它们的占位 tool_result 会带着一句「结果会在完成后自动回填」被留在
    /// 历史里，而回填永远不会发生。
    pub(super) async fn settle_all_async_tools(&mut self, reason: &str) {
        if !self.has_pending_async_tools() {
            return;
        }
        self.abandon_async_tools(reason).await;
    }

    /// 把一次异步任务完成落地：改写 tool_result + 发事件 + token 回流 + 攒提醒。
    ///
    /// v1.0.447：事件改用 `send().await` 而非 `try_send`。`event_tx` 是有界
    /// 通道，队列满时 `try_send` 会静默丢弃 `ToolCallFinished` —— 而占位阶段
    /// 刻意没发过它，丢掉就意味着前端那张工具卡片**永久转圈**。宁可在此让出
    /// 一个 await 点，也不能让收尾事件消失。
    pub(super) async fn apply_async_completion(&mut self, c: &crate::async_tool::AsyncToolCompletion) {
        use crate::async_tool::AsyncToolOutcome;

        let text = c.outcome.model_text();
        let duration_ms = c.outcome.elapsed_ms;

        // 1) 就地改写该 tool_call 对应的 tool_result 内容（占位 → 真实结果）
        let mut replaced = false;
        for msg in self.messages.iter_mut() {
            if msg.role == "tool" && msg.tool_call_id.as_deref() == Some(c.call_id.as_str()) {
                msg.content = sinocode_models::types::MessageContent::Text(text.clone());
                replaced = true;
            }
        }
        if !replaced {
            // 兜底：历史里找不到（如被上下文压缩裁掉）时，以用户消息补一条，
            // 保证结果不会凭空消失。
            warn!(
                "异步工具完成但未找到对应 tool_result（call_id={}），以用户消息补发",
                c.call_id
            );
            self.messages.push(ChatMessage::user(format!(
                "[后台任务完成] {}（{}）\n{}",
                c.label, c.tool_name, text
            )));
        }

        // 2) 完整内容入库，供 read_tool_result 分页取回（与 B1 截断提示配套）
        sinocode_tools::tool_result_store::store_result(&c.call_id, &text);
        // v1.0.462：子代理批次同步收口批次进度登记 —— 此后 read_tool_result
        // 用批次 UUID 查到的是聚合结果而非 k/N 进度。abandon 路径同样经此函数，
        // 失败/放弃的批次会以失败态收口（模型能据查询结果判断要不要重派）。
        if c.tool_name == "run_subagents_parallel" {
            sinocode_tools::tool_result_store::complete_batch(
                &c.call_id,
                c.outcome.success,
                &text,
            );
        }

        // 3) token 回流（并行子代理批次把自己的消耗计入父会话统计）
        self.state.total_input_tokens += c.outcome.input_tokens;
        self.state.total_output_tokens += c.outcome.output_tokens;

        // 4) 事件：卡片收尾（此前只发了 Started，前端一直在转圈）+ 结果正文
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolCallFinished {
                call_id: c.call_id.clone(),
                tool_name: c.tool_name.clone(),
                success: c.outcome.success,
                duration_ms,
                error_message: c.outcome.error.clone(),
                recoverable: !c.outcome.success,
            })
            .await;
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolExecuted {
                tool_name: c.tool_name.clone(),
                result: text.clone(),
                is_error: !c.outcome.success,
                async_pending: false,
            })
            .await;

        // 5) 日志 + 攒一行提醒（下一次 step_build_prompt 注入）
        self.log_entry(LogEntry::ToolResult {
            tool_call_id: c.call_id.clone(),
            tool_name: c.tool_name.clone(),
            content: text.clone(),
            success: c.outcome.success,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });
        let head = text.trim().lines().next().unwrap_or("").trim();
        let preview = if head.chars().count() > 120 {
            let h: String = head.chars().take(120).collect();
            format!("{}…", h)
        } else {
            head.to_string()
        };
        // 提醒文案必须区分成败：把「等 600 秒没等到、已放弃」写成「已完成」
        // 会让模型误以为拿到了结论，是比不给提醒更糟的误导。
        let headline = if c.outcome.success {
            "[后台任务完成]"
        } else if c.timed_out {
            "[后台任务未完成即放弃]"
        } else {
            "[后台任务失败]"
        };
        let tail = if c.outcome.success {
            "结果已回填到该次工具调用的结果中，请据此继续，\
             不要用相同的参数重复发起同一个后台任务。"
        } else if c.timed_out && c.tool_name == "run_subagents_parallel" {
            // v1.0.476：会话实证（2026-10-16 08:33）「缩小范围重派」被模型理解成
            // 整批重派，第二批同样超时、结果全部丢失。改为指明已弃批次仍在后台、
            // 已完成子代理结论可取回，只允许对缺口单独重派。
            "该批次仍在后台运行，已完成子代理的结论可用 read_tool_result(批次id) 取回；\
             切勿用相同参数整批重复派发，确有缺口时只对未覆盖的子任务单独重派。"
        } else {
            "该结果同样已回填到该次工具调用的结果中；\
             若这项结论仍然必要，请换一种可行方式重新获取（例如缩小范围重派）。"
        };
        self.async_nudges.push(format!(
            "{} {}（{}）{}。{}",
            headline,
            c.label,
            c.tool_name,
            if preview.is_empty() {
                "".to_string()
            } else {
                format!("：{}", preview)
            },
            tail
        ));

        if let AsyncToolOutcome { success: false, .. } = c.outcome {
            // 后台任务失败也算一次失败，但不计入「连续工具失败」——
            // 该计数用于拦截模型反复重试同一操作，后台任务的成败由模型自行判断。
            debug!(
                "异步工具失败（不计入连续失败计数）: call_id={}, err={:?}",
                c.call_id, c.outcome.error
            );
        }
    }

    /// 取走待注入的后台任务完成提醒（由 `step_build_prompt` 调用）
    pub(super) fn take_async_nudges(&mut self) -> Vec<String> {
        std::mem::take(&mut self.async_nudges)
    }

    /// 是否还有在飞的异步任务
    pub(super) fn has_pending_async_tools(&self) -> bool {
        !self.async_tools.is_empty()
    }

    /// 是否有会阻塞「本轮收尾」的异步任务。
    ///
    /// 后台长期命令（登记为 blocking=false）不算：dev server 这类进程永不退出，
    /// 若等它，整轮任务就被卡死了。
    pub(super) fn has_blocking_async_tools(&self) -> bool {
        self.async_tools.has_blocking()
    }

    /// 放弃全部在飞异步任务（取消/错误收尾时调用），结果以可读说明回填。
    pub(super) async fn abandon_async_tools(&mut self, reason: &str) {
        if self.async_tools.is_empty() {
            return;
        }
        let done = self.async_tools.abandon_all(reason);
        for c in &done {
            self.apply_async_completion(c).await;
        }
        warn!(
            "已放弃 {} 个在飞异步工具任务：{}",
            done.len(),
            reason
        );
    }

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
    pub(super) async fn finalize_tool_call(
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
    pub(super) fn is_permission_denial(e: &ToolError) -> bool {
        matches!(
            e,
            ToolError::PermissionDenied(_) | ToolError::RequiresApproval(_)
        )
    }

    /// 步骤：执行工具调用
    ///
    /// 对标 Claude Code 的 StreamingToolExecutor，将工具调用按并发安全性分区执行：
    /// - 并发安全组（只读工具）：使用 execute_concurrent 并行执行
    /// - 串行组（写入/交互工具）：逐个执行，保留检查点逻辑
    ///
    /// 在执行文件修改类工具前，自动创建检查点。
    pub(super) async fn step_execute(&mut self) -> CoreResult<()> {
        trace!("步骤: 执行工具");

        // 取出待执行的工具调用（在 step_decide 中已保存到 last_inference_tool_calls，
        // 但 step_decide 会 take 走。我们需要在 step_infer 中保存到 messages 中，
        // 然后从最后一条 assistant 消息中提取）
        let tool_calls: Vec<ToolCall> = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.tool_calls.clone())
            .unwrap_or_default();

        // 过滤掉已有 tool_result 的工具调用（权限审批恢复时避免重复执行）
        //
        // 当 step_execute 因 PermissionDenied 暂停并进入 WaitingApproval 后，
        // 用户批准权限 → 状态回到 Executing → step_execute 再次被调用。
        // 此时最后一条 assistant 消息中仍包含所有原始 tool_calls，
        // 但已执行成功的工具已有对应 tool_result 消息，不应重复执行。
        let existing_tool_result_ids: HashSet<String> = self
            .messages
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        let tool_calls: Vec<ToolCall> = if existing_tool_result_ids.is_empty() {
            tool_calls
        } else {
            tool_calls
                .into_iter()
                .filter(|tc| !existing_tool_result_ids.contains(&tc.id))
                .collect()
        };

        if tool_calls.is_empty() {
            // 没有工具调用，直接完成
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        // 记录本发生了实际工具调用（任务型轮次标记，供收尾自动沉淀决策记忆使用）
        self.turn_had_tool_call = true;

        // 防御性过滤：移除空工具名/空 ID 的 tool_call 并补占位 tool_result
        //
        // 借鉴 MiMo-Code 的 InvalidTool 机制：当工具调用无效时，将错误信息
        // 作为 tool_result 反馈给模型，让模型在下一轮自我纠正。
        let valid_tool_calls: Vec<ToolCall> = tool_calls
            .iter()
            .filter(|tc| {
                if tc.function.name.is_empty() || tc.id.is_empty() {
                    warn!(
                        "step_execute 过滤空工具名/空ID的 tool_call: name='{}', id='{}'",
                        tc.function.name, tc.id
                    );
                    // 增强反馈消息：明确告诉模型发生了什么以及如何修复
                    let feedback = if tc.function.name.is_empty() {
                        "[工具调用错误] 工具名为空，无法执行。\
                         这可能是因为流式响应中断或工具调用格式不正确。\
                         请检查可用的工具列表，然后重新发起正确的工具调用。\
                         确保使用正确的工具名和参数格式。"
                    } else {
                        "[工具调用错误] 工具调用 ID 为空，无法执行。\
                         请重新发起工具调用。"
                    };
                    self.messages
                        .push(ChatMessage::tool_result(&tc.id, feedback));
                    false
                } else {
                    true
                }
            })
            .cloned()
            .collect();

        if valid_tool_calls.is_empty() {
            // 所有工具调用都无效，已完成处理
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        let tool_calls = valid_tool_calls;

        // 处理被拒绝的工具调用，添加拒绝反馈消息
        for tc in &tool_calls {
            if self.pending_rejected_ids.contains(&tc.id) {
                let is_policy_deny =
                    self.get_tool_permission_policy(&tc.function.name) == PermissionPolicy::Deny;
                let reject_feedback = if is_policy_deny {
                    format!("工具 '{}' 已被权限策略禁止。", tc.function.name)
                } else {
                    format!("工具 '{}' 的执行被用户拒绝。", tc.function.name)
                };
                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &reject_feedback));
                // v1.0.384：用户在权限对话框点"拒绝"时，该调用在沙箱 Ask 之前
                // 已发出 ToolCallStarted（审批期间不发 Finished），此处必须补发，
                // 否则前端工具卡片永久转圈。策略 Deny 在 step_decide 阶段拦截、
                // 从未发出 Started，不补发（前端对无匹配 Finished 也安全忽略）。
                if !is_policy_deny {
                    self.emit_tool_finished_failed(
                        &tc.id,
                        &tc.function.name,
                        reject_feedback,
                        true,
                    )
                    .await;
                }
            }
        }

        // 过滤掉被拒绝的工具调用
        let tool_calls: Vec<ToolCall> = tool_calls
            .into_iter()
            .filter(|tc| !self.pending_rejected_ids.contains(&tc.id))
            .collect();

        if tool_calls.is_empty() {
            // 所有工具调用都被拒绝，直接完成
            self.pending_rejected_ids.clear();
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        // ── ask_user 特殊处理：暂停执行，等待用户输入 ──
        // 模型调用 ask_user 时，Agent 不应直接执行工具并继续（否则会话直接结束），
        // 而应暂停在 WaitingApproval 状态，等待用户在 UI 上选择/输入回答，
        // 收到回答后作为 user 消息注入并继续循环。
        // 仅在有用户输入接收通道（GUI 模式）时生效；Headless/子代理无用户可交互，
        // run_single 已置空 user_input_rx，此处回退为普通工具执行。
        if self.user_input_rx.is_some() {
            if let Some(ask_tc) = tool_calls.iter().find(|tc| tc.function.name == "ask_user") {
                // 发送工具调用开始事件（前端据此渲染 ask_user 交互卡片，
                // 问题与选项由前端从 arguments JSON 中解析）
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallStarted {
                        call_id: ask_tc.id.clone(),
                        tool_name: "ask_user".to_string(),
                        arguments: ask_tc.function.arguments.clone(),
                    })
                    .await;

                // 为所有工具调用补 tool_result 占位，避免孤儿 tool_calls 导致 API 400
                for tc in &tool_calls {
                    if tc.id == ask_tc.id {
                        self.messages
                            .push(ChatMessage::tool_result(&tc.id, "[等待用户输入]"));
                    } else {
                        self.messages.push(ChatMessage::tool_result(
                            &tc.id,
                            "[已暂停，等待用户对 ask_user 的回答后继续]",
                        ));
                    }
                }

                // 记录待处理的 ask_user 调用，WaitingApproval 分支等待用户输入
                self.pending_user_input = Some(ask_tc.id.clone());
                self.transition_to(AgentState::WaitingApproval, None);
                return Ok(());
            }
        }

        // ── DAG 分区：基于工具间数据依赖关系构建 DAG 并分层 ──
        // 改进自 partitionToolCalls，基于数据依赖关系而非 parallelizable 标记。
        // 同一层内的工具无数据依赖，可并发执行；层间按拓扑顺序顺序执行。
        let tool_calls_vec: Vec<(String, serde_json::Value)> = tool_calls
            .iter()
            .map(|tc| {
                let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                    Ok(v) => v,
                    Err(e) => {
                        // 尝试修复截断的 JSON
                        if let Some(fixed_json) = try_fix_truncated_json(&tc.function.arguments) {
                            match serde_json::from_str(&fixed_json) {
                                Ok(v) => {
                                    tracing::info!(
                                        "工具参数 JSON 修复成功: {} (工具: {})",
                                        tc.function.arguments.chars().take(50).collect::<String>(),
                                        tc.function.name
                                    );
                                    v
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        "工具参数 JSON 修复失败: {} (工具: {})",
                                        e,
                                        tc.function.name
                                    );
                                    serde_json::json!({
                                        "__parse_error__": true,
                                        "__error_msg__": format!("参数 JSON 解析失败且无法修复: {}", e),
                                    })
                                }
                            }
                        } else {
                            tracing::warn!(
                                "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                e,
                                tc.function.name
                            );
                            serde_json::json!({
                                "__parse_error__": true,
                                "__error_msg__": format!("参数 JSON 解析失败且无法修复: {}", e),
                            })
                        }
                    }
                };
                (tc.function.name.clone(), args)
            })
            .collect();

        let layers = infer_dependencies(&tool_calls_vec);

        // 累计工具调用次数
        self.state.tool_call_count += tool_calls_vec.len() as u64;

        // 按层执行，层内并发，层间顺序执行
        // Bug 修复：原 break 仅退出内层 for 循环，外层 for layer 循环会继续执行后续层。
        // 若某层触发连续失败上限，后续层中的成功工具会把 consecutive_tool_failures 归零，
        // 绕过"自动停止"设计意图。此处在外层循环顶部加守护检查，确保一旦触发上限
        // 即终止所有剩余层的执行。
        // 新一轮 assistant 工具调用开始前，清空上一轮的重复结果指纹与
        // 只读调用记录（B2/I4 按轮生命周期管理）。
        // 注意：必须放在 layer 循环【之前】——若放在每层开头，跨层去重会失效
        // （同轮内第 2 层的相同只读调用因 map 已被清空而无法识别为重复）。
        // 对齐 Reasonix `tool_call_parse` 的 per-turn duplicate blocking：
        // 同一推理轮（同一 assistant tool_calls 消息）内的所有层共享去重状态。
        self.turn_result_fingerprints.clear();
        self.turn_executed_calls.clear();
        self.write_success_records.clear();

        for layer in &layers {
            // 连续失败上限守护：内层 break 后此处再次判断并退出外层循环
            if self.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                warn!(
                    "连续工具失败已达上限 {}，跳过剩余层的工具执行",
                    MAX_CONSECUTIVE_TOOL_FAILURES
                );
                break;
            }
            // 分离当前层的工具调用为并发组和串行组：
            // - 并发组：注册的可并行工具（非 task），可通过 execute_concurrent 并发执行
            // - 串行组：task 工具、未注册（MCP）工具、以及非并行工具（写入/git 等需串行）
            //
            // v1.0.417 列出、v1.0.422 复核仍然成立的 4 项「并发侧不可达」能力。
            //
            // v1.0.422 起，后处理已合并为共享的 `finalize_tool_call`，其中
            // 包含 (2)(3)(4) 三项；它们的判定条件全部取自**工具身份或工具自身
            // 产物**（`MUTATING_TOOL_NAMES` / `background_id.is_some()` /
            // `is_anchor_reread_tool`），**不含「串行 / 并行」分支**——这是 Phase B
            // 的核心要求，所以它们对并发组成员恒为假。**这不是把不可达代码硬塞进
            // 并发侧**：实现份数由 1 变 1（串行侧那份整体平移进共享方法），
            // 可达性未变，并发路径没有新增任何分支。(1) create_checkpoint 属
            // **执行前**逻辑，仍留在串行分支内。
            //
            // 依据（逐项核实于 sinocode-tools 注册表与 executor）：
            //
            // 1. create_checkpoint（D3 写操作前自动检查点）——**执行前**，留串行侧
            //    触发条件是 `Self::is_file_write_tool(&tool_name)`。该名单覆盖
            //    write_file / edit_file / delete_file / move_file / apply_patch /
            //    multi_edit / syntax_aware_edit 等，而注册表中真实存在的写工具
            //    （write_file、edit_file）标记均为 `parallelizable(false)`
            //    （registry.rs「写入，需串行」）；delete_file / move_file /
            //    create_file / apply_patch 等自 v1.0.405 起已从注册表移除
            //    （统一别名到 run_command / write_file / edit_file）。
            //    结论：并发组按构造成员上不可能含写工具，checkpoint 无触发可能。
            //    ⚠️ 若将来把写工具标记为 parallelizable=true，必须同时把 checkpoint
            //    补到并发路径，否则 /rewind 会在并发轮次下静默失去回滚点。
            //
            // 2. task_mutation_observed（auto_review 门槛）——在共享后处理内
            //    触发条件是 `MUTATING_TOOL_NAMES.contains(tool_name)`，名单为
            //    edit_file / write_file / delete_file / move_file —— 与 (1) 同一批
            //    写工具，同样全部 parallelizable=false 或已移除，并发侧不可达。
            //
            // 3. maybe_spawn_background_watch（后台进程看护）——在共享后处理内
            //    触发条件是 `exec_result.background_id.is_some()`。全仓唯一写
            //    background_id 的位置是 executor 对 **run_command** 的
            //    `ReadOutcome::ConvertedToBackground` 分支；而 run_command 标记为
            //    `parallelizable(false)`（「可能有副作用，需串行」），恒在串行组。
            //    结论：并发工具永不返回 background_id，看护逻辑不可达。
            //
            // 4. is_anchor_reread_tool（失败时自动回读锚点文件）——在共享后处理内
            //    触发条件是失败工具属于锚点定位型编辑工具（edit_file / multi_edit /
            //    apply_patch / hash_edit / insert_at_line / replace_lines 等），
            //    与 (1) 同一批写工具，不可达。
            //
            // 已核实可达并已补齐的是 publish_tool_started / publish_tool_completed
            // ——它们不依赖工具是否写文件，故并发组必然命中（现均在共享后处理内）。
            let mut concurrent_calls: Vec<&ToolCall> = Vec::new();
            let mut serial_calls: Vec<&ToolCall> = Vec::new();
            for &idx in layer {
                let tc = &tool_calls[idx];
                if tc.function.name == "task"
                    || !self
                        .executor
                        .registry()
                        .is_parallelizable(&tc.function.name)
                {
                    serial_calls.push(tc);
                } else {
                    concurrent_calls.push(tc);
                }
            }

            // ── 并发执行常规工具 ──
            if !concurrent_calls.is_empty() {
                debug!("并发执行 {} 个工具", concurrent_calls.len());

                // 根据断路器状态过滤真正允许执行的工具调用
                let mut allowed_concurrent: Vec<&ToolCall> = Vec::new();
                for tc in &concurrent_calls {
                    if self.state.circuit_breaker.allow_request() {
                        allowed_concurrent.push(tc);
                    } else {
                        self.reject_tool_call_circuit_open(tc).await;
                    }
                }

                if !allowed_concurrent.is_empty() {
                    // 发送工具调用开始事件
                    for tc in &allowed_concurrent {
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::ToolCallStarted {
                                call_id: tc.id.clone(),
                                tool_name: tc.function.name.clone(),
                                arguments: tc.function.arguments.clone(),
                            })
                            .await;
                    }

                    // 构建并发调用列表（同时应用 PreToolUse hook 过滤）
                    let mut filtered_concurrent: Vec<(&ToolCall, (String, serde_json::Value))> =
                        Vec::new();
                    // I4（并发路径）：本层并发组内已排入执行的只读调用（dup_key → 首个 tool_call_id）。
                    // 并发批内模型常以相同参数并行调用只读工具，仅执行首个，其余合并提示；
                    // 跨层去重则复用 turn_executed_calls（按轮生命周期，见 layer 循环前的清空点）。
                    let mut layer_scheduled: std::collections::HashMap<String, String> =
                        std::collections::HashMap::new();
                    for tc in &allowed_concurrent {
                        // v1.0.384：Started 已在本批开头统一发送，以下任何跳过分支都必须
                        // 配对 ToolCallFinished，否则前端工具卡片永久转圈。
                        let args: serde_json::Value = match serde_json::from_str(
                            &tc.function.arguments,
                        ) {
                            Ok(v) => v,
                            Err(e) => {
                                // 尝试修复截断的 JSON
                                if let Some(fixed_json) =
                                    try_fix_truncated_json(&tc.function.arguments)
                                {
                                    match serde_json::from_str(&fixed_json) {
                                        Ok(v) => {
                                            tracing::info!(
                                                "工具参数 JSON 修复成功（并发）: {} (工具: {})",
                                                tc.function
                                                    .arguments
                                                    .chars()
                                                    .take(50)
                                                    .collect::<String>(),
                                                tc.function.name
                                            );
                                            v
                                        }
                                        Err(_) => {
                                            tracing::warn!(
                                                "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                                e,
                                                tc.function.name
                                            );
                                            let parse_err = format!(
                                                "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                                e
                                            );
                                            self.messages
                                                .push(ChatMessage::tool_result(&tc.id, &parse_err));
                                            self.emit_tool_finished_failed(
                                                &tc.id,
                                                &tc.function.name,
                                                parse_err,
                                                true,
                                            )
                                            .await;
                                            continue;
                                        }
                                    }
                                } else {
                                    tracing::warn!(
                                        "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                        e,
                                        tc.function.name
                                    );
                                    let parse_err = format!(
                                        "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                        e
                                    );
                                    self.messages
                                        .push(ChatMessage::tool_result(&tc.id, &parse_err));
                                    self.emit_tool_finished_failed(
                                        &tc.id,
                                        &tc.function.name,
                                        parse_err,
                                        true,
                                    )
                                    .await;
                                    continue;
                                }
                            }
                        };
                        if self.check_pre_tool_use(&tc.function.name, &args).await {
                            // 内置配置文件保护检查
                            if let Some(reason) =
                                self.check_config_protection(&tc.function.name, &args)
                            {
                                warn!("{}", reason);
                                self.messages
                                    .push(ChatMessage::tool_result(&tc.id, &reason));
                                self.emit_tool_finished_failed(
                                    &tc.id,
                                    &tc.function.name,
                                    reason,
                                    true,
                                )
                                .await;
                            } else if let Err(denial) =
                                self.check_sandbox_guard(&tc.function.name, &args).await
                            {
                                match denial {
                                    // 权限不足但可询问 → 汇入审批对话框（拒绝/本次允许/始终允许）。
                                    // 不发 Finished：等待用户决定；拒绝/全权 drain 兜底补发。
                                    SandboxDenial::Ask(reason) => {
                                        warn!(
                                            "沙箱守卫要求审批工具 '{}': {}",
                                            tc.function.name, reason
                                        );
                                        self.pending_permission_denied
                                            .push(((*tc).clone(), reason));
                                    }
                                    // 硬性拒绝（危险命令/路径越界等）→ 直接反馈，绝不弹窗
                                    SandboxDenial::Hard(reason) => {
                                        warn!(
                                            "沙箱守卫拒绝工具 '{}': {}",
                                            tc.function.name, reason
                                        );
                                        self.messages
                                            .push(ChatMessage::tool_result(&tc.id, &reason));
                                        self.emit_tool_finished_failed(
                                            &tc.id,
                                            &tc.function.name,
                                            reason,
                                            false,
                                        )
                                        .await;
                                    }
                                }
                            } else {
                                // I4：同轮只读工具重复调用阻断（并发路径，跨层 + 同批去重）。
                                // 同一推理轮内，同一只读工具以相同参数【已成功执行过】（跨层）
                                // 或【已排入本层并发组】（同批）时，跳过重复执行，提示模型复用
                                // 首次结果，避免重复 IO 与上下文冗余。有副作用工具不做此阻断。
                                if self.is_readonly_tool(&tc.function.name) {
                                    let dup_key = format!("{}::{}", tc.function.name, args);
                                    if let Some(prev_id) =
                                        self.turn_executed_calls.get(&dup_key).cloned()
                                    {
                                        let dedup_msg = format!(
                                            "[重复工具调用已跳过: 本轮已用相同参数成功执行过 tool_call_id={}，\
                                             结果相同。如需查看完整内容，可用 read_tool_result 工具读取该 ID]",
                                            prev_id
                                        );
                                        warn!(
                                            "同轮重复只读调用 '{}'（参数一致，跨层），跳过执行（首次 tool_call_id={}）",
                                            tc.function.name, prev_id
                                        );
                                        self.messages
                                            .push(ChatMessage::tool_result(&tc.id, &dedup_msg));
                                        self.emit_tool_finished_ok(&tc.id, &tc.function.name).await;
                                        continue;
                                    }
                                    if let Some(first_id) = layer_scheduled.get(&dup_key).cloned() {
                                        let dedup_msg = format!(
                                            "[重复工具调用已合并: 本批并行调用与 tool_call_id={} 参数一致，\
                                             已合并执行，以该调用的结果为准。如需查看完整内容，\
                                             可用 read_tool_result 工具读取该 ID]",
                                            first_id
                                        );
                                        warn!(
                                            "同批重复只读调用 '{}'（参数一致），跳过执行（同批首个 tool_call_id={}）",
                                            tc.function.name, first_id
                                        );
                                        self.messages
                                            .push(ChatMessage::tool_result(&tc.id, &dedup_msg));
                                        self.emit_tool_finished_ok(&tc.id, &tc.function.name).await;
                                        continue;
                                    }
                                    layer_scheduled.insert(dup_key, tc.id.clone());
                                }
                                filtered_concurrent.push((tc, (tc.function.name.clone(), args)));
                            }
                        } else {
                            // PreToolUse hook 拒绝，添加拒绝反馈
                            let hook_reject = "工具调用被 PreToolUse Hook 拒绝".to_string();
                            self.messages
                                .push(ChatMessage::tool_result(&tc.id, &hook_reject));
                            self.emit_tool_finished_failed(
                                &tc.id,
                                &tc.function.name,
                                hook_reject,
                                true,
                            )
                            .await;
                        }
                    }

                    if filtered_concurrent.is_empty() {
                        // 所有工具都被 hook 拒绝，跳过执行
                        continue;
                    }

                    // G7: 发布工具开始事件到 Event Bus（借鉴 jcode bus）
                    // v1.0.417 补齐：此前本调用只存在于串行路径（见 serial_calls 分支），
                    // 并发轮次下 EventBus 收不到任何 ToolStarted，订阅方（GUI 日志面板 /
                    // 消费统计看板）会漏掉整批并发工具。
                    // 位置选在 filtered_concurrent 之后而非批首：串行路径的 publish 位于
                    // 「全部守卫通过之后、执行之前」（见串行分支），因此被参数解析 /
                    // PreToolUse / 沙箱守卫拦下的调用不应发布 Started。放在此处可保证
                    // 「发布的 Started 集合 == 实际执行的调用集合」，与串行路径语义一致，
                    // 且不会出现有 Started 无 Completed 的悬空事件。
                    // R9-BUG-003: 仅在 session_id 存在时发布。
                    if let Some(sid) = self.session_id.as_deref() {
                        for (tc, _) in &filtered_concurrent {
                            crate::event_bus::publish_tool_started(sid, &tc.id, &tc.function.name);
                        }
                    }

                    let concurrent_args: Vec<(String, serde_json::Value)> = filtered_concurrent
                        .iter()
                        .map(|(_, args)| args.clone())
                        .collect();

                    // 并发执行
                    // R3 接入 parallelism_budget：按当前预算切分批次，避免突发资源耗尽。
                    // batch_tool_calls 内部调用 current_concurrent()（含自适应调整），
                    // 返回的批次大小受预算限制；每批之间释放执行槽给其他任务。
                    let batches = crate::parallelism_budget::batch_tool_calls(&concurrent_args);
                    let mut concurrent_results: Vec<Result<ToolExecutionResult, ToolError>> =
                        Vec::with_capacity(concurrent_args.len());
                    for batch in batches {
                        let mut batch_results = self.executor.execute_concurrent(&batch).await;
                        concurrent_results.append(&mut batch_results);
                    }

                    // ── 处理并发执行结果：只负责「怎么调度」──
                    // 记账 / 审计 / 事件 / 记录 / 限流判定等工具完成后的每项检查
                    // 全部委托给共享的 `finalize_tool_call`（v1.0.422），
                    // 串行与并发两条路径共用同一实现，不再手工同步。
                    for ((tc, (_, args)), result) in
                        filtered_concurrent.iter().zip(concurrent_results)
                    {
                        // R3 接入 parallelism_budget：记录工具结果用于自适应调整并行度。
                        // 成功/失败都会更新 recent_success_rate，maybe_adapt 据此调整
                        // current_concurrent。**仅并发路径需要**（串行路径不参与并行度
                        // 自适应），故留在本分支不进共享后处理——这是调度职责而非后处理。
                        // 权限拒绝走审批通道，不计入成败统计：与合并前该分支在 record
                        // 之前 `continue` 的语义完全一致。
                        if !matches!(&result, Err(e) if Self::is_permission_denial(e)) {
                            crate::parallelism_budget::record_tool_result(
                                result.as_ref().is_ok_and(|r| r.success),
                            );
                        }

                        match self.finalize_tool_call(tc, args, result).await {
                            FinalizeOutcome::Continue => {}
                            // 权限被拒：已汇入审批队列且不产出 tool_result，等用户决定
                            FinalizeOutcome::PermissionDeferred => continue,
                            // 连续失败达上限：终止本层，剩余层由外层守护检查一并跳过
                            FinalizeOutcome::LimitReached => break,
                        }
                    }
                }
            }

            // ── 串行执行特殊工具（task / MCP）──
            // task 工具需要 SubagentManager，MCP 工具需要特殊执行路径
            for tc in &serial_calls {
                let tool_name = tc.function.name.clone();
                let call_id = tc.id.clone();

                // 断路器检查
                if !self.state.circuit_breaker.allow_request() {
                    self.reject_tool_call_circuit_open(tc).await;
                    continue;
                }

                // 发送工具调用开始事件
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallStarted {
                        call_id: call_id.clone(),
                        tool_name: tool_name.clone(),
                        arguments: tc.function.arguments.clone(),
                    })
                    .await;

                // 解析工具参数
                let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                    Ok(v) => v,
                    Err(e) => {
                        // 尝试修复截断的 JSON
                        if let Some(fixed_json) = try_fix_truncated_json(&tc.function.arguments) {
                            match serde_json::from_str(&fixed_json) {
                                Ok(v) => {
                                    tracing::info!(
                                        "工具参数 JSON 修复成功（串行）: {} (工具: {})",
                                        tc.function.arguments.chars().take(50).collect::<String>(),
                                        tc.function.name
                                    );
                                    v
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                        e,
                                        tc.function.name
                                    );
                                    let parse_err = format!(
                                        "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                        e
                                    );
                                    self.messages
                                        .push(ChatMessage::tool_result(&call_id, &parse_err));
                                    // v1.0.384：参数解析失败也要配对 Finished，否则前端卡片永久转圈
                                    self.emit_tool_finished_failed(
                                        &call_id, &tool_name, parse_err, true,
                                    )
                                    .await;
                                    continue;
                                }
                            }
                        } else {
                            tracing::warn!(
                                "工具参数 JSON 解析失败且无法修复: {} (工具: {})",
                                e,
                                tc.function.name
                            );
                            let parse_err = format!(
                                "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                e
                            );
                            self.messages
                                .push(ChatMessage::tool_result(&call_id, &parse_err));
                            // v1.0.384：参数解析失败也要配对 Finished，否则前端卡片永久转圈
                            self.emit_tool_finished_failed(&call_id, &tool_name, parse_err, true)
                                .await;
                            continue;
                        }
                    }
                };

                // PreToolUse hook 检查
                if !self.check_pre_tool_use(&tool_name, &args).await {
                    let hook_reject = "工具调用被 PreToolUse Hook 拒绝".to_string();
                    self.messages
                        .push(ChatMessage::tool_result(&call_id, &hook_reject));
                    // v1.0.384：Hook 拒绝也要配对 Finished（可恢复：模型可换方法）
                    self.emit_tool_finished_failed(&call_id, &tool_name, hook_reject, true)
                        .await;
                    continue;
                }

                // 内置配置文件保护检查
                if let Some(reason) = self.check_config_protection(&tool_name, &args) {
                    warn!("{}", reason);
                    self.messages
                        .push(ChatMessage::tool_result(&call_id, &reason));
                    // v1.0.384：配置保护拦截也要配对 Finished（可恢复：模型可换目标文件）
                    self.emit_tool_finished_failed(&call_id, &tool_name, reason.clone(), true)
                        .await;
                    continue;
                }

                // 沙箱守卫检查（借鉴 jcode `Registry::execute` 单一拦截入口）
                // 在 pre_tool hook + config_protection 通过后，调用 guard_operation
                // 统一执行危险命令检测、路径越界检测、审批流程、审计日志
                if let Err(denial) = self.check_sandbox_guard(&tool_name, &args).await {
                    match denial {
                        // 权限不足但可询问 → 汇入审批对话框（拒绝/本次允许/始终允许）。
                        // 此处不发 Finished：审批通过后工具会重新执行并由执行路径发
                        // Finished；用户拒绝或全权模式的兜底 drain 负责补发失败事件。
                        SandboxDenial::Ask(reason) => {
                            warn!("沙箱守卫要求审批工具 '{}': {}", tool_name, reason);
                            self.pending_permission_denied.push(((*tc).clone(), reason));
                        }
                        // 硬性拒绝（危险命令/路径越界等）→ 直接反馈，绝不弹窗
                        SandboxDenial::Hard(reason) => {
                            warn!("沙箱守卫拒绝工具 '{}': {}", tool_name, reason);
                            self.messages
                                .push(ChatMessage::tool_result(&call_id, &reason));
                            // v1.0.384：硬拒绝必须配对 Finished（致命错误保留红色警示）
                            self.emit_tool_finished_failed(&call_id, &tool_name, reason, false)
                                .await;
                        }
                    }
                    continue;
                }

                // D3: 高风险写操作前自动检查点（对标 Cline 的 shadow git checkpoint）
                // 在文件写操作执行前，后台创建检查点，便于 /rewind 回滚
                // 仅对文件写操作触发，限制频率避免检查点爆炸
                if Self::is_file_write_tool(&tool_name) {
                    if let Some(callback) = &self.checkpoint_callback {
                        let affected_files =
                            Self::extract_affected_files(&tool_name, &args, &self.project_root);
                        if !affected_files.is_empty() {
                            let manager = callback.manager();
                            let description = format!("写操作前自动检查点: {}", tool_name);
                            let conversation_json: Vec<serde_json::Value> = self
                                .messages
                                .iter()
                                .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null))
                                .collect();
                            let checkpoint_id = manager.create_checkpoint_background(
                                crate::checkpoint::CheckpointTrigger::AutoBeforeWrite,
                                description,
                                affected_files.clone(),
                                conversation_json,
                            );
                            // 记录受影响文件到会话变更跟踪（任务完成总结展示文件列表/一键还原）
                            for f in &affected_files {
                                callback.record_session_change(f, &checkpoint_id);
                            }
                            debug!(
                                "写操作前自动检查点已创建: {} -> {}",
                                tool_name, checkpoint_id
                            );
                        }
                    }
                }

                // G7: 发布工具开始事件到 Event Bus（借鉴 jcode bus）
                // R9-BUG-003: 仅在 session_id 存在时发布
                if let Some(sid) = self.session_id.as_deref() {
                    crate::event_bus::publish_tool_started(sid, &call_id, &tool_name);
                }

                // I4：同轮只读工具重复调用阻断（流式串行路径，对齐 Reasonix
                // `tool_call_parse` duplicate blocking）。同一推理轮内，同一只读
                // 工具以相同参数已成功执行过时，跳过重复执行并提示模型复用首次结果。
                let dup_key = format!("{}::{}", tool_name, args);
                if self.is_readonly_tool(&tool_name) {
                    if let Some(prev_id) = self.turn_executed_calls.get(&dup_key).cloned() {
                        let dedup_msg = format!(
                            "[重复工具调用已跳过: 本轮已用相同参数成功执行过 tool_call_id={}，\
                             结果相同。如需查看完整内容，可用 read_tool_result 工具读取该 ID]",
                            prev_id
                        );
                        warn!(
                            "同轮重复只读调用 '{}'（参数一致），跳过执行（首次 tool_call_id={}）",
                            tool_name, prev_id
                        );
                        self.messages
                            .push(ChatMessage::tool_result(&call_id, &dedup_msg));
                        // v1.0.384：去重跳过也要配对 Finished，避免卡片永久转圈
                        self.emit_tool_finished_ok(&call_id, &tool_name).await;
                        continue;
                    }
                }

                // 拦截子代理工具调用（v1.0.316：新增 run_subagents_parallel）
                info!("开始执行工具: {}", tool_name);
                // v1.0.331：宽泛任务的行为纠偏计数——累计只读调用，遇写操作归零。
                // 达到阈值后由 step_build_prompt 补注入一次并行派发提醒。
                if self.parallel_hint_applicable && !self.parallel_dispatched {
                    if MUTATING_TOOL_NAMES.contains(&tool_name.as_str()) {
                        self.readonly_calls_without_parallel = 0;
                    } else if self.is_readonly_tool(&tool_name) {
                        self.readonly_calls_without_parallel += 1;
                    }
                }
                let result = if tool_name == "task" {
                    self.execute_task_tool(&args).await
                } else if tool_name == "run_subagents_parallel" {
                    let parallel_result =
                        self.execute_subagents_parallel_tool(&tc.id, &args).await;
                    if parallel_result.is_ok() {
                        // v1.0.331：已成功派发并行子代理，停止宽泛任务的并行提醒
                        self.parallel_dispatched = true;
                        self.readonly_calls_without_parallel = 0;
                    }
                    parallel_result
                } else if tool_name == "memory_search" {
                    // v1.0.448：持久化记忆检索由 agent 层分派（executor 不持有记忆存储）
                    self.execute_memory_search_tool(&args).await
                } else if tool_name == "memory_save" {
                    // v1.0.448：持久化记忆写入由 agent 层分派
                    self.execute_memory_save_tool(&args).await
                } else if self.executor.registry().get(&tool_name).is_some()
                    // v1.0.440：延迟工具此刻还在延迟池里（registry.get 查不到），
                    // 但它是真实存在的内置工具 —— 必须走标准路径，让 executor 在
                    // execute_inner 里当场装载并执行。漏掉这个分支的话，模型调用
                    // script/web_search 等会被误判成 MCP 工具而"未找到"。
                    || self.executor.registry().is_deferred(&tool_name)
                {
                    // 标准工具：带自动重试（瞬时错误自动恢复）
                    self.execute_tool_with_retry(&tool_name, &args).await
                } else {
                    // 尝试 MCP 工具执行
                    self.execute_mcp_tool(&tool_name, &args).await
                };
                info!("工具 {} 执行完成", tool_name);

                // ── 处理执行结果：只负责「怎么调度」──
                // 循环检测签名、记账 / 审计 / 事件 / 记录 / 限流判定等工具完成后的
                // 每项检查全部委托给共享的 `finalize_tool_call`（v1.0.422），
                // 与并发分支共用同一实现，不再手工同步。
                match self.finalize_tool_call(tc, &args, result).await {
                    FinalizeOutcome::Continue => {}
                    // 权限被拒：已汇入审批队列且不产出 tool_result，等用户决定后重跑
                    FinalizeOutcome::PermissionDeferred => continue,
                    // 连续失败达上限：终止本层，剩余层由外层守护检查一并跳过
                    FinalizeOutcome::LimitReached => break,
                }
            }
        }

        // 发送迭代进度
        let _ = self
            .event_tx
            .send(AgentStreamEvent::IterationProgress {
                current: self.state.iteration + 1,
                max: self.config.max_iterations,
            })
            .await;

        // ── 权限拒绝检查 ──
        // 如果在执行过程中有工具因权限被拒（未被 step_decide 预检查捕获的），
        // 弹出权限对话框让用户选择（拒绝/加入白名单/允许），而非直接反馈错误给模型。
        if !self.pending_permission_denied.is_empty() {
            let is_full_permission_mode = self
                .executor
                .context()
                .permission_mode
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_str()
                == "full";

            // v1.0.437：全权模式下**操作系统层面**的权限不足仍要弹对话框。
            //
            // 为什么不能一律静默：全权只解除了「沙箱策略」的限制，解不开
            // **文件系统 ACL**（受保护目录、UAC 提升过的文件、其他用户拥有的文件）。
            // 那种情况下模型无论重试还是换工具都不可能成功 —— 唯一出路是
            // 让用户在系统层面给权限，或把该路径加入白名单。
            //
            // 判据：执行器把这类错误标记了 `is_os_denied` 语义（见下方
            // `requires_user_grant`）。纯沙箱策略拒绝（受保护文件、路径越界）
            // 在全权下已无意义（v1.0.437 已放开 .env），继续静默即可。
            let os_denied: Vec<(ToolCall, String)> = self
                .pending_permission_denied
                .iter()
                .filter(|(_, reason)| requires_user_grant(reason))
                .map(|(tc, r)| (tc.clone(), r.clone()))
                .collect();

            if is_full_permission_mode && os_denied.is_empty() {
                // 全权模式且无「需用户授权」项：按普通错误反馈，不打扰用户。
                let drained_denied: Vec<(ToolCall, String)> =
                    std::mem::take(&mut self.pending_permission_denied);
                for (tc, reason) in drained_denied {
                    tracing::warn!(
                        "全权模式跳过权限对话框: tool={}, reason={}",
                        tc.function.name,
                        reason
                    );
                    let error_feedback = format!(
                        "工具 '{}' 执行被拒绝: {}\n建议: 尝试使用其他方法完成任务",
                        tc.function.name, reason
                    );
                    self.messages
                        .push(ChatMessage::tool_result(&tc.id, &error_feedback));
                    // v1.0.384：沙箱 Ask 在执行前未发 Finished（等待用户决定），
                    // 全权模式直接终结该调用，必须补发，否则卡片永久转圈。
                    self.emit_tool_finished_failed(&tc.id, &tc.function.name, error_feedback, true)
                        .await;
                }
                self.pending_rejected_ids.clear();
                self.handle_event(AgentEvent::ToolExecutionComplete).await?;
                return Ok(());
            }
            if is_full_permission_mode {
                // v1.0.437：全权模式但存在「操作系统拒绝访问」——
                // 用户已授权沙箱层面的一切，仍需要一次系统级授权。
                // 只把这类留进 pending_permission_denied 走弹窗，
                // 其余（沙箱策略类）就地终结，避免弹窗里混入无需决策的条目。
                info!(
                    "全权模式下检测到系统级权限不足（{} 项），仍发起权限请求",
                    os_denied.len()
                );
                self.pending_permission_denied = os_denied;
            }
            let permission_infos: Vec<(String, String, String)> = self
                .pending_permission_denied
                .iter()
                .map(|(tc, reason)| {
                    (
                        tc.function.name.clone(),
                        reason.clone(),
                        tc.function.arguments.clone(),
                    )
                })
                .collect();

            // 混合批次保护：若同批既有 Doom Loop 拦截又有真实权限拒绝（沙箱/路径
            // 越界等），不能走 doom_loop 专用分支——该分支批准时会给整批工具加
            // runtime override，会让被沙箱拒绝的工具绕过安全检查。降级为通用审批。
            if self.pending_doom_loop
                && self
                    .pending_permission_denied
                    .iter()
                    .any(|(_, r)| !r.contains("检测到 Doom Loop"))
            {
                warn!("同批混合 Doom Loop 与真实权限拒绝，降级为通用权限审批");
                self.pending_doom_loop = false;
            }

            // 保存需要权限审批的工具调用
            self.pending_tool_calls = self
                .pending_permission_denied
                .iter()
                .map(|(tc, _)| tc.clone())
                .collect();

            let _ = self
                .event_tx
                .send(AgentStreamEvent::PermissionRequired {
                    tools: permission_infos,
                })
                .await;

            self.transition_to(AgentState::WaitingApproval, None);
            return Ok(());
        }

        // 工具执行完成，清理拒绝记录并回到 BuildingPrompt 继续循环
        self.pending_rejected_ids.clear();

        // 借鉴 jcode `unlock_tools_if_needed`：如果本轮执行了 mcp 管理工具
        // （connect/disconnect/reload），工具列表可能已变化，解锁快照让下次
        // 推理重建。这里检测本轮所有工具调用是否包含 "mcp"。
        // 注意：sinocode 目前没有 "mcp" 管理工具，但保留此检测点为未来扩展做准备。
        // 真正触发解锁的路径是 refresh_mcp_tools() 被显式调用时。
        for tc in &tool_calls {
            self.unlock_tools_if_needed(&tc.function.name);
        }

        // v1.0.440：延迟工具自动装载后的清单同步。
        // 本轮若有延迟工具被首次调用（executor 当场装载），registry 变了而
        // self.tools 还没变 —— 在这里补进去并解锁快照，下一轮模型就能看到
        // 该工具的完整 schema，不用每次"盲调"。
        self.sync_deferred_tools();

        // R16-DEEP-041: 清理临时批准的工具，防止一次性批准变成永久批准。
        // 从 runtime_overrides 中移除 temp_approved_tools 中的工具，
        // 但保留同时属于 trusted_tools 的工具（ApprovedAll 持久化白名单）。
        if !self.temp_approved_tools.is_empty() {
            let overrides = self.executor.context().runtime_overrides.clone();
            let mut removed: Vec<String> = Vec::new();
            {
                let mut overrides_write = overrides.write().unwrap_or_else(|e| e.into_inner());
                for name in self.temp_approved_tools.drain() {
                    // 仅当工具不在 trusted_tools 中时才移除
                    if !self.config.trusted_tools.contains(&name) && overrides_write.remove(&name) {
                        removed.push(name);
                    }
                }
            }
            if !removed.is_empty() {
                debug!(
                    "已清理 {} 个临时批准的工具（保留 trusted_tools 中的工具）: {:?}",
                    removed.len(),
                    removed
                );
            }
        }

        // v1.0.474 配对安全网：本轮已执行的 tool_calls 若在消息历史中缺失配对
        // tool 结果，但 tool_result_store 中已有（finalize 存了却 push 丢失/被删），
        // 立即补回真实结果，同迭代内修复，不等下一轮 repair。
        // store 无结果的（异步未完成/异常路径）不在此补——留给 repair 兜底，
        // 避免给尚未完成的异步调用写占位结果。
        for tc in &tool_calls {
            if tc.id.is_empty() {
                continue;
            }
            let has_result = self
                .messages
                .iter()
                .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(tc.id.as_str()));
            if has_result {
                continue;
            }
            if let Some(content) = sinocode_tools::tool_result_store::get_result(&tc.id) {
                warn!(
                    "配对安全网：tool_call_id='{}'（{}）结果缺失但 store 命中，立即补回",
                    tc.id, tc.function.name
                );
                self.messages.push(ChatMessage::tool_result(
                    &tc.id,
                    format!(
                        "{}\n[系统说明：该结果曾被历史修复误删，已从本地完整结果存储恢复。请直接使用以上内容。]",
                        content
                    ),
                ));
            }
        }

        // 调试日志：工具执行完成，记录消息历史状态
        {
            let msg_count = self.messages.len();
            let last_msgs: Vec<String> = self
                .messages
                .iter()
                .rev()
                .take(3)
                .map(|m| {
                    let role = &m.role;
                    let content_preview = m.content.as_text().chars().take(100).collect::<String>();
                    format!("[{:?}] {}...", role, content_preview)
                })
                .collect();
            info!(
                "工具执行完成：消息总数={}, 最后3条消息: {:?}, 迭代={}",
                msg_count, last_msgs, self.state.iteration
            );
        }

        self.handle_event(AgentEvent::ToolExecutionComplete).await?;
        Ok(())
    }

    /// 强制压缩上下文（不依赖状态机，用于推理超时等紧急场景）
    ///
    /// 仅执行规则压缩（工具结果截断 + 历史裁剪），不调用 LLM 摘要，
    /// 因为 LLM 调用本身就可能超时。压缩后更新 token 使用量估算。
    pub(super) async fn force_compact_context(&mut self) -> CoreResult<()> {
        let before_len = self.messages.len();
        let before_tokens = self.context.token_usage();

        // 执行 4 层压缩管线的前 3 层（规则压缩，无 LLM）
        let result = self.context.compact_pipeline(&mut self.messages);
        // v1.0.414：紧急压缩就地改写前缀，token usage 锚点立即失效
        self.invalidate_token_anchor();
        // v1.0.318：智能保留——只清 tool_call_id 已从 messages 消失的，防止截断消息引用悬空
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
        self.turn_result_fingerprints
            .retain(|_, tc_id| live_ids.contains(tc_id.as_str()));

        let after_len = self.messages.len();
        let after_tokens = self.context.token_usage();

        warn!(
            "强制压缩完成: 消息 {} -> {}, token 估算 {} -> {} (工具结果截断 {}, 历史裁剪 {}, 微压缩 {})",
            before_len,
            after_len,
            before_tokens,
            after_tokens,
            result.tool_result_truncated,
            result.snip_compacted,
            result.microcompact_saved,
        );

        // 压缩后仍超限 → Checkpoint Rebuild（进度摘要注入 + 硬截断）
        // 对标 MiMo-Code 的 checkpoint.ts rebuild 机制：在硬截断前生成进度摘要，
        // 截断后将摘要作为 system message 注入，保留任务上下文的关键信息。
        let total_capacity = self.context.builder().budget().total_capacity;
        if after_tokens > total_capacity {
            warn!(
                "压缩后 token {} 仍超硬上限 {}，执行 Checkpoint Rebuild（进度摘要 + 硬截断保留最近 20 条）",
                after_tokens, total_capacity
            );

            // 1. 在硬截断前生成进度摘要（保留任务上下文）
            let progress_summary = self.generate_progress_summary();
            info!(
                "Checkpoint Rebuild: 生成进度摘要 ({} 字符)",
                progress_summary.len()
            );

            // 2. 硬截断保留最近 20 条
            // M11 修复：硬截断前抽取所有原始 system 消息，截断后重新插回
            // 此前 drain(0..cutoff) 会连开头原始系统提示词一并丢弃，
            // 只注入 progress_summary 作为新 system 消息，导致模型丢失关键系统指令
            // （如安全规则、工具使用约束、语言偏好等）。
            //
            // J5-001 借鉴 jcode safe_compaction_cutoff：硬截断可能切断
            // ToolUse ↔ ToolResult 配对关系，导致保留段开头出现悬空 ToolResult
            // （引用的 tool_use_id 已被截断）。此处先用 safe_compaction_cutoff
            // 调整 cutoff，尽量保留配对完整性；剩余无法修复的悬空 ToolResult
            // 由下方 repair_unpaired_tool_calls 兜底移除。
            let initial_cutoff = self.messages.len().saturating_sub(20);
            let cutoff =
                crate::compaction_safety::safe_compaction_cutoff(&self.messages, initial_cutoff);
            if cutoff != initial_cutoff {
                warn!(
                    "safe_compaction_cutoff: cutoff 从 {} 回退到 {} 以保留 ToolUse↔ToolResult 配对",
                    initial_cutoff, cutoff
                );
            }
            if cutoff > 0 {
                // 2.1 抽取所有 system 消息（截断区间内的）
                let mut preserved_system_msgs: Vec<ChatMessage> = self
                    .messages
                    .iter()
                    .take(cutoff)
                    .filter(|m| m.role == "system")
                    .cloned()
                    .collect();

                // 2.2 执行硬截断
                self.messages.drain(0..cutoff);

                // 2.3 将保留的原始 system 消息注入到消息列表开头（R3b-1 修复）
                //     （build_messages 会 drain 前导 system，此处保留以维持安全规则优先级语义）
                if !preserved_system_msgs.is_empty() {
                    preserved_system_msgs.reverse();
                    for msg in preserved_system_msgs {
                        self.messages.insert(0, msg);
                    }
                }

                // CACH-OPT-001: progress_summary 改为 trailing user 续行提示（而非前导 system）：
                // 前导 system 在 build_messages 时会被 drain 丢弃、模型根本看不到，且作为动态
                // system 混入前缀会影响缓存语义；改为 trailing user 后与 step_compact 的
                // forced_continue_msg 统一，确保模型能看到进度摘要，同时不污染 Tier1 静态前缀。
                if !progress_summary.is_empty() {
                    let continue_msg = format!(
                        "<system-reminder>\n你的对话上下文刚刚被强制压缩（Token 接近硬上限）。\n\
                         以下是压缩前生成的进度摘要，帮助你回忆任务上下文以继续执行：\n\n\
                         === 压缩前进度摘要 ===\n{}\n=== 压缩前进度摘要（结束） ===\n\n\
                         请基于以上摘要和最近的工具结果继续执行任务；\
                         若摘要中提到了任何挂起的工作项，请先完成它们。\n</system-reminder>",
                        progress_summary
                    );
                    self.messages.push(ChatMessage::user(continue_msg));
                }
            }

            // 2.1 硬截断可能在消息列表开头留下孤立的 tool 消息
            //      （其对应的 assistant(tool_calls) 已被截断掉），
            //      调用 repair_unpaired_tool_calls 修复配对，避免 API 400 错误
            self.repair_unpaired_tool_calls().await;

            self.context.rebuild_usage_from_messages(&self.messages);

            // 4. 保存进度摘要到 checkpoint 文件（如果配置了 memory_checkpoint）
            if let Some(ref cp_manager) = self.memory_checkpoint {
                let checkpoint_content = format!(
                    "# Checkpoint Rebuild\n\n> 生成时间: {}\n> 迭代次数: {}\n\n{}\n",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
                    self.state.iteration,
                    progress_summary
                );
                if let Err(e) = cp_manager.save_checkpoint(&checkpoint_content) {
                    warn!("保存 Checkpoint Rebuild 到文件失败: {}", e);
                } else {
                    info!(
                        "已保存 Checkpoint Rebuild 到文件 ({} 字符)",
                        checkpoint_content.len()
                    );
                }
            }

            let final_tokens = self.context.token_usage();
            if final_tokens > total_capacity {
                return Err(CoreError::ContextError(format!(
                    "强制压缩后 token {} 仍超过硬上限 {}，无法继续",
                    final_tokens, total_capacity
                )));
            }
        }

        // 借鉴 jcode `note_compaction_applied`：压缩后记录缓存失效
        // 压缩改变了消息历史，provider 的 prompt cache 会失效
        crate::prompt_cache::record_cache_invalidation(
            "compaction",
            &format!(
                "上下文压缩完成: 消息 {} -> {}, token {} -> {}",
                before_len, after_len, before_tokens, after_tokens
            ),
        );

        // R10-DEEP-015: 紧急压缩路径也发布 ContextCompacted 事件
        // （此前 force_compact_context 不发布事件，订阅者无法感知紧急压缩）
        if let Some(sid) = self.session_id.as_deref() {
            let messages_removed = before_len.saturating_sub(after_len);
            crate::event_bus::publish_context_compacted(sid, messages_removed, 0);
        }

        Ok(())
    }

    /// 获取当前任务的权威任务目标。
    ///
    /// R25-FIX: 优先返回 run/run_single 入口捕获的 `self.task_goal`；
    /// 若为空（如旧会话恢复、子代理场景未显式设置），回退扫描消息历史，
    /// 但会跳过 few-shot 示例（name=="fewshot"）、工具结果（`[工具结果]` 前缀）与
    /// 注入的系统提示，避免把 SINOCODE.md 等项目上下文误当作任务目标。
    pub(super) fn effective_task_goal(&self) -> String {
        if !self.task_goal.is_empty() {
            return self.task_goal.clone();
        }
        self.messages
            .iter()
            .filter(|m| {
                m.role == "user"
                    && m.name.as_deref() != Some("fewshot")
                    && m.name.as_deref() != Some("memory")
            })
            .map(|m| m.content.as_text())
            .find(|c| {
                let t = c.trim();
                !t.is_empty()
                    && !t.starts_with("[工具结果]")
                    && !t.starts_with("=== 原始用户任务目标 ===")
                    && !t.starts_with("<system-reminder>")
                    && !t.contains("# SINOCODE")
            })
            .map(|c| truncate_str(c.as_str(), 600))
            .unwrap_or_default()
    }

    /// 生成进度摘要（Checkpoint Rebuild 核心方法）
    ///
    /// 对标 MiMo-Code 的 checkpoint-writer subagent 机制，
    /// 但使用轻量级启发式规则从消息历史中提取关键信息，而非调用 LLM。
    ///
    /// 在 `force_compact_context` 硬截断前调用，生成包含任务上下文的摘要，
    /// 截断后作为 system message 注入，避免模型"忘记"任务目标。
    ///
    /// 摘要内容包括（对标 MiMo-Code 的 renderRebuildContext 11 sections）：
    /// 1. 元信息：迭代进度、工具调用次数、Token 使用量
    /// 2. 任务目标：首个 user message 的内容（截断到 500 字符）
    /// 3. 任务树状态：总任务数、完成率、未完成任务列表（对标 tasks ledger）
    /// 4. 关键文件：从 tool_calls 中提取文件路径
    /// 5. 已完成的工作：扫描 assistant 消息中的完成信号
    /// 6. 失败的方案：failed_approaches 记录
    /// 7. 错误恢复历史：重试计数器、断路器状态（对标 §8 Errors section）
    /// 8. 续行提示：引导模型基于摘要继续执行
    ///
    /// R25-FIX: 任务目标改为优先使用权威字段 self.task_goal（run/run_single 入口捕获），
    /// 不再扫描消息历史——历史中首个 user 消息可能是 few-shot 示例或注入的项目上下文
    /// （如 SINOCODE.md），会被误当作任务目标，导致压缩后总结与任务无关。
    pub(super) fn generate_progress_summary(&self) -> String {
        let mut summary = String::new();
        summary.push_str("# 任务进度摘要（Checkpoint Rebuild）\n\n");
        summary.push_str(&format!(
            "> 此摘要由系统在上下文压缩时自动生成，用于保留任务上下文。\n\
             > 迭代进度: {}/{}\n\
             > 工具调用次数: {}\n\
             > Token 使用: input={}, output={}\n\n",
            self.state.iteration,
            self.config.max_iterations,
            self.state.tool_call_count,
            self.state.total_input_tokens,
            self.state.total_output_tokens
        ));

        // 1. 任务目标：优先权威字段，回退到扫描历史（跳过 few-shot / 工具结果）
        let task_goal = self.effective_task_goal();
        summary.push_str("## 任务目标\n");
        if task_goal.is_empty() {
            summary.push_str("（未能从历史中提取）\n\n");
        } else {
            summary.push_str(&task_goal);
            summary.push_str("\n\n");
        }

        // 2. 任务进度：优先使用 todo_write 维护的实时清单（模型实际操作的状态）。
        //    v1.0.456 实测：task_tree（持久化任务树）与实时清单是**两套独立状态**，
        //    模型用 todo_write 全量重建清单后 task_tree 仍是旧数据（摘要报 8 项
        //    /「2 项进行中」，实际清单 5 项全完成），模型被迫反复重建清单空转 4 轮。
        //    实时清单非空时以它为准；为空（纯 task_* 工具流）时回退任务树。
        if !self.state.task_steps.is_empty() {
            let total = self.state.task_steps.len();
            let completed = self
                .state
                .task_step_statuses
                .iter()
                .filter(|s| s.as_str() == "completed")
                .count();
            summary.push_str("## 任务进度（实时 todo 清单，权威来源）\n");
            summary.push_str(&format!(
                "- 总任务数: {}\n- 已完成: {}\n\n",
                total, completed
            ));
            let mut incomplete: Vec<String> = Vec::new();
            for (i, step) in self.state.task_steps.iter().enumerate() {
                let st = self
                    .state
                    .task_step_statuses
                    .get(i)
                    .map(|s| s.as_str())
                    .unwrap_or("pending");
                if st != "completed" {
                    incomplete.push(format!("- **{}** [{}]", step, st));
                }
            }
            if !incomplete.is_empty() {
                summary.push_str("### ⚠️ 未完成任务（必须继续执行）\n");
                for line in incomplete.iter().take(10) {
                    summary.push_str(line);
                    summary.push('\n');
                }
                summary.push_str("\n以上任务尚未完成，你必须继续执行，不能结束任务。\n\n");
            }
        } else {
            let total_tasks = self.task_tree.total_count();
            if total_tasks > 0 {
            let completed_tasks = self.task_tree.completed_count();
            let rate = self.task_tree.completion_rate() * 100.0;
            summary.push_str("## 任务树状态（仅为进度参考）\n");
            summary.push_str(&format!(
                "- 总任务数: {}\n- 已完成: {}\n- 完成率: {:.1}%\n\n",
                total_tasks, completed_tasks, rate
            ));
            // 列出未完成任务（最多 10 个）
            let mut incomplete: Vec<&TaskNode> = Vec::new();
            for root in &self.task_tree.roots {
                Self::collect_incomplete_tasks(root, &mut incomplete);
            }
            if !incomplete.is_empty() {
                summary.push_str("### ⚠️ 未完成任务（必须继续执行）\n");
                for t in incomplete.iter().take(10) {
                    summary.push_str(&format!(
                        "- **{}** {} [{}]\n",
                        t.id,
                        t.title,
                        t.status.as_str()
                    ));
                }
                summary.push_str("\n以上任务尚未完成，你必须继续执行，不能结束任务。\n\n");
            }
            if incomplete.is_empty() && rate < 100.0 {
                // 所有子任务标记完成，但完成率未满（可能是任务树本身的统计问题）
                summary.push_str("### ⚠️ 注意\n");
                summary.push_str("所有子任务显示已完成，但请自行确认是否真正完成了所有工作。\n\n");
            }
        }
        }

        // 3. 关键文件：从 tool_calls 中提取文件路径
        // R10-DEEP-023: 修复 O(M*T*K²) 嵌套循环性能问题。
        // 原实现：
        //   - `file_tool_names.contains()` 线性扫描 6 个元素（O(K)）
        //   - `!key_files.contains(&entry)` 线性扫描已收集文件（O(K)）
        //   - 整体退化为 O(M*T*K²)，长会话下数十万次迭代
        // 新实现：
        //   - 用 HashSet 查 file_tool_names 和已收集文件，O(1) 查找
        //   - 整体降为 O(M*T)，常数因子从 24 降到 ~1
        use std::collections::HashSet;
        let file_tool_names: HashSet<&str> = [
            "write_file",
            "edit_file",
            "multi_edit",
            "read_file",
            "delete_file",
            "create_file",
        ]
        .into_iter()
        .collect();
        let path_keys = ["path", "file_path", "file", "filename"];
        let mut key_files_set: HashSet<String> = HashSet::new();
        let mut key_files_order: Vec<String> = Vec::new();
        for msg in &self.messages {
            if msg.role == "assistant" {
                if let Some(tool_calls) = &msg.tool_calls {
                    for tc in tool_calls {
                        if file_tool_names.contains(tc.function.name.as_str()) {
                            // 尝试从 arguments JSON 中提取 path/file 参数
                            if let Ok(args) =
                                serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                            {
                                for key in &path_keys {
                                    if let Some(path) = args.get(key).and_then(|v| v.as_str()) {
                                        let entry = format!("{}: {}", tc.function.name, path);
                                        if key_files_set.insert(entry.clone()) {
                                            key_files_order.push(entry);
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !key_files_order.is_empty() {
            summary.push_str("## 关键文件\n");
            // 限制最多 20 个文件，避免摘要过长
            let limit = key_files_order.len().min(20);
            for f in &key_files_order[..limit] {
                summary.push_str(&format!("- {}\n", f));
            }
            if key_files_order.len() > 20 {
                summary.push_str(&format!(
                    "- ... 以及其他 {} 个文件\n",
                    key_files_order.len() - 20
                ));
            }
            summary.push('\n');
        }

        // 4. 已完成的工作：扫描最近的 assistant 消息中的完成信号
        // 注意：此部分仅用于信息摘要，**不是任务完成的判断依据**。
        // 这里的检测仅为了让压缩后的续行模型了解"已经做了哪些工作"，
        // 但不能据此判定任务已完成。任务是否完成应由模型基于实际工作判断。
        let mut completed_work: Vec<String> = Vec::new();
        // 修复：将完成信号分为两类：
        // - 强完成信号：真正表示完成某个具体工作（需带宾语）
        // - 弱完成信号：容易出现在工具结果/讨论中的词（降低权重或过滤）
        let strong_completion_signals = [
            "已创建",
            "已修改",
            "已删除",
            "已实现",
            "已写入",
            "已更新",
            "已修复",
            "已提交",
            "已添加",
            "创建了",
            "修改了",
            "删除了",
            "实现了",
            "修复了",
            "添加了",
            "更新了",
            "已创建文件",
            "已修改文件",
            "已删除文件",
            "创建了文件",
            "修改了文件",
            "删除了文件",
        ];
        // 弱信号：仅在特定上下文下才算完成（不能单独作为完成依据）
        let weak_completion_signals = [
            "成功",
            "完成了",
            "已完成",
            "已经完成",
            "completed",
            "finished",
            "done",
            "implemented",
            "fixed",
            "added",
            "updated",
            "committed",
        ];
        // 否定词：信号词前 8 字符内出现否定词时排除该命中
        // 扩大到 8 字符，防止"尚未完全成功"被误判
        let negation_words = [
            "未",
            "不",
            "没有",
            "尚未",
            "没",
            "非",
            "not",
            "didn't",
            "failed to",
            "无法",
        ];
        // 检测信号词命中是否处于否定语境
        let is_negated = |line_lower: &str, signal: &str| -> bool {
            if let Some(pos) = line_lower.find(signal) {
                // 按字符安全取前缀（扩大到 8 字符）
                let prefix: String = line_lower[..pos]
                    .chars()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                negation_words.iter().any(|neg| prefix.contains(neg))
            } else {
                false
            }
        };
        // 工具结果关键词：行中包含这些工具执行结果的，不算"已完成的工作"
        // （只是工具执行的结果，不是任务级完成）
        let tool_result_keywords = [
            "执行成功",
            "运行成功",
            "命令成功",
            "执行完毕",
            "exit code",
            "退出码",
            "tool result",
            "search result",
        ];
        let is_tool_result = |line_lower: &str| -> bool {
            tool_result_keywords.iter().any(|k| line_lower.contains(k))
        };
        // 只扫描最近 10 条 assistant 消息
        let recent_assistant: Vec<&ChatMessage> = self
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .rev()
            .take(10)
            .collect();
        for msg in recent_assistant.into_iter().rev() {
            let content = msg.content.as_text();
            if content.is_empty() {
                continue;
            }
            let cl = content.to_lowercase();
            // 检查是否有强完成信号（需要带具体内容）
            let has_strong_signal = strong_completion_signals
                .iter()
                .any(|s| cl.contains(s) && !is_negated(&cl, s));
            // 弱信号只在消息末尾附近出现才考虑（避免中间叙述性提及）
            let weak_tail = if cl.len() > 100 {
                // 取末尾 100 字节时，起始索引可能落在多字节 UTF-8 字符（中文/emoji）中间，
                // 直接切片会 panic（start byte index ... is not a char boundary）。
                // 用 floor_char_boundary 回退到最近的字符边界，保证切片安全。
                let tail_start = cl.floor_char_boundary(cl.len() - 100);
                &cl[tail_start..]
            } else {
                cl.as_str()
            };
            let has_weak_signal_at_tail = weak_completion_signals
                .iter()
                .any(|s| weak_tail.contains(s) && !is_negated(weak_tail, s));

            if has_strong_signal || has_weak_signal_at_tail {
                // 提取包含完成信号的行
                for line in content.lines() {
                    let line_trimmed = line.trim();
                    if line_trimmed.is_empty() || line_trimmed.chars().count() > 200 {
                        continue;
                    }
                    let line_lower = line_trimmed.to_lowercase();
                    // 跳过工具结果行
                    if is_tool_result(&line_lower) {
                        continue;
                    }
                    // 检查是否有强完成信号
                    let has_strong = strong_completion_signals
                        .iter()
                        .any(|s| line_lower.contains(s) && !is_negated(&line_lower, s));
                    // 弱信号需要在行尾且不是工具结果
                    let line_tail = if line_lower.len() > 60 {
                        let tail_start = line_lower.floor_char_boundary(line_lower.len() - 60);
                        &line_lower[tail_start..]
                    } else {
                        line_lower.as_str()
                    };
                    let has_weak = weak_completion_signals
                        .iter()
                        .any(|s| line_tail.contains(s) && !is_negated(line_tail, s));

                    if (has_strong || has_weak)
                        && !completed_work.contains(&line_trimmed.to_string())
                    {
                        completed_work.push(line_trimmed.to_string());
                    }
                }
            }
        }
        if !completed_work.is_empty() {
            // 添加明确标注：此列表仅为进度参考，不是任务完成判定
            summary.push_str("## 已完成的工作（仅为进度参考，不代表任务已完成）\n");
            let limit = completed_work.len().min(10);
            for w in &completed_work[..limit] {
                summary.push_str(&format!("- {}\n", w));
            }
            summary.push('\n');
        }

        // 5. 失败的方案（如果有）
        if !self.state.failed_approaches.is_empty() {
            summary.push_str("## 已尝试但失败的方法\n");
            let limit = self.state.failed_approaches.len().min(5);
            for a in &self.state.failed_approaches[..limit] {
                summary.push_str(&format!("- {}\n", a));
            }
            summary.push('\n');
        }

        // 6. 错误恢复历史（对标 MiMo-Code 的 §8 Errors section）
        let total_retries = self.state.task_retry_count
            + self.state.text_ngram_recovery_count
            + self.state.js_leak_recovery_count
            + self.state.output_anomaly_recovery_count
            + self.state.goal_gate_react_count
            + self.state.task_gate_react_count;
        if total_retries > 0 {
            summary.push_str("## 错误恢复历史\n");
            summary.push_str(&format!(
                "- 任务级重试: {} 次\n- Text Loop/N-gram 恢复: {} 次\n\
                 - JS 泄漏恢复: {} 次\n- 输出异常恢复: {} 次\n\
                 - Goal Gate 反应: {} 次\n- Task Gate 反应: {} 次\n\
                 - 连续超时: {} 次\n- 断路器状态: {:?}\n\n",
                self.state.task_retry_count,
                self.state.text_ngram_recovery_count,
                self.state.js_leak_recovery_count,
                self.state.output_anomaly_recovery_count,
                self.state.goal_gate_react_count,
                self.state.task_gate_react_count,
                self.state.consecutive_timeouts,
                self.state.circuit_breaker.state()
            ));
        }

        // 7. 续行提示（对标 MiMo-Code 的 rebuild 提示）
        // 关键修复：明确告知模型此摘要不是任务完成判定，必须基于实际工作判断
        summary.push_str("## 续行指令\n");
        summary.push_str(
            "【重要】上下文已被压缩，以上是任务进度摘要，**不代表任务已完成**。\n\
             你必须基于以下几点判断任务是否完成：\n\
             1. 用户原始请求是否已被完全实现\n\
             2. 所有功能是否已编码并验证\n\
             3. 是否还有未解决的问题或未完成的子任务\n\n\
             如果任务**尚未完成**，请继续使用工具（read_file、write_file、run_command 等）执行下一步工作。\n\
             如果任务**确实已完成**，请先用工具验证（如运行测试、检查文件），确认无误后再输出总结。\n\
             不要因为看到上方的进度摘要就判定任务完成——那只是历史信息，不是完成判定。\n",
        );

        summary
    }

    /// 递归收集未完成的任务节点（辅助 generate_progress_summary）
    pub(super) fn collect_incomplete_tasks<'a>(node: &'a TaskNode, out: &mut Vec<&'a TaskNode>) {
        if !node.status.is_done() {
            out.push(node);
        }
        for child in &node.children {
            Self::collect_incomplete_tasks(child, out);
        }
    }

    /// 尝试任务级重试（双层重试 Layer 2）
    ///
    /// 对标 MiMo-Code 的三层 Retry 机制中的 Layer 2（LLM persistent retry）。
    /// 步骤级重试（think_only_retries 等）是 Layer 1，本方法是 Layer 2。
    ///
    /// 当步骤级重试耗尽或推理失败时，检查是否可以重试整个任务：
    /// 1. 如果 task_retry_count < MAX_TASK_RETRY：
    ///    - 增加计数器
    ///    - 重置所有步骤级重试计数器
    ///    - 重置连续超时计数器
    ///    - 清空 failed_approaches 和 recent_tool_signatures
    ///    - 重置断路器
    ///    - 重置 Goal Gate 计数器
    ///    - 注入"任务重试"提示到 messages
    ///    - 返回 true（表示已重试，调用方应回到 BuildingPrompt）
    /// 2. 如果超过限制，返回 false（调用方应进入 Error 状态）
    ///
    /// 注意：此方法不会修改 AgentState，调用方负责状态转换。
    pub(super) async fn attempt_task_retry(&mut self, error_msg: &str) -> bool {
        if self.state.task_retry_count >= MAX_TASK_RETRY {
            warn!(
                "任务级重试已达上限 ({}/{})，终止任务",
                self.state.task_retry_count, MAX_TASK_RETRY
            );
            return false;
        }

        // Layer 2 错误分类：不可重试的错误直接失败，不浪费重试次数
        // 对标 MiMo-Code retryable() 函数
        let is_retryable = CoreError::Internal(error_msg.to_string()).is_retryable()
            || error_msg.contains("超时")
            || error_msg.contains("timeout")
            || error_msg.contains("429")
            || error_msg.contains("rate limit")
            || error_msg.contains("速率限制")
            || error_msg.contains("overloaded")
            || error_msg.contains("connection")
            || error_msg.contains("stream")
            || error_msg.contains("网络");
        if !is_retryable {
            warn!("错误不可重试（非瞬时错误），跳过任务级重试: {}", error_msg);
            return false;
        }

        self.state.task_retry_count += 1;
        info!(
            "任务级重试 {}/{}: 重置步骤级计数器并重试任务",
            self.state.task_retry_count, MAX_TASK_RETRY
        );

        // Layer 2 指数退避（对标 MiMo-Code persistentRetrySchedule）
        // 退避序列: 1s, 2s, 4s（基于 task_retry_count-1，基数 1s）
        // 加入 max backoff cap（MAX_TASK_BACKOFF_SECS）和 jitter（75%-125%），防止 thundering herd
        let base_backoff_ms = 1000u64 * 2u64.pow(self.state.task_retry_count.saturating_sub(1));
        let capped_backoff_ms = base_backoff_ms.min(MAX_TASK_BACKOFF_SECS * 1000);
        // jitter: 使用纳秒时间戳作为简单随机源，避免引入 rand 依赖
        let jitter_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        let jitter_factor = 75 + (jitter_seed % 51); // 75%-125%
        let backoff_ms = capped_backoff_ms * jitter_factor / 100;
        if backoff_ms > 0 {
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(format!(
                    "[任务重试] 第 {}/{} 次，等待 {:.1}s 后重试...",
                    self.state.task_retry_count,
                    MAX_TASK_RETRY,
                    backoff_ms as f64 / 1000.0
                )))
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
        }

        // 重置步骤级重试计数器
        self.state.think_only_retries = 0;
        self.state.invalid_retries = 0;
        self.state.text_tool_call_retries = 0;
        self.state.failed_retries = 0;
        self.state.goal_gate_react_count = 0;
        self.state.task_gate_react_count = 0;
        self.state.text_loop_recovery_count = 0;
        self.state.text_ngram_recovery_count = 0;
        self.state.js_leak_recovery_count = 0;
        self.state.output_anomaly_recovery_count = 0;

        // 重置连续超时计数器
        self.state.consecutive_timeouts = 0;
        // 重置上下文超限重试计数器
        self.state.context_limit_retries = 0;

        // 清空 failed_approaches 和 recent_tool_signatures
        self.state.failed_approaches.clear();
        self.state.recent_tool_signatures.clear();
        self.state.loop_detection_count = 0;

        // 重置断路器
        self.state.circuit_breaker.reset();

        // 注入任务重试提示到 messages
        let retry_hint = format!(
            "\n【任务重试 {}/{}】\n\
             上一次任务执行遇到错误: {}\n\
             已重置所有步骤级重试计数器和断路器状态。\
             请重新评估任务状态，从上次失败的地方继续，\
             或尝试不同的方法完成任务。\
             如果任务确实无法完成，请明确说明原因。",
            self.state.task_retry_count, MAX_TASK_RETRY, error_msg
        );
        self.messages.push(ChatMessage::system(&retry_hint));

        // 发送重试事件
        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!(
                "[任务重试] 第 {}/{} 次：{}",
                self.state.task_retry_count, MAX_TASK_RETRY, error_msg
            )))
            .await;

        true
    }

    /// 步骤：压缩上下文
    ///
    /// 当上下文 Token 超限时，压缩对话历史。
    /// 先尝试 LLM 摘要压缩（语义保留更好），失败时降级到规则压缩。
    /// 手动压缩（/compact）也可通过 `directives` 传入用户自定义压缩指令，
    /// 自动压缩路径传空字符串。
    pub async fn step_compact(&mut self) -> CoreResult<()> {
        self.step_compact_with("").await
    }

    /// 执行上下文压缩，`directives` 为可选的用户自定义压缩指令（自动压缩传入空字符串）。
    pub(super) async fn step_compact_with(&mut self, directives: &str) -> CoreResult<()> {
        trace!("步骤: 压缩上下文");

        // PreCompact hook：在压缩开始前触发，允许插件观察或记录
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PreCompact,
                tool_name: None,
                tool_args: None,
                tool_result: None,
                user_input: None,
                session_id: None,
                file_path: None,
                turn_iteration: None,
                turn_stats: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PreCompact, &context).await;
            }
        }

        // 递增连续压缩计数器
        self.state.consecutive_compactions += 1;

        // 连续压缩超过 3 次，强制截断而非继续压缩循环
        if self.state.consecutive_compactions > 3 {
            warn!(
                "连续压缩 {} 次仍无法满足上下文限制，强制截断",
                self.state.consecutive_compactions
            );
            // 强制截断：只保留系统消息 + 最近 2 条消息
            let system_msgs: Vec<ChatMessage> = self
                .messages
                .iter()
                .filter(|m| m.role == "system")
                .cloned()
                .collect();
            let recent_msgs: Vec<ChatMessage> = self
                .messages
                .iter()
                .rev()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            self.messages = system_msgs;
            self.messages.extend(recent_msgs);
            // v1.0.414：强制截断重建了前缀，token usage 锚点失效
            self.invalidate_token_anchor();

            // 强制截断后处理孤立的 tool 消息：
            // 最近 2 条可能包含 tool_result 但对应的 assistant(tool_calls) 已被截断，
            // 导致 API 400 "Message has tool role, but there was no previous
            // assistant message with a tool call"。将孤立的 tool 消息降级为 user 消息。
            for msg in self.messages.iter_mut() {
                if msg.role == "tool" {
                    let content = msg.content.as_text();
                    msg.role = "user".to_string();
                    msg.content = MessageContent::text(format!("[工具结果] {}", content));
                    msg.tool_call_id = None;
                    warn!("强制截断后将孤立 tool 消息降级为 user 消息");
                }
            }

            self.state.consecutive_compactions = 0;

            // R39-FIX(强制截断保留任务目标)：此分支此前提前 return，既不注入
            // "原始任务目标 + 压缩摘要"的强制续行提醒，也丢弃了摘要消息——
            // 连续 3 次压缩后被强制截断时，模型只剩系统提示 + 2 条消息，
            // 完全丢失任务目标（用户实测：16:22 三连压后 LLM 丢失任务目标）。
            // 此处与正常压缩路径一致，注入确定性任务目标 + 进度摘要 + 压缩摘要。
            let original_task_goal = self.effective_task_goal();
            let progress_summary = self.generate_progress_summary();
            let compacted_summary_text = self
                .context
                .compacted_summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| progress_summary.clone());
            let mut forced_continue_msg = String::new();
            if !original_task_goal.is_empty() {
                forced_continue_msg.push_str(&format!(
                    "=== 原始用户任务目标 ===\n{}\n\n",
                    original_task_goal
                ));
            }
            forced_continue_msg.push_str(&format!(
                r#"<system-reminder>
你的对话上下文因连续多次压缩后被强制截断（只保留系统提示与最近消息）。
上面的"原始用户任务目标"是你最初收到的完整任务，作为硬性目标必须继续完成、不得偏离。
以下是压缩前保留的进展摘要与系统进度摘要：

=== 压缩前进展摘要 ===
{}
=== 压缩前进展摘要（结束） ===

=== 系统确定性进度摘要 ===
{}

请根据以上"原始任务目标 + 压缩摘要 + 系统进度摘要 + 最近的工具结果"继续执行任务。
不要因为"看不到之前的完整对话"就认为任务已经完成。
特别注意：如果摘要、进度摘要或任务目标中提到了"待执行"、"计划执行"、"下一步"
或任何挂起的工作项，你必须先执行它们，不能跳过。
你最终的任务总结必须准确反映你本次为上述任务目标实际完成的工作，
不得输出与任务目标无关的通用结束语。
只有当你确认所有用户需求都已满足、所有代码修改都已验证成功后，才可以停止。
</system-reminder>"#,
                compacted_summary_text, progress_summary
            ));
            self.messages.push(ChatMessage::user(forced_continue_msg));
            self.state.compaction_tolerance_remaining = 3;
            self.stop_reminder_injected = false;

            // 压缩完成，回到 BuildingPrompt
            self.handle_event(AgentEvent::CompactionComplete).await?;
            return Ok(());
        }

        let messages_before = self.messages.len();
        let mut saved_to_memory: Vec<String> = Vec::new();

        // R22-FIX: 压缩前先捕获原始任务目标（首个非"工具结果"的 user 消息），
        // 并同时生成一份确定性的进度摘要（含任务目标、未完成任务、关键文件）。
        // 压缩后 self.messages 会被重建消息替换，若原始用户任务消息被移出
        // "最近 N 条"、且 LLM 摘要又只做了改写，模型就会丢失任务目标，
        // 导致压缩结束后的总结与前面的任务不相关（用户报告的"重大问题"）。
        // 此处原生保留目标与进度，压缩后随强制继续提醒一并注入，保证连续性。
        //
        // R25-FIX: 改用权威字段 self.task_goal（run/run_single 入口捕获），
        // 不再扫描消息历史——历史中的 few-shot 示例 / SINOCODE.md 等注入上下文
        // 会被误当成任务目标（本次会话实测捕获到的是 SINOCODE.md 内容），
        // 使压缩后模型根本不知道真实任务是什么，从而输出无关总结。
        let original_task_goal = self.effective_task_goal();
        let progress_summary_before = self.generate_progress_summary();

        // R23-FIX(#7): 压缩前快照"被移除的原始消息"尾部（最多 30 条，每条截断到 600 字符），
        // 随 CompactionPerformed 事件透传给前端，供前端默认折叠、"查看被压缩的原始消息"时懒加载展示。
        // 排除 system 外层提示词（过长且属于稳定前缀，无查看价值）。
        let source_msgs: Vec<CompactionSourceMsg> = self
            .messages
            .iter()
            .filter(|m| m.role != "system")
            .rev()
            .take(30)
            .map(|m| CompactionSourceMsg {
                role: m.role.clone(),
                content: truncate_str(m.content.as_text().as_str(), 600),
            })
            .collect::<Vec<_>>();
        // 还原为正序（自旧到新），便于前端顺序展示
        let source_msgs: Vec<CompactionSourceMsg> = source_msgs.into_iter().rev().collect();

        // R1.3j: 在压缩开始前发送心跳事件，防止前端超时
        // 压缩过程（特别是 LLM 摘要压缩）可能需要较长时间，
        // 需要在压缩开始时重置前端的超时计时器
        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(
                "正在执行上下文压缩，请稍候...".to_string(),
            ))
            .await;

        // 先尝试 LLM 摘要压缩（语义保留更好）
        // compact_with_llm 返回 Ok(true)=真正走 LLM 语义摘要；Ok(false)=内部已降级到规则关键词压缩。
        // 两者都已在内部重建了压缩后的 builder 状态，故统一同步 compacted_messages，
        // 仅日志与 checkpoint（仅 LLM 摘要存在时保存）不同，避免重复压缩。
        let compact_model = self.model_name().to_string();
        // C3：压缩请求携带工具 schema（缓存对齐）。锁定的工具快照与主请求一致，
        // 使压缩请求与主请求共享「系统 + 工具 + 消息」完整前缀，命中输入缓存。
        let compact_tools = self.tool_definitions().await;
        let compact_tools_slice: Option<&[ToolDefinition]> = if compact_tools.is_empty() {
            None
        } else {
            Some(&compact_tools)
        };
        let llm_compact_success = match self
            .context
            .compact_with_llm(
                &self.messages,
                self.provider.as_ref(),
                &compact_model,
                directives,
                compact_tools_slice,
            )
            .await
        {
            Ok((true, llm_usage)) => {
                info!("LLM 摘要压缩成功，已用 LLM 语义摘要替换历史");
                // v1.0.392：压缩调用计入任务总结统计与用量账本
                if let Some(u) = llm_usage {
                    self.account_aux_usage(&u, &compact_model, "compaction");
                }
                // LLM 压缩成功，从 builder 中同步压缩后的消息
                let compacted = self.context.compacted_messages();
                if !compacted.is_empty() {
                    self.messages = compacted;
                }

                // 上下文记忆 Checkpoint：将 LLM 压缩摘要保存到 .sinocode/checkpoint.md
                // 对标 MiMo-Code 的 fireCheckpoints 机制，在压缩时持久化关键信息
                if let Some(ref cp_manager) = self.memory_checkpoint {
                    if let Some(summary) = self.context.compacted_summary.as_ref() {
                        let checkpoint_content = format!(
                            "# 会话检查点\n\n> 生成时间: {}\n\n{}\n",
                            chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
                            summary
                        );
                        if let Err(e) = cp_manager.save_checkpoint(&checkpoint_content) {
                            warn!("保存上下文记忆 checkpoint 失败: {}", e);
                        } else {
                            info!(
                                "已保存上下文记忆 checkpoint ({} 字符)",
                                checkpoint_content.len()
                            );
                        }
                    }
                }

                true
            }
            Ok((false, _llm_usage)) => {
                // LLM 未真正执行（无对话/调用失败降级），内部已重建为规则压缩结果
                warn!("LLM 摘要压缩未执行（降级为规则关键词压缩），同步其压缩结果");
                let compacted = self.context.compacted_messages();
                if !compacted.is_empty() {
                    self.messages = compacted;
                }
                false
            }
            Err(e) => {
                warn!("LLM 压缩调用失败，降级到规则压缩: {}", e);
                false
            }
        };

        if !llm_compact_success {
            // 降级到规则压缩
            let (compressed, compaction_result) = self.context.auto_compact(&self.messages);
            self.messages = compressed;
            saved_to_memory = compaction_result.saved_to_memory;
        }

        // v1.0.414：LLM 摘要 / 规则压缩 / 降级路径均已重建消息前缀，锚点统一失效
        self.invalidate_token_anchor();

        let messages_after = self.messages.len();

        // FIX(零删减压缩)：记录本次压缩是否真正减少了消息数。若压缩后消息数未减少
        // （LLM 摘要降级→规则压缩因 tool 配对失败/对话段已 ≤ keep_recent 而原样返回），
        // 说明已无可压缩空间。置位用于抑制下方触发点反复触发空转压缩——否则每导航回
        // BuildingPrompt 都会再次判超阈值→再次压缩→再次零删减→再次注入强制续行消息，
        // 表现为一次会话内反复出现"正在执行上下文压缩"提示、消息不断 +1 增长的死循环。
        self.state.compaction_no_reduction = messages_after >= messages_before;
        if self.state.compaction_no_reduction {
            warn!(
                "上下文压缩零删减（消息数 {} → {}），置位防空转；将由 4 层压缩管线做字符级裁剪",
                messages_before, messages_after
            );
        }

        // R28-FIX(压缩比观测，对标用户 20%~30% 目标)：压缩后确定保留段（任务目标 +
        // 进度摘要 + 摘要 + 最近消息）的 token 占比应维持在约 20%~30%，既不过度压缩
        // 丢失关键信息，也不保留过多失去压缩意义。此处记录日志供后续调参。
        if let Some(ref sum) = self.context.compacted_summary {
            if sum.trim().is_empty() || progress_summary_before.trim().is_empty() {
                warn!(
                    "压缩后摘要为空（compacted_summary 长度={}），将依赖强制续行提醒中的\
                     确定性子系统摘要保留任务上下文",
                    sum.trim().len()
                );
            }
        }
        debug!(
            "上下文压缩后 estimate tokens={}，压缩前消息数={} → 后={}",
            self.context.current_tokens(),
            messages_before,
            messages_after
        );

        // 如果有长期记忆管理器，将提取的重要信息保存
        if let Some(ref memory) = self.memory {
            if !saved_to_memory.is_empty() {
                match memory.add_decisions(saved_to_memory.clone()).await {
                    Ok(_) => {
                        info!("已保存 {} 条决策到长期记忆", saved_to_memory.len());
                    }
                    Err(e) => {
                        warn!("保存到长期记忆失败: {}", e);
                    }
                }
            }
        }

        let _ = self
            .event_tx
            .send(AgentStreamEvent::CompactionPerformed {
                messages_before,
                messages_after,
                summary: self.context.compacted_summary.clone(),
                source: source_msgs,
            })
            .await;

        // 追加压缩事件日志
        let messages_removed = messages_before.saturating_sub(messages_after);
        self.log_entry(LogEntry::Compaction {
            summary: format!(
                "上下文压缩: {} 条消息 → {} 条消息",
                messages_before, messages_after
            ),
            messages_removed,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

        // R10-DEEP-015: 发布 ContextCompacted 事件到 EventBus
        // （此前 publish_context_compacted 从未被调用，事件孤岛）
        let summary_len = self
            .context
            .compacted_summary
            .as_ref()
            .map(|s| s.len())
            .unwrap_or(0);
        if let Some(sid) = self.session_id.as_deref() {
            crate::event_bus::publish_context_compacted(sid, messages_removed, summary_len);
        }

        // R21-FIX-002: 压缩完成后，注入一个包含压缩摘要的强制继续执行提醒。
        // 之前的 forced_continue_msg 是固定文本，LLM 压缩后"失忆"忘了具体做了什么——
        // 比如忘了"还没执行 simulation 脚本"——导致只凭最后几条消息就判定任务完成。
        // 现在把 compacted_summary（LLM 自己写的"到目前为止的进展摘要"）直接嵌入提醒，
        // 让模型能回忆起挂起的工作。
        //
        // R28-FIX(关键根因)：`compacted_summary` 必须只来源于【本次压缩】。
        // - LLM 摘要成功：compact_with_llm 写入新摘要 → 采用；
        // - LLM 降级为规则压缩：compact() 也会写入新摘要 → 同样采用；
        // - 无对话消息：compact_with_llm 已显式置 None → 不会残留旧值。
        // 且每个新任务入口 clear_compaction_state 会清空从会话恢复带入的旧摘要。
        // 保证三者都绝不可能返回数小时前旧任务的摘要（此前无条件读取该字段，导致
        // 压缩后模型输出与任务无关的旧总结——用户报告的"压缩后立即结束任务"）。
        let compacted_summary_text = match self
            .context
            .compacted_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(s) => s.to_string(),
            None => progress_summary_before.clone(),
        };

        // R22-FIX: 在提醒中额外注入 (1) 压缩前原生捕获的原始任务目标，
        // (2) 确定性的进度摘要（含未完成任务/关键文件）。
        // LLM 摘要可能改写/弱化任务目标，而这两个来源是确定性的、不随模型波动，
        // 能保证压缩后模型仍能准确回忆"最初要做什么"，从而让最终总结与任务相关。
        let mut forced_continue_msg = String::new();
        if !original_task_goal.is_empty() {
            forced_continue_msg.push_str(&format!(
                "=== 原始用户任务目标 ===\n{}\n\n",
                original_task_goal
            ));
        }
        forced_continue_msg.push_str(&format!(
            r#"<system-reminder>
你的对话上下文刚刚被自动压缩（因为接近 Token 上限）。
上面的"原始用户任务目标"是你最初收到的完整任务，作为硬性目标必须继续完成、不得偏离。
压缩保留了以下摘要（这是你自己在上文写的，代表压缩前的完整进展）：

=== 压缩前进展摘要 ===
{}
=== 压缩前进展摘要（结束） ===

=== 系统确定性进度摘要 ===
{}

请根据以上"原始任务目标 + 压缩摘要 + 系统进度摘要 + 最近的工具结果"继续执行任务。
不要因为"看不到之前的完整对话"就认为任务已经完成。
特别注意：如果摘要、进度摘要或任务目标中提到了"待执行"、"计划执行"、"下一步"
或任何挂起的工作项，你必须先执行它们，不能跳过。
你最终的任务总结必须准确反映你本次为上述任务目标实际完成的工作，
不得输出与任务目标无关的通用结束语。
只有当你确认所有用户需求都已满足、所有代码修改都已验证成功后，才可以停止。
</system-reminder>"#,
            compacted_summary_text, progress_summary_before
        ));
        self.messages.push(ChatMessage::user(forced_continue_msg));

        // R21-FIX-003: 压缩后增加 3 次"额外容忍次数"——在此期间 should_continue 的
        // stop_reminder 检查被豁免，给 LLM 足够机会回忆起挂起任务并继续工作。
        // 这解决了"压缩后 LLM 返回纯文本总结 → stop_reminder 给 1 次自省机会 →
        // 第二次还是纯文本就 break"的问题。
        self.state.compaction_tolerance_remaining = 3;

        // 重置停止提醒标志，让 should_continue 逻辑可以再次生效
        self.stop_reminder_injected = false;

        // 压缩完成，回到 BuildingPrompt
        self.handle_event(AgentEvent::CompactionComplete).await?;
        Ok(())
    }
}
