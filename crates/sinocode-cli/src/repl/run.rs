// =============================================================================
// SinoCode CLI - REPL 消息处理与流式推理
// =============================================================================

use super::*;

/// 停止并清除当前 REPL spinner（若在显示）。
fn stop_repl_spinner(spinner: &mut Option<spinner::Spinner>) {
    if let Some(s) = spinner.take() {
        s.stop();
    }
}

/// 工具执行阶段的 spinner 文案：run_command 明确写「命令执行中」，其它工具带上工具名。
fn repl_tool_activity_label(tool_name: &str) -> String {
    if tool_name == "run_command" {
        "命令执行中".to_string()
    } else {
        format!("执行工具 {tool_name} 中")
    }
}

/// 一轮事件流的产出：正文是否已实时输出 + 本轮做了什么 / 是否出错。
///
/// 2026-11-16 用户反馈「完成任务的总结不到位、不全面」：REPL 原来只在
/// `SessionStats` 事件里打一条「会话统计」（累计口径、且混进每轮耗时），
/// 既看不出本轮做了什么，也容易被误读成总账。现在改由轮次收尾统一打印
/// 「本轮完成总结」——`TurnEvents` 收集事件侧无法从累计统计推出的部分
/// （失败次数、错误标记、文件改动、待办进度），其余（token/费用/工具数/
/// 迭代）由前后 `SessionStats` 差值算出。
///
/// 2026-11-20 完善：对齐 GUI 总结卡片的「文件变动条」与任务进度，
/// 文件改动/待办快照与 TUI 共用 `turn_metrics` 口径（比 GUI 简洁：一行带过）。
#[derive(Debug, Default, Clone)]
pub(crate) struct TurnEvents {
    /// 正文是否已通过事件流实时输出（决定调用方是否兜底打印）
    pub content_streamed: bool,
    /// 本轮失败的工具调用次数（ToolCallFinished success=false 累计）
    pub tool_failures: u32,
    /// 本轮是否出现过 Error 事件
    pub had_error: bool,
    /// 本轮是否被用户主动中断（Ctrl+C）——总结文案不能报成「完成」
    pub interrupted: bool,
    /// 本轮文件改动（write/edit 成功结果，按路径去重 + 增删行数）
    pub files: crate::turn_metrics::TurnFileChanges,
    /// 本轮最近一次 TaskSteps 快照 (已完成步数, 总步数)；None = 本轮无清单
    pub task_steps: Option<(u32, u32)>,
    /// 当前目标条件快照（GoalUpdated；None condition = 已清除）。
    /// 完成总结里带一段「🎯 目标 …」，criteria 达成态权威 = Goal Judge。
    pub goal: Option<sinocode_core::goal_evaluator::GoalCondition>,
    /// 最近一次 Goal Judge 的逐条达成态（index 为 success_criteria 的 0 基下标）
    pub goal_evaluations: Vec<sinocode_core::goal_evaluator::JudgeCriterionEval>,
}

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
        // 终端窗口标题跟随当前会话标题；没有已命名会话时保持 REPL 默认标题。
        crate::terminal_title::sync_terminal_title(
            crate::terminal_title::CliSurface::Repl,
            self.session_title.as_deref(),
        );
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
        let saved_override_explicit = self.router.user_override_is_explicit();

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
        // 连同显式语义一起还原：命令临时换的模型撤销后，自动恢复写入的
        // override 不能因此被当成用户显式选择（会绕过提供商冷却）。
        self.router
            .restore_user_override(saved_override, saved_override_explicit);
        // 模型切换时重建过引擎，恢复覆盖值后再重建一次，绑定回原提供商
        if rebuilt {
            self.rebuild_agent_loop();
        }

        // 7. 移除注入的 system 消息（避免污染后续对话历史）
        // B5 全量复查：`run_turn` 返回的是 core 构建后的 prompt 历史（含系统层、
        // few-shot 示例与续写 nudge），按 `messages_len_before` 下标删一条已不可靠。
        // 改为按角色/标记过滤所有注入层，只留真实对话——与 TUI/Server/headless
        // 的 clean 口径一致。
        self.messages
            .retain(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"));
        // 引擎历史同步撤掉注入层，不撤回会永久留在引擎历史里污染后续每一轮。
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
    ///
    /// 解析规则：
    /// - `@image:<路径>`：路径到空白为止；紧跟的标点（`,` `.` 中文句读/右括号等）
    ///   不算路径、保留在正文里；
    /// - `@image:"<路径>"` / `@image:'<路径>'`：带引号，支持含空格的路径（Windows
    ///   `C:\Users\John Doe\...`、剪贴板临时图路径）；
    /// - 不再要求 `@image:` 前必须有空白：中文正文后直接粘贴（无空格）也能识别。
    pub(crate) fn extract_image_references(
        message: &str,
        project_root: &std::path::Path,
    ) -> (String, Vec<(String, String)>, Vec<String>) {
        use base64::Engine as _;
        let re = regex::Regex::new(
            r#"@image:(?:"(?P<dq>[^"]+)"|'(?P<sq>[^']+)'|(?P<bare>[^\s，。；：！？、）】」』》]+))"#,
        )
        .expect("固定正则");
        if !message.contains("@image:") {
            return (message.to_string(), Vec::new(), Vec::new());
        }
        let mut images = Vec::new();
        let mut errors = Vec::new();
        let mut out = String::new();
        let mut last = 0usize;
        for caps in re.captures_iter(message) {
            let whole = caps.get(0).expect("整体匹配必存在");
            let is_bare = caps.name("bare").is_some();
            let raw_full = caps
                .name("dq")
                .or_else(|| caps.name("sq"))
                .or_else(|| caps.name("bare"))
                .expect("path 组必存在")
                .as_str();
            // 裸路径紧跟的标点不属于文件名：剥离后保留在正文里
            let raw = if is_bare {
                raw_full.trim_end_matches(|c: char| {
                    matches!(
                        c,
                        ',' | '.'
                            | ';'
                            | ':'
                            | '!'
                            | '?'
                            | '，'
                            | '。'
                            | '；'
                            | '：'
                            | '！'
                            | '？'
                            | '）'
                            | ')'
                            | '】'
                            | ']'
                            | '」'
                            | '』'
                            | '》'
                    )
                })
            } else {
                raw_full
            };
            let trimmed_tail = raw_full.len() - raw.len();
            let consumed_end = whole.end() - trimmed_tail;
            // 保留匹配之前的正文，仅丢弃 "@image:xxx" 本体
            out.push_str(&message[last..whole.start()]);
            // 标记前已有空白、标记后紧跟空白 → 合并为一个空白，保持
            // "请看 @image:a.png 这张图" → "请看 这张图" 的既有口径
            let rest = &message[consumed_end..];
            last = if out.chars().last().is_some_and(char::is_whitespace) {
                match rest.chars().next() {
                    Some(first) if first.is_whitespace() => consumed_end + first.len_utf8(),
                    _ => consumed_end,
                }
            } else {
                consumed_end
            };
            if raw.is_empty() {
                continue;
            }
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

    /// 把本地图片路径格式化为 [`extract_image_references`] 可解析的 `@image:` 引用。
    /// 路径含空白、引号、中文标点或尾部 ASCII 标点时自动加引号（TUI Ctrl+V 剪贴板
    /// 图片落到 `%TEMP%` 时用户名可能带空格/标点；裸路径解析会在这些位置截断）。
    pub(crate) fn format_image_reference(path: &std::path::Path) -> String {
        let s = path.to_string_lossy();
        let needs_quotes = s.chars().any(|c| {
            c.is_whitespace()
                || c == '\''
                || matches!(
                    c,
                    '，' | '。'
                        | '；'
                        | '：'
                        | '！'
                        | '？'
                        | '、'
                        | '）'
                        | '】'
                        | '」'
                        | '』'
                        | '》'
                )
        }) || s
            .chars()
            .last()
            .is_some_and(|c| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']'));
        if s.contains('"') && !s.contains('\'') {
            format!("@image:'{s}'")
        } else if needs_quotes {
            format!("@image:\"{s}\"")
        } else {
            format!("@image:{s}")
        }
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

        // 不在启动期预落盘空会话文件：0 条消息的空壳会污染 /resume 列表并
        // 生成「怪名字」。会话文件改为首个任务事件或显式 /save 落盘时才创建；
        // TaskEventHost::open 对尚不存在的文件以空骨架接线，不报错。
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
        // 首轮 AI 命名的「是否首轮」基线：必须在任何本轮消息写入前读取，
        // 且只计**真实对话正文**（user/assistant）。启动时可能已注入
        // system 记忆提示，直接看 `is_empty()` 会把首轮误判成非首轮，
        // 会话名永远不更新（2026-12-01 排查）。
        let had_prior_history = self
            .messages
            .iter()
            .any(|m| matches!(m.role.as_str(), "user" | "assistant"));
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

            // 缓存路由键与软中断/手动压缩的定位键：REPL 的 App 侧会话 id
            // （attach_task_event_sink 生成）此前从未传给 AgentLoop，导致
            // `AgentLoop::prompt_cache_key()` 只能退回「每实例随机键」——
            // `/model`、`/reload` 等重建 AgentLoop 后键即变化，同会话请求
            // 落到不同缓存区（输入缓存命中率审计 2026-11-16）。有会话 id 时
            // 每轮 run 前同步，重建后也能立即恢复会话稳定键。
            if let Some(sid) = self.session_id.clone() {
                agent_loop.set_session_id(sid);
            }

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

            // 引擎归一 B2：改用 run_turn 跑完整 FSM（全 hooks + router/failover +
            // 审批 + 压缩），与 GUI 共用 run_inner；仍是 &mut self 的可复用实例，
            // 不需要每轮重建。done 信号在轮次结束时唤醒事件消费并退出。
            // 注意：event_tx 在 ToolExecutor 中有 clone，event channel 永远不会收到 None。
            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
            // 本轮完成总结的基线：agent_loop 会被 move 进 spawn，必须先取；
            // 轮次耗时从 run_turn 启动前开始算（与引擎内部 run_start 同量级）。
            let before_stats = agent_loop.session_stats();
            let turn_started = std::time::Instant::now();
            // 使用移除 @image: 标记后的文本（图片已走多模态块注入）
            let user_msg_owned = cleaned_message;
            let agent_handle = tokio::spawn(async move {
                let result = agent_loop.run_turn(user_msg_owned).await;
                let _ = done_tx.send(());
                // 将 agent_loop 和结果一起返回，避免丢失
                (agent_loop, result)
            });

            // 实时处理事件流输出（与 run_single 并发）
            let mut events = TurnEvents::default();
            if let Some(rx) = event_rx {
                events = self
                    .process_agent_events(rx, approval_tx.as_ref(), done_rx)
                    .await;
            } else {
                // 没有事件流，仍需等待 agent_handle 完成
                drop(approval_tx);
            }

            // 等待 run_turn 完成，取回 agent_loop 和结果
            let (mut returned_agent_loop, inner_result) = agent_handle
                .await
                .map_err(|e| anyhow::anyhow!("Agent 执行异常: {}", e))?;

            // 统计来自引擎累计值（session_stats），与 GUI 同源。成功/失败两条
            // 路径都要同步：否则失败轮次的累计增量会在下一轮的差值总结里重复计入。
            let after_stats = returned_agent_loop.session_stats();
            self.total_prompt_tokens = after_stats.total_input_tokens;
            self.total_completion_tokens = after_stats.total_output_tokens;
            self.total_cache_read_tokens = after_stats.cache_read_input_tokens;

            // Bug C1 修复：推理结束（无论成功失败）后清理取消令牌，
            // 避免下一轮 Ctrl+C 误触发已结束任务的 token
            if let Ok(mut guard) = self.agent_cancel_token.lock() {
                *guard = None;
            }

            // run_turn 直接返回 Err 时不一定发过 Error 事件；完成总结不能把它
            // 报成「✅ 本轮完成」。先把失败事实记进事件侧标记。
            let turn_errored = inner_result.is_err();
            match inner_result {
                Ok((output, messages)) => {
                    // run_turn 返回的是本轮结束时的历史克隆（不再抽空引擎内部），
                    // 同时同步进 ReplSession 供 /cost /save 等宿主视图使用。
                    self.messages = messages;

                    // 正文已由事件流（Token/InferenceComplete）实时输出；仅当
                    // 没流式输出时按 AgentOutput 兜底打印一次，避免重复。
                    if matches!(&output, AgentOutput::Error(_)) {
                        events.had_error = true;
                    }
                    if !events.content_streamed {
                        if let AgentOutput::Text(text) = &output {
                            let answer = text.trim();
                            if !answer.is_empty() {
                                println!();
                                print!("{}", MarkdownFormatter::render_once(answer));
                                println!();
                            }
                        } else if let AgentOutput::Error(err) = &output {
                            println!("\n[AgentLoop] 错误: {}", err);
                        }
                    }

                    // 将 AgentLoop 放回，并刷新审批 channel（run_turn 可复用实例）
                    self.approval_tx = returned_agent_loop.approval_sender();
                    self.agent_loop = Some(returned_agent_loop);
                }
                Err(e) => {
                    println!("\n[AgentLoop] 执行错误: {}", e);
                    // B5 全量复查：`run_turn` 不再抽空引擎内部历史（clone 返回），
                    // 错误路径下引擎仍持有本轮已产生的消息。宿主 `self.messages`
                    // 必须同步，否则 `/save`、`/agent` 的 set_messages 会用旧快照
                    // 反向覆盖引擎历史（旧 run_single 在两条路径都会同步）。
                    self.messages = returned_agent_loop.messages().to_vec();
                    // 引擎归一 B2：不再降级到无 hooks/router 的简化循环（那会
                    // 静默绕过 Gate 管控）。直接把引擎放回并带诊断报错，下一轮
                    // 仍是同一条完整引擎路径。
                    self.approval_tx = returned_agent_loop.approval_sender();
                    self.agent_loop = Some(returned_agent_loop);
                }
            }

            // 每轮收尾落盘（成功/失败都保存）：与 GUI 的「首轮 Completed 最终
            // 保存」同语义。此前 REPL 只在 /save 与退出时写盘，进程中途崩溃/
            // 被杀整轮对话全丢，且 AI 命名因会话文件不存在而永远跳过。
            // 空对话不写（避免 /resume 出现 0 条内容的空壳）；--no-save 跳过。
            self.persist_turn_to_store().await;

            // 首轮回复完成 → 长首条指令用 AI 概括会话名（与 GUI/TUI 同一
            // core 口径；短指令/非首轮/已人工命名时零开销跳过）。
            // 仅在本轮真正完成时触发：出错/被中断的轮次不命名。
            // 必须在上方落盘**之后**：概括函数只认已存在的会话文件。
            // best-effort：失败保留截取标题，不影响本轮收尾。
            if !self.no_save && !events.had_error && !events.interrupted && !turn_errored {
                let hook_manager = self
                    .plugin_runtime
                    .try_read()
                    .map(|rt| rt.hook_manager().clone())
                    .ok();
                if let Some(title) = crate::session_auto_title::auto_title_after_first_turn(
                    &self.router,
                    hook_manager.as_ref(),
                    self.session_id.as_deref(),
                    &self.current_model,
                    user_message,
                    had_prior_history,
                )
                .await
                {
                    // 终端标题跟随会话名（与 GUI 窗口名同语义）
                    self.session_title = Some(title.clone());
                    crate::terminal_title::sync_terminal_title(
                        crate::terminal_title::CliSurface::Repl,
                        self.session_title.as_deref(),
                    );
                    println!("[会话] 已命名：{title}");
                }
            }

            // 本轮完成总结：放在最终输出之后，避免「总结盖在答案前面」。
            // 数据 = 一轮前后 session_stats 的差值（token/费用/工具数/迭代）
            // + 事件侧计数（失败数/错误标记）。与 TUI 的 summary_rows 同源语义。
            events.had_error |= turn_errored;
            print_turn_summary(&events, &before_stats, &after_stats, turn_started.elapsed());
            Ok(())
        } else {
            // 引擎归一 B2：引擎未装配（配置缺失）时不再降级到第二套手写循环，
            // 明确报错，避免「hooks/router 静默失效」的假象。
            println!("[AgentLoop] 核心引擎未装配，无法执行（请检查模型提供商/API Key 配置）");
            Ok(())
        }
    }

    /// 每轮收尾把当前对话落盘（成功/失败路径共用，与 GUI 首轮 Completed
    /// 最终保存同语义）。
    ///
    /// 复用 `/save` 的 load-merge-save 构造（`build_session_data`）：保留
    /// 已有会话的创建时间/快照栈/任务事件流/条目树，只覆盖消息与上下文快照。
    /// 空对话不写（避免 /resume 出现 0 条内容的空壳）；`--no-save` 跳过；
    /// 文件存在但读不动时中止（与 /save 同款防覆盖护栏）。失败仅告警，
    /// 不影响本轮收尾。
    pub(crate) async fn persist_turn_to_store(&mut self) {
        if self.no_save || self.messages.is_empty() {
            return;
        }
        let Ok(store) = SessionStore::default_path() else {
            tracing::warn!("无法初始化会话存储，跳过本轮落盘");
            return;
        };
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        self.session_id = Some(session_id.clone());
        let existing = match store.load_existing(&session_id).await {
            Ok(existing) => existing,
            Err(e) => {
                tracing::warn!("会话 {session_id} 存在但读取失败，跳过本轮落盘以免覆盖: {e}");
                return;
            }
        };
        // 标题：已有会话保留原标题（build_session_data 内处理）；新会话用
        // 首条用户消息截取（与 /save 同口径），AI 概括随后按条件替换。
        let title = self
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| {
                let text = sinocode_core::session_store::strip_retrieved_context_blocks(
                    &m.content.as_text(),
                );
                let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                // 27 个汉字 / 52 个英文字母封顶（三端同一口径）。
                sinocode_core::session_title_ai::truncate_title(&one_line)
            })
            .filter(|t: &String| !t.trim().is_empty());
        let mut data = crate::slash::session::build_session_data(
            existing,
            session_id.clone(),
            title,
            self.messages.clone(),
            self.current_context_snapshot().await,
            crate::slash::session::runtime_entry_tree(self),
            sinocode_core::session::SessionStatus::WaitingForUser,
            crate::slash::session::runtime_goal_state(self),
        );
        if data.project_root.is_none() {
            data.project_root = Some(self.project_dir.to_string_lossy().into_owned());
        }
        match store.save_data(&data).await {
            Ok(()) => {
                // 会话落盘后标题才真正存在：窗口标题从默认切到会话标题。
                self.session_title = data.title.clone();
                crate::terminal_title::sync_terminal_title(
                    crate::terminal_title::CliSurface::Repl,
                    self.session_title.as_deref(),
                );
            }
            Err(e) => {
                tracing::warn!("本轮会话落盘失败（{session_id}）: {e}");
            }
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
    ) -> TurnEvents {
        use std::io::Write;

        // 推理进度指示器：在 token 流式输出间隙显示 spinner。
        // `activity` 记录当前真实阶段（思考中/命令执行中/执行工具 X 中/…），
        // 避免长时间等待命令或工具执行时仍误显示「思考中」。
        let mut spinner: Option<spinner::Spinner> = None;
        let mut activity = String::from("思考中");
        let mut last_token_time = std::time::Instant::now();
        const SPINNER_IDLE_MS: u64 = 2000; // 2秒无输出时显示 spinner
                                           // 独立节拍：长时间无事件（例如静默执行 run_command）时也能在 2 秒后
                                           // 亮出带真实阶段的 spinner，而不是只有收到下一个事件才检查。
        let mut spinner_tick = tokio::time::interval(std::time::Duration::from_millis(200));
        spinner_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut events = TurnEvents::default(); // 本轮产出（正文/失败数/是否出错）
        let mut md = MarkdownFormatter::new(); // 流式 markdown 渲染器（按行缓冲）

        'content_loop: loop {
            tokio::select! {
                    // Agent 已完成：进入排空模式，消费残余事件（2 秒超时）后退出
                    _ = &mut done_rx => {
                        self.drain_events(&mut rx, &mut spinner, &mut events, &mut md).await;
                        break 'content_loop;
                    }
                    _ = spinner_tick.tick() => {
                        if spinner.is_none()
                            && last_token_time.elapsed().as_millis() as u64 > SPINNER_IDLE_MS
                        {
                            spinner = Some(spinner::Spinner::start(&activity, true));
                        }
                    }
                    event = rx.recv() => {
                // 收到事件：
                let event = match event {
                    Some(ev) => ev,
                    None => break 'content_loop,
                };
                // 检查中断标志
                if !self.agent_running.load(Ordering::Relaxed) {
                    stop_repl_spinner(&mut spinner);
                    events.interrupted = true;
                    println!("\n[中断] 推理已取消");
                    break 'content_loop;
                }

                match event {
                    AgentStreamEvent::User { .. } => {
                        // 用户消息已在 prompt 中显示，无需重复输出
                    }
                    AgentStreamEvent::Token(text) => {
                        // 收到 token 时停止 spinner
                        stop_repl_spinner(&mut spinner);
                        activity = "生成回答中".to_string();
                        // 流式文本输出（经 markdown 渲染）
                        let rendered = md.feed(&text);
                        if !rendered.is_empty() {
                            print!("{}", rendered);
                            let _ = std::io::stdout().flush();
                        }
                        last_token_time = std::time::Instant::now();
                        events.content_streamed = true;
                    }
                    AgentStreamEvent::Thinking { content } => {
                        // 收到 thinking 时停止 spinner
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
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
                            stop_repl_spinner(&mut spinner);
                            last_token_time = std::time::Instant::now();
                            println!("\x1b[2m[AgentLoop] 状态变更: {} -> {}\x1b[0m", from, to);
                        }
                        tracing::debug!("[AgentLoop] 状态变更: {} -> {}", from, to);
                    }
                    AgentStreamEvent::InferenceComplete { content, has_tool_calls, prompt_tokens, completion_tokens, .. } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                        // 如果没有通过 Token 事件输出过内容，且 content 不为空，则显示内容
                        if !events.content_streamed && !content.is_empty() {
                            let mut rendered = md.feed(&content);
                            rendered.push_str(&md.flush());
                            print!("{}", rendered);
                            let _ = std::io::stdout().flush();
                            events.content_streamed = true;
                        }
                        if has_tool_calls {
                            println!("\n[AgentLoop] 推理完成，检测到工具调用");
                        }
                        // 显示 Token 使用量（如果可用）
                        if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
                            println!("[Token 使用: {} 输入 + {} 输出 = {} 总计]", p, c, p + c);
                        }
                    }
                    AgentStreamEvent::ToolCallStarted { call_id, tool_name, arguments } => {
                        stop_repl_spinner(&mut spinner);
                        // 工具执行阶段：spinner 若在 2 秒后重新出现，应显示真实阶段
                        // 而不是「思考中」。命令会打印工具调用横幅，这里先重置空闲计时。
                        activity = repl_tool_activity_label(&tool_name);
                        last_token_time = std::time::Instant::now();
                        events.files.on_call_started(&call_id, &tool_name, &arguments);
                        // 横幅下紧跟一行调用目的（与 TUI 卡片同口径）：参数再长也不用猜
                        let args_display = truncate_str(&arguments, 100);
                        for line in
                            crate::tool_intent::repl_lines(&tool_name, &args_display, &arguments)
                        {
                            println!("{line}");
                        }
                    }
                    AgentStreamEvent::ToolCallFinished { call_id: _, tool_name, success, duration_ms, error_message, .. } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                        if success {
                            println!("[工具结果] {} 成功 (耗时: {:.1}s)", tool_name, duration_ms as f64 / 1000.0);
                        } else {
                            // 本轮完成总结用：失败次数只有事件侧能数（SessionStats 无此字段）
                            events.tool_failures += 1;
                            // R-v1.0.308：失败时打印具体失败原因（不再只有"失败"二字）
                            let reason = error_message.as_deref().unwrap_or("原因未知");
                            println!("[工具结果] {} 失败 (耗时: {:.1}s): {}", tool_name, duration_ms as f64 / 1000.0, reason);
                        }
                        // 注意：这里不消费 files 配对表——成功写入的正文由成对的
                        // ToolCallResult（异步路径为 ToolExecuted）回填时消费，
                        // 提前移除会让那条正文找不到工具名而漏计。
                    }
                    // 引擎归一 B4：结果正文事件（与 ToolCallFinished 成对）。
                    // 完成总结的「改动 N 个文件（+A -R）」需要正文里的统计行/
                    // diff 段，这里累计；不打印（正文展示走 ToolExecuted 分支）。
                    AgentStreamEvent::ToolCallResult { call_id, success, content, .. } => {
                        // Result 事件不带工具名：turn_metrics 按 Started 配对补齐
                        events.files.on_call_finished(&call_id, "", success, &content);
                    }
                    AgentStreamEvent::CompactionPerformed { messages_before, messages_after, summary, manual, .. } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                        if manual {
                            println!("\n[AgentLoop] 上下文已压缩: {} → {} 条消息", messages_before, messages_after);
                        } else {
                            println!(
                                "\n[AgentLoop] 会话上下文已自动压缩。（{} → {} 条消息）",
                                messages_before, messages_after
                            );
                        }
                        if let Some(s) = summary {
                            // 仅打印摘要头（首行），避免刷屏；摘要全文已持久化
                            let head = s.lines().next().unwrap_or(&s).trim();
                            println!("[AgentLoop] 压缩摘要: {}", head);
                        }
                    }
                    AgentStreamEvent::IterationProgress { current, max } => {
                        if self.verbose {
                            stop_repl_spinner(&mut spinner);
                            last_token_time = std::time::Instant::now();
                            println!("\x1b[2m[AgentLoop] 迭代进度: {}/{}\x1b[0m", current, max);
                        }
                        tracing::debug!("[AgentLoop] 迭代进度: {}/{}", current, max);
                    }
                    AgentStreamEvent::ApprovalRequired { tools } => {
                        stop_repl_spinner(&mut spinner);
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
                                    // v1.0.655：write_file 收编进 edit_file，按参数形态分流：
                                    // 有 content 走全文覆盖 diff，有 old_str/new_str 走查找替换 diff。
                                    if let Some(new_content) = args_value.get("content").and_then(|v| v.as_str()) {
                                        let old_content = diff_preview::read_file_content(path);
                                        diff_preview::print_diff_preview(
                                            &diff_preview::render_write_diff(
                                                path,
                                                old_content.as_deref(),
                                                new_content,
                                            )
                                        );
                                    } else {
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
                        // 用户在提示符期间可能停留很久：批准结果提交后再重置空闲计时，
                        // 免得刚回到事件循环就立刻冒出「等待确认」spinner。
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                    }
                    AgentStreamEvent::Done { output } => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        // 终态是 Error 时完成总结必须显示「本轮结束（有错误）」
                        if matches!(output, AgentOutput::Error(_)) {
                            events.had_error = true;
                        }
                        // 如果之前没有通过 Token 或 InferenceComplete 输出内容，则显示最终输出
                        if !events.content_streamed {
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
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        events.had_error = true;
                        println!("\n[AgentLoop] 错误: {}", msg);
                    }
                    AgentStreamEvent::Warning(msg) => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("\n[AgentLoop] 警告: {}", msg);
                    }
                    AgentStreamEvent::System(msg) => {
                        // R-FIX-2026-10-12：斜杠系统命令（/clear /save /export 等）的执行回执
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("\n[系统] {}", msg);
                    }
                    AgentStreamEvent::PermissionRequired { tools, grants } => {
                        stop_repl_spinner(&mut spinner);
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
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                    }
                    AgentStreamEvent::PlanGenerated { plan_path, content } => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("\n📋 计划已生成: {}", plan_path);
                        println!("{}", truncate_str(&content, 500));
                    }
                    AgentStreamEvent::PlanApproved { steps } => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("\n✅ 计划已批准，共 {} 个步骤", steps);
                    }
                    AgentStreamEvent::PlanRejected => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("\n❌ 计划已拒绝");
                    }
                    AgentStreamEvent::ReviewStarted { dimension } => {
                        stop_repl_spinner(&mut spinner);
                        activity = format!("正在自动审查：{dimension}");
                        last_token_time = std::time::Instant::now();
                        println!("📋 审查维度: {} ...", dimension);
                    }
                    AgentStreamEvent::ReviewCompleted { dimension, score, issue_count } => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("📋 审查完成: {} (评分: {}/10, 问题: {} 个)", dimension, score, issue_count);
                    }
                    AgentStreamEvent::ReviewSummary { markdown } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                        println!("\n{}\n", markdown);
                    }
                    AgentStreamEvent::SimplifyStarted { file_path } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "正在简化分析".to_string();
                        last_token_time = std::time::Instant::now();
                        println!("🔧 简化分析: {} ...", file_path);
                    }
                    AgentStreamEvent::SimplifyCompleted { file_path, suggestion_count, lines_savable } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                        println!("🔧 简化完成: {} ({} 个建议, 可节省 {} 行)", file_path, suggestion_count, lines_savable);
                    }
                    AgentStreamEvent::CommandOutput { stream_type, line } => {
                        // 命令输出到达时先停掉 spinner（否则会与输出行互相覆盖），
                        // 静止 2 秒后以「命令执行中」重新出现。
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        // 流式命令输出：stdout 正常显示，stderr 用黄色提示
                        if stream_type == "stderr" {
                            println!("\x1b[33m{}\x1b[0m", line);
                        } else {
                            println!("{}", line);
                        }
                        let _ = std::io::stdout().flush();
                    }
                    AgentStreamEvent::RuleTriggered { rule_name, matched_text, reminder, trigger_count } => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        println!("\x1b[33m⚠ 流式规则 '{}' 触发（第{}次）\x1b[0m", rule_name, trigger_count);
                        println!("\x1b[33m  匹配: {}\x1b[0m", matched_text);
                        println!("\x1b[36m  提醒: {}\x1b[0m", reminder);
                        println!("\x1b[33m  正在注入规则并重试...\x1b[0m");
                    }
                    AgentStreamEvent::SessionStats { total_input_tokens, total_output_tokens, total_cost_usd, tool_call_count, per_tool_token_stats: _, iteration_count: _, elapsed_duration_ms: _ } => {
                        stop_repl_spinner(&mut spinner);
                        last_token_time = std::time::Instant::now();
                        // 会话**累计**口径（token / 费用 / 工具数跨轮累计）。每轮
                        // 「做了什么」的完成总结由轮次收尾的 `print_turn_summary`
                        // 单独打印——原来把本轮的 iteration/耗时混进这行累计值里，
                        // 用户反馈「总结不到位、不全面」且容易误读成总账。
                        println!("\x1b[2m📊 会话累计: {} 入 / {} 出 tokens, ${:.4}, {} 次工具调用\x1b[0m",
                            total_input_tokens, total_output_tokens, total_cost_usd, tool_call_count);
                    }
                    AgentStreamEvent::InferenceStart { model_name, iteration, .. } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "思考中".to_string();
                        last_token_time = std::time::Instant::now();
                        if let Some(m) = model_name {
                            println!("\x1b[2m🤖 推理开始: {} (第 {} 轮)\x1b[0m", m, iteration + 1);
                        } else {
                            println!("\x1b[2m🤖 推理开始 (第 {} 轮)\x1b[0m", iteration + 1);
                        }
                    }
                    AgentStreamEvent::TaskSteps { steps, current } => {
                        // 完成总结用：只留本轮最近一次快照（不打印清单本体）
                        events.task_steps =
                            Some((current.min(steps.len()) as u32, steps.len() as u32));
                        // 任务进度步骤（verbose 模式下显示）
                        if self.verbose {
                            stop_repl_spinner(&mut spinner);
                            last_token_time = std::time::Instant::now();
                            println!("\x1b[2m📋 任务进度: {}/{} 步\x1b[0m", current, steps.len());
                            for (i, step) in steps.iter().enumerate() {
                                let marker = if i < current { "✅" } else { "⬜" };
                                println!("  {} {}. {}", marker, i + 1, step);
                            }
                        }
                    }
                    AgentStreamEvent::GoalUpdated { condition, criteria_evaluations } => {
                        // 完成总结用：目标快照 + judge 达成态（不逐条打印，
                        // verbose 下给一行提示；详情走 /goal status）
                        events.goal = condition.clone();
                        events.goal_evaluations = criteria_evaluations;
                        if self.verbose {
                            stop_repl_spinner(&mut spinner);
                            last_token_time = std::time::Instant::now();
                            match &condition {
                                Some(goal) => println!(
                                    "\x1b[2m🎯 目标更新: {}{}\x1b[0m",
                                    goal.description,
                                    if goal.completed { "（已完成）" } else { "" }
                                ),
                                None => println!("\x1b[2m🎯 目标已清除\x1b[0m"),
                            }
                        }
                    }
                    AgentStreamEvent::StreamKeepalive { .. } => {
                        // 流式心跳事件：CLI 无需处理，保持连接活跃即可
                    }
                    // v1.0.433：并行子代理（run_subagents_parallel）整批结束前不发 ToolCallFinished，
                    // 否则 CLI 上会出现长时间只有一行「工具调用」的空白。这里把运行期进度也打出来。
                    AgentStreamEvent::SubagentProgress { name, completed, total, success, detail } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "等待子代理".to_string();
                        last_token_time = std::time::Instant::now();
                        let mark = if success { "✅" } else { "❌" };
                        let tail = if detail.is_empty() {
                            String::new()
                        } else {
                            format!(" — {}", truncate_str(&detail, 120))
                        };
                        println!("\x1b[2m{} 子代理 {} 完成 {}/{}{}\x1b[0m", mark, name, completed, total, tail);
                    }
                    AgentStreamEvent::SubagentStep { name, completed, total, action } => {
                        stop_repl_spinner(&mut spinner);
                        activity = "等待子代理".to_string();
                        last_token_time = std::time::Instant::now();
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
                        ..
                    } => {
                        stop_repl_spinner(&mut spinner);
                        activity = if async_pending {
                            "等待后台任务".to_string()
                        } else {
                            "思考中".to_string()
                        };
                        last_token_time = std::time::Instant::now();
                        // v1.0.384：run_single 路径现在同时发 ToolCallFinished，
                        // 失败原因统一由 Finished 分支打印一次，此处错误时不再重复输出。
                        //
                        // v1.0.447：异步工具的**占位**结果不能报成「执行完成」——
                        // 它只是「已派出后台任务」，真正的结果会在完成时再发一条。
                        //
                        // 完成总结：异步完成路径没有 ToolCallResult，正文在这里
                        // （占位不算改动）。同步路径的正文已由 ToolCallResult 消费
                        // 过配对，这里再喂会因配对已移除而跳过，不会重复累计。
                        if !async_pending {
                            events
                                .files
                                .on_call_finished("", &tool_name, !is_error, &result);
                        }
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
                            // §9.22：写文件类工具把「已应用的变更」直接画出来（行号 + 色条），
                            // 与 TUI 卡片同一份解析（sinocode_tools::diff_view）。此时首行
                            // 通常就是 diff 段头，画了 diff 就不再重复打首行。
                            match diff_preview::render_applied_change_diff(&tool_name, &result) {
                                Some(rendered) => diff_preview::print_diff_preview(&rendered),
                                None => {
                                    if !first_line.is_empty() {
                                        println!("\x1b[90m  │ {}\x1b[0m", first_line);
                                    }
                                }
                            }
                        }
                    }
                    // 引擎归一 B0：ToolCallDelta / MessagesSynced 是给 TUI/Server
                    // adapter 用的实时展示/回灌事件，REPL 默认收不到；收到也不输出。
                    _ => {}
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
        // 返回本轮产出（正文是否已实时输出 + 失败数/错误标记），供调用方
        // 决定是否兜底打印，并据此打印「本轮完成总结」。
        events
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
        events: &mut TurnEvents,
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
                    events.content_streamed = true;
                }
                AgentStreamEvent::Error(msg) => {
                    events.had_error = true;
                    println!("\n[AgentLoop] 错误: {}", msg);
                }
                AgentStreamEvent::ToolCallFinished { success, .. } => {
                    if !success {
                        events.tool_failures += 1;
                    }
                    // 这里**不动** files 配对表：成功写入的正文由成对的
                    // ToolCallResult（异步路径为 ToolExecuted）回填时消费，
                    // 提前移除配对会让那条正文找不到工具名而漏计。
                }
                // 排空阶段的成对事件同样要进本轮度量，否则收尾前最后几次
                // 写入/清单更新会从完成总结里漏掉
                AgentStreamEvent::ToolCallStarted {
                    call_id,
                    tool_name,
                    arguments,
                } => {
                    events
                        .files
                        .on_call_started(&call_id, &tool_name, &arguments);
                }
                AgentStreamEvent::ToolCallResult {
                    call_id,
                    success,
                    content,
                    ..
                } => {
                    events
                        .files
                        .on_call_finished(&call_id, "", success, &content);
                }
                AgentStreamEvent::ToolExecuted {
                    tool_name,
                    result,
                    is_error,
                    async_pending,
                    ..
                } => {
                    // 异步完成路径没有 ToolCallResult，正文在这里（占位不算）
                    if !async_pending {
                        events
                            .files
                            .on_call_finished("", &tool_name, !is_error, &result);
                    }
                }
                AgentStreamEvent::TaskSteps { steps, current } => {
                    events.task_steps = Some((current.min(steps.len()) as u32, steps.len() as u32));
                }
                AgentStreamEvent::GoalUpdated {
                    condition,
                    criteria_evaluations,
                } => {
                    events.goal = condition;
                    events.goal_evaluations = criteria_evaluations;
                }
                AgentStreamEvent::Done { output } => {
                    if matches!(&output, AgentOutput::Error(_)) {
                        events.had_error = true;
                    }
                    if !events.content_streamed {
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

    /// 尝试路由流式推理，返回 (内容文本, 工具调用列表)
    ///
    /// 引擎归一 B2：走 core 的 gated_lightweight_chat_stream，补 PrepareRequest
    /// Gate deny/modify；仍保留流式输出与 router 路由语义。
    pub(crate) async fn try_route_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let hook_manager = self
            .plugin_runtime
            .try_read()
            .map(|rt| rt.hook_manager().clone())
            .unwrap_or_else(|_| Arc::new(RwLock::new(sinocode_plugins::hooks::HookManager::new())));
        let stream = sinocode_core::gated_lightweight_chat_stream(
            &self.router,
            Some(&hook_manager),
            self.session_id.as_deref(),
            request,
            user_input,
        )
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;
        self.collect_stream(stream).await
    }

    /// 尝试路由非流式推理
    ///
    /// `include_tools` 为 `false` 时不附加工具定义：审查/简化等一次性推理路径
    /// 没有工具执行方，模型返回的 tool_calls 若入历史会形成悬空引用。
    /// 引擎归一 B2：同样过 PrepareRequest Gate（含 failover）。
    pub(crate) async fn try_route_non_stream_inference(
        &mut self,
        _user_input: &str,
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

        let hook_manager = self
            .plugin_runtime
            .try_read()
            .map(|rt| rt.hook_manager().clone())
            .unwrap_or_else(|_| Arc::new(RwLock::new(sinocode_plugins::hooks::HookManager::new())));
        let response = sinocode_core::gated_lightweight_chat(
            &self.router,
            Some(&hook_manager),
            self.session_id.as_deref(),
            request,
        )
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;

        // 更新 Token 统计
        self.total_prompt_tokens += response.usage.prompt_tokens as u64;
        self.total_completion_tokens += response.usage.completion_tokens as u64;
        self.total_cache_read_tokens += response.usage.cache_read_input_tokens as u64;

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
            self.total_cache_read_tokens += usage.cache_read_input_tokens as u64;
        }

        Ok((content, tool_calls))
    }
}

