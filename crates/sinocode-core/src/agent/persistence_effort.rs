// =============================================================================
// SinoCode Core - Agent Loop: 持久化与努力级别
// =============================================================================

use super::*;

impl AgentLoop {
    // =========================================================================
    // 信任工具持久化
    // =========================================================================

    /// 保存路径白名单到 `<project>/.sinocode/path_allowlist.json`
    ///
    /// v1.0.437：把用户确认过的路径模式持久化，与 `trusted_tools.json` 分开存储：
    /// 前者是**用户逐条确认的路径模式**（可能含敏感路径，不宜混进工具信任列表），
    /// 后者是工具名。分开的好处是用户能分别查看与撤销。
    ///
    /// 落盘逻辑本身在 `crate::path_allowlist`（自由函数）——TUI/GUI 的审批也要写
    /// 同一份文件，却没有当时那个 `AgentLoop` 实例，规则只能有一份。
    pub(super) async fn save_path_allowlist(&self) -> CoreResult<()> {
        crate::path_allowlist::save(
            &self.project_root,
            &self.executor.context().path_allowlist_snapshot(),
        )
    }

    /// v1.0.437：启动时加载路径白名单。
    ///
    /// 必须由每个前端在装配阶段显式调用：`save` 只写文件，若不读回来，
    /// 用户确认过的路径下次启动就失效（这份持久化长期处于「有人写、没人读」状态）。
    pub async fn load_path_allowlist(&mut self) {
        let patterns = crate::path_allowlist::load(&self.project_root);
        if patterns.is_empty() {
            return;
        }
        let ctx = self.executor.context();
        for p in &patterns {
            ctx.allow_path(p);
        }
        info!("已加载路径白名单 {} 条", patterns.len());
    }

    /// 将当前信任的工具名称列表持久化到 `.sinocode/trusted_tools.json`，
    /// 下次启动时可通过 `load_trusted_tools` 恢复。
    pub(super) async fn save_trusted_tools(&self) -> CoreResult<()> {
        let trusted_dir = self.project_root.join(".sinocode");
        if let Err(e) = tokio::fs::create_dir_all(&trusted_dir).await {
            warn!("创建 .sinocode 目录失败: {}", e);
            return Err(CoreError::IoError(e));
        }

        let path = trusted_dir.join("trusted_tools.json");
        let tools: Vec<&String> = self.config.trusted_tools.iter().collect();
        match serde_json::to_string_pretty(&tools) {
            Ok(data) => {
                if let Err(e) = tokio::fs::write(&path, data).await {
                    warn!("保存信任工具列表失败: {}", e);
                    return Err(CoreError::IoError(e));
                } else {
                    debug!("信任工具列表已保存到 {:?}", path);
                }
            }
            Err(e) => {
                warn!("序列化信任工具列表失败: {}", e);
                return Err(CoreError::SerializationError(e));
            }
        }
        Ok(())
    }

    /// 从磁盘加载信任工具列表
    ///
    /// 从 `.sinocode/trusted_tools.json` 读取之前保存的信任工具名称列表，
    /// 合并到当前配置中。
    pub async fn load_trusted_tools(&mut self) {
        let path = self
            .project_root
            .join(".sinocode")
            .join("trusted_tools.json");
        if !path.exists() {
            return;
        }

        match tokio::fs::read_to_string(&path).await {
            Ok(data) => {
                match serde_json::from_str::<Vec<String>>(&data) {
                    Ok(tools) => {
                        let count = tools.len();
                        // 同步到 runtime_overrides，使执行器 check_permission 跳过已信任工具
                        // 否则即使 trusted_tools 中有该工具，check_permission（仅查 runtime_overrides）
                        // 仍会返回 Some(reason) 触发权限对话框
                        let overrides = self.executor.context().runtime_overrides.clone();
                        {
                            let mut overrides_write =
                                overrides.write().unwrap_or_else(|e| e.into_inner());
                            for name in &tools {
                                self.config.trusted_tools.insert(name.clone());
                                overrides_write.insert(name.clone());
                            }
                        }
                        if count > 0 {
                            info!("已加载 {} 个信任工具（已同步到 runtime_overrides）", count);
                        }
                    }
                    Err(e) => {
                        warn!("解析信任工具列表失败: {}", e);
                    }
                }
            }
            Err(e) => {
                warn!("读取信任工具列表失败: {}", e);
            }
        }
    }

    /// 切换扩展思考的启用状态
    pub fn toggle_thinking(&mut self) {
        self.extended_thinking.enabled = !self.extended_thinking.enabled;
    }

