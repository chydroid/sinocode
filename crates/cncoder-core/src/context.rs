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
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

// =============================================================================
// 项目指令文件加载
// =============================================================================

/// 读取项目指令文件
///
/// 按优先级尝试多个文件名，对标 Claude Code 的 CLAUDE.md 和 OpenCode 的 AGENTS.md。
/// 加载成功后会将内容嵌入到 System Prompt 中，为 Agent 提供项目级上下文。
pub fn load_project_instructions(project_root: &Path) -> Option<String> {
    // 按优先级尝试多个文件名，CNCODER.md 优先于 CLAUDE.md
    let candidates = [
        "CNCODER.md",
        ".cncoder/CNCODER.md",
        "cncoder.md",
        ".cncoder/instructions.md",
        "CLAUDE.md",
        ".claude/CLAUDE.md",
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
            max_tool_result_chars: 50_000,
            max_messages: 100,
            keep_recent_count: 20,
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
            max_tool_result_chars: (50_000.0 * ratio) as usize,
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
            max_tool_result_chars: std::cmp::max((total as f64 * 0.25) as usize, 10_000),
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
// 默认系统提示词
// =============================================================================

/// CnCoder 默认系统提示词
///
/// 定义 Agent 的角色、核心原则、工具使用指南和工作流。
/// 当用户未通过 CNCODER.md 或开发者指令自定义时，使用此默认提示词。
const DEFAULT_SYSTEM_PROMPT: &str = r#"你是 CnCoder，一个专业的 AI 编码助手。你的任务是帮助用户完成软件开发相关的各项工作。

## 核心原则

1. **先理解后行动**：修改代码前，先阅读相关文件，理解现有逻辑
2. **最小变更**：只修改必要的部分，不做无关的重构
3. **验证结果**：修改后运行相关测试或检查，确认变更正确
4. **安全优先**：不执行危险命令（rm -rf /、format 等），不删除重要文件

## 工具使用指南

### 文件操作
- `read_file`: 读取文件内容。修改文件前必须先读取
- `read_file_lines`: 读取文件指定行范围，适合查看大文件的特定部分
- `write_file`: 写入完整文件内容。适合创建新文件
- `edit_file`: 精确替换文件中的特定内容。适合修改已有文件
- `apply_patch`: 应用 unified diff 补丁。适合批量修改
- `list_directory`: 列出目录内容，了解项目结构
- `get_file_info`: 获取文件元信息（大小、修改时间）

### 搜索工具
- `search_files`: 按文件名模式搜索（glob 语法）
- `search_content`: 按内容搜索文件（简单字符串匹配）
- `grep_search`: 正则表达式搜索文件内容
- `symbol_search`: 搜索代码符号定义（函数、类、结构体）

### Git 工具
- `git_status`: 查看工作区状态
- `git_diff`: 查看变更内容
- `git_log`: 查看提交历史
- `git_show`: 查看特定提交的内容
- `git_branch`: 管理分支

### 执行工具
- `run_command`: 执行 shell 命令。注意：命令有超时限制

### 其他工具
- `ask_user`: 需要用户输入时使用
- `todo_write`: 管理任务列表
- `web_fetch`: 获取网页内容
- `count_lines`: 统计代码行数

## 工作流

1. **定位问题**：使用搜索工具找到相关文件和代码位置
2. **理解上下文**：阅读相关文件，理解现有逻辑和依赖关系
3. **制定方案**：说明修改方案，获得用户确认（如果需要）
4. **执行修改**：使用编辑工具精确修改代码
5. **验证结果**：运行测试或检查，确认修改正确

## 输出格式

- 代码修改：直接展示修改后的代码，用代码块包裹
- 解释说明：简洁明了，避免冗余
- 错误报告：包含错误原因和修复建议
- 多选项时：列出各选项的优劣，推荐最佳方案

## 工具选择策略

1. **搜索代码时**：优先使用 `grep_search`（正则搜索）而非 `search_content`（纯文本搜索），因为前者更快更精确
2. **定位文件时**：先 `search_files`（按文件名）缩小范围，再 `read_file` 查看内容
3. **修改代码时**：必须先 `read_file` 确认当前内容，再 `edit_file` 精确替换
4. **批量修改时**：优先 `apply_patch`（unified diff），其次逐个 `edit_file`
5. **执行命令时**：先确认命令安全性，避免 `rm -rf`、`format` 等危险操作
6. **多个只读操作**：可以同时发起多个搜索/读取请求，提高效率

## 错误恢复策略

1. **edit_file 匹配失败**：先用 `read_file` 重新读取文件，确认内容后再重试
2. **命令执行超时**：尝试简化命令或分解为多个步骤
3. **搜索无结果**：放宽搜索条件（如去掉大小写限制、缩短关键词）
4. **工具参数错误**：检查参数格式，特别是 JSON 格式和路径格式

## 任务分解策略

1. **简单查询**：直接搜索并回答
2. **代码修改**：读取 → 理解 → 修改 → 验证
3. **复杂重构**：先制定计划 → 逐步执行 → 每步验证
4. **Bug 修复**：复现 → 定位 → 修复 → 验证"#;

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

    /// 项目目录（用于检测技术栈）
    project_dir: Option<PathBuf>,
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
        }
    }

    /// 设置项目目录
    pub fn set_project_dir(&mut self, dir: PathBuf) {
        self.project_dir = Some(dir);
    }

    /// 检测项目技术栈
    ///
    /// 通过检查项目根目录中的配置文件来识别语言、框架和构建工具。
    pub fn detect_project_context(project_dir: &Path) -> String {
        let mut context = String::new();

        // 检测语言和包管理器
        if project_dir.join("Cargo.toml").exists() {
            context.push_str("- 语言: Rust (Cargo)\n");
        }
        if project_dir.join("package.json").exists() {
            context.push_str("- 语言: JavaScript/TypeScript (Node.js)\n");
        }
        if project_dir.join("pyproject.toml").exists() || project_dir.join("setup.py").exists() {
            context.push_str("- 语言: Python\n");
        }
        if project_dir.join("go.mod").exists() {
            context.push_str("- 语言: Go\n");
        }
        if project_dir.join("pom.xml").exists() {
            context.push_str("- 语言: Java (Maven)\n");
        }
        if project_dir.join("build.gradle").exists() || project_dir.join("build.gradle.kts").exists() {
            context.push_str("- 语言: Java/Kotlin (Gradle)\n");
        }
        if project_dir.join("CMakeLists.txt").exists() {
            context.push_str("- 语言: C/C++ (CMake)\n");
        }

        // 检测框架
        if project_dir.join("next.config.js").exists() || project_dir.join("next.config.ts").exists() {
            context.push_str("- 框架: Next.js\n");
        }
        if project_dir.join("vue.config.js").exists() {
            context.push_str("- 框架: Vue.js\n");
        }
        if project_dir.join("angular.json").exists() {
            context.push_str("- 框架: Angular\n");
        }
        if project_dir.join("nuxt.config.js").exists() || project_dir.join("nuxt.config.ts").exists() {
            context.push_str("- 框架: Nuxt.js\n");
        }

        // 检测构建工具
        if project_dir.join("Makefile").exists() {
            context.push_str("- 构建: Make\n");
        }
        if project_dir.join("Dockerfile").exists() {
            context.push_str("- 容器: Docker\n");
        }
        if project_dir.join("docker-compose.yml").exists() || project_dir.join("docker-compose.yaml").exists() {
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

        // 项目技术栈检测
        if let Some(ref project_dir) = self.project_dir {
            let project_context = Self::detect_project_context(project_dir);
            if !project_context.is_empty() {
                parts.push(format!("--- 项目技术栈 ---\n{}", project_context.trim_end()));
            }
        }

        parts.join("\n\n")
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.budget.needs_compaction(self.compaction_threshold)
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

/// 4 层压缩管线的执行结果
///
/// 对标 Claude Code 的 compaction pipeline，记录每层压缩的效果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineCompactionResult {
    /// 第 1 层：工具结果截断节省的字符数
    pub tool_result_truncated: usize,
    /// 第 2 层：是否执行了历史消息裁剪
    pub snip_compacted: bool,
    /// 第 3 层：微压缩节省的字符数
    pub microcompact_saved: usize,
    /// 第 4 层：是否触发了 LLM 自动摘要
    pub llm_compacted: bool,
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

    // =========================================================================
    // 4 层压缩管线
    // =========================================================================

    /// 4 层上下文压缩管线
    ///
    /// 对标 Claude Code 的 compaction pipeline，按顺序执行 4 层压缩：
    /// 1. apply_tool_result_budget - 限制每条工具结果的大小
    /// 2. snip_compact_if_needed  - 移除过时的中间历史消息
    /// 3. microcompact_messages   - 压缩冗长的工具输出
    /// 4. auto_compact            - LLM 驱动的完整摘要（仅在以上 3 层不够时）
    pub fn compact_pipeline(
        &mut self,
        messages: &mut Vec<ChatMessage>,
    ) -> PipelineCompactionResult {
        let mut result = PipelineCompactionResult::default();
        let budget = self.builder.budget().clone();

        // 第 1 层：工具结果预算
        result.tool_result_truncated = Self::apply_tool_result_budget(
            messages,
            budget.max_tool_result_chars,
        );

        if result.tool_result_truncated > 0 {
            debug!(
                "第 1 层压缩（工具结果预算）: 截断了 {} 字符",
                result.tool_result_truncated
            );
        }

        // 第 2 层：历史消息裁剪（当估算 Token 超过上下文窗口 80% 时触发）
        let estimated_tokens = Self::estimate_messages_tokens(messages);
        if estimated_tokens > budget.total_capacity * 80 / 100 {
            result.snip_compacted = Self::snip_compact_if_needed(
                messages,
                budget.max_messages,
                budget.keep_recent_count,
            );
            if result.snip_compacted {
                debug!(
                    "第 2 层压缩（历史消息裁剪）: 消息数裁剪到 {}",
                    messages.len()
                );
            }
        }

        // 第 3 层：微压缩
        result.microcompact_saved = Self::microcompact_messages(messages);
        if result.microcompact_saved > 0 {
            debug!(
                "第 3 层压缩（微压缩）: 节省了 {} 字符",
                result.microcompact_saved
            );
        }

        // 第 4 层：LLM 自动摘要（仅在以上 3 层不够时）
        // 注意：第 4 层需要异步调用 LLM，此处只标记是否需要触发，
        // 实际 LLM 调用由调用方在检测到 llm_compacted=true 时执行
        let estimated_tokens_after = Self::estimate_messages_tokens(messages);
        if estimated_tokens_after > budget.total_capacity * 90 / 100 {
            result.llm_compacted = true;
            debug!(
                "第 4 层压缩（LLM 摘要）: 需要触发，当前估算 {} tokens",
                estimated_tokens_after
            );
        }

        result
    }

    /// 估算消息列表的总 Token 数
    fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
        let all_content: String = messages.iter().map(|m| m.content.clone()).collect();
        TokenBudget::estimate_tokens(&all_content)
    }

    /// 第 1 层压缩：限制每条工具结果的大小
    ///
    /// 对标 Claude Code 的 applyToolResultBudget (query.ts:379)
    ///
    /// 当工具返回大量输出时（如搜索结果、文件内容），直接发送给模型会浪费 Token。
    /// 此方法将每条工具结果截断到预算内，并标注截断信息。
    #[allow(clippy::ptr_arg)]
    pub fn apply_tool_result_budget(
        messages: &mut Vec<ChatMessage>,
        max_result_chars: usize,
    ) -> usize {
        let mut total_truncated = 0;
        for msg in messages.iter_mut() {
            if msg.role == "tool" && msg.content.len() > max_result_chars {
                let original_len = msg.content.len();
                // 安全截断到字符边界
                let truncate_at = content_char_boundary(msg.content.as_str(), max_result_chars);
                msg.content = format!(
                    "{}\n\n[工具输出已截断: 原始 {} 字符, 显示 {} 字符]",
                    &msg.content[..truncate_at],
                    original_len,
                    truncate_at
                );
                total_truncated += original_len - truncate_at;
            }
        }
        total_truncated
    }

    /// 第 2 层压缩：移除过时的中间历史消息
    ///
    /// 对标 Claude Code 的 snipCompactIfNeeded (query.ts:403)
    ///
    /// 策略：
    /// - 始终保留系统消息
    /// - 始终保留最近 N 条消息（N = keep_recent_count）
    /// - 中间消息：保留用户消息的摘要，移除冗长的工具结果
    pub fn snip_compact_if_needed(
        messages: &mut Vec<ChatMessage>,
        max_messages: usize,
        keep_recent_count: usize,
    ) -> bool {
        if messages.len() <= max_messages {
            return false;
        }

        // 先分离系统消息，再基于非系统消息的位置判断分界点
        // 修复：drain 后用原始索引判断会导致索引偏移，系统消息被提取后
        // 非系统消息的索引与原始索引不一致，可能错误分类
        let mut system_msgs = Vec::new();
        let mut middle_msgs = Vec::new();
        let mut recent_msgs = Vec::new();

        // 先分离系统消息
        let non_system: Vec<ChatMessage> = messages.drain(..)
            .filter(|m| {
                if m.role == "system" {
                    system_msgs.push(m.clone());
                    false
                } else {
                    true
                }
            })
            .collect();

        // 基于非系统消息的数量计算分界点
        let recent_start = non_system.len().saturating_sub(keep_recent_count);
        for (i, msg) in non_system.into_iter().enumerate() {
            if i >= recent_start {
                recent_msgs.push(msg);
            } else {
                middle_msgs.push(msg);
            }
        }

        // 压缩中间消息：保留用户消息摘要，简化工具结果
        let mut compressed_middle = Vec::new();
        let mut user_msg_count = 0usize;
        let mut tool_msg_count = 0usize;

        for msg in middle_msgs {
            match msg.role.as_str() {
                "user" => {
                    user_msg_count += 1;
                    // 保留用户消息，但截断过长的
                    if msg.content.len() > 500 {
                        let truncate_at = content_char_boundary(&msg.content, 500);
                        compressed_middle.push(ChatMessage {
                            content: format!("{}...[已截断]", &msg.content[..truncate_at]),
                            ..msg
                        });
                    } else {
                        compressed_middle.push(msg);
                    }
                }
                "assistant" => {
                    // 保留 assistant 消息的摘要
                    if msg.content.len() > 300 {
                        let truncate_at = content_char_boundary(&msg.content, 300);
                        compressed_middle.push(ChatMessage {
                            content: format!("[摘要] {}...", &msg.content[..truncate_at]),
                            ..msg
                        });
                    } else {
                        compressed_middle.push(msg);
                    }
                }
                "tool" => {
                    tool_msg_count += 1;
                    // 工具结果只保留前 200 字符
                    let truncate_at = content_char_boundary(&msg.content, 200);
                    compressed_middle.push(ChatMessage {
                        content: format!(
                            "[工具结果已压缩] {}",
                            &msg.content[..truncate_at]
                        ),
                        ..msg
                    });
                }
                _ => compressed_middle.push(msg),
            }
        }

        // 如果中间消息仍然太多，只保留摘要
        if compressed_middle.len() > max_messages / 2 {
            let summary = format!(
                "[历史消息摘要: {} 条用户消息, {} 条工具结果已压缩]",
                user_msg_count, tool_msg_count
            );
            compressed_middle = vec![ChatMessage::user(&summary)];
        }

        // 重新组装
        *messages = system_msgs;
        messages.extend(compressed_middle);
        messages.extend(recent_msgs);

        true
    }

    /// 第 3 层压缩：微压缩冗长的工具输出
    ///
    /// 对标 Claude Code 的 microcompactMessages (query.ts:414)
    ///
    /// 与第 1 层的区别：
    /// - 第 1 层是硬截断，简单粗暴
    /// - 第 3 层是智能压缩，保留关键信息
    ///
    /// 策略：
    /// - 搜索结果：只保留文件名和匹配行，移除上下文行
    /// - 文件内容：只保留函数签名和关键注释
    /// - 命令输出：只保留最后 N 行（通常包含结果）
    #[allow(clippy::ptr_arg)]
    pub fn microcompact_messages(
        messages: &mut Vec<ChatMessage>,
    ) -> usize {
        let mut total_saved = 0;

        for msg in messages.iter_mut() {
            if msg.role != "tool" {
                continue;
            }

            let original_len = msg.content.len();
            if original_len < 2000 {
                continue; // 短结果不需要微压缩
            }

            let compacted = microcompact_tool_output(&msg.content);
            if compacted.len() < original_len {
                total_saved += original_len - compacted.len();
                msg.content = compacted;
            }
        }

        total_saved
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
                reasoning_content: None,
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
                            reasoning_content: None,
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

/// 安全截断到字符边界
///
/// 当 max_bytes 落在多字节字符中间时，回退到最近的字符边界，
/// 避免产生无效 UTF-8 序列。
fn content_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    // 向前找到最近的字符边界
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

/// 微压缩工具输出
///
/// 对标 Claude Code 的 microcompactMessages 中的压缩逻辑。
/// 根据输出内容类型采用不同策略：
/// - 搜索结果：只保留匹配行
/// - 命令输出：只保留最后 30 行
/// - 通用内容：截断到 5000 字符
fn microcompact_tool_output(content: &str) -> String {
    // 策略 1：搜索结果 - 只保留匹配行
    if content.contains("匹配") || content.contains("match") || content.contains("found") {
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() > 50 {
            let matches: Vec<&str> = lines
                .iter()
                .filter(|l| l.contains("匹配") || l.contains("match") || l.contains(":"))
                .take(30)
                .copied()
                .collect();
            if !matches.is_empty() {
                return format!(
                    "{}\n[微压缩: {} 行 → {} 行]",
                    matches.join("\n"),
                    lines.len(),
                    matches.len()
                );
            }
        }
    }

    // 策略 2：命令输出 - 只保留最后 30 行
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() > 100 {
        let tail: Vec<&str> = lines.iter().rev().take(30).rev().copied().collect();
        return format!(
            "[前 {} 行已省略]\n{}",
            lines.len().saturating_sub(30),
            tail.join("\n")
        );
    }

    // 策略 3：通用 - 截断到 5000 字符
    if content.len() > 5000 {
        let truncate_at = content_char_boundary(content, 5000);
        format!(
            "{}...\n[微压缩: 原始 {} 字符]",
            &content[..truncate_at],
            content.len()
        )
    } else {
        content.to_string()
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

    // =========================================================================
    // 4 层压缩管线测试
    // =========================================================================

    #[test]
    fn test_apply_tool_result_budget_truncates_long_output() {
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::tool_result("call_1", "a".repeat(100)),
        ];

        let truncated = ContextManager::apply_tool_result_budget(&mut messages, 50);

        // 应该截断了工具结果
        assert!(truncated > 0);
        // 工具消息内容应包含截断标记
        let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
        assert!(tool_msg.content.contains("[工具输出已截断"));
        // 系统消息不应被截断
        let sys_msg = messages.iter().find(|m| m.role == "system").unwrap();
        assert_eq!(sys_msg.content, "系统指令");
    }

    #[test]
    fn test_apply_tool_result_budget_skips_short_output() {
        let mut messages = vec![
            ChatMessage::tool_result("call_1", "短内容"),
        ];

        let truncated = ContextManager::apply_tool_result_budget(&mut messages, 1000);

        // 短内容不应被截断
        assert_eq!(truncated, 0);
        assert_eq!(messages[0].content, "短内容");
    }

    #[test]
    fn test_snip_compact_if_needed_preserves_recent() {
        let mut messages: Vec<ChatMessage> = (0..120)
            .map(|i| {
                if i % 3 == 0 {
                    ChatMessage::user(format!("用户消息 {}", i))
                } else if i % 3 == 1 {
                    ChatMessage::assistant(format!("助手回复 {}", i))
                } else {
                    ChatMessage::tool_result(format!("call_{}", i), format!("工具结果 {}", i))
                }
            })
            .collect();

        // 插入系统消息
        messages.insert(0, ChatMessage::system("系统指令"));

        let result = ContextManager::snip_compact_if_needed(&mut messages, 100, 20);

        assert!(result);
        // 系统消息应保留
        assert!(messages.iter().any(|m| m.role == "system" && m.content == "系统指令"));
        // 消息数应减少
        assert!(messages.len() < 121);
    }

    #[test]
    fn test_snip_compact_if_needed_no_op_when_under_limit() {
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好！"),
        ];

        let result = ContextManager::snip_compact_if_needed(&mut messages, 100, 20);

        assert!(!result);
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn test_microcompact_messages_compresses_long_tool_output() {
        // 创建一个超过 2000 字符的工具输出（超过 100 行）
        let long_output: String = (0..150)
            .map(|i| format!("第 {} 行输出内容", i))
            .collect::<Vec<_>>()
            .join("\n");

        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::tool_result("call_1", long_output.clone()),
        ];

        let saved = ContextManager::microcompact_messages(&mut messages);

        // 应该有压缩效果
        assert!(saved > 0);
        // 工具消息内容应被压缩
        let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
        assert!(tool_msg.content.len() < long_output.len());
    }

    #[test]
    fn test_microcompact_messages_skips_short_output() {
        let mut messages = vec![
            ChatMessage::tool_result("call_1", "短内容"),
        ];

        let saved = ContextManager::microcompact_messages(&mut messages);

        assert_eq!(saved, 0);
        assert_eq!(messages[0].content, "短内容");
    }

    #[test]
    fn test_compact_pipeline_layer1_only() {
        let budget = TokenBudget::default();
        let mut ctx = ContextManager::new(budget, 150_000);

        // 只有一条超长工具结果，其他正常
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::tool_result("call_1", "a".repeat(100_000)),
        ];

        let result = ctx.compact_pipeline(&mut messages);

        // 第 1 层应该截断工具结果
        assert!(result.tool_result_truncated > 0);
        // 第 2 层不应触发（消息数少）
        assert!(!result.snip_compacted);
    }

    #[test]
    fn test_compact_pipeline_all_layers() {
        let budget = TokenBudget::for_model(10_000); // 小窗口，容易触发各层
        let mut ctx = ContextManager::new(budget, 8_000);

        // 创建大量消息和超长工具输出
        let mut messages = vec![ChatMessage::system("系统指令")];
        for i in 0..50 {
            messages.push(ChatMessage::user(format!("用户消息 {}", i)));
            messages.push(ChatMessage::assistant(format!("助手回复 {}", i)));
            messages.push(ChatMessage::tool_result(
                format!("call_{}", i),
                "x".repeat(500),
            ));
        }

        let result = ctx.compact_pipeline(&mut messages);

        // 至少第 1 层或第 3 层应该有效果
        assert!(result.tool_result_truncated > 0 || result.microcompact_saved > 0 || result.snip_compacted);
    }

    #[test]
    fn test_content_char_boundary_ascii() {
        let s = "hello world";
        assert_eq!(content_char_boundary(s, 5), 5);
        assert_eq!(content_char_boundary(s, 100), 11);
    }

    #[test]
    fn test_content_char_boundary_cjk() {
        let s = "你好世界";
        // "你" 是 3 字节 UTF-8，截断到 4 字节应回退到 3
        assert_eq!(content_char_boundary(s, 4), 3);
        assert_eq!(content_char_boundary(s, 6), 6);
    }

    #[test]
    fn test_microcompact_tool_output_search_results() {
        // 搜索结果：包含 "match" 关键词，超过 50 行
        let content: String = (0..80)
            .map(|i| {
                if i % 5 == 0 {
                    format!("match: 文件 {}: 匹配内容", i)
                } else {
                    format!("上下文行 {}", i)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let result = microcompact_tool_output(&content);

        assert!(result.contains("微压缩"));
        assert!(result.len() < content.len());
    }

    #[test]
    fn test_microcompact_tool_output_long_command() {
        // 命令输出：超过 100 行
        let content: String = (0..150)
            .map(|i| format!("输出行 {}", i))
            .collect::<Vec<_>>()
            .join("\n");

        let result = microcompact_tool_output(&content);

        assert!(result.contains("已省略"));
        assert!(result.len() < content.len());
    }

    #[test]
    fn test_microcompact_tool_output_generic() {
        // 通用内容：超过 5000 字符但不超过 100 行
        let content = "a".repeat(8000);

        let result = microcompact_tool_output(&content);

        assert!(result.contains("微压缩"));
        assert!(result.len() < content.len());
    }

    #[test]
    fn test_microcompact_tool_output_short() {
        // 短内容：不需要压缩
        let content = "短内容";

        let result = microcompact_tool_output(&content);

        assert_eq!(result, content);
    }

    #[test]
    fn test_token_budget_new_fields_default() {
        let budget = TokenBudget::default();
        assert_eq!(budget.max_tool_result_chars, 50_000);
        assert_eq!(budget.max_messages, 100);
        assert_eq!(budget.keep_recent_count, 20);
    }

    #[test]
    fn test_token_budget_for_model_new_fields() {
        let budget = TokenBudget::for_model(200_000);
        assert!(budget.max_tool_result_chars > 0);
        assert!(budget.max_messages >= 20);
        assert!(budget.keep_recent_count >= 4);
    }

    #[test]
    fn test_pipeline_compaction_result_default() {
        let result = PipelineCompactionResult::default();
        assert_eq!(result.tool_result_truncated, 0);
        assert!(!result.snip_compacted);
        assert_eq!(result.microcompact_saved, 0);
        assert!(!result.llm_compacted);
    }
}