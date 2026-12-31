// =============================================================================
// SinoCode Tools - 通用类型定义
// =============================================================================
// 定义工具系统的核心数据类型：
// - Tool: 工具定义（名称、描述、参数 Schema）
// - ToolResult: 工具执行结果
// - ToolCategory: 工具分类
// - RiskLevel: 操作风险等级
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

// =============================================================================
// 检查点回调 trait
// =============================================================================

/// 检查点回调 trait
///
/// 定义工具执行器在写操作前创建检查点的接口。
/// 由 sinocode-core 的 CheckpointManager 实现，
/// 通过依赖倒置避免 sinocode-tools 对 sinocode-core 的循环依赖。
#[async_trait::async_trait]
// async_trait 展开后返回 `Pin<Box<dyn Future>>`，该类型本身就是 must_use，而源码里并没有可删的
// `#[must_use]`——只能放行。
#[allow(clippy::double_must_use)]
pub trait CheckpointCallback: Send + Sync {
    /// 在写操作前创建检查点
    ///
    /// # 参数
    /// - `description`: 检查点描述
    /// - `affected_files`: 受影响的文件路径列表
    async fn create_checkpoint_before_write(&self, description: &str, affected_files: Vec<String>);
}

// =============================================================================
// 会话历史检索 trait
// =============================================================================

/// 会话历史检索回调 trait
///
/// 定义工具执行器从持久化会话数据中读取历史消息的接口
/// （list_sessions / read_session_history）。
/// 由 sinocode-core 的 SessionStore 实现，
/// 通过依赖倒置避免 sinocode-tools 对 sinocode-core 的循环依赖。
///
/// 为什么需要这个：上下文压缩后，早期消息可能被摘要/裁剪，
/// 模型若需回忆"P0/P1/P2 完整列表"等已在压缩中丢失的细节，
/// 可调用 read_session_history 从持久化 JSON（含压缩前 events 原文）中直接读取。
#[async_trait::async_trait]
// async_trait 展开后返回 `Pin<Box<dyn Future>>`，该类型本身就是 must_use，而源码里并没有可删的
// `#[must_use]`——只能放行。
#[allow(clippy::double_must_use)]
pub trait SessionHistorySearcher: Send + Sync {
    /// 按时间顺序直接读取会话历史消息（原始内容，不经关键词过滤）。
    ///
    /// 最可靠的"回忆"方式——当你忘记用户最初的完整任务清单时，
    /// 不要猜测关键词去搜，直接读取消息从头到尾浏览。
    ///
    /// # 参数
    /// - `session_id`: 可选，指定会话 ID；None 时按更新时间倒序从最新开始读
    /// - `scope`: 可选，"messages"（当前工作视图）/ "events"（含压缩前原文，更完整）/ "all"（默认，优先 events，fallback messages）
    /// - `from_offset`: 可选，从第几条开始（0-based，默认 0）
    /// - `count`: 可选，读多少条（默认 30，最大 100）
    /// - `role_filter`: 可选，只看 user/assistant/tool 角色
    /// - `max_fallback_sessions`: 可选（默认 3）。当不指定 session_id 时，从最新 session 开始读，
    ///   若返回空则自动读次新的，最多尝试多少个后停止。设为 0 表示只读最新一个。
    ///   这避免了模型需要先调 list_sessions 再调多次 read_session_history 才能找到目标会话的低效。
    ///
    /// # 返回
    /// 格式化的消息列表文本；若遍历所有 fallback 会话都无内容，返回说明文本。
    async fn read_history(
        &self,
        session_id: Option<&str>,
        scope: Option<&str>,
        from_offset: usize,
        count: usize,
        role_filter: Option<&str>,
        max_fallback_sessions: usize,
    ) -> String;

    /// 列出最近活跃的会话（供 read_history 选择 session_id）。
    ///
    /// # 参数
    /// - `limit`: 最多列出多少个（默认 10，最大 30）
    ///
    /// # 返回
    /// 格式化的会话列表文本（id、标题、最后更新时间、消息数），空字符串表示无会话。
    async fn list_sessions(&self, limit: usize) -> String;
}

// =============================================================================
// Skill 加载器 trait
// =============================================================================

/// Skill 元数据（工具层抽象，避免 sinocode-tools 对 sinocode-plugins 的循环依赖）
///
/// 仅包含 Prompt 注入和工具展示所需的元数据字段。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SkillMetadataInfo {
    /// Skill 名称（唯一标识）
    pub name: String,
    /// Skill 描述（精简为"何时使用我"）
    pub description: String,
    /// 分类标签
    pub tags: Vec<String>,
    /// 触发条件
    pub triggers: Vec<String>,
    /// 是否禁止模型自动调用
    pub disable_model_invocation: bool,
}

/// Skill 加载结果（工具层抽象）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SkillLoadedContent {
    /// Skill 名称
    pub name: String,
    /// SKILL.md 正文内容（去除 front matter）
    pub body: String,
    /// 支持文件路径列表
    pub supporting_files: Vec<String>,
    /// 脚本路径列表
    pub scripts: Vec<String>,
    /// SKILL.md 的绝对路径（可选）。
    ///
    /// 用于按需 MCP 激活：宿主据此反推技能所属插件包
    /// （`.../plugins/<pkg>/skills/...`）并懒连接该包声明的 MCP 服务器。
    #[serde(default)]
    pub file_path: Option<String>,
}

/// Skill 加载器 trait
///
/// 定义工具执行器按需加载 Skill 完整内容的接口。
/// 由 sinocode-plugins 的 PluginRuntime 实现，
/// 通过依赖倒置避免 sinocode-tools 对 sinocode-plugins 的循环依赖。
pub trait SkillLoader: Send + Sync {
    /// 列出所有 Skill 的元数据
    fn list_skill_metadata(&self) -> Vec<SkillMetadataInfo>;

    /// 按需加载指定 Skill 的完整内容
    ///
    /// # 参数
    /// - `skill_name`: Skill 名称
    ///
    /// # 返回
    /// Skill 的完整内容（正文 + 支持文件列表 + 脚本列表）
    fn load_skill_content(&self, skill_name: &str) -> Result<SkillLoadedContent, String>;
}

// =============================================================================
// 工具定义
// =============================================================================

/// 工具定义
///
/// 每个工具都有一个唯一的名称、描述和参数 Schema。
/// 工具名称建议使用前缀分层命名，如 `file_read`、`git_commit`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    /// 工具名称（唯一标识，建议使用前缀分层命名）
    pub name: String,

    /// 工具描述（精简为"何时使用"，而非"是什么"）
    pub description: String,

    /// 参数定义（JSON Schema 格式）
    pub parameters: serde_json::Value,

    /// 结构化输出 Schema（JSON Schema，可选）。
    ///
    /// 描述 [`ToolExecutionResult::structured_content`] 的形状，供上层校验与
    /// 前端按工具类型渲染。**不会随工具定义发给模型**（模型只看到
    /// name / description / parameters，见 `sinocode_core::convert::tool_to_definition`）。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub output_schema: Option<serde_json::Value>,

    /// 工具分类
    pub category: ToolCategory,

    /// 操作风险等级
    pub risk_level: RiskLevel,

    /// 是否支持并行执行
    pub parallelizable: bool,

    /// 是否需要用户确认
    pub requires_approval: bool,

    /// 工具版本
    pub version: String,

    /// 工具权限策略
    #[serde(default)]
    pub permission_policy: PermissionPolicy,

    /// 工具默认超时时间（秒）
    #[serde(default = "default_timeout_secs")]
    pub default_timeout_secs: u64,

    /// 自定义工具的执行命令（仅用于 Custom 类别工具）
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub custom_command: Option<String>,

    /// 自定义工具的命令参数模板（仅用于 Custom 类别工具，支持 {{param}} 占位符）
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub custom_args: Option<Vec<String>>,

    /// 工具使用次数（线程安全计数器）
    #[serde(skip)]
    pub usage_count: Arc<AtomicU64>,

    /// 工具最后使用时间
    #[serde(skip)]
    pub last_used: Arc<Mutex<Option<SystemTime>>>,

    /// 工具使用指南一句话（注入系统提示词 Tier1，Pi 式 promptSnippet）
    /// 说明"这个工具做什么 + 什么时候用"，比 description 更精简
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub system_prompt_snippet: Option<String>,

    /// 工具使用指南 bullet points（注入系统提示词 Tier1，Pi 式 promptGuidelines）
    /// 每个工具 2-3 条关键规则，帮助模型正确调用。精简、明确、不啰嗦
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub usage_guidelines: Vec<String>,

    /// 是否对 LLM 隐藏（标记为 true 的工具仍在 registry 里，executor 能 dispatch，
    /// 但不会出现在给模型的 ToolDefinition 列表里）。用于渐进式废弃工具：
    /// executor 保留兼容性但 LLM 看不到，不会主动调用。
    /// 典型场景：search_content → search_files、git_status → run_command 等。
    #[serde(default)]
    pub hidden_from_llm: bool,

    /// 是否为「延迟工具」（v1.0.440）。
    ///
    /// 延迟工具注册在独立的延迟池里，**不进模型可见清单**，因此其 schema
    /// （name + description + parameters）不占每轮输入 token。系统提示词里
    /// 只保留一行「名称 + 一句话用途」的索引；模型直接按名字调用时，
    /// executor 会**当场装载**并立即执行（不额外多一轮），装载后该工具
    /// 进入常规清单，后续轮次正常携带完整 schema。
    ///
    /// 适用对象：低频但一旦需要就不可或缺的能力（script / web_search /
    /// web_fetch / run_subagents_parallel / 会话历史工具）。
    #[serde(default)]
    pub deferred: bool,

    /// MCP 工具的**远端原始工具名**（仅 MCP 类别有值）。
    ///
    /// 注册名是 `mcp__{清洗后服务器名}__{清洗后工具名}`，清洗会把不同远端名压成
    /// 同一个注册名，重名时还会追加 hash 后缀。执行器必须按本字段回远端调用：
    /// 从注册名反推会把清洗结果/后缀当成远端工具名，远端无此工具，调用必失败。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mcp_remote_name: Option<String>,
}

/// 默认工具超时时间（秒）
fn default_timeout_secs() -> u64 {
    120
}