/// 打印「本轮完成总结」：状态 · 耗时 · token 增量 · 费用增量 · 工具调用（失败）
/// · 文件改动（+增 -删）· 待办进度 · 迭代轮数
///
/// 2026-11-16 用户反馈「完成任务的总结不到位、不全面」（REPL 同一问题）：
/// 原实现只有一条混用累计口径的「会话统计」。这里用一轮前后 `session_stats`
/// 的差值给出**本轮**做了什么，并在最终输出之后打印，不抢答案的位置。
/// 2026-11-20 完善：对齐 GUI 总结卡片的信息面（文件变动条 + 任务进度），
/// 但保持单行精简——GUI 用卡片展开明细，REPL/TUI 一行带过。
fn print_turn_summary(
    events: &TurnEvents,
    before: &sinocode_core::SessionStats,
    after: &sinocode_core::SessionStats,
    elapsed: std::time::Duration,
) {
    println!(
        "\n\x1b[2m📊 {}\x1b[0m",
        turn_summary_line(events, before, after, elapsed)
    );
}

/// 拼出「本轮完成总结」正文（无 ANSI、无前缀），便于单测钉住口径。
fn turn_summary_line(
    events: &TurnEvents,
    before: &sinocode_core::SessionStats,
    after: &sinocode_core::SessionStats,
    elapsed: std::time::Duration,
) -> String {
    let in_delta = after
        .total_input_tokens
        .saturating_sub(before.total_input_tokens);
    let out_delta = after
        .total_output_tokens
        .saturating_sub(before.total_output_tokens);
    let cache_read_delta = after
        .cache_read_input_tokens
        .saturating_sub(before.cache_read_input_tokens);
    let cost_delta = (after.total_cost_usd - before.total_cost_usd).max(0.0);
    let tool_delta = after.tool_call_count.saturating_sub(before.tool_call_count);
    // `iteration_count` 每轮在 core 归零（run_loop.rs 的 run_turn 重置），
    // 直接就是本轮迭代轮数；不要拿它做差。
    let iterations = after.iteration_count;

    let mut parts: Vec<String> = vec![crate::turn_metrics::fmt_elapsed(elapsed)];
    if in_delta > 0 || out_delta > 0 {
        parts.push(format!(
            "↑{} ↓{} tokens",
            crate::turn_metrics::fmt_tokens_k(in_delta),
            crate::turn_metrics::fmt_tokens_k(out_delta)
        ));
    }
    // 输入缓存命中率：分母用与 core 记账一致的计费输入（in_delta），
    // provider 未上报缓存时不显示，避免把「不支持缓存」误报成 0%。
    if let Some(seg) = crate::turn_metrics::fmt_cache_hit(cache_read_delta, in_delta) {
        parts.push(seg);
    }
    if cost_delta > 0.0 {
        parts.push(format!("${cost_delta:.4}"));
    }
    if tool_delta > 0 {
        let mut s = format!("{tool_delta} 次工具调用");
        if events.tool_failures > 0 {
            s.push_str(&format!("（{} 次失败）", events.tool_failures));
        }
        parts.push(s);
    }
    // 文件改动（GUI「文件变动条」的单行精简版；与 TUI 明细行同口径）
    let (added, removed) = events.files.line_stats();
    if let Some(seg) =
        crate::turn_metrics::fmt_file_change(events.files.files_changed(), added, removed)
    {
        parts.push(seg);
    }
    // 待办进度：只报本轮真的收到过的清单快照（历史任务的清单不冒充本轮成果）
    if let Some((done, total)) = events.task_steps {
        if total > 0 {
            parts.push(format!("待办 {done}/{total} 步"));
        }
    }
    // 目标进度：GoalUpdated 是低频持久事件（run_turn 入口也会广播），
    // 有目标就带一段；criteria 达成态权威 = judge，未评估不计入分子。
    if let Some(goal) = &events.goal {
        let mut seg = format!("🎯 目标「{}」", goal.description);
        if goal.completed {
            seg.push_str("已完成");
        } else if !goal.success_criteria.is_empty() {
            let met = events
                .goal_evaluations
                .iter()
                .filter(|e| e.met && e.index < goal.success_criteria.len())
                .count();
            seg.push_str(&format!("条件 {met}/{} 达成", goal.success_criteria.len()));
        }
        parts.push(seg);
    }
    if iterations > 0 {
        parts.push(format!("{iterations} 轮迭代"));
    }
    let label = if events.interrupted {
        "⏹ 本轮已停止"
    } else if events.had_error {
        "⚠ 本轮结束（有错误）"
    } else {
        "✅ 本轮完成"
    };
    format!("{label}: {}", parts.join(" · "))
}

