// =============================================================================
// SinoCode Core - Subagent 构造、配置、回调与进度事件
// =============================================================================

use super::*;

impl SubagentManager {
    /// 创建子代理管理器
    pub fn new(provider: Arc<dyn ModelProvider>, executor: Arc<ToolExecutor>) -> Self {
        let default_model = provider.default_model().to_string();
        // BUG-024 修复：使用 as_str() 替代 {:?}，避免 Debug 格式随枚举重命名而变化
        let default_provider = provider.provider_type().as_str().to_string();
        Self {
            provider,
            router: None,
            executor,
            active_agents: Arc::new(tokio::sync::RwLock::new(Vec::new())),
            inboxes: Arc::new(std::sync::Mutex::new(HashMap::new())),
            inbox_receivers: Arc::new(std::sync::Mutex::new(HashMap::new())),
            default_provider,
            default_model,
            blackboard: Arc::new(SharedBlackboard::new()),
            worker_command: None,
            // v1.0.425：默认取 EffortLevel::Normal 的基线（= 4），与v1.0.424
            // 的实际上限一致 —— 避免在未显式设置 effort 时就放大到天花板。
            // 真正的动态值由 `apply_effort_policy` / `set_agent_effort_level` 写入。
            max_concurrent: Arc::new(std::sync::atomic::AtomicUsize::new(
                base_parallel_by_effort(sinocode_models::effort::EffortLevel::default()),
            )),
            current_nesting_depth: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            progress_callback: std::sync::RwLock::new(None),
            step_callback: std::sync::RwLock::new(None),
            batch_completed: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            inference_timeouts: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            prompt_cache_key: std::sync::RwLock::new(None),
        }
    }

    /// 附带模型路由器创建子代理管理器（推荐路径：鉴权/模型解析与父会话一致）
    pub fn with_router(
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
        router: ModelRouter,
    ) -> Self {
        let mut manager = Self::new(provider, executor);
        manager.router = Some(router);
        manager
    }

    /// 设置最大并发子代理数
    pub fn with_max_concurrent(self, max: usize) -> Self {
        self.max_concurrent.store(
            max.clamp(1, MAX_CONCURRENT_AGENTS),
            std::sync::atomic::Ordering::Relaxed,
        );
        self
    }