impl Tool {
    /// 创建新的工具定义
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        category: ToolCategory,
        risk_level: RiskLevel,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters: serde_json::json!({}),
            output_schema: None,
            category,
            risk_level,
            parallelizable: true,
            requires_approval: matches!(risk_level, RiskLevel::High | RiskLevel::Dangerous),
            version: "1.0.0".to_string(),
            permission_policy: PermissionPolicy::default(),
            default_timeout_secs: 120,
            custom_command: None,
            custom_args: None,
            usage_count: Arc::new(AtomicU64::new(0)),
            last_used: Arc::new(Mutex::new(None)),
            system_prompt_snippet: None,
            usage_guidelines: Vec::new(),
            hidden_from_llm: false,
            deferred: false,
            mcp_remote_name: None,
        }
    }

    /// 登记 MCP 远端原始工具名（执行器回远端调用时的唯一权威）
    pub fn with_mcp_remote_name(mut self, remote_name: impl Into<String>) -> Self {
        self.mcp_remote_name = Some(remote_name.into());
        self
    }

    /// 对 LLM 隐藏此工具（渐进式废弃场景：executor 保留兼容但 LLM 看不到）
    pub fn with_hidden_from_llm(mut self) -> Self {
        self.hidden_from_llm = true;
        self
    }

    /// 标记为「延迟工具」（v1.0.440）
    ///
    /// 延迟工具不进模型可见清单（schema 不占输入 token），只在系统提示词
    /// 里留一行索引；模型按名字调用时由 executor 当场装载并执行。
    pub fn with_deferred(mut self) -> Self {
        self.deferred = true;
        self
    }

    /// 设置参数 Schema
    pub fn with_parameters(mut self, params: serde_json::Value) -> Self {
        self.parameters = params;
        self
    }

    /// 设置是否可并行
    pub fn with_parallelizable(mut self, parallelizable: bool) -> Self {
        self.parallelizable = parallelizable;
        self
    }

    /// 设置是否需要审批
    pub fn with_approval(mut self, requires_approval: bool) -> Self {
        self.requires_approval = requires_approval;
        self
    }

    /// 设置权限策略
    pub fn with_permission_policy(mut self, policy: PermissionPolicy) -> Self {
        self.permission_policy = policy;
        self
    }

    /// 设置工具默认超时时间（秒）
    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.default_timeout_secs = secs;
        self
    }

    /// 设置自定义工具的执行命令（仅用于 Custom 类别工具）
    pub fn with_custom_command(mut self, command: impl Into<String>) -> Self {
        self.custom_command = Some(command.into());
        self
    }

    /// 设置自定义工具的命令参数模板（仅用于 Custom 类别工具）
    pub fn with_custom_args(mut self, args: Vec<String>) -> Self {
        self.custom_args = Some(args);
        self
    }

    /// 设置工具系统提示词贡献一句话（注入 Tier1，Pi 式 promptSnippet）
    pub fn with_system_prompt_snippet(mut self, snippet: impl Into<String>) -> Self {
        self.system_prompt_snippet = Some(snippet.into());
        self
    }

    /// 设置工具使用指南 bullet points（注入 Tier1，Pi 式 promptGuidelines）
    /// 每个工具 2-3 条精简规则，帮助模型正确调用
    pub fn with_usage_guidelines(
        mut self,
        guidelines: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.usage_guidelines = guidelines.into_iter().map(Into::into).collect();
        self
    }

    /// 声明结构化输出 Schema（JSON Schema）
    pub fn with_output_schema(mut self, schema: serde_json::Value) -> Self {
        self.output_schema = Some(schema);
        self
    }
}

// =============================================================================
// 工具分类
// =============================================================================

/// 工具分类
///
/// 用于组织和筛选工具，帮助模型更好地理解工具用途。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolCategory {
    /// 文件系统操作
    FileSystem,
    /// 命令执行
    Command,
    /// 代码分析（LSP）
    CodeAnalysis,
    /// Git 版本控制
    Git,
    /// 网络操作
    Network,
    /// 项目管理
    ProjectManagement,
    /// 用户交互
    UserInteraction,
    /// 系统信息
    System,
    /// MCP 外部工具
    Mcp,
    /// 自定义分类
    Custom(String),
}

// =============================================================================
// 自定义工具配置
// =============================================================================

/// 自定义工具配置
///
/// 从配置文件加载的自定义工具定义，允许用户注册自定义的命令行工具。
/// 配置示例（TOML）：
/// ```toml
/// [[custom_tools]]
/// name = "lint_check"
/// description = "运行项目 linter 检查代码风格"
/// command = "cargo"
/// args = ["clippy", "--", "-D", "warnings"]
/// risk_level = "low"
/// parallelizable = true
/// timeout_secs = 60
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct CustomToolConfig {
    /// 工具名称（唯一标识）
    pub name: String,

    /// 工具描述（精简为"何时使用"）
    pub description: String,

    /// 执行命令（如 "cargo", "npm", "python" 等）
    pub command: String,

    /// 命令参数模板（支持 {{param}} 占位符，会从工具调用参数中替换）
    #[serde(default)]
    pub args: Vec<String>,

    /// 参数 JSON Schema（定义工具接受的参数）
    #[serde(default)]
    pub parameters: Option<serde_json::Value>,

    /// 风险等级（"low", "medium", "high", "dangerous"）
    #[serde(default = "default_custom_risk_level")]
    pub risk_level: String,

    /// 是否可并发执行
    #[serde(default = "default_custom_parallelizable")]
    pub parallelizable: bool,

    /// 超时时间（秒）
    #[serde(default = "default_custom_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_custom_risk_level() -> String {
    "medium".to_string()
}

fn default_custom_parallelizable() -> bool {
    false
}

fn default_custom_timeout_secs() -> u64 {
    120
}

// =============================================================================
// 风险等级
// =============================================================================

/// 操作风险等级
///
/// 决定操作的审批策略：
/// - Low: 只读操作，自动通过
/// - Medium: 修改文件，首次确认后后续自动
/// - High: 系统级操作，每次确认
/// - Dangerous: 破坏性操作，强制阻断
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskLevel {
    /// 低风险：只读操作（如读取文件、搜索代码）
    Low,
    /// 中风险：修改文件（如编辑文件、git commit）
    Medium,
    /// 高风险：系统级操作（如执行 shell 命令、网络请求）
    High,
    /// 危险：破坏性操作（如 rm -rf、修改系统配置）
    Dangerous,
}

// =============================================================================
// 工具权限策略
// =============================================================================

/// 工具权限策略
///
/// 决定工具在执行时是否需要用户确认：
/// - Auto: 自动允许
/// - Confirm: 需要确认
/// - Deny: 禁止
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum PermissionPolicy {
    /// 自动允许
    #[default]
    Auto,
    /// 需要确认
    Confirm,
    /// 禁止
    Deny,
}

// =============================================================================
// 工具使用统计
// =============================================================================

/// 工具使用统计信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolUsageStat {
    /// 工具名称
    pub name: String,
    /// 使用次数
    pub usage_count: u64,
    /// 最后使用时间（Unix 时间戳，秒）
    pub last_used: Option<u64>,
}

// =============================================================================
// 工具执行结果
// =============================================================================

/// 工具返回的图片
///
/// 支持截图、图表、渲染结果等图片输出，作为工具返回值的一等公民。
/// data 为 base64 编码的图片数据，media_type 为 MIME 类型。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolImage {
    /// MIME 类型（如 "image/png"、"image/jpeg"）
    pub media_type: String,
    /// base64 编码的图片数据
    pub data: String,
}

impl ToolImage {
    /// 创建新的工具图片
    pub fn new(media_type: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            media_type: media_type.into(),
            data: data.into(),
        }
    }

    /// 从文件路径加载图片（读取并 base64 编码）
    pub fn from_file(path: &std::path::Path) -> Result<Self, std::io::Error> {
        let data = std::fs::read(path)?;
        let media_type = match path.extension().and_then(|s| s.to_str()) {
            Some("png") => "image/png",
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            _ => "application/octet-stream",
        };
        Ok(Self {
            media_type: media_type.to_string(),
            data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &data),
        })
    }

    /// data URI 形式（"data:image/png;base64,..."）
    pub fn to_data_uri(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.data)
    }
}

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExecutionResult {
    /// 是否成功
    pub success: bool,

    /// 工具名称
    pub tool_name: String,

    /// 结果内容（成功时）
    pub content: Option<String>,

    /// 错误信息（失败时）
    pub error: Option<String>,

    /// 机器可读错误码（对标 DSH `tool/result` 的 `error.code`）。
    ///
    /// 失败路径自动从错误消息推断一个稳定码；也可用 `failure_with_code`
    /// 显式覆盖。成功时为 `None`。旧日志/旧 RPC 无此字段，`serde(default)`
    /// 保证兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,

    /// 执行耗时（毫秒）
    pub duration_ms: u64,

    /// 额外元数据
    pub metadata: HashMap<String, String>,

    /// 结构化细节（可选，供 UI / 观察者消费，**不进入模型上下文**）。
    ///
    /// 与 [`Self::metadata`]（扁平字符串键值）不同，这里可以携带任意 JSON
    /// 结构（退出码、耗时、变更文件列表等），供前端按工具类型渲染卡片。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,

    /// 机器可读的结构化结果（可选）。
    ///
    /// 存在时由 AgentLoop 以 JSON 文本追加进模型可见的工具结果（与自然语言
    /// 摘要并存），让模型能解析精确字段而不必从散文里猜。
    /// 形状由 [`Tool::output_schema`] 声明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<serde_json::Value>,

    /// 执行后是否终止当前工具循环（Pi 的 `terminate`）。
    ///
    /// 置为 true 时，本批次剩余的工具调用不再执行，控制权直接回到模型收尾。
    /// 供「提问 / 提交计划 / 等待用户输入」这类必须中断后续动作的工具使用。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminate: bool,

    /// 结果标题（可选，供 UI 展示）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// 图片列表（可选）
    /// 支持工具返回截图、图表等图片输出
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ToolImage>,

    /// 后台进程 ID（可选）。当命令被转入后台执行（run_in_background /
    /// timeout_to_background / 空闲超时自动转后台）时为 Some(id)，
    /// 供 agent 层据此挂接后台看护轮询；非后台返回为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_id: Option<u64>,

    /// 异步工具标记（可选）。Some 表示本次调用已转入**后台执行**，
    /// `content` 只是给模型的**占位说明**，真正的结果会在后台任务完成时
    /// 由 AgentLoop 就地回填到同一条 tool_result 消息（见 `AsyncPending` 与 async_tool 模块）。
    ///
    /// 与设计约束的关系：OpenAI 兼容协议下，assistant 的每个 tool_call
    /// 必须有且仅有一条对应 tool 消息，所以「边跑边给模型发多条结果」
    /// 不可行；但**该条消息的内容可以随时改写**，这就是「占位 + 回填」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub async_pending: Option<AsyncPending>,
}

/// 异步工具的后台任务描述（挂在 [`ToolExecutionResult::async_pending`] 上）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncPending {
    /// 后台任务标识（子代理批次 id / 后台进程 id 等），用于日志与 UI 关联
    pub task_id: String,
    /// 人类可读标签，如 "4 个子代理并行执行"
    pub label: String,
    /// 最长等待时间（秒）。0 = 不限，由 AgentLoop 侧的兜底上限接管。
    #[serde(default)]
    pub max_wait_secs: u64,
}

