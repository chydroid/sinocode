// =============================================================================
// CnCoder Core - 上下文管理与 Prompt 构建
// =============================================================================
// 上下文管理是 Agent 质量的核心。本模块负责：
// 1. Token 预算管理：分配和追踪上下文窗口的使用
// 2. Prompt 构建管线：按优先级分层组装 Prompt
// 3. 上下文压缩：当 Token 超限时压缩对话历史
//
// Prompt 构建顺序（优先级从高到低）：
//   1. System Prompt     - 系统指令，定义角色和能力边界
//   2. Sandbox 配置      - 内置沙箱描述模板
//   3. Developer 指令    - 用户自定义的开发者级指令
//   4. 项目指令          - CNCODER.md / CLAUDE.md
//   5. 目录指令          - 按目录层级覆盖的指令
//   6. Skills 元数据     - 已启用 Skills 的索引和描述符
//   7. 活跃规则          - 当前路径匹配的活跃规则
//   8. 对话历史          - 压缩后的对话历史
//   9. 用户消息          - 用户实际输入
// =============================================================================

use crate::error::CoreResult;
use cncoder_models::provider::ModelProvider;
use cncoder_models::types::ChatMessage;
use serde::{Deserialize, Serialize};
use std::path::Path;
use tracing::{debug, info, warn};

// =============================================================================
// 项目指令文件加载
// =============================================================================

/// 读取项目指令文件
///
/// 按优先级尝试多个文件名，对标 Claude Code 的 CLAUDE.md 和 OpenCode 的 AGENTS.md。
/// 加载成功后会将内容嵌入到 System Prompt 中，为 Agent 提供项目级上下文。
pub fn load_project_instructions(project_root: &Path) -> Option<String> {
    // 按优先级尝试多个文件名
    let candidates = [
        "CNCODER.md",
        ".cncoder/CNCODER.md",
        "cncoder.md",
        ".cncoder/instructions.md",
    ];

    for filename in &candidates {
        let path = project_root.join(filename);
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(content) => {
                    info!("加载项目指令文件: {}", path.display());
                    return Some(content.trim().to_string());
                }
                Err(e) => {
                    warn!("无法读取项目指令文件 {}: {}", path.display(), e);
                }
            }
        }
    }
    None
}

// =============================================================================
// Token 预算管理
// =============================================================================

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

    /// 项目指令预算（CNCODER.md）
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
}

impl Default for TokenBudget {
    /// 创建默认的 200K Token 预算
    fn default() -> Self {
        Self {
            total_capacity: 200_000,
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
        }
    }
}

impl TokenBudget {
    /// 创建新的 Token 预算
    pub fn new(total_capacity: usize) -> Self {
        // 按比例分配预算
        let ratio = total_capacity as f64 / 200_000.0;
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

    /// 是否超过压缩阈值
    pub fn needs_compaction(&self, threshold: usize) -> bool {
        self.used > threshold
    }

    /// 估算文本的 Token 数量
    ///
    /// 基于 tiktoken 的经验值进行更精确的估算：
    /// - ASCII 代码: ~3.5 字符/token
    /// - CJK 字符: ~1.5 字符/token
    /// - 其他 Unicode: ~2 字符/token
    ///
    /// 加 15% 安全余量（宁可多估不可少估）
    pub fn estimate_tokens(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }

        let mut ascii_count = 0usize;
        let mut cjk_count = 0usize;
        let mut other_count = 0usize;

        for ch in text.chars() {
            if ch.is_ascii() {
                ascii_count += 1;
            } else if is_cjk_char(ch) {
                cjk_count += 1;
            } else {
                other_count += 1;
            }
        }

        // 基于 tiktoken 的经验值：
        // ASCII 代码: ~3.5 字符/token
        // CJK: ~1.5 字符/token
        // 其他 Unicode: ~2 字符/token
        let ascii_tokens = (ascii_count as f64 / 3.5).ceil() as usize;
        let cjk_tokens = (cjk_count as f64 / 1.5).ceil() as usize;
        let other_tokens = (other_count as f64 / 2.0).ceil() as usize;

        let total = ascii_tokens + cjk_tokens + other_tokens;

        // 加 15% 安全余量（宁可多估不可少估）
        total + (total / 7)
    }
}

/// 判断字符是否为 CJK（中日韩）字符
fn is_cjk_char(ch: char) -> bool {
    matches!(ch,
        '\u{4E00}'..='\u{9FFF}' |   // CJK Unified Ideographs
        '\u{3400}'..='\u{4DBF}' |   // CJK Unified Ideographs Extension A
        '\u{20000}'..='\u{2A6DF}' | // CJK Unified Ideographs Extension B
        '\u{2A700}'..='\u{2B73F}' | // CJK Unified Ideographs Extension C
        '\u{2B740}'..='\u{2B81F}' | // CJK Unified Ideographs Extension D
        '\u{F900}'..='\u{FAFF}' |   // CJK Compatibility Ideographs
        '\u{2F800}'..='\u{2FA1F}' | // CJK Compatibility Ideographs Supplement
        '\u{3000}'..='\u{303F}' |   // CJK Symbols and Punctuation
        '\u{3040}'..='\u{309F}' |   // Hiragana
        '\u{30A0}'..='\u{30FF}' |   // Katakana
        '\u{AC00}'..='\u{D7AF}'     // Hangul Syllables
    )
}

// =============================================================================
// Prompt 构建管线
// =============================================================================

