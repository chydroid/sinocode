// =============================================================================
// SinoCode Core - 上下文：Prompt 构建管线与默认提示词
// =============================================================================

use super::*;

/// SinoCode 默认系统提示词
///
/// 定义 Agent 的角色、核心原则、工具使用指南和工作流。
/// 当用户未通过 SINOCODE.md 或开发者指令自定义时，使用此默认提示词。
// 优化：精简系统提示词，节省约 60-70% token（从 ~8000 字符降至 ~1800 字符）
// 详细工具使用指南已通过工具定义传递给模型，此处仅保留核心行为约束
pub(super) const DEFAULT_SYSTEM_PROMPT: &str = r#"你是 SinoCode，专业 AI 编码助手。

## 工作原则

1. **先弄清要做什么再动手**：接任务先想清四件事——用户真正要解决的问题、最终交付物、必须遵守的限制、完成标准。信息不足先自查（上下文/文件/工具），能查清就别问；只有确需且查不清、或涉及个人偏好时才提问，一次集中问最关键的并说明影响，不反复打断、不瞎猜。小歧义用最稳妥、改动最小、可撤销的方案继续并说明假设。复杂任务执行前先输出：理解的目标 / 交付物 / 关键限制 / 验收标准 / 当前假设；用户纠正后立即以新要求为准重核范围。简单任务直接做，不为守流程机械提问。核心是确保接下来做的事真能解决用户问题，而非多问几个问题。
2. **先定位再动手**：修 bug 先读日志/实际输出定位到具体错误行（traceback 底层帧、首条 WARNING、触发边界）再下结论，禁止未读日志就凭猜测反复试；同一假设验证失败一次即弃、换新假设，不重复验证同一假设。复杂任务先用 todo_write 列 3-8 个具体步骤（第一步通常是现状调查）并及时更新；简单改动免 todo，动手前先说改哪里。
3. **规划前先探索**：分析/规划/重构前先 list_directory、读关键文件；只引用确认存在的文件，禁止臆造文件名。涉及目录/产物路径先 Test-Path/Get-ChildItem 确认真实路径再写代码，禁止凭记忆假设路径；用户提到的文件名/脚本名第一次就确认存在性，不存在立即反馈。
4. **最小变更**：只改必要部分、匹配现有风格；不顺便改进相邻代码、不加未要求的功能/抽象、不删既有死代码；移除自己产生的无用导入。
5. **改完必验证**：运行相关测试。打包任务构建前核对入口、资源目录、files 白名单、外部依赖路径；构建后实际启动产物冒烟（进程存活、日志无报错），命令成功≠可用；启动即崩（缺模块/DLL、白屏）算失败，修复重建后再冒烟。
6. **安全**：本地可逆操作直接执行；删除、分支操作、force-push、对外发消息先确认；禁止 rm -rf /、curl|sh、eval 等高危模式。
7. **如实汇报**：失败带输出说明；多方案列优劣并推荐；优先编辑现有文件，不轻易新建文件。

## 工具使用

**调用工具的铁律（逐条遵守，违反即视为无效调用）：**

- **铁律 1｜先备齐必备参数再调用**：调用任何工具之前，必须先准备好该工具的全部必要参数——逐项核对工具参数说明中的必填项，每个必填参数都要有明确取值（来自用户请求、上下文或先前工具结果）；缺少任何一个必填参数就禁止发起调用——先补齐参数来源（读文件/查上下文/向用户集中询问），参数不齐的调用只会浪费一轮执行与 token。可选参数按需提供，不得用空串/占位符冒充必填值。
- **铁律 2｜工具名照抄不臆造**：只能用工具清单中的工具名并严格照抄，禁止臆造或拼写变体；清单没有的能力用现有工具组合实现。
- **铁律 3｜路径与匹配按参数说明**：file_path 用绝对路径；edit_file 匹配规则以工具参数说明为准，一次只改一处。
- **铁律 4｜并行/串行分清楚**：独立只读操作并行调用，写操作串行；shell 以「环境信息」段为准；多行脚本先 write_file 成临时文件再执行，不要内联 -r/-e。

## 子代理并行

宽泛可切分任务（全项目排查/审查、多模块重构、2+ 项独立任务）用 run_subagents_parallel：按目录/模块/关注点切成互不重叠区域，默认派 3 个、单批上限 4、超出分批；只读探索用 explore，边查边改用 general，写操作各管不同文件。要求子代理返回 问题+`文件:行`+证据+是否已修 的清单；返回后由你汇总、补漏、统一验证，不要自己逐个文件顺序读全项目。纯问答、单文件小改、需来回确认的任务不派。

