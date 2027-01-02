// =============================================================================
// SinoCode CLI - REPL 状态、检查点与批量任务
// =============================================================================

use super::*;

impl ReplSession {
    /// 显示当前状态
    pub(crate) fn show_status(&self) {
        let provider_count = self.router.provider_count();
        let checkpoint_count = self
            .agent_loop
            .as_ref()
            .map(|al| al.checkpoint_count())
            .unwrap_or(0);
        let task_count = self
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_tasks()
            .len();
        let agent_loop_status = if self.agent_loop.is_some() {
            "已激活"
        } else {
            "未激活"
        };
        let agent_loop_state = self
            .agent_loop
            .as_ref()
            .map(|al| format!("{}", al.state()))
            .unwrap_or_else(|| "N/A".to_string());
        // CLAUDE_CODE_HIDE_ACCOUNT_INFO 兼容：隐藏账户/模型/提供商信息
        let hide_account = std::env::var("CLAUDE_CODE_HIDE_ACCOUNT_INFO").is_ok();
        println!("╔════════════════════════════════════════╗");
        println!("║          SinoCode 当前状态               ║");
        println!("╠════════════════════════════════════════╣");
        if hide_account {
            println!("║ 模型: {:<32} ║", "（已隐藏）");
            println!("║ 已注册提供商: {:<25} ║", "（已隐藏）");
        } else {
            println!("║ 模型: {:<32} ║", self.current_model);
            println!("║ 已注册提供商: {:<25} ║", provider_count);
        }
        println!("║ AgentLoop: {:<28} ║", agent_loop_status);
        println!("║ AgentLoop 状态: {:<23} ║", agent_loop_state);
        println!(
            "║ Plan 模式: {:<28} ║",
            if self.plan_mode { "启用" } else { "关闭" }
        );
        println!("║ 待审批计划步骤: {:<22} ║", self.planned_steps.len());
        println!(
            "║ 扩展思考: {:<28} ║",
            if self.extended_thinking.enabled {
                "启用"
            } else {
                "关闭"
            }
        );
        println!(
            "║ 思考级别: {:<28} ║",
            format!("{:?}", self.extended_thinking.effort_level)
        );
        // v1.0.647：思考强度档位（reasoning_effort_override 通道）回显；v1.0.650 增 xhigh
        println!(
            "║ 思考强度: {:<28} ║",
            match self.agent_cfg.reasoning_effort_override {
                None => "auto（跟随 effort 映射）",
                Some(sinocode_models::reasoning_effort::ReasoningEffort::None) => {
                    "off（关闭思考）"
                }
                Some(e) => e.as_str(),
            }
        );
        println!(
            "║ 努力级别: {:<28} ║",
            format!("{}", self.agent_effort_level)
        );
        println!("║ 输出风格: {:<28} ║", format!("{}", self.output_style));
        println!("║ 对话消息数: {:<25} ║", self.messages.len());
        println!("║ 累计输入 Token: {:<22} ║", self.total_prompt_tokens);
        println!("║ 累计输出 Token: {:<22} ║", self.total_completion_tokens);
        let cache_hit = crate::turn_metrics::cache_hit_rate(
            self.total_cache_read_tokens,
            self.total_prompt_tokens,
        )
        .map(|r| format!("{:.1}%", r * 100.0))
        .unwrap_or_else(|| "未上报".to_string());
        println!("║ 缓存命中率: {:<24} ║", cache_hit);
        println!("║ 工具数量: {:<29} ║", self.tools.len());
        println!("║ 检查点数量: {:<26} ║", checkpoint_count);
        println!("║ 定时任务数: {:<26} ║", task_count);
        println!("╚════════════════════════════════════════╝");
    }

