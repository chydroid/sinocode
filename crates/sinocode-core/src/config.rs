// =============================================================================
// SinoCode Core - 配置管理系统
// =============================================================================
// 管理 SinoCode 的全局配置，支持：
// 1. 从 TOML 配置文件加载配置
// 2. 环境变量覆盖配置项
// 3. 多层级配置文件查找（项目级 → 用户级）
// 4. API Key 安全获取（配置文件 + 环境变量回退）
// =============================================================================

use crate::agent::AgentLoopConfig;
use serde::{Deserialize, Serialize};
use sinocode_models::provider::{
    AnthropicProvider, DeepSeekProvider, ModelProvider, MultiKeyProvider, OpenAiProvider,
    ProviderConfig, QwenProvider, WenxinProvider, ZhipuProvider,
};
use sinocode_models::router::{ModelRouter, RouterConfig};
use sinocode_tools::types::CustomToolConfig;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{debug, info, warn};

// =============================================================================
// 配置文件常量
// =============================================================================

/// 配置目录名称
const CONFIG_DIR_NAME: &str = ".sinocode";

/// 配置文件名称
const CONFIG_FILE_NAME: &str = "config.toml";

// =============================================================================
// 环境变量名称
// =============================================================================

/// 环境变量：默认模型
const ENV_DEFAULT_MODEL: &str = "SINOCODE_MODEL";

/// 环境变量：默认提供商
const ENV_DEFAULT_PROVIDER: &str = "SINOCODE_PROVIDER";

/// 环境变量：上下文窗口大小
const ENV_CONTEXT_WINDOW: &str = "SINOCODE_CONTEXT_WINDOW";

/// 环境变量：项目根目录
const ENV_PROJECT_ROOT: &str = "SINOCODE_PROJECT_ROOT";

/// 已知的提供商 API Key 环境变量映射
const PROVIDER_ENV_KEYS: &[(&str, &str)] = &[
    ("openai", "OPENAI_API_KEY"),
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("google", "GOOGLE_API_KEY"),
    ("zhipu", "ZHIPU_API_KEY"),
    ("moonshot", "MOONSHOT_API_KEY"),
    ("qwen", "DASHSCOPE_API_KEY"),
    ("wenxin", "WENXIN_API_KEY"),
];

// =============================================================================
// 配置结构定义
// =============================================================================

/// `[api_keys]` 中一个提供商对应的凭据：**一把**（历史形态）或**按优先级排序的多把**。
///
/// # 为什么要做成 untagged 枚举
///
/// 一个提供商可以配多把 API Key（运行期由
/// [sinocode_models::MultiKeyProvider] 在 429/配额出错时无缝轮换），但落盘格式
/// 必须做到**读旧写旧**：
/// - 旧配置 `openai = "sk-..."` 原样解析成 [ApiKeyValues::Single]，不需要迁移脚本；
/// - 只有一把时仍序列化成字符串，不会因为升级就把所有人的 config.toml 改写成数组；
/// - 要配多把时写成数组 `openai = ["sk-a", "sk-b"]`，数组顺序就是优先级。
///
/// 密文仍然只集中在 `[api_keys]` 这一张表里 —— `[[general.providers]]` 条目只存
/// 环境变量名，避免「两份 key 且可能不一致」的老问题换个地方复现。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ApiKeyValues {
    /// 一把 key（历史形态，也是单 key 时的落盘形态）
    Single(String),
    /// 多把 key，顺序即优先级（第一把先被使用）
    Many(Vec<String>),
}

impl Default for ApiKeyValues {
    fn default() -> Self {
        ApiKeyValues::Many(Vec::new())
    }
}

impl ApiKeyValues {
    /// 全部非空 key（保序、去首尾空白、去重）
    pub fn keys(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let iter: Box<dyn Iterator<Item = &String>> = match self {
            ApiKeyValues::Single(s) => Box::new(std::iter::once(s)),
            ApiKeyValues::Many(v) => Box::new(v.iter()),
        };
        for raw in iter {
            let key = raw.trim();
            if key.is_empty() || out.iter().any(|k| k == key) {
                continue;
            }
            out.push(key.to_string());
        }
        out
    }

    /// 第一把非空 key —— 兼容「一个提供商一把 key」的历史读法
    pub fn first(&self) -> Option<&str> {
        match self {
            ApiKeyValues::Single(s) => {
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s.trim())
                }
            }
            ApiKeyValues::Many(v) => v.iter().map(|s| s.trim()).find(|s| !s.is_empty()),
        }
    }

    /// 由 key 列表构造落盘值：空列表 → `None`（调用方据此删除该键），
    /// 一把 → [ApiKeyValues::Single]（保持旧格式），多把 → [ApiKeyValues::Many]
    pub fn from_keys(keys: &[String]) -> Option<ApiKeyValues> {
        let cleaned = ApiKeyValues::Many(keys.to_vec()).keys();
        match cleaned.len() {
            0 => None,
            1 => Some(ApiKeyValues::Single(cleaned.into_iter().next().unwrap())),
            _ => Some(ApiKeyValues::Many(cleaned)),
        }
    }
}

/// SinoCode 全局配置
///
/// 支持从 TOML 文件加载和序列化，同时支持环境变量覆盖。
/// 配置文件查找顺序：当前目录/.sinocode/config.toml → ~/.sinocode/config.toml
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SinoCodeConfig {
    /// 通用配置
    #[serde(default)]
    pub general: GeneralConfig,

    /// 生图模型配置（`[image_model]`）
    #[serde(default)]
    pub image_model: crate::media::MediaModelConfig,

    /// 视频模型配置（`[video_model]`）
    #[serde(default)]
    pub video_model: crate::media::MediaModelConfig,

    /// API Keys（提供商名称 → 一把或多把 Key）
    #[serde(default)]
    pub api_keys: HashMap<String, ApiKeyValues>,

    /// Agent Loop 配置
    #[serde(default)]
    pub agent: AgentLoopConfig,

    /// 沙箱配置
    #[serde(default)]
    pub sandbox: SandboxConfig,

    /// 服务器配置
    #[serde(default)]
    pub server: ServerConfig,

    /// 自定义工具配置列表
    #[serde(default)]
    pub custom_tools: Vec<CustomToolConfig>,

    /// 持久记忆配置（FTS5 检索预算 / 任务完成自动沉淀）
    #[serde(default)]
    pub memory: MemoryConfig,

    /// 邮件通知配置
    ///
    /// 配置 SMTP 服务器后，任务完成/失败/错误时自动发送邮件通知。
    /// 留空或 `enabled=false` 时不发送任何邮件。
    #[serde(default)]
    pub email: crate::notify_email::EmailConfig,

    /// Ambient 后台循环默认参数（`/ambient start` 使用）
    #[serde(default)]
    pub ambient: AmbientSettings,

    /// LSP 语言服务器配置（`[lsp]`）
    ///
    /// 默认关闭；配置 `enabled = true` 与 `[[lsp.servers]]` 后，
    /// `lsp` 工具可做定义/引用/实现/悬停导航。
    #[serde(default)]
    pub lsp: sinocode_tools::lsp::LspConfig,
}

/// Ambient 后台循环的默认参数（对应 TOML 的 `[ambient]` 段）
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AmbientSettings {
    /// 单轮工具调用预算。
    ///
    /// 一轮自主推进常要连着读文件、跑命令、再验证，预算过小会把没跑完的轮次
    /// 记成超支；低于 [`crate::ambient::MIN_TOOL_CALLS_PER_CYCLE`]（500）一律按
    /// 该下限生效。
    #[serde(default = "default_ambient_tool_budget")]
    pub max_tool_calls_per_cycle: u32,
}

impl Default for AmbientSettings {
    fn default() -> Self {
        Self {
            max_tool_calls_per_cycle: default_ambient_tool_budget(),
        }
    }
}

fn default_ambient_tool_budget() -> u32 {
    crate::ambient::MIN_TOOL_CALLS_PER_CYCLE
}

/// 通用配置
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct GeneralConfig {
    /// 默认模型提供商
    #[serde(default = "default_provider")]
    pub default_provider: String,

    /// 默认模型
    #[serde(default = "default_model")]
    pub default_model: String,

    /// 上下文窗口大小（Token 数）
    #[serde(default = "default_context_window")]
    pub context_window: usize,

    /// 项目根目录（GUI 的「上次打开的项目」状态）
    ///
    /// GUI 每次切换项目都会写回全局 config.toml，因此它不代表「用户当前所在的目录」：
    /// CLI 不拿它当沙箱根（否则在任意目录执行 `sinocode` 都会被拉回上次 GUI 打开的项目）。
    /// CLI 的沙箱根只取 `--project` / `SINOCODE_PROJECT_ROOT` / 当前目录。
    #[serde(default)]
    pub project_root: Option<String>,
    /// 最近打开的项目列表（完整路径，按最近打开时间倒序）
    ///
    /// 用于「从历史项目中打开」下拉菜单。每次通过 set_config 打开项目时，
    /// 将该路径前置（去重），最多保留 20 条。
    #[serde(default)]
    pub recent_projects: Vec<String>,

    /// 所有配置的提供商
    #[serde(default)]
    pub providers: Vec<ProviderEntry>,

    /// 命名 LoRA adapter profile（A1）；由 `ProviderEntry.adapter_profile` 引用
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapter_profiles: Vec<AdapterProfile>,

    /// 命令白名单（可选），用于限制 run_command 可执行的命令
    #[serde(default)]
    pub allowed_commands: Vec<String>,

    /// UI 主题（"dark" / "light"）
    #[serde(default = "default_theme")]
    pub theme: String,

    /// UI 语言（"zh-CN" / "en"）
    #[serde(default = "default_language")]
    pub language: String,

    /// UI 自定义高亮色（#RRGGBB）；空字符串表示使用内置默认青色 #0d9488。
    #[serde(default)]
    pub accent_color: String,

    /// 模型回退链（主模型失败时按顺序尝试）
    #[serde(default)]
    pub fallback_models: Vec<String>,

    /// 简单任务模型（旧版 AI 自动选择配置，仅用于迁移到 auto_select_models）
    #[serde(default)]
    pub simple_model: String,

    /// 复杂任务模型（旧版 AI 自动选择配置，仅用于迁移到 auto_select_models）
    #[serde(default)]
    pub complex_model: String,

    /// "让AI自行选择"模式的模型顺序列表：从上到下依次尝试，前一个不行就换下一个
    #[serde(default)]
    pub auto_select_models: Vec<String>,

    /// "让AI自行选择"模式的兜底模型：列表内所有模型都不可用时使用
    #[serde(default)]
    pub auto_fallback_model: String,

    /// 思考过程折叠预览字符数（0 表示不折叠，最大 1000）
    #[serde(default = "default_reasoning_preview_len")]
    pub reasoning_preview_len: usize,

    /// 任务完成后是否自动折叠本轮执行过程（仅保留任务完成总结）。
    /// 默认 false：过程始终平铺；true：已完成轮次的中间过程合并为可展开的折叠区。
    #[serde(default = "default_collapse_completed_process")]
    pub collapse_completed_process: bool,

    // ── R-v1.0.309: 飞书双向通知 ──
    #[serde(default)]
    pub feishu_enabled: bool,
    #[serde(default)]
    pub feishu_app_id: String,
    #[serde(default)]
    pub feishu_app_secret: String,
    #[serde(default)]
    pub feishu_target_open_id: String,
    #[serde(default)]
    pub feishu_timeout_minutes: u64,

    // ── 消息渠道：钉钉 / 企业微信 / 微信 ClawBot（Webhook 机器人） ──
    #[serde(default)]
    pub dingtalk_enabled: bool,
    #[serde(default)]
    pub dingtalk_webhook: String,
    #[serde(default)]
    pub wecom_enabled: bool,
    #[serde(default)]
    pub wecom_webhook: String,
    #[serde(default)]
    pub clawbot_enabled: bool,
    #[serde(default)]
    pub clawbot_webhook: String,

    // ── 消息渠道长连接凭证（Stream / AIBot / iLink 扫码） ──
    #[serde(default)]
    pub dingtalk_client_id: String,
    #[serde(default)]
    pub dingtalk_client_secret: String,
    #[serde(default)]
    pub wecom_bot_id: String,
    #[serde(default)]
    pub wecom_bot_secret: String,
    /// 微信 ClawBot 扫码登录后的凭据（JSON，来自 wechat-ilink Credentials）。
    #[serde(default)]
    pub clawbot_credentials: String,

    // ── QQ 官方机器人（WS 网关入站 + REST 被动回复出站） ──
    #[serde(default)]
    pub qq_enabled: bool,
    #[serde(default)]
    pub qq_app_id: String,
    #[serde(default)]
    pub qq_app_secret: String,

    // ── GUI 快捷键 ──
    /// 全局快捷键自定义绑定（JSON 字符串，Record<action, chord>）；空串表示恢复默认。
    #[serde(default)]
    pub gui_hotkeys: String,
    /// 聊天发送键模式：enter = Enter 发送 / Shift+Enter 换行（默认）；ctrl_enter = Ctrl/Cmd+Enter 发送 / Enter 换行。
    #[serde(default = "default_send_enter_mode")]
    pub send_enter_mode: String,
}

/// "让AI自行选择" 模型哨兵值
///
/// 当用户在聊天框选择此值时，模型路由将根据任务复杂度自动选择模型。
pub const AUTO_MODEL_SELECT: &str = "__sinocode_auto__";

/// 持久记忆配置 `[memory]`
///
/// - `auto_capture`：任务正常完成后，把现成任务摘要（≤500 字）自动沉淀为
///   Decision 类记忆（写入 MEMORY.md + FTS 索引），不额外调用 LLM；
/// - `recall_budget_chars`：每次检索注入系统提示的记忆字符预算，按 rank
///   从高到低装填，单条超限时截断并标注「…[截断]」。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MemoryConfig {
    /// 任务完成自动沉淀开关（默认开启）
    #[serde(default = "default_memory_auto_capture")]
    pub auto_capture: bool,

    /// 记忆检索注入字符预算（默认 1500）
    #[serde(default = "default_recall_budget_chars")]
    pub recall_budget_chars: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            auto_capture: default_memory_auto_capture(),
            recall_budget_chars: default_recall_budget_chars(),
        }
    }
}

fn default_memory_auto_capture() -> bool {
    true
}

fn default_recall_budget_chars() -> usize {
    1500
}

/// 提供商配置条目
///
/// 对应 TOML 配置中的 `[[general.providers]]` 数组项。
/// 每个条目定义一个可用的模型提供商及其连接信息。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProviderEntry {
    /// 提供商名称（唯一标识，如 "openai", "anthropic"）
    pub name: String,

    /// 提供商类型（"openai", "anthropic", "ollama", "deepseek", "qwen", "zhipu", "wenxin" 等）
    pub provider_type: String,

    /// 协议声明（"openai" / "anthropic"）：该条目走哪个协议**实现**，与
    /// `provider_type` 的厂商标识解耦（§8.7 compat 配置化第一步）。
    ///
    /// - 缺省（None）：按现有 `provider_type` 映射选实现——未知类型回落
    ///   OpenAI 兼容（历史行为，完全向后兼容）。
    /// - `Some("anthropic")`：无论 `provider_type` 是什么（自定义网关名、
    ///   内建厂商名都行）都走 Anthropic 协议实现——自建 Anthropic 兼容
    ///   端点（代理/私有部署）从此**零代码**接入，此前唯一的出口是改
    ///   代码加枚举。base_url/model/keys 照常从本条目取。
    /// - `Some("openai")`：同理强制 OpenAI 协议。
    /// - 其他值：配置解析后创建时报错（拼写错误早失败，不静默回落）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,

    /// 默认模型名称
    pub model: String,

    /// 该提供商支持的可用模型列表
    ///
    /// 对于自定义 OpenAI 格式提供商，由用户在 Settings 中输入并保存。
    /// 为空时表示使用提供商类型的默认模型列表（如 OpenAI 的 GPT 系列）。
    #[serde(default)]
    pub available_models: Vec<String>,

    /// API Key 环境变量名（如 "OPENAI_API_KEY"）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,

    /// 额外的 API Key 环境变量名，按优先级排列（如 `["KEY_B", "KEY_C"]`）。
    ///
    /// 与 [ProviderEntry::api_key_env] 合起来构成这个提供商的**环境变量 key 池**：
    /// `api_key_env` 永远是第一把，本字段是追加的后续把。某一把返回 429/配额错误时，
    /// 运行期由 [sinocode_models::MultiKeyProvider] 无缝切到下一把。
    ///
    /// 明文多 key 走 `[api_keys]`（见 [ApiKeyValues::Many]），不写在这里 ——
    /// 条目里只放环境变量名，密文集中在一张表，与历史设计一致。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_key_envs: Vec<String>,

    /// 自定义 API 基础 URL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,

    /// Secret Key 环境变量名（文心一言需要，如 "WENXIN_SECRET_KEY"）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_key_env: Option<String>,

    /// 是否向该提供商发送 `stream_options: { include_usage: true }`。
    /// 国内聚合网关（SCNet/Ecloud 等）通常不识别此参数并返回误导性 400；
    /// 默认 `false`（不发送），需要精确 Token 统计时可显式开启。
    /// 当被网关拒绝时，仍会通过自动探测降级不再发送。
    #[serde(default)]
    pub send_stream_options: bool,

    /// Anthropic 缓存断点 TTL（仅 Anthropic 协议生效）。
    ///
    /// 未配置时保持 Anthropic 默认行为（ephemeral 断点 TTL = 5 分钟）；
    /// 配为 `"1h"` 时断点改用 1 小时 TTL，长会话在空闲超过 5 分钟后仍能命中
    /// 前缀缓存，避免整段前缀按写入价（1.25x 基准输入价）重建。
    /// 可选值：`"5m"`（显式保持默认）/ `"1h"`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<String>,

    /// 协议兼容性开关（§8.7 第二段：请求级 compat 覆盖）。
    ///
    /// 聚合网关对标准字段的兼容性参差——不支持的字段（如 `reasoning_effort`）
    /// 会返回误导性 400。这里按白名单逐提供商关闭：
    /// - `reasoning_effort = false`：不向该提供商发送推理强度字段
    ///   （`supports_reasoning_effort` 随之为 false，core 不再选阶梯值）；
    /// - `stream_options = true|false`：显式控制 `stream_options:{include_usage}`——
    ///   `true` 压过 host 白名单强制发送，`false` 压过 `send_stream_options`
    ///   强制不发送（探测降级仍生效，网关拒绝后不会再发）；
    /// - `cache_points = false`：Bedrock Converse 不发送显式 `cachePoint` 断点
    ///   （模型/区域不支持时用；探测降级仍生效，被拒后自动停发 6h 再重试）。
    ///
    /// 白名单外的键在构造 provider 时 `warn!`（拼错的开关名不该静默失效）。
    /// 未配置的键走各字段的既有默认。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compat: BTreeMap<String, bool>,

    /// 缓存路由键（Anthropic → `metadata.user_id`，OpenAI → `prompt_cache_key`）。
    ///
    /// 用于把同一工作区的请求路由到同一缓存区域，提升前缀缓存命中率；
    /// 未配置时不发送任何额外字段（保持各网关兼容性）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_routing_key: Option<String>,

    /// 透传到 OpenAI 兼容请求体的额外 JSON 对象（TT-003：LoRA adapter / token 捕获）。
    ///
    /// 用途示例（vLLM `--enable-lora` 场景挂载 Hugging Face harness adapter）：
    /// ```toml
    /// extra_body = { lora = "pi-adapter", return_token_ids = true, logprobs = true }
    /// ```
    /// 字段会**原样合并**到 `/chat/completions` 请求体顶层；未配置（None）时
    /// 请求体字节与旧版完全一致，不影响 prompt 前缀缓存，也不改变任何网关兼容性。
    /// 只接受 JSON object，非 object 在配置加载时忽略并 `warn!`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,

    /// 引用 `[[general.adapter_profiles]]` 里的命名 adapter profile（A1）。
    ///
    /// 相比手写 `extra_body`，profile 多带一个**版本号**：请求体片段与版本绑定在一起，
    /// 每次推理都会把 `{name}-v{version}` 记进训练轨迹的 metadata，训练侧据此区分
    /// adapter A/B。切换 profile 是整体替换 provider（见 `resolve_adapter_profiles`），
    /// 不会出现"一半请求还在旧 adapter"的中间态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_profile: Option<String>,
}

