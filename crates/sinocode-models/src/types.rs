// =============================================================================
// SinoCode Models - 通用类型定义
// =============================================================================
// 定义模型层中使用的通用数据结构：
// - ChatMessage: 对话消息
// - ChatRequest: 模型推理请求
// - ChatResponse: 模型推理响应
// - ToolDefinition: 工具定义（模型可调用的工具）
// - ToolCall: 工具调用请求
// =============================================================================

use serde::{Deserialize, Serialize};

/// 当前 Unix 秒时间戳（v1.0.404 起：构造真实对话消息时写入，供 GUI 显示消息时间）。
fn now_timestamp_secs() -> Option<u64> {
    Some(chrono::Utc::now().timestamp() as u64)
}

/// 生成新消息的稳定 id（UUID v4，32 位 simple hex）。
///
/// 只在真实消息构造器里调用；`Default` 与显式 struct literal 保持 `None`，
/// 由 `SessionStore::ensure_message_ids` 在落盘前确定性回填。这是「消息加
/// 稳定 id」存储迁移的一半：新消息自带、旧消息按会话内容回放补齐。
fn new_message_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

// =============================================================================
// 多模态内容块
// =============================================================================

/// 消息内容块
///
/// 支持多模态输入：文本、图像、工具调用、工具结果。
/// 兼容 OpenAI 和 Anthropic 的内容块格式。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    /// 文本内容
    #[serde(rename = "text")]
    Text { text: String },
    /// 图像内容
    #[serde(rename = "image")]
    Image {
        /// 图像来源（Base64 或 URL）
        source: ImageSource,
    },
    /// 工具调用
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// 工具结果
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
}

/// 图像来源
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ImageSource {
    /// Base64 编码
    #[serde(rename = "base64")]
    Base64 { media_type: String, data: String },
    /// URL
    #[serde(rename = "url")]
    Url { url: String },
}

/// 消息内容类型
///
/// 兼容旧格式：纯文本消息使用 `Text` 变体（序列化为 JSON 字符串）；
/// 多模态消息使用 `Blocks` 变体（序列化为 JSON 数组）。
#[derive(Debug, Clone)]
pub enum MessageContent {
    /// 纯文本（向后兼容）
    Text(String),
    /// 内容块数组（多模态）
    Blocks(Vec<ContentBlock>),
}

impl MessageContent {
    /// 从字符串创建
    pub fn text(s: impl Into<String>) -> Self {
        MessageContent::Text(s.into())
    }

    /// 从内容块数组创建
    pub fn blocks(blocks: Vec<ContentBlock>) -> Self {
        MessageContent::Blocks(blocks)
    }

    /// 获取纯文本内容（如果是 Blocks，拼接所有 Text 块）
    pub fn as_text(&self) -> String {
        self.as_text_cow().into_owned()
    }

    /// 获取纯文本内容的零拷贝视图
    ///
    /// `Text` 变体直接借用内部字符串；`Blocks` 变体才需要拼接。
    /// 热路径（token 估算、缓存指纹、微压缩）用本方法可避免每条消息
    /// 一次整段内容克隆。
    pub fn as_text_cow(&self) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        match self {
            MessageContent::Text(s) => Cow::Borrowed(s.as_str()),
            MessageContent::Blocks(blocks) => {
                let mut out = String::new();
                for block in blocks {
                    if let ContentBlock::Text { text } = block {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(text);
                    }
                }
                Cow::Owned(out)
            }
        }
    }

    /// 纯文本内容的字节长度（与 `as_text().len()` 完全一致，但不分配）
    pub fn text_len(&self) -> usize {
        match self {
            MessageContent::Text(s) => s.len(),
            MessageContent::Blocks(blocks) => {
                let mut len = 0usize;
                let mut texts = 0usize;
                for block in blocks {
                    if let ContentBlock::Text { text } = block {
                        len += text.len();
                        texts += 1;
                    }
                }
                // join("\n") 的分隔符开销
                len + texts.saturating_sub(1)
            }
        }
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        match self {
            MessageContent::Text(s) => s.is_empty(),
            MessageContent::Blocks(blocks) => blocks.is_empty(),
        }
    }

    /// 是否包含图像
    pub fn has_image(&self) -> bool {
        match self {
            MessageContent::Text(_) => false,
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Image { .. })),
        }
    }
}

impl Default for MessageContent {
    fn default() -> Self {
        MessageContent::Text(String::new())
    }
}

impl From<String> for MessageContent {
    fn from(s: String) -> Self {
        MessageContent::Text(s)
    }
}

impl From<&str> for MessageContent {
    fn from(s: &str) -> Self {
        MessageContent::Text(s.to_string())
    }
}

impl std::fmt::Display for MessageContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_text())
    }
}

/// R14-F6: 注意 — Deref 对 Blocks 变体返回空字符串。
/// 调用方不应通过 Deref 隐式访问 MessageContent 内容，
/// 应始终使用 `as_text()` 获取完整文本。
impl std::ops::Deref for MessageContent {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        match self {
            MessageContent::Text(s) => s,
            // Blocks 变体无法返回 &str（文本是动态计算的），
            // 返回空字符串以避免 panic，调用方应使用 as_text() 获取完整文本
            MessageContent::Blocks(_) => "",
        }
    }
}

impl From<MessageContent> for String {
    fn from(content: MessageContent) -> String {
        content.as_text()
    }
}

impl From<&MessageContent> for String {
    fn from(content: &MessageContent) -> String {
        content.as_text()
    }
}

impl Serialize for MessageContent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            MessageContent::Text(s) => serializer.serialize_str(s),
            MessageContent::Blocks(blocks) => blocks.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for MessageContent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value: serde_json::Value = serde_json::Value::deserialize(deserializer)?;
        if let Some(s) = value.as_str() {
            Ok(MessageContent::Text(s.to_string()))
        } else if value.is_array() {
            let blocks: Vec<ContentBlock> =
                serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            Ok(MessageContent::Blocks(blocks))
        } else if value.is_null() {
            // P6.3: content: null 在 OpenAI 兼容 API 中常见（assistant 仅发起 tool_calls 时）。
            // 之前兜底分支 value.to_string() 会将 null 转为字面字符串 "null"，污染上下文。
            // 改为空字符串，与 as_text() 对空内容的处理一致。
            Ok(MessageContent::Text(String::new()))
        } else {
            // 其他类型（object/number/bool）兜底为 JSON 字符串表示
            Ok(MessageContent::Text(value.to_string()))
        }
    }
}

// =============================================================================
// 扩展思考（Extended Thinking）
// =============================================================================

/// 扩展思考配置
///
/// 参考 Extended Thinking 设计，允许模型在复杂问题上
/// 有更多"思考时间"，思考过程对用户可见。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExtendedThinkingConfig {
    /// 是否启用扩展思考
    pub enabled: bool,
    /// 思考预算（Token 数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u32>,
    /// 思考级别
    pub effort_level: EffortLevel,
}

/// 思考级别（参考 effort level）
///
/// schema 名与 `effort::EffortLevel`（Fast/Normal/High/Ultra 四档）不同：
/// 两者语义不同却同名，若都注册为 `EffortLevel` 会在配置 schema 的 `$defs` 里互相覆盖。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "ThinkingEffortLevel")]
pub enum EffortLevel {
    /// 不推理 - 禁用扩展思考，直接输出
    None,
    /// 低 - 快速响应，最少思考
    Low,
    /// 中 - 平衡思考深度和速度
    Medium,
    /// 高 - 深度思考
    High,
    /// 极高 - 最深度推理（Opus 模型专用）
    XHigh,
}

impl Default for ExtendedThinkingConfig {
    fn default() -> Self {
        Self {
            // v1.0.597：默认开启。GUI 设置页的「扩展思考」开关已移除，若默认仍为
            // false，Anthropic 系用户将永久失去扩展思考，而 OpenAI 系经
            // `agent_effort_level` 映射默认就有 Medium 档——两条通道默认不一致。
            // 档位保持 `Medium`、`budget_tokens: None`（表示「未显式定档」，
            // 由 `AgentLoop::effective_thinking_level` 按任务难度自动定档）。
            enabled: true,
            budget_tokens: None,
            effort_level: EffortLevel::Medium,
        }
    }
}

impl ExtendedThinkingConfig {
    /// 创建启用扩展思考的配置
    pub fn enabled(budget_tokens: u32) -> Self {
        Self {
            enabled: true,
            budget_tokens: Some(budget_tokens),
            effort_level: EffortLevel::Medium,
        }
    }

    /// 由「级别字符串」构造配置，统一定档语义（CLI `/config set` 与 GUI
    /// `set_config` 共用，避免两处各写一份而漂移）。
    ///
    /// 返回 `Option<Self>`：
    /// - `None` = 该字符串表示 **auto**（清除显式定档，回到按任务难度自动定档）。
    ///   调用方应据此把 `budget_tokens` 置 `None`（那是「未定档」的标记）。
    /// - `Some(cfg)` = 显式定档，`budget_tokens` 已按档位派生。
    ///
    /// 支持 `auto|default|reset` 与 `none|low|medium|high|xhigh`。
    /// 非法值返回 `Err`（调用方保留原始字符串以给出准确报错）。
    pub fn from_level_str(value: &str) -> Result<Option<(EffortLevel, Self)>, String> {
        let lowered = value.to_lowercase();
        if matches!(lowered.as_str(), "auto" | "default" | "reset") {
            return Ok(None);
        }
        let level = match lowered.as_str() {
            "none" | "off" | "no" => EffortLevel::None,
            "low" => EffortLevel::Low,
            "medium" | "med" => EffortLevel::Medium,
            "high" => EffortLevel::High,
            "xhigh" | "x-high" | "x_high" | "extreme" => EffortLevel::XHigh,
            _ => {
                return Err(format!(
                    "无效思考级别: {value}（可选 auto|none|low|medium|high|xhigh）"
                ))
            }
        };
        let cfg = Self {
            enabled: level != EffortLevel::None,
            // `none` 档不留预算：避免「档位=不思考 却带着预算」的矛盾态，
            // 也让「budget=None 即未定档」这条判据保持唯一的含义。
            budget_tokens: if level == EffortLevel::None {
                None
            } else {
                Some(Self::default_budget_for_level(&level))
            },
            effort_level: level.clone(),
        };
        Ok(Some((level, cfg)))
    }

