// =============================================================================
// SinoCode Core - Subagent 子代理推理循环（含 fork / inline 与流式收集）
// =============================================================================

use super::*;

impl SubagentManager {
    /// 运行子代理的 Agent Loop
    ///
    /// 独立于主对话，拥有自己的对话历史和工具集。
    /// 根据 execution_mode 选择不同的执行路径：
    /// - Inline: 同进程执行（默认）
    /// - Fork: 派生独立子进程执行，结果通过 stdout JSON 返回
    pub(super) async fn run_agent_loop(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<SubagentRunOutcome> {
        match &config.execution_mode {
            SubagentExecutionMode::Fork => {
                info!("子代理 [{}] 使用 Fork 模式执行", id);
                self.run_agent_loop_fork(id, config, task).await
            }
            SubagentExecutionMode::Inline => self.run_agent_loop_inline(id, config, task).await,
        }
    }

    /// 推理中断时的收尾：已完成轮次的真实账本必须随失败原因一起带回。
    ///
    /// 走 `Err` 时 `iterations` / token / 落盘账本全部随 `CoreError` 蒸发，
    /// `execute` 只能填 0，父代理看到「0 轮 / 0 token」会认定子代理什么都没
    /// 干而整批重做——已完成的 5 轮工作和已烧掉的 token 凭空消失。
    fn aborted_outcome(
        err: CoreError,
        input_tokens: usize,
        output_tokens: usize,
        iterations: usize,
        files_written: Vec<String>,
        write_failures: usize,
    ) -> SubagentRunOutcome {
        SubagentRunOutcome {
            output: String::new(),
            input_tokens,
            output_tokens,
            iterations,
            files_written,
            write_failures,
            abort_reason: Some(err.to_string()),
            structured: None,
        }
    }

    /// Fork worker 回传的 token 拆分兼容：旧版 worker 未输出拆分字段时，
    /// 总量不能漏，整体计入输入（拆分粒度以同版本 worker 为准）。
    fn fork_token_split(result: &SubagentResult) -> (usize, usize) {
        if result.input_tokens_used == 0 && result.output_tokens_used == 0 && result.tokens_used > 0
        {
            (result.tokens_used, 0)
        } else {
            (result.input_tokens_used, result.output_tokens_used)
        }
    }

    /// Fork 模式执行：派生独立子进程运行子代理。
    ///
    /// 通过 `sinocode subagent-worker <config.json> <task>` 派生子进程，
    /// 子进程在独立地址空间内执行 Agent Loop，结果通过 stdout 末行 JSON 返回。
    /// 父进程使用 Job Object（Windows）/ kill_on_drop（Unix）保证超时或取消时
    /// 整个进程树被回收。
    pub(super) async fn run_agent_loop_fork(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<SubagentRunOutcome> {
        use std::io::Write;
        use std::process::Stdio;

        // ── 1. 序列化 SubagentConfig 到临时文件 ──
        let temp_dir = std::env::temp_dir();
        let config_path = temp_dir.join(format!(
            "sinocode-subagent-{}-{}.json",
            id,
            uuid::Uuid::new_v4()
        ));
        {
            let config_json = serde_json::to_vec(config)
                .map_err(|e| CoreError::Internal(format!("序列化 SubagentConfig 失败: {}", e)))?;
            let mut f = std::fs::File::create(&config_path)
                .map_err(|e| CoreError::Internal(format!("创建临时配置文件失败: {}", e)))?;
            f.write_all(&config_json)
                .map_err(|e| CoreError::Internal(format!("写入临时配置文件失败: {}", e)))?;
        }

        // ── 2. 确定 worker 可执行文件路径 ──
        let worker_path = self.worker_command.clone().unwrap_or_else(|| {
            std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("sinocode"))
        });

        // ── 3. 构造子进程命令 ──
        let mut cmd = tokio::process::Command::new(&worker_path);
        // fork worker 的项目根必须与父会话一致：worker 侧刻意不读
        // config.general.project_root（GUI「上次打开的项目」状态），
        // 靠这个环境变量把父 executor 的工作目录传过去。
        let worker_project_root = self.executor.context().working_dir.clone();
        cmd.arg("subagent-worker")
            .arg(&config_path)
            .arg(task)
            .env("SINOCODE_PROJECT_ROOT", &worker_project_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // v1.0.457：Windows 下必须 CREATE_NO_WINDOW。
        // GUI 是 Windows GUI 子系统（无自有控制台），spawn 控制台子系统 worker 时
        // 系统会为其新建再销毁一个控制台 → 每次派子代理都闪现 CLI 窗口。
        // 与 hooks.rs / checkpoint.rs 等既有做法保持一致。
        #[cfg(target_os = "windows")]
        {
            // tokio::process::Command 自带 creation_flags（Windows），无需 CommandExt
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // ── 4. 启动子进程（纳入进程树隔离） ──
        let mut child = sinocode_tools::process_tree::spawn_with_process_tree(&mut cmd)
            .map_err(|e| CoreError::Internal(format!("启动 subagent-worker 失败: {}", e)))?;

        // 先取出 stdout/stderr 管道，便于后续异步读取且不消费 child
        let mut stdout_reader = child.stdout().ok_or_else(|| {
            CoreError::Internal("无法获取 subagent-worker stdout 管道".to_string())
        })?;
        let mut stderr_reader = child.stderr().ok_or_else(|| {
            CoreError::Internal("无法获取 subagent-worker stderr 管道".to_string())
        })?;

        let cancel_token = config.cancellation_token.clone();
        // Fork 模式超时：优先使用 config.timeout_secs，为 0 时使用默认 3600 秒
        // （2026-12-17：900s → 3600s，与批墙钟 `SUBAGENT_BATCH_WALL_SECS` 对齐）。
        // 修复：此前误将 max_iterations（迭代次数）当作秒数使用，导致复杂任务过早超时。
        //
        // 注：当前没有生产路径会创建 Fork 模式（内置工具全部走 Inline，Fork 仅 SDK/
        // 集成测试可达），因此本默认值只影响嵌入侧。若将来把 Fork 放进
        // `run_subagents_parallel`，应改成 3900s（批墙钟 + 300s），保证批墙钟先生效、
        // 已完成 worker 的结果照常保留。
        let timeout_secs = if config.timeout_secs > 0 {
            config.timeout_secs
        } else {
            3600
        };
        let effective_timeout = std::time::Duration::from_secs(timeout_secs);

        // ── 5. 等待子进程完成、超时或取消 ──
        // biased 确保取消信号优先于 child.wait 和 timeout 被轮询。
        //
        // v1.0.553：**必须同时读取 stdout/stderr**。我们已从 child 取出管道为
        // reader（步骤 4），tokio 不再代读；若 select! 里只 `child.wait()`，
        // Windows 同步匿名管道无 ClientRead、无 drain 线程（同 process_tree.rs:319
        // 注释），worker 的 tracing stderr + 末行 JSON stdout 累计超 ~64K 即阻塞写
        // → 子进程永不退出 → 父进程烧满 900s 才报超时。这里用 tokio::join! 并发
        // 读取，任一读完即停止读取（read_to_end 会因 EOF 返回），同时等待 child。
        use futures::future::join;
        use tokio::io::AsyncReadExt;
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let exit_status = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                child.terminate_tree();
                let _ = std::fs::remove_file(&config_path);
                return Err(CoreError::Internal(format!("子代理 [{}] 被取消", id)));
            }
            _ = tokio::time::sleep(effective_timeout) => {
                child.terminate_tree();
                let _ = std::fs::remove_file(&config_path);
                return Err(CoreError::Internal(format!(
                    "子代理 [{}] 执行超时（{:?}）",
                    id, effective_timeout
                )));
            }
            _ = join(
                stdout_reader.read_to_end(&mut stdout_buf),
                stderr_reader.read_to_end(&mut stderr_buf)
            ) => {
                child.wait().await.map_err(|e| CoreError::Internal(format!("等待 subagent-worker 失败: {}", e)))?
            }
        };

        // ── 6. 清理临时配置文件 ──
        let _ = std::fs::remove_file(&config_path);

        let output = std::process::Output {
            status: exit_status,
            stdout: stdout_buf,
            stderr: stderr_buf,
        };

        // ── 8. 解析 stdout 末行为 SubagentResult ──
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        if !output.status.success() {
            warn!(
                "子代理 [{}] worker 非零退出: {}，stderr: {}",
                id,
                output.status,
                stderr.chars().take(500).collect::<String>()
            );
        }

        let last_line = stdout
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .ok_or_else(|| {
                CoreError::Internal(format!(
                    "子代理 [{}] worker stdout 为空，stderr: {}",
                    id,
                    stderr.chars().take(500).collect::<String>()
                ))
            })?;

        let subagent_result: SubagentResult = serde_json::from_str(last_line).map_err(|e| {
            CoreError::Internal(format!(
                "子代理 [{}] 解析 SubagentResult JSON 失败: {}，原始: {}",
                id,
                e,
                last_line.chars().take(500).collect::<String>()
            ))
        })?;

        if !subagent_result.success {
            // v1.0.556：worker 的 stdout JSON 里已经带了真实账本（迭代/token/落盘），
            // 此前这里只取错误文案、把结果对象整个扔掉，父侧只能收口成「0 轮 / 0 token」，
            // 与 Inline 中断路径同类。失败仍是失败，但已完成轮次的成本必须如实带回。
            let (input_used, output_used) = Self::fork_token_split(&subagent_result);
            return Ok(SubagentRunOutcome {
                output: String::new(),
                input_tokens: input_used,
                output_tokens: output_used,
                iterations: subagent_result.iterations,
                files_written: subagent_result.files_written,
                write_failures: subagent_result.write_failures,
                abort_reason: Some(
                    subagent_result
                        .error
                        .unwrap_or_else(|| "未知错误".to_string()),
                ),
                structured: None,
            });
        }

        let (input_used, output_used) = Self::fork_token_split(&subagent_result);
        // Fork 子进程已把落盘账本与结构化结论随结论 JSON 回传，直接沿用
        Ok(SubagentRunOutcome {
            output: subagent_result.output,
            input_tokens: input_used,
            output_tokens: output_used,
            iterations: subagent_result.iterations,
            files_written: subagent_result.files_written,
            write_failures: subagent_result.write_failures,
            abort_reason: None,
            structured: subagent_result.structured,
        })
    }

    /// 子代理单次推理：
    /// - 有路由器：走与父会话一致的「模型→提供商（含 cookie/APIKey 鉴权）」流式链路；
    /// - 无路由器：退回固定 provider 的非流式调用（兼容旧测试/外部直接构造的 manager）。
    pub(super) async fn run_subagent_inference(
        &self,
        mut request: ChatRequest,
        id: &str,
        iteration: usize,
    ) -> CoreResult<(ChatResponse, Option<String>)> {
        if let Some(router) = &self.router {
            // v1.0.556：`provider/` 前缀的解释统一放在路由层——chat_stream_for_model /
            // chat_for_model 复用 find_provider_for_model，与父会话 route() 同一套「模型→
            // 提供商（含鉴权）」判定。过去这里自己判一次、路由层再按原值找候选，两处口径
            // 分叉（且这里的 `!is_model_available(原值)` 条件在提供商 available_models
            // 为空时永远不成立，正是线上 404 的形态）。现在这里只把请求里的模型名对齐成
            // 「真正发给 API 的名字」，让响应标签与用量账本记的是同一个值。
            // 实测网关侧前缀形态是硬 404：`magpie/auto/hy4free` → 404、`auto/hy4free` → 200。
            let wire_model = router.effective_wire_model(&request.model);
            if wire_model != request.model {
                warn!(
                    "子代理 [{}] 第 {} 轮：模型按显式前缀改发裸名 {} → {}",
                    id,
                    iteration + 1,
                    request.model,
                    wire_model
                );
                request.model = wire_model;
            }
            let model = request.model.clone();
            // 优先流式：与父会话相同鉴权链路，且规避非流式长输出读超时。
            match router.chat_stream_for_model(request.clone()).await {
                Ok(stream) => {
                    return Self::collect_subagent_stream(stream, model)
                        .await
                        .map_err(|e| {
                            warn!("子代理 [{}] 第 {} 次流式推理失败: {}", id, iteration + 1, e);
                            CoreError::ModelError(format!("{}", e))
                        });
                }
                Err(sinocode_models::error::ModelError::UnsupportedFeature(msg)) => {
                    // provider 未实现流式（trait 默认报错）→ 回退同链路非流式，
                    // 不让「不支持流式」直接判子代理死刑
                    warn!(
                        "子代理 [{}] 第 {} 次推理：{}，回退非流式请求",
                        id,
                        iteration + 1,
                        msg
                    );
                    return router
                        .chat_for_model(request)
                        .await
                        .map(|resp| {
                            let reasoning = Self::response_reasoning_text(&resp);
                            (resp, reasoning)
                        })
                        .map_err(|e| CoreError::ModelError(format!("{}", e)));
                }
                Err(e) => {
                    return Err(CoreError::ModelError(format!("{}", e)));
                }
            }
        }
        self.provider
            .chat(request)
            .await
            .map(|resp| {
                let reasoning = Self::response_reasoning_text(&resp);
                (resp, reasoning)
            })
            .map_err(|e| CoreError::ModelError(format!("{}", e)))
    }

    /// 轻量流式收集器：把 SSE 增量聚合为一个非流式形态的 ChatResponse
    /// （正文 + 按 index 合并的工具调用 + 末块 usage），供子代理主循环统一处理。
    ///
    /// 同时返回本轮累积的推理文本（`thinking` / `reasoning_content`，无则 `None`）。
    /// reasoning 模型（如 union-alpha 类）经常出现"整轮只思考、不输出正文也不
    /// 调工具"的回合，主循环据此续写而非误判为任务完成（v1.0.327 真实事故：
    /// 三个子代理首轮空响应即报"成功"，无任何发现/落盘）；推理长度还用于判断
    /// 子代理是否陷入「整段方案写进思考」的空转，从而收敛后续请求的输出预算。
    pub(super) async fn collect_subagent_stream(
        mut stream: Box<
            dyn futures::Stream<Item = sinocode_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
        model: String,
    ) -> sinocode_models::error::ModelResult<(ChatResponse, Option<String>)> {
        use futures::StreamExt;

        let mut content = String::new();
        let mut finish_reason = String::new();
        let mut reasoning = String::new();
        let mut usage = Usage::default();
        // index → (id, name, arguments 累积)
        let mut calls: std::collections::BTreeMap<u32, (String, String, String)> =
            std::collections::BTreeMap::new();

        // v1.0.393：chunk-idle 超时。网关半死（连接保持但不再吐任何 chunk）时，
        // 旧实现裸 await stream.next() 只能等外层整体超时/worker 总超时熔断；
        // 现在任意两个 chunk 之间超过 SUBAGENT_CHUNK_IDLE_SECS 即判定流式中断，
        // 提前失败释放预算（持续吐 chunk 的长推理不受影响）。
        let idle_timeout = std::time::Duration::from_secs(SUBAGENT_CHUNK_IDLE_SECS);
        loop {
            let next = tokio::time::timeout(idle_timeout, stream.next()).await;
            let chunk_result = match next {
                Ok(Some(chunk_result)) => chunk_result,
                Ok(None) => break,
                Err(_) => {
                    return Err(sinocode_models::error::ModelError::TimeoutError(format!(
                        "子代理流式响应中断：连续 {}s 未收到任何数据块（网关半死或网络静默断开）",
                        SUBAGENT_CHUNK_IDLE_SECS
                    )));
                }
            };
            let chunk = chunk_result?;
            if let Some(u) = chunk.usage {
                usage = u;
            }
            for choice in chunk.choices {
                if let Some(fr) = choice.finish_reason {
                    finish_reason = fr;
                }
                let delta = choice.delta;
                if let Some(text) = delta.content {
                    content.push_str(&text);
                }
                // 与主循环 `extract_stream_thinking` 同口径：thinking 优先，
                // 其次 reasoning_content（Ecloud 等聚合网关）。
                if let Some(thinking) = delta
                    .thinking
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| delta.reasoning_content.as_deref().filter(|s| !s.is_empty()))
                {
                    reasoning.push_str(thinking);
                }
                if let Some(tcs) = delta.tool_calls {
                    for tc in tcs {
                        let entry = calls.entry(tc.index).or_default();
                        if let Some(cid) = tc.id {
                            if !cid.is_empty() {
                                entry.0 = cid;
                            }
                        }
                        if let Some(name) = tc.name {
                            if !name.is_empty() {
                                entry.1 = name;
                            }
                        }
                        if let Some(args) = tc.arguments {
                            entry.2.push_str(&args);
                        }
                    }
                }
            }
        }

        let tool_calls: Vec<ToolCall> = calls
            .into_values()
            .enumerate()
            .map(|(i, (call_id, name, arguments))| ToolCall {
                id: if call_id.is_empty() {
                    format!("subcall-{}-{}", model, i)
                } else {
                    call_id
                },
                call_type: "function".to_string(),
                function: FunctionCall { name, arguments },
            })
            .collect();

        let message = if tool_calls.is_empty() {
            ChatMessage::assistant(content)
        } else {
            ChatMessage::assistant_with_tools(content, tool_calls)
        };

        let response = ChatResponse {
            capture: Default::default(),
            id: format!("subagent-{}", uuid::Uuid::new_v4()),
            model,
            choices: vec![Choice {
                index: 0,
                message,
                finish_reason: if finish_reason.is_empty() {
                    "stop".to_string()
                } else {
                    finish_reason
                },
            }],
            usage,
            thinking: None,
        };
        let reasoning = (!reasoning.trim().is_empty()).then_some(reasoning);
        Ok((response, reasoning))
    }