/// 从错误消息推断稳定机器码。
///
/// 对标 DSH 的 `INVALID_ARGS` / `FS_NOT_FOUND` / `PERMISSION_DENIED` 等
/// `tool/result.error.code`。这是**兜底分类**：能拿到 `ToolError` 类型的
/// 调用点应优先用 `failure_with_code` 显式指定；这里只服务大量现存的字符串
/// 失败路径，避免一次改完所有失败点。
pub fn infer_error_code(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    // 危险命令硬拒的固定前缀最先判定：命令文本里的「参数/超时」字样
    // 不得把权限拒绝误推成 INVALID_ARGS/TIMEOUT（2026-12-10 会话）。
    if lower.contains("危险命令被阻止") {
        return "PERMISSION_DENIED";
    }
    if lower.contains("invalid arg")
        || lower.contains("missing required")
        || lower.contains("需要非空")
        || lower.contains("参数")
        || lower.contains("invalid json")
    {
        "INVALID_ARGS"
    } else if lower.contains("rate limit")
        || lower.contains("429")
        || lower.contains("too many requests")
    {
        "RATE_LIMITED"
    } else if lower.contains("timeout") || lower.contains("超时") || lower.contains("timed out") {
        "TIMEOUT"
    } else if lower.contains("cancel") || lower.contains("取消") {
        "CANCELLED"
    } else if lower.contains("permission")
        || lower.contains("denied")
        || lower.contains("拒绝")
        || lower.contains("forbidden")
        || lower.contains("unauthorized")
        || lower.contains("sandbox")
    {
        "PERMISSION_DENIED"
    } else if lower.contains("not found")
        || lower.contains("不存在")
        || lower.contains("no such file")
        || lower.contains("未找到")
    {
        "NOT_FOUND"
    } else if lower.contains("dns")
        || lower.contains("connection refused")
        || lower.contains("network")
        || lower.contains("network unreachable")
        || lower.contains("web fetch")
    {
        "NETWORK_ERROR"
    } else {
        "EXECUTION_FAILED"
    }
}

impl ToolExecutionResult {
    /// 创建成功结果
    pub fn success(tool_name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            success: true,
            tool_name: tool_name.into(),
            content: Some(content.into()),
            error: None,
            error_code: None,
            duration_ms: 0,
            metadata: HashMap::new(),
            details: None,
            structured_content: None,
            terminate: false,
            title: None,
            images: Vec::new(),
            background_id: None,
            async_pending: None,
        }
    }

    /// 创建失败结果，并从错误消息推断稳定错误码。
    pub fn failure(tool_name: impl Into<String>, error: impl Into<String>) -> Self {
        let error = error.into();
        let code = infer_error_code(&error);
        Self {
            success: false,
            tool_name: tool_name.into(),
            content: None,
            error: Some(error),
            error_code: Some(code.to_string()),
            duration_ms: 0,
            metadata: HashMap::new(),
            details: None,
            structured_content: None,
            terminate: false,
            title: None,
            images: Vec::new(),
            background_id: None,
            async_pending: None,
        }
    }

    /// 创建失败结果并显式指定错误码。
    pub fn failure_with_code(
        tool_name: impl Into<String>,
        error: impl Into<String>,
        code: impl Into<String>,
    ) -> Self {
        let mut result = Self::success(tool_name, "");
        result.success = false;
        result.content = None;
        result.error = Some(error.into());
        result.error_code = Some(code.into());
        result
    }

    /// 覆盖错误码（用于推断不准确时显式指定）。
    pub fn with_error_code(mut self, code: impl Into<String>) -> Self {
        self.error_code = Some(code.into());
        self
    }

    /// 设置执行耗时
    pub fn with_duration(mut self, ms: u64) -> Self {
        self.duration_ms = ms;
        self
    }

    /// 标记为异步工具：本次调用转入后台，`content` 为占位说明，
    /// 真实结果由 AgentLoop 在后台任务完成时回填。
    pub fn with_async_pending(mut self, pending: AsyncPending) -> Self {
        self.async_pending = Some(pending);
        self
    }

    /// 是否为异步（后台执行中）的工具结果
    pub fn is_async_pending(&self) -> bool {
        self.async_pending.is_some()
    }

    /// 预压缩结果内容，减少 token 消耗
    ///
    /// 对大型文本结果进行快速预压缩：
    /// - 折叠多余空行（3+ 连续空行 → 1 个）
    /// - 移除每行尾部空白
    /// - 超过 1000 字符时才处理，小结果跳过
    pub fn pre_compress(mut self) -> Self {
        const COMPRESS_THRESHOLD: usize = 1000;
        const MAX_CONSECUTIVE_BLANKS: usize = 1;

        if let Some(ref mut c) = self.content {
            if c.len() > COMPRESS_THRESHOLD {
                let mut compressed = String::with_capacity(c.len());
                let mut consecutive_blanks = 0usize;

                for line in c.lines() {
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() {
                        consecutive_blanks += 1;
                        if consecutive_blanks <= MAX_CONSECUTIVE_BLANKS {
                            compressed.push('\n');
                        }
                    } else {
                        consecutive_blanks = 0;
                        compressed.push_str(trimmed);
                        compressed.push('\n');
                    }
                }

                if compressed.ends_with('\n') {
                    compressed.pop();
                }

                *c = compressed;
            }
        }

        if let Some(ref mut e) = self.error {
            if e.len() > COMPRESS_THRESHOLD {
                let mut compressed = String::with_capacity(e.len());
                let mut consecutive_blanks = 0usize;

                for line in e.lines() {
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() {
                        consecutive_blanks += 1;
                        if consecutive_blanks <= MAX_CONSECUTIVE_BLANKS {
                            compressed.push('\n');
                        }
                    } else {
                        consecutive_blanks = 0;
                        compressed.push_str(trimmed);
                        compressed.push('\n');
                    }
                }

                if compressed.ends_with('\n') {
                    compressed.pop();
                }

                *e = compressed;
            }
        }

        self
    }

    /// 设置结果标题
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 添加图片
    pub fn with_image(mut self, image: ToolImage) -> Self {
        self.images.push(image);
        self
    }

    /// 添加多张图片
    pub fn with_images(mut self, images: Vec<ToolImage>) -> Self {
        self.images.extend(images);
        self
    }

    /// 附加结构化细节（仅 UI / 观察者可见，不进入模型上下文）
    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    /// 附加机器可读的结构化结果（会并入模型可见的工具结果文本）
    pub fn with_structured_content(mut self, content: serde_json::Value) -> Self {
        self.structured_content = Some(content);
        self
    }

    /// 标记执行后终止当前工具循环
    pub fn with_terminate(mut self) -> Self {
        self.terminate = true;
        self
    }
}

// =============================================================================
// 撤销操作
// =============================================================================

/// 撤销操作
///
/// 记录写操作的反向操作，用于细粒度撤销。
/// 与检查点（checkpoint）不同，撤销操作是工具级别的，
/// 可以精确回退单个工具调用的影响。
#[derive(Debug, Clone)]
pub enum UndoAction {
    /// 写操作前后的完整字节快照（撤销=恢复 before，重做=恢复 after）
    ///
    /// 为什么不存 `old_str`/`new_str` 反向替换（2026-12-15 审计 r3）：
    /// 1. 旧 `EditFile` 用 `content.replacen(&new_str, &old_str, 1)` 撤销，
    ///    改的是**全文件第一处**命中——被编辑片段在文件中重复出现时位置错
    ///    （反例：原文 `X\nY`，old=Y new=X，撤销后得 `Y\nX`）；
    /// 2. 旧 `WriteFile` 只存操作前内容，redo 恒返回「无法重做」；
    /// 3. 字节快照天然保住 GBK 等非 UTF-8 编码、BOM 与 EOL（与 2026-11-21
    ///    「读文本失败被当成文件不存在→撤销删掉既有文件」缺陷同源）。
    FileSnapshot {
        file_path: String,
        /// 操作前内容；None 表示文件原本不存在（撤销=删除新建文件）
        before: Option<Vec<u8>>,
        /// 操作后内容；None 表示成功写入后未能读取（此时只可撤销、不可重做）
        after: Option<Vec<u8>>,
    },
}

// =============================================================================
// 后台进程状态
// =============================================================================

/// 后台进程状态
///
/// 用于 run_in_background 参数启动的命令的状态跟踪。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundProcessInfo {
    /// 进程 ID（内部递增 ID）
    pub id: u64,
    /// OS 进程 ID（v1.0.439：可用 taskkill / kill 终止，或用 tasklist / ps 查存活）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// 执行的命令
    pub command: String,
    /// 工作目录
    pub cwd: String,
    /// 已运行时长（秒）
    pub started_at: u64,
    /// 是否仍在运行
    pub running: bool,
    /// 退出码（如果已退出）
    pub exit_code: Option<i32>,
    /// 已捕获的 stdout 输出
    pub stdout: String,
    /// 已捕获的 stderr 输出
    pub stderr: String,
}

// =============================================================================
// 权限规则系统
// =============================================================================

/// 权限决策
///
/// 工具执行前的权限检查结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// 自动允许
    Allow,
    /// 自动拒绝
    Deny,
    /// 需要用户确认
    Ask,
    /// 使用默认行为（基于风险等级和工具配置）
    Default,
}

/// 权限规则集合
///
/// 对标 `allow` / `deny` / `ask` 权限系统。
/// 规则格式：`Tool` 或 `Tool(specifier)`
///
/// # 示例
/// ```text
/// use sinocode_tools::types::PermissionRules;
/// let mut rules = PermissionRules::default();
/// // 允许所有读取操作
/// rules.allow.push("Read".to_string());
/// // 拒绝写入 .env 文件
/// rules.deny.push("Write(.env)".to_string());
/// // 询问 git push 命令
/// rules.ask.push("Bash(git push:*)".to_string());
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionRules {
    /// 允许列表（自动通过）
    #[serde(default)]
    pub allow: Vec<String>,
    /// 拒绝列表（自动拒绝）
    #[serde(default)]
    pub deny: Vec<String>,
    /// 询问列表（需要用户确认）
    #[serde(default)]
    pub ask: Vec<String>,
}

impl PermissionRules {
    /// 创建空的权限规则
    pub fn new() -> Self {
        Self::default()
    }

    /// 检查工具调用是否被允许
    ///
    /// 返回权限决策：
    /// - `Deny` 优先级最高（安全第一）
    /// - `Allow` 次之
    /// - `Ask` 再次之
    /// - `Default` 使用默认行为
    pub fn check(&self, tool_name: &str, args: &serde_json::Value) -> PermissionDecision {
        // 1. 检查 deny 列表（最高优先级）
        for rule in &self.deny {
            if matches_rule(rule, tool_name, args) {
                return PermissionDecision::Deny;
            }
        }
        // 2. 检查 allow 列表
        for rule in &self.allow {
            if matches_rule(rule, tool_name, args) {
                return PermissionDecision::Allow;
            }
        }
        // 3. 检查 ask 列表
        for rule in &self.ask {
            if matches_rule(rule, tool_name, args) {
                return PermissionDecision::Ask;
            }
        }
        // 4. 默认行为
        PermissionDecision::Default
    }

