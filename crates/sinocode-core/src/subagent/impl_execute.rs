// =============================================================================
// SinoCode Core - Subagent 单个/并行执行入口与并行调度核心
// =============================================================================

use super::*;

impl SubagentManager {
    /// 带子代理使用的模型路由器执行单个任务（推荐；鉴权与父会话一致）
    pub async fn execute_with_router(
        &self,
        config: SubagentConfig,
        task: String,
        router: Option<ModelRouter>,
    ) -> CoreResult<SubagentResult> {
        // v1.0.436：完成事件的补发已下沉到 `execute` 内部（成功/失败都发），
        // 本函数只负责路由覆写，不再重复上报。
        self.derive_with_router(router).execute(config, task).await
    }

    /// 带子代理使用的模型路由器并行执行多个任务（推荐）
    pub async fn execute_parallel_with_router(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
        router: Option<ModelRouter>,
    ) -> CoreResult<Vec<SubagentResult>> {
        self.execute_parallel_with_router_scoped(tasks, router, ParallelBatchScope::default())
            .await
    }

    /// 带作用域并行执行：分波调度用（跨波共享墙钟截止与进度口径）。
    pub async fn execute_parallel_with_router_scoped(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
        router: Option<ModelRouter>,
        scope: ParallelBatchScope,
    ) -> CoreResult<Vec<SubagentResult>> {
        self.derive_with_router(router)
            .execute_parallel_inner_scoped(tasks, scope)
            .await
    }

    /// 获取当前活跃子代理数量
    pub async fn active_count(&self) -> usize {
        self.active_agents.read().await.len()
    }

    /// 检查是否可以创建新的子代理（检查并行数限制）
    pub async fn can_create_agent(&self) -> bool {
        let active = self.active_agents.read().await;
        active.len() < self.max_concurrent()
    }

    /// 检查嵌套深度是否合法
    pub fn can_nest(&self, current_level: u32) -> bool {
        current_level < MAX_NESTING_DEPTH
    }

    /// 设置当前嵌套深度
    pub fn set_nesting_depth(&self, level: u32) {
        self.current_nesting_depth
            .store(level, std::sync::atomic::Ordering::Relaxed);
    }