    /// 根据思考级别获取默认预算 Token 数
    pub fn default_budget_for_level(level: &EffortLevel) -> u32 {
        match level {
            EffortLevel::None => 0,
            EffortLevel::Low => 4_000,
            EffortLevel::Medium => 10_000,
            EffortLevel::High => 32_000,
            EffortLevel::XHigh => 64_000,
        }
    }
}

/// 思考内容块
///
/// 表示模型在扩展思考过程中产生的内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThinkingBlock {
    /// 思考内容
    pub thinking: String,
    /// Token 数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_count: Option<u32>,
    /// Anthropic thinking 块签名。
    ///
    /// 扩展思考 + 工具调用时，后续请求必须把上一轮 thinking 块**原样**
    /// （含 signature）回放给 API，否则 Anthropic 返回 400。OpenAI 系
    /// 协议没有该概念，保持 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

// =============================================================================
// 对话消息
// =============================================================================

/// 动态系统后缀消息的 name 标记。
///
/// Tier3 动态内容（自主循环轮次提醒、并行派发提醒等，逐轮变化）若以 system
/// 角色留在系统前缀中，会打断 system 稳定块之后的全部前缀缓存（Anthropic 的
/// tools 断点、OpenAI 系 tools/历史的自动前缀缓存都将逐轮失效）。
///
/// 约定：打上此 name 标记的 system 消息不参与系统前缀，由 provider 发送层
/// 重定位到当轮最后一条 user 消息（该消息每轮本来就是新内容，不影响任何
/// 稳定前缀）。持久化与每轮重建仍按 role=="system" 剥离，不写入会话历史。
pub const DYNAMIC_SYSTEM_NAME: &str = "sinocode_dynamic";

/// 对话消息
///
/// 表示对话中的一条消息，可以是用户消息、系统指令或模型响应。
/// `content` 字段支持纯文本（向后兼容）和多模态内容块。
#[derive(Debug, Clone, Deserialize)]
pub struct ChatMessage {
    /// 消息角色：system, user, assistant, tool
    pub role: String,

    /// 消息内容（纯文本或多模态内容块数组）
    pub content: MessageContent,

    /// 工具调用（仅 assistant 角色）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,

    /// 工具调用 ID（仅 tool 角色）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,

    /// 消息名称（可选，用于区分同角色的多个消息）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// DeepSeek 推理内容（reasoning_content，仅 assistant 角色）；Ecloud 聚合平台的 reasoning 经 alias 并入
    #[serde(default, alias = "reasoning")]
    pub reasoning_content: Option<String>,

    /// Anthropic thinking 块签名（仅 assistant 角色，随 `reasoning_content` 一起持久化）。
    ///
    /// **不进入 OpenAI 兼容请求**：OpenAI 路径经 `openai_one_message` 手工构造，
    /// 不输出此字段。Anthropic 路径在 `convert_messages` 中与 reasoning_content
    /// 合成 thinking 块回放，保证多轮工具调用通过签名校验。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,

    /// 消息创建时间戳（Unix 秒）。
    ///
    /// **不参与 API 请求序列化**：OpenAI 兼容请求统一经
    /// `OpenAiProvider::openai_one_message` 手工构造协议 JSON，该函数不输出此字段，
    /// 因此写入真实时间**不会改变发往模型的消息字节，不影响 prompt 前缀缓存命中率**。
    ///
    /// v1.0.404 起：所有真实对话消息构造器（user/assistant/tool_result 等）在创建时
    /// 写入 `Utc::now()` 秒级时间并随会话持久化；GUI 恢复历史会话时用它显示每条消息的
    /// 真实创建时间。
    /// 历史会话 JSON 中无该字段时按 None 反序列化（`#[serde(default)]`），由 GUI 侧
    /// 事件 created_at / 会话创建时间稳定兜底。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_secs: Option<u64>,

    /// 消息稳定 id：会话条目树 / 分支摘要 / `context_edit` 的定位键。
    ///
    /// **不进入任何协议序列化**：下面手写的 `Serialize` 有意不输出该字段，
    /// 因此 provider 请求体、RPC `get_messages`、导出 JSONL 的字节保持原样，
    /// prompt 前缀缓存不受影响。会话文件由 `SessionData` 的持久化钩子显式注入；
    /// 旧文件缺字段时按
    /// `#[serde(default)]` 读成 `None`，再由 `SessionStore` 确定性回填。
    #[serde(default)]
    pub id: Option<String>,
}

// 自定义 Serialize：修复空 content 序列化问题
//
// OpenAI 协议和代理层（LiteLLM/Open WebUI）不接受 assistant 消息
// content 为 "" 且有 tool_calls 的情况。后者会把空 content 替换为
// "[System: Empty message content sanitised to satisfy protocol]" 占位符，
// 污染会话历史并在后续轮次可见。
//
// 序列化规则：
// - assistant + tool_calls + content为空 → content 输出 null（API 接受 null）
// - assistant + tool_calls + content非空 → 正常输出 text
// - 其他角色 → 正常输出 content（已在 ChatRequest::new 过滤空消息）
impl Serialize for ChatMessage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;

        let has_tool_calls = self.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty());
        let should_null_content =
            self.role == "assistant" && has_tool_calls && self.content.is_empty();

        // R30：字段数从 6 增至 7（加 timestamp_secs）；v1.0.505 增至 8（thinking_signature）；
        // 保持为 None 时都不输出。
        // v1.0.576：`id` 是**有意不输出**的第 9 个成员——它只经会话持久化的
        // 注入钩子写入。这里输出它就会把内部 id 发给模型 /
        // RPC / 导出 JSONL，改变协议字节并可能打断 prompt 前缀缓存。
        let mut state = serializer.serialize_struct("ChatMessage", 8)?;
        state.serialize_field("role", &self.role)?;

        if should_null_content {
            state.serialize_field("content", &serde_json::Value::Null)?;
        } else {
            state.serialize_field("content", &self.content)?;
        }

        if self.tool_calls.is_some() {
            state.serialize_field("tool_calls", &self.tool_calls)?;
        }
        if self.tool_call_id.is_some() {
            state.serialize_field("tool_call_id", &self.tool_call_id)?;
        }
        if self.name.is_some() {
            state.serialize_field("name", &self.name)?;
        }
        if self.reasoning_content.is_some() {
            state.serialize_field("reasoning_content", &self.reasoning_content)?;
        }
        if self.thinking_signature.is_some() {
            state.serialize_field("thinking_signature", &self.thinking_signature)?;
        }
        if self.timestamp_secs.is_some() {
            state.serialize_field("timestamp_secs", &self.timestamp_secs)?;
        }

        state.end()
    }
}

impl Default for ChatMessage {
    fn default() -> Self {
        Self {
            role: "user".to_string(),
            content: MessageContent::Text(String::new()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            // Default 是空模板而非真实消息，不写创建时间、也不分配稳定 id；
            // 真实消息请用各构造器（它们会写入 now_timestamp_secs 与 new_message_id）。
            // 这两个字段从不进入 API 请求 JSON。
            timestamp_secs: None,
            id: None,
        }
    }
}

impl ChatMessage {
    /// 补齐稳定 id（幂等）：已有非空 id 时原样保留。
    ///
    /// 供**运行时整段重写**路径使用——上下文压缩、检查点还原、从 `PromptMessage`
    /// 重建等场景产出的消息不带 id，若拖到落盘时才由 `ensure_message_ids` 按内容
    /// 派生，同一条消息在压缩前后会拿到不同 id，导出条目 / `context_edit.target_id`
    /// 就指向了不存在的历史。这些路径必须先继承旧 id，剩余的新消息在此即时补发。
    pub fn ensure_stable_id(&mut self) {
        match self.id.as_deref() {
            Some(id) if !id.is_empty() => {}
            _ => self.id = Some(new_message_id()),
        }
    }

    /// 创建用户消息
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: MessageContent::Text(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: now_timestamp_secs(),
            id: Some(new_message_id()),
        }
    }

    /// `agent-injected` 标记的取值：引擎注入的 user 消息（守卫提示/自动续跑/
    /// 分支摘要等），不是用户真实输入。
    ///
    /// 前端展示层据此过滤：注入消息不渲染成用户气泡，也不计入展示下标——
    /// 否则 MessagesSynced 用权威历史整体替换展示装配后，工具卡片的
    /// `msg_index` 会整体漂移（实测 2026-11-16：任务结束后翻历史出现大量
    /// 「工具调用准备中…」占位）。
    pub const INJECTED_MARKER: &str = "agent-injected";

    /// 创建引擎注入的 user 消息（标记 [`Self::INJECTED_MARKER`]）。
    ///
    /// 仅用于 core 写入 `self.messages` 的注入类提示；用户真实输入一律走
    /// [`Self::user`]。
    pub fn user_injected(content: impl Into<String>) -> Self {
        Self {
            name: Some(Self::INJECTED_MARKER.to_string()),
            ..Self::user(content)
        }
    }