/// Prompt 中的一个消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessage {
    /// 消息角色：system, developer, user, assistant
    pub role: String,

    /// 消息内容
    pub content: String,

    /// 消息来源（用于调试和压缩决策）
    #[serde(skip)]
    pub source: MessageSource,

    /// 优先级（数字越小优先级越高）
    pub priority: u8,
}

/// 消息来源
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MessageSource {
    /// 系统级指令
    #[default]
    System,
    /// 沙箱配置
    Sandbox,
    /// 开发者自定义指令
    Developer,
    /// 项目指令文件（CNCODER.md）
    Project,
    /// 目录级指令
    Directory,
    /// Skills 元数据
    Skills,
    /// 活跃规则
    Rules,
    /// 对话历史
    Conversation,
    /// 用户输入
    User,
    /// 工具调用结果
    ToolResult,
    /// 模型响应
    Assistant,
}

/// Prompt 构建器
///
/// 负责按优先级分层组装 Prompt 消息，确保模型获得最相关、最精简的上下文。
///
/// # 设计原则
/// - 渐进式披露：先索引后细节，按需加载
/// - 优先级排序：更具体、更近的指令覆盖更通用的
/// - 上下文密度最大化：避免冗余信息占用 Token
pub struct PromptBuilder {
    /// 预算管理器
    budget: TokenBudget,

    /// 已构建的消息列表
    messages: Vec<PromptMessage>,

    /// 压缩阈值
    compaction_threshold: usize,

    /// 沙箱配置内容
    sandbox_config: String,

    /// 开发者指令内容
    developer_instructions: String,

    /// 项目指令内容
    project_instructions: String,

    /// 目录指令（目录路径 -> 指令内容）
    directory_instructions: Vec<(String, String)>,

    /// Skills 元数据
    skills_metadata: String,

    /// 活跃规则列表
    active_rules: Vec<String>,
}

impl PromptBuilder {
    /// 创建新的 Prompt 构建器
    pub fn new(budget: TokenBudget, compaction_threshold: usize) -> Self {
        Self {
            budget,
            messages: Vec::new(),
            compaction_threshold,
            sandbox_config: String::new(),
            developer_instructions: String::new(),
            project_instructions: String::new(),
            directory_instructions: Vec::new(),
            skills_metadata: String::new(),
            active_rules: Vec::new(),
        }
    }

    /// 获取当前 Token 使用量
    pub fn token_usage(&self) -> usize {
        self.budget.used
    }

    /// 获取预算引用
    pub fn budget(&self) -> &TokenBudget {
        &self.budget
    }

    /// 添加系统 Prompt
    ///
    /// 系统 Prompt 定义 Agent 的角色、能力边界、安全约束。
    /// 这是最高优先级的消息，始终位于 Prompt 最前端。
    pub fn add_system_prompt(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        if tokens > self.budget.system_prompt {
            warn!(
                "系统 Prompt 超出预算: {} > {} tokens",
                tokens, self.budget.system_prompt
            );
        }
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "system".to_string(),
            content,
            source: MessageSource::System,
            priority: 1,
        });
        debug!("添加系统 Prompt: {} tokens", tokens);
        Ok(())
    }

    /// 添加沙箱配置
    pub fn add_sandbox_config(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.sandbox_config = content;
        self.messages.push(PromptMessage {
            role: "developer".to_string(),
            content: self.sandbox_config.clone(),
            source: MessageSource::Sandbox,
            priority: 2,
        });
        Ok(())
    }

    /// 添加开发者指令
    pub fn add_developer_instructions(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.developer_instructions = content;
        self.messages.push(PromptMessage {
            role: "developer".to_string(),
            content: self.developer_instructions.clone(),
            source: MessageSource::Developer,
            priority: 3,
        });
        Ok(())
    }

    /// 添加项目指令（CNCODER.md / CLAUDE.md）
    pub fn add_project_instructions(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        if tokens > self.budget.project_instructions {
            warn!(
                "项目指令建议控制在 {} tokens 以内，当前: {} tokens",
                self.budget.project_instructions, tokens
            );
        }
        self.budget.used += tokens;
        self.project_instructions = content;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content: self.project_instructions.clone(),
            source: MessageSource::Project,
            priority: 4,
        });
        Ok(())
    }

    /// 添加目录级指令
    ///
    /// 目录级指令按路径从 Git 根目录到 cwd 逐层覆盖，
    /// 越接近 cwd 的指令优先级越高。
    pub fn add_directory_instructions(&mut self, content: String, _depth: usize) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        // 使用占位目录名，实际调用时可扩展
        self.directory_instructions.push((".".to_string(), content.clone()));
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::Directory,
            priority: 5,
        });
        Ok(())
    }

    /// 添加 Skills 元数据
    ///
    /// 仅注入 Skills 的描述符和索引，不包含完整内容。
    /// 完整内容由模型按需加载（渐进式披露）。
    pub fn add_skills_metadata(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.skills_metadata = content;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content: self.skills_metadata.clone(),
            source: MessageSource::Skills,
            priority: 6,
        });
        Ok(())
    }

    /// 添加活跃规则
    pub fn add_rules(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.active_rules.push(content.clone());
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::Rules,
            priority: 7,
        });
        Ok(())
    }

    /// 添加对话历史
    pub fn add_conversation(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::Conversation,
            priority: 8,
        });
        Ok(())
    }

    /// 添加用户消息
    pub fn add_user_message(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content,
            source: MessageSource::User,
            priority: 9,
        });
        Ok(())
    }

    /// 添加工具结果
    pub fn add_tool_result(&mut self, content: String) -> CoreResult<()> {
        // 工具结果可能很大，需要截断
        let truncated = if TokenBudget::estimate_tokens(&content) > self.budget.tool_results {
            warn!("工具结果过大，进行截断");
            let max_chars = self.budget.tool_results * 4;
            format!("{}... [已截断]", &content[..content.char_indices().nth(max_chars).map(|(i, _)| i).unwrap_or(content.len())])
        } else {
            content
        };
        let tokens = TokenBudget::estimate_tokens(&truncated);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "user".to_string(),
            content: truncated,
            source: MessageSource::ToolResult,
            priority: 10,
        });
        Ok(())
    }

    /// 添加模型响应
    pub fn add_assistant_message(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenBudget::estimate_tokens(&content);
        self.budget.used += tokens;
        self.messages.push(PromptMessage {
            role: "assistant".to_string(),
            content,
            source: MessageSource::Assistant,
            priority: 10,
        });
        Ok(())
    }

    /// 按优先级排序并构建最终的 Prompt 消息数组
    ///
    /// 消息按优先级从小到大排序，确保系统指令在最前，
    /// 用户消息在最后，中间按优先级排列。
    pub fn build(&self) -> Vec<PromptMessage> {
        let mut sorted = self.messages.clone();
        sorted.sort_by_key(|m| m.priority);
        sorted
    }

    /// 按分层顺序构建系统提示词
    ///
    /// 将系统核心指令、沙箱配置、开发者指令、项目指令、目录指令、
    /// Skills 元数据和活跃规则按优先级顺序组装为单个系统提示词字符串。
    pub fn build_system_message(&self) -> String {
        let mut parts = Vec::new();

        // 系统核心指令
        for msg in &self.messages {
            if msg.role == "system" {
                parts.push(msg.content.clone());
            }
        }

        // 沙箱配置
        if !self.sandbox_config.is_empty() {
            parts.push(format!("--- 沙箱配置 ---\n{}", self.sandbox_config));
        }

        // 开发者指令
        if !self.developer_instructions.is_empty() {
            parts.push(format!("--- 开发者指令 ---\n{}", self.developer_instructions));
        }

        // 项目指令
        if !self.project_instructions.is_empty() {
            parts.push(format!("--- 项目指令 ---\n{}", self.project_instructions));
        }

        // 目录指令
        for (dir, instructions) in &self.directory_instructions {
            parts.push(format!("--- 目录指令 ({}) ---\n{}", dir, instructions));
        }

        // Skills 元数据
        if !self.skills_metadata.is_empty() {
            parts.push(format!("--- 已启用 Skills ---\n{}", self.skills_metadata));
        }

        // 活跃规则
        for rule in &self.active_rules {
            parts.push(rule.clone());
        }

        parts.join("\n\n")
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.budget.needs_compaction(self.compaction_threshold)
    }

    /// 重置构建器（清空所有消息，保留预算）
    pub fn reset(&mut self) {
        self.messages.clear();
        self.budget.used = 0;
        self.sandbox_config.clear();
        self.developer_instructions.clear();
        self.project_instructions.clear();
        self.directory_instructions.clear();
        self.skills_metadata.clear();
        self.active_rules.clear();
    }

    /// 获取当前消息数量
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }
}