    /// v1.0.410：运行时调整最大并发子代理数（供 GUI 按 agent_effort_level 热切换）。
    /// 取 `&self`，故在 `Arc<SubagentManager>` 上可直接调用；
    /// 仍受兜底天花板 [`MAX_CONCURRENT_AGENTS`] 约束，0 会被抬到 1。
    pub fn set_max_concurrent(&self, max: usize) {
        self.max_concurrent.store(
            max.clamp(1, MAX_CONCURRENT_AGENTS),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// v1.0.425：按 effort 等级 × 性能档位设定并发度（接线入口）。
    ///
    /// 此前 GUI 改`agent_effort_level` 后并发度毫无变化——因为
    /// `EffortLevel::max_parallel_subagents()` 从未被调用过，实际值被
    /// `.clamp(1, 4)` 钉死在 4。现在这条链路真正生效：切到「高级」并发度变8，
    /// 「超级」变 12，系统吃力时自动降级。
    pub fn apply_effort_policy(
        &self,
        effort: sinocode_models::effort::EffortLevel,
        tier: Option<crate::perf::PerformanceTier>,
    ) -> usize {
        let resolved = resolve_parallel_concurrency(effort, tier);
        self.max_concurrent
            .store(resolved, std::sync::atomic::Ordering::Relaxed);
        resolved
    }

    /// 当前最大并发子代理数
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 派生一个共享全部运行时句柄（executor/活跃表/黑板/令牌深度）、但替换路由器的
    /// 管理器副本。子代理按调用（父 AgentLoop 传入其会话路由器）使用，确保鉴权一致。
    pub(super) fn derive_with_router(&self, router_override: Option<ModelRouter>) -> Self {
        SubagentManager {
            provider: self.provider.clone(),
            router: router_override.or_else(|| self.router.clone()),
            executor: self.executor.clone(),
            active_agents: self.active_agents.clone(),
            inboxes: self.inboxes.clone(),
            inbox_receivers: self.inbox_receivers.clone(),
            default_provider: self.default_provider.clone(),
            default_model: self.default_model.clone(),
            blackboard: self.blackboard.clone(),
            worker_command: self.worker_command.clone(),
            max_concurrent: self.max_concurrent.clone(),
            current_nesting_depth: self.current_nesting_depth.clone(),
            // v1.0.436：回调改为内部可变后，derive 副本与原 manager 各持一把锁。
            // 执行用的正是这个副本，故在副本上写的回调必然生效；
            // 同时克隆一份到副本，保证父 manager 后续再派生时仍带着回调。
            progress_callback: std::sync::RwLock::new(
                self.progress_callback.read().ok().and_then(|g| g.clone()),
            ),
            step_callback: std::sync::RwLock::new(
                self.step_callback.read().ok().and_then(|g| g.clone()),
            ),
            batch_completed: self.batch_completed.clone(),
            inference_timeouts: self.inference_timeouts.clone(),
            prompt_cache_key: std::sync::RwLock::new(
                self.prompt_cache_key.read().ok().and_then(|g| g.clone()),
            ),
        }
    }

    /// 设置父会话缓存路由键：子代理推理请求将携带此键，与父会话共享网关缓存区。
    /// 在派发子代理之前调用；每批派发前刷新为当前父会话的键。
    pub fn set_prompt_cache_key(&self, key: impl Into<String>) {
        if let Ok(mut guard) = self.prompt_cache_key.write() {
            *guard = Some(key.into());
        }
    }

    /// 读取当前缓存路由键（供子代理推理构造请求时使用）。
    pub(super) fn prompt_cache_key(&self) -> Option<String> {
        self.prompt_cache_key.read().ok().and_then(|g| g.clone())
    }

    /// v1.0.425 P5：安装批内**运行中**进度回调（每轮工具调用触发）。
    ///
    /// 与 [`set_progress_callback`]（完成事件）配套：
    /// 长任务等待期间可实时看到「读哪个文件 / 第几轮 / 已耗多少 token」，
    /// 而不必对着静止的界面猜它是否卡死。传`None` 恢复静默（零开销）。
    ///
    /// v1.0.436：接收者改为 `&self`（内部 `RwLock` 写入）。此前要求 `&mut`，
    /// 调用方只能靠 `Arc::get_mut` 取独占引用，而 manager 被共享时该调用恒失败，
    /// 回调从未真正安装。现任何持有者都可安装。
    pub fn set_step_callback(&self, cb: Option<SubagentStepCallback>) {
        match self.step_callback.write() {
            Ok(mut g) => *g = cb,
            Err(poisoned) => *poisoned.into_inner() = cb,
        }
    }

    /// v1.0.425 P2：安装批次进度回调（每个子代理完成即触发）。
    ///
    /// 用于把「N 个子代理跑几分钟」的静默等待变成可感知进度：
    /// 先完成的子代理立刻上报，GUI/CLI 无需等全批结束即可展示。
    /// 传 `None` 恢复静默（零开销）。
    ///
    /// v1.0.436：同 [`set_step_callback`]，改为 `&self` 内部可变写入。
    pub fn set_progress_callback(&self, cb: Option<SubagentProgressCallback>) {
        match self.progress_callback.write() {
            Ok(mut g) => *g = cb,
            Err(poisoned) => *poisoned.into_inner() = cb,
        }
    }

    /// 内部：读取当前安装的完成回调（`None` 表示未安装）。
    pub(crate) fn progress_callback_ref(&self) -> Option<SubagentProgressCallback> {
        match self.progress_callback.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// 内部：读取当前安装的步骤回调（`None` 表示未安装）。
    pub(crate) fn step_callback_ref(&self) -> Option<SubagentStepCallback> {
        match self.step_callback.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// 内部：派发一次批次进度事件（`cb` 为 `None` 时零开销直接返回）。
    ///
    /// `completed` 由调用方传入：收集循环在 insert **之前**触发，
    /// 故传 `collected.len() + 1` 即「含本次在内的已完成数」。
    pub(super) fn emit_progress(
        cb: Option<&SubagentProgressCallback>,
        seq: usize,
        result: &SubagentResult,
        total: usize,
        completed: usize,
    ) {
        let Some(cb) = cb else { return };
        cb(SubagentProgressEvent {
            seq,
            name: result.name.clone(),
            success: result.success,
            duration_ms: result.duration_ms,
            completed: completed.min(total),
            total,
            result: result.clone(),
        });
    }

    /// 批次内有任务完成时递增共享计数（供 P5 进度事件读取「同批已完成数」）。
    pub(super) fn bump_batch_completed(&self) {
        self.batch_completed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// 按当前性能档位**收缩**并发度（v1.0.425 P3）。
    ///
    /// 只降不升：档位恢复后下一批自然会升回去（由 resolve 的完整重算负责）。
    /// 之所以不整体重算，是因为 manager 只存了「当前并发数」而没有记
    /// 「它是哪个 effort 算出来的」——擅自重算可能覆盖用户档位的意图。
    /// 因此这里采用保守策略：档位为 Reduced/Critical 时把并发度
    /// 限制到该档位允许的上限；Full 时不动。
    ///
    /// 返回是否发生了收缩。
    ///
    /// v1.0.434：在性能档位之外并入「provider 限流熔断」——
    /// [`RATE_LIMIT_STREAK`] 次以上推理超时后按 半档 → 1 逐级收缩。
    /// 这两者的触发源完全不同（本机负载 vs provider 侧限流），但出口都是
    /// 「少并几个」，收敛到同一处能让父代理只看到一张并发曲线。
    pub(super) fn refresh_concurrency_from_perf_tier(&self) -> bool {
        let tier = crate::perf::current_tier();
        let current = self.max_concurrent();
        let limit_streak = self
            .inference_timeouts
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut capped = match tier {
            crate::perf::PerformanceTier::Full => current,
            crate::perf::PerformanceTier::Reduced => current.min(4),
            crate::perf::PerformanceTier::Critical => 1,
        };
        if limit_streak >= RATE_LIMIT_STREAK {
            // 首次命中减半（4→2），持续限流再压到 1。
            // 用 (streak/2) 当除数的整数近似，避免除零：streak≥2 时必 ≥1。
            let halved = capped.div_ceil(2).max(1);
            capped = capped.min(halved);
        }
        if limit_streak >= RATE_LIMIT_STREAK * 2 {
            capped = capped.min(1);
        }
        if capped < current {
            self.max_concurrent
                .store(capped, std::sync::atomic::Ordering::Relaxed);
            warn!(
                "子代理并发度自动收缩 {} → {}（性能档位 {:?}，连续推理超时 {} 次）",
                current, capped, tier, limit_streak
            );
            true
        } else {
            false
        }
    }

    /// 记录一次 provider 侧推理超时/无响应（限流证据累加）。
    pub(super) fn note_inference_timeout(&self) {
        let n = self
            .inference_timeouts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        warn!(
            "子代理限流证据累计 {} 次（≥{} 次将自动收缩并发）",
            n, RATE_LIMIT_STREAK
        );
    }

    /// 一次并行批次干净跑完（无超时失败且至少有一个成功）后，清掉落限流证据。
    ///
    /// 不清零会永久惩罚：偶发一次超时就永久把并发压到 1，后续批次白白变慢。
    pub(super) fn reset_inference_timeouts(&self) {
        self.inference_timeouts
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }
}