    /// 该消息是否为引擎注入的 user 消息（按 `name` 标记判定）
    pub fn is_user_injected(&self) -> bool {
        self.role == "user" && self.name.as_deref() == Some(Self::INJECTED_MARKER)
    }

    /// `compaction-notice` 标记的取值：自动压缩后写入权威历史的可见提示消息
    /// （聊天记录里留痕）。它不是用户输入，也不发往模型——`ChatRequest::new`
    /// 会把它滤掉，`is_agent_injected_user_message` 会把它当作非用户轮次。
    pub const COMPACTION_NOTICE_MARKER: &str = "compaction-notice";

    /// 自动压缩提示文案（三端聊天记录统一展示）。
    pub const COMPACTION_NOTICE_TEXT: &str = "会话上下文已自动压缩。";

    /// 创建自动压缩提示消息（标记 [`Self::COMPACTION_NOTICE_MARKER`]）。
    ///
    /// 以 `user` 角色承载只为随会话历史持久化（三端都只持久化 `messages`），
    /// 展示层按标记渲染成一行提示，不渲染成用户气泡；发送给模型的请求在
    /// [`ChatRequest::new`] 里剔除。
    pub fn compaction_notice() -> Self {
        Self {
            name: Some(Self::COMPACTION_NOTICE_MARKER.to_string()),
            ..Self::user(Self::COMPACTION_NOTICE_TEXT)
        }
    }

    /// 该消息是否为自动压缩提示消息（按 `name` 标记判定）
    pub fn is_compaction_notice(&self) -> bool {
        self.name.as_deref() == Some(Self::COMPACTION_NOTICE_MARKER)
    }

    /// 创建系统消息
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: MessageContent::Text(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: now_timestamp_secs(),
            id: Some(new_message_id()),
        }
    }

    /// 创建助手消息
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: MessageContent::Text(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: now_timestamp_secs(),
            id: Some(new_message_id()),
        }
    }

    /// 创建带工具调用的助手消息
    pub fn assistant_with_tools(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: MessageContent::Text(content.into()),
            tool_calls: Some(tool_calls),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: now_timestamp_secs(),
            id: Some(new_message_id()),
        }
    }

    /// 创建工具结果消息
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_string(),
            content: MessageContent::Text(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: now_timestamp_secs(),
            id: Some(new_message_id()),
        }
    }

    /// 创建纯文本用户消息（显式语义）
    pub fn user_text(text: &str) -> Self {
        Self::user(text)
    }

    /// 创建多模态用户消息（文本 + 图像）
    ///
    /// `images` 为 `(media_type, base64_data)` 元组列表。
    pub fn user_multimodal(text: &str, images: Vec<(String, String)>) -> Self {
        let mut blocks = vec![ContentBlock::Text {
            text: text.to_string(),
        }];
        for (media_type, base64_data) in images {
            blocks.push(ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type,
                    data: base64_data,
                },
            });
        }
        Self {
            role: "user".to_string(),
            content: MessageContent::Blocks(blocks),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: now_timestamp_secs(),
            id: Some(new_message_id()),
        }
    }

    /// 清洗消息中工具调用参数的无效 JSON（截断修复）
    ///
    /// 会话历史中可能存在流式传输中断产生的截断 arguments，
    /// 直接发给 API 会触发 400 "Invalid request parameters"。
    pub fn sanitize_tool_call_arguments(&mut self) {
        if let Some(tool_calls) = &mut self.tool_calls {
            for tc in tool_calls {
                let repaired = repair_json_arguments(&tc.function.arguments);
                if repaired != tc.function.arguments {
                    tc.function.arguments = repaired;
                }
            }
        }
    }
}

// =============================================================================
// 模型推理请求
// =============================================================================

/// 模型推理请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    /// 模型标识符（如 "gpt-5", "claude-sonnet-4-20250514"）
    pub model: String,

    /// 对话消息列表
    pub messages: Vec<ChatMessage>,

    /// 可用工具列表
    ///
    /// 用 `Arc` 共享：调用方（AgentLoop）每步向请求附加的是**快照引用**，
    /// 不再逐请求深拷贝整张工具表（MCP 场景下可达数十 KB）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<std::sync::Arc<Vec<ToolDefinition>>>,

    /// 工具选择策略
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,

    /// 最大输出 Token 数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,

    /// 温度参数（0.0-2.0）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,

    /// 是否启用流式输出
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,

    /// 停止词
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,

    /// 扩展思考配置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extended_thinking: Option<ExtendedThinkingConfig>,

    /// 推理强度（OpenAI Responses / Chat Completions 的 `reasoning_effort`）。
    ///
    /// 仅在「模型经 `model_catalog::supports_reasoning` 确认支持」且调用方
    /// 显式设置时才有值；provider 把它原样写进请求体。Anthropic 不使用该
    /// 字段（走 `extended_thinking` 的 budget_tokens）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<crate::reasoning_effort::ReasoningEffort>,

    /// 取消令牌（用于打断重试退避/等待网络恢复）。仅在内存传递，不参与序列化。
    #[serde(skip)]
    pub cancel_token: Option<tokio_util::sync::CancellationToken>,

    /// 缓存路由键（OpenAI `prompt_cache_key` / Anthropic `metadata.user_id`）
    ///
    /// 调用方传**会话稳定**的键（会话 id / 实例键）：相同 key 的请求被路由到
    /// 同一缓存区，同会话逐轮前缀高度重合，输入缓存命中率随之提升。
    /// 仅在 provider 门控放行时发送（openai 三档 auto/enabled/disabled）；
    /// 不参与序列化。
    #[serde(skip)]
    pub prompt_cache_key: Option<String>,

    /// 结构化输出约束（JSON / JSON Schema）
    ///
    /// 仅在调用方显式设置时才有值；provider 只有在
    /// `structured_output_support()` 允许该档位时才会写进请求体，否则返回
    /// `UnsupportedFeature`（显式降级，不静默忽略）。默认 `None` 时
    /// 请求体字节与旧版完全一致。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<crate::structured_output::StructuredOutputConfig>,
}

impl ChatRequest {
    /// 创建新的请求
    pub fn new(model: impl Into<String>, messages: Vec<ChatMessage>) -> Self {
        let mut messages = messages;

        // 1. 清洗工具调用参数：修复会话历史中被截断的无效 JSON。
        for msg in &mut messages {
            msg.sanitize_tool_call_arguments();
        }

        // 2. 过滤空内容消息，防止触发代理层（LiteLLM/Open WebUI）的
        //    "_sanitize_empty_text_content" 占位字符串注入问题：
        //    空 content 被替换为 "[System: Empty message content sanitised
        //    to satisfy protocol]"，污染会话历史并持久化到后续轮次。
        //
        //    过滤规则：
        //    - assistant 有 tool_calls 时 content 允许为空（AI 只发起工具调用，
        //      无文本输出是正常行为），但 convert_messages 必须输出 null 而非 ""
        //    - tool 角色消息有 tool_call_id，content 即使为空也要保留（协议约束）
        //    - 其他空消息（纯空的 user/system/assistant）丢弃，完全无信息价值
        //    - 自动压缩提示消息只用于聊天记录留痕（不发给模型，保持请求字节不变）
        messages.retain(|m| {
            if m.is_compaction_notice() {
                return false;
            }
            if m.content.is_empty() {
                match m.role.as_str() {
                    // tool 消息：即使 content 为空，tool_call_id 仍有协议价值
                    "tool" => m.tool_call_id.is_some(),
                    // assistant 有 tool_calls 时 content 允许为空
                    "assistant" => m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty()),
                    // user/system：空 content 完全无信息
                    _ => false,
                }
            } else {
                true
            }
        });

        Self {
            model: model.into(),
            messages,
            tools: None,
            tool_choice: None,
            max_tokens: None,
            temperature: None,
            stream: None,
            stop: None,
            extended_thinking: None,
            reasoning_effort: None,
            cancel_token: None,
            prompt_cache_key: None,
            structured_output: None,
        }
    }

    /// 设置结构化输出约束（provider 不支持时会在发送前显式报错）
    pub fn with_structured_output(
        mut self,
        config: crate::structured_output::StructuredOutputConfig,
    ) -> Self {
        self.structured_output = Some(config);
        self
    }

    /// 设置缓存路由键（会话稳定键；provider 层按三档门控决定是否发送）
    pub fn with_prompt_cache_key(mut self, key: impl Into<String>) -> Self {
        self.prompt_cache_key = Some(key.into());
        self
    }

    /// 设置可用工具
    /// 设置工具列表（接受 `Vec` 或 `Arc<Vec<_>>`，内部零拷贝共享）
    pub fn with_tools(mut self, tools: impl Into<std::sync::Arc<Vec<ToolDefinition>>>) -> Self {
        self.tools = Some(tools.into());
        self
    }

    /// 设置工具选择策略
    pub fn with_tool_choice(mut self, choice: ToolChoice) -> Self {
        self.tool_choice = Some(choice);
        self
    }

    /// 设置最大输出 Token
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// 设置温度
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// 启用流式输出
    pub fn with_stream(mut self, stream: bool) -> Self {
        self.stream = Some(stream);
        self
    }

    /// 设置扩展思考配置
    pub fn with_extended_thinking(mut self, config: ExtendedThinkingConfig) -> Self {
        self.extended_thinking = Some(config);
        self
    }

    /// 设置推理强度（调用方需先确认模型支持，见 `model_catalog::supports_reasoning`）
    pub fn with_reasoning_effort(
        mut self,
        effort: crate::reasoning_effort::ReasoningEffort,
    ) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// 设置取消令牌（用于打断重试退避 / 等待网络恢复）
    pub fn with_cancel_token(mut self, token: tokio_util::sync::CancellationToken) -> Self {
        self.cancel_token = Some(token);
        self
    }
}