// =============================================================================
// 上下文管理器
// =============================================================================

/// 上下文管理器
///
/// 负责管理整个会话的上下文状态，包括：
/// - Prompt 构建
/// - Token 预算追踪
/// - 上下文压缩触发
/// - 提示词缓存管理
/// - 自动压缩（当上下文使用达到阈值时）
pub struct ContextManager {
    /// Prompt 构建器
    builder: PromptBuilder,

    /// 压缩后的对话摘要
    pub compacted_summary: Option<String>,

    /// 压缩次数
    pub compaction_count: usize,

    /// 自动压缩阈值（0.0-1.0，默认 0.92）
    auto_compact_threshold: f64,
}

/// 压缩结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionResult {
    /// 压缩前的 Token 数
    pub tokens_before: usize,
    /// 压缩后的 Token 数
    pub tokens_after: usize,
    /// 节省的 Token 数
    pub tokens_saved: usize,
    /// 保存到长期记忆的信息
    pub saved_to_memory: Vec<String>,
    /// 压缩的对话轮数
    pub rounds_compacted: usize,
}

impl ContextManager {
    /// 创建新的上下文管理器
    pub fn new(budget: TokenBudget, compaction_threshold: usize) -> Self {
        Self {
            builder: PromptBuilder::new(budget, compaction_threshold),
            compacted_summary: None,
            compaction_count: 0,
            auto_compact_threshold: 0.92,
        }
    }

    /// 创建带自定义自动压缩阈值的上下文管理器
    pub fn with_auto_compact_threshold(
        budget: TokenBudget,
        compaction_threshold: usize,
        auto_compact_threshold: f64,
    ) -> Self {
        Self {
            builder: PromptBuilder::new(budget, compaction_threshold),
            compacted_summary: None,
            compaction_count: 0,
            auto_compact_threshold: auto_compact_threshold.clamp(0.5, 0.99),
        }
    }

    /// 获取 Prompt 构建器的可变引用
    pub fn builder_mut(&mut self) -> &mut PromptBuilder {
        &mut self.builder
    }

    /// 获取 Prompt 构建器的只读引用
    pub fn builder(&self) -> &PromptBuilder {
        &self.builder
    }

    /// 获取 Token 使用量
    pub fn token_usage(&self) -> usize {
        self.builder.token_usage()
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.builder.needs_compaction()
    }

