// =============================================================================
// SinoCode Core - Agent Loop: Review / Simplify
// =============================================================================

use super::*;

/// `merge:true` 改写匹配的最小公共前缀（归一化后的字符数）。
///
/// 取 8 是为了避开「步骤 A / 步骤 B」这类短计划：正常条目改写（补版本号、
/// 改措辞）公共前缀都远超 8；短前缀不猜，宁可追加也不并错。
const MERGE_MATCH_MIN_PREFIX: usize = 8;

/// 待办状态优先级：completed > in_progress > pending（去重时取最先进者）。
fn status_rank(status: &str) -> u8 {
    match status {
        "completed" => 2,
        "in_progress" => 1,
        _ => 0,
    }
}

impl AgentLoop {
    // =========================================================================
    // Review / Simplify 命令
    // =========================================================================

    /// 执行代码审查
    ///
    /// 为每个审查维度依次启动一个只读子代理审查代码，
    /// 汇总审查结果后输出结构化报告。
    /// 当前实现为框架+事件系统，实际审查逻辑通过子代理的 prompt 注入实现。
    pub async fn execute_review(
        &mut self,
        dimensions: Vec<ReviewDimension>,
        file_paths: Option<Vec<String>>,
    ) -> CoreResult<Vec<ReviewResult>> {
        let mut results = Vec::with_capacity(dimensions.len());
        for dimension in dimensions {
            let prompt = self.build_review_prompt(&dimension, &file_paths);

            // 记录审查开始事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ReviewStarted {
                    dimension: dimension.to_string(),
                })
                .await;

            // 如果有子代理管理器，通过子代理执行审查
            let result = if let Some(ref manager) = self.subagent_manager {
                // 父会话缓存路由键透传给审查子代理：与父会话共享网关缓存区。
                manager.set_prompt_cache_key(self.prompt_cache_key());
                let config = crate::subagent::SubagentConfig {
                    agent_type: crate::subagent::SubagentType::Explore,
                    name: format!("review_{}", dimension),
                    description: format!("{}审查代理", dimension),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: Some(prompt),
                    max_iterations: 10,
                    max_tokens: 50_000,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: crate::subagent::ModelSelectionStrategy::Auto {
                        // 硬编码模型名（deepseek-v4-flash 等）可能不被用户 provider 支持，
                        // 导致子代理一启动即 400 失败。统一使用父代理当前模型，保证可用。
                        simple_model: Some(self.model_name().to_string()),
                        medium_model: Some(self.model_name().to_string()),
                        complex_model: Some(self.model_name().to_string()),
                    },
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    // Bug H3 修复：子代理 cancellation_token 应使用 child_token()
                    // 以便父 agent 取消时级联传播到子代理
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                    output_schema: None,
                };

                // v1.0.410：触发 SubagentStart 生命周期 hook（Observer）
                let subagent_name = config.name.clone();
                self.notify_lifecycle_hook(HookEvent::SubagentStart, Some(&subagent_name))
                    .await;
                let review_outcome = match manager
                    .execute(config, "请审查代码并报告发现的问题。".to_string())
                    .await
                {
                    Ok(sub_result) => {
                        // 尝试从子代理输出中解析审查结果
                        parse_review_output(&dimension, &sub_result.output)
                    }
                    Err(e) => {
                        warn!("审查子代理执行失败 ({}): {}", dimension, e);
                        ReviewResult {
                            dimension: dimension.to_string(),
                            issues: vec![],
                            score: 0,
                            suggestions: vec![format!("审查子代理执行失败: {}", e)],
                        }
                    }
                };
                // v1.0.410：触发 SubagentStop 生命周期 hook（Observer）
                self.notify_lifecycle_hook(HookEvent::SubagentStop, Some(&subagent_name))
                    .await;
                review_outcome
            } else {
                // R9-IMPROVE-005 (AGENT-002): 没有子代理管理器时，此前返回 score:8 的空壳
                // 结果，让前端显示虚假的"良好"评分，严重误导用户决策。改为返回 score:0 并
                // 通过 issues 明确告知"审查功能未启用"，让用户知道这不是真实评分。
                ReviewResult {
                    dimension: dimension.to_string(),
                    issues: vec![ReviewIssue {
                        severity: "info".to_string(),
                        file_path: None,
                        line_number: None,
                        description: format!(
                            "代码审查功能未启用：未配置 SubagentManager。无法对「{}」维度进行实际审查，当前评分 0 不代表代码质量。",
                            dimension
                        ),
                        fix_suggestion: Some(
                            "若需启用代码审查，请在配置中设置 subagent_manager.".to_string(),
                        ),
                    }],
                    score: 0,
                    suggestions: vec![
                        "若需启用代码审查，请在配置中设置 subagent_manager.".to_string(),
                    ],
                }
            };

