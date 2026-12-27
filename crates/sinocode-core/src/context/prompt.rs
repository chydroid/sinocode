// =============================================================================
// SinoCode Core - 上下文：Prompt 构建管线与默认提示词
// =============================================================================

use super::prompt_sections::{
    DEFAULT_SYSTEM_PROMPT, PROJECT_INSTRUCTIONS_PREAMBLE, SUBAGENT_PARALLEL_SECTION,
};
use super::*;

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
    /// 项目指令文件（SINOCODE.md）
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
    pub(super) budget: TokenBudget,

    /// 已构建的消息列表
    pub(super) messages: Vec<PromptMessage>,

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

    /// 项目目录（用于检测技术栈）
    project_dir: Option<PathBuf>,

    /// 工具使用指南段落（Pi 式 promptSnippet + promptGuidelines 汇总，注入 Tier1）
    tools_prompt_section: String,

    /// 本会话实际可用的工具名集合（含延迟池）
    ///
    /// `None` 表示宿主未注入（未知），此时保持既有行为：所有条件段落照常注入。
    /// 注入后，提示词里依赖特定工具的段落（如 `## 子代理并行`）按实际能力裁剪。
    available_tools: Option<std::collections::HashSet<String>>,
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
            project_dir: None,
            tools_prompt_section: String::new(),
            available_tools: None,
        }
    }

    /// 设置项目目录
    pub fn set_project_dir(&mut self, dir: PathBuf) {
        self.project_dir = Some(dir);
    }

    /// 设置工具使用指南段落（Pi 式 promptSnippet + promptGuidelines 汇总）
    ///
    /// 注入 Tier1 静态前缀，会话期间不变。由 ToolRegistry::system_prompt_section() 生成。
    /// 空字符串时不注入，对模型无影响。
    pub fn set_tools_prompt_section(&mut self, section: String) {
        self.tools_prompt_section = section;
    }

    /// 取回当前工具使用指南段落（v1.0.477：MCP/延迟目录变化后判断是否需要重建）
    pub fn tools_prompt_section(&self) -> &str {
        &self.tools_prompt_section
    }

    /// 设置本会话实际可用的工具名集合（含延迟池）
    ///
    /// 用于按真实能力裁剪提示词中的条件段落，避免教模型调用不存在的工具。
    /// 不调用时视为「未知」，条件段落照常注入（向后兼容）。
    pub fn set_available_tools(&mut self, names: std::collections::HashSet<String>) {
        self.available_tools = Some(names);
    }

    /// 某个工具在本会话是否可用（未注入工具表时一律视为可用）
    fn tool_available(&self, name: &str) -> bool {
        match &self.available_tools {
            Some(names) => names.contains(name),
            None => true,
        }
    }

    /// 生成核心系统提示词：默认提示词 + 按实际工具表裁剪的条件段落
    fn core_system_prompt(&self) -> String {
        let mut prompt = DEFAULT_SYSTEM_PROMPT.to_string();
        if self.tool_available("run_subagents_parallel") {
            prompt.push_str("\n\n");
            prompt.push_str(SUBAGENT_PARALLEL_SECTION);
        }
        prompt
    }

    /// builder 里是否有「真正的」基础系统提示条目。
    ///
    /// 压缩摘要信封也是 `role == "system"`，但它不是系统提示词：恢复会话时
    /// builder 可能**只有**信封一条 system 消息（`reinject_summary_envelope`
    /// 新建引擎时即如此）。此时若按旧口径「有 system 消息就不再注入默认提示词」，
    /// 模型会丢掉全部基础行为约束。因此判定必须排除信封。
    fn has_core_system_msg(&self) -> bool {
        self.messages.iter().any(|m| {
            m.role == "system" && !ContextManager::is_compaction_summary_envelope(&m.content)
        })
    }

    /// 收集系统段：默认系统提示词（缺失时注入）+ builder 中的全部 system 消息。
    ///
    /// 三处构建（`build_system_message` / `build_system_message_split` /
    /// `compute_static_hash`）必须共用本函数，避免一处注入、另一处不注入导致
    /// 静态哈希与实际发送内容漂移（增量构建会错误复用旧 Tier1）。
    fn collect_system_parts(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if !self.has_core_system_msg() {
            parts.push(self.core_system_prompt());
        }
        for msg in &self.messages {
            if msg.role == "system" {
                parts.push(msg.content.clone());
            }
        }
        parts
    }

    /// 返回 Skills 元数据（供 session-context 信封复用，避免与系统前缀重复维护）
    pub fn skills_metadata(&self) -> &str {
        &self.skills_metadata
    }

    /// 检测项目技术栈
    ///
    /// 通过检查项目根目录中的配置文件来识别语言、框架和构建工具。
    /// 结果按项目路径缓存，避免每次构建提示时重复执行 20+ 次 stat 系统调用。
    pub fn detect_project_context(project_dir: &Path) -> String {
        use std::collections::HashMap;
        use std::sync::OnceLock;
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

        // 检查缓存
        if let Ok(cache) = cache.lock() {
            if let Some(cached) = cache.get(project_dir) {
                return cached.clone();
            }
        }

        let context = Self::detect_project_context_uncached(project_dir);

        // 更新缓存
        // R11-F15: 限制缓存条目数，避免长期运行中切换大量项目目录导致内存增长
        if let Ok(mut cache) = cache.lock() {
            const MAX_CACHE_ENTRIES: usize = 32;
            while cache.len() >= MAX_CACHE_ENTRIES {
                // 淘汰任意一个旧条目（HashMap 无序，近似 LRU）
                if let Some(key) = cache.keys().next().cloned() {
                    cache.remove(&key);
                } else {
                    break;
                }
            }
            cache.insert(project_dir.to_path_buf(), context.clone());
        }

        context
    }

    /// 检测项目技术栈（无缓存版本）
    fn detect_project_context_uncached(project_dir: &Path) -> String {
        // 一次性读取目录内容，避免多次 stat 系统调用
        let entries: std::collections::HashSet<String> = std::fs::read_dir(project_dir)
            .map(|dir| {
                dir.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_string_lossy().into_owned().into())
                    .collect()
            })
            .unwrap_or_default();

        let mut context = String::new();

        // 检测语言和包管理器
        if entries.contains("Cargo.toml") {
            context.push_str("- 语言: Rust (Cargo)\n");
        }
        if entries.contains("package.json") {
            context.push_str("- 语言: JavaScript/TypeScript (Node.js)\n");
        }
        if entries.contains("pyproject.toml") || entries.contains("setup.py") {
            context.push_str("- 语言: Python\n");
        }
        if entries.contains("go.mod") {
            context.push_str("- 语言: Go\n");
        }
        if entries.contains("pom.xml") {
            context.push_str("- 语言: Java (Maven)\n");
        }
        if entries.contains("build.gradle") || entries.contains("build.gradle.kts") {
            context.push_str("- 语言: Java/Kotlin (Gradle)\n");
        }
        if entries.contains("CMakeLists.txt") {
            context.push_str("- 语言: C/C++ (CMake)\n");
        }

        // 检测框架
        if entries.contains("next.config.js") || entries.contains("next.config.ts") {
            context.push_str("- 框架: Next.js\n");
        }
        if entries.contains("vue.config.js") {
            context.push_str("- 框架: Vue.js\n");
        }
        if entries.contains("angular.json") {
            context.push_str("- 框架: Angular\n");
        }
        if entries.contains("nuxt.config.js") || entries.contains("nuxt.config.ts") {
            context.push_str("- 框架: Nuxt.js\n");
        }

        // 检测构建工具
        if entries.contains("Makefile") {
            context.push_str("- 构建: Make\n");
        }
        if entries.contains("Dockerfile") {
            context.push_str("- 容器: Docker\n");
        }
        if entries.contains("docker-compose.yml") || entries.contains("docker-compose.yaml") {
            context.push_str("- 容器: Docker Compose\n");
        }

        if context.is_empty() {
            context.push_str("- 未检测到特定技术栈\n");
        }

        context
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
        let tokens = TokenCounter::count_tokens(&content);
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
        let tokens = TokenCounter::count_tokens(&content);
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
        let tokens = TokenCounter::count_tokens(&content);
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

    /// 添加项目指令（SINOCODE.md / CLAUDE.md）
    pub fn add_project_instructions(&mut self, content: String) -> CoreResult<()> {
        let tokens = TokenCounter::count_tokens(&content);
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
        let tokens = TokenCounter::count_tokens(&content);
        self.budget.used += tokens;
        // 使用占位目录名，实际调用时可扩展
        self.directory_instructions
            .push((".".to_string(), content.clone()));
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
        let tokens = TokenCounter::count_tokens(&content);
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
        let tokens = TokenCounter::count_tokens(&content);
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
        let tokens = TokenCounter::count_tokens(&content);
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
        let tokens = TokenCounter::count_tokens(&content);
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
        let truncated = if TokenCounter::count_tokens(&content) > self.budget.tool_results {
            warn!("工具结果过大，进行截断");
            // 使用 saturating_mul 防止 tool_results * 4 溢出
            let max_chars = self.budget.tool_results.saturating_mul(4);
            let take_count = max_chars.min(content.chars().count());
            let end = content
                .char_indices()
                .nth(take_count)
                .map(|(i, _)| i)
                .unwrap_or(content.len());
            format!("{}... [已截断]", &content[..end])
        } else {
            content
        };
        let tokens = TokenCounter::count_tokens(&truncated);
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
        let tokens = TokenCounter::count_tokens(&content);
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
    /// 如果没有添加过系统消息，自动注入默认系统提示词。
    pub fn build_system_message(&self) -> String {
        // 系统核心指令：没有「真正的」系统消息时注入默认系统提示词
        // （压缩摘要信封不算，见 `has_core_system_msg`）。
        let mut parts = self.collect_system_parts();

        // 沙箱配置（XML 结构化标签 — 确定性结构化格式，提升 prefix cache 命中率）
        if !self.sandbox_config.is_empty() {
            parts.push(format!(
                "<sandbox_config>\n{}\n</sandbox_config>",
                self.sandbox_config
            ));
        }

        // 开发者指令
        if !self.developer_instructions.is_empty() {
            parts.push(format!(
                "<developer_instructions>\n{}\n</developer_instructions>",
                self.developer_instructions
            ));
        }

        // 项目指令
        if !self.project_instructions.is_empty() {
            parts.push(format!(
                "{}\n<project_instructions>\n{}\n</project_instructions>",
                PROJECT_INSTRUCTIONS_PREAMBLE, self.project_instructions
            ));
        }

        // 目录指令
        for (dir, instructions) in &self.directory_instructions {
            parts.push(format!(
                "<directory_instructions path=\"{}\">\n{}\n</directory_instructions>",
                dir, instructions
            ));
        }

        // Skills 元数据
        if !self.skills_metadata.is_empty() {
            parts.push(format!(
                "<skills_metadata>\n{}\n</skills_metadata>",
                self.skills_metadata
            ));
        }

        // 活跃规则
        for rule in &self.active_rules {
            parts.push(rule.clone());
        }

        // 项目技术栈检测
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            if !project_context.is_empty() {
                parts.push(format!(
                    "<project_context>\n{}\n</project_context>",
                    project_context.trim_end()
                ));
            }
        }

        parts.join("\n\n")
    }

    /// 按缓存友好性拆分构建系统提示词，拆分为静态前缀 + 半动态中段 + 动态后缀三段。
    ///
    /// prompt cache 优化：将系统提示词按「稳定性」分层
    /// 使 provider 端能对前端稳定内容复用 KV cache（Anthropic 多断点
    /// cache_control / DeepSeek 等 OpenAI 系最长公共前缀自动缓存），降低每轮
    /// 推理的 prefill 开销与费用。
    ///
    /// **Tier1 静态前缀**（会话期间绝对不变，最高 cache 命中率）：
    /// - 默认系统提示词 / 自定义系统消息（启动时设定）
    /// - 沙箱配置（启动时注入）
    /// - 开发者指令（会话初始化时设定）
    /// - 项目指令（SINOCODE.md 加载后不变）
    /// - 项目技术栈检测（由稳定的项目文件确定性生成，带进程内缓存）
    /// - Skills 元数据（启动时注入，会话内稳定）
    ///
    /// **禁止放入 Tier1 的内容**：
    /// - 日期/时间戳（每轮可能不同）→ 放入 Tier3
    /// - 模型名（路由决策可能变化）→ 放入 Tier2
    /// - 活跃规则（随用户消息变化）→ 放入 Tier3
    /// - 记忆/checkpoint/mission（高频更新）→ 放入 Tier3
    ///
    /// **Tier2 半动态中段**（偶尔变化，放入独立缓存断点）：
    /// - 目录指令（追加式增长，已探索路径段稳定）
    /// - 环境信息（OS/项目目录/会话日期，会话内稳定但与会话绑定）
    /// - 输出风格指令（会话配置，极少变化）
    ///
    /// 中段变化时只使中段之后的缓存失效，静态前缀仍可命中（多断点缓存）。
    ///
    /// **Tier3 动态后缀**（随带变化，不参与前缀缓存）：
    /// - 活跃规则（随用户消息变化）
    /// - 记忆/checkpoint/mission（高频更新）
    /// - 当前时间戳
    ///
    /// 调用方负责将环境信息、模型名等动态内容注入到 Tier2 或 Tier3 中。
    ///
    /// 返回 `(static_prefix, semi_dynamic, dynamic_suffix)`。调用方可选择：
    /// - 拼接为单个系统消息（与 `build_system_message` 等价，向后兼容）
    /// - 拆分为三条系统消息，对 Tier1/Tier2 标记 cache_control（Anthropic）
    pub fn build_system_message_split(&self) -> (String, String, String) {
        let mut semi_parts = Vec::new();
        let mut dynamic_parts = Vec::new();

        // ===== Tier1 静态前缀（会话期间绝对不变）=====
        let mut static_parts = self.collect_system_parts();

        if !self.sandbox_config.is_empty() {
            static_parts.push(format!(
                "<sandbox_config>\n{}\n</sandbox_config>",
                self.sandbox_config
            ));
        }

        if !self.developer_instructions.is_empty() {
            static_parts.push(format!(
                "<developer_instructions>\n{}\n</developer_instructions>",
                self.developer_instructions
            ));
        }

        if !self.project_instructions.is_empty() {
            static_parts.push(format!(
                "{}\n<project_instructions>\n{}\n</project_instructions>",
                PROJECT_INSTRUCTIONS_PREAMBLE, self.project_instructions
            ));
        }

        // 项目技术栈检测：由稳定的项目文件确定性生成，进程内缓存（OnceLock HashMap）
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            if !project_context.is_empty() {
                static_parts.push(format!(
                    "<project_context>\n{}\n</project_context>",
                    project_context.trim_end()
                ));
            }
        }

        // Skills 元数据：启动时注入，会话内稳定
        if !self.skills_metadata.is_empty() {
            static_parts.push(format!(
                "<skills_metadata>\n{}\n</skills_metadata>",
                self.skills_metadata
            ));
        }

        // 工具使用指南：启动时注入，会话内稳定（Pi 式 promptSnippet + promptGuidelines 汇总）
        if !self.tools_prompt_section.is_empty() {
            static_parts.push(self.tools_prompt_section.clone());
        }

        // ===== Tier2 半动态中段（偶尔变化，独立缓存断点）=====
        // 目录指令：追加式增长，已探索路径段稳定
        for (dir, instructions) in &self.directory_instructions {
            semi_parts.push(format!(
                "<directory_instructions path=\"{}\">\n{}\n</directory_instructions>",
                dir, instructions
            ));
        }

        // ===== Tier3 动态后缀（随带变化，不参与前缀缓存）=====
        // 活跃规则：随用户消息变化
        for rule in &self.active_rules {
            dynamic_parts.push(rule.clone());
        }

        (
            static_parts.join("\n\n"),
            semi_parts.join("\n\n"),
            dynamic_parts.join("\n\n"),
        )
    }

    /// 计算 Tier1 静态前缀的内容哈希，供调用方快速判断是否需要重建缓存
    ///
    /// 使用 FNV-1a 哈希（64-bit），速度快且分布均匀。
    /// 当静态前缀内容不变时，两次调用返回相同哈希值，
    /// 调用方可据此跳过 prefill 阶段的缓存重建。
    ///
    /// # 使用场景
    /// - Agent 循环每轮调用前检查：如果哈希未变，复用上次的缓存配置
    /// - 会话恢复时验证：确认静态部分与会话记录一致
    pub fn compute_static_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();

        // 哈希系统消息（或默认提示词）——与实际发送内容同源，避免增量构建
        // 误判 Tier1 未变而复用缺了默认提示词的旧前缀。
        for part in self.collect_system_parts() {
            part.hash(&mut hasher);
        }

        // 哈希各静态配置
        self.sandbox_config.hash(&mut hasher);
        self.developer_instructions.hash(&mut hasher);
        self.project_instructions.hash(&mut hasher);
        self.skills_metadata.hash(&mut hasher);
        self.tools_prompt_section.hash(&mut hasher);

        // 哈希项目技术栈检测结果（如果有项目目录）
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            project_context.hash(&mut hasher);
        }

        hasher.finish()
    }

    /// 增量构建系统提示词（仅重建变化的 Tier2/Tier3，避免重复构建 Tier1 静态前缀）
    ///
    /// 在会话循环中，Tier1（系统核心指令/沙箱/开发者指令/项目指令/技术栈/Skills）
    /// 在会话期间通常不变，Tier2（仓库地图/目录指令）和 Tier3（活跃规则）则可能
    /// 每轮变化。本方法接收上一次的构建结果，对比 Tier1 哈希：
    ///
    /// - 若 Tier1 未变：直接复用上一次的 Tier1 字符串，仅重新构建 Tier2/Tier3
    /// - 若 Tier1 已变：完整重建三层，返回新的完整结果
    ///
    /// 调用方可以据此跳过 prefix cache 的重建，降低 prefill 开销。
    ///
    /// # 参数
    /// - `previous`: 上一次 `build_system_message_split` 返回的三元组引用
    ///
    /// # 参数
    /// - `previous`：上一次的 `(static_prefix, semi_dynamic, dynamic_suffix)`
    /// - `previous_static_hash`：上一次调用时 `compute_static_hash()` 的结果。
    ///
    ///   【必须由调用方保存并传入】`compute_static_hash` 哈希的是 sandbox_config /
    ///   developer_instructions / project_instructions / skills_metadata 等**独立字段**，
    ///   而非 Tier1 拼接后的字符串。调用方须在每轮调用前记下「上一次的字段哈希」
    ///   并在此透传（见 agent/ 中 `self.last_tier1_hash` 的维护），本函数内部用
    ///   当前字段哈希与传入的上一字段哈希直接比较——字段 vs 字段，口径一致，
    ///   增量分支可真正命中（Tier1 不变时跳过重建）。切勿改回用「拼接串再哈希」
    ///   去比字段哈希：二者语义不同、恒不相等，会让增量分支退化回死代码。
    /// # 返回
    /// `(static_prefix, semi_dynamic, dynamic_suffix)`，语义与 `build_system_message_split` 一致
    pub fn build_system_message_incremental(
        &self,
        previous: Option<&(String, String, String)>,
        previous_static_hash: u64,
    ) -> (String, String, String) {
        let current_hash = self.compute_static_hash();

        // 若有上一次结果且 Tier1 字段哈希未变，复用 Tier1，仅重建 Tier2/Tier3
        if let Some(prev) = previous {
            let prev_static = &prev.0;
            // 与调用方透传的「上一次字段哈希」比较，字段 vs 字段，口径一致。
            if current_hash == previous_static_hash {
                // Tier1 未变，只构建 Tier2 和 Tier3
                let mut semi_parts = Vec::new();
                let mut dynamic_parts = Vec::new();

                // ===== Tier2 半动态中段 =====
                for (dir, instructions) in &self.directory_instructions {
                    semi_parts.push(format!(
                        "<directory_instructions path=\"{}\">\n{}\n</directory_instructions>",
                        dir, instructions
                    ));
                }

                // ===== Tier3 动态后缀 =====
                for rule in &self.active_rules {
                    dynamic_parts.push(rule.clone());
                }

                return (
                    prev_static.clone(),
                    semi_parts.join("\n\n"),
                    dynamic_parts.join("\n\n"),
                );
            }
        }

        // Tier1 变化或首次调用，完整重建
        self.build_system_message_split()
    }

    /// 构建 few-shot 工具调用示例（对标 MiMo-Code 的 message-based few-shot）
    ///
    /// 将原本嵌入系统提示词的纯文本 JSON 示例升级为真实的 ChatMessage 对
    /// （user → assistant_with_tools → tool_result），让模型通过 in-context
    /// learning 学习正确的工具调用格式、参数规范和调用时机。
    ///
    /// 设计原则：
    /// 1. 仅保留核心场景：读取后编辑（串行）、并行搜索
    /// 2. tool_call_id 严格配对，assistant 的 tool_calls 与 tool 角色消息一一对应
    /// 3. 示例内容贴近真实场景，参数格式正确，避免误导
    /// 4. 控制总 token 数：精简 assistant 解释文字和工具结果，节省约 50% token
    /// 5. 运行命令、任务管理等场景通过系统提示词规则说明指导，不占 few-shot 配额
    pub fn build_few_shot_messages(&self) -> Vec<ChatMessage> {
        // ----- 示例 0a：显式开场框架（v1.0.389）-----
        // 会话污染根治：此前 few-shot 块以真实 user/assistant/tool 形态无条件注入，
        // 且仅在 compaction_count>0 时才有"仅作格式参考"的说明；新会话完全没有框架，
        // 弱模型会把示例问题（"找到项目里所有 config 相关文件和包含 TODO 的代码行"）
        // 当成真实用户请求继续作答，输出与示例假 tool_result 逐字吻合的无关内容。
        // 修复：在块首放一条明确的框架消息（含"示例到此结束"的边界说明，
        // 不再额外追加收尾消息，避免出现连续三条 user 消息被部分网关拒绝），
        // 并给每条示例 user 消息加内联标记。
        let frame_open = ChatMessage::user(
            "【以下为工具调用格式示例（few-shot），内容全部为虚构演示】\
             示例中的“用户请求”“文件路径”“工具结果”都不是本会话的真实任务或真实结果，\
             仅用于演示调用参数格式；禁止执行、回答或复述示例内容。\
             示例均带【示例·虚构】标记；示例之后带 <session-context> \
             信封的消息及其后才算真实对话，只针对真实请求作答。",
        );

        // ----- 示例 1：读取文件后精确编辑（串行两步）-----
        let ex1_user =
            ChatMessage::user("【示例·虚构】把 docs/guide.md 里的 \"旧标题\" 改成 \"新标题\"。");
        let ex1_assistant_1 = ChatMessage::assistant_with_tools(
            // 示例必须同时演示「进展播报 + 工具调用同一条消息」：只发工具调用、
            // 正文为空的示例会把默认提示词的播报要求教反（2026-12-21 会话
            // 71 步助手正文全空，折叠摘要因此拿不到任何可见进展）。
            "先读一下 docs/guide.md，确认原文再改。",
            vec![ToolCall {
                id: "fs1".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"file_path":"docs/guide.md"}"#.to_string(),
                },
            }],
        );
        let ex1_tool_1 = ChatMessage::tool_result("fs1", "# 旧标题\n\n这是项目使用说明文档。");
        let ex1_assistant_2 = ChatMessage::assistant_with_tools(
            "原文确认了，现在把标题改成「新标题」。",
            vec![ToolCall {
                id: "fs2".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "edit_file".to_string(),
                    arguments: r##"{"file_path":"docs/guide.md","old_str":"# 旧标题","new_str":"# 新标题"}"##.to_string(),
                },
            }],
        );
        let ex1_tool_2 = ChatMessage::tool_result("fs2", "已替换。");

        // ----- 示例 2：并行搜索（同时调用两个只读工具）-----
        let ex2_user =
            ChatMessage::user("【示例·虚构】找到项目里所有 config 相关文件和包含 TODO 的代码行。");
        let ex2_assistant = ChatMessage::assistant_with_tools(
            "",
            vec![
                ToolCall {
                    id: "fs3".to_string(),
                    call_type: "function".to_string(),
                    function: FunctionCall {
                        name: "search_files".to_string(),
                        arguments: r#"{"content":"TODO","path":"."}"#.to_string(),
                    },
                },
                ToolCall {
                    id: "fs4".to_string(),
                    call_type: "function".to_string(),
                    function: FunctionCall {
                        name: "search_files".to_string(),
                        arguments: r#"{"pattern":"**/*config*","path":"."}"#.to_string(),
                    },
                },
            ],
        );
        let ex2_tool_1 = ChatMessage::tool_result("fs3", "src/config.ini:12: TODO: 补充超时处理");
        let ex2_tool_2 = ChatMessage::tool_result("fs4", "src/config.ini\ndocs/config.example");

        vec![
            // 开场框架（虚构声明）
            frame_open,
            // 示例 1：读取后编辑（串行）
            ex1_user,
            ex1_assistant_1,
            ex1_tool_1,
            ex1_assistant_2,
            ex1_tool_2,
            // 示例 2：并行搜索
            ex2_user,
            ex2_assistant,
            ex2_tool_1,
            ex2_tool_2,
        ]
        .into_iter()
        .map(|mut m| {
            m.name = Some("fewshot".to_string());
            m
        })
        .collect()
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.budget.needs_compaction(self.compaction_threshold)
    }

    /// 获取压缩阈值
    pub fn compaction_threshold(&self) -> usize {
        self.compaction_threshold
    }

    /// 覆盖压缩阈值（策略表按 provider/model 命中时由宿主写入）。
    ///
    /// 必须走这条通道而不是只在触发判定处用局部变量，否则「触发用策略阈值、
    /// 管线内尾部预算/天花板仍按全局阈值」会自相矛盾：小窗口模型按 0.7 触发后，
    /// 收尾却按全局阈值算保留段，压缩量对不上。
    pub fn set_compaction_threshold(&mut self, threshold: usize) {
        self.compaction_threshold = threshold;
    }

    /// 重置构建器（清空所有消息，保留预算和项目目录）
    pub fn reset(&mut self) {
        self.messages.clear();
        self.budget.used = 0;
        self.sandbox_config.clear();
        self.developer_instructions.clear();
        self.project_instructions.clear();
        self.directory_instructions.clear();
        self.skills_metadata.clear();
        self.active_rules.clear();
        // 保留 project_dir，重置后仍需检测技术栈
    }

    /// 获取当前消息数量
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }
}