    /// 执行上下文压缩
    ///
    /// 压缩策略（分层压缩）：
    /// 1. 保留层：系统消息、最近的 N 条消息（默认 4 条）
    /// 2. 压缩层：中间的对话历史压缩为结构化摘要
    /// 3. 丢弃层：工具调用细节（保留结果摘要）
    ///
    /// 摘要格式：
    /// ```text
    /// [上下文摘要 - 压缩 #{n}]
    /// ## 已完成操作
    /// - 读取了 src/main.rs，发现入口函数
    /// - 修改了 src/lib.rs，添加了新模块
    /// ## 关键决策
    /// - 选择使用 tokio 异步运行时
    /// ## 当前状态
    /// - 正在实现用户认证模块
    /// ```
    pub fn compact(&mut self, messages: &[ChatMessage]) -> Vec<ChatMessage> {
        self.compaction_count += 1;
        debug!("执行上下文压缩 (第 {} 次), 输入消息数: {}", self.compaction_count, messages.len());

        // 1. 分离系统消息和对话消息
        let mut system_messages: Vec<ChatMessage> = Vec::new();
        let mut conversation_messages: Vec<ChatMessage> = Vec::new();

        for msg in messages {
            if msg.role == "system" {
                system_messages.push(msg.clone());
            } else {
                conversation_messages.push(msg.clone());
            }
        }

        // 如果对话消息很少，无需压缩
        let keep_recent = 4; // 保留最近 4 条消息（约 2 轮对话）
        if conversation_messages.len() <= keep_recent {
            debug!("对话消息数 <= {}, 无需压缩", keep_recent);
            let mut result = system_messages;
            result.extend(conversation_messages);
            return result;
        }

        // 2. 分割：保留最近 N 条，中间部分压缩
        let split_point = conversation_messages.len().saturating_sub(keep_recent);
        let to_compress = &conversation_messages[..split_point];
        let recent = &conversation_messages[split_point..];

        // 3. 对中间消息生成结构化摘要
        let summary = self.generate_summary(to_compress);
        self.compacted_summary = Some(summary.clone());

        debug!(
            "压缩完成: {} 条中间消息 -> 摘要, 保留 {} 条最近消息",
            to_compress.len(),
            recent.len()
        );

        // 4. 组装压缩后的消息列表
        let mut result = system_messages;

        // 将摘要作为系统消息插入
        result.push(ChatMessage::system(summary));

        // 追加最近的消息
        result.extend(recent.iter().cloned());

        result
    }

    /// 对中间消息生成结构化摘要
    ///
    /// 按角色分类提取关键信息：
    /// - assistant 消息：提取操作描述（"读取了"、"修改了"、"创建了"等动词开头的句子）
    /// - tool 消息：提取工具名和结果摘要（截断到 200 字符）
    /// - user 消息：保留完整内容（用户指令很重要）
    fn generate_summary(&self, messages: &[ChatMessage]) -> String {
        let mut actions: Vec<String> = Vec::new();      // 已完成操作
        let mut decisions: Vec<String> = Vec::new();     // 关键决策
        let mut tool_summaries: Vec<String> = Vec::new(); // 工具调用摘要
        let mut user_intents: Vec<String> = Vec::new();   // 用户意图

        for msg in messages {
            match msg.role.as_str() {
                "assistant" => {
                    // 提取操作描述和关键决策
                    let extracted = extract_assistant_info(&msg.content);
                    actions.extend(extracted.actions);
                    decisions.extend(extracted.decisions);
                }
                "tool" => {
                    // 提取工具名和结果摘要
                    let tool_name = msg.name.as_deref().unwrap_or("未知工具");
                    let summary = truncate_str(&msg.content, 200);
                    tool_summaries.push(format!("{}: {}", tool_name, summary));
                }
                "user" => {
                    // 用户指令完整保留
                    user_intents.push(msg.content.clone());
                }
                _ => {}
            }
        }

        // 构建结构化摘要文本
        let mut parts = Vec::new();
        parts.push(format!("[上下文摘要 - 压缩 #{}]", self.compaction_count));

        if !actions.is_empty() {
            parts.push("## 已完成操作".to_string());
            for action in &actions {
                parts.push(format!("- {}", action));
            }
        }

        if !decisions.is_empty() {
            parts.push("## 关键决策".to_string());
            for decision in &decisions {
                parts.push(format!("- {}", decision));
            }
        }

        if !tool_summaries.is_empty() {
            parts.push("## 工具调用摘要".to_string());
            for summary in &tool_summaries {
                parts.push(format!("- {}", summary));
            }
        }

        if !user_intents.is_empty() {
            parts.push("## 用户指令".to_string());
            for intent in &user_intents {
                parts.push(format!("- {}", intent));
            }
        }

        parts.join("\n")
    }

    /// 检查是否需要自动压缩
    ///
    /// 当上下文使用达到阈值（默认 92%）时返回 true
    pub fn should_auto_compact(&self) -> bool {
        let budget = self.builder.budget();
        let usage_ratio = budget.used as f64 / budget.total_capacity as f64;
        usage_ratio >= self.auto_compact_threshold
    }

    /// 获取当前 Token 使用比率
    pub fn usage_ratio(&self) -> f64 {
        let budget = self.builder.budget();
        budget.used as f64 / budget.total_capacity as f64
    }

    /// 获取自动压缩阈值
    pub fn auto_compact_threshold(&self) -> f64 {
        self.auto_compact_threshold
    }

    /// 设置自动压缩阈值
    pub fn set_auto_compact_threshold(&mut self, threshold: f64) {
        self.auto_compact_threshold = threshold.clamp(0.5, 0.99);
    }

    /// 获取当前 Token 数（估算）
    pub fn current_tokens(&self) -> usize {
        self.builder.token_usage()
    }