// =============================================================================
// 模型推理响应
// =============================================================================

/// 非流式响应里携带的引擎级捕获数据（A2）。
///
/// 与 `ChatStreamChunk` 上的同名字段同一语义，区别只是**整段一次性到达**——
/// 非流式没有增量，一次响应就是一次完整生成。普通托管 provider 不会填这些
/// 字段（`has_engine_data()` 为 false），上层照旧按 `CaptureLevel::Text` 降级，
/// 不做任何伪造；只有 vLLM/SGLang 这类开了 `return_token_ids` 的本地引擎会填。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResponseCapture {
    /// 引擎返回的 prompt token id
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_token_ids: Vec<u32>,
    /// 引擎返回的 completion token id
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_token_ids: Vec<u32>,
    /// 与 completion token id 对齐的 logprob
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_token_logps: Vec<f64>,
    /// 捕获质量告警（哨兵错位、模式不可用等）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// provider 探测到的 logprob 模式（processed / raw / unknown）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logprob_mode: Option<String>,
}

impl ResponseCapture {
    /// 本次响应是否带有任何引擎级数据（决定是否值得落捕获）。
    pub fn has_engine_data(&self) -> bool {
        !self.prompt_token_ids.is_empty()
            || !self.completion_token_ids.is_empty()
            || !self.per_token_logps.is_empty()
    }

    /// 结构是否为空（用于 serde 跳过序列化）。
    pub fn is_empty(&self) -> bool {
        !self.has_engine_data() && self.warnings.is_empty() && self.logprob_mode.is_none()
    }
}

/// 模型推理响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    /// 响应 ID
    pub id: String,

    /// 使用的模型
    pub model: String,

    /// 响应消息列表
    pub choices: Vec<Choice>,

    /// 使用统计
    pub usage: Usage,

    /// 引擎级 token 捕获（A2）。普通 provider 为空结构，不影响既有行为。
    #[serde(default, skip_serializing_if = "ResponseCapture::is_empty")]
    pub capture: ResponseCapture,

    /// 扩展思考内容（如果启用了 extended thinking）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingBlock>,
}

/// 响应选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    /// 选项索引
    pub index: u32,

    /// 响应消息
    pub message: ChatMessage,

    /// 终止原因：stop, length, tool_calls, content_filter
    pub finish_reason: String,
}

/// Token 使用统计
#[derive(Debug, Clone, Serialize, Default)]
pub struct Usage {
    /// 输入 Token 数
    pub prompt_tokens: u32,

    /// 输出 Token 数
    pub completion_tokens: u32,

    /// 总 Token 数
    pub total_tokens: u32,

    /// 缓存命中的输入 Token 数（Anthropic / OpenAI 的 prompt cache）
    /// 命中部分通常按 10% 计费，是节省成本的关键指标
    #[serde(default)]
    pub cache_read_input_tokens: u32,

    /// 创建缓存所写入的 Token 数（首次缓存写入按 125% 计费）
    #[serde(default)]
    pub cache_creation_input_tokens: u32,

    /// provider 是否**明确上报**了缓存字段（即使上报值为 0）。
    ///
    /// 用于区分「真的 0 命中」与「该网关压根不返回缓存字段」：前者是要修的问题，
    /// 后者是观测盲区，混在一起会把命中率统计和后续归因带偏。手工构造的 usage
    /// （Anthropic / Gemini / Bedrock 等显式解析缓存字段的链路）一律视为已上报。
    pub cache_fields_reported: bool,
}

impl Usage {
    /// 合并 OpenAI 的 `prompt_tokens_details.cached_tokens` 到 `cache_read_input_tokens`
    ///
    /// OpenAI 的 usage 结构为：
    /// ```json
    /// {"prompt_tokens": N, "prompt_tokens_details": {"cached_tokens": M}}
    /// ```
    /// 其中 `cached_tokens` 表示从 prompt cache 命中读取的 token 数，
    /// 语义等价于 Anthropic 的 `cache_read_input_tokens`。
    ///
    /// 调用此方法后，`cache_read_input_tokens` 取 `max(已有值, cached_tokens)`，
    /// 避免覆盖 Anthropic provider 已填充的值。
    fn merge_openai_cached_tokens(&mut self, cached_tokens: u32) {
        if cached_tokens > self.cache_read_input_tokens {
            self.cache_read_input_tokens = cached_tokens;
        }
    }

    /// 逐请求缓存命中日志（target "cache"）：输入缓存调优的测量基线。
    ///
    /// 每请求一条 INFO：模型、账单口径 prompt、cache_read/creation 与命中率。
    /// 分母用账单口径（OpenAI 协议 prompt 已含缓存命中；Anthropic 三块并列求和），
    /// 见 [`Self::billable_input_tokens`]。
    pub fn log_cache_hit(&self, model: &str, provider: crate::provider::ProviderType) {
        // 网关未上报缓存字段时不能打 0.0%——那会把"观测盲区"伪装成"缓存全失效"，
        // 让后续归因（网关亲和 / 前缀抖动）建立在错误的基线上。
        if !self.cache_fields_reported {
            tracing::info!(
                target: "cache",
                model = %model,
                prompt = self.prompt_tokens,
                "输入缓存命中率 n/a（provider 未上报缓存字段，该请求不计入命中率统计）"
            );
            return;
        }
        let billed = self.billable_input_tokens(provider) as f64;
        let ratio = if billed > 0.0 {
            self.cache_read_input_tokens as f64 / billed * 100.0
        } else {
            0.0
        };
        tracing::info!(
            target: "cache",
            model = %model,
            prompt = self.prompt_tokens,
            cache_read = self.cache_read_input_tokens,
            cache_creation = self.cache_creation_input_tokens,
            "输入缓存命中率 {:.1}%",
            ratio
        );
    }

    /// 账单口径的输入 Token 数（本次请求实际发送给模型、厂商按输入计费的全部 token）。
    ///
    /// 不同厂商对缓存字段的口径不同，直接累加 `prompt_tokens` 会在部分协议下漏算：
    /// - **Anthropic 协议**：`input_tokens` 与 `cache_read_input_tokens` /
    ///   `cache_creation_input_tokens` 是**并列三块**，总输入 = 三者之和
    ///   （缓存读取按 ~10% 计费、缓存写入按 125% 计费，但都是本次发送的输入 token）。
    /// - **OpenAI / DeepSeek 等协议**：`prompt_tokens` **已包含**缓存命中部分
    ///   （`prompt_tokens_details.cached_tokens` / `prompt_cache_hit_tokens` 是其子集），
    ///   直接使用即可，再加缓存字段会翻倍。
    ///
    /// 任务总结 / 用量账本统一使用本方法，保证展示值与厂商账单口径一致。
    pub fn billable_input_tokens(&self, provider: crate::provider::ProviderType) -> u64 {
        use crate::provider::ProviderType;
        let base = self.prompt_tokens as u64;
        match provider {
            ProviderType::Anthropic => {
                base + self.cache_read_input_tokens as u64 + self.cache_creation_input_tokens as u64
            }
            // OpenAI/DeepSeek/Qwen/智谱/Ollama 等：prompt_tokens 已含缓存命中
            _ => base,
        }
    }
}

/// 为 Usage 实现自定义 Deserialize，统一处理 OpenAI/Anthropic 的 cache 字段
///
/// 兼容三种格式：
/// 1. Anthropic: `{"input_tokens": N, "cache_read_input_tokens": M, "cache_creation_input_tokens": K}`
///    （注意：Anthropic 用 input_tokens 而非 prompt_tokens，但 sinocode 的 provider
///    层手动构建 Usage，不会走这个 Deserialize；只有 OpenAI 兼容 API 会走）
/// 2. OpenAI: `{"prompt_tokens": N, "completion_tokens": M, "total_tokens": K,
///            "prompt_tokens_details": {"cached_tokens": C}}`
/// 3. 旧格式: `{"prompt_tokens": N, "completion_tokens": M, "total_tokens": K}`
impl<'de> Deserialize<'de> for Usage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct RawUsage {
            prompt_tokens: u32,
            completion_tokens: u32,
            total_tokens: u32,
            // 用 Option 保留「字段是否出现」：0 和「未上报」语义完全不同。
            cache_read_input_tokens: Option<u32>,
            cache_creation_input_tokens: Option<u32>,
            // OpenAI 的嵌套字段：prompt_tokens_details.cached_tokens
            prompt_tokens_details: Option<PromptTokensDetails>,
            // DeepSeek 的缓存字段：prompt_cache_hit_tokens（命中）/ prompt_cache_miss_tokens（未命中）
            prompt_cache_hit_tokens: Option<u32>,
            prompt_cache_miss_tokens: Option<u32>,
            // Anthropic 的别名（部分兼容 API 可能用这些字段名）
            input_tokens: Option<u32>,
            output_tokens: Option<u32>,
            // 本结构自身序列化后的回读（会话快照 / 事件帧）：优先信任原值
            cache_fields_reported: Option<bool>,
        }

        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct PromptTokensDetails {
            cached_tokens: u32,
        }

        let raw = RawUsage::deserialize(deserializer)?;
        // 优先用 prompt_tokens（OpenAI），为 0 时回退到 input_tokens（Anthropic 别名）
        let prompt_tokens = if raw.prompt_tokens > 0 {
            raw.prompt_tokens
        } else {
            raw.input_tokens.unwrap_or(0)
        };
        let completion_tokens = if raw.completion_tokens > 0 {
            raw.completion_tokens
        } else {
            raw.output_tokens.unwrap_or(0)
        };
        let total_tokens = if raw.total_tokens > 0 {
            raw.total_tokens
        } else {
            prompt_tokens.saturating_add(completion_tokens)
        };

        // 「上报了缓存字段」= 响应体里出现过任一缓存相关键（哪怕值为 0）。
        // 本结构自身序列化后的回读（`cache_fields_reported` 已存在）优先信任原值。
        let cache_fields_reported = raw.cache_fields_reported.unwrap_or_else(|| {
            raw.cache_read_input_tokens.is_some()
                || raw.cache_creation_input_tokens.is_some()
                || raw.prompt_tokens_details.is_some()
                || raw.prompt_cache_hit_tokens.is_some()
                || raw.prompt_cache_miss_tokens.is_some()
        });

        let mut usage = Usage {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cache_read_input_tokens: raw.cache_read_input_tokens.unwrap_or(0),
            cache_creation_input_tokens: raw.cache_creation_input_tokens.unwrap_or(0),
            cache_fields_reported,
        };

        // 合并 OpenAI 的 prompt_tokens_details.cached_tokens
        if let Some(details) = raw.prompt_tokens_details {
            usage.merge_openai_cached_tokens(details.cached_tokens);
        }
        // 合并 DeepSeek 的 prompt_cache_hit_tokens（命中缓存的部分即为 cache read）
        usage.merge_openai_cached_tokens(raw.prompt_cache_hit_tokens.unwrap_or(0));

        Ok(usage)
    }
}

