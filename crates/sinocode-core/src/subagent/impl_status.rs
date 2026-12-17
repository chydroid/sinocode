// =============================================================================
// SinoCode Core - Subagent 运行状态、取消、内置配置与嵌套配置
// =============================================================================

use super::*;

impl SubagentManager {
    /// 列出活跃子代理
    pub async fn list_active(&self) -> Vec<SubagentInfo> {
        let agents = self.active_agents.read().await;
        agents
            .iter()
            .map(|a| SubagentInfo {
                id: a.id.clone(),
                name: a.name.clone(),
                agent_type: a.agent_type.clone(), // R3b-3: 使用实际类型，不再硬编码
                status: a.status.clone(),
                started_at: a.started_at,
                parent_id: a.parent_id.clone(),
                nesting_level: a.nesting_level,
            })
            .collect()
    }

    /// 列出子代理树（返回嵌套结构）
    pub async fn get_agent_tree(&self) -> Vec<AgentTreeNode> {
        let agents = self.active_agents.read().await;
        let mut roots: Vec<AgentTreeNode> = Vec::new();
        let mut children_map: HashMap<String, Vec<AgentTreeNode>> = HashMap::new();

        // 构建节点
        for agent in agents.iter() {
            let node = AgentTreeNode {
                id: agent.id.clone(),
                name: agent.name.clone(),
                agent_type: agent.agent_type.clone(),
                status: agent.status.clone(),
                nesting_level: agent.nesting_level,
                children: Vec::new(),
            };

            if let Some(parent_id) = &agent.parent_id {
                children_map
                    .entry(parent_id.clone())
                    .or_default()
                    .push(node);
            } else {
                roots.push(node);
            }
        }

        // 填充子节点
        fn fill_children(
            node: &mut AgentTreeNode,
            children_map: &HashMap<String, Vec<AgentTreeNode>>,
        ) {
            if let Some(children) = children_map.get(&node.id) {
                node.children = children.clone();
                for child in node.children.iter_mut() {
                    fill_children(child, children_map);
                }
            }
        }

        for root in roots.iter_mut() {
            fill_children(root, &children_map);
        }

        roots
    }

    /// 取消子代理
    ///
    /// 将指定 ID 的子代理状态标记为 Cancelled，并触发取消令牌中断正在运行的推理。
    /// 取消令牌会中止 `run_agent_loop_inline` 中通过 `tokio::select!` 监听的推理调用。
    pub async fn cancel(&self, id: &str) -> CoreResult<()> {
        let mut agents = self.active_agents.write().await;
        if let Some(agent) = agents.iter_mut().find(|a| a.id == id) {
            agent.status = SubagentStatus::Cancelled;
            // 触发取消令牌，中断正在进行的推理调用
            agent.cancellation_token.cancel();
            info!("子代理 [{}] 已取消（触发取消令牌）", id);
            Ok(())
        } else {
            Err(CoreError::Internal(format!("子代理 {} 不存在或已完成", id)))
        }
    }

    /// 获取内置子代理配置
    pub fn builtin_configs() -> Vec<SubagentConfig> {
        vec![
            // Explore: 只读搜索代理
            SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore".to_string(),
                description: "只读代码搜索代理，用于探索代码库结构和查找代码".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: EXPLORE_MAX_ITERATIONS,
                max_tokens: EXPLORE_MAX_TOKENS,
                allowed_tools: Some(readonly_subagent_toolset()),
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
                output_schema: None,
            },
            // Plan: 规划代理
            SubagentConfig {
                agent_type: SubagentType::Plan,
                name: "plan".to_string(),
                description: "规划代理，研究代码库后制定详细的实施计划".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: PLAN_MAX_ITERATIONS,
                max_tokens: PLAN_MAX_TOKENS,
                allowed_tools: Some(readonly_subagent_toolset()),
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
                output_schema: None,
            },
            // General: 通用代理
            SubagentConfig {
                agent_type: SubagentType::General,
                name: "general".to_string(),
                description: "通用子代理，可以读取文件、修改代码、执行命令".to_string(),
                permission: SubagentPermission::FullAccess,
                system_prompt_prefix: None,
                max_iterations: GENERAL_MAX_ITERATIONS,
                max_tokens: GENERAL_MAX_TOKENS,
                allowed_tools: None,
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
                output_schema: None,
            },
            // Code Reviewer: 优先级代码审查代理
            SubagentConfig {
                agent_type: SubagentType::Custom("code_reviewer".to_string()),
                name: "code_reviewer".to_string(),
                description: "优先级代码审查代理，按 P0-P3 分级输出审查发现".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: Some(
                    crate::code_review::CODE_REVIEW_SYSTEM_PROMPT.to_string(),
                ),
                max_iterations: GENERAL_MAX_ITERATIONS,
                max_tokens: GENERAL_MAX_TOKENS_FALLBACK,
                allowed_tools: Some(readonly_subagent_toolset()),
                model_selection: ModelSelectionStrategy::default(),
                execution_mode: SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                cancellation_token: CancellationToken::new(),
                parent_id: None,
                nesting_level: 0,
                output_schema: None,
            },
        ]
    }

    /// 创建嵌套子代理配置（从当前配置派生出下级子代理）
    ///
    /// 自动增加嵌套深度并设置父代理 ID。
    /// 当子代理需要派生出下级子代理时使用此方法。
    pub fn create_nested_config(
        &self,
        parent_id: &str,
        mut config: SubagentConfig,
    ) -> CoreResult<SubagentConfig> {
        let new_level = config.nesting_level + 1;
        if new_level > MAX_NESTING_DEPTH {
            return Err(CoreError::Internal(format!(
                "嵌套深度超过限制 ({} > {})，无法创建嵌套子代理",
                new_level, MAX_NESTING_DEPTH
            )));
        }
        config.parent_id = Some(parent_id.to_string());
        config.nesting_level = new_level;
        Ok(config)
    }

    // =========================================================================
    // 内部方法
    // =========================================================================
}