    /// 执行自动压缩
    ///
    /// 1. 保存重要信息到长期记忆
    /// 2. 压缩对话历史
    /// 3. 更新 builder 内部状态
    /// 4. 返回压缩后的消息列表和压缩结果
    pub fn auto_compact(&mut self, messages: &[ChatMessage]) -> (Vec<ChatMessage>, CompactionResult) {
        let tokens_before = self.current_tokens();
        let messages_before = messages.len();

        // 提取需要保存到长期记忆的重要信息
        let mut saved_to_memory = Vec::new();
        for msg in messages {
            if msg.role == "assistant" {
                let extracted = extract_assistant_info(&msg.content);
                for decision in extracted.decisions {
                    saved_to_memory.push(decision);
                }
            }
        }

        // 执行压缩
        let compressed = self.compact(messages);

        // 更新 builder 状态：清空旧消息，添加压缩后的消息
        self.builder.messages.clear();
        self.builder.budget.used = 0;

        // 添加压缩后的摘要作为系统消息
        if let Some(ref summary) = self.compacted_summary {
            let summary_tokens = TokenBudget::estimate_tokens(summary);
            self.builder.budget.used += summary_tokens;
            self.builder.messages.push(PromptMessage {
                role: "system".to_string(),
                content: format!("[压缩的对话摘要]\n{}", summary),
                source: MessageSource::System,
                priority: 1,
            });
        }

        // 保留最近的消息
        let recent_count = compressed.len().min(4);
        for msg in compressed.iter().rev().take(recent_count).rev() {
            let tokens = TokenBudget::estimate_tokens(&msg.content);
            self.builder.budget.used += tokens;
            let source = match msg.role.as_str() {
                "system" => MessageSource::System,
                "user" => MessageSource::User,
                "assistant" => MessageSource::Assistant,
                "tool" => MessageSource::ToolResult,
                _ => MessageSource::Conversation,
            };
            self.builder.messages.push(PromptMessage {
                role: msg.role.clone(),
                content: msg.content.clone(),
                source,
                priority: 8,
            });
        }

        let tokens_after = self.current_tokens();

        // 计算压缩的对话轮数（非系统消息）
        let rounds_compacted = messages_before.saturating_sub(
            compressed.iter().filter(|m| m.role != "system").count()
        );

        let result = CompactionResult {
            tokens_before,
            tokens_after,
            tokens_saved: tokens_before.saturating_sub(tokens_after),
            saved_to_memory,
            rounds_compacted,
        };

        (compressed, result)
    }