    /// 设置扩展思考的力度级别
    /// R20-FE-006: 当 level 为 None 时禁用扩展思考
    ///
    /// v1.0.596：**必须同步派生预算**。此前只改 `effort_level` 不动
    /// `budget_tokens`，而 Anthropic 请求构造器优先用 `budget_tokens`（缺省才按
    /// level 推导）——GUI 每轮 `set_effort_level(state.effort_level)` 会让
    /// 「显示 High、实际发旧预算」静默错配。同步后 level 与 budget 恒一致。
    pub fn set_effort_level(&mut self, level: EffortLevel) {
        use sinocode_models::types::ExtendedThinkingConfig;
        self.extended_thinking.enabled = level != EffortLevel::None;
        self.extended_thinking.effort_level = level.clone();
        self.extended_thinking.budget_tokens = if level == EffortLevel::None {
            None
        } else {
            Some(ExtendedThinkingConfig::default_budget_for_level(&level))
        };
    }

    /// R15-F4: 设置当前 Agent 模式（用于工具白名单强制约束）
    pub fn set_agent_mode(&mut self, mode: AgentMode) {
        self.state.agent_mode = mode;
    }

    /// 获取扩展思考的力度级别
    pub fn effort_level(&self) -> &EffortLevel {
        &self.extended_thinking.effort_level
    }

    // =========================================================================
    // Agent 努力级别（Velocity 模式）
    // =========================================================================

    /// 设置 Agent 的努力级别（Velocity 模式）
    ///
    /// 对标 /fast、normal、/xhigh 和 Ultra Code 模式。
    /// 影响模型选择策略、验证深度、子代理并发数等。
    pub fn set_agent_effort_level(&mut self, level: AgentEffortLevel) {
        info!("Agent 努力级别已设置为: {}", level);
        // R3 接入 session_effort：同步到会话级注册表，让 reasoning_effort 自动联动。
        // 原实现直接修改 config 绕过了 session_effort 注册表，导致
        // effective_reasoning_effort() 无法获取最新 EffortLevel 进行降级映射。
        // 注意：需在 level 被 move 到 config 之前 clone。
        if let Some(sid) = &self.session_id {
            crate::session_effort::sync_effort_level(sid, level.clone());
        }
        // v1.0.425：同步子代理并发度。文档注释承诺"影响子代理并发数"，
        // 但v1.0.425 之前实际未接线——`EffortLevel::max_parallel_subagents()`
        // 从未被调用，并发度被 `.clamp(1, 4)` 钉死，切档位毫无效果。
        // 现在按 effort × 实时性能档位重算（系统吃力时自动降级）。
        if let Some(manager) = self.subagent_manager.as_ref() {
            let tier = crate::perf::current_tier();
            let resolved = crate::subagent::resolve_parallel_concurrency(level.clone(), Some(tier));
            manager.set_max_concurrent(resolved);
            info!(
                "子代理并发度随努力级别调整为: {}（当前性能档位 {:?}）",
                resolved, tier
            );
        }
        self.config.agent_effort_level = level;
    }

    /// 获取 Agent 的努力级别
    pub fn agent_effort_level(&self) -> &AgentEffortLevel {
        &self.config.agent_effort_level
    }

    /// v1.0.647：设置/清除推理强度显式覆盖（`reasoning_effort_override`）。
    ///
    /// `Some(e)` = 用户显式定档（GUI 模型弹出窗「思考强度」五档 / REPL `/think` 写
    /// 入）；`None` = 清除覆盖，回到 `agent_effort_level` 四档映射。
    /// 与 `set_agent_effort_level` 不同，本方法不联动子代理并发度——推理强度
    /// 只管 thinking 预算，不动工作流宏观档位。
    pub fn set_reasoning_effort_override(
        &mut self,
        effort: Option<sinocode_models::reasoning_effort::ReasoningEffort>,
    ) {
        self.config.reasoning_effort_override = effort;
    }

    /// v1.0.647：读取推理强度显式覆盖（配套 getter，供宿主回显）。
    pub fn reasoning_effort_override(
        &self,
    ) -> Option<sinocode_models::reasoning_effort::ReasoningEffort> {
        self.config.reasoning_effort_override
    }

    /// 判断工具是否为只读（Low 风险）工具
    ///
    /// 只读工具（read_file / grep_search / list_directory 等）失败多为
    /// "文件不存在"等探索性结果，属于模型在陌生项目里正常试错，不应触发
    /// 工具冷却或计入连续失败上限——否则模型探索时会被 60 秒冷却卡死，
    /// 表现为 CLI 完全无法工作。MCP 工具一律标记为 High 风险，不受此豁免。
    pub(super) fn is_readonly_tool(&self, tool_name: &str) -> bool {
        self.executor
            .registry()
            .get(tool_name)
            .map(|t| t.risk_level == RiskLevel::Low)
            .unwrap_or(false)
    }