    /// 从 JSON 加载权限规则
    pub fn from_json(json: &serde_json::Value) -> Self {
        let mut rules = Self::new();
        if let Some(obj) = json.as_object() {
            if let Some(allow) = obj.get("allow").and_then(|v| v.as_array()) {
                rules.allow = allow
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
            }
            if let Some(deny) = obj.get("deny").and_then(|v| v.as_array()) {
                rules.deny = deny
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
            }
            if let Some(ask) = obj.get("ask").and_then(|v| v.as_array()) {
                rules.ask = ask
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
            }
        }
        rules
    }
}

/// 检查规则是否匹配工具调用
fn matches_rule(rule: &str, tool_name: &str, args: &serde_json::Value) -> bool {
    // 解析规则：Tool 或 Tool(specifier)
    if let Some(pos) = rule.find('(') {
        let rule_tool = &rule[..pos];
        let specifier = rule[pos + 1..].trim_end_matches(')');
        if !matches_tool_name(rule_tool, tool_name) {
            return false;
        }
        matches_specifier(specifier, tool_name, args)
    } else {
        matches_tool_name(rule, tool_name)
    }
}

/// 检查工具名是否匹配（支持别名和通配符）
fn matches_tool_name(rule: &str, tool_name: &str) -> bool {
    if rule == "*" {
        return true;
    }
    let aliases = tool_aliases(tool_name);
    aliases
        .iter()
        .any(|a| *a == rule || a.eq_ignore_ascii_case(rule))
}

/// 工具名规范化（JC-IDEA-005）
///
/// 将模型返回的工具名（可能含命名空间前缀、Claude Code 别名、Anthropic OAuth
/// PascalCase 名）解析为 sinocode 注册表使用的规范内部名。
///
/// **处理顺序**：
/// 1. 剥离 `functions.` 前缀（OpenAI function-calling 命名空间，如 `functions.bash`）
/// 2. 别名映射（Claude Code 兼容别名 + Anthropic OAuth PascalCase 名）
///
/// 放在 `types` 而非 `Registry` 中，让低层 crate（如 config）能规范化工具名
/// 而不依赖完整工具子系统。
///
/// 未识别的名称原样返回，由调用方做后续的注册表匹配。
pub fn resolve_tool_name(name: &str) -> &str {
    // 1. 剥离 OpenAI function-calling 命名空间前缀（如 `functions.bash` → `bash`）
    //    仅剥离一次，`mcp.functions.bash` 不被处理（保留 MCP 命名空间）
    let name = name.strip_prefix("functions.").unwrap_or(name);

    // 2. 别名映射：Claude Code 兼容别名 + Anthropic OAuth PascalCase 名
    //    v1.0.388：废弃工具名的重写也统一收敛到这里（此前 executor 与 agent
    //    各维护一份，agent 预过滤层没有重写表，导致 grep_search 等在预过滤层
    //    就被判"工具不存在"，永远走不到 executor 的重写）。
    match name {
        // 文件系统工具
        "Read" | "read" | "file_read" | "read_file_lines" | "read_lines" => "read_file",
        // v1.0.655：write_file 收编进 edit_file（统一写文件工具）。
        // 原 write_file 的全文覆盖/新建语义保留为 edit_file 的 content 参数形态；
        // 此处把 write_file 及其全部旧别名改写到 edit_file，历史会话回放、
        // permissions.json、插件 matcher 里的 write_file 条目继续生效。
        "Edit" | "edit" | "file_edit" | "apply_patch" | "patch" | "multi_edit"
        | "multi_file_edit" | "insert_at_line" | "replace_lines" | "hash_edit"
        | "hashline_edit" | "Write" | "write" | "file_write" | "write_file" | "create_file"
        | "new_file" | "make_file" => "edit_file",
        // v1.0.405：delete_file / move_file 不再注册（文件删除/移动统一走 run_command，
        // 与 copy_file/git_* 同口径）；模型输出习惯旧名时改写到 run_command，
        // 缺 command 参数时的报错会引导模型改出正确的 shell 命令。
        "Delete" | "delete" | "remove_file" | "rm" | "rename" | "move" | "delete_file"
        | "move_file" => "run_command",
        "list_files" | "ls" => "list_directory",

        // 命令执行工具
        "Bash" | "bash" | "shell" | "shell_exec" | "Command" | "command" | "exec" | "execute" => {
            "run_command"
        }
        // 无专用工具的能力统一走 run_command
        "run_python" | "run_javascript" | "run_js" | "run_node" => "run_command",
        "copy_file" | "cp" | "create_directory" | "create_dir" | "create_folder" | "mkdir" => {
            "run_command"
        }

        // 搜索工具（含已废弃的内容搜索旧名）
        "Grep" | "grep" | "file_grep" | "grep_search" | "search_content" | "find"
        | "search_in_files" | "search_in_file" => "search_files",
        "Glob" | "glob" => "search_files",
        "search" => "search_files",

        // 网络工具（v1.0.405：web_fetch 恢复为独立规范工具，仅做别名规范化）
        "WebFetch" | "webfetch" => "web_fetch",
        "WebSearch" | "websearch" => "web_search",

        // Git 子命令全部走 run_command（专用 git_* 工具已移除）
        "Git" | "git" | "git_diff" | "git_status" | "git_log" | "git_show" | "git_branch"
        | "git_add" | "git_commit" | "git_stash" | "git_checkout" | "git_blame" | "git_push"
        | "git_pull" | "git_fetch" | "git_merge" | "git_rebase" | "git_reset" | "git_tag"
        | "git_remote" => "run_command",

        // 会话历史（旧名 → 新名）
        "search_session_history" => "read_session_history",

        // 截断结果恢复读取（Reasonix 旧名 → 规范名）
        "session_tool_result" => "read_tool_result",

        // 其他未识别的名称原样返回
        other => other,
    }
}

/// 获取工具名的所有可能别名
///
/// v1.0.405：随工具精简收窄——仅保留门禁后可达的规范工具名别名，删除以已下线
/// 规范名（delete_file/编辑族旧名/undo_edit/run_python/file_watch/git_*
/// 等）为键的臂：本函数仅被 matches_tool_name（权限规则匹配）调用，入参均为
/// registry 门禁之后的规范名，那些臂永不匹配（旧名在门禁前已由 resolve_tool_name
/// 改写，对应规则如需生效应配置改写后的规范名，如 run_command）。
fn tool_aliases(tool_name: &str) -> Vec<&str> {
    let mut aliases = vec![tool_name];
    match tool_name {
        "read_file" => aliases.extend_from_slice(&["Read", "read"]),
        // v1.0.655：write_file 收编进 edit_file，全部旧别名归一到 edit_file。
        "edit_file" => aliases.extend_from_slice(&[
            "Edit",
            "edit",
            "Write",
            "write",
            "write_file",
            "create_file",
            "new_file",
            "make_file",
            "file_write",
        ]),
        "run_command" => aliases.extend_from_slice(&[
            "Bash", "bash", "Command", "command", "shell", "exec", "execute",
        ]),
        "search_files" => aliases.extend_from_slice(&["Grep", "grep"]),
        "web_search" => aliases.extend_from_slice(&["WebSearch", "websearch"]),
        "list_available_tools" => {
            aliases.extend_from_slice(&["ListAvailableTools", "listTools", "list_tools"])
        }
        "list_mcp_servers" => {
            aliases.extend_from_slice(&["ListMcpServers", "listMcp", "mcp_servers"])
        }
        "read_tool_result" => aliases.extend_from_slice(&["session_tool_result"]),
        _ => {}
    }
    aliases
}

/// 检查 specifier 是否匹配工具参数
fn matches_specifier(specifier: &str, tool_name: &str, args: &serde_json::Value) -> bool {
    // 对于命令工具，specifier 匹配命令内容
    if matches!(
        tool_name,
        "run_command" | "Bash" | "bash" | "Command" | "command"
    ) {
        if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
            return glob_match(specifier, cmd);
        }
    }
    // 对于文件工具，specifier 匹配文件路径
    if let Some(path) = args.get("file_path").and_then(|v| v.as_str()) {
        return glob_match(specifier, path);
    }
    // 对于 move_file/copy_file，也检查 source/destination
    for key in &["source", "destination", "path"] {
        if let Some(p) = args.get(*key).and_then(|v| v.as_str()) {
            if glob_match(specifier, p) {
                return true;
            }
        }
    }
    // 对于其他工具，specifier 匹配任意字符串参数
    if let Some(obj) = args.as_object() {
        for value in obj.values() {
            if let Some(s) = value.as_str() {
                if glob_match(specifier, s) {
                    return true;
                }
            }
        }
    }
    false
}

/// 简单的 glob 匹配（支持 * 和 ? 以及 prefix:* 语法）
fn glob_match(pattern: &str, text: &str) -> bool {
    // 支持 `pattern:*` 语法（前缀匹配）
    if let Some(prefix) = pattern.strip_suffix(":*") {
        return text.starts_with(prefix);
    }
    glob_match_impl(pattern.as_bytes(), text.as_bytes())
}

fn glob_match_impl(pattern: &[u8], text: &[u8]) -> bool {
    let mut p = 0;
    let mut t = 0;
    let mut star_p: Option<usize> = None;
    let mut star_t = 0;

    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star_p = Some(p);
            star_t = t;
            p += 1;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

// =============================================================================
// 工具调用上下文
// =============================================================================

/// Windows 上 `run_command` / 后台命令使用的命令体系。
///
/// 默认 Git Bash（POSIX 语法）；用户可在设置中切回 PowerShell。
/// 非 Windows 平台忽略本设置，始终使用 `sh -c`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShellKind {
    /// Git Bash（默认）：`bash -c <脚本>`
    #[default]
    GitBash,
    /// PowerShell（优先 pwsh 7，回退 5.1）：`-EncodedCommand <UTF-16LE base64>`
    PowerShell,
}

impl ShellKind {
    /// 解析配置字符串；未知值回退到默认（Git Bash）。
    ///
    /// 宽容匹配是刻意的：配置常被手工编辑（`PowerShell 7`、`pwsh`、`posh`），
    /// 一个字母的拼写差异不该让命令体系静默变回 Git Bash。
    pub fn from_config(s: &str) -> Self {
        let normalized = s.trim().to_ascii_lowercase();
        if normalized.contains("powershell") || matches!(normalized.as_str(), "pwsh" | "posh") {
            Self::PowerShell
        } else {
            Self::GitBash
        }
    }

    /// 写入配置 / 传给前端的稳定值。
    pub fn as_config(self) -> &'static str {
        match self {
            Self::GitBash => "git_bash",
            Self::PowerShell => "powershell",
        }
    }
}