/// 命名 LoRA adapter profile（A1）。
///
/// `body` 是**原样合并**进 `/chat/completions` 请求体顶层的片段。SinoCode 不猜
/// 各家推理引擎的字段名（vLLM 认 `model`/`lora`，SGLang 认 `lora_path`，网关各不相同），
/// 由用户按自己的服务填；这里负责的是「命名 + 版本 + 记录」，不是猜协议。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct AdapterProfile {
    /// profile 名（`ProviderEntry.adapter_profile` 引用它）
    pub name: String,
    /// 版本号，从 1 开始；发布新 adapter 时递增，旧轨迹仍能对上旧版本
    #[serde(default = "default_adapter_version")]
    pub version: u32,
    /// 注入请求体的片段，必须是 JSON object
    #[serde(default)]
    pub body: serde_json::Value,
}

fn default_adapter_version() -> u32 {
    1
}

impl AdapterProfile {
    /// 写进日志与训练轨迹的标签：`{name}-v{version}`。
    pub fn tag(&self) -> String {
        format!("{}-v{}", self.name, self.version)
    }
}

impl ProviderEntry {
    /// 这个条目声明的环境变量名，按优先级排列且去重。
    ///
    /// [ProviderEntry::api_key_env] 永远排第一位 —— 它是历史唯一的那把，
    /// [ProviderEntry::api_key_envs] 是追加的后续把。同一进程里 Windows 环境变量
    /// 名大小写不敏感，故按大写形式去重，避免同一个变量被算成两把 key。
    pub fn env_var_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(name) = self
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            names.push(name.to_string());
        }
        for name in &self.api_key_envs {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if !names
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                names.push(name.to_string());
            }
        }
        names
    }
}

/// 该 provider 类型是否支持「一个提供商多把 API Key」的轮换池。
///
/// 一期只覆盖**凭据是单个字符串**的形态：OpenAI 兼容全家桶与 Anthropic。
///
/// 文心一言和 Bedrock 的凭据是 **key+secret 成对**，把同一个 secret 配给不同的 key
/// 是错的（文心还会用 key+secret 换 OAuth token，而 token 缓存一个提供商只有一个
/// 槽位），因此这两类明确不进池，仍按单 key 构造。Gemini 的 key 走 URL query，
/// 一期也未纳入。
///
/// ollama / lmstudio 是本地服务，压根没有凭据：给它们建池不但没有意义，还会让
/// 包装器按 `create_provider` 的映射重建出 `OllamaProvider`（而本函数对 ollama
/// 手工构造的是 `OpenAiProvider`），造成行为漂移。
pub fn provider_type_supports_key_pool(provider_type: &str) -> bool {
    !matches!(
        provider_type,
        "wenxin" | "bedrock" | "gemini" | "ollama" | "lmstudio"
    )
}

/// 解析出的凭据 ≥2 把时，把刚构造好的单 key provider 升级为轮换池；否则原样返回。
///
/// 为什么要公开给 GUI：GUI 的 `rebuild_router` 没有走 [create_provider_from_entry]
/// （它自己收集条目、自己建 ProviderConfig），只在一条路径上包装等于 GUI 里
/// 配的多把 key 根本不生效 —— 这类「同一份配置两条构造路径行为不同」正是
/// v1.0.442 那轮修复反复踩过的坑。
///
/// 池构造失败时退回单 key provider：「只有第一把 key 能用」远好过
/// 「这个提供商整个没了」。
pub fn with_key_pool(
    name: &str,
    provider_type: &str,
    single: Arc<dyn ModelProvider>,
    keys: &[String],
) -> Arc<dyn ModelProvider> {
    if keys.len() < 2 || !provider_type_supports_key_pool(provider_type) {
        return single;
    }
    match MultiKeyProvider::new(name, single.config().clone(), keys) {
        Ok(pooled) => {
            info!(
                "提供商 {} 启用了 {} 把 API Key 的轮换池（429/配额错误时自动切换）",
                name,
                pooled.key_count()
            );
            Arc::new(pooled)
        }
        Err(e) => {
            warn!(
                "提供商 {} 的多 API Key 轮换池构造失败（{} 把 key）: {} —— 退回只用第一把",
                name,
                keys.len(),
                e
            );
            single
        }
    }
}

fn default_send_enter_mode() -> String {
    "enter".to_string()
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            default_provider: default_provider(),
            default_model: default_model(),
            context_window: default_context_window(),
            project_root: None,
            recent_projects: Vec::new(),
            providers: Vec::new(),
            adapter_profiles: Vec::new(),
            allowed_commands: Vec::new(),
            theme: default_theme(),
            language: default_language(),
            accent_color: String::new(),
            fallback_models: Vec::new(),
            simple_model: String::new(),
            complex_model: String::new(),
            auto_select_models: Vec::new(),
            auto_fallback_model: String::new(),
            reasoning_preview_len: default_reasoning_preview_len(),
            collapse_completed_process: default_collapse_completed_process(),
            feishu_enabled: false,
            feishu_app_id: String::new(),
            feishu_app_secret: String::new(),
            feishu_target_open_id: String::new(),
            feishu_timeout_minutes: 30,
            dingtalk_enabled: false,
            dingtalk_webhook: String::new(),
            wecom_enabled: false,
            wecom_webhook: String::new(),
            clawbot_enabled: false,
            clawbot_webhook: String::new(),
            dingtalk_client_id: String::new(),
            dingtalk_client_secret: String::new(),
            wecom_bot_id: String::new(),
            wecom_bot_secret: String::new(),
            clawbot_credentials: String::new(),
            qq_enabled: false,
            qq_app_id: String::new(),
            qq_app_secret: String::new(),
            gui_hotkeys: String::new(),
            send_enter_mode: default_send_enter_mode(),
        }
    }
}

/// 沙箱配置（配置文件级别）
///
/// 仅包含用户可配置的沙箱选项，运行时沙箱配置由 sinocode-sandbox 管理。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SandboxConfig {
    /// 是否启用网络访问
    #[serde(default = "default_network_enabled")]
    pub network_enabled: bool,

    /// 是否严格模式（所有操作需显式授权）
    #[serde(default = "default_strict_mode")]
    pub strict_mode: bool,

    /// 安全判定模式（safeagents 三段式判定链）
    ///
    /// - `log_only`（默认）：只把非 Passed 的判定写进证据日志，不阻断工具调用；
    /// - `enforce`：命中阻断阈值 / 无来源 host / self-protection 时硬拒。
    ///
    /// 默认 `log_only` 是有意的：新规则先观测一段时间确认误报率，再显式切换。
    #[serde(default)]
    pub security_mode: sinocode_sandbox::security::SecurityMode,

    /// 无应答者时的审批策略
    ///
    /// - `ask`（默认）：交给应答者；没有 UI/远程应答者时按既有策略回退（兼容）；
    /// - `never`：没有应答者时**直接拒绝**（fail-closed），适合 headless/CI。
    ///
    /// 优先级：环境变量 `SINOCODE_APPROVAL_POLICY` > 本字段 > 默认 `ask`。
    #[serde(default)]
    pub approval_policy: sinocode_sandbox::ApprovalPolicy,

    /// 判定为阻断的最低严重级别（仅 `enforce` 模式生效）
    #[serde(default = "default_security_block_severity")]
    pub security_block_severity: sinocode_sandbox::security::Severity,

    /// 安全证据日志目录（缺省 `<SINOCODE_HOME>/security`）
    #[serde(default)]
    pub security_journal_dir: Option<String>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            network_enabled: default_network_enabled(),
            strict_mode: default_strict_mode(),
            security_mode: sinocode_sandbox::security::SecurityMode::LogOnly,
            approval_policy: sinocode_sandbox::ApprovalPolicy::default(),
            security_block_severity: default_security_block_severity(),
            security_journal_dir: None,
        }
    }
}

fn default_security_block_severity() -> sinocode_sandbox::security::Severity {
    sinocode_sandbox::security::Severity::High
}

/// 服务器配置
///
/// 控制 SinoCode Server 的监听地址和端口。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServerConfig {
    /// 监听地址
    #[serde(default = "default_server_host")]
    pub host: String,
    /// 监听端口
    #[serde(default = "default_server_port")]
    pub port: u16,
}

fn default_server_host() -> String {
    "127.0.0.1".to_string()
}

fn default_server_port() -> u16 {
    9876
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_server_host(),
            port: default_server_port(),
        }
    }
}

// =============================================================================
// 默认值函数
// =============================================================================

fn default_provider() -> String {
    // R2.3e: 返回空字符串而非 "custom" 占位符
    // 首次启动未配置时，ModelRouter 会检测到空字符串并返回友好的配置引导错误
    String::new()
}

fn default_model() -> String {
    // R2.3e: 同上，返回空字符串而非 "custom-model-name"
    String::new()
}

fn default_context_window() -> usize {
    200_000
}

fn default_network_enabled() -> bool {
    true
}

fn default_strict_mode() -> bool {
    false
}

fn default_theme() -> String {
    "dark".to_string()
}

fn default_language() -> String {
    "zh-CN".to_string()
}

fn default_reasoning_preview_len() -> usize {
    150
}

fn default_collapse_completed_process() -> bool {
    // v1.0.454：默认开启"折叠完成任务过程"。
    // 此前该特性默认关闭（CHANGELOG 3076），导致用户感知"任务完成后自动折叠的逻辑没了"。
    // 改为默认开启：任务完成时自动折叠本轮工具调用等执行过程，仅保留完成总结，
    // 用户可点击折叠条展开、或用快捷键 Ctrl+. 切换全部折叠/展开。设置中可随时关闭。
    true
}

// =============================================================================
// 配置文件路径
// =============================================================================

/// 获取项目级配置文件路径：当前目录/.sinocode/config.toml
fn project_config_path() -> Option<PathBuf> {
    env::current_dir()
        .ok()
        .map(|dir| dir.join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME))
}

/// 获取用户级配置文件路径：~/.sinocode/config.toml
fn user_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|dir| dir.join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME))
}

/// 检查配置文件权限是否过于开放（仅 Unix）
///
/// 如果配置文件包含 API Key 等敏感信息，权限应为 600（仅所有者可读写）。
/// 当 group 或 other 有读写权限时发出警告。
#[allow(unused_variables)]
fn check_config_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(path) {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                warn!(
                    "配置文件权限过于开放 ({:o})，建议设置为 600 以保护 API Key 等敏感信息",
                    mode & 0o777
                );
            }
        }
    }
}

/// 按优先级查找配置文件
///
/// 查找顺序：当前目录/.sinocode/config.toml → ~/.sinocode/config.toml
/// 返回第一个存在的配置文件路径，如果都不存在则返回 None。
fn find_config_file() -> Option<PathBuf> {
    if let Some(path) = project_config_path() {
        if path.exists() {
            debug!("找到项目级配置文件: {:?}", path);
            return Some(path);
        }
    }

    if let Some(path) = user_config_path() {
        if path.exists() {
            debug!("找到用户级配置文件: {:?}", path);
            return Some(path);
        }
    }

    None
}

// =============================================================================
// 配置来源诊断
// =============================================================================

/// 配置来源作用域
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigScope {
    /// 用户级 `~/.sinocode/config.toml`
    User,
    /// 项目级 `<workspace>/.sinocode/config.toml`
    Project,
}

/// 单个配置文件的来源诊断信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigSourceEntry {
    /// 文件路径
    pub path: PathBuf,
    /// 作用域
    pub scope: ConfigScope,
    /// 该文件显式设置的键路径（如 `general.default_model`、`api_keys.openai`）
    pub keys: Vec<String>,
    /// 文件存在但未生效的原因（未信任工作区 / 解析失败）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_reason: Option<String>,
}

/// 配置来源诊断报告
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigSourceReport {
    /// 按优先级从低到高排列的来源（后者覆盖前者）
    pub entries: Vec<ConfigSourceEntry>,
    /// 加载过程中的告警（未信任、未知键、解析失败）
    pub warnings: Vec<String>,
}

/// 启动时实际参与合并的配置文件集合
struct ConfigPaths {
    /// 用户级配置（存在时才参与）
    user: Option<PathBuf>,
    /// 项目级配置（存在时才参与）
    project: Option<PathBuf>,
    /// 项目级配置是否可用（工作区已信任）
    project_trusted: bool,
}

/// 解析启动时应加载的配置路径，并应用工作区信任门禁
fn config_paths_with_trust_gate() -> ConfigPaths {
    let user = user_config_path().filter(|p| p.exists());
    let project = project_config_path().filter(|p| p.exists());
    let project_trusted = project.is_some()
        && crate::workspace_trust::is_workspace_trusted(&env::current_dir().unwrap_or_default());
    ConfigPaths {
        user,
        project,
        project_trusted,
    }
}

// =============================================================================
// 配置深合并辅助函数
// =============================================================================

/// 读取并解析单个配置文件为 TOML 值
///
/// 解析失败时把原始内容备份为 `*.toml.corrupt-<ts>`，便于用户恢复。
fn read_toml_value(path: &Path) -> Result<toml::Value, ConfigError> {
    check_config_permissions(path);

    // 读字节再解码：中文 Windows 编辑器常把带中文注释的 config.toml 存成 GBK，
    // 直接 `read_to_string` 会整份失败并被 `merge_file_into` 静默跳过该来源。
    let bytes = fs::read(path).map_err(|e| ConfigError::IoError(e.to_string()))?;
    let content = sinocode_tools::decode_output(&bytes);
    toml::from_str::<toml::Value>(&content).map_err(|e| {
        let backup =
            path.with_extension(format!("toml.corrupt-{}", chrono::Utc::now().timestamp()));
        // 备份原始字节，保留用户文件的真实编码
        if let Err(backup_err) = fs::write(&backup, &bytes) {
            warn!("备份损坏的配置文件失败: {}", backup_err);
        } else {
            warn!("配置文件解析失败，已备份至: {:?}", backup);
        }
        ConfigError::ParseError(format!("{}（已备份至 {:?}）", e, backup))
    })
}

/// 深合并两个 TOML 值：表递归合并，数组与标量由 `overlay` 整体覆盖。
///
/// 数组整体覆盖而非拼接，是因为项目级配置写 `providers` / `fallback_models`
/// 时表达的是完整意图；逐项合并会让「删除某一项」无法表达。
fn deep_merge_toml(base: &mut toml::Value, overlay: &toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_table), toml::Value::Table(overlay_table)) => {
            for (key, overlay_value) in overlay_table {
                match base_table.get_mut(key) {
                    Some(base_value) => deep_merge_toml(base_value, overlay_value),
                    None => {
                        base_table.insert(key.clone(), overlay_value.clone());
                    }
                }
            }
        }
        (base_value, overlay_value) => *base_value = overlay_value.clone(),
    }
}

/// 收集 TOML 中不在配置结构 schema 内的键路径
///
/// 用 `serde_ignored` 跟踪反序列化时被忽略的字段，而不是拿默认配置的
/// TOML 序列化结果做比对——后者会漏掉所有 `skip_serializing_if` 的
/// Option 字段（如 `general.project_root`），把合法键误报为未知键。
/// 开放式映射（`api_keys`、`agent.tool_permissions` 等 HashMap）中的子键
/// 由 map 整体接收，不会误报。
fn collect_unknown_keys(value: &toml::Value) -> Vec<String> {
    // 部分配置文件只写少数字段，先与默认值合并补齐必填字段再反序列化
    let mut merged = default_config_value();
    deep_merge_toml(&mut merged, value);

    let mut unknown = Vec::new();
    let parsed: Result<SinoCodeConfig, _> = serde_ignored::deserialize(merged, |path| {
        unknown.push(path.to_string());
    });
    if parsed.is_err() {
        // 类型错误等由解析阶段告警，这里不重复制造噪音
        return Vec::new();
    }
    unknown.sort();
    unknown.dedup();
    unknown
}

/// 已移除的配置键：旧配置文件里残留时静默忽略，不当作拼写错误告警。
///
/// 迁移只改内存、不回写用户文件，因此这些键可能在磁盘上长期存在；把它们
/// 报成「未知键，请检查拼写」会误导用户（2026-12-17）。
const REMOVED_CONFIG_KEYS: &[&str] = &[
    // v1.0.666：run 级「单次推理无正文超时」由流式层超时
    // （stream_idle_timeout_secs / thinking_only_timeout_secs）与
    // max_consecutive_no_content_iterations 取代。
    "agent.no_content_timeout_secs",
];

/// 返回配置文件中未知键的告警文本（这些键会被 serde 静默忽略）
fn unknown_key_warnings(path: &Path, value: &toml::Value) -> Vec<String> {
    collect_unknown_keys(value)
        .into_iter()
        .filter(|key| !REMOVED_CONFIG_KEYS.contains(&key.as_str()))
        .map(|key| {
            format!(
                "配置文件 {:?} 含未知配置键 `{}`，已被忽略（请检查拼写）",
                path, key
            )
        })
        .collect()
}

/// 对单个配置文件发出未知键告警
fn warn_unknown_config_keys(path: &Path, value: &toml::Value) {
    for warning in unknown_key_warnings(path, value) {
        warn!("{}", warning);
    }
}

/// 收集配置文件中显式设置的键路径（展开一层，便于阅读）
fn collect_key_paths(value: &toml::Value) -> Vec<String> {
    fn walk(value: &toml::Value, prefix: &str, depth: usize, out: &mut Vec<String>) {
        let toml::Value::Table(table) = value else {
            return;
        };
        for (key, child) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if child.is_table() && depth < 1 {
                walk(child, &path, depth + 1, out);
            } else {
                out.push(path);
            }
        }
    }

    let mut out = Vec::new();
    walk(value, "", 0, &mut out);
    out.sort();
    out
}

/// 对单个配置源做历史污染清洗（`__sinocode_auto__` 标记）
///
/// 清洗发生变更时只回写受影响的 `general.providers` / `simple_model` /
/// `complex_model` 字段，避免把默认值整体物化进用户的配置文件。
fn sanitize_source_in_place(path: &Path, value: &mut toml::Value) {
    // 部分配置文件只写少数字段，先与默认值合并补齐必填字段再反序列化
    let mut parsed_value = default_config_value();
    deep_merge_toml(&mut parsed_value, value);
    let Ok(mut parsed) = parsed_value.try_into::<SinoCodeConfig>() else {
        return;
    };
    if !parsed.sanitize_auto_select_markers() {
        return;
    }

    let Some(root) = value.as_table_mut() else {
        return;
    };
    let Some(general) = root.get_mut("general").and_then(|g| g.as_table_mut()) else {
        return;
    };
    if general.contains_key("providers") {
        if let Ok(providers) = toml::Value::try_from(&parsed.general.providers) {
            general.insert("providers".to_string(), providers);
        }
    }
    for (key, new_value) in [
        ("simple_model", &parsed.general.simple_model),
        ("complex_model", &parsed.general.complex_model),
    ] {
        if general.contains_key(key) {
            general.insert(key.to_string(), toml::Value::String(new_value.clone()));
        }
    }

    match toml::to_string_pretty(value)
        .map_err(|e| ConfigError::SerializeError(e.to_string()))
        .and_then(|content| write_text_atomic(path, &content))
    {
        Ok(()) => info!(
            "配置迁移完成：已清除 {:?} 中提供商配置的 __sinocode_auto__ 内部标记",
            path
        ),
        Err(e) => warn!("配置迁移清洗后写回失败 {:?}: {}", path, e),
    }
}

/// 配置结构默认值的 TOML 表示
///
/// 深合并以它为基底：部分配置文件只写少数字段（如项目级只覆盖
/// `general.default_model`），没有基底会因缺少必填字段而反序列化失败。
fn default_config_value() -> toml::Value {
    toml::Value::try_from(SinoCodeConfig::default())
        .unwrap_or_else(|_| toml::Value::Table(Default::default()))
}

/// 读取并预处理单个配置来源（未知键告警 + 污染清洗）
fn read_config_source(path: &Path) -> Result<toml::Value, ConfigError> {
    let mut value = read_toml_value(path)?;
    warn_unknown_config_keys(path, &value);
    sanitize_source_in_place(path, &mut value);
    Ok(value)
}

/// 读取单个配置文件并深合并进 `merged`
///
/// 读取/解析失败只告警不阻断：用户级配置损坏时仍应能启动，项目级配置损坏
/// 也不应拖垮用户级配置的加载。
fn merge_file_into(merged: &mut toml::Value, path: &Path) {
    match read_config_source(path) {
        Ok(value) => {
            deep_merge_toml(merged, &value);
            debug!("已合并配置文件: {:?}", path);
        }
        Err(e) => warn!("加载配置文件失败 {:?}: {}（已跳过该来源）", path, e),
    }
}