            // 记录审查完成事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ReviewCompleted {
                    dimension: dimension.to_string(),
                    score: result.score,
                    issue_count: result.issues.len(),
                })
                .await;

            results.push(result);
        }

        Ok(results)
    }

    /// 任务完成前自动代码审查（auto_review 配置开关，默认关）。
    ///
    /// v1.0.410 起兑现设置描述的两个语义：
    /// 1. **repo_map 阶段**——先用 git 工作区状态（未提交改动；若 auto_commit
    ///    已提交则取最近一次提交）精确定位本轮变更文件，作为审查子代理作用域，
    ///    非 git 仓库才回退全仓扫描，显著降低子代理 token 与耗时；
    /// 2. **回写小结**——各维度结果汇总为 Markdown，经 `ReviewSummary` 事件
    ///    在对话流展示，并以 system 消息写入会话历史（后续轮次模型可见）。
    ///
    /// `auto_review` 关闭或未配置 SubagentManager 时不做任何事（避免额外成本）。
    pub(super) async fn maybe_run_auto_review(&mut self) -> CoreResult<()> {
        if !self.config.auto_review || self.subagent_manager.is_none() {
            return Ok(());
        }
        // v1.0.410：努力级别 Fast（快速模式）跳过详细验证，使"努力级别"设置真实影响行为
        if self.config.agent_effort_level.skip_review() {
            info!("agent_effort_level=fast：跳过自动代码审查");
            return Ok(());
        }

        // ① repo_map：本轮变更文件清单
        let changed = self.collect_changed_files_for_review().await;
        let file_paths = if changed.is_empty() {
            None
        } else {
            Some(changed.clone())
        };

        let dimensions = vec![
            ReviewDimension::Security,
            ReviewDimension::Performance,
            ReviewDimension::Maintainability,
        ];
        let results = self.execute_review(dimensions, file_paths).await?;

        // ② 汇总 + 回写
        if results.is_empty() {
            return Ok(());
        }
        let markdown = format_review_summary(&results, &changed);
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ReviewSummary {
                markdown: markdown.clone(),
            })
            .await;
        self.messages.push(ChatMessage::system(format!(
            "【自动代码审查小结（auto_review，仅提示，不代表用户意见）】\n{}",
            markdown
        )));
        info!(
            "auto_review 完成：{} 个维度，小结已回写会话历史",
            results.len()
        );
        Ok(())
    }

    /// 收集本轮变更文件作为审查作用域（repo_map 的轻量实现）。
    ///
    /// 依次尝试：① `git status --porcelain` 未提交改动（含 untracked）；
    /// ② 若为空（常见于 auto_commit 已提交），取最近一次提交
    /// `git diff --name-only HEAD~1 HEAD`；都失败/非 git 仓库返回空 Vec
    /// （调用方回退全仓审查）。结果去重并限制 30 个，避免 prompt 膨胀。
    pub(super) async fn collect_changed_files_for_review(&self) -> Vec<String> {
        use tokio::process::Command;
        #[cfg(target_os = "windows")]
        fn setup_no_window(cmd: &mut Command) {
            cmd.creation_flags(0x08000000);
        }
        #[cfg(not(target_os = "windows"))]
        fn setup_no_window(_cmd: &mut Command) {}

        async fn run_git(root: &std::path::Path, args: &[&str]) -> Option<String> {
            let mut cmd = Command::new("git");
            cmd.args(args)
                .current_dir(root)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            setup_no_window(&mut cmd);
            let out = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
                .await
                .ok()?
                .ok()?;
            if !out.status.success() {
                return None;
            }
            Some(String::from_utf8_lossy(&out.stdout).to_string())
        }

        fn parse_porcelain(text: &str) -> Vec<String> {
            text.lines()
                .filter_map(|l| {
                    // porcelain v1：前 2 列状态 + 空格 + 路径；rename 含 " -> "
                    let path = l.get(3..)?.trim();
                    let path = path.rsplit(" -> ").next().unwrap_or(path);
                    if path.is_empty() {
                        None
                    } else {
                        Some(path.to_string())
                    }
                })
                .collect()
        }

        let mut files: Vec<String> = Vec::new();
        if let Some(text) = run_git(&self.project_root, &["status", "--porcelain=v1"]).await {
            files = parse_porcelain(&text);
        }
        if files.is_empty() {
            if let Some(text) = run_git(
                &self.project_root,
                &["diff", "--name-only", "HEAD~1", "HEAD"],
            )
            .await
            {
                files = text
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
        }
        files.sort();
        files.dedup();
        files.truncate(30);
        files
    }

    /// 构建审查提示词
    pub(super) fn build_review_prompt(
        &self,
        dimension: &ReviewDimension,
        file_paths: &Option<Vec<String>>,
    ) -> String {
        let files_desc = match file_paths {
            Some(paths) => paths.join(", "),
            None => "整个项目".to_string(),
        };

        match dimension {
            ReviewDimension::Security => format!(
                "你是安全性审查专家。请审查以下文件的安全性: {}\n\n\
                 关注:\n\
                 1. SQL 注入、XSS、CSRF 等常见漏洞\n\
                 2. 敏感信息泄露（硬编码密钥、日志中的敏感数据）\n\
                 3. 不安全的加密算法或随机数生成器\n\
                 4. 路径遍历、命令注入等攻击向量\n\
                 5. 权限和认证问题\n\n\
                 每个问题含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Performance => format!(
                "你是性能审查专家。请审查以下文件的性能: {}\n\n\
                 关注:\n\
                 1. 不必要的内存分配和拷贝\n\
                 2. O(n²) 或更高复杂度的算法\n\
                 3. 阻塞 I/O 操作\n\
                 4. 缺少缓存或重复计算\n\
                 5. 资源泄露（未关闭的连接、文件句柄）\n\n\
                 每个问题含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Maintainability => format!(
                "你是可维护性审查专家。请审查以下文件的可维护性: {}\n\n\
                 关注:\n\
                 1. 过长的函数或方法（>50行）\n\
                 2. 过深的嵌套（>3层）\n\
                 3. 重复代码\n\
                 4. 缺少错误处理\n\
                 5. 不清晰的命名和注释\n\n\
                 每个问题含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Style => format!(
                "你是代码风格审查专家。请审查以下文件的代码风格: {}\n\n\
                 关注:\n\
                 1. 命名规范一致性\n\
                 2. 代码格式化问题\n\
                 3. 注释质量\n\
                 4. 模块组织\n\
                 5. API 设计一致性\n\n\
                 每个问题含严重程度、文件路径、行号、描述和修复建议。\n\
                 输出格式:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
        }
    }

    /// 执行代码简化分析
    ///
    /// 审查代码后自动提出简化建议，识别冗余代码、过度抽象、不必要的复杂性。
    /// 当前实现为框架+事件系统，实际简化逻辑通过子代理的 prompt 注入实现。
    pub async fn execute_simplify(
        &mut self,
        file_paths: Vec<String>,
    ) -> CoreResult<Vec<SimplifyResult>> {
        let mut results = Vec::with_capacity(file_paths.len());

        for file_path in &file_paths {
            let prompt = format!(
                "你是代码简化专家。请分析以下文件的代码复杂性并提出简化建议: {}\n\n\
                 关注:\n\
                 1. 过度抽象（不必要的 trait、泛型、设计模式）\n\
                 2. 冗余代码（重复逻辑、无用变量）\n\
                 3. 不必要的复杂性（过度嵌套、复杂条件）\n\
                 4. 可合并的函数或模块\n\
                 5. 可用标准库替代的自定义实现\n\n\
                 每条建议都给出原始代码和简化后代码。\n\
                 输出格式:\n\
                 ## 复杂性问题:\n\
                 - [类型] 位置 - 描述\n\
                 ## 简化建议:\n\
                 - [类型] 描述\n\
                   原始: `代码`\n\
                   简化: `代码`\n\
                 ## 可节省行数: X",
                file_path
            );

            // 记录简化分析开始事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::SimplifyStarted {
                    file_path: file_path.clone(),
                })
                .await;

            // 如果有子代理管理器，通过子代理执行简化分析
            let result = if let Some(ref manager) = self.subagent_manager {
                // 父会话缓存路由键透传给简化子代理：与父会话共享网关缓存区。
                manager.set_prompt_cache_key(self.prompt_cache_key());
                let config = crate::subagent::SubagentConfig {
                    agent_type: crate::subagent::SubagentType::Explore,
                    name: format!("simplify_{}", file_path.replace(['/', '\\', '.'], "_")),
                    description: format!("简化分析代理: {}", file_path),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: Some(prompt),
                    max_iterations: 10,
                    max_tokens: 50_000,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: crate::subagent::ModelSelectionStrategy::Auto {
                        // 硬编码模型名可能不被用户 provider 支持，统一使用父代理当前模型
                        simple_model: Some(self.model_name().to_string()),
                        medium_model: Some(self.model_name().to_string()),
                        complex_model: Some(self.model_name().to_string()),
                    },
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    // Bug H3 修复：子代理 cancellation_token 应使用 child_token()
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                    output_schema: None,
                };

                match manager
                    .execute(config, "请分析代码复杂性并提出简化建议。".to_string())
                    .await
                {
                    Ok(sub_result) => parse_simplify_output(file_path, &sub_result.output),
                    Err(e) => {
                        warn!("简化分析子代理执行失败 ({}): {}", file_path, e);
                        SimplifyResult {
                            file_path: file_path.clone(),
                            complexities: vec![],
                            suggestions: vec![],
                            lines_savable: 0,
                        }
                    }
                }
            } else {
                // R9-IMPROVE-005 (AGENT-002): 没有子代理管理器时，此前返回空壳结果，
                // 让用户以为已执行简化分析。改为通过 suggestions 明确告知"功能未启用"。
                SimplifyResult {
                    file_path: file_path.clone(),
                    complexities: vec![],
                    suggestions: vec![SimplifySuggestion {
                        suggestion_type: "info".to_string(),
                        description: "代码简化分析功能未启用：未配置 SubagentManager。无法对文件进行实际简化分析。".to_string(),
                        original: None,
                        simplified: None,
                    }],
                    lines_savable: 0,
                }
            };

            // 记录简化分析完成事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::SimplifyCompleted {
                    file_path: file_path.clone(),
                    suggestion_count: result.suggestions.len(),
                    lines_savable: result.lines_savable,
                })
                .await;

            results.push(result);
        }

        Ok(results)
    }

    /// 生成会话回顾摘要
    ///
    /// 参考 /recap 功能：返回会话时自动总结之前的内容。
    /// 使用模型生成摘要，如果模型不可用则降级为简单统计。
    pub async fn recap(&mut self) -> CoreResult<String> {
        if self.messages.is_empty() {
            return Ok("这是一个新会话，没有历史消息。".to_string());
        }

        // 构建回顾提示词
        let conversation = self
            .messages
            .iter()
            .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
            .map(|m| {
                format!(
                    "{:?}: {}",
                    m.role,
                    m.content.as_text().chars().take(500).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        let recap_prompt = format!(
            "请为以下对话生成简洁的回顾摘要，包括：\n\
             1. 主要话题\n\
             2. 已完成的工作\n\
             3. 未完成的任务\n\
             4. 关键决策与结论\n\n\
             对话内容:\n{}",
            conversation
        );

        // 使用模型生成摘要
        let request = ChatRequest::new(self.model_name(), vec![ChatMessage::user(recap_prompt)])
            .with_cancel_token(self.cancellation_token.clone());

        match self.provider.chat(request).await {
            Ok(response) => {
                // v1.0.392：recap 摘要同样是计费模型调用，计入任务统计
                let recap_model = self.model_name().to_string();
                self.account_aux_usage(&response.usage, &recap_model, "recap");
                if let Some(choice) = response.choices.into_iter().next() {
                    Ok(choice.message.content.as_text())
                } else {
                    Ok("模型返回空响应。".to_string())
                }
            }
            Err(_) => {
                // 降级：使用简单摘要
                let user_count = self.messages.iter().filter(|m| m.role == "user").count();
                let assistant_count = self
                    .messages
                    .iter()
                    .filter(|m| m.role == "assistant")
                    .count();
                Ok(format!(
                    "会话回顾: 共 {} 条用户消息, {} 条助手回复。会话内容较长，建议使用 /compact 压缩。",
                    user_count, assistant_count
                ))
            }
        }
    }

    /// 从模型本次输出中解析并同步任务步骤计划（任务进度栏的勾选式清单）。
    ///
    /// 兼容多种声明方式：
    /// - `[task-step]步骤描述[/task-step]`：声明/更新有序步骤列表（可多个，按出现顺序）
    /// - `[task-current N]`：标记已完成步骤数（1..=len）
    /// - 未使用标记时，回退解析「计划/步骤」段落中的编号列表或表格行（如「📌 实施计划（8 步）」后的 1. xxx / 1\txxx\t说明）
    ///
    /// 任一发生变化时向前端发射 TaskSteps 事件。
    pub(super) async fn sync_task_steps(&mut self, content: &str) {
        if content.trim().is_empty() {
            return;
        }
        let mut new_steps: Vec<String> = Self::parse_task_step_markers(content);
        let mut current = self.state.task_current;

        let cur_open = "[task-current ";
        if let Some(s) = content.find(cur_open) {
            let after = &content[s + cur_open.len()..];
            if let Some(e) = after.find(']') {
                if let Ok(n) = after[..e].trim().parse::<usize>() {
                    current = n;
                }
            }
        }

        // 未使用标记声明步骤时，回退解析「计划/步骤」段落；仅当尚无计划时生效，
        // 避免后续普通编号列表（如总结要点）覆盖已建立的任务计划
        // 额外保护：如果内容包含 summary-start（总结），不进行回退解析
        if new_steps.is_empty()
            && self.state.task_steps.is_empty()
            && !content.contains("<summary-start>")
            && !content.contains("<interrupt-start>")
        {
            new_steps = Self::parse_plan_section_steps(content);
        }

        let steps_changed = !new_steps.is_empty() && new_steps != self.state.task_steps;
        if steps_changed {
            self.state.task_steps = new_steps;
            // 步骤列表被模型标记重建时，清空 todo_write 同步的状态数组，
            // 避免后续 merge 更新基于过期状态计算完成数
            self.state.task_step_statuses.clear();
        }
        let current_changed = current != self.state.task_current;
        if current_changed {
            self.state.task_current = current;
        }

        if (steps_changed || current_changed) && !self.state.task_steps.is_empty() {
            let _ = self
                .event_tx
                .send(AgentStreamEvent::TaskSteps {
                    steps: self.state.task_steps.clone(),
                    current: self.state.task_current,
                })
                .await;
        }
    }

    /// 从 todo_write 工具参数同步任务步骤（任务进度栏的勾选式清单）。
    ///
    /// todo_write 是任务列表的权威来源：每次调用后根据 todos 更新步骤与完成数，
    /// 确保进度条实时反映任务状态变化。此前仅依赖模型输出 `[task-step]` 标记，
    /// 模型调用 todo_write 后不再输出标记时进度条会停滞不更新。
    /// E2：检查历史里是否有 `verify` 命令的成功结果（可选匹配 `expect`）。
    ///
    /// 只看 role=tool 的消息，并通过 tool_call_id 关联回 assistant 的 run_command，
    /// 避免把"读了一个无关文件"当成验证。
    ///
    /// 2026-11-29 会话实证：模型写的 verify 常是复合命令（`&&` 连接，如
    /// `grep -c ... && grep -c ...`、`cargo fmt ... && echo OK`）。旧实现要求
    /// 历史命令完整包含整条 verify 串，而执行器是按分段跑的，几乎必然失配，
    /// 导致已完成的 todo 被批量退回 in_progress → 模型反复重写 todo 并重复总结。
    /// 改为按 shell 分隔符拆片段后逐段匹配：任一核心片段有成功证据即算验证通过。
    fn has_verification_evidence(&self, verify: &str, expect: Option<&str>) -> bool {
        let mut command_by_id: std::collections::HashMap<&str, String> =
            std::collections::HashMap::new();
        let mut failed_ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for msg in &self.messages {
            let Some(calls) = msg.tool_calls.as_ref() else {
                continue;
            };
            for tc in calls {
                if tc.function.name != "run_command" {
                    continue;
                }
                let Ok(args) = serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                else {
                    continue;
                };
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                    command_by_id.insert(tc.id.as_str(), cmd.to_string());
                }
            }
        }
        // 会话镜像 replace/reset 会让同一 tool_call_id 出现多条 tool 结果；
        // 必须先扫全部结果收集明确失败，再倒序找成功证据，否则倒序会先
        // 看到后面的成功副本并提前返回，把失败证据洗白。
        for msg in &self.messages {
            if msg.role != "tool" {
                continue;
            }
            if let Some(id) = msg.tool_call_id.as_deref() {
                let content = msg.content.as_text();
                if content.contains("执行失败") || content.contains("参数校验失败") {
                    failed_ids.insert(id);
                }
            }
        }

        for msg in self.messages.iter().rev() {
            if msg.role != "tool" {
                continue;
            }
            let Some(id) = msg.tool_call_id.as_deref() else {
                continue;
            };
            // 同一 tool_call_id 可能在会话镜像的 replace/reset 记录里出现
            // 多次；只要有一条结果明确失败，就不能拿后面的成功副本当验证证据。
            let content = msg.content.as_text();
            if failed_ids.contains(id) {
                continue;
            }
            let Some(cmd) = command_by_id.get(id) else {
                continue;
            };
            if let Some(expect) = expect {
                if !content.contains(expect) {
                    continue;
                }
            }
            if Self::verification_matches(verify, cmd) {
                return true;
            }
        }
        false
    }

    /// 判断 verify 命令是否被某条历史命令覆盖。
    ///
    /// 按 shell 分隔符把 verify 拆成子命令，只保留「核心片段」（排除
    /// `echo`/`true`/`cd` 等纯标记），任一核心片段被历史命令包含即算通过——
    /// 这样复合 verify（`cargo fmt ... && echo OK`）的核心命令单独跑过也算证据。
    /// 纯标记没有核心片段时直接返回 false（不能凭空算验证）。只做精确子串，
    /// 不做模糊关键词匹配，避免把无关命令误判成验证证据。
    fn verification_matches(verify: &str, history_cmd: &str) -> bool {
        let history = Self::collapse_whitespace(history_cmd);
        verify
            .split([';', '\n', '&', '|'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| {
                let lower = s.to_ascii_lowercase();
                !(matches!(lower.as_str(), "echo" | "true" | "cd")
                    || lower.starts_with("echo ")
                    || lower.starts_with("cd "))
            })
            .any(|fragment| {
                history.contains(fragment) || history.contains(&Self::collapse_whitespace(fragment))
            })
    }

    fn collapse_whitespace(value: &str) -> String {
        value.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    pub(super) async fn sync_task_steps_from_todo_write(&mut self, args: &serde_json::Value) {
        // v1.0.457：这里拿到的是 agent 侧自己解析的原始参数，未经执行器的形态归一。
        // 模型把条目字段拍平到顶层时（{"content": ..., "status": ...}），
        // 执行器会归一后成功执行，但本函数若不做同样的归一，任务进度栏就
        // 永远同步不到 —— 表现为「工具显示成功、进度栏不动」。
        // 归一函数对已含 todos 的参数返回 None，重复调用安全。
        let canonical_args = sinocode_tools::normalize_todo_write_args(args);
        let args: &serde_json::Value = canonical_args.as_ref().unwrap_or(args);

        let Some(todos) = args.get("todos").and_then(|v| v.as_array()) else {
            return;
        };
        let merge = args.get("merge").and_then(|v| v.as_bool()).unwrap_or(false);

        // v1.0.442：`todos: []` + `merge:false` = 显式清空任务列表。
        //
        // 【为什么必须支持】Goal Gate 判定读的是 task_step_statuses（:14712）。
        // 当模型判断任务已全部完成、想用「清空列表」来解除拦截时，旧的
        // 「空数组直接 return」让这个意图完全无效 —— 列表纹丝不动，gate 继续拦。
        // 语义上 `merge:false` 已经是「以本次 todos 全量替换」，那么空数组的
        // 自然含义就是「替换为空」。merge:true 传空数组则无意义（无事可做），仍忽略。
        if todos.is_empty() {
            if merge {
                return;
            }
            if !self.state.task_steps.is_empty()
                || !self.state.task_step_statuses.is_empty()
                || self.state.task_current != 0
            {
                self.state.task_steps.clear();
                self.state.task_step_statuses.clear();
                self.state.task_current = 0;
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::TaskSteps {
                        steps: Vec::new(),
                        current: 0,
                    })
                    .await;
            }
            return;
        }

        // 提取每个任务的描述与状态（兼容 content/description 两种字段名）
        //
        // v1.0.457：优先级改为 **content 优先**，与工具回执（`execute_todo_write`）
        // 完全一致。此前这里是 description 优先 —— 模型同时给出两个字段时，
        // 工具回执打印 content、任务栏与注入提示却用 description，
        // 同一份 todo 在两个视图里显示不同文字（会话实证：回执
        // 「派子代理并行深查三大区域」vs 任务栏「核心/UI/题库数据」），
        // 模型据此难以判断自己刚才到底写入了什么。
        struct TodoEntry {
            desc: String,
            status: String,
            verify: Option<String>,
            expect: Option<String>,
        }
        let mut entries: Vec<TodoEntry> = Vec::new();
        for todo in todos {
            let desc = todo
                .get("content")
                .or_else(|| todo.get("description"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if desc.is_empty() {
                continue;
            }
            let status = todo
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending")
                .to_string();
            let verify = todo
                .get("verify")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let expect = todo
                .get("expect")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            entries.push(TodoEntry {
                desc,
                status,
                verify,
                expect,
            });
        }
        if entries.is_empty() {
            return;
        }

        // E2：带 verify 的条目标记 completed 时，必须在历史工具结果里找到
        // 对应的成功验证；找不到就退回 in_progress，并注入具体验证命令。
        let mut blocked: Vec<(String, String)> = Vec::new();
        for entry in entries.iter_mut() {
            if entry.status != "completed" {
                continue;
            }
            if let Some(verify) = entry.verify.clone() {
                if !self.has_verification_evidence(&verify, entry.expect.as_deref()) {
                    entry.status = "in_progress".to_string();
                    blocked.push((entry.desc.clone(), verify));
                }
            }
        }

        // merge=true 时与现有步骤合并（按描述匹配更新状态，新描述追加到末尾）
        let mut steps: Vec<String>;
        let mut statuses: Vec<String>;
        if merge && !self.state.task_steps.is_empty() {
            steps = self.state.task_steps.clone();
            statuses = self.state.task_step_statuses.clone();
            // 补齐长度（旧会话可能没有状态数组）
            while statuses.len() < steps.len() {
                statuses.push("pending".to_string());
            }
            for entry in entries {
                let new_norm = super::task_completion::normalize_todo_text(&entry.desc);
                // 1) 归一化精确匹配：空白/大小写/全半角冒号差异不算两个条目。
                let exact = steps
                    .iter()
                    .position(|s| super::task_completion::normalize_todo_text(s) == new_norm);
                // 2) 保守的改写匹配：模型常把同一条目改写后以 merge 提交。
                //    旧实现只认逐字相同 → 追加新条目，旧条目永远停在
                //    pending/in_progress，Goal Gate 因而把已完成的收尾判成
                //    「todo 未清零」，逼模型再跑一轮同步 + 重发总结
                //    （2026-12-14 14:28 会话：merge 改写把 13 项膨胀到 17 项，
                //    其中 3 pending + 2 in_progress 全是旧措辞的幽灵副本）。
                //    只在未完成条目里找，且要求足够长的公共前缀；有多个同样
                //    接近的候选时不猜（宁可追加也不并错）。
                let rephrased = exact.or_else(|| {
                    let mut best: Option<(usize, usize)> = None; // (idx, 前缀长度)
                    let mut second = 0usize;
                    for (idx, step) in steps.iter().enumerate() {
                        if statuses[idx] == "completed" {
                            continue;
                        }
                        let old_norm = super::task_completion::normalize_todo_text(step);
                        let prefix =
                            super::task_completion::common_prefix_chars(&old_norm, &new_norm);
                        if prefix < MERGE_MATCH_MIN_PREFIX {
                            continue;
                        }
                        // pending 条目还要求前缀覆盖较短文本的一半以上，
                        // 避免把「步骤 A」「步骤 B」这类短计划并掉；
                        // in_progress 条目本身就在收尾，长前缀即视为同一条目。
                        if statuses[idx] == "pending"
                            && prefix * 2 < old_norm.chars().count().min(new_norm.chars().count())
                        {
                            continue;
                        }
                        match best {
                            Some((_, best_prefix)) if prefix > best_prefix => {
                                second = second.max(best_prefix);
                                best = Some((idx, prefix));
                            }
                            Some(_) => second = second.max(prefix),
                            None => best = Some((idx, prefix)),
                        }
                    }
                    match best {
                        // 唯一最佳，或明显优于次佳，才认定是同一条目。
                        Some((idx, prefix)) if second == 0 || prefix >= second + 4 => Some(idx),
                        _ => None,
                    }
                });
                match rephrased {
                    Some(idx) => {
                        // completed 不因改写降级为 pending/in_progress：模型
                        // 若确实要重开，应在下一次全量提交里显式表达。
                        if !(statuses[idx] == "completed" && entry.status != "completed") {
                            statuses[idx] = entry.status;
                        }
                        // 同步为最新措辞，后续 merge 才能继续按原文命中。
                        if steps[idx] != entry.desc {
                            steps[idx] = entry.desc;
                        }
                    }
                    None => {
                        steps.push(entry.desc);
                        statuses.push(entry.status);
                    }
                }
            }
            // 3) 去重：历史遗留的重复条目（旧版 merge 逐字匹配的产物）在
            //    下一次 merge 时合并，状态取最先进者，避免 gate 永远读到
            //    一条 pending 的“幽灵”副本。
            let mut seen: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut dedup_steps: Vec<String> = Vec::with_capacity(steps.len());
            let mut dedup_statuses: Vec<String> = Vec::with_capacity(statuses.len());
            for (step, status) in steps.into_iter().zip(statuses) {
                let key = super::task_completion::normalize_todo_text(&step);
                if let Some(&idx) = seen.get(&key) {
                    if status_rank(&status) > status_rank(&dedup_statuses[idx]) {
                        dedup_statuses[idx] = status;
                    }
                } else {
                    seen.insert(key, dedup_steps.len());
                    dedup_steps.push(step);
                    dedup_statuses.push(status);
                }
            }
            steps = dedup_steps;
            statuses = dedup_statuses;
        } else {
            steps = entries.iter().map(|e| e.desc.clone()).collect();
            statuses = entries.iter().map(|e| e.status.clone()).collect();
        }

        let completed = statuses.iter().filter(|s| *s == "completed").count();
        // 关键修复：如果没有任务被标记为 completed，但有任务处于 in_progress 状态，
        // 则将 in_progress 的任务也计入已完成数的统计（从 in_progress 开始计算）
        let has_in_progress = statuses.iter().any(|s| *s == "in_progress");
        let effective_completed = if completed == 0 && has_in_progress {
            statuses
                .iter()
                .filter(|s| *s == "in_progress" || *s == "completed")
                .count()
        } else {
            completed
        };
        let steps_changed = steps != self.state.task_steps;
        // v1.0.442 关键修复：状态必须能**独立**于描述变化提交。
        //
        // 【事故原委】此前 statuses 的赋值被嵌在 `if steps_changed` 分支内
        // （`self.state.task_steps = steps; self.state.task_step_statuses = statuses;`），
        // 于是模型只要**不修改任务描述文本**（收尾阶段把 N 项全标 completed 正是如此），
        // 即使 status 全部改对，statuses 也被静默丢弃 —— 工具回执还照样打印
        // `[x] ×N`，模型据此认为写成功了。
        //
        // 【后果链】`task_step_statuses` 永久停在旧的 [c,c,c,c,c,in_progress] →
        // ① extract_todo_write_status()（Goal Gate 判定唯一数据源，:14712）永远算出
        //    「进行中 1」→ 每轮强总结都被拦，注入「第 N/12 次续写提示」，
        //    模型于是一轮轮重复写同一状态（实测连写 8 次全部无效）；
        // ② 同时 task_current 被 current_changed 单独更新成 6 → 进度条显示 6/6
        //    而 gate 说 5/6，自相矛盾，模型因此开始怀疑框架、反复推理 gate 语义。
        //
        // 【修法】描述与状态是两个正交维度，任一变化都要提交。
        let statuses_changed = statuses != self.state.task_step_statuses;
        let current_changed = effective_completed != self.state.task_current;
        if steps_changed {
            self.state.task_steps = steps;
        }
        if steps_changed || statuses_changed {
            self.state.task_step_statuses = statuses;
        }
        if current_changed {
            self.state.task_current = effective_completed;
        }

        if (steps_changed || statuses_changed || current_changed)
            && !self.state.task_steps.is_empty()
        {
            let _ = self
                .event_tx
                .send(AgentStreamEvent::TaskSteps {
                    steps: self.state.task_steps.clone(),
                    current: self.state.task_current,
                })
                .await;
        }

        // E2：被退回的条目给出具体验证命令，避免模型只改状态不补证据。
        if !blocked.is_empty() {
            let lines = blocked
                .iter()
                .map(|(desc, verify)| format!("- {desc}\n  验证命令: {verify}"))
                .collect::<Vec<_>>()
                .join("\n");
            self.messages.push(ChatMessage::user_injected(format!(
                "<system-reminder>\n以下待办被标记为 completed，但历史里找不到对应的验证证据，\
                 已退回 in_progress：\n{lines}\n请先执行对应验证命令并确认输出，再重新标记完成。\n\
                 </system-reminder>"
            )));
        }

        // ── Plan-Boundary Compaction 检测 ──────────────────────────────────────
        // SoL-Pi 对齐 #11 P1-2：todo_write 是 task boundary 的权威标记。
        // 当 step 状态从 pending/in_progress → completed 时，设置 pending_boundary。
        {
            // 注意：statuses 在上方 `if steps_changed` 分支已被 move 到 self.state.task_step_statuses，
            // 这里必须用 self.state.task_step_statuses 来访问（否则 borrow checker 报错 E0382）。
            let cur_statuses = &self.state.task_step_statuses;
            let completed_now = cur_statuses.iter().filter(|s| *s == "completed").count();
            let prev_snapshot = self.state.last_todos_json.as_ref().cloned();

            let prev_completed = prev_snapshot
                .as_ref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .map(|v| v.iter().filter(|s| *s == "completed").count())
                .unwrap_or(0);

            if completed_now > prev_completed {
                let delta = completed_now - prev_completed;
                debug!(
                    "Plan-Boundary Compaction: {prev_completed}→{completed_now} ({delta} step 刚完成)，设置 pending_boundary"
                );
                self.state
                    .completed_boundary_request_counts
                    .push(self.state.current_boundary_turns);
                self.state.current_boundary_turns = 0;
                self.state.pending_boundary = Some(delta);
            } else {
                self.state.current_boundary_turns += 1;
            }

            // 存本轮 statuses snapshot 用于下一轮对比
            self.state.last_todos_json = serde_json::to_string(cur_statuses).ok();
        }
    }

    /// 解析任务步骤声明标记，兼容模型常见的三种输出风格（按出现顺序提取）：
    /// 1. `[task-step]步骤[/task-step]` —— 经典成对方括号格式
    /// 2. `<task-step>步骤</task-step>` —— 成对尖括号（XML）格式
    /// 3. `<task-step>步骤 <task-step>步骤2 …` —— 无闭标签、以开标签作分隔（模型常把
    ///    `<task-step>` 当 markdown 列表项前缀连用，此风格此前完全不识别，导致任务进度条不出现）
    pub(super) fn parse_task_step_markers(content: &str) -> Vec<String> {
        const OPEN: [&str; 2] = ["[task-step]", "<task-step>"];
        const CLOSE: [&str; 2] = ["[/task-step]", "</task-step>"];
        let mut steps: Vec<String> = Vec::new();
        let mut rest = content;
        while !rest.is_empty() {
            // 定位最早出现的开标签
            let mut open_pos: usize = usize::MAX;
            let mut open_len = 0usize;
            let mut is_angle_open = false;
            for o in OPEN.iter() {
                if let Some(p) = rest.find(o) {
                    if p < open_pos {
                        open_pos = p;
                        open_len = o.len();
                        is_angle_open = o.starts_with('<');
                    }
                }
            }
            if open_pos == usize::MAX {
                break;
            }
            let after = &rest[open_pos + open_len..];

            // 最近的闭标签位置与长度
            let mut close_pos: usize = usize::MAX;
            let mut close_len = 0usize;
            for c in CLOSE.iter() {
                if let Some(p) = after.find(c) {
                    if p < close_pos {
                        close_pos = p;
                        close_len = c.len();
                    }
                }
            }
            // 下一个开标签位置（无闭标签分隔风格用）
            let mut next_open: usize = usize::MAX;
            for o in OPEN.iter() {
                if let Some(p) = after.find(o) {
                    if p < next_open {
                        next_open = p;
                    }
                }
            }

            let (label_end, consume);
            if close_pos != usize::MAX && (next_open == usize::MAX || close_pos < next_open) {
                // 成对标签：步骤取到闭标签，消费闭标签
                label_end = close_pos;
                consume = close_pos + close_len;
            } else if next_open != usize::MAX {
                // 无闭标签：步骤取到下一个开标签，下一轮循环继续解析
                label_end = next_open;
                consume = next_open;
            } else {
                // 内容到末尾仍无闭标签：仅当尖括号分隔风格（<task-step> 用作列表项前缀）
                // 时才把末尾文本视为最后一个步骤；方括号 `[task-step]` 未闭合多半是流式截断，
                // 忽略之避免产生半截垃圾步骤。
                if is_angle_open {
                    let label = after[..after.len()].trim();
                    if !label.is_empty() {
                        steps.push(label.to_string());
                    }
                }
                break;
            }

            let label = after[..label_end].trim();
            if !label.is_empty() {
                steps.push(label.to_string());
            }
            rest = &after[consume..];
        }
        steps
    }

    /// 从「计划/步骤」段落中回退解析编号列表或表格行（如「📌 实施计划（8 步）」）。
    /// 仅在出现计划类标题后收集编号行，遇到非编号正文行即停止。
    /// 限制最多 15 步，防止总结中的长列表被误解析为步骤。
    pub(super) fn parse_plan_section_steps(content: &str) -> Vec<String> {
        const MAX_STEPS: usize = 15; // 最多 15 步，防止总结列表被误解析
        const MIN_STEP_LEN: usize = 3; // 步骤描述最少 3 个字符

        let mut steps: Vec<String> = Vec::new();
        let mut in_plan_section = false;
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            if !in_plan_section {
                if Self::is_plan_section_header(line) {
                    in_plan_section = true;
                }
                continue;
            }
            // 达到最大步骤数时停止
            if steps.len() >= MAX_STEPS {
                break;
            }
            // 表格分隔行（|---|---|）跳过
            if line.starts_with('|') && line.contains("---") {
                continue;
            }
            if let Some(step) = Self::parse_numbered_step_line(line) {
                // 过滤无意义的步骤（如 "步骤1"、"Step 1"、纯数字等）
                let trimmed = step.trim().to_string();
                if trimmed.chars().count() >= MIN_STEP_LEN
                    && !Self::is_generic_step_name(&trimmed)
                    && !steps.contains(&trimmed)
                {
                    steps.push(trimmed);
                }
            } else if !line.starts_with('|') && !line.starts_with('-') && !line.starts_with('*') {
                // 已收集到步骤后遇到普通正文行，结束段落
                if !steps.is_empty() {
                    break;
                }
            }
        }
        steps
    }

    /// 判断步骤名是否为无意义的通用名称（如 "步骤1"、"Step 1"、"1" 等）
    pub(super) fn is_generic_step_name(name: &str) -> bool {
        let lower_owned = name.to_lowercase();
        let lower = lower_owned.trim();
        // 纯数字或序号
        if lower
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '、')
        {
            return true;
        }
        // "步骤1"、"步骤一"、"Step 1"、"步骤 1" 等
        if (lower.contains("步骤") || lower.contains("step")) && lower.chars().count() <= 8 {
            return true;
        }
        // "步骤" 后面跟数字或汉字数字
        // 注意：必须按字节长度跳过整个「步骤」，`pos + 2` 会落在汉字中间导致 panic
        if let Some(pos) = lower.find("步骤") {
            let after = &lower[pos + "步骤".len()..];
            // `all()` 对空串恒为真：名字以「步骤」结尾时旧实现会被误判为通用名，
            // 把「执行数据库迁移全部步骤」这类有效步骤静默丢弃。
            if !after.is_empty()
                && after
                    .chars()
                    .all(|c| c.is_ascii_digit() || "一二三四五六七八九十".contains(c))
                && after.chars().count() <= 3
            {
                return true;
            }
        }
        false
    }

    /// 判断一行是否为「计划/步骤」段落标题
    /// 更严格的匹配：只识别明确的规划性标题，避免误匹配总结段落
    pub(super) fn is_plan_section_header(line: &str) -> bool {
        let lower = line.to_lowercase();
        if line.chars().count() > 40 {
            return false;
        }
        // 去除标题符号（#、📌 等）后判断
        let trimmed = line
            .trim()
            .trim_start_matches(['#', ' ', '📌', '📋', '📝', '·']);
        // 编号列表项 / 项目符号 / 表格行不是标题（如「1. 这不是计划」）
        let first_char = trimmed.chars().next();
        if first_char.is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '*' || c == '|') {
            return false;
        }
        // 否定语境（「这不是计划」「计划外」等）不是标题
        if lower.contains("不是计划")
            || lower.contains("非计划")
            || lower.contains("计划外")
            || lower.contains("按计划")
            || lower.contains("按照计划")
            || lower.contains("计划中")
            || lower.contains("无需计划")
        {
            return false;
        }
        // 总结性关键词排除（不应被识别为计划标题）
        if lower.contains("完成")
            || lower.contains("总结")
            || lower.contains("已完成")
            || lower.contains("测试与验证")
            || lower.contains("修改")
            || lower.contains("新增")
            || lower.contains("文件")
        {
            // 包含这些词时不再继续检查，除非明确包含规划性关键词
            let has_plan_kw = ["实施计划", "执行计划", "任务规划", "规划"]
                .iter()
                .any(|kw| lower.contains(kw));
            if !has_plan_kw {
                return false;
            }
        }
        // 严格关键词出现在标题开头（前 20 字符内）
        let head: String = trimmed.chars().take(20).collect();
        let head_lower = head.to_lowercase();
        let strict_plan_keywords = [
            "实施计划",
            "执行计划",
            "任务规划",
            "任务分解",
            "实施步骤",
            "执行步骤",
            "计划步骤",
            "规划步骤",
            "task plan",
            "implementation plan",
            "execution plan",
            "plan:",
            "plan :",
        ];
        let has_head_keyword = strict_plan_keywords
            .iter()
            .any(|kw| head_lower.contains(kw));
        if has_head_keyword {
            return true;
        }
        // 宽松匹配：包含"计划"且以标题符号结尾，但排除"步骤"单独出现的情况
        let has_plan = lower.contains("计划");
        let has_steps = lower.contains("步骤");
        // "步骤" 单独出现但无 "计划" 时，不作为计划标题（可能是总结中的描述）
        if has_steps && !has_plan {
            return false;
        }
        let ends_with_title = trimmed.ends_with('：')
            || trimmed.ends_with(':')
            || trimmed.ends_with('）')
            || trimmed.ends_with(')')
            || trimmed.ends_with('步')
            || trimmed.ends_with('项');
        has_plan && ends_with_title
    }

    /// 解析编号步骤行：支持 `1. xxx` / `1、xxx` / `1) xxx` / `1\t内容\t说明` / `| 1 | 内容 | 说明`
    pub(super) fn parse_numbered_step_line(line: &str) -> Option<String> {
        let trimmed = line.trim().trim_start_matches('|').trim();
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == 0 {
            return None;
        }
        let rest = &trimmed[i..];
        let sep = rest.chars().next()?;
        if !matches!(sep, '.' | '、' | ')' | '）' | '．' | ' ' | '\t' | '|') {
            return None;
        }
        let after = rest[sep.len_utf8()..].trim().trim_start_matches('|').trim();
        if after.is_empty() {
            return None;
        }
        // 表格行取第一个分隔符前的内容列（如 "1\t内容\t说明" 取 "内容"）
        let cell = after.split(['\t', '|']).next().unwrap_or(after).trim();
        if cell.is_empty() || cell.contains("---") || cell.chars().count() > 80 {
            return None;
        }
        Some(cell.to_string())
    }

    /// 计划模式下模型调用 `exit_plan_mode`：呈交计划并征询用户批准。
    ///
    /// - 有交互通道（GUI / REPL 的 `user_input_rx`）：发 `ToolCallStarted`（复用
    ///   ask_user 卡片渲染选项「批准执行 / 继续规划」）并进入 WaitingApproval，
    ///   回答由 `settle_exit_plan_answer` 结算。
    /// - 无交互通道（headless / 子代理）：不自动放行（fail-closed），保持计划模式，
    ///   把计划正文原样回报给模型，让它直接输出计划文本等待用户确认。
    pub(super) async fn handle_exit_plan_mode(
        &mut self,
        exit_tc: &ToolCall,
        batch: &[ToolCall],
    ) -> CoreResult<()> {
        let plan_text = serde_json::from_str::<serde_json::Value>(&exit_tc.function.arguments)
            .ok()
            .and_then(|v| {
                v.get("plan")
                    .and_then(|p| p.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_default();
        if plan_text.trim().is_empty() {
            for tc in batch {
                let text = if tc.id == exit_tc.id {
                    "[Plan Mode] exit_plan_mode 需要非空的 plan 参数（计划正文）。"
                } else {
                    "[Plan Mode] 本批工具调用未执行：请先补全 exit_plan_mode 的 plan 参数。"
                };
                self.messages.push(ChatMessage::tool_result(&tc.id, text));
            }
            self.state.iteration += 1;
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }
        if self.user_input_rx.is_none() {
            for tc in batch {
                let text = if tc.id == exit_tc.id {
                    format!(
                        "[Plan Mode] 当前环境没有交互确认通道，计划模式保持开启。计划正文：\n{}",
                        plan_text
                    )
                } else {
                    "[Plan Mode] 本批工具调用未执行（计划模式，无交互确认通道）。".to_string()
                };
                self.messages.push(ChatMessage::tool_result(&tc.id, text));
            }
            self.state.iteration += 1;
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }

        // 占位 tool_result（避免孤儿 tool_calls 导致 API 400），回答后替换。
        for tc in batch {
            let text = if tc.id == exit_tc.id {
                "[Plan Mode] 等待用户确认计划…"
            } else {
                "[Plan Mode] 本批工具调用未执行：等待用户确认计划后继续。"
            };
            self.messages.push(ChatMessage::tool_result(&tc.id, text));
        }
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolCallStarted {
                call_id: exit_tc.id.clone(),
                // 复用 ask_user 卡片：前端从 arguments 解析 question / options
                tool_name: "ask_user".to_string(),
                arguments: serde_json::json!({
                    "question": format!("计划已就绪，是否批准执行？\n\n{}", plan_text),
                    "options": ["批准执行", "继续规划"]
                })
                .to_string(),
            })
            .await;
        self.pending_timed_question = None;
        self.pending_user_input_timeout = None;
        self.pending_user_input = Some(exit_tc.id.clone());
        self.pending_exit_plan = Some((exit_tc.id.clone(), plan_text));
        self.transition_to(AgentState::WaitingApproval, None);
        Ok(())
    }

    /// `exit_plan_mode` 的用户回答分类：true = 批准执行，false = 继续规划。
    ///
    /// 只认明确的批准措辞（选项文本「批准执行」或 approve / yes）；自由输入
    /// 一律按「继续规划」处理——fail-closed，含糊输入不会被当成执行授权。
    pub(super) fn plan_approval_from_answer(answer: &str) -> bool {
        let a = answer.trim().to_ascii_lowercase();
        matches!(
            a.as_str(),
            "批准" | "批准执行" | "approve" | "approved" | "yes" | "y" | "ok"
        )
    }

    /// 结算 `exit_plan_mode` 的问答结果：返回 true 表示本次答复属于计划确认
    /// 且已处理（调用方跳过 ask_user 的通用处理）。
    ///
    /// 批准：退出计划模式、发 `PlanApproved`、清空旧 `planned_steps`（模型将按
    /// 计划正文在正常循环里自行执行，避免 `/approve` 再执行一遍）。
    /// 其余回答：保持计划模式，把用户反馈写回 tool_result 让模型修订计划。
    pub(super) fn settle_exit_plan_answer(&mut self, call_id: &str, answer: &str) -> bool {
        let Some((plan_call_id, _plan_text)) = self.pending_exit_plan.take() else {
            return false;
        };
        if plan_call_id != call_id {
            self.pending_exit_plan = Some((plan_call_id, _plan_text));
            return false;
        }
        let approved = Self::plan_approval_from_answer(answer);
        let text = if approved {
            self.config.plan_mode = false;
            let steps = self.planned_steps.len();
            self.planned_steps.clear();
            let _ = self
                .event_tx
                .try_send(AgentStreamEvent::PlanApproved { steps });
            "[Plan Mode] 计划已获批准，已退出计划模式。现在开始按计划执行（计划正文见上一条工具调用参数）。"
                .to_string()
        } else {
            format!(
                "[Plan Mode] 用户选择继续规划。用户反馈：{}\n请据此修订计划，准备好后再次调用 exit_plan_mode。",
                answer
            )
        };
        for msg in &mut self.messages {
            if msg.role == "tool" && msg.tool_call_id.as_deref() == Some(call_id) {
                msg.content = sinocode_models::types::MessageContent::text(text.clone());
                break;
            }
        }
        let _ = self.event_tx.try_send(AgentStreamEvent::ToolCallFinished {
            call_id: call_id.to_string(),
            tool_name: "exit_plan_mode".to_string(),
            success: true,
            duration_ms: 0,
            error_message: None,
            recoverable: false,
        });
        true
    }

    /// 批准当前计划，切换到执行模式并逐步执行计划步骤
    pub async fn approve_plan(&mut self) -> CoreResult<()> {
        if self.planned_steps.is_empty() {
            return Err(CoreError::Internal("没有待审批的计划".to_string()));
        }

        let steps_count = self.planned_steps.len();

        // 退出 plan mode
        self.config.plan_mode = false;

        let _ = self
            .event_tx
            .send(AgentStreamEvent::PlanApproved { steps: steps_count })
            .await;

        // 逐步执行计划（先取出队列，避免 drain 持有的可变借用与下方
        // post_tool_on_demand_activation(&self) 冲突）
        let planned = std::mem::take(&mut self.planned_steps);
        for step in planned {
            let args: serde_json::Value =
                serde_json::from_str(&step.args).unwrap_or(serde_json::Value::Null);

            // 发送工具调用开始事件
            let call_id = uuid::Uuid::new_v4().to_string();
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallStarted {
                    call_id: call_id.clone(),
                    tool_name: step.tool_name.clone(),
                    arguments: step.args.clone(),
                })
                .await;

            // 计划批准路径同样经过按需插件激活后置钩子（计划步骤中的
            // load_skill 也要能懒连接 OpenViking 类 on-demand MCP）
            let exec_output = self.executor.execute(&step.tool_name, &args).await;
            let result = self.post_tool_on_demand_activation(exec_output).await;

            match result {
                Ok(exec_result) => {
                    let error_msg = if exec_result.success {
                        None
                    } else {
                        exec_result.error.clone()
                    };
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: call_id.clone(),
                            tool_name: step.tool_name.clone(),
                            success: exec_result.success,
                            duration_ms: exec_result.duration_ms,
                            error_message: error_msg,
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

                    let result_content = if exec_result.success {
                        exec_result.content.unwrap_or_default()
                    } else {
                        format!(
                            "工具执行失败: {}",
                            exec_result.error.unwrap_or_else(|| "未知错误".to_string())
                        )
                    };
                    self.messages
                        .push(ChatMessage::tool_result(&call_id, &result_content));
                }
                Err(e) => {
                    let error_str = format!("{}", e);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: call_id.clone(),
                            tool_name: step.tool_name.clone(),
                            success: false,
                            duration_ms: 0,
                            error_message: Some(error_str.clone()),
                            recoverable: ToolErrorClass::from_error_message(&error_str)
                                .is_recoverable(),
                        })
                        .await;

                    let error_feedback = format!("工具 '{}' 执行失败: {}", step.tool_name, e);
                    self.messages
                        .push(ChatMessage::tool_result(&call_id, error_feedback));
                }
            }
        }

        // 重新启用 plan mode（审批执行完毕后恢复）
        self.config.plan_mode = true;

        Ok(())
    }

    /// 拒绝当前计划，清空计划步骤
    pub async fn reject_plan(&mut self) -> CoreResult<()> {
        self.planned_steps.clear();
        self.plan_file_path = None;
        // Bug L3 修复：关键事件发送失败时记录警告，便于排查 UI/TUI 无响应问题
        if let Err(e) = self.event_tx.send(AgentStreamEvent::PlanRejected).await {
            tracing::warn!("发送 PlanRejected 事件失败（接收端可能已关闭）: {}", e);
        }
        Ok(())
    }

    /// 在 Plan Mode 下生成计划文件
    pub(super) async fn generate_plan(&mut self, analysis: &str) -> CoreResult<()> {
        let plan_dir = self.project_root.join(".sinocode").join("plans");
        tokio::fs::create_dir_all(&plan_dir).await?;

        let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
        let plan_file = plan_dir.join(format!("plan_{}.md", timestamp));

        // 构建计划步骤描述
        let steps_text = self
            .planned_steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                format!(
                    "{}. **{}** (风险: {})\n   参数: `{}`",
                    i + 1,
                    step.tool_name,
                    step.risk_level,
                    truncate_str(&step.args, 200)
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");

        let plan_content = format!(
            "# 执行计划\n\n\
             生成时间: {}\n\n\
             ## 分析\n\n{}\n\n\
             ## 计划步骤\n\n{}\n\n\
             ## 状态\n\n⏳ 等待审批\n\n\
             ---\n\n\
             *此计划由 SinoCode Plan Mode 自动生成，审批后将自动执行*",
            chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
            analysis,
            if steps_text.is_empty() {
                "（无工具调用步骤）".to_string()
            } else {
                steps_text
            }
        );

        tokio::fs::write(&plan_file, &plan_content).await?;

        let plan_path = plan_file.to_string_lossy().to_string();
        // 记录项目相对路径：压缩后提示里只引用路径，避免绝对路径白占 token
        self.plan_file_path = Some(
            plan_file
                .strip_prefix(&self.project_root)
                .unwrap_or(&plan_file)
                .to_string_lossy()
                .replace('\\', "/"),
        );
        info!("计划文件已生成: {}", plan_path);

        if let Err(e) = self
            .event_tx
            .send(AgentStreamEvent::PlanGenerated {
                plan_path: plan_path.clone(),
                content: plan_content,
            })
            .await
        {
            warn!("发送 PlanGenerated 事件失败: {}", e);
        }

        Ok(())
    }

    /// 获取审批请求发送端
    ///
    /// 外部通过此发送端提交审批决定。
    /// 调用此方法会取出内部的发送端，后续调用将返回 None。
    pub fn approval_sender(&mut self) -> Option<mpsc::Sender<ApprovalDecision>> {
        self.approval_tx.take()
    }

    /// 获取 ask_user 用户输入发送端
    ///
    /// 外部通过此发送端提交用户对 ask_user 的回答。
    /// 调用此方法会取出内部的发送端，后续调用将返回 None。
    pub fn user_input_sender(&mut self) -> Option<mpsc::Sender<String>> {
        self.user_input_tx.take()
    }

    /// 提交审批决定
    ///
    /// 便捷方法，直接通过内部 channel 发送审批决定。
    /// 如果 approval_tx 已被取出，则此方法无效。
    pub async fn submit_approval(&mut self, decision: ApprovalDecision) {
        if let Some(tx) = &self.approval_tx {
            // Bug L3 修复：审批决定丢失会导致 agent 永久阻塞在等待审批状态，必须记录
            if let Err(e) = tx.send(decision).await {
                tracing::warn!("发送审批决定失败（agent 可能已退出）: {}", e);
            }
        } else {
            tracing::warn!("submit_approval 调用时 approval_tx 已被取出（agent 可能已退出）");
        }
    }

    /// 获取工具的权限策略
    ///
    /// 优先使用配置中的 tool_permissions，若未配置则使用工具定义中的 permission_policy，
    /// 若工具未找到则默认需要确认。
    pub(super) fn get_tool_permission_policy(&self, tool_name: &str) -> PermissionPolicy {
        // 优先使用用户配置的权限策略
        if let Some(policy) = self.config.tool_permissions.get(tool_name) {
            return *policy;
        }
        // 否则使用工具定义中的默认策略
        if let Some(tool) = self.executor.registry().get(tool_name) {
            tool.permission_policy
        } else {
            PermissionPolicy::Confirm
        }
    }

    /// 获取检查点管理器可变引用（如果存在）
    ///
    /// 与 `checkpoint_manager` 相同；CheckpointManager 内部已使用 Mutex 保护可变状态。
    pub fn checkpoint_manager_mut(&self) -> Option<Arc<CheckpointManager>> {
        self.checkpoint_manager()
    }

    /// 回滚到指定检查点
    ///
    /// 统一由 AgentLoop 的 CheckpointManager 执行回滚，
    /// 同时同步对话历史，避免 ReplSession 和 AgentLoop 使用独立实例导致索引不共享。
    pub async fn rewind_checkpoint(
        &mut self,
        steps: usize,
    ) -> Result<crate::checkpoint::RewindResult, String> {
        if let Some(callback) = &self.checkpoint_callback {
            let manager = callback.manager();
            // P4：回滚前的历史快照——回滚会整体替换/截断 messages，被丢弃的
            // 尾部必须在替换前留下，之后按公共前缀切出来存为可切换分支。
            let before_messages = self.messages.clone();
            // 查找目标检查点（同步操作，不持锁跨 await）
            let checkpoints = manager.list_checkpoints();
            if checkpoints.is_empty() {
                return Err("暂无检查点可回滚".to_string());
            }

            // steps 为 1 表示回滚到上一个检查点
            let target_idx = if steps == 0 || steps > checkpoints.len() {
                checkpoints.len().saturating_sub(1)
            } else {
                checkpoints.len().saturating_sub(steps)
            };

            let checkpoint_id = &checkpoints[target_idx].id;

            let result = manager
                .rewind(checkpoint_id)
                .await
                .map_err(|e| format!("回滚失败: {}", e))?;

            // Bug High 修复：此前仅用 `restored_message_count` 截断 messages，
            // 无法恢复检查点后被修改/编辑的消息内容。改为优先使用
            // `conversation_snapshot` 完整替换 messages，回退到截断策略。
            let checkpoint_full = manager
                .get_checkpoint(checkpoint_id)
                .await
                .map_err(|e| format!("加载检查点详情失败: {}", e))?;

            if !checkpoint_full.conversation_snapshot.is_empty() {
                // 优先用快照完整替换 messages
                let mut restored_messages =
                    Vec::with_capacity(checkpoint_full.conversation_snapshot.len());
                for value in &checkpoint_full.conversation_snapshot {
                    match serde_json::from_value::<ChatMessage>(value.clone()) {
                        Ok(msg) => restored_messages.push(msg),
                        Err(e) => {
                            warn!("反序列化检查点对话消息失败，跳过此条: {}", e);
                        }
                    }
                }
                if !restored_messages.is_empty() {
                    info!(
                        "从检查点快照恢复 {} 条对话消息（原 {} 条）",
                        restored_messages.len(),
                        self.messages.len()
                    );
                    self.messages = restored_messages;
                } else if result.restored_message_count > 0
                    && result.restored_message_count < self.messages.len()
                {
                    // 快照反序列化全部失败时回退到截断策略
                    self.messages.truncate(result.restored_message_count);
                }
            } else if result.restored_message_count > 0
                && result.restored_message_count < self.messages.len()
            {
                // 无快照时回退到截断策略
                self.messages.truncate(result.restored_message_count);
            }

            // R13-F12: 回滚后重置瞬态计数器，避免旧计数器干扰回退后的执行
            // - recent_tool_signatures 仍记录旧工具签名，回退后第一次调用相同工具即触发 doom_loop 误报
            // - circuit_breaker 可能仍处于 Open 状态，回退后的工具调用被直接拒绝
            // - failed_approaches / loop_detection_count / consecutive_tool_failures 仍含旧数据
            self.state.recent_tool_signatures.clear();
            self.state.failed_approaches.clear();
            self.state.loop_detection_count = 0;
            self.state.consecutive_tool_failures = 0;
            self.state.consecutive_compactions = 0;
            self.state.circuit_breaker.reset();
            // v1.0.414：rewind 整体恢复或截断了历史，usage 锚点一并失效
            self.invalidate_token_anchor();
            info!("回滚后已重置瞬态计数器（doom_loop/circuit_breaker/failed_approaches 等）");

            // P4：被丢弃的对话尾部进入条目树（`/checkout` 可切回），
            // 避免 rewind 一步走错就永久丢历史。
            self.preserve_rewound_tail(&before_messages);

            Ok(result)
        } else {
            Err("检查点管理器未初始化".to_string())
        }
    }
}