/// 交互式工具的 stdin 输入请求
///
/// 当工具（如 bash）检测到子进程需要 stdin 输入时，通过此结构体
/// 向前端发起请求。前端收到后展示输入框，用户输入完成后通过
/// `response_tx` 回传输入内容，工具将其写入子进程 stdin。
///
/// 设计要点：
/// - `request_id`: 唯一标识，用于匹配请求与响应
/// - `prompt`: 提示文本（如 "Password: "），前端可展示
/// - `is_password`: true 时前端用密码框遮蔽输入
/// - `response_tx`: oneshot channel，工具端持有 receiver 阻塞等待
pub struct StdinInputRequest {
    /// 唯一请求 ID（格式建议: "stdin-{tool_call_id}-{counter}"）
    pub request_id: String,
    /// 提示文本（如 "Password: "），前端展示给用户
    pub prompt: String,
    /// 是否为密码输入（true 时前端遮蔽输入字符）
    pub is_password: bool,
    /// oneshot channel sender，用于回传用户输入
    pub response_tx: tokio::sync::oneshot::Sender<String>,
}

/// 工具调用上下文
///
/// 包含工具执行时的环境信息，如工作目录、沙箱配置等。
#[derive(Clone, Serialize, Deserialize)]
pub struct ToolContext {
    /// 工作目录
    pub working_dir: String,

    /// 是否为 Plan Mode（只读）
    ///
    /// 使用 `Arc<RwLock<bool>>` 支持运行时切换（如 TUI Ctrl+P、REPL toggle），
    /// 避免 `Arc::get_mut` 在引用计数 > 1 时静默失败导致 plan_mode 无法同步。
    #[serde(skip)]
    pub plan_mode: Arc<RwLock<bool>>,

    /// 是否跳过审批
    pub skip_approval: bool,

    /// 权限模式：strict / recommended / relaxed / full
    /// 使用 Arc<RwLock<String>> 支持运行时在设置面板切换后热更新，
    /// 所有持有该上下文的 ToolExecutor 实例都会同步感知。
    #[serde(skip)]
    pub permission_mode: Arc<RwLock<String>>,

    /// 「低风险自动放行」开关（对应 `agent.auto_approve_low_risk`）。
    ///
    /// 与 `permission_mode` 共同决定宿主的审批阈值（见
    /// [`crate::executor::approval_threshold`]）：关掉时阈值收紧到 Medium，
    /// `write_file` / `edit_file` 这类写入也要用户确认。
    ///
    /// 为什么执行器需要知道它：`script` 内的嵌套调用**不经宿主审批条**，
    /// 若执行器只按 `requires_approval`（仅 High/Dangerous 为 true）判定，
    /// Medium 工具就会在脚本里不审批直接执行 —— 真实审批绕过。
    /// 同样用 `Arc<RwLock<_>>` 支持设置面板热更新。
    #[serde(skip)]
    pub auto_approve_low_risk: Arc<RwLock<bool>>,

    /// 超时时间（毫秒）
    pub timeout_ms: u64,

    /// 最大文件读取大小（字节），0 表示不限制
    pub max_file_read_size: usize,

    /// 命令执行超时（秒），0 表示使用 timeout_ms
    pub command_timeout_secs: u64,

    /// 命令"空闲超时"（秒）：只要命令有输出/进程存活就继续等待，
    /// 仅当连续 command_idle_timeout_secs 秒无任何输出时才判定为卡死，
    /// 自动转为后台进程而非直接终止。默认 28800（8 小时），合法区间 60..=28800。
    /// 使用 Arc<RwLock> 支持在设置面板热更新后即时生效。
    #[serde(skip)]
    pub command_idle_timeout_secs: Arc<RwLock<u64>>,

    /// Windows 上的默认命令体系（Git Bash / PowerShell）。
    /// 使用 Arc<RwLock> 支持设置面板切换后热更新，所有持有该上下文的
    /// ToolExecutor 实例同步感知；非 Windows 平台忽略。
    /// 与其它热更新字段一致用 `#[serde(skip)]`：反序列化取 Default（Git Bash），
    /// 不改变 ToolContext 的序列化形状。
    #[serde(skip)]
    pub default_shell: Arc<RwLock<ShellKind>>,

    /// OS 级沙箱配置（可选）
    pub os_sandbox_config: Option<sinocode_sandbox::OsSandboxConfig>,

    /// 检查点回调（可选，用于在写操作前自动创建检查点）
    ///
    /// 使用 `Arc<RwLock<>>` 包装以支持运行时设置：即使 ToolExecutor 被 `Arc` 包装
    /// 且引用计数 > 1，也能通过 `write()` 更新回调，避免 `Arc::get_mut` 静默失败。
    #[serde(skip)]
    pub checkpoint_callback: Arc<RwLock<Option<Arc<dyn CheckpointCallback>>>>,

    /// 会话历史检索器（可选，用于 list_sessions / read_session_history 工具）
    ///
    /// 由 sinocode-core 实现 SessionHistorySearcher trait 后注入，
    /// 使模型在上下文压缩后仍能主动从持久化会话 JSON 中读取历史消息。
    #[serde(skip)]
    pub session_history_searcher: Option<Arc<dyn SessionHistorySearcher>>,

    /// Skill 加载器（可选，用于按需加载 Skill 完整内容）
    ///
    /// 由 sinocode-plugins 的 PluginRuntime 实现 SkillLoader trait 后注入，
    /// 使 load_skill 工具能够按需加载 SKILL.md 完整内容。
    #[serde(skip)]
    pub skill_loader: Option<Arc<dyn SkillLoader>>,

    /// 流式输出回调（可选，用于命令执行时实时输出）
    /// 参数: (stream_type, line)，stream_type 为 "stdout" 或 "stderr"
    ///
    /// 使用 `Arc<RwLock<>>` 包装以支持运行时设置：即使 ToolExecutor 被 `Arc` 包装
    /// 且引用计数 > 1，也能通过 `write()` 更新回调，避免 `Arc::get_mut` 静默失败。
    #[serde(skip)]
    #[allow(clippy::type_complexity)]
    pub output_callback: Arc<RwLock<Option<Arc<dyn Fn(&str, &str) + Send + Sync>>>>,

    /// 命令白名单（可选），仅允许执行列表中的命令，支持 * / ? 通配符
    #[serde(default)]
    pub allowed_commands: Option<Vec<String>>,

    /// v1.0.410：命令白名单的运行时热更句柄。
    ///
    /// GUI 在「设置 → 安全」修改白名单并即时持久化后，写入此句柄；
    /// 命令鉴权优先读它，`None`（默认）表示沿用启动时加载的静态
    /// [`allowed_commands`](Self::allowed_commands)。
    /// 因 `ToolExecutor` 常被 `Arc` 共享、普通字段无法 interior 更新，
    /// 故用 `Arc<RwLock<_>>` 让所有 clone 出去的 context 共享同一份。
    #[serde(skip)]
    pub allowed_commands_override: Arc<RwLock<Option<Vec<String>>>>,

    /// 会话级命令放行集：用户在审批对话框选择"本次允许"后，把命令写入此集合，
    /// 使同一会话内再次出现时直接放行（跨会话由持久化规则 / allowed_commands 覆盖）。
    #[serde(skip)]
    pub session_allowed_commands: Arc<RwLock<HashSet<String>>>,

    /// 工具级超时覆盖（秒），按工具名覆盖其默认超时
    #[serde(default)]
    pub tool_timeouts: HashMap<String, u64>,

    /// 权限规则（allow/deny/ask），对标 Claude Code 权限系统
    #[serde(default)]
    pub permission_rules: PermissionRules,

    /// 受保护文件列表（相对于工作目录），禁止 AI 读写
    #[serde(default)]
    pub protected_files: Vec<String>,

    /// 运行时用户授权的工具名集合（用户在权限对话框中选择"允许"或"加入白名单"后加入）
    /// 执行器在路径校验、受保护文件检查等环节会跳过此集合中的工具
    #[serde(skip)]
    pub runtime_overrides: Arc<RwLock<HashSet<String>>>,

    /// v1.0.437：路径白名单（用户在权限对话框选「加入白名单」时按路径模式授权）。
    ///
    /// 为什么需要独立于 `runtime_overrides`：`runtime_overrides` 是**工具名**粒度，
    /// 「允许 read_file」等于对该工具触及的**所有**路径开绿灯 —— 粒度太粗，
    /// 用户想放行 `E:/proj/.env` 却连带放行了全盘读取。
    /// 路径白名单把授权范围收窄到用户明确确认的模式（如 `E:/proj/.env`、`E:/proj/**`）。
    ///
    /// 匹配语义（见 `matches_path_pattern`）：
    /// - 完全相等（忽略大小写与分隔符差异）
    /// - `**` 结尾的目录前缀匹配（`E:/proj/**` 放行该目录下全部内容）
    /// - 无通配符时按路径分隔符边界匹配，避免 `E:/proj` 误伤 `E:/project-x`
    #[serde(skip)]
    pub path_allowlist: Arc<RwLock<Vec<String>>>,

    /// 当前正在执行的工具名（在 execute() 入口设置，供 resolve_path 等
    /// 内部函数检查"当前工具是否被用户授权"，避免非空集合全局绕过的安全隐患）
    #[serde(skip)]
    pub current_tool_name: Arc<RwLock<Option<String>>>,

    /// 在飞工具执行计数（v1.0.709 B2：execute_inner 入口 +1、RAII 守卫 Drop -1）。
    ///
    /// `current_tool_name` 是**单槽位**：并行批次（execute_concurrent /
    /// execute_batch 并行路径）与脚本嵌套调用共享同一个槽位、互相污染。
    /// 读端（`resolve_path`）发现在飞 ≥2 时槽位值可能属于**别的**工具，
    /// 保守走严格分支：宁误拒不越权。单条在飞时槽位可信，授权工具
    /// 仍走宽松分支。
    #[serde(skip)]
    pub tool_exec_inflight: Arc<AtomicUsize>,

    /// 取消令牌（与 AgentLoop.cancellation_token 共享内部状态）
    ///
    /// M6 修复：工具执行期间可通过 `is_cancelled()` 检查或纳入 `tokio::select!`
    /// 实现优雅取消。`CancellationToken` 内部使用 Arc，clone 共享同一取消状态，
    /// 因此字段虽不可变，但 AgentLoop::new 中 clone 此 token 后，双方共享同一状态。
    /// Default 创建未触发令牌；AgentLoop::new 中会用真实 token 覆盖（通过 clone 共享）。
    #[serde(skip)]
    pub cancellation_token: tokio_util::sync::CancellationToken,

    /// 交互式 stdin 请求通道
    ///
    /// 当工具（如 bash）检测到子进程需要 stdin 输入时，通过此 channel
    /// 向前端发起请求。`Option` 表示 headless/无前端场景下为 `None`，
    /// 工具应降级为直接失败或跳过交互。
    ///
    /// 使用 `UnboundedSender` 避免工具执行阻塞在 channel 满时。
    #[serde(skip)]
    pub stdin_request_tx: Option<tokio::sync::mpsc::UnboundedSender<StdinInputRequest>>,