/// 原子写入文本文件（写临时文件 + fsync + rename）
fn write_text_atomic(path: &Path, content: &str) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ConfigError::IoError(format!("创建配置目录失败: {}", e)))?;
    }

    // R4-BUG-003 修复：用 File + sync_all 替代 fs::write，确保数据落盘后再 rename。
    // 与 session_store/ 的 atomic_write 和 checkpoint.rs::atomic_write_json 保持一致。
    // 临时名带进程 id + 纳秒时间戳：固定名 `.toml.tmp` 在两个进程并发保存时共享
    // 同一临时路径，截断与写入交错可能把混合内容 rename 成正式配置（损坏）。
    let temp_path = path.with_extension(format!(
        "toml.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    {
        use std::io::Write;
        let mut file = fs::File::create(&temp_path)
            .map_err(|e| ConfigError::IoError(format!("创建临时文件失败: {}", e)))?;
        file.write_all(content.as_bytes())
            .map_err(|e| ConfigError::IoError(format!("写入临时文件失败: {}", e)))?;
        file.sync_all()
            .map_err(|e| ConfigError::IoError(format!("sync_all 失败: {}", e)))?;
    }

    fs::rename(&temp_path, path).map_err(|e| {
        let _ = fs::remove_file(&temp_path);
        ConfigError::IoError(format!("重命名配置文件失败: {}", e))
    })?;
    Ok(())
}

impl SinoCodeConfig {
    /// 查找配置文件路径（公开接口）
    ///
    /// 查找顺序：当前目录/.sinocode/config.toml → ~/.sinocode/config.toml
    pub fn find_config_file() -> Option<PathBuf> {
        find_config_file()
    }

    /// 用户级配置文件路径 `~/.sinocode/config.toml`（公开接口）
    ///
    /// v1.0.442 新增。此前只有模块内私有的 `user_config_path()`，导致
    /// CLI 无法在「按作用域保存」时告知用户实际写到哪个文件 ——
    /// 而这正是「配置改了却不生效」类问题的关键信息。
    pub fn user_config_path_pub() -> Option<PathBuf> {
        user_config_path()
    }

    /// 从文件加载配置
    ///
    /// 用户级配置作为基底，已信任的项目级配置按 TOML 键深合并覆盖，
    /// 随后应用环境变量覆盖、迁移清洗与参数校验。
    /// 没有找到任何配置文件时返回默认配置。
    pub fn load() -> Self {
        let paths = config_paths_with_trust_gate();
        if let (Some(project), false) = (paths.project.as_ref(), paths.project_trusted) {
            warn!(
                "工作区 {:?} 尚未信任，已忽略项目配置 {:?}；仅加载用户级配置。\
                 首次使用请运行 `sinocode trust` 或在交互启动确认时选择信任。",
                env::current_dir().unwrap_or_default(),
                project
            );
        }

        let mut merged = default_config_value();
        if let Some(user) = paths.user.as_deref() {
            merge_file_into(&mut merged, user);
        }
        if paths.project_trusted {
            if let Some(project) = paths.project.as_deref() {
                merge_file_into(&mut merged, project);
            }
        }
        if paths.user.is_none() && paths.project.is_none() {
            info!("未找到配置文件，使用默认配置");
        }

        Self::from_merged_value(merged)
    }

    /// 读取**单个**配置文件作为写盘基线（不合并其他作用域）
    ///
    /// 供 CLI 的 provider/config **写命令**使用：写盘基线必须只含目标作用域
    /// 自己的内容——用 [`Self::load()`] 的深合并结果做基线会把另一作用域的
    /// 明文 API Key、feishu secret 等敏感字段整体物化进目标文件（跨作用域
    /// 泄漏，可能随项目目录进 git）。文件不存在时返回默认配置。
    pub fn load_scope_file(path: &Path) -> Self {
        let mut merged = default_config_value();
        if path.exists() {
            merge_file_into(&mut merged, path);
        }
        Self::from_merged_value(merged)
    }

    /// 读取单个作用域文件的**原始** TOML 值（默认值基底 + 文件深合并），不做任何内存迁移。
    ///
    /// 供 GUI 配置「写盘基线」使用：写盘基线必须是磁盘上用户自己写下的那份内容。
    /// [`from_merged_value_inner`] 里的内存迁移（历史默认值归一、非法值修正、自动选择
    /// 模型链规范化）注释明确写着「仅本次运行内存迁移，未改写配置文件」；若写盘基线
    /// 改走 [`load_scope_file_without_env`]，这些迁移值会被整份写回固化进用户配置文件，
    /// 静默改写用户显式写下的旧默认值（`max_low_output_iterations = 64` 等）。
    pub fn scope_file_value_for_write(path: &Path) -> toml::Value {
        let mut merged = default_config_value();
        if path.exists() {
            merge_file_into(&mut merged, path);
        }
        merged
    }

    /// 读取**单个**配置文件自身（不合并其他作用域，**不应用**环境变量覆盖）
    ///
    /// 供 GUI 读取用户级配置使用：只读用户级文件自身内容，「用户级→项目级→
    /// 环境变量」的合并结果不得被当成用户自己的值。文件不存在时从
    /// `SinoCodeConfig::default()` 起步。
    /// 注意：本函数会应用内存迁移，写盘基线请用 [`Self::scope_file_value_for_write`]。
    pub fn load_scope_file_without_env(path: &Path) -> Self {
        let mut merged = default_config_value();
        if path.exists() {
            merge_file_into(&mut merged, path);
        }
        Self::from_merged_value_inner(merged, false)
    }

    /// 当前生效的配置文件列表（按优先级从低到高：用户级 → 项目级）
    ///
    /// 仅返回存在的文件；未信任工作区的项目配置不会出现在列表中。
    /// 供配置热重载确定需要监听的文件。
    pub fn config_watch_paths() -> Vec<PathBuf> {
        let paths = config_paths_with_trust_gate();
        let mut out = Vec::new();
        if let Some(user) = paths.user {
            out.push(user);
        }
        if paths.project_trusted {
            if let Some(project) = paths.project {
                out.push(project);
            }
        }
        out
    }

    /// 从给定文件列表加载并深合并配置（靠后的文件覆盖靠前的文件）
    ///
    /// 供配置热重载使用：调用方传入启动时确定的有效来源列表，避免重载时
    /// 重新解析工作区信任状态引入不一致。所有来源都读取失败时返回错误，
    /// 让调用方跳过本次重载（而不是把运行中的配置重置为默认值）。
    pub fn try_load_merged_from_paths(paths: &[PathBuf]) -> Result<Self, ConfigError> {
        let mut merged = default_config_value();
        let mut loaded_any = false;
        let mut last_error = None;

        for path in paths {
            match read_config_source(path) {
                Ok(value) => {
                    loaded_any = true;
                    deep_merge_toml(&mut merged, &value);
                    debug!("已合并配置文件: {:?}", path);
                }
                Err(e) => {
                    warn!("配置重载: 来源 {:?} 读取失败: {}", path, e);
                    last_error = Some(e);
                }
            }
        }

        match (loaded_any, last_error) {
            (false, Some(e)) if !paths.is_empty() => Err(e),
            _ => Ok(Self::from_merged_value(merged)),
        }
    }

    /// 从给定文件列表加载并深合并配置，失败时回退到默认配置
    pub fn load_merged_from_paths(paths: &[PathBuf]) -> Self {
        Self::try_load_merged_from_paths(paths).unwrap_or_else(|e| {
            warn!("配置合并加载失败: {}，使用默认配置", e);
            Self::default()
        })
    }

    /// 诊断当前生效的配置来源
    ///
    /// 返回每个配置文件的路径、作用域、显式设置的键，以及被忽略的原因
    /// （未信任工作区 / 解析失败 / 未知键）。不应用环境变量覆盖，
    /// 便于回答「这个值到底来自哪个文件」。
    pub fn source_report() -> ConfigSourceReport {
        let paths = config_paths_with_trust_gate();
        let mut report = ConfigSourceReport::default();

        if let Some(user) = paths.user.as_ref() {
            match read_toml_value(user) {
                Ok(value) => {
                    report.warnings.extend(unknown_key_warnings(user, &value));
                    report.entries.push(ConfigSourceEntry {
                        path: user.clone(),
                        scope: ConfigScope::User,
                        keys: collect_key_paths(&value),
                        ignored_reason: None,
                    });
                }
                Err(e) => report
                    .warnings
                    .push(format!("用户配置 {:?} 读取失败: {}", user, e)),
            }
        }

        if let Some(project) = paths.project.as_ref() {
            if paths.project_trusted {
                match read_toml_value(project) {
                    Ok(value) => {
                        report
                            .warnings
                            .extend(unknown_key_warnings(project, &value));
                        report.entries.push(ConfigSourceEntry {
                            path: project.clone(),
                            scope: ConfigScope::Project,
                            keys: collect_key_paths(&value),
                            ignored_reason: None,
                        });
                    }
                    Err(e) => report
                        .warnings
                        .push(format!("项目配置 {:?} 读取失败: {}", project, e)),
                }
            } else {
                report.entries.push(ConfigSourceEntry {
                    path: project.clone(),
                    scope: ConfigScope::Project,
                    keys: Vec::new(),
                    ignored_reason: Some("工作区未信任，项目配置被忽略".to_string()),
                });
            }
        }

        report
    }

    /// 应用历史配置值的兼容迁移（仅内存，不回写文件）。
    ///
    /// 与 `migrate_auto_select_models` 同口径：迁移只影响本次运行；用户下次
    /// 保存配置时自然落盘新值。`max_low_output_iterations = 64` 是 v1.0.352–
    /// v1.0.602 的默认值，若继续按显式值生效，会让 v1.0.603 起的低产出硬停
    /// 重新退化成「永不触发」（2026-12-05 21:26 会话 40 分钟零写操作实证）。
    fn apply_legacy_agent_migrations(config: &mut SinoCodeConfig) {
        // 新装/旧配置缺 permission_mode 时，早期 serde 默认曾落成空串（`String::default()`），
        // 空串既过不了 validate() 也会让 GUI 设置页四个模式全不选中。统一迁回「推荐」。
        if config.agent.permission_mode.is_empty() {
            config.agent.permission_mode = "recommended".to_string();
            warn!(
                "检测到空 permission_mode，已按默认推荐模式 recommended 生效（仅本次运行内存迁移，未改写配置文件）"
            );
        }

        if config.agent.migrate_legacy_low_output_threshold() {
            warn!(
                "检测到历史默认 max_low_output_iterations=64，已按当前默认 {} 生效\
                 （仅本次运行内存迁移，未改写配置文件）",
                config.agent.max_low_output_iterations
            );
        }

        // v1.0.666（用户规则 2026-12-17）：模型自动切换只保留"原模型无法提供
        // 服务"与"连续 64 次无正文迭代"两类原因；历史默认 8 太激进，思考型模型
        // 在正常推进时就被换掉。磁盘上的显式 8 会覆盖新默认，故做内存迁移。
        if config.agent.migrate_legacy_no_content_threshold() {
            warn!(
                "检测到历史默认 max_consecutive_no_content_iterations=8，已按当前默认 {} 生效\
                 （仅本次运行内存迁移，未改写配置文件）",
                config.agent.max_consecutive_no_content_iterations
            );
        }

        // v1.0.648：run_command 单次执行上限提升到 8 小时（28800s）。
        // 旧配置里仍是历史默认值（空闲 180s）时，若不迁移，用户升级后命令仍会在
        // 3 分钟被移交后台、卡片提前结束，与「8 小时内保持运行中」的新语义不符。
        // 只在值恰好等于旧默认值时迁移，保留用户显式改过的其它值。
        if config.agent.command_idle_timeout_secs == 180 {
            config.agent.command_idle_timeout_secs = 28_800;
            warn!(
                "检测到历史默认命令空闲超时 180s，已按 8 小时上限（28800s）生效（仅本次运行内存迁移，未改写配置文件）"
            );
        }

        // 用户规则（2026-12-17）：Agent 总超时由 8 小时提高到 48 小时。
        // 历史默认值（3600s 旧版 / 28800s v1.0.648 起）都在迁移范围内，避免
        // 磁盘上的旧默认把新默认盖回去；显式改过的其它值保持不动。
        if matches!(config.agent.agent_timeout_secs, 3_600 | 28_800) {
            config.agent.agent_timeout_secs = 172_800;
            warn!(
                "检测到历史默认 Agent 总超时（3600s / 28800s），已按 48 小时（172800s）生效（仅本次运行内存迁移，未改写配置文件）"
            );
        }
    }

    /// 合并后的统一后处理：反序列化、环境变量覆盖、api_keys 规范化、
    /// 迁移清洗与参数校验。
    fn from_merged_value(value: toml::Value) -> Self {
        Self::from_merged_value_inner(value, true)
    }

    /// `from_merged_value` 的统一后处理；`apply_env=false` 时跳过环境变量覆盖
    /// （单作用域写盘基线专用）。
    fn from_merged_value_inner(value: toml::Value, apply_env: bool) -> Self {
        let mut config: SinoCodeConfig = match value.clone().try_into() {
            Ok(config) => config,
            Err(e) => {
                warn!("配置解析失败: {}，使用默认配置（损坏文件已按来源备份）", e);
                Self::default()
            }
        };

        // 应用环境变量覆盖（仅合并读路径；单作用域写盘基线不应用，避免固化 env 值）
        if apply_env {
            config.apply_env_overrides();
        }

        // 规范化 api_keys 为小写键名
        config.api_keys = config
            .api_keys
            .drain()
            .map(|(k, v)| (k.to_lowercase(), v))
            .collect();

        // 迁移清洗兜底：各文件来源已在合并前清洗并写回，这里只处理
        // 环境变量等非文件来源注入的污染值，仅改内存不再写盘。
        if config.sanitize_auto_select_markers() {
            warn!("内存中的配置含 __sinocode_auto__ 标记，已在内存中清洗（磁盘文件未变更）");
        }

        // 旧版 simple_model/complex_model → 新版自动选择顺序链（仅内存迁移）
        if config.migrate_auto_select_models() {
            debug!("已迁移/规范化自动选择模型顺序链");
        }

        // 历史默认 max_low_output_iterations=64 → 当前默认（仅内存迁移）
        Self::apply_legacy_agent_migrations(&mut config);

        // P7.3b: 配置加载后验证关键参数范围，防止非法值（如 max_iterations=0）
        // 导致 Agent 立即退出或即时超时。验证失败时回退到默认值并记录警告。
        if let Err(e) = config.agent.validate() {
            warn!("配置验证失败: {}，将重置非法字段为默认值", e);
            // R10-DEEP-006: 字段级修复，仅重置非法字段，保留合法字段
            let defaults = crate::agent::AgentLoopConfig::default();
            if config.agent.max_iterations == 0 {
                warn!(
                    "max_iterations=0 非法，重置为默认值 {}",
                    defaults.max_iterations
                );
                config.agent.max_iterations = defaults.max_iterations;
            }
            if config.agent.inference_timeout_secs == 0 {
                warn!(
                    "inference_timeout_secs=0 非法，重置为默认值 {}",
                    defaults.inference_timeout_secs
                );
                config.agent.inference_timeout_secs = defaults.inference_timeout_secs;
            }
            if config.agent.agent_timeout_secs == 0 {
                warn!(
                    "agent_timeout_secs=0 非法，重置为默认值 {}",
                    defaults.agent_timeout_secs
                );
                config.agent.agent_timeout_secs = defaults.agent_timeout_secs;
            }
            // 重新验证，如果仍失败则整体回退
            if let Err(e2) = config.agent.validate() {
                warn!("字段级修复后仍验证失败: {}，回退到完整默认 agent 配置", e2);
                config.agent = defaults;
            }
        }

        // R17-BUG-006: 统一校验 context_window 下限，覆盖文件来源值
        // 此前仅 env override 路径有 1000 下限检查（R5-BUG-007），
        // 用户在 TOML 中写 context_window = 0 或 100 不会被发现，
        // 可能导致 TokenBudget::for_model 计算出全 0 预算触发除零 panic。
        const MIN_CONTEXT_WINDOW: usize = 1000;
        if config.general.context_window < MIN_CONTEXT_WINDOW {
            warn!(
                "context_window={} 低于最小值 {}，已重置为默认值 200000",
                config.general.context_window, MIN_CONTEXT_WINDOW
            );
            config.general.context_window = 200_000;
        }

        config
    }

    /// 从指定文件路径加载配置
    ///
    /// 该路径通常是 `--config` 显式指定的文件，不与用户级配置合并。
    pub fn load_from_file(path: &Path) -> Result<Self, ConfigError> {
        // 检查配置文件权限（仅 Unix，保护 API Key 等敏感信息）
        check_config_permissions(path);

        // 与 `read_toml_value` 同一口径：按字节读取再解码，GBK 等非 UTF-8 配置不应直接失败
        let bytes = fs::read(path).map_err(|e| ConfigError::IoError(e.to_string()))?;
        let content = sinocode_tools::decode_output(&bytes);
        if let Ok(raw) = toml::from_str::<toml::Value>(&content) {
            warn_unknown_config_keys(path, &raw);
        }
        let mut config: SinoCodeConfig = toml::from_str(&content).map_err(|e| {
            // R9-F14: 配置解析失败时备份损坏文件，便于用户恢复
            let backup =
                path.with_extension(format!("toml.corrupt-{}", chrono::Utc::now().timestamp()));
            if let Err(backup_err) = fs::write(&backup, &bytes) {
                warn!("备份损坏的配置文件失败: {}", backup_err);
            } else {
                warn!("配置文件解析失败，已备份至: {:?}", backup);
            }
            ConfigError::ParseError(format!("{}（已备份至 {:?}）", e, backup))
        })?;
        Self::apply_legacy_agent_migrations(&mut config);
        info!("成功加载配置文件: {:?}", path);
        Ok(config)
    }

    /// 保存配置到文件
    ///
    /// 如果配置目录不存在，会自动创建。
    /// 默认保存到用户级配置路径（~/.sinocode/config.toml）。
    pub fn save(&self) -> Result<(), ConfigError> {
        self.save_to_user_dir()
    }

    /// 保存配置到用户级目录
    pub fn save_to_user_dir(&self) -> Result<(), ConfigError> {
        let path = user_config_path()
            .ok_or_else(|| ConfigError::IoError("无法确定用户主目录".to_string()))?;
        self.save_to_file(&path)
    }

    /// 保存配置到项目级目录
    pub fn save_to_project_dir(&self) -> Result<(), ConfigError> {
        let path = project_config_path()
            .ok_or_else(|| ConfigError::IoError("无法确定当前工作目录".to_string()))?;
        self.save_to_file(&path)
    }

    /// 保存配置到指定文件路径
    ///
    /// 自动创建不存在的配置目录。
    ///
    /// 保存后记录缓存失效
    /// 因为配置变更会改变 system prompt 前缀，导致 provider 的 prompt cache 失效。
    pub fn save_to_file(&self, path: &Path) -> Result<(), ConfigError> {
        let content =
            toml::to_string_pretty(self).map_err(|e| ConfigError::SerializeError(e.to_string()))?;

        // 原子写入：先写入临时文件 fsync，再重命名，避免写入过程中崩溃导致配置损坏
        write_text_atomic(path, &content)?;

        info!("配置已保存到: {:?}", path);

        // 记录配置变更导致的缓存失效
        // 配置变更会改变 system prompt（如 default_model、工具列表等），
        // 使 provider 的 prompt cache 命中失效
        crate::prompt_cache::record_cache_invalidation(
            "config_save",
            &format!("配置已保存到 {:?}，system prompt 前缀可能已变更", path),
        );

        Ok(())
    }

    /// 局部更新配置（load → patch → save 模式）
    ///
    /// 避免 caller 直接修改 Config 再整体保存时 clobber 其他字段。
    /// 调用方传入一个闭包对 config 进行局部修改，然后自动保存。
    ///
    /// # 示例
    /// ```ignore
    /// config.patch_save(|c| {
    ///     c.general.default_model = "new-model".to_string();
    /// })?;
    /// ```
    pub fn patch_save<F>(&mut self, patch: F) -> Result<(), ConfigError>
    where
        F: FnOnce(&mut Self),
    {
        patch(self);
        self.save()
    }

    /// 设置默认模型并保存
    ///
    /// 使用 patch_save 避免覆盖其他字段。
    pub fn set_default_model(&mut self, model: String) -> Result<(), ConfigError> {
        self.patch_save(|c| {
            c.general.default_model = model;
        })
    }