    /// Get required parameters for known tools
    ///
    /// 每个槽位列出**可接受的别名**，任一存在即视为已提供。
    ///
    /// v1.0.480：改为别名感知并修正错项。这张表必须与
    /// `crates/sinocode-tools/src/executor/` 的实际取参逻辑一致，否则它比 executor
    /// 更严，会在 run_single 路径上抢先拒掉合法调用，制造出与真实原因无关的
    /// 「missing required parameter」。实测错项：
    ///   · `todo_write` 写成 `todo`，真实参数名是 `todos`；
    ///   · `search_files` 只认 `content`，而按文件名 glob 检索的合法写法是 `pattern`；
    ///   · `read_file` / `edit_file` 只认 `file_path`，executor 同时接受 `path` / `file`；
    ///   · `list_directory` 的 path 可缺省（回退项目根目录），却被列为必需；
    ///   · `structured_edit` 在 registry 里根本不存在，条目是死的。
    /// 原则：只登记「executor 一定会失败」的参数，能靠缺省值工作的工具不要写进来。
    pub(super) fn required_params(tool_name: &str) -> Option<Vec<&'static [&'static str]>> {
        const PATH: &[&str] = &["file_path", "path", "file"];
        const OLD_STR: &[&str] = &["old_str", "old_string"];
        const NEW_STR: &[&str] = &["new_str", "new_string"];
        const CONTENT: &[&str] = &["content", "text", "body", "value"];
        match tool_name {
            "read_file" | "read_file_lines" => Some(vec![PATH]),
            "run_command" => Some(vec![&["command"]]),
            // v1.0.655：write_file 收编进 edit_file，全文覆盖/新建语义保留为
            // content 参数形态。required_params 按工具名查表（非按参数形态），
            // 缺参守卫列「该工具所有可能的必需参数组」，模型传了 content
            // 或 old_str/new_str 任一即满足，缺参时由执行器教学报错兜底。
            "edit_file" => Some(vec![PATH, CONTENT, OLD_STR, NEW_STR]),
            "search_files" => Some(vec![&[
                "content",
                "grep",
                "search_content",
                "pattern",
                "query",
                "search",
            ]]),
            "todo_write" => Some(vec![&["todos", "todo"]]),
            "read_tool_result" => Some(vec![&["tool_call_id", "id"]]),
            "run_subagents_parallel" => Some(vec![&["tasks"]]),
            "create_agent_session" => Some(vec![&["prompt"]]),
            "ask_user" => Some(vec![&["question"]]),
            _ => None,
        }
    }

    /// v1.0.480：把「模型把工具调用写成正文」这类协议漂移收敛成一次调用，供
    /// `run_single` 与子代理循环复用（主循环走 `step_decide` + `classify_assistant_step`，
    /// 早已具备等价三道闸，这两条路径却一条都没有）。
    ///
    /// 三步各自对应一个真实事故形状：
    ///   1. `recover` —— 能从文本里恢复出可执行的调用，任务继续，而不是就地收尾；
    ///   2. `strip` —— 恢复不了的协议残留不能进历史/界面，否则模型下一轮复读乱码；
    ///   3. `needs_call_retry` —— 清洗后正文里仍留着吃不下的调用标记，说明这轮的本意
    ///      是调工具。**必须重发**，不能当最终回复：事故里父代理正是拿一段 DSML
    ///      文本当「任务已完成」收尾的。
    ///
    /// 返回 `(恢复出的调用数, 是否应当按未解析调用重发)`。
    pub(crate) fn reconcile_text_tool_call(
        content: &mut String,
        tool_calls: &mut Vec<ToolCall>,
    ) -> (usize, bool) {
        let recovered = Self::recover_text_wrapped_tool_call(content, tool_calls);
        // 判定必须在清洗**之前**做，与主循环的顺序一致（step_decide 先 recover、
        // 再拿原始正文分类、最后才清洗发出）。清洗会把标记剥光，先洗再判等于把
        // 「协议漂移」伪装成「一段普通正文」，正是要防的假完成。
        let needs_call_retry = tool_calls.is_empty()
            && (Self::has_unparsed_tool_call_markers(content)
                || Self::looks_like_tool_call_anchor(content));
        let cleaned = Self::strip_degenerate_tool_call_text(content);
        if &cleaned != content {
            *content = cleaned;
        }
        (recovered, needs_call_retry)
    }

    /// v1.0.480：缺参守卫的回执文案（抽成纯函数便于测试）。
    ///
    /// 这条消息是模型唯一的纠错线索，所以必须一次说清两件事：
    ///   · 括号组内是**别名**，补齐任一即可（只报第一个名字会让模型补一个 executor
    ///     不认的键，于是反复失败——v1.0.480 事故里的 `todo` / `todos` 就是这样）；
    ///   · 缺的是 `new_str` 时给出删除写法。实测模型把「省略 new_str」当成删除
    ///     （会话事件 304：file_path + intent + old_str，没有 new_str），
    ///     光拒绝不给正确写法，它下一轮只会原样重发。
    pub(super) fn missing_params_message(
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        let required = Self::required_params(tool_name)?;
        let missing: Vec<String> = required
            .iter()
            .filter(|aliases| !aliases.iter().any(|a| args.get(*a).is_some()))
            .map(|aliases| aliases.join(" / "))
            .collect();
        if missing.is_empty() {
            return None;
        }
        let list = missing
            .iter()
            .map(|m| format!("({m})"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut msg = format!(
            "Error: tool '{}' missing required parameter(s): {}. \
             每组括号内任一别名即可，如 (path / file_path / file) 只需给一个。",
            tool_name, list
        );
        if missing.iter().any(|m| m.contains("new_str")) {
            msg.push_str(
                "\n若要删除 old_str 命中的片段，请显式传 \"new_str\": \"\"（空串）；\
                 省略该参数不构成删除。",
            );
        }
        Some(msg)
    }

    // Record a tool call for consecutive call tracking
    pub(super) fn record_tool_call(&mut self, tool_name: &str, args: &serde_json::Value) {
        self.consecutive_tool_calls
            .entry(tool_name.to_string())
            .or_default()
            .push((args.to_string(), args.clone()));
        // Keep only last 5 calls per tool
        if let Some(calls) = self.consecutive_tool_calls.get_mut(tool_name) {
            if calls.len() > 5 {
                calls.remove(0);
            }
        }
    }

    /// 将工具完整输出存入全局保留存储（B1，对齐 Reasonix `session_tool_result`）
    ///
    /// 存储由 sinocode-tools 的 `tool_result_store` 模块管理，容量上限
    /// （64 条 / 32MB / 单条 1MB）在模块内部兜底。
    pub(super) fn store_tool_result(&mut self, tool_call_id: &str, content: &str) {
        sinocode_tools::tool_result_store::store_result(tool_call_id, content);
    }

    /// 按 tool_call_id 读取本地保留的完整工具结果（B1，供 read_tool_result 工具使用）
    pub fn get_stored_tool_result(&self, tool_call_id: &str) -> Option<String> {
        sinocode_tools::tool_result_store::get_result(tool_call_id)
    }

    /// 计算工具结果指纹（B2）：SHA-256 前 12 字节的十六进制串
    ///
    /// 用作同轮重复结果去重的判定键；12 字节（96 bit）碰撞概率可忽略。
    pub(super) fn tool_result_fingerprint(content: &str) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(content.as_bytes());
        digest[..12].iter().map(|b| format!("{:02x}", b)).collect()
    }

    /// 把轮询类结果里的**易变字段**归一化，仅供跨迭代去重指纹使用（v1.0.464）
    ///
    /// 同时服务 `read_tool_result`（「已运行约 N 秒」）与 `job_output`
    /// （「已运行=Ns」）两种渲染口径。
    ///
    /// # 为什么需要
    /// 运行中的子代理批次每次查询都会带上「已运行约 N 秒」（见
    /// `BatchSnapshot::render_running`），N 每查一次都变。若直接对原文取指纹，
    /// 跨迭代的重复轮询**永远不会**被判为重复 —— 2026-10-15 会话实证：父代理在等待
    /// 批次时连续 5 个迭代用同一参数查询同一批次 id，每次都把近乎相同的 k/N 文本
    /// 重新灌进上下文（另有一页结果被读了两遍）。
    ///
    /// # 只动一个字段
    /// 归一化仅替换「已运行约 <数字>」中的数字，不触碰「已完成 k/N」与各子代理状态：
    /// 因此**有新子代理完成**（k 变化）仍能正常放行；分页头「页 i/n」也不受影响
    /// （页码是「页 3/15」这样的形态，不在本函数的匹配范围内）。
    pub(super) fn normalize_poll_volatile(content: &str) -> String {
        // 两种渲染口径都要剥掉秒数：
        // - `read_tool_result` 的批次快照用「已运行约 N 秒」；
        // - `job_output` 的作业头用「已运行=Ns」（v1.0.642 接入跨迭代轮询去重）。
        // 只归一化数字，状态 / 输出字节数 / 退出码原样保留：一旦后台作业有新输出
        // 或状态翻转，指纹必然变化，去重逻辑自动放行。
        let mut out = content.to_string();
        for prefix in ["已运行约 ", "已运行="] {
            let mut normalized = String::with_capacity(out.len());
            let mut rest = out.as_str();
            while let Some(pos) = rest.find(prefix) {
                let head = pos + prefix.len();
                normalized.push_str(&rest[..head]);
                rest = &rest[head..];
                // 数字串是 ASCII，逐字节计数即字符数
                let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                if digits > 0 {
                    normalized.push('#');
                    rest = &rest[digits..];
                }
            }
            normalized.push_str(rest);
            out = normalized;
        }
        out
    }
}