    /// 从非流式响应里取推理文本（thinking 块优先，其次 reasoning_content）。
    fn response_reasoning_text(response: &ChatResponse) -> Option<String> {
        if let Some(block) = response.thinking.as_ref() {
            if !block.thinking.trim().is_empty() {
                return Some(block.thinking.clone());
            }
        }
        response
            .choices
            .first()
            .and_then(|c| c.message.reasoning_content.as_deref())
            .filter(|r| !r.trim().is_empty())
            .map(str::to_string)
    }

    /// 内联执行子代理的 Agent Loop
    pub(super) async fn run_agent_loop_inline(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<SubagentRunOutcome> {
        // 构建系统提示词
        let system_prompt = self.build_system_prompt(config);

        // 创建独立的对话历史
        // 子代理是 fork 而非原创会话
        // 插入系统提醒告知 agent 这是子任务，避免重复父会话已完成的工作。
        let mut messages: Vec<ChatMessage> = vec![
            ChatMessage::system(&system_prompt),
            ChatMessage::system(
                "你是父会话调度的子代理（subagent），非独立新会话。\
                 专注完成分配的具体任务，不重复父会话已完成的步骤；\
                 完成后简要返回结果，后续由父会话决定。",
            ),
            ChatMessage::user(task),
        ];

        // 获取过滤后的工具定义
        let tools = self.filter_tools(config);

        // 2026-12-20：子代理一启动就先上报一条「启动」步骤事件。
        //
        // 此前只有「每轮工具调用前」才上报（见下方循环内），首个推理动辄
        // 数十秒，这期间前端完全看不到这个子代理在工作——TUI 底部子代理
        // 面板因此整段空白，用户以为没派发。启动事件只喂展示（步骤事件
        // 本就不持久化、不进模型上下文），代价是每个子代理多一条事件。
        if let Some(cb) = self.step_callback_ref().as_ref() {
            cb(SubagentStepEvent {
                id: id.to_string(),
                name: config.name.clone(),
                iteration: 0,
                max_iterations: config.max_iterations,
                tool: "启动".to_string(),
                target: String::new(),
                tokens_used: 0,
                completed_before: self
                    .batch_completed
                    .load(std::sync::atomic::Ordering::Relaxed),
            });
        }

        // v1.0.392：输入/输出分别累计，父代理任务总结才能回流子代理真实用量；
        // total_tokens 保持为两者之和，继续服务于预算闸门。
        let mut total_input_tokens = 0usize;
        let mut total_output_tokens = 0usize;
        let mut total_tokens = 0usize;
        // v1.0.515：预算闸门改看「最近一次请求的上下文大小」，而不是累计账单。
        //
        // 【会话实证 2026-10-27 14:34】4 个 Explore 子代理预算 450k（= 500k 窗口 ×90%），
        // 却在第 6~7 轮就报「达到 Token 预算上限」并交出半成品结论——因为每次迭代
        // 的输入都按 60k+ 计入累计，7 轮就吃满 450k，而真实上下文峰值还不到 90k。
        // `max_tokens` 的语义（见 `compute_subagent_token_budget` 文档）是请求上下文
        // 不得超过窗口的 90%，不是「整个 worker 一辈子只能烧这么多 token」。累计值
        // 保留用于报表，闸门改用 `last_context_tokens`，子代理才能跑满迭代数。
        let mut last_context_tokens = 0usize;
        let mut iterations = 0usize;
        // v1.0.464：「实际落盘」账本（见 SubagentResult::files_written 文档）。
        // 由本循环在工具执行处如实累计，随产出一起回交父代理，
        // 使其无需重读全部文件即可分辨「自述已修复」与「真的改了磁盘」。
        let mut files_written: Vec<String> = Vec::new();
        let mut write_failures = 0usize;
        let mut total_cost = 0.0f64;
        // v1.0.336：记录真实的资源上限触顶原因。旧实现无论因迭代还是 token 预算
        // break，统一报"达到资源上限（迭代 X/Y）"，真实事故中 explore 4-6 轮就
        // 烧光 50k token 预算，报错却显示"迭代 4/10"，严重误导排障方向。
        // 初值 None 在首次触顶时覆盖；clippy 对该赋值模式报 unused_assignments，
        // 但保留显式类型初始化更清晰，在此局部允许。
        #[allow(unused_assignments)]
        let mut limit_reason: Option<&'static str> = None;
        // v1.0.327：空响应/仅思考回合计数。reasoning 模型常出现"整轮只思考、
        // 无正文无工具调用"或被 max_tokens 截断的回合，必须续写而不是当成功结束。
        // v1.0.345：从 3 放宽到 4，给 reasoning 模型更多"思考后再输出"的空间。
        let mut empty_rounds = 0u32;
        const MAX_EMPTY_ROUNDS: u32 = 4;
        // 2026-12-02：子代理空转的请求侧止血。某轮「只思考、无正文/工具」且推理
        // 超过过度分析阈值后，后续请求的 `max_tokens` 夹到主循环同一上限，
        // 防止每轮再把完整输出预算烧在整段方案上。出现真实工具调用即解除。
        let mut think_only_overthought = false;

        // ── 超时保护（Inline 模式此前无任何超时，模型无限思考会导致
        //    父代理阻塞在 manager.execute()，前端冻结、窗口控制失效）──
        // 总执行超时：优先使用 config.timeout_secs，为 0 时使用默认 3900 秒
        // （65 分钟；2026-12-17 随批墙钟 1800s → 3600s 同步放宽；略大于批墙钟，
        // 使批次墙钟先生效——批墙钟触发可保留同批已完成 worker 的结果）。
        let total_timeout_secs = if config.timeout_secs > 0 {
            config.timeout_secs
        } else {
            3900
        };
        let run_start = std::time::Instant::now();
        // 单次推理超时：非流式 chat() 无法区分"思考中"与"已卡死"，
        // 超过阈值即强制中断本次推理，防止模型无限思考。
        // v1.0.345：从 180s 放宽到 240s（4 分钟），reasoning 模型长思考常超 3 分钟。
        // v1.0.434：注意超时是「一次即终止本 worker」——推理超时返回 Err 后
        // run_agent_loop 直接退出，不会有「下一轮把超时调短再试」的机会。
        // 因此别在这条路径上做自适应超时（写了也不会被读到，纯死代码）；
        // 真正要省时间只能靠上层：批墙钟 SUBAGENT_BATCH_WALL_SECS 与
        // 「限流后自动收缩并发」（见 SubagentManager::note_inference_timeout）。
        const INFERENCE_TIMEOUT_SECS: u64 = 240;
        let inference_timeout = std::time::Duration::from_secs(INFERENCE_TIMEOUT_SECS);

        // v1.0.412：触顶前"收尾提醒"只注入一次。会话实证子代理在最后几轮仍在
        // 发起新工具调用，触顶后只交回过程流水；临近上限时强制模型停止探索、
        // 立即按交付物合同输出结构化结论，即使随后触顶也能留下可交接的成果。
        // v1.0.413：触发条件补充运行时长维度（距 worker 总超时 ≤120s）。
        let mut finalize_nudge_sent = false;

        // 获取子代理的父→子收件箱（仅 Inline 模式会注册；取走后 map 只剩发送端）
        let mut inbox = self.take_inbox(id);

        // Agent Loop 主循环
        loop {
            // 总执行超时检查（与 Fork 模式一致，防止长任务无限挂起）
            if run_start.elapsed().as_secs() >= total_timeout_secs {
                warn!("子代理 [{}] 执行超时（{}s），终止", id, total_timeout_secs);
                return Ok(Self::aborted_outcome(
                    CoreError::Internal(format!(
                        "子代理 [{}] 执行超时（{}s）",
                        id, total_timeout_secs
                    )),
                    total_input_tokens,
                    total_output_tokens,
                    iterations,
                    files_written,
                    write_failures,
                ));
            }

            // 检查迭代次数限制
            if iterations >= config.max_iterations {
                warn!("子代理 [{}] 达到最大迭代次数 {}", id, config.max_iterations);
                limit_reason = Some("迭代次数上限");
                break;
            }

            // 父代理补充消息：在构建下一次请求前注入为 user 消息。
            // 不打断进行中的推理，因此不会破坏 tool_call/tool_result 配对。
            if let Some(receiver) = inbox.as_mut() {
                while let Ok(message) = receiver.try_recv() {
                    messages.push(ChatMessage::user(format!(
                        "[父代理补充消息] {message}\n\
                         （把它纳入当前任务继续执行，不需要单独回复确认。）"
                    )));
                    info!(
                        "子代理 [{}] 收到父代理补充消息（{} 字符）",
                        id,
                        message.len()
                    );
                }
            }

            // 检查上下文预算：只看最近一次请求的上下文规模（见 last_context_tokens 注释）
            if last_context_tokens >= config.max_tokens {
                warn!(
                    "子代理 [{}] 上下文达到 Token 预算限制（当前 {} / 上限 {}）",
                    id, last_context_tokens, config.max_tokens
                );
                limit_reason = Some("Token 预算上限");
                break;
            }

            // v1.0.412：临近迭代上限（剩 ≤3 轮）、Token 预算（≥85%）或运行时长
            // （距总超时 ≤120s）时，注入一次强收尾提醒，然后让本轮推理继续——
            // 模型在最后窗口内输出结论，避免超时/触顶时只留下探索过程。
            if !finalize_nudge_sent {
                let near_iter_limit = iterations + 3 >= config.max_iterations;
                let near_token_limit = config.max_tokens > 0
                    && last_context_tokens as f64 >= config.max_tokens as f64 * 0.85;
                let elapsed_secs = run_start.elapsed().as_secs();
                let near_time_limit = elapsed_secs + 120 >= total_timeout_secs;
                if near_iter_limit || near_token_limit || near_time_limit {
                    finalize_nudge_sent = true;
                    warn!(
                        "子代理 [{}] 临近资源上限（迭代 {}/{}，上下文 {}/{}，累计 {} token，已运行 {}s/{}s），注入收尾提醒",
                        id,
                        iterations,
                        config.max_iterations,
                        last_context_tokens,
                        config.max_tokens,
                        total_tokens,
                        elapsed_secs,
                        total_timeout_secs
                    );
                    messages.push(ChatMessage::user(
                        "【收尾提醒】已接近本次任务的迭代/Token/时长上限。立即停止新的探索性工具调用，\
                         基于已有证据按任务要求的「交付物合同」输出结构化结论清单；\
                         未确认/未覆盖的事项必须显式列入「未覆盖/需跟进」，不要输出探索过程流水账。",
                    ));
                }
            }

            // 检查费用上限（对标 MiMo-Code 子代理资源隔离）
            if let Some(cap) = config.cost_cap {
                if total_cost >= cap {
                    warn!(
                        "子代理 [{}] 达到费用上限 ${:.4}（配额 ${:.4}）",
                        id, total_cost, cap
                    );
                    limit_reason = Some("费用上限");
                    break;
                }
            }

            // 检查子代理是否已被取消
            // 优先检查取消令牌（由 cancel() 方法触发），同时保留状态检查作为后备
            if config.cancellation_token.is_cancelled() {
                return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
            }
            {
                let agents = self.active_agents.read().await;
                if let Some(agent) = agents.iter().find(|a| a.id == id) {
                    if agent.status == SubagentStatus::Cancelled {
                        return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                    }
                }
            }

            // 根据模型选择策略选择模型
            let (_, selected_model) = self.select_model(&config.model_selection, task);
            let mut request = ChatRequest::new(selected_model.clone(), messages.clone());
            // 携带父会话缓存路由键：子代理与父会话落到同一网关缓存区，
            // 避免每轮推理冷启动（未设置时保持旧行为，不发送该字段）。
            if let Some(cache_key) = self.prompt_cache_key() {
                request = request.with_prompt_cache_key(cache_key);
            }

            // 附加工具定义
            if !tools.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools.clone());
                request = request.with_tool_choice(sinocode_models::types::ToolChoice::Auto);
            }

            let mut max_output_tokens = self.provider.max_output_tokens();
            if think_only_overthought {
                max_output_tokens = max_output_tokens
                    .min(crate::agent::heuristics::THINK_ONLY_RETRY_MAX_OUTPUT_TOKENS);
            }
            request = request.with_max_tokens(max_output_tokens);

            // 编码任务使用低 temperature，确保确定性输出
            request = request.with_temperature(0.2);

            // 调用模型推理，同时监听取消令牌与单次推理超时
            // 取消令牌触发时立即中断正在进行的 HTTP 请求；
            // 单次推理超过 INFERENCE_TIMEOUT_SECS 无响应时强制中断（防止无限思考）。
            // v1.0.325：优先走路由器流式推理（与父会话同一条鉴权链路，且流式可规避
            // 非流式长输出「响应体读取超时」）；无路由器时退回固定 provider 非流式。
            debug!("子代理 [{}] 第 {} 次推理", id, iterations + 1);
            // v1.0.345：瞬时错误重试——网络抖动、网关 5xx、限流等一次性错误重试一次；
            // 认证错误（401/403）不重试，直接失败，避免浪费迭代次数。
            let response: (ChatResponse, Option<String>) = tokio::select! {
                biased;
                _ = config.cancellation_token.cancelled() => {
                    return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                }
                _ = tokio::time::sleep(inference_timeout) => {
                    // v1.0.434：计入限流证据，供后续批次自动收缩并发
                    // （整批 worker 同时打网关时，一次超时往往不是偶发抖动）。
                    self.note_inference_timeout();
                    return Ok(Self::aborted_outcome(
                        CoreError::Internal(format!(
                            "子代理 [{}] 第 {} 次推理超时（{}s 无响应），已中断。\
                             疑似 provider 限流或并发过高：请每批只派 {} 个以内子代理（分批执行），\
                             或改用付费模型",
                            id, iterations + 1, INFERENCE_TIMEOUT_SECS,
                            (self.max_concurrent() / 2).max(1)
                        )),
                        total_input_tokens,
                        total_output_tokens,
                        iterations,
                        files_written,
                        write_failures,
                    ));
                }
                r = self.run_subagent_inference(request.clone(), id, iterations) => {
                    match r {
                        Ok(v) => v,
                        Err(e) => {
                            let err_str = format!("{}", e);
                            // v1.0.347：401/403 也等 1s 重试一次。原因：
                            // 1) router 层已对 401 立即标记冷却并切下一个候选（多 provider 配置）；
                            // 2) 单 provider 配置时，免费 provider 的并发 cookie 失效/临时 401
                            //    等 1s 就能恢复（cookie jar 后台刷新 / 并发限流过去）；
                            // 3) 只有 "No credentials found" / "API key not configured" 这类
                            //    明确的启动时就没配置凭据才直接失败（重试没意义）。
                            let has_no_creds = err_str.contains("No cookie auth")
                                || err_str.contains("No API key")
                                || err_str.contains("credentials not configured")
                                || err_str.contains("auth credentials found");
                            if !has_no_creds {
                                // 瞬时错误（含 401 并发临时失效）：等 1s 后重试一次
                                warn!("子代理 [{}] 第 {} 次推理出错，1s 后重试: {}", id, iterations + 1, err_str);
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                tokio::select! {
                                    biased;
                                    _ = config.cancellation_token.cancelled() => {
                                        return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                                    }
                                    _ = tokio::time::sleep(inference_timeout) => {
                                        self.note_inference_timeout();
                                        return Ok(Self::aborted_outcome(
                                            CoreError::Internal(format!(
                                                "子代理 [{}] 第 {} 次推理重试超时（{}s 无响应），已中断。\
                                                 疑似 provider 限流：请缩小每批并发并重试",
                                                id, iterations + 1, INFERENCE_TIMEOUT_SECS
                                            )),
                                            total_input_tokens,
                                            total_output_tokens,
                                            iterations,
                                            files_written,
                                            write_failures,
                                        ));
                                    }
                                    retry = self.run_subagent_inference(request.clone(), id, iterations) => {
                                        match retry {
                                            Ok(v) => v,
                                            Err(re) => {
                                                return Ok(Self::aborted_outcome(
                                                    CoreError::ModelError(format!(
                                                        "推理失败（重试后仍错）: {} / {}",
                                                        err_str, re
                                                    )),
                                                    total_input_tokens,
                                                    total_output_tokens,
                                                    iterations,
                                                    files_written,
                                                    write_failures,
                                                ))
                                            }
                                        }
                                    }
                                }
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
            };
            let (response, reasoning_text) = response;
            let reasoning_chars = reasoning_text
                .as_deref()
                .map(|r| r.chars().count())
                .unwrap_or(0);
            let had_thinking = reasoning_chars > 0;

            // 统计 Token 使用（使用 saturating_add 防止溢出）
            // v1.0.392：按账单口径分别累计输入（Anthropic 含缓存三块）/输出
            let provider_type = self.provider.provider_type();
            let billed_input = response.usage.billable_input_tokens(provider_type.clone()) as usize;
            total_input_tokens = total_input_tokens.saturating_add(billed_input);
            total_output_tokens =
                total_output_tokens.saturating_add(response.usage.completion_tokens as usize);
            total_tokens = total_input_tokens.saturating_add(total_output_tokens);
            // 本请求实际送入的上下文规模（含缓存命中部分与模型输出，下一轮会再带上）
            last_context_tokens =
                billed_input.saturating_add(response.usage.completion_tokens as usize);

            // 累计费用估算（对标 MiMo-Code 子代理资源追踪）
            if let Some(cost) = crate::agent::estimate_cost_with_cache(
                &selected_model,
                response.usage.prompt_tokens,
                response.usage.completion_tokens,
                response.usage.cache_read_input_tokens,
                response.usage.cache_creation_input_tokens,
                provider_type,
            ) {
                total_cost += cost;
            }

            // 提取响应
            let choice = response
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

            let content = choice.message.content;
            let mut tool_calls = choice.message.tool_calls.unwrap_or_default();
            // 过滤掉名称为空的残次工具调用（流截断/网关异常时可能出现），
            // 避免把 "" 当工具名执行；若过滤后为空，按"无工具调用"路径处理。
            tool_calls.retain(|tc| !tc.function.name.trim().is_empty());
            let truncated = matches!(
                choice.finish_reason.as_str(),
                "length" | "max_tokens" | "content_filter"
            );

            // v1.0.480：子代理循环此前完全没有主循环那三道「工具调用被写成正文」的闸
            // （文本恢复 / 残留清洗 / 未解析标记重试）。后果比主循环那侧更重：下面
            // `tool_calls.is_empty()` 分支会把这段协议文本当成**最终回复**返回 ✅ 成功，
            // 父代理收到的「审查报告」其实是一整段标签，且全程没有任何一轮报错。
            // 三道闸与 run_single 共用同一个 `reconcile_text_tool_call`，口径不许分叉。
            // 正文先剥离模型自造的私有思考块（`<system-reasoning>` 等）再进协议闸：
            // 下面历史 push、`tool_calls.is_empty()` 的最终返回、触顶结论保全全从 `text`
            // 流出，这里是子代理唯一的入口，漏一处就等于把推理原文交回父代理并写进父代理历史。
            let mut text =
                crate::agent::AgentLoop::strip_self_authored_reasoning_blocks(&content.as_text());
            let (recovered, needs_call_retry) =
                crate::agent::AgentLoop::reconcile_text_tool_call(&mut text, &mut tool_calls);
            if recovered > 0 {
                info!(
                    "子代理 [{}] 从正文里恢复出 {} 个文本化工具调用（模型没走原生 tool_calls 通道）",
                    id, recovered
                );
            }

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(text.clone())
            } else {
                ChatMessage::assistant_with_tools(text.clone(), tool_calls.clone())
            };
            messages.push(assistant_msg);

            // 如果没有工具调用，说明模型返回了最终回复
            if tool_calls.is_empty() {
                // v1.0.480：清洗后正文里仍留着解析器吃不下的调用标记，说明这不是结论
                // 而是漂移掉的协议。主循环在这里判 TextToolCall 重发；子代理必须同口径，
                // 否则整段 XML/DSML 会以「审查报告」的名义交回父代理并记成 ✅ 成功。
                if needs_call_retry {
                    empty_rounds += 1;
                    iterations += 1;
                    if empty_rounds > MAX_EMPTY_ROUNDS {
                        return Ok(Self::aborted_outcome(
                            CoreError::ModelError(format!(
                                "子代理 [{}] 连续 {} 轮把工具调用写成正文且框架无法解析，已终止\
                                 （不会拿协议文本冒充结论）",
                                id, MAX_EMPTY_ROUNDS
                            )),
                            total_input_tokens,
                            total_output_tokens,
                            iterations,
                            files_written,
                            write_failures,
                        ));
                    }
                    warn!(
                        "子代理 [{}] 第 {} 轮正文含未解析的工具调用标记，注入重发提醒 {}/{}",
                        id, iterations, empty_rounds, MAX_EMPTY_ROUNDS
                    );
                    // 不撤回这轮的 assistant 消息：主循环的 TextToolCall 分支同样保留正文，
                    // 模型要在历史里看到自己刚才说了什么，纠正提醒才指向得准。
                    messages.push(ChatMessage::user(
                        "你上一轮把工具调用写进正文，框架无法执行，本轮无任何结论。\
                         请用原生 tool_calls 重新发起本轮；若任务已完成，直接用文字给出\
                         结论清单（文件:行 + 问题 + 证据），不要输出协议标签。",
                    ));
                    continue;
                }

                if !text.trim().is_empty() {
                    debug!("子代理 [{}] 返回最终回复", id);
                    return Ok(SubagentRunOutcome {
                        output: text,
                        input_tokens: total_input_tokens,
                        output_tokens: total_output_tokens,
                        iterations: iterations + 1,
                        files_written,
                        write_failures,
                        abort_reason: None,
                        structured: None,
                    });
                }

                // v1.0.327 核心守门：空内容 + 无工具调用不能当作"成功完成"。
                // reasoning 模型首轮只思考（had_thinking）或输出被 max_tokens 截断时
                // 必然走到这里，旧逻辑直接返回空字符串并标记成功——父代理收到
                // "✅ 成功"却没有任何发现，也没有落盘改动（2026-09-17 真实事故）。
                empty_rounds += 1;
                iterations += 1;
                if empty_rounds > MAX_EMPTY_ROUNDS {
                    return Ok(Self::aborted_outcome(
                        CoreError::ModelError(format!(
                            "子代理 [{}] 连续 {} 轮未产出任何正文或工具调用{}，已终止（避免空转冒充成功）",
                            id,
                            MAX_EMPTY_ROUNDS,
                            if truncated { "（输出被长度上限截断）" } else { "" },
                        )),
                        total_input_tokens,
                        total_output_tokens,
                        iterations,
                        files_written,
                        write_failures,
                    ));
                }
                // 撤回刚加入的空 assistant 消息（部分网关拒绝空 assistant content），
                // 改为注入续写提醒
                messages.pop();
                let nudge = if truncated {
                    "你上一轮输出在生成正文/工具调用前即被长度上限截断。\
                     请立即继续：直接进行下一步（调用所需工具），最终用简洁文字给出发现与改动。"
                } else if had_thinking {
                    "你上一轮只输出思考过程，无任何正文或工具调用。\
                     请立即继续执行任务：该读文件/列目录就调用对应工具，完成后输出包含具体发现与改动的结论。"
                } else {
                    "你上一轮返回空响应。必须立即继续执行分配的任务：\
                     先调用 list_directory/read_file 等工具开展实际工作，完成后输出具体发现、改动与验证结果。\
                     禁止以空消息结束。"
                };
                warn!(
                    "子代理 [{}] 第 {} 轮空响应（thinking={}, reasoning_chars={}, truncated={}），注入续写提醒 {}/{}",
                    id,
                    iterations,
                    had_thinking,
                    reasoning_chars,
                    truncated,
                    empty_rounds,
                    MAX_EMPTY_ROUNDS
                );
                if had_thinking
                    && reasoning_chars >= crate::agent::heuristics::THINK_ONLY_OVERTHINK_CHARS
                    && !think_only_overthought
                {
                    think_only_overthought = true;
                    warn!(
                        "子代理 [{}] 推理 {} 字符且无正文/工具，后续请求 max_tokens 收敛到 {}",
                        id,
                        reasoning_chars,
                        crate::agent::heuristics::THINK_ONLY_RETRY_MAX_OUTPUT_TOKENS
                    );
                }
                messages.push(ChatMessage::user(nudge));
                continue;
            }
            // 收到有效工具调用，空响应计数归零；真实推进后恢复完整输出预算
            empty_rounds = 0;
            think_only_overthought = false;

            // 执行工具调用
            for tc in &tool_calls {
                // 与主循环同口径：先经 `resolve_tool_name` 归一别名/旧名，再进
                // 权限与允许列表门禁。此前直接拿模型给的原始名做 `allowed.contains`，
                // 模型输出 `exec` 时会被判「不在允许列表」，而 executor 后续本会把它
                // 改写成 run_command——门禁与执行器对同一名字给出相反结论（2026-11-30
                // 会话实测：explore 子代理调用 `exec` 被拒）。风险等级查询同样按原始名
                // 查表，`exec` 查不到会静默跳过风险检查，属安全缺口。
                let tool_name =
                    sinocode_tools::types::resolve_tool_name(&tc.function.name).to_string();
                let call_id = tc.id.clone();

                // 解析工具参数：失败必须显式回错给模型，不允许静默回退空对象——
                // 空参数会让 read_file 等工具报「缺少必需的路径参数」这类症状错误，
                // 模型无从得知真正原因是参数 JSON 非法（v1.0.506 会话实测：
                // 双冒号笔误被静默成 {}，多耗两轮才自愈）。与主循环同口径：
                // 先尝试修复，修不好才把解析错误作为工具结果回给模型。
                let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                    Ok(v) => v,
                    Err(e) => {
                        match crate::agent::try_fix_truncated_json(&tc.function.arguments).and_then(
                            |fixed| serde_json::from_str::<serde_json::Value>(&fixed).ok(),
                        ) {
                            Some(v) => v,
                            None => {
                                let parse_err = format!(
                                    "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                    e
                                );
                                warn!("子代理 [{}] 工具 '{}' 参数解析失败: {}", id, tool_name, e);
                                messages.push(ChatMessage::tool_result(&call_id, &parse_err));
                                continue;
                            }
                        }
                    }
                };

                // 处理黑板工具：绕过正常工具执行路径
                // 黑板工具是子代理专有的，不经过权限检查和工具执行器
                if tool_name == "blackboard_read" || tool_name == "blackboard_write" {
                    let result_content = self.execute_blackboard_tool(&tool_name, &args).await;
                    debug!("子代理 [{}] 执行黑板工具: {}", id, tool_name);
                    messages.push(ChatMessage::tool_result(&call_id, &result_content));
                    continue;
                }

                // 结构化输出工具：子代理专有（仅声明 output_schema 时注入），
                // 与黑板工具同理绕过权限/允许列表——调用方声明 schema 即代表授权。
                // 校验通过立即结束本子代理并把 JSON 作为结论回传；校验失败把错误
                // 作为工具结果回给模型，允许修正后重提。
                if tool_name == STRUCTURED_OUTPUT_TOOL_NAME {
                    let Some(schema) = config.output_schema.as_ref() else {
                        messages.push(ChatMessage::tool_result(
                            &call_id,
                            "structured_output 不可用：调用方未声明 output_schema，请直接用文字给出结论。",
                        ));
                        continue;
                    };
                    // 工具定义经 `tool_to_definition` 后必带框架注入的 `intent` 字段
                    // （UI 展示用，所有工具统一）。调用方 schema 通常
                    // `additionalProperties: false`，若不剥离，模型按工具定义
                    // 乖乖填了 intent 反而会被自己的 schema 判非法——校验前去掉，
                    // 且调用方 schema 自己声明了 intent 时保持原样不删。
                    let mut payload = args.clone();
                    let schema_declares_intent = schema
                        .get("properties")
                        .and_then(|p| p.get("intent"))
                        .is_some();
                    if !schema_declares_intent {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.remove("intent");
                        }
                    }
                    let validation = Self::validate_structured_output(schema, &payload);
                    if validation.valid {
                        let value = validation.extracted.unwrap_or_else(|| payload.clone());
                        let output = serde_json::to_string_pretty(&value)
                            .unwrap_or_else(|_| value.to_string());
                        debug!("子代理 [{}] 提交结构化结论并通过校验，任务结束", id);
                        messages.push(ChatMessage::tool_result(
                            &call_id,
                            "结构化结论已通过校验，本子代理任务结束。",
                        ));
                        return Ok(SubagentRunOutcome {
                            output,
                            input_tokens: total_input_tokens,
                            output_tokens: total_output_tokens,
                            iterations: iterations + 1,
                            files_written,
                            write_failures,
                            abort_reason: None,
                            structured: Some(value),
                        });
                    }
                    let msg = format!(
                        "结构化结论校验失败：{}。请严格按 output_schema 修正参数后重新调用 {}。",
                        if validation.errors.is_empty() {
                            "参数不是合法 JSON".to_string()
                        } else {
                            validation.errors.join("; ")
                        },
                        STRUCTURED_OUTPUT_TOOL_NAME
                    );
                    warn!("子代理 [{}] 结构化结论校验失败: {}", id, msg);
                    messages.push(ChatMessage::tool_result(&call_id, &msg));
                    continue;
                }

                // 权限检查：只读代理不允许执行写操作
                self.check_permission(config, &tool_name, &args)?;

                // 工具过滤：检查是否在允许列表中
                self.check_tool_allowed(config, &tool_name)?;

                // v1.0.437 安全：执行 `script` 时把本子代理的工具白名单带进**调用
                // 作用域**，使脚本内部的 `tools.invoke(name, ...)` 也受同一白名单约束。
                //
                // 为什么必须做：脚本内部调用原先只查全局注册表 + hidden_from_llm，
                // **不查** config.allowed_tools —— 只读（explore）子代理能借
                // `tools.invoke("write_file", ...)` 越权写入，绕过子代理隔离。
                // 这是权限提升漏洞，不是「顺手收紧」。
                //
                // 为什么用作用域而不是写共享 ToolContext：并行 worker 共享同一个
                // `Arc<ToolExecutor>`，写共享字段会被兄弟代理覆盖（只读子代理的
                // Some(list) 被通用代理的 None 冲掉），且写完从不复位，残留值还会
                // 静默收窄主代理后续的脚本。
                let caller_allowlist =
                    if tool_name == sinocode_tools::script::host::SCRIPT_TOOL_NAME {
                        match &config.allowed_tools {
                            // None = 不限制，保持原语义。旧实现判空判的是**追加黑板
                            // 工具之后**的 effective（恒非空），None 分支永远走不到，
                            // 于是通用子代理的脚本被收窄成「只能用黑板两个工具」。
                            None => None,
                            Some(allowed) => {
                                let mut effective = allowed.clone();
                                // 黑板是子代理专有、不受 allowed_tools 限制
                                effective.push("blackboard_read".to_string());
                                effective.push("blackboard_write".to_string());
                                Some(effective)
                            }
                        }
                    } else {
                        None
                    };

                debug!("子代理 [{}] 执行工具: {}", id, tool_name);

                // v1.0.425 P5：执行前上报本轮进度（正在做什么）。
                // 取工具参数里的「对象」作为 target：文件路径 / 命令 / 模式，
                // 让观察者看到的是可读进度而非一个工具名。
                if let Some(cb) = self.step_callback_ref().as_ref() {
                    cb(SubagentStepEvent {
                        id: id.to_string(),
                        name: config.name.clone(),
                        iteration: iterations + 1,
                        max_iterations: config.max_iterations,
                        target: extract_tool_target(&args),
                        tool: tool_name.clone(),
                        tokens_used: total_tokens,
                        // worker 与父层共享同一计数器（manager 字段），
                        // 故此处读 self 即可拿到全批口径
                        completed_before: self
                            .batch_completed
                            .load(std::sync::atomic::Ordering::Relaxed),
                    });
                }

                // 执行工具
                // v1.0.393：独立墙钟兜底。旧实现裸 await，工具（exec/网络类）挂死时
                // worker 只能烧到自身 900s 总超时；超时只判该工具失败，worker 继续。
                let result = match tokio::time::timeout(
                    std::time::Duration::from_secs(SUBAGENT_TOOL_TIMEOUT_SECS),
                    sinocode_tools::script::bridge::with_caller_allowlist(
                        caller_allowlist,
                        self.executor.execute(&tool_name, &args),
                    ),
                )
                .await
                {
                    Ok(inner) => inner,
                    Err(_) => {
                        warn!(
                            "子代理 [{}] 工具 '{}' 执行超过 {}s，判定该工具失败并继续后续迭代",
                            id, tool_name, SUBAGENT_TOOL_TIMEOUT_SECS
                        );
                        messages.push(ChatMessage::tool_result(
                            &call_id,
                            format!(
                                "工具执行超时：'{}' 在 {}s 内未返回，已中止。\
                                 请缩小操作范围（分批读取/限定目录/拆分命令）后重试，\
                                 不要用相同的大范围参数再次调用。",
                                tool_name, SUBAGENT_TOOL_TIMEOUT_SECS
                            ),
                        ));
                        continue;
                    }
                };

                let (result_content, write_ok) = match result {
                    Ok(exec_result) => {
                        let ok = exec_result.success;
                        if ok {
                            (exec_result.content.unwrap_or_default(), true)
                        } else {
                            (
                                format!(
                                    "工具执行失败: {}",
                                    exec_result.error.unwrap_or_else(|| "未知错误".to_string())
                                ),
                                false,
                            )
                        }
                    }
                    Err(e) => (format!("工具执行错误: {}", e), false),
                };

                // v1.0.464：如实登记「实际落盘」账本。
                // 必须建立在**执行结果**上而非模型自述上：子代理常在 edit_file
                // 因 old_str 不匹配失败后仍写「已修复」，父代理据此汇报用户就会失真。
                if Self::is_file_modifying_tool(&tool_name) {
                    if write_ok {
                        if let Some(path) = Self::extract_path_from_args(&args) {
                            let shown = path.to_string_lossy().to_string();
                            if !files_written.contains(&shown) {
                                files_written.push(shown);
                            }
                        }
                    } else {
                        write_failures += 1;
                    }
                }

                // 将工具结果添加到对话历史
                messages.push(ChatMessage::tool_result(&call_id, &result_content));
            }

            iterations += 1;
        }

        // 达到限制，收集最终产出
        // v1.0.336 结论保全：旧实现只取最后一条 assistant 消息。探索型子代理在
        // 触顶前每一轮通常只发起工具调用（assistant content 为空），发现全攒着
        // "最后一轮再写"，结果预算耗尽 → 最后一条 assistant 是空的 → 全部探索
        // 成果归零、5 个代理集体报失败（2026-09-18 真实事故，25 万 token 白烧）。
        // 现在聚合全部 assistant 非空正文（保序去重），只要中途留下过实质发现，
        // 就作为"不完整结论"成功返回并醒目标注截断，让父代理能利用已有成果而不是
        // 从零重查；只有完全没有留下任何正文时才判失败。
        let partial_output = self.collect_partial_findings(&messages);
        let final_output = partial_output.clone().unwrap_or_else(|| {
            messages
                .iter()
                .rev()
                .find(|m| m.role == "assistant")
                .map(|m| m.content.as_text())
                .unwrap_or_default()
        });

        // v1.0.327：达到迭代/token 上限但没有任何正文产出时，不能报成功——
        // 父代理会据此误以为子代理已完成审查/修复。返回明确失败，由父代理决定重试或亲自处理。
        // v1.0.336：错误信息带上真实触顶原因（迭代/Token/费用）与已耗资源，
        // 并给出可操作的粒度建议，帮助父代理决定"缩小范围重试"还是"亲自窄查"。
        if final_output.trim().is_empty() {
            let reason = limit_reason.unwrap_or("资源上限");
            return Ok(Self::aborted_outcome(
                CoreError::Internal(format!(
                    "子代理 [{}] 达到{reason}（迭代 {}/{}，累计 token {}/{}）且未产出任何结论正文，任务未完成。\
                     常见原因：任务范围太宽（单个子代理被要求排查 5 个以上方向）或读取了过多大文件，\
                     建议把任务收窄到 1 个区域、2-3 个具体检查点后重试，或由主代理亲自定向排查",
                    id, iterations, config.max_iterations, total_tokens, config.max_tokens,
                    reason = reason,
                )),
                total_input_tokens,
                total_output_tokens,
                iterations,
                files_written,
                write_failures,
            ));
        }

        // 有阶段性结论但确实是触顶退出的：标注"不完整"，避免父代理当成全覆盖结论
        if partial_output.is_some() {
            if let Some(reason) = limit_reason {
                warn!(
                    "子代理 [{}] 达到{reason}，保全阶段性结论（{} 字符，迭代 {}/{}，token {}/{}）",
                    id,
                    final_output.chars().count(),
                    iterations,
                    config.max_iterations,
                    total_tokens,
                    config.max_tokens,
                    reason = reason,
                );
                return Ok(SubagentRunOutcome {
                    output: format!(
                        "⚠️ **注意：子代理达到{reason}，以下为不完整的阶段性结论（迭代 {it}/{max_it}，token {tok}/{max_tok}），未覆盖全部任务点，请主代理补查剩余部分。**\n\n{out}",
                        reason = reason,
                        it = iterations,
                        max_it = config.max_iterations,
                        tok = total_tokens,
                        max_tok = config.max_tokens,
                        out = final_output,
                    ),
                    input_tokens: total_input_tokens,
                    output_tokens: total_output_tokens,
                    iterations,
                    files_written,
                    write_failures,
                    abort_reason: None,
                    structured: None,
                });
            }
        }
        Ok(SubagentRunOutcome {
            output: final_output,
            input_tokens: total_input_tokens,
            output_tokens: total_output_tokens,
            iterations,
            files_written,
            write_failures,
            abort_reason: None,
            structured: None,
        })
    }
}