    /// 读取「当前最新」的环境变量值（v1.0.325）。
    ///
    /// 先查进程环境（`std::env::var`，应用启动时继承）；Windows 上若未命中，
    /// 再直接查询注册表中的用户级与系统级环境变量——用户刚在系统设置里新增/修改的
    /// 环境变量默认不会注入已运行的进程（通常要重启应用），注册表兜底可让「测试连接」
    /// 与密钥解析立即读到最新值，无需重启。
    ///
    /// 安全：变量名仅允许字母/数字/下划线，杜绝命令注入。
    pub fn env_var_current(name: &str) -> Option<String> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        if let Ok(v) = std::env::var(name) {
            if !v.trim().is_empty() {
                return Some(v);
            }
        }
        Self::env_var_from_registry(name)
    }

    /// Windows 注册表环境变量兜底（用户级优先于系统级）。非 Windows 返回 None。
    ///
    /// 直接调用 advapi32 的 Unicode 版注册表 API，而不是 `reg query` 子进程：
    /// - reg.exe 管道输出按 OEM 代码页（中文系统为 GBK）编码，非 ASCII 值会乱码；
    /// - 原生 W 系列 API 返回 UTF-16，无编码问题、无黑框、无子进程启动开销。
    #[cfg(windows)]
    fn env_var_from_registry(name: &str) -> Option<String> {
        use std::os::windows::ffi::OsStrExt;

        const HKEY_CURRENT_USER: isize = 0x8000_0001;
        const HKEY_LOCAL_MACHINE: isize = 0x8000_0002;
        const KEY_READ: u32 = 0x20019;
        const REG_SZ: u32 = 1;
        const REG_EXPAND_SZ: u32 = 2;
        const ERROR_SUCCESS: i32 = 0;

        #[link(name = "advapi32")]
        extern "system" {
            fn RegOpenKeyExW(
                hkey: isize,
                lp_sub_key: *const u16,
                ul_options: u32,
                sam_desired: u32,
                phk_result: *mut isize,
            ) -> i32;
            fn RegQueryValueExW(
                hkey: isize,
                lp_value_name: *const u16,
                lp_reserved: *mut u32,
                lp_type: *mut u32,
                lp_data: *mut u8,
                lpcb_data: *mut u32,
            ) -> i32;
            fn RegCloseKey(hkey: isize) -> i32;
        }

        fn to_wide(s: &str) -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        }

        /// 查询单个注册表字符串值，返回 (类型, 去掉结尾 NUL 的值)
        fn query_value(hkey: isize, sub_key: &str, name: &str) -> Option<(u32, String)> {
            let sub = to_wide(sub_key);
            let val = to_wide(name);
            let mut handle: isize = 0;
            unsafe {
                if RegOpenKeyExW(hkey, sub.as_ptr(), 0, KEY_READ, &mut handle) != ERROR_SUCCESS {
                    return None;
                }
                let mut value_type: u32 = 0;
                let mut byte_len: u32 = 0;
                let rc = RegQueryValueExW(
                    handle,
                    val.as_ptr(),
                    std::ptr::null_mut(),
                    &mut value_type,
                    std::ptr::null_mut(),
                    &mut byte_len,
                );
                if rc != ERROR_SUCCESS || byte_len == 0 {
                    RegCloseKey(handle);
                    return None;
                }
                let mut buf = vec![0u8; byte_len as usize];
                let mut len2 = byte_len;
                let rc = RegQueryValueExW(
                    handle,
                    val.as_ptr(),
                    std::ptr::null_mut(),
                    &mut value_type,
                    buf.as_mut_ptr(),
                    &mut len2,
                );
                RegCloseKey(handle);
                if rc != ERROR_SUCCESS {
                    return None;
                }
                buf.truncate(len2 as usize);
                // 用 chunks 而非 as_chunks：这里先解析再按 value_type 过滤，读到 REG_BINARY
                // 这类奇数长度值时 as_chunks 会 panic，尾部零头照旧丢弃。
                let units: Vec<u16> = buf
                    .chunks(2)
                    .filter_map(|c| <[u8; 2]>::try_from(c).ok())
                    .map(u16::from_le_bytes)
                    .take_while(|&u| u != 0)
                    .collect();
                Some((value_type, String::from_utf16_lossy(&units)))
            }
        }

        for (hkey, sub_key) in [
            (HKEY_CURRENT_USER, "Environment"),
            (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            ),
        ] {
            let Some((value_type, raw)) = query_value(hkey, sub_key, name) else {
                continue;
            };
            let value = raw.trim();
            if value.is_empty() {
                continue;
            }
            if value_type == REG_SZ {
                return Some(value.to_string());
            }
            if value_type == REG_EXPAND_SZ {
                return Some(expand_env_placeholders(value));
            }
            // DWORD/BINARY 等非字符串类型不作为密钥使用，继续查下一根
        }
        None
    }

    #[cfg(not(windows))]
    fn env_var_from_registry(_name: &str) -> Option<String> {
        None
    }

    /// 获取指定提供商的 API Key（安全解析，取池里第一把）
    ///
    /// 优先级见 [Self::get_api_keys]。需要整个 key 池（多把 key 轮换）时用它，
    /// 只要一把的调用方保持这个签名不变。
    pub fn get_api_key(&self, provider: &str) -> Option<String> {
        self.get_api_keys(provider).into_iter().next()
    }

    /// 获取指定提供商**全部**可用的 API Key（按优先级排序）
    ///
    /// 查找优先级（#13 起，凭证文件排在最前）：
    /// 1. `<SINOCODE_HOME>/credentials.toml` 的 `[keys]` 段——独立凭证文件，
    ///    按 mtime + 长度热重读，轮换后下一次解析即生效（见
    ///    [`crate::credentials`]）
    /// 2. 提供商条目里显式声明的环境变量名（`api_key_env` 打头 + `api_key_envs` 追加）
    ///    ——v1.0.324 修复：此前该字段保存后运行时完全未被读取，导致「用环境变量
    ///    配置的提供商」重建路由器时拿不到 key。
    /// 3. 提供商类型对应的隐式环境变量（`OPENAI_API_KEY` / `{PROVIDER}_API_KEY`）
    /// 4. `.env` 分层（项目 `.env` → 用户 `.env`），变量名同 2/3；只在内存解析，
    ///    不写入进程环境
    /// 5. 配置文件 `[api_keys]` 里的明文池——历史兼容，不推荐，有泄露风险
    ///
    /// 只要有任何一把来自更高优先级来源，就只用那一路：把不同来源混在一个池里
    /// 会重现「两份 key 且可能不一致」的老问题，`upsert_provider` 也是按这个前提
    /// 在设置 env 名时清除同名的明文。
    ///
    /// 返回空 = 该提供商没配到任何可用凭据。
    pub fn get_api_keys(&self, provider: &str) -> Vec<String> {
        let provider_lower = provider.to_lowercase();
        let entry = self
            .general
            .providers
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&provider_lower));
        self.api_keys_for(provider, entry)
    }

    /// 与 [Self::get_api_keys] 同一套优先级，但环境变量名取自**给出的条目**
    ///
    /// 为什么要单独开这个口子：`create_provider_from_entry` 也会被喂一个还没落盘的
    /// 草稿条目（GUI 的「测试连接」在保存之前就构造 provider）。只按名字查表的版本
    /// 读不到草稿自己声明的 `api_key_env`，表现为「界面上明明配了密钥来源，却说未配置
    /// 密钥」——这是 v1.0.442 那轮「GUI 与 CLI 两条路径不一致」修复的同类问题。
    ///
    /// 条目还没登记时，隐式环境变量与明文仍按 `provider` 名字查，与历史行为一致。
    pub fn api_keys_for(&self, provider: &str, entry: Option<&ProviderEntry>) -> Vec<String> {
        let provider_lower = provider.to_lowercase();

        // 0. 独立凭证文件（最高优先级；文件被改写后按 mtime 热重读）
        let credential_keys = crate::credentials::keys_for(&provider_lower);
        if !credential_keys.is_empty() {
            debug!(
                "从凭证文件为 {} 取到 {} 把 API Key",
                provider,
                credential_keys.len()
            );
            return credential_keys;
        }

        // 1. 条目里显式声明的环境变量名
        //    v1.0.325：env_var_current 含注册表兜底，刚 setx 的变量无需重启即可读到
        if let Some(entry) = entry {
            let keys: Vec<String> = entry
                .env_var_names()
                .iter()
                .filter_map(|env_name| Self::env_var_current(env_name))
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty())
                .collect();
            if !keys.is_empty() {
                debug!(
                    "从配置的环境变量为 {} 取到 {} 把 API Key",
                    provider,
                    keys.len()
                );
                return keys;
            }
        }

        // 2. 从环境变量查找（优先，最安全）
        for (name, env_key) in PROVIDER_ENV_KEYS {
            if *name == provider_lower {
                if let Some(key) = Self::env_var_current(env_key) {
                    debug!("从环境变量 {} 获取 {} 的 API Key", env_key, provider);
                    return vec![key];
                }
            }
        }

        // 尝试通用环境变量格式：{PROVIDER}_API_KEY（全大写，符合环境变量约定）
        let env_key = format!("{}_API_KEY", provider_lower.to_uppercase());
        if let Some(key) = Self::env_var_current(&env_key) {
            debug!("从环境变量 {} 获取 {} 的 API Key", env_key, provider);
            return vec![key];
        }

        // 3. `.env` 分层（项目 .env → 用户 .env）：变量名与上面两条同口径
        let mut dotenv_names: Vec<String> =
            entry.map(|entry| entry.env_var_names()).unwrap_or_default();
        if let Some((_, env_key)) = PROVIDER_ENV_KEYS
            .iter()
            .find(|(name, _)| *name == provider_lower)
        {
            dotenv_names.push((*env_key).to_string());
        }
        dotenv_names.push(format!("{}_API_KEY", provider_lower.to_uppercase()));
        for name in dotenv_names {
            if let Some(key) = crate::credentials::dotenv_value(&name) {
                debug!("从 .env 的 {} 获取 {} 的 API Key", name, provider);
                return vec![key];
            }
        }

        // 4. 从配置文件查找（历史兼容，不推荐）——仅为启动时打 debug，避免每启动刷屏
        let keys = self.plaintext_api_keys(provider);
        if !keys.is_empty() {
            debug!(
                "从配置文件获取 {} 的 {} 把 API Key（建议迁移到 credentials.toml 或环境变量，更安全）",
                provider,
                keys.len()
            );
        }
        keys
    }

    /// 读 `[api_keys]` 里这个提供商的明文 key 池（先查小写键，再查原始大小写）
    ///
    /// v1.0.375 起键名统一小写，但历史数据可能仍是原始大小写，两种都试。
    pub fn plaintext_api_keys(&self, provider: &str) -> Vec<String> {
        let slot = self
            .api_keys
            .get(&provider.to_lowercase())
            .or_else(|| self.api_keys.get(provider));
        slot.map(|v| v.keys()).unwrap_or_default()
    }

    /// 应用环境变量覆盖
    ///
    /// 环境变量优先级高于配置文件，用于 CI/CD 等场景。
    ///
    /// M14 加固：pub 暴露给 ConfigWatcher，确保热重载时也能应用 env 覆盖，
    /// 避免 reload 后 default_provider/default_model/project_root 等字段
    /// 被文件值回退覆盖（丢失 env 覆盖语义）。
    pub fn apply_env_overrides(&mut self) {
        if let Ok(val) = env::var(ENV_DEFAULT_PROVIDER) {
            debug!(
                "环境变量覆盖默认提供商: {} → {}",
                self.general.default_provider, val
            );
            self.general.default_provider = val;
        }

        if let Ok(val) = env::var(ENV_DEFAULT_MODEL) {
            debug!(
                "环境变量覆盖默认模型: {} → {}",
                self.general.default_model, val
            );
            self.general.default_model = val;
        }

        if let Ok(val) = env::var(ENV_CONTEXT_WINDOW) {
            if let Ok(window) = val.parse::<usize>() {
                // R5-BUG-007 修复：context_window 必须有合理下限。
                // 0 或过小值会导致 TokenBudget::for_model 计算出全 0 预算，
                // 后续 token 计数 / 百分比计算可能触发除零 panic 或不可预期行为。
                // 1000 是任何现代 LLM 的最小有效窗口（连 GPT-3.5 都有 4K）。
                if window >= 1000 {
                    debug!(
                        "环境变量覆盖上下文窗口: {} → {}",
                        self.general.context_window, window
                    );
                    self.general.context_window = window;
                } else {
                    warn!(
                        "环境变量 {}={} 过小（最低 1000），已忽略",
                        ENV_CONTEXT_WINDOW, window
                    );
                }
            }
        }

        if let Ok(val) = env::var(ENV_PROJECT_ROOT) {
            debug!("环境变量覆盖项目根目录: {:?}", val);
            self.general.project_root = Some(val);
        }
    }

    /// 旧配置迁移：把 simple_model / complex_model 转成新的顺序模型列表
    ///
    /// 旧版「让AI自行选择」只有简单/复杂两个模型，新版是任意长度的顺序链。
    /// 仅当 `auto_select_models` 为空时迁移，避免覆盖用户已配置的列表；
    /// 同时清洗列表与兜底模型中的空值和 `__sinocode_auto__` 哨兵。
    /// 返回 `true` 表示配置在内存中发生了变更。
    pub fn migrate_auto_select_models(&mut self) -> bool {
        let mut changed = false;

        let mut cleaned: Vec<String> = Vec::new();
        for model in self.general.auto_select_models.iter().map(|m| m.trim()) {
            if model.is_empty() || model == AUTO_MODEL_SELECT {
                continue;
            }
            if cleaned.iter().any(|m| m == model) {
                continue;
            }
            cleaned.push(model.to_string());
        }
        if cleaned != self.general.auto_select_models {
            self.general.auto_select_models = cleaned;
            changed = true;
        }

        if self.general.auto_select_models.is_empty() {
            let mut migrated: Vec<String> = Vec::new();
            for legacy in [&self.general.simple_model, &self.general.complex_model] {
                let model = legacy.trim();
                if model.is_empty() || model == AUTO_MODEL_SELECT {
                    continue;
                }
                if migrated.iter().any(|m| m == model) {
                    continue;
                }
                migrated.push(model.to_string());
            }
            if !migrated.is_empty() {
                info!(
                    "旧版简单/复杂任务模型已迁移为自动选择顺序链: {}",
                    migrated.join(", ")
                );
                self.general.auto_select_models = migrated;
                changed = true;
            }
        }

        let fallback = self.general.auto_fallback_model.trim().to_string();
        let fallback = if fallback == AUTO_MODEL_SELECT {
            String::new()
        } else {
            fallback
        };
        if fallback != self.general.auto_fallback_model {
            self.general.auto_fallback_model = fallback;
            changed = true;
        }

        changed
    }

    /// 清洗历史版本可能污染的 `__sinocode_auto__` 内部路由标记
    ///
    /// 该标记是"让AI自行选择"的哨兵值，绝不是真实模型名。历史版本在保存
    /// `default_model` 时会把该标记同步写入默认提供商的 `model` 字段，
    /// 甚至混入 `available_models`，导致模型被当成真实模型显示或传给 API。
    ///
    /// 本方法对污染数据做一次性修复：
    /// 1. 过滤每个提供商 `available_models` 中的内部标记与空值；
    /// 2. `model` 若为内部标记或空值，回退到该提供商第一个可用模型；
    /// 3. 默认提供商的 `model` 仍为空时，回退到用户配置的 simple/complex 模型；
    /// 4. 清空 `simple_model` / `complex_model` 中的内部标记。
    ///
    /// 注意：不会删除 `available_models` 中「同时是其他提供商默认模型」的条目。
    /// 同名模型跨提供商共享是合法配置（模型下拉框按提供商分组区分），
    /// 删除它等于吞掉用户显式添加的模型。
    ///
    /// 返回 `true` 表示发生了清洗（调用方可选择写回磁盘彻底修复）。
    pub fn sanitize_auto_select_markers(&mut self) -> bool {
        let default_provider_name = self.general.default_provider.clone();
        let mut migrated = false;

        for entry in &mut self.general.providers {
            // 1. 过滤 available_models 中的内部标记与空值
            let filtered: Vec<String> = entry
                .available_models
                .iter()
                .filter(|m| m.as_str() != AUTO_MODEL_SELECT && !m.is_empty())
                .cloned()
                .collect();
            if filtered.len() != entry.available_models.len() {
                entry.available_models = filtered;
                migrated = true;
            }
            // 1b. 清掉「同一目录里同时有 `本提供商/模型` 与 `模型`」的重复登记。
            // 带前缀那条会被整串认领成模型真名发 API（404），下一轮归一又变回
            // 裸名，制造「模型已切换」假象。仅当裸名也在目录里时才删，避免误伤
            // 0.5折 的 `magpie/dots3/...` 这类前缀即模型身份的合法值。
            //
            // 这里**不置 `migrated`**：去重只影响路由判断，不改变用户意图。若置位，
            // `sanitize_source_in_place` 会用 `toml::to_string_pretty` 把整份
            // config.toml 重写一遍（字段重排、注释丢失），而这是加载期副作用，
            // 用户并未做任何修改。真正需要落盘时（设置页 `upsert_provider`、
            // 显式 save）自会持久化清洗结果；`from_merged_value` 也会再跑一次
            // 本方法，内存中的目录同样干净。
            let deduped = crate::provider_config::sanitize_available_models(
                &entry.name,
                &entry.available_models,
            );
            if deduped != entry.available_models {
                entry.available_models = deduped;
            }

            // 2. model 字段不能是内部标记；为空时回退到第一个可用模型
            if entry.model == AUTO_MODEL_SELECT || entry.model.is_empty() {
                let fallback = entry.available_models.first().cloned().unwrap_or_default();
                if fallback != entry.model {
                    entry.model = fallback;
                    migrated = true;
                }
            }
        }

        // 3. 默认提供商的 model 若仍为空（被污染且无可用模型列表），
        //    回退到用户配置的简单/复杂任务模型（simple_model 通常是日常模型）。
        if let Some(entry) = self
            .general
            .providers
            .iter_mut()
            .find(|p| p.name == default_provider_name)
        {
            if entry.model.is_empty() {
                if !self.general.simple_model.is_empty()
                    && self.general.simple_model != AUTO_MODEL_SELECT
                {
                    entry.model = self.general.simple_model.clone();
                } else if !self.general.complex_model.is_empty()
                    && self.general.complex_model != AUTO_MODEL_SELECT
                {
                    entry.model = self.general.complex_model.clone();
                }
                migrated = true;
            }

            // 3b. 若默认提供商的模型列表为空（历史版本把模型误存为 __sinocode_auto__ 且
            //     available_models 被清空），把回退后的 model 写入 available_models，
            //     否则聊天框下拉列表与路由会看不到任何模型，用户会误以为修复无效。
            if entry.available_models.is_empty() && !entry.model.is_empty() {
                entry.available_models = vec![entry.model.clone()];
                migrated = true;
            }
        }

        // 4. simple_model / complex_model 不能是内部标记
        if self.general.simple_model == AUTO_MODEL_SELECT {
            self.general.simple_model.clear();
            migrated = true;
        }
        if self.general.complex_model == AUTO_MODEL_SELECT {
            self.general.complex_model.clear();
            migrated = true;
        }

        migrated
    }

    /// 初始化默认配置文件
    ///
    /// 在用户主目录创建 .sinocode/config.toml，包含默认配置和中文注释说明。
    pub fn init() -> Result<PathBuf, ConfigError> {
        let path = user_config_path()
            .ok_or_else(|| ConfigError::IoError("无法确定用户主目录".to_string()))?;

        if path.exists() {
            return Err(ConfigError::IoError(format!(
                "配置文件已存在: {:?}，如需重置请先删除",
                path
            )));
        }

        // 带中文注释的配置模板
        let template = r#"# SinoCode 配置文件
# 文档: https://github.com/sinocode-community/sinocode/blob/main/docs/config.md

[general]
# 默认模型（用户自定义模型名，如 cm-code-latest、deepseek-v4-flash 等）
default_model = "custom-model-name"
# 默认提供商
default_provider = "custom"
# 上下文窗口大小（Token 数）
context_window = 200000

# 「让AI自行选择」模式：聊天框选择该模式后，按此顺序从上到下尝试模型，
# 前一个不可用或请求失败时自动换下一个
# auto_select_models = ["deepseek-v4-flash", "claude-sonnet-4-20250514"]
# 兜底模型：以上模型全部不可用时使用
# auto_fallback_model = "deepseek-v4-pro"

# 模型提供商配置（可配置多个）
[[general.providers]]
# 提供商名称（自定义）
name = "custom"
# 提供商类型: openai | anthropic | deepseek | qwen | zhipu | wenxin | ollama | custom
provider_type = "openai"
# API 基础 URL（可选，留空使用默认）
# base_url = "https://api.openai.com/v1"
# 默认模型
model = "custom-model-name"
# API Key 环境变量名（推荐使用环境变量而非明文存储）
api_key_env = "OPENAI_API_KEY"
# 追加的 API Key 环境变量名（可多把，顺序 = 优先级；第一把永远是上面的 api_key_env）
# 某一把返回 429/配额耗尽时自动切到下一把，全部来回两轮都失败才降级到其它提供商
# api_key_envs = ["OPENAI_API_KEY_B", "OPENAI_API_KEY_C"]

# [[general.providers]]
# name = "anthropic"
# provider_type = "anthropic"
# model = "claude-sonnet-4-20250514"
# api_key_env = "ANTHROPIC_API_KEY"

# 协议声明（api）：自定义厂商接 Anthropic/OpenAI 兼容端点，零代码。
# api 缺省时按 provider_type 的内建映射选实现；显式声明后 provider_type
# 只作厂商标识（展示/记录），协议实现以 api 为准。合法值 "openai"/"anthropic"，
# 其他值在创建提供商时报错（拼错早失败，不静默回落）。
# [[general.providers]]
# name = "my-gateway"
# provider_type = "my-vendor"      # 自定义厂商标识（仅展示用）
# api = "anthropic"                # 走 Anthropic 协议实现（自建兼容端点）
# model = "claude-proxy-1"
# base_url = "https://gw.internal/anthropic"
# api_key_env = "MY_GATEWAY_KEY"
# 协议兼容性开关（白名单键，未知键告警忽略）：
# [general.providers.compat]
# reasoning_effort = false         # 网关不认 reasoning_effort 字段时关闭
# stream_options = true            # 显式控制 stream_options:{include_usage}
# cache_points = false             # Bedrock 模型不支持 cachePoint 时关闭提示缓存断点

# [[general.providers]]
# name = "deepseek"
# provider_type = "deepseek"
# model = "deepseek-v4-flash"
# api_key_env = "DEEPSEEK_API_KEY"
# base_url = "https://api.deepseek.com/v1"

# [[general.providers]]
# name = "qwen"
# provider_type = "qwen"
# model = "qwen-max"
# api_key_env = "DASHSCOPE_API_KEY"

# [[general.providers]]
# name = "zhipu"
# provider_type = "zhipu"
# model = "glm-4"
# api_key_env = "ZHIPU_API_KEY"

# [[general.providers]]
# name = "ollama"
# provider_type = "ollama"
# model = "codellama"
# base_url = "http://localhost:11434/v1"

[agent]
# 最大迭代次数（工具调用循环）
max_iterations = 200
# 推理超时时间（秒）
inference_timeout_secs = 120
# Agent 运行总超时（秒，默认 172800=48 小时，包裹整个 agent.run()）
agent_timeout_secs = 172800
# 上下文压缩阈值（Token 数，超过此值触发压缩）
# v1.0.282：150000 → 100000，更早压缩以降低长会话单次推理成本并提升模型聚焦
compaction_threshold = 100000
# 计划模式（true: 先规划再执行，false: 直接执行）
plan_mode = false
# 权限模式：strict(严格) / recommended(推荐) / relaxed(宽松) / full(全权)
permission_mode = "recommended"
# 自动审批低风险工具
auto_approve_low_risk = true
# 流式推理 idle 超时（秒，两个 chunk 之间最大间隔，0=禁用）
# 从 180 秒降低：先降到 30 秒，实测对强模型长考仍偏短易误触发，
# 现定为 60 秒，在"快速检测连接问题"与"容忍 LLM 长考"间取得平衡
stream_idle_timeout_secs = 60
# 模型连续仅输出思考/工具调用的最大时间（秒，0=禁用，上限 600）
# 默认 600：大规模代码审查的单轮长推理可能持续数分钟
thinking_only_timeout_secs = 600
# 跨迭代"无正文且无有效工具产出"的全程墙钟超时（秒，0=禁用）。
# 正文输出、工具成功执行、后台任务进度都会刷新基准；长编译/打包等正常工具
# 推进不会触发切换。仅保留对模型卡死/无法连接的兜底。
no_content_wall_clock_timeout_secs = 300
# 命令空闲超时（秒，合法区间 60..=28800）：仅当连续 N 秒无任何输出且进程仍存活，
# run_command 才判定"卡死/静默"并自动转入后台执行（不硬杀）。默认 28800（8 小时）。
command_idle_timeout_secs = 28800
# Windows 默认命令体系：git_bash（默认，POSIX 语法）/ powershell（PowerShell 7 优先）
default_shell = "git_bash"

[sandbox]
# 是否启用网络访问
network_enabled = true
# 是否严格模式（所有操作需显式授权）
strict_mode = false

[server]
# 监听地址
host = "127.0.0.1"
# 监听端口
port = 9876

[api_keys]
# API Key 配置（优先使用环境变量，更安全）
# 推荐方式: 设置环境变量 OPENAI_API_KEY、ANTHROPIC_API_KEY 等
# 更安全的文件方式: 写入独立凭证文件 ~/.sinocode/credentials.toml（POSIX 600），
#   它的优先级最高（高于环境变量），`sinocode config set api_keys.<provider>` 会写到这里
# 备用方式: 在下方直接填写（不推荐，有泄露风险；已废弃，读取时会提示迁移）
# openai = "sk-..."
# anthropic = "sk-ant-..."
# deepseek = "sk-..."
#
# 同一个提供商可以配多把 Key（数组顺序 = 使用优先级）：
# 平时只用第一把，它返回 429/配额耗尽时自动无缝切到下一把，
# 全部 key 来回两轮都失败才降级到其它提供商。
# openai = ["sk-第一把", "sk-第二把"]
"#;

        // 确保目录存在
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ConfigError::IoError(format!("创建配置目录失败: {}", e)))?;
        }

        fs::write(&path, template)
            .map_err(|e| ConfigError::IoError(format!("写入配置文件失败: {}", e)))?;

        info!("配置文件已创建: {:?}", path);
        Ok(path)
    }

    /// 创建模型路由器（CLI/Server/GUI 共用）
    ///
    /// 从配置的 providers 列表或 CLI 参数创建所有可用的 provider，
    /// 注册到 ModelRouter 中，支持同时注册多个 provider。
    pub fn create_router(&self, model_override: &str, oss: bool) -> Result<ModelRouter, String> {
        let mut router = ModelRouter::new();

        // 如果配置了 providers 列表，优先使用配置中的提供商
        if !self.general.providers.is_empty() {
            for entry in &self.general.providers {
                match create_provider_from_entry(self, entry) {
                    Ok(provider) => {
                        // 根据协议选择路由配置：显式声明 api 走 anthropic 的条目
                        // 与内建 anthropic 同一套路由参数（§8.7 快速路径同步）
                        let is_anthropic = entry.api.as_deref() == Some("anthropic")
                            || (entry.api.is_none() && entry.provider_type == "anthropic");
                        let route_config = if is_anthropic {
                            Some(RouterConfig::anthropic())
                        } else {
                            None
                        };
                        router.add_provider(&entry.name, provider, route_config);
                        info!(
                            "已注册提供商: {} (类型: {}, 模型: {})",
                            entry.name, entry.provider_type, entry.model
                        );
                    }
                    Err(e) => {
                        warn!("注册提供商 {} 失败: {}，跳过", entry.name, e);
                    }
                }
            }
        }

        // 如果没有配置 providers 列表或列表为空，根据参数创建默认提供商
        if router.provider_count() == 0 {
            let provider_name = if oss {
                "ollama".to_string()
            } else {
                match model_override {
                    m if m.starts_with("claude") || m.starts_with("anthropic") => {
                        "anthropic".to_string()
                    }
                    m if m.starts_with("deepseek") => "deepseek".to_string(),
                    m if m.starts_with("qwen") => "qwen".to_string(),
                    m if m.starts_with("glm") => "zhipu".to_string(),
                    _ => self.general.default_provider.clone(),
                }
            };

            let provider: Arc<dyn ModelProvider> = match provider_name.to_lowercase().as_str() {
                "anthropic" => {
                    let api_key = self.get_api_key("anthropic")
                        .ok_or_else(|| "Anthropic API Key 未配置。请设置 ANTHROPIC_API_KEY 环境变量或在配置文件中添加。".to_string())?;
                    let mut provider_config = ProviderConfig::anthropic(&api_key);
                    provider_config.default_model = model_override.to_string();
                    Arc::new(
                        AnthropicProvider::new(provider_config)
                            .map_err(|e| format!("创建 Anthropic 提供商失败: {}", e))?,
                    )
                }
                "deepseek" => {
                    let api_key = self.get_api_key("deepseek")
                        .ok_or_else(|| "DeepSeek API Key 未配置。请设置 DEEPSEEK_API_KEY 环境变量或在配置文件中添加。".to_string())?;
                    let mut provider_config = ProviderConfig::deepseek(&api_key);
                    provider_config.default_model = model_override.to_string();
                    Arc::new(
                        DeepSeekProvider::new(provider_config)
                            .map_err(|e| format!("创建 DeepSeek 提供商失败: {}", e))?,
                    )
                }
                "qwen" => {
                    let api_key = self.get_api_key("qwen")
                        .ok_or_else(|| "通义千问 API Key 未配置。请设置 DASHSCOPE_API_KEY 环境变量或在配置文件中添加。".to_string())?;
                    let mut provider_config = ProviderConfig::qwen(&api_key);
                    provider_config.default_model = model_override.to_string();
                    Arc::new(
                        QwenProvider::new(provider_config)
                            .map_err(|e| format!("创建通义千问提供商失败: {}", e))?,
                    )
                }
                "zhipu" => {
                    let api_key = self.get_api_key("zhipu").ok_or_else(|| {
                        "智谱 API Key 未配置。请设置 ZHIPU_API_KEY 环境变量或在配置文件中添加。"
                            .to_string()
                    })?;
                    let mut provider_config = ProviderConfig::zhipu(&api_key);
                    provider_config.default_model = model_override.to_string();
                    Arc::new(
                        ZhipuProvider::new(provider_config)
                            .map_err(|e| format!("创建智谱提供商失败: {}", e))?,
                    )
                }
                "wenxin" => {
                    let api_key = self.get_api_key("wenxin")
                        .ok_or_else(|| "文心 API Key 未配置。请设置 WENXIN_API_KEY 环境变量或在配置文件中添加。".to_string())?;
                    let secret_key = std::env::var("WENXIN_SECRET_KEY")
                        .ok()
                        .or_else(|| {
                            self.api_keys
                                .get("wenxin_secret")
                                .and_then(|values| values.first())
                                .map(|key| key.to_string())
                        })
                        .ok_or_else(|| {
                            "文心 Secret Key 未配置。请设置 WENXIN_SECRET_KEY 环境变量。"
                                .to_string()
                        })?;
                    let mut provider_config = ProviderConfig::wenxin(&api_key, &secret_key);
                    provider_config.default_model = model_override.to_string();
                    Arc::new(
                        WenxinProvider::new(provider_config)
                            .map_err(|e| format!("创建文心提供商失败: {}", e))?,
                    )
                }
                "ollama" => {
                    let provider_config = ProviderConfig::ollama(model_override);
                    Arc::new(
                        OpenAiProvider::new(provider_config)
                            .map_err(|e| format!("创建 Ollama 提供商失败: {}", e))?,
                    )
                }
                _ => {
                    // 默认使用 OpenAI 兼容接口
                    let api_key = self
                        .get_api_key(&provider_name)
                        .or_else(|| self.get_api_key("openai"))
                        .ok_or_else(|| {
                            "API Key 未配置。请设置 OPENAI_API_KEY 环境变量或在配置文件中添加。"
                                .to_string()
                        })?;
                    let mut provider_config = ProviderConfig::openai(&api_key);
                    provider_config.default_model = model_override.to_string();
                    Arc::new(
                        OpenAiProvider::new(provider_config)
                            .map_err(|e| format!("创建 OpenAI 提供商失败: {}", e))?,
                    )
                }
            };

            let route_config = match provider_name.as_str() {
                "anthropic" => Some(RouterConfig::anthropic()),
                _ => None,
            };
            router.add_provider(&provider_name, provider, route_config);
        }

        // 设置默认提供商。
        // BUG 修复：上方 add_provider 会把第一个注册的 provider 设为默认，
        // 使 is_none() 恒为 false，配置中的 default_provider 被静默忽略
        // （症状：配置默认「聚合nvidar按次」，实际却路由到列表首个 AGNES）。
        // 现改为：配置的默认提供商已注册时，无条件以其为准。
        // 两个分支体相同，合并条件以过 clippy::if_same_then_else：
        // 配置的默认提供商已注册，或路由器尚无默认提供商时，都以配置为准。
        if router
            .get_provider(&self.general.default_provider)
            .is_some()
            || router.default_provider_name().is_none()
        {
            router.set_default_provider(&self.general.default_provider);
        }

        // R11-DEEP-002: 修复 GeneralConfig.fallback_models 未透传到 RouterConfig。
        // 原实现 ModelRouter::new() 使用 RouterConfig::default()（fallback_models 为空），
        // 用户在 settings.toml [general] 下配置 fallback_models 会被静默忽略，
        // 主模型失败后不会触发回退。router.rs 内置的 route_with_fallback 逻辑
        // 因配置未透传而永远不触发。现显式调用 set_fallback_models 注入配置。
        if !self.general.fallback_models.is_empty() {
            router.set_fallback_models(self.general.fallback_models.clone());
            info!(
                "已配置模型回退链（{} 个）: {}",
                self.general.fallback_models.len(),
                self.general.fallback_models.join(", ")
            );
        }

        // 「让AI自行选择」顺序链：CLI/Server/GUI 共用同一份配置
        {
            let mut route_config = router.router_config().clone();
            route_config.auto_select_models = self.general.auto_select_models.clone();
            route_config.auto_fallback_model = self.general.auto_fallback_model.clone();
            router.set_router_config(route_config);
        }

        Ok(router)
    }
}

