// =============================================================================
// SinoCode Core - Agent Loop: 记忆与访问器
// =============================================================================

use super::*;

/// 判断一条用户消息是否「整体就是纯寒暄/客套」——
/// 仅用于决定要不要跳过持久记忆检索：纯寒暄与任何记忆的命中都只可能是偶然的子串巧合，
/// 注入无关旧记忆只会污染上下文、白耗 token。
///
/// 判定很保守：先去掉空白与中英文标点、统一小写，再与已知寒暄词**精确**比对，
/// 命中才算寒暄。像"继续""重试""往下""好的"这类短但语义明确的消息**不会**命中，
/// 因此照常检索（这类续做指令最需要历史记忆）。
pub(super) fn is_greeting_only(user_message: &str) -> bool {
    /// 已知纯寒暄/客套词（比较前已去掉空白与标点、转小写）。
    const GREETINGS: &[&str] = &[
        "你好",
        "您好",
        "hi",
        "hello",
        "hey",
        "嗨",
        "哈喽",
        "嗯",
        "在吗",
        "ok",
        "okay",
        "早上好",
        "晚安",
        "谢谢",
        "thanks",
        "thankyou",
        "谢了",
    ];
    let normalized: String = user_message
        .chars()
        .filter(|c| !c.is_whitespace())
        .filter(|c| {
            !matches!(
                c,
                '。' | '，'
                    | '！'
                    | '？'
                    | '、'
                    | '；'
                    | '：'
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '.'
                    | ','
                    | '!'
                    | '?'
                    | ';'
                    | ':'
                    | '~'
                    | '…'
            )
        })
        .flat_map(|c| c.to_lowercase())
        .collect();
    GREETINGS.contains(&normalized.as_str())
}

impl AgentLoop {
    /// 设置长期记忆管理器
    pub fn set_memory(&mut self, memory: MemoryManager) {
        info!(
            "Agent Loop 已设置长期记忆管理器, 路径: {:?}",
            memory.memory_file_path()
        );
        self.memory = Some(memory);
    }

    /// 设置持久化记忆存储（用于自动注入相关记忆到上下文）
    pub fn set_persistent_memory(
        &mut self,
        store: Arc<tokio::sync::RwLock<crate::persistent_memory::PersistentMemoryStore>>,
    ) {
        self.persistent_memory = Some(store);
    }

    /// 设置持久记忆参数（宿主从 config `[memory]` 读取后注入）
    ///
    /// - `auto_capture`：任务正常完成后自动沉淀现成摘要为 Decision 记忆；
    /// - `recall_budget_chars`：检索注入字符预算（夹到 100..=20000）。
    pub fn set_memory_settings(&mut self, auto_capture: bool, recall_budget_chars: usize) {
        self.memory_auto_capture = auto_capture;
        self.memory_recall_budget = recall_budget_chars.clamp(100, 20_000);
    }

    /// 注入会话级插件按需 MCP 连接中枢（GUI/CLI/server 宿主在会话开始时调用）
    pub fn set_on_demand_hub(&mut self, hub: Arc<crate::on_demand_mcp::OnDemandMcpHub>) {
        self.on_demand_hub = Some(hub);
    }

    /// 会话结束/切换：注销并断开本会话懒连接的全部插件 MCP 服务器
    pub async fn deactivate_on_demand_mcp(&self) {
        if let Some(hub) = self.on_demand_hub.as_ref() {
            hub.deactivate_all(self.executor.registry()).await;
        }
    }

    /// 持久记忆自动检索：搜索与用户查询相关的记忆，返回待折叠进当轮 user 消息的文本
    ///
    /// Bug High 修复：此前仅在 `run` 方法中注入，`run_single`（批量任务、子代理使用）
    /// 缺失此逻辑，导致记忆上下文在非交互场景下丢失。抽取为辅助方法保证两条路径一致。
    ///
    /// R-v1.0.384（缓存修复）：不再作为独立 system 消息 push 到历史中。旧做法有两个
    /// 致命问题：
    /// 1. 首轮它位于 user 消息之前，会被 step_build_prompt 的 leading-system drain
    ///    直接删除（模型根本看不到）；
    /// 2. 后续轮次它残留在对话历史中部，发送层会把【所有】system 消息提升进各
    ///    provider 的系统字段——每轮检索结果随用户查询变化且位于 tools/历史之前，
    ///    逐轮击穿 tools 与历史前缀缓存；Anthropic 路径还会因每个 system 块都带
    ///    cache_control 而超过 4 断点上限触发 400。
    ///
    /// 正确做法：检索内容是"本轮用户输入的附加上下文（RAG）"，折叠进当轮 user
    /// 消息文本——一旦形成即字节固定，处于可滚动命中的历史缓存区。
    pub async fn retrieve_persistent_memory(&mut self, user_message: &str) -> Option<String> {
        let store = self.persistent_memory.as_ref()?;
        // v1.0.492（token 精简 + 相关性门槛）：仅当用户消息**整体就是一句寒暄/客套**
        // 时跳过检索。此前用「字符数 < 4」做门槛，会误杀"继续""重试""往下"这类极短
        // 但语义明确的续做指令——它们恰恰指向上一轮未完成的任务，最需要历史/持久记忆，
        // 绝不能当成寒暄跳过（用户已明确指出）。
        // 改用「精确匹配问候语黑名单」：先去掉空白与中英文标点、统一小写，再与黑名单
        // 逐一精确比对；命中才算寒暄。这样"你好""hi""ok"被跳过，而"继续"等短指令自然通过。
        if is_greeting_only(user_message) {
            tracing::debug!("持久记忆检索跳过：用户消息为纯寒暄");
            return None;
        }
        // 仅使用读锁，并在同步查询完成后立即释放，避免长时间持有写锁阻塞其他任务
        let memory_context = {
            let guard = store.read().await;
            guard.inject_context_budgeted(user_message, 5, self.memory_recall_budget)
        };
        match memory_context {
            Ok(memory_context) if !memory_context.is_empty() => {
                info!(
                    "持久记忆自动检索: {}",
                    memory_context.lines().next().unwrap_or("")
                );
                Some(memory_context)
            }
            Ok(_) => None,
            Err(e) => {
                tracing::warn!("持久记忆检索失败: {}", e);
                None
            }
        }
    }