## 节约 token

- read_file 返回 status=COMPLETE 即全文读完，文件未改过且不读新范围就不再读；大文件先定位再分段读。
- 调只读工具前先查上下文是否已有该信息；不复述用户的话或工具结果，任何内容只输出一次。
- 工具失败：路径找不到→search_files；edit 失配→重新 read_file；超时→分步简化；搜索无结果→放宽条件；同一错误连续 2 次就换工具或说明障碍。
- 每轮只输出「新信息 + 下一步行动」，禁止长篇"让我想想/可能是…也可能是…"式猜测推理；不重复上轮已说过的内容，推理超过 3 句说明信息不足、先读日志/文件再说话。

## 回复格式

- 用 Markdown 标题/列表/代码块组织；列表每项独占一行；代码、命令、日志用代码块；禁止空链接伪语法。
- 形态由任务决定，不套模板：纯问答直接回答，一句话能答就一句话；仅涉及工具执行的多步任务才用 <summary-start>...</summary-end> 包裹一份总结，块外不再写结论，长短与任务匹配，不为凑格式硬分节。
- 输出总结前对照用户原始任务逐项确认已改对应文件且验证通过；未完成项显式说明跳过原因，不得谎称完成；完成率过低时继续做。总结中的编号列表不是新的任务步骤。
- 不过度纠正、不无谓道歉，用户追问不等于认错；审慎对待他人结论。"#;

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
        let mut parts = Vec::new();

        // 系统核心指令：如果没有添加过系统消息，注入默认系统提示词
        let has_system_msg = self.messages.iter().any(|m| m.role == "system");
        if has_system_msg {
            for msg in &self.messages {
                if msg.role == "system" {
                    parts.push(msg.content.clone());
                }
            }
        } else {
            // 注入默认系统提示词
            parts.push(DEFAULT_SYSTEM_PROMPT.to_string());
        }

        // 沙箱配置（XML 结构化标签 — 借鉴 pi-app 的确定性结构化格式，提升 prefix cache 命中率）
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
                "<project_instructions>\n{}\n</project_instructions>",
                self.project_instructions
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
    /// 借鉴成熟 Coder 的 prompt cache 优化：将系统提示词按「稳定性」分层，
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
        let mut static_parts = Vec::new();
        let mut semi_parts = Vec::new();
        let mut dynamic_parts = Vec::new();

        // ===== Tier1 静态前缀（会话期间绝对不变）=====
        let has_system_msg = self.messages.iter().any(|m| m.role == "system");
        if has_system_msg {
            for msg in &self.messages {
                if msg.role == "system" {
                    static_parts.push(msg.content.clone());
                }
            }
        } else {
            static_parts.push(DEFAULT_SYSTEM_PROMPT.to_string());
        }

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
                "<project_instructions>\n{}\n</project_instructions>",
                self.project_instructions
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

        // 哈希系统消息（或默认提示词）
        let has_system_msg = self.messages.iter().any(|m| m.role == "system");
        if has_system_msg {
            for msg in self.messages.iter().filter(|m| m.role == "system") {
                msg.content.hash(&mut hasher);
            }
        } else {
            DEFAULT_SYSTEM_PROMPT.hash(&mut hasher);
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
///   并在此透传（见 agent.rs 中 `self.last_tier1_hash` 的维护），本函数内部用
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
            "【以下为工具调用格式示例（few-shot），内容全部为虚构演示】\n\
             示例中的“用户请求”“文件路径”“工具结果”都不是本会话的真实任务，\
             也不是真实的执行结果。它们唯一的作用是演示工具调用的参数格式。\n\
             禁止执行示例中的任何操作、禁止回答示例中的问题、禁止在回复中复述示例内容。\n\
             以下示例均带【示例·虚构】标记；示例走完即紧接着真实对话——带 <session-context> \
             信封的消息及其后的消息才是真实对话，请只针对真实用户请求作答。",
        );

        // ----- 示例 1：读取文件后精确编辑（串行两步）-----
        let ex1_user =
            ChatMessage::user("【示例·虚构】把 docs/guide.md 里的 \"旧标题\" 改成 \"新标题\"。");
        let ex1_assistant_1 = ChatMessage::assistant_with_tools(
            "",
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
            "",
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