/// 把用户配置层的缓存选项注入 [`ProviderConfig`]
///
/// 承载字段是 `ProviderConfig.extra`（该字段本就用于"自定义参数"，此前未被
/// 任何 provider 消费）：
/// - `cache_ttl` → Anthropic 缓存断点 TTL（`"5m"` / `"1h"`）
/// - `cache_routing_key` → Anthropic `metadata.user_id`
/// - `prompt_cache_key` → OpenAI `prompt_cache_key`（仅 openai 类型注入）
///
/// 路由键按 provider 类型分流：`prompt_cache_key` 只有 OpenAI 官方 API 支持，
/// 其它 OpenAI 兼容网关（DeepSeek / Qwen / Ollama 等）收到未知字段可能直接
/// 400，因此只对 `provider_type == "openai"` 注入。
///
/// 未配置的项不写入 `extra`，provider 侧因而保持原有行为。
fn provider_config_with_cache(
    mut provider_config: ProviderConfig,
    entry: &ProviderEntry,
    profiles: &[AdapterProfile],
) -> ProviderConfig {
    if let Some(ref ttl) = entry.cache_ttl {
        let ttl = ttl.trim();
        if !ttl.is_empty() {
            provider_config
                .extra
                .insert("cache_ttl".to_string(), ttl.to_string());
        }
    }
    if let Some(ref key) = entry.cache_routing_key {
        let key = key.trim();
        if !key.is_empty() {
            match entry.provider_type.as_str() {
                "anthropic" => {
                    provider_config
                        .extra
                        .insert("cache_routing_key".to_string(), key.to_string());
                }
                "openai" => {
                    provider_config
                        .extra
                        .insert("prompt_cache_key".to_string(), key.to_string());
                }
                _ => {}
            }
        }
    }
    // TT-003: 透传额外请求体（LoRA adapter / token 捕获参数）。以紧凑 JSON
    // 字符串存入 extra，由 provider 层在构造请求体时合并；非 object 值忽略。
    if let Some(ref body) = entry.extra_body {
        if body.is_object() {
            if let Ok(json) = serde_json::to_string(body) {
                provider_config
                    .extra
                    .insert("extra_body_json".to_string(), json);
            }
        } else {
            warn!(
                "提供商 {} 的 extra_body 不是 JSON object，已忽略",
                entry.name
            );
        }
    }
    apply_adapter_profile(&mut provider_config, entry, profiles);
    apply_compat_switches(provider_config, entry)
}