// =============================================================================
// 流式响应
// =============================================================================

/// 流式响应块
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatStreamChunk {
    /// 响应块 ID（部分聚合网关的增量块可能缺此字段，缺省时容忍为 ""，避免整条 chunk 被丢弃）
    #[serde(default)]
    pub id: String,

    /// 模型（同上，缺省容忍，避免 reasoning/正文增量整条丢失）
    #[serde(default)]
    pub model: String,

    /// 增量内容（部分网关的收尾块只带 `usage`、完全没有 `choices`，缺省容忍：
    /// 这类载荷此前会整条反序列化失败，用量信息被当作「解析失败」丢掉）
    #[serde(default)]
    pub choices: Vec<StreamChoice>,

    /// 使用量（流式响应的最后一个 chunk 可能包含）
    #[serde(default)]
    pub usage: Option<Usage>,

    /// Anthropic thinking 块的签名增量（`signature_delta` 事件）。
    ///
    /// 与 `choices[].delta.thinking` 分开承载：签名在思考文本结束后才到达，
    /// 且必须随助手消息持久化、在下一轮原样回放（见 `ChatMessage.thinking_signature`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,

    /// TT-004: 引擎直接返回的真实 token id（借鉴 OpenEnv RFC 006，绝不本地重分词）。
    ///
    /// vLLM 以 `--return-tokens-as-token-ids` 启动时在 `choices[].token_ids` 返回
    /// completion id，在顶层 `prompt_token_ids` 返回 prompt id；SGLang 形态类似。
    /// 普通 provider 不含这些字段时为 None，逐字节兼容既有流。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_token_ids: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_token_ids: Option<Vec<u32>>,
    /// 与 completion token id 对齐的 logprob（vLLM `logprobs.content[].logprob`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_token_logps: Option<Vec<f64>>,
    /// 捕获质量告警（由 provider 解析层写入，例如 token/logprob 哨兵错位）。
    /// 不参与文本渲染，仅用于训练轨迹质量门控。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_warnings: Vec<String>,
    /// provider 探测到的 logprob 模式（processed / raw / unknown）。
    /// 仅 OpenAI 兼容本地引擎提供；托管 provider 为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_logprob_mode: Option<String>,
}

/// 流式响应选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamChoice {
    /// 选项索引（缺省容忍，避免整条 chunk 被丢弃）
    #[serde(default)]
    pub index: u32,

    /// 增量消息（缺省容忍：部分网关的最终 chunk 只带 `finish_reason` / `usage`）
    #[serde(default)]
    pub delta: DeltaMessage,

    /// 终止原因
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
}

/// 增量消息
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeltaMessage {
    /// 增量内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    /// 增量工具调用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallDelta>>,

    /// 增量思考内容（扩展思考模式下的思考片段）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,

    /// DeepSeek 推理内容（reasoning_content）；Ecloud 等聚合平台的 reasoning 字段经 serde alias 并入
    #[serde(default, alias = "reasoning")]
    pub reasoning_content: Option<String>,
}

/// 增量工具调用
///
/// 兼容两种流式响应格式：
/// - OpenAI 标准：`{"index":0,"id":"...","function":{"name":"...","arguments":"..."}}`
/// - 扁平格式：`{"index":0,"id":"...","name":"...","arguments":"..."}`
///
/// 自定义反序列化会将 `function.name`/`function.arguments` 提升到顶层字段，
/// 确保 `name`/`arguments` 在两种格式下都能正确解析。
///
/// 另外对聚合网关的两种常见偏差做容忍（此前会让整条 chunk 反序列化失败、
/// 被上层静默丢弃，表现为「工具调用只剩名字、参数全空」）：
/// - 续传增量缺 `index`：缺省为 0（单工具调用场景正确；多工具调用同轮缺 index
///   时无法区分归属，至少保住已到达的参数）
/// - `arguments` 是 JSON 对象/数组而非字符串：直接取其紧凑 JSON 作为完整参数
#[derive(Debug, Clone, Serialize)]
pub struct ToolCallDelta {
    /// 工具调用索引
    pub index: u32,

    /// 工具调用 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    /// 工具名称
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// 工具参数（JSON 字符串片段）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// 把 `arguments` 归一为字符串：字符串原样，对象/数组等序列化为紧凑 JSON。
fn normalize_arguments_value(value: Option<serde_json::Value>) -> Option<String> {
    match value? {
        serde_json::Value::String(s) => Some(s),
        other => Some(other.to_string()),
    }
}

impl<'de> Deserialize<'de> for ToolCallDelta {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Helper {
            #[serde(default)]
            index: u32,
            #[serde(default)]
            id: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            arguments: Option<serde_json::Value>,
            #[serde(default)]
            function: Option<FunctionHelper>,
        }

        #[derive(Deserialize)]
        struct FunctionHelper {
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            arguments: Option<serde_json::Value>,
        }

        let h = Helper::deserialize(deserializer)?;
        // 顶层字段优先；若为 None 则从 function 对象提升（OpenAI 标准格式）
        let name = h
            .name
            .or_else(|| h.function.as_ref().and_then(|f| f.name.clone()));
        let arguments = normalize_arguments_value(h.arguments).or_else(|| {
            normalize_arguments_value(h.function.as_ref().and_then(|f| f.arguments.clone()))
        });

        Ok(ToolCallDelta {
            index: h.index,
            id: h.id,
            name,
            arguments,
        })
    }
}

// =============================================================================
// 工具定义
// =============================================================================

/// 工具定义（符合 OpenAI Function Calling 格式）
///
/// 兼容 Tool 格式和 MCP 协议的 Tool 定义。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// 工具类型（通常为 "function"）
    #[serde(rename = "type")]
    pub tool_type: String,

    /// 工具函数定义
    pub function: FunctionDefinition,

    /// Anthropic Prompt Caching 控制
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

/// Anthropic 缓存控制
///
/// 用于 Prompt Caching，标记哪些内容应被缓存以降低延迟和成本。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheControl {
    /// 缓存类型，目前仅支持 "ephemeral"
    #[serde(rename = "type")]
    pub cache_type: String,
}

/// 函数定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionDefinition {
    /// 函数名称（建议使用前缀命名，如 file_read, git_commit）
    pub name: String,

    /// 函数描述（精简为"何时使用"，而非"是什么"）
    pub description: String,

    /// 参数 JSON Schema
    pub parameters: serde_json::Value,
}

/// 工具调用请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// 工具调用 ID
    pub id: String,

    /// 工具类型
    #[serde(rename = "type")]
    pub call_type: String,

    /// 函数调用详情
    pub function: FunctionCall,
}

/// 函数调用详情
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    /// 函数名称
    pub name: String,

    /// 函数参数（JSON 字符串）
    pub arguments: String,
}

// =============================================================================
// 工具调用参数修复 / 完整性判定
// =============================================================================

/// 判定一串「已完成」的 tool_call `arguments` 文本是否为完整、合法的 JSON 对象。
///
/// 对标 Pi `parseToolCallArguments`（`packages/ai/src/utils/json-parse.ts:106`）：
/// 一次工具调用**结束后**，它的参数文本必须是原样可直接解析的 JSON 对象；
/// 任何靠补后缀、截断前缀「救」出来的合法 JSON 都可能是**语义不完整**的
/// （例如 `{"file_path":"x", "content":"<长文>"` 被补成
/// `{"file_path":"x", "content":"<长文>"}`，或回退成 `{"file_path":"x"}`），
/// 一旦拿去执行就会静默写入半截内容 / 缺参报错，模型随后反复原样重试。
///
/// 返回 `Ok(())` 仅表示「文本本身完整合法，可安全执行」；`Err` 表示数据已在
/// 流式传输中被截断/损坏，调用方**不得执行**，应整批失败并让模型重发。
pub fn check_finished_tool_arguments(args: &str) -> Result<(), String> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Err("参数文本为空".to_string());
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(v) if v.is_object() => Ok(()),
        Ok(_) => Err("参数不是 JSON 对象".to_string()),
        Err(e) => Err(format!("参数 JSON 不完整或非法: {}", e)),
    }
}