    /// 获取压缩后的消息列表（从 builder 中获取）
    pub fn compacted_messages(&self) -> Vec<ChatMessage> {
        self.builder
            .messages
            .iter()
            .map(|pm| ChatMessage {
                role: pm.role.clone(),
                content: pm.content.clone(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
            })
            .collect()
    }

    /// 重置上下文管理器
    pub fn reset(&mut self) {
        self.builder.reset();
        self.compacted_summary = None;
        self.compaction_count = 0;
    }

    /// 使用 LLM 生成压缩摘要
    ///
    /// 参考 Claude Code 的上下文压缩：使用 LLM 摘要替代关键词匹配，
    /// 保留更多语义信息。如果模型不可用则降级到关键词压缩。
    pub async fn compact_with_llm(
        &mut self,
        provider: &dyn ModelProvider,
    ) -> CoreResult<()> {
        // 先克隆消息列表，避免借用冲突
        let messages_clone: Vec<PromptMessage> = self.builder.messages.clone();
        let messages = &messages_clone;

        // 过滤出对话消息
        let conversation: Vec<&PromptMessage> = messages
            .iter()
            .filter(|m| matches!(m.source, MessageSource::Conversation | MessageSource::User | MessageSource::Assistant | MessageSource::ToolResult))
            .collect();

        if conversation.is_empty() {
            // 没有对话消息，使用普通压缩
            return Ok(());
        }

        // 构建压缩提示词
        let conversation_text = conversation
            .iter()
            .map(|m| format!("{}: {}", m.role, m.content.chars().take(300).collect::<String>()))
            .collect::<Vec<_>>()
            .join("\n");

        let compact_prompt = format!(
            "请将以下对话压缩为一个简洁的摘要，保留以下关键信息：\n\
             1. 讨论的主要话题和目标\n\
             2. 已做出的重要决策及原因\n\
             3. 已完成的工作\n\
             4. 未完成的任务和下一步\n\
             5. 重要的技术细节（如 API 名称、配置值等）\n\n\
             对话内容:\n{}",
            conversation_text
        );

        let request = cncoder_models::types::ChatRequest::new(
            provider.default_model(),
            vec![ChatMessage::user(compact_prompt)],
        );

        match provider.chat(request).await {
            Ok(response) => {
                if let Some(choice) = response.choices.into_iter().next() {
                    let summary = choice.message.content;

                    // 保存系统消息
                    let system_messages: Vec<PromptMessage> = messages
                        .iter()
                        .filter(|m| m.source == MessageSource::System)
                        .cloned()
                        .collect();

                    // 保留最近几条消息
                    let recent_count = 4usize;
                    let recent: Vec<PromptMessage> = messages
                        .iter()
                        .rev()
                        .filter(|m| m.source != MessageSource::System)
                        .take(recent_count)
                        .cloned()
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();

                    let messages_len_before = messages.len();

                    // 用摘要替换历史消息
                    self.builder.messages.clear();
                    self.builder.budget.used = 0;

                    // 恢复系统消息
                    for msg in &system_messages {
                        let tokens = TokenBudget::estimate_tokens(&msg.content);
                        self.builder.budget.used += tokens;
                        self.builder.messages.push(msg.clone());
                    }

                    // 插入摘要
                    let summary_tokens = TokenBudget::estimate_tokens(&summary);
                    self.builder.budget.used += summary_tokens;
                    self.builder.messages.push(PromptMessage {
                        role: "system".to_string(),
                        content: format!("[会话摘要]\n{}", summary),
                        source: MessageSource::System,
                        priority: 1,
                    });

                    // 追加最近消息
                    for msg in &recent {
                        let tokens = TokenBudget::estimate_tokens(&msg.content);
                        self.builder.budget.used += tokens;
                        self.builder.messages.push(msg.clone());
                    }

                    self.compaction_count += 1;
                    self.compacted_summary = Some(summary);

                    debug!(
                        "LLM 压缩完成 (第 {} 次), 消息数: {} → {}",
                        self.compaction_count,
                        messages_len_before,
                        self.builder.messages.len()
                    );
                }
                Ok(())
            }
            Err(_) => {
                // 降级到关键词压缩
                debug!("LLM 压缩失败，降级到关键词压缩");
                // 使用 compact 方法作为降级方案
                let compressed = self.compact(
                    &messages
                        .iter()
                        .map(|m| ChatMessage {
                            role: m.role.clone(),
                            content: m.content.clone(),
                            tool_calls: None,
                            tool_call_id: None,
                            name: None,
                        })
                        .collect::<Vec<_>>(),
                );

                // 更新 builder
                self.builder.messages.clear();
                self.builder.budget.used = 0;
                for msg in &compressed {
                    let tokens = TokenBudget::estimate_tokens(&msg.content);
                    self.builder.budget.used += tokens;
                    let source = match msg.role.as_str() {
                        "system" => MessageSource::System,
                        "user" => MessageSource::User,
                        "assistant" => MessageSource::Assistant,
                        "tool" => MessageSource::ToolResult,
                        _ => MessageSource::Conversation,
                    };
                    self.builder.messages.push(PromptMessage {
                        role: msg.role.clone(),
                        content: msg.content.clone(),
                        source,
                        priority: 8,
                    });
                }

                Ok(())
            }
        }
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 从 assistant 消息中提取的信息
struct AssistantExtract {
    /// 已完成操作（动词开头的句子）
    actions: Vec<String>,
    /// 关键决策（选择、决定类句子）
    decisions: Vec<String>,
}

/// 从 assistant 消息内容中提取操作描述和关键决策
///
/// 识别中文和英文的操作动词，将句子分类为"操作"或"决策"
fn extract_assistant_info(content: &str) -> AssistantExtract {
    let mut actions = Vec::new();
    let mut decisions = Vec::new();

    // 操作动词（中文）：表示已完成的动作
    let action_verbs = [
        "读取了", "修改了", "创建了", "删除了", "添加了", "更新了", "修复了",
        "实现了", "重构了", "移动了", "重命名了", "安装了", "卸载了",
        "运行了", "测试了", "编译了", "部署了", "配置了", "初始化了",
        "写入了", "查看了", "分析了", "检查了", "验证了", "搜索了",
        "替换了", "插入", "追加",
    ];

    // 决策动词（中文）：表示选择和决定
    let decision_verbs = [
        "选择", "决定", "采用", "使用", "优先", "推荐",
        "Choose", "Decided", "Selected", "Opted",
    ];

    // 英文操作动词
    let action_verbs_en = [
        "Read", "Modified", "Created", "Deleted", "Added", "Updated", "Fixed",
        "Implemented", "Refactored", "Moved", "Renamed", "Installed",
        "Ran", "Tested", "Built", "Deployed", "Configured", "Wrote",
        "Analyzed", "Checked", "Verified", "Searched", "Replaced",
    ];

    // 按行处理内容
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // 检查是否为操作描述
        let is_action = action_verbs.iter().any(|v| trimmed.starts_with(v))
            || action_verbs_en.iter().any(|v| {
                trimmed.starts_with(v)
                    || trimmed.starts_with(&format!("- {}", v))
                    || trimmed.starts_with(&format!("* {}", v))
            });

        // 检查是否为决策描述
        let is_decision = decision_verbs.iter().any(|v| trimmed.starts_with(v))
            || decision_verbs.iter().any(|v| {
                trimmed.starts_with(&format!("- {}", v))
                    || trimmed.starts_with(&format!("* {}", v))
            });

        if is_action {
            // 清理前缀标记
            let cleaned = trimmed
                .trim_start_matches("- ")
                .trim_start_matches("* ")
                .trim_start_matches("1. ")
                .trim_start_matches("2. ")
                .to_string();
            actions.push(cleaned);
        } else if is_decision {
            let cleaned = trimmed
                .trim_start_matches("- ")
                .trim_start_matches("* ")
                .to_string();
            decisions.push(cleaned);
        }
    }

    // 如果没有提取到任何结构化信息，将内容截断作为操作记录
    if actions.is_empty() && decisions.is_empty() && !content.trim().is_empty() {
        actions.push(truncate_str(content.trim(), 200));
    }

    AssistantExtract { actions, decisions }
}

/// 将字符串截断到指定字符数
fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use cncoder_models::types::ChatMessage;

    #[test]
    fn test_token_budget_default() {
        let budget = TokenBudget::default();
        assert_eq!(budget.total_capacity, 200_000);
        assert!(budget.fixed_overhead() > 0);
        assert!(budget.available_dynamic() > 0);
    }

    #[test]
    fn test_token_estimation() {
        let text = "Hello, 你好！这是一个测试。";
        let tokens = TokenBudget::estimate_tokens(text);
        // 粗略估算：字符数 / 4
        assert!(tokens > 0);
    }

    #[test]
    fn test_prompt_builder_add_system() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 150_000);