    /// 生成会话回顾摘要
    ///
    /// 参考 /recap 功能：返回会话时自动总结之前的内容。
    /// 使用模型生成摘要，如果模型不可用则降级为简单统计。
    pub(crate) async fn execute_recap(&mut self) -> anyhow::Result<()> {
        if self.messages.is_empty() {
            println!("这是一个新会话，没有历史消息。");
            return Ok(());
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
                    m.content.chars().take(500).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        let recap_prompt = format!(
            "请为以下对话生成一个简洁的回顾摘要，包括：\n\
             1. 讨论的主要话题\n\
             2. 已完成的工作\n\
             3. 未完成的任务\n\
             4. 重要的决策和结论\n\n\
             对话内容:\n{}",
            conversation
        );

        println!("📋 正在生成会话回顾...");

        // 使用路由器调用模型生成摘要（引擎归一 B2：纳入 PrepareRequest Gate + failover）
        let model = self.current_model.clone();
        let request = ChatRequest::new(&model, vec![ChatMessage::user(&recap_prompt)]);
        let hook_manager = self
            .plugin_runtime
            .try_read()
            .map(|rt| rt.hook_manager().clone())
            .unwrap_or_else(|_| Arc::new(RwLock::new(sinocode_plugins::hooks::HookManager::new())));

        match sinocode_core::gated_lightweight_chat(
            &self.router,
            Some(&hook_manager),
            self.session_id.as_deref(),
            request,
        )
        .await
        {
            Ok(response) => {
                self.total_prompt_tokens += response.usage.prompt_tokens as u64;
                self.total_completion_tokens += response.usage.completion_tokens as u64;
                self.total_cache_read_tokens += response.usage.cache_read_input_tokens as u64;

                if let Some(choice) = response.choices.into_iter().next() {
                    println!("\n📋 会话回顾:");
                    println!("{}", "─".repeat(60));
                    println!("{}", choice.message.content.as_text());
                    println!("{}", "─".repeat(60));
                } else {
                    println!("模型返回空响应。");
                }
            }
            Err(_) => {
                // 降级：使用简单统计摘要
                let user_count = self
                    .messages
                    .iter()
                    .filter(|m| {
                        m.role == "user" && !sinocode_core::agent::is_agent_injected_user_message(m)
                    })
                    .count();
                let assistant_count = self
                    .messages
                    .iter()
                    .filter(|m| m.role == "assistant")
                    .count();
                let tool_count = self.messages.iter().filter(|m| m.role == "tool").count();

                println!("\n📋 会话回顾 (简单统计):");
                println!("{}", "─".repeat(60));
                println!("  用户消息: {} 条", user_count);
                println!("  助手回复: {} 条", assistant_count);
                println!("  工具调用: {} 次", tool_count);
                println!("  总消息数: {} 条", self.messages.len());

                // 提取用户消息的前几条作为话题摘要
                let topics: Vec<String> = self
                    .messages
                    .iter()
                    .filter(|m| {
                        m.role == "user" && !sinocode_core::agent::is_agent_injected_user_message(m)
                    })
                    .take(3)
                    .map(|m| m.content.as_text().chars().take(80).collect::<String>())
                    .collect();
                if !topics.is_empty() {
                    println!("\n  早期话题:");
                    for (i, topic) in topics.iter().enumerate() {
                        println!("    {}. {}...", i + 1, topic);
                    }
                }
                println!("{}", "─".repeat(60));
            }
        }

        Ok(())
    }

    /// 列出检查点
    pub(crate) fn list_checkpoints(&self) {
        if let Some(ref al) = self.agent_loop {
            let checkpoints = al.list_checkpoints_snapshot();
            if al.checkpoint_callback().is_none() {
                println!("检查点功能未启用（AgentLoop 未初始化检查点管理器）");
                return;
            }
            if checkpoints.is_empty() {
                println!("暂无检查点");
                return;
            }
            // 与 /rewind N 的步数语义对齐：#1 = 最新（N 步前）。core 的索引是
            // 最旧在前，直接正序列出会让「列表第 1 项」和「/rewind 1」指向相反两端。
            println!("检查点列表 (共 {} 个，最新在前):", checkpoints.len());
            println!(
                "{:<4} {:<36} {:<20} {:<15} 描述",
                "#", "ID", "时间", "触发原因"
            );
            println!("{}", "─".repeat(100));
            for (i, cp) in checkpoints.iter().rev().enumerate() {
                let trigger_str = match &cp.trigger {
                    sinocode_core::checkpoint::CheckpointTrigger::FileCreated => "文件创建",
                    sinocode_core::checkpoint::CheckpointTrigger::FileModified => "文件修改",
                    sinocode_core::checkpoint::CheckpointTrigger::FileDeleted => "文件删除",
                    sinocode_core::checkpoint::CheckpointTrigger::CommandExecuted => "命令执行",
                    sinocode_core::checkpoint::CheckpointTrigger::Manual => "手动创建",
                    sinocode_core::checkpoint::CheckpointTrigger::SubagentStart => "子代理开始",
                    sinocode_core::checkpoint::CheckpointTrigger::PreCompaction => "压缩前",
                    sinocode_core::checkpoint::CheckpointTrigger::AutoBeforeWrite => "写操作前",
                };
                let time_str = cp.created_at.format("%m-%d %H:%M:%S").to_string();
                println!(
                    "{:<4} {:<36} {:<20} {:<15} {}",
                    i + 1,
                    cp.id,
                    time_str,
                    trigger_str,
                    cp.description
                );
            }
        } else {
            println!("简化循环模式下不支持检查点操作");
        }
    }

    /// 回滚到指定检查点
    pub(crate) async fn rewind_checkpoint(&mut self, target: &str) -> anyhow::Result<()> {
        if let Some(ref mut al) = self.agent_loop {
            // 解析回滚步数
            let steps = if target.is_empty() || target == "last" {
                1
            } else if let Ok(idx) = target.parse::<usize>() {
                idx
            } else {
                // 按 ID 查找：计算步数
                let checkpoints = al.list_checkpoints_snapshot();
                if let Some(pos) = checkpoints.iter().position(|cp| cp.id == target) {
                    checkpoints.len() - pos
                } else {
                    println!("未找到检查点: {}", target);
                    return Ok(());
                }
            };

            let branches_before = al.list_branches().len();
            match al.rewind_checkpoint(steps).await {
                Ok(result) => {
                    println!("✅ 回滚成功!");
                    if !result.restored_files.is_empty() {
                        println!("  恢复的文件:");
                        for f in &result.restored_files {
                            println!("    - {}", f);
                        }
                    }
                    if !result.deleted_files.is_empty() {
                        println!("  删除的文件:");
                        for f in &result.deleted_files {
                            println!("    - {}", f);
                        }
                    }
                    println!("  对话历史恢复到 {} 条消息", result.restored_message_count);
                    // P4：被回滚的对话尾部已存入条目树（不再永久丢弃）
                    if al.list_branches().len() > branches_before {
                        if let Some(b) = al.list_branches().last() {
                            let short = &b.id[..b.id.len().min(8)];
                            println!(
                                "  被回滚的 {} 条消息已存入分支 {}（/checkout {} 可切回）",
                                b.messages.len(),
                                short,
                                short
                            );
                        }
                    }

                    // 同步 AgentLoop 的对话历史到 ReplSession
                    self.messages = al.messages().to_vec();
                }
                Err(e) => {
                    println!("❌ 回滚失败: {}", e);
                }
            }
        } else {
            println!("简化循环模式下不支持回滚操作");
        }
        Ok(())
    }

    // =========================================================================
    // P4：运行时条目树（/branch /tree /checkout /context-edit）
    // =========================================================================

    /// `/tree`：查看非活动分支与 context_edit 列表
    pub(crate) fn list_entry_tree(&self) {
        if let Some(ref al) = self.agent_loop {
            let tree = al.entry_tree();
            if tree.is_empty() {
                println!("当前会话没有分支或上下文编辑（纯线性会话）");
                return;
            }
            if tree.branches.is_empty() {
                println!("分支：无");
            } else {
                println!("分支（/checkout <ID> 切换）：");
                for b in &tree.branches {
                    let anchor = if b.root_parent.is_empty() {
                        "会话开头".to_string()
                    } else {
                        format!("分支点 {}", b.root_parent)
                    };
                    let summary = b
                        .summary
                        .as_deref()
                        .map(|s| {
                            let preview: String = s.chars().take(60).collect();
                            format!(
                                "  摘要: {}{}",
                                preview,
                                if s.chars().count() > 60 { "…" } else { "" }
                            )
                        })
                        .unwrap_or_default();
                    // 压缩可能摘要掉分支点：失效必须可见，不能等 /checkout 才报错
                    let reachable = if al.is_branch_reachable(b) {
                        ""
                    } else {
                        "  ⚠ 分支点已不在当前路径（压缩后失效）"
                    };
                    println!(
                        "  {}  {}条消息  {}{}{}",
                        b.id,
                        b.messages.len(),
                        anchor,
                        summary,
                        reachable
                    );
                }
            }
            if tree.edits.is_empty() {
                println!("上下文编辑：无");
            } else {
                println!("上下文编辑（/context-edit --undo <编辑ID> 撤销）：");
                for e in &tree.edits {
                    let mode = if e.replacement.is_some() {
                        "替换"
                    } else {
                        "移除"
                    };
                    let anchored = if e.created_at_leaf.is_empty() {
                        "任意路径".to_string()
                    } else {
                        format!("锚点 {}", e.created_at_leaf)
                    };
                    println!("  {}  目标 {}（{}）  {}", e.id, e.target_id, mode, anchored);
                }
            }
            println!(
                "消息 ID 对照（最新 5 条）：{}",
                al.messages()
                    .iter()
                    .rev()
                    .take(5)
                    .rev()
                    .filter_map(|m| m.id.as_deref().map(|id| format!("{}({})", id, m.role)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        } else {
            println!("简化循环模式下不支持条目树操作");
        }
    }

    /// `/branch <n>`：在第 n 条可见消息（1-based，user/assistant）处开分支
    pub(crate) fn branch_at_entry(&mut self, index_str: &str) -> anyhow::Result<()> {
        let Some(ref mut al) = self.agent_loop else {
            println!("简化循环模式下不支持分支操作");
            return Ok(());
        };
        let index = if index_str == "last" {
            sinocode_core::rewind_target_count(al.messages())
        } else {
            match index_str.parse::<usize>() {
                Ok(n) => n,
                Err(_) => {
                    println!("用法：/branch <可见消息编号|last>（/rewind 同一套编号，无参数时用 /tree 查看）");
                    return Ok(());
                }
            }
        };
        match al.branch_at(index, None) {
            Ok(outcome) => {
                println!(
                    "✅ 分支 {} 已创建：{} 条消息移入分支（分支点 #{}）",
                    outcome.branch_id, outcome.moved_count, outcome.actual_target
                );
                println!(
                    "   用 /checkout {} 可切回；/tree 查看全部分支",
                    outcome.branch_id
                );
                self.messages = al.messages().to_vec();
            }
            Err(e) => println!("❌ 开分支失败: {}", e),
        }
        Ok(())
    }

    /// `/checkout <分支ID>`：切换到指定分支（支持前缀匹配）
    pub(crate) fn checkout_branch(&mut self, branch_id: &str) -> anyhow::Result<()> {
        let Some(ref mut al) = self.agent_loop else {
            println!("简化循环模式下不支持分支操作");
            return Ok(());
        };
        if branch_id.is_empty() {
            self.list_entry_tree();
            return Ok(());
        }
        match al.switch_branch(branch_id) {
            Ok(outcome) => {
                println!(
                    "✅ 已切换到分支 {}：恢复 {} 条消息",
                    outcome.activated_branch_id, outcome.restored_count
                );
                if outcome.abandoned_count > 0 {
                    println!(
                        "   当前路径 {} 条消息已保存为新分支 {}（可 /checkout 切回）",
                        outcome.abandoned_count,
                        outcome.saved_branch_id.as_deref().unwrap_or("?")
                    );
                }
                if outcome.summary_injected {
                    println!("   已注入被放弃路径的确定性分支摘要");
                }
                self.messages = al.messages().to_vec();
            }
            Err(e) => println!("❌ 切换分支失败: {}", e),
        }
        Ok(())
    }

    /// `/context-edit <目标> [--clear|<新内容>]` / `--undo <编辑ID>`
    ///
    /// 目标：消息稳定 id（或唯一前缀）或 `#N`（1-based 全量消息序号）。
    /// 编辑只影响未来模型请求；原始历史、UI 与导出不变。
    pub(crate) fn context_edit_command(&mut self, args: &str) -> anyhow::Result<()> {
        let args = args.trim();
        if args.is_empty() {
            if let Some(ref al) = self.agent_loop {
                let edits = al.list_context_edits();
                if edits.is_empty() {
                    println!("没有 context_edit。用法：/context-edit <消息ID|#序号> [--clear|<新内容>]，--undo <编辑ID> 撤销");
                } else {
                    for e in edits {
                        println!(
                            "  {}  目标 {}（{}）",
                            e.id,
                            e.target_id,
                            if e.replacement.is_some() {
                                "替换"
                            } else {
                                "移除"
                            }
                        );
                    }
                }
            } else {
                println!("简化循环模式下不支持上下文编辑");
            }
            return Ok(());
        }
        if let Some(rest) = args.strip_prefix("--undo") {
            let edit_id = rest.trim();
            if let Some(ref mut al) = self.agent_loop {
                match al.remove_context_edit(edit_id) {
                    Ok(id) => println!("✅ 已撤销编辑 {}（投影恢复原样）", id),
                    Err(e) => println!("❌ 撤销失败: {}", e),
                }
            } else {
                println!("简化循环模式下不支持上下文编辑");
            }
            return Ok(());
        }

        // 解析目标与内容：<target> [--clear | <text...>]
        let (target, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        let target_id = self.resolve_message_id(target);
        let Some(target_id) = target_id else {
            println!(
                "❌ 目标不存在: {}（消息 ID 可用 /tree 查看，或用 #N 全量序号）",
                target
            );
            return Ok(());
        };
        let rest = rest.trim();
        let Some(ref mut al) = self.agent_loop else {
            println!("简化循环模式下不支持上下文编辑");
            return Ok(());
        };
        let result = if rest == "--clear" || rest.is_empty() {
            al.context_edit(&target_id, None)
        } else {
            al.context_edit(
                &target_id,
                Some(sinocode_models::types::MessageContent::text(rest)),
            )
        };
        match result {
            Ok(edit_id) => {
                println!(
                    "✅ 编辑 {} 已追加：目标 {} 将在未来请求中{}（原始历史不变）",
                    edit_id,
                    target_id,
                    if rest == "--clear" || rest.is_empty() {
                        "被移除"
                    } else {
                        "被替换"
                    }
                );
            }
            Err(e) => println!("❌ 编辑失败: {}", e),
        }
        Ok(())
    }

    /// 解析消息目标：精确 id → 唯一前缀 → `#N`（1-based 全量消息序号）
    fn resolve_message_id(&self, target: &str) -> Option<String> {
        let al = self.agent_loop.as_ref()?;
        let messages = al.messages();
        if let Some(rest) = target.strip_prefix('#') {
            let n: usize = rest.parse().ok()?;
            return messages.get(n.checked_sub(1)?).and_then(|m| m.id.clone());
        }
        // 精确 id 优先
        if messages.iter().any(|m| m.id.as_deref() == Some(target)) {
            return Some(target.to_string());
        }
        // 唯一前缀
        let matches: Vec<String> = messages
            .iter()
            .filter_map(|m| m.id.clone())
            .filter(|id| id.starts_with(target))
            .collect();
        if matches.len() == 1 {
            Some(matches[0].clone())
        } else {
            None
        }
    }

    /// 并行执行批量任务
    ///
    /// 为每个任务创建独立的 git worktree，使用 tokio 并行执行。
    /// 每个任务拥有独立的 ToolExecutor（工作目录指向 worktree）和 AgentLoop。
    ///
    /// R17-BUG-007: 引入 Semaphore 限制并发度，防止大量任务同时启动
    /// 导致 CPU 过载、文件句柄耗尽、provider 限流。默认上限 4。
    pub(crate) async fn execute_batch_tasks(&self, tasks: Vec<&str>) -> Vec<BatchTaskResult> {
        use std::sync::Arc;
        use tokio::sync::Semaphore;

        // R17-BUG-007: 并发度上限，可考虑未来从配置读取
        const MAX_CONCURRENT_BATCH_TASKS: usize = 4;

        // worktree 依赖 git：非 git 仓库时任务会在真空目录里执行、结果无处可寻，
        // 必须在启动前显式失败，而不是静默跑完返回「成功」
        let git_ok = tokio::process::Command::new("git")
            .arg("rev-parse")
            .arg("--is-inside-work-tree")
            .current_dir(&self.project_dir)
            .output()
            .await
            .map(|out| out.status.success())
            .unwrap_or(false);
        if !git_ok {
            return vec![BatchTaskResult {
                task: "(batch)".to_string(),
                success: false,
                output: String::new(),
                error:
                    "/batch 依赖 git worktree 隔离执行，但当前项目不是 git 仓库（或 git 不可用）。\
                        请先 git init/clone 后再使用 /batch。"
                        .to_string(),
            }];
        }

        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_BATCH_TASKS));

        let mut handles = Vec::new();
        // 引擎归一 B2：batch 子任务同样走 build_engine（router + hook_manager）。
        // 各参数在 spawn 前 owned clone，避免 &self 借用逃逸进 tokio::spawn。
        let batch_router = sinocode_core::fork_router(&self.router, None);
        let batch_hook_manager = self
            .plugin_runtime
            .try_read()
            .map(|rt| rt.hook_manager().clone())
            .unwrap_or_else(|_| Arc::new(RwLock::new(sinocode_plugins::hooks::HookManager::new())));
        let provider = self
            .router
            .default_provider_name()
            .and_then(|name| self.router.get_provider(name))
            .cloned();
        let executor = self.executor.clone();
        let max_iterations = self.max_tool_iterations;
        let plan_mode = self.plan_mode;
        let context_window = self.context_window;
        // R-FIX-2026-10-12（CLI 补齐）：batch 子任务共用 config.agent 全量配置
        // （owned clone，避免 &self 借用逃逸进 tokio::spawn）
        let agent_cfg = self.agent_cfg.clone();
        // 沙箱守卫同样 owned clone 后进 spawn（避免借用逃逸）
        let sandbox_guard = self.sandbox_guard.clone();

        for (i, task) in tasks.iter().enumerate() {
            let task = task.to_string();
            let project_dir = self.project_dir.clone();
            let provider = provider.clone();
            let executor = executor.clone();
            let agent_cfg = agent_cfg.clone();
            let sandbox_guard = sandbox_guard.clone();
            let permit_sem = semaphore.clone();
            let batch_router = batch_router.clone();
            let batch_hook_manager = batch_hook_manager.clone();

            let handle = tokio::spawn(async move {
                // R17-BUG-007: 获取信号量许可，限制并发度
                let _permit = match permit_sem.acquire().await {
                    Ok(p) => p,
                    Err(e) => {
                        return BatchTaskResult {
                            task: task.clone(),
                            success: false,
                            output: String::new(),
                            error: format!("获取并发许可失败: {}", e),
                        };
                    }
                };

                // 为每个任务创建真正的 git worktree（HEAD 游离检出）。
                // 此前只是 create_dir_all 一个空目录——任务引用项目文件必报
                // 「不存在」，写出的结果又在结束时被 remove_dir_all 连根删除。
                // 名字带毫秒时间戳：固定 batch-{i} 在两次 /batch 之间会撞残留目录。
                let run_stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let worktree_name = format!("batch-{run_stamp}-{}", i);
                let worktree_path =
                    project_dir.join(format!(".sinocode/worktrees/{}", worktree_name));

                // git worktree add（游离 HEAD）：任务得到完整的项目副本与独立工作区
                let add_out = tokio::process::Command::new("git")
                    .args(["worktree", "add", "--detach"])
                    .arg(&worktree_path)
                    .arg("HEAD")
                    .current_dir(&project_dir)
                    .output()
                    .await;
                if let Ok(out) = &add_out {
                    if !out.status.success() {
                        return BatchTaskResult {
                            task: task.clone(),
                            success: false,
                            output: String::new(),
                            error: format!(
                                "创建 worktree 失败: {}",
                                String::from_utf8_lossy(&out.stderr).trim()
                            ),
                        };
                    }
                }
                let worktree_created = add_out.map(|o| o.status.success()).unwrap_or(false);
                if !worktree_created {
                    return BatchTaskResult {
                        task: task.clone(),
                        success: false,
                        output: String::new(),
                        error: "创建 worktree 失败：git 命令执行出错".to_string(),
                    };
                }

                // 在独立上下文中执行任务
                // R-FIX-2026-10-12（CLI 补齐）：batch 子任务同样以 config.agent 全量为基底，
                // CLI 运行时值（迭代数/计划模式/上下文窗口）在调用方一次性覆盖进 task_cfg，
                // execute_single_task 只收配置好的 AgentLoopConfig（收敛参数个数）。
                let mut task_cfg = agent_cfg.clone();
                task_cfg.max_iterations = max_iterations;
                task_cfg.plan_mode = plan_mode;
                // v1.0.412：子代理预算 = 设置中上下文窗口的 90%
                task_cfg.context_window_override = Some(context_window);
                let result = Self::execute_single_task(
                    &task,
                    &worktree_path,
                    provider.clone(),
                    &executor,
                    &task_cfg,
                    sandbox_guard.clone(),
                    batch_router.clone(),
                    batch_hook_manager.clone(),
                )
                .await;

                // 结果保留：worktree 里的改动就是本次任务产物，删掉等于销毁结果。
                // 打印保留路径与清理方式，由用户检查后自行处理。
                println!(
                    "[batch] 任务「{}」的工作树已保留: {}（检查后可 git worktree remove 删除）",
                    task,
                    worktree_path.display()
                );

                result
            });
            handles.push(handle);
        }

        let mut results = Vec::new();
        for handle in handles {
            match handle.await {
                Ok(result) => results.push(result),
                Err(e) => results.push(BatchTaskResult {
                    task: "unknown".to_string(),
                    success: false,
                    output: String::new(),
                    error: format!("任务执行失败: {}", e),
                }),
            }
        }
        results
    }

    /// 在独立 worktree 中执行单个任务
    ///
    /// 使用独立的 AgentLoop 在 worktree 目录中执行完整的推理-执行循环。
    /// `task_cfg` 为调用方已覆盖好 CLI 运行时值（迭代数/计划模式/上下文窗口）的
    /// AgentLoopConfig（原 4 个散参数收敛于此，行为等价）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_single_task(
        task: &str,
        worktree_path: &std::path::Path,
        provider: Option<Arc<dyn ModelProvider>>,
        executor: &Arc<ToolExecutor>,
        task_cfg: &AgentLoopConfig,
        sandbox_guard: Option<Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>>,
        batch_router: sinocode_models::router::ModelRouter,
        batch_hook_manager: Arc<RwLock<sinocode_plugins::hooks::HookManager>>,
    ) -> BatchTaskResult {
        // 验证 worktree 路径存在
        if !worktree_path.exists() {
            return BatchTaskResult {
                task: task.to_string(),
                success: false,
                output: String::new(),
                error: format!("worktree 路径不存在: {}", worktree_path.display()),
            };
        }

        // 获取默认模型提供商
        let provider = match provider {
            Some(p) => p,
            None => {
                return BatchTaskResult {
                    task: task.to_string(),
                    success: false,
                    output: String::new(),
                    error: "未配置模型提供商".to_string(),
                };
            }
        };

        // 创建副本并修改工作目录为 worktree
        //
        // Bug Critical 修复：原先使用 `clone()` 浅克隆，由于 ToolExecutor 内部
        // 所有共享字段（undo_stack、redo_stack、background_processes、recent_calls、
        // result_cache）都是 `Arc<Mutex<...>>`，多个并发批量任务会污染彼此的状态：
        // - undo 操作会撤销错误任务的操作
        // - Doom Loop 检测会因其他任务的调用产生误判
        // - background_processes 表会累积所有任务的进程
        // 改用 `clone_isolated()` 隔离所有可变状态，仅共享只读部分（registry、
        // permission_rules）和 MCP 客户端连接。
        let mut task_executor = executor.as_ref().clone_isolated();
        task_executor.context_mut().working_dir = worktree_path.to_string_lossy().to_string();
        let task_executor = Arc::new(task_executor);

        // v1.0.405：批量任务同样注入子代理管理器。clone_isolated 共享注册表，
        // run_subagents_parallel 已由主 ReplSession 注册，此处仅绑定管理器。
        // batch_router 随后会 move 进 EngineSpec，须先 fork 一份给子代理，
        // 否则子代理推理退回固定 provider 非流式（无路由/前缀剥离/failover）。
        let subagent_router = sinocode_core::fork_router(&batch_router, None);
        let subagent_manager = Arc::new(SubagentManager::with_router(
            provider.clone(),
            task_executor.clone(),
            subagent_router,
        ));

        // 创建 AgentLoop
        // R-FIX-2026-10-12（CLI 补齐）：batch 子任务同样以 config.agent 全量为基底。
        // CLI 运行时值已在调用方覆盖进 task_cfg，此处直接使用。
        let config = task_cfg.clone();
        // 引擎归一 B2：batch 子任务也走唯一装配口（router + hook_manager）。
        let spec = sinocode_core::EngineSpec::new(
            config,
            provider,
            task_executor,
            batch_router,
            batch_hook_manager,
        );
        let (mut agent_loop, _mirror) = sinocode_core::build_engine(spec);
        agent_loop.set_subagent_manager(subagent_manager);
        // 批量子任务同样挂沙箱守卫（与主会话/重建同一份语义）
        if let Some(ref g) = sandbox_guard {
            agent_loop.set_sandbox_guard(g.clone());
        }

        // 执行单次任务
        match agent_loop.run_single(task.to_string()).await {
            Ok(result) => BatchTaskResult {
                task: task.to_string(),
                success: result.success,
                output: result.message,
                error: String::new(),
            },
            Err(e) => BatchTaskResult {
                task: task.to_string(),
                success: false,
                output: String::new(),
                error: format!("AgentLoop 执行失败: {}", e),
            },
        }
    }
}