    /// 获取当前嵌套深度
    pub fn get_nesting_depth(&self) -> u32 {
        self.current_nesting_depth
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 设置 Fork 模式使用的 worker 可执行文件路径。
    ///
    /// 未设置时，父进程会使用 `std::env::current_exe()` 推导当前 sinocode 可执行文件路径。
    pub fn with_worker_command(mut self, path: std::path::PathBuf) -> Self {
        self.worker_command = Some(path);
        self
    }

    /// 执行单个子代理
    ///
    /// 创建独立的对话历史（只有系统提示词 + 任务描述），
    /// 执行 Agent Loop 直到完成或达到限制。
    ///
    /// 会检查：
    /// 1. 活跃子代理数量是否超过最大并行数
    /// 2. 嵌套深度是否超过最大限制
    pub async fn execute(
        &self,
        config: SubagentConfig,
        task: String,
    ) -> CoreResult<SubagentResult> {
        // R7-BUG-005 修复：优先使用外部指定的 id（execute_parallel 预生成），
        // 否则内部生成。让 execute_parallel 能精准识别本批次启动的代理。
        let id = config
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        // 检查并行数限制
        {
            let agents = self.active_agents.read().await;
            let max_concurrent = self.max_concurrent();
            if agents.len() >= max_concurrent {
                return Err(CoreError::Internal(format!(
                    "已达到最大并行子代理数限制 ({})，无法创建新的子代理 [{}]",
                    max_concurrent, id
                )));
            }
        }

        // 检查嵌套深度限制
        if config.nesting_level >= MAX_NESTING_DEPTH {
            return Err(CoreError::Internal(format!(
                "已达到最大嵌套深度限制 ({})，无法创建嵌套子代理 [{}]（当前深度: {}）",
                MAX_NESTING_DEPTH, id, config.nesting_level
            )));
        }

        let start_time = std::time::Instant::now();

        // 内联模式注册父→子收件箱；Fork 是独立进程，没有活通道。
        if config.execution_mode == SubagentExecutionMode::Inline {
            self.register_inbox(&id);
        }

        info!(
            "子代理 [{}] ({}) 开始执行任务: {}，嵌套深度: {}",
            id, config.name, task, config.nesting_level
        );

        // 注册为活跃子代理（RAII 守卫：正常返回/报错/panic/task 被 abort
        // 四种路径都保证槽位回收，修复外层墙钟 drop future 后 Running 条目
        // 永久泄漏导致后续派发"已达到最大并行子代理数限制"的事故）
        let _active_guard = ActiveAgentGuard::register(
            self.active_agents.clone(),
            self.inboxes.clone(),
            self.inbox_receivers.clone(),
            ActiveSubagent {
                id: id.clone(),
                name: config.name.clone(),
                agent_type: config.agent_type.clone(),
                started_at: chrono::Utc::now(),
                status: SubagentStatus::Running,
                cancellation_token: config.cancellation_token.clone(),
                parent_id: config.parent_id.clone(),
                nesting_level: config.nesting_level,
            },
        )
        .await;

        // 执行子代理循环。
        // catch_unwind 兜底 panic；task 取消路径由 ActiveAgentGuard 的 Drop 兜底。
        let result = AssertUnwindSafe(self.run_agent_loop(&id, &config, &task))
            .catch_unwind()
            .await
            .map_err(|payload| {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "未知 panic".to_string());
                CoreError::Internal(format!("子代理 [{}] panic: {}", id, msg))
            })
            .and_then(|r| r);

        // 计算执行时间（_active_guard 在函数返回时自动回收槽位）
        let duration_ms = start_time.elapsed().as_millis() as u64;

        match result {
            Ok(outcome) => {
                let SubagentRunOutcome {
                    output,
                    input_tokens: input_tokens_used,
                    output_tokens: output_tokens_used,
                    iterations,
                    files_written,
                    write_failures,
                    abort_reason,
                    structured,
                } = outcome;
                let tokens_used = input_tokens_used.saturating_add(output_tokens_used);
                // v1.0.554：中断（推理超时/重试失败）路径带回了真实账本。
                // 失败仍然是失败，但已完成轮次的迭代数、token 与落盘文件必须
                // 如实上报——否则父代理看到「0 轮 / 0 token」会判定子代理
                // 什么都没做而整批重做，白烧一遍已经花掉的成本。
                if let Some(reason) = abort_reason {
                    error!("子代理 [{}] 执行失败: {}", id, reason);
                    let failed = SubagentResult {
                        id,
                        name: config.name,
                        agent_type: config.agent_type,
                        output: String::new(),
                        tokens_used,
                        input_tokens_used,
                        output_tokens_used,
                        iterations,
                        success: false,
                        error: Some(reason),
                        duration_ms,
                        files_written,
                        write_failures,
                        structured: None,
                    };
                    if let Some(cb) = self.progress_callback_ref() {
                        Self::emit_progress(Some(&cb), 0, &failed, 1, 1);
                    }
                    return Ok(failed);
                }
                // v1.0.327 兜底：任何路径返回的空白输出都不得标记成功，
                // 防止父代理收到"✅ 成功"却无任何发现（真实事故：3 个子代理空输出成功）
                if output.trim().is_empty() {
                    let msg = format!(
                        "子代理 [{}] 结束但未产出任何输出（迭代 {} 次），判定为失败而非成功",
                        id, iterations
                    );
                    error!("{}", msg);
                    return Ok(SubagentResult {
                        id,
                        name: config.name,
                        agent_type: config.agent_type,
                        output: String::new(),
                        tokens_used,
                        input_tokens_used,
                        output_tokens_used,
                        iterations,
                        success: false,
                        error: Some(msg),
                        duration_ms,
                        files_written,
                        write_failures,
                        structured: None,
                    });
                }
                info!(
                    "子代理 [{}] 完成，迭代 {} 次，耗时 {}ms，输出 {} 字符，实际落盘 {} 个文件{}",
                    id,
                    iterations,
                    duration_ms,
                    output.chars().count(),
                    files_written.len(),
                    if write_failures > 0 {
                        format!("，写操作失败 {} 次", write_failures)
                    } else {
                        String::new()
                    }
                );
                let result = SubagentResult {
                    id: id.clone(),
                    name: config.name,
                    agent_type: config.agent_type,
                    output,
                    tokens_used,
                    input_tokens_used,
                    output_tokens_used,
                    iterations,
                    success: true,
                    error: None,
                    duration_ms,
                    files_written,
                    write_failures,
                    structured,
                };
                // v1.0.425 P6：单个子代理的完整结论**独立落盘**，
                // 以子代理自身 id 为键（UUID，与父层 tool_call_id 不冲突）。
                //
                // 解决「整批拼成一条大消息 → 超预算被整体砍」：
                // 聚合消息此后只承载摘要与取回索引，每条结论都可通过
                // `read_tool_result(<子代理 id>)` 单独取回，永不丢失。
                //
                // 落盘早于uri 注册，保证即便注册失败结论也已保住。
                sinocode_tools::tool_result_store::store_result(&id, &result.output);
                // v1.0.425 P6 复查修复：**必须登记保护**。
                // 上下文重建时 retain_only 只保留消息里出现过的 tool_call_id，
                // 而本条以子代理 UUID 为键、永不在其中 → 会被静默删除，
                // read_tool_result 返回 None，主代理会误以为结论不存在而重派重查
                // （已落盘的 token 产出凭空蒸发且无任何报错）。
                sinocode_tools::tool_result_store::protect_ids(std::slice::from_ref(&id));
                // 注册到 URI 解析器，支持 agent://<id> 读取
                if let Ok(json_val) = serde_json::to_value(&result) {
                    sinocode_tools::uri_resolver::register_agent_result_async(&id, json_val).await;
                }
                // v1.0.436 P0：单任务路径此前**不发**完成事件
                // （`emit_progress` 只在 `execute_parallel_inner` 的收集循环里调用），
                // 导致 `task` 工具派出的子代理在 UI 上永远只有「正在做什么」，
                // 没有最终成败与原因。失败分支在下方已补发，故只处理成功，
                // 避免重复上报。
                if let Some(cb) = self.progress_callback_ref() {
                    Self::emit_progress(Some(&cb), 0, &result, 1, 1);
                }
                Ok(result)
            }
            Err(e) => {
                error!("子代理 [{}] 执行失败: {}", id, e);
                let failed = SubagentResult {
                    id,
                    name: config.name,
                    agent_type: config.agent_type,
                    output: String::new(),
                    tokens_used: 0,
                    input_tokens_used: 0,
                    output_tokens_used: 0,
                    iterations: 0,
                    success: false,
                    error: Some(e.to_string()),
                    duration_ms,
                    // 失败路径无落盘账本可言
                    files_written: Vec::new(),
                    write_failures: 0,
                    structured: None,
                };
                // v1.0.436 P1：失败也必须上报完成事件，否则 UI 上只有
                // 「已中断」而没有原因（`task` 工具的失败路径同样经过这里）。
                if let Some(cb) = self.progress_callback_ref() {
                    Self::emit_progress(Some(&cb), 0, &failed, 1, 1);
                }
                Ok(failed)
            }
        }
    }