/// A1：把命名 adapter profile 展开成请求体片段 + 版本标签。
///
/// 合并优先级：**profile 打底，手写 `extra_body` 覆盖**。手写值是用户对该端点
/// 的显式覆盖（比如临时改 `lora` 名做 A/B），不能被 profile 悄悄顶掉。
/// 版本标签 `{name}-v{version}` 写进 `extra.adapter_tag`，由 provider 的
/// `adapter_tag()` 透出，最终落进训练轨迹 metadata——训练侧靠它区分 adapter A/B。
fn apply_adapter_profile(
    provider_config: &mut ProviderConfig,
    entry: &ProviderEntry,
    profiles: &[AdapterProfile],
) {
    let Some(name) = entry
        .adapter_profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };

    let Some(profile) = profiles.iter().find(|p| p.name == name) else {
        warn!(
            "提供商 {} 引用的 adapter profile '{}' 不存在，已忽略（可用 profile: {}）",
            entry.name,
            name,
            if profiles.is_empty() {
                "（未配置）".to_string()
            } else {
                profiles
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        return;
    };

    if !profile.body.is_object() {
        warn!(
            "adapter profile '{}' 的 body 不是 JSON object，已忽略",
            profile.name
        );
        return;
    }

    let mut merged = profile.body.clone();
    if let Some(existing) = provider_config
        .extra
        .get("extra_body_json")
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
    {
        if let (Some(target), Some(source)) = (merged.as_object_mut(), existing.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    if let Ok(json) = serde_json::to_string(&merged) {
        provider_config
            .extra
            .insert("extra_body_json".to_string(), json);
    }
    provider_config
        .extra
        .insert("adapter_tag".to_string(), profile.tag());
}

/// 把 `ProviderEntry.compat` 的白名单开关映射进 `ProviderConfig.extra`，
/// 供协议层消费（§8.7 第二段）。白名单外的键 `warn!`——拼错的开关名
/// 不该静默失效，也不该为它中断启动。
fn apply_compat_switches(
    mut provider_config: ProviderConfig,
    entry: &ProviderEntry,
) -> ProviderConfig {
    for (key, on) in &entry.compat {
        match key.as_str() {
            "reasoning_effort" => {
                if !*on {
                    provider_config
                        .extra
                        .insert("compat_reasoning_effort".to_string(), "off".to_string());
                } else {
                    // 显式 true 清掉可能残留的 off（同键幂等）
                    provider_config.extra.remove("compat_reasoning_effort");
                }
            }
            "stream_options" => {
                provider_config.extra.insert(
                    "compat_stream_options".to_string(),
                    if *on { "on" } else { "off" }.to_string(),
                );
            }
            "cache_points" => {
                if !*on {
                    provider_config
                        .extra
                        .insert("compat_cache_points".to_string(), "off".to_string());
                } else {
                    // 显式 true 清掉可能残留的 off（同键幂等）
                    provider_config.extra.remove("compat_cache_points");
                }
            }
            other => {
                warn!(
                    "提供商 {} 的 compat 开关 '{}' 不在白名单（reasoning_effort / stream_options / cache_points），已忽略",
                    entry.name, other
                );
            }
        }
    }
    provider_config
}

/// 根据 ProviderEntry 创建 ModelProvider
///
/// v1.0.442：公开化，供 CLI 的 `sinocode provider test` 复用。
///
/// 此前只有 `create_router` 内部调用，CLI 想对单个 provider 做连通性测试
/// 就得自己重新实现一遍 key 解析与 provider 构造 —— 那必然与 GUI 的行为漂移
/// （典型症状：GUI 能用、CLI 说没配密钥）。
pub fn create_provider_from_entry(
    config: &SinoCodeConfig,
    entry: &ProviderEntry,
) -> Result<Arc<dyn ModelProvider>, String> {
    // A1：命名 adapter profile（版本与请求体片段绑定）。整份配置在构造期一次性
    // 解析成不可变快照，切换 profile 只能重建 provider——不存在"一半旧一半新"的
    // 中间态，这是本轮要求的原子性落实点。
    let profiles: &[AdapterProfile] = config.general.adapter_profiles.as_slice();
    // v1.0.557：存量坏数据自愈——entry.model 可能被历史版本写成「provider/
    // 限定值再包一层本提供商前缀」（实测 magpie 存过 magpie/magpie/auto/hy4free，
    // 目录真名 auto/hy4free）。is_model_available 的「default_model 恒可用」
    // 条款会让坏值自我认领、原样发 API。所有下游赋值点都读 entry.model，
    // 在入口归一一次即可全链路治愈。剥穿仍不在目录则原样保留（旧语义）。
    let mut healed_entry: ProviderEntry;
    let entry = {
        let healed = crate::provider_config::normalize_entry_model(
            &entry.name,
            &entry.model,
            &entry.available_models,
        );
        if healed == entry.model {
            entry
        } else {
            tracing::warn!(
                "提供商 {} 的默认模型 '{}' 带冗余提供商前缀，已归一为 '{}'",
                entry.name,
                entry.model,
                healed
            );
            healed_entry = entry.clone();
            healed_entry.model = healed;
            &healed_entry
        }
    };

    // 凭据解析：一次拿到整个 key 池，而不是只取第一把。
    //
    // v1.0.325：原先这里用 `std::env::var`，而下面 get_api_key 内部用的是
    // `env_var_current`（带 Windows 注册表兜底）。两处不一致的后果是：
    // 用户在 Windows 上刚 `setx OPENAI_API_KEY sk-xxx`，新开的终端能读到，
    // 但**当前已运行的进程**读不到 → provider 建不起来或用空 key 发请求。
    // 现在整个解析只走 get_api_keys 一条路，两处不可能再漂移。
    let keys = config.api_keys_for(&entry.name, Some(entry));

    // 获取 Secret Key（文心一言需要）
    let secret_key = entry
        .secret_key_env
        .as_ref()
        .and_then(|env_var| std::env::var(env_var).ok())
        .or_else(|| {
            config
                .api_keys
                .get(&format!("{}_secret", entry.name))
                .and_then(|values| values.first())
                .map(|key| key.to_string())
        });

    // 协议声明快速路径（§8.7 compat 配置化）：`api = "openai"|"anthropic"`
    // 显式指定协议实现时跳过下面的厂商 match——厂商标识（provider_type）
    // 从此只用于展示与默认映射，自建兼容端点零代码接入。拼写错误在这里
    // 早失败，不静默回落。
    if let Some(api) = entry.api.as_deref().map(str::trim) {
        let key = keys.first().cloned().unwrap_or_default();
        let mut provider_config = match api {
            "openai" => provider_config_with_cache(ProviderConfig::openai(&key), entry, profiles),
            "anthropic" => {
                provider_config_with_cache(ProviderConfig::anthropic(&key), entry, profiles)
            }
            other => {
                return Err(format!(
                    "提供商 {} 的 api 声明 '{}' 无法识别（只支持 \"openai\" / \"anthropic\"）",
                    entry.name, other
                ));
            }
        };
        provider_config.available_models = entry.available_models.clone();
        provider_config.default_model = entry.model.clone();
        if let Some(ref base_url) = entry.base_url {
            provider_config.base_url = base_url.clone();
        }
        provider_config.send_stream_options = entry.send_stream_options;
        let provider = match api {
            "anthropic" => Arc::new(
                AnthropicProvider::new(provider_config)
                    .map_err(|e| format!("创建提供商 {} 失败: {}", entry.name, e))?,
            ) as Arc<dyn ModelProvider>,
            _ => Arc::new(
                OpenAiProvider::new(provider_config)
                    .map_err(|e| format!("创建提供商 {} 失败: {}", entry.name, e))?,
            ) as Arc<dyn ModelProvider>,
        };
        return wrap_key_pool(provider, keys, entry);
    }

    let provider: Arc<dyn ModelProvider> = match entry.provider_type.as_str() {
        "openai" => {
            let key = keys
                .first()
                .cloned()
                .ok_or_else(|| format!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::openai(&key), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            provider_config.send_stream_options = entry.send_stream_options;
            Arc::new(
                OpenAiProvider::new(provider_config)
                    .map_err(|e| format!("创建 OpenAI 提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        // custom_anthropic：GUI「自定义 Anthropic 兼容」入口保存的类型，
        // 与内置 anthropic 同走原生 Messages 协议（base_url 指向自建端点）。
        "anthropic" | "custom_anthropic" => {
            let key = keys
                .first()
                .cloned()
                .ok_or_else(|| format!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::anthropic(&key), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                AnthropicProvider::new(provider_config)
                    .map_err(|e| format!("创建 Anthropic 提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "deepseek" => {
            let key = keys
                .first()
                .cloned()
                .ok_or_else(|| format!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::deepseek(&key), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                DeepSeekProvider::new(provider_config)
                    .map_err(|e| format!("创建 DeepSeek 提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "qwen" => {
            let key = keys
                .first()
                .cloned()
                .ok_or_else(|| format!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::qwen(&key), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                QwenProvider::new(provider_config)
                    .map_err(|e| format!("创建通义千问提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "zhipu" => {
            let key = keys
                .first()
                .cloned()
                .ok_or_else(|| format!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::zhipu(&key), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                ZhipuProvider::new(provider_config)
                    .map_err(|e| format!("创建智谱提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "wenxin" => {
            let key = keys
                .first()
                .cloned()
                .ok_or_else(|| format!("提供商 {} 的 API Key 未配置", entry.name))?;
            let sk =
                secret_key.ok_or_else(|| format!("提供商 {} 的 Secret Key 未配置", entry.name))?;
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::wenxin(&key, &sk), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            Arc::new(
                WenxinProvider::new(provider_config)
                    .map_err(|e| format!("创建文心提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "ollama" => {
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::ollama(&entry.model), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                OpenAiProvider::new(provider_config)
                    .map_err(|e| format!("创建 Ollama 提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "lmstudio" => {
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::lmstudio(&entry.model), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                OpenAiProvider::new(provider_config)
                    .map_err(|e| format!("创建 LM Studio 提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        "mistral" | "together" | "fireworks" | "cohere" | "moonshot" | "minimax" | "baichuan"
        | "stepfun" | "vllm" => {
            // 新增提供商：使用对应构造函数 + OpenAI 兼容接口
            let key = keys.first().cloned().unwrap_or_default();
            // 内层 match 的所有分支已被外层 match 的 or 模式覆盖，
            // 但仍返回错误以防未来新增 provider_type 时遗漏同步内层 match
            let mut provider_config = match entry.provider_type.as_str() {
                "mistral" => {
                    provider_config_with_cache(ProviderConfig::mistral(&key), entry, profiles)
                }
                "together" => {
                    provider_config_with_cache(ProviderConfig::together(&key), entry, profiles)
                }
                "fireworks" => {
                    provider_config_with_cache(ProviderConfig::fireworks(&key), entry, profiles)
                }
                "cohere" => {
                    provider_config_with_cache(ProviderConfig::cohere(&key), entry, profiles)
                }
                "moonshot" => {
                    provider_config_with_cache(ProviderConfig::moonshot(&key), entry, profiles)
                }
                "minimax" => {
                    provider_config_with_cache(ProviderConfig::minimax(&key), entry, profiles)
                }
                "baichuan" => {
                    provider_config_with_cache(ProviderConfig::baichuan(&key), entry, profiles)
                }
                "stepfun" => {
                    provider_config_with_cache(ProviderConfig::stepfun(&key), entry, profiles)
                }
                "vllm" => {
                    provider_config_with_cache(ProviderConfig::vllm(&entry.model), entry, profiles)
                }
                other => {
                    return Err(format!(
                        "提供商 {} 的 provider_type '{}' 在内层 match 未匹配（外层 match 与内层不同步，请报告此 bug）",
                        entry.name, other
                    ));
                }
            };
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(
                OpenAiProvider::new(provider_config)
                    .map_err(|e| format!("创建提供商 {} 失败: {}", entry.name, e))?,
            )
        }
        _ => {
            // 其他类型默认使用 OpenAI 兼容接口
            let key = keys.first().cloned().unwrap_or_default();
            let mut provider_config =
                provider_config_with_cache(ProviderConfig::openai(&key), entry, profiles);
            provider_config.available_models = entry.available_models.clone();
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            provider_config.send_stream_options = entry.send_stream_options;
            Arc::new(
                OpenAiProvider::new(provider_config)
                    .map_err(|e| format!("创建提供商 {} 失败: {}", entry.name, e))?,
            )
        }
    };

    // 多把 key → 包一层轮换池（判定与构造都在 with_key_pool 里，GUI 的
    // rebuild_router 走同一个函数，两条构造路径不会漂移）。
    Ok(with_key_pool(
        &entry.name,
        &entry.provider_type,
        provider,
        &keys,
    ))
}

/// [`create_provider_from_entry`] 的 key 池包装收口：协议快速路径与厂商
/// match 路径共用同一段（判定与构造都在 `with_key_pool` 里）。
fn wrap_key_pool(
    provider: Arc<dyn ModelProvider>,
    keys: Vec<String>,
    entry: &ProviderEntry,
) -> Result<Arc<dyn ModelProvider>, String> {
    Ok(with_key_pool(
        &entry.name,
        &entry.provider_type,
        provider,
        &keys,
    ))
}

// =============================================================================
// 输出风格
// =============================================================================

/// 输出风格
///
/// 控制 Agent 输出的风格和详细程度。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputStyle {
    /// 默认风格
    #[default]
    Default,
    /// 详细解释风格
    Explanatory,
    /// 教学风格
    Learning,
    /// 自定义风格
    Custom {
        /// 自定义指令
        instructions: String,
    },
}

impl std::fmt::Display for OutputStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutputStyle::Default => write!(f, "默认"),
            OutputStyle::Explanatory => write!(f, "解释性"),
            OutputStyle::Learning => write!(f, "学习"),
            OutputStyle::Custom { instructions } => write!(f, "自定义({})", instructions),
        }
    }
}

impl OutputStyle {
    /// 获取输出风格对应的提示词指令
    pub fn to_instruction(&self) -> &'static str {
        match self {
            OutputStyle::Default => "",
            OutputStyle::Explanatory => {
                "\n\n详细解释每一步推理：为什么选这种方法、有哪些替代方案、如何权衡。"
            }
            OutputStyle::Learning => {
                "\n\n以教学方式回答：解释概念、指出常见陷阱、给出最佳实践，帮助用户理解原理。"
            }
            OutputStyle::Custom { .. } => "",
        }
    }

    /// 获取自定义指令（仅 Custom 类型有值）
    pub fn custom_instructions(&self) -> Option<&str> {
        match self {
            OutputStyle::Custom { instructions } => Some(instructions),
            _ => None,
        }
    }
}

// =============================================================================
// 错误类型
// =============================================================================

/// 配置管理错误
#[derive(Debug)]
pub enum ConfigError {
    /// IO 错误（文件读写、目录创建等）
    IoError(String),

    /// 配置文件解析错误
    ParseError(String),

    /// 配置序列化错误
    SerializeError(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::IoError(msg) => write!(f, "配置 IO 错误: {}", msg),
            ConfigError::ParseError(msg) => write!(f, "配置解析错误: {}", msg),
            ConfigError::SerializeError(msg) => write!(f, "配置序列化错误: {}", msg),
        }
    }
}

impl std::error::Error for ConfigError {}

/// 展开注册表 REG_EXPAND_SZ 值中的 `%VAR%` 占位符（如 `%USERPROFILE%\keys`）。
/// 找不到的变量保留原样；非占位符字符串原样返回。
#[cfg(windows)]
fn expand_env_placeholders(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel) = input[i + 1..].find('%') {
                let name = &input[i + 1..i + 1 + rel];
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    if let Ok(val) = std::env::var(name) {
                        out.push_str(&val);
                        i += 1 + rel + 1;
                        continue;
                    }
                }
            }
        }
        // 按字符边界追加（环境变量路径一般为 ASCII，用 chars 保证 UTF-8 安全）
        let ch = input[i..].chars().next().unwrap_or('%');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试默认配置值
    #[test]
    fn test_default_config() {
        let config = SinoCodeConfig::default();

        assert_eq!(config.general.default_provider, "");
        assert_eq!(config.general.default_model, "");
        assert_eq!(config.general.context_window, 200_000);
        assert!(config.general.project_root.is_none());
        assert!(config.api_keys.is_empty());
        assert!(config.sandbox.network_enabled);
        assert!(!config.sandbox.strict_mode);
    }

    /// 测试 Agent Loop 默认配置
    #[test]
    fn test_agent_default_config() {
        let config = SinoCodeConfig::default();

        assert_eq!(config.agent.max_iterations, 200);
        assert_eq!(config.agent.inference_timeout_secs, 120);
        assert_eq!(config.agent.agent_timeout_secs, 172_800);
        assert_eq!(config.agent.command_idle_timeout_secs, 28_800);
        assert_eq!(config.agent.compaction_threshold, 100_000);
        assert!(config.agent.auto_approve_low_risk);
        assert!(!config.agent.plan_mode);
        assert_eq!(config.agent.default_shell, "git_bash");
        // 新安装默认权限模式必须是「推荐」
        assert_eq!(config.agent.permission_mode, "recommended");
        // 卡死黑洞墙钟默认 600s（10 分钟），低于总超时 172800s 且 0/上限校验合法
        assert_eq!(config.agent.no_content_wall_clock_timeout_secs, 600);
        assert!(config.agent.validate().is_ok());
        let mut cfg = config.agent;
        cfg.no_content_wall_clock_timeout_secs = 0; // 禁用合法
        assert!(cfg.validate().is_ok());
        cfg.no_content_wall_clock_timeout_secs = 3601; // 超上限非法
        assert!(cfg.validate().is_err());
    }

    /// 历史默认命令空闲超时（180s）迁到 8h；历史默认 Agent 总超时
    /// （3600s / 28800s）迁到 48h；其它显式值保持不动。
    #[test]
    fn test_legacy_console_timeout_migration() {
        let mut config = SinoCodeConfig::default();
        config.agent.command_idle_timeout_secs = 180;
        config.agent.agent_timeout_secs = 3_600;
        SinoCodeConfig::apply_legacy_agent_migrations(&mut config);
        assert_eq!(config.agent.command_idle_timeout_secs, 28_800);
        assert_eq!(config.agent.agent_timeout_secs, 172_800);

        // v1.0.648 起的旧默认 28800s 同样迁移到 48h
        let mut prev = SinoCodeConfig::default();
        prev.agent.agent_timeout_secs = 28_800;
        SinoCodeConfig::apply_legacy_agent_migrations(&mut prev);
        assert_eq!(prev.agent.agent_timeout_secs, 172_800);

        let mut custom = SinoCodeConfig::default();
        custom.agent.command_idle_timeout_secs = 240;
        custom.agent.agent_timeout_secs = 7_200;
        SinoCodeConfig::apply_legacy_agent_migrations(&mut custom);
        assert_eq!(custom.agent.command_idle_timeout_secs, 240);
        assert_eq!(custom.agent.agent_timeout_secs, 7_200);
    }

    /// 测试配置序列化和反序列化
    #[test]
    fn test_serialize_deserialize() {
        let mut config = SinoCodeConfig::default();
        config.general.default_provider = "anthropic".to_string();
        config.general.default_model = "claude-4-sonnet".to_string();
        config.api_keys.insert(
            "openai".to_string(),
            ApiKeyValues::Single("sk-test-key".to_string()),
        );
        config.agent.max_iterations = 200;
        config.sandbox.strict_mode = true;

        // 序列化为 TOML
        let toml_str = toml::to_string_pretty(&config).unwrap();

        // 反序列化
        let deserialized: SinoCodeConfig = toml::from_str(&toml_str).unwrap();

        assert_eq!(deserialized.general.default_provider, "anthropic");
        assert_eq!(deserialized.general.default_model, "claude-4-sonnet");
        assert_eq!(
            deserialized.api_keys.get("openai").unwrap().first(),
            Some("sk-test-key")
        );
        assert_eq!(deserialized.agent.max_iterations, 200);
        assert!(deserialized.sandbox.strict_mode);
    }

    /// 测试配置文件保存和加载
    #[test]
    fn test_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME);

        let mut config = SinoCodeConfig::default();
        config.general.default_provider = "deepseek".to_string();
        config.general.default_model = "deepseek-v4-flash".to_string();
        config.api_keys.insert(
            "deepseek".to_string(),
            ApiKeyValues::Single("sk-ds-test".to_string()),
        );

        // 保存
        config.save_to_file(&config_path).unwrap();
        assert!(config_path.exists());

        // 加载
        let loaded = SinoCodeConfig::load_from_file(&config_path).unwrap();
        assert_eq!(loaded.general.default_provider, "deepseek");
        assert_eq!(loaded.general.default_model, "deepseek-v4-flash");
        assert_eq!(
            loaded.api_keys.get("deepseek").unwrap().first(),
            Some("sk-ds-test")
        );
    }

    /// v1.0.631：历史默认值 64 在加载时迁移到当前默认 16（仅内存）。
    ///
    /// 2026-12-05 21:26 会话以显式 64 运行，60 轮只读空转都没到硬停；
    /// serde 默认 16 对显式旧值不生效，必须在加载层迁移。
    #[test]
    fn test_legacy_low_output_threshold_migrates_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[agent]\nmax_low_output_iterations = 64\n").unwrap();

        let config = SinoCodeConfig::load_scope_file(&path);
        assert_eq!(
            config.agent.max_low_output_iterations,
            AgentLoopConfig::default().max_low_output_iterations
        );

        // 完整落盘 → 严格解析路径也走同一迁移
        let mut config = SinoCodeConfig::default();
        config.agent.max_low_output_iterations = 64;
        config.save_to_file(&path).unwrap();
        let loaded = SinoCodeConfig::load_from_file(&path).unwrap();
        assert_eq!(loaded.agent.max_low_output_iterations, 16);
    }

    /// 用户规则（2026-12-17）：历史默认 `max_consecutive_no_content_iterations = 8`
    /// 在加载时迁移到 64（仅内存）——8 会把仍在正常推进的思考型模型过早换掉。
    #[test]
    fn test_legacy_no_content_threshold_migrates_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[agent]\nmax_consecutive_no_content_iterations = 8\n",
        )
        .unwrap();

        let config = SinoCodeConfig::load_scope_file(&path);
        assert_eq!(config.agent.max_consecutive_no_content_iterations, 64);

        // 完整落盘 → 严格解析路径也走同一迁移
        let mut config = SinoCodeConfig::default();
        config.agent.max_consecutive_no_content_iterations = 8;
        config.save_to_file(&path).unwrap();
        let loaded = SinoCodeConfig::load_from_file(&path).unwrap();
        assert_eq!(loaded.agent.max_consecutive_no_content_iterations, 64);

        // 用户显式改过的其它值不得被迁移误改
        std::fs::write(
            &path,
            "[agent]\nmax_consecutive_no_content_iterations = 20\n",
        )
        .unwrap();
        let custom = SinoCodeConfig::load_scope_file(&path);
        assert_eq!(custom.agent.max_consecutive_no_content_iterations, 20);
    }

    /// 历史默认命令超时（180s / 3600s）在配置加载路径上也要迁移到 8h
    #[test]
    fn test_legacy_console_timeouts_migrate_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[agent]
command_idle_timeout_secs = 180
agent_timeout_secs = 3600
",
        )
        .unwrap();

        let config = SinoCodeConfig::load_scope_file(&path);
        assert_eq!(config.agent.command_idle_timeout_secs, 28_800);
        assert_eq!(config.agent.agent_timeout_secs, 172_800);

        // 用户显式改过的其它值不得被迁移误改
        std::fs::write(
            &path,
            "[agent]
command_idle_timeout_secs = 240
agent_timeout_secs = 7200
",
        )
        .unwrap();
        let custom = SinoCodeConfig::load_scope_file(&path);
        assert_eq!(custom.agent.command_idle_timeout_secs, 240);
        assert_eq!(custom.agent.agent_timeout_secs, 7_200);
    }

    /// 用户显式选择的非历史默认值（32/8 等）必须保留，不能被迁移误改。
    #[test]
    fn test_deliberate_low_output_threshold_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[agent]\nmax_low_output_iterations = 32\n").unwrap();

        let config = SinoCodeConfig::load_scope_file(&path);
        assert_eq!(config.agent.max_low_output_iterations, 32);
    }

    /// 测试配置目录自动创建
    #[test]
    fn test_auto_create_dir() {
        let dir = tempfile::tempdir().unwrap();
        // 嵌套不存在的目录
        let config_path = dir.path().join("a").join("b").join("config.toml");

        let config = SinoCodeConfig::default();
        config.save_to_file(&config_path).unwrap();
        assert!(config_path.exists());
    }

    /// 测试从不存在的文件加载
    #[test]
    fn test_load_nonexistent_file() {
        let result = SinoCodeConfig::load_from_file(Path::new("/nonexistent/config.toml"));
        assert!(result.is_err());
    }

    /// 测试从无效 TOML 加载
    #[test]
    fn test_load_invalid_toml() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, "invalid [[[[ toml").unwrap();

        let result = SinoCodeConfig::load_from_file(&config_path);
        assert!(result.is_err());
    }

    /// 测试 API Key 获取 - 从配置文件
    #[test]
    fn test_get_api_key_from_config() {
        let mut config = SinoCodeConfig::default();
        config.api_keys.insert(
            "openai".to_string(),
            ApiKeyValues::Single("sk-from-config".to_string()),
        );

        // 清除环境变量，确保从配置文件获取
        env::remove_var("OPENAI_API_KEY");

        let key = config.get_api_key("openai");
        assert_eq!(key, Some("sk-from-config".to_string()));
    }

    /// 测试 API Key 获取 - 大小写不敏感
    #[test]
    fn test_get_api_key_case_insensitive() {
        let mut config = SinoCodeConfig::default();
        config.api_keys.insert(
            "OpenAI".to_string(),
            ApiKeyValues::Single("sk-test".to_string()),
        );

        env::remove_var("OPENAI_API_KEY");

        // 手动插入大写 key 时，get_api_key 使用 to_lowercase 查找，
        // 但 HashMap key 仍是 "OpenAI"，所以小写查找不匹配。
        // 通过 load() 加载的配置会自动规范化为小写。
        let key = config.get_api_key("openai");
        assert_eq!(key, None);

        // 使用小写 key
        config.api_keys.insert(
            "openai".to_string(),
            ApiKeyValues::Single("sk-test-lower".to_string()),
        );
        let key = config.get_api_key("OpenAI");
        assert_eq!(key, Some("sk-test-lower".to_string()));
    }

    /// 测试 API Key 获取 - 空字符串视为未设置
    #[test]
    fn test_get_api_key_empty_string() {
        let mut config = SinoCodeConfig::default();
        config
            .api_keys
            .insert("openai".to_string(), ApiKeyValues::Single("".to_string()));

        env::remove_var("OPENAI_API_KEY");

        let key = config.get_api_key("openai");
        assert_eq!(key, None);
    }

    /// 测试 API Key 获取 - 未配置时返回 None
    #[test]
    fn test_get_api_key_not_found() {
        let config = SinoCodeConfig::default();

        // 清除可能存在的环境变量
        env::remove_var("OPENAI_API_KEY");

        let key = config.get_api_key("openai");
        assert_eq!(key, None);
    }

    /// v1.0.324：ProviderEntry.api_key_env 指定的自定义环境变量必须被 get_api_key 读取
    /// （真实事故：env 方式保存的提供商运行时重建路由器拿不到 key，测试连接同样失败）
    #[test]
    fn test_get_api_key_from_provider_entry_custom_env() {
        let mut config = SinoCodeConfig::default();
        config.general.providers.push(ProviderEntry {
            name: "ECloud".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "cm-code-latest".to_string(),
            available_models: vec!["cm-code-latest".to_string()],
            api_key_env: Some("SINOCODE_TEST_CUSTOM_KEY_324".to_string()),
            api_key_envs: Vec::new(),
            base_url: Some("https://example.invalid/v1".to_string()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });
        // 无明文 key
        env::remove_var("SINOCODE_TEST_CUSTOM_KEY_324");
        assert_eq!(config.get_api_key("ECloud"), None);

        // 配置环境变量后即可读取（大小写不敏感匹配提供商名）
        env::set_var("SINOCODE_TEST_CUSTOM_KEY_324", "sk-from-custom-env");
        assert_eq!(
            config.get_api_key("ecloud"),
            Some("sk-from-custom-env".to_string())
        );
        env::remove_var("SINOCODE_TEST_CUSTOM_KEY_324");
    }

    /// v1.0.325：env_var_current 的变量名校验必须拒绝非法名（防命令/键注入），
    /// 进程环境命中时直接返回最新值。
    #[test]
    fn test_env_var_current_validation_and_read() {
        assert_eq!(SinoCodeConfig::env_var_current(""), None);
        assert_eq!(SinoCodeConfig::env_var_current("BAD-NAME"), None);
        assert_eq!(SinoCodeConfig::env_var_current("a.b"), None);
        assert_eq!(
            SinoCodeConfig::env_var_current("SINOCODE_TEST_325; rm -rf /"),
            None
        );

        env::set_var("SINOCODE_TEST_ENV_325", "sk-live-value");
        assert_eq!(
            SinoCodeConfig::env_var_current("SINOCODE_TEST_ENV_325"),
            Some("sk-live-value".to_string())
        );
        env::remove_var("SINOCODE_TEST_ENV_325");
        // 未配置的变量返回 None（注册表中通常也不存在）
        assert_eq!(
            SinoCodeConfig::env_var_current("SINOCODE_DEFINITELY_MISSING_325"),
            None
        );
    }
    /// 多把 key 的落盘格式：字符串与数组都要能读，单把仍写回字符串
    ///
    /// 「读旧写旧」是这条链路的兼容性前提 —— 升级不该把别人手写的 config.toml
    /// 整片改写成数组，也不该因为别人配了数组就读不出来。
    #[test]
    fn test_api_keys_toml_accepts_string_and_array() {
        let toml_str = r#"
[api_keys]
singleprov = "sk-only"
poolprov = ["sk-first", "sk-second", "sk-first"]
"#;
        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();

        assert_eq!(
            config.get_api_keys("singleprov"),
            vec!["sk-only".to_string()],
            "历史单 key 字符串格式必须照常读出来"
        );
        assert_eq!(
            config.get_api_keys("poolprov"),
            vec!["sk-first".to_string(), "sk-second".to_string()],
            "数组顺序即优先级，且重复的 key 不该占一个轮换位"
        );

        let written = toml::to_string_pretty(&config).unwrap();
        assert!(
            written.contains(r#"singleprov = "sk-only""#),
            "一把 key 必须仍写成字符串，实有: {}",
            written
        );
        assert!(
            !written.contains(r#"["sk-only"]"#),
            "单 key 被改写成数组会让旧版本二进制读不了配置"
        );
    }

    /// 环境变量池优先：只要 env 路有命中，就不把明文混进同一个池
    #[test]
    fn test_api_keys_env_pool_wins_over_plaintext() {
        let mut config = SinoCodeConfig::default();
        config.general.providers.push(ProviderEntry {
            name: "poolenv".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "m".to_string(),
            available_models: vec!["m".to_string()],
            api_key_env: Some("SINOCODE_TEST_POOL_ENV_A".to_string()),
            api_key_envs: vec!["SINOCODE_TEST_POOL_ENV_B".to_string()],
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });
        config.api_keys.insert(
            "poolenv".to_string(),
            ApiKeyValues::Single("sk-plaintext".to_string()),
        );

        env::set_var("SINOCODE_TEST_POOL_ENV_A", "sk-from-a");
        env::set_var("SINOCODE_TEST_POOL_ENV_B", "sk-from-b");
        assert_eq!(
            config.get_api_keys("poolenv"),
            vec!["sk-from-a".to_string(), "sk-from-b".to_string()],
            "api_key_env 打头、api_key_envs 追加，且不与明文混池"
        );

        // 只有一把 env 有值时，仍然只用 env —— 另一把空变量不该把明文拽进来
        env::remove_var("SINOCODE_TEST_POOL_ENV_B");
        assert_eq!(
            config.get_api_keys("poolenv"),
            vec!["sk-from-a".to_string()]
        );

        // env 全部缺失才退回明文
        env::remove_var("SINOCODE_TEST_POOL_ENV_A");
        assert_eq!(
            config.get_api_keys("poolenv"),
            vec!["sk-plaintext".to_string()]
        );
    }

    /// ≥2 把凭据时 create_provider_from_entry 必须装配成轮换池
    ///
    /// 用 `retry_on_rate_limit` 作为观察点：池内成员一律关掉它（429 立刻上抛、
    /// 换下一把 key），单把 key 的普通 provider 保持默认的「同 key 退避重试」。
    /// 这个开关正是「无缝切换」的前提，所以它同时也是行为断言。
    #[test]
    fn test_create_provider_from_entry_pools_multiple_keys() {
        let mut config = SinoCodeConfig::default();
        env::remove_var("POOLPROV_API_KEY");

        let single = ProviderEntry {
            name: "poolprov".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "gpt-test".to_string(),
            available_models: vec!["gpt-test".to_string()],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: Some("https://api.example.com/v1".to_string()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        };

        config.api_keys.insert(
            "poolprov".to_string(),
            ApiKeyValues::Single("sk-one".to_string()),
        );
        let provider = create_provider_from_entry(&config, &single).expect("单 key 应构造成功");
        assert!(
            provider.config().retry_on_rate_limit,
            "单把 key 沿用历史的同 key 退避重试"
        );

        config.api_keys.insert(
            "poolprov".to_string(),
            ApiKeyValues::Many(vec!["sk-one".to_string(), "sk-two".to_string()]),
        );
        let pooled = create_provider_from_entry(&config, &single).expect("两把 key 应构造成功");
        assert!(
            !pooled.config().retry_on_rate_limit,
            "多把 key 必须关掉同 key 429 重试，否则换 key 前要先等满退避"
        );
        // 轮换池对外仍报告用户配置的名字与类型，不出现任何 key 级幽灵条目
        assert_eq!(pooled.config().base_url, "https://api.example.com/v1");
    }

    /// 本地服务与成对凭据的类型不进池（ollama 无凭据；文心/Bedrock 的 secret 共用会错）
    #[test]
    fn test_key_pool_supported_types_exclude_pair_and_local() {
        assert!(provider_type_supports_key_pool("openai"));
        assert!(provider_type_supports_key_pool("anthropic"));
        assert!(provider_type_supports_key_pool("custom"));
        assert!(!provider_type_supports_key_pool("wenxin"));
        assert!(!provider_type_supports_key_pool("bedrock"));
        assert!(!provider_type_supports_key_pool("ollama"));
        assert!(!provider_type_supports_key_pool("lmstudio"));
    }

    #[test]
    fn test_env_var_names_orders_and_dedups() {
        let mut entry = ProviderEntry {
            name: "x".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "m".to_string(),
            available_models: vec![],
            api_key_env: Some("KEY_A".to_string()),
            api_key_envs: vec![
                "KEY_A".to_string(),
                " key_b ".to_string(),
                "".to_string(),
                "KEY_C".to_string(),
            ],
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        };
        assert_eq!(
            entry.env_var_names(),
            vec![
                "KEY_A".to_string(),
                "key_b".to_string(),
                "KEY_C".to_string()
            ],
            "主名打头、追加在后、去空白与大小写重复"
        );

        entry.api_key_env = None;
        assert_eq!(
            entry.env_var_names(),
            vec![
                "KEY_A".to_string(),
                "key_b".to_string(),
                "KEY_C".to_string()
            ],
            "没有主环境变量名时，追加列表自己成立"
        );
    }

    #[test]
    fn test_full_toml_parse() {
        let toml_str = r#"
[general]
default_provider = "anthropic"
default_model = "claude-4-sonnet"
context_window = 100000
project_root = "/home/user/project"

[[general.providers]]
name = "openai"
provider_type = "openai"
model = "gpt-5"
api_key_env = "OPENAI_API_KEY"

[[general.providers]]
name = "anthropic"
provider_type = "anthropic"
model = "claude-sonnet-4-20250514"
api_key_env = "ANTHROPIC_API_KEY"

[api_keys]
openai = "sk-openai-key"
anthropic = "sk-ant-key"

[agent]
max_iterations = 200
inference_timeout_secs = 60
compaction_threshold = 100000
auto_approve_low_risk = false
plan_mode = true

[sandbox]
network_enabled = false
strict_mode = true
"#;

        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();

        assert_eq!(config.general.default_provider, "anthropic");
        assert_eq!(config.general.default_model, "claude-4-sonnet");
        assert_eq!(config.general.context_window, 100_000);
        assert_eq!(
            config.general.project_root,
            Some("/home/user/project".to_string())
        );

        // 验证 providers 解析
        assert_eq!(config.general.providers.len(), 2);
        assert_eq!(config.general.providers[0].name, "openai");
        assert_eq!(config.general.providers[0].provider_type, "openai");
        assert_eq!(config.general.providers[0].model, "gpt-5");
        assert_eq!(
            config.general.providers[0].api_key_env,
            Some("OPENAI_API_KEY".to_string())
        );
        assert_eq!(config.general.providers[1].name, "anthropic");
        assert_eq!(config.general.providers[1].provider_type, "anthropic");
        assert_eq!(
            config.general.providers[1].model,
            "claude-sonnet-4-20250514"
        );

        assert_eq!(
            config.api_keys.get("openai").unwrap().first(),
            Some("sk-openai-key")
        );
        assert_eq!(
            config.api_keys.get("anthropic").unwrap().first(),
            Some("sk-ant-key")
        );

        assert_eq!(config.agent.max_iterations, 200);
        assert_eq!(config.agent.inference_timeout_secs, 60);
        assert_eq!(config.agent.compaction_threshold, 100_000);
        assert!(!config.agent.auto_approve_low_risk);
        assert!(config.agent.plan_mode);

        assert!(!config.sandbox.network_enabled);
        assert!(config.sandbox.strict_mode);
    }

    /// 测试部分 TOML 配置（缺失字段使用默认值）
    #[test]
    fn test_partial_toml_parse() {
        let toml_str = r#"
[general]
default_provider = "deepseek"
"#;

        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();

        // 指定的值
        assert_eq!(config.general.default_provider, "deepseek");
        // 未指定的值使用默认值
        assert_eq!(config.general.default_model, "");
        assert_eq!(config.general.context_window, 200_000);
        assert!(config.api_keys.is_empty());
        assert_eq!(config.agent.max_iterations, 200);
        // 新安装（配置文件缺 permission_mode）必须落回「推荐」，而不是空串
        assert_eq!(config.agent.permission_mode, "recommended");
        assert!(config.agent.validate().is_ok());
        assert!(config.sandbox.network_enabled);
    }

    /// 历史空串 permission_mode 迁移为推荐（新装/旧配置兼容）
    #[test]
    fn test_empty_permission_mode_migrates_to_recommended() {
        let mut config = SinoCodeConfig::default();
        config.agent.permission_mode = String::new();
        SinoCodeConfig::apply_legacy_agent_migrations(&mut config);
        assert_eq!(config.agent.permission_mode, "recommended");
        assert!(config.agent.validate().is_ok());
    }

    /// 测试空 TOML 配置（全部使用默认值）
    #[test]
    fn test_empty_toml_parse() {
        let config: SinoCodeConfig = toml::from_str("").unwrap();
        assert_eq!(config.general.default_provider, "");
        assert_eq!(config.general.default_model, "");
        assert_eq!(config.general.context_window, 200_000);
    }

    /// 测试 ConfigError 显示
    #[test]
    fn test_config_error_display() {
        let err = ConfigError::IoError("文件不存在".to_string());
        assert_eq!(format!("{}", err), "配置 IO 错误: 文件不存在");

        let err = ConfigError::ParseError("无效的 TOML".to_string());
        assert_eq!(format!("{}", err), "配置解析错误: 无效的 TOML");

        let err = ConfigError::SerializeError("序列化失败".to_string());
        assert_eq!(format!("{}", err), "配置序列化错误: 序列化失败");
    }

    /// 测试配置文件路径查找
    #[test]
    fn test_config_paths() {
        // 项目级路径
        let proj_path = project_config_path();
        assert!(proj_path.is_some());
        assert!(proj_path.unwrap().ends_with(CONFIG_FILE_NAME));

        // 用户级路径
        let user_path = user_config_path();
        assert!(user_path.is_some());
        assert!(user_path.unwrap().ends_with(CONFIG_FILE_NAME));
    }

    /// 测试 ProviderEntry 序列化和反序列化
    #[test]
    fn test_provider_entry_serialize_deserialize() {
        let entry = ProviderEntry {
            name: "openai".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "gpt-5".to_string(),
            available_models: Vec::new(),
            api_key_env: Some("OPENAI_API_KEY".to_string()),
            api_key_envs: Vec::new(),
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        };

        let toml_str = toml::to_string(&entry).unwrap();
        let deserialized: ProviderEntry = toml::from_str(&toml_str).unwrap();

        assert_eq!(deserialized.name, "openai");
        assert_eq!(deserialized.provider_type, "openai");
        assert_eq!(deserialized.model, "gpt-5");
        assert_eq!(deserialized.api_key_env, Some("OPENAI_API_KEY".to_string()));
        assert_eq!(deserialized.base_url, None);
    }

    /// 测试 providers 配置为空时的默认值
    #[test]
    fn test_providers_default_empty() {
        let config = SinoCodeConfig::default();
        assert!(config.general.providers.is_empty());
    }

    /// 测试带 base_url 的 ProviderEntry
    #[test]
    fn test_provider_entry_with_base_url() {
        let toml_str = r#"
[general]
default_provider = "custom"

[[general.providers]]
name = "custom"
provider_type = "openai"
model = "custom-model"
base_url = "https://api.custom.com/v1"
"#;

        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.general.providers.len(), 1);
        assert_eq!(
            config.general.providers[0].base_url,
            Some("https://api.custom.com/v1".to_string())
        );
        assert_eq!(config.general.providers[0].api_key_env, None);
    }

    // ── 协议声明（§8.7 compat 配置化）──

    fn api_entry(api: Option<&str>, provider_type: &str) -> (SinoCodeConfig, ProviderEntry) {
        let mut config = SinoCodeConfig::default();
        let entry = ProviderEntry {
            name: "my-gateway".to_string(),
            provider_type: provider_type.to_string(),
            api: api.map(str::to_string),
            model: "claude-proxy-1".to_string(),
            available_models: vec!["claude-proxy-1".to_string()],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: Some("https://gw.internal/anthropic".to_string()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        };
        // key 池路径需要配置里有明文 key；单 key 也走 api_keys 表
        config.api_keys.insert(
            "my-gateway".to_string(),
            ApiKeyValues::Single("sk-test".to_string()),
        );
        (config, entry)
    }

    /// `api = "anthropic"` + 未知厂商名 → 零代码接入 Anthropic 兼容端点
    #[test]
    fn api_declaration_routes_unknown_vendor_to_anthropic_protocol() {
        let (config, entry) = api_entry(Some("anthropic"), "my-vendor");
        let provider = create_provider_from_entry(&config, &entry)
            .expect("协议声明应绕过厂商 match，未知厂商名可直接接入");
        // 创建出的 provider 就是 Anthropic 实现（trait 的 provider_type 是判据）
        assert!(matches!(
            provider.provider_type(),
            sinocode_models::ProviderType::Anthropic
        ));

        // 内建厂商名也可被 api 覆盖重定向（openai 条目强制走 anthropic 协议）
        let (_, entry) = api_entry(Some("anthropic"), "openai");
        let provider = create_provider_from_entry(&config, &entry).unwrap();
        assert!(matches!(
            provider.provider_type(),
            sinocode_models::ProviderType::Anthropic
        ));
    }

    /// `api = "openai"` 显式声明确实走 OpenAI 实现；`None` 保持历史映射
    #[test]
    fn api_declaration_defaults_and_openai() {
        let (config, entry) = api_entry(Some("openai"), "my-vendor");
        let provider = create_provider_from_entry(&config, &entry).unwrap();
        assert!(matches!(
            provider.provider_type(),
            sinocode_models::ProviderType::OpenAI
        ));

        // None + 未知厂商 → 历史 `_` 分支（OpenAI 兼容回落），行为不变
        let (config, entry) = api_entry(None, "my-vendor");
        let provider = create_provider_from_entry(&config, &entry).unwrap();
        assert!(matches!(
            provider.provider_type(),
            sinocode_models::ProviderType::OpenAI
        ));
    }

    /// api 拼写错误必须早失败——静默回落会把「配错了」伪装成「配通了」
    #[test]
    fn api_declaration_typo_fails_loudly() {
        let (config, entry) = api_entry(Some("anthropic-api"), "my-vendor");
        let err = match create_provider_from_entry(&config, &entry) {
            Err(msg) => msg,
            Ok(_) => panic!("非法 api 值应报错而不是静默回落"),
        };
        assert!(err.contains("anthropic-api"), "错误信息应含实际值: {err}");
        assert!(err.contains("openai"), "错误信息应列出合法取值: {err}");
    }

    /// provider_type = "custom_anthropic"（GUI 自定义 Anthropic 兼容入口）→ Anthropic 协议
    #[test]
    fn custom_anthropic_type_routes_to_anthropic_protocol() {
        let (config, entry) = api_entry(None, "custom_anthropic");
        let provider = create_provider_from_entry(&config, &entry)
            .expect("custom_anthropic 应路由到 Anthropic 实现而非 OpenAI 兼容回落");
        assert!(matches!(
            provider.provider_type(),
            sinocode_models::ProviderType::Anthropic
        ));
    }

    /// TOML round-trip：api 字段解析与序列化保真
    #[test]
    fn api_field_toml_round_trip() {
        let toml_str = r#"
[general]
default_provider = "my-gateway"

[[general.providers]]
name = "my-gateway"
provider_type = "my-vendor"
api = "anthropic"
model = "claude-proxy-1"
base_url = "https://gw.internal/anthropic"
"#;
        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(
            config.general.providers[0].api.as_deref(),
            Some("anthropic")
        );
        // 序列化回来仍保真（skip_serializing_if 只跳过 None）
        let back = toml::to_string(&config).unwrap();
        assert!(back.contains("api = \"anthropic\""), "实际:\n{back}");
    }

    // ── compat 请求级开关（§8.7 第二段）──

    /// compat 白名单开关映射进 ProviderConfig.extra，供协议层消费；
    /// TOML round-trip 保真。
    #[test]
    fn compat_switches_map_into_extra_and_round_trip() {
        let toml_str = r#"
[general]
default_provider = "gw"

[[general.providers]]
name = "gw"
provider_type = "my-vendor"
api = "openai"
model = "m1"

[general.providers.compat]
reasoning_effort = false
stream_options = true
"#;
        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();
        let entry = &config.general.providers[0];
        assert_eq!(entry.compat.get("reasoning_effort"), Some(&false));
        assert_eq!(entry.compat.get("stream_options"), Some(&true));

        let pc = provider_config_with_cache(ProviderConfig::openai("sk-test"), entry, &[]);
        assert_eq!(
            pc.extra.get("compat_reasoning_effort").map(String::as_str),
            Some("off"),
            "reasoning_effort=false 应折算为 off"
        );
        assert_eq!(
            pc.extra.get("compat_stream_options").map(String::as_str),
            Some("on"),
            "stream_options=true 应折算为 on（压过 host 白名单）"
        );

        // round-trip
        let back = toml::to_string(&config).unwrap();
        assert!(back.contains("[general.providers.compat]"), "实际:\n{back}");
        assert!(back.contains("reasoning_effort = false"));
    }

    /// compat 键映射三态：显式 true 清掉 off、未知键不进 extra（只 warn）
    #[test]
    fn compat_switches_idempotent_and_whitelisted() {
        let mut entry = ProviderEntry {
            name: "gw".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "m".to_string(),
            available_models: Vec::new(),
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        };
        entry.compat.insert("stream_options".to_string(), false);
        entry.compat.insert("reasoning_effort".to_string(), true);
        entry.compat.insert("typo_key".to_string(), false);

        let pc = provider_config_with_cache(ProviderConfig::openai("sk-test"), &entry, &[]);
        // stream_options=false → off（压过 send_stream_options 与白名单）
        assert_eq!(
            pc.extra.get("compat_stream_options").map(String::as_str),
            Some("off")
        );
        // reasoning_effort=true → 不插 off 键（内建行为原样）
        assert!(!pc.extra.contains_key("compat_reasoning_effort"));
        // 未知键不进 extra
        assert!(!pc.extra.contains_key("typo_key"));

        // cache_points=false → off（Bedrock 不支持显式断点时关闭）；true 幂等清除
        entry.compat.clear();
        entry.compat.insert("cache_points".to_string(), false);
        let pc = provider_config_with_cache(ProviderConfig::bedrock(), &entry, &[]);
        assert_eq!(
            pc.extra.get("compat_cache_points").map(String::as_str),
            Some("off")
        );
        entry.compat.insert("cache_points".to_string(), true);
        let pc = provider_config_with_cache(ProviderConfig::bedrock(), &entry, &[]);
        assert!(!pc.extra.contains_key("compat_cache_points"));
    }

    /// 测试清洗历史版本污染的 __sinocode_auto__ 内部标记
    ///
    /// 模拟用户实际场景：default_model 为哨兵值，mimo 提供商的 model 被污染为
    /// __sinocode_auto__ 且 available_models 为空。清洗后：
    /// - available_models 中的哨兵被移除
    /// - 被污染的 model 回退到第一个可用模型
    /// - 默认提供商的 model 回退到 simple_model（mimo-v2.5）
    #[test]
    fn test_sanitize_auto_select_markers() {
        let mut config = SinoCodeConfig::default();
        config.general.default_provider = "mimo".to_string();
        config.general.simple_model = "mimo-v2.5".to_string();
        config.general.complex_model = "deepseek-v4-flash".to_string();
        config.general.providers.push(ProviderEntry {
            name: "mimo".to_string(),
            provider_type: "mimo".to_string(),
            api: None,
            model: AUTO_MODEL_SELECT.to_string(),
            available_models: vec![
                AUTO_MODEL_SELECT.to_string(),
                "mimo-v2.5".to_string(),
                "mimo-v2.5-pro".to_string(),
            ],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: Some("https://api.xiaomimimo.com/v1".to_string()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });

        let migrated = config.sanitize_auto_select_markers();
        assert!(migrated, "存在污染数据时应返回 true");

        let entry = &config.general.providers[0];
        // 哨兵从 available_models 中被移除
        assert!(!entry
            .available_models
            .contains(&AUTO_MODEL_SELECT.to_string()));
        // 被污染的 model 回退到第一个可用模型
        assert_eq!(entry.model, "mimo-v2.5");
        assert_eq!(
            entry.available_models,
            vec!["mimo-v2.5".to_string(), "mimo-v2.5-pro".to_string()]
        );
    }

    /// 测试默认提供商 model 为空且无可用模型时，回退到 simple_model
    #[test]
    fn test_sanitize_auto_select_fallback_to_simple_model() {
        let mut config = SinoCodeConfig::default();
        config.general.default_provider = "mimo".to_string();
        config.general.simple_model = "mimo-v2.5".to_string();
        config.general.providers.push(ProviderEntry {
            name: "mimo".to_string(),
            provider_type: "mimo".to_string(),
            api: None,
            model: AUTO_MODEL_SELECT.to_string(),
            available_models: vec![],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });

        let migrated = config.sanitize_auto_select_markers();
        assert!(migrated);
        // 默认提供商 model 回退到 simple_model
        assert_eq!(config.general.providers[0].model, "mimo-v2.5");
        // 模型列表为空时，把回退后的 model 写入 available_models，保证下拉列表可见
        assert_eq!(
            config.general.providers[0].available_models,
            vec!["mimo-v2.5".to_string()]
        );
    }

    /// 测试旧版 simple/complex 自动迁移为顺序模型列表
    #[test]
    fn test_migrate_auto_select_models_from_legacy_fields() {
        let mut config = SinoCodeConfig::default();
        config.general.simple_model = "deepseek-v4-flash".to_string();
        config.general.complex_model = "deepseek-v4-pro".to_string();

        assert!(config.migrate_auto_select_models());
        assert_eq!(
            config.general.auto_select_models,
            vec![
                "deepseek-v4-flash".to_string(),
                "deepseek-v4-pro".to_string()
            ]
        );
    }

    /// 测试已配置顺序列表时不会被旧字段覆盖，且会清洗空值/哨兵/重复
    #[test]
    fn test_migrate_auto_select_models_keeps_configured_list() {
        let mut config = SinoCodeConfig::default();
        config.general.simple_model = "legacy-simple".to_string();
        config.general.complex_model = "legacy-complex".to_string();
        config.general.auto_select_models = vec![
            "model-a".to_string(),
            "".to_string(),
            "model-a".to_string(),
            AUTO_MODEL_SELECT.to_string(),
        ];
        config.general.auto_fallback_model = format!("  {}  ", AUTO_MODEL_SELECT);

        assert!(config.migrate_auto_select_models());
        assert_eq!(
            config.general.auto_select_models,
            vec!["model-a".to_string()]
        );
        assert_eq!(config.general.auto_fallback_model, "");
    }

    /// 测试未污染配置不会被误修改
    #[test]
    fn test_sanitize_auto_select_unchanged_when_clean() {
        let mut config = SinoCodeConfig::default();
        config.general.default_provider = "deepseek".to_string();
        config.general.simple_model = "deepseek-v4-flash".to_string();
        config.general.complex_model = "deepseek-v4-pro".to_string();
        config.general.providers.push(ProviderEntry {
            name: "deepseek".to_string(),
            provider_type: "deepseek".to_string(),
            api: None,
            model: "deepseek-v4-pro".to_string(),
            available_models: vec![
                "deepseek-v4-pro".to_string(),
                "deepseek-v4-flash".to_string(),
            ],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });

        let migrated = config.sanitize_auto_select_markers();
        assert!(!migrated, "未污染的配置不应返回 true");
        assert_eq!(config.general.providers[0].model, "deepseek-v4-pro");
        assert_eq!(config.general.simple_model, "deepseek-v4-flash");
    }

    /// 测试同名模型跨提供商共享不会被清洗误删（用户实际场景）：
    /// 「自建分组」显式配置了 z-ai/glm-5.3-flash 与 deepseek-v4.1-flash，
    /// 其中 deepseek-v4.1-flash 同时也是另一个提供商的默认模型。
    /// 两者都是用户显式配置的可用模型，必须原样保留。
    #[test]
    fn test_sanitize_preserves_model_shared_across_providers() {
        let mut config = SinoCodeConfig::default();
        config.general.default_provider = "自建分组".to_string();
        config.general.providers.push(ProviderEntry {
            name: "自建分组".to_string(),
            provider_type: "custom".to_string(),
            api: None,
            model: "z-ai/glm-5.3-flash".to_string(),
            available_models: vec![
                "z-ai/glm-5.3-flash".to_string(),
                "deepseek-v4.1-flash".to_string(),
            ],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: Some("https://api.juheai.shop/v1".to_string()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });
        config.general.providers.push(ProviderEntry {
            name: "DeepSeekFlash专0.21".to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "deepseek-v4.1-flash".to_string(),
            available_models: vec!["deepseek-v4.1-flash".to_string()],
            api_key_env: None,
            api_key_envs: Vec::new(),
            base_url: Some("https://api.juheai.shop/v1".to_string()),
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        });

        let migrated = config.sanitize_auto_select_markers();
        assert!(!migrated, "显式配置的同名共享模型不应触发清洗");

        let self_built = config
            .general
            .providers
            .iter()
            .find(|p| p.name == "自建分组")
            .unwrap();
        assert_eq!(
            self_built.available_models,
            vec![
                "z-ai/glm-5.3-flash".to_string(),
                "deepseek-v4.1-flash".to_string()
            ],
            "deepseek-v4.1-flash 虽为其他提供商的默认模型，但也是本提供商显式配置的模型，不得删除"
        );
    }

    // ---- 配置深合并与来源诊断 ----

    /// 写入临时配置文件的辅助函数
    fn write_temp_config(dir: &std::path::Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// 配置文件含 GBK 中文注释时，整份配置不能被跳过。
    ///
    /// 2026-11-21 实测：旧实现 `read_toml_value` 用 `fs::read_to_string`，中文 Windows 编辑器
    /// 默认把带中文注释的 `config.toml` 存成 GBK，读取直接失败，`merge_file_into`
    /// 只打一条 warning 就跳过**整个配置来源**——用户写的 model / api_keys 全不生效。
    #[test]
    fn test_read_toml_value_decodes_gbk_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // 「# 中文」的 GBK 字节 + 正常配置项
        let mut bytes = vec![b'#', b' ', 0xD6, 0xD0, 0xCE, 0xC4, b'\n'];
        bytes.extend_from_slice(b"[general]\ndefault_model = \"m1\"\n");
        fs::write(&path, bytes).unwrap();

        let value = read_toml_value(&path).expect("GBK 编码的配置应可读出");
        assert_eq!(
            value
                .get("general")
                .and_then(|g| g.get("default_model"))
                .and_then(|v| v.as_str()),
            Some("m1"),
            "GBK 编码的配置项被整体丢弃了"
        );
    }

    #[test]
    fn test_deep_merge_project_overrides_only_specified_keys() {
        let dir = tempfile::tempdir().unwrap();
        let user = write_temp_config(
            dir.path(),
            "user.toml",
            r#"
[general]
default_model = "user-model"
context_window = 32000

[agent]
max_iterations = 42

[api_keys]
openai = "sk-user"
"#,
        );

        let project = write_temp_config(
            dir.path(),
            "project.toml",
            r#"
[general]
default_model = "project-model"
"#,
        );

        let config = SinoCodeConfig::load_merged_from_paths(&[user, project]);

        assert_eq!(
            config.general.default_model, "project-model",
            "项目级配置应覆盖同名键"
        );
        assert_eq!(
            config.general.context_window, 32000,
            "项目级未设置的键应保留用户级值"
        );
        assert_eq!(config.agent.max_iterations, 42, "深层表应逐键合并");
        assert_eq!(
            config.api_keys.get("openai").and_then(|v| v.first()),
            Some("sk-user"),
            "项目级配置不得清掉用户级的 API Key"
        );
    }

    #[test]
    fn test_deep_merge_arrays_are_replaced_not_concatenated() {
        let dir = tempfile::tempdir().unwrap();
        let user = write_temp_config(
            dir.path(),
            "user.toml",
            r#"
[general]
fallback_models = ["a", "b"]
"#,
        );
        let project = write_temp_config(
            dir.path(),
            "project.toml",
            r#"
[general]
fallback_models = ["c"]
"#,
        );

        let config = SinoCodeConfig::load_merged_from_paths(&[user, project]);
        assert_eq!(
            config.general.fallback_models,
            vec!["c".to_string()],
            "数组应整体覆盖，否则项目级无法表达删除"
        );
    }

    /// v1.0.666：已移除的配置键不报「未知键」告警（旧文件残留时静默忽略）。
    #[test]
    fn removed_agent_timeout_key_is_not_reported_as_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp_config(
            dir.path(),
            "config.toml",
            "[agent]
no_content_timeout_secs = 180
",
        );
        let value = read_toml_value(&path).unwrap();
        let unknown = collect_unknown_keys(&value);
        assert!(
            unknown.contains(&"agent.no_content_timeout_secs".to_string()),
            "serde 应把它识别为未被消费的键（否则过滤规则失效）: {unknown:?}"
        );
        assert!(
            unknown_key_warnings(&path, &value).is_empty(),
            "已移除的键不得作为未知键告警: {:?}",
            unknown_key_warnings(&path, &value)
        );
    }

    #[test]
    fn test_unknown_keys_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp_config(
            dir.path(),
            "config.toml",
            r#"
[general]
default_modal = "typo-model"

[api_keys]
anything-goes = "sk-x"
"#,
        );
        let value = read_toml_value(&path).unwrap();
        let unknown = collect_unknown_keys(&value);

        assert!(
            unknown.contains(&"general.default_modal".to_string()),
            "拼写错误的键应被识别，实际: {:?}",
            unknown
        );
        assert!(
            !unknown.iter().any(|k| k.starts_with("api_keys")),
            "api_keys 是开放映射，不应误报: {:?}",
            unknown
        );
    }

    #[test]
    fn test_optional_fields_are_not_reported_as_unknown() {
        // general.project_root 是 skip_serializing_if 的 Option 字段，
        // 不能因为默认配置序列化时不出现就误报为未知键
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp_config(
            dir.path(),
            "config.toml",
            r#"
[general]
project_root = "D:\\work"

[agent.tool_permissions]
edit_file = "allow"
mcp__some_server__tool = "deny"
"#,
        );
        let value = read_toml_value(&path).unwrap();
        let unknown = collect_unknown_keys(&value);
        assert!(
            unknown.is_empty(),
            "合法字段/开放映射不得误报，实际: {:?}",
            unknown
        );
    }

    #[test]
    fn test_source_report_lists_keys_and_ignores_nothing_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp_config(
            dir.path(),
            "config.toml",
            r#"
[general]
default_model = "m1"

[agent]
plan_mode = true
"#,
        );

        let value = read_toml_value(&path).unwrap();
        let keys = collect_key_paths(&value);
        assert!(keys.contains(&"general.default_model".to_string()));
        assert!(keys.contains(&"agent.plan_mode".to_string()));
    }

    #[test]
    fn test_sanitize_source_rewrites_only_affected_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_temp_config(
            dir.path(),
            "config.toml",
            r#"
[general]
default_provider = "openai"
default_model = "gpt-4o"
custom_note = "keep-me"

[[general.providers]]
name = "openai"
provider_type = "openai"
model = "__sinocode_auto__"
available_models = ["gpt-4o", "__sinocode_auto__"]
"#,
        );

        let config = SinoCodeConfig::load_merged_from_paths(std::slice::from_ref(&path));
        let provider = config
            .general
            .providers
            .iter()
            .find(|p| p.name == "openai")
            .unwrap();
        assert_eq!(provider.model, "gpt-4o", "污染标记应回退到首个可用模型");

        let rewritten = fs::read_to_string(&path).unwrap();
        assert!(
            !rewritten.contains("__sinocode_auto__"),
            "清洗后应写回磁盘，实际: {}",
            rewritten
        );
        assert!(
            rewritten.contains("custom_note") || rewritten.contains("default_model"),
            "写回应保留文件的其余内容"
        );
    }

    /// 回归（2026-11-30 会话）：目录去重只影响路由，不得在**加载期**重写用户
    /// config.toml。旧实现把去重算作迁移，导致每次启动都用 `to_string_pretty`
    /// 重排整份文件（注释丢失、字段字母序），而用户并没有做任何修改。
    #[test]
    fn test_catalog_dedup_does_not_rewrite_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = r#"# 用户手写注释，必须保留
[general]
default_provider = "magpie"
default_model = "magpie/workbuddy-ai/gpt-6.2-sol"
custom_note = "keep-me"

[[general.providers]]
name = "magpie"
provider_type = "openai"
model = "magpie/workbuddy-ai/gpt-6.2-sol"
available_models = ["workbuddy-ai/gpt-6.2-sol", "magpie/workbuddy-ai/gpt-6.2-sol"]
"#;
        let path = write_temp_config(dir.path(), "config.toml", original);

        let config = SinoCodeConfig::load_merged_from_paths(std::slice::from_ref(&path));
        let provider = config
            .general
            .providers
            .iter()
            .find(|p| p.name == "magpie")
            .unwrap();
        assert_eq!(
            provider.available_models,
            vec!["workbuddy-ai/gpt-6.2-sol".to_string()],
            "内存中的目录应已去重"
        );

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original,
            "仅去重不应在加载期重写用户配置文件"
        );
    }

    /// A1：命名 adapter profile 展开成请求体片段，版本进 adapter_tag；
    /// 手写 extra_body 覆盖 profile 生成的同名键。
    #[test]
    fn adapter_profile_expands_body_and_tags_version() {
        let toml_str = r#"
[general]
default_provider = "vllm"

[[general.adapter_profiles]]
name = "reward"
version = 3
body = { lora = "reward_v3", return_token_ids = true, logprobs = false }

[[general.providers]]
name = "vllm"
provider_type = "openai"
api = "openai"
model = "base"
adapter_profile = "reward"

[general.providers.extra_body]
logprobs = true
"#;
        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.general.adapter_profiles.len(), 1);
        let entry = &config.general.providers[0];
        assert_eq!(entry.adapter_profile.as_deref(), Some("reward"));

        let pc = provider_config_with_cache(
            ProviderConfig::openai("sk-test"),
            entry,
            &config.general.adapter_profiles,
        );
        let body: serde_json::Value =
            serde_json::from_str(pc.extra.get("extra_body_json").expect("应注入 extra_body"))
                .unwrap();
        assert_eq!(body["lora"], "reward_v3");
        assert_eq!(body["return_token_ids"], true);
        assert_eq!(
            body["logprobs"], true,
            "手写 extra_body 应覆盖 profile 的同名键"
        );
        assert_eq!(
            pc.extra.get("adapter_tag").map(String::as_str),
            Some("reward-v3"),
            "版本标签必须是 {{name}}-v{{version}}"
        );
    }

    /// 引用不存在的 profile 只 warn，不产生 body、不产生 tag，也不打断构造。
    #[test]
    fn adapter_profile_missing_is_ignored() {
        let toml_str = r#"
[general]
default_provider = "vllm"

[[general.providers]]
name = "vllm"
provider_type = "openai"
api = "openai"
model = "base"
adapter_profile = "nope"
"#;
        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();
        let entry = &config.general.providers[0];
        let pc = provider_config_with_cache(
            ProviderConfig::openai("sk-test"),
            entry,
            &config.general.adapter_profiles,
        );
        assert!(!pc.extra.contains_key("extra_body_json"));
        assert!(!pc.extra.contains_key("adapter_tag"));
    }

    /// 未写 version 时按 1 处理（避免老配置反序列化失败）。
    #[test]
    fn adapter_profile_version_defaults_to_one() {
        let toml_str = r#"
[general]

[[general.adapter_profiles]]
name = "plain"
body = { lora = "plain" }
"#;
        let config: SinoCodeConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.general.adapter_profiles[0].version, 1);
        assert_eq!(config.general.adapter_profiles[0].tag(), "plain-v1");
    }

    /// `[sandbox].approval_policy` 可被配置文件覆盖，默认 ask
    #[test]
    fn sandbox_approval_policy_config_roundtrip() {
        let default: SinoCodeConfig = toml::from_str("[general]\n").unwrap();
        assert_eq!(
            default.sandbox.approval_policy,
            sinocode_sandbox::ApprovalPolicy::Ask
        );

        let never: SinoCodeConfig =
            toml::from_str("[sandbox]\napproval_policy = \"never\"\n").unwrap();
        assert_eq!(
            never.sandbox.approval_policy,
            sinocode_sandbox::ApprovalPolicy::Never
        );
    }
}