    /// 文件内容指纹注册表（规范化路径 -> 内容哈希）
    ///
    /// 用于检测文件内容是否过期：
    /// - `read_file` 读取成功后记录最新内容指纹；
    /// - 各写工具（write_file/edit_file/multi_edit/multi_file_edit 等）写入成功后更新指纹；
    /// - `multi_edit` 执行前比对当前内容与注册表指纹，不一致说明模型基于的旧内容已过期，
    ///   工具将自动基于最新内容重读编辑并提示模型，避免 old_text 匹配失败反复重试。
    ///
    /// 采用 `Arc<Mutex<HashMap>>` 使所有持有 ToolContext 克隆的执行器共享同一份状态。
    #[serde(skip)]
    pub file_fingerprints: Arc<Mutex<HashMap<String, FileFingerprint>>>,

    /// `[lsp]` 配置段（语言服务器列表）。
    ///
    /// 默认关闭：未配置时 `lsp` 工具返回 `LSP_UNAVAILABLE`，旧客户端行为不变。
    #[serde(default)]
    pub lsp: crate::lsp::LspConfig,
}

/// 指纹的**口径标记**：区分「全文哈希」与「窗口+元信息哈希」
///
/// # 为什么需要它（v1.0.429）
///
/// 大文件（>8MB）走流式读取时拿不到全文，只能用「读到的窗口 + 文件元信息」
/// 当指纹。而写侧做「读后被改」检测时手上拿的是**全文**。
///
/// 若两者用同一函数哈希，必然算出完全不同的值，于是**每一次编辑都会被
/// 判为「内容已过期」**——那比不做检测更糟，因为它会把正确的编辑全拦下来。
///
/// 故指纹里带口径标记，比对时按口径分派。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FingerprintKind {
    /// 全文哈希：小文件路径，能拿到完整内容
    Full,
    /// 窗口内容 + 文件元信息：流式路径，只能看到一页
    Windowed,
}

/// 一个已登记的文件指纹
#[derive(Debug, Clone, Copy)]
pub struct FileFingerprint {
    /// 哈希值（含义由 [`FingerprintKind`] 决定）
    pub hash: u64,
    /// 哈希口径
    pub kind: FingerprintKind,
    /// 登记时的文件长度（字节）——口径不一致时用于兜底比对
    pub len: u64,
    /// 登记时的 mtime（纳秒时间戳）——口径不一致时用于兜底比对
    pub mtime_ns: u128,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            working_dir: ".".to_string(),
            plan_mode: Arc::new(RwLock::new(false)),
            skip_approval: false,
            permission_mode: Arc::new(RwLock::new("recommended".to_string())),
            auto_approve_low_risk: Arc::new(RwLock::new(true)),
            timeout_ms: 30_000,
            max_file_read_size: 10 * 1024 * 1024, // 10MB
            command_timeout_secs: 120,
            command_idle_timeout_secs: Arc::new(RwLock::new(28_800)),
            default_shell: Arc::new(RwLock::new(ShellKind::default())),
            os_sandbox_config: None,
            checkpoint_callback: Arc::new(RwLock::new(None)),
            session_history_searcher: None,
            skill_loader: None,
            output_callback: Arc::new(RwLock::new(None)),
            allowed_commands: None,
            allowed_commands_override: Arc::new(RwLock::new(None)),
            session_allowed_commands: Arc::new(RwLock::new(HashSet::new())),
            tool_timeouts: HashMap::new(),
            permission_rules: PermissionRules::default(),
            protected_files: vec![
                ".env".to_string(),
                ".env.local".to_string(),
                ".git/config".to_string(),
                ".ssh/".to_string(),
                ".aws/".to_string(),
                // #13：独立凭证文件（<SINOCODE_HOME>/credentials.toml）
                "credentials.toml".to_string(),
            ],
            runtime_overrides: Arc::new(RwLock::new(HashSet::new())),
            path_allowlist: Arc::new(RwLock::new(Vec::new())),
            current_tool_name: Arc::new(RwLock::new(None)),
            tool_exec_inflight: Arc::new(AtomicUsize::new(0)),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            stdin_request_tx: None,
            file_fingerprints: Arc::new(Mutex::new(HashMap::new())),
            lsp: crate::lsp::LspConfig::default(),
        }
    }
}

#[cfg(test)]
mod allowlist_normalize_tests {
    use super::ToolContext;

    #[test]
    fn allowlist_normalization_resolves_parent_dir() {
        // 白名单命中必须基于真实目标：`..` 未消解时 `D:/proj/../secret/.env`
        // 会以字符串前缀命中 `D:/proj/**`，实际访问却在白名单外。
        assert_eq!(
            ToolContext::normalize_allow_path("D:/proj/../secret/.env"),
            "d:/secret/.env"
        );
        assert_eq!(
            ToolContext::normalize_allow_path("D:\\proj\\sub\\..\\file.txt"),
            "d:/proj/file.txt"
        );
    }
}

impl ToolContext {
    /// v1.0.437：把路径规约为可比形式（统一分隔符、消解 `.`/`..`、去尾部分隔符、转小写）。
    ///
    /// 必须词法消解 `..`：否则 `D:/proj/../secret/.env` 会因字符串前缀命中
    /// 白名单 `D:/proj/**` 而被放行，实际访问的却是白名单外的目标。
    fn normalize_allow_path(p: &str) -> String {
        use std::path::Component;
        let unified = p.replace('\\', "/");
        let mut normalized = std::path::PathBuf::new();
        for component in std::path::Path::new(&unified).components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                other => normalized.push(other.as_os_str()),
            }
        }
        normalized
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    }

    /// v1.0.437：判断路径白名单模式是否命中给定路径。
    ///
    /// 支持三种写法（由窄到宽）：
    /// - `E:/proj/.env` —— 完全匹配
    /// - `E:/proj/secrets/**` —— 目录前缀匹配，放行该目录下全部内容
    /// - `**` —— 放行一切（用户在弹窗里显式输入，表示「这个我不管了」）
    ///
    /// 边界安全：不含通配符时必须**按分隔符边界**比较，
    /// 否则白名单里的 `E:/proj` 会误放行 `E:/project-x/.env` ——
    /// 这类误放行比不放行危险得多。
    pub fn is_path_allowlisted(&self, path: &str) -> bool {
        // 相对路径先按工作目录解析成绝对形态：调用方可能传模型给的**原始参数**
        // （如沙箱层的 FileRead 目标），而白名单条目（[p] 授权、/add-dir）存的
        // 是绝对路径——不解析的话相对参数永远匹配不上，豁免就成了假承诺。
        // 绝对入参 join 后仍是自身，执行器既有调用点的行为不变。
        let candidate = std::path::Path::new(path);
        let resolved = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            std::path::PathBuf::from(&self.working_dir).join(candidate)
        };
        let target = Self::normalize_allow_path(&resolved.to_string_lossy());
        if target.is_empty() {
            return false;
        }
        let list = match self.path_allowlist.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        };
        list.iter().any(|pat| {
            let pat_n = Self::normalize_allow_path(pat);
            if pat_n.is_empty() {
                return false;
            }
            if pat_n == "**" {
                return true;
            }
            if let Some(prefix) = pat_n.strip_suffix("/**") {
                // 目录前缀：命中该目录本身或其任意后代
                return target == prefix || target.starts_with(&format!("{}/", prefix));
            }
            if pat_n.contains('*') {
                // 其它通配（如 *.env）退化为简单前缀/后缀匹配
                if let Some(suffix) = pat_n.strip_prefix('*') {
                    return target.ends_with(suffix);
                }
                if let Some(prefix) = pat_n.strip_suffix('*') {
                    return target.starts_with(prefix);
                }
                return false;
            }
            // 无通配符：精确相等，或位于同名目录下（分隔符边界）
            target == pat_n || target.starts_with(&format!("{}/", pat_n))
        })
    }

    /// v1.0.437：把路径模式加入白名单（去重、忽略空白）。
    pub fn allow_path(&self, pattern: &str) {
        let p = pattern.trim();
        if p.is_empty() {
            return;
        }
        if let Ok(mut g) = self.path_allowlist.write() {
            let norm = Self::normalize_allow_path(p);
            if !g.iter().any(|e| Self::normalize_allow_path(e) == norm) {
                g.push(p.to_string());
            }
        }
    }

    /// §9.30：把路径模式移出白名单，返回是否真的移除了条目
    ///
    /// 与 [`Self::allow_path`] 同一把归一化尺子（`\` → `/`、去尾分隔符、
    /// 小写）：撤销按语义匹配而不是字面匹配——用户敲的形态与 `[p]` 授权时
    /// 存的形态可以不同（盘符大小写、分隔符风格），按字面比较会「撤不掉」。
    /// 落盘由调用方负责（与 `allow_path` 的分工一致）。
    pub fn unallow_path(&self, pattern: &str) -> bool {
        let norm = Self::normalize_allow_path(pattern.trim());
        if norm.is_empty() {
            return false;
        }
        let remove = |g: &mut Vec<String>| {
            let before = g.len();
            g.retain(|e| Self::normalize_allow_path(e) != norm);
            before != g.len()
        };
        match self.path_allowlist.write() {
            Ok(mut g) => remove(&mut g),
            Err(p) => {
                let mut g = p.into_inner();
                remove(&mut g)
            }
        }
    }

    /// v1.0.437：读取当前白名单集合的副本（供持久化）
    ///
    /// 落盘的调用方不止 core AgentLoop —— TUI/GUI 的审批也要写同一份
    /// `<project>/.sinocode/path_allowlist.json`。集合藏在 `RwLock` 后面，
    /// 锁毒化的处理只能在字段所属处做一次，别让每个前端各抄一遍。
    pub fn path_allowlist_snapshot(&self) -> Vec<String> {
        match self.path_allowlist.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// 读取命令空闲超时（秒），越界值就地钳制到合法区间 60..=28800（8h）。
    /// 锁毒化时回退默认 28800（与 run_command 的 8 小时执行上限对齐）。
    pub fn command_idle_timeout(&self) -> u64 {
        let v = self
            .command_idle_timeout_secs
            .read()
            .map(|g| *g)
            .unwrap_or(28_800);
        v.clamp(60, 28_800)
    }

    /// 读取当前默认命令体系；锁毒化时回退到 Git Bash。
    pub fn shell_kind(&self) -> ShellKind {
        self.default_shell.read().map(|g| *g).unwrap_or_default()
    }

    /// 设置默认命令体系（设置页热更新入口）。
    pub fn set_shell_kind(&self, kind: ShellKind) {
        if let Ok(mut g) = self.default_shell.write() {
            *g = kind;
        }
    }
}