    /// 并行执行多个子代理（使用管理器自身路由器；新代码请用 execute_parallel_with_router）
    pub async fn execute_parallel(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
    ) -> CoreResult<Vec<SubagentResult>> {
        self.execute_parallel_inner_scoped(tasks, ParallelBatchScope::default())
            .await
    }

    /// 并行执行的内部实现（在已确定路由器的 self 上运行）
    ///
    /// 仅测试使用：生产路径一律走 [`Self::execute_parallel_inner_scoped`]，
    /// 以便分波调度传入跨波截止时刻。
    #[cfg(test)]
    pub(super) async fn execute_parallel_inner(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
    ) -> CoreResult<Vec<SubagentResult>> {
        self.execute_parallel_inner_scoped(tasks, ParallelBatchScope::default())
            .await
    }

    /// 批墙钟中止占位符的文案（纯函数，便于自测）。
    ///
    /// `settled` / `kept_success` 必须由调用方在插入占位符**之前**取值：
    /// 此前这里直接吃 `collected.len()`，而占位符正在同一个循环里逐条插入，
    /// 于是中止任务把自己也算成「已完成」，0 成功时也能印出「同批 3 个已完成…已保留」。
    pub(super) fn wall_abort_message(
        batch_wall: std::time::Duration,
        settled: usize,
        kept_success: usize,
        total: usize,
    ) -> String {
        format!(
            "子代理批次墙钟超时（{:.1}s）：本批整体已达时间上限，该任务被中止。\
             被中止任务的账本随其 future 一起丢弃，本结果中的 0 不代表真实用量。\
             本批中止前已收口 {settled} 个（成功 {kept_success}、失败 {}），其余 {} 个被中止；\
             请缩小任务范围（只读 explore 单次聚焦一个目录/主题）后在下一轮重新派发",
            batch_wall.as_secs_f64(),
            settled - kept_success,
            total - settled
        )
    }

    /// 构造一个「未产出」的失败子代理结果（join 失败/执行错误等占位用）。
    ///
    /// v1.0.670：失败原因统一过 [`enrich_failure_reason`]，把「限流/超时/鉴权/参数」
    /// 这类可恢复失败标成 `[分类]` 并附上可执行的下一步。此前父代理只看到
    /// 「推理超时/无响应」，于是原样整批重派、再次限流（2026-12-17 会话实证）。
    pub(super) fn make_failed_subagent(name: String, err: String) -> SubagentResult {
        let mut failed = SubagentResult {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            agent_type: SubagentType::General,
            output: String::new(),
            tokens_used: 0,
            input_tokens_used: 0,
            output_tokens_used: 0,
            iterations: 0,
            success: false,
            error: Some(err),
            duration_ms: 0,
            files_written: Vec::new(),
            write_failures: 0,
            structured: None,
        };
        if let Some(raw) = failed.error.clone() {
            failed.error = Some(enrich_failure_reason(&raw));
        }
        failed
    }

