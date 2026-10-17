// =============================================================================
// SinoCode Core - 上下文：Token 预算管理
// =============================================================================

use super::*;

/// Token 预算配置
///
/// 定义了上下文窗口的分配策略。默认预算基于 200K 上下文窗口设计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenBudget {
    /// 上下文窗口总容量（tokens）
    pub total_capacity: usize,

    /// 系统指令预算
    pub system_prompt: usize,

    /// 沙箱配置预算
    pub sandbox_config: usize,

    /// 项目指令预算（SINOCODE.md）
    pub project_instructions: usize,

    /// 规则预算
    pub rules: usize,

    /// Skills 元数据预算
    pub skills_metadata: usize,

    /// MCP 工具定义预算
    pub mcp_tools: usize,

    /// 对话历史预算
    pub conversation_history: usize,

    /// 文件内容预算
    pub file_content: usize,

    /// 工具结果预算
    pub tool_results: usize,

    /// 预留缓冲
    pub buffer: usize,

    /// 当前已使用量
    pub used: usize,

    // ---- 4 层压缩管线配置 ----
    /// 第 1 层：每条工具结果的最大字符数（超过则截断）
    /// 对标 Claude Code 的 applyToolResultBudget
    pub max_tool_result_chars: usize,

    /// 第 2 层：消息数量上限（超过则裁剪中间历史）
    /// 对标 Claude Code 的 snipCompactIfNeeded
    pub max_messages: usize,

    /// 第 2 层：始终保留的最近消息条数
    pub keep_recent_count: usize,
}

impl Default for TokenBudget {
    /// 创建默认的 Token 预算（与 DEFAULT_TOKEN_BUDGET 对齐）
    fn default() -> Self {
        Self {
            total_capacity: DEFAULT_TOKEN_BUDGET,
            system_prompt: 3_000,
            sandbox_config: 2_000,
            project_instructions: 3_000,
            rules: 2_000,
            skills_metadata: 3_000,
            mcp_tools: 5_000,
            conversation_history: 30_000,
            file_content: 50_000,
            tool_results: 20_000,
            buffer: 82_000,
            used: 0,
            // 第 1 层工具结果预算：单条工具结果字符上限。
            // v2 收紧 500K→80K：旧值(500K≈125K token)形同虚设，大输出全程驻留上下文；
            // 80K 字符(≈20K token)对齐 Claude Code DEFAULT_MAX_RESULT_SIZE_CHARS=50K
            // 与 MiMo COMPACTION_TOOL_RESULT_LIMIT=8K token 的工程折中，超限截断并
            // 保留头尾。
            max_tool_result_chars: 80_000,
            max_messages: 100,
            keep_recent_count: 20,
        }
    }
}

impl TokenBudget {
    /// 创建新的 Token 预算
    pub fn new(total_capacity: usize) -> Self {
        // 按比例分配预算（以 DEFAULT_TOKEN_BUDGET 为基准）
        let ratio = total_capacity as f64 / DEFAULT_TOKEN_BUDGET as f64;
        Self {
            total_capacity,
            system_prompt: (3_000.0 * ratio) as usize,
            sandbox_config: (2_000.0 * ratio) as usize,
            project_instructions: (3_000.0 * ratio) as usize,
            rules: (2_000.0 * ratio) as usize,
            skills_metadata: (3_000.0 * ratio) as usize,
            mcp_tools: (5_000.0 * ratio) as usize,
            conversation_history: (30_000.0 * ratio) as usize,
            file_content: (50_000.0 * ratio) as usize,
            tool_results: (20_000.0 * ratio) as usize,
            buffer: (82_000.0 * ratio) as usize,
            used: 0,
            // 同 default：第 1 层预算收紧（v2），随窗口缩放但设下限 30K
            max_tool_result_chars: std::cmp::max((80_000.0 * ratio) as usize, 30_000),
            max_messages: std::cmp::max((100.0 * ratio) as usize, 20),
            keep_recent_count: std::cmp::max((20.0 * ratio) as usize, 4),
        }
    }