/// 清洗会话历史里的 tool_call `arguments`，使其可安全回放到 API 请求。
///
/// 流式响应中断（网络错误 / 超时 / 达到 max_tokens）可能让历史消息里的
/// `arguments` 变成半截 JSON，直接回放会触发 API 400 "Invalid request
/// parameters"。这里把它归一成合法的空对象 `{}`——**绝不补全成看似完整、
/// 实则缺参的对象**：
///
/// - 补后缀会把 `{"file_path":"x", "content":"<长文>"` 变成合法但 content
///   被截短的 JSON；下游 `filter_truncated_tool_calls` 只丢 `{}`/`null`，
///   空参守卫也只看 `object.is_empty()`，于是这个「合法的残缺对象」会一路
///   通过校验、被真正执行，写坏文件或抛 `content is a required property`。
/// - 归一为 `{}` 则明确表示「这次没有可用参数」，现有空参守卫 / 截断过滤
///   会拦下它；配合 [`check_finished_tool_arguments`] 在流式收尾处的整批
///   失败化，模型能拿到准确反馈而不是反复重试同一组坏参数。
///
/// 该函数只用于**历史/请求侧**的协议清洗；当前轮工具调用能否执行，由
/// `check_finished_tool_arguments` 在 `collect_stream` 收尾时判定。
pub fn repair_json_arguments(args: &str) -> String {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return args.to_string();
    }
    let preview: String = trimmed.chars().take(80).collect();
    tracing::warn!(
        "工具调用参数在流式传输中被截断/损坏，拒绝补全为残缺对象，回退为空对象: {}...",
        preview
    );
    "{}".to_string()
}

// =============================================================================
// 工具选择策略
// =============================================================================

/// 工具选择策略
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolChoice {
    /// 不调用任何工具
    None,
    /// 自动选择（模型自行决定）
    Auto,
    /// 必须调用至少一个工具（OpenAI 协议 `"required"`）
    ///
    /// 仅由声明 `supports_forced_tool_choice()` 的 provider 使用；其他协议
    /// （Anthropic `"any"`、Gemini `ANY` 等）尚未映射，不得消费该值。
    Required,
    /// 必须调用指定工具
    Specific {
        #[serde(rename = "type")]
        choice_type: String,
        function: ToolChoiceFunction,
    },
}

impl ToolChoice {
    /// 序列化为 OpenAI API 兼容的 JSON 值
    pub fn to_api_value(&self) -> serde_json::Value {
        match self {
            ToolChoice::None => serde_json::json!("none"),
            ToolChoice::Auto => serde_json::json!("auto"),
            ToolChoice::Required => serde_json::json!("required"),
            ToolChoice::Specific {
                choice_type,
                function,
            } => serde_json::json!({
                "type": choice_type,
                "function": function
            }),
        }
    }
}