#[cfg(test)]
mod turn_summary_tests {
    use super::*;

    fn stats(
        input: u64,
        output: u64,
        cost: f64,
        tools: u64,
        iterations: usize,
    ) -> sinocode_core::SessionStats {
        sinocode_core::SessionStats {
            total_input_tokens: input,
            total_output_tokens: output,
            total_cost_usd: cost,
            tool_call_count: tools,
            iteration_count: iterations,
            ..Default::default()
        }
    }

    /// 总结取「本轮」差值：token/费用/工具数都是 after-before，迭代直接用
    /// after（core 每轮归零），不能把累计值当成这一轮的工作量。
    #[test]
    fn turn_summary_uses_per_turn_deltas() {
        let before = stats(1_000, 200, 0.01, 4, 0);
        let after = stats(2_200, 540, 0.0123, 9, 3);
        let events = TurnEvents {
            content_streamed: true,
            tool_failures: 1,
            ..Default::default()
        };
        let line = turn_summary_line(&events, &before, &after, std::time::Duration::from_secs(12));
        assert_eq!(
            line,
            "✅ 本轮完成: 12s · ↑1.2k ↓340 tokens · $0.0023 · 5 次工具调用（1 次失败） · 3 轮迭代"
        );
    }

    /// 输入缓存命中率按本轮差值计算（缓存读增量 / 计费输入增量），
    /// provider 未上报缓存（增量 0）时不画段，不把「不支持」误报成 0%。
    #[test]
    fn turn_summary_reports_cache_hit_rate() {
        let before = sinocode_core::SessionStats {
            cache_read_input_tokens: 100,
            ..stats(1_000, 0, 0.0, 0, 0)
        };
        let after = sinocode_core::SessionStats {
            cache_read_input_tokens: 820,
            ..stats(1_800, 50, 0.0, 1, 1)
        };
        let line = turn_summary_line(
            &TurnEvents::default(),
            &before,
            &after,
            std::time::Duration::from_secs(2),
        );
        assert_eq!(
            line,
            "✅ 本轮完成: 2s · ↑800 ↓50 tokens · 缓存命中 90% · 1 次工具调用 · 1 轮迭代"
        );
    }