        builder
            .add_system_prompt("You are a helpful assistant.".to_string())
            .unwrap();
        assert_eq!(builder.message_count(), 1);
        assert!(builder.token_usage() > 0);
    }

    #[test]
    fn test_prompt_builder_ordering() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 150_000);

        // 按任意顺序添加
        builder
            .add_user_message("用户消息".to_string())
            .unwrap();
        builder
            .add_system_prompt("系统指令".to_string())
            .unwrap();
        builder
            .add_project_instructions("项目指令".to_string())
            .unwrap();

        // build() 应该按优先级排序
        let messages = builder.build();
        assert_eq!(messages[0].source, MessageSource::System);
        assert_eq!(messages[1].source, MessageSource::Project);
        assert_eq!(messages[2].source, MessageSource::User);
    }

    #[test]
    fn test_needs_compaction() {
        let budget = TokenBudget::default();
        let mut builder = PromptBuilder::new(budget, 100);

        // 添加大量内容触发压缩
        let large_text = "a".repeat(1000);
        builder.add_user_message(large_text).unwrap();
        assert!(builder.needs_compaction());
    }

    // =========================================================================
    // 上下文压缩测试
    // =========================================================================

    #[test]
    fn test_compact_preserves_system_messages() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！有什么可以帮助你的？"),
            ChatMessage::user("帮我写代码"),
            ChatMessage::assistant("好的，我来帮你"),
            ChatMessage::user("继续"),
        ];

        let result = ctx.compact(&messages);

        // 系统消息应该保留
        assert!(result.iter().any(|m| m.role == "system" && m.content == "系统指令"));
        assert_eq!(ctx.compaction_count, 1);
    }

    #[test]
    fn test_compact_preserves_recent_messages() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("第一条"),
            ChatMessage::assistant("回复1"),
            ChatMessage::user("第二条"),
            ChatMessage::assistant("回复2"),
            ChatMessage::user("第三条"),
            ChatMessage::assistant("回复3"),
            ChatMessage::user("第四条"),
            ChatMessage::assistant("回复4"),
            ChatMessage::user("最近的用户消息"),
            ChatMessage::assistant("最近的助手回复"),
        ];

        let result = ctx.compact(&messages);

        // 最近 4 条消息应该原样保留
        assert!(result.iter().any(|m| m.content == "最近的用户消息"));
        assert!(result.iter().any(|m| m.content == "最近的助手回复"));

        // 应该有摘要消息
        assert!(result.iter().any(|m| m.content.contains("[上下文摘要")));
    }

    #[test]
    fn test_compact_no_compress_when_few_messages() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ];

        let result = ctx.compact(&messages);

        // 消息少，不应生成摘要
        assert!(!result.iter().any(|m| m.content.contains("[上下文摘要")));
        // 原始消息应全部保留
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn test_compact_extracts_actions() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("帮我读文件"),
            ChatMessage::assistant("读取了 src/main.rs，发现入口函数\n修改了 src/lib.rs，添加了新模块"),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读一个"),
            ChatMessage::assistant("读取了 config.toml"),
            ChatMessage::user("完成"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let result = ctx.compact(&messages);

        // 摘要中应包含操作信息
        let summary_msg = result.iter().find(|m| m.content.contains("[上下文摘要"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;
        assert!(summary.contains("已完成操作"));
    }

    #[test]
    fn test_compact_extracts_tool_summaries() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let mut tool_msg = ChatMessage::tool_result("call_1", "这是工具返回的很长很长的结果内容");
        tool_msg.name = Some("read_file".to_string());

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("读文件"),
            ChatMessage::assistant("我来读取文件"),
            tool_msg,
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("继续2"),
            ChatMessage::assistant("好的"),
        ];

        let result = ctx.compact(&messages);

        // 摘要中应包含工具调用摘要
        let summary_msg = result.iter().find(|m| m.content.contains("[上下文摘要"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;
        assert!(summary.contains("工具调用摘要"));
        assert!(summary.contains("read_file"));
    }

    #[test]
    fn test_extract_assistant_info_chinese() {
        let info = extract_assistant_info("读取了 src/main.rs\n修改了 src/lib.rs\n选择使用 tokio");
        assert!(info.actions.iter().any(|a| a.contains("读取了")));
        assert!(info.actions.iter().any(|a| a.contains("修改了")));
        assert!(info.decisions.iter().any(|d| d.contains("选择")));
    }

    #[test]
    fn test_extract_assistant_info_english() {
        let info = extract_assistant_info("Read the file\n- Modified the config\nDecided to use async");
        assert!(info.actions.iter().any(|a| a.contains("Read")));
        assert!(info.actions.iter().any(|a| a.contains("Modified")));
        assert!(info.decisions.iter().any(|d| d.contains("Decided")));
    }

    #[test]
    fn test_extract_assistant_info_fallback() {
        // 没有匹配动词时，整段内容截断作为操作
        let info = extract_assistant_info("这是一段普通文本，没有操作动词");
        assert_eq!(info.actions.len(), 1);
        assert!(info.decisions.is_empty());
    }

    #[test]
    fn test_truncate_str() {
        assert_eq!(truncate_str("hello", 10), "hello");
        assert_eq!(truncate_str("hello world", 5), "hello...");
        // 中文字符
        let long_chinese = "你好世界这是一段很长的中文文本";
        let result = truncate_str(long_chinese, 5);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_compact_summary_structure() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("帮我读文件"),
            ChatMessage::assistant("读取了 src/main.rs"),
            ChatMessage::user("选择 tokio"),
            ChatMessage::assistant("选择使用 tokio 异步运行时"),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let result = ctx.compact(&messages);

        let summary_msg = result.iter().find(|m| m.content.contains("[上下文摘要"));
        assert!(summary_msg.is_some());
        let summary = &summary_msg.unwrap().content;

        // 摘要应包含压缩编号
        assert!(summary.contains("压缩 #1"));
        // 摘要应包含操作和决策分类
        assert!(summary.contains("## 已完成操作") || summary.contains("## 关键决策") || summary.contains("## 用户指令"));
    }

    // =========================================================================
    // 自动压缩测试
    // =========================================================================

    #[test]
    fn test_should_auto_compact() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::with_auto_compact_threshold(budget, 150_000, 0.5);

        // 初始状态不应触发
        assert!(!ctx.should_auto_compact());

        // 添加大量内容触发（200K 字符 ≈ 50K tokens，超过 50% 的 200K）
        let large_text = "a".repeat(400_000);
        ctx.builder_mut().add_user_message(large_text).unwrap();
        assert!(ctx.should_auto_compact());
    }

    #[test]
    fn test_auto_compact_threshold_default() {
        let budget = TokenBudget::default();
        let ctx = ContextManager::new(budget, 150_000);
        assert!((ctx.auto_compact_threshold() - 0.92).abs() < f64::EPSILON);
    }

    #[test]
    fn test_set_auto_compact_threshold() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);
        ctx.set_auto_compact_threshold(0.85);
        assert!((ctx.auto_compact_threshold() - 0.85).abs() < f64::EPSILON);

        // 阈值应在 0.5-0.99 范围内
        ctx.set_auto_compact_threshold(0.1);
        assert!((ctx.auto_compact_threshold() - 0.5).abs() < f64::EPSILON);

        ctx.set_auto_compact_threshold(1.5);
        assert!((ctx.auto_compact_threshold() - 0.99).abs() < f64::EPSILON);
    }

    #[test]
    fn test_auto_compact_result() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        let messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("帮我读文件"),
            ChatMessage::assistant("读取了 src/main.rs"),
            ChatMessage::user("选择 tokio"),
            ChatMessage::assistant("选择使用 tokio 异步运行时"),
            ChatMessage::user("继续"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("再读"),
            ChatMessage::assistant("好的"),
            ChatMessage::user("结束"),
        ];

        let (compressed, result) = ctx.auto_compact(&messages);

        // 压缩结果应有数据
        assert!(result.rounds_compacted > 0);
        // 应提取到决策信息
        assert!(!result.saved_to_memory.is_empty());
        // 压缩后的消息数应少于原始
        assert!(compressed.len() < messages.len());
    }

    #[test]
    fn test_usage_ratio() {
        let budget = TokenBudget::default();
        let ctx = ContextManager::new(budget, 150_000);
        // 初始使用率应接近 0
        assert!(ctx.usage_ratio() < 0.01);
    }

    #[test]
    fn test_token_budget_for_model_200k() {
        let budget = TokenBudget::for_model(200_000);
        assert_eq!(budget.total_capacity, 200_000);
        assert!(budget.system_prompt > 0);
        assert!(budget.conversation_history > 0);
        assert!(budget.file_content > 0);
        assert!(budget.buffer > 0);
    }

    #[test]
    fn test_token_budget_for_model_1m() {
        let budget = TokenBudget::for_model(1_000_000);
        assert_eq!(budget.total_capacity, 1_000_000);
        // 1M 上下文窗口应该有更大的动态空间
        assert!(budget.conversation_history > 100_000);
        assert!(budget.file_content > 200_000);
        assert!(budget.buffer > 400_000);
    }

    // =========================================================================
    // 项目指令文件加载测试
    // =========================================================================

    #[test]
    fn test_load_project_instructions_not_found() {
        // 在临时目录中不应该找到 CNCODER.md
        let tmp = std::env::temp_dir();
        let result = load_project_instructions(&tmp);
        assert!(result.is_none());
    }

    #[test]
    fn test_load_project_instructions_found() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("cncoder_test_instructions");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建测试用的 CNCODER.md
        let file_path = tmp.join("CNCODER.md");
        let mut file = std::fs::File::create(&file_path).unwrap();
        writeln!(file, "# 项目指令\n\n这是一个测试项目。\n").unwrap();

        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), "# 项目指令\n\n这是一个测试项目。");

        // 清理
        let _ = std::fs::remove_file(&file_path);
        let _ = std::fs::remove_dir(&tmp);
    }

    #[test]
    fn test_load_project_instructions_priority() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("cncoder_test_priority");
        let _ = std::fs::create_dir_all(&tmp);

        // 创建 cncoder.md（低优先级）
        let lower_file = tmp.join("cncoder.md");
        let mut file = std::fs::File::create(&lower_file).unwrap();
        writeln!(file, "lower priority").unwrap();

        // 创建 CNCODER.md（高优先级）
        let higher_file = tmp.join("CNCODER.md");
        let mut file2 = std::fs::File::create(&higher_file).unwrap();
        writeln!(file2, "higher priority").unwrap();

        // 应该返回高优先级文件的内容
        let result = load_project_instructions(&tmp);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), "higher priority");

        // 清理
        let _ = std::fs::remove_file(&lower_file);
        let _ = std::fs::remove_file(&higher_file);
        let _ = std::fs::remove_dir(&tmp);
    }
}