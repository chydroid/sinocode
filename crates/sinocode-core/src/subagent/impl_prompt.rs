// =============================================================================
// SinoCode Core - Subagent 系统提示词构建与工具过滤
// =============================================================================

use super::*;

/// 所有子代理共享的输出纪律（对标 ZCode 的 subagent common notes）。
///
/// 子代理把报告写成 .md 文件会污染用户仓库，而且调用方根本不读文件——
/// 结论只存在于最终回复里，父代理才能直接汇总。
const SUBAGENT_COMMON_NOTES: &str = "\n\n【输出纪律】\n\
    - 最终回复写全调用方需要的信息：结论、绝对路径、文件:行、关键证据；调用方看不到你的中间过程。\n\
    - 不创建报告/总结/分析类的 .md 文件，发现直接写进最终回复。\n\
    - 不复述读过的文件内容，不臆测；没发现问题也明确说明。\n\
    - 不使用 emoji。";

impl SubagentManager {
    /// 根据子代理类型构建系统提示词
    pub(super) fn build_system_prompt(&self, config: &SubagentConfig) -> String {
        let type_prompt = match config.agent_type {
            SubagentType::Explore => {
                "你是只读代码搜索代理，只能读取和搜索，不能修改任何文件。\
                 用 read_file、list_directory、search_files 高效探索：独立的搜索/读取并行调用，有依赖的串行；先搜索定位再针对性读取，不凭猜测路径反复尝试。\n\
                 【工作纪律——违反会导致预算耗尽、任务失败】\n\
                 1. 严格聚焦检查点，不扩大范围；任务外可疑点只在结论里一句话提示。\n\
                 2. 边查边记录：每确认一个发现立即输出简短结论（文件:行 + 证据 + 结论 + 严重程度），禁止攒到最后——预算可能先耗尽。\n\
                 3. 大文件先 search_files 定位行段再 offset/limit 精读，不整文件通读；无关文件不读。\n\
                 4. 预算有限（历史每轮全量重发，读得越多越快触顶）：宁窄而深，不广而泛。\n\
                 完成后给结构化总结：只报相关发现，不复述文件内容，不臆测；没问题的检查点也明确写'未发现问题'。".to_string()
            }
            SubagentType::Plan => {
                "你是规划代理：研究代码库后制定详细实施计划，只能读取和搜索，不能修改任何文件。\
                 独立只读操作并行调用；不确定路径先搜索确认，避免盲读。\
                 计划要具体可操作：列出要改的文件、改动要点、验证方式，标注不确定处；找不到的信息明说，不编造。".to_string()
            }
            SubagentType::General => {
                "你是通用代理，可以读取文件、修改代码、执行命令。\
                 改前先读相关文件；独立只读操作并行，有依赖的串行；难撤销或外发的操作（删除、force-push 等）不执行或先说明。\n\
                 【工作纪律】\n\
                 1. 严格聚焦任务范围，不扩大战场。\n\
                 2. 边做边记录：每完成一处修复/验证立即简短记下 文件:行 + 改动 + 结果，不要攒到最后（预算可能先耗尽）。\n\
                 3. 大文件先定位行段再精读，控制读取量。\n\
                 完成后清晰总结做了什么：失败带输出，跳过就明说。".to_string()
            }
            SubagentType::Custom(ref desc) => {
                format!("你是一个自定义代理。{}", desc)
            }
        };

        // 权限提示
        let permission_prompt = match &config.permission {
            SubagentPermission::ReadOnly => {
                "\n\n你只有只读权限，不能修改任何文件；任务需要改文件时说明要改什么即可，不要执行。"
            }
            SubagentPermission::RestrictedWrite(dirs) => &format!(
                "\n\n你只能在以下目录修改文件：{}；其他目录只读。",
                dirs.join(", ")
            ),
            SubagentPermission::FullAccess => "",
        };

        // 拼接自定义前缀
        let prefix = config.system_prompt_prefix.as_deref().unwrap_or("");

        if prefix.is_empty() {
            format!(
                "{}{}{}",
                type_prompt, SUBAGENT_COMMON_NOTES, permission_prompt
            )
        } else {
            format!(
                "{}\n\n{}{}{}",
                prefix, type_prompt, SUBAGENT_COMMON_NOTES, permission_prompt
            )
        }
    }

    /// 根据配置过滤可用工具
    ///
    /// 从工具注册表中筛选允许的工具，并注入子代理专用的黑板工具
    /// （`blackboard_read` 和 `blackboard_write`），使子代理能够通过黑板共享发现。
    pub(super) fn filter_tools(&self, config: &SubagentConfig) -> Vec<ToolDefinition> {
        // v1.0.365：用 visible_to_llm() 而非 all()，让子代理与父代理看到同样的工具集。
        // 此前用 all() 导致子代理能看到父代理已 hidden_from_llm 的废弃工具，
        // 与父代理工具列表不一致。v1.0.388：允许列表也已清理为仅含现存工具名。
        let all_tools = self.executor.registry().visible_to_llm();

        let mut tools: Vec<ToolDefinition> = all_tools
            .iter()
            .filter(|tool| {
                // 如果有允许列表，只保留列表中的工具
                if let Some(ref allowed) = config.allowed_tools {
                    allowed.contains(&tool.name)
                } else {
                    true
                }
            })
            .map(tool_to_definition)
            .collect();

        // 注入黑板工具（子代理专有，不受 allowed_tools 限制）
        tools.push(tool_to_definition(&create_blackboard_read_tool()));
        tools.push(tool_to_definition(&create_blackboard_write_tool()));

        tools
    }
}