/// 指定工具选择
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolChoiceFunction {
    pub name: String,
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// A2 兼容性：既有的 provider 响应体里根本没有 `capture` 字段，反序列化必须
    /// 照旧成功（`#[serde(default)]`），否则这次改动会打断所有 provider。
    #[test]
    fn chat_response_deserializes_without_capture_field() {
        let json = serde_json::json!({
            "id": "chatcmpl-1",
            "model": "qwen",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        });
        let resp: ChatResponse = serde_json::from_value(json).expect("缺 capture 字段也应能解析");
        assert!(!resp.capture.has_engine_data());
        assert!(resp.capture.is_empty());
    }

    /// 空捕获不参与序列化：普通托管 provider 的响应 JSON 不该多出 `capture: {}`。
    #[test]
    fn response_capture_is_skipped_when_empty() {
        let resp = ChatResponse {
            id: "x".to_string(),
            model: "m".to_string(),
            choices: Vec::new(),
            usage: Usage::default(),
            capture: ResponseCapture::default(),
            thinking: None,
        };
        let value = serde_json::to_value(&resp).expect("序列化");
        assert!(
            value.get("capture").is_none(),
            "空捕获应被 skip_serializing_if 跳过，实际: {value}"
        );
    }

    /// 有引擎数据时才写出 `capture`，且字段能原样往返。
    #[test]
    fn response_capture_roundtrips_when_populated() {
        let capture = ResponseCapture {
            prompt_token_ids: vec![1, 2, 3],
            completion_token_ids: vec![4, 5],
            per_token_logps: vec![-0.5, -1.25],
            warnings: vec!["no_prompt_token_ids".to_string()],
            logprob_mode: Some("processed".to_string()),
        };
        assert!(capture.has_engine_data());
        assert!(!capture.is_empty());
        let json = serde_json::to_string(&capture).expect("序列化");
        let back: ResponseCapture = serde_json::from_str(&json).expect("反序列化");
        assert_eq!(back, capture);
    }

    #[test]
    fn test_chat_message_user() {
        let msg = ChatMessage::user("Hello");
        assert_eq!(msg.role, "user");
        assert_eq!(msg.content.as_text(), "Hello");
    }

    #[test]
    fn test_chat_request_builder() {
        let request = ChatRequest::new("gpt-5", vec![ChatMessage::user("Hi")])
            .with_temperature(0.7)
            .with_max_tokens(4096)
            .with_stream(true);

        assert_eq!(request.model, "gpt-5");
        assert_eq!(request.temperature, Some(0.7));
        assert_eq!(request.max_tokens, Some(4096));
        assert_eq!(request.stream, Some(true));
    }

    #[test]
    fn test_tool_definition_serialization() {
        let tool = ToolDefinition {
            tool_type: "function".to_string(),
            function: FunctionDefinition {
                name: "read_file".to_string(),
                description: "读取文件内容".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"}
                    },
                    "required": ["path"]
                }),
            },
            cache_control: None,
        };

        let json = serde_json::to_string(&tool).unwrap();
        assert!(json.contains("read_file"));
        assert!(json.contains("function"));
    }

    #[test]
    fn test_extended_thinking_config_default() {
        let config = ExtendedThinkingConfig::default();
        // v1.0.597：默认改为开启。GUI 设置页的开关已移除，若仍默认关闭，
        // Anthropic 系用户会永久失去扩展思考；而 OpenAI 系经 agent_effort_level
        // 默认就有 Medium 档，两条通道默认须一致。
        // budget_tokens 仍为 None：语义是「未显式定档」，由
        // AgentLoop::effective_thinking_level 按任务难度自动定档。
        assert!(config.enabled);
        assert_eq!(config.effort_level, EffortLevel::Medium);
        assert_eq!(config.budget_tokens, None);
    }

    /// v1.0.597：CLI `/config set` 与 GUI `set_config` 共用的档位解析。
    ///
    /// 钉住三件容易漂移的事：
    /// 1. `auto` 必须返回 `None`（清显式定档），而不是"某个档位"；
    /// 2. 显式档位必须同时派生预算（`budget_tokens.is_some()` 是「显式定档」标记）；
    /// 3. `none` 档必须**不留预算**——否则「档位=不思考 却带预算」矛盾，
    ///    且 `budget=None` 这条判据会失去唯一含义。
    #[test]
    fn test_from_level_str_semantics() {
        // auto 家族 → None（表示清除显式定档）
        for s in ["auto", "default", "reset", "AUTO"] {
            assert!(
                ExtendedThinkingConfig::from_level_str(s).unwrap().is_none(),
                "{s} 应表示 auto（清除定档）"
            );
        }

        // 显式档位 → 预算按档位派生
        let cases = [
            ("low", EffortLevel::Low, 4_000),
            ("medium", EffortLevel::Medium, 10_000),
            ("med", EffortLevel::Medium, 10_000),
            ("high", EffortLevel::High, 32_000),
            ("xhigh", EffortLevel::XHigh, 64_000),
            ("extreme", EffortLevel::XHigh, 64_000),
        ];
        for (s, want_level, want_budget) in cases {
            let (level, cfg) = ExtendedThinkingConfig::from_level_str(s)
                .unwrap()
                .unwrap_or_else(|| panic!("{s} 应是显式档位"));
            assert_eq!(level, want_level, "{s} 档位");
            assert_eq!(cfg.budget_tokens, Some(want_budget), "{s} 预算");
            assert!(cfg.enabled, "{s} 应启用思考");
        }

        // none → 关闭 + 不留预算
        let (level, cfg) = ExtendedThinkingConfig::from_level_str("none")
            .unwrap()
            .expect("none 是显式档位（关闭）");
        assert_eq!(level, EffortLevel::None);
        assert!(!cfg.enabled);
        assert_eq!(cfg.budget_tokens, None, "none 档不得残留预算");

        // 非法值 → Err，且报错里带可选清单
        let err = ExtendedThinkingConfig::from_level_str("疯狂").unwrap_err();
        assert!(err.contains("无效思考级别"), "{err}");
        assert!(err.contains("auto"), "报错应提示 auto 选项: {err}");
    }

    #[test]
    fn test_extended_thinking_config_enabled() {
        let config = ExtendedThinkingConfig::enabled(10_000);
        assert!(config.enabled);
        assert_eq!(config.budget_tokens, Some(10_000));
    }

    #[test]
    fn test_effort_level_budget() {
        assert_eq!(
            ExtendedThinkingConfig::default_budget_for_level(&EffortLevel::Low),
            4_000
        );
        assert_eq!(
            ExtendedThinkingConfig::default_budget_for_level(&EffortLevel::Medium),
            10_000
        );
        assert_eq!(
            ExtendedThinkingConfig::default_budget_for_level(&EffortLevel::High),
            32_000
        );
        assert_eq!(
            ExtendedThinkingConfig::default_budget_for_level(&EffortLevel::XHigh),
            64_000
        );
    }

    #[test]
    fn test_chat_request_with_extended_thinking() {
        let request = ChatRequest::new("claude-sonnet-4-20250514", vec![ChatMessage::user("Hi")])
            .with_extended_thinking(ExtendedThinkingConfig::enabled(10_000));

        assert!(request.extended_thinking.is_some());
        let config = request.extended_thinking.unwrap();
        assert!(config.enabled);
        assert_eq!(config.budget_tokens, Some(10_000));
    }

    #[test]
    fn test_thinking_block_serialization() {
        let block = ThinkingBlock {
            thinking: "让我思考一下这个问题...".to_string(),
            token_count: Some(50),
            signature: Some("sig-abc".to_string()),
        };
        let json = serde_json::to_string(&block).unwrap();
        assert!(json.contains("thinking"));
        assert!(json.contains("token_count"));
        assert!(json.contains("sig-abc"));
    }

    #[test]
    fn test_usage_default_cache_fields_zero() {
        let usage = Usage::default();
        assert_eq!(usage.prompt_tokens, 0);
        assert_eq!(usage.completion_tokens, 0);
        assert_eq!(usage.total_tokens, 0);
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 0);
    }

    #[test]
    fn test_usage_backward_compatibility_no_cache_fields() {
        // 模拟旧版本 JSON（无 cache 字段），应能正确反序列化
        let old_json = r#"{"prompt_tokens":100,"completion_tokens":50,"total_tokens":150}"#;
        let usage: Usage = serde_json::from_str(old_json).unwrap();
        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.completion_tokens, 50);
        assert_eq!(usage.total_tokens, 150);
        // 缓存字段应默认为 0
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 0);
    }

    #[test]
    fn test_usage_with_cache_fields_roundtrip() {
        let usage = Usage {
            cache_fields_reported: true,
            prompt_tokens: 1000,
            completion_tokens: 500,
            total_tokens: 1500,
            cache_read_input_tokens: 800,
            cache_creation_input_tokens: 200,
        };
        let json = serde_json::to_string(&usage).unwrap();
        let deserialized: Usage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.prompt_tokens, 1000);
        assert_eq!(deserialized.completion_tokens, 500);
        assert_eq!(deserialized.total_tokens, 1500);
        assert_eq!(deserialized.cache_read_input_tokens, 800);
        assert_eq!(deserialized.cache_creation_input_tokens, 200);
        assert!(deserialized.cache_fields_reported);
    }

    /// 缓存字段「是否出现」必须可观测：网关不回缓存字段时命中率是盲区，
    /// 不能被当成「真的 0 命中」（v1.0.640）。
    #[test]
    fn test_usage_cache_fields_reported_distinguishes_absent_from_zero() {
        // 未带任何缓存字段：不是「0 命中」，而是「没上报」
        let absent: Usage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"completion_tokens":10,"total_tokens":1010}"#,
        )
        .unwrap();
        assert!(!absent.cache_fields_reported);
        assert_eq!(absent.cache_read_input_tokens, 0);

        // OpenAI 明确上报 cached_tokens=0：是「真的 0 命中」
        let zero: Usage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"completion_tokens":10,"prompt_tokens_details":{"cached_tokens":0}}"#,
        )
        .unwrap();
        assert!(zero.cache_fields_reported);
        assert_eq!(zero.cache_read_input_tokens, 0);

        // DeepSeek 的 prompt_cache_hit_tokens 存在（哪怕 0）同样算已上报
        let deepseek: Usage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"prompt_cache_hit_tokens":0,"prompt_cache_miss_tokens":1000}"#,
        )
        .unwrap();
        assert!(deepseek.cache_fields_reported);
    }

    #[test]
    fn test_repair_json_arguments() {
        // 空 → {}
        assert_eq!(repair_json_arguments(""), "{}");
        assert_eq!(repair_json_arguments("   "), "{}");
        // 合法 JSON 原样返回
        assert_eq!(
            repair_json_arguments(r#"{"path":"E:\\test"}"#),
            r#"{"path":"E:\\test"}"#
        );
        // 截断 / 损坏的 JSON 一律回退为 `{}`，绝不补全成「合法但缺参」的残缺对象。
        // 会话实证：session_202611042048359350000 里 write_file 的
        // `{"file_path":"...", "content":"<长文>"` 被补 `}` 后 content 丢失，
        // 变成 `{"file_path":"..."}` 一路通过校验并执行，模型连续 47 次
        // 拿到 "content is a required property" 反复原样重试。
        assert_eq!(
            repair_json_arguments(r#"{"path":"E:\\develop\\csip-php""#),
            "{}"
        );
        assert_eq!(repair_json_arguments(r#"{"path":"E:\\test"#), "{}");
        assert_eq!(repair_json_arguments(r#"{"files":["a.txt","b.txt"#), "{}");
        assert_eq!(repair_json_arguments(r#"{"path": "unclosed"#), "{}");
        // 结构性语法错误 → {}
        assert_eq!(repair_json_arguments(r#"{"path" "no-colon"#), "{}");
        assert_eq!(repair_json_arguments("not json at all"), "{}");
        // 真实事故形态：content 被截断在末尾，补全后缀本会产出「合法但缺参」对象
        let truncated = "{\"file_path\":\"D:/x.md\", \"content\":\"# Performance";
        assert_eq!(repair_json_arguments(truncated), "{}");
    }

    #[test]
    fn test_check_finished_tool_arguments() {
        // 完整合法对象 → 可执行
        assert!(check_finished_tool_arguments(r#"{"file_path":"D:/x.md","content":"ok"}"#).is_ok());
        // 空 / 非对象 / 截断 → 拒绝执行
        assert!(check_finished_tool_arguments("").is_err());
        assert!(check_finished_tool_arguments("   ").is_err());
        assert!(check_finished_tool_arguments("null").is_err());
        assert!(check_finished_tool_arguments("[]").is_err());
        assert!(check_finished_tool_arguments(r#"{"file_path":"D:/x.md""#).is_err());
        let truncated = "{\"file_path\":\"D:/x.md\",\"content\":\"# Sino";
        assert!(check_finished_tool_arguments(truncated).is_err());
        // 关键回归：一个「合法但缺必填参数」的对象仍算文本完整（由 schema 校验拦截），
        // 但被截断后补 `}` 得到的残缺对象必须在这里被识别为不完整。
        assert!(check_finished_tool_arguments(r#"{"file_path":"D:/x.md"}"#).is_ok());
    }

    fn parse_delta(json: &str) -> ToolCallDelta {
        serde_json::from_str::<ToolCallDelta>(json)
            .unwrap_or_else(|e| panic!("增量应可解析: {json} ({e})"))
    }

    #[test]
    fn test_tool_call_delta_accepts_nested_and_flat_formats() {
        let nested = parse_delta(
            r#"{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"file_path\":"}}"#,
        );
        assert_eq!(nested.name.as_deref(), Some("read_file"));
        assert_eq!(nested.arguments.as_deref(), Some(r#"{"file_path":"#));

        let flat = parse_delta(
            r#"{"index":1,"id":"call_2","name":"search_files","arguments":"{\"content\":"}"#,
        );
        assert_eq!(flat.index, 1);
        assert_eq!(flat.name.as_deref(), Some("search_files"));
        assert_eq!(flat.arguments.as_deref(), Some(r#"{"content":"#));
    }

    /// 续传增量缺 `index`、参数为对象而非字符串——此前两种形态都会让整条 chunk
    /// 反序列化失败并被上游静默丢弃，会话里表现为「工具调用只剩名字，参数是 {}」。
    #[test]
    fn test_tool_call_delta_tolerates_missing_index_and_object_arguments() {
        let no_index = parse_delta(r#"{"function":{"arguments":"\"limit\": 40}"}}"#);
        assert_eq!(no_index.index, 0);
        assert_eq!(no_index.arguments.as_deref(), Some(r#""limit": 40}"#));

        let object_args = parse_delta(
            r#"{"index":0,"id":"call_3","function":{"name":"todo_write","arguments":{"merge":true}}}"#,
        );
        assert_eq!(object_args.name.as_deref(), Some("todo_write"));
        assert_eq!(
            object_args.arguments.as_deref(),
            Some(r#"{"merge":true}"#),
            "对象形态的参数应归一为紧凑 JSON 字符串"
        );
        assert_eq!(
            repair_json_arguments(object_args.arguments.as_deref().unwrap()),
            r#"{"merge":true}"#
        );
    }

    #[test]
    fn test_stream_chunk_keeps_tool_call_argument_deltas() {
        // 一条典型的续传 chunk（无 index、无 id/name）必须整体可解析，
        // 否则参数增量会随 chunk 一起消失。
        let chunk: ChatStreamChunk = serde_json::from_str(
            r#"{"id":"chatcmpl-1","choices":[{"index":0,"delta":{"tool_calls":[{"function":{"arguments":"\"path\":\"D:/x\""}}]}}]}"#,
        )
        .expect("续传 chunk 不应整体失败");
        let delta = &chunk.choices[0].delta.tool_calls.as_ref().unwrap()[0];
        assert_eq!(delta.arguments.as_deref(), Some(r#""path":"D:/x""#));
    }

    #[test]
    fn test_stream_choice_tolerates_missing_index_and_delta() {
        // 只带 finish_reason / usage 的收尾 chunk：此前缺 index 与 delta 会整条丢弃，
        // 导致 usage 与 finish_reason 一起丢失。
        let chunk: ChatStreamChunk = serde_json::from_str(
            r#"{"choices":[{"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
        )
        .expect("收尾 chunk 应可解析");
        assert_eq!(
            chunk.choices[0].finish_reason.as_deref(),
            Some("tool_calls")
        );
        assert!(chunk.choices[0].delta.content.is_none());
        assert_eq!(chunk.usage.as_ref().unwrap().total_tokens, 15);
    }

    #[test]
    fn test_chat_request_new_sanitizes_truncated_arguments() {
        // 模拟会话历史中截断的 tool_call arguments
        let msg = ChatMessage::assistant_with_tools(
            "\n\n\n",
            vec![ToolCall {
                id: "call_ac064ceaabdd474aba5f0144".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "search_files".to_string(),
                    arguments: r#"{"path":"E:\\develop\\csip-php""#.to_string(),
                },
            }],
        );
        let request = ChatRequest::new("mimo-v2.5", vec![msg]);
        let args = &request.messages[0].tool_calls.as_ref().unwrap()[0]
            .function
            .arguments;
        // 截断/损坏的 JSON 归一为 `{}`（合法且能安全回放给 API），
        // 绝不补全成「合法但缺参」的残缺对象被执行（见 repair_json_arguments）。
        assert_eq!(args, "{}");
    }

    #[test]
    fn ecloud_minimax_reasoning_field_is_absorbed() {
        // Ecloud 聚合平台流式返回把推理内容放在 delta.reasoning（而非 DeepSeek 的
        // reasoning_content），靠 serde alias 并入 reasoning_content，provider 再合并到
        // thinking，保证 minimax 长推理阶段在 CLI/GUI 可见。
        let raw = r#"{"id":"chatcmpl-x","model":"minimax-m2.5","choices":[{"index":0,"delta":{"reasoning":"user asks for a greeting in chinese"}}]}"#;
        let chunk: ChatStreamChunk =
            serde_json::from_str(raw).expect("应能解析 Ecloud 的 reasoning 字段");
        assert_eq!(
            chunk.choices[0].delta.reasoning_content.as_deref(),
            Some("user asks for a greeting in chinese")
        );
    }

    /// 回归：SCNet/DeepSeek 流式工具调用中，第一块带有效 id/name，
    /// 后续块只续传 arguments 但 id/name 为**空字符串**（非 null）。
    /// 若累积代码用空串覆盖有效值，所有 tool_call 都会因 id+name 都空被丢弃
    /// （GUI 曾出现"丢弃完全无效的 tool_call…处理了 3 个→保留0"）。
    /// 这里用真实抓到的 SCNet 流块验证：解析 + 非空保护累积后工具调用必须完整有效。
    #[test]
    fn test_scnet_tool_call_empty_continuation_preserves_id_name() {
        // 实测 SCNet（2026-08-26）流式工具调用三块 + 结束块
        let chunks = [
            r#"{"choices":[{"delta":{"content":null,"reasoning_content":null,"tool_calls":[{"index":0,"id":"call_9895b63bc9b14b699d2eee23","type":"function","function":{"name":"list_files","arguments":""}}]},"finish_reason":null,"index":0,"logprobs":null}],"object":"chat.completion.chunk","usage":null,"model":"DeepSeek-V4-Flash","id":"chatcmpl-ce9b9920"}"#,
            r#"{"choices":[{"delta":{"content":null,"reasoning_content":null,"tool_calls":[{"index":0,"id":"","type":"function","function":{"name":"","arguments":"{"}}]},"finish_reason":null,"index":0,"logprobs":null}],"object":"chat.completion.chunk","usage":null,"model":"DeepSeek-V4-Flash","id":"chatcmpl-ce9b9920"}"#,
            r#"{"choices":[{"delta":{"content":null,"reasoning_content":null,"tool_calls":[{"index":0,"id":"","type":"function","function":{"name":"","arguments":"\"path\": \".\"}"}}]},"finish_reason":null,"index":0,"logprobs":null}],"object":"chat.completion.chunk","usage":null,"model":"DeepSeek-V4-Flash","id":"chatcmpl-ce9b9920"}"#,
        ];

        // 复刻 agent/ 的非空保护累积逻辑（entry 按 index 复用同一 ToolCall）
        let mut tc = ToolCall {
            id: String::new(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: String::new(),
                arguments: String::new(),
            },
        };
        for raw in chunks {
            let mut chunk: ChatStreamChunk =
                serde_json::from_str(raw).expect("真实 SCNet 块应可解析");
            for delta in chunk.choices[0].delta.tool_calls.take().unwrap_or_default() {
                if let Some(id) = delta.id {
                    if !id.is_empty() {
                        tc.id = id;
                    }
                }
                if let Some(name) = delta.name {
                    if !name.is_empty() {
                        tc.function.name = name;
                    }
                }
                if let Some(args) = delta.arguments {
                    tc.function.arguments.push_str(&args);
                }
            }
        }

        // 若用空串覆盖有效值，id/name 会被掏空 → 回归失败
        assert_eq!(tc.id, "call_9895b63bc9b14b699d2eee23");
        assert_eq!(tc.function.name, "list_files");
        assert_eq!(tc.function.arguments, "{\"path\": \".\"}");
        assert!(!tc.id.is_empty() && !tc.function.name.is_empty());
    }

    /// v1.0.392：账单口径输入 token 回归。
    /// Anthropic 三块并列必须相加；OpenAI 系 prompt_tokens 已含缓存命中，不得翻倍。
    #[test]
    fn test_billable_input_tokens_by_provider() {
        use crate::provider::ProviderType;

        // Anthropic：input=900 + cache_read=10000 + cache_creation=500 = 11400
        let anthropic = Usage {
            cache_fields_reported: true,
            prompt_tokens: 900,
            completion_tokens: 300,
            total_tokens: 1200,
            cache_read_input_tokens: 10_000,
            cache_creation_input_tokens: 500,
        };
        assert_eq!(
            anthropic.billable_input_tokens(ProviderType::Anthropic),
            11_400
        );

        // OpenAI：prompt_tokens=10900 已包含 cached_tokens=10000（映射在 cache_read
        // 字段中），账单口径必须仍为 10900，不能再加缓存部分。
        let openai = Usage {
            cache_fields_reported: true,
            prompt_tokens: 10_900,
            completion_tokens: 300,
            total_tokens: 11_200,
            cache_read_input_tokens: 10_000,
            cache_creation_input_tokens: 0,
        };
        assert_eq!(openai.billable_input_tokens(ProviderType::OpenAI), 10_900);
        assert_eq!(openai.billable_input_tokens(ProviderType::DeepSeek), 10_900);
        assert_eq!(openai.billable_input_tokens(ProviderType::Qwen), 10_900);

        // 无缓存时两协议口径一致
        let no_cache = Usage {
            cache_fields_reported: true,
            prompt_tokens: 500,
            completion_tokens: 100,
            total_tokens: 600,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
        };
        assert_eq!(no_cache.billable_input_tokens(ProviderType::Anthropic), 500);
        assert_eq!(no_cache.billable_input_tokens(ProviderType::OpenAI), 500);
    }

    #[test]
    fn test_chat_request_with_reasoning_effort() {
        use crate::reasoning_effort::ReasoningEffort;

        let request = ChatRequest::new("o3", vec![]).with_reasoning_effort(ReasoningEffort::High);
        assert_eq!(request.reasoning_effort, Some(ReasoningEffort::High));
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["reasoning_effort"], "high");

        // 未设置时不输出该字段（保持旧请求字节，不影响前缀缓存）
        let plain = ChatRequest::new("o3", vec![]);
        assert!(serde_json::to_value(&plain)
            .unwrap()
            .get("reasoning_effort")
            .is_none());
    }

    #[test]
    fn chat_message_id_is_stable_but_never_enters_protocol_json() {
        let msg = ChatMessage::user("hello");
        let id = msg.id.clone().expect("真实消息构造器必须分配稳定 id");
        assert_eq!(id.len(), 32, "UUID v4 simple hex");

        // 协议 / API 请求字节不能带 id（prompt 前缀缓存硬约束）
        let protocol_json = serde_json::to_value(&msg).unwrap();
        assert!(
            protocol_json.get("id").is_none(),
            "id 不得进入协议 JSON: {protocol_json}"
        );
        let back: ChatMessage = serde_json::from_value(protocol_json).unwrap();
        assert!(back.id.is_none(), "协议 JSON 反序列化为无 id 的等价消息");
        assert_eq!(back.content.as_text(), "hello");

        // 会话持久化形状由 session_store 显式注入，模型层不越界
        let mut persisted = serde_json::to_value(&msg).unwrap();
        persisted
            .as_object_mut()
            .unwrap()
            .insert("id".into(), serde_json::Value::String(id.clone()));
        let restored: ChatMessage = serde_json::from_value(persisted).unwrap();
        assert_eq!(restored.id.as_deref(), Some(id.as_str()));

        // 不同实例必须拿到不同 id
        assert_ne!(msg.id, ChatMessage::user("hello").id);
    }

    #[test]
    fn test_chat_message_thinking_signature_roundtrip() {
        let mut msg = ChatMessage::assistant("回答");
        msg.reasoning_content = Some("思考".to_string());
        msg.thinking_signature = Some("sig-123".to_string());

        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["thinking_signature"], "sig-123");

        let back: ChatMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back.thinking_signature.as_deref(), Some("sig-123"));
        assert_eq!(back.reasoning_content.as_deref(), Some("思考"));
    }

    /// 自动压缩提示消息：带标记、持久化形状可还原，但不发往模型（请求字节不变）
    #[test]
    fn test_compaction_notice_is_filtered_from_request() {
        let notice = ChatMessage::compaction_notice();
        assert!(notice.is_compaction_notice());
        assert_eq!(
            notice.content.as_text(),
            ChatMessage::COMPACTION_NOTICE_TEXT
        );
        assert_eq!(
            notice.name.as_deref(),
            Some(ChatMessage::COMPACTION_NOTICE_MARKER)
        );
        // 不是 agent-injected：展示层要把它渲染成提示行，不能被注入过滤吞掉
        assert!(!notice.is_user_injected());

        let req = ChatRequest::new(
            "m",
            vec![
                ChatMessage::user("你好"),
                notice.clone(),
                ChatMessage::assistant("在"),
            ],
        );
        assert_eq!(req.messages.len(), 2);
        assert!(req.messages.iter().all(|m| !m.is_compaction_notice()));
    }
}
