// =============================================================================
// SinoCode CLI - REPL 消息处理与流式推理
// =============================================================================

use super::*;

impl ReplSession {
    /// 检查 Agent 是否正在运行
    pub(crate) fn is_agent_running(&self) -> bool {
        self.agent_running.load(Ordering::Relaxed)
    }

    /// R3b-10: agent_running RAII 守卫
    /// 确保 agent_running 在任何情况下（panic、future drop、正常返回）都被复位为 false。
    /// 此前若 process_user_message_inner panic 或被 tokio::select! 取消，
    /// agent_running 会卡在 true，导致后续 Ctrl+C 误判为"推理中"而非退出。
    /// 使用 Arc::clone 持有独立的 Arc<AtomicBool>，避免借用 &self 导致后续 &mut self 调用冲突。
    pub(crate) fn agent_running_guard(&self) -> impl Drop {
        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Relaxed);
            }
        }
        Guard(self.agent_running.clone())
    }

    /// 中断当前正在运行的 Agent
    ///
    /// Bug C1 修复：此前仅设置 `agent_running` 标志，但 AgentLoop 的
    /// `run_single` / `run` 循环从不读取此标志，导致 Ctrl+C 完全无法
    /// 终止推理。现改为优先调用 `cancellation_token.cancel()`，
    /// 让循环顶部的 `is_cancelled()` 检查生效并优雅退出。
    pub(crate) fn interrupt_agent(&mut self) {
        // 优先触发取消令牌（让正在 run_single 中 await 的循环立即响应）
        if let Some(token) = self
            .agent_cancel_token
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            token.cancel();
        }
        // 兼容标志：部分简化循环路径仍读取 agent_running
        self.agent_running.store(false, Ordering::Relaxed);
    }

    /// 处理用户输入，执行一轮 Agent 循环
    ///
    /// 优先通过 AgentLoop 状态机引擎执行，获得完整的审批、压缩、检查点功能。
    /// 如果 AgentLoop 不可用，降级为简化循环。
    pub(crate) async fn process_user_message(&mut self, user_message: &str) -> anyhow::Result<()> {
        // R3b-10: 使用 RAII 守卫确保 agent_running 在任何退出路径下都被复位
        self.agent_running.store(true, Ordering::Relaxed);
        let _guard = self.agent_running_guard();

        self.process_user_message_inner(user_message).await
    }

    /// 使用自定义 Agent 配置处理用户输入
    ///
    /// 与 `process_user_message` 的区别：
    /// 1. 将 Agent 的 system_prompt 注入为 system 角色消息（而非 user 消息前缀）
    /// 2. 如果 Agent 指定了 model，临时切换模型，执行后恢复
    /// 3. 如果 Agent 指定了 allowed_tools，临时过滤工具集，执行后恢复
    pub(crate) async fn process_with_agent(
        &mut self,
        agent: &CustomAgent,
        args: &str,
    ) -> anyhow::Result<()> {
        // 1. 渲染 system_prompt
        let system_prompt = agent.render_prompt(args);

        // 2. 构造用户消息
        let user_message = if args.is_empty() {
            "请根据上述指令开始工作。".to_string()
        } else {
            args.to_string()
        };

        // 3. 保存需要恢复的状态
        let saved_model = self.current_model.clone();
        let saved_tools = self.tools.clone();
        let saved_override = self.router.user_override();
        let messages_len_before = self.messages.len();

        // 4. 应用 Agent 配置
        // 4a. 注入 system 消息
        self.messages.push(ChatMessage::system(&system_prompt));
        // 引擎持有自己的历史（run_single 只接收用户文本），不同步的话注入的
        // system prompt 根本到不了模型。跑完后第 7 步会从 session 历史移除，
        // 那里再对称地把引擎历史同步回去，避免注入内容永久留在引擎里。
        if let Some(al) = self.agent_loop.as_mut() {
            al.set_messages(self.messages.clone());
        }

        // 4b. 切换模型（如果指定）
        //
        // 仅改 user_override 不生效：引擎构造时绑定了 provider，不读路由器的
        // 覆盖值——/model 切换之所以专门 rebuild_agent_loop 就是这个原因。
        let mut rebuilt = false;
        if let Some(model) = &agent.model {
            self.current_model = model.clone();
            self.router.set_user_override(Some(model.clone()));
            self.rebuild_agent_loop();
            rebuilt = true;
        }

        // 4c. 过滤工具集（如果指定）
        if let Some(allowed) = &agent.allowed_tools {
            if !allowed.is_empty() {
                if self.agent_loop.is_some() {
                    // 引擎的工具清单来自 executor 注册表（构造时绑定），单次 run
                    // 无法安全替换（会丢审批/检查点/权限接线）。此前这里是静默
                    // 失效——至少要明示；简化循环路径不受影响，过滤照常生效。
                    println!(
                        "⚠️  AgentLoop 激活时 allowed_tools 暂不生效（仅简化循环路径生效）: {:?}",
                        allowed
                    );
                }
                self.tools = self
                    .tools
                    .iter()
                    .filter(|t| allowed.iter().any(|a| a == &t.function.name || a == "All"))
                    .cloned()
                    .collect::<Vec<_>>();
            }
        }

        // 5. 执行
        // R3b-10: 使用 RAII 守卫确保 agent_running 复位
        self.agent_running.store(true, Ordering::Relaxed);
        let _guard = self.agent_running_guard();
        let result = self.process_user_message_inner(&user_message).await;

        // 6. 恢复状态
        self.current_model = saved_model;
        self.tools = saved_tools;
        self.router.set_user_override(saved_override);
        // 模型切换时重建过引擎，恢复覆盖值后再重建一次，绑定回原提供商
        if rebuilt {
            self.rebuild_agent_loop();
        }

        // 7. 移除注入的 system 消息（避免污染后续对话历史）
        // 只移除我们注入的那一条，位置在 messages_len_before
        if self.messages.len() > messages_len_before {
            let idx = messages_len_before;
            if self.messages[idx].role == "system" {
                self.messages.remove(idx);
            }
        }
        // 引擎历史同样撤掉注入的 system 消息：它已经在 4a 被同步进引擎，
        // 不撤回会永久留在引擎历史里污染后续每一轮
        if let Some(al) = self.agent_loop.as_mut() {
            al.set_messages(self.messages.clone());
        }

        result
    }

    /// 处理用户输入的内部实现
    /// v1.0.463：提取消息中的 `@image:<本地路径>` 引用并加载为多模态图片。
    ///
    /// GUI 通过文件选择/粘贴获得图片；CLI 唯一自然入口是与其它 @ 引用一致的
    /// 文本语法。返回 `(移除标记后的文本, (media_type, base64) 列表, 加载错误)`。
    /// 相对路径相对项目根解析；支持 png/jpeg/gif/webp；单张上限 20MB。
    /// 无任何 @image: 引用时原文返回（零拷贝路径不做无谓重建）。
    pub(crate) fn extract_image_references(
        message: &str,
        project_root: &std::path::Path,
    ) -> (String, Vec<(String, String)>, Vec<String>) {
        use base64::Engine as _;
        let re = regex::Regex::new(r"(?:^|\s)@image:(?P<path>[^\s]+)").expect("固定正则");
        if !message.contains("@image:") {
            return (message.to_string(), Vec::new(), Vec::new());
        }
        let mut images = Vec::new();
        let mut errors = Vec::new();
        let mut out = String::new();
        let mut last = 0usize;
        for caps in re.captures_iter(message) {
            let whole = caps.get(0).expect("整体匹配必存在");
            // 保留匹配之前的正文（含 @ 前的空白），仅丢弃 "@image:xxx" 本体
            out.push_str(&message[last..whole.start()]);
            last = whole.end();
            let raw = caps.name("path").expect("path 组必存在").as_str();
            let path = std::path::PathBuf::from(raw);
            let full = if path.is_absolute() {
                path
            } else {
                project_root.join(&path)
            };
            let ext = full
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let media = match ext.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "webp" => "image/webp",
                other => {
                    errors.push(format!(
                        "@image:{}：不支持的图片格式 .{}（仅支持 png/jpg/jpeg/gif/webp）",
                        raw, other
                    ));
                    continue;
                }
            };
            match std::fs::read(&full) {
                Ok(bytes) => {
                    const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
                    if bytes.len() > MAX_IMAGE_BYTES {
                        errors.push(format!(
                            "@image:{}：图片超过 20MB 上限（{} 字节）",
                            raw,
                            bytes.len()
                        ));
                        continue;
                    }
                    images.push((
                        media.to_string(),
                        base64::engine::general_purpose::STANDARD.encode(&bytes),
                    ));
                }
                Err(e) => errors.push(format!(
                    "@image:{}：读取失败：{}（解析路径 {}）",
                    raw,
                    e,
                    full.display()
                )),
            }
        }
        out.push_str(&message[last..]);
        (out, images, errors)
    }

    /// A2 任务图接线（规划 M5「对外暴露」）：每轮 run 前把任务事件 sink
    /// 安装到 `AgentLoop`。宿主侧装配（对应 Pi 在持有 Storage 的 Harness
    /// 组装 `TaskGraphView`）：
    /// - `--no-save` 模式：会话不落盘，直接跳过（零开销）；
    /// - 引擎重建（/model、/style 等）：宿主保留，仅重新安装 sink，
    ///   seq / 任务 ID 在同一会话内继续；
    /// - 新会话（文件尚未创建）：先落空会话文件，任务事件才有落盘目标；
    /// - 任一失败仅告警跳过，不影响 agent 主流程。
    pub(crate) async fn attach_task_event_sink(&mut self, agent_loop: &mut AgentLoop) {
        if self.no_save {
            return;
        }
        if self.task_event_host.is_some() {
            if let Some(host) = &self.task_event_host {
                // 显式尺寸强制转换：Arc<TaskEventHost> → Arc<dyn TaskEventSink>
                // （必须用方法调用 + 绑定，泛型 Arc::clone(host) 的推断方向不支持）
                let sink: std::sync::Arc<dyn sinocode_core::task::TaskEventSink> = host.clone();
                agent_loop.install_task_event_sink(sink);
            }
            return;
        }
        let Ok(store) = sinocode_core::session_store::SessionStore::default_path() else {
            tracing::warn!("无法初始化会话存储，跳过任务图接线");
            return;
        };
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        self.session_id = Some(session_id.clone());

        // 新会话：索引中不存在 → 创建空会话文件（与退出自动保存同一构造模式）
        match store.list().await {
            Ok(list) if !list.iter().any(|m| m.id == session_id) => {
                let now = chrono::Utc::now();
                let data = sinocode_core::session_store::SessionData {
                    id: session_id.clone(),
                    title: None,
                    created_at: now,
                    updated_at: now,
                    status: sinocode_core::session::SessionStatus::Completed,
                    config: sinocode_core::session::SessionConfig::default(),
                    messages: Vec::new(),
                    snapshots: Vec::new(),
                    snapshot_index: 0,
                    events: None,
                    parent_session_id: None,
                    agent_loop_state: None,
                    model: None,
                    interrupt_reason: None,
                    context_snapshot: None,
                    iteration_count: 0,
                    tool_call_decisions: std::collections::HashMap::new(),
                    rewind_undo_snapshot: None,
                    task_events: Vec::new(),
                    project_root: None,
                };
                if let Err(e) = store.save_data(&data).await {
                    tracing::warn!("创建空会话文件失败，跳过任务图接线: {e}");
                    return;
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("读取会话索引失败，跳过任务图接线: {e}");
                return;
            }
        }

        match sinocode_core::task::TaskEventHost::open(std::sync::Arc::new(store), &session_id)
            .await
        {
            Ok(host) => {
                // 宿主保留引用计数实例；sink 注入前显式强制转换为 dyn 对象
                let host = std::sync::Arc::new(host);
                let sink: std::sync::Arc<dyn sinocode_core::task::TaskEventSink> = host.clone();
                agent_loop.install_task_event_sink(sink);
                self.task_event_host = Some(host);
            }
            Err(e) => {
                tracing::warn!("任务图装配失败（会话 {session_id}）: {e}");
            }
        }
    }

    pub(crate) async fn process_user_message_inner(
        &mut self,
        user_message: &str,
    ) -> anyhow::Result<()> {
        // 检查 AgentLoop 是否可用
        let use_agent_loop = self.agent_loop.is_some();

        if use_agent_loop {
            // 取出 AgentLoop，执行后再放回
            // 使用 if let 而非 unwrap，避免因状态不一致导致 panic
            let mut agent_loop = match self.agent_loop.take() {
                Some(al) => al,
                None => {
                    anyhow::bail!("AgentLoop 状态异常：is_some() 为 true 但 take() 返回 None");
                }
            };

            // A2 任务图接线：run 前安装任务事件 sink（--no-save 或装配
            // 失败时静默 no-op，不影响主流程；引擎重建时重新安装）
            self.attach_task_event_sink(&mut agent_loop).await;

            // 在取出 AgentLoop 前获取审批 channel（用于事件处理）
            let approval_tx = agent_loop.approval_sender();

            // 显示路由信息（model 名复用于图片能力检测）
            let mut routed_model: Option<String> = None;
            if let Ok((provider_name, model_name)) = self.router.route_info(user_message) {
                println!("[路由] 提供商: {}, 模型: {}", provider_name, model_name);
                routed_model = Some(model_name);
            }

            // v1.0.463：CLI 多模态输入 @image:<路径>（对齐 GUI 的图片附件通道）。
            // 必须在 run_single 之前 set_initial_images（run_single 注入当轮 user 消息时
            // 消费）；任何加载/能力错误都中止本轮并把 agent_loop 放回，状态不丢。
            let (cleaned_message, images, image_errors) =
                Self::extract_image_references(user_message, &self.project_dir);
            if !image_errors.is_empty() {
                for err in &image_errors {
                    println!("[图片错误] {}", err);
                }
                println!("请修正 @image: 引用后重发（本轮消息未发送）。");
                self.agent_loop = Some(agent_loop);
                return Ok(());
            }
            if !images.is_empty() {
                let supported = routed_model
                    .as_deref()
                    .and_then(|m| self.router.supports_images(m))
                    .unwrap_or(true); // 能力位查不到（如本地 OSS）不拦，交由模型侧处理
                if !supported {
                    println!(
                        "[图片错误] 当前模型 {} 不支持图片输入，请用 /model 切换多模态模型后重发（本轮消息未发送）。",
                        routed_model.as_deref().unwrap_or("?")
                    );
                    self.agent_loop = Some(agent_loop);
                    return Ok(());
                }
                println!("[图片] 已附带 {} 张图片", images.len());
                agent_loop.set_initial_images(images);
            }

            // 订阅事件流，用于实时输出
            let event_rx = agent_loop.subscribe();

            // Bug C1 修复：在 spawn 前 clone cancellation_token 保存到 self，
            // Ctrl+C 时 interrupt_agent 可调用 token.cancel() 让 run_single
            // 顶部的 is_cancelled() 检查生效
            if let Ok(mut guard) = self.agent_cancel_token.lock() {
                *guard = Some(agent_loop.cancellation_token().clone());
            }

            // 并发执行：run_single 在后台运行，process_agent_events 实时消费事件
            // Agent 完成后通知事件消费者进入“排空模式”。
            // 注意：event_tx 在 ToolExecutor 中有 clone，event channel 永远不会收到 None，
            // 若只等 rx.recv() 会永久阻塞 → 交互模式在“[路由]”后卡死无输出的根因。
            // 用 done 信号在 run_single 结束时唤醒事件消费并退出。
            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
            // 使用移除 @image: 标记后的文本（图片已走多模态块注入）
            let user_msg_owned = cleaned_message;
            let agent_handle = tokio::spawn(async move {
                let result = agent_loop.run_single(user_msg_owned).await;
                let _ = done_tx.send(());
                // 将 agent_loop 和结果一起返回，避免丢失
                (agent_loop, result)
            });

            // 实时处理事件流输出（与 run_single 并发）
            let mut content_streamed = false; // 推理内容是否已通过事件流实时输出
            if let Some(rx) = event_rx {
                content_streamed = self
                    .process_agent_events(rx, approval_tx.as_ref(), done_rx)
                    .await;
            } else {
                // 没有事件流，仍需等待 agent_handle 完成
                drop(approval_tx);
            }

            // 等待 run_single 完成，取回 agent_loop 和结果
            let (mut returned_agent_loop, inner_result) = agent_handle
                .await
                .map_err(|e| anyhow::anyhow!("Agent 执行异常: {}", e))?;

            // Bug C1 修复：推理结束（无论成功失败）后清理取消令牌，
            // 避免下一轮 Ctrl+C 误触发已结束任务的 token
            if let Ok(mut guard) = self.agent_cancel_token.lock() {
                *guard = None;
            }

            let result = inner_result;

            match result {
                Ok(run_result) => {
                    // 同步 AgentLoop 的对话历史到 ReplSession
                    self.messages = returned_agent_loop.messages().to_vec();

                    // 更新 Token 统计：用 agent 累计的输入/输出 token 精确累加，
                    // 而非把 totals 单值错误地塞入 prompt_tokens（修复 /cost 统计错乱）
                    self.total_prompt_tokens += run_result.input_tokens;
                    self.total_completion_tokens += run_result.output_tokens;

                    if !run_result.success {
                        println!("\n[AgentLoop] 执行未成功: {}", run_result.message);
                    } else if !content_streamed {
                        // 仅当推理内容未通过事件流实时输出时，才在此一次性兜底打印，
                        // 避免与已流式输出的内容重复。
                        let answer = run_result.message.trim();
                        if !answer.is_empty() {
                            println!();
                            print!("{}", MarkdownFormatter::render_once(answer));
                            println!();
                        }
                    }

                    // 显示执行统计
                    if run_result.tool_call_count > 0 {
                        let secs = run_result.duration_ms as f64 / 1000.0;
                        println!(
                            "[AgentLoop] 工具调用: {} 次, Token(入/出/总): {}/{}/{}, 耗时: {:.1}s",
                            run_result.tool_call_count,
                            run_result.input_tokens,
                            run_result.output_tokens,
                            run_result.tokens_used,
                            secs
                        );
                    }

                    // 将 AgentLoop 放回，并刷新审批 channel
                    self.approval_tx = returned_agent_loop.approval_sender();
                    self.agent_loop = Some(returned_agent_loop);
                }
                Err(e) => {
                    println!("\n[AgentLoop] 执行错误: {}", e);
                    // AgentLoop 执行失败，降级到简化循环重试
                    println!("[AgentLoop] 降级到简化循环重试...");
                    // 不放回 AgentLoop，后续使用简化循环
                    self.approval_tx = None;
                    return self.process_via_simple_loop(user_message).await;
                }
            }
            Ok(())
        } else {
            // 降级：使用简化循环
            self.process_via_simple_loop(user_message).await
        }
    }

    /// 处理 AgentLoop 的事件流，转换为 CLI 输出
    ///
    /// 将 AgentStreamEvent 转换为终端输出：
    /// - Token -> 流式文本输出
    /// - Thinking -> 灰色 ANSI 思考过程
    /// - ToolCallStarted -> 工具调用信息
    /// - ToolCallFinished -> 工具执行结果
    /// - CompactionPerformed -> 压缩通知
    /// - ApprovalRequired -> 审批提示
    /// - Done -> 完成通知
    /// - Error -> 错误输出
    pub async fn process_agent_events(
        &self,
        mut rx: tokio::sync::mpsc::Receiver<AgentStreamEvent>,
        approval_tx: Option<&tokio::sync::mpsc::Sender<ApprovalDecision>>,
        mut done_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> bool {
        use std::io::Write;

        // 推理进度指示器：在 token 流式输出间隙显示 spinner
        let mut spinner: Option<spinner::Spinner> = None;
        let mut last_token_time = std::time::Instant::now();
        const SPINNER_IDLE_MS: u64 = 2000; // 2秒无输出时显示 spinner
        let mut has_output_content = false; // 跟踪是否已通过 Token 事件输出内容
        let mut md = MarkdownFormatter::new(); // 流式 markdown 渲染器（按行缓冲）

        'content_loop: loop {
            tokio::select! {
                    // Agent 已完成：进入排空模式，消费残余事件（2 秒超时）后退出
                    _ = &mut done_rx => {
                        self.drain_events(&mut rx, &mut spinner, &mut has_output_content, &mut md).await;
                        break 'content_loop;
                    }
                    event = rx.recv() => {
                // 收到事件：
                let event = match event {
                    Some(ev) => ev,
                    None => break 'content_loop,
                };
                // 检查中断标志
                if !self.agent_running.load(Ordering::Relaxed) {
                    if let Some(s) = spinner.take() {
                        s.stop();
                    }
                    println!("\n[中断] 推理已取消");
                    break 'content_loop;
                }

                match event {
                    AgentStreamEvent::User { .. } => {
                        // 用户消息已在 prompt 中显示，无需重复输出
                    }
                    AgentStreamEvent::Token(text) => {
                        // 收到 token 时停止 spinner
                        if let Some(s) = spinner.take() {
                            s.stop();
                        }
                        // 流式文本输出（经 markdown 渲染）
                        let rendered = md.feed(&text);
                        if !rendered.is_empty() {
                            print!("{}", rendered);
                            let _ = std::io::stdout().flush();
                        }
                        last_token_time = std::time::Instant::now();
                        has_output_content = true;
                    }
                    AgentStreamEvent::Thinking { content } => {
                        // 收到 thinking 时停止 spinner
                        if let Some(s) = spinner.take() {
                            s.stop();
                        }
                        // 灰色 ANSI 显示思考过程
                        // verbose 模式下显示完整思考内容，否则只显示前 200 字符
                        let display = if self.verbose {
                            content
                        } else {
                            let truncated: String = content.chars().take(200).collect();
                            if content.chars().count() > 200 {
                                format!("{}...（思考内容较长，使用 --verbose 查看完整内容）", truncated)
                            } else {
                                truncated
                            }
                        };
                        print!("\x1b[90m{}\x1b[0m", display);
                        let _ = std::io::stdout().flush();
                        last_token_time = std::time::Instant::now();
                    }
                    AgentStreamEvent::StateChanged { from, to } => {
                        // 状态变更（仅 verbose 模式显示）
                        if self.verbose {
                            println!("\x1b[2m[AgentLoop] 状态变更: {} -> {}\x1b[0m", from, to);
                        }
                        tracing::debug!("[AgentLoop] 状态变更: {} -> {}", from, to);
                    }
                    AgentStreamEvent::InferenceComplete { content, has_tool_calls, prompt_tokens, completion_tokens, .. } => {
                        // 如果没有通过 Token 事件输出过内容，且 content 不为空，则显示内容
                        if !has_output_content && !content.is_empty() {
                            let mut rendered = md.feed(&content);
                            rendered.push_str(&md.flush());
                            print!("{}", rendered);
                            let _ = std::io::stdout().flush();
                            has_output_content = true;
                        }
                        if has_tool_calls {
                            println!("\n[AgentLoop] 推理完成，检测到工具调用");
                        }
                        // 显示 Token 使用量（如果可用）
                        if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
                            println!("[Token 使用: {} 输入 + {} 输出 = {} 总计]", p, c, p + c);
                        }
                    }
                    AgentStreamEvent::ToolCallStarted { call_id: _, tool_name, arguments } => {
                        println!("\n[工具调用] {}({})", tool_name, truncate_str(&arguments, 100));
                    }
                    AgentStreamEvent::ToolCallFinished { call_id: _, tool_name, success, duration_ms, error_message, .. } => {
                        if success {
                            println!("[工具结果] {} 成功 (耗时: {:.1}s)", tool_name, duration_ms as f64 / 1000.0);
                        } else {
                            // R-v1.0.308：失败时打印具体失败原因（不再只有"失败"二字）
                            let reason = error_message.as_deref().unwrap_or("原因未知");
                            println!("[工具结果] {} 失败 (耗时: {:.1}s): {}", tool_name, duration_ms as f64 / 1000.0, reason);
                        }
                    }
                    AgentStreamEvent::CompactionPerformed { messages_before, messages_after, summary, .. } => {
                        println!("\n[AgentLoop] 上下文已压缩: {} → {} 条消息", messages_before, messages_after);
                        if let Some(s) = summary {
                            // 仅打印摘要头（首行），避免刷屏；摘要全文已持久化
                            let head = s.lines().next().unwrap_or(&s).trim();
                            println!("[AgentLoop] 压缩摘要: {}", head);
                        }
                    }
                    AgentStreamEvent::IterationProgress { current, max } => {
                        if self.verbose {
                            println!("\x1b[2m[AgentLoop] 迭代进度: {}/{}\x1b[0m", current, max);
                        }
                        tracing::debug!("[AgentLoop] 迭代进度: {}/{}", current, max);
                    }
                    AgentStreamEvent::ApprovalRequired { tools } => {
                        println!("\n━━━ 操作审批 ━━━");
                        for (name, risk, args) in &tools {
                            println!("工具: {}", name);
                            println!("风险: {}", risk);

                            // 解析参数 JSON，显示操作详情
                            let args_value: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
                            match name.as_str() {
                                "run_command" => {
                                    if let Some(cmd) = args_value.get("command").and_then(|v| v.as_str()) {
                                        diff_preview::print_diff_preview(
                                            &diff_preview::render_command_preview(cmd)
                                        );
                                    }
                                }
                                "edit_file" => {
                                    let path = args_value.get("file_path")
                                        .or_else(|| args_value.get("path"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("(未知路径)");
                                    let old_str = args_value.get("old_str")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let new_str = args_value.get("new_str")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    diff_preview::print_diff_preview(
                                        &diff_preview::render_edit_diff(path, old_str, new_str)
                                    );
                                }
                                "write_file" => {
                                    let path = args_value.get("file_path")
                                        .or_else(|| args_value.get("path"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("(未知路径)");
                                    let new_content = args_value.get("content")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let old_content = diff_preview::read_file_content(path);
                                    diff_preview::print_diff_preview(
                                        &diff_preview::render_write_diff(
                                            path,
                                            old_content.as_deref(),
                                            new_content,
                                        )
                                    );
                                }
                                "delete_file" => {
                                    if let Some(path) = args_value.get("file_path").or_else(|| args_value.get("path")).and_then(|v| v.as_str()) {
                                        println!("删除: {}", path);
                                    }
                                }
                                _ => {
                                    // 显示所有参数
                                    if !args_value.is_null() {
                                        println!("参数: {}", serde_json::to_string_pretty(&args_value).unwrap_or_default());
                                    }
                                }
                            }
                            println!("---");
                        }
                        println!("━━━━━━━━━━━━━━━");

                        // 交互式审批（--yes 标志自动批准）
                        if let Some(tx) = approval_tx {
                            if self.auto_approve {
                                // --yes 模式：自动批准
                                if let Err(e) = tx.send(ApprovalDecision::Approved).await {
                                    tracing::warn!("发送审批决定失败（agent 可能已退出）: {}", e);
                                }
                            } else {
                                print!("[y] 批准 [n] 拒绝 [a] 全部批准: ");
                                let _ = std::io::stdout().flush();

                                // 阻塞的 stdin 读移入 spawn_blocking：在 async 上下文里
                                // 直接 read_line 会卡死当前 worker 线程，Ctrl+C 只能
                                // 等用户补按 Enter 才被处理
                                let input = tokio::task::spawn_blocking(|| {
                                    let mut buf = String::new();
                                    let _ = std::io::stdin().read_line(&mut buf);
                                    buf
                                })
                                .await
                                .unwrap_or_default();
                                let answer = input.trim().to_lowercase();

                                let decision = match answer.as_str() {
                                    "y" | "yes" => ApprovalDecision::Approved,
                                    "a" | "all" => ApprovalDecision::ApprovedAll,
                                    _ => ApprovalDecision::Rejected { reason: "用户拒绝".to_string() },
                                };

                                // Bug L3 修复：审批决定丢失会导致 agent 永久阻塞，必须记录
                                if let Err(e) = tx.send(decision).await {
                                    tracing::warn!("发送审批决定失败（agent 可能已退出）: {}", e);
                                }
                            }
                        } else {
                            // 没有审批 channel，自动拒绝
                            println!("[审批] 无审批通道，自动拒绝");
                        }
                    }
                    AgentStreamEvent::Done { output } => {
                        // 如果之前没有通过 Token 或 InferenceComplete 输出内容，则显示最终输出
                        if !has_output_content {
                            match &output {
                                AgentOutput::Text(text) => {
                                    if !text.is_empty() {
                                        println!("{}", text);
                                    }
                                }
                                AgentOutput::ToolCalls(calls) => {
                                    if !calls.is_empty() {
                                        println!("\n[AgentLoop] 任务完成，共调用 {} 个工具", calls.len());
                                    }
                                }
                                AgentOutput::ToolResult { tool_name, result, .. } => {
                                    println!("\n[AgentLoop] 工具 {} 执行完成", tool_name);
                                    if result.success {
                                        if let Some(ref content) = result.content {
                                            let preview: String = content.chars().take(200).collect();
                                            println!("  结果: {}", preview);
                                        }
                                    } else if let Some(ref err) = result.error {
                                        println!("  错误: {}", err);
                                    }
                                }
                                AgentOutput::Error(err) => {
                                    println!("\n[AgentLoop] 错误: {}", err);
                                }
                            }
                        }
                        println!();
                    }
                    AgentStreamEvent::Error(msg) => {
                        println!("\n[AgentLoop] 错误: {}", msg);
                    }
                    AgentStreamEvent::Warning(msg) => {
                        println!("\n[AgentLoop] 警告: {}", msg);
                    }
                    AgentStreamEvent::System(msg) => {
                        // R-FIX-2026-10-12：斜杠系统命令（/clear /save /export 等）的执行回执
                        println!("\n[系统] {}", msg);
                    }
                    AgentStreamEvent::PermissionRequired { tools, grants } => {
                        println!("\n━━━ 权限请求 ━━━");
                        for (i, (name, reason, args)) in tools.iter().enumerate() {
                            println!("工具: {}", name);
                            println!("原因: {}", reason);
                            let args_value: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
                            if let Some(cmd) = args_value.get("command").and_then(|v| v.as_str()) {
                                diff_preview::print_diff_preview(
                                    &diff_preview::render_command_preview(cmd)
                                );
                            }
                            // 放行能力由执行器判定：这次拒绝能不能被授权解开
                            if let Some(g) = grants.get(i) {
                                if !g.can_grant {
                                    println!("提示: 该拒绝无法通过授权解除（安全门优先于授权）");
                                }
                            }
                        }
                        println!("━━━━━━━━━━━━━━━");

                        // 交互式审批：本次允许 / 本项目始终允许 / 不允许 三选一。
                        // 之前此分支只打印不发送审批决定，导致 Agent 在 WaitingApproval 处
                        // 收不到决定而直接失败/挂起。
                        //
                        // 「允许」类选项只有在执行器确认能解开这次拒绝时才给出
                        // （can_grant）：危险命令 / 受保护文件 / 沙箱越界 / deny 规则
                        // 排在授权短路之前，点了也白点——亮出来就是假承诺。
                        // 批次里只要有一项能解开就保留选项（逐项能不能解开已在上面
                        // 逐条提示）；一项都解不开时整批批准没有意义。
                        let can_grant = grants.is_empty() || grants.iter().any(|g| g.can_grant);
                        if let Some(tx) = approval_tx {
                            if self.auto_approve {
                                // --yes 模式：自动批准本次
                                if let Err(e) = tx.send(ApprovalDecision::Approved).await {
                                    tracing::warn!("发送权限审批决定失败（agent 可能已退出）: {}", e);
                                }
                            } else {
                                let mut options = String::from("[n] 不允许");
                                if can_grant {
                                    options.push_str("  [1] 本次允许  [a] 本项目始终允许");
                                }
                                print!("{}: ", options);
                                let _ = std::io::stdout().flush();
                                // 同上：阻塞读移入 spawn_blocking，避免卡死 worker
                                let input = tokio::task::spawn_blocking(|| {
                                    let mut buf = String::new();
                                    let _ = std::io::stdin().read_line(&mut buf);
                                    buf
                                })
                                .await
                                .unwrap_or_default();
                                let answer = input.trim().to_lowercase();
                                let decision = match answer.as_str() {
                                    "1" | "y" | "yes" | "allow" if can_grant => {
                                        ApprovalDecision::Approved
                                    }
                                    "a" | "all" | "always" if can_grant => {
                                        ApprovalDecision::ApprovedAll
                                    }
                                    "1" | "y" | "yes" | "allow" | "a" | "all" | "always" => {
                                        println!("该拒绝无法通过授权解除，已按不允许处理");
                                        ApprovalDecision::Rejected {
                                            reason: "授权无法解除该拒绝".to_string(),
                                        }
                                    }
                                    _ => ApprovalDecision::Rejected { reason: "用户不允许".to_string() },
                                };
                                if let Err(e) = tx.send(decision).await {
                                    tracing::warn!("发送权限审批决定失败（agent 可能已退出）: {}", e);
                                }
                            }
                        } else {
                            // 没有审批通道，拒绝本次但保持循环，避免 Agent 永久阻塞
                            println!("[权限] 无审批通道，自动拒绝本次");
                        }
                    }
                    AgentStreamEvent::PlanGenerated { plan_path, content } => {
                        println!("\n📋 计划已生成: {}", plan_path);
                        println!("{}", truncate_str(&content, 500));
                    }
                    AgentStreamEvent::PlanApproved { steps } => {
                        println!("\n✅ 计划已批准，共 {} 个步骤", steps);
                    }
                    AgentStreamEvent::PlanRejected => {
                        println!("\n❌ 计划已拒绝");
                    }
                    AgentStreamEvent::ReviewStarted { dimension } => {
                        println!("📋 审查维度: {} ...", dimension);
                    }
                    AgentStreamEvent::ReviewCompleted { dimension, score, issue_count } => {
                        println!("📋 审查完成: {} (评分: {}/10, 问题: {} 个)", dimension, score, issue_count);
                    }
                    AgentStreamEvent::ReviewSummary { markdown } => {
                        println!("\n{}\n", markdown);
                    }
                    AgentStreamEvent::SimplifyStarted { file_path } => {
                        println!("🔧 简化分析: {} ...", file_path);
                    }
                    AgentStreamEvent::SimplifyCompleted { file_path, suggestion_count, lines_savable } => {
                        println!("🔧 简化完成: {} ({} 个建议, 可节省 {} 行)", file_path, suggestion_count, lines_savable);
                    }
                    AgentStreamEvent::CommandOutput { stream_type, line } => {
                        // 流式命令输出：stdout 正常显示，stderr 用黄色提示
                        if stream_type == "stderr" {
                            println!("\x1b[33m{}\x1b[0m", line);
                        } else {
                            println!("{}", line);
                        }
                        let _ = std::io::stdout().flush();
                    }
                    AgentStreamEvent::RuleTriggered { rule_name, matched_text, reminder, trigger_count } => {
                        println!("\x1b[33m⚠ 流式规则 '{}' 触发（第{}次）\x1b[0m", rule_name, trigger_count);
                        println!("\x1b[33m  匹配: {}\x1b[0m", matched_text);
                        println!("\x1b[36m  提醒: {}\x1b[0m", reminder);
                        println!("\x1b[33m  正在注入规则并重试...\x1b[0m");
                    }
                    AgentStreamEvent::SessionStats { total_input_tokens, total_output_tokens, total_cost_usd, tool_call_count, per_tool_token_stats: _, iteration_count, elapsed_duration_ms } => {
                        let elapsed_str = if elapsed_duration_ms > 0 {
                            let total_secs = elapsed_duration_ms / 1000;
                            let mins = total_secs / 60;
                            let secs = total_secs % 60;
                            format!("，任务耗时：{}分{}秒", mins, secs)
                        } else {
                            String::new()
                        };
                        println!("\x1b[2m📊 会话统计: {} 入 / {} 出 tokens, ${:.4}, {} 次工具调用, {} 轮迭代{}\x1b[0m",
                            total_input_tokens, total_output_tokens, total_cost_usd, tool_call_count, iteration_count, elapsed_str);
                    }
                    AgentStreamEvent::InferenceStart { model_name, iteration, .. } => {
                        if let Some(m) = model_name {
                            println!("\x1b[2m🤖 推理开始: {} (第 {} 轮)\x1b[0m", m, iteration + 1);
                        } else {
                            println!("\x1b[2m🤖 推理开始 (第 {} 轮)\x1b[0m", iteration + 1);
                        }
                    }
                    AgentStreamEvent::TaskSteps { steps, current } => {
                        // 任务进度步骤（verbose 模式下显示）
                        if self.verbose {
                            println!("\x1b[2m📋 任务进度: {}/{} 步\x1b[0m", current, steps.len());
                            for (i, step) in steps.iter().enumerate() {
                                let marker = if i < current { "✅" } else { "⬜" };
                                println!("  {} {}. {}", marker, i + 1, step);
                            }
                        }
                    }
                    AgentStreamEvent::StreamKeepalive { .. } => {
                        // 流式心跳事件：CLI 无需处理，保持连接活跃即可
                    }
                    // v1.0.433：并行子代理（run_subagents_parallel）整批结束前不发 ToolCallFinished，
                    // 否则 CLI 上会出现长时间只有一行「工具调用」的空白。这里把运行期进度也打出来。
                    AgentStreamEvent::SubagentProgress { name, completed, total, success, detail } => {
                        let mark = if success { "✅" } else { "❌" };
                        let tail = if detail.is_empty() {
                            String::new()
                        } else {
                            format!(" — {}", truncate_str(&detail, 120))
                        };
                        println!("\x1b[2m{} 子代理 {} 完成 {}/{}{}\x1b[0m", mark, name, completed, total, tail);
                    }
                    AgentStreamEvent::SubagentStep { name, completed, total, action } => {
                        // 步骤事件频率较高（每子代理每轮一次），仅在 verbose 下展示
                        if self.verbose {
                            println!(
                                "\x1b[2m[子代理] {} 正在执行: {}/{} {}\x1b[0m",
                                name, completed, total, truncate_str(&action, 120)
                            );
                        }
                    }
                    AgentStreamEvent::ToolExecuted {
                        tool_name,
                        result,
                        is_error,
                        async_pending,
                    } => {
                        // v1.0.384：run_single 路径现在同时发 ToolCallFinished，
                        // 失败原因统一由 Finished 分支打印一次，此处错误时不再重复输出。
                        //
                        // v1.0.447：异步工具的**占位**结果不能报成「执行完成」——
                        // 它只是「已派出后台任务」，真正的结果会在完成时再发一条。
                        if async_pending {
                            let first_line: String = result
                                .lines()
                                .next()
                                .unwrap_or("")
                                .trim_end()
                                .chars()
                                .take(200)
                                .collect();
                            println!(
                                "\n\x1b[2m[⏳ 已转入后台] {tool_name} 正在后台运行，完成后自动回填结果\x1b[0m"
                            );
                            if !first_line.is_empty() {
                                println!("\x1b[90m  │ {}\x1b[0m", first_line);
                            }
                        } else if !is_error {
                            let total_chars = result.chars().count();
                            // 仅展示结果"第一行 + 字符数统计"（首行截断到 200 字符，UTF-8 安全）
                            let first_line: String = result
                                .lines()
                                .next()
                                .unwrap_or("")
                                .trim_end()
                                .chars()
                                .take(200)
                                .collect();
                            println!("\n\x1b[2m[✅ 成功] {tool_name} 执行完成 (输出 {total_chars} 字符)\x1b[0m");
                            if !first_line.is_empty() {
                                println!("\x1b[90m  │ {}\x1b[0m", first_line);
                            }
                        }
                    }
                }

                // 检查是否需要在无输出时显示 spinner
                if spinner.is_none() && last_token_time.elapsed().as_millis() as u64 > SPINNER_IDLE_MS {
                    spinner = Some(spinner::Spinner::start("思考中", true));
                }
                    } // 结束 select 的 rx.recv() 分支
            } // 结束 tokio::select!
        } // 结束 content_loop
          // 确保 spinner 在退出时停止
        if let Some(s) = spinner.take() {
            s.stop();
        }
        // 刷新最后一段未换行的 markdown 缓冲（drain 之后兜底）
        let tail = md.flush();
        if !tail.is_empty() {
            use std::io::Write as _;
            print!("{}", tail);
            let _ = std::io::stdout().flush();
        }
        // 返回推理内容是否已通过事件流实时输出，供调用方决定是否兜底打印
        has_output_content
    }

    /// Agent 运行完成后排空残余事件。
    ///
    /// 由于 event_tx 在 ToolExecutor 中有 clone，channel 永远不会关闭，
    /// 排空模式用 2 秒超时兜底，消费掉 agent 完成前后尚在队列中的关键事件
    /// （Token / Error / Done），避免 stdout 遗漏最终输出。
    pub(crate) async fn drain_events(
        &self,
        rx: &mut tokio::sync::mpsc::Receiver<AgentStreamEvent>,
        spinner: &mut Option<spinner::Spinner>,
        has_output_content: &mut bool,
        md: &mut MarkdownFormatter,
    ) {
        use std::io::Write;
        if let Some(s) = spinner.take() {
            s.stop();
        }
        while let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await
        {
            match event {
                AgentStreamEvent::Token(text) => {
                    let rendered = md.feed(&text);
                    if !rendered.is_empty() {
                        print!("{}", rendered);
                        let _ = std::io::stdout().flush();
                    }
                    *has_output_content = true;
                }
                AgentStreamEvent::Error(msg) => {
                    println!("\n[AgentLoop] 错误: {}", msg);
                }
                AgentStreamEvent::Done { output } => {
                    if !*has_output_content {
                        match &output {
                            AgentOutput::Text(text) => {
                                if !text.is_empty() {
                                    let mut rendered = md.feed(text);
                                    rendered.push_str(&md.flush());
                                    print!("{}", rendered);
                                    let _ = std::io::stdout().flush();
                                }
                            }
                            AgentOutput::ToolCalls(calls) => {
                                if !calls.is_empty() {
                                    println!(
                                        "\n[AgentLoop] 任务完成，共调用 {} 个工具",
                                        calls.len()
                                    );
                                }
                            }
                            AgentOutput::ToolResult {
                                tool_name, result, ..
                            } => {
                                println!("\n[AgentLoop] 工具 {} 执行完成", tool_name);
                                if result.success {
                                    if let Some(ref content) = result.content {
                                        let preview: String = content.chars().take(200).collect();
                                        println!("  结果: {}", preview);
                                    }
                                } else if let Some(ref err) = result.error {
                                    println!("  错误: {}", err);
                                }
                            }
                            AgentOutput::Error(err) => {
                                println!("\n[AgentLoop] 错误: {}", err);
                            }
                        }
                    }
                    println!();
                }
                _ => {} // 其余残余事件无需在 CLI 输出
            }
        }
        // 刷新最后一段未换行的 markdown 缓冲
        let tail = md.flush();
        if !tail.is_empty() {
            use std::io::Write as _;
            print!("{}", tail);
            let _ = std::io::stdout().flush();
        }
    }

    /// 简化循环执行用户消息（降级方案）
    ///
    /// 当 AgentLoop 不可用时使用此方法，
    /// 流程：
    /// 1. 添加用户消息到对话历史
    /// 2. 使用路由器自动选择模型，调用 route_and_chat() 或 route_and_chat_stream()
    /// 3. 如果响应包含工具调用，执行工具，添加工具结果到对话历史，回到步骤 2
    /// 4. 如果响应是纯文本，打印并添加到对话历史
    pub(crate) async fn process_via_simple_loop(
        &mut self,
        user_message: &str,
    ) -> anyhow::Result<()> {
        // 记录入轮时的历史长度：推理失败回滚时只移除本轮追加的消息，
        // 避免多轮 Plan Mode 下误删前几轮已累积的 tool_result（此前 pop 只删
        // 最后一条，可能删错对象导致历史错位、多轮 Plan 审批后执行丢上下文）
        let history_len_before = self.messages.len();
        // 添加用户消息
        self.messages.push(ChatMessage::user(user_message));

        // 显示路由信息
        if let Ok((provider_name, model_name)) = self.router.route_info(user_message) {
            println!("[路由] 提供商: {}, 模型: {}", provider_name, model_name);
        }

        // Agent 循环：推理 → 工具调用 → 推理 → ... 直到无工具调用
        let mut iteration = 0;

        loop {
            iteration += 1;
            if iteration > self.max_tool_iterations {
                println!(
                    "\n[警告] 达到最大工具调用迭代次数 ({})，停止循环",
                    self.max_tool_iterations
                );
                break;
            }

            // 构建推理请求
            let model = self.current_model.clone();
            let mut request = ChatRequest::new(&model, self.messages.clone());

            // 附加工具定义
            if !self.tools.is_empty() {
                request = request.with_tools(self.tools.clone());
            }

            // 设置最大输出 Token（使用默认 provider 的配置）
            let max_tokens = self
                .router
                .get_provider(self.router.default_provider_name().unwrap_or(""))
                .map(|p| p.max_output_tokens())
                .unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            // 如果启用了扩展思考且提供商支持，附加思考配置
            if self.extended_thinking.enabled {
                if let Some(provider) = self
                    .router
                    .get_provider(self.router.default_provider_name().unwrap_or(""))
                {
                    if provider.supports_extended_thinking() {
                        request = request.with_extended_thinking(self.extended_thinking.clone());
                    }
                }
            }

            // 尝试路由流式推理
            let (content, tool_calls) =
                match self.try_route_stream_inference(user_message, request).await {
                    Ok(result) => result,
                    Err(_) => {
                        // 路由流式失败，尝试路由非流式
                        match self
                            .try_route_non_stream_inference(user_message, true)
                            .await
                        {
                            Ok(result) => result,
                            Err(e2) => {
                                println!("\n[错误] 模型推理失败: {}", e2);
                                // 回滚本轮追加的消息（user + 本轮已生成的 assistant/tool_result），
                                // 避免多轮 Plan 下误留错位历史
                                self.messages.truncate(history_len_before);
                                return Ok(());
                            }
                        }
                    }
                };

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls.clone())
            };
            self.messages.push(assistant_msg);

            // 如果没有工具调用，打印最终回复并结束
            if tool_calls.is_empty() {
                // 流式模式下文本已在过程中打印，这里只需换行
                println!();
                break;
            }

            // 有工具调用，执行工具
            for tc in &tool_calls {
                let tool_name = &tc.function.name;
                let call_id = &tc.id;

                // 显示工具调用信息
                println!(
                    "\n[工具调用] {}({})",
                    tool_name,
                    truncate_str(&tc.function.arguments, 100)
                );

                // Plan Mode：不执行工具，记录为计划步骤
                if self.plan_mode {
                    // 获取工具的风险等级
                    let risk_level = self
                        .executor
                        .registry()
                        .get(tool_name)
                        .map(|t| format!("{:?}", t.risk_level))
                        .unwrap_or_else(|| "Unknown".to_string());

                    self.planned_steps.push(sinocode_core::agent::PlannedStep {
                        tool_name: tool_name.clone(),
                        args: tc.function.arguments.clone(),
                        risk_level,
                    });

                    // 添加模拟工具结果
                    let plan_feedback = format!(
                        "[Plan Mode] 工具调用 '{}' 已记录为计划步骤，等待审批后执行。",
                        tool_name
                    );
                    println!("[Plan Mode] {}", plan_feedback);
                    self.messages
                        .push(ChatMessage::tool_result(call_id, &plan_feedback));
                    continue;
                }

                // 解析工具参数；解析失败回传错误让模型修正，不能带空对象盲执行
                let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                    Ok(v) => v,
                    Err(e) => {
                        let err_msg = format!("工具参数 JSON 解析失败 ({}): {}", tool_name, e);
                        println!("[工具结果] {}", err_msg);
                        self.messages
                            .push(ChatMessage::tool_result(call_id, &err_msg));
                        continue;
                    }
                };

                // 执行工具
                let result = self.executor.execute(tool_name, &args).await;

                match result {
                    Ok(exec_result) => {
                        if exec_result.success {
                            println!(
                                "[工具结果] 成功 (耗时: {:.1}s)",
                                exec_result.duration_ms as f64 / 1000.0
                            );
                        } else {
                            println!(
                                "[工具结果] 失败: {}",
                                exec_result.error.as_deref().unwrap_or("未知错误")
                            );
                        }

                        // 将工具结果添加到对话历史
                        let result_content = if exec_result.success {
                            exec_result.content.unwrap_or_default()
                        } else {
                            format!(
                                "工具执行失败: {}",
                                exec_result.error.as_deref().unwrap_or("未知错误")
                            )
                        };
                        self.messages
                            .push(ChatMessage::tool_result(call_id, &result_content));
                    }
                    Err(e) => {
                        println!("[工具结果] 执行错误: {}", e);
                        self.messages.push(ChatMessage::tool_result(
                            call_id,
                            format!("工具执行错误: {}", e),
                        ));
                    }
                }
            }

            // 工具执行完毕，继续循环让模型处理工具结果
        }

        Ok(())
    }

    /// 尝试路由流式推理，返回 (内容文本, 工具调用列表)
    pub(crate) async fn try_route_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let stream = self
            .router
            .route_and_chat_stream(user_input, request)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?;
        self.collect_stream(stream).await
    }

    /// 尝试路由非流式推理
    ///
    /// `include_tools` 为 `false` 时不附加工具定义：审查/简化等一次性推理路径
    /// 没有工具执行方，模型返回的 tool_calls 若入历史会形成悬空引用。
    pub(crate) async fn try_route_non_stream_inference(
        &mut self,
        user_input: &str,
        include_tools: bool,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let model = self.current_model.clone();
        let mut request = ChatRequest::new(&model, self.messages.clone());

        if include_tools && !self.tools.is_empty() {
            request = request.with_tools(self.tools.clone());
        }
        let max_tokens = self
            .router
            .get_provider(self.router.default_provider_name().unwrap_or(""))
            .map(|p| p.max_output_tokens())
            .unwrap_or(4096);
        request = request.with_max_tokens(max_tokens);

        let response = self
            .router
            .route_and_chat(user_input, request)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?;

        // 更新 Token 统计
        self.total_prompt_tokens += response.usage.prompt_tokens as u64;
        self.total_completion_tokens += response.usage.completion_tokens as u64;

        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("模型返回空响应"))?;

        let content = choice.message.content.as_text();
        let tool_calls = choice.message.tool_calls.unwrap_or_default();

        // 非流式模式：一次性打印完整内容（经 markdown 渲染）
        print!("{}", MarkdownFormatter::render_once(&content));

        Ok((content, tool_calls))
    }

    /// 从流式响应中收集完整内容和工具调用
    pub(crate) async fn collect_stream(
        &mut self,
        mut stream: Box<
            dyn futures::Stream<Item = sinocode_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let mut content = String::new();
        let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        let mut in_thinking = false;
        let mut last_usage: Option<sinocode_models::types::Usage> = None;
        let mut md = MarkdownFormatter::new(); // 流式 markdown 渲染器（按行缓冲）

        while let Some(chunk_result) = stream.next().await {
            match chunk_result {
                Ok(chunk) => {
                    // 提取 usage（最后一个 chunk 可能包含）
                    if let Some(usage) = chunk.usage {
                        last_usage = Some(usage);
                    }

                    for choice in chunk.choices {
                        // 处理思考增量（灰色缩进显示）
                        if let Some(thinking_delta) = choice.delta.thinking {
                            if !in_thinking {
                                in_thinking = true;
                                // 使用 ANSI 灰色显示思考过程
                                print!("\x1b[90m  💭 ");
                            }
                            print!("{}", thinking_delta);
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
                        } else if in_thinking {
                            // 思考结束，恢复正常颜色
                            in_thinking = false;
                            println!("\x1b[0m");
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
                        }

                        // 处理文本增量：流式打印（经 markdown 渲染）
                        if let Some(token) = choice.delta.content {
                            content.push_str(&token);
                            let rendered = md.feed(&token);
                            if !rendered.is_empty() {
                                print!("{}", rendered);
                                // 刷新标准输出，确保实时显示
                                use std::io::Write;
                                let _ = std::io::stdout().flush();
                            }
                        }

                        // 处理工具调用增量
                        if let Some(deltas) = choice.delta.tool_calls {
                            for delta in deltas {
                                let entry =
                                    tool_calls_map
                                        .entry(delta.index)
                                        .or_insert_with(|| ToolCall {
                                            id: String::new(),
                                            call_type: "function".to_string(),
                                            function: sinocode_models::types::FunctionCall {
                                                name: String::new(),
                                                arguments: String::new(),
                                            },
                                        });

                                if let Some(id) = delta.id {
                                    if !id.is_empty() {
                                        entry.id = id;
                                    }
                                }
                                if let Some(name) = delta.name {
                                    if !name.is_empty() {
                                        entry.function.name = name;
                                    }
                                }
                                if let Some(args) = delta.arguments {
                                    entry.function.arguments.push_str(&args);
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    // 流式块错误，继续处理后续块
                    tracing::warn!("流式响应块错误: {}", e);
                }
            }
        }

        // 刷新最后一段未换行的 markdown 缓冲
        let tail = md.flush();
        if !tail.is_empty() {
            print!("{}", tail);
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }

        // 将工具调用按索引排序（按流式解析时的 index 键，而非 id 字符串）
        let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
        tool_calls.sort_by_key(|(idx, _)| *idx);
        let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();

        // 更新 Token 统计（流式响应）
        if let Some(usage) = last_usage {
            self.total_prompt_tokens += usage.prompt_tokens as u64;
            self.total_completion_tokens += usage.completion_tokens as u64;
        }

        Ok((content, tool_calls))
    }
}