    /// 为指定配置合成「未执行」失败结果：沿用预生成的 id，保证父层按 id 对账。
    fn make_failed_for_config(config: &SubagentConfig, err: String) -> SubagentResult {
        let mut failed = Self::make_failed_subagent(config.name.clone(), err);
        if let Some(id) = &config.id {
            failed.id = id.clone();
        }
        failed
    }

    /// 并行执行的内部实现（在已确定路由器的 self 上运行），带批次作用域
    ///
    /// 使用 tokio::task::JoinSet 并行启动多个子代理。
    /// 每个子代理在独立的 tokio task 中运行，任何一个失败不影响其他。
    ///
    /// 会检查：
    /// 1. 活跃子代理数量是否超过最大并行数
    /// 2. 嵌套深度是否超过最大限制
    /// 3. 任务数量是否超过可用的并发槽位
    ///
    /// `scope` 用于分波调度：跨波共享墙钟截止与进度分母（见 [`ParallelBatchScope`]）。
    pub(super) async fn execute_parallel_inner_scoped(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
        scope: ParallelBatchScope,
    ) -> CoreResult<Vec<SubagentResult>> {
        // 检查嵌套深度限制
        for (config, _) in &tasks {
            if config.nesting_level >= MAX_NESTING_DEPTH {
                return Err(CoreError::Internal(format!(
                    "已达到最大嵌套深度限制 ({})，无法创建嵌套子代理（请求深度: {}）",
                    MAX_NESTING_DEPTH, config.nesting_level
                )));
            }
        }

        // v1.0.425 P3：批次开始时按**当前**性能档位刷新并发度。
        //
        // 档位是进程全局、显式设置的（`perf::set_tier`；§10.7 已删除从未接线
        // 的自动采样链）——没有定时器驱动它变化，这里仍每批重算的原因是
        // 成本极低（一次全局读），且未来任何显式入口改档位后无需记住
        // 「哪里缓存了并发度」。
        self.refresh_concurrency_from_perf_tier();

        // 检查并行数限制，计算可用槽位
        let max_concurrent = self.max_concurrent();
        let available_slots = {
            let agents = self.active_agents.read().await;
            max_concurrent.saturating_sub(agents.len())
        };

        if available_slots == 0 {
            return Err(CoreError::Internal(format!(
                "已达到最大并行子代理数限制 ({})，无法创建新的子代理",
                max_concurrent
            )));
        }

        // v1.0.345 修复：请求任务数必须 ≤ 可用槽位，否则直接返回错误让主代理分批，
        // 不再静默丢弃超额任务。此前 `take(actual_tasks)` 截断会导致模型以为 5 个都派出去了，
        // 实际只跑了 2 个、其余 3 个无任何报错被丢弃——典型的 silent failure。
        //
        // v1.0.425 P4：此处按**实际空闲槽位**判定（而非固定 4/8/12），
        // 因此 Ultra 档天然支持动态补位——同一批次跑完后立即再派，
        // 只要还有空槽就会接受，无需等待全部清空。
        let total = tasks.len();
        if total > available_slots {
            // v1.0.434：超额不再直接报错，改为**自动分批**跑完再合并返回。
            //
            // 原实现（v1.0.345 起）是整条 reject，把「请你分批」的决定权丢回模型：
            // 2026-10-05 22:47:08 实测模型派了 5 个（并发上限 4）被立刻拒绝，
            // 白白浪费一次工具调用 + 一轮迭代才在 19 秒后重试成 4 个。
            // 模型本来就只想「多派一点」，我们顺手帮它切开即可——
            // 分批的语义（顺序、墙钟、结果顺序）与手派完全一致。
            //
            // 折上限 AUTO_SPLIT_MAX_BATCHES：自动分批是「替模型兜底」而非代劳，
            // 派 30 个子代理时切成 8 批串行会远超批墙钟，不如让模型自己拆。
            let batches = total.div_ceil(available_slots);
            if batches > AUTO_SPLIT_MAX_BATCHES {
                return Err(CoreError::Internal(format!(
                    "请求 {} 个子代理但当前只有 {} 个可用槽位（并发上限 {}），\
                     且已超过自动分批上限 {} 批，请自行分批执行：每次最多派 {} 个。",
                    total, available_slots, max_concurrent, AUTO_SPLIT_MAX_BATCHES, available_slots,
                )));
            }
            let mut all: Vec<SubagentResult> = Vec::with_capacity(total);
            // 进度分母：外层给了「整批」口径就用它，否则用本次任务数
            let progress_total = if scope.progress_total > 0 {
                scope.progress_total
            } else {
                total
            };
            let mut rest = tasks;
            let mut batch_no = 0usize;
            while !rest.is_empty() {
                batch_no += 1;
                // 总预算耗尽就不要再启动新批：否则「3 批 × 3600s」会把外层异步
                // 等待顶穿，连已完成结果都拿不回来。剩余任务显式收口为失败。
                //
                // 注意：必须在取出本批 chunk **之前**判断。此前先 `drain(..take)`
                // 再判断，只把还在 rest 里的任务收口，被取出的 chunk 被直接丢弃——
                // 已过截止时刻 + 自动分批（可用槽位 < 任务数）时返回数组短于任务数，
                // 父层按索引对账会错位并把缺失槽位当成已完成（v1.0.507 同类缺陷）。
                if scope
                    .deadline
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                {
                    for (config, _) in rest.drain(..) {
                        all.push(Self::make_failed_for_config(
                            &config,
                            "子代理整批总预算已耗尽，该任务未启动".to_string(),
                        ));
                    }
                    break;
                }
                let take = available_slots.min(rest.len());
                let chunk: Vec<(SubagentConfig, String)> = rest.drain(..take).collect();
                info!(
                    "子代理自动分批：第 {}/{} 批，派发 {} 个（剩余 {} 个）",
                    batch_no,
                    batches,
                    chunk.len(),
                    chunk.len()
                );
                // Box::pin 递归是 E0733（async fn 不允许递归）的标准解法：
                // 每批的 future 尺寸在同一处固定下来，编译器不再需要推算无限递归类型。
                //
                // 子批沿用同一个截止时刻（不是重新计 3600s），并把进度起点前移，
                // 让整批进度单调推进。
                let child_scope = ParallelBatchScope {
                    deadline: scope.deadline,
                    progress_offset: scope.progress_offset + all.len(),
                    progress_total,
                };
                let mut batch_results =
                    Box::pin(self.execute_parallel_inner_scoped(chunk, child_scope)).await?;
                all.append(&mut batch_results);
                // 批墙钟是「单批」预算，自动分批要守住总账：
                // 否则 3 批 × 3600s 会顶穿整批共享截止与父工具阶段预算。
                if batch_no >= AUTO_SPLIT_MAX_BATCHES {
                    break;
                }
            }
            return Ok(all);
        }

        let mut join_set = tokio::task::JoinSet::new();

        // R7-BUG-005 修复：预生成本批次每个子代理的 id，写入 config.id，
        // 清理僵尸时只处理这些 id，避免误伤其他并发批次的 Running 代理。
        //
        // v1.0.462：config.id 可能已被父层（agent/ 批次进度登记）预生成，
        // 此时必须沿用 —— 父层用同一批 id 登记「批次 → 子代理」的查询通道，
        // 若在这里另生成新 id，进度回调里的 result.id 将与登记项对不上。
        let tasks: Vec<(SubagentConfig, String)> = tasks
            .into_iter()
            .take(total)
            .map(|(mut config, task)| {
                if config.id.is_none() {
                    config.id = Some(uuid::Uuid::new_v4().to_string());
                }
                (config, task)
            })
            .collect();
        let batch_ids: std::collections::HashSet<String> = tasks
            .iter()
            .filter_map(|(config, _)| config.id.clone())
            .collect();

        // v1.0.393：提交顺序索引 → (id, 名称)。JoinSet 按完成顺序返回，
        // 此前 results 也按完成顺序 push，父代理汇总文案里的「任务 #1/#2…」
        // 会与实际任务错位；墙钟超时补位时同样需要按索引找到未完成项。
        let task_meta: Vec<(String, String)> = tasks
            .iter()
            .map(|(config, _)| (config.id.clone().unwrap_or_default(), config.name.clone()))
            .collect();

        info!(
            "并行启动 {} 个子代理（可用槽位: {}）",
            total, available_slots
        );

        for (seq, (config, task)) in tasks.into_iter().enumerate() {
            // 克隆 Arc 引用，每个子代理共享同一个 provider 和 executor
            let provider = self.provider.clone();
            // v1.0.325：路由器一并下发，保证子代理与父会话相同的鉴权/模型解析
            let router = self.router.clone();
            let executor = self.executor.clone();
            let active_agents = self.active_agents.clone();
            let default_provider = self.default_provider.clone();
            let default_model = self.default_model.clone();
            let blackboard = self.blackboard.clone();
            // 修复：传递原 manager 的 worker_command，避免并行执行时
            // 回退到 current_exe() 推导路径导致 Fork 模式启动失败
            let worker_command = self.worker_command.clone();
            let max_concurrent = self.max_concurrent.clone();
            let current_nesting_depth = self.current_nesting_depth.clone();
            // v1.0.425 P2/P5：**下传**父层回调，让每个 worker 实时上报自己的
            // 完成事件（on_progress）与逐轮进度（on_step）。
            //
            // 注意与「防重复上报」的取舍：worker 内部的 manager 若再派子代理，
            // 会继承同一回调导致层级错乱。但 `readonly_subagent_toolset()` /
            // `general_subagent_toolset()` **都不含 run_subagents_parallel**，
            // 且 MAX_NESTING_DEPTH=3 已阻断深层嵌套，worker 实际无法再派子代理，
            // 故下传是安全的——若将来放开该限制，须在此重新改为 None。
            //
            // v1.0.436 P2：**不再**把 progress_callback 下传给 worker。
            // worker 调的是 `execute`（内部会发 1/1 完成事件），若下传则每个
            // 子代理发两次（worker 的 1/1 + 收集循环的 k/N），进度会显示成
            // 4/3 之类的错乱值。批量的完成事件一律由收集循环按全批口径发出。
            // step 回调仍下传：worker 要靠它实时汇报「正在做什么」。
            let step_callback = self.step_callback_ref();
            // P5：共享计数器必须在**循环外**克隆一次——直接写 `self.batch_completed.clone()`
            // 会让 `self` 的引用逃出`tokio::spawn` 要求的 `'static` 边界
            // （error[E0521]: borrowed data escapes outside of method）
            let batch_completed = self.batch_completed.clone();
            // v1.0.434：先克隆出 Arc 再进 `async move` 闭包——在闭包里访问
            // `self.inference_timeouts` 会让 `&self` 的借用逃出方法体
            // （error[E0521]: borrowed data escapes outside of method）。
            let inference_timeouts = self.inference_timeouts.clone();
            let inboxes = self.inboxes.clone();
            let inbox_receivers = self.inbox_receivers.clone();
            // 继承父管理器的缓存路由键：进程内并行 worker 与父会话共享网关缓存区，
            // 子代理每轮推理不再冷启动。Fork 进程隔离路径另设为 None。
            let parent_cache_key = self.prompt_cache_key();

            join_set.spawn(async move {
                // 在每个 tokio task 中创建独立的 SubagentManager
                // 所有子代理共享同一个 blackboard 实例
                let manager = SubagentManager {
                    provider,
                    router,
                    executor,
                    active_agents,
                    inboxes,
                    inbox_receivers,
                    default_provider,
                    default_model,
                    blackboard,
                    worker_command,
                    max_concurrent,
                    current_nesting_depth,
                    // v1.0.436 P2：批量路径**不**让 worker 自行发完成事件。
                    // worker 调的是 `execute`（内部会发 1/1 完成事件），若不置空，
                    // 每个子代理会发两次：一次「1/1」来自 worker、一次「k/N」来自
                    // 下方收集循环 —— 计数与列表都会错乱（进度显示 4/3 之类）。
                    // 批量的完成事件一律由收集循环按全批口径统一发出。
                    // 步骤回调（step）保留：worker 要靠它实时汇报「在干什么」。
                    progress_callback: std::sync::RwLock::new(None),
                    step_callback: std::sync::RwLock::new(step_callback),
                    // P5：共享同一计数器，worker 上报的"已完成数"才是全批口径
                    batch_completed,
                    // v1.0.434：共享限流证据，worker 超时能直接降自己这一批的并发
                    inference_timeouts,
                    // 继承父管理器的缓存路由键，使子代理与父会话共享网关缓存区。
                    prompt_cache_key: std::sync::RwLock::new(parent_cache_key),
                };
                let outcome = manager.execute(config, task).await;
                (seq, outcome)
            });
        }

        // v1.0.393：批级墙钟。本批最多运行 SUBAGENT_BATCH_WALL_SECS（必须显著
        // 小于父会话工具阶段外层兜底 TOOL_PHASE_WALL_SECS=8h10m）：
        // 2026-09-26 真实事故中模型把 4 个审查区域拆成 4 次 run_subagents_parallel
        // 串行调用，每个 worker 撞推理超时 ~480s，第 4 批把整个工具阶段拖过 1800s
        // 外层硬闸——future 被整体丢弃，前 3 批已完成的结果因 Phase 3 未执行全部
        // 归零。批级墙钟触发时只中止**本批**未完成 worker，已完成 worker 的结果
        // 原样保留，父代理至少能拿到部分产出。
        //
        // v1.0.507：外层给了整批截止时刻（分波调度）时，本批只能用**剩余**预算，
        // 且不超过单批上限——否则每波各自重建批墙钟会线性叠加、顶穿外层等待。
        let batch_start = std::time::Instant::now();
        let batch_wall = match scope.deadline {
            Some(deadline) => deadline
                .saturating_duration_since(batch_start)
                .min(std::time::Duration::from_secs(SUBAGENT_BATCH_WALL_SECS)),
            None => std::time::Duration::from_secs(SUBAGENT_BATCH_WALL_SECS),
        };
        let batch_wall_secs = batch_wall.as_secs();
        // 进度口径：分母取整批任务数，起点接续前序波次（避免 3/3 → 1/2 回退）
        let progress_total = if scope.progress_total > 0 {
            scope.progress_total
        } else {
            total
        };
        // seq → 结果；最后按 seq 升序还原提交顺序
        let mut collected: std::collections::HashMap<usize, SubagentResult> =
            std::collections::HashMap::with_capacity(total);
        let mut join_error_count = 0usize;
        let mut batch_timed_out = false;
        // v1.0.425 P5：批次起点重置已完成计数（新批次复用同一 manager 时必须清零）
        self.batch_completed
            .store(0, std::sync::atomic::Ordering::Relaxed);
        // v1.0.436：回调改为内部可变后，这里取一次快照供收集循环使用，
        // 避免每收到一个结果就抢锁。
        let progress_cb = self.progress_callback_ref();

        while collected.len() < total {
            let remaining = batch_wall.saturating_sub(batch_start.elapsed());
            if remaining.is_zero() {
                batch_timed_out = true;
                break;
            }
            match tokio::time::timeout(remaining, join_set.join_next()).await {
                Ok(Some(join_result)) => match join_result {
                    Ok((seq, Ok(result))) => {
                        // v1.0.425 P2：完成即上报，不等全批收齐
                        // P5：先推进共享计数，再派发事件（计数口径全批统一）
                        self.bump_batch_completed();
                        Self::emit_progress(
                            progress_cb.as_ref(),
                            seq,
                            &result,
                            progress_total,
                            scope.progress_offset + collected.len() + 1,
                        );
                        collected.insert(seq, result);
                    }
                    Ok((seq, Err(e))) => {
                        warn!("子代理执行出错(seq={}): {}", seq, e);
                        // 沿用提交时的预生成 id，父层按 id 对账不会错位
                        let (id, name) = task_meta.get(seq).cloned().unwrap_or_else(|| {
                            (uuid::Uuid::new_v4().to_string(), "unknown".to_string())
                        });
                        let mut failed = Self::make_failed_subagent(name, e.to_string());
                        failed.id = id;
                        self.bump_batch_completed();
                        Self::emit_progress(
                            progress_cb.as_ref(),
                            seq,
                            &failed,
                            progress_total,
                            scope.progress_offset + collected.len() + 1,
                        );
                        collected.insert(seq, failed);
                    }
                    Err(join_err) => {
                        // panic/cancel 时 JoinHandle 不返回闭包值，无法知道 seq，
                        // 占位到第一个空缺槽位，名称按 meta 回填。
                        join_error_count += 1;
                        error!("子代理任务 join 失败: {}", join_err);
                        if let Some(seq) = (0..total).find(|i| !collected.contains_key(i)) {
                            let (id, name) = task_meta.get(seq).cloned().unwrap_or_else(|| {
                                (uuid::Uuid::new_v4().to_string(), "unknown".to_string())
                            });
                            let mut failed = Self::make_failed_subagent(
                                name,
                                format!("任务 join 失败: {}", join_err),
                            );
                            failed.id = id;
                            self.bump_batch_completed();
                            Self::emit_progress(
                                progress_cb.as_ref(),
                                seq,
                                &failed,
                                progress_total,
                                scope.progress_offset + collected.len() + 1,
                            );
                            collected.insert(seq, failed);
                        }
                    }
                },
                Ok(None) => break, // JoinSet 已排空
                Err(_) => {
                    batch_timed_out = true;
                    break;
                }
            }
        }

        if batch_timed_out {
            // v1.0.556：口径必须在插入占位符**之前**取。此前这里印的是 collected.len()，
            // 而占位符正在同一个循环里逐条 insert，于是中止任务把自己也算进「已完成」，
            // 返回失败结果的 worker 也算——0 成功时仍能印出「同批 3 个已完成…已保留」，
            // 属于主动误导主代理。
            let kept_success = collected.values().filter(|r| r.success).count();
            let settled = collected.len();
            warn!(
                "并行子代理批次墙钟 {}s 到点：已收口 {}/{}（其中成功 {}），中止其余任务并保留已返回结果",
                batch_wall_secs, settled, total, kept_success
            );
            // abort 全部未完成 task 并等待取消落地（worker 的 ActiveAgentGuard
            // 在 drop 时回收槽位，不依赖外层兜底清理）
            join_set.shutdown().await;
            for seq in 0..total {
                if collected.contains_key(&seq) {
                    continue;
                }
                let (id, name) = task_meta
                    .get(seq)
                    .cloned()
                    .unwrap_or_else(|| (uuid::Uuid::new_v4().to_string(), "unknown".to_string()));
                collected.insert(
                    seq,
                    SubagentResult {
                        id,
                        name,
                        agent_type: SubagentType::General,
                        output: String::new(),
                        tokens_used: 0,
                        input_tokens_used: 0,
                        output_tokens_used: 0,
                        iterations: 0,
                        success: false,
                        error: Some(Self::wall_abort_message(
                            batch_wall,
                            settled,
                            kept_success,
                            total,
                        )),
                        duration_ms: batch_start.elapsed().as_millis() as u64,
                        // 墙钟超时中止，未走完循环，无落盘账本可采信
                        files_written: Vec::new(),
                        write_failures: 0,
                        structured: None,
                    },
                );
            }
        }

        // 纵深防御：join 失败、JoinSet 提前排空等异常路径都可能少收槽位。
        // 返回值长度必须恒等于 total——否则父层按索引对账会错位，
        // 并把「没收到结果」的槽位当成已完成而不再收口（v1.0.507）。
        for seq in 0..total {
            if collected.contains_key(&seq) {
                continue;
            }
            let (id, name) = task_meta
                .get(seq)
                .cloned()
                .unwrap_or_else(|| (uuid::Uuid::new_v4().to_string(), "unknown".to_string()));
            let mut failed = Self::make_failed_subagent(
                name,
                "子代理未返回结果（批次提前结束），已按失败收口".to_string(),
            );
            failed.id = id;
            collected.insert(seq, failed);
        }

        // 按提交顺序还原结果，保证父代理汇总文案「任务 #N」与 tasks[N] 一一对应
        let mut results: Vec<SubagentResult> = Vec::with_capacity(total);
        for seq in 0..total {
            if let Some(r) = collected.remove(&seq) {
                results.push(r);
            }
        }

        // v1.0.434：批级限流统计——识别「哪些 worker 是因推理超时死的」。
        //
        // v1.0.556：这里不再调用 note_inference_timeout()。worker 的派生 manager
        // 与本批共享同一个 inference_timeouts（见 spawn 前那次 clone），循环内每次
        // 超时已经计过一次证据；再按错误文案关键词重数一遍会让 4 个 worker 超时变成
        // +8，而 RATE_LIMIT_STREAK 的口径是「连续 N 次」，并发收缩直接快一倍。
        // 关键词扫描保留，只用于日志与「干净批次清零」的判断。
        //
        // 墙钟超时被 abort 的 worker 错误文案不含「推理超时」关键词（是批次中止而非
        // 单 worker 推理超时），因此不会被当成限流证据；它们的时间损失由批墙钟本身兜住。
        let timeout_failures = results
            .iter()
            .filter(|r| !r.success)
            .filter(|r| {
                let e = r.error.as_deref().unwrap_or("");
                e.contains("推理超时") || e.contains("无响应")
            })
            .count();
        if timeout_failures > 0 {
            warn!(
                "本批 {} 个子代理因推理超时失败（证据已在循环内累计），后续批次并发将自动收缩（当前上限 {}）",
                timeout_failures,
                self.max_concurrent()
            );
        } else if results.iter().any(|r| r.success) {
            // 全批无超时失败且有产出：清掉落限流证据，避免偶发抖动被永久惩罚
            self.reset_inference_timeouts();
        }

        // 最终清理（纵深防御）：ActiveAgentGuard 已在 worker 退出/取消时回收槽位，
        // 正常路径这里不会发现僵尸；仅当 guard 因运行时句柄获取失败无法回收时兜底。
        // R7-BUG-005：只处理本批次启动的代理（batch_ids），
        // 避免误伤其他并发 execute_parallel 批次仍在运行的代理。
        {
            let mut agents = self.active_agents.write().await;
            let mut zombie_count = 0usize;
            for agent in agents.iter_mut() {
                // 仅处理本批次的代理
                if batch_ids.contains(&agent.id) && agent.status == SubagentStatus::Running {
                    agent.status = SubagentStatus::Failed;
                    zombie_count += 1;
                }
            }
            if zombie_count > 0 || join_error_count > 0 {
                warn!(
                    "并行批次收尾：join 错误 {} 个，兜底清理僵尸子代理 {} 个",
                    join_error_count, zombie_count
                );
            }
            // 移除本批次中所有非 Running 代理（Completed/Failed/Cancelled）
            agents.retain(|a| {
                // 保留其他批次的代理（不在 batch_ids 中）
                if !batch_ids.contains(&a.id) {
                    return true;
                }
                // 本批次代理：仅保留 Running 状态（理论上不应有，因为上面已全部标记 Failed）
                a.status == SubagentStatus::Running
            });
        }

        info!("并行子代理执行完成，共 {} 个结果", results.len());
        Ok(results)
    }
}
