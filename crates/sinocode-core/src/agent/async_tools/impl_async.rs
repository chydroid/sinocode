use super::*;

impl AgentLoop {
    /// 登记一个异步工具任务（后台任务已在调用方构造为 Future）。
    pub(crate) fn register_async_tool<F>(&mut self, meta: crate::async_tool::AsyncTaskMeta, fut: F)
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
    pub(crate) async fn poll_async_tools(&mut self) -> bool {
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
                self.notify_lifecycle_hook(HookEvent::SubagentStop, Some("run_subagents_parallel"))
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
    pub(crate) async fn wait_async_tools_at_settlement(
        &mut self,
        hard_cap: std::time::Duration,
    ) -> bool {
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
    pub(crate) async fn settle_all_async_tools(&mut self, reason: &str) {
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
    pub(crate) async fn apply_async_completion(
        &mut self,
        c: &crate::async_tool::AsyncToolCompletion,
    ) {
        use crate::async_tool::AsyncToolOutcome;

        let mut text = c.outcome.model_text();
        let duration_ms = c.outcome.elapsed_ms;

        // 异步工具没有 ToolExecutionResult，但结果回填同样要过 ToolResult
        // 钩子链：构造等价的精简视图，改写后的 content 用于消息回填、
        // store_result 与所有完成事件。
        //
        // 边界（见 docs/sdk.md §4）：这里只落地 content。success / error 是
        // 后台任务的运行时事实，驱动 complete_batch 批次收口、完成提醒文案
        // 与连续失败判断；异步结果也没有 details 落点（ToolExecuted.details
        // 恒为 None）。刻意不让插件把失败的后台任务改写成「成功」而误导
        // 模型的重派决策与审计记录——同步两条主循环则按完整白名单回写
        // exec_result。后台任务没有原始入参，args 传空对象（matcher 仍按
        // tool_name 生效）。
        if let Some(ref hook_manager) = self.state.hook_manager {
            let configured = hook_manager.read().await.tool_result_configured();
            if configured {
                let view = serde_json::json!({
                    "success": c.outcome.success,
                    "content": text.clone(),
                    "error": c.outcome.error.clone(),
                    "details": serde_json::Value::Null,
                });
                let folded = {
                    let hm = hook_manager.read().await;
                    hm.fold_tool_result(&c.tool_name, &serde_json::json!({}), view)
                        .await
                };
                if let Some(rewritten) = folded.get("content").and_then(|v| v.as_str()) {
                    text = rewritten.to_string();
                }
            }
        }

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
            sinocode_tools::tool_result_store::complete_batch(&c.call_id, c.outcome.success, &text);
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
                details: None,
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
    pub(crate) fn take_async_nudges(&mut self) -> Vec<String> {
        std::mem::take(&mut self.async_nudges)
    }

    /// 是否还有在飞的异步任务
    pub(crate) fn has_pending_async_tools(&self) -> bool {
        !self.async_tools.is_empty()
    }

    /// 是否有会阻塞「本轮收尾」的异步任务。
    ///
    /// 后台长期命令（登记为 blocking=false）不算：dev server 这类进程永不退出，
    /// 若等它，整轮任务就被卡死了。
    pub(crate) fn has_blocking_async_tools(&self) -> bool {
        self.async_tools.has_blocking()
    }

    /// 放弃全部在飞异步任务（取消/错误收尾时调用），结果以可读说明回填。
    pub(crate) async fn abandon_async_tools(&mut self, reason: &str) {
        if self.async_tools.is_empty() {
            return;
        }
        let done = self.async_tools.abandon_all(reason);
        for c in &done {
            self.apply_async_completion(c).await;
        }
        warn!("已放弃 {} 个在飞异步工具任务：{}", done.len(), reason);
    }
}