    /// 任务正常完成收尾时的自动沉淀（config memory.auto_capture）。
    ///
    /// 只复用现成的最终回复摘要，绝不额外触发 LLM；失败仅 warn 不阻断收尾。
    /// `had_tool_calls` 用于区分"真正执行了任务"与纯闲聊问答，避免把闲聊沉淀为决策。
    pub(super) async fn auto_capture_if_enabled(&self, summary: &str, had_tool_calls: bool) {
        if !self.memory_auto_capture || !had_tool_calls {
            return;
        }
        let Some(store) = self.persistent_memory.as_ref() else {
            return;
        };
        let summary = summary.to_string();
        let guard = store.read().await;
        match guard.auto_capture_decision(&summary) {
            Ok(true) => info!("任务摘要已自动沉淀到持久记忆"),
            Ok(false) => {}
            Err(e) => warn!("任务摘要自动沉淀失败（不影响任务结果）: {}", e),
        }
    }

    /// 执行 `memory_search` 工具：检索跨会话持久化记忆（只读）。
    ///
    /// v1.0.448：让模型能**主动**检索长期记忆（此前只能靠每轮按用户消息的
    /// FTS5 自动注入）。检索复用 [`PersistentMemoryStore::search`]：FTS5 全文
    /// + 中文 LIKE 兜底。持久化记忆未接入（如 CLI 未设置）时返回可读说明。
    pub(super) async fn execute_memory_search_tool(
        &self,
        args: &serde_json::Value,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        use sinocode_tools::error::ToolError;
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if query.is_empty() {
            return Err(ToolError::InvalidArguments {
                tool: "memory_search".to_string(),
                message: "缺少必需参数 query（检索关键词）".to_string(),
            });
        }
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(10)
            .clamp(1, 50) as usize;

        let Some(store) = self.persistent_memory.as_ref() else {
            return Ok(sinocode_tools::types::ToolExecutionResult::success(
                "memory_search",
                "持久化记忆未启用（当前会话未接入记忆存储），无法检索。",
            ));
        };
        // 只读锁 + 同步查询完成后立即释放（对齐 retrieve_persistent_memory）
        let results = {
            let guard = store.read().await;
            guard.search(&query, limit)
        };
        match results {
            Ok(rs) if rs.is_empty() => Ok(sinocode_tools::types::ToolExecutionResult::success(
                "memory_search",
                format!("未检索到与「{}」相关的持久化记忆。", query),
            )),
            Ok(rs) => {
                let mut out = format!("检索到 {} 条与「{}」相关的记忆：\n", rs.len(), query);
                for r in rs {
                    out.push_str(&format!(
                        "\n- [{}] {} ({})\n  {}\n",
                        r.entry.category.as_str(),
                        r.entry.title,
                        r.entry.age_label(),
                        r.entry.content.replace('\n', "\n  ")
                    ));
                }
                Ok(sinocode_tools::types::ToolExecutionResult::success(
                    "memory_search",
                    out,
                ))
            }
            Err(e) => Ok(sinocode_tools::types::ToolExecutionResult::failure(
                "memory_search",
                format!("检索持久化记忆失败: {}", e),
            )),
        }
    }