/// 清洗工具名称，确保只包含 LLM API 允许的字符 `[a-zA-Z0-9_-]`。
///
/// 工具名在发送给 LLM API 时必须匹配 `^[a-zA-Z0-9_-]+$` 模式。
/// 用户配置的 MCP 服务器名（如 `my.server`、`tool:name`）可能包含非法字符，
/// 此函数将非法字符替换为 `_`，确保工具名始终合法。
pub fn sanitize_tool_name(name: &str) -> String {
    let mut sanitized = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            sanitized.push(c);
        } else {
            sanitized.push('_');
        }
    }
    sanitized
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_infers_stable_error_codes() {
        assert_eq!(
            ToolExecutionResult::failure("edit_file", "missing required old_str").error_code,
            Some("INVALID_ARGS".to_string())
        );
        assert_eq!(
            ToolExecutionResult::failure("read_file", "文件不存在: x.rs").error_code,
            Some("NOT_FOUND".to_string())
        );
        assert_eq!(
            ToolExecutionResult::failure("run_command", "permission denied").error_code,
            Some("PERMISSION_DENIED".to_string())
        );
        assert_eq!(
            ToolExecutionResult::failure("web_fetch", "connection refused").error_code,
            Some("NETWORK_ERROR".to_string())
        );
        assert_eq!(
            ToolExecutionResult::failure("x", "unknown failure").error_code,
            Some("EXECUTION_FAILED".to_string())
        );
        assert_eq!(ToolExecutionResult::success("x", "ok").error_code, None);
    }

    /// 回归 2026-12-10 22:36 会话：危险命令硬拒的理由会回显命令首行，
    /// 命令文本里的「参数/超时」字样不得把权限拒绝误推成 INVALID_ARGS/TIMEOUT。
    #[test]
    fn dangerous_block_reason_infers_permission_denied() {
        assert_eq!(
            infer_error_code("危险命令被阻止: cat > plan.md << 'EOF' …"),
            "PERMISSION_DENIED"
        );
        // 即使首行里带「参数」「超时」字样，也必须最先命中危险命令前缀
        assert_eq!(
            infer_error_code("危险命令被阻止: echo 参数 超时 …"),
            "PERMISSION_DENIED"
        );
        assert_eq!(
            ToolExecutionResult::failure("run_command", "危险命令被阻止: echo 超时 参数 …")
                .error_code,
            Some("PERMISSION_DENIED".to_string())
        );
        // 显式指定错误码的硬拒路径（run_command 危险命令分支）
        let explicit = ToolExecutionResult::failure_with_code(
            "run_command",
            "危险命令被阻止: rm -rf /",
            "PERMISSION_DENIED",
        );
        assert!(!explicit.success);
        assert_eq!(explicit.error_code, Some("PERMISSION_DENIED".to_string()));
    }

    #[test]
    fn tool_error_code_and_into_failure() {
        use crate::error::ToolError;
        let err = ToolError::InvalidArguments {
            tool: "t".into(),
            message: "bad".into(),
        };
        assert_eq!(err.code(), "INVALID_ARGS");
        let result = err.into_failure("t");
        assert!(!result.success);
        assert_eq!(result.error_code, Some("INVALID_ARGS".to_string()));
    }

    // ══════════════════════════════════════════════════════════════════
    // v1.0.437：路径白名单匹配（授权粒度从「工具名」细化到「路径」）
    //
    // 这组用例锁死一条安全底线：无通配符的白名单条目**不得**误伤同前缀的
    // 兄弟路径（`E:/proj` 不能放行 `E:/project-x/.env`）。误放行比不放行
    // 危险得多 —— 那等于在用户不知情的情况下扩大了授权范围。
    // ══════════════════════════════════════════════════════════════════

    fn ctx_with(patterns: &[&str]) -> ToolContext {
        let c = ToolContext::default();
        for p in patterns {
            c.allow_path(p);
        }
        c
    }

    #[cfg(windows)]
    #[test]
    fn path_allowlist_exact_file_match() {
        let c = ctx_with(&["E:/proj/.env"]);
        assert!(c.is_path_allowlisted("E:/proj/.env"));
        assert!(c.is_path_allowlisted("e:/proj/.env"), "应忽略大小写差异");
        assert!(
            c.is_path_allowlisted("E:\\proj\\.env"),
            "应把反斜杠视作分隔符归一"
        );
    }

    #[cfg(windows)]
    #[test]
    fn path_allowlist_respects_separator_boundary() {
        // 关键安全用例：同前缀兄弟目录不得被误放行
        let c = ctx_with(&["E:/proj"]);
        assert!(c.is_path_allowlisted("E:/proj/.env"));
        assert!(c.is_path_allowlisted("E:/proj/src/main.rs"));
        assert!(
            !c.is_path_allowlisted("E:/project-x/.env"),
            "E:/proj 不得放行 E:/project-x（分隔符边界）"
        );
        assert!(
            !c.is_path_allowlisted("E:/proj-secrets/a.env"),
            "E:/proj 不得放行 E:/proj-secrets（分隔符边界）"
        );
    }

    #[cfg(windows)]
    #[test]
    fn path_allowlist_directory_glob() {
        let c = ctx_with(&["E:/proj/**"]);
        assert!(c.is_path_allowlisted("E:/proj/.env"));
        assert!(c.is_path_allowlisted("E:/proj/a/b/c.rs"));
        assert!(
            !c.is_path_allowlisted("E:/other/.env"),
            "目录通配不得溢出到其它目录"
        );
    }

    #[test]
    fn path_allowlist_suffix_wildcard() {
        let c = ctx_with(&["*.env"]);
        assert!(c.is_path_allowlisted("E:/proj/.env"));
        assert!(c.is_path_allowlisted("D:/a/b/.env"));
        assert!(!c.is_path_allowlisted("E:/proj/.env.local"));
    }

    #[test]
    fn path_allowlist_double_star_means_all() {
        let c = ctx_with(&["**"]);
        assert!(c.is_path_allowlisted("E:/anything/.env"));
        assert!(c.is_path_allowlisted("C:/Windows/system32/x.dll"));
    }

    #[test]
    fn path_allowlist_empty_never_matches() {
        let c = ToolContext::default();
        assert!(!c.is_path_allowlisted("E:/proj/.env"));
        assert!(!c.is_path_allowlisted(""));
    }

    /// §9.30：撤销按归一化形态语义匹配——盘符大小写、分隔符风格不同也能撤掉
    #[test]
    fn unallow_path_matches_semantically_not_literally() {
        let c = ctx_with(&["E:/proj/src/**", "D:/data/file.txt"]);
        // 字面不同（大小写 / 分隔符 / 尾分隔符）但归一化后同一条目
        assert!(c.unallow_path("e:/proj/src/**"), "小写盘符应能撤掉");
        assert!(!c.is_path_allowlisted("E:/proj/.env"), "撤销后豁免应失效");

        assert!(
            c.unallow_path("d:/data/file.txt"),
            "反斜杠/大小写混合应能撤掉"
        );
        assert!(!c.is_path_allowlisted("D:/data/file.txt"));
        assert!(!c.unallow_path("不存在的条目"), "重复/不存在应返回 false");
        assert!(!c.unallow_path("   "), "空白模式直接拒绝");
    }

    #[test]
    fn path_allowlist_ignores_blank_and_dedupes() {
        let c = ToolContext::default();
        c.allow_path("   "); // 空白应被忽略
        c.allow_path("E:/proj/.env");
        c.allow_path("E:/proj/.env"); // 重复
        c.allow_path("E:\\proj\\.env"); // 归一后重复
        let g = c.path_allowlist.read().unwrap();
        assert_eq!(
            g.len(),
            1,
            "去重后应只剩 1 条（重复与归一后重复都被合并），实际 {:?}",
            *g
        );
    }

    #[test]
    fn tool_creation() {
        let tool = Tool::new(
            "file_read",
            "读取文件内容",
            ToolCategory::FileSystem,
            RiskLevel::Low,
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "文件路径"}
            },
            "required": ["path"]
        }));

        assert_eq!(tool.name, "file_read");
        assert_eq!(tool.category, ToolCategory::FileSystem);
        assert_eq!(tool.risk_level, RiskLevel::Low);
        assert!(!tool.requires_approval);
    }

    #[test]
    fn test_risk_level_dangerous_requires_approval() {
        let tool = Tool::new(
            "file_delete",
            "删除文件",
            ToolCategory::FileSystem,
            RiskLevel::Dangerous,
        );
        assert!(tool.requires_approval);
    }

    #[test]
    fn test_execution_result_success() {
        let result = ToolExecutionResult::success("file_read", "文件内容");
        assert!(result.success);
        assert_eq!(result.content, Some("文件内容".to_string()));
        assert!(result.error.is_none());
    }

    #[test]
    fn test_execution_result_failure() {
        let result = ToolExecutionResult::failure("file_read", "文件不存在");
        assert!(!result.success);
        assert!(result.error.is_some());
    }

    // ── 权限规则测试 ──

    #[test]
    fn test_permission_rules_default() {
        let rules = PermissionRules::new();
        let decision = rules.check("read_file", &serde_json::json!({}));
        assert_eq!(decision, PermissionDecision::Default);
    }

    #[test]
    fn test_permission_rules_allow() {
        let mut rules = PermissionRules::new();
        rules.allow.push("Read".to_string());
        let decision = rules.check("read_file", &serde_json::json!({}));
        assert_eq!(decision, PermissionDecision::Allow);
    }

    #[test]
    fn test_permission_rules_deny() {
        let mut rules = PermissionRules::new();
        rules.deny.push("Write".to_string());
        // v1.0.655：write_file 收编进 edit_file，权限检查在归一后的工具名上进行。
        let decision = rules.check("edit_file", &serde_json::json!({"file_path": "test.txt"}));
        assert_eq!(decision, PermissionDecision::Deny);
    }

    #[test]
    fn test_permission_rules_deny_overrides_allow() {
        let mut rules = PermissionRules::new();
        rules.allow.push("Bash".to_string());
        rules.deny.push("Bash(rm:*)".to_string());
        // rm 命令应该被拒绝
        let decision = rules.check("run_command", &serde_json::json!({"command": "rm -rf /"}));
        assert_eq!(decision, PermissionDecision::Deny);
        // 其他命令应该被允许
        let decision = rules.check("run_command", &serde_json::json!({"command": "ls -la"}));
        assert_eq!(decision, PermissionDecision::Allow);
    }

    #[test]
    fn test_permission_rules_ask() {
        let mut rules = PermissionRules::new();
        rules.ask.push("Bash(git push:*)".to_string());
        let decision = rules.check(
            "run_command",
            &serde_json::json!({"command": "git push origin main"}),
        );
        assert_eq!(decision, PermissionDecision::Ask);
        // 其他 git 命令不匹配
        let decision = rules.check("run_command", &serde_json::json!({"command": "git status"}));
        assert_eq!(decision, PermissionDecision::Default);
    }

    #[test]
    fn test_permission_rules_file_specifier() {
        let mut rules = PermissionRules::new();
        rules.deny.push("Write(.env)".to_string());
        rules.deny.push("Write(.env.*)".to_string());

        // .env 文件被拒绝（v1.0.655：权限检查在归一后的工具名 edit_file 上进行）
        let decision = rules.check("edit_file", &serde_json::json!({"file_path": ".env"}));
        assert_eq!(decision, PermissionDecision::Deny);

        // .env.local 文件被拒绝
        let decision = rules.check("edit_file", &serde_json::json!({"file_path": ".env.local"}));
        assert_eq!(decision, PermissionDecision::Deny);

        // 其他文件不受影响
        let decision = rules.check(
            "edit_file",
            &serde_json::json!({"file_path": "src/main.rs"}),
        );
        assert_eq!(decision, PermissionDecision::Default);
    }

    #[test]
    fn test_permission_rules_wildcard() {
        let mut rules = PermissionRules::new();
        rules.allow.push("*".to_string());
        let decision = rules.check("any_tool", &serde_json::json!({}));
        assert_eq!(decision, PermissionDecision::Allow);
    }

    #[test]
    fn test_permission_rules_from_json() {
        let json = serde_json::json!({
            "allow": ["Read", "Glob"],
            "deny": ["Write(.env)"],
            "ask": ["Bash(git push:*)"]
        });
        let rules = PermissionRules::from_json(&json);
        assert_eq!(rules.allow.len(), 2);
        assert_eq!(rules.deny.len(), 1);
        assert_eq!(rules.ask.len(), 1);
    }

    #[test]
    fn test_permission_rules_tool_aliases() {
        let mut rules = PermissionRules::new();
        rules.allow.push("Bash".to_string());
        // run_command 应该匹配 Bash 别名
        let decision = rules.check("run_command", &serde_json::json!({"command": "echo hello"}));
        assert_eq!(decision, PermissionDecision::Allow);
    }

    // =========================================================================
    // StdinInputRequest 测试
    // =========================================================================

    /// 测试 ToolContext 默认无 stdin 通道
    #[test]
    fn test_tool_context_default_no_stdin_channel() {
        let ctx = ToolContext::default();
        assert!(
            ctx.stdin_request_tx.is_none(),
            "默认 ToolContext 应无 stdin 通道"
        );
    }

    /// 测试 StdinInputRequest 的 oneshot channel 通信
    #[tokio::test]
    async fn test_stdin_input_request_channel_communication() {
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let request = StdinInputRequest {
            request_id: "stdin-test-1".to_string(),
            prompt: "Password: ".to_string(),
            is_password: true,
            response_tx: tx,
        };

        // 验证字段
        assert_eq!(request.request_id, "stdin-test-1");
        assert_eq!(request.prompt, "Password: ");
        assert!(request.is_password);

        // 模拟前端响应
        let input = "user_input".to_string();
        request.response_tx.send(input.clone()).unwrap();

        // 工具端接收
        let received = rx.await.unwrap();
        assert_eq!(received, input);
    }

    /// 测试 StdinInputRequest 通过 mpsc channel 转发
    #[tokio::test]
    async fn test_stdin_input_request_mpsc_forwarding() {
        let (mpsc_tx, mut mpsc_rx) = tokio::sync::mpsc::unbounded_channel::<StdinInputRequest>();

        // 构造请求并发送到 mpsc channel
        let (response_tx, response_rx) = tokio::sync::oneshot::channel::<String>();
        let request = StdinInputRequest {
            request_id: "stdin-test-2".to_string(),
            prompt: String::new(),
            is_password: false,
            response_tx,
        };
        mpsc_tx.send(request).unwrap();

        // 服务器端接收
        let received_req = mpsc_rx.recv().await.unwrap();
        assert_eq!(received_req.request_id, "stdin-test-2");
        assert!(!received_req.is_password);

        // 服务器端转发响应给工具
        received_req
            .response_tx
            .send("response".to_string())
            .unwrap();
        let tool_received = response_rx.await.unwrap();
        assert_eq!(tool_received, "response");
    }

    /// 测试 StdinInputRequest 在 channel 关闭时的错误处理
    #[tokio::test]
    async fn test_stdin_input_request_channel_closed() {
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let _request = StdinInputRequest {
            request_id: "stdin-test-3".to_string(),
            prompt: String::new(),
            is_password: false,
            response_tx: tx,
        };

        // drop request 后，response_rx 应收到错误
        drop(_request);
        let result = rx.await;
        assert!(result.is_err(), "channel 关闭后应收到错误");
    }

    /// 测试 ToolContext 可设置 stdin 通道
    #[test]
    fn test_tool_context_with_stdin_channel() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<StdinInputRequest>();
        let ctx = ToolContext {
            stdin_request_tx: Some(tx),
            ..Default::default()
        };
        assert!(ctx.stdin_request_tx.is_some());
    }

    // ── v1.0.388：resolve_tool_name 废弃名/别名统一映射 ──

    #[test]
    fn test_resolve_tool_name_keeps_canonical_and_mcp() {
        // 工具名原样返回：v1.0.439 起为 11 个核心 + 按需 3 个（会话 2 + 子代理 1）。
        // v1.0.655：write_file 收编进 edit_file，清单里不再有 write_file。
        // 后台命令三工具已移除（改用 OS 命令），故不在本清单内。
        for name in [
            "read_file",
            "edit_file",
            "search_files",
            "list_directory",
            "run_command",
            "web_search",
            "web_fetch",
            "todo_write",
            "run_subagents_parallel",
            "read_tool_result",
            "list_sessions",
            "read_session_history",
        ] {
            assert_eq!(
                resolve_tool_name(name),
                name,
                "现存工具名不应被改写: {}",
                name
            );
        }
        // MCP 动态工具名必须原样透传
        assert_eq!(
            resolve_tool_name("mcp__Playwright__browser_navigate"),
            "mcp__Playwright__browser_navigate"
        );
    }

    #[test]
    fn test_resolve_tool_name_dead_search_tools() {
        // 19:53 会话实锤：grep_search 在 agent 预过滤层被判"工具不存在"
        for dead in [
            "grep_search",
            "search_content",
            "search_in_files",
            "search_in_file",
            "find",
            "search",
            "Grep",
            "Glob",
        ] {
            assert_eq!(resolve_tool_name(dead), "search_files", "{}", dead);
        }
    }

    #[test]
    fn test_resolve_tool_name_dead_edit_tools() {
        for dead in [
            "apply_patch",
            "patch",
            "multi_edit",
            "multi_file_edit",
            "insert_at_line",
            "replace_lines",
            "hash_edit",
            "hashline_edit",
        ] {
            assert_eq!(resolve_tool_name(dead), "edit_file", "{}", dead);
        }
        assert_eq!(resolve_tool_name("Read"), "read_file");
        assert_eq!(resolve_tool_name("read_file_lines"), "read_file");
        // v1.0.655：write_file 收编进 edit_file，create_file 等旧别名改指 edit_file。
        assert_eq!(resolve_tool_name("create_file"), "edit_file");
        // v1.0.405：delete_file/move_file 不再注册，旧名统一改写到 run_command
        assert_eq!(resolve_tool_name("remove_file"), "run_command");
        assert_eq!(resolve_tool_name("list_files"), "list_directory");
        assert_eq!(resolve_tool_name("rename"), "run_command");
    }

    #[test]
    fn test_resolve_tool_name_aux_tools_to_command() {
        // 无专用工具的能力统一走 run_command
        for dead in [
            "run_python",
            "run_javascript",
            "run_js",
            "run_node",
            "copy_file",
            "cp",
            "create_directory",
            "create_dir",
            "create_folder",
            "mkdir",
            "Bash",
            "shell",
            // 2026-11-30 会话：explore 子代理输出 `exec`，门禁按原始名比对允许列表
            // 直接拒绝，而 executor 与 hooks_sandbox 早已把 `exec` 当 run_command。
            "exec",
            "execute",
            // v1.0.405：文件删除/移动不再有专用工具，旧名/习惯名走 run_command
            // v1.0.405：delete_file/move_file 已下线，与 copy_file 同口径改写到 run_command
            "delete_file",
            "move_file",
            "rm",
            "remove_file",
            "Delete",
            "delete",
            "rename",
            "move",
        ] {
            assert_eq!(resolve_tool_name(dead), "run_command", "{}", dead);
        }
        // 全部 git_* 子命令 → run_command
        for dead in [
            "git_status",
            "git_diff",
            "git_log",
            "git_show",
            "git_add",
            "git_commit",
            "git_branch",
            "git_stash",
            "git_checkout",
            "git_blame",
            "git_push",
            "git_pull",
        ] {
            assert_eq!(resolve_tool_name(dead), "run_command", "{}", dead);
        }
    }

    #[test]
    fn test_resolve_tool_name_network_and_session() {
        // v1.0.405：web_fetch 恢复为独立规范工具（仅大小写别名规范化）
        assert_eq!(resolve_tool_name("web_fetch"), "web_fetch");
        assert_eq!(resolve_tool_name("WebFetch"), "web_fetch");
        assert_eq!(
            resolve_tool_name("search_session_history"),
            "read_session_history"
        );
        // v1.0.405：Reasonix 习惯名归一到截断恢复读取工具
        assert_eq!(resolve_tool_name("session_tool_result"), "read_tool_result");
        // functions. 前缀剥离
        assert_eq!(resolve_tool_name("functions.read_file"), "read_file");
        // 未知名原样返回（交由注册表判定，不要乱猜）
        assert_eq!(
            resolve_tool_name("totally_made_up_tool"),
            "totally_made_up_tool"
        );
    }

    /// AsyncPending 必须能无损序列化（ToolExecutionResult 会跨 IPC / 会话持久化），
    /// 且 `with_async_pending` 不能动到既有字段。
    ///
    /// **有效性验证**：去掉 `#[serde(default)]` 后，反序列化旧结构体会失败，
    /// 本测试的 round-trip 断言即精确报错。
    #[test]
    fn test_async_pending_serde_roundtrip_and_builder() {
        let pending = AsyncPending {
            task_id: "batch-1".to_string(),
            label: "4 个子代理并行执行".to_string(),
            max_wait_secs: 0,
        };
        let json = serde_json::to_string(&pending).unwrap();
        let back: AsyncPending = serde_json::from_str(&json).unwrap();
        assert_eq!(back, pending);

        let r = ToolExecutionResult::success("run_subagents_parallel", "占位说明")
            .with_async_pending(AsyncPending {
                task_id: "batch-1".to_string(),
                label: "4 个子代理并行执行".to_string(),
                max_wait_secs: 120,
            });
        assert!(r.is_async_pending());
        assert!(r.success);
        assert_eq!(r.content.as_deref(), Some("占位说明"));
        // 老结构（无 async_pending 字段）仍能反序列化
        let old = serde_json::json!({
            "success": true,
            "tool_name": "x",
            "content": "c",
            "error": null,
            "duration_ms": 1,
            "metadata": {}
        });
        let parsed: ToolExecutionResult = serde_json::from_value(old).unwrap();
        assert!(!parsed.is_async_pending());
        assert!(parsed.async_pending.is_none());
    }
}