    /// 根据模型能力创建预算
    ///
    /// 根据模型的上下文窗口大小动态分配各部分的 Token 预算。
    /// 对于大上下文窗口（如 1M Token），会适当调整各部分比例。
    pub fn for_model(context_window: usize) -> Self {
        let total = context_window;
        let fixed = (total as f64 * 0.09).min(18_000.0) as usize;
        let mcp = (total as f64 * 0.025).min(5_000.0) as usize;
        let dynamic = total.saturating_sub(fixed + mcp);

        Self {
            total_capacity: total,
            system_prompt: (fixed as f64 * 0.2) as usize,
            sandbox_config: (fixed as f64 * 0.1) as usize,
            project_instructions: (fixed as f64 * 0.2) as usize,
            rules: (fixed as f64 * 0.1) as usize,
            skills_metadata: (fixed as f64 * 0.2) as usize,
            mcp_tools: mcp,
            conversation_history: (dynamic as f64 * 0.15) as usize,
            file_content: (dynamic as f64 * 0.30) as usize,
            tool_results: (dynamic as f64 * 0.10) as usize,
            buffer: dynamic.saturating_sub(
                (dynamic as f64 * 0.15) as usize
                    + (dynamic as f64 * 0.30) as usize
                    + (dynamic as f64 * 0.10) as usize,
            ),
            used: 0,
            max_tool_result_chars: std::cmp::max((total as f64 * 0.50) as usize, 50_000),
            max_messages: std::cmp::max((total as f64 / 2000.0) as usize, 20),
            keep_recent_count: std::cmp::max((total as f64 / 10000.0) as usize, 4),
        }
    }

    /// 固定开销（不随对话变化的部分）
    pub fn fixed_overhead(&self) -> usize {
        self.system_prompt
            + self.sandbox_config
            + self.project_instructions
            + self.rules
            + self.skills_metadata
            + self.mcp_tools
    }

    /// 动态可用空间
    pub fn available_dynamic(&self) -> usize {
        self.total_capacity
            .saturating_sub(self.fixed_overhead())
            .saturating_sub(self.used)
    }

    /// 计算当前可用的动态预算（对话历史 + 工具结果）
    ///
    /// 基于"固定部分实际计量 + 动态部分共享池"模式：
    /// 总预算 - 预留缓冲 - 已使用的固定部分 = 动态可用
    pub fn available_dynamic_with_used(&self, fixed_used: usize) -> usize {
        let total = self.total_capacity;
        let reserved = self.buffer;
        if total > reserved + fixed_used {
            total - reserved - fixed_used
        } else {
            0
        }
    }

    /// 获取总预算
    pub fn total(&self) -> usize {
        self.total_capacity
    }

    /// 是否超过压缩阈值
    pub fn needs_compaction(&self, threshold: usize) -> bool {
        self.used > threshold
    }

    /// 是否达到常规压缩阈值（80%，借鉴 jcode `COMPACTION_THRESHOLD`）
    ///
    /// `used > total_capacity * 0.80`
    pub fn is_compaction_threshold_reached(&self) -> bool {
        self.used > compaction_threshold_tokens(self.total_capacity)
    }

    /// 是否达到紧急压缩阈值（95%，借鉴 jcode `CRITICAL_THRESHOLD`）
    ///
    /// `used > total_capacity * 0.95`
    pub fn is_critical_threshold_reached(&self) -> bool {
        self.used > critical_threshold_tokens(self.total_capacity)
    }

    /// 当前使用比例（0.0 - 1.0+）
    pub fn usage_ratio(&self) -> f64 {
        if self.total_capacity == 0 {
            return 1.0;
        }
        self.used as f64 / self.total_capacity as f64
    }

    /// 估算文本的 Token 数量
    ///
    /// 已弃用，请使用 [`crate::token_counter::TokenCounter::count_tokens`] 代替。
    ///
    /// 内部委托给 `TokenCounter::count_tokens`，保持向后兼容。
    #[deprecated(note = "使用 token_counter::TokenCounter::count_tokens 代替")]
    pub fn estimate_tokens(text: &str) -> usize {
        TokenCounter::count_tokens(text)
    }
}