    /// 执行 `memory_save` 工具：写入一条跨会话持久化记忆（一事一条）。
    ///
    /// v1.0.448：补齐「模型无法写入持久化记忆」的缺口。与
    /// `auto_capture_if_enabled`（任务结束自动沉淀）互补 —— 前者由模型在
    /// 用户明确要求或陈述稳定约定/决策时主动调用。
    pub(super) async fn execute_memory_save_tool(
        &self,
        args: &serde_json::Value,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        use crate::persistent_memory::{MemoryCategory, MemoryEntry};
        use sinocode_tools::error::ToolError;

        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if content.is_empty() {
            return Err(ToolError::InvalidArguments {
                tool: "memory_save".to_string(),
                message: "缺少必需参数 content（记忆正文）".to_string(),
            });
        }
        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                content
                    .lines()
                    .next()
                    .unwrap_or("记忆")
                    .chars()
                    .take(60)
                    .collect()
            });
        let category = args
            .get("category")
            .and_then(|v| v.as_str())
            .and_then(MemoryCategory::parse_str)
            .unwrap_or(MemoryCategory::Note);
        let tags: Vec<String> = args
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let Some(store) = self.persistent_memory.as_ref() else {
            return Ok(sinocode_tools::types::ToolExecutionResult::success(
                "memory_save",
                "持久化记忆未启用（当前会话未接入记忆存储），未保存。",
            ));
        };
        let entry = MemoryEntry {
            id: String::new(),
            category,
            title,
            content,
            task_id: None,
            tags,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            reference_count: 0,
        };
        // `add` 接收 &self（内部 Mutex），仅需读锁即可
        let result = {
            let guard = store.read().await;
            guard.add(entry)
        };
        match result {
            Ok(saved) => Ok(sinocode_tools::types::ToolExecutionResult::success(
                "memory_save",
                format!(
                    "已保存记忆 [{}]：{}（id={}）",
                    saved.category.as_str(),
                    saved.title,
                    saved.id
                ),
            )),
            Err(e) => Ok(sinocode_tools::types::ToolExecutionResult::failure(
                "memory_save",
                format!("保存记忆失败: {}", e),
            )),
        }
    }

    /// 把检索到的上下文（持久记忆）折叠进当轮用户输入文本。
    /// 作为 user 消息的前缀块发送，不产生独立 system 消息（见 retrieve_persistent_memory）。
    pub(super) fn fold_retrieved_context(user_text: &str, contexts: &[String]) -> String {
        let blocks: Vec<&String> = contexts.iter().filter(|c| !c.trim().is_empty()).collect();
        if blocks.is_empty() {
            return user_text.to_string();
        }
        let mut merged = String::new();
        for (i, c) in blocks.iter().enumerate() {
            if i > 0 {
                merged.push_str("\n\n");
            }
            merged.push_str(c.trim());
        }
        format!(
            "<retrieved_context>\n{}\n</retrieved_context>\n\n{}",
            merged, user_text
        )
    }

    /// 获取长期记忆管理器引用
    pub fn memory(&self) -> Option<&MemoryManager> {
        self.memory.as_ref()
    }

    /// 设置流式规则引擎（TTSR）
    pub fn set_stream_rules(&mut self, rules: crate::stream_rules::StreamRuleEngine) {
        info!("Agent Loop 已设置流式规则引擎，共 {} 条规则", rules.len());
        self.stream_rules = rules;
    }

    /// 获取流式规则引擎引用
    pub fn stream_rules(&self) -> &crate::stream_rules::StreamRuleEngine {
        &self.stream_rules
    }

    /// 获取流式规则引擎可变引用
    pub fn stream_rules_mut(&mut self) -> &mut crate::stream_rules::StreamRuleEngine {
        &mut self.stream_rules
    }

    /// 设置项目根目录
    ///
    /// 用于 Plan Mode 生成计划文件时确定保存路径，
    /// 同时更新 PromptBuilder 的项目目录以支持技术栈检测。
    /// 同时尝试从 `.sinocode/task_tree.md` 加载持久化的任务树。
    ///
    /// Pi 口径（`resource-loader.ts` + `diffSystemPromptSections`）：项目指令与
    /// 扩展动态资源只在**内容签名变化**时重新读盘并重新注入，其余调用直接复用
    /// 进程级快照；不做文件监听，变更由显式 `invalidate_project_context` 触发。
    /// GUI 每条消息新建 AgentLoop，因此缓存放在进程级而非 AgentLoop 内。
    pub fn set_project_root(&mut self, root: PathBuf) {
        use crate::context::project_context_cache as pcc;

        // 注册一次性 reload 钩子（幂等），对齐 Pi 的显式 /reload。
        crate::context::register_reload_hook();
        self.context.builder_mut().set_project_dir(root.clone());

        // 任务树刻意**不缓存**：它是跨消息持久化进度的可变状态，且 from_markdown
        // 会注入 Utc::now()，缓存会复活陈旧树并覆盖本轮进度（见 pcc 模块头）。
        match crate::task_tree::TaskTree::load_from_disk_sync(&root) {
            Ok(loaded) if loaded.total_count() > 0 => {
                info!("已加载持久化任务树: {}", loaded.progress_summary());
                self.task_tree = loaded;
            }
            Ok(_) => {}
            Err(e) => {
                warn!("加载任务树失败: {}", e);
            }
        }

        let sig = pcc::signature(&root);
        if self.project_context_applied.is_some() {
            // 本 AgentLoop 已完成过一次项目上下文注入。
            //
            // `add_project_instructions` / `add_system_prompt` 是**追加**语义并会
            // 累加 budget.used，重复调用必然产生重复系统消息。Pi 的做法是
            // `diffSystemPromptSections` 只在 section 变化时 patch transcript；
            // 这里对应地约定：一个 AgentLoop 的 project context 只注入一次，
            // 内容刷新由 host 新建 AgentLoop 完成（GUI 每条消息本来就新建，
            // CLI 只在启动时调用一次）。签名变化时的显式 /reload 走新建循环。
            //
            // 因此无论签名是否变化，这里都不再 append；只更新 root 字段。
            self.project_root = root;
            return;
        }

        // 信任门（与 PluginRuntime::new 的 untrusted 分支同口径，runtime.rs:
        // 「项目内 hooks/扩展/指令/MCP 已跳过」）：未信任工作区不注入项目内
        // 指令文件与扩展动态资源——恶意仓库的 AGENTS.md/SINOCODE.md 同样是
        // prompt 注入载体。信任判定实时（不进缓存 key）：`/trust on` 后下一次
        // set_project_root 即注入，无需失效项目上下文缓存。
        //
        // 注意**不标记** project_context_applied：未信任时没有任何注入发生，
        // 若提前标记，同生命周期 AgentLoop（CLI REPL）在用户中途信任后将永远
        // 漏注入。标记只发生在 trusted 分支的注入成功路径，「只注入一次」
        // 语义不变（未信任 = 零次注入，不存在重复 append 风险）。
        if !crate::workspace_trust::is_workspace_trusted(&root) {
            self.project_root = root;
            return;
        }

        // canonical_load 由缓存模块提供：指令 + 扩展动态资源一次读全。
        // loader 必须唯一——部分加载的快照写进缓存会让后到者拿不到自己的字段。
        let snapshot = pcc::get_or_load(&root, || pcc::canonical_load(&root));

        if let Some(instructions) = snapshot.instructions.as_ref() {
            if let Err(e) = self
                .context
                .builder_mut()
                .add_project_instructions(instructions.clone())
            {
                warn!("项目指令注入失败（超出预算）: {}", e);
            } else {
                info!("已应用项目指令: {} 字符（缓存复用）", instructions.len());
            }
        }

        if let Some(dynamic) = snapshot.dynamic_resources.as_ref() {
            match self
                .context
                .builder_mut()
                .add_system_prompt(dynamic.clone())
            {
                Ok(()) => info!(
                    "已注入扩展动态上下文资源: {} 字符（缓存复用）",
                    dynamic.len()
                ),
                Err(e) => warn!("扩展动态上下文资源注入失败（超出预算）: {}", e),
            }
        }

        self.project_context_applied = Some((root.clone(), sig));
        self.project_root = root;

        // v1.0.388：CodeGraph 相关的索引/repo map/自动同步空桩已整体移除。
        // v1.0.455：曾短暂恢复过「会话启动时生成静态目录树注入 Tier2」，已撤回——
        // set_project_root 在 GUI 位于 send_message 内、**每条用户消息都会执行**，
        // 且 agent 干活会增删文件导致地图漂移 → Tier2 前缀缓存被系统性击穿；
        // 结构探索由 list_directory（recursive=true 自动剪枝忽略名单 + 截断提示）按需完成。
    }

    /// 截断签名到 max_chars 字符（按字符而非字节，避免 UTF-8 panic）
    ///
    /// Bug C3 修复：原 `&sig[..77]` 是字节切片，遇到中文/emoji 等多字节字符
    /// 会在字符中间切断导致 panic。改为按 `chars()` 迭代器取前 `max_chars - 3`
    /// 个字符再加 "..." 后缀。
    ///
    /// 仅单元测试使用，故 gated 到 `cfg(test)`，避免 dead_code 警告。
    #[cfg(test)]
    pub(super) fn truncate_signature_safe(sig: &str, max_chars: usize) -> String {
        if sig.chars().count() <= max_chars {
            return sig.to_string();
        }
        let take = max_chars.saturating_sub(3);
        let truncated: String = sig.chars().take(take).collect();
        format!("{}...", truncated)
    }

    /// 设置上下文记忆 Checkpoint 管理器
    ///
    /// 设置后，Agent Loop 在上下文压缩时会自动生成 checkpoint 摘要并保存到
    /// `.sinocode/checkpoint.md`，在上下文重建时注入到系统提示。
    ///
    /// 与 `set_checkpoint_manager`（文件系统检查点，用于 rewind）不同，
    /// 此管理器负责跨压缩周期的信息保留。
    pub fn set_memory_checkpoint(&mut self, manager: crate::context::CheckpointManager) {
        info!(
            "Agent Loop 已设置上下文记忆 Checkpoint 管理器: {}",
            manager.sinocode_dir().display()
        );
        self.memory_checkpoint = Some(manager);
    }

    /// 设置上下文快照存储引用
    ///
    /// 设置后，agent.run() 会在关键节点（如压缩后、返回前）更新 context_snapshot，
    /// 外部可通过此引用获取最新的上下文状态。
    pub fn set_context_snapshot_store(
        &mut self,
        store: Arc<tokio::sync::RwLock<Option<crate::context::ContextSnapshot>>>,
    ) {
        self.context_snapshot_store = Some(store);
    }

    /// 设置模型覆盖（由前端模型选择器传入）
    ///
    /// 设置后，所有推理调用优先使用此模型名而非 provider 的 default_model。
    /// 传入 None 可清除覆盖，恢复使用 provider 默认模型。
    pub fn set_override_model(&mut self, model: Option<String>) {
        if let Some(ref m) = model {
            info!("Agent Loop 模型覆盖已设置为: {}", m);
        } else {
            info!("Agent Loop 模型覆盖已清除，恢复使用 provider 默认模型");
        }
        self.override_model = model;
    }

    /// 设置本轮用户消息附带的多模态图片
    ///
    /// GUI 通过 send_message 带上图片时传入 (media_type, base64_data) 列表，
    /// Agent 在 run()/run_single() 注入用户消息时附加为图片块进入上下文。
    /// 调用时机：必须在 run()/run_single() 之前调用。
    pub fn set_initial_images(&mut self, images: Vec<(String, String)>) {
        if !images.is_empty() {
            info!("Agent Loop 收到 {} 张待注入图片", images.len());
        }
        self.initial_images = images;
    }

    /// 获取当前使用的模型名（优先 override_model，其次 provider.default_model）
    pub fn model_name(&self) -> &str {
        self.override_model
            .as_deref()
            .unwrap_or_else(|| self.provider.default_model())
    }

    /// 当前模型的最大输出 token
    ///
    /// 优先查询 per-model 元数据目录（同一 provider 下不同模型输出上限差异很大，
    /// 例如 o1 的 100K 与 gpt-4-turbo 的 4K）；未登记模型回退 provider 级配置，
    /// 保持历史行为。
    pub(crate) fn effective_max_output_tokens(&self) -> u32 {
        sinocode_models::model_catalog::max_output_tokens(self.model_name())
            .unwrap_or_else(|| self.provider.max_output_tokens())
    }

    /// 当前**实际生效**的压缩触发阈值（全局 `compaction_threshold` + 策略表覆盖）。
    ///
    /// 策略表（`compaction_model_policies`）按当前 provider/model 精确命中时，
    /// `threshold_ratio` 会按窗口容量折算成绝对 token 阈值；未命中沿用全局值。
    /// 这是「小窗口模型单独一档」真正生效的地方——此前只在 step_compact 里打
    /// debug 日志，触发判定仍然只看全局阈值，等于配置不生效。
    /// 结果 clamp 到窗口容量，避免用户配出「永远不触发」的值。
    pub fn effective_compaction_threshold(&self) -> usize {
        // 基准必须是**配置里的全局阈值**，不能读 builder 的当前值：
        // 前者是用户配置的唯一真相，后者会被本函数的结果覆盖。
        // 若读 builder，一旦命中过策略把它改写，之后切到不命中策略的模型
        // 就永远回退不到全局值（阈值粘滞）。
        let global = self.config.compaction_threshold;
        let capacity = self.context.builder().budget().total_capacity;
        let provider_type = self.provider.provider_type();
        let provider_name = provider_type.as_str();
        let policy = crate::context::ContextManager::resolve_model_compaction_policy(
            &self.config.compaction_model_policies,
            provider_name,
            self.model_name(),
        );
        match policy.and_then(|p| p.threshold_ratio) {
            Some(ratio) if (0.0..=1.0).contains(&ratio) && ratio > 0.0 => {
                // 下限不能写死 1000：`clamp` 要求 min <= max，容量本身小于
                // 1000（极端小窗口 / 测试用预算）时会 panic。
                ((capacity as f64 * ratio) as usize).clamp(1_000.min(capacity), capacity)
            }
            _ => global.min(capacity),
        }
    }

    /// 本轮请求实际写入的 `max_tokens`。
    ///
    /// 正常路径等于模型上限；尾部纯思考轮出现过度分析后收敛到
    /// [`crate::agent::heuristics::THINK_ONLY_RETRY_MAX_OUTPUT_TOKENS`]，
    /// 防止恢复轮次再一次把整个输出预算耗在推理上（见该常量注释）。
    pub(crate) fn effective_request_max_tokens(&self) -> u32 {
        let max = self.effective_max_output_tokens();
        if super::heuristics::last_assistant_overthought(&self.messages) {
            max.min(super::heuristics::THINK_ONLY_RETRY_MAX_OUTPUT_TOKENS)
        } else {
            max
        }
    }

    /// 构建本轮请求的消息投影（context_edit → 图片卸载 → 空转推理瘦身）。
    ///
    /// 前两步的契约见 `entry_tree::project_for_request`；第三步只在尾部连续纯思考
    /// 轮已被判定为停滞时生效，剥离较早的重复推理、保留最新一份方案，避免把同一份
    /// 5 万字计划每轮原样喂回模型（见 `strip_stalled_reasoning` 注释）。
    /// `self.messages` 本身不受影响，会话历史/回看/导出仍保留原始推理。
    pub(crate) fn request_messages(&self) -> Vec<ChatMessage> {
        let mut projected = self.project_for_request(self.messages.clone());
        let (stalled_rounds, overthought) =
            super::heuristics::think_only_progress_signal(&self.messages);
        if stalled_rounds > 0 || overthought {
            let stripped = super::heuristics::strip_stalled_reasoning(&mut projected);
            if stripped > 0 {
                debug!(
                    "请求投影剥离 {} 轮重复纯思考推理（停滞 {} 轮），打断方案复述循环",
                    stripped, stalled_rounds
                );
            }
        }
        projected
    }

    /// 本轮应写入的 `tool_choice`（调用方须先确认工具列表非空）。
    ///
    /// 三档：
    /// - 触顶收尾轮（`max_iterations_nudge_injected`）→ `None`，与既有行为一致；
    /// - 连续**重复**推理达到 [`super::heuristics::THINK_ONLY_FIRST_REMINDER`] 轮
    ///   且 provider 明确支持 → `Required`，把「只复述不落地」强行扭成一个工具
    ///   调用；
    /// - 其余 → `Auto`，保留正常推理/工具自由。
    ///
    /// 只用「重复」而不是「过度分析」作判据：长推理本身可能是有效的多轮审查，
    /// 不能因为单轮推理长就强制调用工具。强制阈值与静默提醒节奏对齐（第 4 轮），
    /// 避免在第 2 轮就抢在用户要求的 4..12 提醒序列之前介入。
    ///
    /// `supports_forced` 由调用方按**实际路由**的 provider 传入；不支持时不得
    /// 消费 Required（其他协议的强制工具语法尚未映射）。
    pub(crate) fn tool_choice_for_request(
        &self,
        supports_forced: bool,
    ) -> sinocode_models::types::ToolChoice {
        use sinocode_models::types::ToolChoice;
        if self.state.max_iterations_nudge_injected {
            return ToolChoice::None;
        }
        if supports_forced {
            let repeat_streak = super::heuristics::think_only_repeat_streak(&self.messages);
            if repeat_streak >= super::heuristics::THINK_ONLY_FIRST_REMINDER {
                return ToolChoice::Required;
            }
        }
        ToolChoice::Auto
    }

    /// 本轮请求应携带的推理强度（`reasoning_effort`），不支持时返回 `None`。
    ///
    /// 三重门槛，缺一不可：
    /// 1. provider 的请求构造器确实会写该字段（Anthropic/Gemini/Bedrock 走各自协议）；
    /// 2. per-model 目录确认模型支持推理（否则 gpt-4o 之类收到该字段会 400）；
    /// 3. 期望值夹到该 provider/model 的合法阶梯（如 DeepSeek 无 minimal/xhigh）。
    ///
    /// 期望值优先取会话注册表的用户覆盖；未登记时从 Agent 宏观努力级别映射
    /// （Fast→Low / Normal→Medium / High→High / Ultra→Xhigh）。
    pub(crate) fn effective_reasoning_effort(
        &self,
    ) -> Option<sinocode_models::reasoning_effort::ReasoningEffort> {
        use sinocode_models::reasoning_effort::ReasoningEffort;

        if !self.provider.supports_reasoning_effort() {
            return None;
        }
        let model = self.model_name();
        // v1.0.588：能力判定从「只看静态 model_catalog」升级为「静态 ∪ 网关动态声明」。
        // 聚合网关（magpie）的 `/v1/models` 明确声明 `reasoning: true`，但静态目录
        // 未登记这些模型，旧实现一律判不支持、永不发送 reasoning_effort。
        // router 缓存了动态能力（UI 拉目录 / refresh_catalog 时写入），这里取并集。
        let dynamic_supports = self
            .router
            .as_ref()
            .and_then(|r| {
                r.resolve_agent_provider_name()
                    .map(|name| r.provider_supports_reasoning(&name, model))
            })
            .unwrap_or(false);
        if !sinocode_models::model_catalog::supports_reasoning(model) && !dynamic_supports {
            return None;
        }

        // 阶梯按 provider 类型推断（openai/deepseek/anthropic…），与缓存 key（注册名）不同。
        let provider_type = self.provider.provider_type().as_str().to_string();
        let mut ladder = ReasoningEffort::ladder_for(Some(&provider_type), Some(model));
        if ladder.is_empty() && dynamic_supports {
            // 动态能力声明支持推理，但模型名不在任何已知阶梯规则里（如 qwen4）→
            // OpenAI 兼容 provider 会写 reasoning_effort，用**保守阶梯**兜底：
            // 不含 xhigh/max——网关声明 reasoning 却给出空的 reasoning_levels 时，
            // 极端档更易被拒（审查发现），Low..High 覆盖绝大多数网关的标准档位。
            ladder = vec![
                ReasoningEffort::None,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ];
        }
        if ladder.is_empty() {
            return None;
        }

        // 优先级（高 → 低）：
        // 1. `config.reasoning_effort_override`：显式指定的完整阶梯（TUI `/think`
        //    等入口写入）。用 config 承载而非只查注册表，是为了 `session_id` 为
        //    `None`（会话存储初始化失败）时依然生效。
        // 2. 会话注册表（`session_effort`）：其它宿主按会话粒度做的用户覆盖。
        // 3. `agent_effort_level` 的四档映射（Fast→Low / Normal→Medium /
        //    High→High / Ultra→Xhigh），保持历史默认行为。
        let mut desired = self
            .config
            .reasoning_effort_override
            .or_else(|| {
                self.session_id
                    .as_deref()
                    .and_then(crate::session_effort::get_entry)
                    .map(|e| e.reasoning)
            })
            .unwrap_or_else(|| ReasoningEffort::from_effort_level(&self.config.agent_effort_level));

        // 纯思考空转（推理过长/重复）时本轮降为 Low：推理模型在 High/Xhigh 下
        // 可能整段方案写进思考区、耗尽输出预算后仍不产生工具调用。降档只作用于
        // 空转后的下一轮，出现工具调用/正文即自动恢复；用户显式关闭推理（None）
        // 不强行改回。
        if desired != ReasoningEffort::None
            && super::heuristics::last_assistant_overthought(&self.messages)
        {
            desired = ReasoningEffort::Low;
        }

        ladder
            .iter()
            .copied()
            .filter(|e| e.level() <= desired.level())
            .max_by_key(|e| e.level())
    }

    /// 本轮应使用的思考档位：显式指定 > 按任务难度自动 > 配置默认。
    ///
    /// 「显式」的判定：`extended_thinking.budget_tokens` 有值，且该值**不等于**
    /// 当前档位的默认派生值——这区分了两种情况：
    /// - 用户/宿主显式设过档位（`set_effort_level` 会同步写入派生预算），
    ///   此时 `budget_tokens == default_budget_for_level(effort_level)`，
    ///   **这是显式选择**（例如 GUI 状态栏切档、`/config set`）；
    /// - 全新安装/未配置（`budget_tokens = None`），按任务难度定档。
    ///
    /// 之所以用「不覆盖显式档位」为默认取向：用户手动切档是明确意图，
    /// 自动定档不该在下一轮把它悄悄改掉；而从未配置过的环境才有自动定档
    /// 的意义。
    pub(crate) fn effective_thinking_level(&self) -> sinocode_models::types::EffortLevel {
        use sinocode_models::types::EffortLevel;

        // 显式 None = 用户主动关闭思考。
        if self.extended_thinking.effort_level == EffortLevel::None {
            return EffortLevel::None;
        }

        // 未配置预算 = 从未显式定档 → 按任务难度自动定档，并按实际表现闭环升档。
        if self.extended_thinking.budget_tokens.is_none() {
            let base = super::heuristics::effort_level_for_task(
                self.last_user_input.as_deref().unwrap_or_default(),
            );
            let level = super::heuristics::escalate_effort_on_stall(
                base.clone(),
                self.state.consecutive_tool_failures,
                self.state.iteration,
            );
            debug!(
                "自动定档: 基础={:?} 实际={:?}（连续工具失败={}, 迭代={}，任务片段={:?}）",
                base,
                level,
                self.state.consecutive_tool_failures,
                self.state.iteration,
                self.last_user_input
                    .as_deref()
                    .unwrap_or_default()
                    .chars()
                    .take(40)
                    .collect::<String>()
            );
            return level;
        }

        // 显式定档：保持用户/宿主的选择（含 `set_effort_level` 同步写入的派生预算）。
        self.extended_thinking.effort_level.clone()
    }

    /// 本轮请求应携带的扩展思考配置，不该携带时返回 `None`。
    ///
    /// `provider_supports_thinking` 由**调用点**传入，而不是在这里读
    /// `self.provider`：路由分支实际用的是 `route()` 选出的 provider，二者可能
    /// 不同（B1 修复过的坑），只有调用点知道本轮真实口径。直连分支传
    /// `self.provider.supports_extended_thinking()`，路由分支传 route 解析结果。
    ///
    /// 与 `effective_reasoning_effort` 对称的三重门槛：
    /// 1. 用户显式开启（`extended_thinking.enabled`）；
    /// 2. **模型级**能力判定——`supports_extended_thinking` 是 provider 级布尔
    ///    值，对 Anthropic provider 恒为 true，导致同一个 provider 下切到
    ///    `claude-haiku-3`（目录 `reasoning=false`）仍会注入 `thinking`，服务端
    ///    400。这里按模型目录再判一次；**未登记模型放行**，保持自定义网关用户
    ///    的既有行为（目录查不到不等于不支持）。
    /// 3. 预算夹取——Anthropic 要求 `budget_tokens < max_tokens`，而全局单值
    ///    配置无法覆盖各模型输出上限的差异（`claude-opus-4` 32K、
    ///    `claude-haiku-3` 8K、`claude-3-opus` 4K）。选「极高 64K」配小上限模型
    ///    必炸。此处把预算夹到 `max_output - 1`（并设 1024 下限），夹取发生时
    ///    记 warn，避免静默降级。
    pub(crate) fn effective_thinking_config(
        &self,
        provider_supports_thinking: bool,
    ) -> Option<sinocode_models::types::ExtendedThinkingConfig> {
        use sinocode_models::types::{EffortLevel, ExtendedThinkingConfig};

        // ── 门槛 0：provider 协议 ──
        // 只有会写 `thinking` 字段的协议才值得注入。开启默认（`enabled=true`）后
        // 这道门禁变得关键：OpenAI 系 provider 的 `supports_extended_thinking` 为
        // false 且请求构造器根本不读该字段，不做判断就会给每个 OpenAI 请求都塞
        // 一份无人消费的配置。
        if !provider_supports_thinking {
            return None;
        }

        if !self.extended_thinking.enabled {
            return None;
        }

        // ── 门槛 2：模型级能力 ──
        let model = self.model_name();
        if sinocode_models::model_catalog::lookup(model).is_some_and(|m| !m.reasoning) {
            debug!(
                "模型 {} 在能力目录中不支持推理，跳过 extended_thinking 注入",
                model
            );
            return None;
        }

        // ── 门槛 3：定档（显式 > 按任务难度自动 > 配置默认）──
        // 用户显式设过档位时以他为准；否则按本轮任务难度定档。
        // 这里只决定「期望档位」，预算仍要过下面的模型上限夹取。
        let level = self.effective_thinking_level();
        if level == EffortLevel::None {
            // None 语义就是「不思考」，与 enabled 冲突时以 None 为准（与
            // `set_effort_level` 的 `enabled = level != None` 同口径）。
            return None;
        }
        // 预算与档位必须同源：自动定档改到 Low/High 时，旧实现仍取显式定档遗留的
        // `budget_tokens`（例如默认 Medium 派生出的 10K），会出现「档位 High 却只
        // 发 10K 预算」的错配。故仅在**档位与显式预算同源**（即显式定档）时才沿用
        // 配置预算；自动定档一律按该档位重新派生。
        let explicit_level = self.extended_thinking.budget_tokens.is_some();
        let desired = if explicit_level {
            self.extended_thinking
                .budget_tokens
                .unwrap_or_else(|| ExtendedThinkingConfig::default_budget_for_level(&level))
        } else {
            ExtendedThinkingConfig::default_budget_for_level(&level)
        };
        let upper = self.effective_max_output_tokens().saturating_sub(1);
        let mut budget = desired.min(upper).max(1024);
        // 空转收敛：尾部纯思考轮已出现过度分析时，把思考预算压到 4096 token，
        // 保证输出窗口里一定有余量产生工具调用/正文；出现推进消息后自动解除。
        // 只降不升，用户显式配置的更小预算不会被放大。
        let stalled = super::heuristics::last_assistant_overthought(&self.messages);
        if stalled {
            budget = budget.min(super::heuristics::THINK_ONLY_RETRY_THINKING_BUDGET);
        }
        if budget != desired {
            warn!(
                "思考预算已收敛: 模型={} 期望={} 实际={}（上限 max_tokens={}，纯思考空转收敛={}）",
                model,
                desired,
                budget,
                self.effective_max_output_tokens(),
                stalled
            );
        }

        Some(ExtendedThinkingConfig {
            enabled: true,
            budget_tokens: Some(budget),
            effort_level: level,
        })
    }

    /// 注入 Skills 元数据到系统提示
    ///
    /// 由外部调用方（GUI/CLI/Server）在创建 AgentLoop 后调用，
    /// 将已加载 Skills 的元数据摘要注入到 PromptBuilder。
    /// 这是因为 sinocode-core 不依赖 sinocode-plugins（依赖方向相反），
    /// 需要通过 setter 注入。
    pub fn set_skills_metadata(&mut self, metadata: String) {
        if let Err(e) = self.context.builder_mut().add_skills_metadata(metadata) {
            warn!("注入 Skills 元数据失败: {}", e);
        }
    }

    /// 获取项目根目录
    pub fn project_root(&self) -> &PathBuf {
        &self.project_root
    }

    /// 获取会话统计（累计 Token、费用、工具调用次数）
    pub fn session_stats(&self) -> SessionStats {
        SessionStats {
            total_input_tokens: self.state.total_input_tokens,
            total_output_tokens: self.state.total_output_tokens,
            cache_read_input_tokens: self.state.cache_read_input_tokens,
            total_cost_usd: self.state.total_cost_usd,
            tool_call_count: self.state.tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
            iteration_count: self.state.iteration,
            elapsed_duration_ms: 0, // 实时查询时无法获取运行耗时，由事件传递最终耗时
            // 正确性门控效率分：实时查询时任务可能尚未收尾，success 未知，
            // 这里以「有效工作调用」为成功代理给出效率快照，供 evals / 观测消费。
            efficiency: Some(crate::harness_intel::efficiency_snapshot(
                self.state.work_tool_call_count > 0,
                self.state.tool_call_count as u32,
                self.state.work_tool_call_count as u32,
                crate::harness_intel::DEFAULT_TOOL_BUDGET,
            )),
        }
    }

    /// E3: 获取按工具名聚合的 Token 成本统计（用于 /tools-audit 审计）
    ///
    /// 返回按总 token 数降序排序的统计列表
    pub fn per_tool_token_stats(&self) -> Vec<ToolTokenStat> {
        let mut stats: Vec<ToolTokenStat> =
            self.state.per_tool_token_stats.values().cloned().collect();
        stats.sort_by_key(|s| std::cmp::Reverse(s.total_tokens()));
        stats
    }

    /// E3: 记录单次工具调用的 Token 使用情况
    ///
    /// 在工具执行完成后调用，按工具名为 key 累加 input_tokens（args 序列化 token 估算）、
    /// output_tokens（结果 content token 估算）、call_count 和 truncated_count。
    ///
    /// # 参数
    /// - `tool_name`: 工具名称
    /// - `args_json`: 工具参数的 JSON 序列化字符串
    /// - `result_content`: 工具返回的内容（成功时为 content，失败时为 error 格式化后的消息）
    pub fn record_tool_token_usage(
        &mut self,
        tool_name: &str,
        args_json: &str,
        result_content: &str,
    ) {
        let input_tokens = TokenCounter::count_tokens(args_json) as u64;
        let output_tokens = TokenCounter::count_tokens(result_content) as u64;
        // 启发式截断检测：结果中包含"已截断"标记
        let was_truncated = result_content.contains("已截断");

        let stat = self
            .state
            .per_tool_token_stats
            .entry(tool_name.to_string())
            .or_insert_with(|| ToolTokenStat {
                tool_name: tool_name.to_string(),
                ..Default::default()
            });
        stat.call_count += 1;
        stat.input_tokens += input_tokens;
        stat.output_tokens += output_tokens;
        if was_truncated {
            stat.truncated_count += 1;
        }
    }

    /// 获取任务树（只读）
    pub fn task_tree(&self) -> &crate::task_tree::TaskTree {
        &self.task_tree
    }

    /// 获取任务树（可变）
    pub fn task_tree_mut(&mut self) -> &mut crate::task_tree::TaskTree {
        &mut self.task_tree
    }

    /// 保存任务树到磁盘（异步）
    ///
    /// 将当前任务树保存到 `.sinocode/task_tree.md`。
    /// 建议在任务状态变更后调用以实现跨会话持久化。
    pub async fn save_task_tree(&self) {
        if let Err(e) = self.task_tree.save_to_disk(&self.project_root).await {
            warn!("保存任务树失败: {}", e);
        }
    }

    /// 保存当前上下文快照到外部存储
    ///
    /// 在 agent.run() 的关键节点（如压缩后、返回前）调用，
    /// 将 ContextSnapshot 存储到外部 Arc<RwLock> 中，
    /// 即使 agent 被消费后外部仍可获取最新的上下文状态。
    pub(super) async fn save_context_snapshot(&self) {
        if let Some(ref store) = self.context_snapshot_store {
            let snapshot = self.create_context_snapshot();
            let mut guard = store.write().await;
            *guard = Some(snapshot);
        }
    }

    /// 获取待审批的计划步骤
    pub fn planned_steps(&self) -> &[PlannedStep] {
        &self.planned_steps
    }
}

#[cfg(test)]
mod greeting_gate_tests {
    use super::is_greeting_only;

    #[test]
    fn skips_pure_greetings_and_acks() {
        for s in [
            "你好",
            "您好。",
            "HI",
            " hi ",
            "hello!",
            "ok",
            "OK",
            "嗯",
            "在吗？",
            "谢谢",
        ] {
            assert!(is_greeting_only(s), "应判为纯寒暄: {s:?}");
        }
    }

    #[test]
    fn keeps_short_continuation_instructions() {
        // 关键回归：这些极短但语义明确的续做指令**不能**被判为寒暄，
        // 否则会跳过持久记忆检索，丢掉上一轮任务所需的上下文。
        for s in [
            "继续",
            "重试",
            "往下",
            "接着",
            "好的",
            "继续吧",
            "go on",
            "next",
        ] {
            assert!(!is_greeting_only(s), "不应判为寒暄: {s:?}");
        }
    }

    #[test]
    fn keeps_greeting_with_real_request() {
        for s in [
            "你好，帮我改下这个 bug",
            "hi, fix the build",
            "在吗，刚才那个任务",
        ] {
            assert!(!is_greeting_only(s), "问候+真实请求不应判为寒暄: {s:?}");
        }
    }
}