    /// 出错轮次换红色语义文案；没有任何增量时只留状态 + 耗时（不画空段）。
    #[test]
    fn turn_summary_reports_errors_and_omits_empty_segments() {
        let s = stats(0, 0, 0.0, 0, 0);
        let events = TurnEvents {
            had_error: true,
            ..Default::default()
        };
        let line = turn_summary_line(&events, &s, &s, std::time::Duration::from_secs(125));
        assert_eq!(line, "⚠ 本轮结束（有错误）: 2m 05s");
    }

    /// 「总结参考 GUI 但更简洁」的回归：文件改动带增删行数、待办进度入行，
    /// 与 TUI 明细行同口径（turn_metrics 单一来源）。
    #[test]
    fn turn_summary_includes_file_changes_and_todo_progress() {
        let before = stats(0, 0, 0.0, 0, 0);
        let after = stats(1_000, 100, 0.0, 3, 2);
        let mut events = TurnEvents::default();
        // 两个文件：a.rs 编辑两次（行数累计、文件数去重）+ b.rs 新建
        events
            .files
            .on_call_started("c1", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        events.files.on_call_finished(
            "c1",
            "",
            true,
            "文件: src/a.rs\n变更统计: 新增 7 行, 删除 1 行",
        );
        events
            .files
            .on_call_started("c2", "edit_file", r#"{"file_path":"src/a.rs"}"#);
        events.files.on_call_finished(
            "c2",
            "",
            true,
            "文件: src/a.rs\n变更统计: 新增 3 行, 删除 2 行",
        );
        events
            .files
            .on_call_started("c3", "edit_file", r#"{"file_path":"src/b.rs"}"#);
        events.files.on_call_finished(
            "c3",
            "",
            true,
            "成功写入文件: src/b.rs\n变更统计: 新增 10 行, 删除 0 行",
        );
        events.task_steps = Some((3, 4));
        let line = turn_summary_line(&events, &before, &after, std::time::Duration::from_secs(5));
        assert_eq!(
            line,
            "✅ 本轮完成: 5s · ↑1.0k ↓100 tokens · 3 次工具调用 · 改动 2 个文件（+20 -3） · 待办 3/4 步 · 2 轮迭代"
        );
    }

    /// 用户 Ctrl+C 中断的轮次不能报成「完成」；中断优先于错误文案。
    #[test]
    fn turn_summary_reports_interruption() {
        let s = stats(0, 0, 0.0, 0, 0);
        let events = TurnEvents {
            interrupted: true,
            ..Default::default()
        };
        let line = turn_summary_line(&events, &s, &s, std::time::Duration::from_secs(8));
        assert_eq!(line, "⏹ 本轮已停止: 8s");
    }

    /// 目标进度入总结行：有目标就带「🎯 目标 …」段；criteria 达成态
    /// 权威 = judge（未评估不计入分子），completed 时直接报已完成。
    #[test]
    fn turn_summary_includes_goal_progress() {
        let s = stats(0, 0, 0.0, 0, 0);
        let mut goal = sinocode_core::goal_evaluator::GoalCondition::custom(
            "修复主循环缺陷",
            vec!["测试通过".to_string(), "已发布".to_string()],
        );
        let events = TurnEvents {
            goal: Some(goal.clone()),
            goal_evaluations: vec![sinocode_core::goal_evaluator::JudgeCriterionEval {
                index: 0,
                met: true,
                reason: "workspace 测试绿".to_string(),
            }],
            ..Default::default()
        };
        let line = turn_summary_line(&events, &s, &s, std::time::Duration::from_secs(3));
        assert_eq!(
            line,
            "✅ 本轮完成: 3s · 🎯 目标「修复主循环缺陷」条件 1/2 达成"
        );
        goal.completed = true;
        let events = TurnEvents {
            goal: Some(goal),
            ..Default::default()
        };
        let line = turn_summary_line(&events, &s, &s, std::time::Duration::from_secs(3));
        assert_eq!(line, "✅ 本轮完成: 3s · 🎯 目标「修复主循环缺陷」已完成");
    }

    /// 无 criteria 的目标只报描述，不画「条件 0/0」空段；无目标不画段。
    #[test]
    fn turn_summary_goal_without_criteria_and_absent() {
        let s = stats(0, 0, 0.0, 0, 0);
        let events = TurnEvents {
            goal: Some(sinocode_core::goal_evaluator::GoalCondition::custom(
                "只有描述",
                vec![],
            )),
            ..Default::default()
        };
        let line = turn_summary_line(&events, &s, &s, std::time::Duration::from_secs(1));
        assert_eq!(line, "✅ 本轮完成: 1s · 🎯 目标「只有描述」");
        let line = turn_summary_line(
            &TurnEvents::default(),
            &s,
            &s,
            std::time::Duration::from_secs(1),
        );
        assert_eq!(line, "✅ 本轮完成: 1s");
    }

    /// 工具执行阶段的 spinner 文案必须区分命令与普通工具，不能套用「思考中」。
    #[test]
    fn spinner_activity_label_distinguishes_command_and_tool() {
        assert_eq!(repl_tool_activity_label("run_command"), "命令执行中");
        assert_eq!(
            repl_tool_activity_label("read_file"),
            "执行工具 read_file 中"
        );
    }

    /// 无文件改动/无清单时不画「改动 0 个文件」「待办 0/0」空段。
    #[test]
    fn turn_summary_omits_zero_file_and_todo_segments() {
        let before = stats(0, 0, 0.0, 0, 0);
        let after = stats(100, 10, 0.0, 1, 1);
        let events = TurnEvents {
            task_steps: Some((0, 0)),
            ..Default::default()
        };
        let line = turn_summary_line(&events, &before, &after, std::time::Duration::from_secs(1));
        assert_eq!(
            line,
            "✅ 本轮完成: 1s · ↑100 ↓10 tokens · 1 次工具调用 · 1 轮迭代"
        );
    }

    /// 时长与 token 数的格式化已收敛到 turn_metrics（REPL 总结行口径：
    /// 小时段省略秒；TUI 实时行保留秒是另一档粒度，见 chat_doc::format_elapsed）。
    #[test]
    fn elapsed_and_token_formatting() {
        use crate::turn_metrics::{fmt_elapsed, fmt_tokens_k};
        assert_eq!(fmt_elapsed(std::time::Duration::from_secs(43)), "43s");
        assert_eq!(fmt_elapsed(std::time::Duration::from_secs(125)), "2m 05s");
        assert_eq!(fmt_elapsed(std::time::Duration::from_secs(3_843)), "1h 04m");
        assert_eq!(fmt_tokens_k(856), "856");
        assert_eq!(fmt_tokens_k(12_345), "12.3k");
        assert_eq!(fmt_tokens_k(123_456), "123k");
    }
}
